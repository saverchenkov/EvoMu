//! `world_seeder` — Dual-Anchor Market Seeder & Universe Bootstrap Engine (`§3.9`, `M5`/`M8`).
//!
//! Seeds regional trade hubs (`Jita 4-4`, `Amarr VIII`, `Dodixie IX`, `Rens VI`) with:
//! - Tier 1: Authentic NPC infinite-duration orders (`skillbooks`, `blueprints`) at `basePrice`.
//! - Tier 2: Synthetic Living-World Order Books (`bids` at `-6%` and `asks` at `+6%` around
//!   Dual-Anchor Fair Value $P_{\text{fair}}(T) = \max(P_{\text{base}}(T), \text{BOM}(T) \cdot 1.15)$).

#![forbid(unsafe_code)]

use crate::formulas::compute_living_world_fair_price;
use eve_db::{InventoryFlag, IskCents, MarketOrderRecord, MintItemSpec, WorldRepository};
use eve_sde::{GroupId, SdeRegistry, TypeId};

pub const PLEX_TYPE_ID: TypeId = 44_992;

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

/// Rounds a positive price in ISK to the nearest EVE 4-significant-figure tick (`#657`).
/// Guarantees `is_valid_4_sig_fig_price` holds for the returned value for all positive finite inputs.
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

fn market_order_meta_note_id(order_id: i64) -> i64 {
    -(4_000_000_000_000_i64.saturating_add(order_id.abs()))
}

pub(crate) fn save_market_order_meta(
    snap: &mut eve_db::WorldStateSnapshot,
    order_id: i64,
    meta: MarketOrderMeta,
) {
    let nid = market_order_meta_note_id(order_id);
    if let Ok(js) = serde_json::to_string(&meta) {
        snap.owner_notes.insert(
            nid,
            eve_db::OwnerNoteRecord {
                note_id: nid,
                character_id: -4,
                item_id: order_id,
                label: format!("mkt_order:{order_id}"),
                note: js,
                timestamp_unix: meta.issue_unix,
            },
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
    let wallet_div = meta
        .account_key
        .map(|k| ((k.saturating_sub(999)).clamp(1, 7)) as i64);
    let issued_by = snap
        .market_order_meta
        .get(&order_id)
        .and_then(|m| m.issued_by)
        .or_else(|| {
            snap.market_orders.get(&order_id).and_then(|o| {
                if is_corp {
                    snap.corporations.get(&o.owner_id).map(|c| c.ceo_id)
                } else {
                    Some(o.owner_id)
                }
            })
        });
    snap.market_order_meta.insert(
        order_id,
        eve_db::MarketOrderMeta {
            issued_unix: meta.issue_unix,
            duration_days: meta.duration,
            range: esi_range,
            issued_by,
            wallet_division: wallet_div,
            is_corporation: is_corp,
            state: esi_state,
        },
    );
}

pub(crate) fn load_market_order_meta(
    snap: &eve_db::WorldStateSnapshot,
    o: &MarketOrderRecord,
    default_unix: u64,
) -> MarketOrderMeta {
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
        return MarketOrderMeta {
            range,
            duration: m.duration_days,
            issue_unix: m.issued_unix,
            order_state,
            account_key: m.wallet_division.map(|k| (k as u16) + 999),
            final_vol_remaining: None,
            closed_unix: None,
        };
    }
    MarketOrderMeta {
        range: if is_permanent_npc_sleeper_buy_order(o) {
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
            .contains_key(&market_order_meta_note_id(o.order_id));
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
    let candidate_ids: Vec<i64> = snap
        .market_orders
        .values()
        .filter(|o| {
            is_order_expired(snap, o, now_unix)
                && owner_filter
                    .is_none_or(|(cid, corp_opt)| o.owner_id == cid || corp_opt == Some(o.owner_id))
        })
        .map(|o| o.order_id)
        .collect();
    let mut expired = Vec::new();
    for oid in candidate_ids {
        let Some(order) = snap.market_orders.get(&oid).cloned() else {
            continue;
        };
        let mut meta = load_market_order_meta(snap, &order, now_unix);
        if !is_order_expired(snap, &order, now_unix) {
            continue;
        }
        if order.is_bid {
            if order.escrow.0 > 0 {
                if let Some(next_bal) = snap
                    .characters
                    .get(&order.owner_id)
                    .and_then(|c| c.balance.checked_add(order.escrow))
                {
                    if let Some(ch) = snap.characters.get_mut(&order.owner_id) {
                        ch.balance = next_bal;
                    }
                    snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
                        owner_id: order.owner_id,
                        entry_type: "MarketOrderExpireRefund",
                        amount: order.escrow,
                        balance_after: next_bal,
                        reason: format!("Refunded escrow for expired buy order {oid}"),
                        meta: eve_db::ledger::JournalMeta::new(
                            eve_db::ledger::ref_types::MARKET_ESCROW,
                            0,
                            order.owner_id,
                            now_unix,
                        )
                        .with_context(eve_db::ledger::JournalContext::MarketOrder, oid),
                    });
                } else if snap.characters.contains_key(&order.owner_id) {
                    // Preserve open order rather than dropping overflowing ISK refunds.
                    continue;
                } else if let Some(corp) = snap.corporations.get_mut(&order.owner_id) {
                    let div_id = meta
                        .account_key
                        .map(|ak| (ak.saturating_sub(999)).clamp(1, 7) as u8)
                        .unwrap_or(1);
                    let Some(next_bal) = corp.division_balance(div_id).checked_add(order.escrow)
                    else {
                        continue;
                    };
                    corp.set_division_balance(div_id, next_bal);
                    snap.append_journal(
                        order.owner_id,
                        "MarketOrderExpireRefund",
                        order.escrow,
                        next_bal,
                        format!("Refunded escrow for expired corporate buy order {oid}"),
                    );
                }
            }
        } else {
            let is_corp_owner = snap.corporations.contains_key(&order.owner_id);
            if !is_corp_owner && order.type_id == PLEX_TYPE_ID {
                if snap
                    .adjust_plex_vault(order.owner_id, order.vol_remaining as i64)
                    .is_none()
                {
                    // Preserve open order rather than closing it if vault overflow prevents returning PLEX.
                    continue;
                }
            } else {
                let target_flag = if is_corp_owner {
                    InventoryFlag::Deliveries
                } else {
                    InventoryFlag::Hangar
                };
                if snap
                    .mint_inventory_item_in_snap(MintItemSpec {
                        type_id: order.type_id,
                        owner_id: order.owner_id,
                        location_id: order.station_id,
                        flag: target_flag,
                        quantity: order.vol_remaining,
                        singleton: false,
                        is_blueprint_copy: false,
                        blueprint_runs_remaining: None,
                        merge_existing_stack: true,
                    })
                    .is_err()
                {
                    // Preserve open order rather than dropping items if mint fails (e.g. invalid location).
                    continue;
                }
            }
        }
        if let Some(o_mut) = snap.market_orders.get_mut(&oid) {
            o_mut.vol_remaining = 0;
            o_mut.escrow = IskCents(0);
        }
        meta.order_state = Some(4); // 4 = Expired
        meta.final_vol_remaining = Some(order.vol_remaining);
        meta.closed_unix = Some(now_unix);
        save_market_order_meta(snap, oid, meta);
        expired.push((oid, order.owner_id, order.is_bid, order.type_id, order.station_id));
    }
    expired
}

pub const TRADE_HUB_STATIONS: &[(i64, u32, f64)] = &[
    (60_003_760, 10_000_002, 1.00), // Jita 4-4 (The Forge)
    (60_008_494, 10_000_043, 1.03), // Amarr VIII (Domain)
    (60_011_866, 10_000_032, 1.05), // Dodixie IX (Sinq Laison)
    (60_004_588, 10_000_030, 1.06), // Rens VI (Heimatar)
];

const MARKET_SEEDER_VERSION_KEY: &str = "market_seeder_version";
const MARKET_SEEDER_VERSION_V2: &str = "v2_full_catalog";
const DEFAULT_FALLBACK_BASE_PRICE_ISK: f64 = 100.0;

/// Gameplay SDE categories eligible for NPC/Dual-Anchor market seeding (matching EveMu's
/// `seed_station_market.sql` categories `4..46` plus V24.01 `2` Cargo/Gas, `65` Structure,
/// `66` Structure Module, `87` Fighter, and `2143` Colony Resources; excludes `5` PLEX/NES
/// Accessories and pure cosmetic categories `30` Apparel, `63` Special Edition, `91` SKINs,
/// `2100` Expert Systems, `2118` Personalization).
pub const SEEDED_GAMEPLAY_CATEGORIES: &[u32] = &[
    2, 4, 6, 7, 8, 9, 16, 17, 18, 20, 22, 23, 24, 25, 32, 34, 35, 39, 40, 41, 42, 43, 46, 65, 66,
    87, 2143,
];

pub const CONCORD_CORP_ID: i64 = 1_000_125;
pub const DED_CORP_ID: i64 = 1_000_137;

/// Returns `true` when `station` is a selected NPC station owned by CONCORD or DED that hosts
/// permanent Sleeper blue loot buy orders (`feat:market.npc-buy-orders-sleeper-loot`).
#[inline]
pub fn is_sleeper_buy_station(station: &eve_sde::StationInfo) -> bool {
    matches!(station.owner_corporation_id, CONCORD_CORP_ID | DED_CORP_ID)
}

#[inline]
fn is_seeded_gameplay_category(category_id: u32) -> bool {
    SEEDED_GAMEPLAY_CATEGORIES.contains(&category_id)
}

/// Precomputes the Bill-of-Materials (BOM) unit cost map for all blueprints in `sde` in $O(|B|)$.
/// Runs two passes so Tech II / advanced blueprints whose inputs are manufactured components
/// with `base_price == 0.0` inherit their component BOM costs from pass 1.
pub fn build_bom_cost_map(sde: &SdeRegistry) -> std::collections::HashMap<TypeId, f64> {
    let mut bom_map = std::collections::HashMap::with_capacity(sde.blueprints.len());
    for _pass in 0..2 {
        for bp in sde.blueprints.values() {
            let total_mat_cost: f64 = bp
                .materials
                .iter()
                .map(|mat| {
                    let sde_price = sde
                        .types
                        .get(&mat.type_id)
                        .map(|t| t.base_price)
                        .unwrap_or(0.0);
                    let mat_price = if sde_price > 0.0 {
                        sde_price
                    } else {
                        bom_map.get(&mat.type_id).copied().unwrap_or(5.0)
                    };
                    (mat.quantity as f64) * mat_price
                })
                .sum();
            let unit_cost = total_mat_cost / (bp.product_quantity.max(1) as f64);
            if unit_cost > 0.0 {
                bom_map.insert(bp.product_type_id, unit_cost);
            }
        }
    }
    bom_map
}

/// Computes the Bill-of-Materials (BOM) mineral value for `product_type_id` if a blueprint exists in `sde`.
pub fn compute_bom_cost(product_type_id: TypeId, sde: &SdeRegistry) -> f64 {
    for bp in sde.blueprints.values() {
        if bp.product_type_id == product_type_id {
            let total_mat_cost: f64 = bp
                .materials
                .iter()
                .map(|mat| {
                    let mat_price = sde
                        .types
                        .get(&mat.type_id)
                        .map(|t| if t.base_price > 0.0 { t.base_price } else { 5.0 })
                        .unwrap_or(5.0);
                    (mat.quantity as f64) * mat_price
                })
                .sum();
            return total_mat_cost / (bp.product_quantity.max(1) as f64);
        }
    }
    0.0
}

/// Returns all published, market-grouped gameplay types in `sde` (matching EveMu's
/// `seed_station_market.sql` + V24.01 Upwell/Fighter categories: ships, modules, rigs, ammo/charges,
/// blueprints, skillbooks, drones, fighters, implants, boosters, materials, ores, planetary items,
/// structures, subsystems, deployables, starbases, relics, decryptors).
pub fn select_full_market_types(sde: &SdeRegistry) -> Vec<TypeId> {
    let mut type_ids: Vec<TypeId> = sde
        .types
        .values()
        .filter(|t| {
            (t.published && is_seeded_gameplay_category(t.category_id))
                || matches!(t.category_id, 9 | 16)
                || matches!(t.group_id, 1978 | 4050 | 4176 | 4743)
                || matches!(
                    t.type_id,
                    2899 | 3302 | 22_175 | 22_177 | 30_832 | 44_992 | 56_311
                )
        })
        .map(|t| t.type_id)
        .collect();
    type_ids.sort_unstable();
    type_ids.dedup();
    type_ids
}

/// Derives the representative per-group baseline market catalog dynamically from [`SdeRegistry`].
pub fn select_seeded_market_types(sde: &SdeRegistry) -> Vec<TypeId> {
    let mut by_group: std::collections::BTreeMap<GroupId, Vec<TypeId>> =
        std::collections::BTreeMap::new();
    for t in sde.types.values() {
        if !t.published
            || t.base_price <= 0.0
            || t.market_group_id.is_none()
            || !is_seeded_gameplay_category(t.category_id)
        {
            continue;
        }
        let tech_level = t.default_attributes.get(&422).copied().unwrap_or(1.0);
        let meta_group = t.default_attributes.get(&1692).copied().unwrap_or(1.0);
        if tech_level > 1.0 || meta_group > 1.0 {
            continue;
        }
        if t.category_id == 9 {
            if let Some(bp) = sde.blueprints.get(&t.type_id) {
                let prod_tl = sde
                    .types
                    .get(&bp.product_type_id)
                    .and_then(|pt| pt.default_attributes.get(&422).copied())
                    .unwrap_or(1.0);
                if prod_tl >= 2.0 {
                    continue;
                }
            }
        }
        by_group.entry(t.group_id).or_default().push(t.type_id);
    }

    let mut type_ids = Vec::new();
    for (group_id, mut tids) in by_group {
        tids.sort_unstable();
        let cap = if group_id == 18 || group_id == 1027 {
            tids.len()
        } else {
            1
        };
        type_ids.extend(tids.into_iter().take(cap));
    }
    type_ids.sort_unstable();
    type_ids.dedup();
    type_ids
}

/// Seeds Dual-Anchor market orders across all major trade hubs into `db` idempotently once
/// per world (`snap.markets_seeded`).
///
/// On persistent world databases (`!db.is_ephemeral_in_memory()`), Jita 4-4 (`60_003_760`) is
/// seeded with the full gameplay market catalog ([`select_full_market_types`]) and existing world
/// databases created prior to `v2_full_catalog` are automatically topped up on server init.
pub fn seed_dual_anchor_markets(db: &WorldRepository, sde: &SdeRegistry) -> usize {
    let is_persistent = !db.is_ephemeral_in_memory();
    let already_seeded = db.with_snapshot(|snap| {
        if !snap.markets_seeded {
            false
        } else if is_persistent {
            snap.kv(eve_db::Ns::MarketSeederVersion)
                .get::<String>(0, "")
                .or_else(|| {
                    snap.service_state_blobs
                        .get(MARKET_SEEDER_VERSION_KEY)
                        .cloned()
                })
                .as_deref()
                == Some(MARKET_SEEDER_VERSION_V2)
        } else {
            true
        }
    });
    if already_seeded {
        if db.with_snapshot(|snap| needs_sleeper_blue_loot_seed(snap, sde)) {
            return db.with_mut_snapshot(|snap| seed_sleeper_blue_loot_buy_orders_in_snap(snap, sde, None));
        }
        return 0;
    }
    seed_market_catalog_internal(db, sde, is_persistent)
}

/// Explicitly seeds the full gameplay market catalog ([`select_full_market_types`]) into `db`
/// regardless of whether `db` is backed by an ephemeral in-memory test store or persistent SQLite.
pub fn seed_full_market_catalog(db: &WorldRepository, sde: &SdeRegistry) -> usize {
    seed_market_catalog_internal(db, sde, true)
}

type MarketCatalogPrecomp = (
    Vec<TypeId>,
    std::collections::HashSet<TypeId>,
    Vec<TypeId>,
    std::collections::HashMap<TypeId, f64>,
);

struct BaselineMarketCatalogCache(MarketCatalogPrecomp);
struct FullMarketCatalogCache(MarketCatalogPrecomp);

fn build_market_catalog_precomp(sde: &SdeRegistry, full_jita_catalog: bool) -> MarketCatalogPrecomp {
    let baseline_type_ids = select_seeded_market_types(sde);
    let baseline_set: std::collections::HashSet<TypeId> =
        baseline_type_ids.iter().copied().collect();
    let full_type_ids = if full_jita_catalog {
        select_full_market_types(sde)
    } else {
        Vec::new()
    };
    let bom_map = build_bom_cost_map(sde);
    (baseline_type_ids, baseline_set, full_type_ids, bom_map)
}

fn seed_market_catalog_internal(
    db: &WorldRepository,
    sde: &SdeRegistry,
    full_jita_catalog: bool,
) -> usize {
    let baseline_holder;
    let full_holder;
    let (baseline_type_ids, baseline_set, full_type_ids, bom_map) = if full_jita_catalog {
        full_holder = sde
            .get_or_init_derived::<FullMarketCatalogCache>(|| {
                FullMarketCatalogCache(build_market_catalog_precomp(sde, true))
            });
        &full_holder.0
    } else {
        baseline_holder = sde
            .get_or_init_derived::<BaselineMarketCatalogCache>(|| {
                BaselineMarketCatalogCache(build_market_catalog_precomp(sde, false))
            });
        &baseline_holder.0
    };

    db.try_with_mut_snapshot::<_, usize, String>(|snap| {
        snap.markets_seeded = true;
        if full_jita_catalog {
            snap.service_state_blobs.remove(MARKET_SEEDER_VERSION_KEY);
            let _ = snap
                .kv_mut(eve_db::Ns::MarketSeederVersion)
                .set(0, "", &MARKET_SEEDER_VERSION_V2);
        }
        let mut inserted = 0usize;
        let mut existing: std::collections::HashSet<(i64, i64, TypeId, bool)> = snap
            .market_orders
            .values()
            .map(|o| (o.owner_id, o.station_id, o.type_id, o.is_bid))
            .collect();
        for &(station_id, region_id, hub_mult) in TRADE_HUB_STATIONS {
            let station_types: &[TypeId] = if full_jita_catalog && station_id == 60_003_760 {
                full_type_ids.as_slice()
            } else {
                baseline_type_ids.as_slice()
            };
            for &type_id in station_types {
                if SLEEPER_BLUE_LOOT_ORDERS
                    .iter()
                    .any(|&(loot_tid, _)| loot_tid == type_id)
                {
                    continue;
                }
                let Some(inv_type) = sde.types.get(&type_id) else {
                    continue;
                };
                let bom = bom_map.get(&type_id).copied().unwrap_or(0.0);
                let effective_base_price = if inv_type.base_price > 0.0 {
                    inv_type.base_price
                } else if bom > 0.0 {
                    bom
                } else if type_id == 44_992 {
                    5_000_000.0
                } else {
                    DEFAULT_FALLBACK_BASE_PRICE_ISK
                };
                let fair_isk =
                    compute_living_world_fair_price(effective_base_price, bom, hub_mult);

                // Tier 1: Skillbooks (category 16) and Blueprints (category 9) get NPC sell orders at basePrice
                let is_npc_seeded = inv_type.category_id == 16 || inv_type.category_id == 9;
                let ask_isk = round_to_4_sig_figs(
                    if is_npc_seeded {
                        effective_base_price.max(0.01)
                    } else {
                        (fair_isk * 1.06).max(1.0)
                    },
                );
                let bid_isk = round_to_4_sig_figs(
                    (fair_isk * 0.94).max(0.5),
                );
                let vol = if full_jita_catalog { 1_000_000 } else { 1_000 };

                if existing.insert((1_000_035, station_id, type_id, false)) {
                    let ask_id = snap.alloc_entity_id();
                    snap.market_orders.insert(
                        ask_id,
                        MarketOrderRecord {
                            order_id: ask_id,
                            owner_id: 1_000_035,
                            station_id,
                            region_id,
                            type_id,
                            is_bid: false,
                            price: IskCents::from_f64_isk(ask_isk),
                            vol_entered: vol,
                            vol_remaining: vol,
                            min_volume: 1,
                            is_npc: is_npc_seeded,
                            escrow: IskCents(0),
                        },
                    );
                    inserted += 1;
                }

                let should_seed_bid = !is_npc_seeded
                    && (baseline_set.contains(&type_id)
                        || inv_type.meta_group_id == Some(2)
                        || type_id == 44_992);
                if should_seed_bid && existing.insert((1_000_125, station_id, type_id, true)) {
                    let bid_id = snap.alloc_entity_id();
                    let bid_vol = vol / 2;
                    let escrow = IskCents::from_f64_isk(bid_isk * f64::from(bid_vol));
                    snap.market_orders.insert(
                        bid_id,
                        MarketOrderRecord {
                            order_id: bid_id,
                            owner_id: 1_000_125,
                            station_id,
                            region_id,
                            type_id,
                            is_bid: true,
                            price: IskCents::from_f64_isk(bid_isk),
                            vol_entered: bid_vol,
                            vol_remaining: bid_vol,
                            min_volume: 1,
                            is_npc: false,
                            escrow,
                        },
                    );
                    inserted += 1;
                }
            }
        }
        inserted += seed_npc_skillbooks_and_faction_items(snap, sde, bom_map, &mut existing);
        inserted += seed_sleeper_blue_loot_buy_orders_in_snap(snap, sde, Some(&mut existing));
        Ok(inserted)
    })
    .unwrap_or(0)
}

/// Returns `true` when any selected CONCORD/DED NPC station lacks an active permanent Sleeper buy order.
pub(crate) fn needs_sleeper_blue_loot_seed(
    snap: &eve_db::WorldStateSnapshot,
    sde: &SdeRegistry,
) -> bool {
    let active: std::collections::HashSet<(i64, TypeId)> = snap
        .market_orders
        .values()
        .filter(|o| is_permanent_npc_sleeper_buy_order(o) && o.vol_remaining > 0)
        .map(|o| (o.station_id, o.type_id))
        .collect();
    sde.stations
        .values()
        .filter(|st| is_sleeper_buy_station(st))
        .any(|st| {
            SLEEPER_BLUE_LOOT_ORDERS
                .iter()
                .any(|&(tid, _)| !active.contains(&(st.station_id, tid)))
        })
}

/// Seeds permanent NPC buy orders for Sleeper components (`30_744..=30_747`) at selected
/// CONCORD (`1_000_125`) and DED (`1_000_137`) NPC stations (`feat:market.npc-buy-orders-sleeper-loot`).
pub(crate) fn seed_sleeper_blue_loot_buy_orders_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sde: &SdeRegistry,
    mut existing: Option<&mut std::collections::HashSet<(i64, i64, TypeId, bool)>>,
) -> usize {
    let mut stations: Vec<&eve_sde::StationInfo> = sde
        .stations
        .values()
        .filter(|st| is_sleeper_buy_station(st))
        .collect();
    stations.sort_by_key(|st| st.station_id);
    let mut active: std::collections::HashSet<(i64, TypeId)> = snap
        .market_orders
        .values()
        .filter(|o| is_permanent_npc_sleeper_buy_order(o) && o.vol_remaining > 0)
        .map(|o| (o.station_id, o.type_id))
        .collect();
    let mut inserted = 0usize;
    for st in stations {
        for &(loot_tid, price_isk) in SLEEPER_BLUE_LOOT_ORDERS {
            if !active.insert((st.station_id, loot_tid)) {
                continue;
            }
            if let Some(ex) = existing.as_deref_mut() {
                ex.insert((st.owner_corporation_id, st.station_id, loot_tid, true));
            }
            let new_oid = snap.alloc_entity_id();
            snap.market_orders.insert(
                new_oid,
                MarketOrderRecord {
                    order_id: new_oid,
                    owner_id: st.owner_corporation_id,
                    station_id: st.station_id,
                    region_id: st.region_id,
                    type_id: loot_tid,
                    is_bid: true,
                    price: IskCents::from_isk(price_isk),
                    vol_entered: 1_000_000,
                    vol_remaining: 1_000_000,
                    min_volume: 1,
                    is_npc: true,
                    escrow: IskCents(0),
                },
            );
            inserted += 1;
        }
    }
    inserted
}

/// Tier 1b: every published, market-listed skillbook (SDE categoryID 16) is sold by the hub station's
/// owner corporation at basePrice; faction items (SDE metaGroupID 4 with a factionID) are sold at hub
/// stations whose owner faction matches the item's faction.
///
/// DERIVED: the SDE has no NPC market-seeding table, so which NPC corp sells which faction item, its
/// price (SDE basePrice) and its finite 100-unit stock are a seeding rule, not imported data.
/// Skillbooks are infinite NPC stock (the matcher replenishes them); faction stock depletes per fill.
fn seed_npc_skillbooks_and_faction_items(
    snap: &mut eve_db::WorldStateSnapshot,
    sde: &SdeRegistry,
    bom_map: &std::collections::HashMap<TypeId, f64>,
    existing: &mut std::collections::HashSet<(i64, i64, TypeId, bool)>,
) -> usize {
    let mut inserted = 0;
    let mut types: Vec<&eve_sde::InvType> = sde
        .types
        .values()
        .filter(|t| t.published && t.market_group_id.is_some())
        .filter(|t| t.category_id == 16 || (t.meta_group_id == Some(4) && t.faction_id.is_some()))
        .collect();
    types.sort_by_key(|t| t.type_id);
    let mut asks: std::collections::HashSet<(i64, TypeId)> =
        existing.iter().filter(|e| !e.3).map(|e| (e.1, e.2)).collect();
    for &(station_id, region_id, _) in TRADE_HUB_STATIONS {
        let Some(station) = sde.stations.get(&station_id) else {
            continue;
        };
        let owner = station.owner_corporation_id;
        for t in &types {
            let is_faction_item = t.category_id != 16;
            if is_faction_item && station.owner_faction_id != t.faction_id.map(i64::from) {
                continue;
            }
            if !asks.insert((station_id, t.type_id)) {
                continue;
            }
            existing.insert((owner, station_id, t.type_id, false));
            let vol = if is_faction_item { 100 } else { 1_000 };
            let price_isk = round_to_4_sig_figs(
                if t.base_price > 0.0 {
                    t.base_price
                } else {
                    bom_map
                        .get(&t.type_id)
                        .copied()
                        .filter(|&b| b > 0.0)
                        .unwrap_or(DEFAULT_FALLBACK_BASE_PRICE_ISK)
                },
            );
            let id = snap.alloc_entity_id();
            snap.market_orders.insert(
                id,
                MarketOrderRecord {
                    order_id: id,
                    owner_id: owner,
                    station_id,
                    region_id,
                    type_id: t.type_id,
                    is_bid: false,
                    price: IskCents::from_f64_isk(price_isk),
                    vol_entered: vol,
                    vol_remaining: vol,
                    min_volume: 1,
                    is_npc: true,
                    escrow: IskCents(0),
                },
            );
            inserted += 1;
        }
    }
    inserted
}

#[cfg(test)]
#[path = "world_seeder_tests.rs"]
mod world_seeder_tests;

#[cfg(test)]
#[path = "world_seeder_extra_tests.rs"]
mod world_seeder_extra_tests;

#[cfg(test)]
#[path = "world_seeder_edges2_tests.rs"]
mod world_seeder_edges2_tests;

