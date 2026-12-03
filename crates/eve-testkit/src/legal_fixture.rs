//! Legal-fixture verification for test setup states (`#1540`).
//!
//! Runs at the end of scenario setup (and in negative fixture unit/integration tests) to ensure a
//! fixture represents a reachable, legal EVE game state before a test exercises RPCs:
//! - authenticated logged-in session tied to a valid non-banned account & owned character
//! - valid NPC starter corp (with zero player corp roles) or existing player corp + roles
//! - active ship exists, is owned by the character, and matches the session's docked/space state
//! - trained skills satisfy ship & fitted module prerequisites
//! - every loaded charge matches the fitted module's accepted group & charge size

#![forbid(unsafe_code)]

use eve_db::{
    corp_roles, service_roles, AccountRecord, AllianceRecord, CharacterRecord, CorporationRecord,
    InventoryFlag, InventoryItemRecord, IskCents, WorldRepository, WorldStateSnapshot,
};
use eve_sde::{InvType, SdeRegistry, TypeId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

/// Session attributes inspected by [`check_legal_fixture`], decoupled from `eve-machonet` so
/// `eve-testkit` stays cycle-free.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixtureSessionView {
    pub session_id: u64,
    pub user_id: Option<u64>,
    pub character_id: Option<i64>,
    pub corporation_id: Option<i64>,
    pub alliance_id: Option<i64>,
    pub station_id: Option<i64>,
    pub structure_id: Option<i64>,
    pub solar_system_id: Option<u32>,
    pub ship_id: Option<i64>,
    pub corp_role: u64,
    pub fleet_id: Option<i64>,
    pub role: u64,
    pub now_unix: Option<u64>,
}

/// Caller expectations enforced on top of baseline legal-fixture consistency.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegalFixtureExpectation {
    /// Require the character to belong to a real non-NPC player corporation in `snap.corporations`.
    pub require_player_corp: bool,
    /// Required corporation role bitmask (checked via `corp_roles::has_role`).
    pub expected_corp_roles: u64,
    /// When `Some(loc_id)`, require docked location (`station_id` or `structure_id`) to equal `loc_id`.
    pub expected_dock_location_id: Option<i64>,
    /// `Some(true)` = must be undocked in space; `Some(false)` = must be docked; `None` = verify consistency.
    pub expect_in_space: Option<bool>,
    /// Optional runtime ballpark presence check supplied by live server tests (`Some(false)` fails).
    pub ship_in_space_ballpark: Option<bool>,
    /// Require the actor to be an active member of `session.fleet_id` in `snap.fleets`.
    pub require_fleet_membership: bool,
    /// Require the character to currently hold Omega clone grade (`clone_grade >= 2`).
    pub expect_omega: bool,
}

/// Specific invariant violation detected by [`check_legal_fixture`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegalFixtureViolation {
    UnauthenticatedSession { session_id: u64 },
    MissingOrBannedAccount { user_id: u64 },
    MissingCharacter { character_id: i64 },
    CharacterAccountMismatch { character_id: i64, session_user_id: u64, owner_user_id: u64 },
    NonOmegaCharacter { character_id: i64, clone_grade: u32 },
    MissingCorporationId { character_id: i64 },
    CharacterCorporationMismatch { character_id: i64, session_corp_id: i64, character_corp_id: i64 },
    NpcCorpUsedAsPlayerCorp { character_id: i64, corporation_id: i64 },
    NpcCorpCannotGrantPlayerRoles { character_id: i64, corporation_id: i64, corp_role: u64 },
    MissingCorporation { corporation_id: i64 },
    CharacterNotCorpMember { character_id: i64, corporation_id: i64 },
    MissingCorpRoles { character_id: i64, corporation_id: i64, expected: u64, actual: u64 },
    PhantomSessionCorpRoles { character_id: i64, corporation_id: i64, session_roles: u64, actual_roles: u64 },
    InvalidSessionLocation { character_id: i64, reason: String },
    ExpectedInSpaceButDocked { character_id: i64, dock_location_id: i64 },
    ExpectedDockedButInSpace { character_id: i64, solar_system_id: u32 },
    DockLocationMismatch { character_id: i64, expected: i64, actual: i64 },
    MissingActiveShip { character_id: i64, ship_id: Option<i64> },
    InvalidActiveShip { character_id: i64, ship_id: i64, reason: String },
    ShipLocationMismatch { ship_id: i64, expected_location_id: i64, actual_location_id: i64, expected_flag: InventoryFlag, actual_flag: InventoryFlag },
    ShipMissingFromSpaceBallpark { ship_id: i64, solar_system_id: u32 },
    UnownedFittedItem { ship_id: i64, item_id: i64, type_id: TypeId, expected_owner_id: i64, actual_owner_id: i64 },
    DuplicateSlotModule { ship_id: i64, slot_flag: u16, first_item_id: i64, duplicate_item_id: i64, type_id: TypeId },
    InvalidFittedModule { ship_id: i64, item_id: i64, type_id: TypeId, reason: String },
    MissingRequiredSkill { character_id: i64, for_item_id: i64, for_type_id: TypeId, skill_type_id: TypeId, required_level: u8, actual_level: u8 },
    OrphanLoadedCharge { ship_id: i64, charge_item_id: i64, charge_type_id: TypeId, slot_flag: u16 },
    IncompatibleLoadedCharge { ship_id: i64, slot_flag: u16, module_item_id: i64, module_type_id: TypeId, charge_item_id: i64, charge_type_id: TypeId },
    InvalidLoadedChargeQuantity { ship_id: i64, slot_flag: u16, charge_item_id: i64, charge_type_id: TypeId, quantity: i32 },
    ChargeExceedsModuleCapacity { ship_id: i64, slot_flag: u16, module_item_id: i64, module_type_id: TypeId, charge_item_id: i64, charge_type_id: TypeId, quantity: i32, total_volume_milli: i64, module_capacity_milli: i64 },
    FleetMembershipMismatch { character_id: i64, fleet_id: Option<i64>, reason: String },
}

impl fmt::Display for LegalFixtureViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Returns `true` when `corp_id` belongs to an NPC corporation (`1_000_000..=2_000_000` or SDE NPC corp).
#[inline]
pub fn is_npc_corporation(corp_id: i64, sde: &SdeRegistry) -> bool {
    (1_000_000..=2_000_000).contains(&corp_id) || sde.npc_corporations.contains_key(&corp_id)
}

/// Returns `true` iff `charge_type` is compatible with `weapon_type` under the server's dogma
/// `chargeGroup1..5` (`604..=610`), `launcherGroup` (`137`), mining crystal, and `chargeSize` (`128`) rules.
pub fn is_charge_compatible_with_module(weapon_type: &InvType, charge_type: &InvType) -> bool {
    if charge_type.category_id != 8 {
        return false;
    }
    let mining_crystal_ok =
        weapon_type.type_id == 28_748 && matches!(charge_type.group_id, 482 | 663);
    let group_ok = mining_crystal_ok
        || [604_u16, 605, 606, 609, 610].iter().any(|attr_id| {
            weapon_type
                .default_attributes
                .get(attr_id)
                .map(|g| (*g as u32) == charge_type.group_id)
                .unwrap_or(false)
        })
        || (![604_u16, 605, 606, 609, 610]
            .iter()
            .any(|attr_id| weapon_type.default_attributes.contains_key(attr_id))
            && charge_type
                .default_attributes
                .get(&137)
                .map(|lg| *lg as u32 == weapon_type.group_id)
                .unwrap_or(false));
    let size_ok = match (
        weapon_type.default_attributes.get(&128).copied(),
        charge_type.default_attributes.get(&128).copied(),
    ) {
        (Some(rs), Some(cs)) => (rs - cs).abs() < 0.5,
        _ => true,
    };
    group_ok && size_ok
}

#[inline]
fn is_module_rack_flag(flag_u16: u16) -> bool {
    (11..=34).contains(&flag_u16)
}

#[inline]
fn is_fitted_slot_flag(flag_u16: u16) -> bool {
    is_module_rack_flag(flag_u16) || (92..=94).contains(&flag_u16) || (125..=129).contains(&flag_u16)
}

fn collect_required_skills_recursive(
    sde: &SdeRegistry,
    type_id: TypeId,
    out: &mut BTreeMap<TypeId, u8>,
    visited: &mut HashSet<TypeId>,
    depth: u8,
) {
    if depth > 8 || !visited.insert(type_id) {
        return;
    }
    for (skill_id, req_level) in sde.required_skills_for_type(type_id) {
        if req_level == 0 {
            continue;
        }
        out.entry(skill_id)
            .and_modify(|lvl| *lvl = (*lvl).max(req_level))
            .or_insert(req_level);
        if sde.types.contains_key(&skill_id) {
            collect_required_skills_recursive(sde, skill_id, out, visited, depth + 1);
        }
    }
}

fn effective_corp_roles_for_member(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    corp: &CorporationRecord,
    char_id: i64,
) -> u64 {
    eve_db::wire_session_corp_role(
        corp.ceo_id == char_id,
        eve_db::corp_role_breakdown(snap, corp_id, char_id, 0).roles,
    )
}

fn validate_corporation_and_roles(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    session: &FixtureSessionView,
    ch: &CharacterRecord,
    char_id: i64,
    expectation: &LegalFixtureExpectation,
    violations: &mut Vec<LegalFixtureViolation>,
) {
    let Some(sess_corp_id) = session.corporation_id else {
        violations.push(LegalFixtureViolation::MissingCorporationId {
            character_id: char_id,
        });
        return;
    };
    if sess_corp_id != ch.corporation_id {
        violations.push(LegalFixtureViolation::CharacterCorporationMismatch {
            character_id: char_id,
            session_corp_id: sess_corp_id,
            character_corp_id: ch.corporation_id,
        });
    }
    if is_npc_corporation(sess_corp_id, sde) {
        if expectation.require_player_corp {
            violations.push(LegalFixtureViolation::NpcCorpUsedAsPlayerCorp {
                character_id: char_id,
                corporation_id: sess_corp_id,
            });
        }
        if expectation.expected_corp_roles != 0 || session.corp_role != 0 {
            violations.push(LegalFixtureViolation::NpcCorpCannotGrantPlayerRoles {
                character_id: char_id,
                corporation_id: sess_corp_id,
                corp_role: session.corp_role | expectation.expected_corp_roles,
            });
        }
        if let Some(corp) = snap.corporations.get(&sess_corp_id) {
            if corp.ceo_id == char_id {
                violations.push(LegalFixtureViolation::NpcCorpCannotGrantPlayerRoles {
                    character_id: char_id,
                    corporation_id: sess_corp_id,
                    corp_role: corp_roles::ROLE_DIRECTOR,
                });
            }
        }
        return;
    }

    let Some(corp) = snap.corporations.get(&sess_corp_id) else {
        violations.push(LegalFixtureViolation::MissingCorporation {
            corporation_id: sess_corp_id,
        });
        return;
    };
    if corp.ceo_id != char_id && !corp.members.contains(&char_id) {
        violations.push(LegalFixtureViolation::CharacterNotCorpMember {
            character_id: char_id,
            corporation_id: sess_corp_id,
        });
    }
    let actual_roles = effective_corp_roles_for_member(snap, sess_corp_id, corp, char_id);
    if expectation.expected_corp_roles != 0
        && !corp_roles::has_role(actual_roles, expectation.expected_corp_roles)
    {
        violations.push(LegalFixtureViolation::MissingCorpRoles {
            character_id: char_id,
            corporation_id: sess_corp_id,
            expected: expectation.expected_corp_roles,
            actual: actual_roles,
        });
    }
    if (session.corp_role & !actual_roles) != 0 {
        violations.push(LegalFixtureViolation::PhantomSessionCorpRoles {
            character_id: char_id,
            corporation_id: sess_corp_id,
            session_roles: session.corp_role,
            actual_roles,
        });
    }
}

fn validate_location_and_ship(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    session: &FixtureSessionView,
    ch: &CharacterRecord,
    char_id: i64,
    expectation: &LegalFixtureExpectation,
    violations: &mut Vec<LegalFixtureViolation>,
) -> Option<(i64, InvType)> {
    if session.station_id.is_some() && session.structure_id.is_some() {
        violations.push(LegalFixtureViolation::InvalidSessionLocation {
            character_id: char_id,
            reason: "session sets both station_id and structure_id".to_string(),
        });
    }
    let Some(sys_id) = session.solar_system_id else {
        violations.push(LegalFixtureViolation::InvalidSessionLocation {
            character_id: char_id,
            reason: "session.solar_system_id is None".to_string(),
        });
        return None;
    };
    if sys_id != ch.solar_system_id {
        violations.push(LegalFixtureViolation::InvalidSessionLocation {
            character_id: char_id,
            reason: format!(
                "session solar_system_id {sys_id} != character solar_system_id {}",
                ch.solar_system_id
            ),
        });
    }
    if session.station_id != ch.station_id || session.structure_id != ch.structure_id {
        violations.push(LegalFixtureViolation::InvalidSessionLocation {
            character_id: char_id,
            reason: format!(
                "session dock ({:?}, {:?}) != character dock ({:?}, {:?})",
                session.station_id, session.structure_id, ch.station_id, ch.structure_id
            ),
        });
    }

    let dock_id = session.station_id.or(session.structure_id);
    match (expectation.expect_in_space, dock_id) {
        (Some(true), Some(dock)) => violations.push(LegalFixtureViolation::ExpectedInSpaceButDocked {
            character_id: char_id,
            dock_location_id: dock,
        }),
        (Some(false), None) => violations.push(LegalFixtureViolation::ExpectedDockedButInSpace {
            character_id: char_id,
            solar_system_id: sys_id,
        }),
        _ => {}
    }
    if let (Some(exp_dock), Some(actual_dock)) = (expectation.expected_dock_location_id, dock_id) {
        if exp_dock != actual_dock {
            violations.push(LegalFixtureViolation::DockLocationMismatch {
                character_id: char_id,
                expected: exp_dock,
                actual: actual_dock,
            });
        }
    }

    let Some(ship_id) = session.ship_id else {
        violations.push(LegalFixtureViolation::MissingActiveShip {
            character_id: char_id,
            ship_id: None,
        });
        return None;
    };
    if ch.active_ship_id > 0 && ch.active_ship_id != ship_id {
        violations.push(LegalFixtureViolation::InvalidActiveShip {
            character_id: char_id,
            ship_id,
            reason: format!(
                "session ship_id {ship_id} != character active_ship_id {}",
                ch.active_ship_id
            ),
        });
    }
    let Some(ship) = snap.items.get(&ship_id) else {
        violations.push(LegalFixtureViolation::MissingActiveShip {
            character_id: char_id,
            ship_id: Some(ship_id),
        });
        return None;
    };
    if ship.owner_id != char_id {
        violations.push(LegalFixtureViolation::InvalidActiveShip {
            character_id: char_id,
            ship_id,
            reason: format!("ship owner_id {} != character_id {char_id}", ship.owner_id),
        });
    }
    if !ship.singleton {
        violations.push(LegalFixtureViolation::InvalidActiveShip {
            character_id: char_id,
            ship_id,
            reason: "active ship item must be singleton".to_string(),
        });
    }
    let Some(ship_type) = sde.types.get(&ship.type_id).cloned() else {
        violations.push(LegalFixtureViolation::InvalidActiveShip {
            character_id: char_id,
            ship_id,
            reason: format!("unknown SDE ship type_id {}", ship.type_id),
        });
        return None;
    };
    if ship_type.category_id != 6 {
        violations.push(LegalFixtureViolation::InvalidActiveShip {
            character_id: char_id,
            ship_id,
            reason: format!(
                "type_id {} has category_id {}, expected Ship (6)",
                ship.type_id, ship_type.category_id
            ),
        });
    }

    let (expected_loc, expected_flag) = match dock_id {
        Some(dock) => (dock, InventoryFlag::Hangar),
        None => (i64::from(sys_id), InventoryFlag::None),
    };
    if ship.location_id != expected_loc || ship.flag != expected_flag {
        violations.push(LegalFixtureViolation::ShipLocationMismatch {
            ship_id,
            expected_location_id: expected_loc,
            actual_location_id: ship.location_id,
            expected_flag,
            actual_flag: ship.flag,
        });
    }
    if dock_id.is_none() && expectation.ship_in_space_ballpark == Some(false) {
        violations.push(LegalFixtureViolation::ShipMissingFromSpaceBallpark {
            ship_id,
            solar_system_id: sys_id,
        });
    }
    Some((ship_id, ship_type))
}

fn validate_ship_skills_and_fitting(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    char_id: i64,
    ship_id: i64,
    ship_type: &InvType,
    violations: &mut Vec<LegalFixtureViolation>,
) {
    let empty_skills = HashMap::new();
    let char_skills = snap.skills.get(&char_id).unwrap_or(&empty_skills);

    let check_skills = |for_item_id: i64, for_type_id: TypeId, out: &mut Vec<LegalFixtureViolation>| {
        let mut reqs = BTreeMap::new();
        let mut visited = HashSet::new();
        collect_required_skills_recursive(sde, for_type_id, &mut reqs, &mut visited, 0);
        for (skill_type_id, req_lvl) in reqs {
            let actual_lvl = char_skills.get(&skill_type_id).map(|r| r.level).unwrap_or(0);
            if actual_lvl < req_lvl {
                out.push(LegalFixtureViolation::MissingRequiredSkill {
                    character_id: char_id,
                    for_item_id,
                    for_type_id,
                    skill_type_id,
                    required_level: req_lvl,
                    actual_level: actual_lvl,
                });
            }
        }
    };

    check_skills(ship_id, ship_type.type_id, violations);

    let mut ship_slot_items: Vec<&InventoryItemRecord> = snap
        .items
        .values()
        .filter(|it| it.location_id == ship_id && is_fitted_slot_flag(it.flag as u16))
        .collect();
    ship_slot_items.sort_by_key(|it| (it.flag as u16, it.item_id));

    let mut modules_by_flag: BTreeMap<u16, (&InventoryItemRecord, &InvType)> = BTreeMap::new();
    let mut charges: Vec<(&InventoryItemRecord, &InvType)> = Vec::new();

    for it in ship_slot_items {
        if it.owner_id != char_id {
            violations.push(LegalFixtureViolation::UnownedFittedItem {
                ship_id,
                item_id: it.item_id,
                type_id: it.type_id,
                expected_owner_id: char_id,
                actual_owner_id: it.owner_id,
            });
        }
        let Some(inv_type) = sde.types.get(&it.type_id) else {
            violations.push(LegalFixtureViolation::InvalidFittedModule {
                ship_id,
                item_id: it.item_id,
                type_id: it.type_id,
                reason: "unknown SDE type_id".to_string(),
            });
            continue;
        };
        let flag_u16 = it.flag as u16;
        if inv_type.category_id == 8 && is_module_rack_flag(flag_u16) {
            charges.push((it, inv_type));
            continue;
        }
        if !matches!(inv_type.category_id, 7 | 32) {
            violations.push(LegalFixtureViolation::InvalidFittedModule {
                ship_id,
                item_id: it.item_id,
                type_id: it.type_id,
                reason: format!(
                    "fitted item category_id {} is not Module (7) or Subsystem (32)",
                    inv_type.category_id
                ),
            });
            continue;
        }
        if !it.singleton || it.quantity != 1 {
            violations.push(LegalFixtureViolation::InvalidFittedModule {
                ship_id,
                item_id: it.item_id,
                type_id: it.type_id,
                reason: format!(
                    "fitted module must be singleton with quantity 1 (singleton={}, quantity={})",
                    it.singleton, it.quantity
                ),
            });
        }
        check_skills(it.item_id, it.type_id, violations);
        if let Some(&(first_item, _)) = modules_by_flag.get(&flag_u16) {
            violations.push(LegalFixtureViolation::DuplicateSlotModule {
                ship_id,
                slot_flag: flag_u16,
                first_item_id: first_item.item_id,
                duplicate_item_id: it.item_id,
                type_id: it.type_id,
            });
        } else {
            modules_by_flag.insert(flag_u16, (it, inv_type));
        }
    }

    for (charge_item, charge_type) in charges {
        let flag_u16 = charge_item.flag as u16;
        if charge_item.quantity <= 0 {
            violations.push(LegalFixtureViolation::InvalidLoadedChargeQuantity {
                ship_id,
                slot_flag: flag_u16,
                charge_item_id: charge_item.item_id,
                charge_type_id: charge_type.type_id,
                quantity: charge_item.quantity,
            });
        }
        check_skills(charge_item.item_id, charge_type.type_id, violations);
        let Some(&(mod_item, mod_type)) = modules_by_flag.get(&flag_u16) else {
            violations.push(LegalFixtureViolation::OrphanLoadedCharge {
                ship_id,
                charge_item_id: charge_item.item_id,
                charge_type_id: charge_type.type_id,
                slot_flag: flag_u16,
            });
            continue;
        };
        if !is_charge_compatible_with_module(mod_type, charge_type) {
            violations.push(LegalFixtureViolation::IncompatibleLoadedCharge {
                ship_id,
                slot_flag: flag_u16,
                module_item_id: mod_item.item_id,
                module_type_id: mod_type.type_id,
                charge_item_id: charge_item.item_id,
                charge_type_id: charge_type.type_id,
            });
        }
        if charge_item.quantity > 0 {
            let mod_cap = if mod_type.capacity > 0.0 {
                mod_type.capacity
            } else {
                mod_type.default_attributes.get(&38).copied().unwrap_or(0.0)
            };
            let charge_vol = if charge_type.volume > 0.0 {
                charge_type.volume
            } else {
                charge_type.default_attributes.get(&161).copied().unwrap_or(0.0)
            };
            let total_vol = f64::from(charge_item.quantity) * charge_vol;
            let exceeds = if mod_cap > 0.0 && charge_vol > 0.0 {
                total_vol > mod_cap + 1e-9
            } else {
                mod_cap <= 0.0 && charge_item.quantity > 1
            };
            if exceeds {
                violations.push(LegalFixtureViolation::ChargeExceedsModuleCapacity {
                    ship_id,
                    slot_flag: flag_u16,
                    module_item_id: mod_item.item_id,
                    module_type_id: mod_type.type_id,
                    charge_item_id: charge_item.item_id,
                    charge_type_id: charge_type.type_id,
                    quantity: charge_item.quantity,
                    total_volume_milli: (total_vol * 1000.0).round() as i64,
                    module_capacity_milli: (mod_cap * 1000.0).round() as i64,
                });
            }
        }
    }
}

/// Validates that `(snap, sde, session, expectation)` describes a reachable, legal EVE fixture.
pub fn check_legal_fixture(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    session: &FixtureSessionView,
    expectation: &LegalFixtureExpectation,
) -> Result<(), Vec<LegalFixtureViolation>> {
    let mut violations = Vec::new();

    let Some(user_id) = session.user_id else {
        violations.push(LegalFixtureViolation::UnauthenticatedSession {
            session_id: session.session_id,
        });
        return Err(violations);
    };
    let account = snap.accounts.values().find(|a| a.user_id == user_id);
    if account.is_none_or(|a| match (a.banned_until_unix, session.now_unix) {
        (Some(until), Some(now)) => now < until,
        (Some(_), None) => true,
        (None, _) => false,
    }) {
        violations.push(LegalFixtureViolation::MissingOrBannedAccount { user_id });
    }

    let Some(char_id) = session.character_id else {
        violations.push(LegalFixtureViolation::UnauthenticatedSession {
            session_id: session.session_id,
        });
        return Err(violations);
    };
    let Some(ch) = snap.characters.get(&char_id) else {
        violations.push(LegalFixtureViolation::MissingCharacter {
            character_id: char_id,
        });
        return Err(violations);
    };
    if ch.user_id != user_id {
        violations.push(LegalFixtureViolation::CharacterAccountMismatch {
            character_id: char_id,
            session_user_id: user_id,
            owner_user_id: ch.user_id,
        });
    }
    if expectation.expect_omega && ch.clone_grade < 2 {
        violations.push(LegalFixtureViolation::NonOmegaCharacter {
            character_id: char_id,
            clone_grade: ch.clone_grade,
        });
    }

    validate_corporation_and_roles(snap, sde, session, ch, char_id, expectation, &mut violations);

    if let Some((ship_id, ship_type)) =
        validate_location_and_ship(snap, sde, session, ch, char_id, expectation, &mut violations)
    {
        validate_ship_skills_and_fitting(snap, sde, char_id, ship_id, &ship_type, &mut violations);
    }

    if expectation.require_fleet_membership && session.fleet_id.is_none() {
        violations.push(LegalFixtureViolation::FleetMembershipMismatch {
            character_id: char_id,
            fleet_id: None,
            reason: "fleet membership required but session.fleet_id is None".to_string(),
        });
    } else if let Some(fleet_id) = session.fleet_id {
        match snap.fleets.get(&fleet_id) {
            None => violations.push(LegalFixtureViolation::FleetMembershipMismatch {
                character_id: char_id,
                fleet_id: Some(fleet_id),
                reason: "session references missing fleet_id".to_string(),
            }),
            Some(fleet) if !fleet.members.contains(&char_id) => {
                violations.push(LegalFixtureViolation::FleetMembershipMismatch {
                    character_id: char_id,
                    fleet_id: Some(fleet_id),
                    reason: "character is absent from fleet.members".to_string(),
                });
            }
            Some(_) => {}
        }
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// Asserts that [`check_legal_fixture`] succeeds, panicking loudly with every violation if not.
pub fn assert_legal_fixture(
    context_label: &str,
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    session: &FixtureSessionView,
    expectation: &LegalFixtureExpectation,
) {
    if let Err(violations) = check_legal_fixture(snap, sde, session, expectation) {
        let joined: Vec<String> = violations.iter().map(ToString::to_string).collect();
        panic!(
            "Illegal test fixture in {context_label} ({} violation(s)):\n  {}",
            joined.len(),
            joined.join("\n  ")
        );
    }
}

/// Seeds or updates a legal DB-backed player corporation membership, optional alliance, and role
/// assignment inside `snap`. Clones `90_000_001` as a baseline template if `char_id` is absent.
#[allow(clippy::too_many_arguments)]
pub fn seed_legal_corp_member_in_snap(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    corp_id: i64,
    corp_name: &str,
    ticker: &str,
    is_ceo: bool,
    roles: u64,
    alliance_id: Option<i64>,
) {
    if let Some(prev_corp_id) = snap.characters.get(&char_id).map(|c| c.corporation_id) {
        if prev_corp_id != corp_id {
            if let Some(prev_corp) = snap.corporations.get_mut(&prev_corp_id) {
                if prev_corp.ceo_id != char_id {
                    prev_corp.members.remove(&char_id);
                    prev_corp.member_roles.remove(&char_id);
                }
            }
        }
    }

    if !snap.characters.contains_key(&char_id) {
        let mut ch = snap
            .characters
            .get(&90_000_001)
            .cloned()
            .unwrap_or_else(|| CharacterRecord {
                user_id: 1,
                station_id: Some(60_003_760),
                solar_system_id: 30_000_142,
                clone_grade: 2,
                ..Default::default()
            });
        ch.character_id = char_id;
        ch.name = format!("Pilot {char_id}");
        if ch.user_id == 0 {
            ch.user_id = 1;
        }
        ch.active_ship_id = 0;
        snap.characters.insert(char_id, ch);
    }

    let user_id = snap
        .characters
        .get(&char_id)
        .map(|c| c.user_id)
        .unwrap_or(1);
    if user_id > 0 && !snap.accounts.values().any(|a| a.user_id == user_id) {
        snap.accounts.insert(
            format!("test-user-{user_id}"),
            AccountRecord {
                user_id,
                username: format!("test-user-{user_id}"),
                password_token: "test".into(),
                role: 0,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
    }

    let resolved_alliance_id = if corp_id > 0 && !(1_000_000..2_000_000).contains(&corp_id) {
        let default_ceo = if is_ceo {
            char_id
        } else {
            90_000_999_i64.saturating_add(corp_id.abs() % 1_000_000)
        };
        let corp = snap
            .corporations
            .entry(corp_id)
            .or_insert_with(|| CorporationRecord::new(corp_id, corp_name, ticker, default_ceo));
        if is_ceo {
            corp.ceo_id = char_id;
        }
        corp.members.insert(char_id);
        if roles == 0 {
            corp.member_roles.remove(&char_id);
        } else {
            corp.member_roles.insert(char_id, roles);
        }
        if let Some(aid) = alliance_id {
            corp.alliance_id = Some(aid);
        }
        let effective_aid = corp.alliance_id;
        if let Some(aid) = effective_aid {
            let alliance = snap.alliances.entry(aid).or_insert_with(|| AllianceRecord {
                alliance_id: aid,
                name: format!("Alliance {aid}"),
                short_name: format!("A{}", aid.abs() % 10_000),
                executor_corp_id: corp_id,
                member_corp_ids: HashSet::new(),
            });
            alliance.member_corp_ids.insert(corp_id);
        }
        effective_aid
    } else {
        None
    };

    if let Some(ch) = snap.characters.get_mut(&char_id) {
        ch.corporation_id = corp_id;
        ch.alliance_id = resolved_alliance_id;
    }
}

/// Seeds or updates a legal DB-backed player corporation membership, optional alliance, and role
/// assignment in `db`.
#[allow(clippy::too_many_arguments)]
pub fn seed_legal_corp_member(
    db: &WorldRepository,
    char_id: i64,
    corp_id: i64,
    corp_name: &str,
    ticker: &str,
    is_ceo: bool,
    roles: u64,
    alliance_id: Option<i64>,
) {
    db.with_mut_snapshot(|snap| {
        seed_legal_corp_member_in_snap(
            snap,
            char_id,
            corp_id,
            corp_name,
            ticker,
            is_ceo,
            roles,
            alliance_id,
        );
    });
}

/// Updates `char_id`'s DB `member_roles` inside `corp_id` without altering CEO/alliance membership.
pub fn set_legal_corp_roles(db: &WorldRepository, char_id: i64, corp_id: i64, roles: u64) {
    db.with_mut_snapshot(|snap| {
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.members.insert(char_id);
            if roles == 0 {
                corp.member_roles.remove(&char_id);
            } else {
                corp.member_roles.insert(char_id, roles);
            }
        }
    });
}

/// Grants missing transitive SDE prerequisite skills for `char_id`'s active ship, fitted modules,
/// and loaded charges while preserving any higher already-trained skill levels.
pub fn ensure_legal_active_ship_skills_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    char_id: i64,
) {
    let Some(ship_id) = snap
        .characters
        .get(&char_id)
        .map(|c| c.active_ship_id)
        .filter(|&id| id > 0)
    else {
        return;
    };
    let mut type_ids = Vec::new();
    if let Some(ship) = snap.items.get(&ship_id) {
        type_ids.push(ship.type_id);
    }
    for it in snap.items.values() {
        if it.location_id == ship_id && is_fitted_slot_flag(it.flag as u16) {
            type_ids.push(it.type_id);
        }
    }
    if type_ids.is_empty() {
        return;
    }
    let derived = WorldRepository::derived_skills_for_types(sde, type_ids);
    let skills = snap.skills.entry(char_id).or_default();
    WorldRepository::merge_skill_records_max(skills, derived);
}

/// Desired docking or space placement for [`ensure_legal_test_pilot_in_snap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PilotLocationSpec {
    /// Preserves the character's existing valid location (defaulting to docked at Jita 4-4 if
    /// empty or invalid) and syncs the active ship item's location/flag to match.
    #[default]
    PreserveExisting,
    /// Places the character docked inside an NPC station (`station_id`, `structure_id = None`).
    Station {
        station_id: i64,
        solar_system_id: Option<u32>,
    },
    /// Places the character docked inside an Upwell structure (`structure_id`, `station_id = None`).
    Structure {
        structure_id: i64,
        solar_system_id: Option<u32>,
    },
    /// Places the character undocked in space (`station_id = None`, `structure_id = None`).
    InSpace { solar_system_id: u32 },
}

/// Configuration for [`ensure_legal_test_pilot_in_snap`] and [`ensure_legal_test_pilot`].
#[derive(Debug, Clone, Default)]
pub struct LegalTestPilotSpec<'a> {
    pub char_id: i64,
    /// Optional explicit `user_id`. When `None`, preserves an existing character's positive `user_id`
    /// or allocates a distinct deterministic non-banned `AccountRecord` for new synthetic characters.
    pub user_id: Option<u64>,
    /// Minimum account role bitmask OR'd onto the owning [`AccountRecord::role`].
    pub min_account_role: u64,
    /// Target corporation ID (`None` keeps existing positive corp or falls back to NPC starter corp `1_000_170`).
    pub corporation_id: Option<i64>,
    pub corporation_name: Option<&'a str>,
    pub corporation_ticker: Option<&'a str>,
    pub is_ceo: bool,
    /// Minimum corporation roles to grant when in a player corporation (ignored on NPC corps).
    pub corp_roles: u64,
    pub alliance_id: Option<i64>,
    pub location: PilotLocationSpec,
    /// Active ship hull `type_id` when spawning a new ship or replacing a missing/non-matching hull.
    /// Defaults to Rifter (`587`) when no valid owned active ship exists.
    pub ship_type_id: Option<TypeId>,
    /// Optional explicit clone grade (`Some(2)` for Omega); preserves existing or defaults to `2`.
    pub clone_grade: Option<u32>,
}

fn ensure_unbanned_account_in_snap(
    snap: &mut WorldStateSnapshot,
    user_id: u64,
    min_role: u64,
) {
    let target_role = service_roles::ROLE_PLAYER_DEFAULT | min_role;
    if let Some(acc) = snap.accounts.values_mut().find(|a| a.user_id == user_id) {
        acc.banned_until_unix = None;
        acc.ban_reason = None;
        acc.role |= target_role;
        return;
    }
    snap.accounts.insert(
        format!("test-user-{user_id}"),
        AccountRecord {
            user_id,
            username: format!("test-user-{user_id}"),
            password_token: "test".into(),
            role: target_role,
            banned_until_unix: None,
            ban_reason: None,
        },
    );
}

fn alloc_fresh_test_user_id(snap: &WorldStateSnapshot) -> u64 {
    snap.accounts
        .values()
        .map(|a| a.user_id)
        .chain(snap.characters.values().map(|c| c.user_id))
        .max()
        .unwrap_or(100)
        .max(100)
        .saturating_add(1)
}

fn resolve_system_hierarchy_in_sde(
    sde: &SdeRegistry,
    solar_system_id: u32,
    fallback_constellation: u32,
    fallback_region: u32,
) -> (u32, u32) {
    if let Some(sys) = sde.solar_systems.get(&solar_system_id) {
        (sys.constellation_id, sys.region_id)
    } else if solar_system_id == 30_000_142 {
        (
            if fallback_constellation > 0 { fallback_constellation } else { 20_000_020 },
            if fallback_region > 0 { fallback_region } else { 10_000_002 },
        )
    } else {
        (fallback_constellation, fallback_region)
    }
}

/// Ensures `spec.char_id` in `snap` represents a fully backed, legal EVE test pilot satisfying
/// [`check_legal_fixture`] invariants:
/// - non-banned owning [`AccountRecord`] matching `ch.user_id` (no orphaned cloned `user_id`)
/// - legal player [`CorporationRecord`] + membership/roles/alliance (or NPC starter corp with zero roles)
/// - mutually exclusive docked (`station_id`/`structure_id`) vs space (`solar_system_id`) placement
/// - singleton active ship owned by `spec.char_id` whose `location_id` and `flag` match dock/space
/// - transitive SDE prerequisite skills for the active ship, fitted modules, and loaded charges
///
/// Returns the active `ship_id`.
pub fn ensure_legal_test_pilot_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    spec: &LegalTestPilotSpec<'_>,
) -> i64 {
    let char_id = spec.char_id;
    let is_new_char = !snap.characters.contains_key(&char_id);
    if is_new_char {
        let allocated_uid = spec.user_id.filter(|&u| u > 0).unwrap_or_else(|| alloc_fresh_test_user_id(snap));
        // Construct a clean baseline character rather than cloning live `90_000_001`, so synthetic
        // pilots never inherit fleet/corp/FW/waypoint state or trigger `FleetMembershipMismatch`.
        let ch = CharacterRecord {
            character_id: char_id,
            user_id: allocated_uid,
            name: format!("Pilot {char_id}"),
            corporation_id: 0,
            alliance_id: None,
            war_faction_id: None,
            station_id: Some(60_003_760),
            structure_id: None,
            solar_system_id: 30_000_142,
            constellation_id: 20_000_020,
            region_id: 10_000_002,
            active_ship_id: 0,
            balance: IskCents::from_isk(1_000_000_000),
            plex_balance: 500,
            security_status: 0.5,
            clone_grade: 2,
            home_station_id: 60_003_760,
            race_id: 1,
            bloodline_id: 1,
            ancestry_id: 11,
            school_id: 17,
            skill_points: 15_000_000.0,
            free_skill_points: 50_000.0,
            create_date_unix: 1_704_067_200,
            fleet_id: None,
            autopilot_waypoints: Vec::new(),
            version: 1,
            system_epoch: 1,
            ..Default::default()
        };
        snap.characters.insert(char_id, ch);
    }

    let resolved_uid = {
        let ch = snap.characters.get(&char_id).expect("character inserted above");
        match spec.user_id.filter(|&u| u > 0) {
            Some(uid) => uid,
            None if ch.user_id > 0 => ch.user_id,
            None => alloc_fresh_test_user_id(snap),
        }
    };
    ensure_unbanned_account_in_snap(snap, resolved_uid, spec.min_account_role);

    let (prev_corp_id, existing_sys_id, existing_station_id, existing_structure_id) = {
        let ch = snap.characters.get_mut(&char_id).expect("character exists");
        ch.user_id = resolved_uid;
        if let Some(cg) = spec.clone_grade {
            ch.clone_grade = cg;
        } else if ch.clone_grade == 0 {
            ch.clone_grade = 2;
        }
        if ch.race_id == 0 {
            ch.race_id = 1;
        }
        if ch.bloodline_id == 0 {
            ch.bloodline_id = 1;
        }
        if ch.ancestry_id == 0 {
            ch.ancestry_id = 11;
        }
        if ch.school_id == 0 {
            ch.school_id = 17;
        }
        (ch.corporation_id, ch.solar_system_id, ch.station_id, ch.structure_id)
    };

    let target_corp_id = spec
        .corporation_id
        .filter(|&cid| cid > 0)
        .unwrap_or_else(|| if prev_corp_id > 0 { prev_corp_id } else { 1_000_170 });

    if prev_corp_id > 0 && prev_corp_id != target_corp_id {
        if let Some(prev_corp) = snap.corporations.get_mut(&prev_corp_id) {
            if prev_corp.ceo_id != char_id {
                prev_corp.members.remove(&char_id);
                prev_corp.member_roles.remove(&char_id);
            }
        }
    }

    let resolved_alliance_id = if is_npc_corporation(target_corp_id, sde) {
        if let Some(npc_corp) = snap.corporations.get_mut(&target_corp_id) {
            if npc_corp.ceo_id == char_id {
                npc_corp.ceo_id = 90_000_999_i64.saturating_add(target_corp_id.abs() % 1_000_000);
            }
            npc_corp.member_roles.remove(&char_id);
        }
        None
    } else {
        let default_ceo = if spec.is_ceo {
            char_id
        } else {
            90_000_999_i64.saturating_add(target_corp_id.abs() % 1_000_000)
        };
        let default_name = format!("Corp {target_corp_id}");
        let corp_name = spec.corporation_name.unwrap_or(&default_name);
        let corp_ticker = spec.corporation_ticker.unwrap_or("TCRP");
        let corp = snap
            .corporations
            .entry(target_corp_id)
            .or_insert_with(|| CorporationRecord::new(target_corp_id, corp_name, corp_ticker, default_ceo));
        if spec.is_ceo {
            corp.ceo_id = char_id;
        }
        corp.members.insert(char_id);
        if spec.corp_roles != 0 {
            corp.member_roles
                .entry(char_id)
                .and_modify(|r| *r |= spec.corp_roles)
                .or_insert(spec.corp_roles);
        }
        if let Some(aid) = spec.alliance_id {
            corp.alliance_id = Some(aid);
        }
        let eff_aid = corp.alliance_id;
        if let Some(aid) = eff_aid {
            let alliance = snap.alliances.entry(aid).or_insert_with(|| AllianceRecord {
                alliance_id: aid,
                name: format!("Alliance {aid}"),
                short_name: format!("A{}", aid.abs() % 10_000),
                executor_corp_id: target_corp_id,
                member_corp_ids: HashSet::new(),
            });
            alliance.member_corp_ids.insert(target_corp_id);
        }
        eff_aid
    };

    let (new_sys_id, new_station_id, new_structure_id) = match spec.location {
        PilotLocationSpec::PreserveExisting => {
            let (st, sr) = match (
                existing_station_id.filter(|&id| id > 0),
                existing_structure_id.filter(|&id| id > 0),
            ) {
                (Some(s), Some(_)) => (Some(s), None),
                (s, r) => (s, r),
            };
            if existing_sys_id == 0 && st.is_none() && sr.is_none() {
                (30_000_142, Some(60_003_760), None)
            } else {
                let sys = if existing_sys_id > 0 {
                    existing_sys_id
                } else if let Some(sid) = st {
                    sde.stations.get(&sid).map(|s| s.solar_system_id).unwrap_or(30_000_142)
                } else if let Some(stid) = sr {
                    snap.structures.get(&stid).map(|s| s.solar_system_id).unwrap_or(30_000_142)
                } else {
                    30_000_142
                };
                (sys, st, sr)
            }
        }
        PilotLocationSpec::Station {
            station_id,
            solar_system_id,
        } => {
            let sys = solar_system_id
                .or_else(|| sde.stations.get(&station_id).map(|s| s.solar_system_id))
                .unwrap_or_else(|| if existing_sys_id > 0 { existing_sys_id } else { 30_000_142 });
            (sys, Some(station_id), None)
        }
        PilotLocationSpec::Structure {
            structure_id,
            solar_system_id,
        } => {
            let sys = solar_system_id
                .or_else(|| snap.structures.get(&structure_id).map(|s| s.solar_system_id))
                .unwrap_or_else(|| if existing_sys_id > 0 { existing_sys_id } else { 30_000_142 });
            (sys, None, Some(structure_id))
        }
        PilotLocationSpec::InSpace { solar_system_id } => (solar_system_id, None, None),
    };

    let (resolved_const, resolved_reg) = {
        let ch = snap.characters.get(&char_id).expect("character exists");
        resolve_system_hierarchy_in_sde(sde, new_sys_id, ch.constellation_id, ch.region_id)
    };

    let existing_ship_candidate = {
        let ch = snap.characters.get_mut(&char_id).expect("character exists");
        ch.corporation_id = target_corp_id;
        ch.alliance_id = resolved_alliance_id;
        ch.solar_system_id = new_sys_id;
        ch.constellation_id = resolved_const;
        ch.region_id = resolved_reg;
        ch.station_id = new_station_id;
        ch.structure_id = new_structure_id;
        if ch.home_station_id == 0 {
            ch.home_station_id = new_station_id.unwrap_or(60_003_760);
        }
        ch.active_ship_id
    };

    let dock_id = new_station_id.or(new_structure_id);
    let (expected_ship_loc, expected_ship_flag) = match dock_id {
        Some(dock) => (dock, InventoryFlag::Hangar),
        None => (i64::from(new_sys_id), InventoryFlag::None),
    };

    let existing_ship_valid = existing_ship_candidate > 0
        && snap.items.get(&existing_ship_candidate).is_some_and(|item| {
            let hull_ok = sde.types.get(&item.type_id).is_some_and(|t| t.category_id == 6);
            let requested_ok = spec.ship_type_id.is_none_or(|req| item.type_id == req);
            item.owner_id == char_id && item.singleton && hull_ok && requested_ok
        });

    let ship_id = if existing_ship_valid {
        let ship = snap
            .items
            .get_mut(&existing_ship_candidate)
            .expect("verified ship exists");
        ship.location_id = expected_ship_loc;
        ship.flag = expected_ship_flag;
        ship.quantity = 1;
        ship.singleton = true;
        existing_ship_candidate
    } else {
        let new_ship_id = snap.alloc_entity_id();
        let ship_type_id = spec.ship_type_id.unwrap_or(587);
        snap.items.insert(
            new_ship_id,
            InventoryItemRecord {
                item_id: new_ship_id,
                type_id: ship_type_id,
                owner_id: char_id,
                location_id: expected_ship_loc,
                flag: expected_ship_flag,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = new_ship_id;
        }
        new_ship_id
    };

    ensure_legal_active_ship_skills_in_snap(snap, sde, char_id);
    ship_id
}

/// Persists [`ensure_legal_test_pilot_in_snap`] into `db` and returns the active `ship_id`.
pub fn ensure_legal_test_pilot(
    db: &WorldRepository,
    sde: &SdeRegistry,
    spec: &LegalTestPilotSpec<'_>,
) -> i64 {
    db.with_mut_snapshot(|snap| ensure_legal_test_pilot_in_snap(snap, sde, spec))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eve_db::{FleetRecord, TrainedSkillRecord};
    use eve_sde::{CategoryId, GroupId};

    fn mk_type(type_id: TypeId, group_id: GroupId, category_id: CategoryId, name: &str, attrs: &[(u16, f64)]) -> InvType {
        InvType {
            type_id, group_id, category_id, name: name.to_string(),
            mass: 1.0, volume: if category_id == 8 { 0.01 } else { 1.0 }, capacity: 5.0, radius: 1.0, base_price: 100.0,
            published: true, portion_size: 1, market_group_id: None, race_id: None,
            faction_id: None, variation_parent_type_id: None, description_id: None,
            icon_id: None, graphic_id: None, sound_id: None, meta_group_id: None,
            meta_level: None, tech_level: None, default_effect_id: None,
            description: String::new(), effect_ids: Vec::new(),
            default_attributes: attrs.iter().copied().collect(),
        }
    }

    fn base_valid_world() -> (WorldStateSnapshot, SdeRegistry, FixtureSessionView) {
        let mut sde = SdeRegistry::default();
        sde.types.insert(3300, mk_type(3300, 257, 16, "Gunnery", &[]));
        sde.types.insert(3302, mk_type(3302, 257, 16, "Small Projectile Turret", &[]));
        sde.types.insert(3329, mk_type(3329, 257, 16, "Minmatar Frigate", &[]));
        sde.types.insert(587, mk_type(587, 25, 6, "Rifter", &[(182, 3329.0), (277, 1.0)]));
        sde.types.insert(484, mk_type(484, 55, 7, "125mm Gatling AutoCannon I", &[(182, 3302.0), (277, 1.0), (604, 83.0), (128, 1.0)]));
        sde.types.insert(178, mk_type(178, 83, 8, "Carbonized Lead S", &[(128, 1.0)]));
        sde.types.insert(186, mk_type(186, 83, 8, "Carbonized Lead M", &[(128, 2.0)]));
        sde.types.insert(234, mk_type(234, 85, 8, "Antimatter Charge S", &[(128, 1.0)]));

        let mut snap = WorldStateSnapshot::default();
        snap.accounts.insert("pilot".into(), AccountRecord {
            user_id: 10, username: "pilot".into(), password_token: "hash".into(),
            role: eve_db::service_roles::ROLE_PLAYER_DEFAULT, banned_until_unix: None, ban_reason: None,
        });
        snap.characters.insert(90_000_001, CharacterRecord {
            character_id: 90_000_001, user_id: 10, name: "Pilot One".into(),
            corporation_id: 98_000_001, solar_system_id: 30_000_141, active_ship_id: 500_001,
            ..Default::default()
        });
        let mut corp = CorporationRecord::new(98_000_001, "Test Corp", "TCRP", 90_000_001);
        corp.members.insert(90_000_001);
        corp.member_roles.insert(90_000_001, corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(98_000_001, corp);
        snap.skills.insert(90_000_001, HashMap::from([
            (3300, TrainedSkillRecord { type_id: 3300, level: 2, skill_points: 1000.0 }),
            (3302, TrainedSkillRecord { type_id: 3302, level: 1, skill_points: 250.0 }),
            (3329, TrainedSkillRecord { type_id: 3329, level: 1, skill_points: 250.0 }),
        ]));
        snap.items.insert(500_001, InventoryItemRecord { item_id: 500_001, type_id: 587, owner_id: 90_000_001, location_id: 30_000_141, flag: InventoryFlag::None, quantity: 1, singleton: true, ..Default::default() });
        snap.items.insert(500_002, InventoryItemRecord { item_id: 500_002, type_id: 484, owner_id: 90_000_001, location_id: 500_001, flag: InventoryFlag::HiSlot0, quantity: 1, singleton: true, ..Default::default() });
        snap.items.insert(500_003, InventoryItemRecord { item_id: 500_003, type_id: 178, owner_id: 90_000_001, location_id: 500_001, flag: InventoryFlag::HiSlot0, quantity: 40, singleton: false, ..Default::default() });
        let sess = FixtureSessionView {
            session_id: 1, user_id: Some(10), character_id: Some(90_000_001),
            corporation_id: Some(98_000_001), solar_system_id: Some(30_000_141),
            ship_id: Some(500_001), corp_role: corp_roles::ROLE_DIRECTOR, ..Default::default()
        };
        (snap, sde, sess)
    }

    #[test]
    fn legal_fixture_accepts_valid_world_and_rejects_broken_invariants() {
        let (snap, sde, sess) = base_valid_world();
        let exp = LegalFixtureExpectation {
            require_player_corp: true, expected_corp_roles: corp_roles::ROLE_DIRECTOR,
            expect_in_space: Some(true), ship_in_space_ballpark: Some(true), ..Default::default()
        };
        assert_legal_fixture("valid-combat", &snap, &sde, &sess, &exp);

        let mut no_skills = snap.clone();
        no_skills.skills.get_mut(&90_000_001).unwrap().remove(&3302);
        let errs = check_legal_fixture(&no_skills, &sde, &sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::MissingRequiredSkill { skill_type_id: 3302, .. })), "{errs:?}");

        for bad_ammo in [234_u32, 186_u32] {
            let mut bad_charge = snap.clone();
            bad_charge.items.get_mut(&500_003).unwrap().type_id = bad_ammo;
            let errs = check_legal_fixture(&bad_charge, &sde, &sess, &exp).unwrap_err();
            assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::IncompatibleLoadedCharge { charge_type_id, .. } if *charge_type_id == bad_ammo)), "{errs:?}");
        }

        let mut npc_corp = snap.clone();
        npc_corp.characters.get_mut(&90_000_001).unwrap().corporation_id = 1_000_167;
        let mut npc_sess = sess.clone();
        npc_sess.corporation_id = Some(1_000_167);
        let errs = check_legal_fixture(&npc_corp, &sde, &npc_sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::NpcCorpUsedAsPlayerCorp { corporation_id: 1_000_167, .. })), "{errs:?}");

        let mut dock_mismatch = snap.clone();
        dock_mismatch.items.get_mut(&500_001).unwrap().location_id = 60_015_157;
        dock_mismatch.items.get_mut(&500_001).unwrap().flag = InventoryFlag::Hangar;
        let errs = check_legal_fixture(&dock_mismatch, &sde, &sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::ShipLocationMismatch { .. })), "{errs:?}");

        let mut unauth = sess.clone();
        unauth.user_id = None;
        let errs = check_legal_fixture(&snap, &sde, &unauth, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::UnauthenticatedSession { .. })), "{errs:?}");
    }

    #[test]
    fn legal_fixture_rejects_charge_capacity_skills_ownership_duplicate_slots_bans_and_alpha_omega() {
        let (mut snap, mut sde, mut sess) = base_valid_world();
        sess.now_unix = Some(1_000_000);
        snap.characters.get_mut(&90_000_001).unwrap().clone_grade = 2;
        let exp = LegalFixtureExpectation {
            require_player_corp: true,
            expected_corp_roles: corp_roles::ROLE_DIRECTOR,
            expect_in_space: Some(true),
            ship_in_space_ballpark: Some(true),
            expect_omega: true,
            ..Default::default()
        };
        assert_legal_fixture("valid-omega-with-now", &snap, &sde, &sess, &exp);

        // Charge quantity <= 0
        for bad_qty in [0_i32, -3_i32] {
            let mut bad = snap.clone();
            bad.items.get_mut(&500_003).unwrap().quantity = bad_qty;
            let errs = check_legal_fixture(&bad, &sde, &sess, &exp).unwrap_err();
            assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::InvalidLoadedChargeQuantity { quantity, .. } if *quantity == bad_qty)), "{errs:?}");
        }

        // Charge total volume exceeds InvType.capacity (501 * 0.01 = 5.01 > 5.0)
        let mut overcap = snap.clone();
        overcap.items.get_mut(&500_003).unwrap().quantity = 501;
        let errs = check_legal_fixture(&overcap, &sde, &sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::ChargeExceedsModuleCapacity { quantity: 501, .. })), "{errs:?}");

        // Attribute fallback check when InvType.capacity == 0.0 and InvType.volume == 0.0 (attrs 38 & 161)
        let mut attr_sde = sde.clone();
        let mod_t = attr_sde.types.get_mut(&484).unwrap();
        mod_t.capacity = 0.0;
        mod_t.default_attributes.insert(38, 0.25);
        let chg_t = attr_sde.types.get_mut(&178).unwrap();
        chg_t.volume = 0.0;
        chg_t.default_attributes.insert(161, 0.01);
        let errs = check_legal_fixture(&snap, &attr_sde, &sess, &exp).unwrap_err(); // 40 * 0.01 = 0.40 > 0.25
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::ChargeExceedsModuleCapacity { module_capacity_milli: 250, .. })), "{errs:?}");

        // Loaded charge prerequisite skills (attr 182 = 3302 at level 3 vs trained level 1)
        let mut skill_sde = sde.clone();
        skill_sde.types.get_mut(&178).unwrap().default_attributes.insert(182, 3302.0);
        skill_sde.types.get_mut(&178).unwrap().default_attributes.insert(277, 3.0);
        let errs = check_legal_fixture(&snap, &skill_sde, &sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::MissingRequiredSkill { for_item_id: 500_003, for_type_id: 178, skill_type_id: 3302, required_level: 3, actual_level: 1, .. })), "{errs:?}");

        // Non-owner fitted module & non-owner loaded charge
        for item_id in [500_002_i64, 500_003_i64] {
            let mut wrong_owner = snap.clone();
            wrong_owner.items.get_mut(&item_id).unwrap().owner_id = 90_000_999;
            let errs = check_legal_fixture(&wrong_owner, &sde, &sess, &exp).unwrap_err();
            assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::UnownedFittedItem { item_id: id, actual_owner_id: 90_000_999, .. } if *id == item_id)), "{errs:?}");
        }

        // Duplicate fitted module sharing the same slot flag
        let mut dup_slot = snap.clone();
        dup_slot.items.insert(500_004, InventoryItemRecord {
            item_id: 500_004, type_id: 484, owner_id: 90_000_001, location_id: 500_001,
            flag: InventoryFlag::HiSlot0, quantity: 1, singleton: true, ..Default::default()
        });
        let errs = check_legal_fixture(&dup_slot, &sde, &sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::DuplicateSlotModule { slot_flag: 27, first_item_id: 500_002, duplicate_item_id: 500_004, .. })), "{errs:?}");

        // Active account ban rejected vs expired ban timestamp accepted
        let mut active_ban = snap.clone();
        active_ban.accounts.get_mut("pilot").unwrap().banned_until_unix = Some(1_000_060);
        let errs = check_legal_fixture(&active_ban, &sde, &sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::MissingOrBannedAccount { user_id: 10 })), "{errs:?}");

        let mut expired_ban = snap.clone();
        expired_ban.accounts.get_mut("pilot").unwrap().banned_until_unix = Some(999_999);
        assert_legal_fixture("expired-ban-accepted", &expired_ban, &sde, &sess, &exp);

        // Omega clone_grade requirement
        let mut alpha = snap.clone();
        alpha.characters.get_mut(&90_000_001).unwrap().clone_grade = 1;
        let errs = check_legal_fixture(&alpha, &sde, &sess, &exp).unwrap_err();
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::NonOmegaCharacter { character_id: 90_000_001, clone_grade: 1 })), "{errs:?}");

        // Capacity-less module (capacity == 0.0, no attr 38) permits qty 1 and rejects qty > 1
        sde.types.get_mut(&484).unwrap().capacity = 0.0;
        let mut capless_ok = snap.clone();
        capless_ok.items.get_mut(&500_003).unwrap().quantity = 1;
        assert_legal_fixture("capless-single-charge", &capless_ok, &sde, &sess, &exp);
        let errs = check_legal_fixture(&snap, &sde, &sess, &exp).unwrap_err(); // qty 40 > 1
        assert!(errs.iter().any(|v| matches!(v, LegalFixtureViolation::ChargeExceedsModuleCapacity { quantity: 40, .. })), "{errs:?}");
    }

    #[test]
    fn ensure_legal_active_ship_skills_grants_missing_prerequisites_idempotently() {
        let (mut snap, sde, sess) = base_valid_world();
        // Replace demo pilot's trained skills with a higher-level turret skill (3302 L5) while
        // removing Minmatar Frigate (3329).
        snap.skills.insert(
            90_000_001,
            HashMap::from([(
                3302,
                TrainedSkillRecord {
                    type_id: 3302,
                    level: 5,
                    skill_points: 256_000.0,
                },
            )]),
        );
        let exp = LegalFixtureExpectation {
            require_player_corp: true,
            expected_corp_roles: corp_roles::ROLE_DIRECTOR,
            expect_in_space: Some(true),
            ship_in_space_ballpark: Some(true),
            ..Default::default()
        };
        let errs = check_legal_fixture(&snap, &sde, &sess, &exp).unwrap_err();
        assert!(
            errs.iter().any(|v| matches!(
                v,
                LegalFixtureViolation::MissingRequiredSkill {
                    skill_type_id: 3329,
                    ..
                }
            )),
            "{errs:?}"
        );

        ensure_legal_active_ship_skills_in_snap(&mut snap, &sde, 90_000_001);
        assert_legal_fixture("granted-active-ship-skills", &snap, &sde, &sess, &exp);
        // Existing higher-level skill (3302 L5 vs module required L1) must remain L5.
        assert_eq!(snap.skills[&90_000_001][&3302].level, 5);
        assert_eq!(snap.skills[&90_000_001][&3329].level, 1);
    }

    fn view_from_snap(snap: &WorldStateSnapshot, sde: &SdeRegistry, char_id: i64) -> FixtureSessionView {
        let ch = &snap.characters[&char_id];
        let acc = snap.accounts.values().find(|a| a.user_id == ch.user_id).expect("account");
        let corp_role = if is_npc_corporation(ch.corporation_id, sde) {
            0
        } else {
            snap.corporations
                .get(&ch.corporation_id)
                .map(|c| effective_corp_roles_for_member(snap, ch.corporation_id, c, char_id))
                .unwrap_or(0)
        };
        FixtureSessionView {
            session_id: 99,
            user_id: Some(ch.user_id),
            character_id: Some(char_id),
            corporation_id: Some(ch.corporation_id),
            alliance_id: ch.alliance_id,
            station_id: ch.station_id,
            structure_id: ch.structure_id,
            solar_system_id: Some(ch.solar_system_id),
            ship_id: Some(ch.active_ship_id),
            corp_role,
            fleet_id: ch.fleet_id,
            role: acc.role,
            now_unix: Some(1_000_000),
        }
    }

    #[test]
    fn ensure_legal_test_pilot_repairs_cloned_pilot_account_corp_docked_and_skills() {
        let (mut snap, sde, _) = base_valid_world();

        // 1) Synthetic new pilot docked at a station with player corp + CEO + alliance.
        let ship_a = ensure_legal_test_pilot_in_snap(
            &mut snap,
            &sde,
            &LegalTestPilotSpec {
                char_id: 91_000_051,
                min_account_role: service_roles::ROLE_GM_DEFAULT,
                corporation_id: Some(98_000_050),
                is_ceo: true,
                corp_roles: corp_roles::ROLE_DIRECTOR,
                alliance_id: Some(99_000_050),
                location: PilotLocationSpec::Station {
                    station_id: 60_003_760,
                    solar_system_id: Some(30_000_142),
                },
                ..Default::default()
            },
        );
        let view_a = view_from_snap(&snap, &sde, 91_000_051);
        assert_legal_fixture(
            "synthetic-docked-ceo",
            &snap,
            &sde,
            &view_a,
            &LegalFixtureExpectation {
                require_player_corp: true,
                expected_corp_roles: corp_roles::ROLE_DIRECTOR,
                expected_dock_location_id: Some(60_003_760),
                expect_in_space: Some(false),
                expect_omega: true,
                ..Default::default()
            },
        );
        assert_eq!(snap.items[&ship_a].location_id, 60_003_760);
        assert_eq!(snap.items[&ship_a].flag, InventoryFlag::Hangar);
        assert_eq!(snap.skills[&91_000_051][&3329].level, 1);

        // 2) Dirty cloned pilot: missing account, banned fallback, shared stale ship 500_001,
        // both station_id and structure_id set, NPC corp with non-zero corp_roles requested.
        let mut cloned = snap.characters[&90_000_001].clone();
        cloned.character_id = 91_000_050;
        cloned.user_id = 910_050;
        cloned.station_id = Some(60_003_760);
        cloned.structure_id = Some(1_000_888_001);
        snap.characters.insert(91_000_050, cloned);
        snap.accounts.insert(
            "banned-clone".into(),
            AccountRecord {
                user_id: 910_050,
                username: "banned-clone".into(),
                password_token: "x".into(),
                role: 0,
                banned_until_unix: Some(9_999_999_999),
                ban_reason: Some("old".into()),
            },
        );
        let ship_b = ensure_legal_test_pilot_in_snap(
            &mut snap,
            &sde,
            &LegalTestPilotSpec {
                char_id: 91_000_050,
                corporation_id: Some(1_000_170),
                is_ceo: true,
                corp_roles: corp_roles::ROLE_DIRECTOR,
                location: PilotLocationSpec::InSpace {
                    solar_system_id: 30_000_142,
                },
                ..Default::default()
            },
        );
        assert_ne!(ship_b, 500_001, "must allocate owned ship instead of keeping 90_000_001's ship");
        assert_eq!(snap.items[&ship_b].owner_id, 91_000_050);
        assert_eq!(snap.items[&ship_b].location_id, 30_000_142);
        assert_eq!(snap.items[&ship_b].flag, InventoryFlag::None);
        let view_b = view_from_snap(&snap, &sde, 91_000_050);
        assert_legal_fixture(
            "cloned-npc-in-space",
            &snap,
            &sde,
            &view_b,
            &LegalFixtureExpectation {
                expect_in_space: Some(true),
                ship_in_space_ballpark: Some(true),
                expect_omega: true,
                ..Default::default()
            },
        );

        // 3) Re-dock pilot into an Upwell structure; active ship moves cleanly to Structure Hangar.
        let ship_b_docked = ensure_legal_test_pilot_in_snap(
            &mut snap,
            &sde,
            &LegalTestPilotSpec {
                char_id: 91_000_050,
                location: PilotLocationSpec::Structure {
                    structure_id: 1_000_999_001,
                    solar_system_id: Some(30_000_141),
                },
                ..Default::default()
            },
        );
        assert_eq!(ship_b_docked, ship_b);
        assert_eq!(snap.items[&ship_b].location_id, 1_000_999_001);
        assert_eq!(snap.items[&ship_b].flag, InventoryFlag::Hangar);
        let view_b_struct = view_from_snap(&snap, &sde, 91_000_050);
        assert_legal_fixture(
            "docked-in-structure",
            &snap,
            &sde,
            &view_b_struct,
            &LegalFixtureExpectation {
                expected_dock_location_id: Some(1_000_999_001),
                expect_in_space: Some(false),
                ..Default::default()
            },
        );
    }

    #[test]
    fn ensure_legal_test_pilot_isolates_new_pilots_from_90000001_and_repairs_empty_location() {
        let (mut snap, sde, _) = base_valid_world();

        // Put `90_000_001` in a fleet, FW, autopilot route, and player corp `98_000_001`.
        snap.fleets.insert(
            777,
            FleetRecord {
                fleet_id: 777,
                boss_id: 90_000_001,
                members: vec![90_000_001],
                free_move: true,
                ..Default::default()
            },
        );
        if let Some(hero) = snap.characters.get_mut(&90_000_001) {
            hero.fleet_id = Some(777);
            hero.war_faction_id = Some(500_001);
            hero.autopilot_waypoints = vec![30_000_142];
        }

        // New synthetic pilot with `corporation_id: None` must NOT inherit `90_000_001`'s
        // fleet, FW, waypoints, or player corp — it must fall back cleanly to NPC corp `1_000_170`.
        let ship_iso = ensure_legal_test_pilot_in_snap(
            &mut snap,
            &sde,
            &LegalTestPilotSpec {
                char_id: 91_000_052,
                corporation_id: None,
                ..Default::default()
            },
        );
        let ch_iso = &snap.characters[&91_000_052];
        assert_eq!(ch_iso.corporation_id, 1_000_170);
        assert_eq!(ch_iso.fleet_id, None);
        assert_eq!(ch_iso.war_faction_id, None);
        assert!(ch_iso.autopilot_waypoints.is_empty());
        assert_eq!(ch_iso.solar_system_id, 30_000_142);
        assert_eq!(ch_iso.station_id, Some(60_003_760));
        assert_eq!(ch_iso.structure_id, None);
        assert_eq!(snap.items[&ship_iso].location_id, 60_003_760);
        assert_eq!(snap.items[&ship_iso].flag, InventoryFlag::Hangar);
        let view_iso = view_from_snap(&snap, &sde, 91_000_052);
        assert_legal_fixture(
            "isolated-new-pilot-npc-jita",
            &snap,
            &sde,
            &view_iso,
            &LegalFixtureExpectation {
                expected_dock_location_id: Some(60_003_760),
                expect_in_space: Some(false),
                expect_omega: true,
                ..Default::default()
            },
        );

        // Existing character with empty location `(0, None, None)` under `PreserveExisting`
        // defaults to docked at Jita 4-4 `(30_000_142, Some(60_003_760), None)`.
        snap.characters.insert(
            91_000_053,
            CharacterRecord {
                character_id: 91_000_053,
                name: "Empty Location Pilot".into(),
                solar_system_id: 0,
                station_id: None,
                structure_id: None,
                ..Default::default()
            },
        );
        let ship_empty = ensure_legal_test_pilot_in_snap(
            &mut snap,
            &sde,
            &LegalTestPilotSpec {
                char_id: 91_000_053,
                location: PilotLocationSpec::PreserveExisting,
                ..Default::default()
            },
        );
        let ch_empty = &snap.characters[&91_000_053];
        assert_eq!(ch_empty.solar_system_id, 30_000_142);
        assert_eq!(ch_empty.station_id, Some(60_003_760));
        assert_eq!(ch_empty.structure_id, None);
        assert_eq!(snap.items[&ship_empty].location_id, 60_003_760);
        assert_eq!(snap.items[&ship_empty].flag, InventoryFlag::Hangar);
        let view_empty = view_from_snap(&snap, &sde, 91_000_053);
        assert_legal_fixture(
            "preserve-existing-empty-location-jita",
            &snap,
            &sde,
            &view_empty,
            &LegalFixtureExpectation {
                expected_dock_location_id: Some(60_003_760),
                expect_in_space: Some(false),
                expect_omega: true,
                ..Default::default()
            },
        );
    }
}
