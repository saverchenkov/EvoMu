//! Throwaway Step B spike shims for pure helpers that production `eve-server` code
//! currently imports from `crate::esi::*` (`#1679` Step B.2).
//!
//! Listed in `SPIKE_REPORT.md` with the real move-down / port-trait remedies.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_sde::{SdeRegistry, TypeId};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, RwLock};

pub fn format_iso8601_utc(unix_secs: u64) -> String {
    let (year, month, day, hour, min, sec) = civil_from_unix(unix_secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

pub fn civil_from_unix(unix_secs: u64) -> (i32, u32, u32, u32, u32, u32) {
    let secs_of_day = (unix_secs % 86_400) as u32;
    let hour = secs_of_day / 3_600;
    let min = (secs_of_day % 3_600) / 60;
    let sec = secs_of_day % 60;

    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m, d, hour, min, sec)
}

const SOV_STRUCTURE_GROUP_NAMES: [&str; 2] = ["Sovereignty Hub", "Territorial Claim Unit"];

pub fn sov_structure_type_ids(sde: &SdeRegistry) -> BTreeSet<TypeId> {
    let groups: BTreeSet<u32> = sde
        .groups
        .values()
        .filter(|g| SOV_STRUCTURE_GROUP_NAMES.contains(&g.name.as_str()))
        .map(|g| g.group_id)
        .collect();
    sde.types
        .values()
        .filter(|t| t.published && groups.contains(&t.group_id))
        .map(|t| t.type_id)
        .collect()
}

const INDUSTRY_COST_INDEX_WINDOW_SECS: u64 = 28 * 86_400;
pub const BASELINE_SYSTEM_COST_INDEX: f64 = 0.01;
const ESI_INDUSTRY_ACTIVITIES: [&str; 6] = [
    "manufacturing",
    "researching_time_efficiency",
    "researching_material_efficiency",
    "copying",
    "invention",
    "reaction",
];

pub fn compute_industry_system_cost_indices(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    now_unix: u64,
) -> Vec<Value> {
    let cutoff = now_unix.saturating_sub(INDUSTRY_COST_INDEX_WINDOW_SECS);
    let mut sys_work: BTreeMap<u32, BTreeMap<&'static str, u64>> = BTreeMap::new();
    let mut total_activity_work: BTreeMap<&'static str, u64> = BTreeMap::new();
    for j in snap.industry_jobs.values() {
        if j.status.eq_ignore_ascii_case("Cancelled")
            || j.status.eq_ignore_ascii_case("Reverted")
        {
            continue;
        }
        if j.start_unix > 0 && j.start_unix < cutoff {
            continue;
        }
        let Some(sid) = sde
            .stations
            .get(&j.facility_id)
            .map(|st| st.solar_system_id)
            .or_else(|| snap.structures.get(&j.facility_id).map(|s| s.solar_system_id))
        else {
            continue;
        };
        let activity = match j.activity_id {
            1 => "manufacturing",
            3 => "researching_time_efficiency",
            4 => "researching_material_efficiency",
            5 => "copying",
            8 => "invention",
            9 | 11 => "reaction",
            _ => continue,
        };
        let work = j.duration_seconds;
        if work == 0 {
            continue;
        }
        *sys_work.entry(sid).or_default().entry(activity).or_insert(0) += work;
        *total_activity_work.entry(activity).or_insert(0) += work;
    }

    let all_sids: BTreeSet<u32> = sde
        .solar_systems
        .keys()
        .copied()
        .chain(sys_work.keys().copied())
        .collect();

    all_sids
        .into_iter()
        .map(|sid| {
            let acts = sys_work.get(&sid);
            let cost_indices: Vec<Value> = ESI_INDUSTRY_ACTIVITIES
                .iter()
                .map(|&activity| {
                    let total = total_activity_work.get(activity).copied().unwrap_or(0);
                    let work = acts.and_then(|m| m.get(activity).copied()).unwrap_or(0);
                    let cost_index = if total > 0 && work > 0 {
                        ((work as f64) / (total as f64)).sqrt().clamp(0.001, 0.50)
                    } else {
                        BASELINE_SYSTEM_COST_INDEX
                    };
                    json!({
                        "activity": activity,
                        "cost_index": cost_index,
                    })
                })
                .collect();
            json!({
                "solar_system_id": sid as i64,
                "cost_indices": cost_indices,
            })
        })
        .collect()
}

pub type JumpAdjacencyMap = HashMap<u32, Vec<u32>>;
struct CachedJumpAdjacency(Arc<JumpAdjacencyMap>);

pub fn cached_base_jump_adjacency(ctx: &ServerContext) -> Arc<JumpAdjacencyMap> {
    ctx.sde
        .get_or_init_derived::<CachedJumpAdjacency>(|| {
            let mut adj: JumpAdjacencyMap = HashMap::new();
            for j in ctx.sde.jumps.values() {
                adj.entry(j.from_solar_system_id)
                    .or_default()
                    .push(j.to_solar_system_id);
            }
            for neighbors in adj.values_mut() {
                neighbors.sort_unstable();
                neighbors.dedup();
            }
            CachedJumpAdjacency(Arc::new(adj))
        })
        .0
        .clone()
}

pub type EsiHttpDelegateFn = Arc<
    dyn Fn(Arc<ServerContext>, &str, &str, &HashMap<String, String>, &[u8]) -> crate::sso::HttpResponse
        + Send
        + Sync,
>;

#[derive(Default)]
pub struct EsiHttpDelegateSlot {
    inner: RwLock<Option<EsiHttpDelegateFn>>,
}

impl std::fmt::Debug for EsiHttpDelegateSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EsiHttpDelegateSlot").finish_non_exhaustive()
    }
}

impl EsiHttpDelegateSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, handler: EsiHttpDelegateFn) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Some(handler);
    }

    pub fn get(&self) -> Option<EsiHttpDelegateFn> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}
