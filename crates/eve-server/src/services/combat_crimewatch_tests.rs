//! Unit and mutation-killing tests for `combat_crimewatch`.

use super::*;
use crate::services::combat_crimewatch::combat_fighters::combat_fighters_tests::{
    make_fighter_ctx_and_session, make_fighter_item, make_fighter_type,
};
use eve_db::{
    InventoryFlag, InventoryItemRecord, IskCents, PersistedWarMeta, PersistedWarNegotiation,
    WarRecord,
};
use eve_destiny::{Ball, CombatState, MovementMode};
use eve_proto::PyRep;
use glam::DVec3;
use std::collections::HashMap;

#[test]
fn crimewatch_state_timers_safety_levels_and_disapproval_flags() {
    let mut snap = eve_db::WorldStateSnapshot::default();
    let now = 1_700_000_000_u64;

    assert!(!has_limited_engagement_in_snap(&snap, 101, 202, now));
    assert!(!is_in_any_limited_engagement_in_snap(&snap, 101, now));
    add_limited_engagement_in_snap(&mut snap, 101, 202, now);
    assert!(has_limited_engagement_in_snap(&snap, 101, 202, now));
    assert!(has_limited_engagement_in_snap(&snap, 101, 202, now + 299));
    assert!(!has_limited_engagement_in_snap(&snap, 101, 202, now + 300));
    assert!(is_in_any_limited_engagement_in_snap(&snap, 101, now + 299));
    assert!(!is_in_any_limited_engagement_in_snap(&snap, 101, now + 300));

    let (ctx, _session, char_id, _ship_id, _sys_id) = make_fighter_ctx_and_session();
    assert!(!is_npc_timer_active(&ctx, char_id, now));
    assert_eq!(npc_timer_until(&ctx, char_id), None);
    trigger_npc_timer(&ctx, char_id, now);
    assert_eq!(npc_timer_until(&ctx, char_id), Some(now + 300));
    assert!(is_npc_timer_active(&ctx, char_id, now + 299));
    assert!(!is_npc_timer_active(&ctx, char_id, now + 300));
    assert_eq!(char_drone_settings(&ctx, char_id), DroneBehaviorSettings::default());
    set_char_drone_settings(
        &ctx,
        char_id,
        DroneBehaviorSettings {
            aggressive: true,
            focus_fire: false,
        },
    );
    assert_eq!(
        char_drone_settings(&ctx, char_id),
        DroneBehaviorSettings {
            aggressive: true,
            focus_fire: false,
        }
    );

    assert!(!is_disapproval_flag_active(&ctx, char_id, now));
    assert_eq!(char_disapproval_flag_until(&ctx, char_id), None);
    set_char_disapproval_flag(&ctx, char_id, now + 180);
    assert_eq!(char_disapproval_flag_until(&ctx, char_id), Some(now + 180));
    assert!(is_disapproval_flag_active(&ctx, char_id, now + 179));
    assert!(!is_disapproval_flag_active(&ctx, char_id, now + 180));

    assert_eq!(SafetyLevel::from_persisted_i32(0), SafetyLevel::Red);
    assert_eq!(SafetyLevel::from_persisted_i32(1), SafetyLevel::Yellow);
    assert_eq!(SafetyLevel::from_persisted_i32(2), SafetyLevel::Green);
    assert_eq!(SafetyLevel::from_persisted_i32(99), SafetyLevel::Green);
}

#[test]
fn probe_scan_signal_strength_and_extract_id_collection_variants() {
    let weak = compute_probe_scan_signal_strength(10.0, 20.0, 8.0);
    let mid = compute_probe_scan_signal_strength(40.0, 40.0, 1.0);
    let strong = compute_probe_scan_signal_strength(80.0, 200.0, 0.25);
    assert!(weak > 0.0 && weak < mid);
    assert!((mid - 0.25).abs() < 1e-6);
    assert!((strong - 1.0).abs() < 1e-6);

    assert!(extract_id_collection(None).is_empty());
    assert_eq!(
        extract_id_collection(Some(&PyRep::List(vec![
            PyRep::Integer(11),
            PyRep::String("skip".into()),
            PyRep::Integer(22),
        ]))),
        vec![11, 22]
    );
    let obj_ex = PyRep::ObjectEx {
        header: Box::new(PyRep::Tuple(vec![
            PyRep::String("builtin.set".into()),
            PyRep::Tuple(vec![PyRep::List(vec![PyRep::Integer(33), PyRep::Integer(44)])]),
        ])),
        list: vec![PyRep::Integer(55)],
        dict: Vec::new(),
        is_type_2: false,
    };
    assert_eq!(extract_id_collection(Some(&obj_ex)), vec![55, 33, 44]);
}

#[tokio::test]
async fn signature_radius_mwd_bloom_and_passive_shield_recharge_mechanics() {
    let (mut ctx, _session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let mut sde = (*ctx.sde).clone();
    // Ship with base signature radius 100.0 (attr 552)
    sde.types.insert(
        23_915,
        make_fighter_type(23_915, 26, 6, 10_000.0, vec![(552, 100.0)]),
    );
    // MWD module (group 46, attr 554 = 500% signature radius bloom)
    sde.types.insert(
        5_973,
        make_fighter_type(5_973, 46, 7, 10.0, vec![(554, 500.0)]),
    );
    ctx.sde = std::sync::Arc::new(sde);

    let mwd_id = 700_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            mwd_id,
            make_fighter_item(mwd_id, 5_973, char_id, ship_id, InventoryFlag::MedSlot0, 1),
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: 23_915,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 1.0,
                mass: 10_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 0.0,
                max_shield_hp: 1_000.0,
                armor_hp: 800.0,
                max_armor_hp: 1_000.0,
                structure_hp: 900.0,
                max_structure_hp: 1_000.0,
                signature_radius: 40.0,
                ..CombatState::default()
            },
        )
        .await
        .unwrap();

    let sig_inactive = evaluate_effective_signature_radius(&ctx, char_id, ship_id, sys_id).await;
    assert!((sig_inactive - 100.0).abs() < 1e-6);

    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.insert(mwd_id);
    });
    let sig_active = evaluate_effective_signature_radius(&ctx, char_id, ship_id, sys_id).await;
    assert!((sig_active - 600.0).abs() < 1e-6);
    let cs = sys_handle.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!((cs.signature_radius - 600.0).abs() < 1e-6);

    let rate_25 = passive_shield_recharge_rate_hps(250.0, 1_000.0, 100.0);
    let rate_90 = passive_shield_recharge_rate_hps(900.0, 1_000.0, 100.0);
    assert!(rate_25 > rate_90 && rate_25 > 0.0);

    let (after_zero, delta_zero) =
        step_passive_shield_recharge(&ctx, sys_id, Some(char_id), ship_id, 100.0, 5.0)
            .await
            .expect("recharge from 0 shield");
    assert!(after_zero > 0.0 && delta_zero > 0.0);
}

#[test]
fn legal_war_or_suspect_target_outlaw_fw_mutual_and_ally_rules() {
    let (ctx, _session, att_id, _ship_id, _sys_id) = make_fighter_ctx_and_session();
    let vic_id = 90_000_002_i64;
    let now = 1_750_000_000_u64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut vic = snap.characters.get(&att_id).cloned().unwrap();
        vic.character_id = vic_id;
        vic.corporation_id = 2_000_001;
        vic.alliance_id = None;
        vic.security_status = -5.0;
        snap.characters.insert(vic_id, vic);
        if let Some(att) = snap.characters.get_mut(&att_id) {
            att.corporation_id = 1_000_001;
            att.alliance_id = None;
            att.security_status = 0.0;
        }
    });

    // 1. Outlaw security status <= -4.95 is legal
    ctx.db.with_snapshot(|snap| {
        assert!(is_legal_war_or_suspect_target(snap, att_id, vic_id, now));
    });

    // 2. Non-outlaw without war or FW is illegal
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&vic_id).unwrap().security_status = 0.0;
    });
    ctx.db.with_snapshot(|snap| {
        assert!(!is_legal_war_or_suspect_target(snap, att_id, vic_id, now));
    });

    // 3. Opposing FW militia is legal
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&att_id).unwrap().war_faction_id = Some(500_001);
        snap.characters.get_mut(&vic_id).unwrap().war_faction_id = Some(500_004);
    });
    ctx.db.with_snapshot(|snap| {
        assert!(is_legal_war_or_suspect_target(snap, att_id, vic_id, now));
    });
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&att_id).unwrap().war_faction_id = None;
        snap.characters.get_mut(&vic_id).unwrap().war_faction_id = None;
    });

    // 4. Non-mutual war during 24h warmup is not legal yet; after 86400s is legal
    ctx.db.with_mut_snapshot(|snap| {
        snap.wars.insert(
            10,
            WarRecord {
                war_id: 10,
                aggressor_corp_id: 1_000_001,
                defender_corp_id: 2_000_001,
                mutual: false,
                active: true,
                started_unix: now,
            },
        );
    });
    ctx.db.with_snapshot(|snap| {
        assert!(!is_legal_war_or_suspect_target(
            snap,
            att_id,
            vic_id,
            now + 86_399
        ));
        assert!(is_legal_war_or_suspect_target(
            snap,
            att_id,
            vic_id,
            now + 86_400
        ));
    });

    // 5. War finished in war_state makes it no longer legal; Accepted ally is legal
    ctx.db.with_mut_snapshot(|snap| {
        snap.wars.get_mut(&10).unwrap().mutual = true;
        snap.wars.get_mut(&10).unwrap().defender_corp_id = 3_000_001;
        snap.war_state.negotiations.push(PersistedWarNegotiation {
            id: 1,
            war_id: 10,
            kind: eve_db::PersistedNegKind::Ally,
            from_corp: 2_000_001,
            isk: IskCents::ZERO,
            message: String::new(),
            status: eve_db::PersistedNegStatus::Accepted,
            effective_unix: Some(now + 100),
            expires_unix: None,
        });
    });
    ctx.db.with_snapshot(|snap| {
        assert!(!is_legal_war_or_suspect_target(snap, att_id, vic_id, now + 50));
        assert!(is_legal_war_or_suspect_target(snap, att_id, vic_id, now + 100));
    });
    ctx.db.with_mut_snapshot(|snap| {
        snap.war_state.wars.insert(
            10,
            PersistedWarMeta {
                finish_at_unix: Some(now + 200),
                ..PersistedWarMeta::default()
            },
        );
    });
    ctx.db.with_snapshot(|snap| {
        assert!(!is_legal_war_or_suspect_target(snap, att_id, vic_id, now + 200));
    });
}

#[tokio::test]
async fn bounties_kill_rights_gm_actions_and_dynamic_bounty_rpc() {
    let (ctx, mut session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let victim_id = 90_000_002_i64;
    let victim_ship_id = 200_000_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut vic = snap.characters.get(&char_id).cloned().unwrap();
        vic.character_id = victim_id;
        vic.corporation_id = 2_000_002;
        vic.active_ship_id = victim_ship_id;
        vic.solar_system_id = sys_id;
        vic.station_id = None;
        vic.structure_id = None;
        snap.characters.insert(victim_id, vic);
        if let Some(att) = snap.characters.get_mut(&char_id) {
            att.station_id = None;
            att.structure_id = None;
        }
    });

    // Non-GM rejected from gm_admin_bounty_action
    assert!(gm_admin_bounty_action(&ctx, &session, "set", victim_id, 1_000_000.0).is_err());

    session.role = eve_machonet::service_roles::ROLE_GMH;
    assert!(gm_admin_bounty_action(&ctx, &session, "set", victim_id, -1.0).is_err());
    let set_amt = gm_admin_bounty_action(&ctx, &session, "set", victim_id, 500_000.0).unwrap();
    assert!((set_amt - 500_000.0).abs() < 1e-6);

    // Create kill right and query handle_get_bounties_and_kill_rights
    create_kill_right(&ctx, 501, char_id, victim_id, 250_000.0);
    let bk = handle_get_bounties_and_kill_rights(
        &ctx,
        &session,
        &[
            PyRep::List(vec![PyRep::Integer(victim_id)]),
            PyRep::List(vec![PyRep::Integer(victim_id)]),
        ],
    )
    .unwrap();
    if let PyRep::Tuple(parts) = bk {
        assert_eq!(parts.len(), 2);
        assert!(matches!(&parts[0], PyRep::List(v) if v.len() == 1));
        assert!(matches!(&parts[1], PyRep::List(v) if v.len() == 1));
    } else {
        panic!("expected tuple");
    }

    // Claim player bounty on kill (caps at 20% of ship insurance reference value)
    assert_eq!(claim_player_bounty_on_kill(&ctx, char_id, char_id, 23_915), 0.0);
    let claimed = claim_player_bounty_on_kill(&ctx, char_id, victim_id, 23_915);
    assert!((claimed - 100_000.0).abs() < 1e-2);

    // Reimburse remaining 400k across contributor(s) with pro-rata scaling
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .bounty_contributions
            .insert(victim_id, vec![(char_id, 500_000.0)]);
    });
    let reimbursed = gm_admin_bounty_action(&ctx, &session, "reimburse", victim_id, 0.0).unwrap();
    assert!((reimbursed - 400_000.0).abs() < 1e-2);
    assert_eq!(
        gm_admin_bounty_action(&ctx, &session, "clear", 0, 0.0).unwrap(),
        0.0
    );

    // Live kill right preconditions: on-grid vs off-grid vs docked
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (id, pos) in [(ship_id, DVec3::ZERO), (victim_ship_id, DVec3::new(1_000.0, 0.0, 0.0))] {
        sys_handle
            .spawn_ball_with_combat(
                Ball {
                    id,
                    type_id: 23_915,
                    position: pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 200.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                CombatState::default(),
            )
            .await
            .unwrap();
    }
    ctx.db.with_snapshot(|snap| {
        assert!(validate_kill_right_live_preconditions(&ctx, snap, 501, char_id, victim_id).is_ok());
    });
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().station_id = Some(60_003_760);
    });
    ctx.db.with_snapshot(|snap| {
        assert!(validate_kill_right_live_preconditions(&ctx, snap, 501, char_id, victim_id).is_err());
    });

    // emit_combat_log_and_damage_state & update_crimewatch_engagement_timers & dynamicBountyMgr RPC
    emit_combat_log_and_damage_state(
        &ctx,
        char_id,
        Some(victim_id),
        ship_id,
        victim_ship_id,
        2_905,
        150.0,
        true,
        0.8,
        1.0,
        1.0,
        Some(sys_id),
    );
    update_crimewatch_engagement_timers(&ctx, char_id, victim_id);

    let dbs_res = dispatch_combat_rpc(
        &ctx,
        &mut session,
        "dynamicBountyMgr",
        "GetOutputForClientSolarSystem",
        &[],
        &HashMap::new(),
    )
    .await
    .unwrap();
    assert!(matches!(dbs_res, PyRep::Tuple(ref t) if t.len() == 2));
}

#[tokio::test]
async fn schedule_highsec_criminal_concord_if_needed_covers_exemptions_and_system_switch() {
    let ctx = ServerContext::new();
    let now_unix = ctx.now_unix();
    let highsec_sys = 30_000_142_u32; // Jita (1.0 -> 6s delay)
    let second_highsec_sys = 30_000_144_u32; // Perimeter
    let lowsec_sys = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.security_status > 0.0 && s.security_status < 0.45 && s.solar_system_id < 31_000_000)
        .map(|s| s.solar_system_id)
        .expect("lowsec system");

    let char_id = 975_001_i64;
    let frigate_id = 975_002_i64;
    let pod_id = 975_003_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("char");
        ch.character_id = char_id;
        ch.active_ship_id = frigate_id;
        snap.characters.insert(char_id, ch);
        for (iid, tid) in [(frigate_id, 587_u32), (pod_id, 670_u32)] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: highsec_sys as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    dynamic_attributes: HashMap::new(),
                    source_mutaplasmid_id: None,
                    insured_payout_isk: 0.0,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                },
            );
        }
    });

    {
        let mut cw = ctx.crimewatch.write().unwrap();
        cw.get_or_create(char_id).criminal_flag_until_unix = now_unix + 900;
    }

    // 1. Low-sec does not schedule CONCORD
    schedule_highsec_criminal_concord_if_needed(&ctx, char_id, frigate_id, lowsec_sys, now_unix);
    assert!(ctx.crimewatch.read().unwrap().states[&char_id].pending_concord_arrival.is_none());

    // 2. Capsule (type 670) does not schedule CONCORD even in high-sec
    schedule_highsec_criminal_concord_if_needed(&ctx, char_id, pod_id, highsec_sys, now_unix);
    assert!(ctx.crimewatch.read().unwrap().states[&char_id].pending_concord_arrival.is_none());

    // 3. Frigate in high-sec schedules CONCORD for highsec_sys
    schedule_highsec_criminal_concord_if_needed(&ctx, char_id, frigate_id, highsec_sys, now_unix);
    let sched = ctx.crimewatch.read().unwrap().states[&char_id]
        .pending_concord_arrival
        .expect("CONCORD scheduled in high-sec");
    assert_eq!(sched.0, highsec_sys);
    assert_eq!(sched.2, frigate_id);

    // 4. Transitioning to another high-sec system updates pending_concord_arrival to the new system
    schedule_highsec_criminal_concord_if_needed(&ctx, char_id, frigate_id, second_highsec_sys, now_unix);
    let sched2 = ctx.crimewatch.read().unwrap().states[&char_id]
        .pending_concord_arrival
        .expect("CONCORD rescheduled in second high-sec");
    assert_eq!(sched2.0, second_highsec_sys);
}

#[test]
fn legal_war_or_suspect_target_honors_ally_expiry_and_alliance_allies() {
    use eve_db::{AllianceRecord, CorporationRecord, PersistedNegKind};

    let (ctx, _session, att_id, _ship_id, _sys_id) = make_fighter_ctx_and_session();
    let corp_ally_char = 90_000_202_i64;
    let alliance_ally_char = 90_000_203_i64;
    let agg_corp = 98_200_001_i64;
    let def_corp = 98_200_002_i64;
    let corp_ally = 98_200_003_i64;
    let ext_alliance = 99_200_004_i64;
    let ext_member_corp = 98_200_004_i64;
    let war_id = 700_200_001_i64;
    let now = 1_750_000_000_u64;
    let eff = now + 100;
    let exp = now + 500;

    ctx.db.with_mut_snapshot(|snap| {
        let base = snap.characters.get(&att_id).cloned().expect("base char");
        if let Some(att) = snap.characters.get_mut(&att_id) {
            att.corporation_id = agg_corp;
            att.alliance_id = None;
            att.security_status = 0.0;
            att.war_faction_id = None;
        }
        for (cid, corp_id) in [
            (corp_ally_char, corp_ally),
            (alliance_ally_char, ext_member_corp),
        ] {
            let mut ch = base.clone();
            ch.character_id = cid;
            ch.corporation_id = corp_id;
            ch.alliance_id = None;
            ch.security_status = 0.0;
            ch.war_faction_id = None;
            snap.characters.insert(cid, ch);
        }
        for (cid, alliance_opt) in [
            (agg_corp, None),
            (def_corp, None),
            (corp_ally, None),
            (ext_member_corp, Some(ext_alliance)),
        ] {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = cid;
            corp.alliance_id = alliance_opt;
            snap.corporations.insert(cid, corp);
        }
        snap.alliances.insert(
            ext_alliance,
            AllianceRecord {
                alliance_id: ext_alliance,
                name: "Ally Alliance".into(),
                short_name: "ALYA".into(),
                executor_corp_id: ext_member_corp,
                member_corp_ids: [ext_member_corp].into_iter().collect(),
            },
        );
        snap.wars.insert(
            war_id,
            WarRecord {
                war_id,
                aggressor_corp_id: agg_corp,
                defender_corp_id: def_corp,
                mutual: true,
                active: true,
                started_unix: now,
            },
        );
        snap.war_state.negotiations.push(PersistedWarNegotiation {
            id: 11,
            war_id,
            kind: PersistedNegKind::Ally,
            from_corp: corp_ally,
            isk: IskCents::ZERO,
            message: String::new(),
            status: eve_db::PersistedNegStatus::Accepted,
            effective_unix: Some(eff),
            expires_unix: Some(exp),
        });
        snap.war_state.negotiations.push(PersistedWarNegotiation {
            id: 12,
            war_id,
            kind: PersistedNegKind::Ally,
            from_corp: ext_alliance,
            isk: IskCents::ZERO,
            message: String::new(),
            status: eve_db::PersistedNegStatus::Accepted,
            effective_unix: Some(eff),
            expires_unix: Some(exp),
        });
    });

    ctx.db.with_snapshot(|snap| {
        assert!(!is_legal_war_or_suspect_target(snap, att_id, corp_ally_char, eff - 1));
        assert!(!is_legal_war_or_suspect_target(snap, corp_ally_char, att_id, eff - 1));
        assert!(!is_legal_war_or_suspect_target(snap, att_id, alliance_ally_char, eff - 1));
        assert!(!is_legal_war_or_suspect_target(snap, alliance_ally_char, att_id, eff - 1));

        for ts in [eff, exp - 1] {
            assert!(is_legal_war_or_suspect_target(snap, att_id, corp_ally_char, ts));
            assert!(is_legal_war_or_suspect_target(snap, corp_ally_char, att_id, ts));
            assert!(is_legal_war_or_suspect_target(snap, att_id, alliance_ally_char, ts));
            assert!(is_legal_war_or_suspect_target(snap, alliance_ally_char, att_id, ts));
        }

        for ts in [exp, exp + 60] {
            assert!(!is_legal_war_or_suspect_target(snap, att_id, corp_ally_char, ts));
            assert!(!is_legal_war_or_suspect_target(snap, corp_ally_char, att_id, ts));
            assert!(!is_legal_war_or_suspect_target(snap, att_id, alliance_ally_char, ts));
            assert!(!is_legal_war_or_suspect_target(snap, alliance_ally_char, att_id, ts));
        }
    });
}

#[test]
fn npc_runtime_mutations_and_sync_preserve_db_owned_crimewatch_fields_no_clobber() {
    let (ctx, _session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let other_id = char_id + 1;

    let sample_dkm = eve_db::DetailedKillmail {
        kill_id: 88_801,
        kill_time_unix: 1_700_000_000,
        solar_system_id: sys_id,
        victim_character_id: char_id,
        victim_corporation_id: 1_000_009,
        victim_alliance_id: None,
        victim_ship_type_id: 587,
        victim_damage_taken: 500.0,
        victim_position: [0.0, 0.0, 0.0],
        attackers: vec![],
        dropped_items: vec![],
        destroyed_items: vec![],
        total_value_isk: 123_456.0,
        killmail_hash: "no-clobber-hash".into(),
    };

    ctx.db.with_mut_snapshot(|snap| {
        set_char_safety_level_in_snap(snap, char_id, SafetyLevel::Red);
        set_char_safety_level_in_snap(snap, other_id, SafetyLevel::Yellow);
        let cw = snap.combat_crimewatch_state.as_inner_mut();
        cw.drone_settings.insert(char_id, (false, true));
        cw.corp_aggression_settings.insert(98_000_001, true);
        cw.npc_timers.insert(char_id, 1_900_000_500);
        cw.disapproval_flags.insert(char_id, 1_900_000_400);
        cw.sec_status_transactions.insert(
            char_id,
            vec![SecStatusTransaction {
                timestamp_unix: 1_900_000_050,
                old_sec: 1.0,
                new_sec: 0.85,
                delta: -0.15,
                reason: "Illegal Ship Aggression".into(),
                solar_system_id: sys_id,
                event_type_id: 379,
                other_owner_id: Some(other_id),
                other_type_id: None,
            }],
        );
        cw.crimewatch_timer_states
            .insert(char_id, (101, 201, 401, 300, 500));
        cw.crimewatch_timer_triggered_at
            .insert(char_id, [1_900_000_001, 1_900_000_002, 1_900_000_003, 0, 0]);
        cw.npc_sec_gain_intervals
            .insert((char_id, 5), (1_900_000_100, 250_000.0));
        cw.limited_engagements
            .insert(char_id, HashMap::from([(other_id, 1_900_000_300)]));
        cw.duel_challenges
            .insert((char_id, other_id), 1_900_000_060);
        cw.player_bounty_pool.insert(char_id, 4_200_000.0);
        cw.bounty_contributions
            .insert(char_id, vec![(other_id, 4_200_000.0)]);
        cw.bounty_hunter_claimed.insert(other_id, 850_000.0);
        cw.kill_right_expires_unix.insert(77_701, 1_900_000_000);
        cw.kill_right_restricted_to.insert(77_701, 98_000_001);
        cw.detailed_killmails.insert(88_801, sample_dkm.clone());
        cw.modified_system_securities.insert(sys_id, 0.45);
        cw.ess_reserve_unlocked_until.insert(sys_id, 1_700_009_000);
        cw.ess_reserve_bank_thefts
            .insert(sys_id, vec![(char_id, 250_000.0, 1_700_008_000)]);
        cw.ess_main_bank_thefts
            .insert(sys_id, vec![(other_id, 500_000.0, 1_700_008_500)]);
        cw.pending_bounty_ticks.insert((sys_id, char_id), 350_000.0);
        cw.bounty_tick_next_flush_unix
            .insert((sys_id, char_id), 1_700_009_200);
        cw.pending_bounty_tick_started_unix
            .insert((sys_id, char_id), 1_700_008_000);
        cw.aggression_assist_log.insert(
            ship_id,
            vec![AssistLogEntry {
                attacker_char_id: other_id,
                corporation_id: 98_000_002,
                alliance_id: None,
                ship_type_id: 587,
                weapon_type_id: 486,
                damage_done: 225.0,
                is_ewar: true,
                last_action_unix: 1_700_008_100,
            }],
        );
        cw.clone_soldier_cooldown_until
            .insert(sys_id, 1_800_000_999);
        cw.bounty_credited_balls.insert(700_888);
        cw.ci_sentry_deployed_systems.insert(sys_id);
        cw.container_lifetimes.insert(
            900_111,
            ContainerLifetimeEntry {
                item_id: 900_111,
                solar_system_id: sys_id,
                type_id: 23,
                owner_id: char_id,
                created_unix: 1_700_008_200,
                lifetime_secs: 3_600,
                is_abandoned: false,
            },
        );
        cw.authorized_shipping_storage.insert((900_222, char_id));
        cw.record_destroyed_item_id(1_897_080_999);
    });

    // Mutate runtime fields via `SystemRegistry` NPC runtime and `sync_runtime_to_db`; none may clobber DB-owned fields.
    ctx.systems
        .mutate_npc_runtime_for_system_sync(sys_id, move |part| {
            part.npc_scrambled_ships.insert(ship_id);
        });
    crate::services::drone_test_helpers::seed_active_drone(
        &ctx,
        DroneSpaceState {
            ball_id: 77_001,
            drone_item_id: 77_001,
            type_id: 2454,
            group_id: 100,
            owner_char_id: char_id,
            original_owner_char_id: char_id,
            parent_ship_id: ship_id,
            solar_system_id: sys_id,
            target_id: None,
            activity_state: 0,
            assist_char_id: None,
            guard_char_id: None,
            is_abandoned: false,
            is_sentry: false,
            bandwidth_used: 5.0,
            max_velocity: 1_000.0,
            optimal_range: 5_000.0,
            damage_vector: DamageVector::default(),
            shield_repair_amount: 0.0,
            armor_repair_amount: 0.0,
            hull_repair_amount: 0.0,
            web_speed_factor: 0.0,
            neut_amount: 0.0,
            ecm_strength: 0.0,
            tp_sig_bonus_pct: 0.0,
        },
    );
    ctx.systems
        .mutate_npc_runtime_for_system_sync(sys_id, move |part| {
            part.behavior_debugging_active.insert(char_id);
        });
    ctx.sync_runtime_to_db();

    ctx.db.with_snapshot(|snap| {
        let cw = &snap.combat_crimewatch_state;
        assert_eq!(cw.drone_settings.get(&char_id), Some(&(false, true)));
        assert_eq!(cw.corp_aggression_settings.get(&98_000_001), Some(&true));
        assert_eq!(cw.npc_timers.get(&char_id), Some(&1_900_000_500));
        assert_eq!(
            cw.crimewatch_timer_states.get(&char_id),
            Some(&(101, 201, 401, 300, 500))
        );
        assert_eq!(
            cw.crimewatch_timer_triggered_at.get(&char_id),
            Some(&[1_900_000_001, 1_900_000_002, 1_900_000_003, 0, 0])
        );
        assert_eq!(
            cw.npc_sec_gain_intervals.get(&(char_id, 5)),
            Some(&(1_900_000_100, 250_000.0))
        );
        assert_eq!(
            cw.limited_engagements
                .get(&char_id)
                .and_then(|m| m.get(&other_id)),
            Some(&1_900_000_300)
        );
        assert_eq!(
            cw.duel_challenges.get(&(char_id, other_id)),
            Some(&1_900_000_060)
        );
        assert_eq!(cw.player_bounty_pool.get(&char_id), Some(&4_200_000.0));
        assert_eq!(
            cw.bounty_contributions.get(&char_id),
            Some(&vec![(other_id, 4_200_000.0)])
        );
        assert_eq!(cw.bounty_hunter_claimed.get(&other_id), Some(&850_000.0));
        assert_eq!(cw.kill_right_expires_unix.get(&77_701), Some(&1_900_000_000));
        assert_eq!(cw.kill_right_restricted_to.get(&77_701), Some(&98_000_001));
        assert_eq!(cw.detailed_killmails.get(&88_801), Some(&sample_dkm));
        assert_eq!(cw.modified_system_securities.get(&sys_id), Some(&0.45));
        assert_eq!(
            cw.ess_reserve_unlocked_until.get(&sys_id),
            Some(&1_700_009_000)
        );
        assert_eq!(
            cw.ess_reserve_bank_thefts.get(&sys_id),
            Some(&vec![(char_id, 250_000.0, 1_700_008_000)])
        );
        assert_eq!(
            cw.ess_main_bank_thefts.get(&sys_id),
            Some(&vec![(other_id, 500_000.0, 1_700_008_500)])
        );
        assert_eq!(
            cw.pending_bounty_ticks.get(&(sys_id, char_id)),
            Some(&350_000.0)
        );
        assert_eq!(
            cw.bounty_tick_next_flush_unix.get(&(sys_id, char_id)),
            Some(&1_700_009_200)
        );
        assert_eq!(
            cw.pending_bounty_tick_started_unix.get(&(sys_id, char_id)),
            Some(&1_700_008_000)
        );
        assert!(cw.is_recently_destroyed_item_id(1_897_080_999));

        assert_eq!(cw.safety_levels.get(&char_id), Some(&(SafetyLevel::Red as i32)));
        assert_eq!(char_safety_level_in_snap(snap, char_id), Some(SafetyLevel::Red));
        assert_eq!(char_safety_level_in_snap(snap, other_id), Some(SafetyLevel::Yellow));
        assert_eq!(cw.disapproval_flags.get(&char_id), Some(&1_900_000_400));
        assert_eq!(cw.sec_status_transactions.get(&char_id).map(Vec::len), Some(1));
        assert_eq!(cw.aggression_assist_log.get(&ship_id).map(Vec::len), Some(1));
        assert_eq!(
            cw.clone_soldier_cooldown_until.get(&sys_id),
            Some(&1_800_000_999)
        );
        assert!(cw.bounty_credited_balls.contains(&700_888));
        assert!(cw.ci_sentry_deployed_systems.contains(&sys_id));
        assert_eq!(
            cw.container_lifetimes.get(&900_111).map(|e| e.lifetime_secs),
            Some(3_600)
        );
        assert!(cw.authorized_shipping_storage.contains(&(900_222, char_id)));
    });
    assert!(crate::services::drone_test_helpers::has_active_drone(&ctx, 77_001));
    assert!(ctx
        .systems
        .read_npc_runtime_for_system_with(sys_id, |part| {
            part.behavior_debugging_active.contains(&char_id)
        }));
}

#[test]
fn combat_runtime_omits_deleted_structs_and_limited_engagement_helpers_work() {
    let cw_src = include_str!("combat_crimewatch.rs");
    let deleted_combat_runtime = concat!("struct CombatRuntime", "State");
    let deleted_extended_payload = concat!("struct PersistedCombatExtended", "Payload");
    for absent in [deleted_combat_runtime, deleted_extended_payload] {
        assert!(
            !cw_src.contains(absent),
            "combat_crimewatch.rs must not define `{absent}` (#1541 N1)"
        );
    }
    let npc_store_src = include_str!("npc_runtime_store.rs");
    for forbidden in [
        "limited_engagements",
        "duel_challenges",
        "has_limited_engagement_with",
        "add_limited_engagement",
        "is_in_any_limited_engagement",
        "drone_settings",
        "corp_aggression_settings",
        "npc_timers",
        "crimewatch_timer_states",
        "crimewatch_timer_triggered_at",
        "npc_sec_gain_intervals",
        "sec_status_transactions",
        "disapproval_flags",
        "aggression_assist_log",
        "clone_soldier_cooldown_until",
        "bounty_credited_balls",
        "ci_sentry_deployed_systems",
        "container_lifetimes",
        "authorized_shipping_storage",
        "self_destruct_countdowns",
        "self_destruct_generations",
        "self_destruct_sim_remaining_secs",
    ] {
        assert!(
            !npc_store_src.contains(forbidden),
            "npc_runtime_store.rs must not contain `{forbidden}` (#1541)"
        );
    }

    let (ctx, _session, char_a, _ship_id, _sys_id) = make_fighter_ctx_and_session();
    let char_b = char_a + 1;
    let char_c = char_a + 2;
    let now = 1_750_000_000_u64;

    assert!(!has_limited_engagement_with(&ctx, char_a, char_b, now));
    assert!(!is_in_any_limited_engagement(&ctx, char_a, now));
    assert!(!ensure_mutual_limited_engagement_if(&ctx, char_a, char_b, false, now));

    add_limited_engagement(&ctx, char_a, char_b, now);
    assert!(has_limited_engagement_with(&ctx, char_a, char_b, now + 299));
    assert!(!has_limited_engagement_with(&ctx, char_b, char_a, now + 299));
    assert!(is_in_any_limited_engagement(&ctx, char_a, now + 299));
    assert!(!is_in_any_limited_engagement(&ctx, char_a, now + 300));

    assert!(ensure_mutual_limited_engagement_if(
        &ctx,
        char_a,
        char_b,
        false,
        now + 50
    ));
    assert!(has_limited_engagement_with(&ctx, char_a, char_b, now + 349));
    assert!(has_limited_engagement_with(&ctx, char_b, char_a, now + 349));

    // Unshared engagement inspection between char_c (helper) and char_b (beneficiary)
    ctx.db.with_snapshot(|snap| {
        assert!(has_unshared_limited_engagement_in_snap(
            snap,
            char_c,
            char_b,
            now + 50
        ));
        assert_eq!(
            unshared_limited_engagement_partners_in_snap(snap, char_c, char_b, now + 50),
            vec![char_a]
        );
    });
    add_limited_engagement(&ctx, char_c, char_a, now + 50);
    ctx.db.with_snapshot(|snap| {
        assert!(!has_unshared_limited_engagement_in_snap(
            snap,
            char_c,
            char_b,
            now + 50
        ));
        assert!(unshared_limited_engagement_partners_in_snap(snap, char_c, char_b, now + 50).is_empty());
    });
}

#[tokio::test]
async fn snapshot_and_former_memory_sec_status_writers_both_visible_in_get_security_status_transactions_without_flush() {
    let (ctx, mut session, char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();
    let victim_id = char_id + 1;
    let kw = HashMap::new();
    let t0 = 1_750_000_000_u64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.security_status = 0.0;
        }
        if let Some(vch) = snap.characters.get_mut(&victim_id) {
            vch.security_status = 0.0;
        }
        // Former snapshot writer (ESS/ballpark bounty split).
        crate::services::pve_ess_reserve_banks::credit_ballpark_npc_bounty_with_ess_split(
            &ctx.sde,
            snap,
            sys_id,
            char_id,
            250_000.0,
            250_000.0,
            1.0,
            17_641,
            t0,
        );
    });

    // Former memory writer (illegal PvP security status loss), with NO flush or rehydrate in between.
    apply_illegal_pvp_sec_status_loss(&ctx, char_id, victim_id, sys_id, 1.0, false, t0 + 10);

    let rep = dispatch_combat_rpc(
        &ctx,
        &mut session,
        "crimewatch",
        "GetSecurityStatusTransactions",
        &[],
        &kw,
    )
    .await
    .unwrap();
    let PyRep::Rowset { columns, rows } = rep else {
        panic!("expected Rowset from GetSecurityStatusTransactions");
    };
    assert_eq!(columns[1], "eventTypeID");
    assert_eq!(
        rows.len(),
        2,
        "both former snapshot writer and former memory writer entries must appear without flush or rehydrate"
    );
    assert_eq!(rows[0][1].as_i64(), Some(378));
    assert_eq!(rows[0][2].as_i64(), Some(sys_id as i64));
    assert!(rows[0][3].as_f64().is_some_and(|d| d > 0.0));
    assert_eq!(rows[0][6].as_i64(), Some(17_641));

    assert_eq!(rows[1][1].as_i64(), Some(379));
    assert_eq!(rows[1][2].as_i64(), Some(sys_id as i64));
    assert!(rows[1][3].as_f64().is_some_and(|d| d < 0.0));
    assert_eq!(rows[1][5].as_i64(), Some(victim_id));

    let expected_final_sec = ctx.db.with_snapshot(|s| s.characters[&char_id].security_status);
    assert_eq!(rows[1][4].as_f64(), Some(expected_final_sec));
}

#[test]
fn t4_npc_facade_mutations_perform_zero_world_db_transactions() {
    let (ctx, _session, _char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();
    let commits_0 = ctx.db.tx_commit_count();

    let ent = crate::services::combat_crimewatch::combat_npc_ai::combat_npc_ai_tests::make_test_npc_entity(
        984_001,
        17_641,
        sys_id,
        "Pirate",
    );
    insert_extended_npc(&ctx, sys_id, ent.clone());
    assert!(mutate_extended_npc(&ctx, sys_id, ent.ball_id, |e| e.bounty_isk = 5_000.0).is_some());
    commit_extended_npc_ai_step(
        &ctx,
        sys_id,
        &[],
        std::iter::once((ent.ball_id, ent.clone())),
    );
    apply_extended_npc_updates_in_system(
        &ctx.systems,
        sys_id,
        [ent.clone()],
        &[],
    );
    assert!(remove_extended_npc(&ctx, sys_id, ent.ball_id).is_some());

    assert_eq!(
        ctx.db.tx_commit_count(),
        commits_0,
        "extended NPC store mutations must never commit a WorldRepository snapshot transaction"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RustTokKind {
    Ident,
    Punct(u8),
    StrOrChar,
    Lifetime,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct RustTok {
    kind: RustTokKind,
    start: usize,
    end: usize,
}

impl RustTok {
    fn text<'a>(self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }
}

fn next_char_at(src: &str, idx: usize) -> Option<(char, usize)> {
    src[idx..].chars().next().map(|ch| (ch, idx + ch.len_utf8()))
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn try_scan_raw_str(src: &str, pos: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let prefix_len = if bytes.get(pos) == Some(&b'r') {
        1
    } else if bytes[pos..].starts_with(b"br") || bytes[pos..].starts_with(b"cr") {
        2
    } else {
        return None;
    };
    let mut k = pos + prefix_len;
    let mut hashes = 0usize;
    while bytes.get(k) == Some(&b'#') {
        hashes += 1;
        k += 1;
    }
    if bytes.get(k) != Some(&b'"') {
        return None;
    }
    let mut j = k + 1;
    while let Some((_, next)) = next_char_at(src, j) {
        if bytes[j] == b'"' {
            let after_quote = j + 1;
            if bytes
                .get(after_quote..after_quote + hashes)
                .is_some_and(|slice| slice.iter().all(|&b| b == b'#'))
            {
                return Some(after_quote + hashes);
            }
        }
        j = next;
    }
    Some(src.len())
}

fn try_scan_quoted_str(src: &str, pos: usize, allow_prefix: bool) -> Option<usize> {
    let bytes = src.as_bytes();
    let quote_pos = if bytes.get(pos) == Some(&b'"') {
        pos
    } else if allow_prefix && (bytes[pos..].starts_with(b"b\"") || bytes[pos..].starts_with(b"c\"")) {
        pos + 1
    } else {
        return None;
    };
    let mut j = quote_pos + 1;
    while let Some((ch, next)) = next_char_at(src, j) {
        if ch == '\\' {
            if let Some((_, after_esc)) = next_char_at(src, next) {
                j = after_esc;
            } else {
                return Some(src.len());
            }
        } else if ch == '"' {
            return Some(next);
        } else {
            j = next;
        }
    }
    Some(src.len())
}

fn try_scan_char_literal(src: &str, pos: usize, allow_byte_prefix: bool) -> Option<usize> {
    let bytes = src.as_bytes();
    let quote_pos = if bytes.get(pos) == Some(&b'\'') {
        pos
    } else if allow_byte_prefix && bytes[pos..].starts_with(b"b'") {
        pos + 1
    } else {
        return None;
    };
    let inner = quote_pos + 1;
    let (first, after_first) = next_char_at(src, inner)?;
    if first == '\\' {
        let (_, mut k) = next_char_at(src, after_first)?;
        for _ in 0..16 {
            let (ch, next) = next_char_at(src, k)?;
            if ch == '\'' {
                return Some(next);
            }
            if ch == '\n' || ch == '\r' {
                return None;
            }
            k = next;
        }
        None
    } else if first != '\n'
        && first != '\r'
        && first != '\''
        && bytes.get(after_first) == Some(&b'\'')
    {
        Some(after_first + 1)
    } else {
        None
    }
}

fn tokenize_rust(src: &str) -> Vec<RustTok> {
    let bytes = src.as_bytes();
    let mut toks = Vec::new();
    let mut pos = 0usize;
    let mut prev_was_ident = false;

    while let Some((ch, next)) = next_char_at(src, pos) {
        if ch.is_whitespace() {
            pos = next;
            prev_was_ident = false;
            continue;
        }
        if bytes[pos..].starts_with(b"//") {
            pos = match src[pos..].find('\n') {
                Some(rel) => pos + rel + 1,
                None => src.len(),
            };
            prev_was_ident = false;
            continue;
        }
        if bytes[pos..].starts_with(b"/*") {
            let mut depth = 1usize;
            let mut j = pos + 2;
            while depth > 0 && j < bytes.len() {
                if bytes[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if bytes[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                } else if let Some((_, nj)) = next_char_at(src, j) {
                    j = nj;
                } else {
                    break;
                }
            }
            pos = j;
            prev_was_ident = false;
            continue;
        }
        if !prev_was_ident {
            if let Some(end) = try_scan_raw_str(src, pos) {
                toks.push(RustTok {
                    kind: RustTokKind::StrOrChar,
                    start: pos,
                    end,
                });
                pos = end;
                prev_was_ident = false;
                continue;
            }
        }
        if let Some(end) = try_scan_quoted_str(src, pos, !prev_was_ident) {
            toks.push(RustTok {
                kind: RustTokKind::StrOrChar,
                start: pos,
                end,
            });
            pos = end;
            prev_was_ident = false;
            continue;
        }
        if let Some(end) = try_scan_char_literal(src, pos, !prev_was_ident) {
            toks.push(RustTok {
                kind: RustTokKind::StrOrChar,
                start: pos,
                end,
            });
            pos = end;
            prev_was_ident = false;
            continue;
        }
        if ch == '\'' {
            if let Some((ic, mut j)) = next_char_at(src, next) {
                if is_ident_start(ic) {
                    while let Some((cc, nj)) = next_char_at(src, j) {
                        if is_ident_continue(cc) {
                            j = nj;
                        } else {
                            break;
                        }
                    }
                    toks.push(RustTok {
                        kind: RustTokKind::Lifetime,
                        start: pos,
                        end: j,
                    });
                    pos = j;
                    prev_was_ident = false;
                    continue;
                }
            }
        }
        if !prev_was_ident && bytes[pos..].starts_with(b"r#") {
            if let Some((ic, mut j)) = next_char_at(src, pos + 2) {
                if is_ident_start(ic) {
                    while let Some((cc, nj)) = next_char_at(src, j) {
                        if is_ident_continue(cc) {
                            j = nj;
                        } else {
                            break;
                        }
                    }
                    toks.push(RustTok {
                        kind: RustTokKind::Ident,
                        start: pos,
                        end: j,
                    });
                    pos = j;
                    prev_was_ident = true;
                    continue;
                }
            }
        }
        if is_ident_start(ch) {
            let mut j = next;
            while let Some((cc, nj)) = next_char_at(src, j) {
                if is_ident_continue(cc) {
                    j = nj;
                } else {
                    break;
                }
            }
            toks.push(RustTok {
                kind: RustTokKind::Ident,
                start: pos,
                end: j,
            });
            pos = j;
            prev_was_ident = true;
            continue;
        }
        if ch.is_ascii_digit() {
            let mut j = next;
            while let Some((cc, nj)) = next_char_at(src, j) {
                if cc == '_' || cc.is_alphanumeric() {
                    j = nj;
                } else {
                    break;
                }
            }
            toks.push(RustTok {
                kind: RustTokKind::Other,
                start: pos,
                end: j,
            });
            pos = j;
            prev_was_ident = true;
            continue;
        }
        if bytes[pos].is_ascii_punctuation() {
            toks.push(RustTok {
                kind: RustTokKind::Punct(bytes[pos]),
                start: pos,
                end: pos + 1,
            });
            pos += 1;
            prev_was_ident = false;
            continue;
        }
        toks.push(RustTok {
            kind: RustTokKind::Other,
            start: pos,
            end: next,
        });
        pos = next;
        prev_was_ident = false;
    }
    toks
}

fn is_punct(tok: Option<&RustTok>, ch: u8) -> bool {
    matches!(tok, Some(RustTok { kind: RustTokKind::Punct(b), .. }) if *b == ch)
}

fn is_ident(src: &str, tok: Option<&RustTok>, name: &str) -> bool {
    matches!(tok, Some(t) if t.kind == RustTokKind::Ident && t.text(src) == name)
}

fn match_outer_attr(src: &str, toks: &[RustTok], start: usize) -> Option<(usize, bool)> {
    if !is_punct(toks.get(start), b'#') || !is_punct(toks.get(start + 1), b'[') {
        return None;
    }
    let mut depth = 1usize;
    let mut idx = start + 2;
    let mut norm = String::new();
    while idx < toks.len() {
        let tok = toks[idx];
        if tok.kind == RustTokKind::Punct(b'[') {
            depth += 1;
        } else if tok.kind == RustTokKind::Punct(b']') {
            depth -= 1;
            if depth == 0 {
                let is_test_cfg = matches!(
                    norm.as_str(),
                    "cfg(test)"
                        | "cfg(any(test,feature=\"testkit\"))"
                        | "cfg(any(test,feature=\"testkit\",))"
                        | "cfg(any(feature=\"testkit\",test))"
                        | "cfg(any(feature=\"testkit\",test,))"
                );
                return Some((idx + 1, is_test_cfg));
            }
        }
        norm.push_str(tok.text(src));
        idx += 1;
    }
    None
}

fn skip_balanced_delim(toks: &[RustTok], open_idx: usize, open: u8, close: u8) -> usize {
    if !is_punct(toks.get(open_idx), open) {
        return open_idx;
    }
    let mut depth = 1usize;
    let mut idx = open_idx + 1;
    while idx < toks.len() && depth > 0 {
        if is_punct(toks.get(idx), open) {
            depth += 1;
        } else if is_punct(toks.get(idx), close) {
            depth -= 1;
        }
        idx += 1;
    }
    idx
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConstructKind {
    SemiItem,
    DeclItem,
    IfStmt,
    BraceItem,
    MacroCall,
    MemberOrStmt,
}

fn classify_annotated_construct(src: &str, toks: &[RustTok], start: usize) -> (ConstructKind, usize) {
    let mut k = start;
    if matches!(toks.get(k), Some(t) if t.kind == RustTokKind::Lifetime)
        && is_punct(toks.get(k + 1), b':')
        && !is_punct(toks.get(k + 2), b':')
    {
        k += 2;
    }

    let mut saw_async_or_unsafe = false;
    let mut saw_extern = false;
    while k < toks.len() {
        if is_ident(src, toks.get(k), "pub") {
            k += 1;
            if is_punct(toks.get(k), b'(') {
                k = skip_balanced_delim(toks, k, b'(', b')');
            }
        } else if is_ident(src, toks.get(k), "default") {
            k += 1;
        } else if is_ident(src, toks.get(k), "async") || is_ident(src, toks.get(k), "unsafe") {
            saw_async_or_unsafe = true;
            k += 1;
        } else if is_ident(src, toks.get(k), "extern") {
            saw_extern = true;
            k += 1;
            if matches!(toks.get(k), Some(t) if t.kind == RustTokKind::StrOrChar) {
                k += 1;
            }
        } else if is_ident(src, toks.get(k), "const") {
            let mut la = k + 1;
            while la < toks.len() {
                if is_ident(src, toks.get(la), "unsafe") {
                    la += 1;
                } else if is_ident(src, toks.get(la), "extern") {
                    la += 1;
                    if matches!(toks.get(la), Some(t) if t.kind == RustTokKind::StrOrChar) {
                        la += 1;
                    }
                } else {
                    break;
                }
            }
            if is_ident(src, toks.get(la), "fn") {
                return (ConstructKind::DeclItem, la);
            }
            if is_punct(toks.get(la), b'{') {
                return (ConstructKind::BraceItem, la);
            }
            return (ConstructKind::SemiItem, k);
        } else {
            break;
        }
    }

    if is_ident(src, toks.get(k), "use")
        || is_ident(src, toks.get(k), "type")
        || is_ident(src, toks.get(k), "static")
        || is_ident(src, toks.get(k), "let")
        || (saw_extern && is_ident(src, toks.get(k), "crate"))
    {
        return (ConstructKind::SemiItem, k);
    }

    if is_ident(src, toks.get(k), "fn")
        || is_ident(src, toks.get(k), "struct")
        || is_ident(src, toks.get(k), "enum")
        || is_ident(src, toks.get(k), "union")
        || is_ident(src, toks.get(k), "trait")
        || is_ident(src, toks.get(k), "impl")
        || is_ident(src, toks.get(k), "mod")
        || is_ident(src, toks.get(k), "macro_rules")
        || ((saw_extern || saw_async_or_unsafe) && is_punct(toks.get(k), b'{'))
    {
        return (ConstructKind::DeclItem, k);
    }

    if is_ident(src, toks.get(k), "if") {
        return (ConstructKind::IfStmt, k);
    }

    if is_ident(src, toks.get(k), "for")
        || is_ident(src, toks.get(k), "while")
        || is_ident(src, toks.get(k), "loop")
        || is_ident(src, toks.get(k), "match")
        || is_punct(toks.get(k), b'{')
        || (saw_async_or_unsafe
            && is_ident(src, toks.get(k), "move")
            && is_punct(toks.get(k + 1), b'{'))
    {
        return (ConstructKind::BraceItem, k);
    }

    let mut m = k;
    if is_punct(toks.get(m), b':') && is_punct(toks.get(m + 1), b':') {
        m += 2;
    }
    let mut expecting_ident = true;
    while m < toks.len() {
        if expecting_ident && matches!(toks.get(m), Some(t) if t.kind == RustTokKind::Ident) {
            m += 1;
            expecting_ident = false;
        } else if !expecting_ident && is_punct(toks.get(m), b':') && is_punct(toks.get(m + 1), b':')
        {
            m += 2;
            expecting_ident = true;
        } else {
            break;
        }
    }
    if !expecting_ident
        && is_punct(toks.get(m), b'!')
        && (is_punct(toks.get(m + 1), b'(')
            || is_punct(toks.get(m + 1), b'[')
            || is_punct(toks.get(m + 1), b'{'))
    {
        return (ConstructKind::MacroCall, m + 1);
    }

    (ConstructKind::MemberOrStmt, k)
}

fn skip_annotated_construct(src: &str, toks: &[RustTok], start: usize) -> usize {
    let (construct_kind, k) = classify_annotated_construct(src, toks, start);
    if k >= toks.len() {
        return k;
    }
    match construct_kind {
        ConstructKind::SemiItem => {
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            let mut idx = k;
            while idx < toks.len() {
                if paren == 0 && bracket == 0 && brace == 0 {
                    if is_punct(toks.get(idx), b';') {
                        return idx + 1;
                    }
                    if is_punct(toks.get(idx), b')')
                        || is_punct(toks.get(idx), b']')
                        || is_punct(toks.get(idx), b'}')
                    {
                        return idx;
                    }
                }
                match toks[idx].kind {
                    RustTokKind::Punct(b'(') => paren += 1,
                    RustTokKind::Punct(b')') => paren = paren.saturating_sub(1),
                    RustTokKind::Punct(b'[') => bracket += 1,
                    RustTokKind::Punct(b']') => bracket = bracket.saturating_sub(1),
                    RustTokKind::Punct(b'{') => brace += 1,
                    RustTokKind::Punct(b'}') => brace = brace.saturating_sub(1),
                    _ => {}
                }
                idx += 1;
            }
            toks.len()
        }
        ConstructKind::DeclItem => {
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            let mut rel_angle = 0usize;
            let mut prev_punct: Option<u8> = None;
            let mut idx = k;
            while idx < toks.len() {
                let kind = toks[idx].kind;
                if paren == 0
                    && bracket == 0
                    && brace == 0
                    && rel_angle == 0
                    && kind == RustTokKind::Punct(b';')
                {
                    return idx + 1;
                }
                match kind {
                    RustTokKind::Punct(b'(') => paren += 1,
                    RustTokKind::Punct(b')') => {
                        if paren == 0 {
                            return idx;
                        }
                        paren -= 1;
                    }
                    RustTokKind::Punct(b'[') => bracket += 1,
                    RustTokKind::Punct(b']') => {
                        if bracket == 0 {
                            return idx;
                        }
                        bracket -= 1;
                    }
                    RustTokKind::Punct(b'{') => brace += 1,
                    RustTokKind::Punct(b'}') => {
                        if brace == 0 {
                            return idx;
                        }
                        brace -= 1;
                        if paren == 0 && bracket == 0 && brace == 0 && rel_angle == 0 {
                            return idx + 1;
                        }
                    }
                    RustTokKind::Punct(b'<')
                        if paren == 0
                            && bracket == 0
                            && brace == 0
                            && !is_punct(toks.get(idx + 1), b'=') =>
                    {
                        rel_angle += 1;
                    }
                    RustTokKind::Punct(b'>')
                        if paren == 0
                            && bracket == 0
                            && brace == 0
                            && rel_angle > 0
                            && prev_punct != Some(b'-')
                            && prev_punct != Some(b'=')
                            && !is_punct(toks.get(idx + 1), b'=') =>
                    {
                        rel_angle -= 1;
                    }
                    _ => {}
                }
                prev_punct = match kind {
                    RustTokKind::Punct(b) => Some(b),
                    _ => None,
                };
                idx += 1;
            }
            toks.len()
        }
        ConstructKind::IfStmt | ConstructKind::BraceItem => {
            let allow_else = construct_kind == ConstructKind::IfStmt;
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            let mut idx = k;
            while idx < toks.len() {
                match toks[idx].kind {
                    RustTokKind::Punct(b'(') => paren += 1,
                    RustTokKind::Punct(b')') => {
                        if paren == 0 {
                            return idx;
                        }
                        paren -= 1;
                    }
                    RustTokKind::Punct(b'[') => bracket += 1,
                    RustTokKind::Punct(b']') => {
                        if bracket == 0 {
                            return idx;
                        }
                        bracket -= 1;
                    }
                    RustTokKind::Punct(b'{') => brace += 1,
                    RustTokKind::Punct(b'}') => {
                        if brace == 0 {
                            return idx;
                        }
                        brace -= 1;
                        if paren == 0 && bracket == 0 && brace == 0 {
                            if allow_else && is_ident(src, toks.get(idx + 1), "else") {
                                idx += 2;
                                continue;
                            }
                            return idx + 1;
                        }
                    }
                    _ => {}
                }
                idx += 1;
            }
            toks.len()
        }
        ConstructKind::MacroCall => {
            let (open, close) = match toks[k].kind {
                RustTokKind::Punct(b'(') => (b'(', b')'),
                RustTokKind::Punct(b'[') => (b'[', b']'),
                RustTokKind::Punct(b'{') => (b'{', b'}'),
                _ => return k,
            };
            let after = skip_balanced_delim(toks, k, open, close);
            if is_punct(toks.get(after), b';') || (open == b'{' && is_punct(toks.get(after), b',')) {
                after + 1
            } else {
                after
            }
        }
        ConstructKind::MemberOrStmt => {
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            let mut rel_angle = 0usize;
            let mut saw_fat_arrow = false;
            let mut arm_block_depth = false;
            let mut prev_punct: Option<u8> = None;
            let mut prev_was_fat_arrow = false;
            let mut idx = k;
            while idx < toks.len() {
                let tok_kind = toks[idx].kind;
                if paren == 0 && bracket == 0 && brace == 0 {
                    if tok_kind == RustTokKind::Punct(b';') {
                        return idx + 1;
                    }
                    if tok_kind == RustTokKind::Punct(b',') && rel_angle == 0 {
                        return idx + 1;
                    }
                    if matches!(tok_kind, RustTokKind::Punct(b')' | b']' | b'}')) {
                        return idx;
                    }
                }
                let is_fat_arrow = prev_punct == Some(b'=') && tok_kind == RustTokKind::Punct(b'>');
                if is_fat_arrow && paren == 0 && bracket == 0 && brace == 0 {
                    saw_fat_arrow = true;
                    rel_angle = 0;
                }
                match tok_kind {
                    RustTokKind::Punct(b'(') => paren += 1,
                    RustTokKind::Punct(b')') => paren = paren.saturating_sub(1),
                    RustTokKind::Punct(b'[') => bracket += 1,
                    RustTokKind::Punct(b']') => bracket = bracket.saturating_sub(1),
                    RustTokKind::Punct(b'{') => {
                        if paren == 0 && bracket == 0 && brace == 0 && prev_was_fat_arrow {
                            arm_block_depth = true;
                        }
                        brace += 1;
                    }
                    RustTokKind::Punct(b'}') => {
                        if brace > 0 {
                            brace -= 1;
                            if arm_block_depth && paren == 0 && bracket == 0 && brace == 0 {
                                arm_block_depth = false;
                                if is_punct(toks.get(idx + 1), b',') {
                                    return idx + 2;
                                }
                                if !is_punct(toks.get(idx + 1), b'.')
                                    && !is_punct(toks.get(idx + 1), b'?')
                                    && !is_punct(toks.get(idx + 1), b';')
                                {
                                    return idx + 1;
                                }
                            }
                        }
                    }
                    RustTokKind::Punct(b'<')
                        if paren == 0
                            && bracket == 0
                            && brace == 0
                            && (!saw_fat_arrow || prev_punct == Some(b':'))
                            && !is_punct(toks.get(idx + 1), b'=') =>
                    {
                        rel_angle += 1;
                    }
                    RustTokKind::Punct(b'>')
                        if paren == 0
                            && bracket == 0
                            && brace == 0
                            && rel_angle > 0
                            && prev_punct != Some(b'-')
                            && prev_punct != Some(b'=')
                            && !is_punct(toks.get(idx + 1), b'=') =>
                    {
                        rel_angle -= 1;
                    }
                    _ => {}
                }
                prev_was_fat_arrow = is_fat_arrow;
                prev_punct = match tok_kind {
                    RustTokKind::Punct(b) => Some(b),
                    _ => None,
                };
                idx += 1;
            }
            toks.len()
        }
    }
}

fn extract_prod_rs_compact(src: &str) -> String {
    let toks = tokenize_rust(src);
    let mut out = String::with_capacity(src.len() / 2);
    let mut idx = 0usize;
    while idx < toks.len() {
        if let Some((first_end, mut is_test_cfg)) = match_outer_attr(src, &toks, idx) {
            let mut group_end = first_end;
            while let Some((next_end, next_is_test)) = match_outer_attr(src, &toks, group_end) {
                is_test_cfg |= next_is_test;
                group_end = next_end;
            }
            if is_test_cfg {
                idx = skip_annotated_construct(src, &toks, group_end);
                continue;
            }
            for tok in &toks[idx..group_end] {
                if tok.kind != RustTokKind::StrOrChar {
                    out.push_str(tok.text(src));
                }
            }
            idx = group_end;
            continue;
        }
        let tok = toks[idx];
        if tok.kind != RustTokKind::StrOrChar {
            out.push_str(tok.text(src));
        }
        idx += 1;
    }
    out
}

fn collect_prod_rs_compact_sources(extra_skip: &[&str]) -> Vec<(String, String)> {
    fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    let src_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src_root, &mut files);
    files.sort();
    assert!(!files.is_empty());

    let mut out = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&src_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == "system_actor.rs"
            || rel.starts_with("system_actor/")
            || extra_skip.contains(&rel.as_str())
            || rel.ends_with("_tests.rs")
            || rel.ends_with("_test_helpers.rs")
        {
            continue;
        }
        let content = std::fs::read_to_string(&file).expect("read rs file");
        out.push((rel, extract_prod_rs_compact(&content)));
    }
    out
}

#[test]
fn t9_no_direct_npc_runtime_access_outside_system_actor() {
    let mut violations = Vec::new();
    for (rel, compact) in collect_prod_rs_compact_sources(&[]) {
        for pat in [
            "cold_npc_runtime",
            ".npc_runtime.read",
            ".npc_runtime.write",
            ".npc_runtime.try_read",
            ".npc_runtime.try_write",
        ] {
            if compact.contains(pat) {
                violations.push(format!("{rel}: {pat}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "production files outside system_actor.rs and system_actor/* must not access cold_npc_runtime or lock npc_runtime directly: {violations:?}"
    );
}

#[test]
fn t6_r6_no_unlisted_cross_system_npc_runtime_calls_in_production() {
    const CROSS_SYSTEM_CALLS: &[&str] = &[
        "find_npc_system_id",
        "mutate_npc_any_system_sync",
        "remove_npc_any_system_sync",
        "visit_all_npc_runtime_partitions",
        "replace_all_npc_runtime_sync",
        "clear_all_npc_runtime_sync",
        "remove_behavior_debugging_any_system_sync",
        "all_extended_npcs",
        "extended_npc_ball_ids",
        "extended_npc_count",
        "get_extended_npc_any_system",
        "has_extended_npc_any_system",
        "remove_extended_npc_any_system",
        "mutate_extended_npc_any_system",
        "clear_all_extended_npcs",
    ];

    let allowed_for = |rel: &str| -> &[&str] {
        match rel {
            "services/combat_npc_ai.rs" => &["mutate_extended_npc_any_system"],
            "services/space_entity_ops.rs" => &["remove_behavior_debugging_any_system_sync"],
            "sp6_lifecycle/cluster_tick.rs" => &["visit_all_npc_runtime_partitions"],
            "ops_telemetry.rs" => &["extended_npc_ball_ids", "visit_all_npc_runtime_partitions"],
            "router/context_runtime_persistence.rs" => &[
                "visit_all_npc_runtime_partitions",
                "replace_all_npc_runtime_sync",
                "clear_all_npc_runtime_sync",
            ],
            _ => &[],
        }
    };

    let mut violations = Vec::new();
    for (rel, compact) in collect_prod_rs_compact_sources(&["services/combat_crimewatch.rs"]) {
        let allowed = allowed_for(&rel);
        for &pat in CROSS_SYSTEM_CALLS {
            if !allowed.contains(&pat) && compact.contains(pat) {
                violations.push(format!("{rel}: {pat}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "production files outside the R4/R6 allowlist must not call cross-system NPC runtime helpers: {violations:?}"
    );
}

#[test]
fn prod_rs_compact_scanner_strips_cfg_test_items_and_preserves_subsequent_production_code() {
    let sources: HashMap<String, String> = collect_prod_rs_compact_sources(&[]).into_iter().collect();

    let persistence = sources
        .get("router/context_runtime_persistence.rs")
        .expect("router/context_runtime_persistence.rs included in prod sources");
    assert!(persistence.contains("visit_all_npc_runtime_partitions"));
    assert!(persistence.contains("clear_all_npc_runtime_sync"));
    assert!(persistence.contains("replace_all_npc_runtime_sync"));
    assert!(!persistence.contains("intern_ewar_kind"));

    let special_combat = sources
        .get("services/pve_special_sites_combat.rs")
        .expect("services/pve_special_sites_combat.rs included in prod sources");
    assert!(special_combat.contains("on_special_site_npc_destroyed_core"));

    let special_seasonal = sources
        .get("services/pve_special_sites_seasonal.rs")
        .expect("services/pve_special_sites_seasonal.rs included in prod sources");
    assert!(special_seasonal.contains("active_seasonal_anomaly_instances_readonly"));
    assert!(!special_seasonal.contains("ensure_seasonal_event_sites_for_system"));

    let warp_jump = sources
        .get("services/space_warp_jump.rs")
        .expect("services/space_warp_jump.rs included in prod sources");
    assert!(warp_jump.contains("physical_radius"));
    assert!(!warp_jump.contains("set_context_char_hook"));

    let synthetic = r##"
        #[cfg(test)]
        use crate::test_only::{alpha_test_helper, beta_test_helper};

        #[cfg(test)]
        #[allow(dead_code)]
        /// Doc comment between attributes and item
        fn stacked_helper<'a>(s: &'a str) -> &'a str {
            let _brace_str = "}";
            let _raw = r#"#[cfg(test)] fn raw_fake() {}"#;
            let _byte_ch = b'}';
            let _esc_ch = '\'';
            s
        }

        #[allow(dead_code)]
        #[cfg(
            any(
                test,
                feature = "testkit"
            )
        )]
        struct TupleHelper(i32);

        struct ProdState {
            keep_before: u32,
            #[cfg(any(test, feature = "testkit"))]
            test_census: HashMap<u32, Vec<i64>>,
            keep_after: bool,
        }

        enum ProdEnum {
            AlreadyPresent(
                #[cfg(any(test, feature = "testkit"))]
                Vec<u64>,
            ),
            Empty,
        }

        /* /* #[cfg(test)] */ */
        pub fn prod_after_nested_comment() {
            #[cfg(test)]
            let _guard = secret_test_lock_helper();
            #[cfg(test)]
            if true {
                secret_test_fault_injection();
            }
            let _masked_str = "#[cfg(test)]\nfn fake_in_str() {}";
            let _masked_call = "cold_npc_runtime.read()";
            let _ok = 1;
        }

        pub fn prod_after_string() {}

        #[cfg(test)]
        mod tests {
            fn hidden_bottom_test() {
                let _ = ctx.cold_npc_runtime.read();
            }
        }
    "##;

    let compact = extract_prod_rs_compact(synthetic);
    assert!(!compact.contains("alpha_test_helper"));
    assert!(!compact.contains("beta_test_helper"));
    assert!(!compact.contains("stacked_helper"));
    assert!(!compact.contains("TupleHelper"));
    assert!(!compact.contains("test_census"));
    assert!(!compact.contains("secret_test_lock_helper"));
    assert!(!compact.contains("secret_test_fault_injection"));
    assert!(!compact.contains("fake_in_str"));
    assert!(!compact.contains("cold_npc_runtime"));
    assert!(!compact.contains("hidden_bottom_test"));

    assert!(compact.contains("structProdState{keep_before:u32,keep_after:bool,}"));
    assert!(compact.contains("enumProdEnum{AlreadyPresent(),Empty,}"));
    assert!(compact.contains("pubfnprod_after_nested_comment()"));
    assert!(compact.contains("pubfnprod_after_string(){}"));
}

#[tokio::test]
async fn t3b2_world_sim_direct_handlers_emit_typed_error_facts() {
    use eve_destiny::WarpPhase;
    use eve_dogma::{FittedModule, ModuleState};
    use eve_proto::{ClientError, RejectionFacts, UserErrorKey};

    fn assert_rejected_wire_facts<'a>(
        service: &str,
        method: &str,
        char_id: Option<i64>,
        err: &'a eve_proto::BridgeRpcError,
        expected_code: &str,
        expected_key: UserErrorKey,
    ) -> (&'a RejectionFacts, Vec<(String, PyRep)>) {
        assert_eq!(err.code, expected_code, "{service}.{method} code mismatch");
        let mapping = err.to_client_error_mapped(service, method);
        assert!(
            !mapping.used_unmapped_custom_info_fallback,
            "{service}.{method} ({}) must not fall back to unmapped CustomInfo",
            err.code
        );
        let fr = crate::flight_recorder::FlightRecorder::new();
        let (wire_err, used_fb) =
            crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
                &fr, char_id, service, method, err,
            );
        assert!(
            !used_fb,
            "{service}.{method} ({}) telemetry must not record unmapped CustomInfo fallback",
            err.code
        );
        assert_eq!(fr.unmapped_custom_info_fallback_total(), 0);
        assert_eq!(wire_err, mapping.client_error);
        match mapping.client_error {
            ClientError::Rejected { key, args, .. } => {
                assert_eq!(key, expected_key, "{service}.{method} UserErrorKey mismatch");
                let facts = err
                    .rejection_facts()
                    .expect("migrated error must carry RejectionFacts");
                (facts, args)
            }
            other => panic!(
                "{service}.{method} expected ClientError::Rejected({expected_key:?}), got {other:?}"
            ),
        }
    }

    let (mut ctx, _, _, _, _) = make_fighter_ctx_and_session();
    let uid = 93_401_u64;
    let char_id = 93_401_001_i64;
    let other_char_id = 93_401_002_i64;
    let corp_id = 98_304_001_i64;
    let sys_id = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.solar_system_id < 31_000_000 && s.security_status <= 0.0)
        .map(|s| s.solar_system_id)
        .unwrap_or_else(|| {
            let sde_mut = std::sync::Arc::make_mut(&mut ctx.sde);
            let mut ns = sde_mut
                .solar_systems
                .get(&30_000_142)
                .cloned()
                .expect("base SDE system");
            ns.solar_system_id = 30_934_999;
            ns.security_status = -0.5;
            sde_mut.solar_systems.insert(30_934_999, ns);
            30_934_999
        });
    let ship_id = 1_934_000_100_i64;
    let missing_mod_id = 1_934_000_201_i64;
    let bad_type_mod_id = 1_934_000_202_i64;
    let mining_mod_id = 1_934_000_203_i64;
    let smartbomb_id = 1_934_000_204_i64;
    let ast_id = 1_934_000_301_i64;
    let kw = HashMap::new();

    let smartbomb_tid = 993_402_u32;
    {
        let sde_mut = std::sync::Arc::make_mut(&mut ctx.sde);
        let mut sb = sde_mut.types.get(&34).cloned().expect("base type 34");
        sb.type_id = smartbomb_tid;
        sb.group_id = 72;
        sb.category_id = 7;
        sb.name = format!("TestType_{smartbomb_tid}");
        sb.default_attributes.insert(6, 150.0);
        sb.default_attributes.insert(99, 3_000.0);
        sde_mut.types.insert(smartbomb_tid, sb);
        if !sde_mut.types.contains_key(&1230) {
            let mut ast = sde_mut.types.get(&34).cloned().expect("base type 34");
            ast.type_id = 1230;
            ast.group_id = 462;
            ast.category_id = 25;
            sde_mut.types.insert(1230, ast);
        }
    }

    ctx.db.with_mut_snapshot(|snap| {
        let base_ch = snap.characters.values().next().cloned().expect("seed char");
        for (cid, u, sid) in [(char_id, uid, ship_id), (other_char_id, uid + 1, ship_id + 1)] {
            let mut ch = base_ch.clone();
            ch.character_id = cid;
            ch.user_id = u;
            ch.corporation_id = corp_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = sid;
            snap.characters.insert(cid, ch);
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            bad_type_mod_id,
            InventoryItemRecord {
                item_id: bad_type_mod_id,
                type_id: 999_999_888,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mining_mod_id,
            InventoryItemRecord {
                item_id: mining_mod_id,
                type_id: 483,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.asteroids.insert(
            ast_id,
            eve_db::AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 500,
                initial_quantity: 500,
                position: (1_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });

    // 1. space_warp_jump::evaluate_stargate_jump_perimeter ShipInWarp
    let warp_ship = Ball {
        id: ship_id,
        type_id: 587,
        position: DVec3::new(120_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Warp {
            origin: DVec3::ZERO,
            destination: DVec3::new(100_000.0, 0.0, 0.0),
            warp_speed_au_s: 3.0,
            total_distance: 100_000.0,
            phase: WarpPhase::Cruising,
            elapsed_warp_time: 1.0,
        },
    };
    let gate_warp_err =
        crate::services::space_destiny::space_warp_jump::evaluate_stargate_jump_perimeter(
            &warp_ship,
            DVec3::ZERO,
            5_000.0,
        )
        .expect_err("stargate jump perimeter while mid-warp must fail with ShipInWarp");
    let (facts, _) = assert_rejected_wire_facts(
        "beyonce",
        "CmdStargateJump",
        Some(char_id),
        &gate_warp_err,
        "ShipInWarp",
        UserErrorKey::ShipInWarp,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ShipInWarp {
            ship_id: Some(ship_id),
            action: "stargate_jump".into(),
            warp_phase: Some("Cruising".into()),
        }
    );

    // 2. mining_cycle ModuleNotFound (missing item + unknown module type + deactivate non-owner)
    let mine_missing = crate::services::mining_cycle::activate(
        &ctx,
        char_id,
        ship_id,
        sys_id,
        missing_mod_id,
        ast_id,
    )
    .await
    .expect_err("unfitted mining module must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "dogmaIM",
        "Activate",
        Some(char_id),
        &mine_missing,
        "ModuleNotFound",
        UserErrorKey::ItemNotFound,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ModuleNotFound {
            module_id: missing_mod_id,
            owner_entity_id: Some(ship_id),
            type_id: None,
        }
    );

    let mine_bad_type = crate::services::mining_cycle::activate(
        &ctx,
        char_id,
        ship_id,
        sys_id,
        bad_type_mod_id,
        ast_id,
    )
    .await
    .expect_err("unknown mining module type must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "dogmaIM",
        "Activate",
        Some(char_id),
        &mine_bad_type,
        "ModuleNotFound",
        UserErrorKey::ItemNotFound,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ModuleNotFound {
            module_id: bad_type_mod_id,
            owner_entity_id: Some(ship_id),
            type_id: Some(999_999_888),
        }
    );

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h.insert_mining_cycle_for_test(crate::system_actor::actor_state_types::ActiveMiningCycle {
        char_id,
        ship_id,
        module_id: mining_mod_id,
        target_id: ast_id,
        solar_system_id: sys_id,
        kind: crate::system_actor::actor_state_types::MiningKind::Asteroid,
        effect_name: "miningLaser".into(),
        cycle_start_ms: 0,
        duration_ms: 60_000,
    });
    let mine_deact = crate::services::mining_cycle::deactivate(
        &ctx,
        other_char_id,
        Some(ship_id),
        mining_mod_id,
    )
    .await
    .expect("handled")
    .expect_err("wrong owner deactivate must fail with ModuleNotFound");
    let (facts, _) = assert_rejected_wire_facts(
        "dogmaIM",
        "Deactivate",
        Some(other_char_id),
        &mine_deact,
        "ModuleNotFound",
        UserErrorKey::ItemNotFound,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ModuleNotFound {
            module_id: mining_mod_id,
            owner_entity_id: Some(ship_id),
            type_id: None,
        }
    );

    // 3. ESS gate, docked probe launcher, and homefront gate ShipNotInSpace
    let ess_gate_err =
        crate::services::pve_ess_reserve_banks::try_activate_ess_acceleration_gate(
            &ctx,
            char_id,
            sys_id,
            ship_id,
            crate::services::pve_ess_reserve_banks::ESS_GATE_ID_BASE + i64::from(sys_id),
        )
        .await
        .expect("handled")
        .expect_err("ESS gate without ship ball must fail with ShipNotInSpace");
    let (facts, _) = assert_rejected_wire_facts(
        "beyonce",
        "ActivateAccelerationGate",
        Some(char_id),
        &ess_gate_err,
        "ShipNotInSpace",
        UserErrorKey::CantShipNotPresent,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ShipNotInSpace {
            ship_id,
            char_id: Some(char_id),
            solar_system_id: Some(sys_id),
            action: "ess_reserve_bank".into(),
        }
    );

    let mut docked_sess = eve_machonet::SessionState::new(100);
    docked_sess.user_id = Some(uid);
    docked_sess.character_id = Some(char_id);
    docked_sess.corporation_id = Some(corp_id);
    docked_sess.solar_system_id = Some(sys_id);
    docked_sess.ship_id = Some(ship_id);
    docked_sess.station_id = Some(60_003_760);
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().station_id = Some(60_003_760);
    });
    let probe_err = crate::services::space_probe_scanning::activate_scan_probe_launcher(
        &ctx,
        &docked_sess,
        &sys_h,
        char_id,
        ship_id,
        sys_id,
        missing_mod_id,
        17_938,
        InventoryFlag::HiSlot0 as u16,
        "scanProbe",
        None,
        &kw,
    )
    .await
    .expect_err("docked probe launch must fail with ShipNotInSpace");
    let (facts, _) = assert_rejected_wire_facts(
        "dogmaIM",
        "Activate",
        Some(char_id),
        &probe_err,
        "ShipNotInSpace",
        UserErrorKey::CantShipNotPresent,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ShipNotInSpace {
            ship_id,
            char_id: Some(char_id),
            solar_system_id: Some(sys_id),
            action: "activate_scan_probe_launcher".into(),
        }
    );

    let hs_sys = crate::services::pve_homefront_sites::HOMEFRONT_SYSTEMS[0];
    if ctx.sde.solar_systems.contains_key(&hs_sys) {
        crate::services::pve_special_sites::ensure_special_sites_initialized(&ctx);
        crate::services::pve_homefront_sites::ensure_homefront_outer_entries_sync(
            &ctx,
            Some(hs_sys),
            None,
        );
        if let Some(hf_gate_id) = ctx.db.with_snapshot(|snap| {
            snap.dungeon_runtime
                .homefront_runtimes
                .values()
                .find(|r| r.solar_system_id == hs_sys && !r.completed && !r.failed)
                .map(|r| r.outer_gate_ball_id)
        }) {
            let mut hf_sess = eve_machonet::SessionState::new(101);
            hf_sess.user_id = Some(uid);
            hf_sess.character_id = Some(char_id);
            hf_sess.corporation_id = Some(corp_id);
            hf_sess.solar_system_id = Some(hs_sys);
            hf_sess.ship_id = Some(ship_id);
            let hf_err = crate::services::pve_homefront_sites::activate_homefront_gate_by_ball_id(
                &ctx,
                &mut hf_sess,
                hs_sys,
                hf_gate_id,
            )
            .await
            .expect("handled")
            .expect_err("homefront gate without ship ball must fail");
            let (facts, _) = assert_rejected_wire_facts(
                "beyonce",
                "ActivateAccelerationGate",
                Some(char_id),
                &hf_err,
                "ShipNotInSpace",
                UserErrorKey::CantShipNotPresent,
            );
            assert_eq!(
                facts,
                &RejectionFacts::ShipNotInSpace {
                    ship_id,
                    char_id: Some(char_id),
                    solar_system_id: Some(hs_sys),
                    action: "homefront_site".into(),
                }
            );
        }
    }

    // 4. combat_missiles_aoe NotEnoughCapacitor on smartbomb activation
    let attacker_ball = Ball {
        id: ship_id,
        type_id: 587,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let _ = sys_h.try_spawn_ball_with_combat(
        attacker_ball.clone(),
        CombatState {
            capacitor: 12.0,
            max_capacitor: 500.0,
            ..Default::default()
        },
    );
    let smartbomb_type = ctx.sde.types.get(&smartbomb_tid).cloned().expect("smartbomb type");
    let smartbomb_mod = FittedModule {
        item_id: smartbomb_id,
        type_id: smartbomb_tid,
        flag_id: InventoryFlag::HiSlot2 as u16,
        state: ModuleState::Online,
        damage_hp: 0.0,
        max_hp: 40.0,
        charge_type_id: None,
        charge_quantity: 0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    let sb_err = combat_missiles_aoe::activate_aoe_or_defender_module(
        &ctx,
        char_id,
        ship_id,
        sys_id,
        -0.5,
        ctx.now_unix(),
        smartbomb_id,
        &smartbomb_mod,
        &smartbomb_type,
        &attacker_ball,
        None,
        &kw,
    )
    .await
    .expect("handled")
    .expect_err("smartbomb with low capacitor must fail with NotEnoughCapacitor");
    let (facts, args) = assert_rejected_wire_facts(
        "dogmaIM",
        "Activate",
        Some(char_id),
        &sb_err,
        "NotEnoughCapacitor",
        UserErrorKey::NotEnoughEnergy,
    );
    assert!(matches!(
        facts,
        RejectionFacts::NotEnoughCapacitor {
            entity_id: Some(id),
            effect_name,
            required_gj,
            available_gj,
        } if *id == ship_id
            && effect_name == "smartbomb"
            && (*required_gj - 150.0).abs() < 1e-6
            && (*available_gj - 12.0).abs() < 1e-6
    ));
    assert!(args
        .iter()
        .any(|(k, v)| k == "effectname" && v == &PyRep::String("smartbomb".into())));
}

#[test]
fn tactical_test_helpers_scope_queries_and_entosis_cycles_roundtrip() {
    use crate::services::tactical_modules::tactical_test_helpers::{
        get_lance_caster_lock_until_for_scope, get_lance_victim_debuff_until_for_scope,
        has_any_entosis_target_cycles, set_entosis_target_cycles, set_lance_caster_lock_until,
        set_lance_victim_debuff_until, TacticalKeyScope,
    };

    let ctx = ServerContext::with_sde_and_repository(
        std::sync::Arc::new(eve_sde::SdeRegistry::with_canonical_seed()),
        std::sync::Arc::new(eve_db::WorldRepository::new_empty()),
    );
    set_lance_caster_lock_until(&ctx, 11, 500);
    set_lance_victim_debuff_until(&ctx, 12, 600);
    assert_eq!(
        get_lance_caster_lock_until_for_scope(&ctx, TacticalKeyScope::Db, 11),
        Some(500)
    );
    assert_eq!(
        get_lance_victim_debuff_until_for_scope(&ctx, TacticalKeyScope::Db, 12),
        Some(600)
    );
    assert!(!has_any_entosis_target_cycles(&ctx));
    set_entosis_target_cycles(&ctx, 14, 15, 2);
    assert!(has_any_entosis_target_cycles(&ctx));
}
