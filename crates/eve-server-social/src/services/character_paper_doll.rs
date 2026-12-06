//! `character_paper_doll` — Character customization (`paperDollServer`), portrait parameters,
//! and wardrobe apparel equip/unequip handlers extracted from `character_clones_implants.rs` (`ECO-71`).

#![forbid(unsafe_code)]

use super::parse_id_list;
use crate::router::ServerContext;
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, DBRowDescriptor, DbColumnType, PyRep};
use eve_sde::classification::cat_ids;
use std::collections::HashMap;

/// Builds the V24.01 `paperDollServer.GetMyPaperDollData` / `GetPaperDollData` /
/// `GetPaperDollDataBatch` KeyVal (`#1014`, `#1684`).
///
/// `corpse.GetCorpseColor` (`GetSkinTypeOrToneColorVariation`),
/// `Character.AddCharacterToScene -> ApplyDBRowToDoll`, and recustomization in
/// `characterCreationContainer*.pyj` (`GetMyPaperDollData -> ApplyDBRowToDoll`)
/// all require `.modifiers`, `.colors`, `.sculpts`, and `.appearance` (including
/// `.appearance.hairDarkness`) attributes on the returned row.
pub(crate) fn paperdoll_data_keyval(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    target_cid: i64,
) -> Option<PyRep> {
    let c = snap.characters.get(&target_cid)?;
    let (doll_dna, portrait_info) = snap
        .character_doll_info
        .get(&target_cid)
        .cloned()
        .unwrap_or_else(|| {
            (
                format!("bloodline:{}", c.bloodline_id),
                format!("portrait:bloodline:{}", c.bloodline_id),
            )
        });
    let mut worn_apparel: Vec<u32> = snap
        .items
        .items_owned_by(target_cid)
        .filter(|i| {
            matches!(i.flag, InventoryFlag::Wardrobe | InventoryFlag::Pilot)
                && ctx
                    .sde
                    .types
                    .get(&i.type_id)
                    .is_some_and(|t| t.category_id == cat_ids::APPAREL)
        })
        .map(|i| i.type_id)
        .collect();
    worn_apparel.sort_unstable();
    let gender_label = if c.gender == 0 { "female" } else { "male" };
    Some(PyRep::keyval([
        ("characterID", PyRep::Integer(target_cid)),
        ("dollDNA", PyRep::String(doll_dna.clone())),
        ("dollInfo", PyRep::String(doll_dna.clone())),
        ("paperdollState", PyRep::String(doll_dna)),
        ("portraitInfo", PyRep::String(portrait_info)),
        ("gender", PyRep::Integer(c.gender as i64)),
        ("genderLabel", PyRep::String(gender_label.into())),
        ("bloodlineID", PyRep::Integer(c.bloodline_id as i64)),
        (
            "wornApparel",
            PyRep::List(
                worn_apparel
                    .into_iter()
                    .map(|t| PyRep::Integer(i64::from(t)))
                    .collect(),
            ),
        ),
        (
            "appearance",
            PyRep::keyval([
                ("hairDarkness", PyRep::Real(0.0)),
                ("lastUpdate", PyRep::Integer(0)),
            ]),
        ),
        ("sculpts", PyRep::List(Vec::new())),
        ("colors", PyRep::List(Vec::new())),
        ("modifiers", PyRep::List(Vec::new())),
    ]))
}

/// Builds the V24 `blue.DBRow` returned inside `GetPaperDollPortraitDataFor`'s `(rows, None)`
/// 2-tuple, matching `paperdoll/common/npc.pyj` (`portrait_params`) and gender defaults
/// (`PortraitDataMale` / `PortraitDataFemale`), overridden by parsed `k=v&...` portrait metadata.
fn portrait_dbrow(gender: u32, portrait: &str) -> PyRep {
    let mut kv: HashMap<String, &str> = HashMap::new();
    for pair in portrait.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let k_clean = k.trim().to_ascii_lowercase();
            let v_clean = v.trim();
            if !k_clean.is_empty() && !v_clean.is_empty() {
                kv.insert(k_clean, v_clean);
            }
        }
    }
    let get_i32 = |key: &str, alias: Option<&str>, default: i32, min_val: i32| -> PyRep {
        let val = kv
            .get(&key.to_ascii_lowercase())
            .or_else(|| alias.and_then(|a| kv.get(&a.to_ascii_lowercase())))
            .and_then(|s| s.parse::<i64>().ok())
            .and_then(|v| i32::try_from(v).ok())
            .filter(|&v| v >= min_val)
            .unwrap_or(default);
        PyRep::Integer(i64::from(val))
    };
    let get_f64 = |key: &str, default: f64| -> PyRep {
        let val = kv
            .get(&key.to_ascii_lowercase())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(default);
        PyRep::Real(val)
    };
    let is_female = gender == 0;
    let desc = DBRowDescriptor::new([
        ("backgroundID", DbColumnType::I4),
        ("lightID", DbColumnType::I4),
        ("lightColorID", DbColumnType::I4),
        ("lightIntensity", DbColumnType::R8),
        ("portraitPoseNumber", DbColumnType::I4),
        ("cameraX", DbColumnType::R8),
        ("cameraY", DbColumnType::R8),
        ("cameraZ", DbColumnType::R8),
        ("cameraPoiX", DbColumnType::R8),
        ("cameraPoiY", DbColumnType::R8),
        ("cameraPoiZ", DbColumnType::R8),
        ("cameraFieldOfView", DbColumnType::R8),
        ("headLookTargetX", DbColumnType::R8),
        ("headLookTargetY", DbColumnType::R8),
        ("headLookTargetZ", DbColumnType::R8),
        ("headTilt", DbColumnType::R8),
        ("orientChar", DbColumnType::R8),
        ("browLeftCurl", DbColumnType::R8),
        ("browLeftTighten", DbColumnType::R8),
        ("browLeftUpDown", DbColumnType::R8),
        ("browRightCurl", DbColumnType::R8),
        ("browRightTighten", DbColumnType::R8),
        ("browRightUpDown", DbColumnType::R8),
        ("eyeClose", DbColumnType::R8),
        ("eyesLookVertical", DbColumnType::R8),
        ("eyesLookHorizontal", DbColumnType::R8),
        ("squintLeft", DbColumnType::R8),
        ("squintRight", DbColumnType::R8),
        ("jawSideways", DbColumnType::R8),
        ("jawUp", DbColumnType::R8),
        ("puckerLips", DbColumnType::R8),
        ("frownLeft", DbColumnType::R8),
        ("frownRight", DbColumnType::R8),
        ("smileLeft", DbColumnType::R8),
        ("smileRight", DbColumnType::R8),
    ]);
    desc.build_dbrow(vec![
        get_i32("backgroundID", Some("background"), 1, 1),
        get_i32("lightID", None, 10_866, 1),
        get_i32("lightColorID", None, 10_866, 1),
        get_f64("lightIntensity", 0.5),
        get_i32("portraitPoseNumber", Some("pose"), 0, 0),
        get_f64("cameraX", if is_female { 0.006534777 } else { 0.09127 }),
        get_f64("cameraY", if is_female { 1.614088 } else { 1.53818 }),
        get_f64("cameraZ", if is_female { 1.299908 } else { 1.36897 }),
        get_f64("cameraPoiX", if is_female { -0.0075 } else { 0.001 }),
        get_f64("cameraPoiY", if is_female { 1.607588 } else { 1.693813 }),
        get_f64("cameraPoiZ", if is_female { 0.0 } else { 0.08148827 }),
        get_f64("cameraFieldOfView", 0.3),
        get_f64("headLookTargetX", 0.0),
        get_f64("headLookTargetY", 1.5),
        get_f64("headLookTargetZ", 1.0),
        get_f64("headTilt", 0.0),
        get_f64("orientChar", 0.0),
        get_f64("browLeftCurl", if is_female { 0.251 } else { 0.5 }),
        get_f64("browLeftTighten", if is_female { 0.2300002 } else { 0.0 }),
        get_f64("browLeftUpDown", 0.5),
        get_f64("browRightCurl", 0.5),
        get_f64("browRightTighten", 0.0),
        get_f64("browRightUpDown", 0.5),
        get_f64("eyeClose", 0.0),
        get_f64("eyesLookVertical", 0.5),
        get_f64("eyesLookHorizontal", 0.5),
        get_f64("squintLeft", 0.0),
        get_f64("squintRight", 0.0),
        get_f64("jawSideways", 0.5),
        get_f64("jawUp", 0.5),
        get_f64("puckerLips", 0.0),
        get_f64("frownLeft", 0.0),
        get_f64("frownRight", 0.0),
        get_f64("smileLeft", if is_female { 0.5600001 } else { 0.0 }),
        get_f64("smileRight", if is_female { 0.245 } else { 0.0 }),
    ])
}

/// Handles `paperDollServer` RPCs (`GetMyPaperDollData`, `GetPaperDollData`,
/// `GetPaperDollDataBatch`, `GetPaperDollPortraitDataFor`, `UpdateExistingCharacterFull`,
/// `UpdateExistingCharacterLimited`).
pub(crate) fn handle_paperdoll(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("paperDollServer", "GetMyPaperDollData") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(details) = ctx
                .db
                .with_snapshot(|snap| paperdoll_data_keyval(ctx, snap, char_id))
            else {
                return Some(Err(BridgeRpcError::new(
                    "CharacterNotFound",
                    format!("Character {char_id} not found"),
                )));
            };
            Some(Ok(details))
        }

        ("paperDollServer", "GetPaperDollData") => {
            let _ = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let Some(target_cid) = args
                .split_first()
                .and_then(|(first, _)| first.as_i64())
                .or(session.character_id)
            else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidArgument",
                    "GetPaperDollData requires characterID",
                )));
            };
            let Some(details) = ctx
                .db
                .with_snapshot(|snap| paperdoll_data_keyval(ctx, snap, target_cid))
            else {
                return Some(Err(BridgeRpcError::new(
                    "CharacterNotFound",
                    format!("Character {target_cid} not found"),
                )));
            };
            Some(Ok(details))
        }

        ("paperDollServer", "GetPaperDollDataBatch") => {
            let _ = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let mut char_ids = parse_id_list(args.split_first().map(|(first, _)| first));
            if char_ids.is_empty() {
                if let Some(cid) = session.character_id {
                    char_ids.push(cid);
                }
            }
            let entries = ctx.db.with_snapshot(|snap| {
                let mut out = Vec::new();
                for cid in char_ids {
                    if let Some(details) = paperdoll_data_keyval(ctx, snap, cid) {
                        out.push((PyRep::Integer(cid), details));
                    }
                }
                out
            });
            Some(Ok(PyRep::Dict(entries)))
        }

        ("paperDollServer", "GetPaperDollPortraitDataFor") => {
            let _ = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let Some(target_cid) = args
                .split_first()
                .and_then(|(first, _)| first.as_i64())
                .or(session.character_id)
            else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidArgument",
                    "GetPaperDollPortraitDataFor requires characterID",
                )));
            };
            let res = ctx.db.with_snapshot(|snap| {
                snap.characters.get(&target_cid).map(|c| {
                    let portrait = snap
                        .character_doll_info
                        .get(&target_cid)
                        .map(|(_, p)| p.clone())
                        .filter(|p| !p.trim().is_empty());
                    (c.gender, portrait)
                })
            });
            let Some((gender, portrait_opt)) = res else {
                return Some(Err(BridgeRpcError::new(
                    "CharacterNotFound",
                    format!("Character {target_cid} not found"),
                )));
            };
            let rows = portrait_opt
                .map(|portrait| vec![portrait_dbrow(gender, &portrait)])
                .unwrap_or_default();
            Some(Ok(PyRep::Tuple(vec![PyRep::List(rows), PyRep::None])))
        }

        ("paperDollServer", "UpdateExistingCharacterFull")
        | ("paperDollServer", "UpdateExistingCharacterLimited") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (doll_arg, portrait_arg) = match args {
                [first, rest @ ..] => match first.as_i64() {
                    Some(tid) if tid != char_id => {
                        return Some(Err(BridgeRpcError::new(
                            "CharacterOwnershipMismatch",
                            format!("Cannot update paperdoll for character {tid} from session {char_id}"),
                        )));
                    }
                    Some(_) => (rest.first(), rest.split_first().and_then(|(_, r)| r.first())),
                    None => (Some(first), rest.first()),
                },
                [] => (None, None),
            };
            let Some(doll_rep) = doll_arg else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidDollInfo",
                    "UpdateExistingCharacter requires structured dollInfo argument",
                )));
            };
            if !super::is_valid_doll_or_portrait_payload(doll_rep) {
                return Some(Err(BridgeRpcError::new(
                    "InvalidDollInfo",
                    "dollInfo must be a non-empty structured KeyVal or Dict",
                )));
            }
            if let Some(p_rep) = portrait_arg {
                if !matches!(p_rep, PyRep::None) && !super::is_valid_doll_or_portrait_payload(p_rep)
                {
                    return Some(Err(BridgeRpcError::new(
                        "InvalidDollInfo",
                        "portraitInfo must be a non-empty structured KeyVal or Dict",
                    )));
                }
            }
            let new_doll_str = super::serialize_doll_pyrep(doll_rep);
            let new_portrait_opt = portrait_arg
                .filter(|p| !matches!(p, PyRep::None))
                .map(super::serialize_portrait_pyrep);
            let apparel_arg = match doll_rep {
                PyRep::KeyVal(kv) => kv.get("apparel"),
                PyRep::Dict(entries) => entries
                    .iter()
                    .find(|(k, _)| k.as_str() == Some("apparel"))
                    .map(|(_, v)| v),
                _ => None,
            };
            let apparel_list_opt: Option<Vec<i64>> = apparel_arg.and_then(|a| match a {
                PyRep::List(items) | PyRep::Tuple(items) => {
                    Some(items.iter().filter_map(|x| x.as_i64()).collect())
                }
                _ => None,
            });

            let res = ctx.db.try_with_mut_snapshot(|snap| {
                if !snap.characters.contains_key(&char_id) {
                    return Err(BridgeRpcError::new(
                        "CharacterNotFound",
                        format!("Character {char_id} not found"),
                    ));
                }
                if method == "UpdateExistingCharacterFull" {
                    let mut store = crate::services::account_services::load_store(snap);
                    let uid = session.user_id.unwrap_or(0);
                    let uid_key = uid.to_string();
                    let account_tokens = snap
                        .cluster_and_runtime
                        .account_resculpt_tokens
                        .get(&uid_key)
                        .copied()
                        .unwrap_or(0);
                    let is_pending = store.resculpt_pending.contains(&char_id)
                        || snap.cluster_and_runtime.resculpt_pending.contains(&char_id)
                        || account_tokens > 0
                        || session.has_gm_role();
                    if !is_pending {
                        return Err(BridgeRpcError::new("UserError", "NoResculptAvailable"));
                    }
                    store.resculpt_pending.remove(&char_id);
                    if let Ok(j) = serde_json::to_string(&store) {
                        snap.item_custom_names.insert(
                            crate::services::account_services::ACCOUNT_SERVICES_STORE_KEY,
                            j,
                        );
                    }
                    snap.cluster_and_runtime.resculpt_pending.remove(&char_id);
                    if account_tokens > 0 {
                        snap.cluster_and_runtime
                            .account_resculpt_tokens
                            .insert(uid_key, account_tokens - 1);
                    }
                }
                let mut worn_types = Vec::new();
                if let Some(ref req_apparel) = apparel_list_opt {
                    let docked_loc = session.station_id.or(session.structure_id).ok_or_else(|| {
                        BridgeRpcError::new(
                            "NotDocked",
                            "Must be docked at a station or structure to equip or unequip apparel",
                        )
                    })?;
                    let mut equipped_item_ids: Vec<i64> = Vec::with_capacity(req_apparel.len());
                    let mut seen_requests: std::collections::HashSet<i64> =
                        std::collections::HashSet::with_capacity(req_apparel.len());
                    let mut consumed_source_ids: std::collections::HashSet<i64> =
                        std::collections::HashSet::with_capacity(req_apparel.len());
                    let mut occupied_apparel_groups: std::collections::HashSet<u32> =
                        std::collections::HashSet::with_capacity(req_apparel.len());
                    for &id_or_tid in req_apparel {
                        if !seen_requests.insert(id_or_tid) {
                            return Err(BridgeRpcError::new(
                                "InvalidApparelItem",
                                format!("Duplicate apparel entry {id_or_tid} in request"),
                            ));
                        }
                        let mut candidates: Vec<(i64, bool, bool)> = snap
                            .items
                            .items_owned_by(char_id)
                            .filter(|i| {
                                i.quantity > 0
                                    && !equipped_item_ids.contains(&i.item_id)
                                    && !consumed_source_ids.contains(&i.item_id)
                                    && (i.item_id == id_or_tid
                                        || i64::from(i.type_id) == id_or_tid)
                                    && ctx
                                        .sde
                                        .types
                                        .get(&i.type_id)
                                        .is_some_and(|t| t.category_id == cat_ids::APPAREL)
                            })
                            .map(|i| {
                                let already_worn =
                                    matches!(i.flag, InventoryFlag::Wardrobe | InventoryFlag::Pilot)
                                        && (i.location_id == char_id
                                            || i.location_id == docked_loc);
                                let in_local_hangar =
                                    i.location_id == docked_loc && i.flag == InventoryFlag::Hangar;
                                let locked = snap.is_item_locked_in_contract_or_job(i.item_id);
                                (i.item_id, already_worn || in_local_hangar, locked)
                            })
                            .collect();
                        candidates
                            .sort_by_key(|&(iid, valid_loc, locked)| (!valid_loc, locked, iid));
                        let Some(&(iid, valid_loc, locked)) = candidates.split_first().map(|(h, _)| h)
                        else {
                            return Err(BridgeRpcError::new(
                                "InvalidApparelItem",
                                format!(
                                    "Character {char_id} does not own apparel item/type {id_or_tid} (category 30)"
                                ),
                            ));
                        };
                        if !valid_loc {
                            return Err(BridgeRpcError::new(
                                "InvalidApparelItem",
                                format!(
                                    "Apparel item/type {id_or_tid} is not in current docked hangar ({docked_loc}) or wardrobe"
                                ),
                            ));
                        }
                        if locked {
                            return Err(BridgeRpcError::new(
                                "ItemLockedInContractOrJob",
                                format!(
                                    "Apparel item/type {id_or_tid} is locked in an open contract or industry job"
                                ),
                            ));
                        }
                        let Some(src) = snap.items.get(&iid).cloned() else {
                            return Err(BridgeRpcError::new(
                                "InvalidApparelItem",
                                format!("Apparel item {iid} not found"),
                            ));
                        };
                        let apparel_group =
                            ctx.sde.types.get(&src.type_id).map(|t| t.group_id).unwrap_or(0);
                        if apparel_group > 0 && !occupied_apparel_groups.insert(apparel_group) {
                            return Err(BridgeRpcError::new(
                                "InvalidApparelItem",
                                format!(
                                    "Cannot equip multiple garments in wearable group {apparel_group}"
                                ),
                            ));
                        }
                        consumed_source_ids.insert(iid);
                        worn_types.push(src.type_id);
                        if src.quantity > 1 {
                            if let Some(it) = snap.get_any_item_mut(iid) {
                                it.quantity -= 1;
                                it.version += 1;
                            }
                            let max_existing = snap
                                .items
                                .range(..)
                                .next_back()
                                .map(|(&id, _)| id)
                                .unwrap_or(0);
                            let split_id = snap
                                .next_entity_id
                                .max(1_000_000_000)
                                .max(max_existing.saturating_add(1));
                            snap.next_entity_id = split_id.saturating_add(1);
                            let worn_unit = eve_db::InventoryItemRecord {
                                item_id: split_id,
                                type_id: src.type_id,
                                owner_id: char_id,
                                location_id: char_id,
                                flag: InventoryFlag::Wardrobe,
                                quantity: 1,
                                singleton: true,
                                version: 1,
                                ..Default::default()
                            };
                            snap.insert_item_record(worn_unit);
                            equipped_item_ids.push(split_id);
                        } else if let Some(it) = snap.get_any_item_mut(iid) {
                            if it.location_id != char_id || it.flag != InventoryFlag::Wardrobe {
                                it.location_id = char_id;
                                it.flag = InventoryFlag::Wardrobe;
                                it.singleton = true;
                                it.version += 1;
                            }
                            equipped_item_ids.push(iid);
                        }
                    }
                    let unequip_ids: Vec<i64> = snap
                        .items
                        .items_owned_by(char_id)
                        .filter(|it| {
                            !equipped_item_ids.contains(&it.item_id)
                                && matches!(it.flag, InventoryFlag::Wardrobe | InventoryFlag::Pilot)
                                && ctx
                                    .sde
                                    .types
                                    .get(&it.type_id)
                                    .is_some_and(|t| t.category_id == cat_ids::APPAREL)
                        })
                        .map(|it| it.item_id)
                        .collect();
                    for uid in unequip_ids {
                        if let Some(it) = snap.get_any_item_mut(uid) {
                            it.location_id = docked_loc;
                            it.flag = InventoryFlag::Hangar;
                            it.version += 1;
                        }
                    }
                } else {
                    worn_types = snap
                        .items
                        .items_owned_by(char_id)
                        .filter(|i| {
                            matches!(i.flag, InventoryFlag::Wardrobe | InventoryFlag::Pilot)
                                && ctx
                                    .sde
                                    .types
                                    .get(&i.type_id)
                                    .is_some_and(|t| t.category_id == cat_ids::APPAREL)
                        })
                        .map(|i| i.type_id)
                        .collect();
                }
                worn_types.sort_unstable();
                if let Some(ch) = snap.characters.get_mut(&char_id) {
                    ch.version += 1;
                }
                let existing_portrait = snap
                    .character_doll_info
                    .get(&char_id)
                    .map(|(_, p)| p.clone())
                    .unwrap_or_default();
                let final_portrait = new_portrait_opt.unwrap_or(existing_portrait);
                snap.character_doll_info
                    .insert(char_id, (new_doll_str.clone(), final_portrait.clone()));
                Ok((new_doll_str, final_portrait, worn_types))
            });
            match res {
                Ok((doll, portrait, worn_types)) => Some(Ok(PyRep::keyval([
                    ("characterID", PyRep::Integer(char_id)),
                    ("dollDNA", PyRep::String(doll.clone())),
                    ("dollInfo", PyRep::String(doll)),
                    ("portraitInfo", PyRep::String(portrait)),
                    (
                        "wornApparel",
                        PyRep::List(
                            worn_types
                                .into_iter()
                                .map(|t| PyRep::Integer(i64::from(t)))
                                .collect(),
                        ),
                    ),
                    ("updated", PyRep::Bool(true)),
                ]))),
                Err(e) => Some(Err(e)),
            }
        }

        _ => None,
    }
}
