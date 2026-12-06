//! Remediation integration tests for V24 SDE-backed Quasar Daily Goals & AIR Daily Operations
//! (`feat:pve.daily-goals`, `feat:quasar.dailygoal`,
//! `quasar:eveProto/generated/eve_public/dailygoal/api/requests_pb2.pyj`,
//! `quasar:eveProto/generated/eve_public/dailygoal/api/notices_pb2.pyj`).

#![forbid(unsafe_code)]

use crate::common;
use eve_db::{IndustryJobRecord, InventoryFlag, InventoryItemRecord, IskCents};
use eve_machonet::SessionState;
use eve_proto::quasar::{
    encode_bytes_field, DynamicValue, EvePublicNotice, EvePublicRequest, EvePublicResponse,
    GoogleAny, GoogleTimestamp, QuasarDescriptorRegistry, QuasarMessage, WireField, WireMessage,
    TYPE_GOOGLEAPIS_PREFIX,
};
use eve_proto::PyRep;
use eve_server::quasar_gateway::{STATUS_FORBIDDEN, STATUS_OK};
use eve_server::router::ServerContext;
use std::collections::HashMap;
use tokio::sync::mpsc::Receiver;

fn extract_response_proto(rep: &PyRep) -> EvePublicResponse {
    if let PyRep::KeyVal(entries) = rep {
        for (k, v) in entries {
            if k == "response_proto" {
                if let PyRep::Bytes(b) = v {
                    return EvePublicResponse::decode_proto(b).expect("decode EvePublicResponse");
                }
            }
        }
    }
    panic!("Expected KeyVal with response_proto, got {rep:?}");
}

async fn quasar_rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    type_name: &str,
    value: Vec<u8>,
) -> EvePublicResponse {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let req = EvePublicRequest {
        issued: Some(GoogleTimestamp {
            seconds: ctx.now_unix() as i64,
            nanos: 0,
        }),
        correlation_uuid: format!("dg-remed-{n:06}").into_bytes(),
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{type_name}"),
            value,
        }),
        external_origin: "eve-client".into(),
        application_instance_uuid: b"dg-remediation-01".to_vec(),
        authoritative_context: None,
        trace_context: None,
    };
    let rep = ctx
        .dispatch_rpc(
            sess,
            "publicGatewaySvc",
            None,
            "SendRequest",
            &[PyRep::Bytes(req.encode_proto())],
            &HashMap::new(),
            None,
        )
        .await
        .expect("SendRequest");
    extract_response_proto(&rep)
}

fn make_uuid_request(uuid: [u8; 16]) -> Vec<u8> {
    let mut id_bytes = Vec::new();
    encode_bytes_field(1, &uuid, &mut id_bytes);
    let mut out = Vec::new();
    encode_bytes_field(1, &id_bytes, &mut out);
    out
}

fn drain_notices(rx: &mut Receiver<EvePublicNotice>) -> Vec<GoogleAny> {
    let mut out = Vec::new();
    while let Ok(n) = rx.try_recv() {
        if let Some(p) = n.payload {
            out.push(p);
        }
    }
    out
}

#[tokio::test]
async fn test_pve_and_quasar_daily_goals_sde_seeding_and_gameplay_progression() {

    let reg = QuasarDescriptorRegistry::open_default().expect("descriptor registry");
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let char_id = 90_000_001u32;
    ctx.db.with_mut_snapshot(|s| {
        s.characters
            .get_mut(&(char_id as i64))
            .expect("char 90_000_001")
            .corporation_id = 98_000_001;
    });
    let mut sess = SessionState::new(11_101);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id as i64);
    sess.corporation_id = Some(98_000_001);
    sess.solar_system_id = Some(30_000_142);
    sess.station_id = Some(60_003_760);
    sess.role = eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;

    // 1. Out-of-the-box ServerContext seeds all 6 V24 AIR Daily Operations from contributionmethods.fsdbinary
    let methods = ctx
        .sde
        .contribution_methods()
        .expect("SDE contribution_methods must load from contributionmethods.fsdbinary");
    for key in [
        "KillNPC",
        "MineOre",
        "ScanSignature",
        "SpaceJump",
        "ManufactureItem",
        "DamageShip",
    ] {
        let entry = methods.get(key).unwrap_or_else(|| {
            panic!(
                "SDE contribution_methods missing key {key}; available keys: {:?}",
                methods.keys().collect::<Vec<_>>()
            )
        });
        assert!(
            entry.get("titleID").and_then(|v| v.as_u64()).unwrap_or(0) > 0,
            "SDE contribution_methods[{key}] missing positive titleID"
        );
    }
    let catalog_ids: HashMap<&str, u32> = ctx
        .sde
        .daily_goal_catalog
        .iter()
        .map(|entry| (entry.label.as_str(), entry.message_id))
        .collect();
    let expected_titles: Vec<u32> = [
        "DestroyNoncapsuleers_name",
        "MineOre_name",
        "ScanSignatures_name",
        "JumpGoal_name",
        "ManufactureItem_name",
        "DamageCapsuleers_name",
        "DailyCompletionBonus_name",
    ]
    .into_iter()
    .map(|label| {
        *catalog_ids
            .get(label)
            .unwrap_or_else(|| panic!("SDE daily_goal_catalog missing {label}"))
    })
    .collect();

    let (initial_isk, initial_sp, initial_em, initial_corp_em) = ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&(char_id as i64)];
        (
            ch.balance.0,
            ch.free_skill_points,
            ch.loyalty_points.get(&1_000_419).copied().unwrap_or(0),
            s.corp_lp_balances.get(&(98_000_001, 1_000_419)).copied().unwrap_or(0),
        )
    });

    let inspect_active_day = |ctx_ref: &ServerContext, fields: &[&WireField], seen_titles: &mut Vec<u32>| {
        // Inspect active daily goals via local manager + wire responses cleanly.
        let goals = ctx_ref.quasar_gateway.progression.daily_goals.get_or_init_goals_at(char_id, ctx_ref.now_unix());
        assert_eq!(fields.len(), 6, "Must expose 5 regular goals (4 career paths + 1 General) + 1 DailyBonus");
        assert_eq!(goals.len(), 6);
        let mut reg_careers: Vec<u32> = goals.iter().filter(|g| g.template.category != 6).map(|g| g.template.career).collect();
        reg_careers.sort_unstable();
        assert_eq!(reg_careers, vec![0, 1, 2, 3, 4], "Regular daily goals must cover careers 0..=4 without duplicates");
        let _ = seen_titles;
        goals
    };

    let day0_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCurrentRequest", Vec::new()).await;
    assert_eq!(day0_rsp.status_code, STATUS_OK);
    let day0_wm = WireMessage::decode(&day0_rsp.payload.unwrap().value).expect("decode day0 GetAllCurrentResponse");
    let day0_fields: Vec<&WireField> = day0_wm.fields.iter().filter(|f| f.field_number == 1).collect();

    let mut seen_title_ids = Vec::new();
    let day0_goals = inspect_active_day(&ctx, &day0_fields, &mut seen_title_ids);
    assert!(day0_goals.iter().any(|g| g.template.category == 2), "Day 0 (even day_bucket) must activate MineOre");
    assert!(day0_goals.iter().any(|g| g.template.category == 7), "Day 0 must include DamageShip (Soldier of Fortune)");
    for g in &day0_goals {
        let get_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetRequest", make_uuid_request(g.uuid)).await;
        assert_eq!(get_rsp.status_code, STATUS_OK);
        let get_dyn = reg.decode_dynamic("eve_public.dailygoal.api.GetResponse", &get_rsp.payload.unwrap().value).expect("decode Day 0 GetResponse");
        if let Some(DynamicValue::Message(attrs)) = get_dyn.get(1) {
            if let Some(DynamicValue::Message(name_msg)) = attrs.get(1) {
                if let Some(DynamicValue::Uint32(title_id)) = name_msg.get(1) {
                    seen_title_ids.push(*title_id);
                }
            }
            if g.template.category == 3 {
                if let Some(DynamicValue::Message(desc_msg)) = attrs.get(2) {
                    assert_ne!(
                        desc_msg.get(1),
                        Some(&DynamicValue::Uint32(697_689)),
                        "ScanSignature must not carry Scan15_description"
                    );
                }
            }
        }
        let expected_earnings = if g.template.category == 6 { 1 } else { 2 };
        assert!(
            matches!(get_dyn.get(4), Some(DynamicValue::Repeated(v)) if v.len() == expected_earnings),
            "Daily goal category {} must carry {expected_earnings} Earning entries (ISK+EM for regular, SP for bonus)",
            g.template.category
        );
    }

    // Complete MineOre on Day 0 when MineOre is the active Industrialist slot
    eve_server::services::space_mining_harvest::dispatch_mining_gameplay_events(
        &ctx,
        char_id as i64,
        2_000,
        30_000_142,
        1230,
    );
    let day0_after_mine = ctx.quasar_gateway.progression.daily_goals.get_or_init_goals_at(char_id, ctx.now_unix());
    assert!(
        day0_after_mine.iter().find(|g| g.template.category == 2).unwrap().completed,
        "MineOre must complete via live mining event on Day 0"
    );

    // Advance one day (Day 1, odd day_bucket) so Industrialist rotates cleanly to ManufactureItem
    ctx.advance_virtual_clock(86_400);
    let all_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCurrentRequest", Vec::new()).await;
    assert_eq!(all_rsp.status_code, STATUS_OK);
    let wm = WireMessage::decode(&all_rsp.payload.unwrap().value).expect("decode GetAllCurrentResponse");
    let goal_fields: Vec<&WireField> = wm.fields.iter().filter(|f| f.field_number == 1).collect();
    let day1_goals = inspect_active_day(&ctx, &goal_fields, &mut seen_title_ids);
    assert!(day1_goals.iter().any(|g| g.template.category == 5), "Day 1 (odd day_bucket) must activate ManufactureItem");
    assert!(!day1_goals.iter().any(|g| g.template.category == 2), "MineOre must rotate out on Day 1 when ManufactureItem is active");

    let mut uuids = Vec::new();
    for f in &goal_fields {
        let goal_dyn = reg
            .decode_dynamic(
                "eve_public.dailygoal.api.GetAllCurrentResponse.Goal",
                f.value.as_bytes().unwrap(),
            )
            .expect("decode GetAllCurrentResponse.Goal");
        let Some(DynamicValue::Message(id_dyn)) = goal_dyn.get(1) else {
            panic!("missing Goal.id");
        };
        let Some(DynamicValue::Bytes(b)) = id_dyn.get(1) else {
            panic!("missing uuid bytes");
        };
        let mut arr = [0u8; 16];
        arr.copy_from_slice(b);
        uuids.push(arr);
    }

    // Verify GetRequest decodes real V24 localization titleIDs & Paragon assigner 1_000_419
    for uuid in &uuids {
        let get_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetRequest", make_uuid_request(*uuid)).await;
        assert_eq!(get_rsp.status_code, STATUS_OK);
        let get_dyn = reg
            .decode_dynamic("eve_public.dailygoal.api.GetResponse", &get_rsp.payload.unwrap().value)
            .expect("decode GetResponse");
        let Some(DynamicValue::Message(attrs)) = get_dyn.get(1) else {
            panic!("missing goal Attributes");
        };
        let Some(DynamicValue::Message(name_msg)) = attrs.get(1) else {
            panic!("missing name_message");
        };
        let Some(DynamicValue::Uint32(title_id)) = name_msg.get(1) else {
            panic!("missing title_id");
        };
        seen_title_ids.push(*title_id);
        let Some(DynamicValue::Message(assigner_msg)) = attrs.get(4) else {
            panic!("missing assigner");
        };
        assert_eq!(assigner_msg.get(1), Some(&DynamicValue::Uint32(1_000_419)));
    }
    for expected_title in expected_titles {
        assert!(
            seen_title_ids.contains(&expected_title),
            "Missing SDE daily goal titleID {expected_title} in {seen_title_ids:?}"
        );
    }

    // Subscribe to publicGatewaySvc for ProgressedNotice, CompletedNotice, and RedeemedNotice
    ctx.dispatch_rpc(&mut sess, "publicGatewaySvc", None, "Subscribe", &[], &HashMap::new(), None)
        .await
        .expect("Subscribe");
    let mut rx = ctx
        .quasar_gateway
        .take_stream_receiver(sess.session_id)
        .expect("take_stream_receiver");
    let _ = drain_notices(&mut rx);

    // 2. Trigger real gameplay pathways on Day 1:
    // (a) ScanSignature (target = 5)
    for sig_id in 800_001..=800_005 {
        ctx.mark_signature_scanned(char_id as i64, 30_000_142, sig_id);
    }
    let notices_scan = drain_notices(&mut rx);
    assert!(
        notices_scan
            .iter()
            .any(|n| n.normalized_type_name() == "eve_public.dailygoal.api.ProgressedNotice"),
        "ScanSignature must emit ProgressedNotice"
    );
    assert!(
        notices_scan
            .iter()
            .any(|n| n.normalized_type_name() == "eve_public.dailygoal.api.CompletedNotice"),
        "Completing ScanSignature target must emit CompletedNotice"
    );

    // (b) ManufactureItem (target = 1 job delivered via industryManager.CompleteJob)
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            990_001,
            InventoryItemRecord {
                item_id: 990_001,
                type_id: 691,
                owner_id: char_id as i64,
                location_id: 60_003_760,
                flag: InventoryFlag::Locked,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.industry_jobs.insert(
            77_001,
            IndustryJobRecord {
                job_id: 77_001,
                installer_id: char_id as i64,
                facility_id: 60_003_760,
                blueprint_item_id: 990_001,
                blueprint_type_id: 691,
                product_type_id: 587,
                activity_id: 1,
                runs: 1,
                duration_seconds: 60,
                start_unix: now.saturating_sub(120),
                status: "Active".to_string(), ..Default::default() },
        );
    });
    ctx.dispatch_rpc(
        &mut sess,
        "industryManager",
        None,
        "CompleteJob",
        &[PyRep::Integer(77_001)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("CompleteJob manufacturing");
    let _ = drain_notices(&mut rx);

    // (c) DestroyNPC (1 NPC kill -> partial progress 1/25)
    let _ = ctx
        .systems
        .wake_for_gm_command_async(30_000_142, "test_setup")
        .await
        .expect("wake Jita");
    let npc_ball = eve_server::services::combat_crimewatch::combat_npc_ai::spawn_specialized_npc_entity(
        &ctx,
        30_000_142,
        10035,
        "BeltRat",
        1,
        Default::default(),
    )
    .await;
    eve_server::services::combat_crimewatch::combat_npc_ai::destroy_specialized_npc_and_queue_bounty(
        &ctx,
        30_000_142,
        npc_ball,
        char_id as i64,
    )
    .await;
    let _ = drain_notices(&mut rx);

    // 3. Verify 3 completed goals on Day 1 (ScanSignature, ManufactureItem, DailyBonus) and 1 incomplete goal (DestroyNPC)
    let comp_rsp = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.dailygoal.api.GetAllCompletedWithEntitlementsRequest",
        Vec::new(),
    )
    .await;
    assert_eq!(comp_rsp.status_code, STATUS_OK);
    let comp_wm = WireMessage::decode(&comp_rsp.payload.unwrap().value).expect("decode completed");
    assert_eq!(comp_wm.fields.iter().filter(|f| f.field_number == 1).count(), 3);

    let goals_now = ctx.quasar_gateway.progression.daily_goals.get_or_init_goals(char_id);
    let combat_goal = goals_now.iter().find(|g| g.template.category == 1).unwrap();
    let scan_goal = goals_now.iter().find(|g| g.template.category == 3).unwrap();
    assert_eq!(combat_goal.current_progress, 1);
    assert!(!combat_goal.completed);
    assert!(scan_goal.completed && !scan_goal.claimed);

    // Negative check: redeeming incomplete DestroyNPC goal fails with 403 Forbidden
    let bad_redeem = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.dailygoal.api.RedeemRequest",
        make_uuid_request(combat_goal.uuid),
    )
    .await;
    assert_eq!(bad_redeem.status_code, STATUS_FORBIDDEN);

    // Positive RedeemRequest on ScanSignature -> credits ISK & EverMarks and emits RedeemedNotice
    let redeem_rsp = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.dailygoal.api.RedeemRequest",
        make_uuid_request(scan_goal.uuid),
    )
    .await;
    assert_eq!(redeem_rsp.status_code, STATUS_OK);
    let notices_redeem = drain_notices(&mut rx);
    assert!(
        notices_redeem
            .iter()
            .any(|n| n.normalized_type_name() == "eve_public.dailygoal.api.RedeemedNotice"),
        "RedeemRequest must emit RedeemedNotice"
    );

    // Negative check: double-redeeming already-claimed goal fails with 403 Forbidden
    let dup_redeem = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.dailygoal.api.RedeemRequest",
        make_uuid_request(scan_goal.uuid),
    )
    .await;
    assert_eq!(dup_redeem.status_code, STATUS_FORBIDDEN);

    // RedeemAllRequest claims the remaining completed goals (ManufactureItem + DailyBonus)
    let redeem_all_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.RedeemAllRequest", Vec::new()).await;
    assert_eq!(redeem_all_rsp.status_code, STATUS_OK);

    let (after_isk, after_sp, after_em, after_corp_em) = ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&(char_id as i64)];
        (
            ch.balance.0,
            ch.free_skill_points,
            ch.loyalty_points.get(&1_000_419).copied().unwrap_or(0),
            s.corp_lp_balances.get(&(98_000_001, 1_000_419)).copied().unwrap_or(0),
        )
    });
    // 2 individual goals on Day 1 x (500,000 ISK + 500 EM) = 1,000,000 ISK + 1,000 EM; DailyBonus awards 10,000 SP (0 ISK/0 EM).
    assert_eq!(after_isk, initial_isk + IskCents::from_isk(1_000_000).0);
    assert_eq!(after_em, initial_em + 1_000);
    assert_eq!(after_corp_em, initial_corp_em + 1_000);
    assert!((after_sp - (initial_sp + 10_000.0)).abs() < 1e-6);
    assert_eq!(
        ctx.quasar_gateway
            .progression
            .daily_goals
            .get_monthly_progress(char_id, ctx.db.clock().now_unix_secs())
            .steps_completed,
        1
    );

    // 4. Advance virtual clock by 86,400s (next 11:00 UTC downtime bucket) -> daily goals reset cleanly
    ctx.advance_virtual_clock(86_400);
    let next_day_goals = ctx.quasar_gateway.progression.daily_goals.get_or_init_goals(char_id);
    assert_eq!(next_day_goals.len(), 6);
    assert!(next_day_goals
        .iter()
        .all(|g| g.current_progress == 0 && !g.completed && !g.claimed));
}

#[tokio::test]
async fn test_daily_goals_reset_at_1100_utc_downtime_not_midnight() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    // Advance to 23:59:00 UTC on the next UTC day
    let next_utc_midnight = (ctx.now_unix() / 86_400 + 1) * 86_400;
    let t_2359_utc = next_utc_midnight + 86_340;
    ctx.advance_virtual_clock(t_2359_utc - ctx.now_unix());

    let char_id = 90_000_002u32;
    let mut sess = SessionState::new(11_102);
    sess.user_id = Some(2);
    sess.character_id = Some(char_id as i64);
    sess.corporation_id = Some(98_000_001);
    sess.solar_system_id = Some(30_000_142);
    sess.station_id = Some(60_003_760);
    sess.role = eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;

    let goals_init = ctx
        .quasar_gateway
        .progression
        .daily_goals
        .get_or_init_goals_at(char_id, ctx.now_unix());
    assert_eq!(goals_init.len(), 6);
    let scan_uuid = goals_init.iter().find(|g| g.template.category == 3).unwrap().uuid;

    // Progress & claim ScanSignature at 23:59 UTC
    ctx.quasar_gateway
        .progression
        .daily_goals
        .add_progress(char_id, &scan_uuid, 5, ctx.now_unix());
    let redeem_rsp = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.dailygoal.api.RedeemRequest",
        make_uuid_request(scan_uuid),
    )
    .await;
    assert_eq!(redeem_rsp.status_code, STATUS_OK);
    // char 90_000_002 belongs to NPC corp 1_000_045 (< 98_000_000): pilot keeps 500 EM, NPC corp stays 0 EM
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.characters[&(char_id as i64)]
                .loyalty_points
                .get(&1_000_419)
                .copied()
                .unwrap_or(0),
            500
        );
        assert_eq!(s.corp_lp_balances.get(&(1_000_045, 1_000_419)).copied().unwrap_or(0), 0);
    });

    // Advance 120s to 00:01 UTC (2026-01-02 00:01:00 UTC): must NOT reset across 00:00 UTC
    ctx.advance_virtual_clock(120);
    let goals_0001 = ctx
        .quasar_gateway
        .progression
        .daily_goals
        .get_or_init_goals_at(char_id, ctx.now_unix());
    let scan_0001 = goals_0001.iter().find(|g| g.uuid == scan_uuid).unwrap();
    assert!(scan_0001.claimed, "daily goal must NOT reset at 00:00 UTC");
    assert_eq!(scan_0001.current_progress, 5);

    // Advance to 10:59 UTC (10h 58m = 39_480s later): still same downtime bucket, must NOT reset
    ctx.advance_virtual_clock(39_480);
    let goals_1059 = ctx
        .quasar_gateway
        .progression
        .daily_goals
        .get_or_init_goals_at(char_id, ctx.now_unix());
    let scan_1059 = goals_1059.iter().find(|g| g.uuid == scan_uuid).unwrap();
    assert!(scan_1059.claimed, "daily goal must NOT reset before 11:00 UTC downtime");

    // Advance 120s to 11:01 UTC: crosses 11:00 UTC downtime -> MUST reset
    ctx.advance_virtual_clock(120);
    let goals_1101 = ctx
        .quasar_gateway
        .progression
        .daily_goals
        .get_or_init_goals_at(char_id, ctx.now_unix());
    let scan_1101 = goals_1101.iter().find(|g| g.uuid == scan_uuid).unwrap();
    assert!(!scan_1101.claimed, "daily goal MUST reset after 11:00 UTC downtime");
    assert!(!scan_1101.completed);
    assert_eq!(scan_1101.current_progress, 0);
}
