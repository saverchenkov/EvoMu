//! Closed stage-2 RPC fault hierarchy (`RpcFault`, `InternalFaultKind`) separating
//! client-visible [`ClientError`] rejections from internal server faults (`#1659` Target 1).

#![forbid(unsafe_code)]

use crate::{BridgeRpcError, ClientError};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Closed taxonomy of internal/server-side RPC faults that do not correspond to a
/// client `eveexceptions.UserError` (`#1659` Target 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InternalFaultKind {
    InvalidArgument,
    NotFound,
    InvalidState,
    PermissionDenied,
    Database,
    ActorUnavailable,
    RateLimited,
    NotSupported,
    Serialization,
    Timeout,
    InvariantViolation,
}

impl InternalFaultKind {
    /// Exhaustive list of all closed [`InternalFaultKind`] variants.
    pub const ALL: &[Self] = &[
        Self::InvalidArgument,
        Self::NotFound,
        Self::InvalidState,
        Self::PermissionDenied,
        Self::Database,
        Self::ActorUnavailable,
        Self::RateLimited,
        Self::NotSupported,
        Self::Serialization,
        Self::Timeout,
        Self::InvariantViolation,
    ];

    /// Canonical wire/telemetry code string for this internal fault kind.
    pub const fn as_code(&self) -> &'static str {
        match self {
            Self::InvalidArgument => "InvalidArgument",
            Self::NotFound => "NotFound",
            Self::InvalidState => "InvalidState",
            Self::PermissionDenied => "PermissionDenied",
            Self::Database => "DatabasePersistenceError",
            Self::ActorUnavailable => "ActorUnavailable",
            Self::RateLimited => "RateLimited",
            Self::NotSupported => "NotSupported",
            Self::Serialization => "Serialization",
            Self::Timeout => "Timeout",
            Self::InvariantViolation => "InvariantViolation",
        }
    }
}

impl fmt::Display for InternalFaultKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_code())
    }
}

/// Closed RPC error type cleanly separating client-visible [`ClientError`] payloads from
/// internal faults, session/bound mismatches, and unimplemented endpoints (`#1659` Target 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RpcFault {
    /// Typed client-visible `eveexceptions.UserError` (or explicit `CustomInfo`/`CustomNotify`).
    Client(ClientError),
    /// Internal/server-side fault logged and mapped to `ClientError::Internal` without hitting
    /// the unmapped `CustomInfo` fallback.
    Internal {
        kind: InternalFaultKind,
        detail: String,
    },
    /// Session or bound-object mismatch mapped to `ClientError::SessionMismatch` (`UnMachoDestination`).
    SessionMismatch(String),
    /// Unimplemented `(service, method)` endpoint mapped to `ClientError::Unimplemented`.
    Unimplemented {
        service: String,
        method: String,
    },
}

impl RpcFault {
    /// Constructs an [`RpcFault::Client`] from a typed [`ClientError`].
    pub fn client(err: ClientError) -> Self {
        Self::Client(err)
    }

    /// Constructs an [`RpcFault::Internal`] fault with a closed [`InternalFaultKind`] and detail message.
    pub fn internal(kind: InternalFaultKind, detail: impl Into<String>) -> Self {
        Self::Internal {
            kind,
            detail: detail.into(),
        }
    }

    /// Constructs an [`RpcFault::SessionMismatch`] fault.
    pub fn session_mismatch(detail: impl Into<String>) -> Self {
        Self::SessionMismatch(detail.into())
    }

    /// Constructs an [`RpcFault::Unimplemented`] fault for `(service, method)`.
    pub fn unimplemented(service: impl Into<String>, method: impl Into<String>) -> Self {
        Self::Unimplemented {
            service: service.into(),
            method: method.into(),
        }
    }

    /// Converts this [`RpcFault`] into a [`BridgeRpcError`] via [`BridgeRpcError::from_rpc_fault`].
    pub fn into_bridge_rpc_error(self) -> BridgeRpcError {
        BridgeRpcError::from_rpc_fault(self)
    }
}

impl fmt::Display for RpcFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Client(err) => write!(f, "Client({err:?})"),
            Self::Internal { kind, detail } => {
                if detail.is_empty() {
                    write!(f, "{}", kind.as_code())
                } else {
                    write!(f, "{}: {detail}", kind.as_code())
                }
            }
            Self::SessionMismatch(detail) => write!(f, "UnMachoDestination: {detail}"),
            Self::Unimplemented { service, method } => {
                write!(f, "UnimplementedRPC: {service}.{method} is not yet implemented")
            }
        }
    }
}

impl std::error::Error for RpcFault {}

impl From<ClientError> for RpcFault {
    fn from(err: ClientError) -> Self {
        Self::Client(err)
    }
}

impl BridgeRpcError {
    /// Converts a closed [`RpcFault`] into a [`BridgeRpcError`] carrying a populated
    /// `client_error: Some(...)` so [`Self::to_client_error_mapped`] never falls back to
    /// unmapped `CustomInfo` (`#1659`).
    ///
    /// Note: intentionally exposed as `from_rpc_fault` / [`RpcFault::into_bridge_rpc_error`]
    /// rather than `impl From<RpcFault> for BridgeRpcError` during Track 1 because adding any
    /// second `From` impl on `BridgeRpcError` causes `?` type-inference ambiguity (`E0283`) on
    /// legacy `WorldRepository::try_with_mut_snapshot(...)?` call sites across `eve-server`.
    pub fn from_rpc_fault(fault: RpcFault) -> Self {
        match fault {
            RpcFault::Client(client_error) => Self::from_client_error(client_error),
            RpcFault::Internal { kind, detail } => {
                let code = kind.as_code();
                let client_msg = if detail.is_empty() {
                    code.to_owned()
                } else {
                    format!("{code}: {detail}")
                };
                let rpc_msg = if detail.is_empty() {
                    code.to_owned()
                } else {
                    detail
                };
                Self::with_client_error(code, rpc_msg, ClientError::Internal(client_msg))
            }
            RpcFault::SessionMismatch(detail) => {
                Self::from_client_error(ClientError::SessionMismatch(detail))
            }
            RpcFault::Unimplemented { service, method } => {
                Self::from_client_error(ClientError::Unimplemented { service, method })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UserErrorKey;
    use std::collections::HashSet;

    #[test]
    fn rpc_fault_variants_and_internal_codes_convert_without_unmapped_custom_info_fallback() {
        assert_eq!(InternalFaultKind::ALL.len(), 11);
        let mut codes = HashSet::new();
        for &kind in InternalFaultKind::ALL {
            assert!(codes.insert(kind.as_code()), "duplicate code for {kind:?}");
            let fault = RpcFault::internal(kind, "internal detail");
            let rpc = fault.clone().into_bridge_rpc_error();
            assert_eq!(rpc, BridgeRpcError::from_rpc_fault(fault.clone()));
            assert_eq!(rpc.code, kind.as_code());
            assert_eq!(rpc.message, "internal detail");
            assert!(rpc.client_error.is_some());
            let mapped = rpc.to_client_error_mapped("invbroker", "GetInventoryFromId");
            assert!(!mapped.used_unmapped_custom_info_fallback);
            assert_eq!(
                mapped.client_error,
                ClientError::Internal(format!("{}: internal detail", kind.as_code()))
            );
            assert_eq!(fault.to_string(), format!("{}: internal detail", kind.as_code()));
        }

        let client_fault: RpcFault = ClientError::user(UserErrorKey::ShipInWarp).into();
        let client_rpc = BridgeRpcError::from_rpc_fault(client_fault);
        let mapped_client = client_rpc.to_client_error_mapped("beyonce", "CmdWarpToStuff");
        assert!(!mapped_client.used_unmapped_custom_info_fallback);
        assert_eq!(mapped_client.client_error, ClientError::user(UserErrorKey::ShipInWarp));

        let sess_rpc = BridgeRpcError::from_rpc_fault(RpcFault::session_mismatch("bad moniker"));
        let mapped_sess = sess_rpc.to_client_error_mapped("ship", "MachoBindObject");
        assert!(!mapped_sess.used_unmapped_custom_info_fallback);
        assert_eq!(
            mapped_sess.client_error,
            ClientError::SessionMismatch("bad moniker".to_owned())
        );

        let unimpl_rpc =
            BridgeRpcError::from_rpc_fault(RpcFault::unimplemented("insuranceSvc", "InsureShip"));
        let mapped_unimpl = unimpl_rpc.to_client_error_mapped("insuranceSvc", "InsureShip");
        assert!(!mapped_unimpl.used_unmapped_custom_info_fallback);
        assert_eq!(
            mapped_unimpl.client_error,
            ClientError::Unimplemented {
                service: "insuranceSvc".to_owned(),
                method: "InsureShip".to_owned(),
            }
        );
    }
}
