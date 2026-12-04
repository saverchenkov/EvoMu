//! `fitting_mgr_service` — `charFittingMgr`, `corpFittingMgr`, and `allianceFittingMgr` RPC handlers.

#![forbid(unsafe_code)]

use super::SavedFittingRecord;
use crate::router::{BoundObjectEntry, ServerContext};
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::TypeId;
use std::collections::HashMap;

/// V24 `appConst.COMMUNITY_FITTING_CORP = 1000282` (`Community Fittings` NPC corporation),
/// plus legacy curated community owner ID `1`.
const COMMUNITY_FITTING_CORP_ID: i64 = 1_000_282;
/// V24 `eve/common/lib/appConst.pyj::maxCharFittings`.
const MAX_CHAR_FITTINGS: usize = 500;
/// V24 `eve/common/lib/appConst.pyj::maxCorpFittings` and `maxAllianceFittings`.
const MAX_CORP_OR_ALLIANCE_FITTINGS: usize = 600;

pub(crate) fn is_community_fitting_owner(owner_id: i64) -> bool {
    owner_id == 1 || owner_id == COMMUNITY_FITTING_CORP_ID
}

fn can_manage_community_fittings(session: &SessionState) -> bool {
    session.has_gm_role() || (session.role & eve_machonet::service_roles::ROLE_CONTENT) != 0
}

fn community_role_denied(action_label: &str) -> BridgeRpcError {
    let msg = format!("{action_label} community fittings requires GM or Content role");
    BridgeRpcError::with_client_error(
        "AccessDenied",
        msg,
        eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
    )
}

fn has_corp_fitting_manager_role(actor: &eve_db::CorpActor) -> bool {
    // `ROLE_FITTING_MANAGER` (1 << 59) or `ROLE_DIRECTOR` / CEO.
    actor.is_director_or(eve_db::corp_roles::ROLE_FITTING_MANAGER)
}

fn deny_corp_fitting_role(
    actor: &eve_db::CorpActor,
    action: &str,
    message: impl Into<String>,
) -> BridgeRpcError {
    BridgeRpcError::insufficient_role_with_code(
        "CorpRoleDenied",
        eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_FITTING_MANAGER,
        actor.effective_roles,
        action,
        message,
    )
}

fn fitting_owner_mismatch() -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "FittingOwnerMismatch",
        "FittingOwnerMismatch",
        eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
    )
}

fn not_in_alliance_error() -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "NotInAlliance",
        "NotInAlliance",
        eve_proto::ClientError::user(eve_proto::UserErrorKey::AllianceNotFound),
    )
}

fn not_in_corporation_error() -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "NotInCorporation",
        "NotInCorporation",
        eve_proto::ClientError::user(eve_proto::UserErrorKey::CrpAccessDenied),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FittingScope {
    Character,
    Corporation,
    Alliance,
}

impl FittingScope {
    fn from_service(service: &str) -> Option<Self> {
        match service {
            "charFittingMgr" => Some(Self::Character),
            "corpFittingMgr" => Some(Self::Corporation),
            "allianceFittingMgr" => Some(Self::Alliance),
            _ => None,
        }
    }

    fn scope_noun(self) -> &'static str {
        match self {
            Self::Character => "character",
            Self::Corporation => "corporation",
            Self::Alliance => "alliance",
        }
    }
}

enum AuthorizedFittingTarget {
    Owner(i64),
    NpcCorpEmptyRead,
}

fn authorize_fitting_owner_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    session: &SessionState,
    scope: FittingScope,
    char_id: i64,
    owner_filter: Option<i64>,
    action_label: &str,
    is_read_only: bool,
    now_unix: u64,
) -> Result<AuthorizedFittingTarget, BridgeRpcError> {
    let explicit_owner = owner_filter.filter(|&oid| oid > 0);
    if scope == FittingScope::Character {
        let target_owner = explicit_owner.unwrap_or(char_id);
        if target_owner != char_id {
            return Err(fitting_owner_mismatch());
        }
        return Ok(AuthorizedFittingTarget::Owner(char_id));
    }

    if scope == FittingScope::Corporation && explicit_owner.is_some_and(is_community_fitting_owner) {
        let oid = explicit_owner.expect("checked is_some");
        if can_manage_community_fittings(session) {
            return Ok(AuthorizedFittingTarget::Owner(oid));
        }
        if !is_read_only {
            return Err(community_role_denied(action_label));
        }
        // For GetFittings (`is_read_only`), fall through to the caller-corp check
        // so non-GM/Content callers receive `FittingOwnerMismatch` on foreign community corp IDs.
    }

    // Resolve corp, membership, alliance, and effective roles purely from DB snapshot (`AUTHZ-71`, `AUTHZ-73`).
    let actor = eve_db::CorpActor::resolve(snap, sde, char_id, now_unix);
    let noun = scope.scope_noun();
    match scope {
        FittingScope::Character => unreachable!(),
        FittingScope::Corporation => {
            if actor.corp_id <= 0 {
                return Err(not_in_corporation_error());
            }
            let target_owner = explicit_owner.unwrap_or(actor.corp_id);
            if target_owner != actor.corp_id {
                return Err(fitting_owner_mismatch());
            }
            // Opening the V24 fitting window queries `corpFittingMgr.GetFittings(session.corpid)`
            // even for NPC corp pilots; return `{}` cleanly when no player-style DB corp row
            // exists, while keeping seeded NPC corp member-exclusion tests and mutations fail-closed.
            if is_read_only
                && actor.is_npc_corp
                && !snap.corporations.contains_key(&actor.corp_id)
            {
                return Ok(AuthorizedFittingTarget::NpcCorpEmptyRead);
            }
            if actor.require_member().is_err() {
                return Err(deny_corp_fitting_role(
                    &actor,
                    action_label,
                    format!(
                        "{action_label} {noun} fittings requires player corporation membership"
                    ),
                ));
            }
            // Any non-excluded player-corp member may view corp fittings (`GetFittings`),
            // while mutations require `Fitting Manager` or `Director` / CEO.
            if !is_read_only && !has_corp_fitting_manager_role(&actor) {
                return Err(deny_corp_fitting_role(
                    &actor,
                    action_label,
                    format!(
                        "{action_label} {noun} fittings requires Fitting Manager or Director role"
                    ),
                ));
            }
            Ok(AuthorizedFittingTarget::Owner(target_owner))
        }
        FittingScope::Alliance => {
            if actor.require_member().is_err() {
                return Err(deny_corp_fitting_role(
                    &actor,
                    action_label,
                    format!(
                        "{action_label} {noun} fittings requires player corporation membership"
                    ),
                ));
            }
            let Some(expected_ally) = actor.alliance_id else {
                let unreg_claim = snap
                    .corporations
                    .get(&actor.corp_id)
                    .and_then(|c| c.alliance_id)
                    .filter(|&id| id > 0);
                if explicit_owner.is_some() && explicit_owner != unreg_claim {
                    return Err(fitting_owner_mismatch());
                }
                return Err(not_in_alliance_error());
            };
            let target_owner = explicit_owner.unwrap_or(expected_ally);
            if target_owner != expected_ally {
                return Err(fitting_owner_mismatch());
            }
            let Some(alliance) = snap.alliances.get(&target_owner) else {
                return Err(not_in_alliance_error());
            };
            if !alliance.member_corp_ids.contains(&actor.corp_id) {
                return Err(not_in_alliance_error());
            }
            // Any member of an alliance corporation may view alliance fittings (`GetFittings`),
            // while mutations require `Fitting Manager` or `Director` / CEO.
            if !is_read_only && !has_corp_fitting_manager_role(&actor) {
                return Err(deny_corp_fitting_role(
                    &actor,
                    action_label,
                    format!(
                        "{action_label} {noun} fittings requires Fitting Manager or Director role"
                    ),
                ));
            }
            Ok(AuthorizedFittingTarget::Owner(target_owner))
        }
    }
}

fn require_authorized_owner_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    session: &SessionState,
    scope: FittingScope,
    char_id: i64,
    owner_filter: Option<i64>,
    action_label: &str,
    now_unix: u64,
) -> Result<i64, BridgeRpcError> {
    match authorize_fitting_owner_in_snap(
        snap,
        sde,
        session,
        scope,
        char_id,
        owner_filter,
        action_label,
        false,
        now_unix,
    )? {
        AuthorizedFittingTarget::Owner(oid) => Ok(oid),
        AuthorizedFittingTarget::NpcCorpEmptyRead => unreachable!(),
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_fitting_mgr(ctx, session, bound_entry, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("charFittingMgr", "SaveFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "SaveManyFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "SaveFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "SaveManyFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceFittingMgr", "SaveFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceFittingMgr", "SaveManyFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "GetFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "GetFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceFittingMgr", "GetFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "GetCommunityFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "UpdateNameAndDescription", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "UpdateFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "UpdateNameAndDescription", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "UpdateFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceFittingMgr", "UpdateNameAndDescription", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceFittingMgr", "UpdateFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "DeleteFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "DeleteManyFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "DeleteFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpFittingMgr", "DeleteManyFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceFittingMgr", "DeleteFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceFittingMgr", "DeleteManyFittings", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

pub(crate) async fn handle_fitting_mgr(
    ctx: &ServerContext,
    session: &mut SessionState,
    _bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let Some(scope) = FittingScope::from_service(service) else {
        return None;
    };
    match (scope, method) {
        (_, "SaveFitting" | "SaveManyFittings") => {
            handle_save_fitting(ctx, session, scope, service, method, args).await
        }

        // parity: rpc:charFittingMgr.GetFittings
        // parity: rpc:corpFittingMgr.GetFittings
        // parity: rpc:allianceFittingMgr.GetFittings
        // parity: rpc:corpFittingMgr.GetCommunityFittings
        (_, "GetFittings") | (FittingScope::Corporation, "GetCommunityFittings") => {
            handle_get_fittings(ctx, session, scope, method, args)
        }

        (_, "UpdateNameAndDescription" | "UpdateFitting") => {
            handle_update_fitting(ctx, session, scope, args).await
        }

        (_, "DeleteFitting" | "DeleteManyFittings") => {
            handle_delete_fitting(ctx, session, scope, method, args).await
        }

        _ => None,
    }
}

fn handle_get_fittings(
    ctx: &ServerContext,
    session: &SessionState,
    scope: FittingScope,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let is_community_query = method == "GetCommunityFittings";
    let now_unix = ctx.now_unix();
    let res = ctx.db.with_snapshot(|snap| -> Result<Vec<(PyRep, PyRep)>, BridgeRpcError> {
        let owner_id = if is_community_query {
            COMMUNITY_FITTING_CORP_ID
        } else {
            let owner_filter = args.first().and_then(|a| a.as_i64()).filter(|&oid| oid > 0);
            match authorize_fitting_owner_in_snap(
                snap,
                &ctx.sde,
                session,
                scope,
                char_id,
                owner_filter,
                "Viewing",
                true,
                now_unix,
            )? {
                AuthorizedFittingTarget::NpcCorpEmptyRead => return Ok(Vec::new()),
                AuthorizedFittingTarget::Owner(oid) => oid,
            }
        };
        let mut fittings: Vec<_> = snap
            .saved_fittings
            .values()
            .filter(|f| {
                if is_community_query {
                    is_community_fitting_owner(f.owner_id)
                } else {
                    f.owner_id == owner_id
                }
            })
            .collect();
        fittings.sort_by_key(|f| f.fitting_id);
        Ok(fittings
            .into_iter()
            .map(|f| {
                let item_tuples: Vec<PyRep> = f
                    .items
                    .iter()
                    .map(|&(tid, flg, qty)| {
                        PyRep::Tuple(vec![
                            PyRep::Integer(tid as i64),
                            PyRep::Integer(flg as i64),
                            PyRep::Integer(qty as i64),
                        ])
                    })
                    .collect();
                (
                    PyRep::Integer(f.fitting_id),
                    PyRep::keyval([
                        ("fittingID", PyRep::Integer(f.fitting_id)),
                        ("ownerID", PyRep::Integer(f.owner_id)),
                        ("shipTypeID", PyRep::Integer(f.ship_type_id as i64)),
                        ("name", PyRep::String(f.name.clone())),
                        ("description", PyRep::String(f.description.clone())),
                        ("fitData", PyRep::List(item_tuples.clone())),
                        ("items", PyRep::List(item_tuples)),
                    ]),
                )
            })
            .collect())
    });
    match res {
        Ok(entries) => Some(Ok(PyRep::Dict(entries))),
        Err(e) => Some(Err(e)),
    }
}

async fn handle_save_fitting(
    ctx: &ServerContext,
    session: &SessionState,
    scope: FittingScope,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    let parse_fit_items = |items_arg: Option<&PyRep>,
                           ship_type_id: TypeId|
     -> Result<Vec<(TypeId, InventoryFlag, i32)>, BridgeRpcError> {
        if let Some(arg) = items_arg {
            let entries = match arg {
                PyRep::List(v) | PyRep::Tuple(v) => v,
                _ => {
                    return Err(BridgeRpcError {
                        code: "InvalidFittingItems".into(),
                        message:
                            "Fitting items must be a List or Tuple of (typeID, flagID, quantity)"
                                .into(),
                        client_error: None,
                    })
                }
            };
            let mut out = Vec::with_capacity(entries.len());
            for entry in entries {
                let seq = match entry {
                    PyRep::Tuple(v) | PyRep::List(v) => v,
                    _ => {
                        return Err(BridgeRpcError {
                            code: "InvalidFittingItem".into(),
                            message:
                                "Each fitting item must be a (typeID, flagID, quantity) tuple"
                                    .into(),
                            client_error: None,
                        })
                    }
                };
                let Some(mod_type_id) =
                    seq.first().and_then(|v| v.as_i64()).filter(|&v| v > 0)
                else {
                    return Err(BridgeRpcError {
                        code: "InvalidFittingItem".into(),
                        message: "Fitting item is missing a positive typeID".into(),
                        client_error: None,
                    });
                };
                let Some(flag_raw) =
                    seq.get(1).and_then(|v| v.as_i64()).filter(|&v| v >= 0)
                else {
                    return Err(BridgeRpcError {
                        code: "InvalidFittingItem".into(),
                        message: "Fitting item is missing a valid flagID".into(),
                        client_error: None,
                    });
                };
                let qty_i64 = seq.get(2).and_then(|v| v.as_i64()).unwrap_or(1);
                let Ok(qty) = i32::try_from(qty_i64) else {
                    return Err(BridgeRpcError {
                        code: "InvalidFittingItem".into(),
                        message: format!(
                            "Fitting item quantity overflows i32 bounds, got {qty_i64}"
                        ),
                        client_error: None,
                    });
                };
                if qty <= 0 {
                    return Err(BridgeRpcError {
                        code: "InvalidFittingItem".into(),
                        message: format!(
                            "Fitting item quantity must be positive, got {qty}"
                        ),
                        client_error: None,
                    });
                }
                let flag_u16 = u16::try_from(flag_raw).ok();
                let flag =
                    flag_u16.map(InventoryFlag::from_u16).unwrap_or(InventoryFlag::None);
                let valid_flag = flag_u16.is_some_and(|f| {
                    (flag as u16) == f
                        && (crate::domain::fitting::is_ship_fitting_slot_flag(flag)
                            || matches!(
                                flag,
                                InventoryFlag::Cargo
                                    | InventoryFlag::DroneBay
                                    | InventoryFlag::FighterBay
                            ))
                });
                if !valid_flag {
                    return Err(BridgeRpcError {
                        code: "InvalidFittingFlag".into(),
                        message: format!("Invalid fitting slot or bay flag {flag_raw}"),
                        client_error: None,
                    });
                }
                out.push((mod_type_id as TypeId, flag, qty));
            }
            Ok(out)
        } else {
            let char_items = ctx.db.get_items_for_character(char_id);
            let active_ship_matches = session
                .ship_id
                .and_then(|sid| char_items.iter().find(|i| i.item_id == sid))
                .map(|s| s.type_id == ship_type_id)
                .unwrap_or(false);
            if active_ship_matches {
                let sid = session.ship_id.unwrap_or(0);
                Ok(char_items
                    .into_iter()
                    .filter(|i| {
                        let is_mod_or_drone = ctx
                            .sde
                            .types
                            .get(&i.type_id)
                            .map(|t| {
                                t.category_id == 7
                                    || t.category_id == 32
                                    || (i.flag as u16) == 87
                            })
                            .unwrap_or(false);
                        i.location_id == sid
                            && is_mod_or_drone
                            && (crate::domain::fitting::is_ship_fitting_slot_flag(i.flag)
                                || i.flag == InventoryFlag::DroneBay)
                    })
                    .map(|i| (i.type_id, i.flag, i.quantity))
                    .collect())
            } else {
                Ok(Vec::new())
            }
        }
    };

    let validate_and_build_fit =
        |name: String,
         raw_ship_type: i64,
         description: String,
         items_arg: Option<&PyRep>|
         -> Result<
            (String, TypeId, String, Vec<(TypeId, InventoryFlag, i32)>),
            BridgeRpcError,
        > {
            let ship_type_id = raw_ship_type as TypeId;
            let is_valid_hull = ctx
                .sde
                .types
                .get(&ship_type_id)
                .map(|t| t.category_id == 6)
                .unwrap_or(false);
            if !is_valid_hull {
                return Err(BridgeRpcError {
                    code: "InvalidShipType".into(),
                    message: format!("Type {ship_type_id} is not a valid ship hull"),
                    client_error: None,
                });
            }
            let parsed_items = parse_fit_items(items_arg, ship_type_id)?;
            let all_skills_lvl5: HashMap<TypeId, u8> = ctx
                .sde
                .types
                .values()
                .filter(|t| t.category_id == 16)
                .map(|t| (t.type_id, 5))
                .collect();
            let mut validator =
                eve_dogma::ShipFittingEngine::from_sde(0, ship_type_id, &ctx.sde)
                    .with_character_skills(all_skills_lvl5);
            for (idx, &(mod_type_id, flag, qty)) in parsed_items.iter().enumerate() {
                let flag_u16 = flag as u16;
                if crate::domain::fitting::is_ship_fitting_slot_flag(flag) {
                    if qty != 1 {
                        return Err(BridgeRpcError {
                            code: "InvalidFittingQuantity".into(),
                            message: format!(
                                "Fitting slot {flag_u16} requires quantity 1, got {qty}"
                            ),
                            client_error: None,
                        });
                    }
                    if let Err(e) = validator.fit_and_online_module(
                        (idx as i64) + 1,
                        mod_type_id,
                        flag_u16,
                        &ctx.sde,
                    ) {
                        return Err(BridgeRpcError {
                            code: "InvalidFittingModule".into(),
                            message: e,
                            client_error: None,
                        });
                    }
                } else if !ctx.sde.types.contains_key(&mod_type_id) {
                    return Err(BridgeRpcError {
                        code: "UnknownItemType".into(),
                        message: format!(
                            "Unknown item type {mod_type_id} in saved fitting"
                        ),
                        client_error: None,
                    });
                }
            }
            Ok((name, ship_type_id, description, parsed_items))
        };

    const MAX_FITTING_NAME_CHARS: usize = 100;
    const MAX_FITTING_NAME_BYTES: usize = 400;
    const MAX_FITTING_DESC_CHARS: usize = 1_000;
    const MAX_FITTING_DESC_BYTES: usize = 4_000;

    let extract_fit_from_rep = |rep: &PyRep| -> Result<
        (String, TypeId, String, Vec<(TypeId, InventoryFlag, i32)>),
        BridgeRpcError,
    > {
        let name = match rep.dict_get("name") {
            Some(v) if !matches!(v, PyRep::None) => crate::router::check_str_rep_max(
                v,
                "name",
                MAX_FITTING_NAME_CHARS,
                MAX_FITTING_NAME_BYTES,
            )?
            .to_string(),
            _ => "Saved Fitting".to_string(),
        };
        let Some(raw_ship_type) = rep.dict_get("shipTypeID").and_then(|v| v.as_i64())
        else {
            return Err(BridgeRpcError {
                code: "InvalidShipType".into(),
                message: "Fitting object requires shipTypeID".into(),
                client_error: None,
            });
        };
        let description = match rep.dict_get("description") {
            Some(v) if !matches!(v, PyRep::None) => crate::router::check_str_rep_max(
                v,
                "description",
                MAX_FITTING_DESC_CHARS,
                MAX_FITTING_DESC_BYTES,
            )?
            .to_string(),
            _ => String::new(),
        };
        let items_rep = rep.dict_get("fitData").or_else(|| rep.dict_get("items"));
        validate_and_build_fit(name, raw_ship_type, description, items_rep)
    };

    let mut owner_filter: Option<i64> = None;
    let mut fits_to_save: Vec<(String, TypeId, String, Vec<(TypeId, InventoryFlag, i32)>)> =
        Vec::new();

    if method == "SaveManyFittings" {
        let fittings_arg = if let Some(oid) = args.first().and_then(|a| a.as_i64()) {
            if oid > 0 {
                owner_filter = Some(oid);
            }
            args.get(1)
        } else {
            args.first()
        };
        let Some(f_arg) = fittings_arg else {
            return Some(Err(BridgeRpcError {
                code: "InvalidArgument".into(),
                message: "SaveManyFittings requires fittings collection".into(),
                client_error: None,
            }));
        };
        match f_arg {
            PyRep::Dict(entries) => {
                for (_, fit_rep) in entries {
                    match extract_fit_from_rep(fit_rep) {
                        Ok(f) => fits_to_save.push(f),
                        Err(e) => return Some(Err(e)),
                    }
                }
            }
            PyRep::List(list) | PyRep::Tuple(list) => {
                for fit_rep in list {
                    match extract_fit_from_rep(fit_rep) {
                        Ok(f) => fits_to_save.push(f),
                        Err(e) => return Some(Err(e)),
                    }
                }
            }
            _ => {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message:
                        "SaveManyFittings requires a Dict or List of fitting objects"
                            .into(),
                    client_error: None,
                }));
            }
        }
    } else if let Some(oid) = args.first().and_then(|a| a.as_i64()) {
        // V24 client signature: SaveFitting(ownerID, fitting)
        if oid > 0 {
            owner_filter = Some(oid);
        }
        let Some(fit_rep) = args.get(1) else {
            return Some(Err(BridgeRpcError {
                code: "InvalidArgument".into(),
                message: "SaveFitting(ownerID, fitting) requires fitting object".into(),
                client_error: None,
            }));
        };
        match extract_fit_from_rep(fit_rep) {
            Ok(f) => fits_to_save.push(f),
            Err(e) => return Some(Err(e)),
        }
    } else if let Some(fit_rep) = args
        .first()
        .filter(|a| a.dict_get("shipTypeID").is_some())
    {
        match extract_fit_from_rep(fit_rep) {
            Ok(f) => fits_to_save.push(f),
            Err(e) => return Some(Err(e)),
        }
    } else {
        // Legacy positional signature: SaveFitting(name, shipTypeID, description?, items?)
        let name = match args.first() {
            Some(v) if !matches!(v, PyRep::None) => crate::router::check_str_rep_max(
                v,
                "name",
                MAX_FITTING_NAME_CHARS,
                MAX_FITTING_NAME_BYTES,
            )
            .map(str::to_string),
            _ => Ok("Rifter Combat Fit".to_string()),
        };
        let name = match name {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let Some(raw_ship_type) = args.get(1).and_then(|a| a.as_i64()) else {
            return Some(Err(BridgeRpcError {
                code: "InvalidShipType".into(),
                message: "SaveFitting requires shipTypeID".into(),
                client_error: None,
            }));
        };
        let (description, items_arg) = match args.get(2) {
            Some(desc_rep @ (PyRep::String(_) | PyRep::Token(_) | PyRep::Bytes(_))) => {
                match crate::router::check_str_rep_max(
                    desc_rep,
                    "description",
                    MAX_FITTING_DESC_CHARS,
                    MAX_FITTING_DESC_BYTES,
                ) {
                    Ok(s) => (s.to_string(), args.get(3)),
                    Err(e) => return Some(Err(e)),
                }
            }
            Some(list_or_tuple @ (PyRep::List(_) | PyRep::Tuple(_))) => {
                (format!("Saved via {service}"), Some(list_or_tuple))
            }
            _ => (format!("Saved via {service}"), args.get(3)),
        };
        match validate_and_build_fit(name, raw_ship_type, description, items_arg) {
            Ok(f) => fits_to_save.push(f),
            Err(e) => return Some(Err(e)),
        }
    }

    let max_fittings: usize = match scope {
        FittingScope::Character => MAX_CHAR_FITTINGS,
        FittingScope::Corporation | FittingScope::Alliance => MAX_CORP_OR_ALLIANCE_FITTINGS,
    };
    let now_unix = ctx.now_unix();

    let save_res = ctx.db.try_with_mut_snapshot(|snap| {
        let owner_id = require_authorized_owner_in_snap(
            snap,
            &ctx.sde,
            session,
            scope,
            char_id,
            owner_filter,
            "Saving",
            now_unix,
        )?;
        let current_count = snap
            .saved_fittings
            .values()
            .filter(|f| f.owner_id == owner_id)
            .count();
        if current_count + fits_to_save.len() > max_fittings {
            let msg = format!(
                "Owner {owner_id} has {current_count} fittings; saving {} more would exceed maximum of {max_fittings}",
                fits_to_save.len()
            );
            return Err(BridgeRpcError::with_client_error(
                "OwnerMaxFittings",
                msg,
                eve_proto::ClientError::user(eve_proto::UserErrorKey::OwnerMaxFittings),
            ));
        }
        let mut saved_fits = Vec::with_capacity(fits_to_save.len());
        for (name, ship_type_id, description, parsed_items) in fits_to_save {
            snap.next_entity_id += 1;
            let id = snap.next_entity_id;
            let rec = SavedFittingRecord {
                fitting_id: id,
                owner_id,
                name,
                ship_type_id,
                description,
                items: parsed_items,
            };
            saved_fits.push(crate::router::notify_registry::UpdatedFittingKeyVal::from_saved_fitting(&rec));
            snap.saved_fittings.insert(id, rec);
        }
        Ok((owner_id, saved_fits))
    });

    match save_res {
        Ok((owner_id, saved_fits)) => {
            if is_community_fitting_owner(owner_id) {
                crate::services::notify_emitters_character_services::emit_community_fittings_updated(ctx);
            }
            for fit_kv in &saved_fits {
                ctx.emit_typed(
                    crate::router::NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnFittingsUpdated {
                        fitting: crate::router::notify_registry::UpdatedFittingPayload::Fitting(
                            fit_kv.clone(),
                        ),
                    },
                );
            }
            let saved_ids: Vec<i64> = saved_fits.iter().map(|f| f.fitting_id).collect();
            // Emit one OnFittingAdded(ownerID, fitID) per saved fitting with scalar fitID so V24
            // fittingSvc.OnFittingAdded takes its isinstance(fitID, (int, long)) branch and
            // invalidates self.fittings[ownerID] (V24's list branch checks `in` instead of `not in`).
            for &fid in &saved_ids {
                ctx.emit_typed(
                    crate::router::NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnFittingAdded {
                        owner_id,
                        fit_id: fid,
                    },
                );
            }
            if method == "SaveManyFittings" {
                let list: Vec<PyRep> = saved_ids.into_iter().map(PyRep::Integer).collect();
                Some(Ok(PyRep::List(list)))
            } else {
                let fid = saved_ids.first().copied().unwrap_or(0);
                Some(Ok(PyRep::Integer(fid)))
            }
        }
        Err(e) => Some(Err(e)),
    }
}

async fn handle_update_fitting(
    ctx: &ServerContext,
    session: &SessionState,
    scope: FittingScope,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let rpc = crate::router::RpcArgs::positional(args);
    // Canonical V24 wire shapes: (fittingID, ownerID, name, description) or (fittingID, name, description).
    let (fid, owner_filter, new_name, new_desc) = if args.len() >= 4 {
        let fid = match rpc.req_positive_i64(0, "fittingID") {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let oid = match rpc.req_positive_i64(1, "ownerID") {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let name = match rpc.opt_str_max(2, "name", 100, 400) {
            Ok(v) => v.unwrap_or("").to_string(),
            Err(e) => return Some(Err(e)),
        };
        let desc = match rpc.opt_str_max(3, "description", 1_000, 4_000) {
            Ok(v) => v.unwrap_or("").to_string(),
            Err(e) => return Some(Err(e)),
        };
        (fid, Some(oid), name, desc)
    } else {
        let fid = match rpc.req_positive_i64(0, "fittingID") {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let name = match rpc.opt_str_max(1, "name", 100, 400) {
            Ok(v) => v.unwrap_or("").to_string(),
            Err(e) => return Some(Err(e)),
        };
        let desc = match rpc.opt_str_max(2, "description", 1_000, 4_000) {
            Ok(v) => v.unwrap_or("").to_string(),
            Err(e) => return Some(Err(e)),
        };
        (fid, None, name, desc)
    };

    if new_name.trim().is_empty() {
        return Some(Err(BridgeRpcError::with_client_error(
            "InvalidFittingName",
            "Fitting name cannot be empty",
            eve_proto::ClientError::CustomInfo("Fitting name cannot be empty".into()),
        )));
    }
    let now_unix = ctx.now_unix();
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let effective_owner_filter = owner_filter.or_else(|| {
            (scope == FittingScope::Corporation)
                .then(|| {
                    snap.saved_fittings
                        .get(&fid)
                        .map(|f| f.owner_id)
                        .filter(|&oid| is_community_fitting_owner(oid))
                })
                .flatten()
        });
        let target_owner = require_authorized_owner_in_snap(
            snap,
            &ctx.sde,
            session,
            scope,
            char_id,
            effective_owner_filter,
            "Updating",
            now_unix,
        )?;
        let Some(fit) = snap.saved_fittings.get_mut(&fid) else {
            let msg = format!("Saved fitting {fid} not found");
            return Err(BridgeRpcError::with_client_error(
                "FittingNotFound",
                msg,
                eve_proto::ClientError::rejected(
                    eve_proto::UserErrorKey::ItemNotFound,
                    eve_proto::RejectionFacts::ModuleNotFound {
                        module_id: fid,
                        owner_entity_id: Some(target_owner),
                        type_id: None,
                    },
                ),
            ));
        };
        if fit.owner_id != target_owner {
            let msg = format!("Not authorized to update fitting {fid}");
            return Err(BridgeRpcError::with_client_error(
                "FittingOwnershipViolation",
                msg,
                eve_proto::ClientError::user(
                    eve_proto::UserErrorKey::CantDoThatWithSomeoneElsesStuff,
                ),
            ));
        }
        fit.name = new_name.clone();
        fit.description = new_desc.clone();
        let fit_kv = crate::router::notify_registry::UpdatedFittingKeyVal::from_saved_fitting(fit);
        Ok((fit.owner_id, fit_kv))
    });
    match res {
        Ok((owner_id, fit_kv)) => {
            if is_community_fitting_owner(owner_id) {
                crate::services::notify_emitters_character_services::emit_community_fittings_updated(ctx);
            }
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnFittingsUpdated {
                    fitting: crate::router::notify_registry::UpdatedFittingPayload::Fitting(fit_kv),
                },
            );
            Some(Ok(PyRep::keyval([
                ("fittingID", PyRep::Integer(fid)),
                ("ownerID", PyRep::Integer(owner_id)),
                ("name", PyRep::String(new_name)),
                ("description", PyRep::String(new_desc)),
            ])))
        }
        Err(e) => Some(Err(e)),
    }
}

async fn handle_delete_fitting(
    ctx: &ServerContext,
    session: &SessionState,
    scope: FittingScope,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let now_unix = ctx.now_unix();

    if method == "DeleteManyFittings" {
        let (owner_filter, list_arg) = match (args.first(), args.get(1)) {
            (Some(PyRep::Integer(oid)), Some(list @ (PyRep::List(_) | PyRep::Tuple(_)))) => {
                (Some(*oid), Some(list))
            }
            (Some(PyRep::Integer(oid)), None) => (Some(*oid), None),
            (Some(list @ (PyRep::List(_) | PyRep::Tuple(_))), _) => (None, Some(list)),
            _ => (None, None),
        };
        let parsed_ids = match list_arg {
            Some(PyRep::List(items) | PyRep::Tuple(items)) => items
                .iter()
                .map(|item| item.as_i64().filter(|&id| id > 0))
                .collect::<Option<Vec<i64>>>(),
            _ => None,
        };
        let (target_owner, deleted_ids) = match ctx.db.try_with_mut_snapshot(|snap| {
            let target_owner = require_authorized_owner_in_snap(
                snap,
                &ctx.sde,
                session,
                scope,
                char_id,
                owner_filter,
                "Deleting",
                now_unix,
            )?;
            let Some(target_ids) = parsed_ids else {
                return Err(BridgeRpcError::with_client_error(
                    "InvalidFittingList",
                    "InvalidFittingList",
                    eve_proto::ClientError::CustomInfo("Invalid fitting list".into()),
                ));
            };
            for &fid in &target_ids {
                if let Some(fit) = snap.saved_fittings.get(&fid) {
                    if fit.owner_id != target_owner {
                        let msg = format!("Not authorized to delete fitting {fid}");
                        return Err(BridgeRpcError::with_client_error(
                            "FittingOwnershipViolation",
                            msg,
                            eve_proto::ClientError::user(
                                eve_proto::UserErrorKey::CantDoThatWithSomeoneElsesStuff,
                            ),
                        ));
                    }
                }
            }
            let mut removed = Vec::new();
            for fid in target_ids {
                if snap.saved_fittings.remove(&fid).is_some() {
                    removed.push(fid);
                }
            }
            Ok((target_owner, removed))
        }) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnFittingsUpdated {
                fitting: crate::router::notify_registry::UpdatedFittingPayload::Cleared,
            },
        );
        let deleted_list: Vec<PyRep> = deleted_ids.iter().copied().map(PyRep::Integer).collect();
        if !deleted_list.is_empty() {
            if is_community_fitting_owner(target_owner) {
                crate::services::notify_emitters_character_services::emit_community_fittings_updated(ctx);
            }
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnManyFittingsDeleted {
                    owner_id: target_owner,
                    fit_ids: deleted_ids,
                },
            );
        }
        Some(Ok(PyRep::List(deleted_list)))
    } else {
        let rpc = crate::router::RpcArgs::positional(args);
        // Canonical V24 wire shapes (`AUTHZ-76`):
        // - Character scope: DeleteFitting(fittingID) or DeleteFitting(ownerID, fittingID)
        // - Corp / Alliance scope: DeleteFitting(ownerID, fittingID)
        let (owner_filter, fid_opt, single_arg_id) = if args.len() >= 2 {
            let oid = match rpc.req_positive_i64(0, "ownerID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let fid = match rpc.req_positive_i64(1, "fittingID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            (Some(oid), Some(fid), None)
        } else {
            let arg0 = match rpc.req_positive_i64(
                0,
                if scope == FittingScope::Character {
                    "fittingID"
                } else {
                    "ownerID"
                },
            ) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if scope == FittingScope::Character {
                (None, Some(arg0), None)
            } else {
                (Some(arg0), None, Some(arg0))
            }
        };
        let (target_owner, deleted, deleted_fid) = match ctx.db.try_with_mut_snapshot(|snap| {
            let (effective_owner_filter, effective_fid_opt) = if let Some(single_id) = single_arg_id
            {
                if scope == FittingScope::Corporation && can_manage_community_fittings(session) {
                    if let Some(comm_oid) = snap
                        .saved_fittings
                        .get(&single_id)
                        .map(|f| f.owner_id)
                        .filter(|&oid| is_community_fitting_owner(oid))
                    {
                        (Some(comm_oid), Some(single_id))
                    } else {
                        (owner_filter, fid_opt)
                    }
                } else {
                    (owner_filter, fid_opt)
                }
            } else {
                (owner_filter, fid_opt)
            };
            let target_owner = require_authorized_owner_in_snap(
                snap,
                &ctx.sde,
                session,
                scope,
                char_id,
                effective_owner_filter,
                "Deleting",
                now_unix,
            )?;
            let Some(fid) = effective_fid_opt else {
                return Err(BridgeRpcError::with_client_error(
                    "InvalidFittingID",
                    "InvalidFittingID",
                    eve_proto::ClientError::rejected(
                        eve_proto::UserErrorKey::ItemNotFound,
                        eve_proto::RejectionFacts::ModuleNotFound {
                            module_id: 0,
                            owner_entity_id: Some(target_owner),
                            type_id: None,
                        },
                    ),
                ));
            };
            let Some(fit) = snap.saved_fittings.get(&fid) else {
                return Ok((target_owner, false, fid));
            };
            if fit.owner_id != target_owner {
                let msg = format!("Not authorized to delete fitting {fid}");
                return Err(BridgeRpcError::with_client_error(
                    "FittingOwnershipViolation",
                    msg,
                    eve_proto::ClientError::user(
                        eve_proto::UserErrorKey::CantDoThatWithSomeoneElsesStuff,
                    ),
                ));
            }
            snap.saved_fittings.remove(&fid);
            Ok((target_owner, true, fid))
        }) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if deleted {
            if is_community_fitting_owner(target_owner) {
                crate::services::notify_emitters_character_services::emit_community_fittings_updated(ctx);
            }
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnFittingsUpdated {
                    fitting: crate::router::notify_registry::UpdatedFittingPayload::Cleared,
                },
            );
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnFittingDeleted {
                    owner_id: target_owner,
                    fit_id: deleted_fid,
                },
            );
        }
        Some(Ok(PyRep::Bool(deleted)))
    }
}

#[cfg(test)]
#[path = "fitting_mgr_service_tests.rs"]
mod fitting_mgr_service_tests;

