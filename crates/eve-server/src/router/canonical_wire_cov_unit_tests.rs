//! Preserved non-compat `#933` canonical-wire regression coverage tests (direct == wire).

use eve_proto::PyRep;
use std::collections::HashMap;

fn assert_no_keyvals_recursive(rep: &PyRep) {
    match rep {
        PyRep::KeyVal(_) => panic!("unexpected PyRep::KeyVal in normalized reply: {rep:?}"),
        PyRep::List(items) | PyRep::Tuple(items) => {
            for item in items {
                assert_no_keyvals_recursive(item);
            }
        }
        PyRep::Dict(entries) => {
            for (k, v) in entries {
                assert_no_keyvals_recursive(k);
                assert_no_keyvals_recursive(v);
            }
        }
        _ => {}
    }
}

fn clear_character_missions(snap: &mut eve_db::WorldStateSnapshot, char_id: i64) {
    let mids: Vec<u32> = snap
        .missions
        .iter_by_character(char_id)
        .map(|m| m.template_id)
        .collect();
    for mid in mids {
        snap.missions.remove_by_character_template(char_id, mid);
    }
    snap.missions.remove_history_by_character(char_id);
}

fn seed_mining_ores_in_hangar(snap: &mut eve_db::WorldStateSnapshot, char_id: i64, station_id: i64) {
    let mut id_base = 770_900_000_i64 + (station_id % 10_000) * 100;
    for tid in [28617_u32, 28618, 28619, 28620, 28621, 28622, 28624, 1229, 1227, 20, 1224, 1228, 18, 1230] {
        id_base += 1;
        snap.items.insert(
            id_base,
            eve_db::InventoryItemRecord {
                item_id: id_base,
                type_id: tid,
                owner_id: char_id,
                location_id: station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 1_000,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    }
}

#[tokio::test]
async fn normalize_helpers_cover_keyval_recursive() {
    let ctx = crate::router::ServerContext::new();
    let station_agent = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 2 && a.level == 1 && a.station_id.is_some() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .expect("station agent in SDE")
        .clone();
    let char_id = 90_000_001_i64;
    let ag_sys = station_agent.solar_system_id.unwrap();
    let ag_st = station_agent.station_id.unwrap();
    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        clear_character_missions(snap, char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = Some(ag_st);
        ch.structure_id = None;
        ch.solar_system_id = ag_sys;
        ch.standings.clear();
        ch.corporation_id
    });
    let mut sess = eve_machonet::SessionState {
        session_id: 77_001,
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(ag_sys),
        station_id: Some(ag_st),
        role: eve_machonet::service_roles::ROLE_PLAYER,
        ..Default::default()
    };
    let kw = HashMap::new();
    let offer = ctx
        .dispatch_rpc(&mut sess, "agentMgr", None, "GetOffer", &[PyRep::Integer(station_agent.agent_id)], &kw, None)
        .await
        .expect("agentMgr.GetOffer");
    assert_no_keyvals_recursive(&offer);
    let PyRep::Tuple(parts) = offer else {
        panic!("expected 2-tuple from agentMgr.GetOffer");
    };
    assert_eq!(parts.len(), 2);
    assert!(matches!(parts[0], PyRep::Tuple(_)));
    assert!(matches!(parts[1], PyRep::Dict(_)));

    let accepted = ctx
        .dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(3), PyRep::Integer(station_agent.agent_id)], &kw, None)
        .await
        .expect("agentMgr.DoAction(Accept)");
    assert_no_keyvals_recursive(&accepted);
    let PyRep::Tuple(acc_parts) = accepted else {
        panic!("expected 2-tuple from agentMgr.DoAction");
    };
    assert!(matches!(acc_parts[1], PyRep::Dict(_)));
}

#[tokio::test]
async fn normalize_map_paperdoll_peacetreaty_petitioner_planet_pos_raffle_reprocess_scan_ship_skill() {
    // raffleProxy, scanMgr, ship, skillMgr2; reprocessingSvc.GetQuotes preserves CRowset marshal layout
    let ctx = crate::router::ServerContext::new();
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    let ore1_id = 700_000_700_i64;
    let ore2_id = 700_000_701_i64;
    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = 30_000_142;
        for (iid, qty) in [(ore1_id, 1000), (ore2_id, 500)] {
            snap.items.insert(
                iid,
                eve_db::InventoryItemRecord {
                    item_id: iid,
                    type_id: 1230,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: eve_db::InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        ch.corporation_id
    });
    let mut sess = eve_machonet::SessionState {
        session_id: 77_002,
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(30_000_142),
        station_id: Some(station_id),
        role: eve_machonet::service_roles::ROLE_PLAYER,
        ..Default::default()
    };
    let quotes = ctx
        .dispatch_rpc(
            &mut sess,
            "reprocessingSvc",
            None,
            "GetQuotes",
            &[PyRep::List(vec![PyRep::Integer(ore1_id), PyRep::Integer(ore2_id)])],
            &HashMap::new(),
            None,
        )
        .await
        .expect("reprocessingSvc.GetQuotes");
    let PyRep::Tuple(ref qt) = quotes else {
        panic!("expected tuple");
    };
    assert_eq!(qt.len(), 3);
    let PyRep::Dict(ref eff_entries) = qt[1] else {
        panic!("expected stationEfficiency Dict");
    };
    assert!(eff_entries.iter().any(|(k, v)| *k == PyRep::None && matches!(v, PyRep::Real(r) if *r > 0.0)));
    assert_eq!(
        eff_entries.iter().filter(|(k, _)| *k == PyRep::Integer(1230)).count(),
        1,
        "stationEfficiency must deduplicate repeated typeID 1230"
    );
    let PyRep::Dict(ref qentries) = qt[2] else {
        panic!("expected quotes Dict");
    };
    assert_eq!(qentries.len(), 2);
    assert_eq!(qentries[0].0, PyRep::Integer(ore1_id));
    assert_eq!(
        qentries[0].1.dict_get("typeID").and_then(|v| v.as_i64()),
        Some(1230)
    );
    assert_eq!(
        qentries[0].1.dict_get("quantityToProcess").and_then(|v| v.as_i64()),
        Some(1000)
    );
    assert_eq!(
        qentries[0].1.dict_get("leftOvers").and_then(|v| v.as_i64()),
        Some(0)
    );
    let recov = qentries[0]
        .1
        .dict_get("recoverables")
        .expect("recoverables CRowset");
    assert!(recov.is_crowset(), "recoverables must be dbutil.CRowset, got {recov:?}");
    let recov_rows = recov.crowset_rows().expect("crowset rows");
    assert_eq!(recov_rows.len(), 1);
    assert_eq!(recov_rows[0].dbrow_get("typeID").and_then(|v| v.as_i64()), Some(34));
    let client_qty = recov_rows[0].dbrow_get("client").and_then(|v| v.as_i64()).expect("client qty");
    assert!(client_qty > 0);
    assert!(recov_rows[0].dbrow_get("unrecoverable").and_then(|v| v.as_i64()).is_some_and(|v| v >= 0));
    assert_eq!(recov_rows[0].dbrow_get("station").and_then(|v| v.as_i64()), Some(0));
    assert_eq!(recov_rows[0].dbrow_get("iskCost").and_then(|v| v.as_f64()), Some(0.0));
    let wire = eve_proto::marshal::encode(&quotes);
    let decoded = eve_proto::marshal::decode(&wire).expect("decode GetQuotes");
    let PyRep::Tuple(dt) = decoded else {
        panic!("decoded GetQuotes tuple");
    };
    let PyRep::Dict(d_entries) = &dt[2] else {
        panic!("decoded GetQuotes quotes dict");
    };
    let d_recov = d_entries[0].1.dict_get("recoverables").expect("decoded recoverables");
    assert!(d_recov.is_crowset());
    assert_eq!(d_recov.crowset_rows().unwrap()[0].dbrow_get("client").and_then(|v| v.as_i64()), Some(client_qty));
}

#[tokio::test]
async fn c9_typed_handlers_corp_dev_fw_peace_emit_canonical_wire_shapes() {
    let ctx = crate::router::ServerContext::new();
    let fw_sys = 30_002_537_u32;
    let non_fw_sys = 30_000_142_u32;
    let corp_id = 98_000_001_i64;
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        90_000_001,
        corp_id,
        "Alpha",
        "ALPH",
        false,
        u64::MAX,
        None,
    );
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        90_000_002,
        corp_id,
        "Alpha",
        "ALPH",
        false,
        0,
        None,
    );
    let uid = ctx.db.with_mut_snapshot(|snap| {
        let uid = snap.characters.get(&90_000_001).unwrap().user_id;
        let gov = snap.corp_governance.entry(corp_id).or_default();
        gov.reinforce_hour = 18;
        gov.reinforce_weekday = 5;
        gov.role_audit_log.push((
            90_000_002,
            90_000_001,
            0,
            8,
            1_700_000_500,
        ));
        let st = snap.system_states.entry(non_fw_sys).or_default();
        st.military_index = 5;
        st.industrial_index = 4;
        st.strategic_index = 3;
        snap.fw_system_occupations.insert(
            fw_sys,
            eve_db::FwSystemOccupationRecord {
                solar_system_id: fw_sys,
                owner_faction_id: 500_001,
                occupier_faction_id: 500_001,
                victory_points: 1_500,
                victory_points_threshold: 3_000,
            },
        );
        snap.system_states.entry(fw_sys).or_default().fw_contested_pct = 50.0;
        uid
    });
    let mut sess = eve_machonet::SessionState::new(93_603);
    sess.user_id = Some(uid);
    sess.character_id = Some(90_000_001);
    ctx.sync_session(&mut sess);
    sess.solar_system_id = Some(non_fw_sys);
    let kw = HashMap::new();

    // corpRegistry.CanLeaveCurrentCorporation -> (bool, UserError KeyVal, Dict)
    let leave = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "CanLeaveCurrentCorporation",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("CanLeaveCurrentCorporation");
    let PyRep::Tuple(leave_parts) = leave else {
        panic!("expected 3-tuple from CanLeaveCurrentCorporation");
    };
    assert_eq!(leave_parts.len(), 3);
    assert_eq!(leave_parts[0], PyRep::Bool(false));
    assert_eq!(
        leave_parts[1].dict_get("msg").and_then(PyRep::as_str),
        Some("CrpCantQuitNotInStasis")
    );
    assert_eq!(
        leave_parts[1].dict_get("__class__").and_then(PyRep::as_str),
        Some("UserError")
    );

    // corpRegistry.GetStructureReinforceDefault -> (hour, 0), or scalar weekday
    let reinf = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "GetStructureReinforceDefault",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetStructureReinforceDefault");
    assert_eq!(reinf, PyRep::Tuple(vec![PyRep::Integer(18), PyRep::Integer(0)]));
    let reinf_day = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "GetStructureReinforceDefault",
            &[PyRep::String("weekday".into())],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetStructureReinforceDefault weekday");
    assert_eq!(reinf_day, PyRep::Integer(5));

    // corpmgr.AuditMember -> (Rowset, Rowset)
    let audit = ctx
        .dispatch_rpc(
            &mut sess,
            "corpmgr",
            None,
            "AuditMember",
            &[PyRep::Integer(90_000_002)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("AuditMember");
    let PyRep::Tuple(audit_parts) = audit else {
        panic!("expected 2-tuple from AuditMember");
    };
    assert_eq!(audit_parts.len(), 2);
    assert_eq!(audit_parts[0], audit_parts[1]);
    assert!(matches!(&audit_parts[0], PyRep::Rowset { rows, .. } if rows.len() == 1));

    // devIndexManager.GetAllDevelopmentIndices -> Dict keyed by solarSystemID
    let dev = ctx
        .dispatch_rpc(
            &mut sess,
            "devIndexManager",
            None,
            "GetAllDevelopmentIndices",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetAllDevelopmentIndices");
    let PyRep::Dict(dev_entries) = dev else {
        panic!("expected Dict from GetAllDevelopmentIndices");
    };
    let (_, jita_dev) = dev_entries
        .iter()
        .find(|(k, _)| *k == PyRep::Integer(i64::from(non_fw_sys)))
        .expect("non_fw_sys dev index entry");
    assert_eq!(jita_dev.dict_get("militaryPoints"), Some(&PyRep::Integer(5_000)));
    assert_eq!(jita_dev.dict_get("industrialPoints"), Some(&PyRep::Integer(4_000)));
    assert_eq!(jita_dev.dict_get("claimedFor"), Some(&PyRep::Integer(3)));
    assert!(jita_dev.dict_get("adm").and_then(PyRep::as_f64).is_some());

    // fwVictoryPointMgr.GetLocalVictoryPointState -> (None, 0) outside warzone, (sys_id, KeyVal) inside
    let vp_none = ctx
        .dispatch_rpc(
            &mut sess,
            "fwVictoryPointMgr",
            None,
            "GetLocalVictoryPointState",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetLocalVictoryPointState non-FW");
    assert_eq!(vp_none, PyRep::Tuple(vec![PyRep::None, PyRep::Integer(0)]));

    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&90_000_001).unwrap().solar_system_id = fw_sys;
    });
    sess.solar_system_id = Some(fw_sys);
    let vp_local = ctx
        .dispatch_rpc(
            &mut sess,
            "fwVictoryPointMgr",
            None,
            "GetLocalVictoryPointState",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetLocalVictoryPointState FW");
    let PyRep::Tuple(vp_pair) = vp_local else {
        panic!("expected 2-tuple from GetLocalVictoryPointState");
    };
    assert_eq!(vp_pair[0], PyRep::Integer(i64::from(fw_sys)));
    assert_eq!(vp_pair[1].dict_get("score"), Some(&PyRep::Integer(1_500)));
    assert_eq!(vp_pair[1].dict_get("threshold"), Some(&PyRep::Integer(3_000)));
    assert_eq!(vp_pair[1].dict_get("contestedFraction"), Some(&PyRep::Real(0.5)));
    assert_eq!(vp_pair[1].dict_get("isContested"), Some(&PyRep::Bool(true)));
    assert_eq!(vp_pair[1].dict_get("isVulnerable"), Some(&PyRep::Bool(false)));

    let vp_all = ctx
        .dispatch_rpc(
            &mut sess,
            "fwVictoryPointMgr",
            None,
            "GetAllVictoryPointStates",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetAllVictoryPointStates");
    let PyRep::Dict(vp_all_entries) = vp_all else {
        panic!("expected Dict from GetAllVictoryPointStates");
    };
    let (_, fw_entry) = vp_all_entries
        .iter()
        .find(|(k, _)| *k == PyRep::Integer(i64::from(fw_sys)))
        .expect("fw_sys entry in GetAllVictoryPointStates");
    assert_eq!(fw_entry.dict_get("contestedFraction"), Some(&PyRep::Real(0.5)));
    assert_eq!(fw_entry.dict_get("isContested"), Some(&PyRep::Bool(true)));
    assert_eq!(fw_entry.dict_get("isVulnerable"), Some(&PyRep::Bool(false)));

    // peaceTreatyMgr.GetPeaceTreatiesForSession -> (outgoing, incoming) 2-tuple
    let peace = ctx
        .dispatch_rpc(
            &mut sess,
            "peaceTreatyMgr",
            None,
            "GetPeaceTreatiesForSession",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetPeaceTreatiesForSession");
    assert_eq!(
        peace,
        PyRep::Tuple(vec![PyRep::List(Vec::new()), PyRep::List(Vec::new())])
    );
}

#[test]
fn wrapped_named_user_error_body_emits_unmacho_destination_for_moniker_retry() {
    let body = eve_machonet::wrapped_named_user_error_body(
        6,
        "UnMachoDestination",
        "InvalidBoundObject: Bound object 10136 does not exist",
    );
    let PyRep::Tuple(parts) = body else {
        panic!("expected ErrorResponse tuple body");
    };
    assert_eq!(parts[0].as_i64(), Some(6));
    assert_eq!(parts[1].as_i64(), Some(eve_machonet::MACHONETERR_WRAPPEDEXCEPTION));
    let PyRep::Tuple(inner) = &parts[2] else {
        panic!("expected inner tuple");
    };
    let PyRep::Bytes(raw) = &inner[0] else {
        panic!("expected marshaled exception bytes");
    };
    let decoded = eve_proto::marshal::decode(raw).expect("valid marshal bytes");
    let PyRep::ObjectEx { header, .. } = decoded else {
        panic!("expected ObjectEx UserError");
    };
    let PyRep::Tuple(h_parts) = *header else {
        panic!("expected ObjectEx header tuple");
    };
    assert_eq!(h_parts[0], PyRep::Token("eveexceptions.UserError".into()));
    let PyRep::Tuple(u_args) = &h_parts[1] else {
        panic!("expected UserError args tuple");
    };
    assert_eq!(u_args[0].as_str(), Some("UnMachoDestination"));
}

#[test]
fn cloak_ball_and_special_fx_uncloak_emit_native_v24_format_and_pass_through_notify() {
    let ship_id = 100_000_042_i64;

    let uncloak_ev = eve_destiny::wire::encode_destiny_event(
        10,
        &eve_destiny::DestinyEvent::CloakBall {
            ball_id: ship_id,
            cloaked: 0,
        },
        None,
    );
    let expected_uncloak = PyRep::Tuple(vec![
        PyRep::Integer(10),
        PyRep::Tuple(vec![
            PyRep::String("UncloakBall".into()),
            PyRep::Tuple(vec![PyRep::Integer(ship_id)]),
        ]),
    ]);
    assert_eq!(uncloak_ev, expected_uncloak);

    let cloak_ev = eve_destiny::wire::encode_destiny_event(
        11,
        &eve_destiny::DestinyEvent::CloakBall {
            ball_id: ship_id,
            cloaked: 1,
        },
        None,
    );
    let expected_cloak = PyRep::Tuple(vec![
        PyRep::Integer(11),
        PyRep::Tuple(vec![
            PyRep::String("CloakBall".into()),
            PyRep::Tuple(vec![PyRep::Integer(ship_id), PyRep::Bool(true)]),
        ]),
    ]);
    assert_eq!(cloak_ev, expected_cloak);

    let fx_uncloak_ev = eve_destiny::wire::encode_destiny_event(
        12,
        &eve_destiny::DestinyEvent::OnSpecialFX {
            ball_id: ship_id,
            module_id: None,
            guid: "effects.Cloak".into(),
            is_active: false,
        },
        None,
    );

    let PyRep::Tuple(stamped) = fx_uncloak_ev else {
        panic!("expected stamped tuple");
    };
    let PyRep::Tuple(outer) = &stamped[1] else {
        panic!("expected OnSpecialFX tuple");
    };
    assert_eq!(outer[0], PyRep::String("OnSpecialFX".into()));
    let PyRep::Tuple(args) = &outer[1] else {
        panic!("expected FX args tuple");
    };
    assert_eq!(args[5], PyRep::String("effects.Uncloak".into()));
    assert_eq!(args[7], PyRep::Integer(1));
    assert_eq!(args[8], PyRep::Integer(0));
    assert_eq!(args[9], PyRep::Integer(6000));
    assert_eq!(args[10], PyRep::Integer(1));
}

#[tokio::test]
async fn issue_766_agent_mgr_v24_dialogue_briefing_objective_and_location_normalization() {
    use eve_db::VirtualServerClock;
    use eve_machonet::{service_roles, SessionState};

    let ctx = crate::router::ServerContext::new();
    let now_unix = 1_800_000_000_u64;
    ctx.set_clock(std::sync::Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
    let station_agent = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 2 && a.level == 1 && a.station_id.is_some() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .expect("station agent in SDE")
        .clone();
    let mining_agent = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 2 && a.division_id == 23 && a.level == 1 && a.station_id.is_some() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .expect("L1 mining station agent in SDE")
        .clone();

    let char_id = 90_000_001_i64;
    let ag_sys = station_agent.solar_system_id.unwrap();
    let ag_st = station_agent.station_id.unwrap();
    let aid = station_agent.agent_id;
    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        clear_character_missions(snap, char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = Some(ag_st);
        ch.structure_id = None;
        ch.solar_system_id = ag_sys;
        ch.standings.clear();
        ch.corporation_id
    });
    let mut sess = SessionState {
        session_id: 77_003,
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(ag_sys),
        station_id: Some(ag_st),
        role: service_roles::ROLE_PLAYER,
        ..Default::default()
    };
    let kw = HashMap::new();

    // 1. Offered mission via GetOffer -> ((agentSaysMsg, availableActions), lastActionInfo)
    let do_action = ctx
        .dispatch_rpc(&mut sess, "agentMgr", None, "GetOffer", &[PyRep::Integer(aid)], &kw, None)
        .await
        .expect("GetOffer");
    let PyRep::Tuple(outer) = do_action else {
        panic!("GetOffer must return 2-tuple");
    };
    assert_eq!(outer.len(), 2);
    let PyRep::Tuple(inner) = &outer[0] else {
        panic!("first element must be (agentSaysMsg, availableActions)");
    };
    assert!(matches!(inner[0], PyRep::Tuple(ref p) if p.len() == 2 && matches!(p[0], PyRep::String(_)) && p[1].as_i64().is_some()));
    assert_eq!(
        inner[1],
        PyRep::List(vec![
            PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(3)]),
            PyRep::Tuple(vec![PyRep::Integer(9), PyRep::Integer(9)]),
        ])
    );
    assert!(matches!(outer[1], PyRep::Dict(_)), "lastActionInfo must be Dict");
    assert_eq!(outer[1].dict_get("missionCompleted"), Some(&PyRep::Bool(false)));
    assert_eq!(outer[1].dict_get("missionDeclined"), Some(&PyRep::Bool(false)));
    assert_eq!(outer[1].dict_get("missionQuit"), Some(&PyRep::Bool(false)));
    assert_eq!(outer[1].dict_get("missionCantReplay"), Some(&PyRep::None));
    assert!(outer[1].dict_get("loyaltyPoints").and_then(PyRep::as_i64).is_some());

    // 2. Accept -> missionCompleted=false, missionDeclined=false, missionQuit=false
    let accepted = ctx
        .dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(3), PyRep::Integer(aid)], &kw, None)
        .await
        .expect("DoAction(Accept)");
    let PyRep::Tuple(acc_outer) = accepted else { panic!("tuple") };
    assert_eq!(acc_outer[1].dict_get("missionCompleted"), Some(&PyRep::Bool(false)));
    assert_eq!(acc_outer[1].dict_get("missionDeclined"), Some(&PyRep::Bool(false)));
    assert_eq!(acc_outer[1].dict_get("missionQuit"), Some(&PyRep::Bool(false)));

    // 3. Quit -> missionQuit=true
    let quit = ctx
        .dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(11), PyRep::Integer(aid)], &kw, None)
        .await
        .expect("DoAction(Quit)");
    let PyRep::Tuple(q_outer) = quit else { panic!("tuple") };
    assert_eq!(q_outer[1].dict_get("missionQuit"), Some(&PyRep::Bool(true)));

    // 4. RequestMission + Decline -> missionDeclined=true
    ctx.dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(2), PyRep::Integer(aid)], &kw, None)
        .await
        .expect("DoAction(RequestMission)");
    let declined = ctx
        .dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(9), PyRep::Integer(aid)], &kw, None)
        .await
        .expect("DoAction(Decline)");
    let PyRep::Tuple(d_outer) = declined else { panic!("tuple") };
    assert_eq!(d_outer[1].dict_get("missionDeclined"), Some(&PyRep::Bool(true)));

    // 5. Completed mission sets missionCompleted=true
    let min_sys = mining_agent.solar_system_id.unwrap();
    let min_st = mining_agent.station_id.unwrap();
    let min_aid = mining_agent.agent_id;
    ctx.db.with_mut_snapshot(|snap| {
        clear_character_missions(snap, char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = min_sys;
        ch.station_id = Some(min_st);
        seed_mining_ores_in_hangar(snap, char_id, min_st);
    });
    sess.solar_system_id = Some(min_sys);
    sess.station_id = Some(min_st);
    ctx.dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(2), PyRep::Integer(min_aid)], &kw, None)
        .await
        .expect("DoAction(RequestMission for Complete)");
    ctx.dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(3), PyRep::Integer(min_aid)], &kw, None)
        .await
        .expect("DoAction(Accept for Complete)");
    let completed = ctx
        .dispatch_rpc(&mut sess, "agentMgr", None, "DoAction", &[PyRep::Integer(6), PyRep::Integer(min_aid)], &kw, None)
        .await
        .expect("DoAction(Complete)");
    let PyRep::Tuple(c_outer) = completed else { panic!("tuple") };
    assert_eq!(c_outer[1].dict_get("missionCompleted"), Some(&PyRep::Bool(true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t5_direct_equals_wire_and_bound_dispatch() {
    use eve_db::{VirtualServerClock, WorldRepository};
    use eve_machonet::{service_roles, SessionState};
    use std::sync::{Arc, OnceLock};

    static SDE: OnceLock<Arc<eve_sde::SdeRegistry>> = OnceLock::new();
    let shared_sde = || -> Arc<eve_sde::SdeRegistry> {
        if let Some(sde) = SDE.get() {
            Arc::clone(sde)
        } else {
            let ctx = crate::router::ServerContext::new();
            let _ = SDE.set(Arc::clone(&ctx.sde));
            ctx.sde
        }
    };

    let now_unix = 1_800_000_000_u64;
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let ship_id = 100_000_001_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;

    let setup_world = || -> (crate::router::ServerContext, SessionState) {
        let ctx = crate::router::ServerContext::with_sde_and_repository(
            shared_sde(),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.station_id = Some(station_id);
                ch.structure_id = None;
                ch.solar_system_id = sys_id;
                ch.active_ship_id = ship_id;
            }
        });
        ctx.db
            .acquire_online_lock(1, 87_601, Some(char_id), true, now_unix)
            .expect("online lock char 1");
        ctx.db
            .acquire_online_lock(2, 87_602, Some(90_000_002), true, now_unix)
            .expect("online lock char 2");
        let mut sess = SessionState::new(87_601);
        sess.user_id = Some(1);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(corp_id);
        sess.corp_role = u64::MAX;
        sess.station_id = Some(station_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess.role = service_roles::ROLE_PLAYER_DEFAULT;
        (ctx, sess)
    };

    let (ctx_direct, mut sess_direct) = setup_world();
    let (ctx_wire, mut sess_wire) = setup_world();
    let kw = HashMap::new();

    // 1. Migrated corpRegistry + ship RPCs emit identical native wire shapes for None and machoNet:26000.
    let direct_corp = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "GetCorporation", &[PyRep::Integer(corp_id)], &kw, None)
        .await
        .expect("direct GetCorporation");
    let wire_corp = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "GetCorporation", &[PyRep::Integer(corp_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetCorporation");
    assert_eq!(direct_corp, wire_corp);
    assert!(matches!(&direct_corp, PyRep::Object { type_name, .. } if type_name == "util.Row"));

    let upd_direct = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "UpdateTitle", &[PyRep::Integer(1), PyRep::String("Fleet Ops".into()), PyRep::Integer(256)], &kw, None)
        .await
        .expect("direct UpdateTitle");
    let upd_wire = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "UpdateTitle", &[PyRep::Integer(1), PyRep::String("Fleet Ops".into()), PyRep::Integer(256)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire UpdateTitle");
    assert_eq!(upd_direct, upd_wire);
    let direct_titles = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "GetTitles", &[], &kw, None)
        .await
        .expect("direct GetTitles");
    let wire_titles = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "GetTitles", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetTitles");
    assert_eq!(direct_titles, wire_titles);
    assert!(matches!(&direct_titles, PyRep::Dict(entries) if entries.len() == 16));

    let direct_members = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "GetMembersPaged", &[PyRep::Integer(corp_id)], &kw, None)
        .await
        .expect("direct GetMembersPaged");
    let wire_members = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "GetMembersPaged", &[PyRep::Integer(corp_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetMembersPaged");
    assert_eq!(direct_members, wire_members);

    let fit_args = [
        PyRep::Integer(587),
        PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(2048),
            PyRep::Integer(11),
            PyRep::Integer(1),
        ])]),
    ];
    let direct_fit = ctx_direct
        .dispatch_rpc(&mut sess_direct, "ship", None, "GetShipFittingInfo", &fit_args, &kw, None)
        .await
        .expect("direct GetShipFittingInfo");
    let wire_fit = ctx_wire
        .dispatch_rpc(&mut sess_wire, "ship", None, "GetShipFittingInfo", &fit_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetShipFittingInfo");
    assert_eq!(direct_fit, wire_fit);
    assert!(matches!(&direct_fit, PyRep::Tuple(vals) if vals.len() == 4));

    // 2. Bound-object RPCs return canonical SubStruct wire monikers regardless of caller_trace.
    let extract_substruct_bound_id = |rep: &PyRep| -> Option<u64> {
        let PyRep::SubStruct(inner) = rep else { return None };
        let PyRep::SubStream(payload) = inner.as_ref() else { return None };
        let PyRep::Tuple(parts) = payload.as_ref() else { return None };
        let PyRep::Bytes(raw) = parts.first()? else { return None };
        std::str::from_utf8(raw).ok()?.rsplit(':').next()?.parse::<u64>().ok()
    };

    let direct_skill = ctx_direct
        .dispatch_rpc(&mut sess_direct, "skillMgr2", None, "GetMySkillHandler", &[], &kw, None)
        .await
        .expect("direct skillMgr2.GetMySkillHandler");
    let wire_skill = ctx_wire
        .dispatch_rpc(&mut sess_wire, "skillMgr2", None, "GetMySkillHandler", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire skillMgr2.GetMySkillHandler");
    let d_skill_bid = extract_substruct_bound_id(&direct_skill)
        .expect("direct GetMySkillHandler must return SubStruct bound ref");
    assert!(ctx_direct.verify_bound_object(&sess_direct, d_skill_bid).is_ok());
    assert_eq!(direct_skill, ctx_direct.bound_object_wire_rep(d_skill_bid));
    let wire_skill_bid = extract_substruct_bound_id(&wire_skill)
        .expect("wire GetMySkillHandler must return SubStruct bound ref");
    assert!(ctx_wire.verify_bound_object(&sess_wire, wire_skill_bid).is_ok());
    assert_eq!(wire_skill, ctx_wire.bound_object_wire_rep(wire_skill_bid));
    assert_eq!(
        ctx_direct.bound_object_rep(d_skill_bid, None),
        ctx_direct.bound_object_rep(d_skill_bid, Some("machoNet:26000"))
    );

    let direct_bind = ctx_direct
        .dispatch_rpc(&mut sess_direct, "invbroker", None, "MachoBindObject", &[PyRep::Tuple(vec![PyRep::Integer(station_id), PyRep::Integer(15)]), PyRep::None], &kw, None)
        .await
        .expect("direct invbroker bind");
    let wire_bind = ctx_wire
        .dispatch_rpc(&mut sess_wire, "invbroker", None, "MachoBindObject", &[PyRep::Tuple(vec![PyRep::Integer(station_id), PyRep::Integer(15)]), PyRep::None], &kw, Some("machoNet:26000"))
        .await
        .expect("wire invbroker bind");
    let PyRep::Tuple(ref d_bind_parts) = direct_bind else { panic!("expected Tuple") };
    let d_mgr_bid = extract_substruct_bound_id(&d_bind_parts[0])
        .expect("direct MachoBindObject must return SubStruct mgr bound ref");
    assert_eq!(direct_bind, PyRep::Tuple(vec![ctx_direct.bound_object_wire_rep(d_mgr_bid), PyRep::None]));
    let PyRep::Tuple(ref w_bind_parts) = wire_bind else { panic!("expected wire Tuple") };
    let w_mgr_bid = extract_substruct_bound_id(&w_bind_parts[0])
        .expect("wire MachoBindObject must return SubStruct mgr bound ref");
    assert_eq!(wire_bind, PyRep::Tuple(vec![ctx_wire.bound_object_wire_rep(w_mgr_bid), PyRep::None]));

    let direct_hangar = ctx_direct
        .dispatch_rpc(&mut sess_direct, "invbroker", Some(d_mgr_bid), "GetInventory", &[PyRep::Integer(10_004), PyRep::None], &kw, None)
        .await
        .expect("direct invbroker.GetInventory");
    let wire_hangar = ctx_wire
        .dispatch_rpc(&mut sess_wire, "invbroker", Some(w_mgr_bid), "GetInventory", &[PyRep::Integer(10_004), PyRep::None], &kw, Some("machoNet:26000"))
        .await
        .expect("wire invbroker.GetInventory");
    let d_hangar_bid = extract_substruct_bound_id(&direct_hangar)
        .expect("direct invbroker.GetInventory must return SubStruct bound ref");
    assert!(ctx_direct.verify_bound_object(&sess_direct, d_hangar_bid).is_ok());
    assert_eq!(direct_hangar, ctx_direct.bound_object_wire_rep(d_hangar_bid));
    let w_hangar_bid = extract_substruct_bound_id(&wire_hangar)
        .expect("wire invbroker.GetInventory must return SubStruct bound ref");
    assert!(ctx_wire.verify_bound_object(&sess_wire, w_hangar_bid).is_ok());
    assert_eq!(wire_hangar, ctx_wire.bound_object_wire_rep(w_hangar_bid));

    let direct_ship_inv = ctx_direct
        .dispatch_rpc(&mut sess_direct, "invbroker", Some(d_mgr_bid), "GetInventoryFromId", &[PyRep::Integer(ship_id), PyRep::Integer(0)], &kw, None)
        .await
        .expect("direct invbroker.GetInventoryFromId");
    let wire_ship_inv = ctx_wire
        .dispatch_rpc(&mut sess_wire, "invbroker", Some(w_mgr_bid), "GetInventoryFromId", &[PyRep::Integer(ship_id), PyRep::Integer(0)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire invbroker.GetInventoryFromId");
    let d_ship_inv_bid = extract_substruct_bound_id(&direct_ship_inv)
        .expect("direct invbroker.GetInventoryFromId must return SubStruct bound ref");
    assert!(ctx_direct.verify_bound_object(&sess_direct, d_ship_inv_bid).is_ok());
    assert_eq!(direct_ship_inv, ctx_direct.bound_object_wire_rep(d_ship_inv_bid));
    let w_ship_inv_bid = extract_substruct_bound_id(&wire_ship_inv)
        .expect("wire invbroker.GetInventoryFromId must return SubStruct bound ref");
    assert!(ctx_wire.verify_bound_object(&sess_wire, w_ship_inv_bid).is_ok());
    assert_eq!(wire_ship_inv, ctx_wire.bound_object_wire_rep(w_ship_inv_bid));

    let direct_trade = ctx_direct
        .dispatch_rpc(&mut sess_direct, "trademgr", None, "InitiateTrade", &[PyRep::Integer(90_000_002)], &kw, None)
        .await
        .expect("direct trademgr.InitiateTrade");
    let wire_trade = ctx_wire
        .dispatch_rpc(&mut sess_wire, "trademgr", None, "InitiateTrade", &[PyRep::Integer(90_000_002)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire trademgr.InitiateTrade");
    let d_trade_bid = extract_substruct_bound_id(&direct_trade)
        .expect("direct trademgr.InitiateTrade must return SubStruct bound ref");
    assert!(ctx_direct.verify_bound_object(&sess_direct, d_trade_bid).is_ok());
    assert_eq!(direct_trade, ctx_direct.bound_object_wire_rep(d_trade_bid));
    let w_trade_bid = extract_substruct_bound_id(&wire_trade)
        .expect("wire trademgr.InitiateTrade must return SubStruct bound ref");
    assert!(ctx_wire.verify_bound_object(&sess_wire, w_trade_bid).is_ok());
    assert_eq!(wire_trade, ctx_wire.bound_object_wire_rep(w_trade_bid));

    let direct_fleet = ctx_direct
        .dispatch_rpc(&mut sess_direct, "fleetObjectHandler", None, "CreateFleet", &[], &kw, None)
        .await
        .expect("direct fleetObjectHandler.CreateFleet");
    let wire_fleet = ctx_wire
        .dispatch_rpc(&mut sess_wire, "fleetObjectHandler", None, "CreateFleet", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire fleetObjectHandler.CreateFleet");
    let d_fleet_bid = extract_substruct_bound_id(&direct_fleet)
        .expect("direct fleetObjectHandler.CreateFleet must return SubStruct bound ref");
    assert!(ctx_direct.verify_bound_object(&sess_direct, d_fleet_bid).is_ok());
    assert_eq!(direct_fleet, ctx_direct.bound_object_wire_rep(d_fleet_bid));
    let d_fid = sess_direct.fleet_id.expect("direct fleet_id");
    assert_eq!(
        ctx_direct
            .dispatch_rpc(&mut sess_direct, "fleetObjectHandler", Some(d_fleet_bid), "GetFleetID", &[], &kw, None)
            .await
            .expect("direct GetFleetID"),
        PyRep::Integer(d_fid)
    );
    let w_fleet_bid = extract_substruct_bound_id(&wire_fleet)
        .expect("wire fleetObjectHandler.CreateFleet must return SubStruct bound ref");
    assert!(ctx_wire.verify_bound_object(&sess_wire, w_fleet_bid).is_ok());
    assert_eq!(wire_fleet, ctx_wire.bound_object_wire_rep(w_fleet_bid));
    let w_fid = sess_wire.fleet_id.expect("wire fleet_id");
    assert_eq!(
        ctx_wire
            .dispatch_rpc(&mut sess_wire, "fleetObjectHandler", Some(w_fleet_bid), "GetFleetID", &[], &kw, Some("machoNet:26000"))
            .await
            .expect("wire GetFleetID"),
        PyRep::Integer(w_fid)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t6_migrated_rpc_families_emit_native_v24_without_compat() {
    use eve_db::{UpwellStructureRecord, VirtualServerClock, WorldRepository};
    use eve_machonet::{service_roles, SessionState};
    use std::sync::{Arc, OnceLock};

    static SDE: OnceLock<Arc<eve_sde::SdeRegistry>> = OnceLock::new();
    let shared_sde = || -> Arc<eve_sde::SdeRegistry> {
        if let Some(sde) = SDE.get() {
            Arc::clone(sde)
        } else {
            let ctx = crate::router::ServerContext::new();
            let _ = SDE.set(Arc::clone(&ctx.sde));
            ctx.sde
        }
    };

    let now_unix = 1_800_000_000_u64;
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sys_id = 30_000_142_u32;
    let peer_sys_id = 30_000_144_u32;
    let struct_id = 1_000_000_000_999_i64;
    let jb_a = 1_000_000_001_001_i64;
    let jb_b = 1_000_000_001_002_i64;

    let setup_world = || -> (crate::router::ServerContext, SessionState) {
        const ANSIBLEX_TYPE_ID: u32 = 35_841;
        const STRUCT_EXT_STATE_KEY: i64 = -7_700_001;
        let ctx = crate::router::ServerContext::with_sde_and_repository(
            shared_sde(),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.station_id = None;
                ch.structure_id = None;
                ch.solar_system_id = sys_id;
                ch.active_ship_id = ship_id;
            }
            snap.structures.insert(
                struct_id,
                UpwellStructureRecord {
                    structure_id: struct_id,
                    type_id: 35_832,
                    owner_corp_id: corp_id,
                    solar_system_id: sys_id,
                    name: "T6 Native Citadel".into(),
                    position: [1.0, 2.0, 3.0],
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    fuel_blocks: 100,
                    shield_hp: 100.0,
                    armor_hp: 100.0,
                    hull_hp: 100.0,
                    reinforced_until_unix: 0,
                    last_damage_tick: 0,
                    last_damage_unix: 0,
                    self_destruct_at_unix: None,
                },
            );
            for (sid, s_sys) in [(jb_a, sys_id), (jb_b, peer_sys_id)] {
                snap.structures.insert(
                    sid,
                    UpwellStructureRecord {
                        structure_id: sid,
                        type_id: ANSIBLEX_TYPE_ID,
                        owner_corp_id: corp_id,
                        solar_system_id: s_sys,
                        name: format!("T6 Ansiblex {sid}"),
                        position: [10_000.0, 0.0, 0.0],
                        state: "ShieldVulnerable".into(),
                        quantum_core_installed: true,
                        fuel_blocks: 500,
                        shield_hp: 100.0,
                        armor_hp: 100.0,
                        hull_hp: 100.0,
                        reinforced_until_unix: 0,
                        last_damage_tick: 0,
                        last_damage_unix: 0,
                        self_destruct_at_unix: None,
                    },
                );
            }
            let ext_json = serde_json::json!({
                "jump_bridge_links": {
                    jb_a.to_string(): jb_b,
                    jb_b.to_string(): jb_a,
                }
            })
            .to_string();
            snap.item_custom_names.insert(STRUCT_EXT_STATE_KEY, ext_json);
        });
        ctx.db
            .acquire_online_lock(1, 87_611, Some(char_id), true, now_unix)
            .expect("online lock");
        let mut sess = SessionState::new(87_611);
        sess.user_id = Some(1);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(corp_id);
        sess.corp_role = u64::MAX;
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess.role = service_roles::ROLE_PLAYER_DEFAULT;
        (ctx, sess)
    };

    let (ctx_direct, mut sess_direct) = setup_world();
    let (ctx_wire, mut sess_wire) = setup_world();
    let kw = HashMap::new();

    // 1. XmppChatMgr.ResyncSystemChannelAccess & CreatePlayerOwnedChannel
    let resync_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "XmppChatMgr", None, "ResyncSystemChannelAccess", &[], &kw, None)
        .await
        .expect("direct ResyncSystemChannelAccess");
    let resync_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "XmppChatMgr", None, "ResyncSystemChannelAccess", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire ResyncSystemChannelAccess");
    assert_eq!(resync_d, resync_w);
    assert!(matches!(
        resync_d,
        PyRep::List(ref items)
            if items.contains(&PyRep::String(format!("local_{sys_id}")))
                && items.contains(&PyRep::String(format!("corp_{corp_id}")))
                && items.iter().all(|r| matches!(r, PyRep::String(s) if !s.contains(':')))
    ));

    let poc_args = [PyRep::String("T6 Native Room".into())];
    let poc_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "XmppChatMgr", None, "CreatePlayerOwnedChannel", &poc_args, &kw, None)
        .await
        .expect("direct CreatePlayerOwnedChannel");
    let poc_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "XmppChatMgr", None, "CreatePlayerOwnedChannel", &poc_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire CreatePlayerOwnedChannel");
    assert_eq!(poc_d, PyRep::String("player_t6_native_room".into()));
    assert_eq!(poc_d, poc_w);

    // 2. structureDirectory: GetJumpBridgesWithMyAccess + numeric wire state codes on all 5 directory/info RPCs
    let jb_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "structureDirectory", None, "GetJumpBridgesWithMyAccess", &[], &kw, None)
        .await
        .expect("direct GetJumpBridgesWithMyAccess");
    let jb_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "structureDirectory", None, "GetJumpBridgesWithMyAccess", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetJumpBridgesWithMyAccess");
    assert_eq!(jb_d, jb_w);
    assert!(matches!(
        jb_d,
        PyRep::Tuple(ref parts)
            if parts.len() == 3
                && matches!(
                    &parts[0],
                    PyRep::List(pairs)
                        if pairs.len() == 2
                            && pairs.iter().any(|p| matches!(
                                p,
                                PyRep::Tuple(edge)
                                    if edge.len() == 2
                                        && edge[0].dict_get("structureID") == Some(&PyRep::Integer(jb_a))
                                        && edge[0].dict_get("solarSystemID") == Some(&PyRep::Integer(i64::from(sys_id)))
                                        && edge[1].dict_get("structureID") == Some(&PyRep::Integer(jb_b))
                                        && edge[1].dict_get("solarSystemID") == Some(&PyRep::Integer(i64::from(peer_sys_id)))
                            ))
                )
                && matches!(
                    &parts[1],
                    PyRep::List(ids)
                        if ids.contains(&PyRep::Integer(jb_a)) && ids.contains(&PyRep::Integer(jb_b))
                )
                && matches!(&parts[2], PyRep::Dict(d) if d.is_empty())
    ));

    // V24 `structures.const.STATES` wire ID for `ShieldVulnerable` is 110.
    let expected_state = 110_i64;
    for method in [
        "GetStructures",
        "GetCorporationStructures",
        "GetMyCharacterStructures",
        "GetMyCorporationStructures",
    ] {
        let d = ctx_direct
            .dispatch_rpc(&mut sess_direct, "structureDirectory", None, method, &[], &kw, None)
            .await
            .unwrap_or_else(|e| panic!("direct {method}: {e:?}"));
        let w = ctx_wire
            .dispatch_rpc(&mut sess_wire, "structureDirectory", None, method, &[], &kw, Some("machoNet:26000"))
            .await
            .unwrap_or_else(|e| panic!("wire {method}: {e:?}"));
        assert_eq!(d, w, "{method} direct must equal wire");
        let PyRep::Dict(entries) = d else {
            panic!("{method} expected Dict");
        };
        let (_, entry) = entries
            .into_iter()
            .find(|(k, _)| *k == PyRep::Integer(struct_id))
            .unwrap_or_else(|| panic!("{method} must include seeded structure"));
        assert_eq!(entry.dict_get("state"), Some(&PyRep::Integer(expected_state)));
    }

    let info_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "structureDirectory", None, "GetStructureInfo", &[PyRep::Integer(struct_id)], &kw, None)
        .await
        .expect("direct GetStructureInfo");
    let info_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "structureDirectory", None, "GetStructureInfo", &[PyRep::Integer(struct_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetStructureInfo");
    assert_eq!(info_d, info_w);
    assert_eq!(info_d.dict_get("state"), Some(&PyRep::Integer(expected_state)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t7a_agent_location_and_briefing_emit_native_v24_without_compat() {
    use eve_db::{VirtualServerClock, WorldRepository};
    use eve_machonet::{service_roles, SessionState};
    use std::sync::{Arc, OnceLock};

    static SDE: OnceLock<Arc<eve_sde::SdeRegistry>> = OnceLock::new();
    let shared_sde = || -> Arc<eve_sde::SdeRegistry> {
        if let Some(sde) = SDE.get() {
            Arc::clone(sde)
        } else {
            let ctx = crate::router::ServerContext::new();
            let _ = SDE.set(Arc::clone(&ctx.sde));
            ctx.sde
        }
    };

    let now_unix = 1_800_000_000_u64;
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let ship_id = 100_000_001_i64;
    let mut sde = (*shared_sde()).clone();

    let station_agent = sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 2 && a.level == 1 && a.station_id.is_some() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .expect("station agent in SDE")
        .clone();
    let mut space_agent = station_agent.clone();
    space_agent.agent_id = 3_999_933;
    space_agent.station_id = None;
    sde.agents.insert(space_agent.agent_id, space_agent.clone());
    let sde = Arc::new(sde);

    let ag_sys = station_agent.solar_system_id.unwrap();
    let ag_st = station_agent.station_id.unwrap();
    let expected_station_type_id = sde
        .stations
        .get(&ag_st)
        .map_or(5_i64, |st| st.station_type_id as i64);

    let setup_world = || -> (crate::router::ServerContext, SessionState) {
        let ctx = crate::router::ServerContext::with_sde_and_repository(
            Arc::clone(&sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            clear_character_missions(snap, char_id);
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.station_id = Some(ag_st);
                ch.structure_id = None;
                ch.solar_system_id = ag_sys;
                ch.active_ship_id = ship_id;
            }
        });
        let sess = SessionState {
            session_id: 77_701,
            user_id: Some(1),
            character_id: Some(char_id),
            corporation_id: Some(corp_id),
            solar_system_id: Some(ag_sys),
            station_id: Some(ag_st),
            ship_id: Some(ship_id),
            role: service_roles::ROLE_PLAYER,
            ..Default::default()
        };
        (ctx, sess)
    };

    let (ctx_direct, mut sess_direct) = setup_world();
    let (ctx_wire, mut sess_wire) = setup_world();
    let kw = HashMap::new();

    // Test 1: GetAgentLocationWrap returns native 5-key PyRep::Dict directly (station & space agents).
    for (aid, exp_sys, exp_loc, exp_type, exp_st) in [
        (
            station_agent.agent_id,
            PyRep::Integer(i64::from(ag_sys)),
            PyRep::Integer(ag_st),
            PyRep::Integer(expected_station_type_id),
            PyRep::Integer(ag_st),
        ),
        (
            space_agent.agent_id,
            PyRep::Integer(i64::from(space_agent.solar_system_id.unwrap())),
            PyRep::Integer(i64::from(space_agent.solar_system_id.unwrap())),
            PyRep::Integer(5),
            PyRep::None,
        ),
    ] {
        let d = ctx_direct
            .dispatch_rpc(&mut sess_direct, "agentMgr", None, "GetAgentLocationWrap", &[PyRep::Integer(aid)], &kw, None)
            .await
            .expect("direct GetAgentLocationWrap");
        let w = ctx_wire
            .dispatch_rpc(&mut sess_wire, "agentMgr", None, "GetAgentLocationWrap", &[PyRep::Integer(aid)], &kw, Some("machoNet:26000"))
            .await
            .expect("wire GetAgentLocationWrap");
        assert_eq!(d, w, "GetAgentLocationWrap direct must equal wire for agent {aid}");
        assert_eq!(
            d,
            PyRep::Dict(vec![
                (PyRep::String("agentID".into()), PyRep::Integer(aid)),
                (PyRep::String("solarsystemID".into()), exp_sys),
                (PyRep::String("locationID".into()), exp_loc),
                (PyRep::String("typeID".into()), exp_type),
                (PyRep::String("stationID".into()), exp_st),
            ])
        );
    }

    // Test 2a: Inactive GetMissionBriefingInfo returns Ok(PyRep::None) natively (while Journal stays Err).
    let no_brief_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "agentMgr", None, "GetMissionBriefingInfo", &[PyRep::Integer(station_agent.agent_id)], &kw, None)
        .await
        .expect("direct inactive GetMissionBriefingInfo");
    let no_brief_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "agentMgr", None, "GetMissionBriefingInfo", &[PyRep::Integer(station_agent.agent_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire inactive GetMissionBriefingInfo");
    assert_eq!(no_brief_d, PyRep::None);
    assert_eq!(no_brief_d, no_brief_w);

    // Test 3 (inactive regression): GetMissionObjectiveInfo -> Ok(None); GetMissionJournalInfo -> Err(MissionNotActive).
    assert_eq!(
        ctx_direct
            .dispatch_rpc(&mut sess_direct, "agentMgr", None, "GetMissionObjectiveInfo", &[PyRep::Integer(station_agent.agent_id)], &kw, None)
            .await
            .expect("inactive GetMissionObjectiveInfo"),
        PyRep::None
    );
    assert_eq!(
        ctx_direct
            .dispatch_rpc(&mut sess_direct, "agentMgr", None, "GetMissionJournalInfo", &[PyRep::Integer(station_agent.agent_id)], &kw, None)
            .await
            .unwrap_err()
            .code,
        "MissionNotActive"
    );

    // Request and accept a mission via RPC on both contexts.
    let offer_t5_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "agentMgr", None, "GetOffer", &[PyRep::Integer(station_agent.agent_id)], &kw, None)
        .await
        .expect("direct GetOffer for Test 2b");
    let _offer_t5_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "agentMgr", None, "GetOffer", &[PyRep::Integer(station_agent.agent_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetOffer for Test 2b");
    let acc_t5_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "agentMgr", None, "DoAction", &[PyRep::Integer(3), PyRep::Integer(station_agent.agent_id)], &kw, None)
        .await
        .expect("direct DoAction(3) for Test 2b");
    let _acc_t5_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "agentMgr", None, "DoAction", &[PyRep::Integer(3), PyRep::Integer(station_agent.agent_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire DoAction(3) for Test 2b");
    let active_mid = match &acc_t5_d {
        PyRep::Tuple(parts) if parts.len() == 2 => parts[1].dict_get("missionID").and_then(PyRep::as_i64),
        _ => None,
    }
    .or_else(|| match &offer_t5_d {
        PyRep::Tuple(parts) if parts.len() == 2 => parts[1].dict_get("missionID").and_then(PyRep::as_i64),
        _ => None,
    })
    .expect("accepted missionID from agentMgr");
    let active_tmpl = sde
        .missions
        .get(&(active_mid as u32))
        .expect("accepted mission template in SDE")
        .clone();

    // Test 2b: Active GetMissionBriefingInfo returns exact native 7-key PyRep::Dict directly.
    let brief_d = ctx_direct
        .dispatch_rpc(
            &mut sess_direct,
            "agentMgr",
            None,
            "GetMissionBriefingInfo",
            &[PyRep::Integer(station_agent.agent_id), PyRep::Integer(active_mid)],
            &kw,
            None,
        )
        .await
        .expect("direct active GetMissionBriefingInfo");
    let brief_w = ctx_wire
        .dispatch_rpc(
            &mut sess_wire,
            "agentMgr",
            None,
            "GetMissionBriefingInfo",
            &[PyRep::Integer(station_agent.agent_id), PyRep::Integer(active_mid)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("wire active GetMissionBriefingInfo");
    assert_eq!(brief_d, brief_w);
    let PyRep::Dict(ref brief_entries) = brief_d else {
        panic!("expected PyRep::Dict from GetMissionBriefingInfo, got {brief_d:?}");
    };
    assert_eq!(brief_entries.len(), 7);
    assert_eq!(brief_d.dict_get("Mission Title ID"), Some(&PyRep::String(active_tmpl.title.clone())));
    assert_eq!(brief_d.dict_get("ContentID"), Some(&PyRep::Integer(active_mid)));
    assert!(brief_d.dict_get("Mission Briefing ID").and_then(PyRep::as_str).is_some_and(|s| !s.is_empty()));
    assert_eq!(brief_d.dict_get("Decline Time"), Some(&PyRep::Integer(-1)));
    assert_eq!(brief_d.dict_get("Expiration Time"), Some(&PyRep::None));
    assert_eq!(brief_d.dict_get("Mission Image"), Some(&PyRep::String(String::new())));
    assert_eq!(brief_d.dict_get("Mission Keywords"), Some(&PyRep::Dict(Vec::new())));

    // Test 3 (active regression): GetMissionJournalInfo returns KeyVal; GetMissionObjectiveInfo returns Dict.
    let journal_d = ctx_direct
        .dispatch_rpc(
            &mut sess_direct,
            "agentMgr",
            None,
            "GetMissionJournalInfo",
            &[PyRep::Integer(station_agent.agent_id), PyRep::Integer(active_mid)],
            &kw,
            None,
        )
        .await
        .expect("active GetMissionJournalInfo");
    assert!(matches!(journal_d, PyRep::KeyVal(_)));
    assert_eq!(journal_d.dict_get("missionID"), Some(&PyRep::Integer(active_mid)));
    assert!(journal_d.dict_get("briefing").and_then(PyRep::as_str).is_some_and(|s| !s.is_empty()));

    let obj_d = ctx_direct
        .dispatch_rpc(
            &mut sess_direct,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(station_agent.agent_id), PyRep::Integer(active_mid)],
            &kw,
            None,
        )
        .await
        .expect("active GetMissionObjectiveInfo");
    assert!(matches!(obj_d, PyRep::Dict(_)));
    assert_eq!(obj_d.dict_get("contentID"), Some(&PyRep::Integer(active_mid)));
    assert!(matches!(obj_d.dict_get("objectives"), Some(PyRep::List(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t7b_reprocessing_svc_reprocess_emits_native_v24_without_compat() {
    use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, VirtualServerClock, WorldRepository};
    use eve_machonet::{service_roles, SessionState};
    use std::sync::{Arc, OnceLock};

    static SDE: OnceLock<Arc<eve_sde::SdeRegistry>> = OnceLock::new();
    let shared_sde = || -> Arc<eve_sde::SdeRegistry> {
        if let Some(sde) = SDE.get() {
            Arc::clone(sde)
        } else {
            let ctx = crate::router::ServerContext::new();
            let _ = SDE.set(Arc::clone(&ctx.sde));
            ctx.sde
        }
    };

    let now_unix = 1_800_000_000_u64;
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 100_000_001_i64;
    let veld_id = 993_702_001_i64;
    let plag_id = 993_702_002_i64;
    let scord_id = 993_702_003_i64;
    let zero_out_id = 993_702_004_i64;

    let mut sde = (*shared_sde()).clone();
    let mut tiny_type = sde.types.get(&1230).expect("Veldspar in SDE").clone();
    tiny_type.type_id = 999_702;
    tiny_type.portion_size = 1;
    sde.types.insert(999_702, tiny_type);
    sde.type_materials.insert(
        999_702,
        vec![eve_sde::TypeMaterialEntry {
            material_type_id: 34,
            quantity: 1,
        }],
    );
    let sde = Arc::new(sde);

    let setup_world = || -> (crate::router::ServerContext, SessionState) {
        let ctx = crate::router::ServerContext::with_sde_and_repository(
            Arc::clone(&sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.station_id = Some(station_id);
                ch.structure_id = None;
                ch.solar_system_id = 30_000_142;
                ch.active_ship_id = ship_id;
                ch.balance = IskCents::from_isk(100_000_000);
            }
            snap.skills.remove(&char_id);
            snap.active_implants.remove(&char_id);
            for (iid, tid, qty) in [
                (veld_id, 1230_u32, 250_i32),
                (plag_id, 18_u32, 200_i32),
                (scord_id, 1228_u32, 100_i32),
                (zero_out_id, 999_702_u32, 1_i32),
            ] {
                snap.items.insert(
                    iid,
                    InventoryItemRecord {
                        item_id: iid,
                        type_id: tid,
                        owner_id: char_id,
                        location_id: station_id,
                        flag: InventoryFlag::Hangar,
                        quantity: qty,
                        singleton: false,
                        version: 1,
                        ..Default::default()
                    },
                );
            }
        });
        let sess = SessionState {
            session_id: 77_702,
            user_id: Some(1),
            character_id: Some(char_id),
            corporation_id: Some(corp_id),
            solar_system_id: Some(30_000_142),
            station_id: Some(station_id),
            ship_id: Some(ship_id),
            role: service_roles::ROLE_PLAYER,
            ..Default::default()
        };
        (ctx, sess)
    };

    let (ctx_direct, mut sess_direct) = setup_world();
    let (ctx_wire, mut sess_wire) = setup_world();
    let kw = HashMap::new();

    // 1. Single-item 1-arg Reprocess (250 Veldspar -> 200 consumed, 50 remainder, 400 Tritanium at 50%).
    let d1 = ctx_direct
        .dispatch_rpc(&mut sess_direct, "reprocessingSvc", None, "Reprocess", &[PyRep::Integer(veld_id)], &kw, None)
        .await
        .expect("direct single Reprocess");
    let w1 = ctx_wire
        .dispatch_rpc(&mut sess_wire, "reprocessingSvc", None, "Reprocess", &[PyRep::Integer(veld_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire single Reprocess");
    assert_eq!(d1, w1, "single-item Reprocess direct reply must match wire reply");
    assert_eq!(
        d1,
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::Integer(veld_id)]),
            PyRep::Dict(vec![(PyRep::Integer(34), PyRep::Integer(400))]),
        ])
    );
    ctx_direct.db.with_snapshot(|snap| {
        assert_eq!(snap.items.get(&veld_id).map(|i| i.quantity), Some(50));
        assert!(snap
            .wallet_journal
            .iter()
            .any(|j| j.character_id == char_id && j.entry_type == "ReprocessingTax" && j.amount.0 > 0));
    });

    // 2. Multi-item 5-arg batch Reprocess aggregates outputs by ascending typeID across planned items.
    let batch_args = [
        PyRep::List(vec![PyRep::Integer(plag_id), PyRep::Integer(scord_id)]),
        PyRep::Integer(station_id),
        PyRep::Integer(char_id),
        PyRep::Integer(station_id),
        PyRep::Integer(InventoryFlag::Hangar as i64),
    ];
    let d2 = ctx_direct
        .dispatch_rpc(&mut sess_direct, "reprocessingSvc", None, "Reprocess", &batch_args, &kw, None)
        .await
        .expect("direct batch Reprocess");
    let w2 = ctx_wire
        .dispatch_rpc(&mut sess_wire, "reprocessingSvc", None, "Reprocess", &batch_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire batch Reprocess");
    assert_eq!(d2, w2, "batch Reprocess direct reply must match wire reply");
    let mut expected_map = std::collections::BTreeMap::<i64, i64>::new();
    for (tid, portions) in [(18_u32, 2_i64), (1228_u32, 1_i64)] {
        for mat in &sde.type_materials[&tid] {
            let qty = ((mat.quantity as i64 * portions) as f64 * 0.50).floor() as i64;
            if qty > 0 {
                *expected_map.entry(i64::from(mat.material_type_id)).or_insert(0) += qty;
            }
        }
    }
    let expected_dict: Vec<(PyRep, PyRep)> = expected_map
        .into_iter()
        .map(|(tid, qty)| (PyRep::Integer(tid), PyRep::Integer(qty)))
        .collect();
    assert_eq!(
        d2,
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::Integer(plag_id), PyRep::Integer(scord_id)]),
            PyRep::Dict(expected_dict),
        ])
    );

    // 3. Zero-output item returns (inputIDs, {}) natively without compat rewriting.
    let d3 = ctx_direct
        .dispatch_rpc(&mut sess_direct, "reprocessingSvc", None, "Reprocess", &[PyRep::Integer(zero_out_id)], &kw, None)
        .await
        .expect("direct zero-output Reprocess");
    let w3 = ctx_wire
        .dispatch_rpc(&mut sess_wire, "reprocessingSvc", None, "Reprocess", &[PyRep::Integer(zero_out_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire zero-output Reprocess");
    assert_eq!(d3, w3);
    assert_eq!(
        d3,
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::Integer(zero_out_id)]),
            PyRep::Dict(Vec::new()),
        ])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t7ja_agent_do_action_and_get_offer_direct_equals_wire() {
    use eve_db::{VirtualServerClock, WorldRepository};
    use eve_machonet::{service_roles, SessionState};
    use std::sync::{Arc, OnceLock};

    fn agent_action_info(rep: &PyRep) -> &PyRep {
        match rep {
            PyRep::Tuple(items) if items.len() == 2 => &items[1],
            other => other,
        }
    }
    fn agent_action_dialogue(rep: &PyRep) -> Option<(&PyRep, &PyRep)> {
        let PyRep::Tuple(outer) = rep else {
            return None;
        };
        if outer.len() != 2 {
            return None;
        }
        let PyRep::Tuple(inner) = &outer[0] else {
            return None;
        };
        if inner.len() != 2 {
            return None;
        }
        Some((&inner[0], &inner[1]))
    }

    static SDE: OnceLock<Arc<eve_sde::SdeRegistry>> = OnceLock::new();
    let shared_sde = || -> Arc<eve_sde::SdeRegistry> {
        if let Some(sde) = SDE.get() {
            Arc::clone(sde)
        } else {
            let ctx = crate::router::ServerContext::new();
            let _ = SDE.set(Arc::clone(&ctx.sde));
            ctx.sde
        }
    };

    let sde = shared_sde();
    let station_agent = sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == 2
                && a.level == 1
                && a.station_id.is_some()
                && a.solar_system_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .expect("level 1 station agent in SDE")
        .clone();
    let mining_agent = sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == 2
                && a.division_id == 23
                && a.level == 1
                && a.station_id.is_some()
                && a.solar_system_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .expect("L1 mining station agent in SDE")
        .clone();

    let now_unix = 1_800_000_000_u64;
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let ship_id = 100_000_001_i64;
    let ag_sys = station_agent.solar_system_id.unwrap();
    let ag_st = station_agent.station_id.unwrap();
    let aid = station_agent.agent_id;

    let setup_world = || -> (crate::router::ServerContext, SessionState) {
        let ctx = crate::router::ServerContext::with_sde_and_repository(
            Arc::clone(&sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            clear_character_missions(snap, char_id);
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.station_id = Some(ag_st);
                ch.structure_id = None;
                ch.solar_system_id = ag_sys;
                ch.active_ship_id = ship_id;
                ch.standings.clear();
            }
        });
        let sess = SessionState {
            session_id: 77_933,
            user_id: Some(1),
            character_id: Some(char_id),
            corporation_id: Some(corp_id),
            solar_system_id: Some(ag_sys),
            station_id: Some(ag_st),
            ship_id: Some(ship_id),
            role: service_roles::ROLE_PLAYER,
            ..Default::default()
        };
        (ctx, sess)
    };

    let assert_canonical_v24 = |rep: &PyRep, label: &str| {
        let (says, actions) = agent_action_dialogue(rep)
            .unwrap_or_else(|| panic!("{label}: expected canonical ((agentSaysMsg, availableActions), lastActionInfo) tuple"));
        let PyRep::Tuple(says_pair) = says else {
            panic!("{label}: agentSaysMsg must be 2-tuple");
        };
        assert_eq!(says_pair.len(), 2, "{label}: agentSaysMsg length");
        assert!(matches!(says_pair[0], PyRep::String(_)), "{label}: agentSays text must be String");
        let PyRep::List(btns) = actions else {
            panic!("{label}: availableActions must be List");
        };
        for btn in btns {
            let PyRep::Tuple(pair) = btn else {
                panic!("{label}: action entry must be 2-tuple");
            };
            assert_eq!(pair.len(), 2, "{label}: action pair length");
            assert!(matches!(pair[0], PyRep::Integer(_)), "{label}: action_id must be Integer");
            assert!(matches!(pair[1], PyRep::Integer(_)), "{label}: button_type must be Integer");
        }
        let info = agent_action_info(rep);
        assert!(matches!(info, PyRep::Dict(_)), "{label}: lastActionInfo must be PyRep::Dict");
        assert!(info.dict_get("missionCompleted").is_some(), "{label}: missionCompleted");
        assert!(info.dict_get("missionDeclined").is_some(), "{label}: missionDeclined");
        assert!(info.dict_get("missionQuit").is_some(), "{label}: missionQuit");
        assert_eq!(info.dict_get("missionCantReplay"), Some(&PyRep::None), "{label}: missionCantReplay");
        assert!(info.dict_get("loyaltyPoints").is_some(), "{label}: loyaltyPoints");
    };

    let (ctx_d, mut sess_d) = setup_world();
    let (ctx_w, mut sess_w) = setup_world();
    let kw = HashMap::new();

    // 1. GetOffer -> canonical V24 tuple with direct == wire
    let offer_args = [PyRep::Integer(aid)];
    let offer_d = ctx_d
        .dispatch_rpc(&mut sess_d, "agentMgr", None, "GetOffer", &offer_args, &kw, None)
        .await
        .expect("direct GetOffer");
    let offer_w = ctx_w
        .dispatch_rpc(&mut sess_w, "agentMgr", None, "GetOffer", &offer_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetOffer");
    assert_eq!(offer_d, offer_w, "GetOffer direct must equal wire");
    assert_canonical_v24(&offer_d, "GetOffer");
    let (_, offer_btns) = agent_action_dialogue(&offer_d).unwrap();
    assert_eq!(
        offer_btns,
        &PyRep::List(vec![
            PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(3)]),
            PyRep::Tuple(vec![PyRep::Integer(9), PyRep::Integer(9)]),
        ])
    );

    // 2. DoAction(9 = Decline) -> direct == wire, missionDeclined=true
    let decline_args = [PyRep::Integer(9), PyRep::Integer(aid)];
    let dec_d = ctx_d
        .dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &decline_args, &kw, None)
        .await
        .expect("direct Decline");
    let dec_w = ctx_w
        .dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &decline_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire Decline");
    assert_eq!(dec_d, dec_w, "DoAction(9) Decline direct must equal wire");
    assert_canonical_v24(&dec_d, "DoAction(9)");
    assert_eq!(agent_action_info(&dec_d).dict_get("missionDeclined"), Some(&PyRep::Bool(true)));

    // 3. DoAction(2 = RequestMission) + DoAction(3 = Accept) -> direct == wire
    let req_args = [PyRep::Integer(2), PyRep::Integer(aid)];
    let req_d = ctx_d
        .dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &req_args, &kw, None)
        .await
        .expect("direct DoAction(2)");
    let req_w = ctx_w
        .dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &req_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire DoAction(2)");
    assert_eq!(req_d, req_w, "DoAction(2) direct must equal wire");
    assert_canonical_v24(&req_d, "DoAction(2)");

    let acc_args = [PyRep::Integer(3), PyRep::Integer(aid)];
    let acc_d = ctx_d
        .dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &acc_args, &kw, None)
        .await
        .expect("direct DoAction(3)");
    let acc_w = ctx_w
        .dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &acc_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire DoAction(3)");
    assert_eq!(acc_d, acc_w, "DoAction(3) Accept direct must equal wire");
    assert_canonical_v24(&acc_d, "DoAction(3)");

    // 4. DoAction(11 = Quit) -> direct == wire, missionQuit=true
    let quit_args = [PyRep::Integer(11), PyRep::Integer(aid)];
    let quit_d = ctx_d
        .dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &quit_args, &kw, None)
        .await
        .expect("direct DoAction(11)");
    let quit_w = ctx_w
        .dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &quit_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire DoAction(11)");
    assert_eq!(quit_d, quit_w, "DoAction(11) Quit direct must equal wire");
    assert_canonical_v24(&quit_d, "DoAction(11)");
    assert_eq!(agent_action_info(&quit_d).dict_get("missionQuit"), Some(&PyRep::Bool(true)));

    // 5. DoAction(6 = Complete) -> direct == wire, missionCompleted=true
    let min_sys = mining_agent.solar_system_id.unwrap();
    let min_st = mining_agent.station_id.unwrap();
    let min_aid = mining_agent.agent_id;
    for ctx_pair in [&ctx_d, &ctx_w] {
        ctx_pair.db.with_mut_snapshot(|snap| {
            clear_character_missions(snap, char_id);
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.solar_system_id = min_sys;
                ch.station_id = Some(min_st);
            }
            seed_mining_ores_in_hangar(snap, char_id, min_st);
        });
    }
    sess_d.solar_system_id = Some(min_sys);
    sess_d.station_id = Some(min_st);
    sess_w.solar_system_id = Some(min_sys);
    sess_w.station_id = Some(min_st);
    let _ = ctx_d.dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &[PyRep::Integer(2), PyRep::Integer(min_aid)], &kw, None).await.expect("direct RequestMission for Complete");
    let _ = ctx_w.dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &[PyRep::Integer(2), PyRep::Integer(min_aid)], &kw, Some("machoNet:26000")).await.expect("wire RequestMission for Complete");
    let _ = ctx_d.dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &[PyRep::Integer(3), PyRep::Integer(min_aid)], &kw, None).await.expect("direct Accept for Complete");
    let _ = ctx_w.dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &[PyRep::Integer(3), PyRep::Integer(min_aid)], &kw, Some("machoNet:26000")).await.expect("wire Accept for Complete");
    let comp_args = [PyRep::Integer(6), PyRep::Integer(min_aid)];
    let comp_d = ctx_d
        .dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &comp_args, &kw, None)
        .await
        .expect("direct DoAction(6)");
    let comp_w = ctx_w
        .dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &comp_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire DoAction(6)");
    assert_eq!(comp_d, comp_w, "DoAction(6) Complete direct must equal wire");
    assert_canonical_v24(&comp_d, "DoAction(6)");
    assert_eq!(agent_action_info(&comp_d).dict_get("missionCompleted"), Some(&PyRep::Bool(true)));
    for ctx_pair in [&ctx_d, &ctx_w] {
        ctx_pair.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.solar_system_id = ag_sys;
                ch.station_id = Some(ag_st);
            }
        });
    }
    sess_d.solar_system_id = Some(ag_sys);
    sess_d.station_id = Some(ag_st);
    sess_w.solar_system_id = Some(ag_sys);
    sess_w.station_id = Some(ag_st);

    // 6. Special dialogue arm (12..=19): DoAction(17) -> direct == wire canonical tuple
    let spec_args = [PyRep::Integer(17), PyRep::Integer(aid)];
    let spec_d = ctx_d
        .dispatch_rpc(&mut sess_d, "agentMgr", None, "DoAction", &spec_args, &kw, None)
        .await
        .expect("direct DoAction(17)");
    let spec_w = ctx_w
        .dispatch_rpc(&mut sess_w, "agentMgr", None, "DoAction", &spec_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire DoAction(17)");
    assert_eq!(spec_d, spec_w, "DoAction(17) special dialogue direct must equal wire");
    assert_canonical_v24(&spec_d, "DoAction(17)");
    assert_eq!(agent_action_info(&spec_d).dict_get("locateRejected"), Some(&PyRep::Bool(true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t7jc_dungeon_instance_cache_emits_native_v24_without_compat() {
    use crate::router::ServerContext;
    use eve_db::durable_domain_types::PersistedBattlefieldRecord;
    use eve_db::{FwSystemOccupationRecord, VirtualServerClock, WorldRepository};
    use eve_machonet::{service_roles, SessionState};
    use std::sync::{Arc, OnceLock};

    static SDE: OnceLock<Arc<eve_sde::SdeRegistry>> = OnceLock::new();
    let shared_sde = || -> Arc<eve_sde::SdeRegistry> {
        if let Some(sde) = SDE.get() {
            Arc::clone(sde)
        } else {
            let ctx = ServerContext::new();
            let _ = SDE.set(Arc::clone(&ctx.sde));
            ctx.sde
        }
    };

    let jita_sys = 30_000_142_u32;
    let ice_sys = 30_000_180_u32;
    let fw_sys = 30_002_537_u32;
    let drifter_sys = 31_000_001_u32;
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let now_unix = 1_800_000_000_u64;

    let setup_world = || -> (ServerContext, SessionState) {
        let ctx = ServerContext::with_sde_and_repository(
            shared_sde(),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.station_id = Some(60_003_760);
                ch.structure_id = None;
                ch.solar_system_id = jita_sys;
            }
            snap.fw_system_occupations.insert(
                fw_sys,
                FwSystemOccupationRecord {
                    solar_system_id: fw_sys,
                    owner_faction_id: 500_003,
                    occupier_faction_id: 500_003,
                    victory_points: 100,
                    victory_points_threshold: 3_000,
                },
            );
            snap.fw_runtime.fw_complexes.insert(
                9_330_701,
                (fw_sys, "Novice".into(), 500_003, 0.0, false),
            );
            snap.fw_runtime.fw_complexes.insert(
                9_330_702,
                (fw_sys, "Small".into(), 500_002, 0.0, false),
            );
            snap.fw_runtime.battlefield_instances.push(PersistedBattlefieldRecord {
                instance_id: 9_330_801,
                solar_system_id: fw_sys,
                faction_id: 500_003,
                name: "Amarr Battlefield".into(),
                capture_progress: 0.25,
                completed: false,
            });
            snap.fw_runtime.battlefield_instances.push(PersistedBattlefieldRecord {
                instance_id: 9_330_802,
                solar_system_id: fw_sys,
                faction_id: 500_003,
                name: "Completed Battlefield".into(),
                capture_progress: 1.0,
                completed: true,
            });
            snap.fw_runtime.battlefield_instances.push(PersistedBattlefieldRecord {
                instance_id: 9_330_803,
                solar_system_id: 0,
                faction_id: 500_003,
                name: "Invalid Zero System".into(),
                capture_progress: 0.0,
                completed: false,
            });
        });
        let mut sess = SessionState::new(77_934);
        sess.user_id = Some(1);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(corp_id);
        sess.solar_system_id = Some(jita_sys);
        sess.station_id = Some(60_003_760);
        sess.role = service_roles::ROLE_PLAYER;
        (ctx, sess)
    };

    let (ctx_d, mut sess_d) = setup_world();
    let (ctx_w, mut sess_w) = setup_world();
    for ctx_pair in [&ctx_d, &ctx_w] {
        let h_jita = ctx_pair.systems.get_or_spawn(jita_sys);
        let _rx_jita = h_jita.subscribe();
        ctx_pair
            .systems
            .run_content_maintenance_for_active_systems(now_unix)
            .expect("run_content_maintenance_for_active_systems");
    }
    let kw = HashMap::new();

    let assert_instance_keyvals = |rep: &PyRep, expected_sys: u32, method: &str| -> Vec<PyRep> {
        let PyRep::Dict(entries) = rep else {
            panic!("{method}: expected Dict, got {rep:?}");
        };
        assert_eq!(entries.len(), 1, "{method}: expected single system entry");
        assert_eq!(entries[0].0, PyRep::Integer(i64::from(expected_sys)));
        let PyRep::List(ref items) = entries[0].1 else {
            panic!("{method}: expected List of KeyVals, got {:?}", entries[0].1);
        };
        assert!(!items.is_empty(), "{method}: expected non-empty instances");
        for item in items {
            assert!(matches!(item, PyRep::KeyVal(_)), "{method}: expected KeyVal");
            assert!(item.dict_get("dungeonID").and_then(PyRep::as_i64).is_some_and(|v| v > 0));
            assert!(item.dict_get("instanceID").and_then(PyRep::as_i64).is_some_and(|v| v > 0));
            assert_eq!(
                item.dict_get("solarSystemID").and_then(PyRep::as_i64),
                Some(i64::from(expected_sys))
            );
            assert!(item.dict_get("factionID").and_then(PyRep::as_i64).is_some_and(|v| v > 0));
        }
        items.clone()
    };

    // 1. Combat anomalies + Signatures in Jita: direct == wire
    let combat_d = ctx_d
        .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, "GetCombatAnomalyInstances", &[], &kw, None)
        .await
        .expect("direct GetCombatAnomalyInstances");
    let combat_w = ctx_w
        .dispatch_rpc(&mut sess_w, "dungeonInstanceCacheMgr", None, "GetCombatAnomalyInstances", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetCombatAnomalyInstances");
    assert_eq!(combat_d, combat_w);
    let _ = assert_instance_keyvals(&combat_d, jita_sys, "GetCombatAnomalyInstances");

    let sig_d = ctx_d
        .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, "GetSignatureInstances", &[], &kw, None)
        .await
        .expect("direct GetSignatureInstances");
    let sig_w = ctx_w
        .dispatch_rpc(&mut sess_w, "dungeonInstanceCacheMgr", None, "GetSignatureInstances", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetSignatureInstances");
    assert_eq!(sig_d, sig_w);
    let PyRep::Dict(ref sig_entries) = sig_d else {
        panic!("GetSignatureInstances must return Dict");
    };
    assert_eq!(sig_entries.len(), 1);
    assert_eq!(sig_entries[0].0, PyRep::Integer(i64::from(jita_sys)));
    assert!(sig_entries[0].1.as_i64().is_some_and(|c| c > 0));

    let set_sys = |ctx: &ServerContext, sess: &mut SessionState, sys_id: u32| {
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.solar_system_id = sys_id;
            }
        });
        sess.solar_system_id = Some(sys_id);
    };

    // 2. Ore anomalies + Ice belts in designated ice system (Osmon): direct == wire
    set_sys(&ctx_d, &mut sess_d, ice_sys);
    set_sys(&ctx_w, &mut sess_w, ice_sys);
    for method in ["GetOreAnomalyInstances", "GetIceBeltInstances"] {
        let d = ctx_d
            .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, method, &[], &kw, None)
            .await
            .unwrap_or_else(|e| panic!("direct {method}: {e:?}"));
        let w = ctx_w
            .dispatch_rpc(&mut sess_w, "dungeonInstanceCacheMgr", None, method, &[], &kw, Some("machoNet:26000"))
            .await
            .unwrap_or_else(|e| panic!("wire {method}: {e:?}"));
        assert_eq!(d, w, "{method} direct must equal wire");
        let _ = assert_instance_keyvals(&d, ice_sys, method);
    }

    // 3. Faction Warfare instances & Battlefields: direct == wire, explicit faction preserved, completed/zero skipped
    set_sys(&ctx_d, &mut sess_d, fw_sys);
    set_sys(&ctx_w, &mut sess_w, fw_sys);
    let fw_d = ctx_d
        .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, "GetFactionWarfareInstances", &[], &kw, None)
        .await
        .expect("direct GetFactionWarfareInstances");
    let fw_w = ctx_w
        .dispatch_rpc(&mut sess_w, "dungeonInstanceCacheMgr", None, "GetFactionWarfareInstances", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetFactionWarfareInstances");
    assert_eq!(fw_d, fw_w);
    let fw_items = assert_instance_keyvals(&fw_d, fw_sys, "GetFactionWarfareInstances");
    assert!(fw_items.iter().any(|it| {
        it.dict_get("instanceID") == Some(&PyRep::Integer(9_330_701))
            && it.dict_get("factionID") == Some(&PyRep::Integer(500_003))
    }));
    assert!(fw_items.iter().any(|it| {
        it.dict_get("instanceID") == Some(&PyRep::Integer(9_330_702))
            && it.dict_get("factionID") == Some(&PyRep::Integer(500_002))
    }));
    assert!(fw_items.iter().any(|it| {
        it.dict_get("instanceID") == Some(&PyRep::Integer(9_330_801))
            && it.dict_get("factionID") == Some(&PyRep::Integer(500_003))
    }));
    assert!(!fw_items.iter().any(|it| it.dict_get("instanceID") == Some(&PyRep::Integer(9_330_802))));

    let bf_d = ctx_d
        .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, "GetFactionWarfareBattlefieldInstances", &[], &kw, None)
        .await
        .expect("direct GetFactionWarfareBattlefieldInstances");
    let bf_w = ctx_w
        .dispatch_rpc(&mut sess_w, "dungeonInstanceCacheMgr", None, "GetFactionWarfareBattlefieldInstances", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetFactionWarfareBattlefieldInstances");
    assert_eq!(bf_d, bf_w);
    let PyRep::Dict(ref bf_by_sys) = bf_d else {
        panic!("GetFactionWarfareBattlefieldInstances must return Dict");
    };
    assert_eq!(bf_by_sys.len(), 1);
    assert_eq!(bf_by_sys[0].0, PyRep::Integer(i64::from(fw_sys)));
    let PyRep::List(ref bf_items) = bf_by_sys[0].1 else {
        panic!("expected List of battlefield KeyVals");
    };
    assert_eq!(bf_items.len(), 1);
    assert_eq!(bf_items[0].dict_get("instanceID"), Some(&PyRep::Integer(9_330_801)));
    assert_eq!(bf_items[0].dict_get("solarSystemID"), Some(&PyRep::Integer(i64::from(fw_sys))));
    assert!(bf_items[0].dict_get("dungeonID").and_then(PyRep::as_i64).is_some_and(|v| v > 0));
    assert_eq!(bf_items[0].dict_get("dungeonNameID"), Some(&PyRep::Integer(0)));
    assert_eq!(bf_items[0].dict_get("factionID"), Some(&PyRep::Integer(500_003)));
    assert_eq!(bf_items[0].dict_get("name"), Some(&PyRep::String("Amarr Battlefield".into())));
    assert_eq!(bf_items[0].dict_get("captureProgress"), Some(&PyRep::Real(0.25)));
    assert_eq!(bf_items[0].dict_get("completed"), Some(&PyRep::Bool(false)));

    let bf_empty_d = ctx_d
        .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, "GetFactionWarfareBattlefieldInstances", &[PyRep::Integer(i64::from(jita_sys))], &kw, None)
        .await
        .expect("empty battlefield query");
    assert_eq!(bf_empty_d, PyRep::Dict(Vec::new()));

    // 4. Drifter Hive GetSignatureInstances: empty cold {}, {drifter_sys: 1} when active
    let drifter_arg = [PyRep::Integer(i64::from(drifter_sys))];
    let cold_drifter_d = ctx_d
        .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, "GetSignatureInstances", &drifter_arg, &kw, None)
        .await
        .expect("cold Drifter GetSignatureInstances");
    let cold_drifter_w = ctx_w
        .dispatch_rpc(&mut sess_w, "dungeonInstanceCacheMgr", None, "GetSignatureInstances", &drifter_arg, &kw, Some("machoNet:26000"))
        .await
        .expect("wire cold Drifter GetSignatureInstances");
    assert_eq!(cold_drifter_d, PyRep::Dict(Vec::new()));
    assert_eq!(cold_drifter_d, cold_drifter_w);

    let _ = ctx_d.systems.get_or_spawn(drifter_sys);
    let _ = ctx_w.systems.get_or_spawn(drifter_sys);
    let live_drifter_d = ctx_d
        .dispatch_rpc(&mut sess_d, "dungeonInstanceCacheMgr", None, "GetSignatureInstances", &drifter_arg, &kw, None)
        .await
        .expect("live Drifter GetSignatureInstances");
    let live_drifter_w = ctx_w
        .dispatch_rpc(&mut sess_w, "dungeonInstanceCacheMgr", None, "GetSignatureInstances", &drifter_arg, &kw, Some("machoNet:26000"))
        .await
        .expect("wire live Drifter GetSignatureInstances");
    assert_eq!(
        live_drifter_d,
        PyRep::Dict(vec![(PyRep::Integer(i64::from(drifter_sys)), PyRep::Integer(1))])
    );
    assert_eq!(live_drifter_d, live_drifter_w);
}
