//! Gate test verifying completeness parity between the assembled `RpcRegistry`,
//! `ServerContext::cataloged_services`, `docs/index/rpc_service_catalog.json`, and
//! `crates/eve-testkit/ratchets/rpc_negative_matrix_allowlist.json` (`#1679` item 5).
//!
//! Ensures future multi-crate splits never silently drop a compiled RPC module,
//! miswire `COMPILED_RPC_MODULES`, or let `ServerContext::cataloged_services`
//! drift from `rpc_service_catalog.json`.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use eve_server::router::binding_auth::BINDABLE_SERVICES;
use eve_server::router::context::EMBEDDED_RPC_CATALOG_JSON;
use eve_server::router::rpc_registry::{COMPILED_RPC_MODULES, RpcRegistry};
use eve_server::router::{TestContext, ERR_UNIMPLEMENTED};
use serde_json::Value;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root two levels above crates/eve-server")
        .to_path_buf()
}

/// Active catalog services without compiled RPC tables (empty client candidate list or
/// explicitly unimplemented devtool surface).
const EXEMPT_UNIMPLEMENTED_ACTIVE_SERVICES: &[&str] = &[
    "abyssal_content_manager",
    "inventoryAssetHoldingMgr",
    "missionMgr",
    "planetBaseBroker",
];

/// Server-internal, Quasar gateway, and V24 companion services registered in `RpcRegistry`
/// outside `docs/index/rpc_service_catalog.json` (keep in sync with
/// `ServerContext::INTERNAL_LATENCY_TRACKED_SERVICES` and compiled service tables).
const NON_CATALOG_REGISTERED_SERVICES: &[&str] = &[
    "DB2",
    "cluster",
    "dynamicItemSvc",
    "fleetSvc",
    "harness",
    "incursion",
    "officeManager",
    "ownerGroupManager",
    "publicGatewaySvc",
    "scanSvc",
    "sovHubSvc",
    "structureCargo",
    "structureProfiles",
    "timeControl",
];

/// Client-local attributes, Python container/rowset helper tokens, moniker lifecycle hooks,
/// and explicitly unimplemented devtool/QA candidate tokens from `v24_client_candidate_methods`
/// that are not registered as standalone `(service, method)` entries in `RpcRegistry`.
const EXEMPT_NON_REGISTERED_CATALOG_CANDIDATES: &[&str] = &[
    "abyssal_content_manager.GenerateAbyssEncounterContent",
    "abyssal_content_manager.GenerateContentFromExistingPlan",
    "abyssal_content_manager.GetContentDetailsForShipLocation",
    "abyssal_content_manager.generate_abyss_npc_spawn_report",
    "allianceRegistry.Bind",
    "allianceRegistry.SetSessionCheck",
    "allianceRegistry.description",
    "allianceRegistry.dictatorial",
    "allianceRegistry.url",
    "beyonce.Bind",
    "beyonce.Unbind",
    "billMgr.get",
    "calendarMgr.flagSameAlliance",
    "calendarMgr.flagSamePlayerCorp",
    "charMgr.SetSessionCheck",
    "charMgr.clear_memoized",
    "charMgr.stationID",
    "corpRegistry.SetSessionCheck",
    "corpRegistry.clear_memoized",
    "corpRegistry.columns",
    "corpRegistry.header",
    "corpRegistry.itervalues",
    "corpStationMgr.SetSessionCheck",
    "corpStationMgr.Unbind",
    "corpmgr.deleted",
    "corpmgr.description",
    "corpmgr.stationID",
    "entity.SetSessionCheck",
    "insuranceSvc.SetSessionCheck",
    "invbroker.SetSessionCheck",
    "kiringMgr.ActivateRedeemingCode",
    "kiringMgr.PerformKiringServerSideAuthenticationFromCode",
    "kiringMgr.PlaceKiringOrder",
    "node_graph.qa_start_node",
    "node_graph.qa_start_node_graph",
    "node_graph.qa_stop_active_nodes",
    "node_graph.qa_stop_node",
    "node_graph.qa_stop_node_graph",
    "node_graph.qa_subscribe",
    "node_graph.qa_unsubscribe",
    "notificationMgr.iterkeys",
    "planetMgr.remoteHandler",
    "pvpFilamentMgr.values",
    "repairSvc.SetSessionCheck",
    "reprocessingSvc.SetSessionCheck",
    "ship.SetSessionCheck",
    "ship.clear_memoized",
    "warRegistry.SetSessionCheck",
];

#[tokio::test]
async fn assembled_rpc_registry_matches_rpc_service_catalog_completeness() {
    let root = workspace_root();
    let catalog_path = root.join("docs/index/rpc_service_catalog.json");
    let disk_raw = std::fs::read_to_string(&catalog_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", catalog_path.display()));
    let disk_catalog: Value =
        serde_json::from_str(&disk_raw).expect("parse docs/index/rpc_service_catalog.json");
    let embedded_catalog: Value =
        serde_json::from_str(EMBEDDED_RPC_CATALOG_JSON).expect("parse EMBEDDED_RPC_CATALOG_JSON");
    assert_eq!(
        disk_catalog, embedded_catalog,
        "EMBEDDED_RPC_CATALOG_JSON drifted from docs/index/rpc_service_catalog.json"
    );

    let catalog_map = disk_catalog
        .as_object()
        .expect("rpc_service_catalog.json root must be a JSON object");

    let ctx = TestContext::from_server(
        eve_server::router::ServerContext::with_sde_and_repository(
            Arc::new(SdeRegistry::default()),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle()),
    );
    let mut combined_modules = COMPILED_RPC_MODULES.to_vec();
    combined_modules.extend_from_slice(eve_server_economy::compiled_rpc_modules());
    combined_modules.extend_from_slice(eve_server_social::compiled_rpc_modules());
    let mut combined_read_only = eve_server::router::rpc_read_set::READ_ONLY_RPCS.to_vec();
    combined_read_only.extend_from_slice(eve_server_economy::ECONOMY_READ_ONLY_RPCS);
    combined_read_only.extend_from_slice(eve_server_social::SOCIAL_READ_ONLY_RPCS);
    let expected_registry =
        RpcRegistry::try_from_modules_with_reads(&combined_modules, &combined_read_only)
            .expect("zero duplicate entries");

    // 1. ServerContext::cataloged_services must equal the full key set of rpc_service_catalog.json.
    let catalog_services: BTreeSet<String> = catalog_map.keys().cloned().collect();
    let ctx_cataloged_services: BTreeSet<String> =
        ctx.cataloged_services.iter().cloned().collect();
    assert_eq!(
        ctx_cataloged_services, catalog_services,
        "ServerContext::cataloged_services drifted from rpc_service_catalog.json"
    );

    // 2. Assembled ServerContext::rpc_registry must equal the combined compiled registries from
    //    `eve-server` + `eve-server-economy` + `eve-server-social` without dropping or duplicating entries.
    let ctx_entries = ctx.rpc_registry.all_entries();
    let expected_entries = expected_registry.all_entries();
    assert_eq!(
        ctx_entries.len(),
        expected_entries.len(),
        "ServerContext::rpc_registry entry count differs from combined compiled registries"
    );

    let mut compiled_pairs_from_modules: BTreeSet<(String, String)> = BTreeSet::new();
    let server_src_root = root.join("crates/eve-server/src");
    let economy_src_root = root.join("crates/eve-server-economy/src");
    for module in &combined_modules {
        assert!(
            !module.rpcs.is_empty(),
            "COMPILED_RPC_MODULES entry {} has an empty RPCS slice",
            module.file
        );
        assert!(
            server_src_root.join(module.file).is_file()
                || economy_src_root.join(module.file).is_file()
                || root.join(module.file).is_file(),
            "COMPILED_RPC_MODULES path {} missing on disk",
            module.file
        );
        for entry in module.rpcs {
            let pair = (entry.service.to_string(), entry.method.to_string());
            assert!(
                compiled_pairs_from_modules.insert(pair.clone()),
                "duplicate RPC {}.{} in COMPILED_RPC_MODULES",
                pair.0,
                pair.1
            );
            let ctx_entry = ctx
                .rpc_registry
                .lookup(entry.service, entry.method)
                .unwrap_or_else(|| {
                    panic!(
                        "assembled ServerContext::rpc_registry missing {}.{} from {}",
                        entry.service, entry.method, module.file
                    )
                });
            let def_entry = expected_registry
                .lookup(entry.service, entry.method)
                .expect("expected_registry lookup");
            assert_eq!(ctx_entry.caller, def_entry.caller);
            assert_eq!(ctx_entry.scene, def_entry.scene);
            assert_eq!(ctx_entry.access, def_entry.access);
        }
    }
    assert_eq!(
        compiled_pairs_from_modules.len(),
        ctx_entries.len(),
        "assembled rpc_registry count mismatch against COMPILED_RPC_MODULES"
    );

    // 3. Service-level bijective reconciliation between assembled RpcRegistry and rpc_service_catalog.json.
    let registered_services: BTreeSet<String> =
        ctx_entries.iter().map(|e| e.service.to_string()).collect();
    let bindable_services: BTreeSet<String> =
        BINDABLE_SERVICES.iter().map(|s| (*s).to_string()).collect();
    let exempt_active: BTreeSet<String> = EXEMPT_UNIMPLEMENTED_ACTIVE_SERVICES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let allowed_non_catalog: BTreeSet<String> = NON_CATALOG_REGISTERED_SERVICES
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    let mut active_catalog_services: BTreeSet<String> = BTreeSet::new();
    let mut catalog_candidates: BTreeSet<(String, String)> = BTreeSet::new();
    for (svc, meta) in catalog_map {
        let surface = meta
            .get("surface_category")
            .and_then(|v| v.as_str())
            .unwrap_or("v24_active");
        if surface != "crucible_legacy_only" {
            active_catalog_services.insert(svc.clone());
        }
        if let Some(cands) = meta
            .get("v24_client_candidate_methods")
            .and_then(|v| v.as_array())
        {
            for cand in cands {
                if let Some(method) = cand.as_str() {
                    catalog_candidates.insert((svc.clone(), method.to_string()));
                }
            }
        }
    }

    let unexpected_missing_active_services: Vec<String> = active_catalog_services
        .iter()
        .filter(|svc| {
            !registered_services.contains(*svc)
                && !bindable_services.contains(*svc)
                && !exempt_active.contains(*svc)
        })
        .cloned()
        .collect();
    assert!(
        unexpected_missing_active_services.is_empty(),
        "v24_active services in rpc_service_catalog.json missing from assembled RpcRegistry: {unexpected_missing_active_services:?}"
    );

    let unexpected_extra_services: Vec<String> = registered_services
        .iter()
        .filter(|svc| !catalog_services.contains(*svc) && !allowed_non_catalog.contains(*svc))
        .cloned()
        .collect();
    assert!(
        unexpected_extra_services.is_empty(),
        "assembled RpcRegistry services missing from rpc_service_catalog.json and non-catalog allowlist: {unexpected_extra_services:?}"
    );

    let stale_non_catalog: Vec<String> = allowed_non_catalog
        .difference(&registered_services)
        .cloned()
        .collect();
    assert!(
        stale_non_catalog.is_empty(),
        "stale entries in NON_CATALOG_REGISTERED_SERVICES no longer in assembled RpcRegistry: {stale_non_catalog:?}"
    );

    let unbacked_bindable: Vec<String> = bindable_services
        .iter()
        .filter(|svc| !registered_services.contains(*svc) && !catalog_services.contains(*svc))
        .cloned()
        .collect();
    assert!(
        unbacked_bindable.is_empty(),
        "BINDABLE_SERVICES entries missing from both RpcRegistry and rpc_service_catalog.json: {unbacked_bindable:?}"
    );

    // 4. Method-level completeness: every cataloged v24_client_candidate_method (outside the
    //    explicit client-local/unimplemented exclusion set) must be present in the assembled
    //    RpcRegistry (or BINDABLE_SERVICES for MachoBindObject/MachoResolveObject).
    let exempt_candidates: BTreeSet<String> = EXEMPT_NON_REGISTERED_CATALOG_CANDIDATES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let mut missing_candidate_methods: Vec<String> = Vec::new();
    for (svc, method) in &catalog_candidates {
        let is_bind_factory = matches!(method.as_str(), "MachoBindObject" | "MachoResolveObject")
            && bindable_services.contains(svc);
        if ctx.rpc_registry.lookup(svc, method).is_some() || is_bind_factory {
            continue;
        }
        let fq = format!("{svc}.{method}");
        if !exempt_candidates.contains(&fq) {
            missing_candidate_methods.push(fq);
        }
    }
    assert!(
        missing_candidate_methods.is_empty(),
        "cataloged v24_client_candidate_methods dropped from assembled RpcRegistry ({}): {missing_candidate_methods:?}",
        missing_candidate_methods.len()
    );

    // 5. Assembled RpcRegistry + BINDABLE_SERVICES must match rpc_negative_matrix_allowlist.json
    //    with zero missing or stale entries.
    let allowlist_path = root.join("crates/eve-testkit/ratchets/rpc_negative_matrix_allowlist.json");
    let allowlist_raw = std::fs::read_to_string(&allowlist_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", allowlist_path.display()));
    let allowlist_json: Value =
        serde_json::from_str(&allowlist_raw).expect("parse rpc_negative_matrix_allowlist.json");
    let allowlist_keys: BTreeSet<String> = allowlist_json
        .get("rpcs")
        .and_then(|v| v.as_object())
        .expect("allowlist.rpcs object")
        .keys()
        .cloned()
        .collect();

    let mut assembled_surface_keys: BTreeSet<String> = compiled_pairs_from_modules
        .iter()
        .map(|(s, m)| format!("{s}.{m}"))
        .collect();
    for svc in &bindable_services {
        assembled_surface_keys.insert(format!("{svc}.MachoBindObject"));
        assembled_surface_keys.insert(format!("{svc}.MachoResolveObject"));
    }

    let missing_from_allowlist: Vec<String> = assembled_surface_keys
        .difference(&allowlist_keys)
        .cloned()
        .collect();
    let stale_in_allowlist: Vec<String> = allowlist_keys
        .difference(&assembled_surface_keys)
        .cloned()
        .collect();
    assert!(
        missing_from_allowlist.is_empty() && stale_in_allowlist.is_empty(),
        "assembled RPC registry drifted from rpc_negative_matrix_allowlist.json: missing={missing_from_allowlist:?}, stale={stale_in_allowlist:?}"
    );

    // 6. Live wire-harness smoke check confirming cataloged registered services
    //    execute while unimplemented cataloged services return explicit UnimplementedRPC.
    let kw = HashMap::new();
    let mut sess = SessionState::new(901_679);
    let ping = crate::common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("authentication", None, "Ping", &[], &kw)
        .await;
    assert!(matches!(ping, PyRep::Integer(ts) if ts > 0));

    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let unimpl_err = crate::common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "abyssal_content_manager",
            None,
            "GenerateAbyssEncounterContent",
            &[],
            &kw,
        )
        .await
        .expect_err("exempt unimplemented catalog service must return UnimplementedRPC");
    assert_eq!(
        unimpl_err.code, ERR_UNIMPLEMENTED,
        "unexpected error code for unimplemented catalog service: {}",
        unimpl_err.code
    );
}
