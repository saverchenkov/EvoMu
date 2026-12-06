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
    // must scan BOTH trees so legacy tests are never shadowed during `#1680` extraction.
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

    // 4. Explicit directory helpers must fail loudly when given missing directories or empty slices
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

    // Verify split-crate layer priority:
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
    // passes `slash_domain_guard` cleanly without false positives, while `/gm` prefix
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

    // Multi-crate scan covers `eve-server` + `eve-server-bin` (1 prod file) + `eve-quasar-grpc` (3 prod files) + `eve-esi` (20 prod files) + `eve-server-social` (50 prod files) + `eve-server-economy` (33 prod files).
    let arch_single = crate::arch_debt_ratchet::scan_arch_debt_in_dir(&server_src).unwrap();
    let arch_ws = crate::arch_debt_ratchet::scan_arch_debt_in_workspace(&root).unwrap();
    assert_eq!(arch_ws.scanned_files, arch_single.scanned_files + 107);
    for (pat, single_rep) in &arch_single.patterns {
        let ws_rep = arch_ws
            .patterns
            .get(pat)
            .unwrap_or_else(|| panic!("missing workspace arch_debt pattern {pat}"));
        let ws_primary: BTreeMap<String, usize> = ws_rep
            .per_file
            .iter()
            .filter(|(k, _)| {
                !k.starts_with("crates/eve-server-bin/")
                    && !k.starts_with("crates/eve-quasar-grpc/")
                    && !k.starts_with("crates/eve-esi/")
                    && !k.starts_with("crates/eve-server-social/")
                    && !k.starts_with("crates/eve-server-economy/")
            })
            .map(|(k, &v)| (k.clone(), v))
            .collect();
        assert_eq!(ws_primary, single_rep.per_file, "arch_debt mismatch for {pat}");
    }
    assert_eq!(
        arch_ws
            .patterns
            .get("is_write_locked_by_current_thread")
            .and_then(|r| r.per_file.get("crates/eve-server-bin/src/main.rs"))
            .copied(),
        Some(2),
        "workspace arch_debt scan must cover moved crates/eve-server-bin/src/main.rs"
    );
    assert_eq!(
        arch_ws
            .patterns
            .get("process_global_mutable_state")
            .and_then(|r| r.per_file.get("crates/eve-quasar-grpc/src/quasar_grpc/mod.rs"))
            .copied(),
        Some(1),
        "workspace arch_debt scan must cover moved crates/eve-quasar-grpc/src/quasar_grpc/mod.rs"
    );
    assert_eq!(
        arch_ws
            .patterns
            .get("slash_command_prefix_parse")
            .and_then(|r| r.per_file.get("crates/eve-esi/src/esi/router.rs"))
            .copied(),
        Some(4),
        "workspace arch_debt scan must cover moved crates/eve-esi/src/esi/router.rs"
    );

    let is_moved_prod_key = |k: &str| {
        k.starts_with("crates/eve-server-bin/")
            || k.starts_with("crates/eve-quasar-grpc/")
            || k.starts_with("crates/eve-esi/")
            || k.starts_with("crates/eve-server-social/")
            || k.starts_with("crates/eve-server-economy/")
    };
    let filter_primary_nested =
        |map: &BTreeMap<String, BTreeMap<String, usize>>| -> BTreeMap<String, BTreeMap<String, usize>> {
            map.iter()
                .map(|(rule, files)| {
                    let kept: BTreeMap<String, usize> = files
                        .iter()
                        .filter(|(k, _)| !is_moved_prod_key(k))
                        .map(|(k, &v)| (k.clone(), v))
                        .collect();
                    (rule.clone(), kept)
                })
                .collect()
        };
    let filter_primary_lines =
        |map: &BTreeMap<(String, String), Vec<usize>>| -> BTreeMap<(String, String), Vec<usize>> {
            map.iter()
                .filter(|((_, k), _)| !is_moved_prod_key(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };

    let cls_single = crate::classification_ratchet::scan_server_src_dir(&server_src).unwrap();
    let cls_ws = crate::classification_ratchet::scan_workspace(&root).unwrap();
    assert_eq!(cls_ws.files_scanned, cls_single.files_scanned + 107);
    assert_eq!(
        cls_single.per_rule_files,
        filter_primary_nested(&cls_ws.per_rule_files)
    );
    assert_eq!(
        cls_ws
            .per_rule_files
            .get("group_or_category_literal_cmp")
            .and_then(|m| m.get("crates/eve-esi/src/esi/universe_routes.rs"))
            .copied(),
        Some(6),
        "workspace classification scan must cover moved crates/eve-esi/src/esi/universe_routes.rs"
    );
    assert_eq!(
        cls_single.lines_by_rule_file,
        filter_primary_lines(&cls_ws.lines_by_rule_file)
    );

    let walk_single = crate::full_table_walk_ratchet::scan_server_src_dir(&server_src).unwrap();
    let walk_ws = crate::full_table_walk_ratchet::scan_workspace(&root).unwrap();
    assert_eq!(walk_ws.files_scanned, walk_single.files_scanned + 107);
    assert_eq!(
        walk_single.per_rule_files,
        filter_primary_nested(&walk_ws.per_rule_files)
    );
    assert_eq!(
        walk_ws
            .per_rule_files
            .get("character_table_walks")
            .and_then(|m| m.get("crates/eve-esi/src/esi/fw_universe_routes.rs"))
            .copied(),
        Some(5),
        "workspace full_table_walk scan must cover moved crates/eve-esi/src/esi/fw_universe_routes.rs"
    );
    assert_eq!(
        walk_single.lines_by_rule_file,
        filter_primary_lines(&walk_ws.lines_by_rule_file)
    );

    let qty_single =
        crate::quantity_cast_ratchet::scan_services_dir_for_quantity_casts(&server_services)
            .unwrap();
    let qty_ws = crate::quantity_cast_ratchet::scan_workspace_for_quantity_casts(&root).unwrap();
    assert_eq!(qty_ws.scanned_files, qty_single.scanned_files + 81);
    assert_eq!(qty_single.direct_counts, qty_ws.direct_counts);
    let qty_ws_primary_clamped: BTreeMap<String, usize> = qty_ws
        .clamped_counts
        .iter()
        .filter(|(k, _)| {
            !k.starts_with("crates/eve-server-social/")
                && !k.starts_with("crates/eve-server-economy/")
        })
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    assert_eq!(qty_single.clamped_counts, qty_ws_primary_clamped);
    assert_eq!(
        qty_ws
            .clamped_counts
            .get("crates/eve-server-social/src/services/gm_soak_commands.rs")
            .copied(),
        Some(1)
    );
    assert_eq!(qty_ws.findings.len(), qty_single.findings.len() + 4);

    let life_single = crate::system_lifecycle_ratchet::SystemLifecycleRatchet::load_default()
        .unwrap()
        .verify_dir(&server_src)
        .unwrap();
    let life_ws = crate::system_lifecycle_ratchet::SystemLifecycleRatchet::load_default()
        .unwrap()
        .verify_workspace(&root)
        .unwrap();
    assert_eq!(life_ws.scanned_files, life_single.scanned_files + 107);
    assert_eq!(life_single.rules, life_ws.rules);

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
        slash_single
            .domain_non_gm_caller_counts
            .keys()
            .collect::<Vec<_>>(),
        slash_ws
            .domain_non_gm_caller_counts
            .keys()
            .collect::<Vec<_>>()
    );
    for (module, &single_count) in &slash_single.domain_non_gm_caller_counts {
        let ws_count = slash_ws.domain_non_gm_caller_counts[module];
        assert!(
            ws_count >= single_count,
            "workspace slash guard lost non-GM caller count for domain::{module}: {ws_count} < {single_count}"
        );
    }
    assert!(
        slash_ws.domain_non_gm_caller_counts["mail"]
            > slash_single.domain_non_gm_caller_counts["mail"],
        "workspace slash guard must include extracted eve-esi and eve-server-social domain::mail callers"
    );
    assert!(
        slash_ws.domain_non_gm_caller_counts["skills"]
            > slash_single.domain_non_gm_caller_counts["skills"],
        "workspace slash guard must include extracted eve-server-social domain::skills callers"
    );
    assert!(
        slash_ws.violations.is_empty(),
        "workspace slash guard must pass cleanly: {:?}",
        slash_ws.violations
    );
    assert_eq!(
        slash_single
            .violations
            .iter()
            .map(|v| v.file.as_str())
            .collect::<Vec<_>>(),
        vec![
            "crates/eve-server/src/domain/mail.rs",
            "crates/eve-server/src/domain/skills.rs",
        ]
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
    assert_eq!(layer_ws.layers, layer_single.layers);
    assert_eq!(
        layer_ws.production.files_scanned,
        layer_single.production.files_scanned + 107
    );
    assert_eq!(
        layer_ws.test.files_scanned,
        layer_single.test.files_scanned + 224
    );
    assert_eq!(
        layer_ws
            .production
            .file_layers
            .get("crates/eve-server-bin/src/main.rs")
            .map(String::as_str),
        Some("runtime")
    );
    assert_eq!(
        layer_ws
            .production
            .file_layers
            .get("crates/eve-quasar-grpc/src/quasar_grpc/mod.rs")
            .map(String::as_str),
        Some("runtime")
    );
    assert_eq!(
        layer_ws
            .production
            .file_layers
            .get("crates/eve-esi/src/esi/router.rs")
            .map(String::as_str),
        Some("esi")
    );
    assert_eq!(
        layer_ws
            .test
            .file_layers
            .get("crates/eve-server-bin/src/main_unit_tests.rs")
            .map(String::as_str),
        Some("runtime")
    );
    assert_eq!(
        layer_ws
            .test
            .file_layers
            .get("crates/eve-quasar-grpc/src/quasar_grpc/quasar_grpc_edges_tests.rs")
            .map(String::as_str),
        Some("runtime")
    );
    assert_eq!(
        layer_ws
            .test
            .file_layers
            .get("crates/eve-esi/src/esi/router_edges_tests.rs")
            .map(String::as_str),
        Some("esi")
    );
    let prod_ws_primary: BTreeMap<String, usize> = layer_ws
        .production
        .per_file_wrong_direction
        .iter()
        .filter(|(k, _)| {
            !k.starts_with("crates/eve-server-bin/")
                && !k.starts_with("crates/eve-quasar-grpc/")
                && !k.starts_with("crates/eve-esi/")
                && !k.starts_with("crates/eve-server-social/")
                && !k.starts_with("crates/eve-server-economy/")
        })
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    assert_eq!(prod_ws_primary, layer_single.production.per_file_wrong_direction);
    let test_ws_primary: BTreeMap<String, usize> = layer_ws
        .test
        .per_file_wrong_direction
        .iter()
        .filter(|(k, _)| {
            !k.starts_with("crates/eve-server-bin/")
                && !k.starts_with("crates/eve-quasar-grpc/")
                && !k.starts_with("crates/eve-esi/")
                && !k.starts_with("crates/eve-server-social/")
                && !k.starts_with("crates/eve-server-economy/")
        })
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    assert_eq!(test_ws_primary, layer_single.test.per_file_wrong_direction);

    let uerr_single =
        crate::client_contract::scan_untyped_user_error_per_file(&server_src).unwrap();
    let uerr_ws = crate::client_contract::scan_untyped_user_error_in_workspace(&root).unwrap();
    let uerr_ws_primary: BTreeMap<String, usize> = uerr_ws
        .iter()
        .filter(|(k, _)| {
            !k.starts_with("crates/eve-server-social/")
                && !k.starts_with("crates/eve-server-economy/")
        })
        .map(|(k, &v)| (k.clone(), v))
        .collect();
    assert_eq!(uerr_single, uerr_ws_primary);
    assert_eq!(
        uerr_ws
            .get("crates/eve-server-social/src/services/corp_medals_bulletins.rs")
            .copied(),
        Some(4)
    );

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

#[test]
fn slash_domain_guard_enforces_rules_on_split_slash_registry_crate() {
    let ws = TempDirGuard::new("split_slash_registry");
    write_rel(
        ws.path(),
        "Cargo.toml",
        r#"
[workspace]
resolver = "2"
members = [
    "crates/eve-server",
    "crates/eve-router",
    "crates/eve-server-economy",
]
"#,
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/domain/items.rs",
        "pub fn set_attr() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/domain/slash_only.rs",
        "pub fn run() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/services/gameplay.rs",
        "pub fn tick() { crate::domain::items::set_attr(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-router/src/slash_registry.rs",
        r#"
pub struct SlashRouter;
impl SlashRouter {
    pub fn parse(cmd: &str) -> Option<&str> {
        cmd.strip_prefix("/")
    }
    pub fn dispatch_gm() {
        eve_server::domain::items::set_attr();
        eve_server::domain::slash_only::run();
    }
}
"#,
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/lib.rs",
        "pub fn ok() {}\n",
    );

    // 1. Split-crate `crates/eve-router/src/slash_registry.rs` must be exempt from Rule 2
    //    (`slash_parsing_outside_registry`), yet excluded as a non-GM caller in Rule 1 so
    //    `domain::slash_only` still reports 0 callers.
    let rep_only_slash =
        crate::slash_domain_guard::scan_workspace_slash_domain_closure(ws.path())
            .expect("scan split slash_registry");
    assert_eq!(rep_only_slash.scanned_slash_files, 1);
    assert_eq!(
        rep_only_slash.domain_non_gm_caller_counts.get("items"),
        Some(&1)
    );
    assert_eq!(
        rep_only_slash.domain_non_gm_caller_counts.get("slash_only"),
        Some(&0)
    );
    assert!(
        !rep_only_slash
            .violations
            .iter()
            .any(|v| v.rule == "slash_parsing_outside_registry"),
        "crates/eve-router/src/slash_registry.rs must be exempt from Rule 2, got: {:?}",
        rep_only_slash.violations
    );
    assert!(
        rep_only_slash
            .violations
            .iter()
            .any(|v| v.rule == "domain_missing_non_gm_caller"
                && v.file == "crates/eve-server/src/domain/slash_only.rs"),
        "domain::slash_only called only from split slash_registry.rs must fail Rule 1, got: {:?}",
        rep_only_slash.violations
    );

    // 2. Adding a real non-GM gameplay caller clears Rule 1 cleanly.
    write_rel(
        ws.path(),
        "crates/eve-server/src/services/gameplay.rs",
        "pub fn tick() {\n    crate::domain::items::set_attr();\n    crate::domain::slash_only::run();\n}\n",
    );
    let clean = crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
        .expect("clean split slash_registry with non-GM caller must pass");
    assert_eq!(clean.scanned_slash_files, 1);

    // 3. Direct mutation inside split `slash_registry.rs` (including inside an `impl` method,
    //    testing full-file slice collection) must be caught by Rule 3.
    write_rel(
        ws.path(),
        "crates/eve-router/src/slash_registry.rs",
        r#"
pub struct SlashRouter;
impl SlashRouter {
    pub fn parse(cmd: &str) -> Option<&str> {
        cmd.strip_prefix("/")
    }
    pub fn exec(&self, snap: &mut Snap) {
        snap.items.insert(1, rec);
    }
}
"#,
    );
    let err_rule3 = crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
        .expect_err("split slash_registry.rs with .items.insert( must fail Rule 3");
    assert!(
        err_rule3.contains("direct_item_mutation")
            && err_rule3.contains("crates/eve-router/src/slash_registry.rs"),
        "expected Rule 3 direct_item_mutation on crates/eve-router/src/slash_registry.rs, got:\n{err_rule3}"
    );

    // 4. Non-router sibling crate naming a file `slash_registry.rs` is NOT exempt from Rule 2.
    write_rel(
        ws.path(),
        "crates/eve-router/src/slash_registry.rs",
        "pub fn parse(cmd: &str) -> Option<&str> { cmd.strip_prefix(\"/\") }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/slash_registry.rs",
        "pub fn hijack(cmd: &str) -> bool { cmd.starts_with(\"/gm\") }\n",
    );
    let err_non_router =
        crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
            .expect_err("non-router crate slash_registry.rs must not bypass Rule 2");
    assert!(
        err_non_router.contains("slash_parsing_outside_registry")
            && err_non_router.contains("crates/eve-server-economy/src/slash_registry.rs"),
        "expected Rule 2 violation for non-router slash_registry.rs, got:\n{err_non_router}"
    );

    // 5. Legacy HTTP route paths (`sso.rs`, `bug_reporting.rs`, `esi/*.rs`) are exempt in
    //    `eve-server` (and `sso.rs`/`bug_reporting.rs` in runtime crates, plus dedicated HTTP
    //    crates `eve-sso`/`eve-bug-reporting`/`eve-esi`), but NOT in non-HTTP sibling crates.
    let _ = std::fs::remove_file(ws.path().join("crates/eve-server-economy/src/slash_registry.rs"));
    write_rel(
        ws.path(),
        "crates/eve-server/src/sso.rs",
        "pub fn ok(p: &str) -> bool { p.starts_with(\"/oauth\") }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/bug_reporting.rs",
        "pub fn ok(p: &str) -> bool { p.starts_with(\"/bugs\") }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/esi/routes.rs",
        "pub fn ok(p: &str) -> bool { p.starts_with(\"/v1\") }\n",
    );
    crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
        .expect("legacy HTTP paths inside eve-server must remain exempt");

    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/sso.rs",
        "pub fn bad(p: &str) -> bool { p.starts_with(\"/gm\") }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/bug_reporting.rs",
        "pub fn bad(p: &str) -> bool { p.strip_prefix(\"/gm\").is_some() }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/esi/cmd.rs",
        "pub fn bad(p: &str) -> bool { p.starts_with(\"/gm\") }\n",
    );
    let err_http_leak =
        crate::slash_domain_guard::verify_workspace_slash_domain_closure(ws.path())
            .expect_err("non-HTTP sibling crate must not inherit legacy HTTP route exemptions");
    assert!(
        err_http_leak.contains("crates/eve-server-economy/src/sso.rs")
            && err_http_leak.contains("crates/eve-server-economy/src/bug_reporting.rs")
            && err_http_leak.contains("crates/eve-server-economy/src/esi/cmd.rs"),
        "expected Rule 2 violations for all three non-HTTP sibling paths, got:\n{err_http_leak}"
    );
}

#[test]
fn arch_debt_ratchet_supports_split_binding_path_include_and_scopes_exemptions() {
    let ws = TempDirGuard::new("arch_debt_multicrate_scoping");
    write_rel(
        ws.path(),
        "Cargo.toml",
        r#"
[workspace]
resolver = "2"
members = [
    "crates/eve-server",
    "crates/eve-router",
    "crates/eve-esi",
    "crates/eve-server-economy",
    "crates/eve-system-actor",
]
"#,
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/router/binding.rs",
        "pub fn clean() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-router/src/binding.rs",
        "pub fn allocate_transition_grace_warp_binding() {}\n",
    );
    write_rel(ws.path(), "crates/eve-esi/src/lib.rs", "pub fn ok() {}\n");
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/lib.rs",
        "pub fn ok() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-system-actor/src/lifecycle.rs",
        "pub fn ok() {}\n",
    );

    // 1. Repo-relative `path_include` on `router_binding_grace_helpers` matches split `binding.rs`,
    //    and legacy `"router/binding.rs"` matches designated router crates without touching `eve-esi`.
    let mk_rule = |path_inc: Option<&str>, path_exc: Option<&str>, files: &[(&str, usize)]| {
        crate::arch_debt_ratchet::ArchDebtRule {
            zero_required: false,
            owning_issue: Some(1190),
            strip_literals: None,
            path_include: path_inc.map(str::to_string),
            path_exclude_substring: path_exc.map(str::to_string),
            regex: None,
            description: None,
            files: files.iter().map(|(k, v)| ((*k).to_string(), *v)).collect(),
        }
    };

    let split_inc_ratchet = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: BTreeMap::from([(
            "router_binding_grace_helpers".to_string(),
            mk_rule(Some("crates/eve-router/src/binding.rs"), None, &[]),
        )]),
    };
    let err_grace = split_inc_ratchet
        .verify_workspace(ws.path())
        .expect_err("repo-relative path_include must count grace helper in crates/eve-router/src/binding.rs");
    assert!(
        err_grace.contains("crates/eve-router/src/binding.rs: observed 1 > max 0"),
        "expected violation on crates/eve-router/src/binding.rs, got:\n{err_grace}"
    );

    let split_inc_baselined = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: BTreeMap::from([(
            "router_binding_grace_helpers".to_string(),
            mk_rule(
                Some("crates/eve-router/src/binding.rs"),
                None,
                &[("crates/eve-router/src/binding.rs", 1)],
            ),
        )]),
    };
    let rep_grace = split_inc_baselined
        .verify_workspace(ws.path())
        .expect("baselined split binding.rs must pass");
    assert_eq!(
        rep_grace.patterns["router_binding_grace_helpers"]
            .per_file
            .get("crates/eve-router/src/binding.rs"),
        Some(&1)
    );

    // Narrowing `path_include` to `crates/eve-server/src/router/binding.rs` strictly checks `repo_rel`.
    let server_only_inc = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: BTreeMap::from([(
            "router_binding_grace_helpers".to_string(),
            mk_rule(Some("crates/eve-server/src/router/binding.rs"), None, &[]),
        )]),
    };
    let rep_server_only = server_only_inc
        .verify_workspace(ws.path())
        .expect("server-scoped path_include excludes split eve-router/src/binding.rs");
    assert_eq!(
        rep_server_only.patterns["router_binding_grace_helpers"].occurrences,
        0
    );

    // Default workspace scan (`path_include: "router/binding.rs"`) still catches split `eve-router/src/binding.rs`
    // while ignoring an unrelated `eve-esi/src/binding.rs`.
    write_rel(
        ws.path(),
        "crates/eve-esi/src/binding.rs",
        "pub fn allocate_transition_grace_ignored_binding() {}\n",
    );
    let default_ws_rep = crate::arch_debt_ratchet::scan_arch_debt_in_workspace(ws.path())
        .expect("default workspace scan");
    assert_eq!(
        default_ws_rep.patterns["router_binding_grace_helpers"]
            .per_file
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["crates/eve-router/src/binding.rs".to_string()]
    );

    // Clean binding.rs before testing zero_required exemption scoping.
    write_rel(
        ws.path(),
        "crates/eve-router/src/binding.rs",
        "pub fn clean() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-esi/src/binding.rs",
        "pub fn clean() {}\n",
    );

    // 2. Legitimate exemptions in `eve-server` and `eve-router` stay exempted under default
    //    unprefixed exclusions, while sibling crates (`eve-esi`, `eve-server-economy`) must NEVER
    //    inherit them.
    write_rel(
        ws.path(),
        "crates/eve-server/src/router/delta_projection.rs",
        "pub fn p(ctx: &Ctx) { ctx.notify_item_mutation(1); ctx.notify_account_change(1); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/router/session.rs",
        "pub fn require_undocked_server() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-router/src/delta_projection.rs",
        "pub fn p(ctx: &Ctx) { ctx.notify_item_mutation(1); ctx.notify_account_change(1); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-router/src/session.rs",
        "pub fn require_undocked_router() {}\n",
    );
    crate::arch_debt_ratchet::ArchDebtRatchet::load_default()
        .unwrap()
        .verify_workspace(ws.path())
        .expect("legitimate eve-server and eve-router exemptions must pass live ratchet");

    // Verify `system_actor` exclusion on `ballpark_locks_outside_system_actor` and
    // `actor_state_locks_outside_system_actor` exempts `eve-server/src/system_actor/*` and
    // `eve-system-actor/*`, but NOT `eve-esi/src/system_actor_helper.rs`.
    write_rel(
        ws.path(),
        "crates/eve-server/src/system_actor/cycles.rs",
        "pub fn tick(s: &Sys) { let _ = s.ballpark.write(); let _ = s.actor_state.read(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-system-actor/src/lifecycle.rs",
        "pub fn tick(s: &Sys) { let _ = s.ballpark.write(); let _ = s.actor_state.read(); }\n",
    );
    let system_actor_lock_rules = |exc: Option<&str>| {
        BTreeMap::from([
            (
                "ballpark_locks_outside_system_actor".to_string(),
                crate::arch_debt_ratchet::ArchDebtRule {
                    zero_required: true,
                    owning_issue: Some(1342),
                    strip_literals: None,
                    path_include: None,
                    path_exclude_substring: exc.map(str::to_string),
                    regex: None,
                    description: None,
                    files: BTreeMap::new(),
                },
            ),
            (
                "actor_state_locks_outside_system_actor".to_string(),
                crate::arch_debt_ratchet::ArchDebtRule {
                    zero_required: true,
                    owning_issue: Some(1342),
                    strip_literals: None,
                    path_include: None,
                    path_exclude_substring: exc.map(str::to_string),
                    regex: Some(
                        r"\bactor_state\s*\.\s*(?:read|write|try_read|try_write|lock)\s*\("
                            .to_string(),
                    ),
                    description: None,
                    files: BTreeMap::new(),
                },
            ),
        ])
    };
    let clean_actor_locks = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: system_actor_lock_rules(Some("system_actor")),
    };
    clean_actor_locks
        .verify_workspace(ws.path())
        .expect("designated eve-server/system_actor and eve-system-actor pass system_actor exemption");

    // Inject violations in sibling crates using the exact legacy exempt filenames/substrings.
    write_rel(
        ws.path(),
        "crates/eve-esi/src/router/delta_emit.rs",
        "pub fn bad(ctx: &Ctx) { ctx.notify_item_mutation(1); ctx.notify_account_change(1); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-esi/src/router/session.rs",
        "fn require_undocked_esi() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/router/session.rs",
        "fn require_undocked_econ() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-esi/src/system_actor_helper.rs",
        "pub fn bad(s: &Sys) { let _ = s.ballpark.write(); let _ = s.actor_state.read(); }\n",
    );

    let err_actor_locks = clean_actor_locks
        .verify_workspace(ws.path())
        .expect_err("eve-esi/src/system_actor_helper.rs must not inherit system_actor exemption");
    assert!(
        err_actor_locks.contains("crates/eve-esi/src/system_actor_helper.rs: observed 1 > max 0"),
        "expected eve-esi system_actor_helper violation, got:\n{err_actor_locks}"
    );

    let live_ratchet = crate::arch_debt_ratchet::ArchDebtRatchet::load_default().unwrap();
    let err_live = live_ratchet
        .verify_workspace(ws.path())
        .expect_err("sibling crates must not inherit legacy path exemptions");
    assert!(
        err_live.contains("crates/eve-esi/src/router/delta_emit.rs")
            || err_live.contains("crates/eve-esi/src/router/session.rs")
            || err_live.contains("crates/eve-esi/src/system_actor_helper.rs"),
        "expected sibling crate violation in error, got:\n{err_live}"
    );

    let ws_rep = crate::arch_debt_ratchet::scan_arch_debt_in_workspace(ws.path()).unwrap();
    assert_eq!(
        ws_rep.patterns["handwritten_item_change_emitters"].per_file,
        BTreeMap::from([("crates/eve-esi/src/router/delta_emit.rs".to_string(), 1)])
    );
    assert_eq!(
        ws_rep.patterns["handwritten_account_change_emitters"].per_file,
        BTreeMap::from([("crates/eve-esi/src/router/delta_emit.rs".to_string(), 1)])
    );
    assert_eq!(
        ws_rep.patterns["duplicate_require_undocked_helpers"].per_file,
        BTreeMap::from([
            ("crates/eve-esi/src/router/session.rs".to_string(), 1),
            (
                "crates/eve-server-economy/src/router/session.rs".to_string(),
                1
            ),
        ])
    );
    assert_eq!(
        ws_rep.patterns["ballpark_locks_outside_system_actor"].per_file,
        BTreeMap::from([("crates/eve-esi/src/system_actor_helper.rs".to_string(), 1)])
    );
    assert_eq!(
        ws_rep.patterns["actor_state_locks_outside_system_actor"].per_file,
        BTreeMap::from([("crates/eve-esi/src/system_actor_helper.rs".to_string(), 1)])
    );

    // 3. Explicit `crates/...`-prefixed `path_exclude_substring` narrows exemptions strictly to
    //    matching `repo_rel`, without fallback overrides inside `count_pattern_in_source`.
    let narrowed_emitters_ratchet = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: BTreeMap::from([(
            "handwritten_item_change_emitters".to_string(),
            crate::arch_debt_ratchet::ArchDebtRule {
                zero_required: true,
                owning_issue: Some(931),
                strip_literals: None,
                path_include: None,
                path_exclude_substring: Some("crates/eve-server/src/router/delta_".into()),
                regex: None,
                description: None,
                files: BTreeMap::new(),
            },
        )]),
    };
    let err_narrowed_emitters = narrowed_emitters_ratchet
        .verify_workspace(ws.path())
        .expect_err("narrowed crates/eve-server/src/... exemption must reject sibling and router crates");
    assert_eq!(
        err_narrowed_emitters,
        "Architecture debt 'handwritten_item_change_emitters' per-file ratchet regressed: [crates/eve-esi/src/router/delta_emit.rs: observed 1 > max 0, crates/eve-router/src/delta_projection.rs: observed 1 > max 0]"
    );

    let narrowed_undocked_ratchet = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: BTreeMap::from([(
            "duplicate_require_undocked_helpers".to_string(),
            crate::arch_debt_ratchet::ArchDebtRule {
                zero_required: true,
                owning_issue: Some(1194),
                strip_literals: None,
                path_include: None,
                path_exclude_substring: Some("crates/eve-server/src/router/session.rs".into()),
                regex: None,
                description: None,
                files: BTreeMap::new(),
            },
        )]),
    };
    let err_narrowed_undocked = narrowed_undocked_ratchet
        .verify_workspace(ws.path())
        .expect_err("narrowed crates/eve-server/src/router/session.rs exemption must reject non-eve-server crates");
    assert_eq!(
        err_narrowed_undocked,
        "Architecture debt 'duplicate_require_undocked_helpers' per-file ratchet regressed: [crates/eve-esi/src/router/session.rs: observed 1 > max 0, crates/eve-router/src/session.rs: observed 1 > max 0, crates/eve-server-economy/src/router/session.rs: observed 1 > max 0]"
    );

    let narrowed_locks_ratchet = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: BTreeMap::from([(
            "ballpark_locks_outside_system_actor".to_string(),
            crate::arch_debt_ratchet::ArchDebtRule {
                zero_required: true,
                owning_issue: Some(1342),
                strip_literals: None,
                path_include: None,
                path_exclude_substring: Some("crates/eve-server/src/system_actor".into()),
                regex: None,
                description: None,
                files: BTreeMap::new(),
            },
        )]),
    };
    let err_narrowed_locks = narrowed_locks_ratchet
        .verify_workspace(ws.path())
        .expect_err("narrowed crates/eve-server/src/system_actor exemption must flag non-eve-server system_actor crates");
    assert_eq!(
        err_narrowed_locks,
        "Architecture debt 'ballpark_locks_outside_system_actor' per-file ratchet regressed: [crates/eve-esi/src/system_actor_helper.rs: observed 1 > max 0, crates/eve-system-actor/src/lifecycle.rs: observed 1 > max 0]"
    );
}

#[test]
fn notify_ratchet_scopes_plumbing_exemptions_to_server_and_router_crates() {
    let ws = TempDirGuard::new("notify_plumbing_scoping");
    write_rel(
        ws.path(),
        "Cargo.toml",
        r#"
[workspace]
resolver = "2"
members = [
    "crates/eve-server",
    "crates/eve-router",
    "crates/eve-server-runtime",
    "crates/eve-esi",
    "crates/eve-server-economy",
]
"#,
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/router/session.rs",
        "pub fn ok(s: &Session) { s.push_notification(\"OnOk\", vec![]); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-router/src/session.rs",
        "pub fn ok(s: &Session) { s.push_notification(\"OnOk\", vec![]); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-runtime/src/macho_listener.rs",
        "pub fn ok(s: &Session) { s.push_notification(\"OnOk\", vec![]); }\n",
    );
    write_rel(ws.path(), "crates/eve-esi/src/lib.rs", "pub fn ok() {}\n");
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/lib.rs",
        "pub fn ok() {}\n",
    );

    let ratchet = crate::notify_ratchet::RawNotifyRatchet::load_default().unwrap();
    let clean_report = ratchet
        .verify_workspace(ws.path())
        .expect("plumbing files inside eve-server and designated router/runtime crates pass");
    assert_eq!(clean_report.raw_notify_calls, 0);

    // Sibling crates must NOT inherit transport plumbing exemptions.
    write_rel(
        ws.path(),
        "crates/eve-esi/src/router/session.rs",
        "pub fn leak(s: &Session) { s.push_notification(\"OnLeak\", vec![]); }\n",
    );
    let err_esi = ratchet
        .verify_workspace(ws.path())
        .expect_err("push_notification inside crates/eve-esi/src/router/session.rs must fail");
    assert!(
        err_esi.contains("found 1 calls across 1 files"),
        "expected 1 raw notify call in eve-esi/src/router/session.rs, got:\n{err_esi}"
    );
    let rep_esi = crate::notify_ratchet::scan_raw_notify_calls_in_workspace(ws.path()).unwrap();
    assert_eq!(
        rep_esi.per_file_raw_notify,
        BTreeMap::from([("crates/eve-esi/src/router/session.rs".to_string(), 1)])
    );

    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/macho_listener.rs",
        "pub fn leak2(s: &Session) { s.push_notification(\"OnLeak2\", vec![]); }\n",
    );
    let err_both = ratchet
        .verify_workspace(ws.path())
        .expect_err("push_notification inside crates/eve-server-economy/src/macho_listener.rs must fail");
    assert!(
        err_both.contains("found 2 calls across 2 files"),
        "expected 2 raw notify calls across 2 sibling crates, got:\n{err_both}"
    );
    let rep_both = crate::notify_ratchet::scan_raw_notify_calls_in_workspace(ws.path()).unwrap();
    assert_eq!(
        rep_both.per_file_raw_notify,
        BTreeMap::from([
            ("crates/eve-esi/src/router/session.rs".to_string(), 1),
            (
                "crates/eve-server-economy/src/macho_listener.rs".to_string(),
                1
            ),
        ])
    );
}

fn assert_all_canonical_src_keys<'a>(label: &str, keys: impl IntoIterator<Item = &'a str>) {
    for key in keys {
        assert!(
            key.starts_with("crates/") && key.contains("/src/"),
            "{label}: expected canonical repo-relative crates/<pkg>/src/<rel> key, got {key:?}"
        );
    }
}

#[test]
fn live_ratchet_baselines_and_scanners_use_canonical_repo_relative_src_keys() {
    let root = default_workspace_root();

    // 1. Live JSON baselines must contain ONLY canonical repo-relative `crates/<pkg>/src/...` keys.
    let arch = crate::arch_debt_ratchet::ArchDebtRatchet::load_default().unwrap();
    let arch_key_count: usize = arch.patterns.values().map(|r| r.files.len()).sum();
    assert!(arch_key_count > 100, "expected populated arch_debt baseline");
    for (rule, spec) in &arch.patterns {
        assert_all_canonical_src_keys(
            &format!("arch_debt_ratchet.json[{rule}]"),
            spec.files.keys().map(String::as_str),
        );
    }

    let cls = crate::classification_ratchet::ClassificationRatchet::load_default().unwrap();
    let cls_key_count: usize = cls.rules.values().map(|r| r.files.len()).sum();
    assert!(cls_key_count > 100, "expected populated classification baseline");
    for (rule, spec) in &cls.rules {
        assert_all_canonical_src_keys(
            &format!("classification_ratchet.json[{rule}]"),
            spec.files.keys().map(String::as_str),
        );
    }

    let walk = crate::full_table_walk_ratchet::FullTableWalkRatchet::load_default().unwrap();
    let walk_key_count: usize = walk.rules.values().map(|r| r.files.len()).sum();
    assert!(walk_key_count > 100, "expected populated full_table_walk baseline");
    for (rule, spec) in &walk.rules {
        assert_all_canonical_src_keys(
            &format!("full_table_walk_ratchet.json[{rule}]"),
            spec.files.keys().map(String::as_str),
        );
    }

    let qty = crate::quantity_cast_ratchet::QuantityCastRatchet::load_default().unwrap();
    let qty_key_count: usize = qty.rules.values().map(|r| r.files.len()).sum();
    assert!(qty_key_count > 0, "expected populated quantity_cast baseline");
    for (rule, spec) in &qty.rules {
        for key in spec.files.keys() {
            assert!(
                key.starts_with("crates/") && key.contains("/src/services/"),
                "quantity_cast_ratchet.json[{rule}]: expected crates/<pkg>/src/services/<rel>, got {key:?}"
            );
        }
    }

    let life = crate::system_lifecycle_ratchet::SystemLifecycleRatchet::load_default().unwrap();
    for (rule, spec) in &life.rules {
        assert_all_canonical_src_keys(
            &format!("system_lifecycle_ratchet.json[{rule}]"),
            spec.files.keys().map(String::as_str),
        );
    }

    let uerr = crate::client_contract::UntypedUserErrorRatchet::load_default().unwrap();
    assert!(!uerr.files.is_empty(), "expected populated untyped_user_error baseline");
    assert_all_canonical_src_keys(
        "untyped_user_error_ratchet.json",
        uerr.files.keys().map(String::as_str),
    );

    // 2. Live workspace scanners must emit canonical `crates/eve-server/src/...` keys everywhere.
    let arch_rep = arch.verify_workspace(&root).expect("live arch_debt passes");
    for (rule, pat) in &arch_rep.patterns {
        assert_all_canonical_src_keys(
            &format!("arch_debt scan[{rule}]"),
            pat.per_file.keys().map(String::as_str),
        );
    }

    let cls_rep = cls.verify_workspace(&root).expect("live classification passes");
    for (rule, files) in &cls_rep.per_rule_files {
        assert_all_canonical_src_keys(
            &format!("classification scan[{rule}]"),
            files.keys().map(String::as_str),
        );
    }

    let walk_rep = walk.verify_workspace(&root).expect("live full_table_walk passes");
    for (rule, files) in &walk_rep.per_rule_files {
        assert_all_canonical_src_keys(
            &format!("full_table_walk scan[{rule}]"),
            files.keys().map(String::as_str),
        );
    }

    let qty_rep = qty.verify_workspace(&root).expect("live quantity_cast passes");
    for (rule, rep) in &qty_rep.rules {
        assert_all_canonical_src_keys(
            &format!("quantity_cast scan[{rule}]"),
            rep.observed.keys().map(String::as_str),
        );
    }

    let life_rep = life.verify_workspace(&root).expect("live system_lifecycle passes");
    for (rule, rep) in &life_rep.rules {
        assert_all_canonical_src_keys(
            &format!("system_lifecycle scan[{rule}]"),
            rep.observed.keys().map(String::as_str),
        );
    }

    let uerr_obs = crate::client_contract::scan_untyped_user_error_in_workspace(&root)
        .expect("live untyped_user_error scan");
    assert!(!uerr_obs.is_empty());
    assert_all_canonical_src_keys(
        "untyped_user_error scan",
        uerr_obs.keys().map(String::as_str),
    );
    uerr.assert_ratchet(&uerr_obs)
        .expect("live untyped_user_error passes");

    let layer_rep = crate::layer_ratchet::LayerRatchet::load_default()
        .unwrap()
        .scan_workspace(&root)
        .expect("live layer_ratchet scan");
    assert!(layer_rep.production.files_scanned > 0);
    assert_all_canonical_src_keys(
        "layer_ratchet production file_layers",
        layer_rep.production.file_layers.keys().map(String::as_str),
    );
    assert_all_canonical_src_keys(
        "layer_ratchet test file_layers",
        layer_rep.test.file_layers.keys().map(String::as_str),
    );
}

#[test]
fn step5b_canonical_repo_relative_keys_emitted_and_enforced_for_eve_server_and_sibling_crates() {
    let ws = TempDirGuard::new("step5b_canonical_keys");
    write_rel(
        ws.path(),
        "Cargo.toml",
        r#"
[workspace]
resolver = "2"
members = [
    "crates/eve-server",
    "crates/eve-quasar-grpc",
    "crates/eve-esi",
    "crates/eve-server-bin",
]
"#,
    );

    let shared_violation_body = r#"
pub fn mixed(group_id: u32, qty: i64, snap: &WorldStateSnapshot, sys: &mut SysMgr, s: &Session) -> Result<i32, BridgeRpcError> {
    let _now = std::time::SystemTime::now();
    let _is_ship = group_id == 53;
    let _items = snap.items.values().count();
    let _sys = sys.get_or_spawn(30_000_142);
    s.push_notification("OnRaw", vec![]);
    let _ = ensure_sde_initialized(snap);
    let _clamped = qty.max(1) as i32;
    Err(BridgeRpcError::user_error("Synthetic"))
}
"#;

    // Put the exact same relative file path `services/shared.rs` in BOTH `eve-server` AND three
    // split server crates (`eve-quasar-grpc`, `eve-esi`, `eve-server-bin`) to prove keys never
    // collide and always carry their canonical `crates/<pkg>/src/...` prefix.
    for crate_name in ["eve-server", "eve-quasar-grpc", "eve-esi", "eve-server-bin"] {
        write_rel(
            ws.path(),
            &format!("crates/{crate_name}/src/services/shared.rs"),
            shared_violation_body,
        );
    }
    write_rel(
        ws.path(),
        "crates/eve-server/src/domain/orphan.rs",
        "pub fn alone() {}\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-esi/src/domain/orphan_esi.rs",
        "pub fn alone() {}\n",
    );

    let expected_keys: BTreeMap<String, usize> = [
        "crates/eve-esi/src/services/shared.rs",
        "crates/eve-quasar-grpc/src/services/shared.rs",
        "crates/eve-server-bin/src/services/shared.rs",
        "crates/eve-server/src/services/shared.rs",
    ]
    .into_iter()
    .map(|k| (k.to_string(), 1usize))
    .collect();

    // 1. arch_debt_ratchet: emits canonical keys for all 4 crates and enforces per-crate ceilings.
    let arch_rep = crate::arch_debt_ratchet::scan_arch_debt_in_workspace(ws.path()).unwrap();
    assert_eq!(
        arch_rep.patterns["system_time_now_in_gameplay"].per_file,
        expected_keys
    );
    let arch_exact = crate::arch_debt_ratchet::ArchDebtRatchet {
        version: 2,
        description: None,
        patterns: BTreeMap::from([(
            "system_time_now_in_gameplay".to_string(),
            crate::arch_debt_ratchet::ArchDebtRule {
                zero_required: false,
                owning_issue: Some(1196),
                strip_literals: None,
                path_include: None,
                path_exclude_substring: None,
                regex: None,
                description: None,
                files: expected_keys.clone(),
            },
        )]),
    };
    arch_exact
        .verify_workspace(ws.path())
        .expect("canonical 4-crate arch_debt baseline passes");
    let mut arch_missing_grpc = arch_exact;
    arch_missing_grpc
        .patterns
        .get_mut("system_time_now_in_gameplay")
        .unwrap()
        .files
        .remove("crates/eve-quasar-grpc/src/services/shared.rs");
    let arch_err = arch_missing_grpc
        .verify_workspace(ws.path())
        .expect_err("eve-server baseline must never cover eve-quasar-grpc");
    assert!(
        arch_err.contains("crates/eve-quasar-grpc/src/services/shared.rs: observed 1 > max 0"),
        "got:\n{arch_err}"
    );

    // 2. classification_ratchet: emits canonical keys for all 4 crates and enforces exact ceilings.
    let cls_rep = crate::classification_ratchet::scan_workspace(ws.path()).unwrap();
    assert_eq!(
        cls_rep.per_rule_files[crate::classification_ratchet::RULE_GROUP_OR_CATEGORY_LITERAL_CMP],
        expected_keys
    );
    let mut cls_rules = BTreeMap::new();
    for key in crate::classification_ratchet::CLASSIFICATION_RATCHET_RULE_KEYS {
        cls_rules.insert(
            key.to_string(),
            crate::classification_ratchet::ClassificationRuleSpec {
                zero_required: false,
                owning_issue: 1544,
                description: key.to_string(),
                files: if key == crate::classification_ratchet::RULE_GROUP_OR_CATEGORY_LITERAL_CMP {
                    expected_keys.clone()
                } else {
                    BTreeMap::new()
                },
            },
        );
    }
    let mut cls_ratchet = crate::classification_ratchet::ClassificationRatchet {
        version: 2,
        description: "step5b".to_string(),
        rules: cls_rules,
    };
    cls_ratchet
        .verify_workspace(ws.path())
        .expect("canonical 4-crate classification baseline passes");
    cls_ratchet
        .rules
        .get_mut(crate::classification_ratchet::RULE_GROUP_OR_CATEGORY_LITERAL_CMP)
        .unwrap()
        .files
        .remove("crates/eve-server-bin/src/services/shared.rs");
    let cls_err = cls_ratchet
        .verify_workspace(ws.path())
        .expect_err("missing eve-server-bin classification key must fail");
    assert!(
        cls_err.contains("crates/eve-server-bin/src/services/shared.rs: observed 1 > max 0"),
        "got:\n{cls_err}"
    );

    // 3. full_table_walk_ratchet: emits canonical keys for all 4 crates and enforces exact ceilings.
    let walk_rep = crate::full_table_walk_ratchet::scan_workspace(ws.path()).unwrap();
    assert_eq!(
        walk_rep.per_rule_files[crate::full_table_walk_ratchet::RULE_ITEM_TABLE_WALKS],
        expected_keys
    );
    let mut walk_ratchet = crate::full_table_walk_ratchet::FullTableWalkRatchet {
        version: 1,
        owning_issue: 1543,
        description: "step5b".to_string(),
        rules: BTreeMap::from([
            (
                crate::full_table_walk_ratchet::RULE_ITEM_TABLE_WALKS.to_string(),
                crate::full_table_walk_ratchet::FullTableWalkRuleSpec {
                    zero_required: false,
                    owning_issue: 1543,
                    description: "items".to_string(),
                    total: Some(4),
                    files: expected_keys.clone(),
                },
            ),
            (
                crate::full_table_walk_ratchet::RULE_CHARACTER_TABLE_WALKS.to_string(),
                crate::full_table_walk_ratchet::FullTableWalkRuleSpec {
                    zero_required: false,
                    owning_issue: 1543,
                    description: "chars".to_string(),
                    total: Some(0),
                    files: BTreeMap::new(),
                },
            ),
        ]),
    };
    walk_ratchet
        .verify_workspace(ws.path())
        .expect("canonical 4-crate full_table_walk baseline passes");
    let item_rule = walk_ratchet
        .rules
        .get_mut(crate::full_table_walk_ratchet::RULE_ITEM_TABLE_WALKS)
        .unwrap();
    item_rule.files.remove("crates/eve-esi/src/services/shared.rs");
    item_rule.total = Some(3);
    let walk_err = walk_ratchet
        .verify_workspace(ws.path())
        .expect_err("missing eve-esi full_table_walk key must fail");
    assert!(
        walk_err.contains("crates/eve-esi/src/services/shared.rs: observed 1 > max 0"),
        "got:\n{walk_err}"
    );

    // 4. quantity_cast_ratchet: emits canonical `crates/<pkg>/src/services/<rel>` keys for all 4 crates.
    let qty_rep = crate::quantity_cast_ratchet::scan_workspace_for_quantity_casts(ws.path()).unwrap();
    assert_eq!(qty_rep.clamped_counts, expected_keys);
    let mut qty_ratchet = crate::quantity_cast_ratchet::QuantityCastRatchet {
        version: 2,
        description: "step5b".to_string(),
        rules: BTreeMap::from([
            (
                crate::quantity_cast_ratchet::RULE_DIRECT_QUANTITY_CASTS.to_string(),
                crate::quantity_cast_ratchet::QuantityCastRuleRatchet {
                    zero_required: true,
                    owning_issue: 1186,
                    description: "direct".to_string(),
                    files: BTreeMap::new(),
                },
            ),
            (
                crate::quantity_cast_ratchet::RULE_CLAMPED_QUANTITY_CASTS.to_string(),
                crate::quantity_cast_ratchet::QuantityCastRuleRatchet {
                    zero_required: false,
                    owning_issue: 1186,
                    description: "clamped".to_string(),
                    files: expected_keys.clone(),
                },
            ),
        ]),
    };
    qty_ratchet
        .verify_workspace(ws.path())
        .expect("canonical 4-crate quantity_cast baseline passes");
    qty_ratchet
        .rules
        .get_mut(crate::quantity_cast_ratchet::RULE_CLAMPED_QUANTITY_CASTS)
        .unwrap()
        .files
        .remove("crates/eve-server/src/services/shared.rs");
    let qty_err = qty_ratchet
        .verify_workspace(ws.path())
        .expect_err("missing eve-server quantity_cast key must fail");
    assert!(
        qty_err.contains("crates/eve-server/src/services/shared.rs: observed 1 > max 0"),
        "got:\n{qty_err}"
    );

    // 5. system_lifecycle_ratchet: emits canonical keys for all 4 crates on both rules.
    let mut life_ratchet = crate::system_lifecycle_ratchet::SystemLifecycleRatchet {
        version: 2,
        description: "step5b".to_string(),
        rules: BTreeMap::from([
            (
                crate::system_lifecycle_ratchet::RULE_GET_OR_SPAWN.to_string(),
                crate::system_lifecycle_ratchet::LifecycleRuleRatchet {
                    zero_required: false,
                    owning_issue: 1542,
                    path_include: None,
                    regex: "\\bget_or_spawn\\(".to_string(),
                    description: "spawn".to_string(),
                    files: expected_keys.clone(),
                },
            ),
            (
                crate::system_lifecycle_ratchet::RULE_SEED_IF_MISSING.to_string(),
                crate::system_lifecycle_ratchet::LifecycleRuleRatchet {
                    zero_required: false,
                    owning_issue: 1542,
                    path_include: Some("services/".to_string()),
                    regex: "ensure_sde_initialized".to_string(),
                    description: "seed".to_string(),
                    files: expected_keys.clone(),
                },
            ),
        ]),
    };
    let life_rep = life_ratchet
        .verify_workspace(ws.path())
        .expect("canonical 4-crate system_lifecycle baseline passes");
    assert_eq!(
        life_rep.rules[crate::system_lifecycle_ratchet::RULE_GET_OR_SPAWN].observed,
        expected_keys
    );
    assert_eq!(
        life_rep.rules[crate::system_lifecycle_ratchet::RULE_SEED_IF_MISSING].observed,
        expected_keys
    );
    life_ratchet
        .rules
        .get_mut(crate::system_lifecycle_ratchet::RULE_SEED_IF_MISSING)
        .unwrap()
        .files
        .remove("crates/eve-quasar-grpc/src/services/shared.rs");
    let life_err = life_ratchet
        .verify_workspace(ws.path())
        .expect_err("missing eve-quasar-grpc system_lifecycle key must fail");
    assert!(
        life_err.contains("crates/eve-quasar-grpc/src/services/shared.rs: observed 1 > max 0"),
        "got:\n{life_err}"
    );

    // 6. untyped_user_error_ratchet: emits canonical keys for all 4 crates and enforces ceilings.
    let uerr_obs = crate::client_contract::scan_untyped_user_error_in_workspace(ws.path()).unwrap();
    assert_eq!(uerr_obs, expected_keys);
    let mut uerr_ratchet = crate::client_contract::UntypedUserErrorRatchet {
        version: 2,
        owning_issue: Some(929),
        description: Some("step5b".to_string()),
        files: expected_keys.clone(),
    };
    assert_eq!(
        uerr_ratchet
            .verify_workspace(ws.path())
            .expect("canonical 4-crate untyped_user_error passes"),
        4
    );
    uerr_ratchet
        .files
        .remove("crates/eve-server-bin/src/services/shared.rs");
    let uerr_err = uerr_ratchet
        .verify_workspace(ws.path())
        .expect_err("missing eve-server-bin untyped_user_error key must fail");
    assert!(
        uerr_err.contains("crates/eve-server-bin/src/services/shared.rs: observed 1 > max 0"),
        "got:\n{uerr_err}"
    );

    // 7. notify_ratchet & slash_domain_guard: emit canonical keys for both eve-server & siblings.
    let notify_rep = crate::notify_ratchet::scan_raw_notify_calls_in_workspace(ws.path()).unwrap();
    assert_eq!(notify_rep.per_file_raw_notify, expected_keys);

    let slash_rep =
        crate::slash_domain_guard::scan_workspace_slash_domain_closure(ws.path()).unwrap();
    let orphan_files: BTreeSet<&str> = slash_rep
        .violations
        .iter()
        .filter(|v| v.rule == "domain_missing_non_gm_caller")
        .map(|v| v.file.as_str())
        .collect();
    assert_eq!(
        orphan_files,
        BTreeSet::from([
            "crates/eve-esi/src/domain/orphan_esi.rs",
            "crates/eve-server/src/domain/orphan.rs",
        ])
    );
}
