//! `character_skill_ops` — Automated server-side obsolete skill migration (`feat:skills.skill-remove-obsolete`).

#![forbid(unsafe_code)]

use crate::router::{NotificationTarget, ServerContext};
use eve_db::SkillHistoryEntry;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::is_non_void_solar_system_id_range;
use std::collections::HashMap;

fn is_obsolete_skill(sde: &eve_sde::SdeRegistry, sk_id: u32) -> bool {
    match sde.types.get(&sk_id) {
        Some(t) => !t.published || t.category_id != 16,
        None => matches!(sk_id, 3374..=3379 | 12376 | 12383 | 12385..=12387),
    }
}

/// Automated server-side obsolete skill migration (`feat:skills.skill-remove-obsolete`).
///
/// Detects deprecated or unpublished skill types in the character's trained skills,
/// removes them, and refunds 100% of trained skill points to `free_skill_points`.
/// Emits `OnSkillForcedRefresh` (mid-session callers) and `OnFreeSkillPointsChanged`,
/// and logs history event 38. Never emits `OnServerSkillsRemoved` alongside
/// `OnSkillForcedRefresh`, which would race V24 `SkillsSvc.ForceRefresh()` resetting
/// `self.myskills = None`.
pub fn migrate_obsolete_skills_for_character(
    ctx: &ServerContext,
    char_id: i64,
) -> (usize, f64) {
    migrate_obsolete_skills_inner(ctx, char_id, true)
}

/// Runs obsolete skill migration during character selection before the client calls `GetSkills`.
///
/// Omits `OnServerSkillsRemoved` and `OnSkillForcedRefresh` because the migrated skill is already
/// absent from the initial `GetSkills` response and `SkillsSvc.myskills` is not primed yet.
pub(crate) fn migrate_obsolete_skills_on_login(
    ctx: &ServerContext,
    char_id: i64,
) -> (usize, f64) {
    migrate_obsolete_skills_inner(ctx, char_id, false)
}

fn migrate_obsolete_skills_inner(
    ctx: &ServerContext,
    char_id: i64,
    emit_forced_refresh: bool,
) -> (usize, f64) {
    // Guard against incomplete SDE catalogs so missing entries never wipe valid character skills.
    let has_core_skills = ctx
        .sde
        .types
        .get(&3300)
        .is_some_and(|t| t.published && t.category_id == 16)
        && ctx
            .sde
            .types
            .get(&3327)
            .is_some_and(|t| t.published && t.category_id == 16);
    if !has_core_skills {
        return (0, 0.0);
    }

    let now_ft = ctx.now_blueos_filetime_ticks();

    let res: Result<_, BridgeRpcError> = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(skills_map) = snap.skills.get_mut(&char_id) else {
            return Ok((Vec::new(), 0.0, 0.0));
        };

        let obsolete_candidates: Vec<u32> = skills_map
            .keys()
            .copied()
            .filter(|&sk_id| is_obsolete_skill(&ctx.sde, sk_id))
            .collect();

        if obsolete_candidates.is_empty() {
            return Ok((Vec::new(), 0.0, 0.0));
        }

        let mut to_refund = Vec::new();
        for sk_id in obsolete_candidates {
            if let Some(rec) = skills_map.remove(&sk_id) {
                to_refund.push((sk_id, rec.skill_points));
            }
        }

        let total_sp: f64 = to_refund.iter().map(|(_, sp)| *sp).sum();
        let ch = snap.characters.get_mut(&char_id).ok_or_else(|| BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character {char_id} not found"),
            client_error: None,
        })?;

        ch.skill_points = (ch.skill_points - total_sp).max(0.0);
        ch.free_skill_points += total_sp;

        // Record skill removal history entry (event 38)
        let hist = snap.skill_history.entry(char_id).or_default();
        for &(sk_id, _) in &to_refund {
            hist.push(SkillHistoryEntry {
                log_date_ft: now_ft,
                event_type_id: 38,
                skill_type_id: sk_id,
                skill_level: 0,
                absolute_points: 0.0,
            });
        }

        Ok((to_refund, total_sp, ch.free_skill_points))
    });

    match res {
        Ok((to_refund, total_sp, new_free_sp)) if !to_refund.is_empty() => {
            if emit_forced_refresh {
                super::notify_emitters_skills_trade_godma::emit_skill_forced_refresh(ctx, char_id);
            }
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnFreeSkillPointsChanged {
                    new_free_skill_points: new_free_sp,
                },
            );
            (to_refund.len(), total_sp)
        }
        _ => (0, 0.0),
    }
}

/// Dispatches skill ops, weekly Omega SP claim, and strip fitting RPCs.
pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        // parity: feat:skills.direct-purchase-inject
        ("skillMgr2", "PurchaseSkills") => {
            Some(handle_purchase_skills_direct(ctx, session, args, kwargs))
        }

        ("skillMgr2", "AbortTraining") => Some(handle_abort_training(ctx, session)),
        ("skillMgr2", "GetRespecInfo") => Some(handle_get_respec_info(ctx, session)),
        ("skillMgr2", "GetSkillChangesForISIS") => {
            Some(handle_get_skill_changes_for_isis(ctx, session))
        }

        // parity: feat:fitting.strip-fitting
        ("dogmaIM", "StripFitting") | ("ship", "StripFitting") | ("invbroker", "StripFitting") => {
            Some(handle_strip_ship_fitting(ctx, session, args, kwargs))
        }

        _ => None,
    }
}

fn handle_purchase_skills_direct(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    purchase_skills_direct(ctx, session, args, kwargs)
}

pub fn purchase_skills_direct_for_char(
    ctx: &ServerContext,
    char_id: i64,
    skill_ids: &[u32],
) -> Result<(Vec<u32>, i64, i64), BridgeRpcError> {
    if skill_ids.is_empty() {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "PurchaseSkills requires at least one skill typeID".into(),
            client_error: None,
        });
    }
    let now_unix = ctx.now_unix();
    let now_ft = ctx.now_blueos_filetime_ticks();

    let (purchased, total_cost_cents, new_bal_cents) = ctx.db.try_with_mut_snapshot(|snap| {
        let mut total_cost: i64 = 0;
        let mut costs = Vec::new();
        for &sk_id in skill_ids {
            let Some(st) = ctx.sde.types.get(&sk_id) else {
                return Err(BridgeRpcError {
                    code: "InvalidSkillType".into(),
                    message: format!("Type {sk_id} does not exist"),
                    client_error: None,
                });
            };
            if st.category_id != 16 || !st.published {
                return Err(BridgeRpcError {
                    code: "InvalidSkillType".into(),
                    message: format!("Type {sk_id} ({}) is not a published skill", st.name),
                    client_error: None,
                });
            }
            if snap
                .skills
                .get(&char_id)
                .is_some_and(|m| m.contains_key(&sk_id))
            {
                // Idempotent if already injected (e.g., retry after prior purchase): 0 ISK charged,
                // still included in `purchased` and `OnServerSkillsChanged` to heal client state.
                costs.push((sk_id, 0));
                continue;
            }
            if st.base_price <= 0.0 {
                return Err(BridgeRpcError {
                    code: "SkillUnavailableForPurchase".into(),
                    message: format!("Skill {sk_id} ({}) is drop-only and cannot be directly purchased", st.name),
                    client_error: None,
                });
            }
            let npc_price_cents = snap
                .market_orders
                .values()
                .filter(|o| !o.is_bid && o.is_npc && o.vol_remaining > 0 && o.type_id == sk_id)
                .map(|o| o.price.0)
                .min()
                .ok_or_else(|| BridgeRpcError {
                    code: "SkillUnavailableForPurchase".into(),
                    message: format!("Skill {sk_id} is not seeded on the NPC market for direct purchase"),
                    client_error: None,
                })?;
            let markup_cents = ((npc_price_cents as f64) * 1.30).round() as i64;
            total_cost = total_cost.saturating_add(markup_cents);
            costs.push((sk_id, markup_cents));
        }

        let ch = snap.characters.get_mut(&char_id).ok_or_else(|| BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character {char_id} not found"),
            client_error: None,
        })?;
        if ch.balance.0 < total_cost {
            return Err(BridgeRpcError {
                code: "NotEnoughISK".into(),
                message: format!(
                    "Insufficient ISK for direct skill purchase: need {:.2} ISK, have {:.2} ISK",
                    (total_cost as f64) / 100.0,
                    ch.balance.to_f64_isk()
                ),
                client_error: None,
            });
        }
        ch.balance = eve_db::IskCents(ch.balance.0 - total_cost);
        ch.version = ch.version.wrapping_add(1);
        let new_bal = ch.balance.0;

        let mut bought = Vec::new();
        for (sk_id, cost_c) in costs {
            if !snap
                .skills
                .get(&char_id)
                .is_some_and(|m| m.contains_key(&sk_id))
            {
                crate::domain::skills::apply_character_skill_update_in_snap(
                    ctx,
                    snap,
                    char_id,
                    crate::domain::skills::CharacterSkillUpdate {
                        skill_type_id: sk_id,
                        new_level: 0,
                        new_skill_points: 0.0,
                        remove_when_zero: false,
                        free_sp_delta: 0.0,
                        history_event_type_id: Some(36),
                        now_ft,
                        now_unix,
                        allow_rewind_start_sp: false,
                    },
                )
                .map_err(crate::services::domain_err_to_rpc)?;
            }
            if cost_c > 0 {
                snap.next_entity_id += 1;
                let jid = snap.next_entity_id;
                snap.wallet_journal.push(eve_db::WalletJournalEntry {
                    entry_id: jid,
                    character_id: char_id,
                    entry_type: "skill_purchase".into(),
                    amount: eve_db::IskCents(-cost_c),
                    balance_after: eve_db::IskCents(new_bal),
                    reason: format!("Direct skill purchase and injection (type {sk_id})"),
                });
                snap.wallet_journal_timestamps.insert(jid, now_unix);
            }
            bought.push(sk_id);
        }
        Ok((bought, total_cost, new_bal))
    })?;

    super::jump_clone_names::emit_server_skills_changed(
        ctx,
        char_id,
        &purchased,
        Some("skillMgr2.PurchaseSkills"),
    );
    Ok((purchased, total_cost_cents, new_bal_cents))
}

fn purchase_skills_direct(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let mut skill_ids = Vec::new();
    let src = args
        .first()
        .or_else(|| kwargs.get("typeIDs"))
        .or_else(|| kwargs.get("typeID"));
    if let Some(rep) = src {
        match rep {
            PyRep::Integer(v) if *v > 0 => skill_ids.push(*v as u32),
            PyRep::List(l) | PyRep::Tuple(l) | PyRep::Set(l) | PyRep::PySet(l) => {
                for el in l {
                    if let Some(v) = el.as_i64().filter(|&x| x > 0) {
                        skill_ids.push(v as u32);
                    }
                }
            }
            _ => {}
        }
    }
    let (purchased, _total_cost_cents, _new_bal_cents) =
        purchase_skills_direct_for_char(ctx, char_id, &skill_ids)?;
    // V24 client (`characterskills/client/purchase.py:67`):
    // `skills_purchased = sm.GetService('skills').PurchaseSkills(skill_type_ids)`
    // `self.skills_purchased.extend(skills_purchased)` expects a sequence of purchased skill typeIDs.
    Ok(PyRep::List(
        purchased
            .into_iter()
            .map(|id| PyRep::Integer(id as i64))
            .collect(),
    ))
}

/// Tuesday 11:00 UTC downtime weekly window ID (`feat:skills.omega-weekly-free-sp`).
/// Epoch `0` is Thursday 1970-01-01 00:00:00 UTC; Tuesday 11:00 UTC is +471,600s from Thursday 00:00 UTC.
fn current_tuesday_downtime_week_id(now_unix: u64) -> u64 {
    now_unix.saturating_add(604_800 - 471_600) / 604_800
}

fn can_claim_omega_weekly_free_sp_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    user_id: u64,
    char_id: i64,
    now_unix: u64,
) -> bool {
    let Some(ch) = snap.characters.get(&char_id) else {
        return false;
    };
    let exp_opt = super::account_services::subscription_expiry_for_user(snap, ch.user_id);
    let is_omega = ch.clone_grade >= 2 && exp_opt.map(|u| u > now_unix).unwrap_or(true);
    if !is_omega {
        return false;
    }
    let week_id = current_tuesday_downtime_week_id(now_unix);
    let uid_i64 = user_id as i64;
    let blob_key = format!("omega_weekly_sp_claim:{user_id}");
    let last_week = snap
        .kv(eve_db::Ns::OmegaWeeklySpClaim)
        .get::<u64>(uid_i64, "")
        .or_else(|| {
            snap.service_state_blobs
                .get(&blob_key)
                .and_then(|s| s.parse::<u64>().ok())
        });
    last_week != Some(week_id)
}

fn claim_omega_weekly_free_sp_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    user_id: u64,
    char_id: i64,
    grant: i64,
    now_unix: u64,
) -> Result<f64, BridgeRpcError> {
    let exp_opt = super::account_services::subscription_expiry_for_user(snap, user_id);
    let clone_grade = snap
        .characters
        .get(&char_id)
        .ok_or_else(|| BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character {char_id} not found"),
            client_error: None,
        })?
        .clone_grade;
    let is_omega = clone_grade >= 2 && exp_opt.map(|u| u > now_unix).unwrap_or(true);
    if !is_omega {
        return Err(BridgeRpcError {
            code: "OmegaRequired".into(),
            message: "Omega clone state is required to claim the weekly free SP offer".into(),
            client_error: None,
        });
    }
    let week_id = current_tuesday_downtime_week_id(now_unix);
    let uid_i64 = user_id as i64;
    let blob_key = format!("omega_weekly_sp_claim:{user_id}");
    let last_week = snap
        .kv(eve_db::Ns::OmegaWeeklySpClaim)
        .get::<u64>(uid_i64, "")
        .or_else(|| {
            snap.service_state_blobs
                .get(&blob_key)
                .and_then(|s| s.parse::<u64>().ok())
        });
    if last_week == Some(week_id) {
        return Err(BridgeRpcError {
            code: "WeeklyOfferAlreadyClaimed".into(),
            message: "Weekly free SP offer has already been claimed this week".into(),
            client_error: None,
        });
    }
    snap.service_state_blobs.remove(&blob_key);
    snap.kv_mut(eve_db::Ns::OmegaWeeklySpClaim)
        .set_with_unix(uid_i64, "", &week_id, now_unix)
        .map_err(|e| BridgeRpcError {
            code: "ServiceStateLimitExceeded".into(),
            message: e,
            client_error: None,
        })?;
    let ch = snap.characters.get_mut(&char_id).unwrap();
    ch.free_skill_points += grant as f64;
    Ok(ch.free_skill_points)
}

/// Atomically resolves weekly free SP offer eligibility and either checks claimability
/// (`is_buy == false`) or commits the grant (`is_buy == true`) in a single snapshot transaction.
/// Returns `Ok(None)` if `offer_id` is not a weekly free SP offer so callers can fall through
/// cleanly to standard store purchase handling without TOCTOU between read and commit snapshots.
pub(crate) fn try_handle_store_omega_weekly_free_sp_offer(
    ctx: &ServerContext,
    session: &mut SessionState,
    offer_id: i64,
    is_buy: bool,
    map_store_err: impl Fn(crate::services::quasar_payment_store_types::StorePurchaseError) -> BridgeRpcError,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (user_id, char_id) = match ServerContext::require_character(session) {
        Ok(ids) => ids,
        Err(e) => return Some(Err(e)),
    };
    let now_unix = ctx.now_unix();
    if !is_buy {
        return match ctx.db.with_snapshot(|snap| {
            let Some(_sp_grant) =
                crate::services::quasar_payment_store_types::resolve_eligible_omega_weekly_free_sp_grant(
                    snap, user_id, char_id, offer_id, now_unix,
                )
                .map_err(&map_store_err)?
            else {
                return Ok(None);
            };
            Ok(Some(PyRep::Bool(can_claim_omega_weekly_free_sp_in_snap(
                snap, user_id, char_id, now_unix,
            ))))
        }) {
            Ok(Some(rep)) => Some(Ok(rep)),
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        };
    }

    enum WeeklyClaimOutcome {
        NotWeeklyOffer,
        Granted { grant: i64, new_free_sp: f64 },
    }
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(sp_grant) =
            crate::services::quasar_payment_store_types::resolve_eligible_omega_weekly_free_sp_grant(
                snap, user_id, char_id, offer_id, now_unix,
            )
            .map_err(&map_store_err)?
        else {
            return Ok(WeeklyClaimOutcome::NotWeeklyOffer);
        };
        let grant = sp_grant.max(1);
        let new_free_sp =
            claim_omega_weekly_free_sp_in_snap(snap, user_id, char_id, grant, now_unix)?;
        Ok(WeeklyClaimOutcome::Granted { grant, new_free_sp })
    });
    match res {
        Ok(WeeklyClaimOutcome::NotWeeklyOffer) => None,
        Ok(WeeklyClaimOutcome::Granted { grant, new_free_sp }) => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnFreeSkillPointsChanged {
                    new_free_skill_points: new_free_sp,
                },
            );
            Some(Ok(PyRep::keyval([
                ("offerID", PyRep::Integer(offer_id)),
                ("freeSkillPointsGranted", PyRep::Integer(grant)),
                ("freeSkillPoints", PyRep::Real(new_free_sp)),
            ])))
        }
        Err(e) => Some(Err(e)),
    }
}

#[cfg(test)]
pub(crate) fn handle_omega_weekly_free_sp_offer(
    ctx: &ServerContext,
    session: &mut SessionState,
    offer_id: i64,
    sp_grant: i64,
    is_buy: bool,
) -> Result<PyRep, BridgeRpcError> {
    let (user_id, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();

    if !is_buy {
        let can_claim = ctx
            .db
            .with_snapshot(|snap| can_claim_omega_weekly_free_sp_in_snap(snap, user_id, char_id, now_unix));
        return Ok(PyRep::Bool(can_claim));
    }

    let grant = sp_grant.max(1);
    let new_free_sp = ctx.db.try_with_mut_snapshot(|snap| {
        claim_omega_weekly_free_sp_in_snap(snap, user_id, char_id, grant, now_unix)
    })?;

    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnFreeSkillPointsChanged {
            new_free_skill_points: new_free_sp,
        },
    );
    Ok(PyRep::keyval([
        ("offerID", PyRep::Integer(offer_id)),
        ("freeSkillPointsGranted", PyRep::Integer(grant)),
        ("freeSkillPoints", PyRep::Real(new_free_sp)),
    ]))
}

pub fn handle_abort_training(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    abort_training(ctx, session)
}

pub fn abort_training(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    super::character_skills::catch_up_skill_queue(ctx, char_id);
    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.paused_skill_queues.insert(char_id);
        let skills_for_char = snap.skills.get(&char_id).cloned();
        snap.mutate_skill_queue(char_id, |q| {
            if let Some(head) = q.first_mut() {
                let cur_sp = skills_for_char
                    .as_ref()
                    .and_then(|m| m.get(&head.type_id))
                    .map(|s| s.skill_points)
                    .unwrap_or(head.start_sp);
                head.start_sp = cur_sp;
                head.started_at_unix = Some(now_unix);
            }
        });
    });
    let _ = ctx.notify_skill_queue_paused_server(char_id);
    Ok(PyRep::Bool(true))
}

pub fn handle_get_respec_info(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    get_respec_info(ctx, session)
}

pub fn get_respec_info(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let res = ctx.db.with_snapshot(|snap| {
        snap.characters.get(&char_id).map(|c| {
            (
                c.neural.bonus_remaps,
                c.neural.last_remap_unix,
                c.neural.remap_cooldown_until_unix,
            )
        })
    });
    let Some((bonus_remaps, last_remap, next_timed)) = res else {
        return Err(BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character {char_id} not found"),
            client_error: None,
        });
    };
    Ok(PyRep::keyval([
        ("freeRespecs", PyRep::Integer(bonus_remaps as i64)),
        ("bonusRemaps", PyRep::Integer(bonus_remaps as i64)),
        (
            "lastRespecDate",
            last_remap
                .map(|u| PyRep::Integer(u as i64))
                .unwrap_or(PyRep::None),
        ),
        (
            "nextTimedRespec",
            next_timed
                .map(|u| PyRep::Integer(u as i64))
                .unwrap_or(PyRep::None),
        ),
    ]))
}

pub fn handle_get_skill_changes_for_isis(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    get_skill_changes_for_isis(ctx, session)
}

pub fn get_skill_changes_for_isis(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    super::character_skills::catch_up_skill_queue(ctx, char_id);
    // Track positive SP deltas from training (37, 53) and free-SP application (307)
    // within the past 7 days for `SkillsSvc.GetRecentlyTrainedSkills()` (pairs of `(typeID, pointChange)`).
    let now_ft = ctx.now_blueos_filetime_ticks();
    let cutoff_ft = now_ft.saturating_sub(7 * 86_400 * 10_000_000);
    let changes = ctx.db.with_snapshot(|snap| {
        let mut baseline: HashMap<u32, f64> = HashMap::new();
        let mut recent: HashMap<u32, (f64, f64)> = HashMap::new();
        if let Some(events) = snap.skill_history.get(&char_id) {
            for ev in events {
                let is_training_gain = matches!(ev.event_type_id, 37 | 53 | 307);
                if is_training_gain && ev.log_date_ft >= cutoff_ft {
                    let prev_sp = baseline.get(&ev.skill_type_id).copied().unwrap_or(0.0);
                    let entry = recent
                        .entry(ev.skill_type_id)
                        .or_insert((prev_sp, ev.absolute_points));
                    if ev.absolute_points > entry.1 {
                        entry.1 = ev.absolute_points;
                    }
                } else {
                    baseline.insert(ev.skill_type_id, ev.absolute_points);
                }
            }
        }
        let skills_map = snap.skills.get(&char_id);
        let mut rows: Vec<(u32, f64)> = recent
            .into_iter()
            .filter_map(|(tid, (start_sp, hist_end_sp))| {
                let cur_sp = skills_map
                    .and_then(|m| m.get(&tid))
                    .map(|s| s.skill_points.max(hist_end_sp))
                    .unwrap_or(hist_end_sp);
                let delta = cur_sp - start_sp;
                (delta > 0.0).then_some((tid, delta))
            })
            .collect();
        rows.sort_by_key(|(tid, _)| *tid);
        rows.into_iter()
            .map(|(tid, delta)| PyRep::Tuple(vec![PyRep::Integer(tid as i64), PyRep::Real(delta)]))
            .collect::<Vec<PyRep>>()
    });
    Ok(PyRep::List(changes))
}

fn handle_strip_ship_fitting(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    strip_ship_fitting(ctx, session, args, kwargs)
}

fn strip_ship_fitting(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(dock_id) = session.station_id.or(session.structure_id) else {
        return Err(BridgeRpcError {
            code: "CannotStripFittingInSpace".into(),
            message: "StripFitting requires the character to be docked in a station or structure".into(),
            client_error: None,
        });
    };
    let ship_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or_else(|| kwargs.get("shipID").and_then(|v| v.as_i64()))
        .or(session.ship_id)
        .ok_or_else(|| BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "No target ship specified for StripFitting".into(),
            client_error: None,
        })?;

    let before_ship_attrs =
        crate::services::notify_emitters_skills_trade_godma::snapshot_ship_fitting_attrs_for_ship(
            ctx, char_id, ship_id,
        );
    let stripped_item_ids: Vec<i64> = ctx.db.tx("strip_ship_fitting", |tx| {
        use crate::router::notify_registry::{OnItemsChanged, TypedNotification};

        let snap = &mut *tx.snap;
        crate::services::structure_acl_defense_rules::validate_docked_ship_fitting_facility_in_snap(
            ctx, snap, dock_id,
        )?;
        let Some(ship) = snap.items.get(&ship_id) else {
            return Err(BridgeRpcError {
                code: "ShipNotFound".into(),
                message: format!("Ship {ship_id} not found"),
                client_error: None,
            });
        };
        if ship.owner_id != char_id {
            return Err(BridgeRpcError {
                code: "OwnershipViolation".into(),
                message: format!("Ship {ship_id} is not owned by character {char_id}"),
                client_error: None,
            });
        }
        if ship.location_id != dock_id {
            return Err(BridgeRpcError {
                code: "ShipNotAtStation".into(),
                message: format!("Ship {ship_id} is not docked at station/structure {dock_id}"),
                client_error: None,
            });
        }
        if snap.contracts.values().any(|c| {
            c.item_ids.contains(&ship_id)
                && (c.status.eq_ignore_ascii_case("outstanding")
                    || c.status.eq_ignore_ascii_case("inprogress")
                    || c.status.eq_ignore_ascii_case("in_progress"))
        }) {
            return Err(BridgeRpcError {
                code: "ItemLockedInContract".into(),
                message: format!("Ship {ship_id} is locked in an active contract"),
                client_error: None,
            });
        }
        crate::services::fitting_containers_ships::check_item_lock_impound_asset_safety_in_snap(
            snap, ship,
        )?;

        // Collect all fitted modules + charges (11..=34, 164..=171) and drone-bay drones (87).
        // Rigs (92..=94) and T3 subsystems (125..=132) remain fitted.
        let candidate_ids: Vec<(i64, eve_db::InventoryFlag)> = snap
            .items
            .values()
            .filter(|i| {
                i.location_id == ship_id
                    && i.owner_id == char_id
                    && matches!(i.flag as u16, 11..=34 | 87 | 164..=171)
            })
            .map(|i| (i.item_id, i.flag))
            .collect();
        for (iid, _) in &candidate_ids {
            if let Some(fitted_item) = snap.items.get(iid) {
                crate::services::fitting_containers_ships::check_item_lock_impound_asset_safety_in_snap(
                    snap, fitted_item,
                )?;
            }
        }

        let mut moved = Vec::new();
        for (iid, old_flag) in candidate_ids {
            if let Some(it) = snap.items.get_mut(&iid) {
                it.location_id = dock_id;
                it.flag = eve_db::InventoryFlag::Hangar;
                it.version += 1;
                moved.push((it.clone(), ship_id, old_flag));
            }
            snap.module_online_states.remove(&iid);
            snap.module_active_states.remove(&iid);
            snap.module_active_charges.remove(&iid);
        }

        if !moved.is_empty() {
            let mut grouped: std::collections::BTreeMap<(i64, i64), Vec<PyRep>> =
                std::collections::BTreeMap::new();
            for (item, prev_loc, prev_flag) in &moved {
                grouped
                    .entry((*prev_loc, *prev_flag as i64))
                    .or_default()
                    .push(crate::router::delta_projection::build_inv_item_dbrow(
                        item,
                        &ctx.sde,
                        "",
                    ));
            }
            for ((prev_loc, prev_flag), item_rows) in grouped {
                let change_dict = PyRep::Dict(vec![
                    (PyRep::Integer(3), PyRep::Integer(prev_loc)),
                    (PyRep::Integer(4), PyRep::Integer(prev_flag)),
                ]);
                let notif = OnItemsChanged {
                    items: PyRep::List(item_rows),
                    change: change_dict,
                    location: PyRep::None,
                };
                tx.effects.notify_character(
                    char_id,
                    OnItemsChanged::EVENT,
                    OnItemsChanged::DEFAULT_ID_TYPE,
                    crate::router::notify_registry::typed_args_checked(notif),
                );
            }
        }

        Ok(moved.into_iter().map(|(it, _, _)| it.item_id).collect())
    })?;

    ctx.invalidate_ship_fitting(ship_id);
    if !stripped_item_ids.is_empty() {
        crate::services::notify_emitters_skills_trade_godma::emit_ship_fitting_attr_changes_for_ship(
            ctx,
            char_id,
            ship_id,
            before_ship_attrs.as_ref(),
            true,
        );
    }

    let stripped_ids: Vec<PyRep> = stripped_item_ids
        .into_iter()
        .map(PyRep::Integer)
        .collect();
    Ok(PyRep::keyval([
        ("shipID", PyRep::Integer(ship_id)),
        ("strippedItemIDs", PyRep::List(stripped_ids)),
    ]))
}

fn is_non_void_container_space_location(container_loc_id: i64) -> bool {
    is_non_void_solar_system_id_range(container_loc_id)
}

/// Post-hook after `inventory_fitting::handle` for `feat:inventory.jetcan-capacity-and-despawn`.
pub async fn verify_in_space_container_proximity(
    ctx: &ServerContext,
    char_id: i64,
    container_loc_id: i64,
    container_id: i64,
) -> Result<(), BridgeRpcError> {
    if !is_non_void_container_space_location(container_loc_id) {
        return Ok(());
    }
    let sys_id = container_loc_id as u32;
    let (char_sys, docked, ship_id) = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id);
        (
            ch.map(|c| c.solar_system_id).unwrap_or(0),
            ch.and_then(|c| c.station_id.or(c.structure_id)),
            ch.map(|c| c.active_ship_id).unwrap_or(0),
        )
    });
    if docked.is_some() || char_sys != sys_id {
        return Err(BridgeRpcError {
            code: "NotInSameSolarSystem".into(),
            message: format!("Caller must be in space in solar system {sys_id} to open container {container_id}"),
            client_error: None,
        });
    }
    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        if let (Ok(Some((_, ship_ball))), Ok(Some((_, cont_ball)))) = (
            sys_handle.get_ball_snapshot(ship_id).await,
            sys_handle.get_ball_snapshot(container_id).await,
        ) {
            let edge_dist = ((ship_ball.position - cont_ball.position).length() - ship_ball.radius - cont_ball.radius).max(0.0);
            if edge_dist > 2_500.0 {
                return Err(BridgeRpcError {
                    code: "OutOfRange".into(),
                    message: format!("Container {container_id} is out of 2,500m range ({edge_dist:.1}m)"),
                    client_error: None,
                });
            }
        }
    }
    Ok(())
}

pub async fn post_inventory_fitting_hook(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
    method: &str,
    args: &[PyRep],
) {
    let Some(char_id) = session.character_id else {
        return;
    };
    let now_unix = ctx.now_unix();

    match method {
        "Drop" => {
            let Some(sys_id) = session.solar_system_id else {
                return;
            };
            let new_containers: Vec<(i64, u32)> = ctx.db.with_mut_snapshot(|snap| {
                let candidates: Vec<(i64, u32)> = snap
                    .items
                    .values()
                    .filter(|i| {
                        i.location_id == sys_id as i64
                            && i.flag == eve_db::InventoryFlag::None
                            && !snap.sp6_lifecycle.space_object_meta.contains_key(&i.item_id)
                            && ctx
                                .sde
                                .types
                                .get(&i.type_id)
                                .is_some_and(|t| matches!(t.group_id, 12 | 340 | 448))
                    })
                    .map(|i| (i.item_id, i.type_id))
                    .collect();
                for &(iid, _) in &candidates {
                    crate::sp6_lifecycle::record_wreck_or_container_meta_in_snap(
                        snap, iid, now_unix, false,
                    );
                }
                candidates
            });
            for (iid, tid) in new_containers {
                crate::services::combat_crimewatch::register_container_lifetime(
                    ctx, iid, sys_id, tid, char_id, now_unix, false,
                );
            }
        }
        "ValidateItemCanBeOpened" | "ValidateItemListCanBeOpened" | "List" => {
            let mut opened_ids = Vec::new();
            if let Some(b) = bound_entry {
                opened_ids.push(b.object_id);
            }
            if let Some(first) = args.first() {
                if let Some(id) =
                    crate::services::inventory_bound::extract_inventory_item_id(first)
                        .filter(|&id| id > 0)
                {
                    opened_ids.push(id);
                } else if let PyRep::List(l) | PyRep::Tuple(l) = first {
                    for el in l {
                        if let Some(id) =
                            crate::services::inventory_bound::extract_inventory_item_id(el)
                                .filter(|&id| id > 0)
                        {
                            opened_ids.push(id);
                        }
                    }
                }
            }
            let mut valid_ids = Vec::new();
            for cid in opened_ids {
                let loc_opt = ctx.db.with_snapshot(|s| s.items.get(&cid).map(|i| i.location_id));
                if let Some(loc_id) = loc_opt {
                    if verify_in_space_container_proximity(ctx, char_id, loc_id, cid).await.is_ok() {
                        valid_ids.push(cid);
                    }
                }
            }
            if !valid_ids.is_empty() {
                ctx.db.with_mut_snapshot(|snap| {
                    for cid in valid_ids {
                        if let Some(meta) = snap.sp6_lifecycle.space_object_meta.get_mut(&cid) {
                            if meta.anchor_start_unix.is_some() {
                                meta.anchor_start_unix = Some(now_unix);
                                meta.created_unix = Some(now_unix);
                            }
                        }
                    }
                });
            }
        }
        "Activate"
        | "Overload"
        | "Deactivate"
        | "TakeModuleOffline"
        | "DestroyFitting"
        | "Add"
        | "MultiAdd" => {
            if session.station_id.is_none() && session.structure_id.is_none() {
                if let (Some(sys_id), Some(ship_id)) = (session.solar_system_id, session.ship_id) {
                    crate::services::space_destiny::sync_ship_cloak_and_mjfg_from_fitting(
                        ctx, char_id, sys_id, ship_id,
                    )
                    .await;
                }
            }
        }
        _ => {}
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("skillMgr2", "PurchaseSkills", RpcDispatchHandler::Sync(handle)),
    rpc_entry("skillMgr2", "GetSkillChangesForISIS", RpcDispatchHandler::Sync(handle)),
    rpc_entry("dogmaIM", "StripFitting", RpcDispatchHandler::Sync(handle)),
    rpc_entry("ship", "StripFitting", RpcDispatchHandler::Sync(handle)),
    rpc_entry("invbroker", "StripFitting", RpcDispatchHandler::Sync(handle)),
];

#[cfg(test)] #[path = "character_skill_ops_tests.rs"] mod character_skill_ops_tests;

#[path = "character_skill_ops_cov_unit_tests.rs"]
#[cfg(test)]
mod character_skill_ops_cov_unit_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    #[test]
    fn non_void_container_space_location_excludes_void_systems() {
        assert!(is_non_void_container_space_location(30_000_021)); // Pochven
        assert!(is_non_void_container_space_location(30_100_000)); // Zarzakh
        assert!(is_non_void_container_space_location(31_000_001)); // Wormhole
        assert!(is_non_void_container_space_location(32_000_001)); // Abyssal
        assert!(is_non_void_container_space_location(32_999_999)); // Upper 32M bound
        assert!(!is_non_void_container_space_location(33_000_000)); // Non-void upper exclusive bound
        assert!(!is_non_void_container_space_location(33_000_001)); // 33M range (regression pin)
        assert!(!is_non_void_container_space_location(34_000_001)); // Void V-001
        assert!(!is_non_void_container_space_location(36_000_001)); // Void GPMS-01
        assert!(!is_non_void_container_space_location(60_003_760)); // Station
    }
}


