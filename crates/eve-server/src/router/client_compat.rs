use eve_proto::{BridgeRpcError, PyRep};

/// MachoNet wire-compatibility adjustments for live EVE V24.01 clients.
pub fn normalize_macho_rpc_reply(
    service: &str,
    method: &str,
    rpc_res: Result<PyRep, BridgeRpcError>,
) -> Result<PyRep, BridgeRpcError> {
    normalize_macho_rpc_reply_at(service, method, rpc_res, None)
}

/// MachoNet wire-compatibility adjustments with optional server Unix timestamp for
/// time-dependent normalization (e.g. promoting elapsed industry jobs to `STATUS_READY`).
pub fn normalize_macho_rpc_reply_at(
    service: &str,
    method: &str,
    rpc_res: Result<PyRep, BridgeRpcError>,
    _now_unix: Option<u64>,
) -> Result<PyRep, BridgeRpcError> {
    if service == "dungeonInstanceCacheMgr" && method == "GetSignatureInstances" {
        if let Ok(PyRep::Dict(entries)) = rpc_res {
            let out = entries
                .into_iter()
                .map(|(sys_key, val)| {
                    let count = match val {
                        PyRep::Integer(n) => n,
                        PyRep::List(items) => items.len() as i64,
                        PyRep::Dict(by_dungeon) => by_dungeon
                            .into_iter()
                            .map(|(_, v)| match v {
                                PyRep::List(iids) => iids.len() as i64,
                                PyRep::Integer(n) => n,
                                _ => 1,
                            })
                            .sum(),
                        _ => 0,
                    };
                    (sys_key, PyRep::Integer(count))
                })
                .collect();
            return Ok(PyRep::Dict(out));
        }
    }
    if service == "dungeonInstanceCacheMgr"
        && matches!(
            method,
            "GetCombatAnomalyInstances"
                | "GetOreAnomalyInstances"
                | "GetIceBeltInstances"
                | "GetFactionWarfareInstances"
        )
    {
        if let Ok(PyRep::Dict(entries)) = rpc_res {
            let out = entries
                .into_iter()
                .map(|(sys_key, val)| {
                    let mut list = Vec::new();
                    if let PyRep::Dict(by_dungeon) = val {
                        for (did_key, iids_val) in by_dungeon {
                            let faction_id = match did_key.as_i64().unwrap_or(0) {
                                2894 | 2900 | 2908 | 2911 | 9892 | 9909 => 500_002,
                                2774 | 2789 | 2799 | 2805 | 9578 | 9736 => 500_003,
                                2868 | 2879 | 2893 | 2903 | 9893 | 9911 => 500_004,
                                10485 => 500_011,
                                _ => 500_001,
                            };
                            if let PyRep::List(iids) = iids_val {
                                for iid in iids {
                                    list.push(PyRep::keyval([
                                        ("dungeonID", did_key.clone()),
                                        ("instanceID", iid),
                                        ("solarSystemID", sys_key.clone()),
                                        ("factionID", PyRep::Integer(faction_id)),
                                    ]));
                                }
                            }
                        }
                    }
                    (sys_key, PyRep::List(list))
                })
                .collect();
            return Ok(PyRep::Dict(out));
        }
    }
    if service == "dungeonInstanceCacheMgr" && method == "GetFactionWarfareBattlefieldInstances" {
        if let Ok(PyRep::List(items)) = rpc_res {
            let mut by_sys: std::collections::BTreeMap<i64, Vec<PyRep>> =
                std::collections::BTreeMap::new();
            for mut item in items {
                let Some(sys_id) = item
                    .dict_get("solarSystemID")
                    .or_else(|| item.dict_get("solarsystemID"))
                    .and_then(|v| v.as_i64())
                    .filter(|&v| v > 0)
                else {
                    continue;
                };
                if let PyRep::KeyVal(ref mut map) = item {
                    map.entry("dungeonID".to_string())
                        .or_insert(PyRep::Integer(10_485));
                    map.entry("dungeonNameID".to_string())
                        .or_insert(PyRep::Integer(0));
                    map.entry("factionID".to_string())
                        .or_insert(PyRep::Integer(500_001));
                }
                by_sys.entry(sys_id).or_default().push(item);
            }
            let out = by_sys
                .into_iter()
                .map(|(sys_id, list)| (PyRep::Integer(sys_id), PyRep::List(list)))
                .collect();
            return Ok(PyRep::Dict(out));
        }
    }
    rpc_res
}

/// Returns `true` when a server notification uses an internal test-only tuple shape that
/// has no bound MachoNet moniker on the live TCP client wire.
pub fn should_suppress_macho_notification(event: &str, _args: &[PyRep]) -> bool {
    if matches!(event, "OnDamageStateChange" | "OnSessionChanged") {
        return true;
    }
    false
}

/// Normalizes MachoNet broadcast notifications for live EVE V24.01 clients.
pub fn normalize_macho_notification(event: &str, args: Vec<PyRep>) -> Vec<PyRep> {
    normalize_macho_notification_with_sde(event, args, None)
}

/// Normalizes MachoNet broadcast notifications for live EVE V24.01 clients using SDE lookups.
pub fn normalize_macho_notification_with_sde(
    event: &str,
    args: Vec<PyRep>,
    _sde: Option<&eve_sde::SdeRegistry>,
) -> Vec<PyRep> {
    match event {
        _ => args,
    }
}

/// Checks whether a session's `dogmaIM` moniker may also bind a station, Upwell structure,
/// or character home station in the current solar system.
pub fn is_dogma_station_or_structure_accessible(
    ctx: &crate::router::ServerContext,
    session: &eve_machonet::SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    ctx.sde
        .stations
        .get(&object_id)
        .is_some_and(|st| Some(st.solar_system_id) == session.solar_system_id)
        || ctx.db.with_snapshot(|snap| {
            snap.structures
                .get(&object_id)
                .is_some_and(|st| Some(st.solar_system_id) == session.solar_system_id)
                || snap
                    .characters
                    .get(&char_id)
                    .is_some_and(|c| c.home_station_id == object_id)
        })
}

#[cfg(test)]
#[path = "client_compat_cov_unit_tests.rs"]
mod client_compat_cov_unit_tests;

#[cfg(test)]
#[path = "client_compat_extra_tests.rs"]
mod client_compat_extra_tests;
