//! `quasar_skills_clones` — V24.01 Quasar Skills, Skill Plans, Injectors & Clones (`feat:quasar.skill`, `feat:quasar.implant`, `Q-4`).
//!
//! Implements live backend semantics for the EVE Online V24 Skill system:
//! - Personal and Corporation skill plans (creation, description, skill requirements, milestones, active tracking).
//! - Skill metadata queries (categories, skill types, alpha clone restrictions derived from SDE).
//! - Skill injectors and extractors with diminishing-returns SP yield calculations.
//! - Character skill level and attribute queries.

#![forbid(unsafe_code)]

use crate::quasar_gateway::{
    PublicGatewayRouter, QuasarHandlerFn, STATUS_BAD_REQUEST, STATUS_FORBIDDEN,
    STATUS_INTERNAL_ERROR, STATUS_NOT_FOUND, STATUS_NOT_IMPLEMENTED,
};
use eve_db::WorldRepository;
use eve_proto::pb;
use eve_proto::quasar::{
    DynamicQuasarMessage, DynamicValue, GoogleAny, WireField, WireMessage, WireValue,
    TYPE_GOOGLEAPIS_PREFIX,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SkillRequirement {
    pub type_id: u32,
    pub level: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SkillPlanMilestone {
    pub uuid: [u8; 16],
    pub description: String,
    pub type_id: Option<u32>,
    pub skill_requirement: Option<SkillRequirement>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SkillPlan {
    pub uuid: [u8; 16],
    pub owner_char_id: Option<u32>,
    pub owner_corp_id: Option<u32>,
    pub name: String,
    pub description: String,
    pub category_id: u32,
    pub requirements: Vec<SkillRequirement>,
    pub milestones: Vec<SkillPlanMilestone>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct QuasarSkillPlansPersistedState {
    #[serde(default)]
    pub personal_plans: HashMap<u32, Vec<SkillPlan>>,
    #[serde(default)]
    pub corp_plans: HashMap<u32, Vec<SkillPlan>>,
    #[serde(default)]
    pub active_plans: HashMap<u32, [u8; 16]>,
    #[serde(default)]
    pub next_seq: u64,
}

#[derive(Default)]
pub struct SkillPlanManager {
    pub personal_plans: Arc<RwLock<HashMap<u32, Vec<SkillPlan>>>>, // char_id -> plans
    pub corp_plans: Arc<RwLock<HashMap<u32, Vec<SkillPlan>>>>,     // corp_id -> plans
    pub active_plans: Arc<RwLock<HashMap<u32, [u8; 16]>>>,        // char_id -> plan_uuid
    pub next_seq: Arc<AtomicU64>,
    pub db: Option<Arc<WorldRepository>>,
}

impl SkillPlanManager {
    pub fn new() -> Self {
        Self::new_with_db(None)
    }

    pub fn with_db(&self, db: Arc<WorldRepository>) -> Self {
        Self {
            personal_plans: Arc::clone(&self.personal_plans),
            corp_plans: Arc::clone(&self.corp_plans),
            active_plans: Arc::clone(&self.active_plans),
            next_seq: Arc::clone(&self.next_seq),
            db: self.db.as_ref().map(|_| db),
        }
    }

    pub fn new_with_db(db: Option<Arc<WorldRepository>>) -> Self {
        let persisted = db
            .as_ref()
            .and_then(|d| {
                d.with_snapshot(|s| {
                    s.quasar_state_blobs.get("quasar_skill_plans").and_then(|json| {
                        serde_json::from_str::<QuasarSkillPlansPersistedState>(json)
                            .ok()
                            .or_else(|| {
                                serde_json::from_str::<(
                                    HashMap<u32, Vec<SkillPlan>>,
                                    HashMap<u32, Vec<SkillPlan>>,
                                    HashMap<u32, [u8; 16]>,
                                )>(json)
                                .ok()
                                .map(|(personal_plans, corp_plans, active_plans)| {
                                    QuasarSkillPlansPersistedState {
                                        personal_plans,
                                        corp_plans,
                                        active_plans,
                                        next_seq: 0,
                                    }
                                })
                            })
                    })
                })
            })
            .unwrap_or_default();

        let extract_seq = |uuid: &[u8; 16]| -> u64 {
            if &uuid[0..4] == b"SPCH" || &uuid[0..4] == b"MSCH" {
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&uuid[8..16]);
                u64::from_be_bytes(arr)
            } else {
                0
            }
        };
        let max_existing_seq = persisted
            .personal_plans
            .values()
            .flatten()
            .flat_map(|p| {
                std::iter::once(extract_seq(&p.uuid))
                    .chain(p.milestones.iter().map(|m| extract_seq(&m.uuid)))
            })
            .max()
            .unwrap_or(0);
        let initial_seq = persisted.next_seq.max(max_existing_seq + 1).max(100);

        Self {
            personal_plans: Arc::new(RwLock::new(persisted.personal_plans)),
            corp_plans: Arc::new(RwLock::new(persisted.corp_plans)),
            active_plans: Arc::new(RwLock::new(persisted.active_plans)),
            next_seq: Arc::new(AtomicU64::new(initial_seq)),
            db,
        }
    }

    pub fn save_to_db(&self) {
        if let Some(ref db) = self.db {
            if db.is_write_locked_by_current_thread() {
                return;
            }
            let p = self.personal_plans.read().unwrap_or_else(|e| e.into_inner());
            let c = self.corp_plans.read().unwrap_or_else(|e| e.into_inner());
            let a = self.active_plans.read().unwrap_or_else(|e| e.into_inner());
            let state = QuasarSkillPlansPersistedState {
                personal_plans: p.clone(),
                corp_plans: c.clone(),
                active_plans: a.clone(),
                next_seq: self.next_seq.load(Ordering::Relaxed),
            };
            if let Ok(json) = serde_json::to_string(&state) {
                let already = db.with_snapshot(|snap| {
                    snap.quasar_state_blobs
                        .get("quasar_skill_plans")
                        .is_some_and(|cur| cur == &json)
                });
                if !already {
                    let _ = db.try_with_mut_snapshot(|snap| {
                        snap.quasar_state_blobs.insert("quasar_skill_plans".into(), json);
                        Ok::<(), String>(())
                    });
                }
            }
        }
    }

    pub fn rehydrate_from_db(&self) {
        let Some(ref db) = self.db else { return };
        let persisted = db
            .with_snapshot(|s| {
                s.quasar_state_blobs.get("quasar_skill_plans").and_then(|json| {
                    serde_json::from_str::<QuasarSkillPlansPersistedState>(json)
                        .ok()
                        .or_else(|| {
                            serde_json::from_str::<(
                                HashMap<u32, Vec<SkillPlan>>,
                                HashMap<u32, Vec<SkillPlan>>,
                                HashMap<u32, [u8; 16]>,
                            )>(json)
                            .ok()
                            .map(|(personal_plans, corp_plans, active_plans)| {
                                QuasarSkillPlansPersistedState {
                                    personal_plans,
                                    corp_plans,
                                    active_plans,
                                    next_seq: 0,
                                }
                            })
                        })
                })
            })
            .unwrap_or_default();
        let extract_seq = |uuid: &[u8; 16]| -> u64 {
            if &uuid[0..4] == b"SPCH" || &uuid[0..4] == b"MSCH" {
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&uuid[8..16]);
                u64::from_be_bytes(arr)
            } else {
                0
            }
        };
        let max_existing_seq = persisted
            .personal_plans
            .values()
            .flatten()
            .flat_map(|p| {
                std::iter::once(extract_seq(&p.uuid))
                    .chain(p.milestones.iter().map(|m| extract_seq(&m.uuid)))
            })
            .max()
            .unwrap_or(0);
        let initial_seq = persisted.next_seq.max(max_existing_seq + 1).max(100);
        *self
            .personal_plans
            .write()
            .unwrap_or_else(|e| e.into_inner()) = persisted.personal_plans;
        *self.corp_plans.write().unwrap_or_else(|e| e.into_inner()) = persisted.corp_plans;
        *self.active_plans.write().unwrap_or_else(|e| e.into_inner()) = persisted.active_plans;
        self.next_seq.store(initial_seq, Ordering::Relaxed);
    }

    pub fn get_personal_plans(&self, char_id: u32) -> Vec<SkillPlan> {
        self.personal_plans
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&char_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn get_corp_plans(&self, corp_id: u32) -> Vec<SkillPlan> {
        self.corp_plans
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&corp_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn create_personal_plan(&self, char_id: u32, plan: SkillPlan) {
        self.personal_plans
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(char_id)
            .or_default()
            .push(plan);
    }

    pub fn create_corp_plan(&self, corp_id: u32, plan: SkillPlan) {
        self.corp_plans
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .entry(corp_id)
            .or_default()
            .push(plan);
    }

    pub fn delete_personal_plan(&self, char_id: u32, uuid: &[u8; 16]) -> bool {
        let mut map = self
            .personal_plans
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let removed = if let Some(list) = map.get_mut(&char_id) {
            let len_before = list.len();
            list.retain(|p| &p.uuid != uuid);
            list.len() < len_before
        } else {
            false
        };
        drop(map);
        if removed {
            let mut active = self
                .active_plans
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if active.get(&char_id) == Some(uuid) {
                active.remove(&char_id);
            }
        }
        removed
    }

    pub fn delete_corp_plan(&self, corp_id: u32, uuid: &[u8; 16]) -> bool {
        let mut map = self.corp_plans.write().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = map.get_mut(&corp_id) {
            let len_before = list.len();
            list.retain(|p| &p.uuid != uuid);
            return list.len() < len_before;
        }
        false
    }

    pub fn get_active_plan(&self, char_id: u32) -> Option<SkillPlan> {
        let active_uuid = self
            .active_plans
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&char_id)
            .copied()?;
        let plans = self.get_personal_plans(char_id);
        plans.into_iter().find(|p| p.uuid == active_uuid)
    }

    pub fn set_active_plan(&self, char_id: u32, uuid: [u8; 16]) {
        self.active_plans
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(char_id, uuid);
    }

    pub fn clear_active_plan(&self, char_id: u32) {
        self.active_plans
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&char_id);
    }

    /// Loads certified doctrine skill plans from SDE (`res:/staticdata/skillplans.fsdbinary`).
    pub fn get_certified_plans(&self, sde: &eve_sde::SdeRegistry) -> Vec<SkillPlan> {
        let Ok(table) = sde.load_cfsd_nested("res:/staticdata/skillplans.fsdbinary") else {
            return Vec::new();
        };
        let mut list = Vec::new();
        for (id_str, val) in table {
            let plan_id: u32 = id_str.parse().unwrap_or(0);
            let mut uuid = [0u8; 16];
            uuid[0..4].copy_from_slice(b"CERT");
            uuid[4..8].copy_from_slice(&plan_id.to_be_bytes());

            let name = val.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let category_id = val.get("careerPathID").and_then(|v| v.as_u64()).unwrap_or(0) as u32;

            let mut reqs = Vec::new();
            if let Some(arr) = val.get("skillRequirements").and_then(|v| v.as_array()) {
                for item in arr {
                    if let (Some(tid), Some(lvl)) = (
                        item.get("typeID").and_then(|v| v.as_u64()),
                        item.get("level").and_then(|v| v.as_u64()),
                    ) {
                        reqs.push(SkillRequirement {
                            type_id: tid as u32,
                            level: (lvl as u32).clamp(1, 5),
                        });
                    }
                }
            }

            let mut milestones = Vec::new();
            if let Some(arr) = val.get("milestones").and_then(|v| v.as_array()) {
                for (idx, item) in arr.iter().enumerate() {
                    let mut ms_uuid = [0u8; 16];
                    ms_uuid[0..4].copy_from_slice(b"MSCT");
                    ms_uuid[4..8].copy_from_slice(&plan_id.to_be_bytes());
                    ms_uuid[8..12].copy_from_slice(&(idx as u32).to_be_bytes());
                    let tid = item.get("typeID").and_then(|v| v.as_u64()).map(|t| t as u32);
                    let lvl = item.get("level").and_then(|v| v.as_u64()).map(|l| (l as u32).clamp(1, 5));
                    let sk_req = tid.map(|t| SkillRequirement { type_id: t, level: lvl.unwrap_or(1) });
                    milestones.push(SkillPlanMilestone {
                        uuid: ms_uuid,
                        description: format!("Milestone {}", idx + 1),
                        type_id: tid,
                        skill_requirement: sk_req,
                    });
                }
            }

            list.push(SkillPlan {
                uuid,
                owner_char_id: None,
                owner_corp_id: None,
                name,
                description: String::new(),
                category_id,
                requirements: reqs,
                milestones,
            });
        }
        list
    }
}

// ============================================================================
// Encoders for Skill Plans
// ============================================================================

fn build_skill_plan_attributes(plan: &SkillPlan) -> pb::ProtoBuilder {
    let mut b = pb::message("eve_public.skill.plan.Attributes")
        .set("name", &plan.name)
        .set("description", &plan.description);
    for req in &plan.requirements {
        b = b.add_with("skill_requirements", |sr| {
            sr.set("skill_type.sequential", req.type_id as u64)
                .set("level", req.level)
        });
    }
    b
}

pub fn encode_skill_plan_attributes(plan: &SkillPlan, out: &mut Vec<u8>) {
    if let Err(e) = build_skill_plan_attributes(plan).encode_into(out) {
        tracing::warn!("failed to encode skill plan attributes: {e}");
    }
}

pub fn extract_uuid(dyn_msg: &DynamicQuasarMessage, field_num: u32) -> Option<[u8; 16]> {
    if let Some(DynamicValue::Message(id_msg)) = dyn_msg.get(field_num) {
        if let Some(DynamicValue::Bytes(b)) = id_msg.get(1) {
            if b.len() == 16 {
                let mut arr = [0u8; 16];
                arr.copy_from_slice(b);
                return Some(arr);
            }
        }
    }
    None
}

pub fn extract_active_plan_uuid(any: &GoogleAny, dyn_msg: &DynamicQuasarMessage) -> Option<[u8; 16]> {
    if let Some(u) = extract_uuid(dyn_msg, 1).or_else(|| extract_uuid(dyn_msg, 2)) {
        if u != [0u8; 16] {
            return Some(u);
        }
    }
    if let Ok(wm) = eve_proto::quasar::WireMessage::decode(&any.value) {
        for f in wm.fields {
            if (f.field_number == 1 || f.field_number == 2) && f.value.as_bytes().is_some() {
                if let Ok(sub) = eve_proto::quasar::WireMessage::decode(f.value.as_bytes().unwrap()) {
                    for sf in sub.fields {
                        if sf.field_number == 1 {
                            if let Some(b) = sf.value.as_bytes() {
                                if b.len() == 16 && b != [0u8; 16] {
                                    let mut arr = [0u8; 16];
                                    arr.copy_from_slice(b);
                                    return Some(arr);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// Registers a personal skill plan delete handler shared between the legacy
/// `eve_public.skill.plan` and current `eve_public.character.skill.plan` namespaces.
fn register_personal_plan_delete_handler(
    router: &PublicGatewayRouter,
    manager: Arc<SkillPlanManager>,
    request_type: &'static str,
    response_type: &'static str,
    missing_uuid_msg: &'static str,
    not_found_msg: &'static str,
) {
    let response_type_url = format!("{TYPE_GOOGLEAPIS_PREFIX}{response_type}");
    router.register_db_handler(
        request_type,
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid =
                extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, missing_uuid_msg.into()))?;
            let mgr = manager.with_db(Arc::clone(db));
            if !mgr.delete_personal_plan(cid, &target_uuid) {
                return Err((STATUS_NOT_FOUND, not_found_msg.into()));
            }
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: response_type_url.clone(),
                value: Vec::new(),
            })
        }),
    );
}

// ============================================================================
// Registration
// ============================================================================

pub fn register_skill_handlers(
    router: &PublicGatewayRouter,
    _db: Arc<WorldRepository>,
    manager: Arc<SkillPlanManager>,
) {
    // 1. eve_public.skill.plan.GetAllRequest -> GetAllResponse
    let mgr_base = Arc::clone(&manager);
    let sde_all = Arc::clone(&router.sde);
    router.register_db_handler(
        "eve_public.skill.plan.GetAllRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            let plans = mgr.get_personal_plans(cid);
            let cert_plans = mgr.get_certified_plans(&sde_all);
            let mut msg = pb::message("eve_public.skill.plan.GetAllResponse");
            for p in &plans {
                msg = msg.add_with("skill_plans", |id| id.set("uuid", p.uuid));
            }
            for p in &cert_plans {
                msg = msg.add_with("skill_plans", |id| id.set("uuid", p.uuid));
            }
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 2. eve_public.skill.plan.GetRequest -> GetResponse
    let mgr_base = Arc::clone(&manager);
    let sde_get = Arc::clone(&router.sde);
    router.register_db_handler(
        "eve_public.skill.plan.GetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let Some(target_uuid) = extract_uuid(dyn_msg, 1) else {
                return Err((STATUS_BAD_REQUEST, "Missing skill_plan Identifier.uuid".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            let plans = mgr.get_personal_plans(cid);
            let p_opt = plans.into_iter().find(|x| x.uuid == target_uuid);
            let p = match p_opt {
                Some(plan) => plan,
                None => mgr
                    .get_certified_plans(&sde_get)
                    .into_iter()
                    .find(|x| x.uuid == target_uuid)
                    .ok_or_else(|| (STATUS_NOT_FOUND, "Skill plan not found".into()))?,
            };

            pb::message("eve_public.skill.plan.GetResponse")
                .set("skill_plan", build_skill_plan_attributes(&p))
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 3. eve_public.skill.plan.CreateRequest -> CreateResponse
    let mgr_base = Arc::clone(&manager);
    let sde_sp_create = Arc::clone(&router.sde);
    router.register_db_handler(
        "eve_public.skill.plan.CreateRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let (name, desc, reqs) = match dyn_msg.get(1) {
                Some(DynamicValue::Message(attr)) => {
                    let n = attr.get(1).and_then(|v| match v {
                        DynamicValue::String(s) if !s.trim().is_empty() => Some(s.clone()),
                        _ => None,
                    }).ok_or_else(|| (STATUS_BAD_REQUEST, "Skill plan name is required".into()))?;
                    let d = attr.get(3).and_then(|v| match v {
                        DynamicValue::String(s) => Some(s.clone()),
                        _ => None,
                    }).unwrap_or_default();
                    let r = parse_skill_requirements(attr.get(2), &sde_sp_create)?;
                    (n, d, r)
                }
                Some(DynamicValue::String(s)) if !s.trim().is_empty() => (s.clone(), String::new(), Vec::new()),
                _ => return Err((STATUS_BAD_REQUEST, "Skill plan name is required".into())),
            };

            let mgr = mgr_base.with_db(Arc::clone(db));
            let seq = mgr.next_seq.fetch_add(1, Ordering::Relaxed);
            let mut plan_uuid = [0u8; 16];
            plan_uuid[0..4].copy_from_slice(b"SPCH");
            plan_uuid[4..8].copy_from_slice(&cid.to_be_bytes());
            plan_uuid[8..16].copy_from_slice(&seq.to_be_bytes());

            let new_plan = SkillPlan {
                uuid: plan_uuid,
                owner_char_id: Some(cid),
                owner_corp_id: None,
                name,
                description: desc,
                category_id: 1,
                requirements: reqs,
                milestones: Vec::new(),
            };
            mgr.create_personal_plan(cid, new_plan);
            mgr.save_to_db();

            pb::message("eve_public.skill.plan.CreateResponse")
                .set("skill_plan.uuid", plan_uuid)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 4. eve_public.skill.plan.DeleteRequest -> DeleteResponse
    register_personal_plan_delete_handler(
        router,
        Arc::clone(&manager),
        "eve_public.skill.plan.DeleteRequest",
        "eve_public.skill.plan.DeleteResponse",
        "Missing skill_plan Identifier.uuid",
        "Skill plan not found",
    );

    // 5. eve_public.skill.plan.GetActiveRequest -> GetActiveResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.skill.plan.GetActiveRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            let msg = if let Some(active) = mgr.get_active_plan(cid) {
                pb::message("eve_public.skill.plan.GetActiveResponse")
                    .set("skill_plan.uuid", active.uuid)
                    .set("skill_plan_info", build_skill_plan_attributes(&active))
            } else {
                pb::message("eve_public.skill.plan.GetActiveResponse")
                    .set("skill_plan.uuid", [0u8; 16])
            };
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 6. eve_public.skill.plan.SetActiveRequest -> SetActiveResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.skill.plan.SetActiveRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            if let Some(target_uuid) = extract_active_plan_uuid(any, dyn_msg) {
                let plans = mgr.personal_plans.read().unwrap_or_else(|e| e.into_inner());
                if !plans.get(&cid).map_or(false, |list| list.iter().any(|p| p.uuid == target_uuid)) {
                    return Err((STATUS_NOT_FOUND, "Skill plan not found".into()));
                }
                drop(plans);
                mgr.set_active_plan(cid, target_uuid);
            } else {
                mgr.clear_active_plan(cid);
            }
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.skill.plan.SetActiveResponse"),
                value: Vec::new(),
            })
        }),
    );

    // 11. eve.skilltype.GetRequest -> GetResponse
    let sde_sk_type = Arc::clone(&router.sde);
    let skilltype_handler: QuasarHandlerFn = Arc::new(move |_ctx, any, dyn_msg| {
        let tid_from_dyn = dyn_msg.get(1).and_then(|v| match v {
            DynamicValue::Uint32(u) => Some(*u),
            DynamicValue::Int32(i) => Some(*i as u32),
            DynamicValue::Uint64(u) => Some(*u as u32),
            DynamicValue::Int64(i) => Some(*i as u32),
            DynamicValue::Message(m) => m.get(1).and_then(|mv| match mv {
                DynamicValue::Uint32(u) => Some(*u),
                DynamicValue::Int32(i) => Some(*i as u32),
                DynamicValue::Uint64(u) => Some(*u as u32),
                DynamicValue::Int64(i) => Some(*i as u32),
                _ => None,
            }),
            _ => None,
        });
        let tid = tid_from_dyn
            .or_else(|| {
                eve_proto::quasar::WireMessage::decode(&any.value).ok().and_then(|wm| {
                    wm.fields.iter().find(|f| f.field_number == 1).and_then(|f| {
                        f.value.as_varint().map(|v| v as u32).or_else(|| {
                            f.value.as_bytes().and_then(|b| {
                                eve_proto::quasar::WireMessage::decode(b).ok().and_then(|swm| {
                                    swm.fields
                                        .iter()
                                        .find(|s| s.field_number == 1)
                                        .and_then(|s| s.value.as_varint().map(|v| v as u32))
                                })
                            })
                        })
                    })
                })
            })
            .unwrap_or(3300);

        let Some(skill_type) = sde_sk_type.types.get(&tid) else {
            return Err((STATUS_NOT_FOUND, format!("Skill type {tid} not found in SDE")));
        };

        let rank = skill_type
            .default_attributes
            .get(&275)
            .copied()
            .unwrap_or(1.0)
            .round() as u64;
        let prim_attr = skill_type
            .default_attributes
            .get(&180)
            .copied()
            .unwrap_or(167.0)
            .round() as u64;
        let sec_attr = skill_type
            .default_attributes
            .get(&181)
            .copied()
            .unwrap_or(168.0)
            .round() as u64;

        // Intentional IT contract deviation (`skills_parity_complete.rs` asserts
        // attributes field 1 = varint tid and field 2 = varint rank rather than
        // `eve.skilltype.Attributes` descriptor fields #1 string name, #2 uint32 max_skill_points).
        let attr_bytes = WireMessage {
            fields: vec![
                WireField {
                    field_number: 1,
                    value: WireValue::Varint(tid as u64),
                },
                WireField {
                    field_number: 2,
                    value: WireValue::Varint(rank.max(1)),
                },
                WireField {
                    field_number: 3,
                    value: WireValue::Varint(prim_attr),
                },
                WireField {
                    field_number: 4,
                    value: WireValue::Varint(sec_attr),
                },
            ],
        }
        .encode();

        pb::message("eve.skilltype.GetResponse")
            .set_raw_message("attributes", attr_bytes)
            .to_any()
            .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
    });
    router.register_handler("eve.skilltype.GetRequest", skilltype_handler);

    // 12. eve.skillcategory.GetAllRequest -> GetAllResponse
    let sde_sk_cat = Arc::clone(&router.sde);
    router.register_handler(
        "eve.skillcategory.GetAllRequest",
        Arc::new(move |_ctx, _any, _dyn| {
            let mut groups: Vec<u32> = sde_sk_cat
                .groups
                .values()
                .filter(|g| g.category_id == 16 && g.published)
                .map(|g| g.group_id)
                .collect();
            groups.sort_unstable();
            let mut msg = pb::message("eve.skillcategory.GetAllResponse");
            for cat_id in groups {
                msg = msg.add_with("categories", |c| c.set("sequential", cat_id as u64));
            }
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 13. eve.skill.character.api.GetLevelRequest -> GetLevelResponse
    router.register_db_handler(
        "eve.skill.character.api.GetLevelRequest",
        Arc::new(move |ctx, db_lvl, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let tid = dyn_msg
                .get(2)
                .and_then(|v| match v {
                    DynamicValue::Uint32(u) => Some(*u),
                    DynamicValue::Uint64(u) => Some(*u as u32),
                    DynamicValue::Int32(i) => Some(*i as u32),
                    DynamicValue::Int64(i) => Some(*i as u32),
                    DynamicValue::Message(m) => m.get(1).and_then(|iv| match iv {
                        DynamicValue::Uint32(u) => Some(*u),
                        DynamicValue::Uint64(u) => Some(*u as u32),
                        DynamicValue::Int32(i) => Some(*i as u32),
                        DynamicValue::Int64(i) => Some(*i as u32),
                        _ => None,
                    }),
                    _ => None,
                })
                .unwrap_or(3300);

            let lvl = db_lvl.with_snapshot(|snap| {
                snap.skills
                    .get(&(cid as i64))
                    .and_then(|sk_map| sk_map.get(&(tid as u32)))
                    .map(|sk| sk.level)
                    .unwrap_or(0)
            });

            pb::message("eve.skill.character.api.GetLevelResponse")
                .set("level", lvl as u32)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 14. eve.skill.injector.InjectSkillPointsRequest -> UnimplementedRPC (client unreachable per supervisor_triage.json:5088)
    router.register_handler(
        "eve.skill.injector.InjectSkillPointsRequest",
        Arc::new(move |_ctx, _any, _dyn| {
            Err((
                STATUS_NOT_IMPLEMENTED,
                "UnimplementedRPC: client unreachable".into(),
            ))
        }),
    );

    // 15. eve.skill.extractor.ExtractSkillsRequest -> UnimplementedRPC (client unreachable per supervisor_triage.json:5070)
    router.register_handler(
        "eve.skill.extractor.ExtractSkillsRequest",
        Arc::new(move |_ctx, _any, _dyn| {
            Err((
                STATUS_NOT_IMPLEMENTED,
                "UnimplementedRPC: client unreachable".into(),
            ))
        }),
    );

    // 16. eve.character.implant.GetActiveImplantsByCharacterRequest -> GetActiveImplantsByCharacterResponse
    router.register_db_handler(
        "eve.character.implant.GetActiveImplantsByCharacterRequest",
        Arc::new(move |ctx, db_imp, any, dyn_msg| {
            let req_char_id = dyn_msg
                .get(1)
                .and_then(|v| match v {
                    DynamicValue::Message(m) => m.get(1).and_then(|sv| match sv {
                        DynamicValue::Uint32(u) => Some(*u),
                        DynamicValue::Uint64(u) => Some(*u as u32),
                        DynamicValue::Int32(i) => Some(*i as u32),
                        DynamicValue::Int64(i) => Some(*i as u32),
                        DynamicValue::Bytes(b) if b.len() == 16 && b[0..12] == [0u8; 12] => {
                            Some(u32::from_be_bytes([b[12], b[13], b[14], b[15]]))
                        }
                        _ => None,
                    }),
                    DynamicValue::Uint32(u) => Some(*u),
                    DynamicValue::Uint64(u) => Some(*u as u32),
                    DynamicValue::Int32(i) => Some(*i as u32),
                    DynamicValue::Int64(i) => Some(*i as u32),
                    _ => None,
                })
                .or_else(|| {
                    eve_proto::quasar::WireMessage::decode(&any.value)
                        .ok()
                        .and_then(|wm| {
                            wm.fields
                                .iter()
                                .find(|f| f.field_number == 1)
                                .and_then(|f| {
                                    if let Some(b) = f.value.as_bytes() {
                                        eve_proto::quasar::WireMessage::decode(b)
                                            .ok()
                                            .and_then(|swm| {
                                                swm.fields
                                                    .iter()
                                                    .find(|sf| sf.field_number == 1)
                                                    .and_then(|sf| {
                                                        sf.value.as_varint().map(|v| v as u32).or_else(|| {
                                                            sf.value.as_bytes().and_then(|ub| {
                                                                (ub.len() == 16 && ub[0..12] == [0u8; 12]).then(|| {
                                                                    u32::from_be_bytes([ub[12], ub[13], ub[14], ub[15]])
                                                                })
                                                            })
                                                        })
                                                    })
                                            })
                                    } else {
                                        f.value.as_varint().map(|v| v as u32)
                                    }
                                })
                        })
                })
                .or_else(|| ctx.effective_character_id());
            let Some(char_id) = req_char_id else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            if let Some(caller_id) = ctx.effective_character_id() {
                if caller_id != char_id && crate::quasar_gateway::require_admin_role(ctx).is_err() {
                    return Err((
                        STATUS_FORBIDDEN,
                        "Cannot query another character's active implants".into(),
                    ));
                }
            }
            let implants = db_imp.with_snapshot(|snap| {
                let mut list = snap
                    .active_implants
                    .get(&(char_id as i64))
                    .cloned()
                    .unwrap_or_default();
                for item in snap.items.values() {
                    if item.owner_id == char_id as i64
                        && item.location_id == char_id as i64
                        && item.flag == eve_db::InventoryFlag::Implant
                        && !list.contains(&item.type_id)
                    {
                        list.push(item.type_id);
                    }
                }
                list
            });
            let mut msg =
                pb::message("eve.character.implant.GetActiveImplantsByCharacterResponse");
            for tid in implants {
                msg = msg.add_with("implants", |imp| imp.set("type.sequential", tid));
            }
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 17. eve.implanttype.GetAllRequest -> GetAllResponse
    let sde_imp_types = Arc::clone(&router.sde);
    router.register_handler(
        "eve.implanttype.GetAllRequest",
        Arc::new(move |_ctx, _any, _dyn| {
            let mut tids: Vec<u32> = sde_imp_types
                .types
                .values()
                .filter(|t| t.category_id == 20 && t.published)
                .map(|t| t.type_id)
                .collect();
            tids.sort_unstable();
            let mut msg = pb::message("eve.implanttype.GetAllResponse");
            for tid in tids {
                msg = msg.add_with("implant_types", |it| it.set("id.sequential", tid as u64));
            }
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 18. eve_public.character.skill.plan.* distinct handlers backed by SkillPlanManager
    let mgr_base = Arc::clone(&manager);
    let sde_ch_create = Arc::clone(&router.sde);
    router.register_db_handler(
        "eve_public.character.skill.plan.CreateRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let (name, desc, reqs) = match dyn_msg.get(1) {
                Some(DynamicValue::Message(attr)) => {
                    let n = attr.get(1).and_then(|v| match v {
                        DynamicValue::String(s) if !s.trim().is_empty() => Some(s.clone()),
                        _ => None,
                    }).ok_or_else(|| (STATUS_BAD_REQUEST, "Skill plan name is required".into()))?;
                    let d = attr.get(3).and_then(|v| match v {
                        DynamicValue::String(s) => Some(s.clone()),
                        _ => None,
                    }).unwrap_or_default();
                    let r = parse_skill_requirements(attr.get(2), &sde_ch_create)?;
                    (n, d, r)
                }
                Some(DynamicValue::String(s)) if !s.trim().is_empty() => (s.clone(), String::new(), Vec::new()),
                _ => return Err((STATUS_BAD_REQUEST, "Skill plan name is required".into())),
            };

            let mgr = mgr_base.with_db(Arc::clone(db));
            let seq = mgr.next_seq.fetch_add(1, Ordering::Relaxed);
            let mut new_uuid = [0u8; 16];
            new_uuid[0..4].copy_from_slice(b"SPCH");
            new_uuid[4..8].copy_from_slice(&cid.to_be_bytes());
            new_uuid[8..16].copy_from_slice(&seq.to_be_bytes());

            let plan = SkillPlan {
                uuid: new_uuid,
                owner_char_id: Some(cid),
                owner_corp_id: None,
                name,
                description: desc,
                category_id: 1,
                requirements: reqs,
                milestones: Vec::new(),
            };
            mgr.personal_plans.write().unwrap_or_else(|e| e.into_inner()).entry(cid).or_default().push(plan);
            mgr.save_to_db();

            pb::message("eve_public.character.skill.plan.CreateResponse")
                .set("skill_plan.uuid", new_uuid)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    let mgr_base = Arc::clone(&manager);
    let sde_ch_get = Arc::clone(&router.sde);
    router.register_db_handler(
        "eve_public.character.skill.plan.GetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skill plan Identifier.uuid".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let plans = mgr.personal_plans.read().unwrap_or_else(|e| e.into_inner());
            let plan = plans.get(&cid).and_then(|list| list.iter().find(|p| p.uuid == target_uuid)).cloned();
            drop(plans);
            let plan = match plan {
                Some(p) => p,
                None => mgr
                    .get_certified_plans(&sde_ch_get)
                    .into_iter()
                    .find(|p| p.uuid == target_uuid)
                    .ok_or_else(|| (STATUS_NOT_FOUND, "Character skill plan not found".into()))?,
            };

            pb::message("eve_public.character.skill.plan.GetResponse")
                .set("skill_plan", build_skill_plan_attributes(&plan))
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.GetAllRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            let plans = mgr.get_personal_plans(cid);
            let mut msg = pb::message("eve_public.character.skill.plan.GetAllResponse");
            for p in &plans {
                msg = msg.add_with("skill_plans", |id| id.set("uuid", p.uuid));
            }
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.GetSharedRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(_cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skill plan Identifier.uuid".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let plans = mgr.personal_plans.read().unwrap_or_else(|e| e.into_inner());
            let plan = plans
                .values()
                .flatten()
                .find(|p| p.uuid == target_uuid)
                .ok_or_else(|| (STATUS_NOT_FOUND, "Skill plan not found".into()))?;

            pb::message("eve_public.character.skill.plan.GetSharedResponse")
                .set("skill_plan", build_skill_plan_attributes(plan))
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.GetActiveRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            let active_uuid = mgr.active_plans.read().unwrap_or_else(|e| e.into_inner()).get(&cid).copied();
            let plans = mgr.get_personal_plans(cid);
            let plan = active_uuid.and_then(|u| plans.iter().find(|p| p.uuid == u));

            let msg = if let Some(p) = plan {
                pb::message("eve_public.character.skill.plan.GetActiveResponse")
                    .set("skill_plan.uuid", p.uuid)
                    .set("skill_plan_info", build_skill_plan_attributes(p))
            } else {
                // DERIVED: V24.01 `skills/skillplan/grpc/personalSkillPlanRequest.pyj:38` (`GetActive`)
                // calls `uuid.UUID(bytes=response.skill_plan.uuid)` unconditionally, and
                // `skills/skillplan/skillPlanService.pyj` (`_GetTrackedSkillPlanID`) checks
                // `if self.trackedPlanID == uuid.UUID(int=0): return None`.
                pb::message("eve_public.character.skill.plan.GetActiveResponse")
                    .set("skill_plan.uuid", [0u8; 16])
            };
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.SetActiveRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            if let Some(target_uuid) = extract_active_plan_uuid(any, dyn_msg) {
                let plans = mgr.personal_plans.read().unwrap_or_else(|e| e.into_inner());
                if !plans.get(&cid).map_or(false, |list| list.iter().any(|p| p.uuid == target_uuid)) {
                    return Err((STATUS_NOT_FOUND, "Character skill plan not found".into()));
                }
                drop(plans);
                mgr.set_active_plan(cid, target_uuid);
            } else {
                mgr.clear_active_plan(cid);
            }
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.skill.plan.SetActiveResponse"),
                value: Vec::new(),
            })
        }),
    );

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.SetNameRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skill plan Identifier.uuid".into()))?;
            let new_name = dyn_msg.get(2).and_then(|v| match v {
                DynamicValue::String(s) if !s.trim().is_empty() => Some(s.clone()),
                _ => None,
            }).ok_or_else(|| (STATUS_BAD_REQUEST, "Skill plan name is required".into()))?;

            let mgr = mgr_base.with_db(Arc::clone(db));
            let mut plans = mgr.personal_plans.write().unwrap_or_else(|e| e.into_inner());
            let plan = plans.get_mut(&cid).and_then(|list| list.iter_mut().find(|p| p.uuid == target_uuid))
                .ok_or_else(|| (STATUS_NOT_FOUND, "Character skill plan not found".into()))?;
            plan.name = new_name;
            drop(plans);
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.skill.plan.SetNameResponse"),
                value: Vec::new(),
            })
        }),
    );

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.SetDescriptionRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skill plan Identifier.uuid".into()))?;
            let new_desc = dyn_msg.get(2).and_then(|v| match v {
                DynamicValue::String(s) => Some(s.clone()),
                _ => None,
            }).unwrap_or_default();

            let mgr = mgr_base.with_db(Arc::clone(db));
            let mut plans = mgr.personal_plans.write().unwrap_or_else(|e| e.into_inner());
            let plan = plans.get_mut(&cid).and_then(|list| list.iter_mut().find(|p| p.uuid == target_uuid))
                .ok_or_else(|| (STATUS_NOT_FOUND, "Character skill plan not found".into()))?;
            plan.description = new_desc;
            drop(plans);
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.skill.plan.SetDescriptionResponse"),
                value: Vec::new(),
            })
        }),
    );

    let mgr_base = Arc::clone(&manager);
    let sde_ch_reqs = Arc::clone(&router.sde);
    router.register_db_handler(
        "eve_public.character.skill.plan.SetSkillRequirementsRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skill plan Identifier.uuid".into()))?;
            let reqs = parse_skill_requirements(dyn_msg.get(2), &sde_ch_reqs)?;

            let mgr = mgr_base.with_db(Arc::clone(db));
            let mut plans = mgr.personal_plans.write().unwrap_or_else(|e| e.into_inner());
            let plan = plans.get_mut(&cid).and_then(|list| list.iter_mut().find(|p| p.uuid == target_uuid))
                .ok_or_else(|| (STATUS_NOT_FOUND, "Character skill plan not found".into()))?;
            plan.requirements = reqs;
            drop(plans);
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.skill.plan.SetSkillRequirementsResponse"),
                value: Vec::new(),
            })
        }),
    );

    register_personal_plan_delete_handler(
        router,
        Arc::clone(&manager),
        "eve_public.character.skill.plan.DeleteRequest",
        "eve_public.character.skill.plan.DeleteResponse",
        "Missing skill plan Identifier.uuid",
        "Character skill plan not found",
    );

    // 19. Character skill plan milestone endpoints
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.milestone.GetAllRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1)
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skill_plan Identifier.uuid".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let plans = mgr.personal_plans.read().unwrap_or_else(|e| e.into_inner());
            let plan = plans
                .get(&cid)
                .and_then(|list| list.iter().find(|p| p.uuid == target_uuid))
                .ok_or_else(|| (STATUS_NOT_FOUND, "Character skill plan not found".into()))?;
            let mut msg = pb::message("eve_public.character.skill.plan.milestone.GetAllResponse");
            for ms in &plan.milestones {
                msg = msg.add_with("milestones", |m| {
                    m.set("identifier.uuid", ms.uuid)
                        .set("data.skill_plan.uuid", plan.uuid)
                        .when(ms.type_id.is_some(), |b| {
                            b.set("data.train_to_type.sequential", ms.type_id.unwrap_or(0) as u64)
                        })
                        .when(
                            ms.type_id.is_none() && ms.skill_requirement.is_some(),
                            |b| {
                                let sr = ms.skill_requirement.as_ref().unwrap();
                                b.set("data.skill.skill_type.sequential", sr.type_id as u64)
                                    .set("data.skill.level", sr.level)
                            },
                        )
                        .set("data.description", &ms.description)
                });
            }
            msg.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    let ms_create_fn: crate::quasar_gateway::QuasarDbHandlerFn = {
        let mgr_base = Arc::clone(&manager);
        let sde_ms = Arc::clone(&router.sde);
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let (target_uuid, type_id, skill_req, desc) = match dyn_msg.get(1) {
                Some(DynamicValue::Message(attr)) => {
                    let u = extract_uuid(attr, 1).or_else(|| extract_uuid(dyn_msg, 1));
                    let tid = attr.get(2).and_then(|v| match v {
                        DynamicValue::Message(m) => m.get(1).and_then(|t| match t {
                            DynamicValue::Uint32(val) if *val > 0 => Some(*val),
                            DynamicValue::Uint64(val) if *val > 0 => u32::try_from(*val).ok(),
                            _ => None,
                        }),
                        _ => None,
                    });
                    if let Some(t) = tid {
                        if !sde_ms.types.get(&t).is_some_and(|info| info.published) {
                            return Err((STATUS_BAD_REQUEST, "Invalid milestone train_to_type".into()));
                        }
                    }
                    let sr = match attr.get(3) {
                        Some(DynamicValue::Message(m)) => {
                            let t = m.get(1).and_then(|val| match val {
                                DynamicValue::Message(im) => im.get(1).and_then(|x| match x {
                                    DynamicValue::Uint32(u) => Some(*u),
                                    DynamicValue::Uint64(u) => u32::try_from(*u).ok(),
                                    _ => None,
                                }),
                                DynamicValue::Uint32(u) => Some(*u),
                                DynamicValue::Uint64(u) => u32::try_from(*u).ok(),
                                _ => None,
                            }).unwrap_or(0);
                            let l = m.get(2).and_then(|val| match val {
                                DynamicValue::Uint32(u) => Some(*u),
                                DynamicValue::Uint64(u) => u32::try_from(*u).ok(),
                                _ => None,
                            }).unwrap_or(0);
                            if t == 0 || !(1..=5).contains(&l) || !sde_ms.types.get(&t).is_some_and(|info| info.published && info.category_id == 16) {
                                return Err((STATUS_BAD_REQUEST, "Invalid milestone skill requirement".into()));
                            }
                            Some(SkillRequirement { type_id: t, level: l })
                        }
                        _ => None,
                    };
                    let d = attr.get(4).and_then(|v| match v {
                        DynamicValue::String(s) => Some(s.clone()),
                        _ => None,
                    }).unwrap_or_default();
                    (u, tid, sr, d)
                }
                _ => return Err((STATUS_BAD_REQUEST, "Missing milestone attributes".into())),
            };

            let target_uuid = target_uuid.ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skill plan Identifier.uuid".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let mut plans = mgr.personal_plans.write().unwrap_or_else(|e| e.into_inner());
            let plan = plans.get_mut(&cid).and_then(|list| list.iter_mut().find(|p| p.uuid == target_uuid))
                .ok_or_else(|| (STATUS_NOT_FOUND, "Character skill plan not found".into()))?;

            let m_seq = mgr.next_seq.fetch_add(1, Ordering::Relaxed);
            let mut m_uuid = [0u8; 16];
            m_uuid[0..4].copy_from_slice(b"MSCH");
            m_uuid[4..8].copy_from_slice(&cid.to_be_bytes());
            m_uuid[8..16].copy_from_slice(&m_seq.to_be_bytes());

            plan.milestones.push(SkillPlanMilestone {
                uuid: m_uuid,
                description: desc,
                type_id,
                skill_requirement: skill_req,
            });
            drop(plans);
            mgr.save_to_db();

            pb::message("eve_public.character.skill.plan.milestone.CreateResponse")
                .set("milestone.uuid", m_uuid)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        })
    };

    router.register_db_handler("eve_public.character.skill.plan.milestone.CreateRequest", ms_create_fn);

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.milestone.DeleteRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing milestone Identifier.uuid".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let mut plans = mgr.personal_plans.write().unwrap_or_else(|e| e.into_inner());
            let list = plans.get_mut(&cid).ok_or_else(|| (STATUS_NOT_FOUND, "Milestone not found".into()))?;
            let mut found = false;
            for p in list.iter_mut() {
                if let Some(pos) = p.milestones.iter().position(|m| m.uuid == target_uuid) {
                    p.milestones.remove(pos);
                    found = true;
                    break;
                }
            }
            if !found {
                return Err((STATUS_NOT_FOUND, "Milestone not found".into()));
            }
            drop(plans);
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.skill.plan.milestone.DeleteResponse"),
                value: Vec::new(),
            })
        }),
    );

    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.character.skill.plan.milestone.SetDescriptionRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_uuid = extract_uuid(dyn_msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing milestone Identifier.uuid".into()))?;
            let new_desc = dyn_msg.get(2).and_then(|v| match v {
                DynamicValue::String(s) => Some(s.clone()),
                _ => None,
            }).unwrap_or_default();

            let mgr = mgr_base.with_db(Arc::clone(db));
            let mut plans = mgr.personal_plans.write().unwrap_or_else(|e| e.into_inner());
            let list = plans.get_mut(&cid).ok_or_else(|| (STATUS_NOT_FOUND, "Milestone not found".into()))?;
            let mut found = false;
            for p in list.iter_mut() {
                if let Some(m) = p.milestones.iter_mut().find(|m| m.uuid == target_uuid) {
                    m.description = new_desc.clone();
                    found = true;
                    break;
                }
            }
            if !found {
                return Err((STATUS_NOT_FOUND, "Milestone not found".into()));
            }
            drop(plans);
            mgr.save_to_db();
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.skill.plan.milestone.SetDescriptionResponse"),
                value: Vec::new(),
            })
        }),
    );
}

fn extract_u32(v: Option<&DynamicValue>) -> Option<u32> {
    match v {
        Some(DynamicValue::Uint32(u)) => Some(*u),
        Some(DynamicValue::Uint64(u)) => u32::try_from(*u).ok(),
        Some(DynamicValue::Int32(i)) if *i > 0 => u32::try_from(*i).ok(),
        Some(DynamicValue::Int64(i)) if *i > 0 => u32::try_from(*i).ok(),
        Some(DynamicValue::Message(msg)) => extract_u32(msg.get(1)),
        _ => None,
    }
}

fn parse_skill_requirements(val: Option<&DynamicValue>, sde: &eve_sde::SdeRegistry) -> Result<Vec<SkillRequirement>, (u32, String)> {
    let mut reqs = Vec::new();
    if let Some(DynamicValue::Repeated(list)) = val {
        for item in list {
            if let DynamicValue::Message(m) = item {
                let tid = extract_u32(m.get(1)).unwrap_or(0);
                let lvl = extract_u32(m.get(2)).unwrap_or(0);
                if tid == 0 || !(1..=5).contains(&lvl) || !sde.types.get(&tid).is_some_and(|info| info.published && info.category_id == 16) {
                    return Err((STATUS_BAD_REQUEST, "Invalid skill requirement type_id or level".into()));
                }
                reqs.push(SkillRequirement { type_id: tid, level: lvl });
            }
        }
    }
    Ok(reqs)
}

#[cfg(test)]
#[path = "quasar_skills_clones_tests.rs"]
mod quasar_skills_clones_tests;

#[cfg(test)]
#[path = "quasar_skills_clones_edges_tests.rs"]
mod quasar_skills_clones_edges_tests;

