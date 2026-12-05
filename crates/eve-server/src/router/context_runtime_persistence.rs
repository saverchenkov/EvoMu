//! Durable per-system persistence and rollback rehydration for `ServerContext` runtime state (`#592`, `#920`).
//!
//! Keeps transient network/handle/derived caches (`session_closers`, `notify_tx`,
//! `pending_notifications`, `bound_objects`, `object_cache*`, `ship_fittings`) and explicitly
//! crash-lost runtime kinds (`module_cycles`, `target_locks`, `active_warps`, `npcs`) out of
//! periodic checkpoints while persisting declared checkpointed runtime state per solar system in
//! SQLite `system_checkpoint(system_id, kind, key, value)`.

use std::collections::{HashMap, HashSet};

use super::context::{
    ActiveFighterSquadron, ActiveMoonSurveyProbe, ActiveScannerProbe, ModuleCooldownEntry,
    ServerContext,
};
use crate::router::esi_runtime_state::{
    EsiContactEntry, EsiContactNotification, EsiMailLabel, EsiRuntimeState,
};
use crate::router::service_runtime_state::{
    CalendarEventState, FleetAdvertState, MailingListState,
};
use crate::system_actor::actor_state_types::{ActiveInterdictionProbe, LauncherFireStamp};
use crate::system_actor::npc_tactical_state_types::{
    ActiveWubbleDebuff, EncounterWaveDirector, ExtendedNpcEntity, PendingWubbleProbe,
    SystemNpcRuntime,
};
use crate::system_actor::ProjectedRemoteAssistance;
use eve_db::sqlite_store::domain_rows::{from_checked_domain_json, to_checked_domain_json};
use eve_db::sqlite_store::system_checkpoint::{
    current_unix_secs, ensure_system_checkpoint_schema, has_any_system_checkpoints,
    load_all_checkpoints_for_kind, load_all_raw_checkpoints_for_kind,
    purge_crash_lost_checkpoints, replace_checkpoint_kinds_batch,
    retire_legacy_server_runtime_blobs, CLUSTER_SYSTEM_ID, KIND_ENCOUNTER_WAVES,
    KIND_EXTENDED_NPCS, KIND_FLEET_EXTRAS, KIND_MOON_PROBES, KIND_PHASED_ASTEROID_FIELDS,
    KIND_SCAN_PROGRESS, KIND_SCAN_SIGNATURES, KIND_SOCIAL_EXTRAS, KIND_SYSTEM_SIM_TIME,
    KIND_TACTICAL_DURABLE,
};
use eve_db::{
    CalendarEventRecord, FleetRole, FleetSetupRecord, MailingListRecord, PhasedAsteroidFieldState,
    SessionChangeTimerRecord,
};

pub(crate) const SERVER_RUNTIME_STATE_BLOB_KEY: &str = "server_runtime_state";

#[cfg(test)]
fn intern_ewar_kind(kind: &str) -> &'static str {
    match kind {
        "warpScramblerMWD" => "warpScramblerMWD",
        "warpScrambler" => "warpScrambler",
        "focusedWarpScrambler" => "focusedWarpScrambler",
        "webify" => "webify",
        "electronic" => "electronic",
        "ewRemoteSensorDamp" => "ewRemoteSensorDamp",
        "ewGuidanceDisrupt" => "ewGuidanceDisrupt",
        "ewTrackingDisrupt" => "ewTrackingDisrupt",
        "ewTargetPaint" => "ewTargetPaint",
        "ewEnergyNeut" => "ewEnergyNeut",
        "ewEnergyVampire" => "ewEnergyVampire",
        _ => "electronic",
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct PersistedTacticalModulesPayload {
    /// Tag: `0` => keyed by database identity (legacy tag 0), `1` => keyed by `instance_id`.
    remote_assistance: Vec<((u8, i64), Vec<ProjectedRemoteAssistance>)>,
    lance_caster_lock_until: Vec<((u8, i64), u64)>,
    lance_victim_debuff_until: Vec<((u8, i64), u64)>,
    pending_wubble_probes: Vec<(u8, PendingWubbleProbe)>,
    active_wubble_debuffs: Vec<((u8, i64), ActiveWubbleDebuff)>,
    tsb_self_penalty_until: Vec<((u8, i64), u64)>,
    active_interdiction_probes: Vec<((u8, i64), ActiveInterdictionProbe)>,
    launcher_last_fire: Vec<((u8, i64), LauncherFireStamp)>,
    system_sim_time_s: Vec<((u8, u32), f64)>,
}

impl PersistedTacticalModulesPayload {
    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.remote_assistance.is_empty()
            && self.lance_caster_lock_until.is_empty()
            && self.lance_victim_debuff_until.is_empty()
            && self.pending_wubble_probes.is_empty()
            && self.active_wubble_debuffs.is_empty()
            && self.tsb_self_penalty_until.is_empty()
            && self.active_interdiction_probes.is_empty()
            && self.launcher_last_fire.is_empty()
            && self.system_sim_time_s.is_empty()
    }

    /// Consumes a legacy monolith tactical payload, discarding crash-lost fields while
    /// collapsing `system_sim_time_s` (tag-agnostic `f64::max`) and durable cooldowns.
    fn into_migration_parts(self) -> (HashMap<u32, f64>, LegacyTacticalDurableEntries) {
        let _ = (
            self.remote_assistance,
            self.pending_wubble_probes,
            self.active_wubble_debuffs,
            self.active_interdiction_probes,
            self.launcher_last_fire,
        );
        let mut legacy_sim_times: HashMap<u32, f64> = HashMap::new();
        for ((_, sys), sim_s) in self.system_sim_time_s {
            if sim_s.is_finite() && sim_s > 0.0 {
                legacy_sim_times
                    .entry(sys)
                    .and_modify(|prev| *prev = prev.max(sim_s))
                    .or_insert(sim_s);
            }
        }
        let mut legacy = LegacyTacticalDurableEntries::default();
        for ((_, sid), v) in self.lance_caster_lock_until {
            collect_max_u64(&mut legacy.lance_caster_lock_until, sid, v);
        }
        for ((_, sid), v) in self.lance_victim_debuff_until {
            collect_max_u64(&mut legacy.lance_victim_debuff_until, sid, v);
        }
        for ((_, sid), v) in self.tsb_self_penalty_until {
            collect_max_u64(&mut legacy.tsb_self_penalty_until, sid, v);
        }
        (legacy_sim_times, legacy)
    }
}

#[derive(Default)]
struct LegacyTacticalDurableEntries {
    lance_caster_lock_until: HashMap<i64, u64>,
    lance_victim_debuff_until: HashMap<i64, u64>,
    tsb_self_penalty_until: HashMap<i64, u64>,
}

impl LegacyTacticalDurableEntries {
    fn is_empty(&self) -> bool {
        self.lance_caster_lock_until.is_empty()
            && self.lance_victim_debuff_until.is_empty()
            && self.tsb_self_penalty_until.is_empty()
    }
}

fn collect_max_u64(map: &mut HashMap<i64, u64>, ship_id: i64, until_unix: u64) {
    map.entry(ship_id)
        .and_modify(|cur| {
            if until_unix > *cur {
                *cur = until_unix;
            }
        })
        .or_insert(until_unix);
}

fn map_has_dominated_upgrade(existing: &HashMap<i64, u64>, incoming: &HashMap<i64, u64>) -> bool {
    incoming
        .iter()
        .any(|(&sid, &v)| existing.get(&sid).is_none_or(|&cur| v > cur))
}

fn merge_max_u64_map(dst: &mut HashMap<i64, u64>, src: HashMap<i64, u64>) {
    for (ship_id, until_unix) in src {
        collect_max_u64(dst, ship_id, until_unix);
    }
}

/// One-way legacy migration (`#1541` Track G2b-3/G2b-4): merges legacy durable tactical rows
/// (`lcl|...`, `lvd|...`, `tsb|...`) and legacy payload entries into `WorldStateSnapshot.combat_crimewatch_state`
/// via `max(existing, v)`, strictly outside any `SystemRegistry::persisted_system_sim_times_s` lock
/// (`RANK_WORLD_INNER` 40 < `RANK_LEAF` 60) and performing zero DB writes when empty or already dominated.
fn merge_legacy_tactical_durable_into_db(
    db: &eve_db::WorldRepository,
    entries: LegacyTacticalDurableEntries,
    can_write_db: bool,
) {
    if entries.is_empty() || !can_write_db {
        return;
    }
    let needs_write = db.with_snapshot(|snap| {
        let cw = &snap.combat_crimewatch_state;
        map_has_dominated_upgrade(&cw.lance_caster_lock_until, &entries.lance_caster_lock_until)
            || map_has_dominated_upgrade(
                &cw.lance_victim_debuff_until,
                &entries.lance_victim_debuff_until,
            )
            || map_has_dominated_upgrade(&cw.tsb_self_penalty_until, &entries.tsb_self_penalty_until)
    });
    if !needs_write {
        return;
    }
    db.with_mut_snapshot(|snap| {
        let cw = snap.combat_crimewatch_state.as_inner_mut();
        merge_max_u64_map(&mut cw.lance_caster_lock_until, entries.lance_caster_lock_until);
        merge_max_u64_map(
            &mut cw.lance_victim_debuff_until,
            entries.lance_victim_debuff_until,
        );
        merge_max_u64_map(&mut cw.tsb_self_penalty_until, entries.tsb_self_penalty_until);
    });
}

/// One-way legacy migration (`#1541` Track E2b): merges legacy `scanned_signatures` and
/// `character_scan_progress` rows into `WorldStateSnapshot` (`DOMAIN_PVE_AND_SPACE_EVENTS`)
/// so newer DB entries win on collision while performing zero DB writes when empty or dominated.
fn merge_legacy_scan_state_into_db(
    db: &eve_db::WorldRepository,
    sigs: Vec<(i64, u32, i64)>,
    prog: Vec<((i64, u32, String), f64)>,
    can_write_db: bool,
) {
    if !can_write_db || (sigs.is_empty() && prog.is_empty()) {
        return;
    }
    let needs_write = db.with_snapshot(|snap| {
        sigs.iter()
            .any(|entry| !snap.scanned_signatures.contains(entry))
            || prog
                .iter()
                .any(|(k, v)| v.is_finite() && !snap.character_scan_progress.contains_key(k))
    });
    if !needs_write {
        return;
    }
    db.with_mut_snapshot(|snap| {
        for entry in sigs {
            snap.scanned_signatures.insert(entry);
        }
        for (k, v) in prog {
            if v.is_finite() {
                snap.character_scan_progress.entry(k).or_insert(v);
            }
        }
    });
}

/// One-way legacy migration (`#1541` Track G3p): merges legacy `phased_asteroid_fields`
/// checkpoint/monolith entries into `WorldStateSnapshot.mining_and_ess_state`
/// (`DOMAIN_MINING_AND_ESS`) so authoritative DB entries win on collision while performing
/// zero DB writes when empty or already present.
fn merge_legacy_phased_fields_into_db(
    db: &eve_db::WorldRepository,
    entries: HashMap<u32, PhasedAsteroidFieldState>,
    can_write_db: bool,
) {
    if !can_write_db || entries.is_empty() {
        return;
    }
    let needs_write = db.with_snapshot(|snap| {
        entries
            .keys()
            .any(|sys_id| !snap.mining_and_ess_state.phased_asteroid_fields.contains_key(sys_id))
    });
    if !needs_write {
        return;
    }
    db.with_mut_snapshot(|snap| {
        for (sys_id, st) in entries {
            snap.mining_and_ess_state
                .phased_asteroid_fields
                .entry(sys_id)
                .or_insert(st);
        }
    });
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct PersistedFleetExtrasPayload {
    fleet_names: HashMap<i64, String>,
    max_sizes: HashMap<i64, u16>,
    auto_join_squads: HashMap<i64, Option<i64>>,
    invite_details: Vec<((i64, i64), (i64, i64, FleetRole, i64))>,
    invite_timestamps: Vec<((i64, i64), u64)>,
    disconnected_members: HashMap<i64, u64>,
    adverts: HashMap<i64, FleetAdvertState>,
    target_tags: HashMap<i64, HashMap<i64, String>>,
    wing_squad_hierarchy: HashMap<i64, (Vec<i64>, Vec<i64>)>,
    saved_setups: HashMap<i64, HashMap<String, FleetSetupRecord>>,
    stored_formations: HashMap<i64, (i64, f64, f64)>,
    broadcast_filters: HashMap<i64, HashSet<String>>,
    last_broadcast: HashMap<i64, (u64, String, i64, i64, Option<i64>)>,
    broadcast_history: HashMap<i64, Vec<(u64, i64, String, i64, Option<i64>, Option<i64>)>>,
}

impl PersistedFleetExtrasPayload {
    fn from_ctx(ctx: &ServerContext) -> Self {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        let mut invite_details: Vec<_> =
            ex.invite_details.iter().map(|(&k, v)| (k, v.clone())).collect();
        invite_details.sort_by_key(|(k, _)| *k);
        let mut invite_timestamps: Vec<_> =
            ex.invite_timestamps.iter().map(|(&k, &v)| (k, v)).collect();
        invite_timestamps.sort_by_key(|(k, _)| *k);
        Self {
            fleet_names: ex.fleet_names.clone(),
            max_sizes: ex.max_sizes.clone(),
            auto_join_squads: ex.auto_join_squads.clone(),
            invite_details,
            invite_timestamps,
            disconnected_members: ex.disconnected_members.clone(),
            adverts: ex.adverts.clone(),
            target_tags: ex.target_tags.clone(),
            wing_squad_hierarchy: ex.wing_squad_hierarchy.clone(),
            saved_setups: ex.saved_setups.clone(),
            stored_formations: ex.stored_formations.clone(),
            broadcast_filters: ex.broadcast_filters.clone(),
            last_broadcast: ex.last_broadcast.clone(),
            broadcast_history: ex.broadcast_history.clone(),
        }
    }

    fn is_empty(&self) -> bool {
        self.fleet_names.is_empty()
            && self.max_sizes.is_empty()
            && self.auto_join_squads.is_empty()
            && self.invite_details.is_empty()
            && self.invite_timestamps.is_empty()
            && self.disconnected_members.is_empty()
            && self.adverts.is_empty()
            && self.target_tags.is_empty()
            && self.wing_squad_hierarchy.is_empty()
            && self.saved_setups.is_empty()
            && self.stored_formations.is_empty()
            && self.broadcast_filters.is_empty()
            && self.last_broadcast.is_empty()
            && self.broadcast_history.is_empty()
    }

    fn apply_to_ctx(self, ctx: &ServerContext) {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        ex.fleet_names = self.fleet_names;
        ex.max_sizes = self.max_sizes;
        ex.auto_join_squads = self.auto_join_squads;
        ex.invite_details = self.invite_details.into_iter().collect();
        ex.invite_timestamps = self.invite_timestamps.into_iter().collect();
        ex.disconnected_members = self.disconnected_members;
        ex.adverts = self.adverts;
        ex.target_tags = self.target_tags;
        ex.wing_squad_hierarchy = self.wing_squad_hierarchy;
        ex.saved_setups = self.saved_setups;
        ex.stored_formations = self.stored_formations;
        ex.broadcast_filters = self.broadcast_filters;
        ex.last_broadcast = self.last_broadcast;
        ex.broadcast_history = self.broadcast_history;
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct PersistedSocialExtrasRuntimePayload {
    delayed_local_speakers: HashMap<String, HashSet<i64>>,
    active_probes: HashMap<i64, Vec<(i64, [f64; 3], f64, u64)>>,
    #[serde(default)]
    active_probe_entry_systems: HashMap<i64, Vec<(i64, u32, u32)>>,
    #[serde(default)]
    active_probe_ships: HashMap<i64, i64>,
    forced_session_corp_sync: HashMap<i64, (i64, Option<i64>, u64)>,
    forced_session_ship_sync: HashMap<i64, (i64, Option<i64>)>,
}

impl PersistedSocialExtrasRuntimePayload {
    fn from_ctx(ctx: &ServerContext) -> Self {
        let se = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
        Self {
            delayed_local_speakers: se.delayed_local_speakers.clone(),
            active_probes: se.active_probes.clone(),
            active_probe_entry_systems: se.active_probe_entry_systems.clone(),
            active_probe_ships: se.active_probe_ships.clone(),
            forced_session_corp_sync: se.forced_session_corp_sync.clone(),
            forced_session_ship_sync: se.forced_session_ship_sync.clone(),
        }
    }

    fn is_empty(&self) -> bool {
        self.delayed_local_speakers.is_empty()
            && self.active_probes.is_empty()
            && self.active_probe_entry_systems.is_empty()
            && self.active_probe_ships.is_empty()
            && self.forced_session_corp_sync.is_empty()
            && self.forced_session_ship_sync.is_empty()
    }

    fn apply_to_ctx(self, ctx: &ServerContext) {
        let mut se = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
        se.delayed_local_speakers = self.delayed_local_speakers;
        se.active_probes = self.active_probes;
        se.active_probe_entry_systems = self.active_probe_entry_systems;
        se.active_probe_ships = self.active_probe_ships;
        se.forced_session_corp_sync = self.forced_session_corp_sync;
        se.forced_session_ship_sync = self.forced_session_ship_sync;
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
enum DurableTacticalEntry {
    LanceCasterLockUntil(u8, i64, u64),
    LanceVictimDebuffUntil(u8, i64, u64),
    TsbSelfPenaltyUntil(u8, i64, u64),
}

fn push_checked_row<T: serde::Serialize>(
    out: &mut Vec<(u32, String, String)>,
    system_id: u32,
    key: String,
    val: &T,
) {
    if let Ok(json) = to_checked_domain_json("system_checkpoint", &key, val) {
        out.push((system_id, key, json));
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct PersistedServerRuntimeState {
    // Legacy monolith migration struct: keeps ONLY declared checkpointed fields; crash-lost
    // fields in legacy JSON payloads are intentionally skipped on deserialize.
    active_moon_probes: Vec<ActiveMoonSurveyProbe>,
    scanned_signatures: Vec<(i64, u32, i64)>,
    character_scan_progress: Vec<((i64, u32, String), f64)>,
    active_fighters: HashMap<i64, ActiveFighterSquadron>,
    fighter_cooldown_state: Vec<((i64, u32), u64)>,
    fighter_charge_state: Vec<((i64, u32), u32)>,
    fighter_tube_loads: Vec<((i64, usize), i64)>,
    module_reactivation_cooldowns: Vec<((i64, i64, u32), ModuleCooldownEntry)>,
    phased_asteroid_fields: HashMap<u32, PhasedAsteroidFieldState>,
    session_change_timers: HashMap<i64, SessionChangeTimerRecord>,
    tactical_state: PersistedTacticalModulesPayload,
    fleet_extras_runtime: PersistedFleetExtrasPayload,
    social_extras_runtime: PersistedSocialExtrasRuntimePayload,
}

impl PersistedServerRuntimeState {
    #[cfg(test)]
    fn from_ctx(ctx: &ServerContext) -> Self {
        let tactical_state = PersistedTacticalModulesPayload {
            system_sim_time_s: ctx
                .systems
                .snapshot_system_sim_times_s()
                .into_iter()
                .map(|(sys_id, sim_s)| ((0_u8, sys_id), sim_s))
                .collect(),
            ..Default::default()
        };
        let fleet_extras_runtime = PersistedFleetExtrasPayload::from_ctx(ctx);
        let social_extras_runtime = PersistedSocialExtrasRuntimePayload::from_ctx(ctx);

        let active_moon_probes = ctx.systems.snapshot_all_moon_probes();

        Self {
            active_moon_probes,
            scanned_signatures: Vec::new(),
            character_scan_progress: Vec::new(),
            active_fighters: HashMap::new(),
            fighter_cooldown_state: Vec::new(),
            fighter_charge_state: Vec::new(),
            fighter_tube_loads: Vec::new(),
            module_reactivation_cooldowns: Vec::new(),
            phased_asteroid_fields: HashMap::new(),
            session_change_timers: HashMap::new(),
            tactical_state,
            fleet_extras_runtime,
            social_extras_runtime,
        }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.active_moon_probes.is_empty()
            && self.active_fighters.is_empty()
            && self.fighter_cooldown_state.is_empty()
            && self.fighter_charge_state.is_empty()
            && self.fighter_tube_loads.is_empty()
            && self.phased_asteroid_fields.is_empty()
            && self.tactical_state.is_empty()
            && self.fleet_extras_runtime.is_empty()
            && self.social_extras_runtime.is_empty()
    }

    fn apply_to_ctx(self, ctx: &ServerContext, can_write_db: bool) {
        // Legacy monolith migration keeps ONLY declared checkpointed kinds; crash-lost kinds
        // (`module_cycles`, `target_locks`, `active_warps`) are intentionally dropped.
        ctx.systems.replace_all_moon_probes_sync(self.active_moon_probes);
        merge_legacy_scan_state_into_db(
            &ctx.db,
            self.scanned_signatures,
            self.character_scan_progress,
            can_write_db,
        );
        if !self.active_fighters.is_empty()
            || !self.fighter_cooldown_state.is_empty()
            || !self.fighter_charge_state.is_empty()
            || !self.fighter_tube_loads.is_empty()
        {
            crate::system_actor::migrate_legacy_monolith_fighters_one_way(
                &ctx.db,
                Some(ctx.sde.as_ref()),
                &ctx.systems,
                self.active_fighters,
                self.fighter_cooldown_state,
                self.fighter_charge_state,
                self.fighter_tube_loads,
            );
        }
        crate::system_actor::import_legacy_monolith_module_cooldowns_in_db(
            &ctx.systems,
            &ctx.db,
            ctx.now_unix_secs() as f64,
            self.module_reactivation_cooldowns,
        );
        if can_write_db && eve_db::lock_rank::held_lock_ranks().is_empty() {
            ctx.systems.rehydrate_active_system_cooldowns_from_db();
        }
        merge_legacy_phased_fields_into_db(&ctx.db, self.phased_asteroid_fields, can_write_db);
        if !self.session_change_timers.is_empty() {
            ctx.db.with_mut_snapshot(|s| {
                for (cid, rec) in self.session_change_timers {
                    s.sp6_lifecycle
                        .session_change_timers
                        .entry(cid)
                        .or_insert(rec);
                }
            });
        }

        let (legacy_sim_times, legacy_durable) = self.tactical_state.into_migration_parts();
        ctx.systems.replace_persisted_system_sim_times_s(legacy_sim_times);
        merge_legacy_tactical_durable_into_db(&ctx.db, legacy_durable, can_write_db);

        self.fleet_extras_runtime.apply_to_ctx(ctx);
        self.social_extras_runtime.apply_to_ctx(ctx);
        clear_crash_lost_runtime_maps(ctx);
    }
}

fn clear_crash_lost_runtime_maps(ctx: &ServerContext) {
    ctx.systems.clear_all_mining_cycles_sync();
    ctx.systems.clear_all_probe_scan_contexts_sync();
    ctx.systems.clear_all_ewar_state_sync();
    ctx.systems.clear_all_tactical_runtime_sync();
    ctx.systems.clear_all_external_active_modules();
    if ctx.db.with_snapshot(|snap| {
        !snap.sov_runtime.entosis_active_links.is_empty()
            || !snap.sov_runtime.entosis_target_cycles.is_empty()
    }) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.sov_runtime.entosis_active_links.clear();
            snap.sov_runtime.entosis_target_cycles.clear();
        });
    }
}

fn collect_checkpoint_batch_from_ctx(ctx: &ServerContext) -> Vec<(&'static str, Vec<(u32, String, String)>)> {
    let moon_probes_raw = ctx.systems.snapshot_all_moon_probes();
    let sim_times_raw = ctx.systems.snapshot_system_sim_times_s();
    let fleet_extras = PersistedFleetExtrasPayload::from_ctx(ctx);
    let social_extras = PersistedSocialExtrasRuntimePayload::from_ctx(ctx);
    let (ext_npcs_raw, enc_waves_raw) = {
        let mut npcs: Vec<ExtendedNpcEntity> = Vec::new();
        let mut waves: Vec<EncounterWaveDirector> = Vec::new();
        ctx.systems.visit_all_npc_runtime_partitions(|_, part| {
            npcs.extend(part.npc_entities.values().cloned());
            waves.extend(part.encounter_waves.values().cloned());
        });
        (npcs, waves)
    };

    let mut moon_rows = Vec::with_capacity(moon_probes_raw.len());
    for probe in &moon_probes_raw {
        push_checked_row(
            &mut moon_rows,
            probe.solar_system_id,
            probe.probe_id.to_string(),
            probe,
        );
    }

    let mut ext_npc_rows = Vec::with_capacity(ext_npcs_raw.len());
    for entity in &ext_npcs_raw {
        push_checked_row(
            &mut ext_npc_rows,
            entity.solar_system_id,
            entity.ball_id.to_string(),
            entity,
        );
    }

    let mut enc_wave_rows = Vec::with_capacity(enc_waves_raw.len());
    for wave in &enc_waves_raw {
        push_checked_row(
            &mut enc_wave_rows,
            wave.solar_system_id,
            wave.encounter_id.to_string(),
            wave,
        );
    }

    let mut sim_rows = Vec::with_capacity(sim_times_raw.len());
    for (sys_id, sim_s) in &sim_times_raw {
        push_checked_row(&mut sim_rows, *sys_id, "0".to_string(), &((0_u8, *sys_id), *sim_s));
    }

    let durable_tac_rows = Vec::new();

    let mut fleet_rows = Vec::new();
    if !fleet_extras.is_empty() {
        push_checked_row(
            &mut fleet_rows,
            CLUSTER_SYSTEM_ID,
            "state".to_string(),
            &fleet_extras,
        );
    }

    let mut social_rows = Vec::new();
    if !social_extras.is_empty() {
        push_checked_row(
            &mut social_rows,
            CLUSTER_SYSTEM_ID,
            "state".to_string(),
            &social_extras,
        );
    }

    vec![
        (KIND_MOON_PROBES, moon_rows),
        (KIND_EXTENDED_NPCS, ext_npc_rows),
        (KIND_ENCOUNTER_WAVES, enc_wave_rows),
        (KIND_SYSTEM_SIM_TIME, sim_rows),
        (KIND_TACTICAL_DURABLE, durable_tac_rows),
        (KIND_FLEET_EXTRAS, fleet_rows),
        (KIND_SOCIAL_EXTRAS, social_rows),
    ]
}

enum CheckpointLoadOutcome {
    Loaded,
    Empty,
    Error(String),
}

fn load_checkpoints_into_ctx(ctx: &ServerContext, can_write_db: bool) -> CheckpointLoadOutcome {
    let loaded = ctx.db.with_sqlite_conn(|conn| -> Result<Option<_>, String> {
        ensure_system_checkpoint_schema(conn)?;
        let _ = purge_crash_lost_checkpoints(conn);
        if !has_any_system_checkpoints(conn)? {
            return Ok(None);
        }
        let moon_probes =
            load_all_checkpoints_for_kind::<ActiveMoonSurveyProbe>(conn, KIND_MOON_PROBES)?;
        let raw_ext_npcs = load_all_raw_checkpoints_for_kind(conn, KIND_EXTENDED_NPCS)?;
        let raw_enc_waves = load_all_raw_checkpoints_for_kind(conn, KIND_ENCOUNTER_WAVES)?;
        let sigs =
            load_all_checkpoints_for_kind::<(i64, u32, i64)>(conn, KIND_SCAN_SIGNATURES)?;
        let prog =
            load_all_checkpoints_for_kind::<((i64, u32, String), f64)>(conn, KIND_SCAN_PROGRESS)?;
        let phased = load_all_checkpoints_for_kind::<PhasedAsteroidFieldState>(
            conn,
            KIND_PHASED_ASTEROID_FIELDS,
        )?;
        let sim_times =
            load_all_checkpoints_for_kind::<((u8, u32), f64)>(conn, KIND_SYSTEM_SIM_TIME)?;
        let durable_tac_raw =
            load_all_checkpoints_for_kind::<serde_json::Value>(conn, KIND_TACTICAL_DURABLE)?;
        let mut durable_tac = Vec::with_capacity(durable_tac_raw.len());
        for (sys_id, key, raw_val) in durable_tac_raw {
            // Skip legacy `cvb|...` rows written before `#1541` Track G2b-1.
            if key.starts_with("cvb|") {
                continue;
            }
            let entry: DurableTacticalEntry = serde_json::from_value(raw_val)
                .map_err(|e| format!("decode durable tactical entry '{key}': {e}"))?;
            durable_tac.push((sys_id, key, entry));
        }
        let fleet_extras =
            load_all_checkpoints_for_kind::<PersistedFleetExtrasPayload>(conn, KIND_FLEET_EXTRAS)?;
        let social_extras = load_all_checkpoints_for_kind::<PersistedSocialExtrasRuntimePayload>(
            conn,
            KIND_SOCIAL_EXTRAS,
        )?;
        Ok(Some((
            moon_probes,
            raw_ext_npcs,
            raw_enc_waves,
            sigs,
            prog,
            phased,
            sim_times,
            durable_tac,
            fleet_extras,
            social_extras,
        )))
    });

    let (
        moon_probes,
        raw_ext_npcs,
        raw_enc_waves,
        sigs,
        prog,
        phased,
        sim_times,
        durable_tac,
        fleet_extras,
        social_extras,
    ) = match loaded {
        Ok(Some(data)) => data,
        Ok(None) => {
            ctx.systems.clear_all_npc_runtime_sync();
            return CheckpointLoadOutcome::Empty;
        }
        Err(err) => return CheckpointLoadOutcome::Error(err),
    };

    let mut partitions: HashMap<u32, SystemNpcRuntime> = HashMap::new();
    for (sys_id, key, raw_json) in raw_ext_npcs {
        match from_checked_domain_json::<ExtendedNpcEntity>(&raw_json) {
            Ok(mut entity) => {
                let ExtendedNpcEntity {
                    solar_system_id: ref mut entity_sys_id,
                    ..
                } = entity;
                if *entity_sys_id == 0 && sys_id != 0 {
                    *entity_sys_id = sys_id;
                }
                let target_sys = if entity.solar_system_id != 0 {
                    entity.solar_system_id
                } else {
                    sys_id
                };
                partitions
                    .entry(target_sys)
                    .or_default()
                    .insert_npc_entity(target_sys, entity);
            }
            Err(err) => {
                tracing::warn!(
                    system_id = sys_id,
                    key = %key,
                    error = %err,
                    "Skipping malformed extended_npcs checkpoint row"
                );
            }
        }
    }

    for (sys_id, key, raw_json) in raw_enc_waves {
        match from_checked_domain_json::<EncounterWaveDirector>(&raw_json) {
            Ok(mut wave) => {
                let EncounterWaveDirector {
                    solar_system_id: ref mut wave_sys_id,
                    ..
                } = wave;
                if *wave_sys_id == 0 && sys_id != 0 {
                    *wave_sys_id = sys_id;
                }
                let target_sys = if wave.solar_system_id != 0 {
                    wave.solar_system_id
                } else {
                    sys_id
                };
                partitions
                    .entry(target_sys)
                    .or_default()
                    .insert_encounter_wave(target_sys, wave);
            }
            Err(err) => {
                tracing::warn!(
                    system_id = sys_id,
                    key = %key,
                    error = %err,
                    "Skipping malformed encounter_waves checkpoint row"
                );
            }
        }
    }

    ctx.systems.replace_all_npc_runtime_sync(partitions);

    ctx.systems
        .replace_all_moon_probes_sync(moon_probes.into_iter().map(|(_, _, v)| v).collect());
    if !sigs.is_empty() || !prog.is_empty() {
        merge_legacy_scan_state_into_db(
            &ctx.db,
            sigs.into_iter().map(|(_, _, v)| v).collect(),
            prog.into_iter().map(|(_, _, entry)| entry).collect(),
            can_write_db,
        );
        if can_write_db {
            let _ = ctx.db.with_sqlite_conn(|conn| {
                conn.execute(
                    "DELETE FROM system_checkpoint WHERE kind IN (?1, ?2)",
                    rusqlite::params![KIND_SCAN_SIGNATURES, KIND_SCAN_PROGRESS],
                )
                .map_err(|e| e.to_string())
            });
        }
    }
    if !phased.is_empty() {
        merge_legacy_phased_fields_into_db(
            &ctx.db,
            phased.into_iter().map(|(sys, _, v)| (sys, v)).collect(),
            can_write_db,
        );
        if can_write_db {
            let _ = ctx.db.with_sqlite_conn(|conn| {
                conn.execute(
                    "DELETE FROM system_checkpoint WHERE kind = ?1",
                    rusqlite::params![KIND_PHASED_ASTEROID_FIELDS],
                )
                .map_err(|e| e.to_string())
            });
        }
    }

    let mut legacy_durable = LegacyTacticalDurableEntries::default();
    for (_, _, entry) in durable_tac {
        match entry {
            DurableTacticalEntry::LanceCasterLockUntil(_tag, sid, v) => {
                collect_max_u64(&mut legacy_durable.lance_caster_lock_until, sid, v);
            }
            DurableTacticalEntry::LanceVictimDebuffUntil(_tag, sid, v) => {
                collect_max_u64(&mut legacy_durable.lance_victim_debuff_until, sid, v);
            }
            DurableTacticalEntry::TsbSelfPenaltyUntil(_tag, sid, v) => {
                collect_max_u64(&mut legacy_durable.tsb_self_penalty_until, sid, v);
            }
        }
    }
    let mut restored_sim_times: HashMap<u32, f64> = HashMap::new();
    for (_, _, ((_tag, sys), sim_s)) in sim_times {
        if sim_s.is_finite() && sim_s > 0.0 {
            restored_sim_times
                .entry(sys)
                .and_modify(|prev| *prev = prev.max(sim_s))
                .or_insert(sim_s);
        }
    }
    ctx.systems
        .replace_persisted_system_sim_times_s(restored_sim_times);
    merge_legacy_tactical_durable_into_db(&ctx.db, legacy_durable, can_write_db);

    if let Some((_, _, payload)) = fleet_extras.into_iter().next() {
        payload.apply_to_ctx(ctx);
    } else {
        PersistedFleetExtrasPayload::default().apply_to_ctx(ctx);
    }
    if let Some((_, _, payload)) = social_extras.into_iter().next() {
        payload.apply_to_ctx(ctx);
    } else {
        PersistedSocialExtrasRuntimePayload::default().apply_to_ctx(ctx);
    }
    clear_crash_lost_runtime_maps(ctx);
    CheckpointLoadOutcome::Loaded
}

impl ServerContext {
    /// Hydrates all gameplay-affecting `ServerContext` runtime maps from `WorldRepository` (`#592`).
    pub fn hydrate_server_runtime_from_db(&self) {
        let can_write_db = !self.db.is_write_locked_by_current_thread();
        if can_write_db
            && self
                .db
                .with_snapshot(|snap| snap.owner_notes.values().any(|n| n.character_id == -73))
        {
            self.db.with_mut_snapshot(|snap| {
                let online: std::collections::HashSet<i64> = snap
                    .sessions
                    .values()
                    .filter_map(|s| s.character_id)
                    .collect();
                snap.owner_notes.retain(|_, n| {
                    if n.character_id != -73 {
                        return true;
                    }
                    serde_json::from_str::<crate::router::binding::binding_helpers::TradeSessionState>(
                        &n.note,
                    )
                    .is_ok_and(|t| {
                        !t.completed
                            && !t.cancelled
                            && online.contains(&t.char_a)
                            && online.contains(&t.char_b)
                    })
                });
            });
        }
        let (blob_opt, global_cfg, notifications, persisted_probes) = self.db.with_snapshot(|snap| {
            let sp6_state = &snap.sp6_lifecycle;
            let blob = snap
                .cluster_and_runtime
                .server_runtime_json
                .clone()
                .or_else(|| sp6_state.server_runtime_json.clone())
                .or_else(|| {
                    snap.service_state_blobs
                        .get(SERVER_RUNTIME_STATE_BLOB_KEY)
                        .cloned()
                });
            let gcfg: HashMap<String, eve_proto::PyRep> = snap
                .service_state_blobs
                .get("macho_global_config")
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            let mut notifs: Vec<super::cache_notifications::NotificationRecord> = snap
                .owner_notes
                .values()
                .filter(|n| n.character_id == -79)
                .filter_map(|n| serde_json::from_str(&n.note).ok())
                .collect();
            notifs.sort_by_key(|r| r.notification_id);
            let probes: HashMap<i64, ActiveScannerProbe> = sp6_state
                .active_scanner_probes
                .iter()
                .filter(|(_, p)| p.state >= 0)
                .map(|(&id, p)| {
                    let mut p = p.clone();
                    // Cluster restarts disconnect launched probes (`INACTIVE = 0`) and cancel
                    // in-flight warp timers so ReconnectToLostProbes can reclaim them.
                    if p.state > 0 {
                        p.state = 0;
                    }
                    p.warp_end_ft = None;
                    (id, p)
                })
                .collect();
            (blob, gcfg, notifs, probes)
        });
        *self
            .global_config_values
            .write()
            .unwrap_or_else(|e| e.into_inner()) = global_cfg;
        *self
            .notification_records
            .write()
            .unwrap_or_else(|e| e.into_inner()) = notifications;
        self.systems.replace_all_scanner_probes_sync(persisted_probes);

        let state = blob_opt
            .and_then(|s| from_checked_domain_json::<PersistedServerRuntimeState>(&s).ok())
            .or_else(|| {
                self.db
                    .with_sqlite_conn(|conn| {
                        eve_db::sqlite_store::system_checkpoint::read_legacy_server_runtime_blob(conn)
                    })
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str::<PersistedServerRuntimeState>(&s).ok())
            });

        match load_checkpoints_into_ctx(self, can_write_db) {
            CheckpointLoadOutcome::Loaded => {
                crate::system_actor::reload_live_fighters_from_db(
                    &self.systems,
                    &self.db,
                    Some(self.sde.as_ref()),
                );
                self.systems.rehydrate_active_system_cooldowns_from_db();
                crate::system_actor::migrate_and_prune_module_cooldowns_in_db(
                    &self.systems,
                    &self.db,
                    self.now_unix_secs() as f64,
                );
                self.retire_legacy_runtime_monolith_in_db();
                return;
            }
            CheckpointLoadOutcome::Error(err) => {
                tracing::error!(
                    "hydrate_server_runtime_from_db aborted due to system_checkpoint read error (preserving live runtime state): {err}"
                );
                return;
            }
            CheckpointLoadOutcome::Empty => {}
        }

        if let Some(legacy_state) = state {
            legacy_state.apply_to_ctx(self, can_write_db);
            self.persist_server_runtime_to_db();
        } else {
            PersistedServerRuntimeState::default().apply_to_ctx(self, can_write_db);
            crate::system_actor::reload_live_fighters_from_db(
                &self.systems,
                &self.db,
                Some(self.sde.as_ref()),
            );
            self.retire_legacy_runtime_monolith_in_db();
        }
    }

    fn retire_legacy_runtime_monolith_in_db(&self) {
        if self.db.is_write_locked_by_current_thread() {
            return;
        }
        let has_legacy = self.db.with_snapshot(|s| {
            s.cluster_and_runtime.server_runtime_json.is_some()
                || s.sp6_lifecycle.server_runtime_json.is_some()
                || s.service_state_blobs
                    .contains_key(SERVER_RUNTIME_STATE_BLOB_KEY)
        });
        if has_legacy {
            let _ = self.db.with_mut_snapshot(|snap| {
                snap.cluster_and_runtime.server_runtime_json = None;
                snap.sp6_lifecycle.server_runtime_json = None;
                snap.service_state_blobs
                    .remove(SERVER_RUNTIME_STATE_BLOB_KEY);
            });
        }
        let _ = self
            .db
            .with_sqlite_conn(|conn| retire_legacy_server_runtime_blobs(conn));
    }

    /// Persists all declared `Checkpointed` `ServerContext` runtime maps into per-system
    /// SQLite `system_checkpoint(system_id, kind, key, value)` rows and retires any legacy
    /// `server_runtime_state` monolith (`#592`, `#920`). Crash-lost kinds (`module_cycles`,
    /// `target_locks`, `active_warps`, `npcs`) are intentionally omitted.
    pub fn persist_server_runtime_to_db(&self) {
        if self.db.is_write_locked_by_current_thread() {
            return;
        }
        // Keep `sp6_lifecycle.active_scanner_probes` synchronized cleanly via shared sequence-guarded helper.
        let _ = self.sync_scanner_probes_into_sp6_state();

        let batch = collect_checkpoint_batch_from_ctx(self);
        let now_unix = current_unix_secs();
        let _ = self.db.with_sqlite_conn(|conn| {
            let borrowed: Vec<(&str, Vec<(u32, String, String)>)> = batch
                .iter()
                .map(|(k, rows)| (*k, rows.clone()))
                .collect();
            replace_checkpoint_kinds_batch(conn, &borrowed, now_unix)
        });
        self.systems.flush_all_module_cooldown_checkpoints_to_db();
        self.retire_legacy_runtime_monolith_in_db();
    }

    /// Applies `live_map` (captured at `snap_seq`) into `Sp6PersistedState` when quiescent and
    /// not superseded. Returns `(applied, db_changed)` under `self.db` write lock.
    pub(crate) fn apply_scanner_probe_snapshot_to_sp6_state(
        &self,
        snap_seq: u64,
        quiescent: bool,
        live_map: HashMap<i64, ActiveScannerProbe>,
    ) -> (bool, bool) {
        let filtered: HashMap<i64, ActiveScannerProbe> = live_map
            .into_iter()
            .filter(|(_, p)| p.probe_id > 0 && p.state >= 0)
            .collect();
        self.db.with_mut_snapshot(|snap| {
            let st = snap.sp6_lifecycle.as_inner_mut();
            let prev = self
                .systems
                .last_persisted_scanner_probe_seq
                .load(std::sync::atomic::Ordering::Acquire);
            if !quiescent || snap_seq < prev {
                return (false, false);
            }
            let changed = st.active_scanner_probes.len() != filtered.len()
                || filtered
                    .iter()
                    .any(|(id, p)| st.active_scanner_probes.get(id) != Some(p));
            if changed {
                st.active_scanner_probes = filtered.into();
            }
            self.systems
                .last_persisted_scanner_probe_seq
                .store(snap_seq, std::sync::atomic::Ordering::Release);
            (true, changed)
        })
    }

    /// Persists non-expired tracked scanner probes (`state >= 0`, `probe_id > 0`) into `Sp6PersistedState`.
    pub(crate) fn sync_scanner_probes_into_sp6_state(&self) -> bool {
        let mut any_changed = false;
        for _ in 0..8 {
            let (snap_seq, quiescent, live_map) =
                self.systems.snapshot_all_scanner_probes_with_seq();
            if !quiescent {
                continue;
            }
            let probes_differ = self.db.with_snapshot(|snap| {
                let p = &snap.sp6_lifecycle.active_scanner_probes;
                let live_count = live_map
                    .values()
                    .filter(|pr| pr.probe_id > 0 && pr.state >= 0)
                    .count();
                p.len() != live_count
                    || live_map
                        .iter()
                        .filter(|(_, pr)| pr.probe_id > 0 && pr.state >= 0)
                        .any(|(id, pr)| p.get(id) != Some(pr))
            });
            let prev_seq = self
                .systems
                .last_persisted_scanner_probe_seq
                .load(std::sync::atomic::Ordering::Acquire);
            if probes_differ || snap_seq > prev_seq {
                let (applied, changed) =
                    self.apply_scanner_probe_snapshot_to_sp6_state(snap_seq, quiescent, live_map);
                any_changed |= changed;
                if applied
                    && self
                        .systems
                        .scanner_probe_mutation_seq
                        .load(std::sync::atomic::Ordering::SeqCst)
                        == snap_seq
                {
                    return any_changed;
                }
            } else if self
                .systems
                .scanner_probe_mutation_seq
                .load(std::sync::atomic::Ordering::SeqCst)
                == snap_seq
            {
                return any_changed;
            }
        }
        any_changed
    }

    /// Synchronizes runtime mailing lists in `social_extras` into `WorldStateSnapshot::mailing_lists`.
    pub(crate) fn sync_mailing_lists_to_db(&self) {
        let lists: HashMap<i64, MailingListRecord> = {
            let s = self.social_extras.lock().unwrap_or_else(|e| e.into_inner());
            s.mailing_lists
                .iter()
                .map(|(&lid, ml)| {
                    (
                        lid,
                        MailingListRecord {
                            list_id: ml.list_id,
                            name: ml.name.clone(),
                            owner_id: ml.owner_id,
                            default_access: ml.default_access,
                            default_role: ml.default_role,
                            cost: ml.cost,
                            members: ml.members.clone(),
                            entity_access: ml.entity_access.clone(),
                            welcome_mail: ml.welcome_mail.clone(),
                            mail_ids: ml.mail_ids.clone(),
                        },
                    )
                })
                .collect()
        };
        let matches_db = self.db.with_snapshot(|snap| *snap.mailing_lists == lists);
        if !matches_db {
            self.db.with_mut_snapshot(|snap| {
                snap.mailing_lists = lists.into();
            });
        }
    }

    /// Synchronizes runtime calendar events in `social_extras` into `WorldStateSnapshot::calendar_events`.
    pub(crate) fn sync_calendar_events_to_db(&self) {
        let db_evs = self.db.with_snapshot(|snap| snap.calendar_events.clone());
        let events: HashMap<i64, CalendarEventRecord> = {
            let mut s = self.social_extras.lock().unwrap_or_else(|e| e.into_inner());
            for (&eid, ev) in &db_evs {
                s.next_id = s.next_id.max(eid);
                let entry = s
                    .calendar_events
                    .entry(eid)
                    .or_insert_with(|| CalendarEventState {
                        event_id: ev.event_id,
                        owner_id: ev.owner_id,
                        creator_id: ev.creator_id,
                        event_date_time: ev.event_date_time,
                        duration: ev.duration,
                        importance: ev.importance,
                        title: ev.title.clone(),
                        description: ev.description.clone(),
                        _scope: ev.scope.clone(),
                        responses: ev.responses.clone(),
                        is_deleted: ev.is_deleted,
                    });
                if ev.is_deleted {
                    entry.is_deleted = true;
                }
            }
            s.calendar_events
                .iter()
                .map(|(&eid, ev)| {
                    (
                        eid,
                        CalendarEventRecord {
                            event_id: ev.event_id,
                            owner_id: ev.owner_id,
                            creator_id: ev.creator_id,
                            event_date_time: ev.event_date_time,
                            duration: ev.duration,
                            importance: ev.importance,
                            title: ev.title.clone(),
                            description: ev.description.clone(),
                            scope: ev._scope.clone(),
                            responses: ev.responses.clone(),
                            is_deleted: ev.is_deleted,
                        },
                    )
                })
                .collect()
        };
        let matches_db = self.db.with_snapshot(|snap| *snap.calendar_events == events);
        if !matches_db {
            self.db.with_mut_snapshot(|snap| {
                snap.calendar_events = events.into();
            });
        }
    }

    /// Persists social calendar events and mailing lists from `social_extras` into `WorldRepository`.
    pub fn persist_social_state_to_db(&self) {
        self.sync_calendar_events_to_db();
        self.sync_mailing_lists_to_db();
    }

    /// Rehydrates `social_extras`, `esi_state`, and `fleet_extras` from `WorldRepository`.
    pub fn hydrate_social_state_core_from_db(&self) {
        let social_snap = self.db.with_snapshot(|snap| {
            (
                !snap.mailing_lists.is_empty(),
                snap.character_cspa_charges.clone(),
                snap.trashed_mails.clone(),
                snap.char_notes.clone(),
                snap.mailing_lists.clone(),
                snap.calendar_events.clone(),
                snap.char_contacts.clone(),
                snap.chat_channel_acl.clone(),
            )
        });

        if let Ok(mut se) = self.social_extras.lock() {
            let (
                seeded,
                cspa_charges,
                trashed_mails,
                char_notes,
                mailing_lists,
                calendar_events,
                char_contacts,
                chat_channel_acl,
            ) = social_snap;
            se.cspa_charges.clear();
            se.trashed_mails.clear();
            se.char_notes.clear();
            se.mailing_lists.clear();
            se.calendar_events.clear();
            se.contacts.clear();
            se.blocked.clear();
            se.blocked_in_channel.clear();
            se.muted_in_channel.clear();
            se.mailing_lists_seeded = seeded;
            for (&cid, &charge) in &cspa_charges {
                se.cspa_charges.insert(cid, charge);
            }
            for &pair in &trashed_mails {
                se.trashed_mails.insert(pair);
            }
            for (k, v) in char_notes.into_inner() {
                se.char_notes.insert(k, v);
            }
            for (ml_id, ml) in mailing_lists.into_inner() {
                se.next_id = se.next_id.max(ml_id + 1);
                se.mailing_lists.insert(
                    ml_id,
                    MailingListState {
                        list_id: ml.list_id,
                        name: ml.name,
                        owner_id: ml.owner_id,
                        default_access: ml.default_access,
                        default_role: ml.default_role,
                        cost: ml.cost,
                        members: ml.members,
                        entity_access: ml.entity_access,
                        welcome_mail: ml.welcome_mail,
                        mail_ids: ml.mail_ids,
                    },
                );
            }
            for (ev_id, ev) in calendar_events.into_inner() {
                se.next_id = se.next_id.max(ev_id + 1);
                se.calendar_events.insert(
                    ev_id,
                    CalendarEventState {
                        event_id: ev.event_id,
                        owner_id: ev.owner_id,
                        creator_id: ev.creator_id,
                        event_date_time: ev.event_date_time,
                        duration: ev.duration,
                        importance: ev.importance,
                        title: ev.title,
                        description: ev.description,
                        _scope: ev.scope,
                        responses: ev.responses,
                        is_deleted: ev.is_deleted,
                    },
                );
            }
            for (char_id, list) in char_contacts.into_inner() {
                let mut cmap = HashMap::new();
                let mut bset = HashSet::new();
                for c in list {
                    let mask = c.label_ids.iter().fold(0u64, |acc, &id| acc | (id as u64));
                    if c.is_blocked {
                        bset.insert(c.contact_id);
                    } else {
                        cmap.insert(c.contact_id, (c.standing, c.is_watched, mask));
                    }
                }
                se.contacts.insert(char_id, cmap);
                se.blocked.insert(char_id, bset);
            }
            for (chan_id, acl) in chat_channel_acl.into_inner() {
                if !acl.deny_list.is_empty() {
                    se.blocked_in_channel
                        .insert(chan_id.clone(), acl.deny_list.into_iter().collect());
                }
                for (cid, (until, reason)) in acl.muted_until {
                    se.muted_in_channel
                        .insert((chan_id.clone(), cid), (until, reason));
                }
            }
        }

        let (join_reqs, watchlist, voice_enabled, loot_logging) = self.db.with_snapshot(|snap| {
            let to_esi = |list: &[eve_db::SocialContactRecord]| -> Vec<EsiContactEntry> {
                list.iter()
                    .map(|c| EsiContactEntry {
                        contact_id: c.contact_id,
                        contact_type: c.contact_type.clone(),
                        standing: c.standing,
                        is_watched: c.is_watched,
                        is_blocked: c.is_blocked,
                        label_ids: c.label_ids.clone(),
                    })
                    .collect()
            };
            if let Ok(mut esi_cc) = self.esi_state.char_contacts.write() {
                esi_cc.clear();
                for (&id, list) in &snap.char_contacts {
                    esi_cc.insert(id, to_esi(list));
                }
            }
            if let Ok(mut notif_map) = self.esi_state.contact_notifications.write() {
                notif_map.clear();
                for (&cid, list) in &snap.char_contact_notifications {
                    let mut converted = Vec::with_capacity(list.len());
                    for n in list {
                        self.esi_state
                            .next_custom_id
                            .fetch_max(n.notification_id + 1, std::sync::atomic::Ordering::Relaxed);
                        converted.push(EsiContactNotification {
                            notification_id: n.notification_id,
                            sender_character_id: n.sender_character_id,
                            send_date_unix: n.send_date_unix,
                            standing_level: n.standing_level,
                            message: n.message.clone(),
                        });
                    }
                    notif_map.insert(cid, converted);
                }
            }
            if let Ok(mut names) = self.esi_state.custom_item_names.write() {
                names.clear();
                for (&item_id, name) in &snap.item_custom_names {
                    names.insert(item_id, name.clone());
                }
            }
            if let Ok(mut del) = self.esi_state.deleted_mails.write() {
                del.clear();
            }
            for &(char_id, mail_id) in &snap.deleted_mails {
                self.esi_state.mark_mail_deleted(char_id, mail_id);
            }
            if let Ok(mut esi_ml) = self.esi_state.mail_labels.write() {
                esi_ml.clear();
                for (&char_id, labels) in &snap.mail_labels {
                    let entry = esi_ml
                        .entry(char_id)
                        .or_insert_with(EsiRuntimeState::default_mail_labels);
                    for l in labels {
                        if let Some(ex) = entry.iter_mut().find(|x| x.label_id == l.label_id) {
                            ex.name = l.name.clone();
                            ex.color = l.color.clone();
                        } else {
                            entry.push(EsiMailLabel {
                                label_id: l.label_id,
                                name: l.name.clone(),
                                color: l.color.clone(),
                            });
                        }
                    }
                }
            }
            for &(char_id, mail_id) in &snap.read_mails {
                let mut meta = self.esi_state.get_mail_meta(char_id, mail_id, false);
                meta.is_read = true;
                if let Some(lbls) = snap.mail_assigned_labels.get(&(char_id, mail_id)) {
                    meta.labels = lbls.clone();
                }
                self.esi_state.set_mail_meta(char_id, mail_id, meta);
            }
            for (&(char_id, mail_id), lbls) in &snap.mail_assigned_labels {
                let mut meta = self.esi_state.get_mail_meta(char_id, mail_id, false);
                if snap.read_mails.contains(&(char_id, mail_id)) {
                    meta.is_read = true;
                }
                meta.labels = lbls.clone();
                self.esi_state.set_mail_meta(char_id, mail_id, meta);
            }
            (
                snap.fleet_and_social_ops.fleet_join_requests.clone(),
                snap.fleet_and_social_ops.fleet_watchlist.clone(),
                snap.fleet_and_social_ops.fleet_voice_enabled.clone(),
                snap.fleet_and_social_ops.fleet_loot_logging.clone(),
            )
        });
        {
            let mut ex = self.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
            ex.join_requests = join_reqs;
            ex.watchlist = watchlist;
            ex.watchlist_loaded = true;
            ex.voice_enabled = voice_enabled;
            ex.loot_logging = loot_logging;
        }
    }

    /// Flushes all gameplay-affecting runtime state across `ServerContext`, `SystemNpcRuntime`,
    /// social extras, and `QuasarGateway` into SQLite (`#592`, `#1541`).
    pub fn sync_runtime_to_db(&self) {
        self.systems.flush_all_condition_checkpoints_to_db();
        self.systems.flush_all_fighter_checkpoints_to_db();
        self.persist_server_runtime_to_db();
        self.persist_social_state_to_db();
        self.quasar_gateway.sync_all_to_db();
    }

    /// Rehydrates all gameplay-affecting runtime state across `ServerContext`, `SystemNpcRuntime`,
    /// social extras, and `QuasarGateway` from SQLite (`#592`, `#1541`).
    pub fn rehydrate_runtime_from_db(&self) {
        self.hydrate_social_state_core_from_db();
        self.hydrate_server_runtime_from_db();
        self.quasar_gateway.rehydrate_all_from_db();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eve_db::{OwnerNoteRecord, WorldRepository};
    use glam::DVec3;
    use std::sync::Arc;

    fn test_ctx() -> ServerContext {
        ServerContext::with_repository(Arc::new(WorldRepository::new_empty()))
    }

    #[test]
    fn intern_ewar_kind_returns_static_exact_matches_and_default() {
        for expected in [
            "warpScramblerMWD",
            "warpScrambler",
            "focusedWarpScrambler",
            "webify",
            "electronic",
            "ewRemoteSensorDamp",
            "ewGuidanceDisrupt",
            "ewTrackingDisrupt",
            "ewTargetPaint",
            "ewEnergyNeut",
            "ewEnergyVampire",
        ] {
            let owned = String::from(expected);
            assert_eq!(intern_ewar_kind(&owned), expected);
        }
        assert_eq!(intern_ewar_kind("unknownCustomEwar"), "electronic");
        assert_eq!(intern_ewar_kind(""), "electronic");
    }

    #[test]
    fn persisted_tactical_payload_legacy_migration_and_is_empty() {
        assert!(PersistedTacticalModulesPayload::default().is_empty());

        // Populate legacy entries carrying both tag `0` and `1` (plus invalid non-positive sim time).
        let payload = PersistedTacticalModulesPayload {
            remote_assistance: Vec::new(),
            lance_caster_lock_until: vec![((0, 500), 1_000), ((1, 500), 1_200)],
            lance_victim_debuff_until: vec![((0, 600), 2_000)],
            pending_wubble_probes: vec![(
                1,
                PendingWubbleProbe {
                    probe_id: 90,
                    solar_system_id: 30_000_142,
                    position: DVec3::ZERO,
                    radius_m: 10_000.0,
                    remaining_arming_s: 3.0,
                    duration_s: 30.0,
                    velocity_multiplier: 0.5,
                    detonated: false,
                },
            )],
            active_wubble_debuffs: vec![(
                (0, 100),
                ActiveWubbleDebuff {
                    remaining_s: 15.0,
                    velocity_multiplier: 0.5,
                },
            )],
            tsb_self_penalty_until: vec![((1, 700), 3_000)],
            active_interdiction_probes: vec![(
                (0, 130),
                ActiveInterdictionProbe {
                    probe_id: 130,
                    probe_type_id: 22_778,
                    solar_system_id: 30_000_142,
                    remaining_s: 60.0,
                    is_wubble: false,
                },
            )],
            launcher_last_fire: vec![(
                (1, 140),
                LauncherFireStamp {
                    fired_unix: 500,
                    fired_tick: 12,
                    fired_sim_s: 12.0,
                },
            )],
            system_sim_time_s: vec![
                ((0, 30_000_142), 42.5),
                ((1, 30_000_142), 30.0),
                ((0, 30_000_144), 0.0),
                ((1, 30_000_145), -5.0),
            ],
        };
        assert!(!payload.is_empty());

        let (sim_times, legacy_durable) = payload.into_migration_parts();
        assert_eq!(sim_times.len(), 1);
        assert_eq!(sim_times.get(&30_000_142).copied(), Some(42.5));
        assert_eq!(legacy_durable.lance_caster_lock_until.get(&500), Some(&1_200));
        assert_eq!(legacy_durable.lance_victim_debuff_until.get(&600), Some(&2_000));
        assert_eq!(legacy_durable.tsb_self_penalty_until.get(&700), Some(&3_000));

        // Legacy checkpoint JSON carrying `remote_assistance` deserializes cleanly and stays crash-lost.
        let legacy_ra_json = serde_json::json!({
            "remote_assistance": [[[0, 10], [{
                "source_ship_id": 1,
                "module_id": 2,
                "module_type_id": 3,
                "max_target_range_bonus_pct": 10.0,
                "scan_resolution_bonus_pct": 20.0,
                "sensor_strength_bonus_pct": 0.0,
                "optimal_range_bonus_pct": 0.0,
                "falloff_bonus_pct": 0.0,
                "tracking_speed_bonus_pct": 0.0
            }]]]
        });
        let parsed_legacy_ra: PersistedTacticalModulesPayload =
            serde_json::from_value(legacy_ra_json).expect("legacy remote_assistance json");
        assert_eq!(parsed_legacy_ra.remote_assistance.len(), 1);
        let (ra_sim, ra_durable) = parsed_legacy_ra.into_migration_parts();
        assert!(ra_sim.is_empty());
        assert!(ra_durable.is_empty());
    }

    #[test]
    fn persisted_server_runtime_state_is_empty_and_write_lock_guard() {
        let ctx = test_ctx();
        assert!(PersistedServerRuntimeState::from_ctx(&ctx).is_empty());

        // 1. Re-entrancy guard: calling `persist_server_runtime_to_db` while holding `with_mut_snapshot`
        //    must return immediately without deadlocking or writing `system_checkpoint`.
        ctx.systems.push_moon_probe_for_system_sync(ActiveMoonSurveyProbe {
            probe_id: 1,
            probe_type_id: 22_778,
            owner_char_id: 90_000_001,
            solar_system_id: 30_000_142,
            hit_moon_id: None,
            arrival_unix_secs: 1_000,
        });
        assert!(!PersistedServerRuntimeState::from_ctx(&ctx).is_empty());

        ctx.db.with_mut_snapshot(|snap| {
            ctx.persist_server_runtime_to_db();
            assert!(snap.cluster_and_runtime.server_runtime_json.is_none());
        });

        // 2. Outside the write lock, `persist_server_runtime_to_db` writes per-system
        //    `system_checkpoint` rows and clears legacy `server_runtime_json` + `service_state_blobs`.
        ctx.db.with_mut_snapshot(|snap| {
            snap.sp6_lifecycle.server_runtime_json = Some("{\"legacy\":true}".into());
            snap.service_state_blobs
                .insert(SERVER_RUNTIME_STATE_BLOB_KEY.into(), "{\"legacy\":true}".into());
        });
        ctx.persist_server_runtime_to_db();
        ctx.db.with_snapshot(|snap| {
            assert!(snap.cluster_and_runtime.server_runtime_json.is_none());
            assert!(snap.sp6_lifecycle.server_runtime_json.is_none());
            assert!(!snap
                .service_state_blobs
                .contains_key(SERVER_RUNTIME_STATE_BLOB_KEY));
        });
        let has_rows = ctx
            .db
            .with_sqlite_conn(|conn| has_any_system_checkpoints(conn))
            .expect("check system_checkpoint rows");
        assert!(has_rows);

        // 3. Clearing all checkpointed runtime fields removes their `system_checkpoint` rows.
        ctx.systems.replace_all_moon_probes_sync(Vec::new());
        assert!(PersistedServerRuntimeState::from_ctx(&ctx).is_empty());
        ctx.persist_server_runtime_to_db();
        let has_rows_after_clear = ctx
            .db
            .with_sqlite_conn(|conn| has_any_system_checkpoints(conn))
            .expect("check system_checkpoint empty");
        assert!(!has_rows_after_clear);
    }

    #[test]
    fn hydrate_server_runtime_resets_probes_sorts_notifications_and_ignores_corrupt_json() {
        let ctx = test_ctx();

        // Seed:
        // - Active scanner probes: one `state = 2` (active -> must reset to `state = 0` and `warp_end_ft = None`),
        //   and one `state = -1` (destroyed/expired -> must be filtered out).
        // - Owner notes with `character_id == -79` out of order (`notification_id: 20` then `10`) plus one for another char.
        // - Corrupt JSON in `server_runtime_json` (must fall back cleanly to default without panicking).
        let notif_20 = super::super::cache_notifications::NotificationRecord {
            notification_id: 20,
            type_id: 5,
            group_id: 1,
            sender_id: 100,
            receiver_id: 200,
            processed: false,
            created: 2_000,
            data: String::new(),
            deleted: false,
            interacted: false,
        };
        let notif_10 = super::super::cache_notifications::NotificationRecord {
            notification_id: 10,
            type_id: 5,
            group_id: 1,
            sender_id: 100,
            receiver_id: 200,
            processed: true,
            created: 1_000,
            data: String::new(),
            deleted: false,
            interacted: false,
        };

        ctx.db.with_mut_snapshot(|snap| {
            snap.sp6_lifecycle.active_scanner_probes.insert(
                501,
                ActiveScannerProbe {
                    probe_id: 501,
                    probe_type_id: 30_013,
                    owner_char_id: 9_001,
                    ship_id: 200_125_728,
                    launcher_module_id: 10_002,
                    solar_system_id: 30_000_142,
                    position: [1.0, 2.0, 3.0],
                    destination: [4.0, 5.0, 6.0],
                    scan_range_m: 1_000_000.0,
                    range_step: 3,
                    base_sensor_strength: 40.0,
                    max_flight_time_s: 3600.0,
                    launched_at_unix: 1000,
                    state: 2,
                    warp_end_ft: Some(888_888),
                },
            );
            snap.sp6_lifecycle.active_scanner_probes.insert(
                502,
                ActiveScannerProbe {
                    probe_id: 502,
                    probe_type_id: 30_013,
                    owner_char_id: 9_001,
                    ship_id: 200_125_728,
                    launcher_module_id: 10_002,
                    solar_system_id: 30_000_142,
                    position: [0.0; 3],
                    destination: [0.0; 3],
                    scan_range_m: 500_000.0,
                    range_step: 1,
                    base_sensor_strength: 40.0,
                    max_flight_time_s: 3600.0,
                    launched_at_unix: 1000,
                    state: -1,
                    warp_end_ft: None,
                },
            );
            snap.owner_notes.insert(
                1,
                OwnerNoteRecord {
                    note_id: 1,
                    character_id: -79,
                    item_id: 0,
                    label: "n20".into(),
                    note: serde_json::to_string(&notif_20).unwrap(),
                    timestamp_unix: 2_000,
                },
            );
            snap.owner_notes.insert(
                2,
                OwnerNoteRecord {
                    note_id: 2,
                    character_id: -79,
                    item_id: 0,
                    label: "n10".into(),
                    note: serde_json::to_string(&notif_10).unwrap(),
                    timestamp_unix: 1_000,
                },
            );
            snap.owner_notes.insert(
                3,
                OwnerNoteRecord {
                    note_id: 3,
                    character_id: 9_001,
                    item_id: 0,
                    label: "player_note".into(),
                    note: serde_json::to_string(&notif_20).unwrap(),
                    timestamp_unix: 2_000,
                },
            );
            snap.cluster_and_runtime.server_runtime_json = Some("{corrupt_json".into());
        });

        ctx.hydrate_server_runtime_from_db();

        {
            let probes = ctx.systems.snapshot_all_scanner_probes();
            assert_eq!(probes.len(), 1);
            assert_eq!(probes[&501].state, 0);
            assert_eq!(probes[&501].warp_end_ft, None);
            assert!(!probes.contains_key(&502));
        }

        let notifs = ctx.notification_records.read().unwrap();
        assert_eq!(notifs.len(), 2);
        assert_eq!(notifs[0].notification_id, 10);
        assert_eq!(notifs[1].notification_id, 20);
    }

    #[test]
    fn intern_ewar_kind_tactical_payload_tags_and_session_transition_helpers() {
        for k in [
            "warpScramblerMWD",
            "warpScrambler",
            "focusedWarpScrambler",
            "webify",
            "electronic",
            "ewRemoteSensorDamp",
            "ewGuidanceDisrupt",
            "ewTrackingDisrupt",
            "ewTargetPaint",
            "ewEnergyNeut",
            "ewEnergyVampire",
        ] {
            assert_eq!(intern_ewar_kind(k), k);
        }
        assert_eq!(intern_ewar_kind("unknown_ewar"), "electronic");

        // PersistedTacticalModulesPayload::is_empty and legacy system_sim_time_s max-collapse
        let empty_p = PersistedTacticalModulesPayload::default();
        assert!(empty_p.is_empty());

        let non_empty_p = PersistedTacticalModulesPayload {
            system_sim_time_s: vec![
                ((0, 30_000_142), 99.0),
                ((1, 30_000_142), 105.0),
                ((1, 30_000_144), 88.0),
            ],
            ..Default::default()
        };
        assert!(!non_empty_p.is_empty());

        let (restored_sim, legacy_durable) = non_empty_p.into_migration_parts();
        assert!(legacy_durable.is_empty());
        assert_eq!(restored_sim.get(&30_000_142), Some(&105.0));
        assert_eq!(restored_sim.get(&30_000_144), Some(&88.0));

        // session_transition helpers: clear_session_character_state, apply_session_from_character, build_session_state_keyval, spec builders
        let ctx = ServerContext::new();
        let char_id = 90_000_001_i64;
        let ch = ctx.db.with_snapshot(|s| s.characters[&char_id].clone());
        let mut sess = eve_machonet::SessionState::new(42);
        sess.user_id = Some(ch.user_id);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(ch.corporation_id);

        crate::router::session_transition::apply_session_from_character(
            &mut sess,
            &ch,
            Some(Some(777_888)),
            Some(&ctx.sde),
        );
        assert_eq!(sess.ship_id, Some(777_888));
        assert_eq!(sess.solar_system_id, Some(ch.solar_system_id));
        let kv_docked = crate::router::session_transition::build_session_state_keyval(&sess, char_id);
        assert_eq!(kv_docked.dict_get("solarsystemid"), Some(&eve_proto::PyRep::None));
        assert_eq!(kv_docked.dict_get("shipid"), Some(&eve_proto::PyRep::Integer(777_888)));

        sess.station_id = None;
        sess.structure_id = None;
        let kv_space = crate::router::session_transition::build_session_state_keyval(&sess, char_id);
        assert_eq!(
            kv_space.dict_get("solarsystemid"),
            Some(&eve_proto::PyRep::Integer(i64::from(ch.solar_system_id)))
        );

        crate::router::session_transition::clear_session_character_state(&mut sess);
        assert!(sess.station_id.is_none());
        assert!(sess.structure_id.is_none());
        assert!(sess.solar_system_id.is_none());
        assert!(sess.constellation_id.is_none());
        assert!(sess.region_id.is_none());
        assert!(sess.ship_id.is_none());

        let spec = crate::router::session_transition::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::session_transition::TransitionKind::Undock {
                solar_system_id: 30_000_142,
            },
            "test",
        )
        .with_apply_db(false)
        .with_move_ship_item(false)
        .with_validate_destination(false)
        .with_emit_on_session_changed(false)
        .with_sync_local_chat(false)
        .with_invalidate_bounds(false)
        .with_cleanup_departing_space(true)
        .with_arrive_ball_pos(glam::DVec3::new(1.0, 2.0, 3.0))
        .with_accept_ballpark_dock(60_003_760, glam::DVec3::ZERO)
        .with_preserve_session_ship(true);
        assert!(!spec.apply_db);
        assert!(!spec.move_ship_item);
        assert!(!spec.validate_destination);
        assert!(!spec.emit_on_session_changed);
        assert!(!spec.sync_local_chat);
        assert!(!spec.invalidate_bounds);
        assert!(spec.cleanup_departing_space);
        assert!(spec.spawn_destination_ball);
        assert_eq!(spec.arrive_ball_pos, Some(glam::DVec3::new(1.0, 2.0, 3.0)));
        assert_eq!(spec.accept_ballpark_dock, Some((60_003_760, glam::DVec3::ZERO)));
        assert!(spec.preserve_session_ship);
    }

    #[tokio::test]
    async fn system_checkpoint_persists_checkpointed_kinds_by_system_and_drops_crash_lost_kinds() {
        let ctx = test_ctx();
        let h_jita = ctx.systems.get_or_spawn(30_000_142);
        ctx.systems.push_moon_probe_for_system_sync(ActiveMoonSurveyProbe {
            probe_id: 777,
            probe_type_id: 22_778,
            owner_char_id: 90_000_001,
            solar_system_id: 30_000_142,
            hit_moon_id: None,
            arrival_unix_secs: 1_000,
        });
        ctx.seed_ewar_source_for_test(Some(30_000_142), 500_001, 600_001);

        ctx.persist_server_runtime_to_db();

        // Checkpointed moon survey probe is persisted under Jita (30000142).
        let moon_rows = ctx
            .db
            .with_sqlite_conn(|conn| {
                load_all_checkpoints_for_kind::<ActiveMoonSurveyProbe>(conn, KIND_MOON_PROBES)
            })
            .expect("load moon probe checkpoints");
        assert_eq!(moon_rows.len(), 1);
        assert_eq!(moon_rows[0].0, 30_000_142);

        // Rehydrating restores checkpointed kinds and leaves crash-lost maps cleared.
        ctx.systems.replace_all_moon_probes_sync(Vec::new());
        ctx.hydrate_server_runtime_from_db();
        assert!(ctx
            .systems
            .snapshot_all_moon_probes()
            .iter()
            .any(|p| p.probe_id == 777 && p.solar_system_id == 30_000_142));
        assert!(h_jita.ewar_state_snapshot().projected_ewar_sources.is_empty());
        assert!(crate::system_actor::SystemView::default().active_warps.is_empty());
    }

    #[tokio::test]
    async fn clear_crash_lost_runtime_maps_drops_tactical_lock_before_clearing_external_active_modules() {
        let ctx = test_ctx();
        let sys_id = 30_000_142_u32;
        let sys_h = ctx.systems.get_or_spawn(sys_id);

        // 1. Direct `clear_crash_lost_runtime_maps` clears `sov_runtime` entosis maps,
        //    actor-owned tactical runtime, and external active modules + cached views, while
        //    preserving durable `persisted_system_sim_times_s`.
        ctx.systems.set_persisted_system_sim_time_s(sys_id, 42.0);
        let _ = sys_h.insert_active_wubble_debuff_sync(
            700_001,
            ActiveWubbleDebuff {
                remaining_s: 10.0,
                velocity_multiplier: 0.5,
            },
        );
        assert!(sys_h.view().tactical.active_wubble_debuffs.contains_key(&700_001));
        ctx.systems.register_external_active_module(sys_id, 700_001, 800_001);
        assert!(ctx.systems.is_module_active_sync(sys_id, 700_001, 800_001));
        assert!(sys_h.active_module_ships.read().unwrap().contains(&700_001));
        assert!(sys_h.view().has_active_module(700_001));

        ctx.db.with_mut_snapshot(|snap| {
            snap.sov_runtime.entosis_active_links.insert(
                700_001,
                eve_db::ActiveEntosisLinkRecord {
                    ship_id: 700_001,
                    char_id: 90_000_001,
                    side_id: 500_001,
                    module_id: 800_001,
                    target_id: 80,
                    cycle_index: 1,
                    cycle_duration_s: 120.0,
                    started_unix: 10,
                    expires_unix: 130,
                    is_capital: false,
                },
            );
            snap.sov_runtime.entosis_target_cycles.insert((80, 700_001), 2);
        });
        clear_crash_lost_runtime_maps(&ctx);
        ctx.db.with_snapshot(|snap| {
            assert!(snap.sov_runtime.entosis_active_links.is_empty());
            assert!(snap.sov_runtime.entosis_target_cycles.is_empty());
        });
        assert!(!ctx.systems.is_module_active_sync(sys_id, 700_001, 800_001));
        assert!(!sys_h.active_module_ships.read().unwrap().contains(&700_001));
        assert!(!sys_h.view().has_active_module(700_001));
        assert!(sys_h.view().tactical.is_empty());
        assert_eq!(ctx.systems.persisted_system_sim_time_s(sys_id), 42.0);

        // 2. Full `hydrate_server_runtime_from_db()` path clears seeded `sov_runtime` entosis maps
        //    and actor external active modules cleanly.
        ctx.db.with_mut_snapshot(|snap| {
            snap.sov_runtime.entosis_active_links.insert(
                700_001,
                eve_db::ActiveEntosisLinkRecord {
                    ship_id: 700_001,
                    char_id: 90_000_001,
                    side_id: 500_001,
                    module_id: 800_002,
                    target_id: 81,
                    cycle_index: 1,
                    cycle_duration_s: 120.0,
                    started_unix: 10,
                    expires_unix: 130,
                    is_capital: false,
                },
            );
            snap.sov_runtime.entosis_target_cycles.insert((81, 700_001), 3);
        });
        ctx.systems.register_external_active_module(sys_id, 700_001, 800_002);
        assert!(sys_h.view().has_active_module(700_001));
        ctx.hydrate_server_runtime_from_db();
        ctx.db.with_snapshot(|snap| {
            assert!(snap.sov_runtime.entosis_active_links.is_empty());
            assert!(snap.sov_runtime.entosis_target_cycles.is_empty());
        });
        assert!(!ctx.systems.is_module_active_sync(sys_id, 700_001, 800_002));
        assert!(!sys_h.active_module_ships.read().unwrap().contains(&700_001));
        assert!(!sys_h.view().has_active_module(700_001));
    }

    #[test]
    fn legacy_cvb_checkpoint_row_and_payload_field_are_skipped_without_error() {
        // 1. Old `cvb|...` checkpoint rows (both solo and alongside valid durable tactical rows)
        //    must load cleanly without error, while non-`cvb|` corrupt rows still fail loudly.
        let ctx_solo = test_ctx();
        ctx_solo
            .db
            .with_sqlite_conn(|conn| {
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "cvb|0|120",
                    &serde_json::json!({ "CloneVatBayActivatedShip": [0, 120] }),
                    1_800_000_000,
                )
            })
            .expect("seed solo legacy cvb checkpoint");
        assert!(matches!(
            load_checkpoints_into_ctx(&ctx_solo, true),
            CheckpointLoadOutcome::Loaded
        ));
        ctx_solo.hydrate_server_runtime_from_db();

        let ctx = test_ctx();
        ctx.db
            .with_sqlite_conn(|conn| -> Result<(), String> {
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "cvb|0|120",
                    &serde_json::json!({ "CloneVatBayActivatedShip": [0, 120] }),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "cvb|1|121",
                    &serde_json::json!({ "CloneVatBayActivatedShip": [1, 121] }),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lcl|0|500",
                    &DurableTacticalEntry::LanceCasterLockUntil(0, 500, 1_800_000_999),
                    1_800_000_000,
                )
            })
            .expect("seed mixed legacy cvb + valid durable tactical checkpoints");
        assert!(matches!(
            load_checkpoints_into_ctx(&ctx, true),
            CheckpointLoadOutcome::Loaded
        ));
        ctx.db.with_snapshot(|snap| {
            assert_eq!(
                snap.combat_crimewatch_state
                    .lance_caster_lock_until
                    .get(&500),
                Some(&1_800_000_999)
            );
        });

        // Re-persisting drops the obsolete `cvb|...` and migrated `lcl|...` rows while keeping DB-owned state.
        ctx.persist_server_runtime_to_db();
        let remaining_keys: Vec<String> = ctx
            .db
            .with_sqlite_conn(|conn| {
                load_all_checkpoints_for_kind::<serde_json::Value>(conn, KIND_TACTICAL_DURABLE)
            })
            .expect("reload tactical durable keys")
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        assert!(
            remaining_keys.is_empty(),
            "expected all legacy KIND_TACTICAL_DURABLE rows to be pruned, got {remaining_keys:?}"
        );
        ctx.db.with_snapshot(|snap| {
            assert_eq!(
                snap.combat_crimewatch_state
                    .lance_caster_lock_until
                    .get(&500),
                Some(&1_800_000_999)
            );
        });

        // Genuinely corrupt non-`cvb|` row still produces CheckpointLoadOutcome::Error.
        ctx.db
            .with_sqlite_conn(|conn| {
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lcl|0|999",
                    &serde_json::json!({ "UnexpectedVariant": [0, 999] }),
                    1_800_000_000,
                )
            })
            .expect("seed corrupt non-cvb checkpoint");
        assert!(matches!(
            load_checkpoints_into_ctx(&ctx, true),
            CheckpointLoadOutcome::Error(_)
        ));

        // 2. Legacy PersistedServerRuntimeState / PersistedTacticalModulesPayload JSON carrying
        //    removed fields (`map_landmarks`, `clone_vat_bay_activated_ships`) deserializes cleanly
        //    and migrates legacy `scanned_signatures` + `character_scan_progress` into `WorldStateSnapshot`.
        let ctx_legacy = test_ctx();
        let legacy_field = ["clone_vat_bay", "activated_ships"].join("_");
        let legacy_payload = serde_json::json!({
            "map_landmarks": [[1, "LegacyMark", 1.0, 2.0, 3.0]],
            "scanned_signatures": [[90_000_001, 30_000_142, 777]],
            "character_scan_progress": [[[90_000_001, 30_000_142, "SIG-777"], 0.65]],
            "tactical_state": {
                legacy_field: [[0, 120], [1, 121]],
                "entosis_active_links": [[[0, 700_001], {
                    "ship_id": 700_001,
                    "char_id": 90_000_001,
                    "side_id": 500_001,
                    "module_id": 800_001,
                    "target_id": 80,
                    "cycle_index": 1,
                    "cycle_duration_s": 120.0,
                    "started_unix": 10,
                    "expires_unix": 130,
                    "is_capital": false
                }]],
                "entosis_target_cycles": [[[0, 80, 700_001], 2]],
                "lance_caster_lock_until": [[[0, 500], 1_800_000_777]]
            }
        });
        ctx_legacy.db.with_mut_snapshot(|snap| {
            snap.cluster_and_runtime.server_runtime_json = Some(legacy_payload.to_string());
        });
        ctx_legacy.hydrate_server_runtime_from_db();
        ctx_legacy.db.with_snapshot(|snap| {
            assert_eq!(
                snap.combat_crimewatch_state
                    .lance_caster_lock_until
                    .get(&500),
                Some(&1_800_000_777)
            );
            assert!(snap.sov_runtime.entosis_active_links.is_empty());
            assert!(snap.sov_runtime.entosis_target_cycles.is_empty());
            assert!(snap.scanned_signatures.contains(&(90_000_001, 30_000_142, 777)));
            assert_eq!(
                snap.character_scan_progress
                    .get(&(90_000_001, 30_000_142, "SIG-777".into())),
                Some(&0.65)
            );
        });
        assert!(ctx_legacy.has_scanned_signature(90_000_001, 30_000_142, 777));
        assert_eq!(
            ctx_legacy.get_character_scan_progress(90_000_001, 30_000_142, "SIG-777"),
            Some(0.65)
        );
    }

    #[test]
    fn legacy_tsb_and_lance_checkpoints_and_payload_migrate_with_max_and_clean_hydrate_is_zero_write() {
        // 1. Legacy `tsb|...`, `lcl|...`, and `lvd|...` checkpoint rows migrate via `max(existing, v)`
        //    into `combat_crimewatch_state`, strictly outside any `ServerContext` tactical lock.
        let ctx = test_ctx();
        ctx.db.with_mut_snapshot(|snap| {
            let cw = snap.combat_crimewatch_state.as_inner_mut();
            cw.tsb_self_penalty_until.insert(110, 700);
            cw.tsb_self_penalty_until.insert(111, 200);
            cw.lance_caster_lock_until.insert(501, 1_800_001_000);
            cw.lance_victim_debuff_until.insert(601, 1_800_002_000);
        });
        ctx.db
            .with_sqlite_conn(|conn| -> Result<(), String> {
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "tsb|0|110",
                    &DurableTacticalEntry::TsbSelfPenaltyUntil(0, 110, 400),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "tsb|1|111",
                    &DurableTacticalEntry::TsbSelfPenaltyUntil(1, 111, 300),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "tsb|0|112",
                    &DurableTacticalEntry::TsbSelfPenaltyUntil(0, 112, 500),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "tsb|1|112",
                    &DurableTacticalEntry::TsbSelfPenaltyUntil(1, 112, 600),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lcl|0|500",
                    &DurableTacticalEntry::LanceCasterLockUntil(0, 500, 1_800_000_888),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lcl|1|500",
                    &DurableTacticalEntry::LanceCasterLockUntil(1, 500, 1_800_000_999),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lcl|0|501",
                    &DurableTacticalEntry::LanceCasterLockUntil(0, 501, 1_800_000_500),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lvd|0|600",
                    &DurableTacticalEntry::LanceVictimDebuffUntil(0, 600, 1_800_001_555),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lvd|1|600",
                    &DurableTacticalEntry::LanceVictimDebuffUntil(1, 600, 1_800_001_444),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    CLUSTER_SYSTEM_ID,
                    KIND_TACTICAL_DURABLE,
                    "lvd|0|601",
                    &DurableTacticalEntry::LanceVictimDebuffUntil(0, 601, 1_800_001_000),
                    1_800_000_000,
                )
            })
            .expect("seed legacy tactical durable checkpoints");

        ctx.hydrate_server_runtime_from_db();
        ctx.db.with_snapshot(|snap| {
            let cw = &snap.combat_crimewatch_state;
            assert_eq!(cw.tsb_self_penalty_until.get(&110), Some(&700), "existing higher timestamp must win");
            assert_eq!(cw.tsb_self_penalty_until.get(&111), Some(&300), "legacy higher timestamp must upgrade existing");
            assert_eq!(cw.tsb_self_penalty_until.get(&112), Some(&600), "duplicate legacy tags must take max");
            assert_eq!(cw.lance_caster_lock_until.get(&500), Some(&1_800_000_999));
            assert_eq!(cw.lance_caster_lock_until.get(&501), Some(&1_800_001_000));
            assert_eq!(cw.lance_victim_debuff_until.get(&600), Some(&1_800_001_555));
            assert_eq!(cw.lance_victim_debuff_until.get(&601), Some(&1_800_002_000));
        });

        // Re-hydrating when already dominated performs ZERO DB writes.
        let tx_before_noop = ctx.db.tx_commit_count();
        let epoch_before_noop = ctx.db.state_epoch();
        ctx.hydrate_server_runtime_from_db();
        assert_eq!(ctx.db.tx_commit_count(), tx_before_noop);
        assert_eq!(ctx.db.state_epoch(), epoch_before_noop);

        // Re-persisting drops all legacy `tsb|...`, `lcl|...`, and `lvd|...` checkpoint rows while preserving DB-owned state.
        ctx.persist_server_runtime_to_db();
        let remaining_keys: Vec<String> = ctx
            .db
            .with_sqlite_conn(|conn| {
                load_all_checkpoints_for_kind::<serde_json::Value>(conn, KIND_TACTICAL_DURABLE)
            })
            .expect("reload tactical durable keys")
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        assert!(remaining_keys.is_empty());
        ctx.db.with_snapshot(|snap| {
            let cw = &snap.combat_crimewatch_state;
            assert_eq!(cw.tsb_self_penalty_until.get(&112), Some(&600));
            assert_eq!(cw.lance_caster_lock_until.get(&500), Some(&1_800_000_999));
            assert_eq!(cw.lance_victim_debuff_until.get(&600), Some(&1_800_001_555));
        });

        // Clean hydrate with pruned checkpoints performs ZERO DB writes.
        let tx_clean = ctx.db.tx_commit_count();
        let epoch_clean = ctx.db.state_epoch();
        ctx.hydrate_server_runtime_from_db();
        assert_eq!(ctx.db.tx_commit_count(), tx_clean);
        assert_eq!(ctx.db.state_epoch(), epoch_clean);

        // 2. Clean hydrate on an empty repository also performs ZERO DB writes.
        let ctx_empty = test_ctx();
        let tx_empty = ctx_empty.db.tx_commit_count();
        let epoch_empty = ctx_empty.db.state_epoch();
        ctx_empty.hydrate_server_runtime_from_db();
        assert_eq!(ctx_empty.db.tx_commit_count(), tx_empty);
        assert_eq!(ctx_empty.db.state_epoch(), epoch_empty);

        // 3. Legacy `PersistedTacticalModulesPayload` JSON carrying `tsb_self_penalty_until`,
        //    `lance_caster_lock_until`, and `lance_victim_debuff_until` is non-empty and
        //    migrates via `max(existing, v)` without deadlock.
        let ctx_json = test_ctx();
        ctx_json.db.with_mut_snapshot(|snap| {
            let cw = snap.combat_crimewatch_state.as_inner_mut();
            cw.tsb_self_penalty_until.insert(210, 750);
            cw.tsb_self_penalty_until.insert(211, 150);
            cw.lance_caster_lock_until.insert(220, 850);
            cw.lance_victim_debuff_until.insert(230, 950);
        });
        let legacy_json = serde_json::json!({
            "tactical_state": {
                "tsb_self_penalty_until": [[[0, 210], 400], [[1, 211], 650], [[0, 212], 500]],
                "lance_caster_lock_until": [[[0, 220], 400], [[1, 221], 900], [[0, 221], 800]],
                "lance_victim_debuff_until": [[[0, 230], 500], [[1, 231], 910], [[0, 231], 920]]
            }
        });
        let parsed_legacy: PersistedServerRuntimeState =
            serde_json::from_value(legacy_json.clone()).expect("parse legacy payload");
        assert!(!parsed_legacy.tactical_state.is_empty());

        ctx_json.db.with_mut_snapshot(|snap| {
            snap.cluster_and_runtime.server_runtime_json = Some(legacy_json.to_string());
        });
        ctx_json.hydrate_server_runtime_from_db();
        ctx_json.db.with_snapshot(|snap| {
            let cw = &snap.combat_crimewatch_state;
            assert_eq!(cw.tsb_self_penalty_until.get(&210), Some(&750));
            assert_eq!(cw.tsb_self_penalty_until.get(&211), Some(&650));
            assert_eq!(cw.tsb_self_penalty_until.get(&212), Some(&500));
            assert_eq!(cw.lance_caster_lock_until.get(&220), Some(&850));
            assert_eq!(cw.lance_caster_lock_until.get(&221), Some(&900));
            assert_eq!(cw.lance_victim_debuff_until.get(&230), Some(&950));
            assert_eq!(cw.lance_victim_debuff_until.get(&231), Some(&920));
            assert!(snap.cluster_and_runtime.server_runtime_json.is_none());
        });
        let json_keys: Vec<String> = ctx_json
            .db
            .with_sqlite_conn(|conn| {
                load_all_checkpoints_for_kind::<serde_json::Value>(conn, KIND_TACTICAL_DURABLE)
            })
            .expect("check no tactical durable checkpoints emitted")
            .into_iter()
            .map(|(_, k, _)| k)
            .collect();
        assert!(json_keys.is_empty());

        // 4. Write-lock guard: calling legacy migration / apply_to_ctx while holding
        //    `with_mut_snapshot` must skip DB writes without deadlocking.
        let ctx_locked = test_ctx();
        let legacy_locked: PersistedServerRuntimeState = serde_json::from_value(serde_json::json!({
            "tactical_state": {
                "tsb_self_penalty_until": [[[0, 333], 999]],
                "lance_caster_lock_until": [[[0, 334], 999]],
                "lance_victim_debuff_until": [[[0, 335], 999]]
            }
        }))
        .expect("parse legacy locked payload");
        ctx_locked.db.with_mut_snapshot(|snap| {
            let can_write = !ctx_locked.db.is_write_locked_by_current_thread();
            assert!(!can_write);
            merge_legacy_tactical_durable_into_db(
                &ctx_locked.db,
                LegacyTacticalDurableEntries {
                    lance_caster_lock_until: HashMap::from([(334, 999)]),
                    lance_victim_debuff_until: HashMap::from([(335, 999)]),
                    tsb_self_penalty_until: HashMap::from([(333, 999)]),
                },
                can_write,
            );
            legacy_locked.apply_to_ctx(&ctx_locked, can_write);
            assert!(!snap
                .combat_crimewatch_state
                .tsb_self_penalty_until
                .contains_key(&333));
            assert!(!snap
                .combat_crimewatch_state
                .lance_caster_lock_until
                .contains_key(&334));
            assert!(!snap
                .combat_crimewatch_state
                .lance_victim_debuff_until
                .contains_key(&335));
        });
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn apply_to_ctx_under_write_lock_with_live_actor_clears_and_advances_without_panic() {
        let ctx_locked = test_ctx();
        let h_locked = ctx_locked.systems.get_or_spawn(30_000_142);
        h_locked
            .insert_active_wubble_debuff_sync(
                777_001,
                crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff {
                    remaining_s: 15.0,
                    velocity_multiplier: 0.70,
                },
            )
            .expect("seed active wubble debuff before write lock");
        h_locked
            .advance_sim_elapsed_secs_sync(12.0)
            .expect("seed sim clock before write lock");
        let legacy_locked: PersistedServerRuntimeState = serde_json::from_value(serde_json::json!({
            "tactical_state": {
                "system_sim_time_s": [[[0, 30_000_142], 25.0]],
                "tsb_self_penalty_until": [[[0, 333], 999]]
            }
        }))
        .expect("parse legacy locked payload");
        ctx_locked.db.with_mut_snapshot(|snap| {
            let can_write = !ctx_locked.db.is_write_locked_by_current_thread();
            assert!(!can_write);
            legacy_locked.apply_to_ctx(&ctx_locked, can_write);
            assert!(!snap
                .combat_crimewatch_state
                .tsb_self_penalty_until
                .contains_key(&333));
        });
        for _ in 0..100 {
            if h_locked.view().tactical.is_empty()
                && (h_locked.sim_elapsed_secs() - 25.0).abs() < 1e-6
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(
            h_locked.view().tactical.is_empty(),
            "deferred tactical clear must drain after write lock release"
        );
        assert!(
            (h_locked.sim_elapsed_secs() - 25.0).abs() < 1e-6,
            "deferred sim clock advance must apply after write lock release, got {}",
            h_locked.sim_elapsed_secs()
        );
    }

    #[test]
    fn legacy_scan_checkpoints_migrate_one_way_preserving_db_and_clean_hydrate_is_zero_write() {
        let ctx = test_ctx();
        ctx.record_character_scan_progress(90_000_001, 30_000_142, "SIG-COLLIDE", 0.90);
        ctx.db
            .with_sqlite_conn(|conn| -> Result<(), String> {
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    30_000_142,
                    KIND_SCAN_SIGNATURES,
                    "90000001|700011",
                    &(90_000_001_i64, 30_000_142_u32, 700_011_i64),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    30_000_142,
                    KIND_SCAN_PROGRESS,
                    "90000001|SIG-OLD",
                    &((90_000_001_i64, 30_000_142_u32, "SIG-OLD".to_string()), 0.40_f64),
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    30_000_142,
                    KIND_SCAN_PROGRESS,
                    "90000001|SIG-COLLIDE",
                    &((90_000_001_i64, 30_000_142_u32, "SIG-COLLIDE".to_string()), 0.10_f64),
                    1_800_000_000,
                )
            })
            .expect("seed legacy scan checkpoints");

        ctx.hydrate_server_runtime_from_db();
        assert!(ctx.has_scanned_signature(90_000_001, 30_000_142, 700_011));
        assert_eq!(
            ctx.get_character_scan_progress(90_000_001, 30_000_142, "SIG-OLD"),
            Some(0.40)
        );
        assert_eq!(
            ctx.get_character_scan_progress(90_000_001, 30_000_142, "SIG-COLLIDE"),
            Some(0.90),
            "existing DB scan progress must win over legacy scan_progress checkpoint"
        );

        ctx.db
            .with_sqlite_conn(|conn| -> Result<(), String> {
                assert!(load_all_checkpoints_for_kind::<(i64, u32, i64)>(
                    conn,
                    KIND_SCAN_SIGNATURES
                )?
                .is_empty());
                assert!(load_all_checkpoints_for_kind::<((i64, u32, String), f64)>(
                    conn,
                    KIND_SCAN_PROGRESS
                )?
                .is_empty());
                Ok(())
            })
            .expect("legacy scan checkpoints must be deleted after migration");

        // Second hydrate performs ZERO DB writes.
        let tx_before = ctx.db.tx_commit_count();
        let epoch_before = ctx.db.state_epoch();
        ctx.hydrate_server_runtime_from_db();
        assert_eq!(ctx.db.tx_commit_count(), tx_before);
        assert_eq!(ctx.db.state_epoch(), epoch_before);

        // Persist never writes KIND_SCAN_SIGNATURES / KIND_SCAN_PROGRESS back to system_checkpoint.
        ctx.mark_signature_scanned(90_000_001, 30_000_142, 700_012);
        ctx.record_character_scan_progress(90_000_001, 30_000_142, "SIG-NEW", 0.75);
        ctx.persist_server_runtime_to_db();
        ctx.db
            .with_sqlite_conn(|conn| -> Result<(), String> {
                assert!(load_all_checkpoints_for_kind::<(i64, u32, i64)>(
                    conn,
                    KIND_SCAN_SIGNATURES
                )?
                .is_empty());
                assert!(load_all_checkpoints_for_kind::<((i64, u32, String), f64)>(
                    conn,
                    KIND_SCAN_PROGRESS
                )?
                .is_empty());
                Ok(())
            })
            .expect("persist must not emit legacy scan checkpoints");

        // Write-lock guard: calling merge_legacy_scan_state_into_db while holding `with_mut_snapshot`
        // skips DB writes without deadlocking.
        let ctx_locked = test_ctx();
        ctx_locked.db.with_mut_snapshot(|snap| {
            let can_write = !ctx_locked.db.is_write_locked_by_current_thread();
            assert!(!can_write);
            merge_legacy_scan_state_into_db(
                &ctx_locked.db,
                vec![(90_000_001, 30_000_142, 700_099)],
                vec![((90_000_001, 30_000_142, "SIG-LOCK".into()), 0.5)],
                can_write,
            );
            assert!(!snap.scanned_signatures.contains(&(90_000_001, 30_000_142, 700_099)));
            assert!(!snap
                .character_scan_progress
                .contains_key(&(90_000_001, 30_000_142, "SIG-LOCK".into())));
        });
    }

    #[test]
    fn legacy_phased_field_write_lock_guard_skips_db_writes() {
        let ctx_locked = test_ctx();
        ctx_locked.db.with_mut_snapshot(|snap| {
            let can_write = !ctx_locked.db.is_write_locked_by_current_thread();
            assert!(!can_write);
            merge_legacy_phased_fields_into_db(
                &ctx_locked.db,
                HashMap::from([(
                    30_002_537,
                    PhasedAsteroidFieldState::new("PHS-LOCK".into(), 30_002_537),
                )]),
                can_write,
            );
            assert!(!snap
                .mining_and_ess_state
                .phased_asteroid_fields
                .contains_key(&30_002_537));
        });
    }
}
