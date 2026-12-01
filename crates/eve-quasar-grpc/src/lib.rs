//! `eve-quasar-grpc` — Native V24.01 Quasar Public Gateway HTTP/2 (`h2c`) gRPC transport.

#![forbid(unsafe_code)]
#![deny(clippy::large_futures)]

// Re-export arrangement (`#1678` §5.3) so moved files keep `crate::…` paths unchanged.
#[allow(unused_imports)]
pub(crate) use eve_server::*;

pub mod quasar_grpc;
pub use quasar_grpc::*;

#[cfg(test)]
mod quasar_grpc_extra_unit_tests;
#[cfg(test)]
mod quasar_grpc_payload_and_jwt_unit_tests;
#[cfg(test)]
mod quasar_grpc_unit_tests;
#[cfg(test)]
mod quasar_grpc_notifications_and_errors_unit_tests;
#[cfg(test)]
mod quasar_sso_local_dev_jwt_security_tests;
#[cfg(test)]
mod quasar_grpc_moved_library_unit_tests;
