//! `market_trading` — Regional Market Order Book, Matching Engine, Limit Orders, Escrow, Fees, & Price History (`E-1`, `E-2`).
//!
//! Handles `marketProxy` RPCs for:
//! - Limit orders (`PlaceBuyOrder`, `PlaceMultiSellOrder` with `vol_entered`, `vol_remaining`, `escrow`)
//! - Immediate order matching against opposite resting orders (Price-Time Priority)
//! - Escrow ISK deduction for buy orders and escrow refund on cancellation
//! - Broker fee calculation (`broker_fee_rate = 0.03 - 0.003 * broker_relations`, plus standing modifiers)
//! - Sales tax calculation (`compute_sales_tax_rate` with Accounting skill discount)
//! - Order cancellation with escrow and item refund (`CancelCharOrder`)
//! - Regional order book queries (`GetOrders`, `GetStationAsks`, `GetRegionBest`, `GetCharOrders`)
//! - Price history queries (`GetOldPriceHistory`, `GetNewPriceHistory`)
//! - Atomic multi-item buy order execution (`BuyMultipleItems`)

#![forbid(unsafe_code)]

#[path = "market_orders_escrow.rs"]
pub mod market_orders_escrow;
pub use market_orders_escrow::*;

use super::market_contracts::PLEX_TYPE_ID;
use crate::formulas::{compute_broker_fee_rate, compute_sales_tax_rate};
use crate::router::{NotificationTarget, RpcArgs, ServerContext};
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, MarketOrderRecord};
use eve_machonet::SessionState;
use eve_proto::{
    BridgeRpcError, ClientError, DBRowDescriptor, InternalFaultKind, ItemQty, PyRep, RpcFault,
    UserErrorArg, UserErrorKey,
};
use eve_sde::TypeId;
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct MarketOrderMeta {
    pub(crate) range: i64,
    pub(crate) duration: i64,
    pub(crate) issue_unix: u64,
    #[serde(default)]
    pub(crate) order_state: Option<u8>,
    #[serde(default)]
    pub(crate) account_key: Option<u16>,
    #[serde(default)]
    pub(crate) final_vol_remaining: Option<i32>,
    #[serde(default)]
    pub(crate) closed_unix: Option<u64>,
}

pub(crate) fn market_order_meta_note_id(order_id: i64) -> i64 {
    -(4_000_000_000_000_i64.saturating_add(order_id.abs()))
}

pub(crate) fn save_market_order_meta(snap: &mut eve_db::WorldStateSnapshot, order_id: i64, meta: MarketOrderMeta) {
    let nid = market_order_meta_note_id(order_id);
    if let Ok(js) = serde_json::to_string(&meta) {
        snap.owner_notes.insert(
            nid,
            eve_db::OwnerNoteRecord { note_id: nid, character_id: -4, item_id: order_id, label: format!("mkt_order:{order_id}"), note: js, timestamp_unix: meta.issue_unix },
        );
    }
    let esi_range = match meta.range {
        r if r < 0 => "station".to_string(),
        0 => "solarsystem".to_string(),
        r if r >= 32767 => "region".to_string(),
        r => r.to_string(),
    };
    let esi_state = match meta.order_state {
        Some(2) | Some(4) => Some("expired".to_string()),
        Some(3) => Some("cancelled".to_string()),
        _ => None,
    };
    let is_corp = meta.account_key.is_some();
    let wallet_div = meta.account_key.map(|k| ((k.saturating_sub(999)).clamp(1, 7)) as i64);
    let issued_by = snap.market_order_meta.get(&order_id).and_then(|m| m.issued_by).or_else(|| {
        snap.market_orders.get(&order_id).and_then(|o| if is_corp { snap.corporations.get(&o.owner_id).map(|c| c.ceo_id) } else { Some(o.owner_id) })
    });
    snap.market_order_meta.insert(
        order_id,
        eve_db::MarketOrderMeta { issued_unix: meta.issue_unix, duration_days: meta.duration, range: esi_range, issued_by, wallet_division: wallet_div, is_corporation: is_corp, state: esi_state },
    );
}

pub(crate) fn load_market_order_meta(snap: &eve_db::WorldStateSnapshot, o: &MarketOrderRecord, default_unix: u64) -> MarketOrderMeta {
    let nid = market_order_meta_note_id(o.order_id);
    if let Some(note) = snap.owner_notes.get(&nid) {
        if let Ok(meta) = serde_json::from_str::<MarketOrderMeta>(&note.note) {
            return meta;
        }
    }
    if let Some(m) = snap.market_order_meta.get(&o.order_id) {
        let order_state = match m.state.as_deref() {
            Some("expired") => Some(4),
            Some("cancelled") => Some(3),
            _ => None,
        };
        let range = match m.range.as_str() {
            "station" => -1,
            "solarsystem" => 0,
            "region" => 32767,
            s => s.parse().unwrap_or(if o.is_bid { -1 } else { 32767 }),
        };
        return MarketOrderMeta { range, duration: m.duration_days, issue_unix: m.issued_unix, order_state, account_key: m.wallet_division.map(|k| (k as u16) + 999), final_vol_remaining: None, closed_unix: None };
    }
    MarketOrderMeta {
        range: if super::market_contracts::is_permanent_npc_sleeper_buy_order(o) {
            -1
        } else if o.is_npc || !o.is_bid {
            32767
        } else {
            -1
        },
        duration: if o.is_npc { 365 } else { 90 },
        issue_unix: default_unix,
        order_state: None,
        account_key: None,
        final_vol_remaining: None,
        closed_unix: None,
    }
}

pub(crate) fn unix_to_filetime(unix_secs: u64) -> i64 {
    (unix_secs as i64 + 11_644_473_600).saturating_mul(10_000_000)
}

pub(crate) fn notify_own_order_changed(
    ctx: &ServerContext,
    owner_id: i64,
    fallback_char_id: i64,
    order_id: i64,
    reason: &str,
) {
    let (is_corp, in_corp) = ctx.db.with_snapshot(|snap| {
        let is_corp = snap.corporations.contains_key(&owner_id);
        let in_corp = is_corp
            && fallback_char_id > 0
            && snap
                .corporations
                .get(&owner_id)
                .is_some_and(|c| c.members.contains(&fallback_char_id));
        (is_corp, in_corp)
    });
    let payload = crate::services::market_price_history::build_own_order_changed_payload(
        ctx,
        order_id,
        reason,
        is_corp,
    );
    let notif = crate::router::notify_registry::OnOwnOrdersChanged::from_payload(payload);
    if is_corp {
        ctx.emit_typed_with_id_type(
            NotificationTarget::Corporation(owner_id),
            "corpid",
            notif.clone(),
        );
        if !in_corp && fallback_char_id > 0 {
            ctx.emit_typed(NotificationTarget::Character(fallback_char_id), notif);
        }
    } else {
        ctx.emit_typed(NotificationTarget::Character(owner_id), notif);
    }
}

pub(crate) fn resolve_corp_recipient_char(
    snap: &eve_db::WorldStateSnapshot,
    owner_id: i64,
    issued_by: Option<i64>,
) -> i64 {
    if snap.characters.contains_key(&owner_id) {
        return owner_id;
    }
    if let Some(cid) = issued_by.filter(|c| snap.characters.contains_key(c)) {
        return cid;
    }
    snap.corporations
        .get(&owner_id)
        .map(|c| c.ceo_id)
        .unwrap_or(owner_id)
}

fn market_order_descriptor() -> DBRowDescriptor {
    DBRowDescriptor::market_order_header()
}

pub(crate) fn resolve_station_solar_system(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    station_id: i64,
) -> Option<u32> {
    if let Some(st) = snap.structures.get(&station_id) {
        return Some(st.solar_system_id);
    }
    if let Some(st) = ctx.sde.stations.get(&station_id) {
        return Some(st.solar_system_id);
    }
    for sys in ctx.sde.solar_systems.values() {
        if sys.stations.iter().any(|s| s.station_id == station_id) {
            return Some(sys.solar_system_id);
        }
    }
    None
}

pub(crate) fn solar_system_jump_distance(
    ctx: &ServerContext,
    from_sys: u32,
    to_sys: u32,
) -> Option<u32> {
    if from_sys == to_sys {
        return Some(0);
    }
    let mut visited = HashSet::from([from_sys]);
    let mut queue = VecDeque::from([(from_sys, 0_u32)]);
    while let Some((curr, dist)) = queue.pop_front() {
        if dist >= 40 {
            continue;
        }
        for jump in ctx.sde.jumps.values() {
            let neighbor_opt = if jump.from_solar_system_id == curr {
                Some(jump.to_solar_system_id)
            } else if jump.to_solar_system_id == curr {
                Some(jump.from_solar_system_id)
            } else {
                None
            };
            if let Some(neighbor) = neighbor_opt {
                if neighbor == to_sys {
                    return Some(dist + 1);
                }
                if visited.insert(neighbor) {
                    queue.push_back((neighbor, dist + 1));
                }
            }
        }
    }
    None
}

pub(crate) fn can_bid_match_seller_station(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    bid_order: &MarketOrderRecord,
    seller_station_id: i64,
    default_unix: u64,
) -> bool {
    if bid_order.station_id == seller_station_id {
        return true;
    }
    let meta = load_market_order_meta(snap, bid_order, default_unix);
    if meta.range < 0 {
        return false;
    }
    if meta.range >= 32767 {
        return true;
    }
    let Some(bid_sys) = resolve_station_solar_system(ctx, snap, bid_order.station_id) else {
        return false;
    };
    let Some(sell_sys) = resolve_station_solar_system(ctx, snap, seller_station_id) else {
        return false;
    };
    if bid_sys == sell_sys {
        return true;
    }
    if meta.range == 0 {
        return false;
    }
    let Some(jumps) = solar_system_jump_distance(ctx, bid_sys, sell_sys) else {
        return false;
    };
    (jumps as i64) <= meta.range
}

pub(crate) fn is_structure_market_online(snap: &eve_db::WorldStateSnapshot, structure_id: i64) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else { return true };
    if !crate::services::station_structure::structure_lifecycle::is_operational(&st.state)
        || st.state == "HullReinforced"
        || !st.quantum_core_installed
        || st.fuel_blocks == 0
    {
        return false;
    }
    if !matches!(st.type_id, 35826 | 35827 | 35833 | 35834 | 35836 | 40340 | 47512..=47516) {
        return false;
    }
    snap.items.values().any(|item| {
        item.location_id == structure_id
            && item.type_id == 35_892
            && (164..=171).contains(&(item.flag as u16))
            && snap.module_online_states.get(&item.item_id).copied().unwrap_or(true)
            && item.dynamic_attributes.get(&2).copied().unwrap_or(1.0) > 0.0
    })
}

/// Checks whether `char_id` can view market orders at `location_id` (`#553`):
/// NPC stations always return `true`; Upwell structures enforce online market service,
/// `character_has_structure_acl_access`, docking/profile ACLs (including 14-day role freeze),
/// and `SETTING_MARKET_TAX` service ACLs via `check_upwell_market_access_and_rate`.
pub(crate) fn can_caller_view_upwell_market_orders(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    location_id: i64,
    now_unix: u64,
) -> bool {
    crate::domain::market_acl::can_caller_view_market_location_at(
        Some(ctx),
        snap,
        char_id,
        location_id,
        Some(now_unix),
    )
}

pub(crate) fn resolve_structure_broker_rate(snap: &eve_db::WorldStateSnapshot, structure_id: i64) -> f64 {
    let nid = -(1_000_000_000_000_i64.saturating_add(structure_id.abs()));
    if let Some(note) = snap.owner_notes.get(&nid) {
        if let Ok(map) = serde_json::from_str::<HashMap<u8, f64>>(&note.note) {
            if let Some(&owner_rate) = map.get(&0) {
                if owner_rate.is_finite() && owner_rate >= 0.0 {
                    return 0.005 + owner_rate.clamp(0.0, 1.0);
                }
            }
        }
    }
    if let Some(&bps) = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap)
        .access_profiles
        .get(&structure_id)
        .and_then(|p| {
            p.service_settings
                .get(&crate::services::structure_profile_services::SETTING_MARKET_TAX)
        })
    {
        return 0.005 + (bps.max(0) as f64 / 10_000.0).clamp(0.0, 1.0);
    }
    0.015
}

pub(crate) fn structure_owner_broker_share_with_pilot(
    snap: &eve_db::WorldStateSnapshot,
    structure_id: i64,
    broker_fee: IskCents,
    pilot_bps_opt: Option<i64>,
) -> IskCents {
    if broker_fee.0 <= 0 {
        return IskCents(0);
    }
    if let Some(bps) = pilot_bps_opt {
        if bps <= 0 {
            return IskCents(0);
        }
        let owner_rate = (bps as f64 / 10_000.0).clamp(0.0, 1.0);
        let total_rate = 0.005 + owner_rate;
        return IskCents(((broker_fee.0 as f64) * (owner_rate / total_rate)).round() as i64);
    }
    structure_owner_broker_share(snap, structure_id, broker_fee)
}

pub(crate) fn structure_owner_broker_share(
    snap: &eve_db::WorldStateSnapshot,
    structure_id: i64,
    broker_fee: IskCents,
) -> IskCents {
    if broker_fee.0 <= 0 {
        return IskCents(0);
    }
    let nid = -(1_000_000_000_000_i64.saturating_add(structure_id.abs()));
    if let Some(note) = snap.owner_notes.get(&nid) {
        if let Ok(map) = serde_json::from_str::<HashMap<u8, f64>>(&note.note) {
            if let Some(&owner_rate) = map.get(&0) {
                if !owner_rate.is_finite() || owner_rate <= 0.0 {
                    return IskCents(0);
                }
                let clamped = owner_rate.clamp(0.0, 1.0);
                let total_rate = 0.005 + clamped;
                return IskCents(((broker_fee.0 as f64) * (clamped / total_rate)).round() as i64);
            }
        }
    }
    if let Some(&bps) = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap)
        .access_profiles
        .get(&structure_id)
        .and_then(|p| p.service_settings.get(&crate::services::structure_profile_services::SETTING_MARKET_TAX))
    {
        if bps <= 0 {
            return IskCents(0);
        }
        let owner_rate = (bps as f64 / 10_000.0).clamp(0.0, 1.0);
        let total_rate = 0.005 + owner_rate;
        return IskCents(((broker_fee.0 as f64) * (owner_rate / total_rate)).round() as i64);
    }
    IskCents(broker_fee.0 / 2)
}

/// Computes exact integer sales tax in ISK cents (`i128` parts-per-million rounded to nearest cent)
/// from the seller's own Accounting (`16622`) skill level (`R21-P1-4`).
pub fn compute_sales_tax_cents(fill_gross: IskCents, seller_acct_lvl: u8) -> IskCents {
    let tax_rate = compute_sales_tax_rate(seller_acct_lvl);
    let tax_ppm = (tax_rate * 1_000_000.0).round() as i128;
    IskCents((((fill_gross.0 as i128) * tax_ppm + 500_000) / 1_000_000) as i64)
}

const MAX_SUMMARY_ROWSET_TYPES: usize = 3_500;

pub(crate) fn best_asks_to_summary_rows<'a>(
    orders: impl Iterator<Item = &'a MarketOrderRecord>,
) -> Vec<Vec<PyRep>> {
    let mut best_by_type: std::collections::BTreeMap<TypeId, &MarketOrderRecord> =
        std::collections::BTreeMap::new();
    for o in orders {
        match best_by_type.get(&o.type_id) {
            Some(prev) if o.price.0 >= prev.price.0 => {}
            _ => {
                best_by_type.insert(o.type_id, o);
            }
        }
    }
    let mut selected: Vec<&MarketOrderRecord> = if best_by_type.len() <= MAX_SUMMARY_ROWSET_TYPES {
        best_by_type.into_values().collect()
    } else {
        let mut priority: Vec<&MarketOrderRecord> = Vec::with_capacity(MAX_SUMMARY_ROWSET_TYPES);
        let mut rest: Vec<&MarketOrderRecord> = Vec::new();
        for o in best_by_type.into_values() {
            if o.owner_id != 1_000_035 {
                priority.push(o);
            } else {
                rest.push(o);
            }
        }
        let remaining = MAX_SUMMARY_ROWSET_TYPES.saturating_sub(priority.len());
        priority.extend(rest.into_iter().take(remaining));
        priority.sort_unstable_by_key(|o| o.type_id);
        priority
    };
    selected
        .drain(..)
        .map(|o| {
            vec![
                PyRep::Real(o.price.to_wire_f64()),
                PyRep::Real(o.vol_remaining as f64),
                PyRep::Integer(o.type_id as i64),
                PyRep::Integer(o.station_id),
            ]
        })
        .collect()
}

pub(crate) fn sweep_and_notify_expired(ctx: &ServerContext) {
    crate::services::station_structure::structure_upwell_ops::sync_pending_profiles_in_ctx(ctx);
    super::market_contracts::sweep_expired_orders_and_notify(ctx, ctx.now_unix());
}

pub(crate) struct MarketTxFault(pub(crate) RpcFault);

impl eve_db::FromWalError for MarketTxFault {
    fn from_wal_error(err: String) -> Self {
        Self(RpcFault::internal(
            InternalFaultKind::Database,
            format!("PersistenceFailure: {err}"),
        ))
    }
}

impl From<RpcFault> for MarketTxFault {
    #[inline]
    fn from(fault: RpcFault) -> Self {
        Self(fault)
    }
}

pub(crate) fn try_market_mut_snapshot<T>(
    db: &eve_db::WorldRepository,
    f: impl FnOnce(&mut eve_db::WorldStateSnapshot) -> Result<T, RpcFault>,
) -> Result<T, RpcFault> {
    db.try_with_mut_snapshot(|snap| f(snap).map_err(MarketTxFault))
        .map_err(|e| e.0)
}

pub(crate) fn require_market_character(session: &SessionState) -> Result<(u64, i64), RpcFault> {
    let uid = session.user_id.ok_or_else(|| {
        RpcFault::session_mismatch("Unauthorized: authentication required before calling this service")
    })?;
    let cid = session.character_id.ok_or_else(|| {
        RpcFault::session_mismatch(
            "CharacterNotSelected: character selection required before calling this service",
        )
    })?;
    Ok((uid, cid))
}

pub(crate) fn market_arg_fault(err: BridgeRpcError) -> RpcFault {
    RpcFault::internal(InternalFaultKind::InvalidArgument, err.message)
}

pub(crate) fn crp_access_denied_fault(reason: impl Into<String>) -> RpcFault {
    RpcFault::client(ClientError::user_with_args(
        UserErrorKey::CrpAccessDenied,
        [("reason", UserErrorArg::Str(reason.into()))],
    ))
}

pub(crate) fn corp_market_role_fault(err: BridgeRpcError) -> RpcFault {
    if err.code == "CorporationNotFound" {
        RpcFault::internal(InternalFaultKind::NotFound, err.message)
    } else {
        crp_access_denied_fault(err.message)
    }
}

pub(crate) fn upwell_market_fault(err: BridgeRpcError) -> RpcFault {
    if let Some(ce) = err.client_error {
        return RpcFault::Client(*ce);
    }
    match err.code.as_str() {
        "MarketHubOffline" | "MarketServiceOffline" | "StructureMarketOffline" => {
            RpcFault::client(ClientError::user(UserErrorKey::MarketUnavailableToYou))
        }
        "StructureNotFound" => RpcFault::internal(InternalFaultKind::NotFound, err.message),
        _ => RpcFault::internal(InternalFaultKind::InvalidState, err.message),
    }
}

pub(crate) fn market_exceeded_order_count_fault(cur_cnt: usize, max_cnt: usize) -> RpcFault {
    RpcFault::client(ClientError::user_with_args(
        UserErrorKey::MarketExceededOrderCount,
        [
            ("curCnt", UserErrorArg::Int(cur_cnt as i64)),
            ("maxCnt", UserErrorArg::Int(max_cnt as i64)),
        ],
    ))
}

pub(crate) fn not_enough_money_fault(balance: IskCents, amount: IskCents) -> RpcFault {
    RpcFault::client(ClientError::user_with_args(
        UserErrorKey::NotEnoughMoney,
        [
            ("balance", UserErrorArg::IskCents(balance)),
            ("amount", UserErrorArg::IskCents(amount)),
        ],
    ))
}

pub(crate) fn invalid_market_station_fault(
    station_exists_in_other_region: bool,
    station_id: i64,
    reason: impl Into<String>,
) -> RpcFault {
    if station_exists_in_other_region {
        RpcFault::client(ClientError::user(UserErrorKey::MktInvalidRegion))
    } else {
        RpcFault::internal(
            InternalFaultKind::NotFound,
            format!("Station {station_id} not found: {}", reason.into()),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_place_buy_order_station_and_corp_access_fault(
    snap: &eve_db::WorldStateSnapshot,
    station_id: i64,
    region_id: u32,
    char_id: i64,
    station_owner_corp: Option<i64>,
    upwell_opt: Option<(i64, f64, Option<i64>)>,
    target_station_exists: bool,
    use_corp: bool,
    account_key: u16,
    now_unix: u64,
) -> Result<(i64, Option<(i64, f64, Option<i64>)>, i64), RpcFault> {
    let (owner_corp_id, structure_broker_opt) = if let Some(owner_corp) = station_owner_corp {
        (owner_corp, None)
    } else if let Some((st_corp_id, st_rate, pilot_bps)) = upwell_opt {
        (st_corp_id, Some((st_corp_id, st_rate, pilot_bps)))
    } else {
        return Err(invalid_market_station_fault(
            target_station_exists,
            station_id,
            format!("Station {station_id} is not in region {region_id}"),
        ));
    };
    let caller_corp_id = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    if use_corp {
        market_orders_corp_auth::require_corp_market_order_role(
            snap,
            caller_corp_id,
            char_id,
            account_key,
            now_unix,
        )
        .map_err(corp_market_role_fault)?;
    }
    Ok((owner_corp_id, structure_broker_opt, caller_corp_id))
}

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle_fault(ctx, session, service, method, args, kwargs)
        .map(|res| res.map_err(RpcFault::into_bridge_rpc_error))
}

pub(crate) fn handle_fault(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, RpcFault>> {
    if service != "marketProxy" {
        return None;
    }

    match method {
        "GetMarketGroups" => {
            let mut mgs: Vec<&eve_sde::MarketGroupInfo> = ctx.sde.market_groups.values().collect();
            mgs.sort_by_key(|mg| mg.market_group_id);
            let rows = mgs
                .into_iter()
                .map(|mg| {
                    vec![
                        PyRep::Integer(mg.market_group_id as i64),
                        mg.parent_group_id
                            .map(|pid| PyRep::Integer(pid as i64))
                            .unwrap_or(PyRep::None),
                        PyRep::String(mg.name.clone()),
                        PyRep::String(mg.name.clone()),
                        mg.icon_id
                            .map(|iid| PyRep::Integer(iid as i64))
                            .unwrap_or(PyRep::None),
                        PyRep::Integer(i64::from(mg.has_types)),
                    ]
                })
                .collect();
            Some(Ok(PyRep::rowset(
                vec![
                    "marketGroupID",
                    "parentGroupID",
                    "marketGroupName",
                    "description",
                    "iconID",
                    "hasTypes",
                ],
                rows,
            )))
        }

        "GetMarketGroupTypes" | "GetTypesInMarketGroup" => {
            let Some(mg_id) = args.first().and_then(|a| a.as_i64()).map(|v| v as u32) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetMarketGroupTypes requires marketGroupID integer",
                )));
            };
            let type_ids = ctx.sde.types_in_market_group(mg_id);
            let rows = type_ids
                .into_iter()
                .filter_map(|tid| {
                    let t = ctx.sde.types.get(&tid)?;
                    Some(vec![
                        PyRep::Integer(tid as i64),
                        PyRep::String(t.name.clone()),
                        PyRep::Integer(t.group_id as i64),
                        PyRep::Integer(t.category_id as i64),
                        PyRep::Real(t.volume),
                        PyRep::Real(t.base_price),
                    ])
                })
                .collect();
            Some(Ok(PyRep::rowset(
                vec![
                    "typeID",
                    "typeName",
                    "groupID",
                    "categoryID",
                    "volume",
                    "basePrice",
                ],
                rows,
            )))
        }

        "GetOrders" => {
            let (_, char_id) = match require_market_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(region_id) = session.region_id else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    "Session has no active region",
                )));
            };
            let Some(raw_type_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetOrders requires typeID",
                )));
            };
            let type_id = raw_type_id as TypeId;
            let now_unix = ctx.now_unix();
            let (sell_rows, buy_rows) = ctx.db.with_snapshot(|snap| {
                let mut sells = Vec::new();
                let mut buys = Vec::new();
                let mut matching: Vec<&MarketOrderRecord> = snap
                    .market_orders
                    .values()
                    .filter(|o| {
                        o.type_id == type_id
                            && o.vol_remaining > 0
                            && !super::market_contracts::is_order_expired(snap, o, now_unix)
                            && o.region_id == region_id
                            && crate::domain::market_acl::can_caller_view_market_location_at(
                                Some(ctx),
                                snap,
                                char_id,
                                o.station_id,
                                Some(now_unix),
                            )
                    })
                    .collect();
                matching.sort_by_key(|o| o.order_id);
                for o in matching {
                    let cells = crate::services::market_price_history::order_to_packed_cells_with_ctx(ctx, snap, o, now_unix);
                    if o.is_bid {
                        buys.push(cells);
                    } else {
                        sells.push(cells);
                    }
                }
                (sells, buys)
            });
            let hdr = market_order_descriptor();
            let payload = PyRep::Tuple(vec![
                hdr.build_crowset(sell_rows),
                hdr.build_crowset(buy_rows),
            ]);
            Some(Ok(ctx.cache_method_call_result(
                "marketProxy",
                "GetOrders",
                payload,
                "always",
                None,
            )))
        }

        "GetStationAsks" => {
            let (_, char_id) = match require_market_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(station_id) = session.station_id.or(session.structure_id) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    "GetStationAsks requires being docked at a station or structure",
                )));
            };
            let Some(region_id) = session.region_id else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    "Session has no active region",
                )));
            };
            let now_unix = ctx.now_unix();
            let rows = ctx.db.with_snapshot(|snap| {
                best_asks_to_summary_rows(snap.market_orders.values().filter(|o| {
                    !o.is_bid
                        && o.vol_remaining > 0
                        && !super::market_contracts::is_order_expired(snap, o, now_unix)
                        && o.region_id == region_id
                        && o.station_id == station_id
                        && crate::domain::market_acl::can_caller_view_market_location_at(
                            Some(ctx),
                            snap,
                            char_id,
                            o.station_id,
                            Some(now_unix),
                        )
                }))
            });
            Some(Ok(DBRowDescriptor::market_summary_header()
                .build_cindexed_rowset("typeID", rows)))
        }

        "GetRegionBest" => {
            let (_, char_id) = match require_market_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(region_id) = session.region_id else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    "Session has no active region",
                )));
            };
            let now_unix = ctx.now_unix();
            let rows = ctx.db.with_snapshot(|snap| {
                best_asks_to_summary_rows(snap.market_orders.values().filter(|o| {
                    !o.is_bid
                        && o.vol_remaining > 0
                        && !super::market_contracts::is_order_expired(snap, o, now_unix)
                        && o.region_id == region_id
                        && crate::domain::market_acl::can_caller_view_market_location_at(
                            Some(ctx),
                            snap,
                            char_id,
                            o.station_id,
                            Some(now_unix),
                        )
                }))
            });
            Some(Ok(DBRowDescriptor::market_summary_header()
                .build_cindexed_rowset("typeID", rows)))
        }

        "GetCharOrders" => {
            let (_, char_id) = match require_market_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let filter_type_id = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&tid| tid > 0)
                .map(|tid| tid as TypeId);
            let now_unix = ctx.now_unix();
            let rows = ctx.db.with_snapshot(|snap| {
                let mut orders: Vec<&MarketOrderRecord> = snap
                    .market_orders
                    .values()
                    .filter(|o| {
                        o.owner_id == char_id
                            && !o.is_npc
                            && o.vol_remaining > 0
                            && !super::market_contracts::is_order_expired(snap, o, now_unix)
                            && filter_type_id.map(|tid| o.type_id == tid).unwrap_or(true)
                    })
                    .collect();
                orders.sort_by_key(|o| o.order_id);
                orders
                    .into_iter()
                    .map(|o| {
                        let meta = load_market_order_meta(snap, o, now_unix);
                        let (sys_id, const_id) =
                            crate::services::market_price_history::resolve_station_solar_and_constellation(
                                ctx,
                                snap,
                                o.station_id,
                            );
                        vec![
                            PyRep::Integer(o.order_id),
                            PyRep::Integer(o.type_id as i64),
                            PyRep::Bool(o.is_bid),
                            PyRep::Real(o.price.to_wire_f64()),
                            PyRep::Integer(o.vol_remaining as i64),
                            PyRep::Integer(o.station_id),
                            PyRep::Integer(meta.range),
                            PyRep::Integer(unix_to_filetime(meta.issue_unix)),
                            PyRep::Integer(meta.duration),
                            PyRep::Integer(o.min_volume as i64),
                            PyRep::Real(o.escrow.to_wire_f64()),
                            PyRep::Integer(o.vol_entered as i64),
                            PyRep::Integer(char_id),
                            PyRep::Integer(o.region_id as i64),
                            PyRep::Integer(sys_id as i64),
                            PyRep::Integer(const_id as i64),
                            PyRep::Integer(1),
                            PyRep::Bool(false),
                            PyRep::Integer(1000),
                            PyRep::Integer(1000),
                            PyRep::Bool(false),
                        ]
                    })
                    .collect()
            });
            Some(Ok(PyRep::rowset(
                vec![
                    "orderID", "typeID", "bid", "price", "volRemaining", "stationID", "range",
                    "issueDate", "duration", "minVolume", "escrow", "volEntered", "charID",
                    "regionID", "solarSystemID", "constellationID", "orderState", "contraband",
                    "accountID", "keyID", "isCorp",
                ],
                rows,
            )))
        }

        "GetCharEscrow" => {
            let (_, char_id) = match require_market_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now_unix = ctx.now_unix();
            let (total_escrow, total_remaining_cost, items_escrow, rows) = ctx.db.with_snapshot(|snap| {
                let mut esc_sum = IskCents(0);
                let mut full_sum = IskCents(0);
                let mut sell_items_sum = IskCents(0);
                let mut order_rows = Vec::new();
                for o in snap.market_orders.values().filter(|o| {
                    o.owner_id == char_id
                        && !o.is_npc
                        && !o.is_bid
                        && o.vol_remaining > 0
                        && !super::market_contracts::is_order_expired(snap, o, now_unix)
                }) {
                    let val = o.price.checked_mul_qty(o.vol_remaining as i64).unwrap_or(IskCents(0));
                    sell_items_sum = sell_items_sum.checked_add(val).unwrap_or(sell_items_sum);
                }
                let mut orders: Vec<&MarketOrderRecord> = snap
                    .market_orders
                    .values()
                    .filter(|o| {
                        o.owner_id == char_id
                            && !o.is_npc
                            && o.is_bid
                            && o.vol_remaining > 0
                            && !super::market_contracts::is_order_expired(snap, o, now_unix)
                    })
                    .collect();
                orders.sort_by_key(|o| o.order_id);
                for o in orders {
                    let full_cost = o
                        .price
                        .checked_mul_qty(o.vol_remaining as i64)
                        .unwrap_or(IskCents(0));
                    esc_sum = esc_sum.checked_add(o.escrow).unwrap_or(esc_sum);
                    full_sum = full_sum.checked_add(full_cost).unwrap_or(full_sum);
                    order_rows.push(PyRep::keyval([
                        ("orderID", PyRep::Integer(o.order_id)),
                        ("typeID", PyRep::Integer(o.type_id as i64)),
                        ("stationID", PyRep::Integer(o.station_id)),
                        ("escrow", PyRep::Real(o.escrow.to_wire_f64())),
                        ("escrowISK", PyRep::Real(o.escrow.to_wire_f64())),
                        ("remainingCostISK", PyRep::Real(full_cost.to_wire_f64())),
                    ]));
                }
                (esc_sum, full_sum, sell_items_sum, order_rows)
            });
            let uncovered = total_remaining_cost
                .checked_sub(total_escrow)
                .unwrap_or(IskCents(0));
            Some(Ok(PyRep::keyval([
                ("escrow", PyRep::Real(total_escrow.to_wire_f64())),
                ("iskEscrow", PyRep::Real(total_escrow.to_wire_f64())),
                ("itemsEscrow", PyRep::Real(items_escrow.to_wire_f64())),
                ("totalEscrow", PyRep::Real(total_escrow.to_wire_f64())),
                ("totalEscrowISK", PyRep::Real(total_escrow.to_wire_f64())),
                (
                    "totalRemainingCostISK",
                    PyRep::Real(total_remaining_cost.to_wire_f64()),
                ),
                ("additionalToCover", PyRep::Real(uncovered.to_wire_f64())),
                ("additionalToCoverISK", PyRep::Real(uncovered.to_wire_f64())),
                ("orders", PyRep::List(rows)),
            ])))
        }

        "PlaceBuyOrder" => {
            let (_, char_id) = match require_market_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let docked_station_id = session.station_id.or(session.structure_id);
            let rpc = RpcArgs::new(args, _kwargs);
            let arg_station_id = match rpc.opt_positive_i64(0, "stationID") {
                Ok(v) => v,
                Err(e) => return Some(Err(market_arg_fault(e))),
            };
            let Some(station_id) = arg_station_id.or(docked_station_id) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    "Character must be docked at a station or specify a stationID to place a market order",
                )));
            };
            let Some(region_id) = session.region_id else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    "Session has no active region",
                )));
            };
            let raw_type_id = match rpc.req_positive_i64(1, "typeID") {
                Ok(v) => v,
                Err(e) => return Some(Err(market_arg_fault(e))),
            };
            let type_id = raw_type_id as TypeId;
            let price_isk = match rpc.req_positive_f64(2, "price") {
                Ok(v) => v,
                Err(e) => return Some(Err(market_arg_fault(e))),
            };
            let quantity = match rpc.req_positive_i64(3, "quantity") {
                Ok(v) => v,
                Err(e) => return Some(Err(market_arg_fault(e))),
            };
            let is_bid = true;
            let is_buy_stuff_sig = args.len() >= 8 && matches!(args.get(6), Some(PyRep::None));
            let is_v24_buy_sig = matches!(args.get(6), Some(PyRep::Integer(_))) || is_buy_stuff_sig;
            let order_range = if is_v24_buy_sig {
                match rpc.opt_i64(4, "orderRange") {
                    Ok(v) => v.unwrap_or(-1),
                    Err(e) => return Some(Err(market_arg_fault(e))),
                }
            } else {
                match rpc.opt_i64_any(99, &["orderRange", "range"]) {
                    Ok(v) => v.unwrap_or(-1),
                    Err(e) => return Some(Err(market_arg_fault(e))),
                }
            };
            let min_volume_i32 = match rpc.opt_positive_i64(5, "minVolume") {
                Ok(v) => match ItemQty::try_from_i64(v.unwrap_or(1)).and_then(ItemQty::try_into_stack_i32) {
                    Ok(mv) => mv,
                    Err(e) => {
                        return Some(Err(RpcFault::internal(
                            InternalFaultKind::InvalidArgument,
                            e.to_string(),
                        )));
                    }
                },
                Err(e) => return Some(Err(market_arg_fault(e))),
            };
            let duration_days = if is_buy_stuff_sig {
                match rpc.opt_i64(8, "duration") {
                    Ok(v) => v.unwrap_or(0),
                    Err(e) => return Some(Err(market_arg_fault(e))),
                }
            } else if is_v24_buy_sig {
                match rpc.opt_i64(6, "duration") {
                    Ok(v) => v.unwrap_or(90),
                    Err(e) => return Some(Err(market_arg_fault(e))),
                }
            } else {
                match rpc.opt_i64(4, "duration") {
                    Ok(v) => v.unwrap_or(90),
                    Err(e) => return Some(Err(market_arg_fault(e))),
                }
            };

            let use_corp = match rpc.opt_boolish(7, "useCorp") {
                Ok(v) => v.unwrap_or(false),
                Err(e) => return Some(Err(market_arg_fault(e))),
            };
            let account_key = if is_buy_stuff_sig || (is_v24_buy_sig && matches!(args.get(8), Some(PyRep::Real(_)))) {
                match rpc.opt_i64(9, "accountKey") {
                    Ok(v) => v.unwrap_or(session.corp_account_key as i64).clamp(1000, 1006) as u16,
                    Err(e) => return Some(Err(market_arg_fault(e))),
                }
            } else {
                match rpc.opt_i64(8, "accountKey") {
                    Ok(v) => v.unwrap_or(session.corp_account_key as i64).clamp(1000, 1006) as u16,
                    Err(e) => return Some(Err(market_arg_fault(e))),
                }
            };

            let Some(quantity_i32) = ItemQty::try_from_i64(quantity)
                .and_then(ItemQty::try_into_stack_i32)
                .ok()
                .filter(|_| {
                    price_isk.is_finite()
                        && price_isk > 0.0
                        && [0, 1, 3, 7, 14, 30, 90].contains(&duration_days)
                        && matches!(order_range, -1 | 0 | 1..=40 | 32767)
                })
            else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "Market order requires finite price > 0, positive quantity, valid range, and duration in [0, 1, 3, 7, 14, 30, 90]",
                )));
            };
            if !super::market_contracts::is_valid_4_sig_fig_price(price_isk) {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!(
                        "Order price {price_isk} violates EVE 4-significant-figure tick size rule"
                    ),
                )));
            }
            let station_info = ctx.sde.solar_systems.values().find_map(|sys| {
                if sys.region_id == region_id || type_id == PLEX_TYPE_ID {
                    sys.stations.iter().find(|st| st.station_id == station_id)
                } else {
                    None
                }
            });
            let station_owner_corp = station_info.map(|s| s.owner_corporation_id).unwrap_or(0);
            let owner_faction_id = station_info.and_then(|s| s.owner_faction_id);

            let (broker_lvl, _acct_lvl, mt_lvl, vis_lvl, proc_lvl, proc_ok, in_same_region, target_station_exists, faction_standing, corp_standing, max_open_orders, m_tier) =
                ctx.db.with_snapshot(|snap| {
                    let sk = snap.skills.get(&char_id);
                    let b_lvl = sk.and_then(|m| m.get(&3446)).map(|s| s.level).unwrap_or(0);
                    let a_lvl = sk.and_then(|m| m.get(&16622)).map(|s| s.level).unwrap_or(0);
                    let m_lvl = sk.and_then(|m| m.get(&16597)).map(|s| s.level).unwrap_or(0);
                    let v_lvl = sk
                        .and_then(|m| m.get(&3447))
                        .map(|s| s.level)
                        .unwrap_or(0);
                    let p_lvl = sk.and_then(|m| m.get(&16594)).map(|s| s.level).unwrap_or(0);
                    let max_proc_jumps =
                        super::market_contracts::max_remote_jumps_for_skill_level(p_lvl);
                    let caller_sys = session
                        .solar_system_id
                        .or_else(|| docked_station_id.and_then(|ds| resolve_station_solar_system(ctx, snap, ds)));
                    let target_sys = resolve_station_solar_system(ctx, snap, station_id);
                    let same_reg = target_sys.is_some_and(|ts| {
                        ctx.sde
                            .solar_systems
                            .get(&ts)
                            .is_some_and(|s| s.region_id == region_id)
                    });
                    let p_ok = p_lvl > 0
                        && same_reg
                        && (max_proc_jumps >= 32_767
                            || match (caller_sys, target_sys) {
                                (Some(a), Some(b)) if a == b => true,
                                (Some(a), Some(b)) if max_proc_jumps > 0 => {
                                    solar_system_jump_distance(ctx, a, b)
                                        .is_some_and(|d| (d as i64) <= max_proc_jumps)
                                }
                                _ => false,
                            });
                    let trade_lvl = sk.and_then(|m| m.get(&3443)).map(|s| s.level).unwrap_or(0) as usize;
                    let retail_lvl = sk.and_then(|m| m.get(&3444)).map(|s| s.level).unwrap_or(0) as usize;
                    let wholesale_lvl = sk.and_then(|m| m.get(&16596)).map(|s| s.level).unwrap_or(0) as usize;
                    let tycoon_lvl = sk.and_then(|m| m.get(&18580)).map(|s| s.level).unwrap_or(0) as usize;
                    let order_limit = 5 + 4 * trade_lvl + 8 * retail_lvl + 16 * wholesale_lvl + 32 * tycoon_lvl;
                    let ch = snap.characters.get(&char_id);
                    let f_st = ch
                        .and_then(|c| owner_faction_id.and_then(|fid| c.standings.get(&fid).copied()))
                        .unwrap_or(0.0);
                    let c_st = ch
                        .and_then(|c| c.standings.get(&station_owner_corp).copied())
                        .unwrap_or(0.0);
                    let m_sys = target_sys.unwrap_or(0);
                    let tier = snap.fw_runtime.ihub_tiers.get(&m_sys).copied().unwrap_or(0);
                    (b_lvl, a_lvl, m_lvl, v_lvl, p_lvl, p_ok, same_reg, target_sys.is_some(), f_st, c_st, order_limit, tier)
                });
            // Immediate buys (duration == 0) and PLEX orders are valid from space or remotely within
            // the active region; resting buy orders at a non-docked station require Procurement skill.
            if docked_station_id != Some(station_id) && type_id != PLEX_TYPE_ID {
                if duration_days == 0 {
                    if !in_same_region {
                        return Some(Err(invalid_market_station_fault(
                            target_station_exists,
                            station_id,
                            format!(
                                "Cannot place immediate market buy at out-of-region station {station_id}"
                            ),
                        )));
                    }
                } else if let Some(docked) = docked_station_id {
                    if !proc_ok {
                        return Some(Err(if !in_same_region {
                            invalid_market_station_fault(
                                target_station_exists,
                                station_id,
                                format!(
                                    "Cannot place market order at station {station_id} while docked at {docked}"
                                ),
                            )
                        } else {
                            RpcFault::internal(
                                InternalFaultKind::InvalidState,
                                format!(
                                    "Cannot place market order at station {station_id} while docked at {docked}"
                                ),
                            )
                        }));
                    }
                } else if proc_lvl == 0 {
                    return Some(Err(RpcFault::internal(
                        InternalFaultKind::InvalidState,
                        "Character must be docked at a station or structure to place a non-immediate market order",
                    )));
                } else if !proc_ok {
                    return Some(Err(if !in_same_region {
                        invalid_market_station_fault(
                            target_station_exists,
                            station_id,
                            format!("Cannot place market order at out-of-region station {station_id}"),
                        )
                    } else {
                        RpcFault::internal(
                            InternalFaultKind::InvalidState,
                            format!(
                                "Procurement skill level {proc_lvl} is insufficient for remote station {station_id}"
                            ),
                        )
                    }));
                }
            }
            if (!is_buy_stuff_sig || duration_days > 0)
                && type_id != PLEX_TYPE_ID
                && order_range > super::market_contracts::max_remote_jumps_for_skill_level(vis_lvl)
            {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    format!(
                        "Buy order range {order_range} exceeds maximum range {} for Visibility skill level {vis_lvl}",
                        super::market_contracts::max_remote_jumps_for_skill_level(vis_lvl)
                    ),
                )));
            }
            let order_price = IskCents::from_f64_isk(price_isk);
            if order_price.checked_mul_qty(quantity).is_none() {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "Order total cost overflows 64-bit ISK cents",
                )));
            }
            let now_unix = ctx.now_unix();
            let station_owner_corp_opt = station_info.map(|s| s.owner_corporation_id);
            if let Err(e) = ctx.db.with_snapshot(|snap| -> Result<(), RpcFault> {
                let upwell_opt = crate::services::structure_profile_services::check_upwell_market_access_and_rate(
                    ctx, snap, station_id, char_id, now_unix, "MarketHubOffline",
                )
                .map_err(upwell_market_fault)?;
                let _ = resolve_place_buy_order_station_and_corp_access_fault(
                    snap,
                    station_id,
                    region_id,
                    char_id,
                    station_owner_corp_opt,
                    upwell_opt,
                    target_station_exists,
                    use_corp,
                    account_key,
                    now_unix,
                )?;
                Ok(())
            }) {
                return Some(Err(e));
            }
            sweep_and_notify_expired(ctx);
            let tax_collector = crate::services::wallet_serverops::tax_collector_id(ctx);

            let res = try_market_mut_snapshot(&ctx.db, |snap| {
                let upwell_opt = crate::services::structure_profile_services::apply_due_profiles_and_check_upwell_market(
                    ctx, snap, station_id, char_id, now_unix, "MarketHubOffline",
                )
                .map_err(upwell_market_fault)?;
                let (owner_corp_id, structure_broker_opt, caller_corp_id) =
                    resolve_place_buy_order_station_and_corp_access_fault(
                        snap,
                        station_id,
                        region_id,
                        char_id,
                        station_owner_corp_opt,
                        upwell_opt,
                        target_station_exists,
                        use_corp,
                        account_key,
                        now_unix,
                    )?;
                let broker_rate = if let Some((_, st_rate, _)) = structure_broker_opt {
                    st_rate
                } else {
                    let tier_mult = 1.0 - (f64::from(m_tier) * 0.10).min(0.50);
                    compute_broker_fee_rate(broker_lvl, faction_standing, corp_standing) * tier_mult
                };
                let div_id = (account_key.saturating_sub(999)).clamp(1, 7) as u8;
                if use_corp {
                    if let Some(corp) = snap.corporations.get_mut(&caller_corp_id) {
                        corp.ensure_wallet_divisions();
                    }
                }
                let order_owner_id = if use_corp { caller_corp_id } else { char_id };

                let escrow_fraction = if mt_lvl > 0 {
                    0.75_f64.powi(mt_lvl.min(5) as i32)
                } else {
                    1.0
                };

                // Collect matching opposite orders sorted by best price-time priority
                let bid_sys_opt = resolve_station_solar_system(ctx, snap, station_id);
                let mut candidate_ids: Vec<(i64, i64)> = snap
                    .market_orders
                    .values()
                    .filter(|o| {
                        let reach_ok = if type_id == PLEX_TYPE_ID {
                            true
                        } else if o.station_id == station_id {
                            true
                        } else if is_bid && o.region_id == region_id && order_range >= 0 {
                            if order_range >= 32767 {
                                true
                            } else {
                                let sell_sys_opt = resolve_station_solar_system(ctx, snap, o.station_id);
                                match (bid_sys_opt, sell_sys_opt) {
                                    (Some(bs), Some(ss)) if bs == ss => true,
                                    (Some(bs), Some(ss)) if order_range > 0 => {
                                        solar_system_jump_distance(ctx, bs, ss)
                                            .is_some_and(|d| (d as i64) <= order_range)
                                    }
                                    _ => false,
                                }
                            }
                        } else {
                            false
                        };
                        let struct_ok = if o.station_id == station_id || !snap.structures.contains_key(&o.station_id) {
                            true
                        } else if o.is_bid {
                            is_structure_market_online(snap, o.station_id)
                        } else {
                            crate::services::structure_profile_services::check_upwell_market_access_and_rate(
                                ctx, snap, o.station_id, char_id, now_unix, "MarketHubOffline",
                            ).is_ok()
                        };
                        o.type_id == type_id
                            && struct_ok
                            && reach_ok
                            && o.is_bid != is_bid
                            && o.vol_remaining > 0
                            && !super::market_contracts::is_order_expired(snap, o, now_unix)
                            && ((is_bid && o.price.0 <= order_price.0)
                                || (!is_bid && o.price.0 >= order_price.0))
                    })
                    .map(|o| (o.order_id, o.price.0))
                    .collect();

                if is_bid {
                    candidate_ids.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
                } else {
                    candidate_ids.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                }

                let mut remaining_qty = quantity_i32;
                let mut first_matched_oid = None;
                let mut actual_sales_tax_charged = IskCents(0);
                let mut matched_sellers: Vec<(i64, i64)> = Vec::new();
                let mut delivered_items: Vec<(i64, TypeId, i64, i64)> = Vec::new();
                let mut career_fills: Vec<(i64, i64, u32, IskCents)> = Vec::new();

                for (oid, _) in candidate_ids {
                    if remaining_qty <= 0 {
                        break;
                    }
                    let Some(resting) = snap.market_orders.get(&oid).cloned() else {
                        continue;
                    };
                    let fill_qty = remaining_qty.min(resting.vol_remaining);
                    if fill_qty <= 0 {
                        continue;
                    }
                    let Some(fill_gross) = resting.price.checked_mul_qty(fill_qty as i64) else {
                        continue;
                    };

                    if is_bid {
                        let cur_bal = if use_corp {
                            snap.corporations
                                .get(&caller_corp_id)
                                .map(|c| c.division_balance(div_id))
                                .unwrap_or(IskCents(0))
                        } else {
                            snap.characters
                                .get(&char_id)
                                .map(|c| c.balance)
                                .unwrap_or(IskCents(0))
                        };
                        let Some(next_buyer_bal) = cur_bal.checked_sub(fill_gross) else {
                            return Err(not_enough_money_fault(cur_bal, fill_gross));
                        };
                        let buyer_bal = if use_corp {
                            snap.corporations.get_mut(&caller_corp_id).map(|corp| {
                                corp.set_division_balance(div_id, next_buyer_bal);
                                next_buyer_bal
                            })
                        } else {
                            snap.characters.get_mut(&char_id).map(|buyer| {
                                buyer.balance = next_buyer_bal;
                                buyer.balance
                            })
                        };
                        let (mut seller_net, mut seller_bal, mut fill_tax) = (IskCents(0), None, IskCents(0));
                        if !resting.is_npc {
                            matched_sellers.push((oid, resting.owner_id));
                            let seller_meta = load_market_order_meta(snap, &resting, now_unix);
                            let seller_acct_lvl = snap
                                .skills
                                .get(&resting.owner_id)
                                .and_then(|m| m.get(&16622))
                                .map(|s| s.level)
                                .unwrap_or(0);
                            fill_tax = compute_sales_tax_cents(fill_gross, seller_acct_lvl);
                            actual_sales_tax_charged = actual_sales_tax_charged
                                .checked_add(fill_tax)
                                .unwrap_or(actual_sales_tax_charged);
                            seller_net = fill_gross.checked_sub(fill_tax).unwrap_or(IskCents(0));
                            if let Some(seller) = snap.characters.get_mut(&resting.owner_id) {
                                seller.balance = seller.balance.checked_add(seller_net).unwrap_or(seller.balance);
                                seller_bal = Some(seller.balance);
                            } else if let Some(seller_corp) = snap.corporations.get_mut(&resting.owner_id) {
                                let s_div = (seller_meta.account_key.unwrap_or(1000).saturating_sub(999)).clamp(1, 7) as u8;
                                let s_bal = seller_corp.credit_division(s_div, seller_net);
                                seller_bal = Some(s_bal);
                            }
                        }
                        snap.journal_market_fill(eve_db::ledger::MarketFill {
                            buyer_id: order_owner_id,
                            seller_id: resting.owner_id,
                            type_id,
                            quantity: fill_qty as i64,
                            price: resting.price,
                            location_id: station_id,
                            date_unix: now_unix,
                            gross: fill_gross,
                            buyer_balance_after: buyer_bal,
                            seller_net,
                            seller_balance_after: seller_bal,
                            sales_tax: fill_tax,
                            tax_collector_id: tax_collector,
                            region_id: Some(resting.region_id),
                        });
                        career_fills.push((order_owner_id, resting.owner_id, type_id, fill_gross));
                        // PLEX trades settle into the account-wide PLEX Vault for characters, or Deliveries for corporations.
                        let settled_to_vault = if type_id == PLEX_TYPE_ID && !use_corp {
                            snap.adjust_plex_vault(order_owner_id, fill_qty as i64).is_some()
                        } else {
                            false
                        };
                        if !settled_to_vault {
                            snap.next_entity_id += 1;
                            let new_item_id = snap.next_entity_id;
                            let deliv_flag = if use_corp {
                                InventoryFlag::Deliveries
                            } else {
                                InventoryFlag::Hangar
                            };
                            let deliv_station = if type_id == PLEX_TYPE_ID {
                                station_id
                            } else {
                                resting.station_id
                            };
                            let rec = InventoryItemRecord {
                                item_id: new_item_id,
                                type_id,
                                owner_id: order_owner_id,
                                location_id: deliv_station,
                                flag: deliv_flag,
                                quantity: fill_qty,
                                singleton: false,
                                version: 1,
                                ..Default::default()
                            };
                            snap.items.insert(new_item_id, rec);
                            delivered_items.push((new_item_id, type_id, deliv_flag as i64, deliv_station));
                        }
                    }

                    let mut resting_completed = false;
                    if let Some(o_mut) = snap.market_orders.get_mut(&oid) {
                        // NPC-seeded skillbook/blueprint sell orders (SDE categoryID 16 = Skill,
                        // 9 = Blueprint; same rule as `world_seeder`) are infinite NPC stock.
                        let is_npc_skill_or_bp = o_mut.is_npc
                            && !o_mut.is_bid
                            && ctx
                                .sde
                                .types
                                .get(&o_mut.type_id)
                                .map(|t| t.category_id == 16 || t.category_id == 9)
                                .unwrap_or(false);
                        if is_npc_skill_or_bp {
                            o_mut.vol_remaining = o_mut.vol_entered;
                        } else {
                            o_mut.vol_remaining -= fill_qty;
                            if o_mut.vol_remaining == 0 && !o_mut.is_npc {
                                resting_completed = true;
                            }
                        }
                        if o_mut.is_bid {
                            o_mut.escrow =
                                o_mut.escrow.checked_sub(fill_gross).unwrap_or(IskCents(0));
                        }
                    }
                    if resting_completed {
                        let mut r_meta = load_market_order_meta(snap, &resting, now_unix);
                        r_meta.order_state = Some(2);
                        r_meta.final_vol_remaining = Some(0);
                        r_meta.closed_unix = Some(now_unix);
                        save_market_order_meta(snap, oid, r_meta);
                    }
                    remaining_qty -= fill_qty;
                    if first_matched_oid.is_none() {
                        first_matched_oid = Some(oid);
                    }
                }

                if remaining_qty == 0 {
                    return Ok((
                        first_matched_oid.unwrap_or(0),
                        order_owner_id,
                        true,
                        IskCents(0),
                        actual_sales_tax_charged,
                        IskCents(0),
                        matched_sellers,
                        delivered_items,
                        career_fills,
                    ));
                }

                if duration_days == 0 {
                    return Err(RpcFault::client(ClientError::user(
                        UserErrorKey::MktOrderDidNotMatch,
                    )));
                }

                let active_open_orders = snap
                    .market_orders
                    .values()
                    .filter(|o| o.owner_id == order_owner_id && !o.is_npc && o.vol_remaining > 0)
                    .count();
                if active_open_orders >= max_open_orders {
                    return Err(market_exceeded_order_count_fault(
                        active_open_orders,
                        max_open_orders,
                    ));
                }

                let full_esc = order_price
                    .checked_mul_qty(remaining_qty as i64)
                    .unwrap_or(IskCents(0));
                let broker_ppm = (broker_rate * 1_000_000.0).round() as i128;
                let broker_fee = IskCents((((full_esc.0 as i128) * broker_ppm + 500_000) / 1_000_000) as i64)
                    .max(IskCents(10_000));
                let escrow = if mt_lvl > 0 {
                    IskCents(((full_esc.0 as f64) * escrow_fraction).round() as i64)
                } else {
                    full_esc
                };
                let resting_need = broker_fee.checked_add(escrow).ok_or_else(|| {
                    RpcFault::internal(
                        InternalFaultKind::InvalidArgument,
                        "Order escrow + broker fee overflow",
                    )
                })?;
                let cur_bal = if use_corp {
                    snap.corporations
                        .get(&caller_corp_id)
                        .map(|c| c.division_balance(div_id))
                        .unwrap_or(IskCents(0))
                } else {
                    snap.characters
                        .get(&char_id)
                        .map(|c| c.balance)
                        .unwrap_or(IskCents(0))
                };
                if cur_bal.checked_sub(resting_need).is_none() {
                    return Err(RpcFault::client(ClientError::user_with_args(
                        UserErrorKey::MktNotEnoughCash,
                        [
                            ("cashAmount", UserErrorArg::IskCents(escrow)),
                            ("tax", UserErrorArg::IskCents(broker_fee)),
                            ("balance", UserErrorArg::IskCents(cur_bal)),
                        ],
                    )));
                }
                let _ = if use_corp {
                    if let Some(corp) = snap.corporations.get_mut(&caller_corp_id) {
                        let bal_after = corp.division_balance(div_id).checked_sub(broker_fee).unwrap_or(IskCents(0));
                        corp.set_division_balance(div_id, bal_after);
                        snap.append_journal(caller_corp_id, "MarketBrokerFee", broker_fee, bal_after, format!("Broker fee for corporate order on type {type_id}"));
                        Some(bal_after)
                    } else {
                        None
                    }
                } else if let Some(ch) = snap.characters.get_mut(&char_id) {
                    ch.balance = ch.balance.checked_sub(broker_fee).unwrap_or(IskCents(0));
                    let bal_after = ch.balance;
                    snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
                        owner_id: char_id,
                        entry_type: "MarketBrokerFee",
                        amount: IskCents(-broker_fee.0),
                        balance_after: bal_after,
                        reason: format!("Broker fee for order on type {type_id}"),
                        meta: eve_db::ledger::JournalMeta::new(eve_db::ledger::ref_types::BROKER_FEE, char_id, owner_corp_id, now_unix),
                    });
                    Some(bal_after)
                } else {
                    None
                };
                if let Some((st_corp_id, _, pilot_bps)) = structure_broker_opt {
                    let owner_share = structure_owner_broker_share_with_pilot(snap, station_id, broker_fee, pilot_bps);
                    if owner_share.0 > 0 {
                        crate::services::station_structure::structure_upwell_ops::credit_structure_owner_corp_div1(
                            snap, st_corp_id, owner_share, eve_db::ledger::ref_types::BROKER_FEE,
                            "MarketBrokerFee", order_owner_id, format!("Structure market broker fee for order on type {type_id}"), now_unix,
                        );
                    }
                }
                let escrow_bal = if use_corp {
                    snap.corporations.get_mut(&caller_corp_id).map(|corp| {
                        let next_bal = corp.division_balance(div_id).checked_sub(escrow).unwrap_or(IskCents(0));
                        corp.set_division_balance(div_id, next_bal);
                        next_bal
                    })
                } else {
                    snap.characters.get_mut(&char_id).map(|buyer| {
                        buyer.balance = buyer.balance.checked_sub(escrow).unwrap_or(IskCents(0));
                        buyer.balance
                    })
                };

                snap.next_entity_id += 1;
                let new_oid = snap.next_entity_id;
                let eff_min_vol = min_volume_i32.min(remaining_qty).max(1);
                snap.market_orders.insert(
                    new_oid,
                    MarketOrderRecord {
                        order_id: new_oid, owner_id: order_owner_id, station_id, region_id, type_id, is_bid,
                        price: order_price, vol_entered: quantity_i32, vol_remaining: remaining_qty, min_volume: eff_min_vol, is_npc: false, escrow,
                    },
                );
                save_market_order_meta(
                    snap,
                    new_oid,
                    MarketOrderMeta {
                        range: order_range, duration: duration_days, issue_unix: now_unix, order_state: None,
                        account_key: if use_corp { Some(account_key) } else { None }, final_vol_remaining: None, closed_unix: None,
                    },
                );
                if let Some(m) = snap.market_order_meta.get_mut(&new_oid) {
                    m.issued_by = Some(char_id);
                }
                if let Some(bal) = escrow_bal {
                    if escrow.0 > 0 {
                        snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
                            owner_id: order_owner_id,
                            entry_type: "MarketEscrow",
                            amount: IskCents(-escrow.0),
                            balance_after: bal,
                            reason: format!("Escrow for buy order {new_oid}"),
                            meta: eve_db::ledger::JournalMeta::new(eve_db::ledger::ref_types::MARKET_ESCROW, order_owner_id, 0, now_unix)
                                .with_context(eve_db::ledger::JournalContext::MarketOrder, new_oid),
                        });
                    }
                }
                Ok((new_oid, order_owner_id, false, broker_fee, actual_sales_tax_charged, escrow, matched_sellers, delivered_items, career_fills))
            });

            match res {
                Ok((order_id, order_owner_id, filled_immediately, broker_fee, actual_sales_tax_charged, escrow_cents, matched_sellers, delivered_items, career_fills)) => {
                    for (b_id, s_id, tid, gross) in career_fills {
                        crate::services::quasar_career_goals::record_market_fill_career_goals(
                            ctx, b_id, s_id, tid, gross,
                        );
                    }
                    for (matched_oid, seller_id) in matched_sellers {
                        notify_own_order_changed(ctx, seller_id, 0, matched_oid, "Change");
                    }
                    for (iid, tid, flag_id, loc_id) in delivered_items {
                        // "OnMarketItemReceived" is emitted by the server; the client-local
                        // "OnClientEvent_MarketItemReceived" is scattered internally by MarketQuote.
                        ctx.emit_typed(
                            NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnMarketItemReceived {
                                item_id: iid,
                                type_id: tid as i64,
                                flag: flag_id,
                                location_id: loc_id,
                            },
                        );
                    }
                    notify_own_order_changed(
                        ctx,
                        order_owner_id,
                        char_id,
                        order_id,
                        if filled_immediately { "Change" } else { "Add" },
                    );
                    Some(Ok(PyRep::keyval([
                        ("orderID", PyRep::Integer(order_id)), ("filledImmediately", PyRep::Bool(filled_immediately)),
                        ("brokerFeeISK", PyRep::Real(broker_fee.to_wire_f64())), ("salesTaxISK", PyRep::Real(actual_sales_tax_charged.to_wire_f64())),
                        ("escrowISK", PyRep::Real(escrow_cents.to_wire_f64())), ("range", PyRep::Integer(order_range)),
                        ("orderRange", PyRep::Integer(order_range)), ("duration", PyRep::Integer(duration_days)),
                        ("minVolume", PyRep::Integer(min_volume_i32 as i64)), ("issueDate", PyRep::Integer(unix_to_filetime(now_unix))),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        "CharGetTransactions" | "CorpGetTransactions" => {
            crate::services::market_price_history::handle_market_transactions_rpc_fault(
                ctx, session, method, args,
            )
        }

        _ => market_orders_escrow::handle_orders_escrow_fault(
            ctx, session, service, method, args, _kwargs,
        ),
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle(ctx, session, service, method, args, kwargs)
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("marketProxy", "GetMarketGroups", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "GetMarketGroupTypes", RpcDispatchHandler::Sync(dispatch_rpc)), // rpc-lint: allow legacy marketProxy method migrated 1:1 from market_trading::handle
    rpc_entry("marketProxy", "GetTypesInMarketGroup", RpcDispatchHandler::Sync(dispatch_rpc)), // rpc-lint: allow legacy marketProxy method migrated 1:1 from market_trading::handle
    rpc_entry("marketProxy", "GetOrders", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "GetStationAsks", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "GetRegionBest", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "GetCharOrders", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "GetCharEscrow", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "PlaceBuyOrder", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "CharGetTransactions", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("marketProxy", "CorpGetTransactions", RpcDispatchHandler::Sync(dispatch_rpc)),
];

#[cfg(test)] #[path = "market_trading_tests.rs"]
mod market_trading_tests;
