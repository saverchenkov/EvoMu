//! `eve-esi` — Native V24.01 EVE Swagger Interface (ESI) HTTP/1.1 router, OpenAPI 3.0 spec,
//! and route handlers (`#1680`).

#![forbid(unsafe_code)]
#![deny(clippy::large_futures)]

// Re-export arrangement (`#1678` §5.3) so moved files keep `crate::…` paths unchanged.
#[allow(unused_imports)]
pub(crate) use eve_server::*;

#[allow(unused_imports)]
pub(crate) mod services {
    pub(crate) use eve_server::services::*;
    pub(crate) use eve_server_economy::services::{industry_pi, lp_store};
    pub(crate) use eve_server_social::services::character_skills::character_contacts;
    pub(crate) use eve_server_social::services::{character_skills, fleet_social, mail_notify};
}

pub mod esi;

/// Returns the default ESI HTTP delegation hook wiring [`esi::handle_sso_delegated_esi_request`]
/// into [`eve_server::router::ServerContext`] (`#1680`).
#[inline]
pub fn default_esi_http_handler() -> std::sync::Arc<dyn eve_server::router::esi_http::EsiHttpHandler>
{
    std::sync::Arc::new(eve_server::router::esi_http::EsiHttpDelegate(
        esi::handle_sso_delegated_esi_request,
    ))
}

#[cfg(test)]
mod esi_domain_parity_unit_tests;
#[cfg(test)]
mod esi_quasar_cross_protocol_unit_tests;
#[cfg(test)]
mod esi_sso_delegation_tests;

