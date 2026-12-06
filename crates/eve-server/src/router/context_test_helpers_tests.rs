//! Shared `#[cfg(test)]` runtime test context and fixture helpers (`#1682`).
//!
//! Relocated downward from `services::fleet_social::fleet_social_fleet_ops::fleet_social_fleet_ops_tests`
//! into `runtime` so `platform`, `world-sim`, and `social` unit tests can construct deterministic
//! `ServerContext` / `VirtualServerClock` fixtures without introducing upward `-> social` references.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::{CharacterRecord, IskCents, VirtualServerClock, WorldStateSnapshot};
use std::sync::Arc;

pub(crate) fn test_ctx_and_clock(ts: u64) -> (ServerContext, Arc<VirtualServerClock>) {
    let clock = Arc::new(VirtualServerClock::with_fixed_base(ts));
    let ctx = ServerContext::new();
    ctx.set_clock(clock.clone());
    (ctx, clock)
}

pub(crate) fn test_ctx_with_clock(ts: u64) -> ServerContext {
    test_ctx_and_clock(ts).0
}

pub(crate) fn clone_char_with(
    snap: &WorldStateSnapshot,
    cid: i64,
    name: &str,
    corp_id: i64,
    sys_id: u32,
    ship_id: i64,
) -> CharacterRecord {
    let mut ch = snap
        .characters
        .values()
        .next()
        .expect("demo char seeded")
        .clone();
    ch.character_id = cid;
    ch.user_id = cid as u64;
    ch.name = name.to_string();
    ch.corporation_id = corp_id;
    ch.alliance_id = None;
    ch.station_id = None;
    ch.structure_id = None;
    ch.solar_system_id = sys_id;
    ch.active_ship_id = ship_id;
    ch.balance = IskCents::from_isk(100_000_000);
    ch
}
