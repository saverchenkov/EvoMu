//! `drones_salvage_tractor` — Salvage mechanics, Tractor Beam, and Drone Bandwidth & Control (`C-7`).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::{InventoryFlag, MintItemSpec};
use eve_destiny::{Ball, DamageVector, MovementMode};
use glam::DVec3;
use std::collections::HashMap;

const CARGO_CONTAINER_TYPE_ID: u32 = 23;
const CARGO_CONTAINER_DEFAULT_GROUP_ID: u32 = 12;
const CARGO_CONTAINER_MAX_CAPACITY_M3: f64 = 27_500.0;
const CARGO_CONTAINER_DEFAULT_MASS: f64 = 1_000.0;
const CARGO_CONTAINER_DEFAULT_RADIUS: f64 = 20.0;
const DEFAULT_NPC_WRECK_TYPE_ID: u32 = 26_468;
const WRECK_GROUP_ID: u32 = 186;
const SALVAGER_MODULE_GROUP_ID: u32 = 1_122;
const SALVAGE_DRONE_TYPE_ID: u32 = 32_787;
const SALVAGING_SKILL_ID: u32 = 25_863;
const LEGACY_SALVAGING_SKILL_ID: u32 = 3_438;
const ATTR_ACCESS_DIFFICULTY: u16 = 901;
const ATTR_ACCESS_DIFFICULTY_BONUS: u16 = 902;
const SALVAGER_MODULE_MIN_RANGE_M: f64 = 6_000.0;
const SALVAGE_DRONE_MIN_RANGE_M: f64 = 60_000.0;
const LEGACY_SALVAGE_MAX_RANGE_M: f64 = 5_000.0;
const DEFAULT_ITEM_VOLUME_M3: f64 = 0.01;

/// Outcome of attempting to salvage a wreck entity.
#[derive(Debug, Clone, PartialEq)]
pub enum SalvageOutcome {
    Success {
        yielded_salvage_type_ids: Vec<u32>,
        yielded_quantities: Vec<i32>,
    },
    Failed {
        reason: &'static str,
    },
}

#[derive(Debug)]
pub(crate) enum CommitSalvageError {
    Capacity {
        ship_cap: f64,
        used_cargo: f64,
        salvage_vol: f64,
    },
    WreckMissing,
    Wal(String),
}

impl eve_db::FromTxError for CommitSalvageError {
    fn from_tx_error(err: eve_db::TxError) -> Self {
        Self::Wal(err.to_string())
    }
}

fn target_not_in_space_error(message: String) -> eve_proto::BridgeRpcError {
    eve_proto::BridgeRpcError {
        code: "TargetNotInSpace".into(),
        message,
        client_error: None,
    }
}

fn salvage_vol_for_materials(ctx: &ServerContext, materials: &[(u32, i32)]) -> f64 {
    materials
        .iter()
        .map(|&(tid, qty)| {
            ctx.sde
                .types
                .get(&tid)
                .map(|t| t.volume)
                .unwrap_or(DEFAULT_ITEM_VOLUME_M3)
                * (qty as f64)
        })
        .sum()
}

/// Site-specific salvage subscriber boundary (`CMB-28`) isolating Homefront operation rules
/// from generic wreck salvage mechanics.
trait SalvageEventSubscriber {
    fn validate_access(
        &self,
        ctx: &ServerContext,
        char_id: i64,
        sys_id: u32,
        wreck_id: i64,
        mod_bonus: f64,
        skill_bonus: f64,
        rig_bonus: f64,
    ) -> Result<bool, eve_proto::BridgeRpcError>;

    fn extra_salvage_loot(&self) -> Vec<(u32, i32)> {
        vec![(
            crate::services::pve_homefront_sites::HOMEFRONT_SALVAGE_DATA_TYPE_ID,
            1,
        )]
    }
}

struct HomefrontSalvageSubscriber;

impl SalvageEventSubscriber for HomefrontSalvageSubscriber {
    fn validate_access(
        &self,
        ctx: &ServerContext,
        char_id: i64,
        sys_id: u32,
        wreck_id: i64,
        mod_bonus: f64,
        skill_bonus: f64,
        rig_bonus: f64,
    ) -> Result<bool, eve_proto::BridgeRpcError> {
        crate::services::pve_homefront_sites::validate_homefront_salvage_attempt(
            ctx,
            char_id,
            sys_id,
            wreck_id,
            mod_bonus,
            skill_bonus,
            rig_bonus,
        )
    }
}

async fn notify_wreck_salvaged_subscribers(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    wreck_id: i64,
) {
    record_wreck_salvage_progression(ctx, sys_id, char_id);
    let _handled =
        crate::services::pve_homefront_sites::on_homefront_wreck_salvaged(ctx, char_id, sys_id, wreck_id)
            .await;
}

/// Checks whether a salvage cargo addition fits within the ship's Cargo hold (`CMB-23`) using
/// the same capacity and packaged/assembled volume helper used by inventory moves, failing
/// closed whenever no positive cargo capacity exists.
fn check_can_add_salvage_to_ship_cargo_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
    eval_cargo_cap: Option<f64>,
    adding_vol: f64,
) -> Result<(), CommitSalvageError> {
    let hold_cap = snap
        .items
        .get(&ship_id)
        .and_then(|it| ctx.sde.types.get(&it.type_id))
        .map(|ship_type| {
            crate::services::fitting_saved_apply::get_ship_hold_capacity(
                InventoryFlag::Cargo as u16,
                ship_type,
                eval_cargo_cap,
            )
        })
        .unwrap_or(0.0);
    if hold_cap <= 0.0 {
        return Err(CommitSalvageError::Capacity {
            ship_cap: 0.0,
            used_cargo: 0.0,
            salvage_vol: adding_vol,
        });
    }
    let used_cargo: f64 = snap
        .items
        .items_in_location_with_flag(ship_id, InventoryFlag::Cargo)
        .map(|i| {
            crate::services::fitting_containers_ships::effective_item_unit_volume(&ctx.sde, i)
                * (i.quantity.max(1) as f64)
        })
        .sum();
    if used_cargo + adding_vol > hold_cap + 1e-4 {
        return Err(CommitSalvageError::Capacity {
            ship_cap: hold_cap,
            used_cargo,
            salvage_vol: adding_vol,
        });
    }
    Ok(())
}

/// Commits yielded salvage items (merging into existing clean cargo stacks via `CMB-24`),
/// optional loot-transfer jetcan, and wreck item removal, tagging `char_id` on
/// `wtx.effects.acting_char_id` so commit-driven item projection notifies the salvager on
/// both RPC and tick-driven salvaging cycles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_salvaged_wreck_inventory_and_notify(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    wreck_pos: [f64; 3],
    salvage_materials: &[(u32, i32)],
) -> Result<Option<(i64, i64)>, CommitSalvageError> {
    let salvage_vol = salvage_vol_for_materials(ctx, salvage_materials);
    let eval_cargo_cap = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .ok()
        .map(|fs| fs.ship.get_attribute(eve_sde::attr_ids::CAPACITY, &ctx.sde))
        .filter(|&c| c > 0.0);
    let spawned_can_opt = ctx.db.tx("commit_salvaged_wreck", |wtx| {
        wtx.effects.acting_char_id = Some(char_id);
        let snap = &mut *wtx.snap;
        let Some(old_wreck) = snap.items.get(&wreck_id).cloned() else {
            return Err(CommitSalvageError::WreckMissing);
        };
        if old_wreck.location_id != sys_id as i64
            || crate::services::pve_dungeon_runtime_hooks::is_owned_dungeon_object_any_sys_in_snap(
                snap,
                wreck_id,
            )
        {
            return Err(CommitSalvageError::WreckMissing);
        }
        check_can_add_salvage_to_ship_cargo_in_snap(
            ctx,
            snap,
            ship_id,
            eval_cargo_cap,
            salvage_vol,
        )?;
        let wreck_owner = old_wreck.owner_id;
        let mut child_ids: Vec<i64> = snap
            .items
            .items_in_location(wreck_id)
            .map(|i| i.item_id)
            .collect();
        child_ids.sort_unstable();
        let can_id_opt = if !child_ids.is_empty() {
            let can = snap
                .mint_inventory_item_in_snap(MintItemSpec {
                    type_id: CARGO_CONTAINER_TYPE_ID,
                    owner_id: wreck_owner,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                    merge_existing_stack: false,
                })
                .map_err(|e| CommitSalvageError::Wal(e.to_string()))?;
            let can_id = can.item_id;
            snap.item_positions.insert(can_id, wreck_pos);
            for cid in child_ids {
                if let Some(child) = snap.items.get_mut(&cid) {
                    child.location_id = can_id;
                    child.version += 1;
                }
            }
            Some((can_id, wreck_owner))
        } else {
            None
        };

        snap.items.remove(&wreck_id);
        snap.item_positions.remove(&wreck_id);

        for &(tid, qty) in salvage_materials {
            if qty <= 0 {
                continue;
            }
            snap.mint_inventory_item_in_snap(MintItemSpec {
                type_id: tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: qty,
                singleton: false,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
                merge_existing_stack: true,
            })
            .map_err(|e| CommitSalvageError::Wal(e.to_string()))?;
        }
        Ok(can_id_opt)
    })?;

    Ok(spawned_can_opt)
}

fn emit_salvage_target_lost(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    wreck_id: i64,
    was_locked: bool,
) {
    if was_locked {
        if let Some(scene) = crate::router::notify_registry::BallparkScene::try_solar_system(sys_id)
        {
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnTarget {
                    scene,
                    what: "lost".into(),
                    tid: wreck_id,
                    reason: None,
                },
            );
        }
    } else {
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::FailLockTarget {
                target_id: wreck_id,
            },
        );
    }
}

/// Spawns any loot-holding cargo container ball, removes the salvaged wreck ball from `Ballpark`,
/// emits target-lost notices for locked observers, and flushes peer observer `DoDestinyUpdate`
/// frames immediately before module deactivation / `OnSpecialFX(start=0, active=0)` fires.
#[allow(clippy::too_many_arguments)]
async fn finalize_salvaged_wreck_ball(
    ctx: &ServerContext,
    sys_handle_opt: Option<&crate::system_actor::SystemHandle>,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    wreck_pos: [f64; 3],
    spawned_can_opt: Option<(i64, i64)>,
    active_module_id_opt: Option<i64>,
) -> bool {
    if let Some((can_id, wreck_owner)) = spawned_can_opt {
        crate::services::combat_crimewatch::register_container_lifetime(
            ctx,
            can_id,
            sys_id,
            CARGO_CONTAINER_TYPE_ID,
            wreck_owner,
            ctx.now_unix(),
            false,
        );
        if let Some(sys_handle) = sys_handle_opt {
            let can_sde = ctx.sde.types.get(&CARGO_CONTAINER_TYPE_ID);
            if let Err(err) = sys_handle
                .spawn_ball_with_meta(
                    Ball {
                        id: can_id,
                        type_id: CARGO_CONTAINER_TYPE_ID,
                        position: DVec3::from_array(wreck_pos),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: can_sde
                            .map(|t| t.mass)
                            .filter(|&m| m > 0.0)
                            .unwrap_or(CARGO_CONTAINER_DEFAULT_MASS),
                        radius: can_sde
                            .map(|t| t.radius)
                            .filter(|&r| r > 0.0)
                            .unwrap_or(CARGO_CONTAINER_DEFAULT_RADIUS),
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    eve_destiny::CombatState::default(),
                    eve_destiny::SlimItemMeta {
                        group_id: can_sde
                            .map(|t| t.group_id)
                            .unwrap_or(CARGO_CONTAINER_DEFAULT_GROUP_ID),
                        category_id: can_sde
                            .map(|t| t.category_id)
                            .unwrap_or(eve_sde::classification::cat_ids::CELESTIAL),
                        owner_id: wreck_owner,
                        char_id: None,
                        corp_id: -1,
                        alliance_id: -1,
                        security_status: 0.0,
                        is_cloaked: false,
                        name: can_sde.map(|t| t.name.clone()),
                        ..Default::default()
                    },
                )
                .await
            {
                tracing::warn!(
                    solar_system_id = sys_id,
                    container_id = can_id,
                    wreck_id,
                    error = %err,
                    "Failed to spawn loot container ball after salvage commit; tick reconciliation will retry"
                );
            }
        }
    }

    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .container_lifetimes
            .remove(&wreck_id);
    });

    let pre_removed_cycle = if let Some(sys_handle) = sys_handle_opt {
        let view = sys_handle.view();
        let affected_locks: Vec<(i64, bool)> = view
            .target_locks
            .iter()
            .filter_map(|(&src_id, locks)| {
                let matching: Vec<bool> = locks
                    .iter()
                    .filter(|l| l.target_id == wreck_id)
                    .map(|l| l.locked)
                    .collect();
                if matching.is_empty() {
                    None
                } else {
                    Some((src_id, matching.into_iter().any(|b| b)))
                }
            })
            .collect();

        let pre_removed_cycle = if let Some(module_id) = active_module_id_opt {
            sys_handle
                .remove_module_cycle(ship_id, module_id)
                .await
                .ok()
                .flatten()
                .is_some()
        } else {
            false
        };

        let sibling_candidates: Vec<crate::system_actor::ActiveModuleCycle> = sys_handle
            .active_cycles_referencing_ball(
                wreck_id,
                active_module_id_opt.map(|mid| (ship_id, mid)),
            );
        let mut deferred_sibling_cycles = Vec::with_capacity(sibling_candidates.len());
        for cycle in sibling_candidates {
            if sys_handle
                .remove_module_cycle(cycle.ship_id, cycle.module_id)
                .await
                .ok()
                .flatten()
                .is_some()
            {
                deferred_sibling_cycles.push(cycle);
            }
        }

        if sys_handle.remove_ball(wreck_id).await.is_none()
            && sys_handle.view().balls.contains_key(&wreck_id)
        {
            tracing::warn!(
                solar_system_id = sys_id,
                wreck_id,
                "Salvaged wreck ball remained present in system actor after remove_ball"
            );
        }

        if !affected_locks.is_empty() {
            let pilot_ids: Vec<(i64, bool)> = ctx.db.with_snapshot(|s| {
                affected_locks
                    .iter()
                    .filter_map(|&(src_id, was_locked)| {
                        let cid = s
                            .characters
                            .values()
                            .find(|c| c.active_ship_id == src_id)
                            .map(|c| c.character_id)
                            .or_else(|| {
                                s.items
                                    .get(&src_id)
                                    .map(|i| i.owner_id)
                                    .filter(|oid| s.characters.contains_key(oid))
                            })
                            .filter(|&c| c > 0)?;
                        Some((cid, was_locked))
                    })
                    .collect()
            });
            for (cid, was_locked) in pilot_ids {
                emit_salvage_target_lost(ctx, sys_id, cid, wreck_id, was_locked);
            }
        }

        if let Err(err) = sys_handle.flush_peer_observer_updates(None).await {
            tracing::warn!(
                solar_system_id = sys_id,
                wreck_id,
                error = %err,
                "Failed to flush peer observer updates after wreck removal"
            );
        }
        if !deferred_sibling_cycles.is_empty() {
            tokio::task::yield_now().await;
            let deact_hook = sys_handle
                .module_deactivation_hook
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(hook) = deact_hook {
                for cycle in &deferred_sibling_cycles {
                    let owner_char_id = cycle
                        .owner_char_id
                        .or_else(|| view.ball_slim_meta.get(&cycle.ship_id).and_then(|m| m.char_id))
                        .or_else(|| {
                            ctx.db.with_snapshot(|s| {
                                s.characters
                                    .values()
                                    .find(|c| c.active_ship_id == cycle.ship_id)
                                    .map(|c| c.character_id)
                                    .or_else(|| s.items.get(&cycle.ship_id).map(|it| it.owner_id))
                            })
                        })
                        .or_else(|| {
                            view.ball_slim_meta
                                .get(&cycle.ship_id)
                                .and_then(|m| (m.owner_id > 0).then_some(m.owner_id))
                        });
                    if let Some(cid) = owner_char_id {
                        hook(sys_id, cid, cycle);
                    }
                }
            }
        }
        pre_removed_cycle
    } else {
        false
    };
    notify_wreck_salvaged_subscribers(ctx, sys_id, char_id, wreck_id).await;
    pre_removed_cycle
}

enum SalvageAttemptMode {
    ExplicitChanceAndRoll {
        chance_bonus_frac: f64,
        roll_unit: f64,
    },
    ModuleCycle {
        salvager_type_id_opt: Option<u32>,
        active_module_id_opt: Option<i64>,
    },
}

struct SalvageExecutionResult {
    wreck_type_id: u32,
    wreck_difficulty_bonus: f64,
    access_chance_pct: f64,
    roll_pct: f64,
    salvaged: bool,
    failure_reason_code: Option<&'static str>,
    yielded_materials: Vec<(u32, i32)>,
    cycle_pre_removed: bool,
}

async fn execute_salvage_attempt_shared(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    mode: SalvageAttemptMode,
) -> Result<SalvageExecutionResult, eve_proto::BridgeRpcError> {
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let (salvager_type_id_opt, active_module_id_opt, explicit_bonus_and_roll) = match mode {
        SalvageAttemptMode::ExplicitChanceAndRoll {
            chance_bonus_frac,
            roll_unit,
        } => {
            let Some(ref sys_handle) = sys_handle_opt else {
                return Err(target_not_in_space_error(format!(
                    "Ship {ship_id} not found in space"
                )));
            };
            let ship_ball = sys_handle
                .get_ball_snapshot(ship_id)
                .await
                .map_err(|e| target_not_in_space_error(format!("Query ship failed: {e}")))?
                .map(|(_, b)| b)
                .ok_or_else(|| target_not_in_space_error(format!("Ship {ship_id} not found in space")))?;
            let wreck_ball = sys_handle
                .get_ball_snapshot(wreck_id)
                .await
                .map_err(|e| target_not_in_space_error(format!("Query wreck failed: {e}")))?
                .map(|(_, b)| b)
                .ok_or_else(|| target_not_in_space_error(format!("Wreck {wreck_id} not found in space")))?;
            let max_salvage_range = ctx
                .get_or_rebuild_ship_fitting(char_id, ship_id)
                .ok()
                .and_then(|fit| {
                    fit.evaluated_modules
                        .values()
                        .filter(|ms| {
                            ctx.sde
                                .types
                                .get(&ms.type_id)
                                .is_some_and(|t| t.group_id == SALVAGER_MODULE_GROUP_ID)
                        })
                        .map(|ms| ms.get_attribute(eve_sde::attr_ids::MAX_RANGE, &ctx.sde))
                        .fold(None, |acc: Option<f64>, r| Some(acc.map_or(r, |a| a.max(r))))
                })
                .unwrap_or(LEGACY_SALVAGE_MAX_RANGE_M)
                .max(LEGACY_SALVAGE_MAX_RANGE_M);
            let dist = ship_ball.position.distance(wreck_ball.position);
            if dist > max_salvage_range {
                return Err(eve_proto::BridgeRpcError {
                    code: "TargetOutOfRange".into(),
                    message: format!("Wreck is {dist:.1} m away; salvager maximum range is 5,000 m"),
                    client_error: None,
                });
            }
            (None, None, Some((chance_bonus_frac, roll_unit)))
        }
        SalvageAttemptMode::ModuleCycle {
            salvager_type_id_opt,
            active_module_id_opt,
        } => (salvager_type_id_opt, active_module_id_opt, None),
    };

    let (wreck_type_id, wreck_ball_opt) = if explicit_bonus_and_roll.is_some() {
        validate_wreck_salvage_common_db_and_ball(ctx, sys_id, wreck_id, false).await?
    } else {
        validate_wreck_salvage_target(
            ctx,
            sys_id,
            char_id,
            ship_id,
            wreck_id,
            salvager_type_id_opt,
        )
        .await?
    };

    let wreck_difficulty_bonus = ctx
        .sde
        .types
        .get(&wreck_type_id)
        .and_then(|t| t.default_attributes.get(&ATTR_ACCESS_DIFFICULTY).copied())
        .unwrap_or(20.0);

    let (mod_access_bonus, extra_skill_bonus, rig_access_bonus, access_chance_pct, roll_pct, randomize_qty) =
        if let Some((bonus_frac, roll_u)) = explicit_bonus_and_roll {
            let pct = (0.20 + bonus_frac).clamp(0.05, 0.95) * 100.0;
            (pct, 0.0, 0.0, pct, roll_u * 100.0, false)
        } else {
            let fit_opt = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok();
            let dogma_salvager_state = fit_opt.as_ref().and_then(|fit| {
                if let Some(tid) = salvager_type_id_opt {
                    fit.evaluated_modules
                        .values()
                        .find(|ms| ms.type_id == tid)
                        .or_else(|| fit.evaluated_drones.values().find(|ds| ds.type_id == tid))
                } else {
                    fit.evaluated_drones.values().find(|ds| {
                        ds.type_id == SALVAGE_DRONE_TYPE_ID
                            || ds.base_attributes.contains_key(&ATTR_ACCESS_DIFFICULTY_BONUS)
                    })
                }
            });
            let has_dogma_skill = dogma_salvager_state.is_some_and(|st| {
                st.modifiers.iter().any(|m| {
                    m.source_item_id == i64::from(SALVAGING_SKILL_ID)
                        && m.target_attribute_id == ATTR_ACCESS_DIFFICULTY_BONUS
                })
            });
            let has_dogma_rig = dogma_salvager_state.is_some_and(|st| {
                st.modifiers.iter().any(|m| {
                    m.source_item_id != i64::from(SALVAGING_SKILL_ID)
                        && m.target_attribute_id == ATTR_ACCESS_DIFFICULTY_BONUS
                })
            });
            let mod_access_bonus = dogma_salvager_state
                .filter(|st| {
                    st.base_attributes.contains_key(&ATTR_ACCESS_DIFFICULTY_BONUS)
                        || st
                            .modifiers
                            .iter()
                            .any(|m| m.target_attribute_id == ATTR_ACCESS_DIFFICULTY_BONUS)
                })
                .map(|st| st.get_attribute(ATTR_ACCESS_DIFFICULTY_BONUS, &ctx.sde))
                .or_else(|| {
                    salvager_type_id_opt
                        .and_then(|tid| ctx.sde.types.get(&tid))
                        .and_then(|t| {
                            t.default_attributes
                                .get(&ATTR_ACCESS_DIFFICULTY_BONUS)
                                .copied()
                                .or_else(|| t.default_attributes.get(&ATTR_ACCESS_DIFFICULTY).copied())
                        })
                })
                .unwrap_or(3.0);

            let (real_salvaging_lv, legacy_salvaging_lv, rig_access_bonus) =
                ctx.db.with_snapshot(|snap| {
                    let sk_map = snap.skills.get(&char_id);
                    let sk_real = sk_map
                        .and_then(|m| m.get(&SALVAGING_SKILL_ID))
                        .map(|s| s.level as f64)
                        .unwrap_or(0.0);
                    let sk_legacy = sk_map
                        .and_then(|m| m.get(&LEGACY_SALVAGING_SKILL_ID))
                        .map(|s| s.level as f64)
                        .unwrap_or(0.0);
                    let rig_bonus: f64 = snap
                        .items
                        .items_in_location(ship_id)
                        .filter(|i| {
                            matches!(
                                i.flag,
                                InventoryFlag::RigSlot0
                                    | InventoryFlag::RigSlot1
                                    | InventoryFlag::RigSlot2
                            )
                        })
                        .filter_map(|i| ctx.sde.types.get(&i.type_id))
                        .filter_map(|t| {
                            t.default_attributes
                                .get(&ATTR_ACCESS_DIFFICULTY)
                                .copied()
                                .or_else(|| {
                                    (!has_dogma_rig)
                                        .then(|| {
                                            t.default_attributes
                                                .get(&ATTR_ACCESS_DIFFICULTY_BONUS)
                                                .copied()
                                        })
                                        .flatten()
                                })
                        })
                        .sum();
                    (sk_real, sk_legacy, rig_bonus)
                });
            let extra_skill_bonus = if has_dogma_skill {
                0.0
            } else if real_salvaging_lv > 0.0 {
                5.0 * real_salvaging_lv
            } else {
                5.0 * legacy_salvaging_lv
            };
            let access_chance_pct =
                mod_access_bonus + extra_skill_bonus + rig_access_bonus + wreck_difficulty_bonus;
            // DERIVED: Uniform [0.0, 100.0) salvager cycle roll drawn from `ctx.mechanic_rng`.
            let roll_pct = ctx.mechanic_rng.try_unit_f64().unwrap_or(0.10) * 100.0;
            (
                mod_access_bonus,
                extra_skill_bonus,
                rig_access_bonus,
                access_chance_pct,
                roll_pct,
                true,
            )
        };

    let subscriber = HomefrontSalvageSubscriber;
    let is_site_salvage = match subscriber.validate_access(
        ctx,
        char_id,
        sys_id,
        wreck_id,
        mod_access_bonus,
        extra_skill_bonus,
        rig_access_bonus,
    ) {
        Ok(matched) => matched,
        Err(err) => {
            let _ = &err;
            return Ok(SalvageExecutionResult {
                wreck_type_id,
                wreck_difficulty_bonus,
                access_chance_pct,
                roll_pct,
                salvaged: false,
                failure_reason_code: Some(match err.code.as_str() {
                    "GateNotEntered" => "GateNotEntered",
                    "InsufficientAccessChance" => "InsufficientAccessChance",
                    _ => "InvalidSalvageTarget",
                }),
                yielded_materials: Vec::new(),
                cycle_pre_removed: false,
            });
        }
    };

    if access_chance_pct <= 0.0 {
        return Ok(SalvageExecutionResult {
            wreck_type_id,
            wreck_difficulty_bonus,
            access_chance_pct,
            roll_pct,
            salvaged: false,
            failure_reason_code: Some("InsufficientAccessChance"),
            yielded_materials: Vec::new(),
            cycle_pre_removed: false,
        });
    }

    if roll_pct >= access_chance_pct {
        if explicit_bonus_and_roll.is_none() {
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(w) = snap.items.get_mut(&wreck_id) {
                    w.version += 1;
                }
            });
        }
        return Ok(SalvageExecutionResult {
            wreck_type_id,
            wreck_difficulty_bonus,
            access_chance_pct,
            roll_pct,
            salvaged: false,
            failure_reason_code: Some("CycleRollFailed"),
            yielded_materials: Vec::new(),
            cycle_pre_removed: false,
        });
    }

    let mut salvage_table = ctx
        .sde
        .salvage_materials_for_wreck(wreck_type_id, randomize_qty);
    if is_site_salvage {
        salvage_table.extend(subscriber.extra_salvage_loot());
    }
    let wreck_pos = wreck_ball_opt
        .as_ref()
        .map(|b| [b.position.x, b.position.y, b.position.z])
        .or_else(|| ctx.db.with_snapshot(|s| s.item_positions.get(&wreck_id).copied()))
        .unwrap_or([0.0, 0.0, 0.0]);
    let spawned_can_opt = commit_salvaged_wreck_inventory_and_notify(
        ctx,
        sys_id,
        char_id,
        ship_id,
        wreck_id,
        wreck_pos,
        &salvage_table,
    )
    .map_err(|err| match err {
        CommitSalvageError::Capacity {
            ship_cap,
            used_cargo,
            salvage_vol,
        } => crate::services::notify_emitters_skills_trade_godma::ship_hold_capacity_error(
            InventoryFlag::Cargo as u16,
            ship_cap,
            used_cargo,
            salvage_vol,
        ),
        CommitSalvageError::WreckMissing => target_not_in_space_error(format!(
            "Target wreck {wreck_id} no longer exists in solar system {sys_id}"
        )),
        CommitSalvageError::Wal(message) => {
            <eve_proto::BridgeRpcError as eve_db::FromWalError>::from_wal_error(message)
        }
    })?;

    let cycle_pre_removed = finalize_salvaged_wreck_ball(
        ctx,
        sys_handle_opt.as_ref(),
        sys_id,
        char_id,
        ship_id,
        wreck_id,
        wreck_pos,
        spawned_can_opt,
        active_module_id_opt,
    )
    .await;

    Ok(SalvageExecutionResult {
        wreck_type_id,
        wreck_difficulty_bonus,
        access_chance_pct,
        roll_pct,
        salvaged: true,
        failure_reason_code: None,
        yielded_materials: salvage_table,
        cycle_pre_removed,
    })
}

/// Legacy wreck salvaging helper delegating through the shared salvage validation and execution core (`CMB-27`).
pub async fn attempt_salvage_wreck(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_item_id: i64,
    salvager_access_bonus: f64,
    roll_u: f64,
) -> Result<SalvageOutcome, String> {
    let out = execute_salvage_attempt_shared(
        ctx,
        sys_id,
        char_id,
        ship_id,
        wreck_item_id,
        SalvageAttemptMode::ExplicitChanceAndRoll {
            chance_bonus_frac: salvager_access_bonus,
            roll_unit: roll_u,
        },
    )
    .await
    .map_err(|err| match err.code.as_str() {
        "NotEnoughCargoSpace" => "NotEnoughCargoSpace".to_string(),
        "SalvageTooMuchLootBody" => "SalvageTooMuchLootBody".to_string(),
        "InvalidSalvageTarget" => "InvalidSalvageTarget".to_string(),
        "TargetNotInSpace" => {
            if err.message.contains("not found in space") {
                err.message
            } else {
                "Wreck no longer exists".to_string()
            }
        }
        "TargetOutOfRange" => err.message,
        _ => err.message,
    })?;

    if out.salvaged {
        let types = out.yielded_materials.iter().map(|&(t, _)| t).collect();
        let quantities = out.yielded_materials.iter().map(|&(_, q)| q).collect();
        Ok(SalvageOutcome::Success {
            yielded_salvage_type_ids: types,
            yielded_quantities: quantities,
        })
    } else {
        Ok(SalvageOutcome::Failed {
            reason: "Salvager cycle failed to extract materials",
        })
    }
}

fn record_wreck_salvage_progression(ctx: &ServerContext, sys_id: u32, char_id: i64) {
    crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(
        ctx,
        char_id,
        &["SalvageWrecks", "SalvageMaterials"],
        1,
        Some(sys_id as i64),
    );
    crate::quasar_gateway::isolate_side_effect("combat.drones_salvage_tractor.career_salvage", || {
        crate::services::quasar_career_goals::record_career_sub_kind(
            ctx,
            char_id,
            "salvage",
            None,
            1,
        );
    });
}

async fn validate_wreck_salvage_common_db_and_ball(
    ctx: &ServerContext,
    sys_id: u32,
    wreck_id: i64,
    require_wreck_type: bool,
) -> Result<(u32, Option<Ball>), eve_proto::BridgeRpcError> {
    use eve_proto::BridgeRpcError;
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let wreck_ball_opt = if let Some(ref h) = sys_handle_opt {
        h.get_ball_snapshot(wreck_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b)
    } else {
        None
    };
    let (wreck_type_id, loot_volume) = ctx.db.with_snapshot(|snap| {
        let Some(it) = snap.items.get(&wreck_id) else {
            return Err(target_not_in_space_error(format!(
                "Target wreck {wreck_id} does not exist"
            )));
        };
        if it.location_id != sys_id as i64 {
            return Err(target_not_in_space_error(format!(
                "Target {wreck_id} is not in solar system {sys_id}"
            )));
        }
        if crate::services::pve_dungeon_runtime_hooks::is_owned_dungeon_object_any_sys_in_snap(
            snap,
            wreck_id,
        ) {
            let msg = format!("Target {wreck_id} is a dungeon object and cannot be salvaged");
            return Err(BridgeRpcError::with_client_error(
                "InvalidSalvageTarget",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        }
        if require_wreck_type {
            let is_wreck = it.type_id == DEFAULT_NPC_WRECK_TYPE_ID
                || ctx
                    .sde
                    .types
                    .get(&it.type_id)
                    .is_some_and(|t| t.group_id == WRECK_GROUP_ID);
            if !is_wreck {
                return Err(BridgeRpcError {
                    code: "InvalidSalvageTarget".into(),
                    message: format!(
                        "Target {wreck_id} (type {}) is not a salvageable wreck",
                        it.type_id
                    ),
                    client_error: None,
                });
            }
        }
        let vol: f64 = snap
            .items
            .items_in_location(wreck_id)
            .map(|i| {
                crate::services::fitting_containers_ships::effective_item_unit_volume(&ctx.sde, i)
                    * (i.quantity.max(1) as f64)
            })
            .sum();
        Ok((it.type_id, vol))
    })?;

    let can_capacity = ctx
        .sde
        .types
        .get(&CARGO_CONTAINER_TYPE_ID)
        .map(|t| t.capacity)
        .filter(|&c| c > 0.0 && c <= CARGO_CONTAINER_MAX_CAPACITY_M3)
        .unwrap_or(CARGO_CONTAINER_MAX_CAPACITY_M3);
    if loot_volume > can_capacity + 1e-4 {
        return Err(BridgeRpcError {
            code: "SalvageTooMuchLootBody".into(),
            message: format!(
                "Salvaging wreck {wreck_id} failed: SalvageTooMuchLootBody ({loot_volume:.1} m³ exceeds cargo container capacity {can_capacity:.1} m³)"
            ),
            client_error: None,
        });
    }
    Ok((wreck_type_id, wreck_ball_opt))
}

/// Validates that `wreck_id` is a salvageable wreck in `sys_id`, within jetcan loot capacity, and within salvager/drone range.
pub async fn validate_wreck_salvage_target(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    salvager_type_id_opt: Option<u32>,
) -> Result<(u32, Option<Ball>), eve_proto::BridgeRpcError> {
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let (wreck_type_id, wreck_ball_opt) =
        validate_wreck_salvage_common_db_and_ball(ctx, sys_id, wreck_id, true).await?;

    if let Some(salvager_tid) = salvager_type_id_opt {
        if let Some(ref sys_handle) = sys_handle_opt {
            if let (Some((_, sb)), Some(ref wb)) = (
                sys_handle.get_ball_snapshot(ship_id).await.ok().flatten(),
                &wreck_ball_opt,
            ) {
                let eval_mod_range = ctx
                    .get_or_rebuild_ship_fitting(char_id, ship_id)
                    .ok()
                    .and_then(|fit| {
                        fit.evaluated_modules
                            .values()
                            .filter(|ms| ms.type_id == salvager_tid)
                            .map(|ms| ms.get_attribute(eve_sde::attr_ids::MAX_RANGE, &ctx.sde))
                            .fold(None, |acc: Option<f64>, r| Some(acc.map_or(r, |a| a.max(r))))
                    })
                    .filter(|&v| v > 0.0);
                let max_mod_range = eval_mod_range
                    .or_else(|| {
                        ctx.sde
                            .types
                            .get(&salvager_tid)
                            .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::MAX_RANGE).copied())
                    })
                    .unwrap_or(SALVAGER_MODULE_MIN_RANGE_M)
                    .max(SALVAGER_MODULE_MIN_RANGE_M);
                let dist = (sb.position.distance(wb.position) - sb.radius - wb.radius).max(0.0);
                if dist > max_mod_range {
                    return Err(eve_proto::BridgeRpcError::target_out_of_range(
                        crate::services::inventory_fitting::fitting_dogma_im::resolve_target_display_name(ctx, wreck_id),
                        salvager_tid as i64,
                        dist,
                        format!(
                            "Wreck {wreck_id} is {dist:.1} m away (exceeds salvager module range {max_mod_range:.1} m)"
                        ),
                    ));
                }
            }
        }
    } else {
        let Some(ref wb) = wreck_ball_opt else {
            return Err(target_not_in_space_error(format!(
                "Target wreck {wreck_id} is not in space in solar system {sys_id}"
            )));
        };
        if let Some(ref sys_handle) = sys_handle_opt {
            if let Some((_, sb)) = sys_handle.get_ball_snapshot(ship_id).await.ok().flatten() {
                let max_drone_range =
                    crate::services::combat_crimewatch::compute_drone_control_range(ctx, char_id, ship_id)
                        .max(SALVAGE_DRONE_MIN_RANGE_M);
                let dist = sb.position.distance(wb.position);
                if dist > max_drone_range {
                    return Err(eve_proto::BridgeRpcError::target_out_of_range(
                        crate::services::inventory_fitting::fitting_dogma_im::resolve_target_display_name(ctx, wreck_id),
                        0,
                        dist,
                        format!(
                            "Wreck {wreck_id} is {dist:.1} m away (exceeds salvage drone range {max_drone_range:.1} m)"
                        ),
                    ));
                }
            }
        }
    }
    Ok((wreck_type_id, wreck_ball_opt))
}

/// Core wreck salvaging cycle shared by Salvager modules (`25861`/`30836`) and Salvage Drones (`32787`)
/// (`feat:modules.salvager`, `feat:combat.wreck-size-salvage-difficulty`, `feat:drones.salvage-drones`, `feat:lifecycle.wreck-salvage_with_loot`).
pub async fn execute_wreck_salvage_cycle(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    salvager_type_id_opt: Option<u32>,
) -> Result<eve_proto::PyRep, eve_proto::BridgeRpcError> {
    execute_wreck_salvage_cycle_for_module(
        ctx,
        sys_id,
        char_id,
        ship_id,
        wreck_id,
        salvager_type_id_opt,
        None,
    )
    .await
    .map(|(rep, _)| rep)
}

/// Core wreck salvaging cycle with optional active repeating `module_id` so `SalvageEnd` can
/// cleanly pre-remove its `ActiveModuleCycle` before `remove_ball` and flush `RemoveBall` prior
/// to module deactivation notifications (`#1361`). Returns `(result_keyval, cycle_pre_removed)`.
pub(crate) async fn execute_wreck_salvage_cycle_for_module(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    salvager_type_id_opt: Option<u32>,
    active_module_id_opt: Option<i64>,
) -> Result<(eve_proto::PyRep, bool), eve_proto::BridgeRpcError> {
    use eve_proto::PyRep;
    let res = execute_salvage_attempt_shared(
        ctx,
        sys_id,
        char_id,
        ship_id,
        wreck_id,
        SalvageAttemptMode::ModuleCycle {
            salvager_type_id_opt,
            active_module_id_opt,
        },
    )
    .await?;

    if !res.salvaged {
        let mut fields = vec![
            ("wreckID", PyRep::Integer(wreck_id)),
            ("wreckTypeID", PyRep::Integer(res.wreck_type_id as i64)),
            ("wreckDifficultyBonus", PyRep::Real(res.wreck_difficulty_bonus)),
            ("accessChancePct", PyRep::Real(res.access_chance_pct)),
        ];
        if res.failure_reason_code == Some("CycleRollFailed") {
            fields.push(("rollPct", PyRep::Real(res.roll_pct)));
        }
        fields.push(("salvaged", PyRep::Bool(false)));
        fields.push((
            "reason",
            PyRep::String(res.failure_reason_code.unwrap_or("CycleRollFailed").into()),
        ));
        return Ok((PyRep::keyval(fields), false));
    }

    let yielded_type_ids: Vec<i64> = res
        .yielded_materials
        .into_iter()
        .map(|(t, _)| t as i64)
        .collect();
    Ok((
        PyRep::keyval([
            ("wreckID", PyRep::Integer(wreck_id)),
            ("wreckTypeID", PyRep::Integer(res.wreck_type_id as i64)),
            ("wreckDifficultyBonus", PyRep::Real(res.wreck_difficulty_bonus)),
            ("accessChancePct", PyRep::Real(res.access_chance_pct)),
            ("salvaged", PyRep::Bool(true)),
            (
                "salvageTypeIDs",
                PyRep::List(yielded_type_ids.into_iter().map(PyRep::Integer).collect()),
            ),
        ]),
        res.cycle_pre_removed,
    ))
}

/// Auto-repeating Salvager module (`effectSalvaging`) / Salvage Drone (`CmdSalvage`) cycle execution:
/// executes a single salvage cycle with capacitor check/consumption and, on `CycleRollFailed`,
/// schedules the next cycle attempt through the `SystemActor` `auto_repeat` module cycle timer
/// instead of running synchronous multi-cycle rolls in one call.
pub async fn execute_wreck_salvage_auto_repeat(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    salvager_type_id_opt: Option<u32>,
) -> Result<eve_proto::PyRep, eve_proto::BridgeRpcError> {
    execute_wreck_salvage_cycle_scheduled(
        ctx,
        sys_id,
        char_id,
        ship_id,
        wreck_id,
        None,
        salvager_type_id_opt,
        true,
    )
    .await
}

/// Executes one timed salvage attempt (checking & deducting module capacitor) and optionally
/// queues the next `ActiveModuleCycle` (`auto_repeat`) when `reason == "CycleRollFailed"`.
#[allow(clippy::too_many_arguments)]
pub async fn execute_wreck_salvage_cycle_scheduled(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    wreck_id: i64,
    module_item_id_opt: Option<i64>,
    salvager_type_id_opt: Option<u32>,
    schedule_repeat_on_fail: bool,
) -> Result<eve_proto::PyRep, eve_proto::BridgeRpcError> {
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let mod_type_id = salvager_type_id_opt.unwrap_or(32787);
    let mod_sde = ctx.sde.types.get(&mod_type_id);
    let eval_state_opt = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .ok()
        .and_then(|fit| {
            module_item_id_opt
                .and_then(|mid| fit.module_state(mid, &ctx.sde))
                .or_else(|| {
                    fit.evaluated_modules
                        .values()
                        .find(|ms| ms.type_id == mod_type_id)
                        .cloned()
                })
                .or_else(|| {
                    fit.evaluated_drones
                        .values()
                        .find(|ds| ds.type_id == mod_type_id)
                        .cloned()
                })
        });
    let cap_cost = eval_state_opt
        .as_ref()
        .filter(|st| {
            st.base_attributes
                .contains_key(&eve_sde::attr_ids::CAPACITOR_NEED)
                || st
                    .modifiers
                    .iter()
                    .any(|m| m.target_attribute_id == eve_sde::attr_ids::CAPACITOR_NEED)
        })
        .map(|st| st.get_attribute(eve_sde::attr_ids::CAPACITOR_NEED, &ctx.sde))
        .or_else(|| {
            mod_sde.and_then(|t| {
                t.default_attributes
                    .get(&eve_sde::attr_ids::CAPACITOR_NEED)
                    .copied()
            })
        })
        .unwrap_or(0.0)
        .max(0.0);
    let duration_s = (eval_state_opt
        .as_ref()
        .map(|st| st.get_attribute(73, &ctx.sde))
        .filter(|&v| v > 0.0)
        .or_else(|| mod_sde.and_then(|t| t.default_attributes.get(&73).copied()))
        .unwrap_or(10_000.0)
        / 1_000.0)
        .max(1.0);

    if cap_cost > 0.0 {
        if let Some(ref sys_handle) = sys_handle_opt {
            if let Ok(Some(cs)) = sys_handle.get_combat_state(ship_id).await {
                if cs.capacitor + 1e-6 < cap_cost {
                    return Err(eve_proto::BridgeRpcError::not_enough_capacitor(
                        Some(ship_id),
                        mod_sde.map_or("Salvager", |t| t.name.as_str()),
                        cap_cost,
                        cs.capacitor,
                        format!(
                            "Ship {ship_id} lacks capacitor ({:.1}/{:.1} GJ) to cycle salvager",
                            cs.capacitor, cap_cost
                        ),
                    ));
                }
                let _ = sys_handle
                    .set_capacitor(ship_id, (cs.capacitor - cap_cost).max(0.0))
                    .await;
            }
        }
    }

    let rep =
        execute_wreck_salvage_cycle(ctx, sys_id, char_id, ship_id, wreck_id, salvager_type_id_opt)
            .await?;

    let is_roll_failed = rep.dict_get("salvaged").and_then(|v| v.as_bool()) == Some(false)
        && rep.dict_get("reason").and_then(|v| v.as_str()) == Some("CycleRollFailed");
    if schedule_repeat_on_fail && is_roll_failed {
        if let Some(ref sys_handle) = sys_handle_opt {
            let resolved_mod_id = module_item_id_opt.unwrap_or(wreck_id);
            if !sys_handle.has_active_module_cycle_sync(ship_id, resolved_mod_id) {
                let _ = sys_handle
                    .add_module_cycle(crate::system_actor::ActiveModuleCycle {
                        ship_id,
                        module_id: resolved_mod_id,
                        module_type_id: mod_type_id,
                        owner_char_id: Some(char_id),
                        effect_name: "effectSalvaging".to_string(),
                        target_id: Some(wreck_id),
                        repeat: 1000,
                        duration_s,
                        elapsed_s: 0.0,
                        cap_need_per_cycle: cap_cost,
                        ..Default::default()
                    })
                    .await;
            }
        }
    }

    Ok(rep)
}

/// Simulates a tractor beam pull on a wreck towards the player ship:
/// - Maximum tractor range: 20,000 m.
/// - Tractor pull speed: 500 m/s.
/// - Stop distance: 1,200 m (so ship can easily loot/salvage).
/// Returns `(new_wreck_position, has_arrived)`.
pub fn step_tractor_beam(
    wreck_pos: DVec3,
    ship_pos: DVec3,
    tractor_velocity: f64,
    dt_sec: f64,
) -> (DVec3, bool) {
    let delta = ship_pos - wreck_pos;
    let dist = delta.length();
    let stop_distance = 1_200.0;

    if dist <= stop_distance {
        return (wreck_pos, true);
    }

    let dir = delta.normalize_or_zero();
    let travel = (tractor_velocity * dt_sec).min(dist - stop_distance);
    let new_pos = wreck_pos + dir * travel;
    let arrived = (ship_pos - new_pos).length() <= stop_distance + 1.0;
    (new_pos, arrived)
}

/// Validates combat drone bandwidth requirements against a ship's Dogma bandwidth limit.
/// Max 5 active combat drones, total bandwidth <= ship `droneBandwidth` attribute.
pub fn validate_drone_bandwidth(
    ctx: &ServerContext,
    ship_id: i64,
    requested_drone_type_ids: &[u32],
    currently_active_drone_type_ids: &[u32],
) -> Result<f64, String> {
    let total_count = requested_drone_type_ids.len() + currently_active_drone_type_ids.len();
    if total_count > 5 {
        return Err(format!(
            "Cannot control more than 5 active drones simultaneously (requested {total_count})"
        ));
    }

    let (ship_type_id, owner_id) = ctx
        .db
        .with_snapshot(|snap| snap.items.get(&ship_id).map(|s| (s.type_id, s.owner_id)))
        .ok_or_else(|| format!("Ship {ship_id} not found"))?;

    let sde_default_bw = ctx
        .sde
        .types
        .get(&ship_type_id)
        .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::DRONE_BANDWIDTH).copied());
    let fit_opt = if owner_id > 0 {
        let mut fit = ctx.get_or_rebuild_ship_fitting(owner_id, ship_id).ok();
        if let Some(ref f) = fit {
            if f.ship
                .base_attributes
                .get(&eve_sde::attr_ids::DRONE_BANDWIDTH)
                .copied()
                != sde_default_bw
            {
                ctx.invalidate_ship_fitting(ship_id);
                fit = ctx.get_or_rebuild_ship_fitting(owner_id, ship_id).ok();
            }
        }
        fit
    } else {
        None
    };

    let ship_bandwidth = if let Some(ref fit) = fit_opt {
        let has_bw = fit
            .ship
            .base_attributes
            .contains_key(&eve_sde::attr_ids::DRONE_BANDWIDTH)
            || fit
                .ship
                .modifiers
                .iter()
                .any(|m| m.target_attribute_id == eve_sde::attr_ids::DRONE_BANDWIDTH);
        if has_bw {
            fit.ship
                .get_attribute(eve_sde::attr_ids::DRONE_BANDWIDTH, &ctx.sde)
        } else {
            sde_default_bw.unwrap_or(25.0)
        }
    } else {
        sde_default_bw.unwrap_or(25.0)
    };

    let mut required_bandwidth = 0.0;
    for &dtid in currently_active_drone_type_ids.iter().chain(requested_drone_type_ids) {
        let drone_bw = fit_opt
            .as_ref()
            .and_then(|fit| {
                fit.evaluated_drones
                    .values()
                    .find(|d| d.type_id == dtid)
                    .filter(|d| {
                        d.base_attributes
                            .contains_key(&eve_sde::attr_ids::DRONE_BANDWIDTH_USED)
                    })
                    .map(|d| d.get_attribute(eve_sde::attr_ids::DRONE_BANDWIDTH_USED, &ctx.sde))
            })
            .or_else(|| {
                ctx.sde.types.get(&dtid).and_then(|t| {
                    t.default_attributes
                        .get(&eve_sde::attr_ids::DRONE_BANDWIDTH_USED)
                        .copied()
                })
            })
            .unwrap_or(5.0); // Light combat drones default to 5 Mbit/s
        required_bandwidth += drone_bw;
    }

    if required_bandwidth > ship_bandwidth + 1e-4 {
        return Err(format!(
            "Insufficient drone bandwidth: required {:.1} Mbit/s, ship maximum is {:.1} Mbit/s",
            required_bandwidth, ship_bandwidth
        ));
    }

    Ok(ship_bandwidth - required_bandwidth)
}

/// State of an active combat drone in space.
#[derive(Debug, Clone)]
pub struct ActiveDrone {
    pub ball_id: i64,
    pub drone_item_id: i64,
    pub type_id: u32,
    pub owner_char_id: i64,
    pub parent_ship_id: i64,
    pub target_id: Option<i64>,
    pub dps: f64,
}

/// Drone Controller managing launch, attack orders, and recall into DroneBay.
#[derive(Debug, Default)]
pub struct DroneController {
    pub active_drones: HashMap<i64, ActiveDrone>,
}

impl DroneController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Launches specified drone items from ship's `DroneBay` into space balls.
    pub async fn launch_drones(
        &mut self,
        ctx: &ServerContext,
        sys_id: u32,
        char_id: i64,
        ship_id: i64,
        drone_item_ids: &[i64],
    ) -> Result<Vec<i64>, String> {
        let sys_handle = ctx
            .systems
            .get_handle(sys_id)
            .ok_or_else(|| format!("System {sys_id} is not active"))?;
        let ship_pos = sys_handle
            .get_ball_snapshot(ship_id)
            .await
            .map_err(|e| format!("Query ship failed: {e}"))?
            .map(|(_, b)| b.position)
            .unwrap_or(DVec3::ZERO);

        let active_types: Vec<u32> = self.active_drones.values().map(|d| d.type_id).collect();

        let drone_items: Vec<(i64, u32)> = ctx.db.with_snapshot(|snap| {
            let mut list = Vec::new();
            for &did in drone_item_ids {
                let item = snap
                    .items
                    .get(&did)
                    .ok_or_else(|| format!("Drone item {did} not found in inventory"))?;
                if item.owner_id != char_id || item.location_id != ship_id {
                    return Err(format!("Drone item {did} is not in ship's drone bay"));
                }
                list.push((did, item.type_id));
            }
            Ok::<_, String>(list)
        })?;

        let req_types: Vec<u32> = drone_items.iter().map(|&(_, tid)| tid).collect();
        validate_drone_bandwidth(ctx, ship_id, &req_types, &active_types)?;

        let mut fit_opt = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok();
        let mut spawned_ball_ids = Vec::new();

        for (idx, (item_id, type_id)) in drone_items.into_iter().enumerate() {
            if let Some(ref mut f) = fit_opt {
                if !f.drones.iter().any(|&(id, _)| id == item_id) {
                    f.add_drone(item_id, type_id, &ctx.sde);
                }
            }
            let d_state_opt = fit_opt
                .as_ref()
                .and_then(|f| f.drone_state(item_id, &ctx.sde));
            let max_vel = d_state_opt
                .as_ref()
                .map(|ds| ds.get_attribute(37, &ctx.sde))
                .filter(|&v| v > 0.0)
                .unwrap_or(800.0);
            let eval_dps = d_state_opt
                .as_ref()
                .and_then(|ds| {
                    let raw = ds.get_attribute(114, &ctx.sde)
                        + ds.get_attribute(116, &ctx.sde)
                        + ds.get_attribute(117, &ctx.sde)
                        + ds.get_attribute(118, &ctx.sde);
                    let mult = ds.get_attribute(64, &ctx.sde).max(1.0);
                    let rof_s = (ds.get_attribute(51, &ctx.sde) / 1_000.0).max(1.0);
                    (raw > 0.0).then_some((raw * mult) / rof_s)
                })
                .unwrap_or(18.0);

            let ball_id = ctx.db.with_mut_snapshot(|snap| {
                snap.next_entity_id += 1;
                let bid = snap.next_entity_id;
                // Move item location to space
                if let Some(i) = snap.items.get_mut(&item_id) {
                    i.location_id = sys_id as i64;
                    i.flag = InventoryFlag::None;
                    i.version += 1;
                }
                bid
            });

            let offset = DVec3::new(
                ((idx as f64) * 100.0).cos() * 50.0,
                0.0,
                ((idx as f64) * 100.0).sin() * 50.0,
            );
            let d_pos = ship_pos + offset;

            let ball = Ball {
                id: ball_id,
                type_id,
                position: d_pos,
                velocity: DVec3::ZERO,
                max_velocity: max_vel,
                inertia: 0.5,
                mass: 10_000.0,
                radius: 10.0,
                speed_fraction: 1.0,
                mode: MovementMode::Stop,
            };

            let (pilot_corp_id, pilot_alliance_id) = ctx
                .db
                .get_character(char_id)
                .map(|ch| (ch.corporation_id, ch.alliance_id.unwrap_or(-1)))
                .unwrap_or((-1, -1));
            let sde_t = ctx.sde.types.get(&type_id);
            let drone_meta = eve_destiny::SlimItemMeta {
                group_id: sde_t.map(|t| t.group_id).unwrap_or(100),
                category_id: sde_t.map(|t| t.category_id).unwrap_or(18),
                owner_id: char_id,
                char_id: None,
                corp_id: pilot_corp_id,
                alliance_id: pilot_alliance_id,
                security_status: 0.0,
                is_cloaked: false,
                name: sde_t.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                ..Default::default()
            };
            let _ = sys_handle
                .spawn_ball_with_meta(ball, ctx.build_type_combat_state(type_id), drone_meta)
                .await;

            let active = ActiveDrone {
                ball_id,
                drone_item_id: item_id,
                type_id,
                owner_char_id: char_id,
                parent_ship_id: ship_id,
                target_id: None,
                dps: eval_dps,
            };

            self.active_drones.insert(ball_id, active);
            spawned_ball_ids.push(ball_id);
        }

        Ok(spawned_ball_ids)
    }

    /// Orders active drones to engage a hostile target.
    pub async fn engage_target(
        &mut self,
        ctx: &ServerContext,
        sys_id: u32,
        target_ball_id: i64,
    ) -> Result<usize, String> {
        let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
            return Ok(0);
        };
        let mut count = 0;

        for drone in self.active_drones.values_mut() {
            drone.target_id = Some(target_ball_id);
            let _ = sys_handle
                .set_movement_mode(
                    drone.ball_id,
                    MovementMode::Orbit {
                        target_id: target_ball_id,
                        range: 1_000.0,
                    },
                )
                .await;

            // Apply drone damage
            let quarter = drone.dps * 0.25;
            let dmg = DamageVector {
                em: quarter,
                thermal: quarter,
                kinetic: quarter,
                explosive: quarter,
            };
            let _ = sys_handle.apply_damage(target_ball_id, dmg).await;
            count += 1;
        }

        Ok(count)
    }

    /// Recalls active drones into the ship's `DroneBay`.
    pub async fn recall_drones(
        &mut self,
        ctx: &ServerContext,
        sys_id: u32,
        ship_id: i64,
    ) -> Result<Vec<i64>, String> {
        let sys_handle_opt = ctx.systems.get_handle(sys_id);
        let mut recalled = Vec::new();

        let drone_entries: Vec<ActiveDrone> = self
            .active_drones
            .values()
            .filter(|d| d.parent_ship_id == ship_id)
            .cloned()
            .collect();

        for drone in drone_entries {
            self.active_drones.remove(&drone.ball_id);
            if let Some(ref sys_handle) = sys_handle_opt {
                let _ = sys_handle.remove_ball(drone.ball_id).await;
            }

            ctx.db.with_mut_snapshot(|snap| {
                if let Some(item) = snap.items.get_mut(&drone.drone_item_id) {
                    item.location_id = ship_id;
                    item.flag = InventoryFlag::DroneBay;
                    item.version += 1;
                }
            });

            recalled.push(drone.drone_item_id);
        }

        Ok(recalled)
    }

    /// Orders active combat drones to return and orbit their parent ship (`feat:drones.return-orbit`).
    pub async fn return_and_orbit(
        &mut self,
        ctx: &ServerContext,
        sys_id: u32,
        ship_id: i64,
    ) -> Result<usize, String> {
        let sys_handle_opt = ctx.systems.get_handle(sys_id);
        let mut count = 0;

        for drone in self.active_drones.values_mut() {
            if drone.parent_ship_id == ship_id {
                if let Some(ref sys_handle) = sys_handle_opt {
                    drone.target_id = None;
                    let _ = sys_handle
                        .set_movement_mode(
                            drone.ball_id,
                            MovementMode::Orbit {
                                target_id: ship_id,
                                range: 1_000.0,
                            },
                        )
                        .await;
                    count += 1;
                }
            }
        }

        Ok(count)
    }
}

#[cfg(test)] #[path = "drones_salvage_tractor_unit_tests.rs"]
mod drones_salvage_tractor_unit_tests;

#[cfg(test)]
#[path = "drones_salvage_tractor_edges_tests.rs"]
mod drones_salvage_tractor_edges_tests;

