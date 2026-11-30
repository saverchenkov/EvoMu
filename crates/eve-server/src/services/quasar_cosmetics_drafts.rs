//! `quasar_cosmetics_drafts` — SKINR design drafts & cosmetic titles handler implementation.
//!
//! Implements server-side Quasar RPC handlers and notice publishing for:
//! - `eve_public.cosmetic.ship.skin.thirdparty.draft.api`:
//!   `GetAllSavedRequest`, `GetRequest`, `SaveRequest`, `UpdateRequest`, `DeleteRequest`, `GetSaveCapacityRequest`
//! - `eve_public.cosmetic.character.title.api`:
//!   `GetOwnedRequest`, `GetEquippedForCharacterRequest`, `EquipRequest`, `UnequipRequest`
//! - `eve_public.cosmetic.character.title.api.admin`:
//!   `GrantRequest`, `RevokeRequest`

#![forbid(unsafe_code)]

use super::quasar_cosmetics_services::{QuasarCosmeticsState, QuasarCosmeticsStateData};
use crate::quasar_gateway::{
    queue_notice, require_admin_role, NoticeScope, PublicGatewayRouter,
    STATUS_BAD_REQUEST, STATUS_FORBIDDEN, STATUS_INTERNAL_ERROR, STATUS_NOT_FOUND,
};
use eve_proto::pb::{self, ProtoBuilder};
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, DynamicValue, GoogleAny, QuasarDescriptorRegistry,
    WireMessage,
};
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

/// Persistent record of a SKINR saved design draft.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SkinrDraftRecord {
    pub draft_id: u64,
    pub uuid: Vec<u8>,
    pub name: String,
    pub line_name: String,
    pub design_slot_id: u32,
    pub pattern_id: u32,
    pub material_ids: Vec<u32>,
    pub updated_at_unix: u64,
    #[serde(default)]
    pub editor_cfg: Vec<u8>,
    #[serde(default)]
    pub ship_type_id: u32,
}

pub fn id_to_uuid_bytes(id: u64) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[8..16].copy_from_slice(&id.to_be_bytes());
    b
}

pub fn extract_id_from_uuid_bytes(uuid: &[u8]) -> u64 {
    if uuid.len() >= 8 {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&uuid[uuid.len() - 8..]);
        u64::from_be_bytes(arr)
    } else if uuid.len() >= 4 {
        let mut arr = [0u8; 4];
        arr.copy_from_slice(&uuid[uuid.len() - 4..]);
        u32::from_be_bytes(arr) as u64
    } else {
        0
    }
}

pub fn extract_draft_id_or_uuid(dyn_msg: &DynamicQuasarMessage, raw_bytes: &[u8]) -> (Option<Vec<u8>>, Option<u64>) {
    // 1. From dyn_msg field 1
    if let Some(val) = dyn_msg.get(1) {
        match val {
            DynamicValue::Message(m) => {
                if let Some(DynamicValue::Bytes(b)) = m.get(1) {
                    if !b.is_empty() {
                        let id = extract_id_from_uuid_bytes(b);
                        return (Some(b.clone()), if id > 0 { Some(id) } else { None });
                    }
                }
                if let Some(DynamicValue::Uint64(u)) = m.get(1) {
                    return (Some(id_to_uuid_bytes(*u).to_vec()), Some(*u));
                }
            }
            DynamicValue::Bytes(b) if !b.is_empty() => {
                let id = extract_id_from_uuid_bytes(b);
                return (Some(b.clone()), if id > 0 { Some(id) } else { None });
            }
            DynamicValue::Uint64(u) => return (Some(id_to_uuid_bytes(*u).to_vec()), Some(*u)),
            DynamicValue::Int64(i) => return (Some(id_to_uuid_bytes(*i as u64).to_vec()), Some(*i as u64)),
            DynamicValue::Uint32(u) => return (Some(id_to_uuid_bytes(*u as u64).to_vec()), Some(*u as u64)),
            DynamicValue::Int32(i) => return (Some(id_to_uuid_bytes(*i as u64).to_vec()), Some(*i as u64)),
            _ => {}
        }
    }
    // 2. Fallback to raw wire decode
    if let Ok(wm) = WireMessage::decode(raw_bytes) {
        if let Some(f1) = wm.fields.iter().find(|f| f.field_number == 1) {
            if let Some(b) = f1.value.as_bytes() {
                if let Ok(sub_wm) = WireMessage::decode(b) {
                    if let Some(sub_f1) = sub_wm.fields.iter().find(|f| f.field_number == 1) {
                        if let Some(sub_b) = sub_f1.value.as_bytes() {
                            let id = extract_id_from_uuid_bytes(sub_b);
                            return (Some(sub_b.to_vec()), if id > 0 { Some(id) } else { None });
                        }
                    }
                } else {
                    let id = extract_id_from_uuid_bytes(b);
                    return (Some(b.to_vec()), if id > 0 { Some(id) } else { None });
                }
            }
        }
    }
    (None, None)
}

pub fn extract_design_parameters(
    dyn_msg: &DynamicQuasarMessage,
    raw_bytes: &[u8],
) -> (Option<u32>, Option<u32>, Option<Vec<u32>>, Vec<u8>, u32) {
    let mut design_slot_id = None;
    let mut pattern_id = None;
    let mut material_ids = Vec::new();
    let mut editor_cfg = Vec::new();
    let mut ship_type_id = 0u32;

    // 1. From dyn_msg: layout can be field 3 (SaveRequest) or field 4 (UpdateRequest)
    let layout_val = dyn_msg.get(3).or_else(|| dyn_msg.get(4));
    if let Some(lm_val) = layout_val {
        if let DynamicValue::Message(lm) = lm_val {
            if let Some(DynamicValue::Enum(e)) = lm.get(3) {
                pattern_id = Some(*e as u32);
            } else if let Some(DynamicValue::Uint32(u)) = lm.get(3) {
                pattern_id = Some(*u);
            }
            if let Some(st_val) = lm.get(2) {
                if let DynamicValue::Message(sm) = st_val {
                    if let Some(id_v) = sm.get(1) {
                        match id_v {
                            DynamicValue::Uint32(u) => ship_type_id = *u,
                            DynamicValue::Uint64(u) => ship_type_id = *u as u32,
                            _ => {}
                        }
                    }
                } else if let DynamicValue::Uint32(u) = st_val {
                    ship_type_id = *u;
                }
            }
            if let Some(DynamicValue::Repeated(slots)) = lm.get(1) {
                for slot_val in slots {
                    if let DynamicValue::Message(sm) = slot_val {
                        if let Some(id_val) = sm.get(1) {
                            let sid = match id_val {
                                DynamicValue::Message(id_m) => id_m.get(1).and_then(|v| match v {
                                    DynamicValue::Uint64(u) => Some(*u as u32),
                                    DynamicValue::Uint32(u) => Some(*u),
                                    _ => None,
                                }),
                                DynamicValue::Uint64(u) => Some(*u as u32),
                                DynamicValue::Uint32(u) => Some(*u),
                                _ => None,
                            };
                            if let Some(s) = sid {
                                material_ids.push(s);
                            }
                        }
                    }
                }
            }
        }
    }
    // editor_configurations can be field 4 (SaveRequest) or field 5 (UpdateRequest)
    let ed_val = dyn_msg.get(4).or_else(|| dyn_msg.get(5));
    if let Some(DynamicValue::Repeated(ed_cfgs)) = ed_val {
        for cfg_val in ed_cfgs {
            if let DynamicValue::Message(cm) = cfg_val {
                if let Some(id_val) = cm.get(1) {
                    let sid = match id_val {
                        DynamicValue::Message(id_m) => id_m.get(1).and_then(|v| match v {
                            DynamicValue::Uint64(u) => Some(*u as u32),
                            DynamicValue::Uint32(u) => Some(*u),
                            _ => None,
                        }),
                        DynamicValue::Uint64(u) => Some(*u as u32),
                        DynamicValue::Uint32(u) => Some(*u),
                        _ => None,
                    };
                    if let Some(s) = sid {
                        if !material_ids.contains(&s) {
                            material_ids.push(s);
                        }
                    }
                }
                if let Some(DynamicValue::Bytes(cb)) = cm.get(2) {
                    if editor_cfg.is_empty() {
                        editor_cfg = cb.clone();
                    }
                }
            }
        }
    }

    // 2. Fallback to raw wire decode
    if let Ok(wm) = WireMessage::decode(raw_bytes) {
        // Field 3 or 4: layout
        if let Some(f_lay) = wm.fields.iter().find(|f| f.field_number == 3 || f.field_number == 4) {
            if let Some(b) = f_lay.value.as_bytes() {
                if let Ok(l_wm) = WireMessage::decode(b) {
                    for slot_f in l_wm.fields.iter().filter(|f| f.field_number == 1) {
                        if let Some(slot_b) = slot_f.value.as_bytes() {
                            if let Ok(s_wm) = WireMessage::decode(slot_b) {
                                if let Some(id_f) = s_wm.fields.iter().find(|f| f.field_number == 1) {
                                    if let Some(id_b) = id_f.value.as_bytes() {
                                        if let Ok(id_wm) = WireMessage::decode(id_b) {
                                            if let Some(u) = id_wm.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_varint()) {
                                                if !material_ids.contains(&(u as u32)) {
                                                    material_ids.push(u as u32);
                                                }
                                            }
                                        }
                                    } else if let Some(u) = id_f.value.as_varint() {
                                        if !material_ids.contains(&(u as u32)) {
                                            material_ids.push(u as u32);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if pattern_id.is_none() {
                        if let Some(p) = l_wm.fields.iter().find(|f| f.field_number == 3).and_then(|f| f.value.as_varint()) {
                            pattern_id = Some(p as u32);
                        }
                    }
                    if ship_type_id == 0 {
                        if let Some(st_f) = l_wm.fields.iter().find(|f| f.field_number == 2) {
                            if let Some(st_b) = st_f.value.as_bytes() {
                                if let Ok(st_wm) = WireMessage::decode(st_b) {
                                    if let Some(u) = st_wm.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_varint()) {
                                        ship_type_id = u as u32;
                                    }
                                }
                            } else if let Some(u) = st_f.value.as_varint() {
                                ship_type_id = u as u32;
                            }
                        }
                    }
                }
            }
        }
        // Field 4 or 5: editor_configurations
        for ed_f in wm.fields.iter().filter(|f| f.field_number == 4 || f.field_number == 5) {
            if let Some(ed_b) = ed_f.value.as_bytes() {
                if let Ok(e_wm) = WireMessage::decode(ed_b) {
                    if let Some(cfg_f) = e_wm.fields.iter().find(|f| f.field_number == 2) {
                        if let Some(cb) = cfg_f.value.as_bytes() {
                            if editor_cfg.is_empty() {
                                editor_cfg = cb.to_vec();
                            }
                        }
                    }
                    if let Some(id_f) = e_wm.fields.iter().find(|f| f.field_number == 1) {
                        if let Some(id_b) = id_f.value.as_bytes() {
                            if let Ok(id_wm) = WireMessage::decode(id_b) {
                                if let Some(u) = id_wm.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_varint()) {
                                    if !material_ids.contains(&(u as u32)) {
                                        material_ids.push(u as u32);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(&first) = material_ids.first() {
        design_slot_id = Some(first);
    }
    let mat_ids_opt = if material_ids.is_empty() { None } else { Some(material_ids) };
    (design_slot_id, pattern_id, mat_ids_opt, editor_cfg, ship_type_id)
}

pub fn extract_target_char_and_title(
    ctx: &AuthoritativeContext,
    dyn_msg: &DynamicQuasarMessage,
    raw_bytes: &[u8],
) -> Result<(u32, u64), (u32, String)> {
    let mut target_char: Option<u32> = None;
    let mut title_id: Option<u64> = None;

    let f1 = dyn_msg.get(1);
    let f2 = dyn_msg.get(2);

    if let Some(v2) = f2 {
        match v2 {
            DynamicValue::Message(m) => {
                if let Some(DynamicValue::Bytes(b)) = m.get(1) {
                    title_id = Some(extract_id_from_uuid_bytes(b));
                } else if let Some(DynamicValue::Uint64(u)) = m.get(1) {
                    title_id = Some(*u);
                } else if let Some(DynamicValue::Uint32(u)) = m.get(1) {
                    title_id = Some(*u as u64);
                }
            }
            DynamicValue::Bytes(b) => title_id = Some(extract_id_from_uuid_bytes(b)),
            DynamicValue::Uint64(u) => title_id = Some(*u),
            DynamicValue::Uint32(u) => title_id = Some(*u as u64),
            _ => {}
        }
        if let Some(v1) = f1 {
            match v1 {
                DynamicValue::Message(m) => {
                    if let Some(DynamicValue::Uint32(u)) = m.get(1) {
                        target_char = Some(*u);
                    } else if let Some(DynamicValue::Uint64(u)) = m.get(1) {
                        target_char = Some(*u as u32);
                    }
                }
                DynamicValue::Uint32(u) => target_char = Some(*u),
                DynamicValue::Uint64(u) => target_char = Some(*u as u32),
                _ => {}
            }
        }
    } else if let Some(v1) = f1 {
        // 1-field format (eve_public): field 1 is title ID, character is effective character
        match v1 {
            DynamicValue::Message(m) => {
                if let Some(DynamicValue::Bytes(b)) = m.get(1) {
                    title_id = Some(extract_id_from_uuid_bytes(b));
                } else if let Some(DynamicValue::Uint64(u)) = m.get(1) {
                    title_id = Some(*u);
                } else if let Some(DynamicValue::Uint32(u)) = m.get(1) {
                    title_id = Some(*u as u64);
                }
            }
            DynamicValue::Bytes(b) => title_id = Some(extract_id_from_uuid_bytes(b)),
            DynamicValue::Uint64(u) => title_id = Some(*u),
            DynamicValue::Uint32(u) => title_id = Some(*u as u64),
            _ => {}
        }
        target_char = ctx.effective_character_id();
    }

    if let Ok(wm) = WireMessage::decode(raw_bytes) {
        let wf1 = wm.fields.iter().find(|f| f.field_number == 1);
        let wf2 = wm.fields.iter().find(|f| f.field_number == 2);
        if let Some(f2) = wf2 {
            if let Some(b) = f2.value.as_bytes() {
                if let Ok(sub) = WireMessage::decode(b) {
                    if let Some(sub_b) = sub.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_bytes()) {
                        title_id = Some(extract_id_from_uuid_bytes(sub_b));
                    } else if let Some(u) = sub.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_varint()) {
                        title_id = Some(u);
                    }
                } else {
                    title_id = Some(extract_id_from_uuid_bytes(b));
                }
            } else if let Some(u) = f2.value.as_varint() {
                title_id = Some(u);
            }
            if let Some(f1) = wf1 {
                if let Some(b) = f1.value.as_bytes() {
                    if let Ok(sub) = WireMessage::decode(b) {
                        if let Some(u) = sub.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_varint()) {
                            target_char = Some(u as u32);
                        }
                    }
                } else if let Some(u) = f1.value.as_varint() {
                    target_char = Some(u as u32);
                }
            }
        } else if let Some(f1) = wf1 {
            if let Some(b) = f1.value.as_bytes() {
                if let Ok(sub) = WireMessage::decode(b) {
                    if let Some(sub_b) = sub.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_bytes()) {
                        title_id = Some(extract_id_from_uuid_bytes(sub_b));
                    } else if let Some(u) = sub.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_varint()) {
                        title_id = Some(u);
                    }
                } else {
                    title_id = Some(extract_id_from_uuid_bytes(b));
                }
            } else if let Some(u) = f1.value.as_varint() {
                title_id = Some(u);
            }
            if target_char.is_none() {
                target_char = ctx.effective_character_id();
            }
        }
    }

    let cid = match target_char {
        Some(id) if id > 0 => id,
        _ => return Err((STATUS_BAD_REQUEST, "Target character ID required".into())),
    };
    let tid = match title_id {
        Some(id) if id > 0 => id,
        _ => return Err((STATUS_BAD_REQUEST, "Title ID required".into())),
    };
    Ok((cid, tid))
}

pub fn encode_draft_id_msg(uuid: &[u8]) -> Vec<u8> {
    pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.Identifier")
        .set("uuid", uuid.to_vec())
        .encode()
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to encode draft Identifier");
            Vec::new()
        })
}

fn build_draft_attributes(record: &SkinrDraftRecord) -> ProtoBuilder {
    let valid_editor_cfg =
        !record.editor_cfg.is_empty() && WireMessage::decode(&record.editor_cfg).is_ok();
    let mut attrs = pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.Attributes")
        .set("skin.hex", format!("{:016x}", record.draft_id));
    if valid_editor_cfg {
        attrs = attrs.set("editor_configuration", pb::raw_message(&record.editor_cfg));
    }
    for mat_id in &record.material_ids {
        attrs = attrs.add_with("editor_configurations", |b| {
            b.set("id.sequential", *mat_id as u64)
                .when(valid_editor_cfg, |b| {
                    b.set("config", pb::raw_message(&record.editor_cfg))
                })
        });
    }
    attrs
}

pub fn encode_draft_attributes(record: &SkinrDraftRecord) -> Vec<u8> {
    build_draft_attributes(record).encode().unwrap_or_else(|e| {
        tracing::warn!(draft_id = record.draft_id, error = %e, "failed to encode draft Attributes");
        Vec::new()
    })
}

fn build_set_notice(char_id: u32, title_id: Option<u64>) -> ProtoBuilder {
    let builder = pb::message("eve_public.cosmetic.character.title.api.SetNotice")
        .set("character.sequential", char_id as u64);
    match title_id {
        Some(tid) => builder.set("title.uuid", id_to_uuid_bytes(tid).to_vec()),
        None => builder.set("no_title", true),
    }
}

pub fn encode_set_notice(char_id: u32, title_id: Option<u64>) -> Vec<u8> {
    build_set_notice(char_id, title_id)
        .encode()
        .unwrap_or_else(|e| {
            tracing::warn!(character_id = char_id, error = %e, "failed to encode title SetNotice");
            Vec::new()
        })
}

pub fn encode_granted_notice(title_id: u64) -> Vec<u8> {
    pb::message("eve_public.cosmetic.character.title.api.GrantedNotice")
        .set("title.uuid", id_to_uuid_bytes(title_id).to_vec())
        .encode()
        .unwrap_or_else(|e| {
            tracing::warn!(title_id, error = %e, "failed to encode title GrantedNotice");
            Vec::new()
        })
}

pub fn encode_revoked_notice(title_id: u64) -> Vec<u8> {
    pb::message("eve_public.cosmetic.character.title.api.RevokedNotice")
        .set("title.uuid", id_to_uuid_bytes(title_id).to_vec())
        .encode()
        .unwrap_or_else(|e| {
            tracing::warn!(title_id, error = %e, "failed to encode title RevokedNotice");
            Vec::new()
        })
}

fn queue_title_notice(
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    char_id: u32,
    builder: ProtoBuilder,
    now_unix: u64,
    label: &str,
) {
    match builder.to_any() {
        Ok(notice) => queue_notice(queued_notices, NoticeScope::Character(char_id), notice, now_unix),
        Err(e) => tracing::warn!(character_id = char_id, notice = label, error = %e, "failed to encode title notice"),
    }
}

pub fn get_or_init_titles(char_id: u32, data: &mut QuasarCosmeticsStateData) -> HashSet<u64> {
    let entry = data.owned_titles.entry(char_id).or_default();
    if let Some(&eq) = data.equipped_titles.get(&char_id) {
        entry.insert(eq);
    }
    entry.clone()
}

/// Resolves character SKINR saved-draft capacity from `saved_designs_const.pyj` SDE skills:
/// base `5` saved designs for all pilots + `81370` (`Studio Management`, `+5/lvl`, max 25)
/// + `81371` (`Advanced Studio Management`, `[0, 10, 20, 40, 65, 95]`, max +95) -> `5..=125`,
/// unless overridden by `custom_capacity`.
fn resolve_save_capacity(st: &QuasarCosmeticsState, char_id: u32) -> u64 {
    if let Some(custom) = st
        .data
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .custom_capacity
        .get(&char_id)
        .copied()
    {
        return custom;
    }
    const BASE_SAVED_DESIGNS: u64 = 5;
    const SKILL_STUDIO_MANAGEMENT: u32 = 81_370;
    const SKILL_ADV_STUDIO_MANAGEMENT: u32 = 81_371;
    const ADV_BONUS_BY_LVL: [u64; 6] = [0, 10, 20, 40, 65, 95];
    st.db.with_snapshot(|s| {
        let Some(sk_map) = s.skills.get(&(char_id as i64)) else {
            return BASE_SAVED_DESIGNS;
        };
        let lvl = |sid: u32| sk_map.get(&sid).map(|sk| sk.level as usize).unwrap_or(0).min(5);
        BASE_SAVED_DESIGNS
            + (lvl(SKILL_STUDIO_MANAGEMENT) as u64) * 5
            + ADV_BONUS_BY_LVL[lvl(SKILL_ADV_STUDIO_MANAGEMENT)]
    })
}

pub fn register_draft_and_title_handlers(
    router: &PublicGatewayRouter,
    state: Arc<QuasarCosmeticsState>,
    desc: Arc<QuasarDescriptorRegistry>,
) {
    let _ = &desc;

    // ========================================================================
    // 1. SKINR Draft Handlers
    // ========================================================================

    // 1a. GetAllSavedRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetAllSavedRequest",
            Arc::new(move |ctx, db, _any, _dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));
                let drafts: Vec<SkinrDraftRecord> = {
                    let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
                    let legacy: Vec<(u64, String)> = data.skinr_drafts.iter()
                        .filter(|(_, (cid, _))| *cid == char_id)
                        .map(|(&id, (_, n))| (id, n.clone()))
                        .collect();
                    let user_drafts = data.saved_drafts.entry(char_id).or_default();
                    for (legacy_id, name) in legacy {
                        user_drafts.entry(legacy_id).or_insert_with(|| SkinrDraftRecord {
                            draft_id: legacy_id,
                            uuid: id_to_uuid_bytes(legacy_id).to_vec(),
                            name: name.clone(),
                            line_name: "Default Line".into(),
                            design_slot_id: 1,
                            pattern_id: 1,
                            material_ids: vec![1, 2],
                            updated_at_unix: ctx.now_unix(),
                            editor_cfg: Vec::new(),
                            ship_type_id: 0,
                        });
                    }
                    user_drafts.values().cloned().collect()
                };

                let mut resp = pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetAllSavedResponse");
                for d in &drafts {
                    resp = resp.add_with("drafts", |b| {
                        b.set("id.uuid", d.uuid.clone())
                            .set("attributes", build_draft_attributes(d))
                    });
                }

                resp.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 1b. GetRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetRequest",
            Arc::new(move |ctx, db, any, dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));
                let (opt_uuid, opt_id) = extract_draft_id_or_uuid(dyn_msg, &any.value);
                if opt_uuid.is_none() && opt_id.is_none() {
                    return Err((STATUS_BAD_REQUEST, "Missing draft identifier".into()));
                }
                let data = st.data.read().unwrap_or_else(|e| e.into_inner());

                // Enforce cross-character ownership checks for both opt_uuid and opt_id
                for (other_char, other_map) in &data.saved_drafts {
                    if *other_char != char_id {
                        let owned_by_other = if let Some(ref u) = opt_uuid {
                            other_map.values().any(|d| &d.uuid == u || opt_id.map_or(false, |id| d.draft_id == id))
                        } else if let Some(id) = opt_id {
                            other_map.contains_key(&id)
                        } else {
                            false
                        };
                        if owned_by_other {
                            return Err((STATUS_FORBIDDEN, "Cannot access draft belonging to another character".into()));
                        }
                    }
                }

                let user_drafts = data.saved_drafts.get(&char_id);
                let draft = if let Some(ref u) = opt_uuid {
                    user_drafts.and_then(|m| m.values().find(|d| &d.uuid == u || opt_id.map_or(false, |id| d.draft_id == id)))
                } else if let Some(id) = opt_id {
                    user_drafts.and_then(|m| m.get(&id))
                } else {
                    None
                };

                let record = match draft {
                    Some(d) => d.clone(),
                    None => return Err((STATUS_NOT_FOUND, "Draft not found".into())),
                };

                pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetResponse")
                    .set("draft", build_draft_attributes(&record))
                    .to_any()
                    .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 1c. SaveRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.ship.skin.thirdparty.draft.api.SaveRequest",
            Arc::new(move |ctx, db, any, dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));

                // Capacity check: dynamic capacity from custom_capacity or base 5 + SDE group 4734 Studio Management skills (5..=125)
                let cap = resolve_save_capacity(&st, char_id);
                {
                    let data = st.data.read().unwrap_or_else(|e| e.into_inner());
                    let used = data.saved_drafts.get(&char_id).map_or(0, |d| d.len() as u64);
                    if used >= cap {
                        return Err((STATUS_BAD_REQUEST, format!("SKINR draft capacity exceeded (max {cap})")));
                    }
                }

                // Extract name and line_name
                let name = dyn_msg.get(1)
                    .and_then(|v| match v {
                        DynamicValue::String(s) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    })
                    .or_else(|| {
                        WireMessage::decode(&any.value).ok().and_then(|wm| {
                            wm.fields.iter().find(|f| f.field_number == 1).and_then(|f| f.value.as_str().ok().flatten().map(|s| s.to_string()))
                        })
                    })
                    .unwrap_or_else(|| "My SKINR Draft".to_string());

                let line_name = dyn_msg.get(2)
                    .and_then(|v| match v {
                        DynamicValue::String(s) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "Custom Line".to_string());

                let (design_slot_id, pattern_id, material_ids, editor_cfg, ship_type_id) =
                    extract_design_parameters(dyn_msg, &any.value);

                let record = {
                    let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
                    let user_drafts = data.saved_drafts.entry(char_id).or_default();

                    let draft_id = {
                        let mut next = (char_id as u64) * 100_000 + 10_000 + (user_drafts.len() as u64) + 1;
                        while user_drafts.contains_key(&next) {
                            next += 1;
                        }
                        next
                    };

                    let uuid = {
                        // Deterministic unique 16-byte uuid for this draft
                        let mut b = [0u8; 16];
                        b[0..4].copy_from_slice(&char_id.to_be_bytes());
                        b[4..8].copy_from_slice(&(user_drafts.len() as u32 + 1).to_be_bytes());
                        b[8..16].copy_from_slice(&draft_id.to_be_bytes());
                        b.to_vec()
                    };

                    let rec = SkinrDraftRecord {
                        draft_id,
                        uuid: uuid.clone(),
                        name: name.clone(),
                        line_name,
                        design_slot_id: design_slot_id.unwrap_or(1),
                        pattern_id: pattern_id.unwrap_or(1),
                        material_ids: material_ids.unwrap_or_else(|| vec![1, 2]),
                        updated_at_unix: ctx.now_unix(),
                        editor_cfg,
                        ship_type_id,
                    };
                    user_drafts.insert(draft_id, rec.clone());
                    data.skinr_drafts.insert(draft_id, (char_id, name));
                    rec
                };
                st.sync_to_db();

                pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.api.SaveResponse")
                    .set("id.uuid", record.uuid.clone())
                    .set("attributes", build_draft_attributes(&record))
                    .to_any()
                    .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 1d. UpdateRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.ship.skin.thirdparty.draft.api.UpdateRequest",
            Arc::new(move |ctx, db, any, dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));
                let (opt_uuid, opt_id) = extract_draft_id_or_uuid(dyn_msg, &any.value);
                if opt_uuid.is_none() && opt_id.is_none() {
                    return Err((STATUS_BAD_REQUEST, "Draft identifier required".into()));
                }

                let updated_name = dyn_msg.get(2)
                    .and_then(|v| match v {
                        DynamicValue::String(s) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    });

                let updated_line_name = dyn_msg.get(3)
                    .and_then(|v| match v {
                        DynamicValue::String(s) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    });

                let (des_slot_id, pat_id, mat_ids, ed_cfg, s_type_id) =
                    extract_design_parameters(dyn_msg, &any.value);

                let record = {
                    let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());

                    // Enforce cross-character ownership checks for both opt_uuid and opt_id
                    for (other_char, other_map) in &data.saved_drafts {
                        if *other_char != char_id {
                            let owned_by_other = if let Some(ref u) = opt_uuid {
                                other_map.values().any(|d| &d.uuid == u || opt_id.map_or(false, |id| d.draft_id == id))
                            } else if let Some(id) = opt_id {
                                other_map.contains_key(&id)
                            } else {
                                false
                            };
                            if owned_by_other {
                                return Err((STATUS_FORBIDDEN, "Cannot update draft belonging to another character".into()));
                            }
                        }
                    }

                    let (rec, skinr_entry) = {
                        let user_drafts = data.saved_drafts.entry(char_id).or_default();
                        let target_id = if let Some(ref u) = opt_uuid {
                            user_drafts.iter().find(|(_, d)| &d.uuid == u || opt_id.map_or(false, |id| d.draft_id == id)).map(|(&k, _)| k)
                        } else if let Some(id) = opt_id {
                            if user_drafts.contains_key(&id) { Some(id) } else { None }
                        } else {
                            None
                        };

                        let Some(tid) = target_id else {
                            return Err((STATUS_NOT_FOUND, "Draft not found".into()));
                        };

                        let draft = user_drafts.get_mut(&tid).unwrap();
                        if let Some(nm) = updated_name {
                            draft.name = nm;
                        }
                        if let Some(ln) = updated_line_name {
                            draft.line_name = ln;
                        }
                        if let Some(pid) = pat_id {
                            draft.pattern_id = pid;
                        }
                        if let Some(mats) = mat_ids {
                            draft.material_ids = mats;
                        }
                        if let Some(dsid) = des_slot_id {
                            draft.design_slot_id = dsid;
                        }
                        if !ed_cfg.is_empty() {
                            draft.editor_cfg = ed_cfg;
                        }
                        if s_type_id > 0 {
                            draft.ship_type_id = s_type_id;
                        }
                        draft.updated_at_unix = ctx.now_unix();
                        let cloned = draft.clone();
                        (cloned.clone(), (tid, cloned.name))
                    };
                    data.skinr_drafts.insert(skinr_entry.0, (char_id, skinr_entry.1));
                    rec
                };
                st.sync_to_db();

                pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.api.UpdateResponse")
                    .set("id.uuid", record.uuid.clone())
                    .set("attributes", build_draft_attributes(&record))
                    .to_any()
                    .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 1e. DeleteRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.ship.skin.thirdparty.draft.api.DeleteRequest",
            Arc::new(move |ctx, db, any, dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));
                let (opt_uuid, opt_id) = extract_draft_id_or_uuid(dyn_msg, &any.value);
                if opt_uuid.is_none() && opt_id.is_none() {
                    return Err((STATUS_BAD_REQUEST, "Draft identifier required".into()));
                }

                {
                    let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());

                    // Enforce cross-character ownership checks for both opt_uuid and opt_id
                    for (other_char, other_map) in &data.saved_drafts {
                        if *other_char != char_id {
                            let owned_by_other = if let Some(ref u) = opt_uuid {
                                other_map.values().any(|d| &d.uuid == u || opt_id.map_or(false, |id| d.draft_id == id))
                            } else if let Some(id) = opt_id {
                                other_map.contains_key(&id)
                            } else {
                                false
                            };
                            if owned_by_other {
                                return Err((STATUS_FORBIDDEN, "Cannot delete draft belonging to another character".into()));
                            }
                        }
                    }

                    let Some(user_drafts) = data.saved_drafts.get_mut(&char_id) else {
                        return Err((STATUS_NOT_FOUND, "Draft not found".into()));
                    };
                    let to_remove = if let Some(ref u) = opt_uuid {
                        user_drafts.iter().find(|(_, d)| &d.uuid == u || opt_id.map_or(false, |id| d.draft_id == id)).map(|(&k, _)| k)
                    } else if let Some(id) = opt_id {
                        if user_drafts.contains_key(&id) { Some(id) } else { None }
                    } else {
                        None
                    };
                    let Some(id) = to_remove else {
                        return Err((STATUS_NOT_FOUND, "Draft not found".into()));
                    };
                    user_drafts.remove(&id);
                    data.skinr_drafts.remove(&id);
                }
                st.sync_to_db();

                pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.api.DeleteResponse")
                    .to_any()
                    .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 1f. GetSaveCapacityRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetSaveCapacityRequest",
            Arc::new(move |ctx, db, _any, _dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));
                let cap = resolve_save_capacity(&st, char_id);
                pb::message("eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetSaveCapacityResponse")
                    .set("capacity", cap)
                    .to_any()
                    .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // ========================================================================
    // 2. Cosmetic Titles Handlers
    // ========================================================================

    // 2a. GetOwnedRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.character.title.api.GetOwnedRequest",
            Arc::new(move |ctx, db, _any, _dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));
                let mut titles: Vec<u64> = {
                    let data = st.data.read().unwrap_or_else(|e| e.into_inner());
                    data.owned_titles.get(&char_id).map(|s| s.iter().copied().collect()).unwrap_or_default()
                };
                for tid in super::quasar_entitlement_ledger::redeemed_titles_for_char(&st.db, char_id) {
                    if !titles.contains(&tid) {
                        titles.push(tid);
                    }
                }
                titles.sort_unstable();

                let mut resp = pb::message("eve_public.cosmetic.character.title.api.GetOwnedResponse");
                for tid in titles {
                    resp = resp.add_with("titles", |b| b.set("uuid", id_to_uuid_bytes(tid).to_vec()));
                }

                resp.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 2b. GetEquippedForCharacterRequest
    {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            "eve_public.cosmetic.character.title.api.GetEquippedForCharacterRequest",
            Arc::new(move |ctx, db, any, dyn_msg| {
                let st = st_base.with_db(Arc::clone(db));
                let req_char_id = dyn_msg.get(1)
                    .and_then(|v| match v {
                        DynamicValue::Message(m) => m.get(1).and_then(|seq| match seq {
                            DynamicValue::Uint32(u) => Some(*u),
                            DynamicValue::Uint64(u) => Some(*u as u32),
                            DynamicValue::Int32(i) => Some(*i as u32),
                            DynamicValue::Int64(i) => Some(*i as u32),
                            _ => None,
                        }),
                        DynamicValue::Uint32(u) => Some(*u),
                        DynamicValue::Uint64(u) => Some(*u as u32),
                        DynamicValue::Int32(i) => Some(*i as u32),
                        DynamicValue::Int64(i) => Some(*i as u32),
                        _ => None,
                    })
                    .or_else(|| {
                        WireMessage::decode(&any.value).ok().and_then(|wm| {
                            wm.fields.iter().find(|f| f.field_number == 1).and_then(|f| {
                                if let Some(b) = f.value.as_bytes() {
                                    WireMessage::decode(b).ok().and_then(|sub_wm| {
                                        sub_wm.fields.iter().find(|sub_f| sub_f.field_number == 1).and_then(|sub_f| sub_f.value.as_varint().map(|v| v as u32))
                                    })
                                } else {
                                    f.value.as_varint().map(|v| v as u32)
                                }
                            })
                        })
                    })
                    .or_else(|| ctx.effective_character_id())
                    .unwrap_or(0);

                let equipped = {
                    let data = st.data.read().unwrap_or_else(|e| e.into_inner());
                    data.equipped_titles.get(&req_char_id).copied()
                };

                let resp = pb::message(
                    "eve_public.cosmetic.character.title.api.GetEquippedForCharacterResponse",
                );
                let resp = match equipped {
                    Some(tid) => resp.set("title.uuid", id_to_uuid_bytes(tid).to_vec()),
                    None => resp.set("no_title", true),
                };

                resp.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 2c. EquipRequest
    {
        let st_base = Arc::clone(&state);
        let q_equip = Arc::clone(&router.queued_notices);
        router.register_db_handler(
            "eve_public.cosmetic.character.title.api.EquipRequest",
            Arc::new(move |ctx, db, any, dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));

                let (opt_uuid, opt_id) = extract_draft_id_or_uuid(dyn_msg, &any.value);
                let explicit_clear = opt_uuid.as_ref().map_or(false, |u| u.iter().all(|&b| b == 0));
                if !explicit_clear && opt_id.is_none() {
                    return Err((STATUS_BAD_REQUEST, "Title ID required to equip".into()));
                }

                if explicit_clear {
                    {
                        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
                        data.equipped_titles.remove(&char_id);
                    }
                    st.sync_to_db();

                    queue_title_notice(
                        &q_equip,
                        char_id,
                        build_set_notice(char_id, None),
                        ctx.now_unix(),
                        "SetNotice",
                    );
                } else {
                    let title_id = opt_id.unwrap();
                    let redeemed = super::quasar_entitlement_ledger::redeemed_titles_for_char(&st.db, char_id);
                    {
                        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
                        let owned = data.owned_titles.entry(char_id).or_default();
                        for tid in redeemed {
                            owned.insert(tid);
                        }
                        if !owned.contains(&title_id) {
                            return Err((STATUS_BAD_REQUEST, format!("Character {char_id} does not own title {title_id}")));
                        }
                        data.equipped_titles.insert(char_id, title_id);
                    }
                    st.sync_to_db();
                    st.db.with_mut_snapshot(|snap| {
                        if let Some(ch) = snap.characters.get_mut(&(char_id as i64)) {
                            ch.title = format!("Title {title_id}");
                            ch.version += 1;
                        }
                    });

                    queue_title_notice(
                        &q_equip,
                        char_id,
                        build_set_notice(char_id, Some(title_id)),
                        ctx.now_unix(),
                        "SetNotice",
                    );
                }

                pb::message("eve_public.cosmetic.character.title.api.EquipResponse")
                    .to_any()
                    .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 2d. UnequipRequest
    {
        let st_base = Arc::clone(&state);
        let q_unequip = Arc::clone(&router.queued_notices);
        router.register_db_handler(
            "eve_public.cosmetic.character.title.api.UnequipRequest",
            Arc::new(move |ctx, db, _any, _dyn_msg| {
                let Some(char_id) = ctx.effective_character_id() else {
                    return Err((STATUS_FORBIDDEN, "Active character required".into()));
                };
                let st = st_base.with_db(Arc::clone(db));
                {
                    let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
                    data.equipped_titles.remove(&char_id);
                }
                st.sync_to_db();
                st.db.with_mut_snapshot(|snap| {
                    if let Some(ch) = snap.characters.get_mut(&(char_id as i64)) {
                        ch.title.clear();
                        ch.version += 1;
                    }
                });

                // Publish SetNotice with no_title = true
                queue_title_notice(
                    &q_unequip,
                    char_id,
                    build_set_notice(char_id, None),
                    ctx.now_unix(),
                    "SetNotice",
                );

                pb::message("eve_public.cosmetic.character.title.api.UnequipResponse")
                    .to_any()
                    .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    // 2e. Admin GrantRequest
    {
        let st_base = Arc::clone(&state);
        let q_grant = Arc::clone(&router.queued_notices);
        let grant_handler: crate::quasar_gateway::QuasarDbHandlerFn = Arc::new(move |ctx, db, any, dyn_msg| {
            require_admin_role(ctx)?;
            let st = st_base.with_db(Arc::clone(db));
            let (cid, tid) = extract_target_char_and_title(ctx, dyn_msg, &any.value)?;

            {
                let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
                let owned = data.owned_titles.entry(cid).or_default();
                owned.insert(tid);
            }
            st.sync_to_db();

            queue_title_notice(
                &q_grant,
                cid,
                pb::message("eve_public.cosmetic.character.title.api.GrantedNotice")
                    .set("title.uuid", id_to_uuid_bytes(tid).to_vec()),
                ctx.now_unix(),
                "GrantedNotice",
            );

            let rsp_pkg = if any.normalized_type_name().starts_with("eve.") {
                "eve.cosmetic.character.title.api.admin.GrantResponse"
            } else {
                "eve_public.cosmetic.character.title.api.admin.GrantResponse"
            };

            pb::message(rsp_pkg)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        });
        router.register_db_handler(
            "eve_public.cosmetic.character.title.api.admin.GrantRequest",
            Arc::clone(&grant_handler),
        );
        router.register_db_handler(
            "eve.cosmetic.character.title.api.admin.GrantRequest",
            grant_handler,
        );
    }

    // 2f. Admin RevokeRequest
    {
        let st_base = Arc::clone(&state);
        let q_revoke = Arc::clone(&router.queued_notices);
        let revoke_handler: crate::quasar_gateway::QuasarDbHandlerFn = Arc::new(move |ctx, db, any, dyn_msg| {
            require_admin_role(ctx)?;
            let st = st_base.with_db(Arc::clone(db));
            let (cid, tid) = extract_target_char_and_title(ctx, dyn_msg, &any.value)?;

            let was_equipped = {
                let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
                if let Some(owned) = data.owned_titles.get_mut(&cid) {
                    owned.remove(&tid);
                }
                if data.equipped_titles.get(&cid) == Some(&tid) {
                    data.equipped_titles.remove(&cid);
                    true
                } else {
                    false
                }
            };
            st.sync_to_db();

            queue_title_notice(
                &q_revoke,
                cid,
                pb::message("eve_public.cosmetic.character.title.api.RevokedNotice")
                    .set("title.uuid", id_to_uuid_bytes(tid).to_vec()),
                ctx.now_unix(),
                "RevokedNotice",
            );

            if was_equipped {
                queue_title_notice(
                    &q_revoke,
                    cid,
                    build_set_notice(cid, None),
                    ctx.now_unix(),
                    "SetNotice",
                );
            }

            let rsp_pkg = if any.normalized_type_name().starts_with("eve.") {
                "eve.cosmetic.character.title.api.admin.RevokeResponse"
            } else {
                "eve_public.cosmetic.character.title.api.admin.RevokeResponse"
            };

            pb::message(rsp_pkg)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        });
        router.register_db_handler(
            "eve_public.cosmetic.character.title.api.admin.RevokeRequest",
            Arc::clone(&revoke_handler),
        );
        router.register_db_handler(
            "eve.cosmetic.character.title.api.admin.RevokeRequest",
            revoke_handler,
        );
    }
}

#[cfg(test)]
#[path = "quasar_cosmetics_drafts_tests.rs"]
mod quasar_cosmetics_drafts_tests;

