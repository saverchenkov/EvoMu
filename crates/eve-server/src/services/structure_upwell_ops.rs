//! `structure_upwell_ops` — Upwell structure unanchor/rename, vulnerability
//! schedule, asset safety, structure control, descriptions, deliveries, cargo drop-off, guests
//! and hangar view. Only RPC names present in the V24 client are dispatched here; anything
//! else falls through to `UnimplementedRPC`.
#![forbid(unsafe_code)]
use crate::router::ServerContext;
use eve_db::{InventoryFlag, UpwellStructureRecord, WorldStateSnapshot};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{is_npc_corp_id_range, is_npc_corporation, is_player_corp_id_range};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const STRUCT_EXT_STATE_KEY: i64 = -7_700_001;
/// Asset safety: wraps become deliverable 5 days after creation (ledger acceptance text).
pub const ASSET_SAFETY_DELIVERY_DELAY_SECS: u64 = 5 * 86_400;
/// Asset safety: wraps not delivered within 20 days are auto-delivered to nearest NPC station (`feat:lifecycle.asset_safety-auto_delivery`).
pub const ASSET_SAFETY_AUTO_DELIVERY_SECS: u64 = 20 * 86_400;
/// Asset safety: delivering/retrieving a wrap outside same-system manual window costs 15% of its estimated value.
const ASSET_SAFETY_FEE_FRACTION: f64 = 0.15;
/// Unanchoring timer (ledger acceptance text: 7-day timer).
const UNANCHOR_TIMER_SECS: u64 = 7 * 86_400;
pub const ANSIBLEX_TYPE_ID: u32 = 35841;
pub const PROFILE_CHANGE_DELAY_SECS: u64 = 5 * 60;
pub fn reinforce_change_delay_secs(ctx: &ServerContext, sys_id: u32) -> u64 {
    if super::structure_lifecycle::space_class(ctx, sys_id) == super::structure_lifecycle::SpaceClass::HighSec { 30 * 86_400 } else { 7 * 86_400 }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetSafetyWrapRecord {
    pub wrap_id: i64,
    pub owner_id: i64,
    pub is_corp: bool,
    pub source_structure_id: i64,
    pub source_structure_name: String,
    pub solar_system_id: u32,
    pub created_unix: u64,
    pub deliverable_after_unix: u64,
    pub delivered_to_id: Option<i64>,
    pub item_ids: Vec<i64>,
    /// DERIVED: sum of SDE `basePrice * quantity`; the live server uses market estimates.
    pub estimated_value_isk: f64,
    #[serde(default)]
    pub nearest_npc_station_id: Option<i64>,
    #[serde(default)]
    pub auto_delivered: bool,
    #[serde(default)]
    pub retrieval_fee_paid: bool,
}

/// Per-structure lifecycle bookkeeping used by `structure_lifecycle`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructureLifecycleState {
    pub repair_until_unix: Option<u64>, pub fight_started_unix: Option<u64>, pub reinforce_jitter_secs: i64,
    pub last_fuel_tick_unix: Option<u64>, pub low_power_since_unix: Option<u64>, pub online_modules: Vec<i64>,
    #[serde(default)] pub unjittered_reinforce_exit_unix: Option<u64>,
    #[serde(default)] pub shield_fight_started_unix: Option<u64>,
    #[serde(default)] pub armor_reinforce_secs_applied: Option<u64>,
    #[serde(default)] pub anchoring_duration_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessGroupRecord {
    pub group_id: i64, pub creator_id: i64, pub owner_corp_id: i64, pub name: String, pub description: String, pub members: HashMap<i64, i64>,
}

fn default_true() -> bool { true }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructureAccessProfile {
    pub profile_id: i64, pub owner_corp_id: i64, pub name: String, pub description: String, pub access_group_ids: HashSet<i64>,
    pub blocked_characters: HashSet<i64>, pub allowed_characters: HashSet<i64>, pub blocked_corporations: HashSet<i64>,
    pub allowed_corporations: HashSet<i64>, pub blocked_alliances: HashSet<i64>, pub allowed_alliances: HashSet<i64>,
    pub corp_only: bool, pub service_settings: HashMap<i64, i64>, pub general_settings: HashMap<i64, bool>,
    #[serde(default)] pub defense_group_ids: HashSet<i64>,
    #[serde(default)] pub defense_allowed_characters: HashSet<i64>,
    #[serde(default)] pub defense_blocked_characters: HashSet<i64>,
    #[serde(default)] pub defense_settings: Option<crate::services::structure_acl_defense_rules::StructureDefenseSettings>,
    #[serde(default)] pub is_default: bool,
    #[serde(default)] pub service_acl_rules: HashMap<i64, Vec<(i64, i64)>>,
    #[serde(default)] pub service_acl_groups: HashMap<i64, HashSet<i64>>,
    #[serde(default)] pub has_defense_config: bool,
    #[serde(default = "default_true")] pub auto_defense_enabled: bool,
    #[serde(default = "default_true")] pub auto_target_attackers: bool,
    #[serde(default = "default_true")] pub auto_target_war_targets: bool,
    #[serde(default)] pub defense_standing_threshold: f64,
    #[serde(default = "default_true")] pub target_blocked_acl: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)] #[serde(default)]
pub struct InFlightGuidedBombRecord { pub bomb_id: i64, pub structure_id: i64, pub structure_corp_id: i64, pub gunner_char_id: i64, pub solar_system_id: u32, pub target_id: i64, pub bomb_type_id: u32, pub remaining_flight_s: f64 }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)] #[serde(default)]
pub struct StructureExtendedState {
    pub unanchoring_until_unix: HashMap<i64, u64>, pub descriptions: HashMap<i64, String>, pub active_pilot_by_structure: HashMap<i64, i64>,
    pub pending_reinforce_schedule: HashMap<i64, (u8, u8, u64)>, pub asset_safety_wraps: HashMap<i64, AssetSafetyWrapRecord>,
    pub lifecycle: HashMap<i64, StructureLifecycleState>, pub war_hq_structures: std::collections::HashSet<i64>,
    pub jump_bridge_links: HashMap<i64, i64>, pub access_profiles: HashMap<i64, StructureAccessProfile>,
    pub profiles_by_id: HashMap<i64, StructureAccessProfile>, pub structure_profile_id: HashMap<i64, i64>, pub owner_groups: HashMap<i64, AccessGroupRecord>,
    #[serde(default)] pub hacked_reinforce_reveals: HashMap<i64, HashSet<i64>>,
    #[serde(default)] pub pending_profile_applications: HashMap<i64, (i64, u64)>,
    #[serde(default)] pub previous_ship_by_structure: HashMap<i64, i64>,
    #[serde(default)] pub standup_module_cycle_until_unix: HashMap<i64, u64>,
    #[serde(default)] pub gunner_immobilized_until_unix: HashMap<i64, u64>,
    #[serde(default)] pub in_flight_guided_bombs: HashMap<i64, InFlightGuidedBombRecord>,
    #[serde(default)] pub weapon_cooldowns: HashMap<i64, f64>,
    #[serde(default)] pub default_profile_by_corp: HashMap<i64, i64>,
    #[serde(default)] pub structure_auto_targets: HashMap<i64, Vec<i64>>,
    #[serde(default)] pub vorton_tether_until_unix: HashMap<i64, u64>,
    #[serde(default)] pub structure_cap_state: HashMap<i64, (f64, u64)>,
    #[serde(default)] pub structure_auto_shot_cursor: HashMap<i64, usize>,
    #[serde(default)] pub jump_bridge_desired_dest: HashMap<i64, u32>,
}

pub fn load_ext_state(snap: &WorldStateSnapshot) -> StructureExtendedState {
    snap.item_custom_names.get(&STRUCT_EXT_STATE_KEY).and_then(|raw| serde_json::from_str::<StructureExtendedState>(raw).ok()).unwrap_or_default()
}

pub fn save_ext_state(snap: &mut WorldStateSnapshot, state: &StructureExtendedState) {
    if snap.item_custom_names.contains_key(&STRUCT_EXT_STATE_KEY) {
        if load_ext_state(snap) == *state {
            return;
        }
    } else if *state == StructureExtendedState::default() {
        return;
    }
    if let Ok(json) = serde_json::to_string(state) {
        snap.item_custom_names.insert(STRUCT_EXT_STATE_KEY, json);
    }
}

pub(crate) fn err(code: &str, message: impl Into<String>) -> BridgeRpcError { BridgeRpcError { code: code.into(), message: message.into(), client_error: None } }
pub(crate) fn arg_i64(args: &[PyRep], idx: usize) -> Option<i64> { args.get(idx).and_then(|a| a.as_i64()) }

/// Applies a pending vulnerability-schedule change once its change delay has elapsed.
pub fn apply_pending_reinforce_schedule(ctx: &ServerContext, snap: &mut WorldStateSnapshot, ext: &mut StructureExtendedState, structure_id: i64, now_unix: u64) {
    let Some(st) = snap.structures.get(&structure_id).cloned() else { return; };
    if st.state.starts_with("Reinforced") || st.state == "ArmorReinforced" || st.state == "HullReinforced" { return; }
    let Some(profile) = super::structure_lifecycle::structure_profile(ctx, st.type_id) else { return; };
    let power = super::structure_lifecycle::power_state(ctx, snap, ext, &st, now_unix);
    let max_shield = super::structure_lifecycle::effective_max_shield(ctx, snap, &profile, structure_id, power);
    let at_full = st.shield_hp + 1e-3 >= max_shield && st.armor_hp + 1e-3 >= profile.armor_hp;
    let not_rep = !ext.lifecycle.get(&structure_id).and_then(|l| l.repair_until_unix).is_some_and(|t| now_unix < t);
    if st.state != "ShieldVulnerable" || now_unix < st.reinforced_until_unix || !at_full || !not_rep { return; }
    if let Some(&(hour, day, apply_at)) = ext.pending_reinforce_schedule.get(&structure_id) {
        if now_unix >= apply_at {
            snap.structure_vulnerability_windows.insert(structure_id, (u64::from(hour), u64::from(day)));
            ext.pending_reinforce_schedule.remove(&structure_id);
        }
    }
}

pub fn apply_pending_profile_applications(ext: &mut StructureExtendedState, now_unix: u64) {
    let due: Vec<(i64, i64)> = ext.pending_profile_applications.iter().filter(|(_, &(_, t))| now_unix >= t).map(|(&s, &(p, _))| (s, p)).collect();
    for (sid, pid) in due {
        ext.pending_profile_applications.remove(&sid);
        if let Some(prof) = ext.profiles_by_id.get(&pid).cloned() {
            ext.structure_profile_id.insert(sid, pid);
            ext.access_profiles.insert(sid, prof);
        }
    }
}

pub fn apply_pending_profile_applications_with_snap(snap: &mut WorldStateSnapshot, ext: &mut StructureExtendedState, now_unix: u64) -> Vec<(i64, i64, u32, i64)> {
    let due: Vec<(i64, i64)> = ext.pending_profile_applications.iter().filter(|(_, &(_, t))| now_unix >= t).map(|(&s, &(p, _))| (s, p)).collect();
    if due.is_empty() {
        return Vec::new();
    }
    for (sid, pid) in due {
        ext.pending_profile_applications.remove(&sid);
        if let Some(prof) = ext.profiles_by_id.get(&pid).cloned() {
            let defense_opt = prof.defense_settings.clone();
            ext.structure_profile_id.insert(sid, pid);
            ext.access_profiles.insert(sid, prof);
            if let Some(mut ds) = defense_opt {
                let existing = crate::services::structure_acl_defense_rules::load_defense_settings(snap, sid);
                ds.structure_id = sid;
                if ds.known_attackers.is_empty() {
                    ds.known_attackers = existing.known_attackers;
                    ds.known_attacker_timestamps = existing.known_attacker_timestamps;
                }
                crate::services::structure_acl_defense_rules::save_defense_settings(snap, &ds);
            }
        }
    }
    save_ext_state(snap, ext);
    let released = crate::services::structure_control_ops::release_unauthorized_structure_controllers_in_snap(snap);
    *ext = load_ext_state(snap);
    released
}

pub async fn handle(ctx: &ServerContext, session: &mut SessionState, service: &str, method: &str, args: &[PyRep], _kwargs: &HashMap<String, PyRep>) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("structureDeployment", "Unanchor") => Some(handle_structure_unanchor(ctx, session, args)),
        ("structureDeployment", "CancelUnanchor") => Some(handle_structure_cancel_unanchor(ctx, session, args)),
        ("structureDeployment", "RenameStructure") => Some(handle_structure_rename(ctx, session, args)),
        ("structureVulnerability", "UpdateReinforceTimesFromClient") => Some(handle_update_reinforce_times(ctx, session, args)),
        // parity: feat:structures.asset-safety-manual
        ("structureAssetSafety", "MovePersonalAssetsToSafety") => Some(handle_move_assets_to_safety(ctx, session, args, false)),
        ("structureAssetSafety", "MoveCorpAssetsToSafety") => Some(handle_move_assets_to_safety(ctx, session, args, true)),
        ("structureAssetSafety", "GetItemsInSafetyForCharacter") => Some(handle_get_items_in_safety(ctx, session, false)),
        ("structureAssetSafety", "GetItemsInSafetyForCorp") => Some(handle_get_items_in_safety(ctx, session, true)),
        ("structureAssetSafety", "GetWrapNames") => Some(handle_get_wrap_names(ctx, session, args)),
        ("structureAssetSafety", "GetStructuresICanDeliverTo") => Some(handle_get_structures_i_can_deliver_to(ctx, session, args)),
        ("structureAssetSafety", "MoveSafetyWrapToStructure") => Some(handle_move_safety_wrap_to_structure(ctx, session, args)),
        // parity: feat:admin.gm-assetsafety-time
        ("structureAssetSafety", "MoveEjectTimeGM") => {
            Some(handle_move_eject_time_gm(ctx, session, args))
        }
        ("structureControl", "TakeControl") => Some(crate::services::structure_control_ops::handle_take_control(ctx, session, args).await),
        ("structureControl", "ReleaseControl") => Some(crate::services::structure_control_ops::handle_release_control(ctx, session, args)),
        ("structureControl", "GetStructurePilot") => Some(crate::services::structure_control_ops::handle_get_structure_pilot(ctx, session, args)),
        ("structureControl", "BoardStructure") => Some(crate::services::structure_control_ops::handle_board_structure(ctx, session, args).await),
        ("structureControl", "EjectFromStructure") => Some(crate::services::structure_control_ops::handle_eject_from_structure(ctx, session, args)),
        ("structureSettings", "CharacterHasService") => Some(crate::services::structure_acl_defense_rules::handle_character_has_service(ctx, session, args)),
        ("structureSettings", "CharacterCheckService") => Some(crate::services::structure_acl_defense_rules::handle_character_check_service(ctx, session, args)),
        ("structureSettings", "CharacterGetService") => Some(crate::services::structure_acl_defense_rules::handle_character_get_service(ctx, session, args)),
        ("structureSettings", "CharacterHasSetting") => Some(crate::services::structure_acl_defense_rules::handle_character_has_setting(ctx, session, args)),
        ("structureSettings", "CharacterGetServices") => Some(crate::services::structure_acl_defense_rules::handle_character_get_services(ctx, session, args)),
        ("structureSettings", "clear_memoized") | ("structureDirectory", "clear_memoized") => {
            Some(handle_structure_clear_memoized(ctx, session))
        }
        // V24 client structureProfiles RPCs & structureSettings profile aliases
        ("structureProfiles", "GetProfiles") => {
            Some(super::structure_profiles_rpc::handle_get_profiles(ctx, session))
        }
        ("structureProfiles", "GetProfileSettings") => {
            Some(super::structure_profiles_rpc::handle_get_profile_settings(ctx, session, args))
        }
        ("structureProfiles", "CreateProfile") | ("structureSettings", "CreateProfile") => {
            Some(super::structure_profiles_rpc::handle_create_profile(ctx, session, args))
        }
        ("structureProfiles", "DuplicateProfile") => {
            Some(super::structure_profiles_rpc::handle_duplicate_profile(ctx, session, args))
        }
        ("structureProfiles", "SetDefaultProfile") => {
            Some(super::structure_profiles_rpc::handle_set_default_profile(ctx, session, args))
        }
        ("structureProfiles", "SaveProfileSettings")
        | ("structureSettings", "SaveProfileSettings") => {
            Some(super::structure_profiles_rpc::handle_save_profile_settings(ctx, session, args))
        }
        ("structureProfiles", "UpdateProfile") | ("structureSettings", "UpdateProfile") => {
            Some(super::structure_profiles_rpc::handle_update_profile(ctx, session, args))
        }
        ("structureProfiles", "ChangeProfiles") | ("structureSettings", "ChangeProfiles") => {
            Some(super::structure_profiles_rpc::handle_change_profiles(ctx, session, args))
        }
        ("structureProfiles", "DeleteProfile") => {
            Some(super::structure_profiles_rpc::handle_delete_profile(ctx, session, args))
        }
        // ownerGroupManager RPCs
        ("ownerGroupManager", "Create") => {
            Some(crate::services::structure_profile_services::handle_create_owner_group(ctx, session, args))
        }
        ("ownerGroupManager", "AddMembers") => {
            Some(crate::services::structure_profile_services::apply_group_member_batch(ctx, session, args, true))
        }
        ("ownerGroupManager", "DeleteMembers") => {
            Some(crate::services::structure_profile_services::apply_group_member_batch(ctx, session, args, false))
        }
        // parity: feat:structures.structure-description
        ("structureDirectory", "SetStructureDescription") => Some(handle_set_structure_description(ctx, session, args)),
        ("structureDirectory", "GetStructureDescription") => Some(handle_get_structure_description(ctx, session, args)),
        ("structureDirectory", "GetStructures") => Some(super::structure_lifecycle_rpc::handle_get_structures(ctx, session, false)),
        ("structureDirectory", "GetCorporationStructures") => Some(super::structure_lifecycle_rpc::handle_get_structures(ctx, session, true)),
        ("structureDirectory", "GetStructureInfo") => Some(super::structure_lifecycle_rpc::handle_get_structure_info(ctx, session, args)),
        // parity: feat:structures.deliveries
        ("structureDeliveries", "Deliver") => Some(super::structure_lifecycle_rpc::handle_structure_deliver(ctx, session, args)),
        // parity: feat:structures.cargo-dropoff
        ("structureCargoDelivery", "DropOffItems") | ("structureCargo", "CargoDropoff") => {
            Some(super::structure_lifecycle_rpc::handle_cargo_dropoff(ctx, session, args).await)
        }
        // parity: feat:structures.guests
        ("structureGuests", "GetGuests") => Some(handle_structure_get_guests(ctx, session, args)),
        // parity: feat:structures.hangar-view
        ("structureHangarViewMgr", "GetMyHangarViewState") => Some(handle_get_hangar_view_state(ctx, session)),
        ("jumpCloneSvc", "GetNumClonesInPilotsStructure") => Some(handle_get_num_clones_in_structure(ctx, session, args)),
        // parity: feat:navigation.ansiblex-jump
        ("structureJumpBridgeMgr", "CmdJumpThroughStructureStargate") => Some(super::structure_lifecycle_rpc::handle_cmd_jump_through_structure_stargate(ctx, session, args).await),
        // parity: feat:navigation.ansiblex-link
        ("structureJumpBridgeMgr", "GetLinkedStructure") => Some(super::structure_lifecycle_rpc::handle_get_linked_structure(ctx, session, args)),
        ("structureJumpBridgeMgr", "GetJbStructureDestination") => Some(super::structure_lifecycle_rpc::handle_get_jb_structure_destination(ctx, session, args)),
        ("structureDirectory", "GetJumpBridgesWithMyAccess") => Some(super::structure_lifecycle_rpc::handle_get_jump_bridges_with_my_access(ctx, session)),
        ("structureDirectory", "GetNearbyJumpBridges") => Some(super::structure_lifecycle_rpc::handle_get_nearby_jump_bridges(ctx, session)),
        _ => None,
    }
}

pub(crate) fn require_structure_corp_member(snap: &WorldStateSnapshot, char_id: i64, structure_id: i64) -> Result<UpwellStructureRecord, BridgeRpcError> {
    let Some(st) = snap.structures.get(&structure_id).cloned() else {
        return Err(err("StructureNotFound", format!("Structure {structure_id} does not exist")));
    };
    if st.is_destroyed() {
        return Err(err("StructureDestroyed", format!("Structure {structure_id} has been destroyed")));
    }
    let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
    // Reject unowned (`owner_corp_id <= 0`) structures so default-initialized records never grant corp access.
    if st.owner_corp_id <= 0 || st.owner_corp_id != caller_corp {
        return Err(err("StructureOwnershipViolation", format!("Character {char_id} (corp {caller_corp}) does not belong to owning corp {} of structure {structure_id}", st.owner_corp_id)));
    }
    Ok(st)
}

fn handle_structure_unanchor(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).ok_or_else(|| err("MissingStructureId", "Unanchor requires structureID"))?;
    let now_unix = ctx.now_unix();
    let (st, until, home_moved_chars) = ctx.db.try_with_mut_snapshot(|snap| {
        let st = require_structure_corp_manager(snap, session, char_id, structure_id)?;
        let mut ext = load_ext_state(snap);
        let under_repair = ext.lifecycle.get(&structure_id).and_then(|l| l.repair_until_unix).is_some_and(|t| now_unix < t);
        if st.state.starts_with("Reinforced") || !matches!(st.state.as_str(), "ShieldVulnerable" | "Anchored") || now_unix < st.reinforced_until_unix || under_repair {
            return Err(err("CannotUnanchorReinforcedStructure", format!("Structure {structure_id} cannot be unanchored while reinforced or under repair")));
        }
        if ext.unanchoring_until_unix.contains_key(&structure_id) {
            return Err(err("StructureAlreadyUnanchoring", format!("Structure {structure_id} is already unanchoring")));
        }
        let until = now_unix + UNANCHOR_TIMER_SECS;
        ext.unanchoring_until_unix.insert(structure_id, until);
        save_ext_state(snap, &ext);
        let affected: Vec<i64> = snap.characters.values().filter(|c| c.home_station_id == structure_id).map(|c| c.character_id).collect();
        let mut moved = Vec::new();
        for cid in affected {
            let new_home = super::structure_lifecycle::resolve_char_school_or_nearest_station(ctx, snap, cid, st.solar_system_id);
            if let Some(ch) = snap.characters.get_mut(&cid) {
                ch.home_station_id = new_home;
                moved.push(cid);
            }
        }
        Ok((st, until, moved))
    })?;
    ctx.emit_typed(
        crate::router::NotificationTarget::Corporation(st.owner_corp_id),
        crate::router::notify_registry::OnCorporationStructuresUpdated {},
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::SolarSystem(st.solar_system_id),
        crate::router::notify_registry::OnStructureStateChanged {
            solar_system_id: i64::from(st.solar_system_id),
            structure_id,
            state: "Unanchoring".into(),
        },
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::SolarSystem(st.solar_system_id),
        crate::router::notify_registry::OnCurrentStructureStateChanged {
            solar_system_id: i64::from(st.solar_system_id),
            structure_id,
            state: "Unanchoring".into(),
        },
    );
    for cid in if home_moved_chars.is_empty() { vec![char_id] } else { home_moved_chars } {
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(cid),
            crate::router::notify_registry::OnHomeStationMovedFromStructure {},
        );
    }
    Ok(PyRep::keyval([("structureID", PyRep::Integer(structure_id)), ("state", PyRep::String("Unanchoring".into())), ("unanchorCompleteUnix", PyRep::Integer(until as i64))]))
}

fn handle_structure_cancel_unanchor(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).ok_or_else(|| err("MissingStructureId", "CancelUnanchor requires structureID"))?;
    ctx.db.try_with_mut_snapshot(|snap| {
        let st = require_structure_corp_manager(snap, session, char_id, structure_id)?;
        let mut ext = load_ext_state(snap);
        if ext.unanchoring_until_unix.remove(&structure_id).is_none() {
            return Err(err("StructureNotUnanchoring", format!("Structure {structure_id} does not have an active unanchoring timer")));
        }
        save_ext_state(snap, &ext);
        Ok(PyRep::keyval([("structureID", PyRep::Integer(structure_id)), ("state", PyRep::String(st.state)), ("unanchoringCancelled", PyRep::Bool(true))]))
    })
}

fn handle_structure_rename(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).ok_or_else(|| err("MissingStructureId", "RenameStructure requires structureID"))?;
    let new_name = args.get(1).and_then(|a| a.as_str()).map(str::trim).filter(|s| !s.is_empty() && s.chars().count() <= 100)
        .ok_or_else(|| err("InvalidStructureName", "Structure name must be 1..=100 non-whitespace characters"))?.to_string();
    let st = ctx.db.try_with_mut_snapshot(|snap| {
        let st = require_structure_corp_manager(snap, session, char_id, structure_id)?;
        if let Some(st_mut) = snap.structures.get_mut(&structure_id) { st_mut.name = new_name.clone(); }
        snap.item_custom_names.insert(structure_id, new_name.clone());
        Ok(st)
    })?;
    ctx.emit_typed(
        crate::router::NotificationTarget::Corporation(st.owner_corp_id),
        crate::router::notify_registry::OnCorporationStructuresUpdated {},
    );
    let (group_id, category_id) = ctx
        .sde
        .types
        .get(&st.type_id)
        .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
        .unwrap_or((1657, 65));
    let alliance_id = ctx
        .db
        .with_snapshot(|snap| snap.corporations.get(&st.owner_corp_id).and_then(|c| c.alliance_id));
    let make_slim_kv = |name: String| {
        crate::router::notify_registry::SlimItemKeyVal::for_space_ship(
            crate::router::notify_registry::SpaceShipSlimFields {
                item_id: structure_id,
                type_id: i64::from(st.type_id),
                group_id,
                category_id,
                owner_id: st.owner_corp_id,
                char_id: None,
                corp_id: Some(st.owner_corp_id),
                alliance_id,
                name,
            },
        )
    };
    let old_slim_kv = make_slim_kv(st.name.clone());
    let slim_kv = make_slim_kv(new_name.clone());
    if let Some(scene) =
        crate::router::notify_registry::BallparkScene::try_solar_system(st.solar_system_id)
    {
        ctx.emit_typed(
            crate::router::NotificationTarget::SolarSystem(st.solar_system_id),
            crate::router::notify_registry::OnSlimItemChange {
                scene,
                old_slim: crate::router::notify_registry::ToNotifyArg::into_notify_arg(old_slim_kv),
                new_slim: slim_kv,
            },
        );
    }
    crate::services::notify_emitters_skills_trade_godma::emit_structure_cfg_data_changed(ctx, st.solar_system_id, structure_id, &new_name, st.position);
    crate::services::notify_emitters_character_services::emit_facilities_updated(ctx, Some(st.solar_system_id), char_id, structure_id);
    Ok(PyRep::keyval([("structureID", PyRep::Integer(structure_id)), ("name", PyRep::String(new_name))]))
}

fn handle_update_reinforce_times(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).ok_or_else(|| err("MissingStructureId", "UpdateReinforceTimesFromClient requires structureID"))?;
    let hour = arg_i64(args, 1).unwrap_or(-1);
    let weekday = arg_i64(args, 2).unwrap_or(-1);
    if !(0..24).contains(&hour) || !(0..7).contains(&weekday) {
        return Err(err("InvalidReinforceSchedule", format!("Reinforce hour ({hour}) must be 0..23 and weekday ({weekday}) 0..6")));
    }
    let now_unix = ctx.now_unix();
    let (st, cur_hour, cur_day, apply_after, hacked_chars) = ctx.db.try_with_mut_snapshot(|snap| {
        let st = require_structure_corp_manager(snap, session, char_id, structure_id)?;
        let mut ext = load_ext_state(snap);
        apply_pending_reinforce_schedule(ctx, snap, &mut ext, structure_id, now_unix);
        let (ch, cd) = snap.structure_vulnerability_windows.get(&structure_id).copied().unwrap_or((18, 5));
        let base_now = if st.state != "ShieldVulnerable" || now_unix < st.reinforced_until_unix { now_unix.max(st.reinforced_until_unix) } else { now_unix };
        let apply_after = base_now + reinforce_change_delay_secs(ctx, st.solar_system_id);
        ext.pending_reinforce_schedule.insert(structure_id, (hour as u8, weekday as u8, apply_after));
        let hacked_chars: Vec<i64> = ext.hacked_reinforce_reveals.get(&structure_id).cloned().unwrap_or_default().into_iter().collect();
        save_ext_state(snap, &ext);
        if st.type_id == crate::services::sov_services::TYPE_SOVEREIGNTY_HUB
            || crate::services::sov_gameplay::sov_structure_type_ids(&ctx.sde).contains(&st.type_id)
        {
            let _ = crate::services::sov_gameplay::apply_adm_scaled_vulnerability_window_in_snap(snap, structure_id, hour as u32);
        }
        Ok((st, ch as i64, cd as i64, apply_after, hacked_chars))
    })?;
    let hack_tuple = PyRep::Tuple(vec![PyRep::Integer(cur_day), PyRep::Integer(cur_hour), PyRep::Integer(weekday), PyRep::Integer(hour), PyRep::Integer(apply_after as i64)]);
    ctx.emit_typed(
        crate::router::NotificationTarget::Corporation(st.owner_corp_id),
        crate::router::notify_registry::OnStructureHacked {
            structure_id,
            reinforce_timing: hack_tuple.clone(),
        },
    );
    for hc in hacked_chars {
        ctx.emit_typed_with_id_type(
            crate::router::NotificationTarget::Character(hc),
            "charid",
            crate::router::notify_registry::OnStructureHacked {
                structure_id,
                reinforce_timing: hack_tuple.clone(),
            },
        );
    }
    Ok(PyRep::keyval([("structureID", PyRep::Integer(structure_id)), ("nextReinforceHour", PyRep::Integer(hour)), ("nextReinforceWeekday", PyRep::Integer(weekday)), ("applyAfterUnix", PyRep::Integer(apply_after as i64))]))
}

fn handle_move_assets_to_safety(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep], is_corp: bool) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 1).ok_or_else(|| err("MissingStructureId", "MoveAssetsToSafety requires (solarSystemID, structureID)"))?;
    if !is_corp && session.structure_id == Some(structure_id) {
        return Err(err("CannotAssetSafetyWhileDockedInTargetStructure", format!("Cannot manually move personal assets to safety while docked inside structure {structure_id}")));
    }
    let now_unix = ctx.now_unix();
    let (wrap_id, owner_id, sys_id, count) = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(st) = snap.structures.get(&structure_id).cloned() else { return Err(err("StructureNotFound", format!("Structure {structure_id} not found"))); };
        if st.is_destroyed() { return Err(err("StructureDestroyed", format!("Structure {structure_id} has already been destroyed"))); }
        if super::structure_lifecycle::space_class(ctx, st.solar_system_id) == super::structure_lifecycle::SpaceClass::Wormhole {
            return Err(err("AssetSafetyUnavailableInWormhole", format!("Asset safety is unavailable in wormhole system {}", st.solar_system_id)));
        }
        let owner_id = if is_corp { snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0) } else { char_id };
        if is_corp {
            if st.owner_corp_id != owner_id {
                return Err(err("StructureOwnershipViolation", format!("Character {char_id} (corp {owner_id}) cannot move corporate assets from structure {structure_id} owned by corp {}", st.owner_corp_id)));
            }
            let has_dir = session.has_gm_role()
                || has_db_corp_asset_safety_role(
                    ctx,
                    snap,
                    char_id,
                    owner_id,
                    Some(structure_id),
                    eve_db::corp_roles::ROLE_DIRECTOR,
                    now_unix,
                );
            if !has_dir { return Err(err("InsufficientCorpRoles", "Moving corporate assets to safety requires Director or CEO role")); }
        }
        let ext_active = load_ext_state(snap);
        let ext_active_ships: HashSet<i64> = session
            .ship_id
            .into_iter()
            .filter(|&id| id > 0)
            .chain(
                ext_active
                    .previous_ship_by_structure
                    .iter()
                    .filter(|(sid, _)| ext_active.active_pilot_by_structure.contains_key(sid))
                    .map(|(_, &sh)| sh)
                    .filter(|&id| id > 0),
            )
            .collect();
        let has_locked_descendant = |root_id: i64| -> bool {
            let mut visited = HashSet::from([root_id]);
            let mut front = vec![root_id];
            while !front.is_empty() {
                let mut next = Vec::new();
                for parent_id in front {
                    for ch in snap.items.items_in_location(parent_id) {
                        if !visited.insert(ch.item_id) {
                            continue;
                        }
                        if ch.flag == InventoryFlag::Locked
                            || snap.is_item_locked_in_contract_or_job(ch.item_id)
                        {
                            return true;
                        }
                        next.push(ch.item_id);
                    }
                }
                front = next;
            }
            false
        };
        let mut item_ids: Vec<i64> = snap
            .items
            .items_in_location(structure_id)
            .filter(|i| {
                i.owner_id == owner_id
                    && !ext_active_ships.contains(&i.item_id)
                    && snap.characters.character_by_active_ship(i.item_id).is_none()
                    && !matches!(i.flag as u16, 11..=34 | 87 | 92..=94 | 125..=132 | 163..=172 | 180)
                    && i.flag != InventoryFlag::SpecializedFuelBay
                    && i.flag != InventoryFlag::StructureFuel
                    && i.flag != InventoryFlag::StructureDeedBay
                    && i.flag != InventoryFlag::Locked
                    && !snap.is_item_locked_in_contract_or_job(i.item_id)
                    && !has_locked_descendant(i.item_id)
            })
            .map(|i| i.item_id)
            .collect();
        item_ids.sort_unstable();
        if item_ids.is_empty() { return Err(err("NoAssetsToMoveToSafety", format!("Owner {owner_id} has no eligible items in structure {structure_id}"))); }
        let mut all_ids_for_val = item_ids.clone();
        let mut seen_for_val: HashSet<i64> = item_ids.iter().copied().collect();
        let mut frontier = item_ids.clone();
        while !frontier.is_empty() {
            let mut children = Vec::new();
            for parent_id in frontier {
                for child_id in snap.items.ids_in_location(parent_id) {
                    if seen_for_val.insert(child_id) {
                        children.push(child_id);
                    }
                }
            }
            all_ids_for_val.extend(children.iter().copied());
            frontier = children;
        }
        let est_val: f64 = all_ids_for_val
            .iter()
            .filter_map(|id| snap.items.get(id))
            .map(|it| ctx.sde.types.get(&it.type_id).map(|t| t.base_price).unwrap_or(0.0) * f64::from(it.quantity.max(1)))
            .sum();
        snap.next_entity_id += 1;
        let wrap_id = snap.next_entity_id;
        for &iid in &item_ids {
            if let Some(it) = snap.items.get_mut(&iid) {
                it.location_id = wrap_id;
                it.flag = InventoryFlag::Locked;
            }
        }
        let nearest_station = super::structure_lifecycle::nearest_npc_station_from_pos(ctx, st.solar_system_id, glam::DVec3::from_array(st.position));
        let mut ext = load_ext_state(snap);
        ext.asset_safety_wraps.insert(wrap_id, AssetSafetyWrapRecord {
            wrap_id, owner_id, is_corp, source_structure_id: structure_id, source_structure_name: st.name, solar_system_id: st.solar_system_id,
            created_unix: now_unix, deliverable_after_unix: now_unix + ASSET_SAFETY_DELIVERY_DELAY_SECS, delivered_to_id: None,
            item_ids: item_ids.clone(), estimated_value_isk: est_val, nearest_npc_station_id: nearest_station,
            auto_delivered: false, retrieval_fee_paid: false,
        });
        save_ext_state(snap, &ext);
        Ok((wrap_id, owner_id, st.solar_system_id, item_ids.len()))
    })?;
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnAssetSafetyCreated {
            owner_id,
            solar_system_id: i64::from(sys_id),
            location_id: structure_id,
        },
    );
    if is_corp {
        ctx.emit_typed_with_id_type(
            crate::router::NotificationTarget::Corporation(owner_id),
            "corpid",
            crate::router::notify_registry::OnAssetSafetyCreated {
                owner_id,
                solar_system_id: i64::from(sys_id),
                location_id: structure_id,
            },
        );
    }
    Ok(PyRep::keyval([("wrapID", PyRep::Integer(wrap_id)), ("structureID", PyRep::Integer(structure_id)), ("ownerID", PyRep::Integer(owner_id)), ("itemCount", PyRep::Integer(count as i64)), ("deliverableAfterUnix", PyRep::Integer((now_unix + ASSET_SAFETY_DELIVERY_DELAY_SECS) as i64))]))
}

/// Lazily auto-delivers wraps older than 20 days to the nearest NPC station in the allowed security band (`feat:lifecycle.asset_safety-auto_delivery`).
pub fn sync_auto_delivered_asset_safety_wraps(ctx: &ServerContext) {
    let now_unix = ctx.now_unix();
    let has_due = ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        ext.asset_safety_wraps.values().any(|w| {
            w.delivered_to_id.is_none()
                && now_unix >= w.created_unix.saturating_add(ASSET_SAFETY_AUTO_DELIVERY_SECS)
        })
    });
    if !has_due {
        return;
    }
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        let mut changed = false;
        let wrap_ids: Vec<i64> = ext.asset_safety_wraps.keys().copied().collect();
        for wid in wrap_ids {
            let Some(w) = ext.asset_safety_wraps.get(&wid).cloned() else { continue };
            if w.delivered_to_id.is_none() && now_unix >= w.created_unix.saturating_add(ASSET_SAFETY_AUTO_DELIVERY_SECS) {
                let dest = w.nearest_npc_station_id.or_else(|| super::structure_lifecycle::nearest_npc_station(ctx, w.solar_system_id));
                if let Some(station_id) = dest {
                    if let Some(wm) = ext.asset_safety_wraps.get_mut(&wid) {
                        wm.nearest_npc_station_id = Some(station_id);
                        wm.delivered_to_id = Some(station_id);
                        wm.auto_delivered = true;
                        changed = true;
                    }
                    snap.items.entry(wid).or_insert_with(|| eve_db::InventoryItemRecord {
                        item_id: wid,
                        type_id: 60,
                        owner_id: w.owner_id,
                        location_id: station_id,
                        flag: InventoryFlag::Hangar,
                        quantity: 1,
                        singleton: true,
                        version: 1,
                        ..Default::default()
                    });
                }
            }
        }
        if changed {
            save_ext_state(snap, &ext);
        }
    });
}

/// Constructs a typed `StructureNotFound` error for missing or invalid Upwell structure IDs.
pub(crate) fn structure_not_found_err(structure_id: i64) -> BridgeRpcError {
    let msg = format!("Structure {structure_id} does not exist");
    BridgeRpcError::with_client_error(
        "StructureNotFound",
        msg.clone(),
        eve_proto::ClientError::CustomInfo(msg),
    )
}

/// Constructs a typed `StructureDestroyed` error for destroyed Upwell structures.
pub(crate) fn structure_destroyed_err(structure_id: i64) -> BridgeRpcError {
    let msg = format!("Structure {structure_id} has been destroyed");
    BridgeRpcError::with_client_error(
        "StructureDestroyed",
        msg.clone(),
        eve_proto::ClientError::CustomInfo(msg),
    )
}

/// Result of DB-authoritative corporation membership & role validation for structure/asset-safety RPCs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CorpRoleAuthOutcome {
    Authorized,
    NpcCorporation,
    InsufficientRoles,
}

/// Resolves `(is_ceo, effective_roles)` for `char_id` inside registered player corporation
/// `corp_id` strictly from DB state (`0` session role fallback), classifying NPC corporations
/// distinctly so callers never repeat NPC-corp range checks before checking roles.
fn db_corp_roles_for_member_checked(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    corp_id: i64,
    loc_id: Option<i64>,
    now_unix: u64,
) -> Result<(bool, u64), CorpRoleAuthOutcome> {
    if is_npc_corporation(&ctx.sde, corp_id) {
        return Err(CorpRoleAuthOutcome::NpcCorporation);
    }
    let Some(corp) = snap.corporations.get(&corp_id) else {
        return Err(CorpRoleAuthOutcome::InsufficientRoles);
    };
    let excluded_member = eve_db::corp_actor::is_excluded_corp_member(corp, char_id);
    if excluded_member {
        return Err(CorpRoleAuthOutcome::InsufficientRoles);
    }
    let (is_ceo, eff_roles) =
        snap.effective_corp_roles_at_db(corp_id, char_id, loc_id, now_unix);
    Ok((corp.ceo_id == char_id || is_ceo, eff_roles))
}

/// Returns `true` when `char_id` belongs to `st.owner_corp_id` in DB (`character.corporation_id`
/// matches, registered non-NPC corp, not excluded from `corp.members`) and holds CEO status or any
/// role bit in `required_any_roles` via DB-authoritative role resolution.
pub(crate) fn has_db_structure_corp_role(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    st: &UpwellStructureRecord,
    required_any_roles: u64,
    now_unix: u64,
) -> bool {
    let caller_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    if caller_corp != st.owner_corp_id {
        return false;
    }
    db_corp_roles_for_member_checked(
        ctx,
        snap,
        char_id,
        st.owner_corp_id,
        Some(st.structure_id),
        now_unix,
    )
    .is_ok_and(|(is_ceo, eff_roles)| is_ceo || (eff_roles & required_any_roles) != 0)
}

/// Evaluates whether `char_id` holds CEO status or `required_role` in registered player
/// corporation `corp_id` strictly from DB state (`0` session fallback), performing the NPC-corp
/// check once inside `db_corp_roles_for_member_checked`.
fn check_db_corp_asset_safety_role(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    corp_id: i64,
    loc_id: Option<i64>,
    required_role: u64,
    now_unix: u64,
) -> CorpRoleAuthOutcome {
    match db_corp_roles_for_member_checked(ctx, snap, char_id, corp_id, loc_id, now_unix) {
        Ok((is_ceo, eff_roles))
            if is_ceo || eve_db::corp_roles::has_role(eff_roles, required_role) =>
        {
            CorpRoleAuthOutcome::Authorized
        }
        Ok(_) => CorpRoleAuthOutcome::InsufficientRoles,
        Err(reason) => reason,
    }
}

/// Returns `true` when `char_id` belongs to registered player corporation `corp_id` (not excluded
/// from `corp.members`) and holds CEO status or `required_role` strictly from DB state (`0` session fallback).
fn has_db_corp_asset_safety_role(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    corp_id: i64,
    loc_id: Option<i64>,
    required_role: u64,
    now_unix: u64,
) -> bool {
    check_db_corp_asset_safety_role(ctx, snap, char_id, corp_id, loc_id, required_role, now_unix)
        == CorpRoleAuthOutcome::Authorized
}

fn handle_get_items_in_safety(ctx: &ServerContext, session: &mut SessionState, is_corp: bool) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    // Pure snapshot read: 20-day auto-delivery transitions run on the server tick
    // (`run_clock_advanced_sync_pipeline` -> `sync_all_structures`), never inside getters.
    ctx.db.with_snapshot(|snap| {
        let owner_id = if is_corp {
            snap.characters
                .get(&char_id)
                .map(|c| c.corporation_id)
                .unwrap_or(0)
        } else {
            char_id
        };
        if is_corp && !session.has_gm_role() {
            match check_db_corp_asset_safety_role(
                ctx,
                snap,
                char_id,
                owner_id,
                None,
                eve_db::corp_roles::ROLE_ACCOUNTANT,
                now_unix,
            ) {
                CorpRoleAuthOutcome::Authorized => {}
                CorpRoleAuthOutcome::NpcCorporation => {
                    return Err(err(
                        "CorpRoleDenied",
                        "Viewing corporate asset safety requires a player corporation",
                    ));
                }
                CorpRoleAuthOutcome::InsufficientRoles => {
                    return Err(err(
                        "CorpRoleDenied",
                        "Viewing corporate asset safety requires Accountant or Director role",
                    ));
                }
            }
        }
        let ext = load_ext_state(snap);
        let mut wraps: Vec<&AssetSafetyWrapRecord> = ext
            .asset_safety_wraps
            .values()
            .filter(|w| w.owner_id == owner_id && w.is_corp == is_corp && (w.delivered_to_id.is_none() || (w.auto_delivered && !w.retrieval_fee_paid)))
            .collect();
        wraps.sort_by_key(|w| w.wrap_id);
        let rows = wraps.into_iter().map(|w| PyRep::keyval([
            ("assetWrapID", PyRep::Integer(w.wrap_id)), ("ownerID", PyRep::Integer(w.owner_id)), ("solarSystemID", PyRep::Integer(i64::from(w.solar_system_id))),
            ("deliverableAfterUnix", PyRep::Integer(w.deliverable_after_unix as i64)), ("itemCount", PyRep::Integer(w.item_ids.len() as i64)),
            ("nearestNpcStationID", w.nearest_npc_station_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
            ("deliveredToID", w.delivered_to_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
            ("autoDelivered", PyRep::Bool(w.auto_delivered)),
        ])).collect();
        Ok(PyRep::List(rows))
    })
}

fn handle_get_wrap_names(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ids: Vec<i64> = match args.first() {
        Some(PyRep::List(items)) | Some(PyRep::Tuple(items)) => items.iter().filter_map(|x| x.as_i64()).collect(),
        Some(PyRep::Integer(id)) => vec![*id],
        _ => Vec::new(),
    };
    let now_unix = ctx.now_unix();
    // Pure snapshot read: check ownership/corp roles on snapshot without triggering any writes.
    ctx.db.with_snapshot(|snap| {
        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        let corp_authorized = !session.has_gm_role()
            && has_db_corp_asset_safety_role(
                ctx,
                snap,
                char_id,
                caller_corp,
                None,
                eve_db::corp_roles::ROLE_ACCOUNTANT,
                now_unix,
            );
        let ext = load_ext_state(snap);
        Ok(PyRep::Dict(
            ids.into_iter()
                .filter_map(|wid| {
                    ext.asset_safety_wraps
                        .get(&wid)
                        .filter(|w| {
                            session.has_gm_role()
                                || (!w.is_corp && w.owner_id == char_id)
                                || (w.is_corp && corp_authorized && w.owner_id == caller_corp)
                        })
                        .map(|w| (PyRep::Integer(wid), PyRep::String(w.source_structure_name.clone())))
                })
                .collect(),
        ))
    })
}

/// `GetStructuresICanDeliverTo(solarSystemID)`: live structures and NPC stations in that system.
fn handle_get_structures_i_can_deliver_to(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let sys_id = arg_i64(args, 0).and_then(|v| u32::try_from(v).ok()).or(session.solar_system_id).ok_or_else(|| err("MissingSolarSystemId", "GetStructuresICanDeliverTo requires solarSystemID"))?;
    let mut rows: Vec<(i64, u32)> = ctx.db.with_snapshot(|snap| {
        snap.structures
            .values()
            .filter(|s| s.solar_system_id == sys_id && !s.is_destroyed() && evaluate_character_structure_access_in_snap(snap, s.structure_id, char_id))
            .map(|s| (s.structure_id, s.type_id))
            .collect()
    });
    rows.extend(ctx.sde.stations.values().filter(|s| s.solar_system_id == sys_id).map(|s| (s.station_id, s.station_type_id)));
    rows.sort_unstable();
    let items: Vec<PyRep> = rows.into_iter().map(|(id, type_id)| PyRep::keyval([("itemID", PyRep::Integer(id)), ("typeID", PyRep::Integer(i64::from(type_id))), ("solarSystemID", PyRep::Integer(i64::from(sys_id)))])).collect();
    let first = items.first().cloned().unwrap_or(PyRep::None);
    Ok(PyRep::Tuple(vec![PyRep::List(items), first]))
}

/// Validates wrap existence, destination validity, ownership, and corporate Director/CEO role
/// without mutating state so unauthorized callers never trigger auto-delivery writes (`AUTHZ-77`).
fn validate_move_safety_wrap_access(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ext: &StructureExtendedState,
    session: &SessionState,
    char_id: i64,
    wrap_id: i64,
    explicit_dest_id: Option<i64>,
    now_unix: u64,
) -> Result<(AssetSafetyWrapRecord, i64, bool), BridgeRpcError> {
    let Some(wrap) = ext.asset_safety_wraps.get(&wrap_id).cloned() else {
        return Err(err("AssetSafetyWrapNotFound", format!("Asset safety wrap {wrap_id} not found")));
    };
    let dest_id = explicit_dest_id
        .or(wrap.delivered_to_id)
        .or(wrap.nearest_npc_station_id)
        .ok_or_else(|| err("MissingDestinationId", "MoveSafetyWrapToStructure requires destination ID"))?;
    let dest_is_station = ctx.sde.stations.contains_key(&dest_id);
    if !dest_is_station && !snap.structures.get(&dest_id).is_some_and(|s| !s.is_destroyed()) {
        return Err(err("InvalidAssetSafetyDestination", format!("Destination {dest_id} is not a station or live structure")));
    }
    let caller_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    if (wrap.is_corp && wrap.owner_id != caller_corp) || (!wrap.is_corp && wrap.owner_id != char_id) {
        return Err(err("NotAssetSafetyWrapOwner", format!("Wrap {wrap_id} is not owned by the caller")));
    }
    if wrap.is_corp
        && !session.has_gm_role()
        && !has_db_corp_asset_safety_role(
            ctx,
            snap,
            char_id,
            caller_corp,
            Some(dest_id),
            eve_db::corp_roles::ROLE_DIRECTOR,
            now_unix,
        )
    {
        return Err(err("InsufficientCorpRoles", "Delivering corporate asset safety wrap requires Director or CEO role"));
    }
    Ok((wrap, dest_id, dest_is_station))
}

fn handle_move_safety_wrap_to_structure(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let wrap_id = arg_i64(args, 0).ok_or_else(|| err("MissingWrapId", "MoveSafetyWrapToStructure requires wrapID"))?;
    let explicit_dest_id = arg_i64(args, 1);
    let now_unix = ctx.now_unix();
    // Authorize wrap ownership and destination before syncing any overdue auto-delivery writes
    // so unauthenticated/unauthorized callers cannot trigger state mutations.
    ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        validate_move_safety_wrap_access(
            ctx,
            snap,
            &ext,
            session,
            char_id,
            wrap_id,
            explicit_dest_id,
            now_unix,
        )
        .map(|_| ())
    })?;
    sync_auto_delivered_asset_safety_wraps(ctx);
    let (owner_id, is_corp, resp) = ctx.db.try_with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        let (wrap, dest_id, dest_is_station) = validate_move_safety_wrap_access(
            ctx,
            snap,
            &ext,
            session,
            char_id,
            wrap_id,
            explicit_dest_id,
            now_unix,
        )?;
        if wrap.delivered_to_id.is_some() && (!wrap.auto_delivered || wrap.retrieval_fee_paid) {
            return Err(err("AssetSafetyWrapAlreadyDelivered", format!("Asset safety wrap {wrap_id} has already been delivered")));
        }
        if now_unix < wrap.deliverable_after_unix {
            return Err(err("AssetSafetyCooldownActive", format!("Wrap {wrap_id} deliverable after {} (now {now_unix})", wrap.deliverable_after_unix)));
        }
        if wrap.auto_delivered {
            if Some(dest_id) != wrap.delivered_to_id && Some(dest_id) != wrap.nearest_npc_station_id {
                return Err(err("InvalidAssetSafetyDestination", format!("Auto-delivered wrap {wrap_id} must be retrieved at destination station")));
            }
        }
        let dest_sys = if let Some(st) = snap.structures.get(&dest_id) { Some(st.solar_system_id) } else { ctx.sde.stations.get(&dest_id).map(|s| s.solar_system_id) };
        if dest_sys != Some(wrap.solar_system_id) && Some(dest_id) != wrap.nearest_npc_station_id && Some(dest_id) != wrap.delivered_to_id {
            return Err(err(
                "InvalidAssetSafetyDestination",
                format!(
                    "Destination {dest_id} is not in source system {} or nearest NPC station",
                    wrap.solar_system_id
                ),
            ));
        }
        if !dest_is_station && !evaluate_character_structure_access_in_snap(snap, dest_id, char_id) {
            return Err(err("InvalidAssetSafetyDestination", format!("Character {char_id} does not have docking access to structure {dest_id}")));
        }
        let fee_rate = if !wrap.auto_delivered
            && dest_sys == Some(wrap.solar_system_id)
            && now_unix < wrap.created_unix + ASSET_SAFETY_AUTO_DELIVERY_SECS
        {
            0.005
        } else {
            ASSET_SAFETY_FEE_FRACTION
        };
        let fee = eve_db::IskCents::from_f64_isk(wrap.estimated_value_isk * fee_rate);
        let payer = if wrap.is_corp {
            let corp = snap.corporations.get_mut(&wrap.owner_id).ok_or_else(|| err("CorpNotFound", format!("Corp {} not found", wrap.owner_id)))?;
            let cur = corp.division_balance(1);
            if cur < fee { return Err(err("InsufficientFunds", format!("Delivering corp wrap {wrap_id} requires fee {fee:?}"))); }
            let new_bal = cur.checked_sub(fee).unwrap_or(cur);
            corp.set_division_balance(1, new_bal);
            if fee.0 > 0 {
                snap.next_entity_id += 1;
                let jid = snap.next_entity_id;
                let desc = format!("Asset Safety recovery fee for wrap {wrap_id} to destination {dest_id}");
                snap.corp_wallet_journals.entry((wrap.owner_id, 1)).or_default().push(eve_db::CorpWalletJournalRecord {
                    id: jid, date_unix: now_unix, ref_type: "AssetSafetyRecoveryTax".into(),
                    first_party_id: Some(wrap.owner_id), second_party_id: Some(dest_id),
                    amount: -fee.to_wire_f64(), balance: new_bal.to_wire_f64(), description: desc.clone(), reason: Some(desc.clone()),
                });
                snap.append_journal(wrap.owner_id, "AssetSafetyRecovery", eve_db::IskCents(-fee.0), new_bal, desc);
            }
            wrap.owner_id
        } else {
            let ch = snap.characters.get_mut(&char_id).ok_or_else(|| err("CharacterNotFound", format!("Character {char_id} not found")))?;
            if ch.balance < fee { return Err(err("InsufficientFunds", format!("Delivering wrap {wrap_id} requires fee {fee:?}"))); }
            let new_bal = ch.balance.checked_sub(fee).unwrap_or(ch.balance);
            ch.balance = new_bal;
            if fee.0 > 0 {
                snap.append_journal(char_id, "AssetSafetyRecoveryTax", eve_db::IskCents(-fee.0), new_bal, format!("Asset Safety recovery fee for wrap {wrap_id} to destination {dest_id}"));
            }
            char_id
        };
        snap.items.remove(&wrap_id);
        for &iid in &wrap.item_ids {
            if let Some(it) = snap.items.get_mut(&iid) { it.location_id = dest_id; it.flag = InventoryFlag::Deliveries; }
        }
        if let Some(w) = ext.asset_safety_wraps.get_mut(&wrap_id) {
            w.delivered_to_id = Some(dest_id);
            w.retrieval_fee_paid = true;
        }
        save_ext_state(snap, &ext);
        Ok((payer, wrap.is_corp, PyRep::keyval([
            ("wrapID", PyRep::Integer(wrap_id)), ("destinationID", PyRep::Integer(dest_id)),
            ("deliveredItemCount", PyRep::Integer(wrap.item_ids.len() as i64)), ("feePaidISK", PyRep::Real(fee.to_wire_f64())),
            ("autoDelivered", PyRep::Bool(wrap.auto_delivered)),
        ])))
    })?;
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnAssetSafetyDelivered { owner_id },
    );
    if is_corp {
        ctx.emit_typed_with_id_type(
            crate::router::NotificationTarget::Corporation(owner_id),
            "corpid",
            crate::router::notify_registry::OnAssetSafetyDelivered { owner_id },
        );
    }
    Ok(resp)
}

fn handle_move_eject_time_gm(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role(
            eve_machonet::service_roles::ROLE_GM_MASK,
            session.role,
            "structureAssetSafety.MoveEjectTimeGM",
            "structureAssetSafety.MoveEjectTimeGM requires GM role",
        ));
    }
    let rpc = crate::router::RpcArgs::positional(args);
    let wrap_id = rpc.req_positive_i64(0, "wrapID")?;
    let new_eject_time = rpc.req_non_negative_i64(1, "newEjectTime")?;
    {
        ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
            let mut ext = load_ext_state(snap);
            let Some(wrap) = ext.asset_safety_wraps.get_mut(&wrap_id) else {
                return Err(err("AssetSafetyWrapNotFound", format!("Asset safety wrap {wrap_id} not found")));
            };
            wrap.deliverable_after_unix = new_eject_time as u64;
            save_ext_state(snap, &ext);
            Ok(())
        })?;
    }
    Ok(PyRep::Bool(true))
}

fn handle_structure_clear_memoized(
    _ctx: &ServerContext,
    _session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    // const-ok: client-side memoized cache invalidation notifications return None
    Ok(PyRep::None)
}

fn structure_control_role_denial_reason(
    snap: &WorldStateSnapshot,
    char_id: i64,
    st: &UpwellStructureRecord,
    now_unix: u64,
) -> Option<String> {
    if st.owner_corp_id <= 0 || is_npc_corp_id_range(st.owner_corp_id) {
        return Some(format!(
            "Structure {} has no registered player owner corporation",
            st.structure_id
        ));
    }
    let Some(corp) = snap.corporations.get(&st.owner_corp_id) else {
        return Some(format!(
            "Structure {} owner corporation {} is not registered",
            st.structure_id, st.owner_corp_id
        ));
    };
    let is_member = snap.characters.get(&char_id).is_some_and(|ch| {
        ch.corporation_id == st.owner_corp_id
            && !eve_db::corp_actor::is_excluded_corp_member(corp, char_id)
    });
    if !is_member {
        return Some(format!(
            "Character {char_id} lacks membership in structure {} owner corporation {}",
            st.structure_id, st.owner_corp_id
        ));
    }
    let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(
        st.owner_corp_id,
        char_id,
        Some(st.structure_id),
        now_unix,
    );
    const CTRL_ROLES: u64 = eve_db::corp_roles::ROLE_DIRECTOR
        | eve_db::corp_roles::ROLE_STATION_MANAGER
        | eve_db::corp_roles::ROLE_STARBASE_OPERATOR
        | eve_db::corp_roles::ROLE_STARBASE_CONFIG;
    if !(corp.ceo_id == char_id || is_ceo) && (eff_roles & CTRL_ROLES) == 0 {
        return Some(format!(
            "Character {char_id} lacks structure defense/control role for structure {}",
            st.structure_id
        ));
    }
    None
}

pub(crate) fn require_structure_control_role_at(
    snap: &WorldStateSnapshot,
    char_id: i64,
    st: &UpwellStructureRecord,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if let Some(reason) = structure_control_role_denial_reason(snap, char_id, st, now_unix) {
        return Err(err("CorpRoleDenied", reason));
    }
    Ok(())
}

pub(crate) fn emit_ship_session_change(ctx: &ServerContext, session: &mut SessionState, char_id: i64, old_ship: Option<i64>, new_ship: Option<i64>) {
    let old_py = old_ship.filter(|&s| s > 0).map(PyRep::Integer).unwrap_or(PyRep::None);
    let new_ship_norm = new_ship.filter(|&s| s > 0);
    let new_py = new_ship_norm.map(PyRep::Integer).unwrap_or(PyRep::None);
    if session.ship_id != new_ship_norm {
        session.ship_id = new_ship_norm;
    }
    let sess_rep = crate::router::session_transition::build_session_state_keyval(session, char_id);
    let change_rep = PyRep::Dict(vec![(PyRep::String("shipid".into()), PyRep::Tuple(vec![old_py, new_py]))]);
    let notif = crate::router::notify_registry::OnSessionChanged {
        is_remote: false,
        session: sess_rep,
        change: change_rep,
    };
    crate::router::notify_registry::push_typed_session_notification(session, notif.clone());
    ctx.emit_typed(crate::router::NotificationTarget::Character(char_id), notif);
}

fn handle_set_structure_description(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).ok_or_else(|| err("MissingStructureId", "SetStructureDescription requires structureID"))?;
    let desc = args.get(1).and_then(|a| a.as_str()).unwrap_or("").to_string();
    let st = ctx.db.try_with_mut_snapshot(|snap| {
        let st = require_structure_corp_manager(snap, session, char_id, structure_id)?;
        let mut ext = load_ext_state(snap);
        ext.descriptions.insert(structure_id, desc);
        save_ext_state(snap, &ext);
        Ok(st)
    })?;
    ctx.emit_typed(
        crate::router::NotificationTarget::Corporation(st.owner_corp_id),
        crate::router::notify_registry::OnProfileSettingsChange {
            profile_ids: vec![structure_id],
        },
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::Corporation(st.owner_corp_id),
        crate::router::notify_registry::OnOwnerGroupsUpdated {
            changed_groups: PyRep::Dict(vec![(PyRep::Integer(st.owner_corp_id), PyRep::Integer(structure_id))]),
        },
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::SolarSystem(st.solar_system_id),
        crate::router::notify_registry::OnDockingAccessChangedForCurrentSolarSystem {},
    );
    Ok(PyRep::None)
}

fn handle_get_structure_description(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let _ = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).ok_or_else(|| err("MissingStructureId", "GetStructureDescription requires structureID"))?;
    ctx.db.with_snapshot(|snap| {
        if !snap.structures.get(&structure_id).is_some_and(|s| !s.is_destroyed()) {
            return Err(err("StructureNotFound", format!("Structure {structure_id} does not exist")));
        }
        Ok(load_ext_state(snap).descriptions.get(&structure_id).cloned().map(PyRep::String).unwrap_or(PyRep::None))
    })
}

fn handle_structure_get_guests(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let explicit_structure_id = crate::router::RpcArgs::positional(args).opt_i64(0, "")?;
    let Some(structure_id) = explicit_structure_id.or(session.structure_id) else {
        return Ok(PyRep::Dict(Vec::new()));
    };
    if structure_id <= 0 {
        return Err(structure_not_found_err(structure_id));
    }
    let is_gm = session.has_gm_role();
    let now_unix = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        let Some(st) = snap.structures.get(&structure_id) else {
            return Err(structure_not_found_err(structure_id));
        };
        let is_docked = snap
            .characters
            .get(&char_id)
            .is_some_and(|c| c.structure_id == Some(structure_id));
        let is_corp_manager = has_db_structure_corp_role(
            ctx,
            snap,
            char_id,
            st,
            eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER,
            now_unix,
        );
        if !is_gm && !is_docked && !is_corp_manager {
            return Err(BridgeRpcError::with_client_error(
                "StructureOwnershipViolation",
                format!(
                    "Character {char_id} is not docked in or authorized to view guests of structure {structure_id}"
                ),
                eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
            ));
        }
        if st.is_destroyed() {
            return Err(structure_destroyed_err(structure_id));
        }
        let mut guests: Vec<(i64, i64, Option<i64>, Option<i64>)> = snap
            .characters
            .values()
            .filter(|c| c.structure_id == Some(structure_id))
            .map(|c| {
                (
                    c.character_id,
                    c.corporation_id,
                    c.alliance_id,
                    c.war_faction_id,
                )
            })
            .collect();
        guests.sort_by_key(|g| g.0);
        Ok(PyRep::Dict(
            guests
                .into_iter()
                .map(|(cid, corp_id, ally_id, war_faction_id)| {
                    (
                        PyRep::Integer(cid),
                        PyRep::Tuple(vec![
                            PyRep::Integer(corp_id),
                            ally_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                            war_faction_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                        ]),
                    )
                })
                .collect(),
        ))
    })
}

fn hangar_view_timer_fields(
    st: &UpwellStructureRecord,
    ext: &StructureExtendedState,
    now_unix: u64,
) -> (PyRep, bool, bool, PyRep) {
    use super::structure_lifecycle as life;

    if let Some(repair_until) = ext
        .lifecycle
        .get(&st.structure_id)
        .and_then(|l| l.repair_until_unix)
        .filter(|&u| u > now_unix)
    {
        let total_secs = if st.state == life::STATE_HULL_VULNERABLE {
            life::REPAIR_HULL_SECS
        } else {
            life::REPAIR_SHIELD_ARMOR_SECS
        };
        let remaining = repair_until.saturating_sub(now_unix);
        let progress = (1.0 - (remaining as f64 / total_secs.max(1) as f64)).clamp(0.0, 1.0);
        return (
            PyRep::Real(progress),
            true,
            false,
            PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(repair_until)),
        );
    }

    if st.reinforced_until_unix > now_unix {
        let total_secs = match st.state.as_str() {
            life::STATE_ANCHOR_VULNERABLE => life::ANCHOR_VULNERABLE_SECS,
            life::STATE_ANCHORING => ext
                .lifecycle
                .get(&st.structure_id)
                .and_then(|l| l.anchoring_duration_secs)
                .unwrap_or(life::ANCHORING_SECS),
            life::STATE_ONLINING => life::ONLINING_SECS,
            _ => ext
                .lifecycle
                .get(&st.structure_id)
                .and_then(|l| l.armor_reinforce_secs_applied)
                .unwrap_or(86_400),
        };
        let remaining = st.reinforced_until_unix.saturating_sub(now_unix);
        let progress = (1.0 - (remaining as f64 / total_secs.max(1) as f64)).clamp(0.0, 1.0);
        return (
            PyRep::Real(progress),
            true,
            false,
            PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(st.reinforced_until_unix)),
        );
    }

    (PyRep::None, false, false, PyRep::None)
}

/// Builds the V24 `hangarViewState` KeyVal expected by `modularHangarBehaviours.UpdateStructureState`.
///
/// Always includes `upkeepState`, `operatingState`, `damageState`, `timerProgress`,
/// `timerIsProgressing` (bool), `timerIsPaused` (bool), and `timerEndAt` alongside the
/// identity fields so client hangar scene setup never fails on missing attributes or `None` booleans.
pub(crate) fn build_hangar_view_state_in_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    structure_id: i64,
    ship_id: Option<i64>,
    fallback_structure_type_id: Option<u32>,
) -> PyRep {
    use super::structure_lifecycle as life;

    let now_unix = ctx.now_unix();
    let ship_type = ship_id
        .and_then(|sid| snap.items.get(&sid))
        .map(|i| PyRep::Integer(i64::from(i.type_id)))
        .unwrap_or(PyRep::None);

    let (
        st_type_id,
        upkeep_state,
        operating_state,
        damage_state,
        timer_progress,
        timer_is_progressing,
        timer_is_paused,
        timer_end_at,
    ) = if let Some(st) = snap.structures.get(&structure_id) {
        let ext = load_ext_state(snap);
        let power = life::power_state(ctx, snap, &ext, st, now_unix);
        let upkeep_state = life::upkeep_state_wire_code(power);
        let state_code = life::structure_state_wire_code(&st.state);
        let operating_state = if state_code == 0 { 110 } else { state_code };

        let profile = life::structure_profile(ctx, st.type_id);
        let (max_shield, max_armor, max_hull) = match profile.as_ref() {
            Some(p) => (
                life::effective_max_shield(ctx, snap, p, structure_id, power),
                p.armor_hp,
                p.hull_hp,
            ),
            None => (0.0, 0.0, 0.0),
        };
        let hp_frac = |hp: f64, max: f64| -> f64 {
            if max > 0.0 && hp.is_finite() {
                (hp / max).clamp(0.0, 1.0)
            } else {
                1.0
            }
        };
        let damage_state = PyRep::Tuple(vec![
            PyRep::Real(hp_frac(st.shield_hp, max_shield)),
            PyRep::Real(hp_frac(st.armor_hp, max_armor)),
            PyRep::Real(hp_frac(st.hull_hp, max_hull)),
        ]);
        let (timer_progress, timer_is_progressing, timer_is_paused, timer_end_at) =
            hangar_view_timer_fields(st, &ext, now_unix);
        (
            st.type_id,
            upkeep_state,
            operating_state,
            damage_state,
            timer_progress,
            timer_is_progressing,
            timer_is_paused,
            timer_end_at,
        )
    } else {
        (
            fallback_structure_type_id.unwrap_or(35_832),
            2_i64,
            110_i64,
            PyRep::Tuple(vec![PyRep::Real(1.0), PyRep::Real(1.0), PyRep::Real(1.0)]),
            PyRep::None,
            false,
            false,
            PyRep::None,
        )
    };

    PyRep::keyval([
        ("characterID", PyRep::Integer(char_id)),
        ("structureID", PyRep::Integer(structure_id)),
        ("structureTypeID", PyRep::Integer(i64::from(st_type_id))),
        ("shipID", ship_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("shipTypeID", ship_type),
        ("upkeepState", PyRep::Integer(upkeep_state)),
        ("operatingState", PyRep::Integer(operating_state)),
        ("state", PyRep::Integer(operating_state)),
        ("damageState", damage_state),
        ("timerProgress", timer_progress),
        ("timerIsProgressing", PyRep::Bool(timer_is_progressing)),
        ("timerIsPaused", PyRep::Bool(timer_is_paused)),
        ("timerEndAt", timer_end_at),
    ])
}

/// Snapshot-acquiring wrapper around [`build_hangar_view_state_in_snap`].
pub(crate) fn build_hangar_view_state(
    ctx: &ServerContext,
    char_id: i64,
    structure_id: i64,
    ship_id: Option<i64>,
    fallback_structure_type_id: Option<u32>,
) -> PyRep {
    ctx.db.with_snapshot(|snap| {
        build_hangar_view_state_in_snap(
            ctx,
            snap,
            char_id,
            structure_id,
            ship_id,
            fallback_structure_type_id,
        )
    })
}

/// Emits `OnCharacterEnteredStructure` and `OnHangarViewStateUpdated` when a pilot docks in an Upwell structure.
pub(crate) fn emit_structure_dock_notifications(
    ctx: &ServerContext,
    dock_id: i64,
    char_id: i64,
    corp_id: i64,
    ally_id: Option<i64>,
    fac_id: Option<i64>,
    fallback_st_type_id: u32,
    ship_id: i64,
) {
    ctx.emit_typed(
        crate::router::NotificationTarget::Station(dock_id),
        crate::router::notify_registry::OnCharacterEnteredStructure {
            character_id: char_id,
            corporation_id: corp_id,
            alliance_id: ally_id,
            faction_id: fac_id,
        },
    );
    let hv_state = build_hangar_view_state(
        ctx,
        char_id,
        dock_id,
        Some(ship_id),
        Some(fallback_st_type_id),
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnHangarViewStateUpdated {
            structure_id: dock_id,
            hangar_view_state: hv_state,
        },
    );
}

fn handle_get_hangar_view_state(ctx: &ServerContext, session: &mut SessionState) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = session.structure_id.ok_or_else(|| err("NotDockedInStructure", "GetMyHangarViewState requires being docked in an Upwell structure"))?;
    let ship_id = session.ship_id;
    ctx.db.with_snapshot(|snap| {
        if !snap.structures.contains_key(&structure_id) {
            return Err(err("StructureNotFound", format!("Structure {structure_id} not found")));
        }
        Ok(build_hangar_view_state_in_snap(
            ctx,
            snap,
            char_id,
            structure_id,
            ship_id,
            None,
        ))
    })
}

fn handle_get_num_clones_in_structure(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).or(session.structure_id).ok_or_else(|| err("MissingStructureId", "GetNumClonesInPilotsStructure requires structureID"))?;
    let count = ctx.db.with_snapshot(|snap| snap.jump_clones.get(&char_id).map(|clones| clones.iter().filter(|jc| jc.location_id == structure_id).count()).unwrap_or(0));
    Ok(PyRep::Integer(count as i64))
}

/// Maps SDE service module `type_id` to V24 structure service IDs (`structures/services.pyj`).
pub fn service_id_for_module_type(type_id: u32) -> Option<i64> {
    use crate::services::structure_profile_services::*;
    match type_id {
        35892 => Some(SERVICE_MARKET), // 5: Standup Market Hub I
        35894 => Some(SERVICE_JUMP_CLONE), // 10: Standup Cloning Center I
        35899 => Some(SERVICE_REPROCESSING), // 4: Standup Reprocessing Facility I
        35878 => Some(SERVICE_MANUFACTURING_BASIC), // 22: Standup Manufacturing Plant I
        35891 => Some(SERVICE_LABORATORY_RESEARCH_TIME), // 31: Standup Hyasyoda Research Lab
        35886 => Some(SERVICE_LABORATORY_INVENTION), // 34: Standup Invention Lab I
        45537 => Some(SERVICE_REACTIONS_COMPOSITE), // 41: Standup Composite Reactor I
        45538 => Some(SERVICE_REACTIONS_BIOCHEMICAL), // 42: Standup Biochemical Reactor I
        45539 => Some(SERVICE_REACTIONS_HYBRID), // 43: Standup Hybrid Reactor I
        45009 => Some(SERVICE_MOONMINING), // 14: Standup Moon Drill I
        35913 => Some(SERVICE_JUMP_BRIDGE), // 15: Standup Coaxial Regenerative Projector
        _ => None,
    }
}

/// Checks whether a structure allows market order placement (`feat:structures.service-market`).
pub fn structure_allows_market_orders(ctx: &ServerContext, snap: &WorldStateSnapshot, structure_id: i64) -> bool {
    use super::structure_lifecycle as life;
    let Some(st) = snap.structures.get(&structure_id) else { return false; };
    if !life::is_operational(&st.state) || st.state == "HullReinforced" || !st.quantum_core_installed || st.fuel_blocks == 0 { return false; }
    let Some(profile) = life::structure_profile(ctx, st.type_id) else { return false; };
    !matches!(profile.hull_class, life::HullClass::Medium | life::HullClass::Flex)
        && snap.items.items_in_location(structure_id).any(|i| i.type_id == 35_892 && (164..=171).contains(&(i.flag as u16)) && snap.module_online_states.get(&i.item_id).copied().unwrap_or(true) && i.dynamic_attributes.get(&2).copied().unwrap_or(1.0) > 0.0)
}

pub fn evaluate_character_structure_access(ctx: &ServerContext, snap: &WorldStateSnapshot, structure_id: i64, char_id: i64) -> bool {
    evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, Some(ctx.now_unix()))
}

pub fn evaluate_character_structure_access_in_snap(snap: &WorldStateSnapshot, structure_id: i64, char_id: i64) -> bool {
    evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, None)
}

pub fn evaluate_character_structure_access_in_snap_at(snap: &WorldStateSnapshot, structure_id: i64, char_id: i64, now_unix_opt: Option<u64>) -> bool {
    if snap.structure_docking_acl_denied.get(&structure_id).is_some_and(|s| s.contains(&char_id)) { return false; }
    let (char_corp, char_ally) = snap.characters.get(&char_id).map(|c| (c.corporation_id, c.alliance_id.unwrap_or(0))).unwrap_or((0, 0));
    let owner_corp = snap.structures.get(&structure_id).map(|s| s.owner_corp_id).unwrap_or(0);
    let ext = load_ext_state(snap);
    let effective_prof = now_unix_opt
        .and_then(|now| ext.pending_profile_applications.get(&structure_id).filter(|&&(_, t)| now >= t).and_then(|&(pid, _)| ext.profiles_by_id.get(&pid)))
        .or_else(|| ext.access_profiles.get(&structure_id));
    if let Some(prof) = effective_prof {
        use crate::services::structure_acl_defense_rules::{is_acl_role_allowed, is_acl_role_excluded};
        if prof.blocked_characters.contains(&char_id) || prof.blocked_corporations.contains(&char_corp) || (char_ally > 0 && prof.blocked_alliances.contains(&char_ally)) { return false; }
        for &gid in &prof.access_group_ids {
            if let Some(grp) = ext.owner_groups.get(&gid) {
                if grp.members.get(&char_id).copied().is_some_and(is_acl_role_excluded) || grp.members.get(&char_corp).copied().is_some_and(is_acl_role_excluded) || (char_ally > 0 && grp.members.get(&char_ally).copied().is_some_and(is_acl_role_excluded)) { return false; }
            }
        }
        if prof.corp_only && owner_corp != 0 && char_corp != owner_corp { return false; }
        let has_group_allows = prof.access_group_ids.iter().any(|gid| ext.owner_groups.get(gid).is_some_and(|g| g.members.values().copied().any(is_acl_role_allowed)));
        let in_group = prof.access_group_ids.iter().any(|gid| ext.owner_groups.get(gid).is_some_and(|g| g.members.get(&char_id).copied().is_some_and(is_acl_role_allowed) || g.members.get(&char_corp).copied().is_some_and(is_acl_role_allowed) || (char_ally > 0 && g.members.get(&char_ally).copied().is_some_and(is_acl_role_allowed))));
        let has_allow = !prof.allowed_characters.is_empty() || !prof.allowed_corporations.is_empty() || !prof.allowed_alliances.is_empty() || has_group_allows;
        if has_allow && char_corp != owner_corp && !prof.allowed_characters.contains(&char_id) && !prof.allowed_corporations.contains(&char_corp) && (char_ally <= 0 || !prof.allowed_alliances.contains(&char_ally)) && !in_group { return false; }
        return true;
    }
    let is_player_corp = is_player_corp_id_range(owner_corp) || snap.corporations.get(&owner_corp).is_some_and(|c| c.ceo_id != 0 || !c.members.is_empty());
    !is_player_corp || owner_corp == char_corp
}

pub(crate) fn require_corp_profile_manager(snap: &WorldStateSnapshot, session: &SessionState, char_id: i64, corp_id: i64) -> Result<(), BridgeRpcError> {
    if session.has_gm_role() { return Ok(()); }
    let char_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
    // Reject unowned (`corp_id <= 0`) profiles/groups so missing ownership never skips the corp check and falls back to `session.corp_role`.
    if corp_id <= 0 || char_corp != corp_id { return Err(err("StructureOwnershipViolation", "Caller does not belong to the owning corporation")); }
    let req = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER;
    let (is_ceo, roles) = snap.effective_corp_roles_at_db(corp_id, char_id, None, 0);
    let has_role = is_ceo || (roles & req) != 0;
    if !has_role { return Err(err("InsufficientCorpRoles", "Structure profile and ACL configuration requires Director or Station Manager role")); }
    Ok(())
}

pub(crate) fn require_structure_corp_manager(snap: &WorldStateSnapshot, session: &SessionState, char_id: i64, structure_id: i64) -> Result<UpwellStructureRecord, BridgeRpcError> {
    if session.has_gm_role() { return snap.structures.get(&structure_id).cloned().ok_or_else(|| err("StructureNotFound", format!("Structure {structure_id} not found"))); }
    let st = snap.structures.get(&structure_id).cloned().ok_or_else(|| err("StructureNotFound", format!("Structure {structure_id} not found")))?;
    let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(
        st.owner_corp_id,
        char_id,
        Some(structure_id),
        0,
    );
    if is_ceo || (eff_roles & (eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER)) != 0 {
        return require_structure_corp_member(snap, char_id, structure_id);
    }
    crate::services::structure_profile_services::require_structure_service_access_in_snap(
        None,
        snap,
        structure_id,
        char_id,
        crate::services::structure_profile_services::StructureServiceKind::CorpManagement,
        0,
    )?;
    Ok(st)
}

pub(crate) fn validate_and_classify_entity(snap: &WorldStateSnapshot, entity_id: i64) -> Result<(bool, bool, bool), BridgeRpcError> {
    let (is_ally, is_corp, is_char) = (snap.alliances.contains_key(&entity_id), snap.corporations.contains_key(&entity_id), snap.characters.contains_key(&entity_id));
    if !is_ally && !is_corp && !is_char { return Err(err("InvalidAccessEntity", format!("Entity {entity_id} is not a known character, corporation, or alliance"))); }
    Ok((is_ally, is_corp, is_char))
}

pub(crate) fn apply_entity_to_profile(prof: &mut StructureAccessProfile, eid: i64, is_ally: bool, is_corp: bool, is_blocked: bool, is_add: bool) {
    let target_set = if is_ally { if is_blocked { &mut prof.blocked_alliances } else { &mut prof.allowed_alliances } }
        else if is_corp { if is_blocked { &mut prof.blocked_corporations } else { &mut prof.allowed_corporations } }
        else if is_blocked { &mut prof.blocked_characters } else { &mut prof.allowed_characters };
    if is_add { target_set.insert(eid); } else { target_set.remove(&eid); }
}

pub(crate) fn sync_assigned_structures_for_profile(ext: &mut StructureExtendedState, profile_id: i64) -> Vec<i64> {
    let Some(prof) = ext.profiles_by_id.get(&profile_id).cloned() else { return Vec::new(); };
    let mut updated = Vec::new();
    for (&sid, &pid) in &ext.structure_profile_id {
        if pid == profile_id {
            ext.access_profiles.insert(sid, prof.clone());
            updated.push(sid);
        }
    }
    updated
}

pub(crate) fn sync_assigned_structures_for_profile_with_snap(snap: &mut WorldStateSnapshot, ext: &mut StructureExtendedState, profile_id: i64) -> Vec<i64> {
    let Some(prof) = ext.profiles_by_id.get(&profile_id).cloned() else { return Vec::new(); };
    let defense_opt = prof.defense_settings.clone();
    let updated = sync_assigned_structures_for_profile(ext, profile_id);
    if let Some(ds_tmpl) = defense_opt {
        for &sid in &updated {
            let existing = crate::services::structure_acl_defense_rules::load_defense_settings(snap, sid);
            let mut ds = ds_tmpl.clone();
            ds.structure_id = sid;
            if ds.known_attackers.is_empty() {
                ds.known_attackers = existing.known_attackers;
                ds.known_attacker_timestamps = existing.known_attacker_timestamps;
            }
            crate::services::structure_acl_defense_rules::save_defense_settings(snap, &ds);
        }
    }
    updated
}

pub fn configure_structure_access_profile(
    ctx: &ServerContext, session: &SessionState, structure_id: i64, corp_only: Option<bool>,
    service_tax_rates: &[(i64, f64)], general_settings: &[(i64, bool)], blocked_entities: &[i64], allowed_entities: &[i64],
) -> Result<(), BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let released = ctx.db.try_with_mut_snapshot(|snap| {
        let _ = require_structure_corp_manager(snap, session, char_id, structure_id)?;
        let mut parsed_taxes = Vec::with_capacity(service_tax_rates.len());
        for &(sid, tax) in service_tax_rates {
            if !tax.is_finite() || !(0.0..=1.0).contains(&tax) {
                return Err(err("InvalidStructureTaxRate", "Structure service tax rate must be a finite number in 0.0..=1.0"));
            }
            parsed_taxes.push((sid, (tax * 10_000.0).round() as i64));
        }
        let classified_blocked: Vec<_> = blocked_entities.iter().map(|&eid| Ok((eid, validate_and_classify_entity(snap, eid)?))).collect::<Result<_, BridgeRpcError>>()?;
        let classified_allowed: Vec<_> = allowed_entities.iter().map(|&eid| Ok((eid, validate_and_classify_entity(snap, eid)?))).collect::<Result<_, BridgeRpcError>>()?;
        let mut ext = load_ext_state(snap);
        let prof = ext.access_profiles.entry(structure_id).or_default();
        if let Some(co) = corp_only { prof.corp_only = co; }
        for (sid, bps) in parsed_taxes { prof.service_settings.insert(sid, bps); }
        for &(gid, val) in general_settings { prof.general_settings.insert(gid, val); }
        prof.blocked_alliances.clear(); prof.blocked_corporations.clear(); prof.blocked_characters.clear();
        for (eid, (is_ally, is_corp, _)) in classified_blocked { apply_entity_to_profile(prof, eid, is_ally, is_corp, true, true); }
        prof.allowed_alliances.clear(); prof.allowed_corporations.clear(); prof.allowed_characters.clear();
        for (eid, (is_ally, is_corp, _)) in classified_allowed { apply_entity_to_profile(prof, eid, is_ally, is_corp, false, true); }
        save_ext_state(snap, &ext);
        let released = crate::services::structure_control_ops::release_unauthorized_structure_controllers_in_snap(snap);
        Ok(released)
    })?;
    crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
    Ok(())
}

pub fn modify_structure_access_node(
    ctx: &ServerContext, session: &SessionState, structure_id: i64, entity_id: i64, is_blocked: bool, is_add: bool,
) -> Result<(), BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let released = ctx.db.try_with_mut_snapshot(|snap| {
        let _ = require_structure_corp_manager(snap, session, char_id, structure_id)?;
        let (is_ally, is_corp, _) = validate_and_classify_entity(snap, entity_id)?;
        let mut ext = load_ext_state(snap);
        let prof = ext.access_profiles.entry(structure_id).or_default();
        apply_entity_to_profile(prof, entity_id, is_ally, is_corp, is_blocked, is_add);
        save_ext_state(snap, &ext);
        Ok(crate::services::structure_control_ops::release_unauthorized_structure_controllers_in_snap(snap))
    })?;
    crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
    Ok(())
}

pub(crate) fn is_structure_service_online(ctx: &ServerContext, snap: &WorldStateSnapshot, structure_id: i64, service_id: i64) -> bool {
    use super::structure_lifecycle as life;
    let online = life::online_service_type_ids(ctx, snap, structure_id);
    online.iter().any(|&tid| i64::from(tid) == service_id || service_id_for_module_type(tid) == Some(service_id))
}

pub fn sync_pending_profiles_in_ctx(ctx: &ServerContext) {
    let now_unix = ctx.now_unix();
    let has_due = ctx.db.with_snapshot(|snap| {
        load_ext_state(snap)
            .pending_profile_applications
            .values()
            .any(|&(_, t)| now_unix >= t)
    });
    if !has_due {
        return;
    }
    let released = ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        if ext.pending_profile_applications.values().any(|&(_, t)| now_unix >= t) {
            apply_pending_profile_applications_with_snap(snap, &mut ext, now_unix)
        } else {
            Vec::new()
        }
    });
    if !released.is_empty() {
        crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
    }
}

/// Credits a structure-service tax or fee to the owning corporation's division 1 (`1000` master wallet)
/// and records both the general ledger entry (`wallet_journal` + `wallet_journal_meta`) and the
/// corporate division-1 wallet journal (`corp_wallet_journals[(owner_corp_id, 1)]`).
pub fn credit_structure_owner_corp_div1(
    snap: &mut WorldStateSnapshot,
    owner_corp_id: i64,
    fee: eve_db::IskCents,
    ref_type_id: i32,
    entry_type: &str,
    first_party_id: i64,
    desc: String,
    now_unix: u64,
) {
    if fee.0 <= 0 {
        return;
    }
    if let Some(corp) = snap.corporations.get_mut(&owner_corp_id) {
        let new_bal = corp.credit_division(1, fee);
        snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
            owner_id: owner_corp_id,
            entry_type,
            amount: fee,
            balance_after: new_bal,
            reason: desc,
            meta: eve_db::ledger::JournalMeta::new(ref_type_id, first_party_id, owner_corp_id, now_unix),
        });
    }
}

pub(crate) fn transfer_structure_corp_ownership_in_snap(
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
    caller_corp: i64,
    target_corp_id: i64,
    sys_id: u32,
) -> Result<Vec<(i64, i64, u32, i64)>, BridgeRpcError> {
    let st = snap.structures.get(&structure_id).cloned().ok_or_else(|| {
        err("ItemNotFound", format!("Structure {structure_id} not found"))
    })?;
    if st.owner_corp_id != caller_corp {
        return Err(err(
            "CrpAccessDenied",
            "Structure is not owned by caller's corporation",
        ));
    }
    if st.solar_system_id != sys_id {
        return Err(err(
            "ItemNotInSpace",
            "Structure must be in caller's solar system",
        ));
    }
    let mut ext = load_ext_state(snap);
    if st.parsed_state().blocks_corp_transfer()
        || ext.unanchoring_until_unix.contains_key(&structure_id)
    {
        return Err(err(
            "StructureTransferForbidden",
            format!(
                "Cannot transfer structure {structure_id} while in state '{}'",
                st.state
            ),
        ));
    }
    if st.type_id == 32_458 {
        let caller_ally = snap.corporations.get(&caller_corp).and_then(|c| c.alliance_id);
        let target_ally = snap
            .corporations
            .get(&target_corp_id)
            .and_then(|c| c.alliance_id);
        if caller_ally.is_none() || caller_ally != target_ally {
            return Err(err(
                "SovHubAllianceMismatch",
                "Sovereignty Hub can only be transferred within the same alliance",
            ));
        }
    }
    if let Some(st_mut) = snap.structures.get_mut(&structure_id) {
        st_mut.owner_corp_id = target_corp_id;
    }
    let mod_ids: Vec<i64> = snap
        .items
        .items_in_location(structure_id)
        .filter(|it| (11..=34).contains(&(it.flag as u16)))
        .map(|it| it.item_id)
        .collect();
    let mut ids_to_transfer: Vec<i64> = snap
        .items
        .items_in_location(structure_id)
        .filter(|it| it.owner_id == caller_corp && is_structure_bay_or_slot_flag(it.flag))
        .map(|it| it.item_id)
        .collect();
    for &mod_id in &mod_ids {
        ids_to_transfer.extend(
            snap.items
                .items_in_location(mod_id)
                .filter(|it| it.owner_id == caller_corp)
                .map(|it| it.item_id),
        );
    }
    ids_to_transfer.sort_unstable();
    ids_to_transfer.dedup();
    for item_id in ids_to_transfer {
        if let Some(it) = snap.get_any_item_mut(item_id) {
            it.owner_id = target_corp_id;
            it.version = it.version.saturating_add(1);
        }
    }
    ext.pending_profile_applications.remove(&structure_id);
    snap.structure_docking_acl_denied.remove(&structure_id);
    snap.sov_runtime.fuel_access_groups.remove(&structure_id);
    let target_pid = ext
        .default_profile_by_corp
        .get(&target_corp_id)
        .copied()
        .or_else(|| {
            ext.profiles_by_id
                .values()
                .find(|p| p.owner_corp_id == target_corp_id && p.is_default)
                .map(|p| p.profile_id)
        })
        .or_else(|| {
            ext.profiles_by_id
                .values()
                .find(|p| p.owner_corp_id == target_corp_id)
                .map(|p| p.profile_id)
        });
    if let Some((pid, prof)) =
        target_pid.and_then(|pid| ext.profiles_by_id.get(&pid).cloned().map(|p| (pid, p)))
    {
        ext.structure_profile_id.insert(structure_id, pid);
        ext.access_profiles.insert(structure_id, prof);
    } else {
        ext.structure_profile_id.remove(&structure_id);
        ext.access_profiles.insert(
            structure_id,
            StructureAccessProfile {
                profile_id: 0,
                owner_corp_id: target_corp_id,
                corp_only: true,
                ..Default::default()
            },
        );
    }
    save_ext_state(snap, &ext);
    Ok(
        crate::services::structure_control_ops::release_unauthorized_structure_controllers_in_snap(
            snap,
        ),
    )
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move {
        // Preserve station_structure::handle's lazy Upwell lifecycle sync pre-hook for lifecycle mutators.
        if service.starts_with("structure") {
            crate::services::station_structure::structure_lifecycle::sync_all_structures(ctx);
        }
        handle(ctx, session, service, method, args, kwargs).await
    })
}

/// Pure dispatch for asset-safety getters and pre-auth delivery checks: never triggers
/// `sync_all_structures` or auto-delivery writes ahead of authentication/ownership validation.
fn dispatch_asset_safety_no_prehook<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move { handle(ctx, session, service, method, args, kwargs).await })
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("structureDeployment", "Unanchor", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDeployment", "CancelUnanchor", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDeployment", "RenameStructure", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureVulnerability", "UpdateReinforceTimesFromClient", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureAssetSafety", "MovePersonalAssetsToSafety", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureAssetSafety", "MoveCorpAssetsToSafety", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureAssetSafety", "GetItemsInSafetyForCharacter", RpcDispatchHandler::Async(dispatch_asset_safety_no_prehook)),
    rpc_entry("structureAssetSafety", "GetItemsInSafetyForCorp", RpcDispatchHandler::Async(dispatch_asset_safety_no_prehook)),
    rpc_entry("structureAssetSafety", "GetWrapNames", RpcDispatchHandler::Async(dispatch_asset_safety_no_prehook)),
    rpc_entry("structureAssetSafety", "GetStructuresICanDeliverTo", RpcDispatchHandler::Async(dispatch_asset_safety_no_prehook)),
    rpc_entry("structureAssetSafety", "MoveSafetyWrapToStructure", RpcDispatchHandler::Async(dispatch_asset_safety_no_prehook)),
    rpc_entry("structureAssetSafety", "MoveEjectTimeGM", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureControl", "TakeControl", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureControl", "ReleaseControl", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureControl", "GetStructurePilot", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureControl", "BoardStructure", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureControl", "EjectFromStructure", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureSettings", "CharacterHasService", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureSettings", "CharacterCheckService", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureSettings", "CharacterGetService", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureSettings", "CharacterHasSetting", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureSettings", "CharacterGetServices", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureSettings", "clear_memoized", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "clear_memoized", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "SetStructureDescription", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "GetStructureDescription", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "GetStructures", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "GetCorporationStructures", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "GetStructureInfo", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDeliveries", "Deliver", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureCargoDelivery", "DropOffItems", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureCargo", "CargoDropoff", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureGuests", "GetGuests", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureHangarViewMgr", "GetMyHangarViewState", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("jumpCloneSvc", "GetNumClonesInPilotsStructure", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureJumpBridgeMgr", "CmdJumpThroughStructureStargate", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureJumpBridgeMgr", "GetLinkedStructure", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureJumpBridgeMgr", "GetJbStructureDestination", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "GetJumpBridgesWithMyAccess", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("structureDirectory", "GetNearbyJumpBridges", RpcDispatchHandler::Async(dispatch_rpc)),
];

/// Returns `true` if `flag` belongs to a fitted structure slot or bay transferred with structure ownership.
fn is_structure_bay_or_slot_flag(flag: eve_db::InventoryFlag) -> bool {
    matches!(
        flag,
        eve_db::InventoryFlag::LoSlot0
            | eve_db::InventoryFlag::LoSlot1
            | eve_db::InventoryFlag::LoSlot2
            | eve_db::InventoryFlag::LoSlot3
            | eve_db::InventoryFlag::LoSlot4
            | eve_db::InventoryFlag::LoSlot5
            | eve_db::InventoryFlag::LoSlot6
            | eve_db::InventoryFlag::LoSlot7
            | eve_db::InventoryFlag::MedSlot0
            | eve_db::InventoryFlag::MedSlot1
            | eve_db::InventoryFlag::MedSlot2
            | eve_db::InventoryFlag::MedSlot3
            | eve_db::InventoryFlag::MedSlot4
            | eve_db::InventoryFlag::MedSlot5
            | eve_db::InventoryFlag::MedSlot6
            | eve_db::InventoryFlag::MedSlot7
            | eve_db::InventoryFlag::HiSlot0
            | eve_db::InventoryFlag::HiSlot1
            | eve_db::InventoryFlag::HiSlot2
            | eve_db::InventoryFlag::HiSlot3
            | eve_db::InventoryFlag::HiSlot4
            | eve_db::InventoryFlag::HiSlot5
            | eve_db::InventoryFlag::HiSlot6
            | eve_db::InventoryFlag::HiSlot7
            | eve_db::InventoryFlag::RigSlot0
            | eve_db::InventoryFlag::RigSlot1
            | eve_db::InventoryFlag::RigSlot2
            | eve_db::InventoryFlag::ServiceSlot0
            | eve_db::InventoryFlag::ServiceSlot1
            | eve_db::InventoryFlag::ServiceSlot2
            | eve_db::InventoryFlag::ServiceSlot3
            | eve_db::InventoryFlag::ServiceSlot4
            | eve_db::InventoryFlag::ServiceSlot5
            | eve_db::InventoryFlag::ServiceSlot6
            | eve_db::InventoryFlag::ServiceSlot7
            | eve_db::InventoryFlag::FighterBay
            | eve_db::InventoryFlag::StructureFuel
            | eve_db::InventoryFlag::SpecializedFuelBay
            | eve_db::InventoryFlag::SpecializedAmmoHold
            | eve_db::InventoryFlag::StructureDeedBay
    ) || (159..=163).contains(&(flag as u16))
}

#[cfg(test)]
#[path = "structure_upwell_ops_tests.rs"]
mod structure_upwell_ops_tests;
#[cfg(test)]
#[path = "structure_upwell_ops_edges2_tests.rs"]
mod structure_upwell_ops_edges2_tests;
