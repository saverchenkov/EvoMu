//! V24 client error parameter catalogue and compile/test-time argument verifier (`#1659`).
//!
//! Embeds the generated `v24_client_error_catalogue.json` extracted from V24
//! `res:/staticdata/dialogs.static` and `res:/localizationfsd/localization_fsd_en-us.pickle`
//! and verifies that typed [`UserErrorKey`] metadata and constructed [`ClientError`] payloads
//! satisfy every required client placeholder name and wire representation.

#![forbid(unsafe_code)]

use crate::{
    ClientError, PyRep, UserErrorKey, UserErrorPresentation, V24_PROGRAMMATIC_USER_ERROR_KEYS,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

const EMBEDDED_V24_CATALOGUE_JSON: &str = include_str!("../data/v24_client_error_catalogue.json");

/// Placeholder formatting tag kind parsed from V24 `localization_fsd_en-us.pickle` templates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum V24ParamKind {
    #[serde(rename = "plain")]
    Plain,
    #[serde(rename = "numeric")]
    Numeric,
    #[serde(rename = "item")]
    Item,
    #[serde(rename = "character")]
    Character,
    #[serde(rename = "location")]
    Location,
    #[serde(rename = "datetime")]
    DateTime,
    #[serde(rename = "formattedtime")]
    FormattedTime,
    #[serde(rename = "timeinterval")]
    TimeInterval,
    #[serde(rename = "npcOrganization")]
    NpcOrganization,
    #[serde(rename = "messageid")]
    MessageId,
    #[serde(rename = "generic")]
    Generic,
    #[serde(rename = "characterlist")]
    CharacterList,
}

/// Single required placeholder parameter for a V24 client dialog template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct V24ParamSpec {
    pub name: String,
    pub kind: V24ParamKind,
}

/// Extracted metadata and required parameters for a single `dialogs.static` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct V24DialogParamSpec {
    pub dialog_id: u32,
    pub dialog_type: u8,
    #[serde(default)]
    pub body_id: Option<u32>,
    #[serde(default)]
    pub title_id: Option<u32>,
    #[serde(default)]
    pub params: Vec<V24ParamSpec>,
}

/// Generated V24 client dialog and parameter catalogue (`#1659` Target 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct V24ClientErrorCatalogue {
    pub version: u32,
    pub source: String,
    pub dialog_count: usize,
    pub dialogs: BTreeMap<String, V24DialogParamSpec>,
}

impl V24ClientErrorCatalogue {
    /// Parses the embedded generated V24 client error catalogue into an owned struct.
    pub fn load_embedded() -> Result<Self, String> {
        Self::from_json_str(EMBEDDED_V24_CATALOGUE_JSON)
    }

    /// Parses and structurally validates a generated V24 catalogue JSON document.
    pub fn from_json_str(json: &str) -> Result<Self, String> {
        let parsed: Self = serde_json::from_str(json)
            .map_err(|e| format!("failed to parse v24_client_error_catalogue.json: {e}"))?;
        if parsed.version != 1 {
            return Err(format!(
                "unsupported v24_client_error_catalogue version: {}",
                parsed.version
            ));
        }
        if parsed.dialogs.is_empty() || parsed.dialogs.len() != parsed.dialog_count {
            return Err(format!(
                "v24_client_error_catalogue dialog_count mismatch: header={}, entries={}",
                parsed.dialog_count,
                parsed.dialogs.len()
            ));
        }
        Ok(parsed)
    }

    /// Returns the total number of catalogued V24 client dialogs.
    pub fn dialog_count(&self) -> usize {
        self.dialogs.len()
    }

    /// Looks up a V24 `dialogs.static` entry by exact case-sensitive message key.
    pub fn lookup(&self, key: &str) -> Option<&V24DialogParamSpec> {
        self.dialogs.get(key)
    }

    /// Validates a [`UserErrorKey`]'s `dialog_id`, `dialog_type`, and UI presentation discipline
    /// against the generated V24 catalogue (or [`V24_PROGRAMMATIC_USER_ERROR_KEYS`]).
    pub fn validate_user_error_key(&self, key: UserErrorKey) -> Result<(), String> {
        let name = key.as_str();
        if UserErrorKey::from_code(name) != Some(key) {
            return Err(format!(
                "UserErrorKey::from_code({name:?}) did not round-trip to {key:?}"
            ));
        }

        match key.v24_dialog_id() {
            Some(expected_id) => {
                let spec = self.lookup(name).ok_or_else(|| {
                    format!("UserErrorKey::{key:?} ({name:?}) missing from V24 dialogue catalogue")
                })?;
                if spec.dialog_id != expected_id {
                    return Err(format!(
                        "UserErrorKey::{key:?} ({name:?}) dialog_id mismatch: expected {expected_id}, catalogue has {}",
                        spec.dialog_id
                    ));
                }
                if key.v24_dialog_type() != Some(spec.dialog_type) {
                    return Err(format!(
                        "UserErrorKey::{key:?} ({name:?}) dialog_type mismatch: expected {:?}, catalogue has {}",
                        key.v24_dialog_type(),
                        spec.dialog_type
                    ));
                }
                let expected_pres = if matches!(spec.dialog_type, 1 | 3) {
                    UserErrorPresentation::Notify
                } else {
                    UserErrorPresentation::Modal
                };
                if key.presentation() != expected_pres {
                    return Err(format!(
                        "UserErrorKey::{key:?} ({name:?}) presentation mismatch: dialog_type {} expects {expected_pres:?}, got {:?}",
                        spec.dialog_type,
                        key.presentation()
                    ));
                }
            }
            None => {
                if !V24_PROGRAMMATIC_USER_ERROR_KEYS.contains(&name) {
                    return Err(format!(
                        "UserErrorKey::{key:?} ({name:?}) has no dialogs.static ID and is not in V24_PROGRAMMATIC_USER_ERROR_KEYS"
                    ));
                }
                if key.v24_dialog_type().is_some() {
                    return Err(format!(
                        "Programmatic UserErrorKey::{key:?} ({name:?}) must have v24_dialog_type() == None"
                    ));
                }
                if key.presentation() != UserErrorPresentation::Modal {
                    return Err(format!(
                        "Programmatic UserErrorKey::{key:?} ({name:?}) must use Modal presentation"
                    ));
                }
            }
        }

        Ok(())
    }

    /// Validates a [`ClientError`] against the generated V24 dialog parameter specification.
    ///
    /// For `User` and `Rejected` (as well as fixed-key `CustomInfo`, `CustomNotify`, and
    /// `SessionMismatch` variants), verifies that the key is valid and every `{param}` required
    /// by the V24 template is present (case-sensitively) with a compatible non-`None` wire value.
    pub fn validate_client_error(&self, err: &ClientError) -> Result<(), Vec<String>> {
        let mut violations = Vec::new();
        match err {
            ClientError::User { key, args } | ClientError::Rejected { key, args, .. } => {
                self.validate_key_and_args(*key, args, &mut violations);
            }
            ClientError::CustomInfo(info) => {
                let args = [("info".to_owned(), PyRep::String(info.clone()))];
                self.validate_key_and_args(UserErrorKey::CustomInfo, &args, &mut violations);
            }
            ClientError::CustomNotify(notify) => {
                let args = [("notify".to_owned(), PyRep::String(notify.clone()))];
                self.validate_key_and_args(UserErrorKey::CustomNotify, &args, &mut violations);
            }
            ClientError::SessionMismatch(what) => {
                let args = [("what".to_owned(), PyRep::String(what.clone()))];
                self.validate_key_and_args(
                    UserErrorKey::UnMachoDestination,
                    &args,
                    &mut violations,
                );
            }
            ClientError::Unimplemented { .. } | ClientError::Internal(_) => {}
        }

        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }

    fn validate_key_and_args(
        &self,
        key: UserErrorKey,
        args: &[(String, PyRep)],
        violations: &mut Vec<String>,
    ) {
        if let Err(err) = self.validate_user_error_key(key) {
            violations.push(err);
        }

        let mut seen_keys: HashSet<&str> = HashSet::with_capacity(args.len());
        let mut reported_duplicates: HashSet<&str> = HashSet::new();
        for (arg_key, _) in args {
            if !seen_keys.insert(arg_key.as_str())
                && reported_duplicates.insert(arg_key.as_str())
            {
                violations.push(format!(
                    "UserError '{}' has duplicate parameter '{}'",
                    key.as_str(),
                    arg_key
                ));
            }
        }

        let Some(spec) = self.lookup(key.as_str()) else {
            return;
        };

        for param in &spec.params {
            // Match EVE V24 Python dict semantics where duplicate keys resolve last-write-wins.
            match args.iter().rev().find(|(k, _)| k == &param.name) {
                None => violations.push(format!(
                    "UserError '{}' missing required parameter '{}' (kind: {:?})",
                    key.as_str(),
                    param.name,
                    param.kind
                )),
                Some((_, value)) => {
                    if let Err(reason) = validate_param_wire_value(param.kind, value) {
                        violations.push(format!(
                            "UserError '{}' parameter '{}' has incompatible wire value: {reason}",
                            key.as_str(),
                            param.name
                        ));
                    }
                }
            }
        }
    }
}

fn is_finite_number(value: &PyRep) -> bool {
    matches!(value, PyRep::Integer(_)) || matches!(value, PyRep::Real(v) if v.is_finite())
}

fn is_plain_scalar(value: &PyRep) -> bool {
    matches!(value, PyRep::String(_) | PyRep::Bytes(_)) || is_finite_number(value)
}

fn is_non_empty_int_seq(value: &PyRep) -> bool {
    matches!(
        value,
        PyRep::List(items) | PyRep::Tuple(items)
            if !items.is_empty() && items.iter().all(|item| matches!(item, PyRep::Integer(_)))
    )
}

/// Validates `const.UE_*` formatting tuples consumed by V24's `cfg.__prepdict` / `cfg.FormatConvert`.
fn validate_v24_ue_format_tuple(items: &[PyRep]) -> Result<(), String> {
    match items {
        [PyRep::Integer(tag), arg] => match *tag {
            // UE_OWNERID, UE_LOCID, UE_TYPEID, UE_TYPEID2, UE_BPTYPEID, UE_GROUPID, UE_GROUPID2,
            // UE_CATID, UE_CATID2, UE_DGMATTR, UE_DGMFX, UE_DATETIME, UE_DATE, UE_TIME,
            // UE_TIMESHRT, UE_OWNERIDNICK, UE_MESSAGEID
            2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 14 | 15 | 16 | 17 | 25 | 102 => {
                if matches!(arg, PyRep::Integer(_)) {
                    Ok(())
                } else {
                    Err(format!("expected Integer arg for UE_* tag {tag}, got {arg:?}"))
                }
            }
            // UE_AMT, UE_AMT2, UE_AMT3, UE_DIST, UE_ISK, UE_AUR
            18 | 19 | 20 | 21 | 28 | 30 => {
                if is_finite_number(arg) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected Integer or finite Real arg for UE_* numeric tag {tag}, got {arg:?}"
                    ))
                }
            }
            // UE_LOC (2-tuple form)
            101 => {
                if matches!(arg, PyRep::String(_) | PyRep::Bytes(_)) {
                    Ok(())
                } else {
                    Err(format!("expected String or Bytes label for UE_LOC (101), got {arg:?}"))
                }
            }
            // UE_TYPEIDL
            29 => {
                if is_non_empty_int_seq(arg) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected non-empty Integer List/Tuple for UE_TYPEIDL (29), got {arg:?}"
                    ))
                }
            }
            // UE_LIST
            103 => {
                if matches!(
                    arg,
                    PyRep::List(elems) | PyRep::Tuple(elems)
                        if !elems.is_empty() && !elems.iter().any(|e| matches!(e, PyRep::None))
                ) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected non-empty non-None List/Tuple for UE_LIST (103), got {arg:?}"
                    ))
                }
            }
            // UE_MSGARGS (2-tuple container)
            22 => {
                if matches!(
                    arg,
                    PyRep::Tuple(pair)
                        if pair.len() == 2
                            && matches!(pair[0], PyRep::String(_) | PyRep::Bytes(_))
                            && matches!(pair[1], PyRep::Dict(_))
                ) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected (String|Bytes, Dict) 2-tuple for UE_MSGARGS (22), got {arg:?}"
                    ))
                }
            }
            unknown => Err(format!("unknown V24 UE_* format tag {unknown}")),
        },
        [PyRep::Integer(tag), a1, a2] => match *tag {
            // UE_DGMTYPEFX
            13 => {
                if matches!(a1, PyRep::Integer(_)) && matches!(a2, PyRep::Integer(_)) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected (Integer, Integer) for UE_DGMTYPEFX (13), got ({a1:?}, {a2:?})"
                    ))
                }
            }
            // UE_TYPEIDANDQUANTITY
            24 => {
                if matches!(a1, PyRep::Integer(_)) && is_finite_number(a2) {
                    Ok(())
                } else {
                    Err(format!(
                        "expected (Integer, Integer|finite Real) for UE_TYPEIDANDQUANTITY (24), got ({a1:?}, {a2:?})"
                    ))
                }
            }
            // UE_LOC (3-tuple form with localization kwargs dict)
            101 => {
                if matches!(a1, PyRep::String(_) | PyRep::Bytes(_)) && matches!(a2, PyRep::Dict(_))
                {
                    Ok(())
                } else {
                    Err(format!(
                        "expected (String|Bytes, Dict) for UE_LOC (101), got ({a1:?}, {a2:?})"
                    ))
                }
            }
            unknown => Err(format!("unknown 3-tuple V24 UE_* format tag {unknown}")),
        },
        other => Err(format!("invalid V24 UE_* tuple shape: {other:?}")),
    }
}

fn validate_param_wire_value(kind: V24ParamKind, value: &PyRep) -> Result<(), String> {
    if matches!(value, PyRep::None) {
        return Err("required parameter value must not be PyRep::None".to_owned());
    }

    match kind {
        V24ParamKind::Numeric
        | V24ParamKind::DateTime
        | V24ParamKind::FormattedTime
        | V24ParamKind::TimeInterval => {
            if is_finite_number(value) {
                Ok(())
            } else {
                Err(format!(
                    "expected Integer or finite Real for {kind:?}, got {value:?}"
                ))
            }
        }
        V24ParamKind::Item
        | V24ParamKind::Character
        | V24ParamKind::Location
        | V24ParamKind::NpcOrganization
        | V24ParamKind::MessageId => match value {
            PyRep::Integer(_) => Ok(()),
            other => Err(format!("expected bare Integer ID for {kind:?}, got {other:?}")),
        },
        V24ParamKind::CharacterList => {
            if matches!(value, PyRep::Integer(_)) || is_non_empty_int_seq(value) {
                Ok(())
            } else {
                Err(format!(
                    "expected Integer or non-empty Integer List/Tuple for characterlist, got {value:?}"
                ))
            }
        }
        V24ParamKind::Plain | V24ParamKind::Generic => match value {
            other if is_plain_scalar(other) => Ok(()),
            PyRep::List(items)
                if !items.is_empty() && items.iter().all(is_plain_scalar) =>
            {
                Ok(())
            }
            PyRep::Tuple(items) => validate_v24_ue_format_tuple(items),
            other => Err(format!(
                "expected String, Bytes, Integer, finite Real, scalar List, or valid UE_* Tuple for {kind:?}, got {other:?}"
            )),
        },
    }
}
