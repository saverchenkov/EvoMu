//! Protocol-agnostic corporation/alliance war domain state transitions, predicates,
//! and Windows FILETIME conversion helpers (`#1488`, `#506`, `#1196`).
//!
//! All reads of "active war / active ally" honor war combat warm-up (`WAR_TIMER_SECS` for
//! non-mutual wars), scheduled finish timestamps (`finish_at_unix`), and ally windows
//! (`[effective_unix, expires_unix)`). All state mutations update `snap.wars`,
//! `snap.war_state`, `snap.war_lifecycle_meta`, and `snap.war_kills_index` together so the
//! stores never diverge.

#![forbid(unsafe_code)]

use crate::domain::DomainError;
use eve_db::clock::WallFileTime;
use eve_db::snapshot_ext::WarAllyRecord;
pub use eve_db::snapshot_ext::{
    entity_matches_war_owner, is_ally_neg_active_at, is_ally_window_active_at,
    resolve_entity_alliance_id, war_matches_killmail, war_matches_killmail_with_fallback,
    war_started_unix, WAR_TIMER_SECS,
};
use eve_db::{
    IskCents, PersistedNegKind, PersistedNegStatus, PersistedPeaceTreaty, PersistedWarMeta,
    PersistedWarNegotiation, WarRecord, WorldStateSnapshot,
};
use eve_sde::classification::is_npc_corp_id_range;

/// War declaration ISK fee charged to the aggressor corporation's master wallet (`#506`).
pub const WAR_DECLARATION_FEE_ISK: i64 = 100_000_000;
/// 14-day peace treaty duration (seconds) after an accepted surrender negotiation.
pub const PEACE_TREATY_SECS: u64 = 14 * 86_400;

/// Action requested against a pending `Offered` ally negotiation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllyNegotiationAction {
    Accept,
    Decline,
    Retract,
}

/// Outcome of [`accept_mutual_war_invite`], committing stale-invite cleanup on soft rejections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MutualWarAcceptOutcome {
    /// Invite accepted and mutual war created.
    Started { war_id: i64 },
    /// Both corps belong to the same alliance; stale invite was removed.
    RejectedSameAlliance,
    /// Corps are already at war; stale invite was removed.
    RejectedAlreadyAtWar,
}

/// Outcome of [`resolve_ally_negotiation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllyNegotiationOutcome {
    pub war_id: i64,
    pub ally_id: i64,
    pub effective_unix: Option<u64>,
}

/// Outcome of [`resolve_surrender_negotiation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurrenderNegotiationOutcome {
    pub war_id: i64,
    pub timing: Option<(u64, u64)>,
}

/// Previous and updated Unix timestamps produced by [`set_declare_time`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeclareTimeUpdate {
    pub prev_declared_unix: u64,
    pub prev_started_unix: u64,
    pub new_started_unix: u64,
}

impl AllyNegotiationAction {
    /// Typed [`PersistedNegStatus`] written to `PersistedWarNegotiation::status`.
    pub const fn status(self) -> PersistedNegStatus {
        match self {
            Self::Accept => PersistedNegStatus::Accepted,
            Self::Decline => PersistedNegStatus::Declined,
            Self::Retract => PersistedNegStatus::Retracted,
        }
    }

    /// Wire status string written to negotiation responses and notifications.
    pub const fn status_str(self) -> &'static str {
        self.status().as_str()
    }
}

/// Converts Unix epoch seconds (`>= 0`) into a strongly-typed [`WallFileTime`].
#[inline]
pub const fn unix_to_wall_filetime(unix_secs: u64) -> WallFileTime {
    WallFileTime::from_unix_secs_saturating(unix_secs)
}

/// Converts an optional Unix timestamp into an optional [`WallFileTime`].
#[inline]
pub fn opt_unix_to_wall_filetime(unix_secs: Option<u64>) -> Option<WallFileTime> {
    unix_secs.map(unix_to_wall_filetime)
}

/// Converts Unix epoch seconds (`>= 0`) into Windows FILETIME ticks (`100ns` since `1601-01-01 UTC`).
#[inline]
pub fn unix_to_filetime(unix_secs: u64) -> i64 {
    unix_to_wall_filetime(unix_secs).as_ticks()
}

/// Converts an optional Unix timestamp into Windows FILETIME ticks.
#[inline]
pub fn opt_unix_to_filetime(unix_secs: Option<u64>) -> Option<i64> {
    opt_unix_to_wall_filetime(unix_secs).map(WallFileTime::as_ticks)
}

#[inline]
fn effective_alliance_id(
    snap: &WorldStateSnapshot,
    entity_id: i64,
    alliance_hint: Option<i64>,
) -> Option<i64> {
    alliance_hint
        .filter(|&a| a > 0 && snap.alliances.contains_key(&a))
        .or_else(|| resolve_entity_alliance_id(snap, entity_id))
}

/// Returns `true` when `entity_a` and `entity_b` share the same positive alliance.
pub fn same_alliance(snap: &WorldStateSnapshot, entity_a: i64, entity_b: i64) -> bool {
    let aa = resolve_entity_alliance_id(snap, entity_a);
    aa.is_some() && aa == resolve_entity_alliance_id(snap, entity_b)
}

/// Returns `true` when `corp_id` is `side_id` itself or is the executor corp of alliance `side_id`.
pub fn corp_represents_war_side(snap: &WorldStateSnapshot, corp_id: i64, side_id: i64) -> bool {
    corp_id > 0
        && side_id > 0
        && (corp_id == side_id
            || snap
                .alliances
                .get(&side_id)
                .is_some_and(|a| a.executor_corp_id == corp_id))
}

/// Returns `true` when `w` permits legal war combat at `now_unix`:
/// `w.active`, not past `finish_at_unix`, and `now_unix >= war_started_unix(w)`.
pub fn is_war_combat_active_at(snap: &WorldStateSnapshot, w: &WarRecord, now_unix: u64) -> bool {
    if !w.active {
        return false;
    }
    if snap
        .war_state
        .wars
        .get(&w.war_id)
        .and_then(|m| m.finish_at_unix)
        .is_some_and(|f| now_unix >= f)
    {
        return false;
    }
    now_unix >= war_started_unix(w)
}

#[inline]
fn is_defender_or_ally_opt(
    snap: &WorldStateSnapshot,
    w: &WarRecord,
    entity_id: i64,
    alliance_hint: Option<i64>,
    now_unix_opt: Option<u64>,
) -> bool {
    entity_matches_war_owner(snap, entity_id, alliance_hint, w.defender_corp_id)
        || snap.war_state.negotiations.iter().any(|n| {
            let ally_ok = match now_unix_opt {
                Some(now) => is_ally_neg_active_at(n, now),
                None => {
                    n.kind == PersistedNegKind::Ally
                        && n.status == PersistedNegStatus::Accepted
                        && n.expires_unix
                            .is_none_or(|exp| exp > n.effective_unix.unwrap_or(0))
                }
            };
            n.war_id == w.war_id
                && ally_ok
                && entity_matches_war_owner(snap, entity_id, alliance_hint, n.from_corp)
        })
}

/// Returns `true` when an unended war (`w.active`) already exists directly between `corp_a` and `corp_b`
/// (including during the initial 24h declaration warm-up, preventing duplicate declarations).
pub fn already_at_war(snap: &WorldStateSnapshot, corp_a: i64, corp_b: i64) -> bool {
    snap.wars.values().any(|w| {
        w.active
            && ((w.aggressor_corp_id == corp_a && w.defender_corp_id == corp_b)
                || (w.aggressor_corp_id == corp_b && w.defender_corp_id == corp_a))
    })
}

/// Canonical check for whether `entity_a` and `entity_b` are at combat-active war at `now_unix`,
/// honoring `w.active`, `finish_at_unix`, 24h spool-up, alliance wars, and `ally_expires_unix`.
pub fn active_war_between(
    snap: &WorldStateSnapshot,
    entity_a: i64,
    entity_b: i64,
    now_unix: u64,
) -> bool {
    active_war_between_with_hints(snap, entity_a, None, entity_b, None, now_unix)
}

/// Same as [`active_war_between`], also accepting explicit character/session `alliance_id` hints
/// when `CorporationRecord::alliance_id` is absent (such as isolated CrimeWatch test snapshots).
pub fn active_war_between_with_hints(
    snap: &WorldStateSnapshot,
    entity_a: i64,
    alliance_a_hint: Option<i64>,
    entity_b: i64,
    alliance_b_hint: Option<i64>,
    now_unix: u64,
) -> bool {
    active_war_between_opt(
        snap,
        entity_a,
        alliance_a_hint,
        entity_b,
        alliance_b_hint,
        Some(now_unix),
    )
}

/// Shared active-war check supporting both timestamped combat windows (`Some(now)`) and
/// untimed structure ACL checks (`None`, enforcing `w.active`, alliance ownership, and allies).
pub fn active_war_between_opt(
    snap: &WorldStateSnapshot,
    entity_a: i64,
    alliance_a_hint: Option<i64>,
    entity_b: i64,
    alliance_b_hint: Option<i64>,
    now_unix_opt: Option<u64>,
) -> bool {
    if entity_a > 0 && entity_a == entity_b {
        return false;
    }
    let all_a = effective_alliance_id(snap, entity_a, alliance_a_hint);
    let all_b = effective_alliance_id(snap, entity_b, alliance_b_hint);
    if (entity_a <= 0 && all_a.is_none()) || (entity_b <= 0 && all_b.is_none()) {
        return false;
    }
    if all_a.is_some() && all_a == all_b {
        return false;
    }
    snap.wars.values().any(|w| {
        let war_ok = match now_unix_opt {
            Some(now) => is_war_combat_active_at(snap, w, now),
            None => w.active,
        };
        if !war_ok {
            return false;
        }
        let a_agg = entity_matches_war_owner(snap, entity_a, alliance_a_hint, w.aggressor_corp_id);
        let b_agg = entity_matches_war_owner(snap, entity_b, alliance_b_hint, w.aggressor_corp_id);
        (a_agg && is_defender_or_ally_opt(snap, w, entity_b, alliance_b_hint, now_unix_opt))
            || (b_agg && is_defender_or_ally_opt(snap, w, entity_a, alliance_a_hint, now_unix_opt))
    })
}

/// Returns `true` when `entity_id` (or `alliance_hint`) is engaged in an ongoing unended war
/// (`w.active` and not past `finish_at_unix`), including active defender allies.
pub fn is_entity_in_ongoing_war(
    snap: &WorldStateSnapshot,
    entity_id: i64,
    alliance_hint: Option<i64>,
    now_unix: u64,
) -> bool {
    snap.wars.values().any(|w| {
        if !w.active
            || snap
                .war_state
                .wars
                .get(&w.war_id)
                .and_then(|m| m.finish_at_unix)
                .is_some_and(|f| now_unix >= f)
        {
            return false;
        }
        entity_matches_war_owner(snap, entity_id, alliance_hint, w.aggressor_corp_id)
            || is_defender_or_ally_opt(snap, w, entity_id, alliance_hint, Some(now_unix))
    })
}

/// Returns `true` when `helper` assisting `beneficiary` crosses a combat-active war boundary
/// (CrimeWatch war-interference suspect rule), honoring `ally_expires_unix`.
pub fn is_war_interference(
    snap: &WorldStateSnapshot,
    helper_corp: i64,
    helper_alliance_hint: Option<i64>,
    beneficiary_corp: i64,
    beneficiary_alliance_hint: Option<i64>,
    now_unix: u64,
) -> bool {
    snap.wars.values().any(|w| {
        if !is_war_combat_active_at(snap, w, now_unix) {
            return false;
        }
        let ben_agg = entity_matches_war_owner(
            snap,
            beneficiary_corp,
            beneficiary_alliance_hint,
            w.aggressor_corp_id,
        );
        let helper_agg =
            entity_matches_war_owner(snap, helper_corp, helper_alliance_hint, w.aggressor_corp_id);
        let ben_def = is_defender_or_ally_opt(
            snap,
            w,
            beneficiary_corp,
            beneficiary_alliance_hint,
            Some(now_unix),
        );
        let helper_def = is_defender_or_ally_opt(
            snap,
            w,
            helper_corp,
            helper_alliance_hint,
            Some(now_unix),
        );
        (ben_agg && !helper_agg) || (ben_def && !helper_def)
    })
}

/// Returns `true` when `entity_id` (or `alliance_hint`) is a party to `war_id` at `now_unix`:
/// direct aggressor/defender, member of aggressor/defender alliance, or an active defender ally
/// honoring `[effective_unix, ally_expires_unix)`.
pub fn is_war_participant(
    snap: &WorldStateSnapshot,
    war_id: i64,
    entity_id: i64,
    alliance_hint: Option<i64>,
    now_unix: u64,
) -> bool {
    let Some(w) = snap.wars.get(&war_id) else {
        return false;
    };
    let eff_all = effective_alliance_id(snap, entity_id, alliance_hint);
    if entity_id <= 0 && eff_all.is_none() {
        return false;
    }
    if entity_id > 0 && (entity_id == w.aggressor_corp_id || entity_id == w.defender_corp_id) {
        return true;
    }
    if eff_all.is_some()
        && (eff_all == Some(w.aggressor_corp_id)
            || eff_all == Some(w.defender_corp_id)
            || eff_all == resolve_entity_alliance_id(snap, w.aggressor_corp_id)
            || eff_all == resolve_entity_alliance_id(snap, w.defender_corp_id))
    {
        return true;
    }
    snap.war_state.negotiations.iter().any(|n| {
        n.war_id == war_id
            && is_ally_neg_active_at(n, now_unix)
            && entity_matches_war_owner(snap, entity_id, alliance_hint, n.from_corp)
    })
}

fn is_war_defender_or_ally_for_killmail(
    snap: &WorldStateSnapshot,
    war_id: i64,
    defender_corp_id: i64,
    corp: i64,
    alliance: Option<i64>,
    kill_time_unix: u64,
) -> bool {
    entity_matches_war_owner(snap, corp, alliance, defender_corp_id)
        || snap.war_state.negotiations.iter().any(|n| {
            n.war_id == war_id
                && is_ally_neg_active_at(n, kill_time_unix)
                && entity_matches_war_owner(snap, corp, alliance, n.from_corp)
        })
}

/// Returns `true` when `caller_corp` (with optional `caller_alliance`) is authorized to read a
/// killmail (`victim` vs `attackers`) at `kill_time_unix` via an active or historical war.
///
/// Honors known kill time (`> 0`), 24h warmup (`war_started_unix`), finish timestamps, and
/// ally `[effective_unix, expires_unix)` windows. When `allow_alliance_fallback` is `false`
/// (definitively stamped kill-time affiliations), `None` party alliances never fall back to
/// current `snap.alliances`.
pub fn is_war_killmail_authorized_with_fallback(
    snap: &WorldStateSnapshot,
    caller_corp: i64,
    caller_alliance: Option<i64>,
    vic_corp: i64,
    vic_alliance: Option<i64>,
    attackers: &[(i64, Option<i64>)],
    kill_time_unix: u64,
    allow_alliance_fallback: bool,
) -> bool {
    if caller_corp <= 0 || is_npc_corp_id_range(caller_corp) {
        return false;
    }
    snap.wars.iter().any(|(&war_id, w)| {
        war_matches_killmail_with_fallback(
            snap,
            war_id,
            w,
            vic_corp,
            vic_alliance,
            attackers,
            kill_time_unix,
            allow_alliance_fallback,
        ) && (entity_matches_war_owner(snap, caller_corp, caller_alliance, w.aggressor_corp_id)
            || is_war_defender_or_ally_for_killmail(
                snap,
                war_id,
                w.defender_corp_id,
                caller_corp,
                caller_alliance,
                kill_time_unix,
            ))
    })
}

/// Backward-compatible wrapper allowing current-alliance fallback for `None` alliance hints.
pub fn is_war_killmail_authorized(
    snap: &WorldStateSnapshot,
    caller_corp: i64,
    caller_alliance: Option<i64>,
    vic_corp: i64,
    vic_alliance: Option<i64>,
    attackers: &[(i64, Option<i64>)],
    kill_time_unix: u64,
) -> bool {
    is_war_killmail_authorized_with_fallback(
        snap,
        caller_corp,
        caller_alliance,
        vic_corp,
        vic_alliance,
        attackers,
        kill_time_unix,
        true,
    )
}

/// Resolves the lowest matching `war_id` for a killmail (`victim` vs `attackers`) at
/// `kill_time_unix`, honoring alliance wars, 24h warmup (`war_started_unix`), finish bounds,
/// and ally `[effective_unix, expires_unix)` windows. When `allow_alliance_fallback` is `false`
/// (definitively stamped kill-time affiliations), `None` alliances never fall back to current
/// `snap.alliances`.
pub fn resolve_killmail_war_id_with_fallback(
    snap: &WorldStateSnapshot,
    vic_corp: i64,
    vic_alliance: Option<i64>,
    attackers: &[(i64, Option<i64>)],
    kill_time_unix: u64,
    allow_alliance_fallback: bool,
) -> Option<i64> {
    if kill_time_unix == 0 || (vic_corp <= 0 && vic_alliance.is_none()) || attackers.is_empty() {
        return None;
    }
    snap.wars
        .iter()
        .filter(|(&war_id, w)| {
            eve_db::snapshot_ext::war_matches_killmail_with_fallback(
                snap,
                war_id,
                w,
                vic_corp,
                vic_alliance,
                attackers,
                kill_time_unix,
                allow_alliance_fallback,
            )
        })
        .map(|(&war_id, _)| war_id)
        .min()
}

/// Backward-compatible wrapper allowing current-alliance fallback for `None` alliance hints.
pub fn resolve_killmail_war_id(
    snap: &WorldStateSnapshot,
    vic_corp: i64,
    vic_alliance: Option<i64>,
    attackers: &[(i64, Option<i64>)],
    kill_time_unix: u64,
) -> Option<i64> {
    resolve_killmail_war_id_with_fallback(
        snap,
        vic_corp,
        vic_alliance,
        attackers,
        kill_time_unix,
        true,
    )
}

/// Builds a [`WarAllyRecord`] for an entity ID, tagging alliances vs corporations against
/// `snap.alliances` and `snap.corporations`.
pub fn resolve_ally_record(snap: &WorldStateSnapshot, ally_id: i64) -> WarAllyRecord {
    if !snap.corporations.contains_key(&ally_id) && snap.alliances.contains_key(&ally_id) {
        WarAllyRecord {
            corporation_id: None,
            alliance_id: Some(ally_id),
        }
    } else {
        WarAllyRecord {
            corporation_id: Some(ally_id),
            alliance_id: None,
        }
    }
}

fn ally_record_matches_id(ally: &WarAllyRecord, ally_id: i64) -> bool {
    ally.corporation_id == Some(ally_id) || ally.alliance_id == Some(ally_id)
}

fn ally_negotiation_expiry(
    snap: &WorldStateSnapshot,
    war_id: i64,
    ally_id: i64,
) -> Option<u64> {
    snap.war_state
        .negotiations
        .iter()
        .rev()
        .find(|n| {
            n.war_id == war_id
                && n.kind == PersistedNegKind::Ally
                && n.status == PersistedNegStatus::Accepted
                && n.from_corp == ally_id
        })
        .and_then(|n| n.expires_unix)
}

fn is_lifecycle_ally_expired(
    snap: &WorldStateSnapshot,
    war_id: i64,
    ally: &WarAllyRecord,
    now_unix: u64,
) -> bool {
    [ally.corporation_id, ally.alliance_id]
        .into_iter()
        .flatten()
        .any(|id| ally_negotiation_expiry(snap, war_id, id).is_some_and(|exp| now_unix >= exp))
}

/// Returns active defender [`WarAllyRecord`]s for `war_id` at `at_unix`, honoring ally
/// `[effective_unix, expires_unix)` windows while preserving unnegotiated lifecycle seeds.
pub fn active_war_ally_records(
    snap: &WorldStateSnapshot,
    war_id: i64,
    at_unix: u64,
) -> Vec<WarAllyRecord> {
    let lm_allies = snap
        .war_lifecycle_meta
        .get(&war_id)
        .map(|m| m.allies.as_slice())
        .unwrap_or(&[]);
    let mut out: Vec<WarAllyRecord> = Vec::new();
    for n in &snap.war_state.negotiations {
        if n.war_id == war_id && is_ally_neg_active_at(n, at_unix) {
            let rec = lm_allies
                .iter()
                .find(|a| ally_record_matches_id(a, n.from_corp))
                .cloned()
                .unwrap_or_else(|| resolve_ally_record(snap, n.from_corp));
            if !out.contains(&rec) {
                out.push(rec);
            }
        }
    }
    for ally in lm_allies {
        let has_neg = snap.war_state.negotiations.iter().any(|n| {
            n.war_id == war_id
                && n.kind == PersistedNegKind::Ally
                && ally_record_matches_id(ally, n.from_corp)
        });
        if !has_neg
            && !is_lifecycle_ally_expired(snap, war_id, ally, at_unix)
            && !out.contains(ally)
        {
            out.push(ally.clone());
        }
    }
    out
}

/// Returns `true` when any `war_lifecycle_meta` ally entry has expired at or before `now_unix`.
pub fn has_expired_lifecycle_allies(snap: &WorldStateSnapshot, now_unix: u64) -> bool {
    snap.war_lifecycle_meta.iter().any(|(&war_id, lm)| {
        lm.allies
            .iter()
            .any(|ally| is_lifecycle_ally_expired(snap, war_id, ally, now_unix))
    })
}

/// Prunes expired allies (`now_unix >= expires_unix`) from `snap.war_lifecycle_meta`.
pub fn prune_expired_lifecycle_allies(snap: &mut WorldStateSnapshot, now_unix: u64) {
    let expired_by_war: Vec<(i64, Vec<i64>)> = snap
        .war_lifecycle_meta
        .iter()
        .filter_map(|(&war_id, lm)| {
            let expired: Vec<i64> = lm
                .allies
                .iter()
                .filter_map(|ally| {
                    [ally.corporation_id, ally.alliance_id]
                        .into_iter()
                        .flatten()
                        .find(|&id| {
                            ally_negotiation_expiry(snap, war_id, id)
                                .is_some_and(|exp| now_unix >= exp)
                        })
                })
                .collect();
            (!expired.is_empty()).then_some((war_id, expired))
        })
        .collect();
    for (war_id, expired_ids) in expired_by_war {
        if let Some(lm) = snap.war_lifecycle_meta.get_mut(&war_id) {
            lm.allies.retain(|ally| {
                !expired_ids
                    .iter()
                    .any(|&id| ally_record_matches_id(ally, id))
            });
        }
        snap.refresh_war_kills_for_war(war_id);
    }
}

/// Resolves `(time_started_unix, time_finished_unix)` for an accepted ally in `war_id`.
///
/// Returns `None` for `time_finished_unix` when the ally contract has no stored expiry, rather
/// than synthesizing an arbitrary finish timestamp.
pub fn ally_contract_window(
    snap: &WorldStateSnapshot,
    war_id: i64,
    ally_id: i64,
    fallback_now_unix: u64,
) -> (u64, Option<u64>) {
    let neg_opt = snap.war_state.negotiations.iter().rev().find(|n| {
        n.war_id == war_id
            && n.kind == PersistedNegKind::Ally
            && n.status == PersistedNegStatus::Accepted
            && n.from_corp == ally_id
    });
    let started = neg_opt
        .and_then(|n| n.effective_unix)
        .unwrap_or(fallback_now_unix);
    let finished = neg_opt.and_then(|n| n.expires_unix);
    (started, finished)
}

/// Resolves a valid GM defender ally into a [`WarAllyRecord`] (corporation or alliance), rejecting
/// invalid IDs and war participants/same-alliance entities.
pub fn war_ally_record_for_entity(
    snap: &WorldStateSnapshot,
    war: &WarRecord,
    ally_id: i64,
) -> Result<WarAllyRecord, DomainError> {
    if ally_id <= 0 {
        return Err(DomainError::invalid_input(
            "InvalidArgument",
            "allyID must be a positive corporation or alliance ID",
        ));
    }
    if ally_id == war.aggressor_corp_id
        || ally_id == war.defender_corp_id
        || same_alliance(snap, ally_id, war.aggressor_corp_id)
        || same_alliance(snap, ally_id, war.defender_corp_id)
    {
        return Err(DomainError::conflict(
            "CannotAllyOwnWar",
            format!("Target {ally_id} cannot ally with its own war {}", war.war_id),
        ));
    }
    if !snap.corporations.contains_key(&ally_id) && !snap.alliances.contains_key(&ally_id) {
        return Err(DomainError::invalid_input(
            "InvalidWarTarget",
            format!("Unknown corporation or alliance allyID {ally_id}"),
        ));
    }
    Ok(resolve_ally_record(snap, ally_id))
}

/// Debits `amount` from `corp_id` master wallet division 1.
pub fn debit_corp(
    snap: &mut WorldStateSnapshot,
    corp_id: i64,
    amount: IskCents,
) -> Result<(), DomainError> {
    let corp = snap.corporations.get_mut(&corp_id).ok_or_else(|| {
        DomainError::not_found("CorporationNotFound", format!("Corporation {corp_id} not found"))
    })?;
    corp.ensure_wallet_divisions();
    let cur = corp.division_balance(1);
    let next = cur.checked_sub(amount).ok_or_else(|| {
        DomainError::precondition_failed(
            "InsufficientFunds",
            format!(
                "Corporation {corp_id} master wallet cannot cover {} ISK",
                amount.to_wire_f64()
            ),
        )
    })?;
    corp.set_division_balance(1, next);
    Ok(())
}

/// Credits `amount` to `corp_id` master wallet division 1 (no-op if `corp_id` is absent).
pub fn credit_corp(snap: &mut WorldStateSnapshot, corp_id: i64, amount: IskCents) {
    if let Some(corp) = snap.corporations.get_mut(&corp_id) {
        corp.credit_division(1, amount);
    }
}

fn beneficiary_corp_id(snap: &WorldStateSnapshot, entity_id: i64) -> Option<i64> {
    if snap.corporations.contains_key(&entity_id) {
        Some(entity_id)
    } else {
        snap.alliances
            .get(&entity_id)
            .map(|a| a.executor_corp_id)
            .filter(|cid| snap.corporations.contains_key(cid))
    }
}

fn insert_war_record(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    aggressor_corp_id: i64,
    defender_corp_id: i64,
    mutual: bool,
    war_hq_id: Option<i64>,
    now_unix: u64,
) {
    let war = WarRecord {
        war_id,
        aggressor_corp_id,
        defender_corp_id,
        mutual,
        started_unix: now_unix,
        active: true,
    };
    let started_unix = war_started_unix(&war);
    snap.wars.insert(war_id, war);
    snap.war_state.wars.insert(
        war_id,
        PersistedWarMeta {
            war_hq_id,
            ..Default::default()
        },
    );
    let meta = snap.war_lifecycle_meta.entry(war_id).or_default();
    meta.declared_unix = Some(now_unix);
    meta.started_unix = Some(started_unix);
    meta.retracted_unix = None;
    meta.finished_unix = None;
    meta.open_for_allies = Some(false);
    meta.allies.clear();
    snap.refresh_war_kills_for_war(war_id);
}

/// Charges `fee` from `aggressor_corp_id` and records a new non-mutual war across
/// `snap.wars`, `snap.war_state`, and `snap.war_lifecycle_meta`.
pub fn declare_war(
    snap: &mut WorldStateSnapshot,
    aggressor_corp_id: i64,
    defender_corp_id: i64,
    war_hq_id: i64,
    now_unix: u64,
    fee: IskCents,
) -> Result<i64, DomainError> {
    debit_corp(snap, aggressor_corp_id, fee)?;
    snap.next_entity_id += 1;
    let war_id = snap.next_entity_id;
    insert_war_record(
        snap,
        war_id,
        aggressor_corp_id,
        defender_corp_id,
        false,
        Some(war_hq_id),
        now_unix,
    );
    Ok(war_id)
}

/// Accepts a pending mutual war invite `(from_corp, to_corp)` and inserts the mutual war across
/// `snap.wars`, `snap.war_state`, and `snap.war_lifecycle_meta`.
///
/// Soft domain rejections (`RejectedSameAlliance`, `RejectedAlreadyAtWar`) return `Ok(...)` after
/// deleting the stale invite so transactional callers (`try_with_mut_snapshot`) commit the cleanup.
pub fn accept_mutual_war_invite(
    snap: &mut WorldStateSnapshot,
    from_corp: i64,
    to_corp: i64,
    now_unix: u64,
) -> Result<MutualWarAcceptOutcome, DomainError> {
    if !snap.war_state.mutual_invites.contains_key(&(from_corp, to_corp)) {
        return Err(DomainError::not_found(
            "MutualWarInviteNotFound",
            format!("No pending mutual war invite from {from_corp}"),
        ));
    }
    if same_alliance(snap, from_corp, to_corp) {
        snap.war_state.mutual_invites.remove(&(from_corp, to_corp));
        return Ok(MutualWarAcceptOutcome::RejectedSameAlliance);
    }
    if already_at_war(snap, from_corp, to_corp) {
        snap.war_state.mutual_invites.remove(&(from_corp, to_corp));
        return Ok(MutualWarAcceptOutcome::RejectedAlreadyAtWar);
    }
    snap.war_state.mutual_invites.remove(&(from_corp, to_corp));
    snap.war_state.mutual_invites.remove(&(to_corp, from_corp));
    snap.next_entity_id += 1;
    let war_id = snap.next_entity_id;
    insert_war_record(snap, war_id, from_corp, to_corp, true, None, now_unix);
    Ok(MutualWarAcceptOutcome::Started { war_id })
}

/// Marks `war_id` inactive across `snap.wars`, `snap.war_state.wars`, and `snap.war_lifecycle_meta`.
pub fn deactivate_war(snap: &mut WorldStateSnapshot, war_id: i64, finish_unix: u64) {
    if let Some(w) = snap.wars.get_mut(&war_id) {
        w.active = false;
    }
    snap.war_state
        .wars
        .entry(war_id)
        .or_default()
        .finish_at_unix
        .get_or_insert(finish_unix);
    snap.war_lifecycle_meta
        .entry(war_id)
        .or_default()
        .finished_unix
        .get_or_insert(finish_unix);
}

/// Updates `open_for_allies` across `snap.war_state.wars` and `snap.war_lifecycle_meta`, returning
/// the previous `open_for_allies` flag.
pub fn set_open_for_allies(snap: &mut WorldStateSnapshot, war_id: i64, open: bool) -> bool {
    snap.war_lifecycle_meta
        .entry(war_id)
        .or_default()
        .open_for_allies = Some(open);
    let meta = snap.war_state.wars.entry(war_id).or_default();
    std::mem::replace(&mut meta.open_for_allies, open)
}

/// Atomically authorizes defender identity inside the write snapshot and updates `open_for_allies`.
pub fn set_open_for_allies_checked(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    caller_corp: i64,
    open: bool,
) -> Result<bool, DomainError> {
    let Some(w) = snap.wars.get(&war_id) else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {war_id} not found"),
        ));
    };
    if caller_corp != w.defender_corp_id {
        return Err(DomainError::forbidden(
            "NotWarDefender",
            "Only the defender can open a war for allies",
        ));
    }
    Ok(set_open_for_allies(snap, war_id, open))
}

/// Updates `started_unix` (`timeDeclared`) and lifecycle metadata (`declared_unix`, `started_unix`),
/// returning [`DeclareTimeUpdate`] with previous/updated Unix timestamps.
pub fn set_declare_time(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    declared_unix: u64,
) -> Result<DeclareTimeUpdate, DomainError> {
    let Some(w) = snap.wars.get_mut(&war_id) else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {war_id} not found"),
        ));
    };
    let prev_declared_unix = w.started_unix;
    let prev_started_unix = war_started_unix(w);
    w.started_unix = declared_unix;
    let new_started_unix = war_started_unix(w);
    let lm = snap.war_lifecycle_meta.entry(war_id).or_default();
    lm.declared_unix = Some(declared_unix);
    lm.started_unix = Some(new_started_unix);
    snap.refresh_war_kills_for_war(war_id);
    Ok(DeclareTimeUpdate {
        prev_declared_unix,
        prev_started_unix,
        new_started_unix,
    })
}

/// Updates war finish timestamp (`finish_at_unix`, `finished_unix`, and `active`), returning the
/// previous `finish_at_unix`.
pub fn set_finish_time(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    new_finish: Option<u64>,
    now_unix: u64,
) -> Result<Option<u64>, DomainError> {
    let Some(w) = snap.wars.get_mut(&war_id) else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {war_id} not found"),
        ));
    };
    let prev_finish = snap.war_state.wars.get(&war_id).and_then(|m| m.finish_at_unix);
    snap.war_state.wars.entry(war_id).or_default().finish_at_unix = new_finish;
    snap.war_lifecycle_meta.entry(war_id).or_default().finished_unix = new_finish;
    w.active = new_finish.is_none_or(|f| f > now_unix);
    snap.refresh_war_kills_for_war(war_id);
    Ok(prev_finish)
}

/// Retracts a mutual war, scheduling termination after `WAR_TIMER_SECS` in both `war_state.wars`
/// and `war_lifecycle_meta`, returning `finish_at_unix`.
pub fn retract_mutual_war(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    caller_corp: i64,
    now_unix: u64,
) -> Result<u64, DomainError> {
    let Some(w) = snap.wars.get(&war_id).cloned() else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {war_id} not found"),
        ));
    };
    if !w.mutual || !w.active {
        return Err(DomainError::precondition_failed(
            "NotActiveMutualWar",
            format!("War {war_id} is not an active mutual war"),
        ));
    }
    if !corp_represents_war_side(snap, caller_corp, w.aggressor_corp_id)
        && !corp_represents_war_side(snap, caller_corp, w.defender_corp_id)
    {
        return Err(DomainError::forbidden(
            "NotWarParticipant",
            "Only war participants can retract a mutual war",
        ));
    }
    if snap
        .war_state
        .wars
        .get(&war_id)
        .and_then(|m| m.finish_at_unix)
        .is_some()
    {
        return Err(DomainError::conflict(
            "WarAlreadyEnding",
            format!("War {war_id} is already ending"),
        ));
    }
    let finish = now_unix + WAR_TIMER_SECS;
    snap.war_state.wars.entry(war_id).or_default().finish_at_unix = Some(finish);
    let lm = snap.war_lifecycle_meta.entry(war_id).or_default();
    lm.retracted_unix = Some(now_unix);
    lm.finished_unix = Some(finish);
    snap.refresh_war_kills_for_war(war_id);
    Ok(finish)
}

fn has_unexpired_accepted_ally(
    snap: &WorldStateSnapshot,
    war_id: i64,
    ally_id: i64,
    now_unix: u64,
    skip_neg_id: Option<i64>,
) -> bool {
    snap.war_state.negotiations.iter().any(|other| {
        Some(other.id) != skip_neg_id
            && other.war_id == war_id
            && other.kind == PersistedNegKind::Ally
            && other.from_corp == ally_id
            && other.status == PersistedNegStatus::Accepted
            && other.expires_unix.is_none_or(|exp| exp > now_unix)
    })
}

/// Inserts a new [`PersistedNegStatus::Offered`] surrender or ally negotiation inside the write
/// transaction, validating war state, caller participation/eligibility, ally uniqueness, and
/// cancelling superseded pending surrender offers atomically.
pub fn create_negotiation(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    kind: PersistedNegKind,
    from_corp: i64,
    isk: IskCents,
    message: String,
    now_unix: u64,
) -> Result<i64, DomainError> {
    let Some(w) = snap.wars.get(&war_id).cloned() else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {war_id} not found"),
        ));
    };
    if !w.active {
        return Err(DomainError::precondition_failed(
            "WarNotActive",
            format!("War {war_id} has ended"),
        ));
    }
    let war_meta = snap.war_state.wars.get(&war_id).cloned().unwrap_or_default();
    if kind == PersistedNegKind::Ally {
        if from_corp == w.aggressor_corp_id
            || from_corp == w.defender_corp_id
            || same_alliance(snap, from_corp, w.aggressor_corp_id)
            || same_alliance(snap, from_corp, w.defender_corp_id)
        {
            return Err(DomainError::forbidden(
                "CannotAllyOwnWar",
                "War participants cannot offer themselves as allies",
            ));
        }
        if !war_meta.open_for_allies {
            return Err(DomainError::precondition_failed(
                "WarNotOpenForAllies",
                "The defender has not opened this war for allies",
            ));
        }
        if is_npc_corp_id_range(from_corp)
            || (!snap.corporations.contains_key(&from_corp)
                && !snap.alliances.contains_key(&from_corp))
        {
            return Err(DomainError::forbidden(
                "NpcCorporationCannotAlly",
                "Only player corporations can ally in wars",
            ));
        }
        let has_offered = snap.war_state.negotiations.iter().any(|neg| {
            neg.war_id == war_id
                && neg.kind == PersistedNegKind::Ally
                && neg.from_corp == from_corp
                && neg.status == PersistedNegStatus::Offered
        });
        if has_offered || has_unexpired_accepted_ally(snap, war_id, from_corp, now_unix, None) {
            return Err(DomainError::conflict(
                "AllyOfferAlreadyExists",
                "Your corporation already has an active or pending ally offer for this war",
            ));
        }
    } else {
        if !corp_represents_war_side(snap, from_corp, w.aggressor_corp_id)
            && !corp_represents_war_side(snap, from_corp, w.defender_corp_id)
        {
            return Err(DomainError::forbidden(
                "NotWarParticipant",
                "Only war participants can negotiate surrender",
            ));
        }
        if war_meta.finish_at_unix.is_some() {
            return Err(DomainError::conflict(
                "WarAlreadyEnding",
                format!("War {war_id} surrender has already been accepted"),
            ));
        }
        for neg in &mut snap.war_state.negotiations {
            if neg.war_id == war_id
                && neg.kind == PersistedNegKind::Surrender
                && neg.status == PersistedNegStatus::Offered
            {
                neg.status = PersistedNegStatus::Cancelled;
            }
        }
    }
    let st = &mut snap.war_state;
    st.next_negotiation_id += 1;
    let id = st.next_negotiation_id;
    st.negotiations.push(PersistedWarNegotiation {
        id,
        war_id,
        kind,
        from_corp,
        isk,
        message,
        status: PersistedNegStatus::Offered,
        effective_unix: None,
        expires_unix: None,
    });
    Ok(id)
}

fn find_offered_negotiation(
    snap: &WorldStateSnapshot,
    neg_id: i64,
    expected_kind: PersistedNegKind,
) -> Result<PersistedWarNegotiation, DomainError> {
    let Some(neg) = snap
        .war_state
        .negotiations
        .iter()
        .find(|n| n.id == neg_id && n.status == PersistedNegStatus::Offered)
    else {
        return Err(DomainError::not_found(
            "NegotiationNotFound",
            format!("No open negotiation {neg_id}"),
        ));
    };
    if neg.kind != expected_kind {
        return Err(DomainError::not_found(
            "NegotiationNotFound",
            format!("Negotiation {neg_id} is not of the requested kind"),
        ));
    }
    Ok(neg.clone())
}

/// Resolves a pending surrender negotiation (`AcceptSurrender` / `DeclineSurrender`), addressing
/// the negotiation by `neg_id` inside the write transaction and updating war finish timestamps,
/// peace treaty state, `war_lifecycle_meta`, and `war_kills_index` together.
pub fn resolve_surrender_negotiation(
    snap: &mut WorldStateSnapshot,
    neg_id: i64,
    caller_corp: i64,
    accepting: bool,
    now_unix: u64,
) -> Result<SurrenderNegotiationOutcome, DomainError> {
    let neg = find_offered_negotiation(snap, neg_id, PersistedNegKind::Surrender)?;
    let Some(w) = snap.wars.get(&neg.war_id).cloned() else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {} not found", neg.war_id),
        ));
    };
    let caller_is_agg = corp_represents_war_side(snap, caller_corp, w.aggressor_corp_id);
    let caller_is_def = corp_represents_war_side(snap, caller_corp, w.defender_corp_id);
    let from_is_agg = corp_represents_war_side(snap, neg.from_corp, w.aggressor_corp_id);
    let from_is_def = corp_represents_war_side(snap, neg.from_corp, w.defender_corp_id);
    if caller_corp == neg.from_corp
        || !((caller_is_agg && from_is_def) || (caller_is_def && from_is_agg))
    {
        return Err(DomainError::forbidden(
            "NotNegotiationCounterparty",
            "Your corporation cannot act on this negotiation",
        ));
    }
    if !accepting {
        if let Some(target) = snap
            .war_state
            .negotiations
            .iter_mut()
            .find(|n| n.id == neg_id)
        {
            target.status = PersistedNegStatus::Declined;
        }
        return Ok(SurrenderNegotiationOutcome {
            war_id: neg.war_id,
            timing: None,
        });
    }
    if !w.active {
        return Err(DomainError::precondition_failed(
            "WarNotActive",
            format!("War {} has ended", neg.war_id),
        ));
    }
    if snap
        .war_state
        .wars
        .get(&neg.war_id)
        .and_then(|wm| wm.finish_at_unix)
        .is_some()
    {
        return Err(DomainError::conflict(
            "WarAlreadyEnding",
            format!("War {} surrender has already been accepted", neg.war_id),
        ));
    }
    debit_corp(snap, neg.from_corp, neg.isk)?;
    credit_corp(snap, caller_corp, neg.isk);

    let effective = now_unix + WAR_TIMER_SECS;
    let expiry = effective + PEACE_TREATY_SECS;
    let st = &mut snap.war_state;
    if let Some(target) = st.negotiations.iter_mut().find(|n| n.id == neg_id) {
        target.status = PersistedNegStatus::Accepted;
        target.effective_unix = Some(effective);
    }
    st.wars.entry(neg.war_id).or_default().finish_at_unix = Some(effective);
    for other in &mut st.negotiations {
        if other.id != neg_id
            && other.war_id == neg.war_id
            && other.kind == PersistedNegKind::Surrender
            && other.status == PersistedNegStatus::Offered
        {
            other.status = PersistedNegStatus::Cancelled;
        }
    }
    st.peace_treaties.push(PersistedPeaceTreaty {
        war_id: neg.war_id,
        corp_a: w.aggressor_corp_id,
        corp_b: w.defender_corp_id,
        expiry_unix: expiry,
    });
    snap.war_lifecycle_meta
        .entry(neg.war_id)
        .or_default()
        .finished_unix = Some(effective);
    snap.refresh_war_kills_for_war(neg.war_id);
    Ok(SurrenderNegotiationOutcome {
        war_id: neg.war_id,
        timing: Some((effective, expiry)),
    })
}

fn ensure_lifecycle_ally(snap: &mut WorldStateSnapshot, war_id: i64, ally_rec: WarAllyRecord) {
    let lm = snap.war_lifecycle_meta.entry(war_id).or_default();
    if !lm.allies.iter().any(|a| a == &ally_rec) {
        lm.allies.push(ally_rec);
    }
}

/// Resolves an `Offered` ally negotiation (`AcceptAllyNegotiation`, `DeclineAllyOffer`, or
/// `RetractWarAllyOffer`), addressing negotiations by `neg_id` inside the write transaction and
/// syncing `negotiations` (including `expires_unix`), `war_lifecycle_meta`, and `war_kills_index`.
pub fn resolve_ally_negotiation(
    snap: &mut WorldStateSnapshot,
    neg_id: i64,
    caller_corp: i64,
    action: AllyNegotiationAction,
    now_unix: u64,
) -> Result<AllyNegotiationOutcome, DomainError> {
    let neg = find_offered_negotiation(snap, neg_id, PersistedNegKind::Ally)?;
    let Some((w_active, defender_corp_id)) =
        snap.wars.get(&neg.war_id).map(|w| (w.active, w.defender_corp_id))
    else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {} not found", neg.war_id),
        ));
    };
    let allowed = match action {
        AllyNegotiationAction::Retract => corp_represents_war_side(snap, caller_corp, neg.from_corp),
        _ => corp_represents_war_side(snap, caller_corp, defender_corp_id),
    };
    if !allowed {
        return Err(DomainError::forbidden(
            "NotNegotiationCounterparty",
            "Your corporation cannot act on this negotiation",
        ));
    }
    if action != AllyNegotiationAction::Accept {
        if let Some(target) = snap
            .war_state
            .negotiations
            .iter_mut()
            .find(|n| n.id == neg_id)
        {
            target.status = action.status();
        }
        return Ok(AllyNegotiationOutcome {
            war_id: neg.war_id,
            ally_id: neg.from_corp,
            effective_unix: None,
        });
    }
    if !w_active {
        return Err(DomainError::precondition_failed(
            "WarNotActive",
            format!("War {} has ended", neg.war_id),
        ));
    }
    if has_unexpired_accepted_ally(snap, neg.war_id, neg.from_corp, now_unix, Some(neg_id)) {
        return Err(DomainError::conflict(
            "AlreadyWarAlly",
            format!(
                "Corporation {} is already an ally in war {}",
                neg.from_corp, neg.war_id
            ),
        ));
    }
    let recipient_corp = beneficiary_corp_id(snap, neg.from_corp);
    if neg.isk > IskCents::ZERO && recipient_corp.is_none() {
        return Err(DomainError::not_found(
            "CorporationNotFound",
            format!("Ally beneficiary {} not found", neg.from_corp),
        ));
    }
    debit_corp(snap, caller_corp, neg.isk)?;
    if let Some(target_corp) = recipient_corp {
        credit_corp(snap, target_corp, neg.isk);
    }

    let effective = now_unix + WAR_TIMER_SECS;
    let st = &mut snap.war_state;
    if let Some(target) = st.negotiations.iter_mut().find(|n| n.id == neg_id) {
        target.status = PersistedNegStatus::Accepted;
        target.effective_unix = Some(effective);
        target.expires_unix = None;
    }
    for other in &mut st.negotiations {
        if other.id != neg_id
            && other.war_id == neg.war_id
            && other.kind == PersistedNegKind::Ally
            && other.from_corp == neg.from_corp
        {
            if other.status == PersistedNegStatus::Offered {
                other.status = PersistedNegStatus::Cancelled;
            } else if other.status == PersistedNegStatus::Accepted {
                other.status = PersistedNegStatus::Expired;
            }
        }
    }
    let ally_rec = resolve_ally_record(snap, neg.from_corp);
    ensure_lifecycle_ally(snap, neg.war_id, ally_rec);
    snap.refresh_war_kills_for_war(neg.war_id);
    Ok(AllyNegotiationOutcome {
        war_id: neg.war_id,
        ally_id: neg.from_corp,
        effective_unix: Some(effective),
    })
}

/// Applies `warRegistry.GMJoinDefender` across `negotiations`, `war_state.wars`,
/// `war_lifecycle_meta`, and `war_kills_index`. Returns previous `open_for_allies`.
pub fn gm_join_defender(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    ally_id: i64,
    ally_rec: WarAllyRecord,
    effective_unix: u64,
) -> bool {
    if let Some(existing) = snap.war_state.negotiations.iter_mut().find(|n| {
        n.war_id == war_id
            && n.kind == PersistedNegKind::Ally
            && n.from_corp == ally_id
            && n.status == PersistedNegStatus::Accepted
    }) {
        existing.effective_unix = Some(effective_unix);
        existing.expires_unix = None;
    } else {
        snap.war_state.next_negotiation_id += 1;
        let neg_id = snap.war_state.next_negotiation_id;
        snap.war_state.negotiations.push(PersistedWarNegotiation {
            id: neg_id,
            war_id,
            kind: PersistedNegKind::Ally,
            from_corp: ally_id,
            isk: IskCents::ZERO,
            message: "GMJoinDefender".into(),
            status: PersistedNegStatus::Accepted,
            effective_unix: Some(effective_unix),
            expires_unix: None,
        });
    }
    ensure_lifecycle_ally(snap, war_id, ally_rec);
    let prev_open = set_open_for_allies(snap, war_id, true);
    snap.refresh_war_kills_for_war(war_id);
    prev_open
}

/// Applies `warRegistry.GMActivateDefender`, returning `(prev_active, prev_open)`.
pub fn gm_activate_defender(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    ally_target: Option<(i64, WarAllyRecord)>,
    now_unix: u64,
) -> Result<(bool, bool), DomainError> {
    let Some(prev_active) = snap.wars.get(&war_id).map(|w| w.active) else {
        return Err(DomainError::not_found(
            "WarNotFound",
            format!("War {war_id} not found"),
        ));
    };
    if let Some((aid, ally_rec)) = ally_target {
        if let Some(existing) = snap.war_state.negotiations.iter_mut().find(|n| {
            n.war_id == war_id
                && n.kind == PersistedNegKind::Ally
                && n.from_corp == aid
                && matches!(
                    n.status,
                    PersistedNegStatus::Accepted | PersistedNegStatus::Offered
                )
        }) {
            existing.status = PersistedNegStatus::Accepted;
            existing.effective_unix = Some(now_unix);
            if existing.expires_unix.is_some_and(|exp| exp <= now_unix) {
                existing.expires_unix = None;
            }
        } else {
            snap.war_state.next_negotiation_id += 1;
            let neg_id = snap.war_state.next_negotiation_id;
            snap.war_state.negotiations.push(PersistedWarNegotiation {
                id: neg_id,
                war_id,
                kind: PersistedNegKind::Ally,
                from_corp: aid,
                isk: IskCents::ZERO,
                message: "GMActivateDefender".into(),
                status: PersistedNegStatus::Accepted,
                effective_unix: Some(now_unix),
                expires_unix: None,
            });
        }
        ensure_lifecycle_ally(snap, war_id, ally_rec);
    } else {
        let mut reactivated_allies = Vec::new();
        for neg in &mut snap.war_state.negotiations {
            if neg.war_id == war_id
                && neg.kind == PersistedNegKind::Ally
                && neg.status == PersistedNegStatus::Accepted
            {
                if neg.effective_unix.is_none_or(|e| e > now_unix) {
                    neg.effective_unix = Some(now_unix);
                }
                if neg.expires_unix.is_some_and(|exp| exp <= now_unix) {
                    neg.expires_unix = None;
                }
                if !reactivated_allies.contains(&neg.from_corp) {
                    reactivated_allies.push(neg.from_corp);
                }
            }
        }
        for aid in reactivated_allies {
            let rec = resolve_ally_record(snap, aid);
            ensure_lifecycle_ally(snap, war_id, rec);
        }
    }
    if let Some(w_mut) = snap.wars.get_mut(&war_id) {
        w_mut.active = true;
    }
    let meta = snap.war_state.wars.entry(war_id).or_default();
    let prev_open = meta.open_for_allies;
    meta.open_for_allies = true;
    let clear_expired = meta.finish_at_unix.is_some_and(|f| f <= now_unix);
    if clear_expired {
        meta.finish_at_unix = None;
    }
    let lm = snap.war_lifecycle_meta.entry(war_id).or_default();
    lm.open_for_allies = Some(true);
    if clear_expired {
        lm.finished_unix = None;
    }
    snap.refresh_war_kills_for_war(war_id);
    Ok((prev_active, prev_open))
}

/// Applies `warRegistry.GMDeactivateDefender` across `negotiations`, `war_state.wars`,
/// `war_lifecycle_meta`, and `war_kills_index`. Returns `Ok(Some(prev_open))` when deactivating
/// all allies, or `Ok(None)` when deactivating a single `ally_id`.
pub fn gm_deactivate_defender(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    ally_id: Option<i64>,
) -> Result<Option<bool>, DomainError> {
    if let Some(aid) = ally_id {
        let has_neg = snap.war_state.negotiations.iter().any(|n| {
            n.war_id == war_id
                && n.kind == PersistedNegKind::Ally
                && n.from_corp == aid
                && matches!(
                    n.status,
                    PersistedNegStatus::Accepted | PersistedNegStatus::Offered
                )
        });
        let has_lm = snap.war_lifecycle_meta.get(&war_id).is_some_and(|lm| {
            lm.allies
                .iter()
                .any(|a| a.corporation_id == Some(aid) || a.alliance_id == Some(aid))
        });
        if !has_neg && !has_lm {
            return Err(DomainError::not_found(
                "AllyNotFound",
                format!("Defender ally {aid} is not active in war {war_id}"),
            ));
        }
        for neg in &mut snap.war_state.negotiations {
            if neg.war_id == war_id
                && neg.kind == PersistedNegKind::Ally
                && neg.from_corp == aid
                && matches!(
                    neg.status,
                    PersistedNegStatus::Accepted | PersistedNegStatus::Offered
                )
            {
                neg.status = PersistedNegStatus::GmDeactivated;
                neg.expires_unix = None;
            }
        }
        if let Some(lm) = snap.war_lifecycle_meta.get_mut(&war_id) {
            lm.allies
                .retain(|a| a.corporation_id != Some(aid) && a.alliance_id != Some(aid));
        }
        snap.refresh_war_kills_for_war(war_id);
        Ok(None)
    } else {
        for neg in &mut snap.war_state.negotiations {
            if neg.war_id == war_id
                && neg.kind == PersistedNegKind::Ally
                && matches!(
                    neg.status,
                    PersistedNegStatus::Accepted | PersistedNegStatus::Offered
                )
            {
                neg.status = PersistedNegStatus::GmDeactivated;
                neg.expires_unix = None;
            }
        }
        if let Some(lm) = snap.war_lifecycle_meta.get_mut(&war_id) {
            lm.allies.clear();
        }
        let prev_open = set_open_for_allies(snap, war_id, false);
        snap.refresh_war_kills_for_war(war_id);
        Ok(Some(prev_open))
    }
}

/// Sets the absolute expiry timestamp (`expires_unix`) on the accepted ally negotiation for
/// `(war_id, ally_id)`.
pub fn gm_extend_ally_contract(
    snap: &mut WorldStateSnapshot,
    war_id: i64,
    ally_id: i64,
    expires_unix: u64,
    now_unix: u64,
) -> Result<u64, DomainError> {
    if expires_unix == 0 {
        return Err(DomainError::invalid_input(
            "InvalidArgument",
            "GMExtendAllyContract requires a positive FILETIME expiry timestamp",
        ));
    }
    let Some(neg) = snap.war_state.negotiations.iter_mut().rev().find(|n| {
        n.war_id == war_id
            && n.kind == PersistedNegKind::Ally
            && n.from_corp == ally_id
            && n.status == PersistedNegStatus::Accepted
    }) else {
        return Err(DomainError::not_found(
            "AllyNotFound",
            format!("Accepted ally {ally_id} not found in war {war_id}"),
        ));
    };
    neg.expires_unix = Some(expires_unix);
    if expires_unix <= now_unix {
        if let Some(lm) = snap.war_lifecycle_meta.get_mut(&war_id) {
            lm.allies.retain(|a| !ally_record_matches_id(a, ally_id));
        }
    } else {
        let rec = resolve_ally_record(snap, ally_id);
        ensure_lifecycle_ally(snap, war_id, rec);
    }
    snap.refresh_war_kills_for_war(war_id);
    Ok(expires_unix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eve_db::snapshot_ext::WarAllyRecord;

    #[test]
    fn unix_to_filetime_matches_windows_epoch_ticks() {
        assert_eq!(unix_to_wall_filetime(0), WallFileTime::UNIX_EPOCH);
        assert_eq!(unix_to_filetime(0), 116_444_736_000_000_000);
        assert_eq!(
            unix_to_filetime(1_760_000_000),
            (1_760_000_000_i64 + 11_644_473_600) * 10_000_000
        );
        assert_eq!(opt_unix_to_wall_filetime(None), None);
        assert_eq!(opt_unix_to_filetime(None), None);
        assert_eq!(
            opt_unix_to_filetime(Some(1_760_000_000)),
            Some((1_760_000_000_i64 + 11_644_473_600) * 10_000_000)
        );
    }

    #[test]
    fn active_war_between_and_killmail_auth_honor_ally_expiry_and_store_sync() {
        let mut snap = WorldStateSnapshot::default();
        let agg = 98_110_001_i64;
        let def = 98_110_002_i64;
        let ally = 98_110_003_i64;
        let mut corp = eve_db::CorporationRecord::default();
        corp.ensure_wallet_divisions();
        for cid in [agg, def, ally] {
            let mut c = corp.clone();
            c.corporation_id = cid;
            c.credit_division(1, IskCents::from_isk(500_000_000));
            snap.corporations.insert(cid, c);
        }

        let t0 = 1_760_000_000_u64;
        let war_id = declare_war(
            &mut snap,
            agg,
            def,
            880_001,
            t0,
            IskCents::from_isk(WAR_DECLARATION_FEE_ISK),
        )
        .expect("declare_war");
        assert!(snap.wars.contains_key(&war_id));
        assert_eq!(snap.war_state.wars[&war_id].war_hq_id, Some(880_001));
        assert_eq!(snap.war_lifecycle_meta[&war_id].declared_unix, Some(t0));
        assert_eq!(
            snap.war_lifecycle_meta[&war_id].started_unix,
            Some(t0 + WAR_TIMER_SECS)
        );

        let prev_open = set_open_for_allies(&mut snap, war_id, true);
        assert!(!prev_open);
        assert_eq!(snap.war_lifecycle_meta[&war_id].open_for_allies, Some(true));

        let eff = t0 + WAR_TIMER_SECS;
        let exp = eff + 3_600;
        let _prev = gm_join_defender(
            &mut snap,
            war_id,
            ally,
            WarAllyRecord {
                corporation_id: Some(ally),
                alliance_id: None,
            },
            eff,
        );
        gm_extend_ally_contract(&mut snap, war_id, ally, exp, eff).expect("extend ally");

        // Before 24h spool-up: declared war active for already_at_war, not yet combat active.
        assert!(already_at_war(&snap, agg, def));
        assert!(!active_war_between(&snap, agg, def, eff - 1));
        assert!(active_war_between(&snap, agg, def, eff));

        // Ally active in [eff, exp), excluded before eff and at/after exp across all predicates.
        assert!(!active_war_between(&snap, agg, ally, eff - 1));
        assert!(active_war_between(&snap, agg, ally, eff));
        assert!(active_war_between(&snap, ally, agg, exp - 1));
        assert!(!active_war_between(&snap, agg, ally, exp));
        assert!(!active_war_between(&snap, ally, agg, exp + 60));

        assert!(is_war_interference(&snap, ally, None, agg, None, exp - 1));
        assert!(!is_war_interference(&snap, ally, None, def, None, exp - 1));
        assert!(is_war_interference(&snap, ally, None, def, None, exp));
        assert!(is_war_participant(&snap, war_id, ally, None, exp - 1));
        assert!(!is_war_participant(&snap, war_id, ally, None, exp));
        assert!(active_war_ally_records(&snap, war_id, eff - 1).is_empty());
        assert_eq!(active_war_ally_records(&snap, war_id, exp - 1).len(), 1);
        assert!(active_war_ally_records(&snap, war_id, exp).is_empty());
        assert!(has_expired_lifecycle_allies(&snap, exp));
        prune_expired_lifecycle_allies(&mut snap, exp);
        assert!(snap.war_lifecycle_meta[&war_id].allies.is_empty());

        assert!(is_war_killmail_authorized(
            &snap,
            ally,
            None,
            agg,
            None,
            &[(ally, None)],
            exp - 1
        ));
        assert!(!is_war_killmail_authorized(
            &snap,
            ally,
            None,
            agg,
            None,
            &[(ally, None)],
            exp
        ));

        // Stamped solo-corp kills before joining an alliance must never authorize war allies
        // under `allow_alliance_fallback = false`, while stamped alliance kills remain readable
        // by allies even after the alliance disbands.
        let agg_all = 99_120_001_i64;
        let exec_corp = 98_120_010_i64;
        let solo_corp = 98_120_011_i64;
        let war_all_id = 55_100_i64;
        for cid in [exec_corp, solo_corp] {
            let mut c = eve_db::CorporationRecord::default();
            c.corporation_id = cid;
            snap.corporations.insert(cid, c);
        }
        snap.alliances.insert(
            agg_all,
            eve_db::AllianceRecord {
                alliance_id: agg_all,
                executor_corp_id: exec_corp,
                member_corp_ids: [exec_corp, solo_corp].into_iter().collect(),
                ..Default::default()
            },
        );
        snap.set_corporation_alliance(exec_corp, Some(agg_all));
        snap.set_corporation_alliance(solo_corp, Some(agg_all));
        snap.wars.insert(
            war_all_id,
            WarRecord {
                war_id: war_all_id,
                aggressor_corp_id: agg_all,
                defender_corp_id: def,
                started_unix: t0,
                mutual: false,
                active: true,
            },
        );
        snap.war_state.negotiations.push(PersistedWarNegotiation {
            id: 9_101,
            war_id: war_all_id,
            kind: PersistedNegKind::Ally,
            from_corp: ally,
            isk: IskCents(0),
            message: String::new(),
            status: PersistedNegStatus::Accepted,
            effective_unix: Some(eff),
            expires_unix: None,
        });
        // Solo corp had `attacker_alliance = None` at kill time (`allow_alliance_fallback = false`):
        // neither defender ally nor alliance mate `exec_corp` gets war ACL after `solo_corp` joins.
        assert!(!is_war_killmail_authorized_with_fallback(
            &snap,
            ally,
            None,
            def,
            None,
            &[(solo_corp, None)],
            eff + 10,
            false,
        ));
        assert!(!is_war_killmail_authorized_with_fallback(
            &snap,
            exec_corp,
            Some(agg_all),
            def,
            None,
            &[(solo_corp, None)],
            eff + 10,
            false,
        ));
        // Unstamped fallback (`true`) grants war ACL after join.
        assert!(is_war_killmail_authorized_with_fallback(
            &snap,
            ally,
            None,
            def,
            None,
            &[(solo_corp, None)],
            eff + 10,
            true,
        ));
        // Stamped alliance kill (`Some(agg_all)`) stays authorized for `ally` after `agg_all` disbands.
        snap.set_corporation_alliance(exec_corp, None);
        snap.set_corporation_alliance(solo_corp, None);
        snap.alliances.remove(&agg_all);
        assert!(is_war_killmail_authorized_with_fallback(
            &snap,
            ally,
            None,
            def,
            None,
            &[(exec_corp, Some(agg_all))],
            eff + 10,
            false,
        ));

        // Deactivation keeps wars, war_state, and war_lifecycle_meta synchronized.
        deactivate_war(&mut snap, war_id, exp + 100);
        assert!(!snap.wars[&war_id].active);
        assert_eq!(snap.war_state.wars[&war_id].finish_at_unix, Some(exp + 100));
        assert_eq!(
            snap.war_lifecycle_meta[&war_id].finished_unix,
            Some(exp + 100)
        );
        assert!(!active_war_between(&snap, agg, def, exp + 100));
    }

    #[test]
    fn mutual_invite_and_gm_deactivate_keep_all_war_stores_synchronized() {
        let mut snap = WorldStateSnapshot::default();
        let agg = 98_120_001_i64;
        let def = 98_120_002_i64;
        let ally = 98_120_003_i64;
        for cid in [agg, def, ally] {
            let mut c = eve_db::CorporationRecord::default();
            c.corporation_id = cid;
            snap.corporations.insert(cid, c);
        }
        let t0 = 1_800_000_000_u64;
        snap.war_state.mutual_invites.insert((agg, def), t0);
        let MutualWarAcceptOutcome::Started { war_id: mwar_id } =
            accept_mutual_war_invite(&mut snap, agg, def, t0).expect("mutual accept")
        else {
            panic!("expected MutualWarAcceptOutcome::Started");
        };
        assert!(snap.wars[&mwar_id].mutual);
        assert_eq!(war_started_unix(&snap.wars[&mwar_id]), t0);
        assert_eq!(snap.war_lifecycle_meta[&mwar_id].declared_unix, Some(t0));
        assert_eq!(snap.war_lifecycle_meta[&mwar_id].started_unix, Some(t0));
        assert!(active_war_between(&snap, agg, def, t0));

        // set_declare_time keeps mutual started_unix equal to declared_unix (vs +24h for non-mutual).
        let upd = set_declare_time(&mut snap, mwar_id, t0 - 100).expect("set_declare_time mutual");
        assert_eq!(
            upd,
            DeclareTimeUpdate {
                prev_declared_unix: t0,
                prev_started_unix: t0,
                new_started_unix: t0 - 100,
            }
        );
        assert_eq!(
            snap.war_lifecycle_meta[&mwar_id].started_unix,
            Some(t0 - 100)
        );
        // Future mutual start timestamp via set_declare_time aligns combat activity with war_started_unix.
        let upd_future = set_declare_time(&mut snap, mwar_id, t0 + 600).expect("set_declare_time future");
        assert_eq!(upd_future.new_started_unix, t0 + 600);
        assert!(!active_war_between(&snap, agg, def, t0 + 599));
        assert!(active_war_between(&snap, agg, def, t0 + 600));
        set_declare_time(&mut snap, mwar_id, t0).expect("restore declared");

        // Stale mutual invite returns Ok(RejectedAlreadyAtWar) and drops the invite cleanly.
        snap.war_state.mutual_invites.insert((agg, def), t0 + 1);
        assert_eq!(
            accept_mutual_war_invite(&mut snap, agg, def, t0 + 1).expect("already at war outcome"),
            MutualWarAcceptOutcome::RejectedAlreadyAtWar
        );
        assert!(!snap.war_state.mutual_invites.contains_key(&(agg, def)));

        // Negotiation lookup validates id and kind cleanly inside domain::wars.
        let surr_neg = create_negotiation(
            &mut snap,
            mwar_id,
            PersistedNegKind::Surrender,
            def,
            IskCents::ZERO,
            "surr".into(),
            t0,
        )
        .expect("create surrender neg");
        assert_eq!(
            resolve_ally_negotiation(
                &mut snap,
                surr_neg,
                agg,
                AllyNegotiationAction::Accept,
                t0
            )
            .unwrap_err()
            .code,
            "NegotiationNotFound"
        );
        snap.war_state
            .negotiations
            .retain(|n| n.id != surr_neg);

        gm_join_defender(
            &mut snap,
            mwar_id,
            ally,
            WarAllyRecord {
                corporation_id: Some(ally),
                alliance_id: None,
            },
            t0,
        );
        assert_eq!(snap.war_lifecycle_meta[&mwar_id].allies.len(), 1);
        assert!(is_war_participant(&snap, mwar_id, ally, None, t0));

        gm_deactivate_defender(&mut snap, mwar_id, Some(ally)).expect("deactivate ally");
        assert!(snap.war_lifecycle_meta[&mwar_id].allies.is_empty());
        let ally_neg = snap
            .war_state
            .negotiations
            .iter()
            .rfind(|n| {
                n.war_id == mwar_id && n.kind == PersistedNegKind::Ally && n.from_corp == ally
            })
            .expect("gm_join_defender negotiation");
        assert_eq!(ally_neg.status, PersistedNegStatus::GmDeactivated);
        assert_eq!(ally_neg.expires_unix, None);
        assert!(!is_war_participant(&snap, mwar_id, ally, None, t0));

        let retract_finish = retract_mutual_war(&mut snap, mwar_id, agg, t0).expect("retract mutual war");
        assert_eq!(retract_finish, t0 + WAR_TIMER_SECS);
        assert_eq!(
            retract_mutual_war(&mut snap, mwar_id, agg, t0 + 10)
                .unwrap_err()
                .code,
            "WarAlreadyEnding"
        );
        assert_eq!(snap.war_lifecycle_meta[&mwar_id].retracted_unix, Some(t0));
        assert_eq!(
            snap.war_lifecycle_meta[&mwar_id].finished_unix,
            Some(retract_finish)
        );
        assert_eq!(
            snap.war_state.wars[&mwar_id].finish_at_unix,
            Some(retract_finish)
        );
        assert!(active_war_between(&snap, agg, def, retract_finish - 1));
        assert!(!active_war_between(&snap, agg, def, retract_finish));
    }

    #[test]
    fn resolve_killmail_war_id_handles_alliance_wars_and_ally_windows() {
        let mut snap = WorldStateSnapshot::default();
        let agg_ally = 99_200_001_i64;
        let def_ally = 99_200_002_i64;
        let agg_corp = 98_200_001_i64;
        let def_corp = 98_200_002_i64;
        let ally_alliance = 99_200_003_i64;
        let ally_member_corp = 98_200_003_i64;
        let ghost_alliance = 99_200_099_i64;
        let ghost_corp = 98_200_099_i64;

        for (cid, aid) in [
            (agg_corp, agg_ally),
            (def_corp, def_ally),
            (ally_member_corp, ally_alliance),
        ] {
            let mut c = eve_db::CorporationRecord::default();
            c.corporation_id = cid;
            snap.corporations.insert(cid, c);
            snap.alliances.insert(
                aid,
                eve_db::AllianceRecord {
                    alliance_id: aid,
                    executor_corp_id: cid,
                    member_corp_ids: [cid].into_iter().collect(),
                    ..Default::default()
                },
            );
            snap.set_corporation_alliance(cid, Some(aid));
        }
        // A corporation pointing at an unregistered alliance ID must not manufacture alliance membership.
        let mut ghost_rec = eve_db::CorporationRecord::default();
        ghost_rec.corporation_id = ghost_corp;
        ghost_rec.alliance_id = Some(ghost_alliance);
        snap.corporations.insert(ghost_corp, ghost_rec);
        assert_eq!(eve_db::snapshot_ext::resolve_entity_alliance_id(&snap, ghost_corp), None);
        assert_eq!(
            eve_db::snapshot_ext::resolve_entity_alliance_id(&snap, ghost_alliance),
            None
        );

        let war_id = 707_i64;
        let t0 = 1_760_000_000_u64;
        insert_war_record(&mut snap, war_id, agg_ally, def_ally, false, Some(880_007), t0);
        let eff = t0 + WAR_TIMER_SECS;
        let exp = eff + 1_800;
        gm_join_defender(
            &mut snap,
            war_id,
            ally_alliance,
            WarAllyRecord {
                corporation_id: None,
                alliance_id: Some(ally_alliance),
            },
            eff,
        );
        gm_extend_ally_contract(&mut snap, war_id, ally_alliance, exp, eff).expect("extend ally");

        // Unknown kill timestamp (0) never attributes to a war, even if sides match.
        assert_eq!(
            resolve_killmail_war_id(&snap, def_corp, None, &[(agg_corp, None)], 0),
            None
        );
        // Non-mutual war does not attribute kills during the 24h declaration warmup.
        assert_eq!(
            resolve_killmail_war_id(&snap, def_corp, None, &[(agg_corp, None)], eff - 1),
            None
        );
        // Aggressor alliance vs defender alliance (even without explicit hints on killmail).
        assert_eq!(
            resolve_killmail_war_id(&snap, def_corp, None, &[(agg_corp, None)], eff),
            Some(war_id)
        );
        // Ghost war on an unregistered alliance ID must not match ghost_corp via stale corp.alliance_id.
        insert_war_record(&mut snap, 706, agg_ally, ghost_alliance, false, Some(880_006), t0);
        assert_eq!(
            resolve_killmail_war_id(&snap, ghost_corp, None, &[(agg_corp, None)], eff),
            None
        );
        // Active defender alliance ally in [eff, exp) -> matched; before eff or >= exp -> None.
        assert_eq!(
            resolve_killmail_war_id(
                &snap,
                ally_member_corp,
                Some(ally_alliance),
                &[(agg_corp, Some(agg_ally))],
                eff - 1,
            ),
            None
        );
        assert_eq!(
            resolve_killmail_war_id(
                &snap,
                ally_member_corp,
                Some(ally_alliance),
                &[(agg_corp, Some(agg_ally))],
                exp - 1,
            ),
            Some(war_id)
        );
        assert_eq!(
            resolve_killmail_war_id(
                &snap,
                ally_member_corp,
                Some(ally_alliance),
                &[(agg_corp, Some(agg_ally))],
                exp,
            ),
            None
        );
    }

    #[test]
    fn domain_negotiation_authz_alliance_ally_and_gm_reactivate_repopulate_meta() {
        let mut snap = WorldStateSnapshot::default();
        let agg = 98_210_001_i64;
        let def = 98_210_002_i64;
        let outsider = 98_210_003_i64;
        let ally_alliance = 99_210_004_i64;
        let ally_corp = 98_210_004_i64;
        for cid in [agg, def, outsider, ally_corp] {
            let mut c = eve_db::CorporationRecord::default();
            c.corporation_id = cid;
            snap.corporations.insert(cid, c);
        }
        snap.alliances.insert(
            ally_alliance,
            eve_db::AllianceRecord {
                alliance_id: ally_alliance,
                executor_corp_id: ally_corp,
                member_corp_ids: [ally_corp].into_iter().collect(),
                ..Default::default()
            },
        );
        snap.set_corporation_alliance(ally_corp, Some(ally_alliance));
        let t0 = 1_760_000_000_u64;
        let war_id = 708_i64;
        insert_war_record(&mut snap, war_id, agg, def, false, Some(880_008), t0);
        assert_eq!(war_started_unix(&snap.wars[&war_id]), t0 + WAR_TIMER_SECS);

        // Surrender and ally negotiation resolvers enforce counterparty checks inside the lock.
        let surr_id = create_negotiation(
            &mut snap,
            war_id,
            PersistedNegKind::Surrender,
            def,
            IskCents::ZERO,
            "peace".into(),
            t0,
        )
        .expect("create surrender");
        assert_eq!(
            resolve_surrender_negotiation(&mut snap, surr_id, outsider, true, t0)
                .unwrap_err()
                .code,
            "NotNegotiationCounterparty"
        );
        assert_eq!(
            resolve_surrender_negotiation(&mut snap, surr_id, def, true, t0)
                .unwrap_err()
                .code,
            "NotNegotiationCounterparty"
        );

        // Ally offer requires open_for_allies inside create_negotiation.
        assert_eq!(
            create_negotiation(
                &mut snap,
                war_id,
                PersistedNegKind::Ally,
                ally_alliance,
                IskCents::ZERO,
                "assist".into(),
                t0,
            )
            .unwrap_err()
            .code,
            "WarNotOpenForAllies"
        );
        assert!(!set_open_for_allies_checked(&mut snap, war_id, def, true).expect("open allies"));
        let ally_neg_id = create_negotiation(
            &mut snap,
            war_id,
            PersistedNegKind::Ally,
            ally_alliance,
            IskCents::ZERO,
            "assist".into(),
            t0,
        )
        .expect("create ally neg");
        assert_eq!(
            resolve_ally_negotiation(
                &mut snap,
                ally_neg_id,
                outsider,
                AllyNegotiationAction::Accept,
                t0,
            )
            .unwrap_err()
            .code,
            "NotNegotiationCounterparty"
        );
        resolve_ally_negotiation(
            &mut snap,
            ally_neg_id,
            def,
            AllyNegotiationAction::Accept,
            t0,
        )
        .expect("accept alliance ally");
        let expected_ally_rec = WarAllyRecord {
            corporation_id: None,
            alliance_id: Some(ally_alliance),
        };
        assert_eq!(snap.war_lifecycle_meta[&war_id].allies, vec![expected_ally_rec.clone()]);

        // Simulate expiry + pruning, then gm_activate_defender(..., None) repopulates lifecycle allies.
        let exp = t0 + WAR_TIMER_SECS + 100;
        gm_extend_ally_contract(&mut snap, war_id, ally_alliance, exp, t0).expect("set exp");
        prune_expired_lifecycle_allies(&mut snap, exp);
        assert!(snap.war_lifecycle_meta[&war_id].allies.is_empty());

        gm_activate_defender(&mut snap, war_id, None, exp).expect("reactivate all allies");
        let reactivated_neg = snap
            .war_state
            .negotiations
            .iter()
            .find(|n| n.id == ally_neg_id)
            .expect("reactivated ally neg");
        assert_eq!(reactivated_neg.status, PersistedNegStatus::Accepted);
        assert_eq!(reactivated_neg.expires_unix, None);
        assert_eq!(snap.war_lifecycle_meta[&war_id].allies, vec![expected_ally_rec]);

        // Alliance-defender executor authz and ISK conservation when an alliance offers itself as ally.
        let def_alliance = 99_210_005_i64;
        let def_exec_corp = 98_210_005_i64;
        let ally_exec_corp = 98_210_006_i64;
        let missing_ally = 99_210_999_i64;
        for (cid, aid, isk) in [
            (def_exec_corp, def_alliance, 5_000_000_i64),
            (ally_exec_corp, ally_alliance, 0_i64),
        ] {
            let mut c = eve_db::CorporationRecord::default();
            c.corporation_id = cid;
            c.set_division_balance(1, IskCents::from_isk(isk));
            snap.corporations.insert(cid, c);
            snap.alliances.insert(
                aid,
                eve_db::AllianceRecord {
                    alliance_id: aid,
                    executor_corp_id: cid,
                    member_corp_ids: if aid == ally_alliance {
                        [ally_corp, cid].into_iter().collect()
                    } else {
                        [cid].into_iter().collect()
                    },
                    ..Default::default()
                },
            );
            snap.set_corporation_alliance(cid, Some(aid));
        }
        snap.alliances.insert(
            missing_ally,
            eve_db::AllianceRecord {
                alliance_id: missing_ally,
                executor_corp_id: 98_210_999,
                member_corp_ids: [98_210_999].into_iter().collect(),
                ..Default::default()
            },
        );
        let awar_id = 709_i64;
        insert_war_record(&mut snap, awar_id, agg, def_alliance, false, Some(880_009), t0);
        set_open_for_allies(&mut snap, awar_id, true);
        let missing_isk_neg = create_negotiation(
            &mut snap,
            awar_id,
            PersistedNegKind::Ally,
            missing_ally,
            IskCents::from_isk(1_000_000),
            "missing corp".into(),
            t0,
        )
        .expect("create missing ally offer");
        assert_eq!(
            resolve_ally_negotiation(
                &mut snap,
                missing_isk_neg,
                def_exec_corp,
                AllyNegotiationAction::Accept,
                t0,
            )
            .unwrap_err()
            .code,
            "CorporationNotFound"
        );
        assert_eq!(
            snap.corporations[&def_exec_corp].division_balance(1),
            IskCents::from_isk(5_000_000)
        );
        let exec_ally_neg = create_negotiation(
            &mut snap,
            awar_id,
            PersistedNegKind::Ally,
            ally_alliance,
            IskCents::from_isk(1_500_000),
            "alliance executor".into(),
            t0,
        )
        .expect("create alliance ally offer");
        let outcome = resolve_ally_negotiation(
            &mut snap,
            exec_ally_neg,
            def_exec_corp,
            AllyNegotiationAction::Accept,
            t0,
        )
        .expect("alliance defender executor accepts");
        assert_eq!(outcome.war_id, awar_id);
        assert_eq!(outcome.ally_id, ally_alliance);
        assert_eq!(outcome.effective_unix, Some(t0 + WAR_TIMER_SECS));
        assert_eq!(
            snap.corporations[&def_exec_corp].division_balance(1),
            IskCents::from_isk(3_500_000)
        );
        assert_eq!(
            snap.corporations[&ally_exec_corp].division_balance(1),
            IskCents::from_isk(1_500_000)
        );
    }
}
