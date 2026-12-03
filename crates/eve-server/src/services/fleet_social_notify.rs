//! Fleet notifications (`SO-2`) in the argument layout the V24 client unpacks.
//!
//! Every emitter cites the client handler in `eve/client/script/parklife/fleetSvc.pyj` (`FleetSvc`)
//! whose signature defines the payload. Emission happens from the `fleetMgr` / `fleetObjectHandler`
//! / `fleetProxy` code paths right after the fleet state change commits to `WorldRepository`.

use crate::router::notify_registry::{
    OnChangeFleetBoss, OnChannelLeft, OnFleetJoin, OnFleetLeave, OnFleetMemberChanged,
    OnFleetMotdChanged, OnFleetOptionsChanged, OnFleetStateChange,
    OnOrganizationContactsUpdated, OnSessionChanged, OnSetCorpStanding,
};
use crate::router::{cache_notifications::NotificationTarget, ServerContext};
use eve_db::FleetMemberRecord;
use eve_machonet::SessionState;
use eve_proto::PyRep;

use super::fleet_social_fleets::{ensure_fleet_channel_member, role_to_i64};

/// Bounded grace window (seconds) a socket-disconnected member stays in their fleet (`SO-2`).
pub const FLEET_DISCONNECT_GRACE_SECS: u64 = 120;
/// Bounded lifetime (seconds) of a pending fleet invitation before automatic expiry (`SO-2`).
pub const FLEET_INVITE_EXPIRY_SECS: u64 = 120;

/// `evefleet/const.pyj`: `fleetJobCreator = 2` (fleet boss bit in `member.job`).
pub(super) const FLEET_JOB_CREATOR: u32 = 2;
/// `evefleet/const.pyj`: `rejectFleetInviteAlreadyInFleet = 2` (`OnFleetJoinReject` reason code).
pub(super) const REJECT_INVITE_ALREADY_IN_FLEET: i64 = 2;
/// `evefleet/const.pyj`: `BROADCAST_DOWN = 1`, `BROADCAST_UP = 2` (broadcast group scope).
pub(super) const BROADCAST_DOWN: i64 = 1;
pub(super) const BROADCAST_UP: i64 = 2;

/// `evefleet/members.pyj` `GetNewMemberOptOutsKeyval(acceptsFleetWarp)`: `KeyVal(acceptsFleetWarp,
/// acceptsConduitJumps=True, acceptsFleetRegroups=True)`. `FleetMemberRecord` stores one flag, so the
/// conduit/regroup opt-outs use that function's defaults.
pub(crate) fn member_opt_outs(m: &FleetMemberRecord) -> PyRep {
    PyRep::keyval([
        ("acceptsFleetWarp", PyRep::Bool(m.takes_fleet_warp)),
        ("acceptsConduitJumps", PyRep::Bool(m.accepts_conduit_jumps)),
        ("acceptsFleetRegroups", PyRep::Bool(m.accepts_regroup)),
        ("acceptsRegroup", PyRep::Bool(m.accepts_regroup)),
    ])
}

/// Fleet member record as `FleetSvc.members[charID]`: `OnFleetJoin` reads `member.charID`,
/// `fleetbroadcastexports.GetRankName` reads `member.job`/`member.role`, and
/// `OnFleetMemberChanged` writes `charID`, `wingID`, `squadID`, `role`, `job`, `memberOptOuts`.
pub(super) fn member_keyval(m: &FleetMemberRecord) -> PyRep {
    PyRep::keyval([
        ("charID", PyRep::Integer(m.character_id)),
        ("wingID", m.wing_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("squadID", m.squad_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("role", PyRep::Integer(role_to_i64(m.role))),
        ("job", PyRep::Integer(m.job as i64)),
        ("memberOptOuts", member_opt_outs(m)),
    ])
}

/// Fleet options as `FleetSvc.Clear` initialises them: `KeyVal(isFreeMove, isRegistered, autoJoinSquadID)`.
pub(crate) fn options_keyval(free_move: bool, registered: bool, auto_join: Option<i64>) -> PyRep {
    PyRep::keyval([
        ("isFreeMove", PyRep::Bool(free_move)),
        ("isRegistered", PyRep::Bool(registered)),
        ("autoJoinSquadID", auto_join.map(PyRep::Integer).unwrap_or(PyRep::None)),
    ])
}

/// `FleetSvc.OnFleetJoin(member)` to every fleet member (including the joiner, whose client runs
/// `InitFleet` when `member.charID == session.charid`).
pub(crate) fn emit_join(ctx: &ServerContext, fleet_id: i64, char_id: i64) {
    let join_info = ctx.db.with_snapshot(|snap| {
        snap.fleets.get(&fleet_id).and_then(|f| {
            f.member_details
                .get(&char_id)
                .cloned()
                .map(|m| (m, f.members.len() > 1))
        })
    });
    if let Some((m, is_multi_member)) = join_info {
        ctx.emit_typed(
            NotificationTarget::Fleet(fleet_id),
            OnFleetJoin {
                member: member_keyval(&m),
            },
        );
        if is_multi_member {
            crate::services::quasar_career_goals::record_career_sub_kind(
                ctx,
                char_id,
                "social",
                Some("join_fleet"),
                1,
            );
        }
    }
}

/// `FleetSvc.OnFleetLeave(charID)` to the leaver (client `Clear()`s when `charID == session.charid`)
/// and to the remaining members (already removed from `WorldRepository` when this runs).
pub(crate) fn emit_leave(ctx: &ServerContext, fleet_id: i64, char_id: i64) {
    ctx.emit_typed_with_id_type(
        NotificationTarget::Character(char_id),
        "charid",
        OnFleetLeave { char_id },
    );
    ctx.emit_typed(NotificationTarget::Fleet(fleet_id), OnFleetLeave { char_id });
}

/// `FleetSvc.OnFleetMemberChanged(charID, fleetID, oldWingID, oldSquadID, oldRole, oldJob,
/// oldMemberOptOuts, newWingID, newSquadID, newRole, newJob, newMemberOptOuts, isOnlyMember)`.
/// The client never reads `isOnlyMember`; DERIVED: sent as "this member is the fleet's only member".
pub(crate) fn emit_member_changed(
    ctx: &ServerContext,
    fleet_id: i64,
    old: &FleetMemberRecord,
    new: &FleetMemberRecord,
    is_only_member: bool,
) {
    ctx.emit_typed(
        NotificationTarget::Fleet(fleet_id),
        OnFleetMemberChanged {
            char_id: new.character_id,
            fleet_id,
            old_wing_id: old.wing_id,
            old_squad_id: old.squad_id,
            old_role: role_to_i64(old.role),
            old_job: old.job as i64,
            old_member_opt_outs: member_opt_outs(old),
            new_wing_id: new.wing_id,
            new_squad_id: new.squad_id,
            new_role: role_to_i64(new.role),
            new_job: new.job as i64,
            new_member_opt_outs: member_opt_outs(new),
            is_only_member,
        },
    );
}

/// `FleetSvc.OnFleetOptionsChanged(oldOptions, options)` to the whole fleet.
pub(crate) fn emit_options_changed(ctx: &ServerContext, fleet_id: i64, old: PyRep, new: PyRep) {
    ctx.emit_typed(
        NotificationTarget::Fleet(fleet_id),
        OnFleetOptionsChanged {
            old_options: old,
            options: new,
        },
    );
}

/// `FleetSvc.OnFleetMotdChanged(motd, reloadMotd)`; `reloadMotd` makes the client push the text into
/// the fleet chat window (`SetMotd`).
pub(crate) fn emit_motd(ctx: &ServerContext, target: NotificationTarget, motd: &str, reload: bool) {
    let notif = OnFleetMotdChanged {
        motd: motd.to_string(),
        reload_motd: reload,
    };
    if matches!(target, NotificationTarget::Fleet(_)) {
        ctx.emit_typed(target, notif);
    } else {
        ctx.emit_typed_with_id_type(target, "charid", notif);
    }
}

/// Recipients of a broadcast sent with group `scope` by `sender` (`evefleet/const.pyj`
/// `BROADCAST_DOWN`/`BROADCAST_UP`/`BROADCAST_ALL`): DOWN reaches the sender's subordinates, UP the
/// sender's superiors, anything else the whole fleet. The sender always sees their own broadcast.
pub(super) fn broadcast_group_allows(scope: i64, sender: &FleetMemberRecord, member: &FleetMemberRecord) -> bool {
    if member.character_id == sender.character_id {
        return true;
    }
    let (sr, mr) = (role_to_i64(sender.role), role_to_i64(member.role));
    let in_subtree = |boss: &FleetMemberRecord, sub: &FleetMemberRecord| match role_to_i64(boss.role) {
        1 => true,
        2 => sub.wing_id == boss.wing_id,
        3 => sub.squad_id == boss.squad_id,
        _ => false,
    };
    match scope {
        BROADCAST_DOWN => mr > sr && in_subtree(sender, member),
        BROADCAST_UP => mr < sr && in_subtree(member, sender),
        _ => true,
    }
}

/// Returns `true` if `char_id` is currently online with an active character session.
pub fn is_character_online_for_fleet(ctx: &ServerContext, char_id: i64) -> bool {
    crate::services::character_contacts::is_character_online(ctx, char_id)
}

/// Returns the active `fleet_id` that `char_id` belongs to (after ticking lifecycle timers), if any.
pub fn character_active_fleet_id(ctx: &ServerContext, char_id: i64) -> Option<i64> {
    tick_fleet_lifecycle(ctx);
    ctx.db.with_snapshot(|snap| {
        snap.fleets
            .values()
            .filter(|f| f.members.contains(&char_id) || f.member_details.contains_key(&char_id))
            .map(|f| f.fleet_id)
            .max()
    })
}

/// Removes `char_id` from `fleet_id` (`members`, `member_details`, wing/squad commander slots,
/// and `fleetid:{fleet_id}` chat channel), promotes a successor boss if needed, or deletes the
/// fleet and its channel when empty. Emits `OnFleetLeave` and (on boss handover) `OnFleetMemberChanged`
/// and invalidates bound `fleetObjectHandler` objects via `"fleet_change"`.
pub fn remove_character_from_fleet(
    ctx: &ServerContext,
    fleet_id: i64,
    char_id: i64,
) -> (bool, Option<i64>) {
    let outcome = crate::domain::fleets::remove_character_from_fleet_domain(ctx, fleet_id, char_id);
    emit_fleet_member_removed(ctx, &outcome);
    (
        outcome.disbanded,
        outcome.handover.map(|(_, n, _)| n.character_id),
    )
}

/// Persists fleet join/watchlist DB state and emits notifications after
/// [`crate::domain::fleets::remove_character_from_fleet_domain`].
pub(crate) fn emit_fleet_member_removed(
    ctx: &ServerContext,
    outcome: &crate::domain::fleets::RemoveFleetMemberOutcome,
) {
    sync_fleet_join_requests_to_db(ctx);
    sync_fleet_watchlist_to_db(ctx);

    if outcome.was_member {
        if let Ok(mut subs) = ctx.quasar_gateway.subscribers.write() {
            for sub in subs.values_mut() {
                if sub.character_id == Some(outcome.removed_char_id as u32)
                    && (sub.fleet_id == Some(outcome.fleet_id) || outcome.disbanded)
                {
                    sub.fleet_id = None;
                }
            }
        }
        let (c_sys, c_dock) = ctx.db.with_snapshot(|snap| {
            snap.characters
                .get(&outcome.removed_char_id)
                .map(|ch| (ch.solar_system_id, ch.station_id.or(ch.structure_id)))
                .unwrap_or((30_000_142, None))
        });
        ctx.invalidate_bound_objects_for_session_transition(
            outcome.removed_char_id,
            c_sys,
            c_dock,
            "fleet_change",
        );
        emit_leave(ctx, outcome.fleet_id, outcome.removed_char_id);
        if let Some((old, new, only)) = &outcome.handover {
            emit_member_changed(ctx, outcome.fleet_id, old, new, *only);
            ctx.emit_typed(
                NotificationTarget::Fleet(outcome.fleet_id),
                OnChangeFleetBoss {
                    char_id: outcome.removed_char_id,
                    respond_to_node_id: new.character_id,
                },
            );
        }
    }
}

pub(crate) fn emit_fleet_session_cleared(
    ctx: &ServerContext,
    fleet_id: i64,
    target_id: i64,
    old_role: i64,
) {
    let sess_change = PyRep::Dict(vec![
        (
            PyRep::String("fleetid".into()),
            PyRep::Tuple(vec![PyRep::Integer(fleet_id), PyRep::None]),
        ),
        (
            PyRep::String("fleetrole".into()),
            PyRep::Tuple(vec![PyRep::Integer(old_role), PyRep::None]),
        ),
    ]);
    let sess_rep = PyRep::keyval([
        ("charid", PyRep::Integer(target_id)),
        ("fleetid", PyRep::None),
        ("fleetrole", PyRep::None),
    ]);
    ctx.emit_typed(
        NotificationTarget::Character(target_id),
        OnSessionChanged {
            is_remote: false,
            session: sess_rep,
            change: sess_change,
        },
    );
}

/// Removes `char_id` from all fleets and pending fleet invites.
pub fn remove_character_from_all_fleets(
    ctx: &ServerContext,
    char_id: i64,
) -> Vec<(i64, bool, Option<i64>)> {
    {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        ex.disconnected_members.remove(&char_id);
        ex.invite_details.retain(|&(_, cid), _| cid != char_id);
        ex.invite_timestamps.retain(|&(_, cid), _| cid != char_id);
    }
    let fleet_ids: Vec<i64> = ctx.db.with_mut_snapshot(|snap| {
        for f in snap.fleets.values_mut() {
            f.invites.remove(&char_id);
        }
        snap.fleets
            .values()
            .filter(|f| f.members.contains(&char_id) || f.member_details.contains_key(&char_id))
            .map(|f| f.fleet_id)
            .collect()
    });
    let mut out = Vec::new();
    for fid in fleet_ids {
        let (disbanded, new_boss) = remove_character_from_fleet(ctx, fid, char_id);
        out.push((fid, disbanded, new_boss));
    }
    out
}

/// Removes `char_id` from joined chat channels (`solarsystemid2:*` Local and other channels;
/// includes `fleetid:*` iff `include_fleet` is true) and emits `OnChannelLeft` and `OnLSC`
/// `"LeaveChannel"` to all remaining members of each channel.
pub fn remove_character_from_chat_channels(
    ctx: &ServerContext,
    char_id: i64,
    include_fleet: bool,
) {
    let left_channels: Vec<(String, Vec<i64>)> = ctx.db.with_mut_snapshot(|snap| {
        let mut removed = Vec::new();
        for (chan_id, chan) in snap.chat_channels.iter_mut() {
            if !include_fleet && chan_id.starts_with("fleetid:") {
                continue;
            }
            if chan.members.remove(&char_id) {
                let remaining: Vec<i64> = chan.members.iter().copied().collect();
                removed.push((chan_id.clone(), remaining));
            }
        }
        removed
    });

    if !left_channels.is_empty() {
        let candidates_by_chan: std::collections::HashMap<String, Vec<i64>> = left_channels
            .iter()
            .filter(|(chan_id, _)| chan_id.starts_with("solarsystemid2:"))
            .map(|(chan_id, _)| {
                (
                    chan_id.clone(),
                    crate::services::fleet_social::fleet_social_chat::get_delayed_local_speakers(
                        ctx, chan_id,
                    ),
                )
            })
            .collect();
        let dropped_by_chan: Vec<(String, Vec<i64>)> = ctx.db.with_mut_snapshot(|snap| {
            let mut dropped = Vec::new();
            for (chan_id, remaining) in &left_channels {
                if chan_id.starts_with("solarsystemid2:") {
                    let rem_set: std::collections::HashSet<i64> = remaining.iter().copied().collect();
                    let candidates = candidates_by_chan
                        .get(chan_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let spk_dropped = crate::services::fleet_social::fleet_social_chat::collect_wh_local_witness_speakers_to_drop_in_snap(
                        snap, chan_id, char_id, &rem_set, candidates,
                    );
                    if !spk_dropped.is_empty() {
                        dropped.push((chan_id.clone(), spk_dropped));
                    }
                }
            }
            dropped
        });
        for (chan_id, spk_dropped) in dropped_by_chan {
            crate::services::fleet_social::fleet_social_chat::remove_delayed_local_speakers(
                ctx, &chan_id, &spk_dropped,
            );
        }
    }

    for (chan_id, remaining_members) in left_channels {
        if chan_id.starts_with("solarsystemid2:") {
            let is_del = ctx.db.with_snapshot(|snap| {
                snap.chat_channels.get(&chan_id).is_some_and(|c| c.is_delayed_local)
            });
            if is_del {
                continue;
            }
        }
        for mid in remaining_members {
            ctx.emit_typed(
                NotificationTarget::Character(mid),
                OnChannelLeft {
                    channel: PyRep::String(chan_id.clone()),
                },
            );
        }
    }
}

/// Full character logout cleanup (`authentication.Logout` / `userSvc.UserLogOffCharacter`):
/// immediately removes `char_id` from all fleets and chat channels (including Local and Fleet).
pub fn on_character_logout(ctx: &ServerContext, char_id: i64) {
    crate::services::wallet_services_ext::cancel_open_trades_for_character(ctx, char_id);
    crate::services::structure_control_ops::release_all_structure_control_for_character(
        ctx, None, char_id,
    );
    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let st = snap.character_login_stats.entry(char_id).or_default();
        st.last_logout_unix = now_unix;
    });
    if let Some(sys_id) = ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.solar_system_id as u32)) {
        let _ = crate::services::quasar_social_chat::on_character_leave_local_chat(
            &ctx.quasar_gateway, &ctx.db, char_id as u32, sys_id, now_unix,
        );
    }
    if let Ok(mut subs) = ctx.quasar_gateway.subscribers.write() {
        for sub in subs.values_mut() {
            if sub.character_id == Some(char_id as u32) {
                sub.character_id = None;
                sub.solar_system_id = None;
            }
        }
    }
    remove_character_from_all_fleets(ctx, char_id);
    remove_character_from_chat_channels(ctx, char_id, true);
}

/// Socket disconnect cleanup for a character: removes `char_id` from Local (`solarsystemid2:*`)
/// and non-fleet chat channels immediately, and starts the 120-second fleet disconnect grace window.
pub fn handle_character_disconnect(ctx: &ServerContext, char_id: i64) {
    crate::services::wallet_services_ext::cancel_open_trades_for_character(ctx, char_id);
    crate::services::structure_control_ops::release_all_structure_control_for_character(
        ctx, None, char_id,
    );
    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let st = snap.character_login_stats.entry(char_id).or_default();
        st.last_logout_unix = now_unix;
    });
    remove_character_from_chat_channels(ctx, char_id, false);
    let in_fleet = ctx.db.with_snapshot(|snap| {
        snap.fleets
            .values()
            .any(|f| f.members.contains(&char_id) || f.member_details.contains_key(&char_id))
    });
    if in_fleet {
        ctx.fleet_extras
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disconnected_members
            .insert(char_id, ctx.now_unix());
        reassign_fleet_boss_on_disconnect(ctx, char_id);
    }
}

/// Reassigns fleet boss if `char_id` was the boss of a fleet, transferring to the next
/// highest-ranking connected fleet member per V24 rules (`feat:fleet.boss-handover`).
pub fn reassign_fleet_boss_on_disconnect(ctx: &ServerContext, char_id: i64) {
    let disconnected: std::collections::HashSet<i64> = ctx
        .fleet_extras
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .disconnected_members
        .keys()
        .copied()
        .collect();
    let handovers: Vec<(i64, i64, FleetMemberRecord, FleetMemberRecord)> = ctx.db.with_mut_snapshot(|snap| {
        let mut res = Vec::new();
        for fleet in snap.fleets.values_mut() {
            if fleet.boss_id == char_id {
                let next_boss = fleet
                    .member_details
                    .values()
                    .filter(|m| m.character_id != char_id && !disconnected.contains(&m.character_id))
                    .min_by_key(|m| {
                        (
                            role_to_i64(m.role),
                            m.wing_id.unwrap_or(i64::MAX),
                            m.squad_id.unwrap_or(i64::MAX),
                            m.join_time_unix,
                            m.character_id,
                        )
                    })
                    .map(|m| m.character_id)
                    .or_else(|| {
                        fleet
                            .members
                            .iter()
                            .copied()
                            .find(|&m| m != char_id && !disconnected.contains(&m))
                    });
                if let Some(nb) = next_boss {
                    fleet.boss_id = nb;
                    let mut old_m = fleet.member_details.get(&char_id).cloned();
                    if let Some(m) = old_m.as_mut() {
                        m.job &= !FLEET_JOB_CREATOR;
                        fleet.member_details.insert(char_id, m.clone());
                    }
                    if let Some(new_m) = fleet.member_details.get_mut(&nb) {
                        let old_rec = new_m.clone();
                        new_m.job |= FLEET_JOB_CREATOR;
                        res.push((fleet.fleet_id, nb, old_rec, new_m.clone()));
                    }
                }
            }
        }
        res
    });
    for (fid, new_boss_id, old_rec, new_rec) in handovers {
        if let Some(ad) = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner()).adverts.get_mut(&fid) {
            if ad.leader_id == char_id {
                ad.leader_id = new_boss_id;
            }
        }
        emit_member_changed(ctx, fid, &old_rec, &new_rec, false);
        ctx.emit_typed(
            NotificationTarget::Fleet(fid),
            OnChangeFleetBoss {
                char_id,
                respond_to_node_id: new_boss_id,
            },
        );
    }
}

/// Handles an abrupt socket disconnect on `session`, releasing the online lock, notifying
/// contact watchers, removing the character from Local chat, and entering fleet disconnect grace.
pub fn handle_fleet_member_disconnect(ctx: &ServerContext, session: &mut SessionState) {
    if let Some(uid) = session.user_id {
        ctx.db.release_online_lock(uid, session.session_id);
    }
    if let Some(cid) = session.character_id {
        crate::services::character_skills::notify_watchlist_presence(ctx, cid, false);
        handle_character_disconnect(ctx, cid);
    }
    session.character_id = None;
    session.fleet_id = None;
}

/// Expires pending fleet invitations (`>= 120s`) and disconnected fleet members (`>= 120s`).
pub fn tick_fleet_lifecycle(ctx: &ServerContext) {
    let now = ctx.now_unix();
    let (expired_invites, expired_members) = {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        let exp_inv: Vec<(i64, i64)> = ex
            .invite_timestamps
            .iter()
            .filter(|(_, &ts)| now.saturating_sub(ts) >= FLEET_INVITE_EXPIRY_SECS)
            .map(|(&k, _)| k)
            .collect();
        for k in &exp_inv {
            ex.invite_timestamps.remove(k);
            ex.invite_details.remove(k);
        }
        let exp_mem: Vec<i64> = ex
            .disconnected_members
            .iter()
            .filter(|(_, &ts)| now.saturating_sub(ts) >= FLEET_DISCONNECT_GRACE_SECS)
            .map(|(&cid, _)| cid)
            .collect();
        for cid in &exp_mem {
            ex.disconnected_members.remove(cid);
        }
        (exp_inv, exp_mem)
    };

    if !expired_invites.is_empty() {
        ctx.db.with_mut_snapshot(|snap| {
            for (fid, cid) in expired_invites {
                if let Some(fleet) = snap.fleets.get_mut(&fid) {
                    fleet.invites.remove(&cid);
                }
            }
        });
    }

    for cid in expired_members {
        remove_character_from_all_fleets(ctx, cid);
    }
}

/// Reconciles fleet state on `SelectCharacterID`:
/// - Runs `tick_fleet_lifecycle`.
/// - If `char_id` was within disconnect grace (`disconnected_members`) or already online in a fleet,
///   restores `session.fleet_id` and fleet chat channel membership.
/// - Otherwise removes any stale offline fleet membership so `GetFleetID`, `session.fleet_id`,
///   and `snap.fleets` always agree.
pub fn on_character_select(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    was_already_online: bool,
) {
    let now_unix = ctx.now_unix();
    let persisted_acct_key = ctx.db.with_mut_snapshot(|snap| {
        let st = snap.character_login_stats.entry(char_id).or_default();
        if st.last_login_unix == 0 || now_unix >= st.last_login_unix {
            st.last_login_unix = now_unix;
            st.logins_count = st.logins_count.saturating_add(1);
        }
        let cid = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        snap.corp_governance.get(&cid).and_then(|g| g.member_account_keys.get(&char_id)).copied()
    });
    if let Some(k) = persisted_acct_key {
        session.corp_account_key = k as i32;
    }
    tick_fleet_lifecycle(ctx);
    let within_grace = ctx
        .fleet_extras
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .disconnected_members
        .remove(&char_id)
        .is_some();
    let existing_fid = ctx.db.with_snapshot(|snap| {
        snap.fleets
            .values()
            .find(|f| f.members.contains(&char_id) || f.member_details.contains_key(&char_id))
            .map(|f| f.fleet_id)
    });
    if let Some(fid) = existing_fid {
        if within_grace || was_already_online {
            session.fleet_id = Some(fid);
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(f) = snap.fleets.get(&fid) {
                    let boss_id = f.boss_id;
                    ensure_fleet_channel_member(&mut snap.chat_channels, fid, boss_id, char_id);
                }
            });
        } else {
            remove_character_from_all_fleets(ctx, char_id);
            session.fleet_id = None;
        }
    } else {
        session.fleet_id = None;
    }
}

/// Synchronizes `session.fleet_id` before each RPC dispatch (`dispatch.rs`): ticks lifecycle timers
/// and clears `session.fleet_id` if the character was kicked or the fleet no longer contains them.
pub fn sync_session_fleet(ctx: &ServerContext, session: &mut SessionState, char_id: i64) {
    tick_fleet_lifecycle(ctx);
    if let Some(fid) = session.fleet_id {
        let kicked_from_existing = ctx.db.with_snapshot(|snap| {
            snap.fleets
                .get(&fid)
                .is_none_or(|f| !f.member_details.contains_key(&char_id) && !f.members.contains(&char_id))
        });
        if kicked_from_existing {
            session.fleet_id = None;
            let _ = ctx.quasar_gateway.on_session_changed(session, ctx.now_unix());
        }
    }
}

/// Prunes all offline fleet members, pending invites, empty fleets, and offline Local chat members
/// on server startup/restart (`hydrate_social_state_from_db`) and daily downtime.
pub fn prune_offline_fleets_and_channels(ctx: &ServerContext) {
    {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        ex.disconnected_members.clear();
        ex.invite_timestamps.clear();
        ex.invite_details.clear();
    }
    let char_users: Vec<(i64, u64, Option<i64>)> = ctx.db.with_snapshot(|snap| {
        snap.characters
            .values()
            .map(|c| (c.character_id, c.user_id, c.fleet_id))
            .collect()
    });
    let online_chars: std::collections::HashSet<i64> = char_users
        .iter()
        .copied()
        .filter(|&(cid, uid, _)| ctx.is_character_online(cid, uid))
        .map(|(cid, _, _)| cid)
        .collect();
    let disbanded_fids: Vec<i64> = ctx.db.with_mut_snapshot(|snap| {
        let mut to_remove = Vec::new();
        for (&fid, fleet) in snap.fleets.iter_mut() {
            fleet.invites.clear();
            fleet.members.retain(|cid| online_chars.contains(cid));
            fleet.member_details.retain(|cid, _| online_chars.contains(cid));
            for w in fleet.wing_details.values_mut() {
                if w.commander_id.is_some_and(|cid| !online_chars.contains(&cid)) {
                    w.commander_id = None;
                }
            }
            for s in fleet.squad_details.values_mut() {
                if s.commander_id.is_some_and(|cid| !online_chars.contains(&cid)) {
                    s.commander_id = None;
                }
            }
            if fleet.members.is_empty() && fleet.member_details.is_empty() {
                to_remove.push(fid);
            } else if !online_chars.contains(&fleet.boss_id) {
                if let Some(next_boss) = fleet
                    .member_details
                    .values()
                    .min_by_key(|m| (role_to_i64(m.role), m.character_id))
                    .map(|m| m.character_id)
                    .or_else(|| fleet.members.first().copied())
                {
                    fleet.boss_id = next_boss;
                    if let Some(m) = fleet.member_details.get_mut(&next_boss) {
                        m.job |= FLEET_JOB_CREATOR;
                    }
                }
            }
        }
        for &fid in &to_remove {
            snap.fleets.remove(&fid);
            snap.chat_channels.remove(&format!("fleetid:{fid}"));
        }
        // Clear `ch.fleet_id` for characters whose fleet was pruned or who were removed as offline
        // so stale DB character hints never linger after server restart or downtime (`AUTHZ-52`).
        // Reuse `char_users` + point `get_mut` to avoid adding a second full-table walk on
        // `snap.characters` (`full_table_walk_ratchet.character_table_walks`).
        for &(cid, _, old_fid) in &char_users {
            if let Some(fid) = old_fid {
                let still_in_live_fleet = snap.fleets.get(&fid).is_some_and(|f| {
                    f.members.contains(&cid) || f.member_details.contains_key(&cid)
                });
                if !still_in_live_fleet {
                    if let Some(ch) = snap.characters.get_mut(&cid) {
                        if ch.fleet_id == Some(fid) {
                            ch.fleet_id = None;
                        }
                    }
                }
            }
        }
        for chan in snap.chat_channels.values_mut() {
            if chan.channel_id.starts_with("solarsystemid2:") {
                chan.members.retain(|cid| online_chars.contains(cid));
            } else if chan.channel_id.starts_with("fleetid:") {
                chan.members.retain(|cid| online_chars.contains(cid));
            }
        }
        to_remove
    });
    if !disbanded_fids.is_empty() {
        {
            let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
            for fid in disbanded_fids {
                ex.adverts.remove(&fid);
                ex.fleet_names.remove(&fid);
                ex.max_sizes.remove(&fid);
                ex.auto_join_squads.remove(&fid);
                ex.join_requests.remove(&fid);
                ex.voice_enabled.remove(&fid);
                ex.loot_logging.remove(&fid);
            }
        }
        sync_fleet_join_requests_to_db(ctx);
        sync_fleet_options_to_db(ctx);
    }
}

pub fn sync_fleet_join_requests_to_db(ctx: &ServerContext) {
    let map = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner()).join_requests.clone();
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleet_and_social_ops.fleet_join_requests = map;
    });
}

pub fn sync_fleet_watchlist_to_db(ctx: &ServerContext) {
    let map = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner()).watchlist.clone();
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleet_and_social_ops.fleet_watchlist = map;
    });
}

pub fn sync_fleet_options_to_db(ctx: &ServerContext) {
    let (voice, loot) = {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        (ex.voice_enabled.clone(), ex.loot_logging.clone())
    };
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleet_and_social_ops.fleet_voice_enabled = voice;
        snap.fleet_and_social_ops.fleet_loot_logging = loot;
    });
}

pub fn get_fleet_options(ctx: &ServerContext, fleet_id: i64) -> (bool, bool) {
    {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(&v), Some(&l)) = (ex.voice_enabled.get(&fleet_id), ex.loot_logging.get(&fleet_id)) {
            return (v, l);
        }
    }
    let persisted = ctx.db.with_snapshot(|snap| {
        if snap.fleet_and_social_ops.fleet_voice_enabled.is_empty()
            && snap.fleet_and_social_ops.fleet_loot_logging.is_empty()
        {
            None
        } else {
            Some((
                snap.fleet_and_social_ops.fleet_voice_enabled.clone(),
                snap.fleet_and_social_ops.fleet_loot_logging.clone(),
            ))
        }
    });
    if let Some((v_map, l_map)) = persisted {
        let v_out = v_map.get(&fleet_id).copied().unwrap_or(false);
        let l_out = l_map.get(&fleet_id).copied().unwrap_or(false);
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        for (fid, v) in v_map {
            ex.voice_enabled.entry(fid).or_insert(v);
        }
        for (fid, l) in l_map {
            ex.loot_logging.entry(fid).or_insert(l);
        }
        return (v_out, l_out);
    }
    let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
    (
        ex.voice_enabled.get(&fleet_id).copied().unwrap_or(false),
        ex.loot_logging.get(&fleet_id).copied().unwrap_or(false),
    )
}

pub fn ensure_fleet_watchlist_loaded(ctx: &ServerContext) {
    {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        if ex.watchlist_loaded {
            return;
        }
        ex.watchlist_loaded = true;
    }
    let persisted = ctx.db.with_snapshot(|snap| {
        (!snap.fleet_and_social_ops.fleet_watchlist.is_empty())
            .then(|| snap.fleet_and_social_ops.fleet_watchlist.clone())
    });
    if let Some(map) = persisted {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        for (wid, set) in map {
            ex.watchlist.entry(wid).or_insert(set);
        }
    }
}

pub use super::fleet_social_finder_tactical::handle_fleet_watchlist_ops;


pub fn get_fleet_join_requests(ctx: &ServerContext, fleet_id: i64) -> std::collections::HashSet<i64> {
    {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(set) = ex.join_requests.get(&fleet_id) {
            return set.clone();
        }
    }
    let persisted = ctx.db.with_snapshot(|snap| {
        (!snap.fleet_and_social_ops.fleet_join_requests.is_empty())
            .then(|| snap.fleet_and_social_ops.fleet_join_requests.clone())
    });
    if let Some(map) = persisted {
        let out = map.get(&fleet_id).cloned().unwrap_or_default();
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        for (fid, set) in map {
            ex.join_requests.entry(fid).or_insert(set);
        }
        return out;
    }
    std::collections::HashSet::new()
}

pub fn build_fleet_state_keyval(
    ctx: &ServerContext,
    fleet_id: Option<i64>,
    target_char_id: i64,
    shield_ratio: f64,
    armor_ratio: f64,
    hull_ratio: f64,
) -> PyRep {
    let (tags_dict, auto_join) = {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        let tags = fleet_id
            .and_then(|fid| ex.target_tags.get(&fid))
            .map(|m| {
                m.iter()
                    .map(|(&tid, tag)| (PyRep::Integer(tid), PyRep::String(tag.clone())))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let aj = fleet_id
            .and_then(|fid| ex.auto_join_squads.get(&fid))
            .copied()
            .flatten();
        (tags, aj)
    };
    let (free_move, registered) = fleet_id
        .and_then(|fid| {
            ctx.db
                .with_snapshot(|snap| snap.fleets.get(&fid).map(|f| (f.free_move, f.is_registered)))
        })
        .unwrap_or((false, false));
    PyRep::keyval([
        ("targetTags", PyRep::Dict(tags_dict)),
        ("options", options_keyval(free_move, registered, auto_join)),
        ("characterID", PyRep::Integer(target_char_id)),
        ("shieldRatio", PyRep::Real(shield_ratio)),
        ("armorRatio", PyRep::Real(armor_ratio)),
        ("hullRatio", PyRep::Real(hull_ratio)),
        (
            "damageState",
            PyRep::Dict(vec![(
                PyRep::Integer(target_char_id),
                PyRep::Tuple(vec![
                    PyRep::Real(shield_ratio),
                    PyRep::Real(armor_ratio),
                    PyRep::Real(hull_ratio),
                ]),
            )]),
        ),
    ])
}

/// Streams damage updates (`OnFleetStateChange`) to characters watching `target_char_id`.
pub fn stream_fleet_watchlist_damage(
    ctx: &ServerContext,
    target_char_id: i64,
    shield_ratio: f64,
    armor_ratio: f64,
    hull_ratio: f64,
) {
    ensure_fleet_watchlist_loaded(ctx);
    let watchers: Vec<i64> = {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        ex.watchlist
            .iter()
            .filter_map(|(&watcher_id, targets)| {
                if targets.contains(&target_char_id) {
                    Some(watcher_id)
                } else {
                    None
                }
            })
            .collect()
    };
    if watchers.is_empty() {
        return;
    }
    let (fleet_id, target_space_sys, valid_watchers) = ctx.db.with_snapshot(|snap| {
        let ch_opt = snap.characters.get(&target_char_id);
        let space_sys = ch_opt.and_then(|_| ctx.space_char_sys_in_snapshot(snap, target_char_id));
        let fid_opt = snap
            .fleets
            .values()
            .find(|f| f.members.contains(&target_char_id) || f.member_details.contains_key(&target_char_id))
            .map(|f| f.fleet_id);
        let valid: Vec<i64> = if space_sys.is_some() {
            if let Some(fid) = fid_opt {
                if let Some(f) = snap.fleets.get(&fid) {
                    watchers
                        .into_iter()
                        .filter(|wid| f.members.contains(wid) || f.member_details.contains_key(wid))
                        .collect()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        (fid_opt, space_sys, valid)
    });
    let Some(target_sys) = target_space_sys else {
        return;
    };
    if valid_watchers.is_empty() {
        return;
    }
    let Some(fleet_scene) =
        crate::router::notify_registry::BallparkScene::try_solar_system(target_sys)
    else {
        return;
    };
    let fleet_state = build_fleet_state_keyval(
        ctx,
        fleet_id,
        target_char_id,
        shield_ratio,
        armor_ratio,
        hull_ratio,
    );
    for watcher_id in valid_watchers {
        ctx.emit_typed_in_ballpark(
            NotificationTarget::Character(watcher_id),
            fleet_scene,
            OnFleetStateChange {
                fleet_state: fleet_state.clone(),
            },
        );
    }
}

pub fn build_wings_dict(fleet: &eve_db::FleetRecord) -> Vec<(PyRep, PyRep)> {
    let mut wings_dict = Vec::new();
    for &wid in &fleet.wings {
        if let Some(w) = fleet.wing_details.get(&wid) {
            let mut squad_dict = Vec::new();
            for &sid in &w.squad_ids {
                if let Some(s) = fleet.squad_details.get(&sid) {
                    squad_dict.push((
                        PyRep::Integer(s.squad_id),
                        PyRep::keyval([
                            ("squadID", PyRep::Integer(s.squad_id)),
                            ("wingID", PyRep::Integer(s.wing_id)),
                            ("name", PyRep::String(s.name.clone())),
                            ("commanderID", s.commander_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
                        ]),
                    ));
                }
            }
            wings_dict.push((
                PyRep::Integer(w.wing_id),
                PyRep::keyval([
                    ("wingID", PyRep::Integer(w.wing_id)),
                    ("name", PyRep::String(w.name.clone())),
                    ("commanderID", w.commander_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
                    ("squads", PyRep::Dict(squad_dict)),
                ]),
            ));
        }
    }
    wings_dict
}


pub(super) fn handle_corp_contacts_and_labels(
    ctx: &ServerContext,
    corp_id: i64,
    has_diplomat: bool,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, eve_proto::BridgeRpcError>> {
    use super::fleet_social_persistence::{label_ids_from_mask, label_mask_from_ids};
    use eve_proto::BridgeRpcError;
    if !has_diplomat {
        return Some(Err(BridgeRpcError {
            code: "CorpRoleDenied".into(),
            message: "Managing corporate contacts and labels requires Diplomat or Director role"
                .into(),
            client_error: None,
        }));
    }
    match method {
        "AddCorporateContact" | "EditCorporateContact" | "EditContactsRelationshipID" => {
            let standing = args
                .get(1)
                .and_then(|a| a.as_f64())
                .unwrap_or(5.0)
                .clamp(-10.0, 10.0);
            let res: Result<Vec<(i64, f64, i64)>, BridgeRpcError> =
                ctx.db.try_with_mut_snapshot(|snap| {
                    if method == "AddCorporateContact" {
                        let contact_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
                        let is_faction = (500_000..600_000).contains(&contact_id)
                            || u32::try_from(contact_id)
                                .is_ok_and(|fid| ctx.sde.factions.contains_key(&fid));
                        let valid_owner = contact_id > 0
                            && (snap.characters.contains_key(&contact_id)
                                || snap.corporations.contains_key(&contact_id)
                                || snap.alliances.contains_key(&contact_id)
                                || ctx.sde.npc_corporations.contains_key(&contact_id)
                                || is_faction);
                        if !valid_owner {
                            return Err(BridgeRpcError {
                                code: "OwnerNotFound".into(),
                                message: format!("Contact owner {contact_id} does not exist"),
                                client_error: None,
                            });
                        }
                        let ctype = if snap.alliances.contains_key(&contact_id) {
                            "alliance"
                        } else if snap.corporations.contains_key(&contact_id)
                            || ctx.sde.npc_corporations.contains_key(&contact_id)
                        {
                            "corporation"
                        } else if is_faction {
                            "faction"
                        } else {
                            "character"
                        };
                        let list = snap.corp_contacts.entry(corp_id).or_default();
                        if list.iter().any(|c| c.contact_id == contact_id) {
                            return Err(BridgeRpcError {
                                code: "ContactAlreadyExists".into(),
                                message: format!("Contact {contact_id} already exists"),
                                client_error: None,
                            });
                        }
                        let label_mask = args.get(2).and_then(|a| a.as_i64()).unwrap_or(0) as u64;
                        list.push(eve_db::SocialContactRecord {
                            contact_id,
                            contact_type: ctype.into(),
                            standing,
                            is_watched: false,
                            is_blocked: false,
                            label_ids: label_ids_from_mask(label_mask),
                        });
                        list.sort_by_key(|c| c.contact_id);
                        Ok(vec![(contact_id, standing, label_mask as i64)])
                    } else if method == "EditCorporateContact" {
                        let contact_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
                        let list = snap.corp_contacts.entry(corp_id).or_default();
                        let mask_opt = args.get(2).and_then(|a| a.as_i64());
                        if let Some(entry) = list.iter_mut().find(|c| c.contact_id == contact_id) {
                            entry.standing = standing;
                            if let Some(m) = mask_opt {
                                entry.label_ids = label_ids_from_mask(m as u64);
                            }
                            let mask = label_mask_from_ids(&entry.label_ids);
                            Ok(vec![(contact_id, standing, mask)])
                        } else if list.is_empty() && contact_id > 0 && contact_id < 99_000_000 {
                            let m = mask_opt.unwrap_or(0) as u64;
                            list.push(eve_db::SocialContactRecord {
                                contact_id,
                                contact_type: "character".into(),
                                standing,
                                is_watched: false,
                                is_blocked: false,
                                label_ids: label_ids_from_mask(m),
                            });
                            Ok(vec![(contact_id, standing, m as i64)])
                        } else {
                            Err(BridgeRpcError {
                                code: "ContactNotFound".into(),
                                message: format!("Contact {contact_id} not found"),
                                client_error: None,
                            })
                        }
                    } else {
                        let contact_ids: Vec<i64> = match args.first() {
                            Some(PyRep::List(items) | PyRep::Tuple(items)) => {
                                items.iter().filter_map(|v| v.as_i64()).collect()
                            }
                            Some(PyRep::Integer(id)) => vec![*id],
                            _ => Vec::new(),
                        };
                        if contact_ids.is_empty() {
                            return Err(BridgeRpcError {
                                code: "ContactNotFound".into(),
                                message: "No contacts specified".into(),
                                client_error: None,
                            });
                        }
                        let list = snap.corp_contacts.entry(corp_id).or_default();
                        for &cid in &contact_ids {
                            if !list.iter().any(|c| c.contact_id == cid) {
                                return Err(BridgeRpcError {
                                    code: "ContactNotFound".into(),
                                    message: format!("Contact {cid} not found"),
                                    client_error: None,
                                });
                            }
                        }
                        let mut updated = Vec::new();
                        for cid in contact_ids {
                            if let Some(entry) = list.iter_mut().find(|c| c.contact_id == cid) {
                                entry.standing = standing;
                                updated.push((cid, standing, label_mask_from_ids(&entry.label_ids)));
                            }
                        }
                        Ok(updated)
                    }
                });
            let updated = match res {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let mut updates_rep = Vec::new();
            for &(cid, st, mask) in &updated {
                ctx.emit_typed(
                    NotificationTarget::Corporation(corp_id),
                    OnSetCorpStanding {
                        contact_id: cid,
                        standing: st,
                    },
                );
                updates_rep.push(PyRep::Tuple(vec![
                    PyRep::Integer(cid),
                    PyRep::Real(st),
                    PyRep::Integer(mask),
                ]));
            }
            ctx.emit_typed(
                NotificationTarget::Corporation(corp_id),
                OnOrganizationContactsUpdated {
                    owner_id: corp_id,
                    updates: PyRep::List(updates_rep),
                },
            );
            let (first_cid, first_st, first_mask) = updated[0];
            Some(Ok(PyRep::keyval([
                ("contactID", PyRep::Integer(first_cid)),
                ("relationshipID", PyRep::Real(first_st)),
                ("labelMask", PyRep::Integer(first_mask)),
            ])))
        }
        "DeleteLabel" => {
            let lid = args.first().and_then(|a| a.as_i64()).unwrap_or(1);
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let labels = snap.corp_contact_labels.entry(corp_id).or_default();
                let before = labels.len();
                labels.retain(|(id, _, _)| *id != lid);
                if labels.len() == before {
                    return Err(BridgeRpcError {
                        code: "LabelNotFound".into(),
                        message: format!("Contact label {lid} not found"),
                        client_error: None,
                    });
                }
                if let Some(contacts) = snap.corp_contacts.get_mut(&corp_id) {
                    for c in contacts {
                        let mask = (label_mask_from_ids(&c.label_ids) as u64) & !(lid as u64);
                        c.label_ids = label_ids_from_mask(mask);
                    }
                }
                Ok(())
            });
            if let Err(e) = res {
                return Some(Err(e));
            }
            Some(Ok(PyRep::keyval([
                ("labelID", PyRep::Integer(lid)),
                ("deleted", PyRep::Bool(true)),
            ])))
        }
        _ => {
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
            let res: Result<Vec<(i64, f64, i64)>, BridgeRpcError> =
                ctx.db.try_with_mut_snapshot(|snap| {
                    if contact_ids.is_empty() {
                        return Err(BridgeRpcError {
                            code: "ContactNotFound".into(),
                            message: "No contacts specified".into(),
                            client_error: None,
                        });
                    }
                    let contacts = snap.corp_contacts.entry(corp_id).or_default();
                    for &cid in &contact_ids {
                        if !contacts.iter().any(|c| c.contact_id == cid) {
                            return Err(BridgeRpcError {
                                code: "ContactNotFound".into(),
                                message: format!("Contact {cid} not found"),
                                client_error: None,
                            });
                        }
                    }
                    let mut updated = Vec::new();
                    for cid in contact_ids {
                        if let Some(entry) = contacts.iter_mut().find(|c| c.contact_id == cid) {
                            let mut mask = label_mask_from_ids(&entry.label_ids) as u64;
                            if method == "AssignLabels" {
                                mask |= lid as u64;
                            } else {
                                mask &= !(lid as u64);
                            }
                            entry.label_ids = label_ids_from_mask(mask);
                            updated.push((
                                cid,
                                entry.standing,
                                label_mask_from_ids(&entry.label_ids),
                            ));
                        }
                    }
                    contacts.sort_by_key(|c| c.contact_id);
                    Ok(updated)
                });
            let updated = match res {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let updates_rep: Vec<PyRep> = updated
                .into_iter()
                .map(|(cid, st, mask)| {
                    PyRep::Tuple(vec![
                        PyRep::Integer(cid),
                        PyRep::Real(st),
                        PyRep::Integer(mask),
                    ])
                })
                .collect();
            ctx.emit_typed(
                NotificationTarget::Corporation(corp_id),
                OnOrganizationContactsUpdated {
                    owner_id: corp_id,
                    updates: PyRep::List(updates_rep),
                },
            );
            Some(Ok(PyRep::keyval([("labelID", PyRep::Integer(lid))])))
        }
    }
}

#[cfg(test)] #[path = "fleet_social_notify_tests.rs"]
mod fleet_social_notify_tests;

