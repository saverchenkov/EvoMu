use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "evomu_layer_ratchet_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create synthetic test dir");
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
    std::fs::write(&p, body).expect("write synthetic rust file");
}

fn pairs(items: &[(&str, &str)]) -> BTreeMap<String, String> {
    items.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
}

fn file_layer<'a>(scope: &'a LayerScopeReport, rel: &str) -> Option<&'a str> {
    scope.file_layers.get(rel).map(String::as_str)
}

fn synthetic_ratchet(enforce: bool) -> LayerRatchet {
    let layers = ["runtime", "foundation", "quasar", "meta", "pve", "structures", "space", "economy", "social", "esi"];
    LayerRatchet {
        version: 1,
        owning_issue: 1679,
        description: "synthetic layer ratchet".to_string(),
        enforce,
        layers: layers.into_iter().map(str::to_string).collect(),
        top_level: pairs(&[
            ("lib", "runtime"), ("main", "runtime"), ("router", "runtime"), ("system_actor", "runtime"),
            ("services/mod.rs", "runtime"), ("domain", "foundation"), ("world_seeder", "foundation"),
            ("combat", "space"), ("esi", "esi"),
        ]),
        service_exact: pairs(&[("account_services", "foundation"), ("map_service", "foundation")]),
        service_prefix: pairs(&[
            ("quasar", "quasar"), ("notify", "foundation"), ("pve", "pve"), ("station", "structures"),
            ("structure", "structures"), ("fitting", "space"), ("combat", "space"), ("space", "space"),
            ("inventory", "economy"), ("contracts", "economy"), ("fleet", "social"),
        ]),
        service_default: "meta".to_string(),
        service_aliases: pairs(&[("contracts", "contracts_service")]),
        budgets: LayerBudgets::default(),
    }
}

#[test]
fn rule_1_crate_top_level_module_references() {
    let tmp = TempDirGuard::new("rule1");
    write_rel(
        tmp.path(),
        "router.rs",
        "use crate::domain::DomainError;\npub fn route(_: crate::combat::CombatState) {\n    crate::esi::emit_metric();\n    crate::system_actor::wake();\n    let _y = crate::router::local_helper();\n}\n",
    );
    write_rel(tmp.path(), "domain.rs", "pub struct DomainError;\n");
    write_rel(tmp.path(), "combat.rs", "pub struct CombatState;\n");
    write_rel(tmp.path(), "esi.rs", "pub fn emit_metric() {}\n");
    write_rel(tmp.path(), "system_actor.rs", "pub fn wake() {}\n");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan rule 1");
    assert_eq!(report.production.files_scanned, 5);
    assert_eq!(report.production.count_pair("runtime", "foundation"), 1);
    assert_eq!(report.production.count_pair("runtime", "space"), 1);
    assert_eq!(report.production.count_pair("runtime", "esi"), 1);
    assert_eq!(report.production.count_pair("runtime", "runtime"), 0);
    assert_eq!(report.production.wrong_direction_total, 3);
    assert_eq!(
        report
            .production
            .per_file_wrong_direction
            .get("crates/eve-server/src/router.rs"),
        Some(&3)
    );
}

#[test]
fn rule_2_crate_services_last_stem_mod_fallback_and_contracts_alias() {
    let tmp = TempDirGuard::new("rule2");
    write_rel(
        tmp.path(),
        "domain/mod.rs",
        "use crate::services::domain_err_to_rpc;\npub fn check() {\n    let _a = crate::services::inventory_fitting::fitting_dogma_im::calc();\n    let _b = crate::services::contracts::create_contract();\n    let _c = domain_err_to_rpc();\n}\n",
    );
    write_rel(tmp.path(), "services/mod.rs", "pub mod inventory_fitting;\npub mod contracts_service;\npub fn domain_err_to_rpc() {}\n");
    write_rel(tmp.path(), "services/inventory_fitting.rs", "pub mod fitting_dogma_im;\n");
    write_rel(tmp.path(), "services/fitting_dogma_im.rs", "pub fn calc() {}\n");
    write_rel(tmp.path(), "services/contracts_service.rs", "pub fn create_contract() {}\n");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan rule 2");
    assert_eq!(report.production.count_pair("foundation", "runtime"), 1);
    assert_eq!(report.production.count_pair("foundation", "space"), 1);
    assert_eq!(report.production.count_pair("foundation", "economy"), 1);
    assert_eq!(report.production.total_cross_layer_refs, 3);
    assert_eq!(report.production.wrong_direction_total, 2);
}

#[test]
fn rule_3_services_super_and_self_paths() {
    let tmp = TempDirGuard::new("rule3");
    write_rel(tmp.path(), "services/mod.rs", "pub mod quasar_gateway_svc;\npub mod pve_ops;\npub mod fitting_ops;\n");
    write_rel(
        tmp.path(),
        "services/quasar_gateway_svc.rs",
        "use super::pve_ops::start;\npub fn run() {\n    super::helper_on_services_mod();\n    self::fitting_ops::apply();\n    super::super::inventory_fitting::fitting_ops::calc();\n    start();\n}\n",
    );
    write_rel(tmp.path(), "services/pve_ops.rs", "pub fn start() {}\n");
    write_rel(tmp.path(), "services/fitting_ops.rs", "pub fn apply() {}\n");
    write_rel(tmp.path(), "services/inventory_fitting.rs", "pub mod fitting_ops;\n");
    write_rel(tmp.path(), "domain/sub.rs", "pub fn non_service() { super::pve_ops::start(); }\n");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan rule 3");
    assert_eq!(report.production.count_pair("quasar", "pve"), 1);
    assert_eq!(report.production.count_pair("quasar", "space"), 2);
    assert_eq!(report.production.count_pair("quasar", "economy"), 0);
    assert_eq!(report.production.count_pair("foundation", "pve"), 0);
    assert_eq!(report.production.wrong_direction_total, 3);
}

#[test]
fn rule_4_services_use_super_star_and_bare_sibling_paths() {
    let tmp = TempDirGuard::new("rule4");
    write_rel(tmp.path(), "services/mod.rs", "pub mod quasar_entry;\npub mod pve_sites;\npub mod contracts_service;\n");
    write_rel(
        tmp.path(),
        "services/quasar_entry.rs",
        "use super::*;\npub fn dispatch(contracts: u64) {\n    let _x = contracts + 1;\n    pve_sites::tick();\n    contracts::settle();\n    inventory_fitting::fitting_ops::fit();\n    let _ext = other_crate::pve_sites::ignore_middle_segment();\n}\n",
    );
    write_rel(tmp.path(), "services/pve_sites.rs", "pub fn tick() {}\n");
    write_rel(tmp.path(), "services/contracts_service.rs", "pub fn settle() {}\n");
    write_rel(tmp.path(), "services/inventory_fitting.rs", "pub mod fitting_ops;\n");
    write_rel(tmp.path(), "services/fitting_ops.rs", "pub fn fit() {}\n");
    write_rel(tmp.path(), "domain.rs", "pub fn non_service() { pve_sites::tick(); }\n");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan rule 4");
    assert_eq!(report.production.count_pair("quasar", "pve"), 1);
    assert_eq!(report.production.count_pair("quasar", "economy"), 1);
    assert_eq!(report.production.count_pair("quasar", "space"), 1);
    assert_eq!(report.production.count_pair("foundation", "pve"), 0);
    assert_eq!(report.production.wrong_direction_total, 3);
}

#[test]
fn rule_5_three_level_nested_use_trees_with_aliases_and_self() {
    let tmp = TempDirGuard::new("rule5");
    write_rel(
        tmp.path(),
        "router.rs",
        r#"
use crate::{
    domain::DomainError,
    services::{
        contracts::{self as contracts_mod, ContractRecord},
        pve_missions::{
            self,
            pve_dungeon_ops::{run_room, SpawnMode as Mode},
        },
        station_structure::structure_lifecycle as life,
    },
};
"#,
    );
    write_rel(tmp.path(), "domain.rs", "pub struct DomainError;\n");
    write_rel(tmp.path(), "services/mod.rs", "");
    write_rel(tmp.path(), "services/contracts_service.rs", "pub struct ContractRecord;\n");
    write_rel(tmp.path(), "services/pve_missions.rs", "pub mod pve_dungeon_ops;\n");
    write_rel(tmp.path(), "services/pve_dungeon_ops.rs", "pub fn run_room() {}\npub struct SpawnMode;\n");
    write_rel(tmp.path(), "services/station_structure.rs", "pub mod structure_lifecycle;\n");
    write_rel(tmp.path(), "services/structure_lifecycle.rs", "");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan rule 5");
    assert_eq!(report.production.count_pair("runtime", "foundation"), 1);
    assert_eq!(report.production.count_pair("runtime", "economy"), 2);
    assert_eq!(report.production.count_pair("runtime", "pve"), 3);
    assert_eq!(report.production.count_pair("runtime", "structures"), 1);
    assert_eq!(report.production.wrong_direction_total, 7);
}

#[test]
fn excludes_comments_strings_and_cfg_test_in_prod_and_separates_test_files() {
    let tmp = TempDirGuard::new("exclusions");
    write_rel(
        tmp.path(),
        "services/mod.rs",
        "#[cfg(test)]\n#[path = \"account_services_custom_shim.rs\"]\nmod account_custom_shim;\n",
    );
    write_rel(
        tmp.path(),
        "services/account_services.rs",
        r##"
// crate::esi::commented_out();
/* /* crate::esi::nested_block_comment(); */ */
pub fn prod_fn() {
    let _s1 = "crate::esi::inside_string()";
    let _s2 = r#"crate::esi::inside_raw_string()"#;
    crate::services::pve_missions::prod_call();
}

#[cfg(test)]
mod inline_tests {
    use crate::esi::inside_cfg_test;
    #[test]
    fn t() {
        inside_cfg_test();
    }
}
"##,
    );
    write_rel(
        tmp.path(),
        "services/account_services_extra_unit_tests.rs",
        r#"
#[cfg(test)]
mod nested_test_mod {
    fn helper() {
        crate::esi::called_from_test_file();
        super::pve_missions::prod_call();
    }
}
"#,
    );
    write_rel(
        tmp.path(),
        "services/account_services_custom_shim.rs",
        "pub fn shim() { crate::services::fleet_ops::social_call(); }\n",
    );
    write_rel(
        tmp.path(),
        "services/pve_missions_test_helpers.rs",
        "pub fn seed() { crate::esi::helper_to_esi(); }\n",
    );
    write_rel(tmp.path(), "services/pve_missions.rs", "pub fn prod_call() {}\n");
    write_rel(tmp.path(), "services/fleet_ops.rs", "pub fn social_call() {}\n");
    write_rel(tmp.path(), "esi.rs", "pub fn called_from_test_file() {}\n");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan exclusions");
    // Prod: services/mod.rs, account_services.rs, pve_missions.rs, fleet_ops.rs, esi.rs
    assert_eq!(report.production.files_scanned, 5);
    assert_eq!(report.production.count_pair("foundation", "esi"), 0);
    assert_eq!(report.production.count_pair("foundation", "pve"), 1);
    assert_eq!(report.production.wrong_direction_total, 1);

    // Test: account_services_extra_unit_tests.rs (`foundation`), account_services_custom_shim.rs (`foundation`),
    // pve_missions_test_helpers.rs (`pve`)
    assert_eq!(report.test.files_scanned, 3);
    assert_eq!(
        file_layer(
            &report.test,
            "crates/eve-server/src/services/account_services_extra_unit_tests.rs"
        ),
        Some("foundation")
    );
    assert_eq!(
        file_layer(
            &report.test,
            "crates/eve-server/src/services/account_services_custom_shim.rs"
        ),
        Some("foundation")
    );
    assert_eq!(
        file_layer(
            &report.test,
            "crates/eve-server/src/services/pve_missions_test_helpers.rs"
        ),
        Some("pve")
    );
    assert_eq!(report.test.count_pair("foundation", "esi"), 1);
    assert_eq!(report.test.count_pair("foundation", "pve"), 1);
    assert_eq!(report.test.count_pair("foundation", "social"), 1);
    assert_eq!(report.test.count_pair("pve", "esi"), 1);
    assert_eq!(report.test.wrong_direction_total, 4);
}

#[test]
fn same_layer_references_are_not_counted() {
    let tmp = TempDirGuard::new("same_layer");
    write_rel(tmp.path(), "combat/mod.rs", "use crate::services::fitting_ops::fit;\npub fn hit() { fit(); }\n");
    write_rel(tmp.path(), "services/mod.rs", "pub mod fitting_ops;\npub mod space_ops;\n");
    write_rel(tmp.path(), "services/fitting_ops.rs", "pub fn fit() { super::space_ops::warp(); }\n");
    write_rel(tmp.path(), "services/space_ops.rs", "pub fn warp() {}\n");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan same layer");
    assert_eq!(report.production.total_cross_layer_refs, 0);
    assert_eq!(report.production.wrong_direction_total, 0);
}

#[test]
fn unknown_service_module_falls_back_to_default_layer_without_error() {
    let tmp = TempDirGuard::new("unknown_svc_default");
    write_rel(
        tmp.path(),
        "router.rs",
        "pub fn call() { crate::services::brand_new_svc::hi(); crate::router_extra_tests::helper(); }\n",
    );
    write_rel(tmp.path(), "router_extra_tests.rs", "pub fn helper() {}\n");
    write_rel(tmp.path(), "services/mod.rs", "");
    write_rel(tmp.path(), "services/brand_new_svc.rs", "pub fn hi() {}\n");
    write_rel(tmp.path(), "services/brand_new_svc_tests.rs", "pub fn t() { crate::esi::ping(); }\n");
    write_rel(tmp.path(), "esi.rs", "pub fn ping() {}\n");

    let report = synthetic_ratchet(false)
        .verify_dir(tmp.path())
        .expect("unknown service modules default cleanly to service_default");
    assert_eq!(
        file_layer(
            &report.production,
            "crates/eve-server/src/services/brand_new_svc.rs"
        ),
        Some("meta")
    );
    assert_eq!(
        file_layer(
            &report.test,
            "crates/eve-server/src/services/brand_new_svc_tests.rs"
        ),
        Some("meta")
    );
    assert_eq!(
        file_layer(&report.test, "crates/eve-server/src/router_extra_tests.rs"),
        Some("runtime")
    );
    assert_eq!(report.production.count_pair("runtime", "meta"), 1);
    assert_eq!(report.test.count_pair("meta", "esi"), 1);
}

#[test]
fn unknown_top_level_module_fails_loudly_instead_of_mapping_to_meta() {
    // 1. Unknown top-level production `.rs` module fails loudly.
    let tmp_prod = TempDirGuard::new("unknown_top_prod");
    write_rel(
        tmp_prod.path(),
        "router.rs",
        "pub fn call() { crate::brand_new_top::hello(); }\n",
    );
    write_rel(tmp_prod.path(), "brand_new_top.rs", "pub fn hello() {}\n");
    let err_prod = synthetic_ratchet(false)
        .verify_dir(tmp_prod.path())
        .expect_err("unclassified top-level production module must fail loudly");
    assert!(
        err_prod.contains("brand_new_top"),
        "error must identify unclassified top-level module 'brand_new_top', got:\n{err_prod}"
    );

    // 2. Unknown top-level module directory outside `services/` fails loudly.
    let tmp_dir = TempDirGuard::new("unknown_top_dir");
    write_rel(tmp_dir.path(), "brand_new_dir/mod.rs", "pub fn hi() {}\n");
    let err_dir = synthetic_ratchet(false)
        .verify_dir(tmp_dir.path())
        .expect_err("unclassified top-level directory must fail loudly");
    assert!(
        err_dir.contains("brand_new_dir"),
        "error must identify unclassified top-level directory 'brand_new_dir', got:\n{err_dir}"
    );

    // 3. Unknown standalone top-level test module fails loudly.
    let tmp_test = TempDirGuard::new("unknown_top_test");
    write_rel(tmp_test.path(), "standalone_unknown_tests.rs", "pub fn t() {}\n");
    let err_test = synthetic_ratchet(false)
        .verify_dir(tmp_test.path())
        .expect_err("unclassified standalone top-level test module must fail loudly");
    assert!(
        err_test.contains("standalone_unknown_tests"),
        "error must identify unclassified top-level test file 'standalone_unknown_tests', got:\n{err_test}"
    );
}

#[test]
fn enforce_flag_controls_budget_enforcement_and_schema_validation() {
    let tmp = TempDirGuard::new("enforce");
    write_rel(tmp.path(), "router.rs", "pub fn f() { crate::domain::d(); }\n");
    write_rel(tmp.path(), "domain.rs", "pub fn d() {}\n");
    write_rel(tmp.path(), "domain_tests.rs", "pub fn t() { crate::esi::e(); }\n");
    write_rel(tmp.path(), "esi.rs", "pub fn e() {}\n");

    // 1. Report-only mode ignores empty/zero budgets
    let report_only = synthetic_ratchet(false);
    assert!(report_only.verify_dir(tmp.path()).is_ok());

    // 2. Enforce mode fails when observed > budget
    let mut strict = synthetic_ratchet(true);
    let err = strict.verify_dir(tmp.path()).expect_err("enforce=true must fail over budget");
    assert!(err.contains("production runtime->foundation: observed 1 > budget 0"), "got: {err}");
    assert!(err.contains("test foundation->esi: observed 1 > budget 0"), "got: {err}");

    // 3. Enforce mode passes when observed <= budget (including shrinkage)
    strict.budgets.production.insert("runtime->foundation".to_string(), 2);
    strict.budgets.test.insert("foundation->esi".to_string(), 1);
    assert!(strict.verify_dir(tmp.path()).is_ok());

    // 4. Schema validation rejects non-wrong-direction budget pairs
    let mut bad_dir = synthetic_ratchet(true);
    bad_dir.budgets.production.insert("esi->runtime".to_string(), 1);
    assert!(bad_dir.validate_schema().is_err());

    // 5. JSON deserialization rejects unknown fields
    let bad_json = r#"{"version":1,"enforce":false,"layers":["runtime","meta"],"top_level":{},"service_exact":{},"service_prefix":{},"service_default":"meta","unexpected":1}"#;
    assert!(serde_json::from_str::<LayerRatchet>(bad_json).is_err());
}

#[test]
fn main_eve_server_paths_and_bare_services_or_root_reexports_and_service_mod_dirs() {
    let tmp = TempDirGuard::new("f01_f02_subdir");
    write_rel(
        tmp.path(),
        "main.rs",
        "use eve_server::domain::Init;\npub fn boot() {\n    eve_server::combat::tick();\n    eve_server::services::pve_ops::run();\n    eve_server::services::domain_err_to_rpc();\n}\n",
    );
    write_rel(tmp.path(), "main_unit_tests.rs", "pub fn t() { eve_server::esi::emit(); }\n");
    write_rel(
        tmp.path(),
        "lib.rs",
        "pub use services::inventory_fitting::{dna_to_fit, fit_to_dna};\npub use combat::CombatState;\npub use domain;\npub(crate) use eve_testkit::guard;\n",
    );
    write_rel(
        tmp.path(),
        "router/dispatch.rs",
        "use crate::services;\npub fn go() { services::pve_ops::run(); services::domain_err_to_rpc(); }\n",
    );
    write_rel(tmp.path(), "domain.rs", "pub struct Init;\n");
    write_rel(tmp.path(), "combat.rs", "pub struct CombatState;\npub fn tick() {}\n");
    write_rel(tmp.path(), "esi.rs", "pub fn emit() {}\n");
    write_rel(tmp.path(), "services/mod.rs", "pub mod inventory_fitting;\npub mod pve_ops;\npub fn domain_err_to_rpc() {}\n");
    write_rel(tmp.path(), "services/inventory_fitting.rs", "pub fn dna_to_fit() {}\npub fn fit_to_dna() {}\n");
    write_rel(tmp.path(), "services/pve_ops/mod.rs", "pub fn run() {}\n");

    let report = synthetic_ratchet(false).scan(tmp.path()).expect("scan F-01/F-02/subdir");
    // main.rs -> domain(1), combat(1), services/pve_ops/mod.rs(1); services/mod.rs is same-layer runtime
    assert_eq!(
        report
            .production
            .per_file_wrong_direction
            .get("crates/eve-server/src/main.rs"),
        Some(&3)
    );
    // lib.rs -> services::inventory_fitting::{a,b}(2 economy) + combat(1 space) + domain(1 foundation)
    assert_eq!(
        report
            .production
            .per_file_wrong_direction
            .get("crates/eve-server/src/lib.rs"),
        Some(&4)
    );
    // router/dispatch.rs -> services::pve_ops::run(1 pve); services::domain_err_to_rpc is same-layer runtime
    assert_eq!(
        report
            .production
            .per_file_wrong_direction
            .get("crates/eve-server/src/router/dispatch.rs"),
        Some(&1)
    );
    assert_eq!(report.production.count_pair("runtime", "foundation"), 2);
    assert_eq!(report.production.count_pair("runtime", "space"), 2);
    assert_eq!(report.production.count_pair("runtime", "economy"), 2);
    assert_eq!(report.production.count_pair("runtime", "pve"), 2);
    assert_eq!(report.production.wrong_direction_total, 8);
    // main_unit_tests.rs -> eve_server::esi::emit(1)
    assert_eq!(report.test.count_pair("runtime", "esi"), 1);
    assert_eq!(report.test.wrong_direction_total, 1);
}

#[test]
fn option_2d_six_layer_world_sim_fallback_and_enforcement() {
    let ws = TempDirGuard::new("option2d_ws");
    write_rel(
        ws.path(),
        "Cargo.toml",
        r#"
[workspace]
resolver = "2"
members = [
    "crates/eve-server",
    "crates/eve-server-platform",
    "crates/eve-server-world-sim",
    "crates/eve-server-economy",
    "crates/eve-server-social",
    "crates/eve-esi",
]
"#,
    );
    write_rel(ws.path(), "crates/eve-server/src/lib.rs", "pub mod router;\n");
    write_rel(ws.path(), "crates/eve-server/src/router/mod.rs", "pub fn wake() {}\n");
    write_rel(ws.path(), "crates/eve-server-platform/src/lib.rs", "pub fn init() { eve_server::router::wake(); }\n");
    write_rel(
        ws.path(),
        "crates/eve-server-world-sim/src/lib.rs",
        "pub mod pve_sites;\npub mod structure_ops;\npub mod fitting_ops;\npub fn step() { eve_server_platform::init(); eve_server::router::wake(); }\n",
    );
    write_rel(ws.path(), "crates/eve-server-world-sim/src/pve_sites.rs", "pub fn tick() {}\n");
    write_rel(
        ws.path(),
        "crates/eve-server-world-sim/src/structure_ops.rs",
        "pub fn dock() { crate::pve_sites::tick(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-world-sim/src/fitting_ops.rs",
        "pub fn fit() { crate::structure_ops::dock(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/lib.rs",
        "pub fn trade() { eve_server_world_sim::step(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/lib.rs",
        "pub fn fleet() { eve_server_economy::trade(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-esi/src/lib.rs",
        "pub fn route() { eve_server_social::fleet(); }\n",
    );

    let mut ratchet = LayerRatchet {
        version: 1,
        owning_issue: 1682,
        description: "synthetic option 2d".to_string(),
        enforce: true,
        layers: vec![
            "runtime".into(),
            "platform".into(),
            "world-sim".into(),
            "economy".into(),
            "social".into(),
            "esi".into(),
        ],
        top_level: pairs(&[("lib", "runtime"), ("router", "runtime")]),
        service_exact: BTreeMap::new(),
        service_prefix: pairs(&[("pve", "world-sim"), ("structure", "world-sim"), ("fitting", "world-sim")]),
        service_default: "platform".to_string(),
        service_aliases: BTreeMap::new(),
        budgets: LayerBudgets::default(),
    };

    let clean = ratchet
        .verify_workspace(ws.path())
        .expect("clean downward 6-crate Option 2D DAG passes");
    assert_eq!(clean.production.wrong_direction_total, 0);
    assert_eq!(
        clean.production.file_layers.get("crates/eve-server-world-sim/src/lib.rs").map(String::as_str),
        Some("world-sim")
    );
    assert!(clean.format_matrix_report().contains("world-"));

    // Inject upward edges: platform -> world-sim and world-sim -> economy
    write_rel(
        ws.path(),
        "crates/eve-server-platform/src/lib.rs",
        "pub fn init() { eve_server_world_sim::step(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-world-sim/src/fitting_ops.rs",
        "pub fn fit() { eve_server_economy::trade(); }\n",
    );
    let err = ratchet
        .verify_workspace(ws.path())
        .expect_err("enforce=true must reject platform->world-sim and world-sim->economy");
    assert!(err.contains("production platform->world-sim: observed 1 > budget 0"), "got: {err}");
    assert!(err.contains("production world-sim->economy: observed 1 > budget 0"), "got: {err}");

    ratchet.budgets.production.insert("platform->world-sim".into(), 1);
    ratchet.budgets.production.insert("world-sim->economy".into(), 1);
    ratchet
        .verify_workspace(ws.path())
        .expect("exact hyphenated world-sim budgets pass");
}

#[test]
fn default_ratchet_enforces_option_2d_reassignments_and_blocks_regression() {
    let (ratchet, report) = verify_repo_ratchet();
    assert!(ratchet.enforce);
    assert_eq!(
        ratchet.layers,
        vec!["runtime", "platform", "world-sim", "economy", "social", "esi"]
    );
    assert_eq!(ratchet.service_default, "platform");

    // Verify all Option 2D service & test reassignments on live workspace files.
    let expected_prod = [
        ("crates/eve-server/src/services/crimewatch_bounty.rs", "world-sim"),
        ("crates/eve-server/src/services/crimewatch_scene_notify.rs", "world-sim"),
        ("crates/eve-server/src/services/crimewatch_timers.rs", "world-sim"),
        ("crates/eve-server-economy/src/services/descriptors/economy.rs", "economy"),
        ("crates/eve-server/src/services/descriptors/foundation.rs", "platform"),
        ("crates/eve-server/src/services/descriptors/meta.rs", "platform"),
        ("crates/eve-server/src/services/descriptors/mod.rs", "runtime"),
        ("crates/eve-server/src/services/descriptors/pve.rs", "world-sim"),
        ("crates/eve-server/src/services/descriptors/quasar.rs", "platform"),
        ("crates/eve-server-social/src/services/descriptors/social.rs", "social"),
        ("crates/eve-server/src/services/descriptors/space.rs", "world-sim"),
        ("crates/eve-server/src/services/descriptors/structures.rs", "world-sim"),
        ("crates/eve-server-economy/src/services/fast_checkout_and_activity.rs", "economy"),
        ("crates/eve-server/src/services/fleet_social_scanning.rs", "world-sim"),
        ("crates/eve-server-social/src/services/gm_soak_commands.rs", "social"),
        ("crates/eve-server-economy/src/services/hypernet_raffle_ops.rs", "economy"),
        ("crates/eve-server/src/services/implant_plugging.rs", "platform"),
        ("crates/eve-server/src/services/inventory_bound.rs", "world-sim"),
        ("crates/eve-server/src/services/inventory_fitting.rs", "world-sim"),
        ("crates/eve-server/src/services/inventory_fitting_rpc.rs", "world-sim"),
        ("crates/eve-server/src/services/inventory_stacking.rs", "world-sim"),
        ("crates/eve-server/src/services/inventory_stacking_ops.rs", "world-sim"),
        ("crates/eve-server-social/src/services/mailing_lists_ops.rs", "social"),
        ("crates/eve-server/src/services/mining_advanced.rs", "world-sim"),
        ("crates/eve-server/src/services/mining_compression.rs", "world-sim"),
        ("crates/eve-server/src/services/mining_cycle.rs", "world-sim"),
        ("crates/eve-server/src/services/mining_phased_autotarget.rs", "world-sim"),
        ("crates/eve-server/src/services/mining_sites.rs", "world-sim"),
        ("crates/eve-server/src/services/notify_emitters_operations_nodegraph.rs", "platform"),
        ("crates/eve-server/src/services/notify_emitters_seasons_tactical.rs", "world-sim"),
        ("crates/eve-server/src/services/npc_runtime_store.rs", "world-sim"),
        ("crates/eve-server-economy/src/services/quasar_economy_planetary_industry.rs", "economy"),
        ("crates/eve-server/src/services/r6_t1_p0_helpers.rs", "world-sim"),
        ("crates/eve-server/src/services/r6_t1_p1_helpers.rs", "world-sim"),
        ("crates/eve-server/src/services/runtime_hooks.rs", "runtime"),
        ("crates/eve-server/src/services/shipcaster_ops.rs", "world-sim"),
        ("crates/eve-server/src/services/shipcaster_ops_starter.rs", "world-sim"),
        ("crates/eve-server/src/services/social_corp_projects.rs", "platform"),
        ("crates/eve-server/src/services/store_purchase_engine.rs", "platform"),
    ];
    for (path, expected_layer) in expected_prod {
        assert_eq!(
            file_layer(&report.production, path),
            Some(expected_layer),
            "prod file '{path}' must map to '{expected_layer}'"
        );
    }

    let expected_tests = [
        ("auth_login_cluster_deep_extra_unit_tests.rs", "platform"),
        ("crab_beacons_filament_arena_deep_extra_unit_tests.rs", "world-sim"),
        ("fighters_module_cycles_deep_extra_unit_tests.rs", "world-sim"),
        ("incursion_dungeon_expedition_security_tests.rs", "world-sim"),
        ("moon_mining_deep_extra_unit_tests.rs", "world-sim"),
        ("npe_career_docking_security_tests.rs", "world-sim"),
        ("planetary_interaction_deep_extra_unit_tests.rs", "economy"),
        ("plex_ship_skyhook_link_security_tests.rs", "economy"),
        ("proving_grounds_abyssal_security_tests.rs", "world-sim"),
        ("r6_t1_p0_security_tests.rs", "world-sim"),
        ("r6_t1_p1_security_tests.rs", "world-sim"),
        ("r6_t1_p1_security_tests_combat.rs", "world-sim"),
        ("r6_t3_p1b_cycles_tests.rs", "world-sim"),
        ("r6_t3_p1b_fitting_tests.rs", "world-sim"),
        ("r6_t4_econ_security_tests.rs", "economy"),
        ("reprocessing_deep_extra_unit_tests.rs", "economy"),
        ("structures_asset_safety_and_pos_unit_tests.rs", "world-sim"),
        ("structures_pos_deep_extra_unit_tests.rs", "world-sim"),
        ("warp_jump_gm_tools_deep_extra_unit_tests.rs", "world-sim"),
    ];
    let live_services_dir = default_server_src_dir().join("services");
    let syn_dir = TempDirGuard::new("option2d_test_reassignments");
    write_rel(syn_dir.path(), "lib.rs", "pub mod services;\n");
    let mut services_mod_src = String::new();
    let mut live_checked = 0usize;
    for (file_name, expected_layer) in expected_tests {
        let stem = file_name.strip_suffix(".rs").expect("test .rs suffix");
        services_mod_src.push_str(&format!("#[cfg(test)]\nmod {stem};\n"));
        write_rel(syn_dir.path(), &format!("services/{file_name}"), "");
        if live_services_dir.join(file_name).is_file() {
            let live_key = format!("crates/eve-server/src/services/{file_name}");
            assert_eq!(
                file_layer(&report.test, &live_key),
                Some(expected_layer),
                "live test file '{live_key}' must map to '{expected_layer}'"
            );
            live_checked += 1;
        }
    }
    assert!(live_checked > 0, "expected at least one Option 2D service test file in live eve-server");
    write_rel(syn_dir.path(), "services/mod.rs", &services_mod_src);
    let syn_report = ratchet.scan(syn_dir.path()).expect("scan synthetic test reassignments");
    for (file_name, expected_layer) in expected_tests {
        let syn_key = format!("crates/eve-server/src/services/{file_name}");
        assert_eq!(
            file_layer(&syn_report.test, &syn_key),
            Some(expected_layer),
            "test file '{syn_key}' must map to '{expected_layer}' via layer_ratchet.json"
        );
    }

    // Confirm simulated regression above any live budget fails loudly.
    let mut regressed = report.clone();
    *regressed
        .production
        .pair_counts
        .entry(("economy".to_string(), "social".to_string()))
        .or_insert(0) += 1;
    let err = ratchet
        .assert_ratchet(&regressed)
        .expect_err("enforce=true must reject simulated economy->social regression");
    assert!(err.contains("production economy->social:"), "got: {err}");
}

#[test]
fn nested_service_descriptors_resolve_per_family_and_detect_wrong_way_edges() {
    let dir = TempDirGuard::new("nested_descriptors");
    write_rel(
        dir.path(),
        "lib.rs",
        "pub mod router;\npub mod services;\npub fn boot() { let _ = services::descriptors::ALL; }\n",
    );
    write_rel(dir.path(), "router/mod.rs", "pub struct Rpc;\n");
    write_rel(dir.path(), "services/mod.rs", "pub mod descriptors;\npub mod market;\n");
    write_rel(
        dir.path(),
        "services/market.rs",
        "#[cfg(test)]\n#[path = \"descriptors/economy_extra_tests.rs\"]\nmod economy_extra_tests;\npub const RPCS: usize = 1;\n",
    );
    write_rel(
        dir.path(),
        "services/descriptors/mod.rs",
        "pub mod foundation;\npub mod pve;\npub mod economy;\npub mod social;\nuse self::social::FLAG;\npub const ALL: &[usize] = &[foundation::FLAG, self::pve::FLAG, economy::FLAG, FLAG];\n",
    );
    write_rel(
        dir.path(),
        "services/descriptors/foundation.rs",
        "use crate::router::Rpc;\npub const FLAG: usize = 1;\n",
    );
    write_rel(
        dir.path(),
        "services/descriptors/pve.rs",
        "use crate::router::Rpc;\npub const FLAG: usize = 2;\n",
    );
    write_rel(
        dir.path(),
        "services/descriptors/economy.rs",
        "use crate::services::market::RPCS;\npub fn mix() -> usize { RPCS + super::super::market::RPCS }\npub const FLAG: usize = 3;\n",
    );
    write_rel(
        dir.path(),
        "services/descriptors/economy_extra_tests.rs",
        "use crate::services::descriptors::social::FLAG;\n",
    );
    write_rel(
        dir.path(),
        "services/descriptors/social.rs",
        "use super::economy::FLAG as ECON_FLAG;\npub const FLAG: usize = ECON_FLAG + crate::services::descriptors::economy::FLAG;\n",
    );

    let mut ratchet = LayerRatchet {
        version: 1,
        owning_issue: 1682,
        description: "nested descriptors".to_string(),
        enforce: true,
        layers: vec![
            "runtime".into(),
            "platform".into(),
            "world-sim".into(),
            "economy".into(),
            "social".into(),
            "esi".into(),
        ],
        top_level: pairs(&[("lib", "runtime"), ("router", "runtime"), ("services/mod.rs", "runtime")]),
        service_exact: pairs(&[
            ("descriptors", "runtime"),
            ("descriptors/foundation", "platform"),
            ("descriptors/pve", "world-sim"),
            ("descriptors/economy", "economy"),
            ("descriptors/social", "social"),
            ("market", "economy"),
        ]),
        service_prefix: BTreeMap::new(),
        service_default: "platform".to_string(),
        service_aliases: BTreeMap::new(),
        budgets: LayerBudgets::default(),
    };

    let report = ratchet.scan(dir.path()).expect("scan nested service descriptors");
    assert_eq!(file_layer(&report.production, "crates/eve-server/src/services/descriptors/mod.rs"), Some("runtime"));
    assert_eq!(file_layer(&report.production, "crates/eve-server/src/services/descriptors/foundation.rs"), Some("platform"));
    assert_eq!(file_layer(&report.production, "crates/eve-server/src/services/descriptors/pve.rs"), Some("world-sim"));
    assert_eq!(file_layer(&report.production, "crates/eve-server/src/services/descriptors/economy.rs"), Some("economy"));
    assert_eq!(file_layer(&report.production, "crates/eve-server/src/services/descriptors/social.rs"), Some("social"));
    assert_eq!(
        file_layer(&report.test, "crates/eve-server/src/services/descriptors/economy_extra_tests.rs"),
        Some("economy")
    );
    // descriptors/mod.rs bare <child>:: and self::<child>:: references resolve to all 4 upper layers.
    assert_eq!(report.production.count_pair("runtime", "platform"), 1);
    assert_eq!(report.production.count_pair("runtime", "world-sim"), 1);
    assert_eq!(report.production.count_pair("runtime", "economy"), 1);
    assert_eq!(report.production.count_pair("runtime", "social"), 1);
    assert_eq!(report.production.wrong_direction_total, 4);
    assert_eq!(report.test.count_pair("economy", "social"), 1);

    ratchet.budgets.production.insert("runtime->platform".into(), 1);
    ratchet.budgets.production.insert("runtime->world-sim".into(), 1);
    ratchet.budgets.production.insert("runtime->economy".into(), 1);
    ratchet.budgets.production.insert("runtime->social".into(), 1);

    let test_err = ratchet
        .assert_ratchet(&report)
        .expect_err("test import crate::services::descriptors::social::FLAG must violate zero budget");
    assert!(test_err.contains("test economy->social: observed 1 > budget 0"), "got: {test_err}");

    ratchet.budgets.test.insert("economy->social".into(), 1);
    ratchet.verify_dir(dir.path()).expect("exact budgets pass before relative sibling violation");

    // Single-`super` sibling violation inside services/descriptors/economy.rs must be caught.
    write_rel(
        dir.path(),
        "services/descriptors/economy.rs",
        "use super::social::FLAG;\npub const FLAG: usize = super::social::FLAG;\n",
    );
    let single_super_err = ratchet
        .verify_dir(dir.path())
        .expect_err("super::social inside services/descriptors/economy.rs must violate economy->social");
    assert!(
        single_super_err.contains("production economy->social: observed 2 > budget 0"),
        "got: {single_super_err}"
    );

    // Multi-`super` path must skip `super` segments rather than collapsing to `descriptors` (`runtime`).
    write_rel(
        dir.path(),
        "services/descriptors/economy.rs",
        "pub fn bad() -> usize { super::super::descriptors::social::FLAG }\npub const FLAG: usize = 3;\n",
    );
    let multi_super_err = ratchet
        .verify_dir(dir.path())
        .expect_err("super::super::descriptors::social must resolve to social, not runtime");
    assert!(
        multi_super_err.contains("production economy->social: observed 1 > budget 0"),
        "got: {multi_super_err}"
    );
}

#[test]
fn split_option2d_crate_services_descriptors_and_reexport_edges_classify_accurately() {
    let ws = TempDirGuard::new("option2d_split_crate_services");
    write_rel(
        ws.path(),
        "Cargo.toml",
        r#"[workspace]
members = [
    "crates/eve-server",
    "crates/eve-server-platform",
    "crates/eve-server-world-sim",
    "crates/eve-server-economy",
    "crates/eve-server-social",
]
"#,
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/lib.rs",
        "pub mod router;\npub mod combat;\n",
    );
    write_rel(ws.path(), "crates/eve-server/src/router/mod.rs", "pub fn wake() {}\n");
    write_rel(ws.path(), "crates/eve-server/src/combat/mod.rs", "pub fn tick() {}\n");
    write_rel(
        ws.path(),
        "crates/eve-server-platform/src/lib.rs",
        "#[allow(unused_imports)]\npub(crate) use eve_server::*;\npub fn init() { eve_server::router::wake(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-world-sim/src/lib.rs",
        "pub fn sim() { eve_server_platform::init(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/lib.rs",
        "pub mod services;\npub fn market() { eve_server_world_sim::sim(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/descriptors.rs",
        "use crate::services::unclassified_econ::ECON_FLAG;\npub fn desc() -> usize { ECON_FLAG }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/unclassified_econ.rs",
        "pub const ECON_FLAG: usize = 7;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/lib.rs",
        "pub mod services;\npub fn social_init() { eve_server_economy::market(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/mod.rs",
        "pub mod fleet_social;\npub mod custom_helper;\npub mod descriptors;\n#[cfg(test)]\nmod fleet_social_tests;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/descriptors/mod.rs",
        "use crate::services::fleet_social::SOCIAL_FLAG;\nuse crate::services::custom_helper::HELPER_FLAG;\npub fn bundle() -> usize { SOCIAL_FLAG + HELPER_FLAG }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/fleet_social.rs",
        "pub const SOCIAL_FLAG: usize = 1;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/custom_helper.rs",
        "use crate::services::fleet_social::SOCIAL_FLAG;\npub const HELPER_FLAG: usize = SOCIAL_FLAG;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/fleet_social_tests.rs",
        "#[test]\nfn ok() { let _ = crate::services::fleet_social::SOCIAL_FLAG; }\n",
    );

    let ratchet = LayerRatchet {
        version: 1,
        owning_issue: 1682,
        description: "option 2d split crate services and descriptors".to_string(),
        enforce: true,
        layers: vec![
            "runtime".into(),
            "platform".into(),
            "world-sim".into(),
            "economy".into(),
            "social".into(),
            "esi".into(),
        ],
        top_level: pairs(&[("lib", "runtime"), ("router", "runtime"), ("combat", "world-sim"), ("services/mod.rs", "runtime")]),
        service_exact: pairs(&[("descriptors", "runtime")]),
        service_prefix: pairs(&[("fleet", "social")]),
        service_default: "platform".to_string(),
        service_aliases: BTreeMap::new(),
        budgets: LayerBudgets::default(),
    };

    let report = ratchet
        .verify_workspace(ws.path())
        .expect("split Option 2D crates with services/descriptors and unclassified helpers pass with 0 violations");
    assert_eq!(report.production.wrong_direction_total, 0);
    assert_eq!(
        file_layer(&report.production, "crates/eve-server-social/src/services/mod.rs"),
        Some("social")
    );
    assert_eq!(
        file_layer(&report.production, "crates/eve-server-social/src/services/descriptors/mod.rs"),
        Some("social")
    );
    assert_eq!(
        file_layer(&report.production, "crates/eve-server-social/src/services/custom_helper.rs"),
        Some("social")
    );
    assert_eq!(
        file_layer(&report.production, "crates/eve-server-social/src/services/fleet_social.rs"),
        Some("social")
    );
    assert_eq!(
        file_layer(&report.test, "crates/eve-server-social/src/services/fleet_social_tests.rs"),
        Some("social")
    );
    assert_eq!(
        file_layer(&report.production, "crates/eve-server-economy/src/services/descriptors.rs"),
        Some("economy")
    );
    assert_eq!(
        file_layer(&report.production, "crates/eve-server-economy/src/services/unclassified_econ.rs"),
        Some("economy")
    );

    // Reverse reference via eve_server::* re-export inside eve-server-platform (platform -> world-sim)
    // and cross-crate economy -> social must both be caught.
    write_rel(
        ws.path(),
        "crates/eve-server-platform/src/lib.rs",
        "#[allow(unused_imports)]\npub(crate) use eve_server::*;\npub fn bad() { crate::combat::tick(); }\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/unclassified_econ.rs",
        "pub fn bad_up() -> usize { eve_server_social::services::descriptors::bundle() }\npub const ECON_FLAG: usize = 7;\n",
    );
    let err = ratchet
        .verify_workspace(ws.path())
        .expect_err("platform -> world-sim via re-export and economy -> social must fail");
    assert!(
        err.contains("production platform->world-sim: observed 1 > budget 0"),
        "got: {err}"
    );
    assert!(
        err.contains("production economy->social: observed 1 > budget 0"),
        "got: {err}"
    );

    // Cross-crate re-export of a split-crate service module via `crate::services::custom_helper`
    // inside `eve-server-platform` must resolve to the owning split crate (`social`).
    write_rel(
        ws.path(),
        "crates/eve-server-platform/src/lib.rs",
        "#[allow(unused_imports)]\npub(crate) use eve_server::*;\npub fn bad_service_reexport() -> usize { crate::services::custom_helper::HELPER_FLAG }\n",
    );
    let svc_reexport_err = ratchet
        .verify_workspace(ws.path())
        .expect_err("platform -> social via re-exported service stem must fail");
    assert!(
        svc_reexport_err.contains("production platform->social: observed 1 > budget 0"),
        "got: {svc_reexport_err}"
    );

    // Real-layout regression check: primary eve-server owns `services/descriptors/mod.rs`
    // (`runtime`) alongside `eve-server-economy`'s `services/descriptors.rs` (`economy`). A downward
    // `crate::services::descriptors::*` import inside `eve-server-platform` (via `eve_server::*`)
    // must resolve to primary `runtime`, never false-positive as `platform->economy`. Also test
    // unclassified nested split stems and conservative highest-rank tiebreaking on colliding
    // split-crate stems (`helpers.rs` in both platform and social).
    write_rel(
        ws.path(),
        "crates/eve-server/src/services/descriptors/mod.rs",
        "pub const DESC_RUNTIME: usize = 1;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/services/mod.rs",
        "pub mod descriptors;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server/src/lib.rs",
        "pub mod router;\npub mod combat;\npub mod services;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/sub_ns/nested_social.rs",
        "pub const NESTED_SOCIAL: usize = 9;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/sub_ns/mod.rs",
        "pub mod nested_social;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/helpers.rs",
        "pub const SOCIAL_HELPER: usize = 2;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-platform/src/services/helpers.rs",
        "pub const PLATFORM_HELPER: usize = 1;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-platform/src/services/mod.rs",
        "pub mod helpers;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-social/src/services/mod.rs",
        "pub mod fleet_social;\npub mod custom_helper;\npub mod descriptors;\npub mod helpers;\npub mod sub_ns;\n#[cfg(test)]\nmod fleet_social_tests;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-economy/src/services/unclassified_econ.rs",
        "pub const ECON_FLAG: usize = 7;\n",
    );
    write_rel(
        ws.path(),
        "crates/eve-server-platform/src/lib.rs",
        "#[allow(unused_imports)]\npub(crate) use eve_server::*;\npub mod services;\npub fn init() {}\npub fn ok_desc() -> usize { crate::services::descriptors::DESC_RUNTIME }\n",
    );
    let desc_clean = ratchet
        .verify_workspace(ws.path())
        .expect("primary services/descriptors alongside split descriptors passes without false platform->economy");
    assert_eq!(desc_clean.production.wrong_direction_total, 0);

    // Unclassified nested split module referenced via crate::services::sub_ns::nested_social must
    // resolve to social, and colliding split stem `helpers` referenced from world-sim must
    // conservatively resolve to social (highest rank) rather than alphabetical first-wins platform.
    write_rel(
        ws.path(),
        "crates/eve-server-world-sim/src/lib.rs",
        "pub fn bad_nested() -> usize { eve_server_social::services::sub_ns::nested_social::NESTED_SOCIAL + crate::services::helpers::SOCIAL_HELPER }\n",
    );
    let collision_err = ratchet
        .verify_workspace(ws.path())
        .expect_err("unclassified nested split stem and colliding split stem must fail world-sim->social");
    assert!(
        collision_err.contains("production world-sim->social: observed 2 > budget 0"),
        "got: {collision_err}"
    );
}
