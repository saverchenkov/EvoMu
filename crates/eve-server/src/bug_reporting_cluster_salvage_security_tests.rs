//! Regression tests for Round-7 TB security & mechanics fixes:
//! `#435`, `#436` (`#439`, `#440`, `#442` live in their owning layer test modules).

use std::collections::HashMap;

use eve_machonet::SessionState;
use eve_proto::PyRep;
use uuid::Uuid;

use crate::bug_reporting::{
    handle_bugs_http_request, BugIncidentBundle, MAX_BUG_ISSUE_BODY_BYTES,
};
use crate::router::context::ServerContext;

#[tokio::test]
async fn bug_reporting_blocks_unauth_session_recon_and_caps_disk_growth_435() {
    let ctx = ServerContext::new();
    let temp_dir = std::env::temp_dir().join(format!("evomu_r7_p1b_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).expect("create temp queue dir");
    ctx.bug_reporting.set_queue_dir_override(Some(temp_dir.clone()));
    ctx.bug_reporting.set_storage_limits(3, 64 * 1024);

    let (victim_uid, victim_cid, victim_ship, _sys_id) = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.values().next().expect("seeded character");
        (ch.user_id, ch.character_id, ch.active_ship_id, ch.solar_system_id)
    });
    let victim_sid: u64 = 88_001;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&victim_cid) {
            ch.station_id = None;
            ch.structure_id = None;
        }
        snap.item_positions
            .insert(victim_ship, [12_345.0, -67_890.0, 54_321.0]);
    });
    let _ = ctx.db.acquire_online_lock(
        victim_uid,
        victim_sid,
        Some(victim_cid),
        false,
        ctx.now_unix(),
    );
    ctx.flight_recorder.record(
        victim_sid,
        "beyonce",
        None,
        "CmdWarpToStuff",
        &[PyRep::Integer(50_000_001)],
        &HashMap::new(),
        std::time::Duration::from_millis(5),
        "Ok",
    );

    // 1. Unauthenticated POST /bugs/api/issue spoofing victim's originalReporterId & Session Info
    // must NOT snapshot victim's live coordinates, session ID, character ID, or FlightRecorder.
    let spoofed_payload = serde_json::json!({
        "categoryID": "Gameplay",
        "summary": "Unauth recon probe",
        "description": format!("Details\n\nSession Info:\nCharacter: SecretVictim ({victim_cid})"),
        "originalReporterId": victim_uid
    });
    let spoof_resp = handle_bugs_http_request(
        &ctx,
        "POST",
        "/bugs/api/issue",
        &HashMap::new(),
        spoofed_payload.to_string().as_bytes(),
    );
    assert_eq!(spoof_resp.status_code, 201);
    let key_json: serde_json::Value =
        serde_json::from_slice(&spoof_resp.body).expect("parse bug key");
    let spoof_key = key_json["key"].as_str().expect("report key");
    let spoof_path = ctx
        .bug_reporting
        .lookup_report_path(spoof_key)
        .expect("report path");
    let saved_bundle: BugIncidentBundle =
        serde_json::from_str(&std::fs::read_to_string(&spoof_path).unwrap()).unwrap();
    assert_eq!(saved_bundle.session.session_id, 0);
    assert_eq!(saved_bundle.session.user_id, None);
    assert_eq!(saved_bundle.session.character_id, None);
    assert!(saved_bundle.session.coordinates.is_none());
    assert!(saved_bundle.flight_recorder.is_empty());

    // 2. Oversized request body must be rejected with 413 Payload Too Large.
    let huge = vec![b'a'; MAX_BUG_ISSUE_BODY_BYTES + 64];
    let too_large =
        handle_bugs_http_request(&ctx, "POST", "/bugs/api/issue", &HashMap::new(), &huge);
    assert_eq!(too_large.status_code, 413);

    // 3. Storing more reports than max_reports (3) evicts oldest bundles and bounds report_paths.
    for i in 0..5 {
        let p = serde_json::json!({
            "categoryID": "Gameplay",
            "summary": format!("Report #{i}"),
            "description": "Routine bug report"
        });
        let r = handle_bugs_http_request(
            &ctx,
            "POST",
            "/bugs/api/issue",
            &HashMap::new(),
            p.to_string().as_bytes(),
        );
        assert_eq!(r.status_code, 201);
    }
    assert!(ctx.bug_reporting.stored_report_count() <= 3);
    let json_count = std::fs::read_dir(&temp_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .count();
    assert!(json_count <= 3);
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn photo_upload_requires_auth_caps_size_and_avoids_duplication_436() {
    let ctx = ServerContext::new();
    let (uid, cid) = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.values().next().expect("seeded character");
        (ch.user_id, ch.character_id)
    });

    // 1. Authenticated session without selected character cannot fall back to 140000001 on 1-arg Upload.
    let mut no_char_sess = SessionState::new(101);
    no_char_sess.user_id = Some(uid);
    no_char_sess.character_id = None;
    let unauth_char_res = ctx
        .dispatch_rpc(
            &mut no_char_sess,
            "photoUploadSvc", // rpc-lint: allow legacy Crucible / parity ledger service feat:character.portrait-upload
            None,
            "Upload",
            &[PyRep::Bytes(vec![0xff, 0xd8, 0xff, 0xe0])],
            &HashMap::new(),
            None,
        )
        .await;
    assert!(unauth_char_res.is_err());

    // 2. Oversized portrait (> 512 KiB) must be rejected with PortraitTooLarge.
    let mut sess = SessionState::new(102);
    sess.user_id = Some(uid);
    sess.character_id = Some(cid);
    let oversized = vec![0xab; 512 * 1024 + 1];
    let big_res = ctx
        .dispatch_rpc(
            &mut sess,
            "photoUploadSvc", // rpc-lint: allow legacy Crucible / parity ledger service feat:character.portrait-upload
            None,
            "Upload",
            &[PyRep::Integer(cid), PyRep::Bytes(oversized)],
            &HashMap::new(),
            None,
        )
        .await;
    assert_eq!(big_res.unwrap_err().code, "PortraitTooLarge");

    // 3. Valid portrait upload stores ONLY canonical `portrait:{cid}` and no size-duplicated copies.
    let ok_res = ctx
        .dispatch_rpc(
            &mut sess,
            "photoUploadSvc", // rpc-lint: allow legacy Crucible / parity ledger service feat:character.portrait-upload
            None,
            "Upload",
            &[PyRep::Integer(cid), PyRep::Bytes(vec![0xff, 0xd8, 0xff, 0xe0])],
            &HashMap::new(),
            None,
        )
        .await
        .expect("upload ok");
    assert_eq!(ok_res, PyRep::Bool(true));

    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.cluster_and_runtime.portraits.get(&cid.to_string()),
            Some(&"ffd8ffe0".to_string())
        );
        for sz in [32, 64, 128, 256, 512, 1024] {
            assert!(!snap
                .cluster_and_runtime
                .portraits
                .contains_key(&format!("{cid}:{sz}")));
        }
    });
}
