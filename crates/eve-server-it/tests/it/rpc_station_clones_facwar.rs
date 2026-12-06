//! Integration tests covering open RPC parity rows across station and corp station management services (Part 1).

use crate::common;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;
use std::collections::HashMap;

const PILOT1: i64 = 90_000_001;
const PILOT2: i64 = 90_000_002;
const STATION_JITA: i64 = 60_003_760;
const SYS_JITA: u32 = 30_000_142;
const CORP_CALDARI_NAVY: i64 = 1_000_035;

async fn setup_pilot(
    ctx: &ServerContext,
    session_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");
    sess
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None)
        .await
}

#[tokio::test]
async fn test_station_services_and_corp_station_mgr_parity() {
    // parity: feat:structures.npc-station-services, feat:structures.station-standing-check, rpc:corpStationMgr.DoStandingCheckForStationService, rpc:station.GetGuests, rpc:stationSvc.GetAllianceSystems, rpc:stationSvc.GetSolarSystem, rpc:stationSvc.GetStationItemBits, rpc:stationSvc.GetStationsForOwner, rpc:stationSvc.GetSystemsForAlliance
    eve_testkit::attest(&[
        "feat:structures.npc-station-services",
        "feat:structures.station-standing-check",
        "rpc:corpStationMgr.DoStandingCheckForStationService",
        "rpc:station.GetGuests",
        "rpc:stationSvc.GetAllianceSystems",
        "rpc:stationSvc.GetSolarSystem",
        "rpc:stationSvc.GetStationItemBits",
        "rpc:stationSvc.GetStationsForOwner",
        "rpc:stationSvc.GetSystemsForAlliance",
    ]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let mut s1 = setup_pilot(&ctx, 201, "demo", "demo-secret", PILOT1).await;
    let mut s2 = setup_pilot(&ctx, 202, "other", "other-secret", PILOT2).await;

    // Seed an offline character docked at STATION_JITA who has never logged in
    let offline_uid = ctx.db.provision_player_account("offline_guest", "offline-secret");
    let offline_cid = ctx
        .db
        .create_character(offline_uid, "Offline Docked Pilot", 1, 1, 11, 17, &ctx.sde)
        .expect("create offline char")
        .character_id;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&offline_cid) {
            ch.station_id = Some(STATION_JITA);
        }
    });

    // Undock PILOT2 via stationSvc.Undock so PILOT1 is docked at STATION_JITA and PILOT2 is undocked in space
    rpc(&ctx, &mut s2, "stationSvc", "Undock", &[])
        .await
        .expect("stationSvc.Undock PILOT2");
    ctx.sync_session(&mut s2);

    // 1. station.GetGuests: returns online docked PILOT1, excludes undocked PILOT2 and offline docked pilot
    let guests_single = rpc(&ctx, &mut s1, "station", "GetGuests", &[])
        .await
        .expect("station.GetGuests single");
    let PyRep::List(guest_list_1) = guests_single else {
        panic!("station.GetGuests must return a List");
    };
    let mut cids_1 = Vec::new();
    for g in &guest_list_1 {
        let PyRep::Tuple(t) = g else {
            panic!("Guest entry must be a Tuple");
        };
        assert_eq!(t.len(), 4, "Guest tuple must have 4 elements (char, corp, ally, fac)");
        cids_1.push(t[0].as_i64().expect("characterID"));
    }
    assert!(cids_1.contains(&PILOT1), "PILOT1 must be in guest list");
    assert!(!cids_1.contains(&PILOT2), "PILOT2 undocked must NOT be in guest list");
    assert!(!cids_1.contains(&offline_cid), "offline docked character must NOT be in guest list");

    // Negative: undocked pilot calls station.GetGuests
    let err_undocked = rpc(&ctx, &mut s2, "station", "GetGuests", &[])
        .await
        .expect_err("Undocked pilot calling station.GetGuests must fail");
    assert_eq!(err_undocked.code, "NotDockedInStation");

    // Dock PILOT2 at STATION_JITA via stationSvc.Dock
    ctx.advance_secs(12);
    rpc(&ctx, &mut s2, "stationSvc", "Dock", &[PyRep::Integer(STATION_JITA)])
        .await
        .expect("stationSvc.Dock PILOT2");

    let guests_both = rpc(&ctx, &mut s1, "station", "GetGuests", &[])
        .await
        .expect("station.GetGuests both");
    let PyRep::List(guest_list_2) = guests_both else {
        panic!("station.GetGuests must return a List");
    };
    let mut cids_2 = Vec::new();
    for g in &guest_list_2 {
        let PyRep::Tuple(t) = g else {
            panic!("Guest entry must be a Tuple");
        };
        cids_2.push(t[0].as_i64().expect("characterID"));
    }
    assert!(cids_2.contains(&PILOT1), "PILOT1 must be in guest list");
    assert!(cids_2.contains(&PILOT2), "PILOT2 docked via stationSvc.Dock must be in guest list");
    assert!(!cids_2.contains(&offline_cid), "offline docked character must NOT be in guest list");

    // 2. stationSvc.GetStationItemBits
    let bits_rep = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetStationItemBits",
        &[PyRep::Integer(STATION_JITA)],
    )
    .await
    .expect("stationSvc.GetStationItemBits");
    let PyRep::Tuple(bits) = bits_rep else {
        panic!("GetStationItemBits must return a 4-tuple");
    };
    assert_eq!(bits.len(), 4);
    assert_eq!(bits[0], PyRep::Integer(CORP_CALDARI_NAVY));
    assert_eq!(bits[1], PyRep::Integer(STATION_JITA));
    assert_eq!(bits[2], PyRep::Integer(14));
    assert_eq!(bits[3], PyRep::Integer(52678));

    let err_bits = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetStationItemBits",
        &[PyRep::Integer(69_999_999)],
    )
    .await
    .expect_err("GetStationItemBits with invalid station must fail");
    assert_eq!(err_bits.code, "StationNotFound");

    // 3. stationSvc.GetSolarSystem
    let sys_for_st = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetSolarSystem",
        &[PyRep::Integer(STATION_JITA)],
    )
    .await
    .expect("stationSvc.GetSolarSystem by station ID");
    assert_eq!(
        sys_for_st,
        PyRep::keyval([
            ("solarSystemID", PyRep::Integer(SYS_JITA as i64)),
            ("factionID", PyRep::None),
        ])
    );

    let sys_info = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetSolarSystem",
        &[PyRep::Integer(SYS_JITA as i64)],
    )
    .await
    .expect("stationSvc.GetSolarSystem by solarSystemID");
    let PyRep::KeyVal(sys_kv) = sys_info else {
        panic!("GetSolarSystem by sysID must return KeyVal");
    };
    assert_eq!(sys_kv.get("solarSystemID"), Some(&PyRep::Integer(SYS_JITA as i64)));
    assert_eq!(sys_kv.get("solarSystemName"), Some(&PyRep::String("Jita".into())));
    assert_eq!(sys_kv.get("factionID"), Some(&PyRep::None));

    let err_sys = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetSolarSystem",
        &[PyRep::Integer(69_999_999)],
    )
    .await
    .expect_err("GetSolarSystem with unknown station ID must fail");
    assert_eq!(err_sys.code, "StationNotFound");

    // 4. stationSvc.GetStationsForOwner
    let owner_stations = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetStationsForOwner",
        &[PyRep::Integer(CORP_CALDARI_NAVY)],
    )
    .await
    .expect("stationSvc.GetStationsForOwner");
    let PyRep::List(st_list) = owner_stations else {
        panic!("GetStationsForOwner must return List");
    };
    assert!(!st_list.is_empty(), "Caldari Navy must own stations in SDE");
    let PyRep::KeyVal(first_st) = &st_list[0] else {
        panic!("Station record must be KeyVal");
    };
    assert_eq!(
        first_st.get("corporationID"),
        Some(&PyRep::Integer(CORP_CALDARI_NAVY))
    );
    assert!(first_st.get("stationID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    let empty_st = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetStationsForOwner",
        &[PyRep::Integer(99_999_999)],
    )
    .await
    .expect("GetStationsForOwner for empty owner");
    assert_eq!(empty_st, PyRep::List(vec![]));

    // 5. stationSvc.GetAllianceSystems & stationSvc.GetSystemsForAlliance
    let test_alliance_id = 99_000_123i64;
    ctx.db.with_mut_snapshot(|snap| {
        let entry = snap.system_states.entry(SYS_JITA).or_default();
        entry.solar_system_id = SYS_JITA;
        entry.sov_alliance_id = Some(test_alliance_id);
    });

    let ally_sys_1 = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetAllianceSystems",
        &[],
    )
    .await
    .expect("stationSvc.GetAllianceSystems");
    assert_eq!(
        ally_sys_1,
        PyRep::rowset(
            vec!["solarSystemID", "allianceID"],
            vec![vec![PyRep::Integer(SYS_JITA as i64), PyRep::Integer(test_alliance_id)]],
        )
    );

    let ally_sys_2 = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetSystemsForAlliance",
        &[PyRep::Integer(test_alliance_id)],
    )
    .await
    .expect("stationSvc.GetSystemsForAlliance");
    assert_eq!(ally_sys_2, PyRep::List(vec![PyRep::Integer(SYS_JITA as i64)]));

    let unheld_sys = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetAllianceSystems",
        &[PyRep::Integer(99_999_888)],
    )
    .await
    .expect("GetAllianceSystems for unheld alliance");
    assert_eq!(
        unheld_sys,
        PyRep::rowset(vec!["solarSystemID", "allianceID"], vec![]),
    );

    // 6. corpStationMgr.DoStandingCheckForStationService (V24 FSD stationstandingsrestrictions.fsdbinary)
    // 6a. Undocked caller without explicit stationID must fail with MissingStationId (no silent Jita fallback)
    rpc(&ctx, &mut s2, "stationSvc", "Undock", &[])
        .await
        .expect("stationSvc.Undock PILOT2 for undocked standing check");
    ctx.sync_session(&mut s2);
    let err_missing_st = rpc(
        &ctx,
        &mut s2,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(65536)],
    )
    .await
    .expect_err("Undocked DoStandingCheckForStationService without stationID must fail");
    assert_eq!(err_missing_st.code, "NotDocked");

    // 6b. Empire station Jita (60003760, Caldari Navy 1000035 / Caldari State 500001) has no standing gates in V24 FSD
    let standing_ok = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(17), PyRep::Integer(STATION_JITA)],
    )
    .await
    .expect("DoStandingCheckForStationService default standings");
    assert_eq!(standing_ok, PyRep::Bool(true));

    // 6c. Deathless Custodians station (60015187, Zarzakh - The Fulcrum, corp 1000438 has empty services {} in FSD)
    let zarzakh_ok = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(17), PyRep::Integer(60_015_187)],
    )
    .await
    .expect("Deathless Custodians station service check must succeed");
    assert_eq!(zarzakh_ok, PyRep::Bool(true));

    // 6d. Triglavian Collective station (60000355, Kino VII - Perun Clade 1000293, faction 500026 in FSD):
    // FSD gates: Fitting (17 / 65536) >= -0.05, Repair (13 / 4096) >= -0.05, Reprocessing (5 / 16) >= 3.0, Jump Clone (24 / 8388608) >= 3.0, Market (7) ungated
    const STATION_KINO_PERUN: i64 = 60_000_355;
    const FACTION_TRIGLAVIAN: i64 = 500_026;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.standings.insert(FACTION_TRIGLAVIAN, -0.10);
        }
    });
    let err_trig_fit = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(13), PyRep::Integer(STATION_KINO_PERUN)],
    )
    .await
    .expect_err("Triglavian fitting gate (-0.05) must reject -0.10 standing");
    assert_eq!(err_trig_fit.code, "StandingTooLowForStationService");

    // Ungated Market service (7) at Kino VII succeeds even at -0.10 Triglavian standing
    let trig_mkt_ok = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(7), PyRep::Integer(STATION_KINO_PERUN)],
    )
    .await
    .expect("Ungated market service at Triglavian station must succeed");
    assert_eq!(trig_mkt_ok, PyRep::Bool(true));

    // At exact -0.05 boundary: Fitting (65536) succeeds, but Reprocessing (16 -> service 5, gate 3.0) fails
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.standings.insert(FACTION_TRIGLAVIAN, -0.05);
        }
    });
    let trig_fit_ok = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(13), PyRep::Integer(STATION_KINO_PERUN)],
    )
    .await
    .expect("Triglavian fitting gate (-0.05) must pass at -0.05");
    assert_eq!(trig_fit_ok, PyRep::Bool(true));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.standings.insert(FACTION_TRIGLAVIAN, 2.99);
        }
    });
    let err_trig_reproc = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(24), PyRep::Integer(STATION_KINO_PERUN)],
    )
    .await
    .expect_err("Triglavian reprocessing gate (3.0) must reject 2.99 standing");
    assert_eq!(err_trig_reproc.code, "StandingTooLowForStationService");
    let err_trig_clone = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(24), PyRep::Integer(STATION_KINO_PERUN)],
    )
    .await
    .expect_err("Triglavian jump clone gate (3.0) must reject 2.99 standing");
    assert_eq!(err_trig_clone.code, "StandingTooLowForStationService");
    assert!(!eve_server::services::station_structure::npc_station_offers_service(&ctx.sde, STATION_JITA, 4));
    let err_jita_interbus = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(4), PyRep::Integer(STATION_JITA)],
    )
    .await
    .expect_err("Numeric service 4 (Interbus, unoffered at Jita) must not fall back to bitmask 1<<2 (service 3)");
    assert_eq!(err_jita_interbus.code, "StationServiceUnavailable");

    // At 3.00 boundary: Reprocessing (16) and Jump Clone Facility (24) both succeed
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.standings.insert(FACTION_TRIGLAVIAN, 3.0);
        }
    });
    let trig_reproc_ok = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(24), PyRep::Integer(STATION_KINO_PERUN)],
    )
    .await
    .expect("Triglavian reprocessing gate (3.0) must pass at 3.0");
    assert_eq!(trig_reproc_ok, PyRep::Bool(true));
    let trig_clone_ok = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(24), PyRep::Integer(STATION_KINO_PERUN)],
    )
    .await
    .expect("Triglavian jump clone gate (3.0) must pass at 3.0");
    assert_eq!(trig_clone_ok, PyRep::Bool(true));

    let err_unavailable = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(999_999), PyRep::Integer(STATION_JITA)],
    )
    .await
    .expect_err("DoStandingCheckForStationService with unoffered service must fail");
    assert_eq!(err_unavailable.code, "StationServiceUnavailable");

    let err_nostation = rpc(
        &ctx,
        &mut s1,
        "corpStationMgr",
        "DoStandingCheckForStationService",
        &[PyRep::Integer(65536), PyRep::Integer(69_999_999)],
    )
    .await
    .expect_err("DoStandingCheckForStationService with non-existent station must fail");
    assert_eq!(err_nostation.code, "StationNotFound");

    // 7. stationSvc.GetStation & feat:structures.npc-station-services: services depend on station/operation
    let station_rep = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetStation",
        &[PyRep::Integer(STATION_JITA)],
    )
    .await
    .expect("stationSvc.GetStation");
    let PyRep::KeyVal(st_kv) = station_rep else {
        panic!("GetStation must return KeyVal");
    };
    assert_eq!(st_kv.get("stationID"), Some(&PyRep::Integer(STATION_JITA)));
    assert_eq!(st_kv.get("operationID"), Some(&PyRep::Integer(14)));
    let service_mask = st_kv.get("serviceMask").and_then(|v| v.as_i64()).unwrap_or(0);
    assert!(service_mask > 0, "serviceMask must be positive");
    let PyRep::List(svc_list) = st_kv.get("services").expect("services list") else {
        panic!("services must be List");
    };
    assert!(!svc_list.is_empty(), "Jita station must offer services");
    let svc_ids: Vec<i64> = svc_list.iter().filter_map(|s| s.as_i64()).collect();
    for req_sid in [3, 5, 7, 10, 13, 14] {
        assert!(svc_ids.contains(&req_sid), "Jita station must offer service {req_sid}");
    }

    let err_st = rpc(
        &ctx,
        &mut s1,
        "stationSvc",
        "GetStation",
        &[PyRep::Integer(69_999_999)],
    )
    .await
    .expect_err("GetStation with non-existent station must fail");
    assert_eq!(err_st.code, "StationNotFound");

    // 8. R-NSS-01 / R-NSS-02: verify station services depend on station/operation at real SDE stations
    // Station A: Jita IV-4 (STATION_JITA, operation 14: offers repair [13], reprocess [5], insurance [21], fitting [17], cloning [10], etc.)
    // Station B: Caldari Provisions Plantation (60000859, operation 1: no repair [13], no insurance [21], no cloning [10])
    // Station C: Turnur I Damaged Bureau (60004723, operation 120: only docking [22] and market [7], no reprocess [5], no LP store [25], no fitting [17])

    // At STATION_JITA (offers repair, insurance, reprocessing, fitting):
    s1.station_id = Some(STATION_JITA);
    let quotes_jita = rpc(&ctx, &mut s1, "repairSvc", "GetRepairQuotes", &[])
        .await
        .expect("GetRepairQuotes must succeed at Jita which offers repair");
    let PyRep::Dict(q_map) = quotes_jita else {
        panic!("GetRepairQuotes must return a Dict, got {quotes_jita:?}");
    };
    assert!(!q_map.is_empty(), "Repair quotes map should contain entries for ship");

    let ins_jita = rpc(&ctx, &mut s1, "insuranceSvc", "GetInsurancePrices", &[])
        .await
        .expect("GetInsurancePrices must succeed at Jita which offers insurance");
    let PyRep::Dict(ins_dict) = ins_jita else {
        panic!("GetInsurancePrices must return a Dict, got {ins_jita:?}");
    };
    assert!(!ins_dict.is_empty(), "Insurance prices dict must not be empty");
    assert!(ins_dict.iter().all(|(k, v)| k.as_i64().is_some() && v.as_f64().is_some_and(|p| p > 0.0)), "Expected (typeID, positive price) pairs in insurance dict");

    let reproc_jita = rpc(&ctx, &mut s1, "reprocessingSvc", "GetQuotes", &[])
        .await
        .expect("GetQuotes must succeed at Jita which offers reprocessing");
    let PyRep::Tuple(reproc_tup) = reproc_jita else {
        panic!("Expected 3-tuple from GetQuotes, got {reproc_jita:?}");
    };
    assert_eq!(reproc_tup.len(), 3);
    assert!(
        matches!(&reproc_tup[1], PyRep::Dict(eff) if eff.iter().any(|(k, v)| *k == PyRep::None && v.as_f64().is_some())),
        "Expected stationEfficiency Dict in reprocessing quotes: {reproc_tup:?}"
    );

    // Positive fitting test at Jita: fit module 100_000_003 into ship 100_000_001 slot 19 (MedSlot0)
    let fit_jita = rpc(
        &ctx,
        &mut s1,
        "invbroker",
        "Add",
        &[PyRep::Integer(100_000_003), PyRep::Integer(100_000_001), PyRep::Integer(19)],
    )
    .await;
    assert!(fit_jita.is_ok(), "Fitting module into ship slot must succeed at Jita which offers fitting");

    // Reset standing so standing check is clean:
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.standings.insert(CORP_CALDARI_NAVY, 0.0);
        }
    });

    // Standing check at Jita for repair (13), fitting (17), and bitmask 16 (reprocessing, service ID 5):
    let chk_jita_repair = rpc(&ctx, &mut s1, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(13), PyRep::Integer(STATION_JITA)]).await;
    assert!(chk_jita_repair.is_ok(), "DoStandingCheckForStationService for repair must succeed at Jita");
    let chk_jita_fit = rpc(&ctx, &mut s1, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(17), PyRep::Integer(STATION_JITA)]).await;
    assert!(chk_jita_fit.is_ok(), "DoStandingCheckForStationService for fitting must succeed at Jita");
    let chk_jita_reproc_bm = rpc(&ctx, &mut s1, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(5), PyRep::Integer(STATION_JITA)]).await;
    assert!(chk_jita_reproc_bm.is_ok(), "DoStandingCheckForStationService with service 5 (reprocessing) must succeed at Jita");

    // GetStation serviceMask round-trip: service 5 (bit 4: 16) and service 17 (bit 16: 65536) must be present in mask:
    let st_rep = rpc(&ctx, &mut s1, "stationSvc", "GetStation", &[PyRep::Integer(STATION_JITA)]).await.expect("GetStation at Jita");
    let PyRep::KeyVal(st_kv) = st_rep else { panic!("Expected KeyVal from GetStation"); };
    let mask_jita = st_kv.get("serviceMask").and_then(|v| v.as_i64()).expect("serviceMask");
    assert!((mask_jita & (1i64 << (5 - 1))) != 0, "serviceMask must include bitmask 16 for reprocessing (service 5)");
    assert!((mask_jita & (1i64 << (17 - 1))) != 0, "serviceMask must include bit for fitting (service 17)");

    // Move to Station B (60000859: high-sec Plantation, lacks insurance/clone bay, offers high-sec repair #675):
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.station_id = Some(60000859);
        }
    });
    s1.station_id = Some(60000859);
    let ok_repair_b = rpc(&ctx, &mut s1, "repairSvc", "GetRepairQuotes", &[]).await;
    assert!(ok_repair_b.is_ok(), "GetRepairQuotes must succeed at high-sec NPC station 60000859 (#675)");

    let err_ins_b = rpc(&ctx, &mut s1, "insuranceSvc", "GetInsurancePrices", &[])
        .await
        .expect_err("GetInsurancePrices must fail at station lacking insurance service");
    assert_eq!(err_ins_b.code, "StationServiceUnavailable");

    let err_clone_b = rpc(&ctx, &mut s1, "jumpCloneSvc", "InstallCloneInStation", &[])
        .await
        .expect_err("InstallCloneInStation must fail at station lacking clone bay service");
    assert_eq!(err_clone_b.code, "StationHasNoCloneBay");

    let chk_b_repair = rpc(&ctx, &mut s1, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(13), PyRep::Integer(60000859)]).await;
    assert!(chk_b_repair.is_ok(), "DoStandingCheckForStationService for repair must succeed at high-sec NPC station 60000859 (#675)");

    // Move to Station C (60004723: low-sec Damaged Bureau, does NOT offer repair, reprocessing, LP store, or fitting):
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.station_id = Some(60004723);
        }
    });
    s1.station_id = Some(60004723);
    let err_repair_c = rpc(&ctx, &mut s1, "repairSvc", "GetRepairQuotes", &[])
        .await
        .expect_err("GetRepairQuotes must fail at low-sec station lacking repair service");
    assert_eq!(err_repair_c.code, "StationServiceUnavailable");

    let chk_c_repair = rpc(&ctx, &mut s1, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(13), PyRep::Integer(60004723)])
        .await
        .expect_err("DoStandingCheckForStationService for repair must fail at Damaged Bureau");
    assert_eq!(chk_c_repair.code, "StationServiceUnavailable");
    let err_reproc_c = rpc(&ctx, &mut s1, "reprocessingSvc", "GetQuotes", &[])
        .await
        .expect_err("GetQuotes must fail at station lacking reprocessing service");
    assert_eq!(err_reproc_c.code, "StationServiceUnavailable");

    let err_lp_c = rpc(&ctx, &mut s1, "LPStoreMgr", "GetAvailableOffersFromCorp", &[])
        .await
        .expect_err("GetAvailableOffersFromCorp must fail at station lacking LP store");
    assert_eq!(err_lp_c.code, "StationServiceUnavailable");

    // Negative fitting test at Station C: invbroker.Add module into ship slot must fail
    let err_fit_c = rpc(
        &ctx,
        &mut s1,
        "invbroker",
        "Add",
        &[PyRep::Integer(100_000_004), PyRep::Integer(100_000_001), PyRep::Integer(11)],
    )
    .await
    .expect_err("Fitting module at Station C lacking fitting service must fail");
    assert_eq!(err_fit_c.code, "StationServiceUnavailable");

    // Negative unfitting test at Station C: invbroker.Add fitted module out of ship slot must fail
    let err_unfit_c = rpc(
        &ctx,
        &mut s1,
        "invbroker",
        "Add",
        &[PyRep::Integer(100_000_003), PyRep::Integer(60004723), PyRep::Integer(4)],
    )
    .await
    .expect_err("Unfitting module at Station C lacking fitting service must fail");
    assert_eq!(err_unfit_c.code, "StationServiceUnavailable");

    // Negative standing check for fitting (17) at Station C:
    let chk_c_fit = rpc(&ctx, &mut s1, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(17), PyRep::Integer(60004723)])
        .await
        .expect_err("DoStandingCheckForStationService for fitting must fail at Station C");
    assert_eq!(chk_c_fit.code, "StationServiceUnavailable");

    // Negative standing check for bitmask 16 (reprocessing) at Station C:
    let chk_c_reproc_bm = rpc(&ctx, &mut s1, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(16), PyRep::Integer(60004723)])
        .await
        .expect_err("DoStandingCheck with bitmask 16 must fail at Damaged Bureau");
    assert_eq!(chk_c_reproc_bm.code, "StationServiceUnavailable");

    let st_c_rep = rpc(&ctx, &mut s1, "stationSvc", "GetStation", &[PyRep::Integer(60004723)]).await.expect("GetStation at Station C");
    let PyRep::KeyVal(st_c_kv) = st_c_rep else { panic!("Expected KeyVal from GetStation C"); };
    let mask_c = st_c_kv.get("serviceMask").and_then(|v| v.as_i64()).expect("serviceMask");
    assert_eq!(mask_c & (1i64 << (5 - 1)), 0, "serviceMask at Damaged Bureau must NOT include bit for reprocessing");
    assert_eq!(mask_c & (1i64 << (17 - 1)), 0, "serviceMask at Damaged Bureau must NOT include bit for fitting");

    // Reset s1 station_id back to STATION_JITA
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.station_id = Some(STATION_JITA);
        }
    });
    s1.station_id = Some(STATION_JITA);
}


#[allow(unused_imports, dead_code, unused_variables, unused_mut)]
mod rpc_station_clones_facwar_ext_b {
    use super::*;

// Integration tests covering home_station and jumpCloneSvc RPC parity rows (Part 2).

use crate::common;
use eve_db::{
    InventoryFlag, InventoryItemRecord, IskCents, JumpCloneRecord, OwnerNoteRecord,
    TrainedSkillRecord, UpwellStructureRecord,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::{cache_notifications::PendingMachoNotification, ServerContext};
use std::collections::HashMap;

const PILOT1: i64 = 90_000_001;
const PILOT2: i64 = 90_000_002;
const STATION_JITA: i64 = 60_003_760;
const SYS_JITA: u32 = 30_000_142;
const CORP_CALDARI_NAVY: i64 = 1_000_035;

async fn setup_pilot(
    ctx: &ServerContext,
    session_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");
    sess
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None)
        .await
}

fn events_from(notifs: &[PendingMachoNotification], event: &str) -> Vec<Vec<PyRep>> {
    notifs
        .iter()
        .filter(|n| n.event == event)
        .map(|n| n.args.clone())
        .collect()
}

fn seed_test_item(
    ctx: &ServerContext,
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id,
                owner_id,
                location_id,
                flag,
                quantity,
                singleton,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
    });
}

#[tokio::test]
async fn test_home_station_and_jump_clones_parity() {
    // parity: rpc:home_station.get_home_station, rpc:home_station.get_home_station_candidates, rpc:home_station.get_next_remote_change_time, rpc:home_station.reset_remote_change_time, rpc:home_station.self_destruct_clone, rpc:jumpCloneSvc.CancelShipCloneInstallation, rpc:jumpCloneSvc.GetNumClonesInPilotsStructure, rpc:jumpCloneSvc.SetJumpCloneName, rpc:jumpCloneSvc.ValidateInstallJumpClone
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let mut s1 = setup_pilot(&ctx, 301, "demo", "demo-secret", PILOT1).await;
    let mut s2 = setup_pilot(&ctx, 302, "other", "other-secret", PILOT2).await;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.home_station_id = STATION_JITA;
            c1.station_id = Some(STATION_JITA);
            c1.balance = IskCents(100_000_000);
        }
        snap.kv_mut(eve_db::service_domains::Ns::HomeStationRemoteCooldown)
            .remove(PILOT1, "");
        snap.owner_notes.remove(&(-10_000_099 - PILOT1));
    });
    s1.station_id = Some(STATION_JITA);

    let home_st = rpc(&ctx, &mut s1, "home_station", "get_home_station", &[])
        .await
        .expect("home_station.get_home_station");
    assert_eq!(home_st.dict_get("id"), Some(&PyRep::Integer(STATION_JITA)));

    let cands_rep = rpc(&ctx, &mut s1, "home_station", "get_home_station_candidates", &[])
        .await
        .expect("home_station.get_home_station_candidates");
    let PyRep::List(cands) = cands_rep else {
        panic!("get_home_station_candidates must return List");
    };
    assert!(cands.iter().any(|c| c.dict_get("id") == Some(&PyRep::Integer(STATION_JITA))));

    let next_time_initial = rpc(&ctx, &mut s1, "home_station", "get_next_remote_change_time", &[])
        .await
        .expect("home_station.get_next_remote_change_time");
    assert_eq!(next_time_initial, PyRep::None);

    let future_cooldown = 1_800_000_000i64;
    ctx.db.with_mut_snapshot(|snap| {
        let _ = snap
            .kv_mut(eve_db::Ns::HomeStationRemoteCooldown)
            .set_with_unix(PILOT1, "", &(future_cooldown as u64), future_cooldown as u64);
    });

    let next_time_active = rpc(&ctx, &mut s1, "home_station", "get_next_remote_change_time", &[])
        .await
        .expect("get_next_remote_change_time active");
    assert_eq!(next_time_active, PyRep::Integer(eve_server::sp6_lifecycle::unix_to_filetime(future_cooldown as u64)));

    let reset_unauth_err = rpc(&ctx, &mut s1, "home_station", "reset_remote_change_time", &[])
        .await
        .expect_err("non-GM reset_remote_change_time must fail");
    // rpc-lint: allow "AccessDenied" is an error code, not a home_station method
    assert_eq!(reset_unauth_err.code, "AccessDenied");

    s1.role |= eve_machonet::service_roles::ROLE_GML;
    let reset_rep = rpc(&ctx, &mut s1, "home_station", "reset_remote_change_time", &[])
        .await
        .expect("home_station.reset_remote_change_time");
    s1.role = 0;
    assert_eq!(reset_rep, PyRep::Integer(0));

    let next_time_cleared = rpc(&ctx, &mut s1, "home_station", "get_next_remote_change_time", &[])
        .await
        .expect("get_next_remote_change_time cleared");
    assert_eq!(next_time_cleared, PyRep::None);

    ctx.drain_notifications_for_char(PILOT1);
    let in_ship_err = rpc(&ctx, &mut s1, "home_station", "self_destruct_clone", &[])
        .await
        .expect_err("self_destruct_clone in ship must fail");
    // rpc-lint: allow "SelfDestructOnlyInCapsule" is an error code, not a home_station method
    assert_eq!(in_ship_err.code, "SelfDestructOnlyInCapsule");

    let pod_id = ctx.db.try_with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let cid = snap.next_entity_id;
        snap.items.insert(cid, InventoryItemRecord {
            item_id: cid,
            type_id: 670,
            owner_id: PILOT1,
            location_id: STATION_JITA,
            flag: InventoryFlag::Hangar,
            quantity: 1,
            singleton: true,
            version: 1,
            dynamic_attributes: HashMap::new(),
            source_mutaplasmid_id: None,
            insured_payout_isk: 0.0,
            is_blueprint_copy: false,
            blueprint_runs_remaining: None,
        });
        if let Some(ch) = snap.characters.get_mut(&PILOT1) {
            ch.active_ship_id = cid;
        }
        Ok::<i64, eve_db::DbError>(cid)
    }).expect("seed pod");
    s1.ship_id = Some(pod_id);

    let self_destruct_rep = rpc(&ctx, &mut s1, "home_station", "self_destruct_clone", &[])
        .await
        .expect("home_station.self_destruct_clone");
    assert_eq!(self_destruct_rep, PyRep::Integer(STATION_JITA));
    assert_eq!(s1.station_id, Some(STATION_JITA));

    let n_destruct = ctx.drain_notifications_for_char(PILOT1);
    assert_eq!(events_from(&n_destruct, "OnCloneDestruction").len(), 1);

    ctx.db.with_mut_snapshot(|snap| {
        let skills = snap.skills.entry(PILOT1).or_default();
        skills.insert(
            24242,
            TrainedSkillRecord {
                type_id: 24242,
                level: 2,
                skill_points: 8000.0,
            },
        );
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.balance = IskCents(100_000_000);
        }
        snap.jump_clones.remove(&PILOT1);
    });
    s1.station_id = Some(STATION_JITA);

    let validate_ok = rpc(&ctx, &mut s1, "jumpCloneSvc", "ValidateInstallJumpClone", &[])
        .await
        .expect("jumpCloneSvc.ValidateInstallJumpClone");
    assert_eq!(validate_ok, PyRep::List(vec![]));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.station_id = None;
            c1.structure_id = None;
        }
    });
    s1.station_id = None;
    s1.structure_id = None;
    let err_undocked = rpc(&ctx, &mut s1, "jumpCloneSvc", "ValidateInstallJumpClone", &[])
        .await
        .expect("ValidateInstallJumpClone returns error label list (#637)");
    assert!(matches!(
        &err_undocked,
        PyRep::List(v) if v.contains(&PyRep::String("UI/Medical/Errors/JumpCloneValidationNotDocked".into()))
    ));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.station_id = Some(STATION_JITA);
            c1.balance = IskCents(10_000_000);
        }
    });
    s1.station_id = Some(STATION_JITA);
    let err_funds = rpc(&ctx, &mut s1, "jumpCloneSvc", "ValidateInstallJumpClone", &[])
        .await
        .expect("ValidateInstallJumpClone returns error label list (#637)");
    assert_eq!(
        err_funds,
        PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::String("UI/Medical/Errors/JumpCloneValidationInsufficientFunds".into()),
            PyRep::Dict(vec![(PyRep::String("cloneCost".into()), PyRep::Integer(900_000))]),
        ])])
    );

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.balance = IskCents(100_000_000);
        }
        if let Some(skills) = snap.skills.get_mut(&PILOT1) {
            skills.remove(&24242);
        }
    });
    let err_limit = rpc(&ctx, &mut s1, "jumpCloneSvc", "ValidateInstallJumpClone", &[])
        .await
        .expect("ValidateInstallJumpClone returns skill error label list (#637)");
    assert_eq!(
        err_limit,
        PyRep::List(vec![PyRep::String(
            "UI/Medical/Errors/JumpCloneValidationSkillReqNotFulfilled".into()
        )])
    );

    let clone_id = 777_001i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.jump_clones.insert(
            PILOT1,
            vec![JumpCloneRecord {
                jump_clone_id: clone_id,
                character_id: PILOT1,
                location_id: STATION_JITA,
                implants: vec![],
            }],
        );
    });

    let set_name_rep = rpc(
        &ctx,
        &mut s1,
        "jumpCloneSvc",
        "SetJumpCloneName",
        &[PyRep::Integer(clone_id), PyRep::String("Combat Vanguard".into())],
    )
    .await
    .expect("jumpCloneSvc.SetJumpCloneName");
    assert_eq!(set_name_rep, PyRep::None);

    let custom_name = ctx.db.with_snapshot(|snap| {
        eve_server::services::jump_clone_names::name_of(snap, clone_id)
    });
    assert_eq!(custom_name, "Combat Vanguard");

    rpc(
        &ctx,
        &mut s1,
        "jumpCloneSvc",
        "SetJumpCloneName",
        &[PyRep::Integer(clone_id), PyRep::String("".into())],
    )
    .await
    .expect("Clear JumpCloneName");
    let cleared_name = ctx.db.with_snapshot(|snap| {
        eve_server::services::jump_clone_names::name_of(snap, clone_id)
    });
    assert_eq!(cleared_name, "");

    let err_clone_not_found = rpc(
        &ctx,
        &mut s1,
        "jumpCloneSvc",
        "SetJumpCloneName",
        &[PyRep::Integer(999_999), PyRep::String("Invalid".into())],
    )
    .await
    .expect_err("SetJumpCloneName on unknown clone must fail");
    assert_eq!(err_clone_not_found.code, "JumpCloneNotFound");

    let long_name = "A".repeat(101);
    let err_long = rpc(
        &ctx,
        &mut s1,
        "jumpCloneSvc",
        "SetJumpCloneName",
        &[PyRep::Integer(clone_id), PyRep::String(long_name)],
    )
    .await
    .expect_err("SetJumpCloneName over 100 chars must fail");
    assert_eq!(err_long.code, "JumpCloneNameTooLong");

    let test_structure_id = 1_000_000_000_888i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            test_structure_id,
            UpwellStructureRecord {
                structure_id: test_structure_id,
                type_id: 35832,
                owner_corp_id: CORP_CALDARI_NAVY,
                solar_system_id: SYS_JITA,
                name: "Jita Freeport Hub".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1000,
                shield_hp: 1.0,
                armor_hp: 1.0,
                hull_hp: 1.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
        snap.jump_clones.insert(
            PILOT1,
            vec![
                JumpCloneRecord {
                    jump_clone_id: 888_001,
                    character_id: PILOT1,
                    location_id: test_structure_id,
                    implants: vec![],
                },
                JumpCloneRecord {
                    jump_clone_id: 888_002,
                    character_id: PILOT1,
                    location_id: test_structure_id,
                    implants: vec![],
                },
            ],
        );
        snap.jump_clones.insert(
            PILOT2,
            vec![JumpCloneRecord {
                jump_clone_id: 888_003,
                character_id: PILOT2,
                location_id: test_structure_id,
                implants: vec![],
            }],
        );
    });

    assert_eq!(
        rpc(&ctx, &mut s1, "jumpCloneSvc", "GetNumClonesInPilotsStructure", &[PyRep::Integer(test_structure_id)]).await.unwrap(),
        PyRep::Integer(2)
    );
    assert_eq!(
        rpc(&ctx, &mut s2, "jumpCloneSvc", "GetNumClonesInPilotsStructure", &[PyRep::Integer(test_structure_id)]).await.unwrap(),
        PyRep::Integer(1)
    );

    s1.structure_id = None;
    assert_eq!(
        rpc(&ctx, &mut s1, "jumpCloneSvc", "GetNumClonesInPilotsStructure", &[]).await.unwrap_err().code,
        "MissingStructureId"
    );

    let host_ship_id = 930_001i64;
    let cvb_mod_id = 930_002i64;
    seed_test_item(&ctx, host_ship_id, 28352, PILOT1, SYS_JITA as i64, InventoryFlag::None, 1, true);
    seed_test_item(&ctx, cvb_mod_id, 23735, PILOT1, host_ship_id, InventoryFlag::HiSlot0, 1, true);
    seed_test_item(&ctx, 930_003, 16273, PILOT1, host_ship_id, InventoryFlag::Cargo, 500, false);
    let _ = ctx
        .systems
        .get_or_spawn(SYS_JITA)
        .spawn_ball(eve_destiny::Ball {
            id: host_ship_id,
            type_id: 28352,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 100.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 1_000.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_online_states.insert(cvb_mod_id, true);
        if let Some(c1) = snap.characters.get_mut(&PILOT1) {
            c1.active_ship_id = host_ship_id;
            c1.station_id = None;
            c1.structure_id = None;
        }
        snap.fleets.insert(5001, eve_db::FleetRecord {
            fleet_id: 5001,
            boss_id: PILOT1,
            members: vec![PILOT1, PILOT2],
            ..Default::default()
        });
    });
    s1.ship_id = Some(host_ship_id);
    s1.solar_system_id = Some(SYS_JITA);
    s1.station_id = None;
    s1.structure_id = None;
    rpc(&ctx, &mut s1, "dogmaIM", "Activate", &[PyRep::Integer(cvb_mod_id)])
        .await
        .expect("Activate Clone Vat Bay I");

    ctx.drain_notifications_for_char(PILOT1);
    ctx.drain_notifications_for_char(PILOT2);

    rpc(
        &ctx,
        &mut s1,
        "jumpCloneSvc",
        "OfferShipCloneInstallation",
        &[PyRep::Integer(PILOT2), PyRep::Integer(host_ship_id)],
    )
    .await
    .expect("OfferShipCloneInstallation");

    let n_offer = ctx.drain_notifications_for_char(PILOT2);
    let offer_events = events_from(&n_offer, "OnShipJumpCloneInstallationOffered");
    assert_eq!(offer_events.len(), 1);
    assert_eq!(
        offer_events[0],
        vec![PyRep::Tuple(vec![
            PyRep::Integer(PILOT1),
            PyRep::Integer(PILOT2),
            PyRep::Integer(host_ship_id),
            PyRep::Bool(true),
        ])]
    );

    let cancel_rep = rpc(&ctx, &mut s1, "jumpCloneSvc", "CancelShipCloneInstallation", &[])
        .await
        .expect("jumpCloneSvc.CancelShipCloneInstallation");
    assert_eq!(cancel_rep, PyRep::Bool(true));

    assert_eq!(events_from(&ctx.drain_notifications_for_char(PILOT1), "OnShipJumpCloneInstallationCanceled").len(), 1);
    assert_eq!(events_from(&ctx.drain_notifications_for_char(PILOT2), "OnShipJumpCloneInstallationCanceled").len(), 1);
}

}
