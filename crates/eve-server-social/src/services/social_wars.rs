//! Wars (`feat:war.*`): declaration with War HQ + fee, war lists, surrender negotiations and
//! 2-week peace treaties, mutual wars, defender allies and per-war statistics (`SO-3`).
//!
//! Persistent war rows live in `snap.wars`; negotiation / treaty / HQ bookkeeping lives in
//! `WAR_STATE`. War end conditions (finish timers, War HQ lost, defender no longer
//! war-eligible) are applied lazily by `sync_wars` at the start of every war RPC.

#![forbid(unsafe_code)]

#[cfg(test)]
use crate::domain::wars::unix_to_filetime;
use crate::domain::wars::{self, AllyNegotiationAction, MutualWarAcceptOutcome};
use crate::domain::DomainError;
use crate::router::ServerContext;
use eve_db::clock::WallFileTime;
use eve_db::{
    IskCents, PersistedNegKind as NegKind, PersistedNegStatus as NegStatus, WorldStateSnapshot,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::BTreeMap;

#[path = "social_wars_helpers.rs"]
pub(crate) mod social_wars_helpers;
use social_wars_helpers::{
    already_at_war, caller_corp_and_war_director, emit_mutual_wars_updated, emit_war_changed,
    is_ally_neg_active_at, is_valid_war_hq, is_war_participant_corp,
    killmail_entity_matches_war_owner_strict, neg_rows_for_caller, opt_unix_to_filetime_py,
    resolve_entity_alliance_id, resolve_war_stat_id, rpc_err, same_alliance, sync_wars,
    unix_to_wall_filetime, wall_ft_py, war_crowset, war_eligible, war_row, NEG_COLUMNS,
    WAR_COLUMNS, WAR_DECLARATION_FEE_ISK, WAR_TIMER_SECS,
};

struct WarKill {
    kill_id: i64,
    war_attacker_id: i64,
    war_victim_id: i64,
    attacker_is_aggressor: bool,
    attacker_char: i64,
    attacker_corp: i64,
    attacker_alliance: Option<i64>,
    attacker_ship_type_id: Option<u32>,
    victim_char: i64,
    victim_corp: i64,
    victim_alliance: Option<i64>,
    victim_ship_type_id: u32,
    kill_time_unix: u64,
    group_id: u32,
    isk: f64,
}

struct WarKillsSummary {
    aggressor_corp_id: i64,
    defender_corp_id: i64,
    ally_corp_ids: Vec<i64>,
    kills: Vec<WarKill>,
}

/// Per-war kills DERIVED from `war_kills_index` (plus any raw unindexed killmail inserts):
/// a killmail counts towards a war when its timestamp is nonzero and within `[war_started_unix,
/// finish_at_unix]` (honoring the 24h non-mutual declaration warmup) and opposite war sides
/// (including active accepted defender allies) are involved.
fn war_kills_in_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    war_id: i64,
) -> Option<WarKillsSummary> {
    let w = snap.wars.get(&war_id)?;
    let (agg, def) = (w.aggressor_corp_id, w.defender_corp_id);
    let now = ctx.now_unix();
    let finish_at = snap.war_state.wars.get(&war_id).and_then(|m| m.finish_at_unix);
    let min_started = wars::war_started_unix(w);
    let accepted_allies: Vec<&eve_db::PersistedWarNegotiation> = snap
        .war_state
        .negotiations
        .iter()
        .filter(|n| {
            n.war_id == war_id && n.kind == NegKind::Ally && n.status == NegStatus::Accepted
        })
        .collect();
    let is_agg_side = |cid: i64, all: Option<i64>, allow_fallback: bool| {
        killmail_entity_matches_war_owner_strict(snap, cid, all, allow_fallback, agg)
    };
    let is_def_side = |cid: i64, all: Option<i64>, allow_fallback: bool, ts: u64| {
        killmail_entity_matches_war_owner_strict(snap, cid, all, allow_fallback, def)
            || accepted_allies.iter().any(|n| {
                is_ally_neg_active_at(n, ts)
                    && killmail_entity_matches_war_owner_strict(
                        snap,
                        cid,
                        all,
                        allow_fallback,
                        n.from_corp,
                    )
            })
    };
    let corp_of = |cid: i64, explicit: i64| {
        if explicit > 0 {
            explicit
        } else {
            snap.characters
                .get(&cid)
                .map(|c| c.corporation_id)
                .unwrap_or(0)
        }
    };
    let indexed_ids = snap.war_kills_index.get(&war_id);
    let mut candidate_ids: Vec<i64> = indexed_ids
        .map(|s| s.iter().copied().collect())
        .unwrap_or_default();
    for raw_id in snap
        .killmails
        .zero_corp_ids()
        .chain(snap.killmails.raw_war_unindexed())
    {
        if !indexed_ids.is_some_and(|s| s.contains(&raw_id)) {
            candidate_ids.push(raw_id);
        }
    }
    candidate_ids.sort_unstable();
    candidate_ids.dedup();
    let kills: Vec<WarKill> = candidate_ids
        .into_iter()
        .filter_map(|kill_id| {
            let km = snap.killmails.get(&kill_id)?;
            if km.killed_unix == 0
                || km.killed_unix < min_started
                || finish_at.is_some_and(|fin| km.killed_unix > fin)
            {
                return None;
            }
            let allow_fallback = !km.affiliations_stamped;
            let a = corp_of(km.attacker_character_id, km.attacker_corp_id);
            let v = corp_of(km.victim_character_id, km.victim_corp_id);
            let a_all = km
                .attacker_alliance_id
                .filter(|&id| id > 0)
                .or_else(|| allow_fallback.then(|| resolve_entity_alliance_id(snap, a)).flatten());
            let v_all = km
                .victim_alliance_id
                .filter(|&id| id > 0)
                .or_else(|| allow_fallback.then(|| resolve_entity_alliance_id(snap, v)).flatten());
            let agg_att = is_agg_side(a, a_all, allow_fallback);
            let agg_vic = is_agg_side(v, v_all, allow_fallback);
            let def_att = is_def_side(a, a_all, allow_fallback, km.killed_unix);
            let def_vic = is_def_side(v, v_all, allow_fallback, km.killed_unix);
            let attacker_is_aggressor = agg_att && !agg_vic && def_vic && !def_att;
            let defender_is_aggressor_killer = def_att && !def_vic && agg_vic && !agg_att;
            (attacker_is_aggressor || defender_is_aggressor_killer).then(|| {
                let (war_attacker_id, war_victim_id) =
                    if attacker_is_aggressor { (agg, def) } else { (def, agg) };
                let attacker_ship_type_id = snap
                    .combat_crimewatch_state
                    .detailed_killmails
                    .get(&km.kill_id)
                    .and_then(|detail| {
                        detail
                            .attackers
                            .iter()
                            .find(|att| att.final_blow)
                            .or_else(|| detail.attackers.first())
                            .map(|att| att.ship_type_id)
                            .filter(|&tid| tid > 0)
                    });
                WarKill {
                    kill_id: km.kill_id,
                    war_attacker_id,
                    war_victim_id,
                    attacker_is_aggressor,
                    attacker_char: km.attacker_character_id,
                    attacker_corp: if a > 0 { a } else { war_attacker_id },
                    attacker_alliance: a_all,
                    attacker_ship_type_id,
                    victim_char: km.victim_character_id,
                    victim_corp: if v > 0 { v } else { war_victim_id },
                    victim_alliance: v_all,
                    victim_ship_type_id: km.ship_type_id,
                    kill_time_unix: km.killed_unix,
                    group_id: ctx
                        .sde
                        .types
                        .get(&km.ship_type_id)
                        .map(|t| t.group_id)
                        .unwrap_or(0),
                    isk: km.total_value_isk,
                }
            })
        })
        .collect();
    let ally_ids = accepted_allies
        .into_iter()
        .filter(|n| is_ally_neg_active_at(n, now))
        .map(|n| n.from_corp)
        .collect();
    Some(WarKillsSummary {
        aggressor_corp_id: agg,
        defender_corp_id: def,
        ally_corp_ids: ally_ids,
        kills,
    })
}

fn war_kills(ctx: &ServerContext, war_id: i64) -> Option<WarKillsSummary> {
    ctx.db.with_snapshot(|snap| war_kills_in_snap(ctx, snap, war_id))
}

/// Returns `true` when `corp_id` has executive authority for war side `side_id`
/// (either directly owning `side_id` or serving as `executor_corp_id` of alliance `side_id`).
fn handle_war_registry_unbind(
    ctx: &ServerContext,
    session: &SessionState,
    bound_id_opt: Option<i64>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let bound_id = bound_id_opt.unwrap_or(0) as u64;
    if bound_id > 0 {
        if let Err(e) = ctx.release_bound_object(session, bound_id) {
            return Some(Err(e));
        }
    }
    Some(Ok(PyRep::None))
}

fn corp_role_denied(msg: &'static str) -> BridgeRpcError {
    BridgeRpcError {
        code: "CorpRoleDenied".into(),
        message: msg.into(),
        client_error: None,
    }
}

fn handle_set_mutual_war_invites_blocked(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    now: u64,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let blocked = matches!(args.first(), Some(PyRep::Bool(true)) | Some(PyRep::Integer(1)));
    if let Err(e) = ctx.db.try_with_mut_snapshot(|snap| {
        let (my_corp, has_war_director_role) =
            caller_corp_and_war_director(snap, session, char_id, now);
        if !has_war_director_role {
            return Err(corp_role_denied(
                "Changing mutual war invite settings requires CEO or Director role",
            ));
        }
        snap.war_state
            .blocked_mutual_invites
            .insert(my_corp, blocked);
        Ok(())
    }) {
        return Some(Err(e));
    }
    Some(Ok(PyRep::Bool(true)))
}

fn handle_war_stat_unbind(
    ctx: &ServerContext,
    session: &SessionState,
    bound_id_opt: Option<i64>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let bound_id = bound_id_opt.unwrap_or(0) as u64;
    if bound_id > 0 {
        if let Err(e) = ctx.release_bound_object(session, bound_id) {
            return Some(Err(e));
        }
    }
    Some(Ok(PyRep::None))
}

fn handle_war_stat_set_session_check(
    _ctx: &ServerContext,
    _session: &SessionState,
    _args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    // Session check registration for war statistic monitoring; returns None
    Some(Ok(PyRep::None))
}

/// Parses a Windows FILETIME scalar argument (rejecting raw Unix-second or sub-epoch values).
fn parse_war_filetime_unix(rep: &PyRep) -> Option<u64> {
    let raw = rep.as_i64()?;
    WallFileTime::from_ticks(raw).to_unix_secs_floor()
}

/// Validated GM war mutation parsed before acquiring the snapshot write lock.
enum WarGmOp {
    JoinDefender {
        war_id: i64,
        ally_id: i64,
    },
    ActivateDefender {
        war_id: i64,
        ally_id: Option<i64>,
    },
    DeactivateDefender {
        war_id: i64,
        ally_id: Option<i64>,
    },
    ExtendAllyContract {
        war_id: i64,
        ally_id: i64,
        expires_unix: u64,
    },
    SetDeclareTime {
        war_id: i64,
        declared_unix: u64,
    },
    SetWarFinishTime {
        war_id: i64,
        finish_unix: Option<u64>,
    },
}

impl WarGmOp {
    fn parse(method: &str, params: &[PyRep]) -> Option<Result<Self, BridgeRpcError>> {
        if !matches!(
            method,
            "GMJoinDefender"
                | "GMActivateDefender"
                | "GMDeactivateDefender"
                | "GMExtendAllyContract"
                | "GMSetDeclareTime"
                | "GMSetWarFinishTime"
        ) {
            return None;
        }
        let invalid = |msg: String| rpc_err(DomainError::invalid_input("InvalidArgument", msg));
        let Some(war_id) = params.first().and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
            return Some(Err(invalid(format!(
                "warRegistry.{method} requires positive warID"
            ))));
        };
        let second = params.get(1);
        let third = params.get(2);
        let op = match method {
            "GMJoinDefender" => {
                // Client passes `(warID, entityID, session.allianceid)`; effective time is always
                // the server clock `now` rather than interpreting arg 3 as a timestamp.
                let Some(ally_id) = second.and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
                    return Some(Err(invalid(
                        "GMJoinDefender requires positive allyID".to_owned(),
                    )));
                };
                Self::JoinDefender { war_id, ally_id }
            }
            "GMActivateDefender" => {
                let ally_id = match second {
                    Some(PyRep::None) | None => None,
                    Some(rep) => match rep.as_i64().filter(|&id| id > 0) {
                        Some(id) => Some(id),
                        None => {
                            return Some(Err(invalid(
                                "GMActivateDefender allyID must be a positive integer".to_owned(),
                            )));
                        }
                    },
                };
                Self::ActivateDefender { war_id, ally_id }
            }
            "GMDeactivateDefender" => {
                let ally_id = match second {
                    Some(PyRep::None) | None => None,
                    Some(rep) => match rep.as_i64().filter(|&id| id > 0) {
                        Some(id) => Some(id),
                        None => {
                            return Some(Err(invalid(
                                "GMDeactivateDefender allyID must be a positive integer".to_owned(),
                            )));
                        }
                    },
                };
                Self::DeactivateDefender { war_id, ally_id }
            }
            "GMExtendAllyContract" => {
                let Some(ally_id) = second.and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
                    return Some(Err(invalid(
                        "GMExtendAllyContract requires positive allyID".to_owned(),
                    )));
                };
                let Some(expires_unix) = third.and_then(parse_war_filetime_unix).filter(|&v| v > 0)
                else {
                    return Some(Err(invalid(
                        "GMExtendAllyContract requires a positive FILETIME expiry timestamp"
                            .to_owned(),
                    )));
                };
                Self::ExtendAllyContract {
                    war_id,
                    ally_id,
                    expires_unix,
                }
            }
            "GMSetDeclareTime" => {
                let Some(declared_unix) = second.and_then(parse_war_filetime_unix) else {
                    return Some(Err(invalid(
                        "GMSetDeclareTime requires a valid Windows FILETIME timestamp".to_owned(),
                    )));
                };
                Self::SetDeclareTime {
                    war_id,
                    declared_unix,
                }
            }
            "GMSetWarFinishTime" => {
                let finish_unix = match second {
                    Some(PyRep::None) => None,
                    Some(rep) => match parse_war_filetime_unix(rep) {
                        Some(ts) => Some(ts),
                        None => {
                            return Some(Err(invalid(
                                "GMSetWarFinishTime requires a valid Windows FILETIME timestamp or None"
                                    .to_owned(),
                            )));
                        }
                    },
                    None => {
                        return Some(Err(invalid(
                            "GMSetWarFinishTime requires timeFinished or None".to_owned(),
                        )));
                    }
                };
                Self::SetWarFinishTime {
                    war_id,
                    finish_unix,
                }
            }
            _ => return None,
        };
        Some(Ok(op))
    }

    const fn war_id(&self) -> i64 {
        match *self {
            Self::JoinDefender { war_id, .. }
            | Self::ActivateDefender { war_id, .. }
            | Self::DeactivateDefender { war_id, .. }
            | Self::ExtendAllyContract { war_id, .. }
            | Self::SetDeclareTime { war_id, .. }
            | Self::SetWarFinishTime { war_id, .. } => war_id,
        }
    }
}

fn handle_war_registry_gm_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    params: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Err(e) = ServerContext::require_senior_gm_role(session, "warRegistry", method) {
        return Some(Err(e));
    }
    let op = match WarGmOp::parse(method, params)? {
        Ok(op) => op,
        Err(e) => return Some(Err(e)),
    };
    let war_id = op.war_id();
    let now = ctx.now_unix();
    let res = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<Vec<(&'static str, PyRep, PyRep)>, BridgeRpcError> {
            let Some(war) = snap.wars.get(&war_id).cloned() else {
                return Err(rpc_err(DomainError::not_found(
                    "WarNotFound",
                    format!("War {war_id} not found"),
                )));
            };
            match op {
                WarGmOp::JoinDefender { ally_id, .. } => {
                    let ally_rec =
                        wars::war_ally_record_for_entity(snap, &war, ally_id).map_err(rpc_err)?;
                    let prev_open = wars::gm_join_defender(snap, war_id, ally_id, ally_rec, now);
                    Ok(vec![
                        ("allyID", PyRep::None, PyRep::Integer(ally_id)),
                        ("openForAllies", PyRep::Bool(prev_open), PyRep::Bool(true)),
                    ])
                }
                WarGmOp::ActivateDefender { ally_id, .. } => {
                    let ally_target = match ally_id {
                        None => None,
                        Some(aid) => Some((
                            aid,
                            wars::war_ally_record_for_entity(snap, &war, aid).map_err(rpc_err)?,
                        )),
                    };
                    let (prev_active, prev_open) =
                        wars::gm_activate_defender(snap, war_id, ally_target, now)
                            .map_err(rpc_err)?;
                    Ok(vec![
                        ("active", PyRep::Bool(prev_active), PyRep::Bool(true)),
                        ("openForAllies", PyRep::Bool(prev_open), PyRep::Bool(true)),
                    ])
                }
                WarGmOp::DeactivateDefender { ally_id, .. } => {
                    match wars::gm_deactivate_defender(snap, war_id, ally_id).map_err(rpc_err)? {
                        None => Ok(vec![(
                            "allyID",
                            ally_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                            PyRep::None,
                        )]),
                        Some(prev_open) => Ok(vec![(
                            "openForAllies",
                            PyRep::Bool(prev_open),
                            PyRep::Bool(false),
                        )]),
                    }
                }
                WarGmOp::ExtendAllyContract {
                    ally_id,
                    expires_unix,
                    ..
                } => {
                    wars::gm_extend_ally_contract(snap, war_id, ally_id, expires_unix, now)
                        .map_err(rpc_err)?;
                    Ok(vec![(
                        "allyID",
                        PyRep::Integer(ally_id),
                        PyRep::Integer(ally_id),
                    )])
                }
                WarGmOp::SetDeclareTime { declared_unix, .. } => {
                    let upd =
                        wars::set_declare_time(snap, war_id, declared_unix).map_err(rpc_err)?;
                    Ok(vec![
                        (
                            "timeDeclared",
                            wall_ft_py(unix_to_wall_filetime(upd.prev_declared_unix)),
                            wall_ft_py(unix_to_wall_filetime(declared_unix)),
                        ),
                        (
                            "timeStarted",
                            wall_ft_py(unix_to_wall_filetime(upd.prev_started_unix)),
                            wall_ft_py(unix_to_wall_filetime(upd.new_started_unix)),
                        ),
                    ])
                }
                WarGmOp::SetWarFinishTime { finish_unix, .. } => {
                    let prev_finish =
                        wars::set_finish_time(snap, war_id, finish_unix, now).map_err(rpc_err)?;
                    Ok(vec![(
                        "timeFinished",
                        opt_unix_to_filetime_py(prev_finish),
                        opt_unix_to_filetime_py(finish_unix),
                    )])
                }
            }
        },
    );
    match res {
        Ok(changes) => {
            emit_war_changed(ctx, war_id, changes);
            Some(Ok(PyRep::Bool(true)))
        }
        Err(e) => Some(Err(e)),
    }
}

pub(super) fn handle_wars(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    bound_obj_id: Option<i64>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let is_war_rpc = matches!(
        (service, method),
        ("corpRegistry", "DeclareWarAgainst")
            | ("warRegistry", _)
            | ("warsInfoMgr", _)
            | ("warStatisticMgr", _)
            | ("peaceTreatyMgr", "GetPeaceTreatiesForSession")
            | ("mutualWarInviteMgr", _)
    );
    if !is_war_rpc {
        return None;
    }
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let arg_i64 = |i: usize| args.get(i).and_then(|a| a.as_i64());
    match (service, method) {
        (
            "warRegistry",
            "GMActivateDefender"
            | "GMDeactivateDefender"
            | "GMExtendAllyContract"
            | "GMJoinDefender"
            | "GMSetDeclareTime"
            | "GMSetWarFinishTime",
        ) => {
            return handle_war_registry_gm_rpc(ctx, session, method, args);
        }
        ("warStatisticMgr", "Bind") => {
            let object_id = arg_i64(0).unwrap_or(0);
            return match ctx.bind_object(session, "warStatisticMgr", object_id) {
                Ok(bound_id) => Some(Ok(PyRep::Integer(bound_id as i64))),
                Err(e) => Some(Err(e)),
            };
        }
        _ => {}
    }
    let my_corp = ctx.db.with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.corporation_id)).unwrap_or(0);
    let now = ctx.now_unix();
    sync_wars(ctx);

    match (service, method) {
        ("corpRegistry", "DeclareWarAgainst") | ("warRegistry", "DeclareWarAgainst") => {
            let defender = arg_i64(0).unwrap_or(0);
            let hq_arg = arg_i64(1);
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let my_corp = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .or(session.corporation_id)
                    .unwrap_or(0);
                let treaty = snap.war_state.peace_treaties.iter().any(|t| {
                    t.expiry_unix > now
                        && ((t.corp_a == my_corp && t.corp_b == defender)
                            || (t.corp_a == defender && t.corp_b == my_corp))
                });
                if treaty {
                    return Err(rpc_err(DomainError::conflict(
                        "PeaceTreatyActive",
                        "An active 2-week peace treaty prevents redeclaring war",
                    )));
                }
                let Some(agg) = snap.corporations.get(&my_corp) else {
                    return Err(rpc_err(DomainError::forbidden(
                        "NpcCorporationCannotDeclareWar",
                        "Only player corporations can declare war",
                    )));
                };
                if agg.ceo_id != char_id {
                    return Err(rpc_err(DomainError::forbidden(
                        "CeoRoleRequired",
                        "Only the corporation CEO can declare war",
                    )));
                }
                if defender == my_corp
                    || !snap.corporations.contains_key(&defender)
                    || same_alliance(snap, my_corp, defender)
                {
                    return Err(rpc_err(DomainError::invalid_input(
                        "InvalidWarTarget",
                        format!("Corporation {defender} is not a valid war target"),
                    )));
                }
                if already_at_war(snap, my_corp, defender) {
                    return Err(rpc_err(DomainError::conflict(
                        "AlreadyAtWar",
                        "These corporations are already at war",
                    )));
                }
                let owned_ok = |s: &&eve_db::UpwellStructureRecord| {
                    is_valid_war_hq(ctx, snap, my_corp, s)
                };
                let hq = match hq_arg {
                    Some(id) => snap.structures.get(&id).filter(owned_ok).map(|s| s.structure_id),
                    // No explicit War HQ: use the attacker's lowest-ID eligible structure.
                    None => snap.structures.values().filter(owned_ok).map(|s| s.structure_id).min(),
                };
                let Some(hq) = hq else {
                    return Err(rpc_err(DomainError::conflict(
                        "WarHqRequired",
                        "Declaring war requires a War HQ structure owned by the attacking corporation",
                    )));
                };
                if !war_eligible(snap, defender) {
                    return Err(rpc_err(DomainError::conflict(
                        "DefenderNotWarEligible",
                        format!("Corporation {defender} owns no structures and is not war-eligible"),
                    )));
                }
                let war_id = wars::declare_war(
                    snap,
                    my_corp,
                    defender,
                    hq,
                    now,
                    IskCents::from_isk(WAR_DECLARATION_FEE_ISK),
                )
                .map_err(rpc_err)?;
                Ok((war_id, hq, my_corp))
            });
            let (war_id, hq, tx_corp) = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            emit_war_changed(
                ctx,
                war_id,
                vec![
                    ("warID", PyRep::None, PyRep::Integer(war_id)),
                    ("declaredByID", PyRep::None, PyRep::Integer(tx_corp)),
                    ("againstID", PyRep::None, PyRep::Integer(defender)),
                ],
            );
            Some(Ok(PyRep::keyval([
                ("warID", PyRep::Integer(war_id)),
                ("declaredByID", PyRep::Integer(tx_corp)),
                ("againstID", PyRep::Integer(defender)),
                ("warHQ", PyRep::Integer(hq)),
                ("timeDeclared", wall_ft_py(unix_to_wall_filetime(now))),
                ("timeStarted", wall_ft_py(unix_to_wall_filetime(now + WAR_TIMER_SECS))),
                ("billCost", PyRep::Real(WAR_DECLARATION_FEE_ISK as f64)),
            ])))
        }

        ("warRegistry", "GetWars") => {
            let filter = arg_i64(0).unwrap_or(my_corp);
            let mut rows: Vec<(i64, Vec<PyRep>)> = ctx.db.with_snapshot(|snap| {
                snap.wars
                    .values()
                    .filter(|w| w.aggressor_corp_id == filter || w.defender_corp_id == filter)
                    .map(|w| {
                        let meta = snap.war_state.wars.get(&w.war_id).cloned().unwrap_or_default();
                        (w.war_id, war_row(w, &meta, now))
                    })
                    .collect()
            });
            rows.sort_by_key(|r| r.0);
            // The bound `warRegistry` moniker answers `{warID: war}`: `war_cso.GetWars`
            // passes it to `PopulateCacheAndCleanupWars`, which iterates `wars.itervalues()`
            // (`eve/client/script/ui/services/wars/war_cso.pyj:128-138`).
            Some(Ok(PyRep::Dict(
                rows.into_iter()
                    .map(|(id, row)| (PyRep::Integer(id), PyRep::keyval(WAR_COLUMNS.iter().copied().zip(row))))
                    .collect(),
            )))
        }

        // parity: rpc:warsInfoMgr.GetWarsByOwnerID
        // parity: rpc:warsInfoMgr.GetWarsByOwners
        ("warsInfoMgr", "GetWarsByOwnerID") | ("warsInfoMgr", "GetWarsByOwners") => {
            let filter = arg_i64(0).unwrap_or(my_corp);
            let owner_list: Vec<i64> = match args.first() {
                Some(PyRep::List(items)) => items.iter().filter_map(|it| it.as_i64()).collect(),
                _ => vec![filter],
            };
            let mut rows: Vec<(i64, Vec<PyRep>)> = ctx.db.with_snapshot(|snap| {
                snap.wars
                    .values()
                    .filter(|w| owner_list.contains(&w.aggressor_corp_id) || owner_list.contains(&w.defender_corp_id))
                    .map(|w| {
                        let meta = snap.war_state.wars.get(&w.war_id).cloned().unwrap_or_default();
                        (w.war_id, war_row(w, &meta, now))
                    })
                    .collect()
            });
            rows.sort_by_key(|r| r.0);
            let raw_rows: Vec<Vec<PyRep>> = rows.into_iter().map(|r| r.1).collect();
            if method == "GetWarsByOwnerID" {
                Some(Ok(war_crowset(raw_rows)))
            } else {
                Some(Ok(PyRep::rowset(WAR_COLUMNS.to_vec(), raw_rows)))
            }
        }

        // parity: rpc:warsInfoMgr.GetTop50
        ("warsInfoMgr", "GetTop50") => {
            let mut rows: Vec<(i64, usize, u64, Vec<PyRep>)> = ctx.db.with_snapshot(|snap| {
                snap.wars
                    .values()
                    .filter(|w| w.active)
                    .map(|w| {
                        let meta = snap.war_state.wars.get(&w.war_id).cloned().unwrap_or_default();
                        let (k_cnt, k_isk) = war_kills_in_snap(ctx, snap, w.war_id)
                            .map(|summary| {
                                (
                                    summary.kills.len(),
                                    summary.kills.iter().map(|k| k.isk).sum::<f64>().to_bits(),
                                )
                            })
                            .unwrap_or((0, 0));
                        (w.war_id, k_cnt, k_isk, war_row(w, &meta, now))
                    })
                    .collect()
            });
            rows.sort_by_key(|r| (std::cmp::Reverse(r.1), std::cmp::Reverse(r.2), r.0));
            rows.truncate(50);
            Some(Ok(PyRep::rowset(WAR_COLUMNS.to_vec(), rows.into_iter().map(|r| r.3).collect())))
        }

        // parity: rpc:warsInfoMgr.GetWarsRequiringAssistance
        ("warsInfoMgr", "GetWarsRequiringAssistance") => {
            let mut rows: Vec<(i64, Vec<PyRep>)> = ctx.db.with_snapshot(|snap| {
                snap.wars
                    .values()
                    .filter_map(|w| {
                        let meta = snap.war_state.wars.get(&w.war_id).cloned().unwrap_or_default();
                        if w.active && meta.open_for_allies {
                            Some((w.war_id, war_row(w, &meta, now)))
                        } else {
                            None
                        }
                    })
                    .collect()
            });
            rows.sort_by_key(|r| r.0);
            Some(Ok(PyRep::rowset(WAR_COLUMNS.to_vec(), rows.into_iter().map(|r| r.1).collect())))
        }

        // parity: rpc:warsInfoMgr.GetWarsForStructure
        ("warsInfoMgr", "GetWarsForStructure") => {
            let structure_id = arg_i64(0).unwrap_or(0);
            let mut rows: Vec<(i64, Vec<PyRep>)> = ctx.db.with_snapshot(|snap| {
                snap.wars
                    .values()
                    .filter_map(|w| {
                        let meta = snap.war_state.wars.get(&w.war_id).cloned().unwrap_or_default();
                        if meta.war_hq_id == Some(structure_id) {
                            Some((w.war_id, war_row(w, &meta, now)))
                        } else {
                            None
                        }
                    })
                    .collect()
            });
            rows.sort_by_key(|r| r.0);
            Some(Ok(PyRep::rowset(WAR_COLUMNS.to_vec(), rows.into_iter().map(|r| r.1).collect())))
        }

        ("warRegistry", "Bind") => {
            let object_id = arg_i64(0).unwrap_or(my_corp);
            match ctx.bind_object(session, "warRegistry", object_id) {
                Ok(bound_id) => Some(Ok(PyRep::Integer(bound_id as i64))),
                Err(e) => Some(Err(e)),
            }
        }

        ("warRegistry", "UnBind") => handle_war_registry_unbind(ctx, session, arg_i64(0)),
        ("warRegistry", "Unbind") => handle_war_registry_unbind(ctx, session, arg_i64(0)),

        ("warRegistry", "timeDeclared") => {
            let war_id = arg_i64(0).filter(|&id| id > 0).or_else(|| {
                ctx.db.with_snapshot(|snap| {
                    snap.wars.values().find(|w| w.aggressor_corp_id == my_corp || w.defender_corp_id == my_corp).map(|w| w.war_id)
                })
            });
            let Some(wid) = war_id else {
                return Some(Err(BridgeRpcError::new("WarNotFound", "War not specified or not found")));
            };
            let Some(w) = ctx.db.with_snapshot(|snap| snap.wars.get(&wid).cloned()) else {
                return Some(Err(BridgeRpcError::new("WarNotFound", format!("War {wid} not found"))));
            };
            Some(Ok(wall_ft_py(unix_to_wall_filetime(w.started_unix))))
        }

        ("warRegistry", "timeStarted") => {
            let war_id = arg_i64(0).filter(|&id| id > 0).or_else(|| {
                ctx.db.with_snapshot(|snap| {
                    snap.wars.values().find(|w| w.aggressor_corp_id == my_corp || w.defender_corp_id == my_corp).map(|w| w.war_id)
                })
            });
            let Some(wid) = war_id else {
                return Some(Err(BridgeRpcError::new("WarNotFound", "War not specified or not found")));
            };
            let Some(w) = ctx.db.with_snapshot(|snap| snap.wars.get(&wid).cloned()) else {
                return Some(Err(BridgeRpcError::new("WarNotFound", format!("War {wid} not found"))));
            };
            Some(Ok(wall_ft_py(unix_to_wall_filetime(wars::war_started_unix(&w)))))
        }

        ("warRegistry", "timeFinished") => {
            let war_id = arg_i64(0).filter(|&id| id > 0).or_else(|| {
                ctx.db.with_snapshot(|snap| {
                    snap.wars.values().find(|w| w.aggressor_corp_id == my_corp || w.defender_corp_id == my_corp).map(|w| w.war_id)
                })
            });
            let Some(wid) = war_id else {
                return Some(Err(BridgeRpcError::new("WarNotFound", "War not specified or not found")));
            };
            let Some(meta) = ctx.db.with_snapshot(|snap| {
                let _w = snap.wars.get(&wid)?;
                Some(snap.war_state.wars.get(&wid).cloned().unwrap_or_default())
            }) else {
                return Some(Err(BridgeRpcError::new("WarNotFound", format!("War {wid} not found"))));
            };
            Some(Ok(opt_unix_to_filetime_py(meta.finish_at_unix)))
        }

        ("warsInfoMgr", "GetPublicWarInfo") => {
            let war_id = arg_i64(0).unwrap_or(0);
            let Some((w, meta)) = ctx.db.with_snapshot(|snap| {
                let w = snap.wars.get(&war_id).cloned()?;
                let meta = snap.war_state.wars.get(&war_id).cloned().unwrap_or_default();
                Some((w, meta))
            }) else {
                return Some(Err(BridgeRpcError::new("WarNotFound", format!("War {war_id} not found"))));
            };
            let row = war_row(&w, &meta, now);
            Some(Ok(PyRep::List(vec![PyRep::keyval(WAR_COLUMNS.iter().copied().zip(row))])))
        }

        ("warsInfoMgr" | "warRegistry", "CreateSurrenderNegotiation" | "CreateWarAllyOffer") => {
            let war_id = arg_i64(0).unwrap_or(0);
            let isk = args.get(1).and_then(|a| a.as_f64()).unwrap_or(0.0);
            let message = args.get(2).and_then(|a| a.as_str()).unwrap_or("").to_string();
            if !isk.is_finite() || isk < 0.0 {
                return Some(Err(BridgeRpcError::new("InvalidIskValue", "ISK value must be a non-negative number")));
            }
            let kind = if method == "CreateSurrenderNegotiation" {
                NegKind::Surrender
            } else {
                NegKind::Ally
            };
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "War negotiations require CEO or Director role",
                    ));
                }
                let id = wars::create_negotiation(
                    snap,
                    war_id,
                    kind,
                    my_corp,
                    IskCents::from_f64_isk(isk),
                    message.clone(),
                    now,
                )
                .map_err(rpc_err)?;
                Ok((id, my_corp))
            });
            let (id, tx_corp) = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(Ok(PyRep::keyval([
                ("negotiationID", PyRep::Integer(id)),
                ("warID", PyRep::Integer(war_id)),
                ("ownerID", PyRep::Integer(tx_corp)),
                ("iskValue", PyRep::Real(isk)),
                ("status", PyRep::String(NegStatus::Offered.as_str().into())),
            ])))
        }

        ("warsInfoMgr" | "warRegistry", "GetSurrenderNegotiations") => {
            Some(neg_rows_for_caller(ctx, arg_i64(0).unwrap_or(0), NegKind::Surrender, my_corp)
                .map(|rows| PyRep::rowset(NEG_COLUMNS.to_vec(), rows)))
        }
        ("warsInfoMgr" | "warRegistry", "GetAllyNegotiations") => {
            Some(neg_rows_for_caller(ctx, arg_i64(0).unwrap_or(0), NegKind::Ally, my_corp)
                .map(|rows| PyRep::rowset(NEG_COLUMNS.to_vec(), rows)))
        }
        ("warRegistry", "GetNegotiations") => {
            handle_get_negotiations(ctx, bound_obj_id, my_corp, args)
        }
        ("warRegistry", "GetWarNegotiation") => {
            let neg_id = arg_i64(0).unwrap_or(1);
            let wid_hint = bound_obj_id.unwrap_or(1);
            let res = ctx.db.with_snapshot(|snap| {
                let neg_opt = snap.war_state.negotiations.iter().find(|n| n.id == neg_id);
                let wid = neg_opt.map(|n| n.war_id).unwrap_or(wid_hint);
                let allowed = is_war_participant_corp(snap, wid, my_corp, now)
                    || neg_opt.is_some_and(|n| n.from_corp == my_corp);
                if !allowed {
                    return Err(BridgeRpcError {
                        code: "NotWarParticipant".into(),
                        message: "Only war participants or the negotiation offeror may inspect this negotiation".into(),
                        client_error: None,
                    });
                }
                let (agg, def) = snap
                    .wars
                    .get(&wid)
                    .map(|w| (w.aggressor_corp_id, w.defender_corp_id))
                    .unwrap_or((my_corp, my_corp));
                let (isk_val, desc, kind_id) = neg_opt
                    .map(|n| {
                        (
                            n.isk.to_wire_f64(),
                            n.message.clone(),
                            if n.kind == NegKind::Ally { 2 } else { 0 },
                        )
                    })
                    .unwrap_or((0.0, String::new(), 0));
                Ok(PyRep::keyval([
                    ("warNegotiationID", PyRep::Integer(neg_id)),
                    ("warID", PyRep::Integer(wid)),
                    ("declaredByID", PyRep::Integer(agg)),
                    ("againstID", PyRep::Integer(def)),
                    ("ownerID1", PyRep::Integer(agg)),
                    ("ownerID2", PyRep::Integer(def)),
                    ("iskValue", PyRep::Real(isk_val)),
                    ("description", PyRep::String(desc)),
                    ("warNegotiationTypeID", PyRep::Integer(kind_id)),
                ]))
            });
            Some(res)
        }

        ("warsInfoMgr" | "warRegistry", "AcceptSurrender" | "DeclineSurrender") => {
            let neg_id = arg_i64(0).unwrap_or(0);
            let accepting = method == "AcceptSurrender";
            let status = if accepting {
                NegStatus::Accepted
            } else {
                NegStatus::Declined
            };
            let outcome = match ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "Acting on war negotiations requires CEO or Director role",
                    ));
                }
                wars::resolve_surrender_negotiation(snap, neg_id, my_corp, accepting, now)
                    .map_err(rpc_err)
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut out = vec![
                ("negotiationID", PyRep::Integer(neg_id)),
                ("warID", PyRep::Integer(outcome.war_id)),
                ("status", PyRep::String(status.as_str().into())),
            ];
            if let Some((effective, expiry)) = outcome.timing {
                out.push(("timeFinished", wall_ft_py(unix_to_wall_filetime(effective))));
                out.push(("peaceTreatyExpiry", wall_ft_py(unix_to_wall_filetime(expiry))));
                emit_war_changed(
                    ctx,
                    outcome.war_id,
                    vec![(
                        "timeFinished",
                        PyRep::None,
                        wall_ft_py(unix_to_wall_filetime(effective)),
                    )],
                );
            } else {
                emit_war_changed(ctx, outcome.war_id, vec![]);
            }
            Some(Ok(PyRep::keyval(out)))
        }

        (
            "warsInfoMgr" | "warRegistry",
            "AcceptAllyNegotiation" | "DeclineAllyOffer" | "RetractWarAllyOffer",
        ) => {
            let neg_id = arg_i64(0).unwrap_or(0);
            let action = match method {
                "AcceptAllyNegotiation" => AllyNegotiationAction::Accept,
                "RetractWarAllyOffer" => AllyNegotiationAction::Retract,
                _ => AllyNegotiationAction::Decline,
            };
            let outcome = match ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "Acting on war negotiations requires CEO or Director role",
                    ));
                }
                wars::resolve_ally_negotiation(snap, neg_id, my_corp, action, now)
                    .map_err(rpc_err)
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut out = vec![
                ("negotiationID", PyRep::Integer(neg_id)),
                ("warID", PyRep::Integer(outcome.war_id)),
                ("status", PyRep::String(action.status_str().into())),
            ];
            if let Some(effective) = outcome.effective_unix {
                out.push(("allyID", PyRep::Integer(outcome.ally_id)));
                out.push(("timeStarted", wall_ft_py(unix_to_wall_filetime(effective))));
                emit_war_changed(
                    ctx,
                    outcome.war_id,
                    vec![("allyID", PyRep::None, PyRep::Integer(outcome.ally_id))],
                );
            }
            Some(Ok(PyRep::keyval(out)))
        }

        ("warsInfoMgr" | "warRegistry", "RetractMutualWar") => {
            let war_id = arg_i64(0).or(bound_obj_id).unwrap_or(0);
            let finish = match ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "Retracting mutual war requires CEO or Director role",
                    ));
                }
                wars::retract_mutual_war(snap, war_id, my_corp, now).map_err(rpc_err)
            }) {
                Ok(f) => f,
                Err(e) => return Some(Err(e)),
            };
            let finish_ft = wall_ft_py(unix_to_wall_filetime(finish));
            emit_war_changed(
                ctx,
                war_id,
                vec![("timeFinished", PyRep::None, finish_ft.clone())],
            );
            Some(Ok(PyRep::keyval([("warID", PyRep::Integer(war_id)), ("timeFinished", finish_ft)])))
        }

        ("warsInfoMgr" | "warRegistry", "SetOpenForAllies") => {
            let (war_id, open) = if service == "warRegistry" && args.len() == 1 {
                (
                    bound_obj_id.unwrap_or(1),
                    matches!(args.first(), Some(PyRep::Bool(true)) | Some(PyRep::Integer(1))),
                )
            } else {
                (
                    arg_i64(0).or(bound_obj_id).unwrap_or(0),
                    matches!(args.get(1), Some(PyRep::Bool(true)) | Some(PyRep::Integer(1))),
                )
            };
            let prev = match ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "Opening a war for allies requires CEO or Director role",
                    ));
                }
                wars::set_open_for_allies_checked(snap, war_id, my_corp, open).map_err(rpc_err)
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            emit_war_changed(
                ctx,
                war_id,
                vec![("openForAllies", PyRep::Bool(prev), PyRep::Bool(open))],
            );
            Some(Ok(PyRep::keyval([("warID", PyRep::Integer(war_id)), ("openForAllies", PyRep::Bool(open))])))
        }

        ("warsInfoMgr" | "warRegistry", "GetAllyRowsByWarID") => {
            let war_id = arg_i64(0).or(bound_obj_id).unwrap_or(0);
            let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
                snap.war_state
                    .negotiations
                    .iter()
                    .filter(|n| {
                        n.war_id == war_id
                            && n.kind == NegKind::Ally
                            && n.status == NegStatus::Accepted
                    })
                    .map(|n| {
                        let start = n.effective_unix.unwrap_or(now);
                        vec![
                            PyRep::Integer(n.from_corp),
                            wall_ft_py(unix_to_wall_filetime(start)),
                            PyRep::Real(n.isk.to_wire_f64()),
                            PyRep::Bool(is_ally_neg_active_at(n, now)),
                        ]
                    })
                    .collect()
            });
            Some(Ok(PyRep::rowset(vec!["allyID", "timeStarted", "iskValue", "active"], rows)))
        }

        ("peaceTreatyMgr", "GetPeaceTreatiesForSession") => {
            struct PeaceTreatyReply {
                war_id: i64,
                other_owner_id: i64,
                expiry_unix: u64,
            }
            impl PeaceTreatyReply {
                fn into_pyrep(self) -> PyRep {
                    PyRep::keyval([
                        ("warID", PyRep::Integer(self.war_id)),
                        ("otherOwnerID", PyRep::Integer(self.other_owner_id)),
                        (
                            "expiryDate",
                            wall_ft_py(unix_to_wall_filetime(self.expiry_unix)),
                        ),
                        ("peaceReason", PyRep::Integer(4)),
                    ])
                }
            }
            let (outgoing, incoming) = ctx.db.with_snapshot(|snap| {
                let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now);
                let (my_corp, my_alliance) = if actor.is_excluded {
                    (0, None)
                } else {
                    (actor.corp_id.max(0), actor.alliance_id)
                };
                let mut outgoing = Vec::new();
                let mut incoming = Vec::new();
                for t in &snap.war_state.peace_treaties {
                    if t.expiry_unix <= now {
                        continue;
                    }
                    let is_agg = t.corp_a == my_corp || Some(t.corp_a) == my_alliance;
                    let is_def = t.corp_b == my_corp || Some(t.corp_b) == my_alliance;
                    if !is_agg && !is_def {
                        continue;
                    }
                    let other_owner_id = if is_agg { t.corp_b } else { t.corp_a };
                    let entry = PeaceTreatyReply {
                        war_id: t.war_id,
                        other_owner_id,
                        expiry_unix: t.expiry_unix,
                    }
                    .into_pyrep();
                    if is_agg {
                        outgoing.push(entry);
                    } else {
                        incoming.push(entry);
                    }
                }
                (outgoing, incoming)
            });
            Some(Ok(PyRep::Tuple(vec![
                PyRep::List(outgoing),
                PyRep::List(incoming),
            ])))
        }

        ("mutualWarInviteMgr", "IsCorpInvitesBlockedPlayer") => {
            let target_corp = arg_i64(0).unwrap_or(my_corp);
            let blocked = ctx.db.with_snapshot(|snap| {
                snap.war_state
                    .blocked_mutual_invites
                    .get(&target_corp)
                    .copied()
                    .unwrap_or(false)
            });
            Some(Ok(PyRep::Bool(blocked)))
        }

        ("mutualWarInviteMgr", "SetInvitesBlockedByPlayer") => {
            handle_set_mutual_war_invites_blocked(ctx, session, char_id, now, args)
        }

        ("mutualWarInviteMgr", "SendInviteByPlayer") => {
            let to_corp = arg_i64(0).unwrap_or(0);
            let tx_corp = match ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "Sending mutual war invites requires CEO or Director role",
                    ));
                }
                let valid = snap.corporations.contains_key(&my_corp)
                    && snap.corporations.contains_key(&to_corp)
                    && to_corp != my_corp
                    && !same_alliance(snap, my_corp, to_corp);
                if !valid {
                    return Err(rpc_err(DomainError::invalid_input(
                        "InvalidWarTarget",
                        format!("Corporation {to_corp} cannot be invited to a mutual war"),
                    )));
                }
                if already_at_war(snap, my_corp, to_corp) {
                    return Err(rpc_err(DomainError::conflict(
                        "AlreadyAtWar",
                        "These corporations are already at war",
                    )));
                }
                if snap
                    .war_state
                    .blocked_mutual_invites
                    .get(&to_corp)
                    .copied()
                    .unwrap_or(false)
                {
                    return Err(rpc_err(DomainError::forbidden(
                        "CorpInvitesBlocked",
                        format!("Corporation {to_corp} has blocked mutual war invites"),
                    )));
                }
                snap.war_state
                    .mutual_invites
                    .insert((my_corp, to_corp), now);
                Ok(my_corp)
            }) {
                Ok(c) => c,
                Err(e) => return Some(Err(e)),
            };
            emit_mutual_wars_updated(ctx, char_id, tx_corp, to_corp);
            Some(Ok(PyRep::keyval([("fromID", PyRep::Integer(tx_corp)), ("toID", PyRep::Integer(to_corp)), ("sentDate", wall_ft_py(unix_to_wall_filetime(now)))])))
        }

        ("mutualWarInviteMgr", "GetPendingInvitesForSession") => {
            let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
                snap.war_state
                    .mutual_invites
                    .iter()
                    .filter(|(&(f, t), _)| f == my_corp || t == my_corp)
                    .map(|(&(f, t), &ts)| {
                        vec![
                            PyRep::Integer(f),
                            PyRep::Integer(t),
                            wall_ft_py(unix_to_wall_filetime(ts)),
                        ]
                    })
                    .collect()
            });
            Some(Ok(PyRep::rowset(vec!["fromID", "toID", "sentDate"], rows)))
        }

        ("mutualWarInviteMgr", "WithdrawInviteByPlayer") => {
            let to_corp = arg_i64(0).unwrap_or(0);
            let (removed, tx_corp) = match ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "Withdrawing mutual war invites requires CEO or Director role",
                    ));
                }
                let removed = snap
                    .war_state
                    .mutual_invites
                    .remove(&(my_corp, to_corp))
                    .is_some();
                Ok((removed, my_corp))
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if removed {
                emit_mutual_wars_updated(ctx, char_id, tx_corp, to_corp);
            }
            Some(Ok(PyRep::Bool(removed)))
        }

        ("mutualWarInviteMgr", "RespondToInviteByPlayer") => {
            let from_corp = arg_i64(0).unwrap_or(0);
            let accept = match args.get(1) {
                Some(PyRep::Bool(b)) => *b,
                Some(PyRep::Integer(i)) => *i != 0,
                _ => false,
            };
            let tx_res = ctx.db.try_with_mut_snapshot(|snap| {
                let (my_corp, has_war_director_role) =
                    caller_corp_and_war_director(snap, session, char_id, now);
                if !has_war_director_role {
                    return Err(corp_role_denied(
                        "Responding to mutual war invites requires CEO or Director role",
                    ));
                }
                if !snap.war_state.mutual_invites.contains_key(&(from_corp, my_corp)) {
                    return Err(rpc_err(DomainError::not_found(
                        "MutualWarInviteNotFound",
                        format!("No pending mutual war invite from {from_corp}"),
                    )));
                }
                if !accept {
                    snap.war_state.mutual_invites.remove(&(from_corp, my_corp));
                    return Ok((None, my_corp));
                }
                let outcome = wars::accept_mutual_war_invite(snap, from_corp, my_corp, now)
                    .map_err(rpc_err)?;
                Ok((Some(outcome), my_corp))
            });
            let (war_id, tx_corp) = match tx_res {
                Ok((None, tx_corp)) => {
                    emit_mutual_wars_updated(ctx, char_id, tx_corp, from_corp);
                    return Some(Ok(PyRep::keyval([("accepted", PyRep::Bool(false)), ("warID", PyRep::None)])));
                }
                Ok((Some(MutualWarAcceptOutcome::Started { war_id }), tx_corp)) => (war_id, tx_corp),
                Ok((Some(MutualWarAcceptOutcome::RejectedSameAlliance), tx_corp)) => {
                    emit_mutual_wars_updated(ctx, char_id, tx_corp, from_corp);
                    return Some(Err(BridgeRpcError::new("InvalidWarTarget", "Corporations in the same alliance cannot enter a mutual war")));
                }
                Ok((Some(MutualWarAcceptOutcome::RejectedAlreadyAtWar), tx_corp)) => {
                    emit_mutual_wars_updated(ctx, char_id, tx_corp, from_corp);
                    return Some(Err(BridgeRpcError::new("AlreadyAtWar", "These corporations are already at war")));
                }
                Err(e) => return Some(Err(e)),
            };
            emit_mutual_wars_updated(ctx, char_id, tx_corp, from_corp);
            emit_war_changed(
                ctx,
                war_id,
                vec![
                    ("warID", PyRep::None, PyRep::Integer(war_id)),
                    ("declaredByID", PyRep::None, PyRep::Integer(from_corp)),
                    ("againstID", PyRep::None, PyRep::Integer(tx_corp)),
                    ("mutual", PyRep::None, PyRep::Bool(true)),
                ],
            );
            Some(Ok(PyRep::keyval([("accepted", PyRep::Bool(true)), ("warID", PyRep::Integer(war_id)), ("mutual", PyRep::Bool(true))])))
        }

        ("warStatisticMgr", "UnBind") => handle_war_stat_unbind(ctx, session, arg_i64(0)),
        ("warStatisticMgr", "Unbind") => handle_war_stat_unbind(ctx, session, arg_i64(0)),

        ("warStatisticMgr", "SetSessionCheck") => {
            handle_war_stat_set_session_check(ctx, session, args)
        }

        ("warStatisticMgr", "GetBaseInfo") => {
            let war_id = resolve_war_stat_id(ctx, session, arg_i64(0), bound_obj_id, my_corp);
            let Some(WarKillsSummary {
                aggressor_corp_id: agg_id,
                defender_corp_id: def_id,
                ally_corp_ids: allies,
                kills,
            }) = war_kills(ctx, war_id)
            else {
                return Some(Err(BridgeRpcError::new("WarNotFound", format!("War {war_id} not found"))));
            };
            let (mutual, open_for_allies, retracted_unix, war_hq, ally_windows) =
                ctx.db.with_snapshot(|snap| {
                    let mutual = snap.wars.get(&war_id).is_some_and(|w| w.mutual);
                    let meta = snap.war_state.wars.get(&war_id).cloned().unwrap_or_default();
                    let retracted_unix = snap
                        .war_lifecycle_meta
                        .get(&war_id)
                        .and_then(|lm| lm.retracted_unix);
                    let windows: Vec<(i64, u64, Option<u64>)> = allies
                        .iter()
                        .map(|&aid| {
                            let (started, finished) =
                                wars::ally_contract_window(snap, war_id, aid, now);
                            (aid, started, finished)
                        })
                        .collect();
                    (
                        mutual,
                        meta.open_for_allies,
                        retracted_unix,
                        meta.war_hq_id,
                        windows,
                    )
                });
            let (mut k_agg, mut k_def, mut isk_agg, mut isk_def) = (0i64, 0i64, 0.0f64, 0.0f64);
            for k in &kills {
                if k.attacker_is_aggressor {
                    k_agg += 1;
                    isk_agg += k.isk;
                } else {
                    k_def += 1;
                    isk_def += k.isk;
                }
            }
            let allies_dict = PyRep::Dict(
                ally_windows
                    .into_iter()
                    .map(|(aid, started, finished)| {
                        (
                            PyRep::Integer(aid),
                            PyRep::keyval([
                                ("allyID", PyRep::Integer(aid)),
                                ("timeStarted", wall_ft_py(unix_to_wall_filetime(started))),
                                ("timeFinished", opt_unix_to_filetime_py(finished)),
                            ]),
                        )
                    })
                    .collect(),
            );
            let war_kv = PyRep::keyval([
                ("warID", PyRep::Integer(war_id)),
                ("declaredByID", PyRep::Integer(agg_id)),
                ("againstID", PyRep::Integer(def_id)),
                ("mutual", PyRep::Bool(mutual)),
                ("openForAllies", PyRep::Bool(open_for_allies)),
                ("retracted", opt_unix_to_filetime_py(retracted_unix)),
                ("warHQ", war_hq.map(PyRep::Integer).unwrap_or(PyRep::None)),
                ("allies", allies_dict.clone()),
                ("killsForAggressor", PyRep::Integer(k_agg)),
                ("killsForDefender", PyRep::Integer(k_def)),
                ("iskDestroyedByAggressor", PyRep::Real(isk_agg)),
                ("iskDestroyedByDefender", PyRep::Real(isk_def)),
            ]);
            let ships_killed = PyRep::Dict(vec![
                (PyRep::Integer(agg_id), PyRep::Integer(k_agg)),
                (PyRep::Integer(def_id), PyRep::Integer(k_def)),
            ]);
            let isk_killed = PyRep::Dict(vec![
                (PyRep::Integer(agg_id), PyRep::Real(isk_agg)),
                (PyRep::Integer(def_id), PyRep::Real(isk_def)),
            ]);
            Some(Ok(PyRep::Tuple(vec![war_kv, ships_killed, isk_killed, allies_dict])))
        }

        ("warStatisticMgr", "GetKills") | ("warStatisticMgr", "GetKillsByGroup") => {
            handle_war_statistic_kills(ctx, session, method, bound_obj_id, my_corp, args)
        }

        ("warStatisticMgr", "GetKillMail") => {
            let Some(kill_id) = arg_i64(0) else {
                return Some(Err(BridgeRpcError::new("InvalidArgument", "GetKillMail requires killID")));
            };
            let requested_hash = args.get(1).and_then(|a| a.as_str());
            let km = match ctx.db.with_snapshot(|snap| {
                let Some(km) = snap.killmails.get(&kill_id).cloned() else {
                    return Err(BridgeRpcError {
                        code: "KillmailNotFound".into(),
                        message: format!("Killmail {kill_id} not found"),
                        client_error: None,
                    });
                };
                let kill_ts = if km.killed_unix > 0 { km.killed_unix } else { now };
                let expected_hash =
                    crate::services::combat_crimewatch::combat_wrecks_killmails::compute_killmail_esi_hash(
                        km.victim_character_id,
                        km.attacker_character_id,
                        km.ship_type_id,
                        kill_ts,
                    );
                crate::services::combat_crimewatch::combat_wrecks_killmails::authorize_killmail_read(
                    session,
                    char_id,
                    snap,
                    &expected_hash,
                    requested_hash,
                    kill_id,
                    km.victim_character_id,
                    km.victim_corp_id,
                    km.victim_alliance_id,
                    &[(km.attacker_character_id, km.attacker_corp_id, km.attacker_alliance_id)],
                    km.killed_unix,
                    !km.affiliations_stamped,
                )?;
                Ok(km)
            }) {
                Ok(km) => km,
                Err(e) => return Some(Err(e)),
            };
            Some(Ok(PyRep::keyval([
                ("killID", PyRep::Integer(km.kill_id)),
                ("victimCharacterID", PyRep::Integer(km.victim_character_id)),
                ("finalCharacterID", PyRep::Integer(km.attacker_character_id)),
                ("solarSystemID", PyRep::Integer(km.solar_system_id as i64)),
                ("victimShipTypeID", PyRep::Integer(km.ship_type_id as i64)),
                ("iskLost", PyRep::Real(km.total_value_isk)),
            ])))
        }

        _ => None,
    }
}

fn handle_get_negotiations(
    ctx: &ServerContext,
    bound_obj_id: Option<i64>,
    my_corp: i64,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let explicit_wid = args.first().and_then(|a| a.as_i64()).or_else(|| {
        bound_obj_id.filter(|bid| ctx.db.with_snapshot(|snap| snap.wars.contains_key(bid)))
    });
    let now_unix = ctx.now_unix();
    let rows = ctx.db.with_snapshot(|snap| {
        snap.war_state
            .negotiations
            .iter()
            .filter(|n| {
                let wid_ok = explicit_wid.is_none_or(|wid| n.war_id == wid);
                let visible = is_war_participant_corp(snap, n.war_id, my_corp, now_unix)
                    || (n.kind == NegKind::Ally && n.from_corp == my_corp);
                wid_ok && visible
            })
            .map(|n| {
                vec![
                    PyRep::Integer(n.id),
                    PyRep::Integer(n.war_id),
                    PyRep::Integer(n.from_corp),
                    PyRep::Real(n.isk.to_wire_f64()),
                    PyRep::String(n.message.clone()),
                    PyRep::String(n.status.as_str().into()),
                    opt_unix_to_filetime_py(n.effective_unix),
                ]
            })
            .collect()
    });
    Some(Ok(PyRep::rowset(NEG_COLUMNS.to_vec(), rows)))
}

fn handle_war_statistic_kills(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    bound_obj_id: Option<i64>,
    my_corp: i64,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let war_id = resolve_war_stat_id(
        ctx,
        session,
        args.first().and_then(|a| a.as_i64()),
        bound_obj_id,
        my_corp,
    );
    let Some(WarKillsSummary { kills, .. }) = war_kills(ctx, war_id) else {
        return Some(Err(BridgeRpcError {
            code: "WarNotFound".into(),
            message: format!("War {war_id} not found"),
            client_error: None,
        }));
    };
    if method == "GetKillsByGroup" {
        let mut by_grp: BTreeMap<u32, (i64, f64)> = BTreeMap::new();
        for k in &kills {
            let e = by_grp.entry(k.group_id).or_default();
            e.0 += 1;
            e.1 += k.isk;
        }
        let rows = by_grp
            .into_iter()
            .map(|(g, (n, isk))| vec![PyRep::Integer(g as i64), PyRep::Integer(n), PyRep::Real(isk)])
            .collect();
        return Some(Ok(PyRep::rowset(
            vec!["groupID", "kills", "iskDestroyed"],
            rows,
        )));
    }
    let rows = kills
        .into_iter()
        .map(|k| {
            vec![
                PyRep::Integer(k.kill_id),
                PyRep::Integer(war_id),
                PyRep::Integer(k.war_attacker_id),
                PyRep::Integer(k.war_victim_id),
                PyRep::Integer(k.group_id as i64),
                PyRep::Real(k.isk),
                PyRep::Integer(k.attacker_char),
                PyRep::Integer(k.attacker_corp),
                k.attacker_alliance.map(PyRep::Integer).unwrap_or(PyRep::None),
                k.attacker_ship_type_id
                    .map(|t| PyRep::Integer(i64::from(t)))
                    .unwrap_or(PyRep::None),
                PyRep::Integer(k.victim_char),
                PyRep::Integer(k.victim_corp),
                k.victim_alliance.map(PyRep::Integer).unwrap_or(PyRep::None),
                PyRep::Integer(k.victim_ship_type_id as i64),
                wall_ft_py(unix_to_wall_filetime(k.kill_time_unix)),
            ]
        })
        .collect();
    Some(Ok(PyRep::rowset(
        vec![
            "killID",
            "warID",
            "attackerCorpID",
            "victimCorpID",
            "groupID",
            "iskLost",
            "finalCharacterID",
            "finalCorporationID",
            "finalAllianceID",
            "finalShipTypeID",
            "victimCharacterID",
            "victimCorporationID",
            "victimAllianceID",
            "victimShipTypeID",
            "killTime",
        ],
        rows,
    )))
}

use crate::router::rpc_registry::{
    rpc_entry, rpc_entry_with_caller, RpcBoxFuture, RpcCallerClass, RpcDispatchHandler, RpcEntry,
};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a crate::router::BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    _kwargs: &'a std::collections::HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    let bound_obj_id = bound_entry.map(|b| b.object_id);
    Box::pin(async move { handle_wars(ctx, session, service, method, args, bound_obj_id) })
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("corpRegistry", "DeclareWarAgainst", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "DeclareWarAgainst", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "Bind", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "UnBind", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "Unbind", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "GetWars", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "timeDeclared", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "timeStarted", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "timeFinished", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "CreateSurrenderNegotiation", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "CreateWarAllyOffer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "GetSurrenderNegotiations", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "GetAllyNegotiations", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "GetNegotiations", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "GetWarNegotiation", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "AcceptSurrender", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "DeclineSurrender", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "AcceptAllyNegotiation", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "RetractWarAllyOffer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "DeclineAllyOffer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "RetractMutualWar", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "SetOpenForAllies", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warRegistry", "GetAllyRowsByWarID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry_with_caller("warRegistry", "GMJoinDefender", RpcCallerClass::SeniorGm, RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry_with_caller("warRegistry", "GMActivateDefender", RpcCallerClass::SeniorGm, RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry_with_caller("warRegistry", "GMDeactivateDefender", RpcCallerClass::SeniorGm, RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry_with_caller("warRegistry", "GMExtendAllyContract", RpcCallerClass::SeniorGm, RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry_with_caller("warRegistry", "GMSetDeclareTime", RpcCallerClass::SeniorGm, RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry_with_caller("warRegistry", "GMSetWarFinishTime", RpcCallerClass::SeniorGm, RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetWarsByOwnerID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetWarsByOwners", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetTop50", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetWarsRequiringAssistance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetWarsForStructure", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetPublicWarInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "CreateSurrenderNegotiation", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "CreateWarAllyOffer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetSurrenderNegotiations", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetAllyNegotiations", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "AcceptSurrender", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "DeclineSurrender", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "AcceptAllyNegotiation", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "RetractWarAllyOffer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "DeclineAllyOffer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "RetractMutualWar", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "SetOpenForAllies", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warsInfoMgr", "GetAllyRowsByWarID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "Bind", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "SetSessionCheck", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "UnBind", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "Unbind", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "GetBaseInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "GetKills", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "GetKillsByGroup", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("warStatisticMgr", "GetKillMail", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("peaceTreatyMgr", "GetPeaceTreatiesForSession", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("mutualWarInviteMgr", "IsCorpInvitesBlockedPlayer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("mutualWarInviteMgr", "SetInvitesBlockedByPlayer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("mutualWarInviteMgr", "SendInviteByPlayer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("mutualWarInviteMgr", "GetPendingInvitesForSession", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("mutualWarInviteMgr", "WithdrawInviteByPlayer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("mutualWarInviteMgr", "RespondToInviteByPlayer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "social_wars_tests.rs"]
mod social_wars_tests;

#[cfg(test)]
#[path = "social_wars_edges2_tests.rs"]
mod social_wars_edges2_tests;

