//! `space` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use std::sync::Arc;

use eve_db::lock_rank::AnyRwLock;

use crate::router::notify_registry::{OnMoonScanComplete, OnRemoveMoonProbe, OnScanNoMaterials};
use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::service_layer_bundle::{
    ClockAdvanceContext, ContextClockAdvanceHook, ContextLifecycleHook, ContextSessionSyncHook,
    ContextShipGangBurstHook, ContextTickHook, ServiceLayerBundle,
};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};
use crate::router::ServerContext;

/// Compiled RPC modules owned by the `space` family (combat, space navigation, and ship fitting).
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "services/pvp_filament_mgr.rs",
        rpcs: crate::services::pvp_filament_mgr::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_module_cycles.rs",
        rpcs: crate::services::inventory_fitting::fitting_module_cycles::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_dogma_ops.rs",
        rpcs: crate::services::inventory_fitting::fitting_dogma_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_mgr_service.rs",
        rpcs: crate::services::inventory_fitting::fitting_mgr_service::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_saved_multifit.rs",
        rpcs: crate::services::inventory_fitting::fitting_saved_multifit::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_fighters.rs",
        rpcs: crate::services::combat_crimewatch::combat_fighters::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_npcs_drones.rs",
        rpcs: crate::services::combat_crimewatch::combat_npcs_drones::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_entity_mining.rs",
        rpcs: crate::services::space_entity_mining::RPCS,
    },
    CompiledRpcModule {
        file: "services/crimewatch_bounty.rs",
        rpcs: crate::services::combat_crimewatch::crimewatch_bounty::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_wrecks_killmails.rs",
        rpcs: crate::services::combat_crimewatch::combat_wrecks_killmails::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_dogma_im.rs",
        rpcs: crate::services::inventory_fitting::fitting_dogma_im::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_ships_mastery.rs",
        rpcs: crate::services::inventory_fitting::fitting_ships_mastery::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_containers_ships_ops.rs",
        rpcs: crate::services::inventory_fitting::fitting_containers_ships_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_cyno_filaments.rs",
        rpcs: crate::services::space_destiny::space_cyno_filaments::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_destiny.rs",
        rpcs: crate::services::space_destiny::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_conduit_jump.rs",
        rpcs: crate::services::inventory_fitting::fitting_cyno_portal::fitting_conduit_jump::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_mining_lasers.rs",
        rpcs: crate::services::inventory_fitting::fitting_mining_lasers::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_scanners_superweapons.rs",
        rpcs: crate::services::inventory_fitting::fitting_scanners_superweapons::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_entity_ops.rs",
        rpcs: crate::services::space_entity_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_warp_jump.rs",
        rpcs: crate::services::space_destiny::space_warp_jump::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_probe_scanning.rs",
        rpcs: crate::services::space_destiny::space_docking_cloaking::space_probe_scanning::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_crimewatch.rs",
        rpcs: crate::services::combat_crimewatch::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_legacy_ess.rs",
        rpcs: crate::services::combat_crimewatch::combat_legacy_ess::RPCS,
    },
    CompiledRpcModule {
        file: "services/crimewatch_timers.rs",
        rpcs: crate::services::combat_crimewatch::crimewatch_timers::RPCS,
    },
    CompiledRpcModule {
        file: "services/shipcaster_ops.rs",
        rpcs: crate::services::shipcaster_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/mining_advanced.rs",
        rpcs: crate::services::mining_advanced::RPCS,
    },
    CompiledRpcModule {
        file: "services/mining_compression.rs",
        rpcs: crate::services::mining_advanced::mining_compression::RPCS,
    },
    CompiledRpcModule {
        file: "services/mining_sites.rs",
        rpcs: crate::services::mining_sites::RPCS,
    },
    CompiledRpcModule {
        file: "services/inventory_stacking_ops.rs",
        rpcs: crate::services::inventory_stacking::inventory_stacking_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/inventory_bound.rs",
        rpcs: crate::services::inventory_bound::RPCS,
    },
    CompiledRpcModule {
        file: "services/inventory_fitting_rpc.rs",
        rpcs: crate::services::inventory_fitting_rpc::RPCS,
    },
];

/// RPC family descriptor for `space`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "space",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `space` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[];

/// Slash-command family descriptor for `space`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "space",
    commands: SLASH_COMMANDS,
};

fn register_world_sim_pve_content_providers(ctx: &ServerContext) {
    if let Err(err) = crate::services::pve_content_providers::register_default_pve_content_providers(
        &ctx.systems,
        Arc::clone(&ctx.sde),
        Arc::clone(&ctx.db),
        Arc::clone(&ctx.mechanic_rng),
    ) {
        tracing::warn!(error = %err, "Failed to register default Track-2 content providers");
    }
}

fn install_world_sim_npc_death_hook(ctx: &ServerContext) {
    let npc_ctx_w = ctx.downgrade();
    ctx.systems.set_npc_death_hook(Arc::new(move |sys_id, npc_id, killer_opt| {
        let ctx_w = npc_ctx_w.clone();
        Box::pin(async move {
            let Some(ctx) = ctx_w.upgrade() else { return; };
            if crate::services::pve_dungeon_runtime_hooks::is_destructible_dungeon_object(&ctx, sys_id, npc_id) {
                let _ = crate::combat::death_pipeline::on_ball_destroyed(&ctx, sys_id, npc_id, killer_opt, glam::DVec3::ZERO).await;
                return;
            }
            let is_capsuleer_or_corp_ship =
                !crate::services::combat_crimewatch::has_extended_npc(&ctx, sys_id, npc_id)
                    && ctx.db.with_snapshot(|snap| {
                crate::combat::death_pipeline::resolve_capsuleer_ship_char_in_snap(snap, &ctx.sde, npc_id).is_some()
                    || crate::combat::death_pipeline::resolve_corp_ship_owner_in_snap(snap, &ctx.sde, npc_id).is_some()
            });
            if is_capsuleer_or_corp_ship {
                return;
            }
            let sys = &ctx.systems;
            let db = &ctx.db;
            let sde = &ctx.sde;
            let tx = &ctx.notify_tx;
            let pw_any: Option<&dyn AnyRwLock<_>> = Some(&*ctx.pending_notifications);
            let inc = crate::services::pve_incursion_sites::on_incursion_boss_destroyed_core(sys, db, sde, sys_id, npc_id, killer_opt).await;
            if let Some(Ok(r)) = &inc {
                crate::services::pve_incursion_sites::notify_incursion_site_completed(&ctx.quasar_gateway, db, sys_id, r);
                crate::router::binding::binding_helpers::emit_incursion_completion_combat_notifications(
                    db,
                    sde,
                    pw_any,
                    Some(tx),
                    r,
                );
            }
            let _ = crate::services::pve_special_sites::on_special_site_npc_destroyed_core(sys, db, sde, sys_id, npc_id, killer_opt).await;
            let _ = crate::services::space_destiny::space_pochven_wormholes::on_pochven_wormhole_guard_destroyed_core(db, sde, sys_id, npc_id);
            let _ = crate::services::pve_special_sites_abyssal::on_abyssal_room_npc_destroyed_core(sys, db, sys_id, npc_id).await;
            crate::services::pve_special_sites_abyssal::on_abyssal_cache_destroyed_core(sys, db, sys_id, npc_id, killer_opt).await;
            crate::services::agents_missions::on_mission_npc_destroyed_core(db, sys_id, npc_id, killer_opt);
            crate::services::shipcaster_ops::on_landing_pad_ball_destroyed_core(
                &ctx.cluster_misc_state,
                sys,
                db,
                sde,
                pw_any,
                tx,
                npc_id,
            )
            .await;
            crate::services::combat_npc_encounters::handle_npc_destroyed_in_space_with_ctx(&ctx, sys_id, npc_id, killer_opt).await;
            crate::services::fw_gameplay::on_fw_complex_guard_destroyed(sys, db, sys_id, npc_id).await;
            if let Some(kid) = killer_opt {
                let now_s = db.clock().now_unix_secs();
                let (clr, esc, step) = crate::services::pve_exploration::handle_pve_site_npc_destruction_core(sys, db, sde, &ctx.mechanic_rng, sys_id, npc_id, kid, true).await;
                crate::quasar_gateway::isolate_side_effect("router.context.npc_destroyed_progression", || {
                    ctx.quasar_gateway.progression.achievements.on_gameplay_event_by_name(kid as u32, &["destroyHostileNPC"], 1, now_s, &ctx.quasar_gateway);
                    if let Some(ref sid) = clr {
                        let (cat, did) = crate::services::pve_exploration::pve_site_category_and_dungeon_id(db, now_s, sys_id, sid);
                        ctx.quasar_gateway.progression.extra.on_system_tale_encounter_completed(sys_id, &cat, did, 1, now_s, &ctx.quasar_gateway);
                        ctx.emit_service_layer_gameplay_event(
                            crate::router::service_layer_bundle::ServiceGameplayEvent::CombatSiteCompleted {
                                char_id: kid,
                                solar_system_id: sys_id,
                                site_category: &cat,
                            },
                        );
                    }
                });
                crate::services::pve_exploration::notify_pve_destruction_events(db, &*ctx.pending_notifications, tx, kid, clr, esc, step);
            }
            crate::services::pve_dungeon_runtime::on_dungeon_npc_killed(
                &ctx,
                sys_id,
                npc_id,
                killer_opt.unwrap_or(0),
            )
            .await;
            if let Some((sh_info, res_opt)) = crate::services::insurgency_services::on_insurgency_stronghold_destroyed_with_sde(sys, db, Some(sde), sys_id, npc_id, killer_opt).await {
                if let Some(res) = res_opt {
                    crate::services::fw_gameplay::fw_gameplay_insurgency::emit_campaign_resolution_effects_core(
                        db,
                        Some(&*ctx.quasar_gateway),
                        pw_any,
                        Some(tx),
                        &res,
                    );
                }
                crate::services::insurgency_services::notify_stronghold_destruction(
                    db,
                    Some(&*ctx.quasar_gateway),
                    pw_any,
                    Some(tx),
                    &sh_info,
                );
            }
        })
    }));
}

fn install_world_sim_system_step_hook(ctx: &ServerContext) {
    let step_ctx_w = ctx.downgrade();
    ctx.systems.set_system_step_hook(Arc::new(move |sys_id, dt, destroyed_balls| {
        let ctx_w = step_ctx_w.clone();
        Box::pin(async move {
            let Some(ctx) = ctx_w.upgrade() else { return; };
            for &(tid, killer_opt) in &destroyed_balls {
                crate::services::fw_gameplay::on_space_entity_destroyed(&ctx, sys_id, killer_opt, tid, 0).await;
                crate::services::notify_emitters_seasons_tactical::on_deployable_deactivated(&ctx, None, tid);
                crate::services::shipcaster_ops::on_landing_pad_ball_destroyed(&ctx, tid).await;
                let _ = crate::router::binding::binding_helpers::flush_ship_all_ewar_sync(&ctx, 0, Some(sys_id), tid);
                let _ = crate::services::wormhole_pve_escalations::on_decloaked_relay_attacked_sync(&ctx, sys_id, tid);
                match crate::combat::death_pipeline::on_ball_destroyed_sync(&ctx, sys_id, tid, killer_opt, glam::DVec3::ZERO) {
                    Ok(Some(death_res)) => {
                        if let Some(vcid) = ctx.db.with_snapshot(|s| {
                            death_res
                                .ejected_capsule_id
                                .and_then(|cid_ship| s.items.get(&cid_ship).map(|it| it.owner_id))
                                .or_else(|| {
                                    s.killmails
                                        .get(&death_res.killmail_id)
                                        .map(|km| km.victim_character_id)
                                })
                        }) {
                            crate::services::pve_abyssal_pylons::on_abyssal_boundary_death_hook(
                                &ctx,
                                sys_id,
                                vcid,
                                tid,
                                death_res.ejected_capsule_id,
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(sys_id, ball_id = tid, error = %err, "Failed on_ball_destroyed_sync in system step hook");
                    }
                }
            }
            crate::services::combat_crimewatch::step_system_weapon_effects_from_actor(&ctx, sys_id, dt).await;
            crate::services::inventory_fitting::execute_pending_cycle_actions(&ctx, sys_id).await;
            if !destroyed_balls.is_empty() {
                if let Some(handle) = ctx.systems.get_handle(sys_id) {
                    let tracked_ids = handle.view().npc_spawn_entity_ids.clone();
                    if !tracked_ids.is_empty() {
                        let now_unix = ctx.now_unix();
                        for (tid, killer_opt) in destroyed_balls {
                            if tracked_ids.contains(&tid) {
                                let killer_char_id = killer_opt
                                    .and_then(|kid| {
                                        ctx.db.with_snapshot(|s| {
                                            if s.characters.contains_key(&kid) {
                                                Some(kid)
                                            } else {
                                                s.characters
                                                    .character_by_active_ship(kid)
                                                    .map(|c| c.character_id)
                                            }
                                        })
                                    })
                                    .unwrap_or(0);
                                let _ = crate::combat::npc_ai::handle_tracked_npc_destroyed_sync(
                                    &ctx,
                                    sys_id,
                                    tid,
                                    killer_char_id,
                                    now_unix,
                                    crate::combat::npc_ai::NpcDestroyedOptions::default(),
                                );
                            }
                        }
                    }
                }
            }
            crate::services::structure_control_ops::step_structure_auto_defense(&ctx, sys_id, dt).await;
            crate::services::pve_crab_beacons::tick_crab_beacons_in_system(&ctx, sys_id).await;
            crate::services::wormhole_pve_escalations::step_wormhole_pve_system(&ctx, sys_id, dt).await;
            crate::services::ice_heist_ops::step_ice_heist_system(&ctx, sys_id).await;
            crate::services::doomsday_aoe_ops::step_bosonic_doomsday_system(&ctx, sys_id).await;
            crate::services::structure_standup_weapons::step_guided_bombs_in_system(&ctx, sys_id, dt).await;
            if let Some(h) = (dt > 0.0).then(|| ctx.systems.get_handle(sys_id)).flatten() {
                crate::services::combat_crimewatch::combat_npcs_drones::step_engaged_drones_in_system(&ctx, &h, ctx.now_unix()).await;
            }
            crate::services::pve_dungeon_runtime::tick_dungeon_runtime_system_step(&ctx, sys_id).await;
        })
    }));
}

fn install_world_sim_system_actor_hooks(ctx: &ServerContext) {
    crate::system_actor::register_system_actor_hooks(
        &ctx.sde,
        crate::system_actor::SystemActorHooks {
            handle_ball_damage_in_actor_collecting:
                crate::services::mobile_deployables::handle_ball_damage_in_actor_collecting,
        },
    );
}

fn run_on_server_clock_advanced(ctx: &ServerContext, clock: ClockAdvanceContext) {
    crate::services::pve_special_sites::on_server_clock_advanced(ctx, clock.elapsed_secs);
}

fn run_tick_all_metenox_moon_drills(ctx: &ServerContext, clock: ClockAdvanceContext) {
    let prev_metenox = if clock.is_synthetic_jump {
        clock.prev_unix
    } else {
        ctx.db.with_snapshot(|snap| {
            if snap.mining_and_ess_state.metenox_last_tick_unix > 0 {
                snap.mining_and_ess_state.metenox_last_tick_unix
            } else {
                clock.now_unix
            }
        })
    };
    crate::services::mining_advanced::tick_all_metenox_moon_drills(
        ctx,
        prev_metenox,
        clock.now_unix,
    );
}

fn run_purge_expired_ship_dbuffs_all(ctx: &ServerContext, clock: ClockAdvanceContext) {
    crate::services::inventory_fitting::fitting_scanners_superweapons::purge_expired_ship_dbuffs_all(
        ctx,
        clock.now_unix,
    );
}

fn run_process_pending_fw_captures_on_downtime(ctx: &ServerContext) {
    crate::services::fw_services::process_pending_fw_captures_on_downtime(ctx);
}

fn run_tick_all_ice_belt_respawns_sync(ctx: &ServerContext, _now_unix: i64) {
    crate::services::space_mining_harvest::tick_all_ice_belt_respawns_sync(ctx);
}

fn run_sweep_expired_cosmic_anomalies_and_signatures(ctx: &ServerContext, now_unix: i64) {
    crate::sp6_lifecycle::sweep_expired_cosmic_anomalies_and_signatures(
        ctx,
        u64::try_from(now_unix).unwrap_or(0),
    );
}

fn expired_jetcan_location_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    obj_id: i64,
    meta: &eve_db::PersistedSpaceObjectMeta,
    now: u64,
) -> Option<(i64, u32)> {
    // Jetcans (`Cargo Container`, InventoryFlag::None in non-void solar systems) expire 3600s after launch
    // (`feat:mining.jetcan-mining`), except active Homefront mission space objects.
    if !meta
        .created_unix
        .is_some_and(|created| now >= created.saturating_add(3600))
    {
        return None;
    }
    let item = snap.items.get(&obj_id)?;
    let is_jetcan = item.type_id
        == crate::services::fitting_containers_ships::TYPE_CARGO_CONTAINER_JETCAN
        && item.flag == eve_db::InventoryFlag::None
        && eve_sde::classification::is_non_void_solar_system_id_range(item.location_id)
        && !crate::services::pve_homefront_runtime::is_active_homefront_space_object_in_snap(
            snap,
            obj_id,
        );
    is_jetcan.then_some((obj_id, item.location_id as u32))
}

fn run_decay_expired_jetcans_and_moon_extractions(ctx: &ServerContext, now_unix: i64) {
    let now = u64::try_from(now_unix).unwrap_or(0);
    let mut balls_to_remove: Vec<(u32, i64)> = Vec::new();
    let has_space_decay = ctx.db.with_snapshot(|snap| {
        snap.sp6_lifecycle
            .space_object_meta
            .iter()
            .any(|(&obj_id, meta)| expired_jetcan_location_in_snap(snap, obj_id, meta, now).is_some())
            || snap.moon_extractions.values().any(|e| {
                e.status != "Decayed" && e.status != "Cancelled" && now >= e.natural_decay_unix
            })
    });
    if has_space_decay {
        ctx.db.with_mut_snapshot(|snap| {
            // Despawn expired Cargo Container jetcans in space after 3600s (`feat:mining.jetcan-mining`).
            let expired_jetcans: Vec<(i64, u32)> = snap
                .sp6_lifecycle
                .space_object_meta
                .iter()
                .filter_map(|(&obj_id, meta)| expired_jetcan_location_in_snap(snap, obj_id, meta, now))
                .collect();

            for (jetcan_id, sys_id) in expired_jetcans {
                snap.remove_system_cleanup_item(jetcan_id);
                snap.sp6_lifecycle.space_object_meta.remove(&jetcan_id);
                let child_ids: Vec<i64> = snap
                    .items
                    .items_in_location(jetcan_id)
                    .map(|item| item.item_id)
                    .collect();
                for child_id in child_ids {
                    snap.remove_system_cleanup_item(child_id);
                }
                balls_to_remove.push((sys_id, jetcan_id));
            }

            // Expire moon extractions that have passed `natural_decay_unix` (`feat:mining.moon-field-decay`).
            for ext in snap.moon_extractions.values_mut() {
                if ext.status != "Decayed"
                    && ext.status != "Cancelled"
                    && now >= ext.natural_decay_unix
                {
                    let struct_sys = snap
                        .structures
                        .get(&ext.structure_id)
                        .map(|s| s.solar_system_id);
                    for &ast_id in &ext.spawned_asteroid_ids {
                        let ast_sys = snap
                            .asteroids
                            .remove(&ast_id)
                            .map(|a| a.solar_system_id)
                            .or(struct_sys);
                        if let Some(sys_id) = ast_sys {
                            balls_to_remove.push((sys_id, ast_id));
                        }
                    }
                    ext.spawned_asteroid_ids.clear();
                    ext.status = "Decayed".to_string();
                }
            }
        });
    }

    for (sys_id, ball_id) in balls_to_remove {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            handle.try_remove_ball(ball_id);
        }
    }
}

fn run_process_arrived_moon_survey_probes(ctx: &ServerContext, now_unix: i64) {
    let now = u64::try_from(now_unix).unwrap_or(0);
    let arrived_moon_probes = ctx.systems.drain_all_arrived_moon_probes_sync(now);
    if arrived_moon_probes.is_empty() {
        return;
    }

    for p in arrived_moon_probes {
        let stay_in_space = ctx.db.with_snapshot(|snap| {
            snap.characters.get(&p.owner_char_id).is_some_and(|c| {
                c.solar_system_id == p.solar_system_id
                    && c.station_id.is_none()
                    && c.structure_id.is_none()
            })
        });
        if stay_in_space {
            if let Some(moon_id) = p.hit_moon_id {
                let composition = crate::services::mining_advanced::derive_moon_ores_from_sde(
                    &ctx.sde,
                    p.solar_system_id,
                    moon_id,
                );
                if composition.is_empty() {
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(p.owner_char_id),
                        OnScanNoMaterials { moon_id },
                    );
                } else {
                    let resources_dict = eve_proto::PyRep::Dict(
                        composition
                            .iter()
                            .map(|&(tid, frac)| {
                                (
                                    eve_proto::PyRep::Integer(tid as i64),
                                    eve_proto::PyRep::Real(frac),
                                )
                            })
                            .collect(),
                    );
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(p.owner_char_id),
                        OnMoonScanComplete {
                            moon_id,
                            results: resources_dict,
                        },
                    );
                }
            }
        }
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(p.owner_char_id),
            OnRemoveMoonProbe {
                probe_id: p.probe_id,
            },
        );
    }
}

fn run_sweep_expired_insurance_contracts(ctx: &ServerContext, now_unix: i64) {
    crate::services::combat_crimewatch::combat_wrecks_killmails::sweep_expired_insurance_contracts(
        ctx,
        u64::try_from(now_unix).unwrap_or(0),
    );
}

fn run_sync_all_structures(ctx: &ServerContext, _now_unix: i64) {
    let _ = crate::services::station_structure::structure_lifecycle::sync_all_structures(ctx);
}

/// Ordered `ServerContext` startup hooks owned by the `world-sim` service layer.
///
/// Order is preserved strictly: register content providers before installing the weak-context
/// NPC death and system-step hooks on `SystemRegistry`.
pub const WORLD_SIM_CONTEXT_STARTUP_HOOKS: &[ContextLifecycleHook] = &[
    ContextLifecycleHook {
        name: "world_sim.register_pve_content_providers",
        handler: register_world_sim_pve_content_providers,
    },
    ContextLifecycleHook {
        name: "world_sim.install_npc_death_hook",
        handler: install_world_sim_npc_death_hook,
    },
    ContextLifecycleHook {
        name: "world_sim.install_system_step_hook",
        handler: install_world_sim_system_step_hook,
    },
    ContextLifecycleHook {
        name: "world_sim.install_system_actor_hooks",
        handler: install_world_sim_system_actor_hooks,
    },
];

/// Ordered pre-skill clock-advancement hooks owned by the `world-sim` service layer.
pub const WORLD_SIM_CLOCK_ADVANCE_HOOKS: &[ContextClockAdvanceHook] = &[
    ContextClockAdvanceHook {
        name: "world_sim.on_server_clock_advanced",
        handler: run_on_server_clock_advanced,
    },
    ContextClockAdvanceHook {
        name: "world_sim.tick_all_metenox_moon_drills",
        handler: run_tick_all_metenox_moon_drills,
    },
    ContextClockAdvanceHook {
        name: "world_sim.purge_expired_ship_dbuffs_all",
        handler: run_purge_expired_ship_dbuffs_all,
    },
];

/// Ordered daily downtime hooks owned by the `world-sim` service layer.
pub const WORLD_SIM_DOWNTIME_HOOKS: &[ContextLifecycleHook] = &[ContextLifecycleHook {
    name: "world_sim.process_pending_fw_captures_on_downtime",
    handler: run_process_pending_fw_captures_on_downtime,
}];

/// Ordered periodic server-clock tick hooks owned by the `world-sim` service layer.
pub const WORLD_SIM_PERIODIC_TICK_HOOKS: &[ContextTickHook] = &[
    ContextTickHook {
        name: "world_sim.tick_all_ice_belt_respawns_sync",
        handler: run_tick_all_ice_belt_respawns_sync,
    },
    ContextTickHook {
        name: "world_sim.sweep_expired_cosmic_anomalies_and_signatures",
        handler: run_sweep_expired_cosmic_anomalies_and_signatures,
    },
    ContextTickHook {
        name: "world_sim.decay_expired_jetcans_and_moon_extractions",
        handler: run_decay_expired_jetcans_and_moon_extractions,
    },
    ContextTickHook {
        name: "world_sim.process_arrived_moon_survey_probes",
        handler: run_process_arrived_moon_survey_probes,
    },
    ContextTickHook {
        name: "world_sim.sweep_expired_insurance_contracts",
        handler: run_sweep_expired_insurance_contracts,
    },
    ContextTickHook {
        name: "world_sim.sync_all_structures",
        handler: run_sync_all_structures,
    },
];

/// Ordered per-session synchronization hooks owned by the `world-sim` service layer.
pub const WORLD_SIM_SESSION_SYNC_HOOKS: &[ContextSessionSyncHook] = &[ContextSessionSyncHook {
    name: "world_sim.sync_character_session",
    handler: crate::services::structure_control_ops::sync_character_session,
}];

/// Ordered external ship gang-burst / pocket-dbuff hooks owned by the `world-sim` service layer.
pub const WORLD_SIM_SHIP_GANG_BURST_HOOKS: &[ContextShipGangBurstHook] =
    &[ContextShipGangBurstHook {
        name: "world_sim.active_insurgency_pocket_dbuffs",
        handler: crate::services::insurgency_complex_ops::active_insurgency_pocket_dbuffs,
    }];

/// Pre-extraction [`ServiceLayerBundle`] carrying `world-sim` system-actor hooks, clock-advance
/// hooks, downtime/periodic-tick hooks, session-sync, and ship gang-burst hooks (`#1682` Track 5d).
pub const fn world_sim_lifecycle_bundle() -> ServiceLayerBundle {
    ServiceLayerBundle::new("world_sim_lifecycle")
        .with_context_startup_hooks(WORLD_SIM_CONTEXT_STARTUP_HOOKS)
        .with_clock_advance_hooks(WORLD_SIM_CLOCK_ADVANCE_HOOKS)
        .with_downtime_hooks(WORLD_SIM_DOWNTIME_HOOKS)
        .with_periodic_tick_hooks(WORLD_SIM_PERIODIC_TICK_HOOKS)
        .with_session_sync_hooks(WORLD_SIM_SESSION_SYNC_HOOKS)
        .with_ship_gang_burst_hooks(WORLD_SIM_SHIP_GANG_BURST_HOOKS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use eve_db::{
        FwSystemOccupationRecord, InventoryFlag, InventoryItemRecord, PersistedInsuranceContractRecord,
        PersistedSpaceObjectMeta, WorldRepository,
    };
    use eve_machonet::SessionState;

    #[test]
    fn world_sim_lifecycle_bundle_exposes_hooks_and_registers_providers_idempotently() {
        let bundle = world_sim_lifecycle_bundle();
        assert_eq!(bundle.name, "world_sim_lifecycle");
        assert!(bundle.rpc_descriptors.is_empty());
        assert!(bundle.slash_descriptors.is_empty());
        assert!(bundle.startup_hooks.is_empty());
        assert!(bundle.gateway_startup_hooks.is_empty());
        assert!(bundle.teardown_registrations.is_empty());
        assert!(bundle.teardown_hooks.is_empty());
        assert!(bundle.quasar_service_registrars.is_empty());
        assert!(bundle.quasar_event_hooks.is_empty());
        assert!(bundle.gameplay_event_hooks.is_empty());
        assert_eq!(
            bundle
                .context_startup_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec![
                "world_sim.register_pve_content_providers",
                "world_sim.install_npc_death_hook",
                "world_sim.install_system_step_hook",
                "world_sim.install_system_actor_hooks",
            ]
        );
        assert_eq!(
            bundle
                .clock_advance_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec![
                "world_sim.on_server_clock_advanced",
                "world_sim.tick_all_metenox_moon_drills",
                "world_sim.purge_expired_ship_dbuffs_all",
            ]
        );
        assert_eq!(
            bundle
                .downtime_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["world_sim.process_pending_fw_captures_on_downtime"]
        );
        assert_eq!(
            bundle
                .periodic_tick_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec![
                "world_sim.tick_all_ice_belt_respawns_sync",
                "world_sim.sweep_expired_cosmic_anomalies_and_signatures",
                "world_sim.decay_expired_jetcans_and_moon_extractions",
                "world_sim.process_arrived_moon_survey_probes",
                "world_sim.sweep_expired_insurance_contracts",
                "world_sim.sync_all_structures",
            ]
        );
        assert_eq!(
            bundle
                .session_sync_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["world_sim.sync_character_session"]
        );
        assert_eq!(
            bundle
                .ship_gang_burst_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["world_sim.active_insurgency_pocket_dbuffs"]
        );

        let db = Arc::new(WorldRepository::new_empty());
        let ctx = ServerContext::with_repository(db);
        assert!(ctx
            .installed_service_layer_bundles()
            .contains(&"world_sim_lifecycle"));

        let providers = ctx
            .systems
            .registered_content_providers()
            .expect("registered content providers")
            .into_iter()
            .map(|p| p.name)
            .collect::<Vec<_>>();
        assert_eq!(
            providers,
            vec![
                "pve_special_sites",
                "resource_sites",
                "pve_homefront_sites",
                "exploration_sites",
                "wormhole_sites",
            ]
        );

        // Startup hooks are safe to re-run idempotently without duplicating content providers.
        for hook in bundle.context_startup_hooks {
            (hook.handler)(&ctx);
        }
        let providers_after = ctx
            .systems
            .registered_content_providers()
            .expect("registered content providers after idempotent re-run")
            .into_iter()
            .map(|p| p.name)
            .collect::<Vec<_>>();
        assert_eq!(providers_after, providers);
    }

    #[test]
    fn world_sim_lifecycle_bundle_runs_tick_downtime_and_session_sync_hooks() {
        let db = Arc::new(WorldRepository::new_empty());
        let now_unix = db.clock().now_unix_secs();
        let ship_id = 100_000_001_i64;
        let jetcan_id = 995_001_i64;
        let fw_sys_id = 30_002_813_u32;

        db.with_mut_snapshot(|snap| {
            eve_db::WorldRepository::populate_demo_snapshot(snap);
            snap.insurance_contracts.insert(
                ship_id,
                PersistedInsuranceContractRecord {
                    ship_id,
                    ship_type_id: 587,
                    owner_id: 90_000_001,
                    level_name: "Basic".to_string(),
                    level_fraction: 0.5,
                    cost_isk: 1_000.0,
                    payout_isk: 10_000.0,
                    start_unix: now_unix,
                    end_unix: now_unix + 120,
                },
            );
            snap.items.insert(
                jetcan_id,
                InventoryItemRecord {
                    item_id: jetcan_id,
                    type_id: 23,
                    owner_id: 90_000_001,
                    location_id: 30_000_142,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    dynamic_attributes: Default::default(),
                    source_mutaplasmid_id: None,
                    insured_payout_isk: 0.0,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                },
            );
            snap.sp6_lifecycle.space_object_meta.insert(
                jetcan_id,
                PersistedSpaceObjectMeta {
                    created_unix: Some(now_unix),
                    ..Default::default()
                },
            );
            snap.fw_system_occupations.insert(
                fw_sys_id,
                FwSystemOccupationRecord {
                    solar_system_id: fw_sys_id,
                    owner_faction_id: 500_001,
                    occupier_faction_id: 500_001,
                    victory_points: 100,
                    victory_points_threshold: 100,
                },
            );
            snap.system_states.entry(fw_sys_id).or_default().fw_contested_pct = 100.0;
            snap.fw_runtime
                .pending_downtime_captures
                .insert(fw_sys_id, 500_004);
        });

        let ctx = ServerContext::with_repository(db);
        ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
            dbuffs.entry(ship_id).or_default().push(
                crate::router::service_runtime_state::ActiveDbuffEntry {
                    dbuff_id: 2141,
                    value: 5.0,
                    expires_at_unix: now_unix + 60,
                    source_module_id: 995_002,
                },
            );
        });

        ctx.advance_secs(86_400);

        ctx.db.with_snapshot(|snap| {
            assert!(!snap.insurance_contracts.contains_key(&ship_id));
            assert!(!snap.items.contains_key(&jetcan_id));
            assert_eq!(
                snap.fw_system_occupations
                    .get(&fw_sys_id)
                    .map(|o| o.occupier_faction_id),
                Some(500_004)
            );
        });
        assert!(ctx
            .scanners_superweapons
            .with_ship_dbuffs(|dbuffs| dbuffs.is_empty()));

        let mut session = SessionState::new(77);
        session.character_id = Some(90_000_001);
        ctx.sync_session(&mut session);
        assert_eq!(session.corporation_id, Some(1_000_170));
        assert_eq!(session.solar_system_id, Some(30_000_142));
        assert_eq!(session.station_id, Some(60_003_760));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn world_sim_system_actor_hooks_wire_deployable_damage_for_cycles_and_tackle() {
        use crate::services::mobile_deployables::{
            read_deployable_state, register_mobile_deployable, MobileDeployableDbOp,
            GROUP_MOBILE_DEPOT, TYPE_MOBILE_DEPOT,
        };
        use crate::system_actor::post_unlock::PostUnlockOps;
        use crate::system_actor::{
            apply_resolved_weapon_damage, handle_deployable_ball_damage_via_hook,
            try_system_actor_hooks,
        };
        use eve_destiny::{Ball, Ballpark, CombatState, DamageVector, MovementMode};
        use eve_sde::SdeRegistry;
        use glam::DVec3;
        use std::collections::HashMap;

        // 1. Fresh SdeRegistry without ServerContext wiring has no SystemActorHooks and falls back cleanly.
        let bare_sde = Arc::new(SdeRegistry::default());
        assert!(try_system_actor_hooks(&bare_sde).is_none());
        let bare_db = Arc::new(WorldRepository::new_empty());
        let mut bare_bp = Ballpark::new(30_000_142);
        let fallback_target = 998_100_001_i64;
        bare_bp.add_ball(Ball {
            id: fallback_target,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        });
        bare_bp.combat_states.insert(
            fallback_target,
            CombatState {
                shield_hp: 200.0,
                max_shield_hp: 200.0,
                armor_hp: 200.0,
                max_armor_hp: 200.0,
                structure_hp: 200.0,
                max_structure_hp: 200.0,
                shield_resonance: [1.0; 4],
                armor_resonance: [1.0; 4],
                structure_resonance: [1.0; 4],
                ..Default::default()
            },
        );
        let mut bare_ops = PostUnlockOps::default();
        assert!(handle_deployable_ball_damage_via_hook(
            &Some(Arc::clone(&bare_db)),
            &Some(Arc::clone(&bare_sde)),
            30_000_142,
            fallback_target,
            DamageVector::new(50.0, 0.0, 0.0, 0.0),
            &mut bare_bp,
            1_000,
            None,
            &mut bare_ops,
        )
        .is_none());
        let mut bare_rah = HashMap::new();
        let mut bare_actions = Vec::new();
        let mut bare_destroyed = Vec::new();
        apply_resolved_weapon_damage(
            998_100_002,
            None,
            484,
            fallback_target,
            DamageVector::new(50.0, 0.0, 0.0, 0.0),
            &mut bare_bp,
            &mut bare_rah,
            &Some(bare_sde),
            &Some(bare_db),
            &mut bare_actions,
            &mut bare_destroyed,
            None,
            None,
            &mut bare_ops,
        );
        assert!(bare_bp.combat_states[&fallback_target].shield_hp < 200.0);

        // 2. ServerContext installs SystemActorHooks on ctx.sde via WORLD_SIM_CONTEXT_STARTUP_HOOKS.
        let db = Arc::new(WorldRepository::with_demo_seed());
        let ctx = ServerContext::with_repository(db);
        assert!(try_system_actor_hooks(&ctx.sde).is_some());

        let sys_id = 30_000_142_u32;
        let owner_id = 90_000_001_i64;
        let depot_actor = 998_200_001_i64;
        let depot_cycles = 998_200_002_i64;
        let mk_depot_item = |id: i64| InventoryItemRecord {
            item_id: id,
            type_id: TYPE_MOBILE_DEPOT,
            owner_id,
            location_id: i64::from(sys_id),
            flag: InventoryFlag::None,
            quantity: 1,
            singleton: true,
            version: 1,
            dynamic_attributes: Default::default(),
            source_mutaplasmid_id: None,
            insured_payout_isk: 0.0,
            is_blueprint_copy: false,
            blueprint_runs_remaining: None,
        };
        let mk_depot_ball = |id: i64, x: f64| Ball {
            id,
            type_id: TYPE_MOBILE_DEPOT,
            position: DVec3::new(x, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1_000.0,
            radius: 1_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        };
        let mk_depot_cs = || CombatState {
            shield_hp: 1_000.0,
            max_shield_hp: 1_000.0,
            armor_hp: 1_000.0,
            max_armor_hp: 1_000.0,
            structure_hp: 1_000.0,
            max_structure_hp: 1_000.0,
            shield_resonance: [1.0; 4],
            armor_resonance: [1.0; 4],
            structure_resonance: [1.0; 4],
            ..Default::default()
        };

        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(depot_actor, mk_depot_item(depot_actor));
            snap.items.insert(depot_cycles, mk_depot_item(depot_cycles));
        });
        register_mobile_deployable(
            &ctx,
            depot_actor,
            TYPE_MOBILE_DEPOT,
            GROUP_MOBILE_DEPOT,
            owner_id,
            sys_id,
            0,
            DVec3::new(1_000.0, 0.0, 0.0),
        );
        register_mobile_deployable(
            &ctx,
            depot_cycles,
            TYPE_MOBILE_DEPOT,
            GROUP_MOBILE_DEPOT,
            owner_id,
            sys_id,
            0,
            DVec3::new(2_000.0, 0.0, 0.0),
        );

        // 3. Path A (cycles_tackle::apply_ball_damage_in_actor via SystemHandle::apply_damage):
        // hitting an anchored Mobile Depot clamps shields at 25% and triggers reinforcement.
        let sys = ctx.systems.get_or_spawn(sys_id);
        sys.spawn_ball_with_combat(mk_depot_ball(depot_actor, 1_000.0), mk_depot_cs())
            .await
            .expect("spawn depot_actor");
        let (applied, destroyed, _) = sys
            .apply_damage(depot_actor, DamageVector::new(1_500.0, 0.0, 0.0, 0.0))
            .await
            .expect("apply_damage rpc")
            .expect("depot damage outcome");
        assert!(!destroyed);
        assert!((applied - 750.0).abs() < 1e-6);
        let state_after = read_deployable_state(&ctx);
        assert!(
            state_after
                .deployables
                .get(&depot_actor)
                .and_then(|r| r.reinforced_until_unix)
                .is_some(),
            "cycles_tackle damage hook must reinforce anchored Mobile Depot"
        );
        let (reinf_applied, reinf_destroyed, _) = sys
            .apply_damage(depot_actor, DamageVector::new(500.0, 0.0, 0.0, 0.0))
            .await
            .expect("follow-up apply_damage rpc")
            .expect("reinforced depot damage outcome");
        assert!(!reinf_destroyed);
        assert_eq!(reinf_applied, 0.0);

        // 4. Path B (cycles::apply_resolved_weapon_damage):
        // hitting an anchored Mobile Depot stops at 25% shields and queues DepotReinforce.
        let mut bp = Ballpark::new(sys_id);
        bp.add_ball(mk_depot_ball(depot_cycles, 2_000.0));
        bp.combat_states.insert(depot_cycles, mk_depot_cs());
        let mut rah = HashMap::new();
        let mut actions = Vec::new();
        let mut destroyed_balls = Vec::new();
        let mut depot_shadow = HashMap::new();
        let mut ops = PostUnlockOps::default();
        apply_resolved_weapon_damage(
            998_200_003,
            Some(owner_id),
            484,
            depot_cycles,
            DamageVector::new(1_500.0, 0.0, 0.0, 0.0),
            &mut bp,
            &mut rah,
            &Some(Arc::clone(&ctx.sde)),
            &Some(Arc::clone(&ctx.db)),
            &mut actions,
            &mut destroyed_balls,
            None,
            Some((&mut depot_shadow, 1)),
            &mut ops,
        );
        assert!(destroyed_balls.is_empty());
        assert!((bp.combat_states[&depot_cycles].shield_hp - 250.0).abs() < 1e-6);
        assert!(depot_shadow.contains_key(&depot_cycles));
        assert!(ops.intents.iter().any(|intent| matches!(
            intent.downcast_custom_ref::<MobileDeployableDbOp>(),
            Some(MobileDeployableDbOp::DepotReinforce { ball_id, .. }) if *ball_id == depot_cycles
        )));
    }
}
