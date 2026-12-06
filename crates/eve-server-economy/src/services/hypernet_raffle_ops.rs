//! `hypernet_raffle_ops` — HyperNet Relay (`raffleProxy`) Service Handlers.
//!
//! Implements `feat:wallet.hypernet-relay`, `feat:wallet.hypernet-hypercore-sizing-expiry`,
//! `rpc:raffleProxy.CreateRaffle`, `rpc:raffleProxy.BuyRandomTickets`, and
//! `rpc:raffleProxy.GetActiveHistoricPrices` (alongside `BuyTicket`, `AwardItem`, `GetRaffle`,
//! `Grab`, `FilteredGrab`, `GetCreatedParticipated`, `GetMyActiveTickets`, `GetMyRaffleHistory`,
//! `AmIBanned`, and subscription handlers).

// parity: feat:wallet.hypernet-relay, feat:wallet.hypernet-hypercore-sizing-expiry

#![forbid(unsafe_code)]

use crate::router::{NotificationTarget, RpcArgs, ServerContext};
use crate::services::wallet_services_ext::save_json_note;
use eve_db::{InventoryFlag, IskCents};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::TypeId;
use std::collections::{BTreeMap, HashMap};

pub const HYPERCORE_TYPE_ID: TypeId = 52_568;
pub const PLEX_TYPE_ID: TypeId = 44_992;
pub const RAFFLE_VALIDATION_TYPE_LIST_ID: u32 = 133;
pub const RAFFLE_SINGLETON_TYPE_LIST_ID: u32 = 134;
pub const ALLOWED_RAFFLE_SIZES: [u32; 4] = [8, 16, 48, 512];
pub const RAFFLE_DURATION_SECS: u64 = 72 * 3_600;
pub const RAFFLE_SALES_TAX_PERCENT: i64 = 5;
pub const MIN_TOTAL_PRICE_ISK: f64 = 1_000.0;
pub const MAX_TOTAL_PRICE_ISK: f64 = 10_000_000_000_000.0;
pub const LOCAL_DEFAULT_PLEX_PRICE_ISK: f64 = 3_500_000.0;
pub const HYPERNET_TOKEN_FEE_RATIO: f64 = 0.05;


#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RaffleStateRecord {
    pub raffle_id: i64,
    pub creator_id: i64,
    pub station_id: i64,
    pub item_id: i64,
    pub type_id: TypeId,
    pub ticket_count: u32,
    pub ticket_price_cents: i64,
    pub hypercores_used: i32,
    pub created_unix: u64,
    pub expires_unix: u64,
    pub sold_tickets: BTreeMap<u32, i64>,
    pub winning_ticket: Option<u32>,
    pub winner_id: Option<i64>,
    pub item_awarded: bool,
    pub expired: bool,
}

pub(crate) fn raffle_note_id(raffle_id: i64) -> i64 {
    -(7_400_000_000_000_i64.saturating_add(raffle_id.abs()))
}

/// Resolves current PLEX (`type_id = 44992`) reference price in ISK from `market_history`
/// (preferring The Forge `10_000_002`, falling back to any region's latest average), or
/// V24 `raffles/common/const.pyj` `LOCAL_DEFAULT_PLEX_PRICE` (`3_500_000.0`) when absent.
pub fn resolve_hypernet_plex_price(snap: &eve_db::WorldStateSnapshot) -> f64 {
    const THE_FORGE_REGION_ID: u32 = 10_000_002;
    let latest_avg = |records: &[eve_db::MarketHistoryDayRecord]| -> Option<f64> {
        records
            .iter()
            .max_by(|a, b| a.date.cmp(&b.date))
            .map(|r| r.average)
            .filter(|avg| avg.is_finite() && *avg > 0.0)
    };
    if let Some(avg) = snap
        .market_history
        .get(&(THE_FORGE_REGION_ID, PLEX_TYPE_ID))
        .and_then(|recs| latest_avg(recs))
    {
        return avg;
    }
    snap.market_history
        .iter()
        .filter(|((_, tid), _)| *tid == PLEX_TYPE_ID)
        .min_by_key(|((region_id, _), _)| *region_id)
        .and_then(|(_, recs)| latest_avg(recs))
        .unwrap_or(LOCAL_DEFAULT_PLEX_PRICE_ISK)
}

/// Validates total HyperNet raffle price against V24 `raffles/common/const.pyj` bounds
/// (`MIN_TOTAL_PRICE = 1_000.0`, `MAX_TOTAL_PRICE = 10_000_000_000_000.0`).
pub fn validate_raffle_total_price(total_price_isk: f64) -> Result<(), BridgeRpcError> {
    if !total_price_isk.is_finite()
        || total_price_isk < MIN_TOTAL_PRICE_ISK
        || total_price_isk > MAX_TOTAL_PRICE_ISK
    {
        return Err(BridgeRpcError::new(
            "InvalidTicketPrice",
            format!(
                "HyperNet total raffle price must be between {MIN_TOTAL_PRICE_ISK:.0} and {MAX_TOTAL_PRICE_ISK:.0} ISK"
            ),
        ));
    }
    Ok(())
}

/// Validates item eligibility for HyperNet raffling against V24 `raffles/common/const.pyj`
/// `VALIDATION_TYPE_LIST_ID` (`133`, `RaffleTypeValidation`) and `ALLOWED_SINGLETON_TYPE_LIST_ID`
/// (`134`, `RaffleSingletonValidation`).
pub fn validate_raffle_item_for_hypernet(
    ctx: &ServerContext,
    item: &eve_db::InventoryItemRecord,
) -> Result<(), BridgeRpcError> {
    if item.type_id == HYPERCORE_TYPE_ID || item.type_id == PLEX_TYPE_ID {
        return Err(BridgeRpcError::new(
            "InvalidRaffleItem",
            "HyperCores and PLEX cannot be raffled on the HyperNet Relay",
        ));
    }
    if let Some(ty) = ctx.sde.types.get(&item.type_id) {
        if !ty.published {
            return Err(BridgeRpcError::new(
                "InvalidRaffleItem",
                "Unpublished types cannot be raffled on the HyperNet Relay",
            ));
        }
        if ctx
            .sde
            .type_lists
            .get(&RAFFLE_VALIDATION_TYPE_LIST_ID)
            .is_some_and(|tl| tl.contains(ty))
        {
            return Err(BridgeRpcError::new(
                "InvalidRaffleItem",
                "Item type is excluded by HyperNet RaffleTypeValidation (type list 133)",
            ));
        }
        if !item.singleton
            && (ctx
                .sde
                .type_lists
                .get(&RAFFLE_SINGLETON_TYPE_LIST_ID)
                .is_some_and(|tl| tl.contains(ty))
                || ty.category_id == 9)
        {
            return Err(BridgeRpcError::new(
                "InvalidRaffleItem",
                "Blueprints and singleton-restricted items must be assembled singletons for HyperNet",
            ));
        }
    } else if !ctx.sde.types.is_empty() {
        return Err(BridgeRpcError::new(
            "InvalidRaffleItem",
            format!("Unknown item type {} cannot be raffled on HyperNet", item.type_id),
        ));
    }
    Ok(())
}

/// Computes required HyperCores (`type_id = 52568`) for a raffle at the given PLEX ISK price
/// using V24 `raffles/common/util.pyj`:
/// `_get_token_price() = max(1, _get_plex_price() / 10)` and
/// `tokens_required(total_price) = max(1, int(total_price / _get_token_price() * BROKERS_FEE))`
/// (`BROKERS_FEE = 0.05`, independent of `ticket_count`).
pub fn compute_required_hypercores_for_plex_price(
    est_value_isk: f64,
    ticket_count: u32,
    plex_price_isk: f64,
) -> Result<i32, BridgeRpcError> {
    if !ALLOWED_RAFFLE_SIZES.contains(&ticket_count) {
        return Err(BridgeRpcError::new(
            "InvalidRaffleTicketCount",
            format!("HyperNet node count {ticket_count} must be one of [8, 16, 48, 512]"),
        ));
    }
    if !est_value_isk.is_finite() || est_value_isk <= 0.0 {
        return Err(BridgeRpcError::new("InvalidRafflePrice", "Estimated raffle value must be positive"));
    }
    let effective_plex_isk = if plex_price_isk.is_finite() && plex_price_isk > 0.0 {
        plex_price_isk
    } else {
        LOCAL_DEFAULT_PLEX_PRICE_ISK
    };
    let token_price_isk = (effective_plex_isk / 10.0).max(1.0);
    let cores = ((est_value_isk / token_price_isk) * HYPERNET_TOKEN_FEE_RATIO)
        .floor()
        .clamp(1.0, i32::MAX as f64) as i32;
    Ok(cores)
}

/// Computes required HyperCores (`type_id = 52568`) using V24 `LOCAL_DEFAULT_PLEX_PRICE` (`3_500_000.0` ISK).
pub fn compute_required_hypercores(est_value_isk: f64, ticket_count: u32) -> Result<i32, BridgeRpcError> {
    compute_required_hypercores_for_plex_price(est_value_isk, ticket_count, LOCAL_DEFAULT_PLEX_PRICE_ISK)
}

/// Sweeps expired HyperNet raffles (`now_unix >= expires_unix` and not sold out), refunding ticket buyers' ISK
/// and returning the escrowed item to the creator while HyperCores remain consumed (`HyperNet_Relay.md:42`).
pub fn sweep_expired_raffles(ctx: &ServerContext) -> usize {
    let now = ctx.now_unix();
    let (expired_ids, returned_items): (Vec<(i64, i64)>, Vec<i64>) = ctx.db.with_mut_snapshot(|snap| {
        let raffles: Vec<RaffleStateRecord> = snap
            .owner_notes
            .values()
            .filter(|n| n.character_id == -74)
            .filter_map(|n| serde_json::from_str::<RaffleStateRecord>(&n.note).ok())
            .filter(|r| !r.expired && r.winner_id.is_none() && now >= r.expires_unix)
            .collect();
        let mut out = Vec::new();
        let mut returned = Vec::new();
        for mut r in raffles {
            let price = IskCents(r.ticket_price_cents);
            for (&_ticket_idx, &buyer_id) in &r.sold_tickets {
                if let Some(ch) = snap.characters.get_mut(&buyer_id) {
                    ch.balance = ch.balance.checked_add(price).unwrap_or(ch.balance);
                    let bal = ch.balance;
                    snap.append_journal(
                        buyer_id,
                        "RaffleTicketRefund",
                        price,
                        bal,
                        format!("HyperNet ticket refund for expired raffle {}", r.raffle_id),
                    );
                }
            }
            if let Some(it) = snap.items.get_mut(&r.item_id) {
                if it.owner_id != r.creator_id {
                    returned.push(r.item_id);
                }
                it.owner_id = r.creator_id;
                it.location_id = r.station_id;
                it.flag = InventoryFlag::Hangar;
                it.version += 1;
            }
            r.expired = true;
            save_json_note(
                snap,
                raffle_note_id(r.raffle_id),
                -74,
                r.raffle_id,
                format!("raffle:{}", r.raffle_id),
                &r,
                now,
            );
            out.push((r.raffle_id, r.creator_id));
        }
        (out, returned)
    });
    if !returned_items.is_empty() {
        crate::services::quasar_cosmetics_live::strip_ship_cosmetics_for_ships(&ctx.db, &returned_items);
    }
    for (rid, creator_id) in &expired_ids {
        ctx.emit_typed(
            NotificationTarget::Character(*creator_id),
            crate::router::notify_registry::OnRaffleFinishedServer {
                raffle_id: *rid,
                winning_ticket: None,
            },
        );
    }
    expired_ids.len()
}

pub fn raffle_to_keyval(r: &RaffleStateRecord) -> PyRep {
    let remaining = r.ticket_count.saturating_sub(r.sold_tickets.len() as u32);
    let sold_dict: Vec<(PyRep, PyRep)> = r
        .sold_tickets
        .iter()
        .map(|(&idx, &owner_id)| (PyRep::Integer(idx as i64), PyRep::Integer(owner_id)))
        .collect();
    PyRep::keyval([
        ("raffle_id", PyRep::Integer(r.raffle_id)),
        ("raffleID", PyRep::Integer(r.raffle_id)),
        ("running_id", PyRep::Integer(r.raffle_id)),
        ("owner_id", PyRep::Integer(r.creator_id)),
        ("location_id", PyRep::Integer(r.station_id)),
        ("item_id", PyRep::Integer(r.item_id)),
        ("type_id", PyRep::Integer(r.type_id as i64)),
        ("ticket_count", PyRep::Integer(r.ticket_count as i64)),
        ("tickets_remaining", PyRep::Integer(remaining as i64)),
        (
            "ticket_price",
            PyRep::Real(IskCents(r.ticket_price_cents).to_wire_f64()),
        ),
        ("hypercores_used", PyRep::Integer(r.hypercores_used as i64)),
        ("expiration_time", PyRep::Integer(r.expires_unix as i64)),
        ("sold_tickets", PyRep::Dict(sold_dict)),
        (
            "winning_ticket",
            r.winning_ticket
                .map(|t| PyRep::Integer(t as i64))
                .unwrap_or(PyRep::None),
        ),
        (
            "winner_id",
            r.winner_id.map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
        ("is_expired", PyRep::Bool(r.expired)),
        ("is_finished", PyRep::Bool(r.winner_id.is_some() || r.expired)),
        ("item_awarded", PyRep::Bool(r.item_awarded)),
    ])
}

fn compute_active_historic_prices(
    ctx: &ServerContext,
    tid: TypeId,
) -> (f64, f64) {
    let _ = sweep_expired_raffles(ctx);
    ctx.db.with_snapshot(|snap| {
        let mut active_prices = Vec::new();
        let mut historic_prices = Vec::new();
        for note in snap.owner_notes.values() {
            if note.character_id != -74 {
                continue;
            }
            let Ok(r) = serde_json::from_str::<RaffleStateRecord>(&note.note) else {
                continue;
            };
            if r.type_id != tid {
                continue;
            }
            let total_isk = ((r.ticket_price_cents as f64) / 100.0) * (r.ticket_count as f64);
            let is_active =
                !r.expired && r.winner_id.is_none() && (r.sold_tickets.len() as u32) < r.ticket_count;
            if is_active {
                active_prices.push(total_isk);
            } else if r.winner_id.is_some() {
                historic_prices.push(total_isk);
            }
        }

        let sde_fallback = crate::services::industry_pi::industry_rigs::resolve_material_adjusted_price(ctx, Some(snap), tid);

        let active_avg = if !active_prices.is_empty() {
            active_prices.iter().sum::<f64>() / (active_prices.len() as f64)
        } else {
            let mut order_sum = 0.0_f64;
            let mut order_cnt = 0_usize;
            for ord in snap.market_orders.values() {
                if !ord.is_bid && ord.type_id == tid && ord.vol_remaining > 0 {
                    order_sum += ord.price.to_wire_f64();
                    order_cnt += 1;
                }
            }
            if order_cnt > 0 {
                order_sum / (order_cnt as f64)
            } else {
                sde_fallback
            }
        };

        let historic_avg = if !historic_prices.is_empty() {
            historic_prices.iter().sum::<f64>() / (historic_prices.len() as f64)
        } else {
            let mut weighted_sum = 0.0_f64;
            let mut total_vol = 0_i64;
            let mut day_sum = 0.0_f64;
            let mut day_cnt = 0_usize;
            for ((_reg_id, hist_tid), days) in &snap.market_history {
                if *hist_tid != tid {
                    continue;
                }
                for d in days {
                    if d.average > 0.0 {
                        if d.volume > 0 {
                            weighted_sum += d.average * (d.volume as f64);
                            total_vol += d.volume;
                        }
                        day_sum += d.average;
                        day_cnt += 1;
                    }
                }
            }
            if total_vol > 0 {
                weighted_sum / (total_vol as f64)
            } else if day_cnt > 0 {
                day_sum / (day_cnt as f64)
            } else {
                sde_fallback
            }
        };

        (active_avg, historic_avg)
    })
}

fn handle_raffle_subscription(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    sub_type: &'static str,
    is_subscribe: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let rpc = RpcArgs::positional(args);
    let target_id = match rpc.opt_i64(0, "targetID") {
        Ok(v) => v.unwrap_or(0),
        Err(e) => return Some(Err(e)),
    };
    if target_id < 0 {
        return Some(Err(BridgeRpcError::new(
            "InvalidArgument",
            "Subscription target must be non-negative",
        )));
    }
    let key = format!("{}:{}", sub_type, target_id);

    ctx.db.with_mut_snapshot(|snap| {
        let subs = &mut snap.fleet_and_social_ops.hypernet_subs;

        if is_subscribe {
            if subs.len() >= 256 && !subs.contains_key(&key) {
                if let Some(first_k) = subs.keys().next().cloned() {
                    subs.remove(&first_k);
                }
            }
            let entry = subs.entry(key).or_default();
            if !entry.contains(&char_id) && entry.len() < 256 {
                entry.push(char_id);
            }
        } else if let Some(entry) = subs.get_mut(&key) {
            entry.retain(|&x| x != char_id);
            if entry.is_empty() {
                subs.remove(&key);
            }
        }
    });
    Some(Ok(PyRep::None))
}

fn collect_pyrep_fields<'a>(rep: &'a PyRep, out: &mut HashMap<&'a str, &'a PyRep>) -> bool {
    match rep {
        PyRep::KeyVal(kv) => {
            for (k, v) in kv {
                out.insert(k.as_str(), v);
            }
            true
        }
        PyRep::Dict(entries) => {
            for (k, v) in entries {
                if let Some(ks) = k.as_str() {
                    out.insert(ks, v);
                }
            }
            true
        }
        PyRep::Object { args, .. } => collect_pyrep_fields(args, out),
        PyRep::ObjectEx { header, dict, .. } => {
            let mut found = false;
            if let PyRep::Tuple(items) = header.as_ref() {
                for item in items {
                    if collect_pyrep_fields(item, out) {
                        found = true;
                    }
                }
            }
            for (k, v) in dict {
                if let Some(ks) = k.as_str() {
                    out.insert(ks, v);
                }
                found = true;
            }
            found
        }
        PyRep::Tuple(items) => {
            let mut found = false;
            for item in items {
                if collect_pyrep_fields(item, out) {
                    found = true;
                }
            }
            found
        }
        _ => false,
    }
}

use crate::router::rpc_registry::{
    rpc_entry, rpc_entry_with_caller, RpcCallerClass, RpcDispatchHandler, RpcEntry,
};

fn dispatch_raffle_mgr_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    // Preserve macho_cluster_mgmt::handle's pre-dispatch calls_received["raffleMgr"] counter.
    let _ = crate::services::macho_cluster_mgmt::record_call_if_cluster_service(ctx, service);
    match (service, method) {
        ("raffleMgr", "QA_SeedRaffles") => Some(handle_qa_seed_raffles(ctx, session, args)),
        ("raffleMgr", "character_Seeding") => {
            Some(handle_character_seeding(ctx, session, args, kwargs))
        }
        _ => None,
    }
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("raffleProxy", "AmIBanned", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "SubscribeToRaffle", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "UnsubscribeFromRaffle", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "SubscribeToTickets", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "UnSubscribeFromTickets", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "GetActiveHistoricPrices", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "CreateRaffle", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "BuyTicket", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "BuyRandomTickets", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "AwardItem", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "GetRaffle", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "GetMyRaffleHistory", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "GetCreatedParticipated", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "Grab", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "FilteredGrab", RpcDispatchHandler::Sync(handle)),
    rpc_entry("raffleProxy", "GetMyActiveTickets", RpcDispatchHandler::Sync(handle)),
    rpc_entry_with_caller("raffleMgr", "QA_SeedRaffles", RpcCallerClass::Qa, RpcDispatchHandler::Sync(dispatch_raffle_mgr_rpc)),
    rpc_entry("raffleMgr", "character_Seeding", RpcDispatchHandler::Sync(dispatch_raffle_mgr_rpc)),
];

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("raffleProxy", "AmIBanned") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let exists = ctx.db.with_snapshot(|snap| snap.characters.contains_key(&char_id));
            Some(Ok(PyRep::Bool(!exists)))
        }
        ("raffleProxy", "SubscribeToRaffle") => {
            handle_raffle_subscription(ctx, session, args, "raffle", true)
        }
        ("raffleProxy", "UnsubscribeFromRaffle") => {
            handle_raffle_subscription(ctx, session, args, "raffle", false)
        }
        ("raffleProxy", "SubscribeToTickets") => {
            handle_raffle_subscription(ctx, session, args, "tickets", true)
        }
        ("raffleProxy", "UnSubscribeFromTickets") => {
            handle_raffle_subscription(ctx, session, args, "tickets", false)
        }
        ("raffleProxy", "GetActiveHistoricPrices") => {
            let tid_raw = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| {
                    kwargs
                        .get("type_id")
                        .or_else(|| kwargs.get("typeID"))
                        .and_then(|v| v.as_i64())
                });
            let Some(tid_i64) = tid_raw.filter(|&id| id > 0) else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidArgument",
                    "GetActiveHistoricPrices requires a positive type_id",
                )));
            };
            let (active_avg, historic_avg) = compute_active_historic_prices(ctx, tid_i64 as TypeId);
            Some(Ok(PyRep::Tuple(vec![
                PyRep::Real(active_avg),
                PyRep::Real(historic_avg),
            ])))
        }
        ("raffleProxy", "CreateRaffle") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = RpcArgs::new(args, kwargs);
            let mut field_map: HashMap<&str, &PyRep> = HashMap::new();
            let (item_id, ticket_count_opt, ticket_price_opt, custom_duration) =
                if args.first().is_some_and(|a0| collect_pyrep_fields(a0, &mut field_map)) {
                    let fk = |k1: &str, k2: &str| field_map.get(k1).or_else(|| field_map.get(k2)).copied();
                    let item_id = match fk("item_id", "itemID") {
                        Some(PyRep::Integer(id)) if *id > 0 => *id,
                        _ => return Some(Err(BridgeRpcError::new("InvalidArgument", "CreateRaffle requires positive item_id"))),
                    };
                    let ticket_count_opt = match fk("ticket_count", "ticketCount") {
                        None | Some(PyRep::None) => None,
                        Some(PyRep::Integer(tc)) => Some(*tc),
                        Some(_) => return Some(Err(BridgeRpcError::new("InvalidArgument", "ticket_count must be an integer"))),
                    };
                    let ticket_price_opt = match fk("ticket_price", "ticketPrice") {
                        Some(PyRep::Real(p)) => Some(*p),
                        Some(PyRep::Integer(p)) => Some(*p as f64),
                        _ => return Some(Err(BridgeRpcError::new("InvalidArgument", "CreateRaffle requires positive finite ticket_price"))),
                    };
                    let duration = match fk("duration", "duration_secs")
                        .or_else(|| field_map.get("durationSecs").copied())
                    {
                        None | Some(PyRep::None) => None,
                        Some(PyRep::Integer(d)) => Some(*d),
                        Some(_) => return Some(Err(BridgeRpcError::new("InvalidRaffleDuration", "duration must be an integer"))),
                    };
                    (item_id, ticket_count_opt, ticket_price_opt, duration)
                } else {
                    let item_id = match rpc.req_i64_any(0, &["itemID", "item_id"]) {
                        Ok(v) if v > 0 => v,
                        Ok(_) => return Some(Err(BridgeRpcError::new("InvalidArgument", "CreateRaffle requires positive item_id"))),
                        Err(e) => return Some(Err(e)),
                    };
                    let ticket_count_opt = match rpc.opt_i64_any(1, &["ticketCount", "ticket_count"]) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    let ticket_price_opt = match rpc.get_raw_any(2, &["ticketPrice", "ticket_price"]) {
                        None => None,
                        Some(PyRep::Real(p)) => Some(*p),
                        Some(PyRep::Integer(p)) => Some(*p as f64),
                        Some(_) => return Some(Err(BridgeRpcError::new("InvalidArgument", "ticket_price must be a number"))),
                    };
                    let duration = match rpc.opt_i64_any(3, &["duration", "duration_secs", "durationSecs"]) {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    (item_id, ticket_count_opt, ticket_price_opt, duration)
                };
            let duration_secs = match custom_duration {
                Some(d) if d <= 0 || d > (RAFFLE_DURATION_SECS as i64) => {
                    return Some(Err(BridgeRpcError::new(
                        "InvalidRaffleDuration",
                        "HyperNet raffle duration must be between 1 second and 3 days (259200s)",
                    )));
                }
                Some(d) => d as u64,
                None => RAFFLE_DURATION_SECS,
            };
            if session.structure_id.is_some() || session.station_id.is_none() {
                return Some(Err(BridgeRpcError::new(
                    "InvalidRaffleLocation",
                    "Must be docked in an NPC station to create a HyperNet raffle",
                )));
            }
            let station_id = session.station_id.unwrap();
            let Some(station_info) = ctx.sde.stations.get(&station_id) else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidRaffleLocation",
                    format!("Location {station_id} is not an NPC station"),
                )));
            };
            let sys_id = station_info.solar_system_id;
            let is_wh = crate::services::quasar_social_chat::is_wormhole_system(sys_id)
                || ctx.sde.solar_systems.get(&sys_id).is_some_and(|sys| {
                    sys.wormhole_class_id
                        .or_else(|| ctx.sde.constellations.get(&sys.constellation_id).and_then(|c| c.wormhole_class_id))
                        .or_else(|| ctx.sde.regions.get(&sys.region_id).and_then(|r| r.wormhole_class_id))
                        .is_some_and(|c| matches!(c, 1..=6 | 12..=18))
                });
            if is_wh {
                return Some(Err(BridgeRpcError::new(
                    "InvalidRaffleLocation",
                    "HyperNet raffles cannot be created in wormhole space",
                )));
            }
            let Some(ticket_count) = ticket_count_opt
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| ALLOWED_RAFFLE_SIZES.contains(n))
            else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidRaffleTicketCount",
                    "HyperNet raffle ticket_count must be one of 8, 16, 48, or 512",
                )));
            };
            let max_cents_f64 = (i64::MAX / 2) as f64;
            let Some(ticket_price_isk) = ticket_price_opt.filter(|p| {
                p.is_finite() && *p >= 1.0 && (*p * 100.0) <= max_cents_f64
            }) else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidTicketPrice",
                    "HyperNet ticket price must be a finite number >= 1.0 ISK",
                )));
            };
            let total_price_isk = ticket_price_isk * f64::from(ticket_count);
            if !total_price_isk.is_finite() || (total_price_isk * 100.0) > max_cents_f64 {
                return Some(Err(BridgeRpcError::new(
                    "InvalidTicketPrice",
                    "HyperNet total raffle value overflows finite ISK range",
                )));
            }
            if let Err(err) = validate_raffle_total_price(total_price_isk) {
                return Some(Err(err));
            }
            let ticket_price_cents_val = IskCents::from_f64_isk(ticket_price_isk);
            let ticket_price_cents = ticket_price_cents_val.0;
            if ticket_price_cents < 100
                || ticket_price_cents_val
                    .checked_mul_qty(i64::from(ticket_count))
                    .is_none()
            {
                return Some(Err(BridgeRpcError::new(
                    "InvalidTicketPrice",
                    "HyperNet ticket price is invalid or overflows ISK cents range",
                )));
            }
            let now = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let ch_rec = snap.characters.get(&char_id);
                if ch_rec.is_some_and(|c| c.structure_id.is_some() || c.station_id != Some(station_id)) {
                    return Err(BridgeRpcError::new(
                        "InvalidRaffleLocation",
                        "Must be docked in an NPC station to create a HyperNet raffle",
                    ));
                }
                let item = snap
                    .items
                    .get(&item_id)
                    .cloned()
                    .ok_or_else(|| BridgeRpcError::new("ItemNotFound", "Raffle item not found"))?;
                validate_raffle_item_for_hypernet(ctx, &item)?;
                let item_adj_price = crate::services::industry_pi::industry_rigs::resolve_material_adjusted_price(ctx, Some(snap), item.type_id);
                let est_value_isk = (ticket_price_isk * (ticket_count as f64)).max(item_adj_price);
                let plex_price_isk = resolve_hypernet_plex_price(snap);
                let required_cores = compute_required_hypercores_for_plex_price(
                    est_value_isk,
                    ticket_count,
                    plex_price_isk,
                )?;
                let active_ship_id = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.active_ship_id);
                let has_contents = snap
                    .items
                    .values()
                    .any(|child| child.item_id != item_id && child.location_id == item_id && child.quantity > 0);
                // raffles/common/const.pyj + util.pyj: item must be a single unstacked item in an NPC station hangar.
                if item.owner_id != char_id
                    || item.location_id != station_id
                    || item.flag != InventoryFlag::Hangar
                    || item.quantity != 1
                    || Some(item_id) == active_ship_id
                    || snap.is_item_locked_in_contract_or_job(item_id)
                    || has_contents
                {
                    return Err(BridgeRpcError::new(
                        "InvalidRaffleItem",
                        "Raffle item must be a single unstacked, unlocked, empty item in NPC station hangar (not active ship)",
                    ));
                }
                let mut core_opts = eve_db::ConsumeExactOptions::for_character_stack(char_id);
                core_opts.required_location_id = Some(station_id);
                core_opts.required_flag = Some(InventoryFlag::Hangar);
                snap.consume_owner_items(HYPERCORE_TYPE_ID, required_cores, core_opts)
                    .map_err(|e| {
                        BridgeRpcError::new(
                            "InsufficientHyperCores",
                            format!(
                                "Need {required_cores} HyperCores (type 52568) in station hangar: {e}"
                            ),
                        )
                    })?;
                // Validate and transfer item into HyperNet escrow (-52_568), then seal with Locked flag
                let mut escrow_spec = eve_db::TransferItemSpec::move_whole(
                    Some(char_id),
                    Some(char_id),
                    Some(-52_568),
                    -52_568,
                    InventoryFlag::Hangar,
                );
                escrow_spec.reject_non_empty_container = true;
                escrow_spec.active_ship_id = snap.characters.get(&char_id).map(|c| c.active_ship_id);
                snap.transfer_inventory_item(item_id, escrow_spec)
                    .map_err(|e| BridgeRpcError::new("InvalidRaffleItem", e.to_string()))?;
                if let Some(it) = snap.items.get_mut(&item_id) {
                    it.flag = InventoryFlag::Locked;
                    it.version += 1;
                }
                snap.next_entity_id += 1;
                let raffle_id = snap.next_entity_id;
                let rec = RaffleStateRecord {
                    raffle_id,
                    creator_id: char_id,
                    station_id,
                    item_id,
                    type_id: item.type_id,
                    ticket_count,
                    ticket_price_cents,
                    hypercores_used: required_cores,
                    created_unix: now,
                    expires_unix: now.saturating_add(duration_secs),
                    sold_tickets: BTreeMap::new(),
                    winning_ticket: None,
                    winner_id: None,
                    item_awarded: false,
                    expired: false,
                };
                save_json_note(
                    snap,
                    raffle_note_id(raffle_id),
                    -74,
                    raffle_id,
                    format!("raffle:{raffle_id}"),
                    &rec,
                    now,
                );
                Ok(rec)
            });
            match res {
                Ok(rec) => {
                    let kv = raffle_to_keyval(&rec);
                    let mut targets = vec![char_id];
                    ctx.db.with_snapshot(|snap| {
                        if let Some(viewers) = snap.fleet_and_social_ops.hypernet_subs.get("raffle:0") {
                            targets.extend(viewers);
                        }
                    });
                    targets.sort_unstable();
                    targets.dedup();
                    for t in targets {
                        ctx.emit_typed(
                            NotificationTarget::Character(t),
                            crate::router::notify_registry::OnRaffleCreatedServer {
                                raffle_id: rec.raffle_id,
                                raffle_data: kv.clone(),
                            },
                        );
                    }
                    Some(Ok(PyRep::Integer(rec.raffle_id)))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("raffleProxy", "BuyTicket" | "BuyRandomTickets") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let _ = sweep_expired_raffles(ctx);
            let rpc = RpcArgs::new(args, kwargs);
            let raffle_id = match rpc.req_positive_i64(0, "raffleID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let second_arg = match rpc.req_i64(1, "") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now = ctx.now_unix();
            let rng_entropy_draw = ctx.mechanic_rng.try_next_u64().unwrap_or(now);
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let nid = raffle_note_id(raffle_id);
                let Some(note) = snap.owner_notes.get(&nid) else {
                    return Err(BridgeRpcError::new("RaffleNotFound", "Raffle not found"));
                };
                let mut r: RaffleStateRecord = serde_json::from_str(&note.note)
                    .map_err(|_| BridgeRpcError::new("RaffleNotFound", "Corrupt raffle"))?;
                if r.expired || r.winner_id.is_some() {
                    return Err(BridgeRpcError::new("RaffleFinished", "Raffle is already finished or expired"));
                }
                let mut tickets_to_buy = Vec::new();
                if method == "BuyTicket" {
                    if second_arg < 0 {
                        return Err(BridgeRpcError::new("TicketUnavailable", "Ticket index must be non-negative"));
                    }
                    let t_idx = second_arg as u32;
                    if t_idx >= r.ticket_count || r.sold_tickets.contains_key(&t_idx) {
                        return Err(BridgeRpcError::new("TicketUnavailable", "Requested ticket is unavailable"));
                    }
                    tickets_to_buy.push(t_idx);
                } else {
                    if second_arg <= 0 {
                        return Err(BridgeRpcError::new("InvalidArgument", "BuyRandomTickets count must be at least 1"));
                    }
                    let count = second_arg as usize;
                    let mut unsold: Vec<u32> = (0..r.ticket_count)
                        .filter(|idx| !r.sold_tickets.contains_key(idx))
                        .collect();
                    if unsold.len() < count {
                        return Err(BridgeRpcError::new("NotEnoughTickets", "Not enough remaining tickets in raffle"));
                    }
                    // Randomly select `count` unsold ticket indices using getrandom-backed Fisher-Yates partial shuffle
                    for i in 0..count {
                        let rem = unsold.len() - i;
                        let draw = if ctx.mechanic_rng.is_seeded() {
                            ctx.mechanic_rng.try_next_u64().unwrap_or(i as u64)
                        } else {
                            let mut rnd_bytes = [0u8; 8];
                            if getrandom::getrandom(&mut rnd_bytes).is_ok() {
                                u64::from_le_bytes(rnd_bytes)
                            } else {
                                ctx.mechanic_rng.try_next_u64().unwrap_or(now ^ (i as u64))
                            }
                        };
                        let swap_idx = i + ((draw as usize) % rem);
                        unsold.swap(i, swap_idx);
                    }
                    tickets_to_buy.extend_from_slice(&unsold[..count]);
                }
                let total_cost = IskCents(r.ticket_price_cents)
                    .checked_mul_qty(tickets_to_buy.len() as i64)
                    .ok_or_else(|| BridgeRpcError::new("RaffleOverflow", "Ticket cost overflow"))?;
                let buyer = snap
                    .characters
                    .get_mut(&char_id)
                    .ok_or_else(|| BridgeRpcError::new("CharacterNotFound", "Buyer not found"))?;
                let new_bal = buyer
                    .balance
                    .checked_sub(total_cost)
                    .ok_or_else(|| BridgeRpcError::new("NotEnoughMoney", "Insufficient ISK to buy HyperNet tickets"))?;
                buyer.balance = new_bal;
                snap.append_journal(
                    char_id,
                    "RaffleTicketPurchase",
                    total_cost,
                    new_bal,
                    format!("Purchased {} ticket(s) in raffle {raffle_id}", tickets_to_buy.len()),
                );
                for t_idx in tickets_to_buy {
                    r.sold_tickets.insert(t_idx, char_id);
                }
                if r.sold_tickets.len() as u32 == r.ticket_count {
                    // Draw winner using MechanicRng seeded with raffle entropy from purchased ticket pool
                    let raffle_entropy = (raffle_id as u64)
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(r.created_unix)
                        .wrapping_add(rng_entropy_draw);
                    let rng = crate::rng::MechanicRng::seeded(raffle_entropy);
                    let purchased_tickets: Vec<u32> = r.sold_tickets.keys().copied().collect();
                    let win_idx = if !purchased_tickets.is_empty() {
                        let draw = rng.try_next_u64().unwrap_or(0);
                        purchased_tickets[(draw as usize) % purchased_tickets.len()]
                    } else {
                        0
                    };
                    let winner_id = r.sold_tickets.get(&win_idx).copied().unwrap_or(char_id);
                    r.winning_ticket = Some(win_idx);
                    r.winner_id = Some(winner_id);
                    let total_pot = IskCents(r.ticket_price_cents)
                        .checked_mul_qty(r.ticket_count as i64)
                        .unwrap_or(IskCents(0));
                    let fee_cents = (total_pot.0.saturating_mul(RAFFLE_SALES_TAX_PERCENT)) / 100;
                    let creator_payout = total_pot
                        .checked_sub(IskCents(fee_cents))
                        .unwrap_or(IskCents(0));
                    if let Some(creator) = snap.characters.get_mut(&r.creator_id) {
                        creator.balance = creator.balance.checked_add(creator_payout).unwrap_or(creator.balance);
                        let c_bal = creator.balance;
                        snap.append_journal(
                            r.creator_id,
                            "RafflePayout",
                            creator_payout,
                            c_bal,
                            format!("HyperNet payout (minus 5% fee) for sold-out raffle {raffle_id}"),
                        );
                    }
                }
                save_json_note(snap, nid, -74, raffle_id, format!("raffle:{raffle_id}"), &r, now);
                Ok(r)
            });
            match res {
                Ok(r) => {
                    let kv = raffle_to_keyval(&r);
                    let sold_dict = PyRep::Dict(vec![(
                        PyRep::Integer(r.raffle_id),
                        PyRep::Integer(r.sold_tickets.len() as i64),
                    )]);
                    let mut raffle_targets = vec![char_id, r.creator_id];
                    let mut ticket_targets = vec![char_id, r.creator_id];
                    ctx.db.with_snapshot(|snap| {
                        let subs = &snap.fleet_and_social_ops.hypernet_subs;
                        for k in ["raffle:0".to_string(), format!("raffle:{}", r.raffle_id)] {
                            if let Some(viewers) = subs.get(&k) {
                                raffle_targets.extend(viewers);
                            }
                        }
                        for k in ["tickets:0".to_string(), format!("tickets:{}", r.raffle_id)] {
                            if let Some(viewers) = subs.get(&k) {
                                ticket_targets.extend(viewers);
                            }
                        }
                    });
                    raffle_targets.sort_unstable();
                    raffle_targets.dedup();
                    ticket_targets.sort_unstable();
                    ticket_targets.dedup();

                    for &t in &raffle_targets {
                        ctx.emit_typed(
                            NotificationTarget::Character(t),
                            crate::router::notify_registry::OnRaffleUpdatedServer {
                                raffle_id: r.raffle_id,
                                raffle_data: kv.clone(),
                            },
                        );
                    }
                    for &t in &ticket_targets {
                        ctx.emit_typed(
                            NotificationTarget::Character(t),
                            crate::router::notify_registry::OnTicketsUpdatedServer {
                                ticket_updates: sold_dict.clone(),
                            },
                        );
                    }
                    if let Some(winner_id) = r.winner_id {
                        let win_ticket_rep = r
                            .winning_ticket
                            .map(|t| PyRep::Integer(i64::from(t)));
                        let mut finish_targets = raffle_targets;
                        finish_targets.push(winner_id);
                        finish_targets.sort_unstable();
                        finish_targets.dedup();
                        for t in finish_targets {
                            ctx.emit_typed(
                                NotificationTarget::Character(t),
                                crate::router::notify_registry::OnRaffleFinishedServer {
                                    raffle_id: r.raffle_id,
                                    winning_ticket: win_ticket_rep.clone(),
                                },
                            );
                        }
                    }
                    Some(Ok(kv))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("raffleProxy", "AwardItem") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = RpcArgs::new(args, kwargs);
            let raffle_id = match rpc.req_positive_i64(0, "raffleID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let nid = raffle_note_id(raffle_id);
                let Some(note) = snap.owner_notes.get(&nid) else {
                    return Err(BridgeRpcError::new("RaffleNotFound", "Raffle not found"));
                };
                let mut r: RaffleStateRecord = serde_json::from_str(&note.note)
                    .map_err(|_| BridgeRpcError::new("RaffleNotFound", "Corrupt raffle"))?;
                if r.winner_id != Some(char_id) {
                    return Err(BridgeRpcError::new("NotRaffleWinner", "Only the raffle winner can claim the item"));
                }
                if r.item_awarded {
                    return Err(BridgeRpcError::new("AlreadyAwarded", "Raffle item already claimed"));
                }
                let mut owner_changed = false;
                if let Some(it) = snap.items.get_mut(&r.item_id) {
                    owner_changed = it.owner_id != char_id;
                    it.owner_id = char_id;
                    it.location_id = r.station_id;
                    it.flag = InventoryFlag::Hangar;
                    it.version += 1;
                }
                r.item_awarded = true;
                save_json_note(snap, nid, -74, raffle_id, format!("raffle:{raffle_id}"), &r, now);
                Ok((r.item_id, owner_changed))
            });
            if let Ok((item_id, true)) = res {
                crate::services::quasar_cosmetics_live::strip_ship_cosmetics_for_ships(&ctx.db, &[item_id]);
            }
            Some(res.map(|(item_id, _)| PyRep::Integer(item_id)))
        }
        ("raffleProxy", "GetRaffle") => {
            let _ = sweep_expired_raffles(ctx);
            let rpc = RpcArgs::new(args, kwargs);
            let raffle_id = match rpc.req_positive_i64(0, "raffleID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rep = ctx.db.with_snapshot(|snap| {
                snap.owner_notes
                    .get(&raffle_note_id(raffle_id))
                    .and_then(|n| serde_json::from_str::<RaffleStateRecord>(&n.note).ok())
                    .map(|r| raffle_to_keyval(&r))
                    .unwrap_or(PyRep::None)
            });
            Some(Ok(rep))
        }
        (
            "raffleProxy",
            "GetMyRaffleHistory",
        ) => {
            const DEFAULT_HISTORY_PAGE_SIZE: usize = 100;
            let char_id = session.character_id.unwrap_or(0);
            let _ = sweep_expired_raffles(ctx);
            let cursor_running_id = kwargs
                .get("running_id")
                .or_else(|| kwargs.get("runningID"))
                .or_else(|| args.first())
                .and_then(|v| v.as_i64())
                .filter(|&id| id > 0);
            let page_size = kwargs
                .get("size")
                .or_else(|| kwargs.get("page_size"))
                .or_else(|| args.get(1))
                .and_then(|v| v.as_i64())
                .filter(|&n| n > 0)
                .map(|n| (n as usize).clamp(1, 500))
                .unwrap_or(DEFAULT_HISTORY_PAGE_SIZE);
            let page = ctx.db.with_snapshot(|snap| {
                let mut recs: Vec<RaffleStateRecord> = snap
                    .owner_notes
                    .values()
                    .filter(|n| n.character_id == -74)
                    .filter_map(|n| serde_json::from_str::<RaffleStateRecord>(&n.note).ok())
                    .filter(|r| {
                        let is_mine = r.creator_id == char_id
                            || r.sold_tickets.values().any(|&cid| cid == char_id);
                        is_mine && cursor_running_id.is_none_or(|cur| r.raffle_id < cur)
                    })
                    .collect();
                recs.sort_by(|a, b| b.raffle_id.cmp(&a.raffle_id));
                recs.truncate(page_size);
                recs.into_iter().map(|r| raffle_to_keyval(&r)).collect()
            });
            Some(Ok(PyRep::Tuple(vec![
                PyRep::List(page),
                PyRep::Integer(page_size as i64),
            ])))
        }
        ("raffleProxy", "GetCreatedParticipated") => {
            let char_id = session.character_id.unwrap_or(0);
            let _ = sweep_expired_raffles(ctx);
            let stats = ctx.db.with_snapshot(|snap| {
                let mut created_running: i64 = 0;
                let mut finished_delivered: i64 = 0;
                let mut finished_expired: i64 = 0;
                let mut finished_undelivered: i64 = 0;
                let mut raffles_participated: i64 = 0;
                let mut raffles_won: i64 = 0;
                for n in snap.owner_notes.values().filter(|n| n.character_id == -74) {
                    let Ok(r) = serde_json::from_str::<RaffleStateRecord>(&n.note) else {
                        continue;
                    };
                    if r.creator_id == char_id {
                        if r.winner_id.is_some() {
                            if r.item_awarded {
                                finished_delivered += 1;
                            } else {
                                finished_undelivered += 1;
                            }
                        } else if r.expired {
                            finished_expired += 1;
                        } else {
                            created_running += 1;
                        }
                    }
                    if r.sold_tickets.values().any(|&cid| cid == char_id) {
                        raffles_participated += 1;
                        if r.winner_id == Some(char_id) {
                            raffles_won += 1;
                        }
                    }
                }
                vec![
                    (PyRep::String("created_running".into()), PyRep::Integer(created_running)),
                    (PyRep::String("finished_delivered".into()), PyRep::Integer(finished_delivered)),
                    (PyRep::String("finished_expired".into()), PyRep::Integer(finished_expired)),
                    (PyRep::String("finished_undelivered".into()), PyRep::Integer(finished_undelivered)),
                    (PyRep::String("raffles_participated".into()), PyRep::Integer(raffles_participated)),
                    (PyRep::String("raffles_won".into()), PyRep::Integer(raffles_won)),
                ]
            });
            Some(Ok(PyRep::Dict(stats)))
        }
        (
            "raffleProxy",
            "Grab"
            | "FilteredGrab"
            | "GetMyActiveTickets",
        ) => {
            let char_id = session.character_id.unwrap_or(0);
            let _ = sweep_expired_raffles(ctx);
            let get_filter = |k1: &str, k2: &str| -> Option<PyRep> {
                if let Some(v) = kwargs.get(k1).or_else(|| kwargs.get(k2)) {
                    return Some(v.clone());
                }
                if let Some(arg0) = args.first() {
                    if let Some(v) = arg0.dict_get(k1).or_else(|| arg0.dict_get(k2)) {
                        return Some(v.clone());
                    }
                }
                None
            };
            let f_type = get_filter("type_id", "typeID").and_then(|v| v.as_i64());
            let f_sys = get_filter("solar_system_id", "solarSystemID").and_then(|v| v.as_i64());
            let f_reg = get_filter("region_id", "regionID").and_then(|v| v.as_i64());
            let f_min_p = get_filter("min_price", "minPrice").or_else(|| get_filter("min_ticket_price", "minTicketPrice")).and_then(|v| v.as_f64());
            let f_max_p = get_filter("max_price", "maxPrice").or_else(|| get_filter("max_ticket_price", "maxTicketPrice")).and_then(|v| v.as_f64());
            let f_tcnt = get_filter("ticket_count", "ticketCount").and_then(|v| v.as_i64());
            let f_bpt = get_filter("blueprint_type", "blueprintType").and_then(|v| v.as_i64());
            let f_size = get_filter("size", "page_size").or_else(|| args.get(1).cloned()).and_then(|v| v.as_i64()).filter(|&n| n > 0);
            let list = ctx.db.with_snapshot(|snap| {
                let mut recs: Vec<RaffleStateRecord> = snap
                    .owner_notes
                    .values()
                    .filter(|n| n.character_id == -74)
                    .filter_map(|n| serde_json::from_str::<RaffleStateRecord>(&n.note).ok())
                    .filter(|r| {
                        let is_active = !r.expired && r.winner_id.is_none() && (r.sold_tickets.len() as u32) < r.ticket_count;
                        let is_mine = r.creator_id == char_id || r.sold_tickets.values().any(|&cid| cid == char_id);
                        match method {
                            "Grab" | "FilteredGrab" => {
                                if !is_active {
                                    return false;
                                }
                                if f_type.is_some_and(|t| r.type_id as i64 != t) {
                                    return false;
                                }
                                if f_tcnt.is_some_and(|tc| r.ticket_count as i64 != tc) {
                                    return false;
                                }
                                let t_price = (r.ticket_price_cents as f64) / 100.0;
                                if f_min_p.is_some_and(|mp| t_price < mp) || f_max_p.is_some_and(|mp| t_price > mp) {
                                    return false;
                                }
                                let (st_sys, st_reg) = ctx.sde.stations.get(&r.station_id)
                                    .map(|st| (st.solar_system_id as i64, st.region_id as i64))
                                    .or_else(|| snap.structures.get(&r.station_id).map(|s| {
                                        let reg = ctx.sde.solar_systems.get(&s.solar_system_id).map(|sys| sys.region_id as i64).unwrap_or(0);
                                        (s.solar_system_id as i64, reg)
                                    }))
                                    .or_else(|| snap.characters.get(&r.creator_id).map(|c| {
                                        let reg = ctx.sde.solar_systems.get(&c.solar_system_id).map(|sys| sys.region_id as i64).unwrap_or(c.region_id as i64);
                                        (c.solar_system_id as i64, reg)
                                    }))
                                    .or_else(|| snap.characters.get(&char_id).map(|c| {
                                        let reg = ctx.sde.solar_systems.get(&c.solar_system_id).map(|sys| sys.region_id as i64).unwrap_or(c.region_id as i64);
                                        (c.solar_system_id as i64, reg)
                                    }))
                                    .unwrap_or((0, 0));
                                if f_sys.is_some_and(|s| st_sys != s) || f_reg.is_some_and(|rg| st_reg != rg) {
                                    return false;
                                }
                                if let Some(bpt) = f_bpt.filter(|&b| b > 0) {
                                    let is_bpc = snap.items.get(&r.item_id).is_some_and(|i| i.is_blueprint_copy);
                                    if (bpt == 1 && is_bpc) || (bpt == 2 && !is_bpc) {
                                        return false;
                                    }
                                }
                                true
                            }
                            "GetMyActiveTickets" => is_active && r.sold_tickets.values().any(|&cid| cid == char_id),
                            "GetMyRaffleHistory" => is_mine,
                            _ => true,
                        }
                    })
                    .collect();
                recs.sort_by_key(|r| r.raffle_id);
                if let Some(sz) = f_size {
                    recs.truncate(sz as usize);
                }
                recs.into_iter().map(|r| raffle_to_keyval(&r)).collect()
            });
            Some(Ok(PyRep::List(list)))
        }
        _ => None,
    }
}

pub fn handle_qa_seed_raffles(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let qa_or_gm = eve_machonet::service_roles::ROLE_QA | eve_db::service_roles::ROLE_ADMIN;
    if !session.has_gm_role() && (session.role & qa_or_gm) == 0 {
        return Err(BridgeRpcError::new("UserError", "NotAuthorized"));
    }
    let Some(station_id) = session.station_id else {
        return Err(BridgeRpcError::new("UserError", "CharacterNotDocked"));
    };
    let rpc = RpcArgs::positional(args);
    let count = rpc.opt_positive_i64(0, "count")?.unwrap_or(1).clamp(1, 100) as usize;
    let seed_type_id = rpc
        .opt_i64(1, "typeID")?
        .and_then(|n| u32::try_from(n).ok())
        .filter(|tid| ctx.sde.types.contains_key(tid))
        .or_else(|| {
            ctx.sde
                .types
                .values()
                .filter(|t| t.group_id == 25 && t.published)
                .map(|t| t.type_id)
                .min()
        })
        .unwrap_or(587);
    let now = ctx.now_unix();
    let mut records = Vec::with_capacity(count);
    ctx.db.with_mut_snapshot(|snap| {
        for _ in 0..count {
            snap.next_entity_id += 1;
            let raffle_id = snap.next_entity_id;
            snap.next_entity_id += 1;
            let item_id = snap.next_entity_id;
            snap.items.insert(
                item_id,
                eve_db::InventoryItemRecord {
                    item_id,
                    type_id: seed_type_id,
                    owner_id: -52_568,
                    location_id: -52_568,
                    flag: InventoryFlag::Locked,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let rec = RaffleStateRecord {
                raffle_id,
                creator_id: char_id,
                station_id,
                item_id,
                type_id: seed_type_id,
                ticket_count: 8,
                ticket_price_cents: 100_000,
                hypercores_used: 10,
                created_unix: now,
                expires_unix: now + RAFFLE_DURATION_SECS,
                sold_tickets: BTreeMap::new(),
                winning_ticket: None,
                winner_id: None,
                item_awarded: false,
                expired: false,
            };
            save_json_note(
                snap,
                raffle_note_id(raffle_id),
                -74,
                raffle_id,
                format!("raffle:{raffle_id}"),
                &rec,
                now,
            );
            records.push(rec);
        }
    });
    let mut seeded = Vec::with_capacity(records.len());
    for rec in &records {
        let kv = raffle_to_keyval(rec);
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnRaffleCreatedServer {
                raffle_id: rec.raffle_id,
                raffle_data: kv.clone(),
            },
        );
        seeded.push(kv);
    }
    Ok(PyRep::List(seeded))
}

fn extract_item_id_list(rep: &PyRep) -> Option<&[PyRep]> {
    match rep {
        PyRep::List(v) | PyRep::Tuple(v) => Some(v.as_slice()),
        _ => None,
    }
}

pub fn handle_character_seeding(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let qa_or_gm = eve_machonet::service_roles::ROLE_QA | eve_db::service_roles::ROLE_ADMIN;
    let is_privileged = session.has_gm_role() || (session.role & qa_or_gm) != 0;

    let hangar_seeding = if let Some(kw_list) = kwargs
        .get("item_ids")
        .or_else(|| kwargs.get("itemIDs"))
        .and_then(extract_item_id_list)
    {
        let target = kwargs
            .get("character_id")
            .or_else(|| kwargs.get("charID"))
            .or_else(|| args.first())
            .and_then(|a| a.as_i64())
            .unwrap_or(char_id);
        Some((target, kw_list, args.get(1), args.get(2)))
    } else if let Some(list0) = args.first().and_then(extract_item_id_list) {
        Some((char_id, list0, args.get(1), args.get(2)))
    } else if let (Some(target), Some(list1)) = (
        args.first().and_then(|a| a.as_i64()),
        args.get(1).and_then(extract_item_id_list),
    ) {
        Some((target, list1, args.get(2), args.get(3)))
    } else {
        None
    };

    if let Some((target_char_id, raw_items, tc_arg, tp_arg)) = hangar_seeding {
        if target_char_id != char_id && !is_privileged {
            return Err(BridgeRpcError::new("UserError", "NotAuthorized"));
        }
        if raw_items.is_empty() || raw_items.len() > 50 {
            return Err(BridgeRpcError::user_error("InvalidArguments"));
        }
        let mut item_ids = Vec::with_capacity(raw_items.len());
        let mut seen = std::collections::BTreeSet::new();
        for entry in raw_items {
            let Some(iid) = entry.as_i64().filter(|&id| id > 0) else {
                return Err(BridgeRpcError::user_error("InvalidArguments"));
            };
            if !seen.insert(iid) {
                return Err(BridgeRpcError::user_error("InvalidArguments"));
            }
            item_ids.push(iid);
        }
        let tc_i64 = tc_arg
            .or_else(|| kwargs.get("ticket_count").or_else(|| kwargs.get("ticketCount")))
            .and_then(|a| a.as_i64())
            .unwrap_or(8);
        if !matches!(tc_i64, 8 | 16 | 48 | 512) {
            return Err(BridgeRpcError::user_error("InvalidTicketCount"));
        }
        let ticket_count = tc_i64 as u32;
        let ticket_price_isk = tp_arg
            .or_else(|| kwargs.get("ticket_price").or_else(|| kwargs.get("ticketPrice")))
            .and_then(|a| a.as_f64().or_else(|| a.as_i64().map(|n| n as f64)))
            .unwrap_or(1_000.0);
        if !ticket_price_isk.is_finite() || ticket_price_isk < 1.0 {
            return Err(BridgeRpcError::user_error("InvalidTicketPrice"));
        }
        let total_price_isk = ticket_price_isk * f64::from(ticket_count);
        validate_raffle_total_price(total_price_isk)?;
        if target_char_id == char_id && session.structure_id.is_some() {
            return Err(BridgeRpcError::new(
                "InvalidRaffleLocation",
                "Must be docked in an NPC station to seed HyperNet raffles",
            ));
        }
        let sess_station = (target_char_id == char_id).then_some(session.station_id).flatten();
        let ticket_price_cents = IskCents::from_f64_isk(ticket_price_isk).0;
        let now = ctx.now_unix();
        let records = ctx.db.try_with_mut_snapshot(|snap| {
            let ch = snap
                .characters
                .get(&target_char_id)
                .ok_or_else(|| BridgeRpcError::user_error("CharacterNotFound"))?;
            if ch.structure_id.is_some() {
                return Err(BridgeRpcError::new(
                    "InvalidRaffleLocation",
                    "Must be docked in an NPC station to seed HyperNet raffles",
                ));
            }
            let station_id = sess_station
                .or(ch.station_id)
                .ok_or_else(|| BridgeRpcError::user_error("CharacterNotDocked"))?;
            if ch.station_id != Some(station_id) {
                return Err(BridgeRpcError::new(
                    "InvalidRaffleLocation",
                    "Must be docked in an NPC station to seed HyperNet raffles",
                ));
            }
            let station_info = ctx.sde.stations.get(&station_id).ok_or_else(|| {
                BridgeRpcError::new("InvalidRaffleLocation", format!("Location {station_id} is not an NPC station"))
            })?;
            let sys_id = station_info.solar_system_id;
            let is_wh = crate::services::quasar_social_chat::is_wormhole_system(sys_id)
                || ctx.sde.solar_systems.get(&sys_id).is_some_and(|sys| {
                    sys.wormhole_class_id
                        .or_else(|| ctx.sde.constellations.get(&sys.constellation_id).and_then(|c| c.wormhole_class_id))
                        .or_else(|| ctx.sde.regions.get(&sys.region_id).and_then(|r| r.wormhole_class_id))
                        .is_some_and(|c| matches!(c, 1..=6 | 12..=18))
                });
            if is_wh {
                return Err(BridgeRpcError::new(
                    "InvalidRaffleLocation",
                    "HyperNet raffles cannot be created in wormhole space",
                ));
            }
            let active_ship_id = ch.active_ship_id;
            let plex_price_isk = resolve_hypernet_plex_price(snap);
            let mut planned = Vec::with_capacity(item_ids.len());
            let mut total_cores_needed: i64 = 0;
            for &iid in &item_ids {
                let item = snap
                    .items
                    .get(&iid)
                    .cloned()
                    .ok_or_else(|| BridgeRpcError::new("ItemNotFound", "Raffle item not found"))?;
                validate_raffle_item_for_hypernet(ctx, &item)?;
                let has_contents = snap
                    .items
                    .values()
                    .any(|child| child.item_id != iid && child.location_id == iid && child.quantity > 0);
                if item.owner_id != target_char_id
                    || item.location_id != station_id
                    || item.flag != InventoryFlag::Hangar
                    || item.quantity != 1
                    || item.type_id == HYPERCORE_TYPE_ID
                    || iid == active_ship_id
                    || snap.is_item_locked_in_contract_or_job(iid)
                    || has_contents
                {
                    return Err(BridgeRpcError::new(
                        "InvalidRaffleItem",
                        "Raffle item must be a single unstacked, unlocked, empty item in NPC station hangar",
                    ));
                }
                let adj = crate::services::industry_pi::industry_rigs::resolve_material_adjusted_price(
                    ctx,
                    Some(snap),
                    item.type_id,
                );
                let est_val = (ticket_price_isk * (ticket_count as f64)).max(adj);
                let req_cores =
                    compute_required_hypercores_for_plex_price(est_val, ticket_count, plex_price_isk)?;
                total_cores_needed += i64::from(req_cores);
                planned.push((iid, item.type_id, req_cores));
            }
            let mut core_stacks: Vec<(i64, i32)> = snap
                .items
                .values()
                .filter(|i| {
                    i.owner_id == target_char_id
                        && i.location_id == station_id
                        && i.flag == InventoryFlag::Hangar
                        && i.type_id == HYPERCORE_TYPE_ID
                        && i.quantity > 0
                        && !snap.is_item_locked_in_contract_or_job(i.item_id)
                })
                .map(|i| (i.item_id, i.quantity))
                .collect();
            core_stacks.sort_by_key(|(id, _)| *id);
            let avail_cores: i64 = core_stacks.iter().map(|(_, q)| i64::from(*q)).sum();
            if avail_cores < total_cores_needed {
                return Err(BridgeRpcError::new(
                    "InsufficientHyperCores",
                    format!("Need {total_cores_needed} HyperCores (type 52568) in station hangar"),
                ));
            }
            let mut rem_to_deduct = total_cores_needed as i32;
            for (cid_stack, qty) in core_stacks {
                if rem_to_deduct <= 0 {
                    break;
                }
                let take = rem_to_deduct.min(qty);
                let mut core_opts = eve_db::ConsumeExactOptions::for_character_stack(target_char_id);
                core_opts.required_location_id = Some(station_id);
                core_opts.required_flag = Some(InventoryFlag::Hangar);
                snap.consume_exact_item_quantity(cid_stack, take, core_opts)
                    .map_err(|e| BridgeRpcError::new("InsufficientHyperCores", e.to_string()))?;
                rem_to_deduct -= take;
            }
            let mut out_recs = Vec::with_capacity(planned.len());
            for (iid, item_type_id, req_cores) in planned {
                let mut escrow_spec = eve_db::TransferItemSpec::move_whole(
                    Some(target_char_id),
                    Some(target_char_id),
                    Some(-52_568),
                    -52_568,
                    InventoryFlag::Hangar,
                );
                escrow_spec.reject_non_empty_container = true;
                escrow_spec.active_ship_id = snap.characters.get(&target_char_id).map(|c| c.active_ship_id);
                snap.transfer_inventory_item(iid, escrow_spec)
                    .map_err(|e| BridgeRpcError::new("InvalidRaffleItem", e.to_string()))?;
                if let Some(it) = snap.items.get_mut(&iid) {
                    it.flag = InventoryFlag::Locked;
                    it.version += 1;
                }
                snap.next_entity_id += 1;
                let raffle_id = snap.next_entity_id;
                let rec = RaffleStateRecord {
                    raffle_id,
                    creator_id: target_char_id,
                    station_id,
                    item_id: iid,
                    type_id: item_type_id,
                    ticket_count,
                    ticket_price_cents,
                    hypercores_used: req_cores,
                    created_unix: now,
                    expires_unix: now.saturating_add(RAFFLE_DURATION_SECS),
                    sold_tickets: BTreeMap::new(),
                    winning_ticket: None,
                    winner_id: None,
                    item_awarded: false,
                    expired: false,
                };
                save_json_note(
                    snap,
                    raffle_note_id(raffle_id),
                    -74,
                    raffle_id,
                    format!("raffle:{raffle_id}"),
                    &rec,
                    now,
                );
                out_recs.push(rec);
            }
            Ok(out_recs)
        })?;

        let mut targets = vec![target_char_id];
        ctx.db.with_snapshot(|snap| {
            if let Some(viewers) = snap.fleet_and_social_ops.hypernet_subs.get("raffle:0") {
                targets.extend(viewers);
            }
        });
        targets.sort_unstable();
        targets.dedup();
        let mut seeded = Vec::with_capacity(records.len());
        for rec in &records {
            let kv = raffle_to_keyval(rec);
            for &t in &targets {
                ctx.emit_typed(
                    NotificationTarget::Character(t),
                    crate::router::notify_registry::OnRaffleCreatedServer {
                        raffle_id: rec.raffle_id,
                        raffle_data: kv.clone(),
                    },
                );
            }
            seeded.push(kv);
        }
        return Ok(PyRep::List(seeded));
    }

    if !is_privileged {
        return Err(BridgeRpcError::new("UserError", "NotAuthorized"));
    }
    let rpc = RpcArgs::positional(args);
    let target_char_id = rpc.opt_positive_i64(0, "charID")?.unwrap_or(char_id);
    let raw_count = rpc.opt_i64(1, "count")?.unwrap_or(1);
    if raw_count <= 0 {
        return Err(BridgeRpcError::user_error("InvalidArguments"));
    }
    let count = raw_count.clamp(1, 50) as usize;
    let seed_type_id = match rpc.opt_i64(2, "typeID")? {
        Some(tid) => match u32::try_from(tid).ok().filter(|t| ctx.sde.types.contains_key(t)) {
            Some(t) => t,
            None => return Err(BridgeRpcError::user_error("InvalidTypeID")),
        },
        None => ctx
            .sde
            .types
            .values()
            .filter(|t| t.group_id == 25 && t.published)
            .map(|t| t.type_id)
            .min()
            .unwrap_or(587),
    };
    let ticket_count_i64 = rpc.opt_i64(3, "ticketCount")?.unwrap_or(8);
    if !matches!(ticket_count_i64, 8 | 16 | 48 | 512) {
        return Err(BridgeRpcError::user_error("InvalidTicketCount"));
    }
    let ticket_count = ticket_count_i64 as u32;
    let ticket_price_isk = rpc
        .opt_positive_f64(4, "ticketPrice")
        .map_err(|_| BridgeRpcError::user_error("InvalidTicketPrice"))?
        .unwrap_or(1000.0);
    let total_price_isk = ticket_price_isk * (ticket_count as f64);
    validate_raffle_total_price(total_price_isk)?;
    let ticket_price_cents = IskCents::from_f64_isk(ticket_price_isk).0;
    let now = ctx.now_unix();
    let sess_station = (target_char_id == char_id).then_some(session.station_id).flatten();
    let records = ctx.db.try_with_mut_snapshot(|snap| {
        let ch = snap
            .characters
            .get(&target_char_id)
            .ok_or_else(|| BridgeRpcError::user_error("CharacterNotFound"))?;
        let station_id = ch
            .station_id
            .or(sess_station)
            .ok_or_else(|| BridgeRpcError::user_error("CharacterNotDocked"))?;
        let plex_price_isk = resolve_hypernet_plex_price(snap);
        let hypercores_used = compute_required_hypercores_for_plex_price(
            total_price_isk,
            ticket_count,
            plex_price_isk,
        )?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            snap.next_entity_id += 1;
            let raffle_id = snap.next_entity_id;
            snap.next_entity_id += 1;
            let item_id = snap.next_entity_id;
            snap.items.insert(
                item_id,
                eve_db::InventoryItemRecord {
                    item_id,
                    type_id: seed_type_id,
                    owner_id: -52_568,
                    location_id: -52_568,
                    flag: InventoryFlag::Locked,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let rec = RaffleStateRecord {
                raffle_id,
                creator_id: target_char_id,
                station_id,
                item_id,
                type_id: seed_type_id,
                ticket_count,
                ticket_price_cents,
                hypercores_used,
                created_unix: now,
                expires_unix: now + RAFFLE_DURATION_SECS,
                sold_tickets: BTreeMap::new(),
                winning_ticket: None,
                winner_id: None,
                item_awarded: false,
                expired: false,
            };
            save_json_note(
                snap,
                raffle_note_id(raffle_id),
                -74,
                raffle_id,
                format!("raffle:{raffle_id}"),
                &rec,
                now,
            );
            out.push(rec);
        }
        Ok(out)
    })?;
    let mut seeded = Vec::with_capacity(records.len());
    for rec in &records {
        let kv = raffle_to_keyval(rec);
        ctx.emit_typed(
            NotificationTarget::Character(target_char_id),
            crate::router::notify_registry::OnRaffleCreatedServer {
                raffle_id: rec.raffle_id,
                raffle_data: kv.clone(),
            },
        );
        seeded.push(kv);
    }
    Ok(PyRep::List(seeded))
}

#[cfg(test)] #[path = "hypernet_raffle_ops_tests.rs"] mod hypernet_raffle_ops_tests;
#[cfg(test)] #[path = "hypernet_raffle_ops_edges_tests.rs"] mod hypernet_raffle_ops_edges_tests;

