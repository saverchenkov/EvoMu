//! Integration tests verifying `eve_esi::default_esi_http_handler()` wired through
//! `eve_server::sso::handle_http_request_with_ctx` (`#1680`).

#![forbid(unsafe_code)]

use crate::default_esi_http_handler;
use eve_db::VirtualServerClock;
use eve_server::router::ServerContext;
use eve_server::sso::{handle_http_request, handle_http_request_with_ctx, HttpResponse};
use std::collections::HashMap;
use std::sync::Arc;

#[test]
fn sso_delegation_with_default_esi_handler_covers_status_errors_and_context_isolation() {
    let ctx1 = Arc::new(ServerContext::new().with_esi_http_handler(Some(default_esi_http_handler())));
    ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let ctx2 = Arc::new(ServerContext::new().with_esi_http_handler(Some(default_esi_http_handler())));
    ctx2.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_100)));
    let empty_hdrs = HashMap::new();

    // Without Arc<ServerContext>, handle_http_request falls back to 404.
    assert_eq!(
        handle_http_request(&ctx1, "GET", "/v1/status/", &empty_hdrs, b"").status_code,
        404
    );

    let r_esi_200 = handle_http_request_with_ctx(&ctx1, "GET", "/latest/status", &empty_hdrs, b"");
    assert_eq!(r_esi_200.status_code, 200);
    assert_eq!(r_esi_200.status_text, "OK");
    assert!(!r_esi_200
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type")
            || k.eq_ignore_ascii_case("content-length")));

    assert_eq!(
        handle_http_request_with_ctx(&ctx1, "GET", "/v1/status/", &empty_hdrs, b"").status_code,
        200
    );
    assert_eq!(
        handle_http_request_with_ctx(&ctx1, "DELETE", "/latest/status", &empty_hdrs, b"")
            .status_code,
        405
    );
    assert_eq!(
        handle_http_request_with_ctx(&ctx1, "GET", "/v1/status/?page=0", &empty_hdrs, b"")
            .status_code,
        400
    );
    assert_eq!(
        handle_http_request_with_ctx(
            &ctx1,
            "GET",
            "/latest/characters/90000001/wallet/",
            &empty_hdrs,
            b"",
        )
        .status_code,
        401
    );
    assert_eq!(
        handle_http_request_with_ctx(&ctx1, "GET", "/v1/does_not_exist_endpoint", &empty_hdrs, b"")
            .status_code,
        404
    );

    // Separate ServerContext keeps error-limit windows and request-id sequences isolated.
    let ctx_iso1 =
        Arc::new(ServerContext::new().with_esi_http_handler(Some(default_esi_http_handler())));
    ctx_iso1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let ctx_iso2 =
        Arc::new(ServerContext::new().with_esi_http_handler(Some(default_esi_http_handler())));
    ctx_iso2.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_100)));
    let header_val = |resp: &HttpResponse, key: &str| -> Option<String> {
        resp.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.clone())
    };
    let r1 = handle_http_request_with_ctx(
        &ctx_iso1,
        "GET",
        "/latest/status/?datasource=invalid",
        &empty_hdrs,
        b"",
    );
    assert_eq!(r1.status_code, 400);
    assert_eq!(header_val(&r1, "X-Esi-Error-Limit-Remain"), Some("99".into()));
    assert_eq!(
        header_val(&r1, "X-Esi-Request-Id"),
        Some("evomu-esi-00000001".into())
    );

    let r2 = handle_http_request_with_ctx(
        &ctx_iso2,
        "GET",
        "/latest/status/?datasource=invalid",
        &empty_hdrs,
        b"",
    );
    assert_eq!(r2.status_code, 400);
    assert_eq!(header_val(&r2, "X-Esi-Error-Limit-Remain"), Some("99".into()));
    assert_eq!(
        header_val(&r2, "X-Esi-Request-Id"),
        Some("evomu-esi-00000001".into())
    );

    let r1_again = handle_http_request_with_ctx(
        &ctx_iso1,
        "GET",
        "/latest/status/?datasource=invalid",
        &empty_hdrs,
        b"",
    );
    assert_eq!(r1_again.status_code, 400);
    assert_eq!(
        header_val(&r1_again, "X-Esi-Error-Limit-Remain"),
        Some("98".into())
    );
    assert_eq!(
        header_val(&r1_again, "X-Esi-Request-Id"),
        Some("evomu-esi-00000002".into())
    );
}
