//! `notify_emitters_channel_events` — Real Gameplay & Service Notification Emitters (Batch 23).
//!
//! Covers 11 V24 client notifications:
//! - Operations Manager (`OnOperationDeactivated`, `OnOperationSkipped`,
//!   `OnOperationsProgressReset`, `OnOperationsServerFSDReload`)
//! - Fleet Escalations (`OnFleetEscalatingPathMessage`)
//! - Cloaking (`OnCloakModuleForceDeactivated`)
//! - Dungeon Room Triggers & Camera (`OnDungeonCameraInterest`,
//!   `OnDungeonTriggerAmbientSound`, `OnDungeonTriggerAudio`,
//!   `OnDungeonTriggerMessage`, `OnDungeonTriggerMusic`)

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::router::cache_notifications::PendingMachoNotification;
use crate::router::notify_registry::{
    emit_typed_char_core, OnCloakModuleForceDeactivated, OnDungeonCameraInterest,
    OnDungeonTriggerAmbientSound, OnDungeonTriggerAudio, OnDungeonTriggerMessage,
    OnDungeonTriggerMusic, OnMailSent, OnOperationDeactivated, OnOperationSkipped,
    OnOperationsProgressReset, OnOperationsServerFSDReload,
};
use crate::router::{NotificationTarget, ServerContext};
use eve_db::lock_rank::AnyRwLock;
use eve_proto::PyRep;
use tokio::sync::broadcast;

// ---------------------------------------------------------------------------
// 1. Operations Manager Notifications
// ---------------------------------------------------------------------------

/// Emits `OnOperationDeactivated()` (`0` args, `id_type = "charid"`).
pub fn emit_operation_deactivated(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(NotificationTarget::Character(char_id), OnOperationDeactivated);
}

/// Emits `OnOperationSkipped(categoryID, operationID)` (`2` args, `id_type = "charid"`).
pub fn emit_operation_skipped(ctx: &ServerContext, char_id: i64, cat_id: i64, op_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnOperationSkipped {
            category_id: cat_id,
            operation_id: op_id,
        },
    );
}

/// Emits `OnOperationsProgressReset(itemsToLock, itemsToSkip, activeTuple)` (`3` args, `id_type = "charid"`).
pub fn emit_operations_progress_reset(
    ctx: &ServerContext,
    char_id: i64,
    items_to_lock: &[i64],
    items_to_skip: &[i64],
    first_cat_id: i64,
    first_op_id: i64,
    first_task_id: i64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnOperationsProgressReset {
            items_to_lock: items_to_lock.to_vec(),
            items_to_skip: items_to_skip.to_vec(),
            task_to_activate: PyRep::Tuple(vec![
                PyRep::Integer(first_cat_id),
                PyRep::Integer(first_op_id),
                PyRep::Integer(first_task_id),
            ]),
        },
    );
}

/// Emits `OnOperationsServerFSDReload()` (`0` args, `id_type = "charid"`).
pub fn emit_operations_server_fsd_reload(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnOperationsServerFSDReload,
    );
}

// ---------------------------------------------------------------------------
// 2. Forced Decloak Notification
// ---------------------------------------------------------------------------

/// Emits `OnCloakModuleForceDeactivated(notifyMsg, notifyArgs)` (`2` args, `id_type = "charid"`).
pub fn emit_cloak_module_force_deactivated(
    ctx: &ServerContext,
    char_id: i64,
    reason: &str,
    dist_m: f64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnCloakModuleForceDeactivated {
            notify_msg: reason.to_string(),
            notify_args: PyRep::Dict(vec![(
                PyRep::String("distance".into()),
                PyRep::Real(dist_m),
            )]),
        },
    );
}

// ---------------------------------------------------------------------------
// 4. Dungeon Room Trigger & Camera Interest Notifications
// ---------------------------------------------------------------------------

/// Emits `OnDungeonCameraInterest(itemID, speed, duration)` (`3` args, `id_type = "charid"`).
pub fn emit_dungeon_camera_interest_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    item_id: i64,
    speed: f64,
    duration: f64,
) {
    emit_typed_char_core(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        None,
        OnDungeonCameraInterest {
            item_id,
            speed,
            duration,
        },
    );
}

/// Emits `OnDungeonTriggerAmbientSound(dungeonID, soundID, entityItemID)` (`3` args, `id_type = "charid"`).
pub fn emit_dungeon_trigger_ambient_sound_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    dungeon_id: i64,
    sound_id: i64,
    entity_item_id: i64,
    _emitter_id: i64,
) {
    emit_typed_char_core(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        None,
        OnDungeonTriggerAmbientSound {
            dungeon_id,
            sound_id,
            entity_item_id,
        },
    );
}

/// Emits `OnDungeonTriggerAudio(dungeonID, audioUrl)` (`2` args, `id_type = "charid"`).
pub fn emit_dungeon_trigger_audio_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    dungeon_id: i64,
    audio_url: &str,
) {
    emit_typed_char_core(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        None,
        OnDungeonTriggerAudio {
            dungeon_id,
            audio_url: audio_url.to_string(),
        },
    );
}

/// Emits `OnDungeonTriggerMessage(messageType, messageID)` (`2` args, `id_type = "charid"`).
pub fn emit_dungeon_trigger_message_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    message_type: i64,
    message_id: i64,
) {
    emit_typed_char_core(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        None,
        OnDungeonTriggerMessage {
            message_type,
            message_id,
        },
    );
}

/// Emits `OnDungeonTriggerMusic(dungeonID, musicTriggerID)` (`2` args, `id_type = "charid"`).
pub fn emit_dungeon_trigger_music_core(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    dungeon_id: i64,
    music_trigger_id: i64,
) {
    emit_typed_char_core(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        None,
        OnDungeonTriggerMusic {
            dungeon_id,
            music_trigger_id,
        },
    );
}

pub fn dispatch_dungeon_trigger_notify_actions(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
    >,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    dungeon_id: i64,
    obj_ball_ids: &[i64],
    actions: Vec<crate::services::pve_dungeon_runtime::DungeonTriggerAction>,
) {
    use crate::services::pve_dungeon_runtime::DungeonTriggerAction;
    for act in actions {
        match act {
            DungeonTriggerAction::CameraInterest { item_id, speed_bits, duration_bits } => {
                let target_item = if item_id > 0 { item_id } else { obj_ball_ids.first().copied().unwrap_or(0) };
                emit_dungeon_camera_interest_core(db, pending_notifications, notify_tx, char_id, target_item, f64::from_bits(speed_bits), f64::from_bits(duration_bits));
            }
            DungeonTriggerAction::TriggerAmbientSound { sound_id, entity_item_id, emitter_id } => {
                emit_dungeon_trigger_ambient_sound_core(db, pending_notifications, notify_tx, char_id, dungeon_id, sound_id, entity_item_id, emitter_id);
            }
            DungeonTriggerAction::TriggerAudio { audio_url } => {
                emit_dungeon_trigger_audio_core(db, pending_notifications, notify_tx, char_id, dungeon_id, &audio_url);
            }
            DungeonTriggerAction::TriggerMessage { message_type, message_id } => {
                emit_dungeon_trigger_message_core(db, pending_notifications, notify_tx, char_id, message_type, message_id);
            }
            DungeonTriggerAction::TriggerMusic { music_trigger_id } => {
                emit_dungeon_trigger_music_core(db, pending_notifications, notify_tx, char_id, dungeon_id, music_trigger_id);
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Mail Delivery Notifications
// ---------------------------------------------------------------------------

/// `eve/common/lib/appConst.pyj`: `mailStatusMaskAutomated = 32`.
pub(crate) const MAIL_STATUS_AUTOMATED: i64 = 32;
/// `const.MIN` in 100 ns FILETIME ticks; `mailSvc.SendMail` truncates `sentDate` to the minute.
const FILETIME_MINUTE: i64 = 600_000_000;

/// One sent mail as `mailSvc.OnMailSent(messageID, senderID, sentDate, toCharacterIDs, toListID,
/// toCorpOrAllianceID, title, statusMask)` unpacks it.
pub(crate) struct SentMail<'a> {
    pub message_id: i64,
    pub sender_id: i64,
    pub to_character_ids: &'a [i64],
    pub to_list_id: Option<i64>,
    pub to_corp_or_alliance_id: Option<i64>,
    pub title: &'a str,
    pub status_mask: i64,
}

/// Sends `OnMailSent` to every distinct character in `recipients` (each client files it into its
/// inbox / sent folder and raises its own `OnNewMailReceived`).
pub(crate) fn emit_mail_sent(ctx: &ServerContext, mail: &SentMail<'_>, recipients: &[i64]) {
    let sent_date = eve_db::clock::WallFileTime::from_ticks(
        ctx.now_blueos_filetime_ticks() / FILETIME_MINUTE * FILETIME_MINUTE,
    );
    let to_chars = mail.to_character_ids.to_vec();
    let mut seen = Vec::with_capacity(recipients.len());
    for &cid in recipients {
        if !seen.contains(&cid) {
            seen.push(cid);
            ctx.emit_typed(
                NotificationTarget::Character(cid),
                OnMailSent {
                    message_id: mail.message_id,
                    sender_id: mail.sender_id,
                    sent_date,
                    to_character_ids: to_chars.clone(),
                    to_list_id: mail.to_list_id,
                    to_corp_or_alliance_id: mail.to_corp_or_alliance_id,
                    title: mail.title.to_string(),
                    status_mask: mail.status_mask,
                },
            );
        }
    }
}

#[cfg(test)]
#[path = "notify_emitters_channel_events_tests.rs"]
mod notify_emitters_channel_events_tests;

#[cfg(test)]
#[path = "notify_emitters_channel_events_edges_tests.rs"]
mod notify_emitters_channel_events_edges_tests;

