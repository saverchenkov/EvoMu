//! Deep branch-coverage and mutation-killing unit tests for `bug_reporting`
//! (`sp6_lifecycle` and `cluster_tick` deep tests live in
//! `crate::sp6_lifecycle::cluster_tick_deep_extra_unit_tests::relocated_sp6_lifecycle_deep_tests`).

#![forbid(unsafe_code)]

use crate::bug_reporting::{
    build_client_global_config, extract_text_files_from_zip, handle_bugs_http_request,
    BugIncidentBundle, BugReportingRuntime,
};
use crate::router::ServerContext;
use eve_db::{ServerClock, VirtualServerClock, WorldRepository};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use uuid::Uuid;

fn fast_test_context(base_unix: u64) -> (Arc<ServerContext>, Arc<VirtualServerClock>) {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    let sde = Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(base_unix));
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(sde, db);
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    (Arc::new(ctx), clock)
}

fn make_stored_and_deflated_zip(stored_name: &str, stored_data: &[u8], defl_name: &str, defl_data: &[u8]) -> Vec<u8> {
    let mut zip = Vec::new();
    let mut cd = Vec::new();
    let compressed = miniz_oxide::deflate::compress_to_vec(defl_data, 6);

    for (name, data, raw_len, method) in [
        (stored_name.as_bytes(), stored_data, stored_data.len(), 0u16),
        (defl_name.as_bytes(), compressed.as_slice(), defl_data.len(), 8u16),
        (b"unsupported.txt".as_slice(), b"abc".as_slice(), 3usize, 99u16),
    ] {
        let local_off = zip.len() as u32;
        zip.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&[0u8; 8]);
        zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(raw_len as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&[0u8; 8]);
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(raw_len as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&[0u8; 8]);
        cd.extend_from_slice(&local_off.to_le_bytes());
        cd.extend_from_slice(name);
    }

    let cd_off = zip.len() as u32;
    let cd_size = cd.len() as u32;
    zip.extend_from_slice(&cd);
    zip.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&3u16.to_le_bytes());
    zip.extend_from_slice(&3u16.to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}

#[tokio::test]
async fn bug_reporting_http_zip_multipart_and_incident_edge_cases() {
    let tmp_dir = std::env::temp_dir().join(format!("evomu_bug_deep_{}", Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    let (ctx, _) = fast_test_context(1_800_000_000);
    ctx.bug_reporting.set_queue_dir_override(Some(tmp_dir.clone()));

    // Global config extra values
    ctx.global_config_values.write().unwrap().insert("customFlag".into(), PyRep::ascii_bytes("yes"));
    let gcfg = build_client_global_config(&ctx, Some("::ffff:10.0.0.5"));
    assert_eq!(gcfg.get("bugReporting_BugReportServer"), Some(&PyRep::ascii_bytes(format!("http://10.0.0.5:{}/bugs/api", ctx.esi_port()).as_bytes())));
    assert_eq!(gcfg.get("customFlag"), Some(&PyRep::ascii_bytes("yes")));

    // ZIP extraction (stored + deflated + unsupported compression + corrupt EOCD)
    assert!(extract_text_files_from_zip(&[1, 2, 3], &["fitting.txt"]).is_empty());
    let mut big_log = String::new();
    for i in 1..=65 {
        big_log.push_str(&format!("log line {i}\n\n"));
    }
    let zip_bytes = make_stored_and_deflated_zip(
        "nested/dir/fitting.txt",
        b"[Rifter, ZipFit]\nDamage Control II\n",
        "logs.txt",
        big_log.as_bytes(),
    );
    let extracted = extract_text_files_from_zip(&zip_bytes, &["fitting.txt", "logs.txt", "unsupported.txt"]);
    assert!(extracted.contains_key("fitting.txt"));
    assert!(extracted.contains_key("logs.txt"));
    assert!(!extracted.contains_key("unsupported.txt"));

    // HTTP endpoints: status, category, 404, invalid JSON, valid F12 issue + attachment limit 429 + igbr.zip extraction
    assert_eq!(handle_bugs_http_request(&ctx, "GET", "/bugs/api/status/", &HashMap::new(), b"").status_code, 200);
    assert_eq!(handle_bugs_http_request(&ctx, "GET", "/bugs/api/category", &HashMap::new(), b"").status_code, 200);
    assert_eq!(handle_bugs_http_request(&ctx, "GET", "/bugs/api/nope", &HashMap::new(), b"").status_code, 404);
    assert_eq!(handle_bugs_http_request(&ctx, "POST", "/bugs/api/issue", &HashMap::new(), b"{bad").status_code, 400);

    let issue_body = serde_json::json!({
        "categoryID": "Combat",
        "summary": "Deep Unit Bug",
        "description": "Details\n\nSession Info:\nCharacter: Demo (90000001)",
        "originalReporterId": 1,
        "labels": ["combat"]
    })
    .to_string();
    let create_rsp = handle_bugs_http_request(&ctx, "POST", "/bugs/api/issue", &HashMap::new(), issue_body.as_bytes());
    assert_eq!(create_rsp.status_code, 201);
    let created_json: serde_json::Value = serde_json::from_slice(&create_rsp.body).unwrap();
    let issue_key = created_json["key"].as_str().unwrap().to_string();

    // Lookup from disk after creating new BugReportingRuntime with same queue dir
    let rt2 = BugReportingRuntime::new();
    rt2.set_queue_dir_override(Some(tmp_dir.clone()));
    let disk_path = rt2.lookup_report_path(&issue_key).expect("found on disk");

    // Attachment validation errors
    assert_eq!(handle_bugs_http_request(&ctx, "POST", "/bugs/api/attachment/../bad", &HashMap::new(), b"").status_code, 400);
    assert_eq!(handle_bugs_http_request(&ctx, "POST", "/bugs/api/attachment/EBR-9999-AAAAAA", &HashMap::new(), b"").status_code, 404);
    assert_eq!(handle_bugs_http_request(&ctx, "POST", &format!("/bugs/api/attachment/{issue_key}"), &HashMap::new(), b"no-boundary").status_code, 400);

    let boundary = "----EvoMuTestBoundary";
    let hdrs = HashMap::from([("content-type".into(), format!("multipart/form-data; boundary={boundary}"))]);
    let make_multipart = |fname: &str, data: &[u8]| {
        let mut b = format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{fname}\"\r\n\r\n").into_bytes();
        b.extend_from_slice(data);
        b.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        b
    };

    let zip_up = handle_bugs_http_request(&ctx, "POST", &format!("/bugs/api/attachment/{issue_key}"), &hdrs, &make_multipart("igbr.zip", &zip_bytes));
    assert_eq!(zip_up.status_code, 201);
    let saved_bundle: BugIncidentBundle = serde_json::from_str(&std::fs::read_to_string(&disk_path).unwrap()).unwrap();
    let manual = saved_bundle.manual_report.unwrap();
    assert!(manual.ship_fitting_eft.as_deref().unwrap().contains("[Rifter, ZipFit]"));
    assert_eq!(manual.client_logs_tail.len(), 60);

    // Exhaust attachment limit (16 total -> 17th returns 429 Too Many Requests)
    for idx in 1..16 {
        let r = handle_bugs_http_request(&ctx, "POST", &format!("/bugs/api/attachment/{issue_key}"), &hdrs, &make_multipart(&format!("shot_{idx}.png"), b"png"));
        assert_eq!(r.status_code, 201);
    }
    let over = handle_bugs_http_request(&ctx, "POST", &format!("/bugs/api/attachment/{issue_key}"), &hdrs, &make_multipart("shot_over.png", b"png"));
    assert_eq!(over.status_code, 429);

    // Storage error path when queue_dir points to a regular file
    let bad_file = tmp_dir.join("not_a_dir");
    std::fs::write(&bad_file, b"file").unwrap();
    ctx.bug_reporting.set_queue_dir_override(Some(bad_file));
    let err_500 = handle_bugs_http_request(&ctx, "POST", "/bugs/api/issue", &HashMap::new(), issue_body.as_bytes());
    assert_eq!(err_500.status_code, 500);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
