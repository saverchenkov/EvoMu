//! Test-only façade over active scanner and moon probe runtime state (`#1541`).
//!
//! Compiled under `#[cfg(any(test, feature = "testkit"))]` so both unit tests (`--lib`) and
//! integration tests (`--test it`) seed, mutate, and inspect active probes without accessing
//! internal actor or Cold-system storage directly or waking Cold systems.

#![forbid(unsafe_code)]

use crate::router::{ActiveMoonSurveyProbe, ActiveScannerProbe, ServerContext};
use std::collections::HashMap;

/// Inserts or replaces an [`ActiveScannerProbe`] entry keyed by `probe.probe_id`.
pub fn seed_probe(ctx: &ServerContext, probe: ActiveScannerProbe) {
    let sys_id = probe.solar_system_id;
    ctx.systems.mutate_scanner_probes_for_system_sync(sys_id, move |map| {
        map.insert(probe.probe_id, probe);
    });
}

/// Inserts or replaces a batch of [`ActiveScannerProbe`] entries keyed by each entry's `probe_id`.
pub fn seed_probes(ctx: &ServerContext, probes: impl IntoIterator<Item = ActiveScannerProbe>) {
    let mut by_sys: HashMap<u32, Vec<ActiveScannerProbe>> = HashMap::new();
    for probe in probes {
        by_sys.entry(probe.solar_system_id).or_default().push(probe);
    }
    for (sys_id, batch) in by_sys {
        ctx.systems.mutate_scanner_probes_for_system_sync(sys_id, move |map| {
            for probe in batch {
                map.insert(probe.probe_id, probe);
            }
        });
    }
}

/// Removes all active scanner probe entries across live actors and Cold systems.
pub fn clear_probes(ctx: &ServerContext) {
    ctx.systems.clear_all_scanner_probes_sync();
}

/// Removes and returns the [`ActiveScannerProbe`] for `probe_id`, if present.
pub fn remove_probe(ctx: &ServerContext, probe_id: i64) -> Option<ActiveScannerProbe> {
    let sys_id = ctx.systems.get_scanner_probe(probe_id)?.solar_system_id;
    ctx.systems
        .mutate_scanner_probes_for_system_sync(sys_id, move |map| map.remove(&probe_id))
}

/// Returns the total count of active scanner probes currently tracked across live and Cold systems.
pub fn probe_count(ctx: &ServerContext) -> usize {
    ctx.systems.snapshot_all_scanner_probes().len()
}

/// Returns `true` if `probe_id` is currently present in any live actor or Cold system.
pub fn contains_probe(ctx: &ServerContext, probe_id: i64) -> bool {
    ctx.systems.get_scanner_probe(probe_id).is_some()
}

/// Returns a cloned [`ActiveScannerProbe`] snapshot for `probe_id`, if present.
pub fn get_probe(ctx: &ServerContext, probe_id: i64) -> Option<ActiveScannerProbe> {
    ctx.systems.get_scanner_probe(probe_id)
}

/// Returns a cloned snapshot of all tracked active scanner probes across live and Cold systems.
pub fn probes_snapshot(ctx: &ServerContext) -> HashMap<i64, ActiveScannerProbe> {
    ctx.systems.snapshot_all_scanner_probes()
}

/// Returns the sorted IDs of all tracked active scanner probes.
pub fn probe_ids(ctx: &ServerContext) -> Vec<i64> {
    let mut ids: Vec<i64> = ctx
        .systems
        .snapshot_all_scanner_probes()
        .into_keys()
        .collect();
    ids.sort_unstable();
    ids
}

/// Mutates an existing [`ActiveScannerProbe`] in place if present, returning `true` if found.
pub fn mutate_probe(
    ctx: &ServerContext,
    probe_id: i64,
    f: impl FnOnce(&mut ActiveScannerProbe),
) -> bool {
    let Some(mut probe) = ctx.systems.get_scanner_probe(probe_id) else {
        return false;
    };
    let old_sys_id = probe.solar_system_id;
    f(&mut probe);
    let new_sys_id = probe.solar_system_id;
    if old_sys_id == new_sys_id {
        ctx.systems.mutate_scanner_probes_for_system_sync(old_sys_id, move |map| {
            if let Some(slot) = map.get_mut(&probe_id) {
                *slot = probe;
                true
            } else {
                false
            }
        })
    } else {
        let removed = ctx
            .systems
            .mutate_scanner_probes_for_system_sync(old_sys_id, move |map| {
                map.remove(&probe_id).is_some()
            });
        if removed {
            ctx.systems.mutate_scanner_probes_for_system_sync(new_sys_id, move |map| {
                map.insert(probe_id, probe);
            });
        }
        removed
    }
}

/// Appends an [`ActiveMoonSurveyProbe`] to its live actor or Cold system without waking Cold systems.
pub fn seed_moon_probe(ctx: &ServerContext, probe: ActiveMoonSurveyProbe) {
    ctx.systems.push_moon_probe_for_system_sync(probe);
}

/// Clears all tracked moon survey probes across live actors and Cold systems.
pub fn clear_moon_probes(ctx: &ServerContext) {
    ctx.systems.replace_all_moon_probes_sync(Vec::new());
}

/// Returns a cloned snapshot of all tracked moon survey probes across live and Cold systems.
pub fn moon_probes_snapshot(ctx: &ServerContext) -> Vec<ActiveMoonSurveyProbe> {
    ctx.systems.snapshot_all_moon_probes()
}
