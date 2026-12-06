//! `character_certificates` — Certificate manager service (`feat:skills.certificates`).
//!
//! Reports certificate levels derived from character trained skills.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::WorldStateSnapshot;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::HashMap;

/// Authorizes mutating certificate operations: requires GM role (`SessionState::has_gm_role`).
fn check_target_auth(
    session: &SessionState,
    _caller_cid: i64,
    _target_cid: i64,
) -> Result<(), BridgeRpcError> {
    if session.has_gm_role() {
        return Ok(());
    }
    Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::AccessDenied))
}

/// Authorizes updating certificate display flags (own character or GM).
fn check_flags_auth(
    session: &SessionState,
    caller_cid: i64,
    target_cid: i64,
) -> Result<(), BridgeRpcError> {
    if target_cid == caller_cid || session.has_gm_role() {
        return Ok(());
    }
    Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::AccessDenied))
}

/// Persistent certificate state for a character stored in `snap.node_graph_state.certificates`.
pub use eve_db::CharacterCertificateState;

/// Re-export SDE/skill-derived certificate and ship mastery helpers from `fitting_ships_mastery` (`space`).
pub use crate::services::inventory_fitting::fitting_ships_mastery::{
    derive_certificate_levels, derive_ship_mastery_level, get_my_certificates_pyrep,
    load_certificate_state, ship_mastery_tier_requirements,
};

pub fn save_certificate_state(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    state: &CharacterCertificateState,
) {
    snap.node_graph_state
        .certificates
        .insert(char_id, state.clone());
}

/// Dispatches `certificateMgr` RPCs (`feat:skills.certificates`).
use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub const RPCS: &[RpcEntry] = &[
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "GetMyCertificates",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "GetCertificatesByCharacter",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "GetCertificateCategories",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "GetCertificateClasses",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "GetAllShipCertificateRecommendations",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "GrantCertificate",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "BatchCertificateGrant",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "BatchCertificateUpdate",
        RpcDispatchHandler::Sync(handle),
    ),
    rpc_entry(
        "certificateMgr", // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
        "UpdateCertificateFlags",
        RpcDispatchHandler::Sync(handle),
    ),
];

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
    if service != "certificateMgr" {
        return None;
    }

    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    match method {
        "GetMyCertificates" => Some(get_my_certificates_pyrep(ctx, session)),

        "GetCertificatesByCharacter" => {
            let target_char_id = match args.first() {
                None | Some(PyRep::None) => char_id,
                Some(arg) => match arg.as_i64() {
                    Some(id) if id > 0 => id,
                    _ => {
                        return Some(Err(BridgeRpcError::new(
                            "InvalidCharacterID",
                            "GetCertificatesByCharacter requires a positive characterID",
                        )))
                    }
                },
            };
            let is_gm = session.has_gm_role();
            if target_char_id != char_id && !is_gm {
                let char_exists = ctx
                    .db
                    .with_snapshot(|snap| snap.characters.contains_key(&target_char_id));
                if !char_exists {
                    return Some(Err(BridgeRpcError::new(
                        "CharacterNotFound",
                        format!("Character {target_char_id} not found"),
                    )));
                }
            }
            let mut cert_map = derive_certificate_levels(ctx, target_char_id);
            if is_gm {
                ctx.db.with_snapshot(|snap| {
                    let state = load_certificate_state(snap, target_char_id);
                    for (cid, lvl) in state.certificates {
                        cert_map
                            .entry(cid)
                            .and_modify(|cur| *cur = (*cur).max(lvl))
                            .or_insert(lvl);
                    }
                });
            }
            let mut flags_map =
                ctx.db.with_snapshot(|snap| load_certificate_state(snap, target_char_id).flags);
            if target_char_id != char_id && !is_gm {
                // Non-GM viewers receive only publicly flagged certificates; when all are private,
                // EVE show-info expects empty dicts rather than an exception.
                cert_map.retain(|cid, _| flags_map.get(cid).copied().unwrap_or(0) != 0);
                flags_map.retain(|cid, f| *f != 0 && cert_map.contains_key(cid));
            }
            let entries: Vec<(PyRep, PyRep)> = cert_map
                .into_iter()
                .map(|(cid, lvl)| (PyRep::Integer(cid as i64), PyRep::Integer(lvl as i64)))
                .collect();
            let flag_entries: Vec<(PyRep, PyRep)> = flags_map
                .into_iter()
                .map(|(cid, f)| (PyRep::Integer(cid as i64), PyRep::Integer(f as i64)))
                .collect();
            Some(Ok(PyRep::keyval([
                ("characterID", PyRep::Integer(target_char_id)),
                ("certificates", PyRep::Dict(entries)),
                ("certificateFlags", PyRep::Dict(flag_entries)),
            ])))
        }

        "GetCertificateCategories" => {
            let mut categories_map: HashMap<u32, String> = HashMap::new();
            if let Ok(bundle) = ctx.sde.load_certificates_and_masteries() {
                for cert in bundle.certificates.values() {
                    if let Some(grp) = ctx.sde.groups.get(&cert.group_id) {
                        let cat_id = grp.category_id;
                        let cat_name = ctx
                            .sde
                            .categories
                            .get(&cat_id)
                            .map(|c| c.name.clone())
                            .unwrap_or_else(|| format!("Category {cat_id}"));
                        categories_map.insert(cat_id, cat_name);
                    }
                }
            }
            let mut list: Vec<(u32, String)> = categories_map.into_iter().collect();
            list.sort_by_key(|(id, _)| *id);
            let categories: Vec<PyRep> = list
                .into_iter()
                .map(|(id, name)| {
                    PyRep::keyval([
                        ("categoryID", PyRep::Integer(id as i64)),
                        ("categoryName", PyRep::String(name)),
                    ])
                })
                .collect();
            Some(Ok(PyRep::List(categories)))
        }

        "GetCertificateClasses" => {
            let mut classes_map: HashMap<u32, (String, u32)> = HashMap::new();
            if let Ok(bundle) = ctx.sde.load_certificates_and_masteries() {
                for cert in bundle.certificates.values() {
                    if let Some(grp) = ctx.sde.groups.get(&cert.group_id) {
                        classes_map.insert(grp.group_id, (grp.name.clone(), grp.category_id));
                    }
                }
            }
            let mut list: Vec<(u32, String, u32)> = classes_map
                .into_iter()
                .map(|(gid, (name, cid))| (gid, name, cid))
                .collect();
            list.sort_by_key(|(id, _, _)| *id);
            let classes: Vec<PyRep> = list
                .into_iter()
                .map(|(id, name, cat_id)| {
                    PyRep::keyval([
                        ("classID", PyRep::Integer(id as i64)),
                        ("className", PyRep::String(name)),
                        ("categoryID", PyRep::Integer(cat_id as i64)),
                    ])
                })
                .collect();
            Some(Ok(PyRep::List(classes)))
        }

        "GetAllShipCertificateRecommendations" => {
            let Some(ship_type_id) = args
                .first()
                .and_then(|a| a.as_i64())
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&tid| tid > 0 && ctx.sde.types.contains_key(&tid))
            else {
                return Some(Err(BridgeRpcError::user_error("InvalidShipTypeID")));
            };
            let mut cert_ids = Vec::new();
            if let Ok(bundle) = ctx.sde.load_certificates_and_masteries() {
                if let Some(levels) = bundle.masteries_by_ship_type.get(&ship_type_id) {
                    for lvl_certs in levels {
                        for &cid in lvl_certs {
                            if !cert_ids.contains(&cid) {
                                cert_ids.push(cid);
                            }
                        }
                    }
                }
                for (&cid, cert) in &bundle.certificates {
                    if cert.recommended_for.contains(&ship_type_id) && !cert_ids.contains(&cid) {
                        cert_ids.push(cid);
                    }
                }
            }
            let recs: Vec<PyRep> = cert_ids
                .into_iter()
                .map(|cid| PyRep::Integer(cid as i64))
                .collect();
            Some(Ok(PyRep::keyval([
                ("shipTypeID", PyRep::Integer(ship_type_id as i64)),
                ("recommendations", PyRep::List(recs)),
            ])))
        }

        "GrantCertificate" => {
            let (target_cid, cert_id, level) = if args.len() >= 3 {
                (
                    args[0].as_i64().unwrap_or(char_id),
                    args[1].as_i64().unwrap_or(0) as u32,
                    args[2].as_i64().unwrap_or(1) as u8,
                )
            } else if args.len() == 2 {
                (
                    char_id,
                    args[0].as_i64().unwrap_or(0) as u32,
                    args[1].as_i64().unwrap_or(1) as u8,
                )
            } else {
                (
                    char_id,
                    args.first().and_then(|a| a.as_i64()).unwrap_or(0) as u32,
                    1u8,
                )
            };

            if let Err(e) = check_target_auth(session, char_id, target_cid) {
                return Some(Err(e));
            }

            let level = level.clamp(0, 5);
            ctx.db.with_mut_snapshot(|snap| {
                let mut st = load_certificate_state(snap, target_cid);
                st.certificates.insert(cert_id, level);
                save_certificate_state(snap, target_cid, &st);
            });
            Some(Ok(PyRep::Bool(true)))
        }

        "BatchCertificateGrant" => {
            // args: [items] or [target_cid, items]
            let (target_cid, items_rep) = if args.len() >= 2
                && args[0].as_i64().is_some()
                && !matches!(args[0], PyRep::List(_) | PyRep::Dict(_))
            {
                (args[0].as_i64().unwrap(), &args[1])
            } else if let Some(first) = args.first() {
                (char_id, first)
            } else {
                return Some(Ok(PyRep::Bool(true)));
            };

            if let Err(e) = check_target_auth(session, char_id, target_cid) {
                return Some(Err(e));
            }

            ctx.db.with_mut_snapshot(|snap| {
                let mut st = load_certificate_state(snap, target_cid);
                match items_rep {
                    PyRep::List(items) => {
                        for item in items {
                            match item {
                                PyRep::Integer(cid) => {
                                    st.certificates.insert(*cid as u32, 1);
                                }
                                PyRep::Tuple(t) | PyRep::List(t) => {
                                    if let (Some(cid), Some(lvl)) = (
                                        t.first().and_then(|v| v.as_i64()),
                                        t.get(1).and_then(|v| v.as_i64()),
                                    ) {
                                        st.certificates.insert(cid as u32, (lvl as u8).clamp(0, 5));
                                    } else if let Some(cid) = t.first().and_then(|v| v.as_i64()) {
                                        st.certificates.insert(cid as u32, 1);
                                    }
                                }
                                PyRep::Dict(entries) => {
                                    for (k, v) in entries {
                                        if let (Some(cid), Some(lvl)) = (k.as_i64(), v.as_i64()) {
                                            st.certificates.insert(cid as u32, (lvl as u8).clamp(0, 5));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    PyRep::Dict(entries) => {
                        for (k, v) in entries {
                            if let (Some(cid), Some(lvl)) = (k.as_i64(), v.as_i64()) {
                                st.certificates.insert(cid as u32, (lvl as u8).clamp(0, 5));
                            }
                        }
                    }
                    _ => {}
                }
                save_certificate_state(snap, target_cid, &st);
            });
            Some(Ok(PyRep::Bool(true)))
        }

        "BatchCertificateUpdate" => {
            // args: [items] or [target_cid, items]
            let (target_cid, items_rep) = if args.len() >= 2
                && args[0].as_i64().is_some()
                && !matches!(args[0], PyRep::List(_) | PyRep::Dict(_))
            {
                (args[0].as_i64().unwrap(), &args[1])
            } else if let Some(first) = args.first() {
                (char_id, first)
            } else {
                return Some(Ok(PyRep::Bool(true)));
            };

            if let Err(e) = check_target_auth(session, char_id, target_cid) {
                return Some(Err(e));
            }

            ctx.db.with_mut_snapshot(|snap| {
                let mut st = load_certificate_state(snap, target_cid);
                match items_rep {
                    PyRep::List(items) => {
                        for item in items {
                            match item {
                                PyRep::Tuple(t) | PyRep::List(t) => {
                                    if t.len() >= 3 {
                                        if let (Some(cid), Some(lvl), Some(flg)) =
                                            (t[0].as_i64(), t[1].as_i64(), t[2].as_i64())
                                        {
                                            st.certificates.insert(cid as u32, (lvl as u8).clamp(0, 5));
                                            st.flags.insert(cid as u32, flg as u32);
                                        }
                                    } else if let (Some(cid), Some(lvl)) = (
                                        t.first().and_then(|v| v.as_i64()),
                                        t.get(1).and_then(|v| v.as_i64()),
                                    ) {
                                        st.certificates.insert(cid as u32, (lvl as u8).clamp(0, 5));
                                    }
                                }
                                PyRep::Dict(entries) => {
                                    for (k, v) in entries {
                                        if let (Some(cid), Some(lvl)) = (k.as_i64(), v.as_i64()) {
                                            st.certificates.insert(cid as u32, (lvl as u8).clamp(0, 5));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    PyRep::Dict(entries) => {
                        for (k, v) in entries {
                            if let (Some(cid), Some(lvl)) = (k.as_i64(), v.as_i64()) {
                                st.certificates.insert(cid as u32, (lvl as u8).clamp(0, 5));
                            }
                        }
                    }
                    _ => {}
                }
                save_certificate_state(snap, target_cid, &st);
            });
            Some(Ok(PyRep::Bool(true)))
        }

        "UpdateCertificateFlags" => {
            // args: [cert_id, flags] or [target_cid, cert_id, flags] or [dict_or_list]
            let (target_cid, updates) = if args.len() >= 3
                && args[1].as_i64().is_some()
                && args[2].as_i64().is_some()
            {
                let tcid = args[0].as_i64().unwrap_or(char_id);
                let cid = args[1].as_i64().unwrap() as u32;
                let flg = args[2].as_i64().unwrap() as u32;
                (tcid, vec![(cid, flg)])
            } else if args.len() >= 2
                && args[0].as_i64().is_some()
                && args[1].as_i64().is_some()
            {
                let cid = args[0].as_i64().unwrap() as u32;
                let flg = args[1].as_i64().unwrap() as u32;
                (char_id, vec![(cid, flg)])
            } else if let Some(first) = args.first() {
                let mut v = Vec::new();
                match first {
                    PyRep::Dict(entries) => {
                        for (k, val) in entries {
                            if let (Some(cid), Some(flg)) = (k.as_i64(), val.as_i64()) {
                                v.push((cid as u32, flg as u32));
                            }
                        }
                    }
                    PyRep::List(items) => {
                        for item in items {
                            if let PyRep::Tuple(t) | PyRep::List(t) = item {
                                if let (Some(cid), Some(flg)) = (
                                    t.first().and_then(|x| x.as_i64()),
                                    t.get(1).and_then(|x| x.as_i64()),
                                ) {
                                    v.push((cid as u32, flg as u32));
                                }
                            }
                        }
                    }
                    _ => {}
                }
                (char_id, v)
            } else {
                (char_id, Vec::new())
            };

            if let Err(e) = check_flags_auth(session, char_id, target_cid) {
                return Some(Err(e));
            }

            ctx.db.with_mut_snapshot(|snap| {
                let mut st = load_certificate_state(snap, target_cid);
                for (cid, flg) in updates {
                    st.flags.insert(cid, flg);
                }
                save_certificate_state(snap, target_cid, &st);
            });
            Some(Ok(PyRep::Bool(true)))
        }

        _ => None,
    }
}

#[cfg(test)] #[path = "character_certificates_tests.rs"] mod character_certificates_tests;
#[cfg(test)] #[path = "character_certificates_edges_tests.rs"] mod character_certificates_edges_tests;

