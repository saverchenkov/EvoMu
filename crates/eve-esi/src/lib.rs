//! `eve-esi` — EVE Swagger Interface (ESI) HTTP/1.1 server, OpenAPI 3.0 router, and route handlers.

#![forbid(unsafe_code)]
#![deny(clippy::large_futures)]

// Re-export arrangement (`#1678` §5.3) so moved files keep `crate::…` paths unchanged.
#[allow(unused_imports)]
pub(crate) use eve_server::*;

pub mod esi;
pub use esi::{EsiHttpRequest, EsiHttpResponse, EsiRouter, OpenApiSpec};

/// Registers the `EsiRouter::for_sso` HTTP delegate on `ctx.esi_http_delegate` so
/// `eve_server::sso::handle_http_connection` delegates non-SSO HTTP paths to `eve-esi`
/// without `eve-server` depending upward on `eve-esi` (`#1679` Step B.2).
pub fn register_sso_esi_delegate(ctx: &eve_server::router::ServerContext) {
    ctx.esi_http_delegate.set(std::sync::Arc::new(
        |shared_ctx, method, target, headers, body| {
            let router = EsiRouter::for_sso(shared_ctx);
            let mut esi_req = EsiHttpRequest::new(method, target).with_body(body.to_vec());
            for (k, v) in headers {
                esi_req = esi_req.with_header(k.clone(), v.clone());
            }
            let esi_resp = router.handle_request(&esi_req);
            let status_text = match esi_resp.status_code {
                200 => "OK",
                201 => "Created",
                204 => "No Content",
                304 => "Not Modified",
                400 => "Bad Request",
                401 => "Unauthorized",
                403 => "Forbidden",
                404 => "Not Found",
                405 => "Method Not Allowed",
                420 => "Error Limited",
                422 => "Unprocessable Entity",
                500 => "Internal Server Error",
                _ => "OK",
            };
            let mut out_headers = Vec::new();
            for (k, v) in &esi_resp.headers {
                if !k.eq_ignore_ascii_case("content-type")
                    && !k.eq_ignore_ascii_case("content-length")
                {
                    out_headers.push((k.clone(), v.clone()));
                }
            }
            eve_server::sso::HttpResponse {
                status_code: esi_resp.status_code,
                status_text,
                content_type: "application/json; charset=utf-8",
                headers: out_headers,
                body: esi_resp.body,
            }
        },
    ));
}

#[cfg(test)]
mod domain_parity_tests;
#[cfg(test)]
mod esi_moved_library_unit_tests;
