//! Unit and mutation-killing tests for `system_actor::types`.

use super::{
    ActiveModuleCycle, ActiveNaniteRepair, AsteroidState, ClusterNodeRegistry,
    MiningExtractionResult, PendingAnchoringDisruptor, PendingCycleAction, SpecialModuleKind,
    SystemActorState, SystemCommand, TestAccessOp, TickBroadcast, DEFAULT_NODE_LOAD_TIDI_THRESHOLD,
};
use crate::system_actor::{NpcRuntimeMutOp, ScannerProbeMutOp};
use glam::DVec3;
use std::collections::HashSet;
use tokio::sync::oneshot;

#[test]
fn cluster_node_registry_default_values_are_exact() {
    let reg = ClusterNodeRegistry::default();
    assert_eq!(reg.worker_nodes, vec![1, 2, 3, 4]);
    assert!(reg.system_node_overrides.is_empty());
    assert!(reg.reinforced_nodes.is_empty());
    assert!(reg.manual_tidi_overrides.is_empty());
    assert!(reg.sim_clock_anchoring.is_empty());
    assert_eq!(DEFAULT_NODE_LOAD_TIDI_THRESHOLD, 80);
    assert_eq!(reg.node_load_tidi_threshold, 80);
    assert_eq!(reg.next_dedicated_node_id, 100);
    assert!(!reg.auto_tidi_enabled);
    assert!(reg.scheduled_downtime_enabled);

    let cloned = reg.clone();
    assert_eq!(cloned.worker_nodes, vec![1, 2, 3, 4]);
    assert!(format!("{cloned:?}").contains("ClusterNodeRegistry"));
}

#[test]
fn asteroid_state_and_mining_extraction_result_serde_roundtrip() {
    let ast = AsteroidState {
        asteroid_id: 70_001,
        belt_id: 40_009_050,
        type_id: 1228, // Scordite
        initial_units: 20_000,
        remaining_units: 15_000,
        unit_volume: 0.15,
        depleted: false,
        respawn_at_tick: Some(500),
    };
    let json_str = serde_json::to_string(&ast).expect("serialize AsteroidState");
    let decoded: AsteroidState =
        serde_json::from_str(&json_str).expect("deserialize AsteroidState");
    assert_eq!(decoded.asteroid_id, ast.asteroid_id);
    assert_eq!(decoded.belt_id, ast.belt_id);
    assert_eq!(decoded.type_id, ast.type_id);
    assert_eq!(decoded.initial_units, ast.initial_units);
    assert_eq!(decoded.remaining_units, ast.remaining_units);
    assert!((decoded.unit_volume - ast.unit_volume).abs() < 1e-9);
    assert_eq!(decoded.depleted, ast.depleted);
    assert_eq!(decoded.respawn_at_tick, ast.respawn_at_tick);

    let ext = MiningExtractionResult {
        mined_units: 450,
        wasted_units: 50,
        remaining_units: 14_500,
        ore_type_id: 1228,
        depleted: false,
    };
    let ext_json = serde_json::to_string(&ext).expect("serialize MiningExtractionResult");
    let ext_decoded: MiningExtractionResult =
        serde_json::from_str(&ext_json).expect("deserialize MiningExtractionResult");
    assert_eq!(ext_decoded.mined_units, ext.mined_units);
    assert_eq!(ext_decoded.wasted_units, ext.wasted_units);
    assert_eq!(ext_decoded.remaining_units, ext.remaining_units);
    assert_eq!(ext_decoded.ore_type_id, ext.ore_type_id);
    assert_eq!(ext_decoded.depleted, ext.depleted);
}

#[test]
fn active_module_cycle_and_system_actor_state_defaults_and_variants() {
    let cycle = ActiveModuleCycle::default();
    assert_eq!(cycle.ship_id, 0);
    assert_eq!(cycle.module_id, 0);
    assert_eq!(cycle.module_type_id, 0);
    assert_eq!(cycle.owner_char_id, None);
    assert_eq!(cycle.target_id, None);
    assert_eq!(cycle.duration_s, 0.0);
    assert_eq!(cycle.elapsed_s, 0.0);
    assert_eq!(cycle.cap_need_per_cycle, 0.0);
    assert_eq!(cycle.repeat, 0);
    assert!(!cycle.is_overloaded);
    assert_eq!(cycle.origin_scene_epoch, None);
    assert!(cycle.can_stay_active_in_warp_check_helper());

    let state = SystemActorState::default();
    assert_eq!(state.sim_elapsed_secs, 0.0);
    assert!(state.asteroids.is_empty());
    assert!(state.active_module_cycles.is_empty());
    assert!(state.pending_cycle_actions.is_empty());
    assert!(state.active_nanite_repairs.is_empty());
    assert!(state.rah_incoming_damage.is_empty());
    assert!(state.pending_anchoring_disruptors.is_empty());
    assert!(state.ship_rack_heat.is_empty());

    let act1 = PendingCycleAction::SyncOverloadState {
        char_id: Some(30),
        ship_id: 10,
        module_id: 20,
        is_overloaded: true,
    };
    let act2 = PendingCycleAction::InvalidateShipFitting {
        char_id: Some(30),
        ship_id: 10,
    };
    assert!(format!("{act1:?}").contains("SyncOverloadState"));
    assert!(format!("{act2:?}").contains("InvalidateShipFitting"));

    let nanite = ActiveNaniteRepair {
        char_id: 30,
        ship_id: 10,
        module_id: 20,
        initial_damage_hp: 40.0,
        paste_total_needed: 8,
        paste_consumed_so_far: 3,
        duration_s: 60.0,
        elapsed_s: 15.0,
    };
    assert_eq!(nanite.clone().paste_total_needed, 8);
    assert_eq!(nanite.paste_consumed_so_far, 3);

    let anchor = PendingAnchoringDisruptor {
        id: 100,
        type_id: 12_198,
        position: DVec3::new(100.0, 200.0, 300.0),
        radius: 15_000.0,
        remaining_s: 45.0,
    };
    assert_eq!(anchor.clone().type_id, 12_198);

    let tb = TickBroadcast {
        solar_system_id: 30_000_142,
        tick: 99,
        broadcast_seq: 0,
        events: vec![],
        observer_events: std::collections::BTreeMap::new(),
        observer_updates_pyrep: std::collections::BTreeMap::new(),
    };
    assert_eq!(tb.clone().tick, 99);

    let (tx, _rx) = oneshot::channel();
    let cmd = SystemCommand::StopNonWarpModuleCycles {
        ship_id: 10,
        reply: tx,
    };
    match cmd {
        SystemCommand::StopNonWarpModuleCycles { ship_id, .. } => assert_eq!(ship_id, 10),
        _ => panic!("expected StopNonWarpModuleCycles"),
    }
}

trait CycleCheckExt {
    fn can_stay_active_in_warp_check_helper(&self) -> bool;
}

impl CycleCheckExt for ActiveModuleCycle {
    fn can_stay_active_in_warp_check_helper(&self) -> bool {
        !self.is_mwd_or_mjd && self.current_spool_cycles == 0 && self.mutadaptive_spool_step == 0.0
    }
}

#[test]
fn pending_cycle_action_all_variants_clone_and_debug() {
    let salvage = PendingCycleAction::SalvageEnd {
        char_id: 90_000_001,
        ship_id: 1001,
        module_id: 2001,
        module_type_id: 25861,
        wreck_id: 3001,
        repeat: 2,
        effect_name: "salvaging".into(),
        next_cycle_cap_deducted: true,
        deducted_cap_gj: 12.5,
    };
    let s_clone = salvage.clone();
    match s_clone {
        PendingCycleAction::SalvageEnd {
            char_id,
            ship_id,
            module_id,
            module_type_id,
            wreck_id,
            repeat,
            effect_name,
            next_cycle_cap_deducted,
            deducted_cap_gj,
        } => {
            assert_eq!(char_id, 90_000_001);
            assert_eq!(ship_id, 1001);
            assert_eq!(module_id, 2001);
            assert_eq!(module_type_id, 25861);
            assert_eq!(wreck_id, 3001);
            assert_eq!(repeat, 2);
            assert_eq!(effect_name, "salvaging");
            assert!(next_cycle_cap_deducted);
            assert!((deducted_cap_gj - 12.5).abs() < 1e-9);
        }
        _ => panic!("expected SalvageEnd"),
    }
    assert!(format!("{salvage:?}").contains("SalvageEnd"));

    let lance = PendingCycleAction::LanceBeamFired {
        attacker_char_id: 90_000_002,
        attacker_ship_id: 1002,
        attacker_ship_type_id: 3764,
        module_id: 2002,
        module_type_id: 41492,
        hits: vec![(3002, 5000.0), (3003, 7500.0)],
    };
    let l_clone = lance.clone();
    match l_clone {
        PendingCycleAction::LanceBeamFired {
            attacker_char_id,
            attacker_ship_id,
            attacker_ship_type_id,
            module_id,
            module_type_id,
            hits,
        } => {
            assert_eq!(attacker_char_id, 90_000_002);
            assert_eq!(attacker_ship_id, 1002);
            assert_eq!(attacker_ship_type_id, 3764);
            assert_eq!(module_id, 2002);
            assert_eq!(module_type_id, 41492);
            assert_eq!(hits.len(), 2);
            assert_eq!(hits[0].0, 3002);
            assert!((hits[1].1 - 7500.0).abs() < 1e-9);
        }
        _ => panic!("expected LanceBeamFired"),
    }
    assert!(format!("{lance:?}").contains("LanceBeamFired"));

    let repeat = PendingCycleAction::RepeatCycleStart {
        char_id: 90_000_003,
        ship_id: 1003,
        module_id: 2003,
        module_type_id: 526,
        target_id: Some(3004),
        duration_s: 5.0,
        is_overloaded: true,
        effect_name: "webify".into(),
    };
    let r_clone = repeat.clone();
    match r_clone {
        PendingCycleAction::RepeatCycleStart {
            char_id,
            ship_id,
            module_id,
            module_type_id,
            target_id,
            duration_s,
            is_overloaded,
            effect_name,
        } => {
            assert_eq!(char_id, 90_000_003);
            assert_eq!(ship_id, 1003);
            assert_eq!(module_id, 2003);
            assert_eq!(module_type_id, 526);
            assert_eq!(target_id, Some(3004));
            assert!((duration_s - 5.0).abs() < 1e-9);
            assert!(is_overloaded);
            assert_eq!(effect_name, "webify");
        }
        _ => panic!("expected RepeatCycleStart"),
    }
    assert!(format!("{repeat:?}").contains("RepeatCycleStart"));
}

#[test]
fn active_module_cycle_and_state_extended_default_fields() {
    let c = ActiveModuleCycle::default();
    assert!(c.linked_turrets.is_empty());
    assert_eq!(c.ammo_type_id, None);
    assert_eq!(c.damage_vector.total(), 0.0);
    assert_eq!(c.cap_drain_target, 0.0);
    assert_eq!(c.cap_transfer_target, 0.0);
    assert!(!c.nosferatu_blood_raider_override);
    assert_eq!(c.shield_boost_amount, 0.0);
    assert_eq!(c.armor_repair_amount, 0.0);
    assert_eq!(c.hull_repair_amount, 0.0);
    assert_eq!(c.remote_shield_amount, 0.0);
    assert_eq!(c.remote_armor_amount, 0.0);
    assert_eq!(c.remote_hull_amount, 0.0);
    assert_eq!(c.remote_cap_amount, 0.0);
    assert_eq!(c.remote_optimal, 0.0);
    assert_eq!(c.remote_falloff, 0.0);
    assert_eq!(c.mutadaptive_spool_step, 0.0);
    assert_eq!(c.mutadaptive_spool_max, 0.0);
    assert_eq!(c.current_spool_cycles, 0);
    assert_eq!(c.cap_booster_inject_amount, 0.0);
    assert!(!c.is_asb);
    assert_eq!(c.asb_fallback_cap_need, 0.0);
    assert!(!c.is_aar);
    assert_eq!(c.aar_paste_rate, 0);
    assert_eq!(c.aar_base_armor_repair, 0.0);
    assert!(!c.is_rah);
    assert_eq!(c.rah_shift_amount, 0.0);
    assert!(!c.is_adc);
    assert_eq!(c.ehe_hull_resists, None);
    assert_eq!(c.target_velocity_multiplier, None);
    assert!(!c.immobilize_self);
    assert!(!c.self_disallow_assistance);
    assert!(!c.self_ewar_immune);
    assert!(!c.self_disable_mwd_mjd);
    assert_eq!(c.self_mass_multiplier, None);
    assert!(!c.is_auto_targeter);
    assert_eq!(c.auto_target_max_range, 0.0);
    assert_eq!(c.auto_target_max_locks, 0);
    assert_eq!(c.auto_target_scan_res, 0.0);
    assert_eq!(c.crystal_volatility_chance, 0.0);
    assert_eq!(c.crystal_volatility_damage, 0.0);
    assert_eq!(c.pending_overloaded, None);
    assert_eq!(c.rack_idx, 0);
    assert_eq!(c.heat_damage_per_cycle, 0.0);
    assert_eq!(c.reactivation_delay_s, 0.0);
    assert_eq!(c.warp_scramble_points, 0);
    assert!(!c.disables_target_mwd_mjd);
    assert_eq!(c.warp_core_stab_bonus, 0);
    assert_eq!(c.hic_bubble_radius_m, None);
    assert_eq!(c.hic_velocity_multiplier, None);
    assert_eq!(c.hic_sig_multiplier, None);
    assert_eq!(c.hic_mass_addition, None);
    assert_eq!(c.mjd_jump_distance_m, None);
    assert_eq!(c.mjfg_field_params, None);
    assert!(!c.grants_interdiction_nullification);
    assert_eq!(c.effective_max_capacitor, None);
    assert_eq!(c.max_effective_range_m, None);
    assert_eq!(c.lance_beam_dir, None);
    assert_eq!(c.grappler_optimal_m, 0.0);
    assert_eq!(c.grappler_falloff_m, 0.0);
    assert_eq!(c.grappler_speed_factor_pct, 0.0);
    assert_eq!(c.started_at_unix, 0);

    let st = SystemActorState::default();
    assert!(st.base_scramble_strengths.is_empty());
    assert!(st.base_core_strengths.is_empty());
    assert!(st.asteroid_templates.is_empty());
    assert!(st.sde_opt.is_none());
    assert!(st.db_opt.is_none());
    assert!(st.mechanic_rng_opt.is_none());
    assert!(st.pending_notifications_opt.is_none());
    assert!(st.notify_tx_opt.is_none());
}

#[test]
fn cluster_node_registry_overrides_and_clock_anchoring() {
    let mut reg = ClusterNodeRegistry::default();
    reg.system_node_overrides.insert(30_000_142, 100);
    reg.reinforced_nodes.insert(100, 30_000_142);
    reg.manual_tidi_overrides.insert(30_000_142, 0.5);
    reg.sim_clock_anchoring
        .insert(30_000_142, (133_000_000_000_000_000, 133_000_000_000_000_000, 0.5));
    reg.auto_tidi_enabled = true;
    reg.scheduled_downtime_enabled = false;
    reg.node_load_tidi_threshold = 120;
    reg.next_dedicated_node_id = 101;

    let cloned = reg.clone();
    assert_eq!(cloned.system_node_overrides.get(&30_000_142), Some(&100));
    assert_eq!(cloned.reinforced_nodes.get(&100), Some(&30_000_142));
    assert_eq!(cloned.manual_tidi_overrides.get(&30_000_142), Some(&0.5));
    assert_eq!(
        cloned.sim_clock_anchoring.get(&30_000_142),
        Some(&(133_000_000_000_000_000, 133_000_000_000_000_000, 0.5))
    );
    assert!(cloned.auto_tidi_enabled);
    assert!(!cloned.scheduled_downtime_enabled);
    assert_eq!(cloned.node_load_tidi_threshold, 120);
    assert_eq!(cloned.next_dedicated_node_id, 101);
}

#[test]
fn system_command_all_variants_construct_and_match() {
    use eve_destiny::{Ball, CombatState, DamageVector, DestinyEvent, MovementMode, SlimItemMeta, TargetLock};
    use std::collections::HashMap;

    fn tag_of(cmd: SystemCommand) -> &'static str {
        match cmd {
            SystemCommand::SpawnBall { .. } => "SpawnBall",
            SystemCommand::SpawnBallWithCombat { .. } => "SpawnBallWithCombat",
            SystemCommand::SpawnBallWithMeta { .. } => "SpawnBallWithMeta",
            SystemCommand::SpawnBallWithMetaTagged { .. } => "SpawnBallWithMetaTagged",
            SystemCommand::ChangeSlimItem { .. } => "ChangeSlimItem",
            SystemCommand::SetBallWormholeStages { .. } => "SetBallWormholeStages",
            SystemCommand::SetBallMaxVelocity { .. } => "SetBallMaxVelocity",
            SystemCommand::SetBallMaxVelocityCap { .. } => "SetBallMaxVelocityCap",
            SystemCommand::GetBallSlimItem { .. } => "GetBallSlimItem",
            SystemCommand::SpawnAsteroid { .. } => "SpawnAsteroid",
            SystemCommand::MineAsteroid { .. } => "MineAsteroid",
            SystemCommand::GetAsteroidState { .. } => "GetAsteroidState",
            SystemCommand::BreakGateCloak { .. } => "BreakGateCloak",
            SystemCommand::PopulateAsteroids { .. } => "PopulateAsteroids",
            SystemCommand::RemoveBall { .. } => "RemoveBall",
            SystemCommand::RemoveBallIfToken { .. } => "RemoveBallIfToken",
            SystemCommand::AcceptDocking { .. } => "AcceptDocking",
            SystemCommand::EmitPackagedActions { .. } => "EmitPackagedActions",
            SystemCommand::SetMovementMode { .. } => "SetMovementMode",
            SystemCommand::SetWarpMovementMode { .. } => "SetWarpMovementMode",
            SystemCommand::SetWarpScrambleStrength { .. } => "SetWarpScrambleStrength",
            SystemCommand::SetWarpCoreStrength { .. } => "SetWarpCoreStrength",
            SystemCommand::AddWarpBubble { .. } => "AddWarpBubble",
            SystemCommand::RemoveWarpBubble { .. } => "RemoveWarpBubble",
            SystemCommand::SetSpeedFraction { .. } => "SetSpeedFraction",
            SystemCommand::SetBallPosition { .. } => "SetBallPosition",
            SystemCommand::EmitDestinyEvent { .. } => "EmitDestinyEvent",
            SystemCommand::EmitObserverDestinyEvent { .. } => "EmitObserverDestinyEvent",
            SystemCommand::GotoPoint { .. } => "GotoPoint",
            SystemCommand::PushSetState { .. } => "PushSetState",
            SystemCommand::GetBallSnapshot { .. } => "GetBallSnapshot",
            SystemCommand::GetBallGroupId { .. } => "GetBallGroupId",
            SystemCommand::ListBalls { .. } => "ListBalls",
            SystemCommand::ListBallsInBubble { .. } => "ListBallsInBubble",
            SystemCommand::GetSetState { .. } => "GetSetState",
            SystemCommand::GetSetStateWithSeq { .. } => "GetSetStateWithSeq",
            SystemCommand::GetBubbleIdForBall { .. } => "GetBubbleIdForBall",
            SystemCommand::DrainObserverUpdates { .. } => "DrainObserverUpdates",
            SystemCommand::DrainObserverUpdatesWithSeq { .. } => "DrainObserverUpdatesWithSeq",
            SystemCommand::ApplyDamage { .. } => "ApplyDamage",
            SystemCommand::ApplyTrueDamage { .. } => "ApplyTrueDamage",
            SystemCommand::StepManual { .. } => "StepManual",
            SystemCommand::StepManualTickOnly { .. } => "StepManualTickOnly",
            SystemCommand::FastForwardClock { .. } => "FastForwardClock",
            SystemCommand::GetTargetLocks { .. } => "GetTargetLocks",
            SystemCommand::AddTargetLock { .. } => "AddTargetLock",
            SystemCommand::AddTargetLockBreakingProtection { .. } => {
                "AddTargetLockBreakingProtection"
            }
            SystemCommand::RemoveTargetLock { .. } => "RemoveTargetLock",
            SystemCommand::RemoveTargetLockQuiet { .. } => "RemoveTargetLockQuiet",
            SystemCommand::ClearTargetLocks { .. } => "ClearTargetLocks",
            SystemCommand::ClearTargetLocksQuiet { .. } => "ClearTargetLocksQuiet",
            SystemCommand::SetCapacitor { .. } => "SetCapacitor",
            SystemCommand::HealCombatState { .. } => "HealCombatState",
            SystemCommand::SetCombatState { .. } => "SetCombatState",
            SystemCommand::GetCombatState { .. } => "GetCombatState",
            SystemCommand::AddModuleCycle { .. } => "AddModuleCycle",
            SystemCommand::RemoveModuleCycle { .. } => "RemoveModuleCycle",
            SystemCommand::RequestCycleDeactivation { .. } => "RequestCycleDeactivation",
            SystemCommand::FireWeaponCycleVolley { .. } => "FireWeaponCycleVolley",
            SystemCommand::HasModuleCycle { .. } => "HasModuleCycle",
            SystemCommand::ReconcileModuleCycleBeforeActivate { .. } => "ReconcileModuleCycleBeforeActivate",
            SystemCommand::SetInterdictionNullified { .. } => "SetInterdictionNullified",
            SystemCommand::MicroJump { .. } => "MicroJump",
            SystemCommand::MicroJumpField { .. } => "MicroJumpField",
            SystemCommand::IsBallScrambled { .. } => "IsBallScrambled",
            SystemCommand::AddInterdictionSphere { .. } => "AddInterdictionSphere",
            SystemCommand::AddMobileWarpDisruptor { .. } => "AddMobileWarpDisruptor",
            SystemCommand::ApplyEcmJam { .. } => "ApplyEcmJam",
            SystemCommand::ApplyEcmJamFrom { .. } => "ApplyEcmJamFrom",
            SystemCommand::ApplyEcmJamFromModule { .. } => "ApplyEcmJamFromModule",
            SystemCommand::ApplyEcmBurst { .. } => "ApplyEcmBurst",
            SystemCommand::ScheduleMobileWarpDisruptor { .. } => "ScheduleMobileWarpDisruptor",
            SystemCommand::UpdateModuleOverload { .. } => "UpdateModuleOverload",
            SystemCommand::StartNaniteRepair { .. } => "StartNaniteRepair",
            SystemCommand::StopNaniteRepair { .. } => "StopNaniteRepair",
            SystemCommand::CancelShipNaniteRepairs { .. } => "CancelShipNaniteRepairs",
            SystemCommand::RecordIncomingArmorDamage { .. } => "RecordIncomingArmorDamage",
            SystemCommand::StopNonWarpModuleCycles { .. } => "StopNonWarpModuleCycles",
            SystemCommand::FlushPeerObserverUpdates { .. } => "FlushPeerObserverUpdates",
            SystemCommand::TakeBall { .. } => "TakeBall",
            SystemCommand::RestoreBall { .. } => "RestoreBall",
            SystemCommand::RestoreBallIfAbsent { .. } => "RestoreBallIfAbsent",
            SystemCommand::ModifyCombatState { .. } => "ModifyCombatState",
            SystemCommand::FlushConditionCheckpoint { .. } => "FlushConditionCheckpoint",
            SystemCommand::ApplyFitProjection { .. } => "ApplyFitProjection",
            SystemCommand::TrackModuleReloadSim { .. } => "TrackModuleReloadSim",
            SystemCommand::RepairCombatState { .. } => "RepairCombatState",
            SystemCommand::CurrentTick { .. } => "CurrentTick",
            SystemCommand::BreakProtection { .. } => "BreakProtection",
            SystemCommand::ForceDecloak { .. } => "ForceDecloak",
            SystemCommand::GetProtectionSnapshot { .. } => "GetProtectionSnapshot",
            SystemCommand::ActivateModuleCycleAtomic { .. } => "ActivateModuleCycleAtomic",
            SystemCommand::CommitLancerActivationAtomic { .. } => "CommitLancerActivationAtomic",
            SystemCommand::AddCapacitorClamped { .. } => "AddCapacitorClamped",
            SystemCommand::TryDebitCapacitorUnclamped { .. } => "TryDebitCapacitorUnclamped",
            SystemCommand::AddCapacitorWithCeiling { .. } => "AddCapacitorWithCeiling",
            SystemCommand::SetMovementModeBreakingProtection { .. } => "SetMovementModeBreakingProtection",
            SystemCommand::SetWarpMovementModeBreakingProtection { .. } => "SetWarpMovementModeBreakingProtection",
            SystemCommand::SetSpeedFractionBreakingProtection { .. } => "SetSpeedFractionBreakingProtection",
            SystemCommand::GotoPointBreakingProtection { .. } => "GotoPointBreakingProtection",
            SystemCommand::ConvertBallToRigidAt { .. } => "ConvertBallToRigidAt",
            SystemCommand::SetBallTypeId { .. } => "SetBallTypeId",
            SystemCommand::SetCombatStateHpBounds { .. } => "SetCombatStateHpBounds",
            SystemCommand::ApplyNpcAiStepEffects { .. } => "ApplyNpcAiStepEffects",
            SystemCommand::ApplyNpcRemoteRepairs { .. } => "ApplyNpcRemoteRepairs",
            SystemCommand::ExecuteExtendedNpcAttack { .. } => "ExecuteExtendedNpcAttack",
            SystemCommand::ClearNpcScramTargets { .. } => "ClearNpcScramTargets",
            SystemCommand::StepExtDeployables { .. } => "StepExtDeployables",
            SystemCommand::ReconnectLiveShipInSpace { .. } => "ReconnectLiveShipInSpace",
            SystemCommand::SpawnReconnectedShipInSpace { .. } => "SpawnReconnectedShipInSpace",
            SystemCommand::StartDisconnectedEmergencyWarp { .. } => "StartDisconnectedEmergencyWarp",
            SystemCommand::PrepareDisconnectedWarp { .. } => "PrepareDisconnectedWarp",
            SystemCommand::ReconcileDisconnectedWarp { .. } => "ReconcileDisconnectedWarp",
            SystemCommand::HandoffInSpacePilotObserver { .. } => "HandoffInSpacePilotObserver",
            SystemCommand::UpdateBallDbuffs { .. } => "UpdateBallDbuffs",
            SystemCommand::EmitLogiSoakStopFx { .. } => "EmitLogiSoakStopFx",
            SystemCommand::StepDeadwarps { .. } => "StepDeadwarps",
            SystemCommand::StepLogiSoakCycle { .. } => "StepLogiSoakCycle",
            SystemCommand::UpsertDroneMiner { .. } => "UpsertDroneMiner",
            SystemCommand::RescheduleDroneMiner { .. } => "RescheduleDroneMiner",
            SystemCommand::SetDroneNextReadyUnix { .. } => "SetDroneNextReadyUnix",
            SystemCommand::ClearDroneRuntime { .. } => "ClearDroneRuntime",
            SystemCommand::FlushFighterCheckpoint { .. } => "FlushFighterCheckpoint",
            SystemCommand::LoadOrUnloadFighterTube { .. } => "LoadOrUnloadFighterTube",
            SystemCommand::FighterLaunchOp { .. } => "FighterLaunchOp",
            SystemCommand::FighterRecallOp { .. } => "FighterRecallOp",
            SystemCommand::ApplyDamageToFighterSquadron { .. } => "ApplyDamageToFighterSquadron",
            SystemCommand::AbandonOwnedFighters { .. } => "AbandonOwnedFighters",
            SystemCommand::ClaimOrRestoreAbandonedFighterForScoop { .. } => {
                "ClaimOrRestoreAbandonedFighterForScoop"
            }
            SystemCommand::MutateFighterAbilityState { .. } => "MutateFighterAbilityState",
            SystemCommand::CleanupDestroyedFighter { .. } => "CleanupDestroyedFighter",
            SystemCommand::ExtractShipFighterTubes { .. } => "ExtractShipFighterTubes",
            SystemCommand::InsertShipFighterTubes { .. } => "InsertShipFighterTubes",
            SystemCommand::SeedAbandonedFighters { .. } => "SeedAbandonedFighters",
            SystemCommand::ReloadFighterStateClean { .. } => "ReloadFighterStateClean",
            SystemCommand::MergeFighterState { .. } => "MergeFighterState",
            SystemCommand::TestHelperFighterOp { .. } => "TestHelperFighterOp",
            SystemCommand::UpsertActiveDrones { .. } => "UpsertActiveDrones",
            SystemCommand::ReserveDroneLaunches { .. } => "ReserveDroneLaunches",
            SystemCommand::FinalizeDroneLaunches { .. } => "FinalizeDroneLaunches",
            SystemCommand::ReconnectDrones { .. } => "ReconnectDrones",
            SystemCommand::MutateActiveDrones { .. } => "MutateActiveDrones",
            SystemCommand::MutateActiveDronesWithClaims { .. } => "MutateActiveDronesWithClaims",
            SystemCommand::ScoopDroneClaimOp { .. } => "ScoopDroneClaimOp",
            SystemCommand::HydrateActiveDronesFromSqlite { .. } => "HydrateActiveDronesFromSqlite",
            SystemCommand::SnapshotDirtyActiveDrones { .. } => "SnapshotDirtyActiveDrones",
            SystemCommand::CommitActiveDronesFlushed { .. } => "CommitActiveDronesFlushed",
            SystemCommand::UpsertProjectedEwar { .. } => "UpsertProjectedEwar",
            SystemCommand::RecordProjectedEwarSource { .. } => "RecordProjectedEwarSource",
            SystemCommand::RemoveProjectedEwarByModule { .. } => "RemoveProjectedEwarByModule",
            SystemCommand::ClearProjectedEwarForTarget { .. } => "ClearProjectedEwarForTarget",
            SystemCommand::RecordActiveEwarStart { .. } => "RecordActiveEwarStart",
            SystemCommand::ReplaceActiveEwarStarts { .. } => "ReplaceActiveEwarStarts",
            SystemCommand::FlushModuleEwar { .. } => "FlushModuleEwar",
            SystemCommand::ClearEwarState { .. } => "ClearEwarState",
            SystemCommand::UpsertRemoteAssistance { .. } => "UpsertRemoteAssistance",
            SystemCommand::RemoveRemoteAssistanceByModule { .. } => "RemoveRemoteAssistanceByModule",
            SystemCommand::SetRemoteAssistanceForTarget { .. } => "SetRemoteAssistanceForTarget",
            SystemCommand::TryAcquireInFlightSuperweapon { .. } => "TryAcquireInFlightSuperweapon",
            SystemCommand::ReleaseInFlightSuperweapon { .. } => "ReleaseInFlightSuperweapon",
            SystemCommand::RecordModuleCooldown { .. } => "RecordModuleCooldown",
            SystemCommand::SeedModuleCooldownEntry { .. } => "SeedModuleCooldownEntry",
            SystemCommand::RemoveModuleCooldown { .. } => "RemoveModuleCooldown",
            SystemCommand::ClearShipModuleCooldowns { .. } => "ClearShipModuleCooldowns",
            SystemCommand::ClearAllModuleCooldowns { .. } => "ClearAllModuleCooldowns",
            SystemCommand::ReplaceModuleCooldowns { .. } => "ReplaceModuleCooldowns",
            SystemCommand::PruneExpiredModuleCooldowns { .. } => "PruneExpiredModuleCooldowns",
            SystemCommand::SnapshotModuleCooldownCheckpoint { .. } => {
                "SnapshotModuleCooldownCheckpoint"
            }
            SystemCommand::RecordModuleReloadSimDeadlines { .. } => {
                "RecordModuleReloadSimDeadlines"
            }
            SystemCommand::ClearModuleReloadSimDeadline { .. } => {
                "ClearModuleReloadSimDeadline"
            }
            SystemCommand::ApplyLoadingCooldownTransitions { .. } => {
                "ApplyLoadingCooldownTransitions"
            }
            SystemCommand::ApplyPersistedCooldownCommit { .. } => {
                "ApplyPersistedCooldownCommit"
            }
            SystemCommand::HydrateWeaponEffects { .. } => "HydrateWeaponEffects",
            SystemCommand::UpsertEntropicSpoolActivation { .. } => "UpsertEntropicSpoolActivation",
            SystemCommand::AdvanceEntropicSpoolCycle { .. } => "AdvanceEntropicSpoolCycle",
            SystemCommand::UpdateEntropicSpool { .. } => "UpdateEntropicSpool",
            SystemCommand::RemoveEntropicSpool { .. } => "RemoveEntropicSpool",
            SystemCommand::CollectAndClearEntropicSpoolsForShip { .. } => {
                "CollectAndClearEntropicSpoolsForShip"
            }
            SystemCommand::UpsertInFlightMissile { .. } => "UpsertInFlightMissile",
            SystemCommand::RemoveInFlightMissile { .. } => "RemoveInFlightMissile",
            SystemCommand::DamageInFlightMissile { .. } => "DamageInFlightMissile",
            SystemCommand::InterceptInFlightMissile { .. } => "InterceptInFlightMissile",
            SystemCommand::UpsertActiveBreacherDot { .. } => "UpsertActiveBreacherDot",
            SystemCommand::RemoveActiveBreacherDot { .. } => "RemoveActiveBreacherDot",
            SystemCommand::FlushWeaponEffectsCheckpoint { .. } => "FlushWeaponEffectsCheckpoint",
            SystemCommand::ShutdownActor { .. } => "ShutdownActor",
            SystemCommand::RefreshStargateActivationStates { .. } => "RefreshStargateActivationStates",
            SystemCommand::ActivateStargateTransitionForDest { .. } => "ActivateStargateTransitionForDest",
            SystemCommand::ActivateStargateTransition { .. } => "ActivateStargateTransition",
            SystemCommand::SetStargateActivationState { .. } => "SetStargateActivationState",
            SystemCommand::SettleStargateActivationStates { .. } => "SettleStargateActivationStates",
            SystemCommand::MutateExternalActiveModule { .. } => "MutateExternalActiveModule",
            SystemCommand::RepairCombatStateSync { .. } => "RepairCombatStateSync",
            SystemCommand::SetBallPositionSync { .. } => "SetBallPositionSync",
            SystemCommand::StopBall { .. } => "StopBall",
            SystemCommand::RemoveBallSync { .. } => "RemoveBallSync",
            SystemCommand::CancelShipNaniteRepairsSync { .. } => "CancelShipNaniteRepairsSync",
            SystemCommand::CancelNaniteRepairsForShip { .. } => "CancelNaniteRepairsForShip",
            SystemCommand::TrySpawnAsteroid { .. } => "TrySpawnAsteroid",
            SystemCommand::SyncAsteroidQuantity { .. } => "SyncAsteroidQuantity",
            SystemCommand::TrySpawnBallWithMeta { .. } => "TrySpawnBallWithMeta",
            SystemCommand::MarkBallNonFree { .. } => "MarkBallNonFree",
            SystemCommand::TrackModuleReloadSimSync { .. } => "TrackModuleReloadSimSync",
            SystemCommand::TryHandoffInSpaceObserver { .. } => "TryHandoffInSpaceObserver",
            SystemCommand::TrySpawnBallWithCombat { .. } => "TrySpawnBallWithCombat",
            SystemCommand::UpdateCombatState { .. } => "UpdateCombatState",
            SystemCommand::ApplyDirectCombatDamage { .. } => "ApplyDirectCombatDamage",
            SystemCommand::SyncShipBallparkStats { .. } => "SyncShipBallparkStats",
            SystemCommand::RespawnDepletedBeltsOnDowntime { .. } => "RespawnDepletedBeltsOnDowntime",
            SystemCommand::TryStepManual { .. } => "TryStepManual",
            SystemCommand::TakePendingCycleActions { .. } => "TakePendingCycleActions",
            SystemCommand::MutateWarpState { .. } => "MutateWarpState",
            SystemCommand::FinishWarpForDock { .. } => "FinishWarpForDock",
            SystemCommand::FlushDirtyConditionCheckpointSync { .. } => "FlushDirtyConditionCheckpointSync",
            SystemCommand::StepFullTick { .. } => "StepFullTick",
            SystemCommand::TryRemoveModuleCycle { .. } => "TryRemoveModuleCycle",
            SystemCommand::GetInterdictionLauncherLastFire { .. } => {
                "GetInterdictionLauncherLastFire"
            }
            SystemCommand::RecordInterdictionProbeLaunch { .. } => "RecordInterdictionProbeLaunch",
            SystemCommand::ClearTacticalRuntime { .. } => "ClearTacticalRuntime",
            SystemCommand::AdvanceSimElapsedSecs { .. } => "AdvanceSimElapsedSecs",
            SystemCommand::InsertActiveWubbleDebuff { .. } => "InsertActiveWubbleDebuff",
            SystemCommand::TryInsertMiningCycle { .. } => "TryInsertMiningCycle",
            SystemCommand::UpsertMiningCycle { .. } => "UpsertMiningCycle",
            SystemCommand::RemoveMiningCycle { .. } => "RemoveMiningCycle",
            SystemCommand::ClearMiningCycles { .. } => "ClearMiningCycles",
            SystemCommand::MutateScannerProbes { .. } => "MutateScannerProbes",
            SystemCommand::ReplaceScannerProbes { .. } => "ReplaceScannerProbes",
            SystemCommand::PushProbeScanContext { .. } => "PushProbeScanContext",
            SystemCommand::TakeMatchingProbeScanContext { .. } => "TakeMatchingProbeScanContext",
            SystemCommand::PruneProbeIdsFromScanContexts { .. } => "PruneProbeIdsFromScanContexts",
            SystemCommand::ReconcileProbeScanContexts { .. } => "ReconcileProbeScanContexts",
            SystemCommand::ClearProbeScanContexts { .. } => "ClearProbeScanContexts",
            SystemCommand::PushMoonProbe { .. } => "PushMoonProbe",
            SystemCommand::DrainArrivedMoonProbes { .. } => "DrainArrivedMoonProbes",
            SystemCommand::ReplaceMoonProbes { .. } => "ReplaceMoonProbes",
            SystemCommand::NpcSpawnsPlanBeltRats { .. } => "NpcSpawnsPlanBeltRats",
            SystemCommand::NpcSpawnsCommitEntities { .. } => "NpcSpawnsCommitEntities",
            SystemCommand::NpcSpawnsPlanAiStep { .. } => "NpcSpawnsPlanAiStep",
            SystemCommand::NpcSpawnsApplyAiCleanup { .. } => "NpcSpawnsApplyAiCleanup",
            SystemCommand::NpcSpawnsRemoveAndCooldown { .. } => "NpcSpawnsRemoveAndCooldown",
            SystemCommand::NpcSpawnsRemoveWithGroupRespawn { .. } => {
                "NpcSpawnsRemoveWithGroupRespawn"
            }
            SystemCommand::NpcSpawnsRemoveEntities { .. } => "NpcSpawnsRemoveEntities",
            SystemCommand::ApplySentryGunAggressionStep { .. } => "ApplySentryGunAggressionStep",
            SystemCommand::DeactivateSentryGunAggression { .. } => "DeactivateSentryGunAggression",
            SystemCommand::SetGmLogiSoak { .. } => "SetGmLogiSoak",
            SystemCommand::TakeGmLogiSoak { .. } => "TakeGmLogiSoak",
            SystemCommand::UpdateGmLogiSoakNpcIds { .. } => "UpdateGmLogiSoakNpcIds",
            SystemCommand::InsertGmDeadwarp { .. } => "InsertGmDeadwarp",
            SystemCommand::RemoveGmDeadwarp { .. } => "RemoveGmDeadwarp",
            SystemCommand::MutateNpcRuntime { .. } => "MutateNpcRuntime",
            SystemCommand::ReplaceNpcRuntime { .. } => "ReplaceNpcRuntime",
            SystemCommand::SpawnStaticBallWithMeta { .. } => "SpawnStaticBallWithMeta",
            #[cfg(any(test, feature = "testkit"))]
            SystemCommand::TestAccess { .. } => "TestAccess",
            SystemCommand::QueuePostWarpAction { .. } => "QueuePostWarpAction",
            SystemCommand::GetShipDespawnEpoch { .. } => "GetShipDespawnEpoch",
            SystemCommand::RemoveBallIfDespawnEpoch { .. } => "RemoveBallIfDespawnEpoch",
        }
    }

    let ball = Ball {
        id: 1,
        type_id: 587,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    };
    let ast = AsteroidState {
        asteroid_id: 2,
        belt_id: 3,
        type_id: 1228,
        initial_units: 100,
        remaining_units: 100,
        unit_volume: 0.1,
        depleted: false,
        respawn_at_tick: None,
    };

    let cmds = vec![
        SystemCommand::SpawnBall { ball: ball.clone(), reply: oneshot::channel().0 },
        SystemCommand::SpawnBallWithCombat { ball: ball.clone(), combat_state: CombatState::default(), reply: oneshot::channel().0 },
        SystemCommand::SpawnBallWithMeta { ball: ball.clone(), combat_state: CombatState::default(), slim_meta: SlimItemMeta::default(), reply: oneshot::channel().0 },
        SystemCommand::ChangeSlimItem { ball_id: 1, slim_meta: SlimItemMeta::default(), reply: oneshot::channel().0 },
        SystemCommand::SetBallWormholeStages { ball_id: 1, wormhole_age: 1, wormhole_size: 1.0, reply: oneshot::channel().0 },
        SystemCommand::SetBallMaxVelocity { ball_id: 1, max_velocity: 400.0, reply: oneshot::channel().0 },
        SystemCommand::SetBallMaxVelocityCap { ball_id: 1, cap: Some(250.0), reply: oneshot::channel().0 },
        SystemCommand::GetBallSlimItem { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::SpawnAsteroid { asteroid: ast, ball: ball.clone(), reply: oneshot::channel().0 },
        SystemCommand::MineAsteroid { asteroid_id: 2, requested_units: 10, waste_probability: 0.1, persist_db: false, reply: oneshot::channel().0 },
        SystemCommand::GetAsteroidState { asteroid_id: 2, reply: oneshot::channel().0 },
        SystemCommand::BreakGateCloak { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::PopulateAsteroids { reply: oneshot::channel().0 },
        SystemCommand::RemoveBall { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::AcceptDocking { ship_id: 1, station_id: 60_003_760, station_pos: DVec3::ZERO, reply: oneshot::channel().0 },
        SystemCommand::EmitPackagedActions { ball_id: 1, events: vec![], reply: oneshot::channel().0 },
        SystemCommand::SetMovementMode { ball_id: 1, mode: MovementMode::Stop, reply: oneshot::channel().0 },
        SystemCommand::SetWarpMovementMode { ball_id: 1, mode: MovementMode::Stop, provenance: super::WarpProvenance::PlayerOrFleetWarp, reply: oneshot::channel().0 },
        SystemCommand::SetWarpScrambleStrength { ball_id: 1, strength: 2, reply: oneshot::channel().0 },
        SystemCommand::SetWarpCoreStrength { ball_id: 1, strength: 3, reply: oneshot::channel().0 },
        SystemCommand::AddWarpBubble { id: 10, position: DVec3::ZERO, radius: 20_000.0, reply: oneshot::channel().0 },
        SystemCommand::RemoveWarpBubble { id: 10, reply: oneshot::channel().0 },
        SystemCommand::SetSpeedFraction { ball_id: 1, fraction: 0.5, reply: oneshot::channel().0 },
        SystemCommand::SetBallPosition { ball_id: 1, position: DVec3::X, reply: oneshot::channel().0 },
        SystemCommand::EmitDestinyEvent { ball_id: 1, event: DestinyEvent::OnSlimItemChange { ball_id: 1 }, reply: oneshot::channel().0 },
        SystemCommand::EmitObserverDestinyEvent { observer_ball_id: 1, event: DestinyEvent::OnSlimItemChange { ball_id: 1 }, reply: oneshot::channel().0 },
        SystemCommand::GotoPoint { ball_id: 1, point: DVec3::Y, reply: oneshot::channel().0 },
        SystemCommand::PushSetState { observer_ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::GetBallSnapshot { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::GetBallGroupId { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::ListBalls { reply: oneshot::channel().0 },
        SystemCommand::ListBallsInBubble { observer_ball_id: 1, dynamic_only: true, reply: oneshot::channel().0 },
        SystemCommand::GetSetState { observer_ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::GetBubbleIdForBall { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::DrainObserverUpdates { observer_ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::ApplyDamage { ball_id: 1, damage: DamageVector::default(), reply: oneshot::channel().0 },
        SystemCommand::ApplyTrueDamage { ball_id: 1, amount: 50.0, reply: oneshot::channel().0 },
        SystemCommand::StepManual { dt: 1.0, reply: oneshot::channel().0 },
        SystemCommand::FastForwardClock { ship_id: 1, secs: 60, reply: oneshot::channel().0 },
        SystemCommand::GetTargetLocks { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::AddTargetLock { source_id: 1, lock: TargetLock { target_id: 2, lock_time_ms: 100.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None }, reply: oneshot::channel().0 },
        SystemCommand::RemoveTargetLock { source_id: 1, target_id: 2, reply: oneshot::channel().0 },
        SystemCommand::RemoveTargetLockQuiet { source_id: 1, target_id: 2, reply: oneshot::channel().0 },
        SystemCommand::ClearTargetLocks { source_id: 1, reply: oneshot::channel().0 },
        SystemCommand::ClearTargetLocksQuiet { source_id: 1, reply: oneshot::channel().0 },
        SystemCommand::SetCapacitor { ball_id: 1, capacitor: 50.0, reply: oneshot::channel().0 },
        SystemCommand::HealCombatState { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::SetCombatState { ball_id: 1, combat_state: CombatState::default(), reply: oneshot::channel().0 },
        SystemCommand::GetCombatState { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::AddModuleCycle { cycle: ActiveModuleCycle::default(), reply: oneshot::channel().0 },
        SystemCommand::RemoveModuleCycle { ship_id: 1, module_id: 2, reply: oneshot::channel().0 },
        SystemCommand::RequestCycleDeactivation { ship_id: 1, module_id: 2, reply: oneshot::channel().0 },
        SystemCommand::FireWeaponCycleVolley { ship_id: 1, module_id: 2, reply: oneshot::channel().0 },
        SystemCommand::HasModuleCycle { ship_id: 1, module_id: 2, reply: oneshot::channel().0 },
        SystemCommand::ReconcileModuleCycleBeforeActivate { ship_id: 1, module_id: 2, now_unix: 0, reply: oneshot::channel().0 },
        SystemCommand::SetInterdictionNullified { ball_id: 1, nullified: true, reply: oneshot::channel().0 },
        SystemCommand::MicroJump { ball_id: 1, distance_meters: 100_000.0, reply: oneshot::channel().0 },
        SystemCommand::MicroJumpField { ball_id: 1, distance_meters: 100_000.0, field_radius_meters: 6_000.0, max_jumped_ships: 25, reply: oneshot::channel().0 },
        SystemCommand::IsBallScrambled { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::AddInterdictionSphere { id: 11, position: DVec3::ZERO, radius: 20_000.0, reply: oneshot::channel().0 },
        SystemCommand::AddMobileWarpDisruptor { id: 12, position: DVec3::ZERO, radius: 15_000.0, reply: oneshot::channel().0 },
        SystemCommand::ApplyEcmJam { target_id: 1, duration_s: 20.0, reply: oneshot::channel().0 },
        SystemCommand::ApplyEcmBurst { source_id: 1, burst_radius_m: 10_000.0, jam_strengths: [5.0; 4], duration_s: 20.0, roll: 0.1, ship_eval_overrides: Some(HashMap::new()), reply: oneshot::channel().0 },
        SystemCommand::ScheduleMobileWarpDisruptor { id: 13, type_id: 12_198, position: DVec3::ZERO, radius: 15_000.0, anchoring_delay_s: 10.0, reply: oneshot::channel().0 },
        SystemCommand::UpdateModuleOverload { ship_id: 1, module_id: 2, is_overloaded: true, reply: oneshot::channel().0 },
        SystemCommand::StartNaniteRepair { repair: ActiveNaniteRepair { char_id: 1, ship_id: 1, module_id: 2, initial_damage_hp: 10.0, paste_total_needed: 1, paste_consumed_so_far: 1, duration_s: 5.0, elapsed_s: 0.0 }, reply: oneshot::channel().0 },
        SystemCommand::StopNaniteRepair { ship_id: 1, module_id: 2, reply: oneshot::channel().0 },
        SystemCommand::RecordIncomingArmorDamage { ship_id: 1, damage: [1.0, 2.0, 3.0, 4.0], reply: oneshot::channel().0 },
        SystemCommand::StopNonWarpModuleCycles { ship_id: 1, reply: oneshot::channel().0 },
        SystemCommand::FlushPeerObserverUpdates { exclude_ball_id: None, reply: oneshot::channel().0 },
        SystemCommand::FlushConditionCheckpoint { reply: oneshot::channel().0 },
        SystemCommand::RepairCombatState {
            ball_id: 1,
            hull_heal: 10.0,
            armor_heal: 10.0,
            shield_heal: 10.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::CurrentTick { reply: oneshot::channel().0 },
        SystemCommand::RestoreBallIfAbsent {
            taken: super::TakenBall {
                tick: 0,
                ball: ball.clone(),
                combat_state: None,
                slim_meta: None,
                cycles_cleared: 0,
                removed_own_cycles: Vec::new(),
                pre_cleanup_combat_flags: None,
                active_wubble_debuff: None,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::SpawnBallWithMetaTagged {
            ball: ball.clone(),
            combat_state: CombatState::default(),
            slim_meta: SlimItemMeta::default(),
            spawn_token: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveBallIfToken {
            ball_id: 1,
            spawn_token: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::GetSetStateWithSeq {
            observer_ball_id: 1,
            min_stamp: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::AddTargetLockBreakingProtection {
            source_id: 1,
            lock: TargetLock { target_id: 2, lock_time_ms: 100.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None },
            reply: oneshot::channel().0,
        },
        SystemCommand::SetSpeedFractionBreakingProtection {
            ball_id: 1,
            char_id: Some(90_000_001),
            fraction: 0.5,
            reason: super::ProtectionBreakReason::SubwarpMovement,
            real_now_unix: 1_700_000_000,
            reply: oneshot::channel().0,
        },
        SystemCommand::ConvertBallToRigidAt {
            ball_id: 1,
            position: DVec3::ZERO,
            reply: oneshot::channel().0,
        },
        SystemCommand::SetBallTypeId {
            ball_id: 1,
            type_id: 79_586,
            reply: oneshot::channel().0,
        },
        SystemCommand::SetCombatStateHpBounds {
            ball_id: 1,
            shield_hp: 100.0,
            max_shield_hp: 200.0,
            armor_hp: 100.0,
            max_armor_hp: 200.0,
            structure_hp: 100.0,
            max_structure_hp: 200.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::ApplyNpcAiStepEffects {
            mechanic_rng: std::sync::Arc::new(crate::rng::MechanicRng::os()),
            target_sigs: HashMap::new(),
            mode_updates: Vec::new(),
            dmg_actions: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::ApplyNpcRemoteRepairs {
            peer_ids: vec![1],
            shield_rep: 10.0,
            armor_rep: 10.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::ExecuteExtendedNpcAttack {
            input: Box::new(super::ExtendedNpcAttackActorInput {
                sde: std::sync::Arc::new(eve_sde::SdeRegistry::default()),
                mechanic_rng: std::sync::Arc::new(crate::rng::MechanicRng::os()),
                npc: crate::system_actor::npc_tactical_state_types::ExtendedNpcEntity {
                    ball_id: 10,
                    type_id: 587,
                    faction_id: 500_010,
                    archetype: "Pirate".to_string(),
                    solar_system_id: 30_000_142,
                    spawn_group_id: 1,
                    target_id: Some(1),
                    aggression_threat: HashMap::new(),
                    threat_table: HashMap::new(),
                    bounty_isk: 1_000.0,
                    optimal_range: 10_000.0,
                    orbit_range: 5_000.0,
                    damage_vector: DamageVector::default(),
                    entropic_cycles: 0,
                    drifter_overshield_hp: 0.0,
                    drifter_doomsday_fired: false,
                    web_speed_factor: 0.0,
                    web_range: 0.0,
                    scram_strength: 0.0,
                    scram_range: 0.0,
                    neut_amount: 0.0,
                    ecm_jammed: false,
                    remote_shield_rep: 0.0,
                    remote_armor_rep: 0.0,
                    remote_rep_range: 0.0,
                    tag_drop_type_id: None,
                    spawn_position: DVec3::ZERO,
                    sleeper_wh_class: 0,
                    custom_cargo_loot: None,
                },
                weapon_rt: crate::system_actor::npc_tactical_state_types::ExtendedNpcWeaponRuntime {
                    npc_type_id: 587,
                    profile: crate::system_actor::npc_tactical_state_types::NpcCombatProfile {
                        bounty_isk: 1_000.0,
                        max_velocity: 300.0,
                        cruise_velocity: 150.0,
                        orbit_range: 5_000.0,
                        engagement_optimal_range: 10_000.0,
                        total_nominal_dps: 10.0,
                        nominal_damage_vector: DamageVector::default(),
                        turret: None,
                        missile: None,
                        is_synthetic_fallback: true,
                    },
                    uses_synthetic_legacy: true,
                    baseline_damage_vector: DamageVector::default(),
                    baseline_optimal_range: 10_000.0,
                    turret_cooldown_s: 0.0,
                    missile_cooldown_s: 0.0,
                },
                target_id: 1,
                target_radius: 40.0,
                dist: 5_000.0,
                target_sig_radii: std::sync::Arc::new(HashMap::new()),
                is_capital_target: false,
                sleeper_sentry_can_fire: false,
                edencom_meta: None,
                destroyed_in_call: std::collections::HashSet::new(),
                target_already_scrammed: false,
            }),
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearNpcScramTargets {
            targets: vec![1],
            reply: oneshot::channel().0,
        },
        SystemCommand::StepExtDeployables {
            sde: std::sync::Arc::new(eve_sde::SdeRegistry::default()),
            db: std::sync::Arc::new(eve_db::WorldRepository::new_empty()),
            mechanic_rng: std::sync::Arc::new(crate::rng::MechanicRng::os()),
            now_unix: 100,
            reply: oneshot::channel().0,
        },
        SystemCommand::ReconnectLiveShipInSpace {
            request: super::ReconnectLiveShipRequest {
                ship_id: 1,
                char_id: 2,
                pre_warp_eligible: true,
                pre_warp_pos_opt: None,
                warp_speed: 3.0,
                keep_client_warp: false,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::SpawnReconnectedShipInSpace {
            request: Box::new(super::SpawnReconnectedShipRequest {
                ball: ball.clone(),
                combat_state: CombatState::default(),
                slim_meta: SlimItemMeta::default(),
                char_id: 2,
                pre_warp_eligible: true,
                pre_warp_pos_opt: None,
                effective_warp_speed: 3.0,
                resume_client_warp: false,
            }),
            reply: oneshot::channel().0,
        },
        SystemCommand::StartDisconnectedEmergencyWarp {
            ball_id: 1,
            current_pos: DVec3::ZERO,
            dest: DVec3::X * 1_000_000.0,
            warp_speed_au_s: 3.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::HandoffInSpacePilotObserver {
            from_ball_id: 1,
            to_ball_id: 2,
            ensure_add_to_ball: true,
            reply: oneshot::channel().0,
        },
        SystemCommand::UpdateBallDbuffs {
            ball_id: 1,
            dbuffs: vec![(10, 15.0, 100)],
            reply: oneshot::channel().0,
        },
        SystemCommand::EmitLogiSoakStopFx {
            npc_ids: vec![2],
            target_ship_id: 1,
            mod_type_ids: [3_596, 11_357],
            fx_duration_ms: 2_000.0,
            active_parity: 0,
            reply: oneshot::channel().0,
        },
        SystemCommand::StepDeadwarps {
            input: Box::new(super::StepDeadwarpsActorInput {
                to_delay: Vec::new(),
                launch_returns: vec![(1, 1, 90_001, DVec3::X, DVec3::ZERO, 3.0)],
                to_remove: Vec::new(),
            }),
            reply: oneshot::channel().0,
        },
        SystemCommand::StepLogiSoakCycle {
            input: Box::new(super::LogiSoakCycleActorInput {
                expected_soak_id: 1,
                eligible_npcs: vec![2],
                live_ids: vec![2],
                target_ship_id: 1,
                orbit_range_m: 12_000.0,
                shield_total: 100.0,
                armor_total: 100.0,
                mod_type_ids: [3_596, 11_357],
                fx_duration_ms: 2_000.0,
                fx_parity: 0,
                wire_dbuffs: vec![],
                cycle_tick: 1,
                cycle_unix: 1,
            }),
            reply: oneshot::channel().0,
        },
        SystemCommand::UpsertDroneMiner {
            state: crate::system_actor::DroneMiningState {
                drone_id: 1,
                asteroid_id: 2,
                ship_id: 3,
                owner_char_id: 4,
                solar_system_id: 30_000_142,
                yield_units: 10,
                duration_secs: 60,
                next_cycle_unix: 100,
                waste_prob: 0.0,
                ore_type_id: 1230,
                destination_flag: eve_db::InventoryFlag::Cargo,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::RescheduleDroneMiner {
            drone_id: 1,
            now_unix: 100,
            reply: oneshot::channel().0,
        },
        SystemCommand::SetDroneNextReadyUnix {
            drone_id: 1,
            next_ready_unix: 200,
            require_ball_in_space: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearDroneRuntime {
            drone_ids: None,
            clear_miners: true,
            clear_timers: true,
            reply: oneshot::channel().0,
        },
        SystemCommand::CancelShipNaniteRepairs {
            ship_id: 1,
            refund_paste: true,
        },
        SystemCommand::FlushFighterCheckpoint { reply: oneshot::channel().0 },
        SystemCommand::LoadOrUnloadFighterTube { op: crate::system_actor::FighterTubeOp::Unload { ship_id: 1, tube_index: 0 }, reply: oneshot::channel().0 },
        SystemCommand::FighterLaunchOp { op: crate::system_actor::FighterLaunchActorOp::CommitSpawned { res_ids: vec![], spawns: vec![] }, reply: oneshot::channel().0 },
        SystemCommand::FighterRecallOp { op: crate::system_actor::FighterRecallActorOp::CommitToTube { ship_id: 1, tube_index: 0, item_id: 2, type_id: 23_057, ball_id: 3, rearm_until_unix: 100 }, reply: oneshot::channel().0 },
        SystemCommand::ApplyDamageToFighterSquadron { fighter_ball_id: 1, raw_damage: 100.0, sde: std::sync::Arc::new(eve_sde::SdeRegistry::default()), reply: oneshot::channel().0 },
        SystemCommand::AbandonOwnedFighters { char_id: 1, ship_id: 2, filter_ids: None, db_in_sys_items: std::collections::HashSet::new(), clear_tubes: false, only_matching_sys_items: false, reply: oneshot::channel().0 },
        SystemCommand::ClaimOrRestoreAbandonedFighterForScoop { op: crate::system_actor::FighterScoopActorOp::Claim { target_fighter_id: 1 }, reply: oneshot::channel().0 },
        SystemCommand::MutateFighterAbilityState { op: crate::system_actor::FighterAbilityActorOp::RestoreMovementCooldown { fighter_ball_id: 1, slot_idx: 0, prev_cooldown: None }, reply: oneshot::channel().0 },
        SystemCommand::CleanupDestroyedFighter { ball_id: 1, reply: oneshot::channel().0 },
        SystemCommand::ExtractShipFighterTubes { ship_id: 1, reply: oneshot::channel().0 },
        SystemCommand::InsertShipFighterTubes { ship_id: 1, transfer: crate::system_actor::ShipFighterTubeTransfer::default(), reply: oneshot::channel().0 },
        SystemCommand::SeedAbandonedFighters { squadrons: Vec::new(), reply: oneshot::channel().0 },
        SystemCommand::ReloadFighterStateClean { state: crate::system_actor::SystemFighterState::default(), reply: oneshot::channel().0 },
        SystemCommand::MergeFighterState { state: crate::system_actor::SystemFighterState::default(), mark_dirty: false, clear_hydration: true, reply: oneshot::channel().0 },
        SystemCommand::TestHelperFighterOp { op: crate::system_actor::FighterTestHelperOp::ClearAllActive, reply: oneshot::channel().0 },
        SystemCommand::UpsertActiveDrones {
            drones: Vec::new(),
            only_if_absent: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::ReserveDroneLaunches {
            req: crate::system_actor::ReserveDroneLaunchesReq {
                ship_id: 1,
                max_drones_allowed: 5,
                max_bandwidth: 25.0,
                partial_ok: false,
                drones: Vec::new(),
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::FinalizeDroneLaunches {
            mappings: Vec::new(),
            rollback_res_ids: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::ReconnectDrones {
            req: crate::system_actor::ReconnectDronesReq {
                char_id: 1,
                ship_id: 2,
                max_drones_allowed: 1,
                max_bandwidth: 5.0,
                target_ids: Vec::new(),
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::MutateActiveDrones {
            op: Box::new(|_, _, _| false),
            reply: oneshot::channel().0,
        },
        SystemCommand::MutateActiveDronesWithClaims {
            op: Box::new(|_, _, _, _| false),
            reply: oneshot::channel().0,
        },
        SystemCommand::ScoopDroneClaimOp {
            ball_id: 1,
            action: crate::system_actor::DroneScoopClaimAction::ReleaseClaim,
            reply: oneshot::channel().0,
        },
        SystemCommand::HydrateActiveDronesFromSqlite {
            drones: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::SnapshotDirtyActiveDrones {
            reply: oneshot::channel().0,
        },
        SystemCommand::CommitActiveDronesFlushed {
            seq: 0,
            reply: oneshot::channel().0,
        },
        SystemCommand::UpsertProjectedEwar {
            source_ship_id: 1,
            target_ship_id: 2,
            effect: eve_dogma::ProjectedEwarEffect {
                source_module_id: 10,
                source_module_type_id: 526,
                charge_type_id: None,
                distance: 1_000.0,
                overloaded: false,
                effective_module: eve_dogma::DogmaItemState {
                    item_id: 10,
                    type_id: 526,
                    group_id: None,
                    category_id: None,
                    base_attributes: HashMap::new(),
                    modifiers: Vec::new(),
                    skill_levels: HashMap::new(),
                },
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::RecordProjectedEwarSource {
            source_module_id: 10,
            source_ship_id: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveProjectedEwarByModule {
            source_ship_id: 1,
            source_module_id: 10,
            allow_db_source_fallback: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearProjectedEwarForTarget {
            target_ship_id: 2,
            reply: oneshot::channel().0,
        },
        SystemCommand::RecordActiveEwarStart {
            source_ship_id: 1,
            module_id: 10,
            target_ship_id: 2,
            jamming_type: "webify",
            reply: oneshot::channel().0,
        },
        SystemCommand::ReplaceActiveEwarStarts {
            source_ship_id: 1,
            module_id: 10,
            targets: vec![(2, "webify")],
            reply: oneshot::channel().0,
        },
        SystemCommand::FlushModuleEwar {
            source_ship_id: 1,
            source_module_id: 10,
            allow_db_source_fallback: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearEwarState {
            reply: oneshot::channel().0,
        },
        SystemCommand::UpsertRemoteAssistance {
            target_ship_id: 2,
            entry: crate::system_actor::ProjectedRemoteAssistance {
                source_ship_id: 1,
                module_id: 10,
                module_type_id: 1964,
                max_target_range_bonus_pct: 25.0,
                scan_resolution_bonus_pct: 30.0,
                sensor_strength_bonus_pct: 0.0,
                optimal_range_bonus_pct: 0.0,
                falloff_bonus_pct: 0.0,
                tracking_speed_bonus_pct: 0.0,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveRemoteAssistanceByModule {
            source_ship_id: 1,
            source_module_id: 10,
            reply: oneshot::channel().0,
        },
        SystemCommand::SetRemoteAssistanceForTarget {
            target_ship_id: 2,
            entries: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::TryAcquireInFlightSuperweapon {
            ship_id: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::ReleaseInFlightSuperweapon {
            ship_id: 1,
            token: 1,
            reply: None,
        },
        SystemCommand::RecordModuleCooldown {
            ship_id: 1,
            module_id: 10,
            module_type_id: 526,
            now_unix_f64: 100.0,
            delay_s: 15.0,
            tidi_factor: 1.0,
            has_tidi_history: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::SeedModuleCooldownEntry {
            key: (1, 10, 526),
            entry: crate::system_actor::ModuleCooldownEntry {
                recorded_unix_f64: 100.0,
                delay_s: 15.0,
                solar_system_id: Some(30_000_142),
                recorded_sys_sim_s: 0.0,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveModuleCooldown {
            key: (1, 10, 526),
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearShipModuleCooldowns {
            ship_id: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearAllModuleCooldowns {
            reply: oneshot::channel().0,
        },
        SystemCommand::ReplaceModuleCooldowns {
            cooldowns: HashMap::new(),
            expected_gate_token: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::PruneExpiredModuleCooldowns {
            now_unix_f64: 1.0,
            tidi_factor: 1.0,
            has_tidi_history: false,
            force_persist: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::SnapshotModuleCooldownCheckpoint {
            only_if_dirty: true,
            reply: oneshot::channel().0,
        },
        SystemCommand::RecordModuleReloadSimDeadlines {
            module_ids: vec![10],
            sim_start_s: 1.0,
            sim_deadline_s: 6.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearModuleReloadSimDeadline {
            module_id: 10,
            reply: oneshot::channel().0,
        },
        SystemCommand::ApplyLoadingCooldownTransitions {
            tidi_factor: 1.0,
            has_tidi_history: false,
            transitions: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::ApplyPersistedCooldownCommit {
            commit: crate::system_actor::module_cooldowns::PersistedCooldownCommit {
                epoch: 1,
                seq: 1,
                boot_db_pending_merge: false,
                merged_from_db: HashMap::new(),
            },
            reply: None,
        },
        SystemCommand::HydrateWeaponEffects {
            spools: Vec::new(),
            missiles: Vec::new(),
            breachers: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::UpsertEntropicSpoolActivation {
            spool: crate::system_actor::EntropicSpoolState {
                target_id: 2,
                solar_system_id: 30_000_142,
                attacker_char_id: 1,
                attacker_ship_id: 10,
                module_id: 11,
                module_type_id: 47_240,
                charge_item_id: None,
                base_damage: DamageVector::default(),
                cap_need: 10.0,
                duration_s: 3.0,
                cycles: 0,
                elapsed_in_cycle: 0.0,
                per_cycle_bonus: 0.1,
                max_bonus: 1.5,
                current_multiplier: 1.0,
            },
            is_active_in_db: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::AdvanceEntropicSpoolCycle {
            ship_id: 1,
            module_id: 2,
            reply: oneshot::channel().0,
        },
        SystemCommand::UpdateEntropicSpool {
            spool: crate::system_actor::EntropicSpoolState {
                target_id: 2,
                solar_system_id: 30_000_142,
                attacker_char_id: 1,
                attacker_ship_id: 10,
                module_id: 11,
                module_type_id: 47_240,
                charge_item_id: None,
                base_damage: DamageVector::default(),
                cap_need: 10.0,
                duration_s: 3.0,
                cycles: 1,
                elapsed_in_cycle: 0.5,
                per_cycle_bonus: 0.1,
                max_bonus: 1.5,
                current_multiplier: 1.1,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveEntropicSpool {
            ship_id: 1,
            module_id: 2,
            reply: oneshot::channel().0,
        },
        SystemCommand::CollectAndClearEntropicSpoolsForShip {
            ship_id: 1,
            target_id_opt: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::UpsertInFlightMissile {
            missile: crate::system_actor::InFlightMissileState {
                missile_ball_id: 1,
                solar_system_id: 30_000_142,
                attacker_char_id: 1,
                attacker_ship_id: 2,
                launcher_module_id: 3,
                launcher_type_id: 2410,
                missile_type_id: 209,
                target_ball_id: 4,
                max_velocity: 1000.0,
                flight_time_s: 5.0,
                remaining_flight_s: 4.0,
                hp: 50.0,
                max_hp: 50.0,
                base_damage: DamageVector::default(),
                explosion_radius: 40.0,
                explosion_velocity: 150.0,
                drf: 0.6,
                is_fof: false,
                is_breacher_pod: false,
                breacher_dot_duration_s: 0.0,
                breacher_flat_cap: 0.0,
                breacher_pct_cap: 0.0,
                destroyed: false,
                expired: false,
                impacted: false,
                applied_damage: 0.0,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveInFlightMissile {
            missile_ball_id: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::DamageInFlightMissile {
            missile_ball_id: 1,
            damage: 25.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::InterceptInFlightMissile {
            target_missile_id_opt: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::UpsertActiveBreacherDot {
            dot: crate::system_actor::ActiveBreacherDot {
                target_ball_id: 1,
                solar_system_id: 30_000_142,
                source_char_id: 2,
                source_ship_id: 3,
                weapon_type_id: 4,
                charge_type_id: 5,
                flat_cap_dps: 100.0,
                pct_cap_fraction: 0.01,
                remaining_s: 10.0,
                tick_damage: 10.0,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveActiveBreacherDot {
            target_ball_id: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::FlushWeaponEffectsCheckpoint {
            reply: oneshot::channel().0,
        },
        SystemCommand::ShutdownActor {
            reply: oneshot::channel().0,
        },
        SystemCommand::RefreshStargateActivationStates {
            lazy_enabled: false,
            loaded_systems: std::collections::HashSet::new(),
            reply: None,
        },
        SystemCommand::ActivateStargateTransitionForDest {
            dest_sys_id: 30_000_142,
            now_ms: 0,
            reply: None,
        },
        SystemCommand::ActivateStargateTransition {
            gate_id: 1,
            transition_ms: 1000,
            now_ms_opt: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::SetStargateActivationState {
            gate_id: 1,
            activation_state: 1,
            transition_remaining_ms: 0,
            activation_transition_at_ms: 0,
            reply: oneshot::channel().0,
        },
        SystemCommand::SettleStargateActivationStates {
            now_ms: 0,
            reply: oneshot::channel().0,
        },
        SystemCommand::MutateExternalActiveModule {
            op: crate::system_actor::ExternalActiveModuleOp::ClearAll,
            reply: oneshot::channel().0,
        },
        SystemCommand::RepairCombatStateSync {
            ball_id: 1,
            hull_heal: 0.0,
            armor_heal: 0.0,
            shield_heal: 0.0,
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::SetBallPositionSync {
            ball_id: 1,
            position: DVec3::ZERO,
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::StopBall {
            ball_id: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveBallSync {
            ball_id: 1,
            emit_destruction_fx: false,
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::CancelShipNaniteRepairsSync {
            ship_id: 1,
            refund_paste: false,
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::CancelNaniteRepairsForShip {
            ship_id: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::TrySpawnAsteroid {
            asteroid: super::AsteroidState {
                asteroid_id: 1,
                belt_id: 2,
                type_id: 1230,
                initial_units: 10,
                remaining_units: 10,
                unit_volume: 0.1,
                depleted: false,
                respawn_at_tick: None,
            },
            ball: ball.clone(),
            reply: oneshot::channel().0,
        },
        SystemCommand::SyncAsteroidQuantity {
            asteroid_id: 1,
            remaining_units: 0,
            due_unix_on_belt_empty: 100,
            reply: oneshot::channel().0,
        },
        SystemCommand::TrySpawnBallWithMeta {
            ball: ball.clone(),
            combat_state: CombatState::default(),
            slim_meta: SlimItemMeta::default(),
            reply: oneshot::channel().0,
        },
        SystemCommand::MarkBallNonFree {
            ball_id: 1,
            is_free: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::TrackModuleReloadSimSync {
            module_id: 1,
            ship_id: 1,
            remaining_sim_s: 0.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::TryHandoffInSpaceObserver {
            old_ball_id: 1,
            new_ball_id: 2,
            added_ball_ids: vec![],
            reply: oneshot::channel().0,
        },
        SystemCommand::TrySpawnBallWithCombat {
            ball,
            combat_state: CombatState::default(),
            reply: oneshot::channel().0,
        },
        SystemCommand::UpdateCombatState {
            ball_id: 1,
            recompute_attrs: false,
            mutator: Box::new(|_| {}),
            reply: oneshot::channel().0,
        },
        SystemCommand::ApplyDirectCombatDamage {
            ball_id: 1,
            damage: 10.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::SyncShipBallparkStats {
            ball_id: 1,
            fresh: Box::new(CombatState::default()),
            reply: oneshot::channel().0,
        },
        SystemCommand::RespawnDepletedBeltsOnDowntime {
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::TryStepManual {
            dt: 1.0,
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::TakePendingCycleActions {
            reply: oneshot::channel().0,
        },
        SystemCommand::MutateWarpState {
            op: crate::system_actor::WarpStateMutOp::ClearAllForTest,
            reply: oneshot::channel().0,
        },
        SystemCommand::FinishWarpForDock {
            ball_id: 1,
            landing_pos: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::FlushDirtyConditionCheckpointSync {
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::StepFullTick {
            dt: 1.0,
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::TryRemoveModuleCycle {
            ship_id: 1,
            module_id: 2,
            wait_for_post_unlock: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::GetInterdictionLauncherLastFire {
            module_id: 2,
            reply: oneshot::channel().0,
        },
        SystemCommand::RecordInterdictionProbeLaunch {
            module_id: 2,
            stamp: crate::system_actor::actor_state_types::LauncherFireStamp {
                fired_unix: 10,
                fired_tick: 1,
                fired_sim_s: 1.0,
            },
            probe: crate::system_actor::actor_state_types::ActiveInterdictionProbe {
                probe_id: 3,
                probe_type_id: 22_778,
                solar_system_id: 30_000_142,
                remaining_s: 60.0,
                is_wubble: false,
            },
            pending_wubble: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearTacticalRuntime {
            reply: oneshot::channel().0,
        },
        SystemCommand::AdvanceSimElapsedSecs {
            sim_s: 1.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::InsertActiveWubbleDebuff {
            ship_id: 1,
            debuff: crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff {
                remaining_s: 5.0,
                velocity_multiplier: 0.7,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::TryInsertMiningCycle {
            cycle: crate::system_actor::actor_state_types::ActiveMiningCycle {
                char_id: 1,
                ship_id: 2,
                module_id: 3,
                target_id: 4,
                solar_system_id: 30_000_142,
                kind: crate::system_actor::actor_state_types::MiningKind::Asteroid,
                effect_name: "miningLaser".into(),
                cycle_start_ms: 0,
                duration_ms: 60_000,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::UpsertMiningCycle {
            cycle: crate::system_actor::actor_state_types::ActiveMiningCycle {
                char_id: 1,
                ship_id: 2,
                module_id: 3,
                target_id: 4,
                solar_system_id: 30_000_142,
                kind: crate::system_actor::actor_state_types::MiningKind::Asteroid,
                effect_name: "miningLaser".into(),
                cycle_start_ms: 0,
                duration_ms: 60_000,
            },
            only_if_present: true,
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveMiningCycle {
            module_id: 3,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearMiningCycles {
            reply: oneshot::channel().0,
        },
        SystemCommand::MutateScannerProbes {
            op: ScannerProbeMutOp::new(|_| {}),
            reply: oneshot::channel().0,
        },
        SystemCommand::PushProbeScanContext {
            char_id: 1,
            scan_ctx: crate::system_actor::actor_state_types::ActiveProbeScanContext {
                probe_ids: Vec::new(),
                sys_id: 30_000_142,
                ship_id: 1,
                system_epoch: 1,
                online_session_id: None,
                rpc_session_id: 1,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::TakeMatchingProbeScanContext {
            char_id: 1,
            probe_ids: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::PruneProbeIdsFromScanContexts {
            char_id: 1,
            removed_ids: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::ReconcileProbeScanContexts {
            char_id: 1,
            session_id: 1,
            clear_overlapping_ids: None,
            live_probe_ids: HashSet::new(),
            cur_state: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::ClearProbeScanContexts {
            reply: oneshot::channel().0,
        },
        SystemCommand::PushMoonProbe {
            probe: crate::router::ActiveMoonSurveyProbe {
                probe_id: 1,
                probe_type_id: 17938,
                owner_char_id: 1,
                solar_system_id: 30_000_142,
                hit_moon_id: None,
                arrival_unix_secs: 1,
            },
            reply: oneshot::channel().0,
        },
        SystemCommand::DrainArrivedMoonProbes {
            now_unix: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::ReplaceMoonProbes {
            probes: Vec::new(),
            epoch: 0,
            recover_on_late_shutdown: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::ReplaceScannerProbes {
            probes: std::collections::HashMap::new(),
            epoch: 0,
            recover_on_late_shutdown: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::NpcSpawnsPlanBeltRats {
            now_unix: 1,
            skip_if_hibernated_no_due_timer: false,
            drifter_alive: false,
            rt_until_opt: None,
            cs_alive: false,
            mordu_alive: false,
            officer_alive: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::NpcSpawnsCommitEntities {
            entities: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::NpcSpawnsPlanAiStep {
            npc_ids: HashSet::new(),
            ball_kinematics: HashMap::new(),
            player_targets: Vec::new(),
            current_tick: 1,
            dt: 1.0,
            reply: oneshot::channel().0,
        },
        SystemCommand::NpcSpawnsApplyAiCleanup {
            to_remove: Vec::new(),
            destroyed_target_ids: Vec::new(),
            now_unix: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::NpcSpawnsRemoveAndCooldown {
            npc_ball_id: 1,
            now_unix: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::NpcSpawnsRemoveWithGroupRespawn {
            npc_ball_id: 1,
            respawn_at: 1,
            reply: oneshot::channel().0,
        },
        SystemCommand::NpcSpawnsRemoveEntities {
            entity_ids: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::ApplySentryGunAggressionStep {
            solar_system_id: 30_000_142,
            offender_char_id: 1,
            offender_ship_id: 2,
            sentry_origin: DVec3::ZERO,
            max_range_m: 500_000.0,
            new_sec_loss_act: true,
            volley_damage: eve_destiny::DamageVector::new(10.0, 0.0, 0.0, 0.0),
            reply: oneshot::channel().0,
        },
        SystemCommand::DeactivateSentryGunAggression {
            ship_ids: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::SetGmLogiSoak {
            state: Box::new(crate::system_actor::actor_state_types::GmLogiSoakState {
                soak_id: 0,
                solar_system_id: 30_000_142,
                target_char_id: 1,
                target_ship_id: 2,
                npc_type_id: 29_768,
                npc_ids: Vec::new(),
                seed: 1,
                cycle_count: 0,
                cycle_interval_ticks: 2,
                last_cycle_tick: 0,
                started_unix: 1,
                last_cycle_unix: 0,
                total_shield_repaired: 0.0,
                total_armor_repaired: 0.0,
            }),
            reply: oneshot::channel().0,
        },
        SystemCommand::TakeGmLogiSoak {
            expected_soak_id: None,
            reply: oneshot::channel().0,
        },
        SystemCommand::UpdateGmLogiSoakNpcIds {
            expected_soak_id: 1,
            npc_ids: Vec::new(),
            reply: oneshot::channel().0,
        },
        SystemCommand::InsertGmDeadwarp {
            ship_id: 2,
            state: Box::new(crate::system_actor::actor_state_types::GmDeadwarpState {
                deadwarp_id: 0,
                char_id: 1,
                solar_system_id: 30_000_142,
                ship_id: 2,
                origin_pos: [0.0; 3],
                anchor_pos: [100.0, 0.0, 0.0],
                warp_speed_au_s: 3.0,
                phase: crate::system_actor::actor_state_types::DeadwarpPhase::Outbound,
                started_unix: 1,
                reached_anchor_unix: None,
            }),
            reply: oneshot::channel().0,
        },
        SystemCommand::RemoveGmDeadwarp {
            ship_id: 2,
            char_id: Some(1),
            reply: oneshot::channel().0,
        },
        SystemCommand::MutateNpcRuntime {
            op: NpcRuntimeMutOp::new(|_| {}),
            reply: oneshot::channel().0,
        },
        SystemCommand::ReplaceNpcRuntime {
            state: std::sync::Arc::default(),
            epoch: 0,
            recover_on_late_shutdown: false,
            reply: oneshot::channel().0,
        },
        SystemCommand::SpawnStaticBallWithMeta {
            ball: Ball {
                id: 99,
                type_id: 2977,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 0.0,
                mass: 1.0e10,
                radius: 100.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            },
            slim_meta: SlimItemMeta::default(),
            reply: oneshot::channel().0,
        },
        #[cfg(any(test, feature = "testkit"))]
        SystemCommand::TestAccess {
            op: TestAccessOp::new(|_, _| {}),
            mutated: false,
            reply: oneshot::channel().0,
        },
    ];
    let tags: Vec<&'static str> = cmds.into_iter().map(tag_of).collect();
    if cfg!(any(test, feature = "testkit")) {
        assert_eq!(tags.len(), 231);
    } else {
        assert_eq!(tags.len(), 230);
    }
    assert_eq!(tags[0], "SpawnBall");
    assert_eq!(tags[69], "FlushPeerObserverUpdates");
    assert_eq!(tags[70], "FlushConditionCheckpoint");
    assert_eq!(tags[71], "RepairCombatState");
    assert_eq!(tags[72], "CurrentTick");
    assert_eq!(tags[73], "RestoreBallIfAbsent");
    assert_eq!(tags[74], "SpawnBallWithMetaTagged");
    assert_eq!(tags[75], "RemoveBallIfToken");
    assert_eq!(tags[76], "GetSetStateWithSeq");
    assert_eq!(tags[77], "AddTargetLockBreakingProtection");
    assert_eq!(tags[78], "SetSpeedFractionBreakingProtection");
    assert_eq!(tags[79], "ConvertBallToRigidAt");
    assert_eq!(tags[89], "StartDisconnectedEmergencyWarp");
    assert_eq!(tags[90], "HandoffInSpacePilotObserver");
    assert_eq!(tags[91], "UpdateBallDbuffs");
    assert_eq!(tags[92], "EmitLogiSoakStopFx");
    assert_eq!(tags[93], "StepDeadwarps");
    assert_eq!(tags[94], "StepLogiSoakCycle");
    assert_eq!(tags[95], "UpsertDroneMiner");
    assert_eq!(tags[96], "RescheduleDroneMiner");
    assert_eq!(tags[97], "SetDroneNextReadyUnix");
    assert_eq!(tags[98], "ClearDroneRuntime");
    assert_eq!(tags[99], "CancelShipNaniteRepairs");
    assert_eq!(tags[100], "FlushFighterCheckpoint");
    assert_eq!(tags[111], "SeedAbandonedFighters");
    assert_eq!(tags[112], "ReloadFighterStateClean");
    assert_eq!(tags[113], "MergeFighterState");
    assert_eq!(tags[114], "TestHelperFighterOp");
    assert_eq!(tags[115], "UpsertActiveDrones");
    assert_eq!(tags[116], "ReserveDroneLaunches");
    assert_eq!(tags[117], "FinalizeDroneLaunches");
    assert_eq!(tags[118], "ReconnectDrones");
    assert_eq!(tags[119], "MutateActiveDrones");
    assert_eq!(tags[120], "MutateActiveDronesWithClaims");
    assert_eq!(tags[121], "ScoopDroneClaimOp");
    assert_eq!(tags[122], "HydrateActiveDronesFromSqlite");
    assert_eq!(tags[123], "SnapshotDirtyActiveDrones");
    assert_eq!(tags[124], "CommitActiveDronesFlushed");
    assert_eq!(tags[125], "UpsertProjectedEwar");
    assert_eq!(tags[133], "UpsertRemoteAssistance");
    assert_eq!(tags[134], "RemoveRemoteAssistanceByModule");
    assert_eq!(tags[135], "SetRemoteAssistanceForTarget");
    assert_eq!(tags[136], "TryAcquireInFlightSuperweapon");
    assert_eq!(tags[137], "ReleaseInFlightSuperweapon");
    assert_eq!(tags[147], "ClearModuleReloadSimDeadline");
    assert_eq!(tags[148], "ApplyLoadingCooldownTransitions");
    assert_eq!(tags[149], "ApplyPersistedCooldownCommit");
    assert_eq!(tags[150], "HydrateWeaponEffects");
    assert_eq!(tags[162], "FlushWeaponEffectsCheckpoint");
    assert_eq!(tags[163], "ShutdownActor");
    assert_eq!(tags[164], "RefreshStargateActivationStates");
    assert_eq!(tags[192], "StepFullTick");
    assert_eq!(tags[193], "TryRemoveModuleCycle");
    assert_eq!(tags[194], "GetInterdictionLauncherLastFire");
    assert_eq!(tags[195], "RecordInterdictionProbeLaunch");
    assert_eq!(tags[196], "ClearTacticalRuntime");
    assert_eq!(tags[197], "AdvanceSimElapsedSecs");
    assert_eq!(tags[198], "InsertActiveWubbleDebuff");
    assert_eq!(tags[199], "TryInsertMiningCycle");
    assert_eq!(tags[200], "UpsertMiningCycle");
    assert_eq!(tags[201], "RemoveMiningCycle");
    assert_eq!(tags[202], "ClearMiningCycles");
    assert_eq!(tags[203], "MutateScannerProbes");
    assert_eq!(tags[204], "PushProbeScanContext");
    assert_eq!(tags[205], "TakeMatchingProbeScanContext");
    assert_eq!(tags[206], "PruneProbeIdsFromScanContexts");
    assert_eq!(tags[207], "ReconcileProbeScanContexts");
    assert_eq!(tags[208], "ClearProbeScanContexts");
    assert_eq!(tags[209], "PushMoonProbe");
    assert_eq!(tags[210], "DrainArrivedMoonProbes");
    assert_eq!(tags[211], "ReplaceMoonProbes");
    assert_eq!(tags[212], "ReplaceScannerProbes");
    assert_eq!(tags[213], "NpcSpawnsPlanBeltRats");
    assert_eq!(tags[214], "NpcSpawnsCommitEntities");
    assert_eq!(tags[215], "NpcSpawnsPlanAiStep");
    assert_eq!(tags[216], "NpcSpawnsApplyAiCleanup");
    assert_eq!(tags[217], "NpcSpawnsRemoveAndCooldown");
    assert_eq!(tags[218], "NpcSpawnsRemoveWithGroupRespawn");
    assert_eq!(tags[219], "NpcSpawnsRemoveEntities");
    assert_eq!(tags[220], "ApplySentryGunAggressionStep");
    assert_eq!(tags[221], "DeactivateSentryGunAggression");
    assert_eq!(tags[222], "SetGmLogiSoak");
    assert_eq!(tags[223], "TakeGmLogiSoak");
    assert_eq!(tags[224], "UpdateGmLogiSoakNpcIds");
    assert_eq!(tags[225], "InsertGmDeadwarp");
    assert_eq!(tags[226], "RemoveGmDeadwarp");
    assert_eq!(tags[227], "MutateNpcRuntime");
    assert_eq!(tags[228], "ReplaceNpcRuntime");
    assert_eq!(tags[229], "SpawnStaticBallWithMeta");
    #[cfg(any(test, feature = "testkit"))]
    assert_eq!(tags[230], "TestAccess");
}

#[test]
fn system_command_may_mutate_system_view_classifies_reads_vs_writes() {
    use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
    #[cfg(any(test, feature = "testkit"))]
    {
        assert!(!SystemCommand::TestAccess {
            op: TestAccessOp::new(|_, _| {}),
            mutated: false,
            reply: oneshot::channel().0,
        }
        .may_mutate_system_view());
        assert!(SystemCommand::TestAccess {
            op: TestAccessOp::new(|_, _| {}),
            mutated: true,
            reply: oneshot::channel().0,
        }
        .may_mutate_system_view());
    }
    assert!(!SystemCommand::GetBallSnapshot {
        ball_id: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::GetCombatState {
        ball_id: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::DrainObserverUpdates {
        observer_ball_id: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::GetProtectionSnapshot {
        ball_id: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::FlushFighterCheckpoint {
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::GetInterdictionLauncherLastFire {
        module_id: 2,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::RecordInterdictionProbeLaunch {
        module_id: 2,
        stamp: crate::system_actor::actor_state_types::LauncherFireStamp {
            fired_unix: 10,
            fired_tick: 1,
            fired_sim_s: 1.0,
        },
        probe: crate::system_actor::actor_state_types::ActiveInterdictionProbe {
            probe_id: 3,
            probe_type_id: 22_778,
            solar_system_id: 30_000_142,
            remaining_s: 60.0,
            is_wubble: false,
        },
        pending_wubble: None,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ClearTacticalRuntime {
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::AdvanceSimElapsedSecs {
        sim_s: 1.0,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::InsertActiveWubbleDebuff {
        ship_id: 1,
        debuff: crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff {
            remaining_s: 5.0,
            velocity_multiplier: 0.7,
        },
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::TryInsertMiningCycle {
        cycle: crate::system_actor::actor_state_types::ActiveMiningCycle {
            char_id: 1,
            ship_id: 2,
            module_id: 3,
            target_id: 4,
            solar_system_id: 30_000_142,
            kind: crate::system_actor::actor_state_types::MiningKind::Asteroid,
            effect_name: "miningLaser".into(),
            cycle_start_ms: 0,
            duration_ms: 60_000,
        },
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::UpsertMiningCycle {
        cycle: crate::system_actor::actor_state_types::ActiveMiningCycle {
            char_id: 1,
            ship_id: 2,
            module_id: 3,
            target_id: 4,
            solar_system_id: 30_000_142,
            kind: crate::system_actor::actor_state_types::MiningKind::Asteroid,
            effect_name: "miningLaser".into(),
            cycle_start_ms: 0,
            duration_ms: 60_000,
        },
        only_if_present: true,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::RemoveMiningCycle {
        module_id: 3,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ClearMiningCycles {
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::MutateScannerProbes {
        op: ScannerProbeMutOp::new(|_| {}),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::PushProbeScanContext {
        char_id: 1,
        scan_ctx: crate::system_actor::actor_state_types::ActiveProbeScanContext {
            probe_ids: Vec::new(),
            sys_id: 30_000_142,
            ship_id: 1,
            system_epoch: 1,
            online_session_id: None,
            rpc_session_id: 1,
        },
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::TakeMatchingProbeScanContext {
        char_id: 1,
        probe_ids: Vec::new(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::PruneProbeIdsFromScanContexts {
        char_id: 1,
        removed_ids: Vec::new(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ReconcileProbeScanContexts {
        char_id: 1,
        session_id: 1,
        clear_overlapping_ids: None,
        live_probe_ids: HashSet::new(),
        cur_state: None,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ClearProbeScanContexts {
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::PushMoonProbe {
        probe: crate::router::ActiveMoonSurveyProbe {
            probe_id: 1,
            probe_type_id: 17938,
            owner_char_id: 1,
            solar_system_id: 30_000_142,
            hit_moon_id: None,
            arrival_unix_secs: 1,
        },
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::DrainArrivedMoonProbes {
        now_unix: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ReplaceMoonProbes {
        probes: Vec::new(),
        epoch: 0,
        recover_on_late_shutdown: false,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ReplaceScannerProbes {
        probes: std::collections::HashMap::new(),
        epoch: 0,
        recover_on_late_shutdown: false,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::NpcSpawnsPlanBeltRats {
        now_unix: 1,
        skip_if_hibernated_no_due_timer: false,
        drifter_alive: false,
        rt_until_opt: None,
        cs_alive: false,
        mordu_alive: false,
        officer_alive: false,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::NpcSpawnsCommitEntities {
        entities: Vec::new(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::NpcSpawnsPlanAiStep {
        npc_ids: HashSet::new(),
        ball_kinematics: std::collections::HashMap::new(),
        player_targets: Vec::new(),
        current_tick: 1,
        dt: 1.0,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::NpcSpawnsApplyAiCleanup {
        to_remove: Vec::new(),
        destroyed_target_ids: Vec::new(),
        now_unix: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::NpcSpawnsRemoveAndCooldown {
        npc_ball_id: 1,
        now_unix: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::NpcSpawnsRemoveWithGroupRespawn {
        npc_ball_id: 1,
        respawn_at: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::NpcSpawnsRemoveEntities {
        entity_ids: Vec::new(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ApplySentryGunAggressionStep {
        solar_system_id: 30_000_142,
        offender_char_id: 1,
        offender_ship_id: 2,
        sentry_origin: DVec3::ZERO,
        max_range_m: 500_000.0,
        new_sec_loss_act: true,
        volley_damage: eve_destiny::DamageVector::new(10.0, 0.0, 0.0, 0.0),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::DeactivateSentryGunAggression {
        ship_ids: None,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::SetGmLogiSoak {
        state: Box::new(crate::system_actor::actor_state_types::GmLogiSoakState {
            soak_id: 0,
            solar_system_id: 30_000_142,
            target_char_id: 1,
            target_ship_id: 2,
            npc_type_id: 29_768,
            npc_ids: Vec::new(),
            seed: 1,
            cycle_count: 0,
            cycle_interval_ticks: 2,
            last_cycle_tick: 0,
            started_unix: 1,
            last_cycle_unix: 0,
            total_shield_repaired: 0.0,
            total_armor_repaired: 0.0,
        }),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::TakeGmLogiSoak {
        expected_soak_id: None,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::UpdateGmLogiSoakNpcIds {
        expected_soak_id: 1,
        npc_ids: Vec::new(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::InsertGmDeadwarp {
        ship_id: 2,
        state: Box::new(crate::system_actor::actor_state_types::GmDeadwarpState {
            deadwarp_id: 0,
            char_id: 1,
            solar_system_id: 30_000_142,
            ship_id: 2,
            origin_pos: [0.0; 3],
            anchor_pos: [100.0, 0.0, 0.0],
            warp_speed_au_s: 3.0,
            phase: crate::system_actor::actor_state_types::DeadwarpPhase::Outbound,
            started_unix: 1,
            reached_anchor_unix: None,
        }),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::RemoveGmDeadwarp {
        ship_id: 2,
        char_id: Some(1),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::MutateNpcRuntime {
        op: NpcRuntimeMutOp::new(|_| {}),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ReplaceNpcRuntime {
        state: std::sync::Arc::default(),
        epoch: 0,
        recover_on_late_shutdown: false,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::CleanupDestroyedFighter {
        ball_id: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::SetBallPosition {
        ball_id: 1,
        position: DVec3::ZERO,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ConvertBallToRigidAt {
        ball_id: 1,
        position: DVec3::ZERO,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::SetCombatStateHpBounds {
        ball_id: 1,
        shield_hp: 1.0,
        max_shield_hp: 2.0,
        armor_hp: 1.0,
        max_armor_hp: 2.0,
        structure_hp: 1.0,
        max_structure_hp: 2.0,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::SpawnBallWithMeta {
        ball: Ball {
            id: 1,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000.0,
            radius: 10.0,
            speed_fraction: 1.0,
            mode: MovementMode::Stop,
        },
        combat_state: CombatState::default(),
        slim_meta: SlimItemMeta::default(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::SpawnStaticBallWithMeta {
        ball: Ball {
            id: 2,
            type_id: 2977,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 0.0,
            mass: 1.0e10,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        },
        slim_meta: SlimItemMeta::default(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::HandoffInSpacePilotObserver {
        from_ball_id: 1,
        to_ball_id: 2,
        ensure_add_to_ball: false,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::UpdateBallDbuffs {
        ball_id: 1,
        dbuffs: vec![],
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::EmitLogiSoakStopFx {
        npc_ids: vec![],
        target_ship_id: 1,
        mod_type_ids: [0, 0],
        fx_duration_ms: 1_000.0,
        active_parity: 0,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::StepDeadwarps {
        input: Box::new(super::StepDeadwarpsActorInput {
            to_delay: Vec::new(),
            launch_returns: Vec::new(),
            to_remove: Vec::new(),
        }),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::StepLogiSoakCycle {
        input: Box::new(super::LogiSoakCycleActorInput {
            expected_soak_id: 1,
            eligible_npcs: vec![],
            live_ids: vec![],
            target_ship_id: 1,
            orbit_range_m: 12_000.0,
            shield_total: 0.0,
            armor_total: 0.0,
            mod_type_ids: [0, 0],
            fx_duration_ms: 1_000.0,
            fx_parity: 0,
            wire_dbuffs: vec![],
            cycle_tick: 1,
            cycle_unix: 1,
        }),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::TakePendingCycleActions {
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(!SystemCommand::FlushDirtyConditionCheckpointSync {
        wait_for_post_unlock: false,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::StepFullTick {
        dt: 1.0,
        wait_for_post_unlock: false,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ApplyDirectCombatDamage {
        ball_id: 1,
        damage: 10.0,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::MutateExternalActiveModule {
        op: crate::system_actor::ExternalActiveModuleOp::ClearAll,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::UpsertRemoteAssistance {
        target_ship_id: 2,
        entry: crate::system_actor::ProjectedRemoteAssistance {
            source_ship_id: 1,
            module_id: 10,
            module_type_id: 1964,
            max_target_range_bonus_pct: 25.0,
            scan_resolution_bonus_pct: 30.0,
            sensor_strength_bonus_pct: 0.0,
            optimal_range_bonus_pct: 0.0,
            falloff_bonus_pct: 0.0,
            tracking_speed_bonus_pct: 0.0,
        },
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::RemoveRemoteAssistanceByModule {
        source_ship_id: 1,
        source_module_id: 10,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::SetRemoteAssistanceForTarget {
        target_ship_id: 2,
        entries: Vec::new(),
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::TryAcquireInFlightSuperweapon {
        ship_id: 1,
        reply: oneshot::channel().0,
    }
    .may_mutate_system_view());
    assert!(SystemCommand::ReleaseInFlightSuperweapon {
        ship_id: 1,
        token: 1,
        reply: None,
    }
    .may_mutate_system_view());
}

#[test]
fn system_view_mirrors_registered_observers_and_bubble_immunity() {
    use eve_destiny::{Ball, Ballpark, CombatState, MovementMode};

    let mut bp = Ballpark::new(30_000_142);
    let shuttle_id = 510_001;
    let nullified_id = 510_002;
    let regular_id = 510_003;
    for bid in [shuttle_id, nullified_id, regular_id] {
        bp.add_ball(Ball {
            id: bid,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 1.0,
            mode: MovementMode::Stop,
        });
    }
    bp.set_ball_group_id(shuttle_id, 31);
    bp.combat_states.insert(
        nullified_id,
        CombatState {
            is_interdiction_nullified: true,
            ..Default::default()
        },
    );
    bp.combat_states.insert(regular_id, CombatState::default());

    let view_unfiltered = super::SystemView::from_ballpark(&bp, None, 1.0, None);
    assert_eq!(view_unfiltered.registered_observers, None);
    assert!(view_unfiltered.is_ball_bubble_immune(shuttle_id));
    assert!(view_unfiltered.is_ball_bubble_immune(nullified_id));
    assert!(!view_unfiltered.is_ball_bubble_immune(regular_id));

    bp.register_observer(nullified_id);
    let view_filtered = super::SystemView::from_ballpark(&bp, None, 1.0, Some(&view_unfiltered));
    assert!(view_filtered
        .registered_observers
        .as_ref()
        .is_some_and(|set| set.contains(&nullified_id) && !set.contains(&regular_id)));
}

#[test]
fn pending_destroyed_outbox_checkout_entries_isolates_unrelated_pending_items_1168() {
    let outbox = super::PendingDestroyedOutbox::default();
    outbox.record_one(1001, Some(10));
    outbox.record_one(1002, Some(20));
    outbox.record_one(1003, Some(30));

    // Checking out only ball 1002 must leave 1001 and 1003 undisturbed in `pending`.
    let (batch, lease_opt) = outbox.checkout_entries(&[(1002, Some(20)), (1002, Some(20))]);
    assert_eq!(batch, vec![(1002, Some(20))]);
    assert_eq!(outbox.pending_and_in_flight_counts(), (2, 1));
    assert!(outbox.is_non_empty());

    // Dropping the lease without ack rolls 1002 back to pending cleanly.
    drop(lease_opt);
    assert_eq!(outbox.pending_and_in_flight_counts(), (3, 0));

    // Re-checking out 1002 and acking commits only 1002 while keeping 1001 and 1003 pending.
    let (batch2, lease2) = outbox.checkout_entries(&[(1002, Some(20))]);
    assert_eq!(batch2, vec![(1002, Some(20))]);
    lease2.unwrap().ack();
    assert_eq!(outbox.pending_and_in_flight_counts(), (2, 0));
    assert!(outbox.is_non_empty());

    let (rest, rest_lease) = outbox.checkout_for_step();
    assert_eq!(rest, vec![(1001, Some(10)), (1003, Some(30))]);
    rest_lease.unwrap().ack();
    assert_eq!(outbox.pending_and_in_flight_counts(), (0, 0));
    assert!(!outbox.is_non_empty());
    assert_eq!(outbox.totals(), (3, 3));
}

#[test]
fn system_view_from_ballpark_captures_kinematics_flags_damage_modules_and_grids() {
    use super::{BallDamageFractions, SystemView};
    use eve_destiny::{Ball, Ballpark, CombatState, MovementMode, SlimItemMeta, TargetLock};

    let def = SystemView::default();
    assert!((def.tidi_factor - 1.0).abs() < 1e-12);
    assert!(def.balls.is_empty());

    let mut bp = Ballpark::new(30_000_142);
    bp.current_tick = 42;
    bp.sim_unix_secs = 1_700_000_123;

    let planet_id = 40_009_001_i64;
    let far_static_id = 40_009_002_i64;
    bp.add_static_ball_with_meta(
        Ball {
            id: planet_id,
            type_id: 11,
            position: DVec3::new(0.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e18,
            radius: 500_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        },
        SlimItemMeta {
            group_id: 7,
            category_id: 2,
            owner_id: 1_000_125,
            ..Default::default()
        },
    );
    bp.add_static_ball_with_meta(
        Ball {
            id: far_static_id,
            type_id: 11,
            position: DVec3::new(500_000_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e18,
            radius: 100_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        },
        SlimItemMeta {
            group_id: 7,
            category_id: 2,
            owner_id: 1_000_125,
            ..Default::default()
        },
    );

    let ship_a = 1001_i64;
    let ship_b = 1002_i64;
    let ship_c = 1003_i64;
    let ship_d = 1004_i64;
    let shuttle_e = 1005_i64;
    let ship_f = 1006_i64;

    bp.set_ball_slim_meta(
        ship_a,
        SlimItemMeta {
            group_id: 900,
            category_id: 6,
            owner_id: 90_001,
            char_id: Some(90_001),
            corp_id: 98_001,
            alliance_id: 99_001,
            is_cloaked: false,
            ..Default::default()
        },
    );
    bp.add_ball(Ball {
        id: ship_a,
        type_id: 28_659,
        position: DVec3::new(10_000.0, 0.0, 0.0),
        velocity: DVec3::new(150.0, 0.0, 0.0),
        max_velocity: 200.0,
        inertia: 3.1,
        mass: 12_500_000.0,
        radius: 135.0,
        speed_fraction: 0.75,
        mode: MovementMode::GotoDirection { direction: DVec3::X },
    });
    bp.combat_states.insert(
        ship_a,
        CombatState {
            shield_hp: 250.0,
            max_shield_hp: 500.0,
            armor_hp: 300.0,
            max_armor_hp: 400.0,
            structure_hp: 150.0,
            max_structure_hp: 300.0,
            warp_scramble_strength: 2,
            warp_core_strength: 1,
            ..CombatState::default()
        },
    );

    bp.add_ball(Ball {
        id: ship_b,
        type_id: 587,
        position: DVec3::new(12_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_100_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    });
    bp.combat_states.insert(
        ship_b,
        CombatState {
            is_cloaked: true,
            is_tethered: true,
            gate_cloak_remaining_ticks: 6,
            ..CombatState::default()
        },
    );

    bp.set_ball_slim_meta(
        ship_c,
        SlimItemMeta {
            group_id: 25,
            category_id: 6,
            owner_id: 90_003,
            is_cloaked: true,
            ..Default::default()
        },
    );
    bp.add_ball(Ball {
        id: ship_c,
        type_id: 587,
        position: DVec3::new(13_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_100_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    });

    bp.add_warp_bubble(90_999, DVec3::new(50_000_000.0, 0.0, 0.0), 20_000.0);
    bp.add_ball(Ball {
        id: ship_d,
        type_id: 587,
        position: DVec3::new(50_005_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_100_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    });
    bp.combat_states.insert(
        ship_d,
        CombatState {
            max_shield_hp: 0.0,
            shield_hp: 0.0,
            max_armor_hp: 0.0,
            armor_hp: 0.0,
            max_structure_hp: 0.0,
            structure_hp: 0.0,
            ..CombatState::default()
        },
    );

    bp.ball_group_ids.insert(shuttle_e, 31);
    bp.add_ball(Ball {
        id: shuttle_e,
        type_id: 672,
        position: DVec3::new(50_006_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 500.0,
        inertia: 1.0,
        mass: 800_000.0,
        radius: 25.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    });

    bp.add_ball(Ball {
        id: ship_f,
        type_id: 28_606,
        position: DVec3::new(15_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 100.0,
        inertia: 5.0,
        mass: 100_000_000.0,
        radius: 300.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    });

    bp.target_locks.insert(
        ship_a,
        vec![TargetLock {
            target_id: ship_b,
            lock_time_ms: 1000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(50_000.0),
        }],
    );

    let mut st = SystemActorState::default();
    st.sim_elapsed_secs = 27.5;
    st.active_module_cycles.push(ActiveModuleCycle {
        ship_id: ship_a,
        module_id: 1,
        module_type_id: 33400,
        effect_name: "bastion".into(),
        special_module_kind: SpecialModuleKind::Bastion,
        ..ActiveModuleCycle::default()
    });
    st.active_module_cycles.push(ActiveModuleCycle {
        ship_id: ship_b,
        module_id: 2,
        module_type_id: 27951,
        effect_name: "triage".into(),
        special_module_kind: SpecialModuleKind::Triage,
        ..ActiveModuleCycle::default()
    });
    st.active_module_cycles.push(ActiveModuleCycle {
        ship_id: ship_c,
        module_id: 3,
        module_type_id: 20280,
        effect_name: "siege".into(),
        special_module_kind: SpecialModuleKind::Siege,
        ..ActiveModuleCycle::default()
    });
    st.active_module_cycles.push(ActiveModuleCycle {
        ship_id: ship_f,
        module_id: 4,
        module_type_id: 28583,
        effect_name: "industrialCore".into(),
        special_module_kind: SpecialModuleKind::IndustrialCore,
        ..ActiveModuleCycle::default()
    });
    st.active_module_cycles.push(ActiveModuleCycle {
        ship_id: ship_d,
        module_id: 5,
        module_type_id: 4383,
        effect_name: "microJumpDrive".into(),
        mjd_jump_distance_m: Some(100_000.0),
        special_module_kind: SpecialModuleKind::MicroJump,
        ..ActiveModuleCycle::default()
    });

    // Verify effect-ID classification works independent of hardcoded type_ids or effect strings (`RT-50`).
    let custom_inv = |eff_id: u16| eve_sde::InvType {
        type_id: 999_999,
        group_id: 0,
        category_id: 7,
        name: "CustomModule".into(),
        mass: 0.0,
        volume: 5.0,
        capacity: 0.0,
        radius: 0.0,
        base_price: 0.0,
        published: true,
        portion_size: 1,
        market_group_id: None,
        race_id: None,
        faction_id: None,
        variation_parent_type_id: None,
        description_id: None,
        icon_id: None,
        graphic_id: None,
        sound_id: None,
        meta_group_id: None,
        meta_level: None,
        tech_level: None,
        default_effect_id: None,
        description: String::new(),
        effect_ids: vec![12, 16, eff_id],
        default_attributes: std::collections::HashMap::new(),
    };
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(6658), false), SpecialModuleKind::Bastion);
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(6581), false), SpecialModuleKind::Triage);
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(6582), false), SpecialModuleKind::Siege);
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(4575), false), SpecialModuleKind::IndustrialCore);
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(8119), false), SpecialModuleKind::IndustrialCore);
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(4921), false), SpecialModuleKind::MicroJump);
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(6208), false), SpecialModuleKind::MicroJump);
    assert_eq!(SpecialModuleKind::from_sde_type(&custom_inv(12126), false), SpecialModuleKind::MicroJump);

    let sde_path = eve_sde::SdeRegistry::default_db_path();
    if sde_path.exists() {
        let sde = eve_sde::SdeRegistry::open(&sde_path).expect("open real SDE for RT-50 check");
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&33400], false), SpecialModuleKind::Bastion);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&27951], false), SpecialModuleKind::Triage);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&4294], false), SpecialModuleKind::Triage);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&4292], false), SpecialModuleKind::Siege);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&20280], false), SpecialModuleKind::Siege);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&28583], false), SpecialModuleKind::IndustrialCore);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&42890], false), SpecialModuleKind::IndustrialCore);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&58945], false), SpecialModuleKind::IndustrialCore);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&58950], false), SpecialModuleKind::IndustrialCore);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&62590], false), SpecialModuleKind::IndustrialCore);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&62591], false), SpecialModuleKind::IndustrialCore);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&4383], false), SpecialModuleKind::MicroJump);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&37479], false), SpecialModuleKind::MicroJump);
        assert_eq!(SpecialModuleKind::from_sde_type(&sde.types[&83485], false), SpecialModuleKind::MicroJump);
    }

    let view = SystemView::from_ballpark(&bp, Some(&st), 0.5, None);
    assert_eq!(view.solar_system_id, 30_000_142);
    assert_eq!(view.current_tick, 42);
    assert_eq!(view.sim_unix_secs, 1_700_000_123);
    assert!((view.tidi_factor - 0.5).abs() < 1e-12);
    assert!((view.sim_elapsed_secs - 27.5).abs() < 1e-12);

    assert!(view.contains_ball(ship_a));
    assert!(view.is_static_ball(planet_id));
    assert!(!view.is_static_ball(ship_a));
    assert_eq!(view.ball_position(ship_a), Some(DVec3::new(10_000.0, 0.0, 0.0)));
    assert_eq!(view.ball_velocity(ship_a), Some(DVec3::new(150.0, 0.0, 0.0)));
    assert!(matches!(
        view.movement_mode(ship_a),
        Some(MovementMode::GotoDirection { .. })
    ));
    assert!((view.ball(ship_a).unwrap().mass - 12_500_000.0).abs() < 1e-6);
    assert!((view.ball(ship_a).unwrap().radius - 135.0).abs() < 1e-6);
    assert_eq!(view.group_id(ship_a), Some(900));
    assert_eq!(view.owner_id(ship_a), Some(90_001));
    assert_eq!(view.corp_id(ship_a), Some(98_001));
    assert_eq!(view.alliance_id(ship_a), Some(99_001));

    let fracs = view.damage_fractions(ship_a).unwrap();
    assert_eq!(
        fracs,
        BallDamageFractions {
            shield: 0.5,
            armor: 0.75,
            structure: 0.5,
        }
    );
    let zero_fracs = view.damage_fractions(ship_d).unwrap();
    assert_eq!(
        zero_fracs,
        BallDamageFractions {
            shield: 0.0,
            armor: 0.0,
            structure: 0.0,
        }
    );

    assert!(view.is_ball_scrambled(ship_a));
    assert!(view.is_ball_scrambled(ship_d));
    assert!(view.is_ball_warp_disrupted(ship_d));
    assert!(!view.is_ball_warp_disrupted(ship_a));
    assert!(!view.is_ball_scrambled(shuttle_e));
    assert!(!view.is_ball_warp_disrupted(shuttle_e));

    assert!(view.is_ball_cloaked(ship_b));
    assert!(view.is_ball_cloaked(ship_c));
    assert!(view.is_gate_cloaked(ship_b));
    assert!(view.is_ball_tethered(ship_b));
    assert!(view.is_ball_invulnerable(ship_b));
    assert!(!view.is_ball_tethered(ship_a));
    assert!(!view.is_ball_invulnerable(ship_a));

    assert!(view.has_active_module(ship_a));
    assert!(view.has_active_bastion(ship_a));
    assert!(view.has_active_triage(ship_b));
    assert!(view.has_active_siege(ship_c));
    assert!(view.has_active_industrial_core(ship_f));
    assert!(view.has_active_microjump(ship_d));

    assert!(view.is_ball_targeted(ship_b));
    assert!(!view.is_ball_targeted(ship_a));
    assert_eq!(view.targeters_of(ship_b).collect::<Vec<_>>(), vec![ship_a]);

    assert!(view.bubble_id_for_ball(planet_id).is_some());
    assert_eq!(view.bubble_id_for_ball(planet_id), bp.bubble_id_for_ball(planet_id));
    assert_eq!(view.bubble_id_for_ball(far_static_id), None);
    assert_eq!(
        view.bubble_id_for_ball(far_static_id),
        bp.bubble_id_for_ball(far_static_id)
    );
    assert_eq!(view.bubble_id_for_ball(ship_a), bp.bubble_id_for_ball(ship_a));
    let obs_gid = view.bubble_id_for_ball(ship_a).unwrap();
    assert!(view.grid_bubble(obs_gid).is_some());
    let expected_vis: Vec<i64> = bp
        .visible_balls_for_observer(ship_a)
        .into_iter()
        .map(|b| b.id)
        .collect();
    let got_vis: Vec<i64> = view
        .visible_balls_for_observer(ship_a)
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(got_vis, expected_vis);
    let expected_dyn: Vec<i64> = bp
        .dynamic_balls_in_bubble(ship_a)
        .into_iter()
        .map(|b| b.id)
        .collect();
    let got_dyn: Vec<i64> = view
        .dynamic_balls_in_bubble(ship_a)
        .into_iter()
        .map(|b| b.id)
        .collect();
    assert_eq!(got_dyn, expected_dyn);

    // Passing actor_state = None preserves prior active-module flags and sim_elapsed_secs
    let preserved = SystemView::from_ballpark(&bp, None, 0.5, Some(&view));
    assert!(preserved.has_active_bastion(ship_a));
    assert!(preserved.has_active_triage(ship_b));
    assert!(preserved.has_active_siege(ship_c));
    assert!(preserved.has_active_industrial_core(ship_f));
    assert!(preserved.has_active_microjump(ship_d));
    assert!((preserved.sim_elapsed_secs - 27.5).abs() < 1e-12);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_set_state_with_seq_returns_snapshot_and_watermark_without_draining_1461() {
    use eve_destiny::{Ball, CombatState, DestinyEvent, MovementMode, SlimItemMeta};

    let ctx = crate::router::ServerContext::new();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let _rx = sys.subscribe();

    let obs_id = 704_901_i64;
    let peer_id = 704_902_i64;
    let mk_ball = |id: i64, x: f64| Ball {
        id,
        type_id: 606,
        position: DVec3::new(x, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let meta = SlimItemMeta {
        group_id: 25,
        category_id: 6,
        owner_id: 90_000_001,
        ..Default::default()
    };
    sys.spawn_ball_with_meta(mk_ball(obs_id, 50_000.0), CombatState::default(), meta.clone())
        .await
        .expect("spawn observer");
    sys.spawn_ball_with_meta(mk_ball(peer_id, 55_000.0), CombatState::default(), meta)
        .await
        .expect("spawn peer");

    assert!(
        sys.get_set_state_with_seq(999_999_999)
            .await
            .expect_err("absent observer ball must error")
            .contains("not in system")
    );

    let bcast1 = sys.step_manual(1.0).await.expect("step 1");
    assert!(bcast1.broadcast_seq >= 1);

    assert!(
        sys.emit_observer_destiny_event(obs_id, DestinyEvent::OnSlimItemChange { ball_id: peer_id })
            .await
    );

    let (tick1, payload1, updates1, seq1) = sys
        .get_set_state_with_seq(obs_id)
        .await
        .expect("get_set_state_with_seq 1");
    let (plain_tick, plain_payload, plain_updates) =
        sys.get_set_state(obs_id).await.expect("get_set_state");

    assert_eq!(tick1, bcast1.tick);
    assert_eq!(seq1, bcast1.broadcast_seq);
    assert_eq!(tick1, plain_tick);
    assert_eq!(payload1, plain_payload);
    assert_eq!(updates1, plain_updates);

    // Must not drain pending observer events queued for `obs_id`.
    let (drain_tick, drained_events, _drain_pyrep, drain_seq) = sys
        .drain_observer_updates_with_seq(obs_id)
        .await
        .expect("drain after get_set_state_with_seq");
    assert_eq!(drain_tick, tick1);
    assert_eq!(drain_seq, seq1);
    assert!(drained_events.iter().any(|ev| matches!(
        ev,
        DestinyEvent::OnSlimItemChange { ball_id } if *ball_id == peer_id
    )));

    let bcast2 = sys.step_manual(1.0).await.expect("step 2");
    assert!(bcast2.broadcast_seq > seq1);
    let (tick2, _payload2, _updates2, seq2) = sys
        .get_set_state_with_seq(obs_id)
        .await
        .expect("get_set_state_with_seq 2");
    assert_eq!(tick2, bcast2.tick);
    assert_eq!(seq2, bcast2.broadcast_seq);
}

#[tokio::test]
async fn set_state_producer_respects_wire_stamp_floor_without_mutating_ballpark_tick() {
    use crate::outbound_sequencer::SessionWireState;
    use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
    use eve_proto::PyRep;

    let ctx = crate::router::ServerContext::new();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let obs_id = 5_001_i64;
    let peer_id = 5_002_i64;
    let meta = SlimItemMeta {
        group_id: 25,
        category_id: 6,
        owner_id: 90_000_001,
        char_id: Some(90_000_001),
        ..Default::default()
    };
    let mk_ball = |id: i64, x: f64| Ball {
        id,
        type_id: 587,
        position: DVec3::new(x, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 2.5,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let combat = CombatState {
        shield_hp: 120.0,
        max_shield_hp: 200.0,
        ..Default::default()
    };
    sys.spawn_ball_with_meta(mk_ball(obs_id, 50_000.0), combat, meta.clone())
        .await
        .expect("spawn obs");
    sys.spawn_ball_with_meta(mk_ball(peer_id, 55_000.0), CombatState::default(), meta)
        .await
        .expect("spawn peer");

    let bcast1 = sys.step_manual(1.0).await.expect("step 1");
    let tick0 = sys.query_current_tick().await.expect("query tick0");
    assert_eq!(tick0, bcast1.tick);

    // Session A wire already emitted an FX-floored update at tick0 + 5 while ballpark stays at tick0.
    let mut wire_a = SessionWireState::new(933_001, 933_001);
    let ep_a = wire_a.enter_space(Some(30_000_142));
    let floor_stamp = (tick0 + 5) as u32;
    assert!(crate::outbound_sequencer::sequence_tick(
        &mut wire_a,
        crate::outbound_sequencer::DestinyBatch::new(
            ep_a,
            tick0 as u32,
            true,
            PyRep::List(vec![eve_destiny::wire::encode_destiny_event(
                tick0 as u32,
                &eve_destiny::DestinyEvent::SetState {
                    observer_ball_id: obs_id,
                },
                None,
            )]),
        ),
    )
    .is_some());
    assert!(crate::outbound_sequencer::sequence_tick(
        &mut wire_a,
        crate::outbound_sequencer::DestinyBatch::new(
            ep_a,
            floor_stamp,
            false,
            PyRep::List(vec![eve_destiny::wire::encode_destiny_event(
                floor_stamp,
                &eve_destiny::DestinyEvent::OnSpecialFX {
                    ball_id: obs_id,
                    module_id: Some(9001),
                    guid: "effects.DoomsdayBeam".to_string(),
                    is_active: true,
                },
                None,
            )]),
        ),
    )
    .is_some());
    assert_eq!(wire_a.wire_stamp_floor(ep_a), Some(floor_stamp));

    let assert_set_state_stamped_at = |updates: &PyRep, expected_stamp: i64| {
        let PyRep::List(entries) = updates else {
            panic!("expected List of updates");
        };
        let PyRep::Tuple(outer) = &entries[0] else {
            panic!("expected update tuple");
        };
        assert_eq!(outer[0], PyRep::Integer(expected_stamp));
        let PyRep::Tuple(action_pair) = &outer[1] else {
            panic!("expected action pair");
        };
        assert_eq!(action_pair[0].as_str(), Some("SetState"));
        let PyRep::Tuple(args) = &action_pair[1] else {
            panic!("expected args tuple");
        };
        let PyRep::KeyVal(kv) = &args[0] else {
            panic!("expected SetState KeyVal");
        };
        assert_eq!(kv.get("stamp"), Some(&PyRep::Integer(expected_stamp)));
        let Some(PyRep::Bytes(state_bytes)) = kv.get("state") else {
            panic!("expected binary state");
        };
        let (_, header_stamp, decoded) =
            eve_destiny::wire::decode_add_balls(state_bytes).expect("decode state binary");
        assert_eq!(header_stamp, expected_stamp as u32);
        assert!(!decoded.is_empty());
        let Some(PyRep::Dict(dmg)) = kv.get("damageState") else {
            panic!("expected damageState");
        };
        assert!(!dmg.is_empty());
        for (_, val) in dmg {
            let PyRep::Tuple(dmg_outer) = val else {
                panic!("expected damage outer tuple");
            };
            let PyRep::Tuple(shield_tuple) = &dmg_outer[0] else {
                panic!("expected shield inner tuple");
            };
            assert_eq!(shield_tuple[2], PyRep::Integer(expected_stamp));
        }
    };

    // 1. Direct snapshot path (`get_set_state_with_seq_at`) stamps at wire floor without advancing ballpark.
    let (resync_tick, _kv, resync_updates, _seq) = sys
        .get_set_state_with_seq_at(obs_id, wire_a.wire_stamp_floor(ep_a))
        .await
        .expect("get_set_state_with_seq_at");
    assert_eq!(resync_tick, u64::from(floor_stamp));
    assert_set_state_stamped_at(&resync_updates, i64::from(floor_stamp));
    assert_eq!(
        sys.query_current_tick().await.expect("tick unchanged"),
        tick0,
        "#1169: wire_stamp_floor must never mutate Ballpark::current_tick"
    );

    // Unrelated Session B without elevated floor still receives snapshot at ballpark.current_tick.
    let (plain_tick, _plain_kv, plain_updates, _) = sys
        .get_set_state_with_seq_at(obs_id, None)
        .await
        .expect("plain get_set_state_with_seq_at");
    assert_eq!(plain_tick, tick0);
    assert_set_state_stamped_at(&plain_updates, tick0 as i64);

    // 2. Observer drain path (`push_set_state` + `drain_observer_updates_with_seq_at`) honors floor too.
    assert_eq!(
        sys.push_set_state(obs_id).await.expect("push_set_state"),
        tick0
    );
    let (drain_tick, _evs, drain_updates, _) = sys
        .drain_observer_updates_with_seq_at(obs_id, wire_a.wire_stamp_floor(ep_a))
        .await
        .expect("drain_observer_updates_with_seq_at");
    assert_eq!(drain_tick, u64::from(floor_stamp));
    assert_set_state_stamped_at(&drain_updates, i64::from(floor_stamp));
    assert_eq!(
        sys.query_current_tick().await.expect("tick unchanged after drain"),
        tick0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fx_floored_flush_peer_and_co_batched_set_state_add_balls2_defer_next_tick_removal() {
    use crate::sequencer_invariants::parse_destiny_entry;
    use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
    use std::sync::atomic::Ordering;

    let ctx = crate::router::ServerContext::new();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let mut rx = sys.subscribe();

    let obs_id = 704_951_i64;
    let peer_a = 704_952_i64;
    let peer_b = 704_953_i64;
    let mk_ball = |id: i64, x: f64| Ball {
        id,
        type_id: 606,
        position: DVec3::new(x, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let meta = SlimItemMeta {
        group_id: 25,
        category_id: 6,
        owner_id: 90_000_002,
        ..Default::default()
    };

    sys.spawn_ball_with_meta(mk_ball(obs_id, 50_000.0), CombatState::default(), meta.clone())
        .await
        .expect("spawn obs");
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.register_observer(obs_id);
    })
    .await;
    sys.step_manual(1.0).await.expect("step initial tick");
    while rx.try_recv().is_ok() {}
    let tick0 = sys.query_current_tick().await.expect("tick0");

    // Part 1: FlushPeerObserverUpdates at elevated FX floor records observer AddBalls2 stamp so
    // same-tick removal defers until `fx_floor + 1`.
    let fx_floor = tick0 + 4;
    sys.last_fx_stamp.fetch_max(fx_floor, Ordering::AcqRel);
    sys.spawn_ball_with_meta(mk_ball(peer_a, 55_000.0), CombatState::default(), meta.clone())
        .await
        .expect("spawn peer_a");
    sys.flush_peer_observer_updates(None)
        .await
        .expect("flush_peer_observer_updates");
    while rx.try_recv().is_ok() {}

    // Removing peer_a at tick0 (< fx_floor) must defer past fx_floor.
    let _ = sys.remove_ball(peer_a).await.expect("remove peer_a");
    let (_, _, early_updates, _) = sys
        .drain_observer_updates_with_seq_at(obs_id, None)
        .await
        .expect("drain after remove peer_a");
    if let eve_proto::PyRep::List(entries) = &early_updates {
        assert!(
            !entries.iter().any(|e| matches!(parse_destiny_entry(e), Some((_, "RemoveBalls", _)))),
            "RemoveBalls(peer_a) must NOT emit immediately at tick0={tick0} (< fx_floor={fx_floor})"
        );
    }

    let collect_remove_stamps = |rx: &mut tokio::sync::broadcast::Receiver<TickBroadcast>| -> Vec<u32> {
        let mut stamps = Vec::new();
        while let Ok(bcast) = rx.try_recv() {
            if let Some(eve_proto::PyRep::List(entries)) = bcast.observer_updates_pyrep.get(&obs_id) {
                for entry in entries {
                    if let Some((Some(stamp), "RemoveBalls", _)) = parse_destiny_entry(entry) {
                        stamps.push(stamp);
                    }
                }
            }
        }
        stamps
    };

    // Step ticks up to fx_floor: RemoveBalls(peer_a) must NOT fire at <= fx_floor.
    let mut seen_a = Vec::new();
    while sys.query_current_tick().await.expect("tick check") < fx_floor {
        sys.step_manual(1.0).await.expect("step toward fx_floor");
        seen_a.extend(collect_remove_stamps(&mut rx));
    }
    assert!(
        seen_a.is_empty(),
        "RemoveBalls(peer_a) fired prematurely at stamps {seen_a:?} <= fx_floor={fx_floor}"
    );
    // Next tick hits fx_floor + 1: deferred RemoveBalls(peer_a) must fire now.
    sys.step_manual(1.0).await.expect("step fx_floor + 1");
    seen_a.extend(collect_remove_stamps(&mut rx));
    assert!(
        seen_a.iter().any(|&s| s == (fx_floor + 1) as u32),
        "RemoveBalls(peer_a) must fire at fx_floor + 1 = {}, got {seen_a:?}",
        fx_floor + 1
    );

    // Part 2: [SetState, AddBalls2] co-batch drained with `min_stamp > tick_stamp` records
    // `effective_stamp` for peer_b so immediate removal defers past `effective_stamp`.
    let tick1 = sys.query_current_tick().await.expect("tick1");
    let elevated_floor = (tick1 as u32).saturating_add(3);
    assert_eq!(sys.push_set_state(obs_id).await.expect("push_set_state"), tick1);
    sys.spawn_ball_with_meta(mk_ball(peer_b, 56_000.0), CombatState::default(), meta)
        .await
        .expect("spawn peer_b");
    let (drain_tick, _, cobatch_updates, _) = sys
        .drain_observer_updates_with_seq_at(obs_id, Some(elevated_floor))
        .await
        .expect("drain co-batched SetState + AddBalls2");
    assert_eq!(drain_tick, u64::from(elevated_floor));
    let mut actions = Vec::new();
    if let eve_proto::PyRep::List(entries) = &cobatch_updates {
        for entry in entries {
            if let Some((Some(s), action, _)) = parse_destiny_entry(entry) {
                assert_eq!(s, elevated_floor);
                actions.push(action.to_string());
            }
        }
    }
    assert!(actions.iter().any(|a| a == "SetState"), "expected SetState in {actions:?}");
    assert!(actions.iter().any(|a| a == "AddBalls2"), "expected AddBalls2 in {actions:?}");

    let _ = sys.remove_ball(peer_b).await.expect("remove peer_b");
    while rx.try_recv().is_ok() {}
    let mut seen_b = Vec::new();
    while sys.query_current_tick().await.expect("tick check b") < u64::from(elevated_floor) {
        sys.step_manual(1.0).await.expect("step toward elevated_floor");
        seen_b.extend(collect_remove_stamps(&mut rx));
    }
    assert!(
        seen_b.is_empty(),
        "RemoveBalls(peer_b) fired prematurely at stamps {seen_b:?} <= elevated_floor={elevated_floor}"
    );
    sys.step_manual(1.0).await.expect("step elevated_floor + 1");
    seen_b.extend(collect_remove_stamps(&mut rx));
    assert!(
        seen_b.iter().any(|&s| s == elevated_floor + 1),
        "RemoveBalls(peer_b) must fire at elevated_floor + 1 = {}, got {seen_b:?}",
        elevated_floor + 1
    );
}

#[test]
fn undrained_add_balls_with_build_tick_broadcast_and_handoff_never_trip_inv_remove_after_addballs() {
    use crate::outbound_sequencer::{
        sequence_tick_with_events, DestinyBatch, OutFrame, SessionWireState,
    };
    use crate::sequencer_invariants::InvariantValidatorMode;
    use eve_destiny::{Ball, Ballpark, MovementMode};

    let mut bp = Ballpark::new(30_000_142);
    bp.current_tick = 100;
    let mk_ball = |id: i64, x: f64| Ball {
        id,
        type_id: 606,
        position: DVec3::new(x, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let obs = 900_001_i64;
    bp.add_ball(mk_ball(obs, 0.0));
    bp.register_observer(obs);

    let mut wire = SessionWireState::new(933_803, 933_803);
    wire.set_invariant_validator_mode(InvariantValidatorMode::StrictPanic);
    let ep = wire.enter_space(Some(30_000_142));
    let _ = bp.drain_observer_events(obs);
    let init_ss = DestinyBatch::new(
        ep,
        100,
        true,
        eve_proto::PyRep::List(vec![eve_destiny::wire::encode_set_state_update_at(&bp, obs, 100)]),
    );
    let _ = sequence_tick_with_events(&mut wire, init_ss);

    let seq_tick = |bp: &mut Ballpark, wire: &mut SessionWireState| {
        let bcast = crate::system_actor::belts::build_tick_broadcast_with_fx_floor(
            30_000_142,
            bp,
            Vec::new(),
            0,
            None,
            None,
        );
        if let Some(updates) = bcast.observer_updates_pyrep.get(&obs) {
            let batch = DestinyBatch::new(ep, bcast.tick as u32, false, updates.clone());
            let (frame, _) = sequence_tick_with_events(wire, batch);
            assert!(
                matches!(frame, None | Some(OutFrame::DoDestinyUpdate { .. })),
                "StrictPanic must pass cleanly"
            );
        }
    };

    // Case 1: Same-tick add_ball(900_101) + remove_ball(900_101) WITHOUT pre-step drain -> step(1.0)
    //         -> build_tick_broadcast_with_fx_floor -> sequence_tick_with_events (StrictPanic).
    bp.add_ball(mk_ball(900_101, 500.0));
    assert!(bp.remove_ball(900_101).is_some());
    bp.step(1.0); // 101
    seq_tick(&mut bp, &mut wire);
    bp.step(1.0); // 102
    seq_tick(&mut bp, &mut wire);

    // Case 2: Spawn at tick 102, step(1.0) to 103 WITHOUT draining, then remove during tick 103
    //         before build_tick_broadcast_with_fx_floor -> sequence_tick_with_events (StrictPanic).
    bp.add_ball(mk_ball(900_102, 700.0));
    bp.step(1.0); // 103
    assert!(bp.remove_ball(900_102).is_some());
    seq_tick(&mut bp, &mut wire);
    bp.step(1.0); // 104
    seq_tick(&mut bp, &mut wire);

    // Case 3: Held observer (`pending_handoff_observers`) across step boundary, then released and
    //         ball removed in the same tick before draining.
    bp.pending_handoff_observers.insert(obs);
    bp.add_ball(mk_ball(900_103, 900.0));
    bp.step(1.0); // 105 (observer held, AddBalls2 stays un-drained across step)
    seq_tick(&mut bp, &mut wire);
    bp.pending_handoff_observers.remove(&obs);
    assert!(bp.remove_ball(900_103).is_some());
    seq_tick(&mut bp, &mut wire);
    bp.step(1.0); // 106
    seq_tick(&mut bp, &mut wire);

    assert_eq!(wire.sequencer_counters().invariant_violations, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn elevated_min_stamp_with_special_fx_does_not_leak_into_last_fx_stamp_or_other_sessions() {
    use crate::sequencer_invariants::parse_destiny_entry;
    use eve_destiny::{Ball, CombatState, DestinyEvent, MovementMode, SlimItemMeta};
    use std::sync::atomic::Ordering;

    let ctx = crate::router::ServerContext::new();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let _rx = sys.subscribe();

    let obs_a = 704_961_i64;
    let obs_b = 704_962_i64;
    let mk_ball = |id: i64, x: f64| Ball {
        id,
        type_id: 606,
        position: DVec3::new(x, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let meta = SlimItemMeta {
        group_id: 25,
        category_id: 6,
        owner_id: 90_000_003,
        ..Default::default()
    };
    sys.spawn_ball_with_meta(mk_ball(obs_a, 50_000.0), CombatState::default(), meta.clone())
        .await
        .expect("spawn obs_a");
    sys.spawn_ball_with_meta(mk_ball(obs_b, 51_000.0), CombatState::default(), meta)
        .await
        .expect("spawn obs_b");
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.register_observer(obs_a);
        bp.register_observer(obs_b);
    })
    .await;
    sys.step_manual(1.0).await.expect("step initial tick");
    let _ = sys.drain_observer_updates_with_seq_at(obs_a, None).await.unwrap();
    let _ = sys.drain_observer_updates_with_seq_at(obs_b, None).await.unwrap();

    let tick0 = sys.query_current_tick().await.expect("tick0");
    let elevated = (tick0 as u32).saturating_add(10);

    // 1. Drain [SetState, OnSpecialFX] for obs_a with elevated min_stamp.
    assert_eq!(sys.push_set_state(obs_a).await.expect("push_set_state"), tick0);
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.push_observer_event(
            obs_a,
            DestinyEvent::OnSpecialFX {
                ball_id: obs_a,
                module_id: None,
                guid: "effects.WarpOut".to_string(),
                is_active: true,
            },
        );
    })
    .await;
    let (ss_tick, _, ss_updates, _) = sys
        .drain_observer_updates_with_seq_at(obs_a, Some(elevated))
        .await
        .expect("drain SetState+OnSpecialFX with elevated min_stamp");
    assert_eq!(ss_tick, u64::from(elevated));
    if let eve_proto::PyRep::List(entries) = &ss_updates {
        for entry in entries {
            let Some((Some(s), _, _)) = parse_destiny_entry(entry) else {
                panic!("expected stamped entry in {ss_updates:?}");
            };
            assert_eq!(s, elevated);
        }
    }
    assert!(
        sys.last_fx_stamp.load(Ordering::Acquire) <= tick0,
        "elevated min_stamp on [SetState, OnSpecialFX] must NOT leak into shared last_fx_stamp"
    );

    // 2. Drain standalone [OnSpecialFX] (without SetState) for obs_a with elevated min_stamp.
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.push_observer_event(
            obs_a,
            DestinyEvent::OnSpecialFX {
                ball_id: obs_a,
                module_id: None,
                guid: "effects.WarpIn".to_string(),
                is_active: true,
            },
        );
    })
    .await;
    let (fx_tick, _, fx_updates, _) = sys
        .drain_observer_updates_with_seq_at(obs_a, Some(elevated))
        .await
        .expect("drain standalone OnSpecialFX with elevated min_stamp");
    assert_eq!(fx_tick, u64::from(elevated));
    if let eve_proto::PyRep::List(entries) = &fx_updates {
        assert!(!entries.is_empty());
        for entry in entries {
            assert!(matches!(parse_destiny_entry(entry), Some((Some(s), "OnSpecialFX", _)) if s == elevated));
        }
    }
    assert!(
        sys.last_fx_stamp.load(Ordering::Acquire) <= tick0,
        "elevated min_stamp on standalone [OnSpecialFX] must NOT leak into shared last_fx_stamp"
    );

    // 3. Unrelated session obs_b drains at un-floored tick0 (never elevated).
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.push_observer_event(
            obs_b,
            DestinyEvent::OnSpecialFX {
                ball_id: obs_b,
                module_id: None,
                guid: "effects.JumpIn".to_string(),
                is_active: true,
            },
        );
    })
    .await;
    let (b_tick, _, b_updates, _) = sys
        .drain_observer_updates_with_seq_at(obs_b, None)
        .await
        .expect("drain obs_b with None");
    assert_eq!(b_tick, tick0);
    if let eve_proto::PyRep::List(entries) = &b_updates {
        assert!(!entries.is_empty());
        for entry in entries {
            assert!(
                matches!(parse_destiny_entry(entry), Some((Some(s), "OnSpecialFX", _)) if u64::from(s) == tick0),
                "unrelated obs_b must stay at tick0={tick0}, got {entries:?}"
            );
        }
    }
}
