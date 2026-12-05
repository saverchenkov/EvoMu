//! Ship combat HP, capacitor, and item damage persistence helpers (`#585`, `#846`, `#917`, `#1170`).
//!
//! Re-exports runtime-layer helpers from [`crate::system_actor::post_unlock::ship_condition_checkpoints`].
#![forbid(unsafe_code)]

#[cfg(test)]
pub(super) use crate::system_actor::post_unlock::ship_condition_checkpoints::persist_ship_combat_hp_batch_inner;
pub use crate::system_actor::post_unlock::ship_condition_checkpoints::{
    persist_existing_ship_combat_hp_batch_in_db, persist_existing_ship_combat_hp_for_system_in_db,
    persist_ship_combat_hp_batch_in_db, persist_ship_combat_hp_in_db,
};
