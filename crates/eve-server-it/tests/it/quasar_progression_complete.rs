//! Integration acceptance tests for Quasar Character & Progression services.
//!
//! Validates public gateway routing, request execution, persistence, and notice publication across:
//! - Daily Goals (`feat:quasar.dailygoal`)
//! - Career Program (`feat:quasar.career`)
//! - Achievements & Milestones
//! - Skills, Skill Plans, Injectors & Implants
//! - Community Progression Tracks, Tales & Goals

use eve_machonet::SessionState;
use eve_proto::quasar::{
    encode_bytes_field, encode_string_field, encode_varint_field, EvePublicNotice,
    EvePublicRequest, EvePublicResponse, GoogleAny, GoogleTimestamp, QuasarMessage, WireField,
    WireMessage, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_proto::PyRep;
use eve_server::quasar_gateway::{STATUS_NOT_IMPLEMENTED, STATUS_OK};
use eve_server::router::ServerContext;
use std::collections::HashMap;
use tokio::sync::mpsc::Receiver;

pub fn extract_response_proto(rep: &PyRep) -> EvePublicResponse {
    if let PyRep::KeyVal(entries) = rep {
        for (k, v) in entries {
            if k == "response_proto" {
                if let PyRep::Bytes(b) = v {
                    return EvePublicResponse::decode_proto(b)
                        .expect("decode EvePublicResponse from response_proto");
                }
            }
        }
    }
    panic!("Expected KeyVal containing response_proto, got {rep:?}");
}

pub fn build_sess(sid: u64, cid: u32, corp_id: u32) -> SessionState {
    let mut sess = SessionState::new(sid);
    sess.user_id = Some(1);
    sess.character_id = Some(cid as i64);
    sess.corporation_id = Some(corp_id as i64);
    sess.solar_system_id = Some(30_000_142);
    sess.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;
    sess
}

pub async fn quasar_rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    type_url: &str,
    payload_value: Vec<u8>,
) -> EvePublicResponse {
    let empty_kw = HashMap::new();
    static CORR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = CORR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut corr = b"prog-test-".to_vec();
    corr.extend_from_slice(&seq.to_be_bytes());
    let req = EvePublicRequest {
        issued: Some(GoogleTimestamp {
            seconds: ctx.now_unix() as i64,
            nanos: 0,
        }),
        correlation_uuid: corr,
        payload: Some(GoogleAny {
            type_url: if type_url.starts_with(TYPE_GOOGLEAPIS_PREFIX) {
                type_url.to_string()
            } else {
                format!("{TYPE_GOOGLEAPIS_PREFIX}{type_url}")
            },
            value: payload_value,
        }),
        external_origin: "eve-client".into(),
        application_instance_uuid: b"app-test-inst-01".to_vec(),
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
            &empty_kw,
            None,
        )
        .await
        .expect("SendRequest");
    extract_response_proto(&rep)
}

fn drain_notices(rx: &mut Receiver<EvePublicNotice>) -> Vec<EvePublicNotice> {
    let mut out = Vec::new();
    for _ in 0..1024 {
        match rx.try_recv() {
            Ok(msg) => out.push(msg),
            Err(_) => break,
        }
    }
    out
}

fn make_uuid_request(uuid: [u8; 16]) -> Vec<u8> {
    let (mut out, mut id_bytes) = (Vec::new(), Vec::new());
    encode_bytes_field(1, &uuid, &mut id_bytes);
    encode_bytes_field(1, &id_bytes, &mut out);
    out
}

fn make_admin_progress(uuid: [u8; 16], delta: u64) -> Vec<u8> {
    let mut out = make_uuid_request(uuid);
    encode_varint_field(3, delta, &mut out);
    out
}

fn make_char_field(field_num: u32, char_id: u32) -> Vec<u8> {
    let (mut out, mut cb) = (Vec::new(), Vec::new());
    encode_varint_field(1, char_id as u64, &mut cb);
    encode_bytes_field(field_num, &cb, &mut out);
    out
}

fn make_id_request(_id: u32) -> Vec<u8> {
    Vec::new()
}

// ============================================================================
// 1. Daily Goals Acceptance Test
// ============================================================================

#[tokio::test]
async fn quasar_daily_goals_lifecycle_and_rewards() {
    // parity: quasar:eveProto/generated/eve_public/dailygoal/api/admin/admin_pb2.pyj
    eve_testkit::attest(&[
        "quasar:eveProto/generated/eve_public/dailygoal/api/admin/admin_pb2.pyj",
    ]);

    let reg = eve_proto::quasar::QuasarDescriptorRegistry::open_default().expect("descriptor registry");
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = crate::common::gateway_session(&ctx, 10_001, 90_000_001, Some(98_000_001), true);
    let empty_kw = HashMap::new();

    // ServerContext seeds 6 SDE-backed AIR Daily Operations + 1 DailyBonus from evomu_sde.sqlite out of the box
    let sde_tpls = ctx.quasar_gateway.progression.daily_goals.get_templates();
    assert_eq!(sde_tpls.len(), 7, "ServerContext must seed 6 SDE daily operations + 1 daily bonus goal");
    assert!(sde_tpls.iter().all(|t| t.name_message_id > 0 && t.description_message_id > 0));

    // Subscribe session to publicGatewaySvc for notice delivery
    ctx.dispatch_rpc(&mut sess, "publicGatewaySvc", None, "Subscribe", &[], &empty_kw, None)
        .await
        .expect("Subscribe");
    let mut stream_rx = ctx
        .quasar_gateway
        .take_stream_receiver(sess.session_id)
        .expect("take_stream_receiver");

    let (initial_isk, initial_free_sp) = ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&90_000_001];
        (ch.balance.0, ch.free_skill_points)
    });

    // 1. Query current daily goals via eve_public.dailygoal.api.GetAllCurrentRequest (repeated Goal goals = 1)
    let rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCurrentRequest", Vec::new()).await;
    assert_eq!(rsp.status_code, STATUS_OK);
    let payload = rsp.payload.expect("payload present");
    assert!(payload.type_url.contains("GetAllCurrentResponse"));

    let wm = WireMessage::decode(&payload.value).expect("decode WireMessage");
    let goal_entries: Vec<&WireField> = wm.fields.iter().filter(|f| f.field_number == 1).collect();
    assert_eq!(goal_entries.len(), 6, "6 active SDE daily goals (5 per-career/general daily + 1 bonus) must populate on startup");

    // Target active combat daily goal (#1 KillNPC) and active mining goal (#2 MineOre on pinned even day_bucket)
    let active_goals = ctx.quasar_gateway.progression.daily_goals.get_or_init_goals(90_000_001);
    let target_tpl = &active_goals.iter().find(|g| g.template.category == 1).expect("active KillNPC goal").template;
    let second_tpl = &active_goals.iter().find(|g| g.template.category == 2).expect("active MineOre goal on even day").template;
    let target_uuid = target_tpl.uuid;
    let target_goal_count = target_tpl.target;
    let second_uuid = second_tpl.uuid;
    assert!(goal_entries.iter().any(|f| {
        reg.decode_dynamic(
            "eve_public.dailygoal.api.GetAllCurrentResponse.Goal",
            f.value.as_bytes().unwrap(),
        )
        .ok()
        .and_then(|m| match m.get(1) {
            Some(eve_proto::quasar::DynamicValue::Message(id_msg)) => match id_msg.get(1) {
                Some(eve_proto::quasar::DynamicValue::Bytes(b)) => Some(b.as_slice() == target_uuid),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(false)
    }));

    // Full goal definition + progress + earnings decoded via GetRequest -> GetResponse
    let get_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetRequest", make_uuid_request(target_uuid)).await;
    assert_eq!(get_rsp.status_code, STATUS_OK);
    let get_dyn = reg.decode_dynamic("eve_public.dailygoal.api.GetResponse", &get_rsp.payload.unwrap().value).expect("decode GetResponse");
    assert!(matches!(get_dyn.get(4), Some(eve_proto::quasar::DynamicValue::Repeated(items)) if items.len() == 2), "Regular goal GetResponse carries ISK + EverMarks Earning entries");
    let bonus_uuid = eve_server::services::quasar_daily_goals::default_daily_bonus_template().uuid;
    let bonus_get_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetRequest", make_uuid_request(bonus_uuid)).await;
    assert_eq!(bonus_get_rsp.status_code, STATUS_OK);
    let bonus_dyn = reg.decode_dynamic("eve_public.dailygoal.api.GetResponse", &bonus_get_rsp.payload.unwrap().value).expect("decode bonus GetResponse");
    assert!(matches!(bonus_dyn.get(4), Some(eve_proto::quasar::DynamicValue::Repeated(items)) if items.len() == 1), "DailyBonus GetResponse carries 10,000 SP Earning entry");

    // 2. PayForCompletionRequest on DailyBonus (no paid completion allowed) must return STATUS_PRECONDITION_FAILED
    let no_cost_pay = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.PayForCompletionRequest", make_uuid_request(bonus_uuid)).await;
    assert_eq!(no_cost_pay.status_code, eve_server::quasar_gateway::STATUS_PRECONDITION_FAILED);

    // 3. Verify unprivileged session is rejected on .admin. endpoint, then progress via real NPC kill + GM session
    let mut unpriv_sess = sess.clone();
    unpriv_sess.role = 0;
    let unpriv_rsp = quasar_rpc(&ctx, &mut unpriv_sess, "eve_public.dailygoal.api.admin.ProgressRequest", make_admin_progress(target_uuid, 2)).await;
    assert_eq!(unpriv_rsp.status_code, eve_server::quasar_gateway::STATUS_FORBIDDEN);

    let _ = ctx
        .systems
        .wake_for_gm_command_async(30_000_142, "test_setup")
        .await
        .expect("wake Jita");
    let npc_ball = eve_server::services::combat_crimewatch::combat_npc_ai::spawn_specialized_npc_entity(&ctx, 30_000_142, 10035, "BeltRat", 1, Default::default()).await;
    eve_server::services::combat_crimewatch::combat_npc_ai::destroy_specialized_npc_and_queue_bounty(&ctx, 30_000_142, npc_ball, 90_000_001).await;
    assert_eq!(ctx.quasar_gateway.progression.daily_goals.get_or_init_goals(90_000_001).iter().find(|g| g.uuid == target_uuid).unwrap().current_progress, 1, "NPC kill must increment combat daily goal progress");
    let prog_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.admin.ProgressRequest", make_admin_progress(target_uuid, 1)).await;
    assert_eq!(prog_rsp.status_code, STATUS_OK);

    // 4. Complete goal #1 by adding remaining progress and verify decoded notices + GetAllCompletedWithEntitlementsResponse & GetAllWithRewardsResponse
    let remaining = target_goal_count.saturating_sub(2).max(1);
    let comp_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.admin.ProgressRequest", make_admin_progress(target_uuid, remaining)).await;
    assert_eq!(comp_rsp.status_code, STATUS_OK);
    let notifs = drain_notices(&mut stream_rx);
    let dg_prog = notifs
        .iter()
        .filter(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.dailygoal.api.ProgressedNotice")))
        .last()
        .expect("dailygoal ProgressedNotice emitted");
    let dg_prog_wm = WireMessage::decode(&dg_prog.payload.as_ref().unwrap().value).expect("decode ProgressedNotice");
    let dg_prog_id = WireMessage::decode(dg_prog_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(dg_prog_id.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_bytes()), Some(target_uuid.as_slice()));
    assert_eq!(dg_prog_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(target_goal_count));

    let dg_comp = notifs
        .iter()
        .find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.dailygoal.api.CompletedNotice")))
        .expect("dailygoal CompletedNotice emitted");
    let dg_comp_wm = WireMessage::decode(&dg_comp.payload.as_ref().unwrap().value).expect("decode CompletedNotice");
    let dg_comp_id = WireMessage::decode(dg_comp_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(dg_comp_id.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_bytes()), Some(target_uuid.as_slice()));

    let def_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCompletedWithEntitlementsRequest", Vec::new()).await;
    assert_eq!(def_rsp.status_code, STATUS_OK);
    let def_dyn = reg.decode_dynamic("eve_public.dailygoal.api.GetAllCompletedWithEntitlementsResponse", &def_rsp.payload.unwrap().value).unwrap();
    let Some(eve_proto::quasar::DynamicValue::Repeated(def_goals)) = def_dyn.get(1) else {
        panic!("expected repeated goals in GetAllCompletedWithEntitlementsResponse: {def_dyn:?}");
    };
    assert!(def_goals.iter().any(|g| {
        let eve_proto::quasar::DynamicValue::Message(gm) = g else {
            return false;
        };
        match gm.get(1) {
            Some(eve_proto::quasar::DynamicValue::Message(id_msg)) => {
                matches!(id_msg.get(1), Some(eve_proto::quasar::DynamicValue::Bytes(b)) if b.as_slice() == target_uuid)
            }
            _ => false,
        }
    }));

    let rew_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllWithRewardsRequest", Vec::new()).await;
    assert_eq!(rew_rsp.status_code, STATUS_OK);
    let rew_dyn = reg.decode_dynamic("eve_public.dailygoal.api.GetAllWithRewardsResponse", &rew_rsp.payload.unwrap().value).unwrap();
    assert!(matches!(rew_dyn.get(1), Some(eve_proto::quasar::DynamicValue::Repeated(items)) if !items.is_empty()), "Completed unclaimed goal must appear in GetAllWithRewardsResponse");

    // 5. Redeem goal #1: verify snapshot overflow rolls back claimed=false, then redeem atomically (double redeem rejected)
    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&90_000_001).unwrap().balance = eve_db::IskCents(i64::MAX - 10); });
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.RedeemRequest", make_uuid_request(target_uuid)).await.status_code, eve_server::quasar_gateway::STATUS_BAD_REQUEST);
    assert!(!ctx.quasar_gateway.progression.daily_goals.get_or_init_goals(90_000_001).iter().find(|g| g.uuid == target_uuid).unwrap().claimed, "Failed snapshot commit must roll back claimed=false");
    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&90_000_001).unwrap().balance = eve_db::IskCents(initial_isk); });
    let redeem_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.RedeemRequest", make_uuid_request(target_uuid)).await;
    assert_eq!(redeem_rsp.status_code, STATUS_OK);
    let double_redeem = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.RedeemRequest", make_uuid_request(target_uuid)).await;
    assert_eq!(double_redeem.status_code, eve_server::quasar_gateway::STATUS_FORBIDDEN);
    let redeem_notices = drain_notices(&mut stream_rx);
    let target_red_notice = redeem_notices
        .iter()
        .find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.dailygoal.api.RedeemedNotice")))
        .expect("RedeemedNotice for target_uuid");
    let target_red_dyn = reg
        .decode_dynamic("eve_public.dailygoal.api.RedeemedNotice", &target_red_notice.payload.as_ref().unwrap().value)
        .expect("decode target RedeemedNotice");
    let target_red_uuid = match target_red_dyn.get(1) {
        Some(eve_proto::quasar::DynamicValue::Message(id_m)) => match id_m.get(1) {
            Some(eve_proto::quasar::DynamicValue::Bytes(b)) => b.as_slice(),
            _ => panic!("expected redeemed target goal uuid bytes"),
        },
        other => panic!("expected redeemed target goal identifier, got {other:?}"),
    };
    assert_eq!(target_red_uuid, target_uuid.as_slice());

    let (final_isk, final_free_sp, has_dg_journal) = ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&90_000_001];
        let has_j = s.wallet_journal.iter().any(|e| e.character_id == 90_000_001 && e.entry_type == "DailyGoalReward" && e.amount == eve_db::IskCents::from_isk(500_000));
        (ch.balance.0, ch.free_skill_points, has_j)
    });
    assert_eq!(final_isk - initial_isk, eve_db::IskCents::from_isk(500_000).0, "Exact 500,000 ISK daily goal reward");
    assert_eq!(final_free_sp - initial_free_sp, 0.0, "Individual daily goal awards ISK + EverMarks (SP comes from DailyBonus)");
    assert!(has_dg_journal, "DailyGoalReward wallet journal entry must be recorded");

    // 6. Pay for completion on goal #2 (MineOre, which has completion_cost_evermarks = Some(2_500))
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&90_000_001).unwrap().loyalty_points.insert(1_000_419, 2_500);
    });
    let pay_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.PayForCompletionRequest", make_uuid_request(second_uuid)).await;
    assert_eq!(pay_rsp.status_code, STATUS_OK);
    let (em_after_pay, isk_after_pay) = ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&90_000_001];
        (ch.loyalty_points.get(&1_000_419).copied().unwrap_or(0), ch.balance.0)
    });
    assert_eq!(em_after_pay, 0, "PayForCompletionRequest must debit 2,500 EverMarks");
    assert_eq!(isk_after_pay, final_isk, "PayForCompletionRequest must not debit ISK");

    // 7. RedeemAll via eve_public.dailygoal.api.RedeemAllRequest (claims goal #2 ISK/EM + DailyBonus 10,000 SP)
    let redeem_all_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.RedeemAllRequest", Vec::new()).await;
    assert_eq!(redeem_all_rsp.status_code, STATUS_OK);
    let after_bonus_sp = ctx.db.with_snapshot(|s| s.characters[&90_000_001].free_skill_points);
    assert_eq!(after_bonus_sp - initial_free_sp, 10_000.0, "Completing 2 goals awards 10,000 SP via DailyBonus");
    assert_eq!(
        ctx.quasar_gateway
            .progression
            .daily_goals
            .get_monthly_progress(90_000_001, ctx.now_unix())
            .steps_completed,
        1,
        "Completing DailyBonus advances Monthly Progress Track by 1 step"
    );
    let post_notices = drain_notices(&mut stream_rx);
    let red_notice = post_notices.iter().find(|n| n.payload.as_ref().map(|p| p.type_url.ends_with("eve_public.dailygoal.api.RedeemedNotice")).unwrap_or(false)).expect("RedeemedNotice");
    let red_dyn = reg.decode_dynamic("eve_public.dailygoal.api.RedeemedNotice", &red_notice.payload.as_ref().unwrap().value).expect("decode RedeemedNotice");
    let red_uuid = match red_dyn.get(1) {
        Some(eve_proto::quasar::DynamicValue::Message(id_m)) => match id_m.get(1) {
            Some(eve_proto::quasar::DynamicValue::Bytes(b)) => b.as_slice(),
            _ => panic!("expected redeemed goal uuid bytes"),
        },
        other => panic!("expected redeemed goal identifier, got {other:?}"),
    };
    assert!(red_uuid == second_uuid.as_slice() || red_uuid == bonus_uuid.as_slice());

    // 8. eve.dailygoal.api.GetRequest & GetAllRequest + daily rollover reset across 86,400s boundary (persisted to DB)
    let eve_get_rsp = quasar_rpc(&ctx, &mut sess, "eve.dailygoal.api.GetRequest", make_uuid_request(target_uuid)).await;
    assert_eq!(eve_get_rsp.status_code, STATUS_OK);
    assert!(reg.decode_dynamic("eve.dailygoal.api.GetResponse", &eve_get_rsp.payload.unwrap().value).unwrap().get(1).is_some());
    let eve_all_rsp = quasar_rpc(&ctx, &mut sess, "eve.dailygoal.api.GetAllRequest", Vec::new()).await;
    assert_eq!(eve_all_rsp.status_code, STATUS_OK);
    assert!(matches!(reg.decode_dynamic("eve.dailygoal.api.GetAllResponse", &eve_all_rsp.payload.unwrap().value).unwrap().get(1), Some(eve_proto::quasar::DynamicValue::Repeated(v)) if v.len() >= 5));
    ctx.advance_secs(86_400);
    let reset_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCurrentRequest", Vec::new()).await;
    assert_eq!(reset_rsp.status_code, STATUS_OK);
    let reset_goals = ctx.quasar_gateway.progression.daily_goals.get_or_init_goals(90_000_001);
    assert!(reset_goals.iter().all(|g| g.current_progress == 0 && !g.completed && !g.claimed && g.day_bucket > 0), "Daily goals must reset after 86,400s day boundary");
    let persisted_blob = ctx.db.with_snapshot(|s| s.quasar_state_blobs["quasar_daily_goals"].clone());
    assert!(persisted_blob.contains("\"completed\":false") && !persisted_blob.contains("\"completed\":true"), "Rollover reset on GetAllCurrentRequest must persist to DB");
}

// ============================================================================
// 2. Career Program Acceptance Test
// ============================================================================

#[tokio::test]
async fn quasar_career_goals_paths_and_milestones() {
    // Exercises AIR Career Program goal progression, career paths, and milestone rewards.
    // parity: quasar:eveProto/generated/eve_public/career/goal/api/admin/requests_pb2.pyj
    eve_testkit::attest(&[
        "quasar:eveProto/generated/eve_public/career/goal/api/admin/requests_pb2.pyj",
    ]);

    let reg = eve_proto::quasar::QuasarDescriptorRegistry::open_default().expect("descriptor registry");
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    // Start on Day 0 (day_bucket 20832, even: MineOre active) so step 6 mines on Day 0 before step 7 advances +86_400s to Day 1 (odd: ManufactureItem active).
    let mut sess = crate::common::gateway_session(&ctx, 10_002, 90_000_001, Some(98_000_001), true);
    let empty_kw = HashMap::new();

    ctx.dispatch_rpc(&mut sess, "publicGatewaySvc", None, "Subscribe", &[], &empty_kw, None).await.expect("Subscribe");
    let mut stream_rx = ctx.quasar_gateway.take_stream_receiver(sess.session_id).expect("take_stream_receiver");

    // 1. Query career paths and goals via eve_public.career.goal.api.GetAllRequest
    let rsp = quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.GetAllRequest", Vec::new()).await;
    assert_eq!(rsp.status_code, STATUS_OK);
    let payload = rsp.payload.expect("payload present");
    assert_eq!(payload.normalized_type_name(), "eve_public.career.goal.api.GetAllResponse");
    let wm = WireMessage::decode(&payload.value).expect("decode GetAllResponse");
    assert!(wm.fields.iter().filter(|f| f.field_number == 1).count() >= 4, "Should return career goals for all 4 paths");
    let target_uuid = [0x43, 0x47, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

    // 2. Query definitions via eve_public.career.goal.api.GetDefinitionsRequest and decode via DescriptorRegistry
    let def_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.GetDefinitionsRequest", Vec::new()).await;
    assert_eq!(def_rsp.status_code, STATUS_OK);
    let def_payload = def_rsp.payload.expect("GetDefinitionsResponse payload");
    assert_eq!(def_payload.normalized_type_name(), "eve_public.career.goal.api.GetDefinitionsResponse");
    let def_dyn = reg.decode_dynamic("eve_public.career.goal.api.GetDefinitionsResponse", &def_payload.value).expect("decode GetDefinitionsResponse");
    let first_def_goal = match def_dyn.get(1) {
        Some(eve_proto::quasar::DynamicValue::Repeated(items)) => match &items[0] {
            eve_proto::quasar::DynamicValue::Message(m) => m,
            other => panic!("expected Goal message in Repeated, got {other:?}"),
        },
        other => panic!("expected Repeated Goal messages, got {other:?}"),
    };
    let first_attrs = match first_def_goal.get(2) {
        Some(eve_proto::quasar::DynamicValue::Message(m)) => m,
        other => panic!("expected Attributes message, got {other:?}"),
    };
    let name_seq = match first_attrs.get(1) {
        Some(eve_proto::quasar::DynamicValue::Message(m)) => match m.get(1) {
            Some(eve_proto::quasar::DynamicValue::Uint32(v)) => *v,
            other => panic!("expected uint32 name.sequential, got {other:?}"),
        },
        other => panic!("expected name Identifier, got {other:?}"),
    };
    assert!((601_356..=601_543).contains(&name_seq), "Attributes.name.sequential must be an authentic V24.01 localization message ID, got {name_seq}");
    let desc_seq = match first_attrs.get(2) {
        Some(eve_proto::quasar::DynamicValue::Message(m)) => match m.get(1) {
            Some(eve_proto::quasar::DynamicValue::Uint32(v)) => *v,
            other => panic!("expected uint32 description.sequential, got {other:?}"),
        },
        other => panic!("expected description Identifier, got {other:?}"),
    };
    assert!((601_544..=601_731).contains(&desc_seq), "Attributes.description.sequential must be an authentic V24.01 localization message ID, got {desc_seq}");
    let ui_anns: HashMap<String, String> = match first_attrs.get(6) {
        Some(eve_proto::quasar::DynamicValue::Repeated(items)) => items
            .iter()
            .filter_map(|it| match it {
                eve_proto::quasar::DynamicValue::Message(m) => {
                    let k = match m.get(1) {
                        Some(eve_proto::quasar::DynamicValue::String(s)) => s.clone(),
                        _ => return None,
                    };
                    let v = match m.get(2) {
                        Some(eve_proto::quasar::DynamicValue::String(s)) => s.clone(),
                        _ => String::new(),
                    };
                    Some((k, v))
                }
                _ => None,
            })
            .collect(),
        other => panic!("expected Repeated ui_annotations on Attributes, got {other:?}"),
    };
    for req_key in ["group", "subtype", "name", "description", "duration", "auraTextID", "order"] {
        assert!(
            ui_anns.get(req_key).is_some_and(|v| !v.is_empty()),
            "Attributes.ui_annotations must carry non-empty '{req_key}', got {ui_anns:?}"
        );
    }
    assert!(
        ui_anns["duration"].parse::<u32>().is_ok_and(|d| d > 0),
        "ui_annotations['duration'] must parse as a positive integer for V24 goal_definition.duration_text"
    );
    assert!(
        ui_anns["auraTextID"].parse::<u32>().is_ok_and(|id| id > 0),
        "ui_annotations['auraTextID'] must parse as a positive localization ID"
    );
    assert!(matches!(first_attrs.get(12), Some(eve_proto::quasar::DynamicValue::Repeated(v)) if v.len() == 1), "Attributes.rewards must carry ISK reward");

    // 3. Progress career goal via real NPC kill + admin.ProgressRequest; verify ProgressedNotice carries cumulative progress (2)
    let _ = ctx
        .systems
        .wake_for_gm_command_async(30_000_142, "test_setup")
        .await
        .expect("wake Jita");
    let npc_ball2 = eve_server::services::combat_crimewatch::combat_npc_ai::spawn_specialized_npc_entity(&ctx, 30_000_142, 10035, "BeltRat", 1, Default::default()).await;
    eve_server::services::combat_crimewatch::combat_npc_ai::destroy_specialized_npc_and_queue_bounty(&ctx, 30_000_142, npc_ball2, 90_000_001).await;
    assert_eq!(ctx.quasar_gateway.progression.career_goals.get_or_init_goals(90_000_001)[0].progress, 1, "NPC kill must increment Enforcer combat career goal progress");
    let _ = drain_notices(&mut stream_rx);
    let prog_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.admin.ProgressRequest", make_admin_progress(target_uuid, 1)).await;
    assert_eq!(prog_rsp.status_code, STATUS_OK);
    let admin_prog_notifs = drain_notices(&mut stream_rx);
    let admin_prog_wm = WireMessage::decode(&admin_prog_notifs.iter().find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.career.goal.api.ProgressedNotice"))).unwrap().payload.as_ref().unwrap().value).unwrap();
    assert_eq!(admin_prog_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(2), "ProgressedNotice field 2 must carry cumulative progress (2), not delta (1)");

    // 4. Verify admin target-character routing (90_000_002 vs caller 90_000_001), then complete 90_000_001's goal
    let mut admin_prog_other = make_admin_progress(target_uuid, 4);
    admin_prog_other.extend_from_slice(&make_char_field(3, 90_000_002));
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.admin.ProgressRequest", admin_prog_other).await.status_code, STATUS_OK);
    assert_eq!(ctx.quasar_gateway.progression.career_goals.get_or_init_goals(90_000_002)[0].progress, 4, "Admin ProgressRequest must advance target character 90_000_002");
    assert_eq!(ctx.quasar_gateway.progression.career_goals.get_or_init_goals(90_000_001)[0].progress, 2, "Caller 90_000_001 must remain at progress 2");
    let mut admin_comp_other = make_uuid_request(target_uuid);
    admin_comp_other.extend_from_slice(&make_char_field(2, 90_000_002));
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.admin.CompleteRequest", admin_comp_other).await.status_code, STATUS_OK);
    assert!(ctx.quasar_gateway.progression.career_goals.get_or_init_goals(90_000_002)[0].completed && !ctx.quasar_gateway.progression.career_goals.get_or_init_goals(90_000_001)[0].completed);
    let get_other = quasar_rpc(&ctx, &mut sess, "eve.career.goal.api.admin.GetAllByCharacterRequest", make_char_field(1, 90_000_002)).await;
    assert_eq!(get_other.status_code, STATUS_OK);

    let comp_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.admin.CompleteRequest", make_uuid_request(target_uuid)).await;
    assert_eq!(comp_rsp.status_code, STATUS_OK);
    let notifs = drain_notices(&mut stream_rx);
    let comp_not = notifs.iter().find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.career.goal.api.CompletedNotice"))).expect("CompletedNotice");
    let comp_wm = WireMessage::decode(&comp_not.payload.as_ref().unwrap().value).expect("decode CompletedNotice");
    assert_eq!(comp_wm.fields.len(), 1, "CompletedNotice schema only defines field 1 (goal)");

    // 5. Claim milestone reward: verify snapshot overflow rolls back claimed=false, then claim atomically
    ctx.quasar_gateway.progression.career_goals.on_gameplay_event(90_000_001, "combat", 20, &ctx.quasar_gateway);
    let orig_bal = ctx.db.with_snapshot(|s| s.characters[&90_000_001].balance);
    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&90_000_001).unwrap().balance = eve_db::IskCents(i64::MAX - 10); });
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.ClaimRewardRequest", make_uuid_request(target_uuid)).await.status_code, eve_server::quasar_gateway::STATUS_BAD_REQUEST);
    assert!(!ctx.quasar_gateway.progression.career_goals.get_or_init_goals(90_000_001)[0].claimed, "Failed snapshot commit must roll back career claimed=false");
    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&90_000_001).unwrap().balance = orig_bal; });
    let claim_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.ClaimRewardRequest", make_uuid_request(target_uuid)).await;
    assert_eq!(claim_rsp.status_code, STATUS_OK);
    let _ = drain_notices(&mut stream_rx);

    // 6. Gameplay-path integration: mining harvest advances mining daily/career goals (not manufacturing) and emits ProgressedNotice
    eve_server::services::space_mining_harvest::deposit_mined_ore_and_record_ledger(
        &ctx, 90_000_001, 100_000_000_101, 30_000_142, eve_db::InventoryFlag::Cargo, 1230, 3,
    );
    let mine_notifs = drain_notices(&mut stream_rx);
    let cg_prog_not = mine_notifs.iter().find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.career.goal.api.ProgressedNotice"))).expect("career ProgressedNotice");
    let cg_prog_wm = WireMessage::decode(&cg_prog_not.payload.as_ref().unwrap().value).expect("decode career ProgressedNotice");
    let cg_not_id_wm = WireMessage::decode(cg_prog_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    let cg_not_uuid = cg_not_id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap();
    let mining_goal_uuid = [0x43, 0x47, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    assert_eq!(cg_not_uuid, &mining_goal_uuid, "Mining must progress Asteroid Mining goal");
    assert_eq!(cg_prog_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(3));
    let dg_prog_not = mine_notifs.iter().find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.dailygoal.api.ProgressedNotice"))).expect("daily ProgressedNotice");
    let dg_prog_wm = WireMessage::decode(&dg_prog_not.payload.as_ref().unwrap().value).expect("decode daily ProgressedNotice");
    assert_eq!(dg_prog_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(3));

    let after_mine_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.GetAllRequest", Vec::new()).await;
    let after_mine_wm = WireMessage::decode(&after_mine_rsp.payload.unwrap().value).unwrap();
    let find_goal_prog = |wm: &WireMessage, target_uuid: &[u8; 16]| -> u64 {
        for f in wm.fields.iter().filter(|f| f.field_number == 1) {
            let gw = WireMessage::decode(f.value.as_bytes().unwrap()).unwrap();
            let id_w = WireMessage::decode(gw.fields.iter().find(|x| x.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
            if id_w.fields.iter().find(|x| x.field_number == 1).and_then(|x| x.value.as_bytes()) == Some(target_uuid) {
                return gw.fields.iter().find(|x| x.field_number == 2).and_then(|x| x.value.as_varint()).unwrap_or(0);
            }
        }
        0
    };
    let scordite_goal_uuid = [0x43, 0x47, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
    let shuttle_goal_uuid = [0x43, 0x47, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6];
    let mfg_goal_uuid = [0x43, 0x47, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7];
    let scan_goal_uuid = [0x43, 0x47, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
    assert_eq!(find_goal_prog(&after_mine_wm, &mining_goal_uuid), 3, "Veldspar mining must progress Veldspar goal");
    assert_eq!(find_goal_prog(&after_mine_wm, &scordite_goal_uuid), 0, "Veldspar mining must NOT progress Scordite goal");
    assert_eq!(find_goal_prog(&after_mine_wm, &mfg_goal_uuid), 0, "Manufacturing goal must not advance from mining");
    assert_eq!(find_goal_prog(&after_mine_wm, &shuttle_goal_uuid), 0, "Shuttle goal must not advance from mining");

    // 7. Manufacturing job install must NOT advance manufacturing goals; job completion MUST advance both daily and career goals
    sess.station_id = Some(60_003_760);
    let inst_rep = ctx.dispatch_rpc(&mut sess, "industryManager", None, "InstallJob", &[PyRep::Integer(691), PyRep::Integer(1), PyRep::Integer(1)], &HashMap::new(), None).await.unwrap();
    let job_id = inst_rep.dict_get("jobID").and_then(|v| v.as_i64()).expect("jobID");
    assert!(drain_notices(&mut stream_rx).is_empty(), "Installing a manufacturing job must not emit goal notices");
    let after_inst_wm = WireMessage::decode(&quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.GetAllRequest", Vec::new()).await.payload.unwrap().value).unwrap();
    assert_eq!(find_goal_prog(&after_inst_wm, &mfg_goal_uuid), 0, "InstallJob must not advance manufacturing goal");

    ctx.advance_secs(86_400);
    ctx.dispatch_rpc(&mut sess, "industryManager", None, "CompleteJob", &[PyRep::Integer(job_id)], &HashMap::new(), None).await.unwrap();
    let mfg_notifs = drain_notices(&mut stream_rx);
    let mfg_cg_not = mfg_notifs
        .iter()
        .find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.career.goal.api.ProgressedNotice")))
        .expect("mfg career ProgressedNotice");
    let mfg_cg_wm = WireMessage::decode(&mfg_cg_not.payload.as_ref().unwrap().value).expect("decode mfg career ProgressedNotice");
    let mfg_cg_id_wm = WireMessage::decode(mfg_cg_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(mfg_cg_id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap(), &mfg_goal_uuid);
    assert_eq!(mfg_cg_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(1));
    let mfg_dg_not = mfg_notifs
        .iter()
        .find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.dailygoal.api.ProgressedNotice")))
        .expect("mfg daily ProgressedNotice");
    let mfg_dg_wm = WireMessage::decode(&mfg_dg_not.payload.as_ref().unwrap().value).expect("decode mfg daily ProgressedNotice");
    let mfg_dg_id_wm = WireMessage::decode(mfg_dg_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(mfg_dg_id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap().len(), 16);
    assert_eq!(mfg_dg_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(1));
    let after_comp_wm = WireMessage::decode(&quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.GetAllRequest", Vec::new()).await.payload.unwrap().value).unwrap();
    assert_eq!(find_goal_prog(&after_comp_wm, &mfg_goal_uuid), 1, "CompleteJob for Rifter (Frigate) must advance ManufactureFrigate to 1");
    assert_eq!(find_goal_prog(&after_comp_wm, &shuttle_goal_uuid), 0, "CompleteJob for Rifter must NOT advance ManufactureShuttle");
    assert_eq!(find_goal_prog(&after_comp_wm, &scan_goal_uuid), 0, "Exploration goal starts at 0 before scanning");

    // 8. Cosmic signature scan (100% probe resolution) advances Explorer daily and career goals (idempotent per signature), even if legacy persisted activity_kind was empty
    if let Some(goals) = ctx.quasar_gateway.progression.career_goals.character_career_goals.write().unwrap().get_mut(&90_000_001) {
        for g in goals.iter_mut() {
            g.def.activity_kind.clear();
        }
    }
    ctx.mark_signature_scanned(90_000_001, 30_000_142, 555_001);
    ctx.mark_signature_scanned(90_000_001, 30_000_142, 555_001);
    let scan_notifs = drain_notices(&mut stream_rx);
    let scan_cg_not = scan_notifs
        .iter()
        .find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.career.goal.api.ProgressedNotice")))
        .expect("scan career ProgressedNotice");
    let scan_cg_wm = WireMessage::decode(&scan_cg_not.payload.as_ref().unwrap().value).expect("decode scan career ProgressedNotice");
    let scan_cg_id_wm = WireMessage::decode(scan_cg_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(scan_cg_id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap(), &scan_goal_uuid);
    assert_eq!(scan_cg_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(1));
    let scan_dg_not = scan_notifs
        .iter()
        .find(|n| n.payload.as_ref().is_some_and(|p| p.type_url.ends_with("eve_public.dailygoal.api.ProgressedNotice")))
        .expect("scan daily ProgressedNotice");
    let scan_dg_wm = WireMessage::decode(&scan_dg_not.payload.as_ref().unwrap().value).expect("decode scan daily ProgressedNotice");
    let scan_dg_id_wm = WireMessage::decode(scan_dg_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(scan_dg_id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap().len(), 16);
    assert_eq!(scan_dg_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(1));
    let after_scan_wm = WireMessage::decode(&quasar_rpc(&ctx, &mut sess, "eve_public.career.goal.api.GetAllRequest", Vec::new()).await.payload.unwrap().value).unwrap();
    assert_eq!(find_goal_prog(&after_scan_wm, &scan_goal_uuid), 1, "Scanning signature must advance exploration goal once");

    // 9. Query progress via eve.character.career.goal.GetProgressRequest (missing goal UUID -> BAD_REQUEST; field 2 is goal Identifier)
    let bad_prog = quasar_rpc(&ctx, &mut sess, "eve.character.career.goal.GetProgressRequest", Vec::new()).await;
    assert_eq!(bad_prog.status_code, eve_server::quasar_gateway::STATUS_BAD_REQUEST);
    let (mut goal_id_b, mut prog_req_b) = (Vec::new(), Vec::new());
    encode_bytes_field(1, &target_uuid, &mut goal_id_b);
    encode_bytes_field(2, &goal_id_b, &mut prog_req_b);
    let prog_query = quasar_rpc(&ctx, &mut sess, "eve.character.career.goal.GetProgressRequest", prog_req_b).await;
    assert_eq!(prog_query.status_code, STATUS_OK);
    assert_eq!(prog_query.payload.as_ref().unwrap().normalized_type_name(), "eve.character.career.goal.GetProgressResponse");
}

// ============================================================================
// 4. Skills, Skill Plans, Injectors & Implants Acceptance Test
// ============================================================================

#[tokio::test]
async fn quasar_skills_plans_extractors_and_implants() {
    // parity: quasar:eveProto/generated/eve_public/skill/plan/plan_pb2.pyj, quasar:eveProto/generated/eve_public/character/skill/plan/plan_pb2.pyj, quasar:eveProto/generated/eve_public/character/skill/plan/milestone_pb2.pyj, quasar:eveProto/generated/eve_public/corporation/skill/plan/plan_pb2.pyj
    eve_testkit::attest(&[
        "quasar:eveProto/generated/eve_public/skill/plan/plan_pb2.pyj",
        "quasar:eveProto/generated/eve_public/character/skill/plan/plan_pb2.pyj",
        "quasar:eveProto/generated/eve_public/character/skill/plan/milestone_pb2.pyj",
        "quasar:eveProto/generated/eve_public/corporation/skill/plan/plan_pb2.pyj",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = crate::common::gateway_session(&ctx, 10_004, 90_000_001, Some(98_000_001), true);

    // Empty CreateRequest must be rejected with STATUS_BAD_REQUEST
    let bad_create = quasar_rpc(&ctx, &mut sess, "eve_public.skill.plan.CreateRequest", Vec::new()).await;
    assert_eq!(bad_create.status_code, eve_server::quasar_gateway::STATUS_BAD_REQUEST);

    // 1. Create personal skill plan via eve_public.skill.plan.CreateRequest
    let mut sp_attr = Vec::new();
    encode_string_field(1, "Starter Combat Plan", &mut sp_attr);
    let mut sp_create_val = Vec::new();
    encode_bytes_field(1, &sp_attr, &mut sp_create_val);
    let create_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.skill.plan.CreateRequest", sp_create_val).await;
    assert_eq!(create_rsp.status_code, STATUS_OK);
    let create_payload = create_rsp.payload.expect("create payload");
    assert_eq!(create_payload.normalized_type_name(), "eve_public.skill.plan.CreateResponse");
    let plan_wm = WireMessage::decode(&create_payload.value).expect("decode plan");
    let id_wm = WireMessage::decode(plan_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).expect("id_wm");
    let first_plan_uuid: [u8; 16] = id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap().try_into().unwrap();

    // 2. Query all personal skill plans
    let get_all_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.skill.plan.GetAllRequest", Vec::new()).await;
    assert_eq!(get_all_rsp.status_code, STATUS_OK);
    assert_eq!(get_all_rsp.payload.as_ref().unwrap().normalized_type_name(), "eve_public.skill.plan.GetAllResponse");

    let char_plan_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.GetAllRequest", Vec::new()).await;
    assert_eq!(char_plan_rsp.status_code, STATUS_OK);

    let bad_ms_all = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.GetAllRequest", Vec::new()).await;
    assert_eq!(bad_ms_all.status_code, eve_server::quasar_gateway::STATUS_BAD_REQUEST);
    let char_ms_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.GetAllRequest", make_uuid_request(first_plan_uuid)).await;
    assert_eq!(char_ms_rsp.status_code, STATUS_OK);

    let mut attr_bytes = Vec::new();
    encode_string_field(1, "Mining Doctrine", &mut attr_bytes);
    let mut req_b = Vec::new();
    let mut type_b = Vec::new();
    encode_varint_field(1, 3380, &mut type_b);
    encode_bytes_field(1, &type_b, &mut req_b);
    encode_varint_field(2, 4, &mut req_b);
    encode_bytes_field(2, &req_b, &mut attr_bytes);
    encode_string_field(3, "Core mining skills", &mut attr_bytes);
    let mut create_val = Vec::new();
    encode_bytes_field(1, &attr_bytes, &mut create_val);
    let char_create_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.CreateRequest", create_val.clone()).await;
    assert_eq!(char_create_rsp.status_code, STATUS_OK);

    let create_wm = WireMessage::decode(&char_create_rsp.payload.as_ref().unwrap().value).expect("decode CreateResponse");
    let id_wm = WireMessage::decode(create_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    let plan_uuid: [u8; 16] = id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap().try_into().unwrap();
    assert_ne!(plan_uuid, first_plan_uuid);

    // Verify SQLite reload preserves next_seq so newly created skill plans never collide with existing UUIDs
    let ctx_reloaded = crate::sp6_logoff_and_server_tick::persist_and_reopen_sqlite(&ctx, "skill_plans_seq");
    let after_reload_create = quasar_rpc(&ctx_reloaded, &mut sess, "eve_public.character.skill.plan.CreateRequest", create_val).await;
    assert_eq!(after_reload_create.status_code, STATUS_OK);
    let reload_wm = WireMessage::decode(&after_reload_create.payload.unwrap().value).unwrap();
    let reload_id_wm = WireMessage::decode(reload_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    let reload_uuid: [u8; 16] = reload_id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap().try_into().unwrap();
    assert_ne!(reload_uuid, first_plan_uuid, "Post-reload skill plan UUID must not collide with first plan");
    assert_ne!(reload_uuid, plan_uuid, "Post-reload skill plan UUID must not collide with second plan");

    let char_get_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.GetRequest", make_uuid_request(plan_uuid)).await;
    assert_eq!(char_get_rsp.status_code, STATUS_OK);
    let get_wm = WireMessage::decode(&char_get_rsp.payload.as_ref().unwrap().value).expect("decode GetResponse");
    let attr_wm = WireMessage::decode(get_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    let name_field = attr_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_str().unwrap().unwrap();
    assert_eq!(name_field, "Mining Doctrine");
    assert!(attr_wm.fields.iter().any(|f| f.field_number == 2), "Field 2 must contain skill requirements");
    let desc_field = attr_wm.fields.iter().find(|f| f.field_number == 3).unwrap().value.as_str().unwrap().unwrap();
    assert_eq!(desc_field, "Core mining skills");

    let mut sess2 = crate::common::gateway_session(&ctx, 102, 90_000_002, Some(98_000_001), true);
    let shared_rsp = quasar_rpc(&ctx, &mut sess2, "eve_public.character.skill.plan.GetSharedRequest", make_uuid_request(plan_uuid)).await;
    assert_eq!(shared_rsp.status_code, STATUS_OK);
    let shared_wm = WireMessage::decode(&shared_rsp.payload.as_ref().unwrap().value).expect("decode GetSharedResponse");
    let shared_attr_wm = WireMessage::decode(shared_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    let shared_name = shared_attr_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_str().unwrap().unwrap();
    assert_eq!(shared_name, "Mining Doctrine");
    assert!(shared_attr_wm.fields.iter().any(|f| f.field_number == 2));
    let shared_desc = shared_attr_wm.fields.iter().find(|f| f.field_number == 3).unwrap().value.as_str().unwrap().unwrap();
    assert_eq!(shared_desc, "Core mining skills");

    // 3. Create corporation skill plan via eve_public.corporation.skill.plan.CreateRequest
    let mut corp_attr = Vec::new();
    encode_string_field(1, "Corp Mining Plan", &mut corp_attr);
    encode_string_field(2, "Corporate mining doctrine", &mut corp_attr);
    let mut corp_req = Vec::new();
    let mut corp_tid = Vec::new();
    encode_varint_field(1, 3380, &mut corp_tid);
    encode_bytes_field(1, &corp_tid, &mut corp_req);
    encode_varint_field(2, 5, &mut corp_req);
    encode_bytes_field(3, &corp_req, &mut corp_attr);
    let mut cat_id_b = Vec::new();
    encode_bytes_field(1, &[1u8; 16], &mut cat_id_b);
    encode_bytes_field(4, &cat_id_b, &mut corp_attr);

    let mut corp_create_val = Vec::new();
    encode_bytes_field(1, &corp_attr, &mut corp_create_val);
    let corp_create_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.corporation.skill.plan.CreateRequest", corp_create_val).await;
    assert_eq!(corp_create_rsp.status_code, STATUS_OK);
    let corp_plan_id_val = corp_create_rsp.payload.unwrap().value;

    let corp_get_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.corporation.skill.plan.GetRequest", corp_plan_id_val).await;
    assert_eq!(corp_get_rsp.status_code, STATUS_OK);
    let corp_get_wm = WireMessage::decode(&corp_get_rsp.payload.as_ref().unwrap().value).expect("decode corp GetResponse");
    let corp_attr_wm = WireMessage::decode(corp_get_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    let corp_name = corp_attr_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_str().unwrap().unwrap();
    assert_eq!(corp_name, "Corp Mining Plan");
    let corp_desc = corp_attr_wm.fields.iter().find(|f| f.field_number == 2).unwrap().value.as_str().unwrap().unwrap();
    assert_eq!(corp_desc, "Corporate mining doctrine");
    assert!(corp_attr_wm.fields.iter().any(|f| f.field_number == 3), "Corp requirements must round-trip through GetRequest at field 3");

    // 4. Query corp skill plans, categories, types, injectors, extractors, implants, and milestone CRUD round-trip
    let corp_get_all = quasar_rpc(&ctx, &mut sess, "eve_public.corporation.skill.plan.GetAllRequest", Vec::new()).await;
    assert_eq!(corp_get_all.status_code, STATUS_OK);
    assert_eq!(corp_get_all.payload.as_ref().unwrap().normalized_type_name(), "eve_public.corporation.skill.plan.GetAllResponse");

    // Character skill plan milestone CRUD + validation round-trip (R-QG-05)
    let build_ms_create = |lvl: u64| -> Vec<u8> {
        let (mut ms_attr, mut sp_id, mut sr_b, mut st_b, mut req) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        encode_bytes_field(1, &plan_uuid, &mut sp_id);
        encode_bytes_field(1, &sp_id, &mut ms_attr);
        encode_varint_field(1, 3380, &mut st_b);
        encode_bytes_field(1, &st_b, &mut sr_b);
        encode_varint_field(2, lvl, &mut sr_b);
        encode_bytes_field(3, &sr_b, &mut ms_attr);
        encode_string_field(4, "Train Industry IV", &mut ms_attr);
        encode_bytes_field(1, &ms_attr, &mut req);
        req
    };
    let bad_ms = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.CreateRequest", build_ms_create(6)).await;
    assert_eq!(bad_ms.status_code, eve_server::quasar_gateway::STATUS_BAD_REQUEST, "Level 6 milestone must be rejected");
    let ms_create_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.CreateRequest", build_ms_create(4)).await;
    assert_eq!(ms_create_rsp.status_code, STATUS_OK);
    let ms_create_wm = WireMessage::decode(&ms_create_rsp.payload.unwrap().value).unwrap();
    let ms_id_wm = WireMessage::decode(ms_create_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap()).unwrap();
    let ms_uuid: [u8; 16] = ms_id_wm.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap().try_into().unwrap();
    let ms_all_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.GetAllRequest", make_uuid_request(plan_uuid)).await;
    assert_eq!(ms_all_rsp.status_code, STATUS_OK);
    let ms_all_wm = WireMessage::decode(&ms_all_rsp.payload.unwrap().value).unwrap();
    let ms_entry_wm = WireMessage::decode(ms_all_wm.fields.iter().find(|f| f.field_number == 1).expect("milestone entry").value.as_bytes().unwrap()).unwrap();
    let ms_data_wm = WireMessage::decode(ms_entry_wm.fields.iter().find(|f| f.field_number == 2).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(ms_data_wm.fields.iter().find(|f| f.field_number == 4).unwrap().value.as_str().unwrap().unwrap(), "Train Industry IV");
    let ms_sr_wm = WireMessage::decode(ms_data_wm.fields.iter().find(|f| f.field_number == 3).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(ms_sr_wm.fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_varint()), Some(4));
    let mut ms_desc_req = make_uuid_request(ms_uuid);
    encode_string_field(2, "Train Industry IV ASAP", &mut ms_desc_req);
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.SetDescriptionRequest", ms_desc_req).await.status_code, STATUS_OK);
    let ms_all_after = WireMessage::decode(&quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.GetAllRequest", make_uuid_request(plan_uuid)).await.payload.unwrap().value).unwrap();
    let ms_data_after = WireMessage::decode(WireMessage::decode(ms_all_after.fields[0].value.as_bytes().unwrap()).unwrap().fields.iter().find(|f| f.field_number == 2).unwrap().value.as_bytes().unwrap()).unwrap();
    assert_eq!(ms_data_after.fields.iter().find(|f| f.field_number == 4).unwrap().value.as_str().unwrap().unwrap(), "Train Industry IV ASAP");
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.DeleteRequest", make_uuid_request(ms_uuid)).await.status_code, STATUS_OK);
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.milestone.DeleteRequest", make_uuid_request(ms_uuid)).await.status_code, eve_server::quasar_gateway::STATUS_NOT_FOUND);
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.skill.plan.SetActiveRequest", make_uuid_request(first_plan_uuid)).await.status_code, STATUS_OK);
    let act1 = quasar_rpc(&ctx, &mut sess, "eve_public.skill.plan.GetActiveRequest", Vec::new()).await;
    assert!(act1.status_code == STATUS_OK && !act1.payload.unwrap().value.is_empty());
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.skill.plan.SetActiveRequest", Vec::new()).await.status_code, STATUS_OK);
    let cleared_sp = WireMessage::decode(&quasar_rpc(&ctx, &mut sess, "eve_public.skill.plan.GetActiveRequest", Vec::new()).await.payload.unwrap().value).unwrap();
    assert_eq!(WireMessage::decode(cleared_sp.fields[0].value.as_bytes().unwrap()).unwrap().fields[0].value.as_bytes().unwrap(), &[0u8; 16]);
    let (mut f2_id, mut f2_req) = (Vec::new(), Vec::new());
    encode_bytes_field(1, &plan_uuid, &mut f2_id);
    encode_bytes_field(2, &f2_id, &mut f2_req);
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.SetActiveRequest", f2_req).await.status_code, STATUS_OK);
    assert!(!quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.GetActiveRequest", Vec::new()).await.payload.unwrap().value.is_empty());
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.SetActiveRequest", Vec::new()).await.status_code, STATUS_OK);
    let cleared_ch_sp = WireMessage::decode(&quasar_rpc(&ctx, &mut sess, "eve_public.character.skill.plan.GetActiveRequest", Vec::new()).await.payload.unwrap().value).unwrap();
    assert_eq!(WireMessage::decode(cleared_ch_sp.fields[0].value.as_bytes().unwrap()).unwrap().fields[0].value.as_bytes().unwrap(), &[0u8; 16]);
    let cat_rsp = quasar_rpc(&ctx, &mut sess, "eve.skillcategory.GetAllRequest", Vec::new()).await;
    assert!(cat_rsp.status_code == STATUS_OK && cat_rsp.payload.as_ref().unwrap().normalized_type_name() == "eve.skillcategory.GetAllResponse");
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve.skilltype.GetRequest", make_id_request(3300)).await.status_code, STATUS_OK);
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve.skill.injector.InjectSkillPointsRequest", make_id_request(1)).await.status_code, STATUS_NOT_IMPLEMENTED);
    assert_eq!(quasar_rpc(&ctx, &mut sess, "eve.skill.extractor.ExtractSkillsRequest", make_id_request(3300)).await.status_code, STATUS_NOT_IMPLEMENTED);
    ctx.db.with_mut_snapshot(|s| {
        s.active_implants.insert(90_000_001, vec![9941, 9942]);
    });
    let imp_rsp = quasar_rpc(&ctx, &mut sess, "eve.character.implant.GetActiveImplantsByCharacterRequest", make_id_request(90_000_001)).await;
    assert_eq!(imp_rsp.status_code, STATUS_OK);
    let imp_wm = WireMessage::decode(&imp_rsp.payload.unwrap().value).expect("decode implants");
    assert_eq!(imp_wm.fields.iter().filter(|f| f.field_number == 1).count(), 2, "Should return the 2 active implants from WorldRepository");
    let implant_type_rsp = quasar_rpc(&ctx, &mut sess, "eve.implanttype.GetAllRequest", Vec::new()).await;
    assert!(implant_type_rsp.status_code == STATUS_OK && implant_type_rsp.payload.as_ref().unwrap().normalized_type_name() == "eve.implanttype.GetAllResponse");
}