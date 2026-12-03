use crate::*;
use eve_sde::{AttributeId, SdeRegistry, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Monotonic per-ship fitting revision assigned whenever fitting inputs or runtime
/// module/stance/overload state change (`#922`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct FitRev(pub u64);

impl FitRev {
    #[inline]
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// Evaluation scope separating full client/window stats from the actor-owned combat baseline (`#922`, `#834`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalScope {
    /// Full evaluation including active propulsion, cloak, HIC WDFG, and gang bursts.
    Full,
    /// Actor-ready baseline excluding active propulsion (`6730`/`6731`), active cloak speed
    /// penalties (`607`/`980`), active HIC WDFG self-modifiers, and gang burst `dbuff`s so the
    /// system actor applies them once on `CombatState` without double-counting.
    ActorBaseline,
}

/// Authoritative combat baselines projected from `eve-dogma` for `SystemActor` (`#922`, `#834`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CombatBaseline {
    pub max_velocity: f64,
    pub mass: f64,
    pub agility: f64,
    pub signature_radius: f64,
    pub max_shield_hp: f64,
    pub max_armor_hp: f64,
    pub max_structure_hp: f64,
    pub max_capacitor: f64,
    pub shield_recharge_time_ms: f64,
    pub capacitor_recharge_time_ms: f64,
    pub shield_resonance: [f64; 4],
    pub armor_resonance: [f64; 4],
    pub structure_resonance: [f64; 4],
    pub warp_speed_au_s: f64,
    pub max_locked_targets: usize,
    pub max_target_range: f64,
    pub scan_resolution: f64,
}

/// Precomputed active propulsion parameters for an Afterburner or Microwarpdrive (`#860`, `#922`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PropulsionParams {
    pub module_id: i64,
    pub module_type_id: TypeId,
    pub is_mwd: bool,
    pub is_overloaded: bool,
    pub speed_factor: f64,
    pub speed_boost_factor: f64,
    pub mass_addition: f64,
    pub signature_radius_bonus_pct: f64,
    /// `(speed_factor / 100.0) * speed_boost_factor / (baseline_mass + mass_addition)`.
    /// Total velocity multiplier while cycling is `1.0 + speed_boost`.
    pub speed_boost: f64,
}

/// Precomputed per-module cycle parameters projected from [`ShipFittingEngine`] (`#922`, `#859`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CycleParams {
    pub module_id: i64,
    pub module_type_id: TypeId,
    pub flag_id: u16,
    pub state: ModuleState,
    pub is_overloaded: bool,
    pub charge_type_id: Option<TypeId>,
    pub duration_ms: f64,
    pub capacitor_need: f64,
    pub is_turret: bool,
    pub is_missile: bool,
    pub damage: [f64; 4],
    pub damage_multiplier: f64,
    pub optimal_range_m: f64,
    pub falloff_m: f64,
    pub tracking_speed: f64,
    pub sig_resolution_m: f64,
    pub missile_explosion_radius_m: f64,
    pub missile_explosion_velocity_ms: f64,
    pub missile_drf: f64,
    pub missile_flight_time_ms: f64,
    pub missile_max_velocity_ms: f64,
    pub shield_boost_amount: f64,
    pub armor_repair_amount: f64,
    pub hull_repair_amount: f64,
    pub speed_factor: f64,
    pub speed_boost_factor: f64,
    pub mass_addition: f64,
    pub sig_radius_bonus_pct: f64,
    pub prop_speed_boost: f64,
    pub is_mwd: bool,
    pub is_afterburner: bool,
    pub is_cloak: bool,
    pub cloak_velocity_bonus_pct: f64,
    pub is_hic_wdfg: bool,
}

/// Persisted world-state inputs needed to rebuild [`ShipFittingEngine`] stance and module
/// overload state across cache eviction or ship boarding (`#861`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PersistedFitInputs {
    pub active_stance_type_id: Option<TypeId>,
    pub last_stance_switch_ms: Option<u64>,
    pub overloaded_modules: BTreeSet<i64>,
}

/// Event-driven ship fit projection pushed from `ServerContext` to `SystemActor` (`#922`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitProjection {
    pub rev: FitRev,
    pub ship_id: i64,
    pub ship_type_id: TypeId,
    pub active_stance_type_id: Option<TypeId>,
    pub last_stance_switch_ms: Option<u64>,
    pub baseline: CombatBaseline,
    pub propulsion: Option<PropulsionParams>,
    pub modules: HashMap<i64, CycleParams>,
}

/// Snapshot of the input fields used during [`ShipFittingEngine::recalculate_stats`] so direct
/// mutations to public fields on [`ShipFittingEngine`] never serve stale cached states.
#[derive(Debug, Clone, PartialEq)]
struct EvalInputsSnapshot {
    ship_item_id: i64,
    ship_type_id: TypeId,
    ship_base_attributes: HashMap<AttributeId, f64>,
    modules: HashMap<i64, FittedModule>,
    character_skills: HashMap<TypeId, u8>,
    implants: Vec<TypeId>,
    boosters: Vec<TypeId>,
    booster_side_effects: HashMap<TypeId, Vec<u32>>,
    projected_ewar: Vec<ProjectedEwarEffect>,
    gang_bursts: Vec<GangBurstEffect>,
    active_stance_type_id: Option<TypeId>,
    drones: Vec<(i64, TypeId)>,
    pending_overload_modules: BTreeSet<i64>,
}

impl EvalInputsSnapshot {
    fn from_engine(eng: &ShipFittingEngine) -> Self {
        Self {
            ship_item_id: eng.ship.item_id,
            ship_type_id: eng.ship.type_id,
            ship_base_attributes: eng.ship.base_attributes.clone(),
            modules: eng.modules.clone(),
            character_skills: eng.character_skills.clone(),
            implants: eng.implants.clone(),
            boosters: eng.boosters.clone(),
            booster_side_effects: eng.booster_side_effects.clone(),
            projected_ewar: eng.projected_ewar.clone(),
            gang_bursts: eng.gang_bursts.clone(),
            active_stance_type_id: eng.active_stance_type_id,
            drones: eng.drones.clone(),
            pending_overload_modules: eng.pending_overload_modules.clone(),
        }
    }

    fn matches(&self, eng: &ShipFittingEngine) -> bool {
        self.ship_item_id == eng.ship.item_id
            && self.ship_type_id == eng.ship.type_id
            && self.active_stance_type_id == eng.active_stance_type_id
            && self.modules == eng.modules
            && self.character_skills == eng.character_skills
            && self.implants == eng.implants
            && self.boosters == eng.boosters
            && self.booster_side_effects == eng.booster_side_effects
            && self.projected_ewar == eng.projected_ewar
            && self.gang_bursts == eng.gang_bursts
            && self.drones == eng.drones
            && self.pending_overload_modules == eng.pending_overload_modules
            && self.ship_base_attributes == eng.ship.base_attributes
    }
}

/// Complete Ship Fitting, Thermodynamics, and Module Activation Engine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipFittingEngine {
    pub ship: DogmaItemState,
    pub modules: HashMap<i64, FittedModule>,
    /// Heat rack state `[High, Medium, Low]` in `[0.0, 1.0]`.
    pub rack_heat: [f64; 3],
    /// Character trained skill levels (`skill_type_id -> trained_level`) enforced during fitting.
    #[serde(default)]
    pub character_skills: HashMap<TypeId, u8>,
    /// Active character implants (`type_id` of each implant).
    #[serde(default)]
    pub implants: Vec<TypeId>,
    /// Active combat booster drugs (`type_id` of each booster).
    #[serde(default)]
    pub boosters: Vec<TypeId>,
    /// Rolled side-effect `effect_id`s per active combat booster `type_id` (`feat:attributes.booster-side-effects`).
    /// When `None` for a booster `type_id`, all passive effects on the booster apply; when `Some(eids)`,
    /// side-effect penalty effects only apply if listed in `eids`.
    #[serde(default)]
    pub booster_side_effects: HashMap<TypeId, Vec<u32>>,
    /// Active hostile EWAR modules projected onto this ship (`feat:modules.tracking-disruptor`, `DG-5`).
    #[serde(default)]
    pub projected_ewar: Vec<ProjectedEwarEffect>,
    /// Active command burst / gang warfare burst effects affecting this ship (`feat:dogma.gang-bursts`, `T-12`).
    #[serde(default)]
    pub gang_bursts: Vec<GangBurstEffect>,
    /// Active Tactical Destroyer (`group_id == 1305`) stance (`group_id == 1306`, Defense / Propulsion / Sharpshooter).
    #[serde(default)]
    pub active_stance_type_id: Option<TypeId>,
    /// Timestamp (`ms`) of the most recent Tactical Destroyer stance switch, enforcing `stanceSwitchTime` (`1985`).
    #[serde(default)]
    pub last_stance_switch_ms: Option<u64>,
    /// Owned drones in space or drone bay (`(drone_item_id, drone_type_id)`) evaluated under `ctx.owned_items`.
    #[serde(default)]
    pub drones: Vec<(i64, TypeId)>,
    /// Persisted evaluated [`DogmaEffectContext`] from the most recent `recalculate_stats` pass.
    #[serde(skip)]
    pub evaluated_context_cache: Option<Box<DogmaEffectContext>>,
    /// Persisted evaluated fitted module states (`module_item_id -> DogmaItemState`) from `recalculate_stats`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub evaluated_modules: HashMap<i64, DogmaItemState>,
    /// Persisted evaluated loaded charge states (`launcher_module_id -> DogmaItemState`) from `recalculate_stats`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub evaluated_charges: HashMap<i64, DogmaItemState>,
    /// Persisted evaluated owned drone states (`drone_item_id -> DogmaItemState`) from `recalculate_stats`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub evaluated_drones: HashMap<i64, DogmaItemState>,
    /// Idle pre-overloaded modules queued for overload on their next activation (`#1336`);
    /// kept distinct from an active overload cycle so `effectCategory` 1..=3 and 5 stay inactive until `Activate`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_overload_modules: BTreeSet<i64>,
    /// Tracks whether `recalculate_stats` has ever evaluated this engine (persisted across
    /// serde round-trips unlike `evaluated_context_cache` / `eval_inputs_snapshot`, `CMB-81`).
    #[serde(default)]
    has_evaluated: bool,
    /// Internal fingerprint of the inputs evaluated into `evaluated_context_cache`.
    #[serde(skip)]
    eval_inputs_snapshot: Option<Box<EvalInputsSnapshot>>,
}

/// Target domain of a client Brain-in-a-Jar modifier (`eve.common.script.dogma.effect.BrainEffect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrainEffectDomain {
    Char,
    Ship,
    Structure,
}

impl BrainEffectDomain {
    /// Returns the wire `toItemID` domain token expected by `eve.common.script.dogma.effect.BrainEffect`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Char => "charID",
            Self::Ship => "shipID",
            Self::Structure => "structureID",
        }
    }
}

/// Modifier matching kind of a client `BrainEffect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrainEffectModifierType {
    Item,
    Location,
    LocationGroup(u32),
    LocationRequiredSkill(u32),
    OwnerRequiredSkill(u32),
}

impl BrainEffectModifierType {
    /// Returns the short `modifierType` discriminator expected by `eve.common.script.dogma.effect.BrainEffect`.
    pub fn modifier_type_str(self) -> &'static str {
        match self {
            Self::Item => "M",
            Self::Location => "L",
            Self::LocationGroup(_) => "LG",
            Self::LocationRequiredSkill(_) => "LRS",
            Self::OwnerRequiredSkill(_) => "ORS",
        }
    }

    /// Returns the group or skill type ID carried in `BrainEffect.extras` (`None` for `"M"` / `"L"`).
    pub fn extra_id(self) -> Option<u32> {
        match self {
            Self::Item | Self::Location => None,
            Self::LocationGroup(gid) => Some(gid),
            Self::LocationRequiredSkill(sid) | Self::OwnerRequiredSkill(sid) => Some(sid),
        }
    }
}

/// A compiled passive skill or implant modifier formatted for CCP's `BrainEffect` wire contract.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledBrainEffect {
    pub source_type_id: TypeId,
    pub domain: BrainEffectDomain,
    pub modifier_type: BrainEffectModifierType,
    pub to_attrib_id: AttributeId,
    pub operation: i32,
    pub value: f64,
}

fn execute_item_domain_passive_effects(
    item_id: i64,
    type_id: TypeId,
    state: &mut DogmaItemState,
    sde: &SdeRegistry,
) {
    let Some(type_entry) = sde.types.get(&type_id) else {
        return;
    };
    for &eid in &type_entry.effect_ids {
        // effect_id == 132 (`skillEffect`, operator 9 `SpecialSkillRelationship`, domain `"itemID"`)
        // executes here onto `state` and is treated as a no-op by `context.rs`,
        // matching CCP's `SkillLevelAttribute.AddIncomingModifier`.
        if let Some(effect) = sde.effects.get(&eid) {
            if effect.effect_category == 0 {
                for spec in &effect.modifiers {
                    if spec.domain == "itemID" {
                        if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                            let snap = state.clone();
                            vm.execute_on_target_with_effect(
                                item_id,
                                Some(eid),
                                &snap,
                                state,
                                sde,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Skill effects `1730` (`droneDmgBonus`), `660..=662`/`668` (missile damage bonus skills),
/// `848` (`Cloaking`), and `1851` (`selfRof`) have empty `modifiers` in `dogmaeffects.fsdbinary`.
/// Derive their dynamic `OwnerRequiredSkillModifier` / `LocationRequiredSkillModifier` spec.
fn special_skill_effect_spec(
    skill_tid: TypeId,
    skill_type: &eve_sde::InvType,
    eid: eve_sde::EffectId,
) -> Option<EffectModifierSpec> {
    let dmg_bonus_attr = || {
        if skill_type.default_attributes.contains_key(&292) {
            292
        } else if skill_type.default_attributes.contains_key(&1255) {
            1255
        } else {
            292
        }
    };
    match eid {
        1730 => Some(EffectModifierSpec {
            domain: "charID".to_string(),
            func: "OwnerRequiredSkillModifier".to_string(),
            modified_attribute_id: attr_ids::DAMAGE_MULTIPLIER,
            modifying_attribute_id: dmg_bonus_attr(),
            operator: 6,
            group_id: None,
            skill_type_id: Some(skill_tid),
            effect_id: None,
        }),
        660 | 661 | 662 | 668 => {
            let modified_attribute_id = match eid {
                660 => attr_ids::EM_DAMAGE,
                661 => attr_ids::EXPLOSIVE_DAMAGE,
                662 => attr_ids::THERMAL_DAMAGE,
                _ => attr_ids::KINETIC_DAMAGE,
            };
            Some(EffectModifierSpec {
                domain: "charID".to_string(),
                func: "OwnerRequiredSkillModifier".to_string(),
                modified_attribute_id,
                modifying_attribute_id: dmg_bonus_attr(),
                operator: 6,
                group_id: None,
                skill_type_id: Some(skill_tid),
                effect_id: None,
            })
        }
        848 => Some(EffectModifierSpec {
            domain: "shipID".to_string(),
            func: "LocationRequiredSkillModifier".to_string(),
            modified_attribute_id: 560,
            modifying_attribute_id: 619,
            operator: 6,
            group_id: None,
            skill_type_id: Some(skill_tid),
            effect_id: None,
        }),
        1851 => Some(EffectModifierSpec {
            domain: "shipID".to_string(),
            func: "LocationRequiredSkillModifier".to_string(),
            modified_attribute_id: attr_ids::SPEED,
            modifying_attribute_id: 293,
            operator: 6,
            group_id: None,
            skill_type_id: Some(skill_tid),
            effect_id: None,
        }),
        _ => None,
    }
}

fn build_sorted_active_skills(skill_levels: &HashMap<TypeId, u8>) -> Vec<(TypeId, u8)> {
    let mut sorted_skills: Vec<(TypeId, u8)> = skill_levels
        .iter()
        .filter(|&(_, &lvl)| lvl > 0)
        .map(|(&tid, &lvl)| (tid, lvl))
        .collect();
    sorted_skills.sort_by_key(|&(tid, _)| tid);
    sorted_skills
}

fn build_evaluated_skill_state(
    skill_tid: TypeId,
    trained_lvl: u8,
    sde: &SdeRegistry,
) -> Option<(i64, &eve_sde::InvType, DogmaItemState)> {
    let skill_type = sde.types.get(&skill_tid)?;
    if !skill_type.effect_ids.iter().any(|&eid| eid != 132) {
        return None;
    }
    let skill_item_id = i64::from(skill_tid);
    let mut skill_state = DogmaItemState::from_sde(skill_item_id, skill_tid, sde);
    skill_state
        .base_attributes
        .insert(280, f64::from(trained_lvl.min(5)));
    execute_item_domain_passive_effects(skill_item_id, skill_tid, &mut skill_state, sde);
    Some((skill_item_id, skill_type, skill_state))
}

fn implant_spec_is_set_multiplier(spec: &EffectModifierSpec) -> bool {
    spec.operator == 0
        && matches!(
            spec.func.as_str(),
            "LocationGroupModifier" | "LocationRequiredSkillModifier"
        )
}

fn stage_and_compound_implants(
    ctx: &mut DogmaEffectContext,
    implants: &[TypeId],
    sde: &SdeRegistry,
) -> Vec<(usize, i64, TypeId)> {
    let mut active_implants: Vec<(usize, i64, TypeId)> = Vec::new();
    for (idx, &imp_tid) in implants.iter().enumerate() {
        if !sde.types.contains_key(&imp_tid) {
            continue;
        }
        let imp_item_id = -100_000 - (idx as i64);
        let mut imp_state = DogmaItemState::from_sde(imp_item_id, imp_tid, sde);
        execute_item_domain_passive_effects(imp_item_id, imp_tid, &mut imp_state, sde);
        let char_loc_idx = ctx.char_located_items.len();
        ctx.char_located_items.push(imp_state);
        active_implants.push((char_loc_idx, imp_item_id, imp_tid));
    }

    let multi_implant_set = active_implants.len() > 1;
    for &(char_loc_idx, imp_item_id, imp_tid) in &active_implants {
        let Some(imp_type) = sde.types.get(&imp_tid) else {
            continue;
        };
        ctx.item = ctx.char_located_items[char_loc_idx].clone();
        for &eid in &imp_type.effect_ids {
            if let Some(effect) = sde.effects.get(&eid) {
                if effect.effect_category == 0 {
                    for spec in &effect.modifiers {
                        if spec.domain == "charID"
                            && (!implant_spec_is_set_multiplier(spec) || multi_implant_set)
                        {
                            ctx.apply_modifier_spec_with_effect(
                                imp_item_id,
                                Some(eid),
                                spec,
                                sde,
                            );
                        }
                    }
                }
            }
        }
    }

    active_implants
}

fn push_compiled_brain_spec(
    out: &mut Vec<CompiledBrainEffect>,
    source_type_id: TypeId,
    state: &DogmaItemState,
    spec: &EffectModifierSpec,
    sde: &SdeRegistry,
) {
    if spec.domain == "itemID" || spec.operator == 9 {
        return;
    }
    let domain = match spec.domain.as_str() {
        "charID" => BrainEffectDomain::Char,
        "shipID" => BrainEffectDomain::Ship,
        "structureID" => BrainEffectDomain::Structure,
        _ => return,
    };
    let modifier_type = match spec.func.as_str() {
        "ItemModifier" | "ItemModifierWithFalloff" => BrainEffectModifierType::Item,
        "LocationModifier" => BrainEffectModifierType::Location,
        "LocationGroupModifier" => match spec.group_id {
            Some(gid) => BrainEffectModifierType::LocationGroup(gid),
            None => return,
        },
        "LocationRequiredSkillModifier" => match spec.skill_type_id {
            Some(sid) => BrainEffectModifierType::LocationRequiredSkill(sid),
            None => return,
        },
        "OwnerRequiredSkillModifier" => match spec.skill_type_id {
            Some(sid) => BrainEffectModifierType::OwnerRequiredSkill(sid),
            None => return,
        },
        _ => return,
    };
    let value = state.get_attribute(spec.modifying_attribute_id, sde);
    if !value.is_finite() {
        return;
    }
    if matches!(spec.operator, 2 | 3 | 6 | 8) && value.abs() <= 1e-9 {
        return;
    }
    out.push(CompiledBrainEffect {
        source_type_id,
        domain,
        modifier_type,
        to_attrib_id: spec.modified_attribute_id,
        operation: spec.operator,
        value,
    });
}

/// Compiles a character's trained skills and active implants into client `BrainEffect` modifiers
/// matching CCP's Brain-in-a-Jar wire format (`GetAllInfo.charInfo[1]` and `OnServerBrainUpdated`).
pub fn compile_character_brain_effects(
    sde: &SdeRegistry,
    skill_levels: &HashMap<TypeId, u8>,
    implants: &[TypeId],
) -> Vec<CompiledBrainEffect> {
    let mut out = Vec::new();
    for (skill_tid, trained_lvl) in build_sorted_active_skills(skill_levels) {
        let Some((_, skill_type, skill_state)) = build_evaluated_skill_state(skill_tid, trained_lvl, sde) else {
            continue;
        };
        for &eid in &skill_type.effect_ids {
            let Some(effect) = sde.effects.get(&eid) else {
                continue;
            };
            if effect.effect_category != 0 {
                continue;
            }
            for spec in &effect.modifiers {
                push_compiled_brain_spec(&mut out, skill_tid, &skill_state, spec, sde);
            }
            if let Some(ref spec) = special_skill_effect_spec(skill_tid, skill_type, eid) {
                push_compiled_brain_spec(&mut out, skill_tid, &skill_state, spec, sde);
            }
        }
    }

    let mut scratch_ctx = DogmaEffectContext::new(
        DogmaItemState::from_sde(0, 0, sde),
        DogmaItemState::from_sde(0, 0, sde),
        DogmaItemState::from_sde(0, 0, sde),
        DogmaItemState::from_sde(0, 0, sde),
        DogmaItemState::from_sde(0, 0, sde),
        DogmaItemState::from_sde(0, 0, sde),
    );
    let active_implants = stage_and_compound_implants(&mut scratch_ctx, implants, sde);
    for (char_loc_idx, _, imp_tid) in active_implants {
        let Some(imp_type) = sde.types.get(&imp_tid) else {
            continue;
        };
        let imp_state = &scratch_ctx.char_located_items[char_loc_idx];
        for &eid in &imp_type.effect_ids {
            let Some(effect) = sde.effects.get(&eid) else {
                continue;
            };
            if effect.effect_category != 0 {
                continue;
            }
            for spec in &effect.modifiers {
                // Pirate implant set multipliers on `charID` were compounded into `imp_state` above;
                // client `CharacterDogmaItem` does not hold implant sub-items to target directly.
                if spec.domain == "charID" && implant_spec_is_set_multiplier(spec) {
                    continue;
                }
                push_compiled_brain_spec(&mut out, imp_tid, imp_state, spec, sde);
            }
        }
    }
    out
}

impl ShipFittingEngine {
    pub fn from_sde(ship_item_id: i64, ship_type_id: TypeId, sde: &SdeRegistry) -> Self {
        Self {
            ship: DogmaItemState::from_sde(ship_item_id, ship_type_id, sde),
            modules: HashMap::new(),
            rack_heat: [0.0, 0.0, 0.0],
            character_skills: HashMap::new(),
            implants: Vec::new(),
            boosters: Vec::new(),
            booster_side_effects: HashMap::new(),
            projected_ewar: Vec::new(),
            gang_bursts: Vec::new(),
            active_stance_type_id: None,
            last_stance_switch_ms: None,
            drones: Vec::new(),
            evaluated_context_cache: None,
            evaluated_modules: HashMap::new(),
            evaluated_charges: HashMap::new(),
            evaluated_drones: HashMap::new(),
            pending_overload_modules: BTreeSet::new(),
            has_evaluated: false,
            eval_inputs_snapshot: None,
        }
    }

    #[inline]
    pub(crate) fn has_fresh_evaluation(&self) -> bool {
        self.evaluated_context_cache.is_some()
            && self
                .eval_inputs_snapshot
                .as_ref()
                .is_some_and(|snap| snap.matches(self))
    }

    #[inline]
    pub(crate) fn has_never_evaluated(&self) -> bool {
        !self.has_evaluated
            && self.eval_inputs_snapshot.is_none()
            && self.evaluated_context_cache.is_none()
    }

    /// Clones fitting inputs for atomic trial-and-swap validation (`CMB-57`) without
    /// duplicating derived evaluation caches that `recalculate_stats` immediately rebuilds.
    pub(crate) fn clone_for_trial(&self) -> Self {
        Self {
            ship: self.ship.clone(),
            modules: self.modules.clone(),
            rack_heat: self.rack_heat,
            character_skills: self.character_skills.clone(),
            implants: self.implants.clone(),
            boosters: self.boosters.clone(),
            booster_side_effects: self.booster_side_effects.clone(),
            projected_ewar: self.projected_ewar.clone(),
            gang_bursts: self.gang_bursts.clone(),
            active_stance_type_id: self.active_stance_type_id,
            last_stance_switch_ms: self.last_stance_switch_ms,
            drones: self.drones.clone(),
            evaluated_context_cache: None,
            evaluated_modules: HashMap::new(),
            evaluated_charges: HashMap::new(),
            evaluated_drones: HashMap::new(),
            pending_overload_modules: self.pending_overload_modules.clone(),
            has_evaluated: self.has_evaluated,
            eval_inputs_snapshot: None,
        }
    }

    /// Returns a reference to the persisted [`DogmaEffectContext`] when `recalculate_stats` is up-to-date.
    pub fn persisted_context(&self) -> Option<&DogmaEffectContext> {
        self.has_fresh_evaluation()
            .then_some(self.evaluated_context_cache.as_deref())
            .flatten()
    }

    /// Evaluates an attribute on the pilot's `charID` domain entity (such as `maxLockedTargets` `192`,
    /// `missileDamageMultiplier` `212`, or `droneControlDistance` `458`).
    pub fn get_character_effective_attribute(
        &self,
        attr_id: AttributeId,
        sde: &SdeRegistry,
    ) -> f64 {
        if let Some(ctx) = self.persisted_context() {
            return ctx.character.get_attribute(attr_id, sde);
        }
        self.compute_evaluated_context(sde)
            .character
            .get_attribute(attr_id, sde)
    }

    pub fn set_character_skills(&mut self, skills: HashMap<TypeId, u8>) {
        self.character_skills = skills;
    }

    pub fn with_character_skills(mut self, skills: HashMap<TypeId, u8>) -> Self {
        self.character_skills = skills;
        self
    }

    pub fn set_implants(&mut self, implants: Vec<TypeId>) {
        self.implants = implants;
    }

    pub fn with_implants(mut self, implants: Vec<TypeId>) -> Self {
        self.implants = implants;
        self
    }

    pub fn set_boosters(&mut self, boosters: Vec<TypeId>) {
        self.boosters = boosters;
    }

    pub fn with_boosters(mut self, boosters: Vec<TypeId>) -> Self {
        self.boosters = boosters;
        self
    }

    /// Registers an owned drone in `self.drones` and recalculates stats (`feat:drones.drone-damage-skills`).
    pub fn add_drone(&mut self, drone_item_id: i64, drone_type_id: TypeId, sde: &SdeRegistry) {
        if let Some(entry) = self.drones.iter_mut().find(|(id, _)| *id == drone_item_id) {
            entry.1 = drone_type_id;
        } else {
            self.drones.push((drone_item_id, drone_type_id));
        }
        self.recalculate_stats(sde);
    }

    /// Removes an owned drone from `self.drones` and recalculates stats.
    pub fn remove_drone(&mut self, drone_item_id: i64, sde: &SdeRegistry) -> bool {
        let before = self.drones.len();
        self.drones.retain(|(id, _)| *id != drone_item_id);
        let removed = self.drones.len() < before;
        if removed {
            self.recalculate_stats(sde);
        }
        removed
    }

    /// Returns the evaluated [`DogmaItemState`] of an owned drone (including character skill, ship hull, and DDA modifiers).
    pub fn drone_state(&self, drone_item_id: i64, sde: &SdeRegistry) -> Option<DogmaItemState> {
        if self.has_fresh_evaluation() {
            return self.evaluated_drones.get(&drone_item_id).cloned();
        }
        let drones_len = self.drones.len();
        self.compute_evaluated_context(sde)
            .owned_items
            .into_iter()
            .take(drones_len)
            .find(|d| d.item_id == drone_item_id)
    }

    /// Returns the evaluated dogma attribute for an owned drone (`feat:drones.drone-damage-skills`).
    pub fn get_drone_effective_attribute(
        &self,
        drone_item_id: i64,
        attr_id: AttributeId,
        sde: &SdeRegistry,
    ) -> f64 {
        if self.has_fresh_evaluation() {
            if let Some(st) = self.evaluated_drones.get(&drone_item_id) {
                return st.get_attribute(attr_id, sde);
            }
            return self
                .drones
                .iter()
                .find(|(id, _)| *id == drone_item_id)
                .map(|&(id, tid)| DogmaItemState::from_sde(id, tid, sde).get_attribute(attr_id, sde))
                .unwrap_or(0.0);
        }
        if let Some(st) = self.drone_state(drone_item_id, sde) {
            return st.get_attribute(attr_id, sde);
        }
        self.drones
            .iter()
            .find(|(id, _)| *id == drone_item_id)
            .map(|&(id, tid)| DogmaItemState::from_sde(id, tid, sde).get_attribute(attr_id, sde))
            .unwrap_or(0.0)
    }

    /// Returns the evaluated [`DogmaEffectContext`] for the current ship hull, character skills,
    /// and fitted modules, reusing `self.evaluated_context_cache` when `recalculate_stats` is fresh.
    pub fn evaluated_context(&self, sde: &SdeRegistry) -> DogmaEffectContext {
        if let Some(ctx) = self.persisted_context() {
            return ctx.clone();
        }
        self.compute_evaluated_context(sde)
    }

    /// Builds and evaluates a [`DogmaEffectContext`] for the current ship hull, character skills,
    /// and fitted modules over real V24.01 SDE `modifierInfo` records (`DG-1`, `OF-31`).
    fn compute_evaluated_context(&self, sde: &SdeRegistry) -> DogmaEffectContext {
        self.compute_evaluated_context_with_scope(sde, EvalScope::Full)
    }

    /// Evaluates a [`DogmaEffectContext`] under [`EvalScope::Full`] or [`EvalScope::ActorBaseline`].
    pub fn compute_evaluated_context_with_scope(
        &self,
        sde: &SdeRegistry,
        scope: EvalScope,
    ) -> DogmaEffectContext {
        let mut base_ship = self.ship.clone();
        base_ship.modifiers.clear();

        let hull_group = sde
            .types
            .get(&self.ship.type_id)
            .map(|t| t.group_id)
            .unwrap_or(0);
        if hull_group == 963 {
            let mut hi_mod = 0.0;
            let mut med_mod = 0.0;
            let mut low_mod = 0.0;
            let mut tur_mod = 0.0;
            let mut lch_mod = 0.0;
            for m in self.modules.values() {
                if SUBSYSTEM_SLOT_FLAG_RANGE.contains(&m.flag_id)
                    && m.state != ModuleState::Offline
                {
                    if let Some(t) = sde.types.get(&m.type_id) {
                        if let Some(&v) = t.default_attributes.get(&1374) {
                            hi_mod += v;
                        }
                        if let Some(&v) = t.default_attributes.get(&1375) {
                            med_mod += v;
                        }
                        if let Some(&v) = t.default_attributes.get(&1376) {
                            low_mod += v;
                        }
                        if let Some(&v) = t.default_attributes.get(&1368) {
                            tur_mod += v;
                        }
                        if let Some(&v) = t.default_attributes.get(&1369) {
                            lch_mod += v;
                        }
                    }
                }
            }
            base_ship.base_attributes.insert(attr_ids::HI_SLOTS, hi_mod);
            base_ship.base_attributes.insert(attr_ids::MED_SLOTS, med_mod);
            base_ship.base_attributes.insert(attr_ids::LOW_SLOTS, low_mod);
            base_ship
                .base_attributes
                .insert(attr_ids::TURRET_SLOTS_LEFT, tur_mod);
            base_ship
                .base_attributes
                .insert(attr_ids::LAUNCHER_SLOTS_LEFT, lch_mod);
        }

        let mut sorted_modules: Vec<FittedModule> = self
            .modules
            .values()
            .filter(|m| m.state != ModuleState::Offline)
            .cloned()
            .collect();
        // Evaluate T3C subsystems (`flag_id` `125..=132`) before standard modules so subsystem
        // `LocationRequiredSkillModifier` / `LocationGroupModifier` bonuses modify fitted modules
        // before active module effects (e.g. MWD/AB `6730`/`6731` or Covert Cloak `5261`) read module attributes.
        sorted_modules.sort_by_key(|m| {
            let is_subsystem = SUBSYSTEM_SLOT_FLAG_RANGE.contains(&m.flag_id);
            (!is_subsystem, m.flag_id, m.item_id)
        });

        let dummy = DogmaItemState::from_sde(0, 0, sde);
        let mut char_state = DogmaItemState::from_sde(-1, 1373, sde);
        char_state.base_attributes.entry(192).or_insert(2.0);
        char_state.base_attributes.entry(212).or_insert(1.0);
        char_state.base_attributes.entry(458).or_insert(20_000.0);
        let mut ctx = DogmaEffectContext::new(
            dummy.clone(),
            base_ship,
            char_state,
            dummy.clone(),
            dummy.clone(),
            dummy,
        );
        let drones_len = self.drones.len();
        for &(drone_item_id, drone_type_id) in &self.drones {
            ctx.owned_items
                .push(DogmaItemState::from_sde(drone_item_id, drone_type_id, sde));
        }
        for m in &sorted_modules {
            let mut mod_state = DogmaItemState::from_sde(m.item_id, m.type_id, sde);
            for (&attr_id, &val) in &m.dynamic_attribute_overrides {
                mod_state.base_attributes.insert(attr_id, val);
            }
            if let Some(ctid) = m.charge_type_id {
                if let Some(charge_type) = sde.types.get(&ctid) {
                    let charge_state = DogmaItemState::from_sde(m.item_id, ctid, sde);
                    // Propagate missile flight & explosion base attributes onto launcher module state
                    // and register the loaded charge in `ctx.owned_items`.
                    for missile_attr in [37_u16, 281, 653, 654] {
                        if let Some(&val) = charge_type.default_attributes.get(&missile_attr) {
                            mod_state.base_attributes.entry(missile_attr).or_insert(val);
                        }
                    }
                    ctx.owned_items.push(charge_state.clone());
                    for &eid in &charge_type.effect_ids {
                        if let Some(effect) = sde.effects.get(&eid) {
                            for spec in &effect.modifiers {
                                if spec.domain == "otherID" {
                                    if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                                        let snap = charge_state.clone();
                                        vm.execute_on_target_with_effect(
                                            0,
                                            Some(eid),
                                            &snap,
                                            &mut mod_state,
                                            sde,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            ctx.ship_located_items.push(mod_state);
        }
        let mut offline_charged_modules: Vec<&FittedModule> = self
            .modules
            .values()
            .filter(|m| m.state == ModuleState::Offline && m.charge_type_id.is_some())
            .collect();
        offline_charged_modules.sort_by_key(|m| (m.flag_id, m.item_id));
        for m in offline_charged_modules {
            if let Some(ctid) = m.charge_type_id {
                if sde.types.contains_key(&ctid) {
                    ctx.owned_items
                        .push(DogmaItemState::from_sde(m.item_id, ctid, sde));
                }
            }
        }

        // 1. Evaluate trained character skills (`category_id == 16`, passive effects `effect_category == 0`).
        //    First evaluate each skill's self-modifiers (`domain == "itemID"`, e.g. `skillLevel` -> `velocityBonus`),
        //    then apply its cross-domain modifiers (`shipID`, `charID`, `LocationGroupModifier`, `LocationRequiredSkillModifier`, `OwnerRequiredSkillModifier`).
        for (skill_tid, trained_lvl) in build_sorted_active_skills(&self.character_skills) {
            let Some((skill_item_id, skill_type, skill_state)) =
                build_evaluated_skill_state(skill_tid, trained_lvl, sde)
            else {
                continue;
            };
            ctx.item = skill_state;
            for &eid in &skill_type.effect_ids {
                if let Some(effect) = sde.effects.get(&eid) {
                    if effect.effect_category == 0 {
                        for spec in &effect.modifiers {
                            if spec.domain != "itemID" {
                                ctx.apply_modifier_spec_with_effect(
                                    skill_item_id,
                                    Some(eid),
                                    spec,
                                    sde,
                                );
                            }
                        }
                        if let Some(ref spec) = special_skill_effect_spec(skill_tid, skill_type, eid)
                        {
                            ctx.apply_modifier_spec_with_effect(
                                skill_item_id,
                                Some(eid),
                                spec,
                                sde,
                            );
                        }
                    }
                }
            }
        }

        // 1b. Evaluate active character implants (`category_id == 20` or `group_id == 300`, passive effects `effect_category == 0`)
        //     in 3 passes so pirate implant set multipliers (`PreMul` on `charID` via `LocationGroupModifier` grp 300 or
        //     `LocationRequiredSkillModifier` skill 3411) compound across all plugged-in implants before each implant
        //     applies its `shipID` / `charID` bonus (`feat:attributes.implant-sets`).
        let active_implants = stage_and_compound_implants(&mut ctx, &self.implants, sde);

        // Pass 3: Using each implant's set-compounded state in `ctx.char_located_items`, apply `shipID` (and non-`charID`/`itemID`) modifiers.
        for &(char_loc_idx, imp_item_id, imp_tid) in &active_implants {
            let Some(imp_type) = sde.types.get(&imp_tid) else {
                continue;
            };
            ctx.item = ctx.char_located_items[char_loc_idx].clone();
            for &eid in &imp_type.effect_ids {
                if let Some(effect) = sde.effects.get(&eid) {
                    if effect.effect_category == 0 {
                        for spec in &effect.modifiers {
                            if spec.domain != "itemID" && spec.domain != "charID" {
                                ctx.apply_modifier_spec_with_effect(
                                    imp_item_id,
                                    Some(eid),
                                    spec,
                                    sde,
                                );
                            }
                        }
                    }
                }
            }
        }

        // 1c. Evaluate active combat booster drugs (`group_id == 303`, passive effects `effect_category == 0`).
        // Derive side-effect penalty attribute IDs from SDE skill `25538` (`Neurotoxin Control`).
        let penalty_attrs: std::collections::HashSet<u16> = sde
            .types
            .get(&25538)
            .map(|t| {
                t.effect_ids
                    .iter()
                    .filter_map(|eid| sde.effects.get(eid))
                    .flat_map(|eff| eff.modifiers.iter())
                    .filter(|s| s.domain == "charID" && s.group_id == Some(303))
                    .map(|s| s.modified_attribute_id)
                    .collect()
            })
            .unwrap_or_default();
        for (idx, &b_tid) in self.boosters.iter().enumerate() {
            let Some(b_type) = sde.types.get(&b_tid) else {
                continue;
            };
            let b_item_id = -200_000 - (idx as i64);
            let mut b_state = DogmaItemState::from_sde(b_item_id, b_tid, sde);
            for &eid in &b_type.effect_ids {
                if let Some(effect) = sde.effects.get(&eid) {
                    if effect.effect_category == 0 {
                        for spec in &effect.modifiers {
                            if spec.domain == "itemID" {
                                if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                                    let snap = b_state.clone();
                                    vm.execute_on_target_with_effect(
                                        b_item_id,
                                        Some(eid),
                                        &snap,
                                        &mut b_state,
                                        sde,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            // Apply trained character skills (`charID` `LocationGroupModifier` targeting booster group `303`, e.g. `25538 Neurotoxin Control`).
            for (&skill_tid, &trained_lvl) in &self.character_skills {
                if trained_lvl == 0 {
                    continue;
                }
                let Some(skill_type) = sde.types.get(&skill_tid) else {
                    continue;
                };
                let skill_item_id = -50_000 - (skill_tid as i64);
                let mut skill_state = DogmaItemState::from_sde(skill_item_id, skill_tid, sde);
                skill_state
                    .base_attributes
                    .insert(280, f64::from(trained_lvl.min(5)));
                for &eid in &skill_type.effect_ids {
                    if let Some(effect) = sde.effects.get(&eid) {
                        if effect.effect_category == 0 {
                            for spec in &effect.modifiers {
                                if spec.domain == "itemID" {
                                    if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                                        let snap = skill_state.clone();
                                        vm.execute_on_target_with_effect(
                                            skill_item_id,
                                            Some(eid),
                                            &snap,
                                            &mut skill_state,
                                            sde,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                for &eid in &skill_type.effect_ids {
                    if let Some(effect) = sde.effects.get(&eid) {
                        if effect.effect_category == 0 {
                            for spec in &effect.modifiers {
                                if spec.domain == "charID"
                                    && spec.func == "LocationGroupModifier"
                                    && spec.group_id == Some(b_type.group_id)
                                {
                                    if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                                        vm.execute_on_target_with_effect(
                                            skill_item_id,
                                            Some(eid),
                                            &skill_state,
                                            &mut b_state,
                                            sde,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let rolled_side_effects = self.booster_side_effects.get(&b_tid);
            ctx.item = b_state.clone();
            ctx.char_located_items.push(b_state);
            for &eid in &b_type.effect_ids {
                if let Some(effect) = sde.effects.get(&eid) {
                    if effect.effect_category == 0 {
                        let is_side_effect = effect
                            .modifiers
                            .iter()
                            .any(|s| penalty_attrs.contains(&s.modifying_attribute_id));
                        if is_side_effect {
                            if let Some(rolled) = rolled_side_effects {
                                if !rolled.contains(&u32::from(eid)) {
                                    continue;
                                }
                            }
                        }
                        for spec in &effect.modifiers {
                            if spec.domain != "itemID" {
                                ctx.apply_modifier_spec_with_effect(
                                    b_item_id,
                                    Some(eid),
                                    spec,
                                    sde,
                                );
                            }
                        }
                    }
                }
            }
        }

        // 1d. Pre-apply `dbuff` `item_modifiers` targeting `ctx.ship` (such as V24 SDE `dbuff_id = 2544`
        //     `FW Dungeon Effect 1` modifying Battlecruiser `shipBonus*BC*` attributes by `+20%`) before
        //     Step 2 (`hull_type.effect_ids`) snapshots `ctx.ship` to propagate hull bonuses onto modules.
        if scope == EvalScope::Full {
            let mut bursts_by_dbuff: BTreeMap<u32, (i64, Vec<f64>)> = BTreeMap::new();
            for burst in &self.gang_bursts {
                if let Some(dbuff_id) = burst.dbuff_id {
                    bursts_by_dbuff
                        .entry(dbuff_id)
                        .or_insert_with(|| (burst.source_item_id, Vec::new()))
                        .1
                        .push(burst.value);
                }
            }
            for (&dbuff_id, &(source_item_id, ref vals)) in &bursts_by_dbuff {
                if let Some(dbuff) = sde.dbuff_collections.get(&dbuff_id) {
                    let agg_value = aggregate_dbuff_values(&dbuff.aggregate_mode, vals);
                    let op = match dbuff.operation.as_str() {
                        "PostPercent" => ModifierOperator::PostPercent,
                        "PostMul" => ModifierOperator::PostMul,
                        "ModAdd" => ModifierOperator::ModAdd,
                        "PostAssignment" => ModifierOperator::PostAssign,
                        _ => ModifierOperator::PostPercent,
                    };
                    for &aid in &dbuff.item_modifiers {
                        let stacking_penalized = sde.attributes.get(&aid).is_some_and(|a| !a.stackable);
                        ctx.ship.modifiers.push(AttributeModifier {
                            source_item_id,
                            effect_id: None,
                            target_attribute_id: aid,
                            operator: op,
                            value: agg_value,
                            stacking_penalized,
                        });
                    }
                    for &aid in &dbuff.location_modifiers {
                        let stacking_penalized = sde.attributes.get(&aid).is_some_and(|a| !a.stackable);
                        for loc_item in &mut ctx.ship_located_items {
                            loc_item.modifiers.push(AttributeModifier {
                                source_item_id,
                                effect_id: None,
                                target_attribute_id: aid,
                                operator: op,
                                value: agg_value,
                                stacking_penalized,
                            });
                        }
                    }
                    for grp_mod in &dbuff.location_group_modifiers {
                        let stacking_penalized = sde
                            .attributes
                            .get(&grp_mod.attribute_id)
                            .is_some_and(|a| !a.stackable);
                        for loc_item in &mut ctx.ship_located_items {
                            let grp_matches = loc_item.group_id == Some(grp_mod.group_id)
                                || sde.types.get(&loc_item.type_id).map(|t| t.group_id)
                                    == Some(grp_mod.group_id);
                            if grp_matches {
                                loc_item.modifiers.push(AttributeModifier {
                                    source_item_id,
                                    effect_id: None,
                                    target_attribute_id: grp_mod.attribute_id,
                                    operator: op,
                                    value: agg_value,
                                    stacking_penalized,
                                });
                            }
                        }
                    }
                    for srq_mod in &dbuff.location_required_skill_modifiers {
                        let stacking_penalized = sde
                            .attributes
                            .get(&srq_mod.attribute_id)
                            .is_some_and(|a| !a.stackable);
                        let m = AttributeModifier {
                            source_item_id,
                            effect_id: None,
                            target_attribute_id: srq_mod.attribute_id,
                            operator: op,
                            value: agg_value,
                            stacking_penalized,
                        };
                        for loc_item in &mut ctx.ship_located_items {
                            if item_requires_skill(loc_item, srq_mod.skill_id, sde)
                                && !loc_item.modifiers.contains(&m)
                            {
                                loc_item.modifiers.push(m);
                            }
                        }
                        for owned_item in &mut ctx.owned_items {
                            if item_requires_skill(owned_item, srq_mod.skill_id, sde)
                                && !owned_item.modifiers.contains(&m)
                            {
                                owned_item.modifiers.push(m);
                            }
                        }
                    }
                }
            }
        }

        // 2. Evaluate ship hull passive effects (`effect_category == 0`).
        if let Some(hull_type) = sde.types.get(&self.ship.type_id) {
            ctx.item = ctx.ship.clone();
            for &eid in &hull_type.effect_ids {
                if let Some(effect) = sde.effects.get(&eid) {
                    if effect.effect_category == 0 {
                        ctx.apply_effect(self.ship.item_id, effect, sde);
                    }
                }
            }
        }

        // 2b. Evaluate active Tactical Destroyer stance (`group_id == 1306`, passive effects `effect_category == 0`) (`feat:ships.ship-stance`).
        if let Some(stance_tid) = self.active_stance_type_id {
            if let Some(stance_type) = sde.types.get(&stance_tid) {
                let stance_item_id = -300_000_i64;
                let stance_state = DogmaItemState::from_sde(stance_item_id, stance_tid, sde);
                ctx.item = stance_state;
                for &eid in &stance_type.effect_ids {
                    if let Some(effect) = sde.effects.get(&eid) {
                        if effect.effect_category == 0 {
                            ctx.apply_effect(stance_item_id, effect, sde);
                        }
                    }
                }
            }
        }

        // 3. For overloaded modules, evaluate self-targeting overload effects (`effect_category == 5`, `domain == "itemID"`,
        //    such as `3175` `overloadSelfSpeedBonus`, `3174` `overloadSelfRangeBonus`, `3200` `overloadSelfArmorDamageAmountDurationBonus`)
        //    onto the module's own state in `ctx.ship_located_items` before evaluating active effects that read those modified module attributes.
        for (idx, m) in sorted_modules.iter().enumerate() {
            if m.state == ModuleState::Overloaded && !self.pending_overload_modules.contains(&m.item_id) {
                if let Some(mod_type) = sde.types.get(&m.type_id) {
                    for &eid in &mod_type.effect_ids {
                        if let Some(effect) = sde.effects.get(&eid) {
                            if effect.effect_category == 5 {
                                for spec in &effect.modifiers {
                                    if spec.domain == "itemID" {
                                        if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                                            let snap = ctx.ship_located_items[idx].clone();
                                            vm.execute_on_target_with_effect(
                                                m.item_id,
                                                Some(eid),
                                                &snap,
                                                &mut ctx.ship_located_items[idx],
                                                sde,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 4. Evaluate fitted modules in two passes:
        //    Pass 1: apply self-modifiers (`itemID`) and all passive/online/active/overloaded
        //            effects onto `ctx.ship`, `ctx.character`, and `ctx.ship_located_items` without
        //            overwriting self-targeted `Location*` modifiers on `ctx.ship_located_items[idx]`.
        let mut active_prop_modules: Vec<(i64, u16, usize)> = Vec::new();
        for (idx, m) in sorted_modules.iter().enumerate() {
            let Some(mod_type) = sde.types.get(&m.type_id) else {
                continue;
            };
            let is_pending_pre_overload =
                m.state == ModuleState::Overloaded && self.pending_overload_modules.contains(&m.item_id);
            let is_active =
                matches!(m.state, ModuleState::Active | ModuleState::Overloaded) && !is_pending_pre_overload;
            let is_actively_overloaded = m.state == ModuleState::Overloaded && !is_pending_pre_overload;
            for &eid in &mod_type.effect_ids {
                if let Some(effect) = sde.effects.get(&eid) {
                    let should_apply = match effect.effect_category {
                        0 | 4 => true,
                        1..=3 => is_active,
                        _ => false,
                    };
                    if should_apply {
                        for spec in &effect.modifiers {
                            if spec.domain == "itemID" {
                                if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                                    let snap = ctx.ship_located_items[idx].clone();
                                    vm.execute_on_target_with_effect(
                                        m.item_id,
                                        Some(eid),
                                        &snap,
                                        &mut ctx.ship_located_items[idx],
                                        sde,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            let mod_state = ctx.ship_located_items[idx].clone();
            ctx.item = mod_state.clone();

            for &eid in &mod_type.effect_ids {
                if let Some(effect) = sde.effects.get(&eid) {
                    let should_apply = match effect.effect_category {
                        0 | 4 => true,
                        1..=3 => is_active,
                        5 => is_actively_overloaded,
                        _ => false,
                    };
                    let skip_actor_managed = scope == EvalScope::ActorBaseline
                        && is_active
                        && (matches!(eid, 6730 | 6731 | 607 | 980 | 3380 | 5945 | 7142)
                            || (effect.effect_category == 1 && effect.name.starts_with("cloaking"))
                            || effect.name == "warpDisruptSphere"
                            || effect.name.starts_with("massEntangler")
                            || (matches!(mod_type.group_id, 899 | 2008)
                                && effect.effect_category == 1));
                    if should_apply && !skip_actor_managed {
                        for spec in &effect.modifiers {
                            if spec.domain == "itemID" {
                                continue;
                            }
                            if scope == EvalScope::ActorBaseline
                                && is_active
                                && matches!(mod_type.group_id, 515 | 1815)
                                && matches!(
                                    spec.modified_attribute_id,
                                    attr_ids::MAX_VELOCITY | attr_ids::MASS
                                )
                            {
                                continue;
                            }
                            ctx.apply_modifier_spec_with_effect(
                                m.item_id,
                                Some(eid),
                                spec,
                                sde,
                            );
                        }
                    }
                    // Active Siege (`6582`) and Bastion (`6658`) grant full EWAR and remote assistance/repair immunity (`feat:dogma.ewar-resistance-attributes`).
                    if is_active && matches!(eid, 6582 | 6658) {
                        for resist_attr in [2045_u16, 2112, 2113, 2114, 2115, 2116, 2135] {
                            ctx.ship.add_modifier(AttributeModifier {
                                source_item_id: m.item_id,
                                effect_id: Some(eid),
                                target_attribute_id: resist_attr,
                                operator: ModifierOperator::PostPercent,
                                value: -100.0,
                                stacking_penalized: false,
                            });
                        }
                    }
                    // Engine propulsion effects (`6730` MWD, `6731` Afterburner) have empty `modifiers` in `dogmaeffects.fsdbinary`
                    // and read the module's effective `SPEED_FACTOR` and `SPEED_BOOST_FACTOR` against total ship mass (`#860`).
                    if scope == EvalScope::Full && is_active && matches!(eid, 6730 | 6731) {
                        let mass_attr_id = propulsion_mass_addition_attr_id(&mod_state, sde);
                        let mut nodes = vec![DogmaExpressionNode {
                            opcode: DogmaVmOpcode::AddItmMod,
                            value_f64: None,
                            attribute_id: Some(attr_ids::MASS),
                            operator: Some(ModifierOperator::ModAdd),
                            arg1: None,
                            arg2: Some(Box::new(DogmaExpressionNode {
                                opcode: DogmaVmOpcode::GetAttr,
                                value_f64: None,
                                attribute_id: Some(mass_attr_id),
                                operator: None,
                                arg1: None,
                                arg2: None,
                            })),
                        }];
                        if eid == 6730 {
                            let sig_bonus_attr = if mod_state.get_attribute(554, sde) > 0.0 {
                                554
                            } else if mod_state.get_attribute(986, sde) > 0.0 {
                                986
                            } else {
                                0
                            };
                            if sig_bonus_attr != 0 {
                                nodes.push(DogmaExpressionNode {
                                    opcode: DogmaVmOpcode::AddItmMod,
                                    value_f64: None,
                                    attribute_id: Some(attr_ids::SIGNATURE_RADIUS),
                                    operator: Some(ModifierOperator::PostPercent),
                                    arg1: None,
                                    arg2: Some(Box::new(DogmaExpressionNode {
                                        opcode: DogmaVmOpcode::GetAttr,
                                        value_f64: None,
                                        attribute_id: Some(sig_bonus_attr),
                                        operator: None,
                                        arg1: None,
                                        arg2: None,
                                    })),
                                });
                            }
                        }
                        for node in nodes {
                            node.execute_on_target_with_effect(
                                m.item_id,
                                Some(eid),
                                &mod_state,
                                &mut ctx.ship,
                                sde,
                            );
                        }
                        active_prop_modules.push((m.item_id, eid, idx));
                    }
                }
            }
        }

        // Apply active propulsion velocity boosts after all Pass 1 hull/plate/prop mass modifiers
        // have accumulated on `ctx.ship` (`(speedFactor/100) * speedBoostFactor / (mass + massAddition)`).
        if !active_prop_modules.is_empty() {
            let total_mass = ctx.ship.get_attribute(attr_ids::MASS, sde);
            for (item_id, eid, idx) in active_prop_modules {
                let mod_state = &ctx.ship_located_items[idx];
                let speed_factor = mod_state.get_attribute(attr_ids::SPEED_FACTOR, sde);
                let speed_boost_factor = mod_state.get_attribute(567, sde);
                let boost = compute_propulsion_speed_boost(
                    speed_factor,
                    speed_boost_factor,
                    total_mass,
                    0.0,
                );
                if boost > 0.0 {
                    ctx.ship.add_modifier(AttributeModifier {
                        source_item_id: item_id,
                        effect_id: Some(eid),
                        target_attribute_id: attr_ids::MAX_VELOCITY,
                        operator: ModifierOperator::PostPercent,
                        value: boost * 100.0,
                        stacking_penalized: false,
                    });
                }
            }
        }

        //    Pass 2: read final evaluated `CPU`, `POWER`, and `UPGRADE_COST` from `ctx.ship_located_items[idx]`
        //            (including all rig drawbacks and cross-module bonuses) to accumulate fitting loads.
        for (idx, m) in sorted_modules.iter().enumerate() {
            if !sde.types.contains_key(&m.type_id) {
                continue;
            }
            let mod_state = ctx.ship_located_items[idx].clone();
            let cpu_need = mod_state.get_attribute(attr_ids::CPU, sde);
            let pg_need = mod_state.get_attribute(attr_ids::POWER, sde);
            let cal_need = mod_state.get_attribute(attr_ids::UPGRADE_COST, sde);

            if cpu_need > 0.0 {
                let expr = DogmaExpressionNode {
                    opcode: DogmaVmOpcode::AddItmMod,
                    value_f64: None,
                    attribute_id: Some(attr_ids::CPU_LOAD),
                    operator: Some(ModifierOperator::ModAdd),
                    arg1: None,
                    arg2: Some(Box::new(DogmaExpressionNode {
                        opcode: DogmaVmOpcode::GetAttr,
                        value_f64: None,
                        attribute_id: Some(attr_ids::CPU),
                        operator: None,
                        arg1: None,
                        arg2: None,
                    })),
                };
                expr.execute_on_target_with_effect(m.item_id, Some(16), &mod_state, &mut ctx.ship, sde);
            }
            if pg_need > 0.0 {
                let expr = DogmaExpressionNode {
                    opcode: DogmaVmOpcode::AddItmMod,
                    value_f64: None,
                    attribute_id: Some(attr_ids::POWER_LOAD),
                    operator: Some(ModifierOperator::ModAdd),
                    arg1: None,
                    arg2: Some(Box::new(DogmaExpressionNode {
                        opcode: DogmaVmOpcode::GetAttr,
                        value_f64: None,
                        attribute_id: Some(attr_ids::POWER),
                        operator: None,
                        arg1: None,
                        arg2: None,
                    })),
                };
                expr.execute_on_target_with_effect(m.item_id, Some(16), &mod_state, &mut ctx.ship, sde);
            }
            if cal_need > 0.0 {
                let expr = DogmaExpressionNode {
                    opcode: DogmaVmOpcode::AddItmMod,
                    value_f64: None,
                    attribute_id: Some(attr_ids::UPGRADE_CAPACITY),
                    operator: Some(ModifierOperator::ModSub),
                    arg1: None,
                    arg2: Some(Box::new(DogmaExpressionNode {
                        opcode: DogmaVmOpcode::GetAttr,
                        value_f64: None,
                        attribute_id: Some(attr_ids::UPGRADE_COST),
                        operator: None,
                        arg1: None,
                        arg2: None,
                    })),
                };
                expr.execute_on_target_with_effect(
                    m.item_id,
                    Some(2663),
                    &mod_state,
                    &mut ctx.ship,
                    sde,
                );
            }
        }

        // 5. Evaluate active hostile EWAR modules projected onto this ship (`feat:modules.tracking-disruptor`, `feat:dogma.ewar-resistance-attributes`, `DG-5`).
        let weapon_disruption_resist = ctx.ship.get_attribute(2113, sde).clamp(0.0, 1.0);
        let sensor_dampener_resist = ctx.ship.get_attribute(2112, sde).clamp(0.0, 1.0);
        let target_painter_resist = ctx.ship.get_attribute(2114, sde).clamp(0.0, 1.0);
        let stasis_webifier_resist = ctx.ship.get_attribute(2115, sde).clamp(0.0, 1.0);

        for proj in &self.projected_ewar {
            let optimal = proj.effective_module.get_attribute(attr_ids::MAX_RANGE, sde);
            let falloff = get_module_falloff(&proj.effective_module, sde);
            let att = compute_falloff_attenuation(proj.distance, optimal, falloff);
            let proj_type = sde.types.get(&proj.source_module_type_id);

            let is_tracking_disruptor = proj_type
                .is_some_and(|t| t.effect_ids.contains(&6424))
                || proj.effective_module.base_attributes.contains_key(&767);
            if is_tracking_disruptor {
                let eff_scale = att * weapon_disruption_resist;
                let opt_bonus = proj.effective_module.get_attribute(351, sde) * eff_scale;
                let fall_bonus = proj.effective_module.get_attribute(349, sde) * eff_scale;
                let track_bonus = proj.effective_module.get_attribute(767, sde) * eff_scale;
                for (target_attr_id, bonus_pct) in [
                    (attr_ids::MAX_RANGE, opt_bonus),
                    (attr_ids::FALLOFF, fall_bonus),
                    (attr_ids::TRACKING_SPEED, track_bonus),
                ] {
                    if bonus_pct.abs() > 1e-9 {
                        let m = AttributeModifier {
                            source_item_id: proj.source_module_id,
                            effect_id: Some(6424),
                            target_attribute_id: target_attr_id,
                            operator: ModifierOperator::PostPercent,
                            value: bonus_pct,
                            stacking_penalized: true,
                        };
                        ctx.ship.modifiers.push(m);
                        for loc_item in &mut ctx.ship_located_items {
                            loc_item.modifiers.push(m);
                        }
                    }
                }
            }

            let is_guidance_disruptor = proj_type
                .is_some_and(|t| t.effect_ids.contains(&6423))
                || proj.effective_module.base_attributes.contains_key(&848);
            if is_guidance_disruptor {
                let eff_scale = att * weapon_disruption_resist;
                let vel_bonus = proj.effective_module.get_attribute(547, sde) * eff_scale;
                let delay_bonus = proj.effective_module.get_attribute(596, sde) * eff_scale;
                let aoe_vel_bonus = proj.effective_module.get_attribute(847, sde) * eff_scale;
                let aoe_cloud_bonus = proj.effective_module.get_attribute(848, sde) * eff_scale;
                for (target_attr_id, bonus_pct) in [
                    (attr_ids::MAX_VELOCITY, vel_bonus),
                    (281u16, delay_bonus),
                    (653u16, aoe_vel_bonus),
                    (654u16, aoe_cloud_bonus),
                ] {
                    if bonus_pct.abs() > 1e-9 {
                        let m = AttributeModifier {
                            source_item_id: proj.source_module_id,
                            effect_id: Some(6423),
                            target_attribute_id: target_attr_id,
                            operator: ModifierOperator::PostPercent,
                            value: bonus_pct,
                            stacking_penalized: true,
                        };
                        for loc_item in &mut ctx.ship_located_items {
                            loc_item.modifiers.push(m);
                        }
                        for owned_item in &mut ctx.owned_items {
                            owned_item.modifiers.push(m);
                        }
                    }
                }
            }

            let is_sensor_dampener = proj_type.is_some_and(|t| t.group_id == 208)
                || proj.effective_module.base_attributes.contains_key(&566);
            if is_sensor_dampener {
                let eff_scale = att * sensor_dampener_resist;
                let scan_res_bonus = proj.effective_module.get_attribute(566, sde) * eff_scale;
                let range_bonus = proj.effective_module.get_attribute(309, sde) * eff_scale;
                for (target_attr_id, bonus_pct) in [
                    (attr_ids::SCAN_RESOLUTION, scan_res_bonus),
                    (attr_ids::MAX_TARGET_RANGE, range_bonus),
                ] {
                    if bonus_pct.abs() > 1e-9 {
                        ctx.ship.modifiers.push(AttributeModifier {
                            source_item_id: proj.source_module_id,
                            effect_id: None,
                            target_attribute_id: target_attr_id,
                            operator: ModifierOperator::PostPercent,
                            value: bonus_pct,
                            stacking_penalized: true,
                        });
                    }
                }
            }

            let is_target_painter = proj_type.is_some_and(|t| t.group_id == 379);
            if is_target_painter {
                let sig_bonus =
                    proj.effective_module.get_attribute(554, sde) * att * target_painter_resist;
                if sig_bonus.abs() > 1e-9 {
                    ctx.ship.modifiers.push(AttributeModifier {
                        source_item_id: proj.source_module_id,
                        effect_id: None,
                        target_attribute_id: attr_ids::SIGNATURE_RADIUS,
                        operator: ModifierOperator::PostPercent,
                        value: sig_bonus,
                        stacking_penalized: true,
                    });
                }
            }

            let is_stasis_webifier = proj_type.is_some_and(|t| t.group_id == 65);
            if scope == EvalScope::Full && is_stasis_webifier {
                let speed_bonus =
                    proj.effective_module.get_attribute(20, sde) * att * stasis_webifier_resist;
                if speed_bonus.abs() > 1e-9 {
                    ctx.ship.modifiers.push(AttributeModifier {
                        source_item_id: proj.source_module_id,
                        effect_id: None,
                        target_attribute_id: attr_ids::MAX_VELOCITY,
                        operator: ModifierOperator::PostPercent,
                        value: speed_bonus,
                        stacking_penalized: true,
                    });
                }
            }
        }

        // 6. Apply any explicit ship-level gang burst modifiers.
        if scope == EvalScope::Full {
            for burst in &self.gang_bursts {
                for m in &burst.modifiers {
                    ctx.ship.modifiers.push(*m);
                }
            }
        }

        // 7. Finalize loaded charge states in `ctx.owned_items[drones_len..]`:
        //    - Merge non-structural launcher modifiers (`mod_state.modifiers`) onto the charge so
        //      launcher/hull/rig `Location*` modifiers (e.g. missile velocity/delay/AoE or crystal volatility)
        //      are reflected directly on the persisted charge state.
        //    - Propagate `ctx.character`'s evaluated `missileDamageMultiplier` (`212`, modified by
        //      Ballistic Control Systems, Warhead Calefaction rigs, and missile implants) onto missile charges.
        let missile_dmg_mult = ctx.character.get_attribute(212, sde);
        let apply_missile_mult = (missile_dmg_mult - 1.0).abs() > 1e-12;
        for ch in ctx.owned_items.iter_mut().skip(drones_len) {
            let launcher_id = ch.item_id;
            if let Some(mod_state) = ctx
                .ship_located_items
                .iter()
                .find(|m| m.item_id == launcher_id)
            {
                for m in &mod_state.modifiers {
                    if !matches!(m.target_attribute_id, 9 | 30 | 50 | 1153 | 1211)
                        && !ch.modifiers.contains(m)
                    {
                        ch.modifiers.push(*m);
                    }
                }
            }
            if apply_missile_mult {
                let charge_type = sde.types.get(&ch.type_id);
                let launcher_type = self
                    .modules
                    .get(&launcher_id)
                    .and_then(|lm| sde.types.get(&lm.type_id));
                let is_missile_charge = charge_type.is_some_and(|ct| {
                    ct.effect_ids.iter().any(|&eid| matches!(eid, 9 | 104))
                        || matches!(
                            ct.group_id,
                            89 | 384..=387
                                | 394..=396
                                | 476
                                | 648
                                | 653..=657
                                | 772
                                | 1010
                                | 1019
                                | 1546
                                | 1547
                                | 1677
                                | 1678
                        )
                }) || launcher_type.is_some_and(|lt| {
                    lt.effect_ids.contains(&101)
                        || matches!(
                            lt.group_id,
                            506..=511 | 524 | 771 | 1245 | 1674 | 4500 | 4805 | 4807
                        )
                }) || item_requires_skill(ch, 3319, sde);
                if is_missile_charge {
                    for dmg_attr in [
                        attr_ids::EM_DAMAGE,
                        attr_ids::EXPLOSIVE_DAMAGE,
                        attr_ids::KINETIC_DAMAGE,
                        attr_ids::THERMAL_DAMAGE,
                    ] {
                        let has_dmg = ch.base_attributes.get(&dmg_attr).copied().unwrap_or(0.0)
                            != 0.0
                            || ch
                                .modifiers
                                .iter()
                                .any(|m| m.target_attribute_id == dmg_attr);
                        if has_dmg {
                            ch.modifiers.push(AttributeModifier {
                                source_item_id: -1,
                                effect_id: None,
                                target_attribute_id: dmg_attr,
                                operator: ModifierOperator::PostMul,
                                value: missile_dmg_mult,
                                stacking_penalized: false,
                            });
                        }
                    }
                }
            }
        }

        ctx
    }

    /// Inserts or updates a hostile projected EWAR effect on this ship and recalculates stats.
    pub fn upsert_projected_ewar(&mut self, effect: ProjectedEwarEffect, sde: &SdeRegistry) {
        if let Some(existing) = self
            .projected_ewar
            .iter_mut()
            .find(|e| e.source_module_id == effect.source_module_id)
        {
            *existing = effect;
        } else {
            self.projected_ewar.push(effect);
        }
        self.recalculate_stats(sde);
    }

    /// Removes a hostile projected EWAR effect by `source_module_id` and recalculates stats.
    pub fn remove_projected_ewar(&mut self, source_module_id: i64, sde: &SdeRegistry) -> bool {
        let before = self.projected_ewar.len();
        self.projected_ewar
            .retain(|e| e.source_module_id != source_module_id);
        let removed = self.projected_ewar.len() < before;
        if removed {
            self.recalculate_stats(sde);
        }
        removed
    }

    /// Evaluates the ship's passive hull effects, character skill effects (`category_id == 16`),
    /// and fitted module passive/online/active/overload effects through [`DogmaEffectContext`]
    /// over real V24.01 SDE `modifierInfo` records, persisting the evaluated
    /// context, module states, charge states, and drone states on `self`.
    ///
    /// Does not mutate `pending_overload_modules` (`CMB-57`); module state transitions
    /// maintain queued overload membership explicitly.
    pub fn recalculate_stats(&mut self, sde: &SdeRegistry) {
        let mut hi_mod = 0.0;
        let mut med_mod = 0.0;
        let mut low_mod = 0.0;
        let mut tur_mod = 0.0;
        let mut lch_mod = 0.0;
        for m in self.modules.values() {
            if SUBSYSTEM_SLOT_FLAG_RANGE.contains(&m.flag_id) {
                if let Some(t) = sde.types.get(&m.type_id) {
                    if let Some(&v) = t.default_attributes.get(&1374) {
                        hi_mod += v;
                    }
                    if let Some(&v) = t.default_attributes.get(&1375) {
                        med_mod += v;
                    }
                    if let Some(&v) = t.default_attributes.get(&1376) {
                        low_mod += v;
                    }
                    if let Some(&v) = t.default_attributes.get(&1368) {
                        tur_mod += v;
                    }
                    if let Some(&v) = t.default_attributes.get(&1369) {
                        lch_mod += v;
                    }
                }
            }
        }
        let hull_group = sde
            .types
            .get(&self.ship.type_id)
            .map(|t| t.group_id)
            .unwrap_or(0);
        if hull_group == 963 {
            self.ship.base_attributes.insert(attr_ids::HI_SLOTS, hi_mod);
            self.ship.base_attributes.insert(attr_ids::MED_SLOTS, med_mod);
            self.ship.base_attributes.insert(attr_ids::LOW_SLOTS, low_mod);
            self.ship
                .base_attributes
                .insert(attr_ids::TURRET_SLOTS_LEFT, tur_mod);
            self.ship
                .base_attributes
                .insert(attr_ids::LAUNCHER_SLOTS_LEFT, lch_mod);
        }

        let ctx = self.compute_evaluated_context(sde);
        let drones_len = self.drones.len();
        self.ship = ctx.ship.clone();
        self.evaluated_modules = ctx
            .ship_located_items
            .iter()
            .map(|m| (m.item_id, m.clone()))
            .collect();
        self.evaluated_drones = ctx
            .owned_items
            .iter()
            .take(drones_len)
            .map(|d| (d.item_id, d.clone()))
            .collect();
        self.evaluated_charges = ctx
            .owned_items
            .iter()
            .skip(drones_len)
            .map(|c| (c.item_id, c.clone()))
            .collect();
        self.evaluated_context_cache = Some(Box::new(ctx));
        self.has_evaluated = true;
        self.eval_inputs_snapshot = Some(Box::new(EvalInputsSnapshot::from_engine(self)));
    }

    /// Returns the evaluated [`DogmaItemState`] of a fitted module (including character skill,
    /// ship hull bonus, and overload modifiers applied through [`DogmaEffectContext`]).
    pub fn module_state(&self, module_item_id: i64, sde: &SdeRegistry) -> Option<DogmaItemState> {
        if self.has_fresh_evaluation() {
            return self.evaluated_modules.get(&module_item_id).cloned();
        }
        self.compute_evaluated_context(sde)
            .ship_located_items
            .into_iter()
            .find(|m| m.item_id == module_item_id)
    }

    /// Returns the evaluated dogma attribute for a fitted module after character skills, hull bonuses, and modifiers (`DG-1`, `MN-01`).
    pub fn get_module_effective_attribute(&self, module_item_id: i64, attr_id: AttributeId, sde: &SdeRegistry) -> f64 {
        if self.has_fresh_evaluation() {
            if let Some(st) = self.evaluated_modules.get(&module_item_id) {
                return st.get_attribute(attr_id, sde);
            }
            return self
                .modules
                .get(&module_item_id)
                .map(|m| {
                    let mut st = DogmaItemState::from_sde(module_item_id, m.type_id, sde);
                    for (&aid, &val) in &m.dynamic_attribute_overrides {
                        st.base_attributes.insert(aid, val);
                    }
                    st.get_attribute(attr_id, sde)
                })
                .unwrap_or(0.0);
        }
        if let Some(st) = self.module_state(module_item_id, sde) {
            return st.get_attribute(attr_id, sde);
        }
        self.modules
            .get(&module_item_id)
            .map(|m| {
                let mut st = DogmaItemState::from_sde(module_item_id, m.type_id, sde);
                for (&aid, &val) in &m.dynamic_attribute_overrides {
                    st.base_attributes.insert(aid, val);
                }
                st.get_attribute(attr_id, sde)
            })
            .unwrap_or(0.0)
    }

    /// Returns the evaluated [`DogmaItemState`] of the charge loaded in `launcher_module_id`.
    pub fn charge_state(&self, launcher_module_id: i64, sde: &SdeRegistry) -> Option<DogmaItemState> {
        if self.has_fresh_evaluation() {
            return self.evaluated_charges.get(&launcher_module_id).cloned();
        }
        let drones_len = self.drones.len();
        self.compute_evaluated_context(sde)
            .owned_items
            .into_iter()
            .skip(drones_len)
            .find(|c| c.item_id == launcher_module_id)
    }

    /// Returns the evaluated dogma attribute for a charge loaded in `launcher_module_id` (such as a missile affected by skills, BCS, and Guidance Disruptors).
    pub fn get_charge_effective_attribute(
        &self,
        launcher_module_id: i64,
        attr_id: AttributeId,
        sde: &SdeRegistry,
    ) -> f64 {
        if self.has_fresh_evaluation() {
            if let Some(ch) = self.evaluated_charges.get(&launcher_module_id) {
                let val = ch.get_attribute(attr_id, sde);
                if val != 0.0 || ch.base_attributes.contains_key(&attr_id) {
                    return val;
                }
            }
            return self.get_module_effective_attribute(launcher_module_id, attr_id, sde);
        }
        if let Some(ch) = self.charge_state(launcher_module_id, sde) {
            let val = ch.get_attribute(attr_id, sde);
            if val != 0.0 || ch.base_attributes.contains_key(&attr_id) {
                return val;
            }
        }
        self.get_module_effective_attribute(launcher_module_id, attr_id, sde)
    }

    /// Returns the effective evaluated [`DogmaItemState`] of a module (fitted or hypothetical),
    /// including character skill bonuses, overload bonuses, and any loaded charge/script modifiers.
    pub fn build_effective_module_state(
        &self,
        module_item_id: i64,
        module_type_id: TypeId,
        overloaded: bool,
        sde: &SdeRegistry,
    ) -> DogmaItemState {
        if overloaded
            && self.modules.get(&module_item_id).is_some_and(|m| {
                m.state != ModuleState::Overloaded
                    || self.pending_overload_modules.contains(&module_item_id)
            })
        {
            let mut tmp = self.clone();
            tmp.pending_overload_modules.remove(&module_item_id);
            if let Some(m) = tmp.modules.get_mut(&module_item_id) {
                m.state = ModuleState::Overloaded;
            }
            if let Some(state) = tmp.module_state(module_item_id, sde) {
                return state;
            }
        }
        if let Some(state) = self.module_state(module_item_id, sde) {
            return state;
        }
        let mut state = DogmaItemState::from_sde(module_item_id, module_type_id, sde);

        let charge_type_id = self
            .modules
            .get(&module_item_id)
            .and_then(|m| m.charge_type_id);

        if let Some(ctid) = charge_type_id {
            if let Some(charge_type) = sde.types.get(&ctid) {
                let charge_state = DogmaItemState::from_sde(0, ctid, sde);
                for &eid in &charge_type.effect_ids {
                    if let Some(effect) = sde.effects.get(&eid) {
                        for spec in &effect.modifiers {
                            if spec.domain == "otherID" {
                                if let Some(vm) = compile_modifier_spec_to_vm(spec, false) {
                                    let snap = charge_state.clone();
                                    vm.execute_on_target_with_effect(
                                        0,
                                        Some(eid),
                                        &snap,
                                        &mut state,
                                        sde,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        state
    }

    /// Captures persisted stance and overloaded-module state so world-state storage can
    /// reconstruct this [`ShipFittingEngine`] after cache eviction or restart (`#861`).
    pub fn persisted_inputs(&self) -> PersistedFitInputs {
        let overloaded_modules = self
            .modules
            .values()
            .filter(|m| m.state == ModuleState::Overloaded)
            .map(|m| m.item_id)
            .collect();
        PersistedFitInputs {
            active_stance_type_id: self.active_stance_type_id,
            last_stance_switch_ms: self.last_stance_switch_ms,
            overloaded_modules,
        }
    }

    /// Rehydrates persisted stance, stance cooldown timestamp, and overloaded module states (`#861`).
    pub fn apply_persisted_inputs(&mut self, inputs: &PersistedFitInputs, sde: &SdeRegistry) {
        if let Some(stance_tid) = inputs.active_stance_type_id {
            if Self::t3d_stance_belongs_to_hull(self.ship.type_id, stance_tid) {
                self.active_stance_type_id = Some(stance_tid);
            }
        }
        if inputs.last_stance_switch_ms.is_some() {
            self.last_stance_switch_ms = inputs.last_stance_switch_ms;
        }
        let mut changed = false;
        for &mid in &inputs.overloaded_modules {
            if let Some(m) = self.modules.get_mut(&mid) {
                match m.state {
                    ModuleState::Active => {
                        self.pending_overload_modules.remove(&mid);
                        m.state = ModuleState::Overloaded;
                        changed = true;
                    }
                    ModuleState::Online => {
                        m.state = ModuleState::Overloaded;
                        self.pending_overload_modules.insert(mid);
                        changed = true;
                    }
                    _ => {}
                }
            }
        }
        if changed || self.active_stance_type_id.is_some() {
            self.recalculate_stats(sde);
        }
    }

    /// Projects this fitting into an immutable [`FitProjection`] snapshot (`#922`, `#834`, `#859`, `#860`).
    ///
    /// - `baseline` is evaluated under [`EvalScope::ActorBaseline`] (excluding active propulsion,
    ///   cloak speed penalty, HIC WDFG, and gang burst `dbuff`s so the system actor does not
    ///   double-apply them).
    /// - `modules` and `propulsion` are evaluated under [`EvalScope::Full`] (including skills,
    ///   implants, boosters, stance, overload, loaded charges, and projected EWAR) with propulsion
    ///   velocity boost computed as `(speedFactor / 100.0) * speedBoostFactor / (baseline_mass + massAddition)`.
    pub fn to_projection(&self, rev: FitRev, sde: &SdeRegistry) -> FitProjection {
        let baseline_ctx = self.compute_evaluated_context_with_scope(sde, EvalScope::ActorBaseline);
        let full_ctx = self.evaluated_context(sde);

        let get_ship_or = |ctx: &DogmaEffectContext, attr_id: AttributeId, fallback: f64| -> f64 {
            if ctx.ship.base_attributes.contains_key(&attr_id)
                || sde.attributes.contains_key(&attr_id)
                || ctx.ship.modifiers.iter().any(|m| m.target_attribute_id == attr_id)
            {
                ctx.ship.get_attribute(attr_id, sde)
            } else {
                fallback
            }
        };

        let base_vel = get_ship_or(&baseline_ctx, attr_ids::MAX_VELOCITY, 200.0);
        let base_mass = get_ship_or(&baseline_ctx, attr_ids::MASS, 1_000_000.0).max(1.0);
        let base_agility = get_ship_or(&baseline_ctx, attr_ids::AGILITY, 1.0);
        let base_sig = get_ship_or(&baseline_ctx, attr_ids::SIGNATURE_RADIUS, 35.0);
        let max_shield_hp = get_ship_or(&baseline_ctx, attr_ids::SHIELD_CAPACITY, 450.0);
        let max_armor_hp = get_ship_or(&baseline_ctx, attr_ids::ARMOR_HP, 350.0);
        let max_structure_hp = get_ship_or(&baseline_ctx, attr_ids::HP_STRUCT, 350.0);
        let raw_cap = get_ship_or(&baseline_ctx, attr_ids::CAPACITOR_CAPACITY, 250.0);
        let max_capacitor = if raw_cap <= 0.0 {
            if self.ship.type_id == 670 { 100.0 } else { 250.0 }
        } else {
            raw_cap
        };
        let shield_recharge_time_ms =
            get_ship_or(&baseline_ctx, attr_ids::SHIELD_RECHARGE_RATE, 120_000.0);
        let capacitor_recharge_time_ms =
            get_ship_or(&baseline_ctx, attr_ids::RECHARGE_RATE, 120_000.0);
        let shield_resonance = [
            get_ship_or(&baseline_ctx, attr_ids::SHIELD_EM_DAMAGE_RESONANCE, 1.0),
            get_ship_or(&baseline_ctx, attr_ids::SHIELD_THERMAL_DAMAGE_RESONANCE, 0.8),
            get_ship_or(&baseline_ctx, attr_ids::SHIELD_KINETIC_DAMAGE_RESONANCE, 0.6),
            get_ship_or(&baseline_ctx, attr_ids::SHIELD_EXPLOSIVE_DAMAGE_RESONANCE, 0.5),
        ];
        let armor_resonance = [
            get_ship_or(&baseline_ctx, attr_ids::ARMOR_EM_DAMAGE_RESONANCE, 0.5),
            get_ship_or(&baseline_ctx, attr_ids::ARMOR_THERMAL_DAMAGE_RESONANCE, 0.65),
            get_ship_or(&baseline_ctx, attr_ids::ARMOR_KINETIC_DAMAGE_RESONANCE, 0.75),
            get_ship_or(&baseline_ctx, attr_ids::ARMOR_EXPLOSIVE_DAMAGE_RESONANCE, 0.9),
        ];
        let structure_resonance = [
            get_ship_or(&baseline_ctx, attr_ids::EM_DAMAGE_RESONANCE, 0.67),
            get_ship_or(&baseline_ctx, attr_ids::THERMAL_DAMAGE_RESONANCE, 0.67),
            get_ship_or(&baseline_ctx, attr_ids::KINETIC_DAMAGE_RESONANCE, 0.67),
            get_ship_or(&baseline_ctx, attr_ids::EXPLOSIVE_DAMAGE_RESONANCE, 0.67),
        ];
        let base_ws = get_ship_or(&baseline_ctx, 1281, 1.0);
        let ws_mult = get_ship_or(&baseline_ctx, attr_ids::WARP_SPEED_MULTIPLIER, 3.0);
        let warp_speed_au_s =
            (if base_ws > 0.0 { base_ws } else { 1.0 }) * (if ws_mult > 0.0 { ws_mult } else { 3.0 });
        let ship_max_targets =
            get_ship_or(&baseline_ctx, attr_ids::MAX_LOCKED_TARGETS, 12.0).max(0.0);
        let char_max_targets = baseline_ctx
            .character
            .get_attribute(attr_ids::MAX_LOCKED_TARGETS, sde)
            .max(0.0);
        let max_locked_targets = ship_max_targets.min(char_max_targets).floor() as usize;
        let max_target_range = get_ship_or(&baseline_ctx, attr_ids::MAX_TARGET_RANGE, 25_000.0);
        let scan_resolution = get_ship_or(&baseline_ctx, attr_ids::SCAN_RESOLUTION, 400.0);

        let baseline = CombatBaseline {
            max_velocity: base_vel,
            mass: base_mass,
            agility: base_agility,
            signature_radius: base_sig,
            max_shield_hp,
            max_armor_hp,
            max_structure_hp,
            max_capacitor,
            shield_recharge_time_ms,
            capacitor_recharge_time_ms,
            shield_resonance,
            armor_resonance,
            structure_resonance,
            warp_speed_au_s,
            max_locked_targets,
            max_target_range,
            scan_resolution,
        };

        let drones_len = self.drones.len();
        let mut modules = HashMap::with_capacity(self.modules.len());
        let mut active_propulsion: Option<PropulsionParams> = None;

        for (&module_id, fitted) in &self.modules {
            let mod_type = sde.types.get(&fitted.type_id);
            let mut mod_state = full_ctx
                .ship_located_items
                .iter()
                .find(|i| i.item_id == module_id)
                .cloned()
                .unwrap_or_else(|| {
                    let mut s = DogmaItemState::from_sde(module_id, fitted.type_id, sde);
                    for (&aid, &val) in &fitted.dynamic_attribute_overrides {
                        s.base_attributes.insert(aid, val);
                    }
                    s
                });
            if fitted.state == ModuleState::Offline && !fitted.dynamic_attribute_overrides.is_empty() {
                for (&aid, &val) in &fitted.dynamic_attribute_overrides {
                    mod_state.base_attributes.insert(aid, val);
                }
            }
            let charge_state = full_ctx
                .owned_items
                .iter()
                .skip(drones_len)
                .find(|c| c.item_id == module_id);
            let charge_sde = fitted.charge_type_id.and_then(|ctid| sde.types.get(&ctid));

            let has_mod_charge_modifier = |attr: AttributeId| -> bool {
                mod_state.modifiers.iter().any(|mm| {
                    mm.target_attribute_id == attr
                        && mm.source_item_id == 0
                        && mm
                            .effect_id
                            .is_some_and(|eid| charge_sde.is_some_and(|ct| ct.effect_ids.contains(&eid)))
                })
            };

            let is_turret = mod_type.is_some_and(|t| matches!(t.group_id, 53 | 55 | 74 | 1986));
            let is_missile = mod_type
                .is_some_and(|t| matches!(t.group_id, 506..=512 | 524 | 771 | 862 | 1245));
            let is_vorton = mod_type.is_some_and(|t| t.group_id == 4060);
            let is_mwd = mod_type.is_some_and(|t| t.effect_ids.contains(&6730));
            let is_afterburner = !is_mwd && mod_type.is_some_and(|t| t.effect_ids.contains(&6731));
            let is_cloak = mod_type.is_some_and(|t| {
                t.group_id == 330 || t.effect_ids.iter().any(|&eid| matches!(eid, 607 | 980))
            });
            let is_hic_wdfg = mod_type
                .is_some_and(|t| t.group_id == 899 || t.effect_ids.contains(&3380));

            let duration_ms = {
                let d = mod_state.get_attribute(attr_ids::DURATION, sde);
                if d > 0.0 {
                    d
                } else {
                    let d_high = mod_state.get_attribute(3115, sde);
                    if d_high > 0.0 {
                        d_high
                    } else {
                        let s = mod_state.get_attribute(attr_ids::SPEED, sde);
                        if s > 0.0 { s } else { 0.0 }
                    }
                }
            };
            let capacitor_need = mod_state.get_attribute(attr_ids::CAPACITOR_NEED, sde);
            let damage_multiplier = mod_state.get_attribute(attr_ids::DAMAGE_MULTIPLIER, sde);

            let charge_or_mod_dmg = |attr: AttributeId| -> f64 {
                if let Some(ch) = charge_state {
                    let v = ch.get_attribute(attr, sde);
                    if v > 0.0 || ch.base_attributes.contains_key(&attr) {
                        return v;
                    }
                }
                charge_sde
                    .and_then(|ct| ct.default_attributes.get(&attr).copied())
                    .unwrap_or(0.0)
            };
            let damage = if is_missile {
                [
                    charge_or_mod_dmg(attr_ids::EM_DAMAGE),
                    charge_or_mod_dmg(attr_ids::THERMAL_DAMAGE),
                    charge_or_mod_dmg(attr_ids::KINETIC_DAMAGE),
                    charge_or_mod_dmg(attr_ids::EXPLOSIVE_DAMAGE),
                ]
            } else if is_turret {
                let mult = if damage_multiplier > 0.0 {
                    damage_multiplier
                } else {
                    1.0
                };
                [
                    charge_or_mod_dmg(attr_ids::EM_DAMAGE) * mult,
                    charge_or_mod_dmg(attr_ids::THERMAL_DAMAGE) * mult,
                    charge_or_mod_dmg(attr_ids::KINETIC_DAMAGE) * mult,
                    charge_or_mod_dmg(attr_ids::EXPLOSIVE_DAMAGE) * mult,
                ]
            } else if is_vorton {
                let mult = if damage_multiplier > 0.0 {
                    damage_multiplier
                } else {
                    1.0
                };
                [
                    mod_state.get_attribute(attr_ids::EM_DAMAGE, sde) * mult,
                    mod_state.get_attribute(attr_ids::THERMAL_DAMAGE, sde) * mult,
                    mod_state.get_attribute(attr_ids::KINETIC_DAMAGE, sde) * mult,
                    mod_state.get_attribute(attr_ids::EXPLOSIVE_DAMAGE, sde) * mult,
                ]
            } else {
                [0.0; 4]
            };

            let missile_max_velocity_ms = if is_missile {
                let v = charge_or_mod_dmg(attr_ids::MAX_VELOCITY);
                if v > 0.0 { v } else { 3_750.0 }
            } else {
                0.0
            };
            let missile_flight_time_ms = if is_missile {
                let d = charge_or_mod_dmg(281);
                if d > 0.0 { d } else { 5_000.0 }
            } else {
                0.0
            };
            let optimal_range_m = if is_turret {
                let range_mult = charge_sde
                    .and_then(|ct| ct.default_attributes.get(&120).copied())
                    .unwrap_or(1.0);
                let base_opt = mod_state.get_attribute(attr_ids::MAX_RANGE, sde);
                if has_mod_charge_modifier(attr_ids::MAX_RANGE) {
                    base_opt
                } else {
                    base_opt * range_mult
                }
            } else if is_missile {
                missile_max_velocity_ms * (missile_flight_time_ms / 1_000.0)
            } else {
                mod_state.get_attribute(attr_ids::MAX_RANGE, sde)
            };
            let falloff_m = if is_turret || !is_missile {
                get_module_falloff(&mod_state, sde)
            } else {
                0.0
            };
            let tracking_speed = if is_turret {
                let tracking_mult = charge_sde
                    .and_then(|ct| ct.default_attributes.get(&244).copied())
                    .unwrap_or(1.0);
                let base_tr = mod_state.get_attribute(attr_ids::TRACKING_SPEED, sde);
                if has_mod_charge_modifier(attr_ids::TRACKING_SPEED) {
                    base_tr
                } else {
                    base_tr * tracking_mult
                }
            } else {
                0.0
            };
            let sig_resolution_m = if is_turret {
                mod_state.get_attribute(620, sde)
            } else {
                0.0
            };
            let (missile_explosion_radius_m, missile_explosion_velocity_ms, missile_drf) =
                if is_missile {
                    let er = charge_or_mod_dmg(654);
                    let ev = charge_or_mod_dmg(653);
                    let drf = charge_or_mod_dmg(1353);
                    (
                        if er > 0.0 { er } else { 40.0 },
                        if ev > 0.0 { ev } else { 170.0 },
                        if drf > 0.0 { drf } else { 0.604 },
                    )
                } else if is_vorton {
                    (
                        mod_state.get_attribute(654, sde),
                        mod_state.get_attribute(653, sde),
                        mod_state.get_attribute(1353, sde),
                    )
                } else {
                    (0.0, 0.0, 0.0)
                };

            let shield_boost_amount = mod_state.get_attribute(attr_ids::SHIELD_BONUS, sde);
            let armor_repair_amount = mod_state.get_attribute(84, sde);
            let hull_repair_amount = mod_state.get_attribute(83, sde);

            let speed_factor = mod_state.get_attribute(attr_ids::SPEED_FACTOR, sde);
            let speed_boost_factor = mod_state.get_attribute(567, sde);
            let mass_addition = if is_mwd || is_afterburner {
                mod_state.get_attribute(propulsion_mass_addition_attr_id(&mod_state, sde), sde)
            } else {
                0.0
            };
            let sig_radius_bonus_pct = if is_mwd {
                let s554 = mod_state.get_attribute(554, sde);
                if s554 > 0.0 {
                    s554
                } else {
                    mod_state.get_attribute(986, sde).max(0.0)
                }
            } else {
                0.0
            };
            let prop_speed_boost = if is_mwd || is_afterburner {
                compute_propulsion_speed_boost(
                    speed_factor,
                    speed_boost_factor,
                    base_mass,
                    mass_addition,
                )
            } else {
                0.0
            };

            let is_covert_cloak = mod_type.is_some_and(|t| {
                t.effect_ids.iter().any(|&eid| {
                    eid == 980
                        || sde
                            .effects
                            .get(&eid)
                            .is_some_and(|e| e.name == "cloakingWarpSafe" || e.is_warp_safe)
                })
            });
            let cloak_velocity_bonus_pct = if is_cloak && !is_covert_cloak {
                let vel_mod = mod_state.get_attribute(306, sde);
                if vel_mod > 0.0 && vel_mod < 1.0 {
                    vel_mod - 1.0
                } else {
                    0.0
                }
            } else {
                0.0
            };

            let is_pending_pre_overload = fitted.state == ModuleState::Overloaded
                && self.pending_overload_modules.contains(&module_id);
            let is_overloaded =
                fitted.state == ModuleState::Overloaded && !is_pending_pre_overload;
            let is_active =
                matches!(fitted.state, ModuleState::Active | ModuleState::Overloaded)
                    && !is_pending_pre_overload;
            if is_active && (is_mwd || is_afterburner) {
                active_propulsion = Some(PropulsionParams {
                    module_id,
                    module_type_id: fitted.type_id,
                    is_mwd,
                    is_overloaded,
                    speed_factor,
                    speed_boost_factor,
                    mass_addition,
                    signature_radius_bonus_pct: sig_radius_bonus_pct,
                    speed_boost: prop_speed_boost,
                });
            }

            modules.insert(
                module_id,
                CycleParams {
                    module_id,
                    module_type_id: fitted.type_id,
                    flag_id: fitted.flag_id,
                    state: fitted.state,
                    is_overloaded,
                    charge_type_id: fitted.charge_type_id,
                    duration_ms,
                    capacitor_need,
                    is_turret,
                    is_missile,
                    damage,
                    damage_multiplier,
                    optimal_range_m,
                    falloff_m,
                    tracking_speed,
                    sig_resolution_m,
                    missile_explosion_radius_m,
                    missile_explosion_velocity_ms,
                    missile_drf,
                    missile_flight_time_ms,
                    missile_max_velocity_ms,
                    shield_boost_amount,
                    armor_repair_amount,
                    hull_repair_amount,
                    speed_factor,
                    speed_boost_factor,
                    mass_addition,
                    sig_radius_bonus_pct,
                    prop_speed_boost,
                    is_mwd,
                    is_afterburner,
                    is_cloak,
                    cloak_velocity_bonus_pct,
                    is_hic_wdfg,
                },
            );
        }

        FitProjection {
            rev,
            ship_id: self.ship.item_id,
            ship_type_id: self.ship.type_id,
            active_stance_type_id: self.active_stance_type_id,
            last_stance_switch_ms: self.last_stance_switch_ms,
            baseline,
            propulsion: active_propulsion,
            modules,
        }
    }
}

#[cfg(test)]
#[path = "evaluation_unit_tests.rs"]
mod evaluation_unit_tests;
#[cfg(test)]
#[path = "evaluation_edges_tests.rs"]
mod evaluation_edges_tests;

