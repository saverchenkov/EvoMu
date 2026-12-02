//! `social_corp_fleet` — Domain 10: Alliances, Corp Projects/Freelance Jobs & Deliveries (`SO-3`).
//! Wars, war allies, peace treaties and structure ownership live in `social_wars.rs`.

#![forbid(unsafe_code)]

use crate::router::notify_registry::{
    OnAllianceApplicationChanged, OnAllianceChanged, OnAllianceLogoReady,
    OnAllianceMemberChanged, OnAllianceRelationshipChanged, OnOrganizationContactsUpdated,
    OnSetAllianceStanding,
};
use crate::router::{cache_notifications::NotificationTarget, ServerContext};
use crate::services::corp_gov_delegation::{
    handle_cancel_capital_system_transition, handle_get_alliance_bill_balance,
    handle_get_alliance_bills, handle_get_alliance_sov_structures_info,
    handle_get_capital_system_info, handle_get_prime_time_info, handle_pay_alliance_bill,
    handle_set_capital_system, handle_set_prime_hour, require_corp_director_in_snap,
    require_executor_in_snap, resolve_alliance_id_in_snap,
};
use eve_db::{
    AllianceRecord, FleetMemberRecord, FleetRecord, FleetRole, FleetSquadRecord, FleetWingRecord,
    InventoryFlag, IskCents, PersistedAllianceMeta as AllianceMeta,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ClientError, PyRep, UserErrorKey};
use eve_sde::classification::is_npc_corporation;
use std::collections::{HashMap, HashSet};
#[path = "social_corp_projects.rs"]
pub mod social_corp_projects;
#[path = "social_wars.rs"]
pub mod social_wars;

fn label_ids_from_mask(mask: u64) -> Vec<i64> {
    (0..63)
        .map(|b| 1i64 << b)
        .filter(|&bit| (mask & (bit as u64)) != 0)
        .collect()
}

fn label_mask_from_ids(ids: &[i64]) -> u64 {
    ids.iter().fold(0u64, |acc, &id| acc | (id as u64))
}

enum AllianceRpcError {
    AlreadyInFleet,
    InvalidAllianceName,
    AllianceNameTaken,
    NpcCorpCannotCreateAlliance,
    CorporationNotFound(i64),
    OnlyCeoCanCreateAlliance,
    AlreadyInAlliance(&'static str),
    InsufficientAllianceFee,
    OnlyCeoCanApplyAlliance,
    AllianceNotFound(i64),
    NotInAlliance(String),
    DictatorialAlliance(i64),
    AllianceMemberNotFound(i64, i64),
    CannotLeaveDuringWar,
    OnlyWithdrawOwnCorp,
    InvalidStanding,
    NotDocked,
    EmptyDeliverList,
    ItemNotFound(String),
    ItemInsideContainer(i64),
    CourierItemCannotTransfer,
    NotInCorporation,
    TargetNotInCorporation(i64, i64),
    CannotDeliverActiveShip,
    ItemLockedOrFitted,
    ItemNotOwned,
    ItemNotAtLocation(i64, i64),
    DeliveryRequiresTraderRole,
    DeliveryRequiresDivisionTakeRole,
    ApplicationNotFound(i64),
    AccessDeniedToApplications(i64),
    BulletinTitleRequired,
    BulletinNotFound(i64),
    InvalidArgument(&'static str),
    CorpNotFound(i64),
}

impl AllianceRpcError {
    fn into_rpc(self) -> BridgeRpcError {
        let custom = |code: &'static str, msg: String| {
            BridgeRpcError::with_client_error(code, msg.clone(), ClientError::CustomInfo(msg))
        };
        let user = |code: &'static str, msg: String, key: UserErrorKey| {
            BridgeRpcError::with_client_error(code, msg, ClientError::user(key))
        };
        match self {
            Self::AlreadyInFleet => {
                custom("AlreadyInFleet", "Character is already in a fleet".into())
            }
            Self::InvalidAllianceName => custom(
                "InvalidAllianceName",
                "Alliance name and ticker (1..=5 chars) are required".into(),
            ),
            Self::AllianceNameTaken => custom(
                "AllianceNameTaken",
                "Alliance name or short ticker is already in use".into(),
            ),
            Self::NpcCorpCannotCreateAlliance => user(
                "CorpRoleDenied",
                "NPC corporations cannot create alliances".into(),
                UserErrorKey::NotAvailableForNpcCorp,
            ),
            Self::CorporationNotFound(cid) => {
                custom("CorporationNotFound", format!("Corporation {cid} not found"))
            }
            Self::OnlyCeoCanCreateAlliance => user(
                "CorpRoleDenied",
                "Only the Corporation CEO can create an alliance".into(),
                UserErrorKey::InsufficientRoles,
            ),
            Self::AlreadyInAlliance(msg) => custom("AlreadyInAlliance", msg.into()),
            Self::InsufficientAllianceFee => user(
                "InsufficientFunds",
                "Creating an alliance requires 1,000,000,000 ISK in the corporation master wallet"
                    .into(),
                UserErrorKey::NotEnoughMoney,
            ),
            Self::OnlyCeoCanApplyAlliance => user(
                "CorpRoleDenied",
                "Only the CEO can apply to an alliance".into(),
                UserErrorKey::InsufficientRoles,
            ),
            Self::AllianceNotFound(aid) => user(
                "AllianceNotFound",
                format!("Alliance {aid} not found"),
                UserErrorKey::AllianceNotFound,
            ),
            Self::NotInAlliance(msg) => custom("NotInAlliance", msg),
            Self::DictatorialAlliance(aid) => custom(
                "AllianceIsDictatorial",
                format!("Alliance {aid} is dictatorial; executor support votes are disabled"),
            ),
            Self::AllianceMemberNotFound(target, aid) => custom(
                "AllianceMemberNotFound",
                format!("Corporation {target} is not a member of alliance {aid}"),
            ),
            Self::CannotLeaveDuringWar => custom(
                "CannotLeaveAllianceDuringWar",
                "Member corporations cannot leave an alliance during an active war".into(),
            ),
            Self::OnlyWithdrawOwnCorp => user(
                "CorpRoleDenied",
                "A corporation can only withdraw itself from the alliance".into(),
                UserErrorKey::CrpAccessDenied,
            ),
            Self::InvalidStanding => {
                custom("InvalidStanding", "Standing must be between -10 and +10".into())
            }
            Self::NotDocked => custom("NotDocked", "Character is not docked".into()),
            Self::EmptyDeliverList => user(
                "ItemNotFound",
                "Deliver requires at least one valid itemID".into(),
                UserErrorKey::ItemNotFound,
            ),
            Self::ItemNotFound(msg) => user("ItemNotFound", msg, UserErrorKey::ItemNotFound),
            Self::ItemInsideContainer(iid) => custom(
                "ItemInsideContainer",
                format!(
                    "Item {iid} is inside a container and must be moved to item hangar before delivery"
                ),
            ),
            Self::CourierItemCannotTransfer => custom(
                "ItemCannotBeTransferred",
                "Courier mission items cannot be transferred to corporation hangars or members"
                    .into(),
            ),
            Self::NotInCorporation => custom(
                "NotInCorporation",
                "Character is not a member of the corporation".into(),
            ),
            Self::TargetNotInCorporation(tid, cid) => custom(
                "TargetNotInCorporation",
                format!("Recipient {tid} is not in corporation {cid}"),
            ),
            Self::CannotDeliverActiveShip => custom(
                "CannotDeliverActiveShip",
                "Cannot deliver the currently active ship".into(),
            ),
            Self::ItemLockedOrFitted => custom(
                "ItemCannotBeTransferred",
                "Fitted or locked items cannot be delivered".into(),
            ),
            Self::ItemNotOwned => custom(
                "ItemNotOwned",
                "Cannot deliver an item not owned by caller or corporation".into(),
            ),
            Self::ItemNotAtLocation(iid, loc) => custom(
                "ItemNotAtLocation",
                format!("Item {iid} is not located at docked facility {loc}"),
            ),
            Self::DeliveryRequiresTraderRole => user(
                "CorpRoleDenied",
                "Delivering corporation-owned items requires Trader, Accountant, or Director role"
                    .into(),
                UserErrorKey::InsufficientRoles,
            ),
            Self::DeliveryRequiresDivisionTakeRole => user(
                "CorpRoleDenied",
                "Delivering items from a corporation hangar division requires division take access, Accountant, or Director role".into(),
                UserErrorKey::InsufficientRoles,
            ),
            Self::ApplicationNotFound(cid) => custom(
                "ApplicationNotFound",
                format!("No pending application from corporation {cid}"),
            ),
            Self::AccessDeniedToApplications(aid) => user(
                "CrpAccessDenied",
                format!("Not authorized to view applications for alliance {aid}"),
                UserErrorKey::CrpAccessDenied,
            ),
            Self::BulletinTitleRequired => {
                custom("BulletinTitleRequired", "A bulletin needs a title".into())
            }
            Self::BulletinNotFound(id) => {
                custom("BulletinNotFound", format!("Bulletin {id} not found"))
            }
            Self::InvalidArgument(msg) => custom("InvalidArgument", msg.into()),
            Self::CorpNotFound(cid) => {
                custom("CorpNotFound", format!("Corporation {cid} not found"))
            }
        }
    }
}

struct SyncedAllianceMembership {
    aid: i64,
    joined: Vec<i64>,
    left: Vec<i64>,
    refresh_char_ids: Vec<u32>,
}

fn sync_alliance_timers_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    aid: i64,
    now_unix: u64,
) -> (bool, Option<SyncedAllianceMembership>) {
    let due_apps: Vec<(usize, i64)> = snap
        .alliance_war_state
        .alliances
        .get(&aid)
        .map(|meta| {
            meta.applications
                .iter()
                .enumerate()
                .filter(|(_, app)| {
                    app.3 == "Accepted" && app.4.is_some_and(|eff| now_unix >= eff)
                })
                .map(|(idx, app)| (idx, app.0))
                .collect()
        })
        .unwrap_or_default();
    let has_due_leaves = snap
        .alliance_war_state
        .alliances
        .get(&aid)
        .is_some_and(|meta| meta.pending_leaves.values().any(|&eff| now_unix >= eff));
    if due_apps.is_empty() && !has_due_leaves {
        return (false, None);
    }

    let mut joined = Vec::new();
    for (idx, cid) in due_apps {
        let alliance_exists = snap.alliances.contains_key(&aid);
        let current_owner = snap.alliances.alliance_of_corp(cid);
        if !alliance_exists || matches!(current_owner, Some(other) if other != aid) {
            if let Some(meta) = snap.alliance_war_state.alliances.get_mut(&aid) {
                if let Some(app) = meta.applications.get_mut(idx) {
                    app.3 = "Cancelled".into();
                }
            }
        } else if current_owner == Some(aid) {
            if let Some(meta) = snap.alliance_war_state.alliances.get_mut(&aid) {
                if let Some(app) = meta.applications.get_mut(idx) {
                    app.3 = "Joined".into();
                }
            }
        } else {
            snap.set_corporation_alliance(cid, Some(aid));
            if let Some(meta) = snap.alliance_war_state.alliances.get_mut(&aid) {
                if let Some(app) = meta.applications.get_mut(idx) {
                    app.3 = "Joined".into();
                }
                if !meta
                    .employment_history
                    .iter()
                    .any(|e| e.0 == cid && e.2.is_none())
                {
                    meta.employment_history.push((cid, now_unix, None));
                }
            }
            joined.push(cid);
        }
    }

    let mut left = Vec::new();
    if let Some(meta) = snap.alliance_war_state.alliances.get_mut(&aid) {
        let mut ready: Vec<i64> = meta
            .pending_leaves
            .iter()
            .filter(|(_, &eff)| now_unix >= eff)
            .map(|(&cid, _)| cid)
            .collect();
        ready.sort_unstable();
        for cid in ready {
            meta.pending_leaves.remove(&cid);
            left.push(cid);
            if let Some(r) = meta
                .employment_history
                .iter_mut()
                .rev()
                .find(|r| r.0 == cid && r.2.is_none())
            {
                r.2 = Some(now_unix);
            }
            for app in &mut meta.applications {
                if app.0 == cid && app.3 == "Accepted" {
                    app.3 = "Cancelled".into();
                }
            }
        }
    }

    if joined.is_empty() && left.is_empty() {
        return (false, None);
    }

    let mut refresh_char_ids = Vec::new();
    for &cid in &joined {
        if let Some(c) = snap.corporations.get(&cid) {
            if c.ceo_id > 0 {
                if let Some(u) = u32::try_from(c.ceo_id).ok() {
                    if !refresh_char_ids.contains(&u) {
                        refresh_char_ids.push(u);
                    }
                }
            }
            for &m in &c.members {
                if let Some(u) = u32::try_from(m).ok() {
                    if !refresh_char_ids.contains(&u) {
                        refresh_char_ids.push(u);
                    }
                }
            }
        }
    }
    let mut closed = false;
    for &cid in &left {
        if snap.alliances.alliance_of_corp(cid) == Some(aid) {
            snap.set_corporation_alliance(cid, None);
        } else if let Some(al) = snap.alliances.get_mut(&aid) {
            al.member_corp_ids.remove(&cid);
        }
        if let Some(al) = snap.alliances.get_mut(&aid) {
            if al.member_corp_ids.is_empty() {
                closed = true;
            } else if al.executor_corp_id == cid {
                if let Some(&next_exec) = al.member_corp_ids.iter().min() {
                    al.executor_corp_id = next_exec;
                }
            }
        }
        if let Some(c) = snap.corporations.get(&cid) {
            if c.ceo_id > 0 {
                if let Some(u) = u32::try_from(c.ceo_id).ok() {
                    if !refresh_char_ids.contains(&u) {
                        refresh_char_ids.push(u);
                    }
                }
            }
            for &m in &c.members {
                if let Some(u) = u32::try_from(m).ok() {
                    if !refresh_char_ids.contains(&u) {
                        refresh_char_ids.push(u);
                    }
                }
            }
        }
    }
    if closed {
        snap.alliances.remove(&aid);
    }
    (
        closed,
        Some(SyncedAllianceMembership {
            aid,
            joined,
            left,
            refresh_char_ids,
        }),
    )
}

fn emit_synced_alliance_membership(
    ctx: &ServerContext,
    event: SyncedAllianceMembership,
    now_unix: u64,
) {
    let SyncedAllianceMembership {
        aid,
        joined,
        left,
        refresh_char_ids,
    } = event;
    for cid in &joined {
        let change = PyRep::Dict(vec![
            (
                PyRep::String(("allianceID").into()),
                PyRep::Tuple(vec![PyRep::None, PyRep::Integer(aid)]),
            ),
            (
                PyRep::String(("corporationID").into()),
                PyRep::Tuple(vec![PyRep::None, PyRep::Integer(*cid)]),
            ),
        ]);
        ctx.emit_typed(
            NotificationTarget::Alliance(aid),
            OnAllianceMemberChanged {
                alliance_id: aid,
                corp_id: *cid,
                change,
            },
        );
    }
    for cid in &left {
        let m_change = PyRep::Dict(vec![
            (
                PyRep::String(("allianceID").into()),
                PyRep::Tuple(vec![PyRep::Integer(aid), PyRep::None]),
            ),
            (
                PyRep::String(("corporationID").into()),
                PyRep::Tuple(vec![PyRep::Integer(*cid), PyRep::None]),
            ),
        ]);
        ctx.emit_typed(
            NotificationTarget::Alliance(aid),
            OnAllianceMemberChanged {
                alliance_id: aid,
                corp_id: *cid,
                change: m_change.clone(),
            },
        );
        ctx.emit_typed_with_id_type(
            NotificationTarget::Corporation(*cid),
            "corpid",
            OnAllianceMemberChanged {
                alliance_id: aid,
                corp_id: *cid,
                change: m_change,
            },
        );
    }
    for mid in refresh_char_ids {
        let _ = crate::services::quasar_social_chat::on_character_local_chat_membership_refreshed(
            &ctx.quasar_gateway,
            &ctx.db,
            mid,
            now_unix,
        );
    }
}

pub(crate) fn sync_all_alliance_timers(ctx: &ServerContext) {
    let now_unix = ctx.now_unix();
    let due_aids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let mut ids: Vec<i64> = snap
            .alliance_war_state
            .alliances
            .iter()
            .filter_map(|(&aid, meta)| {
                let has_due_app = meta
                    .applications
                    .iter()
                    .any(|app| app.3 == "Accepted" && app.4.is_some_and(|eff| now_unix >= eff));
                let has_due_leave = meta.pending_leaves.values().any(|&eff| now_unix >= eff);
                (has_due_app || has_due_leave).then_some(aid)
            })
            .collect();
        ids.sort_unstable();
        ids
    });
    if due_aids.is_empty() {
        return;
    }
    let events = ctx.db.with_mut_snapshot(|snap| {
        let mut out = Vec::new();
        for aid in due_aids {
            let (_, ev) = sync_alliance_timers_in_snap(snap, aid, now_unix);
            if let Some(e) = ev {
                out.push(e);
            }
        }
        out
    });
    for ev in events {
        emit_synced_alliance_membership(ctx, ev, now_unix);
    }
}

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
    bound_obj_id: Option<i64>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("fleetSvc", "InitFleet") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            if crate::services::fleet_social::fleet_social_notify::character_active_fleet_id(ctx, char_id).is_some() {
                return Some(Err(AllianceRpcError::AlreadyInFleet.into_rpc()));
            }
            let fid = ctx.db.try_with_mut_snapshot(|snap| {
                for ch in snap.characters.values_mut() {
                    if let Some(stale_fid) = ch.fleet_id {
                        if !snap.fleets.contains_key(&stale_fid) {
                            ch.fleet_id = None;
                        }
                    }
                }
                snap.next_entity_id += 1;
                let id = snap.next_entity_id;
                let mut wing_details = HashMap::new();
                wing_details.insert(1, FleetWingRecord { wing_id: 1, name: "Wing 1".into(), commander_id: None, squad_ids: vec![1] });
                let mut squad_details = HashMap::new();
                squad_details.insert(1, FleetSquadRecord { squad_id: 1, wing_id: 1, name: "Squad 1".into(), commander_id: Some(char_id) });
                let mut member_details = HashMap::new();
                member_details.insert(char_id, FleetMemberRecord {
                    character_id: char_id,
                    role: FleetRole::FleetCommander,
                    wing_id: Some(1),
                    squad_id: Some(1),
                    takes_fleet_warp: true,
                    accepts_regroup: true,
                    accepts_conduit_jumps: true,
                    job: 2,
                    role_name: "Fleet Commander".into(),
                    join_time_unix: ctx.now_unix(),
                });
                snap.fleets.insert(id, FleetRecord {
                    fleet_id: id,
                    boss_id: char_id,
                    members: vec![char_id],
                    wings: vec![1],
                    squads: vec![1],
                    free_move: true,
                    is_registered: true,
                    wing_details,
                    squad_details,
                    member_details,
                    ..Default::default()
                });
                if let Some(ch) = snap.characters.get_mut(&char_id) {
                    ch.fleet_id = Some(id);
                }
                Ok::<_, std::convert::Infallible>(id)
            }).unwrap();
            {
                let mut ex = ctx.fleet_extras.lock().unwrap();
                ex.options.insert(fid, crate::services::fleet_social::fleet_social_notify::options_keyval(true, true, None));
                ex.wing_squad_hierarchy.insert(fid, (vec![1], vec![1]));
                ex.fleet_names.insert(fid, format!("Fleet {fid}"));
                ex.max_sizes.insert(fid, 256);
                ex.auto_join_squads.insert(fid, None);
            }
            session.fleet_id = Some(fid);
            Some(Ok(PyRep::keyval([("fleetID", PyRep::Integer(fid)), ("bossID", PyRep::Integer(char_id))])))
        }

        // =====================================================================
        // Alliances (`feat:alliance.*`)
        // =====================================================================
        ("corpRegistry", "CreateAlliance") | ("allianceRegistry", "CreateAlliance") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = crate::router::RpcArgs::positional(args);
            let name = match rpc.opt_str_max(0, "name", 100, 400) {
                Ok(v) => v.unwrap_or("New Eden Coalition").trim(),
                Err(e) => return Some(Err(e)),
            };
            let short_name = match rpc.opt_str_max(1, "shortName", 16, 64) {
                Ok(v) => v.unwrap_or("NECO").trim(),
                Err(e) => return Some(Err(e)),
            };
            let description = match rpc.opt_str_max(2, "description", 2_000, 8_000) {
                Ok(v) => v.unwrap_or(""),
                Err(e) => return Some(Err(e)),
            };
            let url = match rpc.opt_str_max(3, "url", 256, 1_024) {
                Ok(v) => v.unwrap_or(""),
                Err(e) => return Some(Err(e)),
            };
            if name.is_empty() || short_name.is_empty() || short_name.len() > 5 {
                return Some(Err(AllianceRpcError::InvalidAllianceName.into_rpc()));
            }
            let alliance_fee = IskCents::from_isk(1_000_000_000);
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now_unix);
                let corp_id = actor.corp_id;
                if snap.alliances.values().any(|a| {
                    a.name.eq_ignore_ascii_case(name)
                        || a.short_name.eq_ignore_ascii_case(short_name)
                }) {
                    return Err(AllianceRpcError::AllianceNameTaken.into_rpc());
                }
                if corp_id > 0 && is_npc_corporation(&ctx.sde, corp_id) {
                    return Err(AllianceRpcError::NpcCorpCannotCreateAlliance.into_rpc());
                }
                if !actor.corp_exists {
                    return Err(AllianceRpcError::CorporationNotFound(corp_id).into_rpc());
                }
                if !actor.is_ceo {
                    return Err(AllianceRpcError::OnlyCeoCanCreateAlliance.into_rpc());
                }
                if eve_db::corp_actor::resolve_corp_alliance_id(
                    snap,
                    &ctx.sde,
                    corp_id,
                    snap.characters.get(&char_id),
                )
                .is_some()
                {
                    return Err(AllianceRpcError::AlreadyInAlliance(
                        "Corporation is already in an alliance",
                    )
                    .into_rpc());
                }
                let new_bal = snap
                    .corporations
                    .get_mut(&corp_id)
                    .ok_or_else(|| AllianceRpcError::CorporationNotFound(corp_id).into_rpc())?
                    .debit_division(1, alliance_fee)
                    .ok_or_else(|| AllianceRpcError::InsufficientAllianceFee.into_rpc())?
                    .to_f64_isk();
                let next_jid = snap
                    .corp_wallet_journals
                    .values()
                    .flatten()
                    .map(|j| j.id)
                    .max()
                    .unwrap_or(500_000)
                    + 1;
                snap.corp_wallet_journals
                    .entry((corp_id, 1))
                    .or_default()
                    .push(eve_db::snapshot_ext::CorpWalletJournalRecord {
                        id: next_jid,
                        date_unix: now_unix,
                        ref_type: "alliance_creation_fee".into(),
                        description: format!("Alliance registration fee for {name} [{short_name}]"),
                        amount: -1_000_000_000.0,
                        balance: new_bal,
                        first_party_id: Some(corp_id),
                        second_party_id: Some(1_000_125),
                        reason: Some(short_name.to_string()),
                    });
                snap.next_entity_id += 1;
                let aid = snap.allocate_alliance_id();
                snap.alliances.insert(
                    aid,
                    AllianceRecord {
                        alliance_id: aid,
                        name: name.to_string(),
                        short_name: short_name.to_string(),
                        executor_corp_id: corp_id,
                        member_corp_ids: HashSet::from([corp_id]),
                    },
                );
                snap.set_corporation_alliance(corp_id, Some(aid));
                snap.alliance_lifecycle_meta.insert(
                    aid,
                    eve_db::snapshot_ext::AllianceLifecycleMeta {
                        creator_id: char_id,
                        creator_corporation_id: corp_id,
                        date_founded_unix: now_unix,
                        faction_id: None,
                    },
                );
                let mut meta = AllianceMeta::default();
                meta.description = description.to_string();
                meta.url = url.to_string();
                meta.emblem_entitlements = true;
                meta.executor_votes.insert(corp_id, corp_id);
                meta.employment_history.push((corp_id, now_unix, None));
                snap.alliance_war_state.alliances.insert(aid, meta);
                Ok((aid, corp_id))
            });
            match res {
                Ok((aid, corp_id)) => {
                    session.alliance_id = Some(aid);
                    let change = PyRep::Dict(vec![
                        (PyRep::String(("allianceID").into()), PyRep::Tuple(vec![PyRep::None, PyRep::Integer(aid)])),
                        (PyRep::String(("allianceName").into()), PyRep::Tuple(vec![PyRep::None, PyRep::String(name.to_string())])),
                        (PyRep::String(("shortName").into()), PyRep::Tuple(vec![PyRep::None, PyRep::String(short_name.to_string())])),
                        (PyRep::String(("executorCorpID").into()), PyRep::Tuple(vec![PyRep::None, PyRep::Integer(corp_id)])),
                    ]);
                    ctx.emit_typed(
                        NotificationTarget::Alliance(aid),
                        OnAllianceChanged {
                            alliance_id: aid,
                            change,
                        },
                    );
                    Some(Ok(PyRep::keyval([
                        ("allianceID", PyRep::Integer(aid)),
                        ("allianceName", PyRep::String(name.to_string())),
                        ("shortName", PyRep::String(short_name.to_string())),
                        ("executorCorpID", PyRep::Integer(corp_id)),
                        ("feeChargedISK", PyRep::Real(1_000_000_000.0)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("corpRegistry", "ApplyToJoinAlliance") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = crate::router::RpcArgs::positional(args);
            let aid = match rpc.req_positive_i64(0, "allianceID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let msg = match rpc.opt_str_max(1, "applicationText", 1_000, 4_000) {
                Ok(v) => v.unwrap_or(""),
                Err(e) => return Some(Err(e)),
            };
            let now_unix = ctx.now_unix();
            let corp_id = match ctx.db.try_with_mut_snapshot(|snap| -> Result<i64, BridgeRpcError> {
                let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now_unix);
                let corp_id = actor.corp_id;
                if !actor.corp_exists {
                    return Err(AllianceRpcError::CorporationNotFound(corp_id).into_rpc());
                }
                if !actor.is_ceo {
                    return Err(AllianceRpcError::OnlyCeoCanApplyAlliance.into_rpc());
                }
                if eve_db::corp_actor::resolve_corp_alliance_id(
                    snap,
                    &ctx.sde,
                    corp_id,
                    snap.characters.get(&char_id),
                )
                .is_some()
                {
                    return Err(
                        AllianceRpcError::AlreadyInAlliance("Leave the current alliance first")
                            .into_rpc(),
                    );
                }
                if !snap.alliances.contains_key(&aid) {
                    return Err(AllianceRpcError::AllianceNotFound(aid).into_rpc());
                }
                let meta = snap.alliance_war_state.alliances.entry(aid).or_default();
                meta.applications.retain(|a| a.0 != corp_id);
                meta.applications
                    .push((corp_id, msg.to_string(), now_unix, "Pending".into(), None));
                Ok(corp_id)
            }) {
                Ok(c) => c,
                Err(e) => return Some(Err(e)),
            };
            let app_change = PyRep::Dict(vec![
                (PyRep::String(("allianceID").into()), PyRep::Tuple(vec![PyRep::None, PyRep::Integer(aid)])),
                (PyRep::String(("corporationID").into()), PyRep::Tuple(vec![PyRep::None, PyRep::Integer(corp_id)])),
                (PyRep::String(("applicationText").into()), PyRep::Tuple(vec![PyRep::None, PyRep::String(msg.to_string())])),
                (PyRep::String(("state").into()), PyRep::Tuple(vec![PyRep::None, PyRep::String(("Pending").into())])),
            ]);
            ctx.emit_typed(
                NotificationTarget::Alliance(aid),
                OnAllianceApplicationChanged {
                    alliance_id: aid,
                    corp_id,
                    change: app_change.clone(),
                },
            );
            ctx.emit_typed_with_id_type(
                NotificationTarget::Corporation(corp_id),
                "corpid",
                OnAllianceApplicationChanged {
                    alliance_id: aid,
                    corp_id,
                    change: app_change,
                },
            );
            Some(Ok(PyRep::keyval([
                ("allianceID", PyRep::Integer(aid)),
                ("corporationID", PyRep::Integer(corp_id)),
                ("status", PyRep::String("Pending".into())),
            ])))
        }

        ("allianceRegistry", "UpdateApplication") | ("corpRegistry", "UpdateApplication") => {
            Some(handle_update_alliance_application(ctx, session, args, _kwargs))
        }

        ("corpRegistry", "GetAllianceApplications") | ("allianceRegistry", "GetAllianceApplications") => {
            Some(handle_get_alliance_applications(ctx, session, args))
        }

        ("corpRegistry", "DeleteAllianceApplication") => {
            Some(handle_delete_alliance_application(ctx, session, args))
        }

        ("allianceRegistry", "allianceID" | "shortName" | "executorCorpID" | "creatorCorpID" | "creatorCharID" | "allowWar") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let explicit_aid = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&id| id > 0)
                .or_else(|| bound_obj_id.filter(|&id| id > 0));
            let now_unix = ctx.now_unix();
            let info: Result<_, i64> = ctx.db.with_snapshot(|snap| {
                let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, explicit_aid, now_unix).unwrap_or(0);
                let a = snap.alliances.get(&aid).ok_or(aid)?;
                let meta = snap.alliance_lifecycle_meta.get(&aid);
                let creator_corp = meta.map(|m| m.creator_corporation_id).unwrap_or(a.executor_corp_id);
                let creator_char = meta.map(|m| m.creator_id).or_else(|| snap.corporations.get(&creator_corp).map(|c| c.ceo_id)).unwrap_or(0);
                Ok((a.alliance_id, a.short_name.clone(), a.executor_corp_id, creator_corp, creator_char))
            });
            let (aid_val, short_name, exec_id, creator_corp_id, creator_char_id) = match info {
                Ok(v) => v,
                Err(aid) => {
                    return Some(Err(AllianceRpcError::AllianceNotFound(aid).into_rpc()));
                }
            };
            let rep = match method {
                "allianceID" => PyRep::Integer(aid_val),
                "shortName" => PyRep::String(short_name),
                "executorCorpID" => PyRep::Integer(exec_id),
                "creatorCorpID" => PyRep::Integer(creator_corp_id),
                "creatorCharID" => PyRep::Integer(creator_char_id),
                "allowWar" => PyRep::Bool(true),
                _ => PyRep::None,
            };
            Some(Ok(rep))
        }

        ("allianceRegistry", "GetAlliance") | ("allianceRegistry", "GetAlliancePublicInfo") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let explicit_aid = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&id| id > 0)
                .or_else(|| bound_obj_id.filter(|&id| id > 0));
            let now_unix = ctx.now_unix();
            let info: Result<_, i64> = ctx.db.with_snapshot(|snap| {
                let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, explicit_aid, now_unix).unwrap_or(0);
                let a = snap.alliances.get(&aid).ok_or(aid)?;
                let meta = snap.alliance_lifecycle_meta.get(&aid);
                let creator_corp = meta.map(|m| m.creator_corporation_id).unwrap_or(a.executor_corp_id);
                let creator_char = meta.map(|m| m.creator_id).or_else(|| snap.corporations.get(&creator_corp).map(|c| c.ceo_id)).unwrap_or(0);
                let start_date = meta.map(|m| m.date_founded_unix as i64).unwrap_or(0);
                let (desc, url, logo, emblem, dictatorial) = snap
                    .alliance_war_state
                    .alliances
                    .get(&aid)
                    .map(|m| (m.description.clone(), m.url.clone(), m.logo, m.emblem_entitlements, m.dictatorial))
                    .unwrap_or_default();
                Ok((
                    a.alliance_id,
                    a.name.clone(),
                    a.short_name.clone(),
                    a.executor_corp_id,
                    a.member_corp_ids.len() as i64,
                    creator_corp,
                    creator_char,
                    start_date,
                    desc,
                    url,
                    logo,
                    emblem,
                    dictatorial,
                ))
            });
            let (id, name, short, exec, cnt, creator_corp, creator_char, start_date, desc, url, logo, emblem, dictatorial) = match info {
                Ok(v) => v,
                Err(aid) => {
                    return Some(Err(AllianceRpcError::AllianceNotFound(aid).into_rpc()));
                }
            };
            Some(Ok(PyRep::keyval([
                ("allianceID", PyRep::Integer(id)), ("allianceName", PyRep::String(name)), ("shortName", PyRep::String(short)),
                ("executorCorpID", PyRep::Integer(exec)), ("creatorCorpID", PyRep::Integer(creator_corp)), ("creatorCharID", PyRep::Integer(creator_char)),
                ("startDate", PyRep::Integer(start_date)), ("memberCount", PyRep::Integer(cnt)), ("description", PyRep::String(desc)),
                ("url", PyRep::String(url)), ("shape1", PyRep::Integer(logo.0)), ("shape2", PyRep::Integer(logo.1)),
                ("shape3", PyRep::Integer(logo.2)), ("color", PyRep::Integer(logo.3)), ("emblemEntitlements", PyRep::Bool(emblem)),
                ("dictatorial", PyRep::Bool(dictatorial)), ("allowWar", PyRep::Bool(true)),
                ("deleted", PyRep::Bool(false)), ("warFactionID", PyRep::None),
            ])))
        }

        ("allianceRegistry", "GetAllianceMembers") | ("allianceRegistry", "GetAllianceMembersOlderThan") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let explicit_aid = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&id| id > 0)
                .or_else(|| bound_obj_id.filter(|&id| id > 0));
            let now_unix = ctx.now_unix();
            let rows = ctx.db.with_snapshot(|snap| {
                let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, explicit_aid, now_unix).unwrap_or(0);
                snap.alliances.get(&aid).map(|a| {
                    a.member_corp_ids.iter().map(|&cid| vec![PyRep::Integer(cid), PyRep::Integer(aid)]).collect::<Vec<_>>()
                }).unwrap_or_default()
            });
            Some(Ok(PyRep::rowset(vec!["corporationID", "allianceID"], rows)))
        }

        ("allianceRegistry", "GetEmploymentRecord") => {
            Some(handle_get_alliance_employment_record(ctx, session, args, bound_obj_id))
        }

        ("allianceRegistry", "GetRankedAlliances") => {
            let _ = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let max_len = args.first().and_then(|a| a.as_i64());
            let rows = ctx.db.with_snapshot(|snap| {
                let mut list: Vec<_> = snap.alliances.values().map(|a| {
                    let pilot_count: i64 = a.member_corp_ids.iter().map(|cid| {
                        snap.corporations.get(cid).map(|c| c.members.len().max(1) as i64).unwrap_or(1)
                    }).sum();
                    let meta = snap.alliance_lifecycle_meta.get(&a.alliance_id);
                    let creator_corp = meta.map(|m| m.creator_corporation_id).unwrap_or(a.executor_corp_id);
                    let creator_char = meta.map(|m| m.creator_id).or_else(|| snap.corporations.get(&creator_corp).map(|c| c.ceo_id)).unwrap_or(0);
                    let start_date = meta.map(|m| m.date_founded_unix as i64).unwrap_or(0);
                    (a, pilot_count, a.member_corp_ids.len() as i64, creator_corp, creator_char, start_date)
                }).collect();
                list.sort_by_key(|(a, pilots, corps, _, _, _)| (std::cmp::Reverse(*pilots), std::cmp::Reverse(*corps), a.alliance_id));
                if let Some(m) = max_len.filter(|&m| m > 0) {
                    list.truncate(m as usize);
                }
                list.into_iter().map(|(a, pilots, _, creator_corp, creator_char, start_date)| {
                    vec![
                        PyRep::Integer(a.alliance_id),
                        PyRep::String(a.name.clone()),
                        PyRep::String(a.short_name.clone()),
                        PyRep::Integer(a.executor_corp_id),
                        PyRep::Integer(pilots),
                        PyRep::Integer(creator_corp),
                        PyRep::Integer(creator_char),
                        PyRep::Integer(start_date),
                    ]
                }).collect::<Vec<_>>()
            });
            Some(Ok(PyRep::rowset(
                vec!["allianceID", "allianceName", "shortName", "executorCorpID", "memberCount", "creatorCorpID", "creatorID", "startDate"],
                rows,
            )))
        }

        ("allianceRegistry", "GetDaysInAlliance") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let explicit_corp = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| -> Result<i64, BridgeRpcError> {
                let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now_unix);
                let corp_id = explicit_corp
                    .or_else(|| (!actor.is_excluded && actor.corp_id > 0).then_some(actor.corp_id))
                    .unwrap_or(0);
                let aid = if corp_id > 0 {
                    eve_db::corp_actor::resolve_corp_alliance_id(snap, &ctx.sde, corp_id, None)
                        .unwrap_or(0)
                } else {
                    0
                };
                if aid <= 0 || !snap.alliances.get(&aid).is_some_and(|a| a.member_corp_ids.contains(&corp_id)) {
                    return Err(AllianceRpcError::NotInAlliance(format!(
                        "Corporation {corp_id} is not in alliance {aid}"
                    ))
                    .into_rpc());
                }
                let start = snap.alliance_war_state.alliances.get(&aid).and_then(|m| {
                    m.employment_history
                        .iter()
                        .rev()
                        .find(|r| r.0 == corp_id && r.2.is_none())
                        .map(|r| r.1)
                });
                Ok(match start {
                    Some(s) => (now_unix.saturating_sub(s) / 86_400) as i64,
                    None => 0,
                })
            });
            match res {
                Ok(days) => Some(Ok(PyRep::Integer(days))),
                Err(e) => Some(Err(e)),
            }
        }

        ("allianceRegistry", "DeclareExecutorSupport") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let target_arg = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
            let now_unix = ctx.now_unix();
            let out = ctx.db.try_with_mut_snapshot(|snap| -> Result<_, BridgeRpcError> {
                let corp_id = require_corp_director_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                let target_corp_id = target_arg.unwrap_or(corp_id);
                let aid = eve_db::corp_actor::resolve_corp_alliance_id(
                    snap,
                    &ctx.sde,
                    corp_id,
                    snap.characters.get(&char_id),
                )
                .unwrap_or(0);
                let timer_ev = if aid > 0 {
                    sync_alliance_timers_in_snap(snap, aid, now_unix).1
                } else {
                    None
                };
                let member_corps = snap
                    .alliances
                    .get(&aid)
                    .map(|a| a.member_corp_ids.clone())
                    .unwrap_or_default();
                if aid <= 0 || !member_corps.contains(&corp_id) || !member_corps.contains(&target_corp_id) {
                    return Err(AllianceRpcError::NotInAlliance(
                        "Both corporations must be members of the alliance".into(),
                    )
                    .into_rpc());
                }
                if snap
                    .alliance_war_state
                    .alliances
                    .get(&aid)
                    .is_some_and(|m| m.dictatorial)
                {
                    return Err(AllianceRpcError::DictatorialAlliance(aid).into_rpc());
                }
                let new_exec = {
                    let meta = snap.alliance_war_state.alliances.entry(aid).or_default();
                    meta.executor_votes.insert(corp_id, target_corp_id);
                    let mut tally: HashMap<i64, usize> = HashMap::new();
                    for (&voter, &cand) in &meta.executor_votes {
                        if member_corps.contains(&voter) && member_corps.contains(&cand) {
                            *tally.entry(cand).or_default() += 1;
                        }
                    }
                    let majority = (member_corps.len() / 2) + 1;
                    tally
                        .into_iter()
                        .filter(|&(_, cnt)| cnt >= majority)
                        .map(|(cand, _)| cand)
                        .min()
                };
                let mut exec_changed = None;
                if let Some(exec_id) = new_exec {
                    if let Some(al) = snap.alliances.get_mut(&aid) {
                        let old_exec = al.executor_corp_id;
                        al.executor_corp_id = exec_id;
                        exec_changed = Some((old_exec, exec_id));
                    }
                }
                let current_exec = snap
                    .alliances
                    .get(&aid)
                    .map(|a| a.executor_corp_id)
                    .unwrap_or(0);
                Ok((aid, target_corp_id, current_exec, exec_changed, timer_ev))
            });
            match out {
                Ok((aid, target_corp_id, current_exec, exec_changed, timer_ev)) => {
                    if let Some(ev) = timer_ev {
                        emit_synced_alliance_membership(ctx, ev, now_unix);
                    }
                    if let Some((old_exec, exec_id)) = exec_changed {
                        let change = PyRep::Dict(vec![(
                            PyRep::String(("executorCorpID").into()),
                            PyRep::Tuple(vec![PyRep::Integer(old_exec), PyRep::Integer(exec_id)]),
                        )]);
                        ctx.emit_typed(
                            NotificationTarget::Alliance(aid),
                            OnAllianceChanged {
                                alliance_id: aid,
                                change,
                            },
                        );
                    }
                    Some(Ok(PyRep::keyval([
                        ("allianceID", PyRep::Integer(aid)),
                        ("supportedCorpID", PyRep::Integer(target_corp_id)),
                        ("executorCorpID", PyRep::Integer(current_exec)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("allianceRegistry", "KickMember") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let target_corp = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let now_unix = ctx.now_unix();
            let out = ctx.db.try_with_mut_snapshot(|snap| -> Result<_, BridgeRpcError> {
                let pre_actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now_unix);
                let caller_corp = pre_actor.corp_id;
                let pre_aid = if caller_corp > 0 {
                    eve_db::corp_actor::resolve_corp_alliance_id(
                        snap,
                        &ctx.sde,
                        caller_corp,
                        snap.characters.get(&char_id),
                    )
                    .unwrap_or(0)
                } else {
                    0
                };
                let pre_ev = if pre_aid > 0 {
                    sync_alliance_timers_in_snap(snap, pre_aid, now_unix).1
                } else {
                    None
                };
                let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                let post_ev = sync_alliance_timers_in_snap(snap, aid, now_unix).1;
                let is_member = snap
                    .alliances
                    .get(&aid)
                    .is_some_and(|a| a.member_corp_ids.contains(&target_corp));
                if !is_member {
                    return Err(AllianceRpcError::AllianceMemberNotFound(target_corp, aid).into_rpc());
                }
                if crate::domain::wars::is_entity_in_ongoing_war(snap, target_corp, Some(aid), now_unix) {
                    return Err(AllianceRpcError::CannotLeaveDuringWar.into_rpc());
                }
                snap.alliance_war_state
                    .alliances
                    .entry(aid)
                    .or_default()
                    .pending_leaves
                    .insert(target_corp, now_unix);
                let (closed, kick_ev) = sync_alliance_timers_in_snap(snap, aid, now_unix);
                Ok((aid, caller_corp, closed, [pre_ev, post_ev, kick_ev]))
            });
            match out {
                Ok((aid, caller_corp, closed, events)) => {
                    for ev in events.into_iter().flatten() {
                        emit_synced_alliance_membership(ctx, ev, now_unix);
                    }
                    if target_corp == caller_corp {
                        session.alliance_id = None;
                    }
                    Some(Ok(PyRep::keyval([
                        ("allianceID", PyRep::Integer(aid)),
                        ("corporationID", PyRep::Integer(target_corp)),
                        ("removed", PyRep::Bool(true)),
                        ("allianceClosed", PyRep::Bool(closed)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("allianceRegistry", "DeleteMember") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let target_arg = args.first().and_then(|a| a.as_i64());
            let now_unix = ctx.now_unix();
            let eff = now_unix + 86_400;
            let out = ctx.db.try_with_mut_snapshot(|snap| -> Result<_, BridgeRpcError> {
                let caller_corp = require_corp_director_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                let target_corp = target_arg.unwrap_or(caller_corp);
                if target_corp != caller_corp {
                    return Err(AllianceRpcError::OnlyWithdrawOwnCorp.into_rpc());
                }
                let pre_aid = eve_db::corp_actor::resolve_corp_alliance_id(
                    snap,
                    &ctx.sde,
                    caller_corp,
                    snap.characters.get(&char_id),
                )
                .unwrap_or(0);
                if pre_aid <= 0 {
                    return Err(AllianceRpcError::NotInAlliance(
                        "Your corporation is not in an alliance".into(),
                    )
                    .into_rpc());
                }
                let timer_ev = sync_alliance_timers_in_snap(snap, pre_aid, now_unix).1;
                let is_member = snap
                    .alliances
                    .get(&pre_aid)
                    .is_some_and(|a| a.member_corp_ids.contains(&caller_corp));
                if !is_member {
                    return Err(AllianceRpcError::NotInAlliance(
                        "Your corporation is not a member of an alliance".into(),
                    )
                    .into_rpc());
                }
                if crate::domain::wars::is_entity_in_ongoing_war(snap, caller_corp, Some(pre_aid), now_unix) {
                    return Err(AllianceRpcError::CannotLeaveDuringWar.into_rpc());
                }
                snap.alliance_war_state
                    .alliances
                    .entry(pre_aid)
                    .or_default()
                    .pending_leaves
                    .insert(caller_corp, eff);
                Ok((pre_aid, caller_corp, timer_ev))
            });
            match out {
                Ok((pre_aid, caller_corp, timer_ev)) => {
                    if let Some(ev) = timer_ev {
                        emit_synced_alliance_membership(ctx, ev, now_unix);
                    }
                    Some(Ok(PyRep::keyval([
                        ("allianceID", PyRep::Integer(pre_aid)),
                        ("corporationID", PyRep::Integer(caller_corp)),
                        ("leaveEffectiveTime", PyRep::Integer(eff as i64)),
                        ("delaySeconds", PyRep::Integer(86_400)),
                        ("allianceClosed", PyRep::Bool(false)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("allianceRegistry", "AddAllianceContact")
        | ("allianceRegistry", "EditAllianceContact")
        | ("allianceRegistry", "EditContactsRelationshipID") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = crate::router::RpcArgs::positional(args);
            let contact_id = match rpc.req_positive_i64(0, "contactID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let standing = match rpc.req_finite_f64(1, "standing") {
                Ok(s) if (-10.0..=10.0).contains(&s) => s,
                _ => {
                    return Some(Err(AllianceRpcError::InvalidStanding.into_rpc()));
                }
            };
            let label_mask = if matches!(args.get(2), Some(PyRep::Bool(_))) {
                args.get(4)
                    .and_then(|a| a.as_i64())
                    .map(|v| v.max(0) as u64)
                    .unwrap_or(0)
            } else {
                match rpc.opt_u64(2, "labelMask") {
                    Ok(v) => v.unwrap_or(0),
                    Err(e) => return Some(Err(e)),
                }
            };
            let now_unix = ctx.now_unix();
            let (aid, prev) = match ctx.db.try_with_mut_snapshot(|snap| {
                let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                let ctype = if snap.alliances.contains_key(&contact_id) {
                    "alliance"
                } else if snap.corporations.contains_key(&contact_id)
                    || ctx.sde.npc_corporations.contains_key(&contact_id)
                {
                    "corporation"
                } else {
                    "character"
                };
                let list = snap.alliance_contacts.entry(aid).or_default();
                let prev = list
                    .iter()
                    .find(|c| c.contact_id == contact_id)
                    .map(|c| (c.standing, label_mask_from_ids(&c.label_ids)));
                list.retain(|c| c.contact_id != contact_id);
                list.push(eve_db::SocialContactRecord {
                    contact_id,
                    contact_type: ctype.into(),
                    standing,
                    is_watched: false,
                    is_blocked: false,
                    label_ids: label_ids_from_mask(label_mask),
                });
                list.sort_by_key(|c| c.contact_id);
                Ok((aid, prev))
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (old_st, old_mask) = prev.map_or((PyRep::None, PyRep::None), |(s, m)| (PyRep::Real(s), PyRep::Integer(m as i64)));
            let rel_change = PyRep::Dict(vec![
                (PyRep::String(("toID").into()), PyRep::Tuple(vec![prev.map_or(PyRep::None, |_| PyRep::Integer(contact_id)), PyRep::Integer(contact_id)])),
                (PyRep::String(("relationshipID").into()), PyRep::Tuple(vec![old_st, PyRep::Real(standing)])),
                (PyRep::String(("labelMask").into()), PyRep::Tuple(vec![old_mask, PyRep::Integer(label_mask as i64)])),
            ]);
            ctx.emit_typed(
                NotificationTarget::Alliance(aid),
                OnAllianceRelationshipChanged {
                    alliance_id: aid,
                    to_id: contact_id,
                    change: rel_change,
                },
            );
            ctx.emit_typed(
                NotificationTarget::Alliance(aid),
                OnSetAllianceStanding {
                    contact_id,
                    standing,
                },
            );
            ctx.emit_typed_with_id_type(
                NotificationTarget::Alliance(aid),
                "allianceid",
                OnOrganizationContactsUpdated {
                    owner_id: aid,
                    updates: PyRep::List(vec![PyRep::Tuple(vec![
                        PyRep::Integer(contact_id),
                        PyRep::Real(standing),
                        PyRep::Integer(label_mask as i64),
                    ])]),
                },
            );
            Some(Ok(PyRep::keyval([
                ("contactID", PyRep::Integer(contact_id)),
                ("relationshipID", PyRep::Real(standing)),
                ("labelMask", PyRep::Integer(label_mask as i64)),
            ])))
        }

        ("allianceRegistry", "RemoveAllianceContacts") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let ids: Vec<i64> = match args.first() {
                Some(PyRep::List(v)) | Some(PyRep::Tuple(v)) => v.iter().filter_map(|x| x.as_i64()).collect(),
                Some(other) => other.as_i64().into_iter().collect(),
                None => Vec::new(),
            };
            let now_unix = ctx.now_unix();
            let (aid, removed_contacts) = match ctx.db.try_with_mut_snapshot(|snap| {
                let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                let mut out = Vec::new();
                if let Some(list) = snap.alliance_contacts.get_mut(&aid) {
                    for &cid in &ids {
                        let prev = list
                            .iter()
                            .find(|c| c.contact_id == cid)
                            .map(|c| (c.standing, label_mask_from_ids(&c.label_ids)));
                        list.retain(|c| c.contact_id != cid);
                        out.push((cid, prev));
                    }
                }
                Ok((aid, out))
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            for (cid, prev) in removed_contacts {
                let old_st = prev.map_or(PyRep::None, |(s, _)| PyRep::Real(s));
                let rel_change = PyRep::Dict(vec![
                    (PyRep::String(("toID").into()), PyRep::Tuple(vec![PyRep::Integer(cid), PyRep::None])),
                    (PyRep::String(("relationshipID").into()), PyRep::Tuple(vec![old_st, PyRep::None])),
                ]);
                ctx.emit_typed(
                    NotificationTarget::Alliance(aid),
                    OnAllianceRelationshipChanged {
                        alliance_id: aid,
                        to_id: cid,
                        change: rel_change,
                    },
                );
            }
            Some(Ok(PyRep::List(ids.into_iter().map(PyRep::Integer).collect())))
        }

        ("allianceRegistry", "GetAllianceContacts") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let mut items: Vec<(PyRep, Vec<PyRep>)> = ctx.db.with_snapshot(|snap| {
                let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix).unwrap_or(0);
                snap.alliance_contacts
                    .get(&aid)
                    .map(|list| {
                        list.iter()
                            .map(|c| {
                                (
                                    PyRep::Integer(c.contact_id),
                                    vec![
                                        PyRep::Integer(c.contact_id),
                                        PyRep::Real(c.standing),
                                        PyRep::Integer(label_mask_from_ids(&c.label_ids) as i64),
                                    ],
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            });
            items.sort_by_key(|(k, _)| k.as_i64());
            Some(Ok(PyRep::index_rowset(
                "contactID",
                vec!["contactID", "relationshipID", "labelMask"],
                items,
            )))
        }

        ("allianceRegistry", "CreateLabel") | ("allianceRegistry", "EditLabel") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let (lid, name, color) = match ctx.db.try_with_mut_snapshot(|snap| {
                let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                let labels = snap.alliance_contact_labels.entry(aid).or_default();
                let (lid, name, color) = if method == "EditLabel"
                    && args.first().and_then(|a| a.as_i64()).is_some()
                {
                    let id = args.first().and_then(|a| a.as_i64()).unwrap_or(1);
                    let existing_name = labels
                        .iter()
                        .find(|(lid, _)| *lid == id)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| "Coalition".into());
                    let n = args
                        .get(1)
                        .and_then(|a| a.as_str())
                        .unwrap_or(&existing_name)
                        .to_string();
                    let c = args
                        .get(2)
                        .and_then(|a| a.as_i64())
                        .map(|v| v as u32)
                        .unwrap_or(0x00FF00);
                    (id, n, c)
                } else {
                    let n = args
                        .first()
                        .and_then(|a| a.as_str())
                        .unwrap_or("Coalition")
                        .to_string();
                    let c = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0x00FF00) as u32;
                    let next_bit = (0..30)
                        .map(|b| 1i64 << b)
                        .find(|id| !labels.iter().any(|(lid, _)| lid == id))
                        .unwrap_or(1);
                    (next_bit, n, c)
                };
                labels.retain(|(id, _)| *id != lid);
                labels.push((lid, name.clone()));
                labels.sort_by_key(|(id, _)| *id);
                Ok((lid, name, color))
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(Ok(PyRep::keyval([
                ("labelID", PyRep::Integer(lid)),
                ("name", PyRep::String(name)),
                ("color", PyRep::Integer(color as i64)),
            ])))
        }

        ("allianceRegistry", "GetLabels") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let mut rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
                let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix).unwrap_or(0);
                snap.alliance_contact_labels
                    .get(&aid)
                    .map(|labels| {
                        labels
                            .iter()
                            .map(|(lid, name)| {
                                vec![
                                    PyRep::Integer(*lid),
                                    PyRep::String(name.clone()),
                                    PyRep::Integer(0x00FF00),
                                ]
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            });
            rows.sort_by_key(|r| r[0].as_i64());
            Some(Ok(PyRep::rowset(vec!["labelID", "name", "color"], rows)))
        }

        ("allianceRegistry", "DeleteLabel")
        | ("allianceRegistry", "AssignLabels")
        | ("allianceRegistry", "RemoveLabels") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let (lid, contact_ids): (i64, Vec<i64>) = match (args.first(), args.get(1)) {
                (Some(PyRep::List(items) | PyRep::Tuple(items)), _) => (
                    args.get(1).and_then(|a| a.as_i64()).unwrap_or(1),
                    items.iter().filter_map(|v| v.as_i64()).collect(),
                ),
                (Some(a0), Some(PyRep::List(items) | PyRep::Tuple(items))) => (
                    a0.as_i64().unwrap_or(1),
                    items.iter().filter_map(|v| v.as_i64()).collect(),
                ),
                _ => {
                    let a0 = args.first().and_then(|a| a.as_i64()).unwrap_or(1);
                    let a1 = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0);
                    if a0 >= 1_000_000 && a1 > 0 && a1 < 1_000_000 {
                        (a1, vec![a0])
                    } else {
                        (a0, vec![a1])
                    }
                }
            };
            let now_unix = ctx.now_unix();
            if let Err(e) = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                if method == "DeleteLabel" {
                    if let Some(labels) = snap.alliance_contact_labels.get_mut(&aid) {
                        labels.retain(|(id, _)| *id != lid);
                    }
                    if let Some(contacts) = snap.alliance_contacts.get_mut(&aid) {
                        for c in contacts {
                            let mask = label_mask_from_ids(&c.label_ids) & !(lid as u64);
                            c.label_ids = label_ids_from_mask(mask);
                        }
                    }
                } else {
                    let contacts = snap.alliance_contacts.entry(aid).or_default();
                    for cid in contact_ids {
                        if let Some(entry) = contacts.iter_mut().find(|c| c.contact_id == cid) {
                            let mut mask = label_mask_from_ids(&entry.label_ids);
                            if method == "AssignLabels" {
                                mask |= lid as u64;
                            } else {
                                mask &= !(lid as u64);
                            }
                            entry.label_ids = label_ids_from_mask(mask);
                        } else if method == "AssignLabels" {
                            contacts.push(eve_db::SocialContactRecord {
                                contact_id: cid,
                                contact_type: "character".into(),
                                standing: 0.0,
                                is_watched: false,
                                is_blocked: false,
                                label_ids: label_ids_from_mask(lid as u64),
                            });
                        }
                    }
                    contacts.sort_by_key(|c| c.contact_id);
                }
                Ok(())
            }) {
                return Some(Err(e));
            }
            Some(Ok(PyRep::keyval([("labelID", PyRep::Integer(lid))])))
        }

        ("allianceRegistry", "AddBulletin") | ("allianceRegistry", "UpdateBulletin") => {
            Some(handle_upsert_alliance_bulletin(ctx, session, method, args))
        }

        ("allianceRegistry", "GetBulletins") | ("allianceRegistry", "GetAllianceBulletins") => {
            Some(handle_get_alliance_bulletins(ctx, session, bound_obj_id))
        }

        ("allianceRegistry", "DeleteBulletin") => {
            Some(handle_delete_alliance_bulletin(ctx, session, args))
        }

        ("allianceRegistry", "UpdateAlliance") => {
            Some(handle_update_alliance(ctx, session, args, _kwargs))
        }

        // =====================================================================
        // Corp Deliveries (`feat:corporation.corp-deliveries`)
        // =====================================================================
        ("invbroker", "DeliverToCorpHangar") | ("invbroker", "DeliverToCorpMember") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let Some(docked_id) = session.station_id.or(session.structure_id) else {
                return Some(Err(AllianceRpcError::NotDocked.into_rpc()));
            };
            let item_ids: Vec<i64> = match args.first() {
                Some(PyRep::Integer(id)) if *id > 0 => vec![*id],
                Some(PyRep::List(xs) | PyRep::Tuple(xs)) => xs.iter().filter_map(|x| x.as_i64()).filter(|&id| id > 0).collect(),
                _ => Vec::new(),
            };
            if item_ids.is_empty() {
                return Some(Err(AllianceRpcError::EmptyDeliverList.into_rpc()));
            }
            let first_item_id = item_ids[0];
            let target_id_or_div = args.get(1).and_then(|a| a.as_i64()).unwrap_or(1);
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                for &iid in &item_ids {
                    let Some(item) = snap.items.get(&iid) else {
                        return Err(AllianceRpcError::ItemNotFound(format!("Item {iid} not found")).into_rpc());
                    };
                    if snap.items.get(&item.location_id).is_some_and(|p| crate::services::inventory_fitting::fitting_containers_ships::is_container_group(ctx.sde.types.get(&p.type_id).map(|t| t.group_id).unwrap_or(0), p.type_id)) {
                        return Err(AllianceRpcError::ItemInsideContainer(iid).into_rpc());
                    }
                    if snap.item_custom_names.get(&iid).is_some_and(|name| name.starts_with("courier_cargo:")) {
                        return Err(AllianceRpcError::CourierItemCannotTransfer.into_rpc());
                    }
                }
                let actor = eve_db::CorpActor::resolve_at(snap, &ctx.sde, char_id, Some(docked_id), now_unix);
                let corp_id = actor.corp_id;
                if !actor.corp_exists {
                    return Err(AllianceRpcError::CorporationNotFound(corp_id).into_rpc());
                }
                if !actor.is_member {
                    return Err(AllianceRpcError::NotInCorporation.into_rpc());
                }
                let corp = snap.corporations.get(&corp_id).ok_or_else(|| {
                    AllianceRpcError::CorporationNotFound(corp_id).into_rpc()
                })?;
                if method == "DeliverToCorpMember"
                    && target_id_or_div != char_id
                    && !corp.is_member_or_ceo(target_id_or_div)
                {
                    return Err(AllianceRpcError::TargetNotInCorporation(target_id_or_div, corp_id).into_rpc());
                }
                let has_trader = actor.has_any_role(
                    eve_db::corp_roles::ROLE_DIRECTOR
                        | eve_db::corp_roles::ROLE_ACCOUNTANT
                        | eve_db::corp_roles::ROLE_JUNIOR_ACCOUNTANT
                        | eve_db::corp_roles::ROLE_TRADER,
                );
                let active_ship_id = session.ship_id.or_else(|| snap.characters.get(&char_id).map(|c| c.active_ship_id));
                let office_folder_id = snap.corp_office_id_at(corp_id, docked_id);

                for &iid in &item_ids {
                    let Some(item) = snap.items.get(&iid) else {
                        return Err(AllianceRpcError::ItemNotFound(format!("Item {iid} not found")).into_rpc());
                    };
                    if snap.item_custom_names.get(&iid).is_some_and(|name| name.starts_with("courier_cargo:")) {
                        return Err(AllianceRpcError::CourierItemCannotTransfer.into_rpc());
                    }
                    if Some(iid) == session.ship_id || Some(iid) == active_ship_id || snap.is_character_boarded_or_saved_ship(char_id, session.ship_id, iid) {
                        return Err(AllianceRpcError::CannotDeliverActiveShip.into_rpc());
                    }
                    let flag_u16 = item.flag as u16;
                    if matches!(flag_u16, 11..=34 | 92..=94 | 125..=132 | 164..=171)
                        || item.flag == InventoryFlag::Locked
                        || snap.is_item_locked_in_contract_or_job(iid)
                    {
                        return Err(AllianceRpcError::ItemLockedOrFitted.into_rpc());
                    }
                    if item.owner_id != char_id && item.owner_id != corp_id {
                        return Err(AllianceRpcError::ItemNotOwned.into_rpc());
                    }
                    if item.location_id != docked_id && Some(item.location_id) != office_folder_id {
                        return Err(AllianceRpcError::ItemNotAtLocation(iid, docked_id).into_rpc());
                    }
                    if item.owner_id == corp_id {
                        if !has_trader {
                            return Err(AllianceRpcError::DeliveryRequiresTraderRole.into_rpc());
                        }
                        if let Some(div_idx) = eve_db::corp_division_from_flag(item.flag) {
                            let req_take_role = eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[div_idx];
                            if !actor.has_any_role(
                                eve_db::corp_roles::ROLE_DIRECTOR
                                    | eve_db::corp_roles::ROLE_ACCOUNTANT
                                    | req_take_role,
                            ) {
                                return Err(AllianceRpcError::DeliveryRequiresDivisionTakeRole.into_rpc());
                            }
                        }
                    }
                }

                let mut last_res = (corp_id, InventoryFlag::Deliveries as i64);
                let mut personal_deliveries: Vec<(u32, i32)> = Vec::new();
                for &iid in &item_ids {
                    if let Some(item) = snap.items.get_mut(&iid) {
                        if method == "DeliverToCorpHangar" {
                            if item.owner_id == char_id && item.quantity > 0 {
                                personal_deliveries.push((item.type_id, item.quantity));
                            }
                            item.owner_id = corp_id;
                            let out_flag = match target_id_or_div {
                                1..=7 => eve_db::corp_flag_from_division((target_id_or_div - 1) as usize)
                                    .map(|f| f as i64)
                                    .unwrap_or(InventoryFlag::Deliveries as i64),
                                _ if eve_db::is_corp_hangar_flag_id(target_id_or_div) => target_id_or_div,
                                _ => InventoryFlag::Deliveries as i64,
                            };
                            item.flag = InventoryFlag::from_u16(out_flag as u16);
                            item.version += 1;
                            last_res = (item.owner_id, out_flag);
                        } else {
                            item.owner_id = target_id_or_div;
                            item.flag = InventoryFlag::Deliveries;
                            item.version += 1;
                            last_res = (item.owner_id, item.flag as i64);
                        }
                    }
                }
                Ok((last_res, personal_deliveries))
            });
            match res {
                Ok(((new_owner, flag_id), personal_deliveries)) => {
                    for (tid, qty) in personal_deliveries {
                        social_corp_projects::record_server_project_activity(
                            ctx,
                            char_id,
                            &["DeliverItem"],
                            qty as u64,
                            Some(tid as i64),
                        );
                    }
                    Some(Ok(PyRep::keyval([
                        ("itemID", PyRep::Integer(first_item_id)),
                        ("ownerID", PyRep::Integer(new_owner)),
                        ("flagID", PyRep::Integer(flag_id)),
                        ("delivered", PyRep::Bool(true)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("allianceRegistry", "UpdateLogo") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let s1 = args.first().and_then(|a| a.as_i64()).unwrap_or(10);
            let s2 = args.get(1).and_then(|a| a.as_i64()).unwrap_or(20);
            let s3 = args.get(2).and_then(|a| a.as_i64()).unwrap_or(30);
            let c1 = args.get(3).and_then(|a| a.as_i64()).unwrap_or(5);
            let c2 = args.get(4).and_then(|a| a.as_i64()).unwrap_or(0);
            let c3 = args.get(5).and_then(|a| a.as_i64()).unwrap_or(0);
            let now_unix = ctx.now_unix();
            let (aid, old_logo, old_extra) = match ctx.db.try_with_mut_snapshot(|snap| {
                let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
                let st = snap.corp_governance.entry(aid).or_default();
                Ok((
                    aid,
                    std::mem::replace(&mut st.logo, (s1, s2, s3, c1)),
                    std::mem::replace(&mut st.logo_extra_colors, (c2, c3)),
                ))
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            ctx.emit_typed(
                NotificationTarget::Alliance(aid),
                OnAllianceLogoReady {
                    alliance_id: aid,
                    size: 128,
                },
            );
            let change = PyRep::Dict(vec![
                (PyRep::String(("shape1").into()), PyRep::Tuple(vec![PyRep::Integer(old_logo.0), PyRep::Integer(s1)])),
                (PyRep::String(("shape2").into()), PyRep::Tuple(vec![PyRep::Integer(old_logo.1), PyRep::Integer(s2)])),
                (PyRep::String(("shape3").into()), PyRep::Tuple(vec![PyRep::Integer(old_logo.2), PyRep::Integer(s3)])),
                (PyRep::String(("color1").into()), PyRep::Tuple(vec![PyRep::Integer(old_logo.3), PyRep::Integer(c1)])),
                (PyRep::String(("color2").into()), PyRep::Tuple(vec![PyRep::Integer(old_extra.0), PyRep::Integer(c2)])),
                (PyRep::String(("color3").into()), PyRep::Tuple(vec![PyRep::Integer(old_extra.1), PyRep::Integer(c3)])),
            ]);
            ctx.emit_typed(
                NotificationTarget::Alliance(aid),
                OnAllianceChanged {
                    alliance_id: aid,
                    change,
                },
            );
            Some(Ok(PyRep::keyval([
                ("allianceID", PyRep::Integer(aid)),
                ("shape1", PyRep::Integer(s1)),
                ("shape2", PyRep::Integer(s2)),
                ("shape3", PyRep::Integer(s3)),
                ("color1", PyRep::Integer(c1)),
                ("color2", PyRep::Integer(c2)),
                ("color3", PyRep::Integer(c3)),
                ("logoPath", PyRep::String(format!("res:/UI/Texture/AllianceLogos/{aid}_128.png"))),
            ])))
        }

        ("allianceRegistry", "DeclareWarAgainst") => {
            social_wars::handle_wars(ctx, session, "warRegistry", "DeclareWarAgainst", args, bound_obj_id)
        }
        ("allianceRegistry", "GetCapitalSystemInfo") => {
            Some(handle_get_capital_system_info(ctx, session, bound_obj_id))
        }
        ("allianceRegistry", "SetCapitalSystem") => {
            Some(handle_set_capital_system(ctx, session, args))
        }
        ("allianceRegistry", "CancelCapitalSystemTransition") => {
            Some(handle_cancel_capital_system_transition(ctx, session))
        }
        ("allianceRegistry", "GetPrimeTimeInfo") => {
            Some(handle_get_prime_time_info(ctx, session, bound_obj_id))
        }
        ("allianceRegistry", "SetPrimeHour") => {
            Some(handle_set_prime_hour(ctx, session, args))
        }
        ("allianceRegistry", "GetAllianceSovereigntyStructuresInfo") => {
            Some(handle_get_alliance_sov_structures_info(ctx, session, bound_obj_id))
        }
        ("allianceRegistry", "GetBillBalance") => {
            Some(handle_get_alliance_bill_balance(ctx, session, args, bound_obj_id))
        }
        ("allianceRegistry", "GetBills") | ("allianceRegistry", "GetBillsReceivable") => {
            Some(handle_get_alliance_bills(ctx, session, method == "GetBillsReceivable", bound_obj_id))
        }
        ("allianceRegistry", "PayBill") => {
            Some(handle_pay_alliance_bill(ctx, session, args, _kwargs))
        }
        ("allianceRegistry", "GMForceAcceptApplication") => {
            Some(handle_gm_force_accept_application(ctx, session, args, bound_obj_id))
        }
        ("allianceRegistry", "UpdateBulletinOrder") => {
            Some(handle_update_alliance_bulletin_order(ctx, session, args))
        }

        _ => social_wars::handle_wars(ctx, session, service, method, args, bound_obj_id),
    }
}

fn handle_update_alliance_application(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let applicant_corp_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let is_rejected = args.get(2).is_some_and(|a| {
        a.as_i64() == Some(3)
            || a.as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("rejected") || s.eq_ignore_ascii_case("declined"))
    }) || args.get(1).and_then(|a| a.as_str()).is_some_and(|s| {
        s.eq_ignore_ascii_case("rejected") || s.eq_ignore_ascii_case("declined")
    }) || kwargs.get("state").is_some_and(|a| {
        a.as_i64() == Some(3)
            || a.as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("rejected") || s.eq_ignore_ascii_case("declined"))
    });
    let now_unix = ctx.now_unix();
    let eff_unix = now_unix + 86_400;
    let (aid, timer_ev) = ctx.db.try_with_mut_snapshot(|snap| {
        let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
        let meta = snap.alliance_war_state.alliances.entry(aid).or_default();
        if let Some(app) = meta
            .applications
            .iter_mut()
            .find(|a| a.0 == applicant_corp_id && a.3 == "Pending")
        {
            if is_rejected {
                app.3 = "Rejected".into();
                app.4 = None;
            } else {
                app.3 = "Accepted".into();
                app.4 = Some(eff_unix);
            }
        } else {
            return Err(AllianceRpcError::ApplicationNotFound(applicant_corp_id).into_rpc());
        }
        let (_, timer_ev) = sync_alliance_timers_in_snap(snap, aid, now_unix);
        Ok((aid, timer_ev))
    })?;
    if let Some(ev) = timer_ev {
        emit_synced_alliance_membership(ctx, ev, now_unix);
    }
    let new_status = if is_rejected { "Rejected" } else { "Accepted" };
    let mut change_entries = vec![(
        PyRep::String("state".into()),
        PyRep::Tuple(vec![
            PyRep::String("Pending".into()),
            PyRep::String(new_status.into()),
        ]),
    )];
    if !is_rejected {
        change_entries.push((
            PyRep::String("joinEffectiveTime".into()),
            PyRep::Tuple(vec![PyRep::None, PyRep::Integer(eff_unix as i64)]),
        ));
    }
    let app_change = PyRep::Dict(change_entries);
    ctx.emit_typed(
        NotificationTarget::Alliance(aid),
        OnAllianceApplicationChanged {
            alliance_id: aid,
            corp_id: applicant_corp_id,
            change: app_change.clone(),
        },
    );
    ctx.emit_typed_with_id_type(
        NotificationTarget::Corporation(applicant_corp_id),
        "corpid",
        OnAllianceApplicationChanged {
            alliance_id: aid,
            corp_id: applicant_corp_id,
            change: app_change,
        },
    );
    Ok(PyRep::keyval([
        ("allianceID", PyRep::Integer(aid)),
        ("corporationID", PyRep::Integer(applicant_corp_id)),
        ("status", PyRep::String(new_status.into())),
        (
            "joinEffectiveTime",
            if is_rejected {
                PyRep::None
            } else {
                PyRep::Integer(eff_unix as i64)
            },
        ),
        (
            "delaySeconds",
            PyRep::Integer(if is_rejected { 0 } else { 86_400 }),
        ),
    ]))
}

fn handle_get_alliance_applications(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let target_aid = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
    let now_unix = ctx.now_unix();
    let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| -> Result<Vec<Vec<PyRep>>, BridgeRpcError> {
        let caller_corp = require_corp_director_in_snap(snap, &ctx.sde, char_id, now_unix)?;
        let caller_alliance = eve_db::corp_actor::resolve_corp_alliance_id(
            snap,
            &ctx.sde,
            caller_corp,
            snap.characters.get(&char_id),
        );
        let mut out = Vec::new();
        match target_aid {
            Some(aid) => {
                let Some(alliance_rec) = snap.alliances.get(&aid) else {
                    return Err(AllianceRpcError::AllianceNotFound(aid).into_rpc());
                };
                let is_exec = alliance_rec.executor_corp_id == caller_corp;
                let is_member = caller_alliance == Some(aid);
                let war_entry = snap.alliance_war_state.alliances.get(&aid);
                let has_own_corp_app = war_entry
                    .is_some_and(|m| m.applications.iter().any(|(cid, ..)| *cid == caller_corp));
                if !is_exec && !is_member && !has_own_corp_app {
                    return Err(AllianceRpcError::AccessDeniedToApplications(aid).into_rpc());
                }
                if let Some(m) = war_entry {
                    for (cid, msg, ts, status, eff) in &m.applications {
                        if !is_exec && caller_corp != *cid {
                            continue;
                        }
                        out.push(vec![
                            PyRep::Integer(aid),
                            PyRep::Integer(*cid),
                            PyRep::String(msg.clone()),
                            PyRep::Integer(*ts as i64),
                            PyRep::String(status.clone()),
                            eff.map(|e| PyRep::Integer(e as i64)).unwrap_or(PyRep::None),
                        ]);
                    }
                }
            }
            None => {
                let mut aids: Vec<i64> = snap.alliance_war_state.alliances.keys().copied().collect();
                aids.sort_unstable();
                for aid in aids {
                    if !snap.alliances.contains_key(&aid) {
                        continue;
                    }
                    let is_exec = snap
                        .alliances
                        .get(&aid)
                        .is_some_and(|a| a.executor_corp_id == caller_corp);
                    let Some(m) = snap.alliance_war_state.alliances.get(&aid) else {
                        continue;
                    };
                    for (cid, msg, ts, status, eff) in &m.applications {
                        if !is_exec && caller_corp != *cid {
                            continue;
                        }
                        out.push(vec![
                            PyRep::Integer(aid),
                            PyRep::Integer(*cid),
                            PyRep::String(msg.clone()),
                            PyRep::Integer(*ts as i64),
                            PyRep::String(status.clone()),
                            eff.map(|e| PyRep::Integer(e as i64)).unwrap_or(PyRep::None),
                        ]);
                    }
                }
            }
        }
        Ok(out)
    })?;
    Ok(PyRep::rowset(
        vec![
            "allianceID",
            "corporationID",
            "applicationText",
            "applicationDateTime",
            "status",
            "joinEffectiveTime",
        ],
        rows,
    ))
}

fn handle_delete_alliance_application(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let explicit_aid = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
    let now_unix = ctx.now_unix();
    ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        let corp_id = require_corp_director_in_snap(snap, &ctx.sde, char_id, now_unix)?;
        let aid = explicit_aid
            .or_else(|| {
                eve_db::corp_actor::resolve_corp_alliance_id(
                    snap,
                    &ctx.sde,
                    corp_id,
                    snap.characters.get(&char_id),
                )
            })
            .unwrap_or(0);
        if let Some(m) = snap.alliance_war_state.alliances.get_mut(&aid) {
            m.applications.retain(|a| a.0 != corp_id);
        }
        Ok(())
    })?;
    Ok(PyRep::keyval([("deleted", PyRep::Bool(true))]))
}

fn handle_get_alliance_employment_record(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let explicit_aid = args
        .first()
        .and_then(|a| a.as_i64())
        .filter(|&id| id > 0)
        .or_else(|| bound_obj_id.filter(|&id| id > 0));
    let now_unix = ctx.now_unix();
    let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
        let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, explicit_aid, now_unix)
            .unwrap_or(0);
        snap.alliance_war_state
            .alliances
            .get(&aid)
            .map(|m| {
                m.employment_history
                    .iter()
                    .map(|(cid, start, end)| {
                        vec![
                            PyRep::Integer(aid),
                            PyRep::Integer(*cid),
                            PyRep::Integer(*start as i64),
                            end.map(|e| PyRep::Integer(e as i64)).unwrap_or(PyRep::None),
                        ]
                    })
                    .collect()
            })
            .unwrap_or_default()
    });
    Ok(PyRep::rowset(
        vec!["allianceID", "corporationID", "startDate", "endDate"],
        rows,
    ))
}

fn handle_upsert_alliance_bulletin(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let off = usize::from(method == "UpdateBulletin");
    let target = if off == 1 {
        args.first().and_then(|a| a.as_i64())
    } else {
        None
    };
    let rpc = crate::router::RpcArgs::positional(args);
    let title = rpc
        .opt_str_max(off, "title", 128, 512)?
        .unwrap_or("")
        .to_string();
    let body = rpc
        .opt_str_max(off + 1, "body", 4_000, 16_000)?
        .unwrap_or("")
        .to_string();
    if title.is_empty() {
        return Err(AllianceRpcError::BulletinTitleRequired.into_rpc());
    }
    let now_unix = ctx.now_unix();
    let bid = ctx.db.try_with_mut_snapshot(|snap| {
        let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
        let meta = snap.alliance_war_state.alliances.entry(aid).or_default();
        match target {
            Some(id) => match meta.bulletins.iter_mut().find(|b| b.0 == id) {
                Some(b) => {
                    *b = (id, title.clone(), body.clone(), char_id, now_unix);
                    Ok(id)
                }
                None => Err(AllianceRpcError::BulletinNotFound(id).into_rpc()),
            },
            None => {
                let id = meta.bulletins.iter().map(|b| b.0).max().unwrap_or(0) + 1;
                meta.bulletins
                    .push((id, title.clone(), body.clone(), char_id, now_unix));
                Ok(id)
            }
        }
    })?;
    Ok(PyRep::keyval([
        ("bulletinID", PyRep::Integer(bid)),
        ("title", PyRep::String(title)),
        ("body", PyRep::String(body)),
    ]))
}

fn handle_get_alliance_bulletins(
    ctx: &ServerContext,
    session: &SessionState,
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
        let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix)
            .unwrap_or(0);
        snap.alliance_war_state
            .alliances
            .get(&aid)
            .map(|m| {
                m.bulletins
                    .iter()
                    .map(|(bid, title, body, author, ts)| {
                        vec![
                            PyRep::Integer(*bid),
                            PyRep::String(title.clone()),
                            PyRep::String(body.clone()),
                            PyRep::Integer(*author),
                            PyRep::Integer(*ts as i64),
                        ]
                    })
                    .collect()
            })
            .unwrap_or_default()
    });
    Ok(PyRep::rowset(
        vec![
            "bulletinID",
            "title",
            "body",
            "editCharacterID",
            "editDateTime",
        ],
        rows,
    ))
}

fn handle_delete_alliance_bulletin(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let bid = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let now_unix = ctx.now_unix();
    let removed = ctx.db.try_with_mut_snapshot(|snap| -> Result<bool, BridgeRpcError> {
        let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
        Ok(snap
            .alliance_war_state
            .alliances
            .get_mut(&aid)
            .map(|m| {
                let before = m.bulletins.len();
                m.bulletins.retain(|b| b.0 != bid);
                before != m.bulletins.len()
            })
            .unwrap_or(false))
    })?;
    Ok(PyRep::Bool(removed))
}

fn handle_update_alliance(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = crate::router::RpcArgs::positional(args);
    let description = rpc
        .opt_str_max(0, "description", 2_000, 8_000)?
        .unwrap_or("")
        .to_string();
    let url = rpc
        .opt_str_max(1, "url", 256, 1_024)?
        .unwrap_or("")
        .to_string();
    let dict_opt = args
        .get(3)
        .and_then(|a| a.as_bool())
        .or_else(|| kwargs.get("dictatorial").and_then(|a| a.as_bool()));
    let now_unix = ctx.now_unix();
    let (aid, old_desc, old_url, dictatorial) =
        ctx.db.try_with_mut_snapshot(|snap| -> Result<_, BridgeRpcError> {
            let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
            let meta = snap.alliance_war_state.alliances.entry(aid).or_default();
            if let Some(d) = dict_opt {
                meta.dictatorial = d;
            }
            Ok((
                aid,
                std::mem::replace(&mut meta.description, description.clone()),
                std::mem::replace(&mut meta.url, url.clone()),
                meta.dictatorial,
            ))
        })?;
    let change = PyRep::Dict(vec![
        (
            PyRep::String("description".into()),
            PyRep::Tuple(vec![
                PyRep::String(old_desc),
                PyRep::String(description.clone()),
            ]),
        ),
        (
            PyRep::String("url".into()),
            PyRep::Tuple(vec![PyRep::String(old_url), PyRep::String(url.clone())]),
        ),
    ]);
    ctx.emit_typed(
        NotificationTarget::Alliance(aid),
        OnAllianceChanged {
            alliance_id: aid,
            change,
        },
    );
    if let Some(allow_war) = args.get(2).and_then(|a| a.as_bool()) {
        crate::services::notify_emitters_character_services::emit_allow_war_updated_for_alliance(
            ctx, aid, allow_war,
        );
    }
    Ok(PyRep::keyval([
        ("allianceID", PyRep::Integer(aid)),
        ("description", PyRep::String(description)),
        ("url", PyRep::String(url)),
        ("dictatorial", PyRep::Bool(dictatorial)),
    ]))
}

fn handle_gm_force_accept_application(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role_with_code(
            "GMRoleRequired",
            eve_machonet::service_roles::ROLE_GM_MASK,
            session.role,
            "GMForceAcceptApplication",
            "GMForceAcceptApplication requires GM privileges",
        ));
    }
    let Some(applicant_corp_id) = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
        return Err(AllianceRpcError::InvalidArgument(
            "GMForceAcceptApplication requires corporationID",
        )
        .into_rpc());
    };
    let now_unix = ctx.now_unix();
    let aid = ctx.db.try_with_mut_snapshot(|snap| -> Result<i64, BridgeRpcError> {
        let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix)?;
        if !snap.alliances.contains_key(&aid) {
            return Err(AllianceRpcError::AllianceNotFound(aid).into_rpc());
        }
        if !snap.corporations.contains_key(&applicant_corp_id) {
            return Err(AllianceRpcError::CorpNotFound(applicant_corp_id).into_rpc());
        }
        let meta = snap.alliance_war_state.alliances.entry(aid).or_default();
        let Some(app) = meta
            .applications
            .iter_mut()
            .find(|a| a.0 == applicant_corp_id && a.3 == "Pending")
        else {
            return Err(AllianceRpcError::ApplicationNotFound(applicant_corp_id).into_rpc());
        };
        app.3 = "Accepted".into();
        app.4 = Some(now_unix);
        if !meta
            .employment_history
            .iter()
            .any(|e| e.0 == applicant_corp_id && e.2.is_none())
        {
            meta.employment_history.push((applicant_corp_id, now_unix, None));
        }
        snap.set_corporation_alliance(applicant_corp_id, Some(aid));
        Ok(aid)
    })?;
    let app_change = PyRep::Dict(vec![(
        PyRep::String("state".into()),
        PyRep::Tuple(vec![
            PyRep::String("Pending".into()),
            PyRep::String("Accepted".into()),
        ]),
    )]);
    ctx.emit_typed(
        NotificationTarget::Alliance(aid),
        OnAllianceApplicationChanged {
            alliance_id: aid,
            corp_id: applicant_corp_id,
            change: app_change.clone(),
        },
    );
    ctx.emit_typed_with_id_type(
        NotificationTarget::Corporation(applicant_corp_id),
        "corpid",
        OnAllianceApplicationChanged {
            alliance_id: aid,
            corp_id: applicant_corp_id,
            change: app_change,
        },
    );
    let member_change = PyRep::Dict(vec![(
        PyRep::String("corporationID".into()),
        PyRep::Tuple(vec![PyRep::None, PyRep::Integer(applicant_corp_id)]),
    )]);
    ctx.emit_typed(
        NotificationTarget::Alliance(aid),
        OnAllianceMemberChanged {
            alliance_id: aid,
            corp_id: applicant_corp_id,
            change: member_change,
        },
    );
    Ok(PyRep::Bool(true))
}

fn handle_update_alliance_bulletin_order(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let order_pairs: Vec<(i64, i64)> = match args.first() {
        Some(PyRep::List(l)) | Some(PyRep::Tuple(l)) => l
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| match item {
                PyRep::List(p) | PyRep::Tuple(p) => Some((
                    p.first()?.as_i64()?,
                    p.get(1).and_then(|x| x.as_i64()).unwrap_or(idx as i64),
                )),
                PyRep::Integer(bid) => Some((*bid, idx as i64)),
                _ => None,
            })
            .collect(),
        _ => args
            .iter()
            .enumerate()
            .filter_map(|(idx, x)| x.as_i64().map(|bid| (bid, idx as i64)))
            .collect(),
    };
    if order_pairs.is_empty() {
        return Err(AllianceRpcError::InvalidArgument(
            "UpdateBulletinOrder requires a non-empty order list",
        )
        .into_rpc());
    }
    let now_unix = ctx.now_unix();
    ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
        let meta = snap.alliance_war_state.alliances.entry(aid).or_default();
        meta.bulletins.sort_by_key(|b| {
            order_pairs
                .iter()
                .find(|&&(id, _)| id == b.0)
                .map(|&(_, ord)| ord)
                .unwrap_or(i64::MAX)
        });
        Ok(())
    })?;
    Ok(PyRep::Bool(true))
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a crate::router::BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(
        ctx,
        session,
        service,
        method,
        args,
        kwargs,
        bound_entry.map(|b| b.object_id),
    ))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("fleetSvc", "InitFleet", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpRegistry", "CreateAlliance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "CreateAlliance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpRegistry", "ApplyToJoinAlliance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "UpdateApplication", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpRegistry", "UpdateApplication", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpRegistry", "GetAllianceApplications", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAllianceApplications", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("corpRegistry", "DeleteAllianceApplication", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "allianceID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "shortName", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "executorCorpID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "creatorCorpID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "creatorCharID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "allowWar", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAlliance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAlliancePublicInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAllianceMembers", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAllianceMembersOlderThan", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetEmploymentRecord", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetRankedAlliances", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetDaysInAlliance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "DeclareExecutorSupport", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "KickMember", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "DeleteMember", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "AddAllianceContact", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "EditAllianceContact", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "EditContactsRelationshipID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "RemoveAllianceContacts", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAllianceContacts", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "CreateLabel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "EditLabel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetLabels", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "DeleteLabel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "AssignLabels", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "RemoveLabels", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "AddBulletin", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "UpdateBulletin", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetBulletins", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAllianceBulletins", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "DeleteBulletin", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "UpdateAlliance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "DeliverToCorpHangar", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "DeliverToCorpMember", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "UpdateLogo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "DeclareWarAgainst", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetCapitalSystemInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "SetCapitalSystem", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "CancelCapitalSystemTransition", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetPrimeTimeInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "SetPrimeHour", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetAllianceSovereigntyStructuresInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetBillBalance", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetBills", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GetBillsReceivable", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "PayBill", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "GMForceAcceptApplication", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("allianceRegistry", "UpdateBulletinOrder", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

#[cfg(test)]
use eve_db::PersistedAllianceWarState as AllianceWarState;

#[cfg(test)]
pub(super) fn with_alliance_war_state<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut AllianceWarState) -> R,
) -> R {
    ctx.db
        .with_mut_snapshot(|snap| f(&mut snap.alliance_war_state))
}

#[cfg(test)]
pub(super) fn read_alliance_war_state<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&AllianceWarState) -> R,
) -> R {
    ctx.db.with_snapshot(|snap| f(&snap.alliance_war_state))
}

#[cfg(test)]
pub(crate) fn sync_alliance_timers(ctx: &ServerContext, aid: i64) -> bool {
    let now_unix = ctx.now_unix();
    let (closed, ev_opt) = ctx.db.with_mut_snapshot(|snap| sync_alliance_timers_in_snap(snap, aid, now_unix));
    if let Some(ev) = ev_opt {
        emit_synced_alliance_membership(ctx, ev, now_unix);
    }
    closed
}

#[cfg(test)]
#[path = "social_corp_fleet_tests.rs"]
mod social_corp_fleet_tests;

#[cfg(test)]
#[path = "social_corp_fleet_edges_tests.rs"]
mod social_corp_fleet_edges_tests;
#[cfg(test)]
#[path = "social_corp_fleet_edges_b4_tests.rs"]
mod social_corp_fleet_edges_b4_tests;
