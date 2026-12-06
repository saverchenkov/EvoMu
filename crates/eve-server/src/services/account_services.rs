//! `account_services` — account-level services split out of `auth_cache`: playtime accounting
//! (`authentication.AccruedTime/AmUnderage`, `userSvc.GetSessionPlaytimeMinutes`), redeem tokens
//! (`userSvc.GetRedeemTokens/ClaimRedeemTokens/TrashRedeemTokens/ReverseRedeem`, GM-only
//! `CreateRedeemTokenQA`), and Kiring (China) paths reported disabled for Tranquility.
//!
//! Note: `petitioner.*` handlers have been modularly extracted to `crate::services::petitioner_ops`.
//!
//! Self-contained (own side store) so it can be hooked into `auth_cache::handle` with one line.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub use crate::services::petitioner_ops::{
    default_petition_queue_id, PetitionEntry, CANONICAL_PETITION_CATEGORIES, CANONICAL_PETITION_QUEUES,
};

/// World-sim logoff/disconnect hook inverted from `world-sim` (`pve_content_providers`) into
/// `platform` (`account_services`) via [`register_account_world_sim_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct AccountWorldSimHooks {
    pub handle_character_logoff_or_disconnect: fn(&ServerContext, i64),
}

/// Registers world-sim logoff/disconnect hooks onto `sde` during `ServerContext` initialization.
pub fn register_account_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
    hooks: AccountWorldSimHooks,
) {
    sde.set_runtime_hook(hooks);
}

fn try_account_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Option<std::sync::Arc<AccountWorldSimHooks>> {
    sde.get_runtime_hook::<AccountWorldSimHooks>()
}

/// Private JSON side-store key in `item_custom_names`.
pub const ACCOUNT_SERVICES_STORE_KEY: i64 = -10_000_004;

/// Canonical V24 SDE type IDs for Pilot's Body Resculpt Certificates (category 5, group 1301 `Services`):
/// - `34132`: `Pilot's Body Resculpt Certificate`
/// - `89956`: `Pilot's Body Resculpt Certificate (Untradeable)`
pub const RESCULPT_CERTIFICATE_TYPE_IDS: [u32; 2] = [34132, 89956];

/// Returns `true` when `type_id` is a canonical V24 Pilot's Body Resculpt Certificate.
#[inline]
pub const fn is_resculpt_certificate_type(type_id: u32) -> bool {
    matches!(type_id, 34132 | 89956)
}

pub(crate) fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.to_string(),
        message: message.into(),
        client_error: None,
    }
}

pub(crate) fn req_gm(session: &SessionState, ctx_name: &str) -> Result<(), BridgeRpcError> {
    if session.has_gm_role() {
        Ok(())
    } else {
        Err(BridgeRpcError::insufficient_role(
            eve_machonet::service_roles::ROLE_GM_MASK,
            session.role,
            ctx_name,
            format!("{ctx_name} requires GM/Admin role"),
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedeemTokenEntry {
    pub token_id: i64,
    pub type_id: u32,
    pub quantity: i32,
    pub description: String,
    pub station_id: Option<i64>,
    #[serde(default)]
    pub expire_date_time: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountServicesStore {
    pub next_id: i64,
    #[serde(default)]
    pub next_message_id: i64,
    #[serde(default)]
    pub redeem_tokens: HashMap<u64, Vec<RedeemTokenEntry>>,
    #[serde(default)]
    pub login_start_unix: HashMap<u64, u64>,
    #[serde(default)]
    pub accrued_playtime_secs: HashMap<u64, u64>,
    #[serde(default)]
    pub underage_users: HashSet<u64>,
    #[serde(default)]
    pub petitions: HashMap<i64, PetitionEntry>,
    /// userID -> Omega subscription end (unix seconds). Set only by GM tooling, never by the client.
    #[serde(default)]
    pub subscription_expiry: HashMap<u64, u64>,
    #[serde(default)]
    pub mct_slots: HashMap<u64, Vec<u64>>,
    #[serde(default)]
    pub votes: HashMap<(u64, String), i64>,
    #[serde(default)]
    pub resculpt_pending: HashSet<i64>,
    #[serde(default)]
    pub account_create_date: HashMap<u64, i64>,
    #[serde(default)]
    pub user_countries: HashMap<u64, String>,
    #[serde(default)]
    pub zendesk_disabled: bool,
    #[serde(default)]
    pub disabled_categories: HashSet<i64>,
}

impl AccountServicesStore {
    pub fn alloc_id(&mut self) -> i64 {
        if self.next_id < 600_000 { self.next_id = 600_000; }
        self.next_id += 1;
        self.next_id
    }
    pub fn alloc_message_id(&mut self) -> i64 {
        self.next_message_id += 1;
        self.next_message_id
    }
}

pub fn load_store(snap: &eve_db::WorldStateSnapshot) -> AccountServicesStore {
    snap.item_custom_names
        .get(&ACCOUNT_SERVICES_STORE_KEY)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default()
}

pub fn enqueue_redeem_token_in_snapshot(
    snap: &mut eve_db::WorldStateSnapshot,
    uid: u64,
    type_id: u32,
    quantity: i32,
    description: String,
    station_id: Option<i64>,
    expire_date_time: Option<i64>,
) -> i64 {
    let mut store = load_store(snap);
    let id = store.alloc_id();
    store
        .redeem_tokens
        .entry(uid)
        .or_default()
        .push(RedeemTokenEntry {
            token_id: id,
            type_id,
            quantity,
            description,
            station_id,
            expire_date_time,
        });
    if let Ok(json) = serde_json::to_string(&store) {
        snap.item_custom_names.insert(ACCOUNT_SERVICES_STORE_KEY, json);
    }
    id
}

fn sync_store_omega_subscriptions_to_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    prev_subs: &HashMap<u64, u64>,
    next_subs: &HashMap<u64, u64>,
) {
    for (&uid, &exp) in next_subs {
        if prev_subs.get(&uid).copied() != Some(exp) {
            snap.cluster_and_runtime
                .omega_subscriptions
                .insert(uid, exp);
        }
    }
    for uid in prev_subs.keys() {
        if !next_subs.contains_key(uid) {
            snap.cluster_and_runtime.omega_subscriptions.remove(uid);
        }
    }
}

pub fn with_store<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut eve_db::WorldStateSnapshot, &mut AccountServicesStore) -> R,
) -> R {
    ctx.db.with_mut_snapshot(|snap| {
        let mut store = load_store(snap);
        let prev_subs = store.subscription_expiry.clone();
        let out = f(snap, &mut store);
        sync_store_omega_subscriptions_to_snap(snap, &prev_subs, &store.subscription_expiry);
        if let Ok(json) = serde_json::to_string(&store) {
            snap.item_custom_names.insert(ACCOUNT_SERVICES_STORE_KEY, json);
        }
        out
    })
}

pub(crate) fn try_with_store<T>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut eve_db::WorldStateSnapshot, &mut AccountServicesStore) -> Result<T, BridgeRpcError>,
) -> Result<T, BridgeRpcError> {
    ctx.db.try_with_mut_snapshot(|snap| {
        let mut store = load_store(snap);
        let prev_subs = store.subscription_expiry.clone();
        let out = f(snap, &mut store)?;
        sync_store_omega_subscriptions_to_snap(snap, &prev_subs, &store.subscription_expiry);
        if let Ok(json) = serde_json::to_string(&store) {
            snap.item_custom_names.insert(ACCOUNT_SERVICES_STORE_KEY, json);
        }
        Ok(out)
    })
}

/// Called by `authentication.Login`: starts the playtime accrual window for the account.
pub fn on_login(ctx: &ServerContext, uid: u64) {
    let now = ctx.now_unix();
    with_store(ctx, |snap, store| {
        store.login_start_unix.insert(uid, now);
        store.user_countries.entry(uid).or_insert_with(|| "US".into());
        // Preserve legacy FILETIME or earliest character timestamp when initializing
        // missing `account_created_unix` so upgraded accounts never jump forward to `now`.
        let initial_created_unix = eve_db::accounts::resolve_legacy_account_created_unix(
            snap,
            uid,
            store.account_create_date.get(&uid).copied(),
            now,
        );
        let created_unix = *snap
            .cluster_and_runtime
            .account_created_unix
            .entry(uid)
            .or_insert(initial_created_unix);
        store.account_create_date.entry(uid).or_insert_with(|| {
            eve_db::clock::WallFileTime::from_unix_secs_saturating(created_unix).as_ticks()
        });
    });
}

pub fn set_user_country(ctx: &ServerContext, uid: u64, country: impl Into<String>) {
    with_store(ctx, |_, store| {
        store.user_countries.insert(uid, country.into());
    });
}

/// Called by `authentication.Logout`: folds the session's playtime into the account total.
pub fn on_logout(ctx: &ServerContext, uid: u64) {
    let now = ctx.now_unix();
    with_store(ctx, |_, store| {
        if let Some(start) = store.login_start_unix.remove(&uid) {
            *store.accrued_playtime_secs.entry(uid).or_insert(0) += now.saturating_sub(start);
        }
    });
}

/// One-time startup migration folding legacy Omega expiry JSON maps (`-10_000_004` /
/// `-8_500_000_000_000`) into typed `ClusterAndRuntimeStore.omega_subscriptions`.
/// Performs zero write transactions when already populated or no legacy entries exist.
pub(crate) fn migrate_legacy_omega_subscriptions_if_needed(db: &eve_db::WorldRepository) {
    let missing = db.with_snapshot(|snap| {
        let existing = &snap.cluster_and_runtime.omega_subscriptions;
        let mut to_insert = std::collections::BTreeMap::<u64, u64>::new();
        for (&uid, &exp) in &load_store(snap).subscription_expiry {
            if !existing.contains_key(&uid) {
                to_insert
                    .entry(uid)
                    .and_modify(|cur| *cur = (*cur).max(exp))
                    .or_insert(exp);
            }
        }
        if let Some(note) = snap.owner_notes.get(&-8_500_000_000_000_i64) {
            if let Ok(qstore) =
                serde_json::from_str::<crate::services::quasar_auth_user::QuasarIdentityStore>(
                    &note.note,
                )
            {
                for (&uid, &exp) in &qstore.omega_subscriptions {
                    if !existing.contains_key(&uid) {
                        to_insert
                            .entry(uid)
                            .and_modify(|cur| *cur = (*cur).max(exp))
                            .or_insert(exp);
                    }
                }
            }
        }
        (!to_insert.is_empty()).then_some(to_insert)
    });
    if let Some(to_insert) = missing {
        db.with_mut_snapshot(|snap| {
            for (uid, exp) in to_insert {
                snap.cluster_and_runtime
                    .omega_subscriptions
                    .entry(uid)
                    .or_insert(exp);
            }
        });
    }
}

pub use crate::router::binding::binding_helpers::subscription_expiry_for_user;

/// Reads the account's effective Omega subscription status `(grade, expiry_unix)` strictly
/// read-only from DB snapshots without mutating character rows or emitting notifications.
pub fn read_subscription_state(ctx: &ServerContext, uid: u64) -> (u32, u64) {
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        let exp = subscription_expiry_for_user(snap, uid);
        let target = exp.map(|until| if until > now { 2u32 } else { 1u32 });
        let first_grade = snap
            .characters
            .values()
            .filter(|c| c.user_id == uid)
            .map(|c| c.clone_grade)
            .max();
        (target.or(first_grade).unwrap_or(1), exp.unwrap_or(0))
    })
}

/// Applies the stored Omega expiry to every character on the account: Omega (2) while the
/// expiry is in the future, Alpha (1) once it has passed. Accounts with no recorded expiry keep
/// their characters' current clone grade. Returns `(grade, expiry_unix)`.
pub fn sync_subscription(ctx: &ServerContext, uid: u64) -> (u32, u64) {
    let now = ctx.now_unix();
    let (cids_to_catch_up, needs_mut, read_only_result) = ctx.db.with_snapshot(|snap| {
        let exp = subscription_expiry_for_user(snap, uid);
        let target = exp.map(|until| if until > now { 2u32 } else { 1u32 });
        let lapsed = exp.is_some_and(|until| until <= now);
        let mut catch_up = Vec::new();
        let mut grade_changed = false;
        let mut first_grade = None;
        for ch in snap.characters.values().filter(|c| c.user_id == uid) {
            first_grade.get_or_insert(ch.clone_grade);
            if lapsed && ch.clone_grade >= 2 {
                catch_up.push(ch.character_id);
            }
            if target.is_some_and(|g| ch.clone_grade != g) {
                grade_changed = true;
            }
        }
        (
            catch_up,
            grade_changed,
            (target.or(first_grade).unwrap_or(1), exp.unwrap_or(0)),
        )
    });
    if !needs_mut {
        return read_only_result;
    }
    for cid in cids_to_catch_up {
        crate::services::jump_clone_names::catch_up_skill_queue(ctx, cid);
    }
    let (res_grade, res_exp, changed_grades) = ctx.db.with_mut_snapshot(|snap| {
        let exp = subscription_expiry_for_user(snap, uid);
        let target = exp.map(|until| if until > now { 2u32 } else { 1u32 });
        let mut grade = None;
        let mut changed = Vec::new();
        for ch in snap.characters.values_mut().filter(|c| c.user_id == uid) {
            if let Some(g) = target {
                if ch.clone_grade != g {
                    ch.clone_grade = g;
                    ch.version += 1;
                    changed.push((ch.character_id, g));
                }
            }
            grade.get_or_insert(ch.clone_grade);
        }
        (target.or(grade).unwrap_or(1), exp.unwrap_or(0), changed)
    });
    for (cid, g) in changed_grades {
        crate::services::notify_emitters_skills_trade_godma::emit_subscription_changed_server(ctx, cid, g);
    }
    (res_grade, res_exp)
}

/// Registry dispatch target for `/setomega` and `/setunderage` (`#1193`).
pub(crate) fn dispatch_account_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &crate::router::slash_registry::SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let _ = ServerContext::require_character(session)?;
    req_gm(session, "slash.SlashCmd")?;
    let verb = inv.head_raw;
    let mut parts = inv.rest.split_whitespace();
    let uid = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| {
            err(
                "InvalidSlashArgument",
                format!("Usage: /{verb} <userID> <value>"),
            )
        })?;
    if !ctx
        .db
        .with_snapshot(|s| s.accounts.values().any(|a| a.user_id == uid))
    {
        return Err(err("AccountNotFound", format!("Account {uid} not found")));
    }
    let value = parts.next().unwrap_or("");
    if verb == "setomega" {
        let until = value.parse::<u64>().map_err(|_| {
            err(
                "InvalidSlashArgument",
                "Usage: /setomega <userID> <unixExpiry>",
            )
        })?;
        let (grade, exp) = set_subscription_expiry(ctx, uid, until);
        Ok(PyRep::keyval([
            ("userID", PyRep::Integer(uid as i64)),
            ("cloneGrade", PyRep::Integer(grade as i64)),
            ("subscriptionEndTime", PyRep::Integer(exp as i64)),
        ]))
    } else {
        let flag = matches!(value, "1" | "true");
        set_underage(ctx, uid, flag);
        Ok(PyRep::keyval([
            ("userID", PyRep::Integer(uid as i64)),
            ("underage", PyRep::Bool(flag)),
        ]))
    }
}

/// GM tooling (`/setomega <userID> <unixExpiry>`): records the account's Omega expiry and applies it.
pub fn set_subscription_expiry(ctx: &ServerContext, uid: u64, until: u64) -> (u32, u64) {
    with_store(ctx, |snap, store| {
        // Write directly to typed storage so reverting `/setomega` back to an earlier admin value
        // never gets skipped by stale `store.subscription_expiry` diffing after a Quasar purchase.
        snap.cluster_and_runtime
            .omega_subscriptions
            .insert(uid, until);
        store.subscription_expiry.insert(uid, until);
    });
    crate::services::notify_emitters_skills_trade_godma::emit_subscription_time_update_server(ctx, uid, until);
    sync_subscription(ctx, uid)
}

/// Called by `authentication.Logout` while the character is still bound to the session: persists
fn save_character_location_snapshot_in_db(
    ctx: &ServerContext,
    session: &SessionState,
) -> Option<(u32, i64, bool)> {
    let cid = session.character_id?;
    ctx.db.with_mut_snapshot(|snap| {
        let loc = if let Some(str_id) = session.structure_id {
            crate::router::TransitionLocation::Structure {
                solar_system_id: session.solar_system_id,
                structure_id: str_id,
            }
        } else if let Some(st_id) = session.station_id {
            crate::router::TransitionLocation::Station {
                solar_system_id: session.solar_system_id,
                station_id: st_id,
            }
        } else if let Some(sys) = session.solar_system_id {
            crate::router::TransitionLocation::Space { solar_system_id: sys }
        } else {
            crate::router::TransitionLocation::KeepCurrent
        };
        crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            cid,
            loc,
            None,
            false,
            false,
        )
        .ok()
        .map(|ch| {
            (
                ch.solar_system_id,
                ch.active_ship_id,
                ch.structure_id.is_none() && ch.station_id.is_none(),
            )
        })
    })
}

/// Persists the session's current location on the character and, if the character is in space,
/// removes its ship ball from the system. Returns `(removed_from_space, saved_solar_system_id)`.
pub async fn save_location_and_leave_space(
    ctx: &ServerContext,
    session: &SessionState,
) -> (bool, u32) {
    let Some(cid) = session.character_id else {
        return (false, 0);
    };
    let Some((sys_id, ship_id, in_space)) = save_character_location_snapshot_in_db(ctx, session)
    else {
        return (false, 0);
    };
    let removed = if in_space && ship_id > 0 {
        if let Some(hooks) = try_account_world_sim_hooks(&ctx.sde) {
            (hooks.handle_character_logoff_or_disconnect)(ctx, cid);
        }
        true
    } else {
        false
    };
    (removed, sys_id)
}

fn perform_character_logout_and_teardown(
    ctx: &ServerContext,
    session: &mut SessionState,
    full_logout: bool,
) -> (bool, u32) {
    let cid_opt = session.character_id;
    let loc_info = save_character_location_snapshot_in_db(ctx, session);
    let (removed_from_space, saved_sys) = loc_info
        .map(|(sys_id, ship_id, in_space)| (in_space && ship_id > 0, sys_id))
        .unwrap_or((false, 0));
    if let Some(cid) = cid_opt {
        ctx.logout_character_sync(cid, Some(&mut *session));
        crate::quasar_gateway::isolate_side_effect(
            "account_services.logout.pause_milestone_playtime",
            || {
                crate::services::campaigns_and_milestones::playtime::pause_milestone_playtime(
                    &ctx.db,
                    cid,
                    ctx.now_unix(),
                );
            },
        );
    }
    if full_logout {
        if let Some(uid) = session.user_id {
            on_logout(ctx, uid);
            ctx.db.release_online_lock(uid, session.session_id);
        }
        ctx.release_session_bindings(session.session_id);
        ctx.quasar_gateway.unsubscribe_session(session.session_id);
        session.user_id = None;
        session.role = 0;
    } else {
        if let Some(uid) = session.user_id {
            let _ = ctx
                .db
                .acquire_online_lock(uid, session.session_id, None, true, ctx.now_unix());
        }
        ctx.release_session_bindings(session.session_id);
    }
    session.clear_character();
    (removed_from_space, saved_sys)
}

/// GM tooling: flags/unflags an account as underage (reported by `authentication.AmUnderage`).
pub fn set_underage(ctx: &ServerContext, uid: u64, flag: bool) {
    with_store(ctx, |_, store| {
        if flag {
            store.underage_users.insert(uid);
        } else {
            store.underage_users.remove(&uid);
        }
    });
}

/// Returns `Some(result)` for the RPCs owned by this module, `None` otherwise.
pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep], kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if (service, method) == ("authentication", "Logout") {
        let (removed_from_space, saved_sys) =
            perform_character_logout_and_teardown(ctx, session, true);
        return Some(Ok(PyRep::keyval([
            ("loggedOut", PyRep::Bool(true)),
            ("removedFromSpace", PyRep::Bool(removed_from_space)),
            ("savedSolarSystemID", PyRep::Integer(saved_sys as i64)),
        ])));
    }
    if (service, method) == ("userSvc", "UserLogOffCharacter") {
        let _ = match ServerContext::require_character(session) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let _ = perform_character_logout_and_teardown(ctx, session, false);
        return Some(Ok(PyRep::Bool(true)));
    }
    if (service, method) == ("multiLoginBlocker", "Login") {
        let uid = match ServerContext::require_auth(session) {
            Ok(u) => u,
            Err(e) => return Some(Err(e)),
        };
        let now_unix = ctx.now_unix();
        let raw_hash = if args.len() == 1 {
            args.first()
        } else if args.is_empty() {
            kwargs
                .get("computerhash")
                .or_else(|| kwargs.get("computerHash"))
        } else {
            return Some(Err(err(
                "InvalidComputerHash",
                "multiLoginBlocker.Login expects a single computerhash argument",
            )));
        };
        let computer_hash = match raw_hash {
            Some(PyRep::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
            Some(PyRep::Bytes(b)) => {
                let s = String::from_utf8_lossy(b);
                if s.trim().is_empty() {
                    return Some(Err(err(
                        "InvalidComputerHash",
                        "multiLoginBlocker.Login requires a non-empty computerhash string",
                    )));
                }
                s.trim().to_string()
            }
            _ => {
                return Some(Err(err(
                    "InvalidComputerHash",
                    "multiLoginBlocker.Login requires a non-empty computerhash string",
                )))
            }
        };
        if ctx
            .db
            .has_alpha_computer_hash_conflict(uid, session.session_id, &computer_hash)
        {
            return Some(Ok(PyRep::Bool(false)));
        }
        return match ctx.db.acquire_online_lock_with_computer_hash(
            uid,
            session.session_id,
            session.character_id,
            Some(computer_hash),
            false,
            now_unix,
        ) {
            Ok(displaced) => {
                if let Some(prev) = displaced {
                    if prev.session_id != session.session_id {
                        if let Some(prev_cid) = prev.character_id {
                            ctx.logoff_character_sync(prev_cid, None);
                        }
                        ctx.disconnect_session(
                            prev.session_id,
                            "ACL_DISPLACED",
                            "Displaced by concurrent login on same account",
                        );
                        ctx.release_session_bindings(prev.session_id);
                    }
                }
                Some(Ok(PyRep::Bool(true)))
            }
            Err(eve_db::DbError::AccountBanned { .. }) => {
                Some(Err(err("UserBanned", "Account is banned")))
            }
            Err(eve_db::DbError::AccountSuspended { .. }) => {
                Some(Err(err("AccountSuspended", "Account is suspended")))
            }
            Err(eve_db::DbError::ValidationError(msg)) => Some(Err(err("SessionKicked", msg))),
            Err(_) => Some(Ok(PyRep::Bool(false))),
        };
    }
    if service == "petitioner" {
        return super::petitioner_ops::handle(ctx, session, service, method, args, kwargs);
    }
    if let Some(res) = super::char_selection::handle_pre_dispatch_guards(
        ctx, session, service, method, args, kwargs,
    ) {
        return Some(res);
    }
    match handle_inner(ctx, session, service, method, args, kwargs) {
        Ok(Some(rep)) => Some(Ok(rep)),
        Ok(None) => None,
        Err(e) => Some(Err(e)),
    }
}

fn handle_inner(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep], kwargs: &HashMap<String, PyRep>,
) -> Result<Option<PyRep>, BridgeRpcError> {
    match (service, method) {
        ("subscriptionMgr", "GetSubscriptionTime") => {
            // Read-only: arguments are ignored; the client cannot change its own subscription.
            let uid = ServerContext::require_auth(session)?;
            let (grade, exp) = read_subscription_state(ctx, uid);
            if grade < 2 {
                Ok(Some(PyRep::None))
            } else {
                let effective_exp = if exp > 0 {
                    exp
                } else {
                    ctx.now_unix().saturating_add(30 * 86_400)
                };
                let omega_ft = (effective_exp as i64)
                    .saturating_add(11_644_473_600)
                    .saturating_mul(10_000_000);
                Ok(Some(PyRep::Integer(omega_ft)))
            }
        }
        // `/setomega` and `/setunderage` are dispatched through `router::slash_registry` (`#1193`).
        ("authentication", "AccruedTime") => {
            let uid = ServerContext::require_auth(session)?;
            let now_unix = ctx.now_unix();
            let accrued = ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let start = store
                    .login_start_unix
                    .get(&uid)
                    .copied()
                    .unwrap_or(now_unix);
                let base = store.accrued_playtime_secs.get(&uid).copied().unwrap_or(0);
                base.saturating_add(now_unix.saturating_sub(start))
            });
            Ok(Some(PyRep::Integer(accrued as i64)))
        }
        ("authentication", "AmUnderage") => {
            let uid = ServerContext::require_auth(session)?;
            let underage = ctx
                .db
                .with_snapshot(|snap| load_store(snap).underage_users.contains(&uid));
            Ok(Some(PyRep::Bool(underage)))
        }
        ("userSvc", "CreateRedeemTokenQA") => {
            let uid = ServerContext::require_auth(session)?;
            req_gm(session, "userSvc.CreateRedeemTokenQA")?;
            let Some(type_id) = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&v| v > 0)
                .map(|v| v as u32)
            else {
                return Err(err("InvalidTypeID", "CreateRedeemTokenQA requires typeID"));
            };
            if !ctx.sde.types.contains_key(&type_id) {
                return Err(err(
                    "InvalidTypeID",
                    format!("Type {type_id} not found in SDE"),
                ));
            }
            let qty = args.get(1).and_then(|a| a.as_i64()).unwrap_or(1).max(1) as i32;
            let desc = args
                .get(2)
                .and_then(|a| a.as_str())
                .unwrap_or("Redeemable Gift")
                .to_string();
            let tok_id = with_store(ctx, |_, store| {
                let id = store.alloc_id();
                store
                    .redeem_tokens
                    .entry(uid)
                    .or_default()
                    .push(RedeemTokenEntry {
                        token_id: id,
                        type_id,
                        quantity: qty,
                        description: desc.clone(),
                        station_id: None,
                        expire_date_time: None,
                    });
                id
            });
            crate::services::notify_emitters_skills_trade_godma::emit_redeeming_queue_updated_for_user(
                ctx,
                uid,
                session.character_id,
            );
            Ok(Some(PyRep::keyval([
                ("tokenID", PyRep::Integer(tok_id)),
                ("massTokenID", PyRep::Integer(tok_id)),
                ("typeID", PyRep::Integer(type_id as i64)),
                ("quantity", PyRep::Integer(qty as i64)),
                ("description", PyRep::String(desc)),
            ])))
        }
        ("userSvc", "GetRedeemTokens") => {
            let uid = ServerContext::require_auth(session)?;
            let tokens = ctx.db.with_snapshot(|snap| {
                load_store(snap)
                    .redeem_tokens
                    .get(&uid)
                    .cloned()
                    .unwrap_or_default()
            });
            let list: Vec<PyRep> = tokens
                .into_iter()
                .map(|t| {
                    PyRep::keyval([
                        ("tokenID", PyRep::Integer(t.token_id)),
                        ("massTokenID", PyRep::Integer(t.token_id)),
                        ("typeID", PyRep::Integer(t.type_id as i64)),
                        ("quantity", PyRep::Integer(t.quantity as i64)),
                        ("description", PyRep::String(t.description)),
                        (
                            "stationID",
                            t.station_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                        ),
                        (
                            "expireDateTime",
                            t.expire_date_time.map(PyRep::Integer).unwrap_or(PyRep::None),
                        ),
                    ])
                })
                .collect();
            Ok(Some(PyRep::List(list)))
        }
        ("userSvc", "ClaimRedeemTokens") => {
            let uid = ServerContext::require_auth(session)?;
            let mut token_ids = Vec::new();
            let mut target_cid = args
                .get(1)
                .and_then(|v| v.as_i64())
                .or_else(|| {
                    kwargs
                        .get("charID")
                        .or_else(|| kwargs.get("characterID"))
                        .and_then(|v| v.as_i64())
                })
                .or(session.character_id);
            let tokens_arg = args.first().or_else(|| kwargs.get("tokens"));
            match tokens_arg {
                Some(PyRep::List(items) | PyRep::Tuple(items)) => {
                    for it in items {
                        if let Some(id) = it.as_i64() {
                            token_ids.push(id);
                        } else if let PyRep::Tuple(pair) | PyRep::List(pair) = it {
                            if let Some(id) = pair.first().and_then(|p| p.as_i64()) {
                                token_ids.push(id);
                            }
                        } else if let PyRep::Dict(entries) = it {
                            if let Some(id) = entries
                                .iter()
                                .find(|(k, _)| k.as_str() == Some("tokenID"))
                                .and_then(|(_, v)| v.as_i64())
                            {
                                token_ids.push(id);
                            }
                        } else if let PyRep::KeyVal(kv) = it {
                            if let Some(id) = kv.get("tokenID").and_then(|v| v.as_i64()) {
                                token_ids.push(id);
                            }
                        }
                    }
                }
                Some(PyRep::Integer(v)) => {
                    if args.len() >= 2 {
                        token_ids.push(*v);
                    } else if ctx.db.with_snapshot(|s| s.characters.contains_key(v)) {
                        target_cid = Some(*v);
                    } else {
                        token_ids.push(*v);
                    }
                }
                _ => {}
            }
            let Some(cid) = target_cid else {
                return Err(err(
                    "CharacterNotSelected",
                    "ClaimRedeemTokens requires a target characterID",
                ));
            };
            let (claimed, created, loc, added_non_dim_qty) = try_with_store(ctx, |snap, store| {
                let Some(ch) = snap.characters.get(&cid).cloned() else {
                    return Err(err(
                        "CharacterNotFound",
                        format!("Character {cid} not found"),
                    ));
                };
                if ch.user_id != uid {
                    return Err(err(
                        "CharacterOwnershipMismatch",
                        "Cannot redeem tokens to a character on another account",
                    ));
                }
                if token_ids.is_empty() {
                    return Err(err(
                        "RedeemTokenNotFound",
                        "No matching redeem tokens found",
                    ));
                }
                let dest_loc = ch
                    .station_id
                    .filter(|&id| id > 0)
                    .or_else(|| ch.structure_id.filter(|&id| id > 0))
                    .unwrap_or(ch.home_station_id);
                let list = store.redeem_tokens.entry(uid).or_default();
                let mut claimed_toks = Vec::new();
                let mut created_items = Vec::new();
                let mut added_non_dim_qty: i64 = 0;
                let mut remaining = Vec::new();
                let now_ft = ctx.now_blueos_filetime_ticks();
                for tok in list.drain(..) {
                    if token_ids.contains(&tok.token_id) {
                        if tok.expire_date_time.is_some_and(|exp| now_ft > exp) {
                            remaining.push(tok);
                            continue;
                        }
                        if super::implant_plugging::is_non_diminishing_injector(&ctx.sde, tok.type_id) {
                            added_non_dim_qty += i64::from(tok.quantity.max(0));
                        }
                        let granted = crate::domain::items::grant_item_in_snap(
                            Some(&ctx.sde),
                            snap,
                            None,
                            crate::domain::items::GrantItemRequest::explicit(
                                cid,
                                tok.station_id.unwrap_or(dest_loc),
                                InventoryFlag::Hangar,
                                tok.type_id,
                                tok.quantity,
                            )
                            .with_singleton_policy(
                                crate::domain::items::ItemSingletonPolicy::ShipOnlyFromSde,
                            ),
                        )
                        .map_err(crate::services::domain_err_to_rpc)?;
                        claimed_toks.push(PyRep::Integer(tok.token_id));
                        created_items.push(PyRep::Integer(granted.item.item_id));
                    } else {
                        remaining.push(tok);
                    }
                }
                *list = remaining;
                if claimed_toks.is_empty() {
                    return Err(err(
                        "RedeemTokenNotFound",
                        "No matching redeem tokens found",
                    ));
                }
                Ok((claimed_toks, created_items, dest_loc, added_non_dim_qty))
            })?;
            crate::services::notify_emitters_skills_trade_godma::emit_redeeming_queue_updated_for_user(
                ctx,
                uid,
                Some(cid),
            );
            if added_non_dim_qty > 0 {
                crate::services::notify_emitters_skills_trade_godma::emit_non_diminishing_injections_added(
                    ctx,
                    cid,
                    added_non_dim_qty,
                );
            }
            Ok(Some(PyRep::keyval([
                ("claimedTokenIDs", PyRep::List(claimed)),
                ("createdItemIDs", PyRep::List(created)),
                ("characterID", PyRep::Integer(cid)),
                ("stationID", PyRep::Integer(loc)),
            ])))
        }
        ("userSvc", "TrashRedeemTokens") | ("userSvc", "ReverseRedeem") => {
            let uid = ServerContext::require_auth(session)?;
            let mut token_ids = Vec::new();
            if let Some(PyRep::List(items) | PyRep::Tuple(items)) = args.first() {
                for it in items {
                    if let Some(id) = it.as_i64() {
                        token_ids.push(id);
                    } else if let PyRep::Tuple(pair) | PyRep::List(pair) = it {
                        if let Some(id) = pair.first().and_then(|p| p.as_i64()) {
                            token_ids.push(id);
                        }
                    }
                }
            } else if let Some(id) = args.first().and_then(|a| a.as_i64()) {
                token_ids.push(id);
            }
            if token_ids.is_empty() {
                return Ok(Some(PyRep::Bool(false)));
            }
            // Read-only pre-check prevents spurious store commits when no matching token exists.
            let has_match = ctx.db.with_snapshot(|snap| {
                load_store(snap)
                    .redeem_tokens
                    .get(&uid)
                    .is_some_and(|list| list.iter().any(|t| token_ids.contains(&t.token_id)))
            });
            if !has_match {
                return Ok(Some(PyRep::Bool(false)));
            }
            let removed = with_store(ctx, |_, store| {
                let list = store.redeem_tokens.entry(uid).or_default();
                let before = list.len();
                list.retain(|t| !token_ids.contains(&t.token_id));
                before.saturating_sub(list.len())
            });
            if removed > 0 {
                crate::services::notify_emitters_skills_trade_godma::emit_redeeming_queue_updated_for_user(
                    ctx,
                    uid,
                    session.character_id,
                );
            }
            Ok(Some(PyRep::Bool(removed > 0)))
        }
        ("userSvc", "GetSessionPlaytimeMinutes") => {
            let uid = ServerContext::require_auth(session)?;
            let now_unix = ctx.now_unix();
            let mins = ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let start = store
                    .login_start_unix
                    .get(&uid)
                    .copied()
                    .unwrap_or(now_unix);
                let base = store.accrued_playtime_secs.get(&uid).copied().unwrap_or(0);
                base.saturating_add(now_unix.saturating_sub(start)) / 60
            });
            Ok(Some(PyRep::Integer(mins as i64)))
        }
        ("userSvc", "GetMultiCharactersTrainingSlots") => {
            let uid = ServerContext::require_auth(session)?;
            let slots = ctx.db.with_snapshot(|snap| {
                if let Some(slots) = snap.cluster_and_runtime.mct_slots.get(&uid) {
                    return slots.clone();
                }
                load_store(snap).mct_slots.get(&uid).cloned().unwrap_or_default()
            });
            let now_unix = ctx.now_unix();
            let dict: Vec<(PyRep, PyRep)> = slots
                .into_iter()
                .enumerate()
                .map(|(idx, exp)| {
                    (
                        PyRep::Integer(idx as i64 + 1),
                        PyRep::keyval([
                            ("slotID", PyRep::Integer(idx as i64 + 1)),
                            ("expiryDate", PyRep::Integer(exp as i64)),
                            ("active", PyRep::Bool(exp > now_unix)),
                        ]),
                    )
                })
                .collect();
            Ok(Some(PyRep::Dict(dict)))
        }
        ("userSvc", "GetUserName") => {
            let uid = ServerContext::require_auth(session)?;
            let name = ctx.db.with_snapshot(|snap| {
                snap.accounts
                    .values()
                    .find(|a| a.user_id == uid)
                    .map(|a| a.username.clone())
                    .unwrap_or_else(|| "pilot".into())
            });
            Ok(Some(PyRep::String(name)))
        }
        ("userSvc", "GetCreateDate") => {
            let uid = ServerContext::require_auth(session)?;
            const FALLBACK_CREATE_DATE_FILETIME: i64 =
                eve_db::clock::WallFileTime::from_unix_secs_saturating(1_700_000_000).as_ticks();
            let dt = ctx.db.with_snapshot(|snap| {
                snap.cluster_and_runtime
                    .account_created_unix
                    .get(&uid)
                    .copied()
                    .map(|unix| {
                        eve_db::clock::WallFileTime::from_unix_secs_saturating(unix).as_ticks()
                    })
                    .or_else(|| load_store(snap).account_create_date.get(&uid).copied())
                    .or_else(|| {
                        snap.characters
                            .values()
                            .filter(|c| c.user_id == uid && c.create_date_unix > 0)
                            .map(|c| {
                                eve_db::clock::WallFileTime::from_unix_secs_saturating(
                                    c.create_date_unix,
                                )
                                .as_ticks()
                            })
                            .min()
                    })
                    .unwrap_or(FALLBACK_CREATE_DATE_FILETIME)
            });
            Ok(Some(PyRep::Integer(dt)))
        }
        ("userSvc", "GetUserToken") => {
            let uid = ServerContext::require_auth(session)?;
            let now_unix = ctx.now_unix();
            let tok = ctx
                .db
                .issue_gateway_dev_token(
                    uid,
                    session.character_id,
                    "tranquility",
                    now_unix + 86_400,
                    now_unix,
                )
                .map_err(|_| BridgeRpcError {
                    code: "TokenIssueFailed".into(),
                    message: "Failed to sign user gateway JWT token".into(),
                    client_error: None,
                })?;
            Ok(Some(PyRep::String(tok)))
        }
        ("userSvc", "CastUpvote") | ("userSvc", "CastDownvote") => {
            let uid = ServerContext::require_auth(session)?;
            let target = args.first().and_then(|a| a.as_str()).unwrap_or("general");
            let delta = if method == "CastUpvote" { 1i64 } else { -1i64 };
            with_store(ctx, |_, store| {
                *store.votes.entry((uid, target.to_string())).or_default() += delta;
            });
            Ok(Some(PyRep::Bool(true)))
        }
        ("userSvc", "ReportBot") | ("userSvc", "ReportISKSpammer") => {
            let (_, reporter_id) = ServerContext::require_character(session)?;
            let reported_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let reason = args.get(1).and_then(|a| a.as_str()).unwrap_or("Report");
            let nid = ctx.db.with_mut_snapshot(|snap| {
                snap.next_entity_id += 1;
                let id = snap.next_entity_id;
                snap.owner_notes.insert(id, eve_db::OwnerNoteRecord {
                    note_id: id,
                    character_id: reporter_id,
                    item_id: reported_id,
                    label: format!("{method}:{reported_id}"),
                    note: reason.to_string(),
                    timestamp_unix: ctx.now_unix(),
                });
                id
            });
            Ok(Some(PyRep::Integer(nid)))
        }
        ("userSvc", "ActivateMultiTraining") | ("userSvc", "ActivateSoulboundMultiTraining") => {
            let uid = ServerContext::require_auth(session)?;
            let (_, char_id) = ServerContext::require_character(session)?;
            let now_unix = ctx.now_unix();
            let expiry = now_unix + 30 * 86_400;
            let updated_slots: Result<Vec<u64>, BridgeRpcError> =
                ctx.db.try_with_mut_snapshot(|snap| {
                    let ch_opt = snap.characters.get(&char_id);
                    let effective_dock = session
                        .station_id
                        .or(session.structure_id)
                        .or_else(|| ch_opt.and_then(|c| c.station_id.or(c.structure_id)));
                    let effective_ship = session
                        .ship_id
                        .or_else(|| ch_opt.map(|c| c.active_ship_id).filter(|&id| id > 0));
                    let mct_opts = eve_db::ConsumeExactOptions {
                        reject_blueprint_copy: true,
                        active_ship_id: effective_ship,
                        ..eve_db::ConsumeExactOptions::for_owner_exact(
                            Some(char_id),
                            char_id,
                            eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
                        )
                    };
                    let cert_id = snap
                        .items
                        .values()
                        .filter(|it| {
                            (it.type_id == 33027 || it.type_id == 34189 || it.type_id == 48582)
                                && snap.is_item_consumable_by(
                                    it,
                                    char_id,
                                    effective_dock,
                                    effective_ship,
                                )
                                && snap.validate_item_for_consumption(it, &mct_opts).is_ok()
                        })
                        .map(|it| it.item_id)
                        .min()
                        .ok_or_else(|| BridgeRpcError {
                            code: "UserError".into(),
                            message: "NoMultiTrainingCertificateFound".into(),
                            client_error: None,
                        })?;
                    snap.consume_exact_item_quantity(cert_id, 1, mct_opts)
                    .map_err(|_| BridgeRpcError {
                        code: "UserError".into(),
                        message: "NoMultiTrainingCertificateFound".into(),
                        client_error: None,
                    })?;
                    let slots = snap.cluster_and_runtime.mct_slots.entry(uid).or_default();
                    slots.push(expiry);
                    Ok(slots.clone())
                });
            let slots = updated_slots?;
            with_store(ctx, |_, store| {
                store.mct_slots.insert(uid, slots);
            });
            crate::services::notify_emitters_skills_trade_godma::emit_multiple_characters_training_updated(
                ctx,
                uid,
            );
            Ok(Some(PyRep::keyval([
                ("expiryDate", PyRep::Integer(expiry as i64)),
                ("slotActivated", PyRep::Bool(true)),
            ])))
        }
        ("userSvc", "GetUpdatedMultiCharacterTraining") | ("userSvc", "InvalidateMultiCharacterTrainingCache") => {
            let uid = ServerContext::require_auth(session)?;
            let slots = ctx.db.with_snapshot(|snap| {
                if let Some(slots) = snap.cluster_and_runtime.mct_slots.get(&uid) {
                    return slots.clone();
                }
                load_store(snap).mct_slots.get(&uid).cloned().unwrap_or_default()
            });
            if method == "InvalidateMultiCharacterTrainingCache" {
                crate::services::notify_emitters_skills_trade_godma::emit_multiple_characters_training_updated(
                    ctx,
                    uid,
                );
            }
            let now_unix = ctx.now_unix();
            let list = slots.into_iter().map(|exp| PyRep::keyval([
                ("expiryDate", PyRep::Integer(exp as i64)),
                ("active", PyRep::Bool(exp > now_unix)),
            ])).collect();
            Ok(Some(PyRep::List(list)))
        }
        ("userSvc", "ActivateCharacterReSculpt") => {
            let uid = ServerContext::require_auth(session)?;
            let (_, char_id) = ServerContext::require_character(session)?;
            let resculpt_err = || BridgeRpcError {
                code: "UserError".into(),
                message: "NoResculptCertificateFound".into(),
                client_error: None,
            };
            let rpc = crate::router::RpcArgs::new(args, kwargs);
            let has_item_id_kwarg = kwargs.contains_key("itemID");
            if rpc.len() > 1
                || kwargs.keys().any(|k| k != "itemID" && k != "machoVersion")
                || (!args.is_empty() && has_item_id_kwarg)
            {
                return Err(resculpt_err());
            }
            let explicit_item_id = rpc
                .opt_positive_i64(0, "itemID")
                .map_err(|_| resculpt_err())?;
            if (!args.is_empty() || has_item_id_kwarg) && explicit_item_id.is_none() {
                return Err(resculpt_err());
            }
            let res: Result<(), BridgeRpcError> = ctx.db.try_with_mut_snapshot(|snap| {
                let ch_opt = snap.characters.get(&char_id);
                let effective_dock = session
                    .station_id
                    .or(session.structure_id)
                    .or_else(|| ch_opt.and_then(|c| c.station_id.or(c.structure_id)));
                let effective_ship = session
                    .ship_id
                    .or_else(|| ch_opt.map(|c| c.active_ship_id).filter(|&id| id > 0));
                let resculpt_opts = eve_db::ConsumeExactOptions {
                    reject_blueprint_copy: true,
                    active_ship_id: effective_ship,
                    ..eve_db::ConsumeExactOptions::for_owner_exact(
                        Some(char_id),
                        char_id,
                        eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
                    )
                };
                let is_valid_cert = |it: &eve_db::InventoryItemRecord| {
                    is_resculpt_certificate_type(it.type_id)
                        && snap.is_item_consumable_by(
                            it,
                            char_id,
                            effective_dock,
                            effective_ship,
                        )
                        && snap.validate_item_for_consumption(it, &resculpt_opts).is_ok()
                };
                let cert_id = match explicit_item_id {
                    // V24 client sends `ActivateCharacterReSculpt(itemID)`: inspect that exact
                    // item rather than falling back to another certificate in inventory.
                    Some(item_id) => snap
                        .items
                        .get(&item_id)
                        .filter(|it| is_valid_cert(it))
                        .map(|it| it.item_id)
                        .ok_or_else(resculpt_err)?,
                    None => snap
                        .items
                        .items_owned_by(char_id)
                        .filter(|it| is_valid_cert(it))
                        .map(|it| it.item_id)
                        .min()
                        .ok_or_else(resculpt_err)?,
                };
                snap.consume_exact_item_quantity(cert_id, 1, resculpt_opts)
                    .map_err(|_| resculpt_err())?;
                *snap
                    .cluster_and_runtime
                    .account_resculpt_tokens
                    .entry(uid.to_string())
                    .or_default() += 1;
                snap.cluster_and_runtime.resculpt_pending.insert(char_id);
                *snap
                    .cluster_and_runtime
                    .account_resculpt_tokens
                    .entry(char_id.to_string())
                    .or_default() += 1;
                Ok(())
            });
            res?;
            with_store(ctx, |_, store| {
                store.resculpt_pending.insert(char_id);
            });
            Ok(Some(PyRep::Bool(true)))
        }
        ("userSvc", "ProcessEVESessionCreated") => {
            let uid = ServerContext::require_auth(session)?;
            let sess_id = session.session_id;
            let requested_char_id = args.first().and_then(|a| a.as_i64());
            let char_id = requested_char_id.or(session.character_id);
            if let (Some(sess_cid), Some(req_cid)) = (session.character_id, requested_char_id) {
                if sess_cid != req_cid {
                    return Err(BridgeRpcError {
                        code: "UserError".into(),
                        message: "CharacterDoesNotBelongToUser".into(),
                        client_error: None,
                    });
                }
            }
            if let Some(cid) = char_id {
                let belongs = ctx.db.with_snapshot(|snap| {
                    snap.characters.get(&cid).is_some_and(|c| c.user_id == uid)
                });
                if !belongs {
                    return Err(BridgeRpcError {
                        code: "UserError".into(),
                        message: "CharacterDoesNotBelongToUser".into(),
                        client_error: None,
                    });
                }
            }
            let now = ctx.now_unix();
            ctx.db.with_mut_snapshot(|snap| {
                let sessions = &mut snap.cluster_and_runtime.user_sessions;
                sessions.push(serde_json::json!({
                    "user_id": uid,
                    "session_id": sess_id,
                    "character_id": char_id,
                    "timestamp_unix": now,
                }));
                if sessions.len() > 256 {
                    let trim = sessions.len() - 256;
                    sessions.drain(0..trim);
                }
            });
            Ok(Some(PyRep::None))
        }
        ("kiringMgr", "GetKiringConfiguration") => {
            let is_underage = session
                .user_id
                .is_some_and(|uid| {
                    ctx.db
                        .with_snapshot(|snap| load_store(snap).underage_users.contains(&uid))
                });
            Ok(Some(PyRep::keyval([
                ("enabled", PyRep::Bool(false)),
                ("antiAddictionEnabled", PyRep::Bool(is_underage)),
                ("region", PyRep::String("TQ".into())),
                ("mode", PyRep::String("live".into())),
                ("client_id", PyRep::String("evomu".into())),
                (
                    "endpoints",
                    PyRep::keyval([
                        ("mpay", PyRep::String(String::new())),
                        ("billing", PyRep::String(String::new())),
                        ("redirect_uri", PyRep::String(String::new())),
                    ]),
                ),
                (
                    "channels",
                    PyRep::keyval([
                        ("login", PyRep::String(String::new())),
                        ("pay", PyRep::String(String::new())),
                        ("app", PyRep::String(String::new())),
                    ]),
                ),
            ])))
        }
        ("kiringMgr", "GetAntiAddictionCode") | ("kiringMgr", "GetSAuthAid") => {
            let code = session
                .user_id
                .map(|uid| {
                    ctx.db.with_snapshot(|snap| {
                        if load_store(snap).underage_users.contains(&uid) {
                            1
                        } else {
                            0
                        }
                    })
                })
                .unwrap_or(0);
            Ok(Some(PyRep::Integer(code)))
        }
        ("kiringMgr", "GetEveGuardServerAddress") => {
            let configured_addr = ctx
                .global_config_values
                .read()
                .ok()
                .and_then(|g| g.get("eveGuardServerAddress").and_then(|v| v.as_str()).map(str::to_string))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    ctx.db.with_snapshot(|snap| {
                        snap.kv(eve_db::Ns::KiringConfig)
                            .get::<String>(0, "eveguard_server_address")
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                snap.service_state_blobs
                                    .get("kiring:eveguard_server_address")
                                    .filter(|s| !s.is_empty())
                                    .cloned()
                            })
                    })
                });
            Ok(Some(configured_addr.map(PyRep::String).unwrap_or(PyRep::None)))
        }
        ("kiringMgr", "IsMonochromeStyleEnabled") | ("kiringMgr", "ShouldKickCheater") => {
            let banned = session
                .user_id
                .is_some_and(|uid| {
                    ctx.db
                        .with_snapshot(|snap| load_store(snap).underage_users.contains(&uid))
                });
            Ok(Some(PyRep::Bool(banned)))
        }
        _ => Ok(None),
    }
}

use crate::router::rpc_registry::{
    rpc_entry, rpc_entry_with_caller, RpcBoxFuture, RpcCallerClass, RpcDispatchHandler, RpcEntry,
};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move {
        let res = handle(ctx, session, service, method, args, kwargs).await;
        if matches!(&res, Some(Ok(_)))
            && matches!(
                (service, method),
                ("userSvc", "UserLogOffCharacter") | ("authentication", "Logout")
            )
        {
            ctx.clear_pending_structure_view_outside_set_state_for_session(session.session_id);
        }
        res
    })
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry_with_caller("authentication", "Logout", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "UserLogOffCharacter", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("multiLoginBlocker", "Login", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("subscriptionMgr", "GetSubscriptionTime", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("authentication", "AccruedTime", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("authentication", "AmUnderage", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "CreateRedeemTokenQA", RpcCallerClass::Qa, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "GetRedeemTokens", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "ClaimRedeemTokens", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "TrashRedeemTokens", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "ReverseRedeem", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "GetSessionPlaytimeMinutes", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "GetMultiCharactersTrainingSlots", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "GetUserName", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "GetCreateDate", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "GetUserToken", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "CastUpvote", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "CastDownvote", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "ReportBot", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "ReportISKSpammer", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "ActivateMultiTraining", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "ActivateSoulboundMultiTraining", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "GetUpdatedMultiCharacterTraining", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "InvalidateMultiCharacterTrainingCache", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("userSvc", "ActivateCharacterReSculpt", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("userSvc", "ProcessEVESessionCreated", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("kiringMgr", "GetKiringConfiguration", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("kiringMgr", "GetAntiAddictionCode", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("kiringMgr", "GetSAuthAid", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("kiringMgr", "GetEveGuardServerAddress", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("kiringMgr", "IsMonochromeStyleEnabled", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("kiringMgr", "ShouldKickCheater", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)] #[path = "account_services_tests.rs"] pub(crate) mod account_services_tests;

#[cfg(test)]
mod r3_cert_policy_tests {
    use super::*;

    #[tokio::test]
    async fn cert_activation_skips_bpc_courier_and_rejects_bpc_only() {
        let ctx = ServerContext::new();
        let uid = ctx.db.provision_player_account("r3_cert_user", "pass");
        let char_id = 90_000_001_i64;
        let station_id = 60_003_760_i64;
        let bpc_mct = 961_001_i64;
        let courier_mct = 961_002_i64;
        let valid_mct = 961_003_i64;
        let bpc_resculpt = 961_004_i64;
        let valid_resculpt = 961_005_i64;

        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.user_id = uid;
                ch.station_id = Some(station_id);
            }
            for (iid, tid, bpc) in [
                (bpc_mct, 33027_u32, true),
                (courier_mct, 33027, false),
                (valid_mct, 33027, false),
                (bpc_resculpt, 34132, true),
            ] {
                snap.items.insert(
                    iid,
                    eve_db::InventoryItemRecord {
                        item_id: iid,
                        type_id: tid,
                        owner_id: char_id,
                        location_id: station_id,
                        flag: InventoryFlag::Hangar,
                        quantity: 1,
                        singleton: false,
                        is_blueprint_copy: bpc,
                        version: 1,
                        ..Default::default()
                    },
                );
            }
            snap.item_custom_names
                .insert(courier_mct, format!("courier_cargo:{char_id}:55"));
        });

        let mut sess = SessionState::new(933);
        sess.user_id = Some(uid);
        sess.character_id = Some(char_id);
        sess.station_id = Some(station_id);
        let kw = HashMap::new();

        // Lower-ID BPC and courier MCTs must be skipped and valid sibling consumed.
        handle(&ctx, &mut sess, "userSvc", "ActivateMultiTraining", &[], &kw)
            .await
            .expect("MCT RPC")
            .expect("skips invalid certs and activates valid MCT");
        ctx.db.with_snapshot(|snap| {
            assert!(snap.items.contains_key(&bpc_mct));
            assert!(snap.items.contains_key(&courier_mct));
            assert!(!snap.items.contains_key(&valid_mct));
        });

        // Only BPC resculpt present -> rejected.
        let err = handle(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &[], &kw)
            .await
            .expect("Resculpt RPC")
            .expect_err("BPC-only resculpt must fail");
        assert_eq!(err.message, "NoResculptCertificateFound");

        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                valid_resculpt,
                eve_db::InventoryItemRecord {
                    item_id: valid_resculpt,
                    type_id: 34132,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        handle(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &[], &kw)
            .await
            .expect("Resculpt RPC")
            .expect("skips BPC resculpt and activates valid sibling");
        ctx.db.with_snapshot(|snap| {
            assert!(snap.items.contains_key(&bpc_resculpt));
            assert!(!snap.items.contains_key(&valid_resculpt));
        });
    }
}

