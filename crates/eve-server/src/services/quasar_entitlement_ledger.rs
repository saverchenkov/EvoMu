//! `quasar_entitlement_ledger` — persisted asset holdings and entitlements behind the V24.01
//! `eve.assetholding.asset.api.SpawnRequest`, `eve.assetholding.entitlement.api.DirectDeliveryRequest`
//! and `eve_public.assetholding.entitlement.api.{GetRequest,RedeemRequest}` handlers (`Q-6`).
//!
//! Lifecycle (all through Quasar requests):
//! 1. a GM spawns an inventory asset (item stacks of SDE types);
//! 2. a GM direct-delivers an entitlement to that asset to a character, which publishes
//!    `eve_public.assetholding.entitlement.api.GrantedNotice` to the holder;
//! 3. the holder redeems it; the asset's items are materialized in the holder's station hangar
//!    and `RedeemedNotice` (consumed by `assetholding/client/messengers/assetholdingMessenger.pyj`)
//!    is published.
//!
//! State persists in `WorldStateSnapshot::quasar_state_blobs["quasar_entitlements"]`.

#![forbid(unsafe_code)]

use super::quasar_cosmetics_skinr::{
    SkinDesignRecord, SkinrCosmeticsData, SkinrCosmeticsState, ThirdPartySkinLicense,
    SKINR_BLOB_KEY,
};
use crate::quasar_gateway::{
    queue_notice, require_admin_role, NoticeScope, PublicGatewayRouter, STATUS_BAD_REQUEST,
    STATUS_FORBIDDEN, STATUS_INTERNAL_ERROR, STATUS_NOT_FOUND,
};
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository, WorldStateSnapshot};
use eve_proto::pb::{self, PbError};
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, DynamicValue, GoogleAny, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

const BLOB_KEY: &str = "quasar_entitlements";

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct AssetRecord {
    pub uuid: [u8; 16],
    pub name: String,
    /// Item stacks `(type_id, quantity)` delivered per redeemed entitlement unit.
    pub stacks: Vec<(u32, u32)>,
    #[serde(default)]
    pub character_title_id: Option<u64>,
    #[serde(default)]
    pub ship_skin_license_hex: Option<String>,
    /// Optional finite capacity `(original, remaining)`.
    #[serde(default)]
    pub capacity: Option<(u64, u64)>,
    #[serde(default)]
    pub benefactor_char_id: Option<u32>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct EntitlementRecord {
    pub holder: u32,
    pub asset: [u8; 16],
    pub group_name: String,
    pub group_uuid: Option<[u8; 16]>,
    pub total: u64,
    pub redeemed: u64,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct EntitlementLedger {
    pub assets: HashMap<String, AssetRecord>,
    pub entitlements: HashMap<String, EntitlementRecord>,
    pub next_asset_seq: u64,
}

pub(super) fn hex(u: &[u8]) -> String {
    u.iter().map(|b| format!("{b:02x}")).collect()
}

fn any(type_name: &str, value: Vec<u8>) -> GoogleAny {
    GoogleAny { type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{type_name}"), value }
}

fn load_from_snap(s: &WorldStateSnapshot) -> EntitlementLedger {
    s.quasar_state_blobs
        .get(BLOB_KEY)
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or_default()
}

fn save_to_snap(s: &mut WorldStateSnapshot, ledger: &EntitlementLedger) -> Result<(), (u32, String)> {
    let json = serde_json::to_string(ledger)
        .map_err(|e| (STATUS_BAD_REQUEST, format!("Failed to serialize entitlement ledger: {e}")))?;
    s.quasar_state_blobs.insert(BLOB_KEY.into(), json);
    Ok(())
}

pub(super) fn load(db: &WorldRepository) -> EntitlementLedger {
    db.with_snapshot(load_from_snap)
}

pub fn redeemed_titles_for_char(db: &WorldRepository, char_id: u32) -> Vec<u64> {
    let ledger = load(db);
    let mut out = Vec::new();
    for ent in ledger.entitlements.values() {
        if ent.holder == char_id && ent.redeemed > 0 {
            if let Some(tid) = ledger.assets.get(&hex(&ent.asset)).and_then(|a| a.character_title_id) {
                if !out.contains(&tid) {
                    out.push(tid);
                }
            }
        }
    }
    out
}

pub fn redeemed_skin_licenses_for_char(db: &WorldRepository, char_id: u32) -> Vec<(String, u64)> {
    let ledger = load(db);
    let mut map: HashMap<String, u64> = HashMap::new();
    for ent in ledger.entitlements.values() {
        if ent.holder == char_id && ent.redeemed > 0 {
            if let Some(ref sh) = ledger.assets.get(&hex(&ent.asset)).and_then(|a| a.ship_skin_license_hex.clone()) {
                *map.entry(sh.clone()).or_insert(0) += ent.redeemed;
            }
        }
    }
    let mut out: Vec<(String, u64)> = map.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub(super) fn try_encode_asset_attributes(
    asset: &AssetRecord,
    is_public: bool,
) -> Result<Vec<u8>, PbError> {
    if is_public {
        let mut msg = pb::message("eve_public.assetholding.asset.Attributes");
        if let Some(cid) = asset.benefactor_char_id {
            msg = msg.set("benefactor.character.sequential", cid);
        }
        msg = match asset.capacity {
            Some((orig, rem)) => msg
                .set("capacity.finite.original", orig)
                .set("capacity.finite.remaining", rem),
            None => msg.set("capacity.infinite", true),
        };
        return msg.encode();
    }

    let mut msg = pb::message("eve.assetholding.asset.Attributes")
        .set("internal_name", &asset.name);
    msg = match asset.benefactor_char_id {
        Some(cid) => msg.set("benefactor.character.sequential", cid),
        None => msg.set("benefactor.spawned", true),
    };
    if let Some(&(type_id, qty)) = asset.stacks.first() {
        msg = msg.add_with("unit.unit_inventory_stack.stacks", |st| {
            st.set("type.sequential", u64::from(type_id))
                .set("quantity", qty)
        });
    } else if let Some(ref skin_hex) = asset.ship_skin_license_hex {
        msg = msg.set("unit.unit_ship_skin_license.skin.hex", skin_hex);
    } else if let Some(tid) = asset.character_title_id {
        msg = msg.set(
            "unit.unit_character_title.title.uuid",
            super::quasar_cosmetics_drafts::id_to_uuid_bytes(tid),
        );
    }
    msg = match asset.capacity {
        Some((orig, rem)) => msg
            .set("capacity.finite.original", orig)
            .set("capacity.finite.remaining", rem),
        None => msg.set("capacity.infinite", true),
    };
    msg.set("no_auto_release", true).encode()
}

#[cfg(test)]
pub(super) fn encode_asset_attributes(asset: &AssetRecord, is_public: bool) -> Vec<u8> {
    try_encode_asset_attributes(asset, is_public).unwrap_or_else(|e| {
        tracing::warn!(error = %e, is_public, "Failed to encode assetholding asset attributes");
        Vec::new()
    })
}

fn sub(msg: &DynamicQuasarMessage, field: u32) -> Option<&DynamicQuasarMessage> {
    match msg.get(field)? {
        DynamicValue::Message(m) => Some(m),
        _ => None,
    }
}

fn as_u64(v: &DynamicValue) -> Option<u64> {
    match v {
        DynamicValue::Uint64(u) => Some(*u),
        DynamicValue::Uint32(u) => Some(*u as u64),
        DynamicValue::Int64(i) => u64::try_from(*i).ok(),
        DynamicValue::Int32(i) => u64::try_from(*i).ok(),
        _ => None,
    }
}

fn bytes16(msg: Option<&DynamicQuasarMessage>, field: u32) -> Option<[u8; 16]> {
    match msg?.get(field)? {
        DynamicValue::Bytes(b) if b.len() == 16 => b.as_slice().try_into().ok(),
        _ => None,
    }
}

fn repeated(msg: &DynamicQuasarMessage, field: u32) -> Vec<&DynamicQuasarMessage> {
    match msg.get(field) {
        Some(DynamicValue::Repeated(v)) => v
            .iter()
            .filter_map(|x| match x {
                DynamicValue::Message(m) => Some(m.as_ref()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Parsed `entitlement.Identifier { holder = 1 { character = 1 }, asset = 2 { uuid }, group_by = 3 { name, uuid } }`.
struct EntitlementKey {
    holder: u32,
    asset: [u8; 16],
    group_name: String,
    group_uuid: Option<[u8; 16]>,
}

impl EntitlementKey {
    fn parse(id: Option<&DynamicQuasarMessage>) -> Result<Self, (u32, String)> {
        let id = id.ok_or_else(|| (STATUS_BAD_REQUEST, "Missing entitlement identifier".to_string()))?;
        let holder = sub(id, 1)
            .and_then(|h| sub(h, 1))
            .and_then(|c| c.get(1))
            .and_then(as_u64)
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Entitlement holder must be a character".to_string()))? as u32;
        let asset = bytes16(sub(id, 2), 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing asset identifier".to_string()))?;
        let group = sub(id, 3);
        let group_name = match group.and_then(|g| g.get(1)) {
            Some(DynamicValue::String(s)) => s.clone(),
            _ => String::new(),
        };
        Ok(Self { holder, asset, group_name, group_uuid: bytes16(group, 2) })
    }

    fn key(&self) -> String {
        let group = self.group_uuid.map(|u| hex(&u)).unwrap_or_else(|| self.group_name.clone());
        format!("{}:{}:{}", self.holder, hex(&self.asset), group)
    }
}

/// Encodes the public `eve_public.assetholding.entitlement.Identifier`.
pub(super) fn try_public_identifier(e: &EntitlementRecord) -> Result<Vec<u8>, PbError> {
    pb::message("eve_public.assetholding.entitlement.Identifier")
        .set("holder.character.sequential", e.holder)
        .set("asset.uuid", e.asset)
        .set("group_by.name", &e.group_name)
        .set_opt("group_by.uuid", e.group_uuid.as_ref().map(|u| u.as_slice()))
        .encode()
}

/// Encodes the public `eve_public.assetholding.entitlement.Identifier`.
#[cfg(test)]
pub(super) fn public_identifier(e: &EntitlementRecord) -> Vec<u8> {
    try_public_identifier(e).unwrap_or_else(|err| {
        tracing::warn!(error = %err, holder = e.holder, "Failed to encode entitlement public identifier");
        Vec::new()
    })
}

fn entitlement_notice(type_name: &str, e: &EntitlementRecord, quantity: u64) -> Option<GoogleAny> {
    let id_bytes = match try_public_identifier(e) {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, type_name, holder = e.holder, "Failed to encode entitlement identifier for notice");
            return None;
        }
    };
    match pb::message(type_name)
        .set_raw_message("entitlement", id_bytes)
        .set("quantity", quantity)
        .to_any()
    {
        Ok(msg) => Some(msg),
        Err(err) => {
            tracing::warn!(error = %err, type_name, holder = e.holder, "Failed to encode entitlement notice");
            None
        }
    }
}

/// Registers the ledger-backed handlers (after the generic asset holding registrations).
pub fn register(router: &PublicGatewayRouter, _db: Arc<WorldRepository>, sde: Arc<SdeRegistry>) {
    let s = Arc::clone(&sde);
    router.register_db_handler("eve.assetholding.asset.api.SpawnRequest", Arc::new(move |ctx, db, _any, msg| spawn(db, &s, ctx, msg)));
    let s = Arc::clone(&sde);
    router.register_db_handler("eve.assetholding.asset.api.HoldRequest", Arc::new(move |ctx, db, _any, msg| hold(db, &s, ctx, msg)));
    let s = Arc::clone(&sde);
    router.register_db_handler("eve.assetholding.asset.api.CreateRequest", Arc::new(move |ctx, db, _any, msg| create_asset(db, &s, ctx, msg)));
    let (s, q) = (Arc::clone(&sde), Arc::clone(&router.queued_notices));
    router.register_db_handler(
        "eve.assetholding.entitlement.api.DirectDeliveryRequest",
        Arc::new(move |ctx, db, _any, msg| direct_delivery(db, &s, &q, ctx, msg)),
    );
    router.register_db_handler("eve_public.assetholding.entitlement.api.GetRequest", Arc::new(move |ctx, db, _any, msg| get(db, ctx, msg, true)));
    router.register_db_handler("eve.assetholding.entitlement.api.GetRequest", Arc::new(move |ctx, db, _any, msg| get(db, ctx, msg, false)));
    let (s, q) = (Arc::clone(&sde), Arc::clone(&router.queued_notices));
    router.register_db_handler("eve_public.assetholding.entitlement.api.RedeemRequest", Arc::new(move |ctx, db, _any, msg| redeem(db, &s, &q, ctx, msg, true, false)));
    let (s, q) = (Arc::clone(&sde), Arc::clone(&router.queued_notices));
    router.register_db_handler("eve.assetholding.entitlement.api.RedeemRequest", Arc::new(move |ctx, db, _any, msg| redeem(db, &s, &q, ctx, msg, false, false)));
    let (s, q) = (Arc::clone(&sde), Arc::clone(&router.queued_notices));
    router.register_db_handler("eve.assetholding.entitlement.api.admin.RedeemRequest", Arc::new(move |ctx, db, _any, msg| redeem(db, &s, &q, ctx, msg, false, true)));
    let q = Arc::clone(&router.queued_notices);
    router.register_db_handler("eve.assetholding.entitlement.api.DeleteRequest", Arc::new(move |ctx, db, _any, msg| delete_or_expire(db, &q, ctx, msg, "eve.assetholding.entitlement.api.DeleteResponse", false)));
    let q = Arc::clone(&router.queued_notices);
    router.register_db_handler("eve.assetholding.entitlement.api.admin.ExpireRequest", Arc::new(move |ctx, db, _any, msg| delete_or_expire(db, &q, ctx, msg, "eve.assetholding.entitlement.api.admin.ExpireResponse", true)));
    let q = Arc::clone(&router.queued_notices);
    router.register_db_handler("eve_public.assetholding.entitlement.api.admin.ExpireRequest", Arc::new(move |ctx, db, _any, msg| delete_or_expire(db, &q, ctx, msg, "eve_public.assetholding.entitlement.api.admin.ExpireResponse", true)));
    let (s, q) = (Arc::clone(&sde), Arc::clone(&router.queued_notices));
    router.register_db_handler("eve.assetholding.entitlement.api.admin.AutoRedeemRequest", Arc::new(move |ctx, db, _any, msg| auto_redeem(db, &s, &q, ctx, msg, "eve.assetholding.entitlement.api.admin.AutoRedeemResponse")));
    let (s, q) = (Arc::clone(&sde), Arc::clone(&router.queued_notices));
    router.register_db_handler("eve_public.assetholding.entitlement.api.admin.AutoRedeemRequest", Arc::new(move |ctx, db, _any, msg| auto_redeem(db, &s, &q, ctx, msg, "eve_public.assetholding.entitlement.api.admin.AutoRedeemResponse")));
    let q = Arc::clone(&router.queued_notices);
    router.register_db_handler("eve.assetholding.entitlement.api.admin.RedeliverStaleEntitlementsRequest", Arc::new(move |ctx, db, _any, msg| redeliver_stale(db, &q, ctx, msg)));
}

const MAX_LEDGER_ENTRIES: usize = 10_000;
/// Maximum station / Upwell personal item hangar capacity (`m³`).
pub const GROUP_MOBILE_DEPOT: u32 = 1246;
pub const GROUP_CRAB_BEACON: u32 = 4137;
pub(crate) const TYPE_CARGO_CONTAINER_JETCAN: eve_sde::TypeId = 23;
pub(crate) const TYPE_CORP_OFFICE: eve_sde::TypeId = 27;
pub(crate) const GROUP_CARGO_CONTAINER: u32 = 12;
pub(crate) const GROUP_WRECK: u32 = 186;
pub(crate) const GROUP_SECURE_CARGO_CONTAINER: u32 = 340;
pub(crate) const GROUP_AUDIT_LOG_SECURE_CONTAINER: u32 = 448;
pub(crate) const GROUP_FREIGHT_CONTAINER: u32 = 649;
pub(crate) const GROUP_MOBILE_SIPHON_UNIT: u32 = 1247;
pub(crate) const ATTR_SHIP_MAINTENANCE_BAY_CAPACITY: u16 = 908;
pub(crate) const ATTR_FLEET_HANGAR_CAPACITY: u16 = 912;
pub(crate) const MAX_IN_SPACE_CONTAINER_RANGE_M: f64 = 2_500.0;
pub(crate) const MAX_SHIPPING_STORAGE_RANGE_M: f64 = 5_000.0;

/// Semantic classification of container item groups (`AUTHZ-20`, `AUTHZ-34`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContainerKind {
    /// Any inventory container or deployable storage item (`12, 340, 448, 649, 1247`,
    /// Mobile Depot, CRAB beacon, or Jetcan type `23`).
    AnyInventoryContainer,
    /// Inspectable cargo/secure/ALSC/freight container (`12, 340, 448, 649`).
    InspectableCargoContainer,
    /// Password- and ALSC-capable secure container (`340, 448`).
    PasswordCapableSecureContainer,
}

/// Authoritative container-group predicate with explicit semantic variant (`AUTHZ-20`, `AUTHZ-34`).
pub(crate) fn matches_container_kind(
    group_id: u32,
    type_id: eve_sde::TypeId,
    kind: ContainerKind,
) -> bool {
    match kind {
        ContainerKind::PasswordCapableSecureContainer => {
            group_id == GROUP_SECURE_CARGO_CONTAINER
                || group_id == GROUP_AUDIT_LOG_SECURE_CONTAINER
        }
        ContainerKind::InspectableCargoContainer => {
            group_id == GROUP_CARGO_CONTAINER
                || group_id == GROUP_SECURE_CARGO_CONTAINER
                || group_id == GROUP_AUDIT_LOG_SECURE_CONTAINER
                || group_id == GROUP_FREIGHT_CONTAINER
        }
        ContainerKind::AnyInventoryContainer => {
            type_id == TYPE_CARGO_CONTAINER_JETCAN
                || group_id == GROUP_CARGO_CONTAINER
                || group_id == GROUP_SECURE_CARGO_CONTAINER
                || group_id == GROUP_AUDIT_LOG_SECURE_CONTAINER
                || group_id == GROUP_FREIGHT_CONTAINER
                || group_id == GROUP_MOBILE_SIPHON_UNIT
                || group_id == GROUP_MOBILE_DEPOT
                || group_id == GROUP_CRAB_BEACON
        }
    }
}

pub(crate) fn is_container_group(group_id: u32, type_id: eve_sde::TypeId) -> bool {
    matches_container_kind(group_id, type_id, ContainerKind::AnyInventoryContainer)
}

/// Computes unit volume of an inventory item, respecting packaged hull/container volumes when `!item.singleton`.
pub(crate) fn effective_item_unit_volume(sde: &SdeRegistry, item: &InventoryItemRecord) -> f64 {
    let Some(t) = sde.types.get(&item.type_id) else {
        return 0.0;
    };
    if item.singleton {
        return t.volume;
    }
    if t.category_id == eve_sde::classification::cat_ids::SHIP {
        // Packaged EVE ship volumes by group
        return match t.group_id {
            29 | 31 | 237 => 500.0, // Capsule, Shuttle, Corvette
            25 | 324 | 830 | 831 | 834 | 893 | 1283 | 1527 => 2_500.0, // Frigates
            463 | 543 => 3_750.0, // Mining Barges & Exhumers
            420 | 541 | 1305 | 1534 => 5_000.0, // Destroyers
            26 | 358 | 832 | 833 | 894 | 906 | 963 => 10_000.0, // Cruisers
            419 | 540 | 1201 => 15_000.0, // Battlecruisers
            28 | 380 | 1202 => 20_000.0, // Industrials / Haulers
            27 | 898 | 900 => 50_000.0, // Battleships
            _ if t.volume > 50_000.0 => (t.volume * 0.05).clamp(50_000.0, 1_000_000.0),
            _ => t.volume.min(2_500.0),
        };
    }
    if is_container_group(t.group_id, t.type_id) {
        return (t.volume * 0.1).min(5_000.0);
    }
    t.volume
}

pub const MAX_STATION_HANGAR_CAPACITY_M3: f64 = 9_000_000_000_000_000.0;

fn asset_unit_volume_m3(sde: &SdeRegistry, asset: &AssetRecord) -> f64 {
    asset
        .stacks
        .iter()
        .map(|&(type_id, qty)| {
            let probe = InventoryItemRecord {
                type_id,
                quantity: 1,
                singleton: false,
                ..Default::default()
            };
            effective_item_unit_volume(sde, &probe) * (qty as f64)
        })
        .sum()
}

fn check_holder_hangar_volume_in_snap(
    s: &WorldStateSnapshot,
    sde: &SdeRegistry,
    ledger: &EntitlementLedger,
    holder: u32,
    incoming_vol_m3: f64,
    include_unredeemed_reserved: bool,
) -> Result<(), (u32, String)> {
    if incoming_vol_m3 <= 0.0 {
        return Ok(());
    }
    let reserved_vol_m3: f64 = if include_unredeemed_reserved {
        ledger
            .entitlements
            .values()
            .filter(|ent| ent.holder == holder && ent.total > ent.redeemed)
            .map(|ent| {
                let rem = ent.total.saturating_sub(ent.redeemed) as f64;
                ledger
                    .assets
                    .get(&hex(&ent.asset))
                    .map(|a| asset_unit_volume_m3(sde, a) * rem)
                    .unwrap_or(0.0)
            })
            .sum()
    } else {
        0.0
    };
    let holder_i64 = holder as i64;
    let (existing_vol_m3, cap_m3) = if let Some(ch) = s.characters.get(&holder_i64) {
        let location = ch.station_id.or(ch.structure_id).unwrap_or(ch.home_station_id);
        let cap = s
            .items
            .get(&location)
            .and_then(|loc_item| sde.types.get(&loc_item.type_id))
            .map(|t| t.capacity)
            .filter(|&c| c > 0.0 && !s.structures.contains_key(&location))
            .unwrap_or(MAX_STATION_HANGAR_CAPACITY_M3);
        let used: f64 = s
            .items
            .values()
            .filter(|it| {
                it.owner_id == holder_i64
                    && it.location_id == location
                    && it.flag == InventoryFlag::Hangar
                    && it.quantity > 0
            })
            .map(|it| effective_item_unit_volume(sde, it) * (it.quantity as f64))
            .sum();
        (used, cap)
    } else {
        (0.0, MAX_STATION_HANGAR_CAPACITY_M3)
    };
    if existing_vol_m3 + reserved_vol_m3 + incoming_vol_m3 > cap_m3 + 1e-6 {
        return Err((
            STATUS_BAD_REQUEST,
            "Destination hangar volume capacity exceeded".to_string(),
        ));
    }
    Ok(())
}

/// GM: `SpawnRequest { internal_name = 2, itemstack = 6 { stacks = 1 } | character_title = 13 { title = 1, finite = 3 } }`.
fn spawn(db: &WorldRepository, sde: &SdeRegistry, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> Result<GoogleAny, (u32, String)> {
    require_admin_role(ctx)?;
    let mut stacks = Vec::new();
    let mut character_title_id = None;
    let mut capacity = None;
    if let Some(stacks_msg) = sub(msg, 6) {
        for st in repeated(stacks_msg, 1) {
            let type_id = sub(st, 1).and_then(|t| t.get(1)).and_then(as_u64).unwrap_or(0) as u32;
            let qty = st.get(2).and_then(as_u64).unwrap_or(0) as u32;
            if !sde.types.contains_key(&type_id) || qty == 0 {
                return Err((STATUS_BAD_REQUEST, format!("Invalid item stack (type {type_id}, quantity {qty})")));
            }
            stacks.push((type_id, qty));
        }
        if stacks.is_empty() {
            return Err((STATUS_BAD_REQUEST, "Asset needs at least one item stack".to_string()));
        }
    } else if let Some(title_sp) = sub(msg, 13) {
        let tid = sub(title_sp, 1)
            .and_then(|t| match t.get(1) {
                Some(DynamicValue::Bytes(b)) => Some(super::quasar_cosmetics_drafts::extract_id_from_uuid_bytes(b)),
                Some(v) => as_u64(v),
                None => None,
            })
            .filter(|&id| id > 0)
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Invalid character title identifier".to_string()))?;
        character_title_id = Some(tid);
        if let Some(fin) = title_sp.get(3).and_then(as_u64).filter(|&c| c > 0) {
            capacity = Some((fin, fin));
        }
    } else {
        return Err((STATUS_BAD_REQUEST, "Unsupported SpawnRequest unit".to_string()));
    }
    let name = match msg.get(2) {
        Some(DynamicValue::String(s)) => s.clone(),
        _ => String::new(),
    };
    let benefactor_char_id = ctx.effective_character_id();
    let (uuid, attrs) = db.try_with_mut_snapshot(|s| {
        let mut ledger = load_from_snap(s);
        if ledger.assets.len() >= MAX_LEDGER_ENTRIES {
            return Err((STATUS_BAD_REQUEST, "Asset ledger capacity reached".to_string()));
        }
        ledger.next_asset_seq += 1;
        let mut uuid = [0u8; 16];
        uuid[0..8].copy_from_slice(b"ASSETHLD");
        uuid[8..16].copy_from_slice(&ledger.next_asset_seq.to_be_bytes());
        let record = AssetRecord {
            uuid,
            name,
            stacks,
            character_title_id,
            ship_skin_license_hex: None,
            capacity,
            benefactor_char_id,
        };
        let attrs = try_encode_asset_attributes(&record, false)
            .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))?;
        ledger.assets.insert(hex(&uuid), record);
        save_to_snap(s, &ledger)?;
        Ok((uuid, attrs))
    })?;
    pb::message("eve.assetholding.asset.api.SpawnResponse")
        .set("asset.uuid", uuid)
        .set_raw_message("attributes", attrs)
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

/// `HoldRequest { creator = 2, itemstack = 7 | ship_skin_license = 11 { license = 1 { skin = 1 { hex = 1 } }, capacity = 2 } }`.
fn hold(db: &WorldRepository, sde: &SdeRegistry, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> Result<GoogleAny, (u32, String)> {
    require_admin_role(ctx)?;
    let creator_cid = sub(msg, 2).and_then(|c| c.get(1)).and_then(as_u64).map(|u| u as u32).or_else(|| ctx.effective_character_id());
    let mut stacks = Vec::new();
    let mut ship_skin_license_hex = None;
    let capacity: Option<(u64, u64)>;
    let name: String;
    if let Some(skin_hp) = sub(msg, 11) {
        let skin_hex = sub(skin_hp, 1)
            .and_then(|u| sub(u, 1))
            .and_then(|s| match s.get(1) {
                Some(DynamicValue::String(h)) if !h.trim().is_empty() => Some(h.trim().to_string()),
                _ => None,
            })
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing ship_skin_license hex".to_string()))?;
        let cap = skin_hp.get(2).and_then(as_u64).unwrap_or(1).max(1);
        name = format!("skin_license:{skin_hex}");
        ship_skin_license_hex = Some(skin_hex);
        capacity = Some((cap, cap));
    } else if let Some(stack_hp) = sub(msg, 7) {
        let typed = sub(stack_hp, 1).unwrap_or(stack_hp);
        for st in repeated(typed, 1) {
            let type_id = sub(st, 1).and_then(|t| t.get(1)).and_then(as_u64).unwrap_or(0) as u32;
            let qty = st.get(2).and_then(as_u64).unwrap_or(0) as u32;
            if !sde.types.contains_key(&type_id) || qty == 0 {
                return Err((STATUS_BAD_REQUEST, format!("Invalid held item stack ({type_id}, {qty})")));
            }
            stacks.push((type_id, qty));
        }
        if stacks.is_empty() {
            return Err((STATUS_BAD_REQUEST, "Held itemstack requires at least one stack".to_string()));
        }
        let cap = stack_hp.get(7).and_then(as_u64).unwrap_or(1).max(1);
        name = format!("held_stack:{}", stacks[0].0);
        capacity = Some((cap, cap));
    } else {
        return Err((STATUS_BAD_REQUEST, "Unsupported HoldRequest unit".to_string()));
    }
    let (uuid, attrs) = db.try_with_mut_snapshot(|s| {
        let mut ledger = load_from_snap(s);
        if ledger.assets.len() >= MAX_LEDGER_ENTRIES {
            return Err((STATUS_BAD_REQUEST, "Asset ledger capacity reached".to_string()));
        }
        ledger.next_asset_seq += 1;
        let mut uuid = [0u8; 16];
        uuid[0..8].copy_from_slice(b"ASSETHLD");
        uuid[8..16].copy_from_slice(&ledger.next_asset_seq.to_be_bytes());
        let record = AssetRecord {
            uuid,
            name,
            stacks,
            character_title_id: None,
            ship_skin_license_hex,
            capacity,
            benefactor_char_id: creator_cid,
        };
        let attrs = try_encode_asset_attributes(&record, false)
            .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))?;
        ledger.assets.insert(hex(&uuid), record);
        save_to_snap(s, &ledger)?;
        Ok((uuid, attrs))
    })?;
    pb::message("eve.assetholding.asset.api.HoldResponse")
        .set("asset.uuid", uuid)
        .set_raw_message("attributes", attrs)
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

/// `CreateRequest { creator = 2, benefactor = 3, unit = 4, infinite = 5, finite = 6 }`.
fn create_asset(db: &WorldRepository, sde: &SdeRegistry, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> Result<GoogleAny, (u32, String)> {
    require_admin_role(ctx)?;
    let unit = sub(msg, 4).ok_or_else(|| (STATUS_BAD_REQUEST, "CreateRequest requires unit at field 4".to_string()))?;
    let mut stacks = Vec::new();
    let mut character_title_id = None;
    let mut ship_skin_license_hex = None;
    if let Some(st_u) = sub(unit, 8) {
        let st = sub(st_u, 1).or_else(|| repeated(st_u, 1).into_iter().next()).unwrap_or(st_u);
        let type_id = sub(st, 1).and_then(|t| t.get(1)).and_then(as_u64).unwrap_or(0) as u32;
        let qty = st.get(2).and_then(as_u64).unwrap_or(1).max(1) as u32;
        if !sde.types.contains_key(&type_id) {
            return Err((STATUS_BAD_REQUEST, format!("Invalid item type {type_id}")));
        }
        stacks.push((type_id, qty));
    } else if let Some(sk_u) = sub(unit, 10) {
        let hex_s = sub(sk_u, 1).and_then(|s| match s.get(1) {
            Some(DynamicValue::String(h)) if !h.trim().is_empty() => Some(h.trim().to_string()),
            _ => None,
        }).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing skin license hex".to_string()))?;
        ship_skin_license_hex = Some(hex_s);
    } else if let Some(t_u) = sub(unit, 12) {
        let tid = sub(t_u, 1).and_then(|t| match t.get(1) {
            Some(DynamicValue::Bytes(b)) => Some(super::quasar_cosmetics_drafts::extract_id_from_uuid_bytes(b)),
            Some(v) => as_u64(v),
            None => None,
        }).filter(|&v| v > 0).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing character title id".to_string()))?;
        character_title_id = Some(tid);
    } else {
        return Err((STATUS_BAD_REQUEST, "Unsupported CreateRequest unit".to_string()));
    }
    let capacity = msg.get(6).and_then(as_u64).filter(|&c| c > 0).map(|c| (c, c));
    let benefactor_char_id = ctx.effective_character_id();
    let uuid = db.try_with_mut_snapshot(|s| {
        let mut ledger = load_from_snap(s);
        if ledger.assets.len() >= MAX_LEDGER_ENTRIES {
            return Err((STATUS_BAD_REQUEST, "Asset ledger capacity reached".to_string()));
        }
        ledger.next_asset_seq += 1;
        let mut uuid = [0u8; 16];
        uuid[0..8].copy_from_slice(b"ASSETHLD");
        uuid[8..16].copy_from_slice(&ledger.next_asset_seq.to_be_bytes());
        ledger.assets.insert(hex(&uuid), AssetRecord {
            uuid,
            name: format!("created:{}", ledger.next_asset_seq),
            stacks,
            character_title_id,
            ship_skin_license_hex,
            capacity,
            benefactor_char_id,
        });
        save_to_snap(s, &ledger)?;
        Ok(uuid)
    })?;
    pb::message("eve.assetholding.asset.api.CreateResponse")
        .set("asset.uuid", uuid)
        .to_any()
        .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
}

/// GM: `DirectDeliveryRequest { entitlements = 2 [{ entitlement = 2, quantity = 10 }] }` grants
/// (or tops up) entitlements and notifies each holder with `GrantedNotice`.
fn direct_delivery(
    db: &WorldRepository,
    sde: &SdeRegistry,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
) -> Result<GoogleAny, (u32, String)> {
    require_admin_role(ctx)?;
    let entries = repeated(msg, 2);
    if entries.is_empty() {
        return Err((STATUS_BAD_REQUEST, "No entitlements to deliver".to_string()));
    }
    let granted = db.try_with_mut_snapshot(|s| {
        let mut ledger = load_from_snap(s);
        let mut granted = Vec::new();
        for e in &entries {
            let key = EntitlementKey::parse(sub(e, 2))?;
            let quantity = e.get(10).and_then(as_u64).unwrap_or(0);
            if quantity == 0 {
                return Err((STATUS_BAD_REQUEST, "Delivered quantity must be positive".to_string()));
            }
            if !s.characters.contains_key(&(key.holder as i64)) {
                return Err((STATUS_NOT_FOUND, format!("Character {} not found", key.holder)));
            }
            let k = key.key();
            if !ledger.entitlements.contains_key(&k) && ledger.entitlements.len() >= MAX_LEDGER_ENTRIES {
                return Err((STATUS_BAD_REQUEST, "Entitlement ledger capacity reached".to_string()));
            }
            let unredeemed_reserved: u64 = ledger
                .entitlements
                .values()
                .filter(|ent| ent.asset == key.asset)
                .map(|ent| ent.total.saturating_sub(ent.redeemed))
                .sum();
            let asset = ledger
                .assets
                .get(&hex(&key.asset))
                .cloned()
                .ok_or_else(|| (STATUS_NOT_FOUND, "Asset not found".to_string()))?;
            if let Some((_orig, rem)) = asset.capacity {
                if unredeemed_reserved.saturating_add(quantity) > rem {
                    return Err((STATUS_BAD_REQUEST, "Asset finite capacity exhausted".to_string()));
                }
            }
            let incoming_vol_m3 = asset_unit_volume_m3(sde, &asset) * (quantity as f64);
            check_holder_hangar_volume_in_snap(s, sde, &ledger, key.holder, incoming_vol_m3, true)?;
            let rec = ledger.entitlements.entry(k).or_insert_with(|| EntitlementRecord {
                holder: key.holder,
                asset: key.asset,
                group_name: key.group_name.clone(),
                group_uuid: key.group_uuid,
                total: 0,
                redeemed: 0,
            });
            rec.total = rec.total.saturating_add(quantity);
            granted.push((rec.clone(), quantity));
        }
        save_to_snap(s, &ledger)?;
        Ok(granted)
    })?;
    for (rec, quantity) in granted {
        if let Some(notice) = entitlement_notice(
            "eve_public.assetholding.entitlement.api.GrantedNotice",
            &rec,
            quantity,
        ) {
            queue_notice(
                queued_notices,
                NoticeScope::Character(rec.holder),
                notice,
                ctx.now_unix(),
            );
        }
    }
    Ok(any("eve.assetholding.entitlement.api.DirectDeliveryResponse", Vec::new()))
}

/// Holder-or-admin lookup of an entitlement by its identifier.
fn owned_entitlement(ledger: &EntitlementLedger, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage, allow_admin: bool) -> Result<(String, EntitlementRecord), (u32, String)> {
    let is_admin = allow_admin && require_admin_role(ctx).is_ok();
    let key = EntitlementKey::parse(sub(msg, 1))?;
    if !is_admin {
        let cid = ctx.effective_character_id().ok_or_else(|| (STATUS_FORBIDDEN, "Active character required".to_string()))?;
        if key.holder != cid {
            return Err((STATUS_FORBIDDEN, "Entitlement belongs to another character".to_string()));
        }
    }
    let k = key.key();
    let rec = ledger.entitlements.get(&k).cloned().ok_or_else(|| (STATUS_NOT_FOUND, "Entitlement not found".to_string()))?;
    Ok((k, rec))
}

/// `GetResponse { entitlement = 1|2 (Attributes { quantity = 1 { total = 1, redeemed = 2 } }) }`.
fn get(db: &WorldRepository, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage, is_public: bool) -> Result<GoogleAny, (u32, String)> {
    let (_, rec) = owned_entitlement(&load(db), ctx, msg, !is_public)?;
    if !is_public {
        pb::message("eve.assetholding.entitlement.api.GetResponse")
            .set("entitlement.quantity.total", rec.total)
            .set("entitlement.quantity.redeemed", rec.redeemed)
            .set("entitlement.no_last_modified_timestamp", true)
            .to_any()
            .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
    } else {
        pb::message("eve_public.assetholding.entitlement.api.GetResponse")
            .set("entitlement.quantity.total", rec.total)
            .set("entitlement.quantity.redeemed", rec.redeemed)
            .to_any()
            .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
    }
}

/// Redeems every outstanding unit: materializes the asset's item stacks (× units) in the holder's
/// current station hangar (home station when in space) and publishes `RedeemedNotice`.
fn redeem(
    db: &WorldRepository,
    sde: &SdeRegistry,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    is_public: bool,
    require_admin: bool,
) -> Result<GoogleAny, (u32, String)> {
    if require_admin {
        require_admin_role(ctx)?;
    }
    let now_unix = ctx.now_unix();
    let (notices, redeemed_any_skin) = db.try_with_mut_snapshot(|s| {
        let mut ledger = load_from_snap(s);
        let (key, rec) = owned_entitlement(&ledger, ctx, msg, require_admin || !is_public)?;
        let mut notices = Vec::new();
        let redeemed_skin =
            redeem_record_in_snap(s, sde, &mut ledger, now_unix, &key, rec, &mut notices)?;
        save_to_snap(s, &ledger)?;
        Ok((notices, redeemed_skin))
    })?;
    if redeemed_any_skin {
        sync_live_skinr_states(db);
    }
    for (holder, notice) in notices {
        queue_notice(queued_notices, NoticeScope::Character(holder), notice, now_unix);
    }
    let rsp_type = if require_admin {
        "eve.assetholding.entitlement.api.admin.RedeemResponse"
    } else if is_public {
        "eve_public.assetholding.entitlement.api.RedeemResponse"
    } else {
        "eve.assetholding.entitlement.api.RedeemResponse"
    };
    Ok(any(rsp_type, Vec::new()))
}

fn materialize_redeemed_skin_license_in_snap(
    s: &mut WorldStateSnapshot,
    character_id: u32,
    skin_hex: &str,
    units: u64,
    now_unix: u64,
) -> Result<(ThirdPartySkinLicense, Option<ThirdPartySkinLicense>), (u32, String)> {
    let mut data = s
        .quasar_state_blobs
        .get(SKINR_BLOB_KEY)
        .and_then(|j| serde_json::from_str::<SkinrCosmeticsData>(j).ok())
        .unwrap_or_default();
    data.skins
        .entry(skin_hex.to_string())
        .or_insert_with(|| SkinDesignRecord {
            skin_hex: skin_hex.to_string(),
            name: format!("Custom SKIN {skin_hex}"),
            line_name: "Paragon Custom Line".into(),
            creator_id: character_id,
            ship_type_id: 587,
            pattern_blend_mode: 1,
            slots: Vec::new(),
            tier_level: 1,
            first_sequenced_unix: Some(now_unix),
        });
    let key = SkinrCosmeticsState::skin_lic_key(character_id, skin_hex);
    let (lic, prev) = if let Some(existing) = data.skin_licenses.get_mut(&key) {
        let prev = existing.clone();
        existing.unactivated = existing.unactivated.saturating_add(units);
        if existing.first_acquired_unix == 0 {
            existing.first_acquired_unix = now_unix;
        }
        (existing.clone(), Some(prev))
    } else {
        let lic = ThirdPartySkinLicense {
            character_id,
            skin_hex: skin_hex.to_string(),
            activated: false,
            unactivated: units,
            escrowed: 0,
            first_acquired_unix: now_unix,
        };
        data.skin_licenses.insert(key, lic.clone());
        (lic, None)
    };
    let json = serde_json::to_string(&data)
        .map_err(|e| (STATUS_BAD_REQUEST, format!("Failed to serialize SKINR state: {e}")))?;
    s.quasar_state_blobs.insert(SKINR_BLOB_KEY.into(), json);
    Ok((lic, prev))
}

fn redeem_record_in_snap(
    s: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    ledger: &mut EntitlementLedger,
    now_unix: u64,
    key: &str,
    rec: EntitlementRecord,
    notices: &mut Vec<(u32, GoogleAny)>,
) -> Result<bool, (u32, String)> {
    let units = rec.total.saturating_sub(rec.redeemed);
    if units == 0 {
        return Err((STATUS_BAD_REQUEST, "Entitlement has nothing left to redeem".to_string()));
    }
    let asset_key = hex(&rec.asset);
    let mut asset = ledger
        .assets
        .get(&asset_key)
        .cloned()
        .ok_or_else(|| (STATUS_NOT_FOUND, "Asset not found".to_string()))?;
    for (_type_id, qty) in &asset.stacks {
        let _ = i32::try_from((*qty as u64).saturating_mul(units))
            .map_err(|_| (STATUS_BAD_REQUEST, "Quantity overflow".to_string()))?;
    }
    let incoming_vol_m3 = asset_unit_volume_m3(sde, &asset) * (units as f64);
    check_holder_hangar_volume_in_snap(s, sde, ledger, rec.holder, incoming_vol_m3, false)?;
    let mut cap_claimed: Option<(u64, u64)> = None;
    if let Some((orig, rem)) = asset.capacity {
        if rem < units {
            return Err((STATUS_BAD_REQUEST, "Asset finite capacity exhausted".to_string()));
        }
        let new_rem = rem - units;
        asset.capacity = Some((orig, new_rem));
        cap_claimed = Some((rem, new_rem));
    }
    let holder = rec.holder as i64;
    let ch = s
        .characters
        .get(&holder)
        .ok_or_else(|| (STATUS_NOT_FOUND, "Character not found".to_string()))?;
    let location = ch.station_id.or(ch.structure_id).unwrap_or(ch.home_station_id);
    for (type_id, qty) in &asset.stacks {
        let quantity = i32::try_from((*qty as u64).saturating_mul(units))
            .map_err(|_| (STATUS_BAD_REQUEST, "Quantity overflow".to_string()))?;
        s.next_entity_id += 1;
        let item_id = s.next_entity_id;
        s.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id: *type_id,
                owner_id: holder,
                location_id: location,
                flag: InventoryFlag::Hangar,
                quantity,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    }
    let mut updated = rec;
    updated.redeemed = updated.total;
    ledger.assets.insert(asset_key, asset.clone());
    ledger.entitlements.insert(key.to_string(), updated.clone());
    if let Some((prev_rem, cur_rem)) = cap_claimed {
        match pb::message("eve_public.assetholding.asset.api.FiniteCapacityClaimedNotice")
            .set("asset.uuid", asset.uuid)
            .set("previous_remaining", prev_rem)
            .set("current_remaining", cur_rem)
            .to_any()
        {
            Ok(notice) => notices.push((updated.holder, notice)),
            Err(e) => tracing::warn!(error = %e, holder = updated.holder, "Failed to encode FiniteCapacityClaimedNotice"),
        }
    }
    if let Some(tid) = asset.character_title_id {
        match pb::message("eve_public.cosmetic.character.title.api.GrantedNotice")
            .set("title.uuid", super::quasar_cosmetics_drafts::id_to_uuid_bytes(tid))
            .to_any()
        {
            Ok(notice) => notices.push((updated.holder, notice)),
            Err(e) => tracing::warn!(error = %e, holder = updated.holder, "Failed to encode GrantedNotice"),
        }
    }
    let mut redeemed_skin = false;
    if let Some(ref skin_hex) = asset.ship_skin_license_hex {
        let (lic, prev) = materialize_redeemed_skin_license_in_snap(
            s,
            updated.holder,
            skin_hex,
            units,
            now_unix,
        )?;
        redeemed_skin = true;
        let notice_type = if prev.is_some() {
            "eve_public.cosmetic.ship.skin.thirdparty.license.api.UpdatedNotice"
        } else {
            "eve_public.cosmetic.ship.skin.thirdparty.license.api.AddedNotice"
        };
        let mut msg = pb::message(notice_type)
            .set("id.character.sequential", updated.holder)
            .set("id.skin.hex", skin_hex)
            .set("attributes.activated", lic.activated)
            .set("attributes.unactivated", lic.unactivated)
            .set("attributes.escrowed", lic.escrowed);
        if let Some(prev_lic) = prev {
            msg = msg
                .set("previous_attributes.activated", prev_lic.activated)
                .set("previous_attributes.unactivated", prev_lic.unactivated)
                .set("previous_attributes.escrowed", prev_lic.escrowed);
        }
        match msg.to_any() {
            Ok(notice) => notices.push((updated.holder, notice)),
            Err(e) => tracing::warn!(error = %e, notice_type, holder = updated.holder, "Failed to encode skin license notice"),
        }
    }
    if let Some(notice) = entitlement_notice(
        "eve_public.assetholding.entitlement.api.RedeemedNotice",
        &updated,
        units,
    ) {
        notices.push((updated.holder, notice));
    }
    Ok(redeemed_skin)
}

const REDEEMED_SKIN_GEN_SLOT_KEY: &str = "quasar_redeemed_skin_generation";

#[derive(Default)]
struct RedeemedSkinGenState(std::sync::atomic::AtomicU64);

pub(crate) fn redeemed_skin_generation(db: &WorldRepository) -> u64 {
    db.get_transient_runtime_slot::<RedeemedSkinGenState>(REDEEMED_SKIN_GEN_SLOT_KEY)
        .flatten()
        .map(|s| s.0.load(std::sync::atomic::Ordering::Acquire))
        .unwrap_or(0)
}

pub(crate) fn sync_live_skinr_states(db: &WorldRepository) {
    let slot = db.get_or_init_transient_runtime_slot(
        REDEEMED_SKIN_GEN_SLOT_KEY,
        RedeemedSkinGenState::default,
    );
    slot.0.fetch_add(1, std::sync::atomic::Ordering::Release);
}

fn delete_or_expire(
    db: &WorldRepository,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    rsp_type: &str,
    require_admin: bool,
) -> Result<GoogleAny, (u32, String)> {
    if require_admin {
        require_admin_role(ctx)?;
    }
    let rec = db.try_with_mut_snapshot(|s| {
        let mut ledger = load_from_snap(s);
        let (key, rec) = owned_entitlement(&ledger, ctx, msg, true)?;
        if !require_admin && require_admin_role(ctx).is_err() && rec.redeemed > 0 {
            return Err((
                STATUS_FORBIDDEN,
                "Cannot delete an already-redeemed entitlement without admin role".to_string(),
            ));
        }
        ledger.entitlements.remove(&key);
        save_to_snap(s, &ledger)?;
        Ok(rec)
    })?;
    match pb::message("eve_public.assetholding.asset.api.DeletedNotice")
        .set("asset.uuid", rec.asset)
        .to_any()
    {
        Ok(notice) => queue_notice(
            queued_notices,
            NoticeScope::Character(rec.holder),
            notice,
            ctx.now_unix(),
        ),
        Err(e) => tracing::warn!(error = %e, holder = rec.holder, "Failed to encode DeletedNotice"),
    }
    Ok(any(rsp_type, Vec::new()))
}

fn auto_redeem(
    db: &WorldRepository,
    sde: &SdeRegistry,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    rsp_type: &str,
) -> Result<GoogleAny, (u32, String)> {
    require_admin_role(ctx)?;
    let target_key = EntitlementKey::parse(sub(msg, 1)).ok().map(|k| k.key());
    let target_holder = sub(msg, 1)
        .and_then(|h| sub(h, 1).and_then(|c| c.get(1)).or_else(|| h.get(1)))
        .and_then(as_u64)
        .or_else(|| msg.get(1).and_then(as_u64))
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let target_asset = sub(msg, 2).and_then(|a| match a.get(1) {
        Some(DynamicValue::Bytes(b)) if b.len() == 16 => Some(hex(b)),
        _ => None,
    });
    let now_unix = ctx.now_unix();
    let (notices, redeemed_any_skin) = db.try_with_mut_snapshot(|s| {
        let mut ledger = load_from_snap(s);
        let pending: Vec<(String, EntitlementRecord)> = ledger
            .entitlements
            .iter()
            .filter(|(k, r)| {
                r.total > r.redeemed
                    && target_key.as_ref().is_none_or(|tk| *k == tk)
                    && (target_key.is_some() || target_holder.is_none_or(|th| r.holder == th))
                    && (target_key.is_some()
                        || target_asset.as_ref().is_none_or(|ta| &hex(&r.asset) == ta))
            })
            .map(|(k, r)| (k.clone(), r.clone()))
            .collect();
        let mut notices = Vec::new();
        let mut redeemed_any_skin = false;
        for (k, rec) in pending {
            if let Ok(skin) =
                redeem_record_in_snap(s, sde, &mut ledger, now_unix, &k, rec, &mut notices)
            {
                redeemed_any_skin |= skin;
            }
        }
        save_to_snap(s, &ledger)?;
        Ok((notices, redeemed_any_skin))
    })?;
    if redeemed_any_skin {
        sync_live_skinr_states(db);
    }
    for (holder, notice) in notices {
        queue_notice(queued_notices, NoticeScope::Character(holder), notice, now_unix);
    }
    Ok(any(rsp_type, Vec::new()))
}

fn redeliver_stale(
    db: &WorldRepository,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
) -> Result<GoogleAny, (u32, String)> {
    require_admin_role(ctx)?;
    let target_holder = sub(msg, 1)
        .and_then(|h| sub(h, 1).and_then(|c| c.get(1)).or_else(|| h.get(1)))
        .and_then(as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0);
    let ledger = load(db);
    for rec in ledger.entitlements.values() {
        let rem = rec.total.saturating_sub(rec.redeemed);
        if rem > 0 && target_holder.is_none_or(|th| rec.holder == th) {
            if let Some(notice) = entitlement_notice(
                "eve_public.assetholding.entitlement.api.GrantedNotice",
                rec,
                rem,
            ) {
                queue_notice(
                    queued_notices,
                    NoticeScope::Character(rec.holder),
                    notice,
                    ctx.now_unix(),
                );
            }
        }
    }
    Ok(any("eve.assetholding.entitlement.api.admin.RedeliverStaleEntitlementsResponse", Vec::new()))
}

#[cfg(test)]
#[path = "quasar_entitlement_ledger_tests.rs"]
mod quasar_entitlement_ledger_tests;

