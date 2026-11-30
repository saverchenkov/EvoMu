//! `quasar_cosmetics_market` — state-backed V24.01 Quasar handlers for the Paragon Hub
//! Cosmetic Market (ship SKIN listings, SKINR design component listings, fee/tax quotes,
//! and asynchronous transaction notices).
//!
//! Wire layouts follow the V24.01 client descriptors:
//! - `eve_public.cosmetic.market.api` (`GetBrokerFeesRequest`, `GetTaxRateRequest`,
//!   `GetBuyerFeeRequest`, `GetBuyerFeesDefinitionRequest`);
//! - `eve_public.cosmetic.market.component.listing.api` (`GetAllRequest`,
//!   `InitiatePurchaseListingRequest`);
//! - `eve_public.cosmetic.market.skin.listing.api` (`GetAllRequest`, `GetAllOwnedRequest`,
//!   `GetRequest`, `InitiateCreateListingRequest`, `CancelListingRequest`,
//!   `InitiatePurchaseListingRequest`);
//! - `eve_public.cosmetic.market.skin.listing.api.admin` (`SetExpirationRequest`);
//! - `eve_public.cosmetic.market.transaction.api` (`TransactionSucceededNotice`,
//!   `TransactionFailedNotice`).

#![forbid(unsafe_code)]

use super::quasar_cosmetics_market_types::{
    GROUP_SHIP_SKIN_DESIGN_ELEMENT, LISTING_DURATIONS_SECS,
};
pub use super::quasar_cosmetics_market_types::{
    ComponentListingRecord, CosmeticTransactionDetails, CosmeticTransactionRecord,
    CosmeticsMarketData, ListingTargetRecord, SkinListingRecord, BUYER_FEES_VERSION,
    MAX_LISTING_PRICE_UNITS, MAX_LISTING_QUANTITY, PARAGON_CORP_ID,
};
use super::quasar_cosmetics_skinr::{SkinrCosmeticsState, ThirdPartySkinLicense};
use crate::quasar_gateway::{
    queue_notice, require_admin_role, NoticeScope, PublicGatewayRouter, STATUS_BAD_REQUEST,
    STATUS_FORBIDDEN, STATUS_INTERNAL_ERROR, STATUS_NOT_FOUND, STATUS_PRECONDITION_FAILED,
    STATUS_UNAUTHORIZED,
};
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, WorldRepository};
use eve_proto::pb::{self, ProtoBuilder};
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, DynamicValue, GoogleAny, GoogleDuration,
    GoogleTimestamp,
};
use eve_sde::SdeRegistry;
use std::sync::{Arc, RwLock};

pub(crate) const BLOB_KEY: &str = "quasar_cosmetics_market";

type HandlerResult = Result<GoogleAny, (u32, String)>;

pub struct CosmeticsMarketState {
    db: Arc<WorldRepository>,
    pub data: Arc<RwLock<CosmeticsMarketData>>,
    pub skinr: Arc<SkinrCosmeticsState>,
    last_purge_gens: Arc<std::sync::Mutex<Vec<(std::sync::Weak<CosmeticsMarketRepoRuntime>, u64)>>>,
}

const MARKET_COSMETICS_SLOT_KEY: &str = "quasar_cosmetics_market_runtime";

#[derive(Default)]
struct CosmeticsMarketRepoRuntime {
    live_states: std::sync::Mutex<Vec<std::sync::Weak<CosmeticsMarketState>>>,
    purge_gen: std::sync::atomic::AtomicU64,
}

fn market_runtime(db: &WorldRepository) -> Arc<CosmeticsMarketRepoRuntime> {
    db.get_or_init_transient_runtime_slot(
        MARKET_COSMETICS_SLOT_KEY,
        CosmeticsMarketRepoRuntime::default,
    )
}

fn register_live_market_state_for_db(db: &WorldRepository, state: &Arc<CosmeticsMarketState>) {
    let weak = Arc::downgrade(state);
    let runtime = market_runtime(db);
    let mut entry = runtime
        .live_states
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    entry.retain(|w| w.strong_count() > 0);
    if !entry.iter().any(|w| std::sync::Weak::ptr_eq(w, &weak)) {
        entry.push(weak);
    }
}

fn register_live_market_state(state: &Arc<CosmeticsMarketState>) {
    register_live_market_state_for_db(&state.db, state);
}

pub(crate) fn purge_revoked_skin_listings(db: &WorldRepository, seller_id: u32, skin_hex: &str) {
    db.with_mut_snapshot(|s| {
        if let Some(mut mkt) = s
            .quasar_state_blobs
            .get(BLOB_KEY)
            .and_then(|j| serde_json::from_str::<CosmeticsMarketData>(j).ok())
        {
            let before = mkt.skin_listings.len();
            mkt.skin_listings
                .retain(|_, l| !(l.seller_id == seller_id && l.skin_hex == skin_hex));
            if mkt.skin_listings.len() != before {
                if let Ok(json) = serde_json::to_string(&mkt) {
                    s.quasar_state_blobs.insert(BLOB_KEY.into(), json);
                }
            }
        }
    });
    let runtime = market_runtime(db);
    runtime
        .purge_gen
        .fetch_add(1, std::sync::atomic::Ordering::Release);
    let live_states: Vec<Arc<CosmeticsMarketState>> = {
        let mut list = runtime
            .live_states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(|w| w.upgrade()).collect()
    };
    for st in live_states {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        data.skin_listings
            .retain(|_, l| !(l.seller_id == seller_id && l.skin_hex == skin_hex));
    }
}

impl CosmeticsMarketState {
    pub fn load(db: Arc<WorldRepository>, sde: Arc<SdeRegistry>, skinr: Arc<SkinrCosmeticsState>) -> Arc<Self> {
        Self::load_with_sink(db, sde, skinr)
    }

    pub fn with_db(&self, db: Arc<WorldRepository>) -> Self {
        Self {
            db: Arc::clone(&db),
            data: Arc::clone(&self.data),
            skinr: Arc::new(self.skinr.with_db(db)),
            last_purge_gens: Arc::clone(&self.last_purge_gens),
        }
    }

    fn record_purge_gen(&self, rt: &Arc<CosmeticsMarketRepoRuntime>, gen: u64) {
        let mut gens = self.last_purge_gens.lock().unwrap_or_else(|e| e.into_inner());
        gens.retain(|(w, _)| w.strong_count() > 0);
        if let Some((_, existing)) = gens
            .iter_mut()
            .find(|(w, _)| w.upgrade().is_some_and(|r| Arc::ptr_eq(&r, rt)))
        {
            *existing = gen;
        } else {
            gens.push((Arc::downgrade(rt), gen));
        }
    }

    fn recorded_purge_gen(&self, rt: &Arc<CosmeticsMarketRepoRuntime>) -> u64 {
        let mut gens = self.last_purge_gens.lock().unwrap_or_else(|e| e.into_inner());
        gens.retain(|(w, _)| w.strong_count() > 0);
        gens.iter()
            .find_map(|(w, g)| w.upgrade().filter(|r| Arc::ptr_eq(r, rt)).map(|_| *g))
            .unwrap_or(0)
    }

    pub fn load_with_sink(
        db: Arc<WorldRepository>,
        _sde: Arc<SdeRegistry>,
        skinr: Arc<SkinrCosmeticsState>,
    ) -> Arc<Self> {
        let rt = market_runtime(&db);
        let cur_gen = rt.purge_gen.load(std::sync::atomic::Ordering::Acquire);
        let data: CosmeticsMarketData = db.with_snapshot(|s| {
            s.quasar_state_blobs.get(BLOB_KEY).and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default()
        });
        let state = Arc::new(Self {
            db,
            data: Arc::new(RwLock::new(data)),
            skinr,
            last_purge_gens: Arc::new(std::sync::Mutex::new(vec![(
                Arc::downgrade(&rt),
                cur_gen,
            )])),
        });
        register_live_market_state(&state);
        state
    }

    fn sync_purged_listings_if_needed(&self) {
        let rt = market_runtime(&self.db);
        let cur_gen = rt.purge_gen.load(std::sync::atomic::Ordering::Acquire);
        let recorded = self.recorded_purge_gen(&rt);
        if recorded == cur_gen {
            return;
        }
        let saved: Option<CosmeticsMarketData> = self.db.with_snapshot(|s| {
            s.quasar_state_blobs
                .get(BLOB_KEY)
                .and_then(|j| serde_json::from_str(j).ok())
        });
        self.data
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .skin_listings = saved.map(|d| d.skin_listings).unwrap_or_default();
        self.record_purge_gen(&rt, cur_gen);
    }

    fn save(&self) {
        if self.db.is_write_locked_by_current_thread() {
            return;
        }
        self.sync_purged_listings_if_needed();
        let json = serde_json::to_string(&*self.data.read().unwrap_or_else(|e| e.into_inner()));
        if let Ok(json) = json {
            self.db.with_mut_snapshot(|s| {
                s.quasar_state_blobs.insert(BLOB_KEY.into(), json);
            });
        }
    }

    pub fn rehydrate_from_db(&self) {
        let rt = market_runtime(&self.db);
        let cur_gen = rt.purge_gen.load(std::sync::atomic::Ordering::Acquire);
        let data: CosmeticsMarketData = self.db.with_snapshot(|s| {
            s.quasar_state_blobs
                .get(BLOB_KEY)
                .and_then(|j| serde_json::from_str(j).ok())
                .unwrap_or_default()
        });
        *self.data.write().unwrap_or_else(|e| e.into_inner()) = data;
        self.record_purge_gen(&rt, cur_gen);
    }

    fn sync_from_blob(&self) {
        let persisted: Option<CosmeticsMarketData> = self.db.with_snapshot(|s| {
            s.quasar_state_blobs
                .get(BLOB_KEY)
                .and_then(|j| serde_json::from_str(j).ok())
        });
        if let Some(p) = persisted {
            let mut data = self.data.write().unwrap_or_else(|e| e.into_inner());
            if data.component_listings.is_empty() && !p.component_listings.is_empty() {
                data.component_listings = p.component_listings;
            }
            if data.skin_listings.is_empty() && !p.skin_listings.is_empty() {
                data.skin_listings = p.skin_listings;
            }
            if data.transactions.is_empty() && !p.transactions.is_empty() {
                data.transactions = p.transactions;
            }
            if data.next_seq < p.next_seq {
                data.next_seq = p.next_seq;
            }
        }
    }

    pub fn skin_tier_for_hex(&self, skin_hex: &str) -> Option<u32> {
        let data = self.skinr.data.read().unwrap_or_else(|e| e.into_inner());
        if let Some(skin) = data.skins.get(skin_hex) {
            if skin.tier_level > 0 {
                return Some(skin.tier_level);
            }
        }
        drop(data);
        self.db.with_snapshot(|s| {
            s.quasar_state_blobs
                .get(super::quasar_cosmetics_skinr::SKINR_BLOB_KEY)
                .and_then(|j| {
                    serde_json::from_str::<super::quasar_cosmetics_skinr::SkinrCosmeticsData>(j)
                        .ok()
                })
                .and_then(|d| d.skins.get(skin_hex).map(|sk| sk.tier_level))
                .filter(|&t| t > 0)
        })
    }
}

pub fn seed_component_listings_if_empty(data: &mut CosmeticsMarketData, sde: &SdeRegistry) -> bool {
    if !data.component_listings.is_empty() {
        return false;
    }
    let mut design_types: Vec<u32> = sde
        .types
        .values()
        .filter(|t| t.group_id == GROUP_SHIP_SKIN_DESIGN_ELEMENT && t.published)
        .map(|t| t.type_id)
        .collect();
    design_types.sort_unstable();
    if design_types.len() > 4 {
        let mut rarity_by_type = std::collections::HashMap::new();
        if let Ok(raw) = sde.load_cfsd_nested("res:/staticdata/ship_skin_design_components.fsdbinary") {
            for v in raw.values() {
                let rar = v.get("rarity").and_then(|r| r.as_u64()).unwrap_or(1).clamp(1, 5);
                if let Some(arr) = v.get("associated_type_ids").and_then(|a| a.as_array()) {
                    for entry in arr {
                        if let Some(tid) = entry.get("type_id").and_then(|t| t.as_u64()) {
                            rarity_by_type.insert(tid as u32, rar);
                        }
                    }
                }
            }
        }
        let mut seq = 0u64;
        for (idx, type_id) in design_types.into_iter().enumerate() {
            let tier = rarity_by_type.get(&type_id).copied().unwrap_or(((idx % 5) + 1) as u64);
            // DERIVED: Fallback rarity-scaled pricing (tier * 250,000 ISK or tier * 500 PLEX) for SDE components without explicit listing templates.
            let unit_isk = tier * 250_000;
            let unit_plex = tier * 500;
            let variants = [
                (Some(unit_isk), None, 1u64, 0u32),
                (Some(unit_isk * 4), None, 5u64, 20u32),
                (None, Some(unit_plex), 1u64, 0u32),
            ];
            for (price_isk, price_plex_cents, bundle_size, discount_percent) in variants {
                seq += 1;
                let mut uuid = [0u8; 16];
                uuid[0..8].copy_from_slice(b"COMPLIST");
                uuid[8..16].copy_from_slice(&seq.to_be_bytes());
                data.component_listings.insert(
                    hex(&uuid),
                    ComponentListingRecord {
                        uuid,
                        sale_end_unix: 4_102_444_800,
                        price_isk,
                        price_plex_cents,
                        component_item_type_id: type_id,
                        bundle_size,
                        discount_percent,
                    },
                );
            }
        }
        data.next_seq = data.next_seq.max(seq + 10);
        return true;
    }
    if design_types.len() < 4 {
        let mut fallback: Vec<u32> = sde.skin_licenses.keys().copied().collect();
        fallback.sort_unstable();
        design_types.extend(fallback.into_iter().take(4));
    }
    // Real `evomu_sde.sqlite` seeds 1,100+ group-4726 components above; this placeholder loop is
    // strictly for stripped unit-test `SdeRegistry` fixtures lacking SKINR groups.
    #[cfg(test)]
    while design_types.len() < 4 {
        design_types.push(82_340 + design_types.len() as u32);
    }
    if design_types.len() < 4 {
        return false;
    }
    let templates = [
        (design_types[0], Some(250_000u64), None, 1u64, 0u32),
        (design_types[1], Some(1_000_000u64), None, 5u64, 20u32),
        (design_types[2], None, Some(1_000u64), 1u64, 0u32),
        (design_types[3], None, Some(4_000u64), 5u64, 20u32),
    ];
    for (idx, (type_id, price_isk, price_plex_cents, bundle_size, discount_percent)) in templates.into_iter().enumerate() {
        let seq = (idx as u64) + 1;
        let mut uuid = [0u8; 16];
        uuid[0..8].copy_from_slice(b"COMPLIST");
        uuid[8..16].copy_from_slice(&seq.to_be_bytes());
        data.component_listings.insert(
            hex(&uuid),
            ComponentListingRecord {
                uuid,
                sale_end_unix: 4_102_444_800,
                price_isk,
                price_plex_cents,
                component_item_type_id: type_id,
                bundle_size,
                discount_percent,
            },
        );
    }
    if data.next_seq < 10 {
        data.next_seq = 10;
    }
    true
}

fn hex(u: &[u8]) -> String { u.iter().map(|b| format!("{b:02x}")).collect() }

fn pb_ts(secs: u64) -> GoogleTimestamp {
    GoogleTimestamp { seconds: i64::try_from(secs).unwrap_or(i64::MAX), nanos: 0 }
}

fn pb_dur(secs: u64) -> GoogleDuration {
    GoogleDuration { seconds: i64::try_from(secs).unwrap_or(i64::MAX), nanos: 0 }
}

fn build_broker_fee(secs: u64, fee_isk: u64) -> ProtoBuilder {
    pb::message("eve_public.cosmetic.market.BrokerFee")
        .set("duration", pb_dur(secs))
        .set("fee.units", i64::try_from(fee_isk).unwrap_or(i64::MAX))
        .set("fee.nanos", 0i32)
}

fn build_buyer_fee(lp_amount: u64) -> ProtoBuilder {
    pb::message("eve_public.cosmetic.market.BuyerFee")
        .set("loyalty_points.amount", lp_amount)
        .set("loyalty_points.associated_corporation.sequential", PARAGON_CORP_ID as u32)
}

fn as_u64(v: &DynamicValue) -> Option<u64> {
    match v {
        DynamicValue::Uint64(u) => Some(*u),
        DynamicValue::Uint32(u) => Some(*u as u64),
        DynamicValue::Int64(i) | DynamicValue::Sint64(i) => u64::try_from(*i).ok(),
        DynamicValue::Int32(i) | DynamicValue::Sint32(i) => u64::try_from(*i).ok(),
        _ => None,
    }
}

fn checked_isk_cents(isk_units: u64) -> Option<IskCents> {
    if isk_units > MAX_LISTING_PRICE_UNITS {
        return None;
    }
    let cents_u64 = isk_units.checked_mul(100)?;
    let cents_i64 = i64::try_from(cents_u64).ok()?;
    Some(IskCents(cents_i64))
}


fn as_bool(v: &DynamicValue) -> Option<bool> {
    match v {
        DynamicValue::Bool(b) => Some(*b),
        DynamicValue::Uint64(u) => Some(*u != 0),
        DynamicValue::Uint32(u) => Some(*u != 0),
        DynamicValue::Int64(i) => Some(*i != 0),
        DynamicValue::Int32(i) => Some(*i != 0),
        _ => None,
    }
}

fn as_str(v: &DynamicValue) -> Option<&str> {
    match v {
        DynamicValue::String(s) => Some(s.as_str()),
        DynamicValue::Bytes(b) => std::str::from_utf8(b).ok(),
        _ => None,
    }
}

fn sub(msg: &DynamicQuasarMessage, field: u32) -> Option<&DynamicQuasarMessage> {
    match msg.get(field)? {
        DynamicValue::Message(m) => Some(m),
        _ => None,
    }
}

fn seq_of(msg: &DynamicQuasarMessage, field: u32) -> Option<u64> {
    sub(msg, field).and_then(|m| m.get(1)).and_then(as_u64)
}

fn uuid_of(msg: &DynamicQuasarMessage, field: u32) -> Option<[u8; 16]> {
    match sub(msg, field)?.get(1)? {
        DynamicValue::Bytes(b) if b.len() == 16 => b.as_slice().try_into().ok(),
        DynamicValue::String(s) if s.len() == 16 => s.as_bytes().try_into().ok(),
        _ => None,
    }
}

fn require_char(ctx: &AuthoritativeContext) -> Result<u32, (u32, String)> {
    match ctx.effective_character_id() {
        None => Err((STATUS_FORBIDDEN, "Active character required".to_string())),
        Some(0) => Err((STATUS_UNAUTHORIZED, "Authenticated character required".to_string())),
        Some(cid) => Ok(cid),
    }
}

fn parse_listing_target(msg: Option<&DynamicQuasarMessage>) -> ListingTargetRecord {
    let Some(m) = msg else {
        return ListingTargetRecord::Public;
    };
    if let Some(corp) = seq_of(m, 2) {
        return ListingTargetRecord::Corporation(corp);
    }
    if let Some(ally) = seq_of(m, 3) {
        return ListingTargetRecord::Alliance(ally);
    }
    if let Some(ch) = seq_of(m, 4) {
        return ListingTargetRecord::Character(ch);
    }
    ListingTargetRecord::Public
}

fn build_listing_target(target: &ListingTargetRecord) -> ProtoBuilder {
    let b = pb::message("eve_public.cosmetic.market.skin.listing.ListingTarget");
    match target {
        ListingTargetRecord::Public => b.set("public", true),
        ListingTargetRecord::Corporation(id) => b.set("corporation.sequential", *id as u32),
        ListingTargetRecord::Alliance(id) => b.set("alliance.sequential", *id as i32),
        ListingTargetRecord::Character(id) => b.set("character.sequential", *id as u32),
    }
}

fn build_component_entry(rec: &ComponentListingRecord) -> ProtoBuilder {
    pb::message("eve_public.cosmetic.market.component.listing.Entry")
        .set("id.uuid", rec.uuid.to_vec())
        .set("attributes.sale_end", pb_ts(rec.sale_end_unix))
        .when(rec.price_isk.is_some(), |b| {
            let isk = rec.price_isk.unwrap_or(0);
            b.set("attributes.isk.units", i64::try_from(isk).unwrap_or(i64::MAX))
                .set("attributes.isk.nanos", 0i32)
        })
        .when(rec.price_isk.is_none() && rec.price_plex_cents.is_some(), |b| {
            let cents = rec.price_plex_cents.unwrap_or(0);
            b.set("attributes.plex.total_in_cents", i64::try_from(cents).unwrap_or(i64::MAX))
        })
        .set("attributes.component_item.sequential", rec.component_item_type_id as u64)
        .set("attributes.bundle_size", rec.bundle_size)
        .set("attributes.discount_percent", rec.discount_percent)
}

fn build_skin_entry(rec: &SkinListingRecord) -> ProtoBuilder {
    pb::message("eve_public.cosmetic.market.skin.listing.Entry")
        .set("id.uuid", rec.uuid.to_vec())
        .set("attributes.seller.sequential", rec.seller_id)
        .set("attributes.created", pb_ts(rec.created_unix))
        .set("attributes.expires", pb_ts(rec.expires_unix))
        .when(rec.price_isk.is_some(), |b| {
            let isk = rec.price_isk.unwrap_or(0);
            b.set("attributes.isk.units", i64::try_from(isk).unwrap_or(i64::MAX))
                .set("attributes.isk.nanos", 0i32)
        })
        .when(rec.price_isk.is_none() && rec.price_plex_cents.is_some(), |b| {
            let cents = rec.price_plex_cents.unwrap_or(0);
            b.set("attributes.plex.total_in_cents", i64::try_from(cents).unwrap_or(i64::MAX))
        })
        .set("attributes.skin.character.sequential", rec.seller_id)
        .set("attributes.skin.skin.hex", rec.skin_hex.as_str())
        .set("attributes.quantity", rec.quantity)
        .set("attributes.target", build_listing_target(&rec.target))
        .set("attributes.branded", rec.branded)
}

fn record_tx(
    st: &CosmeticsMarketState,
    uuid: [u8; 16],
    last_updated_unix: u64,
    succeeded: bool,
    buyer_id: Option<u32>,
    seller_id: Option<u32>,
    details: CosmeticTransactionDetails,
) {
    st.data
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .record_tx(hex(&uuid), uuid, last_updated_unix, succeeded, buyer_id, seller_id, details);
    st.save();
}

fn queue_transaction_notice(
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    cid: u32,
    tx_uuid: &[u8; 16],
    succeeded: bool,
    now_unix: u64,
) {
    let type_name = if succeeded {
        "eve_public.cosmetic.market.transaction.api.TransactionSucceededNotice"
    } else {
        "eve_public.cosmetic.market.transaction.api.TransactionFailedNotice"
    };
    match pb::message(type_name)
        .set("transaction.uuid", tx_uuid.to_vec())
        .to_any()
    {
        Ok(notice) => queue_notice(queued_notices, NoticeScope::Character(cid), notice, now_unix),
        Err(e) => tracing::warn!(character_id = cid, error = %e, "failed to encode cosmetic market transaction notice"),
    }
}

fn next_uuid(data: &mut CosmeticsMarketData, prefix: &[u8; 8]) -> [u8; 16] {
    data.next_seq += 1;
    let mut uuid = [0u8; 16];
    uuid[0..8].copy_from_slice(prefix);
    uuid[8..16].copy_from_slice(&data.next_seq.to_be_bytes());
    uuid
}

/// Computes the Paragon Hub base broker fee floor (in ISK) for `duration_secs` and `target`.
/// Duration options (`1, 3, 7, 14, 30, 90` days in `LISTING_DURATIONS_SECS`) come from V24 `tradingUtil.pyj`,
/// and branded targets halve fees (`50%` discount).
// DERIVED: Base ISK floor amounts (`100_000..=2_500_000` ISK and fallback `50_000` ISK/day, min `100_000` ISK) are server-synthesized.
fn broker_fee_for(duration_secs: u64, target: &ListingTargetRecord) -> u64 {
    let base = LISTING_DURATIONS_SECS
        .iter()
        .find(|(d, _)| *d == duration_secs)
        .map(|(_, fee)| *fee)
        // DERIVED: linear 50,000 ISK/day fallback (min 100,000 ISK) for non-standard durations
        .unwrap_or_else(|| ((duration_secs.max(86_400) / 86_400) * 50_000).max(100_000));
    if target.is_branded() { base / 2 } else { base }
}

/// Computes the Paragon Hub broker fee for `listing_value_isk` over `duration_secs`, taking the
/// maximum of the duration floor and valuation bps (`50%` discount for branded targets).
// DERIVED: Valuation bps schedule (`200/250/300/400/500` bps for `<=1d/3d/7d/30d/>30d`) is server-synthesized.
fn broker_fee_for_valuation(listing_value_isk: u64, duration_secs: u64, target: &ListingTargetRecord) -> u64 {
    let floor = broker_fee_for(duration_secs, target);
    // DERIVED: server-synthesized bps schedule across V24 duration tiers
    let bps = match duration_secs {
        d if d <= 86_400 => 200,
        d if d <= 259_200 => 250,
        d if d <= 604_800 => 300,
        d if d <= 2_592_000 => 400,
        _ => 500,
    };
    let scaled = listing_value_isk.saturating_mul(bps) / 10_000;
    floor.max(if target.is_branded() { scaled / 2 } else { scaled })
}

fn market_get_broker_fees(_st: &CosmeticsMarketState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    let _cid = require_char(ctx)?;
    let target = parse_listing_target(sub(msg, 1));
    let est_value_isk = sub(msg, 2)
        .and_then(|m| m.get(1))
        .and_then(as_u64)
        .or_else(|| sub(msg, 3).and_then(|m| m.get(1)).and_then(as_u64).map(|p| p.saturating_mul(50_000)))
        .unwrap_or(0);
    let mut out = pb::message("eve_public.cosmetic.market.api.GetBrokerFeesResponse");
    for (secs, _) in LISTING_DURATIONS_SECS {
        let fee_isk = broker_fee_for_valuation(est_value_isk, secs, &target);
        let bf = build_broker_fee(secs, fee_isk);
        out = out
            .add("broker_fees", bf.clone())
            .add_with("broker_fees_per_duration", |fpd| {
                fpd.set("duration", pb_dur(secs)).set("broker_fee", bf)
            });
    }
    out.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn paragon_hub_skill_reductions(st: &CosmeticsMarketState, cid: u32) -> (u64, usize) {
    // V24 `trading_const.pyj`: base max concurrent listings = 1, 81368 Hub Promotion (+1/lvl),
    // 81369 Hub Algorithm Optimization (+[0, 4, 9, 14, 19, 24] cumulative -> max 30).
    const HUB_ALG_OPT_BONUS: [usize; 6] = [0, 4, 9, 14, 19, 24];
    st.db.with_snapshot(|s| {
        let Some(sk_map) = s.skills.get(&(cid as i64)) else { return (0, 1); };
        let lvl = |sid: u32| sk_map.get(&sid).map(|sk| sk.level as usize).unwrap_or(0).min(5);
        // SDE group 4734: 84217 Paragon Relations, 84218 Paragon Partnership, 84220 Executive Paragon Partnership (-1%/lvl).
        let fee_reduction_pct = ((lvl(84217) + lvl(84218) + lvl(84220)) as u64).min(15);
        let max_listings = 1 + lvl(81368) + HUB_ALG_OPT_BONUS[lvl(81369)];
        (fee_reduction_pct, max_listings)
    })
}

fn paragon_hub_tax_pct(st: &CosmeticsMarketState, cid: u32, target: &ListingTargetRecord) -> u64 {
    match target {
        ListingTargetRecord::Character(_) => 30,
        ListingTargetRecord::Corporation(_) | ListingTargetRecord::Alliance(_) => 10,
        ListingTargetRecord::Public => 20_u64.saturating_sub(paragon_hub_skill_reductions(st, cid).0),
    }
}

fn market_get_tax_rate(st: &CosmeticsMarketState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let rate_units = paragon_hub_tax_pct(st, cid, &parse_listing_target(sub(msg, 1))) as i64;
    pb::message("eve_public.cosmetic.market.api.GetTaxRateResponse")
        .set("tax_rate.units", rate_units)
        .set("tax_rate.nanos", 0i32)
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

// V24 `skin_listing_buyer_fee.pyj`: EverMarks (Paragon corp 1000419 LP) buyer fee per SKIN tier (1,000 public / 2,500 branded).
fn market_get_buyer_fee(st: &CosmeticsMarketState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    let _cid = require_char(ctx)?;
    let target = parse_listing_target(sub(msg, 1));
    let skin_hex = sub(msg, 2).and_then(|m| m.get(1)).and_then(as_str).unwrap_or("");
    if skin_hex.is_empty() {
        return Err((STATUS_BAD_REQUEST, "Empty skin identifier".to_string()));
    }
    let Some(tier_u32) = st.skin_tier_for_hex(skin_hex) else {
        return Err((STATUS_NOT_FOUND, format!("SKIN design '{skin_hex}' not found")));
    };
    let tier = u64::from(tier_u32);
    let lp_amount = if target.is_branded() { tier * 2_500 } else { tier * 1_000 };
    pb::message("eve_public.cosmetic.market.api.GetBuyerFeeResponse")
        .set("buyer_fee", build_buyer_fee(lp_amount))
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn market_get_buyer_fees_definition(_st: &CosmeticsMarketState, ctx: &AuthoritativeContext, _msg: &DynamicQuasarMessage) -> HandlerResult {
    let _cid = require_char(ctx)?;
    let mut out = pb::message("eve_public.cosmetic.market.api.GetBuyerFeesDefinitionResponse")
        .set("buyer_fees_version", BUYER_FEES_VERSION);
    for level in 1u64..=10 {
        out = out.add_with("buyer_fees", |fpt| {
            fpt.set("skin_tier.level", level as u32)
                .set("default_fee", build_buyer_fee(level * 1_000))
                .set("branded_fee", build_buyer_fee(level * 2_500))
        });
    }
    out.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn component_get_all(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    _msg: &DynamicQuasarMessage,
) -> HandlerResult {
    let _cid = require_char(ctx)?;
    st.sync_from_blob();
    st.sync_purged_listings_if_needed();
    let now = ctx.now_unix();
    let listings: Vec<ComponentListingRecord> = st
        .data
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .component_listings
        .values()
        .filter(|l| l.sale_end_unix > now)
        .cloned()
        .collect();
    let mut out = pb::message("eve_public.cosmetic.market.component.listing.api.GetAllResponse");
    for rec in &listings {
        out = out.add("listings", build_component_entry(rec));
    }
    out.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn component_initiate_purchase(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    st.sync_from_blob();
    st.sync_purged_listings_if_needed();
    let uuid = uuid_of(msg, 1)
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing component listing UUID".to_string()))?;
    let quantity_u64 = msg.get(2).and_then(as_u64).unwrap_or(0);
    if quantity_u64 == 0 || quantity_u64 > u64::from(MAX_LISTING_QUANTITY) {
        return Err((
            STATUS_BAD_REQUEST,
            format!("Purchase quantity must be in 1..={MAX_LISTING_QUANTITY}"),
        ));
    }
    let immediately_activate = msg.get(3).and_then(as_bool).unwrap_or(false);
    let now = ctx.now_unix();
    let (listing, tx_uuid) = {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        let Some(l) = data.component_listings.get(&hex(&uuid)).cloned() else {
            return Err((STATUS_NOT_FOUND, "Component listing not found".to_string()));
        };
        if l.sale_end_unix <= now {
            return Err((STATUS_BAD_REQUEST, "Component listing has expired".to_string()));
        }
        let tx = next_uuid(&mut data, b"COSMTXID");
        (l, tx)
    };

    let granted_qty_u64 = listing
        .bundle_size
        .checked_mul(quantity_u64)
        .filter(|&q| q > 0)
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Component bundle quantity overflow".to_string()))?;
    let _granted_qty = i32::try_from(granted_qty_u64)
        .map_err(|_| (STATUS_BAD_REQUEST, "Component bundle quantity exceeds i32::MAX".to_string()))?;
    let checked_isk_total = match listing.price_isk {
        Some(isk_unit) => {
            if isk_unit > MAX_LISTING_PRICE_UNITS {
                return Err((STATUS_BAD_REQUEST, "Component ISK price exceeds maximum safe bounds".to_string()));
            }
            Some(isk_unit.checked_mul(quantity_u64).and_then(checked_isk_cents)
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Component ISK total overflows".to_string()))?)
        }
        None => None,
    };
    let checked_plex_total = match listing.price_plex_cents {
        Some(plex_cents) => {
            let cents = plex_cents
                .checked_mul(quantity_u64)
                .filter(|&c| c <= MAX_LISTING_PRICE_UNITS)
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Component PLEX total overflows".to_string()))?;
            let units = cents
                .checked_add(99)
                .map(|v| v / 100)
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Component PLEX units overflow".to_string()))?;
            Some(units)
        }
        None => None,
    };
    st.save();

    let (activate_qty, deliver_qty_u64) = super::quasar_cosmetics_skinr::plan_component_activation(
        &st.skinr,
        cid,
        listing.component_item_type_id,
        granted_qty_u64,
        immediately_activate,
    );
    let deliver_qty = i32::try_from(deliver_qty_u64)
        .map_err(|_| (STATUS_BAD_REQUEST, "Component delivery quantity exceeds i32::MAX".to_string()))?;
    let mut debited_bal: Option<IskCents> = None;
    let mut plex_notice: Option<(u64, u64, i64, i64)> = None;
    let succeeded = st.db.with_mut_snapshot(|s| {
        let Some((ch_station, ch_struct, ch_home)) = s
            .characters
            .get(&(cid as i64))
            .map(|ch| (ch.station_id, ch.structure_id, ch.home_station_id))
        else { return false; };
        if let Some(total_cost) = checked_isk_total {
            let Some(rem) = s.characters.get_mut(&(cid as i64)).and_then(|ch| {
                let r = ch.balance.checked_sub(total_cost)?;
                ch.balance = r;
                Some(r)
            }) else { return false; };
            debited_bal = Some(rem);
        } else if let Some(total_plex) = checked_plex_total {
            let Some(rem_plex) = s.adjust_unified_plex(cid as i64, -total_plex) else { return false; };
            if let Some(uid) = s.account_of_character(cid as i64) {
                s.next_entity_id += 1;
                plex_notice = Some((uid, s.next_entity_id as u64, -total_plex, rem_plex));
            }
        }
        if let (Some(total_cost), Some(rem)) = (checked_isk_total, debited_bal) {
            s.append_journal(cid as i64, "ParagonHubComponentPurchase", IskCents(-total_cost.0), rem, format!("Paragon Hub component purchase ({quantity_u64}x)"));
        }
        if deliver_qty > 0 {
            let location_id = ch_station.or(ch_struct).unwrap_or_else(|| {
                if st.skinr.sde.stations.contains_key(&ch_home) {
                    ch_home
                } else {
                    st.skinr.sde.stations.keys().copied().min().unwrap_or(ch_home)
                }
            });
            let item_id = s.alloc_entity_id();
            let rec = InventoryItemRecord {
                item_id,
                type_id: listing.component_item_type_id,
                owner_id: cid as i64,
                location_id,
                flag: InventoryFlag::Hangar,
                quantity: deliver_qty,
                singleton: false,
                version: 1,
                ..Default::default()
            };
            s.items.insert(item_id, rec);
        }
        true
    });
    if succeeded && activate_qty > 0 {
        let _ = super::quasar_cosmetics_skinr::grant_component_license_from_item_type(
            &st.skinr,
            queued_notices,
            cid,
            listing.component_item_type_id,
            activate_qty,
            now,
        );
    }
    let _ = debited_bal;
    if let Some((uid, tx_id, delta, rem)) = plex_notice {
        super::quasar_payment_store_types::queue_plex_balance_changed_notice(
            queued_notices,
            uid,
            tx_id,
            delta,
            rem,
            "Paragon Hub component purchase",
            now,
        );
    }
    record_tx(st, tx_uuid, now, succeeded, Some(cid), None, CosmeticTransactionDetails::PurchasingComponent);
    queue_transaction_notice(queued_notices, cid, &tx_uuid, succeeded, now);
    pb::message("eve_public.cosmetic.market.component.listing.api.InitiatePurchaseListingResponse")
        .set("transaction.uuid", tx_uuid.to_vec())
        .set("immediately_activate", immediately_activate)
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn skin_visible_to(
    rec: &SkinListingRecord,
    cid: u32,
    corp_id: u32,
    alliance_id: Option<u32>,
    filter_target: Option<&ListingTargetRecord>,
) -> bool {
    if let Some(ft) = filter_target {
        if &rec.target != ft {
            return false;
        }
    }
    if rec.seller_id == cid {
        return true;
    }
    match rec.target {
        ListingTargetRecord::Public => true,
        ListingTargetRecord::Character(t) => t == u64::from(cid),
        ListingTargetRecord::Corporation(t) => t == u64::from(corp_id),
        ListingTargetRecord::Alliance(t) => alliance_id.is_some_and(|a| u64::from(a) == t),
    }
}

/// Sweeps expired Paragon Hub SKIN listings and restores escrowed licenses back to sellers' unactivated counts.
fn sweep_expired_skin_listings(st: &CosmeticsMarketState, now: u64) -> Vec<String> {
    st.sync_purged_listings_if_needed();
    let expired: Vec<(String, SkinListingRecord)> = {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = data
            .skin_listings
            .iter()
            .filter(|(_, l)| l.expires_unix <= now)
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|k| data.skin_listings.remove(&k).map(|rec| (k, rec)))
            .collect()
    };
    if expired.is_empty() {
        return Vec::new();
    }
    {
        st.skinr.sync_redeemed_skins_if_needed();
        let mut skinr_data = st.skinr.data.write().unwrap_or_else(|e| e.into_inner());
        for (_, rec) in &expired {
            if rec.quantity == 0 {
                continue;
            }
            let lic_key = SkinrCosmeticsState::skin_lic_key(rec.seller_id, &rec.skin_hex);
            if let Some(lic) = skinr_data.skin_licenses.get_mut(&lic_key) {
                let qty = u64::from(rec.quantity);
                let restored = qty.min(lic.escrowed);
                lic.unactivated = lic.unactivated.saturating_add(restored);
                lic.escrowed = lic.escrowed.saturating_sub(restored);
            }
        }
    }
    st.skinr.save();
    st.save();
    expired.into_iter().map(|(k, _)| k).collect()
}

fn skin_get_all(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    let now = ctx.now_unix();
    sweep_expired_skin_listings(st, now);
    let (corp_id, alliance_id) = st.db.with_snapshot(|s| {
        s.characters
            .get(&(cid as i64))
            .map(|c| (c.corporation_id as u32, c.alliance_id.map(|a| a as u32)))
            .unwrap_or((1_000_009, None))
    });
    let filter_target = sub(msg, 4).map(|m| parse_listing_target(Some(m)));
    let listings: Vec<SkinListingRecord> = st
        .data
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .skin_listings
        .values()
        .filter(|l| {
            l.expires_unix > now
                && l.quantity > 0
                && skin_visible_to(l, cid, corp_id, alliance_id, filter_target.as_ref())
        })
        .cloned()
        .collect();
    let mut out = pb::message("eve_public.cosmetic.market.skin.listing.api.GetAllResponse");
    for rec in &listings {
        out = out.add("listings", build_skin_entry(rec));
    }
    out.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn skin_get_all_owned(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    _msg: &DynamicQuasarMessage,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    sweep_expired_skin_listings(st, ctx.now_unix());
    let listings: Vec<SkinListingRecord> = st
        .data
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .skin_listings
        .values()
        .filter(|l| l.seller_id == cid && l.quantity > 0)
        .cloned()
        .collect();
    let mut out = pb::message("eve_public.cosmetic.market.skin.listing.api.GetAllOwnedResponse");
    for rec in &listings {
        out = out.add("listings", build_skin_entry(rec));
    }
    out.to_any().map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn skin_get(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    sweep_expired_skin_listings(st, ctx.now_unix());
    let uuid = uuid_of(msg, 1)
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skin listing UUID".to_string()))?;
    let rec = st
        .data
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .skin_listings
        .get(&hex(&uuid))
        .cloned()
        .ok_or_else(|| (STATUS_NOT_FOUND, "Skin listing not found".to_string()))?;
    let (corp_id, alliance_id) = st.db.with_snapshot(|s| {
        s.characters
            .get(&(cid as i64))
            .map(|c| {
                let corp = c.corporation_id as u32;
                let al = s
                    .corporations
                    .get(&c.corporation_id)
                    .and_then(|cr| cr.alliance_id)
                    .map(|a| a as u32);
                (corp, al)
            })
            .unwrap_or((1_000_009, None))
    });
    if !skin_visible_to(&rec, cid, corp_id, alliance_id, None)
        && crate::quasar_gateway::require_admin_role(ctx).is_err()
    {
        return Err((
            STATUS_FORBIDDEN,
            "Caller is not eligible for this targeted SKIN listing".to_string(),
        ));
    }
    pb::message("eve_public.cosmetic.market.skin.listing.api.GetResponse")
        .set("listing", build_skin_entry(&rec))
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn extract_skin_hex(lic_msg: Option<&DynamicQuasarMessage>, cid: u32) -> Result<String, (u32, String)> {
    let lic = lic_msg.ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skin license identifier".to_string()))?;
    if let Some(owner_seq) = seq_of(lic, 1) {
        if owner_seq != 0 && owner_seq != u64::from(cid) {
            return Err((
                STATUS_FORBIDDEN,
                "Cannot list a SKIN license owned by another character".to_string(),
            ));
        }
    }
    let hex_str = sub(lic, 2)
        .and_then(|s| s.get(1))
        .and_then(as_str)
        .or_else(|| lic.get(1).and_then(as_str))
        .unwrap_or("");
    if hex_str.is_empty() {
        return Err((STATUS_BAD_REQUEST, "Missing skin hex identifier".to_string()));
    }
    Ok(hex_str.to_string())
}

fn skin_initiate_create(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    st.sync_purged_listings_if_needed();
    let price_isk = sub(msg, 1).and_then(|m| m.get(1)).and_then(as_u64).filter(|v| *v > 0);
    let price_plex_cents = sub(msg, 2).and_then(|m| m.get(1)).and_then(as_u64).filter(|v| *v > 0);
    if price_isk.is_none() && price_plex_cents.is_none() {
        return Err((
            STATUS_BAD_REQUEST,
            "Listing must specify a positive ISK or PLEX price".to_string(),
        ));
    }
    let skin_hex = extract_skin_hex(sub(msg, 3), cid)?;
    let duration_secs = sub(msg, 4).and_then(|m| m.get(1)).and_then(as_u64).unwrap_or(0);
    if duration_secs == 0 {
        return Err((
            STATUS_BAD_REQUEST,
            "Listing duration must be positive".to_string(),
        ));
    }
    let quantity_u64 = msg.get(5).and_then(as_u64).unwrap_or(0);
    if quantity_u64 == 0 || quantity_u64 > u64::from(MAX_LISTING_QUANTITY) {
        return Err((
            STATUS_BAD_REQUEST,
            format!("Listing quantity must be in 1..={MAX_LISTING_QUANTITY}"),
        ));
    }
    let quantity = u32::try_from(quantity_u64).map_err(|_| {
        (
            STATUS_BAD_REQUEST,
            format!("Listing quantity must be in 1..={MAX_LISTING_QUANTITY}"),
        )
    })?;
    if let Some(isk_unit) = price_isk {
        if isk_unit > MAX_LISTING_PRICE_UNITS
            || isk_unit.checked_mul(quantity_u64).and_then(checked_isk_cents).is_none()
        {
            return Err((
                STATUS_BAD_REQUEST,
                "Listing ISK price exceeds maximum safe bounds".to_string(),
            ));
        }
    }
    if let Some(plex_cents) = price_plex_cents {
        if plex_cents > MAX_LISTING_PRICE_UNITS
            || plex_cents
                .checked_mul(quantity_u64)
                .filter(|&v| v <= MAX_LISTING_PRICE_UNITS)
                .is_none()
        {
            return Err((
                STATUS_BAD_REQUEST,
                "Listing PLEX price exceeds maximum safe bounds".to_string(),
            ));
        }
    }
    let target = parse_listing_target(sub(msg, 6));
    let est_val = price_isk
        .unwrap_or_else(|| price_plex_cents.unwrap_or(0).saturating_mul(50_000))
        .saturating_mul(quantity_u64);
    let broker_fee = checked_isk_cents(broker_fee_for_valuation(est_val, duration_secs, &target))
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Broker fee overflows".to_string()))?;
    let now = ctx.now_unix();
    sweep_expired_skin_listings(st, now);
    // Settle matured SKINR sequencing jobs before checking unactivated licenses so
    // finished skins can be listed on Paragon Hub without polling sequencing RPCs first (`#545`).
    st.skinr.settle_completed_jobs(Some(queued_notices), now);

    let (_, max_listings) = paragon_hub_skill_reductions(st, cid);
    let (tx_uuid, listing_key) = {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        let active_owned = data
            .skin_listings
            .values()
            .filter(|l| l.seller_id == cid && l.expires_unix > now && l.quantity > 0)
            .count();
        if active_owned >= max_listings {
            return Err((
                STATUS_PRECONDITION_FAILED,
                format!("Maximum active Paragon Hub listings ({max_listings}) reached"),
            ));
        }
        st.skinr.sync_redeemed_skins_if_needed();
        let mut skinr_data = st.skinr.data.write().unwrap_or_else(|e| e.into_inner());
        let lic_key = SkinrCosmeticsState::skin_lic_key(cid, &skin_hex);
        let avail = skinr_data
            .skin_licenses
            .get(&lic_key)
            .map(|l| u32::try_from(l.unactivated).unwrap_or(u32::MAX))
            .unwrap_or(0);
        if avail < quantity {
            return Err((
                STATUS_PRECONDITION_FAILED,
                "Insufficient unactivated SKIN licenses for listing".to_string(),
            ));
        }
        if let Some(lic) = skinr_data.skin_licenses.get_mut(&lic_key) {
            lic.unactivated = lic.unactivated.saturating_sub(u64::from(quantity));
            lic.escrowed = lic.escrowed.saturating_add(u64::from(quantity));
        }
        let tx = next_uuid(&mut data, b"COSMTXID");
        let listing_uuid = next_uuid(&mut data, b"SKINLIST");
        let lkey = hex(&listing_uuid);
        let rec = SkinListingRecord {
            uuid: listing_uuid,
            seller_id: cid,
            created_unix: now,
            expires_unix: now.saturating_add(duration_secs),
            price_isk,
            price_plex_cents,
            skin_hex: skin_hex.clone(),
            quantity,
            branded: target.is_branded(),
            target,
        };
        data.skin_listings.insert(lkey.clone(), rec);
        (tx, lkey)
    };
    let fee_paid_bal = st.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&(cid as i64))?;
        let rem = ch.balance.checked_sub(broker_fee)?;
        ch.balance = rem;
        if broker_fee.0 > 0 {
            s.append_journal(cid as i64, "ParagonHubListingBrokerFee", IskCents(-broker_fee.0), rem, format!("Paragon Hub SKIN listing broker fee ({quantity}x)"));
        }
        Some(rem)
    });
    let Some(new_bal) = fee_paid_bal else {
        st.data.write().unwrap_or_else(|e| e.into_inner()).skin_listings.remove(&listing_key);
        {
            st.skinr.sync_redeemed_skins_if_needed();
        let mut skinr_data = st.skinr.data.write().unwrap_or_else(|e| e.into_inner());
            let lic_key = SkinrCosmeticsState::skin_lic_key(cid, &skin_hex);
            if let Some(lic) = skinr_data.skin_licenses.get_mut(&lic_key) {
                lic.unactivated = lic.unactivated.saturating_add(u64::from(quantity));
                lic.escrowed = lic.escrowed.saturating_sub(u64::from(quantity));
            }
        }
        record_tx(st, tx_uuid, now, false, None, Some(cid), CosmeticTransactionDetails::CreatingSkinListing);
        queue_transaction_notice(queued_notices, cid, &tx_uuid, false, now);
        return pb::message("eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingResponse")
            .set("transaction.uuid", tx_uuid.to_vec())
            .to_any()
            .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()));
    };
    let _ = (broker_fee, new_bal);
    st.skinr.save();
    record_tx(st, tx_uuid, now, true, None, Some(cid), CosmeticTransactionDetails::CreatingSkinListing);
    queue_transaction_notice(queued_notices, cid, &tx_uuid, true, now);
    pb::message("eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingResponse")
        .set("transaction.uuid", tx_uuid.to_vec())
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn skin_cancel_listing(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    let uuid = uuid_of(msg, 1)
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skin listing UUID".to_string()))?;
    let key = hex(&uuid);
    sweep_expired_skin_listings(st, ctx.now_unix());
    let removed = {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        let Some(existing) = data.skin_listings.get(&key) else {
            return Err((STATUS_NOT_FOUND, "Skin listing not found".to_string()));
        };
        if existing.seller_id != cid {
            return Err((
                STATUS_FORBIDDEN,
                "Only the seller may cancel a SKIN listing".to_string(),
            ));
        }
        data.skin_listings.remove(&key)
    };
    if let Some(removed) = removed {
        {
            st.skinr.sync_redeemed_skins_if_needed();
        let mut skinr_data = st.skinr.data.write().unwrap_or_else(|e| e.into_inner());
            let lic_key = SkinrCosmeticsState::skin_lic_key(cid, &removed.skin_hex);
            if let Some(lic) = skinr_data.skin_licenses.get_mut(&lic_key) {
                lic.unactivated = lic.unactivated.saturating_add(u64::from(removed.quantity));
                lic.escrowed = lic.escrowed.saturating_sub(u64::from(removed.quantity));
            }
        }
        st.skinr.save();
        st.save();
    }
    pb::message("eve_public.cosmetic.market.skin.listing.api.CancelListingResponse")
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn skin_initiate_purchase(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    let uuid = uuid_of(msg, 1)
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skin listing UUID".to_string()))?;
    let quantity_u64 = msg.get(2).and_then(as_u64).unwrap_or(0);
    if quantity_u64 == 0 || quantity_u64 > u64::from(MAX_LISTING_QUANTITY) {
        return Err((
            STATUS_BAD_REQUEST,
            format!("Purchase quantity must be in 1..={MAX_LISTING_QUANTITY}"),
        ));
    }
    let quantity = u32::try_from(quantity_u64).map_err(|_| {
        (
            STATUS_BAD_REQUEST,
            format!("Purchase quantity must be in 1..={MAX_LISTING_QUANTITY}"),
        )
    })?;
    if let Some(ver) = msg.get(3).and_then(as_str) {
        if !ver.is_empty() && ver != BUYER_FEES_VERSION {
            return Err((
                STATUS_BAD_REQUEST,
                format!("Outdated buyer_fees_version {ver}; expected {BUYER_FEES_VERSION}"),
            ));
        }
    }
    let now = ctx.now_unix();
    let (corp_id, alliance_id) = st.db.with_snapshot(|s| {
        s.characters
            .get(&(cid as i64))
            .map(|c| (c.corporation_id as u32, c.alliance_id.map(|a| a as u32)))
            .unwrap_or((1_000_009, None))
    });
    let key = hex(&uuid);
    if sweep_expired_skin_listings(st, now).iter().any(|k| k == &key) {
        return Err((STATUS_BAD_REQUEST, "Skin listing has expired".to_string()));
    }
    let (listing, tx_uuid) = {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        let Some(l) = data.skin_listings.get(&key).cloned() else {
            return Err((STATUS_NOT_FOUND, "Skin listing not found".to_string()));
        };
        if l.seller_id == cid { return Err((STATUS_BAD_REQUEST, "Cannot purchase your own SKIN listing".to_string())); }
        if l.expires_unix <= now {
            return Err((STATUS_BAD_REQUEST, "Skin listing has expired".to_string()));
        }
        if quantity > l.quantity {
            return Err((
                STATUS_BAD_REQUEST,
                "Requested quantity exceeds listing quantity".to_string(),
            ));
        }
        if !skin_visible_to(&l, cid, corp_id, alliance_id, None) {
            return Err((
                STATUS_FORBIDDEN,
                "Caller is not eligible for this targeted SKIN listing".to_string(),
            ));
        }
        if let Some(l_mut) = data.skin_listings.get_mut(&key) {
            l_mut.quantity = l_mut.quantity.saturating_sub(quantity);
            if l_mut.quantity == 0 {
                data.skin_listings.remove(&key);
            }
        }
        let tx = next_uuid(&mut data, b"COSMTXID");
        (l, tx)
    };
    let rollback_listing_qty = |st_ref: &CosmeticsMarketState, orig: &SkinListingRecord, qty: u32| {
        let mut data = st_ref.data.write().unwrap_or_else(|e| e.into_inner());
        if let Some(l_mut) = data.skin_listings.get_mut(&key) {
            l_mut.quantity = l_mut.quantity.saturating_add(qty);
        } else {
            let mut restored = orig.clone();
            restored.quantity = qty;
            data.skin_listings.insert(key.clone(), restored);
        }
    };

    let tax_pct: u64 = paragon_hub_tax_pct(st, listing.seller_id, &listing.target);
    let Some(tier_u32) = st.skin_tier_for_hex(&listing.skin_hex) else {
        rollback_listing_qty(st, &listing, quantity);
        return Err((
            STATUS_NOT_FOUND,
            format!("SKIN design '{}' not found", listing.skin_hex),
        ));
    };
    let tier = u64::from(tier_u32);
    let fee_per_unit = if listing.branded { tier * 2_500 } else { tier * 1_000 };
    let Some(buyer_lp_fee) = fee_per_unit
        .checked_mul(quantity_u64)
        .and_then(|v| i64::try_from(v).ok())
    else {
        rollback_listing_qty(st, &listing, quantity);
        return Err((STATUS_BAD_REQUEST, "Buyer EverMark fee overflows".to_string()));
    };

    let buyer_lp = st.db.with_snapshot(|s| {
        s.characters.get(&(cid as i64)).and_then(|c| c.loyalty_points.get(&(PARAGON_CORP_ID as i64)).copied()).unwrap_or(0)
    });
    if buyer_lp < buyer_lp_fee {
        rollback_listing_qty(st, &listing, quantity);
        record_tx(st, tx_uuid, now, false, Some(cid), None, CosmeticTransactionDetails::PurchasingSkin);
        queue_transaction_notice(queued_notices, cid, &tx_uuid, false, now);
        return Err((STATUS_PRECONDITION_FAILED, "Insufficient EverMarks for buyer fee".to_string()));
    }

    let checked_isk_settlement = match listing.price_isk {
        Some(isk_unit) => {
            let calc = (|| -> Result<(IskCents, IskCents), (u32, String)> {
                if isk_unit > MAX_LISTING_PRICE_UNITS {
                    return Err((STATUS_BAD_REQUEST, "Listing ISK price exceeds maximum safe bounds".to_string()));
                }
                let total_isk = isk_unit
                    .checked_mul(quantity_u64)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "Total ISK price overflows".to_string()))?;
                let total_cost = checked_isk_cents(total_isk)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "Total ISK price exceeds limit".to_string()))?;
                let tax_isk = total_isk
                    .checked_mul(tax_pct)
                    .map(|v| v / 100)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "ISK tax calculation overflows".to_string()))?;
                let net_isk = total_isk
                    .checked_sub(tax_isk)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "ISK net calculation underflows".to_string()))?;
                let net_credit = checked_isk_cents(net_isk)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "Net ISK credit exceeds limit".to_string()))?;
                Ok((total_cost, net_credit))
            })();
            match calc {
                Ok(v) => Some(v),
                Err(e) => {
                    rollback_listing_qty(st, &listing, quantity);
                    return Err(e);
                }
            }
        }
        None => None,
    };
    let checked_plex_settlement = match listing.price_plex_cents {
        Some(plex_cents) => {
            let calc = (|| -> Result<(i64, i64), (u32, String)> {
                let total_cents = plex_cents
                    .checked_mul(quantity_u64)
                    .filter(|&c| c <= MAX_LISTING_PRICE_UNITS)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "Total PLEX price overflows".to_string()))?;
                let total_plex = total_cents
                    .checked_add(99)
                    .map(|v| v / 100)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "Total PLEX units overflow".to_string()))?;
                let total_plex_i64 = i64::try_from(total_plex)
                    .map_err(|_| (STATUS_BAD_REQUEST, "Total PLEX units exceed i64".to_string()))?;
                // V24 `sellSkinDialogue.pyj`: `profit = math.floor(price - price * tax_rate / 100.0)`
                let net_plex = total_plex
                    .checked_mul(100u64.saturating_sub(tax_pct))
                    .map(|v| v / 100)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "PLEX tax calculation overflows".to_string()))?;
                let net_plex_i64 = i64::try_from(net_plex)
                    .map_err(|_| (STATUS_BAD_REQUEST, "Net PLEX credit exceeds i64".to_string()))?;
                Ok((total_plex_i64, net_plex_i64))
            })();
            match calc {
                Ok(v) => Some(v),
                Err(e) => {
                    rollback_listing_qty(st, &listing, quantity);
                    return Err(e);
                }
            }
        }
        None => None,
    };

    st.skinr.sync_redeemed_skins_if_needed();
    let seller_escrow_reserved = {
        let mut skinr_data = st.skinr.data.write().unwrap_or_else(|e| e.into_inner());
        let s_key = SkinrCosmeticsState::skin_lic_key(listing.seller_id, &listing.skin_hex);
        match skinr_data.skin_licenses.get_mut(&s_key) {
            Some(lic) if lic.escrowed >= u64::from(quantity) => {
                lic.escrowed -= u64::from(quantity);
                true
            }
            _ => false,
        }
    };
    if !seller_escrow_reserved {
        {
            let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
            data.skin_listings.remove(&key);
        }
        st.save();
        record_tx(
            st,
            tx_uuid,
            now,
            false,
            Some(cid),
            None,
            CosmeticTransactionDetails::PurchasingSkin,
        );
        queue_transaction_notice(queued_notices, cid, &tx_uuid, false, now);
        return Err((
            STATUS_PRECONDITION_FAILED,
            "Seller no longer holds escrowed 3rd-party SKIN license".to_string(),
        ));
    }

    let mut isk_balances: Option<(IskCents, i64, Option<IskCents>)> = None;
    let mut plex_notices: Vec<(u64, u64, i64, i64, &'static str)> = Vec::new();
    let settled = st.db.with_mut_snapshot(|s| {
        let Some(buyer) = s.characters.get(&(cid as i64)) else {
            return false;
        };
        let cur_lp = buyer
            .loyalty_points
            .get(&(PARAGON_CORP_ID as i64))
            .copied()
            .unwrap_or(0);
        if cur_lp < buyer_lp_fee {
            return false;
        }
        if let Some((total_cost, net_credit)) = checked_isk_settlement {
            let Some(new_buyer_bal) = buyer.balance.checked_sub(total_cost) else { return false; };
            if listing.seller_id != cid && s.characters.get(&(listing.seller_id as i64)).is_some_and(|sl| sl.balance.checked_add(net_credit).is_none()) { return false; }
            if let Some(b) = s.characters.get_mut(&(cid as i64)) {
                b.balance = new_buyer_bal;
                if let Some(lp) = b.loyalty_points.get_mut(&(PARAGON_CORP_ID as i64)) { *lp -= buyer_lp_fee; }
            }
            s.append_journal(cid as i64, "ParagonHubSkinPurchase", IskCents(-total_cost.0), new_buyer_bal, format!("Paragon Hub SKIN purchase ({quantity}x)"));
            let new_seller_bal = if let Some(seller) = s.characters.get_mut(&(listing.seller_id as i64)) {
                let Some(sb) = seller.balance.checked_add(net_credit) else { return false; };
                seller.balance = sb;
                s.append_journal(listing.seller_id as i64, "ParagonHubSkinSale", net_credit, sb, format!("Paragon Hub SKIN sale ({quantity}x)"));
                Some(sb)
            } else { None };
            isk_balances = Some((new_buyer_bal, listing.seller_id as i64, new_seller_bal));
        } else if let Some((total_plex, net_plex)) = checked_plex_settlement {
            let Some(buyer_rem) = s.adjust_unified_plex(cid as i64, -total_plex) else { return false; };
            if let Some(b) = s.characters.get_mut(&(cid as i64)) {
                if let Some(lp) = b.loyalty_points.get_mut(&(PARAGON_CORP_ID as i64)) { *lp -= buyer_lp_fee; }
            }
            if s.characters.contains_key(&(listing.seller_id as i64)) {
                let Some(seller_rem) = s.adjust_unified_plex(listing.seller_id as i64, net_plex) else {
                    let _ = s.adjust_unified_plex(cid as i64, total_plex);
                    return false;
                };
                if let Some(suid) = s.account_of_character(listing.seller_id as i64) {
                    s.next_entity_id += 1;
                    plex_notices.push((suid, s.next_entity_id as u64, net_plex, seller_rem, "Paragon Hub SKIN sale"));
                }
            }
            if let Some(buid) = s.account_of_character(cid as i64) {
                s.next_entity_id += 1;
                plex_notices.push((buid, s.next_entity_id as u64, -total_plex, buyer_rem, "Paragon Hub SKIN purchase"));
            }
        } else {
            return false;
        }
        true
    });
    let _ = isk_balances;
    for (uid, tx_id, delta, bal, desc) in plex_notices {
        super::quasar_payment_store_types::queue_plex_balance_changed_notice(
            queued_notices,
            uid,
            tx_id,
            delta,
            bal,
            desc,
            now,
        );
    }
    if settled {
        {
            let mut skinr_data = st.skinr.data.write().unwrap_or_else(|e| e.into_inner());
            let b_key = SkinrCosmeticsState::skin_lic_key(cid, &listing.skin_hex);
            let b_entry = skinr_data.skin_licenses.entry(b_key).or_insert_with(|| ThirdPartySkinLicense {
                character_id: cid,
                skin_hex: listing.skin_hex.clone(),
                activated: false,
                unactivated: 0,
                escrowed: 0,
                first_acquired_unix: now,
            });
            b_entry.unactivated = b_entry.unactivated.saturating_add(u64::from(quantity));
        }
        st.skinr.save();
        st.save();
    } else {
        {
            let mut skinr_data = st.skinr.data.write().unwrap_or_else(|e| e.into_inner());
            let s_key = SkinrCosmeticsState::skin_lic_key(listing.seller_id, &listing.skin_hex);
            if let Some(lic) = skinr_data.skin_licenses.get_mut(&s_key) {
                lic.escrowed = lic.escrowed.saturating_add(u64::from(quantity));
            }
        }
        rollback_listing_qty(st, &listing, quantity);
    }
    record_tx(
        st,
        tx_uuid,
        now,
        settled,
        Some(cid),
        settled.then_some(listing.seller_id),
        CosmeticTransactionDetails::PurchasingSkin,
    );
    queue_transaction_notice(queued_notices, cid, &tx_uuid, settled, now);
    pb::message("eve_public.cosmetic.market.skin.listing.api.InitiatePurchaseListingResponse")
        .set("transaction.uuid", tx_uuid.to_vec())
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn skin_admin_set_expiration_with_resp(
    st: &CosmeticsMarketState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    resp_type: &'static str,
) -> HandlerResult {
    require_admin_role(ctx)?;
    let _cid = require_char(ctx)?;
    let uuid = uuid_of(msg, 1)
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skin listing UUID".to_string()))?;
    let expires_unix = sub(msg, 2)
        .and_then(|m| m.get(1))
        .and_then(as_u64)
        .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing expiration timestamp".to_string()))?;
    st.sync_from_blob();
    st.sync_purged_listings_if_needed();
    {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = data.skin_listings.get_mut(&hex(&uuid)) else {
            return Err((STATUS_NOT_FOUND, "Skin listing not found".to_string()));
        };
        rec.expires_unix = expires_unix;
    }
    st.save();
    pb::message(resp_type)
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

fn skin_admin_set_expiration(st: &CosmeticsMarketState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    skin_admin_set_expiration_with_resp(st, ctx, msg, "eve_public.cosmetic.market.skin.listing.api.admin.SetExpirationResponse")
}

fn skin_admin_set_expiration_eve(st: &CosmeticsMarketState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    skin_admin_set_expiration_with_resp(st, ctx, msg, "eve.cosmetic.market.skin.listing.api.admin.SetExpirationResponse")
}

/// Registers the state-backed Paragon Hub Cosmetic Market handlers.
pub fn register(
    router: &PublicGatewayRouter,
    db: Arc<WorldRepository>,
    sde: Arc<SdeRegistry>,
    skinr: Arc<SkinrCosmeticsState>,
) {
    let state = CosmeticsMarketState::load_with_sink(db, sde, skinr);
    register_with_state(router, state);
}

/// Registers the state-backed Paragon Hub Cosmetic Market handlers using an existing `CosmeticsMarketState`.
pub fn register_with_state(router: &PublicGatewayRouter, state: Arc<CosmeticsMarketState>) {
    let st_attach = Arc::clone(&state);
    router.register_db_attach_hook(Arc::new(move |db| {
        register_live_market_state_for_db(db, &st_attach);
    }));
    let handlers: &[(&'static str, fn(&CosmeticsMarketState, &AuthoritativeContext, &DynamicQuasarMessage) -> HandlerResult)] = &[
        ("eve_public.cosmetic.market.api.GetBrokerFeesRequest", market_get_broker_fees),
        ("eve_public.cosmetic.market.api.GetTaxRateRequest", market_get_tax_rate),
        ("eve_public.cosmetic.market.api.GetBuyerFeeRequest", market_get_buyer_fee),
        ("eve_public.cosmetic.market.api.GetBuyerFeesDefinitionRequest", market_get_buyer_fees_definition),
        ("eve_public.cosmetic.market.component.listing.api.GetAllRequest", component_get_all),
        ("eve_public.cosmetic.market.skin.listing.api.GetAllRequest", skin_get_all),
        ("eve_public.cosmetic.market.skin.listing.api.GetAllOwnedRequest", skin_get_all_owned),
        ("eve_public.cosmetic.market.skin.listing.api.GetRequest", skin_get),
        ("eve_public.cosmetic.market.skin.listing.api.CancelListingRequest", skin_cancel_listing),
        ("eve_public.cosmetic.market.skin.listing.api.admin.SetExpirationRequest", skin_admin_set_expiration),
        ("eve.cosmetic.market.skin.listing.api.admin.SetExpirationRequest", skin_admin_set_expiration_eve),
    ];
    for &(name, f) in handlers {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            name,
            Arc::new(move |ctx, db, _any, msg| {
                let st = st_base.with_db(Arc::clone(db));
                f(&st, ctx, msg)
            }),
        );
    }
    let queued_handlers: &[(&'static str, fn(&CosmeticsMarketState, &AuthoritativeContext, &DynamicQuasarMessage, &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>) -> HandlerResult)] = &[
        ("eve_public.cosmetic.market.component.listing.api.InitiatePurchaseListingRequest", component_initiate_purchase),
        ("eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingRequest", skin_initiate_create),
        ("eve_public.cosmetic.market.skin.listing.api.InitiatePurchaseListingRequest", skin_initiate_purchase),
    ];
    for &(name, f) in queued_handlers {
        let st_base = Arc::clone(&state);
        let q = Arc::clone(&router.queued_notices);
        router.register_db_handler(
            name,
            Arc::new(move |ctx, db, _any, msg| {
                let st = st_base.with_db(Arc::clone(db));
                f(&st, ctx, msg, &q)
            }),
        );
    }
    let st_rehydrate = Arc::clone(&state);
    let st_sync = Arc::clone(&state);
    router.register_db_persistence_hooks(
        Arc::new(move |db| st_rehydrate.with_db(Arc::clone(db)).rehydrate_from_db()),
        Arc::new(move |db| st_sync.with_db(Arc::clone(db)).save()),
    );
}

#[cfg(test)]
#[path = "quasar_cosmetics_market_tests.rs"]
mod quasar_cosmetics_market_tests;

#[cfg(test)]
#[path = "quasar_cosmetics_market_edges_tests.rs"]
mod quasar_cosmetics_market_edges_tests;
