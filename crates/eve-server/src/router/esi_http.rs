//! ESI HTTP/1.1 request/response DTOs and dependency-injected delegation hook (`#1680`).
//!
//! Keeps [`crate::sso`] and [`crate::router::ServerContext`] decoupled from `crate::esi` so
//! `crates/eve-esi` can sit above `eve-server` and register its HTTP handler at the binary
//! composition root.

#![forbid(unsafe_code)]

use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// Parsed HTTP/1.1 request targeting an ESI endpoint.
#[derive(Debug, Clone)]
pub struct EsiHttpRequest {
    pub method: String,
    pub raw_target: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub peer_ip: String,
}

impl EsiHttpRequest {
    pub fn new(method: impl Into<String>, raw_target: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            raw_target: raw_target.into(),
            headers: HashMap::new(),
            body: Vec::new(),
            peer_ip: "127.0.0.1".to_string(),
        }
    }

    pub fn with_peer_ip(mut self, peer_ip: impl Into<String>) -> Self {
        self.peer_ip = peer_ip.into();
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    pub fn with_bearer_token(self, token: &str) -> Self {
        self.with_header("Authorization", format!("Bearer {token}"))
    }

    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Serialized HTTP/1.1 response returned by the ESI router.
#[derive(Debug, Clone)]
pub struct EsiHttpResponse {
    pub status_code: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl EsiHttpResponse {
    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Parses the response body as JSON.
    pub fn json(&self) -> Result<Value, String> {
        serde_json::from_slice(&self.body).map_err(|e| format!("Invalid JSON body: {e}"))
    }

    pub fn reason_phrase(&self) -> &'static str {
        http_reason_phrase(self.status_code)
    }

    /// Serializes the response into a wire-level HTTP/1.1 byte buffer.
    pub fn to_http11_bytes(&self) -> Vec<u8> {
        let reason = self.reason_phrase();
        let mut head = format!("HTTP/1.1 {} {}\r\n", self.status_code, reason);
        let mut sorted_hdrs: Vec<(&String, &String)> = self.headers.iter().collect();
        sorted_hdrs.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (k, v) in sorted_hdrs {
            if !k.eq_ignore_ascii_case("content-length") && !k.eq_ignore_ascii_case("connection") {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        let content_len = if self.status_code == 204 || self.status_code == 304 {
            0
        } else {
            self.body.len()
        };
        head.push_str(&format!("Content-Length: {content_len}\r\n"));
        head.push_str("Connection: close\r\n\r\n");

        let mut out = head.into_bytes();
        if content_len > 0 {
            out.extend_from_slice(&self.body);
        }
        out
    }
}

/// Maps an HTTP status code to its standard HTTP/1.1 reason phrase.
pub fn http_reason_phrase(status_code: u16) -> &'static str {
    match status_code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        420 => "Error Limited",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Response",
    }
}

/// Dependency-injected handler trait used by [`crate::sso`] to delegate non-OAuth HTTP
/// requests to an ESI router without depending upward on `crate::esi` (`#1680`).
pub trait EsiHttpHandler: Send + Sync {
    fn handle_esi_request(
        &self,
        ctx: &Arc<super::ServerContext>,
        req: &EsiHttpRequest,
    ) -> EsiHttpResponse;
}

/// Function pointer signature for delegating an [`EsiHttpRequest`] against a [`super::ServerContext`].
pub type EsiHttpHandlerFn = fn(&Arc<super::ServerContext>, &EsiHttpRequest) -> EsiHttpResponse;

/// Function-pointer adapter implementing [`EsiHttpHandler`].
#[derive(Clone, Copy)]
pub struct EsiHttpDelegate(pub EsiHttpHandlerFn);

impl EsiHttpHandler for EsiHttpDelegate {
    fn handle_esi_request(
        &self,
        ctx: &Arc<super::ServerContext>,
        req: &EsiHttpRequest,
    ) -> EsiHttpResponse {
        (self.0)(ctx, req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::ServerContext;
    use crate::sso::{handle_http_request_with_ctx, HttpResponse};

    fn custom_esi_stub(_ctx: &Arc<ServerContext>, req: &EsiHttpRequest) -> EsiHttpResponse {
        let mut headers = HashMap::new();
        headers.insert("X-Custom-Handler".to_string(), req.raw_target.clone());
        EsiHttpResponse {
            status_code: 201,
            headers,
            body: br#"{"custom":true}"#.to_vec(),
        }
    }

    #[test]
    fn custom_and_cleared_esi_http_handler_hooks_override_sso_delegation() {
        let ctx = Arc::new(
            ServerContext::new()
                .with_esi_http_handler(Some(Arc::new(EsiHttpDelegate(custom_esi_stub)))),
        );
        let resp: HttpResponse = handle_http_request_with_ctx(
            &ctx,
            "GET",
            "/latest/status/",
            &HashMap::new(),
            b"",
        );
        assert_eq!(resp.status_code, 201);
        assert_eq!(
            resp.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-custom-handler"))
                .map(|(_, v)| v.as_str()),
            Some("/latest/status/")
        );
        assert_eq!(resp.body, br#"{"custom":true}"#);

        // Clearing the handler causes non-OAuth routes to fall back cleanly to 404 Not Found.
        let cleared_ctx = ServerContext::new();
        cleared_ctx.set_esi_http_handler(None);
        assert!(cleared_ctx.esi_http_handler().is_none());
        let cleared_arc = Arc::new(cleared_ctx);
        let missing: HttpResponse = handle_http_request_with_ctx(
            &cleared_arc,
            "GET",
            "/latest/status/",
            &HashMap::new(),
            b"",
        );
        assert_eq!(missing.status_code, 404);
    }

    fn default_esi_stub(_ctx: &Arc<ServerContext>, req: &EsiHttpRequest) -> EsiHttpResponse {
        let mut headers = HashMap::new();
        headers.insert("X-Default-Handler".to_string(), req.raw_target.clone());
        EsiHttpResponse {
            status_code: 200,
            headers,
            body: br#"{"status":"ok"}"#.to_vec(),
        }
    }

    #[test]
    fn weak_server_context_survives_handler_replacement_and_clearing() {
        let ctx = ServerContext::new();
        let weak = ctx.downgrade();

        // Replacing the default handler (as `eve-server-bin` does during startup) must keep
        // previously downgraded weak handles valid rather than dropping the backing `Arc`.
        let ctx = Arc::new(ctx.with_esi_http_handler(Some(Arc::new(EsiHttpDelegate(default_esi_stub)))));
        let upgraded_default = weak
            .upgrade()
            .expect("weak ServerContext must still upgrade after with_esi_http_handler");
        assert!(upgraded_default.esi_http_handler().is_some());
        let default_resp = handle_http_request_with_ctx(
            &Arc::new(upgraded_default),
            "GET",
            "/latest/status/",
            &HashMap::new(),
            b"",
        );
        assert_eq!(default_resp.status_code, 200);

        // Swapping to a custom handler must be visible through newly upgraded weak handles.
        ctx.set_esi_http_handler(Some(Arc::new(EsiHttpDelegate(custom_esi_stub))));
        let upgraded_custom = weak
            .upgrade()
            .expect("weak ServerContext must still upgrade after custom handler install");
        let custom_resp = handle_http_request_with_ctx(
            &Arc::new(upgraded_custom),
            "GET",
            "/latest/custom_check/",
            &HashMap::new(),
            b"",
        );
        assert_eq!(custom_resp.status_code, 201);
        assert_eq!(
            custom_resp
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-custom-handler"))
                .map(|(_, v)| v.as_str()),
            Some("/latest/custom_check/")
        );

        // Clearing the handler must clear upgraded handles without breaking `weak.upgrade()`.
        ctx.set_esi_http_handler(None);
        let upgraded_cleared = weak
            .upgrade()
            .expect("weak ServerContext must still upgrade after set_esi_http_handler(None)");
        assert!(upgraded_cleared.esi_http_handler().is_none());
        let cleared_resp = handle_http_request_with_ctx(
            &Arc::new(upgraded_cleared),
            "GET",
            "/latest/status/",
            &HashMap::new(),
            b"",
        );
        assert_eq!(cleared_resp.status_code, 404);
    }
}
