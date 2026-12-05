//! Unit tests for `pve_homefront_sites`.

use super::*;
use crate::router::ServerContext;
use crate::services::pve_special_sites::with_pve_special_reg;
use eve_db::clock::VirtualServerClock;
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

#[test]
fn homefront_seeding_security_filtering_and_rpc_queries() {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::new_empty());
    let ctx = ServerContext::with_sde_and_repository(sde.clone(), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

    let hs_sys = HOMEFRONT_SYSTEMS
        .iter()
        .copied()
        .find(|id| sde.solar_systems.contains_key(id))
        .unwrap_or(30_000_142);

    let mut session = SessionState::new(501);
    session.user_id = Some(1);
    session.character_id = Some(90_050_001);
    session.solar_system_id = Some(hs_sys);

    // GetHomefrontSiteInstances must remain strictly read-only on an uninitialized snapshot
    // while deterministically returning hub & Exordium sites and 0 for non-hub systems.
    let cold_res = handle_get_homefront_site_instances(&ctx, &session, &[])
        .expect("cold highsec homefront query succeeds read-only");
    let PyRep::Dict(ref cold_outer) = cold_res else {
        panic!("expected cold outer Dict, got {cold_res:?}");
    };
    let (_, PyRep::List(ref cold_entries)) = cold_outer[0] else {
        panic!("expected cold system list in outer dict, got {cold_outer:?}");
    };
    assert_eq!(cold_entries.len(), 2, "cold hub GetHomefrontSiteInstances must read-only compute 2 entries");
    let cold_pairs: Vec<(i64, i64)> = cold_entries
        .iter()
        .map(|e| {
            (
                e.dict_get("dungeonID").and_then(|v| v.as_i64()).unwrap(),
                e.dict_get("instanceID").and_then(|v| v.as_i64()).unwrap(),
            )
        })
        .collect();

    if sde.solar_systems.contains_key(&30_000_144) {
        let cold_perim = handle_get_homefront_site_instances(&ctx, &session, &[PyRep::Integer(30_000_144)])
            .expect("cold non-hub highsec query succeeds read-only");
        let PyRep::Dict(ref p_outer) = cold_perim else { panic!(); };
        let (_, PyRep::List(ref p_entries)) = p_outer[0] else { panic!(); };
        assert!(p_entries.is_empty(), "non-hub highsec Perimeter must return 0 cold entries");
    }

    let exordium_sys_opt = sde
        .schools
        .values()
        .find(|sc| {
            crate::services::pve_special_sites_ops::is_homefront_exordium_system(
                &sde,
                sc.solar_system_id,
            )
        })
        .map(|sc| sc.solar_system_id);
    let cold_exordium_pairs: Option<Vec<(i64, i64)>> = exordium_sys_opt.map(|ex_sys| {
        let ex_res = handle_get_homefront_site_instances(
            &ctx,
            &session,
            &[PyRep::Integer(i64::from(ex_sys))],
        )
        .expect("cold Exordium query succeeds read-only");
        let PyRep::Dict(ref ex_outer) = ex_res else { panic!(); };
        let (_, PyRep::List(ref ex_entries)) = ex_outer[0] else { panic!(); };
        assert_eq!(ex_entries.len(), 2, "cold Exordium system must return 2 deterministic entries");
        ex_entries
            .iter()
            .map(|e| {
                (
                    e.dict_get("dungeonID").and_then(|v| v.as_i64()).unwrap(),
                    e.dict_get("instanceID").and_then(|v| v.as_i64()).unwrap(),
                )
            })
            .collect()
    });

    with_pve_special_reg(&ctx, |reg| {
        assert!(!reg.initialized, "GetHomefrontSiteInstances must not initialize special-sites registry");
        assert!(!reg.homefront_sites.contains_key(&hs_sys));
        if let Some(ex_sys) = exordium_sys_opt {
            assert!(!reg.homefront_sites.contains_key(&ex_sys));
        }
    });

    crate::services::pve_special_sites::ensure_special_sites_initialized(&ctx);
    let res = handle_get_homefront_site_instances(&ctx, &session, &[])
        .expect("highsec homefront query succeeds after initialization");
    let PyRep::Dict(ref outer) = res else {
        panic!("expected outer Dict, got {res:?}");
    };
    let (_, PyRep::List(ref entries)) = outer[0] else {
        panic!("expected system list in outer dict, got {outer:?}");
    };
    assert_eq!(entries.len(), 2);
    for entry in entries {
        assert!(entry.dict_get("dungeonID").and_then(|v| v.as_i64()).is_some());
        assert!(entry.dict_get("instanceID").and_then(|v| v.as_i64()).is_some());
        assert_eq!(entry.dict_get("solarSystemID").and_then(|v| v.as_i64()), Some(hs_sys as i64));
    }
    with_pve_special_reg(&ctx, |reg| {
        let sites = reg.homefront_sites.get(&hs_sys).expect("seeded homefront list");
        assert_eq!(sites.len(), 2);
        assert_ne!(sites[0].instance_id, sites[1].instance_id);
        assert!(matches!(sites[0].optimal_fleet_size, 3 | 5));
        let warm_pairs: Vec<(i64, i64)> = sites
            .iter()
            .map(|s| (i64::from(s.dungeon_id), s.instance_id))
            .collect();
        assert_eq!(cold_pairs, warm_pairs, "cold read must match warm deterministic seeding");
        if let (Some(ex_sys), Some(ex_cold)) = (exordium_sys_opt, cold_exordium_pairs.as_ref()) {
            let ex_sites = reg.homefront_sites.get(&ex_sys).expect("Exordium seeded by init_homefront_sites");
            let ex_warm: Vec<(i64, i64)> = ex_sites
                .iter()
                .map(|s| (i64::from(s.dungeon_id), s.instance_id))
                .collect();
            assert_eq!(ex_cold, &ex_warm, "cold Exordium read must match warm seeding");
        }
    });

    with_pve_special_reg(&ctx, |reg| {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            reg,
            31_000_001,
        );
        assert!(reg.homefront_sites.get(&31_000_001).is_some_and(|v| v.is_empty()));
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            reg,
            hs_sys,
        );
    });

    assert_eq!(
        handle_get_homefront_site_instances(&ctx, &session, &[PyRep::String("bad".into())])
            .expect_err("non-int arg")
            .code,
        "UnknownSolarSystem"
    );
    assert_eq!(
        handle_get_homefront_site_instances(&ctx, &session, &[PyRep::Integer(99_999_999)])
            .expect_err("unknown system")
            .code,
        "UnknownSolarSystem"
    );

    let explicit = handle_get_homefront_site_instances(&ctx, &session, &[PyRep::Integer(31_000_001)])
        .expect("explicit wormhole system returns empty dict entry");
    assert!(matches!(explicit, PyRep::Dict(_)));

    let mut no_sys_session = SessionState::new(502);
    no_sys_session.user_id = Some(2);
    no_sys_session.character_id = Some(90_050_002);
    assert_eq!(
        handle_get_homefront_site_instances(&ctx, &no_sys_session, &[])
            .expect_err("no active solar system")
            .code,
        "NotInSpace"
    );
}

mod multi_role_unit_tests {
    use super::*;
    use crate::services::pve_homefront_sites::{
        abyssal_clear_wave, activate_homefront_acceleration_gate,
        complete_homefront_operation_and_pay, dread_assault_advance_siege,
        dread_assault_transfer_capacitor, emergency_aid_advance_defense,
        get_homefront_runtime_state, metaliminal_mine_mutanite, raid_deliver_cargo_to_freighter,
        raid_tackle_and_destroy_hauler, record_homefront_combat_and_logistics,
        salvage_research_process_wreck, spawn_homefront_site_for_dungeon,
        stabilize_rift_neutralize_arrays, suspicious_signal_attack_relay,
        suspicious_signal_hack_array, traffic_stop_scan_and_intercept,
        HomefrontArchetypeProgress,
    };
    use crate::services::pve_special_sites_ops::{
        is_homefront_exordium_system, HomefrontArchetype,
    };
    use eve_db::clock::VirtualServerClock;
    use eve_db::{InventoryItemRecord, IskCents, WorldRepository};
    use eve_destiny::{Ball, MovementMode};
    use eve_sde::{SolarSystemId, TypeId};
    use glam::DVec3;
    use std::sync::Arc;

    fn fresh_homefront_ctx() -> ServerContext {
        let sde = super::shared_sde();
        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let db = Arc::new(WorldRepository::new_empty());
        db.with_mut_snapshot(|snap| {
            let mut ch = template_ch;
            ch.character_id = 90_000_001;
            snap.characters.insert(90_000_001, ch);
        });
        let ctx = ServerContext::with_sde_and_repository(sde, db);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));
        ctx
    }

    async fn seed_hf_pilot(
        ctx: &ServerContext,
        user_id: u64,
        char_id: i64,
        ship_id: i64,
        ship_type_id: TypeId,
        sys_id: SolarSystemId,
        fitted_modules: &[TypeId],
    ) -> SessionState {
        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        ctx.db.with_mut_snapshot(|snap| {
            let uname = format!("hf_pilot_{user_id}");
            snap.accounts
                .entry(uname.clone())
                .or_insert_with(|| eve_db::AccountRecord {
                    user_id,
                    username: uname,
                    password_token: String::new(),
                    role: 0,
                    banned_until_unix: None,
                    ban_reason: None,
                });
            let mut ch = template_ch;
            ch.character_id = char_id;
            ch.user_id = user_id;
            ch.name = format!("HF Pilot {char_id}");
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
            ch.balance = IskCents::from_isk(1_000_000);
            ch.standings.clear();
            snap.wallet_journal.retain(|j| j.character_id != char_id);
            snap.characters.insert(char_id, ch);
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: ship_type_id,
                    owner_id: char_id,
                    location_id: char_id,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            let mut hi_idx = 0usize;
            let mut med_idx = 0usize;
            let hi_flags = [
                eve_db::InventoryFlag::HiSlot0,
                eve_db::InventoryFlag::HiSlot1,
                eve_db::InventoryFlag::HiSlot2,
                eve_db::InventoryFlag::HiSlot3,
                eve_db::InventoryFlag::HiSlot4,
                eve_db::InventoryFlag::HiSlot5,
                eve_db::InventoryFlag::HiSlot6,
                eve_db::InventoryFlag::HiSlot7,
            ];
            let med_flags = [
                eve_db::InventoryFlag::MedSlot0,
                eve_db::InventoryFlag::MedSlot1,
                eve_db::InventoryFlag::MedSlot2,
                eve_db::InventoryFlag::MedSlot3,
                eve_db::InventoryFlag::MedSlot4,
                eve_db::InventoryFlag::MedSlot5,
                eve_db::InventoryFlag::MedSlot6,
                eve_db::InventoryFlag::MedSlot7,
            ];
            let needs_salvage_skill = fitted_modules.contains(&25_861);
            if needs_salvage_skill {
                snap.skills.entry(char_id).or_default().insert(
                    25_863,
                    eve_db::TrainedSkillRecord {
                        type_id: 25_863,
                        level: 4,
                        skill_points: 45_255.0,
                    },
                );
            }
            for (idx, &mod_tid) in fitted_modules.iter().enumerate() {
                let mid = ship_id * 100 + idx as i64 + 1;
                let is_mid_slot = matches!(mod_tid, 22_175 | 22_586 | 442 | 440);
                let flag = if is_mid_slot {
                    let f = med_flags[med_idx.min(7)];
                    med_idx += 1;
                    f
                } else {
                    let f = hi_flags[hi_idx.min(7)];
                    hi_idx += 1;
                    f
                };
                snap.items.insert(
                    mid,
                    InventoryItemRecord {
                        item_id: mid,
                        type_id: mod_tid,
                        owner_id: char_id,
                        location_id: ship_id,
                        flag,
                        quantity: 1,
                        singleton: true,
                        ..Default::default()
                    },
                );
            }
        });
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let _ = sys_h
            .spawn_ball_with_combat(
                Ball {
                    id: ship_id,
                    type_id: ship_type_id,
                    position: DVec3::new(0.0, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                ctx.build_type_combat_state(ship_type_id),
            )
            .await;
        ctx.db
            .acquire_online_lock(user_id, user_id, Some(char_id), false, ctx.now_unix())
            .expect("register online session for homefront pilot");
        let mut sess = SessionState::new(user_id);
        sess.user_id = Some(user_id);
        sess.character_id = Some(char_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess
    }

    async fn enter_hf_gate_at_site(
        ctx: &ServerContext,
        sess: &SessionState,
        instance_id: i64,
    ) -> Result<crate::services::pve_special_sites_ops::HomefrontShipEligibility, BridgeRpcError> {
        if let Some(st) = get_homefront_runtime_state(ctx, instance_id) {
            if let Some(sid) = sess.ship_id.filter(|&id| id > 0) {
                let sys_h = ctx.systems.get_or_spawn(st.solar_system_id);
                let target_pos = st.site_position + DVec3::new(400.0, 0.0, 0.0);
                if sys_h.get_ball_snapshot(sid).await.ok().flatten().is_none() {
                    let _ = sys_h
                        .spawn_ball(Ball {
                            id: sid,
                            type_id: 621,
                            position: target_pos,
                            velocity: DVec3::ZERO,
                            max_velocity: 300.0,
                            inertia: 1.0,
                            mass: 1_000_000.0,
                            radius: 50.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        })
                        .await;
                } else {
                    let _ = sys_h.set_ball_position(sid, target_pos).await;
                }
            }
        }
        activate_homefront_acceleration_gate(ctx, sess, instance_id).await
    }

    #[tokio::test]
    async fn homefront_multi_role_lifecycle_across_all_five_core_and_three_pilot_archetypes() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142; // Jita (Caldari non-Exordium hi-sec)
        assert!(!is_homefront_exordium_system(&ctx.sde, sys_id));

        let dps1 = seed_hf_pilot(&ctx, 7101, 910_001, 810_001, 621, sys_id, &[]).await; // Caracal
        let dps2 = seed_hf_pilot(&ctx, 7102, 910_002, 810_002, 16_236, sys_id, &[25_861, 22_175, 533]).await; // Coercer: Salvager I + Data Analyzer I + Small Energy Neut
        let logi = seed_hf_pilot(&ctx, 7103, 910_003, 810_003, 597, sys_id, &[3586, 529, 442]).await; // Punisher logi + Remote Cap + Cargo Scanner
        let venture = seed_hf_pilot(&ctx, 7104, 910_004, 810_004, 32_880, sys_id, &[483, 22_175]).await; // Venture + Miner I + Data Analyzer I
        let tayra = seed_hf_pilot(&ctx, 7105, 910_005, 810_005, 649, sys_id, &[]).await; // Tayra hauler (7,300 m3 >= 3,500 m3)
        let pioneer_miner_cruiser =
            seed_hf_pilot(&ctx, 7106, 910_006, 810_006, 621, sys_id, &[483]).await; // Caracal + Miner I

        // 1. Raid (10347): 5 pilots (DPS + Tackler + Logi + Hauler)
        let raid_state = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        assert_eq!(raid_state.blueprint.archetype, HomefrontArchetype::Raid);
        assert_eq!(raid_state.blueprint.base_pilot_isk, 15_000_000);
        for s in [&dps1, &dps2, &logi, &venture, &tayra] {
            enter_hf_gate_at_site(&ctx, s, raid_state.instance_id)
                .await
                .expect("enter Raid gate");
        }
        let post_gate = get_homefront_runtime_state(&ctx, raid_state.instance_id).unwrap();
        assert!(!post_gate.spawned_ball_ids.is_empty());
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        for &bid in &post_gate.spawned_ball_ids {
            assert!(
                sys_h.get_ball_snapshot(bid).await.unwrap().is_some(),
                "spawned Homefront ball {bid} must exist in SystemActorHandle"
            );
        }
        record_homefront_combat_and_logistics(&ctx, &dps2, raid_state.instance_id, 2_400.0, 0.0).unwrap();
        record_homefront_combat_and_logistics(&ctx, &logi, raid_state.instance_id, 0.0, 1_800.0).unwrap();
        for _ in 0..4 {
            raid_tackle_and_destroy_hauler(&ctx, &dps1, raid_state.instance_id, true, 3_000.0).unwrap();
            raid_deliver_cargo_to_freighter(&ctx, &tayra, raid_state.instance_id).unwrap();
        }
        // Only 4 active contributors (venture didn't contribute yet) — give venture >= 1000 dmg too
        record_homefront_combat_and_logistics(&ctx, &venture, raid_state.instance_id, 1_200.0, 0.0).unwrap();
        let raid_summary = complete_homefront_operation_and_pay(&ctx, &dps1, raid_state.instance_id)
            .await
            .expect("complete Raid");
        assert_eq!(raid_summary.eligible_pilot_count, 5);
        assert_eq!(raid_summary.total_fleet_isk, 75_000_000);
        for &bid in &post_gate.spawned_ball_ids {
            assert!(
                sys_h.get_ball_snapshot(bid).await.unwrap().is_none(),
                "completed Homefront ball {bid} must despawn"
            );
        }
        ctx.db.with_snapshot(|snap| {
            let ch = &snap.characters[&910_005];
            assert_eq!(ch.balance, IskCents::from_isk(16_000_000));
            assert!(snap.wallet_journal.iter().any(|j| {
                j.character_id == 910_005
                    && j.entry_type == "CorporateRewardPayout"
                    && j.amount == IskCents::from_isk(15_000_000)
            }));
        });

        // 2. Emergency Aid (10238): sustain protectee over 600s (n=2 -> (4/5)^3 * 15M = 7,680,000 each -> 15,360,000)
        let aid_state = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Emergency Aid");
        assert_eq!(aid_state.blueprint.archetype, HomefrontArchetype::EmergencyAid);
        enter_hf_gate_at_site(&ctx, &dps1, aid_state.instance_id).await.unwrap();
        enter_hf_gate_at_site(&ctx, &logi, aid_state.instance_id).await.unwrap();
        record_homefront_combat_and_logistics(&ctx, &dps1, aid_state.instance_id, 3_500.0, 0.0).unwrap();
        emergency_aid_advance_defense(&ctx, &logi, aid_state.instance_id, 8_000.0, 12_000.0, 300).unwrap();
        let aid_mid = emergency_aid_advance_defense(&ctx, &logi, aid_state.instance_id, 6_000.0, 4_000.0, 300).unwrap();
        assert!(aid_mid.is_objective_complete());
        let aid_pay = complete_homefront_operation_and_pay(&ctx, &dps1, aid_state.instance_id)
            .await
            .expect("complete Emergency Aid");
        assert_eq!(aid_pay.total_fleet_isk, 15_360_000);

        // 3. Metaliminal Meteoroid (10312): 5,000 units Mutanite (Venture + fitted Caracal) with residue (n=2 -> 6,144,000 * 2 = 12,288,000)
        let met_state = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_312).expect("spawn Metaliminal");
        assert_eq!(met_state.blueprint.archetype, HomefrontArchetype::MetaliminalMeteoroid);
        assert_eq!(met_state.blueprint.base_pilot_isk, 12_000_000);
        enter_hf_gate_at_site(&ctx, &venture, met_state.instance_id).await.unwrap();
        enter_hf_gate_at_site(&ctx, &pioneer_miner_cruiser, met_state.instance_id).await.unwrap();
        metaliminal_mine_mutanite(&ctx, &venture, met_state.instance_id, 2_500, 500).unwrap();
        let met_done = metaliminal_mine_mutanite(&ctx, &pioneer_miner_cruiser, met_state.instance_id, 2_000, 0).unwrap();
        assert!(matches!(
            met_done.progress,
            HomefrontArchetypeProgress::MetaliminalMeteoroid { remaining_units: 0, total_residue_units: 500, ore_mined_by_fleet: 4_500, .. }
        ));
        let met_pay = complete_homefront_operation_and_pay(&ctx, &venture, met_state.instance_id)
            .await
            .expect("complete Metaliminal");
        assert_eq!(met_pay.total_fleet_isk, 12_288_000);

        // 4. Dread Assault (10320): 3 cycles x 30,000 GJ cap -> 90s Siege volleys -> enemy HQ destroyed (n=2 -> 15,360,000)
        let dread_state = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_320).expect("spawn Dread Assault");
        assert_eq!(dread_state.blueprint.archetype, HomefrontArchetype::DreadAssault);
        enter_hf_gate_at_site(&ctx, &logi, dread_state.instance_id).await.unwrap();
        enter_hf_gate_at_site(&ctx, &dps1, dread_state.instance_id).await.unwrap();
        record_homefront_combat_and_logistics(&ctx, &dps1, dread_state.instance_id, 4_000.0, 0.0).unwrap();
        for cycle in 1..=3_u8 {
            dread_assault_transfer_capacitor(&ctx, &logi, dread_state.instance_id, 35_000.0, 5_000.0).unwrap();
            let after_siege = dread_assault_advance_siege(&ctx, &dps1, dread_state.instance_id, 90).unwrap();
            if let HomefrontArchetypeProgress::DreadAssault { siege_cycles_completed, .. } = after_siege.progress {
                assert_eq!(siege_cycles_completed, cycle);
            }
        }
        let dread_pay = complete_homefront_operation_and_pay(&ctx, &logi, dread_state.instance_id)
            .await
            .expect("complete Dread Assault");
        assert_eq!(dread_pay.total_fleet_isk, 15_360_000);

        // 5. Abyssal Artifact Recovery (10346): 9 waves + warp bubble disperse/respawn + (4/5)^3 scaling (n=2 -> 69,120,000)
        let aar_probe = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn Abyssal probe");
        enter_hf_gate_at_site(&ctx, &venture, aar_probe.instance_id).await.unwrap();
        let probe_bubble_id = aar_warp_bubble_id(aar_probe.instance_id);
        assert!(
            sys_h.remove_warp_bubble(probe_bubble_id).await.unwrap(),
            "AAR gate entry must spawn a live WarpBubble in SystemHandle"
        );

        let aar_state = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn Abyssal Artifact");
        assert_eq!(aar_state.blueprint.archetype, HomefrontArchetype::AbyssalArtifactRecovery);
        assert_eq!(aar_state.blueprint.base_pilot_isk, 67_500_000);
        enter_hf_gate_at_site(&ctx, &venture, aar_state.instance_id).await.unwrap();
        enter_hf_gate_at_site(&ctx, &dps1, aar_state.instance_id).await.unwrap();
        let v_cid = venture.character_id.unwrap();
        let d_cid = dps1.character_id.unwrap();
        let (v_bal_before, v_j_before, d_bal_before, d_j_before) = ctx.db.with_snapshot(|snap| {
            let vj = snap
                .wallet_journal
                .iter()
                .filter(|j| j.character_id == v_cid && j.entry_type == "CorporateRewardPayout")
                .count();
            let dj = snap
                .wallet_journal
                .iter()
                .filter(|j| j.character_id == d_cid && j.entry_type == "CorporateRewardPayout")
                .count();
            (snap.characters[&v_cid].balance, vj, snap.characters[&d_cid].balance, dj)
        });
        let _ = ctx.drain_notifications_for_char(v_cid);
        let _ = ctx.drain_notifications_for_char(d_cid);
        let bubble_id = aar_warp_bubble_id(aar_state.instance_id);
        for w in 1..=9_u8 {
            let mid = abyssal_clear_wave(&ctx, &venture, aar_state.instance_id, 324, 0.0, w % 2 == 1)
                .await
                .expect("mine Mutanite to disperse warp bubble");
            assert!(matches!(
                mid.progress,
                HomefrontArchetypeProgress::AbyssalArtifactRecovery { warp_bubble_active: false, mutanite_units_remaining: 0, .. }
            ));
            let st = abyssal_clear_wave(&ctx, &dps1, aar_state.instance_id, 0, 2_500.0, false)
                .await
                .expect("DPS finishes AAR wave hostiles");
            if w < 9 {
                assert!(matches!(
                    st.progress,
                    HomefrontArchetypeProgress::AbyssalArtifactRecovery { warp_bubble_active: true, current_wave, .. } if current_wave == w + 1
                ), "wave {} must respawn warp bubble", w + 1);
            } else {
                assert!(st.is_objective_complete());
            }
        }
        // Per-wave AAR payouts must credit wallets, journal (9 non-zero rows), and OnAccountChange BEFORE settlement.
        let (v_bal_pre_settle, v_j_pre_settle, d_bal_pre_settle, d_j_pre_settle) = ctx.db.with_snapshot(|snap| {
            let vj: Vec<_> = snap
                .wallet_journal
                .iter()
                .filter(|j| j.character_id == v_cid && j.entry_type == "CorporateRewardPayout")
                .skip(v_j_before)
                .collect();
            let dj: Vec<_> = snap
                .wallet_journal
                .iter()
                .filter(|j| j.character_id == d_cid && j.entry_type == "CorporateRewardPayout")
                .skip(d_j_before)
                .collect();
            assert_eq!(vj.len(), 9, "Venture must receive 9 per-wave AAR payouts");
            assert_eq!(dj.len(), 9, "DPS1 must receive 9 per-wave AAR payouts");
            assert!(vj.iter().all(|j| j.amount > IskCents(0)), "no zero-ISK AAR journal entries");
            assert!(dj.iter().all(|j| j.amount > IskCents(0)), "no zero-ISK AAR journal entries");
            (snap.characters[&v_cid].balance, vj.len(), snap.characters[&d_cid].balance, dj.len())
        });
        assert_eq!(
            v_bal_pre_settle,
            v_bal_before.checked_add(IskCents::from_isk(34_560_000)).unwrap()
        );
        assert_eq!(
            d_bal_pre_settle,
            d_bal_before.checked_add(IskCents::from_isk(34_560_000)).unwrap()
        );
        assert!(ctx.drain_notifications_for_char(v_cid).iter().any(|n| n.event == "OnAccountChange"));
        assert!(ctx.drain_notifications_for_char(d_cid).iter().any(|n| n.event == "OnAccountChange"));

        let aar_pay = complete_homefront_operation_and_pay(&ctx, &dps1, aar_state.instance_id)
            .await
            .expect("complete AAR");
        assert_eq!(aar_pay.total_fleet_isk, 69_120_000);
        // Settlement must grant LP without double-paying already-paid AAR waves or emitting OnAccountChange again.
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.characters[&v_cid].balance, v_bal_pre_settle);
            assert_eq!(snap.characters[&d_cid].balance, d_bal_pre_settle);
            let vj_after = snap
                .wallet_journal
                .iter()
                .filter(|j| j.character_id == v_cid && j.entry_type == "CorporateRewardPayout")
                .count();
            let dj_after = snap
                .wallet_journal
                .iter()
                .filter(|j| j.character_id == d_cid && j.entry_type == "CorporateRewardPayout")
                .count();
            assert_eq!(vj_after, v_j_before + v_j_pre_settle);
            assert_eq!(dj_after, d_j_before + d_j_pre_settle);
        });
        assert!(!ctx.drain_notifications_for_char(v_cid).iter().any(|n| n.event == "OnAccountChange"));
        assert!(!ctx.drain_notifications_for_char(d_cid).iter().any(|n| n.event == "OnAccountChange"));
        assert!(
            !sys_h.remove_warp_bubble(bubble_id).await.unwrap(),
            "AAR completion must already remove warp bubble from SystemHandle"
        );

        // 6. Suspicious Signal (10309): hack 3 arrays then burn 350k relay HP inside vulnerability window (n=2 -> 15,360,000)
        let sig_state = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_309).expect("spawn Suspicious Signal");
        assert_eq!(sig_state.blueprint.archetype, HomefrontArchetype::SuspiciousSignal);
        enter_hf_gate_at_site(&ctx, &venture, sig_state.instance_id).await.unwrap();
        enter_hf_gate_at_site(&ctx, &dps1, sig_state.instance_id).await.unwrap();
        for idx in 0..3 {
            suspicious_signal_hack_array(&ctx, &venture, sig_state.instance_id, idx).unwrap();
        }
        suspicious_signal_attack_relay(&ctx, &dps1, sig_state.instance_id, 350_000.0, 45).unwrap();
        let sig_pay = complete_homefront_operation_and_pay(&ctx, &dps1, sig_state.instance_id)
            .await
            .expect("complete Suspicious Signal");
        assert_eq!(sig_pay.total_fleet_isk, 15_360_000);

        // 7-9. Three-pilot operations (10713 Salvage Research, 10714 Stabilize Rift, 10705 Traffic Stop)
        // Solo (n=1 on opt=3): 12M * (4/5)^2 = 7,680,000
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).unwrap();
        assert_eq!(sal.blueprint.optimal_fleet_size, 3);
        enter_hf_gate_at_site(&ctx, &dps2, sal.instance_id).await.unwrap(); // Coercer T1 dessy
        salvage_research_process_wreck(&ctx, &dps2, sal.instance_id, 30, true).unwrap();
        assert_eq!(complete_homefront_operation_and_pay(&ctx, &dps2, sal.instance_id).await.unwrap().total_fleet_isk, 7_680_000);

        let rift = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_714).unwrap();
        enter_hf_gate_at_site(&ctx, &dps2, rift.instance_id).await.unwrap();
        stabilize_rift_neutralize_arrays(&ctx, &dps2, rift.instance_id, [0.9; 5], 60).unwrap();
        assert_eq!(complete_homefront_operation_and_pay(&ctx, &dps2, rift.instance_id).await.unwrap().total_fleet_isk, 7_680_000);

        let traf = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).unwrap();
        enter_hf_gate_at_site(&ctx, &logi, traf.instance_id).await.unwrap();
        traffic_stop_scan_and_intercept(&ctx, &logi, traf.instance_id, 6, 1, 6_000.0).unwrap();
        assert_eq!(
            complete_homefront_operation_and_pay(&ctx, &logi, traf.instance_id)
                .await
                .expect_err("Traffic Stop must require 9-minute (540s) survival timer")
                .code,
            "ObjectivesIncomplete"
        );
        ctx.db.with_mut_snapshot(|snap| {
            if let HomefrontProgressRecord::TrafficStop {
                survival_elapsed_secs,
                required_survival_secs,
                ..
            } = &mut snap.dungeon_runtime.homefront_runtimes.get_mut(&traf.instance_id).unwrap().progress
            {
                *survival_elapsed_secs = *required_survival_secs;
            }
        });
        assert_eq!(complete_homefront_operation_and_pay(&ctx, &logi, traf.instance_id).await.unwrap().total_fleet_isk, 7_680_000);

        // Optimal 3-pilot Traffic Stop (n=3 on opt=3) -> full 36,000,000 ISK pool after 9-min timer
        for sid in [810_002_i64, 810_003, 810_004] {
            let _ = sys_h.try_update_combat_state(sid, |cs| {
                cs.shield_hp = 5_000_000.0;
                cs.max_shield_hp = 5_000_000.0;
                cs.armor_hp = 5_000_000.0;
                cs.max_armor_hp = 5_000_000.0;
                cs.structure_hp = 5_000_000.0;
                cs.max_structure_hp = 5_000_000.0;
            });
        }
        let traf3 = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).unwrap();
        for s in [&dps2, &logi, &venture] {
            enter_hf_gate_at_site(&ctx, s, traf3.instance_id).await.unwrap();
            record_homefront_combat_and_logistics(&ctx, s, traf3.instance_id, 2_000.0, 0.0).unwrap();
        }
        traffic_stop_scan_and_intercept(&ctx, &logi, traf3.instance_id, 6, 0, 2_000.0).unwrap();
        sys_h.step_manual(539.0).await.unwrap();
        ctx.advance_secs(539);
        tick_homefront_operations_sync(&ctx);
        assert!(!get_homefront_runtime_record(&ctx, traf3.instance_id).unwrap().completed);
        sys_h.step_manual(1.0).await.unwrap();
        ctx.advance_secs(1);
        tick_homefront_operations_sync(&ctx);
        assert!(get_homefront_runtime_record(&ctx, traf3.instance_id).unwrap().completed);

        // Traffic Stop live smuggler escape & warp scramble prevention:
        // Scrambled smugglers stay pinned across checkpoints; unscrambled smugglers escape & fail at 5.
        let traf_esc = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).unwrap();
        enter_hf_gate_at_site(&ctx, &logi, traf_esc.instance_id).await.unwrap();
        let first_smuggler = match &get_homefront_runtime_record(&ctx, traf_esc.instance_id).unwrap().progress {
            HomefrontProgressRecord::TrafficStop { smuggler_ball_ids, .. } => smuggler_ball_ids[0],
            other => panic!("expected TrafficStop, got {other:?}"),
        };
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        sys_h.set_warp_scramble_strength(first_smuggler, 2).await.unwrap();
        for dt_step in [90_u64, 75, 75, 75, 75] {
            sys_h.step_manual(dt_step as f64).await.unwrap();
            ctx.advance_secs(dt_step);
            tick_homefront_operations_sync(&ctx);
        }
        let esc_rec = get_homefront_runtime_record(&ctx, traf_esc.instance_id).unwrap();
        assert!(esc_rec.failed, "5 unscrambled smuggler escapes must fail Traffic Stop");
        match &esc_rec.progress {
            HomefrontProgressRecord::TrafficStop { smugglers_escaped, smuggler_ball_ids, .. } => {
                assert_eq!(*smugglers_escaped, 5);
                assert!(smuggler_ball_ids.contains(&first_smuggler), "scrambled smuggler must remain pinned while others escaped");
            }
            other => panic!("expected TrafficStop, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn homefront_five_pilot_role_cap_and_leecher_dilution_in_runtime() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).unwrap();

        let mut contributors = Vec::new();
        for idx in 0..12_i64 {
            let ship_tid = if idx == 0 { 649 } else { 621 };
            let s = seed_hf_pilot(
                &ctx,
                7200 + idx as u64,
                920_000 + idx,
                820_000 + idx,
                ship_tid,
                sys_id,
                &[],
            )
            .await;
            enter_hf_gate_at_site(&ctx, &s, raid.instance_id).await.unwrap();
            contributors.push(s);
        }
        // Pilot 13 enters gate but remains idle (zero contribution -> leecher exclusion)
        let leecher = seed_hf_pilot(&ctx, 7299, 920_099, 820_099, 597, sys_id, &[]).await;
        enter_hf_gate_at_site(&ctx, &leecher, raid.instance_id).await.unwrap();

        for _ in 0..4 {
            raid_tackle_and_destroy_hauler(&ctx, &contributors[1], raid.instance_id, true, 3_000.0).unwrap();
            raid_deliver_cargo_to_freighter(&ctx, &contributors[0], raid.instance_id).unwrap();
        }
        for c in &contributors[2..] {
            record_homefront_combat_and_logistics(&ctx, c, raid.instance_id, 1_500.0, 0.0).unwrap();
        }

        // Concurrent completion calls (TOCTOU guard): only ONE succeeds, zero double-payout.
        let (res_a, res_b) = tokio::join!(
            complete_homefront_operation_and_pay(&ctx, &contributors[0], raid.instance_id),
            complete_homefront_operation_and_pay(&ctx, &contributors[1], raid.instance_id),
        );
        let (summary, dup_err) = match (res_a, res_b) {
            (Ok(s), Err(e)) | (Err(e), Ok(s)) => (s, e),
            other => panic!("expected exactly one Ok and one Err on concurrent settlement, got {other:?}"),
        };
        assert_eq!(dup_err.code, "SiteAlreadyCompleted");
        assert_eq!(summary.optimal_fleet_size, 5);
        assert_eq!(summary.max_payout_pilots, 10);
        assert_eq!(summary.eligible_pilot_count, 10);
        // Fleet pool MUST cap at 5 * 15M = 75M (diluted to 7.5M across first 10; pilots 11..12 + leecher get 0)
        assert_eq!(summary.total_fleet_isk, 75_000_000);
        let paid_count = summary.payouts.iter().filter(|p| p.isk == 7_500_000).count();
        let zero_count = summary.payouts.iter().filter(|p| !p.eligible && p.isk == 0).count();
        assert_eq!(paid_count, 10);
        assert_eq!(zero_count, 3);
        let leecher_payout = summary
            .payouts
            .iter()
            .find(|p| p.character_id == 920_099)
            .unwrap();
        assert!(!leecher_payout.eligible && leecher_payout.isk == 0 && leecher_payout.lp == 0);
    }

    #[tokio::test]
    async fn homefront_sqlite_reload_mid_operation_and_isolated_server_contexts() {
        let sde = super::shared_sde();
        let sys_id: SolarSystemId = 30_000_142;
        let tmp_db = std::env::temp_dir().join(format!(
            "evomu_hf_reload_{}_{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&tmp_db);

        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let repo1 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("open sqlite repo1"));
        repo1.with_mut_snapshot(|snap| {
            let mut ch = template_ch.clone();
            ch.character_id = 90_000_001;
            snap.characters.insert(90_000_001, ch);
        });
        let ctx1 = ServerContext::with_sde_and_repository(sde.clone(), repo1.clone());
        ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

        let tayra = seed_hf_pilot(&ctx1, 7501, 950_001, 850_001, 649, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx1, sys_id, 10_347).unwrap();
        enter_hf_gate_at_site(&ctx1, &tayra, raid.instance_id).await.unwrap();
        for _ in 0..2 {
            raid_tackle_and_destroy_hauler(&ctx1, &tayra, raid.instance_id, true, 3_000.0).unwrap();
            raid_deliver_cargo_to_freighter(&ctx1, &tayra, raid.instance_id).unwrap();
        }

        // Completely separate ServerContext must NOT share any static OnceLock state
        let isolated_ctx = fresh_homefront_ctx();
        assert!(
            get_homefront_runtime_state(&isolated_ctx, raid.instance_id).is_none(),
            "unrelated ServerContext must not see ctx1 Homefront state"
        );
        drop(ctx1);
        drop(repo1);

        // Reopen SQLite into fresh ServerContext mid-operation and finish remaining 2 deliveries
        let repo2 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("reopen sqlite repo2"));
        let ctx2 = ServerContext::with_sde_and_repository(sde, repo2);
        ctx2.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_120)));

        let reloaded = get_homefront_runtime_state(&ctx2, raid.instance_id)
            .expect("SQLite reload must preserve active HomefrontRuntimeRecord");
        assert!(reloaded.started);
        assert!(matches!(
            reloaded.progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 2, required_deliveries: 4, .. }
        ));
        for _ in 0..2 {
            raid_tackle_and_destroy_hauler(&ctx2, &tayra, raid.instance_id, true, 3_000.0).unwrap();
            raid_deliver_cargo_to_freighter(&ctx2, &tayra, raid.instance_id).unwrap();
        }
        let settled = complete_homefront_operation_and_pay(&ctx2, &tayra, raid.instance_id)
            .await
            .expect("complete Raid after SQLite reload");
        // (4/5)^4 * 15,000,000 = 6,144,000
        assert_eq!(settled.total_fleet_isk, 6_144_000);
        let _ = std::fs::remove_file(&tmp_db);
    }

    #[tokio::test]
    async fn homefront_aar_skipped_wave_recovery_and_evacuation_window() {
        use crate::services::pve_homefront_sites::{
            get_homefront_runtime_state, tick_homefront_operations_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let ctx = fresh_homefront_ctx();
        let sys_id = 30_000_142_u32;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot = seed_hf_pilot(&ctx, 7601, 960_001, 860_001, 32_880, sys_id, &[483]).await;
        let _ = sys_h.try_update_combat_state(860_001, |cs| {
            cs.shield_hp = 5_000_000.0;
            cs.max_shield_hp = 5_000_000.0;
            cs.armor_hp = 5_000_000.0;
            cs.max_armor_hp = 5_000_000.0;
            cs.structure_hp = 5_000_000.0;
            cs.max_structure_hp = 5_000_000.0;
        });

        // Part A: 60s AAR evacuation window counts down after setup_remaining_secs reaches 0,
        // then spawns Basileus (77_702) and Abyssal Artifact Cache (77_727) into SystemHandle.
        let aar1 = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR #1");
        enter_hf_gate_at_site(&ctx, &pilot, aar1.instance_id)
            .await
            .expect("enter AAR #1");
        sys_h.step_manual(90.0).await.unwrap();
        ctx.advance_secs(90);
        tick_homefront_operations_sync(&ctx);
        for _ in 1..=9_u8 {
            abyssal_clear_wave(&ctx, &pilot, aar1.instance_id, 324, 2_500.0, true)
                .await
                .expect("clear AAR wave");
        }
        ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&aar1.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::AbyssalArtifactRecovery {
                    evacuation_active,
                    extraction_window_secs,
                    basileus_spawned,
                    waves_paid_mask,
                    ..
                } => {
                    assert!(*evacuation_active);
                    assert_eq!(*extraction_window_secs, 60);
                    assert!(!*basileus_spawned);
                    assert_eq!(*waves_paid_mask, 0x01FF);
                }
                other => panic!("expected AAR record, got {other:?}"),
            }
        });
        sys_h.step_manual(30.0).await.unwrap();
        ctx.advance_secs(30);
        tick_homefront_operations_sync(&ctx);
        assert!(matches!(
            get_homefront_runtime_state(&ctx, aar1.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::AbyssalArtifactRecovery {
                extraction_window_secs: 30,
                ..
            }
        ));
        sys_h.step_manual(30.0).await.unwrap();
        ctx.advance_secs(30);
        tick_homefront_operations_sync(&ctx);
        let (basileus_id_opt, cache_id_opt) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&aar1.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::AbyssalArtifactRecovery {
                    basileus_spawned,
                    cache_ball_id,
                    extraction_window_secs,
                    ..
                } => {
                    assert!(*basileus_spawned);
                    assert_eq!(*extraction_window_secs, 0);
                    (
                        rec.spawned_ball_ids.first().copied(),
                        *cache_ball_id,
                    )
                }
                other => panic!("expected AAR record, got {other:?}"),
            }
        });
        assert!(basileus_id_opt.is_some());
        let cache_id = cache_id_opt.expect("Abyssal Cache ball ID must be recorded");
        let cache_ball = sys_h
            .get_ball_snapshot(cache_id)
            .await
            .unwrap()
            .expect("Abyssal Cache ball must exist in SystemHandle")
            .1;
        assert_eq!(cache_ball.type_id, 77_727);
        let has_basileus = {
            let view = sys_h.view();
            view.balls.values().any(|b| b.type_id == 77_702)
        };
        assert!(has_basileus, "Basileus (77_702) must spawn when extraction window expires");
        let pay1 = complete_homefront_operation_and_pay(&ctx, &pilot, aar1.instance_id)
            .await
            .expect("complete AAR #1");
        assert_eq!(pay1.total_fleet_isk, 27_648_000);

        // Part B: Wave timeout with unmined Mutanite must FAIL immediately (both Wave 2 and Wave 9)
        // and completion settlement must NEVER pay retroactive skipped-wave ISK (`(0, 1)`).
        let pilot2 = seed_hf_pilot(&ctx, 7602, 960_002, 860_002, 32_880, sys_id, &[483]).await;
        let _ = sys_h.try_update_combat_state(860_002, |cs| {
            cs.shield_hp = 5_000_000.0;
            cs.max_shield_hp = 5_000_000.0;
            cs.armor_hp = 5_000_000.0;
            cs.max_armor_hp = 5_000_000.0;
            cs.structure_hp = 5_000_000.0;
            cs.max_structure_hp = 5_000_000.0;
        });
        let aar2 = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR #2");
        enter_hf_gate_at_site(&ctx, &pilot2, aar2.instance_id)
            .await
            .expect("enter AAR #2");
        abyssal_clear_wave(&ctx, &pilot2, aar2.instance_id, 324, 2_500.0, true)
            .await
            .expect("wave 1 pays bit 0 (2,048,000 ISK)");
        let (setup2, wave2_limit) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&aar2.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::AbyssalArtifactRecovery {
                    current_wave,
                    setup_remaining_secs,
                    wave_time_remaining_secs,
                    mutanite_units_remaining,
                    ..
                } => {
                    assert_eq!(*current_wave, 2);
                    assert!(*mutanite_units_remaining > 0);
                    (*setup_remaining_secs, *wave_time_remaining_secs)
                }
                other => panic!("expected AAR record, got {other:?}"),
            }
        });
        let _ = ctx.drain_notifications_for_char(960_002);
        if setup2 > 0 {
            sys_h.step_manual(setup2 as f64).await.unwrap();
            ctx.advance_secs(setup2);
            tick_homefront_operations_sync(&ctx);
        }
        sys_h.step_manual(wave2_limit as f64).await.unwrap();
        ctx.advance_secs(wave2_limit);
        tick_homefront_operations_sync(&ctx);
        let aar2_after = get_homefront_runtime_record(&ctx, aar2.instance_id).unwrap();
        assert!(aar2_after.failed, "AAR Wave 2 timeout with unmined Mutanite must fail immediately");
        assert!(!aar2_after.completed);
        assert!(
            aar2_after
                .failure_reason
                .as_deref()
                .is_some_and(|r| r.contains("wave 2 timed out")),
            "unexpected failure reason: {:?}",
            aar2_after.failure_reason
        );
        ctx.db.with_snapshot(|snap| {
            assert_eq!(
                snap.characters[&960_002].balance,
                IskCents::from_isk(3_048_000),
                "timed-out AAR must retain only Wave 1 live payout (2,048,000) and pay zero extra"
            );
        });

        // Wave 9 timeout must ALSO fail immediately, and final completion pays 0 retroactive ISK.
        let pilot3 = seed_hf_pilot(&ctx, 7603, 960_003, 860_003, 32_880, sys_id, &[483]).await;
        let aar3 = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR #3");
        enter_hf_gate_at_site(&ctx, &pilot3, aar3.instance_id)
            .await
            .expect("enter AAR #3");
        for _ in 1..=8_u8 {
            abyssal_clear_wave(&ctx, &pilot3, aar3.instance_id, 324, 2_500.0, true)
                .await
                .expect("waves 1..8 cleared live");
        }
        let (setup9, wave9_limit) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&aar3.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::AbyssalArtifactRecovery {
                    current_wave,
                    setup_remaining_secs,
                    wave_time_remaining_secs,
                    mutanite_units_remaining,
                    ..
                } => {
                    assert_eq!(*current_wave, 9);
                    assert!(*mutanite_units_remaining > 0);
                    (*setup_remaining_secs, *wave_time_remaining_secs)
                }
                other => panic!("expected AAR record, got {other:?}"),
            }
        });
        if setup9 > 0 {
            sys_h.step_manual(setup9 as f64).await.unwrap();
            ctx.advance_secs(setup9);
            tick_homefront_operations_sync(&ctx);
        }
        sys_h.step_manual(wave9_limit as f64).await.unwrap();
        ctx.advance_secs(wave9_limit);
        tick_homefront_operations_sync(&ctx);
        let aar3_after = get_homefront_runtime_record(&ctx, aar3.instance_id).unwrap();
        assert!(aar3_after.failed, "AAR Wave 9 timeout with unmined Mutanite must fail immediately");
        assert!(!aar3_after.completed);
        assert!(
            aar3_after
                .failure_reason
                .as_deref()
                .is_some_and(|r| r.contains("wave 9 timed out")),
            "unexpected failure reason: {:?}",
            aar3_after.failure_reason
        );

        let pilot4 = seed_hf_pilot(&ctx, 7604, 960_004, 860_004, 32_880, sys_id, &[483]).await;
        let aar4 = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR #4");
        enter_hf_gate_at_site(&ctx, &pilot4, aar4.instance_id)
            .await
            .expect("enter AAR #4");
        abyssal_clear_wave(&ctx, &pilot4, aar4.instance_id, 324, 2_500.0, true)
            .await
            .expect("wave 1 paid");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap.dungeon_runtime.homefront_runtimes.get_mut(&aar4.instance_id).unwrap();
            if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                current_wave,
                mutanite_units_remaining,
                wave_hostiles_remaining,
                warp_bubble_active,
                evacuation_active,
                basileus_spawned,
                cache_ball_id,
                ..
            } = &mut rec.progress
            {
                *current_wave = 9;
                *mutanite_units_remaining = 0;
                *wave_hostiles_remaining = 0;
                *warp_bubble_active = false;
                *evacuation_active = true;
                *basileus_spawned = true;
                *cache_ball_id = None;
            }
        });
        let _ = ctx.drain_notifications_for_char(960_004);
        let _pay4 = complete_homefront_operation_and_pay(&ctx, &pilot4, aar4.instance_id)
            .await
            .expect("AAR completion settles");
        ctx.db.with_snapshot(|snap| {
            assert_eq!(
                snap.characters[&960_004].balance,
                IskCents::from_isk(3_048_000),
                "AAR completion must NEVER pay retroactive ISK for skipped/unmined waves"
            );
        });
    }

    #[tokio::test]
    async fn homefront_r14_tidi_sim_clock_and_cold_system_timer_behaviour() {
        use crate::services::pve_homefront_sites::{
            get_homefront_runtime_record, tick_homefront_operations_sync,
        };
        use crate::services::serverops_cluster::set_system_tidi_factor;
        use eve_db::{HomefrontBlueprintRecord, HomefrontProgressRecord, HomefrontRuntimeRecord};

        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;

        // 1. Cold system (`get_handle(sys_id).is_none()`): ticks must not wake the system or advance `elapsed_sim_secs`.
        let cold_inst_id = 990_001_i64;
        let now0 = ctx.now_unix();
        ctx.db.with_mut_snapshot(|snap| {
            snap.dungeon_runtime.homefront_runtimes.insert(
                cold_inst_id,
                HomefrontRuntimeRecord {
                    blueprint: HomefrontBlueprintRecord {
                        dungeon_id: 10_347,
                        dungeon_name: "ColdRaid".into(),
                        time_limit_secs: 900,
                        ..Default::default()
                    },
                    solar_system_id: sys_id,
                    instance_id: cold_inst_id,
                    started: true,
                    started_at_sec: now0,
                    last_tick_sec: now0,
                    expires_at_sec: now0 + 900,
                    sim_clock_initialized: true,
                    progress: HomefrontProgressRecord::default(),
                    ..Default::default()
                },
            );
        });
        assert!(ctx.systems.get_handle(sys_id).is_none());
        for _ in 0..3 {
            ctx.advance_secs(500);
            tick_homefront_operations_sync(&ctx);
            assert!(
                ctx.systems.get_handle(sys_id).is_none(),
                "multiple cold Homefront ticks across >time_limit_secs wall advance must never get_or_spawn a cold solar system"
            );
            let cold_after = get_homefront_runtime_record(&ctx, cold_inst_id).unwrap();
            assert_eq!(cold_after.elapsed_sim_secs, 0.0);
            assert!(!cold_after.failed);
            assert!(cold_after.sim_clock_initialized);
        }

        // Cold expiration despawn must fail cleanly without waking the cold solar system (`despawn_homefront_balls_db`).
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&cold_inst_id)
                .unwrap();
            rec.elapsed_sim_secs = rec.blueprint.time_limit_secs as f64;
            rec.spawned_ball_ids.push(99_990_001);
        });
        tick_homefront_operations_sync(&ctx);
        assert!(
            ctx.systems.get_handle(sys_id).is_none(),
            "despawn_homefront_balls_db must never wake a cold solar system"
        );
        let cold_expired = get_homefront_runtime_record(&ctx, cold_inst_id).unwrap();
        assert!(cold_expired.failed);

        // 2. Live site at TiDi = 0.25: 100 wall seconds advance `elapsed_sim_secs` by ~25s, then expire cleanly on remaining sim time.
        let pilot = seed_hf_pilot(&ctx, 7701, 970_101, 870_101, 649, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).unwrap();
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("enter Raid site");
        let sys_h = ctx.systems.get_handle(sys_id).expect("awake system after gate entry");
        let applied = set_system_tidi_factor(&ctx, sys_id, 0.25);
        assert!((applied - 0.25).abs() < 1e-9);

        for _ in 0..100 {
            sys_h.step_manual(1.0).await.unwrap();
            ctx.advance_secs(1);
            tick_homefront_operations_sync(&ctx);
        }

        let mid = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(
            (mid.elapsed_sim_secs - 25.0).abs() < 1e-6,
            "100 wall ticks at TiDi=0.25 must advance elapsed_sim_secs by ~25.0s, got {}",
            mid.elapsed_sim_secs
        );
        assert!(!mid.failed);
        let expected_rem = mid.blueprint.time_limit_secs.saturating_sub(25);
        assert_eq!(mid.expires_at_sec, ctx.now_unix() + expected_rem);
        match &mid.progress {
            HomefrontProgressRecord::Raid { haulers_escaped, .. } => {
                assert_eq!(
                    *haulers_escaped, 0,
                    "Raid 90s sim escape timer must not fire at 25s sim elapsed (100s wall)"
                );
            }
            other => panic!("expected Raid progress, got {other:?}"),
        }

        // Advance remaining sim time up to 1s before limit -> still active; final 4 wall secs (+1s sim) -> expires cleanly.
        let rem_sim_before_last = (mid.blueprint.time_limit_secs as f64) - mid.elapsed_sim_secs - 1.0;
        let wall_before_last = rem_sim_before_last * 4.0;
        sys_h.step_manual(wall_before_last).await.unwrap();
        ctx.advance_secs(wall_before_last.round() as u64);
        tick_homefront_operations_sync(&ctx);
        assert!(
            !get_homefront_runtime_record(&ctx, raid.instance_id)
                .unwrap()
                .failed,
            "Homefront site must remain active with 1 sim second remaining"
        );

        sys_h.step_manual(4.0).await.unwrap();
        ctx.advance_secs(4);
        tick_homefront_operations_sync(&ctx);
        let expired = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(
            expired.failed,
            "Homefront site must expire cleanly once elapsed_sim_secs reaches time_limit_secs"
        );
        assert!(
            expired.elapsed_sim_secs + 1e-9 >= expired.blueprint.time_limit_secs as f64,
            "elapsed_sim_secs ({}) must reach time_limit_secs ({})",
            expired.elapsed_sim_secs,
            expired.blueprint.time_limit_secs,
        );
        assert_eq!(
            record_homefront_combat_and_logistics(&ctx, &pilot, raid.instance_id, 500.0, 0.0)
                .unwrap_err()
                .code,
            "OperationTimedOut"
        );
    }

    #[tokio::test]
    async fn homefront_rt36_sqlite_restart_preserves_progress_sim_clock_and_rebuilds_pocket() {
        use crate::services::pve_homefront_sites::{
            ensure_homefront_outer_entries_sync, get_homefront_runtime_record,
            on_homefront_entity_destroyed_core, tick_homefront_operations_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let sde = super::shared_sde();
        let sys_id: SolarSystemId = 30_000_142;
        let tmp_db = std::env::temp_dir().join(format!(
            "evomu_hf_rt36_{}_{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&tmp_db);

        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let repo1 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("open sqlite repo1"));
        repo1.with_mut_snapshot(|snap| {
            let mut ch = template_ch.clone();
            ch.character_id = 90_000_001;
            snap.characters.insert(90_000_001, ch);
        });
        let ctx1 = ServerContext::with_sde_and_repository(sde.clone(), repo1.clone());
        ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

        let pilot_id = 950_901_i64;
        let tayra = seed_hf_pilot(&ctx1, 7702, pilot_id, 850_901, 649, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx1, sys_id, 10_347).unwrap();
        enter_hf_gate_at_site(&ctx1, &tayra, raid.instance_id)
            .await
            .expect("enter Raid site before restart");
        record_homefront_combat_and_logistics(&ctx1, &tayra, raid.instance_id, 7_500.0, 0.0)
            .expect("record partial damage");

        let sys_h1 = ctx1.systems.get_or_spawn(sys_id);
        sys_h1.step_manual(120.0).await.unwrap();
        ctx1.advance_secs(120);
        tick_homefront_operations_sync(&ctx1);

        let h_live = match &get_homefront_runtime_record(&ctx1, raid.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id: Some(hid),
                ..
            } => *hid,
            other => panic!("expected active Raid hauler, got {other:?}"),
        };
        sys_h1.set_warp_scramble_strength(h_live, 3).await.unwrap();
        let _ = on_homefront_entity_destroyed_core(
            &ctx1.systems,
            &ctx1.db,
            &ctx1.sde,
            sys_id,
            h_live,
            Some(pilot_id),
        )
        .await;

        let pre_restart = get_homefront_runtime_record(&ctx1, raid.instance_id).unwrap();
        assert!((pre_restart.elapsed_sim_secs - 120.0).abs() < 1e-6);
        let time_limit = pre_restart.blueprint.time_limit_secs;
        let (pre_freighter, pre_depot, pre_hauler2, pre_crate) = match &pre_restart.progress {
            HomefrontProgressRecord::Raid {
                freighter_ball_id,
                delivery_depot_ball_id,
                active_hauler_ball_id: Some(h2),
                dropped_crate_ball_ids,
                haulers_destroyed,
                cargo_dropped,
                ..
            } => {
                assert_eq!(*haulers_destroyed, 1);
                assert_eq!(*cargo_dropped, 1);
                (
                    *freighter_ball_id,
                    *delivery_depot_ball_id,
                    *h2,
                    dropped_crate_ball_ids[0],
                )
            }
            other => panic!("expected Raid progress pre-restart, got {other:?}"),
        };
        let pre_damage = pre_restart.contributions[&pilot_id].damage_dealt;

        drop(sys_h1);
        drop(ctx1);
        drop(repo1);

        // Simulate server downtime of +3,600s (> time_limit_secs) and reopen SQLite into fresh context.
        let repo2 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("reopen sqlite repo2"));
        let ctx2 = ServerContext::with_sde_and_repository(sde, repo2);
        ctx2.set_clock(Arc::new(VirtualServerClock::with_fixed_base(
            1_775_400_120 + 3_600.max(time_limit + 600),
        )));

        // Cold ticks must neither fail the site nor advance `elapsed_sim_secs`.
        tick_homefront_operations_sync(&ctx2);
        assert!(ctx2.systems.get_handle(sys_id).is_none());
        let cold_reopened = get_homefront_runtime_record(&ctx2, raid.instance_id).unwrap();
        assert!(!cold_reopened.failed);
        assert!((cold_reopened.elapsed_sim_secs - 120.0).abs() < 1e-6);

        // Wake the system and run outer-entry + tick reconciliation.
        let sys_h2 = ctx2.systems.get_or_spawn(sys_id);
        ensure_homefront_outer_entries_sync(&ctx2, Some(sys_id), Some(raid.instance_id));
        tick_homefront_operations_sync(&ctx2);

        let post_wake = get_homefront_runtime_record(&ctx2, raid.instance_id).unwrap();
        assert!(
            !post_wake.failed,
            "RT-36 wake after >time_limit_secs wall downtime must not fail active Homefront site"
        );
        assert!(
            (post_wake.elapsed_sim_secs - 120.0).abs() < 1e-6,
            "RT-36 must preserve elapsed_sim_secs across restart (got {})",
            post_wake.elapsed_sim_secs
        );
        assert_eq!(post_wake.last_sim_elapsed_secs, Some(0.0));
        assert!(post_wake.entered_pilots.contains_key(&pilot_id));
        assert_eq!(post_wake.contributions[&pilot_id].damage_dealt, pre_damage);
        match &post_wake.progress {
            HomefrontProgressRecord::Raid {
                haulers_destroyed,
                cargo_dropped,
                ..
            } => {
                assert_eq!(*haulers_destroyed, 1);
                assert_eq!(*cargo_dropped, 1);
            }
            other => panic!("expected Raid progress after wake, got {other:?}"),
        }

        assert!(
            ctx2.db.with_snapshot(|s| s.items.contains_key(&pre_crate)),
            "RT-36 persisted crate {pre_crate} must remain in snap.items after SQLite restart (dropped_crate_ball_ids={:?})",
            match &post_wake.progress {
                HomefrontProgressRecord::Raid { dropped_crate_ball_ids, .. } => dropped_crate_ball_ids.clone(),
                _ => Vec::new(),
            }
        );
        let view2 = sys_h2.view();
        for expected_ball in [
            post_wake.outer_beacon_ball_id,
            post_wake.outer_gate_ball_id,
            pre_freighter,
            pre_depot,
            pre_hauler2,
            pre_crate,
        ] {
            assert!(
                view2.balls.contains_key(&expected_ball),
                "RT-36 wake must rebuild missing Homefront ball {expected_ball}"
            );
        }
        let depot_cs = view2
            .combat_states
            .get(&pre_depot)
            .expect("reconciled Raid delivery depot must have CombatState");
        assert!(
            depot_cs.is_tethered,
            "RT-36 wake must preserve Raid delivery depot is_tethered invulnerability"
        );
        assert!(
            (depot_cs.structure_hp - 5_000.0).abs() < 1e-6,
            "RT-36 wake must preserve Raid delivery depot 5,000 HP (got {})",
            depot_cs.structure_hp
        );
        assert!(
            ctx2.systems.is_special_site_ball_spawned(sys_id, pre_depot),
            "RT-36 wake must claim Raid delivery depot as special-site ball"
        );
        assert!(
            ctx2.systems.is_special_site_ball_spawned(sys_id, pre_crate),
            "RT-36 wake must claim persisted Raid crate as special-site ball"
        );

        // BF-HF-DECAY-01: Live clock advance + background cluster tick after >=3,600s restart must
        // never sweep active Homefront Raid depot, dropped crate, or crate mission cargo.
        ctx2.advance_secs(1);
        crate::sp6_lifecycle::tick_background_cluster(&ctx2).await;
        ctx2.db.with_snapshot(|s| {
            assert!(
                s.items.contains_key(&pre_depot),
                "Raid delivery depot {pre_depot} must survive live background tick after >=3,600s restart"
            );
            assert!(
                s.items.contains_key(&pre_crate),
                "Dropped Raid crate {pre_crate} must survive live background tick after >=3,600s restart"
            );
            assert!(
                s.items.values().any(|it| {
                    it.location_id == pre_crate
                        && it.type_id == HOMEFRONT_RAID_CRATE_TYPE_ID
                        && it.quantity > 0
                }),
                "Mission cargo inside dropped Raid crate {pre_crate} must survive background tick"
            );
        });
        let view_post_bg = sys_h2.view();
        assert!(view_post_bg.balls.contains_key(&pre_depot));
        assert!(view_post_bg.balls.contains_key(&pre_crate));

        drop(sys_h2);
        drop(ctx2);
        let _ = std::fs::remove_file(&tmp_db);
    }

    #[tokio::test]
    async fn homefront_gate_activation_timeout_commits_failure_and_despawns_balls() {
        use crate::services::pve_homefront_sites::get_homefront_runtime_record;

        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let pilot1 = seed_hf_pilot(&ctx, 7711, 970_201, 870_201, 649, sys_id, &[]).await;
        let pilot2 = seed_hf_pilot(&ctx, 7712, 970_202, 870_202, 621, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).unwrap();

        enter_hf_gate_at_site(&ctx, &pilot1, raid.instance_id)
            .await
            .expect("first pilot enters site before timeout");
        let pre_timeout = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(!pre_timeout.spawned_ball_ids.is_empty());

        let sys_h = ctx.systems.get_handle(sys_id).expect("awake system");
        let past_limit = pre_timeout.blueprint.time_limit_secs as f64 + 10.0;
        sys_h.step_manual(past_limit).await.unwrap();
        assert!(
            !get_homefront_runtime_record(&ctx, raid.instance_id).unwrap().failed,
            "precondition: site must still be un-failed before gate activation"
        );

        // Second pilot triggers timeout check directly inside activate_homefront_acceleration_gate
        // without running tick_homefront_operations_sync first.
        let gate_err = enter_hf_gate_at_site(&ctx, &pilot2, raid.instance_id)
            .await
            .expect_err("expired gate activation must return OperationTimedOut");
        assert_eq!(gate_err.code, "OperationTimedOut");

        let post_timeout = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(
            post_timeout.failed,
            "OperationTimedOut from activate_homefront_acceleration_gate must commit rec.failed = true (not roll back)"
        );
        assert!(post_timeout.failure_reason.is_some());
        assert!(
            (post_timeout.elapsed_sim_secs - pre_timeout.blueprint.time_limit_secs as f64).abs()
                < 1e-6,
            "elapsed_sim_secs must commit at time_limit_secs ({}), got {}",
            pre_timeout.blueprint.time_limit_secs,
            post_timeout.elapsed_sim_secs
        );

        let view = sys_h.view();
        for bid in pre_timeout
            .spawned_ball_ids
            .iter()
            .copied()
            .chain([pre_timeout.outer_beacon_ball_id, pre_timeout.outer_gate_ball_id])
        {
            assert!(
                !view.balls.contains_key(&bid),
                "timed-out gate rejection must despawn Homefront ball {bid}"
            );
        }
    }

    #[tokio::test]
    async fn homefront_live_reconciliation_preserves_elapsed_sim_time_on_non_restarted_system() {
        use crate::services::pve_homefront_sites::{
            get_homefront_runtime_record, raid_tackle_and_destroy_hauler,
            tick_homefront_operations_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let pilot = seed_hf_pilot(&ctx, 7721, 970_301, 870_301, 649, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).unwrap();
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("enter Raid site");

        let sys_h = ctx.systems.get_handle(sys_id).expect("awake system");
        sys_h.step_manual(20.0).await.unwrap();
        ctx.advance_secs(20);
        tick_homefront_operations_sync(&ctx);

        let mid = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!((mid.elapsed_sim_secs - 20.0).abs() < 1e-6);
        assert_eq!(mid.last_sim_elapsed_secs, Some(20.0));

        // Step live sim clock without restarting, then allocate a replacement Raid hauler in DB
        // without spawning its ball so the next tick exercises live pocket reconciliation first.
        sys_h.step_manual(15.0).await.unwrap();
        raid_tackle_and_destroy_hauler(&ctx, &pilot, raid.instance_id, true, 1_000.0)
            .expect("raid_tackle_and_destroy_hauler advances active_hauler_ball_id");
        let new_hauler_id = match &get_homefront_runtime_record(&ctx, raid.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id: Some(hid),
                ..
            } => *hid,
            other => panic!("expected replacement hauler id, got {other:?}"),
        };
        assert!(!sys_h.view().balls.contains_key(&new_hauler_id));

        tick_homefront_operations_sync(&ctx);

        let post = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(
            (post.elapsed_sim_secs - 35.0).abs() < 1e-6,
            "live non-restarted reconciliation must NOT erase elapsed sim delta (expected 35.0, got {})",
            post.elapsed_sim_secs
        );
        assert_eq!(post.last_sim_elapsed_secs, Some(35.0));
        assert!(
            sys_h.view().balls.contains_key(&new_hauler_id),
            "reconciliation must spawn the missing replacement Raid hauler ball"
        );
    }

    #[tokio::test]
    async fn homefront_rt36_rebuilds_aar_basileus_when_cache_destroyed_before_restart() {
        use crate::services::pve_homefront_sites::{
            ensure_homefront_outer_entries_sync, get_homefront_runtime_record,
            on_homefront_entity_destroyed_core, tick_homefront_operations_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let sde = super::shared_sde();
        let sys_id: SolarSystemId = 30_000_142;
        let tmp_db = std::env::temp_dir().join(format!(
            "evomu_hf_rt36_basileus_{}_{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&tmp_db);

        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let repo1 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("open sqlite repo1"));
        repo1.with_mut_snapshot(|snap| {
            let mut ch = template_ch.clone();
            ch.character_id = 90_000_001;
            snap.characters.insert(90_000_001, ch);
        });
        let ctx1 = ServerContext::with_sde_and_repository(sde.clone(), repo1.clone());
        ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

        let pilot_id = 970_302_i64;
        let pilot = seed_hf_pilot(&ctx1, 7722, pilot_id, 870_302, 32_880, sys_id, &[483]).await;
        let sys_h1 = ctx1.systems.get_or_spawn(sys_id);
        let _ = sys_h1.try_update_combat_state(870_302, |cs| {
            cs.shield_hp = 5_000_000.0;
            cs.max_shield_hp = 5_000_000.0;
            cs.armor_hp = 5_000_000.0;
            cs.max_armor_hp = 5_000_000.0;
            cs.structure_hp = 5_000_000.0;
            cs.max_structure_hp = 5_000_000.0;
        });

        let aar = spawn_homefront_site_for_dungeon(&ctx1, sys_id, 10_346).unwrap();
        enter_hf_gate_at_site(&ctx1, &pilot, aar.instance_id)
            .await
            .expect("enter AAR site");
        sys_h1.step_manual(90.0).await.unwrap();
        ctx1.advance_secs(90);
        tick_homefront_operations_sync(&ctx1);
        for _ in 1..=9_u8 {
            abyssal_clear_wave(&ctx1, &pilot, aar.instance_id, 324, 2_500.0, true)
                .await
                .expect("clear AAR wave");
        }
        sys_h1.step_manual(60.0).await.unwrap();
        ctx1.advance_secs(60);
        tick_homefront_operations_sync(&ctx1);

        let (basileus_id, cache_id) = match &get_homefront_runtime_record(&ctx1, aar.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::AbyssalArtifactRecovery {
                basileus_spawned: true,
                basileus_ball_id: Some(bid),
                cache_ball_id: Some(cid),
                ..
            } => (*bid, *cid),
            other => panic!("expected live AAR Basileus and Cache, got {other:?}"),
        };
        let _ = on_homefront_entity_destroyed_core(
            &ctx1.systems,
            &ctx1.db,
            &ctx1.sde,
            sys_id,
            cache_id,
            Some(pilot_id),
        )
        .await;
        let pre_restart = get_homefront_runtime_record(&ctx1, aar.instance_id).unwrap();
        assert!(!pre_restart.completed && !pre_restart.failed);
        let pre_elapsed = pre_restart.elapsed_sim_secs;

        drop(sys_h1);
        drop(ctx1);
        drop(repo1);

        let repo2 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("reopen sqlite repo2"));
        let ctx2 = ServerContext::with_sde_and_repository(sde, repo2);
        ctx2.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_402_000)));
        // Verify stale actor-epoch cursor is cleared on SQLite load.
        assert_eq!(
            get_homefront_runtime_record(&ctx2, aar.instance_id)
                .unwrap()
                .last_sim_elapsed_secs,
            None
        );

        let sys_h2 = ctx2.systems.get_or_spawn(sys_id);
        // Advance new actor sim clock slightly before Homefront ticks or reconciles.
        sys_h2.step_manual(5.0).await.unwrap();
        ensure_homefront_outer_entries_sync(&ctx2, Some(sys_id), Some(aar.instance_id));

        assert!(
            sys_h2.view().balls.contains_key(&basileus_id),
            "RT-36 must rebuild AAR Basileus {basileus_id} after restart even when Cache was destroyed"
        );
        tick_homefront_operations_sync(&ctx2);
        let post_wake = get_homefront_runtime_record(&ctx2, aar.instance_id).unwrap();
        assert!(
            (post_wake.elapsed_sim_secs - pre_elapsed).abs() < 1e-6,
            "re-anchoring against fresh post-restart actor epoch must preserve elapsed_sim_secs ({pre_elapsed}), got {}",
            post_wake.elapsed_sim_secs
        );
        assert_eq!(post_wake.last_sim_elapsed_secs, Some(5.0));

        drop(sys_h2);
        drop(ctx2);
        let _ = std::fs::remove_file(&tmp_db);
    }

    #[tokio::test]
    async fn homefront_rt36_prunes_dead_boss_and_escorts_across_restart() {
        use crate::services::pve_homefront_sites::{
            ensure_homefront_outer_entries_sync, get_homefront_runtime_record,
            on_homefront_entity_destroyed_core, tick_homefront_operations_sync,
        };

        let sde = super::shared_sde();
        let sys_id: SolarSystemId = 30_000_142;
        let tmp_db = std::env::temp_dir().join(format!(
            "evomu_hf_rt36_npcs_{}_{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&tmp_db);

        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let repo1 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("open sqlite repo1"));
        repo1.with_mut_snapshot(|snap| {
            let mut ch = template_ch.clone();
            ch.character_id = 90_000_001;
            snap.characters.insert(90_000_001, ch);
        });
        let ctx1 = ServerContext::with_sde_and_repository(sde.clone(), repo1.clone());
        ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

        let pilot_id = 970_303_i64;
        let pilot = seed_hf_pilot(&ctx1, 7723, pilot_id, 870_303, 649, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx1, sys_id, 10_347).unwrap();
        enter_hf_gate_at_site(&ctx1, &pilot, raid.instance_id)
            .await
            .expect("enter Raid site");

        let sys_h1 = ctx1.systems.get_handle(sys_id).expect("awake system");
        let view1 = sys_h1.view();
        let pre_rec = get_homefront_runtime_record(&ctx1, raid.instance_id).unwrap();
        let boss_id = pre_rec.dispatch_boss_ball_id;
        let escorts: Vec<i64> = pocket_escort_ball_ids_of(&pre_rec, None, Some(&view1))
            .into_iter()
            .filter(|id| view1.balls.contains_key(id))
            .collect();
        assert!(view1.balls.contains_key(&boss_id));
        assert!(!escorts.is_empty());
        let dead_escort = escorts[0];

        let _ = on_homefront_entity_destroyed_core(
            &ctx1.systems,
            &ctx1.db,
            &ctx1.sde,
            sys_id,
            boss_id,
            Some(pilot_id),
        )
        .await;
        let _ = on_homefront_entity_destroyed_core(
            &ctx1.systems,
            &ctx1.db,
            &ctx1.sde,
            sys_id,
            dead_escort,
            Some(pilot_id),
        )
        .await;
        let post_kill = get_homefront_runtime_record(&ctx1, raid.instance_id).unwrap();
        assert!(!post_kill.spawned_ball_ids.contains(&boss_id));
        assert!(!post_kill.spawned_ball_ids.contains(&dead_escort));

        drop(sys_h1);
        drop(ctx1);
        drop(repo1);

        let repo2 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("reopen sqlite repo2"));
        let ctx2 = ServerContext::with_sde_and_repository(sde, repo2);
        ctx2.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_500)));

        let sys_h2 = ctx2.systems.get_or_spawn(sys_id);
        ensure_homefront_outer_entries_sync(&ctx2, Some(sys_id), Some(raid.instance_id));
        tick_homefront_operations_sync(&ctx2);

        let view2 = sys_h2.view();
        assert!(
            !view2.balls.contains_key(&boss_id),
            "RT-36 must NOT resurrect killed dispatch commander {boss_id}"
        );
        assert!(
            !view2.balls.contains_key(&dead_escort),
            "RT-36 must NOT resurrect killed escort NPC {dead_escort}"
        );
        for &surviving_escort in escorts.iter().skip(1) {
            assert!(
                view2.balls.contains_key(&surviving_escort),
                "RT-36 must rebuild surviving escort NPC {surviving_escort}"
            );
        }

        drop(sys_h2);
        drop(ctx2);
        let _ = std::fs::remove_file(&tmp_db);
    }

    #[tokio::test]
    async fn homefront_rt36_salvage_wrecks_survive_7200s_background_decay() {
        use crate::services::pve_homefront_sites::get_homefront_runtime_record;
        use eve_db::HomefrontProgressRecord;

        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let coercer =
            seed_hf_pilot(&ctx, 7724, 970_304, 870_304, 16_236, sys_id, &[25_861, 22_175, 533])
                .await;
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).unwrap();
        enter_hf_gate_at_site(&ctx, &coercer, sal.instance_id)
            .await
            .expect("enter SalvageResearch site");

        let wreck_ids = match &get_homefront_runtime_record(&ctx, sal.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                wreck_ball_ids.clone()
            }
            other => panic!("expected SalvageResearch progress, got {other:?}"),
        };
        assert!(!wreck_ids.is_empty());

        // Advance >=7,200s wall time (WRECK_DECAY_LIFETIME_SECS) and run background cluster tick;
        // without sim-clock expiry, all active Homefront salvage wrecks must remain intact.
        ctx.advance_secs(7_500);
        crate::sp6_lifecycle::tick_background_cluster(&ctx).await;

        let post = get_homefront_runtime_record(&ctx, sal.instance_id).unwrap();
        assert!(!post.failed);
        let sys_h = ctx.systems.get_handle(sys_id).expect("awake system");
        let view = sys_h.view();
        ctx.db.with_snapshot(|s| {
            for wid in &wreck_ids {
                assert!(
                    s.items.contains_key(wid),
                    "active Homefront salvage wreck {wid} must survive >=7,200s on_advance_secs_internal"
                );
                assert!(
                    view.balls.contains_key(wid),
                    "active Homefront salvage wreck ball {wid} must survive >=7,200s background tick"
                );
            }
        });
    }

    #[tokio::test]
    async fn homefront_r14_freshly_entered_zero_elapsed_survives_sqlite_restart_and_cold_ticks() {
        use crate::services::pve_homefront_sites::{
            get_homefront_runtime_record, tick_homefront_operations_sync,
        };

        let sde = super::shared_sde();
        let sys_id: SolarSystemId = 30_000_142;
        let tmp_db = std::env::temp_dir().join(format!(
            "evomu_hf_r14_zero_cold_{}_{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&tmp_db);

        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let repo1 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("open sqlite repo1"));
        repo1.with_mut_snapshot(|snap| {
            let mut ch = template_ch.clone();
            ch.character_id = 90_000_001;
            snap.characters.insert(90_000_001, ch);
        });
        let ctx1 = ServerContext::with_sde_and_repository(sde.clone(), repo1.clone());
        ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

        let pilot = seed_hf_pilot(&ctx1, 7725, 950_902, 850_902, 649, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx1, sys_id, 10_347).unwrap();
        enter_hf_gate_at_site(&ctx1, &pilot, raid.instance_id)
            .await
            .expect("enter Raid site cleanly");

        // Run a zero-sim-delta tick before restart so last_tick_sec > started_at_sec while elapsed_sim_secs == 0.0.
        ctx1.advance_secs(5);
        tick_homefront_operations_sync(&ctx1);
        let pre = get_homefront_runtime_record(&ctx1, raid.instance_id).unwrap();
        assert_eq!(pre.elapsed_sim_secs, 0.0);
        assert!(pre.sim_clock_initialized);
        assert!(!pre.failed);
        let time_limit = pre.blueprint.time_limit_secs;

        drop(ctx1);
        drop(repo1);

        // Restart SQLite with > time_limit_secs downtime while solar system remains cold.
        let repo2 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("reopen sqlite repo2"));
        let ctx2 = ServerContext::with_sde_and_repository(sde, repo2);
        ctx2.set_clock(Arc::new(VirtualServerClock::with_fixed_base(
            1_775_400_005 + time_limit + 600,
        )));

        let loaded = get_homefront_runtime_record(&ctx2, raid.instance_id).unwrap();
        assert_eq!(loaded.elapsed_sim_secs, 0.0);
        assert_eq!(loaded.last_sim_elapsed_secs, None);
        assert!(loaded.sim_clock_initialized);
        assert!(!loaded.failed);

        // Multiple cold ticks + active-pilot RPC must neither charge downtime, fail the site, nor wake the cold system.
        for delta in [0, 5, 10] {
            if delta > 0 {
                ctx2.advance_secs(delta);
            }
            tick_homefront_operations_sync(&ctx2);
            assert!(ctx2.systems.get_handle(sys_id).is_none());
            let after_cold = get_homefront_runtime_record(&ctx2, raid.instance_id).unwrap();
            assert_eq!(after_cold.elapsed_sim_secs, 0.0);
            assert!(!after_cold.failed);
        }
        record_homefront_combat_and_logistics(&ctx2, &pilot, raid.instance_id, 50.0, 0.0)
            .expect("cold pilot RPC must not misclassify restarted elapsed_sim_secs == 0.0 as expired");
        assert!(ctx2.systems.get_handle(sys_id).is_none());

        // Waking the system and stepping 20s resumes normal sim-clock progression cleanly from 0.0s.
        let sys_h2 = ctx2.systems.get_or_spawn(sys_id);
        tick_homefront_operations_sync(&ctx2);
        sys_h2.step_manual(20.0).await.unwrap();
        ctx2.advance_secs(20);
        tick_homefront_operations_sync(&ctx2);

        let post_wake = get_homefront_runtime_record(&ctx2, raid.instance_id).unwrap();
        assert!(!post_wake.failed);
        assert!(
            (post_wake.elapsed_sim_secs - 20.0).abs() < 1e-6,
            "expected 20.0s sim time after wake, got {}",
            post_wake.elapsed_sim_secs
        );

        drop(sys_h2);
        drop(ctx2);
        let _ = std::fs::remove_file(&tmp_db);
    }

    #[tokio::test]
    async fn homefront_rt36_salvage_werpost_kill_does_not_resurrect_boss_across_ticks_or_restart() {
        use crate::services::pve_homefront_sites::{
            ensure_homefront_outer_entries_sync, get_homefront_runtime_record,
            on_homefront_entity_destroyed_core, tick_homefront_operations_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let sde = super::shared_sde();
        let sys_id: SolarSystemId = 30_000_142;
        let tmp_db = std::env::temp_dir().join(format!(
            "evomu_hf_werpost_boss_{}_{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&tmp_db);

        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let repo1 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("open sqlite repo1"));
        repo1.with_mut_snapshot(|snap| {
            let mut ch = template_ch.clone();
            ch.character_id = 90_000_001;
            snap.characters.insert(90_000_001, ch);
        });
        let ctx1 = ServerContext::with_sde_and_repository(sde.clone(), repo1.clone());
        ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

        let coercer =
            seed_hf_pilot(&ctx1, 7726, 950_903, 850_903, 16_236, sys_id, &[25_861, 22_175, 533])
                .await;
        let sal = spawn_homefront_site_for_dungeon(&ctx1, sys_id, 10_713).unwrap();
        enter_hf_gate_at_site(&ctx1, &coercer, sal.instance_id)
            .await
            .expect("enter SalvageResearch site");

        let pre = get_homefront_runtime_record(&ctx1, sal.instance_id).unwrap();
        let boss_id = pre.dispatch_boss_ball_id;
        let dead_wreck_id = match &pre.progress {
            HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => wreck_ball_ids[0],
            other => panic!("expected SalvageResearch progress, got {other:?}"),
        };
        assert!(pre.spawned_ball_ids.contains(&boss_id));
        let sys_h1 = ctx1.systems.get_handle(sys_id).expect("awake system");
        let boss_hp = {
            let v = sys_h1.view();
            let cs = &v.combat_states[&boss_id];
            cs.shield_hp + cs.armor_hp + cs.structure_hp
        };

        // Activate Werpost via SalvageResearch RPC and step until Werpost destroys dispatch_boss_ball_id.
        salvage_research_process_wreck(&ctx1, &coercer, sal.instance_id, 0, true)
            .expect("activate Werpost");
        let kill_secs = ((boss_hp / 350.0).ceil() as u64).max(1) + 2;
        for _ in 0..kill_secs {
            sys_h1.step_manual(1.0).await.unwrap();
            ctx1.advance_secs(1);
            tick_homefront_operations_sync(&ctx1);
        }

        let after_kill = get_homefront_runtime_record(&ctx1, sal.instance_id).unwrap();
        assert!(!after_kill.failed);
        assert!(
            !after_kill.spawned_ball_ids.contains(&boss_id),
            "Werpost-killed dispatch_boss_ball_id {boss_id} must be pruned from spawned_ball_ids"
        );
        assert!(
            !sys_h1.view().balls.contains_key(&boss_id),
            "Werpost-killed dispatch_boss_ball_id {boss_id} must not remain in space"
        );

        // 5 additional 1 Hz ticks must never resurrect the dead boss.
        for _ in 0..5 {
            sys_h1.step_manual(1.0).await.unwrap();
            ctx1.advance_secs(1);
            tick_homefront_operations_sync(&ctx1);
            assert!(
                !sys_h1.view().balls.contains_key(&boss_id),
                "Werpost-killed dispatch_boss_ball_id {boss_id} must not resurrect on subsequent 1 Hz ticks"
            );
            let tick_rec = get_homefront_runtime_record(&ctx1, sal.instance_id).unwrap();
            assert!(!tick_rec.spawned_ball_ids.contains(&boss_id));
        }

        // Destroying a Salvage wreck via entity destruction also prunes wreck_ball_ids (no restart respawn).
        on_homefront_entity_destroyed_core(
            &ctx1.systems,
            &ctx1.db,
            &ctx1.sde,
            sys_id,
            dead_wreck_id,
            None,
        )
        .await;
        sys_h1.try_remove_destroyed_ball(dead_wreck_id);

        drop(sys_h1);
        drop(ctx1);
        drop(repo1);

        // Restart SQLite, wake solar system, and reconcile pocket: neither boss nor destroyed wreck resurrects.
        let repo2 = Arc::new(WorldRepository::open_sqlite(&tmp_db).expect("reopen sqlite repo2"));
        let ctx2 = ServerContext::with_sde_and_repository(sde, repo2);
        let sys_h2 = ctx2.systems.get_or_spawn(sys_id);
        ensure_homefront_outer_entries_sync(&ctx2, Some(sys_id), Some(sal.instance_id));
        tick_homefront_operations_sync(&ctx2);

        let reopened = get_homefront_runtime_record(&ctx2, sal.instance_id).unwrap();
        assert!(!reopened.spawned_ball_ids.contains(&boss_id));
        match &reopened.progress {
            HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                assert!(!wreck_ball_ids.contains(&dead_wreck_id));
            }
            other => panic!("expected SalvageResearch after restart, got {other:?}"),
        }
        let view2 = sys_h2.view();
        assert!(!view2.balls.contains_key(&boss_id));
        assert!(!view2.balls.contains_key(&dead_wreck_id));

        drop(sys_h2);
        drop(ctx2);
        let _ = std::fs::remove_file(&tmp_db);
    }

    #[tokio::test]
    async fn homefront_cold_systems_stay_cold_across_all_retired_paths() {
        use crate::services::pve_homefront_sites::{
            abyssal_clear_wave, activate_homefront_acceleration_gate,
            activate_homefront_gate_by_ball_id, get_homefront_runtime_record,
            get_homefront_runtime_state, on_homefront_entity_destroyed_core,
            on_homefront_ore_mined, spawn_homefront_outer_entry_sync,
            spawn_homefront_site_for_dungeon,
        };
        use crate::system_actor::SystemLifecycleState;
        use eve_db::{HomefrontProgressRecord, HomefrontShipEligibilityRecord};

        let ctx = fresh_homefront_ctx();
        let sys_id = 30_000_142_u32;

        // 1. spawn_homefront_outer_entry_sync keeps cold system Cold.
        let aar = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR cold");
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
        let rec = get_homefront_runtime_record(&ctx, aar.instance_id).expect("AAR record");
        spawn_homefront_outer_entry_sync(&ctx, &rec);
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
        assert!(ctx.systems.get_handle(sys_id).is_none());

        // 2. Gate activations on a cold system reject ShipNotInSpace and keep system Cold
        // without calling seed_hf_pilot (which itself eagerly spawns sys_id).
        let uid = 7901_u64;
        let cid = 990_001_i64;
        let sid = 890_001_i64;
        ctx.db.with_mut_snapshot(|snap| {
            let mut ch = snap.characters[&90_000_001].clone();
            snap.accounts.insert(
                format!("hf_cold_{uid}"),
                eve_db::AccountRecord {
                    user_id: uid,
                    username: format!("hf_cold_{uid}"),
                    password_token: String::new(),
                    role: 0,
                    banned_until_unix: None,
                    ban_reason: None,
                },
            );
            ch.character_id = cid;
            ch.user_id = uid;
            ch.name = format!("HF Cold {cid}");
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = sid;
            ch.balance = IskCents::from_isk(1_000_000);
            ch.standings.clear();
            snap.characters.insert(cid, ch);
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 32_880,
                    owner_id: cid,
                    location_id: cid,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.items.insert(
                sid * 100 + 1,
                InventoryItemRecord {
                    item_id: sid * 100 + 1,
                    type_id: 483,
                    owner_id: cid,
                    location_id: sid,
                    flag: eve_db::InventoryFlag::HiSlot0,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        });
        ctx.db
            .acquire_online_lock(uid, uid, Some(cid), false, ctx.now_unix())
            .expect("register online lock without waking cold system");
        let mut sess = SessionState::new(uid);
        sess.user_id = Some(uid);
        sess.character_id = Some(cid);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(sid);
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

        let err_gate = activate_homefront_acceleration_gate(&ctx, &sess, aar.instance_id)
            .await
            .expect_err("cold gate activation must reject ShipNotInSpace");
        assert_eq!(err_gate.code, "ShipNotInSpace");
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

        let err_ball_gate =
            activate_homefront_gate_by_ball_id(&ctx, &mut sess, sys_id, aar.outer_gate_ball_id)
                .await
                .expect("matching gate ball returns Some(Err)")
                .expect_err("cold gate activation by ball must reject ShipNotInSpace");
        assert_eq!(err_ball_gate.code, "ShipNotInSpace");
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

        // 3. abyssal_clear_wave, spawn_next_aar_wave_db_with_despawns, and on_homefront_ore_mined
        // update DB progress and payouts while leaving the cold system Cold.
        let rock_id = 77_700_001_i64;
        ctx.db.with_mut_snapshot(|snap| {
            let r = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aar.instance_id)
                .expect("AAR runtime");
            r.started = true;
            r.entered_pilots.insert(
                990_001,
                HomefrontShipEligibilityRecord {
                    ship_type_id: 32_880,
                    ship_group_id: 25,
                    hull_class: "Frigate".into(),
                    role_hints: Vec::new(),
                },
            );
            if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                rock_ball_ids,
                mutanite_units_remaining,
                warp_bubble_active,
                ..
            } = &mut r.progress
            {
                if rock_ball_ids.is_empty() {
                    rock_ball_ids.push(rock_id);
                }
                *mutanite_units_remaining = 5_000;
                *warp_bubble_active = true;
            }
        });
        let cleared = abyssal_clear_wave(&ctx, &sess, aar.instance_id, 1_500, 100.0, false)
            .await
            .expect("abyssal_clear_wave on cold system succeeds in DB");
        assert!(!cleared.failed);
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

        super::super::spawn_next_aar_wave_in_space(&ctx, aar.instance_id, 2);
        let st_wave2 = get_homefront_runtime_state(&ctx, aar.instance_id).expect("state");
        assert_eq!(
            match st_wave2.progress {
                super::super::HomefrontArchetypeProgress::AbyssalArtifactRecovery {
                    current_wave,
                    ..
                } => current_wave,
                _ => unreachable!(),
            },
            2
        );
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

        let wave2_rock_id = ctx.db.with_mut_snapshot(|snap| {
            let r = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aar.instance_id)
                .expect("AAR runtime");
            match &mut r.progress {
                HomefrontProgressRecord::AbyssalArtifactRecovery {
                    rock_ball_ids,
                    mutanite_units_remaining,
                    warp_bubble_active,
                    ..
                } => {
                    if rock_ball_ids.is_empty() {
                        rock_ball_ids.push(rock_id + 1);
                    }
                    *mutanite_units_remaining = 5_000;
                    *warp_bubble_active = true;
                    rock_ball_ids[0]
                }
                _ => unreachable!(),
            }
        });
        let bal_before = ctx.db.with_snapshot(|snap| snap.characters[&990_001].balance);
        on_homefront_ore_mined(
            &ctx,
            990_001,
            890_001,
            sys_id,
            wave2_rock_id,
            77_524,
            5_000,
            0,
            0,
        )
        .await;
        let bal_after = ctx.db.with_snapshot(|snap| snap.characters[&990_001].balance);
        assert!(bal_after > bal_before, "cold AAR ore wave completion still pays out");
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

        // 4. on_homefront_entity_destroyed_core settles completion and pays out on a cold system.
        let sig_sys = 30_000_144_u32;
        let sig = spawn_homefront_site_for_dungeon(&ctx, sig_sys, 10_309)
            .expect("spawn Suspicious Signal cold");
        let relay_id = ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&990_001) {
                ch.solar_system_id = sig_sys;
            }
            let r = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&sig.instance_id)
                .expect("Suspicious Signal runtime");
            r.started = true;
            r.pocket_spawned = true;
            r.entered_pilots.insert(
                990_001,
                HomefrontShipEligibilityRecord {
                    ship_type_id: 32_880,
                    ship_group_id: 25,
                    hull_class: "Frigate".into(),
                    role_hints: Vec::new(),
                },
            );
            // RT-30: Real recorded combat damage (not a synthetic kill-only credit) qualifies the pilot.
            ensure_contribution(r, 990_001).damage_dealt += 2_000.0;
            let relay_id = match &mut r.progress {
                HomefrontProgressRecord::SuspiciousSignal {
                    relay_ball_id,
                    arrays_hacked,
                    ..
                } => {
                    for hacked in arrays_hacked.iter_mut() {
                        *hacked = true;
                    }
                    *relay_ball_id
                }
                _ => unreachable!(),
            };
            if !r.spawned_ball_ids.contains(&relay_id) {
                r.spawned_ball_ids.push(relay_id);
            }
            relay_id
        });
        assert_eq!(ctx.systems.system_lifecycle_state(sig_sys), SystemLifecycleState::Cold);
        let acct_changes = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sig_sys,
            relay_id,
            Some(990_001),
        )
        .await
        .expect("Suspicious Signal relay destruction settles cold site");
        assert!(!acct_changes.is_empty());
        assert!(
            get_homefront_runtime_state(&ctx, sig.instance_id)
                .expect("completed state")
                .completed
        );
        assert_eq!(ctx.systems.system_lifecycle_state(sig_sys), SystemLifecycleState::Cold);
        assert!(ctx.systems.get_handle(sig_sys).is_none());
    }

    #[tokio::test]
    async fn homefront_raid_crate_provenance_and_cleanup_regression() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let pilot_id = 991_101_i64;
        let ship_id = 891_101_i64;
        let pilot = seed_hf_pilot(&ctx, 7911, pilot_id, ship_id, 621, sys_id, &[]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("pilot enters Raid");
        let (depot_id, loot_tid) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid {
                    delivery_depot_ball_id, ..
                } => (
                    *delivery_depot_ball_id,
                    rec.blueprint
                        .loot_commodity_type_id
                        .unwrap_or(HOMEFRONT_RAID_CRATE_TYPE_ID),
                ),
                other => panic!("expected Raid, got {other:?}"),
            }
        });

        // Spoofed/unregistered crate already inside `delivery_depot_ball_id` must be ignored.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                9_911_001,
                InventoryItemRecord {
                    item_id: 9_911_001,
                    type_id: loot_tid,
                    owner_id: pilot_id,
                    location_id: depot_id,
                    flag: eve_db::InventoryFlag::Cargo,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        });
        on_homefront_inventory_event(&ctx, pilot_id, Some(sys_id), depot_id, loot_tid).await;
        tick_homefront_operations_sync(&ctx);
        assert!(matches!(
            get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 0, .. }
        ));

        // Drop 4 real Raid crates by tackling & destroying 4 haulers.
        for _ in 0..4 {
            let hid = ctx.db.with_snapshot(|snap| {
                match &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id].progress {
                    HomefrontProgressRecord::Raid {
                        active_hauler_ball_id: Some(h),
                        ..
                    } => *h,
                    other => panic!("expected active hauler, got {other:?}"),
                }
            });
            sys_h.set_warp_scramble_strength(hid, 3).await.unwrap();
            let _ = on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                hid,
                Some(pilot_id),
            )
            .await
            .expect("tackled hauler kill drops singleton crate");
        }
        let _ = sys_h.get_ball_snapshot(depot_id).await;

        let (crate_balls, crate_item_ids) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid {
                    dropped_crate_ball_ids,
                    dropped_crate_item_ids,
                    cargo_dropped,
                    ..
                } => {
                    assert_eq!(*cargo_dropped, 4);
                    assert_eq!(dropped_crate_ball_ids.len(), 4);
                    assert_eq!(dropped_crate_item_ids.len(), 4);
                    for (&cball, &citem) in dropped_crate_ball_ids
                        .iter()
                        .zip(dropped_crate_item_ids.iter())
                    {
                        let it = &snap.items[&citem];
                        assert!(it.singleton, "Raid crate item must be singleton");
                        assert_eq!(it.quantity, 1);
                        assert_eq!(it.location_id, cball);
                        assert!(sys_h.view().balls.contains_key(&cball));
                    }
                    (dropped_crate_ball_ids.clone(), dropped_crate_item_ids.clone())
                }
                _ => unreachable!(),
            }
        });

        // Deliver 1st real crate -> increments to 1 while spoofed `9_911_001` stays ignored;
        // deliver remaining 3 real crates -> settles completion and cleans up crates + depot.
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(it) = snap.items.get_mut(&crate_item_ids[0]) {
                it.location_id = depot_id;
                it.owner_id = pilot_id;
            }
        });
        on_homefront_inventory_event(&ctx, pilot_id, Some(sys_id), depot_id, loot_tid).await;
        assert!(matches!(
            get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 1, .. }
        ));

        ctx.db.with_mut_snapshot(|snap| {
            for &cid in &crate_item_ids[1..] {
                if let Some(it) = snap.items.get_mut(&cid) {
                    it.location_id = depot_id;
                    it.owner_id = pilot_id;
                }
            }
        });
        on_homefront_inventory_event(&ctx, pilot_id, Some(sys_id), depot_id, loot_tid).await;
        let _ = sys_h.get_ball_snapshot(crate_balls[0]).await;
        let done_rec = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(done_rec.completed);
        assert!(done_rec.despawn_at_sec > 0);
        match &done_rec.progress {
            HomefrontProgressRecord::Raid {
                dropped_crate_ball_ids,
                dropped_crate_item_ids,
                ..
            } => {
                assert!(dropped_crate_ball_ids.is_empty());
                assert!(dropped_crate_item_ids.is_empty());
            }
            _ => unreachable!(),
        }
        ctx.db.with_snapshot(|snap| {
            for &cball in &crate_balls {
                assert!(!snap.items.contains_key(&cball));
                assert!(!snap.item_positions.contains_key(&cball));
                assert!(!sys_h.view().balls.contains_key(&cball));
            }
            for &citem in &crate_item_ids {
                assert!(!snap.items.contains_key(&citem));
            }
            // Non-site item `9_911_001` keeps depot container alive in both DB and SystemActor.
            assert!(snap.items.contains_key(&depot_id));
            assert!(snap.sp6_lifecycle.space_object_meta.contains_key(&depot_id));
            assert!(sys_h.view().balls.contains_key(&depot_id));
        });

        // Failure path also cleans leftover unlooted crate containers, loot items, and positions.
        let raid_fail = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid fail");
        enter_hf_gate_at_site(&ctx, &pilot, raid_fail.instance_id)
            .await
            .expect("pilot enters failing Raid");
        let (fail_hid, time_limit) = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&raid_fail.instance_id];
            let h = match &r.progress {
                HomefrontProgressRecord::Raid {
                    active_hauler_ball_id: Some(h),
                    ..
                } => *h,
                _ => unreachable!(),
            };
            (h, r.blueprint.time_limit_secs)
        });
        sys_h.set_warp_scramble_strength(fail_hid, 3).await.unwrap();
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            fail_hid,
            Some(pilot_id),
        )
        .await;
        let (fail_cball, fail_citem, fail_depot) = ctx.db.with_snapshot(|snap| {
            match &snap.dungeon_runtime.homefront_runtimes[&raid_fail.instance_id].progress {
                HomefrontProgressRecord::Raid {
                    dropped_crate_ball_ids,
                    dropped_crate_item_ids,
                    delivery_depot_ball_id,
                    ..
                } => (
                    dropped_crate_ball_ids[0],
                    dropped_crate_item_ids[0],
                    *delivery_depot_ball_id,
                ),
                _ => unreachable!(),
            }
        });
        sys_h.step_manual((time_limit as f64) + 5.0).await.unwrap();
        tick_homefront_operations_sync(&ctx);
        let _ = sys_h.get_ball_snapshot(fail_cball).await;
        let failed_rec = get_homefront_runtime_record(&ctx, raid_fail.instance_id).unwrap();
        assert!(failed_rec.failed);
        assert!(failed_rec.despawn_at_sec > 0);
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.items.contains_key(&fail_cball));
            assert!(!snap.items.contains_key(&fail_citem));
            assert!(!snap.items.contains_key(&fail_depot));
            assert!(!snap.item_positions.contains_key(&fail_cball));
            assert!(!sys_h.view().balls.contains_key(&fail_cball));
            assert!(!sys_h.view().balls.contains_key(&fail_depot));
        });

        // RPC timeout (`with_verified_active_pilot`), stacked/non-singleton crate guard, and
        // EmergencyAid/TrafficStop RPC failure paths must despawn all site balls cleanly.
        let raid_rpc_fail =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid RPC fail");
        enter_hf_gate_at_site(&ctx, &pilot, raid_rpc_fail.instance_id)
            .await
            .expect("pilot enters RPC failing Raid");
        let (rpc_hid, rpc_time_limit) = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&raid_rpc_fail.instance_id];
            let h = match &r.progress {
                HomefrontProgressRecord::Raid {
                    active_hauler_ball_id: Some(h),
                    ..
                } => *h,
                _ => unreachable!(),
            };
            (h, r.blueprint.time_limit_secs)
        });
        sys_h.set_warp_scramble_strength(rpc_hid, 3).await.unwrap();
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            rpc_hid,
            Some(pilot_id),
        )
        .await;
        let (rpc_cball, rpc_citem, rpc_depot) = ctx.db.with_snapshot(|snap| {
            match &snap.dungeon_runtime.homefront_runtimes[&raid_rpc_fail.instance_id].progress {
                HomefrontProgressRecord::Raid {
                    dropped_crate_ball_ids,
                    dropped_crate_item_ids,
                    delivery_depot_ball_id,
                    ..
                } => (
                    dropped_crate_ball_ids[0],
                    dropped_crate_item_ids[0],
                    *delivery_depot_ball_id,
                ),
                _ => unreachable!(),
            }
        });
        // Non-singleton or stacked crate item on a tracked ID is rejected by depot counter.
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(it) = snap.items.get_mut(&rpc_citem) {
                it.location_id = rpc_depot;
                it.owner_id = pilot_id;
                it.singleton = false;
                it.quantity = 4;
            }
        });
        ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid_rpc_fail.instance_id];
            let (valid_cnt, per_owner) = count_valid_raid_depot_crates_in_snap(snap, rec).unwrap();
            assert_eq!(valid_cnt, 0);
            assert!(per_owner.is_empty());
        });
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(it) = snap.items.get_mut(&rpc_citem) {
                it.singleton = true;
                it.quantity = 1;
            }
        });
        ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid_rpc_fail.instance_id];
            let (valid_cnt, per_owner) = count_valid_raid_depot_crates_in_snap(snap, rec).unwrap();
            assert_eq!(valid_cnt, 1);
            assert_eq!(per_owner.get(&pilot_id).copied(), Some(1));
        });

        sys_h.step_manual((rpc_time_limit as f64) + 5.0).await.unwrap();
        let timeout_err = record_homefront_combat_and_logistics(
            &ctx,
            &pilot,
            raid_rpc_fail.instance_id,
            100.0,
            0.0,
        )
        .unwrap_err();
        assert_eq!(timeout_err.code, "OperationTimedOut");
        let _ = sys_h.get_ball_snapshot(rpc_cball).await;
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.items.contains_key(&rpc_cball));
            assert!(!snap.items.contains_key(&rpc_citem));
            assert!(!snap.items.contains_key(&rpc_depot));
            assert!(!sys_h.view().balls.contains_key(&rpc_cball));
            assert!(!sys_h.view().balls.contains_key(&rpc_depot));
        });

        // EmergencyAid & TrafficStop explicit failure paths despawn pocket balls from SystemActor.
        let destroyer_pilot =
            seed_hf_pilot(&ctx, 7912, 991_102, 891_102, 16_236, sys_id, &[]).await;
        let aid_fail = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238)
            .expect("spawn EmergencyAid fail");
        enter_hf_gate_at_site(&ctx, &destroyer_pilot, aid_fail.instance_id)
            .await
            .expect("pilot enters EmergencyAid");
        let aid_protectee = ctx.db.with_snapshot(|snap| {
            match &snap.dungeon_runtime.homefront_runtimes[&aid_fail.instance_id].progress {
                HomefrontProgressRecord::EmergencyAid { protectee_ball_id, .. } => {
                    *protectee_ball_id
                }
                _ => unreachable!(),
            }
        });
        let aid_err = emergency_aid_advance_defense(
            &ctx,
            &destroyer_pilot,
            aid_fail.instance_id,
            0.0,
            500_000.0,
            10,
        )
        .unwrap_err();
        assert_eq!(aid_err.code, "OperationFailed");
        let _ = sys_h.get_ball_snapshot(aid_protectee).await;
        assert!(!sys_h.view().balls.contains_key(&aid_protectee));

        let traf_fail =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn TrafficStop fail");
        enter_hf_gate_at_site(&ctx, &destroyer_pilot, traf_fail.instance_id)
            .await
            .expect("pilot enters TrafficStop");
        let traf_station = ctx.db.with_snapshot(|snap| {
            match &snap.dungeon_runtime.homefront_runtimes[&traf_fail.instance_id].progress {
                HomefrontProgressRecord::TrafficStop { station_ball_id, .. } => *station_ball_id,
                _ => unreachable!(),
            }
        });
        let traf_err =
            traffic_stop_scan_and_intercept(&ctx, &destroyer_pilot, traf_fail.instance_id, 0, 3, 0.0)
                .unwrap_err();
        assert_eq!(traf_err.code, "OperationFailed");
        let _ = sys_h.get_ball_snapshot(traf_station).await;
        assert!(!sys_h.view().balls.contains_key(&traf_station));
    }

    #[tokio::test]
    async fn homefront_unentered_pilot_anti_softlock_keeps_payout_eligibility() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let entered_id = 991_201_i64;
        let outsider_id = 991_202_i64;
        let entered_sess = seed_hf_pilot(&ctx, 7921, entered_id, 891_201, 16_236, sys_id, &[]).await;
        let outsider_sess =
            seed_hf_pilot(&ctx, 7922, outsider_id, 891_202, 16_236, sys_id, &[25_861, 22_175]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        let sig = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_309).expect("spawn Signal");
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn Salvage");
        enter_hf_gate_at_site(&ctx, &entered_sess, sig.instance_id)
            .await
            .expect("entered pilot joins Signal");
        enter_hf_gate_at_site(&ctx, &entered_sess, sal.instance_id)
            .await
            .expect("entered pilot joins Salvage");

        let (sig_boss, sig_relay, sig_arrays, sal_werpost, sal_wrecks) = ctx.db.with_snapshot(|snap| {
            let srec = &snap.dungeon_runtime.homefront_runtimes[&sig.instance_id];
            let (rel, arr) = match &srec.progress {
                HomefrontProgressRecord::SuspiciousSignal {
                    relay_ball_id,
                    array_ball_ids,
                    ..
                } => (*relay_ball_id, array_ball_ids.clone()),
                _ => unreachable!(),
            };
            let (wer, wrecks) = match &snap.dungeon_runtime.homefront_runtimes[&sal.instance_id].progress {
                HomefrontProgressRecord::SalvageResearch {
                    werpost_ball_id,
                    wreck_ball_ids,
                    ..
                } => (*werpost_ball_id, wreck_ball_ids.clone()),
                _ => unreachable!(),
            };
            (srec.dispatch_boss_ball_id, rel, arr, wer, wrecks)
        });

        // Entered pilot builds combat contribution so Signal can pay on completion.
        on_homefront_combat_damage_event_sync(&ctx, Some(entered_id), 891_201, sig_boss, 2_000.0);

        // Security gates for hacking & salvaging stay GateNotEntered for outsider.
        assert_eq!(
            is_homefront_hackable_structure(&ctx, outsider_id, sys_id, sig_arrays[0])
                .unwrap_err()
                .code,
            "GateNotEntered"
        );
        assert_eq!(
            validate_homefront_salvage_attempt(&ctx, outsider_id, sys_id, sal_wrecks[0], 30.0, 0.0, 0.0)
                .unwrap_err()
                .code,
            "GateNotEntered"
        );

        // Outsider completes Suspicious Signal hacks + relay kill -> site completes without softlock,
        // pays only entered pilot, and awards 0 contribution to outsider.
        for arr_id in sig_arrays {
            assert!(on_homefront_structure_hacked(&ctx, outsider_id, sys_id, arr_id).await);
        }
        on_homefront_combat_damage_event_sync(&ctx, Some(outsider_id), 891_202, sig_relay, 10_000.0);
        let killed = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            sig_relay,
            Some(outsider_id),
        )
        .await;
        assert!(killed.is_some());
        let sig_done = get_homefront_runtime_record(&ctx, sig.instance_id).unwrap();
        assert!(sig_done.completed);
        assert!(!sig_done.contributions.contains_key(&outsider_id));

        // Unentered outsider finishing SalvageResearch advances objectives cleanly, yet cannot settle payout directly.
        assert!(on_homefront_structure_hacked(&ctx, outsider_id, sys_id, sal_werpost).await);
        for wid in sal_wrecks.iter().copied().take(29) {
            assert!(on_homefront_wreck_salvaged(&ctx, outsider_id, sys_id, wid).await);
        }
        let sal_mid = get_homefront_runtime_record(&ctx, sal.instance_id).unwrap();
        assert!(!sal_mid.contributions.contains_key(&outsider_id));
        assert!(matches!(
            sal_mid.progress,
            HomefrontProgressRecord::SalvageResearch {
                wrecks_salvaged: 29,
                werpost_activated: true,
                ..
            }
        ));
        assert_eq!(
            complete_homefront_operation_and_pay(&ctx, &outsider_sess, sal.instance_id)
                .await
                .unwrap_err()
                .code,
            "GateNotEntered"
        );
        // Entered pilot finishes final wreck and settles cleanly.
        assert!(on_homefront_wreck_salvaged(&ctx, entered_id, sys_id, sal_wrecks[29]).await);
        assert!(get_homefront_runtime_record(&ctx, sal.instance_id).unwrap().completed);

        // Unentered pilot delivering a valid Raid crate advances cargo_delivered without payout credit.
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        enter_hf_gate_at_site(&ctx, &entered_sess, raid.instance_id)
            .await
            .expect("entered pilot joins Raid");
        let raid_hid = ctx.db.with_snapshot(|snap| {
            match &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id].progress {
                HomefrontProgressRecord::Raid {
                    active_hauler_ball_id: Some(h),
                    ..
                } => *h,
                _ => unreachable!(),
            }
        });
        sys_h.set_warp_scramble_strength(raid_hid, 3).await.unwrap();
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            raid_hid,
            Some(outsider_id),
        )
        .await
        .expect("unentered pilot drops Raid crate from tackled hauler");
        let (depot_id, crate_item_id, loot_tid) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid {
                    delivery_depot_ball_id,
                    dropped_crate_item_ids,
                    ..
                } => (
                    *delivery_depot_ball_id,
                    dropped_crate_item_ids[0],
                    rec.blueprint
                        .loot_commodity_type_id
                        .unwrap_or(HOMEFRONT_RAID_CRATE_TYPE_ID),
                ),
                _ => unreachable!(),
            }
        });
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(it) = snap.items.get_mut(&crate_item_id) {
                it.location_id = depot_id;
                it.owner_id = outsider_id;
            }
        });
        on_homefront_item_moved_sync(&ctx, outsider_id, depot_id, loot_tid, 1);
        let raid_after = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            raid_after.progress,
            HomefrontProgressRecord::Raid {
                cargo_dropped: 1,
                cargo_delivered: 1,
                ..
            }
        ));
        assert!(!raid_after.contributions.contains_key(&outsider_id));
    }

    #[tokio::test]
    async fn homefront_unentered_completion_without_eligible_contributors_closes_site() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let entered_id = 991_211_i64;
        let outsider_id = 991_212_i64;
        let entered_sess = seed_hf_pilot(&ctx, 7923, entered_id, 891_211, 16_236, sys_id, &[]).await;
        let _outsider_sess =
            seed_hf_pilot(&ctx, 7924, outsider_id, 891_212, 16_236, sys_id, &[25_861, 22_175]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        // Entered pilot enters Signal and Salvage with 0 contributions, then outsider completes both.
        let sig = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_309).expect("spawn Signal");
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn Salvage");
        enter_hf_gate_at_site(&ctx, &entered_sess, sig.instance_id)
            .await
            .expect("entered pilot joins Signal with 0 contribution");
        enter_hf_gate_at_site(&ctx, &entered_sess, sal.instance_id)
            .await
            .expect("entered pilot joins Salvage with 0 contribution");

        let (sig_relay, sig_arrays, sig_beacon, sig_gate, sal_werpost, sal_wrecks) =
            ctx.db.with_snapshot(|snap| {
                let srec = &snap.dungeon_runtime.homefront_runtimes[&sig.instance_id];
                let (rel, arr) = match &srec.progress {
                    HomefrontProgressRecord::SuspiciousSignal {
                        relay_ball_id,
                        array_ball_ids,
                        ..
                    } => (*relay_ball_id, array_ball_ids.clone()),
                    _ => unreachable!(),
                };
                let (wer, wrecks) = match &snap.dungeon_runtime.homefront_runtimes[&sal.instance_id].progress {
                    HomefrontProgressRecord::SalvageResearch {
                        werpost_ball_id,
                        wreck_ball_ids,
                        ..
                    } => (*werpost_ball_id, wreck_ball_ids.clone()),
                    _ => unreachable!(),
                };
                (
                    rel,
                    arr,
                    srec.outer_beacon_ball_id,
                    srec.outer_gate_ball_id,
                    wer,
                    wrecks,
                )
            });

        let (bal_entered_before, bal_outsider_before, lp_entered_before, lp_outsider_before) =
            ctx.db.with_snapshot(|snap| {
                (
                    snap.characters[&entered_id].balance,
                    snap.characters[&outsider_id].balance,
                    snap.characters[&entered_id].loyalty_points.clone(),
                    snap.characters[&outsider_id].loyalty_points.clone(),
                )
            });

        for &arr_id in &sig_arrays {
            assert!(on_homefront_structure_hacked(&ctx, outsider_id, sys_id, arr_id).await);
        }
        on_homefront_combat_damage_event_sync(&ctx, Some(outsider_id), 891_212, sig_relay, 10_000.0);
        assert!(
            on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                sig_relay,
                Some(outsider_id),
            )
            .await
            .is_some()
        );
        let done_at = ctx.now_unix();
        let _ = sys_h.get_ball_snapshot(sig_beacon).await;
        let sig_done = get_homefront_runtime_record(&ctx, sig.instance_id).unwrap();
        assert!(sig_done.completed, "unentered relay kill must close exhausted site without softlock");
        assert_eq!(sig_done.despawn_at_sec, done_at + HOMEFRONT_RESEED_GRACE_SECS);
        assert!(!sig_done.contributions.contains_key(&outsider_id));
        assert!(!sys_h.view().balls.contains_key(&sig_arrays[0]));
        assert!(!sys_h.view().balls.contains_key(&sig_beacon));
        assert!(!sys_h.view().balls.contains_key(&sig_gate));

        assert!(on_homefront_structure_hacked(&ctx, outsider_id, sys_id, sal_werpost).await);
        for wid in sal_wrecks {
            assert!(on_homefront_wreck_salvaged(&ctx, outsider_id, sys_id, wid).await);
        }
        let _ = sys_h.get_ball_snapshot(sal_werpost).await;
        let sal_done = get_homefront_runtime_record(&ctx, sal.instance_id).unwrap();
        assert!(sal_done.completed, "unentered salvage must close exhausted site without softlock");
        assert!(sal_done.despawn_at_sec > 0);
        assert!(!sys_h.view().balls.contains_key(&sal_werpost));

        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.characters[&entered_id].balance, bal_entered_before);
            assert_eq!(snap.characters[&outsider_id].balance, bal_outsider_before);
            assert_eq!(snap.characters[&entered_id].loyalty_points, lp_entered_before);
            assert_eq!(snap.characters[&outsider_id].loyalty_points, lp_outsider_before);
        });

        ctx.advance_secs(HOMEFRONT_RESEED_GRACE_SECS + 5);
        tick_homefront_operations_sync(&ctx);
        assert!(get_homefront_runtime_record(&ctx, sig.instance_id).is_none());
        assert!(get_homefront_runtime_record(&ctx, sal.instance_id).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn homefront_pocket_spawn_atomic_claim_and_non_destructive_writeback() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sess1 = seed_hf_pilot(&ctx, 7931, 991_301, 891_301, 16_236, sys_id, &[]).await;
        let sess2 = seed_hf_pilot(&ctx, 7932, 991_302, 891_302, 16_236, sys_id, &[]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        let traf = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn TrafficStop");
        sys_h
            .set_ball_position(891_301, traf.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        sys_h
            .set_ball_position(891_302, traf.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;

        let (r1, r2) = tokio::join!(
            activate_homefront_acceleration_gate(&ctx, &sess1, traf.instance_id),
            activate_homefront_acceleration_gate(&ctx, &sess2, traf.instance_id),
        );
        r1.expect("pilot 1 enters TrafficStop");
        r2.expect("pilot 2 enters TrafficStop");

        let traf_rec = get_homefront_runtime_record(&ctx, traf.instance_id).unwrap();
        assert!(traf_rec.pocket_spawned);
        assert!(!traf_rec.pocket_spawn_in_flight);
        match &traf_rec.progress {
            HomefrontProgressRecord::TrafficStop {
                active_hauler_ball_ids,
                smuggler_ball_ids,
                civilian_ball_ids,
                ..
            } => {
                assert_eq!(smuggler_ball_ids.len(), 6);
                assert_eq!(civilian_ball_ids.len(), 3);
                assert_eq!(active_hauler_ball_ids.len(), 9);
            }
            other => panic!("expected TrafficStop, got {other:?}"),
        }
        let mut sorted_balls = traf_rec.spawned_ball_ids.clone();
        let raw_len = sorted_balls.len();
        sorted_balls.sort_unstable();
        sorted_balls.dedup();
        assert_eq!(sorted_balls.len(), raw_len, "spawned_ball_ids must stay deduplicated");

        // Concurrent cold-pocket entry threads racing before `pocket_spawned` must never emit
        // duplicate `RemoveBall`/`RemoveBalls` over the claim winner's spawned pocket entities.
        let cold_raid =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn cold Raid");
        sys_h
            .test_with_ballpark_mut_async(|bp| bp.pending_events.clear())
            .await;
        let race_barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    race_barrier.wait();
                    spawn_or_reconcile_pocket_entities_with_handle(
                        &ctx,
                        &sys_h,
                        cold_raid.instance_id,
                        false,
                    );
                });
            }
        });
        let cold_rec = get_homefront_runtime_record(&ctx, cold_raid.instance_id).unwrap();
        assert!(cold_rec.pocket_spawned);
        assert!(!cold_rec.pocket_spawn_in_flight);
        let _ = sys_h.get_ball_snapshot(cold_rec.dispatch_boss_ball_id).await;
        let has_remove_event = sys_h
            .test_with_ballpark_async(|bp| {
                bp.pending_events.iter().any(|ev| {
                    matches!(
                        ev,
                        eve_destiny::DestinyEvent::RemoveBall { .. }
                            | eve_destiny::DestinyEvent::RemoveBalls { .. }
                    )
                })
            })
            .await;
        assert!(
            !has_remove_event,
            "concurrent cold-pocket spawn must not remove/re-add pocket balls"
        );

        // Post-spawn reconciliation with `reconcile_only = false` must never overwrite concurrent
        // progress commits or live CombatState on surviving pocket balls.
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn EmergencyAid");
        enter_hf_gate_at_site(&ctx, &sess1, aid.instance_id)
            .await
            .expect("pilot enters EmergencyAid");
        let (boss_id, protectee_id) = ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid.instance_id)
                .unwrap();
            rec.elapsed_sim_secs = 25.0;
            let pid = match &mut rec.progress {
                HomefrontProgressRecord::EmergencyAid {
                    protectee_ball_id,
                    protectee_hp,
                    survival_elapsed_secs,
                    ..
                } => {
                    *protectee_hp = 85_000.0;
                    *survival_elapsed_secs = 120;
                    *protectee_ball_id
                }
                _ => unreachable!(),
            };
            (rec.dispatch_boss_ball_id, pid)
        });
        let boss_cs_init = sys_h.get_combat_state(boss_id).await.unwrap().unwrap();
        let init_hp = boss_cs_init.shield_hp + boss_cs_init.armor_hp + boss_cs_init.structure_hp;
        let dmg = (init_hp * 0.1).max(10.0);
        let _ = sys_h.apply_true_damage(boss_id, dmg).await.unwrap();
        sys_h.set_warp_scramble_strength(boss_id, 3).await.unwrap();
        let boss_cs_before = sys_h.get_combat_state(boss_id).await.unwrap().unwrap();
        let damaged_hp =
            boss_cs_before.shield_hp + boss_cs_before.armor_hp + boss_cs_before.structure_hp;
        assert!(damaged_hp < init_hp);

        sys_h.try_remove_ball(protectee_id);
        let _ = sys_h.get_ball_snapshot(protectee_id).await;
        spawn_or_reconcile_pocket_entities_with_handle(&ctx, &sys_h, aid.instance_id, false);
        let _ = sys_h.get_ball_snapshot(protectee_id).await;
        assert!(sys_h.view().balls.contains_key(&protectee_id));
        let boss_cs_after = sys_h.get_combat_state(boss_id).await.unwrap().unwrap();
        let after_hp =
            boss_cs_after.shield_hp + boss_cs_after.armor_hp + boss_cs_after.structure_hp;
        assert!((after_hp - damaged_hp).abs() < 1e-6);
        assert_eq!(boss_cs_after.warp_scramble_strength, 3);
        let aid_after = get_homefront_runtime_record(&ctx, aid.instance_id).unwrap();
        assert!(!aid_after.pocket_spawn_in_flight);
        assert!((aid_after.elapsed_sim_secs - 25.0).abs() < 1e-6);
        assert!(matches!(
            aid_after.progress,
            HomefrontProgressRecord::EmergencyAid {
                protectee_hp,
                survival_elapsed_secs: 120,
                ..
            } if (protectee_hp - 85_000.0).abs() < 1e-6
        ));
    }

    #[tokio::test]
    async fn homefront_pocket_spawn_lease_blocks_inflight_and_skips_serde_roundtrip() {
        // 1. `pocket_spawn_in_flight` must never serialize/persist across restarts (`#[serde(skip)]`).
        let leased_rec = eve_db::HomefrontRuntimeRecord {
            instance_id: 999_999,
            pocket_spawned: true,
            pocket_spawn_in_flight: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&leased_rec).expect("serialize HomefrontRuntimeRecord");
        let roundtrip: eve_db::HomefrontRuntimeRecord =
            serde_json::from_str(&json).expect("deserialize HomefrontRuntimeRecord");
        assert!(roundtrip.pocket_spawned);
        assert!(
            !roundtrip.pocket_spawn_in_flight,
            "pocket_spawn_in_flight must default to false after deserialization"
        );

        // 2. While `pocket_spawn_in_flight` is held post-claim and anchor balls are absent, both a
        //    concurrent `reconcile_only = false` caller and 1 Hz `reconcile_only = true` tick skip.
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let raid_lease =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid for lease test");
        let (raid_boss_id, raid_freighter_id, raid_depot_id) = ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&raid_lease.instance_id)
                .unwrap();
            rec.pocket_spawned = true;
            rec.pocket_spawn_in_flight = true;
            let (fid, did) = match &rec.progress {
                HomefrontProgressRecord::Raid {
                    freighter_ball_id,
                    delivery_depot_ball_id,
                    ..
                } => (*freighter_ball_id, *delivery_depot_ball_id),
                _ => unreachable!(),
            };
            (rec.dispatch_boss_ball_id, fid, did)
        });
        let _ = sys_h.get_ball_snapshot(raid_lease.beacon_ball_id).await;
        sys_h
            .test_with_ballpark_mut_async(|bp| bp.pending_events.clear())
            .await;
        let balls_before = sys_h.view().balls.len();

        spawn_or_reconcile_pocket_entities_with_handle(&ctx, &sys_h, raid_lease.instance_id, false);
        crate::services::pve_homefront_runtime::reconcile_homefront_pocket_after_restart_sync(
            &ctx,
            &sys_h,
            raid_lease.instance_id,
        );
        let _ = sys_h.get_ball_snapshot(raid_lease.beacon_ball_id).await;

        assert_eq!(sys_h.view().balls.len(), balls_before);
        assert!(!sys_h.view().balls.contains_key(&raid_boss_id));
        assert!(!sys_h.view().balls.contains_key(&raid_freighter_id));
        assert!(!sys_h.view().balls.contains_key(&raid_depot_id));
        let leased_events = sys_h
            .test_with_ballpark_async(|bp| {
                bp.pending_events.iter().any(|ev| {
                    matches!(
                        ev,
                        eve_destiny::DestinyEvent::RemoveBall { .. }
                            | eve_destiny::DestinyEvent::RemoveBalls { .. }
                            | eve_destiny::DestinyEvent::AddBalls { .. }
                            | eve_destiny::DestinyEvent::AddBalls2 { .. }
                    )
                })
            })
            .await;
        assert!(
            !leased_events,
            "in-flight pocket lease must prevent both pilot and 1 Hz reconcile from spawning or removing balls"
        );
        assert!(
            get_homefront_runtime_record(&ctx, raid_lease.instance_id)
                .unwrap()
                .pocket_spawn_in_flight,
            "non-owner callers must leave active owner's in-flight lease intact"
        );

        // 3. Clearing the lease (restart recovery) permits 1 Hz reconciliation to restore anchors cleanly.
        ctx.db.with_mut_snapshot(|snap| {
            snap.dungeon_runtime
                .homefront_runtimes
                .get_mut(&raid_lease.instance_id)
                .unwrap()
                .pocket_spawn_in_flight = false;
        });
        crate::services::pve_homefront_runtime::reconcile_homefront_pocket_after_restart_sync(
            &ctx,
            &sys_h,
            raid_lease.instance_id,
        );
        let _ = sys_h.get_ball_snapshot(raid_depot_id).await;
        assert!(sys_h.view().balls.contains_key(&raid_boss_id));
        assert!(sys_h.view().balls.contains_key(&raid_freighter_id));
        assert!(sys_h.view().balls.contains_key(&raid_depot_id));
        let recovered_rec = get_homefront_runtime_record(&ctx, raid_lease.instance_id).unwrap();
        assert!(!recovered_rec.pocket_spawn_in_flight);
        assert!(!recovered_rec.spawned_ball_ids.is_empty());

        sys_h
            .test_with_ballpark_mut_async(|bp| bp.pending_events.clear())
            .await;
        crate::services::pve_homefront_runtime::reconcile_homefront_pocket_after_restart_sync(
            &ctx,
            &sys_h,
            raid_lease.instance_id,
        );
        let _ = sys_h.get_ball_snapshot(raid_depot_id).await;
        let remove_after_recover = sys_h
            .test_with_ballpark_async(|bp| {
                bp.pending_events.iter().any(|ev| {
                    matches!(
                        ev,
                        eve_destiny::DestinyEvent::RemoveBall { .. }
                            | eve_destiny::DestinyEvent::RemoveBalls { .. }
                    )
                })
            })
            .await;
        assert!(!remove_after_recover);
    }

    #[tokio::test]
    async fn homefront_grace_timer_despawn_and_reseed_regression() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let pilot = seed_hf_pilot(&ctx, 7941, 991_401, 891_401, 16_236, sys_id, &[]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        ctx.db.with_mut_snapshot(|snap| {
            crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
                &ctx.sde,
                &mut snap.pve_special_sites,
                sys_id,
            );
        });
        ensure_homefront_outer_entries_sync(&ctx, Some(sys_id), None);
        let (inst1, inst2) = ctx.db.with_snapshot(|snap| {
            let list = &snap.pve_special_sites.homefront_sites[&sys_id];
            assert_eq!(list.len(), 2);
            (list[0].instance_id, list[1].instance_id)
        });

        enter_hf_gate_at_site(&ctx, &pilot, inst1)
            .await
            .expect("enter initial site 1");
        let (time_limit, old_beacon, old_gate) = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&inst1];
            (
                r.blueprint.time_limit_secs,
                r.outer_beacon_ball_id,
                r.outer_gate_ball_id,
            )
        });
        sys_h.step_manual((time_limit as f64) + 5.0).await.unwrap();
        tick_homefront_operations_sync(&ctx);

        let failed_at = ctx.now_unix();
        let mid_rec = get_homefront_runtime_record(&ctx, inst1).expect("retained during grace");
        assert!(mid_rec.failed);
        assert_eq!(mid_rec.despawn_at_sec, failed_at + HOMEFRONT_RESEED_GRACE_SECS);

        // Before grace deadline, site remains present.
        ctx.advance_secs(HOMEFRONT_RESEED_GRACE_SECS - 10);
        tick_homefront_operations_sync(&ctx);
        assert!(get_homefront_runtime_record(&ctx, inst1).is_some());

        // Past grace deadline, finished site despawns and replacement site reseeds monotonically.
        ctx.advance_secs(20);
        tick_homefront_operations_sync(&ctx);
        assert!(get_homefront_runtime_record(&ctx, inst1).is_none());

        let (live_ids, inst3_pos, inst2_pos, inst2_beacon, inst3_beacon, inst3_gate) =
            ctx.db.with_snapshot(|snap| {
                let list = &snap.pve_special_sites.homefront_sites[&sys_id];
                assert_eq!(list.len(), 2);
                assert!(!list.iter().any(|s| s.instance_id == inst1));
                let inst3 = list
                    .iter()
                    .find(|s| s.instance_id != inst2)
                    .expect("reseeded instance")
                    .instance_id;
                assert!(inst3 >= 950_001 && inst3 != inst1 && inst3 != inst2);
                let r2 = &snap.dungeon_runtime.homefront_runtimes[&inst2];
                let r3 = &snap.dungeon_runtime.homefront_runtimes[&inst3];
                (
                    list.iter().map(|s| s.instance_id).collect::<Vec<_>>(),
                    r3.site_position,
                    r2.site_position,
                    r2.outer_beacon_ball_id,
                    r3.outer_beacon_ball_id,
                    r3.outer_gate_ball_id,
                )
            });
        assert_eq!(live_ids.len(), 2);
        let _ = sys_h.get_ball_snapshot(inst3_beacon).await;
        assert!(!sys_h.view().balls.contains_key(&old_beacon));
        assert!(!sys_h.view().balls.contains_key(&old_gate));
        assert!(
            DVec3::from_array(inst3_pos).distance(DVec3::from_array(inst2_pos)) > 1.0e9,
            "reseeded site must occupy free slot instead of overlapping surviving site"
        );
        assert!(sys_h.view().balls.contains_key(&inst3_beacon));
        assert!(sys_h.view().balls.contains_key(&inst3_gate));

        // Warping to either surviving `inst2` or reseeded `inst3` after slice retention must
        // match `rt.site_position` rather than shifted `homefront_sites` slice indices.
        sys_h.try_remove_ball(inst2_beacon);
        sys_h.try_remove_ball(inst3_beacon);
        let _ = sys_h.get_ball_snapshot(inst3_beacon).await;
        assert!(on_homefront_warp_landed(&ctx, 991_401, sys_id, DVec3::from_array(inst3_pos)).await);
        let _ = sys_h.get_ball_snapshot(inst3_beacon).await;
        assert!(sys_h.view().balls.contains_key(&inst3_beacon));
        assert!(
            !sys_h.view().balls.contains_key(&inst2_beacon),
            "warp to reseeded inst3 position must not misroute to surviving inst2"
        );
        assert!(on_homefront_warp_landed(&ctx, 991_401, sys_id, DVec3::from_array(inst2_pos)).await);
        let _ = sys_h.get_ball_snapshot(inst2_beacon).await;
        assert!(sys_h.view().balls.contains_key(&inst2_beacon));

        // Legacy finished runtime with `despawn_at_sec == 0` uses fallback and keeps cold system Cold.
        let cold_sys: SolarSystemId = 30_002_187;
        let legacy_id = 77_990_001_i64;
        let now_cold = ctx.now_unix();
        ctx.db.with_mut_snapshot(|snap| {
            snap.dungeon_runtime.homefront_runtimes.insert(
                legacy_id,
                eve_db::HomefrontRuntimeRecord {
                    solar_system_id: cold_sys,
                    instance_id: legacy_id,
                    completed: true,
                    last_tick_sec: now_cold.saturating_sub(HOMEFRONT_RESEED_GRACE_SECS + 5),
                    expires_at_sec: now_cold.saturating_sub(HOMEFRONT_RESEED_GRACE_SECS + 5),
                    despawn_at_sec: 0,
                    ..Default::default()
                },
            );
        });
        tick_homefront_operations_sync(&ctx);
        assert!(get_homefront_runtime_record(&ctx, legacy_id).is_none());
        assert!(ctx.systems.get_handle(cold_sys).is_none());
    }

    #[tokio::test]
    async fn homefront_hot_path_hooks_zero_tx_on_non_homefront_events() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let pilot = seed_hf_pilot(&ctx, 7951, 991_501, 891_501, 621, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("pilot enters Raid");
        let warp_pos = ctx.db.with_snapshot(|snap| {
            DVec3::from_array(snap.dungeon_runtime.homefront_runtimes[&raid.instance_id].site_position)
        });

        let tx0 = ctx.db.tx_commit_count();

        // Matching outer warp arrival on already-materialized site uses read-only snapshot (0 DB writes).
        assert!(on_homefront_warp_landed(&ctx, 991_501, sys_id, warp_pos).await);
        assert_eq!(ctx.db.tx_commit_count(), tx0);

        // Unrelated events across all 11 hot-path hooks perform 0 DB write transactions.
        assert!(!on_homefront_warp_landed(&ctx, 991_501, sys_id, DVec3::new(9.0e12, 0.0, 0.0)).await);
        on_homefront_combat_damage_event_sync(&ctx, Some(991_501), 891_501, 99_999_901, 500.0);
        assert!(
            on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                99_999_902,
                Some(991_501),
            )
            .await
            .is_none()
        );
        on_homefront_ore_mined(&ctx, 991_501, 891_501, sys_id, 99_999_903, 77_524, 100, 0, 1_000)
            .await;
        assert!(!on_homefront_structure_hacked(&ctx, 991_501, sys_id, 99_999_904).await);
        assert!(!on_homefront_wreck_salvaged(&ctx, 991_501, sys_id, 99_999_905).await);
        on_homefront_cargo_scanned(&ctx, 991_501, sys_id, 99_999_906, &[(81_383, 1)]).await;
        on_homefront_item_moved_sync(&ctx, 991_501, 99_999_907, HOMEFRONT_RAID_CRATE_TYPE_ID, 1);
        on_homefront_inventory_event_sync(
            &ctx,
            991_501,
            Some(sys_id),
            99_999_908,
            HOMEFRONT_RAID_CRATE_TYPE_ID,
        );
        on_homefront_cap_warfare_event_sync(&ctx, 991_501, Some(sys_id), 99_999_909, 500.0, true);
        on_homefront_remote_repair_event_sync(&ctx, 991_501, Some(sys_id), 99_999_910, 500.0);

        assert_eq!(
            ctx.db.tx_commit_count(),
            tx0,
            "all 11 Homefront hot-path hooks must perform 0 DB write TXs on non-matching targets"
        );
    }

    #[tokio::test]
    async fn homefront_raid_depot_unentered_withdrawal_preserves_entered_pilot_credit() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let entered_id = 991_601_i64;
        let entered_ship = 891_601_i64;
        let outsider_id = 991_602_i64;
        let outsider_ship = 891_602_i64;
        let entered_sess = seed_hf_pilot(&ctx, 7961, entered_id, entered_ship, 649, sys_id, &[]).await;
        let _outsider_sess =
            seed_hf_pilot(&ctx, 7962, outsider_id, outsider_ship, 649, sys_id, &[]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        enter_hf_gate_at_site(&ctx, &entered_sess, raid.instance_id)
            .await
            .expect("entered pilot joins Raid");

        // Drop 2 valid Raid crates using outsider kills so `entered_id` starts with 0 damage credit.
        for _ in 0..2 {
            let hid = ctx.db.with_snapshot(|snap| {
                match &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id].progress {
                    HomefrontProgressRecord::Raid {
                        active_hauler_ball_id: Some(h),
                        ..
                    } => *h,
                    other => panic!("expected active hauler, got {other:?}"),
                }
            });
            sys_h.set_warp_scramble_strength(hid, 3).await.unwrap();
            let _ = on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                hid,
                Some(outsider_id),
            )
            .await
            .expect("tackled hauler kill drops Raid crate");
        }

        let (depot_id, crate_1, crate_2, loot_tid) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid {
                    delivery_depot_ball_id,
                    dropped_crate_item_ids,
                    ..
                } => (
                    *delivery_depot_ball_id,
                    dropped_crate_item_ids[0],
                    dropped_crate_item_ids[1],
                    rec.blueprint
                        .loot_commodity_type_id
                        .unwrap_or(HOMEFRONT_RAID_CRATE_TYPE_ID),
                ),
                _ => unreachable!(),
            }
        });

        // Entered pilot A delivers C1 -> cargo_delivered == 1, contributions[A].cargo_delivered == 1.
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(it) = snap.items.get_mut(&crate_1) {
                it.location_id = depot_id;
                it.owner_id = entered_id;
            }
        });
        on_homefront_item_moved_sync(&ctx, entered_id, depot_id, loot_tid, 1);
        let st_1 = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_1.progress,
            HomefrontArchetypeProgress::Raid {
                cargo_delivered: 1,
                ..
            }
        ));
        assert_eq!(st_1.contributions[&entered_id].cargo_delivered, 1);
        assert!(st_1.contributions[&entered_id].qualifies());

        // Unentered pilot B delivers C2 -> cargo_delivered == 2, contributions[B] absent.
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(it) = snap.items.get_mut(&crate_2) {
                it.location_id = depot_id;
                it.owner_id = outsider_id;
            }
        });
        on_homefront_item_moved_sync(&ctx, outsider_id, depot_id, loot_tid, 1);
        let st_2 = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_2.progress,
            HomefrontArchetypeProgress::Raid {
                cargo_delivered: 2,
                ..
            }
        ));
        assert_eq!(st_2.contributions[&entered_id].cargo_delivered, 1);
        assert!(!st_2.contributions.contains_key(&outsider_id));

        // Entered pilot A withdraws B's crate C2 while A's crate C1 stays inside `depot_id`.
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(it) = snap.items.get_mut(&crate_2) {
                it.location_id = entered_ship;
                it.owner_id = entered_id;
            }
        });
        on_homefront_inventory_event_sync(&ctx, entered_id, Some(sys_id), depot_id, loot_tid);

        let st_after = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_after.progress,
            HomefrontArchetypeProgress::Raid {
                cargo_delivered: 1,
                ..
            }
        ));
        assert_eq!(st_after.contributions[&entered_id].cargo_delivered, 1);
        assert!(st_after.contributions[&entered_id].qualifies());
        assert!(!st_after.contributions.contains_key(&outsider_id));
    }

    #[tokio::test]
    async fn homefront_partial_mid_spawn_recovery_tracks_live_boss_and_escorts() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let baseline_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();

        let pilot_id = 991_701_i64;
        let ship_id = 891_701_i64;
        let pilot = seed_hf_pilot(&ctx, 7971, pilot_id, ship_id, 621, sys_id, &[]).await;

        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        let (
            boss_id,
            boss_tid,
            boss_pos,
            escorts,
            freighter_id,
            depot_id,
            outer_beacon_id,
            outer_gate_id,
        ) = ctx.db.with_mut_snapshot(|snap| {
            let (pos, esc_tids, boss_id, boss_tid, fid, did, ob_id, og_id) = {
                let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
                let pos = DVec3::from_array(rec.pocket_position);
                let (fid, did) = match &rec.progress {
                    HomefrontProgressRecord::Raid {
                        freighter_ball_id,
                        delivery_depot_ball_id,
                        ..
                    } => (*freighter_ball_id, *delivery_depot_ball_id),
                    _ => unreachable!(),
                };
                (
                    pos,
                    rec.blueprint.escort_wave_type_ids.clone(),
                    rec.dispatch_boss_ball_id,
                    rec.blueprint.dispatch_commander_type_id,
                    fid,
                    did,
                    rec.outer_beacon_ball_id,
                    rec.outer_gate_ball_id,
                )
            };
            let escorts: Vec<(i64, TypeId, DVec3)> = esc_tids
                .into_iter()
                .enumerate()
                .map(|(idx, tid)| {
                    snap.next_entity_id += 1;
                    (
                        snap.next_entity_id,
                        tid,
                        pos + DVec3::new(3_000.0 + (idx as f64) * 1_500.0, -2_000.0, 0.0),
                    )
                })
                .collect();
            (
                boss_id,
                boss_tid,
                pos + DVec3::new(0.0, 0.0, 2_500.0),
                escorts,
                fid,
                did,
                ob_id,
                og_id,
            )
        });
        assert!(!escorts.is_empty(), "Raid blueprint must seed at least one escort");
        let (esc0_id, esc0_tid, esc0_pos) = escorts[0];

        // Simulate partial mid-initial-spawn abort: `boss_id`, `escorts[0]`, and `escorts[1]` (when
        // present) are already live in `SystemActor`, while `pocket_spawned == true`,
        // `pocket_spawn_in_flight == false`, and `spawned_ball_ids` was never populated.
        sys_h
            .spawn_ball(Ball {
                id: boss_id,
                type_id: boss_tid,
                position: boss_pos,
                velocity: DVec3::ZERO,
                max_velocity: 260.0,
                inertia: 0.6,
                mass: 12_000_000.0,
                radius: 180.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await
            .unwrap();
        sys_h
            .spawn_ball(Ball {
                id: esc0_id,
                type_id: esc0_tid,
                position: esc0_pos,
                velocity: DVec3::ZERO,
                max_velocity: 260.0,
                inertia: 0.5,
                mass: 2_000_000.0,
                radius: 120.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await
            .unwrap();
        if let Some(&(esc1_id, esc1_tid, esc1_pos)) = escorts.get(1) {
            sys_h
                .spawn_ball(Ball {
                    id: esc1_id,
                    type_id: esc1_tid,
                    position: esc1_pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 260.0,
                    inertia: 0.5,
                    mass: 2_000_000.0,
                    radius: 120.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                })
                .await
                .unwrap();
        }
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&raid.instance_id)
                .unwrap();
            rec.pocket_spawned = true;
            rec.pocket_spawn_in_flight = false;
            // Counter-allocated escorts and boss are recorded atomically in `claim_res` before
            // balls spawn; keep only those partial IDs here to test recovery of missing anchors.
            rec.spawned_ball_ids = std::iter::once(boss_id)
                .chain(escorts.iter().map(|&(eid, _, _)| eid))
                .collect();
        });

        crate::services::pve_homefront_runtime::reconcile_homefront_pocket_after_restart_sync(
            &ctx,
            &sys_h,
            raid.instance_id,
        );
        let _ = sys_h.get_ball_snapshot(depot_id).await;

        let recovered = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(recovered.pocket_spawned);
        assert!(!recovered.pocket_spawn_in_flight);
        assert!(
            recovered.spawned_ball_ids.contains(&boss_id),
            "partial recovery must retain already-live dispatch boss {boss_id}"
        );
        for &(eid, _, _) in &escorts {
            assert!(
                recovered.spawned_ball_ids.contains(&eid),
                "partial recovery must retain escort {eid} in spawned_ball_ids"
            );
            assert!(sys_h.view().balls.contains_key(&eid));
        }
        let unique_spawned: std::collections::BTreeSet<i64> =
            recovered.spawned_ball_ids.iter().copied().collect();
        assert_eq!(unique_spawned.len(), recovered.spawned_ball_ids.len());

        // Admit pilot, keep pre-existing `escorts[0]` alive across combat damage, and simulate real
        // kill ordering (DB destruction hook + SystemActor ball removal) on `escorts[1]`.
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("pilot enters recovered Raid");
        on_homefront_combat_damage_event_sync(&ctx, Some(pilot_id), ship_id, esc0_id, 500.0);
        let mid_rec = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!((mid_rec.contributions[&pilot_id].damage_dealt - 500.0).abs() < 1e-6);

        if let Some(&(esc1_id, _, _)) = escorts.get(1) {
            on_homefront_combat_damage_event_sync(&ctx, Some(pilot_id), ship_id, esc1_id, 500.0);
            let killed = on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                esc1_id,
                Some(pilot_id),
            )
            .await;
            assert!(killed.is_some());
            sys_h.try_remove_ball(esc1_id);
            let _ = sys_h.get_ball_snapshot(esc1_id).await;
        } else {
            on_homefront_combat_damage_event_sync(&ctx, Some(pilot_id), ship_id, esc0_id, 500.0);
        }
        let post_kill = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(post_kill.contributions[&pilot_id].damage_dealt >= 1_000.0);
        assert!(post_kill.contributions[&pilot_id].qualifies());
        assert!(
            sys_h.view().balls.contains_key(&esc0_id),
            "pre-existing live esc0 {esc0_id} must still be in SystemActor before site failure"
        );

        // Expire site timer -> failure despawns `boss_id`, pre-existing live `escorts[0]`, all
        // remaining escorts, and all anchors cleanly.
        let time_limit = recovered.blueprint.time_limit_secs;
        sys_h.step_manual((time_limit as f64) + 5.0).await.unwrap();
        tick_homefront_operations_sync(&ctx);
        let _ = sys_h.get_ball_snapshot(boss_id).await;

        let failed_rec = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(failed_rec.failed);
        let after_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        assert!(!after_balls.contains(&boss_id));
        for &(eid, _, _) in &escorts {
            assert!(!after_balls.contains(&eid), "escort {eid} must despawn on site failure");
        }
        for &bid in &recovered.spawned_ball_ids {
            assert!(
                !after_balls.contains(&bid),
                "recovered spawned ball {bid} must despawn on site failure"
            );
        }
        assert!(!after_balls.contains(&outer_beacon_id));
        assert!(!after_balls.contains(&outer_gate_id));
        assert!(!after_balls.contains(&freighter_id));
        assert!(!after_balls.contains(&depot_id));
        let mut expected_remaining = baseline_balls;
        expected_remaining.insert(ship_id);
        assert_eq!(after_balls, expected_remaining);
    }

    #[tokio::test]
    async fn homefront_noop_combat_repair_scan_and_outer_sync_avoid_write_txs() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let entered_id = 991_801_i64;
        let entered_ship = 891_801_i64;
        let outsider_id = 991_802_i64;
        let outsider_ship = 891_802_i64;
        let entered_sess =
            seed_hf_pilot(&ctx, 7981, entered_id, entered_ship, 16_236, sys_id, &[]).await;
        let _outsider_sess =
            seed_hf_pilot(&ctx, 7982, outsider_id, outsider_ship, 16_236, sys_id, &[]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        let dread =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_320).expect("spawn DreadAssault");
        let sig =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_309).expect("spawn Signal");
        let traf =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn TrafficStop");
        for site in [&raid, &dread, &sig, &traf] {
            enter_hf_gate_at_site(&ctx, &entered_sess, site.instance_id)
                .await
                .expect("entered pilot joins site");
        }

        let (raid_boss, dread_id, dread_base, sig_relay, smuggler0) = ctx.db.with_snapshot(|snap| {
            let hr = &snap.dungeon_runtime.homefront_runtimes;
            let (did, bid) = match &hr[&dread.instance_id].progress {
                HomefrontProgressRecord::DreadAssault {
                    dread_ball_id,
                    base_ball_id,
                    ..
                } => (*dread_ball_id, *base_ball_id),
                _ => unreachable!(),
            };
            let rel = match &hr[&sig.instance_id].progress {
                HomefrontProgressRecord::SuspiciousSignal { relay_ball_id, .. } => *relay_ball_id,
                _ => unreachable!(),
            };
            let sm0 = match &hr[&traf.instance_id].progress {
                HomefrontProgressRecord::TrafficStop {
                    smuggler_ball_ids, ..
                } => smuggler_ball_ids[0],
                _ => unreachable!(),
            };
            (hr[&raid.instance_id].dispatch_boss_ball_id, did, bid, rel, sm0)
        });

        // Pre-scan `smuggler0` once so subsequent unentered rescan is a true no-op.
        on_homefront_cargo_scanned(
            &ctx,
            outsider_id,
            sys_id,
            smuggler0,
            &[(HOMEFRONT_TRAFFIC_CONTRABAND_TYPE_ID as i32, 1)],
        )
        .await;

        let salv_unstarted =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn unstarted Salvage");
        // Verify `salv_unstarted` is already in `homefront_runtimes` and settle initial
        // system-seeded site materialization before measuring steady-state zero-TX behavior.
        assert!(ctx.db.with_snapshot(|snap| snap
            .dungeon_runtime
            .homefront_runtimes
            .contains_key(&salv_unstarted.instance_id)));
        ensure_homefront_outer_entries_sync(&ctx, Some(sys_id), None);

        let tx0 = ctx.db.tx_commit_count();

        // NPC-to-allied-Dreadnought hits, unentered hits on NPCs/locked relay/unsieged base,
        // unentered remote repair on Dreadnought, unentered rescan, and read-only outer-entry
        // reconciliation (including respawning an unstarted site's missing beacon) must commit 0 DB writes.
        on_homefront_combat_damage_event_sync(&ctx, None, 0, dread_id, 500.0);
        on_homefront_combat_damage_event_sync(&ctx, Some(outsider_id), outsider_ship, raid_boss, 500.0);
        on_homefront_combat_damage_event_sync(&ctx, Some(outsider_id), outsider_ship, sig_relay, 500.0);
        on_homefront_combat_damage_event_sync(&ctx, Some(outsider_id), outsider_ship, dread_base, 500.0);
        on_homefront_remote_repair_event_sync(&ctx, outsider_id, Some(sys_id), dread_id, 500.0);
        on_homefront_cargo_scanned(
            &ctx,
            outsider_id,
            sys_id,
            smuggler0,
            &[(HOMEFRONT_TRAFFIC_CONTRABAND_TYPE_ID as i32, 1)],
        )
        .await;

        ensure_homefront_outer_entries_sync(&ctx, Some(sys_id), None);
        assert_eq!(
            ctx.db.tx_commit_count(),
            tx0,
            "already-materialized outer sync and no-op combat/repair/scan hooks must perform 0 DB writes"
        );

        sys_h.try_remove_ball(salv_unstarted.beacon_ball_id);
        let _ = sys_h.get_ball_snapshot(salv_unstarted.beacon_ball_id).await;
        ensure_homefront_outer_entries_sync(&ctx, Some(sys_id), None);
        let _ = sys_h.get_ball_snapshot(salv_unstarted.beacon_ball_id).await;

        assert_eq!(
            ctx.db.tx_commit_count(),
            tx0,
            "read-only outer sync must perform 0 DB writes even when respawning an unstarted beacon"
        );
        assert!(
            sys_h.view().balls.contains_key(&salv_unstarted.beacon_ball_id),
            "read-only outer sync must respawn missing outer beacon for unstarted runtime site"
        );
    }

    #[tokio::test]
    async fn homefront_non_raid_site_cleanup_removes_asteroids_wrecks_and_contraband() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let pilot_id = 991_901_i64;
        let ship_id = 891_901_i64;
        let pilot = seed_hf_pilot(&ctx, 7991, pilot_id, ship_id, 16_236, sys_id, &[]).await;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        // Keep the unfitted test ship alive while stepping SystemActor timers inside hostile pockets.
        let _ = sys_h.try_update_combat_state(ship_id, |cs| {
            cs.shield_hp = 50_000_000.0;
            cs.max_shield_hp = 50_000_000.0;
            cs.armor_hp = 50_000_000.0;
            cs.max_armor_hp = 50_000_000.0;
            cs.structure_hp = 50_000_000.0;
            cs.max_structure_hp = 50_000_000.0;
        });

        let unrelated_id = 9_919_999_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                unrelated_id,
                InventoryItemRecord {
                    item_id: unrelated_id,
                    type_id: 34,
                    owner_id: pilot_id,
                    location_id: 60_003_760,
                    flag: InventoryFlag::Hangar,
                    quantity: 5,
                    ..Default::default()
                },
            );
        });

        // 1. TrafficStop contraband cleanup on smuggler kill, escape tick, and site failure.
        let traf = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn TrafficStop");
        enter_hf_gate_at_site(&ctx, &pilot, traf.instance_id)
            .await
            .expect("enter TrafficStop");
        let (smugglers, traf_limit) = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&traf.instance_id];
            match &r.progress {
                HomefrontProgressRecord::TrafficStop {
                    smuggler_ball_ids, ..
                } => (smuggler_ball_ids.clone(), r.blueprint.time_limit_secs),
                _ => unreachable!(),
            }
        });
        assert_eq!(smugglers.len(), 6);
        ctx.db.with_snapshot(|snap| {
            for &sid in &smugglers {
                assert_eq!(snap.items.ids_in_location(sid).count(), 1);
            }
        });
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            smugglers[0],
            Some(pilot_id),
        )
        .await;
        ctx.db.with_snapshot(|snap| {
            assert!(snap.items.contains_key(&ship_id));
            assert_eq!(snap.items.ids_in_location(smugglers[0]).count(), 0);
        });

        // Advance 90s to trigger the 1st escape checkpoint for another smuggler.
        sys_h.step_manual(91.0).await.unwrap();
        ctx.advance_secs(91);
        tick_homefront_operations_sync(&ctx);
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.items.ids_in_location(smugglers[1]).count(), 0);
        });

        // Advance past the 5th escape checkpoint (390s) -> site fails, removes remaining
        // contraband, and despawns even the 5th escaped smuggler ball from SystemActor.
        sys_h.step_manual(300.0).await.unwrap();
        ctx.advance_secs(300);
        tick_homefront_operations_sync(&ctx);
        let _ = sys_h.get_ball_snapshot(smugglers[5]).await;
        ctx.db.with_snapshot(|snap| {
            assert!(snap.items.contains_key(&ship_id));
            let rec = &snap.dungeon_runtime.homefront_runtimes[&traf.instance_id];
            assert!(rec.failed);
            for &sid in &smugglers {
                assert_eq!(snap.items.ids_in_location(sid).count(), 0);
            }
            for &sid in &smugglers[1..] {
                assert!(!sys_h.view().balls.contains_key(&sid));
            }
        });

        // 2. MetaliminalMeteoroid asteroid cleanup on failure.
        let met = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_312).expect("spawn Metaliminal");
        enter_hf_gate_at_site(&ctx, &pilot, met.instance_id)
            .await
            .expect("enter Metaliminal");
        let (met_rock, met_limit) = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&met.instance_id];
            match &r.progress {
                HomefrontProgressRecord::MetaliminalMeteoroid {
                    meteoroid_ball_id, ..
                } => (*meteoroid_ball_id, r.blueprint.time_limit_secs),
                _ => unreachable!(),
            }
        });
        assert!(ctx.db.with_snapshot(|snap| snap.asteroids.contains_key(&met_rock)));
        sys_h.step_manual((met_limit + 5) as f64).await.unwrap();
        ctx.advance_secs(met_limit + 5);
        tick_homefront_operations_sync(&ctx);
        assert!(
            !ctx.db.with_snapshot(|snap| snap.asteroids.contains_key(&met_rock)),
            "Metaliminal asteroid record must be removed on site failure"
        );

        // 3. SalvageResearch wreck item & space_object_meta cleanup on kill and failure.
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn Salvage");
        enter_hf_gate_at_site(&ctx, &pilot, sal.instance_id)
            .await
            .expect("enter Salvage");
        let (sal_wrecks, sal_limit) = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&sal.instance_id];
            match &r.progress {
                HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                    (wreck_ball_ids.clone(), r.blueprint.time_limit_secs)
                }
                _ => unreachable!(),
            }
        });
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            sal_wrecks[0],
            None,
        )
        .await;
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.items.contains_key(&sal_wrecks[0]));
            assert!(!snap.sp6_lifecycle.space_object_meta.contains_key(&sal_wrecks[0]));
            assert!(snap.items.contains_key(&sal_wrecks[1]));
        });
        sys_h.step_manual((sal_limit + 5) as f64).await.unwrap();
        ctx.advance_secs(sal_limit + 5);
        tick_homefront_operations_sync(&ctx);
        ctx.db.with_snapshot(|snap| {
            for wid in &sal_wrecks {
                assert!(!snap.items.contains_key(wid));
                assert!(!snap.item_positions.contains_key(wid));
                assert!(!snap.sp6_lifecycle.space_object_meta.contains_key(wid));
            }
            assert!(snap.items.contains_key(&unrelated_id));
        });

        // 4. AAR depleted rock cleanup, prior-wave/timeout asteroid cleanup, and cache wreck cleanup.
        let aar = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR");
        enter_hf_gate_at_site(&ctx, &pilot, aar.instance_id)
            .await
            .expect("enter AAR");
        let (aar_rocks, aar_limit) = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&aar.instance_id];
            let rocks = match &r.progress {
                HomefrontProgressRecord::AbyssalArtifactRecovery { rock_ball_ids, .. } => {
                    rock_ball_ids.clone()
                }
                _ => unreachable!(),
            };
            (rocks, r.blueprint.time_limit_secs)
        });
        // Depleting an AAR rock removes it immediately from snap.asteroids, spawned_ball_ids, and space.
        super::on_homefront_ore_mined(
            &ctx,
            pilot_id,
            ship_id,
            sys_id,
            aar_rocks[0],
            77_524,
            27,
            0,
            0,
        )
        .await;
        let _ = sys_h.get_ball_snapshot(aar_rocks[0]).await;
        ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&aar.instance_id];
            assert!(!snap.asteroids.contains_key(&aar_rocks[0]));
            assert!(!r.spawned_ball_ids.contains(&aar_rocks[0]));
            assert!(!sys_h.view().balls.contains_key(&aar_rocks[0]));
        });

        // Also ensure a quantity-0 prior-wave asteroid only present in spawned_ball_ids is cleaned on teardown.
        let depleted_prior_rock = 1_897_899_100_i64;
        let cache_id = 1_897_899_101_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.asteroids.insert(
                depleted_prior_rock,
                eve_db::AsteroidRecord {
                    asteroid_id: depleted_prior_rock,
                    type_id: 77_524,
                    solar_system_id: sys_id,
                    belt_id: 0,
                    quantity: 0,
                    initial_quantity: 27,
                    position: (0.0, 0.0, 0.0),
                    radius: 120.0,
                },
            );
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aar.instance_id)
                .unwrap();
            rec.spawned_ball_ids.push(depleted_prior_rock);
            rec.spawned_ball_ids.push(cache_id);
            if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                cache_ball_id, ..
            } = &mut rec.progress
            {
                *cache_ball_id = Some(cache_id);
            }
        });
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            cache_id,
            Some(pilot_id),
        )
        .await;
        let cache_wreck_id = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&aar.instance_id];
            r.spawned_ball_ids
                .iter()
                .copied()
                .find(|bid| {
                    snap.items
                        .get(bid)
                        .is_some_and(|it| it.type_id == HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID)
                })
                .expect("AAR cache wreck tracked in spawned_ball_ids")
        });
        assert!(sys_h.get_ball_snapshot(cache_wreck_id).await.unwrap().is_some());
        sys_h.step_manual((aar_limit + 5) as f64).await.unwrap();
        ctx.advance_secs(aar_limit + 5);
        tick_homefront_operations_sync(&ctx);
        let _ = sys_h.get_ball_snapshot(cache_wreck_id).await;
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.asteroids.contains_key(&depleted_prior_rock));
            for rid in &aar_rocks {
                assert!(!snap.asteroids.contains_key(rid));
            }
            assert!(!snap.items.contains_key(&cache_wreck_id));
            assert!(!snap.item_positions.contains_key(&cache_wreck_id));
            assert!(!sys_h.view().balls.contains_key(&cache_wreck_id));
        });

        // 5. Destroying an active AAR cache wreck directly cleans up its snap.items & snap.item_positions.
        let aar2 = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR2");
        enter_hf_gate_at_site(&ctx, &pilot, aar2.instance_id)
            .await
            .expect("enter AAR2");
        let cache2_id = 1_897_899_102_i64;
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aar2.instance_id)
                .unwrap();
            rec.spawned_ball_ids.push(cache2_id);
            if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                cache_ball_id, ..
            } = &mut rec.progress
            {
                *cache_ball_id = Some(cache2_id);
            }
        });
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            cache2_id,
            Some(pilot_id),
        )
        .await;
        let cache2_wreck_id = ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&aar2.instance_id];
            r.spawned_ball_ids
                .iter()
                .copied()
                .find(|bid| {
                    snap.items
                        .get(bid)
                        .is_some_and(|it| it.type_id == HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID)
                })
                .expect("AAR2 cache wreck tracked")
        });
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            cache2_wreck_id,
            Some(pilot_id),
        )
        .await;
        ctx.db.with_snapshot(|snap| {
            let r = &snap.dungeon_runtime.homefront_runtimes[&aar2.instance_id];
            assert!(!r.completed && !r.failed);
            assert!(!r.spawned_ball_ids.contains(&cache2_wreck_id));
            assert!(!snap.items.contains_key(&cache2_wreck_id));
            assert!(!snap.item_positions.contains_key(&cache2_wreck_id));
        });
        let _ = traf_limit;
    }

    #[test]
    fn homefront_build_runtime_record_preserves_sde_dungeon_difficulty() {
        let mut sde = (*super::shared_sde()).clone();
        if let Some(d) = sde.dungeons.get_mut(&10_347) {
            d.difficulty = Some(4);
        }
        let sde = Arc::new(sde);
        let db = Arc::new(WorldRepository::new_empty());
        let site = HomefrontSiteRecord {
            instance_id: 950_777,
            dungeon_id: 10_347,
            dungeon_name: "Raid".into(),
            solar_system_id: 30_000_142,
            optimal_fleet_size: 5,
            base_pilot_isk: 15_000_000,
            completed: false,
            reward_paid_isk: 0,
            boss_npc_ball_id: 1_897_700_001,
            boss_type_id: 77_066,
        };
        let rt = db.with_mut_snapshot(|snap| build_runtime_record_in_snap(snap, &sde, &site, 0));
        assert_eq!(rt.blueprint.difficulty, 4);
    }

    #[tokio::test]
    async fn homefront_r17_failed_gate_relocation_never_records_pilot_entry() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_001_i64;
        let ship_id = 892_001_i64;
        let pilot = seed_hf_pilot(&ctx, 8101, pilot_id, ship_id, 621, sys_id, &[]).await;
        let site = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        sys_h
            .set_ball_position(ship_id, site.site_position + DVec3::new(300.0, 0.0, 0.0))
            .await;

        let orig_item_pos = ctx
            .db
            .with_snapshot(|snap| snap.item_positions.get(&ship_id).copied());

        // 1. Injected actor relocation error aborts gate activation BEFORE recording pilot entry.
        let injected_err = activate_homefront_acceleration_gate_with_relocator(
            &ctx,
            &pilot,
            site.instance_id,
            |_sys_h, sid, cid, s_id, _inst, _orig, _landing| async move {
                Err(BridgeRpcError::ship_not_in_space(
                    sid,
                    Some(cid),
                    Some(s_id),
                    "homefront_site",
                    "simulated gate relocation failure",
                ))
            },
        )
        .await
        .expect_err("failed relocation must fail gate activation");
        assert_eq!(injected_err.code, "ShipNotInSpace");
        let rec_after_inj = get_homefront_runtime_record(&ctx, site.instance_id).unwrap();
        assert!(!rec_after_inj.started);
        assert!(rec_after_inj.entered_pilots.is_empty());
        assert!(rec_after_inj.contributions.is_empty());
        assert!(!rec_after_inj.pocket_spawned);
        assert_eq!(
            ctx.db
                .with_snapshot(|snap| snap.item_positions.get(&ship_id).copied()),
            orig_item_pos
        );

        // 2. Real relocator fails cleanly when the pilot's ship ball is missing from SystemHandle.
        sys_h.try_remove_ball(ship_id);
        let _ = sys_h.get_ball_snapshot(ship_id).await;
        let missing_err =
            activate_homefront_acceleration_gate(&ctx, &pilot, site.instance_id)
                .await
                .expect_err("missing ship ball must fail gate activation");
        assert_eq!(missing_err.code, "ShipNotInSpace");
        let rec_after_missing = get_homefront_runtime_record(&ctx, site.instance_id).unwrap();
        assert!(!rec_after_missing.started);
        assert!(rec_after_missing.entered_pilots.is_empty());
        assert!(rec_after_missing.contributions.is_empty());
        assert!(!rec_after_missing.pocket_spawned);
    }

    #[tokio::test]
    async fn homefront_rt21_failed_db_tx_spawns_zero_orphan_balls() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        // 1. Raid pocket spawn DB TX failure must spawn 0 depot/freighter/boss/escort balls.
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        let before_raid_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        ctx.db
            .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
        spawn_or_reconcile_pocket_entities_with_handle(&ctx, &sys_h, raid.instance_id, false);
        let _ = sys_h.get_ball_snapshot(raid.beacon_ball_id).await;
        let after_raid_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        assert_eq!(
            after_raid_balls, before_raid_balls,
            "failed Raid pocket DB TX must spawn 0 space balls"
        );
        let raid_rec = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(!raid_rec.pocket_spawned);
        assert!(!raid_rec.pocket_spawn_in_flight);

        // 2. Salvage Research pocket spawn DB TX failure must spawn 0 wreck/werpost balls.
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn Salvage");
        let before_sal_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        ctx.db
            .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
        spawn_or_reconcile_pocket_entities_with_handle(&ctx, &sys_h, sal.instance_id, false);
        let _ = sys_h.get_ball_snapshot(sal.beacon_ball_id).await;
        let after_sal_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        assert_eq!(
            after_sal_balls, before_sal_balls,
            "failed Salvage pocket DB TX must spawn 0 space balls"
        );

        // 3. AAR Basileus/Cache tick DB TX failure must not spawn orphan balls or set basileus_spawned.
        let pilot_id = 992_011_i64;
        let ship_id = 892_011_i64;
        let pilot = seed_hf_pilot(&ctx, 8111, pilot_id, ship_id, 32_880, sys_id, &[]).await;
        let aar = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR");
        enter_hf_gate_at_site(&ctx, &pilot, aar.instance_id)
            .await
            .expect("enter AAR");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aar.instance_id)
                .unwrap();
            if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                setup_remaining_secs,
                evacuation_active,
                extraction_window_secs,
                basileus_spawned,
                ..
            } = &mut rec.progress
            {
                *setup_remaining_secs = 0;
                *evacuation_active = true;
                *extraction_window_secs = 2;
                *basileus_spawned = false;
            }
        });
        sys_h.step_manual(5.0).await.unwrap();
        let before_bas_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        ctx.db
            .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
        tick_homefront_operations_sync(&ctx);
        let _ = sys_h.get_ball_snapshot(ship_id).await;
        let after_fail_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        assert_eq!(
            after_fail_balls, before_bas_balls,
            "failed AAR tick DB TX must spawn 0 Basileus/Cache balls"
        );
        let aar_after_fail = get_homefront_runtime_record(&ctx, aar.instance_id).unwrap();
        assert!(matches!(
            aar_after_fail.progress,
            HomefrontProgressRecord::AbyssalArtifactRecovery {
                basileus_spawned: false,
                basileus_ball_id: None,
                cache_ball_id: None,
                ..
            }
        ));

        // 4. Subsequent normal tick commits cleanly and spawns both Basileus and Cache.
        tick_homefront_operations_sync(&ctx);
        let _ = sys_h.get_ball_snapshot(ship_id).await;
        let aar_ok = get_homefront_runtime_record(&ctx, aar.instance_id).unwrap();
        let (bid, cid) = match aar_ok.progress {
            HomefrontProgressRecord::AbyssalArtifactRecovery {
                basileus_spawned: true,
                basileus_ball_id: Some(b),
                cache_ball_id: Some(c),
                ..
            } => (b, c),
            other => panic!("expected committed Basileus + Cache, got {other:?}"),
        };
        let view = sys_h.view();
        assert!(view.balls.contains_key(&bid));
        assert!(view.balls.contains_key(&cid));
    }

    #[tokio::test]
    async fn homefront_rt23_hauler_tackle_latched_before_death_prevents_escape_race() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_021_i64;
        let ship_id = 892_021_i64;
        let pilot = seed_hf_pilot(&ctx, 8121, pilot_id, ship_id, 621, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("enter Raid");

        let hauler1 = match get_homefront_runtime_record(&ctx, raid.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id: Some(hid),
                ..
            } => hid,
            other => panic!("expected active hauler, got {other:?}"),
        };

        // Scramble hauler in live ballpark, deal non-fatal damage BEFORE any 1 Hz tick, then
        // remove the ball BEFORE destruction hook (simulating death-pipeline removal race).
        let _ = sys_h
            .modify_combat_state(hauler1, |cs| {
                cs.warp_scramble_strength = 2;
            })
            .await;
        on_homefront_combat_damage_event_sync(&ctx, Some(pilot_id), ship_id, hauler1, 500.0);
        assert!(matches!(
            get_homefront_runtime_record(&ctx, raid.instance_id)
                .unwrap()
                .progress,
            HomefrontProgressRecord::Raid {
                active_hauler_tackled: true,
                ..
            }
        ));
        sys_h.try_remove_ball(hauler1);
        let _ = sys_h.get_ball_snapshot(hauler1).await;
        assert!(on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            hauler1,
            Some(pilot_id),
        )
        .await
        .is_some());

        let (hauler2, destroyed1, escaped1, dropped1) =
            match get_homefront_runtime_record(&ctx, raid.instance_id)
                .unwrap()
                .progress
            {
                HomefrontProgressRecord::Raid {
                    active_hauler_ball_id: Some(h2),
                    haulers_destroyed,
                    haulers_escaped,
                    cargo_dropped,
                    ..
                } => (h2, haulers_destroyed, haulers_escaped, cargo_dropped),
                other => panic!("expected replacement hauler, got {other:?}"),
            };
        assert_eq!(destroyed1, 1);
        assert_eq!(escaped1, 0);
        assert_eq!(dropped1, 1);

        // Untackled hauler killed without tackle counts as escaped and drops no crate.
        sys_h.try_remove_ball(hauler2);
        let _ = sys_h.get_ball_snapshot(hauler2).await;
        assert!(on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            hauler2,
            Some(pilot_id),
        )
        .await
        .is_some());
        let (hauler3, escaped2) = match get_homefront_runtime_record(&ctx, raid.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id: Some(h3),
                haulers_escaped,
                ..
            } => (h3, haulers_escaped),
            other => panic!("expected hauler 3, got {other:?}"),
        };
        assert_eq!(escaped2, 1);

        // Explicit tackle latch hook + idempotent 0-write repeat call + explicit pre-destroy flag.
        on_homefront_hauler_tackled_sync(&ctx, sys_id, hauler3);
        let tx_after_latch = ctx.db.tx_commit_count();
        on_homefront_hauler_tackled_sync(&ctx, sys_id, hauler3);
        assert_eq!(
            ctx.db.tx_commit_count(),
            tx_after_latch,
            "repeat tackle latch on already-tackled hauler must commit 0 DB writes"
        );
        sys_h.try_remove_ball(hauler3);
        let _ = sys_h.get_ball_snapshot(hauler3).await;
        assert!(on_homefront_entity_destroyed_with_tackle_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            hauler3,
            Some(pilot_id),
            Some(true),
        )
        .await
        .is_some());
        assert!(matches!(
            get_homefront_runtime_record(&ctx, raid.instance_id)
                .unwrap()
                .progress,
            HomefrontProgressRecord::Raid {
                haulers_destroyed: 2,
                cargo_dropped: 2,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn homefront_rt24_kill_triggered_aar_wave_registers_all_escort_ai_immediately() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let _sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_031_i64;
        let ship_id = 892_031_i64;
        let pilot = seed_hf_pilot(&ctx, 8131, pilot_id, ship_id, 32_880, sys_id, &[]).await;
        let aar = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR");
        enter_hf_gate_at_site(&ctx, &pilot, aar.instance_id)
            .await
            .expect("enter AAR");

        let (wave1_hostiles, hostile_faction_id, damage_profile) = ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aar.instance_id)
                .unwrap();
            let hostiles = match &mut rec.progress {
                HomefrontProgressRecord::AbyssalArtifactRecovery {
                    mutanite_units_remaining,
                    wave_hostile_ball_ids,
                    ..
                } => {
                    *mutanite_units_remaining = 0;
                    wave_hostile_ball_ids.clone()
                }
                _ => unreachable!(),
            };
            (
                hostiles,
                rec.blueprint.hostile_faction_id,
                rec.blueprint.damage_profile,
            )
        });
        assert!(!wave1_hostiles.is_empty());

        // Kill all wave 1 hostiles directly WITHOUT invoking tick_homefront_operations_sync.
        for &hid in &wave1_hostiles {
            on_homefront_combat_damage_event_sync(&ctx, Some(pilot_id), ship_id, hid, 1_500.0);
            assert!(on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                hid,
                Some(pilot_id),
            )
            .await
            .is_some());
        }

        let wave2_rec = get_homefront_runtime_record(&ctx, aar.instance_id).unwrap();
        let wave2_hostiles = match &wave2_rec.progress {
            HomefrontProgressRecord::AbyssalArtifactRecovery {
                current_wave: 2,
                wave_hostile_ball_ids,
                ..
            } => wave_hostile_ball_ids.clone(),
            other => panic!("expected wave 2 after kill-triggered clear, got {other:?}"),
        };
        assert!(!wave2_hostiles.is_empty());

        let live_npcs = crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, sys_id);
        for &old_id in &wave1_hostiles {
            assert!(
                !live_npcs.iter().any(|n| n.ball_id == old_id),
                "prior wave escort AI {old_id} must be removed on wave transition"
            );
        }
        for &new_id in &wave2_hostiles {
            let npc = live_npcs
                .iter()
                .find(|n| n.ball_id == new_id)
                .unwrap_or_else(|| {
                    panic!("wave 2 escort {new_id} must have ExtendedNpcEntity AI registered immediately without waiting for tick")
                });
            assert_eq!(npc.faction_id, hostile_faction_id);
            let expected_dv = DamageVector::new(
                damage_profile[0] * HOMEFRONT_AAR_ESCORT_DPS,
                damage_profile[1] * HOMEFRONT_AAR_ESCORT_DPS,
                damage_profile[2] * HOMEFRONT_AAR_ESCORT_DPS,
                damage_profile[3] * HOMEFRONT_AAR_ESCORT_DPS,
            );
            assert!((npc.damage_vector.em - expected_dv.em).abs() < 1e-6);
            assert!((npc.damage_vector.thermal - expected_dv.thermal).abs() < 1e-6);
            assert!((npc.damage_vector.kinetic - expected_dv.kinetic).abs() < 1e-6);
            assert!((npc.damage_vector.explosive - expected_dv.explosive).abs() < 1e-6);
        }
    }

    #[tokio::test]
    async fn homefront_rt25_kill_and_non_kill_completions_emit_lp_change_and_clear_npc_ai() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let _sys_h = ctx.systems.get_or_spawn(sys_id);
        let now = ctx.now_unix();

        let pilot_id = 992_041_i64;
        let ship_id = 892_041_i64;
        let pilot = seed_hf_pilot(&ctx, 8141, pilot_id, ship_id, 621, sys_id, &[]).await;
        let uid = pilot.user_id.unwrap();
        ctx.db
            .acquire_online_lock(uid, 8141, Some(pilot_id), true, now)
            .expect("online lock");

        // 1. Kill-triggered completion (Suspicious Signal relay destroyed).
        let sig = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_367).expect("spawn Signal");
        enter_hf_gate_at_site(&ctx, &pilot, sig.instance_id)
            .await
            .expect("enter Signal");
        let sig_rec = get_homefront_runtime_record(&ctx, sig.instance_id).unwrap();
        let relay_id = match sig_rec.progress {
            HomefrontProgressRecord::SuspiciousSignal { relay_ball_id, .. } => relay_ball_id,
            _ => unreachable!(),
        };
        let sig_ball_set: std::collections::HashSet<i64> =
            sig_rec.spawned_ball_ids.iter().copied().collect();
        assert!(
            crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, sys_id)
                .iter()
                .any(|n| sig_ball_set.contains(&n.ball_id)),
            "Suspicious Signal must have live NPC AI before completion"
        );
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&sig.instance_id)
                .unwrap();
            rec.blueprint.base_pilot_lp = 2_500;
            ensure_contribution(rec, pilot_id).damage_dealt += 2_500.0;
            if let HomefrontProgressRecord::SuspiciousSignal {
                arrays_hacked,
                vulnerability_window_secs,
                ..
            } = &mut rec.progress
            {
                *arrays_hacked = [true; 3];
                *vulnerability_window_secs = 90;
            }
        });
        let _ = ctx.drain_notifications_for_char(pilot_id);
        let accts = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            relay_id,
            Some(pilot_id),
        )
        .await
        .expect("kill-triggered Suspicious Signal completion");
        assert_eq!(accts.len(), 1);
        let kill_notifs = ctx.drain_notifications_for_char(pilot_id);
        assert!(
            kill_notifs.iter().any(|n| n.event == "OnLPChange"),
            "kill-triggered completion must emit OnLPChange via unified tx.effects"
        );
        assert!(
            !crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, sys_id)
                .iter()
                .any(|n| sig_ball_set.contains(&n.ball_id)),
            "kill-triggered completion must remove all site NPC AI entities"
        );

        // 2. Non-kill completion (Emergency Aid complete_homefront_operation_and_pay).
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        enter_hf_gate_at_site(&ctx, &pilot, aid.instance_id)
            .await
            .expect("enter Aid");
        let aid_rec = get_homefront_runtime_record(&ctx, aid.instance_id).unwrap();
        let aid_ball_set: std::collections::HashSet<i64> =
            aid_rec.spawned_ball_ids.iter().copied().collect();
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid.instance_id)
                .unwrap();
            rec.blueprint.base_pilot_lp = 2_500;
            ensure_contribution(rec, pilot_id).repair_hp += 3_000.0;
            if let HomefrontProgressRecord::EmergencyAid {
                survival_elapsed_secs,
                required_survival_secs,
                ..
            } = &mut rec.progress
            {
                *survival_elapsed_secs = *required_survival_secs;
            }
        });
        let _ = ctx.drain_notifications_for_char(pilot_id);
        let summary = complete_homefront_operation_and_pay(&ctx, &pilot, aid.instance_id)
            .await
            .expect("non-kill Emergency Aid completion");
        assert_eq!(summary.eligible_pilot_count, 1);
        let non_kill_notifs = ctx.drain_notifications_for_char(pilot_id);
        assert!(
            non_kill_notifs.iter().any(|n| n.event == "OnLPChange"),
            "non-kill completion must emit OnLPChange"
        );
        assert!(
            !crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, sys_id)
                .iter()
                .any(|n| aid_ball_set.contains(&n.ball_id)),
            "non-kill completion must remove all site NPC AI entities"
        );
    }

    #[tokio::test]
    async fn homefront_rt28_empty_system_tick_completion_marks_completed_without_looping() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_051_i64;
        let ship_id = 892_051_i64;
        let pilot = seed_hf_pilot(&ctx, 8151, pilot_id, ship_id, 621, sys_id, &[]).await;
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        enter_hf_gate_at_site(&ctx, &pilot, aid.instance_id)
            .await
            .expect("enter Aid");

        let bal_before = ctx.db.with_snapshot(|s| s.characters[&pilot_id].balance);
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid.instance_id)
                .unwrap();
            rec.blueprint.base_pilot_lp = 2_500;
            ensure_contribution(rec, pilot_id).repair_hp += 3_000.0;
            if let HomefrontProgressRecord::EmergencyAid {
                survival_elapsed_secs,
                required_survival_secs,
                ..
            } = &mut rec.progress
            {
                *survival_elapsed_secs = required_survival_secs.saturating_sub(1);
            }
            if let Some(ch) = snap.characters.get_mut(&pilot_id) {
                ch.station_id = Some(60_003_760);
            }
        });

        sys_h.step_manual(2.0).await.unwrap();
        tick_homefront_operations_sync(&ctx);
        let _ = sys_h.get_ball_snapshot(aid.beacon_ball_id).await;

        let post = get_homefront_runtime_record(&ctx, aid.instance_id).unwrap();
        assert!(post.completed, "empty-system objective completion must mark completed");
        assert!(!post.failed, "empty-system objective completion must not loop into failure");
        assert_eq!(
            ctx.db.with_snapshot(|s| s.characters[&pilot_id].balance),
            bal_before,
            "docked contributor receives zero payout"
        );
        assert!(!sys_h.view().balls.contains_key(&aid.beacon_ball_id));

        // Subsequent ticks stay cleanly completed (no timer failure or error loop).
        sys_h.step_manual(1_200.0).await.unwrap();
        tick_homefront_operations_sync(&ctx);
        let post2 = get_homefront_runtime_record(&ctx, aid.instance_id).unwrap();
        assert!(post2.completed && !post2.failed);
    }

    #[tokio::test]
    async fn homefront_rt29_payout_eligibility_rejects_unknown_unentered_and_docked_pilots() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let _sys_h = ctx.systems.get_or_spawn(sys_id);

        let entered_id = 992_061_i64;
        let docked_id = 992_062_i64;
        let unentered_id = 992_063_i64;
        let unknown_id = 999_999_064_i64;
        let entered = seed_hf_pilot(&ctx, 8161, entered_id, 892_061, 621, sys_id, &[]).await;
        let docked = seed_hf_pilot(&ctx, 8162, docked_id, 892_062, 621, sys_id, &[]).await;
        let _unentered = seed_hf_pilot(&ctx, 8163, unentered_id, 892_063, 621, sys_id, &[]).await;

        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        enter_hf_gate_at_site(&ctx, &entered, aid.instance_id)
            .await
            .expect("entered joins");
        enter_hf_gate_at_site(&ctx, &docked, aid.instance_id)
            .await
            .expect("docked joins");

        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid.instance_id)
                .unwrap();
            rec.entered_pilots
                .insert(unknown_id, HomefrontShipEligibilityRecord::default());
            for cid in [entered_id, docked_id, unentered_id, unknown_id] {
                ensure_contribution(rec, cid).repair_hp += 3_000.0;
            }
            if let HomefrontProgressRecord::EmergencyAid {
                survival_elapsed_secs,
                required_survival_secs,
                ..
            } = &mut rec.progress
            {
                *survival_elapsed_secs = *required_survival_secs;
            }
            if let Some(ch) = snap.characters.get_mut(&docked_id) {
                ch.station_id = Some(60_003_760);
            }
            let rec_ro = &snap.dungeon_runtime.homefront_runtimes[&aid.instance_id];
            assert!(is_contributor_eligible_for_payout_in_snap(snap, rec_ro, entered_id));
            assert!(!is_contributor_eligible_for_payout_in_snap(snap, rec_ro, docked_id));
            assert!(!is_contributor_eligible_for_payout_in_snap(snap, rec_ro, unentered_id));
            assert!(!is_contributor_eligible_for_payout_in_snap(snap, rec_ro, unknown_id));
        });

        let summary = complete_homefront_operation_and_pay(&ctx, &entered, aid.instance_id)
            .await
            .expect("settle Aid");
        assert_eq!(summary.eligible_pilot_count, 1);
        assert_eq!(summary.payouts.len(), 1);
        assert_eq!(summary.payouts[0].character_id, entered_id);
    }

    #[tokio::test]
    async fn homefront_rt38_and_pve092_live_ballpark_authority_and_nan_inf_sanitization() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_071_i64;
        let ship_id = 892_071_i64;
        let pilot = seed_hf_pilot(&ctx, 8171, pilot_id, ship_id, 587, sys_id, &[]).await;

        // 1. RT-38: DreadAssault live ballpark capacitor drops (e.g. hostile neut) are authoritative.
        let dread = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_320).expect("spawn Dread");
        enter_hf_gate_at_site(&ctx, &pilot, dread.instance_id)
            .await
            .expect("enter Dread");
        let dread_id = match get_homefront_runtime_record(&ctx, dread.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::DreadAssault { dread_ball_id, .. } => dread_ball_id,
            _ => unreachable!(),
        };
        let _ = sys_h
            .modify_combat_state(dread_id, |cs| {
                cs.capacitor = 5_000.0;
            })
            .await;
        sys_h.step_manual(1.5).await.unwrap();
        tick_homefront_operations_sync(&ctx);
        assert!(matches!(
            get_homefront_runtime_record(&ctx, dread.instance_id)
                .unwrap()
                .progress,
            HomefrontProgressRecord::DreadAssault { capacitor_gj, .. } if (capacitor_gj - 5_000.0).abs() < 1e-3
        ));

        // Drop live ballpark cap below persisted shadow -> immediate status read AND next tick agree.
        let _ = sys_h
            .modify_combat_state(dread_id, |cs| {
                cs.capacitor = 1_200.0;
            })
            .await;
        let live_state = get_homefront_runtime_state(&ctx, dread.instance_id).unwrap();
        assert!(matches!(
            live_state.progress,
            HomefrontArchetypeProgress::DreadAssault { capacitor_gj, .. } if (capacitor_gj - 1_200.0).abs() < 1e-3
        ));
        sys_h.step_manual(1.5).await.unwrap();
        tick_homefront_operations_sync(&ctx);
        assert!(matches!(
            get_homefront_runtime_record(&ctx, dread.instance_id)
                .unwrap()
                .progress,
            HomefrontProgressRecord::DreadAssault { capacitor_gj, .. } if (capacitor_gj - 1_200.0).abs() < 1e-3
        ));

        // 2. PVE-092: Non-finite live ballpark values (NaN / +Inf / -Inf) must sanitize cleanly
        // without panicking or poisoning WorldRepository.
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        let rift = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_714).expect("spawn Rift");
        enter_hf_gate_at_site(&ctx, &pilot, aid.instance_id)
            .await
            .expect("enter Aid");
        enter_hf_gate_at_site(&ctx, &pilot, rift.instance_id)
            .await
            .expect("enter Rift");
        let prot_id = match get_homefront_runtime_record(&ctx, aid.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::EmergencyAid {
                protectee_ball_id, ..
            } => protectee_ball_id,
            _ => unreachable!(),
        };
        let rift_arr0 = match get_homefront_runtime_record(&ctx, rift.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::StabilizeRift { array_ball_ids, .. } => array_ball_ids[0],
            _ => unreachable!(),
        };
        let _ = sys_h
            .modify_combat_state(dread_id, |cs| {
                cs.capacitor = f64::NAN;
            })
            .await;
        let _ = sys_h
            .modify_combat_state(prot_id, |cs| {
                cs.shield_hp = f64::INFINITY;
                cs.armor_hp = f64::NEG_INFINITY;
            })
            .await;
        let _ = sys_h
            .modify_combat_state(rift_arr0, |cs| {
                cs.capacitor = f64::NAN;
            })
            .await;

        sys_h.step_manual(1.5).await.unwrap();
        tick_homefront_operations_sync(&ctx);
        on_homefront_cap_warfare_event_sync(&ctx, pilot_id, Some(sys_id), dread_id, 500.0, true);
        on_homefront_cap_warfare_event_sync(&ctx, pilot_id, Some(sys_id), rift_arr0, 500.0, false);
        on_homefront_remote_repair_event_sync(&ctx, pilot_id, Some(sys_id), prot_id, 500.0);

        for inst_id in [dread.instance_id, aid.instance_id, rift.instance_id] {
            let rec = get_homefront_runtime_record(&ctx, inst_id).unwrap();
            assert!(rec.elapsed_sim_secs.is_finite());
            match rec.progress {
                HomefrontProgressRecord::DreadAssault {
                    capacitor_gj,
                    enemy_base_hp,
                    ..
                } => {
                    assert!(capacitor_gj.is_finite() && capacitor_gj >= 0.0);
                    assert!(enemy_base_hp.is_finite() && enemy_base_hp >= 0.0);
                }
                HomefrontProgressRecord::EmergencyAid { protectee_hp, .. } => {
                    assert!(protectee_hp.is_finite() && protectee_hp >= 0.0);
                }
                HomefrontProgressRecord::StabilizeRift { arrays_cap_pct, .. } => {
                    assert!(arrays_cap_pct.iter().all(|p| p.is_finite() && *p >= 0.0 && *p <= 1.0));
                }
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn homefront_rt39_r15_counter_allocated_ids_never_use_formula_offsets() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let _sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot = seed_hf_pilot(&ctx, 8181, 992_081, 892_081, 587, sys_id, &[]).await;

        let mut all_ids = std::collections::HashSet::new();
        for did in [10_347_u32, 10_238, 10_320, 10_367, 10_713, 10_714, 10_705] {
            let st = spawn_homefront_site_for_dungeon(&ctx, sys_id, did).expect("spawn site");
            enter_hf_gate_at_site(&ctx, &pilot, st.instance_id)
                .await
                .expect("enter site");
            let rec = get_homefront_runtime_record(&ctx, st.instance_id).unwrap();
            let legacy_base = 1_897_800_000 + rec.instance_id.saturating_mul(100);
            let mut site_ids = vec![
                rec.outer_beacon_ball_id,
                rec.outer_gate_ball_id,
                rec.dispatch_boss_ball_id,
            ];
            site_ids.extend(rec.spawned_ball_ids.iter().copied());
            site_ids.sort_unstable();
            site_ids.dedup();
            for bid in site_ids {
                assert!(
                    !(legacy_base + 1..=legacy_base + 30).contains(&bid),
                    "dungeon {did} ball {bid} must be counter-allocated, not legacy formula {legacy_base}+N"
                );
                assert!(
                    all_ids.insert(bid),
                    "counter-allocated ball ID {bid} must be globally unique across sites"
                );
            }
        }
    }

    #[tokio::test]
    async fn homefront_rt27_wallet_overflow_caps_headroom_and_never_journals_uncredited_isk() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let _sys_h = ctx.systems.get_or_spawn(sys_id);
        let now = ctx.now_unix();

        let p_full_id = 992_091_i64;
        let p_partial_id = 992_092_i64;
        let p_norm_id = 992_093_i64;
        let p_full = seed_hf_pilot(&ctx, 8191, p_full_id, 892_091, 621, sys_id, &[]).await;
        let p_partial = seed_hf_pilot(&ctx, 8192, p_partial_id, 892_092, 621, sys_id, &[]).await;
        let p_norm = seed_hf_pilot(&ctx, 8193, p_norm_id, 892_093, 621, sys_id, &[]).await;
        for (sess, cid, sid) in [(&p_full, p_full_id, 8191), (&p_partial, p_partial_id, 8192)] {
            ctx.db
                .acquire_online_lock(sess.user_id.unwrap(), sid, Some(cid), true, now)
                .expect("online lock");
        }

        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        for sess in [&p_full, &p_partial, &p_norm] {
            enter_hf_gate_at_site(&ctx, sess, aid.instance_id)
                .await
                .expect("enter Aid");
        }
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&p_full_id).unwrap().balance =
                IskCents::from_raw_cents(i64::MAX);
            snap.characters.get_mut(&p_partial_id).unwrap().balance =
                IskCents::from_raw_cents(i64::MAX - 500);
            snap.characters.get_mut(&p_norm_id).unwrap().balance = IskCents::from_isk(1_000);
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid.instance_id)
                .unwrap();
            for cid in [p_full_id, p_partial_id, p_norm_id] {
                ensure_contribution(rec, cid).repair_hp += 3_000.0;
            }
            if let HomefrontProgressRecord::EmergencyAid {
                survival_elapsed_secs,
                required_survival_secs,
                ..
            } = &mut rec.progress
            {
                *survival_elapsed_secs = *required_survival_secs;
            }
        });
        let _ = ctx.drain_notifications_for_char(p_full_id);
        let _ = ctx.drain_notifications_for_char(p_partial_id);

        let summary = complete_homefront_operation_and_pay(&ctx, &p_norm, aid.instance_id)
            .await
            .expect("settle Aid with capped overflow");

        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.characters[&p_full_id].balance.raw_cents(), i64::MAX);
            assert_eq!(snap.characters[&p_partial_id].balance.raw_cents(), i64::MAX);
            let norm_credit = snap.characters[&p_norm_id]
                .balance
                .checked_sub(IskCents::from_isk(1_000))
                .expect("positive normal payout");
            assert!(norm_credit > IskCents::ZERO);

            let full_p = summary
                .payouts
                .iter()
                .find(|p| p.character_id == p_full_id)
                .expect("p_full summary entry");
            assert_eq!(full_p.isk, 0);
            assert_eq!(full_p.isk_cents, IskCents::ZERO);

            let partial_p = summary
                .payouts
                .iter()
                .find(|p| p.character_id == p_partial_id)
                .expect("p_partial summary entry");
            assert_eq!(partial_p.isk, 5);
            assert_eq!(partial_p.isk_cents, IskCents::from_raw_cents(500));

            let norm_p = summary
                .payouts
                .iter()
                .find(|p| p.character_id == p_norm_id)
                .expect("p_norm summary entry");
            assert_eq!(norm_p.isk_cents, norm_credit);
            assert_eq!(norm_p.isk, norm_credit.raw_cents() / 100);

            let expected_total_cents =
                IskCents::from_raw_cents(500).checked_add(norm_credit).unwrap();
            assert_eq!(summary.total_fleet_isk_cents, expected_total_cents);
            assert_eq!(summary.total_fleet_isk, expected_total_cents.raw_cents() / 100);

            let full_j: Vec<_> = snap
                .wallet_journal
                .iter()
                .filter(|j| j.character_id == p_full_id && j.entry_type == "CorporateRewardPayout")
                .collect();
            assert!(
                full_j.is_empty(),
                "zero-headroom wallet must never write a phantom payout journal entry"
            );

            let partial_j: Vec<_> = snap
                .wallet_journal
                .iter()
                .filter(|j| {
                    j.character_id == p_partial_id && j.entry_type == "CorporateRewardPayout"
                })
                .collect();
            assert_eq!(partial_j.len(), 1);
            assert_eq!(
                partial_j[0].amount,
                IskCents::from_raw_cents(500),
                "journal entry must record exact credited headroom (500 cents)"
            );
        });
        assert!(
            !ctx.drain_notifications_for_char(p_full_id)
                .iter()
                .any(|n| n.event == "OnAccountChange"),
            "zero-headroom wallet must not emit OnAccountChange"
        );

        // Verify `complete_homefront_from_special_dungeon` & `complete_special_dungeon_instance`
        // exclude zero-headroom pilots from `payouts` and report capped `rewardPaidIsk`/`totalFleetIsk`.
        let aid2 = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid2");
        for sess in [&p_full, &p_norm] {
            enter_hf_gate_at_site(&ctx, sess, aid2.instance_id)
                .await
                .expect("enter Aid2");
        }
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&p_full_id).unwrap().balance =
                IskCents::from_raw_cents(i64::MAX);
            let bal_norm_before = snap.characters[&p_norm_id].balance;
            assert!(bal_norm_before > IskCents::ZERO);
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid2.instance_id)
                .unwrap();
            for cid in [p_full_id, p_norm_id] {
                ensure_contribution(rec, cid).repair_hp += 3_000.0;
            }
            if let HomefrontProgressRecord::EmergencyAid {
                survival_elapsed_secs,
                required_survival_secs,
                ..
            } = &mut rec.progress
            {
                *survival_elapsed_secs = *required_survival_secs;
            }
        });
        let norm_bal_before_aid2 = ctx.db.with_snapshot(|snap| snap.characters[&p_norm_id].balance);
        let mut p_full_mut = p_full.clone();
        let res2 = crate::services::pve_special_sites::complete_special_dungeon_instance(
            &ctx,
            &mut p_full_mut,
            aid2.instance_id,
            2,
        )
        .await
        .expect("special dungeon completion succeeds");
        let norm_bal_after_aid2 = ctx.db.with_snapshot(|snap| snap.characters[&p_norm_id].balance);
        let norm_isk_aid2 = (norm_bal_after_aid2.raw_cents() - norm_bal_before_aid2.raw_cents()) / 100;
        assert!(norm_isk_aid2 > 0);
        assert_eq!(res2.dict_get("rewardPaidIsk").and_then(|v| v.as_i64()), Some(0));
        assert_eq!(
            res2.dict_get("totalFleetIsk").and_then(|v| v.as_i64()),
            Some(norm_isk_aid2)
        );
    }

    #[tokio::test]
    async fn homefront_rt30_kill_without_prior_damage_does_not_fabricate_contribution() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_101_i64;
        let pilot = seed_hf_pilot(&ctx, 8201, pilot_id, 892_101, 621, sys_id, &[]).await;
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("enter Raid");

        let rec = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        let view = sys_h.view();
        let esc_id = pocket_escort_ball_ids_of(&rec, None, Some(&view))
            .into_iter()
            .next()
            .expect("escort present");

        assert!(on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            esc_id,
            Some(pilot_id),
        )
        .await
        .is_some());

        let post = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        let contrib = post.contributions.get(&pilot_id).expect("entry contrib");
        assert_eq!(contrib.damage_dealt, 0.0);
        assert!(
            !contrib.qualifies(),
            "kill without prior recorded damage must not fabricate synthetic 1,000 damage"
        );
    }

    #[tokio::test]
    async fn homefront_rt31_cargo_scan_deduplicates_per_hauler_with_zero_rescan_db_writes() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let _sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_111_i64;
        let pilot = seed_hf_pilot(&ctx, 8211, pilot_id, 892_111, 587, sys_id, &[]).await;
        let traf = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn Traffic");
        enter_hf_gate_at_site(&ctx, &pilot, traf.instance_id)
            .await
            .expect("enter Traffic");

        let haulers = match get_homefront_runtime_record(&ctx, traf.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::TrafficStop {
                active_hauler_ball_ids,
                ..
            } => active_hauler_ball_ids,
            _ => unreachable!(),
        };
        assert!(haulers.len() >= 2);
        let cargo = &[(HOMEFRONT_TRAFFIC_CONTRABAND_TYPE_ID as i32, 1)];

        on_homefront_cargo_scanned(&ctx, pilot_id, sys_id, haulers[0], cargo).await;
        let after_first = get_homefront_runtime_record(&ctx, traf.instance_id).unwrap();
        assert_eq!(after_first.contributions[&pilot_id].objective_actions, 1);

        let tx_before_rescans = ctx.db.tx_commit_count();
        on_homefront_cargo_scanned(&ctx, pilot_id, sys_id, haulers[0], cargo).await;
        on_homefront_cargo_scanned(&ctx, pilot_id, sys_id, haulers[0], cargo).await;
        assert_eq!(
            ctx.db.tx_commit_count(),
            tx_before_rescans,
            "duplicate cargo scans on the same hauler must perform 0 DB writes"
        );
        let after_rescans = get_homefront_runtime_record(&ctx, traf.instance_id).unwrap();
        assert_eq!(after_rescans.contributions[&pilot_id].objective_actions, 1);

        on_homefront_cargo_scanned(&ctx, pilot_id, sys_id, haulers[1], cargo).await;
        let after_second = get_homefront_runtime_record(&ctx, traf.instance_id).unwrap();
        assert_eq!(after_second.contributions[&pilot_id].objective_actions, 2);
    }

    #[test]
    fn homefront_rt40_fallback_type_resolution_uses_named_constants() {
        assert_eq!(
            resolve_homefront_type_id_or_fallback(
                Some(77_066),
                HOMEFRONT_FALLBACK_RAID_HAULER_TYPE_ID,
                "raid_hauler",
                1,
                10_347,
            ),
            77_066
        );
        assert_eq!(
            resolve_homefront_type_id_or_fallback(
                None,
                HOMEFRONT_FALLBACK_RAID_HAULER_TYPE_ID,
                "raid_hauler",
                1,
                10_347,
            ),
            HOMEFRONT_FALLBACK_RAID_HAULER_TYPE_ID
        );
        assert_eq!(
            resolve_homefront_type_id_or_fallback(
                Some(0),
                HOMEFRONT_FALLBACK_DREADNOUGHT_TYPE_ID,
                "dreadnought",
                1,
                10_320,
            ),
            HOMEFRONT_FALLBACK_DREADNOUGHT_TYPE_ID
        );
    }

    #[tokio::test]
    async fn homefront_rt41_entry_order_landing_offsets_and_dread_frozen_cap() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        // Two characters with identical `char_id % 7` must land on distinct coordinates.
        let p1_id = 992_120_i64; // 992_120 % 7 == 0
        let p2_id = 992_127_i64; // 992_127 % 7 == 0
        assert_eq!(p1_id % 7, p2_id % 7);
        let p1 = seed_hf_pilot(&ctx, 8220, p1_id, 892_120, 621, sys_id, &[]).await;
        let p2 = seed_hf_pilot(&ctx, 8221, p2_id, 892_127, 621, sys_id, &[]).await;

        let dread = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_320).expect("spawn Dread");
        enter_hf_gate_at_site(&ctx, &p1, dread.instance_id)
            .await
            .expect("p1 enters");
        enter_hf_gate_at_site(&ctx, &p2, dread.instance_id)
            .await
            .expect("p2 enters");

        let view = sys_h.view();
        let pos1 = view.balls[&892_120].position;
        let pos2 = view.balls[&892_127].position;
        let pocket = dread.pocket_position;
        assert!(
            pos1.distance(pos2) > 100.0,
            "pilots sharing char_id % 7 must land at distinct positions ({pos1:?} vs {pos2:?})"
        );
        assert!(pos1.distance(pocket) < 5_000.0 && pos2.distance(pocket) < 5_000.0);

        let dread_id = match get_homefront_runtime_record(&ctx, dread.instance_id)
            .unwrap()
            .progress
        {
            HomefrontProgressRecord::DreadAssault { dread_ball_id, .. } => dread_ball_id,
            _ => unreachable!(),
        };
        assert_eq!(
            view.combat_states[&dread_id].capacitor_recharge_time_ms,
            HOMEFRONT_DREAD_FROZEN_CAP_RECHARGE_MS
        );
    }

    #[tokio::test]
    async fn homefront_rt42_with_verified_active_pilot_err_rolls_back_snapshot_mutations() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let _sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_131_i64;
        let pilot = seed_hf_pilot(&ctx, 8231, pilot_id, 892_131, 621, sys_id, &[]).await;
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        enter_hf_gate_at_site(&ctx, &pilot, aid.instance_id)
            .await
            .expect("enter Aid");

        let tx_before = ctx.db.tx_commit_count();
        let (next_id_before, repair_before) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&aid.instance_id];
            (
                snap.next_entity_id,
                rec.contributions
                    .get(&pilot_id)
                    .map_or(0.0, |c| c.repair_hp),
            )
        });

        let err = with_verified_active_pilot(
            &ctx,
            &pilot,
            aid.instance_id,
            |snap, cid, _now| {
                snap.next_entity_id += 777;
                if let Some(rec) = snap
                    .dungeon_runtime
                    .homefront_runtimes
                    .get_mut(&aid.instance_id)
                {
                    ensure_contribution(rec, cid).repair_hp += 99_999.0;
                }
                Err(hf_err("SimulatedValidationError", "must roll back"))
            },
        )
        .expect_err("ordinary Err must propagate");
        assert_eq!(err.code, "SimulatedValidationError");
        assert_eq!(
            ctx.db.tx_commit_count(),
            tx_before,
            "ordinary Err from with_verified_active_pilot must abort without committing"
        );
        let (next_id_after, repair_after) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&aid.instance_id];
            (
                snap.next_entity_id,
                rec.contributions
                    .get(&pilot_id)
                    .map_or(0.0, |c| c.repair_hp),
            )
        });
        assert_eq!(next_id_after, next_id_before);
        assert_eq!(repair_after, repair_before);
    }

    #[tokio::test]
    async fn homefront_gate_pre_relocation_timeout_guards_non_finite_sim_and_concurrent_state() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_141_i64;
        let ship_id = 892_141_i64;
        let pilot = seed_hf_pilot(&ctx, 8241, pilot_id, ship_id, 621, sys_id, &[]).await;
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");

        // 1. Non-finite/negative `last_sim_elapsed_secs` (`NEG_INFINITY`/`NaN`/`INFINITY`) must never
        //    produce `dt_sim = INFINITY` and fail the site prematurely before gate relocation.
        assert!(!is_pre_relocation_sim_timer_expired(
            true,
            1_200,
            0.0,
            Some(f64::NEG_INFINITY),
            Some(10.0),
        ));
        assert!(!is_pre_relocation_sim_timer_expired(
            true,
            1_200,
            0.0,
            Some(f64::NAN),
            Some(10.0),
        ));
        assert!(!is_pre_relocation_sim_timer_expired(
            true,
            1_200,
            0.0,
            Some(10.0),
            Some(f64::NAN),
        ));
        assert!(is_pre_relocation_sim_timer_expired(
            true,
            1_200,
            0.0,
            Some(10.0),
            Some(1_210.0),
        ));

        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid.instance_id)
                .unwrap();
            rec.started = true;
            rec.started_at_sec = ctx.now_unix();
            rec.last_tick_sec = ctx.now_unix();
            rec.elapsed_sim_secs = 0.0;
            rec.last_sim_elapsed_secs = Some(15.0);
        });
        sys_h.step_manual(10.0).await.unwrap();
        sys_h
            .set_ball_position(ship_id, aid.site_position + DVec3::new(300.0, 0.0, 0.0))
            .await;
        activate_homefront_acceleration_gate(&ctx, &pilot, aid.instance_id)
            .await
            .expect("re-anchored clock after restart must not fail gate activation");
        let admitted = get_homefront_runtime_record(&ctx, aid.instance_id).unwrap();
        assert!(!admitted.failed);
        assert!(admitted.entered_pilots.contains_key(&pilot_id));
        assert_eq!(admitted.last_sim_elapsed_secs, Some(10.0));

        // 2. Pre-relocation timeout transaction re-checks live `completed`, `site_done`, `failed`,
        //    and live elapsed sim time without overwriting concurrently completed/failed sites.
        let now = ctx.now_unix();
        let aid_done = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn AidDone");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid_done.instance_id)
                .unwrap();
            rec.started = true;
            rec.elapsed_sim_secs = rec.blueprint.time_limit_secs as f64;
            rec.completed = true;
            let err = try_fail_expired_homefront_before_relocation_in_snap(
                snap,
                &ctx.sde,
                aid_done.instance_id,
                now,
                Some(50.0),
            )
            .expect_err("completed runtime record must return SiteAlreadyCompleted");
            assert_eq!(err.code, "SiteAlreadyCompleted");
            let post = &snap.dungeon_runtime.homefront_runtimes[&aid_done.instance_id];
            assert!(post.completed && !post.failed);
            assert!(post.failure_reason.is_none());
        });

        let aid_site_done =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn AidSiteDone");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid_site_done.instance_id)
                .unwrap();
            rec.started = true;
            rec.elapsed_sim_secs = rec.blueprint.time_limit_secs as f64;
            if let Some(list) = snap.pve_special_sites.homefront_sites.get_mut(&sys_id) {
                if let Some(srec) = list
                    .iter_mut()
                    .find(|s| s.instance_id == aid_site_done.instance_id)
                {
                    srec.completed = true;
                }
            }
            let err = try_fail_expired_homefront_before_relocation_in_snap(
                snap,
                &ctx.sde,
                aid_site_done.instance_id,
                now,
                Some(50.0),
            )
            .expect_err("completed site record must return SiteAlreadyCompleted");
            assert_eq!(err.code, "SiteAlreadyCompleted");
            let post = &snap.dungeon_runtime.homefront_runtimes[&aid_site_done.instance_id];
            assert!(!post.failed);
            assert!(post.failure_reason.is_none());
        });

        let aid_failed =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn AidFailed");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid_failed.instance_id)
                .unwrap();
            rec.started = true;
            rec.elapsed_sim_secs = rec.blueprint.time_limit_secs as f64;
            rec.failed = true;
            rec.failure_reason = Some("Emergency Aid allied vessel was destroyed".into());
            let err = try_fail_expired_homefront_before_relocation_in_snap(
                snap,
                &ctx.sde,
                aid_failed.instance_id,
                now,
                Some(50.0),
            )
            .expect_err("already failed site must preserve original failure");
            assert!(
                err.message.contains("allied vessel was destroyed"),
                "unexpected failure error: {}",
                err.message
            );
            let post = &snap.dungeon_runtime.homefront_runtimes[&aid_failed.instance_id];
            assert_eq!(
                post.failure_reason.as_deref(),
                Some("Emergency Aid allied vessel was destroyed")
            );
        });

        let aid_not_expired =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn AidNotExpired");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid_not_expired.instance_id)
                .unwrap();
            rec.started = true;
            rec.elapsed_sim_secs = 5.0;
            rec.last_sim_elapsed_secs = Some(10.0);
            let outcome = try_fail_expired_homefront_before_relocation_in_snap(
                snap,
                &ctx.sde,
                aid_not_expired.instance_id,
                now,
                Some(15.0),
            )
            .expect("unexpired live record must return Ok(None)");
            assert!(outcome.is_none());
            assert!(!snap.dungeon_runtime.homefront_runtimes[&aid_not_expired.instance_id].failed);
        });
    }

    #[tokio::test]
    async fn homefront_aar_cache_wreck_salvage_and_raid_hauler_replacement_prevent_ghost_escorts() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_151_i64;
        let pilot = seed_hf_pilot(&ctx, 8251, pilot_id, 892_151, 621, sys_id, &[]).await;

        // 1. AAR Cache Wreck: unsalvaged across restart must not trigger a 1 Hz reconcile loop,
        //    and salvaging must prune its ID from `spawned_ball_ids` so zero ghost escorts spawn.
        let aar = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_346).expect("spawn AAR");
        enter_hf_gate_at_site(&ctx, &pilot, aar.instance_id)
            .await
            .expect("enter AAR");

        let cache_id = 1_897_899_201_i64;
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aar.instance_id)
                .unwrap();
            rec.spawned_ball_ids.push(cache_id);
            if let HomefrontProgressRecord::AbyssalArtifactRecovery { cache_ball_id, .. } =
                &mut rec.progress
            {
                *cache_ball_id = Some(cache_id);
            }
        });
        let _ = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            cache_id,
            Some(pilot_id),
        )
        .await;
        let wreck_id = ctx.db.with_snapshot(|snap| {
            snap.dungeon_runtime.homefront_runtimes[&aar.instance_id]
                .spawned_ball_ids
                .iter()
                .copied()
                .find(|bid| {
                    snap.items
                        .get(bid)
                        .is_some_and(|it| it.type_id == HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID)
                })
                .expect("AAR cache wreck recorded in spawned_ball_ids")
        });

        // Simulate ballpark restart where unsalvaged wreck remains in `snap.items` while absent from `view.balls`.
        sys_h.try_remove_ball(wreck_id);
        let _ = sys_h.get_ball_snapshot(wreck_id).await;
        let rec_unsalvaged = get_homefront_runtime_record(&ctx, aar.instance_id).unwrap();
        let view_unsalvaged = sys_h.view();
        assert!(
            pocket_escort_ball_ids_of(&rec_unsalvaged, None, Some(&view_unsalvaged)).is_empty(),
            "AAR must never classify cache wreck as a pocket escort"
        );
        assert!(
            crate::services::pve_homefront_runtime::pocket_anchor_balls_present_in_view(
                &rec_unsalvaged,
                &view_unsalvaged
            ),
            "unsalvaged AAR cache wreck missing from view must not trigger infinite reconcile"
        );

        // Salvage the AAR cache wreck (item removed from `snap.items`, then `on_homefront_wreck_salvaged`).
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&wreck_id);
            snap.item_positions.remove(&wreck_id);
        });
        assert!(on_homefront_wreck_salvaged(&ctx, pilot_id, sys_id, wreck_id).await);
        let rec_salvaged = get_homefront_runtime_record(&ctx, aar.instance_id).unwrap();
        assert!(
            !rec_salvaged.spawned_ball_ids.contains(&wreck_id),
            "salvaged AAR cache wreck ID must be pruned from spawned_ball_ids"
        );

        crate::services::pve_homefront_runtime::reconcile_homefront_pocket_after_restart_sync(
            &ctx,
            &sys_h,
            aar.instance_id,
        );
        assert!(
            sys_h.get_ball_snapshot(wreck_id).await.unwrap().is_none(),
            "reconcile must never respawn salvaged AAR cache wreck as a ghost hostile NPC"
        );

        // 2. Raid: `raid_tackle_and_destroy_hauler` must remove superseded hauler IDs from
        //    `spawned_ball_ids` and push replacements so escorts are never misclassified/displaced.
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        enter_hf_gate_at_site(&ctx, &pilot, raid.instance_id)
            .await
            .expect("enter Raid");
        let pre_raid = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        let h1 = match &pre_raid.progress {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id: Some(h),
                ..
            } => *h,
            other => panic!("expected Raid progress, got {other:?}"),
        };
        let initial_escorts = pocket_escort_ball_ids_of(&pre_raid, None, None);
        assert!(!initial_escorts.is_empty());

        let esc_err = raid_tackle_and_destroy_hauler(&ctx, &pilot, raid.instance_id, false, 0.0)
            .expect_err("untackled hauler escapes");
        assert_eq!(esc_err.code, "TargetEscaped");
        let after_esc = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        let h2 = match &after_esc.progress {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id: Some(h),
                ..
            } => *h,
            other => panic!("expected Raid progress, got {other:?}"),
        };
        assert_ne!(h1, h2);
        assert!(!after_esc.spawned_ball_ids.contains(&h1));
        assert!(after_esc.spawned_ball_ids.contains(&h2));
        assert!(sys_h.get_ball_snapshot(h1).await.unwrap().is_none());
        assert_eq!(pocket_escort_ball_ids_of(&after_esc, None, None), initial_escorts);

        raid_tackle_and_destroy_hauler(&ctx, &pilot, raid.instance_id, true, 3_000.0)
            .expect("tackled hauler kill succeeds");
        let after_kill = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        let h3 = match &after_kill.progress {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id: Some(h),
                ..
            } => *h,
            other => panic!("expected Raid progress, got {other:?}"),
        };
        assert_ne!(h2, h3);
        assert!(!after_kill.spawned_ball_ids.contains(&h2));
        assert!(after_kill.spawned_ball_ids.contains(&h3));
        assert!(sys_h.get_ball_snapshot(h2).await.unwrap().is_none());
        assert_eq!(pocket_escort_ball_ids_of(&after_kill, None, None), initial_escorts);
    }

    #[test]
    fn homefront_reseeded_sites_keep_boss_npc_ball_id_synced_with_runtime() {
        let sde = shared_sde();
        let db = Arc::new(WorldRepository::new_empty());
        let sys_id: SolarSystemId = 30_000_142;

        db.with_mut_snapshot(|snap| {
            let seeded =
                crate::services::pve_homefront_lifecycle::reseed_homefront_sites_for_system_in_snap(
                    snap, &sde, sys_id, 2,
                );
            assert!(!seeded.is_empty());
            let site_list = &snap.pve_special_sites.homefront_sites[&sys_id];
            for rt in &seeded {
                let srec = site_list
                    .iter()
                    .find(|s| s.instance_id == rt.instance_id)
                    .expect("reseeded HomefrontSiteRecord present");
                assert_eq!(
                    srec.boss_npc_ball_id, rt.dispatch_boss_ball_id,
                    "reseeded HomefrontSiteRecord.boss_npc_ball_id must match rt.dispatch_boss_ball_id"
                );
                assert!(
                    srec.boss_npc_ball_id < 1_897_700_000,
                    "reseeded boss_npc_ball_id {} must be counter-allocated, not legacy formula",
                    srec.boss_npc_ball_id
                );
            }
        });
    }

    #[tokio::test]
    async fn homefront_pocket_spawn_claim_commits_objective_balls_even_when_writeback_fails() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_161_i64;
        let ship_id = 892_161_i64;
        let _pilot = seed_hf_pilot(&ctx, 8261, pilot_id, ship_id, 621, sys_id, &[]).await;
        let baseline_balls: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();

        // 1. EmergencyAid (`10_238`): fault `writeback_res` via `TxFaultPlan::FailAtCommit`.
        //    `claim_res` must have atomically committed protectee + boss + escorts + outer balls
        //    so damage/kill hooks and terminal despawn work cleanly with zero leaked balls.
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Aid");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&aid.instance_id)
                .unwrap();
            rec.started = true;
            rec.started_at_sec = ctx.now_unix();
            rec.last_tick_sec = ctx.now_unix();
            rec.entered_pilots.insert(pilot_id, HomefrontShipEligibilityRecord::default());
        });
        spawn_or_reconcile_pocket_entities_with_writeback_hook(
            &ctx,
            &sys_h,
            aid.instance_id,
            false,
            || {
                ctx.db
                    .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
            },
        );
        let _ = sys_h.get_ball_snapshot(aid.beacon_ball_id).await;

        let aid_rec = get_homefront_runtime_record(&ctx, aid.instance_id).unwrap();
        assert!(aid_rec.pocket_spawned);
        assert!(
            !aid_rec.pocket_spawn_in_flight,
            "Drop guard must release pocket_spawn_in_flight when writeback_res fails"
        );
        let protectee_id = match aid_rec.progress {
            HomefrontProgressRecord::EmergencyAid {
                protectee_ball_id, ..
            } => protectee_ball_id,
            _ => unreachable!(),
        };
        assert!(aid_rec.spawned_ball_ids.contains(&aid_rec.outer_beacon_ball_id));
        assert!(aid_rec.spawned_ball_ids.contains(&aid_rec.outer_gate_ball_id));
        assert!(aid_rec.spawned_ball_ids.contains(&aid_rec.dispatch_boss_ball_id));
        assert!(
            aid_rec.spawned_ball_ids.contains(&protectee_id),
            "claim_res must commit protectee_ball_id into spawned_ball_ids before writeback"
        );

        let view_after_aid = sys_h.view();
        assert!(
            crate::services::pve_homefront_runtime::pocket_anchor_balls_present_in_view(
                &aid_rec,
                &view_after_aid
            )
        );
        let mut partial_missing_protectee = aid_rec.clone();
        partial_missing_protectee
            .spawned_ball_ids
            .retain(|&id| id != protectee_id);
        assert!(
            !crate::services::pve_homefront_runtime::pocket_anchor_balls_present_in_view(
                &partial_missing_protectee,
                &view_after_aid
            ),
            "pocket_anchor_balls_present_in_view must detect anchors missing from spawned_ball_ids"
        );

        let destroyed_aid = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            protectee_id,
            Some(pilot_id),
        )
        .await;
        assert!(
            destroyed_aid.is_some(),
            "protectee destruction must be handled even when writeback_res failed"
        );
        let _ = sys_h.get_ball_snapshot(protectee_id).await;
        assert!(get_homefront_runtime_record(&ctx, aid.instance_id).unwrap().failed);
        let after_aid_cleanup: std::collections::BTreeSet<i64> =
            sys_h.view().balls.keys().copied().collect();
        assert_eq!(
            after_aid_cleanup, baseline_balls,
            "failed EmergencyAid must despawn all outer + pocket balls with zero leaks"
        );

        // 2. TrafficStop (`10_705`): fault `writeback_res` via `TxFaultPlan::FailAtCommit`.
        //    `claim_res` must commit station + all 6 smugglers + 3 civilians in `spawned_ball_ids`.
        let traf = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn Traffic");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&traf.instance_id)
                .unwrap();
            rec.started = true;
            rec.started_at_sec = ctx.now_unix();
            rec.last_tick_sec = ctx.now_unix();
            rec.entered_pilots.insert(pilot_id, HomefrontShipEligibilityRecord::default());
        });
        spawn_or_reconcile_pocket_entities_with_writeback_hook(
            &ctx,
            &sys_h,
            traf.instance_id,
            false,
            || {
                ctx.db
                    .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
            },
        );
        let _ = sys_h.get_ball_snapshot(traf.beacon_ball_id).await;

        let traf_rec = get_homefront_runtime_record(&ctx, traf.instance_id).unwrap();
        assert!(traf_rec.pocket_spawned && !traf_rec.pocket_spawn_in_flight);
        let (station_id, smugglers, civilians) = match &traf_rec.progress {
            HomefrontProgressRecord::TrafficStop {
                station_ball_id,
                smuggler_ball_ids,
                civilian_ball_ids,
                ..
            } => (
                *station_ball_id,
                smuggler_ball_ids.clone(),
                civilian_ball_ids.clone(),
            ),
            _ => unreachable!(),
        };
        assert_eq!(smugglers.len(), 6);
        assert_eq!(civilians.len(), 3);
        assert!(traf_rec.spawned_ball_ids.contains(&station_id));
        for &sid in &smugglers {
            assert!(traf_rec.spawned_ball_ids.contains(&sid));
        }
        for &cid in &civilians {
            assert!(traf_rec.spawned_ball_ids.contains(&cid));
        }

        let killed_smuggler = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            smugglers[0],
            Some(pilot_id),
        )
        .await;
        assert!(killed_smuggler.is_some());
        let traf_mid = get_homefront_runtime_record(&ctx, traf.instance_id).unwrap();
        assert!(matches!(
            traf_mid.progress,
            HomefrontProgressRecord::TrafficStop {
                smugglers_destroyed: 1,
                ..
            }
        ));

        // 3. `collect_homefront_all_balls_for_despawn` includes non-Raid objective balls uniformly.
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn Salvage");
        let sal_rec = get_homefront_runtime_record(&ctx, sal.instance_id).unwrap();
        let sal_despawn = collect_homefront_all_balls_for_despawn(&sal_rec);
        match &sal_rec.progress {
            HomefrontProgressRecord::SalvageResearch {
                werpost_ball_id,
                wreck_ball_ids,
                ..
            } => {
                assert!(sal_despawn.contains(werpost_ball_id));
                for wid in wreck_ball_ids {
                    assert!(sal_despawn.contains(wid));
                }
            }
            _ => unreachable!(),
        }
    }

    #[tokio::test]
    async fn homefront_salvage_wreck_and_traffic_smuggler_cleanup_despawns_items_and_balls() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let coercer =
            seed_hf_pilot(&ctx, 8301, 992_301, 892_301, 16_236, sys_id, &[25_861, 22_175]).await;
        let punisher =
            seed_hf_pilot(&ctx, 8302, 992_302, 892_302, 597, sys_id, &[3586, 529, 442]).await;

        // 1. SalvageResearch (`10_713`): `salvage_research_process_wreck` must remove drained wreck
        //    items, positions, `space_object_meta`, and live space balls immediately and leave zero leaks
        //    after site completion (`BF-R3-01`).
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn Salvage");
        enter_hf_gate_at_site(&ctx, &coercer, sal.instance_id)
            .await
            .expect("enter Salvage");
        let sal_rec = get_homefront_runtime_record(&ctx, sal.instance_id).unwrap();
        let initial_wrecks = match &sal_rec.progress {
            HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                wreck_ball_ids.clone()
            }
            _ => unreachable!(),
        };
        assert_eq!(initial_wrecks.len(), 30);
        let first_five: Vec<i64> = initial_wrecks[..5].to_vec();
        let view_before_sal = sys_h.view();
        ctx.db.with_snapshot(|snap| {
            for &wid in &initial_wrecks {
                assert!(snap.items.contains_key(&wid));
                assert!(snap.item_positions.contains_key(&wid));
                assert!(snap.sp6_lifecycle.space_object_meta.contains_key(&wid));
                assert!(view_before_sal.balls.contains_key(&wid));
            }
        });

        salvage_research_process_wreck(&ctx, &coercer, sal.instance_id, 5, false)
            .expect("salvage first 5 wrecks");
        let _ = sys_h.get_ball_snapshot(coercer.ship_id.unwrap()).await;
        let view_mid_sal = sys_h.view();
        ctx.db.with_snapshot(|snap| {
            for &wid in &first_five {
                assert!(
                    !snap.items.contains_key(&wid),
                    "drained wreck {wid} item must be removed immediately"
                );
                assert!(
                    !snap.item_positions.contains_key(&wid),
                    "drained wreck {wid} item_position must be removed immediately"
                );
                assert!(
                    !snap.sp6_lifecycle.space_object_meta.contains_key(&wid),
                    "drained wreck {wid} space_object_meta must be removed immediately"
                );
                assert!(
                    !view_mid_sal.balls.contains_key(&wid),
                    "drained wreck {wid} space ball must be despawned immediately"
                );
            }
            for &wid in &initial_wrecks[5..] {
                assert!(snap.items.contains_key(&wid));
                assert!(view_mid_sal.balls.contains_key(&wid));
            }
        });

        salvage_research_process_wreck(&ctx, &coercer, sal.instance_id, 25, true)
            .expect("salvage remaining 25 wrecks and activate werpost");
        complete_homefront_operation_and_pay(&ctx, &coercer, sal.instance_id)
            .await
            .expect("complete Salvage");
        let _ = sys_h.get_ball_snapshot(coercer.ship_id.unwrap()).await;
        let view_after_sal = sys_h.view();
        ctx.db.with_snapshot(|snap| {
            for &wid in &initial_wrecks {
                assert!(!snap.items.contains_key(&wid));
                assert!(!snap.item_positions.contains_key(&wid));
                assert!(!snap.sp6_lifecycle.space_object_meta.contains_key(&wid));
                assert!(!view_after_sal.balls.contains_key(&wid));
            }
        });

        // 2. TrafficStop (`10_705`): `traffic_stop_scan_and_intercept` must clean up smuggler cargo
        //    and despawn smuggler space balls on both normal intercept and collateral failure.
        let traf = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn Traffic");
        enter_hf_gate_at_site(&ctx, &punisher, traf.instance_id)
            .await
            .expect("enter Traffic");
        let traf_rec = get_homefront_runtime_record(&ctx, traf.instance_id).unwrap();
        let (first_smuggler, second_smuggler, remaining_haulers) = match &traf_rec.progress {
            HomefrontProgressRecord::TrafficStop {
                smuggler_ball_ids,
                active_hauler_ball_ids,
                ..
            } => (
                smuggler_ball_ids[0],
                smuggler_ball_ids[1],
                active_hauler_ball_ids.clone(),
            ),
            _ => unreachable!(),
        };
        let smuggler0_cargo: Vec<i64> = ctx.db.with_snapshot(|snap| {
            snap.items
                .items_in_location(first_smuggler)
                .map(|it| it.item_id)
                .collect()
        });
        assert!(!smuggler0_cargo.is_empty());

        traffic_stop_scan_and_intercept(&ctx, &punisher, traf.instance_id, 1, 0, 1_000.0)
            .expect("intercept first smuggler");
        let _ = sys_h.get_ball_snapshot(punisher.ship_id.unwrap()).await;
        let view_mid_traf = sys_h.view();
        ctx.db.with_snapshot(|snap| {
            assert!(
                !view_mid_traf.balls.contains_key(&first_smuggler),
                "intercepted smuggler ball {first_smuggler} must be despawned immediately"
            );
            for cid in &smuggler0_cargo {
                assert!(
                    !snap.items.contains_key(cid),
                    "intercepted smuggler cargo item {cid} must be deleted immediately"
                );
            }
        });

        let smuggler1_cargo: Vec<i64> = ctx.db.with_snapshot(|snap| {
            snap.items
                .items_in_location(second_smuggler)
                .map(|it| it.item_id)
                .collect()
        });
        assert!(!smuggler1_cargo.is_empty());
        let fail_err =
            traffic_stop_scan_and_intercept(&ctx, &punisher, traf.instance_id, 1, 3, 1_000.0)
                .unwrap_err();
        assert_eq!(fail_err.code, "OperationFailed");
        let _ = sys_h.get_ball_snapshot(punisher.ship_id.unwrap()).await;
        let view_after_traf = sys_h.view();
        ctx.db.with_snapshot(|snap| {
            for hid in &remaining_haulers {
                assert!(
                    !view_after_traf.balls.contains_key(hid),
                    "failed TrafficStop hauler {hid} must be despawned"
                );
                assert_eq!(snap.items.items_in_location(*hid).count(), 0);
            }
            for cid in &smuggler1_cargo {
                assert!(!snap.items.contains_key(cid));
            }
        });
    }

    #[tokio::test]
    async fn homefront_pocket_spawn_writeback_never_re_inserts_concurrently_pruned_balls() {
        let ctx = fresh_homefront_ctx();
        let sys_id: SolarSystemId = 30_000_142;
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let pilot_id = 992_303_i64;
        let ship_id = 892_303_i64;
        let _pilot = seed_hf_pilot(&ctx, 8303, pilot_id, ship_id, 621, sys_id, &[]).await;

        // 1. Raid (`10_347`): simulate concurrent hauler replacement + boss kill between
        //    `claim_res` and `writeback_res`; `writeback_res` must not resurrect pruned IDs
        //    into `live.spawned_ball_ids` (`BF-R3-02`).
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&raid.instance_id)
                .unwrap();
            rec.started = true;
            rec.started_at_sec = ctx.now_unix();
            rec.last_tick_sec = ctx.now_unix();
            rec.entered_pilots.insert(pilot_id, HomefrontShipEligibilityRecord::default());
        });

        let mut pruned_old_hauler = 0_i64;
        let mut pruned_boss = 0_i64;
        let mut replacement_hauler = 0_i64;
        spawn_or_reconcile_pocket_entities_with_writeback_hook(
            &ctx,
            &sys_h,
            raid.instance_id,
            false,
            || {
                ctx.db.with_mut_snapshot(|snap| {
                    snap.next_entity_id += 1;
                    let new_hid = snap.next_entity_id;
                    let rec = snap
                        .dungeon_runtime
                        .homefront_runtimes
                        .get_mut(&raid.instance_id)
                        .unwrap();
                    pruned_boss = rec.dispatch_boss_ball_id;
                    rec.spawned_ball_ids.retain(|&id| id != pruned_boss);
                    if let HomefrontProgressRecord::Raid {
                        active_hauler_ball_id,
                        haulers_spawned,
                        ..
                    } = &mut rec.progress
                    {
                        pruned_old_hauler = active_hauler_ball_id.expect("initial Raid hauler");
                        rec.spawned_ball_ids.retain(|&id| id != pruned_old_hauler);
                        *active_hauler_ball_id = Some(new_hid);
                        *haulers_spawned = haulers_spawned.saturating_add(1);
                        rec.spawned_ball_ids.push(new_hid);
                        replacement_hauler = new_hid;
                    }
                });
            },
        );
        let _ = sys_h.get_ball_snapshot(raid.beacon_ball_id).await;

        let raid_after = get_homefront_runtime_record(&ctx, raid.instance_id).unwrap();
        assert!(raid_after.pocket_spawned && !raid_after.pocket_spawn_in_flight);
        assert!(
            !raid_after.spawned_ball_ids.contains(&pruned_old_hauler),
            "writeback_res must not resurrect superseded Raid hauler {pruned_old_hauler}"
        );
        assert!(
            !raid_after.spawned_ball_ids.contains(&pruned_boss),
            "writeback_res must not resurrect concurrently killed boss {pruned_boss}"
        );
        assert!(raid_after.spawned_ball_ids.contains(&replacement_hauler));
        let escorts_after_raid = pocket_escort_ball_ids_of(&raid_after, None, None);
        assert!(!escorts_after_raid.contains(&pruned_old_hauler));
        assert!(!escorts_after_raid.contains(&pruned_boss));

        // 2. SalvageResearch (`10_713`): concurrent wreck salvage before `writeback_res` must not
        //    re-insert the salvaged wreck ID into `live.spawned_ball_ids` (which would turn it into
        //    a ghost escort once its item row was deleted).
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn Salvage");
        ctx.db.with_mut_snapshot(|snap| {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&sal.instance_id)
                .unwrap();
            rec.started = true;
            rec.started_at_sec = ctx.now_unix();
            rec.last_tick_sec = ctx.now_unix();
            rec.entered_pilots.insert(pilot_id, HomefrontShipEligibilityRecord::default());
        });
        let mut salvaged_wreck = 0_i64;
        spawn_or_reconcile_pocket_entities_with_writeback_hook(
            &ctx,
            &sys_h,
            sal.instance_id,
            false,
            || {
                ctx.db.with_mut_snapshot(|snap| {
                    if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&sal.instance_id) {
                        if let HomefrontProgressRecord::SalvageResearch {
                            wreck_ball_ids,
                            wrecks_salvaged,
                            ..
                        } = &mut rec.progress
                        {
                            salvaged_wreck = wreck_ball_ids.remove(0);
                            *wrecks_salvaged = 1;
                        }
                        rec.spawned_ball_ids.retain(|&id| id != salvaged_wreck);
                    }
                    if salvaged_wreck > 0 {
                        snap.remove_system_cleanup_item(salvaged_wreck);
                        snap.sp6_lifecycle.space_object_meta.remove(&salvaged_wreck);
                    }
                });
            },
        );
        let _ = sys_h.get_ball_snapshot(sal.beacon_ball_id).await;
        let sal_after = get_homefront_runtime_record(&ctx, sal.instance_id).unwrap();
        assert!(
            !sal_after.spawned_ball_ids.contains(&salvaged_wreck),
            "writeback_res must not resurrect concurrently salvaged wreck {salvaged_wreck}"
        );
        let sal_escorts = pocket_escort_ball_ids_of(&sal_after, None, None);
        assert_eq!(sal_escorts.len(), sal_after.blueprint.escort_wave_type_ids.len());
        assert!(
            !sal_escorts.contains(&salvaged_wreck),
            "SalvageResearch must never classify a pruned wreck as a pocket escort"
        );
    }
}

#[test]
fn indexed_homefront_raid_crate_count_and_cleanup_avoid_full_table_walks() {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::new_empty());
    let ctx = ServerContext::with_sde_and_repository(sde, db);
    let pilot_id = 93_543_001_i64;
    let sys_id = 30_000_142_u32;
    let instance_id = 77_543_i64;
    let depot_id = 8_543_001_i64;
    let crate_ball_id = 8_543_002_i64;
    let crate_item_id = 8_543_003_i64;
    let ball_child_id = 8_543_004_i64;
    let unrelated_id = 8_543_999_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for offset in 0..250_i64 {
            let iid = 8_600_000 + offset;
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: 34,
                    owner_id: pilot_id,
                    location_id: 60_600_000 + offset,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    ..Default::default()
                },
            );
        }
        snap.items.insert(
            unrelated_id,
            InventoryItemRecord {
                item_id: unrelated_id,
                type_id: 34,
                owner_id: pilot_id,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 5,
                ..Default::default()
            },
        );
        snap.items.insert(
            depot_id,
            InventoryItemRecord {
                item_id: depot_id,
                type_id: HOMEFRONT_CARGO_CONTAINER_TYPE_ID,
                owner_id: 1_000_125,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            crate_ball_id,
            InventoryItemRecord {
                item_id: crate_ball_id,
                type_id: HOMEFRONT_CARGO_CONTAINER_TYPE_ID,
                owner_id: 1_000_125,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            crate_item_id,
            InventoryItemRecord {
                item_id: crate_item_id,
                type_id: HOMEFRONT_RAID_CRATE_TYPE_ID,
                owner_id: pilot_id,
                location_id: depot_id,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            ball_child_id,
            InventoryItemRecord {
                item_id: ball_child_id,
                type_id: HOMEFRONT_RAID_CRATE_TYPE_ID,
                owner_id: pilot_id,
                location_id: crate_ball_id,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );

        let mut entered_pilots = BTreeMap::new();
        entered_pilots.insert(pilot_id, HomefrontShipEligibilityRecord::default());
        snap.dungeon_runtime.homefront_runtimes.insert(
            instance_id,
            HomefrontRuntimeRecord {
                blueprint: HomefrontBlueprintRecord {
                    dungeon_id: 10_347,
                    dungeon_name: "IndexedRaid".into(),
                    time_limit_secs: 900,
                    ..Default::default()
                },
                solar_system_id: sys_id,
                instance_id,
                entered_pilots,
                spawned_ball_ids: vec![crate_ball_id, depot_id],
                progress: HomefrontProgressRecord::Raid {
                    haulers_spawned: 1,
                    haulers_destroyed: 1,
                    haulers_escaped: 0,
                    active_hauler_ball_id: None,
                    active_hauler_tackled: false,
                    active_hauler_escape_at_sec: 0,
                    freighter_ball_id: 0,
                    delivery_depot_ball_id: depot_id,
                    dropped_crate_ball_ids: vec![crate_ball_id],
                    dropped_crate_item_ids: vec![crate_item_id],
                    cargo_dropped: 2,
                    cargo_delivered: 0,
                    required_deliveries: 2,
                },
                ..Default::default()
            },
        );

        snap.reset_full_table_walk_counts();
        let rec = &snap.dungeon_runtime.homefront_runtimes[&instance_id];
        let (valid_cnt, per_owner) =
            count_valid_raid_depot_crates_in_snap(snap, rec).expect("raid count");
        assert_eq!(valid_cnt, 1);
        assert_eq!(per_owner.get(&pilot_id).copied(), Some(1));

        let removed = cleanup_homefront_raid_crates_in_snap(snap, instance_id);
        assert!(removed.contains(&crate_ball_id));
        assert!(removed.contains(&depot_id));
        assert_eq!(
            snap.full_table_walk_counts(),
            (0, 0),
            "homefront raid crate count and cleanup must make zero full-table walks"
        );
        assert!(!snap.items.contains_key(&crate_ball_id));
        assert!(!snap.items.contains_key(&crate_item_id));
        assert!(!snap.items.contains_key(&ball_child_id));
        assert!(!snap.items.contains_key(&depot_id));
        assert!(snap.items.contains_key(&unrelated_id));
    });
}

#[tokio::test]
async fn commit_listener_regression_bf01a_homefront_single_account_change() {
    use crate::router::PendingMachoNotification;

    fn account_change_summary(
        notif: &PendingMachoNotification,
    ) -> Option<(String, i64, f64, &str)> {
        if notif.event != "OnAccountChange" {
            return None;
        }
        match notif.args.as_slice() {
            [PyRep::String(k), PyRep::Integer(owner), PyRep::Real(bal)] => {
                Some((k.clone(), *owner, *bal, notif.id_type.as_str()))
            }
            _ => None,
        }
    }

    fn drain_owned_changes(
        ctx: &ServerContext,
        cid: i64,
    ) -> Vec<(String, i64, f64, String)> {
        ctx.drain_notifications_for_char(cid)
            .iter()
            .filter_map(|n| {
                account_change_summary(n)
                    .map(|(k, owner, bal, idt)| (k, owner, bal, idt.to_string()))
            })
            .collect()
    }

    fn recv_owned_changes(
        rx: &mut tokio::sync::broadcast::Receiver<(i64, PendingMachoNotification)>,
        cid: i64,
    ) -> Vec<(String, i64, f64, String)> {
        let mut out = Vec::new();
        while let Ok((target_cid, notif)) = rx.try_recv() {
            if target_cid == cid {
                if let Some((k, owner, bal, idt)) = account_change_summary(&notif) {
                    out.push((k, owner, bal, idt.to_string()));
                }
            }
        }
        out
    }

    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    )
    .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
    let now = 1_700_000_000_u64;
    let sys_id: u32 = 30_000_142;
    let hf_pilot = 90_091_001_i64;
    let hf_ship_id = 1_091_000_001_i64;
    ctx.db
        .provision_gm_account("hf_bf01a_pilot", "pw", hf_pilot, "HfBf01a");
    let hf_uid = ctx.db.with_snapshot(|s| s.characters[&hf_pilot].user_id);
    ctx.db
        .acquire_online_lock(hf_uid, 704, Some(hf_pilot), true, now)
        .expect("hf online lock");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&hf_pilot) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.fleet_id = None;
            ch.active_ship_id = hf_ship_id;
            ch.balance = eve_db::IskCents::from_isk(100_000);
        }
        snap.items.insert(
            hf_ship_id,
            eve_db::InventoryItemRecord {
                item_id: hf_ship_id,
                type_id: 587,
                owner_id: hf_pilot,
                location_id: i64::from(sys_id),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(hf_pilot);
    let ss = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_367)
        .expect("spawn Homefront Suspicious Signal");
    let relay_bid = match ss.progress {
        HomefrontArchetypeProgress::SuspiciousSignal { relay_ball_id, .. } => relay_ball_id,
        ref other => panic!("expected SuspiciousSignal progress, got {other:?}"),
    };
    let _ = ctx
        .systems
        .get_or_spawn(sys_id)
        .spawn_ball(eve_destiny::Ball {
            id: hf_ship_id,
            type_id: 587,
            position: ss.site_position + glam::DVec3::new(400.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 3.0,
            mass: 1.0e6,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    let mut hf_sess = SessionState::new(hf_uid);
    hf_sess.user_id = Some(hf_uid);
    hf_sess.character_id = Some(hf_pilot);
    hf_sess.solar_system_id = Some(sys_id);
    hf_sess.ship_id = Some(hf_ship_id);
    activate_homefront_acceleration_gate(&ctx, &hf_sess, ss.instance_id)
        .await
        .expect("hf pilot enters gate");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&ss.instance_id) {
            if let Some(c) = rec.contributions.get_mut(&hf_pilot) {
                c.damage_dealt = 2_000.0;
            }
            if let eve_db::service_domains::pve_sites::HomefrontProgressRecord::SuspiciousSignal {
                arrays_hacked,
                vulnerability_window_secs,
                ..
            } = &mut rec.progress
            {
                *arrays_hacked = [true; 3];
                *vulnerability_window_secs = 90;
            }
        }
    });
    let mut hf_rx = ctx.notify_tx.subscribe();
    let acct_changes = crate::services::pve_special_sites::on_special_site_npc_destroyed_core(
        &ctx.systems,
        &ctx.db,
        &ctx.sde,
        sys_id,
        relay_bid,
        Some(hf_pilot),
    )
    .await;
    assert_eq!(acct_changes.len(), 1);
    assert_eq!(acct_changes[0].0, hf_pilot);
    let expected_hf_bal = acct_changes[0].1;
    assert!(expected_hf_bal > 100_000.0);
    for (cid, bal) in acct_changes {
        let _ = ctx.notify_account_change(cid, "cash", cid, bal);
    }

    assert_eq!(
        drain_owned_changes(&ctx, hf_pilot),
        vec![("cash".to_string(), hf_pilot, expected_hf_bal, "charid".to_string())]
    );
    assert_eq!(
        recv_owned_changes(&mut hf_rx, hf_pilot),
        vec![("cash".to_string(), hf_pilot, expected_hf_bal, "charid".to_string())]
    );
}
