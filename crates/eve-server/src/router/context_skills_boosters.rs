//! Pure snapshot, SDE, skill-queue, booster, and brain-update helpers for `router::context` (`#1682`).
//!
//! Every function here operates strictly on `eve_db`, `eve_sde`, `eve_proto`, and `router`
//! (`runtime` layer) with zero upward `services/` or `domain/` dependencies.

#![forbid(unsafe_code)]

use crate::router::binding::binding_helpers::alpha_skill_cap_for_character;
use crate::router::notify_registry::OnServerBrainUpdated;
use crate::router::{NotificationTarget, ServerContext};
use eve_db::clock::WallFileTime;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldStateSnapshot};
use eve_proto::PyRep;
use eve_sde::{SdeRegistry, TypeId};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Active Combat Booster Constants & Snapshot Queries
// ---------------------------------------------------------------------------

/// Dynamic attribute key storing a consumed booster's duration in seconds.
pub const DYN_ATTR_BOOSTER_DURATION_SECS: u16 = 9900;
/// Dynamic attribute key storing a consumed booster's Unix expiration timestamp.
pub const DYN_ATTR_BOOSTER_EXPIRY_UNIX: u16 = 9901;
/// Dynamic attribute key marking that a consumed booster's side effects were rolled.
pub const DYN_ATTR_BOOSTER_ROLLED_FLAG: u16 = 9902;
/// Base dynamic attribute key for up to 10 rolled booster side-effect IDs (`9910..=9919`).
pub const DYN_ATTR_BOOSTER_SIDE_EFFECT_BASE: u16 = 9910;

/// Returns active combat booster `type_id`s and their rolled side-effect `effect_id`s from `snap`.
pub(crate) fn active_combat_boosters_in_snap(
    snap: &WorldStateSnapshot,
    char_id: i64,
    now_unix: u64,
) -> (Vec<TypeId>, HashMap<TypeId, Vec<u32>>) {
    let mut items: Vec<&InventoryItemRecord> = snap
        .items
        .items_in_location_with_flag(char_id, InventoryFlag::Booster)
        .filter(|item| {
            item.owner_id == char_id
                && !item
                    .dynamic_attributes
                    .get(&DYN_ATTR_BOOSTER_EXPIRY_UNIX)
                    .is_some_and(|&exp| exp > 0.0 && now_unix >= (exp as u64))
        })
        .collect();
    items.sort_by_key(|i| i.item_id);
    let mut boosters = Vec::with_capacity(items.len());
    let mut side_effects: HashMap<TypeId, Vec<u32>> = HashMap::new();
    for item in items {
        boosters.push(item.type_id);
        if item
            .dynamic_attributes
            .contains_key(&DYN_ATTR_BOOSTER_ROLLED_FLAG)
        {
            let mut eids = Vec::new();
            for offset in 0..10_u16 {
                if let Some(&val) = item
                    .dynamic_attributes
                    .get(&(DYN_ATTR_BOOSTER_SIDE_EFFECT_BASE + offset))
                {
                    if val > 0.0 {
                        eids.push(val.round() as u32);
                    }
                }
            }
            side_effects.insert(item.type_id, eids);
        }
    }
    (boosters, side_effects)
}

// ---------------------------------------------------------------------------
// Character Attribute, Skill-Level, and Skill-Queue Runtime Helpers
// ---------------------------------------------------------------------------

/// Computes effective character attributes `(charisma, intelligence, memory, perception, willpower)`
/// combining base/remapped neural attributes + plugged-in implants (`175..=179`) + active cerebral
/// accelerators (`InventoryFlag::Booster`) at `now_unix` (`feat:attributes.attributes-base`).
pub fn effective_character_attributes_at(
    sde: &SdeRegistry,
    snap: &WorldStateSnapshot,
    char_id: i64,
    now_unix: f64,
) -> (f64, f64, f64, f64, f64) {
    let (mut cha, mut int, mut mem, mut per, mut wil) = snap
        .characters
        .get(&char_id)
        .map(|c| {
            (
                c.neural.charisma as f64,
                c.neural.intelligence as f64,
                c.neural.memory as f64,
                c.neural.perception as f64,
                c.neural.willpower as f64,
            )
        })
        .unwrap_or((19.0, 20.0, 20.0, 20.0, 20.0));

    let active_implant_types = snap
        .active_implants
        .get(&char_id)
        .cloned()
        .unwrap_or_default();
    for &tid in &active_implant_types {
        if let Some(t) = sde.types.get(&tid) {
            cha += t.default_attributes.get(&175).copied().unwrap_or(0.0);
            int += t.default_attributes.get(&176).copied().unwrap_or(0.0);
            mem += t.default_attributes.get(&177).copied().unwrap_or(0.0);
            per += t.default_attributes.get(&178).copied().unwrap_or(0.0);
            wil += t.default_attributes.get(&179).copied().unwrap_or(0.0);
        }
    }

    for item in snap.items.items_in_location(char_id) {
        if item.owner_id != char_id {
            continue;
        }
        if item.flag == InventoryFlag::Implant && !active_implant_types.contains(&item.type_id) {
            let get_bonus = |attr_id: u16| -> f64 {
                item.dynamic_attributes
                    .get(&attr_id)
                    .copied()
                    .or_else(|| {
                        sde.types
                            .get(&item.type_id)
                            .and_then(|t| t.default_attributes.get(&attr_id).copied())
                    })
                    .unwrap_or(0.0)
            };
            cha += get_bonus(175);
            int += get_bonus(176);
            mem += get_bonus(177);
            per += get_bonus(178);
            wil += get_bonus(179);
        } else if item.flag == InventoryFlag::Booster {
            if now_unix > 0.0
                && item
                    .dynamic_attributes
                    .get(&DYN_ATTR_BOOSTER_EXPIRY_UNIX)
                    .is_some_and(|&exp| exp > 0.0 && now_unix >= exp)
            {
                continue;
            }
            let get_bonus = |bonus_id: u16, direct_id: u16| -> f64 {
                item.dynamic_attributes
                    .get(&bonus_id)
                    .copied()
                    .or_else(|| item.dynamic_attributes.get(&direct_id).copied())
                    .or_else(|| {
                        sde.types.get(&item.type_id).and_then(|t| {
                            t.default_attributes
                                .get(&bonus_id)
                                .copied()
                                .or_else(|| t.default_attributes.get(&direct_id).copied())
                        })
                    })
                    .unwrap_or(0.0)
            };
            cha += get_bonus(175, 164);
            int += get_bonus(176, 165);
            mem += get_bonus(177, 166);
            per += get_bonus(178, 167);
            wil += get_bonus(179, 168);
        }
    }

    (cha, int, mem, per, wil)
}

/// Maps Dogma character attribute IDs (`164..=168`, `175..=179`) to `(cha, int, mem, per, wil)`.
pub fn lookup_effective_attr_from_tuple(attrs: (f64, f64, f64, f64, f64), attr_id: u32) -> f64 {
    match attr_id {
        164 | 175 => attrs.0, // charisma
        165 | 176 => attrs.1, // intelligence
        166 | 177 => attrs.2, // memory
        167 | 178 => attrs.3, // perception
        168 | 179 => attrs.4, // willpower
        _ => attrs.1,
    }
}

/// Computes a queued skill's remaining duration at the active `skill_training_multiplier` (`#1123`).
///
/// Preserves positive stored durations at vanilla `1.0x` so pre-seeded/test queues do not drift,
/// while recomputing dynamically when `skill_training_multiplier != 1.0` so pre-existing queued
/// entries reflect configured rate multipliers across queue displays, catch-up, and ticks.
pub fn skill_queue_entry_duration_with_attrs(
    ctx: &ServerContext,
    type_id: u32,
    start_sp: f64,
    end_sp: f64,
    clone_grade: u32,
    eff_attrs: (f64, f64, f64, f64, f64),
    stored_duration_seconds: f64,
) -> f64 {
    let train_mult = ctx.skill_training_multiplier();
    if (train_mult - 1.0).abs() <= 1e-9 && stored_duration_seconds > 0.0 {
        return stored_duration_seconds;
    }
    if end_sp <= start_sp || end_sp <= 0.0 {
        return 0.0;
    }
    let Some(skill_type) = ctx.sde.types.get(&type_id) else {
        return if stored_duration_seconds > 0.0 {
            stored_duration_seconds / train_mult
        } else {
            0.0
        };
    };
    let p_attr_id = skill_type
        .default_attributes
        .get(&eve_sde::attr_ids::PRIMARY_ATTRIBUTE)
        .copied()
        .map(|v| v as u32)
        .unwrap_or(eve_sde::attr_ids::PERCEPTION as u32);
    let s_attr_id = skill_type
        .default_attributes
        .get(&eve_sde::attr_ids::SECONDARY_ATTRIBUTE)
        .copied()
        .map(|v| v as u32)
        .unwrap_or(eve_sde::attr_ids::WILLPOWER as u32);
    let p_val = lookup_effective_attr_from_tuple(eff_attrs, p_attr_id);
    let s_val = lookup_effective_attr_from_tuple(eff_attrs, s_attr_id);
    let clone_mult = if clone_grade >= 2 { 1.0 } else { 0.5 };
    crate::formulas::skill_training_time_seconds_with_multiplier(
        start_sp,
        end_sp,
        p_val,
        s_val,
        clone_mult,
        train_mult,
    )
}

/// Computes the effective remaining duration of `entry` under `ctx.skill_training_multiplier()` (`#1123`).
pub fn effective_skill_queue_entry_duration_seconds(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    entry: &eve_db::SkillQueueEntry,
) -> f64 {
    let train_mult = ctx.skill_training_multiplier();
    if (train_mult - 1.0).abs() <= 1e-9 && entry.duration_seconds > 0.0 {
        return entry.duration_seconds;
    }
    let eff_attrs =
        effective_character_attributes_at(&ctx.sde, snap, char_id, ctx.now_unix() as f64);
    let clone_grade = snap
        .characters
        .get(&char_id)
        .map(|c| c.clone_grade)
        .unwrap_or(2);
    skill_queue_entry_duration_with_attrs(
        ctx,
        entry.type_id,
        entry.start_sp,
        entry.end_sp,
        clone_grade,
        eff_attrs,
        entry.duration_seconds,
    )
}

/// Skill queue list of `utillib.KeyVal` entries as returned by `skillMgr2.GetSkillQueue`,
/// `skillMgr2.GetSkillQueueAndFreePoints`, and `OnNewSkillQueueSaved` (`#658`).
///
/// Subtracts [`ServerContext::unrebased_clock_offset_secs`] from `trainingStartTime` /
/// `trainingEndTime` so timestamps remain anchored to the live client's `blue.os.GetWallclockTime()`
/// baseline across `/advancetime` jumps (`#1066`).
pub fn skill_queue_rowset(ctx: &ServerContext, char_id: i64) -> PyRep {
    let now_unix = ctx.now_unix();
    let unrebased_offset = ctx.unrebased_clock_offset_secs();
    let entries = ctx.db.with_snapshot(|snap| {
        let paused = snap.paused_skill_queues.contains(&char_id);
        snap.skill_queues
            .get(&char_id)
            .map(|q| {
                let active_base_unix = if paused {
                    None
                } else {
                    q.first()
                        .and_then(|head| head.started_at_unix.or(Some(now_unix)))
                        .map(|u| u.saturating_sub(unrebased_offset))
                };
                let mut cur_ft =
                    active_base_unix.map(|u| WallFileTime::from_unix_secs_saturating(u).as_ticks());
                q.iter()
                    .enumerate()
                    .map(|(idx, e)| {
                        let eff_dur =
                            effective_skill_queue_entry_duration_seconds(ctx, snap, char_id, e);
                        let (start_rep, end_rep) = match cur_ft {
                            Some(start_ft) => {
                                let dur_ft = if eff_dur > 0.0 && eff_dur < 1.0 {
                                    ((eff_dur * 10_000_000.0).round() as i64).max(1)
                                } else {
                                    (eff_dur.max(1.0) * 10_000_000.0) as i64
                                };
                                let end_ft = start_ft + dur_ft;
                                cur_ft = Some(end_ft);
                                (PyRep::Integer(start_ft), PyRep::Integer(end_ft))
                            }
                            None => (PyRep::None, PyRep::None),
                        };
                        PyRep::keyval([
                            ("trainingTypeID", PyRep::Integer(e.type_id as i64)),
                            ("trainingToLevel", PyRep::Integer(e.target_level as i64)),
                            ("trainingStartSP", PyRep::Real(e.start_sp)),
                            ("trainingDestinationSP", PyRep::Real(e.end_sp)),
                            ("durationSeconds", PyRep::Real(eff_dur)),
                            ("queuePosition", PyRep::Integer(idx as i64)),
                            ("trainingStartTime", start_rep),
                            ("trainingEndTime", end_rep),
                        ])
                    })
                    .collect()
            })
            .unwrap_or_default()
    });
    PyRep::List(entries)
}

/// Returns `true` iff `type_id` is currently injected in `skills_map` and is a published skill.
pub fn is_trainable_injected_skill(
    sde: &SdeRegistry,
    skills_map: &HashMap<TypeId, eve_db::TrainedSkillRecord>,
    type_id: TypeId,
) -> bool {
    skills_map.contains_key(&type_id)
        && sde
            .types
            .get(&type_id)
            .is_some_and(|t| t.category_id == eve_sde::classification::cat_ids::SKILL && t.published)
}

/// Emits `OnServerSkillsChanged(skillInfos, event, timeStamp)` matching `SkillsSvc.OnServerSkillsChanged`.
pub fn emit_server_skills_changed(
    ctx: &ServerContext,
    char_id: i64,
    skill_type_ids: &[u32],
    event: Option<&str>,
) {
    if skill_type_ids.is_empty() {
        return;
    }
    let entries: Vec<(PyRep, PyRep)> = ctx.db.with_snapshot(|snap| {
        let empty_skills = HashMap::new();
        let skills = match snap.skills.get(&char_id) {
            Some(s) => s,
            None if matches!(event, Some("ExpertSystemExpired" | "SkillReset")) => &empty_skills,
            None => return Vec::new(),
        };
        let (clone_grade, race_id) = snap
            .characters
            .get(&char_id)
            .map(|c| (c.clone_grade, c.race_id))
            .unwrap_or((2, 1));
        skill_type_ids
            .iter()
            .filter_map(|&tid| {
                let (lvl, sp) = match skills.get(&tid) {
                    Some(rec) => (rec.level as i64, rec.skill_points),
                    None if matches!(event, Some("ExpertSystemExpired" | "SkillReset")) => {
                        (0_i64, 0.0_f64)
                    }
                    None => return None,
                };
                // Clamp effective/active level to Alpha skill cap when clone_grade <= 1
                // so mid-session skill deltas match skillMgr2.GetSkills / GetAllSkills.
                let active_lvl = if clone_grade <= 1 {
                    (lvl as u8).min(alpha_skill_cap_for_character(&ctx.sde, race_id, tid)) as i64
                } else {
                    lvl
                };
                let rank = ctx
                    .sde
                    .types
                    .get(&tid)
                    .and_then(|t| {
                        t.default_attributes
                            .get(&eve_sde::attr_ids::SKILL_TIME_CONSTANT)
                            .copied()
                    })
                    .unwrap_or(1.0);
                Some((
                    PyRep::Integer(tid as i64),
                    PyRep::keyval([
                        ("typeID", PyRep::Integer(tid as i64)),
                        ("skillLevel", PyRep::Integer(lvl)),
                        ("trainedSkillLevel", PyRep::Integer(lvl)),
                        ("effectiveSkillLevel", PyRep::Integer(active_lvl)),
                        ("activeSkillLevel", PyRep::Integer(active_lvl)),
                        ("virtualSkillLevel", PyRep::None),
                        ("skillPoints", PyRep::Real(sp)),
                        ("trainedSkillPoints", PyRep::Real(sp)),
                        ("skillRank", PyRep::Real(rank)),
                    ]),
                ))
            })
            .collect()
    });
    if entries.is_empty() {
        return;
    }
    let now_ft = ctx.now_blueos_wall_filetime();
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnServerSkillsChanged {
            skill_infos: PyRep::Dict(entries),
            event: event
                .filter(|s| s.starts_with("On"))
                .map(|s| PyRep::String(s.into()))
                .unwrap_or(PyRep::None),
            timestamp: now_ft,
        },
    );
}

/// Returns active, non-expired expert system skills for a character.
pub fn get_active_expert_system_skills(
    snap: &WorldStateSnapshot,
    char_id: i64,
    now_ft: i64,
) -> HashMap<u32, u8> {
    let mut skills = HashMap::new();
    if let Some(records) = snap.node_graph_state.expert_systems.get(&char_id) {
        for rec in records.values() {
            if rec.expires_at_ft > now_ft {
                for (&skill_id, &level) in &rec.skills_granted {
                    let entry = skills.entry(skill_id as u32).or_insert(0u8);
                    *entry = (*entry).max(level as u8);
                }
            }
        }
    }
    skills
}

/// Computes a character's effective skill levels from trained skills (respecting Alpha skill caps)
/// merged with active, non-expired Expert System skill grants (`#1682`).
pub fn character_skill_levels_in_snap(
    sde: &SdeRegistry,
    snap: &WorldStateSnapshot,
    char_id: i64,
    now_ft: i64,
) -> HashMap<u32, u8> {
    let ch = snap.characters.get(&char_id);
    let is_alpha = ch.map(|c| c.clone_grade <= 1).unwrap_or(false);
    let race_id = ch.map(|c| c.race_id).unwrap_or(1);
    let mut levels: HashMap<u32, u8> = snap
        .skills
        .get(&char_id)
        .map(|m| {
            m.iter()
                .map(|(&tid, rec)| {
                    let lvl = if is_alpha {
                        let cap = alpha_skill_cap_for_character(sde, race_id, tid);
                        rec.level.min(cap)
                    } else {
                        rec.level
                    };
                    (tid, lvl)
                })
                .collect()
        })
        .unwrap_or_default();

    for (skill_id, level) in get_active_expert_system_skills(snap, char_id, now_ft) {
        let entry = levels.entry(skill_id).or_insert(0);
        *entry = (*entry).max(level);
    }
    levels
}

// ---------------------------------------------------------------------------
// Brain-in-a-Jar Update Emitter & World-Sim Hook Port
// ---------------------------------------------------------------------------

/// World-sim runtime hook port inverted from `pve` (`pve_content_providers`) into
/// `runtime` via [`register_brain_effect_tuples_hook`] (`#1682`).
#[derive(Clone, Copy)]
pub struct BrainEffectTuplesHook {
    pub build_character_brain_effect_tuples: fn(&ServerContext, i64) -> (PyRep, PyRep, PyRep),
}

/// Registers brain effect tuple hook onto `sde` during `ServerContext` initialization.
pub fn register_brain_effect_tuples_hook(sde: &SdeRegistry, hooks: BrainEffectTuplesHook) {
    sde.set_runtime_hook(hooks);
}

fn try_brain_effect_tuples_hook(sde: &SdeRegistry) -> Option<std::sync::Arc<BrainEffectTuplesHook>> {
    sde.get_runtime_hook::<BrainEffectTuplesHook>()
}

/// Emits `OnServerBrainUpdated(brainData)` (`1` arg, `id_type = "charid"`).
/// Matches `eve/client/script/dogma/clientDogmaLocation.pyj:DogmaLocation.OnServerBrainUpdated`.
/// V24 client unpacks `brainVersion, grayMatter = brainData` (`eve/common/script/dogma/baseDogmaLocation.pyj:ProcessBrainData`).
pub fn emit_server_brain_updated(ctx: &ServerContext, char_id: i64, brain_version: i64) {
    let (char_effects, ship_effects, structure_effects) = try_brain_effect_tuples_hook(&ctx.sde)
        .map(|h| (h.build_character_brain_effect_tuples)(ctx, char_id))
        .unwrap_or_else(|| {
            (
                PyRep::List(Vec::new()),
                PyRep::List(Vec::new()),
                PyRep::List(Vec::new()),
            )
        });
    let gray_matter = eve_proto::marshal::encode(&PyRep::Tuple(vec![
        char_effects,
        ship_effects,
        structure_effects,
    ]));
    let brain_data = PyRep::Tuple(vec![
        PyRep::Integer(brain_version),
        PyRep::Bytes(gray_matter),
    ]);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnServerBrainUpdated { brain_data },
    );
}
