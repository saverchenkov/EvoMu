//! Per-system actor-owned NPC runtime partition API on [`SystemRegistry`] (`#1541` Track G3s-N2b).
//!
//! Live solar-system actors own their `Arc<SystemNpcRuntime>` partition in `SystemActorState` and
//! publish it lock-free via `SystemView`; Cold solar systems park their partitions in
//! `SystemRegistry::cold_npc_runtime` using the existing `G3q` `ColdProbeStore` hand-off protocol.
//! Read closures always execute with zero locks held, and no method in this module wakes Cold
//! solar systems.

#![forbid(unsafe_code)]

use super::{
    handle_cmds, held_lock_ranks, lifecycle_sm, make_npc_runtime_replace_recovery,
    npc_runtime_arc_is_empty, ColdProbeStore, NpcRuntimeMutOp, SolarSystemId, SystemHandle,
    SystemRegistry, RANK_LEAF,
};
use crate::services::combat_crimewatch::ExtendedNpcEntity;
use crate::services::npc_runtime_store::{assert_partition_system_invariant, SystemNpcRuntime};
use std::collections::HashMap;
use std::sync::Arc;

struct PruneEmptyColdNpcPartitionGuard<'a> {
    by_system: &'a mut HashMap<SolarSystemId, Arc<SystemNpcRuntime>>,
    solar_system_id: SolarSystemId,
}

impl Drop for PruneEmptyColdNpcPartitionGuard<'_> {
    fn drop(&mut self) {
        if self
            .by_system
            .get(&self.solar_system_id)
            .is_some_and(|p| p.is_empty())
        {
            self.by_system.remove(&self.solar_system_id);
        }
    }
}

impl SystemRegistry {
    /// Returns an `O(1)` cloned `Arc<SystemNpcRuntime>` snapshot for `solar_system_id` from the
    /// live `SystemView` or Cold store without waking Cold systems (`#1541` Track G3s-N2b).
    pub fn snapshot_npc_runtime_for_system(&self, solar_system_id: u32) -> Arc<SystemNpcRuntime> {
        let slot_guard = self.read_systems_slot_map();
        let non_live_view = if let Some(slot) = slot_guard.get(&solar_system_id) {
            if let Some(rx) = slot.probe_view_rx() {
                #[cfg(test)]
                {
                    let cb = self
                        .lifecycle_test_hooks
                        .before_probe_view_borrow_hook
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                    if let Some(cb) = cb {
                        cb(solar_system_id);
                    }
                }
                let view = Arc::clone(&*rx.borrow());
                if matches!(
                    slot.probe_slot_access(),
                    lifecycle_sm::ProbeSlotAccess::Live(_)
                ) {
                    return Arc::clone(&view.npc_runtime);
                }
                Some(view)
            } else {
                None
            }
        } else {
            None
        };

        let (_g_unranked, _g_ranked);
        let cold: &ColdProbeStore<Arc<SystemNpcRuntime>> =
            if held_lock_ranks().iter().any(|&r| r >= RANK_LEAF) {
                _g_unranked = self
                    .cold_npc_runtime
                    .read_unranked()
                    .unwrap_or_else(|e| e.into_inner());
                &_g_unranked
            } else {
                _g_ranked = self
                    .cold_npc_runtime
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                &_g_ranked
            };

        if let Some(view) = non_live_view {
            let view_ep = view.npc_runtime_epoch;
            let global_ep = self
                .cold_npc_runtime_epoch
                .load(std::sync::atomic::Ordering::Acquire);
            let cold_ep = cold
                .system_epochs
                .get(&solar_system_id)
                .copied()
                .unwrap_or(global_ep);
            if view_ep > cold_ep || (view_ep == cold_ep && !view.npc_runtime.is_empty()) {
                return Arc::clone(&view.npc_runtime);
            }
        }

        cold.by_system
            .get(&solar_system_id)
            .map(Arc::clone)
            .unwrap_or_default()
    }

    /// Snapshots `solar_system_id`'s [`SystemNpcRuntime`] partition, drops all locks, and invokes
    /// `f` with zero locks held without waking Cold systems (`#1541` Track G3s-N2b).
    pub fn read_npc_runtime_for_system_with<R>(
        &self,
        solar_system_id: u32,
        f: impl FnOnce(&SystemNpcRuntime) -> R,
    ) -> R {
        let snapshot = self.snapshot_npc_runtime_for_system(solar_system_id);
        f(&snapshot)
    }

    /// Atomically mutates `solar_system_id`'s [`SystemNpcRuntime`] partition on its live actor or
    /// Cold store (pruning empty Cold partitions panic-safely) without waking Cold systems.
    pub fn try_mutate_npc_runtime_for_system_sync<R: Send + 'static>(
        &self,
        solar_system_id: u32,
        f: impl FnOnce(&mut SystemNpcRuntime) -> R + Send + 'static,
    ) -> Result<R, String> {
        let result_slot: Arc<std::sync::Mutex<Option<R>>> = Arc::new(std::sync::Mutex::new(None));
        let result_cb = Arc::clone(&result_slot);
        let op = NpcRuntimeMutOp::new(move |part| {
            let val = f(part);
            *result_cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(val);
        });
        self.execute_on_probe_system(
            solar_system_id,
            op,
            |handle, op| handle.try_mutate_npc_runtime_op_sync(op),
            |op| {
                let mut cold = self
                    .cold_npc_runtime
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let _prune = PruneEmptyColdNpcPartitionGuard {
                    by_system: &mut cold.by_system,
                    solar_system_id,
                };
                let entry = _prune.by_system.entry(solar_system_id).or_default();
                op.run(Arc::make_mut(entry));
                assert_partition_system_invariant(solar_system_id, entry.as_ref());
            },
        )?;
        let res = result_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| {
                format!("NPC runtime mutator for system {solar_system_id} produced no result")
            });
        res
    }

    /// Atomically mutates `solar_system_id`'s [`SystemNpcRuntime`] partition, routing to a live
    /// actor or Cold store without waking Cold systems (`#1541` Track G3s-N2b).
    pub fn mutate_npc_runtime_for_system_sync<R: Send + Default + 'static>(
        &self,
        solar_system_id: u32,
        f: impl FnOnce(&mut SystemNpcRuntime) -> R + Send + 'static,
    ) -> R {
        self.try_mutate_npc_runtime_for_system_sync(solar_system_id, f)
            .unwrap_or_default()
    }

    /// Cross-system R4 helper: locates the `solar_system_id` owning `ball_id` across live views
    /// and Cold partitions without waking Cold systems (`#1541`).
    pub fn find_npc_system_id(&self, ball_id: i64) -> Option<u32> {
        self.visit_effective_probes(
            &self.cold_npc_runtime,
            &self.cold_npc_runtime_epoch,
            |v| (v.npc_runtime_epoch, &v.npc_runtime),
            npc_runtime_arc_is_empty,
            |sys_id, part| {
                if part.npc_entities.contains_key(&ball_id) {
                    std::ops::ControlFlow::Break(sys_id)
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            },
        )
    }

    /// Cross-system R4 helper: mutates the [`ExtendedNpcEntity`] for `ball_id` in whichever system
    /// owns it with at most one actor command and zero Cold wakes (`#1541`).
    pub fn mutate_npc_any_system_sync<R: Send + 'static>(
        &self,
        ball_id: i64,
        f: impl FnOnce(&mut ExtendedNpcEntity) -> R + Send + 'static,
    ) -> Option<R> {
        let sys_id = self.find_npc_system_id(ball_id)?;
        self.mutate_npc_runtime_for_system_sync(sys_id, move |part| {
            part.npc_entities.get_mut(&ball_id).map(f)
        })
    }

    /// Cross-system R4 helper: removes the [`ExtendedNpcEntity`] (and weapon runtime) for `ball_id`
    /// from whichever system owns it without waking Cold systems (`#1541`).
    pub fn remove_npc_any_system_sync(&self, ball_id: i64) -> Option<ExtendedNpcEntity> {
        let sys_id = self.find_npc_system_id(ball_id)?;
        self.mutate_npc_runtime_for_system_sync(sys_id, move |part| {
            part.remove_npc_entity(ball_id)
        })
    }

    /// Cross-system R4 helper: collects non-empty `(solar_system_id, Arc<SystemNpcRuntime>)`
    /// snapshots across live and Cold systems, drops all locks, and invokes `visitor` (`#1541`).
    pub fn visit_all_npc_runtime_partitions(
        &self,
        mut visitor: impl FnMut(u32, &SystemNpcRuntime),
    ) {
        let mut snapshots: Vec<(u32, Arc<SystemNpcRuntime>)> = Vec::new();
        self.visit_effective_probes(
            &self.cold_npc_runtime,
            &self.cold_npc_runtime_epoch,
            |v| (v.npc_runtime_epoch, &v.npc_runtime),
            npc_runtime_arc_is_empty,
            |sys_id, part| {
                if !part.is_empty() {
                    snapshots.push((sys_id, Arc::clone(part)));
                }
                std::ops::ControlFlow::<()>::Continue(())
            },
        );
        for (sys_id, part) in snapshots {
            visitor(sys_id, &part);
        }
    }

    /// Cross-system R4 helper: replaces all NPC runtime partitions across live actors and Cold
    /// maps without waking Cold systems (`#1541`).
    pub fn replace_all_npc_runtime_sync(
        &self,
        partitions: impl IntoIterator<Item = (u32, SystemNpcRuntime)>,
    ) {
        let mut by_sys: HashMap<SolarSystemId, Arc<SystemNpcRuntime>> = HashMap::new();
        for (sys_id, part) in partitions {
            if part.is_empty() {
                continue;
            }
            assert_partition_system_invariant(sys_id, &part);
            by_sys.insert(sys_id, Arc::new(part));
        }
        self.replace_all_probes_in_registry(
            by_sys,
            &self.cold_npc_runtime,
            &self.npc_runtime_replace_epoch,
            &self.cold_npc_runtime_epoch,
            None,
            Arc::default,
            npc_runtime_arc_is_empty,
            make_npc_runtime_replace_recovery,
            SystemHandle::replace_npc_runtime_sync_with_epoch_recover,
        );
    }

    /// Cross-system R4 helper: clears all live and Cold NPC runtime partitions without waking
    /// Cold systems (`#1541`).
    pub fn clear_all_npc_runtime_sync(&self) {
        self.replace_all_npc_runtime_sync(std::iter::empty());
    }

    fn remove_behavior_debugging_on_live_handle(
        handle: &SystemHandle,
        entity_id: i64,
    ) -> handle_cmds::ActorProbeDispatch<std::ops::ControlFlow<()>, ()> {
        if !handle
            .view()
            .npc_runtime
            .behavior_debugging_active
            .contains(&entity_id)
        {
            // `actor_shutting_down.store(true, SeqCst)` happens-before `flush_shutdown_probes`
            // clears `view.npc_runtime`, so observing a cleared view while closing or after flush
            // must force a Cold retry rather than marking this system visited-live.
            if handle.is_actor_closed()
                || handle.is_actor_closed_for_current_thread()
                || !handle.probes_flushed_gate.is_pending()
            {
                return handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(());
            }
            return handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()));
        }
        let op = NpcRuntimeMutOp::new(move |part| {
            part.behavior_debugging_active.remove(&entity_id);
        });
        match handle.try_mutate_npc_runtime_op_sync(op) {
            handle_cmds::ActorProbeDispatch::Done(()) => {
                handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
            }
            handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
            }
            handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(_) => {
                handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
            }
        }
    }

    /// Cross-system R4 helper: removes `entity_id` from `behavior_debugging_active` across live
    /// actors (sending a command only when present in the live view) and non-live Cold partitions
    /// (pruning empty partitions), then returns whether `caller_system_id` still has active
    /// behavior debugging entries (`#1541`).
    pub fn remove_behavior_debugging_any_system_sync(
        &self,
        entity_id: i64,
        caller_system_id: Option<u32>,
    ) -> bool {
        self.run_across_live_and_cold_probe_systems(
            &mut (),
            |(), _, handle| Self::remove_behavior_debugging_on_live_handle(handle, entity_id),
            |(), sys_guard, visited_live| {
                let mut cold = self
                    .cold_npc_runtime
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let mut empty_keys = Vec::new();
                for (&sys_id, part) in cold.by_system.iter_mut() {
                    if Self::can_visit_cold_probe_system(sys_guard, visited_live, sys_id)
                        && part.behavior_debugging_active.contains(&entity_id)
                    {
                        let part_mut = Arc::make_mut(part);
                        part_mut.behavior_debugging_active.remove(&entity_id);
                        if part_mut.is_empty() {
                            empty_keys.push(sys_id);
                        }
                    }
                }
                for sys_id in empty_keys {
                    cold.by_system.remove(&sys_id);
                }
            },
        );
        caller_system_id.is_some_and(|sid| {
            self.read_npc_runtime_for_system_with(sid, |p| {
                !p.behavior_debugging_active.is_empty()
            })
        })
    }

    #[cfg(test)]
    pub(crate) fn has_npc_runtime_partition(&self, solar_system_id: u32) -> bool {
        let mut found = false;
        self.visit_effective_probes(
            &self.cold_npc_runtime,
            &self.cold_npc_runtime_epoch,
            |v| (v.npc_runtime_epoch, &v.npc_runtime),
            npc_runtime_arc_is_empty,
            |sys_id, part| {
                if sys_id == solar_system_id {
                    debug_assert!(
                        !part.is_empty(),
                        "empty Cold partition {sys_id} leaked in cold_npc_runtime"
                    );
                    found = true;
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            },
        );
        found
    }

    #[cfg(test)]
    pub(crate) fn npc_runtime_partition_count(&self) -> usize {
        let mut count = 0usize;
        self.visit_effective_probes(
            &self.cold_npc_runtime,
            &self.cold_npc_runtime_epoch,
            |v| (v.npc_runtime_epoch, &v.npc_runtime),
            npc_runtime_arc_is_empty,
            |sys_id, part| {
                debug_assert!(
                    !part.is_empty(),
                    "empty Cold partition {sys_id} leaked in cold_npc_runtime"
                );
                count += 1;
                std::ops::ControlFlow::<()>::Continue(())
            },
        );
        count
    }
}

#[cfg(test)]
#[path = "npc_runtime_tests.rs"]
mod tests;
