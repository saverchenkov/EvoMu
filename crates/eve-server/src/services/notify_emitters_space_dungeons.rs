//! `notify_emitters_space_dungeons` — Server-side V24 notification emitters for Space & Dungeons
//! (Space, Destiny, ESS, PvE Dungeons/Escalations, Godma/EWAR, Drones, Crimewatch, Structures, PvP/Tourney).

#![forbid(unsafe_code)]

use crate::router::notify_registry::*;
use crate::router::{NotificationTarget, ServerContext};
use crate::system_actor::ModuleEwarFlushSnapshot;
use eve_proto::PyRep;

/// World-sim runtime hook ports inverted from `pve` (`pve_content_providers`) into
/// `foundation` (`notify_emitters_space_dungeons`) via [`register_space_dungeon_pve_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct SpaceDungeonPveHooks {
    pub register_dynamic_cosmic_anomaly:
        fn(&ServerContext, u32, u32, u64) -> (String, i64, String),
    pub find_active_dungeon_id_for_exit: fn(&ServerContext, u32, [f64; 3]) -> Option<u32>,
    pub ewar_jamming_type:
        fn(&eve_sde::InvType, Option<u32>, bool, Option<f64>) -> Option<&'static str>,
    pub remove_projected_remote_assistance: fn(&ServerContext, i64, i64),
}

/// Registers space/dungeon runtime hooks onto `sde` during `ServerContext` initialization.
pub fn register_space_dungeon_pve_hooks(sde: &eve_sde::SdeRegistry, hooks: SpaceDungeonPveHooks) {
    sde.set_runtime_hook(hooks);
}

fn try_space_dungeon_pve_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Option<std::sync::Arc<SpaceDungeonPveHooks>> {
    sde.get_runtime_hook::<SpaceDungeonPveHooks>()
}

/// Builds the V24 `OnDamageStateChange` 3-tuple (`#990`):
/// `((shieldRatio, shieldTauMs, timestampFt), armorRatio, structureRatio)`,
/// where `shieldTauMs = recharge_ms / 5.0` and `timestampFt` uses real OS wallclock FILETIME ticks
/// matching live client `blue.os.GetSimTime()`.
pub fn build_damage_state_tuple(
    ctx: &ServerContext,
    item_id: i64,
    shield: f64,
    armor: f64,
    structure: f64,
) -> PyRep {
    build_damage_state_tuple_raw(Some(&ctx.db), Some(&ctx.sde), item_id, shield, armor, structure)
}

/// Builds the V24 `OnDamageStateChange` 3-tuple (`#990`) without requiring a full [`ServerContext`].
pub fn build_damage_state_tuple_raw(
    db_opt: Option<&eve_db::WorldRepository>,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    item_id: i64,
    shield: f64,
    armor: f64,
    structure: f64,
) -> PyRep {
    let (secs, nanos) = eve_db::clock::host_wall_unix_secs_and_nanos();
    let sim_ft = (secs as i64 + 11_644_473_600) * 10_000_000 + (nanos as i64 / 100);
    let recharge_ms = db_opt
        .and_then(|db| {
            db.with_snapshot(|snap| {
                let it = snap.items.get(&item_id)?;
                it.dynamic_attributes.get(&479).copied().or_else(|| {
                    sde_opt
                        .and_then(|sde| sde.types.get(&it.type_id))
                        .and_then(|t| t.default_attributes.get(&479).copied())
                })
            })
        })
        .filter(|&v| v > 0.0)
        .unwrap_or(100_000.0);
    let tau_ms = (recharge_ms / 5.0).max(1.0);
    PyRep::Tuple(vec![
        PyRep::Tuple(vec![
            PyRep::Real(shield.clamp(0.0, 1.0)),
            PyRep::Real(tau_ms),
            PyRep::Integer(sim_ft),
        ]),
        PyRep::Real(armor.clamp(0.0, 1.0)),
        PyRep::Real(structure.clamp(0.0, 1.0)),
    ])
}

/// Builds a V24 `carbon.common.script.sys.row.Row` (`util.Row`) marshaled via `Op_PyObjectEx2`.
pub fn build_util_row(columns: &[&str], values: Vec<PyRep>) -> PyRep {
    PyRep::Object {
        type_name: "util.Row".into(),
        args: Box::new(PyRep::Dict(vec![
            (
                PyRep::String("header".into()),
                PyRep::List(columns.iter().map(|&c| PyRep::String(c.into())).collect()),
            ),
            (PyRep::String("line".into()), PyRep::List(values)),
        ])),
    }
}

/// Emits `OnCaptureChanged(ballID, captureID, lastIncident, points, captureTime, lastCapturing)`
/// (`6` args, `id_type = "solarsystemid"`) upon FW complex capture progress/completion.
pub fn emit_fw_capture_changed(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
    faction_id: i64,
    points: f64,
    capture_time_ms: f64,
) {
    let now_ft = ctx.now_system_sim_filetime(Some(solar_system_id));
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnCaptureChanged {
            ball_id,
            capture_id: faction_id,
            last_incident: now_ft,
            points,
            capture_time: capture_time_ms,
            last_capturing: faction_id,
        },
    );
}

/// Emits `OnCfgDataChanged("evelocations", [structureID, name, solarSystemID, x, y, z, None])`
/// and, for Tenebrex Cyno Jammer (`type_id == 37534`), `OnCynoJammerChanged(solarsystemID, onlineSimTime)`.
pub fn emit_structure_cfg_and_jammer_notifications(
    ctx: &ServerContext,
    sys_id: u32,
    structure_id: i64,
    type_id: u32,
    name: &str,
    pos: [f64; 3],
    online: bool,
) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnCfgDataChanged {
            what: "evelocations".into(),
            data: PyRep::List(vec![
                PyRep::Integer(structure_id),
                PyRep::String(name.to_string()),
                PyRep::Integer(i64::from(sys_id)),
                PyRep::Real(pos[0]),
                PyRep::Real(pos[1]),
                PyRep::Real(pos[2]),
                PyRep::None,
            ]),
        },
    );
    if type_id == 37_534 {
        let sim_time = if online {
            Some(ctx.now_blueos_filetime_ticks())
        } else {
            None
        };
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            OnCynoJammerChangedOpt {
                solar_system_id: i64::from(sys_id),
                status: sim_time,
            },
        );
    }
}

/// Emits `OnESSMainBankLinkNotification`, `OnESSReserveBankLinkNotification`, or
/// `OnMainBankPlayerHackSuccess` according to the ESS bank link outcome.
pub fn emit_ess_bank_link_notifications(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    method: &str,
    link_started_only: bool,
    payout: f64,
) {
    if method == "AttemptLinkToMainBank" {
        if link_started_only {
            ctx.emit_typed(
                NotificationTarget::SolarSystem(sys_id),
                OnESSMainBankLinkNotification {
                    solar_system_id: i64::from(sys_id),
                },
            );
        } else if payout > 0.0 {
            ctx.emit_typed_with_id_type(
                NotificationTarget::SolarSystem(sys_id),
                "solarsystemid",
                OnMainBankPlayerHackSuccess {
                    data: PyRep::Dict(vec![
                        (
                            PyRep::String("solarSystemID".into()),
                            PyRep::Integer(i64::from(sys_id)),
                        ),
                        (PyRep::String("linkID".into()), PyRep::Integer(1)),
                        (PyRep::String("characterID".into()), PyRep::Integer(char_id)),
                        (PyRep::String("amount".into()), PyRep::Real(payout)),
                    ]),
                },
            );
        }
    } else if method == "AttemptLinkToReserveBank" && link_started_only {
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            OnESSReserveBankLinkNotification {
                solar_system_id: i64::from(sys_id),
            },
        );
    }
}

/// Emits `OnMainBankPlayerLinkDisconnected(data)` when an ESS main bank link is severed.
pub fn emit_ess_main_bank_link_disconnected(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    reason: &str,
) {
    ctx.emit_typed_with_id_type(
        NotificationTarget::SolarSystem(sys_id),
        "solarsystemid",
        OnMainBankPlayerLinkDisconnected {
            data: PyRep::Dict(vec![
                (
                    PyRep::String("solarSystemID".into()),
                    PyRep::Integer(i64::from(sys_id)),
                ),
                (PyRep::String("linkID".into()), PyRep::Integer(1)),
                (PyRep::String("characterID".into()), PyRep::Integer(char_id)),
                (
                    PyRep::String("reason".into()),
                    PyRep::String(reason.to_string()),
                ),
            ]),
        },
    );
}

/// Spawns a dynamic cosmic anomaly in `pve_exploration` and emits `OnCosmicAnomalyAdded(anomaly)`.
pub fn spawn_and_emit_cosmic_anomaly(
    ctx: &ServerContext,
    sys_id: u32,
    dungeon_id: u32,
) -> (String, i64) {
    let now_unix = ctx.now_unix();
    let (out_anom_id, out_inst_id, out_name) =
        if let Some(hooks) = try_space_dungeon_pve_hooks(&ctx.sde) {
            (hooks.register_dynamic_cosmic_anomaly)(ctx, sys_id, dungeon_id, now_unix)
        } else {
            let next_seq = ctx.db.with_snapshot(|snap| {
                snap.cosmic_anomalies
                    .get(&sys_id)
                    .map_or(0, Vec::len)
                    .saturating_add(1) as u32
            });
            (
                format!("ANM-{sys_id}-{next_seq:03}"),
                910_000_000 + i64::from(next_seq),
                format!("Dynamic Combat Anomaly #{next_seq}"),
            )
        };
    ctx.db.with_mut_snapshot(|snap| {
        let list = snap.cosmic_anomalies.entry(sys_id).or_default();
        if !list.iter().any(|a| a.anomaly_id == out_anom_id) {
            list.push(eve_db::CosmicAnomalyRecord {
                anomaly_id: out_anom_id.clone(),
                solar_system_id: sys_id,
                name: out_name.clone(),
                anomaly_type: "Combat".into(),
                position: [175_000.0, 25_000.0, -40_000.0],
                signal_strength: 1.0,
                ore_types: Vec::new(),
                remaining_volume: 0.0,
                created_unix: now_unix,
                lifetime_seconds: 86_400,
                cleared: false,
            });
        }
    });
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnCosmicAnomalyAdded {
            anomaly: PyRep::keyval([
                ("targetID", PyRep::String(out_anom_id.clone())),
                ("instanceID", PyRep::Integer(out_inst_id)),
                ("dungeonID", PyRep::Integer(i64::from(dungeon_id))),
                ("dungeonName", PyRep::String(out_name)),
                ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
            ]),
        },
    );
    (out_anom_id, out_inst_id)
}

/// Registers a cosmic signature in `snap.cosmic_signatures` and emits `OnCosmicSignatureAdded(target_id)`.
pub fn emit_cosmic_signature_added(
    ctx: &ServerContext,
    sys_id: u32,
    sig_id: &str,
    name: &str,
    pos: [f64; 3],
) {
    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let list = snap.cosmic_signatures.entry(sys_id).or_default();
        if !list.iter().any(|s| s.signature_id == sig_id) {
            list.push(eve_db::CosmicSignatureRecord {
                signature_id: sig_id.to_string(),
                solar_system_id: sys_id,
                sig_group: "Combat".into(),
                type_name: name.to_string(),
                position: pos,
                signal_strength: 1.0,
                wormhole_type_id: None,
                destination_system_id: None,
                created_unix: now_unix,
                lifetime_seconds: 86_400,
                max_mass_kg: 0.0,
                remaining_mass_kg: 0.0,
                max_jump_mass_kg: 0.0,
                collapsed: false,
            });
        }
    });
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnCosmicSignatureAdded {
            target_id: sig_id.to_string(),
        },
    );
}

/// Emits escalation journal notifications (`OnEscalatingPathChange`, 1-arg `OnEscalatingPathMessage(instanceID)`,
/// and `OnFleetEscalatingPathMessage(charID, templateID)` to fleetmates when in a fleet).
pub fn emit_escalation_created_or_advanced(
    ctx: &ServerContext,
    char_id: i64,
    instance_id: i64,
    dungeon_template_id: u32,
    notify_fleet: bool,
) {
    ctx.emit_typed(NotificationTarget::Character(char_id), OnEscalatingPathChange);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnEscalatingPathMessage { instance_id },
    );
    if notify_fleet {
        let fleet_id_opt = ctx
            .db
            .with_snapshot(|s| s.characters.get(&char_id).and_then(|c| c.fleet_id));
        if let Some(fid) = fleet_id_opt.filter(|&f| f > 0) {
            ctx.emit_typed(
                NotificationTarget::Fleet(fid),
                OnFleetEscalatingPathMessage {
                    char_id,
                    journal_entry_template_id: i64::from(dungeon_template_id),
                },
            );
        }
    }
}

/// Sole V24 dungeon backed by `progression.common.objectives.FAKE_FSD_OBJECTIVES` (`DREADNOUGHT_DUNGEON_ID`).
pub const V24_PROGRESSION_DUNGEON_ID: i64 = 8603;
/// Valid V24 FSD objective IDs in `progression.common.objectives.FAKE_FSD_OBJECTIVES`.
pub const V24_PROGRESSION_OBJECTIVE_IDS: &[i64] = &[3, 4, 5, 6, 9, 10, 11, 12, 100];

/// Resolves the V24 `FAKE_FSD_OBJECTIVES` objective ID for `(dungeon_id, room_id)`, returning `None`
/// for non-progression dungeons so synthetic `room_id * 10 + current_wave` is never emitted (`#933`).
pub fn v24_progression_objective_id_for_room(dungeon_id: i64, room_id: i64) -> Option<i64> {
    if dungeon_id != V24_PROGRESSION_DUNGEON_ID {
        return None;
    }
    Some(match room_id {
        27_151 => 100, // PICK_A_SIDE_OBJECTIVE (LOBBY_ROOM)
        27_152 => 3,   // DESTROY_EMPIRE_OBJECTIVE (EMPIRE_ROOM)
        27_153 => 10,  // DESTROY_TRIGLAVIAN_OBJECTIVE (TRIGLAVIAN_ROOM)
        r if r.rem_euclid(100) <= 1 => 100,
        r if r.rem_euclid(100) == 2 => 3,
        _ => 10,
    })
}

/// Emits dungeon room/wave progression notifications (`OnEnteringDungeonRoom`, `OnDungeonValues`,
/// `OnProgressionRoomJoined` for [`V24_PROGRESSION_DUNGEON_ID`], `OnEscalatingPathDungeonEntered`
/// or `OnDistributionDungeonEntered`, and `OnDungeonCompleted`).
#[allow(clippy::too_many_arguments)]
pub fn emit_dungeon_progression_notifications(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    category: &str,
    archetype: &str,
    dungeon_id: i64,
    instance_id: i64,
    room_id: i64,
    room_pos: [f64; 3],
    current_wave: u8,
    total_waves: u8,
    completed_now: bool,
    expiry_ft: i64,
) {
    let values_dict = PyRep::Dict(vec![
        (
            PyRep::String("currentWave".into()),
            PyRep::Integer(i64::from(current_wave)),
        ),
        (
            PyRep::String("totalWaves".into()),
            PyRep::Integer(i64::from(total_waves)),
        ),
        (
            PyRep::String("completed".into()),
            PyRep::Bool(completed_now),
        ),
    ]);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnEnteringDungeonRoom {
            dungeon_id,
            room_id,
            room_position: PyRep::Tuple(vec![
                PyRep::Real(room_pos[0]),
                PyRep::Real(room_pos[1]),
                PyRep::Real(room_pos[2]),
            ]),
            instance_id,
            dungeon_values: values_dict.clone(),
        },
    );
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDungeonValues {
            dungeon_id,
            values: values_dict,
        },
    );
    if let Some(room_objective_id) = v24_progression_objective_id_for_room(dungeon_id, room_id) {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnProgressionRoomJoined {
                progression_name_id: dungeon_id,
                objective_id: room_objective_id,
                task_widget_states: PyRep::List(Vec::new()),
                objective_history: Vec::new(),
                room_id,
            },
        );
    }

    let row = build_util_row(
        &[
            "instanceID",
            "dungeonID",
            "dungeonName",
            "dungeonNameID",
            "solarSystemID",
            "expiryTime",
        ],
        vec![
            PyRep::Integer(instance_id),
            PyRep::Integer(dungeon_id),
            PyRep::String(archetype.to_string()),
            PyRep::None,
            PyRep::Integer(i64::from(sys_id)),
            PyRep::Integer(expiry_ft),
        ],
    );
    if matches!(category, "Expedition" | "DED" | "CombatSignature") {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnEscalatingPathDungeonEntered { row },
        );
    } else {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnDistributionDungeonEntered { row },
        );
    }

    if completed_now {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnDungeonCompleted {
                dungeon_id: i64::from(dungeon_id),
            },
        );
    }
}

/// Emits `OnExitingDungeon(dungeonID)` if `ship_pos` is departing an active PvE dungeon pocket.
pub fn emit_exiting_dungeon_on_warp_if_present(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    ship_pos: [f64; 3],
) {
    let found_did = try_space_dungeon_pve_hooks(&ctx.sde)
        .and_then(|hooks| (hooks.find_active_dungeon_id_for_exit)(ctx, sys_id, ship_pos));
    if let Some(dungeon_id) = found_did {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnExitingDungeon {
                dungeon_id: i64::from(dungeon_id),
            },
        );
    }
}

/// Emits `OnDungeonEdit(dungeonID, roomID, roomPos)` on GM dungeon editor room load/edit.
pub fn emit_dungeon_edit(
    ctx: &ServerContext,
    char_id: i64,
    dungeon_id: i64,
    room_id: i64,
    room_pos: [f64; 3],
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDungeonEdit {
            dungeon_id,
            room_id,
            room_pos: PyRep::Tuple(vec![
                PyRep::Real(room_pos[0]),
                PyRep::Real(room_pos[1]),
                PyRep::Real(room_pos[2]),
            ]),
        },
    );
}

/// Emits `OnDroneActivityChange(droneID, activityID, activity)` to the controlling pilot.
pub fn emit_drone_activity_change(
    ctx: &ServerContext,
    char_id: i64,
    drone_id: i64,
    activity_id: i64,
    activity: Option<&str>,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDroneActivityChange {
            drone_id,
            activity_id,
            activity: activity.map(str::to_string),
        },
    );
}

/// Emits `OnGodmaEffectInfo` for synthetic non-inventory test modules
/// (`ctx.db.get_item(module_id).is_none()`). Already-primed fitted modules in
/// `ctx.db.items` must NOT receive `OnGodmaEffectInfo` or `OnGodmaPrimeItem` on
/// space activation or `SetModuleOnline` (`effect_name == "online"`), because
/// `StateManager.RefreshItemEffects` replaces the `blue.DBRow` entries in
/// `effectsByItemEffect[itemID]` and orphans `ModuleButton.def_effect.dbrow`
/// (`#975`, `#1073`).
#[allow(clippy::too_many_arguments)]
pub fn emit_module_activation_godma_notifications(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    module_type_id: u32,
    effect_name: &str,
    duration_s: f64,
    target_id_opt: Option<i64>,
) {
    if ctx.db.get_item(module_id).is_some() {
        return;
    }
    let Some(effect_id) = crate::router::binding::effect_id_for_module_sde(
        &ctx.sde,
        module_type_id,
        Some(effect_name),
    ) else {
        return;
    };
    let now_ft = ctx.now_system_sim_filetime_for_ship(char_id, ship_id);
    let dur_ms_f64 = (duration_s.max(1.0)) * 1_000.0;
    let dur_ms = dur_ms_f64.round() as i64;
    let active_effect_line = PyRep::List(vec![
        PyRep::Integer(module_id),
        PyRep::Integer(char_id),
        PyRep::Integer(ship_id),
        target_id_opt.map(PyRep::Integer).unwrap_or(PyRep::None),
        PyRep::None,
        PyRep::List(Vec::new()),
        PyRep::Integer(effect_id),
        PyRep::Integer(now_ft.as_ticks()),
        PyRep::Integer(dur_ms.max(0)),
        PyRep::Integer(0),
    ]);
    let active_effects = PyRep::Dict(vec![(PyRep::Integer(effect_id), active_effect_line)]);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnGodmaEffectInfo {
            item_id: module_id,
            type_id: i64::from(module_type_id),
            active_effects,
            time: now_ft,
        },
    );
}

pub(crate) fn finish_flushed_module_ewar(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    ship_id: i64,
    module_id: i64,
    snap: ModuleEwarFlushSnapshot,
) -> Vec<i64> {
    let ewar_targets: Vec<(i64, &'static str)> = if !snap.started_targets.is_empty() {
        snap.started_targets
    } else {
        snap.projected_targets
            .into_iter()
            .map(|target| {
                let disables_mwd = ctx
                    .sde
                    .types
                    .get(&target.source_module_type_id)
                    .is_some_and(|t| t.group_id == 52)
                    && eve_dogma::eval_warp_scrambler_effects(
                        &[&target.effective_module],
                        &[0.0],
                        &ctx.sde,
                    )
                    .blocks_mwd;
                let space_hooks = try_space_dungeon_pve_hooks(&ctx.sde);
                let jamming_type = ctx
                    .sde
                    .types
                    .get(&target.source_module_type_id)
                    .and_then(|mod_type| {
                        space_hooks.as_ref().and_then(|hooks| {
                            (hooks.ewar_jamming_type)(
                                mod_type,
                                target.charge_type_id,
                                disables_mwd,
                                None,
                            )
                        })
                    })
                    .unwrap_or("electronic");
                (target.target_ship_id, jamming_type)
            })
            .collect()
    };
    if !snap.affected_ships.is_empty() {
        {
            let mut fit_guard = ctx.ship_fittings.write().unwrap_or_else(|e| e.into_inner());
            for &sid in &snap.affected_ships {
                if let Some(fit) = fit_guard.get_mut(&sid) {
                    fit.remove_projected_ewar(module_id, &ctx.sde);
                }
            }
        }
        for &sid in &snap.affected_ships {
            ctx.push_fit_projection_for_ship(sid);
        }
    }
    if !snap.remote_assistance_affected_ships.is_empty() {
        let can_push = eve_db::lock_rank::held_lock_ranks().is_empty();
        for &sid in &snap.remote_assistance_affected_ships {
            if can_push {
                ctx.invalidate_and_push_fit(sid);
            } else {
                ctx.invalidate_ship_fitting_cache_only(sid);
            }
        }
    }
    for (target_sid, jamming_type) in ewar_targets {
        let mut notified = false;
        if char_id > 0 {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                OnEwarEnd {
                    source_ball_id: ship_id,
                    module_id,
                    target_ball_id: target_sid,
                    jamming_type: jamming_type.into(),
                },
            );
            notified = true;
        }
        let target_owner = ctx
            .db
            .with_snapshot(|db_snap| db_snap.items.get(&target_sid).map(|i| i.owner_id))
            .unwrap_or(0);
        if target_owner > 0 && target_owner != char_id {
            ctx.emit_typed(
                NotificationTarget::Character(target_owner),
                OnEwarEnd {
                    source_ball_id: ship_id,
                    module_id,
                    target_ball_id: target_sid,
                    jamming_type: jamming_type.into(),
                },
            );
            notified = true;
        }
        if !notified {
            if let Some(sys_id) = solar_system_id {
                ctx.emit_typed_with_id_type(
                    NotificationTarget::SolarSystem(sys_id),
                    "solarsystemid",
                    OnEwarEnd {
                        source_ball_id: ship_id,
                        module_id,
                        target_ball_id: target_sid,
                        jamming_type: jamming_type.into(),
                    },
                );
            }
        }
    }
    snap.affected_ships
}

/// Removes active/projected EWAR state for `(ship_id, module_id)` and emits
/// `OnEwarEnd(sourceBallID, moduleID, targetBallID, jammingType)` without purging
/// a still-fitted module from `godma.StateManager.invitems`.
pub fn flush_module_ewar_end(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    ship_id: i64,
    module_id: i64,
) -> Vec<i64> {
    let allow_db_source_fallback = ctx.db.with_snapshot(|s| {
        s.items
            .get(&module_id)
            .is_some_and(|i| i.location_id == ship_id)
    });

    let mut merged = ModuleEwarFlushSnapshot::default();
    for (sid, handle) in ctx.systems.active_system_handles() {
        let view = handle.view();
        let may_hold_state = solar_system_id == Some(sid)
            || view.ewar.active_ewar_starts.contains_key(&(ship_id, module_id))
            || view
                .ewar
                .projected_ewar_sources
                .get(&module_id)
                .copied()
                .is_some_and(|src| src == ship_id)
            || (allow_db_source_fallback
                && view
                    .ewar
                    .projected_ewar
                    .values()
                    .any(|list| list.iter().any(|e| e.source_module_id == module_id)))
            || view.ewar.remote_assistance.values().any(|list| {
                list.iter()
                    .any(|e| e.source_ship_id == ship_id && e.module_id == module_id)
            });
        if !may_hold_state {
            continue;
        }
        if let Ok(snap) = handle.flush_module_ewar_sync(ship_id, module_id, allow_db_source_fallback) {
            merged.started_targets.extend(snap.started_targets);
            merged.projected_targets.extend(snap.projected_targets);
            for aff_sid in snap.affected_ships {
                if !merged.affected_ships.contains(&aff_sid) {
                    merged.affected_ships.push(aff_sid);
                }
            }
            for aff_sid in snap.remote_assistance_affected_ships {
                if !merged.remote_assistance_affected_ships.contains(&aff_sid) {
                    merged.remote_assistance_affected_ships.push(aff_sid);
                }
            }
        }
    }
    finish_flushed_module_ewar(ctx, char_id, solar_system_id, ship_id, module_id, merged)
}

/// Emits `OnGodmaFlushLocationProfile(shipID, ("effect", moduleID))` (only safe when
/// `module_id` is actually leaving `ship_id`, because client `StateManager.PurgeEntry`
/// deletes `module_id` from `godma.invitems`) and cleans up any projected EWAR.
// parity: notify:OnGodmaFlushLocationProfile
pub fn flush_module_profile_and_ewar_end(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    ship_id: i64,
    module_id: i64,
) -> Vec<i64> {
    if ship_id > 0 && module_id > 0 && module_id != ship_id {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnGodmaFlushLocationProfile {
                location_id: ship_id,
                profile_id: PyRep::Tuple(vec![
                    PyRep::String("effect".into()),
                    PyRep::Integer(module_id),
                ]),
            },
        );
    }
    flush_module_ewar_end(ctx, char_id, solar_system_id, ship_id, module_id)
}

/// Flushes all active EWAR projections and remote assistance originating from OR targeting `ship_id`,
/// emitting `OnEwarEnd` to both attacker and victim.
pub fn flush_ship_all_ewar_sync(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    ship_id: i64,
) -> Vec<(i64, i64)> {
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    let mut unresolved: Vec<i64> = Vec::new();
    for (_, handle) in ctx.systems.active_system_handles() {
        let view = handle.view();
        for (&(src_sid, mod_id), targets) in &view.ewar.active_ewar_starts {
            if (src_sid == ship_id || targets.iter().any(|&(tid, _)| tid == ship_id))
                && !pairs.contains(&(src_sid, mod_id))
            {
                pairs.push((src_sid, mod_id));
            }
        }
        for (&mod_id, &src_sid) in &view.ewar.projected_ewar_sources {
            if src_sid == ship_id && !pairs.contains(&(src_sid, mod_id)) {
                pairs.push((src_sid, mod_id));
            }
        }
        if let Some(list) = view.ewar.projected_ewar.get(&ship_id) {
            for eff in list {
                let mod_id = eff.source_module_id;
                if let Some(&src_sid) = view.ewar.projected_ewar_sources.get(&mod_id) {
                    if src_sid > 0 && !pairs.contains(&(src_sid, mod_id)) {
                        pairs.push((src_sid, mod_id));
                    }
                } else if !unresolved.contains(&mod_id) {
                    unresolved.push(mod_id);
                }
            }
        }
        for (&tgt_sid, list) in &view.ewar.remote_assistance {
            for entry in list {
                if (entry.source_ship_id == ship_id || tgt_sid == ship_id)
                    && entry.source_ship_id > 0
                    && !pairs.contains(&(entry.source_ship_id, entry.module_id))
                {
                    pairs.push((entry.source_ship_id, entry.module_id));
                }
            }
        }
    }
    if !unresolved.is_empty() {
        ctx.db.with_snapshot(|s| {
            for mod_id in unresolved {
                if let Some(src_sid) = s.items.get(&mod_id).map(|i| i.location_id).filter(|&sid| sid > 0) {
                    if !pairs.contains(&(src_sid, mod_id)) {
                        pairs.push((src_sid, mod_id));
                    }
                }
            }
        });
    }
    let space_hooks = try_space_dungeon_pve_hooks(&ctx.sde);
    for &(src_sid, mod_id) in &pairs {
        let src_char = if src_sid == ship_id && char_id > 0 {
            char_id
        } else {
            ctx.db
                .with_snapshot(|s| s.items.get(&src_sid).map(|i| i.owner_id))
                .unwrap_or(0)
        };
        let _ = flush_module_ewar_end(ctx, src_char, solar_system_id, src_sid, mod_id);
        if let Some(hooks) = space_hooks.as_ref() {
            (hooks.remove_projected_remote_assistance)(ctx, src_sid, mod_id);
        }
    }
    pairs
}

/// Emits `OnJamStart(sourceBallID, moduleID, targetBallID, "electronic", startTime, durationMs)`
/// when an ECM jam cycle lands on `target_id`.
pub fn emit_ecm_jam_landed(
    ctx: &ServerContext,
    sys_id: u32,
    _attacker_char_id: i64,
    attacker_ship_id: i64,
    module_id: i64,
    target_id: i64,
    duration_s: f64,
) {
    let now_ft = ctx.now_system_sim_filetime(Some(sys_id));
    let duration_ms = (duration_s.max(1.0)) * 1_000.0;
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnJamStart {
            source_ball_id: attacker_ship_id,
            module_id,
            target_ball_id: target_id,
            jamming_type: "electronic".into(),
            start_time: now_ft,
            duration: duration_ms,
        },
    );
}

/// Emits `OnFleetBoosted(moduleTypeID, numBoosted)` to the command-burst activator.
pub fn emit_fleet_boosted(
    ctx: &ServerContext,
    char_id: i64,
    module_type_id: u32,
    num_boosted: usize,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnFleetBoosted {
            module_type_id: i64::from(module_type_id),
            num_boosted: num_boosted as i64,
        },
    );
}

/// Emits `OnFleetJumpBeaconDeployableChange(deployableID, solarsystemID, beaconID, ownerID, active)`
/// to `fleet_id` when a Mobile Cynosural Beacon (`group_id == 4093`) is anchored or scooped.
pub fn emit_fleet_jump_beacon_deployable_change(
    ctx: &ServerContext,
    fleet_id_opt: Option<i64>,
    item_id: i64,
    sys_id: u32,
    owner_char_id: i64,
    active: bool,
) {
    let Some(fleet_id) = fleet_id_opt.filter(|&f| f > 0) else {
        return;
    };
    ctx.emit_typed(
        NotificationTarget::Fleet(fleet_id),
        OnFleetJumpBeaconDeployableChange {
            deployable_id: item_id,
            solar_system_id: i64::from(sys_id),
            beacon_id: item_id,
            owner_id: owner_char_id,
            active,
        },
    );
}

/// Emits `OnInfluenceUpdate(taleID, newInfluenceData)` across the incursion's constellation systems.
pub fn emit_incursion_influence_update(
    ctx: &ServerContext,
    constellation_id: u32,
    new_influence: f64,
) {
    let now_ft = ctx.now_blueos_filetime_ticks();
    let data = PyRep::keyval([
        ("influence", PyRep::Real(new_influence.clamp(0.0, 1.0))),
        ("lastUpdated", PyRep::Integer(now_ft)),
    ]);
    let tale_id = i64::from(constellation_id);
    for (&sys_id, sys_rec) in &ctx.sde.solar_systems {
        if sys_rec.constellation_id == constellation_id {
            ctx.emit_typed(
                NotificationTarget::SolarSystem(sys_id),
                OnInfluenceUpdate {
                    tale_id,
                    new_influence_data: data.clone(),
                },
            );
        }
    }
}

/// Emits `OnJumpCloakUpdated(shipID, endTimeFt, durationFt)` (`60s` = `600_000_000` ticks)
/// when gate or wormhole jump cloak begins in the destination solar system.
pub fn emit_jump_cloak_started(ctx: &ServerContext, char_id: i64, ship_id: i64) {
    let duration_ft: i64 = 600_000_000;
    let end_ft = ctx
        .now_system_sim_filetime_for_ship(char_id, ship_id)
        .saturating_add_ticks(duration_ft);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnJumpCloakUpdated {
            ship_id,
            end_time: end_ft,
            duration: duration_ft,
        },
    );
}

/// Emits `OnJumpCloakCancelled(shipID)` and/or `OnInvulnCancelled(shipID)` when initiating warp
/// breaks an active gate-cloak or undock/jump invulnerability timer.
pub fn emit_warp_cloak_or_invuln_cancelled(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    had_gate_cloak: bool,
    had_invuln: bool,
) {
    if had_gate_cloak {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnJumpCloakCancelled { ship_id },
        );
    }
    if had_invuln {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnInvulnCancelled { ship_id },
        );
    }
}

/// Emits `OnKillNotification()` (`0` args, `id_type = "charid"`) to the victim and final-blow pilot.
pub fn emit_kill_notifications(ctx: &ServerContext, victim_char_id: i64, attacker_char_id: i64) {
    if victim_char_id > 0 {
        ctx.emit_typed(
            NotificationTarget::Character(victim_char_id),
            OnKillNotification,
        );
    }
    if attacker_char_id > 0 && attacker_char_id != victim_char_id {
        ctx.emit_typed(
            NotificationTarget::Character(attacker_char_id),
            OnKillNotification,
        );
    }
}

/// Emits `OnLocalHackProgressUpdated(hackedObjectID, hackProgress)` (`id_type = "solarsystemid"`).
pub fn emit_local_hack_progress_updated(
    ctx: &ServerContext,
    sys_id: u32,
    container_id: i64,
    progress: f64,
) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnLocalHackProgressUpdated {
            hacked_object_id: container_id,
            hack_progress: progress.clamp(0.0, 1.0),
        },
    );
}

/// Emits `OnMatchFound()`, `OnProvingGroundsMatchFound()`, and
/// `OnAddExpiryDurationForAbyssalPvpContent(endTimeFt)` to matched pilots.
pub fn emit_pvp_match_found_and_expiry(ctx: &ServerContext, char_id: i64, expires_at_unix: u64) {
    let end_ft = ctx.virtual_unix_expiry_to_sim_filetime_for_char(char_id, expires_at_unix);
    ctx.emit_typed(NotificationTarget::Character(char_id), OnMatchFound);
    crate::services::notify_emitters_tournaments_anomalies::emit_proving_grounds_match_found(ctx, char_id);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnAddExpiryDurationForAbyssalPvpContent { end_time: end_ft },
    );
}

/// Emits `OnMatchMakingFailure(errors)` when `pvpFilamentMgr.JoinPVPQueue` validation fails.
pub fn emit_pvp_matchmaking_failure(ctx: &ServerContext, char_id: i64, error_code: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnMatchMakingFailureCodes {
            errors: vec![error_code],
        },
    );
}

/// Emits `DoDestinyUpdates(updates)` batch destiny update notification.
pub fn emit_destiny_updates(ctx: &ServerContext, char_id: i64, updates: Vec<PyRep>) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        DoDestinyUpdates { updates },
    );
}

/// Emits `OnCloakModuleForceDeactivated(notifyMsg, notifyArgs)` upon forced decloak.
pub fn emit_cloak_module_force_deactivated(
    ctx: &ServerContext,
    char_id: i64,
    reason: &str,
    dist_m: f64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnCloakModuleForceDeactivated {
            notify_msg: reason.to_string(),
            notify_args: PyRep::Dict(vec![
                (PyRep::String("distance".into()), PyRep::Real(dist_m)),
            ]),
        },
    );
}

/// Emits `OnComponentRemovedSystemEnvironment(solarSystemID)` when a solar system environment is cleared.
pub fn emit_component_removed_system_environment(ctx: &ServerContext, sys_id: u32) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnComponentRemovedSystemEnvironment {
            solar_system_id: i64::from(sys_id),
        },
    );
}

/// Emits `OnDeathzoneStateUpdate(solarSystemID, shipID, trackingData)` when entering/exiting an Abyssal deathzone.
pub fn emit_deathzone_state_update(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    ship_id: i64,
    in_danger: bool,
    time_remaining_ms: f64,
) {
    let tracking_data = if in_danger {
        let now_ft = ctx.now_blueos_filetime_ticks();
        let remaining_ft = (time_remaining_ms.max(0.0) * 10_000.0).round() as i64;
        PyRep::keyval([
            ("damageStartTimestamp", PyRep::Integer(now_ft)),
            (
                "damageMaxTimestamp",
                PyRep::Integer(now_ft.saturating_add(remaining_ft)),
            ),
            ("dangerLevel", PyRep::Real(1.0)),
        ])
    } else {
        PyRep::None
    };
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDeathzoneStateUpdate {
            solar_system_id: i64::from(sys_id),
            ship_id,
            tracking_data,
        },
    );
}

/// Emits `OnDungeonCameraInterest(itemID, speed, duration)` to focus the camera on a dungeon object.
pub fn emit_dungeon_camera_interest(
    ctx: &ServerContext,
    char_id: i64,
    item_id: i64,
    speed: f64,
    duration: f64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDungeonCameraInterest {
            item_id,
            speed,
            duration,
        },
    );
}

/// Emits `OnDungeonTriggerAmbientSound(dungeonID, soundID, entityItemID)` (`3` args).
pub fn emit_dungeon_trigger_ambient_sound(
    ctx: &ServerContext,
    char_id: i64,
    dungeon_id: i64,
    sound_id: &str,
    entity_item_id: i64,
    _emitter_id: i64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDungeonTriggerAmbientSound3Str {
            dungeon_id,
            sound_id: sound_id.to_string(),
            entity_item_id,
        },
    );
}

/// Emits `OnDungeonTriggerAudio(dungeonID, audioUrl)`.
pub fn emit_dungeon_trigger_audio(
    ctx: &ServerContext,
    char_id: i64,
    dungeon_id: i64,
    audio_url: &str,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDungeonTriggerAudio {
            dungeon_id,
            audio_url: audio_url.to_string(),
        },
    );
}

/// Emits `OnDungeonTriggerMessage(messageType, messageID)`.
pub fn emit_dungeon_trigger_message(
    ctx: &ServerContext,
    char_id: i64,
    message_type: &str,
    message_id: i64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDungeonTriggerMessageStr {
            message_type: message_type.to_string(),
            message_id,
        },
    );
}

/// Emits `OnDungeonTriggerMusic(dungeonID, musicTriggerID)`.
pub fn emit_dungeon_trigger_music(
    ctx: &ServerContext,
    char_id: i64,
    dungeon_id: i64,
    music_trigger_id: i64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDungeonTriggerMusic {
            dungeon_id,
            music_trigger_id,
        },
    );
}

/// Emits `OnEnterTournamentSystem()` to open the tournament match status window.
pub fn emit_enter_tournament_system(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnEnterTournamentSystem,
    );
}

/// Emits `OnLeaveTournamentSystem()` to close the tournament match status window.
pub fn emit_leave_tournament_system(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnLeaveTournamentSystem,
    );
}

/// Emits `OnEssReserveBankInventoryFull()` to the solar system when reserve bank capacity is reached.
pub fn emit_ess_reserve_bank_inventory_full(ctx: &ServerContext, sys_id: u32) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnEssReserveBankInventoryFull,
    );
}

/// Emits `OnJumpQueueUpdate(solarSystemID, space, queue, jumpKeys, keyLife)`.
pub fn emit_jump_queue_update(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    space: i64,
    queue: i64,
    jump_keys: Vec<i64>,
    key_life: i64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnJumpQueueUpdate {
            solar_system_id: i64::from(sys_id),
            space,
            queue,
            jump_keys,
            key_life,
        },
    );
}

#[cfg(test)]
#[path = "notify_emitters_space_dungeons_tests.rs"]
mod notify_emitters_space_dungeons_tests;

