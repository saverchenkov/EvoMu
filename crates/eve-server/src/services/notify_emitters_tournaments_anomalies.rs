//! `notify_emitters_tournaments_anomalies` — Server-side V24 notification emitters for Tournaments & Anomalies
//! (Proving Grounds, Tournaments, Scanning/SignalTracker, Dungeon Instances & Room Triggers,
//! Progression & Conversations, Tales, System Effects, ESS, Mining, Industry, SimClock,
//! Abyssal/Zarzakh Deathzone & WhiteOut, and Map Heatmaps).

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use crate::router::cache_notifications::PendingMachoNotification;
use crate::router::notify_registry::{
    build_pending_typed_notification, emit_typed_target_to_char_capped,
    emit_typed_target_to_char_with_id_type, push_pending_char_notification_256,
    DoSimClockRebase, OnAnalysisKreditsChange, OnComponentRemovedSystemEnvironment,
    OnCosmicAnomalyAdded, OnDeathzoneStateUpdate, OnDungeonCameraInterest,
    OnDungeonInstanceAdded, OnDungeonInstanceRemoved, OnDungeonTriggerAmbientSound3Str,
    OnDungeonTriggerAudio, OnDungeonTriggerMessageStr, OnDungeonTriggerMusic,
    OnEnterTournamentSystem, OnInfluenceUpdate, OnLeaveTournamentSystem, OnMatchMakingFailure,
    OnOreMinedByOther, OnProbeWarpEnd, OnProgressionLeft, OnProvingGroundsMatchFound,
    OnSignalTrackerFullState, OnSpaceWhiteOutStart, OnSystemActivityUpdated,
    OnSystemEffectStarted, OnSystemWideEffectStart, OnSystemWideEffectStop, OnTaleData,
    OnTaleRemove, OnTournamentMatchStateChange, OnUpdateSystemWideEffectsInfo, TypedNotification,
};
use crate::router::{NotificationTarget, ServerContext};
use eve_db::lock_rank::AnyRwLock;
use eve_proto::PyRep;
use glam::DVec3;

// ---------------------------------------------------------------------------
// 1. Proving Grounds & Tournaments
// ---------------------------------------------------------------------------

pub fn emit_proving_grounds_match_found(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnProvingGroundsMatchFound {},
    );
}

pub fn emit_pvp_matchmaking_failure(ctx: &ServerContext, char_id: i64, errors: Vec<String>) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnMatchMakingFailure { errors },
    );
}

pub fn emit_enter_tournament_system(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnEnterTournamentSystem {},
    );
}

pub fn emit_leave_tournament_system(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnLeaveTournamentSystem {},
    );
}

pub fn emit_tournament_match_state_change(
    ctx: &ServerContext,
    red_points: i64,
    blue_points: i64,
    match_status: i64,
    red_pilots: &[i64],
    blue_pilots: &[i64],
    referees: &[i64],
) {
    let mut notified = HashSet::new();
    for &cid in red_pilots {
        if cid > 0 && notified.insert(cid) {
            ctx.emit_typed(
                NotificationTarget::Character(cid),
                OnTournamentMatchStateChange {
                    red_points,
                    blue_points,
                    my_team: 0,
                    match_status,
                },
            );
        }
    }
    for &cid in blue_pilots {
        if cid > 0 && notified.insert(cid) {
            ctx.emit_typed(
                NotificationTarget::Character(cid),
                OnTournamentMatchStateChange {
                    red_points,
                    blue_points,
                    my_team: 1,
                    match_status,
                },
            );
        }
    }
    for &cid in referees {
        if cid > 0 && notified.insert(cid) {
            ctx.emit_typed(
                NotificationTarget::Character(cid),
                OnTournamentMatchStateChange {
                    red_points,
                    blue_points,
                    my_team: -1,
                    match_status,
                },
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Scanning, SignalTracker, Dungeon Instances, & Probes
// ---------------------------------------------------------------------------

pub fn emit_cosmic_anomaly_added_for_system(
    ctx: &ServerContext,
    solar_system_id: u32,
    anomaly_id: &str,
    instance_id: i64,
    dungeon_id: i64,
    dungeon_name: &str,
) {
    let dungeon_name_id = u32::try_from(dungeon_id)
        .ok()
        .and_then(|did| ctx.sde.dungeon_name_id(did))
        .map_or(PyRep::None, |id| PyRep::Integer(i64::from(id)));
    let anomaly = PyRep::keyval([
        ("targetID", PyRep::String(anomaly_id.into())),
        ("instanceID", PyRep::Integer(instance_id)),
        ("dungeonID", PyRep::Integer(dungeon_id)),
        ("dungeonName", PyRep::String(dungeon_name.into())),
        ("dungeonNameID", dungeon_name_id),
        ("solarSystemID", PyRep::Integer(i64::from(solar_system_id))),
    ]);
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnCosmicAnomalyAdded { anomaly },
    );
}

pub fn emit_dungeon_instance_added(
    ctx: &ServerContext,
    solar_system_id: u32,
    instance_id: i64,
    dungeon_id: i64,
    sig_id: &str,
    scan_strength: f64,
) {
    let instance = PyRep::keyval([
        ("instanceID", PyRep::Integer(instance_id)),
        ("dungeonID", PyRep::Integer(dungeon_id)),
        ("signatureID", PyRep::String(sig_id.into())),
        ("scanStrengthValue", PyRep::Real(scan_strength.max(0.01))),
    ]);
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnDungeonInstanceAdded {
            solar_system_id: i64::from(solar_system_id),
            instance,
        },
    );
}

pub fn emit_dungeon_instance_removed(
    ctx: &ServerContext,
    solar_system_id: u32,
    instance_id: i64,
    sig_id: &str,
    dungeon_id: i64,
) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnDungeonInstanceRemoved {
            solar_system_id: i64::from(solar_system_id),
            instance_id,
            signature_id: sig_id.into(),
            dungeon_id,
        },
    );
}

pub fn emit_probe_warp_end(ctx: &ServerContext, char_id: i64, probe_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnProbeWarpEnd { probe_id },
    );
}

/// Resolved SDE dungeon metadata for a cosmic anomaly site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AnomalyDungeonMetadata {
    pub dungeon_id: u32,
    pub dungeon_name_id: Option<u32>,
    pub archetype_id: u32,
    pub faction_id: u32,
    pub difficulty: u32,
    pub scan_strength_attribute: i64,
}

/// Maps an anomaly's SDE archetype (or fallback anomaly type name) to the client's
/// `scan*Strength` dogma attribute ID (`208` Radar, `209` Ladar, `210` Magnetometric, `211` Gravimetric).
pub(crate) fn scan_strength_attribute_for_anomaly(anom_type: &str, archetype_id: u32) -> i64 {
    match archetype_id {
        45 => 208, // scanRadarStrength (Data)
        30 => 209, // scanLadarStrength (Gas)
        44 => 210, // scanMagnetometricStrength (Relic)
        27 | 28 => 211, // scanGravimetricStrength (Ore / Ice)
        _ => match anom_type.trim().to_ascii_lowercase().as_str() {
            "data" | "data site" => 208,
            "gas" | "gas site" => 209,
            "relic" | "relic site" => 210,
            _ => 211,
        },
    }
}

/// Resolves canonical SDE dungeon metadata (dungeon ID, localized name ID, archetype, faction,
/// difficulty, and scan strength attribute) for a [`eve_db::CosmicAnomalyRecord`].
pub(crate) fn resolve_anomaly_dungeon_metadata(
    sde: &eve_sde::SdeRegistry,
    anom: &eve_db::CosmicAnomalyRecord,
) -> AnomalyDungeonMetadata {
    let parsed_dungeon_id = anom
        .anomaly_id
        .strip_prefix("DNG-")
        .and_then(|rest| rest.split('-').next())
        .and_then(|num| num.parse::<u32>().ok())
        .filter(|&id| id > 0);

    let anom_name = anom.name.trim();
    let by_id = parsed_dungeon_id.and_then(|id| sde.dungeons.get(&id));
    let by_name = if by_id.is_none() && !anom_name.is_empty() {
        sde.dungeons
            .values()
            .filter(|d| d.name.trim().eq_ignore_ascii_case(anom_name))
            .min_by_key(|d| (u8::from(d.archetype_id.is_none()), d.dungeon_id))
    } else {
        None
    };

    let lower_type = anom.anomaly_type.trim().to_ascii_lowercase();
    let (default_dungeon_id, default_archetype_id, default_faction_id, default_difficulty) =
        if matches!(lower_type.as_str(), "ore" | "oreanomaly" | "sovore") {
            (10_778_u32, 27_u32, 500_021_u32, 1_u32)
        } else if matches!(lower_type.as_str(), "icebelt" | "ice") {
            (5_496_u32, 28_u32, 500_021_u32, 2_u32)
        } else if matches!(lower_type.as_str(), "gas" | "gas site") {
            (1_427_u32, 30_u32, 500_021_u32, 2_u32)
        } else if matches!(lower_type.as_str(), "relic" | "relic site") {
            (1_612_u32, 44_u32, 500_011_u32, 2_u32)
        } else if matches!(lower_type.as_str(), "data" | "data site") {
            (1_617_u32, 45_u32, 500_010_u32, 2_u32)
        } else {
            (2_134_u32, 24_u32, 500_010_u32, 1_u32)
        };

    let matched = by_id.or(by_name).or_else(|| {
        sde.dungeons.get(&default_dungeon_id).or_else(|| {
            sde.dungeons
                .values()
                .filter(|d| d.archetype_id == Some(default_archetype_id))
                .min_by_key(|d| d.dungeon_id)
        })
    });

    let (dungeon_id, archetype_id, faction_id, difficulty) = if let Some(d) = matched {
        (
            d.dungeon_id,
            d.archetype_id.unwrap_or(default_archetype_id),
            d.faction_id.unwrap_or(default_faction_id),
            d.difficulty.unwrap_or(default_difficulty).clamp(1, 5),
        )
    } else {
        (
            parsed_dungeon_id.unwrap_or(default_dungeon_id),
            default_archetype_id,
            default_faction_id,
            default_difficulty,
        )
    };
    AnomalyDungeonMetadata {
        dungeon_id,
        dungeon_name_id: sde.dungeon_name_id(dungeon_id),
        archetype_id,
        faction_id,
        difficulty,
        scan_strength_attribute: scan_strength_attribute_for_anomaly(
            &anom.anomaly_type,
            archetype_id,
        ),
    }
}

/// Returns `true` when `sig` represents or collides with a cosmic anomaly and
/// must be excluded from client-facing signature maps/notifications so V24
/// `SignatureSiteData` never shadows `AnomalyBracket` on `OnSystemScanDone` (#1034).
pub(crate) fn is_anomaly_colliding_signature(
    sig: &eve_db::CosmicSignatureRecord,
    anom_ids: &HashSet<&str>,
) -> bool {
    matches!(sig.sig_group.as_str(), "SovOre" | "OreAnomaly" | "IceBelt")
        || anom_ids.contains(sig.signature_id.as_str())
}

pub fn emit_signal_tracker_full_state_for_system(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    sigs: &[eve_db::CosmicSignatureRecord],
) {
    let now_unix = ctx.now_unix();
    let (anom_dict, struct_dict, anom_ids) = ctx.db.with_snapshot(|snap| {
        let anom_ids: HashSet<String> = snap
            .cosmic_anomalies
            .get(&sys_id)
            .map(|list| list.iter().map(|a| a.anomaly_id.clone()).collect())
            .unwrap_or_default();
        let anoms: Vec<(PyRep, PyRep)> = snap
            .cosmic_anomalies
            .get(&sys_id)
            .map(|list| {
                list.iter()
                    .filter(|a| {
                        !a.cleared
                            && (a.lifetime_seconds == 0
                                || now_unix < a.created_unix.saturating_add(a.lifetime_seconds))
                    })
                    .enumerate()
                    .map(|(idx, a)| {
                        let meta = resolve_anomaly_dungeon_metadata(&ctx.sde, a);
                        (
                            PyRep::String(a.anomaly_id.clone()),
                            PyRep::keyval([
                                ("instanceID", PyRep::Integer((idx + 1) as i64)),
                                ("siteID", PyRep::String(a.anomaly_id.clone())),
                                ("targetID", PyRep::String(a.anomaly_id.clone())),
                                ("dungeonID", PyRep::Integer(i64::from(meta.dungeon_id))),
                                ("dungeonName", PyRep::String(a.name.clone())),
                                (
                                    "dungeonNameID",
                                    meta.dungeon_name_id
                                        .map_or(PyRep::None, |id| PyRep::Integer(i64::from(id))),
                                ),
                                ("anomalyType", PyRep::String(a.anomaly_type.clone())),
                                ("archetypeID", PyRep::Integer(i64::from(meta.archetype_id))),
                                ("difficulty", PyRep::Integer(i64::from(meta.difficulty))),
                                ("factionID", PyRep::Integer(i64::from(meta.faction_id))),
                                ("scanStrength", PyRep::Real(a.signal_strength)),
                                ("signalStrength", PyRep::Real(a.signal_strength)),
                                ("scanStrengthAttribute", PyRep::Integer(meta.scan_strength_attribute)),
                                ("deviation", PyRep::Real(0.0)),
                                ("groupID", PyRep::None),
                                ("typeID", PyRep::None),
                                ("expiryTime", PyRep::None),
                                ("isSiteExpired", PyRep::Bool(false)),
                                ("allowedTypes", PyRep::None),
                                (
                                    "position",
                                    PyRep::Tuple(vec![
                                        PyRep::Real(a.position[0]),
                                        PyRep::Real(a.position[1]),
                                        PyRep::Real(a.position[2]),
                                    ]),
                                ),
                            ]),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let structs: Vec<(PyRep, PyRep)> = snap
            .structures
            .values()
            .filter(|st| st.solar_system_id == sys_id)
            .map(|st| {
                (
                    PyRep::Integer(st.structure_id),
                    PyRep::keyval([
                        ("itemID", PyRep::Integer(st.structure_id)),
                        ("targetID", PyRep::Integer(st.structure_id)),
                        ("typeID", PyRep::Integer(i64::from(st.type_id))),
                        (
                            "groupID",
                            PyRep::Integer(i64::from(
                                ctx.sde
                                    .types
                                    .get(&st.type_id)
                                    .map(|t| t.group_id)
                                    .unwrap_or(1657),
                            )),
                        ),
                        ("categoryID", PyRep::Integer(65)),
                        ("name", PyRep::String(st.name.clone())),
                        (
                            "position",
                            PyRep::Tuple(vec![
                                PyRep::Real(st.position[0]),
                                PyRep::Real(st.position[1]),
                                PyRep::Real(st.position[2]),
                            ]),
                        ),
                    ]),
                )
            })
            .collect();
        (PyRep::Dict(anoms), PyRep::Dict(structs), anom_ids)
    });

    let anom_id_refs: HashSet<&str> = anom_ids.iter().map(String::as_str).collect();
    let sig_dict = PyRep::Dict(
        sigs.iter()
            .filter(|s| {
                !s.collapsed
                    && !is_anomaly_colliding_signature(
                        s,
                        &anom_id_refs,
                    )
            })
            .map(|s| {
                (
                    PyRep::String(s.signature_id.clone()),
                    PyRep::keyval([
                        ("targetID", PyRep::String(s.signature_id.clone())),
                        ("sigGroup", PyRep::String(s.sig_group.clone())),
                        ("typeName", PyRep::String(s.type_name.clone())),
                        ("scanStrength", PyRep::Real(s.signal_strength)),
                        ("difficulty", PyRep::Integer(1)),
                        ("dungeonID", PyRep::None),
                        ("archetypeID", PyRep::None),
                        ("deviation", PyRep::Real(0.0)),
                        (
                            "position",
                            PyRep::Tuple(vec![
                                PyRep::Real(s.position[0]),
                                PyRep::Real(s.position[1]),
                                PyRep::Real(s.position[2]),
                            ]),
                        ),
                    ]),
                )
            })
            .collect(),
    );

    let static_sites: Vec<(PyRep, PyRep)> = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|sys| {
            sys.stations
                .iter()
                .map(|st| {
                    (
                        PyRep::Integer(st.station_id),
                        PyRep::keyval([
                            ("siteID", PyRep::Integer(st.station_id)),
                            ("instanceID", PyRep::Integer(st.station_id)),
                            ("groupID", PyRep::Integer(15)),
                            ("typeID", PyRep::Integer(i64::from(st.station_type_id))),
                            ("dungeonID", PyRep::None),
                            ("dungeonNameID", PyRep::None),
                            ("factionID", PyRep::None),
                            (
                                "position",
                                PyRep::Tuple(vec![
                                    PyRep::Real(st.position.x),
                                    PyRep::Real(st.position.y),
                                    PyRep::Real(st.position.z),
                                ]),
                            ),
                        ]),
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let full_state = PyRep::Tuple(vec![
        anom_dict,
        sig_dict,
        PyRep::Dict(static_sites),
        struct_dict,
    ]);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnSignalTrackerFullState {
            solar_system_id: i64::from(sys_id),
            full_state,
            should_remove_old_sites: true,
        },
    );
}

// ---------------------------------------------------------------------------
// 3. Dungeon Room Trigger Notifications
// ---------------------------------------------------------------------------

pub fn push_dungeon_room_trigger_notify_typed<N: TypedNotification>(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    recipient_char_id: i64,
    notif: N,
) {
    if recipient_char_id <= 0 {
        return;
    }
    let (Some(pend), Some(tx)) = (pending_notifications, notify_tx) else {
        return;
    };
    let notif = build_pending_typed_notification(
        db.next_notification_seq_id(),
        recipient_char_id,
        None,
        N::DEFAULT_ID_TYPE,
        db.clock().now_blueos_filetime_ticks(),
        notif,
    );
    push_pending_char_notification_256(pend, Some(tx), recipient_char_id, notif);
}

#[allow(clippy::too_many_arguments)]
pub fn emit_dungeon_camera_interest_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    item_id: i64,
    speed: f64,
    duration: f64,
) {
    push_dungeon_room_trigger_notify_typed(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        OnDungeonCameraInterest {
            item_id,
            speed,
            duration,
        },
    );
}

#[allow(clippy::too_many_arguments)]
pub fn emit_dungeon_trigger_ambient_sound_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    dungeon_id: i64,
    sound_id: &str,
    entity_item_id: i64,
) {
    push_dungeon_room_trigger_notify_typed(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        OnDungeonTriggerAmbientSound3Str {
            dungeon_id,
            sound_id: sound_id.to_string(),
            entity_item_id,
        },
    );
}

pub fn emit_dungeon_trigger_audio_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    dungeon_id: i64,
    audio_url: &str,
) {
    push_dungeon_room_trigger_notify_typed(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        OnDungeonTriggerAudio {
            dungeon_id,
            audio_url: audio_url.to_string(),
        },
    );
}

pub fn emit_dungeon_trigger_message_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    message_type: &str,
    message_id: i64,
) {
    push_dungeon_room_trigger_notify_typed(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        OnDungeonTriggerMessageStr {
            message_type: message_type.to_string(),
            message_id,
        },
    );
}

pub fn emit_dungeon_trigger_music_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    dungeon_id: i64,
    music_trigger_id: i64,
) {
    push_dungeon_room_trigger_notify_typed(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        OnDungeonTriggerMusic {
            dungeon_id,
            music_trigger_id,
        },
    );
}

// ---------------------------------------------------------------------------
// 4. Progression & Conversations
// ---------------------------------------------------------------------------

pub fn emit_progression_left(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(NotificationTarget::Character(char_id), OnProgressionLeft {});
}

// ---------------------------------------------------------------------------
// 5. Tales / Incursions
// ---------------------------------------------------------------------------

pub fn emit_tale_data_for_system(
    ctx: &ServerContext,
    solar_system_id: u32,
    tale_id: i64,
    tale_payload: PyRep,
) {
    let data = PyRep::Dict(vec![(PyRep::Integer(tale_id), tale_payload)]);
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnTaleData {
            solar_system_id: i64::from(solar_system_id),
            data,
        },
    );
}

pub fn emit_tale_influence_update(
    ctx: &ServerContext,
    constellation_id: u32,
    tale_id: i64,
    new_influence: f64,
) {
    let now_ft = ctx.now_blueos_filetime_ticks();
    let payload = PyRep::keyval([
        ("influence", PyRep::Real(new_influence)),
        ("lastUpdated", PyRep::Integer(now_ft)),
    ]);
    for (&sys_id, sys_rec) in &ctx.sde.solar_systems {
        if sys_rec.constellation_id == constellation_id {
            ctx.emit_typed(
                NotificationTarget::SolarSystem(sys_id),
                OnInfluenceUpdate {
                    tale_id,
                    new_influence_data: payload.clone(),
                },
            );
        }
    }
}

pub fn emit_tale_remove_for_constellation(
    ctx: &ServerContext,
    constellation_id: u32,
    tale_id: i64,
    template_class_id: i64,
    template_id: i64,
) {
    for (&sys_id, sys_rec) in &ctx.sde.solar_systems {
        if sys_rec.constellation_id == constellation_id {
            ctx.emit_typed(
                NotificationTarget::SolarSystem(sys_id),
                OnTaleRemove {
                    tale_id,
                    template_class_id,
                    template_id,
                },
            );
        }
    }
}

/// Summary returned after completing a Sansha Incursion site and paying out fleet ISK/LP.
#[derive(Debug, Clone)]
pub struct IncursionCompletionResult {
    pub site_id: String,
    pub tier: String,
    pub fleet_size: usize,
    pub fleet_scale_factor: f64,
    pub isk_per_pilot: i64,
    pub concord_lp_per_pilot: i64,
    pub influence: f64,
    pub state: String,
    pub mothership_spawned: bool,
    pub incursion_ended: bool,
}

/// Sansha Incursion tale template identifier (`5158`, matching the client dungeon ID of the Sansha
/// mothership encounter in `talecommon/const.pyj` `INCURSION_INFO_BY_DUNGEONID`) used in `taleMgr`
/// results and tale notices.
pub const INCURSION_TALE_TEMPLATE_ID: u64 = 5158;

/// Abyssal Deadspace pocket boundary radius (`75 km`) beyond which ships enter the deathzone.
pub const ABYSSAL_ROOM_BOUNDARY_RADIUS_M: f64 = 75_000.0;

pub fn emit_incursion_completion_combat_notifications(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    sde: &eve_sde::SdeRegistry,
    pending_notifications: Option<&dyn AnyRwLock<HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, crate::router::cache_notifications::PendingMachoNotification)>>,
    result: &IncursionCompletionResult,
) {
    let info = db.with_snapshot(|snap| {
        snap.pve_special_sites
            .incursions
            .values()
            .find(|inc| inc.sites.iter().any(|s| s.site_id == result.site_id))
            .map(|inc| (inc.constellation_id, inc.tale_id))
    });
    let Some((cid, tale_id)) = info else { return; };
    let now_ft = db.clock().now_blueos_filetime_ticks();
    let payload = PyRep::keyval([
        ("influence", PyRep::Real(result.influence)),
        ("lastUpdated", PyRep::Integer(now_ft)),
    ]);

    let chars = db.with_snapshot(|snap| {
        snap.characters
            .values()
            .filter_map(|c| {
                let in_constellation = sde
                    .solar_systems
                    .get(&c.solar_system_id)
                    .is_some_and(|sys| sys.constellation_id == cid);
                let is_online = db
                    .get_online_session(c.user_id)
                    .is_some_and(|os| os.character_id == Some(c.character_id));
                (in_constellation && is_online).then_some((c.character_id, Some(c.user_id)))
            })
            .collect::<Vec<_>>()
    });

    for (target_char_id, target_user_id) in chars {
        emit_typed_target_to_char_with_id_type(
            crate::router::cache_notifications::dispatch_scope_from_db(db),
            db.next_notification_seq_id(),
            pending_notifications,
            notify_tx,
            target_char_id,
            target_user_id,
            "solarsystemid",
            now_ft,
            OnInfluenceUpdate {
                tale_id,
                new_influence_data: payload.clone(),
            },
        );

        if result.incursion_ended {
            emit_typed_target_to_char_with_id_type(
                crate::router::cache_notifications::dispatch_scope_from_db(db),
                db.next_notification_seq_id(),
                pending_notifications,
                notify_tx,
                target_char_id,
                target_user_id,
                "solarsystemid",
                now_ft,
                OnTaleRemove {
                    tale_id,
                    template_class_id: 1,
                    template_id: INCURSION_TALE_TEMPLATE_ID as i64,
                },
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 6. System Effects, ESS, Mining, Industry, SimClock, WhiteOut, Deathzone, Map
// ---------------------------------------------------------------------------

pub fn emit_system_effect_started(ctx: &ServerContext, solar_system_id: u32, type_ids: Vec<i64>) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnSystemEffectStarted { type_ids },
    );
}

pub fn is_info_bubble_system_wide_effect_type(type_id: u32) -> bool {
    // Only V24 `infoBubbles.static` (`infoBubbleTypeBonuses`) system-wide effect types
    // (`group_id` 920 & 4033) can populate `SystemWideEffectButton` tooltips without `KeyError`.
    matches!(
        type_id,
        3069
            | 3493
            | 3494
            | 30844..=30854
            | 30860..=30884
            | 52247..=52249
            | 54215
            | 54330..=54333
            | 54838
            | 56057..=56064
            | 56967
            | 56997
            | 74002
            | 87294
            | 90144..=90147
    )
}

pub fn emit_system_wide_effect_start(
    ctx: &ServerContext,
    solar_system_id: u32,
    char_id_fallback: Option<i64>,
    effect_id: i64,
    source_item_id: i64,
    source_type_id: u32,
) -> bool {
    if !is_info_bubble_system_wide_effect_type(source_type_id) {
        return false;
    }
    let notif = OnSystemWideEffectStart {
        effect_id,
        source_item_id,
        source_type_id: i64::from(source_type_id),
    };
    let sent = ctx.emit_typed(NotificationTarget::SolarSystem(solar_system_id), notif.clone());
    if let Some(char_id) = char_id_fallback {
        if !sent.iter().any(|n| n.recipient_char_id == char_id) {
            ctx.emit_typed_with_id_type(NotificationTarget::Character(char_id), "charid", notif);
        }
    }
    true
}

/// Collects deduplicated active info-bubble system-wide effects `(effect_id, source_item_id, source_type_id)`
/// visible in `solar_system_id` when `in_space` is true.
pub fn collect_active_system_wide_effects_in_system(
    ctx: &ServerContext,
    solar_system_id: Option<u32>,
    in_space: bool,
) -> Vec<(i64, i64, u32)> {
    let Some(sys_id) = solar_system_id.filter(|_| in_space) else {
        return Vec::new();
    };
    let mut active: Vec<(i64, u32)> = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| {
                i.location_id == i64::from(sys_id) && is_info_bubble_system_wide_effect_type(i.type_id)
            })
            .map(|i| (i.item_id, i.type_id))
            .collect()
    });
    let (eff_opt, eff_list) = ctx.systems.get_system_wide_effects(sys_id);
    let mut override_seen = false;
    if let Some(tid) = eff_opt {
        override_seen = true;
        if is_info_bubble_system_wide_effect_type(tid)
            && !active.iter().any(|&(_, existing)| existing == tid)
        {
            active.push((i64::from(sys_id), tid));
        }
    }
    if !eff_list.is_empty() {
        override_seen = true;
        for tid in eff_list {
            if is_info_bubble_system_wide_effect_type(tid)
                && !active.iter().any(|&(_, existing)| existing == tid)
            {
                active.push((i64::from(sys_id), tid));
            }
        }
    }
    if !override_seen {
        if let Some((_, _, _, wh_tid)) =
            eve_dogma::resolve_system_wormhole_phenomenon(&ctx.sde, sys_id, None)
        {
            if is_info_bubble_system_wide_effect_type(wh_tid)
                && !active.iter().any(|&(_, existing)| existing == wh_tid)
            {
                active.push((i64::from(sys_id), wh_tid));
            }
        }
    }
    active.sort_unstable();
    active.dedup();
    active
        .into_iter()
        .map(|(source_item_id, source_type_id)| {
            let effect_id = ctx
                .sde
                .types
                .get(&source_type_id)
                .and_then(|t| t.effect_ids.first().copied())
                .map(i64::from)
                .unwrap_or_else(|| i64::from(source_type_id));
            (effect_id, source_item_id, source_type_id)
        })
        .collect()
}

pub fn build_system_wide_effects_on_ship_dict(
    ctx: &ServerContext,
    solar_system_id: Option<u32>,
    in_space: bool,
) -> PyRep {
    let entries = collect_active_system_wide_effects_in_system(ctx, solar_system_id, in_space)
        .into_iter()
        .map(|(effect_id, source_item_id, source_type_id)| {
            (
                PyRep::Tuple(vec![
                    PyRep::Integer(source_item_id),
                    PyRep::Integer(i64::from(source_type_id)),
                ]),
                PyRep::Set(vec![PyRep::Integer(effect_id)]),
            )
        })
        .collect();
    PyRep::Dict(entries)
}

pub fn emit_update_system_wide_effects_info(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    in_space: bool,
) {
    let system_wide_effects_on_ship =
        build_system_wide_effects_on_ship_dict(ctx, solar_system_id, in_space);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnUpdateSystemWideEffectsInfo {
            system_wide_effects_on_ship,
        },
    );
}

pub fn emit_system_wide_effect_stop(
    ctx: &ServerContext,
    solar_system_id: u32,
    effect_id: i64,
    source_item_id: i64,
    source_type_id: i64,
) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnSystemWideEffectStop {
            effect_id,
            source_item_id,
            source_type_id,
        },
    );
}

/// Emits `OnSystemWideEffectStop` strictly to a departing character (`"charid"`) without
/// cancelling active effects for pilots remaining in the source solar system (`#1122`).
pub fn emit_system_wide_effect_stop_for_character(
    ctx: &ServerContext,
    char_id: i64,
    effect_id: i64,
    source_item_id: i64,
    source_type_id: i64,
) {
    ctx.emit_typed_with_id_type(
        NotificationTarget::Character(char_id),
        "charid",
        OnSystemWideEffectStop {
            effect_id,
            source_item_id,
            source_type_id,
        },
    );
}

pub fn emit_component_removed_system_environment(ctx: &ServerContext, solar_system_id: u32) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnComponentRemovedSystemEnvironment {
            solar_system_id: i64::from(solar_system_id),
        },
    );
}

pub fn emit_ore_mined_by_other(
    ctx: &ServerContext,
    solar_system_id: u32,
    miner_char_id: i64,
    asteroid_id: i64,
    quantity: i64,
) {
    if quantity <= 0 {
        return;
    }
    let observer_char_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        snap.characters
            .values()
            .filter(|c| {
                c.solar_system_id == solar_system_id
                    && c.character_id != miner_char_id
                    && c.station_id.is_none()
                    && c.structure_id.is_none()
                    && ctx.is_character_online(c.character_id, c.user_id)
            })
            .map(|c| c.character_id)
            .collect()
    });
    for cid in observer_char_ids {
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            OnOreMinedByOther {
                asteroid_id,
                quantity,
            },
        );
    }
}

pub fn emit_analysis_kredits_change(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnAnalysisKreditsChange {},
    );
}

pub fn emit_system_activity_updated(ctx: &ServerContext, solar_system_id: u32) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(solar_system_id),
        OnSystemActivityUpdated {},
    );
}

pub fn emit_sim_clock_rebase_if_advanced(ctx: &ServerContext, prev_unix: u64, secs: u64) {
    if secs == 0 {
        return;
    }
    let old_ft = eve_db::clock::SimFileTime::from_ticks(
        ctx.wall_unix_to_filetime(prev_unix).as_ticks(),
    );
    let new_ft = eve_db::clock::SimFileTime::from_ticks(ctx.now_blueos_filetime_ticks());
    if new_ft <= old_ft {
        return;
    }
    let systems: HashSet<u32> = ctx.db.with_snapshot(|snap| {
        snap.characters
            .values()
            .filter(|c| {
                c.station_id.is_none()
                    && c.structure_id.is_none()
                    && ctx.is_character_online(c.character_id, c.user_id)
            })
            .map(|c| c.solar_system_id)
            .collect()
    });
    let times = (old_ft, new_ft);
    for sys_id in systems {
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            DoSimClockRebase { times },
        );
    }
}

pub fn emit_space_white_out_start(ctx: &ServerContext, char_id: i64, solar_system_id: u32) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnSpaceWhiteOutStart {
            solar_system_id: i64::from(solar_system_id),
        },
    );
}

pub fn sync_deathzone_state_notifications(ctx: &ServerContext, sys_id: u32) {
    let boundary_r = ABYSSAL_ROOM_BOUNDARY_RADIUS_M;
    if !(32_000_000..=32_999_999).contains(&sys_id) {
        return;
    }

    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let view = handle.view();
    let ball_positions: HashMap<i64, DVec3> = view
        .balls
        .iter()
        .map(|(&id, b)| (id, b.position))
        .collect();

    let center_by_char: HashMap<i64, DVec3> = ctx.db.with_snapshot(|snap| {
        snap.abyssal_state
            .pockets
            .values()
            .filter(|p| p.abyssal_solar_system_id == sys_id && !p.completed && !p.collapsed_destroyed)
            .map(|p| {
                let z = (p.current_room.saturating_sub(1) as f64) * 50_000.0;
                (
                    p.character_id,
                    DVec3::from_array(p.grid_offset) + DVec3::new(0.0, 0.0, z),
                )
            })
            .collect()
    });

    let now_ft = ctx.now_blueos_filetime_ticks();
    let transitions: Vec<(i64, i64, bool)> = ctx.db.with_mut_snapshot(|snap| {
        let mut out = Vec::new();
        for ch in snap.characters.values() {
            if ch.solar_system_id != sys_id
                || ch.station_id.is_some()
                || ch.structure_id.is_some()
                || ch.active_ship_id <= 0
            {
                continue;
            }
            let sid = ch.active_ship_id;
            let Some(&pos) = ball_positions.get(&sid) else {
                continue;
            };
            let center = center_by_char.get(&ch.character_id).copied().unwrap_or(DVec3::ZERO);
            let outside = pos.distance(center) > boundary_r;
            let was_outside = snap.abyssal_state.deathzone_active_ships.contains(&sid);
            if outside && !was_outside {
                snap.abyssal_state.deathzone_active_ships.insert(sid);
                out.push((ch.character_id, sid, true));
            } else if !outside && was_outside {
                snap.abyssal_state.deathzone_active_ships.remove(&sid);
                out.push((ch.character_id, sid, false));
            }
        }
        out
    });

    for (cid, ship_id, entered_danger) in transitions {
        let tracking_data = if entered_danger {
            PyRep::keyval([
                ("damageStartTimestamp", PyRep::Integer(now_ft)),
                (
                    "damageMaxTimestamp",
                    PyRep::Integer(now_ft.saturating_add(150_000_000)),
                ),
                ("dangerLevel", PyRep::Real(1.0)),
            ])
        } else {
            PyRep::None
        };
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            OnDeathzoneStateUpdate {
                solar_system_id: i64::from(sys_id),
                ship_id,
                tracking_data,
            },
        );
    }
}

/// Fans out a typed MachoNet notification (`charid`, queue cap `256`) to every undocked pilot
/// currently located in solar system `sys_id` via explicit notification sinks.
pub(crate) fn push_system_space_notification_typed<N: TypedNotification + Clone>(
    db: &eve_db::WorldRepository,
    pending_notifications: &dyn AnyRwLock<
        std::collections::HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>,
    >,
    notify_tx: &tokio::sync::broadcast::Sender<(
        i64,
        crate::router::cache_notifications::PendingMachoNotification,
    )>,
    sys_id: u32,
    notif: N,
) {
    let recipients: Vec<(i64, u64)> = db.with_snapshot(|snap| {
        snap.characters
            .values()
            .filter(|c| c.solar_system_id == sys_id && c.station_id.is_none() && c.structure_id.is_none())
            .map(|c| (c.character_id, c.user_id))
            .collect()
    });
    let now_ft = db.clock().now_blueos_filetime_ticks();
    for (cid, uid) in recipients {
        emit_typed_target_to_char_capped(
            crate::router::cache_notifications::dispatch_scope_from_db(db),
            db.next_notification_seq_id(),
            Some(pending_notifications),
            Some(notify_tx),
            cid,
            Some(uid),
            "charid",
            now_ft,
            256,
            notif.clone(),
        );
    }
}

#[cfg(test)]
#[path = "notify_emitters_tournaments_anomalies_tests.rs"]
mod notify_emitters_tournaments_anomalies_tests;

