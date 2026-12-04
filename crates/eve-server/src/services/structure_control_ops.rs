//! `structure_control_ops` — Structure command/gunnery control (`TakeControl`, `BoardStructure`,
//! `ReleaseControl`, `EjectFromStructure`, `GetStructurePilot`), undock control release, and
//! SDE-driven unpiloted Standup weapon auto-defense ticks (`feat:structures.board-structure`,
//! `feat:structures.defense-settings`).
#![forbid(unsafe_code)]

use super::station_structure::structure_lifecycle::{structure_profile, HullClass};
use super::station_structure::structure_upwell_ops::{
    self as ops, apply_pending_profile_applications_with_snap, emit_ship_session_change,
    load_ext_state, save_ext_state,
};
use super::structure_acl_defense_rules::evaluate_auto_defense_target;
use crate::router::notify_registry::{
    OnAssumeStructureControl, OnRelinquishStructureControl, OnSessionChanged,
    OnStructureTargetRemoved,
};
use crate::router::{NotificationTarget, ServerContext};
use eve_db::WorldStateSnapshot;
use eve_destiny::{DamageVector, TargetLock};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::is_npc_corp_id_range;
use glam::DVec3;

/// Maximum boarding proximity (m) beyond structure radius for FLEX structures (`2,500 m`).
pub const FLEX_BOARDING_PROXIMITY_M: f64 = 2_500.0;
/// Standup Point Defense Battery (`35926` / `47327`) maximum point-blank range (`25,000 m`).
pub const STANDUP_PDB_RANGE_M: f64 = 25_000.0;

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

fn arg_i64(args: &[PyRep], idx: usize) -> Option<i64> {
    args.get(idx).and_then(|a| a.as_i64())
}

fn clear_forced_ship_sync(ctx: &ServerContext, char_id: i64) {
    let mut s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
    s.forced_session_ship_sync.remove(&char_id);
}

fn take_forced_ship_sync(ctx: &ServerContext, char_id: i64) -> Option<(i64, Option<i64>)> {
    let mut s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
    s.forced_session_ship_sync.remove(&char_id)
}

fn set_forced_ship_sync(ctx: &ServerContext, pilot_id: i64, entry: (i64, Option<i64>)) {
    let mut s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
    s.forced_session_ship_sync.insert(pilot_id, entry);
}

#[allow(clippy::type_complexity)]
fn read_forced_session_syncs(
    ctx: &ServerContext,
    cid: i64,
) -> (
    Option<(i64, Option<i64>, u64)>,
    Option<(i64, Option<i64>, u64)>,
    Option<Option<i64>>,
    Option<(i64, Option<i64>)>,
) {
    let s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
    (
        s.forced_session_corp_sync.get(&cid).copied(),
        s.forced_session_corp_sync_db_baseline.get(&cid).copied(),
        s.forced_war_faction_sync_db_baseline.get(&cid).copied(),
        s.forced_session_ship_sync.get(&cid).copied(),
    )
}

fn record_forced_corp_sync_baseline(
    ctx: &ServerContext,
    cid: i64,
    db_tuple: (i64, Option<i64>, u64),
) {
    let mut s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
    s.forced_session_corp_sync_db_baseline.insert(cid, db_tuple);
}

fn queue_forced_corp_sync_local(
    ctx: &ServerContext,
    char_id: i64,
    corp_id: i64,
    alliance_id: Option<i64>,
    corp_role: u64,
) {
    let val = (corp_id, alliance_id, corp_role);
    let mut s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
    s.forced_session_corp_sync.insert(char_id, val);
    s.forced_session_corp_sync_db_baseline.insert(char_id, val);
}

pub(crate) fn is_structure_combat_operational(
    ctx_opt: Option<&ServerContext>,
    st: &eve_db::UpwellStructureRecord,
) -> bool {
    if !matches!(
        st.state.as_str(),
        "ShieldVulnerable" | "ArmorReinforced" | "ArmorVulnerable" | "HullReinforced" | "HullVulnerable"
    ) {
        return false;
    }
    if st.quantum_core_installed {
        return true;
    }
    if let Some(ctx) = ctx_opt {
        structure_profile(ctx, st.type_id).is_some_and(|p| p.hull_class == HullClass::Flex && p.core_type_id.is_none())
    } else {
        matches!(st.type_id, 35_840 | 35_841 | 37_534 | 81_826)
    }
}

pub(crate) fn can_character_control_structure_with_profile(
    snap: &WorldStateSnapshot,
    ext: &ops::StructureExtendedState,
    st: &eve_db::UpwellStructureRecord,
    prof_opt: Option<&ops::StructureAccessProfile>,
    char_id: i64,
) -> bool {
    verify_control_acl_or_role_with_profile(snap, ext, st, prof_opt, char_id).is_ok()
}

fn verify_control_acl_or_role(
    snap: &WorldStateSnapshot,
    ext: &ops::StructureExtendedState,
    st: &eve_db::UpwellStructureRecord,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    verify_control_acl_or_role_with_profile(snap, ext, st, ext.access_profiles.get(&st.structure_id), char_id)
}

fn verify_control_acl_or_role_with_profile(
    snap: &WorldStateSnapshot,
    ext: &ops::StructureExtendedState,
    st: &eve_db::UpwellStructureRecord,
    prof_opt: Option<&ops::StructureAccessProfile>,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    verify_control_acl_or_role_with_profile_at(snap, None, ext, st, prof_opt, char_id, 0)
}

fn resolve_verified_defense_acl_corp_and_alliance(
    snap: &WorldStateSnapshot, sde_opt: Option<&eve_sde::SdeRegistry>, char_id: i64,
) -> (i64, i64) {
    if let Some(sde) = sde_opt {
        let actor = eve_db::CorpActor::resolve(snap, sde, char_id, 0);
        return if actor.is_player_corp_member() { (actor.corp_id, actor.alliance_id.unwrap_or(0)) } else { (0, 0) };
    }
    let Some(ch) = snap.characters.get(&char_id) else { return (0, 0); };
    let corp_id = ch.corporation_id;
    if corp_id <= 0 || is_npc_corp_id_range(corp_id) { return (0, 0); }
    let Some(corp) = snap.corporations.get(&corp_id) else { return (0, 0); };
    if eve_db::is_excluded_corp_member(corp, char_id) { return (0, 0); }
    let ally = snap.alliances.alliance_of_corp(corp_id).unwrap_or(0);
    (corp_id, ally)
}

fn has_defense_acl_permission_with_sde(
    snap: &WorldStateSnapshot, sde_opt: Option<&eve_sde::SdeRegistry>, ext: &ops::StructureExtendedState,
    prof_opt: Option<&ops::StructureAccessProfile>, char_id: i64,
) -> Result<bool, BridgeRpcError> {
    let Some(p) = prof_opt else { return Ok(false); };
    let raw_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
    let (verified_corp, verified_ally) = resolve_verified_defense_acl_corp_and_alliance(snap, sde_opt, char_id);
    if p.blocked_characters.contains(&char_id) || p.defense_blocked_characters.contains(&char_id)
        || (raw_corp > 0 && p.blocked_corporations.contains(&raw_corp))
        || (verified_ally > 0 && p.blocked_alliances.contains(&verified_ally))
    {
        return Err(err("DefenseAccessDenied", format!("Character {char_id} (corp {raw_corp}, alliance {verified_ally}) is blocked by structure profile")));
    }
    use crate::services::structure_acl_defense_rules::{is_acl_role_allowed, is_acl_role_excluded};
    for &gid in &p.defense_group_ids {
        if let Some(grp) = ext.owner_groups.get(&gid) {
            if grp.members.get(&char_id).copied().is_some_and(is_acl_role_excluded)
                || (raw_corp > 0 && grp.members.get(&raw_corp).copied().is_some_and(is_acl_role_excluded))
                || (verified_ally > 0 && grp.members.get(&verified_ally).copied().is_some_and(is_acl_role_excluded))
            {
                return Err(err("DefenseAccessDenied", format!("Character {char_id} is blocked in defense access group {gid}")));
            }
        }
    }
    Ok(p.defense_allowed_characters.contains(&char_id)
        || p.defense_group_ids.iter().any(|gid| {
            ext.owner_groups.get(gid).is_some_and(|g| {
                g.members.get(&0).copied().is_some_and(is_acl_role_allowed)
                    || g.members.get(&char_id).copied().is_some_and(is_acl_role_allowed)
                    || (verified_corp > 0 && g.members.get(&verified_corp).copied().is_some_and(is_acl_role_allowed))
                    || (verified_ally > 0 && g.members.get(&verified_ally).copied().is_some_and(is_acl_role_allowed))
            })
        }))
}

pub(crate) fn verify_control_acl_or_role_with_profile_at(
    snap: &WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    ext: &ops::StructureExtendedState,
    st: &eve_db::UpwellStructureRecord,
    prof_opt: Option<&ops::StructureAccessProfile>,
    char_id: i64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if !has_defense_acl_permission_with_sde(snap, sde_opt, ext, prof_opt, char_id)? {
        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        if st.owner_corp_id != caller_corp {
            return Err(err(
                "DefenseAccessDenied",
                format!(
                    "Character {char_id} does not belong to owning corp {} of structure {} and has no defense ACL permission",
                    st.owner_corp_id, st.structure_id
                ),
            ));
        }
        crate::services::station_structure::structure_upwell_ops::require_structure_control_role_at(
            snap, char_id, st, now_unix,
        )?;
    }
    Ok(())
}

async fn engage_structure_control(
    ctx: &ServerContext,
    session: &mut SessionState,
    structure_id: i64,
    char_id: i64,
    board_mode: bool,
) -> Result<u32, BridgeRpcError> {
    let (sys_id, struct_type_id, is_flex, struct_pos) = ctx.db.with_snapshot(|snap| {
        let st = snap
            .structures
            .get(&structure_id)
            .ok_or_else(|| err("StructureNotFound", format!("Structure {structure_id} does not exist")))?;
        if st.state == "Destroyed" {
            return Err(err(
                "StructureDestroyed",
                format!("Structure {structure_id} has been destroyed"),
            ));
        }
        if !is_structure_combat_operational(Some(ctx), &st) {
            return Err(err(
                "StructureNotOperational",
                format!("Structure {structure_id} is in state '{}' (cored={}) and cannot be controlled", st.state, st.quantum_core_installed),
            ));
        }
        let prof = structure_profile(ctx, st.type_id);
        let is_flex = prof.as_ref().is_some_and(|p| p.hull_class == HullClass::Flex);
        Ok((st.solar_system_id, st.type_id, is_flex, DVec3::from_array(st.position)))
    })?;

    if is_flex {
        let ship_id = session
            .ship_id
            .ok_or_else(|| err("NoActiveShip", "Must be in an active ship in space to control a FLEX structure"))?;
        if session.solar_system_id != Some(sys_id) {
            return Err(err(
                "OutOfBoardingRange",
                format!("Must be in solar system {sys_id} to control FLEX structure {structure_id}"),
            ));
        }
        let sys_handle_opt = ctx.systems.get_handle(sys_id);
        let struct_ball_radius = if let Some(ref sys_handle) = sys_handle_opt {
            sys_handle
                .get_ball_snapshot(structure_id)
                .await
                .ok()
                .flatten()
                .map(|(_, b)| b.radius)
        } else {
            None
        };
        let (struct_radius, _) = crate::services::space_warp_jump::resolve_physical_radius(
            ctx,
            Some(struct_type_id),
            Some(structure_id),
            crate::services::space_warp_jump::PhysicalRadiusInput {
                item_radius: struct_ball_radius,
                ..Default::default()
            },
        );
        let live_ship_ball = if let Some(ref sys_handle) = sys_handle_opt {
            sys_handle
                .get_ball_snapshot(ship_id)
                .await
                .map_err(|e| err("DestinyQueryFailed", e))?
        } else {
            None
        };
        let (ship_pos, ship_radius) = if let Some((_, sb)) = live_ship_ball {
            let eff = crate::services::space_warp_jump::resolve_ship_ball_for_perimeter(ctx, &sb);
            (eff.position, eff.radius)
        } else if let Some((pos, ship_tid)) = ctx.db.with_snapshot(|snap| {
            let pos = snap.item_positions.get(&ship_id).copied().map(DVec3::from_array)?;
            let tid = snap.items.get(&ship_id).map(|i| i.type_id);
            Some((pos, tid))
        }) {
            let (sr, _) = crate::services::space_warp_jump::resolve_physical_radius(
                ctx,
                ship_tid,
                Some(ship_id),
                crate::services::space_warp_jump::PhysicalRadiusInput::default(),
            );
            (pos, sr)
        } else {
            return Err(err(
                "OutOfBoardingRange",
                format!("Ship {ship_id} has no live position in solar system {sys_id}"),
            ));
        };
        let max_range = struct_radius + ship_radius + FLEX_BOARDING_PROXIMITY_M;
        if ship_pos.distance(struct_pos) > max_range {
            return Err(err(
                "OutOfBoardingRange",
                format!(
                    "Ship {ship_id} must be within {:.0} m of FLEX structure {structure_id} to assume control",
                    max_range
                ),
            ));
        }
    } else if session.structure_id != Some(structure_id) {
        return Err(err(
            "NotDockedInStructure",
            format!("Must be docked in structure {structure_id} to take control"),
        ));
    }

    let now_unix = ctx.now_unix();
    let (released, verify_err) = ctx.db.try_with_mut_snapshot(|snap| {
        let st = snap
            .structures
            .get(&structure_id)
            .cloned()
            .ok_or_else(|| err("StructureNotFound", format!("Structure {structure_id} does not exist")))?;
        if st.state == "Destroyed" {
            return Err(err(
                "StructureDestroyed",
                format!("Structure {structure_id} has been destroyed"),
            ));
        }
        if !is_structure_combat_operational(Some(ctx), &st) {
            return Err(err(
                "StructureNotOperational",
                format!("Structure {structure_id} is in state '{}' (cored={}) and cannot be controlled", st.state, st.quantum_core_installed),
            ));
        }
        let mut ext = load_ext_state(snap);
        let released = apply_pending_profile_applications_with_snap(snap, &mut ext, now_unix);
        if let Err(e) = crate::services::structure_profile_services::require_structure_service_access_in_snap(
            Some(ctx),
            snap,
            structure_id,
            char_id,
            crate::services::structure_profile_services::StructureServiceKind::StructureControl,
            now_unix,
        ) {
            return Ok((released, Some(e)));
        }
        let already_ctrl = ext.active_pilot_by_structure.get(&structure_id) == Some(&char_id);
        let mut displaced = None;
        if let Some(&pilot) = ext.active_pilot_by_structure.get(&structure_id) {
            if pilot != char_id {
                let caller_is_manager = crate::services::station_structure::structure_lifecycle_rpc::has_structure_manager_role(snap, session, char_id, st.owner_corp_id);
                let req_roles = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER;
                let pilot_actor = eve_db::CorpActor::resolve_for_corp(
                    snap,
                    &ctx.sde,
                    st.owner_corp_id,
                    pilot,
                    Some(structure_id),
                    now_unix,
                );
                let pilot_is_manager = pilot_actor.has_any_role(req_roles);
                let can_takeover = !board_mode && caller_is_manager && !pilot_is_manager;
                if !can_takeover {
                    return Err(err(
                        "StructureAlreadyControlled",
                        format!("Structure {structure_id} is already controlled by pilot {pilot}"),
                    ));
                }
                let (dis_sys_id, restored_ship) = disengage_structure_control_in_snap(Some(ctx), snap, structure_id, pilot, None);
                displaced = Some((structure_id, pilot, dis_sys_id, restored_ship));
            }
        }
        let mut all_released = released;
        if let Some(disp) = displaced {
            all_released.push(disp);
        }
        ext.active_pilot_by_structure.insert(structure_id, char_id);
        let prev = session
            .ship_id
            .or_else(|| snap.characters.get(&char_id).map(|c| c.active_ship_id))
            .unwrap_or(0);
        if prev > 0 && prev != structure_id && !snap.structures.contains_key(&prev) {
            if already_ctrl {
                ext.previous_ship_by_structure.entry(structure_id).or_insert(prev);
            } else {
                ext.previous_ship_by_structure.insert(structure_id, prev);
            }
        }
        save_ext_state(snap, &ext);
        let _ = crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            crate::router::TransitionLocation::KeepCurrent,
            Some(structure_id),
            false,
            false,
        );
        Ok((all_released, None))
    })?;
    notify_released_structure_controllers(ctx, &released);
    if let Some(e) = verify_err {
        return Err(e);
    }

    let old_ship = session.ship_id;
    clear_forced_ship_sync(ctx, char_id);
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::BoardShip { ship_id: structure_id },
            "structure_control",
        )
        .with_apply_db(false)
        .with_emit_on_session_changed(false),
    );
    emit_ship_session_change(ctx, session, char_id, old_ship, Some(structure_id));
    let assume_notif = OnAssumeStructureControl {
        char_id: None,
        item_id: None,
    };
    crate::router::notify_registry::push_typed_session_notification(session, assume_notif.clone());
    ctx.emit_typed(NotificationTarget::Character(char_id), assume_notif);
    let _ = (sys_id, board_mode);
    Ok(sys_id)
}

fn precheck_saved_in_space_ball(ctx: &ServerContext, explicit_structure_id: Option<i64>, char_id: i64) -> Option<bool> {
    let query = ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        let sid = explicit_structure_id.or_else(|| {
            ext.active_pilot_by_structure.iter().find_map(|(&s, &p)| (p == char_id).then_some(s))
        })?;
        if snap.characters.get(&char_id).is_none_or(|c| c.structure_id == Some(sid) || c.station_id.is_some()) {
            return None;
        }
        let sys_id = snap.structures.get(&sid).map(|s| s.solar_system_id).unwrap_or(0);
        let saved_prev = ext.previous_ship_by_structure.get(&sid).copied().unwrap_or(0);
        (sys_id > 0 && saved_prev > 0).then_some((sys_id, saved_prev))
    });
    query.and_then(|(sys_id, saved_prev)| {
        ctx.systems
            .get_handle(sys_id)
            .map(|h| h.get_ball_position_sync(saved_prev).is_some())
    })
}

#[allow(clippy::too_many_arguments)]
fn is_valid_pilot_fallback_ship(
    ctx: Option<&ServerContext>,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    sys_id: u32,
    char_id: i64,
    is_docked: bool,
    in_space_ball_alive: Option<bool>,
    item: &eve_db::InventoryItemRecord,
) -> bool {
    item.owner_id == char_id
        && item.singleton
        && item.item_id != structure_id
        && !snap.structures.contains_key(&item.item_id)
        && !snap.is_item_locked_in_contract_or_job(item.item_id)
        && !matches!(item.flag, eve_db::InventoryFlag::Locked | eve_db::InventoryFlag::Deliveries)
        && ctx.map_or(true, |c| c.sde.types.get(&item.type_id).is_some_and(|t| t.category_id == 6))
        && if is_docked {
            item.location_id == structure_id && item.flag == eve_db::InventoryFlag::Hangar
        } else {
            sys_id > 0 && item.location_id == i64::from(sys_id) && in_space_ball_alive.unwrap_or(true)
        }
}

fn find_valid_pilot_fallback_ship(
    ctx: Option<&ServerContext>,
    snap: &WorldStateSnapshot,
    ext: &ops::StructureExtendedState,
    structure_id: i64,
    char_id: i64,
    in_space_ball_alive: Option<bool>,
) -> Option<i64> {
    let sys_id = snap.structures.get(&structure_id).map(|s| s.solar_system_id).unwrap_or(0);
    let is_docked = snap.characters.get(&char_id).is_none_or(|c| c.structure_id == Some(structure_id) || c.station_id.is_some());
    let saved_prev = ext.previous_ship_by_structure.get(&structure_id).copied().unwrap_or(0);
    if saved_prev > 0
        && snap.items.get(&saved_prev).is_some_and(|it| {
            is_valid_pilot_fallback_ship(ctx, snap, structure_id, sys_id, char_id, is_docked, in_space_ball_alive, it)
        })
    {
        return Some(saved_prev);
    }
    if !is_docked {
        return None;
    }
    snap.items
        .values()
        .filter(|it| is_valid_pilot_fallback_ship(ctx, snap, structure_id, sys_id, char_id, true, None, it))
        .min_by_key(|it| (it.type_id == 670, it.item_id))
        .map(|it| it.item_id)
}

fn provision_pilot_capsule_in_snap(snap: &mut WorldStateSnapshot, structure_id: i64, char_id: i64) -> i64 {
    let (sys_id, st_pos) = snap
        .structures
        .get(&structure_id)
        .map(|s| (s.solar_system_id, DVec3::from_array(s.position)))
        .unwrap_or((0, DVec3::ZERO));
    let is_docked = snap.characters.get(&char_id).is_none_or(|c| c.structure_id == Some(structure_id) || c.station_id.is_some());
    if is_docked {
        if let Some(cid) = snap
            .items
            .values()
            .filter(|i| {
                i.owner_id == char_id
                    && i.type_id == 670
                    && i.singleton
                    && i.location_id == structure_id
                    && i.flag == eve_db::InventoryFlag::Hangar
                    && !snap.is_item_locked_in_contract_or_job(i.item_id)
            })
            .min_by_key(|i| i.item_id)
            .map(|i| i.item_id)
        {
            return cid;
        }
    }
    snap.next_entity_id += 1;
    let cid = snap.next_entity_id;
    let (location_id, flag) = if is_docked {
        (structure_id, eve_db::InventoryFlag::Hangar)
    } else {
        let pod_pos = st_pos + DVec3::new(150.0, 0.0, 0.0);
        snap.item_positions.insert(cid, pod_pos.to_array());
        (i64::from(sys_id), eve_db::InventoryFlag::None)
    };
    snap.items.insert(
        cid,
        eve_db::InventoryItemRecord {
            item_id: cid, type_id: 670, owner_id: char_id, location_id, flag,
            quantity: 1, singleton: true, version: 1, ..Default::default()
        },
    );
    cid
}

fn ensure_in_space_capsule_ball_spawned(ctx: &ServerContext, sys_id: u32, char_id: i64, ship_id: i64) {
    if sys_id == 0 || ship_id <= 0 {
        return;
    }
    let pod_info = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id)?;
        let it = snap.items.get(&ship_id)?;
        if ch.station_id.is_some() || ch.structure_id.is_some() || it.type_id != 670 || it.location_id != i64::from(sys_id) {
            return None;
        }
        let pos = snap.item_positions.get(&ship_id).copied().map(DVec3::from_array).unwrap_or(DVec3::ZERO);
        let all_id = ch
            .alliance_id
            .or_else(|| snap.corporations.get(&ch.corporation_id).and_then(|co| co.alliance_id))
            .unwrap_or(-1);
        Some((pos, ch.corporation_id, all_id, ch.security_status))
    });
    let Some((pos, corp_id, alliance_id, sec_status)) = pod_info else {
        return;
    };
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let combat_state = ctx.build_ship_combat_state(char_id, ship_id, 670);
    if sys_handle.get_ball_position_sync(ship_id).is_none() {
        let cap_sde = ctx.sde.types.get(&670);
        sys_handle.try_spawn_ball_with_meta(
            eve_destiny::Ball {
                id: ship_id, type_id: 670, position: pos, velocity: DVec3::ZERO,
                max_velocity: cap_sde.and_then(|t| t.default_attributes.get(&37).copied()).unwrap_or(335.0),
                inertia: cap_sde.and_then(|t| t.default_attributes.get(&70).copied()).unwrap_or(0.25),
                mass: cap_sde.map(|t| t.mass.max(1_000.0)).unwrap_or(16_000.0),
                radius: cap_sde.map(|t| t.radius.max(15.0)).unwrap_or(15.0),
                speed_fraction: 0.0, mode: eve_destiny::MovementMode::Stop,
            },
            combat_state,
            eve_destiny::SlimItemMeta {
                group_id: cap_sde.map(|t| t.group_id).unwrap_or(29), category_id: 6, owner_id: char_id,
                char_id: Some(char_id), corp_id, alliance_id, security_status: sec_status, is_cloaked: false,
                name: cap_sde.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                ..Default::default()
            },
        );
    }
}

fn sync_released_ship_on_session(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    structure_id: i64,
    restored_ship: i64,
) {
    let old_ship = session.ship_id;
    clear_forced_ship_sync(ctx, char_id);
    let relinquished = if restored_ship > 0 {
        let _ = ctx.execute_session_transition_sync(
            Some(session),
            crate::router::SessionTransitionSpec::for_kind(
                char_id,
                crate::router::TransitionKind::BoardShip { ship_id: restored_ship },
                "structure_control_release",
            )
            .with_apply_db(false)
            .with_emit_on_session_changed(false),
        );
        emit_ship_session_change(ctx, session, char_id, old_ship, Some(restored_ship));
        true
    } else if session.ship_id == Some(structure_id) {
        session.ship_id = None;
        emit_ship_session_change(ctx, session, char_id, old_ship, None);
        true
    } else {
        false
    };
    if relinquished {
        let relinquish_notif = OnRelinquishStructureControl {
            char_id: None,
            item_id: None,
        };
        crate::router::notify_registry::push_typed_session_notification(session, relinquish_notif.clone());
        ctx.emit_typed(NotificationTarget::Character(char_id), relinquish_notif);
    }
}

/// Temporarily restores `ch.active_ship_id` to the pilot's docked ship before `undock_character`
/// runs without releasing structure control yet, so a failed undock preserves structure control.
pub fn prepare_ship_for_undock_while_controlling(ctx: &ServerContext, structure_id: i64, char_id: i64) -> Option<i64> {
    ctx.db.with_mut_snapshot(|snap| {
        let ext = load_ext_state(snap);
        if ext.active_pilot_by_structure.get(&structure_id) != Some(&char_id) {
            return None;
        }
        let fallback_ship = find_valid_pilot_fallback_ship(Some(ctx), snap, &ext, structure_id, char_id, None).unwrap_or(0);
        if fallback_ship > 0 {
            if snap
                .characters
                .get(&char_id)
                .is_some_and(|ch| ch.active_ship_id == structure_id || ch.active_ship_id <= 0)
            {
                let _ = crate::router::apply_character_transition_in_snap(
                    snap,
                    &ctx.sde,
                    char_id,
                    crate::router::TransitionLocation::KeepCurrent,
                    Some(fallback_ship),
                    false,
                    false,
                );
            }
        }
        Some(fallback_ship)
    })
}

/// Restores `ch.active_ship_id = structure_id` if `undock_character` failed after
/// `prepare_ship_for_undock_while_controlling`.
pub fn rollback_ship_after_failed_undock(ctx: &ServerContext, structure_id: i64, char_id: i64) {
    ctx.db.with_mut_snapshot(|snap| {
        if load_ext_state(snap).active_pilot_by_structure.get(&structure_id) == Some(&char_id) {
            let _ = crate::router::apply_character_transition_in_snap(
                snap,
                &ctx.sde,
                char_id,
                crate::router::TransitionLocation::KeepCurrent,
                Some(structure_id),
                false,
                false,
            );
        }
    });
}

pub(crate) fn disengage_structure_control_in_snap(
    ctx: Option<&ServerContext>,
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    in_space_ball_alive: Option<bool>,
) -> (u32, i64) {
    let sys_id = snap.structures.get(&structure_id).map(|s| s.solar_system_id).unwrap_or(0);
    let mut ext = load_ext_state(snap);
    let existing_active = snap.characters.get(&char_id).map(|c| c.active_ship_id).filter(|&sid| {
        sid > 0
            && sid != structure_id
            && !snap.structures.contains_key(&sid)
            && snap.items.get(&sid).is_some_and(|i| {
                i.owner_id == char_id
                    && i.singleton
                    && !snap.is_item_locked_in_contract_or_job(sid)
                    && !matches!(i.flag, eve_db::InventoryFlag::Locked | eve_db::InventoryFlag::Deliveries)
            })
    });
    let fallback_ship = existing_active
        .or_else(|| find_valid_pilot_fallback_ship(ctx, snap, &ext, structure_id, char_id, in_space_ball_alive))
        .unwrap_or_else(|| provision_pilot_capsule_in_snap(snap, structure_id, char_id));
    ext.active_pilot_by_structure.remove(&structure_id);
    ext.previous_ship_by_structure.remove(&structure_id);
    save_ext_state(snap, &ext);
    let restored = if existing_active.is_none() {
        if let Some(ctx_ref) = ctx {
            let _ = crate::router::apply_character_transition_in_snap(
                snap,
                &ctx_ref.sde,
                char_id,
                crate::router::TransitionLocation::KeepCurrent,
                Some(fallback_ship),
                false,
                false,
            );
        } else if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = fallback_ship;
        }
        snap.characters.get(&char_id).map(|c| c.active_ship_id).unwrap_or(fallback_ship)
    } else {
        snap.characters.get(&char_id).map(|c| c.active_ship_id).unwrap_or(fallback_ship)
    };
    (sys_id, restored)
}

/// Releases all structure control held by `char_id` (used on logout, disconnect, character switch,
/// or character login reconciliation) and restores `ch.active_ship_id` to the pilot's previous ship.
pub fn release_all_structure_control_for_character(
    ctx: &ServerContext,
    mut session: Option<&mut SessionState>,
    char_id: i64,
) -> Vec<(i64, u32, i64)> {
    let controlled_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        load_ext_state(snap).active_pilot_by_structure.iter().filter_map(|(&sid, &pid)| (pid == char_id).then_some(sid)).collect()
    });
    let ball_checks: std::collections::HashMap<i64, Option<bool>> = controlled_ids
        .into_iter()
        .map(|sid| (sid, precheck_saved_in_space_ball(ctx, Some(sid), char_id)))
        .collect();
    let released: Vec<(i64, u32, i64)> = ctx.db.with_mut_snapshot(|snap| {
        let controlled: Vec<i64> = load_ext_state(snap)
            .active_pilot_by_structure
            .iter()
            .filter_map(|(&sid, &pid)| (pid == char_id).then_some(sid))
            .collect();
        controlled
            .into_iter()
            .map(|sid| {
                let (sys_id, restored) =
                    disengage_structure_control_in_snap(Some(ctx), snap, sid, char_id, ball_checks.get(&sid).copied().flatten());
                (sid, sys_id, restored)
            })
            .collect()
    });
    for &(structure_id, sys_id, restored_ship) in &released {
        ensure_in_space_capsule_ball_spawned(ctx, sys_id, char_id, restored_ship);
        if let Some(sess) = session.as_deref_mut() {
            sync_released_ship_on_session(ctx, sess, char_id, structure_id, restored_ship);
        }
    }
    released
}

/// Scans `ext.active_pilot_by_structure` in `snap` and releases any pilot whose corporation
/// membership, corp defense/control role, or structure defense ACL no longer permits control.
pub fn release_unauthorized_structure_controllers_in_snap(snap: &mut WorldStateSnapshot) -> Vec<(i64, i64, u32, i64)> {
    let pairs: Vec<(i64, i64)> = load_ext_state(snap).active_pilot_by_structure.iter().map(|(&sid, &pid)| (sid, pid)).collect();
    let mut released = Vec::new();
    for (structure_id, pilot_id) in pairs {
        let authorized = match snap.structures.get(&structure_id) {
            Some(st) if is_structure_combat_operational(None, st) => {
                verify_control_acl_or_role(snap, &load_ext_state(snap), st, pilot_id).is_ok()
            }
            _ => false,
        };
        if !authorized {
            let (sys_id, restored_ship) = disengage_structure_control_in_snap(None, snap, structure_id, pilot_id, None);
            released.push((structure_id, pilot_id, sys_id, restored_ship));
        }
    }
    released
}

/// Synchronizes live `SessionState` with current DB character spatial/vessel state and
/// any queued involuntary corp/structure-control release updates (`ServerContext::sync_session`).
pub(crate) fn sync_character_session(ctx: &ServerContext, session: &mut SessionState) {
    let Some(cid) = session.character_id else {
        return;
    };
    let (forced_corp, baseline, wf_baseline, forced_ship) = read_forced_session_syncs(ctx, cid);
    let now_unix = ctx.now_unix();
    let (actor, forced_wf, ch_opt, stale_struct) = ctx.db.with_snapshot(|snap| {
        let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, cid, now_unix);
        let forced_wf = crate::services::fw_enlistment::load_store(snap)
            .forced_war_faction_sync
            .get(&cid)
            .copied();
        let ch_opt = snap.characters.get(&cid).cloned();
        let stale_struct = session
            .ship_id
            .is_some_and(|sid| snap.structures.contains_key(&sid));
        (actor, forced_wf, ch_opt, stale_struct)
    });
    if actor.char_in_db {
        let db_corp_opt = (actor.corp_id > 0).then_some(actor.corp_id);
        let wire_role = actor.wire_session_corp_role();
        let db_tuple = (actor.corp_id, actor.alliance_id, wire_role);
        if let Some(forced) = forced_corp {
            if forced == db_tuple {
                if baseline != Some(db_tuple) {
                    record_forced_corp_sync_baseline(ctx, cid, db_tuple);
                }
                session.corporation_id = db_corp_opt;
                session.alliance_id = db_tuple.1;
                session.corp_role = db_tuple.2;
            } else if baseline == Some(forced) {
                queue_forced_corp_sync_local(ctx, cid, db_tuple.0, db_tuple.1, db_tuple.2);
                session.corporation_id = db_corp_opt;
                session.alliance_id = db_tuple.1;
                session.corp_role = db_tuple.2;
            } else if actor.corp_id > 0 && forced.0 != actor.corp_id {
                session.corporation_id = db_corp_opt;
                session.alliance_id = db_tuple.1;
                session.corp_role = db_tuple.2;
            } else {
                session.corporation_id = (forced.0 > 0).then_some(forced.0);
                session.alliance_id = if actor.corp_id > 0
                    && actor.corp_exists
                    && actor.alliance_id.is_some()
                    && forced.1.is_none()
                {
                    actor.alliance_id
                } else {
                    forced.1
                };
                session.corp_role = forced.2;
            }
        } else {
            session.corporation_id = db_corp_opt;
            session.alliance_id = actor.alliance_id;
            session.corp_role = wire_role;
        }
    } else if let Some((new_corp, new_ally, new_role)) = forced_corp {
        session.corporation_id = (new_corp > 0).then_some(new_corp);
        session.alliance_id = new_ally;
        session.corp_role = new_role;
    }
    if let Some(ch) = ch_opt {
        if let Some(queued_wf) = forced_wf {
            if queued_wf == ch.war_faction_id {
                if wf_baseline != Some(ch.war_faction_id) {
                    crate::services::fw_enlistment::set_forced_war_faction_sync_baseline(
                        ctx,
                        cid,
                        ch.war_faction_id,
                    );
                }
                session.war_faction_id = ch.war_faction_id;
            } else if wf_baseline == Some(queued_wf) {
                session.war_faction_id = ch.war_faction_id;
            } else {
                session.war_faction_id = queued_wf;
            }
        } else {
            if wf_baseline.is_some() {
                crate::services::fw_enlistment::clear_forced_war_faction_sync_baseline(ctx, cid);
            }
            session.war_faction_id = ch.war_faction_id;
        }
        let override_ship = if ch.active_ship_id != 0 {
            Some(Some(ch.active_ship_id))
        } else if stale_struct
            || forced_ship.is_some_and(|(old_structure_id, new_ship_opt)| {
                new_ship_opt.is_none() && session.ship_id == Some(old_structure_id)
            })
        {
            Some(None)
        } else {
            Some(session.ship_id)
        };
        crate::router::apply_session_from_character(
            session,
            &ch,
            override_ship,
            Some(&ctx.sde),
        );
    } else {
        if let Some(new_wf) = forced_wf {
            session.war_faction_id = new_wf;
        }
        if let Some((old_structure_id, new_ship_opt)) = forced_ship {
            if new_ship_opt.is_some() || session.ship_id == Some(old_structure_id) {
                session.ship_id = new_ship_opt;
            }
        }
    }
}

/// Synchronizes live `SessionState.ship_id` when a pilot was involuntarily displaced from
/// controlling a structure (called from `ServerContext::sync_session` and `macho_listener`).
pub fn apply_forced_session_ship_sync(ctx: &ServerContext, session: &mut SessionState) {
    if let Some(cid) = session.character_id {
        if let Some((old_structure_id, new_ship_opt)) = take_forced_ship_sync(ctx, cid) {
            if new_ship_opt.is_some() || session.ship_id == Some(old_structure_id) {
                session.ship_id = new_ship_opt;
            }
        }
    }
}

/// Emits `OnSessionChanged` (`shipid`) and `OnStructureTargetRemoved` notifications to pilots
/// whose structure control was revoked asynchronously, and queues `forced_session_ship_sync`.
pub fn notify_released_structure_controllers(ctx: &ServerContext, released: &[(i64, i64, u32, i64)]) {
    for &(structure_id, pilot_id, sys_id, restored_ship) in released {
        ensure_in_space_capsule_ball_spawned(ctx, sys_id, pilot_id, restored_ship);
        let new_ship_opt = (restored_ship > 0).then_some(restored_ship);
        set_forced_ship_sync(ctx, pilot_id, (structure_id, new_ship_opt));
        let new_py = new_ship_opt.map(PyRep::Integer).unwrap_or(PyRep::None);
        let sess_rep = ctx.db.with_snapshot(|snap| {
            if let Some(ch) = snap.characters.get(&pilot_id) {
                let mut ch_for_sess = ch.clone();
                if ch_for_sess.solar_system_id <= 0 {
                    ch_for_sess.solar_system_id = sys_id;
                }
                let mut displaced_sess = SessionState::new(pilot_id as u64);
                displaced_sess.user_id = Some(ch.user_id);
                displaced_sess.character_id = Some(pilot_id);
                displaced_sess.corporation_id = Some(ch.corporation_id);
                displaced_sess.alliance_id = ch.alliance_id;
                crate::router::session_transition::apply_session_from_character(
                    &mut displaced_sess,
                    &ch_for_sess,
                    Some(new_ship_opt),
                    Some(&ctx.sde),
                );
                crate::router::session_transition::build_session_state_keyval(&displaced_sess, pilot_id)
            } else {
                PyRep::keyval([("charid", PyRep::Integer(pilot_id)), ("shipid", new_py.clone())])
            }
        });
        ctx.emit_typed(
            NotificationTarget::Character(pilot_id),
            OnSessionChanged {
                is_remote: false,
                session: sess_rep,
                change: PyRep::Dict(vec![(
                    PyRep::String("shipid".into()),
                    PyRep::Tuple(vec![PyRep::Integer(structure_id), new_py]),
                )]),
            },
        );
        ctx.emit_typed(
            NotificationTarget::Character(pilot_id),
            OnStructureTargetRemoved {
                structure_id,
                target_id: 0,
            },
        );
        ctx.emit_typed(
            NotificationTarget::Character(pilot_id),
            OnRelinquishStructureControl {
                char_id: None,
                item_id: None,
            },
        );
    }
}

/// Releases any structure controllers in `ctx.db` who are no longer authorized and notifies them.
pub fn release_unauthorized_structure_controllers(ctx: &ServerContext) -> Vec<(i64, i64, u32, i64)> {
    let released = ctx.db.with_mut_snapshot(release_unauthorized_structure_controllers_in_snap);
    notify_released_structure_controllers(ctx, &released);
    released
}

/// Releases structure control if `char_id` is currently controlling `structure_id` when undocking.
pub fn release_structure_control_on_undock(ctx: &ServerContext, session: &mut SessionState, structure_id: i64, char_id: i64) {
    let released = ctx.db.with_mut_snapshot(|snap| {
        if load_ext_state(snap).active_pilot_by_structure.get(&structure_id) != Some(&char_id) {
            return None;
        }
        Some(disengage_structure_control_in_snap(Some(ctx), snap, structure_id, char_id, None))
    });
    if let Some((_, restored_ship)) = released {
        sync_released_ship_on_session(ctx, session, char_id, structure_id, restored_ship);
    }
}

pub async fn handle_take_control(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).or(session.structure_id).ok_or_else(|| err("MissingStructureId", "TakeControl requires structureID"))?;
    let _ = engage_structure_control(ctx, session, structure_id, char_id, false).await?;
    Ok(PyRep::keyval([
        ("structureID", PyRep::Integer(structure_id)),
        ("pilotID", PyRep::Integer(char_id)),
        ("success", PyRep::Bool(true)),
    ]))
}

pub async fn handle_board_structure(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).or(session.structure_id).ok_or_else(|| err("MissingStructureId", "BoardStructure requires structureID"))?;
    let _ = engage_structure_control(ctx, session, structure_id, char_id, true).await?;
    Ok(PyRep::keyval([
        ("structureID", PyRep::Integer(structure_id)),
        ("pilotID", PyRep::Integer(char_id)),
        ("boarded", PyRep::Bool(true)),
    ]))
}

fn wake_for_in_space_capsule_eject(ctx: &ServerContext, sys_id: u32, char_id: i64, ship_id: i64) {
    if sys_id == 0 || ship_id <= 0 {
        return;
    }
    let needs_in_space_pod_wake = ctx.db.with_snapshot(|snap| {
        let Some(ch) = snap.characters.get(&char_id) else {
            return false;
        };
        let Some(it) = snap.items.get(&ship_id) else {
            return false;
        };
        ch.station_id.is_none()
            && ch.structure_id.is_none()
            && it.type_id == 670
            && it.location_id == i64::from(sys_id)
    });
    if needs_in_space_pod_wake && ctx.systems.get_handle(sys_id).is_none() {
        let _ = ctx
            .systems
            .wake_for_session_arrival(sys_id, crate::system_actor::SessionArrivalWakeReason::Undock);
    }
}

pub fn handle_release_control(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let explicit_or_docked_id = arg_i64(args, 0).or(session.structure_id);
    let session_ship = session.ship_id;
    let target_id = arg_i64(args, 1).unwrap_or(0);
    let in_space_ball_alive = precheck_saved_in_space_ball(ctx, explicit_or_docked_id, char_id);
    let (structure_id, sys_id, orig_ship_id) = ctx.db.try_with_mut_snapshot(|snap| {
        let ext = load_ext_state(snap);
        let structure_id = explicit_or_docked_id
            .or_else(|| session_ship.filter(|sid| snap.structures.contains_key(sid)))
            .or_else(|| snap.characters.get(&char_id).map(|c| c.active_ship_id).filter(|sid| snap.structures.contains_key(sid)))
            .or_else(|| ext.active_pilot_by_structure.iter().find_map(|(&sid, &pid)| (pid == char_id).then_some(sid)))
            .ok_or_else(|| err("MissingStructureId", "ReleaseControl requires structureID"))?;
        if snap.structures.get(&structure_id).is_some_and(|s| s.state == "Destroyed") {
            return Err(err("StructureDestroyed", format!("Structure {structure_id} has been destroyed")));
        }
        if ext.active_pilot_by_structure.get(&structure_id) != Some(&char_id) {
            return Err(err("NotControllingStructure", format!("Character {char_id} does not control structure {structure_id}")));
        }
        crate::services::structure_standup_weapons::ensure_gunner_not_immobilized(snap, char_id, ctx.now_unix())?;
        let (sys_id, orig_ship_id) = disengage_structure_control_in_snap(Some(ctx), snap, structure_id, char_id, in_space_ball_alive);
        Ok((structure_id, sys_id, orig_ship_id))
    })?;
    wake_for_in_space_capsule_eject(ctx, sys_id, char_id, orig_ship_id);
    ensure_in_space_capsule_ball_spawned(ctx, sys_id, char_id, orig_ship_id);
    sync_released_ship_on_session(ctx, session, char_id, structure_id, orig_ship_id);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnStructureTargetRemoved {
            structure_id,
            target_id,
        },
    );
    Ok(PyRep::None)
}

pub fn handle_eject_from_structure(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).or(session.structure_id).ok_or_else(|| err("MissingStructureId", "EjectFromStructure requires structureID"))?;
    let in_space_ball_alive = precheck_saved_in_space_ball(ctx, Some(structure_id), char_id);
    let (sys_id, orig_ship_id) = ctx.db.try_with_mut_snapshot(|snap| {
        if snap.structures.get(&structure_id).is_some_and(|s| s.state == "Destroyed") {
            return Err(err("StructureDestroyed", format!("Structure {structure_id} has been destroyed")));
        }
        if load_ext_state(snap).active_pilot_by_structure.get(&structure_id) != Some(&char_id) {
            return Err(err("NotControllingStructure", format!("Character {char_id} is not boarding/controlling structure {structure_id}")));
        }
        crate::services::structure_standup_weapons::ensure_gunner_not_immobilized(snap, char_id, ctx.now_unix())?;
        Ok(disengage_structure_control_in_snap(Some(ctx), snap, structure_id, char_id, in_space_ball_alive))
    })?;
    wake_for_in_space_capsule_eject(ctx, sys_id, char_id, orig_ship_id);
    ensure_in_space_capsule_ball_spawned(ctx, sys_id, char_id, orig_ship_id);
    sync_released_ship_on_session(ctx, session, char_id, structure_id, orig_ship_id);
    Ok(PyRep::keyval([
        ("structureID", PyRep::Integer(structure_id)),
        ("pilotID", PyRep::None),
        ("boarded", PyRep::Bool(false)),
    ]))
}

pub fn handle_get_structure_pilot(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let explicit_structure_id = crate::router::RpcArgs::positional(args).opt_i64(0, "")?;
    let structure_id = explicit_structure_id
        .or(session.structure_id)
        .ok_or_else(|| {
            let msg = "GetStructurePilot requires structureID";
            BridgeRpcError::with_client_error(
                "MissingStructureId",
                msg,
                eve_proto::ClientError::CustomInfo(msg.into()),
            )
        })?;
    if structure_id <= 0 {
        return Err(ops::structure_not_found_err(structure_id));
    }
    let is_gm = session.has_gm_role();
    let now_unix = ctx.now_unix();
    let (has_due_profile, current_pilot) = ctx.db.with_snapshot(|snap| {
        let Some(st) = snap.structures.get(&structure_id) else {
            return Err(ops::structure_not_found_err(structure_id));
        };
        let ext = load_ext_state(snap);
        let due_profile = ext
            .pending_profile_applications
            .get(&structure_id)
            .filter(|&&(_, t)| now_unix >= t)
            .map(|&(pid, _)| pid);
        let effective_prof = due_profile
            .and_then(|pid| ext.profiles_by_id.get(&pid))
            .or_else(|| ext.access_profiles.get(&structure_id));
        let is_docked = snap
            .characters
            .get(&char_id)
            .is_some_and(|c| c.structure_id == Some(structure_id));
        let is_active_pilot =
            ext.active_pilot_by_structure.get(&structure_id).copied() == Some(char_id);
        let is_corp_controller = ops::has_db_structure_corp_role(
            ctx,
            snap,
            char_id,
            st,
            eve_db::corp_roles::ROLE_DIRECTOR
                | eve_db::corp_roles::ROLE_STATION_MANAGER
                | eve_db::corp_roles::ROLE_STARBASE_OPERATOR
                | eve_db::corp_roles::ROLE_STARBASE_CONFIG,
            now_unix,
        );
        let has_acl =
            has_defense_acl_permission_with_sde(snap, Some(&ctx.sde), &ext, effective_prof, char_id)
                .unwrap_or(false);
        let is_authorized = is_gm
            || is_docked
            || is_corp_controller
            || has_acl
            || (due_profile.is_none() && is_active_pilot);
        if !is_authorized {
            return Err(BridgeRpcError::with_client_error(
                "DefenseAccessDenied",
                format!(
                    "Character {char_id} is not authorized to inspect pilot of structure {structure_id}"
                ),
                eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
            ));
        }
        if st.state == "Destroyed" {
            return Err(ops::structure_destroyed_err(structure_id));
        }
        Ok((
            due_profile.is_some(),
            ext.active_pilot_by_structure.get(&structure_id).copied(),
        ))
    })?;
    let active_pilot = if has_due_profile {
        let (released, pilot) = ctx.db.with_mut_snapshot(|snap| {
            let mut ext = load_ext_state(snap);
            let released =
                apply_pending_profile_applications_with_snap(snap, &mut ext, now_unix);
            let pilot = ext.active_pilot_by_structure.get(&structure_id).copied();
            (released, pilot)
        });
        notify_released_structure_controllers(ctx, &released);
        pilot
    } else {
        current_pilot
    };
    Ok(active_pilot.map(PyRep::Integer).unwrap_or(PyRep::None))
}

struct HostileTargetInfo {
    ship_id: i64,
    pilot_id: i64,
    position: DVec3,
    velocity: DVec3,
    sig_radius: f64,
    dist_m: f64,
}

/// Computes exact cycle count and remaining cooldown in `[0, dt)` without iteration loops.
fn compute_weapon_cycles(rem: f64, dt: f64, rof_s: f64) -> (u32, f64) {
    let rem = rem.max(0.0);
    if rem >= dt {
        (0, (rem - dt).max(0.0))
    } else {
        let after_first = dt - rem;
        let q = after_first / rof_s;
        if (q - q.round()).abs() < 1e-9 && q.round() >= 1.0 {
            (q.round() as u32, 0.0)
        } else {
            let extra = q.floor() as u32;
            let elapsed_since_last = after_first - f64::from(extra) * rof_s;
            (1 + extra, (rof_s - elapsed_since_last).max(0.0))
        }
    }
}

/// Evaluates fitted online Standup weapons for one structure during a tick, requiring real
/// compatible charges (`chargeGroup1`), consuming 1 charge per firing cycle, requiring a
/// completed target lock for directed weapons, and applying EVE missile/turret application math.
#[allow(clippy::too_many_arguments)]
fn resolve_structure_weapon_tick(
    ctx: &ServerContext,
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
    struct_pos: DVec3,
    weapons: &[eve_db::InventoryItemRecord],
    hostile_targets: &[HostileTargetInfo],
    primary_ship_id: i64,
    primary_locked: bool,
    dt: f64,
) -> std::collections::HashMap<i64, DamageVector> {
    let st_owner_corp = snap
        .structures
        .get(&structure_id)
        .map(|s| s.owner_corp_id)
        .unwrap_or(0);
    let mut ext = load_ext_state(snap);
    let mut damage_by_ship: std::collections::HashMap<i64, DamageVector> =
        std::collections::HashMap::new();
    let mut dirty_ext = false;

    for w in weapons {
        let Some(wtype) = ctx.sde.types.get(&w.type_id) else {
            continue;
        };
        if wtype.category_id != 66 {
            continue;
        }
        let is_pdb = wtype.group_id == 1330;
        if is_pdb {
            if !hostile_targets.iter().any(|t| t.dist_m <= STANDUP_PDB_RANGE_M) {
                continue;
            }
        } else if !primary_locked {
            // Directed Standup weapons cannot fire until target lock acquisition completes.
            continue;
        }

        let charge_group = wtype.default_attributes.get(&604).copied().unwrap_or(0.0) as u32;
        let loaded_charge = if charge_group > 0 {
            let found = snap
                .items
                .values()
                .filter(|c| {
                    let expected_owner = if st_owner_corp != 0 {
                        st_owner_corp
                    } else {
                        c.owner_id
                    };
                    let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(
                        None,
                        expected_owner,
                        eve_db::ItemClassPolicy::ExactAssembledItem,
                    );
                    opts.reject_fitted = false;
                    c.location_id == structure_id
                        && c.flag == w.flag
                        && c.item_id != w.item_id
                        && c.quantity > 0
                        && ctx
                            .sde
                            .types
                            .get(&c.type_id)
                            .is_some_and(|ct| ct.group_id == charge_group)
                        && snap.validate_item_for_consumption(c, &opts).is_ok()
                })
                .min_by_key(|c| c.item_id)
                .map(|c| (c.item_id, c.type_id, c.quantity));
            let Some(charge_tuple) = found else {
                // Weapons with `chargeGroup1` require a loaded compatible charge stack.
                continue;
            };
            Some(charge_tuple)
        } else {
            None
        };

        let rof_ms = wtype
            .default_attributes
            .get(&51)
            .or_else(|| wtype.default_attributes.get(&73))
            .copied()
            .unwrap_or(3_000.0)
            .max(500.0);
        let rof_s = rof_ms / 1_000.0;
        let prev_rem = ext.weapon_cooldowns.get(&w.item_id).copied().unwrap_or(0.0);
        let (raw_cycles, new_rem) = compute_weapon_cycles(prev_rem, dt, rof_s);

        let cycles = if let Some((charge_item_id, _, avail_qty)) = loaded_charge {
            let capped = raw_cycles.min(avail_qty.max(0) as u32);
            if capped == 0 {
                if (new_rem - prev_rem).abs() > 1e-12 {
                    ext.weapon_cooldowns.insert(w.item_id, new_rem);
                    dirty_ext = true;
                }
                continue;
            }
            let Some(c_owner) = snap.items.get(&charge_item_id).map(|c| c.owner_id) else {
                continue;
            };
            let expected_owner = if st_owner_corp != 0 {
                st_owner_corp
            } else {
                c_owner
            };
            let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(
                None,
                expected_owner,
                eve_db::ItemClassPolicy::ExactAssembledItem,
            );
            opts.reject_fitted = false;
            if snap
                .consume_exact_item_quantity(charge_item_id, capped as i32, opts)
                .is_err()
            {
                continue;
            }
            ext.weapon_cooldowns.insert(w.item_id, new_rem);
            dirty_ext = true;
            capped
        } else {
            ext.weapon_cooldowns.insert(w.item_id, new_rem);
            dirty_ext = true;
            if raw_cycles == 0 {
                continue;
            }
            raw_cycles
        };

        let dmg_mult = wtype.default_attributes.get(&64).copied().unwrap_or(1.0);
        let (base_em, base_expl, base_kin, base_therm, app_attrs) =
            if let Some((_, charge_tid, _)) = loaded_charge {
                let Some(ctype) = ctx.sde.types.get(&charge_tid) else {
                    continue;
                };
                (
                    ctype.default_attributes.get(&114).copied().unwrap_or(0.0),
                    ctype.default_attributes.get(&116).copied().unwrap_or(0.0),
                    ctype.default_attributes.get(&117).copied().unwrap_or(0.0),
                    ctype.default_attributes.get(&118).copied().unwrap_or(0.0),
                    &ctype.default_attributes,
                )
            } else {
                (
                    wtype.default_attributes.get(&114).copied().unwrap_or(0.0),
                    wtype.default_attributes.get(&116).copied().unwrap_or(0.0),
                    wtype.default_attributes.get(&117).copied().unwrap_or(0.0),
                    wtype.default_attributes.get(&118).copied().unwrap_or(0.0),
                    &wtype.default_attributes,
                )
            };

        let aoe_vel = app_attrs.get(&653).copied().unwrap_or(0.0);
        let aoe_cloud = app_attrs.get(&654).copied().unwrap_or(0.0);
        let drf = app_attrs.get(&1353).copied().unwrap_or(0.944);
        let max_vel = app_attrs.get(&37).copied().unwrap_or(0.0);
        let exp_delay_ms = app_attrs.get(&281).copied().unwrap_or(0.0);
        let turret_tracking = wtype
            .default_attributes
            .get(&160)
            .or_else(|| app_attrs.get(&160))
            .copied()
            .unwrap_or(0.0);
        let sig_res = wtype
            .default_attributes
            .get(&620)
            .or_else(|| app_attrs.get(&620))
            .copied()
            .unwrap_or(40_000.0);
        let opt_range = wtype
            .default_attributes
            .get(&54)
            .or_else(|| app_attrs.get(&54))
            .copied()
            .unwrap_or(0.0);
        let falloff = wtype
            .default_attributes
            .get(&158)
            .or_else(|| app_attrs.get(&158))
            .copied()
            .unwrap_or(0.0);

        for target in hostile_targets {
            if is_pdb {
                if target.dist_m > STANDUP_PDB_RANGE_M {
                    continue;
                }
            } else if target.ship_id != primary_ship_id {
                continue;
            }
            if max_vel > 0.0 && exp_delay_ms > 0.0 {
                let max_flight_m = max_vel * (exp_delay_ms / 1_000.0);
                if target.dist_m > max_flight_m {
                    continue;
                }
            }
            let app_factor = if is_pdb {
                1.0
            } else if aoe_cloud > 0.0 {
                eve_destiny::combat::compute_missile_damage_factor(
                    target.sig_radius,
                    target.velocity.length(),
                    aoe_cloud,
                    aoe_vel.max(1.0),
                    drf,
                )
            } else if turret_tracking > 0.0 && opt_range > 0.0 {
                let ang_vel = eve_destiny::combat::compute_angular_velocity(
                    struct_pos,
                    DVec3::ZERO,
                    target.position,
                    target.velocity,
                );
                eve_destiny::combat::compute_turret_chance_to_hit_with_res(
                    ang_vel,
                    turret_tracking,
                    sig_res.max(1.0),
                    target.sig_radius,
                    target.dist_m,
                    opt_range,
                    falloff,
                )
            } else {
                1.0
            };

            let scale = dmg_mult * f64::from(cycles) * app_factor;
            if scale <= 0.0 {
                continue;
            }
            let entry = damage_by_ship.entry(target.ship_id).or_default();
            entry.em += base_em * scale;
            entry.thermal += base_therm * scale;
            entry.kinetic += base_kin * scale;
            entry.explosive += base_expl * scale;
        }
    }

    if dirty_ext {
        save_ext_state(snap, &ext);
    }
    damage_by_ship
}

/// Steps unpiloted Upwell structure automated target acquisition and Standup weapon fire
/// during system simulation ticks (`feat:structures.defense-settings`).
pub async fn step_structure_auto_defense(ctx: &ServerContext, sys_id: u32, dt: f64) {
    if dt <= 0.0 {
        return;
    }
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let Ok(balls) = sys_handle.list_balls().await else {
        return;
    };
    if balls.is_empty() {
        return;
    }

    ops::sync_pending_profiles_in_ctx(ctx);
    let now_unix = ctx.now_unix();
    let candidate_structures: Vec<(i64, DVec3, f64, f64, Vec<eve_db::InventoryItemRecord>)> =
        ctx.db.with_snapshot(|snap| {
            let ext = load_ext_state(snap);
            snap.structures
                .values()
                .filter(|st| {
                    st.solar_system_id == sys_id
                        && is_structure_combat_operational(Some(ctx), st)
                        && !ext.active_pilot_by_structure.contains_key(&st.structure_id)
                        && {
                            let eff_prof = crate::services::structure_profile_services::effective_profile_for_structure(
                                &ext,
                                st.structure_id,
                                Some(now_unix),
                            );
                            let profile_enabled = eff_prof.and_then(|p| {
                                p.defense_settings
                                    .as_ref()
                                    .map(|ds| ds.auto_defense_enabled)
                                    .or_else(|| p.has_defense_config.then_some(p.auto_defense_enabled))
                            });
                            profile_enabled.unwrap_or_else(|| {
                                crate::services::structure_acl_defense_rules::load_defense_settings(
                                    snap,
                                    st.structure_id,
                                )
                                .auto_defense_enabled
                            })
                        }
                })
                .filter_map(|st| {
                    let st_attrs = ctx.sde.types.get(&st.type_id).map(|t| &t.default_attributes);
                    let max_target_range = st_attrs
                        .and_then(|a| a.get(&76).copied())
                        .unwrap_or(350_000.0);
                    let scan_resolution = st_attrs
                        .and_then(|a| a.get(&564).copied())
                        .unwrap_or(40.0);
                    let mut weapons: Vec<eve_db::InventoryItemRecord> = snap
                        .items
                        .values()
                        .filter(|it| {
                            it.location_id == st.structure_id
                                && (27..=34).contains(&(it.flag as u16))
                                && snap.module_online_states.get(&it.item_id).copied().unwrap_or(true)
                                && ctx
                                    .sde
                                    .types
                                    .get(&it.type_id)
                                    .is_some_and(|t| t.category_id == 66)
                        })
                        .cloned()
                        .collect();
                    if weapons.is_empty() {
                        return None;
                    }
                    weapons.sort_by_key(|w| w.item_id);
                    Some((
                        st.structure_id,
                        DVec3::from_array(st.position),
                        max_target_range,
                        scan_resolution,
                        weapons,
                    ))
                })
                .collect()
        });

    for (structure_id, struct_pos, max_target_range, scan_resolution, weapons) in candidate_structures {
        let raw_candidates: Vec<(i64, i64, DVec3, DVec3, f64)> = ctx.db.with_snapshot(|snap| {
            balls
                .iter()
                .filter(|b| {
                    b.id != structure_id
                        && b.id > 0
                        && !snap.structures.contains_key(&b.id)
                        && !matches!(b.mode, eve_destiny::MovementMode::Warp { .. })
                })
                .filter_map(|b| {
                    let pilot_id = snap
                        .characters
                        .values()
                        .find(|c| c.active_ship_id == b.id && c.station_id.is_none() && c.structure_id.is_none())
                        .map(|c| c.character_id)?;
                    let dist = b.position.distance(struct_pos);
                    if dist > max_target_range {
                        return None;
                    }
                    if evaluate_auto_defense_target(ctx, snap, structure_id, pilot_id) {
                        Some((b.id, pilot_id, b.position, b.velocity, dist))
                    } else {
                        None
                    }
                })
                .collect()
        });

        let mut hostile_targets = Vec::with_capacity(raw_candidates.len());
        for (ship_id, pilot_id, position, velocity, dist_m) in raw_candidates {
            let sig_radius = match sys_handle.get_combat_state(ship_id).await {
                Ok(Some(cs)) => {
                    if cs.blocks_targeted_effect() {
                        continue;
                    }
                    cs.signature_radius.max(1.0)
                }
                _ => 35.0,
            };
            hostile_targets.push(HostileTargetInfo {
                ship_id,
                pilot_id,
                position,
                velocity,
                sig_radius,
                dist_m,
            });
        }
        hostile_targets.sort_by(|a, b| {
            a.dist_m
                .partial_cmp(&b.dist_m)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.ship_id.cmp(&b.ship_id))
        });

        if !balls.iter().any(|b| b.id == structure_id) {
            crate::services::station_structure::structure_lifecycle_rpc::ensure_structure_ball_in_space(
                ctx,
                sys_id,
                structure_id,
            )
            .await;
        }
        let existing_locks = sys_handle.get_target_locks(structure_id).await.unwrap_or_default();
        for lock in &existing_locks {
            if !hostile_targets.iter().any(|t| t.ship_id == lock.target_id) {
                let _ = sys_handle.remove_target_lock(structure_id, lock.target_id).await;
            }
        }

        let Some(primary_target) = hostile_targets.first() else {
            let has_cooldowns = ctx.db.with_snapshot(|snap| {
                let ext = load_ext_state(snap);
                weapons
                    .iter()
                    .any(|w| ext.weapon_cooldowns.contains_key(&w.item_id))
            });
            if has_cooldowns {
                ctx.db.with_mut_snapshot(|snap| {
                    let mut ext = load_ext_state(snap);
                    let mut changed = false;
                    for w in &weapons {
                        if let Some(rem) = ext.weapon_cooldowns.get_mut(&w.item_id) {
                            *rem = (*rem - dt).max(0.0);
                            if *rem <= 0.0 {
                                ext.weapon_cooldowns.remove(&w.item_id);
                            }
                            changed = true;
                        }
                    }
                    if changed {
                        save_ext_state(snap, &ext);
                    }
                });
            }
            continue;
        };

        let primary_ship_id = primary_target.ship_id;
        let primary_locked = match existing_locks.iter().find(|l| l.target_id == primary_ship_id) {
            Some(lock) => lock.locked,
            None => {
                let lock_time_s = eve_destiny::combat::compute_lock_time_seconds(
                    scan_resolution,
                    primary_target.sig_radius,
                );
                let lock_time_ms = lock_time_s * 1_000.0;
                let _ = sys_handle
                    .add_target_lock(
                        structure_id,
                        TargetLock {
                            target_id: primary_ship_id,
                            lock_time_ms,
                            remaining_lock_ms: lock_time_ms,
                            locked: false,
                            max_range_m: Some(max_target_range),
                        },
                    )
                    .await;
                false
            }
        };

        let damage_by_ship = ctx.db.with_mut_snapshot(|snap| {
            resolve_structure_weapon_tick(
                ctx,
                snap,
                structure_id,
                struct_pos,
                &weapons,
                &hostile_targets,
                primary_ship_id,
                primary_locked,
                dt,
            )
        });

        for target in &hostile_targets {
            let Some(&total_dmg) = damage_by_ship.get(&target.ship_id) else {
                continue;
            };
            if total_dmg.total() > 0.0 {
                if let Ok(Some((_, destroyed, _))) = sys_handle
                    .apply_damage_with_attacker(target.ship_id, total_dmg, Some(structure_id))
                    .await
                {
                    if destroyed {
                        let _ = sys_handle.remove_target_lock(structure_id, target.ship_id).await;
                        let _ = crate::combat::death_pipeline::execute_death_pipeline_sync(
                            ctx,
                            sys_id,
                            target.pilot_id,
                            target.ship_id,
                            0,
                            target.position,
                            now_unix,
                        );
                    }
                }
            }
        }
    }
}

/// Returns `true` when `ship_id` refers to an anchored Upwell structure rather than a ship.
pub fn is_structure_vessel(ctx: &ServerContext, ship_id: i64) -> bool {
    ctx.db.with_snapshot(|snap| snap.structures.contains_key(&ship_id))
}

/// Rejects ship navigation, warp, jump, filament, or docking commands while the session is
/// controlling an anchored Upwell structure (`ship_id` is in `snap.structures`).
pub fn reject_if_controlling_structure(
    ctx: &ServerContext,
    ship_id: i64,
    action: &str,
) -> Result<(), BridgeRpcError> {
    if is_structure_vessel(ctx, ship_id) {
        return Err(err(
            "StructureCannotNavigate",
            format!("Cannot {action} while controlling an anchored Upwell structure ({ship_id})"),
        ));
    }
    Ok(())
}
#[cfg(test)]
#[path = "structure_control_ops_tests.rs"]
mod structure_control_ops_tests;

#[cfg(test)]
mod r5_control_weapon_policy_tests {
    use super::*;
    use eve_db::{InventoryFlag, InventoryItemRecord, UpwellStructureRecord};

    #[test]
    fn resolve_structure_weapon_tick_rejects_foreign_owned_weapon_charges() {
        let mut ctx = ServerContext::with_sde_and_repository(
            std::sync::Arc::new(eve_sde::SdeRegistry::with_canonical_seed()),
            std::sync::Arc::new(eve_db::WorldRepository::with_demo_seed()),
        );
        let base_inv = ctx.sde.types.get(&587).expect("seed type").clone();
        let sde = std::sync::Arc::make_mut(&mut ctx.sde);
        let mut wtype = base_inv.clone();
        wtype.type_id = 995_401;
        wtype.category_id = 66;
        wtype.group_id = 1330; // PDB
        wtype.default_attributes.clear();
        wtype.effect_ids.clear();
        wtype.default_attributes.insert(604, 1559.0);
        wtype.default_attributes.insert(51, 3_000.0);
        wtype.default_attributes.insert(54, 40_000.0);
        wtype.default_attributes.insert(158, 10_000.0);
        sde.types.insert(995_401, wtype);
        let mut ctype = base_inv;
        ctype.type_id = 995_402;
        ctype.category_id = 8;
        ctype.group_id = 1559;
        ctype.default_attributes.clear();
        ctype.effect_ids.clear();
        ctype.default_attributes.insert(114, 100.0);
        sde.types.insert(995_402, ctype);

        let corp_id = 98_500_i64;
        let sid = 10_000_995_401_i64;
        let weapon_id = 995_401_001_i64;
        let foreign_charge_id = 995_401_002_i64;
        let weapon = InventoryItemRecord {
            item_id: weapon_id,
            type_id: 995_401,
            owner_id: corp_id,
            location_id: sid,
            flag: InventoryFlag::HiSlot0,
            quantity: 1,
            singleton: true,
            ..Default::default()
        };
        let target = HostileTargetInfo {
            ship_id: 995_401_099,
            pilot_id: 90_000_099,
            position: DVec3::new(1_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            sig_radius: 40.0,
            dist_m: 1_000.0,
        };

        ctx.db.with_mut_snapshot(|snap| {
            snap.structures.insert(
                sid,
                UpwellStructureRecord {
                    structure_id: sid,
                    type_id: 35_832,
                    owner_corp_id: corp_id,
                    solar_system_id: 30_000_142,
                    state: "ShieldVulnerable".into(),
                    ..Default::default()
                },
            );
            snap.items.insert(weapon_id, weapon.clone());
            snap.items.insert(
                foreign_charge_id,
                InventoryItemRecord {
                    item_id: foreign_charge_id,
                    type_id: 995_402,
                    owner_id: corp_id + 77,
                    location_id: sid,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 5,
                    ..Default::default()
                },
            );
            let dmg = resolve_structure_weapon_tick(
                &ctx,
                snap,
                sid,
                DVec3::ZERO,
                &[weapon],
                &[target],
                0,
                false,
                4.0,
            );
            assert!(dmg.is_empty());
            assert_eq!(snap.items[&foreign_charge_id].quantity, 5);
        });
    }
}

