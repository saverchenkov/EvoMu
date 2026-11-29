//! Isolated integration tests verifying env-var isolation for multi-context constructors and
//! end-to-end `ServerConfig::load_default_or_env()` process-env parsing (`#1583` Track 16b).
//!
//! Kept in its own standalone `[[test]]` binary so mutating `EVOMU_DB_PATH`,
//! `EVOMU_SNAPSHOT_PATH`, and `EVOMU_SDE_PATH` in-process never races with concurrent tests in
//! the shared `tests/it` binary after `eve-db` retired its production test-env seam.

#![forbid(unsafe_code)]

use eve_sde::SdeRegistry;
use eve_server::config::ServerConfig;
use eve_server::router::{ServerContext, TestContext};
use eve_testkit::process_global_ratchet::{TwoContextPair, TwoRepositoryPair};
use std::sync::Arc;

struct TwoServerContexts {
    pair: TwoContextPair<TestContext>,
}

impl TwoServerContexts {
    fn new() -> Self {
        let (left_sde, right_sde) = {
            let _env_guard = eve_testkit::lock_test_env_read();
            (
                Arc::new(eve_testkit::TestSde::with_canonical_seed()),
                Arc::new(eve_testkit::TestSde::with_canonical_seed()),
            )
        };
        let repos = TwoRepositoryPair::with_demo_seed_with_sdes(left_sde, right_sde);
        Self::build_isolated(repos, true)
    }

    fn new_empty() -> Self {
        Self::build_isolated(TwoRepositoryPair::new_empty_isolated(), false)
    }

    fn with_sdes(left_sde: Arc<SdeRegistry>, right_sde: Arc<SdeRegistry>) -> Self {
        let repos = TwoRepositoryPair::with_demo_seed_with_sdes(left_sde, right_sde);
        Self::build_isolated(repos, false)
    }

    fn build_isolated(repos: TwoRepositoryPair, seed_rng: bool) -> Self {
        let build_side = |sde: &Arc<SdeRegistry>, repo: &Arc<eve_db::WorldRepository>| {
            let server = ServerContext::with_sde_and_repository(
                Arc::clone(sde),
                Arc::clone(repo),
            );
            let server = if seed_rng {
                server.with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED)
            } else {
                server
            };
            let ctx = TestContext::from_server(server);
            ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(
                1_800_000_000,
            )));
            ctx
        };
        let left = build_side(repos.left_sde(), repos.left_repo());
        let right = build_side(repos.right_sde(), repos.right_repo());
        Self::from_pair(TwoContextPair::from_parts(left, right))
    }

    fn from_pair(pair: TwoContextPair<TestContext>) -> Self {
        assert_ne!(
            pair.left.instance_id, pair.right.instance_id,
            "TwoServerContexts must allocate distinct ServerContext instance_id values"
        );
        assert_ne!(
            pair.left.db.instance_id(),
            pair.right.db.instance_id(),
            "TwoServerContexts must allocate distinct WorldRepository instance_id values"
        );
        Self { pair }
    }

    fn left(&self) -> &TestContext {
        self.pair.left()
    }

    fn right(&self) -> &TestContext {
        self.pair.right()
    }
}

struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestore {
    fn capture(keys: &[&'static str]) -> Self {
        Self(keys.iter().map(|&k| (k, std::env::var_os(k))).collect())
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (k, v) in self.0.drain(..) {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}

struct TempDirGuard(std::path::PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn two_server_contexts_stay_in_memory_under_env_path_overrides() {
    let _lock = eve_testkit::lock_test_env_write();
    let _restore = EnvRestore::capture(&[
        "EVOMU_DB_PATH",
        "EVOMU_SNAPSHOT_PATH",
        "EVOMU_DISABLE_DEMO_SEED",
        "EVOMU_SDE_PATH",
    ]);

    let tmp_dir = std::env::temp_dir().join(format!("eve_it_two_ctx_env_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let _tmp_guard = TempDirGuard(tmp_dir.clone());
    let db_path = tmp_dir.join("shared.sqlite");
    let snap_path = tmp_dir.join("shared_snap.json");
    let missing_sde_path = tmp_dir.join("missing_sde.sqlite");
    std::env::set_var("EVOMU_DB_PATH", &db_path);
    std::env::set_var("EVOMU_SNAPSHOT_PATH", &snap_path);
    std::env::set_var("EVOMU_DISABLE_DEMO_SEED", "1");

    let empty = TwoServerContexts::new_empty();
    empty.left().db.provision_player_account("left_only", "pw");
    assert!(empty.left().db.with_snapshot(|s| s.accounts.contains_key("left_only")));
    assert!(empty.right().db.with_snapshot(|s| !s.accounts.contains_key("left_only")));
    assert!(!db_path.exists());

    let seeded = TwoServerContexts::new();
    seeded.left().db.provision_player_account("seeded_left", "pw");
    assert!(seeded.left().db.with_snapshot(|s| s.characters.contains_key(&90_000_001)));
    assert!(seeded.right().db.with_snapshot(|s| !s.accounts.contains_key("seeded_left")));
    assert!(!snap_path.exists());

    // Poison EVOMU_SDE_PATH and prove TwoServerContexts::with_sdes ignores it and seeds each
    // context's repository exclusively from its caller-supplied SdeRegistry.
    std::env::set_var("EVOMU_SDE_PATH", &missing_sde_path);
    let make_race2_sde = |skill_id: u32, level: u8| {
        let mut sde = SdeRegistry::default();
        sde.races.insert(
            2,
            eve_sde::RaceInfo {
                race_id: 2,
                name: "Minmatar".to_string(),
                corvette_type_id: None,
                starter_skills: std::collections::HashMap::from([(skill_id, level)]),
                description: String::new(),
            },
        );
        Arc::new(sde)
    };
    let custom = TwoServerContexts::with_sdes(
        make_race2_sde(999_001, 2),
        make_race2_sde(999_002, 4),
    );
    assert!(!Arc::ptr_eq(&custom.left().sde, &custom.right().sde));
    assert!(!Arc::ptr_eq(&custom.left().db, &custom.right().db));
    assert_eq!(
        custom
            .left()
            .db
            .with_snapshot(|s| s.skills[&90_000_001].get(&999_001).map(|sk| sk.level)),
        Some(2)
    );
    assert!(!custom
        .left()
        .db
        .with_snapshot(|s| s.skills[&90_000_001].contains_key(&999_002)));
    assert_eq!(
        custom
            .right()
            .db
            .with_snapshot(|s| s.skills[&90_000_001].get(&999_002).map(|sk| sk.level)),
        Some(4)
    );
    assert!(!custom
        .right()
        .db
        .with_snapshot(|s| s.skills[&90_000_001].contains_key(&999_001)));
}

#[test]
fn server_config_load_default_or_env_reads_real_process_env() {
    let _lock = eve_testkit::lock_test_env_write();
    let keys = [
        "EVOMU_CONFIG_PATH",
        "EVOMU_SDE_PATH",
        "EVOMU_DB_PATH",
        "EVOMU_SNAPSHOT_PATH",
        "EVOMU_STORAGE_BACKEND",
        "EVOMU_QUASAR_GRPC_PORT",
        "EVOMU_XMPP_PORT",
        "EVEMU_XMPP_PORT",
        "EVOMU_ALLOW_LOCAL_DEV_JWT",
        "EVOMU_SKILL_TRAINING_MULTIPLIER",
        "EVOMU_MINING_YIELD_MULTIPLIER",
    ];
    let _restore = EnvRestore::capture(&keys);
    for k in keys {
        std::env::remove_var(k);
    }

    std::env::set_var("EVOMU_CONFIG_PATH", "   ");
    std::env::set_var("EVOMU_SDE_PATH", "/tmp/evomu_smoke_sde.sqlite");
    std::env::set_var("EVOMU_DB_PATH", "/tmp/evomu_smoke_world.sqlite");
    std::env::set_var("EVOMU_SNAPSHOT_PATH", "/tmp/evomu_smoke_ignored.sqlite");
    std::env::set_var("EVOMU_QUASAR_GRPC_PORT", "27105");
    std::env::set_var("EVOMU_XMPP_PORT", "5333");
    std::env::set_var("EVOMU_ALLOW_LOCAL_DEV_JWT", "true");
    std::env::set_var("EVOMU_SKILL_TRAINING_MULTIPLIER", "3.5");

    let cfg = ServerConfig::load_default_or_env().expect("load_default_or_env with real env");
    assert_eq!(cfg.sde_path, "/tmp/evomu_smoke_sde.sqlite");
    assert_eq!(cfg.world_db_path, "/tmp/evomu_smoke_world.sqlite");
    assert_eq!(cfg.quasar_grpc_port, 27_105);
    assert_eq!(cfg.xmpp_port, 5_333);
    assert!(cfg.feature_flags.allow_local_dev_gateway_jwt);
    assert!((cfg.skill_training_multiplier() - 3.5).abs() < 1e-12);

    std::env::remove_var("EVOMU_DB_PATH");
    std::env::set_var("EVOMU_SNAPSHOT_PATH", "/tmp/evomu_smoke_snap.sqlite");
    std::env::set_var("EVOMU_ALLOW_LOCAL_DEV_JWT", "false");
    let cfg_snap =
        ServerConfig::load_default_or_env().expect("load_default_or_env snapshot fallback");
    assert_eq!(cfg_snap.world_db_path, "/tmp/evomu_smoke_snap.sqlite");
    assert!(!cfg_snap.feature_flags.allow_local_dev_gateway_jwt);
}
