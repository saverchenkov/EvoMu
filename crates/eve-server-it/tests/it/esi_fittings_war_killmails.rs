//! `esi_fittings_war_killmails` — `ESI-4`/`ESI-3` closure tests for the saved-fitting write
//! endpoints (`POST /characters/{character_id}/fittings`, `DELETE
//! /characters/{character_id}/fittings/{fitting_id}`) and the public `GET /wars/{war_id}/killmails`
//! list. Every response is validated against `OpenApiSpec::pinned()` (status, required headers,
//! body schema); values come from the real SDE and from `WorldRepository` state, and the fitting
//! writes are read back through the client's own `charFittingMgr.GetFittings` RPC.

use eve_db::{
    CorporationRecord, InventoryFlag, IskCents, KillmailRecord, SavedFittingRecord, WarRecord,
};
use eve_proto::PyRep;
use eve_esi::esi::sample_routes::compute_killmail_hash;
use eve_esi::esi::{EsiHttpRequest, EsiHttpResponse, EsiRouter, OpenApiSpec};
use eve_server::router::ServerContext;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const PKCE_VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const PKCE_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const PILOT: i64 = 90_000_001;
const OTHER_PILOT: i64 = 90_000_002;

fn token_with_scopes(ctx: &ServerContext, character_id: i64, scopes: &[&str]) -> String {
    let _: Result<(), ()> = ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&character_id) {
            ch.user_id = 1;
        }
        Ok(())
    });
    let now = ctx.now_unix();
    let code = ctx
        .db
        .authorize_pkce(
            "demo",
            "demo-secret",
            character_id,
            "evomu-esi-fittings-wars",
            "https://localhost/callback",
            scopes.iter().map(|s| s.to_string()).collect(),
            PKCE_CHALLENGE,
            "S256",
            now,
        )
        .expect("authorize_pkce");
    ctx.db
        .exchange_pkce_code(&code, "evomu-esi-fittings-wars", PKCE_VERIFIER, now)
        .expect("exchange_pkce_code")
        .access_token
}

/// Sends `req`, asserts the exact status, validates status/headers/body against the pinned
/// OpenAPI document and returns the raw response.
fn send(router: &EsiRouter, req: &EsiHttpRequest, status: u16) -> EsiHttpResponse {
    let resp = router.handle_request(req);
    assert_eq!(
        resp.status_code,
        status,
        "{} {} -> {}",
        req.method,
        req.raw_target,
        String::from_utf8_lossy(&resp.body)
    );
    let path = req.raw_target.split('?').next().unwrap_or(&req.raw_target);
    OpenApiSpec::pinned()
        .validate_response(
            &req.method,
            path,
            resp.status_code,
            &resp.headers,
            &resp.body,
        )
        .unwrap_or_else(|e| panic!("pinned OpenAPI validation {} {}: {e}", req.method, path));
    resp
}

/// Error-model check: pinned `Error` schema body `{"error": <msg>, "status": <code>}`.
fn assert_error(resp: &EsiHttpResponse, status: u16, needle: &str) {
    let body = resp.json().expect("error JSON");
    assert_eq!(body["status"], json!(status));
    let msg = body["error"].as_str().expect("error message");
    assert!(
        msg.contains(needle),
        "error {msg:?} must contain {needle:?}"
    );
}

fn fitting_body(name: &str, ship: u32, items: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "name": name,
        "description": "ESI write test",
        "ship_type_id": ship,
        "items": items,
    }))
    .unwrap()
}

/// Entries of the client's `charFittingMgr.GetFittings` `{fittingID: KeyVal}` dict as
/// `(fittingID, name, shipTypeID, [(typeID, flag, qty)])`.
async fn client_fittings(ctx: &ServerContext) -> Vec<(i64, String, i64, Vec<(i64, i64, i64)>)> {
    let mut sess = eve_machonet::SessionState::new(91_001);
    sess.user_id = Some(1);
    sess.character_id = Some(PILOT);
    let rep = ctx
        .dispatch_rpc(
            &mut sess,
            "charFittingMgr",
            None,
            "GetFittings",
            &[],
            &HashMap::new(),
            None,
        )
        .await
        .expect("charFittingMgr.GetFittings");
    let PyRep::Dict(entries) = rep else {
        panic!("GetFittings must return a Dict {{fittingID: KeyVal}}, got {rep:?}")
    };
    entries
        .into_iter()
        .map(|(k, kv)| {
            let fid = k.as_i64().expect("fittingID key");
            assert_eq!(kv.dict_get("fittingID").and_then(|v| v.as_i64()), Some(fid));
            let items = match kv.dict_get("fitData") {
                Some(PyRep::List(v)) => v
                    .iter()
                    .map(|t| match t {
                        PyRep::Tuple(x) => (
                            x[0].as_i64().unwrap(),
                            x[1].as_i64().unwrap(),
                            x[2].as_i64().unwrap(),
                        ),
                        other => panic!("fit item {other:?}"),
                    })
                    .collect(),
                other => panic!("fitData {other:?}"),
            };
            (
                fid,
                kv.dict_get("name").and_then(|v| v.as_str()).unwrap().to_string(),
                kv.dict_get("shipTypeID").and_then(|v| v.as_i64()).unwrap(),
                items,
            )
        })
        .collect()
}

fn drain_fittings_updated(ctx: &ServerContext) -> Vec<PyRep> {
    ctx.drain_notifications_for_char(PILOT)
        .into_iter()
        .filter(|n| n.event == "OnFittingsUpdated")
        .map(|n| {
            assert_eq!(n.args.len(), 1, "OnFittingsUpdated must take 1 arg");
            n.args.into_iter().next().unwrap()
        })
        .collect()
}

#[tokio::test]
async fn test_esi_fittings_post_and_delete_scopes_errors_and_client_state() {
    // parity: esi:POST /characters/{character_id}/fittings, esi:DELETE /characters/{character_id}/fittings/{fitting_id}, feat:esi.fittings.write
    eve_testkit::attest(&[
        "esi:POST /characters/{character_id}/fittings",
        "esi:DELETE /characters/{character_id}/fittings/{fitting_id}",
        "feat:esi.fittings.write",
    ]);
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let router = EsiRouter::new(Arc::clone(&ctx));
    let spec = OpenApiSpec::pinned();
    let now = ctx.now_unix();
    const SCOPE: &str = "esi-fittings.write_fittings.v1";
    for (method, raw) in [
        ("POST", "/v2/characters/90000001/fittings/"),
        ("DELETE", "/v1/characters/90000001/fittings/1/"),
    ] {
        let op = spec
            .match_operation(method, raw)
            .expect("pinned op")
            .operation;
        assert_eq!(
            op.required_scopes,
            vec![SCOPE.to_string()],
            "{method} scope"
        );
    }

    // Real SDE values: Rifter hull (category 6) and an SDE module (category 7).
    let rifter = &ctx.sde.types[&587];
    assert_eq!((rifter.name.as_str(), rifter.category_id), ("Rifter", 6));
    let module = &ctx.sde.types[&440];
    assert_eq!(module.category_id, 7, "type 440 is a module in the SDE");
    let unknown_type = ctx.sde.types.keys().max().copied().unwrap() + 1;

    ctx.db
        .acquire_online_lock(1, 91_001, Some(PILOT), true, now)
        .expect("online lock");
    let write = token_with_scopes(&ctx, PILOT, &[SCOPE]);
    let read_only = token_with_scopes(&ctx, PILOT, &["esi-fittings.read_fittings.v1"]);
    let other_char = token_with_scopes(&ctx, OTHER_PILOT, &[SCOPE]);
    let post_url = "/v2/characters/90000001/fittings/";
    let good_items = json!([
        { "type_id": 440, "flag": "MedSlot0", "quantity": 1 },
        { "type_id": 440, "flag": "Invalid", "quantity": 1 },
        { "type_id": 440, "flag": "ServiceSlot3", "quantity": 1 },
    ]);
    let post = |tok: Option<&str>, body: Vec<u8>| {
        let r = EsiHttpRequest::new("POST", post_url).with_body(body);
        match tok {
            Some(t) => r.with_bearer_token(t),
            None => r,
        }
    };

    // SSO scope enforcement + error model: 401 without token, 403 missing scope / wrong pilot.
    let r = send(
        &router,
        &post(None, fitting_body("A", 587, good_items.clone())),
        401,
    );
    assert_error(&r, 401, "Bearer token is required");
    let r = send(
        &router,
        &post(Some(&read_only), fitting_body("A", 587, good_items.clone())),
        403,
    );
    assert_error(&r, 403, SCOPE);
    let r = send(
        &router,
        &post(
            Some(&other_char),
            fitting_body("A", 587, good_items.clone()),
        ),
        403,
    );
    assert_error(&r, 403, "not authorized for character_id 90000001");

    // Request-schema validation (pinned constraints) -> 400 with the Error body.
    let long_name = "N".repeat(51);
    for (body, needle) in [
        (fitting_body("", 587, good_items.clone()), "1..=50"),
        (fitting_body(&long_name, 587, good_items.clone()), "1..=50"),
        (fitting_body("A", 587, json!([])), "1..=512"),
        (
            fitting_body("A", unknown_type, good_items.clone()),
            "Unknown ship_type_id",
        ),
        (
            fitting_body(
                "A",
                587,
                json!([{ "type_id": unknown_type, "flag": "Cargo", "quantity": 1 }]),
            ),
            "Unknown item type_id",
        ),
        (
            fitting_body(
                "A",
                587,
                json!([{ "type_id": 440, "flag": "BogusSlot", "quantity": 1 }]),
            ),
            "Invalid fitting item flag 'BogusSlot'",
        ),
        (
            fitting_body(
                "A",
                587,
                json!([{ "type_id": 440, "flag": "Invalid", "quantity": 1 }]),
            ),
            "no items left",
        ),
        (b"{not json".to_vec(), "Invalid fitting JSON body"),
    ] {
        let r = send(&router, &post(Some(&write), body), 400);
        assert_error(&r, 400, needle);
    }
    assert!(
        client_fittings(&ctx).await.is_empty(),
        "rejected POSTs must not persist"
    );
    assert!(drain_fittings_updated(&ctx).is_empty());

    // 201 Created: pinned body/header schema, private no-store caching, Invalid entry discarded.
    let created = send(
        &router,
        &post(Some(&write), fitting_body("ESI Rifter", 587, good_items)),
        201,
    );
    assert_eq!(created.header("Cache-Control"), Some("private, max-age=0"));
    assert!(created.header("ETag").is_some_and(|e| e.starts_with('"')));
    assert_eq!(created.header("Expires"), created.header("Last-Modified"));
    let fit_id = created.json().unwrap()["fitting_id"]
        .as_i64()
        .expect("fitting_id");
    let updated_on_post = drain_fittings_updated(&ctx);
    assert_eq!(updated_on_post.len(), 1, "ESI write notifies the logged-in client");
    assert_eq!(updated_on_post[0].dict_get("fittingID"), Some(&PyRep::Integer(fit_id)));
    assert_eq!(updated_on_post[0].dict_get("ownerID"), Some(&PyRep::Integer(PILOT)));
    assert_eq!(updated_on_post[0].dict_get("shipTypeID"), Some(&PyRep::Integer(587)));
    assert!(matches!(updated_on_post[0].dict_get("fitData"), Some(PyRep::List(items)) if items.len() == 2));

    // Same game state the client sees: charFittingMgr.GetFittings returns the ESI fitting with
    // V24 invFlag numbers (MedSlot0 = 19, ServiceSlot3 = 167) and no 'Invalid' entry.
    let fits = client_fittings(&ctx).await;
    assert_eq!(fits.len(), 1);
    assert_eq!(fits[0].0, fit_id);
    assert_eq!((fits[0].1.as_str(), fits[0].2), ("ESI Rifter", 587));
    assert_eq!(
        fits[0].3,
        vec![
            (440, InventoryFlag::MedSlot0 as i64, 1),
            (440, InventoryFlag::ServiceSlot3 as i64, 1)
        ]
    );
    assert_eq!(
        (
            InventoryFlag::MedSlot0 as i64,
            InventoryFlag::ServiceSlot3 as i64
        ),
        (19, 167)
    );

    // A fitting owned by another pilot in WorldRepository.
    let foreign_fit = 9_100_777;
    ctx.db.with_mut_snapshot(|snap| {
        snap.saved_fittings.insert(
            foreign_fit,
            SavedFittingRecord {
                fitting_id: foreign_fit,
                owner_id: OTHER_PILOT,
                name: "Not yours".into(),
                ship_type_id: 587,
                description: String::new(),
                items: vec![(440, InventoryFlag::MedSlot0, 1)],
            },
        );
    });
    let del = |tok: Option<&str>, fid: i64| {
        let r = EsiHttpRequest::new("DELETE", format!("/v1/characters/90000001/fittings/{fid}/"));
        match tok {
            Some(t) => r.with_bearer_token(t),
            None => r,
        }
    };
    assert_error(
        &send(&router, &del(None, fit_id), 401),
        401,
        "Bearer token is required",
    );
    assert_error(
        &send(&router, &del(Some(&read_only), fit_id), 403),
        403,
        SCOPE,
    );
    assert_error(
        &send(&router, &del(Some(&write), foreign_fit), 403),
        403,
        "is not owned by character 90000001",
    );
    assert!(ctx
        .db
        .with_snapshot(|s| s.saved_fittings.contains_key(&foreign_fit)));

    // 204 No Content (pinned: empty body, Cache-Control/ETag/Last-Modified) and removal is
    // visible to the client RPC; a second delete is a 404 Error.
    let gone = send(&router, &del(Some(&write), fit_id), 204);
    assert!(gone.body.is_empty());
    assert_eq!(gone.header("Cache-Control"), Some("private, max-age=0"));
    assert_eq!(drain_fittings_updated(&ctx), vec![PyRep::None]);
    assert!(client_fittings(&ctx).await.is_empty());
    assert_error(
        &send(&router, &del(Some(&write), fit_id), 404),
        404,
        &format!("Fitting {fit_id} not found"),
    );
}

#[tokio::test]
async fn test_esi_war_killmails_pagination_caching_and_world_state() {
    // parity: esi:GET /wars/{war_id}/killmails, feat:esi.wars.killmails
    eve_testkit::attest(&[
        "esi:GET /wars/{war_id}/killmails",
        "feat:esi.wars.killmails",
    ]);
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let router = EsiRouter::new(Arc::clone(&ctx));
    let op = OpenApiSpec::pinned()
        .match_operation("GET", "/v1/wars/1/killmails/")
        .expect("pinned op")
        .operation;
    assert!(
        op.required_scopes.is_empty(),
        "war killmails is a public endpoint"
    );
    // Deterministic virtual time; the war started 10,000 s ago and is still running.
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(
        1_800_000_000,
    )));
    let started = ctx.now_unix() - 10_000;
    let (aggr, def, bystander) = (98_100_001_i64, 98_100_002_i64, 98_100_003_i64);
    let rifter = 587u32;
    assert_eq!(ctx.sde.types[&rifter].name, "Rifter");
    let jita = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.name == "Jita")
        .expect("Jita in SDE")
        .solar_system_id;
    let kill = |kill_id: i64, victim: i64, attacker: i64| KillmailRecord {
        kill_id,
        victim_character_id: victim,
        attacker_character_id: attacker,
        solar_system_id: jita,
        ship_type_id: rifter,
        total_value_isk: 1_000_000.0,
        ..Default::default()
    };
    ctx.db.with_mut_snapshot(|snap| {
        for (pilot, corp) in [(PILOT, aggr), (OTHER_PILOT, def)] {
            if let Some(ch) = snap.characters.get_mut(&pilot) {
                ch.corporation_id = corp;
                ch.alliance_id = None;
            }
            snap.corporations.insert(
                corp,
                { let mut __corp = CorporationRecord::default();
                    __corp.corporation_id = corp;
                    __corp.name = format!("War Corp {corp}");
                    __corp.ticker = format!("W{}", corp % 1000);
                    __corp.ceo_id = pilot;
                    __corp.members = HashSet::from([pilot]);
                    __corp.set_division_balance(1, IskCents::from_isk(1_000));
                    __corp },
            );
        }
        snap.wars.insert(
            7001,
            WarRecord {
                war_id: 7001,
                aggressor_corp_id: aggr,
                defender_corp_id: def,
                mutual: false,
                // Declared 24h before `started` so the combat window (`started_unix + 86_400`) began at `started`.
                started_unix: started - 86_400,
                active: true,
            },
        );
        // 1,001 war kills in both directions (pages of 1,000), each stamped by the production
        // `record_killmail` with its kill time and both pilots' kill-time corporations.
        for i in 0..1_001_i64 {
            let (victim, attacker) = if i % 2 == 0 {
                (OTHER_PILOT, PILOT)
            } else {
                (PILOT, OTHER_PILOT)
            };
            snap.record_killmail(
                kill(5_000_000 + i, victim, attacker),
                started + 1 + i as u64,
            );
        }
        // Two kills involving a corporation outside the war.
        for (kid, victim, attacker) in [
            (6_000_000, 95_000_001, PILOT),
            (6_000_001, OTHER_PILOT, 95_000_002),
        ] {
            let mut km = kill(kid, victim, attacker);
            if victim == 95_000_001 {
                km.victim_corp_id = bystander;
            } else {
                km.attacker_corp_id = bystander;
            }
            snap.record_killmail(km, started + 50);
        }
    });
    ctx.db.with_snapshot(|snap| {
        let km = &snap.killmails[&5_000_000];
        assert_eq!(
            (km.killed_unix, km.victim_corp_id, km.attacker_corp_id),
            (started + 1, def, aggr)
        );
    });

    // Page 1: 1,000 newest war kills, X-Pages = 2, public 3600 s cache window.
    let p1 = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7001/killmails/"),
        200,
    );
    assert_eq!(p1.header("X-Pages"), Some("2"));
    assert_eq!(p1.header("Cache-Control"), Some("public, max-age=3600"));
    let body1 = p1.json().unwrap();
    let rows1 = body1.as_array().unwrap();
    assert_eq!(rows1.len(), 1_000);
    assert_eq!(rows1[0]["killmail_id"], json!(5_001_000));
    assert_eq!(
        rows1[0]["killmail_hash"],
        json!(compute_killmail_hash(5_001_000, OTHER_PILOT, PILOT, rifter))
    );
    assert_eq!(rows1[999]["killmail_id"], json!(5_000_001));
    assert_eq!(
        rows1[999]["killmail_hash"],
        json!(compute_killmail_hash(5_000_001, PILOT, OTHER_PILOT, rifter))
    );
    let ids: HashSet<i64> = rows1
        .iter()
        .map(|r| r["killmail_id"].as_i64().unwrap())
        .collect();
    assert!(
        !ids.contains(&6_000_000) && !ids.contains(&6_000_001),
        "non-war kills excluded"
    );

    // Expires = Last-Modified + 3600 s (exact HTTP-date of the virtual clock).
    let now = ctx.now_unix();
    assert_eq!(
        p1.header("Last-Modified").unwrap(),
        eve_esi::esi::format_http_date(now)
    );
    assert_eq!(
        p1.header("Expires").unwrap(),
        eve_esi::esi::format_http_date(now + 3600)
    );

    // Page 2: the single oldest kill; page 3 is a 404 Error; malformed page is a 400 Error.
    let p2 = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7001/killmails/?page=2"),
        200,
    );
    assert_eq!(p2.header("X-Pages"), Some("2"));
    assert_eq!(
        p2.json().unwrap(),
        json!([{
            "killmail_id": 5_000_000,
            "killmail_hash": compute_killmail_hash(5_000_000, OTHER_PILOT, PILOT, rifter),
        }])
    );
    let r = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7001/killmails/?page=3"),
        404,
    );
    assert_error(&r, 404, "Requested page 3 exceeds total pages 2");
    let r = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7001/killmails/?page=0"),
        400,
    );
    assert_error(&r, 400, "Invalid page parameter '0'");
    let r = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/424242/killmails/"),
        404,
    );
    assert_error(&r, 404, "War 424242 not found");

    // Conditional GET: matching ETag -> 304 with empty body; the ETag changes after a new war
    // kill lands in WorldRepository.
    let etag = p1.header("ETag").unwrap().to_string();
    let r304 = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7001/killmails/").with_header("If-None-Match", &etag),
        304,
    );
    assert!(r304.body.is_empty());
    assert_eq!(r304.header("ETag"), Some(etag.as_str()));
    let now = ctx.now_unix();
    ctx.db
        .with_mut_snapshot(|snap| snap.record_killmail(kill(5_002_000, PILOT, OTHER_PILOT), now));
    let fresh = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7001/killmails/").with_header("If-None-Match", &etag),
        200,
    );
    assert_ne!(fresh.header("ETag"), Some(etag.as_str()));
    assert_eq!(fresh.json().unwrap()[0]["killmail_id"], json!(5_002_000));

    // War 7002: finished war window, an alliance ally (lifecycle meta) and a corporation ally
    // (runtime ally state) on the defender's side, and kill-time affiliations.
    let (aggr2, def2, ally_corp, ally_alliance, ally_corp2, outsider) = (
        98_200_001_i64,
        98_200_002_i64,
        98_200_005_i64,
        99_200_009_i64,
        98_200_004_i64,
        98_200_003_i64,
    );
    let (s2, f2) = (now - 5_000, now - 1_000);
    let affil = |km: &mut KillmailRecord, v: (i64, Option<i64>), a: (i64, Option<i64>)| {
        (km.victim_corp_id, km.victim_alliance_id) = v;
        (km.attacker_corp_id, km.attacker_alliance_id) = a;
    };
    ctx.db.with_mut_snapshot(|snap| {
        snap.wars.insert(
            7002,
            WarRecord {
                war_id: 7002,
                aggressor_corp_id: aggr2,
                defender_corp_id: def2,
                mutual: false,
                started_unix: s2,
                active: false,
            },
        );
        snap.war_lifecycle_meta.insert(
            7002,
            eve_db::WarLifecycleMeta {
                started_unix: Some(s2),
                finished_unix: Some(f2),
                allies: vec![eve_db::WarAllyRecord {
                    corporation_id: None,
                    alliance_id: Some(ally_alliance),
                }],
                ..Default::default()
            },
        );
        // (kill id, time, victim corp/alliance, attacker corp/alliance) for pilots that are not
        // characters on this server, so the explicit kill-time affiliation is what counts.
        let none = None;
        for (kid, t, v, a) in [
            (7_100_001, s2 - 1, (def2, none), (aggr2, none)), // before war start
            (7_100_002, s2, (def2, none), (aggr2, none)),     // at start
            (
                7_100_003,
                s2 + 10,
                (ally_corp, Some(ally_alliance)),
                (aggr2, none),
            ), // alliance ally victim
            (7_100_004, s2 + 20, (aggr2, none), (ally_corp2, none)), // runtime corp ally attacker
            (7_100_005, f2 + 1, (def2, none), (aggr2, none)), // after war finished
            (7_100_006, f2, (def2, none), (aggr2, none)),     // at finish
            (7_100_007, s2 + 30, (outsider, none), (aggr2, none)), // not a war party
        ] {
            let mut km = kill(kid, 96_000_000 + kid, 97_000_000 + kid);
            affil(&mut km, v, a);
            snap.record_killmail(km, t);
        }
        // Real pilot OTHER_PILOT: killed while in def2 (counts even after leaving), then killed
        // while in an outside corp (never counts, even after joining def2).
        snap.characters
            .get_mut(&OTHER_PILOT)
            .unwrap()
            .corporation_id = def2;
        let mut km = kill(7_100_008, OTHER_PILOT, 97_100_008);
        affil(&mut km, (0, None), (aggr2, None));
        snap.record_killmail(km, s2 + 40);
        snap.characters
            .get_mut(&OTHER_PILOT)
            .unwrap()
            .corporation_id = outsider;
        let mut km = kill(7_100_009, OTHER_PILOT, 97_100_009);
        affil(&mut km, (0, None), (aggr2, None));
        snap.record_killmail(km, s2 + 50);
        snap.characters
            .get_mut(&OTHER_PILOT)
            .unwrap()
            .corporation_id = def2;
        assert_eq!(snap.killmails[&7_100_008].victim_corp_id, def2);
        assert_eq!(snap.killmails[&7_100_009].victim_corp_id, outsider);
    });
    ctx.esi_state
        .war_allies
        .write()
        .unwrap()
        .insert(7002, vec![json!({ "corporation_id": ally_corp2 })]);
    let w2 = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7002/killmails/"),
        200,
    );
    let ids2: Vec<i64> = w2
        .json()
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["killmail_id"].as_i64().unwrap())
        .collect();
    assert_eq!(
        ids2,
        vec![7_100_008, 7_100_006, 7_100_004, 7_100_003, 7_100_002]
    );
    assert_eq!(w2.header("X-Pages"), Some("1"));
    // War 7001 is unaffected by OTHER_PILOT's later corp moves (kills keep kill-time corps).
    let again = send(
        &router,
        &EsiHttpRequest::new("GET", "/v1/wars/7001/killmails/?page=2"),
        200,
    );
    assert_eq!(again.json().unwrap().as_array().unwrap().len(), 2);
}
