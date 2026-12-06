//! Integration tests for Corporation Recruitment and Fleet RPCs:
//! - `corpRecProxy`: `GetRecruiters`, `GetRecruitmentAd`, `GetRecruitmentAdsByCorpID`, `GetRecruitmentAdsForCorporation`
//! - `fleetProxy`: `GetMyFleetFinderAdvert`, `RemoveFleetFinderAdvert`, `UpdateAdvertInfo`, `UpdateFleetAdvertWithNewLeader`
//! - `fleetMgr`: `BroadcastToBubble`, `BroadcastToSystem`, `ForceLeaveFleet`

#![forbid(unsafe_code)]

use std::collections::HashMap;

use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;

use super::common;

const PILOT_1: i64 = 90_000_001;
const PILOT_2: i64 = 90_000_002;

fn field<'a>(rep: &'a PyRep, key: &str) -> &'a PyRep {
    match rep {
        PyRep::KeyVal(kv) => kv
            .get(key)
            .unwrap_or_else(|| panic!("missing keyval field: {key}")),
        PyRep::Dict(entries) => entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("missing dict field: {key}")),
        other => panic!("expected KeyVal or Dict, got {other:?}"),
    }
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None).await
}

async fn login_pilot_char(
    ctx: &ServerContext,
    sess_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let mut sess = SessionState::new(sess_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    rpc(ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(char_id)])
        .await
        .expect("SelectCharacterID");
    sess
}

#[tokio::test]
// parity: rpc:corpRecProxy.GetRecruiters
// parity: rpc:corpRecProxy.GetRecruitmentAd
// parity: rpc:corpRecProxy.GetRecruitmentAdsByCorpID
// parity: rpc:corpRecProxy.GetRecruitmentAdsForCorporation
async fn test_corprec_proxy_rpcs() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let corp_id = 2_000_088;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_1) {
            ch.corporation_id = corp_id;
            ch.balance = eve_db::IskCents::from_isk(10_000_000);
        }
        snap.corporations.insert(
            corp_id,
            { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "Frontier Exploits".into();
                __corp.ticker = "FEXP".into();
                __corp.ceo_id = PILOT_1;
                __corp.members = std::collections::HashSet::from([PILOT_1]);
                __corp.set_division_balance(1, eve_db::IskCents::from_isk(10_000_000));
                __corp },
        );
    });

    let mut sess = login_pilot_char(&ctx, 28_001, "demo", "demo-secret", PILOT_1).await;

    // 1. Create a recruitment ad to establish state
    let create_args = vec![
        PyRep::String("Frontier Exploits Recruiting".into()),
        PyRep::String("Join our highsec mining & exploration ops".into()),
        PyRep::Integer(16),
    ];
    let created = rpc(&ctx, &mut sess, "corpRecProxy", "CreateRecruitmentAd", &create_args)
        .await
        .expect("CreateRecruitmentAd");
    let ad_id = field(&created, "adID").as_i64().expect("adID");
    assert!(ad_id > 0);

    // 2. corpRecProxy.GetRecruitmentAdsForCorporation: queries ads for caller's corporation
    let for_corp = rpc(&ctx, &mut sess, "corpRecProxy", "GetRecruitmentAdsForCorporation", &[])
        .await
        .expect("GetRecruitmentAdsForCorporation");
    match for_corp {
        PyRep::Rowset { rows, columns, .. } => {
            assert!(rows.iter().any(|r| r.first().and_then(|v| v.as_i64()) == Some(ad_id)));
            assert!(columns.contains(&"adID".into()));
            assert!(columns.contains(&"corporationID".into()));
        }
        other => panic!("expected Rowset from GetRecruitmentAdsForCorporation, got {other:?}"),
    }

    // 3. corpRecProxy.GetRecruitmentAdsByCorpID: queries ads by specific corpID
    let by_corp = rpc(&ctx, &mut sess, "corpRecProxy", "GetRecruitmentAdsByCorpID", &[PyRep::Integer(corp_id)])
        .await
        .expect("GetRecruitmentAdsByCorpID");
    match by_corp {
        PyRep::Rowset { rows, .. } => {
            assert!(rows.iter().any(|r| r.first().and_then(|v| v.as_i64()) == Some(ad_id)));
        }
        other => panic!("expected Rowset from GetRecruitmentAdsByCorpID, got {other:?}"),
    }

    // 4. corpRecProxy.GetRecruitmentAd: queries specific ad by adID
    let single_ad = rpc(&ctx, &mut sess, "corpRecProxy", "GetRecruitmentAd", &[PyRep::Integer(ad_id)])
        .await
        .expect("GetRecruitmentAd");
    match single_ad {
        PyRep::Rowset { rows, .. } => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].first().and_then(|v| v.as_i64()), Some(ad_id));
        }
        other => panic!("expected Rowset from GetRecruitmentAd, got {other:?}"),
    }

    // 5. corpRecProxy.GetRecruiters: queries recruiter list for corporation and ad
    let recruiters_rep = rpc(
        &ctx,
        &mut sess,
        "corpRecProxy",
        "GetRecruiters",
        &[PyRep::Integer(corp_id), PyRep::Integer(ad_id)],
    )
    .await
    .expect("GetRecruiters");
    match recruiters_rep {
        PyRep::List(items) => {
            assert!(!items.is_empty());
            assert!(items.iter().any(|v| v.as_i64() == Some(PILOT_1)));
        }
        other => panic!("expected List from GetRecruiters, got {other:?}"),
    }

    // Clean up created recruitment ad so it does not pollute other test suites
    let _ = rpc(&ctx, &mut sess, "corpRecProxy", "DeleteRecruitmentAd", &[PyRep::Integer(ad_id)])
        .await
        .expect("DeleteRecruitmentAd");
}

#[tokio::test]
// parity: rpc:fleetProxy.GetMyFleetFinderAdvert
// parity: rpc:fleetProxy.RemoveFleetFinderAdvert
// parity: rpc:fleetProxy.UpdateAdvertInfo
// parity: rpc:fleetProxy.UpdateFleetAdvertWithNewLeader
// parity: rpc:fleetMgr.BroadcastToBubble
// parity: rpc:fleetMgr.BroadcastToSystem
// parity: rpc:fleetMgr.ForceLeaveFleet
async fn test_fleet_proxy_and_fleet_mgr_rpcs() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut sess1 = login_pilot_char(&ctx, 28_002, "demo", "demo-secret", PILOT_1).await;
    let mut sess2 = login_pilot_char(&ctx, 28_003, "other", "other-secret", PILOT_2).await;

    // Both pilots in same solar system for system/bubble broadcasts
    sess1.solar_system_id = Some(30_000_142);
    sess2.solar_system_id = Some(30_000_142);

    // 1. Create fleet with PILOT_1 as Boss
    let fleet_rep = rpc(&ctx, &mut sess1, "fleetMgr", "CreateFleet", &[])
        .await
        .expect("CreateFleet");
    let fleet_id = match fleet_rep {
        PyRep::KeyVal(kv) => kv.get("fleetID").and_then(|v| v.as_i64()).expect("fleetID"),
        PyRep::Integer(id) => id,
        other => panic!("unexpected CreateFleet response: {other:?}"),
    };
    sess1.fleet_id = Some(fleet_id);

    // 2. Invite and join PILOT_2
    let invite_args = vec![
        PyRep::Integer(PILOT_2),
        PyRep::Integer(1), // Wing
        PyRep::Integer(1), // Squad
        PyRep::Integer(4), // Member
    ];
    rpc(&ctx, &mut sess1, "fleetMgr", "Invite", &invite_args)
        .await
        .expect("Invite");
    ctx.advance_secs(12);
    rpc(&ctx, &mut sess2, "fleetMgr", "AcceptInvite", &[PyRep::Integer(fleet_id)])
        .await
        .expect("AcceptInvite");
    sess2.fleet_id = Some(fleet_id);

    // 3. Register fleet advert: fleetProxy.AddFleetFinderAdvert
    let ad_args = vec![
        PyRep::String("Jita Standing Defense".into()),
        PyRep::String("Join for gate and mission security".into()),
        PyRep::Integer(3), // public
        PyRep::Bool(true),
        PyRep::Real(-10.0),
        PyRep::Real(-10.0),
    ];
    let add_rep = rpc(&ctx, &mut sess1, "fleetProxy", "AddFleetFinderAdvert", &ad_args)
        .await
        .expect("AddFleetFinderAdvert");
    assert!(matches!(add_rep, PyRep::Dict(_)), "AddFleetFinderAdvert must return Dict (#732)");
    assert_eq!(field(&add_rep, "fleetID").as_i64(), Some(fleet_id));
    assert_eq!(field(&add_rep, "fleetName").as_str(), Some("Jita Standing Defense"));
    assert_eq!(field(&add_rep, "leaderID").as_i64(), Some(PILOT_1));

    // 4. fleetProxy.GetMyFleetFinderAdvert: queries advert for caller's fleet
    let my_ad = rpc(&ctx, &mut sess1, "fleetProxy", "GetMyFleetFinderAdvert", &[])
        .await
        .expect("GetMyFleetFinderAdvert");
    match my_ad {
        PyRep::Dict(_) => {
            assert_eq!(field(&my_ad, "fleetID").as_i64(), Some(fleet_id));
            assert_eq!(field(&my_ad, "fleetName").as_str(), Some("Jita Standing Defense"));
            assert_eq!(field(&my_ad, "leaderID").as_i64(), Some(PILOT_1));
        }
        other => panic!("expected Dict from GetMyFleetFinderAdvert, got {other:?}"),
    }

    // 5. fleetProxy.UpdateAdvertInfo: updates name and description
    let update_info_args = vec![
        PyRep::String("Jita Incursion Wing".into()),
        PyRep::String("Armor fleet forming".into()),
        PyRep::Integer(2),
    ];
    let updated_info = rpc(&ctx, &mut sess1, "fleetProxy", "UpdateAdvertInfo", &update_info_args)
        .await
        .expect("UpdateAdvertInfo");
    assert!(matches!(updated_info, PyRep::Dict(_)), "UpdateAdvertInfo must return Dict (#732)");
    assert_eq!(field(&updated_info, "fleetName").as_str(), Some("Jita Incursion Wing"));

    // Verify change is persisted in advert query
    let my_ad_v2 = rpc(&ctx, &mut sess1, "fleetProxy", "GetMyFleetFinderAdvert", &[])
        .await
        .expect("GetMyFleetFinderAdvert v2");
    match my_ad_v2 {
        PyRep::Dict(_) => {
            assert_eq!(field(&my_ad_v2, "fleetName").as_str(), Some("Jita Incursion Wing"));
        }
        other => panic!("expected Dict from GetMyFleetFinderAdvert, got {other:?}"),
    }

    // 6. fleetProxy.UpdateFleetAdvertWithNewLeader: updates leader in advert
    // BF-FLEET-02: Non-boss non-leader caller cannot update allowed entities
    let unauth_entities = rpc(
        &ctx,
        &mut sess2,
        "fleetProxy",
        "UpdateAdvertAllowedEntities",
        &[PyRep::List(vec![PyRep::Integer(999)])],
    )
    .await
    .expect_err("Non-boss non-leader cannot update allowed entities");
    assert_eq!(unauth_entities.code, "FleetRoleDenied");

    // BF-FLEET-01 / BF-FLEET-03: Non-boss non-leader cannot update advert info
    let unauth_info = rpc(
        &ctx,
        &mut sess2,
        "fleetProxy",
        "UpdateAdvertInfo",
        &[PyRep::String("Rogue advert".into())],
    )
    .await
    .expect_err("Non-boss non-leader cannot update advert info");
    assert_eq!(unauth_info.code, "FleetRoleDenied");

    // BF-FLEET-01 / BF-FLEET-03: Non-boss non-leader cannot update advert leader
    let unauth_lead = rpc(
        &ctx,
        &mut sess2,
        "fleetProxy",
        "UpdateFleetAdvertWithNewLeader",
        &[PyRep::Integer(PILOT_2)],
    )
    .await
    .expect_err("Non-boss non-leader cannot update advert leader");
    assert_eq!(unauth_lead.code, "FleetRoleDenied");

    // BF-FLEET-01 / BF-FLEET-03: Boss cannot set non-member as new advert leader
    let non_member_lead = rpc(
        &ctx,
        &mut sess1,
        "fleetProxy",
        "UpdateFleetAdvertWithNewLeader",
        &[PyRep::Integer(99_999_999)],
    )
    .await
    .expect_err("Non-member cannot be set as new advert leader");
    assert_eq!(non_member_lead.code, "CustomError");
    assert!(non_member_lead.message.contains("New advert leader must be an active member of the fleet"));

    // Boss can update allowed entities
    let auth_entities = rpc(
        &ctx,
        &mut sess1,
        "fleetProxy",
        "UpdateAdvertAllowedEntities",
        &[PyRep::List(vec![PyRep::Integer(999)])],
    )
    .await
    .expect("Boss can update allowed entities");
    assert_eq!(field(&auth_entities, "allowedCount").as_i64(), Some(1));

    let update_lead_rep = rpc(
        &ctx,
        &mut sess1,
        "fleetProxy",
        "UpdateFleetAdvertWithNewLeader",
        &[PyRep::Integer(PILOT_2)],
    )
    .await
    .expect("UpdateFleetAdvertWithNewLeader");
    assert_eq!(field(&update_lead_rep, "leaderID").as_i64(), Some(PILOT_2));

    // Verify leader changed in query
    let my_ad_v3 = rpc(&ctx, &mut sess1, "fleetProxy", "GetMyFleetFinderAdvert", &[])
        .await
        .expect("GetMyFleetFinderAdvert v3");
    match my_ad_v3 {
        PyRep::Dict(_) => {
            assert_eq!(field(&my_ad_v3, "leaderID").as_i64(), Some(PILOT_2));
        }
        other => panic!("expected Dict from GetMyFleetFinderAdvert, got {other:?}"),
    }

    // 7. fleetMgr.BroadcastToBubble: broadcasts tactical alert to local bubble
    let bubble_args = vec![
        PyRep::String("Target".into()),
        PyRep::Integer(0),    // all members
        PyRep::Integer(1001), // itemID
        PyRep::Integer(601),  // typeID
    ];
    let bubble_rep = rpc(&ctx, &mut sess1, "fleetMgr", "BroadcastToBubble", &bubble_args)
        .await
        .expect("BroadcastToBubble");
    assert_eq!(field(&bubble_rep, "broadcast").as_str(), Some("Target"));

    // 8. fleetMgr.BroadcastToSystem: broadcasts tactical alert to entire system
    let system_args = vec![
        PyRep::String("HealShield".into()),
        PyRep::Integer(0),
        PyRep::Integer(PILOT_1),
        PyRep::Integer(587),
    ];
    let system_rep = rpc(&ctx, &mut sess1, "fleetMgr", "BroadcastToSystem", &system_args)
        .await
        .expect("BroadcastToSystem");
    assert_eq!(field(&system_rep, "broadcast").as_str(), Some("HealShield"));

    // 9. fleetMgr.ForceLeaveFleet: boss kicks or forces member to leave fleet
    let force_rep = rpc(&ctx, &mut sess1, "fleetMgr", "ForceLeaveFleet", &[PyRep::Integer(PILOT_2)])
        .await
        .expect("ForceLeaveFleet");
    assert_eq!(field(&force_rep, "kickedCharacterID").as_i64(), Some(PILOT_2));

    // Verify PILOT_2 is no longer in fleet
    ctx.db.with_snapshot(|snap| {
        let fleet = snap.fleets.get(&fleet_id).expect("fleet exists");
        assert!(!fleet.member_details.contains_key(&PILOT_2));
        assert_eq!(fleet.members.len(), 1);
    });

    // 10. fleetProxy.RemoveFleetFinderAdvert: removes advert and deregisters fleet
    let remove_rep = rpc(&ctx, &mut sess1, "fleetProxy", "RemoveFleetFinderAdvert", &[])
        .await
        .expect("RemoveFleetFinderAdvert");
    assert_eq!(field(&remove_rep, "removed").as_bool(), Some(true));

    // Verify advert is removed
    let my_ad_empty = rpc(&ctx, &mut sess1, "fleetProxy", "GetMyFleetFinderAdvert", &[])
        .await
        .expect("GetMyFleetFinderAdvert empty");
    assert_eq!(my_ad_empty, PyRep::None);
}

#[tokio::test]
// parity: rpc:fleetObjectHandler.Init, rpc:fleetProxy.AddFleetFinderAdvert, rpc:fleetProxy.GetAvailableFleetAds, rpc:fleetProxy.GetFleetAdsForChar, rpc:fleetProxy.GetMyFleetFinderAdvert
async fn test_fleet_proxy_advert_date_created_non_negative_across_advancetime_and_init() {
    const YEAR1800_TICKS: i64 = 199 * 365 * 86_400 * 10_000_000;

    fn assert_client_fmtdate_non_negative(ad_rep: &PyRep, client_wall_ft: i64, label: &str) {
        let date_created = field(ad_rep, "dateCreated")
            .as_i64()
            .unwrap_or_else(|| panic!("{label}: expected integer dateCreated"));
        assert!(
            date_created > 0,
            "{label}: dateCreated must be positive FILETIME ticks, got {date_created}"
        );
        let delta = client_wall_ft - date_created;
        assert!(
            delta >= 0,
            "{label}: gametime.GetWallclockTime() - dateCreated must be >= 0 (delta={delta}, client_wall_ft={client_wall_ft}, date_created={date_created})"
        );
        assert!(
            delta < YEAR1800_TICKS,
            "{label}: delta ({delta}) must stay < const.YEAR365 * 199 for FmtDate('ns')"
        );
    }

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut sess1 = login_pilot_char(&ctx, 28_012, "demo", "demo-secret", PILOT_1).await;
    let mut sess2 = login_pilot_char(&ctx, 28_013, "other", "other-secret", PILOT_2).await;
    sess1.role |= eve_machonet::service_roles::ROLE_GML;
    sess1.solar_system_id = Some(30_000_142);
    sess2.solar_system_id = Some(30_000_142);

    // 1. AdvanceClock before CreateFleet + Init (#1295-#1298 live sequence)
    rpc(&ctx, &mut sess1, "timeControl", "AdvanceClock", &[PyRep::Integer(7_200)])
        .await
        .expect("AdvanceClock +7200s");
    assert_eq!(ctx.unrebased_clock_offset_secs(), 7_200);

    let fid_rep = rpc(&ctx, &mut sess1, "fleetObjectHandler", "CreateFleet", &[])
        .await
        .expect("CreateFleet");
    let create_bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&fid_rep)
        .expect("CreateFleet bound/id rep");
    assert!(create_bid > 0);
    let fleet_id = sess1.fleet_id.expect("CreateFleet sets session.fleet_id");
    assert!(fleet_id > 0);

    let init_ad_info = PyRep::keyval([
        ("fleetName", PyRep::String("Post-AdvanceClock Init Fleet".into())),
        ("description", PyRep::String("Created after AdvanceClock".into())),
        ("inviteScope", PyRep::Integer(3)),
        ("useAdvanceOptions", PyRep::Bool(true)),
        ("minStanding", PyRep::Real(-10.0)),
        ("minSecurity", PyRep::Real(-10.0)),
    ]);
    rpc(
        &ctx,
        &mut sess1,
        "fleetObjectHandler",
        "Init",
        &[PyRep::None, PyRep::None, init_ad_info],
    )
    .await
    .expect("fleetObjectHandler.Init");

    // AdvanceClock again after creation + advance virtual time by 12s
    rpc(&ctx, &mut sess1, "timeControl", "AdvanceClock", &[PyRep::Integer(1_800)])
        .await
        .expect("AdvanceClock +1800s");
    ctx.advance_secs(12);

    let my_init_ad = rpc(&ctx, &mut sess1, "fleetProxy", "GetMyFleetFinderAdvert", &[])
        .await
        .expect("GetMyFleetFinderAdvert after Init");
    let avail_init = rpc(&ctx, &mut sess2, "fleetProxy", "GetAvailableFleetAds", &[])
        .await
        .expect("GetAvailableFleetAds after Init");
    let char_init = rpc(&ctx, &mut sess2, "fleetProxy", "GetFleetAdsForChar", &[])
        .await
        .expect("GetFleetAdsForChar after Init");

    let client_wall_after_init = rpc(&ctx, &mut sess2, "machoNet", "GetTime", &[])
        .await
        .expect("machoNet.GetTime after Init")
        .as_i64()
        .expect("GetTime integer");

    assert_client_fmtdate_non_negative(&my_init_ad, client_wall_after_init, "GetMyFleetFinderAdvert(Init)");
    for (label, rep) in [
        ("GetAvailableFleetAds(Init)", avail_init),
        ("GetFleetAdsForChar(Init)", char_init),
    ] {
        let PyRep::Dict(entries) = rep else {
            panic!("{label}: expected Dict");
        };
        let ad_entry = entries
            .iter()
            .find(|(k, _)| k.as_i64() == Some(fleet_id))
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("{label}: missing fleet_id {fleet_id}"));
        assert_client_fmtdate_non_negative(ad_entry, client_wall_after_init, label);
    }

    // 2. AddFleetFinderAdvert + UpdateAdvertInfo after further AdvanceClock
    rpc(&ctx, &mut sess1, "timeControl", "AdvanceClock", &[PyRep::Integer(3_600)])
        .await
        .expect("AdvanceClock +3600s");

    let add_rep = rpc(
        &ctx,
        &mut sess1,
        "fleetProxy",
        "AddFleetFinderAdvert",
        &[
            PyRep::String("AdvanceClock Public Ops".into()),
            PyRep::String("Open fleet".into()),
            PyRep::Integer(3),
            PyRep::Bool(true),
            PyRep::Real(-10.0),
            PyRep::Real(-10.0),
        ],
    )
    .await
    .expect("AddFleetFinderAdvert");
    let upd_rep = rpc(
        &ctx,
        &mut sess1,
        "fleetProxy",
        "UpdateAdvertInfo",
        &[
            PyRep::String("AdvanceClock Public Ops v2".into()),
            PyRep::String("Still open".into()),
            PyRep::Integer(3),
        ],
    )
    .await
    .expect("UpdateAdvertInfo");

    let avail_after_add = rpc(&ctx, &mut sess2, "fleetProxy", "GetAvailableFleetAds", &[])
        .await
        .expect("GetAvailableFleetAds after Add");
    let char_after_add = rpc(&ctx, &mut sess2, "fleetProxy", "GetFleetAdsForChar", &[])
        .await
        .expect("GetFleetAdsForChar after Add");
    let my_after_add = rpc(&ctx, &mut sess1, "fleetProxy", "GetMyFleetFinderAdvert", &[])
        .await
        .expect("GetMyFleetFinderAdvert after Add");

    let client_wall_after_add = rpc(&ctx, &mut sess2, "machoNet", "GetTime", &[])
        .await
        .expect("machoNet.GetTime after Add")
        .as_i64()
        .expect("GetTime integer");

    assert_client_fmtdate_non_negative(&add_rep, client_wall_after_add, "AddFleetFinderAdvert");
    assert_client_fmtdate_non_negative(&upd_rep, client_wall_after_add, "UpdateAdvertInfo");
    assert_client_fmtdate_non_negative(&my_after_add, client_wall_after_add, "GetMyFleetFinderAdvert(Add)");
    for (label, rep) in [
        ("GetAvailableFleetAds(Add)", avail_after_add),
        ("GetFleetAdsForChar(Add)", char_after_add),
    ] {
        let PyRep::Dict(entries) = rep else {
            panic!("{label}: expected Dict");
        };
        let ad_entry = entries
            .iter()
            .find(|(k, _)| k.as_i64() == Some(fleet_id))
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("{label}: missing fleet_id {fleet_id}"));
        assert_client_fmtdate_non_negative(ad_entry, client_wall_after_add, label);
    }
}
