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
