//! Runtime-layer ship condition checkpointing, staleness checks, and combat HP
//! persistence helpers (`#846`, `#917`, `#919`, `#920`, `#1170`, `#1681`).
//!
//! Operates solely on `eve_db`, `eve_destiny`, `eve_sde`, and `crate::system_actor`
//! (`runtime` layer) so `system_actor/{post_unlock,celestials,celestials_helpers}`
//! hold zero upward `sp6_lifecycle` / `domain` references while `sp6_lifecycle`
//! and `domain::items` re-export these helpers downward.

#![forbid(unsafe_code)]

use crate::system_actor::ConditionCheckpointEntry;
use eve_db::sqlite_store::system_checkpoint::{
    current_unix_secs, ensure_system_checkpoint_schema, upsert_system_checkpoint_in_tx,
    ShipConditionCheckpoint, KIND_SHIP_CONDITION,
};
use eve_db::{PersistedCombatHp, WorldRepository, WorldStateSnapshot};
use eve_destiny::CombatState;
use std::sync::Arc;

/// Returns `true` if `ship_id` has left space (docked/stored) or moved to a different solar system
/// or space-entry epoch, meaning an in-space tick/damage flush from `expected_system` must not
/// overwrite its persisted condition (`#846`, `#917` T-1/T-2, `#919` E-4).
pub fn is_ship_stale_for_in_space_write_in_snap(
    snap: &WorldStateSnapshot,
    ship_id: i64,
    expected_system: Option<u32>,
    expected_epoch: Option<u64>,
) -> bool {
    if ship_id <= 0 {
        return false;
    }
    if let Some(meta) = snap.sp6_lifecycle.ship_combat_hp.get(&(-ship_id)) {
        // Negative `armor_hp` sentinel indicates the ship has docked/stored and left space.
        if meta.armor_hp < 0.0 {
            return true;
        }
        if let Some(exp_sys) = expected_system {
            if meta.armor_hp > 0.0 && (meta.armor_hp.round() as u32) != exp_sys {
                return true;
            }
        }
        if let Some(exp_epoch) = expected_epoch {
            if (meta.hull_hp.max(0.0).round() as u64) != exp_epoch {
                return true;
            }
        }
    } else if let Some(exp_epoch) = expected_epoch {
        if exp_epoch != 0 {
            return true;
        }
    }
    if let Some(exp_sys) = expected_system {
        if let Some(it) = snap.items.get(&ship_id) {
            if it.location_id >= eve_sde::classification::STATION_ID_MIN {
                return true;
            }
            if (i64::from(eve_sde::classification::SOLAR_SYSTEM_ID_MIN)
                ..eve_sde::classification::STATION_ID_MIN)
                .contains(&it.location_id)
                && it.location_id != i64::from(exp_sys)
            {
                return true;
            }
            if let Some(c) = snap.characters.get(&it.owner_id) {
                if c.active_ship_id == ship_id
                    && (c.station_id.is_some()
                        || c.structure_id.is_some()
                        || c.solar_system_id != exp_sys)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns the current `space_entry_epoch` recorded for `ship_id` in `snap` (`0` if never recorded).
#[inline]
pub fn current_ship_space_entry_epoch_in_snap(snap: &WorldStateSnapshot, ship_id: i64) -> u64 {
    if ship_id <= 0 {
        return 0;
    }
    snap.sp6_lifecycle
        .ship_combat_hp
        .get(&(-ship_id))
        .map(|m| m.hull_hp.max(0.0).round() as u64)
        .unwrap_or(0)
}

/// Returns the current `space_entry_epoch` recorded for `ship_id` in `db` (`0` if never recorded).
#[inline]
pub fn current_ship_space_entry_epoch(db: &Arc<WorldRepository>, ship_id: i64) -> u64 {
    if ship_id <= 0 {
        return 0;
    }
    db.with_snapshot(|snap| current_ship_space_entry_epoch_in_snap(snap, ship_id))
}

/// Synchronizes armor and hull damage dynamic attributes on persisted ship items so inventory/fitting
/// views remain consistent with `ship_combat_hp`.
pub(crate) fn sync_ship_item_damage_attrs_in_snap(
    snap: &mut WorldStateSnapshot,
    ship_id: i64,
    armor_dmg: f64,
    hull_dmg: f64,
) {
    // Only update persisted items (never synthesize or modify transient stubs here).
    if !snap.items.contains_key(&ship_id) {
        return;
    }
    if let Some(it) = snap.get_any_item_mut(ship_id) {
        let mut touched = false;
        if armor_dmg > 1e-6 {
            if it
                .dynamic_attributes
                .get(&eve_sde::attr_ids::ARMOR_DAMAGE)
                .copied()
                .is_none_or(|v| (v - armor_dmg).abs() > 1e-6)
            {
                it.dynamic_attributes
                    .insert(eve_sde::attr_ids::ARMOR_DAMAGE, armor_dmg);
                touched = true;
            }
        } else if it
            .dynamic_attributes
            .remove(&eve_sde::attr_ids::ARMOR_DAMAGE)
            .is_some()
        {
            touched = true;
        }
        if hull_dmg > 1e-6 {
            if it
                .dynamic_attributes
                .get(&eve_sde::attr_ids::DAMAGE)
                .copied()
                .is_none_or(|v| (v - hull_dmg).abs() > 1e-6)
            {
                it.dynamic_attributes
                    .insert(eve_sde::attr_ids::DAMAGE, hull_dmg);
                touched = true;
            }
        } else if it
            .dynamic_attributes
            .remove(&eve_sde::attr_ids::DAMAGE)
            .is_some()
        {
            touched = true;
        }
        if touched {
            it.version += 1;
        }
    }
}

/// Dirty-only snapshot diff tuple produced by [`prepare_condition_checkpoint_updates_in_snap`].
pub(crate) type CheckpointRowUpdate = (
    i64,
    u64,
    Option<(PersistedCombatHp, Option<PersistedCombatHp>, bool, f64, f64)>,
    Option<[f64; 3]>,
);

/// Computes encoded combat HP + capacitor metadata diff against `snap.sp6_lifecycle.ship_combat_hp`
/// and item `DAMAGE`/`ARMOR_DAMAGE` attributes.
fn compute_ship_hp_diff_in_snap(
    snap: &WorldStateSnapshot,
    bid: i64,
    cs: &CombatState,
) -> Option<(PersistedCombatHp, Option<PersistedCombatHp>, bool, f64, f64)> {
    let new_hp = PersistedCombatHp {
        shield_hp: cs.shield_hp.max(0.0),
        armor_hp: cs.armor_hp.max(0.0),
        hull_hp: cs.structure_hp.max(0.0),
    };
    // Capacitor deficits are encoded on the negative `-bid` metadata entry (`cap + 1.0`) to preserve
    // `0.0` as the sentinel for full capacitor while leaving `armor_hp` (system) and `hull_hp` (epoch) intact.
    let cap_encoded = if bid > 0
        && cs.max_capacitor > 0.0
        && (cs.max_capacitor - cs.capacitor.max(0.0)) > 1e-6
    {
        cs.capacitor.clamp(0.0, cs.max_capacitor) + 1.0
    } else {
        0.0
    };
    let existing_meta = (bid > 0)
        .then(|| snap.sp6_lifecycle.ship_combat_hp.get(&(-bid)).copied())
        .flatten();
    let prev_sys = existing_meta.map(|m| m.armor_hp).unwrap_or(0.0);
    let prev_epoch = existing_meta.map(|m| m.hull_hp).unwrap_or(0.0);
    let want_meta = if bid > 0 && (cap_encoded > 0.0 || prev_sys != 0.0 || prev_epoch != 0.0) {
        Some(PersistedCombatHp {
            shield_hp: cap_encoded,
            armor_hp: prev_sys,
            hull_hp: prev_epoch,
        })
    } else {
        None
    };
    let meta_changed = match (existing_meta, want_meta) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            (a.shield_hp - b.shield_hp).abs() > 1e-6
                || a.armor_hp != b.armor_hp
                || a.hull_hp != b.hull_hp
        }
        _ => true,
    };
    let armor_dmg = if cs.max_armor_hp > 0.0 {
        (cs.max_armor_hp - cs.armor_hp).clamp(0.0, cs.max_armor_hp)
    } else {
        0.0
    };
    let hull_dmg = if cs.max_structure_hp > 0.0 {
        (cs.max_structure_hp - cs.structure_hp).clamp(0.0, cs.max_structure_hp)
    } else {
        0.0
    };
    let hp_changed = snap.sp6_lifecycle.ship_combat_hp.get(&bid) != Some(&new_hp);
    let item_changed = snap.items.get(&bid).is_some_and(|it| {
        let cur_a = it
            .dynamic_attributes
            .get(&eve_sde::attr_ids::ARMOR_DAMAGE)
            .copied();
        let cur_h = it
            .dynamic_attributes
            .get(&eve_sde::attr_ids::DAMAGE)
            .copied();
        let want_a = (armor_dmg > 1e-6).then_some(armor_dmg);
        let want_h = (hull_dmg > 1e-6).then_some(hull_dmg);
        let diff = |x: Option<f64>, y: Option<f64>| match (x, y) {
            (None, None) => false,
            (Some(a), Some(b)) => (a - b).abs() > 1e-6,
            _ => true,
        };
        diff(cur_a, want_a) || diff(cur_h, want_h)
    });
    if hp_changed || meta_changed || item_changed {
        Some((new_hp, want_meta, meta_changed, armor_dmg, hull_dmg))
    } else {
        None
    }
}

/// Filters `entries` against `snap` (`T-2` staleness and `T-5` dirty checks) and builds
/// [`CheckpointRowUpdate`] mutations for [`apply_condition_checkpoint_updates_in_snap`].
pub(crate) fn prepare_condition_checkpoint_updates_in_snap(
    snap: &WorldStateSnapshot,
    solar_system_id: u32,
    entries: &[ConditionCheckpointEntry],
) -> (Vec<ConditionCheckpointEntry>, Vec<CheckpointRowUpdate>) {
    let mut valid = Vec::new();
    let mut updates = Vec::new();
    for entry in entries {
        let bid = entry.ball_id;
        let has_item = snap.items.contains_key(&bid);
        let has_struct = snap.structures.contains_key(&bid);
        if !has_item && !has_struct {
            continue;
        }
        if is_ship_stale_for_in_space_write_in_snap(
            snap,
            bid,
            Some(solar_system_id),
            Some(entry.space_entry_epoch),
        ) {
            continue;
        }
        valid.push(entry.clone());

        let hp_update = entry
            .combat_state
            .as_ref()
            .and_then(|cs| compute_ship_hp_diff_in_snap(snap, bid, cs));

        let pos_update = if has_item {
            let cur_pos = snap.item_positions.get(&bid).copied();
            let changed = cur_pos.is_none_or(|p| {
                (p[0] - entry.position[0]).abs() > 1e-3
                    || (p[1] - entry.position[1]).abs() > 1e-3
                    || (p[2] - entry.position[2]).abs() > 1e-3
            });
            changed.then_some(entry.position)
        } else {
            None
        };

        if hp_update.is_some() || pos_update.is_some() {
            updates.push((bid, entry.space_entry_epoch, hp_update, pos_update));
        }
    }
    (valid, updates)
}

/// Applies prepared [`CheckpointRowUpdate`] entries inside a snapshot write transaction,
/// re-verifying system + epoch staleness (`T-2`) under the write lock.
pub(crate) fn apply_condition_checkpoint_updates_in_snap(
    snap: &mut WorldStateSnapshot,
    solar_system_id: u32,
    to_update: Vec<CheckpointRowUpdate>,
) -> usize {
    let mut written = 0usize;
    for (bid, epoch, hp_opt, pos_opt) in to_update {
        if is_ship_stale_for_in_space_write_in_snap(
            snap,
            bid,
            Some(solar_system_id),
            Some(epoch),
        ) {
            continue;
        }
        if let Some((hp, want_meta, meta_changed, armor_dmg, hull_dmg)) = hp_opt {
            snap.sp6_lifecycle.ship_combat_hp.insert(bid, hp);
            if bid > 0 && meta_changed {
                if let Some(m) = want_meta {
                    snap.sp6_lifecycle.ship_combat_hp.insert(-bid, m);
                } else {
                    snap.sp6_lifecycle.ship_combat_hp.remove(&(-bid));
                }
            }
            sync_ship_item_damage_attrs_in_snap(snap, bid, armor_dmg, hull_dmg);
        }
        if let Some(pos) = pos_opt {
            if snap.items.contains_key(&bid) {
                snap.item_positions.insert(bid, pos);
            }
        }
        written += 1;
    }
    written
}

/// Applies a dirty-only condition checkpoint from [`crate::system_actor::StepOutput`] (`RFC-1 E-4`, `T-2`, `T-5`, `#919`).
pub fn apply_condition_checkpoint_for_system_in_db(
    db: &Arc<WorldRepository>,
    solar_system_id: u32,
    entries: &[ConditionCheckpointEntry],
) -> usize {
    if entries.is_empty() {
        return 0;
    }

    let (valid_entries, to_update) = db.with_snapshot(|snap| {
        prepare_condition_checkpoint_updates_in_snap(snap, solar_system_id, entries)
    });

    let mut written = 0usize;
    if !to_update.is_empty() {
        let _ = db.try_with_mut_snapshot(|snap| -> Result<(), String> {
            written = apply_condition_checkpoint_updates_in_snap(snap, solar_system_id, to_update);
            Ok(())
        });
    }
    let sqlite_written = if !valid_entries.is_empty() {
        persist_system_condition_checkpoints_sqlite(db, solar_system_id, &valid_entries)
    } else {
        0
    };
    written.max(sqlite_written)
}

/// Persists per-ship/structure `ship_condition` checkpoints into SQLite
/// `system_checkpoint(solar_system_id, "ship_condition", ball_id, value)` (`#920`).
pub fn persist_system_condition_checkpoints_sqlite(
    db: &Arc<WorldRepository>,
    solar_system_id: u32,
    entries: &[ConditionCheckpointEntry],
) -> usize {
    if entries.is_empty() {
        return 0;
    }

    let payloads: Vec<(String, ShipConditionCheckpoint)> = entries
        .iter()
        .filter(|e| e.position.iter().all(|v| v.is_finite()))
        .filter_map(|e| {
            let cs = e.combat_state.as_ref();
            if let Some(c) = cs {
                if !c.shield_hp.is_finite()
                    || !c.armor_hp.is_finite()
                    || !c.structure_hp.is_finite()
                    || !c.capacitor.is_finite()
                {
                    return None;
                }
            }
            Some((
                e.ball_id.to_string(),
                ShipConditionCheckpoint {
                    ball_id: e.ball_id,
                    space_entry_epoch: e.space_entry_epoch,
                    position: e.position,
                    shield_hp: cs.map(|c| c.shield_hp.max(0.0)),
                    armor_hp: cs.map(|c| c.armor_hp.max(0.0)),
                    structure_hp: cs.map(|c| c.structure_hp.max(0.0)),
                    capacitor: cs.map(|c| c.capacitor.max(0.0)),
                },
            ))
        })
        .collect();
    if payloads.is_empty() {
        return 0;
    }

    let now_unix = current_unix_secs();
    let count = payloads.len();
    let res = db.with_sqlite_conn_if_unlocked(|conn| -> Result<(), String> {
        ensure_system_checkpoint_schema(conn)?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin ship_condition checkpoint tx: {e}"))?;
        for (key, payload) in &payloads {
            upsert_system_checkpoint_in_tx(
                &tx,
                solar_system_id,
                KIND_SHIP_CONDITION,
                key,
                payload,
                now_unix,
            )?;
        }
        tx.commit()
            .map_err(|e| format!("commit ship_condition checkpoint tx: {e}"))
    });
    if matches!(res, Some(Ok(()))) {
        count
    } else {
        0
    }
}

struct PreparedShipCombatHpWrite {
    ball_id: i64,
    hp: PersistedCombatHp,
    want_meta: Option<PersistedCombatHp>,
    meta_changed: bool,
    armor_dmg: f64,
    hull_dmg: f64,
}

fn prepare_ship_combat_hp_write_in_snap(
    snap: &WorldStateSnapshot,
    bid: i64,
    cs: &CombatState,
    expected_system: Option<u32>,
    require_persisted_entity: bool,
) -> Option<PreparedShipCombatHpWrite> {
    if require_persisted_entity
        && !snap.items.contains_key(&bid)
        && !snap.structures.contains_key(&bid)
    {
        return None;
    }
    if is_ship_stale_for_in_space_write_in_snap(snap, bid, expected_system, None) {
        return None;
    }
    compute_ship_hp_diff_in_snap(snap, bid, cs).map(
        |(hp, want_meta, meta_changed, armor_dmg, hull_dmg)| PreparedShipCombatHpWrite {
            ball_id: bid,
            hp,
            want_meta,
            meta_changed,
            armor_dmg,
            hull_dmg,
        },
    )
}

fn apply_prepared_ship_combat_hp_write_in_snap(
    snap: &mut WorldStateSnapshot,
    write: PreparedShipCombatHpWrite,
    expected_system: Option<u32>,
) {
    if is_ship_stale_for_in_space_write_in_snap(snap, write.ball_id, expected_system, None) {
        return;
    }
    snap.sp6_lifecycle
        .ship_combat_hp
        .insert(write.ball_id, write.hp);
    if write.ball_id > 0 && write.meta_changed {
        if let Some(m) = write.want_meta {
            snap.sp6_lifecycle.ship_combat_hp.insert(-write.ball_id, m);
        } else {
            snap.sp6_lifecycle
                .ship_combat_hp
                .remove(&(-write.ball_id));
        }
    }
    sync_ship_item_damage_attrs_in_snap(snap, write.ball_id, write.armor_dmg, write.hull_dmg);
}

/// Returns `true` when persisting `cs` for `bid` would modify `snap` (`#1170`).
pub(crate) fn has_ship_combat_hp_change_in_snap(
    snap: &WorldStateSnapshot,
    bid: i64,
    cs: &CombatState,
    expected_system: Option<u32>,
    require_persisted_entity: bool,
) -> bool {
    prepare_ship_combat_hp_write_in_snap(snap, bid, cs, expected_system, require_persisted_entity)
        .is_some()
}

/// Applies a single `CombatState` HP/capacitor update inside an active `WorldRepository::tx` (`#1170`).
pub(crate) fn apply_ship_combat_hp_update_in_snap(
    snap: &mut WorldStateSnapshot,
    bid: i64,
    cs: &CombatState,
    expected_system: Option<u32>,
    require_persisted_entity: bool,
) {
    if let Some(write) = prepare_ship_combat_hp_write_in_snap(
        snap,
        bid,
        cs,
        expected_system,
        require_persisted_entity,
    ) {
        apply_prepared_ship_combat_hp_write_in_snap(snap, write, expected_system);
    }
}

/// Persists a ship ball's shield/armor/hull HP into `snap.sp6_lifecycle.ship_combat_hp` so damage
/// taken while disconnected or before a server restart is preserved upon reconnect.
pub fn persist_ship_combat_hp_in_db(db: &Arc<WorldRepository>, ball_id: i64, cs: &CombatState) {
    persist_ship_combat_hp_batch_in_db(db, [(ball_id, cs)]);
}

/// Persists multiple ship combat HPs into `snap.sp6_lifecycle.ship_combat_hp` AND mirrors hull/armor
/// deficits into `snap.items[ship_id].dynamic_attributes[DAMAGE | ARMOR_DAMAGE]` in a single mutation,
/// keeping all three ship HP representations synchronized (`#585`), and skipping snapshot write if unchanged.
pub fn persist_ship_combat_hp_batch_in_db<'a, I>(db: &Arc<WorldRepository>, updates: I)
where
    I: IntoIterator<Item = (i64, &'a CombatState)>,
{
    persist_ship_combat_hp_batch_inner(db, updates, false);
}

/// Persists combat HPs only for balls backed by persisted `snap.items` or `snap.structures`,
/// preventing ephemeral NPC combat HP updates from triggering per-tick SQLite WAL writes.
pub fn persist_existing_ship_combat_hp_batch_in_db<'a, I>(db: &Arc<WorldRepository>, updates: I)
where
    I: IntoIterator<Item = (i64, &'a CombatState)>,
{
    persist_ship_combat_hp_batch_inner(db, updates, true);
}

/// Persists combat HPs and capacitor for balls in `solar_system_id` backed by persisted entities,
/// refusing to overwrite ships that have already docked or jumped out of `solar_system_id` (`#846`, `#917` T-2).
pub fn persist_existing_ship_combat_hp_for_system_in_db<'a, I>(
    db: &Arc<WorldRepository>,
    solar_system_id: u32,
    updates: I,
) where
    I: IntoIterator<Item = (i64, &'a CombatState)>,
{
    persist_ship_combat_hp_batch_inner_for_system(db, Some(solar_system_id), updates, true);
}

pub(crate) fn persist_ship_combat_hp_batch_inner<'a, I>(
    db: &Arc<WorldRepository>,
    updates: I,
    require_persisted_entity: bool,
) where
    I: IntoIterator<Item = (i64, &'a CombatState)>,
{
    persist_ship_combat_hp_batch_inner_for_system(db, None, updates, require_persisted_entity);
}

fn persist_ship_combat_hp_batch_inner_for_system<'a, I>(
    db: &Arc<WorldRepository>,
    expected_system: Option<u32>,
    updates: I,
    require_persisted_entity: bool,
) where
    I: IntoIterator<Item = (i64, &'a CombatState)>,
{
    let to_update: Vec<PreparedShipCombatHpWrite> = db.with_snapshot(|snap| {
        updates
            .into_iter()
            .filter_map(|(bid, cs)| {
                prepare_ship_combat_hp_write_in_snap(
                    snap,
                    bid,
                    cs,
                    expected_system,
                    require_persisted_entity,
                )
            })
            .collect()
    });
    if to_update.is_empty() {
        return;
    }
    let _ = db.try_with_mut_snapshot(|snap| -> Result<(), String> {
        for write in to_update {
            apply_prepared_ship_combat_hp_write_in_snap(snap, write, expected_system);
        }
        Ok(())
    });
}
