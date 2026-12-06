//! `fw_parity_complete` — Integration tests for Faction Warfare Warzones, Victory Points,
//! System Capture, Advantage, Militia Ranks, and War Targets.

use crate::common::{self, login_pilot};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::combat::crimewatch::AggressionEvaluation;
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::is_legal_war_or_suspect_target;
use eve_server::services::fw_services::{
    self, calculate_capture_speed_multiplier, calculate_militia_rank, capture_warzone_system,
    update_system_advantage, FACTION_AMARR, FACTION_CALDARI, FACTION_GALLENTE, FACTION_MINMATAR,
    HQ_SYSTEM_AMO, STATUS_COMMAND, STATUS_FRONTLINE, STATUS_REARGUARD,
};
use std::collections::HashMap;
use std::sync::Arc;

#[tokio::test]
async fn test_fw_warzones_victory_points_and_system_capture() {
    // parity: feat:fw.warzones, feat:fw.victory-points
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let mut sess = SessionState::new(10_001);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let kw = HashMap::new();

    // Select character and place session in FW solar system (Amo: 30002055, Minmatar HQ)
    let sys_id = HQ_SYSTEM_AMO;
    common::borrow_wire_harness(&ctx, &mut sess)
        .call("charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw)
        .await
        .expect("SelectCharacterID");
    sess.solar_system_id = Some(sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
        }
    });

    // ------------------------------------------------------------------------
    // 1. feat:fw.warzones
    // ------------------------------------------------------------------------
    // GetAllWarzones returns Caldari-Gallente and Amarr-Minmatar warzones
    let wz_rep = common::borrow_wire_harness(&ctx, &mut sess)
        .call("fwWarzoneSolarsystem", None, "GetAllWarzones", &[], &kw)
        .await
        .expect("GetAllWarzones");
    match wz_rep {
        PyRep::Dict(wzs) => {
            assert_eq!(wzs.len(), 2, "Must return 2 warzones");
            assert_eq!(
                wzs.iter().find(|(k, _)| *k == PyRep::Integer(1)).map(|(_, v)| v),
                Some(&PyRep::List(vec![PyRep::Integer(FACTION_CALDARI), PyRep::Integer(FACTION_GALLENTE)]))
            );
            assert_eq!(
                wzs.iter().find(|(k, _)| *k == PyRep::Integer(2)).map(|(_, v)| v),
                Some(&PyRep::List(vec![PyRep::Integer(FACTION_AMARR), PyRep::Integer(FACTION_MINMATAR)]))
            );
        }
        other => panic!("Expected Dict for GetAllWarzones, got {other:?}"),
    }

    // GetAllWarzonesOccupationStates returns owner, occupier, frontline status, and contested %
    let all_states = common::borrow_wire_harness(&ctx, &mut sess)
        .call("fwWarzoneSolarsystem", None, "GetAllWarzonesOccupationStates", &[], &kw)
        .await
        .expect("GetAllWarzonesOccupationStates");
    match all_states {
        PyRep::Dict(by_wz) => {
            let find_sys = |sid: i64| {
                by_wz.iter().find_map(|(_, v)| match v {
                    PyRep::Dict(m) => m
                        .iter()
                        .find_map(|(k, kv)| (*k == PyRep::Integer(sid)).then_some(kv)),
                    _ => None,
                })
            };
            let amo = find_sys(sys_id as i64).expect("Amo must be in occupation states");
            assert_eq!(amo.dict_get("ownerID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
            assert_eq!(amo.dict_get("ownerFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
            assert_eq!(amo.dict_get("occupierID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
            assert_eq!(amo.dict_get("occupierFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
            assert_eq!(
                amo.dict_get("adjacencyState"),
                Some(&PyRep::String(eve_server::services::fw_services::ADJACENCY_STATE_BACKLINE.into()))
            );
            assert_eq!(amo.dict_get("frontlineStatus"), Some(&PyRep::Integer(STATUS_REARGUARD)));
            assert!(matches!(amo.dict_get("contestedPercentage"), Some(&PyRep::Real(_))));

            // Frontline system 30002087 and Command system 30002086
            let fl = find_sys(30002087).expect("30002087 must be present");
            assert_eq!(fl.dict_get("frontlineStatus"), Some(&PyRep::Integer(STATUS_FRONTLINE)));
            assert_eq!(
                fl.dict_get("adjacencyState"),
                Some(&PyRep::String(eve_server::services::fw_services::ADJACENCY_STATE_FRONTLINE.into()))
            );
            let cmd = find_sys(30002086).expect("30002086 must be present");
            assert_eq!(cmd.dict_get("frontlineStatus"), Some(&PyRep::Integer(STATUS_COMMAND)));
            assert_eq!(
                cmd.dict_get("adjacencyState"),
                Some(&PyRep::String(eve_server::services::fw_services::ADJACENCY_STATE_SECONDLINE.into()))
            );
        }
        other => panic!("Expected Dict for GetAllWarzonesOccupationStates, got {other:?}"),
    }

    // GetLocalOccupationState returns tuple (sys_id, state_keyval)
    let local_occ = common::borrow_wire_harness(&ctx, &mut sess)
        .call("fwWarzoneSolarsystem", None, "GetLocalOccupationState", &[], &kw)
        .await
        .expect("GetLocalOccupationState");
    match local_occ {
        PyRep::Tuple(t) => {
            assert_eq!(t.len(), 2);
            assert_eq!(t[0], PyRep::Integer(sys_id as i64));
            let state = &t[1];
            assert_eq!(state.dict_get("ownerFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
            assert_eq!(state.dict_get("occupierFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
            assert_eq!(state.dict_get("frontlineStatus"), Some(&PyRep::Integer(STATUS_REARGUARD)));
        }
        other => panic!("Expected Tuple for GetLocalOccupationState, got {other:?}"),
    }

    // ------------------------------------------------------------------------
    // 2. feat:fw.victory-points
    // ------------------------------------------------------------------------
    let unpack_vp = |rep: PyRep| -> PyRep {
        match rep {
            PyRep::Tuple(mut parts) if parts.len() == 2 => {
                assert_eq!(parts[0], PyRep::Integer(sys_id as i64));
                parts.swap_remove(1)
            }
            other => panic!("Expected (sys_id, state_keyval) tuple from wire GetLocalVictoryPointState, got {other:?}"),
        }
    };

    // Check initial local victory point state
    let vp_initial = unpack_vp(
        common::borrow_wire_harness(&ctx, &mut sess)
            .call("fwVictoryPointMgr", None, "GetLocalVictoryPointState", &[], &kw)
            .await
            .expect("GetLocalVictoryPointState"),
    );
    assert_eq!(vp_initial.dict_get("solarSystemID"), Some(&PyRep::Integer(sys_id as i64)));
    assert_eq!(vp_initial.dict_get("victoryPoints"), Some(&PyRep::Integer(0)));
    assert_eq!(vp_initial.dict_get("contestedPercentage"), Some(&PyRep::Real(0.0)));
    let threshold = match vp_initial.dict_get("threshold") {
        Some(PyRep::Integer(v)) => *v,
        other => panic!("Expected Integer threshold, got {other:?}"),
    };
    assert!(threshold > 0, "Threshold must be positive");

    // Killing an enemy awards status-scaled LP and does NOT push solar system contested VP
    let kill_lp = fw_services::award_fw_kill_lp(&ctx, char_id, sys_id, 100_000_000.0);
    assert!(kill_lp > 0, "Kill in warzone awards LP");
    let vp_after_kill = unpack_vp(
        common::borrow_wire_harness(&ctx, &mut sess)
            .call("fwVictoryPointMgr", None, "GetLocalVictoryPointState", &[], &kw)
            .await
            .expect("GetLocalVictoryPointState after kill"),
    );
    assert_eq!(vp_after_kill.dict_get("victoryPoints"), Some(&PyRep::Integer(0)));

    let _ = fw_services::add_victory_points(&ctx, sys_id, 20);
    let vp_after_plex_tick = unpack_vp(
        common::borrow_wire_harness(&ctx, &mut sess)
            .call("fwVictoryPointMgr", None, "GetLocalVictoryPointState", &[], &kw)
            .await
            .expect("GetLocalVictoryPointState after +20 VP"),
    );
    assert_eq!(vp_after_plex_tick.dict_get("victoryPoints"), Some(&PyRep::Integer(20)));
    let c_kill = match vp_after_plex_tick.dict_get("contestedPercentage") {
        Some(PyRep::Real(v)) => *v,
        other => panic!("Expected Real contested %, got {other:?}"),
    };
    assert!((c_kill - (20.0 / threshold as f64 * 100.0)).abs() < 1e-4);

    // Adding VP up to threshold (100.0% contested)
    let (new_vp, new_c) = fw_services::add_victory_points(&ctx, sys_id, threshold - 20);
    assert_eq!(new_vp, threshold);
    assert_eq!(new_c, 100.0);

    let vp_full = unpack_vp(
        common::borrow_wire_harness(&ctx, &mut sess)
            .call("fwVictoryPointMgr", None, "GetLocalVictoryPointState", &[], &kw)
            .await
            .expect("GetLocalVictoryPointState at 100%"),
    );
    assert_eq!(vp_full.dict_get("victoryPoints"), Some(&PyRep::Integer(threshold)));
    assert_eq!(vp_full.dict_get("contestedPercentage"), Some(&PyRep::Real(100.0)));

    // ------------------------------------------------------------------------
    // 3. System capture
    // ------------------------------------------------------------------------
    // At 100% contested, system is vulnerable and capturing changes occupation to Amarr
    let capture_res = capture_warzone_system(&ctx, sys_id, FACTION_AMARR)
        .expect("capture_warzone_system at 100% contested");
    assert_eq!(capture_res.0, FACTION_MINMATAR, "Previous occupier");
    assert_eq!(capture_res.1, FACTION_AMARR, "New occupier");
    assert_eq!(capture_res.2, FACTION_MINMATAR, "Owner faction unchanged");

    // After capture, contested percentage and VP reset to 0
    let vp_reset = unpack_vp(
        common::borrow_wire_harness(&ctx, &mut sess)
            .call("fwVictoryPointMgr", None, "GetLocalVictoryPointState", &[], &kw)
            .await
            .expect("GetLocalVictoryPointState after capture"),
    );
    assert_eq!(vp_reset.dict_get("victoryPoints"), Some(&PyRep::Integer(0)));
    assert_eq!(vp_reset.dict_get("contestedPercentage"), Some(&PyRep::Real(0.0)));

    // Verify occupation state reflects the new occupier faction
    let occ_after_capture = common::borrow_wire_harness(&ctx, &mut sess)
        .call("fwWarzoneSolarsystem", None, "GetLocalOccupationState", &[], &kw)
        .await
        .expect("GetLocalOccupationState after capture");
    if let PyRep::Tuple(t) = occ_after_capture {
        let state = &t[1];
        assert_eq!(state.dict_get("occupierFactionID"), Some(&PyRep::Integer(FACTION_AMARR)));
        assert_eq!(state.dict_get("ownerFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
        assert_eq!(state.dict_get("contestedPercentage"), Some(&PyRep::Real(0.0)));
    } else {
        panic!("Expected Tuple");
    }

    // Capture when not 100% contested must fail with SystemNotVulnerable
    let err = capture_warzone_system(&ctx, sys_id, FACTION_MINMATAR)
        .expect_err("SystemNotVulnerable");
    assert_eq!(err.code, "SystemNotVulnerable");

    // Verify system recapture via internal helper when 100% contested
    fw_services::add_victory_points(&ctx, sys_id, threshold);
    let cap_back = capture_warzone_system(&ctx, sys_id, FACTION_MINMATAR)
        .expect("capture_warzone_system back to Minmatar");
    assert_eq!(cap_back.0, FACTION_AMARR);
    assert_eq!(cap_back.1, FACTION_MINMATAR);
    assert_eq!(cap_back.2, FACTION_MINMATAR);

    let occ_recap = common::borrow_wire_harness(&ctx, &mut sess)
        .call("fwWarzoneSolarsystem", None, "GetLocalOccupationState", &[], &kw)
        .await
        .expect("GetLocalOccupationState after recapture");
    if let PyRep::Tuple(t) = occ_recap {
        let state = &t[1];
        assert_eq!(state.dict_get("occupierFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
        assert_eq!(state.dict_get("ownerFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
        assert_eq!(state.dict_get("contestedPercentage"), Some(&PyRep::Real(0.0)));
    } else {
        panic!("Expected Tuple");
    }
}

#[tokio::test]
async fn test_fw_advantage_ranks_and_war_targets() {
    // parity: feat:fw.advantage, feat:fw.fw-ranks, feat:fw.fw-war-targets
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let mut sess = SessionState::new(10_002);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let kw = HashMap::new();
    let sys_id = HQ_SYSTEM_AMO;
    common::borrow_wire_harness(&ctx, &mut sess)
        .call("charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw)
        .await
        .expect("SelectCharacterID");
    sess.solar_system_id = Some(sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
        }
    });

    // ------------------------------------------------------------------------
    // 4. feat:fw.advantage
    // ------------------------------------------------------------------------
    // Update advantage: emits OnSolarsystemAdvantageStateUpdated_Local
    let (friendly, enemy) = update_system_advantage(&ctx, sys_id, 40.0, 10.0);
    assert_eq!(friendly, 40.0);
    assert_eq!(enemy, 10.0);

    // Speed multiplier: (1.0 + (40 - 10) * 0.005) = 1.15
    let mult = calculate_capture_speed_multiplier(friendly, enemy);
    assert!((mult - 1.15).abs() < 1e-4);

    // Negative advantage delta lowers speed: friendly 10, enemy 50 => (1.0 + (10 - 50) * 0.005) = 0.80
    let disadv_mult = calculate_capture_speed_multiplier(10.0, 50.0);
    assert!((disadv_mult - 0.80).abs() < 1e-4);

    // Query advantage from authentic runtime state
    let (rt_friendly, rt_enemy) = fw_services::read_fw_runtime(&ctx, |rt| {
        rt.system_advantage.get(&sys_id).copied().unwrap_or((0.0, 0.0))
    });
    assert_eq!(rt_friendly, 40.0);
    assert_eq!(rt_enemy, 10.0);

    // ------------------------------------------------------------------------
    // 5. feat:fw.fw-ranks
    // ------------------------------------------------------------------------
    // Join Minmatar militia
    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "facWarMgr",
            None,
            "JoinFactionAsCharacter",
            &[PyRep::Integer(FACTION_MINMATAR)],
            &kw,
        )
        .await
        .expect("JoinFactionAsCharacter");

    // Rank derivation checks from standing
    assert_eq!(calculate_militia_rank(0.0), 0);
    assert_eq!(calculate_militia_rank(0.75), 1);
    assert_eq!(calculate_militia_rank(2.25), 3);
    assert_eq!(calculate_militia_rank(6.75), 9);
    assert_eq!(calculate_militia_rank(9.50), 9);

    // Set character standing towards Minmatar faction to 3.50 (Rank 4)
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("character exists");
        ch.standings.insert(FACTION_MINMATAR, 3.50);
    });

    // Verify show-info (charMgr.GetPublicInfo) displays warFactionID and militiaRank
    let pub_info = common::borrow_wire_harness(&ctx, &mut sess)
        .call("charMgr", None, "GetPublicInfo", &[PyRep::Integer(char_id)], &kw)
        .await
        .expect("GetPublicInfo");
    assert_eq!(pub_info.dict_get("warFactionID"), Some(&PyRep::Integer(FACTION_MINMATAR)));
    assert_eq!(pub_info.dict_get("militiaRank"), Some(&PyRep::Integer(4)));
    assert_eq!(pub_info.dict_get("rank"), Some(&PyRep::Integer(4)));

    // Verify show-info (charMgr.GetPublicInfo3)
    let pub_info3 = common::borrow_wire_harness(&ctx, &mut sess)
        .call("charMgr", None, "GetPublicInfo3", &[PyRep::Integer(char_id)], &kw)
        .await
        .expect("GetPublicInfo3");
    let PyRep::Rowset {
        columns: pub_cols3,
        rows: pub_rows3,
    } = &pub_info3
    else {
        panic!("Expected 1-row Rowset from GetPublicInfo3, got {pub_info3:?}");
    };
    assert_eq!(pub_rows3.len(), 1, "GetPublicInfo3 must return 1 row");
    assert_eq!(pub_rows3[0].len(), pub_cols3.len());
    let row3: HashMap<&str, &PyRep> = pub_cols3
        .iter()
        .zip(pub_rows3[0].iter())
        .map(|(c, v)| (c.as_str(), v))
        .collect();
    assert_eq!(row3.get("characterID").copied(), Some(&PyRep::Integer(char_id)));
    assert_eq!(row3.get("warFactionID").copied(), Some(&PyRep::Integer(FACTION_MINMATAR)));
    assert_eq!(row3.get("militiaFactionID").copied(), Some(&PyRep::Integer(FACTION_MINMATAR)));
    assert_eq!(row3.get("militiaRank").copied(), Some(&PyRep::Integer(4)));
    assert_eq!(row3.get("rank").copied(), Some(&PyRep::Integer(4)));

    // ------------------------------------------------------------------------
    // 6. feat:fw.fw-war-targets
    // ------------------------------------------------------------------------
    let enemy_char_id = 90_000_002i64;
    let neutral_char_id = 90_000_003i64;
    ctx.db.with_mut_snapshot(|snap| {
        // Enemy militia member (Amarr, opposing Minmatar)
        let mut enemy_char = snap.characters.get(&char_id).expect("character exists").clone();
        enemy_char.character_id = enemy_char_id;
        enemy_char.name = "Amarr Militia Pilot".into();
        enemy_char.war_faction_id = Some(FACTION_AMARR);
        enemy_char.security_status = 5.0;
        snap.characters.insert(enemy_char_id, enemy_char);

        // Neutral pilot (no militia)
        let mut neutral_char = snap.characters.get(&char_id).expect("character exists").clone();
        neutral_char.character_id = neutral_char_id;
        neutral_char.name = "Neutral Trader".into();
        neutral_char.war_faction_id = None;
        neutral_char.security_status = 5.0;
        snap.characters.insert(neutral_char_id, neutral_char);
    });

    let now_unix = ctx.now_unix();
    // In low-sec (sys_sec = 0.35), check target legality for opposing militia member
    let is_enemy_legal = ctx.db.with_snapshot(|snap| {
        is_legal_war_or_suspect_target(snap, char_id, enemy_char_id, now_unix)
    });
    assert!(is_enemy_legal, "Opposing militia member must be legal war target in low-sec");

    let is_neutral_legal = ctx.db.with_snapshot(|snap| {
        is_legal_war_or_suspect_target(snap, char_id, neutral_char_id, now_unix)
    });
    assert!(!is_neutral_legal, "Neutral pilot is NOT a legal target");

    // Execute combat aggression against opposing militia member in low-sec
    let mut cw = ctx.crimewatch.write().expect("crimewatch write");
    let enemy_eval = cw.handle_combat_aggression(
        char_id,
        enemy_char_id,
        1001,
        sys_id,
        0.35,
        is_enemy_legal,
        now_unix,
    );
    assert_eq!(enemy_eval, AggressionEvaluation::LegalEngagement);
    assert!(!cw.is_suspect(char_id, now_unix), "Attacking militia enemy must NOT trigger Suspect flag");
    assert!(!cw.get_or_create(char_id).is_criminal(now_unix), "Attacking militia enemy must NOT trigger Criminal flag");
    assert!(cw.get_or_create(char_id).pending_concord_arrival.is_none(), "No CONCORD for militia war target");

    // Contrast: attacking neutral pilot triggers Suspect flag in low-sec
    let neutral_eval = cw.handle_combat_aggression(
        char_id,
        neutral_char_id,
        1001,
        sys_id,
        0.35,
        is_neutral_legal,
        now_unix,
    );
    assert_eq!(neutral_eval, AggressionEvaluation::SuspectFlagTriggered);
    assert!(cw.is_suspect(char_id, now_unix), "Attacking neutral pilot in low-sec must trigger Suspect flag");
}
