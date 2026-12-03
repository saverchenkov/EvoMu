//! Canonical database-authoritative corporation actor and role resolution.
//!
//! All corporation membership, exclusion, NPC detection, alliance attribution, and effective role
//! resolution compute exclusively from [`WorldStateSnapshot`] and [`SdeRegistry`] without using
//! mutable `SessionState` fallbacks.

#![forbid(unsafe_code)]

use crate::snapshot_ext::title_id_to_bit;
use crate::{corp_roles, CharacterRecord, CorporationRecord, WorldStateSnapshot};
use eve_sde::SdeRegistry;

/// Reasons DB-only corporation actor authorization can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorpActorDenied {
    NoCorporation,
    NpcCorporation,
    CorporationNotFound,
    NotMember,
    RoleDenied,
}

/// Database-resolved corporation membership, alliance, and effective role state for one character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpActor {
    pub char_id: i64,
    pub char_in_db: bool,
    pub corp_id: i64,
    pub alliance_id: Option<i64>,
    pub corp_exists: bool,
    pub is_npc_corp: bool,
    pub is_member: bool,
    pub is_excluded: bool,
    pub is_ceo: bool,
    pub effective_roles: u64,
}

/// Returns `true` when `corp_id` cannot represent a player corporation (`<= 0`, NPC range, or SDE NPC corp).
pub fn is_npc_corporation(sde: &SdeRegistry, corp_id: i64) -> bool {
    corp_id <= 0
        || (1_000_000..2_000_000).contains(&corp_id)
        || sde.npc_corporations.contains_key(&corp_id)
}

/// Returns `true` when `char_id` is neither the CEO nor explicitly listed in `corp.members`.
pub fn is_excluded_corp_member(corp: &CorporationRecord, char_id: i64) -> bool {
    corp.ceo_id != char_id && !corp.members.contains(&char_id)
}

/// Resolves authoritative DB `alliance_id` for `corp_id` from the single authoritative
/// alliance-membership owner (`snap.alliances` indexed by `corp_id`).
pub fn resolve_corp_alliance_id(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    corp_id: i64,
    _ch: Option<&CharacterRecord>,
) -> Option<i64> {
    if is_npc_corporation(sde, corp_id) || !snap.corporations.contains_key(&corp_id) {
        return None;
    }
    snap.alliances.alliance_of_corp(corp_id)
}

/// Resolves `(corp_id, alliance_id)` strictly from DB character/corporation/alliance records,
/// returning `(None, None)` when an excluded player-corporation member fails DB membership checks
/// and `None` for alliance membership when the corporation is NPC, absent, or unallied.
pub fn resolve_char_corp_and_alliance(
    snap: &WorldStateSnapshot,
    sde: Option<&SdeRegistry>,
    char_id: i64,
) -> (Option<i64>, Option<i64>) {
    let Some(ch) = snap.characters.get(&char_id) else {
        return (None, None);
    };
    let Some(cid) = (ch.corporation_id > 0).then_some(ch.corporation_id) else {
        return (None, None);
    };
    let is_npc = (1_000_000..2_000_000).contains(&cid)
        || sde.is_some_and(|reg| reg.npc_corporations.contains_key(&cid));
    if is_npc {
        return (Some(cid), None);
    }
    if let Some(corp) = snap.corporations.get(&cid) {
        if is_excluded_corp_member(corp, char_id) {
            return (None, None);
        }
        return (Some(cid), snap.alliances.alliance_of_corp(cid));
    }
    (Some(cid), None)
}

fn resolve_loc_station_id(
    snap: &WorldStateSnapshot,
    char_id: i64,
    location_id: Option<i64>,
    fallback_to_char_location: bool,
) -> i64 {
    let mut loc_station_id = location_id
        .or_else(|| {
            fallback_to_char_location
                .then(|| {
                    snap.characters
                        .get(&char_id)
                        .and_then(|ch| ch.station_id.or(ch.structure_id))
                })
                .flatten()
        })
        .unwrap_or(0);
    for _ in 0..8 {
        if loc_station_id <= 0
            || (60_000_000..=69_999_999).contains(&loc_station_id)
            || loc_station_id >= 1_000_000_000_000
            || snap.structures.contains_key(&loc_station_id)
        {
            break;
        }
        let Some(it) = snap.items.get(&loc_station_id) else {
            break;
        };
        if it.location_id <= 0 || it.location_id == loc_station_id {
            break;
        }
        loc_station_id = it.location_id;
    }
    loc_station_id
}

/// Complete effective corporation role breakdown across DB `member_roles`,
/// `corp_role_assignments`, legacy governance titles, ESI `corp_titles`, and 24-hour
/// `pending_role_grants`, `pending_title_role_grants`, and `pending_scoped_role_grants`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CorpRoleBreakdown {
    pub is_ceo: bool,
    pub roles: u64,
    pub roles_at_hq: u64,
    pub roles_at_base: u64,
    pub roles_at_other: u64,
    pub grantable_roles: u64,
    pub grantable_roles_at_hq: u64,
    pub grantable_roles_at_base: u64,
    pub grantable_roles_at_other: u64,
    pub unmatured_mask: u64,
}

impl CorpRoleBreakdown {
    pub fn any_active_roles(&self) -> u64 {
        self.roles | self.roles_at_hq | self.roles_at_base | self.roles_at_other
    }

    pub fn any_grantable_roles(&self) -> u64 {
        self.grantable_roles
            | self.grantable_roles_at_hq
            | self.grantable_roles_at_base
            | self.grantable_roles_at_other
    }
}

fn corp_role_breakdown_for_record(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    corp: &CorporationRecord,
    char_id: i64,
    now_unix: Option<u64>,
) -> (CorpRoleBreakdown, [u64; 3]) {
    let mut out = CorpRoleBreakdown {
        is_ceo: corp.ceo_id == char_id,
        roles: corp.member_base_roles(char_id),
        ..Default::default()
    };

    if let Some(ra) = snap.corp_role_assignments.get(&(corp_id, char_id)) {
        out.roles |= ra.roles;
        out.roles_at_hq |= ra.roles_at_hq;
        out.roles_at_base |= ra.roles_at_base;
        out.roles_at_other |= ra.roles_at_other;
        out.grantable_roles |= ra.grantable_roles;
        out.grantable_roles_at_hq |= ra.grantable_roles_at_hq;
        out.grantable_roles_at_base |= ra.grantable_roles_at_base;
        out.grantable_roles_at_other |= ra.grantable_roles_at_other;
    }

    let mut unmatured_role_bits = 0u64;
    let mut unmatured_title_bits = 0u64;
    let mut unmatured_scoped_bits = [0u64; 3];
    let gov_opt = snap.corp_governance.get(&corp_id);
    if let Some(gov) = gov_opt {
        if let Some(&(p_mask, matured_at)) = gov.pending_role_grants.get(&char_id) {
            if now_unix.is_some_and(|now| now >= matured_at) {
                out.roles |= p_mask;
            } else {
                // Only roles subject to 24h stasis (`CORP_DELAYED_DIVISION_ROLE_MASK`, Director,
                // and Container Take bits) are suppressed while pending; `UpdateMember` also packs
                // immediate roles like Accountant/Trader into `pending_role_grants`.
                const DELAYED_STASIS_MASK: u64 = corp_roles::CORP_DELAYED_DIVISION_ROLE_MASK
                    | corp_roles::ROLE_DIRECTOR
                    | (0x7Fu64 << 42);
                unmatured_role_bits |= p_mask & DELAYED_STASIS_MASK;
            }
        }
        if let Some(&(hq_p, base_p, other_p, matured_at)) =
            gov.pending_scoped_role_grants.get(&char_id)
        {
            if now_unix.is_some_and(|now| now >= matured_at) {
                out.roles_at_hq |= hq_p;
                out.roles_at_base |= base_p;
                out.roles_at_other |= other_p;
            } else {
                unmatured_scoped_bits[0] |= hq_p;
                unmatured_scoped_bits[1] |= base_p;
                unmatured_scoped_bits[2] |= other_p;
            }
        }
        if let Some(&(t_mask, matured_at)) = gov.pending_title_role_grants.get(&char_id) {
            if now_unix.is_some_and(|now| now >= matured_at) {
                out.roles |= t_mask;
            } else {
                unmatured_title_bits |= t_mask;
            }
        }
        if let Some(&tmask) = gov.member_titles.get(&char_id) {
            for (&tid, &(_, troles)) in &gov.titles {
                let bit = title_id_to_bit(tid);
                if (tmask & bit) != 0 {
                    out.roles |= troles & !unmatured_title_bits;
                }
            }
        }
    }

    let member_tmask = gov_opt
        .and_then(|g| g.member_titles.get(&char_id).copied())
        .unwrap_or(0);
    let tids_opt = snap.corp_member_titles.get(&(corp_id, char_id));
    if let Some(titles) = snap.corp_titles.get(&corp_id) {
        for t in titles.iter().filter(|t| {
            tids_opt.is_some_and(|tids| tids.contains(&t.title_id))
                || (member_tmask & title_id_to_bit(t.title_id)) != 0
        }) {
            out.roles |= corp_roles::encode_corp_role_names(&t.roles) & !unmatured_title_bits;
            out.roles_at_hq |=
                corp_roles::encode_corp_role_names(&t.roles_at_hq) & !unmatured_title_bits;
            out.roles_at_base |=
                corp_roles::encode_corp_role_names(&t.roles_at_base) & !unmatured_title_bits;
            out.roles_at_other |=
                corp_roles::encode_corp_role_names(&t.roles_at_other) & !unmatured_title_bits;
            out.grantable_roles |= corp_roles::encode_corp_role_names(&t.grantable_roles);
            out.grantable_roles_at_hq |=
                corp_roles::encode_corp_role_names(&t.grantable_roles_at_hq);
            out.grantable_roles_at_base |=
                corp_roles::encode_corp_role_names(&t.grantable_roles_at_base);
            out.grantable_roles_at_other |=
                corp_roles::encode_corp_role_names(&t.grantable_roles_at_other);
        }
    }

    // Pending global role grants (`unmatured_role_bits`) suppress global `out.roles` only;
    // location-scoped fields are suppressed only by unmatured title or scoped pending grants
    // so an unrelated pending global grant never strips existing `roles_at_hq`/`base`/`other`.
    out.unmatured_mask = unmatured_role_bits | unmatured_title_bits;
    out.roles &= !out.unmatured_mask;
    out.roles_at_hq &= !(unmatured_title_bits | unmatured_scoped_bits[0]);
    out.roles_at_base &= !(unmatured_title_bits | unmatured_scoped_bits[1]);
    out.roles_at_other &= !(unmatured_title_bits | unmatured_scoped_bits[2]);
    (out, unmatured_scoped_bits)
}

/// Evaluates the full [`CorpRoleBreakdown`] for `char_id` in `corp_id` purely from `snap`.
/// When `now_unix` is `None`, pending grants are treated as unpromoted (adding nothing while
/// still suppressing delayed/title/scoped bits).
pub fn corp_role_breakdown_at(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    now_unix: Option<u64>,
) -> CorpRoleBreakdown {
    let Some(corp) = snap.corporations.get(&corp_id) else {
        return CorpRoleBreakdown::default();
    };
    corp_role_breakdown_for_record(snap, corp_id, corp, char_id, now_unix).0
}

/// Evaluates the full [`CorpRoleBreakdown`] for `char_id` in `corp_id` purely from `snap` at `now_unix`.
pub fn corp_role_breakdown(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    now_unix: u64,
) -> CorpRoleBreakdown {
    corp_role_breakdown_at(snap, corp_id, char_id, Some(now_unix))
}

pub(crate) fn evaluate_corp_roles_for_record(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    corp: &CorporationRecord,
    char_id: i64,
    location_id: Option<i64>,
    fallback_to_char_location: bool,
    now_unix: Option<u64>,
) -> (bool, u64) {
    let (bd, unmatured_scoped) =
        corp_role_breakdown_for_record(snap, corp_id, corp, char_id, now_unix);
    let mut roles = bd.roles;
    let loc_station_id =
        resolve_loc_station_id(snap, char_id, location_id, fallback_to_char_location);
    if loc_station_id > 0 {
        let char_home = snap
            .characters
            .get(&char_id)
            .and_then(|ch| {
                ch.station_id
                    .or(ch.structure_id)
                    .or(Some(ch.home_station_id))
                    .filter(|&id| id > 0)
            })
            .unwrap_or(0);
        let hq_station_id = corp.hq_station_id.unwrap_or(char_home);
        let base_id = snap
            .corp_governance
            .get(&corp_id)
            .and_then(|g| g.member_bases.get(&char_id).copied())
            .unwrap_or(0);

        let mut scoped_unmatured = 0u64;
        if loc_station_id == hq_station_id {
            roles |= bd.roles_at_hq;
            scoped_unmatured |= unmatured_scoped[0];
        }
        if base_id > 0 && loc_station_id == base_id {
            roles |= bd.roles_at_base;
            scoped_unmatured |= unmatured_scoped[1];
        }
        if loc_station_id != hq_station_id && (base_id <= 0 || loc_station_id != base_id) {
            roles |= bd.roles_at_other;
            scoped_unmatured |= unmatured_scoped[2];
        }
        roles &= !(bd.unmatured_mask | scoped_unmatured);
    }
    (bd.is_ceo, roles)
}

/// Maps internal `(is_ceo, effective_roles)` to the EVE MachoNet / Quasar session wire bitmask
/// (`-1` / `u64::MAX` for CEO sessions, preserving `corprole == -1` wire parity without using
/// `u64::MAX` inside DB role storage or internal authorization checks).
#[inline]
pub fn wire_session_corp_role(is_ceo: bool, effective_roles: u64) -> u64 {
    if is_ceo {
        u64::MAX
    } else {
        effective_roles
    }
}

/// Maps `(is_ceo, effective_roles)` to the ESI-facing corporation role bitmask.
/// When a CEO has no explicit subset stored (`effective_roles == 0`), it expands to `u64::MAX`
/// (all 54 V24 ESI role strings); when an explicit mask is configured, `ROLE_DIRECTOR` is
/// preserved without inflating the explicitly configured roles.
#[inline]
pub const fn esi_corp_role_mask(is_ceo: bool, effective_roles: u64) -> u64 {
    if !is_ceo {
        effective_roles
    } else if effective_roles == 0 {
        u64::MAX
    } else {
        effective_roles | corp_roles::ROLE_DIRECTOR
    }
}

/// Returns `true` when `char_id` holds any active global, scoped, or title role in `corp_id`
/// (excluding pending unmatured grants).
pub fn member_has_active_roles(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    now_unix: u64,
) -> bool {
    let bd = corp_role_breakdown(snap, corp_id, char_id, now_unix);
    bd.is_ceo || bd.any_active_roles() != 0
}

/// Computes `(is_ceo, effective_roles)` purely from `snap` without any `session_roles` fallback.
/// Location-scoped roles are evaluated only when an explicit `Some(location_id)` is provided.
pub fn effective_corp_roles_at_db(
    snap: &WorldStateSnapshot, corp_id: i64, char_id: i64, location_id: Option<i64>, now_unix: u64,
) -> (bool, u64) {
    let Some(corp) = snap.corporations.get(&corp_id) else { return (false, 0); };
    evaluate_corp_roles_for_record(snap, corp_id, corp, char_id, location_id, location_id.is_some(), Some(now_unix))
}

/// Evaluates `(is_ceo, effective_roles)` for `char_id` in `corp_id` as if no pending grant had
/// matured: pending grants add nothing until promoted and still suppress delayed/title bits.
///
/// Inventory mutation primitives have no clock, so time-gated promotions cannot be evaluated here
/// (on a live server, promotion runs on the 1 Hz tick). When `location_id` is `None`, location
/// falls back to the character's current station or structure.
pub fn effective_corp_roles_promoted_only(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    location_id: Option<i64>,
) -> (bool, u64) {
    let Some(corp) = snap.corporations.get(&corp_id) else {
        return (false, 0);
    };
    evaluate_corp_roles_for_record(snap, corp_id, corp, char_id, location_id, true, None)
}

/// Computes `(roles_at_hq, roles_at_base, roles_at_other)` purely from `snap` at `now_unix`
/// via the canonical [`corp_role_breakdown`] evaluator.
pub fn effective_scoped_corp_roles_db(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    now_unix: u64,
) -> (u64, u64, u64) {
    let bd = corp_role_breakdown(snap, corp_id, char_id, now_unix);
    (bd.roles_at_hq, bd.roles_at_base, bd.roles_at_other)
}

impl CorpActor {
    /// Resolves `char_id`'s DB corporation membership, alliance, and global effective roles.
    pub fn resolve(
        snap: &WorldStateSnapshot,
        sde: &SdeRegistry,
        char_id: i64,
        now_unix: u64,
    ) -> Self {
        Self::resolve_at(snap, sde, char_id, None, now_unix)
    }

    /// Resolves `char_id`'s DB corporation membership, alliance, and effective roles at `location_id`.
    pub fn resolve_at(
        snap: &WorldStateSnapshot,
        sde: &SdeRegistry,
        char_id: i64,
        location_id: Option<i64>,
        now_unix: u64,
    ) -> Self {
        let corp_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        Self::resolve_for_corp(snap, sde, corp_id, char_id, location_id, now_unix)
    }

    /// Resolves `char_id`'s DB authority specifically against `corp_id` at `location_id`.
    ///
    /// Synthetic fixtures without a `snap.characters` entry (`!char_in_db`) can still resolve
    /// `is_player_corp_member()` / `is_director()` when present in `corp.ceo_id` or non-empty
    /// `corp.members`, whereas [`Self::require_member`] strictly requires `char_in_db`.
    pub fn resolve_for_corp(
        snap: &WorldStateSnapshot,
        sde: &SdeRegistry,
        corp_id: i64,
        char_id: i64,
        location_id: Option<i64>,
        now_unix: u64,
    ) -> Self {
        let ch = snap.characters.get(&char_id);
        let char_in_db = ch.is_some();
        let is_npc_corp = is_npc_corporation(sde, corp_id);
        let corp_opt = snap.corporations.get(&corp_id);
        let corp_exists = corp_opt.is_some();

        if is_npc_corp {
            return Self {
                char_id, char_in_db, corp_id, alliance_id: None, corp_exists, is_npc_corp: true,
                is_member: ch.is_some_and(|c| c.corporation_id == corp_id),
                is_excluded: false, is_ceo: false, effective_roles: 0,
            };
        }

        let Some(corp) = corp_opt else {
            return Self {
                char_id, char_in_db, corp_id, alliance_id: None, corp_exists: false, is_npc_corp: false,
                is_member: false, is_excluded: false, is_ceo: false, effective_roles: 0,
            };
        };

        let wrong_char_corp = ch.is_some_and(|c| c.corporation_id != corp_id);
        let is_excluded = is_excluded_corp_member(corp, char_id);
        let is_member = !wrong_char_corp && !is_excluded;
        let alliance_id = if is_member && !is_excluded {
            resolve_corp_alliance_id(snap, sde, corp_id, ch)
        } else {
            None
        };
        let (is_ceo, effective_roles) = if is_member {
            evaluate_corp_roles_for_record(snap, corp_id, corp, char_id, location_id, false, Some(now_unix))
        } else {
            (false, 0)
        };

        Self {
            char_id, char_in_db, corp_id, alliance_id, corp_exists: true, is_npc_corp: false,
            is_member, is_excluded, is_ceo, effective_roles,
        }
    }

    pub fn is_player_corp_member(&self) -> bool {
        !self.is_npc_corp && self.corp_exists && self.is_member && !self.is_excluded
    }

    pub fn is_director(&self) -> bool {
        self.is_player_corp_member()
            && (self.is_ceo || (self.effective_roles & corp_roles::ROLE_DIRECTOR) != 0)
    }

    /// Checks whether all role bits in `required_all` (or `ROLE_DIRECTOR`/CEO) are held.
    pub fn has_role(&self, required_all: u64) -> bool {
        self.is_player_corp_member()
            && (self.is_ceo || corp_roles::has_role(self.effective_roles, required_all))
    }

    /// Checks whether any role bit in `any_mask` (or `ROLE_DIRECTOR`/CEO) is held.
    pub fn has_any_role(&self, any_mask: u64) -> bool {
        self.is_player_corp_member()
            && (self.is_ceo
                || corp_roles::has_role(self.effective_roles, corp_roles::ROLE_DIRECTOR)
                || (self.effective_roles & any_mask) != 0)
    }

    /// Convenience alias for `has_any_role(corp_roles::ROLE_DIRECTOR | any_mask)`.
    pub fn is_director_or(&self, any_mask: u64) -> bool {
        self.has_any_role(corp_roles::ROLE_DIRECTOR | any_mask)
    }

    pub fn role_tuple(&self) -> (bool, u64) {
        if self.is_player_corp_member() {
            (self.is_ceo, self.effective_roles)
        } else {
            (false, 0)
        }
    }

    /// Returns the MachoNet/Quasar session wire `corprole` bitmask (`u64::MAX` for CEO).
    #[inline]
    pub fn wire_session_corp_role(&self) -> u64 {
        wire_session_corp_role(self.is_ceo, self.effective_roles)
    }

    pub fn require_member(&self) -> Result<(), CorpActorDenied> {
        if !self.char_in_db || self.corp_id <= 0 {
            return Err(CorpActorDenied::NoCorporation);
        }
        if self.is_npc_corp {
            return Err(CorpActorDenied::NpcCorporation);
        }
        if !self.corp_exists {
            return Err(CorpActorDenied::CorporationNotFound);
        }
        if !self.is_member || self.is_excluded {
            return Err(CorpActorDenied::NotMember);
        }
        Ok(())
    }

    pub fn require_role(&self, required_all: u64) -> Result<(), CorpActorDenied> {
        self.require_member()?;
        if self.is_ceo || corp_roles::has_role(self.effective_roles, required_all) {
            Ok(())
        } else {
            Err(CorpActorDenied::RoleDenied)
        }
    }

    pub fn require_any_role(&self, any_mask: u64) -> Result<(), CorpActorDenied> {
        self.require_member()?;
        if self.has_any_role(any_mask) {
            Ok(())
        } else {
            Err(CorpActorDenied::RoleDenied)
        }
    }
}

/// Returns `true` when `char_id` holds any direct base role or assigned scoped/grantable role in `corp_id`.
pub fn member_has_direct_or_assigned_roles(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
) -> bool {
    if snap
        .corporations
        .get(&corp_id)
        .is_some_and(|c| c.member_base_roles(char_id) != 0)
    {
        return true;
    }
    snap.corp_role_assignments
        .get(&(corp_id, char_id))
        .is_some_and(|ra| {
            (ra.roles
                | ra.grantable_roles
                | ra.roles_at_hq
                | ra.grantable_roles_at_hq
                | ra.roles_at_base
                | ra.grantable_roles_at_base
                | ra.roles_at_other
                | ra.grantable_roles_at_other)
                != 0
        })
}

/// Returns `true` when a non-CEO role update alters `ROLE_DIRECTOR` across any direct or scoped slot.
pub fn non_ceo_update_touches_director_role(
    snap: &WorldStateSnapshot,
    corp_id: i64,
    target_char_id: i64,
    updates: [Option<u64>; 8],
) -> bool {
    let old_r = snap
        .corporations
        .get(&corp_id)
        .map_or(0, |c| c.member_base_roles(target_char_id));
    let old_ra = snap
        .corp_role_assignments
        .get(&(corp_id, target_char_id))
        .cloned()
        .unwrap_or_default();
    let current = [
        old_r,
        old_ra.grantable_roles,
        old_ra.roles_at_hq,
        old_ra.grantable_roles_at_hq,
        old_ra.roles_at_base,
        old_ra.grantable_roles_at_base,
        old_ra.roles_at_other,
        old_ra.grantable_roles_at_other,
    ];
    updates
        .into_iter()
        .zip(current)
        .any(|(opt, cur)| opt.is_some_and(|n| ((n ^ cur) & corp_roles::ROLE_DIRECTOR) != 0))
}

/// Splits a corp role mask into `(effective, pending, newly_added)` according to the 24h delayed
/// hangar-division role rule.
pub fn split_delayed_corp_hangar_roles(
    old_mask: u64,
    prev_pending: u64,
    new_mask: u64,
    touched: bool,
) -> (u64, u64, u64) {
    let hangar_div_mask = corp_roles::CORP_DELAYED_DIVISION_ROLE_MASK;
    let (held, desired) = (old_mask & hangar_div_mask, new_mask & hangar_div_mask);
    let newly = desired & !held & !prev_pending;
    let pend = if touched {
        newly | (desired & prev_pending)
    } else {
        prev_pending
    };
    let eff = if touched {
        (new_mask & !hangar_div_mask) | (desired & held)
    } else {
        old_mask
    };
    (eff, pend, newly)
}

/// Convenience wrapper for [`split_delayed_corp_hangar_roles`] when the caller passes `Option<u64>`.
pub fn split_delayed_corp_hangar_opt_roles(
    old_mask: u64,
    prev_pending: u64,
    opt_mask: Option<u64>,
) -> (u64, u64, u64, u64) {
    let new_m = opt_mask.unwrap_or(old_mask | prev_pending);
    let (eff, pend, newly) =
        split_delayed_corp_hangar_roles(old_mask, prev_pending, new_m, opt_mask.is_some());
    (new_m, eff, pend, newly)
}

/// Outcome of applying an optional direct role mask update with 24h hangar-division stasis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberDirectRoleEditResult {
    pub old_roles: u64,
    pub new_roles: u64,
    pub effective_roles: u64,
    pub pending_hangar: u64,
    pub newly_added_hangar: u64,
}

/// Applies an optional direct-role mask update for `char_id` in `corp_id` while enforcing
/// 24h delayed hangar-division role stasis and returning the before/after transition masks.
pub fn apply_member_direct_role_stasis_in_snap(
    snap: &mut WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    prev_pending_hangar: u64,
    desired_opt: Option<u64>,
) -> MemberDirectRoleEditResult {
    let old_roles = snap
        .corporations
        .get(&corp_id)
        .map_or(0, |c| c.member_base_roles(char_id));
    let (new_roles, effective_roles, pending_hangar, newly_added_hangar) =
        split_delayed_corp_hangar_opt_roles(old_roles, prev_pending_hangar, desired_opt);
    if let Some(corp) = snap.corporations.get_mut(&corp_id) {
        corp.member_roles.insert(char_id, effective_roles);
    }
    MemberDirectRoleEditResult {
        old_roles,
        new_roles,
        effective_roles,
        pending_hangar,
        newly_added_hangar,
    }
}

/// Operation verb for `corpRegistry.ExecuteActions("UpdateMember")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorpRoleActionVerb {
    Add,
    Remove,
    Set,
}

/// Target member property for `corpRegistry.ExecuteActions("UpdateMember")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorpRoleActionProperty {
    Roles,
    GrantableRoles,
    RolesAtHq,
    GrantableRolesAtHq,
    RolesAtBase,
    GrantableRolesAtBase,
    RolesAtOther,
    GrantableRolesAtOther,
    Titles,
    AccountKey,
    BaseId,
    DivisionId,
    SquadronId,
    Other,
}

/// Parsed action entry for [`apply_corp_member_role_actions_in_snap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorpMemberRoleAction {
    pub verb: CorpRoleActionVerb,
    pub property: CorpRoleActionProperty,
    pub value: i64,
}

/// Full role and stasis transition outcome produced by [`apply_corp_member_role_actions_in_snap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorpMemberRoleActionOutcome {
    pub old_role: u64,
    pub new_role: u64,
    pub effective_role: u64,
    pub pending_hangar: u64,
    pub newly_added_hangar: u64,
    pub old_hq: u64,
    pub eff_hq: u64,
    pub pend_hq: u64,
    pub newly_hq: u64,
    pub old_base: u64,
    pub eff_base: u64,
    pub pend_base: u64,
    pub newly_base: u64,
    pub old_other: u64,
    pub eff_other: u64,
    pub pend_other: u64,
    pub newly_other: u64,
    pub old_any_roles: u64,
    pub new_any_roles: u64,
    pub prev_pending: Option<(u64, u64)>,
    pub prev_scoped: Option<(u64, u64, u64, u64)>,
    pub role_touched: bool,
    pub hq_touched: bool,
    pub base_touched: bool,
    pub other_touched: bool,
}

/// Applies `ExecuteActions("UpdateMember")` mutations for `tid` in `corp_id`, enforcing Director
/// and grantable-role permissions plus 24h hangar-division stasis inside `snap`.
///
/// Returns `Err(())` when `CrpAccessDenied` applies.
#[allow(clippy::too_many_arguments)]
pub fn apply_corp_member_role_actions_in_snap(
    snap: &mut WorldStateSnapshot,
    corp_id: i64,
    tid: i64,
    is_ceo: bool,
    caller_is_director: bool,
    caller_grantable_global: u64,
    caller_grantable_hq: u64,
    caller_grantable_base: u64,
    caller_grantable_other: u64,
    actions: &[CorpMemberRoleAction],
    now_unix: u64,
) -> Result<CorpMemberRoleActionOutcome, ()> {
    let hangar_div_mask = corp_roles::CORP_DELAYED_DIVISION_ROLE_MASK;
    let old_role = snap
        .corporations
        .get(&corp_id)
        .map_or(0, |c| c.member_base_roles(tid));
    let (prev_pending, prev_scoped, prev_title_mask, old_title_roles) = snap
        .corp_governance
        .get(&corp_id)
        .map(|g| {
            let tm = g.member_titles.get(&tid).copied().unwrap_or(0);
            let tr = g.titles.iter().fold(0u64, |acc, (&t_id, &(_, r))| {
                let bit = title_id_to_bit(t_id);
                if (tm & bit) != 0 {
                    acc | r
                } else {
                    acc
                }
            });
            (
                g.pending_role_grants.get(&tid).copied(),
                g.pending_scoped_role_grants.get(&tid).copied(),
                tm,
                tr,
            )
        })
        .unwrap_or((None, None, 0, 0));
    let prev_pending_hangar = prev_pending.map_or(0, |(pm, _)| pm & hangar_div_mask);
    let (prev_hq_p, prev_base_p, prev_other_p) = prev_scoped.map_or((0, 0, 0), |(h, b, o, _)| {
        (h & hangar_div_mask, b & hangar_div_mask, o & hangar_div_mask)
    });
    let mut role_rec = snap.corp_role_assignments.get(&(corp_id, tid)).cloned().unwrap_or(
        crate::snapshot_ext::CorpMemberRoleAssignment {
            character_id: tid,
            roles: old_role,
            ..Default::default()
        },
    );
    let (old_hq, old_base, old_other) =
        (role_rec.roles_at_hq, role_rec.roles_at_base, role_rec.roles_at_other);
    let old_any_roles = old_role
        | prev_pending_hangar
        | old_hq
        | prev_hq_p
        | old_base
        | prev_base_p
        | old_other
        | prev_other_p
        | role_rec.grantable_roles
        | role_rec.grantable_roles_at_hq
        | role_rec.grantable_roles_at_base
        | role_rec.grantable_roles_at_other
        | old_title_roles;
    let mut latest_title_roles = old_title_roles;
    let (mut new_role, mut new_hq, mut new_base, mut new_other) = (
        old_role | prev_pending_hangar,
        old_hq | prev_hq_p,
        old_base | prev_base_p,
        old_other | prev_other_p,
    );
    let (mut role_touched, mut hq_touched, mut base_touched, mut other_touched) =
        (false, false, false, false);
    for act in actions {
        let val_i64 = act.value;
        let val_u64 = val_i64 as u64;
        let apply_mask = |cur: u64| -> u64 {
            match act.verb {
                CorpRoleActionVerb::Add => cur | val_u64,
                CorpRoleActionVerb::Remove => cur & !val_u64,
                CorpRoleActionVerb::Set => val_u64,
            }
        };
        if !caller_is_director
            && !matches!(
                act.property,
                CorpRoleActionProperty::Roles
                    | CorpRoleActionProperty::RolesAtHq
                    | CorpRoleActionProperty::RolesAtBase
                    | CorpRoleActionProperty::RolesAtOther
            )
        {
            return Err(());
        }
        let check_scoped = |cur: u64, next: u64, grantable: u64| -> Result<u64, ()> {
            if !is_ceo
                && (((cur ^ next) & corp_roles::ROLE_DIRECTOR) != 0
                    || (val_u64 & corp_roles::ROLE_DIRECTOR) != 0)
            {
                return Err(());
            }
            if !caller_is_director && ((cur ^ next) & !grantable) != 0 {
                return Err(());
            }
            Ok(next)
        };
        match act.property {
            CorpRoleActionProperty::Roles => {
                role_touched = true;
                new_role = check_scoped(new_role, apply_mask(new_role), caller_grantable_global)?;
            }
            CorpRoleActionProperty::GrantableRoles => {
                role_rec.grantable_roles = check_scoped(
                    role_rec.grantable_roles,
                    apply_mask(role_rec.grantable_roles),
                    caller_grantable_global,
                )?;
            }
            CorpRoleActionProperty::RolesAtHq => {
                hq_touched = true;
                new_hq = check_scoped(new_hq, apply_mask(new_hq), caller_grantable_hq)?;
            }
            CorpRoleActionProperty::GrantableRolesAtHq => {
                role_rec.grantable_roles_at_hq = check_scoped(
                    role_rec.grantable_roles_at_hq,
                    apply_mask(role_rec.grantable_roles_at_hq),
                    caller_grantable_hq,
                )?;
            }
            CorpRoleActionProperty::RolesAtBase => {
                base_touched = true;
                new_base = check_scoped(new_base, apply_mask(new_base), caller_grantable_base)?;
            }
            CorpRoleActionProperty::GrantableRolesAtBase => {
                role_rec.grantable_roles_at_base = check_scoped(
                    role_rec.grantable_roles_at_base,
                    apply_mask(role_rec.grantable_roles_at_base),
                    caller_grantable_base,
                )?;
            }
            CorpRoleActionProperty::RolesAtOther => {
                other_touched = true;
                new_other = check_scoped(new_other, apply_mask(new_other), caller_grantable_other)?;
            }
            CorpRoleActionProperty::GrantableRolesAtOther => {
                role_rec.grantable_roles_at_other = check_scoped(
                    role_rec.grantable_roles_at_other,
                    apply_mask(role_rec.grantable_roles_at_other),
                    caller_grantable_other,
                )?;
            }
            CorpRoleActionProperty::Titles => {
                let state = snap.corp_governance.entry(corp_id).or_default();
                let cur_t = state.member_titles.get(&tid).copied().unwrap_or(prev_title_mask);
                let next_t = apply_mask(cur_t);
                let prev_tp = state
                    .pending_title_role_grants
                    .get(&tid)
                    .filter(|&&(_, e)| now_unix < e)
                    .map_or(0, |&(b, _)| b & hangar_div_mask);
                let (mut old_td, mut new_td, mut old_tr_all, mut new_tr_all) =
                    (0u64, 0u64, 0u64, 0u64);
                for (&t_id, &(_, tr)) in &state.titles {
                    let bit = title_id_to_bit(t_id);
                    if (cur_t & bit) != 0 {
                        old_td |= tr & hangar_div_mask;
                        old_tr_all |= tr;
                    }
                    if (next_t & bit) != 0 {
                        new_td |= tr & hangar_div_mask;
                        new_tr_all |= tr;
                    }
                }
                if !is_ceo && ((old_tr_all ^ new_tr_all) & corp_roles::ROLE_DIRECTOR) != 0 {
                    return Err(());
                }
                let newly_td =
                    new_td & !(old_td & !prev_tp) & !(old_role & hangar_div_mask) & !prev_tp;
                let still_td = newly_td | (new_td & prev_tp);
                if still_td != 0 {
                    let r_at = if newly_td != 0 {
                        now_unix + 86_400
                    } else {
                        state
                            .pending_title_role_grants
                            .get(&tid)
                            .map_or(now_unix + 86_400, |&(_, e)| e)
                    };
                    state.pending_title_role_grants.insert(tid, (still_td, r_at));
                } else {
                    state.pending_title_role_grants.remove(&tid);
                }
                state.member_titles.insert(tid, next_t);
                latest_title_roles = new_tr_all;
            }
            CorpRoleActionProperty::AccountKey => {
                if (1000..=1006).contains(&val_i64) {
                    snap.corp_governance
                        .entry(corp_id)
                        .or_default()
                        .member_account_keys
                        .insert(tid, val_i64);
                }
            }
            CorpRoleActionProperty::BaseId => {
                let state = snap.corp_governance.entry(corp_id).or_default();
                if val_i64 > 0 {
                    state.member_bases.insert(tid, val_i64);
                } else {
                    state.member_bases.remove(&tid);
                }
            }
            CorpRoleActionProperty::DivisionId => {
                snap.corp_governance
                    .entry(corp_id)
                    .or_default()
                    .member_divisions
                    .entry(tid)
                    .or_insert((0, 0))
                    .0 = val_i64;
            }
            CorpRoleActionProperty::SquadronId => {
                snap.corp_governance
                    .entry(corp_id)
                    .or_default()
                    .member_divisions
                    .entry(tid)
                    .or_insert((0, 0))
                    .1 = val_i64;
            }
            CorpRoleActionProperty::Other => {}
        }
    }
    let (effective_role, pending_hangar, newly_added_hangar) =
        split_delayed_corp_hangar_roles(old_role, prev_pending_hangar, new_role, role_touched);
    let (eff_hq, pend_hq, newly_hq) =
        split_delayed_corp_hangar_roles(old_hq, prev_hq_p, new_hq, hq_touched);
    let (eff_base, pend_base, newly_base) =
        split_delayed_corp_hangar_roles(old_base, prev_base_p, new_base, base_touched);
    let (eff_other, pend_other, newly_other) =
        split_delayed_corp_hangar_roles(old_other, prev_other_p, new_other, other_touched);
    let new_any_roles = effective_role
        | pending_hangar
        | eff_hq
        | pend_hq
        | eff_base
        | pend_base
        | eff_other
        | pend_other
        | role_rec.grantable_roles
        | role_rec.grantable_roles_at_hq
        | role_rec.grantable_roles_at_base
        | role_rec.grantable_roles_at_other
        | latest_title_roles;
    role_rec.roles = effective_role;
    role_rec.roles_at_hq = eff_hq;
    role_rec.roles_at_base = eff_base;
    role_rec.roles_at_other = eff_other;
    if let Some(corp) = snap.corporations.get_mut(&corp_id) {
        corp.member_roles.insert(tid, effective_role);
    }
    snap.corp_role_assignments.insert((corp_id, tid), role_rec);
    Ok(CorpMemberRoleActionOutcome {
        old_role,
        new_role,
        effective_role,
        pending_hangar,
        newly_added_hangar,
        old_hq,
        eff_hq,
        pend_hq,
        newly_hq,
        old_base,
        eff_base,
        pend_base,
        newly_base,
        old_other,
        eff_other,
        pend_other,
        newly_other,
        old_any_roles,
        new_any_roles,
        prev_pending,
        prev_scoped,
        role_touched,
        hq_touched,
        base_touched,
        other_touched,
    })
}

/// Summary of matured direct and scoped role grants promoted into active corporation roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromotedCorpRoleGrant {
    pub character_id: i64,
    pub direct_promoted: bool,
    pub scoped_promoted: bool,
    pub old_roles: u64,
    pub new_roles: u64,
    pub new_assigned_roles: u64,
    pub old_roles_at_hq: u64,
    pub new_roles_at_hq: u64,
    pub old_roles_at_base: u64,
    pub new_roles_at_base: u64,
    pub old_roles_at_other: u64,
    pub new_roles_at_other: u64,
}

/// Promotes matured direct and scoped corp role grants into `corporations[..].member_roles` and
/// `corp_role_assignments`, returning per-member before/after deltas for session updates.
pub fn promote_due_corp_role_grants_in_snap(
    snap: &mut WorldStateSnapshot,
    corp_id: i64,
    promoted: &[(i64, u64)],
    promoted_scoped: &[(i64, u64, u64, u64)],
) -> Vec<PromotedCorpRoleGrant> {
    let mut touched: std::collections::BTreeMap<i64, (bool, bool, u64, u64, u64, u64)> =
        std::collections::BTreeMap::new();
    for &(mid, _) in promoted {
        let e = touched.entry(mid).or_insert_with(|| {
            let r0 = snap
                .corporations
                .get(&corp_id)
                .map_or(0, |c| c.member_base_roles(mid));
            let ra0 = snap
                .corp_role_assignments
                .get(&(corp_id, mid))
                .cloned()
                .unwrap_or_default();
            (true, false, r0, ra0.roles_at_hq, ra0.roles_at_base, ra0.roles_at_other)
        });
        e.0 = true;
    }
    for &(mid, _, _, _) in promoted_scoped {
        let e = touched.entry(mid).or_insert_with(|| {
            let r0 = snap
                .corporations
                .get(&corp_id)
                .map_or(0, |c| c.member_base_roles(mid));
            let ra0 = snap
                .corp_role_assignments
                .get(&(corp_id, mid))
                .cloned()
                .unwrap_or_default();
            (false, true, r0, ra0.roles_at_hq, ra0.roles_at_base, ra0.roles_at_other)
        });
        e.1 = true;
    }
    for &(mid, p_mask) in promoted {
        let new_eff = snap.corporations.get_mut(&corp_id).map_or(p_mask, |corp| {
            let entry = corp.member_roles.entry(mid).or_insert(0);
            *entry |= p_mask;
            *entry
        });
        let ra = snap
            .corp_role_assignments
            .entry((corp_id, mid))
            .or_insert_with(|| crate::snapshot_ext::CorpMemberRoleAssignment {
                character_id: mid,
                ..Default::default()
            });
        ra.roles |= new_eff;
    }
    for &(mid, hq, base, other) in promoted_scoped {
        let ra = snap
            .corp_role_assignments
            .entry((corp_id, mid))
            .or_insert_with(|| crate::snapshot_ext::CorpMemberRoleAssignment {
                character_id: mid,
                ..Default::default()
            });
        ra.roles_at_hq |= hq;
        ra.roles_at_base |= base;
        ra.roles_at_other |= other;
    }
    touched
        .into_iter()
        .map(
            |(mid, (direct_promoted, scoped_promoted, r0, hq0, base0, other0))| {
                let r1 = snap
                    .corporations
                    .get(&corp_id)
                    .map_or(r0, |c| c.member_base_roles(mid));
                let ra1 = snap
                    .corp_role_assignments
                    .get(&(corp_id, mid))
                    .cloned()
                    .unwrap_or_default();
                PromotedCorpRoleGrant {
                    character_id: mid,
                    direct_promoted,
                    scoped_promoted,
                    old_roles: r0,
                    new_roles: r1,
                    new_assigned_roles: ra1.roles,
                    old_roles_at_hq: hq0,
                    new_roles_at_hq: ra1.roles_at_hq,
                    old_roles_at_base: base0,
                    new_roles_at_base: ra1.roles_at_base,
                    old_roles_at_other: other0,
                    new_roles_at_other: ra1.roles_at_other,
                }
            },
        )
        .collect()
}

/// Transfers `corp_id`'s CEO seat from `old_ceo_id` to `new_ceo_id` in `snap` without storing `u64::MAX`
/// in database role storage.
pub fn transfer_ceo_in_snap(
    snap: &mut WorldStateSnapshot,
    corp_id: i64,
    old_ceo_id: i64,
    new_ceo_id: i64,
    clear_all_old_ceo_direct_roles: bool,
) {
    if let Some(corp) = snap.corporations.get_mut(&corp_id) {
        if old_ceo_id > 0 && old_ceo_id != new_ceo_id {
            let clear_old = clear_all_old_ceo_direct_roles
                || corp.member_base_roles_opt(old_ceo_id) == Some(u64::MAX);
            if clear_old {
                corp.member_roles.insert(old_ceo_id, 0);
            }
        }
        corp.ceo_id = new_ceo_id;
        if new_ceo_id > 0 && corp.member_base_roles_opt(new_ceo_id) == Some(u64::MAX) {
            corp.member_roles.remove(&new_ceo_id);
        }
    }
    if old_ceo_id > 0 && old_ceo_id != new_ceo_id {
        snap.corp_role_assignments.remove(&(corp_id, old_ceo_id));
        snap.char_scoped_roles.remove(&old_ceo_id);
    }
    if new_ceo_id > 0 {
        snap.char_scoped_roles.remove(&new_ceo_id);
    }
}

#[cfg(test)]
#[path = "corp_actor_tests.rs"]
mod corp_actor_tests;
