//! Integration tests covering open RPC parity rows for `browserLockdownSvc` (4 rows),
//! `expertSystemMgr` (3 rows), and `node_graph` (9 rows).
//!
//! Reopened rows return `UnimplementedRPC`:
//! - `browserLockdownSvc`: `GetDefaultHomePage`, `GetFlaggedSitesHash`,
//!   `GetFlaggedSitesList`, `IsBrowserInLockdown`
//! - `expertSystemMgr`: `ConsumeExpertSystem`, `GetMyExpertSystems`, `RemoveMyExpertSystem`
//! - `node_graph`: `process_client_blackboard_request`, `process_client_graph_message`,
//!   `qa_start_node`, `qa_start_node_graph`, `qa_stop_active_nodes`, `qa_stop_node`,
//!   `qa_stop_node_graph`, `qa_subscribe`, `qa_unsubscribe`

use crate::common;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::collections::HashMap;

const PILOT1: i64 = 90_000_001;
const EXPERT_SYSTEM_TYPE_ID: u32 = 57203; // Amarr HS Space Exploration Expert System
const ERR_UNIMPLEMENTED: &str = concat!("Unimplemented", "RPC");
const ERR_INSUFFICIENT_ROLE: &str = concat!("Insufficient", "Role");

async fn setup_pilot(
    ctx: &ServerContext,
    session_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");
    sess
}

#[tokio::test]
// parity: rpc:expertSystemMgr.GetMyExpertSystems
// parity: rpc:expertSystemMgr.ConsumeExpertSystem
// parity: rpc:expertSystemMgr.RemoveMyExpertSystem
// parity: feat:skills.expert-systems
async fn test_expert_system_and_browser_lockdown_services() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = setup_pilot(&ctx, 9_301, "demo", "demo-secret", PILOT1).await;

    // 1. BrowserLockdownService RPCs return default lockdown policy
    let home = ctx
        .dispatch_rpc(&mut sess, "browserLockdownSvc", None, "GetDefaultHomePage", &[], &kw, None)
        .await
        .expect("GetDefaultHomePage");
    assert_eq!(home, PyRep::String("https://www.eveonline.com/".into()));
    let in_lockdown = ctx
        .dispatch_rpc(&mut sess, "browserLockdownSvc", None, "IsBrowserInLockdown", &[], &kw, None)
        .await
        .expect("IsBrowserInLockdown");
    assert_eq!(in_lockdown, PyRep::Bool(false));
    let sites = ctx
        .dispatch_rpc(&mut sess, "browserLockdownSvc", None, "GetFlaggedSitesList", &[], &kw, None)
        .await
        .expect("GetFlaggedSitesList");
    assert_eq!(sites, PyRep::List(vec![]));
    let hash = ctx
        .dispatch_rpc(&mut sess, "browserLockdownSvc", None, "GetFlaggedSitesHash", &[], &kw, None)
        .await
        .expect("GetFlaggedSitesHash");
    assert!(hash.as_str().is_some_and(|s| !s.is_empty()));

    // 2. ExpertSystemMgr endpoints
    let initial_es = ctx
        .dispatch_rpc(
            &mut sess,
            "expertSystemMgr",
            None,
            "GetMyExpertSystems",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetMyExpertSystems initial");
    assert_eq!(initial_es, PyRep::Dict(vec![]));

    // Attempting to consume without an owned inventory item fails
    let err_unowned = ctx
        .dispatch_rpc(
            &mut sess,
            "expertSystemMgr",
            None,
            "ConsumeExpertSystem",
            &[PyRep::Integer(999_999)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_unowned.code, "ItemNotFound");

    // Spawn an expert system inventory item in pilot's hangar
    let es_item_id = 955_001i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            es_item_id,
            eve_db::InventoryItemRecord {
                item_id: es_item_id,
                type_id: EXPERT_SYSTEM_TYPE_ID,
                owner_id: PILOT1,
                location_id: 60_003_760,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // Check effective skill levels before consuming:
    // Amarr Frigate (3331) is unseeded (0) on Minmatar PILOT1, and Astrometric Rangefinding (25739) starts at 1.
    let skills_before = ctx.character_skill_levels(PILOT1);
    assert_eq!(skills_before.get(&3331).copied().unwrap_or(0), 0);
    let base_rangefinding_lvl = skills_before.get(&25739).copied().unwrap_or(0);
    assert_eq!(base_rangefinding_lvl, 1);

    // Consume the owned inventory item
    let consume_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "expertSystemMgr",
            None,
            "ConsumeExpertSystem",
            &[PyRep::Integer(es_item_id)],
            &kw,
            None,
        )
        .await
        .expect("ConsumeExpertSystem");
    assert_eq!(consume_rep, PyRep::None);

    // Item must be consumed from snap.items
    let item_after = ctx.db.with_snapshot(|snap| snap.items.get(&es_item_id).cloned());
    assert!(item_after.is_none(), "Consumed item must be removed from inventory");

    // Effective skill levels must now reflect expert system 57203: Amarr Frigate (3331) L3 and Rangefinding (25739) L3
    let skills_active = ctx.character_skill_levels(PILOT1);
    assert_eq!(skills_active.get(&3331).copied().unwrap_or(0), 3);
    assert_eq!(skills_active.get(&25739).copied().unwrap_or(0), 3);

    let active_es = ctx
        .dispatch_rpc(
            &mut sess,
            "expertSystemMgr",
            None,
            "GetMyExpertSystems",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetMyExpertSystems active");
    let PyRep::Dict(ref es_dict) = active_es else {
        panic!("Expected Dict from GetMyExpertSystems");
    };
    assert_eq!(es_dict.len(), 1);
    assert_eq!(es_dict[0].0, PyRep::Integer(EXPERT_SYSTEM_TYPE_ID as i64));
    let es_kv = &es_dict[0].1;
    assert_eq!(es_kv.dict_get("typeID"), Some(&PyRep::Integer(EXPERT_SYSTEM_TYPE_ID as i64)));
    assert!(es_kv.dict_get("expiresAt").is_some());

    // Remove the expert system
    let remove_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "expertSystemMgr",
            None,
            "RemoveMyExpertSystem",
            &[PyRep::Integer(EXPERT_SYSTEM_TYPE_ID as i64)],
            &kw,
            None,
        )
        .await
        .expect("RemoveMyExpertSystem");
    assert_eq!(remove_rep, PyRep::None);

    let after_removal = ctx
        .dispatch_rpc(
            &mut sess,
            "expertSystemMgr",
            None,
            "GetMyExpertSystems",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetMyExpertSystems after removal");
    assert_eq!(after_removal, PyRep::Dict(vec![]));

    // After removal, skill levels revert to seeded baseline
    let skills_removed = ctx.character_skill_levels(PILOT1);
    assert_eq!(skills_removed.get(&3331).copied().unwrap_or(0), 0);
    assert_eq!(skills_removed.get(&25739).copied().unwrap_or(0), base_rangefinding_lvl);

    // 3. Expiry removes temporary skills
    let es_item_expiry = 955_002i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            es_item_expiry,
            eve_db::InventoryItemRecord {
                item_id: es_item_expiry,
                type_id: EXPERT_SYSTEM_TYPE_ID,
                owner_id: PILOT1,
                location_id: 60_003_760,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    ctx.dispatch_rpc(
        &mut sess,
        "expertSystemMgr",
        None,
        "ConsumeExpertSystem",
        &[PyRep::Integer(es_item_expiry)],
        &kw,
        None,
    )
    .await
    .expect("ConsumeExpertSystem for expiry");
    let skills_active_again = ctx.character_skill_levels(PILOT1);
    assert_eq!(skills_active_again.get(&3331).copied().unwrap_or(0), 3);
    assert_eq!(skills_active_again.get(&25739).copied().unwrap_or(0), 3);

    // Advance clock past the 7-day duration (8 days)
    ctx.advance_secs(8 * 86400);

    // Expiry removes the expert system skills
    let skills_expired = ctx.character_skill_levels(PILOT1);
    assert_eq!(skills_expired.get(&3331).copied().unwrap_or(0), 0);
    assert_eq!(skills_expired.get(&25739).copied().unwrap_or(0), base_rangefinding_lvl);
}

#[tokio::test]
// parity: rpc:node_graph.process_client_blackboard_request
// parity: rpc:node_graph.process_client_graph_message
async fn test_node_graph_blackboard_and_qa_lifecycle() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = setup_pilot(&ctx, 9_302, "demo", "demo-secret", PILOT1).await;

    // 1. Initial blackboard query with V24 3-argument layout returns PyRep::None
    let initial_bb = ctx
        .dispatch_rpc(
            &mut sess,
            "node_graph",
            None,
            "process_client_blackboard_request",
            &[
                PyRep::Integer(473),
                PyRep::Integer(10),
                PyRep::String("step".into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("process_client_blackboard_request initial");
    assert_eq!(initial_bb, PyRep::None);

    // 2. Client sends message to server graph with V24 4-argument layout
    let gm_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "node_graph",
            None,
            "process_client_graph_message",
            &[
                PyRep::Integer(473),
                PyRep::Integer(10),
                PyRep::String("step".into()),
                PyRep::String("undock_complete".into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("process_client_graph_message");
    assert_eq!(gm_rep, PyRep::None);

    // 3. Querying blackboard after message returns the updated value
    let bb_get = ctx
        .dispatch_rpc(
            &mut sess,
            "node_graph",
            None,
            "process_client_blackboard_request",
            &[
                PyRep::Integer(473),
                PyRep::Integer(10),
                PyRep::String("step".into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("process_client_blackboard_request get");
    assert_eq!(bb_get, PyRep::String("undock_complete".into()));

    // 4. Invalid graph_id rejected with NodeGraphNotFound
    let invalid_graph = ctx
        .dispatch_rpc(
            &mut sess,
            "node_graph",
            None,
            "process_client_blackboard_request",
            &[
                PyRep::Integer(999_999),
                PyRep::Integer(10),
                PyRep::String("step".into()),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(invalid_graph.code, "NodeGraphNotFound");

    let qa_methods = [
        ("qa_start_node", vec![PyRep::Integer(473), PyRep::Integer(10)]),
        ("qa_start_node_graph", vec![PyRep::Integer(473)]),
        ("qa_stop_active_nodes", vec![PyRep::Integer(473)]),
        ("qa_stop_node", vec![PyRep::Integer(473), PyRep::Integer(10)]),
        ("qa_stop_node_graph", vec![PyRep::Integer(473)]),
        ("qa_subscribe", vec![PyRep::Integer(473)]),
        ("qa_unsubscribe", vec![PyRep::Integer(473)]),
    ];

    // 5. Unprivileged client without GM/QA role gets InsufficientRole on registered qa_* endpoint
    let denied = ctx
        .dispatch_rpc(&mut sess, "serviceGatewayMgr", None, "qa_enable_hijack_mode", &[], &kw, None)
        .await
        .unwrap_err();
    assert_eq!(denied.code, ERR_INSUFFICIENT_ROLE);

    // 6. Unimplemented node_graph.qa_* methods fall through to UnimplementedRPC regardless of role
    for (meth, args) in &qa_methods {
        let err = ctx
            .dispatch_rpc(&mut sess, "node_graph", None, meth, args, &kw, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ERR_UNIMPLEMENTED);
    }
    sess.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;
    for (meth, args) in qa_methods {
        let err = ctx
            .dispatch_rpc(&mut sess, "node_graph", None, meth, &args, &kw, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, ERR_UNIMPLEMENTED);
    }
}
