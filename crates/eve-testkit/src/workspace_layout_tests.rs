//! Unit tests verifying dual-path IT auto-detection, multi-crate server scanning,
//! and single-crate live parity across `crates/eve-testkit/` (`#1679` Step 5a).

use super::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "evomu_step5a_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create tempdir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_rel(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&p, body).expect("write test fixture file");
}

fn seed_clean_multi_crate_workspace(root: &Path) {
    write_rel(
        root,
        "Cargo.toml",
        r#"
[workspace]
resolver = "2"
members = [
    "crates/eve-db",
    "crates/eve-server",
    "crates/eve-esi",
    "crates/eve-server-economy",
    "crates/eve-server-it",
]
"#,
    );
    write_rel(root, "crates/eve-db/src/lib.rs", "pub fn db() {}\n");
    write_rel(
        root,
        "crates/eve-server/src/lib.rs",
        "pub mod domain;\npub mod router;\npub mod services;\n",
    );
    write_rel(
        root,
        "crates/eve-server/src/domain/mod.rs",
        "pub fn init() {}\n",
    );
    write_rel(
        root,
        "crates/eve-server/src/router/mod.rs",
        "pub fn route() {}\n",
    );
    write_rel(
        root,
        "crates/eve-server/src/services/mod.rs",
        "pub mod market;\n",
    );
    write_rel(
        root,
        "crates/eve-server/src/services/market.rs",
        "pub fn tick() {}\n",
    );
    write_rel(
        root,
        "crates/eve-esi/src/lib.rs",
        "use router::handle;\npub mod router;\npub mod routes;\npub fn boot() {\n    crate::routes::ping();\n    let _ = crate::router::handle(\"/cdn/maptags/1\");\n    eve_server::domain::init();\n}\n",
    );
    write_rel(
        root,
        "crates/eve-esi/src/router.rs",
        "pub fn handle(_p: &str) -> bool {\n    crate::routes::ping();\n    true\n}\n",
    );
    write_rel(root, "crates/eve-esi/src/routes.rs", "pub fn ping() {}\n");
    write_rel(
        root,
        "crates/eve-server-economy/src/lib.rs",
        "pub mod services;\n",
    );
    write_rel(
        root,
        "crates/eve-server-economy/src/services/mod.rs",
        "pub mod wallet;\npub use wallet::settle;\n",
    );
    write_rel(
        root,
        "crates/eve-server-economy/src/services/wallet.rs",
        "pub fn settle() {\n    eve_server::domain::init();\n}\n",
    );
}

#[test]
fn dual_path_it_scanners_handle_extracted_crate_legacy_layout_and_missing_dir() {
    // 1. Extracted `crates/eve-server-it/{tests/it, src}` layout
    let extracted = TempDirGuard::new("extracted_it");
    seed_clean_multi_crate_workspace(extracted.path());
    write_rel(
        extracted.path(),
        "crates/eve-server-it/Cargo.toml",
        "[package]\nname = \"eve-server-it\"\nversion = \"0.1.0\"\n",
    );
    write_rel(
        extracted.path(),
        "crates/eve-server-it/src/lib.rs",
        "pub fn ok_helper() {}\n",
    );
    write_rel(
        extracted.path(),
        "crates/eve-server-it/tests/it/suite.rs",
        "#[test]\nfn clean_it() {}\n",
    );

    let mut raw_dispatch_ratchet = crate::client_harness::RawDispatchRatchet {
        version: 1,
        max_raw_dispatch_calls: 0,
        max_files_with_raw_dispatch: 0,
    };
    raw_dispatch_ratchet
        .verify_workspace(extracted.path())
        .expect("clean extracted IT layout passes 0 raw_dispatch ratchet");

    let mut client_compat = crate::client_compat_ratchet::ClientCompatRatchet::load_default()
        .expect("load default client_compat_ratchet");
    client_compat
        .verify_workspace(extracted.path())
        .expect("clean extracted IT layout passes client_compat_ratchet");

    let fixture_ratchet_path = crate::test_fixture_ratchet::default_ratchet_path();
    crate::test_fixture_ratchet::check_test_fixture_ratchet_in_workspace(
        &fixture_ratchet_path,
        extracted.path(),
    )
    .expect("clean extracted IT layout passes test_fixture_ratchet");

    // Inject raw dispatch_rpc(..., None) in BOTH `crates/eve-server-it/src/` and `tests/it/`
    write_rel(
        extracted.path(),
        "crates/eve-server-it/src/helpers.rs",
        "pub async fn call_raw(ctx: &Ctx) {\n    ctx.dispatch_rpc(\"svc\", \"m\", None);\n}\n",
    );
    write_rel(
        extracted.path(),
        "crates/eve-server-it/tests/it/suite.rs",
        "pub async fn call_raw(ctx: &Ctx) {\n    ctx.dispatch_rpc(\"svc\", \"m\", None);\n}\n",
    );
    let err_raw = raw_dispatch_ratchet
        .verify_workspace(extracted.path())
        .expect_err("extracted IT layout with raw None dispatch must fail");
    assert!(
        err_raw.contains("found 2"),
        "expected 2 raw None calls across src/ + tests/it/, got:\n{err_raw}"
    );
    raw_dispatch_ratchet.max_raw_dispatch_calls = 2;
    raw_dispatch_ratchet.max_files_with_raw_dispatch = 2;
    let raw_report = raw_dispatch_ratchet
        .verify_workspace(extracted.path())
        .expect("updated ceiling 2 accepts extracted IT layout");
    assert_eq!(raw_report.raw_none_calls, 2);
    assert_eq!(raw_report.files_with_raw_none, 2);

    // ClientCompatRatchet must flag unlisted IT dispatch files in both `src/` and `tests/it/`
    let err_compat_unlisted = client_compat
        .verify_workspace(extracted.path())
        .expect_err("unlisted extracted IT dispatch_rpc files must fail");
    assert!(
        err_compat_unlisted.contains("helpers.rs") && err_compat_unlisted.contains("suite.rs"),
        "must report unlisted helpers.rs and suite.rs, got:\n{err_compat_unlisted}"
    );

    // Verify allowlist accepts BOTH post-move repo-rel (`crates/eve-server-it/...`) and bare keys
    client_compat.allowed_it_dispatch_rpc_files = vec![
        "crates/eve-server-it/tests/it/suite.rs".to_string(),
        "helpers.rs".to_string(),
    ];
    client_compat.allowed_it_dispatch_rpc_files.sort();
    client_compat
        .verify_workspace(extracted.path())
        .expect("allowlisted extracted IT files pass client_compat_ratchet");

    // Inject direct compat-layer call into `crates/eve-server-it/src/helpers.rs` WITHOUT
    // `#[cfg(test)]` or `tests/` in filename: must STILL trigger `direct_layer_test_calls`!
    write_rel(
        extracted.path(),
        "crates/eve-server-it/src/helpers.rs",
        "pub fn sneaky(ctx: &Ctx, args: Vec<u8>) {\n    ctx.dispatch_rpc(\"svc\", \"m\", Some(1));\n    let _ = normalize_macho_rpc_reply(args);\n}\n",
    );
    let err_direct = client_compat
        .verify_workspace(extracted.path())
        .expect_err("direct compat-layer call inside eve-server-it/src must fail");
    assert!(
        err_direct.contains("crates/eve-server-it/src/helpers.rs"),
        "direct_layer_test_calls must cite crates/eve-server-it/src/helpers.rs, got:\n{err_direct}"
    );

    // Test fixture & mission store hygiene across BOTH `crates/eve-server-it/src` and `tests/it`
    write_rel(
        extracted.path(),
        "crates/eve-server-it/src/helpers.rs",
        "pub fn helper(client: &Client, mission: ActiveMissionRecord) -> SessionState {\n    let s = SessionState { user_id: 1 };\n    s\n}\n",
    );
    write_rel(
        extracted.path(),
        "crates/eve-server-it/tests/it/suite.rs",
        "pub async fn bad_it(client: &Client) {\n    let _ = client.call_ok(\"x\", vec![]);\n}\n",
    );
    let err_fix = crate::test_fixture_ratchet::check_test_fixture_ratchet_in_workspace(
        &fixture_ratchet_path,
        extracted.path(),
    )
    .expect_err("extracted IT fixture regressions must fail");
    assert!(
        err_fix.contains("crates/eve-server-it/src/helpers.rs")
            && err_fix.contains("crates/eve-server-it/tests/it/suite.rs"),
        "expected errors citing both crates/eve-server-it/src/helpers.rs and tests/it/suite.rs, got:\n{err_fix}"
    );

    // 2. Legacy `crates/eve-server/tests/it/` layout
    let legacy = TempDirGuard::new("legacy_it");
    seed_clean_multi_crate_workspace(legacy.path());
    write_rel(
        legacy.path(),
        "crates/eve-server/tests/it/suite.rs",
        "pub fn bad(client: &Client) {\n    let _ = client.call_ok(\"x\", vec![]);\n    ctx.dispatch_rpc(\"svc\", \"m\", None);\n}\n",
    );
    let err_leg_fix = crate::test_fixture_ratchet::check_test_fixture_ratchet_in_workspace(
        &fixture_ratchet_path,
        legacy.path(),
    )
    .expect_err("legacy IT fixture violation must fail");
    assert!(
        err_leg_fix.contains("crates/eve-server/tests/it/suite.rs"),
        "expected legacy path in error, got:\n{err_leg_fix}"
    );
    let err_leg_disp = crate::client_harness::RawDispatchRatchet {
        version: 1,
        max_raw_dispatch_calls: 0,
        max_files_with_raw_dispatch: 0,
    }
    .verify_workspace(legacy.path())
    .expect_err("legacy raw dispatch violation must fail");
    assert!(err_leg_disp.contains("found 1"), "got:\n{err_leg_disp}");

    // 3. Simultaneous legacy `crates/eve-server/tests/it/` and active `crates/eve-server-it/`
    // must scan BOTH trees so legacy tests are never shadowed during `#1680` extraction (F-03).
    let both_active = TempDirGuard::new("both_active_it");
    seed_clean_multi_crate_workspace(both_active.path());
    write_rel(
        both_active.path(),
        "crates/eve-server/tests/it/legacy_bad.rs",
        "pub fn leg(client: &Client) {\n    let _ = client.call_ok(\"x\", vec![]);\n    ctx.dispatch_rpc(\"svc\", \"m\", None);\n}\n",
    );
    write_rel(
        both_active.path(),
        "crates/eve-server-it/tests/it/extracted_bad.rs",
        "pub fn ext(client: &Client) {\n    let _ = client.call_ok(\"y\", vec![]);\n    ctx.dispatch_rpc(\"svc\", \"m\", None);\n}\n",
    );
    let err_both_raw = crate::client_harness::RawDispatchRatchet {
        version: 1,
        max_raw_dispatch_calls: 0,
        max_files_with_raw_dispatch: 0,
    }
    .verify_workspace(both_active.path())
    .expect_err("simultaneous IT dirs must detect raw None calls in both trees");
    assert!(
        err_both_raw.contains("found 2 calls") || err_both_raw.contains("found 2"),
        "expected 2 raw None calls across both legacy and extracted IT dirs, got:\n{err_both_raw}"
    );
    let err_both_fix = crate::test_fixture_ratchet::check_test_fixture_ratchet_in_workspace(
        &fixture_ratchet_path,
        both_active.path(),
    )
    .expect_err("simultaneous IT dirs must catch fixture issues in both trees");
    assert!(
        err_both_fix.contains("crates/eve-server/tests/it/legacy_bad.rs")
            && err_both_fix.contains("crates/eve-server-it/tests/it/extracted_bad.rs"),
        "expected violations in both legacy and extracted IT trees, got:\n{err_both_fix}"
    );

    // 4. Explicit directory helpers must fail loudly when given missing directories or empty slices (F-05)
    let missing_tests = legacy.path().join("crates/eve-server/nonexistent_tests");
    let existing_tests = legacy.path().join("crates/eve-server/tests");
    let existing_src = legacy.path().join("crates/eve-server/src");
    let missing_src = legacy.path().join("crates/eve-server/nonexistent_src");
    assert!(
        crate::test_fixture_ratchet::scan_direct_mission_store_access_counts(
            &missing_tests,
            &existing_src,
        )
        .is_err(),
        "missing explicit tests_dir must return Err, never Ok(empty)"
    );
    assert!(
        crate::test_fixture_ratchet::scan_direct_mission_store_access_counts(
            &existing_tests,
            &missing_src,
        )
        .is_err(),
        "missing explicit src_dir must return Err, never Ok(empty)"
    );
    assert!(
        crate::test_fixture_ratchet::scan_it_fixture_counts_in_dirs(&[]).is_err(),
        "scan_it_fixture_counts_in_dirs(&[]) must fail loudly"
    );

    // 5. Missing IT dir must fail loudly with zero silent skips across all IT verifiers
    let missing = TempDirGuard::new("missing_it");
    seed_clean_multi_crate_workspace(missing.path());
    for err in [
        crate::test_fixture_ratchet::check_test_fixture_ratchet_in_workspace(
            &fixture_ratchet_path,
            missing.path(),
        )
        .expect_err("test_fixture_ratchet must fail loudly when IT dir is missing"),
        crate::client_harness::RawDispatchRatchet {
            version: 1,
            max_raw_dispatch_calls: 0,
            max_files_with_raw_dispatch: 0,
        }
        .verify_workspace(missing.path())
        .expect_err("RawDispatchRatchet must fail loudly when IT dir is missing"),
        client_compat
            .verify_workspace(missing.path())
            .expect_err("ClientCompatRatchet must fail loudly when IT dir is missing"),
    ] {
        assert!(
            err.contains("eve-server-it") && err.contains("eve-server"),
            "missing IT error must mention both candidate paths, got:\n{err}"
        );
    }
}

#[test]
fn multi_crate_server_scanners_flag_sibling_crates_and_skip_eve_server_it() {
    let ws = TempDirGuard::new("multi_crate_scan");
    seed_clean_multi_crate_workspace(ws.path());
    write_rel(
        ws.path(),
        "crates/eve-server-it/tests/it/suite.rs",
        "#[test]\nfn it_ok() {}\n",
    );
    // Process-global static in `crates/eve-server-it/src` MUST be ignored because `eve-server-it`
    // is an integration-test crate, not production server code.
    write_rel(
        ws.path(),
        "crates/eve-server-it/src/helpers.rs",
        "use std::sync::OnceLock;\nstatic HARNESS_CACHE: OnceLock<u64> = OnceLock::new();\n",
    );

    // Clean baseline across ALL multi-crate ratchets passes
    crate::arch_debt_ratchet::ArchDebtRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes arch_debt");
    crate::classification_ratchet::ClassificationRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes classification");
    crate::full_table_walk_ratchet::FullTableWalkRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes full_table_walk");
    crate::quantity_cast_ratchet::QuantityCastRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes quantity_cast");
    crate::system_lifecycle_ratchet::SystemLifecycleRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes system_lifecycle");
    crate::notify_ratchet::RawNotifyRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes notify");
    crate::client_contract::UntypedUserErrorRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes untyped_user_error");
    crate::client_compat_ratchet::ClientCompatRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes client_compat");
    crate::process_global_ratchet::ProcessGlobalRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("clean multi-crate passes process_global (excluding eve-server-it)");
    crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
        .expect("clean multi-crate passes slash_domain_guard");

    // Cross-crate LayerRatchet scan:
    // - `eve-esi/src/lib.rs` calling `crate::routes::ping()` is same-layer `esi` (0 wrong refs)
    // - `eve-esi/src/lib.rs` calling `eve_server::domain::init()` is `esi -> foundation` (valid direction)
    // - Adding `eve_esi::routes::ping()` into `eve-server/src/router/mod.rs` creates `runtime -> esi`!
    let mut layer_ratchet = crate::layer_ratchet::LayerRatchet {
        version: 1,
        owning_issue: 1679,
        description: "synthetic multi-crate".to_string(),
        enforce: true,
        layers: vec![
            "runtime".into(),
            "foundation".into(),
            "quasar".into(),
            "meta".into(),
            "pve".into(),
            "structures".into(),
            "space".into(),
            "economy".into(),
            "social".into(),
            "esi".into(),
        ],
        top_level: BTreeMap::from([
            ("lib".into(), "runtime".into()),
            ("domain".into(), "foundation".into()),
            ("router".into(), "runtime".into()),
            ("services/mod.rs".into(), "runtime".into()),
        ]),
        service_exact: BTreeMap::new(),
        service_prefix: BTreeMap::from([
            ("market".into(), "economy".into()),
            ("wallet".into(), "economy".into()),
            ("foundation".into(), "foundation".into()),
        ]),
        service_default: "meta".into(),
        service_aliases: BTreeMap::new(),
        budgets: Default::default(),
    };
    let clean_layers = layer_ratchet
        .verify_workspace(ws.path())
        .expect("clean cross-crate layer deps pass (including eve-esi/src/router.rs)");
    assert_eq!(clean_layers.production.wrong_direction_total, 0);

    // Exercise F-01 and F-02:
    // - `eve-server/src/router/mod.rs` (runtime) calling `eve_esi::router::handle("/cdn/maptags/1")`
    //   and `eve_server_economy::services::settle()` must flag `runtime->esi` AND `runtime->economy`
    //   instead of colliding on `"router"` / `services/mod.rs` as `"runtime"`.
    // - `eve-server/src/domain/mod.rs` (foundation) calling `eve_server_economy::services::settle()`
    //   AND `eve-server-economy/src/services/foundation_hook.rs` (foundation) calling `crate::services::settle()`
    //   must flag `foundation->economy` (2 edges), NOT resolve `services/mod.rs` to `"runtime"`.
    write_rel(
        ws.path(),
        "crates/eve-server/src/router/mod.rs",
        "pub fn route() {\n    let _ = eve_esi::router::handle(\"/cdn/maptags/1\");\n    eve_server_economy::services::settle();\n}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/domain/mod.rs",
        "pub fn init() {}\npub fn bad_foundation() { eve_server_economy::services::settle(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/mod.rs",
        "pub mod wallet;\npub mod foundation_hook;\npub use wallet::settle;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/foundation_hook.rs",
        "pub fn bad_upcall() { crate::services::settle(); }\n",
    );
    let err_layer = layer_ratchet
        .verify_workspace(ws.path())
        .expect_err("cross-crate runtime->esi, runtime->economy, foundation->economy must fail over 0 budget");
    assert!(
        err_layer.contains("production runtime->esi: observed 1 > budget 0")
            && err_layer.contains("production runtime->economy: observed 1 > budget 0")
            && err_layer.contains("production foundation->economy: observed 2 > budget 0"),
        "expected cross-crate runtime->esi, runtime->economy, and foundation->economy violations, got:\n{err_layer}"
    );
    layer_ratchet
        .budgets
        .production
        .insert("runtime->esi".into(), 1);
    layer_ratchet
        .budgets
        .production
        .insert("runtime->economy".into(), 1);
    layer_ratchet
        .budgets
        .production
        .insert("foundation->economy".into(), 2);
    layer_ratchet
        .verify_workspace(ws.path())
        .expect("budgeted cross-crate dependencies pass");

    // Inject violations across sibling server crates (`crates/eve-esi` and `crates/eve-server-economy`)
    write_rel(
        ws.path(),
        "crates/eve-esi/src/esi_violations.rs",
        r#"
use std::sync::OnceLock;
static SNOOK_GLOBAL: OnceLock<u64> = OnceLock::new();

pub fn naughty(
    group_id: u32,
    snap: &WorldStateSnapshot,
    sys: &mut SysMgr,
    session: &Session,
) -> Result<(), BridgeRpcError> {
    let _now = std::time::SystemTime::now();
    let _is_ship = group_id == 53;
    let _n = snap.items.values().count();
    let _s = sys.get_or_spawn(&1);
    session.push_notification("OnBad", vec![]);
    Err(BridgeRpcError::user_error("CustomError"))
}
"#,
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/bad_svc.rs",
        r#"
pub fn qty_bug(qty: i64, ctx: &ServerContext, msg: &str) -> i32 {
    ensure_sde_initialized();
    let _gm = msg.starts_with("/gm");
    if ctx.caller_trace == CallerTrace::Direct {
        return 0;
    }
    qty as i32
}
"#,
    );
    write_rel(
        ws.path(),
        "crates/eve-esi/src/domain/gm_evil.rs",
        "pub fn cheat() {}\n",
    );

    let err_arch = crate::arch_debt_ratchet::ArchDebtRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("arch_debt must catch violation in eve-esi");
    assert!(
        err_arch.contains("crates/eve-esi/src/esi_violations.rs"),
        "arch_debt error must cite sibling crate path, got:\n{err_arch}"
    );

    let err_cls = crate::classification_ratchet::ClassificationRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("classification must catch group_id == 53 in eve-esi");
    assert!(
        err_cls.contains("crates/eve-esi/src/esi_violations.rs"),
        "classification error must cite sibling crate path, got:\n{err_cls}"
    );

    let err_walk = crate::full_table_walk_ratchet::FullTableWalkRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("full_table_walk must catch snap.items.values() in eve-esi");
    assert!(
        err_walk.contains("crates/eve-esi/src/esi_violations.rs"),
        "full_table_walk error must cite sibling crate path, got:\n{err_walk}"
    );

    let err_qty = crate::quantity_cast_ratchet::QuantityCastRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("quantity_cast must catch qty as i32 in eve-server-economy/src/services");
    assert!(
        err_qty.contains("crates/eve-server-economy/src/services/bad_svc.rs"),
        "quantity_cast error must cite sibling crate path, got:\n{err_qty}"
    );

    let err_life = crate::system_lifecycle_ratchet::SystemLifecycleRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("system_lifecycle must catch get_or_spawn and ensure_sde_initialized across sibling crates");
    assert!(
        err_life.contains("crates/eve-esi/src/esi_violations.rs")
            && err_life.contains("crates/eve-server-economy/src/services/bad_svc.rs"),
        "system_lifecycle error must cite both sibling crates, got:\n{err_life}"
    );

    let notify_report = crate::notify_ratchet::scan_raw_notify_calls_in_workspace(ws.path())
        .expect("scan raw notify across multi-crate workspace");
    assert_eq!(
        notify_report
            .per_file_raw_notify
            .get("crates/eve-esi/src/esi_violations.rs"),
        Some(&1),
        "per_file_raw_notify must key sibling violation under crates/eve-esi/src/esi_violations.rs"
    );
    let err_notify = crate::notify_ratchet::RawNotifyRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("raw notify must catch push_notification in eve-esi");
    assert!(
        err_notify.contains("found 1 calls across 1 files"),
        "notify error must report 1 call across 1 files, got:\n{err_notify}"
    );

    let err_uerr = crate::client_contract::UntypedUserErrorRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("untyped_user_error must catch user_error in eve-esi");
    assert!(
        err_uerr.contains("crates/eve-esi/src/esi_violations.rs"),
        "untyped_user_error must cite sibling crate path, got:\n{err_uerr}"
    );

    let err_pg = crate::process_global_ratchet::ProcessGlobalRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("process_global must catch OnceLock in eve-esi");
    assert!(
        err_pg.contains("eve-esi") && err_pg.contains("esi_violations.rs"),
        "process_global must cite eve-esi/esi_violations.rs, got:\n{err_pg}"
    );

    let err_compat = crate::client_compat_ratchet::ClientCompatRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect_err("client_compat must catch caller_trace comparison in sibling service");
    assert!(
        err_compat.contains("crates/eve-server-economy/src/services/bad_svc.rs"),
        "client_compat must cite sibling service path, got:\n{err_compat}"
    );

    // Verify extracted `crates/eve-esi/src/router.rs` HTTP `.starts_with("/...")` route
    // passes `slash_domain_guard` cleanly without false positives (F-04), while `/gm` prefix
    // parsing inside sibling non-HTTP services and `domain/gm_*.rs` still fail.
    write_rel(
        ws.path(),
        "crates/eve-esi/src/router.rs",
        "pub fn handle(p: &str) -> bool {\n    crate::routes::ping();\n    p.starts_with(\"/cdn/maptags/\")\n}\n",
    );
    let _ = std::fs::remove_file(ws.path().join("crates/eve-esi/src/domain/gm_evil.rs"));
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/bad_svc.rs",
        "pub fn clean_svc() {}\n",
    );
    crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
        .expect("HTTP route .starts_with(\"/...\") in crates/eve-esi/src/router.rs must pass slash_domain_guard");
    write_rel(
        ws.path(),
        "crates/eve-esi/src/domain/gm_evil.rs",
        "pub fn cheat() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/bad_svc.rs",
        "pub fn bad_slash(msg: &str) -> bool {\n    msg.starts_with(\"/gm\")\n}\n",
    );

    let err_slash = crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
        .expect_err("slash_domain_guard must catch domain/gm_evil.rs and /gm prefix parse");
    assert!(
        err_slash.contains("crates/eve-esi/src/domain/gm_evil.rs")
            && err_slash.contains("crates/eve-server-economy/src/services/bad_svc.rs")
            && !err_slash.contains("crates/eve-esi/src/router.rs"),
        "slash_domain_guard must flag gm_evil.rs + bad_svc.rs while allowing eve-esi/src/router.rs, got:\n{err_slash}"
    );
}

#[test]
fn live_workspace_single_crate_and_multicrate_server_ratchets_agree() {
    let root = default_workspace_root();
    let server_dir = root.join("crates/eve-server");
    let server_src = server_dir.join("src");
    let server_services = server_src.join("services");

    let arch_single = crate::arch_debt_ratchet::scan_arch_debt_in_dir(&server_src).unwrap();
    let arch_ws = crate::arch_debt_ratchet::scan_arch_debt_in_workspace(&root).unwrap();
    assert_eq!(arch_single, arch_ws);

    let cls_single = crate::classification_ratchet::scan_server_src_dir(&server_src).unwrap();
    let cls_ws = crate::classification_ratchet::scan_workspace(&root).unwrap();
    assert_eq!(cls_single.files_scanned, cls_ws.files_scanned);
    assert_eq!(cls_single.per_rule_files, cls_ws.per_rule_files);
    assert_eq!(cls_single.lines_by_rule_file, cls_ws.lines_by_rule_file);

    let walk_single = crate::full_table_walk_ratchet::scan_server_src_dir(&server_src).unwrap();
    let walk_ws = crate::full_table_walk_ratchet::scan_workspace(&root).unwrap();
    assert_eq!(walk_single.files_scanned, walk_ws.files_scanned);
    assert_eq!(walk_single.per_rule_files, walk_ws.per_rule_files);
    assert_eq!(walk_single.lines_by_rule_file, walk_ws.lines_by_rule_file);

    let qty_single =
        crate::quantity_cast_ratchet::scan_services_dir_for_quantity_casts(&server_services)
            .unwrap();
    let qty_ws = crate::quantity_cast_ratchet::scan_workspace_for_quantity_casts(&root).unwrap();
    assert_eq!(qty_single.scanned_files, qty_ws.scanned_files);
    assert_eq!(qty_single.direct_counts, qty_ws.direct_counts);
    assert_eq!(qty_single.clamped_counts, qty_ws.clamped_counts);
    assert_eq!(qty_single.findings.len(), qty_ws.findings.len());

    let life_single = crate::system_lifecycle_ratchet::SystemLifecycleRatchet::load_default()
        .unwrap()
        .verify_dir(&server_src)
        .unwrap();
    let life_ws = crate::system_lifecycle_ratchet::SystemLifecycleRatchet::load_default()
        .unwrap()
        .verify_workspace(&root)
        .unwrap();
    assert_eq!(life_single, life_ws);

    let notify_single = crate::notify_ratchet::scan_raw_notify_calls_in_dir(&server_src).unwrap();
    let notify_ws = crate::notify_ratchet::scan_raw_notify_calls_in_workspace(&root).unwrap();
    assert_eq!(notify_single.raw_notify_calls, notify_ws.raw_notify_calls);
    assert_eq!(
        notify_single.per_file_raw_notify,
        notify_ws.per_file_raw_notify
    );

    let slash_single = crate::slash_domain_guard::scan_slash_domain_closure(&server_src).unwrap();
    let slash_ws =
        crate::slash_domain_guard::scan_workspace_slash_domain_closure(&root).unwrap();
    assert_eq!(
        slash_single.scanned_domain_modules,
        slash_ws.scanned_domain_modules
    );
    assert_eq!(
        slash_single.domain_non_gm_caller_counts,
        slash_ws.domain_non_gm_caller_counts
    );
}

#[test]
fn live_workspace_single_crate_and_multicrate_layer_and_it_ratchets_agree() {
    let root = default_workspace_root();
    let server_dir = root.join("crates/eve-server");
    let server_src = server_dir.join("src");
    let server_tests = server_dir.join("tests");
    let it_dir = resolve_it_tests_dir(&root).expect("live IT dir");

    let layer_ratchet = crate::layer_ratchet::LayerRatchet::load_default().unwrap();
    let layer_single = layer_ratchet.scan(&server_src).unwrap();
    let layer_ws = layer_ratchet.scan_workspace(&root).unwrap();
    assert_eq!(layer_single, layer_ws);

    let uerr_single =
        crate::client_contract::scan_untyped_user_error_per_file(&server_src).unwrap();
    let uerr_ws = crate::client_contract::scan_untyped_user_error_in_workspace(&root).unwrap();
    assert_eq!(uerr_single, uerr_ws);

    let raw_single = crate::client_harness::scan_raw_dispatch_calls_in_dir(&it_dir).unwrap();
    let raw_ws =
        crate::client_harness::scan_raw_dispatch_calls_in_dirs(&resolve_it_scan_roots(&root).unwrap())
            .unwrap();
    assert_eq!(raw_single.raw_none_calls, raw_ws.raw_none_calls);
    assert_eq!(
        raw_single.files_with_dispatch_rpc,
        raw_ws.files_with_dispatch_rpc
    );

    let compat_single =
        crate::client_compat_ratchet::scan_client_compat_in_dirs(&server_dir, &it_dir).unwrap();
    let compat_ws =
        crate::client_compat_ratchet::scan_client_compat_in_workspace(&root).unwrap();
    assert_eq!(compat_single.counters, compat_ws.counters);
    assert_eq!(
        compat_single.it_dispatch_rpc_files,
        compat_ws.it_dispatch_rpc_files
    );

    let fix_single = crate::test_fixture_ratchet::scan_it_fixture_counts(&it_dir).unwrap();
    let fix_ws = crate::test_fixture_ratchet::scan_it_fixture_counts_in_dirs(
        &resolve_it_scan_roots(&root).unwrap(),
    )
    .unwrap();
    assert_eq!(fix_single, fix_ws);

    let mission_single = crate::test_fixture_ratchet::scan_direct_mission_store_access_counts(
        &server_tests,
        &server_src,
    )
    .unwrap();
    let mission_ws =
        crate::test_fixture_ratchet::scan_direct_mission_store_access_counts_in_workspace(&root)
            .unwrap();
    assert_eq!(mission_single, mission_ws);
}
