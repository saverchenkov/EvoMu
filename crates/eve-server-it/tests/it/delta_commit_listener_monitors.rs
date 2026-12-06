//! Integration tests for commit-time industry material monitor invalidation and pruning (`#931`).

#![forbid(unsafe_code)]

use eve_proto::PyRep;
use eve_server::router::cache_notifications::{
    flush_staged_dispatch_notifications, DispatchScope,
};
use eve_server::router::delta_commit_listener::is_industry_monitor_covered;
use eve_server::router::ServerContext;
use eve_server_economy::services::industry_pi::handle_industry_job_queries;
use eve_server::services::notify_emitters_character_services::{
    emit_industry_materials_consumed, save_industry_material_monitors, IndustryMaterialMonitorSub,
};

fn setup_monitored_char_and_tritanium(
    ctx: &ServerContext,
    char_id: i64,
    station_id: i64,
    monitor_ids: &[i64],
    trit_item_id: i64,
) -> u64 {
    let uid = ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.get(&char_id).cloned().expect("char");
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = 30_000_142;
        let uid = ch.user_id;
        snap.characters.insert(char_id, ch);
        snap.items.retain(|_, it| {
            !(it.owner_id == char_id
                && it.location_id == station_id
                && it.flag == eve_db::InventoryFlag::Hangar)
        });
        snap.items.insert(
            trit_item_id,
            eve_db::InventoryItemRecord {
                item_id: trit_item_id,
                type_id: 34,
                owner_id: char_id,
                location_id: station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 500,
                singleton: false,
                ..Default::default()
            },
        );
        let mut monitors = std::collections::BTreeMap::new();
        for &mon_id in monitor_ids {
            monitors.insert(
                mon_id,
                IndustryMaterialMonitorSub {
                    char_id,
                    owner_id: char_id,
                    location_id: station_id,
                    flag_id: eve_db::InventoryFlag::Hangar as i64,
                },
            );
        }
        save_industry_material_monitors(snap, &monitors);
        uid
    });
    ctx.db
        .acquire_online_lock(
            uid,
            93_300 + (char_id as u64 % 1000),
            Some(char_id),
            true,
            1_700_000_500,
        )
        .expect("online lock");
    let _ = ctx.drain_notifications_for_char(char_id);
    uid
}

fn suppressed_on_item_change_args(
    char_id: i64,
    item_id: i64,
    station_id: i64,
    new_qty: i64,
    old_qty: i64,
) -> Vec<PyRep> {
    let row = eve_proto::DBRowDescriptor::inv_item_header().build_dbrow(vec![
        PyRep::Integer(item_id),
        PyRep::Integer(34),
        PyRep::Integer(char_id),
        PyRep::Integer(station_id),
        PyRep::Integer(eve_db::InventoryFlag::Hangar as i64),
        PyRep::Integer(new_qty),
        PyRep::Integer(18),
        PyRep::Integer(4),
        PyRep::String(String::new()),
    ]);
    vec![
        row,
        PyRep::Dict(vec![(PyRep::Integer(9), PyRep::Integer(old_qty))]),
        PyRep::None,
    ]
}

#[test]
fn outside_dispatch_suppressed_commit_invalidates_covered_industry_monitor() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let (char_id, station_id, mon_id, trit_id) =
        (90_000_001_i64, 60_003_760_i64, 88_901_i64, 995_931_201_i64);
    setup_monitored_char_and_tritanium(&ctx, char_id, station_id, &[mon_id], trit_id);

    ctx.db
        .tx("outside_cover", |tx| {
            tx.snap.items.get_mut(&trit_id).expect("trit").quantity = 400;
            Ok::<_, eve_db::TxError>(())
        })
        .expect("outside_cover");
    assert!(is_industry_monitor_covered(&ctx, mon_id, &[34]));
    let _ = ctx.drain_notifications_for_char(char_id);

    // Subsequent commit touching (char_id, 34) under tx.effects suppression does not re-cover
    // the monitor and must invalidate prior outside-dispatch coverage so follow-up emit fires.
    ctx.db
        .tx("outside_suppressed", |tx| {
            tx.snap.items.get_mut(&trit_id).expect("trit").quantity = 150;
            tx.effects.notify_character(
                char_id,
                "OnItemChange",
                "charid",
                suppressed_on_item_change_args(char_id, trit_id, station_id, 150, 400),
            );
            Ok::<_, eve_db::TxError>(())
        })
        .expect("outside_suppressed");
    assert!(!is_industry_monitor_covered(&ctx, mon_id, &[34]));
    let _ = ctx.drain_notifications_for_char(char_id);

    emit_industry_materials_consumed(
        &ctx,
        char_id,
        mon_id,
        station_id,
        station_id,
        char_id,
        false,
        eve_db::InventoryFlag::Hangar,
        None,
        &[(34, 250)],
    );
    let mats: Vec<_> = ctx
        .drain_notifications_for_char(char_id)
        .into_iter()
        .filter(|n| n.event == "OnIndustryMaterials")
        .collect();
    assert_eq!(
        mats.len(),
        1,
        "follow-up OnIndustryMaterials must emit after invalidation"
    );
    assert_eq!(mats[0].args[0], PyRep::Integer(mon_id));
    assert_eq!(
        mats[0].args[1],
        PyRep::Dict(vec![(PyRep::Integer(34), PyRep::Integer(150))])
    );
}

#[tokio::test]
async fn dispatch_suppressed_commit_and_transition_invalidate_covered_monitors() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let (char_id, station_id, mon_id, trit_id) =
        (90_000_001_i64, 60_003_760_i64, 88_902_i64, 995_931_202_i64);
    setup_monitored_char_and_tritanium(&ctx, char_id, station_id, &[mon_id], trit_id);

    // 1. Multi-commit dispatch: Commit 1 covers monitor; suppressed Commit 2 invalidates it so
    //    follow-up emit_industry_materials_consumed fires cleanly inside the same dispatch.
    {
        let scope = std::sync::Arc::new(DispatchScope::new(
            None,
            &*ctx.pending_notifications,
            &ctx.notify_tx,
        ));
        let scoped = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope));
        scoped
            .db
            .tx("dispatch_cover", |tx| {
                tx.snap.items.get_mut(&trit_id).expect("trit").quantity = 400;
                Ok::<_, eve_db::TxError>(())
            })
            .expect("dispatch_cover");
        assert!(is_industry_monitor_covered(&scoped, mon_id, &[34]));

        scoped
            .db
            .tx("dispatch_suppressed", |tx| {
                tx.snap.items.get_mut(&trit_id).expect("trit").quantity = 125;
                tx.effects.notify_character(
                    char_id,
                    "OnItemChange",
                    "charid",
                    suppressed_on_item_change_args(char_id, trit_id, station_id, 125, 400),
                );
                Ok::<_, eve_db::TxError>(())
            })
            .expect("dispatch_suppressed");
        assert!(!is_industry_monitor_covered(&scoped, mon_id, &[34]));

        emit_industry_materials_consumed(
            &scoped,
            char_id,
            mon_id,
            station_id,
            station_id,
            char_id,
            false,
            eve_db::InventoryFlag::Hangar,
            None,
            &[(34, 275)],
        );
        flush_staged_dispatch_notifications(
            Some(scope.as_ref()),
            &*scoped.pending_notifications,
            &scoped.notify_tx,
        );
    }

    let mats: Vec<_> = ctx
        .drain_notifications_for_char(char_id)
        .into_iter()
        .filter(|n| n.event == "OnIndustryMaterials")
        .collect();
    assert_eq!(
        mats.len(),
        2,
        "expected Commit 1 + post-invalidation follow-up OnIndustryMaterials, got {mats:?}"
    );
    assert_eq!(
        mats[1].args[1],
        PyRep::Dict(vec![(PyRep::Integer(34), PyRep::Integer(125))])
    );

    // 2. Multi-commit dispatch: Commit 2 transitions subscriber character -> purges monitor coverage.
    {
        let scope = std::sync::Arc::new(DispatchScope::new(
            None,
            &*ctx.pending_notifications,
            &ctx.notify_tx,
        ));
        let scoped = ctx.with_dispatch_scope(scope);
        scoped
            .db
            .tx("dispatch_cover_before_transition", |tx| {
                tx.snap.items.get_mut(&trit_id).expect("trit").quantity = 100;
                Ok::<_, eve_db::TxError>(())
            })
            .expect("dispatch_cover_before_transition");
        assert!(is_industry_monitor_covered(&scoped, mon_id, &[34]));

        scoped
            .db
            .tx("dispatch_undock_transition", |tx| {
                tx.snap.characters.get_mut(&char_id).expect("char").station_id = None;
                Ok::<_, eve_db::TxError>(())
            })
            .expect("dispatch_undock_transition");
        assert!(!is_industry_monitor_covered(&scoped, mon_id, &[34]));
    }
}

#[tokio::test]
async fn disconnect_job_and_clear_notifications_prune_covered_monitors() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let (char_id, station_id, mon_a, mon_b, trit_id) =
        (90_000_001_i64, 60_003_760_i64, 88_903_i64, 88_904_i64, 995_931_203_i64);
    let uid = setup_monitored_char_and_tritanium(
        &ctx,
        char_id,
        station_id,
        &[mon_a, mon_b],
        trit_id,
    );
    let mut sess = eve_machonet::SessionState::new(0);
    sess.user_id = Some(uid);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(1_000_009);
    sess.solar_system_id = Some(30_000_142);
    sess.station_id = Some(station_id);

    // Outside-dispatch DisconnectJob(mon_a) removes only mon_a; DisconnectJob(None) clears mon_b.
    ctx.db
        .tx("cover_both_outside", |tx| {
            tx.snap.items.get_mut(&trit_id).expect("trit").quantity = 420;
            Ok::<_, eve_db::TxError>(())
        })
        .expect("cover_both_outside");
    assert!(is_industry_monitor_covered(&ctx, mon_a, &[34]));
    assert!(is_industry_monitor_covered(&ctx, mon_b, &[34]));

    let disc_a = handle_industry_job_queries(
        &ctx,
        &mut sess,
        "industryMonitor",
        "DisconnectJob",
        &[PyRep::Integer(mon_a)],
        &std::collections::HashMap::new(),
    )
    .expect("handled")
    .expect("DisconnectJob(mon_a) ok");
    assert_eq!(disc_a, PyRep::Bool(true));
    assert!(!is_industry_monitor_covered(&ctx, mon_a, &[34]));
    assert!(is_industry_monitor_covered(&ctx, mon_b, &[34]));

    let disc_all = handle_industry_job_queries(
        &ctx,
        &mut sess,
        "industryMonitor",
        "DisconnectJob",
        &[PyRep::None],
        &std::collections::HashMap::new(),
    )
    .expect("handled")
    .expect("DisconnectJob(None) ok");
    assert_eq!(disc_all, PyRep::None);
    assert!(!is_industry_monitor_covered(&ctx, mon_b, &[34]));

    // Re-register mon_a, cover inside dispatch, and verify clear_notifications_for_char clears it.
    ctx.db.with_mut_snapshot(|snap| {
        let mut monitors = std::collections::BTreeMap::new();
        monitors.insert(
            mon_a,
            IndustryMaterialMonitorSub {
                char_id,
                owner_id: char_id,
                location_id: station_id,
                flag_id: eve_db::InventoryFlag::Hangar as i64,
            },
        );
        save_industry_material_monitors(snap, &monitors);
    });
    {
        let scope = std::sync::Arc::new(DispatchScope::new(
            None,
            &*ctx.pending_notifications,
            &ctx.notify_tx,
        ));
        let scoped = ctx.with_dispatch_scope(scope);
        scoped
            .db
            .tx("cover_in_dispatch_clear", |tx| {
                tx.snap.items.get_mut(&trit_id).expect("trit").quantity = 350;
                Ok::<_, eve_db::TxError>(())
            })
            .expect("cover_in_dispatch_clear");
        assert!(is_industry_monitor_covered(&scoped, mon_a, &[34]));
        scoped.clear_notifications_for_char(char_id);
        assert!(!is_industry_monitor_covered(&scoped, mon_a, &[34]));
    }
}
