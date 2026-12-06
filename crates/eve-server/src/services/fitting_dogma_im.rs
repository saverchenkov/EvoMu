//! `fitting_dogma_im` — `dogmaIM` inspection, fitting, targeting, weapon linking,ammo & `shipStanceMgr`.

#![forbid(unsafe_code)]

use super::fitting_containers_ships::is_near_in_space_fitting_service;
use super::fitting_module_cycles::{
    build_all_info, evaluate_ship_dogma_attributes, handle_unload_ammo,
};
use super::item_to_packed_cells;
use crate::router::{BoundObjectEntry, ServerContext};
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{classify_slot_flag, SlotKind};
use eve_sde::{attr_ids, TypeId};
use std::collections::HashMap;

/// Builds the canonical V24 `(flag, targetList)` 2-tuple reply for `dogmaIM.AddTarget`:
/// `(0, locked_ids)` when `target_id` is already locked, or `(1, [])` while an async lock is in flight.
fn add_target_reply(locked: bool, locked_ids: Vec<PyRep>) -> PyRep {
    PyRep::Tuple(vec![
        PyRep::Integer(i64::from(!locked)),
        PyRep::List(if locked { locked_ids } else { Vec::new() }),
    ])
}

/// Resolves a player-facing entity/target name from custom item names, structures,
/// characters, or SDE item type names, falling back to `"Target"`.
pub(crate) fn resolve_target_display_name(ctx: &ServerContext, target_id: i64) -> String {
    let custom_name = ctx
        .esi_state
        .custom_item_names
        .read()
        .ok()
        .and_then(|m| m.get(&target_id).filter(|s| !s.trim().is_empty()).cloned());
    custom_name
        .or_else(|| {
            ctx.db.with_snapshot(|snap| {
                snap.structures
                    .get(&target_id)
                    .filter(|st| !st.name.trim().is_empty())
                    .map(|st| st.name.clone())
                    .or_else(|| {
                        snap.characters
                            .get(&target_id)
                            .filter(|c| !c.name.trim().is_empty())
                            .map(|c| c.name.clone())
                    })
                    .or_else(|| {
                        snap.items
                            .get(&target_id)
                            .and_then(|i| ctx.sde.types.get(&i.type_id).map(|t| t.name.clone()))
                    })
            })
        })
        .unwrap_or_else(|| "Target".to_string())
}

/// Builds a `ShipJammed` RPC error carrying V24 `UserError("TargetingSystemsBeingJammed")` (`#1082`).
pub(crate) fn ship_jammed_rpc_error(ctx: &ServerContext, target_id: i64) -> BridgeRpcError {
    let target_name = resolve_target_display_name(ctx, target_id);
    BridgeRpcError::with_client_error(
        "ShipJammed",
        "Targeting systems are jammed by ECM",
        eve_proto::ClientError::user_with_args(
            eve_proto::UserErrorKey::TargetingSystemsBeingJammed,
            [(
                "targetname",
                eve_proto::UserErrorArg::Str(target_name),
            )],
        ),
    )
}

/// Builds a `TargetingFailed` lock-cap error carrying exact V24 `UserError` (`#1082`):
/// `TargetingAptitudeAlreadyFullyUtilized` when character skill cap bottlenecks, or
/// `TargetingSystemsAlreadyFullyUtilized` when the ship hull/rig cap bottlenecks.
pub(crate) fn target_lock_cap_rpc_error(max_locked: usize, skill_bottleneck: bool) -> BridgeRpcError {
    target_lock_cap_rpc_error_with_ids(None, None, max_locked, skill_bottleneck)
}

pub(crate) fn target_lock_cap_rpc_error_with_ids(
    ship_id: Option<i64>, target_id: Option<i64>, max_locked: usize, skill_bottleneck: bool,
) -> BridgeRpcError {
    let key = if skill_bottleneck {
        eve_proto::UserErrorKey::TargetingAptitudeAlreadyFullyUtilized
    } else {
        eve_proto::UserErrorKey::TargetingSystemsAlreadyFullyUtilized
    };
    BridgeRpcError::with_rejection(
        "TargetingFailed",
        format!("Max locked targets exceeded ({max_locked})"),
        key,
        [("limit", eve_proto::UserErrorArg::Int(max_locked as i64))],
        eve_proto::RejectionFacts::TargetingFailed {
            ship_id, target_id, reason: "max_locked_targets".into(), distance_m: None, max_range_m: None,
        },
    )
}

fn is_on_grid_visible_ball(
    ctx: &ServerContext,
    session: &SessionState,
    target_ball_id: i64,
    expected_sys_id: u32,
) -> bool {
    if session.station_id.is_some() || session.structure_id.is_some() {
        return false;
    }
    let Some(caller_sys) = session.solar_system_id else {
        return false;
    };
    if caller_sys != expected_sys_id {
        return false;
    }
    let Some(caller_ship) = session.ship_id else {
        return false;
    };
    let Some(sys) = ctx.systems.get_handle(caller_sys) else {
        return false;
    };
    let view = sys.view();
    if view.is_ball_cloaked(target_ball_id) || view.is_gate_cloaked(target_ball_id) {
        return false;
    }
    let (Some(caller_pos), Some(target_pos)) = (
        view.ball_position(caller_ship),
        view.ball_position(target_ball_id),
    ) else {
        return false;
    };
    match (
        view.bubble_id_for_ball(caller_ship),
        view.bubble_id_for_ball(target_ball_id),
    ) {
        (Some(caller_bubble), Some(target_bubble)) => caller_bubble == target_bubble,
        _ => (caller_pos - target_pos).length() <= eve_destiny::BUBBLE_RADIUS_METERS,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ItemInfoAccess {
    Full,
    OnGridPublicOnly,
}

fn is_gm_session(session: &SessionState) -> bool {
    session.has_gm_role() || (session.role & eve_machonet::service_roles::ROLE_GM_MASK) != 0
}

#[allow(clippy::too_many_arguments)]
fn is_structure_combat_gunnery_flag(flag: InventoryFlag, flag_u16: u16) -> bool {
    eve_dogma::is_toggleable_module_slot_flag(flag_u16)
        || (classify_slot_flag(flag_u16) == SlotKind::Special
            && flag_u16 != InventoryFlag::StructureDeedBay as u16)
        || flag_u16 == InventoryFlag::FighterBay as u16
        || matches!(flag, InventoryFlag::SpecializedAmmoHold)
}

pub(crate) fn is_active_structure_controller_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
) -> bool {
    snap.characters
        .get(&char_id)
        .is_some_and(|c| c.active_ship_id == structure_id)
        || crate::services::station_structure::structure_upwell_ops::load_ext_state(snap)
            .active_pilot_by_structure
            .get(&structure_id)
            .copied()
            == Some(char_id)
}

fn has_structure_corp_control_or_management_role(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    st: &eve_db::UpwellStructureRecord,
    char_id: i64,
) -> bool {
    const STRUCT_INFO_ROLES: u64 = eve_db::corp_roles::ROLE_DIRECTOR
        | eve_db::corp_roles::ROLE_STATION_MANAGER
        | eve_db::corp_roles::ROLE_STARBASE_OPERATOR
        | eve_db::corp_roles::ROLE_STARBASE_CONFIG;
    crate::services::station_structure::structure_upwell_ops::has_db_structure_corp_role(
        ctx,
        snap,
        char_id,
        st,
        STRUCT_INFO_ROLES,
        ctx.now_unix(),
    )
}

fn active_structure_pilot_or_caller(
    ctx: &ServerContext,
    structure_id: i64,
    fallback_char_id: i64,
) -> i64 {
    ctx.db
        .with_snapshot(|snap| {
            crate::services::station_structure::structure_upwell_ops::load_ext_state(snap)
                .active_pilot_by_structure
                .get(&structure_id)
                .copied()
        })
        .unwrap_or(fallback_char_id)
}

pub(crate) fn can_gunner_access_structure_combat(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    st: &eve_db::UpwellStructureRecord,
    char_id: i64,
) -> bool {
    if st.owner_corp_id <= 0
        || eve_db::is_npc_corporation(&ctx.sde, st.owner_corp_id)
        || !snap.corporations.contains_key(&st.owner_corp_id)
        || !crate::services::structure_control_ops::is_structure_combat_operational(Some(ctx), st)
    {
        return false;
    }
    let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
    let now_unix = ctx.now_unix();
    let prof_opt = crate::services::structure_profile_services::effective_profile_for_structure(
        &ext,
        st.structure_id,
        Some(now_unix),
    );
    if crate::services::structure_control_ops::verify_control_acl_or_role_with_profile_at(
        snap, Some(&ctx.sde), &ext, st, prof_opt, char_id, now_unix,
    )
    .is_err()
    {
        return false;
    }
    // Fail closed unless `char_id` itself is granted by the defense ACL or is an
    // active owner-corp member (not excluded from `corp.members`) with CEO/control role.
    if !crate::domain::structure_acl::has_defense_acl_permission_with_sde_domain(
        snap,
        Some(&ctx.sde),
        &ext,
        prof_opt,
        char_id,
    )
    .unwrap_or(false)
    {
        const CTRL_ROLES: u64 = eve_db::corp_roles::ROLE_DIRECTOR
            | eve_db::corp_roles::ROLE_STATION_MANAGER
            | eve_db::corp_roles::ROLE_STARBASE_OPERATOR
            | eve_db::corp_roles::ROLE_STARBASE_CONFIG;
        return crate::services::station_structure::structure_upwell_ops::has_db_structure_corp_role(
            ctx, snap, char_id, st, CTRL_ROLES, now_unix,
        );
    }
    true
}

fn authorize_corp_flag_access(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    _session: &SessionState,
    char_id: i64,
    owner_corp_id: i64,
    root_loc: i64,
    root_flag: InventoryFlag,
    root_flag_u16: u16,
) -> bool {
    let caller_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    if caller_corp <= 0
        || owner_corp_id != caller_corp
        || eve_db::is_npc_corporation(&ctx.sde, caller_corp)
    {
        return false;
    }
    let is_valid_member = snap
        .corporations
        .get(&caller_corp)
        .is_some_and(|corp| !eve_db::corp_actor::is_excluded_corp_member(corp, char_id));
    if !is_valid_member {
        return false;
    }
    let (is_ceo, role_mask) = snap.effective_corp_roles_at_db(
        caller_corp,
        char_id,
        Some(root_loc),
        ctx.now_unix(),
    );
    if is_ceo
        || eve_db::corp_roles::has_role(role_mask, eve_db::corp_roles::ROLE_DIRECTOR)
    {
        return true;
    }
    let flag_num = i64::from(root_flag_u16);
    if (116..=122).contains(&flag_num) {
        let div_idx = (flag_num - 116) as usize;
        let div_roles = eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[div_idx]
            | eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[div_idx]
            | eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[div_idx];
        return (role_mask & div_roles) != 0;
    }
    if matches!(
        root_flag,
        InventoryFlag::Deliveries
            | InventoryFlag::CorpDeliveries
            | InventoryFlag::CapsuleerDeliveries
    ) {
        let deliveries_roles = eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_QUERY
            | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_TAKE
            | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE
            | eve_db::corp_roles::ROLE_FACTORY_MANAGER
            | eve_db::corp_roles::ROLE_TRADER;
        return (role_mask & deliveries_roles) != 0;
    }
    if let Some(st) = snap
        .structures
        .get(&root_loc)
        .filter(|st| st.owner_corp_id == caller_corp)
    {
        let is_structure_equipment_flag = matches!(
            classify_slot_flag(root_flag_u16),
            SlotKind::Low
                | SlotKind::Med
                | SlotKind::High
                | SlotKind::Rig
                | SlotKind::Service
                | SlotKind::Special
        ) || matches!(
            root_flag,
            InventoryFlag::FighterBay
                | InventoryFlag::SpecializedAmmoHold
                | InventoryFlag::QuantumCoreRoom
        );
        if is_structure_equipment_flag {
            let equip_roles = eve_db::corp_roles::ROLE_STATION_MANAGER
                | eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG;
            if (role_mask & equip_roles) != 0 {
                return true;
            }
        }
        if is_structure_combat_gunnery_flag(root_flag, root_flag_u16)
            && can_gunner_access_structure_combat(ctx, snap, st, char_id)
        {
            return true;
        }
        if matches!(
            root_flag,
            InventoryFlag::StructureFuel | InventoryFlag::SpecializedFuelBay
        ) {
            let fuel_roles = eve_db::corp_roles::ROLE_STATION_MANAGER
                | eve_db::corp_roles::ROLE_STARBASE_CARETAKER
                | eve_db::corp_roles::ROLE_STARBASE_OPERATOR
                | eve_db::corp_roles::ROLE_STARBASE_CONFIG;
            if (role_mask & fuel_roles) != 0 {
                return true;
            }
        }
    }
    false
}

fn authorize_item_info_access(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    item: &eve_db::InventoryItemRecord,
    allow_on_grid: bool,
) -> Result<ItemInfoAccess, BridgeRpcError> {
    if is_gm_session(session) {
        return Ok(ItemInfoAccess::Full);
    }
    if item.owner_id == char_id {
        return Ok(ItemInfoAccess::Full);
    }
    let authorized_in_db = ctx.db.with_snapshot(|snap| {
        // 1. Item nested inside caller's own ship, container, or hangar asset.
        let mut cur_loc = item.location_id;
        for _ in 0..8 {
            if (60_000_000..=69_999_999).contains(&cur_loc)
                || cur_loc >= 1_000_000_000_000
                || cur_loc <= 0
            {
                break;
            }
            let Some(parent) = snap.items.get(&cur_loc) else {
                break;
            };
            if parent.owner_id == char_id {
                return true;
            }
            if parent.location_id == cur_loc {
                break;
            }
            cur_loc = parent.location_id;
        }

        // 2. Player-corporation item accessible via DB-authoritative corp/hangar roles (never NPC corp).
        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        if caller_corp > 0
            && item.owner_id == caller_corp
            && !eve_db::is_npc_corporation(&ctx.sde, caller_corp)
        {
            let (mut root_loc, mut root_flag) = (item.location_id, item.flag);
            for _ in 0..8 {
                if (60_000_000..=69_999_999).contains(&root_loc)
                    || root_loc >= 1_000_000_000_000
                    || snap.structures.contains_key(&root_loc)
                {
                    break;
                }
                let Some(parent) = snap.items.get(&root_loc) else {
                    break;
                };
                if parent.owner_id != caller_corp {
                    break;
                }
                if parent.type_id == 27 {
                    root_loc = parent.location_id;
                    break;
                }
                if parent.location_id == root_loc {
                    break;
                }
                root_loc = parent.location_id;
                root_flag = parent.flag;
            }
            if let Some(st_id) = snap
                .corp_office_station_id(root_loc)
                .filter(|_| snap.items.get(&root_loc).is_some_and(|p| p.owner_id == caller_corp))
            {
                root_loc = st_id;
            }
            if authorize_corp_flag_access(
                ctx,
                snap,
                session,
                char_id,
                item.owner_id,
                root_loc,
                root_flag,
                root_flag as u16,
            ) {
                return true;
            }
        }

        // 2b. Active structure controllers and Defense-ACL / structure-operator gunners may inspect
        // fitted structure combat equipment, tubes, and specialized ammo holds (never services/rigs/corp hangars).
        if item.owner_id > 0 && !eve_db::is_npc_corporation(&ctx.sde, item.owner_id) {
            let (mut root_loc, mut root_flag) = (item.location_id, item.flag);
            for _ in 0..8 {
                if (60_000_000..=69_999_999).contains(&root_loc)
                    || root_loc >= 1_000_000_000_000
                    || snap.structures.contains_key(&root_loc)
                {
                    break;
                }
                let Some(parent) = snap.items.get(&root_loc) else {
                    break;
                };
                if parent.owner_id != item.owner_id || parent.location_id == root_loc {
                    break;
                }
                root_loc = parent.location_id;
                root_flag = parent.flag;
            }
            if let Some(st) = snap.structures.get(&root_loc) {
                if st.owner_corp_id == item.owner_id
                    && is_structure_combat_gunnery_flag(root_flag, root_flag as u16)
                    && can_gunner_access_structure_combat(ctx, snap, st, char_id)
                {
                    return true;
                }
            }
        }

        // 2c. Personal modules fitted by a former manager directly into a live Upwell structure's
        // fitting slots remain inspectable by authorized corp equipment managers and combat gunners.
        if let Some(st) = snap
            .structures
            .get(&item.location_id)
            .filter(|st| st.state != "Destroyed")
        {
            if crate::domain::fitting::is_structure_fitting_slot_flag(item.flag)
                && (authorize_corp_flag_access(
                    ctx,
                    snap,
                    session,
                    char_id,
                    st.owner_corp_id,
                    st.structure_id,
                    item.flag,
                    item.flag as u16,
                ) || (is_structure_combat_gunnery_flag(item.flag, item.flag as u16)
                    && can_gunner_access_structure_combat(ctx, snap, st, char_id)))
            {
                return true;
            }
        }
        false
    });
    if authorized_in_db {
        return Ok(ItemInfoAccess::Full);
    }

    // 3. Undocked caller in the same solar system inspecting a visible, uncloaked on-grid ball.
    if allow_on_grid {
        if let Ok(item_sys_id) = u32::try_from(item.location_id) {
            if is_on_grid_visible_ball(ctx, session, item.item_id, item_sys_id) {
                return Ok(ItemInfoAccess::OnGridPublicOnly);
            }
        }
    }

    Err(BridgeRpcError {
        code: "AccessDenied".into(),
        message: format!("Not authorized to inspect item {}", item.item_id),
        client_error: None,
    })
}

fn validate_linkable_weapon_pair(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
    first_id: i64,
    second_id: i64,
) -> Result<(), BridgeRpcError> {
    if first_id == second_id {
        return Err(BridgeRpcError {
            code: "InvalidWeaponGroup".into(),
            message: "Two distinct identical high-slot weapons are required to form a group".into(),
            client_error: None,
        });
    }
    let Some(first_it) = snap.items.get(&first_id) else {
        return Err(BridgeRpcError {
            code: "InvalidWeaponGroup".into(),
            message: format!("Module {first_id} not found"),
            client_error: None,
        });
    };
    let Some(second_it) = snap.items.get(&second_id) else {
        return Err(BridgeRpcError {
            code: "InvalidWeaponGroup".into(),
            message: format!("Module {second_id} not found"),
            client_error: None,
        });
    };
    let first_linkable = ctx
        .sde
        .types
        .get(&first_it.type_id)
        .is_some_and(crate::services::combat_crimewatch::combat_weapons_spool::is_linkable_weapon_type);
    let second_linkable = ctx
        .sde
        .types
        .get(&second_it.type_id)
        .is_some_and(crate::services::combat_crimewatch::combat_weapons_spool::is_linkable_weapon_type);
    let first_online = snap
        .module_online_states
        .get(&first_id)
        .copied()
        .unwrap_or(true);
    let second_online = snap
        .module_online_states
        .get(&second_id)
        .copied()
        .unwrap_or(true);
    if first_it.location_id != ship_id
        || second_it.location_id != ship_id
        || classify_slot_flag(first_it.flag as u16) != SlotKind::High
        || classify_slot_flag(second_it.flag as u16) != SlotKind::High
        || first_it.type_id != second_it.type_id
        || !first_linkable
        || !second_linkable
        || !first_online
        || !second_online
    {
        return Err(BridgeRpcError {
            code: "InvalidWeaponGroup".into(),
            message: "Only identical online high-slot weapons fitted to the ship can be grouped".into(),
            client_error: None,
        });
    }
    Ok(())
}

fn find_weapon_bank_master(
    banks: &std::collections::HashMap<i64, Vec<i64>>,
    module_id: i64,
) -> Option<i64> {
    if banks.contains_key(&module_id) {
        return Some(module_id);
    }
    banks
        .iter()
        .find_map(|(&master, members)| members.contains(&module_id).then_some(master))
}

fn peel_module_from_weapon_banks(
    banks: &mut std::collections::HashMap<i64, Vec<i64>>,
    module_id: i64,
    destroyed: &mut Vec<i64>,
) {
    let Some(owner_master) = find_weapon_bank_master(banks, module_id) else {
        return;
    };
    let Some(mut members) = banks.remove(&owner_master) else {
        return;
    };
    members.retain(|&id| id != module_id);
    if members.len() <= 1 {
        if !destroyed.contains(&owner_master) {
            destroyed.push(owner_master);
        }
        return;
    }
    if owner_master == module_id {
        let new_master = members[0];
        if !destroyed.contains(&owner_master) {
            destroyed.push(owner_master);
        }
        banks.insert(new_master, members);
    } else {
        banks.insert(owner_master, members);
    }
}

fn run_weapon_pair_mutation<F>(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    first_name: &str,
    second_name: &str,
    return_info: bool,
    mutate: F,
) -> Option<Result<PyRep, BridgeRpcError>>
where
    F: FnOnce(&mut std::collections::HashMap<i64, Vec<i64>>, i64, i64) -> Vec<i64>,
{
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let rpc = crate::router::RpcArgs::positional(args);
    let ship_id = match rpc.opt_positive_i64(0, "shipID") {
        Ok(v) => v.or(session.ship_id).unwrap_or(0),
        Err(e) => return Some(Err(e)),
    };
    if !ctx
        .db
        .with_snapshot(|s| s.items.get(&ship_id).is_some_and(|it| it.owner_id == char_id))
    {
        return Some(Err(BridgeRpcError {
            code: "ShipOwnershipViolation".into(),
            message: format!("Ship {ship_id} is not owned by {char_id}"),
            client_error: None,
        }));
    }
    let first_id = match rpc.req_positive_i64(1, first_name) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let second_id = match rpc.req_positive_i64(2, second_name) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let mut mutate_opt = Some(mutate);
    let res = crate::services::combat_crimewatch::combat_weapons_spool::run_with_weapon_link_context(
        ctx,
        Some(session),
        char_id,
        ship_id,
        |snap| {
            validate_linkable_weapon_pair(ctx, snap, ship_id, first_id, second_id)?;
            let banks = snap.weapon_banks.entry(ship_id).or_default();
            let destroyed = if let Some(mutate_fn) = mutate_opt.take() {
                mutate_fn(banks, first_id, second_id)
            } else {
                Vec::new()
            };
            let info =
                crate::services::combat_crimewatch::combat_weapons_spool::build_weapon_banks_dict(
                    snap, ship_id,
                );
            Ok((destroyed, info))
        },
    );
    Some(res.map(|(destroyed, info)| {
        crate::services::combat_crimewatch::combat_weapons_spool::notify_weapon_banks_updated(
            ctx, char_id, ship_id, &destroyed, &info,
        );
        if return_info {
            info
        } else {
            PyRep::None
        }
    }))
}

fn handle_item_get_info(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let subloc_tuple = match args.first() {
        Some(PyRep::Tuple(parts)) if parts.len() == 3 => {
            match (parts[0].as_i64(), parts[1].as_i64(), parts[2].as_i64()) {
                (Some(loc_id), Some(flag_id), Some(tid)) if loc_id > 0 => {
                    match (u16::try_from(flag_id), u32::try_from(tid)) {
                        (Ok(flag_u16), Ok(type_id)) if flag_u16 > 0 && type_id > 0 => {
                            Some((loc_id, flag_u16, type_id))
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        _ => None,
    };

    let (subloc_key_opt, item_opt, raw_id) = if let Some((loc_id, flag_u16, sub_tid)) = subloc_tuple {
        let charge_opt = ctx.db.with_snapshot(|snap| {
            let caller_corp = snap
                .characters
                .get(&char_id)
                .map(|ch| ch.corporation_id)
                .filter(|&cid| cid > 0);
            let struct_owner = snap
                .structures
                .get(&loc_id)
                .map(|st| st.owner_corp_id)
                .filter(|&oid| oid > 0);
            let loc_owner = snap
                .items
                .get(&loc_id)
                .map(|loc| loc.owner_id)
                .filter(|&oid| oid > 0);
            let flag = InventoryFlag::from_u16(flag_u16);
            let is_personal_hangar = matches!(flag, InventoryFlag::Hangar);
            let is_struct_combat_gunnery =
                struct_owner.is_some() && is_structure_combat_gunnery_flag(flag, flag_u16);
            snap.items
                .values()
                .filter(|i| {
                    i.location_id == loc_id
                        && (i.flag as u16) == flag_u16
                        && i.type_id == sub_tid
                        && i.quantity > 0
                })
                .min_by_key(|i| {
                    // Shared hangars and containers can hold stacks from multiple owners at the
                    // same `(location_id, flag, type_id)`; prefer structure-owned stacks first on
                    // structure combat gunnery slots so an allied gunner's corp stack cannot shadow
                    // loaded structure ammo, otherwise prefer caller/corp/location stacks cleanly.
                    let owner_rank = if is_struct_combat_gunnery {
                        if struct_owner == Some(i.owner_id) {
                            0_u8
                        } else if i.owner_id == char_id {
                            1_u8
                        } else if caller_corp == Some(i.owner_id)
                            || loc_owner == Some(i.owner_id)
                        {
                            2_u8
                        } else {
                            4_u8
                        }
                    } else if i.owner_id == char_id {
                        0_u8
                    } else if !is_personal_hangar && caller_corp == Some(i.owner_id) {
                        1_u8
                    } else if !is_personal_hangar
                        && (struct_owner == Some(i.owner_id) || loc_owner == Some(i.owner_id))
                    {
                        2_u8
                    } else if caller_corp == Some(i.owner_id)
                        || struct_owner == Some(i.owner_id)
                        || loc_owner == Some(i.owner_id)
                    {
                        3_u8
                    } else {
                        4_u8
                    };
                    (owner_rank, i.item_id)
                })
                .cloned()
        });
        let raw_id = charge_opt.as_ref().map_or(0, |it| it.item_id);
        let key_rep = PyRep::Tuple(vec![
            PyRep::Integer(loc_id),
            PyRep::Integer(i64::from(flag_u16)),
            PyRep::Integer(i64::from(sub_tid)),
        ]);
        (Some((key_rep, loc_id, flag_u16, sub_tid)), charge_opt, raw_id)
    } else {
        let Some(raw_id) = args.first().and_then(|a| a.as_i64()) else {
            return Err(BridgeRpcError { code: "InvalidArgument".into(), message: "ItemGetInfo requires itemID or typeID".into(), client_error: None });
        };
        let item_opt = ctx.db.with_snapshot(|snap| snap.items.get(&raw_id).cloned());
        (None, item_opt, raw_id)
    };

    // 1. Check `snap.structures` BEFORE `snap.items` when `subloc_key_opt.is_none()` so
    // dual-represented Upwell hulls use DB-authoritative structure authorization and never
    // disclose destroyed hulls or reject non-director controllers/docked pilots.
    let structure_lookup = if subloc_key_opt.is_none() {
        ctx.db.with_snapshot(|snap| {
            let st = snap.structures.get(&raw_id)?;
            if st.state == "Destroyed" {
                return Some((st.clone(), false, false, true));
            }
            let is_docked = snap
                .characters
                .get(&char_id)
                .is_some_and(|c| c.structure_id == Some(raw_id));
            let allowed_full = is_gm_session(session)
                || is_active_structure_controller_in_snap(snap, raw_id, char_id)
                || can_gunner_access_structure_combat(ctx, snap, st, char_id)
                || has_structure_corp_control_or_management_role(ctx, snap, st, char_id);
            Some((st.clone(), allowed_full, is_docked, false))
        })
    } else {
        None
    };
    let structure_opt = match structure_lookup {
        Some((_, _, _, true)) => return Ok(PyRep::None),
        Some((st, allowed_full, is_docked, false)) => Some((st, allowed_full, is_docked)),
        None => None,
    };
    let space_drone_opt = if subloc_key_opt.is_none() && structure_opt.is_none() {
        ctx.systems.find_active_drone_by_item(raw_id).map(|(_, d)| d)
    } else {
        None
    };

    // Enforce item ownership / player-corp hangar role / on-grid visibility / GM role before disclosure.
    let mut info_access = ItemInfoAccess::Full;
    if let Some((_, loc_id, flag_u16, _)) = subloc_key_opt.as_ref() {
        let is_gm = is_gm_session(session);
        let flag = InventoryFlag::from_u16(*flag_u16);
        let struct_authorized = ctx.db.with_snapshot(|snap| {
            snap.structures.get(loc_id).map(|st| {
                is_gm
                    || authorize_corp_flag_access(
                        ctx,
                        snap,
                        session,
                        char_id,
                        st.owner_corp_id,
                        *loc_id,
                        flag,
                        *flag_u16,
                    )
                    || (is_structure_combat_gunnery_flag(flag, *flag_u16)
                        && can_gunner_access_structure_combat(ctx, snap, st, char_id))
            })
        });
        if let Some(allowed) = struct_authorized {
            if !allowed {
                return Err(BridgeRpcError {
                    code: "AccessDenied".into(),
                    message: format!("Not authorized to inspect structure sublocation {loc_id}"),
                    client_error: None,
                });
            }
        } else {
            let loc_item_opt = ctx.db.with_snapshot(|snap| snap.items.get(loc_id).cloned());
            if let Some(ref loc_item) = loc_item_opt {
                authorize_item_info_access(ctx, session, char_id, loc_item, false)?;
            } else if !is_gm {
                return Err(BridgeRpcError {
                    code: "AccessDenied".into(),
                    message: format!("Not authorized to inspect sublocation {loc_id}"),
                    client_error: None,
                });
            }
        }
        if let Some(ref charge_item) = item_opt {
            authorize_item_info_access(ctx, session, char_id, charge_item, false)?;
        }
    } else if let Some((ref st, allowed, is_docked)) = structure_opt {
        if allowed {
            info_access = ItemInfoAccess::Full;
        } else if is_docked || is_on_grid_visible_ball(ctx, session, raw_id, st.solar_system_id) {
            info_access = ItemInfoAccess::OnGridPublicOnly;
        } else {
            return Err(BridgeRpcError {
                code: "AccessDenied".into(),
                message: format!("Not authorized to inspect structure {raw_id}"),
                client_error: None,
            });
        }
    } else if let Some(ref item) = item_opt {
        info_access = authorize_item_info_access(ctx, session, char_id, item, true)?;
    } else if let Some(ref sd) = space_drone_opt {
        let is_gm = is_gm_session(session);
        if !is_gm && sd.owner_char_id != char_id {
            if is_on_grid_visible_ball(ctx, session, sd.ball_id, sd.solar_system_id) {
                info_access = ItemInfoAccess::OnGridPublicOnly;
            } else {
                return Err(BridgeRpcError {
                    code: "AccessDenied".into(),
                    message: format!("Not authorized to inspect drone {}", sd.ball_id),
                    client_error: None,
                });
            }
        }
    }

    let is_public_only = info_access == ItemInfoAccess::OnGridPublicOnly;

    let (type_id, owner_id, mut dyn_attrs, location_id, qty, singleton) = if let Some((ref st, _, _)) = structure_opt {
        (
            st.type_id,
            PyRep::Integer(st.owner_corp_id),
            item_opt
                .as_ref()
                .map(|it| it.dynamic_attributes.clone())
                .unwrap_or_default(),
            Some(i64::from(st.solar_system_id)),
            1,
            true,
        )
    } else if let Some(ref item) = item_opt {
        (
            item.type_id,
            PyRep::Integer(item.owner_id),
            item.dynamic_attributes.clone(),
            Some(item.location_id),
            item.quantity,
            if subloc_key_opt.is_some() { false } else { item.singleton },
        )
    } else if let Some((_, loc_id, _, sub_tid)) = subloc_key_opt.as_ref() {
        let loc_id = *loc_id;
        let sub_tid = *sub_tid;
        let ship_owner = ctx.db.with_snapshot(|s| {
            s.items
                .get(&loc_id)
                .map(|i| i.owner_id)
                .or_else(|| s.structures.get(&loc_id).map(|st| st.owner_corp_id))
        });
        (
            sub_tid,
            ship_owner.map(PyRep::Integer).unwrap_or(PyRep::None),
            HashMap::new(),
            Some(loc_id),
            0,
            false,
        )
    } else if let Some(ref sd) = space_drone_opt {
        (
            sd.type_id,
            PyRep::Integer(sd.owner_char_id),
            HashMap::new(),
            Some(sd.parent_ship_id),
            1,
            true,
        )
    } else {
        // Not found in `snap.items` or `active_drones_in_space`. If `raw_id` was recently
        // destroyed in combat/space cleanup or exceeds `u32::MAX` (64-bit dynamic entity ID,
        // never an SDE `typeID`), return `None` as EVE's `godma.py` expects (`UpdateItem` /
        // `RefreshItemEffects` / `RefreshItemAttributes`: `if infoz is None: return`) instead
        // of misinterpreting the stale itemID as a `typeID` and raising `TypeNotFound` (#1032).
        let is_destroyed_entity = raw_id > 0
            && (TypeId::try_from(raw_id).is_err()
                || ctx.db.with_snapshot(|snap| {
                    snap.combat_crimewatch_state
                        .is_recently_destroyed_item_id(raw_id)
                })
                || session
                    .solar_system_id
                    .filter(|&sid| sid > 0)
                    .or_else(|| {
                        ctx.db.with_snapshot(|snap| {
                            snap.characters
                                .get(&char_id)
                                .map(|c| c.solar_system_id)
                                .filter(|&sid| sid > 0)
                        })
                    })
                    .is_some_and(|sys_id| {
                        ctx.systems.read_npc_runtime_for_system_with(sys_id, |part| {
                            part.destroyed_npc_cache.contains_key(&raw_id)
                        })
                    }));
        if is_destroyed_entity {
            return Ok(PyRep::None);
        }
        // Otherwise treat `raw_id` as an SDE `TypeId`.
        let Ok(tid) = TypeId::try_from(raw_id) else {
            return Err(BridgeRpcError {
                code: "TypeNotFound".into(),
                message: format!("Type {raw_id} not found in SDE"),
                client_error: None,
            });
        };
        (tid, PyRep::None, HashMap::new(), None, 1, false)
    };

    if is_public_only {
        dyn_attrs.clear();
    }

    let Some(show_info) = ctx.sde.show_info_for_type(type_id) else {
        return Err(BridgeRpcError { code: "TypeNotFound".into(), message: format!("Type {type_id} not found in SDE"), client_error: None });
    };

    // Merge default attributes with dynamic attributes
    let mut merged_attrs = show_info.default_attributes.clone();
    for (&attr_id, &val) in &dyn_attrs {
        merged_attrs.insert(attr_id, val);
    }
    let mut fitted_online_ship: Option<(i64, i64)> = None;
    let item_cat = ctx.sde.types.get(&type_id).map(|t| t.category_id).unwrap_or(0);
    if !is_public_only {
        if item_cat == 18 {
            let parent_opt = space_drone_opt
                .as_ref()
                .map(|sd| (sd.owner_char_id, sd.parent_ship_id))
                .or_else(|| item_opt.as_ref().map(|it| (it.owner_id, it.location_id)));
            if let Some((p_owner, p_ship)) = parent_opt {
                if let Ok(fit) = ctx.fit(p_owner, p_ship) {
                    let drone_state_opt = fit.drone_state(raw_id, &ctx.sde).or_else(|| {
                        fit.evaluated_drones
                            .values()
                            .find(|d| d.type_id == type_id)
                            .cloned()
                    });
                    if let Some(d_state) = drone_state_opt {
                        let all_aids: std::collections::BTreeSet<u16> = d_state
                            .base_attributes
                            .keys()
                            .copied()
                            .chain(d_state.modifiers.iter().map(|m| m.target_attribute_id))
                            .collect();
                        for aid in all_aids {
                            merged_attrs.insert(aid, d_state.get_attribute(aid, &ctx.sde));
                        }
                    }
                    let has_active_triage = fit.modules.values().any(|fm| {
                        matches!(fm.type_id, 27951 | 4294)
                            && matches!(
                                fm.state,
                                eve_dogma::ModuleState::Active | eve_dogma::ModuleState::Overloaded
                            )
                    });
                    if has_active_triage {
                        merged_attrs.insert(64, 0.0);
                    }
                }
            }
        } else if (item_cat == 6 && item_opt.is_some())
            || (item_cat == 65 && (item_opt.is_some() || structure_opt.is_some()))
        {
            let fit_res = if item_cat == 65 {
                let eval_char_id = active_structure_pilot_or_caller(ctx, raw_id, char_id);
                ctx.fit_structure_for_authorized_inspector(eval_char_id, raw_id)
            } else {
                let fit_owner = item_opt.as_ref().map(|it| it.owner_id).unwrap_or(char_id);
                ctx.fit(fit_owner, raw_id)
            };
            if let Ok(fit) = fit_res {
                let all_aids: std::collections::BTreeSet<u16> = fit
                    .ship
                    .base_attributes
                    .keys()
                    .copied()
                    .chain(fit.ship.modifiers.iter().map(|m| m.target_attribute_id))
                    .collect();
                for aid in all_aids {
                    merged_attrs.insert(aid, fit.ship.get_attribute(aid, &ctx.sde));
                }
                for (&attr_id, &val) in &dyn_attrs {
                    if matches!(attr_id, 3 | 18 | 264 | 265 | 266)
                        || !fit
                            .ship
                            .modifiers
                            .iter()
                            .any(|m| m.target_attribute_id == attr_id)
                    {
                        merged_attrs.insert(attr_id, val);
                    }
                }
                let already_applied_dbuffs: Vec<u32> =
                    fit.gang_bursts.iter().filter_map(|b| b.dbuff_id).collect();
                crate::services::inventory_fitting::fitting_scanners_superweapons::apply_active_dbuffs_and_system_effects_to_ship_attrs_excluding(
                    ctx,
                    raw_id,
                    &already_applied_dbuffs,
                    &mut merged_attrs,
                );
            }
        } else if let Some(ref item) = item_opt {
            let is_on_structure = ctx
                .db
                .with_snapshot(|snap| snap.structures.contains_key(&item.location_id));
            let is_fitted_slot = if is_on_structure {
                crate::domain::fitting::is_structure_fitting_slot_flag(item.flag)
            } else {
                crate::domain::fitting::is_ship_fitting_slot_flag(item.flag)
            };
            if is_fitted_slot {
                let (eval_char_id, fit_res) = if is_on_structure {
                    let eval_char_id =
                        active_structure_pilot_or_caller(ctx, item.location_id, char_id);
                    (
                        eval_char_id,
                        ctx.fit_structure_for_authorized_inspector(eval_char_id, item.location_id),
                    )
                } else {
                    (item.owner_id, ctx.fit(item.owner_id, item.location_id))
                };
                if let Ok(fit) = fit_res {
                    if item_cat == 8 {
                        let slot_flag = item.flag as u16;
                        let launcher_id_opt = fit
                            .modules
                            .values()
                            .find(|m| m.flag_id == slot_flag)
                            .map(|m| m.item_id);
                        let charge_state_opt = launcher_id_opt
                            .and_then(|lid| fit.charge_state(lid, &ctx.sde))
                            .or_else(|| {
                                fit.evaluated_charges
                                    .values()
                                    .find(|c| c.type_id == item.type_id)
                                    .cloned()
                            });
                        if let Some(c_state) = charge_state_opt {
                            let all_aids: std::collections::BTreeSet<u16> = c_state
                                .base_attributes
                                .keys()
                                .copied()
                                .chain(c_state.modifiers.iter().map(|m| m.target_attribute_id))
                                .collect();
                            for aid in all_aids {
                                merged_attrs.insert(aid, c_state.get_attribute(aid, &ctx.sde));
                            }
                        }
                    } else if let Some(m_state) = fit.module_state(item.item_id, &ctx.sde) {
                        let all_aids: std::collections::BTreeSet<u16> = m_state
                            .base_attributes
                            .keys()
                            .copied()
                            .chain(m_state.modifiers.iter().map(|m| m.target_attribute_id))
                            .collect();
                        for aid in all_aids {
                            merged_attrs.insert(aid, m_state.get_attribute(aid, &ctx.sde));
                        }
                        crate::services::tactical_modules::apply_projected_rtc_to_module_attrs(
                            ctx,
                            item.location_id,
                            &mut merged_attrs,
                        );
                    }
                    if item_cat != 8 {
                        let is_mod_online = fit
                            .modules
                            .get(&item.item_id)
                            .map(|m| m.state != eve_dogma::ModuleState::Offline)
                            .unwrap_or_else(|| {
                                ctx.db.with_snapshot(|s| {
                                    s.module_online_states.get(&item.item_id).copied().unwrap_or(true)
                                })
                            });
                        merged_attrs.insert(2, if is_mod_online { 1.0 } else { 0.0 });
                        if is_mod_online {
                            fitted_online_ship = Some((eval_char_id, item.location_id));
                        }
                    }
                    for &aid in &[3u16, 9, 84, 267, 268, 269, 270] {
                        if let Some(&v) = dyn_attrs.get(&aid) {
                            merged_attrs.insert(aid, v);
                        }
                    }
                }
            }
        }
    }

    if raw_id > 0 && !is_public_only {
        crate::services::tactical_modules::apply_transient_item_attrs(ctx, raw_id, &mut merged_attrs);
    }
    if subloc_key_opt.is_some() {
        merged_attrs.insert(attr_ids::QUANTITY, qty as f64);
    }
    let dur_ms = merged_attrs
        .get(&73)
        .copied()
        .filter(|&v| v > 0.0)
        .or_else(|| merged_attrs.get(&51).copied().filter(|&v| v > 0.0))
        .unwrap_or(1_000.0)
        .max(0.0);
    let mut attr_entries: Vec<(PyRep, PyRep)> = merged_attrs
        .into_iter()
        .map(|(k, v)| (PyRep::Integer(k as i64), PyRep::Real(v)))
        .collect();
    attr_entries.sort_by_key(|(k, _)| k.as_i64().unwrap_or(0));

    let mut dyn_entries: Vec<(PyRep, PyRep)> = dyn_attrs
        .into_iter()
        .map(|(k, v)| (PyRep::Integer(k as i64), PyRep::Real(v)))
        .collect();
    dyn_entries.sort_by_key(|(k, _)| k.as_i64().unwrap_or(0));

    let var_reps: Vec<PyRep> = show_info.variations.into_iter().map(|v| PyRep::Integer(v as i64)).collect();
    let custom_name = if let Some((ref st, _, _)) = structure_opt {
        if !st.name.is_empty() {
            st.name.clone()
        } else {
            ctx.db
                .with_snapshot(|snap| snap.item_custom_names.get(&raw_id).cloned())
                .unwrap_or_default()
        }
    } else if raw_id > 0 {
        ctx.db.with_snapshot(|snap| snap.item_custom_names.get(&raw_id).cloned()).unwrap_or_default()
    } else {
        String::new()
    };
    let now_ft = ctx.now_client_sim_filetime_ticks();
    let inv_item = if subloc_key_opt.is_some() || is_public_only {
        PyRep::None
    } else if let Some(it) = ctx.db.get_item(raw_id) {
        eve_proto::DBRowDescriptor::inv_item_header().build_dbrow(item_to_packed_cells(ctx, &it))
    } else if let Some((ref st, _, _)) = structure_opt {
        let header = eve_proto::DBRowDescriptor::inv_item_header();
        super::fitting_module_cycles::helpers::build_structure_inv_item_dbrow(
            ctx,
            &header,
            raw_id,
            st.type_id,
            st.owner_corp_id,
            i64::from(st.solar_system_id),
            st.name.clone(),
        )
    } else {
        PyRep::None
    };

    let active_effects = match fitted_online_ship {
        Some((mod_owner_id, mod_ship_id)) => {
            let mut effs = crate::services::inventory_fitting::fitting_module_cycles::online_module_active_effects(
                raw_id,
                mod_owner_id,
                mod_ship_id,
                now_ft,
                true,
            );
            let is_mod_active = ctx.db.with_snapshot(|s| s.module_active_states.contains(&raw_id))
                || ctx
                    .ship_fittings
                    .read()
                    .ok()
                    .and_then(|sf| {
                        sf.get(&mod_ship_id).and_then(|f| {
                            f.modules.get(&raw_id).map(|m| {
                                matches!(
                                    m.state,
                                    eve_dogma::ModuleState::Active
                                        | eve_dogma::ModuleState::Overloaded
                                )
                            })
                        })
                    })
                    .unwrap_or(false);
            if is_mod_active {
                if let Some(eff_id) = crate::router::binding::effect_id_for_module_sde(
                    &ctx.sde,
                    show_info.type_id,
                    Some("defaultEffect"),
                )
                .or_else(|| {
                    ctx.sde
                        .types
                        .get(&show_info.type_id)
                        .and_then(|t| t.effect_ids.iter().copied().find(|&eid| eid != 16))
                        .map(|eid| eid as i64)
                }) {
                    if eff_id != 16 {
                        if let PyRep::Dict(ref mut entries) = effs {
                            entries.push((
                                PyRep::Integer(eff_id),
                                PyRep::List(vec![
                                    PyRep::Integer(raw_id),
                                    PyRep::Integer(mod_owner_id),
                                    PyRep::Integer(mod_ship_id),
                                    PyRep::None,
                                    PyRep::None,
                                    PyRep::List(Vec::new()),
                                    PyRep::Integer(eff_id),
                                    PyRep::Integer(now_ft),
                                    PyRep::Real(dur_ms),
                                    PyRep::Integer(1000),
                                ]),
                            ));
                        }
                    }
                }
            }
            effs
        }
        None => PyRep::Dict(Vec::new()),
    };

    let item_id_rep = subloc_key_opt
        .map(|(key_rep, _, _, _)| key_rep)
        .unwrap_or(PyRep::Integer(raw_id));

    Ok(PyRep::keyval([
        ("itemID", item_id_rep),
        ("invItem", inv_item),
        ("typeID", PyRep::Integer(show_info.type_id as i64)),
        ("typeName", PyRep::String(show_info.name)),
        ("customName", PyRep::String(custom_name)),
        ("groupID", PyRep::Integer(show_info.group_id as i64)),
        ("categoryID", PyRep::Integer(show_info.category_id as i64)),
        ("ownerID", owner_id),
        ("locationID", location_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("quantity", PyRep::Integer(qty as i64)),
        ("singleton", PyRep::Bool(singleton)),
        ("mass", PyRep::Real(show_info.mass)),
        ("volume", PyRep::Real(show_info.volume)),
        ("capacity", PyRep::Real(show_info.capacity)),
        ("portionSize", PyRep::Integer(show_info.portion_size as i64)),
        ("basePrice", PyRep::Real(show_info.base_price)),
        ("published", PyRep::Bool(show_info.published)),
        ("marketGroupID", show_info.market_group_id.map(|mg| PyRep::Integer(mg as i64)).unwrap_or(PyRep::None)),
        ("variationParentTypeID", show_info.variation_parent_type_id.map(|vp| PyRep::Integer(vp as i64)).unwrap_or(PyRep::None)),
        ("variations", PyRep::List(var_reps)),
        ("dynamicAttributes", PyRep::Dict(dyn_entries)),
        ("attributes", PyRep::Dict(attr_entries)),
        ("activeEffects", active_effects),
        ("time", PyRep::Integer(now_ft)),
        ("wallclockTime", PyRep::Integer(now_ft)),
    ]))
}

#[derive(Clone, Debug, Default)]
struct DogmaSessionCheckState {
    character_id: i64,
    ship_id: Option<i64>,
    solar_system_id: Option<u32>,
    station_id: Option<i64>,
    corporation_id: Option<i64>,
    check_count: u64,
    updated_at: u64,
}

const DOGMA_SESSION_CHECK_SLOT_KEY: &str = "fitting_dogma_im_session_checks";

#[derive(Default)]
struct DogmaSessionCheckSlot {
    entries: std::sync::RwLock<HashMap<(u64, u64), DogmaSessionCheckState>>,
}

fn dogma_session_check_store(ctx: &ServerContext) -> std::sync::Arc<DogmaSessionCheckSlot> {
    ctx.db
        .get_or_init_transient_runtime_slot(DOGMA_SESSION_CHECK_SLOT_KEY, DogmaSessionCheckSlot::default)
}

fn lookup_session_check_i64(
    spec: Option<&PyRep>,
    kwargs: &HashMap<String, PyRep>,
    keys: &[&str],
) -> Option<i64> {
    for &k in keys {
        if let Some(val) = kwargs.get(k).and_then(|v| v.as_i64()) {
            return Some(val);
        }
        if let Some(rep) = spec {
            if let Some(val) = rep.dict_get(k).and_then(|v| v.as_i64()) {
                return Some(val);
            }
        }
    }
    None
}

fn handle_dogma_set_session_check(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    let clear_requested =
        matches!(args.first(), Some(PyRep::None)) && kwargs.is_empty();
    let spec = args.first().filter(|a| !matches!(a, PyRep::None));

    if !clear_requested {
        if let Some(exp_char) = lookup_session_check_i64(spec, kwargs, &["charid", "charID"]) {
            if exp_char != char_id {
                return Err(BridgeRpcError {
                    code: "SessionCheckMismatch".into(),
                    message: format!(
                        "Session check charid {exp_char} does not match {char_id}"
                    ),
                    client_error: None,
                });
            }
        }
        if let Some(exp_sys) = lookup_session_check_i64(
            spec,
            kwargs,
            &["solarsystemid2", "solarsystemid", "solarSystemID"],
        ) {
            if session.solar_system_id.map(i64::from) != Some(exp_sys) {
                return Err(BridgeRpcError {
                    code: "SessionCheckMismatch".into(),
                    message: format!(
                        "Session check solarsystemid2 {exp_sys} does not match {:?}",
                        session.solar_system_id
                    ),
                    client_error: None,
                });
            }
        }
        if let Some(exp_ship) = lookup_session_check_i64(spec, kwargs, &["shipid", "shipID"]) {
            if session.ship_id != Some(exp_ship) {
                return Err(BridgeRpcError {
                    code: "SessionCheckMismatch".into(),
                    message: format!(
                        "Session check shipid {exp_ship} does not match {:?}",
                        session.ship_id
                    ),
                    client_error: None,
                });
            }
        }
        if let Some(exp_station) =
            lookup_session_check_i64(spec, kwargs, &["stationid", "stationID"])
        {
            if session.station_id != Some(exp_station) {
                return Err(BridgeRpcError {
                    code: "SessionCheckMismatch".into(),
                    message: format!(
                        "Session check stationid {exp_station} does not match {:?}",
                        session.station_id
                    ),
                    client_error: None,
                });
            }
        }
        if let Some(exp_corp) = lookup_session_check_i64(spec, kwargs, &["corpid", "corpID"]) {
            if session.corporation_id != Some(exp_corp) {
                return Err(BridgeRpcError {
                    code: "SessionCheckMismatch".into(),
                    message: format!(
                        "Session check corpid {exp_corp} does not match {:?}",
                        session.corporation_id
                    ),
                    client_error: None,
                });
            }
        }
    }

    let ship_in_db = session.ship_id.is_some_and(|sid| {
        ctx.db.with_snapshot(|snap| {
            if let Some(st) = snap.structures.get(&sid) {
                return st.state != "Destroyed"
                    && is_active_structure_controller_in_snap(snap, sid, char_id);
            }
            snap.items
                .get(&sid)
                .is_some_and(|it| it.owner_id == char_id)
        })
    });
    let fitting_valid = match session.ship_id {
        Some(sid) if ship_in_db => ctx.fit(char_id, sid).is_ok(),
        Some(_) => false,
        None => true,
    };

    let key = (ctx.instance_id, session.session_id);
    let slot = dogma_session_check_store(ctx);
    let (check_count, session_check_rep) = if clear_requested {
        let mut guard = slot.entries.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(&key);
        (0u64, PyRep::None)
    } else {
        let mut guard = slot.entries.write().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(key).or_default();
        entry.character_id = char_id;
        entry.ship_id = session.ship_id;
        entry.solar_system_id = session.solar_system_id;
        entry.station_id = session.station_id;
        entry.corporation_id = session.corporation_id;
        entry.check_count += 1;
        entry.updated_at = now_unix;
        let mut check_fields = vec![("charid", PyRep::Integer(entry.character_id))];
        if let Some(corp) = entry.corporation_id {
            check_fields.push(("corpid", PyRep::Integer(corp)));
        }
        if let Some(ship) = entry.ship_id {
            check_fields.push(("shipid", PyRep::Integer(ship)));
        }
        if let Some(sys) = entry.solar_system_id {
            check_fields.push(("solarsystemid2", PyRep::Integer(i64::from(sys))));
        }
        if let Some(station) = entry.station_id {
            check_fields.push(("stationid", PyRep::Integer(station)));
        }
        (entry.check_count, PyRep::keyval(check_fields))
    };

    Ok(PyRep::keyval([
        ("valid", PyRep::Bool(fitting_valid)),
        ("characterID", PyRep::Integer(char_id)),
        (
            "shipID",
            session.ship_id.map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
        (
            "solarSystemID",
            session
                .solar_system_id
                .map(|s| PyRep::Integer(i64::from(s)))
                .unwrap_or(PyRep::None),
        ),
        (
            "stationID",
            session
                .station_id
                .map(PyRep::Integer)
                .unwrap_or(PyRep::None),
        ),
        (
            "corporationID",
            session
                .corporation_id
                .map(PyRep::Integer)
                .unwrap_or(PyRep::None),
        ),
        (
            "boundObjectID",
            bound_entry
                .map(|b| PyRep::Integer(b.object_id))
                .unwrap_or(PyRep::None),
        ),
        ("sessionCheck", session_check_rep),
        ("fittingValid", PyRep::Bool(fitting_valid)),
        ("checkCount", PyRep::Integer(check_count as i64)),
        ("updatedAt", PyRep::Integer(now_unix as i64)),
    ]))
}

pub(crate) async fn handle_dogma_im(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        // parity: rpc:dogmaIM.SetSessionCheck
        ("dogmaIM", "SetSessionCheck") => {
            Some(handle_dogma_set_session_check(ctx, session, bound_entry, args, kwargs))
        }

        // rpc-lint: allow tools/client-harness/run_journeys bridge probe calls GetShipAttributes
        ("dogmaIM", "GetAllInfo") | ("dogmaIM", "GetShipAttributes") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ship_id) = bound_entry
                .map(|b| b.object_id)
                .filter(|&id| {
                    ctx.db.with_snapshot(|snap| {
                        // Check `snap.structures` BEFORE `snap.items` so dual-represented structures
                        // never bypass the active-controller check via `get_item(id).is_some()`.
                        if let Some(st) = snap.structures.get(&id) {
                            return st.state != "Destroyed"
                                && is_active_structure_controller_in_snap(snap, id, char_id);
                        }
                        snap.items.get(&id).is_some()
                    })
                })
                .or(session.ship_id)
            else {
                return Some(Err(BridgeRpcError { code: "NoActiveShip".into(), message: "No active ship in session".into(), client_error: None }));
            };

            let (ship_type_id, active_stance, entries, module_entries) =
                match evaluate_ship_dogma_attributes(ctx, char_id, ship_id) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };

            if method == "GetAllInfo" {
                Some(Ok(build_all_info(ctx, session, char_id, ship_id, ship_type_id, active_stance, entries, module_entries, args)))
            } else {
                Some(Ok(PyRep::Dict(entries)))
            }
        }

        ("shipStanceMgr", "SetShipStance") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (ship_id_opt, stance_type_id_opt) = if args.len() >= 2 {
                let explicit_ship_id = args.first().and_then(|a| a.as_i64());
                let valid_none = matches!(args.first(), Some(PyRep::None));
                if !valid_none && explicit_ship_id.is_none_or(|id| id <= 0) {
                    return Some(Err(BridgeRpcError {
                        code: "AccessDenied".into(),
                        message: "Cannot change stance on invalid ship target".into(),
                        client_error: None,
                    }));
                }
                (explicit_ship_id, args.get(1).and_then(|a| a.as_i64()))
            } else {
                (None, args.first().and_then(|a| a.as_i64()))
            };
            let Some(active_ship_id) = session.ship_id else {
                return Some(Err(BridgeRpcError { code: "NoActiveShip".into(), message: "No active ship in session".into(), client_error: None }));
            };
            let ship_id = ship_id_opt
                .filter(|&id| id > 0)
                .or_else(|| bound_entry.map(|b| b.object_id))
                .unwrap_or(active_ship_id);
            if ship_id != active_ship_id {
                return Some(Err(BridgeRpcError {
                    code: "AccessDenied".into(),
                    message: format!("Cannot change stance on non-active ship {ship_id}"),
                    client_error: None,
                }));
            }
            let Some(stance_arg) = stance_type_id_opt.filter(|&id| id > 0) else {
                return Some(Err(BridgeRpcError { code: "InvalidShipStance".into(), message: "SetShipStance requires a valid stance ID or typeID".into(), client_error: None }));
            };
            let now_ms = ctx.now_unix_secs().saturating_mul(1000);
            let mut fit = match ctx.fit(char_id, ship_id) {
                Ok(f) => f,
                Err(e) => return Some(Err(e)),
            };
            // V24.01 `shipstance.pyj` passes 1-based `shipmode/data.pyj` stance keys
            // (`1 = shipStanceDefense`, `2 = shipStanceSpeed`, `3 = shipStanceSniper`),
            // while internal/compat tests may pass group-1306 stance `type_id`s directly.
            let Some(stance_type_id) = eve_dogma::ShipFittingEngine::resolve_t3d_stance_type_id(
                fit.ship.type_id,
                stance_arg,
            ) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidShipStance".into(),
                    message: format!(
                        "Ship type {} cannot enter stance {stance_arg}",
                        fit.ship.type_id
                    ),
                    client_error: None,
                }));
            };
            if fit.active_stance_type_id.is_none() {
                fit.active_stance_type_id =
                    eve_dogma::ShipFittingEngine::default_t3d_stance_type_id(fit.ship.type_id);
            }
            if let Err(e) = fit.switch_ship_stance(stance_type_id, now_ms, &ctx.sde) {
                let code = if e.contains("Cooldown") {
                    "StanceSwitchCooldown"
                } else {
                    "InvalidShipStance"
                };
                return Some(Err(BridgeRpcError { code: code.into(), message: e, client_error: None }));
            }
            let max_vel = fit.ship.get_attribute(eve_sde::attr_ids::MAX_VELOCITY, &ctx.sde);
            // `ShipStanceButton.OnStanceActive`, `FittingController.OnStanceActive`, and
            // `spaceobjanimation.SetShipAnimationStance` all match against the V24 1-based
            // `shipmode/data.pyj` stance key (`1/2/3`), not the group-1306 item `type_id`.
            let active_stance_key = eve_dogma::ShipFittingEngine::t3d_stance_key(
                fit.ship.type_id,
                stance_type_id,
            )
            .map(i64::from)
            .unwrap_or_else(|| i64::from(stance_type_id));
            ctx.persist_fit_inputs(ship_id, &fit.persisted_inputs());
            ctx.invalidate_and_push_fit(ship_id);
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnStanceActive {
                    ship_id,
                    stance_id: active_stance_key,
                },
            );
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnModuleAttributeChanges {
                    changes: PyRep::List(vec![PyRep::Tuple(vec![
                        PyRep::String("OnModuleAttributeChange".into()),
                        PyRep::Integer(char_id),
                        PyRep::Integer(ship_id),
                        PyRep::Integer(eve_sde::attr_ids::MAX_VELOCITY as i64),
                        PyRep::Integer(ctx.now_client_sim_filetime_ticks()),
                        PyRep::Real(max_vel),
                        PyRep::Real(max_vel),
                        PyRep::None,
                    ])]),
                },
            );
            Some(Ok(PyRep::Integer(i64::from(stance_type_id))))
        }

        ("dogmaIM", "ItemGetInfo") => {
            Some(handle_item_get_info(ctx, session, args))
        }
        ("invbroker", "GetItemInfo") => {
            Some(handle_item_get_info(ctx, session, args))
        }
        ("invbroker", "GetDynamicItemInfo") => {
            Some(handle_item_get_info(ctx, session, args))
        }
        ("dogmaIM", "GetDynamicItemInfo") => {
            Some(handle_item_get_info(ctx, session, args))
        }

        ("dogmaIM", "DestroyFitting") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let Some(item_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError { code: "InvalidArgument".into(), message: "DestroyFitting requires itemID".into(), client_error: None }));
            };
            let undocked = session.station_id.is_none() && session.structure_id.is_none();
            if undocked {
                let now_unix = ctx.now_unix_secs();
                let has_weapons_timer = ctx.crimewatch.read().unwrap_or_else(|e| e.into_inner()).states.get(&char_id).is_some_and(|cw| cw.is_weapon_timer_active(now_unix));
                if has_weapons_timer {
                    return Some(Err(BridgeRpcError { code: "CannotRefitWithWeaponsTimer".into(), message: "Cannot destroy fitted modules or rigs in space while weapons timer is active".into(), client_error: None }));
                }
                let near_fitting_service = match (session.solar_system_id, session.ship_id) {
                    (Some(sys_id), Some(ship_id)) => is_near_in_space_fitting_service(ctx, sys_id, ship_id).await,
                    _ => false,
                };
                if !near_fitting_service {
                    return Some(Err(BridgeRpcError { code: "CannotUnfitInSpace".into(), message: "Destroying fittings in space requires being within range of an anchored, non-reinforced Mobile Depot or capital SMA".into(), client_error: None }));
                }
            }
            if let Some(sys_id) = session.solar_system_id {
                let loc_opt = ctx.db.with_snapshot(|snap| snap.items.get(&item_id).map(|i| i.location_id));
                if let Some(loc) = loc_opt {
                    if let Some(sys) = ctx.systems.get_handle(sys_id) {
                        if sys.has_active_module_cycle_sync(loc, item_id) {
                            return Some(Err(BridgeRpcError { code: "ModuleIsActive".into(), message: format!("Module {item_id} cannot be destroyed while active"), client_error: None }));
                        }
                        if sys.has_active_nanite_repair_sync(loc, item_id) {
                            return Some(Err(BridgeRpcError { code: "ModuleBeingRepaired".into(), message: format!("Module {item_id} cannot be destroyed while undergoing nanite repair"), client_error: None }));
                        }
                    }
                }
            }
            let old_ship_attrs = ctx
                .db
                .with_snapshot(|s| s.items.get(&item_id).map(|i| i.location_id))
                .and_then(|loc| {
                    ctx.fit(char_id, loc).ok().map(|f| {
                        crate::services::notify_emitters_skills_trade_godma::snapshot_ship_fitting_attrs(
                            ctx, &f,
                        )
                    })
                });
            let destroy_res = ctx.db.tx("dogma_destroy_fitting", |tx| {
                let snap = &mut *tx.snap;
                if let Some(item) = snap.items.get(&item_id) {
                    let loc = item.location_id;
                    let flag_u16 = item.flag as u16;
                    let slot_kind = classify_slot_flag(flag_u16);
                    let is_struct_slot = crate::domain::fitting::is_structure_fitting_slot_flag(item.flag);
                    let struct_opt = snap.structures.get(&loc);
                    if let Some(st) = struct_opt.filter(|st| is_struct_slot && item.owner_id == st.owner_corp_id) {
                        let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
                        if st.owner_corp_id != caller_corp {
                            return Err(BridgeRpcError { code: "StructureOwnershipViolation".into(), message: "Only the owning corporation can destroy structure fittings".into(), client_error: None });
                        }
                        if !crate::services::station_structure::structure_lifecycle_rpc::has_structure_manager_role(snap, session, char_id, caller_corp) {
                            return Err(BridgeRpcError { code: "InsufficientCorpRoles".into(), message: "Destroying structure fittings requires Director or Station Manager role".into(), client_error: None });
                        }
                    } else if item.owner_id != char_id {
                        return Err(BridgeRpcError { code: "ItemNotOwnedByCharacter".into(), message: "Cannot destroy an item not owned by character".into(), client_error: None });
                    } else if Some(item_id) == session.ship_id
                        || snap.characters.get(&char_id).is_some_and(|c| c.active_ship_id == item_id)
                        || (undocked && (Some(loc) != session.ship_id || !slot_kind.is_rack_slot()))
                        || (!undocked && flag_u16 != 4 && !slot_kind.is_rack_slot())
                    {
                        return Err(BridgeRpcError { code: "ItemNotFittedToActiveShip".into(), message: "DestroyFitting requires a fitted item".into(), client_error: None });
                    }
                    crate::services::fitting_containers_ships::check_item_lock_impound_asset_safety_in_snap(snap, item)?;
                    if snap.module_active_states.contains(&item_id) {
                        return Err(BridgeRpcError { code: "ModuleIsActive".into(), message: format!("Module {item_id} cannot be destroyed while active"), client_error: None });
                    }
                    if slot_kind == SlotKind::Subsystem {
                        let has_fitted_modules = snap.items.values().any(|other| {
                            other.location_id == loc && other.item_id != item_id && eve_dogma::is_toggleable_module_slot_flag(other.flag as u16) && ctx.sde.types.get(&other.type_id).is_none_or(|t| t.category_id != 8)
                        });
                        if has_fitted_modules {
                            return Err(BridgeRpcError { code: "SubsystemHasFittedModules".into(), message: "Cannot destroy a T3 Strategic Cruiser subsystem while modules are fitted".into(), client_error: None });
                        }
                    }
                    let old_flag = item.flag;
                    let found = (loc, old_flag as i64, item.type_id as i64, item.quantity as i64);
                    if eve_dogma::is_toggleable_module_slot_flag(flag_u16)
                        && ctx.sde.types.get(&item.type_id).is_none_or(|t| t.category_id != 8)
                    {
                        let charge_ids: Vec<i64> = snap
                            .items
                            .values()
                            .filter(|other| {
                                other.location_id == loc
                                    && other.flag == old_flag
                                    && other.item_id != item_id
                                    && ctx.sde.types.get(&other.type_id).is_some_and(|t| t.category_id == 8)
                            })
                            .map(|other| other.item_id)
                            .collect();
                        for cid in charge_ids {
                            snap.remove_system_cleanup_item(cid);
                        }
                    }
                    if let Some(banks) = snap.weapon_banks.get_mut(&loc) {
                        for list in banks.values_mut() {
                            list.retain(|&id| id != item_id);
                        }
                        banks.retain(|k, v| *k != item_id && v.len() > 1);
                    }
                    ServerContext::clear_persisted_module_overload(snap, loc, item_id);
                    snap.remove_system_cleanup_item(item_id);
                    // V24 client derives `OnModuleUnfitted` from explicit `loc=10, flag=147` (`#931` G4).
                    ServerContext::push_tx_fitted_item_trashed(
                        tx.effects,
                        &ctx.sde,
                        char_id,
                        item_id,
                        found.2,
                        found.3,
                        found.0,
                        found.1,
                    );
                    Ok(Some(found))
                } else {
                    Ok(None)
                }
            });
            let loc_opt = match destroy_res { Ok(v) => v, Err(e) => return Some(Err(e)) };
            if let Some((loc, _flag, _type_id, _qty)) = loc_opt {
                if let Some(sys_id) = session.solar_system_id {
                    if let Some(sys) = ctx.systems.get_handle(sys_id) {
                        let _ = sys.remove_module_cycle(loc, item_id).await;
                    }
                }
                let affected_ewar = crate::services::notify_emitters_space_dungeons::flush_module_profile_and_ewar_end(
                    ctx,
                    char_id,
                    session.solar_system_id,
                    loc,
                    item_id,
                );
                if let Some(sys_id) = session.solar_system_id {
                    if let Some(sys) = ctx.systems.get_handle(sys_id) {
                        for tid in affected_ewar {
                            let tp_mult = ctx.effective_target_painter_multiplier(tid);
                            sys.try_recompute_combat_attributes(tid, move |t_cs| {
                                t_cs.tp_sig_multiplier = (tp_mult > 1.0 + 1e-6).then_some(tp_mult);
                            });
                        }
                    }
                }
                crate::services::tactical_modules::remove_projected_remote_assistance(ctx, loc, item_id);
                ctx.invalidate_and_push_fit(loc);
                if let Ok(new_fit) = ctx.fit(char_id, loc) {
                    crate::services::notify_emitters_skills_trade_godma::emit_ship_fitting_attr_changes_from_fit(
                        ctx,
                        char_id,
                        loc,
                        old_ship_attrs.as_ref(),
                        &new_fit,
                        false,
                    );
                }
                // V24 `OnItemChange` (`loc=10, flag=147`) was declared in-tx via `Effects` (`#931` G4).
            }
            Some(Ok(PyRep::keyval([("itemID", PyRep::Integer(item_id)), ("destroyed", PyRep::Bool(true))])))
        }

        ("dogmaIM", "SetModuleOnline") => {
            let (_, _char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let _ship_id = args.first().and_then(|a| a.as_i64()).or(session.ship_id).unwrap_or(0);
            Some(
                crate::services::fitting_module_online::handle_dogma_set_module_online(
                    ctx, session, args,
                )
                .await,
            )
        }

        ("dogmaIM", "TakeModuleOffline") => {
            Some(
                crate::services::fitting_module_online::handle_dogma_take_module_offline(
                    ctx, session, args,
                )
                .await,
            )
        }

        ("dogmaIM", "AddTarget") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ship_id) = session.ship_id else {
                return Some(Err(BridgeRpcError { code: "NoActiveShip".into(), message: "No active ship in session".into(), client_error: None }));
            };
            let Some(target_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError { code: "InvalidArgument".into(), message: "AddTarget requires integer targetID".into(), client_error: None }));
            };
            if ctx.db.with_snapshot(|s| s.structures.contains_key(&ship_id)) {
                return Some(crate::services::structure_weapons_ops::handle_structure_add_target(ctx, session, char_id, ship_id, target_id).await);
            }
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(BridgeRpcError { code: "NoSolarSystem".into(), message: "Session is not in space".into(), client_error: None }));
            };
            if let Err(e) = crate::services::tourney_service::check_tourney_lock_restricted(ctx, sys_id, char_id) {
                return Some(Err(e));
            }
            let Some(sys) = ctx.systems.get_handle(sys_id) else {
                return Some(Err(BridgeRpcError::targeting_failed(
                    Some(ship_id),
                    Some(target_id),
                    eve_proto::UserErrorKey::CantShipNotPresent,
                    "ship_not_in_space",
                    format!("Ship ball {ship_id} not found in system"),
                )));
            };
            if crate::services::tactical_module_mechanics::is_untargetable_interdiction_probe(
                ctx, &sys, target_id,
            )
            .await
            {
                return Some(Err(BridgeRpcError::invalid_target(Some(target_id), None, "Interdiction Probe", "interdiction_probe_untargetable", "Interdiction probes cannot be targeted directly; use area-of-effect weapons")));
            }
            let is_upwell_target = target_id >= 1_000_000_000_000
                || ctx.db.with_snapshot(|s| s.structures.contains_key(&target_id));
            if is_upwell_target {
                crate::services::station_structure::structure_lifecycle_rpc::ensure_structure_ball_in_space(
                    ctx, sys_id, target_id,
                )
                .await;
            }
            let Some((_, ship_ball)) = sys.get_ball_snapshot(ship_id).await.unwrap_or(None) else {
                return Some(Err(BridgeRpcError::targeting_failed(Some(ship_id), Some(target_id), eve_proto::UserErrorKey::CantShipNotPresent, "ship_not_in_space", format!("Ship ball {ship_id} not found in system"))));
            };
            let Some((_, target_ball)) = sys.get_ball_snapshot(target_id).await.unwrap_or(None) else {
                return Some(Err(BridgeRpcError::targeting_failed(Some(ship_id), Some(target_id), eve_proto::UserErrorKey::TargetCantValidate, "target_not_present", format!("Target ball {target_id} not found in system"))));
            };

            if let Some(mut tcs) = sys.get_combat_state(target_id).await.ok().flatten() {
                if tcs.max_structure_hp > 0.0 && tcs.structure_hp <= 0.0 {
                    return Some(Err(BridgeRpcError::targeting_failed(Some(ship_id), Some(target_id), eve_proto::UserErrorKey::TargetCantValidate, "target_destroyed", format!("Target {target_id} is destroyed"))));
                }
                tcs.sync_action_breaks();
                if tcs.blocks_targeted_effect() {
                    return Some(Err(BridgeRpcError { code: "TargetInvulnerable".into(), message: format!("Target {target_id} is cloaked, tethered, or invulnerable to target locks"), client_error: None }));
                }
            }
            let fit = match ctx.fit(char_id, ship_id) {
                Ok(f) => f,
                Err(e) => return Some(Err(e)),
            };

            if let Ok(Some(cs)) = sys.get_combat_state(ship_id).await {
                if cs.ecm_jammed_remaining_s > 0.0 && !cs.ecm_jammed_by.contains(&target_id) {
                    return Some(Err(ship_jammed_rpc_error(ctx, target_id)));
                }
                if (cs.is_cloaked && cs.gate_cloak_remaining_ticks == 0) || cs.decloak_targeting_delay_remaining_s > 0.0 {
                    let cloak_key = if cs.is_cloaked && cs.gate_cloak_remaining_ticks == 0 { eve_proto::UserErrorKey::CantTargetWhileCloaked } else { eve_proto::UserErrorKey::DeniedTargetAfterCloak };
                    return Some(Err(BridgeRpcError::targeting_failed(Some(ship_id), Some(target_id), cloak_key, "cloak_or_decloak_delay", "Targeting systems cannot acquire lock while cloaked or during sensor recalibration delay")));
                }
            }

            let unapplied_triage_ship_bonus: usize = fit
                .modules
                .values()
                .filter(|fm| {
                    matches!(
                        fm.state,
                        eve_dogma::ModuleState::Active | eve_dogma::ModuleState::Overloaded
                    ) && !fit.ship.modifiers.iter().any(|m| {
                        m.source_item_id == fm.item_id
                            && m.target_attribute_id == attr_ids::MAX_LOCKED_TARGETS
                    })
                })
                .map(|fm| match fm.type_id {
                    27951 => 4usize,
                    4294 => 5usize,
                    _ => 0usize,
                })
                .sum();
            let raw_ship_max_locked = fit
                .ship
                .get_attribute(attr_ids::MAX_LOCKED_TARGETS, &ctx.sde);
            let ship_max = (if raw_ship_max_locked.is_finite() {
                raw_ship_max_locked.floor().max(0.0) as usize
            } else {
                0
            }) + unapplied_triage_ship_bonus;
            let max_range = fit.ship.get_attribute(attr_ids::MAX_TARGET_RANGE, &ctx.sde);
            if ship_max == 0 || !max_range.is_finite() || max_range <= 0.0 {
                return Some(Err(BridgeRpcError::targeting_failed(
                    Some(ship_id),
                    Some(target_id),
                    eve_proto::UserErrorKey::TargetingSystemsNotInstalled,
                    "no_targeting_systems",
                    format!(
                        "Ship type {} has no targeting systems installed (maxLockedTargets={ship_max}, maxTargetRange={max_range:.1} m)",
                        fit.ship.type_id
                    ),
                )));
            }

            let surface_offset = ship_ball.radius + target_ball.radius;
            let dist = ((ship_ball.position - target_ball.position).length() - surface_offset).max(0.0);
            if dist > max_range {
                return Some(Err(BridgeRpcError::targeting_too_far(Some(ship_id), Some(target_id), resolve_target_display_name(ctx, target_id), fit.ship.type_id as i64, dist, max_range, format!("Target distance ({dist:.1} m) exceeds maxTargetRange ({max_range:.1} m)"))));
            }
            let tm_lvl = ctx.character_skill_levels(char_id).get(&3429).copied().unwrap_or(0);
            let atm_lvl = ctx.character_skill_levels(char_id).get(&3430).copied().unwrap_or(0);
            let char_eval = fit
                .get_character_effective_attribute(attr_ids::MAX_LOCKED_TARGETS, &ctx.sde)
                .round()
                .max(0.0) as usize;
            let skill_char_max = 2 + (tm_lvl.min(5) as usize) + (atm_lvl.min(5) as usize);
            let skill_bottleneck = char_eval.max(skill_char_max) < ship_max;
            let max_locked = ship_max
                .min(char_eval.max(skill_char_max))
                .max(eve_dogma::compute_effective_max_locked_targets(ship_max, tm_lvl, atm_lvl));
            // Prune stale target locks whose target ball left the ballpark, warped, cloaked, or
            // moved outside `max_range_m` before `step()` ran, so despawned/broken targets never
            // permanently occupy server target slots (`#749`).
            let raw_locks = sys.get_target_locks(ship_id).await.unwrap_or_default();
            let mut current_locks = Vec::with_capacity(raw_locks.len());
            for existing_lock in raw_locks {
                let Some((_, tb)) = sys
                    .get_ball_snapshot(existing_lock.target_id)
                    .await
                    .unwrap_or(None)
                else {
                    let _ = sys.remove_target_lock(ship_id, existing_lock.target_id).await;
                    continue;
                };
                let tb_untarg = sys
                    .get_combat_state(existing_lock.target_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|mut c| { c.sync_action_breaks(); c.blocks_targeted_effect() });
                let tb_warping = matches!(tb.mode, eve_destiny::MovementMode::Warp { .. });
                let tb_out_of_range = existing_lock
                    .max_range_m
                    .is_some_and(|max_r| (ship_ball.position - tb.position).length() > max_r);
                if tb_untarg || tb_warping || tb_out_of_range {
                    let _ = sys.remove_target_lock(ship_id, existing_lock.target_id).await;
                    continue;
                }
                current_locks.push(existing_lock);
            }

            // Passive Targeter (`group_id == 82`, `feat:modules.passive-targeter`) suppresses `"otheradd"` yellow-box notification!
            let has_active_passive_targeter = fit.modules.values().any(|fm| {
                matches!(
                    fm.state,
                    eve_dogma::ModuleState::Active | eve_dogma::ModuleState::Overloaded
                ) && ctx.sde.types.get(&fm.type_id).is_some_and(|t| t.group_id == 82)
            });

            // If `target_id` is already locked on the server (e.g. client UI dropped it via local
            // `FailLockTarget` and re-issued `AddTarget`), return `locked = true` (`flag = 0`) with
            // the active target list instead of consuming an extra slot or failing `max_locked` (`#749`).
            if let Some(existing) = current_locks.iter().find(|l| l.target_id == target_id) {
                crate::services::space_destiny::break_ship_protection(
                    ctx, &sys, char_id, ship_id, crate::system_actor::ProtectionBreakReason::TargetLock,
                ).await;
                if existing.locked {
                    let locked_ids: Vec<PyRep> = current_locks
                        .iter()
                        .filter(|l| l.locked)
                        .map(|l| PyRep::Integer(l.target_id))
                        .collect();
                    return Some(Ok(add_target_reply(true, locked_ids)));
                }
                return Some(Ok(add_target_reply(false, Vec::new())));
            } else if current_locks.len() >= max_locked {
                return Some(Err(target_lock_cap_rpc_error_with_ids(
                    Some(ship_id),
                    Some(target_id),
                    max_locked,
                    skill_bottleneck,
                )));
            }

            let scan_res = fit.ship.get_attribute(attr_ids::SCAN_RESOLUTION, &ctx.sde).max(1.0);
            let raw_sig = sys
                .get_combat_state(target_id)
                .await
                .ok()
                .flatten()
                .map(|cs| cs.base_signature_radius.unwrap_or(cs.signature_radius))
                .filter(|&s| s > 0.0)
                .unwrap_or(0.0)
                .max(target_ball.radius)
                .max(35.0);
            let target_sig = ctx.effective_target_signature_radius(target_id, raw_sig);
            let lock_sec = eve_destiny::combat::compute_lock_time_seconds(scan_res, target_sig);
            let lock_time_ms = lock_sec * 1000.0;

            let lock = eve_destiny::TargetLock {
                target_id,
                lock_time_ms,
                remaining_lock_ms: lock_time_ms,
                locked: false,
                max_range_m: Some(max_range + surface_offset),
            };
            let protection_events = match sys.add_target_lock_breaking_protection(ship_id, lock).await {
                Ok(events) => events,
                Err(e) => return Some(Err(BridgeRpcError::targeting_failed(Some(ship_id), Some(target_id), if e.contains("tethered") { eve_proto::UserErrorKey::DeniedTethered } else { eve_proto::UserErrorKey::UnableToTarget }, "lock_actor_rejected", e))),
            };
            crate::services::space_destiny::emit_protection_break_notifications(ctx, char_id, ship_id, &protection_events);

            if !has_active_passive_targeter {
                if let Some(target_owner_id) = ctx
                    .db
                    .with_snapshot(|s| s.items.get(&target_id).map(|i| i.owner_id))
                    .filter(|&oid| oid != char_id && oid > 0)
                {
                    if let Some(scene) =
                        crate::router::notify_registry::BallparkScene::try_solar_system(
                            sys.solar_system_id,
                        )
                    {
                        ctx.emit_typed(
                            crate::router::NotificationTarget::Character(target_owner_id),
                            crate::router::notify_registry::OnTarget {
                                scene,
                                what: "otheradd".into(),
                                tid: ship_id,
                                reason: None,
                            },
                        );
                    }
                }
            }

            Some(Ok(add_target_reply(false, Vec::new())))
        }

        ("dogmaIM", "RemoveTarget") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ship_id) = session.ship_id else {
                return Some(Err(BridgeRpcError { code: "NoActiveShip".into(), message: "No active ship in session".into(), client_error: None }));
            };
            let Some(target_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError { code: "InvalidArgument".into(), message: "RemoveTarget requires targetID".into(), client_error: None }));
            };
            let in_space = session.station_id.is_none()
                && (session.structure_id.is_none() || session.structure_id == Some(ship_id));
            let (removed, sys_id_opt) =
                match (in_space, session.solar_system_id.filter(|&s| s > 0)) {
                    (true, Some(sys_id)) => match ctx.systems.get_handle(sys_id) {
                        Some(sys) => (
                            sys.remove_target_lock_quiet(ship_id, target_id)
                                .await
                                .unwrap_or(false),
                            Some(sys_id),
                        ),
                        None => (false, Some(sys_id)),
                    },
                    _ => (false, None),
                };
            crate::services::tactical_modules::clear_entosis_warmup_on_unlock(ctx, ship_id, Some(target_id));
            crate::services::combat_weapons_spool::clear_entropic_spools_on_target_unlock(ctx, ship_id, char_id, Some(target_id));
            if let (true, Some(sys_id)) = (removed, sys_id_opt) {
                if let Some(scene) =
                    crate::router::notify_registry::BallparkScene::try_solar_system(sys_id)
                {
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(char_id),
                        crate::router::notify_registry::OnTarget {
                            scene,
                            what: "lost".into(),
                            tid: target_id,
                            reason: None,
                        },
                    );
                }
                let _ = ctx.notify_target_events(char_id, &[("lost", target_id, "")]);
                if let Some(target_char) = ctx.db.with_snapshot(|s| {
                    let oid = s.items.get(&target_id)?.owner_id;
                    (oid != char_id && ctx.space_char_sys_in_snapshot(s, oid) == Some(sys_id))
                        .then_some(oid)
                }) {
                    let _ = ctx.notify_target_events(target_char, &[("otherlost", ship_id, "")]);
                }
            }
            Some(Ok(PyRep::Integer(target_id)))
        }

        ("dogmaIM", "ClearTargets") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ship_id) = session.ship_id else {
                return Some(Err(BridgeRpcError { code: "NoActiveShip".into(), message: "No active ship in session".into(), client_error: None }));
            };
            let (cleared_targets, sys_id_opt) = match (session.station_id, session.solar_system_id) {
                (None, Some(sys_id)) => match ctx.systems.get_handle(sys_id) {
                    Some(sys) => {
                        let prior = sys.get_target_locks(ship_id).await.unwrap_or_default();
                        let _ = sys.clear_target_locks_quiet(ship_id).await;
                        let locked_ids: Vec<i64> = prior.into_iter().filter(|l| l.locked).map(|l| l.target_id).collect();
                        (locked_ids, Some(sys_id))
                    }
                    None => (Vec::new(), Some(sys_id)),
                },
                _ => (Vec::new(), None),
            };
            crate::services::tactical_modules::clear_entosis_warmup_on_unlock(ctx, ship_id, None);
            crate::services::combat_weapons_spool::clear_entropic_spools_on_target_unlock(ctx, ship_id, char_id, None);
            if let Some(sys_id) = sys_id_opt {
                if !cleared_targets.is_empty() {
                    let target_chars: Vec<i64> = ctx.db.with_snapshot(|s| {
                        cleared_targets
                            .iter()
                            .filter_map(|tid| {
                                let oid = s.items.get(tid)?.owner_id;
                                if oid != char_id && s.characters.get(&oid).is_some_and(|c| c.station_id.is_none() && c.solar_system_id == sys_id) {
                                    Some(oid)
                                } else {
                                    None
                                }
                            })
                            .collect()
                    });
                    for target_char in target_chars {
                        let _ = ctx.notify_target_events(target_char, &[("otherlost", ship_id, "")]);
                    }
                    let _ = ctx.notify_target_events(char_id, &[("clear", 0, "")]);
                }
            }
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnTargetClear {
                    targets_to_skip: Vec::new(),
                },
            );
            Some(Ok(PyRep::None))
        }

        // parity: rpc:dogmaIM.GetTargets
        ("dogmaIM", "GetTargets") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if session.station_id.is_none() && session.structure_id.is_none() {
                if let (Some(sys_id), Some(ship_id)) = (session.solar_system_id, session.ship_id) {
                    if let Some(sys) = ctx.systems.get_handle(sys_id) {
                        let locks = sys.get_target_locks(ship_id).await.unwrap_or_default();
                        let ids = locks
                            .into_iter()
                            .map(|l| PyRep::Integer(l.target_id))
                            .collect();
                        return Some(Ok(PyRep::List(ids)));
                    }
                }
            }
            Some(Ok(PyRep::List(Vec::new())))
        }

        ("dogmaIM", "GetTargeters") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if session.station_id.is_none() && session.structure_id.is_none() {
                if let (Some(sys_id), Some(ship_id)) = (session.solar_system_id, session.ship_id) {
                    if let Some(sys) = ctx.systems.get_handle(sys_id) {
                        let view = sys.view();
                        let targeter_ids: Vec<PyRep> = view
                            .targeters_of(ship_id)
                            .map(PyRep::Integer)
                            .collect();
                        return Some(Ok(PyRep::List(targeter_ids)));
                    }
                }
            }
            Some(Ok(PyRep::List(Vec::new())))
        }

        ("dogmaIM", "LinkWeapons") | ("charFittingMgr", "LinkWeapons") => {
            run_weapon_pair_mutation(
                ctx,
                session,
                args,
                "masterID",
                "slaveID",
                true,
                |banks, master_id, slave_id| {
                    let mut destroyed = Vec::new();
                    let target_master = find_weapon_bank_master(banks, master_id).unwrap_or(master_id);
                    if find_weapon_bank_master(banks, slave_id) != Some(target_master) {
                        peel_module_from_weapon_banks(banks, slave_id, &mut destroyed);
                        let target_master =
                            find_weapon_bank_master(banks, master_id).unwrap_or(master_id);
                        let bank = banks
                            .entry(target_master)
                            .or_insert_with(|| vec![target_master]);
                        if !bank.contains(&target_master) {
                            bank.insert(0, target_master);
                        }
                        if !bank.contains(&slave_id) {
                            bank.push(slave_id);
                        }
                    }
                    destroyed
                },
            )
        }

        ("dogmaIM", "PeelAndLink") | ("charFittingMgr", "PeelAndLink") => {
            run_weapon_pair_mutation(
                ctx,
                session,
                args,
                "newModID",
                "targetBankModID",
                false,
                |banks, new_mod_id, target_bank_mod_id| {
                    let mut destroyed = Vec::new();
                    let target_before = find_weapon_bank_master(banks, target_bank_mod_id);
                    let src_before = find_weapon_bank_master(banks, new_mod_id);
                    if target_before.is_some() && src_before == target_before {
                        return destroyed;
                    }
                    peel_module_from_weapon_banks(banks, new_mod_id, &mut destroyed);
                    let target_master =
                        find_weapon_bank_master(banks, target_bank_mod_id).unwrap_or(target_bank_mod_id);
                    let list = banks
                        .entry(target_master)
                        .or_insert_with(|| vec![target_master]);
                    if !list.contains(&target_master) {
                        list.insert(0, target_master);
                    }
                    if !list.contains(&new_mod_id) {
                        list.push(new_mod_id);
                    }
                    destroyed
                },
            )
        }

        ("dogmaIM", "MergeModuleGroups") | ("charFittingMgr", "MergeModuleGroups") => {
            run_weapon_pair_mutation(
                ctx,
                session,
                args,
                "masterID",
                "otherMasterID",
                false,
                |banks, master_id, other_master_id| {
                    let target_master = find_weapon_bank_master(banks, master_id).unwrap_or(master_id);
                    let other_before = find_weapon_bank_master(banks, other_master_id);
                    if other_before == Some(target_master) {
                        return Vec::new();
                    }
                    let mut destroyed = Vec::new();
                    let other_modules = match other_before {
                        Some(other_master) => {
                            destroyed.push(other_master);
                            banks
                                .remove(&other_master)
                                .unwrap_or_else(|| vec![other_master_id])
                        }
                        None => vec![other_master_id],
                    };
                    let master_list = banks
                        .entry(target_master)
                        .or_insert_with(|| vec![target_master]);
                    if !master_list.contains(&target_master) {
                        master_list.insert(0, target_master);
                    }
                    for id in other_modules {
                        if !master_list.contains(&id) {
                            master_list.push(id);
                        }
                    }
                    destroyed
                },
            )
        }

        ("dogmaIM", "UnlinkModule") | ("charFittingMgr", "UnlinkModule") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = crate::router::RpcArgs::positional(args);
            let ship_id = match rpc.opt_positive_i64(0, "shipID") {
                Ok(v) => v.or(session.ship_id).unwrap_or(0),
                Err(e) => return Some(Err(e)),
            };
            let mod_id = match rpc.req_positive_i64(1, "moduleID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                if !snap.items.get(&ship_id).is_some_and(|s| s.owner_id == char_id) {
                    return Err(BridgeRpcError { code: "ShipOwnershipViolation".into(), message: format!("Ship {ship_id} is not owned by {char_id}"), client_error: None });
                }
                let mut destroyed = Vec::new();
                if let Some(banks) = snap.weapon_banks.get_mut(&ship_id) {
                    for list in banks.values_mut() {
                        list.retain(|&id| id != mod_id);
                    }
                    destroyed = banks.iter().filter(|(k, v)| **k == mod_id || v.len() <= 1).map(|(k, _)| *k).collect();
                    destroyed.sort_unstable();
                    banks.retain(|k, v| *k != mod_id && v.len() > 1);
                }
                Ok((destroyed, crate::services::combat_crimewatch::combat_weapons_spool::build_weapon_banks_dict(snap, ship_id)))
            });
            Some(res.map(|(destroyed, info)| {
                crate::services::combat_crimewatch::combat_weapons_spool::notify_weapon_banks_updated(ctx, char_id, ship_id, &destroyed, &info);
                PyRep::None
            }))
        }

        ("dogmaIM", "DestroyWeaponBank") | ("charFittingMgr", "DestroyWeaponBank") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = crate::router::RpcArgs::positional(args);
            let ship_id = match rpc.opt_positive_i64(0, "shipID") {
                Ok(v) => v.or(session.ship_id).unwrap_or(0),
                Err(e) => return Some(Err(e)),
            };
            let master_id = match rpc.req_positive_i64(1, "masterID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                if !snap.items.get(&ship_id).is_some_and(|s| s.owner_id == char_id) {
                    return Err(BridgeRpcError { code: "ShipOwnershipViolation".into(), message: format!("Ship {ship_id} is not owned by {char_id}"), client_error: None });
                }
                let removed = snap.weapon_banks.get_mut(&ship_id).and_then(|b| b.remove(&master_id)).is_some();
                let destroyed = if removed { vec![master_id] } else { Vec::new() };
                Ok((destroyed, crate::services::combat_crimewatch::combat_weapons_spool::build_weapon_banks_dict(snap, ship_id)))
            });
            Some(res.map(|(destroyed, info)| {
                crate::services::combat_crimewatch::combat_weapons_spool::notify_weapon_banks_updated(ctx, char_id, ship_id, &destroyed, &info);
                PyRep::None
            }))
        }

        ("dogmaIM", "LinkAllWeapons") | ("charFittingMgr", "LinkAllWeapons") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let ship_id = match crate::router::RpcArgs::positional(args).opt_positive_i64(0, "shipID") {
                Ok(v) => v.or(session.ship_id).unwrap_or(0),
                Err(e) => return Some(Err(e)),
            };
            let res = crate::services::combat_crimewatch::combat_weapons_spool::handle_link_all_weapons_atomic(
                ctx,
                Some(session),
                char_id,
                ship_id,
                true,
            );
            Some(res)
        }

        ("dogmaIM", "UnlinkAllModules") | ("charFittingMgr", "UnlinkAllModules") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let ship_id = match crate::router::RpcArgs::positional(args).opt_positive_i64(0, "shipID") {
                Ok(v) => v.or(session.ship_id).unwrap_or(0),
                Err(e) => return Some(Err(e)),
            };
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                if !snap.items.get(&ship_id).is_some_and(|s| s.owner_id == char_id) {
                    return Err(BridgeRpcError { code: "ShipOwnershipViolation".into(), message: format!("Ship {ship_id} is not owned by {char_id}"), client_error: None });
                }
                let mut destroyed: Vec<i64> = snap.weapon_banks.remove(&ship_id).map(|b| b.into_keys().collect()).unwrap_or_default();
                destroyed.sort_unstable();
                Ok(destroyed)
            });
            Some(res.map(|destroyed| {
                crate::services::combat_crimewatch::combat_weapons_spool::notify_weapon_banks_updated(ctx, char_id, ship_id, &destroyed, &PyRep::Dict(Vec::new()));
                PyRep::None
            }))
        }

        ("dogmaIM", "LoadAmmo") => Some(crate::services::notify_emitters_seasons_tactical::handle_load_ammo(ctx, session, args)),

        ("dogmaIM", "UnloadAmmo") => Some(handle_unload_ammo(ctx, session, args)),

        ("dogmaIM", "GetLayerDamageValuesByItems") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut item_ids: Vec<i64> = match args.first() {
                Some(PyRep::Integer(id)) if *id > 0 => vec![*id],
                arg => crate::services::combat_crimewatch::extract_id_collection(arg)
                    .into_iter()
                    .filter(|id| *id > 0)
                    .collect(),
            };
            if item_ids.is_empty() {
                if let Some(sid) = session.ship_id {
                    item_ids.push(sid);
                } else {
                    item_ids.push(1);
                }
            }
            // Issue #990: V24.01 `eveDrones/droneDamageTracker.pyj` & `eveInflight/damageStateValue.pyj`
            // unpack `shieldInfo` as `(shieldRatio, tauMs = rechargeMs / 5.0, simTimeFt)` and evaluate
            // `exp((time - blue.os.GetSimTime()) / 10000.0 / tau)`. Anchor `sim_ft` to real OS wallclock
            // FILETIME ticks (`host_wall_unix_secs_and_nanos`) so GM virtual-clock advances without
            // `DoSimClockRebase` never push `time` into the client's future and overflow `math.exp`.
            let (secs, nanos) = eve_db::clock::host_wall_unix_secs_and_nanos();
            let sim_ft = (secs as i64 + 11_644_473_600) * 10_000_000 + (nanos as i64 / 100);
            // Resolve on-grid structure visibility BEFORE acquiring the DB snapshot lock to uphold
            // lock hierarchy (`Systems -> Ballpark -> Database`).
            let on_grid_visible: std::collections::HashSet<i64> = if session.station_id.is_none()
                && session.structure_id.is_none()
                && session.ship_id.is_some()
                && session.solar_system_id.is_some()
            {
                let struct_candidates: Vec<(i64, u32)> = ctx.db.with_snapshot(|snap| {
                    item_ids
                        .iter()
                        .filter_map(|&iid| {
                            snap.structures
                                .get(&iid)
                                .filter(|st| st.state != "Destroyed")
                                .map(|st| (iid, st.solar_system_id))
                        })
                        .collect()
                });
                struct_candidates
                    .into_iter()
                    .filter(|&(iid, sys_id)| is_on_grid_visible_ball(ctx, session, iid, sys_id))
                    .map(|(iid, _)| iid)
                    .collect()
            } else {
                std::collections::HashSet::new()
            };
            let now_unix = ctx.now_unix();
            let entries: Vec<(PyRep, PyRep)> = ctx.db.with_snapshot(|snap| {
                let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
                item_ids
                    .into_iter()
                    .map(|iid| {
                        // Check `snap.structures` BEFORE `snap.items` so live structure HP and
                        // FullPower shield scaling apply even for item-backed structure records (#1782).
                        let (armor_dmg, hull_dmg, shield_cur, shield_cap, recharge_ms) =
                            if let Some(st) = snap.structures.get(&iid) {
                                let authorized = st.state != "Destroyed"
                                    && (is_gm_session(session)
                                        || is_active_structure_controller_in_snap(snap, iid, char_id)
                                        || snap
                                            .characters
                                            .get(&char_id)
                                            .is_some_and(|c| c.structure_id == Some(iid))
                                        || on_grid_visible.contains(&iid)
                                        || can_gunner_access_structure_combat(ctx, snap, st, char_id));
                                if authorized {
                                    let t_opt = ctx.sde.types.get(&st.type_id);
                                    let prof_opt =
                                        crate::services::station_structure::structure_lifecycle::structure_profile(
                                            ctx,
                                            st.type_id,
                                        );
                                    let def_armor = prof_opt
                                        .as_ref()
                                        .map(|p| p.armor_hp)
                                        .filter(|&v| v > 0.0)
                                        .or_else(|| {
                                            t_opt.and_then(|t| {
                                                t.default_attributes
                                                    .get(&eve_sde::attr_ids::ARMOR_HP)
                                                    .copied()
                                            })
                                        })
                                        .unwrap_or(0.0);
                                    let def_hull = prof_opt
                                        .as_ref()
                                        .map(|p| p.hull_hp)
                                        .filter(|&v| v > 0.0)
                                        .or_else(|| {
                                            t_opt.and_then(|t| {
                                                t.default_attributes
                                                    .get(&eve_sde::attr_ids::HP_STRUCT)
                                                    .copied()
                                            })
                                        })
                                        .unwrap_or(0.0);
                                    let def_shield = prof_opt
                                        .as_ref()
                                        .map(|profile| {
                                            let power_now =
                                                crate::services::station_structure::structure_lifecycle::power_state(
                                                    ctx,
                                                    snap,
                                                    &ext,
                                                    st,
                                                    now_unix,
                                                );
                                            crate::services::station_structure::structure_lifecycle::effective_max_shield(
                                                ctx,
                                                snap,
                                                profile,
                                                iid,
                                                power_now,
                                            )
                                        })
                                        .filter(|&v| v > 0.0)
                                        .or_else(|| {
                                            t_opt.and_then(|t| {
                                                t.default_attributes
                                                    .get(&eve_sde::attr_ids::SHIELD_CAPACITY)
                                                    .copied()
                                            })
                                        })
                                        .unwrap_or(400.0);
                                    let recharge = t_opt
                                        .and_then(|t| t.default_attributes.get(&479).copied())
                                        .filter(|&v| v > 0.0)
                                        .unwrap_or(100_000.0);
                                    let armor_dmg = if def_armor > 0.0 && st.armor_hp.is_finite() {
                                        (def_armor - st.armor_hp).clamp(0.0, def_armor)
                                    } else {
                                        0.0
                                    };
                                    let hull_dmg = if def_hull > 0.0 && st.hull_hp.is_finite() {
                                        (def_hull - st.hull_hp).clamp(0.0, def_hull)
                                    } else {
                                        0.0
                                    };
                                    let shield_cur = if st.shield_hp.is_finite() {
                                        st.shield_hp.max(0.0)
                                    } else {
                                        0.0
                                    };
                                    (
                                        armor_dmg,
                                        hull_dmg,
                                        shield_cur,
                                        def_shield.max(1.0),
                                        recharge,
                                    )
                                } else {
                                    (0.0, 0.0, 400.0, 400.0, 100_000.0)
                                }
                            } else {
                                snap.items
                                    .get(&iid)
                                    .filter(|it| it.owner_id == char_id || is_gm_session(session))
                                    .map(|it| {
                                        let state =
                                            crate::sp6_lifecycle::read_unified_ship_damage_state(
                                                ctx,
                                                snap,
                                                iid,
                                                it.type_id,
                                                None,
                                            );
                                        let recharge = it
                                            .dynamic_attributes
                                            .get(&479)
                                            .copied()
                                            .or_else(|| {
                                                ctx.sde
                                                    .types
                                                    .get(&it.type_id)
                                                    .and_then(|t| {
                                                        t.default_attributes.get(&479).copied()
                                                    })
                                            })
                                            .filter(|&v| v > 0.0)
                                            .unwrap_or(100_000.0);
                                        (
                                            state.armor_damage,
                                            state.hull_damage,
                                            state.shield_hp,
                                            state.max_shield,
                                            recharge,
                                        )
                                    })
                                    .unwrap_or((0.0, 0.0, 400.0, 400.0, 100_000.0))
                            };
                        let shield_ratio = (shield_cur / shield_cap.max(1.0)).clamp(0.0, 1.0);
                        let tau_ms = (recharge_ms / 5.0).max(1.0);
                        let kv = PyRep::keyval([
                            (
                                "shieldInfo",
                                PyRep::Tuple(vec![
                                    PyRep::Real(shield_ratio),
                                    PyRep::Real(tau_ms),
                                    PyRep::Integer(sim_ft),
                                ]),
                            ),
                            ("armorDamage", PyRep::Real(armor_dmg)),
                            ("hullDamage", PyRep::Real(hull_dmg)),
                        ]);
                        (PyRep::Integer(iid), kv)
                    })
                    .collect()
            });
            Some(Ok(PyRep::Dict(entries)))
        }

        _ => None,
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
    Box::pin(async move {
        let res = handle_dogma_im(ctx, session, bound_entry, service, method, args, kwargs).await;
        if matches!(res, Some(Ok(_))) {
            crate::services::space_destiny::space_nav_travel::post_inventory_fitting_hook(
                ctx,
                session,
                bound_entry,
                method,
                args,
            )
            .await;
        }
        res
    })
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("dogmaIM", "SetSessionCheck", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetAllInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetShipAttributes", RpcDispatchHandler::BoundAsync(dispatch_rpc)), // rpc-lint: allow tools/client-harness/run_journeys bridge probe calls GetShipAttributes
    rpc_entry("shipStanceMgr", "SetShipStance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "ItemGetInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "GetItemInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "GetDynamicItemInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetDynamicItemInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "DestroyFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "SetModuleOnline", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "TakeModuleOffline", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "AddTarget", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "RemoveTarget", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "ClearTargets", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetTargets", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetTargeters", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "LinkWeapons", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "LinkWeapons", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "PeelAndLink", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "PeelAndLink", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "MergeModuleGroups", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "MergeModuleGroups", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "UnlinkModule", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "UnlinkModule", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "DestroyWeaponBank", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "DestroyWeaponBank", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "LinkAllWeapons", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "LinkAllWeapons", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "UnlinkAllModules", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("charFittingMgr", "UnlinkAllModules", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "LoadAmmo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "UnloadAmmo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetLayerDamageValuesByItems", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "fitting_dogma_im_tests.rs"]
mod fitting_dogma_im_tests;

