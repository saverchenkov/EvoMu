//! Integration tests closing 17 `feat:cosmetics.*` and `feat:crimewatch.*` parity rows (Batch 23).
use crate::crimewatch_hostility::{dict_get, item_rec, setup_pilot_in_space as raw_setup_pilot_in_space};
use crate::quasar_goal_tale_notices::{bytes, sub, varint};
use crate::quasar_progression_complete::quasar_rpc;
use eve_db::{InventoryFlag, IskCents, TrainedSkillRecord};
use eve_machonet::SessionState;
use eve_proto::quasar::{encode_bytes_field, encode_string_field, encode_varint_field, WireMessage};
use eve_proto::PyRep;
use eve_server::combat::crimewatch::AggressionEvaluation;
use eve_server::combat::npc_ai::compute_sec_status_gain;
use eve_server::formulas::concord_response_delay_sec;
use eve_server::quasar_gateway::STATUS_OK;
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::{
    check_crimewatch_action_restriction, evaluate_and_record_pvp_aggression,
    evaluate_and_record_remote_assistance, evaluate_faction_police_response,
    faction_police_sec_threshold, set_char_safety_level, SafetyLevel,
};
use eve_server::services::quasar_cosmetics_market::PARAGON_CORP_ID;
use glam::DVec3;
use std::collections::HashMap;
const JITA_SYS: u32 = 30_000_142; // 0.9
const AMARR_SYS: u32 = 30_002_187; // 1.0
const UEDAMA_SYS: u32 = 30_002_768; // 0.5
const TAMA_SYS: u32 = 30_002_813; // 0.3 (low-sec)
const HED_GP_SYS: u32 = 30_001_161; // -0.2 (null-sec)
async fn setup_pilot_in_space(
    ctx: &ServerContext,
    user_id: u64,
    char_id: i64,
    corp_id: i64,
    ship_id: i64,
    ship_type_id: u32,
    solar_system_id: u32,
    pos: glam::DVec3,
) -> SessionState {
    let _raw_sess = raw_setup_pilot_in_space(
        ctx,
        user_id,
        char_id,
        corp_id,
        ship_id,
        ship_type_id,
        solar_system_id,
        pos,
    )
    .await;
    ctx.db.with_mut_snapshot(|s| {
        eve_testkit::legal_fixture::ensure_legal_test_pilot_in_snap(
            s,
            &ctx.sde,
            &eve_testkit::legal_fixture::LegalTestPilotSpec {
                char_id,
                user_id: Some(user_id),
                corporation_id: Some(corp_id),
                location: eve_testkit::legal_fixture::PilotLocationSpec::InSpace {
                    solar_system_id,
                },
                ship_type_id: Some(ship_type_id),
                ..Default::default()
            },
        );
    });
    let sess = crate::common::session_for_character(ctx, 7_000 + user_id, char_id);
    crate::common::assert_it_legal_fixture(ctx, "setup_pilot_in_space", &sess, false, 0);
    sess
}

fn seed_market_char(ctx: &ServerContext, cid: i64, corp: u32, isk: i64, plex: i64) {
    ctx.db.with_mut_snapshot(|s| {
        eve_testkit::legal_fixture::ensure_legal_test_pilot_in_snap(
            s,
            &ctx.sde,
            &eve_testkit::legal_fixture::LegalTestPilotSpec {
                char_id: cid,
                corporation_id: Some(corp as i64),
                location: eve_testkit::legal_fixture::PilotLocationSpec::Station {
                    station_id: 60_003_760,
                    solar_system_id: None,
                },
                ..Default::default()
            },
        );
        let ch = s.characters.get_mut(&cid).unwrap();
        ch.balance = IskCents::from_isk(isk);
        ch.plex_balance = plex;
        ch.loyalty_points.insert(PARAGON_CORP_ID as i64, 100_000);
    });
}

#[tokio::test]
async fn test_b23_skinr_sequencing_and_paragon_hub_listing() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let seller_cid: u32 = 95_230_001;
    let buyer_cid: u32 = 95_230_002;
    let corp_id: u32 = 98_230_001;
    seed_market_char(&ctx, seller_cid as i64, corp_id, 50_000_000, 5_000);
    seed_market_char(&ctx, buyer_cid as i64, corp_id, 50_000_000, 5_000);
    ctx.db.with_mut_snapshot(|s| {
        let sk = s.skills.entry(seller_cid as i64).or_default();
        for &(tid, lvl) in &[
            (81377, 5),
            (81372, 5),
            (84217, 5),
            (84218, 5),
            (81368, 2),
        ] {
            sk.insert(
                tid,
                TrainedSkillRecord {
                    type_id: tid,
                    level: lvl,
                    skill_points: 256_000.0,
                },
            );
        }
    });
    let mut seller_gm = crate::common::gateway_session(
        &ctx,
        952_309,
        seller_cid as i64,
        Some(corp_id as i64),
        true,
    );
    let mut seller = crate::common::gateway_session(
        &ctx,
        952_301,
        seller_cid as i64,
        Some(corp_id as i64),
        false,
    );
    let mut buyer = crate::common::gateway_session(
        &ctx,
        952_302,
        buyer_cid as i64,
        Some(corp_id as i64),
        false,
    );
    crate::common::assert_it_legal_fixture(&ctx, "b23_skinr seller_gm", &seller_gm, false, 0);
    crate::common::assert_it_legal_fixture(&ctx, "b23_skinr seller", &seller, false, 0);
    crate::common::assert_it_legal_fixture(&ctx, "b23_skinr buyer", &buyer, false, 0);
    // 1. Check tier durations scaled by SDE Induction skills (30% discount)
    let rsp_dur = quasar_rpc(
        &ctx,
        &mut seller,
        "eve_public.cosmetic.ship.skin.thirdparty.sequencing.api.GetTierDurationsRequest",
        Vec::new(),
    ).await;
    assert_eq!(rsp_dur.status_code, STATUS_OK);
    let wm_dur = WireMessage::decode(&rsp_dur.payload.as_ref().unwrap().value).expect("decode dur");
    assert_eq!(varint(&wm_dur, 2), Some(30));
    // 2. Check Paragon Hub tax rate reduced by Paragon Relations + Paragon Partnership (20% - 10% = 10%)
    let rsp_tax = quasar_rpc(
        &ctx,
        &mut seller,
        "eve_public.cosmetic.market.api.GetTaxRateRequest",
        Vec::new(),
    ).await;
    assert_eq!(rsp_tax.status_code, STATUS_OK);
    let wm_tax = WireMessage::decode(&rsp_tax.payload.as_ref().unwrap().value).expect("decode tax");
    let tr_msg = sub(&wm_tax, 1);
    assert_eq!(varint(&tr_msg, 1), Some(20)); // sint64(10) zigzag-encoded = 20
    // 3. Grant unactivated custom SKIN license, list on Paragon Hub, and have buyer purchase it
    let skin_hex = "b2300001000000000000000000000001";
    let mut grant_req = Vec::new();
    let mut skin_id = Vec::new();
    encode_string_field(1, skin_hex, &mut skin_id);
    encode_bytes_field(1, &skin_id, &mut grant_req);
    encode_varint_field(2, 2, &mut grant_req);
    let rsp_grant = quasar_rpc(
        &ctx,
        &mut seller_gm,
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.GrantRequest",
        grant_req,
    ).await;
    assert_eq!(rsp_grant.status_code, STATUS_OK);
    let mut price_isk = Vec::new();
    encode_varint_field(1, 1_000_000 * 2, &mut price_isk); // sint64 zigzag of 1_000_000
    let mut lic_id_msg = Vec::new();
    let mut seller_seq = Vec::new();
    encode_varint_field(1, seller_cid as u64, &mut seller_seq);
    encode_bytes_field(1, &seller_seq, &mut lic_id_msg);
    encode_bytes_field(2, &skin_id, &mut lic_id_msg);
    let mut dur_msg = Vec::new();
    encode_varint_field(1, 86_400, &mut dur_msg);
    let mut target_msg = Vec::new();
    encode_varint_field(1, 1, &mut target_msg);
    let mut create_req = Vec::new();
    encode_bytes_field(1, &price_isk, &mut create_req);
    encode_bytes_field(3, &lic_id_msg, &mut create_req);
    encode_bytes_field(4, &dur_msg, &mut create_req);
    encode_varint_field(5, 1, &mut create_req);
    encode_bytes_field(6, &target_msg, &mut create_req);
    let rsp_create = quasar_rpc(
        &ctx,
        &mut seller,
        "eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingRequest",
        create_req,
    ).await;
    assert_eq!(rsp_create.status_code, STATUS_OK);
    let rsp_owned = quasar_rpc(
        &ctx,
        &mut seller,
        "eve_public.cosmetic.market.skin.listing.api.GetAllOwnedRequest",
        Vec::new(),
    ).await;
    assert_eq!(rsp_owned.status_code, STATUS_OK);
    let wm_owned = WireMessage::decode(&rsp_owned.payload.as_ref().unwrap().value).expect("decode owned");
    let owned_listing = sub(&wm_owned, 1);
    let listing_uuid = bytes(&sub(&owned_listing, 1), 1);
    let listing_price_isk = sub(&sub(&owned_listing, 2), 5);
    assert_eq!(varint(&listing_price_isk, 1), Some(1_000_000 * 2)); // sint64 ZigZag-encoded
    let seller_bal_before_sale = ctx
        .db
        .with_snapshot(|s| s.characters[&(seller_cid as i64)].balance.0);
    let mut uuid_msg = Vec::new();
    encode_bytes_field(1, &listing_uuid, &mut uuid_msg);
    let mut buy_req = Vec::new();
    encode_bytes_field(1, &uuid_msg, &mut buy_req);
    encode_varint_field(2, 1, &mut buy_req);
    let rsp_buy = quasar_rpc(
        &ctx,
        &mut buyer,
        "eve_public.cosmetic.market.skin.listing.api.InitiatePurchaseListingRequest",
        buy_req,
    ).await;
    assert_eq!(rsp_buy.status_code, STATUS_OK);
    let seller_bal_after_sale = ctx
        .db
        .with_snapshot(|s| s.characters[&(seller_cid as i64)].balance.0);
    assert_eq!(seller_bal_after_sale - seller_bal_before_sale, 90_000_000);
}

#[tokio::test]
async fn test_b23_sec_status_caps_tags_outlaw_and_faction_police() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let char_id: i64 = 95_230_010;
    let ship_id: i64 = 105_230_010;
    let pod_id: i64 = 105_230_011;
    let lowsec_sec_office_station = ctx
        .sde
        .stations
        .values()
        .find_map(|st| {
            let sec = ctx.sde.solar_systems.get(&st.solar_system_id)?.security_status;
            let has_office = ctx
                .sde
                .station_operations
                .get(&st.operation_id)
                .is_some_and(|op| {
                    op.services.iter().any(|sid| {
                        ctx.sde.station_services.get(sid).is_some_and(|svc| {
                            svc.name.eq_ignore_ascii_case("Security Office")
                                || svc.name.eq_ignore_ascii_case("securityOffice")
                        })
                    })
                })
                || st.owner_corporation_id == 1_000_125
                || st.owner_corporation_id == 1_000_137;
            (0.0 < sec && sec < 0.45 && has_office).then_some(st.station_id)
        })
        .unwrap_or(60_014_861);
    let mut sess = setup_pilot_in_space(&ctx, 952_310, char_id, 98_230_002, ship_id, 621, JITA_SYS, DVec3::ZERO).await;
    ctx.db.with_mut_snapshot(|s| {
        eve_testkit::legal_fixture::ensure_legal_test_pilot_in_snap(
            s,
            &ctx.sde,
            &eve_testkit::legal_fixture::LegalTestPilotSpec {
                char_id,
                user_id: Some(952_310),
                corporation_id: Some(98_230_002),
                location: eve_testkit::legal_fixture::PilotLocationSpec::Station {
                    station_id: lowsec_sec_office_station,
                    solar_system_id: None,
                },
                ship_type_id: Some(621),
                ..Default::default()
            },
        );
    });
    sess = crate::common::session_for_character(&ctx, sess.session_id, char_id);
    crate::common::assert_it_legal_fixture(&ctx, "b23_sec_status_caps_lowsec", &sess, false, 0);
    // 1. Security status gain caps at +5.0 from NPC kills
    assert_eq!(compute_sec_status_gain(5.0, 1_000_000.0), 0.0);
    let near_cap = compute_sec_status_gain(4.9999, 1_000_000.0);
    assert!((4.9999 + near_cap) <= 5.0 + 1e-9);
    // 2. Clone soldier tag tier bands: Trainer (-10..-8), Recruiter (-8..-5), Transporter (-5..-2), Negotiator (-2..0)
    ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&char_id).unwrap();
        ch.station_id = Some(lowsec_sec_office_station);
        ch.balance = IskCents::from_isk(50_000_000);
        ch.security_status = -9.0;
        s.items.insert(
            700_001,
            item_rec(700_001, 33138, char_id, lowsec_sec_office_station, InventoryFlag::Hangar, 2, false),
        );
        s.items.insert(
            700_002,
            item_rec(700_002, 33139, char_id, lowsec_sec_office_station, InventoryFlag::Hangar, 2, false),
        );
        s.items.insert(
            700_003,
            item_rec(700_003, 33141, char_id, lowsec_sec_office_station, InventoryFlag::Hangar, 2, false),
        );
    });
    let kw = HashMap::new();
    let bad_tag = ctx
        .dispatch_rpc(
            &mut sess,
            "crimewatch",
            None,
            "ApplyTagsForSecStatus",
            &[PyRep::Real(-8.5), PyRep::Dict(vec![(PyRep::Integer(33139), PyRep::Integer(1))])],
            &kw,
            None,
        ).await;
    assert_eq!(bad_tag.unwrap_err().code, "SecurityTagBandMismatch");
    let ok_tag = ctx
        .dispatch_rpc(
            &mut sess,
            "crimewatch",
            None,
            "ApplyTagsForSecStatus",
            &[PyRep::Real(-8.5), PyRep::Dict(vec![(PyRep::Integer(33138), PyRep::Integer(1))])],
            &kw,
            None,
        ).await
        .expect("Trainer tag accepted");
    assert_eq!(
        dict_get(&ok_tag, "newSecurityStatus").and_then(|v| v.as_f64()),
        Some(-8.5)
    );
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&char_id).unwrap().security_status = -0.2;
    });
    let cap_tag = ctx
        .dispatch_rpc(
            &mut sess,
            "crimewatch",
            None,
            "ApplyTagsForSecStatus",
            &[PyRep::Real(0.3), PyRep::Dict(vec![(PyRep::Integer(33141), PyRep::Integer(1))])],
            &kw,
            None,
        ).await
        .expect("Negotiator tag caps at 0.0");
    assert!(
        dict_get(&cap_tag, "newSecurityStatus")
            .and_then(|v| v.as_f64())
            .unwrap()
            .abs()
            < 1e-6
    );
    // 3. Faction police thresholds per system security & pod vs ship
    assert_eq!(faction_police_sec_threshold(1.0), Some(-2.0));
    assert_eq!(faction_police_sec_threshold(0.9), Some(-2.5));
    assert_eq!(faction_police_sec_threshold(0.8), Some(-3.0));
    assert_eq!(faction_police_sec_threshold(0.7), Some(-3.5));
    assert_eq!(faction_police_sec_threshold(0.6), Some(-4.0));
    assert_eq!(faction_police_sec_threshold(0.5), Some(-4.5));
    ctx.db.with_mut_snapshot(|s| {
        eve_testkit::legal_fixture::ensure_legal_test_pilot_in_snap(
            s,
            &ctx.sde,
            &eve_testkit::legal_fixture::LegalTestPilotSpec {
                char_id,
                user_id: Some(952_310),
                corporation_id: Some(98_230_002),
                location: eve_testkit::legal_fixture::PilotLocationSpec::InSpace {
                    solar_system_id: JITA_SYS,
                },
                ship_type_id: Some(621),
                ..Default::default()
            },
        );
        s.characters.get_mut(&char_id).unwrap().security_status = -5.0;
        s.items.insert(
            pod_id,
            item_rec(pod_id, 670, char_id, JITA_SYS as i64, InventoryFlag::None, 1, true),
        );
    });
    let (engage_ship, allow_ship_dock, _) =
        evaluate_faction_police_response(&ctx, JITA_SYS, char_id, ship_id).await;
    assert!(engage_ship);
    assert!(!allow_ship_dock);
    let (engage_pod, allow_pod_dock, _) =
        evaluate_faction_police_response(&ctx, JITA_SYS, char_id, pod_id).await;
    assert!(!engage_pod);
    assert!(allow_pod_dock);
    // 4. Outlaw status (<= -4.95): legal to attack in high-sec without CONCORD
    let hunter_id: i64 = 95_230_011;
    let hunter_ship: i64 = 105_230_012;
    let _ = setup_pilot_in_space(
        &ctx,
        952_311,
        hunter_id,
        98_230_003,
        hunter_ship,
        621,
        JITA_SYS,
        DVec3::new(1000.0, 0.0, 0.0),
    ).await;
    evaluate_and_record_pvp_aggression(&ctx, hunter_id, hunter_ship, JITA_SYS, ship_id, false)
        .expect("attacking outlaw is legal");
    let now = ctx.now_unix();
    assert!(!ctx.crimewatch.write().unwrap().get_or_create(hunter_id).is_criminal(now));
}

#[tokio::test]
async fn test_b23_weapon_timer_scope_and_pvp_logoff_renewal() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let char_id: i64 = 95_230_020;
    let ship_id: i64 = 105_230_020;
    let mut sess = setup_pilot_in_space(&ctx, 952_320, char_id, 98_230_004, ship_id, 621, UEDAMA_SYS, DVec3::ZERO).await;
    let now = ctx.now_unix();
    ctx.crimewatch.write().unwrap().trigger_weapon_timer(char_id, now);
    for act in [
        "stargate_jump",
        "dock",
        "acceleration_gate",
        "eject",
        "store_ship",
        "refit",
        "switch_ship",
        "tether",
    ] {
        assert!(
            check_crimewatch_action_restriction(&ctx, char_id, ship_id, UEDAMA_SYS, act, now)
                .is_err(),
            "weapon timer must block {act}"
        );
    }
    // Disconnected ship PvP logoff timer renewal vs NPC timer non-renewal
    let victim_id: i64 = 95_230_021;
    let _ = setup_pilot_in_space(
        &ctx,
        952_321,
        victim_id,
        98_230_005,
        105_230_021,
        621,
        UEDAMA_SYS,
        DVec3::new(500.0, 0.0, 0.0),
    ).await;
    let disc = eve_server::sp6_lifecycle::handle_character_logoff_or_disconnect(&ctx, victim_id).await
        .expect("disconnect in space");
    let initial_rem = disc.remove_at_unix;

    eve_server::sp6_lifecycle::record_npc_aggression_timer(&ctx, victim_id, now + 10);
    let rem_after_npc = eve_server::sp6_lifecycle::with_sp6_state(&ctx.db, |st| {
        st.disconnected_ships[&victim_id].remove_at_unix
    });
    assert_eq!(rem_after_npc, initial_rem);

    eve_server::sp6_lifecycle::record_pvp_aggression_and_renew_logoff_timer(
        &ctx,
        char_id,
        victim_id,
        now + 500,
    );
    let rem_after_pvp = eve_server::sp6_lifecycle::with_sp6_state(&ctx.db, |st| {
        st.disconnected_ships[&victim_id].remove_at_unix
    });
    assert_eq!(rem_after_pvp, now + 1_400);

    // PvP timer blocks Abyssal filament activation
    let kw = HashMap::new();
    let fil_err = ctx
        .dispatch_rpc(
            &mut sess,
            "abyssalMgr",
            None,
            "AbyssalEntranceDeployment",
            &[PyRep::Integer(47_765)],
            &kw,
            None,
        ).await;
    assert_eq!(fil_err.unwrap_err().code, "PvpTimerActive");
}

#[tokio::test]
async fn test_b23_concord_response_scaling_and_highsec_criminal_restrictions() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let _ = concord_response_delay_sec(0.5);
    for (sec, expected_delay) in [
        (0.5, 19.0),
        (0.6, 14.0),
        (0.7, 11.0),
        (0.8, 8.0),
        (0.9, 6.0),
        (1.0, 6.0),
    ] {
        let mut cw = eve_server::combat::crimewatch::CrimeWatchDirector::new();
        let ev = cw.handle_combat_aggression_with_pod(1, 2, 10, JITA_SYS, sec, false, false, 100);
        assert_eq!(
            ev,
            AggressionEvaluation::CriminalFlagTriggered {
                concord_delay_sec: expected_delay,
                arrival_unix: 100 + expected_delay as u64,
            }
        );
    }

    let crim_id: i64 = 95_230_030;
    let crim_ship: i64 = 105_230_030;
    let vic_id: i64 = 95_230_031;
    let vic_ship: i64 = 105_230_031;
    let _ = setup_pilot_in_space(&ctx, 952_330, crim_id, 98_230_006, crim_ship, 621, JITA_SYS, DVec3::ZERO).await;
    let _ = setup_pilot_in_space(
        &ctx,
        952_331,
        vic_id,
        98_230_007,
        vic_ship,
        621,
        JITA_SYS,
        DVec3::new(1000.0, 0.0, 0.0),
    ).await;

    let now = ctx.now_unix();
    let eval = ctx
        .crimewatch
        .write()
        .unwrap()
        .handle_combat_aggression_with_pod(
            crim_id,
            vic_id,
            crim_ship,
            JITA_SYS,
            0.9,
            false,
            false,
            now,
        );
    assert_eq!(
        eval,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 6.0,
            arrival_unix: now + 6,
        }
    );

    for act in [
        "warp",
        "stargate_jump",
        "dock",
        "eject",
        "store_ship",
        "switch_ship",
    ] {
        assert!(
            check_crimewatch_action_restriction(&ctx, crim_id, crim_ship, JITA_SYS, act, now)
                .is_err(),
            "high-sec criminal must block {act}"
        );
    }

    let mut cw_director = eve_server::combat::crimewatch::CrimeWatchDirector::new();
    let _ = cw_director.handle_combat_aggression_with_pod(
        crim_id,
        vic_id,
        crim_ship,
        JITA_SYS,
        0.9,
        false,
        false,
        now,
    );
    let reports = cw_director.step_concord(&ctx, now + 10, 42).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].webbed_speed_fraction, 0.0);
    assert_eq!(reports[0].warp_scramble_strength, 100);
    assert_eq!(reports[0].capacitor_after_neut, 0.0);
    assert!(reports[0].ecm_jammed);
    assert!(reports[0].death_result.is_ok());

    let low_att: i64 = 95_230_032;
    let low_vic: i64 = 95_230_033;
    let e_ship = ctx
        .crimewatch
        .write()
        .unwrap()
        .handle_combat_aggression_with_pod(
            low_att,
            low_vic,
            105_230_032,
            TAMA_SYS,
            0.3,
            false,
            false,
            now,
        );
    assert_eq!(e_ship, AggressionEvaluation::SuspectFlagTriggered);

    let e_pod = ctx
        .crimewatch
        .write()
        .unwrap()
        .handle_combat_aggression_with_pod(
            low_att,
            low_vic,
            105_230_032,
            TAMA_SYS,
            0.3,
            false,
            true,
            now,
        );
    assert_eq!(
        e_pod,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 0.0,
            arrival_unix: now,
        }
    );
}

#[tokio::test]
async fn test_b23_suspect_looting_ess_and_criminal_wreck_auto_abandon() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let thief_id: i64 = 95_230_040;
    let thief_ship: i64 = 105_230_040;
    let owner_id: i64 = 95_230_041;
    let mut thief_sess = setup_pilot_in_space(&ctx, 952_340, thief_id, 98_230_008, thief_ship, 621, HED_GP_SYS, DVec3::ZERO).await;
    let _ = setup_pilot_in_space(&ctx, 952_341, owner_id, 98_230_009, 105_230_041, 621, HED_GP_SYS, DVec3::new(1000.0, 0.0, 0.0)).await;
    let ess_ball_id: i64 = 700_099;
    let _ = ctx.systems.get_or_spawn(HED_GP_SYS).spawn_ball(eve_destiny::Ball {
        id: ess_ball_id,
        type_id: 32882,
        position: DVec3::new(1_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 1.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 500.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    }).await;

    ctx.db.with_mut_snapshot(|s| {
        s.system_states.entry(HED_GP_SYS).or_default().ess_main_bank = IskCents::from_isk(10_000_000);
    });
    let kw = HashMap::new();
    let ess_link_res = ctx
        .dispatch_rpc(
            &mut thief_sess,
            "essMgr",
            None,
            "AttemptLinkToMainBank",
            &[PyRep::Integer(ess_ball_id)],
            &kw,
            None,
        ).await
        .expect("AttemptLinkToMainBank");
    assert_eq!(
        dict_get(&ess_link_res, "linked").and_then(|v| match v {
            PyRep::Bool(b) => Some(*b),
            _ => None,
        }),
        Some(true)
    );
    let now = ctx.now_unix();
    assert!(ctx.crimewatch.read().unwrap().is_suspect(thief_id, now));

    let looter_id: i64 = 95_230_042;
    let looter_ship: i64 = 105_230_042;
    let mut looter_sess = setup_pilot_in_space(&ctx, 952_342, looter_id, 98_230_010, looter_ship, 621, JITA_SYS, DVec3::ZERO).await;
    set_char_safety_level(&ctx, looter_id, SafetyLevel::Green);
    ctx.crimewatch
        .write()
        .unwrap()
        .get_or_create(owner_id)
        .criminal_flag_until_unix = now + 900;
    ctx.db.with_mut_snapshot(|s| {
        eve_testkit::legal_fixture::ensure_legal_test_pilot_in_snap(
            s,
            &ctx.sde,
            &eve_testkit::legal_fixture::LegalTestPilotSpec {
                char_id: owner_id,
                user_id: Some(952_341),
                corporation_id: Some(98_230_009),
                location: eve_testkit::legal_fixture::PilotLocationSpec::InSpace {
                    solar_system_id: JITA_SYS,
                },
                ship_type_id: Some(621),
                ..Default::default()
            },
        );
        s.items.insert(
            700_040,
            item_rec(700_040, 23, owner_id, JITA_SYS as i64, InventoryFlag::None, 1, true),
        );
        s.items.insert(
            700_041,
            item_rec(700_041, 34, owner_id, 700_040, InventoryFlag::Cargo, 100, false),
        );
    });
    let loot_res = ctx
        .dispatch_rpc(
            &mut looter_sess,
            "invbroker",
            None,
            "Add",
            &[
                PyRep::Integer(700_041),
                PyRep::Integer(700_040),
                PyRep::Integer(InventoryFlag::Cargo as i64),
                PyRep::Integer(50),
                PyRep::Integer(looter_ship),
            ],
            &kw,
            None,
        ).await;
    assert!(loot_res.is_ok(), "criminal jetcan is auto-abandoned and lootable under Green safety");
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&700_041].quantity), 50);
    assert!(!ctx.crimewatch.read().unwrap().is_suspect(looter_id, now));
}

#[tokio::test]
async fn test_b23_limited_engagement_duel_safety_and_third_party_assistance() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let p1_id: i64 = 95_230_050;
    let p1_ship: i64 = 105_230_050;
    let p2_id: i64 = 95_230_051;
    let p2_ship: i64 = 105_230_051;
    let logi_id: i64 = 95_230_052;
    let logi_ship: i64 = 105_230_052;

    let mut p1_sess = setup_pilot_in_space(&ctx, 952_350, p1_id, 98_230_011, p1_ship, 621, AMARR_SYS, DVec3::ZERO).await;
    let mut p2_sess = setup_pilot_in_space(
        &ctx,
        952_351,
        p2_id,
        98_230_012,
        p2_ship,
        621,
        AMARR_SYS,
        DVec3::new(1000.0, 0.0, 0.0),
    ).await;
    let _ = setup_pilot_in_space(
        &ctx,
        952_352,
        logi_id,
        98_230_013,
        logi_ship,
        621,
        AMARR_SYS,
        DVec3::new(1500.0, 0.0, 0.0),
    ).await;

    let kw = HashMap::new();
    let duel_res = ctx
        .dispatch_rpc(
            &mut p1_sess,
            "crimewatch",
            None,
            "StartDuelChallenge",
            &[PyRep::Integer(p2_id)],
            &kw,
            None,
        ).await
        .expect("StartDuelChallenge");
    assert_eq!(dict_get(&duel_res, "targetID").and_then(PyRep::as_i64), Some(p2_id));
    let resp = ctx
        .dispatch_rpc(
            &mut p2_sess,
            "crimewatch",
            None,
            "RespondToDuelChallenge",
            &[PyRep::Integer(p1_id), PyRep::Bool(true)],
            &kw,
            None,
        ).await
        .expect("RespondToDuelChallenge");
    assert_eq!(
        dict_get(&resp, "limitedEngagementSeconds").and_then(|v| v.as_i64()),
        Some(300)
    );

    evaluate_and_record_pvp_aggression(&ctx, p1_id, p1_ship, AMARR_SYS, p2_ship, false)
        .expect("duel combat is legal");
    let now = ctx.now_unix();
    assert!(!ctx.crimewatch.write().unwrap().get_or_create(p1_id).is_criminal(now));

    set_char_safety_level(&ctx, logi_id, SafetyLevel::Green);
    let green_err = evaluate_and_record_remote_assistance(&ctx, logi_id, logi_ship, AMARR_SYS, p1_ship);
    assert_eq!(green_err.unwrap_err().code, "CantDoInCurrentSafetyLevel");

    set_char_safety_level(&ctx, logi_id, SafetyLevel::Red);
    evaluate_and_record_remote_assistance(&ctx, logi_id, logi_ship, AMARR_SYS, p1_ship)
        .expect("Red safety allows remote assistance");
    assert!(ctx.crimewatch.write().unwrap().get_or_create(logi_id).is_criminal(now));
}

#[allow(unused_imports, dead_code, unused_variables, unused_mut)]
pub(crate) mod abyssal_exit_suspect_war_interference_and_skinr {
    use super::*;

// Integration tests for Abyssal exit suspect flag, war interference, command burst filter, CONCORD, jump-in, and SKINR customization.

use super::setup_pilot_in_space;
use crate::crimewatch_hostility::{dict_get, item_rec};
use eve_db::{InventoryFlag, WarRecord};
use eve_proto::PyRep;
use eve_server::combat::crimewatch::concord_delay_for_security;
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::{
    evaluate_and_record_pvp_aggression, evaluate_and_record_remote_assistance,
    set_char_safety_level, SafetyLevel,
};
use eve_server::services::pve_abyssal_lifecycle::evacuate_abyssal_pockets_for_downtime;
use eve_server::services::tactical_modules::activate_command_burst;
use glam::DVec3;
use std::collections::HashMap;

const AMARR_SYS: u32 = 30_002_187; // 1.0
const TAMA_SYS: u32 = 30_002_813; // 0.3

#[tokio::test]
async fn test_b23_abyssal_suspect_flag_on_exit_not_entry() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let char_id: i64 = 95_230_101;
    let ship_id: i64 = 105_230_101;
    let sys_07 = ctx
        .sde
        .solar_systems
        .iter()
        .find_map(|(&sid, s)| (0.65..0.75).contains(&s.security_status).then_some(sid))
        .expect("0.7 high-sec system in SDE");
    let mut sess = setup_pilot_in_space(&ctx, 952_401, char_id, 98_230_101, ship_id, 621, sys_07, DVec3::ZERO).await;

    let t6_filament_tid = ctx
        .sde
        .types
        .keys()
        .copied()
        .filter(|&tid| {
            eve_server::services::pve_special_sites_abyssal::classify_abyssal_filament(tid)
                .is_some_and(|(tier, _)| tier == 6)
        })
        .min()
        .unwrap_or(56_139);

    ctx.db.with_mut_snapshot(|s| {
        s.items.insert(
            700_101,
            item_rec(700_101, t6_filament_tid, char_id, ship_id, InventoryFlag::Cargo, 1, false),
        );
    });

    let kw = HashMap::new();
    let deploy_res = ctx
        .dispatch_rpc(
            &mut sess,
            "abyssalMgr",
            None,
            "AbyssalEntranceDeployment",
            &[PyRep::Integer(700_101)],
            &kw,
            None,
        )
        .await
        .expect("AbyssalEntranceDeployment");
    let trace_ball_id = dict_get(&deploy_res, "traceBallID")
        .and_then(|v| v.as_i64())
        .expect("traceBallID");
    let enter_res = ctx
        .dispatch_rpc(
            &mut sess,
            "abyssalMgr",
            None,
            "AbyssalEntranceGateActivation",
            &[PyRep::Integer(trace_ball_id)],
            &kw,
            None,
        )
        .await
        .expect("AbyssalEntranceGateActivation");
    assert!(
        dict_get(&enter_res, "pocketID").and_then(PyRep::as_i64).unwrap_or(0) > 0,
        "AbyssalEntranceGateActivation must return pocketID"
    );

    let now = ctx.now_unix();
    assert!(
        !ctx.crimewatch.write().unwrap().get_or_create(char_id).is_suspect(now),
        "T6 Abyssal filament MUST NOT set suspect flag on entry in 0.7 high-sec"
    );

    ctx.advance_time_seconds(120);
    let exit_now = ctx.now_unix();
    let evacuated = evacuate_abyssal_pockets_for_downtime(&ctx);
    assert_eq!(evacuated, 1);
    assert!(
        ctx.crimewatch.write().unwrap().get_or_create(char_id).is_suspect(exit_now),
        "T6 Abyssal filament MUST set suspect flag on exit from 0.7 high-sec"
    );
}

#[tokio::test]
async fn test_b23_war_interference_and_command_burst_filtering() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let corp_a: i64 = 98_230_201;
    let corp_b: i64 = 98_230_202;
    let corp_c: i64 = 98_230_203;

    let pilot_a: i64 = 95_230_201;
    let ship_a: i64 = 105_230_201;
    let corpmate_a: i64 = 95_230_202;
    let ship_mate: i64 = 105_230_202;
    let neutral_logi: i64 = 95_230_203;
    let ship_logi: i64 = 105_230_203;

    let mut sess_a = setup_pilot_in_space(&ctx, 952_411, pilot_a, corp_a, ship_a, 621, AMARR_SYS, DVec3::ZERO).await;
    let mut sess_mate = setup_pilot_in_space(&ctx, 952_412, corpmate_a, corp_a, ship_mate, 621, AMARR_SYS, DVec3::new(500.0, 0.0, 0.0)).await;
    let mut sess_logi = setup_pilot_in_space(&ctx, 952_413, neutral_logi, corp_c, ship_logi, 621, AMARR_SYS, DVec3::new(1000.0, 0.0, 0.0)).await;

    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|s| {
        s.wars.insert(
            990_001,
            WarRecord {
                war_id: 990_001,
                aggressor_corp_id: corp_a,
                defender_corp_id: corp_b,
                mutual: true,
                started_unix: now.saturating_sub(100_000),
                active: true,
            },
        );
    });

    // Corpmate assisting war participant is legal
    evaluate_and_record_remote_assistance(&ctx, corpmate_a, ship_mate, AMARR_SYS, ship_a)
        .expect("corpmate assistance is legal");
    assert!(!ctx.crimewatch.write().unwrap().get_or_create(corpmate_a).is_criminal(now));

    // Negative: Neutral third party assisting an IDLE war member (no PvP timer) -> no flag
    set_char_safety_level(&ctx, neutral_logi, SafetyLevel::Green);
    evaluate_and_record_remote_assistance(&ctx, neutral_logi, ship_logi, AMARR_SYS, ship_a)
        .expect("assisting idle war member with no PvP timer is legal even on Green safety");
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        let st = cw.get_or_create(neutral_logi);
        assert!(!st.is_criminal(now));
        assert!(!st.is_suspect(now));
    }

    // Activate PvP timer on pilot_a (war engagement)
    ctx.crimewatch.write().unwrap().get_or_create(pilot_a).pvp_timer_until_unix = now + 900;

    // Neutral third party assisting war participant with active PvP timer in high-sec triggers Criminal + CONCORD + notification
    set_char_safety_level(&ctx, neutral_logi, SafetyLevel::Red);
    let _ = ctx.drain_notifications_for_char(neutral_logi);
    evaluate_and_record_remote_assistance(&ctx, neutral_logi, ship_logi, AMARR_SYS, ship_a)
        .expect("Red safety allows war interference");
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        let st = cw.get_or_create(neutral_logi);
        assert!(st.is_criminal(now));
        assert!(st.pending_concord_arrival.is_some());
    }
    let notes = ctx.drain_notifications_for_char(neutral_logi);
    assert!(notes.iter().any(|n| n.event == "OnCriminalTimerUpdate"));

    // Low-sec war interference triggers Suspect (not Criminal)
    let logi_low: i64 = 95_230_204;
    let ship_logi_low: i64 = 105_230_204;
    let _ = setup_pilot_in_space(&ctx, 952_414, logi_low, corp_c, ship_logi_low, 621, TAMA_SYS, DVec3::ZERO).await;
    set_char_safety_level(&ctx, logi_low, SafetyLevel::Red);
    evaluate_and_record_remote_assistance(&ctx, logi_low, ship_logi_low, TAMA_SYS, ship_a)
        .expect("low-sec war interference");
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        let st = cw.get_or_create(logi_low);
        assert!(st.is_suspect(now));
        assert!(!st.is_criminal(now));
    }

    // Command burst in high-sec: corpmate receives burst, neutral booster excludes war-engaged pilot
    let kw = HashMap::new();
    let create_fleet_res = ctx.dispatch_rpc(&mut sess_a, "fleetMgr", None, "CreateFleet", &[], &kw, None).await.expect("CreateFleet");
    let fleet_id = sess_a.fleet_id.expect("fleet_id");
    assert!(
        create_fleet_res.as_i64() == Some(fleet_id)
            || dict_get(&create_fleet_res, "fleetID").and_then(PyRep::as_i64) == Some(fleet_id)
    );
    let invite_mate_res = ctx.dispatch_rpc(&mut sess_a, "fleetObjectHandler", None, "Invite", &[PyRep::Integer(corpmate_a), PyRep::Integer(0), PyRep::Integer(0), PyRep::Integer(0)], &kw, None).await.expect("Invite mate");
    assert_eq!(dict_get(&invite_mate_res, "invitedCharacterID").and_then(PyRep::as_i64), Some(corpmate_a));
    let accept_mate_res = ctx.dispatch_rpc(&mut sess_mate, "fleetMgr", None, "AcceptInvite", &[PyRep::Integer(fleet_id)], &kw, None).await.expect("AcceptInvite mate");
    assert_eq!(dict_get(&accept_mate_res, "fleetID").and_then(PyRep::as_i64), Some(fleet_id));
    let invite_logi_res = ctx.dispatch_rpc(&mut sess_a, "fleetObjectHandler", None, "Invite", &[PyRep::Integer(neutral_logi), PyRep::Integer(0), PyRep::Integer(0), PyRep::Integer(0)], &kw, None).await.expect("Invite logi");
    assert_eq!(dict_get(&invite_logi_res, "invitedCharacterID").and_then(PyRep::as_i64), Some(neutral_logi));
    let accept_logi_res = ctx.dispatch_rpc(&mut sess_logi, "fleetMgr", None, "AcceptInvite", &[PyRep::Integer(fleet_id)], &kw, None).await.expect("AcceptInvite logi");
    assert_eq!(dict_get(&accept_logi_res, "fleetID").and_then(PyRep::as_i64), Some(fleet_id));

    let (burst_mod_tid, burst_charge_tid) = ctx
        .sde
        .types
        .iter()
        .find_map(|(&tid, t)| {
            if t.group_id != 1770 || t.name.contains(" II") || t.name.contains("Presidential") || t.name.contains("Expedition") || t.name.contains("Mining Foreman") {
                return None;
            }
            let cg = t.default_attributes.get(&604).copied()? as u32;
            let c_tid = ctx.sde.types.iter().find_map(|(&ctid, ct)| (ct.group_id == cg).then_some(ctid))?;
            Some((tid, c_tid))
        })
        .expect("Tech I Command Burst module and charge in SDE");
    let burst_mod_id: i64 = 700_201;
    let burst_charge_id: i64 = 700_202;
    ctx.db.with_mut_snapshot(|s| {
        if let Some(sh) = s.items.get_mut(&ship_a) {
            sh.type_id = 37480;
        }
        s.items.insert(burst_mod_id, item_rec(burst_mod_id, burst_mod_tid, pilot_a, ship_a, InventoryFlag::HiSlot0, 1, true));
        s.items.insert(burst_charge_id, item_rec(burst_charge_id, burst_charge_tid, pilot_a, ship_a, InventoryFlag::HiSlot0, 10, false));
        s.module_online_states.insert(burst_mod_id, true);
        eve_testkit::legal_fixture::ensure_legal_active_ship_skills_in_snap(s, &ctx.sde, pilot_a);
    });
    ctx.invalidate_ship_fitting(ship_a);
    let sys_h = ctx.systems.get_or_spawn(AMARR_SYS);
    let fit_a = ctx.get_or_rebuild_ship_fitting(pilot_a, ship_a).expect("fit_a");
    let mod_type = ctx.sde.types.get(&burst_mod_tid).expect("burst_mod_tid");
    let mod_state = eve_dogma::DogmaItemState::from_sde(burst_mod_id, burst_mod_tid, &ctx.sde);
    let burst_res = activate_command_burst(&ctx, &sys_h, pilot_a, ship_a, AMARR_SYS, burst_mod_id, mod_type, &mod_state, Some(burst_charge_tid), &fit_a)
        .await
        .expect("corpmate burst");
    let affected: Vec<i64> = match dict_get(&burst_res, "affectedMemberIDs") {
        Some(PyRep::List(l)) => l.iter().filter_map(|v| v.as_i64()).collect(),
        _ => Vec::new(),
    };
    assert!(affected.contains(&corpmate_a), "corpmate in same war must receive command burst");
    assert!(!affected.contains(&neutral_logi), "neutral pilot who is criminal must be excluded");
    assert!(
        ctx.crimewatch.read().unwrap().states.get(&pilot_a).is_some_and(|s| s.weapon_timer_until_unix > ctx.now_unix()),
        "Command burst must apply mandatory 60s Weapons Timer"
    );

    // Clear neutral_logi's criminal flag so only war-interference exclusion is tested
    ctx.crimewatch.write().unwrap().states.remove(&neutral_logi);
    let burst_mod_id2: i64 = 700_203;
    let burst_charge_id2: i64 = 700_204;
    ctx.db.with_mut_snapshot(|s| {
        if let Some(sh) = s.items.get_mut(&ship_logi) {
            sh.type_id = 37480;
        }
        s.items.insert(burst_mod_id2, item_rec(burst_mod_id2, burst_mod_tid, neutral_logi, ship_logi, InventoryFlag::HiSlot0, 1, true));
        s.items.insert(burst_charge_id2, item_rec(burst_charge_id2, burst_charge_tid, neutral_logi, ship_logi, InventoryFlag::HiSlot0, 10, false));
        s.module_online_states.insert(burst_mod_id2, true);
        eve_testkit::legal_fixture::ensure_legal_active_ship_skills_in_snap(
            s,
            &ctx.sde,
            neutral_logi,
        );
    });
    ctx.invalidate_ship_fitting(ship_logi);
    let fit_logi = ctx.get_or_rebuild_ship_fitting(neutral_logi, ship_logi).expect("fit_logi");
    let mod_state2 = eve_dogma::DogmaItemState::from_sde(burst_mod_id2, burst_mod_tid, &ctx.sde);
    let burst_res2 = activate_command_burst(&ctx, &sys_h, neutral_logi, ship_logi, AMARR_SYS, burst_mod_id2, mod_type, &mod_state2, Some(burst_charge_tid), &fit_logi)
        .await
        .expect("neutral burst");
    let affected2: Vec<i64> = match dict_get(&burst_res2, "affectedMemberIDs") {
        Some(PyRep::List(l)) => l.iter().filter_map(|v| v.as_i64()).collect(),
        _ => Vec::new(),
    };
    assert!(!affected2.contains(&pilot_a), "war-engaged pilot must be excluded from neutral booster's command burst in high-sec");
}

#[tokio::test]
async fn test_b23_le_interference_concord_and_jump_into_highsec_concord() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let p1: i64 = 95_230_301;
    let s1: i64 = 105_230_301;
    let p2: i64 = 95_230_302;
    let s2: i64 = 105_230_302;
    let logi: i64 = 95_230_303;
    let s_logi: i64 = 105_230_303;

    let mut sess1 = setup_pilot_in_space(&ctx, 952_421, p1, 98_230_301, s1, 621, AMARR_SYS, DVec3::ZERO).await;
    let mut sess2 = setup_pilot_in_space(&ctx, 952_422, p2, 98_230_302, s2, 621, AMARR_SYS, DVec3::new(500.0, 0.0, 0.0)).await;
    let _ = setup_pilot_in_space(&ctx, 952_423, logi, 98_230_303, s_logi, 621, AMARR_SYS, DVec3::new(1000.0, 0.0, 0.0)).await;

    let kw = HashMap::new();
    let duel_res = ctx.dispatch_rpc(&mut sess1, "crimewatch", None, "StartDuelChallenge", &[PyRep::Integer(p2)], &kw, None).await.expect("StartDuelChallenge");
    assert_eq!(dict_get(&duel_res, "targetID").and_then(PyRep::as_i64), Some(p2));
    let duel_accept_res = ctx.dispatch_rpc(&mut sess2, "crimewatch", None, "RespondToDuelChallenge", &[PyRep::Integer(p1), PyRep::Bool(true)], &kw, None).await.expect("RespondToDuelChallenge");
    assert_eq!(dict_get(&duel_accept_res, "challengerID").and_then(PyRep::as_i64), Some(p1));
    evaluate_and_record_pvp_aggression(&ctx, p1, s1, AMARR_SYS, s2, false).expect("duel legal");

    set_char_safety_level(&ctx, logi, SafetyLevel::Red);
    let _ = ctx.drain_notifications_for_char(logi);
    evaluate_and_record_remote_assistance(&ctx, logi, s_logi, AMARR_SYS, s1).expect("LE interference");
    let now = ctx.now_unix();
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        let st = cw.get_or_create(logi);
        assert!(st.is_criminal(now));
        assert!(st.pending_concord_arrival.is_some(), "LE interference in high-sec must schedule CONCORD");
    }
    let notes = ctx.drain_notifications_for_char(logi);
    assert!(notes.iter().any(|n| n.event == "OnCriminalTimerUpdate"), "LE interference must emit timer notifications");

    // Stargate jump from low-sec into high-sec with active criminal timer schedules CONCORD
    let (gate_id, from_sys, to_sys, to_sec) = ctx
        .sde
        .jumps
        .iter()
        .find_map(|(&gid, j)| {
            let f_sec = ctx.sde.solar_systems.get(&j.from_solar_system_id)?.security_status;
            let t_sec = ctx.sde.solar_systems.get(&j.to_solar_system_id)?.security_status;
            (f_sec > 0.0 && f_sec < 0.45 && t_sec >= 0.45).then_some((gid, j.from_solar_system_id, j.to_solar_system_id, t_sec))
        })
        .expect("low-sec to high-sec stargate in SDE");

    let jumper: i64 = 95_230_304;
    let jumper_ship: i64 = 105_230_304;
    let gate_pos = ctx.sde.jumps[&gate_id].position;
    let mut j_sess = setup_pilot_in_space(&ctx, 952_424, jumper, 98_230_304, jumper_ship, 621, from_sys, gate_pos).await;
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        let st = cw.get_or_create(jumper);
        st.criminal_flag_until_unix = now + 900;
        st.pending_concord_arrival = None;
    }
    eve_server::services::space_destiny::clear_session_change_timer(&ctx, jumper);
    let beyonce = ctx.bind_object(&mut j_sess, "beyonce", from_sys as i64).expect("bind beyonce");
    ctx.dispatch_rpc(&mut j_sess, "beyonce", Some(beyonce), "CmdStargateJump", &[PyRep::Integer(gate_id as i64)], &kw, None)
        .await
        .expect("CmdStargateJump into high-sec");

    let mut cw = ctx.crimewatch.write().unwrap();
    let st = cw.get_or_create(jumper);
    let (arr_sys, arr_unix, arr_ship, _) = st.pending_concord_arrival.expect("CONCORD scheduled on jump into high-sec");
    assert_eq!(arr_sys, to_sys);
    assert_eq!(arr_ship, jumper_ship);
    let expected_delay = concord_delay_for_security(to_sec).ceil() as u64;
    assert!(arr_unix >= now + expected_delay && arr_unix <= now + expected_delay + 2);
}

#[tokio::test]
async fn test_b23_skinr_plex_pricing_and_sec_office_tag_remediation() {
    use crate::quasar_progression_complete::quasar_rpc;
    use eve_db::{IskCents, TrainedSkillRecord};
    use eve_server::quasar_gateway::STATUS_OK;

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid: u32 = 95_230_401;
    let corp_id: u32 = 98_230_401;
    let mut sess = crate::common::station_pilot_session(
        &ctx,
        952_430,
        cid as i64,
        Some(corp_id as i64),
        60_003_760,
        false,
    );
    crate::common::assert_it_legal_fixture(&ctx, "b23_skinr_plex sess", &sess, false, 0);
    ctx.db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&(cid as i64)) {
            ch.plex_balance = 100;
            ch.balance = IskCents::from_isk(50_000_000);
        }
    });

    // 1. R-B23-01: SKINR InitiateRequest rejects empty payload and debits whole PLEX (25 PLEX for Tier 1, not 2,500)
    let empty_rsp = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest",
        Vec::new(),
    )
    .await;
    assert_eq!(empty_rsp.status_code, 400, "Empty InitiateRequest must be rejected");

    use eve_proto::quasar::{encode_bytes_field, encode_string_field, encode_varint_field};
    let mut layout = Vec::new();
    let mut r_tid = Vec::new();
    encode_varint_field(1, 587, &mut r_tid);
    encode_bytes_field(2, &r_tid, &mut layout);
    encode_varint_field(3, 1, &mut layout);
    let mut init_req = Vec::new();
    encode_string_field(1, "B23 Test SKIN", &mut init_req);
    encode_string_field(2, "B23 Line", &mut init_req);
    encode_bytes_field(3, &layout, &mut init_req);
    encode_varint_field(5, 1, &mut init_req);

    let plex_before = ctx.db.with_snapshot(|s| s.unified_plex_balance(cid as i64));
    let init_rsp = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest",
        init_req.clone(),
    )
    .await;
    assert_eq!(init_rsp.status_code, STATUS_OK);
    let plex_after = ctx.db.with_snapshot(|s| s.unified_plex_balance(cid as i64));
    assert_eq!(plex_after, plex_before - 25, "Tier 1 SKINR sequencing must debit 25 whole PLEX");

    // Sequencing PLEX cost is not skill-discounted (Ship_SKINR.md:54), remaining constant at 25 PLEX
    ctx.db.with_mut_snapshot(|s| {
        let sk = s.skills.entry(cid as i64).or_default();
        sk.insert(
            81044,
            TrainedSkillRecord { type_id: 81044, level: 5, skill_points: 256_000.0 },
        );
        sk.insert(
            81366,
            TrainedSkillRecord { type_id: 81366, level: 1, skill_points: 1_000.0 },
        );
    });
    let init_rsp2 = quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest",
        init_req,
    )
    .await;
    assert_eq!(init_rsp2.status_code, STATUS_OK);
    let plex_after2 = ctx.db.with_snapshot(|s| s.unified_plex_balance(cid as i64));
    assert_eq!(plex_after2, plex_before - 50, "Tier 1 SKINR sequencing must debit 25 whole PLEX again");

    // 2. R-B23-04: ApplyTagsForSecStatus rejects High-Sec Jita & qty <= 0, accepts SDE 33141 at Security Office, charges ISK, records journal, crosses 0.0, and preserves excess tags
    let kw = HashMap::new();
    let jita_err = ctx
        .dispatch_rpc(&mut sess, "crimewatch", None, "ApplyTagsForSecStatus", &[PyRep::Real(0.4), PyRep::Dict(vec![(PyRep::Integer(33141), PyRep::Integer(1))])], &kw, None)
        .await
        .expect_err("High-Sec Jita must be rejected for Security Office tag turn-in");
    assert_eq!(jita_err.code, "SecurityOfficeRequired");

    let sec_office_station = ctx
        .sde
        .stations
        .iter()
        .find_map(|(&sid, st)| {
            let sec = ctx.sde.solar_systems.get(&st.solar_system_id)?.security_status;
            ((0.0 < sec && sec < 0.45)
                && eve_server::services::station_structure::npc_station_offers_service(&ctx.sde, sid, 27))
            .then_some(sid)
        })
        .expect("Low-sec station with CONCORD/DED Security Office service (27) in SDE");
    ctx.db.with_mut_snapshot(|s| {
        eve_testkit::legal_fixture::ensure_legal_test_pilot_in_snap(
            s,
            &ctx.sde,
            &eve_testkit::legal_fixture::LegalTestPilotSpec {
                char_id: cid as i64,
                corporation_id: Some(corp_id as i64),
                location: eve_testkit::legal_fixture::PilotLocationSpec::Station {
                    station_id: sec_office_station,
                    solar_system_id: None,
                },
                ..Default::default()
            },
        );
    });
    sess = crate::common::session_for_character(&ctx, sess.session_id, cid as i64);
    crate::common::assert_it_legal_fixture(&ctx, "b23_skinr_plex sec_office_pre", &sess, false, 0);
    let zero_err = ctx
        .dispatch_rpc(&mut sess, "crimewatch", None, "ApplyTagsForSecStatus", &[PyRep::Real(0.4), PyRep::Dict(vec![(PyRep::Integer(33141), PyRep::Integer(0))])], &kw, None)
        .await
        .expect_err("Zero quantity must be rejected");
    assert_eq!(zero_err.code, "InvalidQuantity");

    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let uid = sess.user_id.unwrap();
    ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&(cid as i64)).unwrap();
        ch.user_id = uid;
        ch.security_status = -0.1;
        ch.balance = eve_db::IskCents::from_isk(25_000_000);
        s.items.insert(700_998, item_rec(700_998, 33141, cid as i64, sec_office_station, InventoryFlag::Hangar, 1, false));
        s.items.insert(700_999, item_rec(700_999, 33141, cid as i64, sec_office_station, InventoryFlag::Hangar, 2, false));
    });
    let select_res = ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(cid as i64)], &kw, None).await.unwrap();
    assert_eq!(dict_get(&select_res, "characterID").and_then(PyRep::as_i64), Some(cid as i64));
    sess = crate::common::session_for_character(&ctx, sess.session_id, cid as i64);
    crate::common::assert_it_legal_fixture(&ctx, "b23_skinr_plex selected", &sess, false, 0);
    let low_err = ctx
        .dispatch_rpc(&mut sess, "crimewatch", None, "ApplyTagsForSecStatus", &[PyRep::Real(-0.5), PyRep::Dict(vec![(PyRep::Integer(33141), PyRep::Integer(1))])], &kw, None)
        .await
        .expect_err("targetSecStatus <= cur_sec must be rejected");
    assert_eq!(low_err.code, "InvalidTargetSecurityStatus");
    let _ = ctx.drain_notifications_for_char(cid as i64);
    ctx.dispatch_rpc(&mut sess, "crimewatch", None, "ApplyTagsForSecStatus", &[PyRep::Real(0.4), PyRep::Dict(vec![(PyRep::Integer(33141), PyRep::Integer(3))])], &kw, None)
        .await
        .expect("ApplyTagsForSecStatus with SDE Clone Soldier Negotiator Tag (33141)");

    let notifs = ctx.drain_notifications_for_char(cid as i64);
    let item_change = notifs
        .iter()
        .find(|n| n.event == "OnItemChange")
        .expect("3-arg V24 OnItemChange");
    assert_eq!(
        item_change.args.len(),
        3,
        "OnItemChange must have 3 positional args (row, change_dict, None)"
    );
    assert_eq!(
        item_change.args[2],
        PyRep::None,
        "OnItemChange third arg (location) must be None"
    );
    assert_eq!(item_change.args[0].dict_get("itemID").and_then(PyRep::as_i64), Some(700_998));
    assert_eq!(item_change.args[0].dict_get("locationID").and_then(PyRep::as_i64), Some(6));
    let PyRep::Dict(ref change_entries) = item_change.args[1] else {
        panic!("OnItemChange second arg must be change_dict");
    };
    assert!(
        change_entries.iter().any(|(k, v)| k.as_i64() == Some(3) && v.as_i64() == Some(sec_office_station)),
        "change_dict must record old ixLocationID (3) == sec_office_station"
    );

    ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&(cid as i64)];
        assert!((ch.security_status - 0.0).abs() < 1e-6, "Clone Soldier tags cap security status at 0.0, got {}", ch.security_status);
        assert_eq!(ch.balance, eve_db::IskCents::from_isk(15_000_000), "Must debit 10M ISK for 1 tag");
        assert_eq!(s.items.get(&700_999).map(|i| i.quantity), Some(2), "Must preserve 2 excess tags");
        assert!(
            s.wallet_journal.iter().any(|e| e.character_id == (cid as i64) && e.entry_type == "SecurityTagProcessing"),
            "Must record SecurityTagProcessing wallet journal entry"
        );
    });
}


}
