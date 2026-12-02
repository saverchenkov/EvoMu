//! `lp_store` — Loyalty Point (LP) Store & LP Wallet Service (`E-5` / `E-6`).
//!
//! Handles `LPStoreMgr`, `LPSvc`, and `rewardMgr` RPCs for:
//! - Looking up available corporation LP store offerings (`GetAvailableOffersFromCorp`)
//! - Exchanging LP, ISK, and required items (`TakeOfferForCharacter`, `TakeOfferForCorporation`)
//! - Querying character and corporation LP balances (`GetAllMyCharacterWalletLPBalances`, `GetAllMyCorporationWalletLPBalances`)
//! - Transferring LP to corporations (`TransferLPFromMyWalletToOtherCorp`, `TransferLPFromMyCorpWalletToOtherCorp`)
//! - Converting CONCORD LP to empire corporation LP (`ExchangeConcordLP`)
//! - Querying character LP reward logs (`GetRewardLPLogs`)

// parity: plan:E-5, plan:E-6
// parity: feat:lp.lp-store-offers, feat:lp.lp-store-buy, feat:lp.lp-balance
// parity: feat:lp.lp-corp-wallet, feat:lp.concord-lp, feat:lp.lp-reward-logs, feat:wallet.evermarks
// parity: feat:lifecycle.lp-durable

#![forbid(unsafe_code)]

use crate::router::{RpcArgs, ServerContext};
pub use crate::services::lp_store_catalog::*;
pub use eve_db::LpRewardLogEntry;
use eve_db::ledger::{ref_types, JournalContext, JournalEntryInput, JournalMeta, ACCOUNTING_KEY_CASH};
use eve_db::{InventoryFlag, IskCents};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::is_structure_id;
use eve_sde::TypeId;
use std::collections::HashMap;

pub fn record_lp_reward_log(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    corp_id: i64,
    amount: i64,
    reason: String,
    timestamp_unix: u64,
) {
    if reason.starts_with("Mission ") {
        let char_corp_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        let (is_player_corp, tax_rate) = match snap.corporations.get(&char_corp_id) {
            Some(c) => (true, c.tax_rate.clamp(0.0, 1.0)),
            None if char_corp_id > 0
                && !matches!(char_corp_id, 1_000_179..=1_000_182 | 1_000_436 | 1_000_437) =>
            {
                (false, 0.11)
            }
            None => (false, 0.0),
        };
        if tax_rate > 0.0 {
            let recent_rewards: Vec<(i64, String, IskCents, String)> = snap
                .wallet_journal
                .iter()
                .rev()
                .filter(|e| e.character_id == char_id)
                .take(4)
                .filter(|e| {
                    matches!(
                        e.entry_type.as_str(),
                        "agent_mission_reward" | "agent_mission_time_bonus_reward"
                    ) && !snap
                            .fleet_and_social_ops
                            .mission_taxed_journal
                            .contains(&e.entry_id)
                })
                .map(|e| (e.entry_id, e.entry_type.clone(), e.amount, e.reason.clone()))
                .collect();
            for (eid, etype, gross_amt, ereason) in recent_rewards.into_iter().rev() {
                snap.fleet_and_social_ops.mission_taxed_journal.insert(eid);
                if !is_player_corp && gross_amt < IskCents::from_isk(100_000) {
                    continue;
                }
                let tax_cents = if is_player_corp {
                    IskCents::from_f64_isk(gross_amt.to_wire_f64() * tax_rate)
                } else {
                    IskCents::from_raw_cents((gross_amt.raw_cents().saturating_mul(11) + 50) / 100)
                };
                if tax_cents.raw_cents() <= 0 {
                    continue;
                }
                let bal_after = if let Some(ch) = snap.characters.get_mut(&char_id) {
                    ch.balance = ch.balance.checked_sub(tax_cents).unwrap_or(IskCents::ZERO);
                    ch.balance
                } else {
                    IskCents::ZERO
                };
                if is_player_corp {
                    if let Some(corp) = snap.corporations.get_mut(&char_corp_id) {
                        let cur = corp.division_balance(1);
                        corp.set_division_balance(1, cur.checked_add(tax_cents).unwrap_or(cur));
                    }
                }
                snap.next_entity_id += 1;
                let tax_jid = snap.next_entity_id;
                let tax_type = if etype == "agent_mission_time_bonus_reward" {
                    "agent_mission_time_bonus_reward_corporation_tax"
                } else {
                    "agent_mission_reward_corporation_tax"
                };
                snap.wallet_journal.push(eve_db::WalletJournalEntry {
                    entry_id: tax_jid,
                    character_id: char_id,
                    entry_type: tax_type.to_string(),
                    amount: IskCents::from_raw_cents(-tax_cents.raw_cents()),
                    balance_after: bal_after,
                    reason: format!("Corporation tax ({:.0}%) on {ereason}", tax_rate * 100.0),
                });
                snap.wallet_journal_timestamps.insert(tax_jid, timestamp_unix);
            }
        }
    }
    snap.next_entity_id += 1;
    let log_id = snap.next_entity_id;
    snap.char_lp_logs
        .entry(char_id)
        .or_default()
        .push(LpRewardLogEntry {
            log_id,
            corp_id,
            amount,
            reason,
            timestamp_unix,
        });
    if amount > 0 {
        let _ = crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity_in_snap(
            snap,
            char_id,
            &["EarnLoyaltyPoints"],
            amount as u64,
            Some(corp_id),
            timestamp_unix,
        );
    }
}

fn check_corp_lp_role(
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    corp_id: i64,
    now_unix: u64,
) -> Result<(bool, u64), BridgeRpcError> {
    super::lp_store_catalog::check_corp_lp_role(snap, session, char_id, corp_id, now_unix)
}

#[inline]
fn corp_lp_flag_take_authorized(is_ceo: bool, roles: u64, flag: InventoryFlag) -> bool {
    super::lp_store_catalog::corp_lp_flag_take_authorized(is_ceo, roles, flag)
}

/// Returns the NPC corporations whose LP stores are hosted at `delivery_loc_id`.
///
/// Only NPC stations with LP store service `25` host NPC LP stores (never player-owned Upwell
/// structures `>= 1_000_000_000_000`). A station hosts its `owner_corporation_id`, and The Fulcrum
/// (`60_015_187`) additionally hosts the Angel Cartel (`1_000_138`, `1_000_436`) and Guristas
/// (`1_000_127`, `1_000_437`) pirate insurgency LP stores.
pub fn station_hosted_lp_corps(sde: &eve_sde::SdeRegistry, delivery_loc_id: i64) -> Vec<i64> {
    if is_structure_id(delivery_loc_id)
        || !crate::services::station_structure::npc_station_offers_service(sde, delivery_loc_id, 25)
    {
        return Vec::new();
    }
    let mut corps = Vec::new();
    if let Some(st) = sde.stations.get(&delivery_loc_id) {
        corps.push(st.owner_corporation_id);
    }
    if delivery_loc_id == 60_015_187 {
        for cid in [1_000_138, 1_000_436, 1_000_127, 1_000_437] {
            if !corps.contains(&cid) {
                corps.push(cid);
            }
        }
    }
    corps
}

/// Resolves the Factional Warfare or pirate insurgency faction ID associated with an NPC LP store
/// corporation from SDE `factions` (`militia_corporation_id`, plus pirate insurgency primary
/// faction `corporation_id` where `fw_opposing_faction(fid).is_none()`).
fn fw_militia_faction_for_corp(sde: &eve_sde::SdeRegistry, corp_id: i64) -> Option<i64> {
    sde.factions.values().find_map(|f| {
        let militia_cid = f.militia_corporation_id?;
        let fid = i64::from(f.faction_id);
        let is_pirate_insurgency_corp =
            crate::services::fw_services::fw_opposing_faction(fid).is_none()
                && f.corporation_id == Some(corp_id);
        (militia_cid == corp_id || is_pirate_insurgency_corp).then_some(fid)
    })
}

/// Returns `true` if `item_id` contains at least one child item with positive quantity, using
/// `IndexedItemTable`'s `O(log N)` `by_location` index instead of scanning all world items.
#[inline]
fn has_positive_children_indexed(snap: &eve_db::WorldStateSnapshot, item_id: i64) -> bool {
    snap.items
        .items_in_location(item_id)
        .any(|child| child.item_id != item_id && child.quantity > 0)
}

struct TakeOfferArgs {
    explicit_corp_id: Option<i64>,
    target_offer_id: i64,
    qty: i64,
    qty_i32: i32,
}

#[derive(Clone, Copy)]
struct TakeOfferCosts {
    total_lp_cost: i64,
    total_isk_cost: IskCents,
    total_items_qty: i32,
    total_ak_cost: i64,
    is_blueprint: bool,
}

#[derive(Clone, Copy)]
struct TakeOfferPlan<'a> {
    char_id: i64,
    player_corp_id: i64,
    active_ship_id: i64,
    session_ship_id: Option<i64>,
    delivery_loc_id: i64,
    delivery_flag: InventoryFlag,
    offer: &'a LPOffer,
    qty_i32: i32,
    costs: TakeOfferCosts,
    is_corp_take: bool,
    corp_access: Option<(bool, u64)>,
    now_unix: u64,
}

struct TakeOfferOutcome {
    offer_id: i64,
    offer_corp_id: i64,
    item_id: i64,
    type_id: TypeId,
    qty_delivered: i32,
    rem_lp: i64,
    bal_after: IskCents,
    lp_before: i64,
    player_corp_id: i64,
    total_ak_cost: i64,
}

fn parse_take_offer_args(args: &[PyRep]) -> Result<TakeOfferArgs, BridgeRpcError> {
    let rpc = RpcArgs::positional(args);
    let (explicit_corp_id, target_offer_id, qty) = if args.len() >= 3 {
        let cid = rpc.opt_positive_i64(0, "corpID")?;
        let oid = rpc.req_positive_i64(1, "offerID")?;
        let q = rpc.req_i64(2, "quantity")?;
        (cid, oid, q)
    } else {
        let oid = rpc.req_positive_i64(0, "offerID")?;
        let q = rpc.opt_i64(1, "quantity")?.unwrap_or(1);
        (None, oid, q)
    };
    if qty <= 0 {
        return Err(BridgeRpcError::invalid_quantity(format!(
            "LP store offer quantity must be positive (got {qty})"
        )));
    }
    let Ok(qty_i32) = i32::try_from(qty) else {
        return Err(BridgeRpcError::invalid_quantity(format!(
            "LP store offer quantity {qty} exceeds i32::MAX"
        )));
    };
    Ok(TakeOfferArgs {
        explicit_corp_id,
        target_offer_id,
        qty,
        qty_i32,
    })
}

fn resolve_take_offer_and_costs(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ch: &eve_db::CharacterRecord,
    parsed: &TakeOfferArgs,
) -> Result<(i64, LPOffer, TakeOfferCosts), BridgeRpcError> {
    // Read dock location and offer catalog inside the write transaction so a stale session
    // cannot redeem while undocked or against a station/offer that changed concurrently.
    let Some(delivery_loc_id) = ch.station_id.or(ch.structure_id) else {
        return Err(BridgeRpcError {
            code: "UserError".into(),
            message: "MustBeDocked".into(),
            client_error: None,
        });
    };
    let hosted_corps = station_hosted_lp_corps(&ctx.sde, delivery_loc_id);
    if hosted_corps.is_empty() {
        return Err(BridgeRpcError {
            code: "StationServiceUnavailable".into(),
            message: format!("Location {delivery_loc_id} does not offer an NPC LP store"),
            client_error: None,
        });
    }
    if let Some(req_cid) = parsed.explicit_corp_id {
        if !hosted_corps.contains(&req_cid) {
            return Err(BridgeRpcError {
                code: "InvalidStationCorpForLPStore".into(),
                message: format!(
                    "Station {delivery_loc_id} does not host LP store for corporation {req_cid}"
                ),
                client_error: None,
            });
        }
    }
    let candidate_corps: Vec<i64> = match parsed.explicit_corp_id {
        Some(cid) => vec![cid],
        None => hosted_corps,
    };
    let Some(offer) = candidate_corps.iter().find_map(|&cid| {
        get_corp_lp_offers_with_sde(&ctx.sde, snap, cid)
            .into_iter()
            .find(|o| o.offer_id == parsed.target_offer_id && o.corp_id == cid)
    }) else {
        return Err(BridgeRpcError {
            code: "OfferNotFound".into(),
            message: format!("LP store offer {} not found", parsed.target_offer_id),
            client_error: None,
        });
    };
    if offer.lp_cost < 0 || offer.isk_cost.0 < 0 || offer.ak_cost < 0 || offer.quantity <= 0 {
        return Err(BridgeRpcError::invalid_quantity(format!(
            "LP store offer {} has invalid cost or quantity",
            offer.offer_id
        )));
    }
    let Some(total_lp_cost) = offer.lp_cost.checked_mul(parsed.qty) else {
        return Err(BridgeRpcError::invalid_quantity(
            "LP store total LP cost overflows i64",
        ));
    };
    let Some(total_isk_cents) = offer.isk_cost.0.checked_mul(parsed.qty) else {
        return Err(BridgeRpcError::invalid_quantity(
            "LP store total ISK cost overflows i64",
        ));
    };
    let Some(total_items_qty) = offer.quantity.checked_mul(parsed.qty_i32) else {
        return Err(BridgeRpcError::invalid_quantity(
            "LP store delivered item quantity overflows i32",
        ));
    };
    let Some(total_ak_cost) = offer.ak_cost.checked_mul(parsed.qty) else {
        return Err(BridgeRpcError::invalid_quantity(
            "LP store total AK cost overflows i64",
        ));
    };
    let is_blueprint = ctx
        .sde
        .types
        .get(&offer.type_id)
        .is_some_and(|t| t.category_id == 9);
    Ok((
        delivery_loc_id,
        offer,
        TakeOfferCosts {
            total_lp_cost,
            total_isk_cost: IskCents(total_isk_cents),
            total_items_qty,
            total_ak_cost,
            is_blueprint,
        },
    ))
}

fn validate_take_offer_standings(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ch: &eve_db::CharacterRecord,
    char_id: i64,
    offer: &LPOffer,
    is_corp_take: bool,
) -> Result<(), BridgeRpcError> {
    let is_trig_or_edencom = matches!(
        offer.corp_id,
        500_026 | 500_027 | 1_000_292 | 1_000_293 | 1_000_294 | 1_000_298 | 1_000_299
    );
    if is_trig_or_edencom {
        let st = ch.standings.get(&offer.corp_id).copied().unwrap_or(0.0);
        if st < 0.0 {
            return Err(BridgeRpcError {
                code: "InsufficientStanding".into(),
                message: format!(
                    "LP store for {} requires non-negative standing (have {st:.2})",
                    offer.corp_id
                ),
                client_error: None,
            });
        }
    }
    if let Some(min_st) = offer.min_standing {
        let cur_st = ch.standings.get(&offer.corp_id).copied().unwrap_or(0.0);
        if cur_st < min_st {
            return Err(BridgeRpcError {
                code: "InsufficientStanding".into(),
                message: format!(
                    "LP store offer {} requires at least {:.2} standing with corporation {} (have {:.2})",
                    offer.offer_id, min_st, offer.corp_id, cur_st
                ),
                client_error: None,
            });
        }
    }
    if let Some(expected_fac) = fw_militia_faction_for_corp(&ctx.sde, offer.corp_id) {
        let corp_fac = snap
            .fw_runtime
            .corp_war_factions
            .get(&ch.corporation_id)
            .copied()
            .unwrap_or(0);
        let char_fac = snap
            .fw_runtime
            .direct_enlisted_chars
            .get(&char_id)
            .copied()
            .or(ch.war_faction_id)
            .filter(|&f| f > 0)
            .unwrap_or(corp_fac);
        if (char_fac > 0
            && crate::services::fw_services::is_opposing_militia(char_fac, expected_fac))
            || (is_corp_take
                && corp_fac > 0
                && crate::services::fw_services::is_opposing_militia(corp_fac, expected_fac))
        {
            return Err(BridgeRpcError {
                code: "InsufficientStanding".into(),
                message: format!(
                    "Opposing militia ({char_fac}) cannot redeem offers from militia corporation {} ({expected_fac})",
                    offer.corp_id
                ),
                client_error: None,
            });
        }
        if char_fac != expected_fac {
            let corp_eff = ch
                .standings
                .get(&offer.corp_id)
                .copied()
                .map(|r| {
                    crate::services::agents_missions::agents_standings_arcs::compute_effective_standing_breakdown(
                        ctx, snap, char_id, offer.corp_id, r, true,
                    )
                    .0
                })
                .unwrap_or(0.0);
            let fac_eff = ch
                .standings
                .get(&expected_fac)
                .copied()
                .map(|r| {
                    crate::services::agents_missions::agents_standings_arcs::compute_effective_standing_breakdown(
                        ctx, snap, char_id, expected_fac, r, true,
                    )
                    .0
                })
                .unwrap_or(0.0);
            if corp_eff.min(fac_eff) < 0.0 {
                return Err(BridgeRpcError {
                    code: "InsufficientStanding".into(),
                    message: format!(
                        "Character must be enlisted in militia {expected_fac} or have non-negative effective corporation/faction standing (corp={corp_eff:.2}, faction={fac_eff:.2})"
                    ),
                    client_error: None,
                });
            }
        }
    }
    Ok(())
}

fn collect_eligible_tradein_stacks(
    snap: &eve_db::WorldStateSnapshot,
    plan: &TakeOfferPlan<'_>,
) -> Result<Vec<(i32, Vec<i64>)>, BridgeRpcError> {
    let mut aggregated_req_items: Vec<(TypeId, i32)> =
        Vec::with_capacity(plan.offer.req_items.len());
    for &(req_tid, req_unit_qty) in &plan.offer.req_items {
        if req_unit_qty <= 0 {
            return Err(BridgeRpcError::invalid_quantity(
                "LP store required trade-in item quantity must be positive",
            ));
        }
        let Some(needed) = req_unit_qty.checked_mul(plan.qty_i32) else {
            return Err(BridgeRpcError::invalid_quantity(
                "LP store required trade-in item quantity overflows i32",
            ));
        };
        if let Some(existing) = aggregated_req_items.iter_mut().find(|(t, _)| *t == req_tid) {
            existing.1 = existing.1.checked_add(needed).ok_or_else(|| {
                BridgeRpcError::invalid_quantity(
                    "LP store required trade-in item quantity overflows i32",
                )
            })?;
        } else {
            aggregated_req_items.push((req_tid, needed));
        }
    }
    if aggregated_req_items.is_empty() {
        return Ok(Vec::new());
    }

    let active_ship_id = plan
        .session_ship_id
        .or_else(|| Some(plan.active_ship_id).filter(|&id| id > 0));
    let expected_owner = if plan.is_corp_take {
        plan.player_corp_id
    } else {
        plan.char_id
    };
    let actor = if expected_owner == plan.char_id {
        Some(plan.char_id)
    } else {
        None
    };
    // Non-empty container checks run via `has_positive_children_indexed` (`O(log N)` `by_location`
    // index) instead of `validate_item_for_consumption`'s full-table scan per candidate item.
    let req_opts = eve_db::ConsumeExactOptions {
        reject_blueprint_copy: true,
        reject_non_empty_container: false,
        active_ship_id: Some(plan.active_ship_id),
        ..eve_db::ConsumeExactOptions::for_owner_exact(
            actor,
            expected_owner,
            eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
        )
    };

    let mut candidates_by_type: HashMap<TypeId, Vec<i64>> =
        HashMap::with_capacity(aggregated_req_items.len());
    let mut available_by_type: HashMap<TypeId, i32> =
        HashMap::with_capacity(aggregated_req_items.len());
    for &(req_tid, _) in &aggregated_req_items {
        candidates_by_type.insert(req_tid, Vec::new());
        available_by_type.insert(req_tid, 0);
    }

    let mut inspect_candidate = |it: &eve_db::InventoryItemRecord| {
        if it.quantity <= 0 || !candidates_by_type.contains_key(&it.type_id) {
            return;
        }
        let is_active_ship =
            Some(it.item_id) == active_ship_id || it.item_id == plan.active_ship_id;
        if !is_active_ship
            && !has_positive_children_indexed(snap, it.item_id)
            && snap.validate_item_for_consumption(it, &req_opts).is_ok()
        {
            if let Some(avail) = available_by_type.get_mut(&it.type_id) {
                *avail = avail.saturating_add(it.quantity);
            }
            if let Some(ids) = candidates_by_type.get_mut(&it.type_id) {
                ids.push(it.item_id);
            }
        }
    };

    if let Some((is_ceo, roles)) = plan.corp_access {
        for it in snap.items.items_in_location(plan.delivery_loc_id) {
            if corp_lp_flag_take_authorized(is_ceo, roles, it.flag) {
                inspect_candidate(it);
            }
        }
    } else {
        for it in snap
            .items
            .items_in_location_with_flag(plan.delivery_loc_id, plan.delivery_flag)
        {
            inspect_candidate(it);
        }
        let ship_at_loc = active_ship_id.is_some_and(|aid| {
            snap.items
                .get(&aid)
                .is_some_and(|s| s.location_id == plan.delivery_loc_id)
        });
        if ship_at_loc {
            if let Some(aid) = active_ship_id {
                for it in snap.items.items_in_location_with_flag(aid, InventoryFlag::Cargo) {
                    inspect_candidate(it);
                }
            }
        }
    }

    let mut unlocked_tradein_ids_per_req: Vec<(i32, Vec<i64>)> =
        Vec::with_capacity(aggregated_req_items.len());
    for (req_tid, needed) in aggregated_req_items {
        let available = available_by_type.get(&req_tid).copied().unwrap_or(0);
        if available < needed {
            return Err(BridgeRpcError {
                code: "MissingRequiredItems".into(),
                message: format!(
                    "LP offer {} requires {needed}x item type {req_tid} in hangar (have {available})",
                    plan.offer.offer_id
                ),
                client_error: None,
            });
        }
        let mut matching_ids = candidates_by_type.remove(&req_tid).unwrap_or_default();
        matching_ids.sort_unstable();
        unlocked_tradein_ids_per_req.push((needed, matching_ids));
    }
    Ok(unlocked_tradein_ids_per_req)
}

fn debit_take_offer_lp_and_ak(
    ctx: &ServerContext,
    snap: &mut eve_db::WorldStateSnapshot,
    ch: &eve_db::CharacterRecord,
    plan: &TakeOfferPlan<'_>,
) -> Result<(i64, i64), BridgeRpcError> {
    if plan.is_corp_take {
        let player_corp_id = plan.player_corp_id;
        let (is_ceo, roles) = plan.corp_access.unwrap_or((false, 0));
        if plan.costs.total_isk_cost.0 > 0
            && !is_ceo
            && (roles
                & (eve_db::corp_roles::ROLE_DIRECTOR
                    | eve_db::corp_roles::ROLE_ACCOUNT_CAN_TAKE[0]))
                == 0
        {
            return Err(BridgeRpcError {
                code: "InsufficientCorporationRole".into(),
                message: format!(
                    "Character {} lacks Master Wallet take permission in corporation {player_corp_id}",
                    plan.char_id
                ),
                client_error: None,
            });
        }
        if !is_ceo
            && (roles
                & (eve_db::corp_roles::ROLE_DIRECTOR
                    | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_TAKE))
                == 0
        {
            return Err(BridgeRpcError {
                code: "InsufficientCorporationRole".into(),
                message: format!(
                    "Character {} lacks Deliveries hangar permission in corporation {player_corp_id}",
                    plan.char_id
                ),
                client_error: None,
            });
        }
        let mut corp_balances = load_corp_lp_balances(snap, player_corp_id);
        let current_lp = corp_balances.get(&plan.offer.corp_id).copied().unwrap_or(0);
        if current_lp < plan.costs.total_lp_cost {
            return Err(BridgeRpcError {
                code: "InsufficientLoyaltyPoints".into(),
                message: format!(
                    "Corporation {player_corp_id} does not have enough LP with {} (required {}, available {current_lp})",
                    plan.offer.corp_id, plan.costs.total_lp_cost
                ),
                client_error: None,
            });
        }
        let Some(corp) = snap.corporations.get_mut(&player_corp_id) else {
            return Err(BridgeRpcError {
                code: "CorporationNotFound".into(),
                message: format!("Corporation {player_corp_id} not found"),
                client_error: None,
            });
        };
        corp.ensure_wallet_divisions();
        let corp_balance = corp.division_balance(1);
        if corp_balance < plan.costs.total_isk_cost {
            return Err(BridgeRpcError {
                code: "InsufficientFunds".into(),
                message: "Not enough ISK for corporation LP store purchase".into(),
                client_error: None,
            });
        }
        if plan.costs.total_ak_cost > 0 {
            crate::services::project_discovery::spend_analysis_kredits_in_snap(
                snap,
                plan.char_id,
                plan.costs.total_ak_cost,
            )?;
        }
        let rem = current_lp - plan.costs.total_lp_cost;
        if plan.costs.total_lp_cost > 0 {
            corp_balances.insert(plan.offer.corp_id, rem);
            save_corp_lp_balances(snap, player_corp_id, &corp_balances);
            record_lp_reward_log(
                snap,
                player_corp_id,
                plan.offer.corp_id,
                -plan.costs.total_lp_cost,
                format!(
                    "Corporation LP store purchase: offer {} ({}x type {}) by char {}",
                    plan.offer.offer_id,
                    plan.costs.total_items_qty,
                    plan.offer.type_id,
                    plan.char_id
                ),
                plan.now_unix,
            );
        }
        Ok((rem, current_lp))
    } else {
        let (lp_key, current_lp) = if let Some(&lp) = ch.loyalty_points.get(&plan.offer.corp_id) {
            (Some(plan.offer.corp_id), lp)
        } else if let Some(fac_id) = fw_militia_faction_for_corp(&ctx.sde, plan.offer.corp_id) {
            (
                Some(fac_id),
                ch.loyalty_points.get(&fac_id).copied().unwrap_or(0),
            )
        } else {
            (None, 0)
        };
        if current_lp < plan.costs.total_lp_cost {
            return Err(BridgeRpcError {
                code: "InsufficientLoyaltyPoints".into(),
                message: format!(
                    "Not enough LP with corporation {} (required {}, available {current_lp})",
                    plan.offer.corp_id, plan.costs.total_lp_cost
                ),
                client_error: None,
            });
        }
        if ch.balance < plan.costs.total_isk_cost {
            return Err(BridgeRpcError {
                code: "InsufficientFunds".into(),
                message: format!(
                    "Not enough ISK for LP store purchase (required {:.2}, available {:.2})",
                    plan.costs.total_isk_cost.to_wire_f64(),
                    ch.balance.to_wire_f64()
                ),
                client_error: None,
            });
        }
        if plan.costs.total_ak_cost > 0 {
            crate::services::project_discovery::spend_analysis_kredits_in_snap(
                snap,
                plan.char_id,
                plan.costs.total_ak_cost,
            )?;
        }
        let rem = current_lp - plan.costs.total_lp_cost;
        if plan.costs.total_lp_cost > 0 {
            if let Some(key) = lp_key.filter(|&k| k > 0) {
                let Some(ch_mut) = snap.characters.get_mut(&plan.char_id) else {
                    return Err(BridgeRpcError {
                        code: "CharacterNotFound".into(),
                        message: format!("Character {} not found", plan.char_id),
                        client_error: None,
                    });
                };
                ch_mut.loyalty_points.insert(key, rem);
            }
            record_lp_reward_log(
                snap,
                plan.char_id,
                plan.offer.corp_id,
                -plan.costs.total_lp_cost,
                format!(
                    "LP store purchase: offer {} ({}x type {})",
                    plan.offer.offer_id, plan.costs.total_items_qty, plan.offer.type_id
                ),
                plan.now_unix,
            );
        }
        Ok((rem, current_lp))
    }
}

fn consume_tradein_stacks(
    snap: &mut eve_db::WorldStateSnapshot,
    plan: &TakeOfferPlan<'_>,
    unlocked_tradein_ids_per_req: Vec<(i32, Vec<i64>)>,
) -> Result<(), BridgeRpcError> {
    for (mut remaining, candidate_ids) in unlocked_tradein_ids_per_req {
        for iid in candidate_ids {
            if remaining <= 0 {
                break;
            }
            let Some(pre_item) = snap.items.get(&iid).cloned() else {
                continue;
            };
            let (it_owner, avail) = (pre_item.owner_id, pre_item.quantity);
            let take = remaining.min(avail);
            if take <= 0 || has_positive_children_indexed(snap, iid) {
                continue;
            }
            let actor = if it_owner == plan.char_id {
                Some(plan.char_id)
            } else {
                None
            };
            let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(
                actor,
                it_owner,
                eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
            );
            opts.reject_blueprint_copy = true;
            opts.reject_non_empty_container = false;
            opts.active_ship_id = Some(plan.active_ship_id);
            if snap.consume_exact_item_quantity(iid, take, opts).is_ok() {
                remaining -= take;
            }
        }
        if remaining > 0 {
            return Err(BridgeRpcError {
                code: "MissingRequiredItems".into(),
                message: format!(
                    "LP offer {} required items could not be consumed atomically",
                    plan.offer.offer_id
                ),
                client_error: None,
            });
        }
    }
    Ok(())
}

fn debit_take_offer_isk_and_journal(
    snap: &mut eve_db::WorldStateSnapshot,
    plan: &TakeOfferPlan<'_>,
) -> Result<IskCents, BridgeRpcError> {
    let total_isk_cost = plan.costs.total_isk_cost;
    let debit_amount = IskCents(total_isk_cost.0.checked_neg().ok_or_else(|| {
        BridgeRpcError::invalid_quantity("LP store ISK debit overflows i64")
    })?);
    let ba = if plan.is_corp_take {
        let Some(corp_mut) = snap.corporations.get_mut(&plan.player_corp_id) else {
            return Err(BridgeRpcError {
                code: "CorporationNotFound".into(),
                message: format!("Corporation {} not found", plan.player_corp_id),
                client_error: None,
            });
        };
        corp_mut.ensure_wallet_divisions();
        let cur = corp_mut.division_balance(1);
        if total_isk_cost.0 == 0 {
            return Ok(cur);
        }
        let Some(rem) = cur.checked_sub(total_isk_cost) else {
            return Err(BridgeRpcError {
                code: "InsufficientFunds".into(),
                message: "Not enough ISK for corporation LP store purchase".into(),
                client_error: None,
            });
        };
        corp_mut.set_division_balance(1, rem);
        rem
    } else {
        let Some(ch_mut) = snap.characters.get_mut(&plan.char_id) else {
            return Err(BridgeRpcError {
                code: "CharacterNotFound".into(),
                message: format!("Character {} not found", plan.char_id),
                client_error: None,
            });
        };
        if total_isk_cost.0 == 0 {
            return Ok(ch_mut.balance);
        }
        let Some(rem) = ch_mut.balance.checked_sub(total_isk_cost) else {
            return Err(BridgeRpcError {
                code: "InsufficientFunds".into(),
                message: format!(
                    "Not enough ISK for LP store purchase (required {:.2}, available {:.2})",
                    total_isk_cost.to_wire_f64(),
                    ch_mut.balance.to_wire_f64()
                ),
                client_error: None,
            });
        };
        ch_mut.balance = rem;
        rem
    };

    let (owner_id, reason) = if plan.is_corp_take {
        (
            plan.player_corp_id,
            format!(
                "Corporation LP store purchase: offer {} ({}x type {}) by char {}",
                plan.offer.offer_id,
                plan.costs.total_items_qty,
                plan.offer.type_id,
                plan.char_id
            ),
        )
    } else {
        (
            plan.char_id,
            format!(
                "LP store purchase: offer {} ({}x type {})",
                plan.offer.offer_id, plan.costs.total_items_qty, plan.offer.type_id
            ),
        )
    };
    snap.append_journal_entry(JournalEntryInput {
        owner_id,
        entry_type: "LPStorePurchase",
        amount: debit_amount,
        balance_after: ba,
        reason,
        meta: JournalMeta::new(
            ref_types::MARKET_TRANSACTION,
            owner_id,
            plan.offer.corp_id,
            plan.now_unix,
        )
        .with_context(JournalContext::Type, i64::from(plan.offer.type_id))
        .with_account_key(ACCOUNTING_KEY_CASH),
    });
    Ok(ba)
}

fn deliver_take_offer_items(
    snap: &mut eve_db::WorldStateSnapshot,
    plan: &TakeOfferPlan<'_>,
) -> Result<(i64, i32), BridgeRpcError> {
    let final_owner_id = if plan.is_corp_take {
        plan.player_corp_id
    } else {
        plan.char_id
    };
    let final_flag = if plan.is_corp_take {
        eve_db::types::InventoryFlag::CorpDeliveries
    } else {
        plan.delivery_flag
    };
    // Blueprint offers always mint licensed BPCs, never infinite-run BPOs.
    if plan.costs.is_blueprint {
        let bpc_runs = plan.offer.quantity.max(1);
        let mut first_id = 0_i64;
        for _ in 0..plan.qty_i32 {
            let granted = crate::domain::items::grant_item_in_snap(
                None,
                snap,
                None,
                crate::domain::items::GrantItemRequest::explicit(
                    final_owner_id,
                    plan.delivery_loc_id,
                    final_flag,
                    plan.offer.type_id,
                    1,
                )
                .with_singleton(true)
                .with_blueprint_copy(Some(bpc_runs)),
            )
            .map_err(crate::services::domain_err_to_rpc)?;
            if first_id == 0 {
                first_id = granted.item.item_id;
            }
        }
        Ok((first_id, plan.qty_i32))
    } else {
        let granted = crate::domain::items::grant_item_in_snap(
            None,
            snap,
            None,
            crate::domain::items::GrantItemRequest::explicit(
                final_owner_id,
                plan.delivery_loc_id,
                final_flag,
                plan.offer.type_id,
                plan.costs.total_items_qty,
            ),
        )
        .map_err(crate::services::domain_err_to_rpc)?;
        Ok((granted.item.item_id, plan.costs.total_items_qty))
    }
}

fn take_offer_in_snapshot(
    ctx: &ServerContext,
    snap: &mut eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    parsed: &TakeOfferArgs,
    is_corp_take: bool,
    now_unix: u64,
) -> Result<TakeOfferOutcome, BridgeRpcError> {
    let Some(ch) = snap.characters.get(&char_id).cloned() else {
        return Err(BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character {char_id} not found"),
            client_error: None,
        });
    };
    let (delivery_loc_id, offer, costs) = resolve_take_offer_and_costs(ctx, snap, &ch, parsed)?;
    validate_take_offer_standings(ctx, snap, &ch, char_id, &offer, is_corp_take)?;
    if costs.is_blueprint && parsed.qty_i32 > 1_000 {
        return Err(BridgeRpcError::invalid_quantity(
            "Blueprint LP store purchases are capped at 1,000 copies per transaction",
        ));
    }

    let corp_access = if is_corp_take {
        Some(check_corp_lp_role(
            snap,
            session,
            char_id,
            ch.corporation_id,
            now_unix,
        )?)
    } else {
        None
    };

    let plan = TakeOfferPlan {
        char_id,
        player_corp_id: ch.corporation_id,
        active_ship_id: ch.active_ship_id,
        session_ship_id: session.ship_id,
        delivery_loc_id,
        delivery_flag: InventoryFlag::Hangar,
        offer: &offer,
        qty_i32: parsed.qty_i32,
        costs,
        is_corp_take,
        corp_access,
        now_unix,
    };

    let unlocked_tradein_ids_per_req = collect_eligible_tradein_stacks(snap, &plan)?;
    let (rem_lp, lp_before) = debit_take_offer_lp_and_ak(ctx, snap, &ch, &plan)?;
    consume_tradein_stacks(snap, &plan, unlocked_tradein_ids_per_req)?;
    let bal_after = debit_take_offer_isk_and_journal(snap, &plan)?;
    let (item_id, qty_delivered) = deliver_take_offer_items(snap, &plan)?;

    Ok(TakeOfferOutcome {
        offer_id: offer.offer_id,
        offer_corp_id: offer.corp_id,
        item_id,
        type_id: offer.type_id,
        qty_delivered,
        rem_lp,
        bal_after,
        lp_before,
        player_corp_id: ch.corporation_id,
        total_ak_cost: costs.total_ak_cost,
    })
}

fn notify_take_offer_completed(
    ctx: &ServerContext,
    char_id: i64,
    is_corp_take: bool,
    outcome: &TakeOfferOutcome,
) {
    if !is_corp_take
        && outcome.offer_corp_id == crate::services::lp_store_catalog::PARAGON_CORP_ID
    {
        if let Some((ship_type_id, cosmetic_type)) =
            crate::services::quasar_cosmetics_live::ship_emblem_license_spec(
                &ctx.sde,
                outcome.type_id,
            )
        {
            let is_alliance = cosmetic_type == 2;
            crate::services::quasar_auth_user::with_identity_store(&ctx.db, |guard| {
                let map = if is_alliance {
                    &mut guard.char_alliance_logo_ships
                } else {
                    &mut guard.char_corp_logo_ships
                };
                let ships = map.entry(char_id.max(0) as u64).or_default();
                if !ships.contains(&u64::from(ship_type_id)) {
                    ships.push(u64::from(ship_type_id));
                }
            });
            let ident = crate::services::quasar_entitlement_membership::encode_logo_identifier(
                char_id.max(0) as u64,
                u64::from(ship_type_id),
            );
            let pkg = if is_alliance {
                "eve_public.entitlement.character.ship.alliancelogo"
            } else {
                "eve_public.entitlement.character.ship.corplogo"
            };
            if let Some(any) = crate::quasar_gateway::pb_to_any_or_log(
                "lp_store.logo_granted_notice",
                eve_proto::pb::message(&format!("{pkg}.GrantedNotice"))
                    .set_raw_message("entitlement", ident),
            ) {
                let _ = ctx.quasar_gateway.publish_notice_isolated(
                    crate::quasar_gateway::NoticeScope::Character(char_id as u32),
                    "lp_store.logo_granted_notice",
                    any,
                    ctx.now_unix(),
                );
            }
        }
    }
    if is_corp_take {
        ctx.emit_typed(
            crate::router::NotificationTarget::Corporation(outcome.player_corp_id),
            crate::router::notify_registry::OnCorpLPChange {
                reason: "take_offer".into(),
                issuer_corp_id: outcome.offer_corp_id,
            },
        );
    } else {
        crate::quasar_gateway::isolate_side_effect("lp_store.career_spend_lp", || {
            crate::services::quasar_career_goals::record_lp_career_event(
                ctx,
                char_id,
                true,
                outcome.lp_before.saturating_sub(outcome.rem_lp),
            );
        });
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnLPChange {
                change_type: "take_offer".into(),
                issuer_corp_id: outcome.offer_corp_id,
                lp_before: outcome.lp_before,
                lp_after: outcome.rem_lp,
            },
        );
    }
    if outcome.total_ak_cost > 0 {
        crate::services::notify_emitters_tournaments_anomalies::emit_analysis_kredits_change(
            ctx, char_id,
        );
    }
}

fn handle_take_offer(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    is_corp_take: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let parsed = match parse_take_offer_args(args) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let now_unix = ctx.now_unix();
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        take_offer_in_snapshot(ctx, snap, session, char_id, &parsed, is_corp_take, now_unix)
    });
    match res {
        Ok(outcome) => {
            notify_take_offer_completed(ctx, char_id, is_corp_take, &outcome);
            Some(Ok(PyRep::keyval([
                ("offerID", PyRep::Integer(outcome.offer_id)),
                ("corpID", PyRep::Integer(outcome.offer_corp_id)),
                ("deliveredItemID", PyRep::Integer(outcome.item_id)),
                ("deliveredTypeID", PyRep::Integer(outcome.type_id as i64)),
                ("quantity", PyRep::Integer(outcome.qty_delivered as i64)),
                ("remainingLP", PyRep::Integer(outcome.rem_lp)),
                ("balanceAfterISK", PyRep::Real(outcome.bal_after.to_wire_f64())),
            ])))
        }
        Err(e) => Some(Err(e)),
    }
}

fn handle_get_character_lp_balances(
    ctx: &ServerContext,
    session: &SessionState,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    let rows = ctx.db.with_snapshot(|snap| {
        let Some(ch) = snap.characters.get(&char_id) else {
            return Vec::new();
        };
        let mut entries: Vec<(i64, i64)> =
            ch.loyalty_points.iter().map(|(&c, &lp)| (c, lp)).collect();
        entries.sort_by_key(|&(c, _)| c);
        entries
            .into_iter()
            .map(|(corp_id, lp)| PyRep::Tuple(vec![PyRep::Integer(corp_id), PyRep::Integer(lp)]))
            .collect()
    });

    Some(Ok(PyRep::List(rows)))
}

fn handle_transfer_lp(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    is_from_corp: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let method_name = if is_from_corp {
        "TransferLPFromMyCorpWalletToOtherCorp"
    } else {
        "TransferLPFromMyWalletToOtherCorp"
    };
    let rpc = RpcArgs::positional(args);
    let target_corp_id = match rpc.req_positive_i64(0, "targetCorpID") {
        Ok(v) => v,
        Err(_) => {
            return Some(Err(BridgeRpcError {
                code: "InvalidTargetCorp".into(),
                message: format!("{method_name} requires targetCorpID"),
                client_error: None,
            }));
        }
    };
    let npc_corp_id = match rpc.req_positive_i64(1, "npcCorpID") {
        Ok(v) => v,
        Err(_) => {
            return Some(Err(BridgeRpcError {
                code: "InvalidCorpID".into(),
                message: format!("{method_name} requires a positive LP issuer npcCorpID"),
                client_error: None,
            }));
        }
    };
    let amount = match rpc.req_i64(2, "amount") {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if amount <= 0 {
        return Some(Err(BridgeRpcError {
            code: "InvalidLPAmount".into(),
            message: "LP transfer amount must be positive".into(),
            client_error: None,
        }));
    }
    let now_unix = ctx.now_unix();
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(ch) = snap.characters.get(&char_id).cloned() else {
            return Err(BridgeRpcError {
                code: "CharacterNotFound".into(),
                message: format!("Character {char_id} not found"),
                client_error: None,
            });
        };
        let target_exists = snap.corporations.contains_key(&target_corp_id)
            || ctx.sde.npc_corporations.contains_key(&target_corp_id);
        if !target_exists {
            return Err(BridgeRpcError {
                code: "CorporationNotFound".into(),
                message: format!("Target corporation {target_corp_id} does not exist"),
                client_error: None,
            });
        }
        if is_from_corp && target_corp_id == ch.corporation_id {
            return Err(BridgeRpcError {
                code: "InvalidTargetCorp".into(),
                message: "Cannot transfer corporation LP to the same corporation".into(),
                client_error: None,
            });
        }
        let (sender_remaining, lp_before) = if is_from_corp {
            let sender_corp_id = ch.corporation_id;
            check_corp_lp_role(snap, session, char_id, sender_corp_id, now_unix)?;
            let mut sender_bals = load_corp_lp_balances(snap, sender_corp_id);
            let cur = sender_bals.get(&npc_corp_id).copied().unwrap_or(0);
            if cur < amount {
                return Err(BridgeRpcError {
                    code: "InsufficientLoyaltyPoints".into(),
                    message: format!(
                        "Corporation {sender_corp_id} has {cur} LP with {npc_corp_id}, cannot transfer {amount}"
                    ),
                    client_error: None,
                });
            }
            let rem = cur - amount;
            sender_bals.insert(npc_corp_id, rem);
            save_corp_lp_balances(snap, sender_corp_id, &sender_bals);
            (rem, cur)
        } else {
            let cur = ch.loyalty_points.get(&npc_corp_id).copied().unwrap_or(0);
            if cur < amount {
                return Err(BridgeRpcError {
                    code: "InsufficientLoyaltyPoints".into(),
                    message: format!(
                        "Character {char_id} has {cur} LP with {npc_corp_id}, cannot transfer {amount}"
                    ),
                    client_error: None,
                });
            }
            let rem = cur - amount;
            if let Some(ch_mut) = snap.characters.get_mut(&char_id) {
                ch_mut.loyalty_points.insert(npc_corp_id, rem);
            }
            (rem, cur)
        };

        let mut dest_bals = load_corp_lp_balances(snap, target_corp_id);
        let new_dest = dest_bals.get(&npc_corp_id).copied().unwrap_or(0).saturating_add(amount);
        dest_bals.insert(npc_corp_id, new_dest);
        save_corp_lp_balances(snap, target_corp_id, &dest_bals);

        let (lp_log_owner_id, lp_log_reason) = if is_from_corp {
            (
                ch.corporation_id,
                format!(
                    "Corporation {} transferred {amount} LP to corporation {target_corp_id} (by char {char_id})",
                    ch.corporation_id
                ),
            )
        } else {
            (
                char_id,
                format!("Transferred {amount} LP to corporation {target_corp_id}"),
            )
        };
        record_lp_reward_log(
            snap,
            lp_log_owner_id,
            npc_corp_id,
            -amount,
            lp_log_reason,
            now_unix,
        );
        Ok((sender_remaining, new_dest, lp_before, ch.corporation_id))
    });

    match res {
        Ok((sender_rem, dest_lp, lp_before, sender_corp_id)) => {
            if is_from_corp {
                ctx.emit_typed(
                    crate::router::NotificationTarget::Corporation(sender_corp_id),
                    crate::router::notify_registry::OnCorpLPChange {
                        reason: "transfer".into(),
                        issuer_corp_id: npc_corp_id,
                    },
                );
            } else {
                ctx.emit_typed(
                    crate::router::NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnLPChange {
                        change_type: "transfer".into(),
                        issuer_corp_id: npc_corp_id,
                        lp_before,
                        lp_after: sender_rem,
                    },
                );
            }
            ctx.emit_typed(
                crate::router::NotificationTarget::Corporation(target_corp_id),
                crate::router::notify_registry::OnCorpLPChange {
                    reason: "transfer".into(),
                    issuer_corp_id: npc_corp_id,
                },
            );
            Some(Ok(PyRep::keyval([
                ("targetCorpID", PyRep::Integer(target_corp_id)),
                ("npcCorpID", PyRep::Integer(npc_corp_id)),
                ("transferredLP", PyRep::Integer(amount)),
                ("senderRemainingLP", PyRep::Integer(sender_rem)),
                ("targetCorpLPBalance", PyRep::Integer(dest_lp)),
            ])))
        }
        Err(e) => Some(Err(e)),
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub const RPCS: &[RpcEntry] = &[
    rpc_entry("LPStoreMgr", "GetAvailableOffersFromCorp", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPStoreMgr", "TakeOfferForCharacter", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPStoreMgr", "TakeOfferForCorporation", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPStoreMgr", "ExchangeConcordLP", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPSvc", "GetAllMyCharacterWalletLPBalances", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPSvc", "GetAllMyCorporationWalletLPBalances", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPSvc", "TransferLPFromMyWalletToOtherCorp", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPSvc", "TransferLPFromMyCorpWalletToOtherCorp", RpcDispatchHandler::Sync(handle)),
    rpc_entry("LPSvc", "ExchangeConcordLP", RpcDispatchHandler::Sync(handle)),
    rpc_entry("rewardMgr", "GetRewardLPLogs", RpcDispatchHandler::Sync(handle)),
    rpc_entry("rewardMgr", "GetDelayedRewardsByGroupIDs", RpcDispatchHandler::Sync(handle)),
    rpc_entry("RWManager", "solarsystem_contains_rw_instances", RpcDispatchHandler::Sync(handle)),
    rpc_entry("RWManager", "get_closest_rw_stations", RpcDispatchHandler::Sync(handle)),
];

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        // parity: rpc:LPStoreMgr.GetAvailableOffersFromCorp
        ("LPStoreMgr", "GetAvailableOffersFromCorp") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Some(dock_id) = session.station_id.or(session.structure_id) {
                if !is_structure_id(dock_id)
                    && !crate::services::station_structure::npc_station_offers_service(&ctx.sde, dock_id, 25)
                {
                    return Some(Err(BridgeRpcError {
                        code: "StationServiceUnavailable".into(),
                        message: format!("Station {dock_id} does not offer LP store"),
                        client_error: None,
                    }));
                }
            }
            let station_corp = session
                .station_id
                .and_then(|sid| ctx.sde.stations.get(&sid).map(|st| st.owner_corporation_id));
            let corp_id_arg = args.first().and_then(|a| a.as_i64());
            let default_corp = 1_000_035; // Caldari Navy
            let target_corp = corp_id_arg.or(station_corp).unwrap_or(default_corp);

            let matching =
                ctx.db.with_snapshot(|snap| get_corp_lp_offers_with_sde(&ctx.sde, snap, target_corp));

            let list = matching.iter().map(offer_to_pyrep).collect::<Vec<_>>();
            Some(Ok(PyRep::List(list)))
        }

        // parity: rpc:LPStoreMgr.TakeOfferForCharacter
        ("LPStoreMgr", "TakeOfferForCharacter") => handle_take_offer(ctx, session, args, false),
        // parity: rpc:LPStoreMgr.TakeOfferForCorporation
        ("LPStoreMgr", "TakeOfferForCorporation") => handle_take_offer(ctx, session, args, true),

        ("LPSvc", "GetAllMyCharacterWalletLPBalances") => handle_get_character_lp_balances(ctx, session),

        ("LPSvc", "GetAllMyCorporationWalletLPBalances") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let target_corp_id = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
            let res = ctx.db.with_snapshot(|snap| {
                let char_corp_id = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .or(session.corporation_id)
                    .unwrap_or(1_000_009);
                if let Some(req_corp_id) = target_corp_id {
                    if req_corp_id != char_corp_id && session.corporation_id != Some(req_corp_id) {
                        return Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::CrpAccessDenied));
                    }
                }
                let corp_id = target_corp_id.unwrap_or(char_corp_id);
                let allowed_view_roles = eve_db::corp_roles::ROLE_DIRECTOR
                    | eve_db::corp_roles::ROLE_ACCOUNTANT
                    | eve_db::corp_roles::ROLE_JUNIOR_ACCOUNTANT
                    | eve_db::corp_roles::ROLE_BRAND_MANAGER;
                let (is_ceo, roles) = snap.effective_corp_roles_at_db(
                    corp_id,
                    char_id,
                    None,
                    ctx.now_unix(),
                );
                if !is_ceo && (roles & allowed_view_roles) == 0 {
                    return Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::CrpAccessDenied));
                }
                let balances = load_corp_lp_balances(snap, corp_id);
                let mut entries: Vec<(i64, i64)> = balances.into_iter().collect();
                entries.sort_by_key(|&(c, _)| c);
                Ok(entries
                    .into_iter()
                    .map(|(npc_corp_id, lp)| {
                        PyRep::Tuple(vec![PyRep::Integer(npc_corp_id), PyRep::Integer(lp)])
                    })
                    .collect::<Vec<_>>())
            });
            Some(res.map(PyRep::List))
        }

        ("LPSvc", "TransferLPFromMyWalletToOtherCorp") => handle_transfer_lp(ctx, session, args, false),
        ("LPSvc", "TransferLPFromMyCorpWalletToOtherCorp") => handle_transfer_lp(ctx, session, args, true),

        ("LPStoreMgr", "ExchangeConcordLP") | ("LPSvc", "ExchangeConcordLP") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(target_corp_id) = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidTargetCorp".into(),
                    message: "ExchangeConcordLP requires a valid target NPC corpID".into(),
                    client_error: None,
                }));
            };
            if target_corp_id == CONCORD_CORP_ID
                || matches!(target_corp_id, 1_000_179..=1_000_182 | 1_000_139 | 1_000_159)
            {
                return Some(Err(BridgeRpcError {
                    code: "InvalidTargetCorp".into(),
                    message: "Cannot exchange CONCORD LP into CONCORD, Factional Warfare militia, Food Relief, or The Sanctuary LP".into(),
                    client_error: None,
                }));
            }
            let Some(npc_corp) = ctx.sde.npc_corporations.get(&target_corp_id) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidTargetCorp".into(),
                    message: format!("Target corporation {target_corp_id} is not a valid NPC corporation"),
                    client_error: None,
                }));
            };
            let Some(faction_id) = npc_corp.faction_id else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidTargetCorp".into(),
                    message: format!("Target NPC corporation {target_corp_id} has no eligible faction"),
                    client_error: None,
                }));
            };
            // DERIVED: Published CONCORD LP conversion rates (`Loyalty_Points.md:78-81`):
            // - 1 : 0.8 for Empire corporations (Amarr, Caldari, Gallente, Minmatar, Ammatar, Khanid)
            // - 1 : 0.4 for non-pirate, non-empire corporations (Syndicate, ORE, Thukker, Sisters of EVE excl. Food Relief/Sanctuary, SoCT, non-CONCORD Assembly)
            // - Pirate factions (including Mordu's Legion 500_018) and FW militia do not accept CONCORD LP
            let conversion_rate = match faction_id {
                500_001..=500_004 | 500_007 | 500_008 => 0.8_f64,
                500_006 | 500_009 | 500_014 | 500_015 | 500_016 | 500_017 => 0.4_f64,
                _ => {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidTargetCorp".into(),
                        message: format!(
                            "NPC corporation {target_corp_id} (faction {faction_id}) does not accept CONCORD LP conversion"
                        ),
                        client_error: None,
                    }));
                }
            };
            let rpc = RpcArgs::positional(args);
            let concord_amount = match rpc.req_i64(1, "amount") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if concord_amount <= 0 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLPAmount".into(),
                    message: "CONCORD LP exchange amount must be positive".into(),
                    client_error: None,
                }));
            }
            let converted_lp = ((concord_amount as f64) * conversion_rate).floor() as i64;
            if converted_lp <= 0 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLPAmount".into(),
                    message: "CONCORD LP amount too small to yield positive target LP".into(),
                    client_error: None,
                }));
            }
            let session_station_id = session.station_id;
            let session_structure_id = session.structure_id;
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let Some(ch) = snap.characters.get_mut(&char_id) else {
                    return Err(BridgeRpcError {
                        code: "CharacterNotFound".into(),
                        message: format!("Character {char_id} not found"),
                        client_error: None,
                    });
                };
                let docked_station_id = session_station_id.or(ch.station_id);
                if docked_station_id.is_none() || session_structure_id.is_some() {
                    return Err(BridgeRpcError {
                        code: "MustBeDockedInStation".into(),
                        message: "Must be docked in an NPC station to exchange CONCORD LP".into(),
                        client_error: None,
                    });
                }
                let existing_target_lp = ch.loyalty_points.get(&target_corp_id).copied().unwrap_or(0);
                if existing_target_lp <= 0 {
                    return Err(BridgeRpcError {
                        code: "NoExistingTargetCorpLP".into(),
                        message: format!(
                            "Character {char_id} must already hold LP with corporation {target_corp_id} to exchange CONCORD LP"
                        ),
                        client_error: None,
                    });
                }
                let cur_concord = ch.loyalty_points.get(&CONCORD_CORP_ID).copied().unwrap_or(0);
                if cur_concord < concord_amount {
                    return Err(BridgeRpcError {
                        code: "InsufficientLoyaltyPoints".into(),
                        message: format!(
                            "Insufficient CONCORD LP (required {concord_amount}, available {cur_concord})"
                        ),
                        client_error: None,
                    });
                }
                let rem_concord = cur_concord - concord_amount;
                ch.loyalty_points.insert(CONCORD_CORP_ID, rem_concord);
                let new_target = ch
                    .loyalty_points
                    .get(&target_corp_id)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(converted_lp);
                ch.loyalty_points.insert(target_corp_id, new_target);
                record_lp_reward_log(
                    snap,
                    char_id,
                    target_corp_id,
                    converted_lp,
                    format!("CONCORD LP exchange ({concord_amount} CONCORD LP -> {converted_lp} LP)"),
                    now_unix,
                );
                Ok((rem_concord, new_target))
            });

            match res {
                Ok((rem_concord, new_target)) => Some(Ok(PyRep::keyval([
                    ("targetCorpID", PyRep::Integer(target_corp_id)),
                    ("concordLPSpent", PyRep::Integer(concord_amount)),
                    ("conversionRate", PyRep::Real(conversion_rate)),
                    ("convertedLP", PyRep::Integer(converted_lp)),
                    ("remainingConcordLP", PyRep::Integer(rem_concord)),
                    ("newTargetCorpLP", PyRep::Integer(new_target)),
                ]))),
                Err(e) => Some(Err(e)),
            }
        }

        ("rewardMgr", "GetRewardLPLogs") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let logs = ctx.db.with_snapshot(|snap| {
                let entries: Vec<LpRewardLogEntry> = snap
                    .char_lp_logs
                    .get(&char_id)
                    .cloned()
                    .unwrap_or_default();
                entries
                    .into_iter()
                    .map(|e| {
                        let ft = (e.timestamp_unix as i64 + 11_644_473_600) * 10_000_000;
                        PyRep::keyval([
                            ("logID", PyRep::Integer(e.log_id)),
                            ("corpID", PyRep::Integer(e.corp_id)),
                            ("amount", PyRep::Integer(e.amount)),
                            ("loyaltyPoints", PyRep::Integer(e.amount)),
                            ("reason", PyRep::String(e.reason)),
                            ("timestamp", PyRep::Integer(e.timestamp_unix as i64)),
                            ("date", PyRep::Integer(ft)),
                            ("eventTypeID", PyRep::Integer(1)),
                            ("rewardMessageKey", PyRep::Integer(1)),
                            ("solarSystemID", PyRep::Integer(30_000_142)),
                            ("taleID", PyRep::Integer(1)),
                        ])
                    })
                    .collect::<Vec<_>>()
            });
            Some(Ok(PyRep::List(logs)))
        }

        // parity: rpc:rewardMgr.GetDelayedRewardsByGroupIDs
        ("rewardMgr", "GetDelayedRewardsByGroupIDs") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let group_ids: Vec<i64> = match args.first() {
                Some(PyRep::List(items)) | Some(PyRep::Tuple(items)) => {
                    items.iter().filter_map(|v| v.as_i64()).collect()
                }
                Some(PyRep::Integer(id)) => vec![*id],
                _ => {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidArguments".into(),
                        message: "rewardMgr.GetDelayedRewardsByGroupIDs requires a list of rewardGroupIDs".into(),
                        client_error: None,
                    }));
                }
            };
            let (lp_logs, blob_rewards) = ctx.db.with_snapshot(|snap| {
                let logs: Vec<LpRewardLogEntry> = snap.char_lp_logs.get(&char_id).cloned().unwrap_or_default();
                let blobs = snap
                    .fleet_and_social_ops
                    .delayed_rewards
                    .get(&char_id)
                    .cloned()
                    .unwrap_or_default();
                (logs, blobs)
            });
            let inc_logs = crate::services::pve_special_sites::with_pve_special_reg(ctx, |reg| {
                reg.incursion_lp_logs.get(&char_id).cloned().unwrap_or_default()
            });
            let mut by_group = Vec::with_capacity(group_ids.len());
            for gid in group_ids {
                let mut rewards = Vec::new();
                for e in &lp_logs {
                    if e.corp_id == gid || e.log_id == gid {
                        rewards.push(PyRep::keyval([
                            ("rewardGroupID", PyRep::Integer(gid)),
                            ("logID", PyRep::Integer(e.log_id)),
                            ("corpID", PyRep::Integer(e.corp_id)),
                            ("rewardQuantity", PyRep::Integer(e.amount)),
                            ("amount", PyRep::Integer(e.amount)),
                            ("loyaltyPoints", PyRep::Integer(e.amount)),
                            ("reason", PyRep::String(e.reason.clone())),
                            ("timestamp", PyRep::Integer(e.timestamp_unix as i64)),
                        ]));
                    }
                }
                for inc in &inc_logs {
                    if inc.constellation_id as i64 == gid
                        || inc.solar_system_id as i64 == gid
                        || inc.log_id == gid
                    {
                        rewards.push(PyRep::keyval([
                            ("rewardGroupID", PyRep::Integer(gid)),
                            ("logID", PyRep::Integer(inc.log_id)),
                            ("constellationID", PyRep::Integer(inc.constellation_id as i64)),
                            ("solarSystemID", PyRep::Integer(inc.solar_system_id as i64)),
                            ("rewardQuantity", PyRep::Integer(inc.concord_lp_earned)),
                            ("amount", PyRep::Integer(inc.isk_earned)),
                            ("loyaltyPoints", PyRep::Integer(inc.concord_lp_earned)),
                            ("reason", PyRep::String(format!("Incursion {} ({})", inc.tier, inc.site_id))),
                            ("timestamp", PyRep::Integer(inc.timestamp_filetime)),
                        ]));
                    }
                }
                if let Some(items) = blob_rewards.get(&gid.to_string()) {
                    for item in items {
                        let isk = item.get("isk").and_then(|v| v.as_i64()).unwrap_or(0);
                        let lp = item.get("lp").and_then(|v| v.as_i64()).unwrap_or(0);
                        rewards.push(PyRep::keyval([
                            ("rewardGroupID", PyRep::Integer(gid)),
                            ("rewardQuantity", PyRep::Integer(lp)),
                            ("amount", PyRep::Integer(isk)),
                            ("loyaltyPoints", PyRep::Integer(lp)),
                            ("isk", PyRep::Integer(isk)),
                            ("lp", PyRep::Integer(lp)),
                        ]));
                    }
                }
                by_group.push((PyRep::Integer(gid), PyRep::List(rewards)));
            }
            Some(Ok(PyRep::Dict(by_group)))
        }
        // Resource Wars (`RWManager`): retired in live EVE Online (2020), queried by V24 `lpStoreSvc` / `rwService`.
        // Return authentic empty/no-RW-sites responses so LP Store and station service UI open cleanly.
        // parity: rpc:RWManager.solarsystem_contains_rw_instances
        ("RWManager", "solarsystem_contains_rw_instances") => {
            if let Err(e) = ServerContext::require_character(session) {
                return Some(Err(e));
            }
            Some(Ok(PyRep::Bool(false)))
        }
        ("RWManager", "get_closest_rw_stations") => {
            if let Err(e) = ServerContext::require_character(session) {
                return Some(Err(e));
            }
            Some(Ok(PyRep::Dict(Vec::new())))
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "lp_store_tests.rs"]
mod lp_store_tests;

#[cfg(test)]
#[path = "lp_store_edges2_tests.rs"]
mod lp_store_edges2_tests;

#[cfg(test)]
mod r5_lp_policy_tests {
    use super::*;
    use crate::services::combat_crimewatch::combat_fighters::combat_fighters_tests::{
        make_fighter_ctx_and_session, make_fighter_item,
    };
    use eve_db::{CorporationRecord, InventoryFlag, IskCents};
    use std::collections::HashMap;

    #[test]
    fn lp_take_offer_prefilter_and_consume_share_exact_policy_for_dynamic_attrs() {
        let (ctx, mut session, char_id, _ship_id, _sys_id) = make_fighter_ctx_and_session();
        let kw = HashMap::new();
        let station_id = 60_003_760_i64;
        let player_corp = 98_050_001_i64;
        let npc_corp = 1_000_035_i64;
        session.station_id = Some(station_id);
        session.corporation_id = Some(player_corp);

        let damaged_id = 905_001_i64;
        let mutated_id = 905_002_i64;
        let bpc_id = 905_003_i64;
        let courier_id = 905_004_i64;
        let clean_id = 905_005_i64;

        ctx.db.with_mut_snapshot(|snap| {
            register_lp_store_offer(
                snap,
                LPOffer {
                    offer_id: 777_501,
                    corp_id: npc_corp,
                    type_id: 34,
                    quantity: 100,
                    lp_cost: 500,
                    isk_cost: IskCents::from_isk(1_000),
                    ak_cost: 0,
                    req_items: vec![(35, 10)],
                    min_standing: Some(1.0),
                },
            );
            if let Some(c) = snap.characters.get_mut(&char_id) {
                c.corporation_id = player_corp;
                c.station_id = Some(station_id);
                c.balance = IskCents::from_isk(1_000_000);
                c.loyalty_points.insert(npc_corp, 5_000);
                c.standings.insert(npc_corp, 5.0);
            }
            let mut corp = CorporationRecord::default();
            corp.corporation_id = player_corp;
            corp.name = "LP Policy Corp".into();
            corp.ticker = "LPPC".into();
            corp.ceo_id = char_id;
            snap.corporations.insert(player_corp, corp);
            snap.items
                .retain(|_, it| !(it.owner_id == char_id && it.type_id == 35));

            let mut damaged = make_fighter_item(damaged_id, 35, char_id, station_id, InventoryFlag::Hangar, 10);
            damaged.dynamic_attributes.insert(3, 0.0);
            snap.items.insert(damaged_id, damaged);

            let mut mutated = make_fighter_item(mutated_id, 35, char_id, station_id, InventoryFlag::Hangar, 10);
            mutated.dynamic_attributes.insert(9, 1.5);
            mutated.source_mutaplasmid_id = Some(47_812);
            snap.items.insert(mutated_id, mutated);

            let mut bpc = make_fighter_item(bpc_id, 35, char_id, station_id, InventoryFlag::Hangar, 10);
            bpc.is_blueprint_copy = true;
            snap.items.insert(bpc_id, bpc);

            let courier = make_fighter_item(courier_id, 35, char_id, station_id, InventoryFlag::Hangar, 10);
            snap.items.insert(courier_id, courier);
            snap.item_custom_names
                .insert(courier_id, "courier_cargo:777".into());
        });

        let err = handle(
            &ctx,
            &mut session,
            "LPStoreMgr",
            "TakeOfferForCharacter",
            &[PyRep::Integer(npc_corp), PyRep::Integer(777_501), PyRep::Integer(1)],
            &kw,
        )
        .expect("handled")
        .unwrap_err();
        assert_eq!(err.code, "MissingRequiredItems");
        ctx.db.with_snapshot(|snap| {
            for id in [damaged_id, mutated_id, bpc_id, courier_id] {
                assert_eq!(snap.items[&id].quantity, 10);
            }
            assert_eq!(snap.characters[&char_id].loyalty_points.get(&npc_corp), Some(&5_000));
        });

        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                clean_id,
                make_fighter_item(clean_id, 35, char_id, station_id, InventoryFlag::Hangar, 10),
            );
        });
        let ok = handle(
            &ctx,
            &mut session,
            "LPStoreMgr",
            "TakeOfferForCharacter",
            &[PyRep::Integer(npc_corp), PyRep::Integer(777_501), PyRep::Integer(1)],
            &kw,
        )
        .expect("handled")
        .expect("clean stack fulfills offer");
        assert!(ok.dict_get("deliveredItemID").is_some());
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.items.contains_key(&clean_id));
            for id in [damaged_id, mutated_id, bpc_id, courier_id] {
                assert_eq!(snap.items[&id].quantity, 10);
            }
        });
    }
}
