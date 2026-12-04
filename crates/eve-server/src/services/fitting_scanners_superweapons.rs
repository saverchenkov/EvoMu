//! `fitting_scanners_superweapons` — Titan Doomsdays (`superWeaponMgr`), Command Bursts,
//! Dynamic Buffs (`dbuff`), System-Wide Effects, Data/Relic Analyzers, Cargo/Ship Scanners,
//! Entosis Links & Clone Vat Bay (`jumpCloneSvc`).

#![forbid(unsafe_code)]

use super::*;
use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};

/// Canonical V24 `dbuffCollectionID` representing Upwell structure tether invulnerability (`CMB-74`).
pub(crate) const DBUFF_TETHER_INVULNERABILITY_ID: i64 = 60;
/// Sliding TTL (`1 hour`) reported for persistent system-wide / tether dbuff entries (`CMB-74`).
pub(crate) const SYSTEM_EFFECT_DBUFF_TTL_SECS: u64 = 3_600;

#[derive(Debug, Clone)]
pub struct ActiveDbuffEntry {
    pub dbuff_id: u32,
    pub value: f64,
    pub expires_at_unix: u64,
    pub source_module_id: i64,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct HackingSessionState {
    pub container_id: i64,
    pub analyzer_module_id: i64,
    pub virus_coherence: f64,
    pub virus_strength: f64,
    pub core_hp_remaining: f64,
    pub unlocked: bool,
}

/// Per-`ServerContext` runtime state for active hacking sessions (`#1583` Track 2).
#[derive(Debug, Default)]
pub struct HackingRuntimeState {
    /// Active hacking minigame state per target `container_id`.
    pub hacking_states: HashMap<i64, HackingSessionState>,
    /// Active hacking target `container_id` per `character_id`.
    pub active_hacking_target_by_char: HashMap<i64, i64>,
}

/// Per-`ServerContext` runtime state for active ship debuffs (`ship_dbuffs`) and active
/// hacking sessions (`#1583` Track 2).
#[derive(Debug, Default)]
pub struct ScannersSuperweaponsRuntime {
    ship_dbuffs: RankedRwLock<HashMap<i64, Vec<ActiveDbuffEntry>>, RANK_LEAF>,
    hacking: RankedRwLock<HackingRuntimeState, RANK_LEAF>,
}

impl ScannersSuperweaponsRuntime {
    /// Creates an empty per-context scanner/superweapon runtime state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads per-ship debuffs under a short `RANK_LEAF` guard. Never nest DB or actor locks inside `f`.
    pub fn with_ship_dbuffs<R>(&self, f: impl FnOnce(&HashMap<i64, Vec<ActiveDbuffEntry>>) -> R) -> R {
        let guard = self.ship_dbuffs.read().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    /// Mutates per-ship debuffs under a short `RANK_LEAF` guard. Never nest DB or actor locks inside `f`.
    pub fn with_ship_dbuffs_mut<R>(
        &self,
        f: impl FnOnce(&mut HashMap<i64, Vec<ActiveDbuffEntry>>) -> R,
    ) -> R {
        let mut guard = self.ship_dbuffs.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Reads active hacking session maps under a short `RANK_LEAF` guard.
    pub fn with_hacking<R>(&self, f: impl FnOnce(&HackingRuntimeState) -> R) -> R {
        let guard = self.hacking.read().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    /// Mutates active hacking session maps under a short `RANK_LEAF` guard.
    pub fn with_hacking_mut<R>(&self, f: impl FnOnce(&mut HackingRuntimeState) -> R) -> R {
        let mut guard = self.hacking.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Clears `char_id`'s active hacking target and reclaims orphaned `hacking_states` on session
    /// teardown or disconnect (`#1190`, `#1583` Track 2).
    pub fn clear_hacking_session_for_char(&self, char_id: i64) {
        let mut guard = self.hacking.write().unwrap_or_else(|e| e.into_inner());
        if let Some(target_id) = guard.active_hacking_target_by_char.remove(&char_id) {
            let still_targeted = guard
                .active_hacking_target_by_char
                .values()
                .any(|&tid| tid == target_id);
            if !still_targeted {
                guard.hacking_states.remove(&target_id);
            }
        }
    }

    fn retain_ship_dbuffs(
        &self,
        now_unix: u64,
        mut keep_entry: impl FnMut(&ActiveDbuffEntry) -> bool,
    ) -> Vec<i64> {
        let mut guard = self.ship_dbuffs.write().unwrap_or_else(|e| e.into_inner());
        let mut affected = Vec::new();
        guard.retain(|&ship_id, entries| {
            let before = entries.len();
            entries.retain(|e| e.expires_at_unix > now_unix && keep_entry(e));
            if entries.len() != before {
                affected.push(ship_id);
            }
            !entries.is_empty()
        });
        affected.sort_unstable();
        affected.dedup();
        affected
    }
}

/// Returns the active hacking target `container_id` for `char_id` in `ctx`, if any (`#1583` Track 2).
pub fn active_hacking_target_for_char(ctx: &ServerContext, char_id: i64) -> Option<i64> {
    ctx.scanners_superweapons
        .with_hacking(|st| st.active_hacking_target_by_char.get(&char_id).copied())
}

pub(crate) fn unlock_hacking_container_state_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    target_id: i64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    crate::services::inventory_fitting::fitting_containers_ships::set_container_unlocked_snap(
        snap,
        target_id,
        char_id,
        true,
        now_unix,
    )?;
    let locked_by_job = snap.is_item_locked_in_contract_or_job(target_id);
    let in_active_dungeon =
        crate::services::pve_dungeon_runtime::is_active_dungeon_object_in_snap(snap, target_id);
    if let Some(cont) = snap.items.get_mut(&target_id) {
        if !locked_by_job
            && eve_sde::classification::is_solar_system_id_range(cont.location_id)
            && cont.flag == InventoryFlag::Locked
        {
            cont.flag = if in_active_dungeon {
                InventoryFlag::Hangar
            } else {
                InventoryFlag::None
            };
        }
    }
    Ok(())
}

pub(crate) fn finish_hacking_container_unlock_side_effects(
    ctx: &ServerContext,
    char_id: i64,
    target_id: i64,
) {
    ctx.scanners_superweapons.with_hacking_mut(|st| {
        if let Some(entry) = st.hacking_states.get_mut(&target_id) {
            entry.core_hp_remaining = 0.0;
            entry.unlocked = true;
        }
    });
    let _ = crate::services::station_structure::structure_lifecycle::record_structure_hack_reveal(
        ctx, char_id, target_id,
    );
    let hub_sys = ctx.db.with_snapshot(|snap| {
        snap.structures.get(&target_id).and_then(|st| {
            if st.type_id == crate::services::sov_services::TYPE_SOVEREIGNTY_HUB {
                Some(st.solar_system_id)
            } else {
                None
            }
        })
    });
    if let Some(sys) = hub_sys {
        crate::services::sov_services::record_hub_hack(ctx, sys, target_id, 3_600);
    }
}

pub fn mark_hacking_container_unlocked(ctx: &ServerContext, char_id: i64, target_id: i64) {
    let now_unix = ctx.now_unix_secs();
    if let Err(err) = ctx
        .db
        .try_with_mut_snapshot(|snap| unlock_hacking_container_state_in_snap(snap, char_id, target_id, now_unix))
    {
        tracing::error!(error = %err.message, target_id, "mark_hacking_container_unlocked failed");
    }
    finish_hacking_container_unlock_side_effects(ctx, char_id, target_id);
}

fn load_ship_clone_offers(snap: &eve_db::WorldStateSnapshot) -> HashMap<i64, (i64, i64)> {
    snap.cluster_and_runtime.ship_clone_offers.clone()
}

fn save_ship_clone_offers(snap: &mut eve_db::WorldStateSnapshot, offers: &HashMap<i64, (i64, i64)>) {
    snap.cluster_and_runtime.ship_clone_offers = offers.clone();
}

/// Collects active `ship_dbuffs` for `ship_id` at `now_unix` (pruning expired entries) as [`eve_dogma::GangBurstEffect`]s.
pub(crate) fn active_ship_dbuff_gang_bursts(
    ctx: &ServerContext,
    ship_id: i64,
    now_unix: u64,
) -> Vec<eve_dogma::GangBurstEffect> {
    ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        let Some(entries) = dbuffs.get_mut(&ship_id) else {
            return Vec::new();
        };
        entries.retain(|e| e.expires_at_unix > now_unix);
        entries
            .iter()
            .map(|e| eve_dogma::GangBurstEffect {
                source_item_id: e.source_module_id,
                source_type_id: None,
                dbuff_id: Some(e.dbuff_id),
                value: e.value,
                modifiers: Vec::new(),
            })
            .collect()
    })
}

/// Computes aggregated active `dbuff` values for `ship_id` at `now_unix`, pruning expired entries.
pub(crate) fn get_aggregated_ship_dbuffs(
    ctx: &ServerContext,
    ship_id: i64,
    now_unix: u64,
) -> HashMap<u32, (f64, u64)> {
    let mut by_id: HashMap<u32, (Vec<f64>, u64)> = HashMap::new();
    ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        if let Some(entries) = dbuffs.get_mut(&ship_id) {
            entries.retain(|e| e.expires_at_unix > now_unix);
            for e in entries.iter() {
                let slot = by_id.entry(e.dbuff_id).or_insert_with(|| (Vec::new(), 0));
                slot.0.push(e.value);
                slot.1 = slot.1.max(e.expires_at_unix);
            }
        }
    });
    // Include system-wide weather/storm (`group_id == 1975` / `920`) `warfareBuff*` dbuffs in the ship's solar system
    let sys_id_opt: Option<u32> = ctx.db.with_snapshot(|snap| {
        let ship = snap.items.get(&ship_id)?;
        u32::try_from(ship.location_id)
            .ok()
            .filter(|s| ctx.sde.solar_systems.contains_key(s))
            .or_else(|| snap.characters.get(&ship.owner_id).map(|c| c.solar_system_id))
    });
    if let Some(sys_id) = sys_id_opt {
        for (dbuff_id, val) in crate::services::pve_incursion_lifecycle::get_incursion_system_wide_dbuffs(ctx, sys_id) {
            if val.abs() > 1e-9 {
                let exp = now_unix + SYSTEM_EFFECT_DBUFF_TTL_SECS;
                let slot = by_id.entry(dbuff_id).or_insert_with(|| (Vec::new(), exp));
                slot.0.push(val);
                slot.1 = slot.1.max(exp);
            }
        }
    }
    let space_sys_and_tids: Option<(u32, Vec<u32>)> = ctx.db.with_snapshot(|snap| {
        let ship = snap.items.get(&ship_id)?;
        let sys_id = u32::try_from(ship.location_id)
            .ok()
            .filter(|s| ctx.sde.solar_systems.contains_key(s))?;
        let tids: Vec<u32> = snap
            .items
            .items_in_location(i64::from(sys_id))
            .filter(|i| {
                ctx.sde
                    .types
                    .get(&i.type_id)
                    .is_some_and(|t| matches!(t.group_id, 920 | 1975))
            })
            .map(|i| i.type_id)
            .collect();
        Some((sys_id, tids))
    });
    let sys_tids: Vec<u32> = match space_sys_and_tids {
        Some((sys_id, mut tids)) => {
            let (eff_opt, eff_list) = ctx.systems.get_system_wide_effects(sys_id);
            if let Some(eff_tid) = eff_opt {
                if !tids.contains(&eff_tid) {
                    tids.push(eff_tid);
                }
            }
            for eff_tid in eff_list {
                if !tids.contains(&eff_tid) {
                    tids.push(eff_tid);
                }
            }
            tids
        }
        None => Vec::new(),
    };
    for tid in sys_tids {
        if let Some(t) = ctx.sde.types.get(&tid) {
            for (id_attr, val_attr) in [(2468u16, 2469u16), (2470, 2471), (2472, 2473), (2536, 2537)] {
                let dbuff_id = t.default_attributes.get(&id_attr).copied().unwrap_or(0.0) as u32;
                let val = t.default_attributes.get(&val_attr).copied().unwrap_or(0.0);
                if dbuff_id > 0 && val.abs() > 1e-9 {
                    let exp = now_unix + SYSTEM_EFFECT_DBUFF_TTL_SECS;
                    let slot = by_id.entry(dbuff_id).or_insert_with(|| (Vec::new(), exp));
                    slot.0.push(val);
                    slot.1 = slot.1.max(exp);
                }
            }
        }
    }
    let mut out = HashMap::with_capacity(by_id.len());
    for (dbuff_id, (vals, max_exp)) in by_id {
        let mode = ctx
            .sde
            .dbuff_collections
            .get(&dbuff_id)
            .map(|c| c.aggregate_mode.as_str())
            .unwrap_or("Maximum");
        let agg = eve_dogma::aggregate_dbuff_values(mode, &vals);
        out.insert(dbuff_id, (agg, max_exp));
    }
    out
}

/// Removes all `ship_dbuffs` entries originating from `source_module_id` (plus expired entries)
/// in `ctx`, returning the sorted affected ship IDs.
pub(crate) fn clear_ship_dbuffs_by_source_module(
    ctx: &ServerContext,
    source_module_id: i64,
) -> Vec<i64> {
    ctx.scanners_superweapons
        .retain_ship_dbuffs(ctx.now_unix_secs(), |e| e.source_module_id != source_module_id)
}

/// Collects the effective `(dbuffCollectionID, value, expiryFiletime)` list for `DestinyEvent::OnDbuffUpdated`,
/// preserving ship tether invulnerability (`60`) if currently tethered in `sys_opt`.
pub(crate) fn collect_ship_destiny_dbuffs(
    ctx: &ServerContext,
    sys_opt: Option<&crate::system_actor::SystemHandle>,
    ship_id: i64,
    now_unix: u64,
) -> Vec<(i64, f64, i64)> {
    let agg = get_aggregated_ship_dbuffs(ctx, ship_id, now_unix);
    let mut dbuffs: Vec<(i64, f64, i64)> = agg
        .into_iter()
        .map(|(id, (val, exp_unix))| {
            (
                i64::from(id),
                val,
                eve_destiny::unix_to_filetime(exp_unix),
            )
        })
        .collect();
    if let Some(sys) = sys_opt {
        let tethered = sys.view().is_ball_tethered(ship_id);
        if tethered
            && !dbuffs
                .iter()
                .any(|&(id, _, _)| id == DBUFF_TETHER_INVULNERABILITY_ID)
        {
            dbuffs.push((
                DBUFF_TETHER_INVULNERABILITY_ID,
                1.0,
                eve_destiny::unix_to_filetime(now_unix + SYSTEM_EFFECT_DBUFF_TTL_SECS),
            ));
        }
    }
    dbuffs.sort_unstable_by_key(|&(id, _, _)| id);
    dbuffs
}

fn resolve_ship_system_handle_sync(
    ctx: &ServerContext,
    ship_id: i64,
) -> Option<crate::system_actor::SystemHandle> {
    ctx.systems
        .find_ball_system_sync(ship_id)
        .or_else(|| {
            ctx.db.with_snapshot(|snap| {
                snap.items
                    .get(&ship_id)
                    .and_then(|i| u32::try_from(i.location_id).ok())
                    .filter(|s| {
                        ctx.sde.solar_systems.contains_key(s)
                            || eve_sde::classification::is_abyssal_system(&ctx.sde, *s)
                    })
            })
        })
        .and_then(|sys_id| ctx.systems.get_handle(sys_id))
}

/// Pushes refreshed fittings and non-blocking `DestinyEvent::OnDbuffUpdated` state to affected ships.
pub(crate) fn sync_ship_dbuffs_and_destiny_sync(
    ctx: &ServerContext,
    ship_ids: &[i64],
    now_unix: u64,
) {
    for &ship_id in ship_ids {
        ctx.invalidate_and_push_fit(ship_id);
        if let Some(sys) = resolve_ship_system_handle_sync(ctx, ship_id) {
            let dbuffs = collect_ship_destiny_dbuffs(ctx, Some(&sys), ship_id, now_unix);
            let _ = sys.enqueue_destiny_event(
                ship_id,
                eve_destiny::DestinyEvent::OnDbuffUpdated {
                    ball_id: ship_id,
                    dbuffs,
                },
            );
        }
    }
}

/// Pushes refreshed fittings and `DestinyEvent::OnDbuffUpdated` state onto `sys` for `ship_ids`.
pub(crate) async fn sync_ship_dbuffs_and_destiny(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    ship_ids: &[i64],
    now_unix: u64,
) {
    for &ship_id in ship_ids {
        ctx.invalidate_and_push_fit(ship_id);
        let dbuffs = collect_ship_destiny_dbuffs(ctx, Some(sys), ship_id, now_unix);
        let _ = sys
            .emit_destiny_event(
                ship_id,
                eve_destiny::DestinyEvent::OnDbuffUpdated {
                    ball_id: ship_id,
                    dbuffs,
                },
            )
            .await;
    }
}

/// Purges expired command-burst `ship_dbuffs` for `ctx` at `now_unix` and pushes updated fit
/// projections and `DestinyEvent::OnDbuffUpdated` to affected in-space actors (`#834`, `#922`, `#1122`).
pub fn purge_expired_ship_dbuffs_all(ctx: &ServerContext, now_unix: u64) {
    let expired_ships = ctx.scanners_superweapons.retain_ship_dbuffs(now_unix, |_| true);
    sync_ship_dbuffs_and_destiny_sync(ctx, &expired_ships, now_unix);
}

pub fn apply_active_dbuffs_and_system_effects_to_ship_attrs(
    ctx: &ServerContext,
    ship_id: i64,
    attrs: &mut HashMap<u16, f64>,
) {
    apply_active_dbuffs_and_system_effects_to_ship_attrs_excluding(ctx, ship_id, &[], attrs);
}

/// Applies active `dbuff` modifiers (skipping `excluded_dbuff_ids` already evaluated in `ShipFittingEngine::gang_bursts`)
/// and system-wide wormhole/storm modifiers to a ship's attribute map.
pub(crate) fn apply_active_dbuffs_and_system_effects_to_ship_attrs_excluding(
    ctx: &ServerContext,
    ship_id: i64,
    excluded_dbuff_ids: &[u32],
    attrs: &mut HashMap<u16, f64>,
) {
    let now_unix = ctx.now_unix_secs();
    let agg_dbuffs = get_aggregated_ship_dbuffs(ctx, ship_id, now_unix);
    for (dbuff_id, (val, _)) in agg_dbuffs {
        if excluded_dbuff_ids.contains(&dbuff_id) {
            continue;
        }
        if let Some(coll) = ctx.sde.dbuff_collections.get(&dbuff_id) {
            let mut target_aids = coll.item_modifiers.clone();
            for &aid in &coll.location_modifiers {
                if !target_aids.contains(&aid) {
                    target_aids.push(aid);
                }
            }
            for &aid in &target_aids {
                let base = attrs.get(&aid).copied().unwrap_or(1.0);
                let modified = match coll.operation.as_str() {
                    "PostMul" => base * val,
                    "ModAdd" => base + val,
                    "PostAssignment" => val,
                    _ => base * (1.0 + val / 100.0), // PostPercent
                };
                attrs.insert(aid, modified);
            }
        }
    }

    let sys_id_opt = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&ship_id)
            .and_then(|i| {
                u32::try_from(i.location_id)
                    .ok()
                    .filter(|s| {
                        ctx.sde.solar_systems.contains_key(s)
                            || eve_sde::classification::is_abyssal_system(&ctx.sde, *s)
                    })
            })
            .or_else(|| {
                let owner_id = snap.items.get(&ship_id).map(|i| i.owner_id)?;
                snap.characters.get(&owner_id).map(|c| c.solar_system_id)
            })
            .or_else(|| {
                snap.characters
                    .values()
                    .find(|c| c.active_ship_id == ship_id)
                    .map(|c| c.solar_system_id)
            })
    });
    if let Some(sys_id) = sys_id_opt {
        let in_abyssal_sys = eve_sde::classification::is_abyssal_system(&ctx.sde, sys_id);
        let pocket_weather = crate::services::pve_special_sites_abyssal::read_abyssal_state(ctx, |st| {
            st.pockets
                .values()
                .find(|p| {
                    !p.completed
                        && !p.collapsed_destroyed
                        && (p.ship_id == ship_id || p.fleet_ship_ids.contains(&ship_id))
                })
                .or_else(|| {
                    in_abyssal_sys.then(|| {
                        st.pockets
                            .values()
                            .find(|p| !p.completed && !p.collapsed_destroyed && p.abyssal_solar_system_id == sys_id)
                    })?
                })
                .map(|p| (p.weather, p.weather_penalty_pct, p.weather_bonus_pct))
        });
        if let Some((w, pen, bon)) = pocket_weather {
            crate::services::pve_abyssal_hazards::apply_abyssal_weather_to_ship_attrs(
                w, pen, bon, attrs,
            );
        }
        if let Some(inc_eff) = crate::services::pve_special_sites::get_incursion_effects_for_system(ctx, sys_id) {
            if let Some(v) = attrs.get_mut(&263) {
                *v *= (1.0 - inc_eff.shield_penalty).max(0.01);
            }
            if let Some(v) = attrs.get_mut(&265) {
                *v *= (1.0 - inc_eff.armor_penalty).max(0.01);
            }
            if let Some(v) = attrs.get_mut(&482) {
                *v *= (1.0 - inc_eff.capacitor_penalty).max(0.01);
            }
            let cur_dmg = attrs.get(&64).copied().unwrap_or(1.0);
            attrs.insert(64, cur_dmg * (1.0 - inc_eff.damage_penalty).max(0.01));
        }
        let mut snap_eff_items: Vec<(i64, TypeId)> = ctx.db.with_snapshot(|snap| {
            snap.items
                .items_in_location(sys_id as i64)
                .filter(|i| {
                    matches!(i.type_id, 47378..=47392)
                        || ctx.sde.types.get(&i.type_id).is_some_and(|t| t.group_id == 920)
                })
                .map(|i| (i.item_id, i.type_id))
                .collect()
        });
        snap_eff_items.sort_unstable_by_key(|&(iid, _)| iid);
        let eff_tids: Vec<TypeId> = if !snap_eff_items.is_empty() {
            snap_eff_items.into_iter().map(|(_, tid)| tid).collect()
        } else {
            let (eff_opt, eff_list) = ctx.systems.get_system_wide_effects(sys_id);
            let filtered_list: Vec<TypeId> = eff_list
                .into_iter()
                .filter(|&t| !(47378..=47392).contains(&t))
                .collect();
            if !filtered_list.is_empty() {
                filtered_list
            } else if let Some(eff_tid) = eff_opt.filter(|&t| !(47378..=47392).contains(&t)) {
                vec![eff_tid]
            } else {
                eve_dogma::resolve_system_wormhole_phenomenon(&ctx.sde, sys_id, None)
                    .map(|(_, _, _, eff_tid)| vec![eff_tid])
                    .unwrap_or_default()
            }
        };
        if !eff_tids.is_empty() {
            let (target_cat_id, is_npc_or_sleeper, ship_type_id_opt) = ctx.db.with_snapshot(|snap| {
                snap.items
                    .get(&ship_id)
                    .map(|item| {
                        let cat = ctx.sde.types.get(&item.type_id).map(|t| t.category_id).unwrap_or(6);
                        (cat, cat == 11 || (item.owner_id > 0 && item.owner_id < 10_000), Some(item.type_id))
                    })
                    .unwrap_or((6, false, None))
            });
            if target_cat_id == 6 && !is_npc_or_sleeper {
                if let Some(ship_type) = ship_type_id_opt.and_then(|tid| ctx.sde.types.get(&tid)) {
                    for (&aid, &val) in &ship_type.default_attributes {
                        attrs.entry(aid).or_insert(val);
                    }
                }
            }
            for eff_tid in eff_tids {
                eve_dogma::apply_wormhole_phenomenon_to_attributes(
                    &ctx.sde, eff_tid, target_cat_id, is_npc_or_sleeper, attrs,
                );
            }
        }
    }
    crate::services::tactical_modules::apply_tactical_module_ship_attributes(ctx, ship_id, attrs);
}

/// Applies Command Burst (`group_id == 1770`) fleet `dbuffs` to all fleet members in range.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn activate_command_burst_module(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    module_id: i64,
    mod_type: &eve_sde::InvType,
    mod_state: &eve_dogma::DogmaItemState,
    charge_tid_opt: Option<TypeId>,
    _duration_s: f64,
    _kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id)?;
    crate::services::tactical_modules::activate_command_burst(
        ctx,
        sys,
        char_id,
        ship_id,
        sys_id,
        module_id,
        mod_type,
        mod_state,
        charge_tid_opt,
        &fit,
    )
    .await
}

/// Rejects a cargo/ship scan when the target ball is beyond the module's evaluated
/// `cargoScanRange` (`126`) / `shipScanRange` (`125`) SDE attribute.
async fn scanner_range_check(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    ship_id: i64,
    target_id: i64,
    mod_state: &eve_dogma::DogmaItemState,
    range_attr: AttributeId,
) -> Result<(), BridgeRpcError> {
    let range_m = mod_state.get_attribute(range_attr, &ctx.sde);
    let (Ok(Some((_, own))), Ok(Some((_, tgt)))) =
        (sys.get_ball_snapshot(ship_id).await, sys.get_ball_snapshot(target_id).await)
    else {
        return Err(BridgeRpcError {
            code: "TargetNotInSpace".into(),
            message: format!("Scan target {target_id} is not in space with ship {ship_id}"),
            client_error: None,
        });
    };
    let dist = (own.position - tgt.position).length() - own.radius - tgt.radius;
    if range_m > 0.0 && dist > range_m {
        return Err(BridgeRpcError::target_out_of_range(
            crate::services::inventory_fitting::resolve_target_display_name(ctx, target_id),
            mod_state.type_id as i64,
            dist,
            format!("Target {target_id} is {dist:.0} m away; scanner range is {range_m:.0} m"),
        ));
    }
    Ok(())
}

/// Post-scan observer dispatch seam invoked after Cargo Scanner (`group_id == 47`) completes so
/// PvE site observers stay decoupled from the scanner RPC handler (`CMB-74`).
async fn dispatch_cargo_scan_site_observers(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: u32,
    target_id: i64,
    cargo_list: &[(i32, i64)],
) {
    crate::services::pve_homefront_sites::on_homefront_cargo_scanned(
        ctx,
        char_id,
        solar_system_id,
        target_id,
        cargo_list,
    )
    .await;
}

/// Handles Data/Relic Analyzer (`538`), Cargo Scanner (`47`), Ship Scanner (`48`),
/// Entosis Link (`1313`), and Clone Vat Bay (`815`) activation in `dogmaIM.Activate`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_scanner_analyzer_entosis_activation(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    mod_type: &eve_sde::InvType,
    mod_state: &eve_dogma::DogmaItemState,
    target_id_opt: Option<i64>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match mod_type.group_id {
        // Data Analyzer (`22175`) / Relic Analyzer (`22177`, `group_id == 538`)
        538 => {
            let Some(target_id) = target_id_opt else {
                return Some(Err(BridgeRpcError {
                    code: "TargetRequired".into(),
                    message: "Data/Relic Analyzer requires a locked target container".into(),
                    client_error: None,
                }));
            };
            if let Err(e) = scanner_range_check(ctx, sys, ship_id, target_id, mod_state, 54).await {
                return Some(Err(e));
            }
            let base_coherence = mod_state.get_attribute(1909, &ctx.sde).max(mod_type.default_attributes.get(&1909).copied().unwrap_or(40.0));
            let base_strength = mod_state.get_attribute(1910, &ctx.sde).max(mod_type.default_attributes.get(&1910).copied().unwrap_or(20.0));
            if let Some(res) = crate::services::sov_gameplay::try_handle_sov_hub_data_hack(
                ctx, char_id, target_id, module_id, mod_type, base_coherence, base_strength,
            ) {
                return Some(res);
            }
            if let Some(st_owner_corp) = ctx.db.with_snapshot(|s| s.structures.get(&target_id).map(|st| st.owner_corp_id)) {
                let caller_corp = ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.corporation_id)).unwrap_or(0);
                if caller_corp != 0 && caller_corp == st_owner_corp {
                    return Some(Err(BridgeRpcError {
                        code: "CannotHackOwnStructure".into(),
                        message: "Cannot run a Data Analyzer hack against a structure owned by your own corporation".into(),
                        client_error: None,
                    }));
                }
                if mod_type.name.contains("Relic") || matches!(mod_type.type_id, 22177 | 22178) {
                    return Some(Err(BridgeRpcError {
                        code: "DataAnalyzerRequired".into(),
                        message: "Hacking an Upwell structure requires a Data Analyzer".into(),
                        client_error: None,
                    }));
                }
            }
            let skills = ctx.character_skill_levels(char_id);
            let hack_lvl = skills.get(&3405).copied().unwrap_or(0).max(skills.get(&3408).copied().unwrap_or(0));
            let base_coherence = mod_state.get_attribute(1909, &ctx.sde).max(mod_type.default_attributes.get(&1909).copied().unwrap_or(40.0));
            let base_strength = mod_state.get_attribute(1910, &ctx.sde).max(mod_type.default_attributes.get(&1910).copied().unwrap_or(20.0));
            let coherence = base_coherence + 10.0 * (hack_lvl as f64);
            let strength = base_strength + 2.0 * (hack_lvl as f64);

            ctx.scanners_superweapons.with_hacking_mut(|st| {
                st.active_hacking_target_by_char.insert(char_id, target_id);
                st.hacking_states.insert(
                    target_id,
                    HackingSessionState {
                        container_id: target_id,
                        analyzer_module_id: module_id,
                        virus_coherence: coherence,
                        virus_strength: strength,
                        core_hp_remaining: 40.0,
                        unlocked: false,
                    },
                );
            });

            let start_event_data = PyRep::Dict(vec![
                (
                    PyRep::String("moduleTypeID".into()),
                    PyRep::Integer(mod_type.type_id as i64),
                ),
                (PyRep::String("moduleID".into()), PyRep::Integer(module_id)),
                (PyRep::String("containerID".into()), PyRep::Integer(target_id)),
                (PyRep::String("targetID".into()), PyRep::Integer(target_id)),
            ]);
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnHackingStart {
                    event_data: start_event_data,
                },
            );
            let virus_data = PyRep::keyval([
                ("containerID", PyRep::Integer(target_id)),
                ("coherence", PyRep::Real(coherence)),
                ("strength", PyRep::Real(strength)),
            ]);
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnHackingVirusChanged {
                    object_data: virus_data,
                    event_id: 1,
                },
            );

            Some(Ok(PyRep::keyval([
                ("moduleID", PyRep::Integer(module_id)),
                ("targetID", PyRep::Integer(target_id)),
                ("virusCoherence", PyRep::Real(coherence)),
                ("virusStrength", PyRep::Real(strength)),
                ("coreRestored", PyRep::Bool(true)),
                ("containerUnlocked", PyRep::Bool(false)),
            ])))
        }

        // Cargo Scanner (`group_id == 47`, e.g. `442` Cargo Scanner I)
        47 => {
            let Some(target_id) = target_id_opt else {
                return Some(Err(BridgeRpcError {
                    code: "TargetRequired".into(),
                    message: "Cargo Scanner requires a locked target".into(),
                    client_error: None,
                }));
            };
            if let Err(e) = scanner_range_check(ctx, sys, ship_id, target_id, mod_state, 126).await {
                return Some(Err(e));
            }
            // Blockade Runners (`group 1202`, `cargoScanResistance` attr `188` >= 1.0) return an empty cargo scan result
            let is_cargo_scan_immune = {
                let target_tid = ctx
                    .db
                    .with_snapshot(|snap| snap.items.get(&target_id).map(|i| i.type_id))
                    .or_else(|| {
                        sys.get_ball_position_sync(target_id).and_then(|_| None)
                    });
                let ball_tid = if let Some(tid) = target_tid {
                    Some(tid)
                } else {
                    sys.get_ball_snapshot(target_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|(_, b)| b.type_id)
                };
                ball_tid
                    .and_then(|tid| ctx.sde.types.get(&tid))
                    .is_some_and(|t| {
                        t.group_id == 1202
                            || t.default_attributes.get(&188).copied().unwrap_or(0.0) >= 1.0
                            || t.default_attributes.get(&1886).copied().unwrap_or(0.0) >= 1.0
                    })
            };
            if is_cargo_scan_immune {
                crate::services::notify_emitters_combat_ess_progression::emit_cargo_scan_complete(
                    ctx,
                    char_id,
                    target_id,
                    Vec::new(),
                );
                return Some(Ok(PyRep::keyval([
                    ("moduleID", PyRep::Integer(module_id)),
                    ("targetID", PyRep::Integer(target_id)),
                    ("cargoScanImmune", PyRep::Bool(true)),
                    ("totalScannedQuantity", PyRep::Integer(0)),
                    ("scannedItems", PyRep::List(Vec::new())),
                ])));
            }
            let (scanned_items, total_qty) = ctx.db.with_snapshot(|snap| {
                let mut list = Vec::new();
                let mut sum_qty = 0_i64;
                for item in snap.items.items_in_location(target_id) {
                    if item.quantity > 0 {
                        if crate::domain::fitting::is_ship_fitting_slot_flag(item.flag) {
                            continue;
                        }
                        let flg = item.flag as u16;
                        sum_qty += item.quantity as i64;
                        list.push(PyRep::keyval([
                            ("itemID", PyRep::Integer(item.item_id)),
                            ("typeID", PyRep::Integer(item.type_id as i64)),
                            ("quantity", PyRep::Integer(item.quantity as i64)),
                            ("flagID", PyRep::Integer(flg as i64)),
                        ]));
                    }
                }
                (list, sum_qty)
            });
            // DERIVED payload layout: client `shipUI.OnCargoScanComplete(shipID, cargoList)`.
            let cargo_list: Vec<(i32, i64)> = scanned_items
                .iter()
                .map(|e| {
                    (
                        e.dict_get("typeID").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                        e.dict_get("quantity").and_then(|v| v.as_i64()).unwrap_or(0),
                    )
                })
                .collect();
            dispatch_cargo_scan_site_observers(
                ctx,
                char_id,
                sys.solar_system_id,
                target_id,
                &cargo_list,
            )
            .await;
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnCargoScanComplete {
                    ship_id: target_id,
                    cargo_list,
                },
            );
            Some(Ok(PyRep::keyval([
                ("moduleID", PyRep::Integer(module_id)),
                ("targetID", PyRep::Integer(target_id)),
                ("totalScannedQuantity", PyRep::Integer(total_qty)),
                ("scannedItems", PyRep::List(scanned_items)),
            ])))
        }

        // Ship Scanner (`group_id == 48`, e.g. `443` Ship Scanner I)
        48 => {
            let Some(target_id) = target_id_opt else {
                return Some(Err(BridgeRpcError {
                    code: "TargetRequired".into(),
                    message: "Ship Scanner requires a locked target ship".into(),
                    client_error: None,
                }));
            };
            if let Err(e) = scanner_range_check(ctx, sys, ship_id, target_id, mod_state, 125).await {
                return Some(Err(e));
            }
            let (fitted_mods, charges) = ctx.db.with_snapshot(|snap| {
                let mut mods = Vec::new();
                let mut chgs = Vec::new();
                for item in snap.items.items_in_location(target_id) {
                    if item.quantity > 0
                        && crate::domain::fitting::is_ship_fitting_slot_flag(item.flag)
                    {
                        let flg = item.flag as u16;
                        let cat = ctx
                            .sde
                            .types
                            .get(&item.type_id)
                            .map(|t| t.category_id)
                            .unwrap_or(7);
                        if cat == 8 {
                            chgs.push(PyRep::keyval([
                                ("itemID", PyRep::Integer(item.item_id)),
                                ("typeID", PyRep::Integer(item.type_id as i64)),
                                ("flagID", PyRep::Integer(flg as i64)),
                                ("quantity", PyRep::Integer(item.quantity as i64)),
                            ]));
                        } else {
                            mods.push(PyRep::keyval([
                                ("itemID", PyRep::Integer(item.item_id)),
                                ("typeID", PyRep::Integer(item.type_id as i64)),
                                ("flagID", PyRep::Integer(flg as i64)),
                            ]));
                        }
                    }
                }
                (mods, chgs)
            });
            let cs = sys
                .get_combat_state(target_id)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            // DERIVED payload layout: client `shipUI.OnShipScanCompleted(shipID, capacitorCharge,
            // capacitorCapacity, hardwareList)`.
            let hardware: Vec<(i32, i64)> = fitted_mods
                .iter()
                .chain(charges.iter())
                .map(|e| {
                    (
                        e.dict_get("typeID").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
                        e.dict_get("quantity").and_then(|v| v.as_i64()).unwrap_or(1),
                    )
                })
                .collect();
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnShipScanCompleted {
                    ship_id: target_id,
                    capacitor_charge: cs.capacitor,
                    capacitor_capacity: cs.max_capacitor,
                    hardware_list: hardware,
                },
            );
            Some(Ok(PyRep::keyval([
                ("moduleID", PyRep::Integer(module_id)),
                ("targetID", PyRep::Integer(target_id)),
                ("fittedModules", PyRep::List(fitted_mods)),
                ("charges", PyRep::List(charges)),
                ("capacitor", PyRep::Real(cs.capacitor)),
                ("maxCapacitor", PyRep::Real(cs.max_capacitor)),
                ("shieldHP", PyRep::Real(cs.shield_hp)),
                ("armorHP", PyRep::Real(cs.armor_hp)),
                ("hullHP", PyRep::Real(cs.structure_hp)),
            ])))
        }

        // Entosis Link (`group_id == 1313`, e.g. `34593` Entosis Link I, `34595` Entosis Link II)
        1313 => {
            let mut is_sov_target = false;
            if let Some(target_id) = target_id_opt {
                match crate::services::sov_gameplay::precheck_entosis_activation(
                    ctx, target_id, ship_id, char_id,
                )
                .await
                {
                    Ok(flag) => is_sov_target = flag,
                    Err(e) => return Some(Err(e)),
                }
            }
            let res = crate::services::tactical_modules::handle_entosis_link_activation(
                ctx,
                sys,
                char_id,
                ship_id,
                module_id,
                mod_type,
                target_id_opt,
            )
            .await;
            if let (Ok(ref rep), Some(target_id), true) = (&res, target_id_opt, is_sov_target) {
                let cycle_dur = rep
                    .dict_get("cycleDurationSeconds")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(300.0);
                let warmup_done = ctx.now_unix() + (cycle_dur.round() as u64);
                crate::services::sov_gameplay::register_entosis_capture_target(
                    ctx,
                    target_id,
                    ship_id,
                    char_id,
                    warmup_done,
                );
            }
            Some(res)
        }

        // Clone Vat Bay I (`type_id == 23735`, `group_id == 815`)
        815 => Some(activate_clone_vat_bay(ctx, sys, char_id, ship_id, module_id).await),

        _ => None,
    }
}

pub(crate) async fn handle_superweapons_dbuffs_and_clones(
    ctx: &ServerContext,
    session: &mut SessionState,
    _bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("superWeaponMgr", "ActivateSinglePointTargetedModule")
        | ("superWeaponMgr", "ActivateSlashModule") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if session.station_id.is_some() || session.structure_id.is_some() {
                return Some(Err(BridgeRpcError::user_error("CantDoThatWhileDocked")));
            }
            let Some(ship_id) = session.ship_id else {
                return Some(Err(BridgeRpcError { code: "NoActiveShip".into(), message: "Activating a superweapon requires an active Titan".into(), client_error: None }));
            };
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(BridgeRpcError { code: "NotInSpace".into(), message: "Superweapons can only be activated in space".into(), client_error: None }));
            };
            if let Err(e) = crate::services::tactical_modules::check_superweapon_tether_guard(ctx, sys_id, ship_id).await {
                return Some(Err(e));
            }
            let rpc = crate::router::RpcArgs::new(args, kwargs);
            let module_id = match rpc.req_positive_i64(0, "moduleID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mod_type_info = ctx.db.with_snapshot(|snap| {
                snap.items.get(&module_id).and_then(|i| ctx.sde.types.get(&i.type_id))
            });
            if let Some(mt) = mod_type_info {
                if mt.group_id == 588 {
                    let has_eff = |target: &str| {
                        mt.effect_ids
                            .iter()
                            .any(|eid| ctx.sde.effects.get(eid).is_some_and(|e| e.name == target))
                    };
                    if has_eff("doomsdayConeDOT") && method == "ActivateSlashModule" {
                        return Some(crate::services::doomsday_aoe_ops::dispatch_superweapon_aoe_rpc(
                            ctx, session, crate::services::doomsday_aoe_ops::DoomsdayAoeMode::Cone, args,
                        ).await);
                    }
                    if has_eff("doomsdayHOG") && method == "ActivateSinglePointTargetedModule" {
                        return Some(crate::services::doomsday_aoe_ops::dispatch_superweapon_aoe_rpc(
                            ctx, session, crate::services::doomsday_aoe_ops::DoomsdayAoeMode::Spatial, args,
                        ).await);
                    }
                    if has_eff("doomsdaySlash") && method == "ActivateSlashModule" {
                        return Some(crate::services::doomsday_aoe_ops::dispatch_superweapon_aoe_rpc(
                            ctx, session, crate::services::doomsday_aoe_ops::DoomsdayAoeMode::MultiPoint, args,
                        ).await);
                    }
                }
            }
            let target_id_opt = args.get(1).and_then(|a| a.as_i64());
            Some(
                crate::services::tactical_modules::activate_superweapon_with_args(
                    ctx, char_id, ship_id, sys_id, module_id, method, target_id_opt, args,
                ).await,
            )
        }

        ("dogmaIM", "GetDbuffStateForClient")
        | ("dogmaIM", "GetMappedDbuffsForItem")
        | ("dogmaIM", "ApplyBuffsToItems") => {
            handle_dogma_dbuff_rpc(ctx, session, method, args)
        }

        ("dogmaIM", "GetSystemWideEffectsOnShip") => {
            handle_system_wide_effects(ctx, session, method, args)
        }
        ("dogmaIM", "GetSystemWideEffectsInfo") => {
            handle_system_wide_effects(ctx, session, method, args)
        }
        ("dogmaIM", "RefreshSystemWideEnvironment") => {
            handle_system_wide_effects(ctx, session, method, args)
        }
        ("dogmaIM", "ResetSystemWideEffects") => {
            handle_system_wide_effects(ctx, session, method, args)
        }

        ("jumpCloneSvc", "OfferShipCloneInstallation") => {
            handle_ship_clone_installation(ctx, session, method, args)
        }
        ("jumpCloneSvc", "AcceptShipCloneInstallation") => {
            handle_ship_clone_installation(ctx, session, method, args)
        }
        ("jumpCloneSvc", "CancelShipCloneInstallation") => {
            handle_ship_clone_installation(ctx, session, method, args)
        }
        ("jumpCloneSvc", "GetShipCloneState") => {
            handle_ship_clone_installation(ctx, session, method, args)
        }

        _ => None,
    }
}

fn handle_system_wide_effects(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let sys_id = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&s| eve_sde::classification::is_solar_system_id(&ctx.sde, s))
                .map(|s| s as u32)
                .or(session.solar_system_id)
                .unwrap_or(31_000_001);
            let ship_id = session.ship_id.unwrap_or(0);

            if method == "ResetSystemWideEffects" {
                if !session.has_gm_role() {
                    return Some(Err(BridgeRpcError::insufficient_role_with_code(
                        "GMRoleRequired",
                        eve_machonet::service_roles::ROLE_GM_MASK,
                        session.role,
                        "ResetSystemWideEffects",
                        "ResetSystemWideEffects requires GM/Admin authority",
                    )));
                }
                let reset_sys = args
                    .first()
                    .and_then(|a| a.as_i64())
                    .filter(|&s| eve_sde::classification::is_solar_system_id(&ctx.sde, s))
                    .map(|s| s as u32)
                    .unwrap_or(sys_id);
                let _prev = ctx.systems.clear_system_wide_effect(reset_sys);
                if ship_id > 0 {
                    ctx.invalidate_ship_fitting(ship_id);
                }
                ctx.emit_typed(
                    crate::router::NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnSystemWideEffectRemove {
                        source_item_id: reset_sys as i64,
                    },
                );
                let in_space = session.station_id.is_none() && session.structure_id.is_none();
                crate::services::notify_emitters_tournaments_anomalies::emit_update_system_wide_effects_info(
                    ctx,
                    char_id,
                    session.solar_system_id,
                    in_space,
                );
                return Some(Ok(PyRep::keyval([
                    ("solarSystemID", PyRep::Integer(reset_sys as i64)),
                    ("active", PyRep::Bool(false)),
                ])));
            }

            if method == "RefreshSystemWideEnvironment" {
                if !session.has_gm_role() {
                    return Some(Err(BridgeRpcError::insufficient_role_with_code(
                        "GMRoleRequired",
                        eve_machonet::service_roles::ROLE_GM_MASK,
                        session.role,
                        "RefreshSystemWideEnvironment",
                        "RefreshSystemWideEnvironment requires GM/Admin authority",
                    )));
                }
                let phenom_str_opt = args.get(1).and_then(|a| a.as_str()).or_else(|| args.first().and_then(|a| a.as_str()));
                let req_tid_opt = if args.len() >= 2 {
                    args.get(1).and_then(|a| a.as_i64())
                } else {
                    args.first()
                        .and_then(|a| a.as_i64())
                        .filter(|&t| t < i64::from(eve_sde::classification::SOLAR_SYSTEM_ID_MIN))
                }
                .filter(|&t| t > 0)
                .map(|t| t as u32)
                .or_else(|| {
                    eve_dogma::resolve_system_wormhole_phenomenon(&ctx.sde, sys_id, phenom_str_opt)
                        .map(|(_, _, _, tid)| tid)
                });
                if let Some(req_tid) = req_tid_opt {
                    ctx.systems.set_system_wide_effect(sys_id, req_tid);
                    if ship_id > 0 {
                        ctx.invalidate_and_push_fit(ship_id);
                    }
                    if crate::services::notify_emitters_tournaments_anomalies::is_info_bubble_system_wide_effect_type(req_tid) {
                        ctx.emit_typed(
                            crate::router::NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnSystemWideEffectAdd {
                                source_item_id: sys_id as i64,
                                source_type_id: req_tid as i64,
                            },
                        );
                    }
                    let in_space = session.station_id.is_none() && session.structure_id.is_none();
                    crate::services::notify_emitters_tournaments_anomalies::emit_update_system_wide_effects_info(
                        ctx,
                        char_id,
                        session.solar_system_id,
                        in_space,
                    );
                }
            }

            let resolved_wh = eve_dogma::resolve_system_wormhole_phenomenon(&ctx.sde, sys_id, None);
            let active_tid_opt = ctx
                .systems
                .get_system_wide_effects(sys_id)
                .0
                .or_else(|| resolved_wh.map(|(_, _, _, tid)| tid));
            let eff_name = active_tid_opt
                .and_then(|tid| ctx.sde.types.get(&tid))
                .map(|t| t.name.clone())
                .unwrap_or_default();
            let eff_attrs_py: Vec<(PyRep, PyRep)> = active_tid_opt
                .and_then(|tid| ctx.sde.types.get(&tid))
                .map(|t| {
                    t.default_attributes
                        .iter()
                        .map(|(&aid, &val)| (PyRep::Integer(aid as i64), PyRep::Real(val)))
                        .collect()
                })
                .unwrap_or_default();

            let mut ship_attrs = HashMap::new();
            let target_id = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&id| {
                    id > 0
                        && id < i64::from(eve_sde::classification::SOLAR_SYSTEM_ID_MIN)
                        && (id == ship_id
                            || ctx
                                .db
                                .with_snapshot(|snap| snap.items.get(&id).is_some_and(|it| it.owner_id == char_id)))
                })
                .unwrap_or(ship_id);
            if target_id > 0 {
                let mut excluded_dbuffs: Vec<u32> = Vec::new();
                if let Ok(fit) = ctx.fit(char_id, target_id) {
                    let eval_ctx = fit.evaluated_context(&ctx.sde);
                    excluded_dbuffs = fit.gang_bursts.iter().filter_map(|b| b.dbuff_id).collect();
                    for &aid in &[20u16, 37, 55, 64, 68, 70, 76, 84, 90, 97, 99, 114, 116, 117, 118, 160, 263, 265, 267, 268, 269, 270, 271, 272, 273, 274, 482, 507, 552, 554, 653, 654, 1210, 1211, 2125, 2129] {
                        ship_attrs.insert(aid, eval_ctx.ship.get_attribute(aid, &ctx.sde));
                    }
                }
                apply_active_dbuffs_and_system_effects_to_ship_attrs_excluding(ctx, target_id, &excluded_dbuffs, &mut ship_attrs);
            }
            let ship_attrs_py: Vec<(PyRep, PyRep)> = ship_attrs
                .iter()
                .map(|(&aid, &val)| (PyRep::Integer(aid as i64), PyRep::Real(val)))
                .collect();
            let applies_to_capsuleer_ships_only = active_tid_opt
                .and_then(|tid| ctx.sde.types.get(&tid))
                .is_some_and(|t| {
                    !t.effect_ids.is_empty()
                        && t.effect_ids
                            .iter()
                            .filter_map(|eid| ctx.sde.effects.get(eid))
                            .flat_map(|e| e.modifiers.iter())
                            .all(|m| matches!(m.domain.as_str(), "shipID" | "charID"))
                });

            Some(Ok(PyRep::keyval([
                ("solarSystemID", PyRep::Integer(sys_id as i64)),
                ("active", PyRep::Bool(active_tid_opt.is_some())),
                ("hudVisible", PyRep::Bool(active_tid_opt.is_some())),
                ("appliesToCapsuleerShipsOnly", PyRep::Bool(applies_to_capsuleer_ships_only)),
                (
                    "wormholeClass",
                    resolved_wh.map(|(raw_c, _, _, _)| PyRep::Integer(raw_c as i64)).unwrap_or(PyRep::Integer(0)),
                ),
                (
                    "effectiveClassStrength",
                    resolved_wh.map(|(_, eff_c, _, _)| PyRep::Integer(eff_c as i64)).unwrap_or(PyRep::Integer(0)),
                ),
                (
                    "phenomenonName",
                    resolved_wh.map(|(_, _, p, _)| PyRep::String(p.into())).unwrap_or(PyRep::String("None".into())),
                ),
                (
                    "effectTypeID",
                    active_tid_opt
                        .map(|t| PyRep::Integer(t as i64))
                        .unwrap_or(PyRep::None),
                ),
                ("effectName", PyRep::String(eff_name)),
                ("effectAttributes", PyRep::Dict(eff_attrs_py)),
                ("shipAttributes", PyRep::Dict(ship_attrs_py)),
                (
                    "effectiveShieldCapacity",
                    PyRep::Real(ship_attrs.get(&263).copied().unwrap_or(0.0)),
                ),
                (
                    "effectiveArmorHP",
                    PyRep::Real(ship_attrs.get(&265).copied().unwrap_or(0.0)),
                ),
                (
                    "effectiveSignatureRadius",
                    PyRep::Real(ship_attrs.get(&552).copied().unwrap_or(0.0)),
                ),
                (
                    "effectiveMaxVelocity",
                    PyRep::Real(ship_attrs.get(&37).copied().unwrap_or(0.0)),
                ),
                (
                    "effectiveDamageMultiplier",
                    PyRep::Real(ship_attrs.get(&64).copied().unwrap_or(1.0)),
                ),
            ])))
        }

fn handle_ship_clone_installation(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if method == "OfferShipCloneInstallation" {
                let target_char_id = args
                    .first()
                    .and_then(|a| a.as_i64())
                    .unwrap_or(char_id);
                let explicit_ship_id = args.get(1).and_then(|a| a.as_i64()).filter(|&id| id > 0);
                let host_ship_id = explicit_ship_id.or(session.ship_id).unwrap_or(0);
                let (has_vat_bay, caller_controls_ship, same_sys_and_fleet) = ctx.db.with_snapshot(|snap| {
                    let active_ship = session
                        .ship_id
                        .or_else(|| snap.characters.get(&char_id).map(|c| c.active_ship_id))
                        .unwrap_or(0);
                    let controls = host_ship_id > 0
                        && host_ship_id == active_ship
                        && snap.items.get(&host_ship_id).is_some_and(|it| it.owner_id == char_id);
                    let has_vat_bay = crate::services::tactical_modules::is_ship_clone_vat_bay_active(
                        ctx, snap, host_ship_id, ctx.now_unix(),
                    );
                    let sys_and_fleet = if target_char_id == char_id {
                        true
                    } else {
                        let caller_sys = session
                            .solar_system_id
                            .or_else(|| snap.characters.get(&char_id).map(|c| c.solar_system_id))
                            .unwrap_or(0);
                        let target_sys = snap
                            .characters
                            .get(&target_char_id)
                            .map(|c| c.solar_system_id)
                            .unwrap_or(0);
                        let same_fleet = snap
                            .fleets
                            .values()
                            .any(|f| f.members.contains(&char_id) && f.members.contains(&target_char_id));
                        caller_sys > 0 && caller_sys == target_sys && same_fleet
                    };
                    (has_vat_bay, controls, sys_and_fleet)
                });
                if !caller_controls_ship {
                    return Some(Err(BridgeRpcError {
                        code: "MustPilotHostShip".into(),
                        message: "Caller must own and actively pilot the host ship".into(),
                        client_error: None,
                    }));
                }
                if !has_vat_bay {
                    return Some(Err(BridgeRpcError {
                        code: "NoActiveCloneVatBay".into(),
                        message: "Host ship must be a Titan or Rorqual with an online Clone Vat Bay I (type 23735/24258)".into(),
                        client_error: None,
                    }));
                }
                if !same_sys_and_fleet {
                    return Some(Err(BridgeRpcError {
                        code: "TargetNotInSameFleetOrSystem".into(),
                        message: "Target character must be in the same fleet and solar system as the offering ship".into(),
                        client_error: None,
                    }));
                }
                ctx.db.with_mut_snapshot(|snap| {
                    let _ = crate::router::apply_character_transition_in_snap(
                        snap,
                        &ctx.sde,
                        char_id,
                        crate::router::TransitionLocation::KeepCurrent,
                        Some(host_ship_id),
                        false,
                        false,
                    );
                    let mut offers = load_ship_clone_offers(snap);
                    offers.insert(target_char_id, (char_id, host_ship_id));
                    save_ship_clone_offers(snap, &offers);
                });
                crate::services::jump_clone_names::emit_ship_clone_offered(ctx, char_id, target_char_id, host_ship_id);
                return Some(Ok(PyRep::keyval([
                    ("offeringCharID", PyRep::Integer(char_id)),
                    ("targetCharID", PyRep::Integer(target_char_id)),
                    ("hostShipID", PyRep::Integer(host_ship_id)),
                    ("offered", PyRep::Bool(true)),
                ])));
            }

            if method == "CancelShipCloneInstallation" {
                let offerer_opt = ctx.db.with_mut_snapshot(|snap| {
                    let mut offers = load_ship_clone_offers(snap);
                    let res = if let Some((off, _)) = offers.remove(&char_id) {
                        Some(off)
                    } else {
                        let k = offers.iter().find(|(_, (o, _))| *o == char_id).map(|(&k, _)| k);
                        if let Some(target_k) = k {
                            offers.remove(&target_k);
                        }
                        k
                    };
                    save_ship_clone_offers(snap, &offers);
                    res
                });
                crate::services::jump_clone_names::emit_ship_clone_canceled(ctx, char_id, offerer_opt);
                return Some(Ok(PyRep::Bool(true)));
            }

            if method == "AcceptShipCloneInstallation" {
                let explicit_ship_id = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
                let offer_opt = ctx.db.with_mut_snapshot(|snap| {
                    let mut offers = load_ship_clone_offers(snap);
                    let opt = offers.remove(&char_id);
                    save_ship_clone_offers(snap, &offers);
                    opt
                });
                let Some((offerer_id, host_ship_id)) = offer_opt else {
                    return Some(Err(BridgeRpcError {
                        code: "NoCloneOfferFound".into(),
                        message: "No pending ship clone installation offer found".into(),
                        client_error: None,
                    }));
                };
                if let Some(req_ship_id) = explicit_ship_id {
                    if req_ship_id != host_ship_id {
                        return Some(Err(BridgeRpcError {
                            code: "NoCloneOfferFound".into(),
                            message: "Requested ship ID does not match the pending clone installation offer".into(),
                            client_error: None,
                        }));
                    }
                }
                let skills = ctx.character_skill_levels(char_id);
                let max_clones = (skills.get(&24242).copied().unwrap_or(0)
                    + skills.get(&33407).copied().unwrap_or(0)) as usize;
                let clone_res = ctx.db.try_with_mut_snapshot(|snap| {
                    let offerer_owns_and_pilots = snap
                        .items
                        .get(&host_ship_id)
                        .is_some_and(|it| it.owner_id == offerer_id)
                        && snap
                            .characters
                            .get(&offerer_id)
                            .is_some_and(|c| c.active_ship_id == host_ship_id);
                    if !offerer_owns_and_pilots {
                        return Err(BridgeRpcError {
                            code: "MustPilotHostShip".into(),
                            message: "Offering character no longer owns or pilots the host ship".into(),
                            client_error: None,
                        });
                    }
                    let offerer_sys = snap
                        .characters
                        .get(&offerer_id)
                        .map(|c| c.solar_system_id)
                        .unwrap_or(0);
                    let target_sys = session
                        .solar_system_id
                        .or_else(|| snap.characters.get(&char_id).map(|c| c.solar_system_id))
                        .unwrap_or(0);
                    if offerer_sys == 0 || offerer_sys != target_sys {
                        return Err(BridgeRpcError {
                            code: "TargetNotInSameFleetOrSystem".into(),
                            message: "Accepting character is no longer in the same solar system as the host ship".into(),
                            client_error: None,
                        });
                    }
                    if !crate::services::tactical_modules::is_ship_clone_vat_bay_active(
                        ctx, snap, host_ship_id, ctx.now_unix(),
                    ) {
                        return Err(BridgeRpcError {
                            code: "NoActiveCloneVatBay".into(),
                            message: "Host ship does not have an active Clone Vat Bay".into(),
                            client_error: None,
                        });
                    }
                    let same_fleet = char_id == offerer_id
                        || snap
                            .fleets
                            .values()
                            .any(|f| f.members.contains(&char_id) && f.members.contains(&offerer_id));
                    if !same_fleet {
                        return Err(BridgeRpcError {
                            code: "TargetNotInSameFleetOrSystem".into(),
                            message: "Accepting character must be in the host pilot's fleet".into(),
                            client_error: None,
                        });
                    }
                    let existing_count = snap.jump_clones.get(&char_id).map_or(0, |v| v.len());
                    if existing_count >= max_clones {
                        return Err(BridgeRpcError {
                            code: "JumpCloneLimitReached".into(),
                            message: format!("Character {char_id} has {existing_count} jump clones (max {max_clones})"),
                            client_error: None,
                        });
                    }
                    snap.next_entity_id += 1;
                    let cid = snap.next_entity_id;
                    snap.jump_clones.entry(char_id).or_default().push(eve_db::JumpCloneRecord {
                        jump_clone_id: cid,
                        character_id: char_id,
                        location_id: host_ship_id,
                        implants: Vec::new(),
                    });
                    Ok(cid)
                });
                let clone_id = match clone_res {
                    Ok(c) => c,
                    Err(e) => return Some(Err(e)),
                };
                crate::services::jump_clone_names::emit_ship_clone_accepted(ctx, offerer_id, char_id, host_ship_id);
                return Some(Ok(PyRep::keyval([
                    ("jumpCloneID", PyRep::Integer(clone_id)),
                    ("characterID", PyRep::Integer(char_id)),
                    ("locationID", PyRep::Integer(host_ship_id)),
                    ("installed", PyRep::Bool(true)),
                ])));
            }

            // GetShipCloneState
            Some(crate::services::jump_clone_names::get_ship_clone_state(ctx, session, args))
        }

fn handle_dogma_dbuff_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let ship_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or(session.ship_id)
        .unwrap_or(0);
    let now_unix = ctx.now_unix_secs();

    if method == "ApplyBuffsToItems" {
        if !session.has_gm_role() {
            return Some(Err(BridgeRpcError::insufficient_role_with_code(
                "GMRoleRequired",
                eve_machonet::service_roles::ROLE_GM_MASK,
                session.role,
                "ApplyBuffsToItems",
                "ApplyBuffsToItems requires GM/Admin authority",
            )));
        }
        let mut target_ships = Vec::new();
        if let Some(PyRep::List(list) | PyRep::Tuple(list)) = args.first() {
            for el in list {
                if let Some(sid) = el.as_i64() {
                    target_ships.push(sid);
                }
            }
        }
        if target_ships.is_empty() {
            target_ships.push(ship_id);
        }
        let mut buff_pairs: Vec<(u32, f64)> = Vec::new();
        if let Some(PyRep::List(list) | PyRep::Tuple(list)) = args.get(1) {
            for el in list {
                if let PyRep::Tuple(seq) | PyRep::List(seq) = el {
                    if let (Some(did), Some(v)) = (
                        seq.first().and_then(|x| x.as_i64()),
                        seq.get(1).and_then(|x| x.as_f64()),
                    ) {
                        buff_pairs.push((did as u32, v));
                    }
                }
            }
        }
        let rpc = crate::router::RpcArgs::positional(args);
        if buff_pairs.is_empty() {
            let dbuff_id = match rpc.opt_u32(1, "dbuffID") {
                Ok(v) => v.unwrap_or(12),
                Err(e) => return Some(Err(e)),
            };
            let value = match rpc.opt_finite_f64(2, "value") {
                Ok(v) => v.unwrap_or(10.0),
                Err(e) => return Some(Err(e)),
            };
            buff_pairs.push((dbuff_id, value));
        }
        let duration_s = match rpc.opt_positive_f64(2, "durationSeconds") {
            Ok(v) => v.unwrap_or(60.0),
            Err(_) => 60.0,
        };
        let exp = now_unix + (duration_s.round() as u64);
        ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
            for (idx, &(dbuff_id, value)) in buff_pairs.iter().enumerate() {
                for &tsid in &target_ships {
                    dbuffs
                        .entry(tsid)
                        .or_default()
                        .push(ActiveDbuffEntry {
                            dbuff_id,
                            value,
                            expires_at_unix: exp,
                            source_module_id: (idx as i64) + 1,
                        });
                }
            }
        });
        for &tsid in &target_ships {
            ctx.invalidate_and_push_fit(tsid);
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnDbuffUpdated { ship_id: tsid },
            );
        }
    }

    let agg = get_aggregated_ship_dbuffs(ctx, ship_id, now_unix);
    if agg.is_empty() && ship_id > 0 {
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnGodmaFlushLocation {
                location_id: ship_id,
            },
        );
    }
    let entries: Vec<(PyRep, PyRep)> = agg
        .into_iter()
        .map(|(id, (val, exp))| {
            (
                PyRep::Integer(id as i64),
                PyRep::Tuple(vec![
                    PyRep::Real(val),
                    PyRep::Integer(exp.saturating_sub(now_unix) as i64),
                ]),
            )
        })
        .collect();
    Some(Ok(PyRep::keyval([
        ("shipID", PyRep::Integer(ship_id)),
        ("activeCount", PyRep::Integer(entries.len() as i64)),
        ("dbuffs", PyRep::Dict(entries)),
    ])))
}

pub fn load_clone_vat_bay_state(snap: &eve_db::WorldStateSnapshot) -> eve_db::CloneVatBayState {
    snap.cluster_and_runtime.clone_vat_bay_state.clone()
}

pub fn save_clone_vat_bay_state(
    snap: &mut eve_db::WorldStateSnapshot,
    st: &eve_db::CloneVatBayState,
) {
    snap.cluster_and_runtime.clone_vat_bay_state = st.clone();
}

fn collect_clone_vat_bay_fuel_stacks(
    s: &eve_db::WorldStateSnapshot,
    ship_id: i64,
    module_id: i64,
    char_id: i64,
    fuel_type: u32,
    needed: i32,
    now_unix: u64,
) -> Result<Vec<(i64, InventoryFlag, i32)>, BridgeRpcError> {
    let st = load_clone_vat_bay_state(s);
    if st.active_by_ship.get(&ship_id).is_some_and(|&(_, u)| now_unix < u) {
        return Err(BridgeRpcError::new(
            "ModuleAlreadyActive",
            format!("Clone Vat Bay is already active on ship {ship_id}"),
        ));
    }
    let Some(mod_it) = s.items.get(&module_id) else {
        return Err(BridgeRpcError::module_not_found(
            module_id,
            Some(ship_id),
            None,
            false,
            format!("Module {module_id} not found"),
        ));
    };
    if mod_it.location_id != ship_id || mod_it.owner_id != char_id {
        return Err(BridgeRpcError::new(
            "ModuleNotFitted",
            format!("Module {module_id} is no longer fitted to ship {ship_id}"),
        ));
    }
    let mut stacks: Vec<(i64, InventoryFlag, i32)> = s
        .items
        .values()
        .filter(|i| {
            i.location_id == ship_id
                && i.type_id == fuel_type
                && !i.singleton
                && i.quantity > 0
                && !s.is_item_or_ancestor_locked_or_impounded(i.item_id)
                && matches!(i.flag, InventoryFlag::SpecializedFuelBay | InventoryFlag::Cargo)
        })
        .map(|i| (i.item_id, i.flag, i.quantity))
        .collect();
    stacks.sort_by_key(|&(id, flg, _)| (if flg == InventoryFlag::SpecializedFuelBay { 0 } else { 1 }, id));
    let have: i64 = stacks.iter().map(|x| i64::from(x.2)).sum();
    if have < i64::from(needed) {
        return Err(BridgeRpcError::new(
            "NotEnoughFuel",
            format!("Clone Vat Bay requires {needed} x type {fuel_type}, ship holds {have}"),
        ));
    }
    Ok(stacks)
}

// parity: feat:modules.clone-vat-bay-fuel
/// Activates a Clone Vat Bay (`group_id == 815`) on a Titan (`30`) or Rorqual (`883`),
/// consuming Liquid Ozone once from fuel bay/cargo and immobilizing the ship (`feat:modules.clone-vat-bay-fuel`).
pub async fn activate_clone_vat_bay(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
) -> Result<PyRep, BridgeRpcError> {
    let (ship_type_id, mod_type_id) = ctx.db.with_snapshot(|s| {
        (
            s.items.get(&ship_id).map(|i| i.type_id).unwrap_or(0),
            s.items.get(&module_id).map(|i| i.type_id).unwrap_or(0),
        )
    });
    let ship_type = ctx
        .sde
        .types
        .get(&ship_type_id)
        .ok_or_else(|| BridgeRpcError::new("ShipNotFound", "Ship type unknown"))?;
    const GROUP_CAPITAL_INDUSTRIAL_SHIP: u32 = 883;
    if !matches!(
        ship_type.group_id,
        eve_sde::classification::group_ids::TITAN | GROUP_CAPITAL_INDUSTRIAL_SHIP
    ) {
        return Err(BridgeRpcError::new(
            "ShipCannotFitModule",
            "Clone Vat Bay requires a Titan or Rorqual",
        ));
    }
    if crate::services::inventory_fitting::fitting_module_cycles::is_ship_actively_cloaked(
        ctx, sys, ship_id,
    )
    .await
    {
        return Err(BridgeRpcError::new(
            "ShipCloaked",
            "Cannot activate Clone Vat Bay while cloaked",
        ));
    }
    let mod_type = ctx.sde.types.get(&mod_type_id).ok_or_else(|| {
        BridgeRpcError::module_not_found(
            module_id,
            Some(ship_id),
            (mod_type_id > 0).then_some(i64::from(mod_type_id)),
            false,
            "Module type unknown",
        )
    })?;
    let (duration_ms, fuel_qty) = if let Ok(fit) = ctx.get_or_rebuild_ship_fitting(char_id, ship_id) {
        let ev = fit.evaluated_context(&ctx.sde);
        let m = ev.ship_located_items.iter().find(|m| m.item_id == module_id);
        let d = m.map(|m| m.get_attribute(eve_dogma::attr_ids::DURATION, &ctx.sde)).unwrap_or(0.0);
        let q = m.map(|m| m.get_attribute(714, &ctx.sde)).unwrap_or(0.0);
        (
            if d > 0.0 { d } else { mod_type.default_attributes.get(&73).copied().unwrap_or(300_000.0) },
            if q > 0.0 { q } else { mod_type.default_attributes.get(&714).copied().unwrap_or(200.0) },
        )
    } else {
        (
            mod_type.default_attributes.get(&73).copied().unwrap_or(300_000.0),
            mod_type.default_attributes.get(&714).copied().unwrap_or(200.0),
        )
    };
    let fuel_type = mod_type
        .default_attributes
        .get(&713)
        .copied()
        .map(|v| v as u32)
        .filter(|&v| v > 0)
        .unwrap_or(16_273);
    let needed = i32::try_from(fuel_qty.max(1.0).ceil() as u64).unwrap_or(i32::MAX);

    let duration_s = (duration_ms / 1000.0).max(1.0);
    let now_unix = ctx.now_unix();
    let until_unix = now_unix.saturating_add(duration_s.ceil() as u64);

    struct ReservedCloneVatBayDb {
        consumed_items: Vec<(eve_db::InventoryItemRecord, i32)>,
        item_diffs: Vec<(eve_db::InventoryItemRecord, Option<eve_db::InventoryItemRecord>)>,
        prev_active_by_ship: Option<(i64, u64)>,
    }

    let (reserved, fuel_guard) = ctx.db.try_with_mut_snapshot(
        |s| -> Result<
            (
                ReservedCloneVatBayDb,
                crate::services::tactical_modules::ActiveFuelReserveGuard,
            ),
            BridgeRpcError,
        > {
            let stacks = collect_clone_vat_bay_fuel_stacks(
                s, ship_id, module_id, char_id, fuel_type, needed, now_unix,
            )?;
            let mut st = load_clone_vat_bay_state(s);
            let prev_active_by_ship = st.active_by_ship.get(&ship_id).copied();
            let mut consumed_items = Vec::new();
            let mut rem = needed;
            for (iid, _, qty) in stacks {
                if rem <= 0 {
                    break;
                }
                if let Some((pre, take)) = s.reserve_consume_stack_for_rollback(iid, rem.min(qty)) {
                    consumed_items.push((pre, take));
                    rem -= take;
                }
            }
            let item_diffs = consumed_items
                .iter()
                .map(|(pre, _)| (pre.clone(), s.items.get(&pre.item_id).cloned()))
                .collect();
            st.active_by_ship.insert(ship_id, (module_id, until_unix));
            save_clone_vat_bay_state(s, &st);
            let fuel_guard = ctx
                .active_fuel_reserves
                .begin_reserve(consumed_items.iter().map(|(pre, _)| pre.item_id));
            Ok((
                ReservedCloneVatBayDb {
                    consumed_items,
                    item_diffs,
                    prev_active_by_ship,
                },
                fuel_guard,
            ))
        },
    )?;

    if let Err(e) = crate::services::inventory_fitting::fitting_module_cycles::commit_module_cycle_atomic_with_notifications(
        ctx,
        sys,
        char_id,
        ship_id,
        crate::system_actor::ActiveModuleCycle {
            ship_id,
            module_id,
            module_type_id: mod_type.type_id,
            owner_char_id: Some(char_id),
            effect_name: "effects.CloneVatBay".to_string(),
            repeat: 0,
            duration_s,
            immobilize_self: true,
            started_at_unix: now_unix,
            ..Default::default()
        },
        false,
        false,
        true,
        crate::system_actor::ProtectionBreakReason::ModuleActivation,
    )
    .await
    {
        let _ = ctx.db.tx::<(), eve_db::TxError>(
            "rollback_clone_vat_bay_reserve",
            |wtx| {
                let diffs = wtx.snap.rollback_restore_consumed_stacks_if_exposed(
                    &reserved.consumed_items,
                    |pre, _, _| ctx.should_emit_item_on_exact_rollback(Some(&fuel_guard), pre.item_id),
                );
                let mut st = load_clone_vat_bay_state(wtx.snap);
                if st.active_by_ship.get(&ship_id).copied() == Some((module_id, until_unix)) {
                    match reserved.prev_active_by_ship {
                        Some(prev) => {
                            st.active_by_ship.insert(ship_id, prev);
                        }
                        None => {
                            st.active_by_ship.remove(&ship_id);
                        }
                    }
                    save_clone_vat_bay_state(wtx.snap, &st);
                }
                crate::router::delta_projection::push_item_diffs_tx_effects(
                    wtx.snap,
                    wtx.effects,
                    &ctx.sde,
                    char_id,
                    &diffs,
                );
                Ok(())
            },
        );
        drop(fuel_guard);
        if e.contains("CannotActivateCloaked") {
            return Err(BridgeRpcError::with_client_error(
                "ShipCloaked",
                e,
                eve_proto::ClientError::user(eve_proto::UserErrorKey::ShipCloaked),
            ));
        }
        return Err(
            crate::services::inventory_fitting::fitting_module_cycles::map_atomic_cycle_activation_error_for_ship(
                ctx,
                sys,
                char_id,
                ship_id,
                mod_type.type_id,
                None,
                None,
                e,
            )
            .await,
        );
    }

    ctx.emit_reserved_fuel_item_diffs(
        "emit_clone_vat_fuel_diffs",
        char_id,
        &reserved.item_diffs,
        fuel_guard,
    );

    // Mark DB active/online states AFTER actor commit so stale-cycle reconciliation inside
    // `activate_module_cycle_atomic` cannot strip `module_active_states` during reactivation.
    ctx.db.with_mut_snapshot(|s| {
        s.module_online_states.insert(module_id, true);
        crate::services::inventory_fitting::fitting_module_cycles::mark_module_active_in_snap(
            s, module_id,
        );
    });

    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("shipID", PyRep::Integer(ship_id)),
        ("active", PyRep::Bool(true)),
        ("cloneVatBayActive", PyRep::Bool(true)),
        ("fuelTypeID", PyRep::Integer(fuel_type as i64)),
        ("fuelConsumed", PyRep::Integer(needed as i64)),
        ("durationSeconds", PyRep::Real(duration_s)),
        ("activeUntilUnix", PyRep::Integer(until_unix as i64)),
    ]))
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_superweapons_dbuffs_and_clones(
        ctx, session, None, service, method, args, kwargs,
    ))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("superWeaponMgr", "ActivateSinglePointTargetedModule", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("superWeaponMgr", "ActivateSlashModule", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetDbuffStateForClient", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetMappedDbuffsForItem", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dogmaIM", "ApplyBuffsToItems", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetSystemWideEffectsOnShip", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetSystemWideEffectsInfo", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dogmaIM", "RefreshSystemWideEnvironment", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dogmaIM", "ResetSystemWideEffects", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("jumpCloneSvc", "OfferShipCloneInstallation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("jumpCloneSvc", "AcceptShipCloneInstallation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("jumpCloneSvc", "CancelShipCloneInstallation", RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)]
#[path = "fitting_scanners_superweapons_tests.rs"]
mod fitting_scanners_superweapons_tests;

