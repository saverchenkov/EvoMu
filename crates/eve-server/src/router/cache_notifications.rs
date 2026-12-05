//! Object caching (`carbon.common.script.net.objectCaching.CachedObject`,
//! `carbon.common.script.net.cachedObject.CachedObject`,
//! `carbon.common.script.net.objectCaching.CachedMethodCallResult`)
//! and binary-marshaled `MachoPacket` client notification routing (`P-3`, `P-5`).

#![forbid(unsafe_code)]

use crate::router::context::ServerContext;
use eve_machonet::{MachoAddress, MachoPacket, MachoPacketType};
use eve_proto::marshal::{
    self, V24_CACHED_METHOD_CALL_RESULT_CLASS, V24_CACHED_OBJECT_CLASS, V24_CACHE_HINT_CLASS,
};
use eve_proto::PyRep;
use std::collections::{HashMap, HashSet};

const INCURSION_TALE_TEMPLATE_ID: i64 = 5158;

/// Platform local-chat transition hook ports inverted from `quasar_social_chat` into
/// `runtime` (`cache_notifications`) via [`register_local_chat_transition_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct LocalChatTransitionHooks {
    pub on_character_enter_local_chat: fn(
        &crate::quasar_gateway::PublicGatewayRouter,
        &eve_db::WorldRepository,
        u32,
        u32,
        u64,
    ) -> Result<usize, eve_proto::BridgeRpcError>,
    pub on_character_leave_local_chat: fn(
        &crate::quasar_gateway::PublicGatewayRouter,
        &eve_db::WorldRepository,
        u32,
        u32,
        u64,
    ) -> Result<usize, eve_proto::BridgeRpcError>,
}

/// Registers Quasar local-chat transition hooks onto `sde` during `PublicGatewayRouter` initialization.
pub fn register_local_chat_transition_hooks(
    sde: &eve_sde::SdeRegistry,
    hooks: LocalChatTransitionHooks,
) {
    sde.set_runtime_hook(hooks);
}

fn try_local_chat_transition_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Option<std::sync::Arc<LocalChatTransitionHooks>> {
    sde.get_runtime_hook::<LocalChatTransitionHooks>()
}

/// Serializes an active [`eve_db::IncursionTaleRecord`] into the V24 `OnTaleData` dictionary payload.
pub(crate) fn build_incursion_tale_py(inc: &eve_db::IncursionTaleRecord) -> PyRep {
    let mut scene_types_map: Vec<(PyRep, PyRep)> = Vec::new();
    let mut system_states: Vec<(PyRep, PyRep)> = Vec::new();
    scene_types_map.push((
        PyRep::Integer(i64::from(inc.staging_solar_system_id)),
        PyRep::String("incursionStaging".into()),
    ));
    system_states.push((
        PyRep::Integer(i64::from(inc.staging_solar_system_id)),
        PyRep::String(inc.state.clone()),
    ));
    for &v_sys in &inc.vanguard_solar_system_ids {
        scene_types_map.push((
            PyRep::Integer(i64::from(v_sys)),
            PyRep::String("incursionLightInfestation".into()),
        ));
        system_states.push((
            PyRep::Integer(i64::from(v_sys)),
            PyRep::String(inc.state.clone()),
        ));
    }
    for &a_sys in &inc.assault_solar_system_ids {
        scene_types_map.push((
            PyRep::Integer(i64::from(a_sys)),
            PyRep::String("incursionMediumInfestation".into()),
        ));
        system_states.push((
            PyRep::Integer(i64::from(a_sys)),
            PyRep::String(inc.state.clone()),
        ));
    }
    scene_types_map.push((
        PyRep::Integer(i64::from(inc.hq_solar_system_id)),
        PyRep::String("incursionHeavyInfestation".into()),
    ));
    system_states.push((
        PyRep::Integer(i64::from(inc.hq_solar_system_id)),
        PyRep::String(inc.state.clone()),
    ));

    let sites_py: Vec<PyRep> = inc
        .sites
        .iter()
        .map(|s| {
            let available = !s.locked_until_low_influence || inc.mothership_spawned;
            PyRep::keyval([
                ("siteID", PyRep::String(s.site_id.clone())),
                ("dungeonID", PyRep::Integer(i64::from(s.dungeon_id))),
                ("dungeonName", PyRep::String(s.dungeon_name.clone())),
                ("solarSystemID", PyRep::Integer(i64::from(s.solar_system_id))),
                ("tier", PyRep::String(s.tier.clone())),
                ("minPilots", PyRep::Integer(s.min_pilots as i64)),
                (
                    "maxOptimalPilots",
                    PyRep::Integer(s.max_optimal_pilots as i64),
                ),
                ("baseIsk", PyRep::Integer(s.base_isk)),
                ("baseConcordLP", PyRep::Integer(s.base_concord_lp)),
                ("bossNpcBallID", PyRep::Integer(s.boss_npc_ball_id)),
                ("available", PyRep::Bool(available)),
            ])
        })
        .collect();

    PyRep::Dict(
        [
            ("taleID", PyRep::Integer(inc.tale_id)),
            ("templateID", PyRep::Integer(INCURSION_TALE_TEMPLATE_ID)),
            ("templateClassID", PyRep::String("worldEvents".into())),
            (
                "managerSolarSystemID",
                PyRep::Integer(i64::from(inc.staging_solar_system_id)),
            ),
            (
                "solar_system_id",
                PyRep::Integer(i64::from(inc.staging_solar_system_id)),
            ),
            (
                "locationID",
                PyRep::Integer(i64::from(inc.staging_solar_system_id)),
            ),
            (
                "constellationID",
                PyRep::Integer(i64::from(inc.constellation_id)),
            ),
            (
                "constellationName",
                PyRep::String(inc.constellation_name.clone()),
            ),
            ("influence", PyRep::Real(inc.influence)),
            ("state", PyRep::String(inc.state.clone())),
            ("systemState", PyRep::String(inc.state.clone())),
            ("systemStates", PyRep::Dict(system_states)),
            ("aggressorFactionID", PyRep::Integer(500_019)),
            ("templateNameID", PyRep::Integer(564035)),
            ("templateDescriptionID", PyRep::Integer(564036)),
            (
                "endTime",
                PyRep::Integer(inc.lockout_until_filetime.unwrap_or(0)),
            ),
            (
                "hasFinalEncounter",
                PyRep::Bool(inc.mothership_spawned && !inc.mothership_defeated),
            ),
            ("mothershipSpawned", PyRep::Bool(inc.mothership_spawned)),
            ("mothershipDefeated", PyRep::Bool(inc.mothership_defeated)),
            ("sceneTypesByLocationID", PyRep::Dict(scene_types_map)),
            ("sites", PyRep::List(sites_py)),
        ]
        .into_iter()
        .map(|(k, v)| (PyRep::String(k.into()), v))
        .collect(),
    )
}

/// Standard IEEE 802.3 CRC-32 (`0xEDB8_8320`) matching `CRC32::Generate` in `CachedObjectMgr.cpp:238`.
pub fn crc32_ieee(bytes: &[u8]) -> i32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    (!crc) as i32
}

/// Produces a deterministic lookup key for any `objectID` `PyRep` (`CachedObjectMgr::OIDToString`).
pub fn cache_object_key(object_id: &PyRep) -> String {
    match object_id {
        PyRep::String(s) | PyRep::Token(s) => s.clone(),
        PyRep::Tuple(items) => {
            let parts: Vec<String> = items.iter().map(cache_object_key).collect();
            format!("({})", parts.join(","))
        }
        PyRep::Integer(i) => i.to_string(),
        other => serde_json::to_string(other).unwrap_or_else(|_| format!("{other:?}")),
    }
}

/// Stored server-side cache entry for `objectCaching` (`P-3`).
#[derive(Debug, Clone, PartialEq)]
pub struct CachedObjectRecord {
    pub object_id: PyRep,
    pub timestamp: i64,
    pub version: i32,
    pub node_id: i64,
    pub shared: bool,
    pub compressed: bool,
    pub marshaled_bytes: Vec<u8>,
    pub payload: PyRep,
}

impl CachedObjectRecord {
    /// Encodes as V24 `carbon.common.script.net.objectCaching.CachedObject` (`objectCaching.pyj:772`).
    pub fn to_cached_object_pyrep(&self) -> PyRep {
        PyRep::Object {
            type_name: V24_CACHED_OBJECT_CLASS.into(),
            args: Box::new(PyRep::Tuple(vec![
                PyRep::Tuple(vec![
                    PyRep::Integer(self.timestamp),
                    PyRep::Integer(self.version as i64),
                ]),
                PyRep::None,
                PyRep::Integer(self.node_id),
                PyRep::Integer(if self.shared { 1 } else { 0 }),
                PyRep::Buffer(self.marshaled_bytes.clone()),
                PyRep::Integer(if self.compressed { 1 } else { 0 }),
                self.object_id.clone(),
            ])),
        }
    }

    /// Encodes as V24 `carbon.common.script.net.cachedObject.CachedObject` (`cachedObject.pyj:12`).
    pub fn to_cache_hint_pyrep(&self) -> PyRep {
        let mut fields = vec![
            self.object_id.clone(),
            PyRep::Integer(self.node_id),
            PyRep::Tuple(vec![
                PyRep::Integer(self.timestamp),
                PyRep::Integer(self.version as i64),
            ]),
        ];
        if !self.shared {
            fields.push(PyRep::Integer(0));
        }
        PyRep::Object {
            type_name: V24_CACHE_HINT_CLASS.into(),
            args: Box::new(PyRep::Tuple(fields)),
        }
    }

    /// Encodes as an inline V24 `carbon.common.script.net.objectCaching.CachedMethodCallResult` (`objectCaching.pyj:837`).
    pub fn to_cached_method_call_result_pyrep(
        &self,
        client_when: &str,
        session_info: Option<&str>,
    ) -> PyRep {
        let mut details = vec![(
            PyRep::String("versionCheck".into()),
            PyRep::Tuple(vec![
                PyRep::String(client_when.into()),
                PyRep::None,
                PyRep::None,
            ]),
        )];
        if let Some(si) = session_info {
            details.push((PyRep::String("sessionInfo".into()), PyRep::String(si.into())));
        }
        PyRep::Object {
            type_name: V24_CACHED_METHOD_CALL_RESULT_CLASS.into(),
            args: Box::new(PyRep::Tuple(vec![
                PyRep::Dict(details),
                PyRep::SubStream(Box::new(self.payload.clone())),
                PyRep::List(vec![
                    PyRep::Integer(self.timestamp),
                    PyRep::Integer(self.version as i64),
                ]),
            ])),
        }
    }

    /// Encodes as a hint-backed V24 `carbon.common.script.net.objectCaching.CachedMethodCallResult` (`objectCaching.pyj:837`).
    pub fn to_cached_method_call_hint_pyrep(&self, version_check: &str) -> PyRep {
        PyRep::Object {
            type_name: V24_CACHED_METHOD_CALL_RESULT_CLASS.into(),
            args: Box::new(PyRep::Tuple(vec![
                PyRep::Dict(vec![(
                    PyRep::String("versionCheck".into()),
                    PyRep::String(version_check.into()),
                )]),
                self.to_cache_hint_pyrep(),
                PyRep::None,
            ])),
        }
    }
}

/// Target scope for server-initiated client notifications (`P-5`, `EntityList::Multicast`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationTarget {
    Character(i64),
    Corporation(i64),
    Alliance(i64),
    Fleet(i64),
    SolarSystem(u32),
    Station(i64),
    All,
}

/// Queued binary-marshaled `MachoPacket` (`Notification` = `12`) ready for delivery (`P-5`).
#[derive(Debug, Clone)]
pub struct PendingMachoNotification {
    pub seq_id: u64,
    pub recipient_char_id: i64,
    pub event: String,
    pub id_type: String,
    pub args: Vec<PyRep>,
    pub packet: MachoPacket,
    pub marshaled_packet: Vec<u8>,
    pub created_filetime: i64,
    pub scene_scope: Option<crate::outbound_sequencer::OutboundSceneScope>,
}

impl PendingMachoNotification {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        seq_id: u64,
        recipient_char_id: i64,
        event: impl Into<String>,
        id_type: impl Into<String>,
        args: Vec<PyRep>,
        packet: MachoPacket,
        marshaled_packet: Vec<u8>,
        created_filetime: i64,
    ) -> Self {
        Self {
            seq_id,
            recipient_char_id,
            event: event.into(),
            id_type: id_type.into(),
            args,
            packet,
            marshaled_packet,
            created_filetime,
            scene_scope: None,
        }
    }
}

/// Maximum queued real-time notifications per online character (`R51-P1-3`).
pub const MAX_PENDING_NOTIFICATIONS_PER_CHAR: usize = 128;

/// Hard ceiling for notifications emitted to the active RPC caller during a single in-flight RPC (`#850` / `B12`).
pub const MAX_ACTIVE_RPC_NOTIFICATIONS_PER_CHAR: usize = 4_096;

pub use super::dispatch_active_char::{
    active_dispatch_char, dispatch_scope_from_db, dispatch_scope_from_trait,
    is_active_dispatch_char, DispatchScope,
};
use super::dispatch_active_char::StagedDispatchNotification;

pub(crate) fn current_dispatch_staging_scope_liveness(
    scope: Option<&DispatchScope>,
    pend: Option<&dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
) -> Option<(u64, std::sync::Weak<()>)> {
    let scope = scope?;
    let pend_ptr = pend.map(pending_notifications_ptr);
    let stage = scope.stage.lock().unwrap_or_else(|e| e.into_inner());
    stage
        .matches_target(pend_ptr, notify_tx)
        .then(|| (stage.scope_id, std::sync::Arc::downgrade(&stage.scope_liveness)))
}

pub(crate) fn with_matching_dispatch_transitioned_chars<R>(
    scope: Option<&DispatchScope>,
    pend: Option<&dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    f: impl FnOnce(&mut HashSet<i64>) -> R,
) -> Option<R> {
    let scope = scope?;
    let pend_ptr = pend.map(pending_notifications_ptr);
    let mut stage = scope.stage.lock().unwrap_or_else(|e| e.into_inner());
    stage
        .matches_target(pend_ptr, notify_tx)
        .then(|| f(&mut stage.transitioned_chars))
}

#[inline]
pub(crate) fn pending_notifications_ptr(
    pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
) -> usize {
    pend as *const dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>
        as *const () as usize
}

pub(crate) fn current_dispatch_staging_scope_id(
    scope: Option<&DispatchScope>,
    pend: Option<&dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
) -> Option<u64> {
    let scope = scope?;
    let pend_ptr = pend.map(pending_notifications_ptr);
    let stage = scope.stage.lock().unwrap_or_else(|e| e.into_inner());
    stage.matches_target(pend_ptr, notify_tx).then_some(stage.scope_id)
}

pub(crate) fn is_staging_dispatch_notifications(
    scope: Option<&DispatchScope>,
    pend: Option<&dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
) -> bool {
    current_dispatch_staging_scope_id(scope, pend, notify_tx).is_some()
}

pub(crate) fn try_stage_dispatch_notification(
    scope: Option<&DispatchScope>,
    pend: Option<&dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    notif: &PendingMachoNotification,
    explicit_queue_cap: Option<usize>,
) -> bool {
    let Some(scope) = scope else {
        return false;
    };
    let pend_ptr = pend.map(pending_notifications_ptr);
    let mut stage = scope.stage.lock().unwrap_or_else(|e| e.into_inner());
    if !stage.matches_target(pend_ptr, notify_tx) {
        return false;
    }
    stage.staged.push(StagedDispatchNotification {
        write_queue: pend.is_some(),
        send_tx: notify_tx.is_some(),
        notif: notif.clone(),
        explicit_queue_cap,
    });
    true
}

pub(crate) fn clear_staged_notifications_for_char(
    scope: Option<&DispatchScope>,
    pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    char_id: i64,
) {
    let Some(scope) = scope else {
        return;
    };
    let pend_ptr = pending_notifications_ptr(pend);
    let mut stage = scope.stage.lock().unwrap_or_else(|e| e.into_inner());
    if stage.target_pend_ptr == pend_ptr {
        stage.staged.retain(|item| item.notif.recipient_char_id != char_id);
    }
}

pub(crate) fn find_staged_notification_by_seq(
    scope: Option<&DispatchScope>,
    pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    seq_id: u64,
) -> Option<PendingMachoNotification> {
    let scope = scope?;
    let pend_ptr = pending_notifications_ptr(pend);
    let stage = scope.stage.lock().unwrap_or_else(|e| e.into_inner());
    (stage.target_pend_ptr == pend_ptr)
        .then(|| {
            stage
                .staged
                .iter()
                .find(|item| item.notif.seq_id == seq_id)
                .map(|i| i.notif.clone())
        })
        .flatten()
}

pub(crate) fn insert_before_staged_seq_or_stage(
    scope: Option<&DispatchScope>,
    db: &eve_db::WorldRepository,
    pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    notify_tx: &tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>,
    seq_id: u64,
    notif: &mut PendingMachoNotification,
) -> Option<u64> {
    let pend_ptr = pending_notifications_ptr(pend);
    let new_tail_seq = scope.and_then(|s| {
        let mut stage = s.stage.lock().unwrap_or_else(|e| e.into_inner());
        if stage.target_pend_ptr != pend_ptr {
            return None;
        }
        let pos = stage.staged.iter().position(|i| i.notif.seq_id == seq_id)?;
        let tail_seq = db.next_notification_seq_id();
        notif.seq_id = seq_id;
        stage.staged[pos].notif.seq_id = tail_seq;
        stage.staged.insert(
            pos,
            StagedDispatchNotification {
                write_queue: true,
                send_tx: true,
                notif: notif.clone(),
                explicit_queue_cap: None,
            },
        );
        Some(tail_seq)
    });
    if new_tail_seq.is_none() {
        let _ = try_stage_dispatch_notification(scope, Some(pend), Some(notify_tx), notif, None);
    }
    new_tail_seq
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_pending_notification(
    seq_id: u64,
    cid: i64,
    uid: Option<u64>,
    event: &str,
    id_type: &str,
    args: Vec<PyRep>,
    now_ft: i64,
) -> PendingMachoNotification {
    let (pkt, raw) = ServerContext::build_macho_notification_packet(cid, uid, event, id_type, args.clone());
    PendingMachoNotification::new(seq_id, cid, event, id_type, args, pkt, raw, now_ft)
}

#[inline]
fn pending_queue_cap_for_char(
    scope: Option<&DispatchScope>,
    char_id: i64,
    explicit_queue_cap: Option<usize>,
) -> usize {
    explicit_queue_cap.unwrap_or_else(|| {
        if is_active_dispatch_char(scope, char_id) {
            MAX_ACTIVE_RPC_NOTIFICATIONS_PER_CHAR
        } else {
            MAX_PENDING_NOTIFICATIONS_PER_CHAR
        }
    })
}

fn append_pending_batch_for_char<'a>(
    queue: &mut Vec<PendingMachoNotification>,
    items: &[(usize, usize)],
    get_notif: impl Fn(usize) -> &'a PendingMachoNotification,
) {
    let mut existing_drop = 0usize;
    let existing_len = queue.len();
    let mut tail: std::collections::VecDeque<usize> = std::collections::VecDeque::with_capacity(
        items.len().min(MAX_ACTIVE_RPC_NOTIFICATIONS_PER_CHAR),
    );
    for &(idx, raw_cap) in items {
        let cap = raw_cap.max(1);
        let cur_len = (existing_len - existing_drop) + tail.len();
        let need = cur_len.saturating_sub(cap - 1);
        if need > 0 {
            let take_existing = need.min(existing_len - existing_drop);
            existing_drop += take_existing;
            let rem = need - take_existing;
            if rem > 0 {
                tail.drain(..rem);
            }
        }
        tail.push_back(idx);
    }
    if existing_drop > 0 {
        queue.drain(..existing_drop);
    }
    queue.reserve(tail.len());
    for idx in tail {
        queue.push(get_notif(idx).clone());
    }
}

pub(crate) fn enqueue_or_stage_pending_batch(
    scope: Option<&DispatchScope>,
    pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    notify_tx: &tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>,
    notifs: &[PendingMachoNotification],
) {
    if notifs.is_empty() {
        return;
    }
    let pend_ptr = pending_notifications_ptr(pend);
    let staged = scope.is_some_and(|s| {
        let mut stage = s.stage.lock().unwrap_or_else(|e| e.into_inner());
        if !stage.matches_target(Some(pend_ptr), Some(notify_tx)) {
            return false;
        }
        stage.staged.reserve(notifs.len());
        for notif in notifs {
            stage.staged.push(StagedDispatchNotification {
                write_queue: true,
                send_tx: true,
                notif: notif.clone(),
                explicit_queue_cap: None,
            });
        }
        true
    });
    if staged {
        return;
    }
    let mut queues = pend.write().unwrap_or_else(|e| e.into_inner());
    if notifs.len() == 1 {
        let notif = &notifs[0];
        push_pending_notification_capped(
            scope,
            queues.entry(notif.recipient_char_id).or_default(),
            notif.clone(),
        );
        let _ = notify_tx.send((notif.recipient_char_id, notif.clone()));
        return;
    }
    let mut by_char: HashMap<i64, Vec<(usize, usize)>> = HashMap::new();
    for (idx, notif) in notifs.iter().enumerate() {
        let cid = notif.recipient_char_id;
        let cap = pending_queue_cap_for_char(scope, cid, None);
        by_char.entry(cid).or_default().push((idx, cap));
    }
    for (cid, indices) in by_char {
        let queue = queues.entry(cid).or_default();
        append_pending_batch_for_char(queue, &indices, |idx| &notifs[idx]);
    }
    for notif in notifs {
        let _ = notify_tx.send((notif.recipient_char_id, notif.clone()));
    }
}

fn has_staged_notification_for_char_and_id(
    scope: Option<&DispatchScope>,
    pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    char_id: i64,
    event: &str,
    notification_id: i64,
) -> bool {
    let Some(scope) = scope else {
        return false;
    };
    let pend_ptr = pending_notifications_ptr(pend);
    let stage = scope.stage.lock().unwrap_or_else(|e| e.into_inner());
    stage.target_pend_ptr == pend_ptr
        && stage.staged.iter().any(|item| {
            item.notif.recipient_char_id == char_id
                && item.notif.event == event
                && item.notif.args.first() == Some(&PyRep::Integer(notification_id))
        })
}

pub(crate) fn flush_staged_dispatch_notifications(
    scope: Option<&DispatchScope>,
    pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    notify_tx: &tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>,
) {
    let Some(scope_ref) = scope else {
        return;
    };
    let pend_ptr = pending_notifications_ptr(pend);
    let items = {
        let mut stage = scope_ref.stage.lock().unwrap_or_else(|e| e.into_inner());
        if stage.target_pend_ptr == pend_ptr {
            std::mem::take(&mut stage.staged)
        } else {
            Vec::new()
        }
    };
    if items.is_empty() {
        return;
    }
    let has_queue_writes = items.iter().any(|item| item.write_queue);
    if has_queue_writes {
        let mut queues = pend.write().unwrap_or_else(|e| e.into_inner());
        if items.len() == 1 {
            let item = &items[0];
            let queue = queues.entry(item.notif.recipient_char_id).or_default();
            push_pending_notification_with_cap(
                scope,
                queue,
                item.notif.clone(),
                item.explicit_queue_cap,
            );
        } else {
            let mut by_char: HashMap<i64, Vec<(usize, usize)>> = HashMap::new();
            for (idx, item) in items.iter().enumerate() {
                if item.write_queue {
                    let cid = item.notif.recipient_char_id;
                    let cap = pending_queue_cap_for_char(scope, cid, item.explicit_queue_cap);
                    by_char.entry(cid).or_default().push((idx, cap));
                }
            }
            for (cid, indices) in by_char {
                let queue = queues.entry(cid).or_default();
                append_pending_batch_for_char(queue, &indices, |idx| &items[idx].notif);
            }
        }
        for item in items {
            if item.send_tx {
                let _ = notify_tx.send((item.notif.recipient_char_id, item.notif));
            }
        }
        return;
    }
    for item in items {
        if item.send_tx {
            let _ = notify_tx.send((item.notif.recipient_char_id, item.notif));
        }
    }
}

#[inline]
pub(crate) fn assign_fallback_seq_id_if_zero(
    queue: &[PendingMachoNotification],
    notif: &mut PendingMachoNotification,
) {
    if notif.seq_id == 0 {
        notif.seq_id = queue
            .iter()
            .map(|n| n.seq_id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
    }
}

fn push_pending_notification_with_cap(
    scope: Option<&DispatchScope>,
    queue: &mut Vec<PendingMachoNotification>,
    mut notif: PendingMachoNotification,
    explicit_queue_cap: Option<usize>,
) {
    if let Some(cap) = explicit_queue_cap {
        assign_fallback_seq_id_if_zero(queue, &mut notif);
        let cap = cap.max(1);
        if queue.len() >= cap {
            let evict = queue.len() + 1 - cap;
            queue.drain(..evict);
        }
        queue.push(notif);
    } else {
        push_pending_notification_capped(scope, queue, notif);
    }
}

pub(crate) fn push_or_stage_pending_notification(
    scope: Option<&DispatchScope>,
    pend: Option<&dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    mut notif: PendingMachoNotification,
    explicit_queue_cap: Option<usize>,
) {
    if try_stage_dispatch_notification(scope, pend, notify_tx, &notif, explicit_queue_cap) {
        return;
    }
    let cid = notif.recipient_char_id;
    if let Some(pend) = pend {
        let mut queues = pend.write().unwrap_or_else(|e| e.into_inner());
        let queue = queues.entry(cid).or_default();
        assign_fallback_seq_id_if_zero(queue, &mut notif);
        push_pending_notification_with_cap(scope, queue, notif.clone(), explicit_queue_cap);
    }
    if let Some(tx) = notify_tx {
        let _ = tx.send((cid, notif));
    }
}

/// Pushes `notif` into `queue`, evicting the oldest entry if the per-character cap is reached.
/// When `notif.recipient_char_id` is the active `dispatch_rpc` caller (`#850`), all notifications emitted
/// by the in-flight RPC are preserved up to [`MAX_ACTIVE_RPC_NOTIFICATIONS_PER_CHAR`] until the post-RPC drain.
pub fn push_pending_notification_capped(
    scope: Option<&DispatchScope>,
    queue: &mut Vec<PendingMachoNotification>,
    mut notif: PendingMachoNotification,
) {
    assign_fallback_seq_id_if_zero(queue, &mut notif);
    let cap = if is_active_dispatch_char(scope, notif.recipient_char_id) {
        MAX_ACTIVE_RPC_NOTIFICATIONS_PER_CHAR
    } else {
        MAX_PENDING_NOTIFICATIONS_PER_CHAR
    };
    if queue.len() >= cap {
        let evict = queue.len() + 1 - cap;
        queue.drain(..evict);
    }
    queue.push(notif);
}

/// Persistent notification inbox record for `notificationMgr` (`NotificationMgrService.cpp:66-90`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NotificationRecord {
    pub notification_id: i64,
    pub type_id: i32,
    pub group_id: i32,
    pub sender_id: i64,
    pub receiver_id: i64,
    pub processed: bool,
    pub created: i64,
    pub data: String,
    pub deleted: bool,
    pub interacted: bool,
}

/// Returns true if `flag` represents a corporation hangar (`CorpSAG1..7` = `116..=122`), `CorpDeliveries` (`62`), or `CapsuleerDeliveries` (`187`).
pub fn is_corp_hangar_flag(flag: eve_db::InventoryFlag) -> bool {
    matches!(flag as i64, 62 | 116..=122 | 187)
}

impl ServerContext {
    pub fn is_corp_hangar_flag(flag: eve_db::InventoryFlag) -> bool {
        is_corp_hangar_flag(flag)
    }
}

impl ServerContext {
    /// Builds the `("Method Call", "server", (service, method))` cache `objectID` tuple.
    pub fn method_call_object_id(service: &str, method: &str) -> PyRep {
        PyRep::Tuple(vec![
            PyRep::String("Method Call".into()),
            PyRep::String("server".into()),
            PyRep::Tuple(vec![
                PyRep::String(service.into()),
                PyRep::String(method.into()),
            ]),
        ])
    }

    /// Stores or updates a cached object in `self.object_cache`, computing its IEEE CRC32 version
    /// and advancing the BlueOS filetime timestamp monotonically even across invalidations (`R51-P1-4`).
    pub fn put_cached_object(
        &self,
        object_id: PyRep,
        payload: PyRep,
        shared: bool,
    ) -> CachedObjectRecord {
        let key = cache_object_key(&object_id);
        let marshaled_bytes = marshal::encode(&payload);
        let version = crc32_ieee(&marshaled_bytes);
        let now_ticks = self.now_blueos_filetime_ticks();
        let mut cache = self.object_cache.write().unwrap_or_else(|e| e.into_inner());
        let mut ts_map = self
            .object_cache_timestamps
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let prev_ts = cache
            .get(&key)
            .map(|prev| prev.timestamp)
            .or_else(|| ts_map.get(&key).copied());
        let timestamp = prev_ts
            .map(|pts| now_ticks.max(pts + 1))
            .unwrap_or(now_ticks);
        ts_map.insert(key.clone(), timestamp);
        let compressed = marshaled_bytes.first().copied() == Some(eve_proto::ZLIB_HEADER_BYTE);
        let rec = CachedObjectRecord {
            object_id,
            timestamp,
            version,
            node_id: 888_444,
            shared,
            compressed,
            marshaled_bytes,
            payload,
        };
        cache.insert(key, rec.clone());
        rec
    }

    /// Invalidates a cached object by its `objectID`, returning `true` if an entry was removed.
    pub fn invalidate_cached_object(&self, object_id: &PyRep) -> bool {
        let key = cache_object_key(object_id);
        let mut cache = self.object_cache.write().unwrap_or_else(|e| e.into_inner());
        if let Some(removed) = cache.remove(&key) {
            self.object_cache_timestamps
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(key)
                .and_modify(|ts| *ts = (*ts).max(removed.timestamp))
                .or_insert(removed.timestamp);
            true
        } else {
            false
        }
    }

    /// Invalidates a cached method call `("Method Call", "server", (service, method))`.
    pub fn invalidate_cached_method(&self, service: &str, method: &str) -> bool {
        let oid = Self::method_call_object_id(service, method);
        self.invalidate_cached_object(&oid)
    }

    /// Wraps a service method result in V24 `carbon.common.script.net.objectCaching.CachedMethodCallResult`
    /// and registers it in `self.object_cache`.
    pub fn cache_method_call_result(
        &self,
        service: &str,
        method: &str,
        payload: PyRep,
        client_when: &str,
        session_info: Option<&str>,
    ) -> PyRep {
        let oid = Self::method_call_object_id(service, method);
        let rec = self.put_cached_object(oid, payload, true);
        rec.to_cached_method_call_result_pyrep(client_when, session_info)
    }

    /// Retrieves a cached object or lazily populates backed SDE/DB cache objects (`R51-P1-1`).
    pub fn get_or_populate_cached_object(
        &self,
        object_id: &PyRep,
        shared: bool,
    ) -> Option<CachedObjectRecord> {
        let key = cache_object_key(object_id);
        if let Some(existing) = self
            .object_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return Some(existing);
        }

        let synthesized = match key.as_str() {
            "(Method Call,server,(config,GetUnits))"
            | "config.Units"
            | "config.BulkData.units" => Some(self.build_config_units_payload()),
            "(Method Call,server,(marketProxy,GetMarketGroups))" | "config.MarketGroups" => {
                let mut mgs: Vec<&eve_sde::MarketGroupInfo> =
                    self.sde.market_groups.values().collect();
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
                Some(PyRep::rowset(
                    vec![
                        "marketGroupID",
                        "parentGroupID",
                        "marketGroupName",
                        "description",
                        "iconID",
                        "hasTypes",
                    ],
                    rows,
                ))
            }
            "config.Groups" => {
                let mut grps: Vec<&eve_sde::GroupInfo> = self.sde.groups.values().collect();
                grps.sort_by_key(|g| g.group_id);
                let rows = grps
                    .into_iter()
                    .map(|g| {
                        vec![
                            PyRep::Integer(g.group_id as i64),
                            PyRep::Integer(g.category_id as i64),
                            PyRep::String(g.name.clone()),
                            PyRep::None,
                            PyRep::Integer(i64::from(g.use_base_price)),
                            PyRep::Integer(i64::from(g.anchored)),
                            PyRep::Integer(i64::from(g.anchorable)),
                            PyRep::Integer(i64::from(g.fittable_non_singleton)),
                            PyRep::Integer(i64::from(g.published)),
                        ]
                    })
                    .collect();
                Some(PyRep::rowset(
                    vec![
                        "groupID",
                        "categoryID",
                        "groupName",
                        "iconID",
                        "useBasePrice",
                        "anchored",
                        "anchorable",
                        "fittableNonSingleton",
                        "published",
                    ],
                    rows,
                ))
            }
            "config.Categories" => {
                let mut cats: Vec<&eve_sde::CategoryInfo> = self.sde.categories.values().collect();
                cats.sort_by_key(|c| c.category_id);
                let rows = cats
                    .into_iter()
                    .map(|c| {
                        vec![
                            PyRep::Integer(c.category_id as i64),
                            PyRep::String(c.name.clone()),
                            PyRep::None,
                            PyRep::Integer(i64::from(c.published)),
                        ]
                    })
                    .collect();
                Some(PyRep::rowset(
                    vec!["categoryID", "categoryName", "iconID", "published"],
                    rows,
                ))
            }
            "config.StaticOwners" => {
                let mut rows = Vec::new();
                let mut fac_ids: Vec<u32> = self.sde.factions.keys().copied().collect();
                fac_ids.sort_unstable();
                for fid in fac_ids {
                    if let Some(fac) = self.sde.factions.get(&fid) {
                        rows.push(vec![
                            PyRep::Integer(fid as i64),
                            PyRep::String(fac.name.clone()),
                            PyRep::Integer(30),
                        ]);
                    }
                }
                let mut corp_ids: Vec<i64> = self.sde.npc_corporations.keys().copied().collect();
                corp_ids.sort_unstable();
                for cid in corp_ids {
                    if let Some(corp) = self.sde.npc_corporations.get(&cid) {
                        rows.push(vec![
                            PyRep::Integer(cid),
                            PyRep::String(corp.name.clone()),
                            PyRep::Integer(2),
                        ]);
                    }
                }
                Some(PyRep::rowset(
                    vec!["ownerID", "ownerName", "typeID"],
                    rows,
                ))
            }
            "(Method Call,server,(stationSvc,GetAllianceSystems))" => {
                let rows = self.db.with_snapshot(|snap| {
                    let mut out = Vec::new();
                    let mut sys_ids: Vec<u32> = snap.system_states.keys().copied().collect();
                    sys_ids.sort_unstable();
                    for sid in sys_ids {
                        if let Some(st) = snap.system_states.get(&sid) {
                            if let Some(aid) = st.sov_alliance_id {
                                out.push(vec![
                                    PyRep::Integer(sid as i64),
                                    PyRep::Integer(aid),
                                ]);
                            }
                        }
                    }
                    out
                });
                Some(PyRep::rowset(vec!["solarSystemID", "allianceID"], rows))
            }
            "config.Races" | "charCreationInfo.races" => {
                let mut races: Vec<&eve_sde::RaceInfo> = self.sde.races.values().collect();
                races.sort_by_key(|r| r.race_id);
                let rows = races
                    .into_iter()
                    .map(|r| {
                        vec![
                            PyRep::Integer(r.race_id as i64),
                            PyRep::String(r.name.clone()),
                            PyRep::String(r.name.clone()),
                            PyRep::None,
                            PyRep::String(r.name.clone()),
                        ]
                    })
                    .collect();
                Some(PyRep::rowset(
                    vec!["raceID", "raceName", "description", "iconID", "shortDescription"],
                    rows,
                ))
            }
            "config.Bloodlines" | "charCreationInfo.bloodlines" => {
                let mut bls: Vec<&eve_sde::BloodlineInfo> = self.sde.bloodlines.values().collect();
                bls.sort_by_key(|b| b.bloodline_id);
                let rows = bls
                    .into_iter()
                    .map(|b| {
                        vec![
                            PyRep::Integer(b.bloodline_id as i64),
                            PyRep::String(b.name.clone()),
                            PyRep::Integer(b.race_id as i64),
                            PyRep::Integer(b.corporation_id),
                        ]
                    })
                    .collect();
                Some(PyRep::rowset(
                    vec!["bloodlineID", "bloodlineName", "raceID", "corporationID"],
                    rows,
                ))
            }
            "config.Ancestries" | "charCreationInfo.ancestries" => {
                let mut ancs: Vec<&eve_sde::AncestryInfo> = self.sde.ancestries.values().collect();
                ancs.sort_by_key(|a| a.ancestry_id);
                let rows = ancs
                    .into_iter()
                    .map(|a| {
                        vec![
                            PyRep::Integer(a.ancestry_id as i64),
                            PyRep::String(a.name.clone()),
                            PyRep::Integer(a.bloodline_id as i64),
                        ]
                    })
                    .collect();
                Some(PyRep::rowset(
                    vec!["ancestryID", "ancestryName", "bloodlineID"],
                    rows,
                ))
            }
            "config.Schools" | "charCreationInfo.schools" => {
                let mut schs: Vec<&eve_sde::SchoolInfo> = self.sde.schools.values().collect();
                schs.sort_by_key(|s| s.school_id);
                let rows = schs
                    .into_iter()
                    .map(|s| {
                        vec![
                            PyRep::Integer(s.school_id as i64),
                            PyRep::String(s.name.clone()),
                            PyRep::Integer(s.race_id as i64),
                            PyRep::Integer(s.corporation_id),
                            PyRep::Integer(s.station_id),
                            PyRep::Integer(s.solar_system_id as i64),
                        ]
                    })
                    .collect();
                Some(PyRep::rowset(
                    vec![
                        "schoolID",
                        "schoolName",
                        "raceID",
                        "corporationID",
                        "stationID",
                        "solarSystemID",
                    ],
                    rows,
                ))
            }
            _ => None,
        }?;

        Some(self.put_cached_object(object_id.clone(), synthesized, shared))
    }

    /// Builds the `config.GetUnits` `util.IndexRowset` keyed by `unitID` (`ConfigDB.cpp:332-341`).
    pub fn build_config_units_payload(&self) -> PyRep {
        let units: &[(i64, &str, &str)] = &[
            (1, "Length", "m"),
            (2, "Mass", "kg"),
            (3, "Time", "sec"),
            (4, "Electric Current", "A"),
            (5, "Temperature", "K"),
            (9, "Volume", "m3"),
            (10, "Speed", "m/sec"),
            (101, "Milliseconds", "s"),
            (102, "Millimeters", "mm"),
            (104, "Multiplier", "x"),
            (105, "Percentage", "%"),
            (106, "Teraflops", "tf"),
            (107, "MegaWatts", "MW"),
            (108, "Inverse Absolute Percent", "%"),
            (109, "Modifier Percent", "%"),
            (111, "Inversed Modifier Percent", "%"),
            (113, "Hitpoints", "HP"),
            (114, "capacitor units", "GJ"),
            (115, "groupID", "groupID"),
            (116, "typeID", "typeID"),
            (117, "Sizeclass", "1=small 2=medium 3=l"),
            (119, "attributeID", "attributeID"),
            (121, "realPercent", "%"),
            (122, "Fitting slots", ""),
            (133, "ISK", "ISK"),
            (134, "m3/hour", "m3/h"),
            (139, "Bonus", "+"),
            (140, "Level", "Level"),
            (141, "Hardpoints", "hardpoints"),
        ];
        let items = units
            .iter()
            .map(|&(id, name, disp)| {
                (
                    PyRep::Integer(id),
                    vec![
                        PyRep::Integer(id),
                        PyRep::String(name.into()),
                        PyRep::String(disp.into()),
                    ],
                )
            })
            .collect();
        PyRep::index_rowset("unitID", vec!["unitID", "unitName", "displayName"], items)
    }

    /// Returns `true` if `character_id` (owned by `user_id`) currently has an active online session (`R51-P1-3`).
    pub fn is_character_online(&self, character_id: i64, user_id: u64) -> bool {
        self.db
            .get_online_session(user_id)
            .is_some_and(|os| os.character_id == Some(character_id))
    }

    /// Resolves online target `(character_id, user_id)` pairs from a [`NotificationTarget`] (`R51-P1-3`).
    pub fn resolve_notification_recipients(
        &self,
        target: &NotificationTarget,
    ) -> Vec<(i64, Option<u64>)> {
        let candidates: Vec<(i64, u64)> = self.db.with_snapshot(|snap| {
            let mut out = Vec::new();
            match target {
                NotificationTarget::Character(cid) => {
                    if let Some(c) = snap.characters.get(cid) {
                        out.push((*cid, c.user_id));
                    }
                }
                NotificationTarget::Corporation(corp_id) => {
                    for c in snap.characters.values() {
                        if c.corporation_id == *corp_id {
                            out.push((c.character_id, c.user_id));
                        }
                    }
                }
                NotificationTarget::Alliance(ally_id) => {
                    for c in snap.characters.values() {
                        if c.alliance_id == Some(*ally_id) {
                            out.push((c.character_id, c.user_id));
                        }
                    }
                }
                NotificationTarget::Fleet(fleet_id) => {
                    if let Some(f) = snap.fleets.get(fleet_id) {
                        for &cid in &f.members {
                            if let Some(c) = snap.characters.get(&cid) {
                                out.push((cid, c.user_id));
                            }
                        }
                    }
                }
                NotificationTarget::SolarSystem(sys_id) => {
                    for c in snap.characters.values() {
                        if c.solar_system_id == *sys_id {
                            out.push((c.character_id, c.user_id));
                        }
                    }
                }
                NotificationTarget::Station(station_id) => {
                    for c in snap.characters.values() {
                        if c.station_id == Some(*station_id)
                            || c.structure_id == Some(*station_id)
                        {
                            out.push((c.character_id, c.user_id));
                        }
                    }
                }
                NotificationTarget::All => {
                    for c in snap.characters.values() {
                        out.push((c.character_id, c.user_id));
                    }
                }
            }
            out
        });
        let mut out: Vec<(i64, Option<u64>)> = candidates
            .into_iter()
            .filter(|&(cid, uid)| self.is_character_online(cid, uid))
            .map(|(cid, uid)| (cid, Some(uid)))
            .collect();
        out.sort_by_key(|(cid, _)| *cid);
        out.dedup_by_key(|(cid, _)| *cid);
        out
    }

    /// Constructs a `MachoPacket` (`Notification` = `12`) targeting a client-side service
    /// (e.g. `target.FailLockTarget(targetID)`) via `MachoAddress::Client { service: Some(..) }` (`#1082`).
    pub fn build_macho_service_call_packet(
        node_id: u64,
        client_id: u64,
        user_id: Option<u64>,
        service: &str,
        method: &str,
        args: Vec<PyRep>,
    ) -> MachoPacket {
        let stream_payload = PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(0),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::String(method.to_string()),
                PyRep::Tuple(args),
            ]))),
        ])]);
        MachoPacket {
            packet_type: MachoPacketType::Notification,
            source: MachoAddress::Node {
                node_id,
                service: None,
                call_id: 0,
            },
            destination: MachoAddress::Client {
                client_id,
                call_id: 0,
                service: Some(service.to_string()),
            },
            user_id,
            payload: stream_payload,
            named_payload: HashMap::new(),
        }
    }

    /// Constructs a `MachoPacket` (`Notification` = `12`) and encodes it into binary `eveMarshal` wire bytes.
    pub fn build_macho_notification_packet(
        recipient_char_id: i64,
        user_id: Option<u64>,
        event: &str,
        id_type: &str,
        args: Vec<PyRep>,
    ) -> (MachoPacket, Vec<u8>) {
        if let Some(service) = id_type.strip_prefix("service:") {
            let pkt = Self::build_macho_service_call_packet(
                888_444,
                recipient_char_id.max(0) as u64,
                user_id,
                service,
                event,
                args,
            );
            let marshaled = marshal::encode(&pkt.to_pyrep());
            return (pkt, marshaled);
        }
        let stream_payload = PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(0),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::Integer(0),
                PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(args)]),
            ]))),
        ])]);
        let pkt = MachoPacket {
            packet_type: MachoPacketType::Notification,
            source: MachoAddress::Node { node_id: 888_444, service: None, call_id: 0 },
            destination: MachoAddress::Broadcast {
                broadcast_id: event.to_string(),
                id_type: id_type.to_string(),
                narrowcast: vec![recipient_char_id.max(0) as u64],
            },
            user_id,
            payload: stream_payload,
            named_payload: HashMap::new(),
        };
        let marshaled = marshal::encode(&pkt.to_pyrep());
        (pkt, marshaled)
    }

    /// Constructs a `MachoPacket` (`CallRsp` = `7`) and encodes it into binary `eveMarshal` wire bytes (`Z-1`).
    pub fn build_macho_call_response_packet(
        source_service: Option<&str>,
        dest_client_id: u64,
        call_id: u64,
        user_id: Option<u64>,
        value: PyRep,
    ) -> (MachoPacket, Vec<u8>) {
        let pkt = MachoPacket {
            packet_type: MachoPacketType::CallRsp,
            source: MachoAddress::Node { node_id: 888_444, service: source_service.map(str::to_string), call_id },
            destination: MachoAddress::Client { client_id: dest_client_id, call_id, service: None },
            user_id,
            payload: PyRep::Tuple(vec![PyRep::SubStream(Box::new(value))]),
            named_payload: HashMap::new(),
        };
        let marshaled = marshal::encode(&pkt.to_pyrep());
        (pkt, marshaled)
    }

    /// Constructs a `MachoPacket` (`ErrorResponse` = `15`) and encodes it into binary `eveMarshal` wire bytes (`Z-1`).
    pub fn build_macho_error_response_packet(
        source_service: Option<&str>,
        dest_client_id: u64,
        call_id: u64,
        user_id: Option<u64>,
        error_code: &str,
        error_message: &str,
    ) -> (MachoPacket, Vec<u8>) {
        let pkt = MachoPacket {
            packet_type: MachoPacketType::ErrorResponse,
            source: MachoAddress::Node { node_id: 888_444, service: source_service.map(str::to_string), call_id },
            destination: MachoAddress::Client { client_id: dest_client_id, call_id, service: None },
            user_id,
            payload: PyRep::Tuple(vec![
                PyRep::Integer(MachoPacketType::CallReq as i64),
                PyRep::Integer(1),
                PyRep::Tuple(vec![PyRep::SubStream(Box::new(PyRep::keyval([
                    ("code", PyRep::String(error_code.to_string())),
                    ("message", PyRep::String(error_message.to_string())),
                ])))]),
            ]),
            named_payload: HashMap::new(),
        };
        let marshaled = marshal::encode(&pkt.to_pyrep());
        (pkt, marshaled)
    }

    /// Emits a binary-marshaled `MachoPacket` notification to all online recipients matching `target` (`P-5`, `R51-P1-3`).
    #[track_caller] pub fn notify(
        &self,
        target: NotificationTarget,
        event: &str,
        id_type: &str,
        args: Vec<PyRep>,
    ) -> Vec<PendingMachoNotification> {
        let default_scope = self.default_notify_scene_scope(&target);
        self.notify_in_scene(target, event, id_type, args, default_scope)
    }

    /// Scene-scoped variant of [`Self::notify`], tagging emitted notifications with
    /// [`crate::outbound_sequencer::OutboundSceneScope`] so `outbound_sequencer` drops stale-epoch
    /// or mismatched-scene frames and holds newer-epoch frames until scene entry (`#1190` RB3).
    #[track_caller] pub fn notify_in_scene(
        &self,
        target: NotificationTarget,
        event: &str,
        id_type: &str,
        args: Vec<PyRep>,
        scene_scope: Option<crate::outbound_sequencer::OutboundSceneScope>,
    ) -> Vec<PendingMachoNotification> {
        self.notify_inner(target, event, id_type, args, scene_scope)
    }

    #[track_caller] fn notify_inner(
        &self,
        target: NotificationTarget,
        event: &str,
        id_type: &str,
        args: Vec<PyRep>,
        scene_scope: Option<crate::outbound_sequencer::OutboundSceneScope>,
    ) -> Vec<PendingMachoNotification> {
        let recipients = self.resolve_notification_recipients(&target);
        debug_assert!(
            !super::notify_registry::is_ballpark_scoped_notification(event)
                || scene_scope
                    .is_some_and(|s| s.requires_in_space && s.scene_sys_id.is_some_and(|id| id > 0)),
            "ballpark-scoped notification `{event}` emitted without an in-space OutboundSceneScope (solar_system_id)"
        );
        let now_ft = self.now_blueos_filetime_ticks();
        if event == "OnAccountChange" {
            if let Some(emitted) = super::delta_commit_listener::try_handle_legacy_account_change_emit(
                self, &recipients, id_type, &args, now_ft,
            ) {
                return emitted;
            }
        } else if matches!(
            event,
            "OnItemChange" | "OnMultipleItemChange" | "OnBlueprintsUpdated"
        ) {
            self.observe_active_fuel_emit(&recipients, event, &args);
        }
        let mut emitted = Vec::with_capacity(recipients.len());
        for (cid, uid) in recipients {
            let mut recipient_args = args.clone();
            if event == "OnModuleAttributeChanges" {
                if cid > 0 {
                    if let Some(PyRep::List(items) | PyRep::Tuple(items)) =
                        recipient_args.first_mut()
                    {
                        for item in items.iter_mut() {
                            if let PyRep::Tuple(t) | PyRep::List(t) = item {
                                if matches!(t.get(1), Some(PyRep::None)) {
                                    t[1] = PyRep::Integer(cid);
                                }
                                if matches!(t.get(4), Some(PyRep::Integer(0))) {
                                    t[4] = PyRep::Integer(now_ft);
                                }
                            }
                        }
                    }
                }
            }
            let recipient_scope = self.bind_recipient_scene_scope(scene_scope, cid, uid);
            emitted.push(
                assemble_pending_notification(
                    self.next_notification_seq_id(),
                    cid,
                    uid,
                    event,
                    id_type,
                    recipient_args,
                    now_ft,
                )
                .with_scene_scope(recipient_scope),
            );
        }
        if !emitted.is_empty() {
            let scope = self.dispatch_scope();
            if is_staging_dispatch_notifications(scope, Some(&*self.pending_notifications), Some(&self.notify_tx)) {
                for n in &emitted {
                    let _ = try_stage_dispatch_notification(scope, Some(&*self.pending_notifications), Some(&self.notify_tx), n, None);
                }
            } else {
                let mut queues = self.pending_notifications.write().unwrap_or_else(|e| e.into_inner());
                for n in &emitted {
                    push_pending_notification_capped(scope, queues.entry(n.recipient_char_id).or_default(), n.clone());
                    let _ = self.notify_tx.send((n.recipient_char_id, n.clone()));
                }
            }
        }
        emitted
    }

    /// Returns the highest queued `seq_id` for `char_id` (or `0` when empty).
    pub fn latest_notification_seq_for_char(&self, char_id: i64) -> u64 {
        self.pending_notifications
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&char_id)
            .and_then(|q| q.iter().map(|n| n.seq_id).max())
            .unwrap_or(0)
    }

    /// Drains all pending notifications queued for `char_id`.
    pub fn drain_notifications_for_char(&self, char_id: i64) -> Vec<PendingMachoNotification> {
        self.pending_notifications
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&char_id)
            .unwrap_or_default()
    }

    /// Purges all pending notifications queued for `char_id` on logoff or character re-selection (`#881` / `C19`).
    pub fn clear_notifications_for_char(&self, char_id: i64) {
        self.pending_notifications
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&char_id);
        clear_staged_notifications_for_char(self.dispatch_scope(), &*self.pending_notifications, char_id);
        super::delta_commit_listener::clear_covered_monitors_for_char(self, char_id);
    }

    /// Re-queues system shutdown/maintenance notifications after `logoff_character_sync` clears stale per-character queues.
    pub fn restore_pending_notifications(&self, notifs: Vec<PendingMachoNotification>) {
        if notifs.is_empty() {
            return;
        }
        let scope = self.dispatch_scope();
        let mut queues = self
            .pending_notifications
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for notif in notifs {
            let q = queues.entry(notif.recipient_char_id).or_default();
            if notif.seq_id == 0 || !q.iter().any(|existing| existing.seq_id == notif.seq_id) {
                push_pending_notification_capped(scope, q, notif);
            }
        }
    }

    /// Emits an `OnRemoteMessage` notification (`msg_key`, `dict`, `None`).
    pub fn notify_remote_message(
        &self,
        target: NotificationTarget,
        msg_key: &str,
        entries: Vec<(&str, PyRep)>,
    ) -> Vec<PendingMachoNotification> {
        let dict = PyRep::Dict(
            entries
                .into_iter()
                .map(|(k, v)| (PyRep::String(k.into()), v))
                .collect(),
        );
        self.notify(
            target,
            "OnRemoteMessage",
            "charid",
            vec![PyRep::String(msg_key.into()), dict, PyRep::None],
        )
    }

    /// Emits an `OnSkillTrained` notification (`skillItemID`, `skillTypeID`, `level`).
    pub fn notify_skill_trained(
        &self,
        char_id: i64,
        skill_item_id: i64,
        skill_type_id: u32,
        level: u8,
    ) -> Vec<PendingMachoNotification> {
        self.notify(
            NotificationTarget::Character(char_id),
            "OnSkillTrained",
            "charid",
            vec![PyRep::Integer(skill_item_id), PyRep::Integer(skill_type_id as i64), PyRep::Integer(level as i64)],
        )
    }

    /// Emits an `OnSkillQueuePaused` notification to character (`feat:skills.queue-pause`).
    pub fn notify_skill_queue_paused(&self, char_id: i64) -> Vec<PendingMachoNotification> {
        self.notify(NotificationTarget::Character(char_id), "OnSkillQueuePaused", "charid", vec![])
    }

    /// Emits an `OnSkillQueueChanged` notification to character.
    pub fn notify_skill_queue_changed(&self, char_id: i64) -> Vec<PendingMachoNotification> {
        self.notify(NotificationTarget::Character(char_id), "OnSkillQueueChanged", "charid", vec![])
    }

    /// Creates a persistent notification in `self.notification_records` and pushes an `OnNotificationReceived`
    /// `MachoPacket` notification to `receiver_id`.
    pub fn create_character_notification(
        &self,
        sender_id: i64,
        receiver_id: i64,
        type_id: i32,
        group_id: i32,
        data: &str,
    ) -> NotificationRecord {
        let max_in_mem = self
            .notification_records
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|r| r.notification_id)
            .max()
            .unwrap_or(0);
        let notification_id = self
            .db
            .with_mut_snapshot(|snap| snap.allocate_notification_id_above(max_in_mem));
        let created = self.now_blueos_filetime_ticks();
        let rec = NotificationRecord {
            notification_id, type_id, group_id, sender_id, receiver_id,
            processed: false, created, data: data.to_string(), deleted: false, interacted: false,
        };
        self.notification_records.write().unwrap_or_else(|e| e.into_inner()).push(rec.clone());
        self.persist_notification_record(&rec);
        let _ = self.notify(
            NotificationTarget::Character(receiver_id),
            "OnNotificationReceived",
            "charid",
            vec![
                PyRep::Integer(notification_id),
                PyRep::Integer(type_id as i64),
                PyRep::Integer(sender_id),
                PyRep::Integer(created),
                PyRep::String(data.to_string()),
            ],
        );
        rec
    }

    pub fn persist_notification_record(&self, rec: &NotificationRecord) {
        let now = self.now_unix();
        if let Ok(json) = serde_json::to_string(rec) {
            let note_id = -(7_900_000_000_000 + rec.notification_id);
            self.db.with_mut_snapshot(|snap| {
                snap.owner_notes.insert(note_id, eve_db::OwnerNoteRecord {
                    note_id, character_id: -79, item_id: rec.receiver_id,
                    label: format!("notif:{}", rec.notification_id), note: json, timestamp_unix: now,
                });
            });
        }
    }

    pub fn sync_character_notifications_to_db(&self, char_id: i64) {
        let now = self.now_unix();
        let char_recs: Vec<NotificationRecord> = self.notification_records.read().unwrap_or_else(|e| e.into_inner())
            .iter().filter(|r| r.receiver_id == char_id).cloned().collect();
        self.db.with_mut_snapshot(|snap| {
            for rec in &char_recs {
                if let Ok(json) = serde_json::to_string(rec) {
                    let note_id = -(7_900_000_000_000 + rec.notification_id);
                    snap.owner_notes.insert(note_id, eve_db::OwnerNoteRecord {
                        note_id, character_id: -79, item_id: rec.receiver_id,
                        label: format!("notif:{}", rec.notification_id), note: json, timestamp_unix: now,
                    });
                }
            }
        });
    }

    pub fn deliver_unprocessed_notifications_on_login(&self, char_id: i64) {
        let user_id = self.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.user_id));
        let unprocessed: Vec<NotificationRecord> = self.notification_records.read().unwrap_or_else(|e| e.into_inner())
            .iter().filter(|r| r.receiver_id == char_id && !r.deleted && !r.processed).cloned().collect();
        if unprocessed.is_empty() { return; }
        let now_ft = self.now_blueos_filetime_ticks();
        let scope = self.dispatch_scope();
        let stage_in_dispatch = is_staging_dispatch_notifications(
            scope,
            Some(&*self.pending_notifications),
            Some(&self.notify_tx),
        );
        let mut queues = (!stage_in_dispatch).then(|| {
            self.pending_notifications
                .write()
                .unwrap_or_else(|e| e.into_inner())
        });
        for rec in unprocessed {
            let already_queued = if let Some(queues) = queues.as_ref() {
                queues.get(&char_id).is_some_and(|q| {
                    q.iter().any(|n| {
                        n.event == "OnNotificationReceived"
                            && n.args.first() == Some(&PyRep::Integer(rec.notification_id))
                    })
                })
            } else {
                self.pending_notifications
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&char_id)
                    .is_some_and(|q| {
                        q.iter().any(|n| {
                            n.event == "OnNotificationReceived"
                                && n.args.first() == Some(&PyRep::Integer(rec.notification_id))
                        })
                    })
                    || has_staged_notification_for_char_and_id(
                        scope,
                        &*self.pending_notifications,
                        char_id,
                        "OnNotificationReceived",
                        rec.notification_id,
                    )
            };
            if already_queued {
                continue;
            }
            let args = vec![
                PyRep::Integer(rec.notification_id), PyRep::Integer(rec.type_id as i64),
                PyRep::Integer(rec.sender_id), PyRep::Integer(rec.created), PyRep::String(rec.data.clone()),
            ];
            let (packet, marshaled_packet) = Self::build_macho_notification_packet(char_id, user_id, "OnNotificationReceived", "charid", args.clone());
            let notif = PendingMachoNotification::new(
                self.next_notification_seq_id(),
                char_id,
                "OnNotificationReceived",
                "charid",
                args,
                packet,
                marshaled_packet,
                now_ft,
            );
            if let Some(queues) = queues.as_mut() {
                let q = queues.entry(char_id).or_default();
                push_pending_notification_capped(scope, q, notif.clone());
                let _ = self.notify_tx.send((char_id, notif));
            } else {
                let _ = try_stage_dispatch_notification(
                    scope,
                    Some(&*self.pending_notifications),
                    Some(&self.notify_tx),
                    &notif,
                    None,
                );
            }
        }
    }

    /// Emits an `OnGodmaShipEffect` notification for active module cycle events (`Z-2`).
    pub fn notify_godma_ship_effect(
        &self,
        target: NotificationTarget,
        item_id: i64,
        effect_id: i32,
        active: bool,
        duration_ms: i64,
        repeat: i32,
    ) -> Vec<PendingMachoNotification> {
        self.notify_godma_ship_effect_in_scene(target, item_id, effect_id, active, duration_ms, repeat)
    }

    /// Emits an `OnFleetBroadcast` notification (`broadcastName`, `senderID`, `targetID`, `fleetID`) (`Z-2`).
    pub fn notify_fleet_broadcast(
        &self,
        fleet_id: i64,
        broadcast_name: &str,
        sender_id: i64,
        target_id: i64,
    ) -> Vec<PendingMachoNotification> {
        self.notify(
            NotificationTarget::Fleet(fleet_id),
            "OnFleetBroadcast",
            "fleetid",
            vec![
                PyRep::String(broadcast_name.to_string()),
                PyRep::Integer(sender_id),
                PyRep::Integer(target_id),
                PyRep::Integer(fleet_id),
            ],
        )
    }

    /// Emits an `OnClientEvent_ChatMessageSent` chat message notification (`channelID`, `senderID`, `text`) (`Z-2`).
    pub fn notify_lsc_message(
        &self,
        target: NotificationTarget,
        _channel_id: &str,
        _sender_id: i64,
        _text: &str,
    ) -> Vec<PendingMachoNotification> {
        self.notify(target, "OnClientEvent_ChatMessageSent", "channelid", Vec::new())
    }

    /// Emits an `OnWarpToAsteroidBelt` notification (`charID`, `beltID`) (`Z-2`).
    pub fn notify_warp_to_asteroid_belt(&self, char_id: i64, belt_id: i64) -> Vec<PendingMachoNotification> {
        self.notify(
            NotificationTarget::Character(char_id),
            "OnWarpToAsteroidBelt",
            "charid",
            vec![PyRep::Integer(char_id), PyRep::Integer(belt_id)],
        )
    }

    /// Emits an `OnAsteroidTerminated` notification (`asteroidID`) to the solar system (`Z-2`).
    pub fn notify_asteroid_terminated(&self, sys_id: u32, asteroid_id: i64) -> Vec<PendingMachoNotification> {
        self.notify(NotificationTarget::SolarSystem(sys_id), "OnAsteroidTerminated", "solarsystemid", vec![PyRep::Integer(asteroid_id)])
    }

    /// Emits an `OnMiningLedgerGraphSettingChanged` notification (`settingKey`, `settingValue`) (`Z-2`).
    pub fn notify_mining_ledger_graph_setting_changed(
        &self,
        char_id: i64,
        setting_key: &str,
        setting_value: PyRep,
    ) -> Vec<PendingMachoNotification> {
        self.notify(
            NotificationTarget::Character(char_id),
            "OnMiningLedgerGraphSettingChanged",
            "charid",
            vec![PyRep::String(setting_key.to_string()), setting_value],
        )
    }

    /// Returns `true` if `sys_id` uses delayed local chat (wormhole space or Zarzakh `30_100_000`).
    pub(crate) fn is_delayed_local_system(sys_id: u32) -> bool {
        eve_sde::classification::is_wormhole_system_id_range(sys_id) || sys_id == 30_100_000
    }

    pub(crate) fn get_delayed_local_speakers(&self, chan_id: &str) -> Vec<i64> {
        self.social_extras
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delayed_local_speakers
            .get(chan_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    pub(crate) fn collect_wh_local_witness_speakers_to_drop_in_snap(
        snap: &mut eve_db::WorldStateSnapshot,
        chan_id: &str,
        leaving_char_id: i64,
        remaining_members: &HashSet<i64>,
        candidate_speakers: &[i64],
    ) -> Vec<i64> {
        let mut dropped = Vec::new();
        for &spk in candidate_speakers {
            let wit_key = format!("{chan_id}:{spk}");
            let mut keep = remaining_members.contains(&spk);
            if let Some(wit) = snap.fleet_and_social_ops.wh_local_witnesses.get_mut(&wit_key) {
                wit.remove(&leaving_char_id);
                keep = keep || wit.iter().any(|m| remaining_members.contains(m));
            }
            if !keep {
                snap.fleet_and_social_ops.wh_local_witnesses.remove(&wit_key);
                dropped.push(spk);
            }
        }
        dropped
    }

    pub(crate) fn remove_delayed_local_speakers(&self, chan_id: &str, dropped_speakers: &[i64]) {
        if dropped_speakers.is_empty() {
            return;
        }
        let mut s = self.social_extras.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(speakers) = s.delayed_local_speakers.get_mut(chan_id) {
            for spk in dropped_speakers {
                speakers.remove(spk);
            }
        }
    }

    /// Synchronizes local chat membership for a character when entering or changing solar systems (SO-3).
    pub fn sync_character_local_chat(
        &self,
        char_id: i64,
        old_sys: Option<u32>,
        new_sys: u32,
    ) {
        let old_chan_opt = old_sys
            .filter(|&old| old != new_sys)
            .map(|old| format!("solarsystemid2:{old}"));
        let candidate_speakers = old_chan_opt
            .as_deref()
            .map(|cid| self.get_delayed_local_speakers(cid))
            .unwrap_or_default();
        let mut dropped_speakers = Vec::new();
        let _ = self.db.try_with_mut_snapshot(|snap| {
            if let Some(ref old_chan_id) = old_chan_opt {
                if let Some(chan) = snap.chat_channels.get_mut(old_chan_id) {
                    chan.members.remove(&char_id);
                    let rem_set = chan.members.clone();
                    dropped_speakers =
                        ServerContext::collect_wh_local_witness_speakers_to_drop_in_snap(
                            snap,
                            old_chan_id,
                            char_id,
                            &rem_set,
                            &candidate_speakers,
                        );
                }
            }
            let new_chan_id = format!("solarsystemid2:{}", new_sys);
            let chan = snap.chat_channels.entry(new_chan_id.clone()).or_insert_with(|| eve_db::ChatChannelRecord {
                channel_id: new_chan_id.clone(), name: format!("Local: {}", new_sys), motd: String::new(),
                owner_id: None, members: std::collections::HashSet::new(), is_system_local: true,
                solar_system_id: Some(new_sys), is_private: false, operators: std::collections::HashSet::new(),
                password: None, is_delayed_local: ServerContext::is_delayed_local_system(new_sys),
            });
            chan.members.insert(char_id);
            Ok::<(), std::convert::Infallible>(())
        });
        if let Some(ref old_chan_id) = old_chan_opt {
            self.remove_delayed_local_speakers(old_chan_id, &dropped_speakers);
        }

        if old_sys.is_none() {
            self.deliver_unprocessed_notifications_on_login(char_id);
        }

        let ch_res = self.db.get_character(char_id).ok();
        {
            let mut subs = self.quasar_gateway.subscribers.write().unwrap_or_else(|e| e.into_inner());
            for sub in subs.values_mut() {
                if sub.character_id == Some(char_id as u32) {
                    sub.solar_system_id = None;
                } else if sub.character_id.is_none() && sub.user_id.is_some() {
                    if let Some(ch) = &ch_res {
                        if Some(ch.user_id as i32) == sub.user_id {
                            sub.character_id = Some(char_id as u32);
                            sub.solar_system_id = None;
                            sub.corporation_id = Some(ch.corporation_id as u32);
                            sub.alliance_id = ch.alliance_id.map(|a| a as i32);
                        }
                    }
                }
            }
        }

        let now = self.now_unix();
        if let Some(hooks) = try_local_chat_transition_hooks(&self.sde) {
            if let Some(old) = old_sys {
                if old != new_sys {
                    let _ = (hooks.on_character_leave_local_chat)(
                        &self.quasar_gateway,
                        &self.db,
                        char_id as u32,
                        old,
                        now,
                    );
                }
            }
            let _ = (hooks.on_character_enter_local_chat)(
                &self.quasar_gateway,
                &self.db,
                char_id as u32,
                new_sys,
                now,
            );
        }
        if let Ok(mut subs) = self.quasar_gateway.subscribers.write() {
            for sub in subs.values_mut() {
                if sub.character_id == Some(char_id as u32) {
                    sub.solar_system_id = Some(new_sys);
                }
            }
        }

        if !ServerContext::is_delayed_local_system(new_sys) {
            self.emit_typed(
                NotificationTarget::SolarSystem(new_sys),
                crate::router::notify_registry::OnChannelJoined {
                    channel: format!("solarsystemid2:{new_sys}"),
                },
            );
        }
        if old_sys != Some(new_sys) {
            self.emit_active_incursion_tale_data_for_system(new_sys);
        }
    }

    /// Emits `OnTaleData` for `sys_id` when an active (non-`Ended`) Sansha incursion covers that system.
    pub(crate) fn emit_active_incursion_tale_data_for_system(
        &self,
        sys_id: eve_sde::SolarSystemId,
    ) {
        let found = self.db.with_snapshot(|snap| {
            snap.pve_special_sites
                .incursions
                .values()
                .find(|inc| {
                    inc.state != "Ended"
                        && (inc.staging_solar_system_id == sys_id
                            || inc.hq_solar_system_id == sys_id
                            || inc.vanguard_solar_system_ids.contains(&sys_id)
                            || inc.assault_solar_system_ids.contains(&sys_id))
                })
                .map(|inc| (inc.tale_id, build_incursion_tale_py(inc)))
        });
        if let Some((tale_id, payload)) = found {
            let data = PyRep::Dict(vec![(PyRep::Integer(tale_id), payload)]);
            self.emit_typed(
                NotificationTarget::SolarSystem(sys_id),
                crate::router::notify_registry::OnTaleData {
                    solar_system_id: i64::from(sys_id),
                    data,
                },
            );
        }
    }

    pub fn effect_id_for_module(&self, type_id: u32, effect_name: Option<&str>) -> Option<i64> {
        crate::router::binding::effect_id_for_module_sde(&self.sde, type_id, effect_name)
    }

    /// Returns `(char_id, user_id)` pairs for online in-space characters in the same solar system
    /// as `ship_id` / `exclude_char_id` (excluding `exclude_char_id`), for `OnSpecialFX` fan-out.
    pub fn space_observer_chars_for_ship(&self, ship_id: i64, exclude_char_id: i64) -> Vec<(i64, u64)> {
        let sys_opt = self.db.with_snapshot(|snap| {
            snap.characters
                .get(&exclude_char_id)
                .map(|c| c.solar_system_id)
                .filter(|&s| s > 0)
                .or_else(|| {
                    snap.characters
                        .values()
                        .find(|c| c.active_ship_id == ship_id)
                        .map(|c| c.solar_system_id)
                        .filter(|&s| s > 0)
                })
        });
        sys_opt
            .map(|sys_id| self.space_observer_chars_in_system(sys_id, exclude_char_id))
            .unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn notify_module_effect_started(
        &self, scene: crate::outbound_scene_scope::BallparkScene, char_id: i64, ship_id: i64,
        module_id: i64, module_type_id: u32, effect_name: Option<&str>, target_id: Option<i64>,
    ) -> Vec<PendingMachoNotification> {
        self.notify_module_effect_started_with_cycle_impl(
            char_id, ship_id, module_id, module_type_id, effect_name, target_id, None, None, None, Some(scene),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn notify_module_effect_started_with_cycle(
        &self, scene: crate::outbound_scene_scope::BallparkScene, char_id: i64, ship_id: i64,
        module_id: i64, module_type_id: u32, effect_name: Option<&str>, target_id: Option<i64>,
        repeat_opt: Option<i32>, duration_ms_opt: Option<f64>,
    ) -> Vec<PendingMachoNotification> {
        self.notify_module_effect_started_with_cycle_impl(
            char_id, ship_id, module_id, module_type_id, effect_name, target_id, repeat_opt, duration_ms_opt, None, Some(scene),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn notify_module_effect_started_with_cycle_and_charge(
        &self, scene: crate::outbound_scene_scope::BallparkScene, char_id: i64, ship_id: i64,
        module_id: i64, module_type_id: u32, effect_name: Option<&str>, target_id: Option<i64>,
        repeat_opt: Option<i32>, duration_ms_opt: Option<f64>, charge_type_id_override: Option<u32>,
    ) -> Vec<PendingMachoNotification> {
        self.notify_module_effect_started_with_cycle_impl(
            char_id, ship_id, module_id, module_type_id, effect_name, target_id, repeat_opt, duration_ms_opt, charge_type_id_override, Some(scene),
        )
    }

    /// Emits `OnGodmaShipEffect` (`start=1`) without `OnSpecialFX` (used by guided missiles whose
    /// deployment `OnSpecialFX` is broadcast after next-tick `AddBalls2`).
    #[allow(clippy::too_many_arguments)]
    pub fn notify_module_godma_effect_started_only(
        &self, char_id: i64, ship_id: i64, module_id: i64, module_type_id: u32,
        effect_name: Option<&str>, target_id: Option<i64>, repeat_opt: Option<i32>, duration_ms_opt: Option<f64>,
    ) -> Vec<PendingMachoNotification> {
        self.notify_module_effect_started_with_cycle_impl(
            char_id, ship_id, module_id, module_type_id, effect_name, target_id, repeat_opt, duration_ms_opt, None, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn notify_module_effect_started_with_cycle_impl(
        &self,
        char_id: i64,
        ship_id: i64,
        module_id: i64,
        module_type_id: u32,
        effect_name: Option<&str>,
        target_id: Option<i64>,
        repeat_opt: Option<i32>,
        duration_ms_opt: Option<f64>,
        charge_type_id_override: Option<u32>,
        special_fx_scene: Option<crate::outbound_scene_scope::BallparkScene>,
    ) -> Vec<PendingMachoNotification> {
        let effect_id = self.effect_id_for_module(module_type_id, effect_name).unwrap_or(0);
        let duration_ms = duration_ms_opt.unwrap_or_else(|| {
            self.ship_fittings
                .read()
                .ok()
                .and_then(|map| map.get(&ship_id).cloned())
                .filter(|fit| fit.modules.contains_key(&module_id))
                .map(|fit| {
                    let d73 = fit.get_module_effective_attribute(module_id, 73, &self.sde);
                    if d73 > 0.0 {
                        d73
                    } else {
                        fit.get_module_effective_attribute(module_id, 51, &self.sde)
                    }
                })
                .or_else(|| {
                    self.sde.types.get(&module_type_id).and_then(|t| {
                        t.default_attributes
                            .get(&73)
                            .or_else(|| t.default_attributes.get(&51))
                            .copied()
                    })
                })
                .unwrap_or(0.0)
        });
        let repeat = if effect_id == 16 {
            0
        } else {
            repeat_opt.unwrap_or(1000)
        };
        let now = self.now_system_sim_filetime_for_ship(char_id, ship_id);
        let environment = PyRep::Tuple(vec![
            PyRep::Integer(module_id),
            PyRep::Integer(char_id),
            PyRep::Integer(ship_id),
            target_id.map(PyRep::Integer).unwrap_or(PyRep::None),
            PyRep::None,
            PyRep::List(vec![]),
            PyRep::Integer(effect_id),
        ]);
        let notifs = self.emit_typed(
            NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnGodmaShipEffect {
                item_id: module_id,
                effect_id,
                t: now,
                start: 1,
                active: 1,
                environment,
                start_time: now,
                duration: if duration_ms.is_finite() {
                    duration_ms.max(0.0)
                } else {
                    0.0
                },
                repeat: i64::from(repeat),
                error: PyRep::None,
                actual_stop_time: None,
            },
        );
        if let Some(scene) = special_fx_scene {
            self.emit_module_special_fx_started(
                scene,
                char_id,
                ship_id,
                module_id,
                module_type_id,
                effect_id,
                effect_name,
                target_id,
                repeat,
                duration_ms,
                now,
                charge_type_id_override,
            );
        }
        notifs
    }

    /// Emits only `OnSpecialFX` (`start=1`, `active=1`) to `char_id` and same-system space observers
    /// (used for grouped weapon bank slave turrets so every barrel emits visual FX without duplicating `OnGodmaShipEffect`).
    #[allow(clippy::too_many_arguments)]
    pub fn notify_module_special_fx_started(
        &self, scene: crate::outbound_scene_scope::BallparkScene, char_id: i64, ship_id: i64,
        module_id: i64, module_type_id: u32, effect_name: Option<&str>, target_id: Option<i64>,
        repeat: i32, duration_ms: f64, charge_type_id_override: Option<u32>,
    ) {
        let effect_id = self.effect_id_for_module(module_type_id, effect_name).unwrap_or(0);
        let now = self.now_system_sim_filetime_for_ship(char_id, ship_id);
        self.emit_module_special_fx_started(
            scene, char_id, ship_id, module_id, module_type_id, effect_id, effect_name, target_id, repeat, duration_ms, now, charge_type_id_override,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_module_special_fx_started(
        &self, scene: crate::outbound_scene_scope::BallparkScene, char_id: i64, ship_id: i64,
        module_id: i64, module_type_id: u32, effect_id: i64, effect_name: Option<&str>,
        target_id: Option<i64>, repeat: i32, duration_ms: f64, now: eve_db::clock::SimFileTime, charge_type_id_override: Option<u32>,
    ) {
        if let Some((sfx_guid, is_offensive)) =
            crate::router::binding::special_fx_guid_for_module_sde(&self.sde, module_type_id, effect_id, effect_name)
                .filter(|(guid, _)| guid != "effects.Cloak")
        {
            let charge_type_id = charge_type_id_override
                .or_else(|| self.db.with_snapshot(|snap| snap.module_active_charges.get(&module_id).copied()))
                .or_else(|| {
                    self.get_or_rebuild_ship_fitting(char_id, ship_id)
                        .ok()
                        .and_then(|f| f.modules.get(&module_id).and_then(|fm| fm.charge_type_id))
                });
            let sfx = super::notify_registry::OnSpecialFX {
                scene, ship_id, module_id: Some(module_id), module_type_id: Some(i64::from(module_type_id)),
                target_id, other_type_id: charge_type_id.map(i64::from), guid: sfx_guid, is_offensive,
                start: 1, active: 1, duration: duration_ms, repeat: i64::from(repeat),
                start_time: now, time_from_start: 0.0, graphic_info: None,
            };
            self.emit_special_fx_in_scene(char_id, ship_id, sfx);
        }
    }

    pub fn notify_module_online_state(
        &self,
        char_id: i64,
        module_id: i64,
        online: bool,
    ) -> Vec<PendingMachoNotification> {
        let (new_v, old_v) = if online { (1.0, 0.0) } else { (0.0, 1.0) };
        let (ship_id_opt, char_sys_opt) = self.db.with_snapshot(|s| {
            let ship_id = s
                .items
                .get(&module_id)
                .map(|m| m.location_id)
                .filter(|&id| id > 0)
                .or_else(|| s.characters.get(&char_id).map(|c| c.active_ship_id).filter(|&id| id > 0));
            let char_sys = s
                .characters
                .get(&char_id)
                .filter(|c| c.station_id.is_none() && c.structure_id.is_none())
                .map(|c| c.solar_system_id);
            (ship_id, char_sys)
        });
        let sys_opt = ship_id_opt
            .and_then(|ship_id| self.systems.find_ball_system_sync(ship_id))
            .or(char_sys_opt);
        let now = self.now_system_sim_filetime_ticks(sys_opt);
        let entry = PyRep::Tuple(vec![
            PyRep::String("OnModuleAttributeChange".into()), PyRep::Integer(char_id), PyRep::Integer(module_id),
            PyRep::Integer(2), PyRep::Integer(now), PyRep::Real(new_v), PyRep::Real(old_v), PyRep::None,
        ]);
        self.notify(NotificationTarget::Character(char_id), "OnModuleAttributeChanges", "charid", vec![PyRep::List(vec![entry])])
    }

    /// Emits `OnModuleAttributeChanges` for ship `cpuLoad` (49) and `powerLoad` (15) changes.
    pub fn notify_ship_fitting_load_changes(
        &self,
        char_id: i64,
        ship_id: i64,
        old_cpu: f64,
        new_cpu: f64,
        old_pg: f64,
        new_pg: f64,
    ) -> Vec<PendingMachoNotification> {
        let now = self.now_system_sim_filetime_ticks_for_ship(char_id, ship_id);
        let changes = vec![
            PyRep::Tuple(vec![
                PyRep::String("OnModuleAttributeChange".into()), PyRep::Integer(char_id), PyRep::Integer(ship_id),
                PyRep::Integer(i64::from(eve_sde::attr_ids::CPU_LOAD)), PyRep::Integer(now),
                PyRep::Real(new_cpu), PyRep::Real(old_cpu), PyRep::None,
            ]),
            PyRep::Tuple(vec![
                PyRep::String("OnModuleAttributeChange".into()), PyRep::Integer(char_id), PyRep::Integer(ship_id),
                PyRep::Integer(i64::from(eve_sde::attr_ids::POWER_LOAD)), PyRep::Integer(now),
                PyRep::Real(new_pg), PyRep::Real(old_pg), PyRep::None,
            ]),
        ];
        self.notify(NotificationTarget::Character(char_id), "OnModuleAttributeChanges", "charid", vec![PyRep::List(changes)])
    }

    /// Emits a batched `OnModuleAttributeChanges` notification for `(item_id, attr_id, new_val, old_val)`
    /// tuples timestamped on `ship_id`'s system simulation clock (`#1268`, `#1193`).
    pub(crate) fn notify_module_attribute_changes(
        &self,
        char_id: i64,
        ship_id: i64,
        changes: &[(i64, u16, f64, f64)],
    ) {
        if char_id <= 0 || ship_id <= 0 || changes.is_empty() {
            return;
        }
        let now_ft = self.now_system_sim_filetime_ticks_for_ship(char_id, ship_id);
        let entries = changes
            .iter()
            .map(|&(item_id, attr_id, new_val, old_val)| {
                PyRep::Tuple(vec![
                    PyRep::String("OnModuleAttributeChange".into()),
                    PyRep::Integer(char_id),
                    PyRep::Integer(item_id),
                    PyRep::Integer(i64::from(attr_id)),
                    PyRep::Integer(now_ft),
                    PyRep::Real(new_val),
                    PyRep::Real(old_val),
                    PyRep::None,
                ])
            })
            .collect();
        let _ = self.emit_typed(
            NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnModuleAttributeChanges {
                changes: PyRep::List(entries),
            },
        );
    }

    /// Builds a V24 `OnModuleAttributeChange` entry for `CHARGE` (attr 18 — current capacitor GJ)
    /// matching `godma.StateManager.OnModuleAttributeChanges` (`#1002`).
    pub(crate) fn build_ship_capacitor_attr_change_rep(
        char_id: i64,
        ship_id: i64,
        now_filetime: i64,
        new_cap: f64,
        old_cap: f64,
    ) -> PyRep {
        PyRep::Tuple(vec![
            PyRep::String("OnModuleAttributeChange".into()), PyRep::Integer(char_id), PyRep::Integer(ship_id),
            PyRep::Integer(18), PyRep::Integer(now_filetime), PyRep::Real(new_cap), PyRep::Real(old_cap), PyRep::None,
        ])
    }

    /// Synchronizes both `OnCapacitorChange` (test/IT observers) and `OnModuleAttributeChanges`
    /// (`CHARGE` attr 18, which drives V24 `godma` -> `CapacitorContainer` HUD updates) (`#1002`).
    pub fn notify_ship_capacitor_change(
        &self,
        char_id: i64,
        ship_id: i64,
        new_cap: f64,
        max_cap: f64,
        old_cap: Option<f64>,
    ) -> Vec<PendingMachoNotification> {
        if char_id <= 0 || ship_id <= 0 || !new_cap.is_finite() || !max_cap.is_finite() {
            return Vec::new();
        }
        let now = self.now_system_sim_filetime_ticks_for_ship(char_id, ship_id);
        let prev = old_cap.filter(|v| v.is_finite()).unwrap_or(new_cap);
        let mut out = self.notify(
            NotificationTarget::Character(char_id),
            "OnCapacitorChange",
            "charid",
            vec![
                PyRep::Integer(ship_id),
                PyRep::Real(new_cap),
                PyRep::Real(max_cap),
            ],
        );
        out.extend(self.notify(
            NotificationTarget::Character(char_id),
            "OnModuleAttributeChanges",
            "charid",
            vec![PyRep::List(vec![Self::build_ship_capacitor_attr_change_rep(
                char_id, ship_id, now, new_cap, prev,
            )])],
        ));
        out
    }

    pub fn notify_target_events(
        &self,
        char_id: i64,
        events: &[(&str, i64, &str)],
    ) -> Vec<PendingMachoNotification> {
        let list = events
            .iter()
            .map(|(what, tid, reason)| {
                PyRep::Tuple(vec![
                    PyRep::Tuple(vec![
                        PyRep::String("OnTarget".into()),
                        PyRep::String((*what).into()),
                        PyRep::Integer(*tid),
                        PyRep::String((*reason).into()),
                    ]),
                    PyRep::Integer(0),
                ])
            })
            .collect();
        self.notify_target_events_in_scene(char_id, list)
    }

    pub fn notify_system_criminal_flag_updates(
        &self,
        sys_id: u32,
        new_idles: &[i64],
        new_suspects: &[i64],
        new_criminals: &[i64],
    ) -> Vec<PendingMachoNotification> {
        let ids = |v: &[i64]| PyRep::List(v.iter().map(|c| PyRep::Integer(*c)).collect());
        self.notify(
            NotificationTarget::SolarSystem(sys_id),
            "OnSystemCriminalFlagUpdates",
            "solarsystemid",
            vec![ids(new_idles), ids(new_suspects), ids(new_criminals)],
        )
    }

    /// Registers a post-commit listener on `self.db` so `TxNotificationEffect` entries pushed to
    /// `WorldTx::effects` and committed wallet/PLEX deltas dispatch right after SQLite `COMMIT`
    /// + snapshot publication, and vanish on any abort/panic/SQLite error (`RFC-2 §3.2`, `#915`, `#931`).
    pub fn install_tx_post_commit_listener(&self) {
        super::delta_commit_listener::install_tx_post_commit_listener(self);
    }
}

#[cfg(test)] #[path = "cache_notifications_unit_tests.rs"] mod cache_notifications_unit_tests;
#[cfg(test)] #[path = "cache_notifications_edges_tests.rs"] mod cache_notifications_edges_tests;
