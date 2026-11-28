//! `notify_emitters_ess_bounties` — Server-side V24 notification emitters for Batch 36
//! (`OnProgressionAdvanced`, `OnProgressionTaskCompleted`).

#![forbid(unsafe_code)]

use crate::router::cache_notifications::PendingMachoNotification;
use crate::router::notify_registry::{
    build_pending_registered_notification, emit_typed_char_with_db,
    push_pending_char_notification_256, OnProgressionAdvanced, OnProgressionTaskCompleted,
};
use crate::router::{NotificationTarget, ServerContext};
use eve_db::lock_rank::AnyRwLock;
use eve_proto::PyRep;
use std::collections::HashMap;
use tokio::sync::broadcast;

pub(crate) fn push_char_notification_with_db(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<&dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    event: &str,
    args: Vec<PyRep>,
) {
    if char_id <= 0 {
        return;
    }
    let Some(pend) = pending_notifications else {
        return;
    };
    let uid_opt = db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.user_id));
    let Some(notif) = build_pending_registered_notification(
        db.next_notification_seq_id(),
        char_id,
        uid_opt,
        event,
        "charid",
        args,
        db.clock().now_blueos_filetime_ticks(),
    ) else {
        return;
    };
    push_pending_char_notification_256(pend, notify_tx, char_id, notif);
}

/// Emits `OnProgressionAdvanced(objective_id, last_completed_task_id)` (`id_type = "charid"`).
/// Matches `progression/client/progressionSvc.pyj:ProgressionService.OnProgressionAdvanced`.
pub(crate) fn emit_progression_advanced(
    ctx: &ServerContext,
    char_id: i64,
    objective_id: i64,
    last_completed_task_id: i64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnProgressionAdvanced {
            objective_id,
            last_completed_task_id,
        },
    );
}

/// DB-backed variant of [`emit_progression_advanced`] for `SystemActor` / dungeon death hooks.
pub(crate) fn emit_progression_advanced_with_db(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<&dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    objective_id: i64,
    last_completed_task_id: i64,
) {
    emit_typed_char_with_db(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        OnProgressionAdvanced {
            objective_id,
            last_completed_task_id,
        },
    );
}

/// Emits `OnProgressionTaskCompleted(task_id)` (`id_type = "charid"`).
/// Matches `progression/client/progressionSvc.pyj:ProgressionService.OnProgressionTaskCompleted`.
#[allow(dead_code)]
pub(crate) fn emit_progression_task_completed(ctx: &ServerContext, char_id: i64, task_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnProgressionTaskCompleted { task_id },
    );
}

/// DB-backed variant of [`emit_progression_task_completed`] for `SystemActor` / dungeon death hooks.
pub(crate) fn emit_progression_task_completed_with_db(
    db: &eve_db::WorldRepository,
    pending_notifications: Option<&dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx: Option<&broadcast::Sender<(i64, PendingMachoNotification)>>,
    char_id: i64,
    task_id: i64,
) {
    emit_typed_char_with_db(
        db,
        pending_notifications,
        notify_tx,
        char_id,
        OnProgressionTaskCompleted { task_id },
    );
}

#[cfg(test)]
#[path = "notify_emitters_ess_bounties_tests.rs"]
mod notify_emitters_ess_bounties_tests;

