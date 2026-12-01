//! Re-export of shared `EsiRuntimeState` moved down into `eve-server::esi_runtime_state`
//! (`#1679` Step B), keeping the `crate::esi::runtime_state::*` module path and its unit tests.

#![forbid(unsafe_code)]

pub use crate::esi_runtime_state::{
    EsiCalendarEvent, EsiContactEntry, EsiContactNotification, EsiCorpHistoryEntry, EsiMailLabel,
    EsiMailMeta, EsiRuntimeState,
};

#[cfg(test)]
#[path = "runtime_state_unit_tests.rs"]
mod runtime_state_unit_tests;

#[cfg(test)]
#[path = "runtime_state_edges_tests.rs"]
mod runtime_state_edges_tests;
