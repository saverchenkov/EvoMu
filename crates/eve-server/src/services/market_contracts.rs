//! `market_contracts` — Domain 7: Regional Market Order Book Extensions, Order Modification,
//! Corporate Orders, Order Expiry & History, Sleeper NPC Buy Orders, Global PLEX Market, & Wallet (`§3.7`).

#![forbid(unsafe_code)]

use crate::formulas::{compute_broker_fee_rate, compute_sales_tax_rate};
use crate::router::{NotificationTarget, RpcArgs, ServerContext};

fn rpc_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError { code: code.into(), message: message.into(), client_error: None }
}
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, MarketOrderRecord};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, DBRowDescriptor, ItemQty, PyRep};
use eve_sde::TypeId;
use std::collections::HashMap;

pub const PLEX_TYPE_ID: TypeId = 44_992;
pub const JITA_STATION_ID: i64 = 60_003_760;
pub const THE_FORGE_REGION_ID: u32 = 10_000_002;

/// Sleeper blue loot NPC buy order table (`feat:market.npc-buy-orders-sleeper-loot`).
pub const SLEEPER_BLUE_LOOT_ORDERS: &[(TypeId, i64)] = &[
    (30_744, 200_000),   // Neural Network Analyzer
    (30_745, 500_000),   // Sleeper Data Library
    (30_746, 1_500_000), // Ancient Coordinates Database
    (30_747, 5_000_000), // Sleeper Drone AI Nexus
];

/// Returns `true` when `order` is one of the permanent NPC buy orders for Sleeper blue loot.
pub(crate) fn is_permanent_npc_sleeper_buy_order(order: &MarketOrderRecord) -> bool {
    order.is_npc
        && order.is_bid
        && SLEEPER_BLUE_LOOT_ORDERS
            .iter()
            .any(|&(loot_tid, _)| loot_tid == order.type_id)
}

use super::market_trading::{
    load_market_order_meta, resolve_station_solar_system, save_market_order_meta,
    unix_to_filetime, MarketOrderMeta,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutstandingContractsReply {
    pub my_char_total: i64,
    pub my_corp_total: i64,
    pub non_corp_for_my_char: i64,
    pub non_corp_for_my_corp: i64,
}

impl OutstandingContractsReply {
    pub(crate) fn for_character(count: i64) -> Self {
        Self {
            my_char_total: count,
            my_corp_total: 0,
            non_corp_for_my_char: count,
            non_corp_for_my_corp: 0,
        }
    }

    pub(crate) fn to_pyrep(self) -> PyRep {
        PyRep::keyval([
            ("myCharTotal", PyRep::Integer(self.my_char_total)),
            ("myCorpTotal", PyRep::Integer(self.my_corp_total)),
            ("nonCorpForMyChar", PyRep::Integer(self.non_corp_for_my_char)),
            ("nonCorpForMyCorp", PyRep::Integer(self.non_corp_for_my_corp)),
        ])
    }
}

fn market_order_descriptor() -> DBRowDescriptor {
    DBRowDescriptor::market_order_header()
}

/// Validates EVE's 4-significant-figure price tick rule (`feat:market.tick-size-four-significant-digits`).
/// Any positive price in ISK cents must have at most 4 significant decimal digits after
/// stripping trailing decimal zeros (`12340.00` -> `1234` valid; `12345.00` -> `12345` invalid).
pub fn is_valid_4_sig_fig_price(price_isk: f64) -> bool {
    if !price_isk.is_finite() || price_isk <= 0.0 { return false; }
    let scaled = price_isk * 100.0;
    let cents = scaled.round() as i64;
    if cents <= 0 || (scaled - (cents as f64)).abs() > 1e-4 { return false; }
    let mut rem = cents;
    while rem > 0 && rem % 10 == 0 { rem /= 10; }
    rem <= 9_999
}

/// Rounds a positive price in ISK to the nearest EVE 4-significant-figure tick (`#657`).
/// Guarantees [`is_valid_4_sig_fig_price`] holds for the returned value for all positive finite inputs.
pub fn round_to_4_sig_figs(price_isk: f64) -> f64 {
    if !price_isk.is_finite() || price_isk <= 0.0 {
        return price_isk;
    }
    let scaled_cents = (price_isk * 100.0).round();
    if !scaled_cents.is_finite() || scaled_cents < 1.0 {
        return 0.01;
    }
    let mut cents = scaled_cents as i128;
    let mut step: i128 = 1;
    while cents / step > 9_999 {
        step *= 10;
    }
    cents = ((cents + step / 2) / step) * step;
    if cents / step > 9_999 {
        step *= 10;
        cents = ((cents + step / 2) / step) * step;
    }
    (cents as f64) / 100.0
}

/// Alias for [`round_to_4_sig_figs`] clamping non-positive inputs to `0.01` ISK.
pub fn round_to_4_sig_fig_price(price_isk: f64) -> f64 {
    if !price_isk.is_finite() || price_isk <= 0.0 {
        return 0.01;
    }
    round_to_4_sig_figs(price_isk)
}

/// Max jump distance allowed by remote market skills (`Procurement` `16594`, `Marketing` `16598`,
/// `Daytrading` `16595`, `Visibility` `3447`):
/// Level 0 = station only (`-1`), Level 1 = solar system (`0`), Level 2 = 5 jumps,
/// Level 3 = 10 jumps, Level 4 = 20 jumps, Level 5 = entire region (`32767`).
pub fn max_remote_jumps_for_skill_level(level: u8) -> i64 {
    match level { 0 => -1, 1 => 0, 2 => 5, 3 => 10, 4 => 20, _ => 32_767, }
}

/// Computes exact integer sales tax in ISK cents (`i128` parts-per-million rounded to nearest cent)
/// from the seller's own Accounting (`16622`) skill level (`R21-P1-4`).
pub fn compute_sales_tax_cents(fill_gross: IskCents, seller_acct_lvl: u8) -> IskCents {
    let tax_rate = compute_sales_tax_rate(seller_acct_lvl);
    let tax_ppm = (tax_rate * 1_000_000.0).round() as i128;
    IskCents((((fill_gross.0 as i128) * tax_ppm + 500_000) / 1_000_000) as i64)
}

/// Computes V24 order modification relist fee in ISK cents (`feat:market.order-modify-relist-fee`):
/// `max(100 ISK, (0.50 - 0.06 * adv_broker_lvl) * broker_rate * new_total + max(0, new_total - old_total) * broker_rate)`.
pub fn compute_relist_fee_cents(
    old_price: IskCents,
    new_price: IskCents,
    vol_remaining: i32,
    broker_rate: f64,
    adv_broker_lvl: u8,
) -> IskCents {
    let qty = (vol_remaining.max(0)) as i64;
    let old_total = old_price.checked_mul_qty(qty).unwrap_or(IskCents(0));
    let new_total = new_price.checked_mul_qty(qty).unwrap_or(IskCents(0));
    let discount_factor = 0.50 - 0.06 * (adv_broker_lvl.min(5) as f64);
    let base_value = (new_total.0 as f64) * broker_rate * discount_factor;
    let inc_cents = (new_total.0 - old_total.0).max(0);
    let delta_value = (inc_cents as f64) * broker_rate;
    let raw = IskCents((base_value + delta_value).round() as i64);
    raw.max(IskCents(10_000)) // 100.00 ISK minimum fee floor
}


/// Returns `true` when `o` is a non-NPC active order whose duration has elapsed as of `now_unix`.
pub(crate) fn is_order_expired(
    snap: &eve_db::WorldStateSnapshot,
    o: &MarketOrderRecord,
    now_unix: u64,
) -> bool {
    if o.is_npc || o.vol_remaining <= 0 {
        return false;
    }
    let has_meta = snap.market_order_meta.contains_key(&o.order_id)
        || snap
            .owner_notes
            .contains_key(&-(4_000_000_000_000_i64.saturating_add(o.order_id.abs())));
    if !has_meta {
        return false;
    }
    let meta = load_market_order_meta(snap, o, now_unix);
    let dur_secs = (meta.duration.max(1) as u64).saturating_mul(86_400);
    meta.issue_unix.saturating_add(dur_secs) <= now_unix
}

/// Sweeps expired non-NPC orders (`issue_unix + duration * 86_400 <= now_unix`), refunding buy
/// order escrow or returning sell order items to hangar/deliveries (`feat:market.order-expiry-history`).
pub(crate) fn has_expired_orders(snap: &eve_db::WorldStateSnapshot, now_unix: u64) -> bool {
    snap.market_orders
        .values()
        .any(|o| is_order_expired(snap, o, now_unix))
}

pub(crate) fn sweep_expired_orders(
    snap: &mut eve_db::WorldStateSnapshot,
    now_unix: u64,
) -> Vec<(i64, i64, bool, TypeId, i64)> {
    sweep_expired_orders_filtered(snap, now_unix, None)
}

pub(crate) fn sweep_expired_orders_filtered(
    snap: &mut eve_db::WorldStateSnapshot,
    now_unix: u64,
    owner_filter: Option<(i64, Option<i64>)>,
) -> Vec<(i64, i64, bool, TypeId, i64)> {
    let candidate_ids: Vec<i64> = snap.market_orders.values().filter(|o| {
        is_order_expired(snap, o, now_unix)
            && owner_filter.is_none_or(|(cid, corp_opt)| o.owner_id == cid || corp_opt == Some(o.owner_id))
    }).map(|o| o.order_id).collect();
    let mut expired = Vec::new();
    for oid in candidate_ids {
        let Some(order) = snap.market_orders.get(&oid).cloned() else { continue; };
        let mut meta = load_market_order_meta(snap, &order, now_unix);
        if !is_order_expired(snap, &order, now_unix) { continue; }
        if order.is_bid {
            if order.escrow.0 > 0 {
                if let Some(ch) = snap.characters.get_mut(&order.owner_id) {
                    ch.balance = ch.balance.checked_add(order.escrow).unwrap_or(ch.balance);
                    let bal = ch.balance;
                    snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
                        owner_id: order.owner_id,
                        entry_type: "MarketOrderExpireRefund",
                        amount: order.escrow,
                        balance_after: bal,
                        reason: format!("Refunded escrow for expired buy order {oid}"),
                        meta: eve_db::ledger::JournalMeta::new(eve_db::ledger::ref_types::MARKET_ESCROW, 0, order.owner_id, now_unix)
                            .with_context(eve_db::ledger::JournalContext::MarketOrder, oid),
                    });
                } else if let Some(corp) = snap.corporations.get_mut(&order.owner_id) {
                    let div_id = meta.account_key.map(|ak| (ak.saturating_sub(999)).clamp(1, 7) as u8).unwrap_or(1);
                    let bal = corp.credit_division(div_id, order.escrow);
                    snap.append_journal(
                        order.owner_id,
                        "MarketOrderExpireRefund",
                        order.escrow,
                        bal,
                        format!("Refunded escrow for expired corporate buy order {oid}"),
                    );
                }
            }
        } else {
            let is_corp_owner = snap.corporations.contains_key(&order.owner_id);
            if !is_corp_owner && order.type_id == PLEX_TYPE_ID {
                let _ = snap.adjust_plex_vault(order.owner_id, order.vol_remaining as i64);
            } else {
                let target_flag = if is_corp_owner { InventoryFlag::Deliveries } else { InventoryFlag::Hangar };
                let existing = snap
                    .items
                    .items_in_location_with_flag(order.station_id, target_flag)
                    .find(|i| {
                        i.owner_id == order.owner_id
                            && i.type_id == order.type_id
                            && !i.singleton
                    })
                    .map(|i| i.item_id);
                if let Some(eid) = existing {
                    if let Some(it) = snap.items.get_mut(&eid) {
                        it.quantity = it.quantity.saturating_add(order.vol_remaining);
                        it.version += 1;
                    }
                } else { snap.next_entity_id += 1;
                    let nid = snap.next_entity_id;
                    snap.items.insert(
                        nid,
                        InventoryItemRecord {
                            item_id: nid,
                            type_id: order.type_id,
                            owner_id: order.owner_id,
                            location_id: order.station_id,
                            flag: target_flag,
                            quantity: order.vol_remaining,
                            singleton: false,
                            version: 1,
                            ..Default::default()
                        },
                    );
                }
            }
        }
        if let Some(o_mut) = snap.market_orders.get_mut(&oid) { o_mut.vol_remaining = 0; o_mut.escrow = IskCents(0); }
        meta.order_state = Some(4); // 4 = Expired
        meta.final_vol_remaining = Some(order.vol_remaining);
        meta.closed_unix = Some(now_unix);
        save_market_order_meta(snap, oid, meta);
        expired.push((oid, order.owner_id, order.is_bid, order.type_id, order.station_id));
    }
    expired
}

pub(crate) fn sweep_and_notify_expired_for_char(ctx: &ServerContext, char_id: i64) {
    let now = ctx.now_unix();
    let swept = ctx.db.with_mut_snapshot(|s| {
        let corp_id = s.characters.get(&char_id).map(|c| c.corporation_id);
        sweep_expired_orders_filtered(s, now, Some((char_id, corp_id)))
    });
    if !swept.is_empty() {
        emit_expired_order_notifications(ctx, &swept);
    }
}

/// Sweeps all expired market orders across the snapshot and notifies owners (`#736`).
pub fn sweep_expired_orders_and_notify(ctx: &ServerContext, now_unix: u64) -> usize {
    if !ctx.db.with_snapshot(|snap| has_expired_orders(snap, now_unix)) {
        return 0;
    }
    let swept = ctx.db.with_mut_snapshot(|snap| sweep_expired_orders(snap, now_unix));
    let count = swept.len();
    if !swept.is_empty() {
        emit_expired_order_notifications(ctx, &swept);
    }
    count
}

pub(crate) fn emit_expired_order_notifications(ctx: &ServerContext, expired: &[(i64, i64, bool, TypeId, i64)]) {
    for (oid, owner_id, is_bid, type_id, station_id) in expired {
        super::market_trading::notify_own_order_changed(ctx, *owner_id, 0, *oid, "Expiry");
        let is_corp = ctx.db.with_snapshot(|snap| snap.corporations.contains_key(owner_id));
        if !*is_bid {
            let item_received = crate::router::notify_registry::OnMarketItemReceived {
                item_id: *oid,
                type_id: *type_id as i64,
                flag: 4,
                location_id: *station_id,
            };
            if is_corp {
                ctx.emit_typed_with_id_type(
                    NotificationTarget::Corporation(*owner_id),
                    "corpid",
                    item_received,
                );
            } else {
                ctx.emit_typed(NotificationTarget::Character(*owner_id), item_received);
            }
        }
    }
}

struct ValidatedModifyOrder {
    order: MarketOrderRecord,
    meta: MarketOrderMeta,
    is_corp_order: bool,
    caller_corp_id: i64,
    broker_lvl: u8,
    adv_broker_lvl: u8,
    daytrading_lvl: u8,
    procurement_lvl: u8,
    marketing_lvl: u8,
    visibility_lvl: u8,
}

#[allow(clippy::too_many_arguments)]
fn validate_modify_order_preconditions(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    method: &str,
    order_id: i64,
    char_id: i64,
    now_unix: u64,
    docked_station_opt: Option<i64>,
    caller_sys_opt: Option<u32>,
    caller_reg_opt: Option<u32>,
    new_range_opt: Option<i64>,
    account_key_opt: Option<u16>,
    check_upwell_readonly: bool,
) -> Result<ValidatedModifyOrder, BridgeRpcError> {
    let Some(order) = snap.market_orders.get(&order_id).cloned() else {
        return Err(rpc_err("OrderNotFound", format!("Market order {order_id} not found")));
    };
    if method == "ModifyPlexCharOrder" && order.type_id != PLEX_TYPE_ID {
        return Err(rpc_err("InvalidPlexOrder", format!("Order {order_id} is not a PLEX order")));
    }
    if order.vol_remaining <= 0 || order.is_npc || is_order_expired(snap, &order, now_unix) {
        return Err(rpc_err("OrderAlreadyFilled", format!("Order {order_id} is no longer active")));
    }
    let caller_corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
    let is_corp_order = order.owner_id == caller_corp_id && order.owner_id != char_id;
    if order.owner_id != char_id && !is_corp_order {
        return Err(rpc_err("OrderOwnershipViolation", format!("Order {order_id} does not belong to character {char_id}")));
    }
    let mut meta = load_market_order_meta(snap, &order, 0);
    if is_corp_order {
        if !snap.corporations.contains_key(&caller_corp_id) {
            return Err(rpc_err("CorporationNotFound", "Corporation not found"));
        }
        let is_original_placer = snap
            .market_order_meta
            .get(&order_id)
            .and_then(|m| m.issued_by)
            == Some(char_id);
        if !is_original_placer {
            crate::services::market_trading::market_orders_corp_auth::require_corp_market_order_role(
                snap,
                caller_corp_id,
                char_id,
                meta.account_key.unwrap_or(1000),
                now_unix,
            )?;
        }
    }

    if now_unix < meta.issue_unix.saturating_add(300) {
        return Err(rpc_err("OrderModificationCooldown", "Orders cannot be modified within 5 minutes (300 seconds) of creation or last modification"));
    }

    let sk = snap.skills.get(&char_id);
    let broker_lvl = sk.and_then(|m| m.get(&3446)).map(|s| s.level).unwrap_or(0);
    let adv_broker_lvl = sk.and_then(|m| m.get(&16597)).map(|s| s.level).unwrap_or(0);
    let daytrading_lvl = sk.and_then(|m| m.get(&16595)).map(|s| s.level).unwrap_or(0);
    let procurement_lvl = sk.and_then(|m| m.get(&16594)).map(|s| s.level).unwrap_or(0);
    let marketing_lvl = sk.and_then(|m| m.get(&16598)).map(|s| s.level).unwrap_or(0);
    let visibility_lvl = sk.and_then(|m| m.get(&3447)).map(|s| s.level).unwrap_or(0);

    // Remote order modification range check (`Daytrading` `16595`)
    if docked_station_opt != Some(order.station_id) {
        let max_jumps = max_remote_jumps_for_skill_level(daytrading_lvl);
        if max_jumps < 0 {
            return Err(rpc_err("DaytradingSkillRequired", "Daytrading skill is required to modify market orders remotely"));
        }
        if caller_reg_opt != Some(order.region_id) && order.type_id != PLEX_TYPE_ID {
            return Err(rpc_err("DaytradingSkillRequired", "Cannot modify market orders outside current region"));
        }
        let order_sys = resolve_station_solar_system(ctx, snap, order.station_id);
        let jumps = match (caller_sys_opt, order_sys) {
            (Some(cs), Some(os)) if cs == os => 0,
            (Some(cs), Some(os)) => {
                let c_const = ctx.sde.solar_systems.get(&cs).map(|s| s.constellation_id);
                let o_const = ctx.sde.solar_systems.get(&os).map(|s| s.constellation_id);
                if c_const.is_some() && c_const == o_const { 3 } else { 10 }
            }
            _ => 0,
        };
        if jumps > max_jumps {
            return Err(rpc_err("DaytradingSkillRequired", format!(
                "Daytrading level {daytrading_lvl} allows max {max_jumps} jumps, order station is {jumps} jumps away"
            )));
        }
    }

    // Remote buy order `Visibility` (`3447`) check if updating buy range remotely
    if let Some(new_r) = new_range_opt {
        if order.is_bid && docked_station_opt != Some(order.station_id) && new_r >= 0 {
            let max_vis_range = max_remote_jumps_for_skill_level(visibility_lvl);
            if new_r > max_vis_range {
                return Err(rpc_err("VisibilitySkillRequired", format!(
                    "Visibility level {visibility_lvl} allows max buy range {max_vis_range}, requested {new_r}"
                )));
            }
        }
        meta.range = new_r;
    }
    if meta.account_key.is_none() {
        if let Some(ak) = account_key_opt {
            meta.account_key = Some(ak);
        }
    }
    if check_upwell_readonly {
        let _ = crate::services::structure_profile_services::check_upwell_market_access_and_rate(
            ctx, snap, order.station_id, char_id, now_unix, "MarketHubOffline",
        )?;
    }
    Ok(ValidatedModifyOrder {
        order,
        meta,
        is_corp_order,
        caller_corp_id,
        broker_lvl,
        adv_broker_lvl,
        daytrading_lvl,
        procurement_lvl,
        marketing_lvl,
        visibility_lvl,
    })
}

fn plex_hangar_consume_options(char_id: i64, station_id: i64) -> eve_db::ConsumeExactOptions {
    let mut opts = eve_db::ConsumeExactOptions::for_character_stack(char_id);
    opts.required_location_id = Some(station_id);
    opts.required_flag = Some(InventoryFlag::Hangar);
    // Indexed `items_in_location` checks emptiness in `find_sellable_plex_hangar_stack`,
    // avoiding `eve-db::is_container_non_empty`'s full `.items` scan inside the same tx.
    opts.reject_non_empty_container = false;
    opts
}

fn is_sellable_plex_hangar_stack(
    snap: &eve_db::WorldStateSnapshot,
    item: &InventoryItemRecord,
    opts: &eve_db::ConsumeExactOptions,
) -> bool {
    item.type_id == PLEX_TYPE_ID
        && item.quantity > 0
        && snap.validate_item_for_consumption(item, opts).is_ok()
        && !snap
            .items
            .items_in_location(item.item_id)
            .any(|other| other.item_id != item.item_id && other.quantity > 0)
}

fn find_sellable_plex_hangar_stack(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    station_id: i64,
    qty_i32: i32,
) -> Option<i64> {
    let opts = plex_hangar_consume_options(char_id, station_id);
    snap.items
        .items_in_location_with_flag(station_id, InventoryFlag::Hangar)
        .filter(|i| i.quantity >= qty_i32 && is_sellable_plex_hangar_stack(snap, i, &opts))
        .min_by_key(|i| i.item_id)
        .map(|i| i.item_id)
}

fn resolve_plex_hangar_consumptions(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    station_id: i64,
    qty_i32: i32,
    preferred_item_id: Option<i64>,
) -> Option<Vec<(i64, i32)>> {
    let opts = plex_hangar_consume_options(char_id, station_id);
    if let Some(pref_id) = preferred_item_id {
        if let Some(item) = snap.items.get(&pref_id) {
            if item.quantity >= qty_i32 && is_sellable_plex_hangar_stack(snap, item, &opts) {
                return Some(vec![(pref_id, qty_i32)]);
            }
        }
    }
    if let Some(hid) = find_sellable_plex_hangar_stack(snap, char_id, station_id, qty_i32) {
        return Some(vec![(hid, qty_i32)]);
    }
    // When PLEX in the docked station hangar is split across multiple unlocked stacks whose
    // combined quantity covers the order, consume them deterministically before touching Vault
    // (never mix partial hangar stacks with Vault so Vault-only fallback tests stay intact).
    let mut stacks: Vec<(i64, i32)> = snap
        .items
        .items_in_location_with_flag(station_id, InventoryFlag::Hangar)
        .filter(|i| is_sellable_plex_hangar_stack(snap, i, &opts))
        .map(|i| (i.item_id, i.quantity))
        .collect();
    stacks.sort_by_key(|&(iid, _)| (Some(iid) != preferred_item_id, iid));
    let mut plan = Vec::new();
    let mut remaining = qty_i32;
    for (iid, avail) in stacks {
        if remaining <= 0 {
            break;
        }
        let take = remaining.min(avail);
        if take > 0 {
            plan.push((iid, take));
            remaining -= take;
        }
    }
    (remaining == 0).then_some(plan)
}

pub(crate) fn insufficient_plex_balance_error(vault_plex: i64, quantity: i64) -> BridgeRpcError {
    BridgeRpcError {
        code: "InsufficientPlexBalance".into(),
        message: format!(
            "Insufficient PLEX in vault ({vault_plex}) or hangar to sell {quantity} PLEX"
        ),
        client_error: None,
    }
}

fn resolve_plex_sell_source_checked(
    snap: &eve_db::WorldStateSnapshot,
    hangar_station_id: Option<i64>,
    preferred_item_id: Option<i64>,
    char_id: i64,
    quantity: i64,
    qty_i32: i32,
) -> Result<Option<(Vec<(i64, i32)>, i64)>, BridgeRpcError> {
    // Only docked callers selling at their docked station may consume station/structure hangar
    // PLEX stacks: undocked callers (or orders explicitly targeting another stationID) resolve
    // strictly from global PLEX Vault so `JITA_STATION_ID` fallback never permits remote hangar
    // consumption. When docked at the target station, prefer matching sellable station-hangar
    // PLEX stack(s) — honoring explicit `itemID` first — before falling back to PLEX Vault
    // (V24 "Sell PLEX for ISK" withdraws into `InventoryFlag::Hangar` first).
    if let Some(docked_id) = hangar_station_id {
        if let Some(plan) = resolve_plex_hangar_consumptions(
            snap,
            char_id,
            docked_id,
            qty_i32,
            preferred_item_id,
        ) {
            return Ok(Some((plan, docked_id)));
        }
    }
    let vault_plex = snap.plex_vault_balance(char_id);
    if vault_plex >= quantity {
        return Ok(None);
    }
    Err(insufficient_plex_balance_error(vault_plex, quantity))
}

pub(crate) fn pending_expired_personal_plex_sell_refund(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    now_unix: u64,
) -> i64 {
    if snap.corporations.contains_key(&char_id) {
        return 0;
    }
    snap.market_orders
        .values()
        .filter(|o| {
            !o.is_bid
                && o.owner_id == char_id
                && o.type_id == PLEX_TYPE_ID
                && o.vol_remaining > 0
                && is_order_expired(snap, o, now_unix)
        })
        .map(|o| o.vol_remaining as i64)
        .sum()
}

#[allow(clippy::too_many_arguments)]
fn validate_plex_sell_preconditions(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    station_id: i64,
    hangar_station_id: Option<i64>,
    preferred_item_id: Option<i64>,
    char_id: i64,
    quantity: i64,
    qty_i32: i32,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    let _ = crate::services::structure_profile_services::check_upwell_market_access_and_rate(
        ctx, snap, station_id, char_id, now_unix, "MarketHubOffline",
    )?;
    if resolve_plex_sell_source_checked(
        snap,
        hangar_station_id,
        preferred_item_id,
        char_id,
        quantity,
        qty_i32,
    )
    .is_err()
    {
        let vault_plex = snap.plex_vault_balance(char_id);
        let pending_refund = pending_expired_personal_plex_sell_refund(snap, char_id, now_unix);
        if vault_plex.saturating_add(pending_refund) < quantity {
            return Err(insufficient_plex_balance_error(vault_plex, quantity));
        }
    }
    Ok(())
}

struct ParsedPlexSellArgs {
    price_isk: f64,
    quantity: i64,
    duration_days: i64,
    requested_item_id: Option<i64>,
    requested_station_id: Option<i64>,
}

fn plex_item_field<'a>(rep: &'a PyRep, key: &str) -> Option<&'a PyRep> {
    match rep {
        PyRep::KeyVal(kv) => kv.get(key),
        PyRep::Dict(entries) => entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v),
        _ => None,
    }
}

fn parse_plex_sell_order_args(
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<ParsedPlexSellArgs, BridgeRpcError> {
    let rpc = RpcArgs::new(args, kwargs);
    if let Some(item @ (PyRep::KeyVal(_) | PyRep::Dict(_))) = args.first() {
        let parse_item_fields = || -> Result<ParsedPlexSellArgs, String> {
            if let Some(tid) = plex_item_field(item, "typeID").and_then(PyRep::as_i64) {
                if tid != i64::from(PLEX_TYPE_ID) {
                    return Err(format!(
                        "PlacePlexSellOrder requires PLEX typeID {PLEX_TYPE_ID}, got {tid}"
                    ));
                }
            }
            let price_isk = match plex_item_field(item, "price") {
                Some(PyRep::Real(v)) if v.is_finite() => *v,
                Some(PyRep::Integer(v)) => *v as f64,
                _ => return Err("PlacePlexSellOrder requires finite positive price".into()),
            };
            let quantity = match plex_item_field(item, "quantity") {
                Some(PyRep::Integer(v)) => *v,
                _ => return Err("PlacePlexSellOrder requires integer quantity".into()),
            };
            let duration_days = match plex_item_field(item, "duration") {
                Some(PyRep::Integer(v)) => *v,
                Some(_) => return Err("duration must be an integer".into()),
                None => rpc
                    .opt_i64(2, "duration")
                    .map_err(|e| e.message)?
                    .unwrap_or(90),
            };
            let requested_item_id = plex_item_field(item, "itemID")
                .and_then(PyRep::as_i64)
                .filter(|&id| id > 0);
            let requested_station_id = plex_item_field(item, "stationID")
                .and_then(PyRep::as_i64)
                .filter(|&id| id > 0);
            Ok(ParsedPlexSellArgs {
                price_isk,
                quantity,
                duration_days,
                requested_item_id,
                requested_station_id,
            })
        };
        return parse_item_fields().map_err(|msg| rpc_err("InvalidMarketOrder", msg));
    }
    Ok(ParsedPlexSellArgs {
        price_isk: rpc.req_positive_f64(0, "price")?,
        quantity: rpc.req_positive_i64(1, "quantity")?,
        duration_days: rpc.opt_i64(2, "duration")?.unwrap_or(90),
        requested_item_id: None,
        requested_station_id: None,
    })
}

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service == "contractProxy" || service == "contractMgr" {
        if let Some(res) = super::contracts_service::handle(ctx, session, service, method, args, _kwargs) {
            return Some(res);
        }
    }

    if service == "marketProxy" {
        match method {
            "StartupCheck" => {
                if let Err(e) = ServerContext::require_character(session) {
                    return Some(Err(e));
                }
                let now_unix = ctx.now_unix();
                let (needs_mutation, cached_npc_count) = ctx.db.with_snapshot(|snap| {
                    let has_depleted_npc = snap
                        .market_orders
                        .values()
                        .any(|o| o.is_npc && o.vol_remaining < o.vol_entered);
                    let needs_sleeper_seed =
                        crate::world_seeder::needs_sleeper_blue_loot_seed(snap, &ctx.sde);
                    let has_expired = has_expired_orders(snap, now_unix);
                    let npc_count = snap.market_orders.values().filter(|o| o.is_npc).count() as i64;
                    (has_depleted_npc || needs_sleeper_seed || has_expired, npc_count)
                });
                let (npc_count, swept_count) = if !needs_mutation {
                    (cached_npc_count, 0)
                } else {
                    let (npc_count, swept_list) = ctx.db.with_mut_snapshot(|snap| {
                        // 1. Replenish depleted NPC seeded orders (`feat:market.npc-seeded-orders`)
                        let npc_meta = MarketOrderMeta { range: 32767, duration: 365, issue_unix: now_unix, order_state: None, account_key: None, final_vol_remaining: None, closed_unix: None };
                        let sleeper_meta = MarketOrderMeta { range: -1, duration: 365, issue_unix: now_unix, order_state: None, account_key: None, final_vol_remaining: None, closed_unix: None };
                        let npc_ids: Vec<i64> = snap
                            .market_orders
                            .values()
                            .filter(|o| o.is_npc && o.vol_remaining < o.vol_entered)
                            .map(|o| o.order_id)
                            .collect();
                        for oid in npc_ids {
                            let mut is_sleeper = false;
                            if let Some(o_mut) = snap.market_orders.get_mut(&oid) {
                                o_mut.vol_remaining = o_mut.vol_entered.max(10_000);
                                is_sleeper = is_permanent_npc_sleeper_buy_order(o_mut);
                            }
                            save_market_order_meta(
                                snap,
                                oid,
                                if is_sleeper { sleeper_meta } else { npc_meta },
                            );
                        }
                        // 2. Replenish permanent NPC buy orders for Sleeper blue loot at selected CONCORD/DED stations
                        let _ = crate::world_seeder::seed_sleeper_blue_loot_buy_orders_in_snap(
                            snap, &ctx.sde, None,
                        );
                        let swept = sweep_expired_orders(snap, now_unix);
                        let total_npc = snap.market_orders.values().filter(|o| o.is_npc).count() as i64;
                        (total_npc, swept)
                    });
                    let swept_count = swept_list.len() as i64;
                    emit_expired_order_notifications(ctx, &swept_list);
                    (npc_count, swept_count)
                };
                return Some(Ok(PyRep::keyval([
                    ("status", PyRep::String("ok".into())),
                    ("npcOrdersActive", PyRep::Integer(npc_count)),
                    ("sleeperBuyOrdersSeeded", PyRep::Bool(true)),
                    ("expiredOrdersSwept", PyRep::Integer(swept_count)),
                ])));
            }

            "GetSystemAsks" => {
                let (_, char_id) = match ServerContext::require_character(session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let Some(solar_system_id) = args.first().and_then(|a| a.as_i64()).map(|v| v as u32)
                    .or(session.solar_system_id)
                else {
                    return Some(Err(rpc_err("NoSolarSystem", "GetSystemAsks requires an active solarSystemID")));
                };
                let now_unix = ctx.now_unix();
                let rows = ctx.db.with_snapshot(|snap| {
                    crate::services::market_trading::best_asks_to_summary_rows(
                        snap.market_orders.values().filter(|o| {
                            !o.is_bid
                                && o.vol_remaining > 0
                                && !is_order_expired(snap, o, now_unix)
                                && resolve_station_solar_system(ctx, snap, o.station_id)
                                    == Some(solar_system_id)
                                && crate::services::market_trading::can_caller_view_upwell_market_orders(
                                    ctx,
                                    snap,
                                    char_id,
                                    o.station_id,
                                    now_unix,
                                )
                        }),
                    )
                });
                return Some(Ok(DBRowDescriptor::market_summary_header().build_cindexed_rowset("typeID", rows)));
            }

            "GetHistoryForManyTypeIDs" => {
                let region_id = session.region_id.unwrap_or(THE_FORGE_REGION_ID);
                let Some((tids, is_python_set)) = crate::services::market_price_history::extract_type_ids_arg(args.first()) else {
                    return Some(Err(rpc_err("InvalidArgument", "GetHistoryForManyTypeIDs requires a list or set of typeIDs")));
                };
                let now_unix = crate::services::market_price_history::client_history_partition_cutoff_unix(ctx);
                let entries = ctx.db.with_snapshot(|snap| {
                    let hdr = DBRowDescriptor::market_history_header();
                    let mut out = Vec::with_capacity(tids.len());
                    for tid in tids {
                        let parsed_tid = TypeId::try_from(tid).ok();
                        let val = if is_python_set {
                            let (old_rows, new_rows) = match parsed_tid {
                                Some(type_id) if type_id == PLEX_TYPE_ID => {
                                    crate::services::market_price_history::build_partitioned_global_price_history_rows(
                                        snap, PLEX_TYPE_ID, now_unix,
                                    )
                                }
                                Some(type_id) => {
                                    crate::services::market_price_history::build_partitioned_price_history_rows(
                                        snap, type_id, region_id, now_unix,
                                    )
                                }
                                None => (Vec::new(), Vec::new()),
                            };
                            PyRep::Tuple(vec![hdr.build_crowset(old_rows), hdr.build_crowset(new_rows)])
                        } else {
                            let rows = match parsed_tid {
                                Some(type_id) if type_id == PLEX_TYPE_ID => {
                                    crate::services::market_price_history::build_global_price_history_rows(snap, PLEX_TYPE_ID)
                                }
                                Some(type_id) => {
                                    crate::services::market_price_history::build_price_history_rows(snap, type_id, region_id)
                                }
                                None => Vec::new(),
                            };
                            hdr.build_crowset(rows)
                        };
                        out.push((PyRep::Integer(tid), val));
                    }
                    out
                });
                return Some(Ok(PyRep::Dict(entries)));
            }

            "GetCorporationOrders" => {
                let (_, char_id) = match ServerContext::require_character(session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let caller_corp_id = session
                    .corporation_id
                    .or_else(|| ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.corporation_id)))
                    .unwrap_or(0);
                if let Some(req_corp_id) = args.first().and_then(|a| a.as_i64()).filter(|&v| v > 0) {
                    if req_corp_id != caller_corp_id && !session.has_gm_role() {
                        return Some(Err(rpc_err(
                            "AccessDenied",
                            "Cannot query market orders of a foreign corporation",
                        )));
                    }
                }
                let now_unix = ctx.now_unix();
                let rows = ctx.db.with_snapshot(|snap| {
                    let corp_id = args.first().and_then(|a| a.as_i64()).filter(|&v| v > 0)
                        .unwrap_or(caller_corp_id);
                    let mut orders: Vec<&MarketOrderRecord> = snap.market_orders.values()
                        .filter(|o| {
                            o.owner_id == corp_id
                                && !o.is_npc
                                && o.vol_remaining > 0
                                && !is_order_expired(snap, o, now_unix)
                        })
                        .collect();
                    orders.sort_by_key(|o| o.order_id);
                    orders.into_iter().map(|o| {
                            let meta = load_market_order_meta(snap, o, now_unix);
                            let acct_key = meta.account_key.unwrap_or(1000) as i64;
                            let issued_by = snap.market_order_meta.get(&o.order_id).and_then(|m| m.issued_by).unwrap_or_else(|| {
                                snap.corporations.get(&corp_id).map(|c| c.ceo_id).filter(|&id| id > 0).unwrap_or(char_id)
                            });
                            let (sys_id, const_id) = crate::services::market_price_history::resolve_station_solar_and_constellation(ctx, snap, o.station_id);
                            vec![
                                PyRep::Integer(o.order_id), PyRep::Integer(o.type_id as i64), PyRep::Integer(issued_by),
                                PyRep::Integer(o.region_id as i64), PyRep::Integer(o.station_id), PyRep::Integer(meta.range),
                                PyRep::Bool(o.is_bid), PyRep::Real(o.price.to_wire_f64()), PyRep::Integer(o.vol_entered as i64),
                                PyRep::Integer(o.vol_remaining as i64), PyRep::Integer(unix_to_filetime(meta.issue_unix)),
                                PyRep::Integer(1), PyRep::Integer(o.min_volume as i64), PyRep::Bool(false),
                                PyRep::Integer(acct_key), PyRep::Integer(meta.duration), PyRep::Bool(true),
                                PyRep::Integer(sys_id as i64), PyRep::Real(o.escrow.to_wire_f64()),
                                PyRep::Integer(acct_key), PyRep::Integer(const_id as i64),
                            ]
                        }).collect()
                });
                return Some(Ok(PyRep::rowset(
                    vec![
                        "orderID", "typeID", "charID", "regionID", "stationID", "range", "bid", "price",
                        "volEntered", "volRemaining", "issueDate", "orderState", "minVolume", "contraband",
                        "accountID", "duration", "isCorp", "solarSystemID", "escrow", "keyID", "constellationID",
                    ],
                    rows,
                )));
            }

            "GetMarketOrderHistory" => {
                let (_, char_id) = match ServerContext::require_character(session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let rpc = RpcArgs::new(args, _kwargs);
                let include_corp = match rpc.opt_boolish(0, "isCorp") {
                    Ok(v) => v.unwrap_or(false),
                    Err(e) => return Some(Err(e)),
                };
                let now_unix = ctx.now_unix();
                let rows = ctx.db.with_snapshot(|snap| {
                    let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
                    let mut orders: Vec<MarketOrderRecord> = snap
                        .market_orders
                        .values()
                        .filter(|o| {
                            !o.is_npc
                                && (o.owner_id == char_id || (include_corp && o.owner_id == corp_id))
                                && (o.vol_remaining == 0 || is_order_expired(snap, o, now_unix))
                        })
                        .cloned()
                        .collect();
                    orders.sort_by_key(|o| o.order_id);
                    orders
                        .into_iter()
                        .filter_map(|o| {
                            let meta = load_market_order_meta(snap, &o, now_unix);
                            let unswept_expired =
                                o.vol_remaining > 0 && is_order_expired(snap, &o, now_unix);
                            if meta
                                .closed_unix
                                .is_some_and(|c| now_unix.saturating_sub(c) > 90 * 86_400)
                            {
                                return None;
                            }
                            let expired_at = meta
                                .issue_unix
                                .saturating_add((meta.duration.max(1) as u64).saturating_mul(86_400));
                            let state_code = if unswept_expired {
                                4
                            } else if let Some(st) = meta.order_state {
                                st as i64
                            } else {
                                let oid_tag = format!("order {}", o.order_id);
                                let was_cancelled = snap.wallet_journal.iter().any(|j| {
                                    j.character_id == o.owner_id
                                        && j.entry_type == "MarketOrderCancelRefund"
                                        && j.reason.contains(&oid_tag)
                                });
                                let was_expired = snap.wallet_journal.iter().any(|j| {
                                    j.character_id == o.owner_id
                                        && j.entry_type == "MarketOrderExpireRefund"
                                        && j.reason.contains(&oid_tag)
                                });
                                if was_expired { 4 } else if was_cancelled { 3 } else { 2 }
                            };
                            let final_vol = if unswept_expired {
                                meta.final_vol_remaining.unwrap_or(o.vol_remaining)
                            } else {
                                meta.final_vol_remaining.unwrap_or(0)
                            };
                            let is_corp = o.owner_id != char_id;
                            let acct_key = meta.account_key.unwrap_or(1000) as i64;
                            let last_change = unix_to_filetime(
                                meta.closed_unix
                                    .unwrap_or(if unswept_expired { expired_at } else { now_unix }),
                            );
                            let (sys_id, const_id) = crate::services::market_price_history::resolve_station_solar_and_constellation(ctx, snap, o.station_id);
                            Some(vec![
                                PyRep::Integer(o.order_id), PyRep::Integer(o.type_id as i64), PyRep::Integer(char_id),
                                PyRep::Integer(o.region_id as i64), PyRep::Integer(o.station_id), PyRep::Integer(meta.range),
                                PyRep::Bool(o.is_bid), PyRep::Real(o.price.to_wire_f64()), PyRep::Integer(o.vol_entered as i64),
                                PyRep::Integer(final_vol as i64),
                                PyRep::Integer(unix_to_filetime(meta.issue_unix)), PyRep::Integer(state_code),
                                PyRep::Integer(o.min_volume as i64), PyRep::Bool(false), PyRep::Integer(acct_key),
                                PyRep::Integer(meta.duration), PyRep::Bool(is_corp), PyRep::Integer(sys_id as i64),
                                PyRep::Real(0.0), PyRep::Integer(last_change), PyRep::Integer(acct_key), PyRep::Integer(const_id as i64),
                            ])
                        }).collect()
                });
                return Some(Ok(PyRep::rowset(
                    vec![
                        "orderID", "typeID", "charID", "regionID", "stationID", "range", "bid", "price",
                        "volEntered", "volRemaining", "issueDate", "orderState", "minVolume", "contraband",
                        "accountID", "duration", "isCorp", "solarSystemID", "escrow", "lastStateChange",
                        "keyID", "constellationID",
                    ],
                    rows,
                )));
            }

            "ModifyCharOrder" | "ModifyPlexCharOrder" => {
                let (_, char_id) = match ServerContext::require_character(session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let Some(order_id) = args.first().and_then(|a| a.as_i64()) else {
                    return Some(Err(rpc_err("InvalidMarketOrder", format!("{method} requires orderID as first argument"))));
                };
                let Some(new_price_isk) = args.get(1).and_then(|a| a.as_f64()) else {
                    return Some(Err(rpc_err("InvalidMarketOrder", format!("{method} requires newPrice as second argument"))));
                };
                if !is_valid_4_sig_fig_price(new_price_isk) {
                    return Some(Err(rpc_err("InvalidPriceTickSize", format!(
                            "Price {new_price_isk} violates EVE 4-significant-figure tick size rule"
                        ))));
                }
                let new_range_opt = _kwargs.get("newRange").or_else(|| _kwargs.get("range")).and_then(|v| v.as_i64())
                    .or_else(|| args.get(6).and_then(|a| a.as_i64()));
                let account_key_opt = _kwargs.get("accountKey").and_then(|v| v.as_i64())
                    .or_else(|| args.get(2).and_then(|a| a.as_i64()).filter(|&v| (1000..=1006).contains(&v)))
                    .map(|v| v as u16);

                let now_unix = ctx.now_unix();
                let docked_station_opt = session.station_id.or(session.structure_id);
                let caller_sys_opt = session.solar_system_id;
                let caller_reg_opt = session.region_id;

                if let Err(e) = ctx.db.with_snapshot(|snap| {
                    validate_modify_order_preconditions(
                        ctx,
                        snap,
                        method,
                        order_id,
                        char_id,
                        now_unix,
                        docked_station_opt,
                        caller_sys_opt,
                        caller_reg_opt,
                        new_range_opt,
                        account_key_opt,
                        true,
                    )
                    .map(|_| ())
                }) {
                    return Some(Err(e));
                }
                let _ = sweep_expired_orders_and_notify(ctx, now_unix);

                let res = ctx.db.try_with_mut_snapshot(|snap| {
                    let ValidatedModifyOrder {
                        order,
                        mut meta,
                        is_corp_order,
                        caller_corp_id,
                        broker_lvl,
                        adv_broker_lvl,
                        daytrading_lvl,
                        procurement_lvl,
                        marketing_lvl,
                        visibility_lvl,
                    } = validate_modify_order_preconditions(
                        ctx,
                        snap,
                        method,
                        order_id,
                        char_id,
                        now_unix,
                        docked_station_opt,
                        caller_sys_opt,
                        caller_reg_opt,
                        new_range_opt,
                        account_key_opt,
                        false,
                    )?;

                    // Resolve station vs Upwell structure broker rate & per-ACL-group market access
                    let structure_info = crate::services::structure_profile_services::apply_due_profiles_and_check_upwell_market(
                        ctx, snap, order.station_id, char_id, now_unix, "MarketHubOffline",
                    )?;
                    let (broker_rate, structure_owner_opt) =
                        if let Some((st_corp_id, st_rate, pilot_bps)) = structure_info {
                            (st_rate, Some((st_corp_id, pilot_bps)))
                        } else { let st_def = ctx.sde.stations.get(&order.station_id);
                            let owner_corp = st_def.map(|s| s.owner_corporation_id).unwrap_or(0);
                            let owner_fac = st_def.and_then(|s| s.owner_faction_id);
                            let ch = snap.characters.get(&char_id);
                            let f_st = ch.and_then(|c| owner_fac.and_then(|fid| c.standings.get(&fid).copied()))
                                .unwrap_or(0.0);
                            let c_st = ch.and_then(|c| c.standings.get(&owner_corp).copied()).unwrap_or(0.0);
                            (compute_broker_fee_rate(broker_lvl, f_st, c_st), None)
                        };

                    let new_price = IskCents::from_f64_isk(new_price_isk);
                    let old_price = order.price;
                    let relist_fee = compute_relist_fee_cents(
                        old_price,
                        new_price,
                        order.vol_remaining,
                        broker_rate,
                        adv_broker_lvl,
                    );
                    let (owner_share, scc_surcharge) = if let Some((_, pilot_bps)) = structure_owner_opt {
                        let share = super::market_trading::structure_owner_broker_share_with_pilot(
                            snap,
                            order.station_id,
                            relist_fee,
                            pilot_bps,
                        );
                        (share, relist_fee.checked_sub(share).unwrap_or(IskCents(0)))
                    } else {
                        (IskCents(0), IskCents(0))
                    };

                    // Calculate buy order escrow delta, preserving any existing Margin Trading escrow ratio
                    let skill_escrow_fraction = if adv_broker_lvl > 0 {
                        0.75_f64.powi(adv_broker_lvl.min(5) as i32)
                    } else {
                        1.0
                    };
                    let old_total = old_price
                        .checked_mul_qty(order.vol_remaining as i64)
                        .unwrap_or(IskCents(0));
                    let existing_ratio = if order.is_bid
                        && old_total.0 > 0
                        && order.escrow.0 > 0
                        && order.escrow.0 < old_total.0
                    {
                        (order.escrow.0 as f64 / old_total.0 as f64).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let escrow_fraction = skill_escrow_fraction.min(existing_ratio);
                    let new_escrow = if order.is_bid {
                        let full = new_price.checked_mul_qty(order.vol_remaining as i64)
                            .ok_or_else(|| rpc_err("MarketOrderOverflow", "Modified order cost overflows 64-bit ISK cents"))?;
                        IskCents(((full.0 as f64) * escrow_fraction).round() as i64)
                    } else { IskCents(0)
                    };
                    let escrow_delta = new_escrow.0 - order.escrow.0;
                    let net_wallet_debit_cents = relist_fee.0.saturating_add(escrow_delta);

                    if is_corp_order {
                        let div_id = meta.account_key.map(|ak| (ak.saturating_sub(999)).clamp(1, 7) as u8)
                            .unwrap_or(1);
                        let Some(corp_mut) = snap.corporations.get_mut(&caller_corp_id) else {
                            return Err(rpc_err("CorporationNotFound", "Corporation not found"));
                        };
                        let div_bal = corp_mut.division_balance(div_id);
                        let bal_after = if net_wallet_debit_cents > 0 {
                            let req = IskCents(net_wallet_debit_cents);
                            let Some(next_bal) = div_bal.checked_sub(req) else {
                                return Err(rpc_err("InsufficientFunds", "Not enough corporation ISK for order modification relist fee and escrow"));
                            };
                            corp_mut.set_division_balance(div_id, next_bal);
                            next_bal
                        } else if net_wallet_debit_cents < 0 {
                            corp_mut.credit_division(div_id, IskCents(-net_wallet_debit_cents))
                        } else {
                            corp_mut.ensure_wallet_divisions();
                            div_bal
                        };
                        snap.append_journal(
                            caller_corp_id,
                            "MarketBrokerFee",
                            relist_fee,
                            bal_after,
                            format!("Relist fee for modifying corporate order {order_id}"),
                        );
                    } else { let cur_bal = snap.characters.get(&char_id).map(|c| c.balance).unwrap_or(IskCents(0));
                        if net_wallet_debit_cents > 0 && cur_bal.0 < net_wallet_debit_cents {
                            return Err(rpc_err("InsufficientFunds", "Not enough ISK for order modification relist fee and escrow delta"));
                        }
                        if let Some(ch_mut) = snap.characters.get_mut(&char_id) {
                            ch_mut.balance = IskCents(ch_mut.balance.0 - net_wallet_debit_cents);
                            let bal_after = ch_mut.balance;
                            snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
                                owner_id: char_id,
                                entry_type: "MarketBrokerFee",
                                amount: IskCents(-relist_fee.0),
                                balance_after: bal_after,
                                reason: format!("Relist fee for modifying order {order_id}"),
                                meta: eve_db::ledger::JournalMeta::new(
                                    eve_db::ledger::ref_types::BROKER_FEE,
                                    char_id,
                                    structure_owner_opt.map(|(cid, _)| cid).unwrap_or_else(|| {
                                        ctx.sde.stations.get(&order.station_id).map(|s| s.owner_corporation_id).unwrap_or(0)
                                    }),
                                    now_unix,
                                )
                                .with_context(eve_db::ledger::JournalContext::MarketOrder, order_id),
                            });
                        }
                    }

                    if let Some((st_corp_id, _)) = structure_owner_opt {
                        if owner_share.0 > 0 {
                            crate::services::station_structure::structure_upwell_ops::credit_structure_owner_corp_div1(
                                snap,
                                st_corp_id,
                                owner_share,
                                eve_db::ledger::ref_types::BROKER_FEE,
                                "MarketBrokerFee",
                                order.owner_id,
                                format!("Structure market relist broker fee for order {order_id}"),
                                now_unix,
                            );
                        }
                    }

                    if let Some(o_mut) = snap.market_orders.get_mut(&order_id) {
                        o_mut.price = new_price;
                        if o_mut.is_bid { o_mut.escrow = new_escrow; }
                    }
                    meta.issue_unix = now_unix;
                    save_market_order_meta(snap, order_id, meta);

                    let cross_res = crate::services::market_price_history::execute_crossed_order_fills_on_modify(
                        ctx, snap, order_id, new_price, escrow_fraction, is_corp_order, caller_corp_id, char_id, now_unix, &mut meta,
                    )?;
                    let delivered_to_corp_deliveries = cross_res.delivered_to_corp_deliveries;
                    let final_escrow = cross_res.final_escrow;
                    let _ = &cross_res.item_deliveries;

                    let order_owner_id = if is_corp_order { caller_corp_id } else { char_id };
                    Ok((
                        old_price, new_price, relist_fee, scc_surcharge, final_escrow, escrow_delta,
                        meta, procurement_lvl, marketing_lvl, daytrading_lvl, visibility_lvl, delivered_to_corp_deliveries,
                        cross_res.matched_orders, cross_res.career_fills, order_owner_id,
                    ))
                });

                return match res {
                    Ok((
                        old_price, new_price, relist_fee, scc_surcharge, final_escrow, escrow_delta,
                        meta, proc_lvl, mkt_lvl, day_lvl, vis_lvl, corp_delivered_qty,
                        cross_matched_orders, cross_career_fills, order_owner_id,
                    )) => {
                        for (b_id, s_id, tid, gross) in cross_career_fills {
                            crate::services::quasar_career_goals::record_market_fill_career_goals(
                                ctx, b_id, s_id, tid, gross,
                            );
                        }
                        for (matched_oid, matched_owner) in cross_matched_orders {
                            super::market_trading::notify_own_order_changed(ctx, matched_owner, 0, matched_oid, "Change");
                        }
                        super::market_trading::notify_own_order_changed(ctx, order_owner_id, char_id, order_id, "Modify");
                        Some(Ok(PyRep::keyval([
                            ("orderID", PyRep::Integer(order_id)),
                            ("oldPrice", PyRep::Real(old_price.to_wire_f64())),
                            ("newPrice", PyRep::Real(new_price.to_wire_f64())),
                            ("relistFeeISK", PyRep::Real(relist_fee.to_wire_f64())),
                            ("brokerFeeISK", PyRep::Real(relist_fee.to_wire_f64())),
                            ("sccSurchargeISK", PyRep::Real(scc_surcharge.to_wire_f64())),
                            ("escrowISK", PyRep::Real(final_escrow.to_wire_f64())),
                            ("escrowDeltaISK", PyRep::Real(IskCents(escrow_delta).to_wire_f64())),
                            ("range", PyRep::Integer(meta.range)),
                            ("issueDate", PyRep::Integer(unix_to_filetime(meta.issue_unix))),
                            ("accountKey", PyRep::Integer(meta.account_key.unwrap_or(1000) as i64)),
                            ("corpDeliveredQty", PyRep::Integer(corp_delivered_qty as i64)),
                            ("maxProcurementJumps", PyRep::Integer(max_remote_jumps_for_skill_level(proc_lvl))),
                            ("maxMarketingJumps", PyRep::Integer(max_remote_jumps_for_skill_level(mkt_lvl))),
                            ("maxDaytradingJumps", PyRep::Integer(max_remote_jumps_for_skill_level(day_lvl))),
                            ("maxVisibilityJumps", PyRep::Integer(max_remote_jumps_for_skill_level(vis_lvl))),
                        ])))
                    }
                    Err(e) => Some(Err(e)),
                };
            }

            "GetPlexBest" => {
                let (_, char_id) = match ServerContext::require_character(session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let now_unix = ctx.now_unix();
                let summary_rows = ctx.db.with_snapshot(|snap| {
                    let mut min_ask: Option<&MarketOrderRecord> = None;
                    for o in snap.market_orders.values().filter(|o| {
                        o.type_id == PLEX_TYPE_ID
                            && !o.is_bid
                            && o.vol_remaining > 0
                            && !is_order_expired(snap, o, now_unix)
                            && crate::services::market_trading::can_caller_view_upwell_market_orders(
                                ctx, snap, char_id, o.station_id, now_unix,
                            )
                    }) {
                        if min_ask.map(|a| o.price.0 < a.price.0).unwrap_or(true) {
                            min_ask = Some(o);
                        }
                    }
                    if let Some(a) = min_ask {
                        vec![vec![
                            PyRep::Real(a.price.to_wire_f64()),
                            PyRep::Real(a.vol_remaining as f64),
                            PyRep::Integer(PLEX_TYPE_ID as i64),
                            PyRep::Integer(a.station_id),
                        ]]
                    } else {
                        Vec::new()
                    }
                });
                return Some(Ok(
                    DBRowDescriptor::market_summary_header().build_cindexed_rowset("typeID", summary_rows)
                ));
            }

            "GetPlexOrders" => {
                let (_, char_id) = match ServerContext::require_character(session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let now_unix = ctx.now_unix();
                let (sell_rows, buy_rows) = ctx.db.with_snapshot(|snap| {
                    let mut sells = Vec::new();
                    let mut buys = Vec::new();
                    let mut matching: Vec<&MarketOrderRecord> = snap.market_orders.values()
                        .filter(|o| {
                            o.type_id == PLEX_TYPE_ID
                                && o.vol_remaining > 0
                                && !is_order_expired(snap, o, now_unix)
                                && crate::services::market_trading::can_caller_view_upwell_market_orders(
                                    ctx, snap, char_id, o.station_id, now_unix,
                                )
                        })
                        .collect();
                    matching.sort_by_key(|o| o.order_id);
                    for o in matching {
                        let cells = crate::services::market_price_history::order_to_packed_cells_with_ctx(ctx, snap, o, now_unix);
                        if o.is_bid { buys.push(cells); } else { sells.push(cells); }
                    }
                    (sells, buys)
                });
                let hdr = market_order_descriptor();
                let payload = PyRep::Tuple(vec![
                    hdr.build_crowset(sell_rows),
                    hdr.build_crowset(buy_rows),
                ]);
                return Some(Ok(ctx.cache_method_call_result(
                    "marketProxy",
                    "GetPlexOrders",
                    payload,
                    "always",
                    None,
                )));
            }

            "GetPlexHistory" => {
                let now_unix = crate::services::market_price_history::client_history_partition_cutoff_unix(ctx);
                let (old_rows, new_rows) = ctx.db.with_snapshot(|snap| {
                    crate::services::market_price_history::build_partitioned_global_price_history_rows(
                        snap,
                        PLEX_TYPE_ID,
                        now_unix,
                    )
                });
                let hdr = DBRowDescriptor::market_history_header();
                return Some(Ok(PyRep::Dict(vec![(
                    PyRep::Integer(PLEX_TYPE_ID as i64),
                    PyRep::Tuple(vec![hdr.build_crowset(old_rows), hdr.build_crowset(new_rows)]),
                )])));
            }

            "GetPlexNewPriceHistory" | "GetPlexOldPriceHistory" => {
                let now_unix = crate::services::market_price_history::client_history_partition_cutoff_unix(ctx);
                let is_old = method == "GetPlexOldPriceHistory";
                let rows = ctx.db.with_snapshot(|snap| {
                    let (old_rows, new_rows) =
                        crate::services::market_price_history::build_partitioned_global_price_history_rows(
                            snap,
                            PLEX_TYPE_ID,
                            now_unix,
                        );
                    if is_old { old_rows } else { new_rows }
                });
                return Some(Ok(DBRowDescriptor::market_history_header().build_crowset(rows)));
            }

            "PlacePlexSellOrder" => {
                let (_, char_id) = match ServerContext::require_character(session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let docked_station_id = session.station_id.or(session.structure_id).filter(|&id| id > 0);
                let station_id = docked_station_id.unwrap_or(JITA_STATION_ID);
                let region_id = session.region_id.unwrap_or(THE_FORGE_REGION_ID);
                let parsed = match parse_plex_sell_order_args(args, _kwargs) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let (price_isk, quantity, duration_days) =
                    (parsed.price_isk, parsed.quantity, parsed.duration_days);
                let hangar_station_id = docked_station_id
                    .filter(|&did| parsed.requested_station_id.is_none_or(|req| req == did));
                if !is_valid_4_sig_fig_price(price_isk) {
                    return Some(Err(rpc_err("InvalidPriceTickSize", format!(
                            "PLEX order price {price_isk} violates 4-significant-figure tick size rule"
                        ))));
                }
                let Some(qty_i32) = ItemQty::try_from_i64(quantity)
                    .and_then(ItemQty::try_into_stack_i32)
                    .ok()
                    .filter(|_| [0, 1, 3, 7, 14, 30, 90].contains(&duration_days))
                else {
                    return Some(Err(rpc_err("InvalidMarketOrder", "PlacePlexSellOrder requires positive quantity and valid duration")));
                };
                let order_price = IskCents::from_f64_isk(price_isk);
                let now_unix = ctx.now_unix();
                if let Err(e) = ctx.db.with_snapshot(|snap| {
                    validate_plex_sell_preconditions(
                        ctx,
                        snap,
                        station_id,
                        hangar_station_id,
                        parsed.requested_item_id,
                        char_id,
                        quantity,
                        qty_i32,
                        now_unix,
                    )
                }) {
                    return Some(Err(e));
                }
                let _ = sweep_expired_orders_and_notify(ctx, now_unix);
                let tax_collector = super::wallet_serverops::tax_collector_id(ctx);

                let res = ctx.db.try_with_mut_snapshot(|snap| {
                    let upwell_opt = crate::services::structure_profile_services::apply_due_profiles_and_check_upwell_market(
                        ctx, snap, station_id, char_id, now_unix, "MarketHubOffline",
                    )?;
                    let sk = snap.skills.get(&char_id);
                    let broker_lvl = sk.and_then(|m| m.get(&3446)).map(|s| s.level).unwrap_or(0);
                    let acct_lvl = sk.and_then(|m| m.get(&16622)).map(|s| s.level).unwrap_or(0);
                    let broker_rate = upwell_opt
                        .map(|(_, rate, _)| rate)
                        .unwrap_or_else(|| compute_broker_fee_rate(broker_lvl, 0.0, 0.0));
                    let broker_ppm = (broker_rate * 1_000_000.0).round() as i128;

                    // When docked at the target station, consume matching sellable station-hangar
                    // PLEX stack(s) (`44992`) first (commit-time projection emits `OnItemChange`
                    // automatically for partial update or deletion); when undocked or when docked
                    // hangar stacks do not cover the order, fall back strictly to PLEX Vault,
                    // recording a `plex_tx_logs` entry and emitting `BalanceChangedNotice` on commit.
                    let vault_plex = snap.plex_vault_balance(char_id);
                    let vault_tx_opt = match resolve_plex_sell_source_checked(
                        snap,
                        hangar_station_id,
                        parsed.requested_item_id,
                        char_id,
                        quantity,
                        qty_i32,
                    )? {
                        Some((consumptions, docked_id)) => {
                            let opts = plex_hangar_consume_options(char_id, docked_id);
                            for (hid, take_qty) in consumptions {
                                snap.consume_exact_item_quantity(hid, take_qty, opts)
                                    .map_err(|_| insufficient_plex_balance_error(vault_plex, quantity))?;
                            }
                            None
                        }
                        None => Some(
                            crate::services::quasar_payment_store::deduct_plex_vault_and_log(
                                snap,
                                char_id,
                                quantity,
                                "Market PLEX Sell Order",
                                now_unix,
                            )
                            .ok_or_else(|| insufficient_plex_balance_error(vault_plex, quantity))?,
                        ),
                    };

                    // Match globally against any resting PLEX buy orders across all regions
                    let mut candidate_bids: Vec<(i64, i64)> = snap.market_orders.values().filter(|o| {
                            let struct_ok = o.station_id == station_id
                                || !snap.structures.contains_key(&o.station_id)
                                || crate::services::structure_profile_services::check_upwell_market_access_and_rate(
                                    ctx, snap, o.station_id, char_id, now_unix, "MarketHubOffline",
                                )
                                .is_ok();
                            o.type_id == PLEX_TYPE_ID
                                && struct_ok
                                && o.is_bid
                                && o.vol_remaining > 0
                                && !is_order_expired(snap, o, now_unix)
                                && o.price.0 >= order_price.0
                        }).map(|o| (o.order_id, o.price.0)).collect();
                    candidate_bids.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

                    let mut rem_qty = qty_i32;
                    let mut first_matched_oid = None;
                    let mut total_tax = IskCents(0);
                    let mut career_fills: Vec<(i64, i64, u32, IskCents)> = Vec::new();

                    for (bid_oid, _) in candidate_bids {
                        if rem_qty <= 0 { break; }
                        let Some(resting) = snap.market_orders.get(&bid_oid).cloned() else { continue; };
                        let required_min = resting.min_volume.max(1).min(resting.vol_remaining);
                        if rem_qty < required_min { continue; }
                        let fill_qty = rem_qty.min(resting.vol_remaining);
                        if fill_qty <= 0 { continue; }
                        let Some(fill_gross) = resting.price.checked_mul_qty(fill_qty as i64) else { continue; };

                        // Margin Trading escrow shortfall coverage (`feat:market.margin-trading-escrow`)
                        let from_escrow = resting.escrow.min(fill_gross);
                        let uncovered = fill_gross.checked_sub(from_escrow).unwrap_or(IskCents(0));
                        let resting_meta = load_market_order_meta(snap, &resting, now_unix);
                        let resting_div_id = resting_meta
                            .account_key
                            .map(|ak| (ak.saturating_sub(999)).clamp(1, 7) as u8)
                            .unwrap_or(1);
                        if !resting.is_npc && uncovered.0 > 0 {
                            let covered = if let Some(buyer_ch) = snap.characters.get_mut(&resting.owner_id) {
                                if let Some(new_bal) = buyer_ch.balance.checked_sub(uncovered) {
                                    buyer_ch.balance = new_bal;
                                    snap.append_journal(
                                        resting.owner_id,
                                        "MarketEscrowCover",
                                        uncovered,
                                        new_bal,
                                        format!("Covered margin escrow shortfall for PLEX buy order {bid_oid}"),
                                    );
                                    true
                                } else {
                                    false
                                }
                            } else if let Some(buyer_corp) = snap.corporations.get_mut(&resting.owner_id) {
                                let div_bal = buyer_corp.division_balance(resting_div_id);
                                if let Some(new_bal) = div_bal.checked_sub(uncovered) {
                                    buyer_corp.set_division_balance(resting_div_id, new_bal);
                                    snap.append_journal(
                                        resting.owner_id,
                                        "MarketEscrowCover",
                                        uncovered,
                                        new_bal,
                                        format!("Covered margin escrow shortfall for PLEX buy order {bid_oid}"),
                                    );
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            };

                            if !covered {
                                if resting.escrow.0 > 0 {
                                    if let Some(buyer_ch) = snap.characters.get_mut(&resting.owner_id) {
                                        buyer_ch.balance = buyer_ch
                                            .balance
                                            .checked_add(resting.escrow)
                                            .unwrap_or(buyer_ch.balance);
                                    } else if let Some(buyer_corp) = snap.corporations.get_mut(&resting.owner_id) {
                                        buyer_corp.credit_division(resting_div_id, resting.escrow);
                                    }
                                }
                                if let Some(o_mut) = snap.market_orders.get_mut(&bid_oid) {
                                    o_mut.vol_remaining = 0;
                                    o_mut.escrow = IskCents(0);
                                }
                                continue;
                            }
                        }

                        let fill_tax = compute_sales_tax_cents(fill_gross, acct_lvl);
                        total_tax = total_tax.checked_add(fill_tax).unwrap_or(total_tax);
                        let seller_net = fill_gross.checked_sub(fill_tax).unwrap_or(IskCents(0));
                        let seller_bal = snap.characters.get_mut(&char_id).map(|seller| {
                            seller.balance = seller.balance.checked_add(seller_net).unwrap_or(seller.balance);
                            seller.balance
                        });
                        snap.journal_market_fill(eve_db::ledger::MarketFill {
                            buyer_id: resting.owner_id,
                            seller_id: char_id,
                            type_id: PLEX_TYPE_ID,
                            quantity: fill_qty as i64,
                            price: resting.price,
                            location_id: resting.station_id,
                            date_unix: now_unix,
                            gross: fill_gross,
                            buyer_balance_after: None,
                            seller_net,
                            seller_balance_after: seller_bal,
                            sales_tax: fill_tax,
                            tax_collector_id: tax_collector,
                            region_id: Some(resting.region_id),
                        });
                        career_fills.push((resting.owner_id, char_id, PLEX_TYPE_ID, fill_gross));
                        if !resting.is_npc {
                            if snap.adjust_plex_vault(resting.owner_id, fill_qty as i64).is_none() {
                                snap.next_entity_id += 1;
                                let delivery_item_id = snap.next_entity_id;
                                snap.items.insert(
                                    delivery_item_id,
                                    InventoryItemRecord {
                                        item_id: delivery_item_id,
                                        type_id: PLEX_TYPE_ID,
                                        owner_id: resting.owner_id,
                                        location_id: resting.station_id,
                                        flag: InventoryFlag::Deliveries,
                                        quantity: fill_qty,
                                        singleton: false,
                                        version: 1,
                                        ..Default::default()
                                    },
                                );
                            }
                        }
                        if let Some(o_mut) = snap.market_orders.get_mut(&bid_oid) {
                            o_mut.vol_remaining -= fill_qty;
                            o_mut.escrow = o_mut.escrow.checked_sub(from_escrow).unwrap_or(IskCents(0));
                        }
                        rem_qty -= fill_qty;
                        if first_matched_oid.is_none() { first_matched_oid = Some(bid_oid); }
                    }

                    let rem_vault = snap.plex_vault_balance(char_id);

                    if rem_qty == 0 {
                        return Ok((first_matched_oid.unwrap_or(0), true, IskCents(0), total_tax, rem_vault, career_fills, vault_tx_opt));
                    }
                    if duration_days == 0 {
                        return Err(rpc_err("ImmediateOrderUnfilled", "Immediate PLEX sell order could not be completely filled"));
                    }
                    let resting_cost = order_price.checked_mul_qty(rem_qty as i64)
                        .ok_or_else(|| rpc_err("MarketOrderOverflow", "PLEX order cost overflow"))?;
                    let broker_fee = IskCents(
                        (((resting_cost.0 as i128) * broker_ppm + 500_000) / 1_000_000) as i64,
                    ).max(IskCents(10_000));
                    let caller_bal = snap.characters.get(&char_id).map(|c| c.balance).unwrap_or(IskCents(0));
                    if caller_bal.0 < broker_fee.0 {
                        return Err(rpc_err("InsufficientFunds", "Not enough ISK for PLEX sell order broker fee"));
                    }
                    if let Some(ch_mut) = snap.characters.get_mut(&char_id) {
                        ch_mut.balance = ch_mut.balance.checked_sub(broker_fee).unwrap_or(IskCents(0));
                        let bal = ch_mut.balance;
                        snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
                            owner_id: char_id, entry_type: "MarketBrokerFee", amount: IskCents(-broker_fee.0), balance_after: bal,
                            reason: "Broker fee for PLEX sell order".into(), meta: eve_db::ledger::JournalMeta::new(eve_db::ledger::ref_types::BROKER_FEE, char_id, upwell_opt.map(|(c, _, _)| c).unwrap_or(0), now_unix),
                        });
                    }
                    if let Some((st_corp_id, _, pilot_bps)) = upwell_opt {
                        if broker_fee.0 > 0 {
                            let owner_share = super::market_trading::structure_owner_broker_share_with_pilot(
                                snap, station_id, broker_fee, pilot_bps,
                            );
                            if owner_share.0 > 0 {
                                crate::services::station_structure::structure_upwell_ops::credit_structure_owner_corp_div1(
                                    snap,
                                    st_corp_id,
                                    owner_share,
                                    eve_db::ledger::ref_types::BROKER_FEE,
                                    "MarketBrokerFee",
                                    char_id,
                                    "Structure market broker fee for PLEX sell order".into(),
                                    now_unix,
                                );
                            }
                        }
                    }
                    snap.next_entity_id += 1;
                    let new_oid = snap.next_entity_id;
                    snap.market_orders.insert(new_oid, MarketOrderRecord {
                        order_id: new_oid, owner_id: char_id, station_id, region_id, type_id: PLEX_TYPE_ID,
                        is_bid: false, price: order_price, vol_entered: qty_i32, vol_remaining: rem_qty, min_volume: 1, is_npc: false, escrow: IskCents(0),
                    });
                    save_market_order_meta(snap, new_oid, MarketOrderMeta {
                        range: 32767, duration: duration_days, issue_unix: now_unix, order_state: None, account_key: None, final_vol_remaining: None, closed_unix: None,
                    });
                    Ok((new_oid, false, broker_fee, total_tax, rem_vault, career_fills, vault_tx_opt))
                });

                return match res {
                    Ok((oid, filled_imm, broker_fee, sales_tax, rem_vault, career_fills, vault_tx_opt)) => {
                        if let Some((user_id, tx_id, delta, balance_after)) = vault_tx_opt {
                            crate::services::quasar_payment_store::publish_plex_balance_changed_notice(
                                &ctx.quasar_gateway,
                                user_id,
                                tx_id,
                                delta,
                                balance_after,
                                now_unix,
                            );
                        }
                        for (b_id, s_id, tid, gross) in career_fills {
                            crate::services::quasar_career_goals::record_market_fill_career_goals(
                                ctx, b_id, s_id, tid, gross,
                            );
                        }
                        ctx.emit_typed(
                            NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnOwnOrdersChanged::from_payload(
                                crate::services::market_price_history::build_own_order_changed_payload(ctx, oid, "Add", false),
                            ),
                        );
                        Some(Ok(PyRep::keyval([
                            ("orderID", PyRep::Integer(oid)), ("typeID", PyRep::Integer(PLEX_TYPE_ID as i64)), ("filledImmediately", PyRep::Bool(filled_imm)),
                            ("brokerFeeISK", PyRep::Real(broker_fee.to_wire_f64())), ("salesTaxISK", PyRep::Real(sales_tax.to_wire_f64())), ("plexRemainingVault", PyRep::Integer(rem_vault)),
                        ])))
                    }
                    Err(e) => Some(Err(e)),
                };
            }
            _ => return super::market_trading::handle(ctx, session, service, method, args, _kwargs),
        }
    }

    match (service, method) {
        ("account", "GetCashBalance") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let parse_corp_flag = |rep: &PyRep| -> bool {
                match rep {
                    PyRep::Bool(b) => *b,
                    PyRep::Integer(n) => *n != 0,
                    PyRep::Real(r) => *r != 0.0,
                    PyRep::String(s) | PyRep::Token(s) => s.starts_with("cash"),
                    PyRep::Tuple(items) | PyRep::List(items) => items.first().is_some_and(|v| {
                        v.as_bool() == Some(true)
                            || v.as_i64().unwrap_or(0) != 0
                            || v.as_str().is_some_and(|s| s.starts_with("cash"))
                    }),
                    _ => false,
                }
            };
            let is_corp_wallet = args
                .first()
                .map(&parse_corp_flag)
                .or_else(|| _kwargs.get("isCorpWallet").map(&parse_corp_flag))
                .or_else(|| {
                    (args.is_empty()
                        && _kwargs
                            .get("accountKey")
                            .and_then(|v| v.as_i64())
                            .is_some_and(|k| (1000..=1006).contains(&k)))
                    .then_some(true)
                })
                .unwrap_or(false);
            if is_corp_wallet {
                let corp_id = session
                    .corporation_id
                    .filter(|&id| id > 0)
                    .or_else(|| {
                        ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.corporation_id))
                    })
                    .unwrap_or(0);
                let account_key = args
                    .get(1)
                    .and_then(|v| v.as_i64())
                    .or_else(|| _kwargs.get("accountKey").and_then(|v| v.as_i64()))
                    .or_else(|| {
                        args.first()
                            .and_then(|v| v.as_i64())
                            .filter(|&k| (1000..=1006).contains(&k))
                    })
                    .or_else(|| {
                        args.first()
                            .and_then(|v| v.as_str())
                            .and_then(|s| match s {
                                "cash" => Some(1000),
                                "cash2" => Some(1001),
                                "cash3" => Some(1002),
                                "cash4" => Some(1003),
                                "cash5" => Some(1004),
                                "cash6" => Some(1005),
                                "cash7" => Some(1006),
                                _ => None,
                            })
                    })
                    .or_else(|| (session.corp_account_key > 0).then_some(i64::from(session.corp_account_key)))
                    .unwrap_or(1000);
                let div = if (1000..=1006).contains(&account_key) {
                    (account_key - 999) as u8
                } else if (1..=7).contains(&account_key) {
                    account_key as u8
                } else {
                    1
                };
                let now_unix = ctx.now_unix();
                let res = ctx.db.with_snapshot(|snap| {
                    let Some(corp) = snap.corporations.get(&corp_id) else {
                        return Err(rpc_err(
                            "CorporationNotFound",
                            format!("Corporation {corp_id} not found"),
                        ));
                    };
                    let (is_ceo, eff_roles) =
                        snap.effective_corp_roles_at_db(corp_id, char_id, None, now_unix);
                    let div_idx = (div.clamp(1, 7) - 1) as usize;
                    let allowed = eve_db::corp_roles::ROLE_DIRECTOR
                        | eve_db::corp_roles::ROLE_ACCOUNTANT
                        | eve_db::corp_roles::ROLE_JUNIOR_ACCOUNTANT
                        | eve_db::corp_roles::ROLE_ACCOUNT_CAN_TAKE[div_idx];
                    if !is_ceo && (eff_roles & allowed) == 0 {
                        return Err(rpc_err(
                            "CrpAccessDenied",
                            "Querying corporation wallet balance requires Accountant, Junior Accountant, Director, or division query/take role",
                        ));
                    }
                    Ok(PyRep::Real(corp.division_balance(div).to_wire_f64()))
                });
                return Some(res);
            }
            Some(Ok(PyRep::Real(ctx.db.get_character(char_id).map(|c| c.balance.to_wire_f64()).unwrap_or(0.0))))
        }
        ("vaultManager", "get_account_balance") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            Some(Ok(PyRep::Integer(ctx.db.with_snapshot(|snap| snap.plex_vault_balance(char_id)))))
        }

        ("contractProxy", "CollectMyPageInfo") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let corp_id = session.corporation_id.unwrap_or(0);
            let (
                non_corp,
                for_corp,
                num_bidding_on,
                num_bidding_on_corp,
                num_in_progress,
                num_in_progress_corp,
                num_requires_attention,
                num_requires_attention_corp,
                outstanding_contracts,
            ) = ctx.db.with_snapshot(|snap| {
                let mut nc: i64 = 0;
                let mut fc: i64 = 0;
                let mut bid: i64 = 0;
                let mut bid_corp: i64 = 0;
                let mut in_prog: i64 = 0;
                let mut in_prog_corp: i64 = 0;
                let mut req_attn: i64 = 0;
                let mut req_attn_corp: i64 = 0;
                let mut assigned: Vec<(i64, PyRep)> = Vec::new();

                for c in snap.contracts.values() {
                    let is_personal_issuer = c.issuer_id == char_id && !c.for_corp;
                    let is_corp_issuer = corp_id != 0
                        && ((c.for_corp
                            && (c.issuer_corp_id == corp_id || c.issuer_id == corp_id))
                            || (!c.for_corp && c.issuer_id == corp_id));
                    let is_outstanding = c.status == "Outstanding";
                    let is_in_progress = c.status == "InProgress";
                    let needs_resolution = matches!(c.status.as_str(), "Expired" | "Failed");

                    if is_outstanding {
                        if is_personal_issuer {
                            nc += 1;
                        }
                        if is_corp_issuer {
                            fc += 1;
                        }
                        if c.contract_type == "Auction" {
                            if c.current_bidder_id == Some(char_id)
                                || c.bid_history.iter().any(|&(b, _, _)| b == char_id)
                            {
                                bid += 1;
                            }
                            if corp_id != 0
                                && (c.current_bidder_id == Some(corp_id)
                                    || c.bid_history.iter().any(|&(b, _, _)| b == corp_id))
                            {
                                bid_corp += 1;
                            }
                        }
                        if c.assignee_id != 0 {
                            let assigned_to_char = c.assignee_id == char_id;
                            let assigned_to_corp = corp_id != 0 && c.assignee_id == corp_id;
                            if assigned_to_char {
                                req_attn += 1;
                            }
                            if assigned_to_corp {
                                req_attn_corp += 1;
                            }
                            if assigned_to_char || assigned_to_corp {
                                let contract_type_id = match c.contract_type.as_str() {
                                    "ItemExchange" => 1,
                                    "Auction" => 2,
                                    "Courier" => 3,
                                    _ => 0,
                                };
                                assigned.push((
                                    c.contract_id,
                                    PyRep::Tuple(vec![
                                        PyRep::Integer(c.issuer_id),
                                        PyRep::Integer(c.issuer_corp_id),
                                        PyRep::Integer(c.assignee_id),
                                        PyRep::Integer(contract_type_id),
                                    ]),
                                ));
                            }
                        }
                    } else if is_in_progress {
                        if is_personal_issuer || c.acceptor_id == Some(char_id) {
                            in_prog += 1;
                        }
                        if is_corp_issuer || (corp_id != 0 && c.acceptor_id == Some(corp_id)) {
                            in_prog_corp += 1;
                        }
                    } else if needs_resolution {
                        if is_personal_issuer {
                            req_attn += 1;
                        }
                        if is_corp_issuer {
                            req_attn_corp += 1;
                        }
                    }
                }

                assigned.sort_by_key(|(cid, _)| *cid);
                let assigned_rows = assigned.into_iter().map(|(_, row)| row).collect();
                (
                    nc,
                    fc,
                    bid,
                    bid_corp,
                    in_prog,
                    in_prog_corp,
                    req_attn,
                    req_attn_corp,
                    assigned_rows,
                )
            });
            Some(Ok(PyRep::keyval([
                ("numOutstandingContracts", PyRep::Integer(non_corp + for_corp)),
                ("numOutstandingContractsForCorp", PyRep::Integer(for_corp)),
                ("numOutstandingContractsNonCorp", PyRep::Integer(non_corp)),
                ("numBiddingOn", PyRep::Integer(num_bidding_on)),
                ("numBiddingOnCorp", PyRep::Integer(num_bidding_on_corp)),
                ("numContractsLeft", PyRep::Integer((21 - non_corp).max(0))),
                ("numContractsLeftForCorp", PyRep::Integer((21 - for_corp).max(0))),
                ("numContractsLeftInCorp", PyRep::Integer((500 - for_corp).max(0))),
                ("numContractsTotal", PyRep::Integer(21)),
                ("numInProgress", PyRep::Integer(num_in_progress)),
                ("numInProgressCorp", PyRep::Integer(num_in_progress_corp)),
                ("numRequiresAttention", PyRep::Integer(num_requires_attention)),
                ("numRequiresAttentionCorp", PyRep::Integer(num_requires_attention_corp)),
                ("outstandingContracts", PyRep::List(outstanding_contracts)),
                ("timeout", PyRep::Integer(ctx.now_blueos_filetime_ticks() + 300 * 10_000_000)),
            ])))
        }
        ("contractProxy", "NumOutstandingContracts") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let cnt = ctx.db.with_snapshot(|snap| snap.contracts.values().filter(|c| c.issuer_id == char_id && c.status == "Outstanding").count() as i64);
            Some(Ok(OutstandingContractsReply::for_character(cnt).to_pyrep()))
        }
        ("contractProxy", "DeleteContractNotification")
        | ("contractProxy", "DeleteNotification") => {
            Some(crate::services::sov_services::handle_contract_delete_notif(ctx, session, method, args))
        }
        ("contractProxy", "DeleteMultipleContracts") => {
            Some(crate::services::sov_services::handle_contract_delete_multiple(ctx, session, args))
        }
        ("contractProxy", "FinishAuction") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, _kwargs);
            let cid = match rpc.req_positive_i64(0, "contractID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let Some(c) = snap.contracts.get(&cid).cloned() else { return Err(rpc_err("ContractNotFound", "Auction contract not found")); };
                if c.contract_type != "Auction" { return Err(rpc_err("InvalidContractType", "Contract is not an Auction")); }
                if c.status != "Outstanding" { return Err(BridgeRpcError::invalid_contract_state(cid, "Outstanding", &c.status, "Auction is already settled or not Outstanding")); }
                let caller_corp = snap
                    .characters
                    .get(&char_id)
                    .map(|ch| ch.corporation_id)
                    .filter(|&id| id != 0)
                    .or(session.corporation_id)
                    .unwrap_or(0);
                let is_corp_issuer = c.for_corp && c.issuer_corp_id != 0 && caller_corp == c.issuer_corp_id;
                let is_corp_winner = caller_corp != 0
                    && c.current_bidder_id == Some(caller_corp)
                    && snap.corporations.contains_key(&caller_corp);
                if c.issuer_id != char_id && !is_corp_issuer && c.current_bidder_id != Some(char_id) && !is_corp_winner {
                    return Err(BridgeRpcError::contract_ownership_violation(cid, char_id, Some(c.issuer_id), "Not issuer or winning bidder"));
                }
                if c.expiration_unix == 0 || now_unix < c.expiration_unix { return Err(rpc_err("AuctionNotExpired", "Auction has not yet expired")); }
                let has_winner = c.current_bidder_id.is_some() && c.current_bid.0 > 0;
                let issuer_entity_id = if c.for_corp && c.issuer_corp_id != 0 {
                    c.issuer_corp_id
                } else {
                    c.issuer_id
                };
                let winner = c.current_bidder_id.filter(|_| has_winner).unwrap_or(issuer_entity_id);
                let default_flag_override = has_winner.then(|| {
                    if snap.corporations.contains_key(&winner) {
                        InventoryFlag::CorpDeliveries
                    } else {
                        InventoryFlag::Hangar
                    }
                });
                let transferred_ids = snap.settle_contract_escrow_items(
                    cid,
                    &c.item_ids,
                    winner,
                    c.start_station_id,
                    default_flag_override,
                    false,
                );
                snap.refund_contract_deposit(&c, now_unix, "finished auction");
                if has_winner && winner != c.issuer_id {
                    snap.credit_contract_issuer_with_journal(
                        &c,
                        c.current_bid,
                        "ContractAuctionSold",
                        eve_db::ledger::ref_types::CONTRACT_PRICE,
                        winner,
                        now_unix,
                        format!("Auction {cid} finished"),
                    );
                }
                snap.clear_contract_divisions(cid);
                if let Some(cm) = snap.contracts.get_mut(&cid) { cm.acceptor_id = Some(winner); cm.status = "Finished".to_string(); }
                Ok(transferred_ids)
            });
            match res {
                Ok(transferred_ids) => {
                    if !transferred_ids.is_empty() {
                        crate::services::quasar_cosmetics_live::strip_ship_cosmetics_for_ships(&ctx.db, &transferred_ids);
                        for tid in transferred_ids {
                            ctx.invalidate_ship_fitting_cache_only(tid);
                        }
                    }
                    Some(Ok(PyRep::Bool(true)))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("contractProxy", "GetCourierContractFromItemID") => {
            let (_, _char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, _kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let cid_opt = ctx.db.with_snapshot(|snap| {
                snap.contracts.values().find(|c| {
                    c.contract_type == "Courier"
                        && (c.contract_id == item_id || c.item_ids.contains(&item_id) || c.item_ids.iter().any(|iid| snap.items.get(iid).is_some_and(|it| it.location_id == item_id)))
                }).map(|c| c.contract_id)
            });
            Some(Ok(cid_opt.map(|cid| PyRep::keyval([("contractID", PyRep::Integer(cid))])).unwrap_or(PyRep::None)))
        }
        ("contractProxy", "GetItemsInContainer") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, _kwargs);
            let container_id = match rpc.opt_positive_i64(1, "containerID") {
                Ok(Some(v)) => v,
                Ok(None) => match rpc.req_positive_i64(0, "containerID") { Ok(v) => v, Err(e) => return Some(Err(e)) },
                Err(e) => return Some(Err(e)),
            };
            let (location_hint, for_corp, req_flag_num) = match parse_contract_container_query_opts(args, _kwargs) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| {
                let Some(items) = inspect_contract_container_items(
                    ctx,
                    snap,
                    session,
                    char_id,
                    container_id,
                    location_hint,
                    for_corp,
                    req_flag_num,
                    now_unix,
                )? else {
                    return Ok(Vec::new());
                };
                Ok(items
                    .into_iter()
                    .map(|i| {
                        PyRep::keyval([
                            ("itemID", PyRep::Integer(i.item_id)),
                            ("typeID", PyRep::Integer(i.type_id as i64)),
                            ("stacksize", PyRep::Integer(i.quantity as i64)),
                            ("flagID", PyRep::Integer(i.flag as i64)),
                            ("singleton", PyRep::Integer(i32::from(i.singleton) as i64)),
                        ])
                    })
                    .collect::<Vec<_>>())
            });
            Some(res.map(PyRep::List))
        }
        ("contractProxy", "GetItemsInDockableLocation") => {
            Some(crate::services::sov_services::handle_contract_get_items_in_dockable(ctx, session, args))
        }
        ("contractProxy", "GetMyContractEscrow") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let (isk_escrow, items_escrow) = ctx.db.with_snapshot(|snap| {
                let (mut isk, mut items) = (0.0, 0i64);
                for c in snap.contracts.values().filter(|c| matches!(c.status.as_str(), "Outstanding" | "InProgress")) {
                    if c.issuer_id == char_id { isk += c.reward.to_wire_f64(); items += c.item_ids.len() as i64; }
                    if c.status == "Outstanding" && c.current_bidder_id == Some(char_id) { isk += c.current_bid.to_wire_f64(); }
                    if c.status == "InProgress" && c.contract_type == "Courier" && c.acceptor_id == Some(char_id) { isk += c.collateral.to_wire_f64(); }
                }
                (isk, items)
            });
            Some(Ok(PyRep::keyval([("iskEscrow", PyRep::Real(isk_escrow)), ("itemsEscrow", PyRep::Integer(items_escrow))])))
        }
        ("contractProxy", "GetNumItemsInContainers") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let cid_arg = args.get(1).or_else(|| args.first()).or_else(|| _kwargs.get("containerIDs"));
            let cids: Vec<i64> = match cid_arg {
                Some(PyRep::List(items)) | Some(PyRep::Tuple(items)) => {
                    let mut parsed = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            PyRep::Integer(cid) if *cid > 0 => parsed.push(*cid),
                            _ => {
                                return Some(Err(rpc_err(
                                    "InvalidContainer",
                                    "containerID must be positive integer",
                                )));
                            }
                        }
                    }
                    parsed
                }
                Some(PyRep::Integer(id)) if *id > 0 => vec![*id],
                _ => return Some(Err(rpc_err("InvalidContainer", "containerID must be positive"))),
            };
            if cids.is_empty() {
                return Some(Err(rpc_err("InvalidContainer", "containerID must be positive")));
            }
            let (location_hint, for_corp, req_flag_num) = match parse_contract_container_query_opts(args, _kwargs) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| {
                let mut pairs = Vec::with_capacity(cids.len());
                for cid in cids {
                    if let Some(items) = inspect_contract_container_items(
                        ctx,
                        snap,
                        session,
                        char_id,
                        cid,
                        location_hint,
                        for_corp,
                        req_flag_num,
                        now_unix,
                    )? {
                        pairs.push((PyRep::Integer(cid), PyRep::Integer(items.len() as i64)));
                    }
                }
                Ok(PyRep::Dict(pairs))
            });
            Some(res)
        }

        _ => None,
    }
}

/// Extracts `(location_hint, for_corp, flag_num)` for `contractProxy` container queries.
fn parse_contract_container_query_opts(
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<(Option<i64>, bool, Option<i64>), BridgeRpcError> {
    let rpc = RpcArgs::new(args, kwargs);
    let for_corp = rpc.opt_boolish(2, "forCorp")?.unwrap_or(false);
    let flag_num = rpc.opt_i64(3, "flag")?;
    let location_hint = if rpc.get_raw_any(1, &["containerID", "containerIDs"]).is_some() {
        rpc.get_raw(0, "locationID")
            .and_then(PyRep::as_i64)
            .filter(|&v| v > 0)
    } else {
        None
    };
    Ok((location_hint, for_corp, flag_num))
}

/// Returns `true` when `flag_num` names a corporate hangar division (`CorpSAG1..7`) or deliveries bay.
fn is_corp_division_or_deliveries_flag(flag_num: i64) -> bool {
    (116..=122).contains(&flag_num)
        || flag_num == InventoryFlag::CorpDeliveries as i64
        || flag_num == InventoryFlag::Deliveries as i64
}

/// Walks up to 8 parent item hops from `start_id` to resolve `(root_location_id, enclosing_division_flag)`.
fn resolve_corp_container_context(
    snap: &eve_db::WorldStateSnapshot,
    start_id: i64,
) -> (Option<i64>, Option<i64>) {
    let mut cur_id = start_id;
    let mut enclosing_div_flag: Option<i64> = None;
    let mut root_loc: Option<i64> = None;
    for _ in 0..8 {
        if let Some(item) = snap.items.get(&cur_id) {
            let f = item.flag as i64;
            if enclosing_div_flag.is_none() && is_corp_division_or_deliveries_flag(f) {
                enclosing_div_flag = Some(f);
            }
            if item.location_id <= 0 || item.location_id == cur_id {
                break;
            }
            cur_id = item.location_id;
            root_loc = Some(cur_id);
        } else {
            if root_loc.is_none() {
                root_loc = Some(cur_id);
            }
            break;
        }
    }
    (root_loc, enclosing_div_flag)
}

/// Verifies whether `char_id` holds query access to corporate items with `flag_num`.
fn check_corp_container_query_access(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    location_id: Option<i64>,
    flag_num: i64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if eve_db::is_npc_corporation(&ctx.sde, corp_id) {
        return Err(rpc_err(
            "CorpRoleDenied",
            "Cannot query corporate contract containers for an NPC corporation",
        ));
    }
    let Some(corp) = snap.corporations.get(&corp_id) else {
        return Err(rpc_err("CorporationNotFound", format!("Corporation {corp_id} not found")));
    };
    if corp.ceo_id != char_id && !corp.members.is_empty() && !corp.members.contains(&char_id) {
        return Err(rpc_err(
            "CorpRoleDenied",
            "Inspecting corporation containers requires membership in the corporation",
        ));
    }
    let resolved_loc = location_id.and_then(|loc| resolve_corp_container_context(snap, loc).0.or(Some(loc)));
    let (is_ceo, eff_roles) =
        snap.effective_corp_roles_at_db(corp_id, char_id, resolved_loc, now_unix);
    let allowed = if is_ceo || eve_db::corp_roles::has_role(eff_roles, eve_db::corp_roles::ROLE_DIRECTOR) {
        true
    } else if (116..=122).contains(&flag_num) {
        let div_idx = (flag_num - 116) as usize;
        eve_db::corp_roles::has_role(eff_roles, eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[div_idx])
    } else if flag_num == InventoryFlag::CorpDeliveries as i64 || flag_num == InventoryFlag::Deliveries as i64 {
        eve_db::corp_roles::has_role(eff_roles, eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_QUERY)
    } else {
        false
    };
    if !allowed {
        return Err(rpc_err(
            "CorpRoleDenied",
            "Querying corporate container items requires hangar query or Director role",
        ));
    }
    Ok(())
}

/// Resolves authorized contract container contents, returning `Ok(None)` for unowned/unpopulated containers when `for_corp` is false.
#[allow(clippy::too_many_arguments)]
fn inspect_contract_container_items<'a>(
    ctx: &ServerContext,
    snap: &'a eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    container_id: i64,
    location_hint: Option<i64>,
    for_corp: bool,
    req_flag_num: Option<i64>,
    now_unix: u64,
) -> Result<Option<Vec<&'a InventoryItemRecord>>, BridgeRpcError> {
    let caller_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .or(session.corporation_id)
        .filter(|&id| id > 0);
    let div_filter = req_flag_num.filter(|&f| is_corp_division_or_deliveries_flag(f));
    if for_corp {
        let corp_id = caller_corp.ok_or_else(|| {
            rpc_err("CorpRoleDenied", "Cannot query corporate containers without a corporation")
        })?;
        if eve_db::is_npc_corporation(&ctx.sde, corp_id) {
            return Err(rpc_err(
                "CorpRoleDenied",
                "Cannot query corporate contract containers for an NPC corporation",
            ));
        }
        if !snap.corporations.contains_key(&corp_id) {
            return Err(rpc_err("CorporationNotFound", format!("Corporation {corp_id} not found")));
        }
        if let Some(req_div) = div_filter {
            check_corp_container_query_access(
                ctx,
                snap,
                corp_id,
                char_id,
                location_hint,
                req_div,
                now_unix,
            )?;
        }
    }
    if let Some(cont) = snap.items.get(&container_id) {
        if cont.owner_id == char_id && !for_corp {
            let items = snap
                .items
                .items_in_location(container_id)
                .filter(|i| {
                    i.owner_id == char_id
                        || caller_corp.is_some_and(|cid| {
                            i.owner_id == cid && {
                                let (root_loc, enc_div) = resolve_corp_container_context(snap, i.item_id);
                                let eff_flag = if is_corp_division_or_deliveries_flag(i.flag as i64) {
                                    i.flag as i64
                                } else {
                                    enc_div.unwrap_or(i.flag as i64)
                                };
                                div_filter.is_none_or(|rf| rf == eff_flag)
                                    && check_corp_container_query_access(
                                        ctx,
                                        snap,
                                        cid,
                                        char_id,
                                        root_loc.or(Some(i.location_id)),
                                        eff_flag,
                                        now_unix,
                                    )
                                    .is_ok()
                            }
                        })
                })
                .collect();
            return Ok(Some(items));
        }
        if caller_corp.is_some_and(|cid| cont.owner_id == cid) {
            let (walked_loc, enclosing_div) = resolve_corp_container_context(snap, cont.item_id);
            let root_loc = walked_loc.or(location_hint).or(Some(cont.location_id));
            // Corporate offices hold multiple divisions, so each child authorizes via its own flag.
            let cont_div = enclosing_div
                .filter(|_| cont.type_id != eve_sde::classification::type_ids::OFFICE);
            if let Some(cd) = cont_div {
                check_corp_container_query_access(
                    ctx,
                    snap,
                    cont.owner_id,
                    char_id,
                    root_loc,
                    cd,
                    now_unix,
                )?;
            }
            let mut visible = Vec::new();
            let mut has_corp_candidates = false;
            let mut first_denied: Option<BridgeRpcError> = None;
            for i in snap.items.items_in_location(container_id) {
                if !for_corp && i.owner_id == char_id && i.owner_id != cont.owner_id {
                    if div_filter.is_none() {
                        visible.push(i);
                    }
                    continue;
                }
                if i.owner_id != cont.owner_id {
                    continue;
                }
                let item_flag = if is_corp_division_or_deliveries_flag(i.flag as i64) {
                    i.flag as i64
                } else {
                    cont_div.unwrap_or(i.flag as i64)
                };
                if div_filter.is_some_and(|rf| rf != item_flag) {
                    continue;
                }
                has_corp_candidates = true;
                if cont_div.is_some_and(|cd| cd == item_flag) {
                    visible.push(i);
                    continue;
                }
                match check_corp_container_query_access(
                    ctx,
                    snap,
                    cont.owner_id,
                    char_id,
                    root_loc,
                    item_flag,
                    now_unix,
                ) {
                    Ok(()) => visible.push(i),
                    Err(e) if first_denied.is_none() => first_denied = Some(e),
                    Err(_) => {}
                }
            }
            if !visible.is_empty() {
                return Ok(Some(visible));
            }
            if let Some(err) = first_denied {
                return Err(err);
            }
            if !has_corp_candidates && cont_div.is_none() {
                let fallback_flag = div_filter.unwrap_or(cont.flag as i64);
                check_corp_container_query_access(
                    ctx,
                    snap,
                    cont.owner_id,
                    char_id,
                    root_loc,
                    fallback_flag,
                    now_unix,
                )?;
            }
            return Ok(Some(Vec::new()));
        }
        if for_corp {
            let corp_id = caller_corp.expect("checked for_corp above");
            check_corp_container_query_access(
                ctx,
                snap,
                corp_id,
                char_id,
                location_hint,
                req_flag_num.unwrap_or(InventoryFlag::None as i64),
                now_unix,
            )?;
        }
        return Ok(None);
    }

    let personal_items: Vec<&InventoryItemRecord> = if for_corp || div_filter.is_some() {
        Vec::new()
    } else {
        snap.items
            .items_in_location(container_id)
            .filter(|i| i.owner_id == char_id)
            .collect()
    };
    let corp_items: Vec<(&InventoryItemRecord, Option<i64>, i64)> = snap
        .items
        .items_in_location(container_id)
        .filter(|i| caller_corp.is_some_and(|cid| i.owner_id == cid))
        .filter_map(|i| {
            let (root_loc, enc_div) = resolve_corp_container_context(snap, i.item_id);
            let eff_flag = if is_corp_division_or_deliveries_flag(i.flag as i64) {
                i.flag as i64
            } else {
                enc_div.unwrap_or(i.flag as i64)
            };
            if div_filter.is_some_and(|rf| rf != eff_flag) {
                None
            } else {
                Some((i, root_loc.or(location_hint).or(Some(i.location_id)), eff_flag))
            }
        })
        .collect();
    if personal_items.is_empty() && corp_items.is_empty() {
        if eve_db::is_npc_corporation(&ctx.sde, container_id)
            || snap.corporations.contains_key(&container_id)
        {
            return Err(rpc_err(
                "CorpRoleDenied",
                "Cannot query corporate container contents without corporation ownership and query role",
            ));
        }
        if snap.characters.contains_key(&container_id) && container_id != char_id {
            return Err(rpc_err(
                "AccessDenied",
                "Cannot query containers belonging to another character",
            ));
        }
        if for_corp {
            let corp_id = caller_corp.expect("checked for_corp above");
            check_corp_container_query_access(
                ctx,
                snap,
                corp_id,
                char_id,
                location_hint,
                req_flag_num.unwrap_or(InventoryFlag::None as i64),
                now_unix,
            )?;
        }
        return Ok(None);
    }
    let mut visible = personal_items;
    if !corp_items.is_empty() {
        let mut first_denied: Option<BridgeRpcError> = None;
        for (item, root_loc, eff_flag) in corp_items {
            match check_corp_container_query_access(
                ctx,
                snap,
                item.owner_id,
                char_id,
                root_loc,
                eff_flag,
                now_unix,
            ) {
                Ok(()) => visible.push(item),
                Err(e) if first_denied.is_none() => first_denied = Some(e),
                Err(_) => {}
            }
        }
        if visible.is_empty() {
            if let Some(err) = first_denied {
                return Err(err);
            }
        }
    }
    Ok(Some(visible))
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("marketProxy", "StartupCheck", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetSystemAsks", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetHistoryForManyTypeIDs", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetCorporationOrders", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetMarketOrderHistory", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "ModifyCharOrder", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "ModifyPlexCharOrder", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetPlexBest", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetPlexOrders", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetPlexHistory", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetPlexNewPriceHistory", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "GetPlexOldPriceHistory", RpcDispatchHandler::Sync(handle)),
    rpc_entry("marketProxy", "PlacePlexSellOrder", RpcDispatchHandler::Sync(handle)),
    rpc_entry("account", "GetCashBalance", RpcDispatchHandler::Sync(handle)),
    rpc_entry("vaultManager", "get_account_balance", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "CollectMyPageInfo", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "NumOutstandingContracts", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "DeleteContractNotification", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "DeleteNotification", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "DeleteMultipleContracts", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "FinishAuction", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "GetCourierContractFromItemID", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "GetItemsInContainer", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "GetItemsInDockableLocation", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "GetMyContractEscrow", RpcDispatchHandler::Sync(handle)),
    rpc_entry("contractProxy", "GetNumItemsInContainers", RpcDispatchHandler::Sync(handle)),
];

#[cfg(test)]
#[path = "market_contracts_tests.rs"]
mod market_contracts_tests;
#[cfg(test)]
#[path = "market_contracts_edges2_tests.rs"]
mod market_contracts_edges2_tests;

#[cfg(test)]
mod qty_tests {
    use super::handle;
    use super::market_contracts_tests::{jita_session, test_ctx};
    use eve_proto::PyRep;
    use std::collections::HashMap;

    #[test]
    fn place_plex_sell_order_rejects_overflow_quantity() {
        let ctx = test_ctx();
        let mut sess = jita_session(90_001, 98_001);
        let args = [PyRep::Real(100.0), PyRep::Integer(i64::from(i32::MAX) + 1)];
        let err = handle(
            &ctx,
            &mut sess,
            "marketProxy",
            "PlacePlexSellOrder",
            &args,
            &HashMap::new(),
        )
        .expect("rpc handled")
        .expect_err("overflow PLEX quantity must be rejected");
        assert_eq!(err.code, "InvalidMarketOrder");
    }
}
