//! Deep branch-coverage and mutation-killing unit tests for `starter_characters`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::starter_characters::{
    grant_starter_plex_in_snapshot, should_grant_default_starter_plex, StarterCharOptions,
};
use eve_db::{ServerClock, VirtualServerClock, WorldRepository};
use eve_sde::SdeRegistry;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        Arc::new(SdeRegistry::open(SdeRegistry::default_db_path()).expect("open default SDE"))
    }))
}

fn fast_test_context(base_unix: u64) -> Arc<ServerContext> {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = Arc::new(ServerContext::with_sde_and_repository(shared_sde(), db));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(base_unix));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    ctx
}

#[tokio::test]
async fn starter_characters_task_local_and_plex_snapshot_grants_cover_all_branches() {
    assert!(should_grant_default_starter_plex(
        StarterCharOptions::default()
    ));
    assert!(!should_grant_default_starter_plex(StarterCharOptions {
        grant_default_starter_plex: false,
    }));

    let ctx = fast_test_context(1_800_000_000);
    ctx.db.with_mut_snapshot(|snap| {
        // 1. Non-positive grants (0 and <0) are exact no-ops
        grant_starter_plex_in_snapshot(snap, 801, 90_000_001, 0, 1_800_000_000);
        grant_starter_plex_in_snapshot(snap, 801, 90_000_001, -75, 1_800_000_000);
        assert_eq!(snap.account_plex_vault.get(&801).copied(), None);

        // 2. Character ID not in `snap.characters` uses `account_plex_vault` fallback and adds to non-zero prior balance
        snap.account_plex_vault.insert(802, 300);
        grant_starter_plex_in_snapshot(snap, 802, 999_777_666, 250, 1_800_000_000);
        assert_eq!(snap.account_plex_vault.get(&802).copied(), Some(550));

        // 3. Existing character updates vault and persists ledger state
        let ch = snap.characters[&90_000_001].clone();
        let before_bal = snap.account_plex_vault.get(&ch.user_id).copied().unwrap_or(0);
        grant_starter_plex_in_snapshot(snap, ch.user_id, ch.character_id, 120, 1_800_000_000);
        assert_eq!(snap.account_plex_vault.get(&ch.user_id).copied(), Some(before_bal + 120));
        assert!(!snap.quasar_state_blobs.is_empty());
    });
}
