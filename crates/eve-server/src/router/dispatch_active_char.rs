//! Explicit per-dispatch transaction, notification-staging, and active-character scope (`#1583`).
//!
//! Replaces ambient `tokio::task_local!` dispatch scopes so every state read/write and staged
//! notification is explicitly attached to the `ServerContext` / `WorldRepository` handle for the
//! active RPC without leaking across tasks or surviving across detached `tokio::spawn`s.

#![forbid(unsafe_code)]

use crate::router::cache_notifications::{pending_notifications_ptr, PendingMachoNotification};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub(crate) struct StagedDispatchNotification {
    pub(crate) write_queue: bool,
    pub(crate) send_tx: bool,
    pub(crate) notif: PendingMachoNotification,
    pub(crate) explicit_queue_cap: Option<usize>,
}

pub(crate) struct DispatchNotificationStage {
    pub(crate) scope_id: u64,
    pub(crate) scope_liveness: Arc<()>,
    pub(crate) target_pend_ptr: usize,
    pub(crate) target_notify_tx: tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>,
    pub(crate) staged: Vec<StagedDispatchNotification>,
    pub(crate) transitioned_chars: HashSet<i64>,
}

impl DispatchNotificationStage {
    #[inline]
    pub(crate) fn matches_target(
        &self,
        pend_ptr: Option<usize>,
        notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    ) -> bool {
        match (pend_ptr, notify_tx) {
            (Some(p), _) => p == self.target_pend_ptr,
            (None, Some(tx)) => tx.same_channel(&self.target_notify_tx),
            (None, None) => false,
        }
    }
}

/// Explicit per-dispatch scope attached to a [`crate::router::ServerContext`] /
/// [`eve_db::WorldRepository`] during `dispatch_rpc` (`#850`, `#874`, `#931`, `#1583`).
pub struct DispatchScope {
    active_char_id: Mutex<Option<i64>>,
    tx_error: Mutex<Option<(String, String)>>,
    pub(crate) stage: Mutex<DispatchNotificationStage>,
}

impl DispatchScope {
    /// Creates a new dispatch scope bound to `active_char_id` and the target notification queue.
    pub fn new(
        active_char_id: Option<i64>,
        pend: &dyn eve_db::lock_rank::AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>,
        notify_tx: &tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>,
    ) -> Self {
        Self {
            active_char_id: Mutex::new(active_char_id),
            tx_error: Mutex::new(None),
            stage: Mutex::new(DispatchNotificationStage {
                scope_id: eve_db::generate_non_zero_u64_id(),
                scope_liveness: Arc::new(()),
                target_pend_ptr: pending_notifications_ptr(pend),
                target_notify_tx: notify_tx.clone(),
                staged: Vec::new(),
                transitioned_chars: HashSet::new(),
            }),
        }
    }

    /// Returns the unique identifier for this dispatch staging scope.
    pub fn scope_id(&self) -> u64 {
        self.stage.lock().unwrap_or_else(|e| e.into_inner()).scope_id
    }

    /// Returns the active character ID inside this dispatch scope, if any.
    pub fn active_char_id(&self) -> Option<i64> {
        *self.active_char_id.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Updates the active character ID inside this dispatch scope (e.g. during `SelectCharacterID`).
    pub fn set_active_char_id(&self, char_id: Option<i64>) {
        *self.active_char_id.lock().unwrap_or_else(|e| e.into_inner()) = char_id;
    }

    /// Takes and clears the first recorded DB transaction error in this dispatch scope, if any.
    pub fn take_tx_error(&self) -> Option<(String, String)> {
        self.tx_error.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Discards any staged notifications held in this scope (e.g. on failed/poisoned RPC).
    pub fn discard_staged_notifications(&self) {
        let mut stage = self.stage.lock().unwrap_or_else(|e| e.into_inner());
        stage.staged.clear();
        stage.transitioned_chars.clear();
    }
}

impl eve_db::DispatchTxScope for DispatchScope {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn check_tx_poisoned(&self) -> Option<String> {
        self.tx_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, msg)| msg.clone())
    }

    fn record_tx_error(&self, err: &eve_db::TxError) {
        let (code, msg) = match err {
            eve_db::TxError::NonFinite { .. } | eve_db::TxError::RowLimit { .. } => {
                ("ValidationError".to_string(), err.to_string())
            }
            eve_db::TxError::Persist(_) | eve_db::TxError::Panicked { .. } => {
                ("PersistenceFailure".to_string(), err.to_string())
            }
        };
        let mut slot = self.tx_error.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some((code, msg));
        }
    }
}

/// Extracts the concrete [`DispatchScope`] attached to `db`, if any.
pub fn dispatch_scope_from_db(db: &eve_db::WorldRepository) -> Option<&DispatchScope> {
    dispatch_scope_from_trait(db.dispatch_scope().map(|arc| arc.as_ref()))
}

/// Downcasts an [`eve_db::DispatchTxScope`] trait object to [`DispatchScope`].
pub fn dispatch_scope_from_trait(
    scope: Option<&dyn eve_db::DispatchTxScope>,
) -> Option<&DispatchScope> {
    scope.and_then(|s| s.as_any().downcast_ref::<DispatchScope>())
}

/// Returns the active character ID inside `scope`, if any.
pub fn active_dispatch_char(scope: Option<&DispatchScope>) -> Option<i64> {
    scope.and_then(DispatchScope::active_char_id)
}

/// Returns `true` if `char_id` is the active character in `scope` (`#850`).
pub fn is_active_dispatch_char(scope: Option<&DispatchScope>, char_id: i64) -> bool {
    active_dispatch_char(scope) == Some(char_id)
}
