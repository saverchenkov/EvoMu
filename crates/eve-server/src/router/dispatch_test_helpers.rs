//! Test-only forwarding re-export keeping external `eve-server-it` suites compiling
//! without introducing production `runtime -> world-sim` edges in `router/dispatch.rs` (`#1681`).

pub use crate::services::mining_sites::seed_system_mining_sites_from_sde;
