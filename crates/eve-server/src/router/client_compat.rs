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
pub fn should_suppress_macho_notification(event: &str, args: &[PyRep]) -> bool {
    if matches!(event, "OnDamageStateChange" | "OnSessionChanged") {
        return true;
    }
    // `TargetMgr._LockTarget` starts the client lock timer from `AddTarget` returning `(1, [])`;
    // suppress internal `"locking"` notices on `:26000` so only lock completion (`OnMultiEvent` `"add"`) fires (`#749`).
    if event == "OnTarget"
        && matches!(
            args,
            [PyRep::Integer(_), PyRep::String(w)]
                | [PyRep::String(w), PyRep::Integer(_), ..]
                if w == "locking"
        )
    {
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
    sde: Option<&eve_sde::SdeRegistry>,
) -> Vec<PyRep> {
    match event {
        "OnTarget" => {
            if args.len() == 2 {
                let (what, tid) = match (&args[0], &args[1]) {
                    (PyRep::Integer(id), PyRep::String(w)) => {
                        // Never rewrite `"locking"` to `"add"`: doing so triggers `TargetMgr.OnTargetAdded(tid)`
                        // immediately before `remaining_lock_ms` elapses (`#749`).
                        let mapped = match w.as_str() {
                            "locked" | "add" | "added" => "add",
                            "targetedBy" | "otheradd" => "otheradd",
                            "unlock" | "unlocked" | "lost" => "lost",
                            "clear" => "clear",
                            other => other,
                        };
                        (PyRep::String(mapped.to_string()), PyRep::Integer(*id))
                    }
                    (w, id) => (w.clone(), id.clone()),
                };
                vec![what, tid, PyRep::None]
            } else {
                args
            }
        }
        "OnGodmaShipEffect" => normalize_on_godma_ship_effect(args, sde),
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

fn ensure_filetime_pyrep(rep: &mut PyRep, fallback_ft: i64) {
    let is_long_ft = rep
        .as_i64()
        .is_some_and(|v| v > 0 && v.abs() > i32::MAX as i64);
    if !is_long_ft {
        *rep = PyRep::Integer(fallback_ft);
    }
}

fn resolve_effect_id_pyrep(rep: PyRep, sde: Option<&eve_sde::SdeRegistry>) -> PyRep {
    match rep {
        PyRep::Integer(v) => PyRep::Integer(v),
        PyRep::String(name) | PyRep::Token(name) => {
            if let Ok(parsed) = name.parse::<i64>() {
                return PyRep::Integer(parsed);
            }
            if let Some(sde) = sde {
                if let Some(eff) = sde.effects.values().find(|e| e.name == name) {
                    return PyRep::Integer(eff.effect_id as i64);
                }
            }
            let fallback = match name.as_str() {
                "online" => 16,
                "miningLaser" => 67,
                "miningClouds" => 2726,
                "mining" => 17,
                "targetAttack" => 10,
                "projectileFired" => 34,
                "useMissiles" => 101,
                "loPower" => 11,
                "hiPower" => 12,
                "medPower" => 13,
                _ => super::binding_effects::fallback_superweapon_effect_id(0, Some(name.as_str()))
                    .unwrap_or(0),
            };
            PyRep::Integer(fallback)
        }
        other => other,
    }
}

fn normalize_godma_environment(
    env: PyRep,
    item_id: &PyRep,
    effect_id: &PyRep,
    sde: Option<&eve_sde::SdeRegistry>,
) -> PyRep {
    match env {
        PyRep::Tuple(mut elems) => {
            if elems.len() == 3 {
                let eff = resolve_effect_id_pyrep(elems[2].clone(), sde);
                return PyRep::Tuple(vec![
                    elems[0].clone(),
                    PyRep::None,
                    elems[1].clone(),
                    PyRep::None,
                    PyRep::None,
                    PyRep::List(Vec::new()),
                    eff,
                ]);
            }
            while elems.len() < 7 {
                match elems.len() {
                    5 => elems.push(PyRep::List(Vec::new())),
                    6 => elems.push(effect_id.clone()),
                    _ => elems.push(PyRep::None),
                }
            }
            if let Some(last) = elems.get_mut(6) {
                if matches!(last, PyRep::String(_) | PyRep::Token(_)) {
                    *last = effect_id.clone();
                }
            }
            PyRep::Tuple(elems)
        }
        _ => PyRep::Tuple(vec![
            item_id.clone(),
            PyRep::None,
            item_id.clone(),
            PyRep::None,
            PyRep::None,
            PyRep::List(Vec::new()),
            effect_id.clone(),
        ]),
    }
}

fn ensure_i4_pyrep(rep: &mut PyRep) {
    match rep {
        PyRep::Real(v) if v.is_finite() => {
            *rep = PyRep::Integer((v.round() as i64).clamp(i32::MIN as i64, i32::MAX as i64));
        }
        PyRep::Integer(v) => {
            *rep = PyRep::Integer((*v).clamp(i32::MIN as i64, i32::MAX as i64));
        }
        PyRep::None => {}
        _ => *rep = PyRep::Integer(0),
    }
}

fn ensure_real_duration_pyrep(rep: &mut PyRep) {
    match rep {
        PyRep::Real(v) if v.is_finite() => {
            *rep = PyRep::Real((*v).max(0.0));
        }
        PyRep::Integer(v) => {
            *rep = PyRep::Real((*v).max(0) as f64);
        }
        _ => *rep = PyRep::Real(0.0),
    }
}

fn normalize_on_godma_ship_effect(
    mut args: Vec<PyRep>,
    sde: Option<&eve_sde::SdeRegistry>,
) -> Vec<PyRep> {
    if args.is_empty() {
        return Vec::new();
    }
    let (secs, nanos) = eve_db::clock::host_wall_unix_secs_and_nanos();
    let fallback_ft = (secs as i64 + 11_644_473_600) * 10_000_000 + (nanos as i64 / 100);
    if args.len() >= 10 {
        let item_id = args[0].clone();
        let effect_id = resolve_effect_id_pyrep(args[1].clone(), sde);
        args[1] = effect_id.clone();
        ensure_filetime_pyrep(&mut args[2], fallback_ft);
        let env = std::mem::replace(&mut args[5], PyRep::None);
        args[5] = normalize_godma_environment(env, &item_id, &effect_id, sde);
        ensure_filetime_pyrep(&mut args[6], fallback_ft);
        ensure_real_duration_pyrep(&mut args[7]);
        ensure_i4_pyrep(&mut args[8]);
        if args.len() == 10 {
            args.push(PyRep::None);
        }
        return args;
    }
    let item_id = args[0].clone();
    let effect_id = resolve_effect_id_pyrep(
        args.get(1).cloned().unwrap_or(PyRep::Integer(0)),
        sde,
    );
    let active_flag = PyRep::Integer(if args.get(2).and_then(PyRep::as_bool).unwrap_or(false) {
        1
    } else {
        0
    });
    let env = normalize_godma_environment(PyRep::None, &item_id, &effect_id, sde);
    vec![
        item_id,
        effect_id,
        PyRep::Integer(fallback_ft),
        active_flag.clone(),
        active_flag,
        env,
        PyRep::Integer(fallback_ft),
        PyRep::Real(0.0),
        PyRep::Integer(0),
        PyRep::None,
        PyRep::None,
    ]
}

#[cfg(test)]
#[path = "client_compat_cov_unit_tests.rs"]
mod client_compat_cov_unit_tests;

#[cfg(test)]
#[path = "client_compat_extra_tests.rs"]
mod client_compat_extra_tests;
