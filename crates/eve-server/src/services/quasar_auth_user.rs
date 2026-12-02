//! `quasar_auth_user` — Quasar Public Identity, Auth & User License Services (`Q-3`).

use crate::quasar_gateway::{NoticeScope, PublicGatewayRouter};
use eve_db::WorldRepository;
use eve_proto::pb;
use eve_sde::classification::{classify_owner, OwnerKind};
use eve_proto::quasar::{
    DynamicValue, GoogleAny, GoogleEmpty, GoogleTimestamp, QuasarMessage, WireField, WireMessage,
    WireValue, TYPE_GOOGLEAPIS_PREFIX,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuasarIdentityStore {
    pub plex_balances: HashMap<u64, i64>,
    pub omega_subscriptions: HashMap<u64, u64>,
    pub user_emails: HashMap<u64, String>,
    pub user_tags: HashMap<u64, Vec<String>>,
    pub accepted_agreements: HashMap<u64, Vec<String>>,
    pub redeemed_codes: HashSet<String>,
    pub user_entitlements: HashMap<u64, Vec<String>>,
    pub payment_tokens: HashMap<u64, Vec<String>>,
    pub billing_schedules: HashMap<u64, Vec<String>>,
    #[serde(default)]
    pub char_alliance_logo_ships: HashMap<u64, Vec<u64>>,
    #[serde(default)]
    pub char_corp_logo_ships: HashMap<u64, Vec<u64>>,
    #[serde(default)]
    pub steam_links: HashMap<String, u64>,
    #[serde(default)]
    pub epic_links: HashMap<String, u64>,
    #[serde(default)]
    pub twitch_links: HashMap<String, u64>,
    #[serde(default)]
    pub delivered_external_grants: HashSet<String>,
    #[serde(default)]
    pub user_entitlement_expiries: HashMap<u64, HashMap<String, u64>>,
    #[serde(default)]
    pub omega_license_last_modified: HashMap<u64, u64>,
}

const QUASAR_IDENTITY_NOTE_ID: i64 = -8_500_000_000_000;
const QUASAR_IDENTITY_NOTE_OWNER_ID: i64 = -85;
pub(crate) const USER_LICENSE_TYPE_OMEGA: &str = "eve_clonestate_omega";

fn encode_omega_license_notice(
    type_name: &str,
    expiry_seconds: i64,
    last_modified_seconds: i64,
) -> Result<GoogleAny, pb::PbError> {
    pb::message(type_name)
        .set("identifier.license_type", USER_LICENSE_TYPE_OMEGA)
        .set(
            "license.expiry_date",
            GoogleTimestamp {
                seconds: expiry_seconds,
                nanos: 0,
            },
        )
        .set(
            "license.last_modified",
            GoogleTimestamp {
                seconds: last_modified_seconds,
                nanos: 0,
            },
        )
        .to_any()
}

fn default_identity_store() -> QuasarIdentityStore {
    QuasarIdentityStore::default()
}

pub(crate) fn try_activate_user_omega_license_in_snapshot(
    snap: &mut eve_db::WorldStateSnapshot,
    user_id: u64,
    duration_seconds: u64,
    now_unix: u64,
) -> (u64, Option<GoogleAny>) {
    let mut st = snap
        .owner_notes
        .get(&QUASAR_IDENTITY_NOTE_ID)
        .and_then(|n| serde_json::from_str::<QuasarIdentityStore>(&n.note).ok())
        .unwrap_or_else(default_identity_store);

    let cur = snap
        .cluster_and_runtime
        .omega_subscriptions
        .get(&user_id)
        .copied()
        .unwrap_or(now_unix);
    let base = if cur > now_unix { cur } else { now_unix };
    let next = base.saturating_add(duration_seconds);
    snap.cluster_and_runtime
        .omega_subscriptions
        .insert(user_id, next);
    st.omega_subscriptions.insert(user_id, next);
    st.omega_license_last_modified
        .insert(user_id, now_unix.max(1));
    let ent_list = st.user_entitlements.entry(user_id).or_default();
    if !ent_list.iter().any(|e| e.eq_ignore_ascii_case("omega")) {
        ent_list.push("omega".to_string());
    }
    st.user_entitlement_expiries
        .entry(user_id)
        .or_default()
        .insert("omega".to_string(), next);

    if let Ok(json) = serde_json::to_string(&st) {
        snap.owner_notes.insert(
            QUASAR_IDENTITY_NOTE_ID,
            eve_db::OwnerNoteRecord {
                note_id: QUASAR_IDENTITY_NOTE_ID,
                character_id: QUASAR_IDENTITY_NOTE_OWNER_ID,
                item_id: 0,
                label: "S:QUASAR_IDENTITY_STORE".to_string(),
                note: json,
                timestamp_unix: 0,
            },
        );
    }

    for ch in snap.characters.values_mut() {
        if ch.user_id == user_id {
            ch.clone_grade = 2; // Omega
        }
    }

    let notice = match encode_omega_license_notice(
        "eve_public.user.license.api.ActivatedNotice",
        next as i64,
        now_unix.max(1) as i64,
    )
    {
        Ok(msg) => Some(msg),
        Err(e) => {
            tracing::warn!(error = %e, user_id, "Failed to encode Omega ActivatedNotice");
            None
        }
    };
    (next, notice)
}

pub fn activate_user_omega_license_in_snapshot(
    snap: &mut eve_db::WorldStateSnapshot,
    user_id: u64,
    duration_seconds: u64,
    now_unix: u64,
) -> (u64, GoogleAny) {
    let (next, notice) =
        try_activate_user_omega_license_in_snapshot(snap, user_id, duration_seconds, now_unix);
    (next, notice.unwrap_or_default())
}

pub fn activate_user_omega_license(
    db: &WorldRepository,
    router_notices: &std::sync::RwLock<Vec<(NoticeScope, GoogleAny)>>,
    user_id: u64,
    duration_seconds: u64,
    now_unix: u64,
) -> u64 {
    let (new_expiry, notice) = db.with_mut_snapshot(|snap| {
        try_activate_user_omega_license_in_snapshot(snap, user_id, duration_seconds, now_unix)
    });

    if let Some(notice) = notice {
        if let Some(scope) = crate::services::quasar_payment_store_types::notice_user_scope(
            user_id,
            "ActivatedNotice",
        ) {
            router_notices
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .push((scope, notice));
        }
    }
    new_expiry
}

pub fn expire_user_omega_license(
    db: &WorldRepository,
    router_notices: &std::sync::RwLock<Vec<(NoticeScope, GoogleAny)>>,
    user_id: u64,
) {
    db.with_mut_snapshot(|snap| {
        let mut st = snap
            .owner_notes
            .get(&QUASAR_IDENTITY_NOTE_ID)
            .and_then(|n| serde_json::from_str::<QuasarIdentityStore>(&n.note).ok())
            .unwrap_or_else(default_identity_store);

        snap.cluster_and_runtime
            .omega_subscriptions
            .insert(user_id, 0);
        st.omega_subscriptions.insert(user_id, 0);
        st.omega_license_last_modified.insert(user_id, 1);
        if let Some(exp_map) = st.user_entitlement_expiries.get_mut(&user_id) {
            exp_map.insert("omega".to_string(), 0);
        }
        if let Some(ent_list) = st.user_entitlements.get_mut(&user_id) {
            ent_list.retain(|e| !e.eq_ignore_ascii_case("omega"));
        }

        if let Ok(json) = serde_json::to_string(&st) {
            snap.owner_notes.insert(
                QUASAR_IDENTITY_NOTE_ID,
                eve_db::OwnerNoteRecord {
                    note_id: QUASAR_IDENTITY_NOTE_ID,
                    character_id: QUASAR_IDENTITY_NOTE_OWNER_ID,
                    item_id: 0,
                    label: "S:QUASAR_IDENTITY_STORE".to_string(),
                    note: json,
                    timestamp_unix: 0,
                },
            );
        }

        if let Some(raw_acct) = snap
            .item_custom_names
            .get(&crate::services::account_services::ACCOUNT_SERVICES_STORE_KEY)
        {
            if let Ok(mut acct_store) = serde_json::from_str::<
                crate::services::account_services::AccountServicesStore,
            >(raw_acct)
            {
                if acct_store.subscription_expiry.insert(user_id, 0).is_some() {
                    if let Ok(acct_json) = serde_json::to_string(&acct_store) {
                        snap.item_custom_names.insert(
                            crate::services::account_services::ACCOUNT_SERVICES_STORE_KEY,
                            acct_json,
                        );
                    }
                }
            }
        }

        for ch in snap.characters.values_mut() {
            if ch.user_id == user_id {
                ch.clone_grade = 1; // Alpha
            }
        }
    });

    match encode_omega_license_notice("eve_public.user.license.api.ExpiredNotice", 0, 1)
    {
        Ok(notice) => {
            if let Some(scope) = crate::services::quasar_payment_store_types::notice_user_scope(
                user_id,
                "ExpiredNotice",
            ) {
                router_notices
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((scope, notice));
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, user_id, "Failed to encode Omega ExpiredNotice");
        }
    }
}

pub fn load_identity_store_from_snap(snap: &eve_db::WorldStateSnapshot) -> QuasarIdentityStore {
    snap.owner_notes
        .get(&QUASAR_IDENTITY_NOTE_ID)
        .and_then(|n| serde_json::from_str::<QuasarIdentityStore>(&n.note).ok())
        .unwrap_or_else(default_identity_store)
}

pub fn load_identity_store_from_db(db: &WorldRepository) -> Option<QuasarIdentityStore> {
    db.with_snapshot(|snap| {
        snap.owner_notes
            .get(&QUASAR_IDENTITY_NOTE_ID)
            .and_then(|n| serde_json::from_str::<QuasarIdentityStore>(&n.note).ok())
    })
}

pub fn save_identity_store_to_db(db: &WorldRepository, store: &QuasarIdentityStore) {
    let json = serde_json::to_string(store).ok();
    db.with_mut_snapshot(|snap| {
        let prev_subs = load_identity_store_from_snap(snap).omega_subscriptions;
        for (&uid, &exp) in &store.omega_subscriptions {
            if prev_subs.get(&uid).copied() != Some(exp) {
                snap.cluster_and_runtime
                    .omega_subscriptions
                    .insert(uid, exp);
            }
        }
        for uid in prev_subs.keys() {
            if !store.omega_subscriptions.contains_key(uid) {
                snap.cluster_and_runtime.omega_subscriptions.remove(uid);
            }
        }
        if let Some(json) = json {
            snap.owner_notes.insert(
                QUASAR_IDENTITY_NOTE_ID,
                eve_db::OwnerNoteRecord {
                    note_id: QUASAR_IDENTITY_NOTE_ID,
                    character_id: QUASAR_IDENTITY_NOTE_OWNER_ID,
                    item_id: 0,
                    label: "S:QUASAR_IDENTITY_STORE".to_string(),
                    note: json,
                    timestamp_unix: 0,
                },
            );
        }
    });
}

pub fn read_identity_store<R>(
    db: &WorldRepository,
    f: impl FnOnce(&QuasarIdentityStore) -> R,
) -> R {
    let state = load_identity_store_from_db(db).unwrap_or_else(default_identity_store);
    f(&state)
}

pub fn with_identity_store<R>(
    db: &WorldRepository,
    f: impl FnOnce(&mut QuasarIdentityStore) -> R,
) -> R {
    db.with_mut_snapshot(|snap| {
        let mut state = snap
            .owner_notes
            .get(&QUASAR_IDENTITY_NOTE_ID)
            .and_then(|n| serde_json::from_str::<QuasarIdentityStore>(&n.note).ok())
            .unwrap_or_else(default_identity_store);
        let prev_subs = state.omega_subscriptions.clone();
        let prev_mods = state.omega_license_last_modified.clone();
        let out = f(&mut state);
        for (&uid, &new_exp) in &state.omega_subscriptions {
            if prev_subs.get(&uid).copied() != Some(new_exp) {
                if state.omega_license_last_modified.get(&uid) == prev_mods.get(&uid) {
                    state.omega_license_last_modified.remove(&uid);
                }
                snap.cluster_and_runtime
                    .omega_subscriptions
                    .insert(uid, new_exp);
            }
        }
        for uid in prev_subs.keys() {
            if !state.omega_subscriptions.contains_key(uid) {
                if state.omega_license_last_modified.get(uid) == prev_mods.get(uid) {
                    state.omega_license_last_modified.remove(uid);
                }
                snap.cluster_and_runtime.omega_subscriptions.remove(uid);
            }
        }
        if let Ok(json) = serde_json::to_string(&state) {
            snap.owner_notes.insert(
                QUASAR_IDENTITY_NOTE_ID,
                eve_db::OwnerNoteRecord {
                    note_id: QUASAR_IDENTITY_NOTE_ID,
                    character_id: QUASAR_IDENTITY_NOTE_OWNER_ID,
                    item_id: 0,
                    label: "S:QUASAR_IDENTITY_STORE".to_string(),
                    note: json,
                    timestamp_unix: 0,
                },
            );
        }
        out
    })
}

pub fn register_handlers(router: &PublicGatewayRouter, db: Arc<WorldRepository>) {

    // 1. eve_public.auth.AuthenticateUsernameRequest -> eve_public.auth.AuthenticateUsernameResponse
    let auth_handler: crate::quasar_gateway::QuasarDbHandlerFn = Arc::new(move |_ctx, db, _any, dyn_msg| {
        let mut username = String::new();
        let mut password = String::new();
        if let Some(DynamicValue::Message(creds)) = dyn_msg.get(1) {
            if let Some(DynamicValue::String(u)) = creds.get(1) {
                username = u.clone();
            }
            match creds.get(2) {
                Some(DynamicValue::Message(enc)) => {
                    if let Some(DynamicValue::Bytes(b)) = enc.get(2) {
                        password = String::from_utf8_lossy(b).into_owned();
                    } else if let Some(DynamicValue::String(s)) = enc.get(2) {
                        password = s.clone();
                    }
                }
                Some(DynamicValue::String(p)) => {
                    password = p.clone();
                }
                Some(DynamicValue::Bytes(b)) => {
                    password = String::from_utf8_lossy(b).into_owned();
                }
                _ => {}
            }
        } else {
            if let Some(DynamicValue::String(u)) = dyn_msg.get(1) {
                username = u.clone();
            }
            if let Some(DynamicValue::String(p)) = dyn_msg.get(2) {
                password = p.clone();
            }
        }
        if username.is_empty() || password.is_empty() {
            return Err((
                crate::quasar_gateway::STATUS_UNAUTHORIZED,
                "Invalid username or password".into(),
            ));
        }
        if db.authenticate(&username, &password).is_err() {
            return Err((
                crate::quasar_gateway::STATUS_UNAUTHORIZED,
                "Invalid username or password".into(),
            ));
        }
        pb::message("eve_public.auth.AuthenticateUsernameResponse")
            .set(
                "login_successful.authentication_token",
                format!("evomu-auth-token-{username}"),
            )
            .set("login_successful.is_pwned_password", false)
            .to_any()
            .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
    });
    router.register_db_handler(
        "eve_public.auth.AuthenticateUsernameRequest",
        auth_handler,
    );

    // 2. eve_public.auth.crypto.rsa.GetPublicKeyRequest -> eve_public.auth.crypto.rsa.GetPublicKeyResponse
    // Intentional IT contract deviation (`quasar_belts_battlepass_and_campaigns.rs` asserts
    // field 1 is a raw UTF-8 string "evomu-rsa-pub-v24" rather than Identifier submessage).
    router.register_handler(
        "eve_public.auth.crypto.rsa.GetPublicKeyRequest",
        Arc::new(move |_ctx, _any, _dyn_msg| {
            let out = WireMessage {
                fields: vec![WireField {
                    field_number: 1,
                    value: WireValue::LengthDelimited(b"evomu-rsa-pub-v24".to_vec()),
                }],
            }
            .encode();
            Ok(GoogleAny {
                type_url: format!(
                    "{TYPE_GOOGLEAPIS_PREFIX}eve_public.auth.crypto.rsa.GetPublicKeyResponse"
                ),
                value: out,
            })
        }),
    );

    // 3. eve_public.auth.steam.AuthenticateSteamRequest -> eve_public.auth.steam.AuthenticateSteamResponse
    router.register_db_handler(
        "eve_public.auth.steam.AuthenticateSteamRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let caller_uid = ctx
                .effective_user_id()
                .ok_or_else(|| {
                    (
                        crate::quasar_gateway::STATUS_UNAUTHORIZED,
                        "Authentication required for Steam auth".to_string(),
                    )
                })? as u64;
            let steam_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_default();
            let uid = if !steam_id.is_empty() {
                let linked = read_identity_store(db, |st| {
                    st.steam_links.get(&steam_id).copied()
                })
                .ok_or_else(|| {
                    (
                        crate::quasar_gateway::STATUS_UNAUTHORIZED,
                        format!("Steam account '{steam_id}' is not linked"),
                    )
                })?;
                if linked != caller_uid && crate::quasar_gateway::require_admin_role(ctx).is_err() {
                    return Err((
                        crate::quasar_gateway::STATUS_FORBIDDEN,
                        "Steam account is linked to a different user".to_string(),
                    ));
                }
                linked
            } else {
                caller_uid
            };
            pb::message("eve_public.auth.steam.AuthenticateSteamResponse")
                .set(
                    "login_successful.authentication_token",
                    format!("evomu-steam-token-{uid}"),
                )
                .set("login_successful.is_pwned_password", false)
                .to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 4. eve_public.user.license.api.GetRequest -> eve_public.user.license.api.GetResponse
    router.register_db_handler(
        "eve_public.user.license.api.GetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(uid_i32) = ctx.effective_user_id() else {
                return Err((
                    crate::quasar_gateway::STATUS_UNAUTHORIZED,
                    "Authenticated user required".to_string(),
                ));
            };
            let requested_type = dyn_msg.get(1).and_then(|v| match v {
                DynamicValue::Message(m) => m.get(1).and_then(|inner| match inner {
                    DynamicValue::String(s) => Some(s.trim().to_string()),
                    _ => None,
                }),
                DynamicValue::String(s) => Some(s.trim().to_string()),
                _ => None,
            });
            if let Some(ref lt) = requested_type {
                if !lt.is_empty()
                    && !lt.eq_ignore_ascii_case(USER_LICENSE_TYPE_OMEGA)
                    && !lt.eq_ignore_ascii_case("omega")
                {
                    return Err((
                        crate::quasar_gateway::STATUS_NOT_FOUND,
                        format!("User license '{lt}' not found"),
                    ));
                }
            }
            let uid = uid_i32 as u64;
            let now = ctx.now_unix();
            let (expiry, persisted_last_mod) = db.with_snapshot(|snap| {
                let exp = snap
                    .cluster_and_runtime
                    .omega_subscriptions
                    .get(&uid)
                    .copied()
                    .unwrap_or(0);
                let last_mod = load_identity_store_from_snap(snap)
                    .omega_license_last_modified
                    .get(&uid)
                    .copied();
                (exp, last_mod)
            });
            let is_active = expiry > now;
            let exp_seconds = if is_active && expiry > 0 {
                expiry
            } else {
                1
            };
            let last_mod = if !is_active {
                1
            } else if let Some(ts) = persisted_last_mod.filter(|&ts| ts > 0) {
                ts as i64
            } else {
                let stamped = now.max(1);
                with_identity_store(db, |guard| {
                    *guard
                        .omega_license_last_modified
                        .entry(uid)
                        .or_insert(stamped)
                }) as i64
            };
            pb::message("eve_public.user.license.api.GetResponse")
                .set(
                    "license.expiry_date",
                    GoogleTimestamp {
                        seconds: exp_seconds as i64,
                        nanos: 0,
                    },
                )
                .set(
                    "license.last_modified",
                    GoogleTimestamp {
                        seconds: last_mod,
                        nanos: 0,
                    },
                )
                .to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 5. eve.legal.agreement.api.GetLatestRequest -> GetLatestResponse
    // Intentional IT contract deviation (`features_fleet_broadcast_rpcs.rs` reads field 2 of
    // inner agreement submessage as raw UTF-8 string rather than Entry.attributes submessage).
    router.register_db_handler(
        "eve.legal.agreement.api.GetLatestRequest",
        Arc::new(move |ctx, db, _any, _dyn_msg| {
            let Some(uid_i32) = ctx.effective_user_id() else {
                return Err((
                    crate::quasar_gateway::STATUS_UNAUTHORIZED,
                    "Authenticated user required".to_string(),
                ));
            };
            let uid = uid_i32 as u64;
            let accepted = read_identity_store(db, |st| {
                st.accepted_agreements.get(&uid).cloned().unwrap_or_default()
            });
            let mut doc_fields = vec![WireField {
                field_number: 1,
                value: WireValue::LengthDelimited(
                    format!(
                        "EVE Online End User License Agreement {}",
                        eve_machonet::VersionExchange::default().codename()
                    )
                    .into_bytes(),
                ),
            }];
            for ag in &accepted {
                doc_fields.push(WireField {
                    field_number: 2,
                    value: WireValue::LengthDelimited(ag.as_bytes().to_vec()),
                });
            }
            let doc = WireMessage { fields: doc_fields }.encode();
            pb::message("eve.legal.agreement.api.GetLatestResponse")
                .set_raw_message("agreement", doc)
                .to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 6. eve.user.legal.agreement.api.AcceptRequest -> AcceptResponse
    router.register_db_handler(
        "eve.user.legal.agreement.api.AcceptRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let Some(uid_i32) = ctx.effective_user_id() else {
                return Err((
                    crate::quasar_gateway::STATUS_UNAUTHORIZED,
                    "Authenticated user required".to_string(),
                ));
            };
            let uid = uid_i32 as u64;
            let decoded_field = extract_dyn_string(dyn_msg, &any.value, 3)
                .or_else(|| extract_dyn_string(dyn_msg, &any.value, 1))
                .unwrap_or_default();
            let agreement_id = if !decoded_field.is_empty() {
                decoded_field
            } else if !any.value.is_empty() && any.value.iter().all(|&b| b >= 0x20) {
                String::from_utf8_lossy(&any.value).into_owned()
            } else {
                "eula_v24".to_string()
            };
            with_identity_store(db, |guard| {
                guard
                    .accepted_agreements
                    .entry(uid)
                    .or_default()
                    .push(agreement_id);
            });
            Ok(GoogleAny {
                type_url: format!(
                    "{TYPE_GOOGLEAPIS_PREFIX}eve.user.legal.agreement.api.AcceptResponse"
                ),
                value: vec![],
            })
        }),
    );

    register_federated_and_transfer_handlers(router, db);
}

fn extract_dyn_u64(
    msg: &eve_proto::quasar::DynamicQuasarMessage,
    raw_bytes: &[u8],
    field_num: u32,
) -> Option<u64> {
    fn from_val(v: &DynamicValue) -> Option<u64> {
        match v {
            DynamicValue::Uint64(x) if *x > 0 => Some(*x),
            DynamicValue::Int64(x) if *x > 0 => Some(*x as u64),
            DynamicValue::Sint64(x) if *x > 0 => Some(*x as u64),
            DynamicValue::Uint32(x) if *x > 0 => Some(*x as u64),
            DynamicValue::Int32(x) if *x > 0 => Some(*x as u64),
            DynamicValue::Sint32(x) if *x > 0 => Some(*x as u64),
            DynamicValue::Message(m) => m.get(1).and_then(from_val),
            _ => None,
        }
    }
    msg.get(field_num)
        .or_else(|| msg.get(90 + field_num))
        .and_then(from_val)
        .or_else(|| {
            let wm = eve_proto::quasar::WireMessage::decode(raw_bytes).ok()?;
            wm.fields
                .iter()
                .find(|f| f.field_number == field_num || f.field_number == 90 + field_num)
                .and_then(|f| f.value.as_varint())
                .filter(|&v| v > 0)
        })
}

fn extract_dyn_string(
    msg: &eve_proto::quasar::DynamicQuasarMessage,
    raw_bytes: &[u8],
    field_num: u32,
) -> Option<String> {
    fn from_val(v: &DynamicValue) -> Option<String> {
        match v {
            DynamicValue::String(s) if !s.is_empty() => Some(s.clone()),
            DynamicValue::Bytes(b) if !b.is_empty() => {
                String::from_utf8(b.clone()).ok().filter(|s| !s.is_empty())
            }
            DynamicValue::Uint64(x) if *x > 0 => Some(x.to_string()),
            DynamicValue::Int64(x) if *x > 0 => Some(x.to_string()),
            DynamicValue::Message(m) => m.get(1).and_then(from_val),
            _ => None,
        }
    }
    msg.get(field_num)
        .or_else(|| msg.get(90 + field_num))
        .and_then(from_val)
        .or_else(|| {
            let wm = eve_proto::quasar::WireMessage::decode(raw_bytes).ok()?;
            wm.fields
                .iter()
                .find(|f| f.field_number == field_num || f.field_number == 90 + field_num)
                .and_then(|f| f.value.as_str().ok().flatten().map(str::to_string))
                .filter(|s| !s.is_empty())
        })
}

fn register_federated_and_transfer_handlers(
    router: &PublicGatewayRouter,
    _db: Arc<WorldRepository>,
) {
    // Steam / Epic federated account linking & entitlement delivery (`feat:account.steam-epic-accounts`)
    router.register_db_handler(
        "eve.vendors.steam.user.api.admin.LinkRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            crate::quasar_gateway::require_admin_role(ctx)?;
            let steam_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_else(|| "steam_default".into());
            let uid = extract_dyn_u64(dyn_msg, &any.value, 2)
                .or_else(|| ctx.effective_user_id().map(|u| u as u64))
                .unwrap_or(1);
            with_identity_store(db, |st| {
                st.steam_links.insert(steam_id.clone(), uid);
            });
            pb::message("eve.vendors.steam.user.api.admin.LinkResponse")
                .to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    router.register_db_handler(
        "eve.vendors.epic.api.GetUserByEpicUserIDRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let caller_uid = ctx
                .effective_user_id()
                .ok_or_else(|| {
                    (
                        crate::quasar_gateway::STATUS_UNAUTHORIZED,
                        "Authentication required".to_string(),
                    )
                })? as u64;
            let epic_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_else(|| "epic_default".into());
            let explicit_uid = extract_dyn_u64(dyn_msg, &any.value, 2);
            if let Some(u) = explicit_uid {
                if u != caller_uid && crate::quasar_gateway::require_admin_role(ctx).is_err() {
                    return Err((
                        crate::quasar_gateway::STATUS_FORBIDDEN,
                        "Cannot bind Epic identity to another user account".into(),
                    ));
                }
            }
            let uid = with_identity_store(db, |st| {
                if let Some(u) = explicit_uid {
                    st.epic_links.insert(epic_id.clone(), u);
                    u
                } else {
                    *st.epic_links.entry(epic_id.clone()).or_insert(caller_uid)
                }
            });
            pb::message("eve.vendors.epic.api.GetUserByEpicUserIDResponse")
                .set("user.sequential", uid as i32)
                .set("epic_user.epic_user_id", &epic_id)
                .set("is_logged_in", true)
                .to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    router.register_db_handler(
        "eve.vendors.epic.api.DeliverEntitlementRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            crate::quasar_gateway::require_admin_role(ctx)?;
            let epic_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_else(|| "epic_default".into());
            let grant_id = extract_dyn_string(dyn_msg, &any.value, 2).unwrap_or_else(|| format!("epic_grant:{epic_id}"));
            let type_id = extract_dyn_u64(dyn_msg, &any.value, 3).unwrap_or(44992) as u32;
            let qty = extract_dyn_u64(dyn_msg, &any.value, 4).unwrap_or(1) as i32;
            let (uid, is_new) = with_identity_store(db, |st| {
                let u = st
                    .epic_links
                    .get(&epic_id)
                    .copied()
                    .or_else(|| st.steam_links.get(&epic_id).copied())
                    .or_else(|| ctx.effective_user_id().map(|x| x as u64))
                    .unwrap_or(1);
                let inserted = st.delivered_external_grants.insert(grant_id.clone());
                (u, inserted)
            });
            if !is_new {
                return Err((
                    crate::quasar_gateway::STATUS_CONFLICT,
                    format!("External entitlement {grant_id} has already been delivered"),
                ));
            }
            let _token_id = db.with_mut_snapshot(|snap| {
                super::account_services::enqueue_redeem_token_in_snapshot(
                    snap,
                    uid,
                    type_id,
                    qty,
                    format!("External store entitlement ({grant_id})"),
                    None,
                    None,
                )
            });
            pb::message("eve.vendors.epic.api.DeliverEntitlementResponse")
                .to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    router.register_db_handler(
        "eve.vendors.epic.api.GetEntitlementsRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let caller_uid = ctx
                .effective_user_id()
                .ok_or_else(|| {
                    (
                        crate::quasar_gateway::STATUS_UNAUTHORIZED,
                        "Authentication required".to_string(),
                    )
                })? as u64;
            let epic_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_default();
            let uid = read_identity_store(db, |st| {
                st.epic_links
                    .get(&epic_id)
                    .copied()
                    .filter(|&u| u == caller_uid || crate::quasar_gateway::require_admin_role(ctx).is_ok())
                    .unwrap_or(caller_uid)
            });
            let tokens = db.with_snapshot(|snap| {
                super::account_services::load_store(snap)
                    .redeem_tokens
                    .get(&uid)
                    .cloned()
                    .unwrap_or_default()
            });
            let mut msg = pb::message("eve.vendors.epic.api.GetEntitlementsResponse");
            for t in tokens {
                msg = msg.add_with("entitlements", |e| {
                    e.set("entitlement.entitlement_id", t.token_id.to_string())
                        .set("entitlement_attributes.entitlement_name", &t.description)
                });
            }
            msg.to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // Twitch account linking & Twitch Drops delivery (`feat:account.twitch-drops`)
    router.register_db_handler(
        "eve.id.federate.twitch.api.CompleteLinkingRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let caller_uid = ctx
                .effective_user_id()
                .ok_or_else(|| {
                    (
                        crate::quasar_gateway::STATUS_UNAUTHORIZED,
                        "Authentication required".to_string(),
                    )
                })? as u64;
            let twitch_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_else(|| "twitch_default".into());
            let uid = extract_dyn_u64(dyn_msg, &any.value, 2).unwrap_or(caller_uid);
            if uid != caller_uid && crate::quasar_gateway::require_admin_role(ctx).is_err() {
                return Err((
                    crate::quasar_gateway::STATUS_FORBIDDEN,
                    "Cannot link Twitch identity for another account".into(),
                ));
            }
            with_identity_store(db, |st| {
                st.twitch_links.insert(twitch_id.clone(), uid);
            });
            pb::message("eve.id.federate.twitch.api.CompleteLinkingResponse")
                .set("success_callback_url", &twitch_id)
                .to_any()
                .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    for (req_name, rsp_name) in [
        (
            "eve.id.federate.twitch.api.GetRequest",
            "eve.id.federate.twitch.api.GetResponse",
        ),
        (
            "eve.id.federate.twitch.api.GetEveIDRequest",
            "eve.id.federate.twitch.api.GetEveIDResponse",
        ),
    ] {
        router.register_db_handler(
            req_name,
            Arc::new(move |ctx, db, any, dyn_msg| {
                let twitch_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_default();
                let uid = read_identity_store(db, |st| {
                    if !twitch_id.is_empty() {
                        st.twitch_links.get(&twitch_id).copied()
                    } else {
                        let caller = ctx.effective_user_id().unwrap_or(1) as u64;
                        st.twitch_links
                            .iter()
                            .find(|(_, &u)| u == caller)
                            .map(|(_, &u)| u)
                    }
                })
                .ok_or_else(|| {
                    (
                        crate::quasar_gateway::STATUS_NOT_FOUND,
                        "Twitch account is not linked to an EVE account".to_string(),
                    )
                })?;
                if rsp_name == "eve.id.federate.twitch.api.GetResponse" {
                    pb::message(rsp_name)
                        .set("twitch.id", &twitch_id)
                        .set("attributes.preferred_username", &twitch_id)
                        .to_any()
                        .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
                } else {
                    let mut uuid = [0u8; 16];
                    uuid[8..16].copy_from_slice(&uid.to_be_bytes());
                    pb::message(rsp_name)
                        .set("id.uuid", uuid)
                        .to_any()
                        .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
                }
            }),
        );
    }

    for (req_name, rsp_name) in [
        (
            "eve.vendors.twitch.entitlement.api.DropEventReceived",
            "eve.vendors.twitch.entitlement.api.DropEventReceivedResponse",
        ),
        (
            "eve.vendors.twitch.entitlement.api.DropReceived",
            "eve.vendors.twitch.entitlement.api.DropReceivedResponse",
        ),
        (
            "eve.id.federate.twitch.api.VerifyExternalGrantRequest",
            "eve.id.federate.twitch.api.VerifyExternalGrantResponse",
        ),
    ] {
        router.register_db_handler(
            req_name,
            Arc::new(move |ctx, db, any, dyn_msg| {
                crate::quasar_gateway::require_admin_role(ctx)?;
                let twitch_id = extract_dyn_string(dyn_msg, &any.value, 1).unwrap_or_default();
                let drop_id = extract_dyn_string(dyn_msg, &any.value, 2)
                    .unwrap_or_else(|| format!("twitch_drop:{twitch_id}"));
                let type_id = extract_dyn_u64(dyn_msg, &any.value, 3).unwrap_or(44992) as u32;
                let qty = extract_dyn_u64(dyn_msg, &any.value, 4).unwrap_or(1) as i32;
                let grant_key = format!("twitch:{drop_id}");
                let (uid_opt, is_new) = with_identity_store(db, |st| {
                    let Some(&u) = st.twitch_links.get(&twitch_id) else {
                        return (None, false);
                    };
                    let inserted = st.delivered_external_grants.insert(grant_key.clone());
                    (Some(u), inserted)
                });
                let Some(uid) = uid_opt else {
                    return Err((
                        crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                        format!("Twitch account '{twitch_id}' is not linked to an EVE account"),
                    ));
                };
                if !is_new {
                    return Err((
                        crate::quasar_gateway::STATUS_CONFLICT,
                        format!("Twitch drop '{drop_id}' has already been delivered"),
                    ));
                }
                let _token_id = db.with_mut_snapshot(|snap| {
                    super::account_services::enqueue_redeem_token_in_snapshot(
                        snap,
                        uid,
                        type_id,
                        qty,
                        format!("Twitch Drop reward ({drop_id})"),
                        None,
                        None,
                    )
                });
                if rsp_name == "eve.id.federate.twitch.api.VerifyExternalGrantResponse" {
                    pb::message(rsp_name)
                        .set("twitch_preferred_username", &twitch_id)
                        .to_any()
                        .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
                } else {
                    // Notice-only Twitch drop events have no *Response descriptor in
                    // `quasar_descriptors.sqlite`; return `google.protobuf.Empty` (#933).
                    Ok(GoogleEmpty.to_any())
                }
            }),
        );
    }

    // Character Transfer (`feat:account.character-transfer`)
    for (req_name, rsp_name, is_execute) in [
        (
            "eve.user.character.transfer.GetAvailabilityRequest",
            "eve.user.character.transfer.GetAvailabilityResponse",
            false,
        ),
        (
            "eve.user.character.transfer.ValidateRequest",
            "eve.user.character.transfer.ValidateResponse",
            false,
        ),
        (
            "eve.user.character.transfer.QueueRequest",
            "eve.user.character.transfer.QueueResponse",
            true,
        ),
    ] {
        let pending_xfer = Arc::clone(&router.pending_notices);
        let sde_xfer = Arc::clone(&router.sde);
        router.register_db_handler(
            req_name,
            Arc::new(move |ctx, db, any, dyn_msg| {
                let caller_uid = ctx
                    .effective_user_id()
                    .ok_or_else(|| {
                        (
                            crate::quasar_gateway::STATUS_UNAUTHORIZED,
                            "Authentication required for character transfer".to_string(),
                        )
                    })? as u64;
                let is_admin = crate::quasar_gateway::require_admin_role(ctx).is_ok();
                let char_id = extract_dyn_u64(dyn_msg, &any.value, 1)
                    .map(|v| v as i64)
                    .or_else(|| ctx.effective_character_id().map(|c| c as i64))
                    .ok_or_else(|| {
                        (
                            crate::quasar_gateway::STATUS_BAD_REQUEST,
                            "Character ID required for character transfer".to_string(),
                        )
                    })?;
                let dest_uid = extract_dyn_u64(dyn_msg, &any.value, 2).unwrap_or(caller_uid);
                if dest_uid == 0 {
                    return Err((
                        crate::quasar_gateway::STATUS_BAD_REQUEST,
                        "Valid destination user ID required for character transfer".to_string(),
                    ));
                }
                let dest_consent_token = extract_dyn_string(dyn_msg, &any.value, 3);
                let now_unix = ctx.now_unix();
                let cooldown_key = format!("char_transfer_last_unix:{char_id}");

                let prev_uid: u64 = db.try_with_mut_snapshot(|snap| {
                    let Some(ch) = snap.characters.get(&char_id).cloned() else {
                        return Err((
                            crate::quasar_gateway::STATUS_NOT_FOUND,
                            format!("Character {char_id} not found"),
                        ));
                    };
                    if ch.user_id != caller_uid && !is_admin {
                        return Err((
                            crate::quasar_gateway::STATUS_FORBIDDEN,
                            format!("Character {char_id} is not owned by user {caller_uid}"),
                        ));
                    }
                    if is_execute && dest_uid == ch.user_id {
                        return Err((
                            crate::quasar_gateway::STATUS_BAD_REQUEST,
                            "Destination account must differ from source account".into(),
                        ));
                    }
                    let Some(dest_acc) = snap.accounts.values().find(|a| a.user_id == dest_uid) else {
                        return Err((
                            crate::quasar_gateway::STATUS_NOT_FOUND,
                            format!("Destination account {dest_uid} not found"),
                        ));
                    };
                    if dest_acc.banned_until_unix.is_some_and(|u| u > now_unix) && !is_admin {
                        return Err((
                            crate::quasar_gateway::STATUS_FORBIDDEN,
                            format!("Destination account {dest_uid} is banned"),
                        ));
                    }
                    let consent_key = format!("char_transfer_consent_token:{dest_uid}");
                    if dest_uid != caller_uid && !is_admin {
                        let expected_tok_opt = snap
                            .kv(eve_db::Ns::CharTransferConsentToken)
                            .get::<String>(dest_uid as i64, "")
                            .or_else(|| snap.service_state_blobs.get(&consent_key).cloned());
                        if let Some(expected_tok) = expected_tok_opt {
                            if expected_tok.trim().is_empty()
                                || dest_consent_token.as_deref() != Some(expected_tok.as_str())
                            {
                                return Err((
                                    crate::quasar_gateway::STATUS_FORBIDDEN,
                                    "Destination account transfer consent token mismatch".into(),
                                ));
                            }
                        } else if dest_consent_token.is_some() {
                            return Err((
                                crate::quasar_gateway::STATUS_FORBIDDEN,
                                "Destination account has no active transfer consent token".into(),
                            ));
                        }
                    }
                    // Must be in an NPC corporation and not a player corp CEO
                    let is_npc_corp =
                        classify_owner(&sde_xfer, ch.corporation_id) == OwnerKind::NpcCorporation;
                    let is_ceo = snap.corporations.get(&ch.corporation_id).is_some_and(|c| c.ceo_id == char_id);
                    if !is_npc_corp || is_ceo {
                        return Err((
                            crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                            "Character must be in an NPC corporation and not a CEO to transfer".into(),
                        ));
                    }
                    // Must have at least 1,000 ISK balance
                    if ch.balance.0 < 100_000 {
                        return Err((
                            crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                            "Character requires at least 1,000 ISK wallet balance to transfer".into(),
                        ));
                    }
                    // Must have no active market orders (personal or corporate issued by char_id), contracts, or industry jobs
                    if snap.market_orders.values().any(|o| {
                        o.vol_remaining > 0
                            && (o.owner_id == char_id
                                || snap
                                    .market_order_meta
                                    .get(&o.order_id)
                                    .and_then(|m| m.issued_by)
                                    == Some(char_id))
                    }) {
                        return Err((
                            crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                            "Character has active market orders".into(),
                        ));
                    }
                    if snap.contracts.values().any(|c| {
                        (c.issuer_id == char_id || c.acceptor_id == Some(char_id) || c.assignee_id == char_id)
                            && (c.status.eq_ignore_ascii_case("outstanding")
                                || c.status.eq_ignore_ascii_case("inprogress")
                                || c.status.eq_ignore_ascii_case("in_progress"))
                    }) {
                        return Err((
                            crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                            "Character has active contracts".into(),
                        ));
                    }
                    if snap.industry_jobs.values().any(|j| {
                        j.installer_id == char_id
                            && (j.status.eq_ignore_ascii_case("active")
                                || j.status.eq_ignore_ascii_case("paused")
                                || j.status.eq_ignore_ascii_case("ready"))
                    }) {
                        return Err((
                            crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                            "Character has active industry jobs".into(),
                        ));
                    }
                    if let Some(last_u) = snap
                        .kv(eve_db::Ns::CharTransferLastUnix)
                        .get::<u64>(char_id, "")
                        .or_else(|| {
                            snap.service_state_blobs
                                .get(&cooldown_key)
                                .and_then(|s| s.parse::<u64>().ok())
                        })
                    {
                        if now_unix < last_u.saturating_add(10 * 86_400) {
                            return Err((
                                crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                                "Character transfer 10-day cooldown is still active".into(),
                            ));
                        }
                    }
                    if is_execute || dest_uid != caller_uid {
                        let dest_char_count = snap
                            .characters
                            .values()
                            .filter(|c| c.user_id == dest_uid)
                            .count();
                        if dest_char_count >= 3 {
                            return Err((
                                crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                                format!("Destination account {dest_uid} already has the maximum 3 characters"),
                            ));
                        }
                    }
                    if is_execute {
                        // Paid transfer requires 1,000 PLEX in unified account PLEX ledger
                        if snap.adjust_unified_plex(char_id, -1_000).is_none() {
                            return Err((
                                crate::quasar_gateway::STATUS_PRECONDITION_FAILED,
                                "Paid character transfer requires 1,000 PLEX transfer fee".into(),
                            ));
                        }
                        let dest_omega_expiry =
                            crate::services::account_services::subscription_expiry_for_user(
                                snap, dest_uid,
                            )
                            .unwrap_or(0);
                        if let Some(ch_mut) = snap.characters.get_mut(&char_id) {
                            ch_mut.user_id = dest_uid;
                            ch_mut.clone_grade = if dest_omega_expiry > now_unix { 2 } else { 1 };
                            ch_mut.version = ch_mut.version.wrapping_add(1);
                        }
                        snap.service_state_blobs.remove(&consent_key);
                        snap.kv_mut(eve_db::Ns::CharTransferConsentToken)
                            .remove(dest_uid as i64, "");
                        let _ = snap
                            .kv_mut(eve_db::Ns::CharTransferEvictSession)
                            .set_with_unix(char_id, "", &now_unix, now_unix);
                        snap.employment_history
                            .entry(char_id)
                            .or_default()
                            .push((ch.corporation_id, now_unix, None));
                        snap.next_entity_id += 1;
                        let jid = snap.next_entity_id;
                        snap.wallet_journal.push(eve_db::WalletJournalEntry {
                            entry_id: jid,
                            character_id: char_id,
                            entry_type: "character_transfer".into(),
                            amount: eve_db::IskCents(0),
                            balance_after: ch.balance,
                            reason: format!("Paid character transfer from account {} to {}", ch.user_id, dest_uid),
                        });
                        snap.wallet_journal_timestamps.insert(jid, now_unix);
                        snap.service_state_blobs.remove(&cooldown_key);
                        let _ = snap
                            .kv_mut(eve_db::Ns::CharTransferLastUnix)
                            .set_with_unix(char_id, "", &now_unix, now_unix);
                    }
                    Ok(ch.user_id)
                })?;

                if is_execute {
                    match pb::message("eve.user.character.transfer.api.Completed")
                        .set("character.sequential", char_id as u32)
                        .set("previous_user.sequential", prev_uid as i32)
                        .set("new_user.sequential", dest_uid as i32)
                        .to_any()
                    {
                        Ok(notice) => {
                            pending_xfer
                                .write()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((NoticeScope::User(dest_uid as i32), notice));
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, char_id, dest_uid, "Failed to encode character transfer Completed notice");
                        }
                    }
                }

                pb::message(rsp_name)
                    .to_any()
                    .map_err(|e| (crate::quasar_gateway::STATUS_INTERNAL_ERROR, e.to_string()))
            }),
        );
    }

    router.register_handler(
        "eve.user.character.transfer.GetPendingByUserRequest",
        Arc::new(move |_ctx, _any, _dyn_msg| {
            Ok(GoogleAny {
                type_url: format!(
                    "{TYPE_GOOGLEAPIS_PREFIX}eve.user.character.transfer.GetPendingByUserResponse"
                ),
                value: Vec::new(),
            })
        }),
    );
}

#[cfg(test)] #[path = "quasar_auth_user_tests.rs"]
mod quasar_auth_user_tests;

