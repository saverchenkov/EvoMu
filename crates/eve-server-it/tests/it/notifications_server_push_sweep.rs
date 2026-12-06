//! Integration test suite (Part 1) for server-pushed client notifications (`notify:*`) across
//! Hacking, Time Dilation, System-Wide Interference, Planetary Orbitals,
//! Scanning & Moon Survey, AIR Operations, Surveys, Market, and ESI UI Windows.

use crate::common::{self, SessionBorrowWireTransport};

use eve_db::{
    ContractRecord, InventoryFlag, InventoryItemRecord, IskCents, SystemDynamicState,
};
use eve_destiny::{Ball, DVec3, MovementMode, TargetLock};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_esi::esi::{EsiHttpRequest, EsiRouter};
use eve_server::router::ServerContext;
use eve_testkit::client_harness::ClientHarness;
use std::collections::HashMap;
use std::sync::Arc;

const P1: i64 = 90_000_001;
const JITA: u32 = 30_000_142;
const JITA_44: i64 = 60_003_760;

fn new_ctx() -> Arc<ServerContext> {
    let sde = Arc::new(
        eve_sde::SdeRegistry::open(&eve_sde::SdeRegistry::default_db_path()).expect("open sde"),
    );
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ctx = Arc::new(ServerContext::with_sde_and_repository(sde, db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    ctx.set_clock_paused(true);
    ctx
}

async fn login_pilot_char(
    ctx: &ServerContext,
    sid: u64,
    user: &str,
    pass: &str,
    char_id: i64,
) -> SessionState {
    let mut s = SessionState::new(sid);
    common::login_pilot(ctx, &mut s, user, pass).await;
    common::borrow_wire_harness(ctx, &mut s)
        .call_ok(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &HashMap::new(),
        )
        .await;
    let _ = s.drain_notifications();
    let _ = ctx.drain_notifications_for_char(char_id);
    s
}

async fn call(
    ctx: &ServerContext,
    s: &mut SessionState,
    svc: &str,
    method: &str,
    args: &[PyRep],
) -> PyRep {
    ClientHarness::new(SessionBorrowWireTransport {
        ctx,
        session: s,
        preserve_char_notifications: true,
    })
    .call_ok(svc, None, method, args, &HashMap::new())
    .await
}

fn collect_notifs(
    ctx: &ServerContext,
    s: &mut SessionState,
    char_id: i64,
    sink: &mut Vec<(String, Vec<PyRep>)>,
) {
    for (ev, args) in s.drain_notifications() {
        sink.push((ev, args));
    }
    for n in ctx.drain_notifications_for_char(char_id) {
        sink.push((n.event, n.args));
    }
}

fn take_notif(
    ctx: &ServerContext,
    s: &mut SessionState,
    char_id: i64,
    sink: &mut Vec<(String, Vec<PyRep>)>,
    event: &str,
) -> Vec<PyRep> {
    collect_notifs(ctx, s, char_id, sink);
    let idx = sink.iter().position(|(e, _)| e == event).unwrap_or_else(|| {
        let names: Vec<&str> = sink.iter().map(|(e, _)| e.as_str()).collect();
        panic!("Expected notification {event} in collected stream, got: {names:?}")
    });
    sink.remove(idx).1
}

#[tokio::test]
async fn test_notify_sweep_sov_tidi_interference_and_planet() {
    // parity: notify:OnHackingStart, notify:OnHackingVirusChanged, notify:OnHackingTurnComplete
    eve_testkit::attest(&[
        "notify:OnHackingStart",
        "notify:OnHackingVirusChanged",
        "notify:OnHackingTurnComplete",
    ]);

    let ctx = new_ctx();
    let mut sess = login_pilot_char(&ctx, 9103, "demo", "demo-secret", P1).await;
    crate::common::grant_legal_active_ship_skills(&ctx, P1);
    crate::common::assert_it_legal_fixture(&ctx, "notify_sweep_sov_tidi", &sess, false, 0);
    sess.role = u64::MAX;
    let null_sys = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| {
            s.security_status <= 0.0
                && s.solar_system_id < 31_000_000
                && s.region_id != 10_000_070
                && s.region_id < 11_000_000
        })
        .map(|s| s.solar_system_id)
        .min()
        .expect("standard nullsec system");
    let ship_id = sess.ship_id.expect("ship_id");
    let container_id = 880_002_i64;
    sess.solar_system_id = Some(null_sys);
    sess.station_id = None;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&P1) {
            ch.solar_system_id = null_sys;
            ch.station_id = None;
        }
        snap.system_states.entry(null_sys).or_insert(SystemDynamicState {
            solar_system_id: null_sys,
            ..Default::default()
        });
        snap.items.insert(
            container_id,
            InventoryItemRecord {
                item_id: container_id,
                type_id: 21831,
                owner_id: 90_000_099,
                location_id: null_sys as i64,
                flag: InventoryFlag::Locked,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            910_421,
            InventoryItemRecord {
                item_id: 910_421,
                type_id: 22175,
                owner_id: P1,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    ctx.invalidate_ship_fitting(ship_id);

    let sys = ctx.systems.get_or_spawn(null_sys);
    for (bid, tid, x) in [(ship_id, 626_u32, 0.0), (container_id, 21831, 500.0)] {
        let _ = sys
            .spawn_ball(Ball {
                id: bid,
                type_id: tid,
                position: DVec3::new(x, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                mass: 1_000_000.0,
                inertia: 2.5,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
    }
    let _ = sys
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: container_id,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: None,
            },
        )
        .await;

    let mut seen = Vec::new();

    call(&ctx, &mut sess, "dogmaIM", "Activate", &[PyRep::Integer(910_421), PyRep::None, PyRep::Integer(container_id)]).await;
    let hack_start = take_notif(&ctx, &mut sess, P1, &mut seen, "OnHackingStart");
    assert_eq!(hack_start.len(), 1);
    assert_eq!(hack_start[0].dict_get("moduleTypeID"), Some(&PyRep::Integer(22175)));
    assert_eq!(hack_start[0].dict_get("moduleID"), Some(&PyRep::Integer(910_421)));
    let hack_virus = take_notif(&ctx, &mut sess, P1, &mut seen, "OnHackingVirusChanged");
    assert_eq!(hack_virus.len(), 2);
    assert_eq!(hack_virus[0].dict_get("containerID"), Some(&PyRep::Integer(container_id)));
    assert_eq!(hack_virus.get(1), Some(&PyRep::Integer(1)));

    eve_server::services::pve_exploration::ensure_system_pve_sites_seeded(&ctx, null_sys).await;
    let (hacking_can_id, can_pos) = eve_server::services::pve_exploration::with_pve_exploration_reg(&ctx, |reg| {
        reg.sites_by_system.get(&null_sys).and_then(|sites| {
            sites
                .iter()
                .find(|s| s.site_category == "Data" && !s.hackable_can_ids.is_empty())
                .map(|s| (s.hackable_can_ids[0], s.position))
        })
    }).expect("seeded Data site with hackable can in null_sys");
    let _ = sys.set_ball_position(ship_id, DVec3::from_array(can_pos) + DVec3::new(500.0, 0.0, 0.0)).await;
    call(&ctx, &mut sess, "hackingMgr", "StartNewGameInstance", &[PyRep::Integer(hacking_can_id)]).await;
    call(&ctx, &mut sess, "hackingMgr", "ClickedOnTile", &[PyRep::Integer(1)]).await;
    let turn_args = take_notif(&ctx, &mut sess, P1, &mut seen, "OnHackingTurnComplete");
    assert_eq!(turn_args.len(), 1);
    let PyRep::List(ref turn_events) = turn_args[0] else {
        panic!("expected list of turn events");
    };
    assert_eq!(turn_events.len(), 1);
    assert_eq!(turn_events[0].dict_get("eventID"), Some(&PyRep::Integer(1)));
    assert!(turn_events[0].dict_get("eventData").is_some());
}


#[tokio::test]
async fn test_notify_sweep_operations_survey_and_market() {
    // parity: notify:OnOperationCategoryChanged, notify:OnOperationTaskCompleted, notify:OnOperationCategoryCompleted, notify:OnSurveyRewardsAvailable, notify:OnShowMarketDetails
    // parity: notify:OnShowContract, notify:OnShowOwnerDetailsWindow, notify:OnCreateNewMailWindow, notify:OnAutopilotUpdated
    eve_testkit::attest(&[
        "notify:OnOperationCategoryChanged",
        "notify:OnOperationTaskCompleted",
        "notify:OnOperationCategoryCompleted",
        "notify:OnSurveyRewardsAvailable",
        "notify:OnShowMarketDetails",
        "notify:OnShowContract",
        "notify:OnShowOwnerDetailsWindow",
        "notify:OnCreateNewMailWindow",
        "notify:OnAutopilotUpdated",
    ]);

    let ctx = new_ctx();
    let mut sess = login_pilot_char(&ctx, 9105, "demo", "demo-secret", P1).await;
    let mut seen = Vec::new();

    call(&ctx, &mut sess, "operationsManager", "activate_operation_in_solar_system", &[PyRep::Integer(157)]).await;
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnOperationCategoryChanged").first(), Some(&PyRep::Integer(31)));
    call(&ctx, &mut sess, "operationsManager", "skip_task", &[PyRep::Integer(344)]).await;
    let task_notif = take_notif(&ctx, &mut sess, P1, &mut seen, "OnOperationTaskCompleted");
    assert_eq!(task_notif.get(2), Some(&PyRep::Integer(344)));
    ctx.advance_secs(15);
    let ship_id = sess.ship_id.unwrap_or_else(|| ctx.db.with_snapshot(|s| s.characters[&P1].active_ship_id));
    call(&ctx, &mut sess, "ship", "Board", &[PyRep::Integer(ship_id)]).await;
    let mut ed_346 = HashMap::new();
    ed_346.insert("extra_data".into(), PyRep::Dict(vec![(PyRep::String("contentPieceType".into()), PyRep::Integer(18))]));
    let _ = ClientHarness::new(SessionBorrowWireTransport {
        ctx: &ctx,
        session: &mut sess,
        preserve_char_notifications: true,
    })
    .call(
        "operationsManager",
        None,
        "process_client_event",
        &[PyRep::String("client_agencyContentExpanded".into())],
        &ed_346,
    )
    .await;
    call(&ctx, &mut sess, "operationsManager", "complete_category_for_character", &[PyRep::Integer(P1), PyRep::Integer(31)]).await;
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnOperationCategoryCompleted").first(), Some(&PyRep::Integer(31)));

    let now = ctx.now_unix();
    eve_server::services::operations_manager::register_survey(&ctx, eve_server::services::operations_manager::SurveyDefinition { survey_id: 2801, name: "Ops Survey".into(), description: "Active".into(), start_date: None, end_date: None, start_unix: Some(now - 3600), expires_at_unix: Some(now + 86_400), grace_period_days: 7, min_account_age_hours: 24, item_rewards: vec![(34, 100)], vgs_rewards: vec![5003] });
    call(&ctx, &mut sess, "survey", "PerformSurveyChecks", &[]).await;
    eve_server::services::operations_manager::mark_survey_completed(&ctx, P1, 2801).expect("complete survey 2801");
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnSurveyRewardsAvailable").len(), 1);
    call(&ctx, &mut sess, "survey", "ClaimSurveyRewards", &[PyRep::Integer(2801)]).await;

    call(&ctx, &mut sess, "marketProxy", "StartupCheck", &[]).await;

    ctx.db.with_mut_snapshot(|snap| {
        snap.contracts.insert(
            5001,
            ContractRecord {
                contract_id: 5001, issuer_id: P1, issuer_corp_id: 98_000_001, assignee_id: 0,
                acceptor_id: None, start_station_id: JITA_44, end_station_id: JITA_44,
                contract_type: "item_exchange".into(), status: "outstanding".into(),
                title: "Test Contract".into(), for_corp: false, availability: "public".into(),
                price: IskCents::from_isk(1_000), reward: IskCents(0), collateral: IskCents(0),
                buyout: IskCents(0), item_ids: Vec::new(), requested_items: Vec::new(),
                date_issued_unix: ctx.now_unix(), expiration_unix: ctx.now_unix() + 86_400,
                current_bid: IskCents(0), current_bidder_id: None, bid_history: Vec::new(), num_days: 1,
            },
        );
    });
    let router = EsiRouter::new(Arc::clone(&ctx));
    let now = ctx.now_unix();
    let scopes = vec!["esi-ui.open_window.v1".into(), "esi-ui.write_waypoint.v1".into()];
    let code = ctx.db.authorize_pkce("demo", "demo-secret", P1, "evomu-notify-sweep", "https://localhost/callback", scopes, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "S256", now).expect("authorize_pkce");
    let token = ctx.db.exchange_pkce_code(&code, "evomu-notify-sweep", "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", now).expect("exchange_pkce_code").access_token;

    assert_eq!(router.handle_request(&EsiHttpRequest::new("POST", "/v1/ui/openwindow/contract/?contract_id=5001").with_bearer_token(&token)).status_code, 204);
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnShowContract"), vec![PyRep::Integer(5001)]);
    assert_eq!(router.handle_request(&EsiHttpRequest::new("POST", "/v1/ui/openwindow/marketdetails/?type_id=34").with_bearer_token(&token)).status_code, 204);
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnShowMarketDetails"), vec![PyRep::Integer(34)]);
    assert_eq!(router.handle_request(&EsiHttpRequest::new("POST", &format!("/v1/ui/openwindow/information/?target_id={P1}")).with_bearer_token(&token)).status_code, 204);
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnShowOwnerDetailsWindow"), vec![PyRep::Integer(P1)]);
    let mail_body = br#"{"subject":"Hi","body":"Hello","recipients":[90000002]}"#.to_vec();
    assert_eq!(router.handle_request(&EsiHttpRequest::new("POST", "/v1/ui/openwindow/newmail/").with_bearer_token(&token).with_body(mail_body)).status_code, 204);
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnCreateNewMailWindow").len(), 5);
    assert_eq!(router.handle_request(&EsiHttpRequest::new("POST", "/v2/ui/autopilot/waypoint/?destination_id=30000142&add_to_beginning=false&clear_other_waypoints=true").with_bearer_token(&token)).status_code, 204);
    assert_eq!(take_notif(&ctx, &mut sess, P1, &mut seen, "OnAutopilotUpdated"), Vec::<PyRep>::new());
    assert_eq!(ctx.db.with_snapshot(|s| s.characters[&P1].autopilot_waypoints.clone()), vec![JITA as i64]);
}
