//! Corporation Governance Tail RPC Dispatch (`SO-3`, `feat:corporation.*`).

#![forbid(unsafe_code)]

use crate::router::{cache_notifications::NotificationTarget, ServerContext};
use eve_db::corp_roles;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{is_solar_system_id, is_void_system};

fn is_non_void_corp_asset_system(sde: &eve_sde::SdeRegistry, location_id: i64) -> bool {
    is_solar_system_id(sde, location_id)
        && !u32::try_from(location_id).is_ok_and(|sid| is_void_system(sde, sid))
}

fn resolve_actor_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    explicit_corp_id: Option<i64>,
    char_id: i64,
    now_unix: u64,
) -> eve_db::CorpActor {
    match explicit_corp_id {
        Some(cid) => eve_db::CorpActor::resolve_for_corp(snap, sde, cid, char_id, None, now_unix),
        None => eve_db::CorpActor::resolve(snap, sde, char_id, now_unix),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn handle_corp_gov_tail(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    corp_id: i64,
    char_id: i64,
    now_unix: u64,
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle_corp_gov_tail_inner(
        ctx,
        session,
        service,
        method,
        args,
        Some(corp_id),
        char_id,
        now_unix,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_corp_gov_tail_inner(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    explicit_corp_id: Option<i64>,
    char_id: i64,
    now_unix: u64,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let deny_role = |msg: &'static str| -> BridgeRpcError {
        BridgeRpcError::with_client_error(
            "CorpRoleDenied",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )
    };

    match (service, method) {
        ("corpRegistry", "GetPendingAutoKicks") => {
            let res = ctx.db.with_snapshot(|snap| -> Result<Vec<(i64, u64)>, BridgeRpcError> {
                let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                if !actor.is_director_or(corp_roles::ROLE_PERSONNEL_MANAGER) {
                    return Err(deny_role(
                        "Viewing pending auto-kicks requires Personnel Manager or Director role",
                    ));
                }
                let mut pending: Vec<(i64, u64)> = snap
                    .corp_governance
                    .get(&actor.corp_id)
                    .map(|g| g.pending_auto_kicks.iter().map(|(&k, &v)| (k, v)).collect())
                    .unwrap_or_default();
                pending.sort_by_key(|(cid, _)| *cid);
                Ok(pending)
            });
            let pending = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rows: Vec<Vec<PyRep>> = pending
                .into_iter()
                .map(|(cid, ts)| vec![PyRep::Integer(cid), PyRep::Integer(ts as i64)])
                .collect();
            Some(Ok(PyRep::rowset(vec!["characterID", "queuedDateTime"], rows)))
        }

        ("corpRegistry", "SetCorpWelcomeMail") => {
            let res = ctx.db.try_with_mut_snapshot(
                |snap| -> Result<(i64, bool, String, String), BridgeRpcError> {
                    let actor =
                        resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                    if !actor.is_director_or(
                        corp_roles::ROLE_PERSONNEL_MANAGER | corp_roles::ROLE_CHAT_MANAGER,
                    ) {
                        return Err(deny_role(
                            "Setting corporation welcome mail requires Communications Officer or Director role",
                        ));
                    }
                    let corp_id = actor.corp_id;
                    let corp_name = snap
                        .corporations
                        .get(&corp_id)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "the Corporation".to_string());
                    let (enabled, subject, body) = if args.len() == 1 {
                        match args.first() {
                            Some(PyRep::None) | None => (false, String::new(), String::new()),
                            Some(PyRep::String(text)) => {
                                if text.trim().is_empty() {
                                    (false, String::new(), String::new())
                                } else {
                                    (true, format!("Welcome to {corp_name}"), text.clone())
                                }
                            }
                            Some(payload) => {
                                let subj = payload
                                    .dict_get("subject")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("Welcome to {corp_name}"));
                                let txt = payload
                                    .dict_get("body")
                                    .or_else(|| payload.dict_get("welcomeMail"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let en = payload
                                    .dict_get("enabled")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(!txt.trim().is_empty());
                                (en, subj, txt)
                            }
                        }
                    } else {
                        let subj = args
                            .first()
                            .and_then(|a| a.as_str())
                            .unwrap_or("Welcome to the Corp")
                            .to_string();
                        let txt = args.get(1).and_then(|a| a.as_str()).unwrap_or("").to_string();
                        let en = args
                            .get(2)
                            .and_then(|a| match a {
                                PyRep::Bool(b) => Some(*b),
                                PyRep::Integer(i) => Some(*i != 0),
                                _ => None,
                            })
                            .unwrap_or(true);
                        (en, subj, txt)
                    };
                    snap.corp_governance
                        .entry(corp_id)
                        .or_default()
                        .welcome_mail = (enabled, subject.clone(), body.clone());
                    Ok((corp_id, enabled, subject, body))
                },
            );
            let (corp_id, enabled, subject, body) = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            ctx.emit_typed(
                NotificationTarget::Corporation(corp_id),
                crate::router::notify_registry::OnCorporationWelcomeMailChanged {
                    character_id: char_id,
                    change_date: ctx.wall_unix_to_filetime(now_unix),
                },
            );
            Some(Ok(PyRep::keyval([
                ("enabled", PyRep::Bool(enabled)),
                ("subject", PyRep::String(subject)),
                ("body", PyRep::String(body)),
            ])))
        }

        ("corpRegistry", "GetCorpWelcomeMail") => {
            let res = ctx.db.with_snapshot(|snap| -> Result<(bool, String, String), BridgeRpcError> {
                let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                if !actor.is_director_or(
                    corp_roles::ROLE_PERSONNEL_MANAGER | corp_roles::ROLE_CHAT_MANAGER,
                ) {
                    return Err(deny_role(
                        "Viewing corporation welcome mail requires Personnel Manager, Communications Officer, or Director role",
                    ));
                }
                Ok(snap
                    .corp_governance
                    .get(&actor.corp_id)
                    .map(|s| s.welcome_mail.clone())
                    .unwrap_or((false, String::new(), String::new())))
            });
            let (enabled, subject, body) = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if !enabled || (subject.is_empty() && body.is_empty()) {
                Some(Ok(PyRep::None))
            } else {
                Some(Ok(PyRep::keyval([
                    ("enabled", PyRep::Bool(enabled)),
                    ("subject", PyRep::String(subject)),
                    ("body", PyRep::String(body.clone())),
                    ("welcomeMail", PyRep::String(body)),
                ])))
            }
        }

        ("corpRegistry", "RegisterNewCorpMailRestrictionSettings") => {
            let restricted = matches!(args.first(), Some(PyRep::Bool(true)) | Some(PyRep::Integer(1)));
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(i64, bool), BridgeRpcError> {
                let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                if !actor.is_director_or(
                    corp_roles::ROLE_PERSONNEL_MANAGER | corp_roles::ROLE_CHAT_MANAGER,
                ) {
                    return Err(deny_role(
                        "Updating corporation mail restriction settings requires Communications Officer or Director role",
                    ));
                }
                let s = snap.corp_governance.entry(actor.corp_id).or_default();
                let prev = std::mem::replace(&mut s.restrict_corp_mails, restricted);
                Ok((actor.corp_id, prev))
            });
            let (corp_id, prev) = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let change = PyRep::Dict(vec![(
                PyRep::String(("restrictCorpMails").into()),
                PyRep::Tuple(vec![PyRep::Bool(prev), PyRep::Bool(restricted)]),
            )]);
            ctx.emit_typed(
                NotificationTarget::Corporation(corp_id),
                crate::router::notify_registry::OnCorporationChanged { corp_id, change },
            );
            Some(Ok(PyRep::Bool(restricted)))
        }

        ("corpRegistry", "DoesCorpRestrictCorpMails") => {
            let restricted = ctx.db.with_snapshot(|snap| {
                let corp_id = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix).corp_id;
                snap.corp_governance
                    .get(&corp_id)
                    .is_some_and(|s| s.restrict_corp_mails)
            });
            Some(Ok(PyRep::Bool(restricted)))
        }

        ("corpRegistry", "RegisterNewAcceptStructureSettings") => {
            let accept = matches!(args.first(), Some(PyRep::Bool(true)) | Some(PyRep::Integer(1)));
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(i64, bool), BridgeRpcError> {
                let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                if !actor.is_director() {
                    return Err(deny_role(
                        "Updating corporation structure transfer settings requires CEO or Director role",
                    ));
                }
                let s = snap.corp_governance.entry(actor.corp_id).or_default();
                let old = if s.accept_structures_set { s.accept_structures } else { true };
                s.accept_structures_set = true;
                s.accept_structures = accept;
                Ok((actor.corp_id, old))
            });
            let (corp_id, prev) = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let change = PyRep::Dict(vec![(
                PyRep::String(("acceptStructures").into()),
                PyRep::Tuple(vec![PyRep::Bool(prev), PyRep::Bool(accept)]),
            )]);
            ctx.emit_typed(
                NotificationTarget::Corporation(corp_id),
                crate::router::notify_registry::OnCorporationChanged { corp_id, change },
            );
            Some(Ok(PyRep::Bool(accept)))
        }

        ("corpRegistry", "DoesMyCorpAcceptStructures") => {
            let accept = ctx.db.with_snapshot(|snap| {
                let corp_id = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix).corp_id;
                snap.corp_governance
                    .get(&corp_id)
                    .map(|s| if s.accept_structures_set { s.accept_structures } else { true })
                    .unwrap_or(true)
            });
            Some(Ok(PyRep::Bool(accept)))
        }

        ("corpRegistry", "SetStructureReinforceDefault") => {
            let hour = args.first().and_then(|a| a.as_i64()).unwrap_or(18).clamp(0, 23) as u8;
            let weekday = args.get(1).and_then(|a| a.as_i64()).unwrap_or(5).clamp(0, 6) as u8;
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                if !actor.is_director() {
                    return Err(deny_role(
                        "Setting corporation structure reinforcement default requires CEO or Director role",
                    ));
                }
                let gov = snap.corp_governance.entry(actor.corp_id).or_default();
                gov.reinforce_hour = hour;
                gov.reinforce_weekday = weekday;
                Ok(())
            });
            if let Err(e) = res {
                return Some(Err(e));
            }
            Some(Ok(PyRep::Integer(hour as i64)))
        }

        ("corpRegistry", "GetStructureReinforceDefault") => {
            struct StructureReinforceDefaultReply {
                value: i64,
                as_pair: bool,
            }
            impl StructureReinforceDefaultReply {
                fn into_pyrep(self) -> PyRep {
                    if self.as_pair {
                        PyRep::Tuple(vec![PyRep::Integer(self.value), PyRep::Integer(0)])
                    } else {
                        PyRep::Integer(self.value)
                    }
                }
            }
            if args.first().and_then(|a| a.as_str()) == Some("weekday") {
                let weekday = ctx.db.with_snapshot(|snap| {
                    let corp_id = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix).corp_id;
                    snap.corp_governance
                        .get(&corp_id)
                        .map(|s| s.reinforce_weekday)
                        .unwrap_or(5)
                });
                Some(Ok(StructureReinforceDefaultReply {
                    value: weekday as i64,
                    as_pair: false,
                }
                .into_pyrep()))
            } else {
                let hour = ctx.db.with_snapshot(|snap| {
                    let corp_id = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix).corp_id;
                    snap.corp_governance
                        .get(&corp_id)
                        .map(|s| s.reinforce_hour)
                        .unwrap_or(18)
                });
                Some(Ok(StructureReinforceDefaultReply {
                    value: hour as i64,
                    as_pair: true,
                }
                .into_pyrep()))
            }
        }

        ("corpRegistry", "GetDivisionNames")
        | ("corpmgr", "GetDivisionNames")
        | ("corporationSvc", "GetDivisionNames") => {
            let target_arg = args.first().and_then(|a| a.as_i64());
            let is_gm = session.has_gm_role();
            let default_h = [
                "1st Division",
                "2nd Division",
                "3rd Division",
                "4th Division",
                "5th Division",
                "6th Division",
                "7th Division",
            ];
            let default_w = [
                "Master Wallet",
                "2nd Wallet",
                "3rd Wallet",
                "4th Wallet",
                "5th Wallet",
                "6th Wallet",
                "7th Wallet",
            ];
            let entries = match ctx.db.with_snapshot(|snap| {
                let caller_corp = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix).corp_id;
                let target_cid = target_arg.unwrap_or(caller_corp);
                if target_cid != caller_corp && !is_gm {
                    let msg = format!("Cannot inspect division names for corporation {target_cid}");
                    return Err(BridgeRpcError::with_client_error(
                        "CrpAccessDenied",
                        msg,
                        eve_proto::ClientError::user(eve_proto::UserErrorKey::CrpAccessDenied),
                    ));
                }
                let h_divs = snap.corp_hangar_divisions.get(&target_cid);
                let w_divs = snap.corporations.get(&target_cid).map(|c| &c.wallet_divisions);
                let mut map = Vec::new();
                for i in 1..=7u8 {
                    let h_name = h_divs
                        .and_then(|m| m.get(&i).cloned())
                        .unwrap_or_else(|| default_h[(i - 1) as usize].to_string());
                    let w_name = w_divs
                        .and_then(|w| w.iter().find(|d| d.division_id == i).map(|d| d.name.clone()))
                        .unwrap_or_else(|| default_w[(i - 1) as usize].to_string());
                    map.push((format!("division{i}"), PyRep::String(h_name.clone())));
                    map.push((format!("{i}"), PyRep::String(h_name.clone())));
                    map.push((format!("{}", 114 + u16::from(i)), PyRep::String(h_name)));
                    map.push((format!("walletDivision{i}"), PyRep::String(w_name.clone())));
                    map.push((format!("{}", 7 + i), PyRep::String(w_name.clone())));
                    map.push((format!("{}", 999 + u16::from(i)), PyRep::String(w_name)));
                }
                Ok(map)
            }) {
                Ok(m) => m,
                Err(e) => return Some(Err(e)),
            };
            Some(Ok(PyRep::KeyVal(entries.into_iter().collect())))
        }

        ("corpRegistry", "CharGetAllyBaseCost") => {
            let cost = ctx.db.with_snapshot(|snap| {
                ctx.sde.types.values().find_map(|t| {
                    let base = *t.default_attributes.get(&1820)?;
                    let per_lvl = t.default_attributes.get(&1821).copied().unwrap_or(0.0);
                    let lvl = snap
                        .skills
                        .get(&char_id)
                        .and_then(|m| m.get(&t.type_id))
                        .map(|s| s.level as f64)
                        .unwrap_or(0.0);
                    Some(base * (1.0 + per_lvl * lvl / 100.0))
                })
            });
            match cost {
                Some(c) => Some(Ok(PyRep::Real(c))),
                None => Some(Err(BridgeRpcError::with_client_error(
                    "SdeDataMissing",
                    "No SDE type carries baseDefenderAllyCost",
                    eve_proto::ClientError::CustomInfo("No SDE type carries baseDefenderAllyCost".into()),
                ))),
            }
        }

        ("corpRegistry", "UpdateAttributes") | ("corpRegistry", "UpdateCorporationAbilities") => {
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(i64, i64), BridgeRpcError> {
                let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                let corp_id = actor.corp_id;
                if corp_id <= 0 || eve_db::is_npc_corporation(&ctx.sde, corp_id) {
                    return Err(deny_role(
                        "Cannot update corporation attributes for an NPC corporation",
                    ));
                }
                let Some(corp) = snap.corporations.get(&corp_id) else {
                    let msg = format!("Corporation {corp_id} not found");
                    return Err(BridgeRpcError::with_client_error(
                        "CorporationNotFound",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    ));
                };
                if !actor.is_director() {
                    return Err(deny_role(
                        "Updating corporation attributes requires CEO or Director role",
                    ));
                }
                let mut skills_owner_id = char_id;
                if corp.ceo_id > 0 && snap.skills.contains_key(&corp.ceo_id) {
                    skills_owner_id = corp.ceo_id;
                }
                let member_limit = crate::domain::corp_governance::corp_member_limit_from_skills(
                    &ctx.sde,
                    snap,
                    skills_owner_id,
                );
                snap.corp_member_limits.insert(corp_id, member_limit);
                Ok((corp_id, member_limit))
            });
            match res {
                Ok((corp_id, member_limit)) => Some(Ok(PyRep::keyval([
                    ("corporationID", PyRep::Integer(corp_id)),
                    ("memberLimit", PyRep::Integer(member_limit)),
                ]))),
                Err(e) => Some(Err(e)),
            }
        }

        ("corpStationMgr", "MoveCorpHQHere") => {
            let station_id = args
                .first()
                .and_then(|a| a.as_i64())
                .or(session.station_id)
                .or(session.structure_id)
                .unwrap_or(0);
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(i64, Option<i64>), BridgeRpcError> {
                let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                let corp_id = actor.corp_id;
                if corp_id <= 0 || eve_db::is_npc_corporation(&ctx.sde, corp_id) {
                    return Err(deny_role(
                        "NPC corporations cannot change corporation HQ",
                    ));
                }
                if !actor.corp_exists {
                    let msg = format!("Corporation {corp_id} not found");
                    return Err(BridgeRpcError::with_client_error(
                        "CorporationNotFound",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    ));
                }
                if !actor.is_director() {
                    return Err(deny_role(
                        "Moving corporation HQ requires CEO or Director role",
                    ));
                }
                if !snap.corp_has_office_at(corp_id, station_id) {
                    return Err(BridgeRpcError::with_client_error(
                        "NoOfficeAtStation",
                        format!("Corporation {corp_id} has no office at station {station_id}"),
                        eve_proto::ClientError::user(eve_proto::UserErrorKey::NoOfficeAtStation),
                    ));
                }
                let Some(corp) = snap.corporations.get_mut(&corp_id) else {
                    let msg = format!("Corporation {corp_id} not found");
                    return Err(BridgeRpcError::with_client_error(
                        "CorporationNotFound",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    ));
                };
                let old_hq = corp.hq_station_id.replace(station_id);
                Ok((corp_id, old_hq))
            });
            match res {
                Ok((corp_id, old_hq)) => {
                    let change = PyRep::Dict(vec![(
                        PyRep::String(("stationID").into()),
                        PyRep::Tuple(vec![
                            old_hq.map_or(PyRep::None, PyRep::Integer),
                            PyRep::Integer(station_id),
                        ]),
                    )]);
                    ctx.emit_typed(
                        NotificationTarget::Corporation(corp_id),
                        crate::router::notify_registry::OnCorporationChanged { corp_id, change },
                    );
                    Some(Ok(PyRep::keyval([
                        ("corporationID", PyRep::Integer(corp_id)),
                        ("stationID", PyRep::Integer(station_id)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("corpmgr", "GetAssetInventory")
        | ("corpmgr", "GetAssetInventoryForLocation")
        | ("corpmgr", "SearchAssets") => {
            crate::services::station_structure::structure_upwell_ops::sync_auto_delivered_asset_safety_wraps(ctx);
            let (explicit_req_corp, loc_filter, which_filter, search_offset) = match method {
                "GetAssetInventory" => (
                    args.first().and_then(|a| a.as_i64()),
                    None,
                    args.get(1).and_then(|a| a.as_str()),
                    0usize,
                ),
                "GetAssetInventoryForLocation" => {
                    if args.len() >= 2 && args.get(1).and_then(|a| a.as_i64()).is_some() {
                        (
                            args.first().and_then(|a| a.as_i64()),
                            args.get(1).and_then(|a| a.as_i64()),
                            args.get(2).and_then(|a| a.as_str()),
                            0usize,
                        )
                    } else {
                        (
                            None,
                            args.first().and_then(|a| a.as_i64()),
                            args.get(1).and_then(|a| a.as_str()),
                            0usize,
                        )
                    }
                }
                _ => {
                    if let Some(first_cid) = args
                        .first()
                        .and_then(|a| a.as_i64())
                        .filter(|_| args.get(1).and_then(|a| a.as_str()).is_some())
                    {
                        (Some(first_cid), None, args.get(1).and_then(|a| a.as_str()), 1usize)
                    } else {
                        (None, None, args.first().and_then(|a| a.as_str()), 0usize)
                    }
                }
            };
            let cat_filter = (method == "SearchAssets")
                .then(|| args.get(1 + search_offset).and_then(|a| a.as_i64()).filter(|&v| v > 0))
                .flatten();
            let grp_filter = (method == "SearchAssets")
                .then(|| args.get(2 + search_offset).and_then(|a| a.as_i64()).filter(|&v| v > 0))
                .flatten();
            let type_filter = (method == "SearchAssets")
                .then(|| args.get(3 + search_offset).and_then(|a| a.as_i64()).filter(|&v| v > 0))
                .flatten();
            let min_qty_filter = (method == "SearchAssets")
                .then(|| args.get(4 + search_offset).and_then(|a| a.as_i64()).filter(|&v| v > 0))
                .flatten();
            let is_gm = session.has_gm_role();
            let res = ctx.db.with_snapshot(|snap| {
                let caller_default_actor =
                    resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                let corp_id = caller_default_actor.corp_id;
                let req_corp_id = explicit_req_corp.unwrap_or(corp_id);
                if eve_db::is_npc_corporation(&ctx.sde, req_corp_id) {
                    return Err(deny_role(
                        "NPC corporations do not have corporate asset inventory",
                    ));
                }
                if !snap.corporations.contains_key(&req_corp_id) {
                    let msg = format!("Corporation {req_corp_id} not found");
                    return Err(BridgeRpcError::with_client_error(
                        "CorporationNotFound",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    ));
                }
                if !is_gm {
                    if !caller_default_actor.is_player_corp_member() || req_corp_id != corp_id {
                        return Err(deny_role(
                            "Cannot view asset inventory of another corporation",
                        ));
                    }
                    let allowed_roles = corp_roles::ROLE_DIRECTOR
                        | corp_roles::ROLE_ACCOUNTANT
                        | corp_roles::ROLE_JUNIOR_ACCOUNTANT
                        | corp_roles::ROLE_TRADER;
                    if !caller_default_actor.is_director_or(allowed_roles) {
                        return Err(deny_role(
                            "Viewing corporation asset inventory requires Director, Accountant, or Trader role",
                        ));
                    }
                }
                let resolve_station = |raw_loc: i64| -> i64 {
                    snap.corp_office_station_id(raw_loc)
                        .filter(|_| {
                            snap.items
                                .get(&raw_loc)
                                .is_some_and(|p| p.owner_id == req_corp_id)
                        })
                        .unwrap_or(raw_loc)
                };
                let mut matched_items: Vec<(&eve_db::InventoryItemRecord, i64)> = snap
                    .items
                    .items_owned_by(req_corp_id)
                    .filter_map(|i| {
                        if i.type_id == 27 || i.quantity <= 0 {
                            return None;
                        }
                        let flag_id = i.flag as i64;
                        let which_ok = match which_filter {
                            Some("deliveries") => {
                                i.flag == eve_db::InventoryFlag::Deliveries
                                    || i.flag == eve_db::InventoryFlag::CorpDeliveries
                                    || flag_id == 62
                            }
                            Some("lockdown") => flag_id == 63,
                            Some("impounded") | Some("junk") => flag_id == 72,
                            Some("offices") => (115..=122).contains(&flag_id) || flag_id == 4,
                            _ => {
                                i.flag != eve_db::InventoryFlag::Deliveries
                                    && i.flag != eve_db::InventoryFlag::CorpDeliveries
                                    && flag_id != 62
                                    && flag_id != 63
                                    && flag_id != 72
                            }
                        };
                        if !which_ok {
                            return None;
                        }
                        let station_loc = resolve_station(i.location_id);
                        let sde_type = ctx.sde.types.get(&i.type_id);
                        let cat_ok =
                            cat_filter.is_none_or(|cid| sde_type.is_some_and(|t| t.category_id as i64 == cid));
                        let grp_ok =
                            grp_filter.is_none_or(|gid| sde_type.is_some_and(|t| t.group_id as i64 == gid));
                        let loc_ok = loc_filter.is_none_or(|loc| station_loc == loc || i.location_id == loc);
                        (loc_ok
                            && type_filter.is_none_or(|tid| i.type_id as i64 == tid)
                            && min_qty_filter.is_none_or(|mq| i.quantity as i64 >= mq)
                            && cat_ok
                            && grp_ok)
                            .then_some((i, station_loc))
                    })
                    .collect();
                matched_items.sort_by_key(|(i, _)| i.item_id);
                if method == "GetAssetInventory" {
                    let mut seen_locs = std::collections::HashSet::new();
                    matched_items.retain(|(_, st_loc)| seen_locs.insert(*st_loc));
                }
                let rows: Vec<Vec<PyRep>> = matched_items
                    .into_iter()
                    .map(|(i, station_loc)| {
                        let solar_system_id = ctx
                            .sde
                            .stations
                            .get(&station_loc)
                            .map(|st| st.solar_system_id as i64)
                            .or_else(|| snap.structures.get(&station_loc).map(|st| st.solar_system_id as i64))
                            .or_else(|| {
                                is_non_void_corp_asset_system(&ctx.sde, station_loc)
                                    .then_some(station_loc)
                            })
                            .unwrap_or(0);
                        vec![
                            PyRep::Integer(i.item_id),
                            PyRep::Integer(i.type_id as i64),
                            PyRep::Integer(i.owner_id),
                            PyRep::Integer(station_loc),
                            PyRep::Integer(solar_system_id),
                            PyRep::Integer(i.flag as i64),
                            PyRep::Integer(i.quantity as i64),
                        ]
                    })
                    .collect();
                Ok(rows)
            });
            match res {
                Ok(rows) => Some(Ok(PyRep::rowset(
                    vec![
                        "itemID",
                        "typeID",
                        "ownerID",
                        "locationID",
                        "solarsystemID",
                        "flagID",
                        "quantity",
                    ],
                    rows,
                ))),
                Err(e) => Some(Err(e)),
            }
        }

        ("corpmgr", "GetAggressionSettings")
        | ("corpmgr", "GetAggressionSettingsForCorps")
        | ("corpRegistry", "GetAggressionSettings") => {
            let mut agg_corps: Vec<i64> = Vec::new();
            let resolved_map = ctx.db.with_snapshot(|snap| {
                let corp_id = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix).corp_id;
                if method == "GetAggressionSettingsForCorps" {
                    agg_corps = match args.first() {
                        Some(PyRep::List(items)) | Some(PyRep::Tuple(items)) => {
                            items.iter().filter_map(|x| x.as_i64()).collect()
                        }
                        Some(other) => other.as_i64().into_iter().collect(),
                        None => vec![corp_id],
                    };
                } else {
                    agg_corps = vec![args.first().and_then(|a| a.as_i64()).unwrap_or(corp_id)];
                }
                let mut out = Vec::with_capacity(agg_corps.len());
                for &cid in &agg_corps {
                    let (ff, pending_val, pending_until) = if let Some(s) = snap.corp_governance.get(&cid) {
                        if let Some((pending_ff, eff_unix)) = s.pending_friendly_fire {
                            if now_unix >= eff_unix {
                                (pending_ff, None, None)
                            } else {
                                (s.friendly_fire_legal, Some(pending_ff), Some(eff_unix as i64))
                            }
                        } else {
                            (s.friendly_fire_legal, None, None)
                        }
                    } else {
                        (false, None, None)
                    };
                    let eff_ft = pending_until
                        .map(|ts| crate::sp6_lifecycle::unix_to_filetime(ts.max(0) as u64));
                    let enable_after = match (ff, pending_val, eff_ft) {
                        (_, Some(true), Some(ft)) => PyRep::Integer(ft),
                        (true, _, _) => PyRep::Integer(0),
                        _ => PyRep::None,
                    };
                    let disable_after = match (ff, pending_val, eff_ft) {
                        (_, Some(false), Some(ft)) => PyRep::Integer(ft),
                        (false, _, _) => PyRep::Integer(0),
                        _ => PyRep::None,
                    };
                    out.push((
                        cid,
                        build_aggression_settings_object(
                            cid,
                            ff,
                            enable_after,
                            disable_after,
                            pending_val,
                            eff_ft,
                        ),
                    ));
                }
                out
            });
            if method == "GetAggressionSettingsForCorps" {
                Some(Ok(PyRep::Dict(
                    resolved_map
                        .into_iter()
                        .map(|(cid, obj)| (PyRep::Integer(cid), obj))
                        .collect(),
                )))
            } else {
                Some(Ok(resolved_map
                    .into_iter()
                    .next()
                    .map(|(_, obj)| obj)
                    .unwrap_or(PyRep::None)))
            }
        }

        ("corpRegistry", "RegisterNewAggressionSettings") => {
            let ff = matches!(args.first(), Some(PyRep::Bool(true)) | Some(PyRep::Integer(1)));
            let effective_at = now_unix + 86_400;
            let (corp_id, current_ff, matured_grants) = match ctx.db.try_with_mut_snapshot(
                |snap| -> Result<(i64, bool, Vec<super::fleet_social_corps::MaturedCorpGrant>), BridgeRpcError> {
                    let actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
                    if !actor.is_director() {
                        return Err(deny_role("Only CEO or Director can change friendly fire settings"));
                    }
                    let corp_id = actor.corp_id;
                    let matured_grants =
                        super::fleet_social_corps::fold_due_pending_corp_grants_in_snap(
                            snap, corp_id, now_unix,
                        );
                    let gov = snap.corp_governance.entry(corp_id).or_default();
                    let cur = gov.friendly_fire_legal;
                    gov.pending_friendly_fire = Some((ff, effective_at));
                    Ok((corp_id, cur, matured_grants))
                },
            ) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            super::fleet_social_corps::emit_matured_corp_grants(ctx, corp_id, matured_grants);
            let eff_ft = crate::sp6_lifecycle::unix_to_filetime(effective_at);
            let enable_after = if ff {
                PyRep::Integer(eff_ft)
            } else if current_ff {
                PyRep::Integer(0)
            } else {
                PyRep::None
            };
            let disable_after = if !ff {
                PyRep::Integer(eff_ft)
            } else if !current_ff {
                PyRep::Integer(0)
            } else {
                PyRep::None
            };
            let settings_obj = build_aggression_settings_object(
                corp_id,
                ff,
                enable_after,
                disable_after,
                Some(ff),
                Some(eff_ft),
            );
            ctx.emit_typed(
                NotificationTarget::Corporation(corp_id),
                crate::router::notify_registry::OnCorpAggressionSettingsChange {
                    aggression_settings: settings_obj.clone(),
                },
            );
            Some(Ok(settings_obj))
        }

        _ => None,
    }
}

pub(crate) const AGGRESSION_SETTINGS_CLASS: &str =
    "crimewatch.corp_aggression.settings.AggressionSettings";

pub(crate) fn build_aggression_settings_object(
    corp_id: i64,
    ff: bool,
    enable_after: PyRep,
    disable_after: PyRep,
    pending_val: Option<bool>,
    change_at_ft: Option<i64>,
) -> PyRep {
    PyRep::Object {
        type_name: AGGRESSION_SETTINGS_CLASS.into(),
        args: Box::new(PyRep::Dict(vec![
            (PyRep::String("_enableAfter".into()), enable_after),
            (PyRep::String("_disableAfter".into()), disable_after),
            (PyRep::String("corporationID".into()), PyRep::Integer(corp_id)),
            (PyRep::String("isFriendlyFireLegal".into()), PyRep::Bool(ff)),
            (PyRep::String("friendlyFireLegal".into()), PyRep::Bool(ff)),
            (
                PyRep::String("pendingFriendlyFireLegal".into()),
                pending_val.map(PyRep::Bool).unwrap_or(PyRep::None),
            ),
            (
                PyRep::String("changeAtTime".into()),
                change_at_ft.map(PyRep::Integer).unwrap_or(PyRep::None),
            ),
        ])),
    }
}

fn corp_app_status_code(status: &str) -> i64 {
    match status {
        "Applied" | "Pending" => 0,
        "Invited" => 1,
        "Rejected" | "Declined" => 2,
        "Withdrawn" | "Cancelled" => 4,
        "Accepted" => 6,
        _ => 0,
    }
}

fn corp_app_filetime(created_unix: u64, now_unix: u64) -> i64 {
    if created_unix > 0 && created_unix < 10_000_000_000 {
        crate::sp6_lifecycle::unix_to_filetime(created_unix)
    } else if created_unix == 0 {
        crate::sp6_lifecycle::unix_to_filetime(now_unix)
    } else {
        created_unix as i64
    }
}

pub(crate) fn handle_get_my_applications_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    is_old: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let now_unix = ctx.now_unix();
    let rep = ctx.db.with_snapshot(|snap| {
        if is_old {
            let mut rows = Vec::new();
            for corp in snap.corporations.values() {
                for app in corp.applications.values() {
                    let is_open = matches!(app.status.as_str(), "Applied" | "Pending" | "Invited");
                    if app.character_id == char_id && !is_open {
                        let dt = corp_app_filetime(app.created_unix, now_unix);
                        rows.push(vec![
                            PyRep::Integer(app.application_id),
                            PyRep::Integer(app.corporation_id),
                            PyRep::Integer(app.character_id),
                            PyRep::String(app.message.clone()),
                            PyRep::String(app.message.clone()),
                            PyRep::Integer(corp_app_status_code(&app.status)),
                            PyRep::Integer(dt),
                            PyRep::Integer(dt),
                            PyRep::Integer(0),
                            PyRep::Integer(0),
                            PyRep::Integer(0),
                            PyRep::None,
                        ]);
                    }
                }
            }
            PyRep::rowset(
                vec![
                    "applicationID",
                    "corporationID",
                    "characterID",
                    "applicationText",
                    "message",
                    "status",
                    "applicationDateTime",
                    "createdDate",
                    "roles",
                    "grantableRoles",
                    "deleted",
                    "lastCorpUpdaterID",
                ],
                rows,
            )
        } else {
            let mut by_corp: std::collections::BTreeMap<i64, Vec<PyRep>> =
                std::collections::BTreeMap::new();
            for corp in snap.corporations.values() {
                for app in corp.applications.values() {
                    let is_open = matches!(app.status.as_str(), "Applied" | "Pending" | "Invited");
                    if app.character_id == char_id && is_open {
                        let dt = corp_app_filetime(app.created_unix, now_unix);
                        by_corp
                            .entry(app.corporation_id)
                            .or_default()
                            .push(PyRep::keyval([
                                ("applicationID", PyRep::Integer(app.application_id)),
                                ("corporationID", PyRep::Integer(app.corporation_id)),
                                ("characterID", PyRep::Integer(app.character_id)),
                                ("applicationText", PyRep::String(app.message.clone())),
                                ("message", PyRep::String(app.message.clone())),
                                ("status", PyRep::Integer(corp_app_status_code(&app.status))),
                                ("applicationDateTime", PyRep::Integer(dt)),
                                ("createdDateTime", PyRep::Integer(dt)),
                                ("createdDate", PyRep::Integer(dt)),
                                ("roles", PyRep::Integer(0)),
                                ("grantableRoles", PyRep::Integer(0)),
                                ("deleted", PyRep::Integer(0)),
                                ("lastCorpUpdaterID", PyRep::None),
                            ]));
                    }
                }
            }
            PyRep::Dict(
                by_corp
                    .into_iter()
                    .map(|(cid, list)| (PyRep::Integer(cid), PyRep::List(list)))
                    .collect(),
            )
        }
    });
    Some(Ok(rep))
}

pub(crate) fn handle_get_corp_applications_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    is_old: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let is_gm = session.has_gm_role();
    let explicit_corp_id = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
    let now_unix = ctx.now_unix();
    let res = ctx.db.with_snapshot(|snap| {
        let caller_actor = resolve_actor_in_snap(snap, &ctx.sde, explicit_corp_id, char_id, now_unix);
        let corp_id = caller_actor.corp_id;
        if eve_db::is_npc_corporation(&ctx.sde, corp_id) {
            return Err(BridgeRpcError::with_client_error(
                "CorpRoleDenied",
                "NPC corporations do not manage player corporation applications",
                eve_proto::ClientError::CustomInfo(
                    "NPC corporations do not manage player corporation applications".into(),
                ),
            ));
        }
        let Some(corp) = snap.corporations.get(&corp_id) else {
            let msg = format!("Corporation {corp_id} not found");
            return Err(BridgeRpcError::with_client_error(
                "CorporationNotFound",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        };
        if !is_gm && !caller_actor.is_director_or(corp_roles::ROLE_PERSONNEL_MANAGER) {
            return Err(BridgeRpcError::with_client_error(
                "CorpRoleDenied",
                "Viewing applications requires Personnel Manager or Director role",
                eve_proto::ClientError::CustomInfo(
                    "Viewing applications requires Personnel Manager or Director role".into(),
                ),
            ));
        }
        if is_old {
            let rows: Vec<Vec<PyRep>> = corp
                .applications
                .values()
                .filter(|app| {
                    let is_open = matches!(app.status.as_str(), "Applied" | "Pending" | "Invited");
                    !is_open
                })
                .map(|app| {
                    let dt = corp_app_filetime(app.created_unix, now_unix);
                    vec![
                        PyRep::Integer(app.application_id),
                        PyRep::Integer(app.corporation_id),
                        PyRep::Integer(app.character_id),
                        PyRep::String(app.message.clone()),
                        PyRep::String(app.message.clone()),
                        PyRep::Integer(corp_app_status_code(&app.status)),
                        PyRep::Integer(dt),
                        PyRep::Integer(dt),
                        PyRep::Integer(0),
                        PyRep::Integer(0),
                        PyRep::Integer(0),
                        PyRep::None,
                    ]
                })
                .collect();
            Ok(PyRep::rowset(
                vec![
                    "applicationID",
                    "corporationID",
                    "characterID",
                    "applicationText",
                    "message",
                    "status",
                    "applicationDateTime",
                    "createdDate",
                    "roles",
                    "grantableRoles",
                    "deleted",
                    "lastCorpUpdaterID",
                ],
                rows,
            ))
        } else {
            let mut by_char: std::collections::BTreeMap<i64, Vec<PyRep>> =
                std::collections::BTreeMap::new();
            for app in corp.applications.values() {
                let is_open = matches!(app.status.as_str(), "Applied" | "Pending" | "Invited");
                if is_open {
                    let dt = corp_app_filetime(app.created_unix, now_unix);
                    by_char
                        .entry(app.character_id)
                        .or_default()
                        .push(PyRep::keyval([
                            ("applicationID", PyRep::Integer(app.application_id)),
                            ("corporationID", PyRep::Integer(app.corporation_id)),
                            ("characterID", PyRep::Integer(app.character_id)),
                            ("applicationText", PyRep::String(app.message.clone())),
                            ("message", PyRep::String(app.message.clone())),
                            ("status", PyRep::Integer(corp_app_status_code(&app.status))),
                            ("applicationDateTime", PyRep::Integer(dt)),
                            ("createdDateTime", PyRep::Integer(dt)),
                            ("createdDate", PyRep::Integer(dt)),
                            ("roles", PyRep::Integer(0)),
                            ("grantableRoles", PyRep::Integer(0)),
                            ("deleted", PyRep::Integer(0)),
                            ("lastCorpUpdaterID", PyRep::None),
                        ]));
                }
            }
            Ok(PyRep::Dict(
                by_char
                    .into_iter()
                    .map(|(cid, list)| (PyRep::Integer(cid), PyRep::List(list)))
                    .collect(),
            ))
        }
    });
    Some(res)
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &std::collections::HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    // Preserve router/dispatch.rs asset safety wrap sync pre-hook for corpmgr inventory calls.
    if matches!(
        (service, method),
        ("corpmgr", "GetAssetInventory" | "GetAssetInventoryForLocation" | "SearchAssets")
    ) {
        crate::services::station_structure::structure_lifecycle::sync_asset_safety_wraps(ctx);
    }
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    handle_corp_gov_tail_inner(
        ctx,
        session,
        service,
        method,
        args,
        None,
        char_id,
        ctx.now_unix(),
    )
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("corpRegistry", "GetPendingAutoKicks", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "SetCorpWelcomeMail", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "GetCorpWelcomeMail", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "RegisterNewCorpMailRestrictionSettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "DoesCorpRestrictCorpMails", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "RegisterNewAcceptStructureSettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "DoesMyCorpAcceptStructures", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "SetStructureReinforceDefault", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "GetStructureReinforceDefault", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "GetDivisionNames", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpmgr", "GetDivisionNames", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corporationSvc", "GetDivisionNames", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "CharGetAllyBaseCost", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "UpdateAttributes", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "UpdateCorporationAbilities", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpStationMgr", "MoveCorpHQHere", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpmgr", "GetAssetInventory", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpmgr", "GetAssetInventoryForLocation", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpmgr", "SearchAssets", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpmgr", "GetAggressionSettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpmgr", "GetAggressionSettingsForCorps", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "GetAggressionSettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("corpRegistry", "RegisterNewAggressionSettings", RpcDispatchHandler::Sync(dispatch_rpc)),
];

#[cfg(test)] #[path = "fleet_social_corp_tail_dispatch_tests.rs"]
mod fleet_social_corp_tail_dispatch_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    fn real_v24_sde() -> eve_sde::SdeRegistry {
        if let Some(sde) = crate::with_default_sde_db_path(|def| {
            def.exists()
                .then(|| eve_sde::SdeRegistry::open(def).expect("open default V24 evomu_sde.sqlite"))
        }) {
            return sde;
        }
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for _ in 0..6 {
            let candidate = dir.join("data/evomu_sde.sqlite");
            if candidate.exists() {
                return eve_sde::SdeRegistry::open(&candidate).expect("open V24 evomu_sde.sqlite");
            }
            if !dir.pop() {
                break;
            }
        }
        panic!("data/evomu_sde.sqlite not found");
    }

    #[test]
    fn non_void_corp_asset_system_excludes_void_v24_systems() {
        let sde = real_v24_sde();
        assert!(is_non_void_corp_asset_system(&sde, 30_000_021)); // Pochven
        assert!(is_non_void_corp_asset_system(&sde, 30_100_000)); // Zarzakh
        assert!(is_non_void_corp_asset_system(&sde, 31_000_001)); // Wormhole
        assert!(is_non_void_corp_asset_system(&sde, 32_000_001)); // Abyssal
        assert!(!is_non_void_corp_asset_system(&sde, 34_000_001)); // Void V-001
        assert!(!is_non_void_corp_asset_system(&sde, 36_000_001)); // Void GPMS-01
    }
}

