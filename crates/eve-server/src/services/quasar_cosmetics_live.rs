//! `quasar_cosmetics_live` — state-backed V24.01 Quasar handlers for ship logos, ship SKIN state,
//! corporation palettes and Upwell structure paintwork licenses (`Q-9`).
//!
//! Wire layouts follow the client's generated descriptors:
//! - `eve_public.cosmetic.ship.logo` (`DisplayRequest` / `ClearRequest`, consumed by
//!   `cosmetics/client/messengers/cosmetics/ship/shipEmblemsRequestMessenger.pyj`);
//! - `eve_public.cosmetic.ship.api` (`GetRequest`, `GetAllInBubbleRequest`, `SetNotice`,
//!   `SetAllInBubbleNotice`, consumed by `shipSkinStateRequestMessenger.pyj` / `shipSkinStateNoticeMessenger.pyj`);
//! - `eve_public.cosmetic.corporation.palette.api` (`GetRequest`, `GetOwnRequest`, `SetRequest`,
//!   `CanEditRequest`, consumed by `corporation/client/colors/corpColorsRequestMessenger.pyj`);
//! - `eve_public.cosmetic.structure.paintwork.api` and `...paintwork.license.api[.admin]`
//!   (consumed by `cosmetics/client/messengers/cosmetics/structures/*` and
//!   `cosmetics/client/messengers/entitlements/corporation/structure/requestMessenger.pyj`).
//!
//! Ship SKIN state is read from the authoritative `applied_ship_skins` table written by
//! `shipCosmeticsMgr.ApplySkinToShip`; logos, palettes and paintwork licenses persist in
//! `WorldStateSnapshot::quasar_state_blobs["quasar_cosmetics_live"]`.

#![forbid(unsafe_code)]

use super::quasar_auth_user::read_identity_store;
use crate::quasar_gateway::{
    require_admin_role, MachoNotifyDbSink, MachoNotifySink, NoticeScope, PublicGatewayRouter,
    STATUS_BAD_REQUEST, STATUS_FORBIDDEN, STATUS_NOT_FOUND,
};
use crate::router::NotificationTarget;
use eve_db::lock_rank::{AnyRwLock, RankedRwLock, RANK_LEAF};
use eve_db::{WorldRepository, WorldStateSnapshot};
use eve_proto::pb::{self, ProtoBuilder};
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, DynamicValue, GoogleAny, GoogleDuration,
    GoogleTimestamp,
};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

const BLOB_KEY: &str = "quasar_cosmetics_live";
/// `corpRoleBrandManager` (V24 client `eve/common/lib/appConst.pyj`: 34359738368 = 1 << 35).
pub const CORP_ROLE_BRAND_MANAGER: u64 = eve_db::corp_roles::ROLE_BRAND_MANAGER;
/// SDE category of ships (`invCategories.categoryID` 6).
const CATEGORY_SHIP: u32 = 6;

type HandlerResult = Result<GoogleAny, (u32, String)>;

/// Corporation palette (`eve_public.cosmetic.corporation.palette.Attributes`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PaletteRecord {
    pub main: [u32; 3],
    pub secondary: Option<[u32; 3]>,
    pub tertiary: Option<[u32; 3]>,
    pub last_modifier: u32,
    pub last_modified_unix: u64,
}

/// An issued structure paintwork license; while it exists it is the structure's paintwork.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PaintworkLicense {
    pub uuid: [u8; 16],
    pub corporation_id: u32,
    pub activator_id: u32,
    pub issued_unix: u64,
    pub duration_secs: u64,
    pub structure_id: u64,
    pub solar_system_id: u32,
    /// SlotConfiguration fields 1..=7 (first..fourth, primary, secondary, detailing); `None` = empty.
    pub slots: [Option<u32>; 7],
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CosmeticsLiveData {
    /// ship item id -> logo slot index -> kind (1 = alliance, 2 = corporation).
    pub ship_logos: HashMap<u64, BTreeMap<i32, u8>>,
    pub palettes: HashMap<u32, PaletteRecord>,
    /// license uuid (hex) -> license.
    pub paint_licenses: HashMap<String, PaintworkLicense>,
    pub next_license_seq: u64,
}

const LIVE_COSMETICS_SLOT_KEY: &str = "quasar_cosmetics_live_runtime";

#[derive(Default)]
struct CosmeticsLiveRepoRuntime {
    revoked_logo_gen: std::sync::atomic::AtomicU64,
    live_states: std::sync::Mutex<Vec<std::sync::Weak<CosmeticsLiveState>>>,
}

fn live_cosmetics_runtime(db: &WorldRepository) -> Arc<CosmeticsLiveRepoRuntime> {
    db.get_or_init_transient_runtime_slot(
        LIVE_COSMETICS_SLOT_KEY,
        CosmeticsLiveRepoRuntime::default,
    )
}

pub(super) fn register_live_cosmetics_state_for_db(
    db: &WorldRepository,
    state: &Arc<CosmeticsLiveState>,
) {
    let weak = Arc::downgrade(state);
    let runtime = live_cosmetics_runtime(db);
    let mut list = runtime
        .live_states
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    list.retain(|w| w.strong_count() > 0);
    if !list.iter().any(|w| std::sync::Weak::ptr_eq(w, &weak)) {
        list.push(weak);
    }
}

pub struct CosmeticsLiveState {
    db: Arc<WorldRepository>,
    sde: Arc<SdeRegistry>,
    macho_sink: Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    macho_db_sink: Arc<RankedRwLock<Option<MachoNotifyDbSink>, RANK_LEAF>>,
    paired_legacy_macho_sink: Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    pub data: Arc<RwLock<CosmeticsLiveData>>,
    repo_runtime: Arc<CosmeticsLiveRepoRuntime>,
    last_logo_gen: Arc<std::sync::atomic::AtomicU64>,
    last_logo_gens: Arc<std::sync::Mutex<Vec<(std::sync::Weak<CosmeticsLiveRepoRuntime>, u64)>>>,
}

impl CosmeticsLiveState {
    pub fn load(db: Arc<WorldRepository>, sde: Arc<SdeRegistry>) -> Arc<Self> {
        Self::load_with_sink(db, sde, Arc::new(RankedRwLock::new(None)))
    }

    pub fn load_with_sink(
        db: Arc<WorldRepository>,
        sde: Arc<SdeRegistry>,
        macho_sink: Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    ) -> Arc<Self> {
        Self::load_with_sinks(
            db,
            sde,
            macho_sink,
            Arc::new(RankedRwLock::new(None)),
            Arc::new(RankedRwLock::new(None)),
        )
    }

    pub fn load_with_sinks(
        db: Arc<WorldRepository>,
        sde: Arc<SdeRegistry>,
        macho_sink: Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
        macho_db_sink: Arc<RankedRwLock<Option<MachoNotifyDbSink>, RANK_LEAF>>,
        paired_legacy_macho_sink: Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    ) -> Arc<Self> {
        let repo_runtime = live_cosmetics_runtime(&db);
        let cur_gen = repo_runtime
            .revoked_logo_gen
            .load(std::sync::atomic::Ordering::Acquire);
        let data = db.with_snapshot(|s| {
            s.quasar_state_blobs.get(BLOB_KEY).and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default()
        });
        let state = Arc::new(Self {
            db,
            sde,
            macho_sink,
            macho_db_sink,
            paired_legacy_macho_sink,
            data: Arc::new(RwLock::new(data)),
            repo_runtime: Arc::clone(&repo_runtime),
            last_logo_gen: Arc::new(std::sync::atomic::AtomicU64::new(cur_gen)),
            last_logo_gens: Arc::new(std::sync::Mutex::new(vec![(
                Arc::downgrade(&repo_runtime),
                cur_gen,
            )])),
        });
        register_live_cosmetics_state_for_db(&state.db, &state);
        state
    }

    fn record_logo_gen(&self, rt: &Arc<CosmeticsLiveRepoRuntime>, gen: u64) {
        let mut gens = self.last_logo_gens.lock().unwrap_or_else(|e| e.into_inner());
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

    fn recorded_logo_gen(&self, rt: &Arc<CosmeticsLiveRepoRuntime>) -> u64 {
        let mut gens = self.last_logo_gens.lock().unwrap_or_else(|e| e.into_inner());
        gens.retain(|(w, _)| w.strong_count() > 0);
        gens.iter()
            .find_map(|(w, g)| {
                w.upgrade()
                    .filter(|r| Arc::ptr_eq(r, rt))
                    .map(|_| *g)
            })
            .unwrap_or(0)
    }

    pub fn with_db(&self, db: Arc<WorldRepository>) -> Self {
        let repo_runtime = live_cosmetics_runtime(&db);
        let recorded = self.recorded_logo_gen(&repo_runtime);
        Self {
            db,
            sde: Arc::clone(&self.sde),
            macho_sink: Arc::clone(&self.macho_sink),
            macho_db_sink: Arc::clone(&self.macho_db_sink),
            paired_legacy_macho_sink: Arc::clone(&self.paired_legacy_macho_sink),
            data: Arc::clone(&self.data),
            repo_runtime,
            last_logo_gen: Arc::new(std::sync::atomic::AtomicU64::new(recorded)),
            last_logo_gens: Arc::clone(&self.last_logo_gens),
        }
    }

    fn reload_ship_logos_from_repo(&self, db: &WorldRepository) {
        let rt = live_cosmetics_runtime(db);
        let cur_gen = rt
            .revoked_logo_gen
            .load(std::sync::atomic::Ordering::Acquire);
        let saved_logos = db.with_snapshot(|s| {
            s.quasar_state_blobs
                .get(BLOB_KEY)
                .and_then(|j| serde_json::from_str::<CosmeticsLiveData>(j).ok())
                .map(|d| d.ship_logos)
        });
        self.data.write().unwrap_or_else(|e| e.into_inner()).ship_logos =
            saved_logos.unwrap_or_default();
        self.record_logo_gen(&rt, cur_gen);
        if Arc::ptr_eq(&rt, &self.repo_runtime) {
            self.last_logo_gen
                .store(cur_gen, std::sync::atomic::Ordering::Release);
        }
    }

    fn reload_ship_logos_from_db(&self) {
        self.reload_ship_logos_from_repo(&self.db);
    }

    fn sync_ship_logos_if_revoked(&self) {
        let cur_gen = self
            .repo_runtime
            .revoked_logo_gen
            .load(std::sync::atomic::Ordering::Acquire);
        let recorded = self.recorded_logo_gen(&self.repo_runtime);
        if recorded != cur_gen {
            self.reload_ship_logos_from_repo(&self.db);
        }
    }

    fn save(&self) {
        if self.db.is_write_locked_by_current_thread() {
            return;
        }
        self.sync_ship_logos_if_revoked();
        let json = serde_json::to_string(&*self.data.read().unwrap_or_else(|e| e.into_inner()));
        if let Ok(json) = json {
            self.db.with_mut_snapshot(|s| {
                s.quasar_state_blobs.insert(BLOB_KEY.into(), json);
            });
        }
    }

    pub fn rehydrate_from_db(&self) {
        let cur_gen = self
            .repo_runtime
            .revoked_logo_gen
            .load(std::sync::atomic::Ordering::Acquire);
        let data: CosmeticsLiveData = self.db.with_snapshot(|s| {
            s.quasar_state_blobs
                .get(BLOB_KEY)
                .and_then(|j| serde_json::from_str(j).ok())
                .unwrap_or_default()
        });
        *self.data.write().unwrap_or_else(|e| e.into_inner()) = data;
        self.record_logo_gen(&self.repo_runtime, cur_gen);
        self.last_logo_gen
            .store(cur_gen, std::sync::atomic::Ordering::Release);
    }
}

/// Maps persisted protobuf `logo_kind` (`1 = alliance`, `2 = corporation`) to client FSD
/// `cosmeticType` (`1 = Corporation Emblem`, `2 = Alliance Emblem` in `shipcosmeticlicenses.fsdbinary`).
pub fn logo_kind_to_fsd_cosmetic_type(kind: u8) -> i64 {
    match kind {
        2 => 1,
        1 => 2,
        other => i64::from(other),
    }
}

/// Builds the `shipCosmeticsMgr.GetEnabledCosmetics(ship_id)` `PyRep::Dict` from persisted `ship_logos`,
/// verifying that the ship's current owner still holds the emblem entitlement for the hull type
/// (and alliance membership for alliance emblems).
pub fn enabled_cosmetics_dict_from_snapshot(snap: &WorldStateSnapshot, ship_id: u64) -> PyRep {
    let Some(item) = snap.items.get(&(ship_id as i64)) else {
        return PyRep::Dict(Vec::new());
    };
    let Some(owner_u64) = u64::try_from(item.owner_id).ok().filter(|&id| id > 0) else {
        return PyRep::Dict(Vec::new());
    };
    let ship_tid = u64::from(item.type_id);
    let id_store = super::quasar_auth_user::load_identity_store_from_snap(snap);
    let has_corp_logo = id_store
        .char_corp_logo_ships
        .get(&owner_u64)
        .is_some_and(|v| v.contains(&ship_tid));
    let in_alliance = snap
        .characters
        .get(&item.owner_id)
        .is_some_and(|c| c.alliance_id.is_some());
    let has_alliance_logo = in_alliance
        && id_store
            .char_alliance_logo_ships
            .get(&owner_u64)
            .is_some_and(|v| v.contains(&ship_tid));
    let entries = snap
        .quasar_state_blobs
        .get(BLOB_KEY)
        .and_then(|s| serde_json::from_str::<CosmeticsLiveData>(s).ok())
        .and_then(|d| d.ship_logos.get(&ship_id).cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|&(_, kind)| match kind {
            1 => has_alliance_logo,
            2 => has_corp_logo,
            _ => false,
        })
        .map(|(slot, kind)| (PyRep::Integer(i64::from(slot)), PyRep::Integer(logo_kind_to_fsd_cosmetic_type(kind))))
        .collect();
    PyRep::Dict(entries)
}

/// Wires `ServerContext`'s MachoNet notification queue into `PublicGatewayRouter` so Quasar
/// cosmetic handlers can broadcast `OnShipCosmeticChanged` and `OnShipCosmeticsChanged`.
pub fn install_macho_notify_sink(ctx: &crate::router::ServerContext) {
    let db_w = ctx.db.downgrade();
    let pend_w = Arc::downgrade(&ctx.pending_notifications);
    let ntx = ctx.notify_tx.clone();
    let db_sink: MachoNotifyDbSink = Arc::new(move |db, target, event, id_type, args| {
        let Some(pend) = pend_w.upgrade() else {
            return;
        };
        let scope = crate::router::cache_notifications::dispatch_scope_from_db(db);
        let recipients: Vec<(i64, Option<u64>)> = db.with_snapshot(|snap| {
            let mut out = Vec::new();
            let is_online = |cid: i64, uid: u64| {
                db.get_online_session(uid).is_some_and(|os| os.character_id == Some(cid))
            };
            match &target {
                NotificationTarget::Character(cid) => {
                    if let Some(c) = snap.characters.get(cid) {
                        if is_online(c.character_id, c.user_id) {
                            out.push((*cid, Some(c.user_id)));
                        }
                    }
                }
                NotificationTarget::SolarSystem(sys_id) => {
                    for c in snap.characters.values() {
                        if c.solar_system_id == *sys_id && is_online(c.character_id, c.user_id) {
                            out.push((c.character_id, Some(c.user_id)));
                        }
                    }
                }
                _ => {}
            }
            out.sort_by_key(|(cid, _)| *cid);
            out.dedup_by_key(|(cid, _)| *cid);
            out
        });
        let now_ft = (db.clock().now_unix_secs() as i64 + 11_644_473_600) * 10_000_000;
        let mut unstaged = Vec::new();
        for (cid, uid) in recipients {
            let Some(notif) = crate::router::notify_registry::build_pending_registered_notification(
                db.next_notification_seq_id(),
                cid,
                uid,
                event,
                id_type,
                args.clone(),
                now_ft,
            ) else {
                continue;
            };
            if !crate::router::cache_notifications::try_stage_dispatch_notification(
                scope,
                Some(&*pend),
                Some(&ntx),
                &notif,
                Some(512),
            ) {
                unstaged.push((cid, notif));
            }
        }
        if !unstaged.is_empty() {
            let mut queues = pend.write().unwrap_or_else(|e| e.into_inner());
            for (cid, notif) in unstaged {
                let q = queues.entry(cid).or_default();
                if q.len() >= 512 {
                    q.remove(0);
                }
                q.push(notif.clone());
                let _ = ntx.send((cid, notif));
            }
        }
    });
    let db_sink_legacy = Arc::clone(&db_sink);
    let sink: MachoNotifySink = Arc::new(move |target, event, id_type, args| {
        let Some(db) = db_w.upgrade() else {
            return;
        };
        db_sink_legacy(&db, target, event, id_type, args);
    });
    *ctx.quasar_gateway.macho_notify_db_sink.write().unwrap_or_else(|e| e.into_inner()) = Some(db_sink);
    *ctx.quasar_gateway.macho_notify_sink.write().unwrap_or_else(|e| e.into_inner()) =
        Some(Arc::clone(&sink));
    *ctx.quasar_gateway
        .paired_legacy_macho_notify_sink
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some(sink);
    crate::router::dispatch::register_dispatch_milestone_hook(
        &ctx.db,
        super::campaigns_and_milestones::playtime::pause_milestone_playtime,
    );
}

fn ship_logo_macho_notification_info(
    db: &WorldRepository,
    ship_id: u64,
) -> Option<(NotificationTarget, &'static str, PyRep)> {
    db.with_snapshot(|s| {
        let owner = s.items.get(&(ship_id as i64)).map(|i| i.owner_id)?;
        let ch = s.characters.get(&owner);
        let in_space_sys = ch
            .filter(|c| c.active_ship_id == ship_id as i64 && c.station_id.is_none() && c.structure_id.is_none())
            .map(|c| c.solar_system_id);
        let dict = enabled_cosmetics_dict_from_snapshot(s, ship_id);
        let (target, id_type) = match in_space_sys {
            Some(sys) => (NotificationTarget::SolarSystem(sys), "solarsystemid"),
            None => (NotificationTarget::Character(owner), "charid"),
        };
        Some((target, id_type, dict))
    })
}

pub fn emit_ship_logo_macho_notifications(
    sink_lock: &dyn AnyRwLock<Option<MachoNotifySink>>,
    db: &WorldRepository,
    ship_id: u64,
    slot_index: i32,
    cosmetic_val: PyRep,
) {
    let Some(sink) = sink_lock.read().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    if let Some((target, id_type, dict)) = ship_logo_macho_notification_info(db, ship_id) {
        sink(
            target.clone(),
            "OnShipCosmeticChanged",
            id_type,
            vec![PyRep::Integer(ship_id as i64), PyRep::Integer(i64::from(slot_index)), cosmetic_val],
        );
        sink(
            target,
            "OnShipCosmeticsChanged",
            id_type,
            vec![PyRep::Integer(ship_id as i64), dict],
        );
    }
}

pub fn emit_ship_logo_macho_notifications_with_db(
    db_sink_lock: &Arc<RankedRwLock<Option<MachoNotifyDbSink>, RANK_LEAF>>,
    legacy_sink_lock: &Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    paired_legacy_lock: &Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    db: &Arc<WorldRepository>,
    ship_id: u64,
    slot_index: i32,
    cosmetic_val: PyRep,
) {
    let has_sink = db_sink_lock.read().unwrap_or_else(|e| e.into_inner()).is_some()
        || legacy_sink_lock.read().unwrap_or_else(|e| e.into_inner()).is_some();
    if !has_sink {
        return;
    }
    if let Some((target, id_type, dict)) = ship_logo_macho_notification_info(db, ship_id) {
        crate::quasar_gateway::emit_macho_notification_with_db(
            db_sink_lock,
            legacy_sink_lock,
            paired_legacy_lock,
            db,
            target.clone(),
            "OnShipCosmeticChanged",
            id_type,
            vec![PyRep::Integer(ship_id as i64), PyRep::Integer(i64::from(slot_index)), cosmetic_val],
        );
        crate::quasar_gateway::emit_macho_notification_with_db(
            db_sink_lock,
            legacy_sink_lock,
            paired_legacy_lock,
            db,
            target,
            "OnShipCosmeticsChanged",
            id_type,
            vec![PyRep::Integer(ship_id as i64), dict],
        );
    }
}

fn prune_revoked_logo_entitlement_slots(
    db: &WorldRepository,
    target_cid: u64,
    ship_type_id: u32,
    is_alliance: bool,
) -> Vec<(u64, i32)> {
    let target_kind: u8 = if is_alliance { 1 } else { 2 };
    let cleared_slots: Vec<(u64, i32)> = db.with_mut_snapshot(|s| {
        let owned_ships: Vec<u64> = s
            .items
            .values()
            .filter(|i| i.owner_id == target_cid as i64 && i.type_id == ship_type_id)
            .map(|i| i.item_id.max(0) as u64)
            .collect();
        if owned_ships.is_empty() {
            return Vec::new();
        }
        let mut data: CosmeticsLiveData = s
            .quasar_state_blobs
            .get(BLOB_KEY)
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default();
        let mut removed = Vec::new();
        for sid in owned_ships {
            if let Some(slots) = data.ship_logos.get_mut(&sid) {
                let to_drop: Vec<i32> = slots
                    .iter()
                    .filter(|(_, &k)| k == target_kind)
                    .map(|(&idx, _)| idx)
                    .collect();
                for idx in to_drop {
                    slots.remove(&idx);
                    removed.push((sid, idx));
                }
                if slots.is_empty() {
                    data.ship_logos.remove(&sid);
                }
            }
        }
        if !removed.is_empty() {
            if let Ok(json) = serde_json::to_string(&data) {
                s.quasar_state_blobs.insert(BLOB_KEY.into(), json);
            }
        }
        removed
    });
    if !cleared_slots.is_empty() {
        let runtime = live_cosmetics_runtime(db);
        runtime
            .revoked_logo_gen
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        let live_states: Vec<Arc<CosmeticsLiveState>> = {
            let mut list = runtime
                .live_states
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(|w| w.upgrade()).collect()
        };
        for st in live_states {
            st.reload_ship_logos_from_repo(db);
        }
    }
    cleared_slots
}

/// Strips active hull emblems matching a revoked character ship logo entitlement (`1 = alliance`, `2 = corp`)
/// and broadcasts `OnShipCosmeticChanged` + `OnShipCosmeticsChanged` for each affected hull.
pub fn prune_revoked_logo_entitlement(
    db: &WorldRepository,
    sink_lock: &dyn AnyRwLock<Option<MachoNotifySink>>,
    target_cid: u64,
    ship_type_id: u32,
    is_alliance: bool,
) {
    let cleared_slots = prune_revoked_logo_entitlement_slots(db, target_cid, ship_type_id, is_alliance);
    for (sid, idx) in cleared_slots {
        emit_ship_logo_macho_notifications(sink_lock, db, sid, idx, PyRep::None);
    }
}

pub fn prune_revoked_logo_entitlement_with_db(
    db: &Arc<WorldRepository>,
    db_sink_lock: &Arc<RankedRwLock<Option<MachoNotifyDbSink>, RANK_LEAF>>,
    legacy_sink_lock: &Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    paired_legacy_lock: &Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    target_cid: u64,
    ship_type_id: u32,
    is_alliance: bool,
) {
    let cleared_slots = prune_revoked_logo_entitlement_slots(db, target_cid, ship_type_id, is_alliance);
    for (sid, idx) in cleared_slots {
        emit_ship_logo_macho_notifications_with_db(
            db_sink_lock,
            legacy_sink_lock,
            paired_legacy_lock,
            db,
            sid,
            idx,
            PyRep::None,
        );
    }
}

fn hex(u: &[u8]) -> String {
    u.iter().map(|b| format!("{b:02x}")).collect()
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

fn sub(msg: &DynamicQuasarMessage, field: u32) -> Option<&DynamicQuasarMessage> {
    match msg.get(field)? {
        DynamicValue::Message(m) => Some(m),
        _ => None,
    }
}

/// `Identifier { sequential = 1 }` nested at `field`.
fn seq_of(msg: &DynamicQuasarMessage, field: u32) -> Option<u64> {
    sub(msg, field).and_then(|m| m.get(1)).and_then(as_u64)
}

fn uuid_of(msg: &DynamicQuasarMessage, field: u32) -> Option<[u8; 16]> {
    match sub(msg, field)?.get(1)? {
        DynamicValue::Bytes(b) if b.len() == 16 => b.as_slice().try_into().ok(),
        _ => None,
    }
}

fn require_char(ctx: &AuthoritativeContext) -> Result<u32, (u32, String)> {
    ctx.effective_character_id().ok_or_else(|| (STATUS_FORBIDDEN, "Active character required".to_string()))
}

/// Character's corporation from the authoritative character record.
fn char_corp(snap: &WorldStateSnapshot, cid: u32) -> Option<u32> {
    snap.characters.get(&(cid as i64)).map(|c| c.corporation_id as u32)
}

/// Removes applied first-party SKINs, third-party SKINR SKINs, and ship logos for `ship_ids` inside
/// a DB snapshot (e.g. when a ship is repackaged, destroyed, or changes `owner_id`).
pub fn strip_ship_cosmetics_in_snap(snap: &mut WorldStateSnapshot, ship_ids: &[i64]) {
    if ship_ids.is_empty() {
        return;
    }
    for &sid in ship_ids {
        snap.applied_ship_skins.remove(&sid);
    }
    if let Some(mut skinr) = snap
        .quasar_state_blobs
        .get(super::quasar_cosmetics_skinr::SKINR_BLOB_KEY)
        .and_then(|j| serde_json::from_str::<super::quasar_cosmetics_skinr::SkinrCosmeticsData>(j).ok())
    {
        let mut changed = false;
        for &sid in ship_ids {
            if let Ok(u) = u64::try_from(sid) {
                changed |= skinr.applied_thirdparty_skins.remove(&u).is_some();
            }
        }
        if changed {
            if let Ok(json) = serde_json::to_string(&skinr) {
                snap.quasar_state_blobs
                    .insert(super::quasar_cosmetics_skinr::SKINR_BLOB_KEY.into(), json);
            }
        }
    }
    if let Some(mut live) = snap
        .quasar_state_blobs
        .get(BLOB_KEY)
        .and_then(|j| serde_json::from_str::<CosmeticsLiveData>(j).ok())
    {
        let mut changed = false;
        for &sid in ship_ids {
            if let Ok(u) = u64::try_from(sid) {
                changed |= live.ship_logos.remove(&u).is_some();
            }
        }
        if changed {
            if let Ok(json) = serde_json::to_string(&live) {
                snap.quasar_state_blobs.insert(BLOB_KEY.into(), json);
            }
        }
    }
}

/// Strips applied first-party/third-party SKINs and ship logos from both persistent DB state and
/// any registered in-memory `CosmeticsLiveState` / `SkinrCosmeticsState` caches.
/// Must be called outside any `WorldRepository` snapshot write lock.
pub fn strip_ship_cosmetics_for_ships(db: &WorldRepository, ship_ids: &[i64]) {
    if ship_ids.is_empty() {
        return;
    }
    db.with_mut_snapshot(|snap| strip_ship_cosmetics_in_snap(snap, ship_ids));
    let u64_ids: Vec<u64> = ship_ids
        .iter()
        .filter_map(|&sid| u64::try_from(sid).ok())
        .collect();
    if u64_ids.is_empty() {
        return;
    }
    let runtime = live_cosmetics_runtime(db);
    runtime
        .revoked_logo_gen
        .fetch_add(1, std::sync::atomic::Ordering::Release);
    let live_states: Vec<Arc<CosmeticsLiveState>> = {
        let mut list = runtime
            .live_states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(|w| w.upgrade()).collect()
    };
    for st in live_states {
        st.reload_ship_logos_from_repo(db);
    }
    super::quasar_cosmetics_skinr::strip_applied_thirdparty_skins_in_memory(db, &u64_ids);
}

/// Builds `eve_public.cosmetic.ship.State` for a ship item, or `None` if it isn't a ship.
fn build_ship_state(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    ship_id: u64,
) -> Option<ProtoBuilder> {
    let item = snap.items.get(&(ship_id as i64))?;
    if sde.types.get(&item.type_id).map(|t| t.category_id) != Some(CATEGORY_SHIP) {
        return None;
    }
    let applied_first = snap.applied_ship_skins.get(&(ship_id as i64)).copied().filter(|&applied| {
        let skin_id = sde.skin_licenses.get(&applied).map(|l| l.skin_id).unwrap_or(applied);
        snap.licensed_skins
            .get(&item.owner_id)
            .is_some_and(|list| list.contains(&applied) || list.contains(&skin_id))
    });
    let mut builder = pb::message("eve_public.cosmetic.ship.State")
        .set("character.sequential", item.owner_id.max(0) as u64)
        .set("ship.sequential", ship_id);
    builder = match applied_first {
        Some(applied) => {
            // ApplySkinToShip stores either the SKIN id or the activated license type; the
            // client's first-party identifier is the SKIN id.
            let skin_id = sde.skin_licenses.get(&applied).map(|l| l.skin_id).unwrap_or(applied);
            builder.set("skin.firstparty.identifier.sequential", skin_id as u64)
        }
        None => {
            let owner_u32 = u32::try_from(item.owner_id).ok();
            let third_hex = snap
                .quasar_state_blobs
                .get("quasar_cosmetics_skinr")
                .and_then(|s| serde_json::from_str::<super::quasar_cosmetics_skinr::SkinrCosmeticsData>(s).ok())
                .and_then(|d| {
                    let hex = d.applied_thirdparty_skins.get(&ship_id)?;
                    let oid = owner_u32?;
                    let lic_key = super::quasar_cosmetics_skinr::SkinrCosmeticsState::skin_lic_key(oid, hex);
                    d.skin_licenses
                        .get(&lic_key)
                        .is_some_and(|l| l.activated)
                        .then(|| hex.clone())
                });
            if let Some(design_hex) = third_hex {
                builder.set("skin.thirdparty.identifier.hex", design_hex)
            } else {
                builder.set("skin.no_skin", true)
            }
        }
    };
    Some(builder)
}

/// Encodes `eve_public.cosmetic.ship.State` for a ship item, or `None` if it isn't a ship.
#[cfg(test)]
pub(crate) fn ship_state(snap: &WorldStateSnapshot, sde: &SdeRegistry, ship_id: u64) -> Option<Vec<u8>> {
    build_ship_state(snap, sde, ship_id).map(ProtoBuilder::must_encode)
}

/// States of every pilot's active ship in space in `solar_system_id`.
fn ship_states_in_space(snap: &WorldStateSnapshot, sde: &SdeRegistry, solar_system_id: u32) -> Vec<ProtoBuilder> {
    let mut ships: Vec<u64> = snap
        .characters
        .values()
        .filter(|c| c.solar_system_id == solar_system_id && c.station_id.is_none() && c.structure_id.is_none())
        .filter(|c| c.active_ship_id > 0)
        .map(|c| c.active_ship_id as u64)
        .collect();
    ships.sort_unstable();
    ships.into_iter().filter_map(|s| build_ship_state(snap, sde, s)).collect()
}

/// Announces a ship's SKIN state after `shipCosmeticsMgr.ApplySkinToShip` changed it: to the
/// owner's solar system when the ship is in space (everyone on grid sees the new SKIN), otherwise
/// to the owner only.
pub fn publish_ship_skin_set(gateway: &PublicGatewayRouter, db: &WorldRepository, sde: &SdeRegistry, ship_id: i64, now_unix: u64) {
    crate::quasar_gateway::isolate_side_effect("quasar_cosmetics_live.publish_ship_skin_set", || {
        let found = db.with_snapshot(|s| {
            let state = build_ship_state(s, sde, ship_id.max(0) as u64)?;
            let owner = s.items.get(&ship_id).map(|i| i.owner_id)?;
            let ch = s.characters.get(&owner);
            let in_space = ch.is_some_and(|c| c.active_ship_id == ship_id && c.station_id.is_none() && c.structure_id.is_none());
            Some((state, owner as u32, ch.map(|c| c.solar_system_id).filter(|_| in_space)))
        });
        if let Some((state, owner, system)) = found {
            let scope = system.map_or(NoticeScope::Character(owner), NoticeScope::SolarSystem);
            let _ = gateway.publish_pb_notice(
                scope,
                "quasar_cosmetics_live.publish_ship_skin_set",
                pb::message("eve_public.cosmetic.ship.api.SetNotice").set("state", state),
                now_unix,
            );
        }
    });
}

/// When a pilot enters space (undock), sends them the SKIN states of every ship already in the
/// system (`SetAllInBubbleNotice`) and the system's structure paintworks (`SetAllInSolarSystemNotice`).
pub fn publish_arrival_cosmetics(gateway: &PublicGatewayRouter, db: &WorldRepository, sde: &SdeRegistry, char_id: i64, now_unix: u64) {
    crate::quasar_gateway::isolate_side_effect("quasar_cosmetics_live.publish_arrival_cosmetics", || {
        // The persisted blob is the source of truth (every handler saves after mutating).
        let Some((system, states, data)) = db.with_snapshot(|s| {
            let sys = s.characters.get(&char_id)?.solar_system_id;
            let data: CosmeticsLiveData =
                s.quasar_state_blobs.get(BLOB_KEY).and_then(|j| serde_json::from_str(j).ok()).unwrap_or_default();
            Some((sys, ship_states_in_space(s, sde, sys), data))
        }) else {
            return;
        };
        let mut bubble = pb::message("eve_public.cosmetic.ship.api.SetAllInBubbleNotice");
        for st in states {
            bubble = bubble.add("state", st);
        }
        let scope = NoticeScope::Character(char_id as u32);
        let _ = gateway.publish_pb_notice(scope.clone(), "quasar_cosmetics_live.publish_arrival_cosmetics.bubble", bubble, now_unix);
        let mut paint = pb::message("eve_public.cosmetic.structure.paintwork.api.SetAllInSolarSystemNotice")
            .set("solar_system.sequential", system as u64);
        for lic in licenses_in_system(&data, system) {
            paint = paint.add_with("paintworks", |b| {
                b.set("structure.sequential", lic.structure_id)
                    .set("paintwork", build_slots(&lic.slots))
            });
        }
        let _ = gateway.publish_pb_notice(scope, "quasar_cosmetics_live.publish_arrival_cosmetics.paintwork", paint, now_unix);
    });
}

fn licenses_in_system(data: &CosmeticsLiveData, system: u32) -> Vec<PaintworkLicense> {
    let mut v: Vec<PaintworkLicense> = data.paint_licenses.values().filter(|l| l.solar_system_id == system).cloned().collect();
    v.sort_by_key(|l| l.structure_id);
    v
}

fn parse_slots(cfg: Option<&DynamicQuasarMessage>) -> Result<[Option<u32>; 7], (u32, String)> {
    let cfg = cfg.ok_or_else(|| (STATUS_BAD_REQUEST, "Missing paintwork slot configuration".to_string()))?;
    let mut slots = [None; 7];
    for (i, slot) in slots.iter_mut().enumerate() {
        *slot = sub(cfg, i as u32 + 1).and_then(|s| s.get(1)).and_then(as_u64).map(|p| p as u32);
    }
    if slots.iter().all(Option::is_none) {
        return Err((STATUS_BAD_REQUEST, "Paintwork must set at least one slot".to_string()));
    }
    Ok(slots)
}

fn build_slots(slots: &[Option<u32>; 7]) -> ProtoBuilder {
    const SLOT_NAMES: [&str; 7] = [
        "first",
        "second",
        "third",
        "fourth",
        "primary",
        "secondary",
        "detailing",
    ];
    let mut cfg = pb::message("eve_public.cosmetic.structure.paintwork.SlotConfiguration");
    for (name, s) in SLOT_NAMES.iter().zip(slots.iter()) {
        cfg = cfg.set_with(name, |b| match s {
            Some(p) => b.set("paint", *p),
            None => b.set("empty", true),
        });
    }
    cfg
}

fn build_license_attrs(l: &PaintworkLicense) -> ProtoBuilder {
    pb::message("eve_public.cosmetic.structure.paintwork.license.Attributes")
        .set("corporation.sequential", l.corporation_id as u64)
        .set("activator.sequential", l.activator_id as u64)
        .set("issued", GoogleTimestamp::from_unix(l.issued_unix as i64, 0))
        .set(
            "duration",
            GoogleDuration {
                seconds: l.duration_secs as i64,
                nanos: 0,
            },
        )
        .set("structure.sequential", l.structure_id)
}

/// Paintwork `SetNotice` for one structure, broadcast to its solar system.
fn queue_structure_paintwork(
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    structure_id: u64,
    system: u32,
    slots: &[Option<u32>; 7],
    now: u64,
) {
    crate::quasar_gateway::queue_pb_notice(
        queued_notices,
        NoticeScope::SolarSystem(system),
        "quasar_cosmetics_live.queue_structure_paintwork",
        pb::message("eve_public.cosmetic.structure.paintwork.api.SetNotice")
            .set("structure.sequential", structure_id)
            .set("paintwork", build_slots(slots)),
        now,
    );
}

fn parse_rgb(m: Option<&DynamicQuasarMessage>) -> Result<Option<[u32; 3]>, (u32, String)> {
    let Some(m) = m else { return Ok(None) };
    let mut rgb = [0u32; 3];
    for (i, c) in rgb.iter_mut().enumerate() {
        *c = m.get(i as u32 + 1).and_then(as_u64).unwrap_or(0) as u32;
        if *c > 255 {
            return Err((STATUS_BAD_REQUEST, "Color components must be 0..=255".to_string()));
        }
    }
    Ok(Some(rgb))
}

fn build_rgb(c: &[u32; 3]) -> ProtoBuilder {
    pb::message("eve_public.color.RGB")
        .set("red", c[0])
        .set("green", c[1])
        .set("blue", c[2])
}

fn build_palette(p: &PaletteRecord) -> ProtoBuilder {
    let b = pb::message("eve_public.cosmetic.corporation.palette.Attributes")
        .set("main_color", build_rgb(&p.main));
    let b = match &p.secondary {
        Some(c) => b.set("secondary_color", build_rgb(c)),
        None => b.set("no_secondary_color", true),
    };
    match &p.tertiary {
        Some(c) => b.set("tertiary_color", build_rgb(c)),
        None => b.set("no_tertiary_color", true),
    }
}

/// Corporation palette editors: the CEO, directors and brand managers of that corporation.
fn can_edit_palette(ctx: &AuthoritativeContext, snap: &WorldStateSnapshot, cid: u32, corp: u32) -> bool {
    let roles = ctx.identity.as_ref().and_then(|id| id.roles.as_ref()).map_or(0, |r| r.bitmask);
    let is_ceo = snap.corporations.get(&(corp as i64)).is_some_and(|c| c.ceo_id == cid as i64);
    is_ceo || roles & (eve_db::corp_roles::ROLE_DIRECTOR | CORP_ROLE_BRAND_MANAGER) != 0
}

/// Registers the state-backed handlers (call after the generic cosmetics registrations).
pub fn register(
    router: &PublicGatewayRouter,
    state: Arc<CosmeticsLiveState>,
    skinr_state: Arc<super::quasar_cosmetics_skinr::SkinrCosmeticsState>,
) {
    let st_attach = Arc::clone(&state);
    router.register_db_attach_hook(Arc::new(move |db| {
        register_live_cosmetics_state_for_db(db, &st_attach);
    }));
    let reg = |name: &'static str, f: fn(&CosmeticsLiveState, &AuthoritativeContext, &DynamicQuasarMessage) -> HandlerResult| {
        let st_base = Arc::clone(&state);
        router.register_db_handler(
            name,
            Arc::new(move |ctx, db, _any, msg| {
                let st = st_base.with_db(Arc::clone(db));
                f(&st, ctx, msg)
            }),
        );
    };
    let reg_q = |name: &'static str,
                 f: fn(
        &CosmeticsLiveState,
        &AuthoritativeContext,
        &DynamicQuasarMessage,
        &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    ) -> HandlerResult| {
        let st_base = Arc::clone(&state);
        let q = Arc::clone(&router.queued_notices);
        router.register_db_handler(
            name,
            Arc::new(move |ctx, db, _any, msg| {
                let st = st_base.with_db(Arc::clone(db));
                f(&st, ctx, msg, &q)
            }),
        );
    };
    reg("eve_public.cosmetic.ship.logo.DisplayRequest", logo_display);
    reg("eve_public.cosmetic.ship.logo.ClearRequest", logo_clear);
    reg("eve_public.cosmetic.ship.api.GetRequest", ship_get);
    reg("eve_public.cosmetic.ship.api.GetAllInBubbleRequest", ship_get_all_in_bubble);
    reg("eve_public.cosmetic.corporation.palette.api.GetRequest", palette_get);
    reg("eve_public.cosmetic.corporation.palette.api.GetOwnRequest", palette_get_own);
    reg("eve_public.cosmetic.corporation.palette.api.SetRequest", palette_set);
    reg("eve_public.cosmetic.corporation.palette.api.CanEditRequest", palette_can_edit);
    reg("eve_public.cosmetic.structure.paintwork.api.GetRequest", paintwork_get);
    reg("eve_public.cosmetic.structure.paintwork.api.GetAllInSolarSystemRequest", paintwork_get_all_in_system);
    reg("eve_public.cosmetic.structure.paintwork.license.api.GetRequest", license_get);
    reg("eve_public.cosmetic.structure.paintwork.license.api.GetAllOwnedByCorporationRequest", license_get_all_owned);
    reg_q("eve_public.cosmetic.structure.paintwork.license.api.RevokeRequest", license_revoke_by_corp);
    reg_q("eve_public.cosmetic.structure.paintwork.license.api.IssueRequest", license_issue);
    reg("eve_public.cosmetic.structure.paintwork.license.api.GetCatalogueRequest", license_get_catalogue);
    reg_q("eve_public.cosmetic.structure.paintwork.license.api.admin.IssueRequest", license_admin_issue);
    reg_q("eve_public.cosmetic.structure.paintwork.license.api.admin.RevokeRequest", license_admin_revoke);
    let st_rehydrate = Arc::clone(&state);
    let st_sync = Arc::clone(&state);
    router.register_db_persistence_hooks(
        Arc::new(move |db| st_rehydrate.with_db(Arc::clone(db)).rehydrate_from_db()),
        Arc::new(move |db| st_sync.with_db(Arc::clone(db)).save()),
    );
    super::quasar_cosmetics_market::register(router, Arc::clone(&state.db), Arc::clone(&state.sde), skinr_state);
}

/// Validates a logo request: caller owns the ship and the slot index is non-negative.
fn logo_target(st: &CosmeticsLiveState, cid: u32, id: Option<&DynamicQuasarMessage>) -> Result<(u64, i32, u32), (u32, String)> {
    let id = id.ok_or_else(|| (STATUS_BAD_REQUEST, "Missing ship logo identifier".to_string()))?;
    let ship = seq_of(id, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing ship identifier".to_string()))?;
    let index = match id.get(2) {
        Some(DynamicValue::Int32(i)) => *i,
        None => 0,
        _ => return Err((STATUS_BAD_REQUEST, "Invalid logo slot index".to_string())),
    };
    if index < 0 {
        return Err((STATUS_BAD_REQUEST, "Logo slot index must be non-negative".to_string()));
    }
    st.db.with_snapshot(|s| {
        let item = s.items.get(&(ship as i64)).filter(|i| st.sde.types.get(&i.type_id).map(|t| t.category_id) == Some(CATEGORY_SHIP));
        match item {
            None => Err((STATUS_NOT_FOUND, format!("Ship {ship} not found"))),
            Some(i) if i.owner_id != cid as i64 => Err((STATUS_FORBIDDEN, format!("Ship {ship} is not yours"))),
            Some(i) => Ok((ship, index, i.type_id)),
        }
    })
}

fn logo_display(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let (ship, index, ship_type_id) = logo_target(st, cid, sub(msg, 1))?;
    let attr = sub(msg, 2).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing logo attributes".to_string()))?;
    let kind = if attr.get(1).is_some() {
        // Alliance emblems require both alliance membership and a hull alliance-logo entitlement.
        let in_alliance = st.db.with_snapshot(|s| s.characters.get(&(cid as i64)).is_some_and(|c| c.alliance_id.is_some()));
        if !in_alliance {
            return Err((STATUS_FORBIDDEN, "Not a member of an alliance".to_string()));
        }
        let has_ent = read_identity_store(&st.db, |id| {
            id.char_alliance_logo_ships.get(&u64::from(cid)).is_some_and(|v| v.contains(&u64::from(ship_type_id)))
        });
        if !has_ent {
            return Err((STATUS_FORBIDDEN, format!("Character {cid} lacks alliance emblem entitlement for ship type {ship_type_id}")));
        }
        1
    } else if attr.get(2).is_some() {
        let has_ent = read_identity_store(&st.db, |id| {
            id.char_corp_logo_ships.get(&u64::from(cid)).is_some_and(|v| v.contains(&u64::from(ship_type_id)))
        });
        if !has_ent {
            return Err((STATUS_FORBIDDEN, format!("Character {cid} lacks corporation emblem entitlement for ship type {ship_type_id}")));
        }
        2
    } else {
        return Err((STATUS_BAD_REQUEST, "Logo type must be alliance or corporation".to_string()));
    };
    st.reload_ship_logos_from_db();
    st.data.write().unwrap_or_else(|e| e.into_inner()).ship_logos.entry(ship).or_default().insert(index, kind);
    st.save();
    emit_ship_logo_macho_notifications_with_db(
        &st.macho_db_sink,
        &st.macho_sink,
        &st.paired_legacy_macho_sink,
        &st.db,
        ship,
        index,
        PyRep::Integer(logo_kind_to_fsd_cosmetic_type(kind)),
    );
    pb::message("eve_public.cosmetic.ship.logo.DisplayResponse").to_any_or_internal_err()
}

fn logo_clear(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let (ship, index, _) = logo_target(st, cid, sub(msg, 1))?;
    st.reload_ship_logos_from_db();
    {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        if let Some(slots) = data.ship_logos.get_mut(&ship) {
            slots.remove(&index);
            if slots.is_empty() {
                data.ship_logos.remove(&ship);
            }
        }
    }
    st.save();
    emit_ship_logo_macho_notifications_with_db(
        &st.macho_db_sink,
        &st.macho_sink,
        &st.paired_legacy_macho_sink,
        &st.db,
        ship,
        index,
        PyRep::None,
    );
    pb::message("eve_public.cosmetic.ship.logo.ClearResponse").to_any_or_internal_err()
}

fn ship_get(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    require_char(ctx)?;
    st.sync_ship_logos_if_revoked();
    let ship = seq_of(msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing ship identifier".to_string()))?;
    let state = st
        .db
        .with_snapshot(|s| build_ship_state(s, &st.sde, ship))
        .ok_or_else(|| (STATUS_NOT_FOUND, format!("Ship {ship} not found")))?;
    pb::message("eve_public.cosmetic.ship.api.GetResponse")
        .set("state", state)
        .to_any_or_internal_err()
}

fn ship_get_all_in_bubble(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, _msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    st.sync_ship_logos_if_revoked();
    let states = st.db.with_snapshot(|s| {
        // Docked pilots have no bubble; in-space pilots see every ship in their system.
        let ch = s.characters.get(&(cid as i64)).filter(|c| c.station_id.is_none() && c.structure_id.is_none());
        ch.map(|c| ship_states_in_space(s, &st.sde, c.solar_system_id)).unwrap_or_default()
    });
    let mut resp = pb::message("eve_public.cosmetic.ship.api.GetAllInBubbleResponse");
    for state in states {
        resp = resp.add("states", state);
    }
    resp.to_any_or_internal_err()
}

fn palette_get(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    require_char(ctx)?;
    let corp = sub(msg, 1).and_then(|m| seq_of(m, 1)).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing corporation identifier".to_string()))? as u32;
    let p = st.data.read().unwrap_or_else(|e| e.into_inner()).palettes.get(&corp).cloned();
    let p = p.ok_or_else(|| (STATUS_NOT_FOUND, format!("Corporation {corp} has no palette")))?;
    pb::message("eve_public.cosmetic.corporation.palette.api.GetResponse")
        .set("attributes", build_palette(&p))
        .to_any_or_internal_err()
}

fn palette_get_own(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, _msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let corp = st.db.with_snapshot(|s| char_corp(s, cid)).ok_or_else(|| (STATUS_NOT_FOUND, "Character not found".to_string()))?;
    let p = st.data.read().unwrap_or_else(|e| e.into_inner()).palettes.get(&corp).cloned();
    let p = p.ok_or_else(|| (STATUS_NOT_FOUND, format!("Corporation {corp} has no palette")))?;
    pb::message("eve_public.cosmetic.corporation.palette.api.GetOwnResponse")
        .set("attributes", build_palette(&p))
        .set("last_modifier.sequential", p.last_modifier as u64)
        .set("last_modified", GoogleTimestamp::from_unix(p.last_modified_unix as i64, 0))
        .to_any_or_internal_err()
}

fn palette_set(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let (corp, allowed) = st.db.with_snapshot(|s| {
        let corp = char_corp(s, cid);
        (corp, corp.is_some_and(|c| can_edit_palette(ctx, s, cid, c)))
    });
    let corp = corp.ok_or_else(|| (STATUS_NOT_FOUND, "Character not found".to_string()))?;
    if !allowed {
        return Err((STATUS_FORBIDDEN, "Only the CEO, directors or brand managers can set corporation colors".to_string()));
    }
    let attrs = sub(msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing palette attributes".to_string()))?;
    let main = parse_rgb(sub(attrs, 1))?.ok_or_else(|| (STATUS_BAD_REQUEST, "Main color is required".to_string()))?;
    let record = PaletteRecord {
        main,
        secondary: parse_rgb(sub(attrs, 2))?,
        tertiary: parse_rgb(sub(attrs, 4))?,
        last_modifier: cid,
        last_modified_unix: ctx.now_unix(),
    };
    st.reload_ship_logos_from_db();
    st.data.write().unwrap_or_else(|e| e.into_inner()).palettes.insert(corp, record);
    st.save();
    pb::message("eve_public.cosmetic.corporation.palette.api.SetResponse").to_any_or_internal_err()
}

fn palette_can_edit(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, _msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let can = st.db.with_snapshot(|s| char_corp(s, cid).is_some_and(|c| can_edit_palette(ctx, s, cid, c)));
    pb::message("eve_public.cosmetic.corporation.palette.api.CanEditResponse")
        .set("can_edit", can)
        .to_any_or_internal_err()
}

fn paintwork_get(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    require_char(ctx)?;
    let Some(structure) = seq_of(msg, 1) else {
        // Fitting simulation outside a structure sends empty `structure {}` with `solar_system`
        // (`session.structureid = None`); `requestMessenger.py` treats 404 as "no paintwork" (unlike 400).
        let empty_or_omitted = sub(msg, 1).map_or_else(|| sub(msg, 2).is_some(), |m| m.fields.is_empty());
        if empty_or_omitted {
            return Err((STATUS_NOT_FOUND, "Structure has no paintwork".to_string()));
        }
        return Err((STATUS_BAD_REQUEST, "Missing structure identifier".to_string()));
    };
    let lic = st.data.read().unwrap_or_else(|e| e.into_inner()).paint_licenses.values().find(|l| l.structure_id == structure).cloned();
    let lic = lic.ok_or_else(|| (STATUS_NOT_FOUND, format!("Structure {structure} has no paintwork")))?;
    pb::message("eve_public.cosmetic.structure.paintwork.api.GetResponse")
        .set("license.uuid", lic.uuid.to_vec())
        .set("paintwork", build_slots(&lic.slots))
        .to_any_or_internal_err()
}

fn paintwork_get_all_in_system(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, _msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let system = st.db.with_snapshot(|s| s.characters.get(&(cid as i64)).map(|c| c.solar_system_id));
    let system = system.ok_or_else(|| (STATUS_NOT_FOUND, "Character not found".to_string()))?;
    let data = st.data.read().unwrap_or_else(|e| e.into_inner()).clone();
    let mut resp = pb::message("eve_public.cosmetic.structure.paintwork.api.GetAllInSolarSystemResponse");
    for lic in licenses_in_system(&data, system) {
        resp = resp.add_with("paintworks", |b| {
            b.set("structure.sequential", lic.structure_id)
                .set("paintwork", build_slots(&lic.slots))
        });
    }
    resp.to_any_or_internal_err()
}

fn license_get(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let uuid = uuid_of(msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing license identifier".to_string()))?;
    let corp = st.db.with_snapshot(|s| char_corp(s, cid));
    let lic = st.data.read().unwrap_or_else(|e| e.into_inner()).paint_licenses.get(&hex(&uuid)).cloned();
    // Licenses are visible only to the owning corporation.
    let lic = lic.filter(|l| Some(l.corporation_id) == corp).ok_or_else(|| (STATUS_NOT_FOUND, "License not found".to_string()))?;
    pb::message("eve_public.cosmetic.structure.paintwork.license.api.GetResponse")
        .set("attributes", build_license_attrs(&lic))
        .to_any_or_internal_err()
}

fn license_get_all_owned(st: &CosmeticsLiveState, ctx: &AuthoritativeContext, _msg: &DynamicQuasarMessage) -> HandlerResult {
    let cid = require_char(ctx)?;
    let corp = st.db.with_snapshot(|s| char_corp(s, cid)).ok_or_else(|| (STATUS_NOT_FOUND, "Character not found".to_string()))?;
    let mut lics: Vec<PaintworkLicense> = st
        .data
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .paint_licenses
        .values()
        .filter(|l| l.corporation_id == corp)
        .cloned()
        .collect();
    lics.sort_by_key(|l| l.structure_id);
    let mut resp = pb::message("eve_public.cosmetic.structure.paintwork.license.api.GetAllOwnedByCorporationResponse");
    for l in &lics {
        resp = resp.add_with("licenses", |b| {
            b.set("identifier.uuid", l.uuid.to_vec())
                .set("attributes", build_license_attrs(l))
        });
    }
    resp.to_any_or_internal_err()
}

/// Removes a license; the structure reverts to its default (all-empty) paintwork.
fn revoke(
    st: &CosmeticsLiveState,
    uuid: &[u8; 16],
    owner_corp: Option<u32>,
    now: u64,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> Result<(), (u32, String)> {
    st.reload_ship_logos_from_db();
    let removed = {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        let key = hex(uuid);
        match data.paint_licenses.get(&key) {
            None => return Err((STATUS_NOT_FOUND, "License not found".to_string())),
            Some(l) if owner_corp.is_some_and(|c| c != l.corporation_id) => {
                return Err((STATUS_FORBIDDEN, "License belongs to another corporation".to_string()))
            }
            Some(_) => data.paint_licenses.remove(&key),
        }
    };
    st.save();
    if let Some(l) = removed {
        queue_structure_paintwork(queued_notices, l.structure_id, l.solar_system_id, &[None; 7], now);
    }
    Ok(())
}

fn license_revoke_by_corp(
    st: &CosmeticsLiveState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    let uuid = uuid_of(msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing license identifier".to_string()))?;
    let roles = ctx.identity.as_ref().and_then(|id| id.roles.as_ref()).map_or(0, |r| r.bitmask);
    let (corp, is_ceo) = st.db.with_snapshot(|s| {
        let corp = char_corp(s, cid);
        (corp, corp.is_some_and(|c| s.corporations.get(&(c as i64)).is_some_and(|r| r.ceo_id == cid as i64)))
    });
    if !is_ceo && roles & eve_db::corp_roles::ROLE_DIRECTOR == 0 {
        return Err((STATUS_FORBIDDEN, "Director role required to revoke paintwork licenses".to_string()));
    }
    revoke(st, &uuid, Some(corp.unwrap_or(0)), ctx.now_unix(), queued_notices)?;
    pb::message("eve_public.cosmetic.structure.paintwork.license.api.RevokeResponse").to_any_or_internal_err()
}

pub const PARAGON_CORP_ID: i64 = 1_000_419;

pub const CATALOGUE_ENTRIES: &[(u32, u64, u64)] = &[
    (35832, 2_592_000, 1_000),
    (35832, 7_776_000, 2_500),
    (35833, 2_592_000, 2_000),
    (35834, 2_592_000, 5_000),
];

pub fn get_catalogue_price(structure_type: u32, duration_secs: u64) -> Option<u64> {
    CATALOGUE_ENTRIES
        .iter()
        .find(|(t, d, _)| *t == structure_type && *d == duration_secs)
        .map(|(_, _, cost)| *cost)
}

fn license_issue_inner(
    st: &CosmeticsLiveState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    resp_type: &str,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    let cid = require_char(ctx)?;
    let slots = parse_slots(sub(msg, 1))?;
    let duration_secs = sub(msg, 2).and_then(|d| d.get(1)).and_then(as_u64).unwrap_or(0);
    if duration_secs == 0 {
        return Err((STATUS_BAD_REQUEST, "License duration must be positive".to_string()));
    }
    let structures: Vec<u64> = match msg.get(3) {
        Some(DynamicValue::Repeated(v)) => v
            .iter()
            .filter_map(|x| match x {
                DynamicValue::Message(m) => m.get(1).and_then(as_u64),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if structures.is_empty() {
        return Err((STATUS_BAD_REQUEST, "At least one structure is required".to_string()));
    }
    let is_admin = require_admin_role(ctx).is_ok();
    let (targets, total_cost) = st.db.with_snapshot(|s| {
        let caller_corp = char_corp(s, cid).unwrap_or(0);
        let mut total_cost: u64 = 0;
        let targets = structures
            .iter()
            .map(|id| {
                let r = s.structures
                    .get(&(*id as i64))
                    .ok_or_else(|| (STATUS_NOT_FOUND, format!("Structure {id} not found")))?;
                let corp = r.owner_corp_id as u32;
                if !is_admin && corp != caller_corp {
                    return Err((STATUS_FORBIDDEN, format!("Structure {id} is not owned by your corporation")));
                }
                let price = get_catalogue_price(r.type_id, duration_secs).ok_or_else(|| {
                    (
                        STATUS_BAD_REQUEST,
                        format!("No paintwork license in catalogue for structure type {} with duration {}s", r.type_id, duration_secs),
                    )
                })?;
                total_cost = total_cost.saturating_add(price);
                Ok((*id, corp, r.solar_system_id))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok::<_, (u32, String)>((targets, total_cost))
    })?;
    let roles = ctx.identity.as_ref().and_then(|id| id.roles.as_ref()).map_or(0, |r| r.bitmask);
    let is_ceo = st.db.with_snapshot(|s| {
        let corp = char_corp(s, cid);
        corp.is_some_and(|c| s.corporations.get(&(c as i64)).is_some_and(|r| r.ceo_id == cid as i64))
    });
    if !is_admin && !is_ceo && roles & (eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER) == 0 {
        return Err((STATUS_FORBIDDEN, "Director or Station Manager role required to issue paintwork licenses".to_string()));
    }
    if !is_admin && total_cost > 0 {
        st.db.try_with_mut_snapshot(|s| -> Result<(), String> {
            let caller_corp = char_corp(s, cid).unwrap_or(0) as i64;
            let corp_key = (caller_corp, PARAGON_CORP_ID);
            let corp_lp = s.corp_lp_balances.get(&corp_key).copied().unwrap_or(0);
            let char_lp = s.characters.get(&(cid as i64)).and_then(|c| c.loyalty_points.get(&PARAGON_CORP_ID).copied()).unwrap_or(0);

            if corp_lp >= total_cost as i64 {
                *s.corp_lp_balances.entry(corp_key).or_insert(0) -= total_cost as i64;
                Ok(())
            } else if char_lp >= total_cost as i64 {
                let ch = s.characters.get_mut(&(cid as i64)).expect("char exists");
                *ch.loyalty_points.entry(PARAGON_CORP_ID).or_insert(0) -= total_cost as i64;
                Ok(())
            } else {
                Err(format!("Insufficient EverMarks for paintwork license (requires {total_cost} Paragon LP)"))
            }
        }).map_err(|e| (STATUS_FORBIDDEN, e))?;
    }
    let now = ctx.now_unix();
    st.reload_ship_logos_from_db();
    let mut issued = Vec::new();
    {
        let mut data = st.data.write().unwrap_or_else(|e| e.into_inner());
        for (structure_id, corp, system) in targets {
            // A structure carries one paintwork: a new license replaces the previous one.
            data.paint_licenses.retain(|_, l| l.structure_id != structure_id);
            data.next_license_seq += 1;
            let mut uuid = [0u8; 16];
            uuid[0..8].copy_from_slice(b"PAINTLIC");
            uuid[8..16].copy_from_slice(&data.next_license_seq.to_be_bytes());
            let lic = PaintworkLicense { uuid, corporation_id: corp, activator_id: cid, issued_unix: now, duration_secs, structure_id, solar_system_id: system, slots };
            data.paint_licenses.insert(hex(&uuid), lic.clone());
            issued.push(lic);
        }
    }
    st.save();
    let mut resp = pb::message(resp_type);
    for lic in &issued {
        queue_structure_paintwork(queued_notices, lic.structure_id, lic.solar_system_id, &lic.slots, now);
        resp = resp.add_with("licenses", |b| {
            b.set("id.uuid", lic.uuid.to_vec())
                .set("attributes", build_license_attrs(lic))
                .set("structure.sequential", lic.structure_id)
        });
    }
    resp.to_any_or_internal_err()
}

fn license_issue(
    st: &CosmeticsLiveState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    license_issue_inner(
        st,
        ctx,
        msg,
        "eve_public.cosmetic.structure.paintwork.license.api.IssueResponse",
        queued_notices,
    )
}

fn license_admin_issue(
    st: &CosmeticsLiveState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    require_admin_role(ctx)?;
    license_issue_inner(
        st,
        ctx,
        msg,
        "eve_public.cosmetic.structure.paintwork.license.api.admin.IssueResponse",
        queued_notices,
    )
}

fn license_get_catalogue(_st: &CosmeticsLiveState, _ctx: &AuthoritativeContext, _msg: &DynamicQuasarMessage) -> HandlerResult {
    let mut resp = pb::message("eve_public.cosmetic.structure.paintwork.license.api.GetCatalogueResponse");
    for &(st_type, duration_secs, lp_cost) in CATALOGUE_ENTRIES {
        resp = resp.add_with("items", |b| {
            b.set("structure_type.sequential", st_type as u64)
                .set(
                    "duration",
                    GoogleDuration {
                        seconds: duration_secs as i64,
                        nanos: 0,
                    },
                )
                .set("price.amount", lp_cost)
        });
    }
    resp.to_any_or_internal_err()
}

/// Resolves `(ship_type_id, fsd_cosmetic_type)` (`1 = Corp Emblem`, `2 = Alliance Emblem`) for a
/// category-`2118` Ship Cosmetic License item from `res:/staticdata/shipcosmeticlicenses.fsdbinary`.
pub fn ship_emblem_license_spec(sde: &SdeRegistry, license_type_id: u32) -> Option<(u32, u8)> {
    struct EmblemLicenseTable(HashMap<u32, (u32, u8)>);
    let table: Arc<EmblemLicenseTable> = sde.get_or_init_derived(|| {
        let mut map = HashMap::new();
        if let Ok(rows) = sde.load_cfsd_table("res:/staticdata/shipcosmeticlicenses.fsdbinary") {
            for rec in rows.values() {
                let ctype = rec.fields.get("cosmeticType").and_then(|v| match v {
                    eve_sde::CfsdValue::Int(i) => u8::try_from(*i).ok(),
                    _ => None,
                });
                let lic_tid = rec.fields.get("shipCosmeticLicenseTypeID").and_then(|v| match v {
                    eve_sde::CfsdValue::Int(i) => u32::try_from(*i).ok(),
                    _ => None,
                });
                let ship_tid = rec.fields.get("shipTypeID").and_then(|v| match v {
                    eve_sde::CfsdValue::Int(i) => u32::try_from(*i).ok(),
                    _ => None,
                });
                if let (Some(lt), Some(st), Some(ct)) = (lic_tid, ship_tid, ctype) {
                    map.insert(lt, (st, ct));
                }
            }
        }
        EmblemLicenseTable(map)
    });
    if let Some(&spec) = table.0.get(&license_type_id) {
        return Some(spec);
    }
    let t = sde.types.get(&license_type_id).filter(|t| t.category_id == 2118)?;
    let (hull_name, ctype) = if let Some(prefix) = t.name.strip_suffix(" Corporation Emblem") {
        (prefix, 1u8)
    } else if let Some(prefix) = t.name.strip_suffix(" Alliance Emblem") {
        (prefix, 2u8)
    } else {
        return None;
    };
    let ship_tid = sde
        .types
        .values()
        .find(|st| st.category_id == CATEGORY_SHIP && st.name == hull_name)
        .map(|st| st.type_id)?;
    Some((ship_tid, ctype))
}

/// Activates a category-`2118` ship emblem license item via `shipCosmeticsMgr.ActivateSkinLicense`,
/// granting the corresponding `QuasarIdentityStore` ship logo entitlement and publishing `GrantedNotice`.
pub fn activate_ship_emblem_license(
    ctx: &crate::router::ServerContext,
    session: &mut eve_machonet::SessionState,
    char_id: i64,
    license_type_id: u32,
    opt_ship_tid: Option<u32>,
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let mk_err = |code: &str, msg: String| eve_proto::BridgeRpcError { code: code.into(), message: msg, client_error: None };
    let Some((ship_type_id, cosmetic_type)) = ship_emblem_license_spec(&ctx.sde, license_type_id) else {
        return Err(mk_err(
            "InvalidSkinLicenseType",
            format!("Type {license_type_id} is not mapped in shipcosmeticlicenses.fsdbinary"),
        ));
    };
    if let Some(req_ship) = opt_ship_tid {
        if req_ship != ship_type_id {
            return Err(mk_err(
                "InvalidShipTypeForSkin",
                format!("Emblem license {license_type_id} is for hull {ship_type_id}, not {req_ship}"),
            ));
        }
    }
    let current_dock = session.station_id.or(session.structure_id);
    let current_ship = session.ship_id;
    ctx.db.try_with_mut_snapshot(|snap| {
        let lic_opts = eve_db::ConsumeExactOptions {
            reject_blueprint_copy: true,
            active_ship_id: current_ship,
            ..eve_db::ConsumeExactOptions::for_owner_exact(
                Some(char_id),
                char_id,
                eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
            )
        };
        let item_id = snap
            .items
            .values()
            .filter(|i| {
                i.type_id == license_type_id
                    && i.quantity >= 1
                    && snap.is_item_consumable_by(i, char_id, current_dock, current_ship)
                    && snap.validate_item_for_consumption(i, &lic_opts).is_ok()
            })
            .min_by_key(|i| i.item_id)
            .map(|i| i.item_id)
            .ok_or_else(|| {
                mk_err(
                    "SkinLicenseItemNotFound",
                    format!("Character {char_id} does not own emblem license item (typeID {license_type_id}) at current station/structure or active ship"),
                )
            })?;
        snap.consume_exact_item_quantity(item_id, 1, lic_opts)
        .map_err(|e| mk_err("ItemLocked", e.to_string()))?;
        Ok(())
    })?;
    let is_alliance = cosmetic_type == 2;
    super::quasar_auth_user::with_identity_store(&ctx.db, |guard| {
        let map = if is_alliance { &mut guard.char_alliance_logo_ships } else { &mut guard.char_corp_logo_ships };
        let ships = map.entry(char_id.max(0) as u64).or_default();
        if !ships.contains(&u64::from(ship_type_id)) {
            ships.push(u64::from(ship_type_id));
        }
    });
    let ident = super::quasar_entitlement_membership::encode_logo_identifier(char_id.max(0) as u64, u64::from(ship_type_id));
    let notice_pkg = if is_alliance {
        "eve_public.entitlement.character.ship.alliancelogo.GrantedNotice"
    } else {
        "eve_public.entitlement.character.ship.corplogo.GrantedNotice"
    };
    let _ = ctx.quasar_gateway.publish_pb_notice(
        NoticeScope::Character(char_id as u32),
        "quasar_cosmetics_live.activate_ship_emblem_license",
        pb::message(notice_pkg).set("entitlement", pb::raw_message(&ident)),
        ctx.now_unix(),
    );
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSkinLicenseActivated {
            skin_id: i64::from(license_type_id),
            licensee_id: char_id,
        },
    );
    Ok(PyRep::keyval([
        ("characterID", PyRep::Integer(char_id)),
        ("skinID", PyRep::Integer(i64::from(license_type_id))),
        ("shipTypeID", PyRep::Integer(i64::from(ship_type_id))),
        ("cosmeticType", PyRep::Integer(i64::from(cosmetic_type))),
        ("durationDays", PyRep::Integer(-1)),
        ("expiresAtUnix", PyRep::None),
        ("licensed", PyRep::Bool(true)),
    ]))
}

/// Broadcasts MachoNet `OnSlimItemChange` (arity 2), `DestinyEvent::OnSlimItemChange`,
/// and `OnShipCosmeticsChanged` (arity 2) when a pilot applies or clears a hull SKIN.
// parity: feat:cosmetics.skin-apply
pub async fn broadcast_ship_skin_cosmetic_change(
    ctx: &crate::router::ServerContext,
    char_id: i64,
    ship_id: i64,
    ship_type_id: u32,
    prev_skin: Option<u32>,
    new_skin: Option<u32>,
) {
    let resolve_ids = |raw: Option<u32>| -> (Option<u32>, Option<u32>) {
        let Some(s) = raw else {
            return (None, None);
        };
        let sid = ctx.sde.skin_licenses.get(&s).map(|l| l.skin_id).unwrap_or(s);
        let mat_set = ctx
            .sde
            .skins
            .get(&sid)
            .and_then(|sk| ctx.sde.skin_materials.get(&sk.skin_material_id))
            .and_then(|m| m.material_set_id);
        (Some(sid), mat_set)
    };
    let (prev_sid, prev_mat) = resolve_ids(prev_skin);
    let (new_sid, new_mat) = resolve_ids(new_skin);
    let to_rep = |opt: Option<u32>| opt.map(|v| PyRep::Integer(i64::from(v))).unwrap_or(PyRep::None);
    let new_skin_rep = to_rep(new_sid);
    let prev_skin_rep = to_rep(prev_sid);
    let spatial = ctx.db.with_snapshot(|s| {
        let ch = s.characters.get(&char_id)?;
        let in_space = ch.active_ship_id == ship_id && ch.station_id.is_none() && ch.structure_id.is_none();
        Some((in_space, ch.solar_system_id, ch.corporation_id, ch.alliance_id, ch.security_status))
    });
    if let Some((true, sys_id, corp_id, alliance_id, sec_status)) = spatial {
        let cosmetic_dict = ctx.db.with_snapshot(|snap| {
            enabled_cosmetics_dict_from_snapshot(snap, ship_id as u64)
        });
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            crate::router::notify_registry::OnShipCosmeticsChanged {
                ship_id,
                cosmetics: cosmetic_dict,
            },
        );
        let group_id = ctx.sde.types.get(&ship_type_id).map(|t| t.group_id).unwrap_or(25);
        let build_slim = |skin_rep: PyRep, mat_rep: PyRep| {
            crate::router::notify_registry::SlimItemKeyVal::for_space_ship(
                crate::router::notify_registry::SpaceShipSlimFields {
                    item_id: ship_id,
                    type_id: i64::from(ship_type_id),
                    group_id: i64::from(group_id),
                    category_id: i64::from(CATEGORY_SHIP),
                    owner_id: char_id,
                    char_id: Some(char_id),
                    corp_id: Some(corp_id),
                    alliance_id,
                    name: String::new(),
                },
            )
            .with_extra_pairs([
                ("securityStatus", PyRep::Real(sec_status)),
                ("skinID", skin_rep),
                ("skinMaterialSetID", mat_rep),
            ])
        };
        if let Some(scene) = crate::router::notify_registry::BallparkScene::try_solar_system(sys_id)
        {
            ctx.emit_typed(
                NotificationTarget::SolarSystem(sys_id),
                crate::router::notify_registry::OnSlimItemChange {
                    scene,
                    old_slim: crate::router::notify_registry::ToNotifyArg::into_notify_arg(build_slim(
                        prev_skin_rep,
                        to_rep(prev_mat),
                    )),
                    new_slim: build_slim(new_skin_rep, to_rep(new_mat)),
                },
            );
        }
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            let (is_cloaked, war_faction_id, existing_name) = handle
                .view()
                .ball_slim_meta
                .get(&ship_id)
                .map(|m| (m.is_cloaked, m.war_faction_id, m.name.clone()))
                .unwrap_or((false, None, None));
            let _ = handle
                .change_slim_item(
                    ship_id,
                    eve_destiny::SlimItemMeta {
                        group_id,
                        category_id: CATEGORY_SHIP,
                        owner_id: char_id,
                        char_id: Some(char_id),
                        corp_id,
                        alliance_id: alliance_id.unwrap_or(0),
                        security_status: sec_status,
                        is_cloaked,
                        skin_id: new_sid,
                        skin_material_set_id: new_mat,
                        jump_target: None,
                        war_faction_id,
                        name: existing_name,
                        ..Default::default()
                    },
                )
                .await;
        }
    } else {
        let cosmetic_dict = ctx.db.with_snapshot(|snap| {
            enabled_cosmetics_dict_from_snapshot(snap, ship_id as u64)
        });
        ctx.emit_typed_with_id_type(
            NotificationTarget::Character(char_id),
            "charid",
            crate::router::notify_registry::OnShipCosmeticsChanged {
                ship_id,
                cosmetics: cosmetic_dict,
            },
        );
    }
}

fn license_admin_revoke(
    st: &CosmeticsLiveState,
    ctx: &AuthoritativeContext,
    msg: &DynamicQuasarMessage,
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
) -> HandlerResult {
    require_admin_role(ctx)?;
    let uuid = uuid_of(msg, 1).ok_or_else(|| (STATUS_BAD_REQUEST, "Missing license identifier".to_string()))?;
    revoke(st, &uuid, None, ctx.now_unix(), queued_notices)?;
    pb::message("eve_public.cosmetic.structure.paintwork.license.api.admin.RevokeResponse").to_any_or_internal_err()
}

#[cfg(test)]
#[path = "quasar_cosmetics_live_tests.rs"]
mod quasar_cosmetics_live_tests;

#[cfg(test)]
#[path = "quasar_cosmetics_live_edges_tests.rs"]
mod quasar_cosmetics_live_edges_tests;

