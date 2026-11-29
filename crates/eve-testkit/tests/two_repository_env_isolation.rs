//! Isolated integration test verifying [`TwoRepositoryPair`] stays strictly in-memory under
//! process-wide `EVOMU_DB_PATH`, `EVOMU_SNAPSHOT_PATH`, `EVOMU_DISABLE_DEMO_SEED`, and
//! `EVOMU_SDE_PATH` overrides (`#1583` Track 16b).
//!
//! Kept in its own standalone `[[test]]` binary so mutating DB/SDE env vars never races with
//! concurrent unit tests in `eve-testkit --lib`.

#![forbid(unsafe_code)]

use eve_db::WorldRepository;
use eve_sde::SdeRegistry;
use eve_testkit::process_global_ratchet::TwoRepositoryPair;
use std::path::PathBuf;
use std::sync::Arc;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "eve_process_global_ratchet_{prefix}_{}",
            std::process::id(),
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp workspace dir");
        Self(dir)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct EnvRestoreGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestoreGuard {
    fn capture(keys: &[&'static str]) -> Self {
        Self(keys.iter().map(|&k| (k, std::env::var_os(k))).collect())
    }
}

impl Drop for EnvRestoreGuard {
    fn drop(&mut self) {
        for (k, v) in self.0.drain(..) {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
}

#[test]
fn two_repository_pair_stays_isolated_in_memory_under_env_overrides() {
    let _env_write_lock = eve_testkit::lock_test_env_write();
    let _restore = EnvRestoreGuard::capture(&[
        "EVOMU_DB_PATH",
        "EVOMU_SNAPSHOT_PATH",
        "EVOMU_DISABLE_DEMO_SEED",
        "EVOMU_SDE_PATH",
    ]);
    let tmp = TempDirGuard::new("env_isolation");
    let db_path = tmp.0.join("shared_db.sqlite");
    let snap_path = tmp.0.join("shared_snap.json");
    let missing_sde_path = tmp.0.join("missing_sde.sqlite");
    std::env::set_var("EVOMU_DB_PATH", &db_path);
    std::env::set_var("EVOMU_SNAPSHOT_PATH", &snap_path);
    std::env::set_var("EVOMU_DISABLE_DEMO_SEED", "1");
    std::env::set_var("EVOMU_SDE_PATH", &missing_sde_path);

    let empty_pair = TwoRepositoryPair::new_empty_isolated();
    empty_pair.assert_distinct_instances();
    empty_pair
        .left_repo()
        .provision_player_account("only_left", "pw-left");
    assert_eq!(
        empty_pair
            .left_repo()
            .with_snapshot(|s| s.accounts.contains_key("only_left")),
        true
    );
    assert_eq!(
        empty_pair
            .right_repo()
            .with_snapshot(|s| s.accounts.contains_key("only_left")),
        false
    );
    assert!(!db_path.exists(), "EVOMU_DB_PATH must remain untouched");
    assert!(!snap_path.exists(), "EVOMU_SNAPSHOT_PATH must remain untouched");

    // Pre-create an empty DB at EVOMU_DB_PATH and confirm new_empty_isolated still ignores it.
    let seeded_disk = WorldRepository::open_sqlite(&db_path).expect("seed disk sqlite");
    seeded_disk.provision_player_account("disk_leak", "pw-disk");
    drop(seeded_disk);

    let clean_empty = TwoRepositoryPair::new_empty_isolated();
    assert!(
        clean_empty
            .left_repo()
            .with_snapshot(|s| !s.accounts.contains_key("disk_leak")),
        "new_empty_isolated must not load EVOMU_DB_PATH"
    );

    let demo_pair = TwoRepositoryPair::with_demo_seed_isolated();
    demo_pair.assert_distinct_instances();
    demo_pair
        .left_repo()
        .provision_player_account("demo_left_only", "pw");
    assert!(demo_pair
        .right_repo()
        .with_snapshot(|s| !s.accounts.contains_key("demo_left_only")));
    assert!(demo_pair
        .right_repo()
        .with_snapshot(|s| s.characters.contains_key(&90_000_001)));
    assert!(!snap_path.exists());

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
    let sde_pair = TwoRepositoryPair::with_demo_seed_with_sdes(
        make_race2_sde(999_001, 2),
        make_race2_sde(999_002, 4),
    );
    sde_pair.assert_distinct_instances();
    assert_eq!(
        sde_pair
            .left_repo()
            .with_snapshot(|s| s.skills[&90_000_001].get(&999_001).map(|sk| sk.level)),
        Some(2)
    );
    assert!(!sde_pair
        .left_repo()
        .with_snapshot(|s| s.skills[&90_000_001].contains_key(&999_002)));
    assert_eq!(
        sde_pair
            .right_repo()
            .with_snapshot(|s| s.skills[&90_000_001].get(&999_002).map(|sk| sk.level)),
        Some(4)
    );
    assert!(!sde_pair
        .right_repo()
        .with_snapshot(|s| s.skills[&90_000_001].contains_key(&999_001)));
}
