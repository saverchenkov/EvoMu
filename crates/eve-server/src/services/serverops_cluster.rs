//! `serverops_cluster` — Cluster Time Dilation (`DoSimClockRebase`), worker-node load balancing
//! & fleet-fight node reinforcement, 11:00 UTC daily downtime countdown/shutdown/restart lifecycle,
//! and daily world-state maintenance jobs.

#![forbid(unsafe_code)]

use crate::router::notify_registry::{OnDisapprovalTimerUpdate, OnNpcTimerUpdate};
use crate::router::{NotificationTarget, ServerContext};
use super::wallet_services_ext::sweep_expired_raffles;
use eve_db::clock::SimFileTime;
use eve_db::{
    CharacterMilestoneState, IskCents, MarketHistoryDayRecord, PersistedCrimeWatchState,
    WorldStateSnapshot,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{is_solar_system_id, is_void_system, type_ids};
use eve_sde::{SolarSystemId, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn save_json_note<T: serde::Serialize>(
    snap: &mut WorldStateSnapshot,
    note_id: i64,
    owner_tag: i64,
    item_id: i64,
    label: String,
    val: &T,
    now_unix: u64,
) {
    if let Ok(note) = serde_json::to_string(val) {
        snap.owner_notes.insert(
            note_id,
            eve_db::OwnerNoteRecord {
                note_id,
                character_id: owner_tag,
                item_id,
                label,
                note,
                timestamp_unix: now_unix,
            },
        );
    }
}

fn calculate_adm_from_indices(mil_idx: u8, ind_idx: u8, strat_idx: u8) -> f64 {
    const MIL_IND_BONUS: [f64; 6] = [0.0, 0.6, 1.2, 1.7, 2.1, 2.5];
    const STRAT_BONUS: [f64; 6] = [0.0, 0.4, 0.6, 0.8, 0.9, 1.0];
    let mil_b = MIL_IND_BONUS[usize::from(mil_idx.min(5))];
    let ind_b = MIL_IND_BONUS[usize::from(ind_idx.min(5))];
    let strat_b = STRAT_BONUS[usize::from(strat_idx.min(5))];
    ((1.0 + mil_b + ind_b + strat_b).clamp(1.0, 6.0) * 10.0).round() / 10.0
}

fn adm_for_system(snap: &WorldStateSnapshot, sys_id: u32) -> f64 {
    snap.system_states
        .get(&sys_id)
        .map(|s| calculate_adm_from_indices(s.military_index, s.industrial_index, s.strategic_index))
        .unwrap_or(1.0)
        .clamp(1.0, 6.0)
}

/// Computes daily Sovereignty Hub vulnerability duration `18h / ADM` (`3h` at ADM 6.0 up to `18h` at ADM 1.0).
pub fn compute_adm_vulnerability_seconds(adm: f64) -> u64 {
    let clamped = adm.clamp(1.0, 6.0);
    ((18.0 * 3_600.0) / clamped).round() as u64
}

/// Applies ADM-scaled vulnerability window `(start_sec, end_sec)` around `center_hour_utc` when
/// `structureVulnerability.UpdateReinforceTimesFromClient` targets a Sovereignty Hub.
pub fn apply_adm_scaled_vulnerability_window_in_snap(
    snap: &mut WorldStateSnapshot,
    hub_id: i64,
    center_hour_utc: u32,
) -> Option<(u64, u64)> {
    let sys_id = snap.structures.get(&hub_id)?.solar_system_id;
    let adm = adm_for_system(snap, sys_id);
    let dur = compute_adm_vulnerability_seconds(adm);
    let center_sec = u64::from(center_hour_utc % 24) * 3_600;
    let half = dur / 2;
    let start_sec = (center_sec + 86_400 - (half % 86_400)) % 86_400;
    let end_sec = (start_sec + dur) % 86_400;
    snap.sov_runtime
        .adm_vulnerability_windows
        .insert(hub_id, (start_sec, end_sec));
    snap.structure_vulnerability_windows
        .insert(hub_id, (start_sec, end_sec));
    Some((start_sec, end_sec))
}

/// Broadcasts `OnSolarSystemDevIndexChanged` notification (single solarsystemID payload matching V24 client expectation).
pub fn emit_dev_index_changed(ctx: &ServerContext, sys_id: u32) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        crate::router::notify_registry::OnSolarSystemDevIndexChanged {
            solar_system_id: i64::from(sys_id),
        },
    );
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
                    .min_by_key(|m| {
                        (
                            crate::services::notify_emitters_fleet_combat::fleet_role_to_i64(m.role),
                            m.character_id,
                        )
                    })
                    .map(|m| m.character_id)
                    .or_else(|| fleet.members.first().copied())
                {
                    fleet.boss_id = next_boss;
                    if let Some(m) = fleet.member_details.get_mut(&next_boss) {
                        m.job |= crate::domain::fleets::FLEET_JOB_CREATOR;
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
        crate::services::notify_emitters_fleet_combat::sync_fleet_join_requests_to_db(ctx);
        crate::services::notify_emitters_fleet_combat::sync_fleet_options_to_db(ctx);
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CorpBillRecord {
    pub bill_id: i64,
    pub bill_type_id: i64,
    pub debtor_id: i64,
    pub creditor_id: i64,
    pub amount_cents: i64,
    pub due_unix: u64,
    pub interest: f64,
    pub external_id: i64,
    pub external_id2: i64,
    pub paid: bool,
    pub paid_by_division: Option<u16>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CorpAutoPaySettings {
    pub division_id: u16,
    pub enabled_bill_types: BTreeMap<i64, bool>,
}

pub(crate) fn bill_note_id(bill_id: i64) -> i64 {
    -(7_100_000_000_000_i64.saturating_add(bill_id.abs()))
}

pub(crate) fn autopay_note_id(corp_id: i64) -> i64 {
    -(7_200_000_000_000_i64.saturating_add(corp_id.abs()))
}

/// Processes due corporation bills whose `bill_type_id` has automatic payment enabled.
pub fn process_due_automatic_bills(ctx: &ServerContext) -> usize {
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let bills: Vec<CorpBillRecord> = snap
            .owner_notes
            .values()
            .filter(|n| n.character_id == -71)
            .filter_map(|n| serde_json::from_str::<CorpBillRecord>(&n.note).ok())
            .filter(|b| !b.paid && b.due_unix <= now)
            .collect();
        let mut paid_count = 0;
        for mut bill in bills {
            let ap_nid = autopay_note_id(bill.debtor_id);
            let Some(ap_note) = snap.owner_notes.get(&ap_nid) else {
                continue;
            };
            let Ok(ap) = serde_json::from_str::<CorpAutoPaySettings>(&ap_note.note) else {
                continue;
            };
            if !ap.enabled_bill_types.get(&bill.bill_type_id).copied().unwrap_or(false) {
                continue;
            }
            let div_key = ap.division_id.clamp(1000, 1006);
            let div_id = u8::try_from(div_key - 999).unwrap_or(1);
            let amt = IskCents(bill.amount_cents);
            let Some(corp) = snap.corporations.get_mut(&bill.debtor_id) else {
                continue;
            };
            let Some(debtor_bal) = corp.debit_division(div_id, amt) else {
                continue;
            };
            snap.append_journal(
                bill.debtor_id,
                "BillPayment",
                amt,
                debtor_bal,
                format!("Automatic payment of bill {}", bill.bill_id),
            );
            if let Some(cred) = snap.corporations.get_mut(&bill.creditor_id) {
                cred.credit_division(1, amt);
            }
            bill.paid = true;
            bill.paid_by_division = Some(div_key);
            save_json_note(
                snap,
                bill_note_id(bill.bill_id),
                -71,
                bill.bill_id,
                format!("bill:{}", bill.bill_id),
                &bill,
                now,
            );
            paid_count += 1;
        }
        paid_count
    })
}

pub fn notify_contract(ctx: &ServerContext, char_id: i64, event: &str, cid: i64) {
    match event {
        "OnContractCreated" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractCreated,
            );
        }
        "OnContractAssigned" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractAssigned { contract_id: cid },
            );
        }
        "OnContractAccepted" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractAccepted { contract_id: cid },
            );
        }
        "OnContractCompleted" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractCompleted { contract_id: cid },
            );
        }
        "OnContractOutbid" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractOutbid { contract_id: cid },
            );
        }
        "OnContractBuyout" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractBuyout { contract_id: cid },
            );
        }
        "OnContractFailed" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractFailed { contract_id: cid },
            );
        }
        "OnContractRejected" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractRejected { contract_id: cid },
            );
        }
        "OnShowContract" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnShowContract { contract_id: cid },
            );
        }
        "OnContractCacheCleared" => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnContractCacheCleared,
            );
        }
        other => {
            debug_assert!(false, "unhandled contract notification event: {other}");
        }
    }
}

pub(crate) fn push_contract_party_chars(
    snap: &WorldStateSnapshot,
    entity_id: i64,
    out: &mut Vec<i64>,
) {
    if entity_id <= 0 {
        return;
    }
    if snap.characters.contains_key(&entity_id) {
        if !out.contains(&entity_id) {
            out.push(entity_id);
        }
    } else if let Some(corp) = snap.corporations.get(&entity_id) {
        for &cid in &corp.members {
            if snap.characters.contains_key(&cid) && !out.contains(&cid) {
                out.push(cid);
            }
        }
        for ch in snap.characters.characters_by_corporation(entity_id) {
            if !out.contains(&ch.character_id) {
                out.push(ch.character_id);
            }
        }
    }
}

/// Resolves all due expired contracts (`Outstanding` / `InProgress` with `expiration_unix <= now_unix`)
/// and emits `OnContractExpired`, `OnContractFailed`, `OnContractCompleted`, `OnAccountChange`, and
/// `OnItemChange` notifications to all affected parties (`#736`).
pub fn sweep_expired_contracts_and_notify(ctx: &ServerContext, now_unix: u64) -> usize {
    let has_due = ctx.db.with_snapshot(|snap| {
        snap.contracts.values().any(|c| {
            matches!(c.status.as_str(), "Outstanding" | "InProgress")
                && c.expiration_unix > 0
                && c.expiration_unix <= now_unix
        })
    });
    if !has_due {
        return 0;
    }

    struct ContractNotifyBatch {
        contract_events: Vec<(i64, &'static str, i64)>,
        resolved_count: usize,
    }

    let batch = ctx.db.with_mut_snapshot(|snap| {
        let mut due_ids: Vec<i64> = snap
            .contracts
            .values()
            .filter(|c| {
                matches!(c.status.as_str(), "Outstanding" | "InProgress")
                    && c.expiration_unix > 0
                    && c.expiration_unix <= now_unix
            })
            .map(|c| c.contract_id)
            .collect();
        due_ids.sort_unstable();

        let mut contract_events = Vec::new();
        let mut resolved_count = 0_usize;

        for cid in due_ids {
            let Some(c_before) = snap.contracts.get(&cid).cloned() else {
                continue;
            };
            let Some(new_status) = snap.resolve_expired_contract(cid, now_unix) else {
                continue;
            };
            resolved_count += 1;

            let event_name = match new_status {
                "Failed" => "OnContractFailed",
                "Completed" => "OnContractCompleted",
                _ => "OnContractCacheCleared",
            };
            let mut party_targets = Vec::new();
            if c_before.issuer_id > 0 {
                party_targets.push(c_before.issuer_id);
            }
            if let Some(aid) = c_before.acceptor_id {
                push_contract_party_chars(snap, aid, &mut party_targets);
            }
            if new_status == "Completed" {
                if let Some(bid) = c_before.current_bidder_id {
                    push_contract_party_chars(snap, bid, &mut party_targets);
                }
            }
            for target_id in party_targets {
                contract_events.push((target_id, event_name, cid));
            }
        }

        ContractNotifyBatch {
            contract_events,
            resolved_count,
        }
    });

    for (target_char, event_name, cid) in batch.contract_events {
        if event_name == "OnContractCacheCleared" {
            ctx.emit_typed(
                NotificationTarget::Character(target_char),
                crate::router::notify_registry::OnContractCacheCleared,
            );
        } else {
            notify_contract(ctx, target_char, event_name, cid);
        }
    }

    batch.resolved_count
}

pub(crate) struct ComputedCrimewatchTimerStates {
    pub(crate) timers: [(i64, Option<SimFileTime>); 5],
    sigs: (i64, i64, i64, i64, i64),
    next_trig: [u64; 5],
    prev_opt: Option<(i64, i64, i64, i64, i64)>,
}

impl Default for ComputedCrimewatchTimerStates {
    fn default() -> Self {
        Self {
            timers: [(0, None), (0, None), (0, None), (0, None), (0, None)],
            sigs: (0, 0, 0, 0, 0),
            next_trig: [0; 5],
            prev_opt: None,
        }
    }
}

pub(crate) fn compute_crimewatch_timer_states(
    ctx: &ServerContext,
    char_id: i64,
    now_unix: u64,
) -> ComputedCrimewatchTimerStates {
    let st = ctx.crimewatch.state_of(char_id).unwrap_or_default();
    compute_crimewatch_timer_states_with_state(ctx, char_id, &st, now_unix)
}

fn compute_crimewatch_timer_states_with_state(
    ctx: &ServerContext,
    char_id: i64,
    st: &PersistedCrimeWatchState,
    now_unix: u64,
) -> ComputedCrimewatchTimerStates {
    let (npc_exp, dis_exp, prev_opt, trig_at) = ctx.db.with_snapshot(|snap| {
        let cw = &snap.combat_crimewatch_state;
        (
            cw.npc_timers.get(&char_id).copied().filter(|&exp| now_unix < exp),
            cw.disapproval_flags.get(&char_id).copied().filter(|&exp| now_unix < exp),
            cw.crimewatch_timer_states.get(&char_id).copied(),
            cw.crimewatch_timer_triggered_at.get(&char_id).copied().unwrap_or([0; 5]),
        )
    });
    let prev = prev_opt.unwrap_or((0, 0, 0, 0, 0));
    let mut next_trig = trig_at;
    let eval = |slot: usize, prev_sig: i64, exp: u64, active_c: i64, cd_c: i64, nt: &mut [u64; 5]| -> (i64, Option<SimFileTime>, i64) {
        let same_exp = (prev_sig >> 40) != 0 && (prev_sig & 0xFF_FFFF_FFFF) as u64 == exp;
        let c = if same_exp {
            if now_unix > nt[slot] { cd_c } else { active_c }
        } else {
            nt[slot] = now_unix;
            active_c
        };
        let exp_sim = ctx.virtual_unix_expiry_to_sim_filetime_for_char(char_id, exp);
        (c, Some(exp_sim), (c << 40) | (exp as i64))
    };
    let (wc, wv, ws) = if st.is_weapon_timer_active(now_unix) {
        eval(0, prev.0, st.weapon_timer_until_unix, 101, 102, &mut next_trig)
    } else { next_trig[0] = 0; (100, None, 100) };
    let (pc, pv, ps) = if st.is_pvp_active(now_unix) {
        eval(1, prev.1, st.pvp_timer_until_unix, 201, 202, &mut next_trig)
    } else { next_trig[1] = 0; (200, None, 200) };
    let (nc, nv, ns) = if let Some(exp) = npc_exp {
        eval(2, prev.2, exp, 401, 402, &mut next_trig)
    } else { next_trig[2] = 0; (400, None, 400) };
    let (cc, cv, cs) = if st.is_criminal(now_unix) {
        eval(3, prev.3, st.criminal_flag_until_unix, 301, 303, &mut next_trig)
    } else if st.is_suspect(now_unix) {
        eval(3, prev.3, st.suspect_flag_until_unix, 302, 304, &mut next_trig)
    } else { next_trig[3] = 0; (300, None, 300) };
    let (dc, dv, ds) = if let Some(exp) = dis_exp {
        eval(4, prev.4, exp, 501, 502, &mut next_trig)
    } else { next_trig[4] = 0; (500, None, 500) };
    ComputedCrimewatchTimerStates {
        timers: [(wc, wv), (pc, pv), (nc, nv), (cc, cv), (dc, dv)],
        sigs: (ws, ps, ns, cs, ds),
        next_trig,
        prev_opt,
    }
}

/// Pushes `OnWeaponsTimerUpdate`, `OnPvpTimerUpdate`, `OnNpcTimerUpdate`, and `OnCriminalTimerUpdate`
/// (`(state, expiryTime)` with Windows `SimFileTime` expiry) to `char_id` on timer state changes (`feat:crimewatch.crimewatch-states`).
pub fn emit_crimewatch_timer_notifications(ctx: &ServerContext, char_id: i64, now_unix: u64) {
    let st = ctx.crimewatch.state_of(char_id).unwrap_or_default();
    emit_crimewatch_timer_notifications_with_state(ctx, char_id, &st, now_unix);
}

fn dispatch_crimewatch_timer_updates(
    ctx: &ServerContext,
    char_id: i64,
    updates: &[(&str, i64, Option<SimFileTime>)],
) {
    for &(ev, code, expiry_time) in updates {
        match ev {
            "OnWeaponsTimerUpdate" => {
                crate::services::notify_emitters_fleet_combat::emit_weapons_timer_update(
                    ctx,
                    char_id,
                    code,
                    expiry_time,
                );
            }
            "OnPvpTimerUpdate" => {
                crate::services::notify_emitters_fleet_combat::emit_pvp_timer_update(
                    ctx,
                    char_id,
                    code,
                    expiry_time,
                );
            }
            "OnCriminalTimerUpdate" => {
                crate::services::notify_emitters_fleet_combat::emit_criminal_timer_update(
                    ctx,
                    char_id,
                    code,
                    expiry_time,
                );
            }
            "OnNpcTimerUpdate" => {
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    OnNpcTimerUpdate {
                        state: code,
                        expiry_time,
                        do_alert: None,
                    },
                );
            }
            "OnDisapprovalTimerUpdate" => {
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    OnDisapprovalTimerUpdate {
                        state: code,
                        expiry_time,
                        do_alert: None,
                    },
                );
            }
            other => {
                debug_assert!(false, "unexpected crimewatch timer event: {other}");
            }
        }
    }
}

fn emit_crimewatch_timer_notifications_inner(
    ctx: &ServerContext,
    char_id: i64,
    st: &PersistedCrimeWatchState,
    now_unix: u64,
    force_reemit_active: bool,
) {
    let ComputedCrimewatchTimerStates {
        timers: [(weap_code, weap_val), (pvp_code, pvp_val), (npc_code, npc_val), (crim_code, crim_val), (dis_code, dis_val)],
        sigs: (weap_sig, pvp_sig, npc_sig, crim_sig, dis_sig),
        next_trig,
        prev_opt,
    } = compute_crimewatch_timer_states_with_state(ctx, char_id, st, now_unix);
    let prev = prev_opt.unwrap_or((0, 0, 0, 0, 0));

    let is_all_idle = weap_code == 100 && pvp_code == 200 && npc_code == 400 && crim_code == 300 && dis_code == 500;
    if prev_opt.is_none() && is_all_idle {
        return;
    }
    let new_sigs = (weap_sig, pvp_sig, npc_sig, crim_sig, dis_sig);
    if !force_reemit_active && !is_all_idle && prev_opt == Some(new_sigs) {
        let same_trig = ctx.db.with_snapshot(|snap| {
            snap.combat_crimewatch_state
                .crimewatch_timer_triggered_at
                .get(&char_id)
                .copied()
                .unwrap_or([0; 5])
                == next_trig
        });
        if same_trig {
            return;
        }
    }
    let mut updates: Vec<(&str, i64, Option<SimFileTime>)> = Vec::new();
    let mut crim_transition: Option<(Vec<i64>, Vec<i64>, Vec<i64>)> = None;
    let mut dis_transition: Option<(Vec<i64>, Vec<i64>)> = None;
    let slots = [
        ("OnWeaponsTimerUpdate", prev.0, weap_sig, weap_code, weap_val),
        ("OnPvpTimerUpdate", prev.1, pvp_sig, pvp_code, pvp_val),
        ("OnNpcTimerUpdate", prev.2, npc_sig, npc_code, npc_val),
        ("OnCriminalTimerUpdate", prev.3, crim_sig, crim_code, crim_val),
        ("OnDisapprovalTimerUpdate", prev.4, dis_sig, dis_code, dis_val),
    ];
    for (ev, prev_sig, sig, code, val) in slots {
        let slot_changed = prev_sig != sig && !(prev_sig == 0 && val.is_none());
        if slot_changed || (force_reemit_active && val.is_some()) {
            updates.push((ev, code, val));
        }
    }
    if prev.3 != crim_sig && !(prev.3 == 0 && crim_code == 300) {
        let prev_c = prev.3 >> 40;
        if matches!(crim_code, 301 | 303) && !matches!(prev_c, 301 | 303) {
            crim_transition = Some((vec![], vec![], vec![char_id]));
        } else if matches!(crim_code, 302 | 304) && !matches!(prev_c, 302 | 304) {
            crim_transition = Some((vec![], vec![char_id], vec![]));
        } else if crim_code == 300 && prev.3 != 0 && prev.3 != 300 {
            crim_transition = Some((vec![char_id], vec![], vec![]));
        }
    }
    if prev.4 != dis_sig && !(prev.4 == 0 && dis_code == 500) {
        let prev_d = prev.4 >> 40;
        if matches!(dis_code, 501 | 502) && !matches!(prev_d, 501 | 502) {
            dis_transition = Some((vec![], vec![char_id]));
        } else if dis_code == 500 && prev.4 != 0 && prev.4 != 500 {
            dis_transition = Some((vec![char_id], vec![]));
        }
    }
    let sys_id_opt = ctx.db.with_mut_snapshot(|snap| {
        if is_all_idle {
            if snap.combat_crimewatch_state.crimewatch_timer_states.contains_key(&char_id)
                || snap.combat_crimewatch_state.crimewatch_timer_triggered_at.contains_key(&char_id)
            {
                let cw = snap.combat_crimewatch_state.as_inner_mut();
                cw.crimewatch_timer_states.remove(&char_id);
                cw.crimewatch_timer_triggered_at.remove(&char_id);
            }
        } else if snap.combat_crimewatch_state.crimewatch_timer_states.get(&char_id) != Some(&new_sigs)
            || snap.combat_crimewatch_state.crimewatch_timer_triggered_at.get(&char_id) != Some(&next_trig)
        {
            let cw = snap.combat_crimewatch_state.as_inner_mut();
            cw.crimewatch_timer_states.insert(char_id, new_sigs);
            cw.crimewatch_timer_triggered_at.insert(char_id, next_trig);
        }
        snap.characters.get(&char_id).map(|c| c.solar_system_id)
    });
    dispatch_crimewatch_timer_updates(ctx, char_id, &updates);
    if let Some(sys_id) = sys_id_opt {
        if let Some((new_idles, new_suspects, new_criminals)) = crim_transition {
            crate::services::notify_emitters_fleet_combat::emit_system_criminal_flag_updates(ctx, sys_id, &new_idles, &new_suspects, &new_criminals);
        }
        if let Some((new_idles, new_naughty)) = dis_transition {
            crate::services::notify_emitters_combat_ess_progression::emit_system_disapproval_flag_updates(ctx, sys_id, &new_idles, &new_naughty);
        }
    }
}

pub fn emit_crimewatch_timer_notifications_with_state(
    ctx: &ServerContext,
    char_id: i64,
    st: &PersistedCrimeWatchState,
    now_unix: u64,
) {
    emit_crimewatch_timer_notifications_inner(ctx, char_id, st, now_unix, false);
}

/// Re-emits active CrimeWatch timer notifications for online in-space characters whose solar system
/// TiDi factor transitioned (`DoSimClockRebase`), recalculating [`SimFileTime`] expiries under the new
/// dilation rate (`#1196`). Idle non-flagged pilots are skipped without notification churn.
pub fn reemit_active_crimewatch_timers_on_tidi_change(
    ctx: &ServerContext,
    char_ids: &[i64],
    now_unix: u64,
) {
    for &char_id in char_ids {
        let Some(st) = ctx.crimewatch.state_of(char_id) else {
            // Still check combat runtime NPC/disapproval timers when char has no crimewatch struct yet.
            let st = PersistedCrimeWatchState::default();
            emit_crimewatch_timer_notifications_inner(ctx, char_id, &st, now_unix, true);
            continue;
        };
        emit_crimewatch_timer_notifications_inner(ctx, char_id, &st, now_unix, true);
    }
}

/// Rolling 28-day window used for EVE Online System Cost Index calculation (`Manufacturing.md:88`).
pub const INDUSTRY_COST_INDEX_WINDOW_SECS: u64 = 28 * 86_400;

/// Idle System Cost Index (`1.0%`) matching `compute_canonical_system_cost_index` when no 28-day jobs exist.
pub const BASELINE_SYSTEM_COST_INDEX: f64 = 0.01;

const ESI_INDUSTRY_ACTIVITIES: [&str; 6] = [
    "manufacturing",
    "researching_time_efficiency",
    "researching_material_efficiency",
    "copying",
    "invention",
    "reaction",
];

/// Computes EVE's rolling 28-day square-root System Cost Index (`sqrt(sys_work / universe_work)`)
/// across all SDE solar systems and active facility systems, matching `compute_canonical_system_cost_index`.
pub fn compute_industry_system_cost_indices(
    sde: &eve_sde::SdeRegistry,
    snap: &WorldStateSnapshot,
    now_unix: u64,
) -> Vec<serde_json::Value> {
    let cutoff = now_unix.saturating_sub(INDUSTRY_COST_INDEX_WINDOW_SECS);
    let mut sys_work: BTreeMap<u32, BTreeMap<&'static str, u64>> = BTreeMap::new();
    let mut total_activity_work: BTreeMap<&'static str, u64> = BTreeMap::new();
    for j in snap.industry_jobs.values() {
        if j.status.eq_ignore_ascii_case("Cancelled")
            || j.status.eq_ignore_ascii_case("Reverted")
        {
            continue;
        }
        if j.start_unix > 0 && j.start_unix < cutoff {
            continue;
        }
        let Some(sid) = sde
            .stations
            .get(&j.facility_id)
            .map(|st| st.solar_system_id)
            .or_else(|| snap.structures.get(&j.facility_id).map(|s| s.solar_system_id))
        else {
            continue;
        };
        let activity = match j.activity_id {
            1 => "manufacturing",
            3 => "researching_time_efficiency",
            4 => "researching_material_efficiency",
            5 => "copying",
            8 => "invention",
            9 | 11 => "reaction",
            _ => continue,
        };
        // Canonical System Cost Index (`compute_canonical_system_cost_index`): aggregates job duration_seconds over 28d.
        let work = j.duration_seconds;
        if work == 0 {
            continue;
        }
        *sys_work.entry(sid).or_default().entry(activity).or_insert(0) += work;
        *total_activity_work.entry(activity).or_insert(0) += work;
    }

    let all_sids: BTreeSet<u32> = sde
        .solar_systems
        .keys()
        .copied()
        .chain(sys_work.keys().copied())
        .collect();

    all_sids
        .into_iter()
        .map(|sid| {
            let acts = sys_work.get(&sid);
            let cost_indices: Vec<serde_json::Value> = ESI_INDUSTRY_ACTIVITIES
                .iter()
                .map(|&activity| {
                    let total = total_activity_work.get(activity).copied().unwrap_or(0);
                    let work = acts.and_then(|m| m.get(activity).copied()).unwrap_or(0);
                    // DERIVED: floor/ceiling clamp (0.001 to 0.50) matches `compute_canonical_system_cost_index` (`0.01` when idle).
                    let cost_index = if total > 0 && work > 0 {
                        ((work as f64) / (total as f64)).sqrt().clamp(0.001, 0.50)
                    } else {
                        BASELINE_SYSTEM_COST_INDEX
                    };
                    serde_json::json!({
                        "activity": activity,
                        "cost_index": cost_index,
                    })
                })
                .collect();
            serde_json::json!({
                "solar_system_id": sid as i64,
                "cost_indices": cost_indices,
            })
        })
        .collect()
}

pub(crate) fn unix_to_filetime_ticks(unix_secs: u64) -> i64 {
    eve_db::WallFileTime::from_unix_secs_saturating(unix_secs).as_ticks()
}

pub(crate) fn resolve_station_solar_system(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    station_id: i64,
) -> Option<u32> {
    if let Some(st) = snap.structures.get(&station_id) {
        return Some(st.solar_system_id);
    }
    if let Some(st) = ctx.sde.stations.get(&station_id) {
        return Some(st.solar_system_id);
    }
    for sys in ctx.sde.solar_systems.values() {
        if sys.stations.iter().any(|s| s.station_id == station_id) {
            return Some(sys.solar_system_id);
        }
    }
    None
}

/// Resolves `(solar_system_id, constellation_id)` for a station or structure ID.
pub(crate) fn resolve_station_solar_and_constellation(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    station_id: i64,
) -> (u32, u32) {
    let sys_id = resolve_station_solar_system(ctx, snap, station_id)
        .or_else(|| {
            if ctx.sde.solar_systems.contains_key(&(station_id as u32)) {
                Some(station_id as u32)
            } else {
                snap.items
                    .get(&station_id)
                    .and_then(|it| resolve_station_solar_system(ctx, snap, it.location_id))
            }
        })
        .unwrap_or(0);
    let const_id = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.constellation_id)
        .filter(|&c| c > 0)
        .unwrap_or(0);
    (sys_id, const_id)
}

/// Builds the V24.01 `OnOwnOrdersChanged(orders, reason, isCorp)` notification arguments
/// where `orders` is a `PyRep::List` of order `KeyVal`s (`marketsvc.pyj:708-827`, `marketbase.pyj:10804`).
pub(crate) fn build_own_order_changed_payload(
    ctx: &ServerContext,
    order_id: i64,
    reason: &str,
    is_corp: bool,
) -> Vec<PyRep> {
    let now_unix = ctx.now_unix();
    let order_kv = ctx.db.with_snapshot(|snap| {
        if let Some(o) = snap.market_orders.get(&order_id) {
            let meta = crate::world_seeder::load_market_order_meta(snap, o, now_unix);
            let (sys_id, const_id) =
                resolve_station_solar_and_constellation(ctx, snap, o.station_id);
            let state = meta
                .order_state
                .unwrap_or(if o.vol_remaining > 0 { 1 } else { 2 }) as i64;
            PyRep::keyval([
                ("orderID", PyRep::Integer(o.order_id)),
                ("typeID", PyRep::Integer(o.type_id as i64)),
                ("bid", PyRep::Bool(o.is_bid)),
                ("duration", PyRep::Integer(meta.duration)),
                ("volRemaining", PyRep::Integer(o.vol_remaining as i64)),
                ("volEntered", PyRep::Integer(o.vol_entered as i64)),
                ("minVolume", PyRep::Integer(o.min_volume as i64)),
                ("price", PyRep::Real(o.price.to_wire_f64())),
                ("stationID", PyRep::Integer(o.station_id)),
                ("regionID", PyRep::Integer(o.region_id as i64)),
                ("solarSystemID", PyRep::Integer(sys_id as i64)),
                ("constellationID", PyRep::Integer(const_id as i64)),
                ("range", PyRep::Integer(meta.range)),
                (
                    "issueDate",
                    PyRep::Integer(unix_to_filetime_ticks(meta.issue_unix)),
                ),
                ("isCorp", PyRep::Bool(is_corp)),
                ("orderState", PyRep::Integer(state)),
            ])
        } else {
            let (st_id, reg_id, sys_id, const_id) = snap
                .market_order_meta
                .get(&order_id)
                .and_then(|m| m.issued_by)
                .and_then(|cid| snap.characters.get(&cid))
                .map(|c| {
                    let st = c.station_id.unwrap_or(c.home_station_id);
                    let (sys, con) = resolve_station_solar_and_constellation(ctx, snap, st);
                    let sys_actual = if sys > 0 { sys } else { c.solar_system_id };
                    let con_actual = if con > 0 { con } else { c.constellation_id };
                    let reg_actual = ctx
                        .sde
                        .solar_systems
                        .get(&sys_actual)
                        .map(|s| s.region_id as i64)
                        .unwrap_or(c.region_id as i64);
                    (st, reg_actual, sys_actual, con_actual)
                })
                .unwrap_or((0, 0, 0, 0));
            PyRep::keyval([
                ("orderID", PyRep::Integer(order_id)),
                ("typeID", PyRep::Integer(34)),
                ("bid", PyRep::Bool(false)),
                ("duration", PyRep::Integer(90)),
                ("volRemaining", PyRep::Integer(0)),
                ("volEntered", PyRep::Integer(1)),
                ("minVolume", PyRep::Integer(1)),
                ("price", PyRep::Real(1.0)),
                ("stationID", PyRep::Integer(st_id)),
                ("regionID", PyRep::Integer(reg_id)),
                ("solarSystemID", PyRep::Integer(sys_id as i64)),
                ("constellationID", PyRep::Integer(const_id as i64)),
                ("range", PyRep::Integer(-1)),
                ("issueDate", PyRep::Integer(unix_to_filetime_ticks(now_unix))),
                ("isCorp", PyRep::Bool(is_corp)),
                ("orderState", PyRep::Integer(2)),
            ])
        }
    });
    vec![
        PyRep::List(vec![order_kv]),
        PyRep::String(reason.to_string()),
        PyRep::Bool(is_corp),
    ]
}

pub(crate) fn notify_own_order_changed(
    ctx: &ServerContext,
    owner_id: i64,
    fallback_char_id: i64,
    order_id: i64,
    reason: &str,
) {
    let (is_corp, in_corp) = ctx.db.with_snapshot(|snap| {
        let is_corp = snap.corporations.contains_key(&owner_id);
        let in_corp = is_corp
            && fallback_char_id > 0
            && snap
                .corporations
                .get(&owner_id)
                .is_some_and(|c| c.members.contains(&fallback_char_id));
        (is_corp, in_corp)
    });
    let payload = build_own_order_changed_payload(ctx, order_id, reason, is_corp);
    let notif = crate::router::notify_registry::OnOwnOrdersChanged::from_payload(payload);
    if is_corp {
        ctx.emit_typed_with_id_type(
            NotificationTarget::Corporation(owner_id),
            "corpid",
            notif.clone(),
        );
        if !in_corp && fallback_char_id > 0 {
            ctx.emit_typed(NotificationTarget::Character(fallback_char_id), notif);
        }
    } else {
        ctx.emit_typed(NotificationTarget::Character(owner_id), notif);
    }
}

pub(crate) fn emit_expired_order_notifications(
    ctx: &ServerContext,
    expired: &[(i64, i64, bool, TypeId, i64)],
) {
    for (oid, owner_id, is_bid, type_id, station_id) in expired {
        notify_own_order_changed(ctx, *owner_id, 0, *oid, "Expiry");
        let is_corp = ctx.db.with_snapshot(|snap| snap.corporations.contains_key(owner_id));
        if !*is_bid {
            let item_received = crate::router::notify_registry::OnMarketItemReceived {
                item_id: *oid,
                type_id: *type_id as i64,
                flag: 4,
                location_id: *station_id,
            };
            if is_corp {
                ctx.emit_typed_with_id_type(
                    NotificationTarget::Corporation(*owner_id),
                    "corpid",
                    item_received,
                );
            } else {
                ctx.emit_typed(NotificationTarget::Character(*owner_id), item_received);
            }
        }
    }
}

pub fn load_milestone_state(
    snap: &WorldStateSnapshot,
    char_id: i64,
) -> Option<CharacterMilestoneState> {
    snap.seasons_and_campaigns
        .milestone_playtime
        .get(&char_id)
        .cloned()
}

pub fn save_milestone_state(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    state: &CharacterMilestoneState,
) {
    snap.seasons_and_campaigns
        .milestone_playtime
        .insert(char_id, state.clone());
}

/// Updates persistent accumulated play time on character logon.
/// Offline gaps while `active_session == false` are never counted as played time.
pub fn record_milestone_logon(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    now_unix: u64,
) -> CharacterMilestoneState {
    let mut state = match load_milestone_state(snap, char_id) {
        Some(mut existing) => {
            if existing.active_session && existing.last_activity_unix > 0 {
                existing.accumulated_playtime_secs = existing
                    .accumulated_playtime_secs
                    .saturating_add(now_unix.saturating_sub(existing.last_activity_unix));
            }
            existing.last_activity_unix = now_unix;
            existing.active_session = true;
            existing
        }
        None => CharacterMilestoneState {
            first_logon_unix: now_unix,
            last_activity_unix: now_unix,
            accumulated_playtime_secs: 0,
            active_session: true,
        },
    };
    if state.first_logon_unix == 0 {
        state.first_logon_unix = now_unix;
    }
    save_milestone_state(snap, char_id, &state);
    state
}

/// Flushes elapsed active-session playtime up to `now_unix` and pauses milestone
/// accumulation so offline time after disconnect/logoff/eviction is never counted.
pub fn pause_milestone_playtime_in_snap(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    now_unix: u64,
) {
    crate::quasar_gateway::isolate_side_effect(
        "campaigns_milestones_playtime.pause_milestone_playtime_in_snap",
        || {
            let Some(mut existing) = load_milestone_state(snap, char_id) else {
                return;
            };
            if existing.active_session {
                if existing.last_activity_unix > 0 {
                    existing.accumulated_playtime_secs = existing
                        .accumulated_playtime_secs
                        .saturating_add(now_unix.saturating_sub(existing.last_activity_unix));
                }
                existing.last_activity_unix = now_unix;
                existing.active_session = false;
                save_milestone_state(snap, char_id, &existing);
            }
        },
    );
}

/// Persistently flushes and pauses accumulated milestone playtime for `char_id`.
pub fn pause_milestone_playtime(
    db: &eve_db::WorldRepository,
    char_id: i64,
    now_unix: u64,
) {
    crate::quasar_gateway::isolate_side_effect(
        "campaigns_milestones_playtime.pause_milestone_playtime",
        || {
            db.with_mut_snapshot(|snap| {
                pause_milestone_playtime_in_snap(snap, char_id, now_unix);
            });
        },
    );
}

/// Countdown warning thresholds in seconds prior to `downtime_utc_secs_of_day` (`60m`, `15m`, `5m`).
pub const DOWNTIME_WARNING_THRESHOLDS_SECS: [u64; 3] = [3_600, 900, 300];

/// Standard EVE daily downtime maintenance window duration in minutes (`15` minutes).
pub const DOWNTIME_DURATION_MINUTES: i64 = 15;

use eve_db::PersistedDowntimeState;

fn load_downtime_state(snap: &WorldStateSnapshot) -> PersistedDowntimeState {
    snap.cluster_and_runtime.cluster_downtime_state.clone()
}

fn save_downtime_state(snap: &mut WorldStateSnapshot, st: &PersistedDowntimeState) {
    snap.cluster_and_runtime.cluster_downtime_state = st.clone();
}

/// DERIVED: Heuristic constellation-to-worker-node mapping (`workers[(constellation_id as usize) % pool_len]`).
fn default_constellation_worker_node(ctx: &ServerContext, solar_system_id: SolarSystemId, workers: &[u32]) -> u32 {
    let pool_len = workers.len().max(1);
    let key = ctx
        .sde
        .solar_systems
        .get(&solar_system_id)
        .map(|s| s.constellation_id)
        .unwrap_or(solar_system_id);
    workers[(key as usize) % pool_len]
}

fn project_anchored_sim_ft(anchor: (i64, i64, f64), now_wall_ft: i64) -> i64 {
    let (anchor_wall_ft, anchor_sim_ft, factor) = anchor;
    let elapsed_wall_ft = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
    let eff = factor.clamp(0.10, 1.0);
    let dilated_elapsed_ft = ((elapsed_wall_ft as f64) * eff).round() as i64;
    anchor_sim_ft.saturating_add(dilated_elapsed_ft)
}

fn broadcast_sim_clock_rebase_to_space_chars(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    old_sim_ft: i64,
    new_sim_ft: i64,
    rebase_gen: u64,
) {
    // Deliver solar-system TiDi rebases only to online in-space pilots (matching
    // `emit_sim_clock_rebase_if_advanced` in `notify_emitters_tournaments_anomalies`); docked
    // station sessions have no Ballpark, run hangar timers against `blue.os.GetSimTime()`, and
    // receive any pending rebase via `emit_sim_clock_rebase_on_entry_if_needed` on undock.
    let mut in_space_chars: Vec<i64> = {
        let online_cids: Vec<(i64, u64)> = ctx
            .db
            .online_sessions_snapshot()
            .into_iter()
            .filter_map(|(uid, _)| {
                ctx.db
                    .get_online_session(uid)
                    .and_then(|os| os.character_id.map(|cid| (cid, uid)))
            })
            .collect();
        ctx.db.with_snapshot(|snap| {
            online_cids
                .into_iter()
                .filter_map(|(cid, uid)| {
                    snap.characters.get(&cid).and_then(|c| {
                        (c.user_id == uid
                            && c.solar_system_id == solar_system_id
                            && c.station_id.is_none()
                            && c.structure_id.is_none())
                        .then_some(c.character_id)
                    })
                })
                .collect()
        })
    };
    in_space_chars.sort_unstable();
    in_space_chars.dedup();
    if !in_space_chars.is_empty() {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if cn.rebase_generation_by_system.get(&solar_system_id).copied() == Some(rebase_gen) {
            for &char_id in &in_space_chars {
                cn.char_rebased_system_gen
                    .insert(char_id, (solar_system_id, rebase_gen));
            }
        }
    }
    // parity: notify:DoSimClockRebase
    for &char_id in &in_space_chars {
        ctx.emit_typed_with_id_type(
            NotificationTarget::Character(char_id),
            "solarsystemid2",
            crate::router::notify_registry::DoSimClockRebase {
                times: (
                    eve_db::clock::SimFileTime::from_ticks(old_sim_ft),
                    eve_db::clock::SimFileTime::from_ticks(new_sim_ft),
                ),
            },
        );
    }
    reemit_active_crimewatch_timers_on_tidi_change(
        ctx,
        &in_space_chars,
        ctx.now_unix(),
    );
}

fn emit_sim_clock_rebase(ctx: &ServerContext, solar_system_id: SolarSystemId, old_factor: f64, new_factor: f64) {
    let now_wall_ft = ctx.now_machonet_wallclock_filetime_ticks();
    let (old_sim_ft, new_sim_ft, rebase_gen) = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        // Issue #1149: V24 client `DoSimClockRebase((oldSimTime, newSimTime))` adds
        // `newSimTime - oldSimTime` directly to `session.nextSessionChange`, `godma`, and
        // `michelle` timestamps while client `blue.os.GetSimTime()` runs at 1.0x wallclock
        // (`now_wall_ft`). Sending `(anchor_sim_ft, anchor_sim_ft + dilated_elapsed_ft)` sent a
        // positive `+dilated_elapsed_ft` delta that pushed `session.nextSessionChange` minutes or
        // hours into the future and blocked `Board Ship` (`_MakeShipActive`). Instead, align
        // `oldSimTime` with the 1.0x advance (`anchor_sim_ft + elapsed_wall_ft`) and `newSimTime`
        // with dilated progress (`anchor_sim_ft + dilated_elapsed_ft`) so `delta <= 0`.
        let (old_ft, new_ft) = if let Some(&(anchor_wall_ft, anchor_sim_ft, prev_factor)) =
            cn.sim_clock_anchoring.get(&solar_system_id)
        {
            let elapsed_wall_ft = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
            let factor = prev_factor.clamp(0.10, 1.0);
            let dilated_elapsed_ft =
                (((elapsed_wall_ft as f64) * factor).round() as i64).min(elapsed_wall_ft);
            (
                anchor_sim_ft.saturating_add(elapsed_wall_ft),
                anchor_sim_ft.saturating_add(dilated_elapsed_ft),
            )
        } else {
            (now_wall_ft, now_wall_ft)
        };
        let clamped_new = new_factor.clamp(0.10, 1.0);
        cn.sim_clock_anchoring
            .insert(solar_system_id, (now_wall_ft, new_ft, clamped_new));
        let delta = crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA;
        if clamped_new < 1.0 - delta || old_factor < 1.0 - delta {
            cn.tidi_history_systems.insert(solar_system_id);
        }
        let gen = cn.rebase_generation_by_system.entry(solar_system_id).or_insert(0);
        *gen = gen.saturating_add(1);
        let committed_gen = *gen;
        let prev_act = cn
            .last_sim_activation_ft_by_system
            .get(&solar_system_id)
            .copied()
            .unwrap_or(0);
        cn.last_sim_activation_ft_by_system
            .insert(solar_system_id, new_ft.max(prev_act));
        (old_ft, new_ft, committed_gen)
    };
    broadcast_sim_clock_rebase_to_space_chars(
        ctx,
        solar_system_id,
        old_sim_ft,
        new_sim_ft,
        rebase_gen,
    );
}

/// Emits `DoSimClockRebase((oldSimTime, newSimTime))` **once** directly to `char_id` on login
/// or jump into a dilated (`< 1.0`), lagged (`lateness > 20 ms`), or anchored solar system (`#1081`).
/// Never fires on `beyonce` bind or normal ticks, and deduplicates per `(char_id, solar_system_id, rebase_gen)`.
pub fn emit_sim_clock_rebase_on_entry_if_needed(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: SolarSystemId,
) -> bool {
    if char_id <= 0 {
        return false;
    }
    let factor = get_system_tidi_factor(ctx, solar_system_id);
    let now_wall_ft = ctx.now_machonet_wallclock_filetime_ticks();
    let payload_opt = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let is_lagged = cn
            .system_tidi_autoscalers
            .get(&solar_system_id)
            .is_some_and(|a| {
                a.last_lateness_ms > crate::system_actor::tidi_autoscaler::TIDI_ENGAGE_LATENESS_MS
                    || a.pending_transition.is_some()
            });
        let has_anchor = cn.sim_clock_anchoring.contains_key(&solar_system_id);
        let is_dilated = factor < 1.0 - crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA;
        if !is_dilated && !is_lagged && !has_anchor {
            if cn
                .char_rebased_system_gen
                .get(&char_id)
                .is_some_and(|&(prev_sys, _)| prev_sys != solar_system_id)
            {
                cn.char_rebased_system_gen.remove(&char_id);
            }
            return false;
        }
        let gen = *cn.rebase_generation_by_system.entry(solar_system_id).or_insert(1);
        if cn.char_rebased_system_gen.get(&char_id).copied() == Some((solar_system_id, gen)) {
            return false;
        }
        let (old_ft, new_ft) = if let Some(&(anchor_wall_ft, anchor_sim_ft, cur_factor)) =
            cn.sim_clock_anchoring.get(&solar_system_id)
        {
            let elapsed_wall_ft = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
            let dilated_elapsed_ft =
                ((elapsed_wall_ft as f64) * cur_factor.clamp(0.10, 1.0)).round() as i64;
            (now_wall_ft, anchor_sim_ft.saturating_add(dilated_elapsed_ft))
        } else {
            let seed_elapsed = (10_000_000.0 * factor.clamp(0.10, 1.0)).round() as i64;
            let seeded = (now_wall_ft.saturating_sub(seed_elapsed), now_wall_ft);
            cn.sim_clock_anchoring
                .insert(solar_system_id, (now_wall_ft, seeded.1, factor.clamp(0.10, 1.0)));
            seeded
        };
        if is_dilated || is_lagged {
            cn.tidi_history_systems.insert(solar_system_id);
        }
        let prev_act = cn
            .last_sim_activation_ft_by_system
            .get(&solar_system_id)
            .copied()
            .unwrap_or(0);
        cn.last_sim_activation_ft_by_system
            .insert(solar_system_id, new_ft.max(prev_act));
        cn.char_rebased_system_gen
            .insert(char_id, (solar_system_id, gen));
        Some((old_ft, new_ft))
    };
    let Some((old_sim_ft, new_sim_ft)) = payload_opt else {
        return false;
    };
    // parity: notify:DoSimClockRebase
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::DoSimClockRebase {
            times: (
                eve_db::clock::SimFileTime::from_ticks(old_sim_ft),
                eve_db::clock::SimFileTime::from_ticks(new_sim_ft),
            ),
        },
    );
    reemit_active_crimewatch_timers_on_tidi_change(
        ctx,
        &[char_id],
        ctx.now_unix(),
    );
    true
}

/// Preserves and advances a character's continuous jump clock across TiDi transitions and emits
/// `DoSimClockRebase((oldSimTime, newSimTime))` to `char_id` when jumping into a dilated system
/// or across differing TiDi factors (`#1080`), while synchronizing `#1081` entry-rebase deduplication.
pub fn sync_jump_clock_and_emit_rebase_if_needed(
    ctx: &ServerContext,
    char_id: i64,
    from_sys: SolarSystemId,
    to_sys: SolarSystemId,
    from_tidi: f64,
    to_tidi: f64,
) -> Option<(i64, i64)> {
    let now_wall_ft = ctx.now_machonet_wallclock_filetime_ticks();
    let old_factor = if from_tidi.is_finite() { from_tidi.clamp(0.10, 1.0) } else { 1.0 };
    let new_factor = if to_tidi.is_finite() { to_tidi.clamp(0.10, 1.0) } else { 1.0 };
    let delta = crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA;
    let (should_emit, old_sim_ft, dest_sim_ft) = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let from_anchor = cn.sim_clock_anchoring.get(&from_sys).copied();
        let jump_anchor = cn
            .character_jump_clocks
            .get(&char_id)
            .copied()
            .and_then(|(stored_sys, wall_ft, sim_ft, factor)| {
                (stored_sys == from_sys).then_some((wall_ft, sim_ft, factor))
            });
        let cur_sim_ft = if let Some(anchor) = from_anchor.or(jump_anchor) {
            project_anchored_sim_ft(anchor, now_wall_ft)
        } else {
            now_wall_ft
        };

        let to_anchor = cn.sim_clock_anchoring.get(&to_sys).copied();
        let target_sim_ft = if let Some(anchor) = to_anchor {
            project_anchored_sim_ft(anchor, now_wall_ft)
        } else {
            now_wall_ft
        };

        let emit = new_factor < 1.0
            || (old_factor - new_factor).abs() > 1e-6
            || ((from_anchor.is_some() || to_anchor.is_some())
                && (target_sim_ft - cur_sim_ft).abs() >= eve_db::clock::FILETIME_TICKS_PER_MS);

        cn.character_jump_clocks
            .insert(char_id, (to_sys, now_wall_ft, target_sim_ft, new_factor));
        if new_factor < 1.0 - delta {
            cn.sim_clock_anchoring
                .entry(to_sys)
                .or_insert((now_wall_ft, target_sim_ft, new_factor));
            cn.tidi_history_systems.insert(to_sys);
        }
        let from_rebased = from_anchor.is_none()
            || (target_sim_ft - now_wall_ft).abs() < eve_db::clock::FILETIME_TICKS_PER_MS
            || {
                let from_gen = cn
                    .rebase_generation_by_system
                    .get(&from_sys)
                    .copied()
                    .unwrap_or(1);
                cn.char_rebased_system_gen.get(&char_id).copied() == Some((from_sys, from_gen))
            };
        if emit || (to_anchor.is_some() && from_rebased) {
            let gen = *cn.rebase_generation_by_system.entry(to_sys).or_insert(1);
            cn.char_rebased_system_gen.insert(char_id, (to_sys, gen));
            if emit {
                let prev_act = cn
                    .last_sim_activation_ft_by_system
                    .get(&to_sys)
                    .copied()
                    .unwrap_or(0);
                if prev_act < target_sim_ft {
                    cn.last_sim_activation_ft_by_system
                        .insert(to_sys, target_sim_ft);
                }
            }
        } else if cn
            .char_rebased_system_gen
            .get(&char_id)
            .is_some_and(|&(prev_sys, _)| prev_sys != to_sys)
        {
            cn.char_rebased_system_gen.remove(&char_id);
        }
        (emit, cur_sim_ft, target_sim_ft)
    };
    if should_emit {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            crate::router::notify_registry::DoSimClockRebase {
                times: (
                    eve_db::clock::SimFileTime::from_ticks(old_sim_ft),
                    eve_db::clock::SimFileTime::from_ticks(dest_sim_ft),
                ),
            },
        );
        reemit_active_crimewatch_timers_on_tidi_change(
            ctx,
            &[char_id],
            ctx.now_unix(),
        );
        Some((old_sim_ft, dest_sim_ft))
    } else {
        None
    }
}

/// Synchronizes `sim_clock_anchoring`, `tidi_history_systems`, `manual_tidi_overrides`,
/// `system_tidi_autoscalers`, and `SystemHandle` for `anchor_system_sim_clock_with_offset_ms` (`#1196`)
/// without holding `cluster_nodes` across `self.systems` (`RANK_SERVICE_STATE 35 -> RANK_SYSTEM_REGISTRY 10`),
/// resets stale activation clamps on explicit re-anchoring, and rebases any already-in-space pilots
/// using the true pre-anchor simulation clock delta.
pub(crate) fn sync_anchored_system_tidi(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    target_factor: f64,
    anchor_wall_ft: i64,
    anchor_sim_ft: i64,
) {
    let clamped_tidi = if target_factor.is_finite() {
        target_factor.clamp(0.10, 1.0)
    } else {
        1.0
    };
    let delta = crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA;
    let has_tidi_override = (clamped_tidi - 1.0).abs() >= delta;
    // Acquire rank-10 system handle lookup BEFORE taking rank-35 `cluster_nodes.write()`.
    let existing_handle = ctx.systems.get_handle(solar_system_id);
    let prev_handle_tidi = existing_handle.as_ref().map(|h| h.tidi_factor());
    let now_secs = ctx.now_unix() as f64;
    let now_wall_ft = ctx.now_machonet_wallclock_filetime_ticks();

    let (prev_sim_ft, prev_effective_factor, had_override, will_emit, rebase_gen) = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let (prev_sim, prev_anchor_factor) = if let Some(&prev_anchor) =
            cn.sim_clock_anchoring.get(&solar_system_id)
        {
            (
                project_anchored_sim_ft(prev_anchor, now_wall_ft),
                prev_anchor.2.clamp(0.10, 1.0),
            )
        } else {
            (anchor_wall_ft, 1.0)
        };
        let had_ov = cn.manual_tidi_overrides.contains_key(&solar_system_id)
            || prev_handle_tidi.is_some_and(|f| (f - 1.0).abs() >= delta);
        let prev_eff = prev_handle_tidi
            .or_else(|| cn.manual_tidi_overrides.get(&solar_system_id).copied())
            .unwrap_or(prev_anchor_factor)
            .clamp(0.10, 1.0);
        let old_handle_factor = prev_handle_tidi.unwrap_or(prev_eff);
        let emit_rebase = if has_tidi_override {
            (clamped_tidi - prev_eff).abs() >= delta
                || (clamped_tidi - old_handle_factor).abs() >= delta
                || anchor_sim_ft != prev_sim
        } else if had_ov {
            (1.0 - old_handle_factor).abs() >= delta || anchor_sim_ft != prev_sim
        } else {
            anchor_sim_ft != prev_sim
        };

        cn.sim_clock_anchoring
            .insert(solar_system_id, (anchor_wall_ft, anchor_sim_ft, clamped_tidi));
        let gen = cn.rebase_generation_by_system.entry(solar_system_id).or_insert(0);
        if emit_rebase {
            *gen = gen.saturating_add(1);
        } else {
            *gen = (*gen).max(1);
        }
        let committed_gen = *gen;
        cn.last_sim_activation_ft_by_system
            .insert(solar_system_id, anchor_sim_ft);

        if has_tidi_override {
            cn.tidi_history_systems.insert(solar_system_id);
            cn.manual_tidi_overrides.insert(solar_system_id, clamped_tidi);
            let autoscaler_enabled = cn.latency_auto_tidi_enabled;
            let autoscaler = cn
                .system_tidi_autoscalers
                .entry(solar_system_id)
                .or_insert_with(|| {
                    crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
                        solar_system_id,
                        autoscaler_enabled,
                    )
                });
            autoscaler.pin_manual(now_secs, clamped_tidi);
        } else if had_ov {
            cn.manual_tidi_overrides.remove(&solar_system_id);
            let autoscaler_enabled = cn.latency_auto_tidi_enabled;
            let autoscaler = cn
                .system_tidi_autoscalers
                .entry(solar_system_id)
                .or_insert_with(|| {
                    crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
                        solar_system_id,
                        autoscaler_enabled,
                    )
                });
            autoscaler.clear_manual(now_secs);
        }
        (prev_sim, prev_eff, had_ov, emit_rebase, committed_gen)
    };

    if has_tidi_override {
        // Update an already-live SystemHandle if spawned; otherwise `manual_tidi_overrides` and the
        // persisted owner note initialize `initial_tidi` on lazy system activation (`#1542`).
        let _ = existing_handle
            .map(|h| h.set_tidi_factor_raw(clamped_tidi))
            .unwrap_or(prev_effective_factor);
        persist_system_tidi_note(ctx, solar_system_id, clamped_tidi);
    } else if had_override {
        persist_system_tidi_note(ctx, solar_system_id, 1.0);
        let _ = existing_handle
            .map(|h| h.set_tidi_factor_raw(1.0))
            .unwrap_or(prev_effective_factor);
    }
    if will_emit {
        broadcast_sim_clock_rebase_to_space_chars(
            ctx,
            solar_system_id,
            prev_sim_ft,
            anchor_sim_ft,
            rebase_gen,
        );
    }
}

fn persist_system_tidi_note(ctx: &ServerContext, solar_system_id: SolarSystemId, factor: f64) {
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let nid = -(7_500_000_000_000_i64.saturating_add(solar_system_id as i64));
        save_json_note(
            snap,
            nid,
            -75,
            solar_system_id as i64,
            format!("tidi:{solar_system_id}"),
            &factor,
            now,
        );
    });
}

/// Sets an explicit Time Dilation factor (`0.10..=1.0`) for `solar_system_id`, updates the live
/// `SystemActor` simulation tick scaler, and broadcasts `DoSimClockRebase((oldSimTime, newSimTime))`
/// to sessions in that solar system (`feat:serverops.time-dilation`, `notify:DoSimClockRebase`).
pub fn set_system_tidi_factor(ctx: &ServerContext, solar_system_id: u32, requested_factor: f64) -> f64 {
    let factor = if requested_factor.is_finite() {
        requested_factor.clamp(0.10, 1.0)
    } else {
        1.0
    };
    let prev_effective_factor = get_system_tidi_factor(ctx, solar_system_id);
    // Acquire rank-10 handle lookup BEFORE rank-35 `cluster_nodes.write()` (matches `clear_manual_system_tidi_override`).
    let existing_handle = ctx.systems.get_handle(solar_system_id);
    let now_secs = ctx.now_unix() as f64;
    {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        cn.manual_tidi_overrides.insert(solar_system_id, factor);
        let autoscaler_enabled = cn.latency_auto_tidi_enabled;
        let autoscaler = cn
            .system_tidi_autoscalers
            .entry(solar_system_id)
            .or_insert_with(|| {
                crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
                    solar_system_id,
                    autoscaler_enabled,
                )
            });
        autoscaler.pin_manual(now_secs, factor);
    }
    // Update an already-live SystemHandle if present (re-fetching after releasing `cluster_nodes.write()`
    // with zero locks held so concurrent cold->live wakes cannot miss the update); cold systems inherit
    // `manual_tidi_overrides` and persisted TiDi notes when later woken without forcing activation here.
    let live_handle = existing_handle.or_else(|| ctx.systems.get_handle(solar_system_id));
    let old_factor = live_handle
        .as_ref()
        .map(|h| h.set_tidi_factor_raw(factor))
        .unwrap_or(prev_effective_factor);
    persist_system_tidi_note(ctx, solar_system_id, factor);
    if (factor - prev_effective_factor).abs()
        >= crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA
        || (factor - old_factor).abs()
            >= crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA
    {
        emit_sim_clock_rebase(ctx, solar_system_id, old_factor, factor);
    }
    factor
}

/// Clears any manual Time Dilation override on `solar_system_id`, cancels pending autoscaler
/// transitions, and forces factor `1.0` deterministically (`#1081`). Skips rebase if already `1.0`.
pub fn clear_manual_system_tidi_override(ctx: &ServerContext, solar_system_id: u32) -> f64 {
    let now_secs = ctx.now_unix() as f64;
    // Acquire rank-10 handle lookup BEFORE rank-35 `cluster_nodes.write()` (matches `sync_anchored_system_tidi`).
    let existing_handle = ctx.systems.get_handle(solar_system_id);
    let (prev_override, prev_anchor_factor) = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let prev_ov = cn.manual_tidi_overrides.remove(&solar_system_id);
        let prev_anchor = cn.sim_clock_anchoring.get(&solar_system_id).map(|a| a.2);
        let autoscaler_enabled = cn.latency_auto_tidi_enabled;
        let autoscaler = cn
            .system_tidi_autoscalers
            .entry(solar_system_id)
            .or_insert_with(|| {
                crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
                    solar_system_id,
                    autoscaler_enabled,
                )
            });
        autoscaler.clear_manual(now_secs);
        (prev_ov, prev_anchor)
    };
    persist_system_tidi_note(ctx, solar_system_id, 1.0);
    let delta = crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA;
    if let Some(handle) = existing_handle {
        let old_factor = handle.set_tidi_factor_raw(1.0);
        let prev_factor = prev_override.or(prev_anchor_factor).unwrap_or(old_factor);
        if (1.0 - old_factor).abs() >= delta || (1.0 - prev_factor).abs() >= delta {
            emit_sim_clock_rebase(ctx, solar_system_id, prev_factor, 1.0);
        }
    } else {
        let prev_factor = prev_anchor_factor.or(prev_override).unwrap_or(1.0);
        if (1.0 - prev_factor).abs() >= delta {
            emit_sim_clock_rebase(ctx, solar_system_id, prev_factor, 1.0);
        }
    }
    1.0
}

/// Applies an autoscaler-driven TiDi change for `solar_system_id` without setting a manual pin,
/// emitting `DoSimClockRebase` **once** only if the factor actually changed (`#1081`).
pub(super) fn apply_system_tidi_from_autoscaler(
    ctx: &ServerContext,
    solar_system_id: u32,
    new_factor: f64,
) -> f64 {
    let factor = crate::system_actor::tidi_autoscaler::clamp_tidi_factor(new_factor);
    let Some(handle) = ctx.systems.get_handle(solar_system_id) else {
        return factor;
    };
    let old_factor = handle.set_tidi_factor_raw(factor);
    if (factor - old_factor).abs() >= crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA {
        tracing::info!(
            solar_system_id,
            old_factor,
            new_factor = factor,
            "Auto-TiDi factor changed for solar system"
        );
        emit_sim_clock_rebase(ctx, solar_system_id, old_factor, factor);
    }
    factor
}

/// Feeds a 1-second control-window tick lateness sample (plus optional `#1077` `[PacketPerf]` latency)
/// into the per-system TiDi autoscaler, schedules any synchronized advance-notice switch, and applies
/// due transitions at their stamp boundary (`#1081`).
pub fn evaluate_system_tidi_autoscaler_window(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    lateness_ms: f64,
    packet_perf_latency_ms: Option<f64>,
    now_secs: f64,
    current_stamp: u64,
) -> crate::system_actor::tidi_autoscaler::SystemTidiSnapshot {
    let (outcome, snap) = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let enabled = cn.latency_auto_tidi_enabled;
        let autoscaler = cn
            .system_tidi_autoscalers
            .entry(solar_system_id)
            .or_insert_with(|| {
                crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
                    solar_system_id,
                    enabled,
                )
            });
        autoscaler.enabled = enabled;
        let out = autoscaler.observe_window(
            now_secs,
            current_stamp,
            lateness_ms,
            packet_perf_latency_ms,
        );
        (out, autoscaler.snapshot())
    };
    if let Some(applied) = outcome.applied {
        apply_system_tidi_from_autoscaler(ctx, solar_system_id, applied.new_factor);
    }
    snap
}

/// Records `#1077` `[PacketPerf]` / RPC latency telemetry into the per-system autoscaler decision log
/// without requiring cross-track edits to `ops_metrics.rs` or `flight_recorder.rs` (`#1081`).
pub fn record_packet_perf_latency_sample(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    latency_ms: f64,
) {
    let now_secs = ctx.now_unix() as f64;
    let mut cn = ctx
        .systems
        .cluster_nodes
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let enabled = cn.latency_auto_tidi_enabled;
    let autoscaler = cn
        .system_tidi_autoscalers
        .entry(solar_system_id)
        .or_insert_with(|| {
            crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
                solar_system_id,
                enabled,
            )
        });
    autoscaler.record_packet_perf_latency(now_secs, latency_ms);
}

/// Schedules a synchronized TiDi switch with `advance_notice_secs` (~2 s) applied at a Destiny
/// stamp boundary. Systems already at `target_factor` are skipped cleanly (`#1081`).
pub fn schedule_system_tidi_switch(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    target_factor: f64,
    reason: &str,
    now_secs: f64,
    current_stamp: u64,
    advance_notice_secs: f64,
) -> Option<crate::system_actor::tidi_autoscaler::PendingTidiTransition> {
    let mut cn = ctx
        .systems
        .cluster_nodes
        .write()
        .unwrap_or_else(|e| e.into_inner());
    let enabled = cn.latency_auto_tidi_enabled;
    let autoscaler = cn
        .system_tidi_autoscalers
        .entry(solar_system_id)
        .or_insert_with(|| {
            crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
                solar_system_id,
                enabled,
            )
        });
    autoscaler.schedule_transition(
        now_secs,
        current_stamp,
        target_factor,
        reason,
        advance_notice_secs,
    )
}

/// Polls and applies a pending synchronized TiDi switch once `now_secs >= apply_at_secs` and
/// `current_stamp >= target_stamp` (`#1081`).
pub fn poll_pending_system_tidi_switch(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    now_secs: f64,
    current_stamp: u64,
) -> Option<crate::system_actor::tidi_autoscaler::AppliedTidiTransition> {
    let applied = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let autoscaler = cn.system_tidi_autoscalers.get_mut(&solar_system_id)?;
        autoscaler.poll_due_transition(now_secs, current_stamp)
    };
    if let Some(ref app) = applied {
        apply_system_tidi_from_autoscaler(ctx, solar_system_id, app.new_factor);
    }
    applied
}

/// Returns a full observability snapshot for `solar_system_id`'s TiDi state (`#1081`).
pub fn get_system_tidi_snapshot(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
) -> crate::system_actor::tidi_autoscaler::SystemTidiSnapshot {
    let live_factor = get_system_tidi_factor(ctx, solar_system_id);
    let cn = ctx
        .systems
        .cluster_nodes
        .read()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(autoscaler) = cn.system_tidi_autoscalers.get(&solar_system_id) {
        let mut snap = autoscaler.snapshot();
        snap.factor = live_factor;
        snap.enabled = cn.latency_auto_tidi_enabled;
        snap
    } else {
        let mut base = crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler::new(
            solar_system_id,
            cn.latency_auto_tidi_enabled,
        );
        base.current_factor = live_factor;
        base.pinned_factor = cn.manual_tidi_overrides.get(&solar_system_id).copied();
        if base.pinned_factor.is_some() {
            base.last_reason = crate::system_actor::tidi_autoscaler::TidiTransitionReason::ManualPin
                .as_str()
                .to_string();
        }
        base.snapshot()
    }
}

/// Returns cluster-wide TiDi autoscaler snapshots across all tracked systems (`#1081`).
pub fn get_cluster_tidi_snapshot(
    ctx: &ServerContext,
) -> crate::system_actor::tidi_autoscaler::ClusterTidiSnapshot {
    let mut sys_ids: Vec<SolarSystemId> = ctx
        .systems
        .active_system_handles()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    {
        let cn = ctx
            .systems
            .cluster_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        for &id in cn.system_tidi_autoscalers.keys() {
            if !sys_ids.contains(&id) {
                sys_ids.push(id);
            }
        }
    }
    sys_ids.sort_unstable();
    let (autoscaler_enabled, node_load_auto_tidi_enabled) = {
        let cn = ctx
            .systems
            .cluster_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        (cn.latency_auto_tidi_enabled, cn.auto_tidi_enabled)
    };
    let systems = sys_ids
        .into_iter()
        .map(|sid| get_system_tidi_snapshot(ctx, sid))
        .collect();
    crate::system_actor::tidi_autoscaler::ClusterTidiSnapshot {
        autoscaler_enabled,
        node_load_auto_tidi_enabled,
        systems,
    }
}

/// Formats a structured `PyRep::KeyVal` payload for `/tidi status` (`#1081`).
pub fn system_tidi_status_pyrep(ctx: &ServerContext, solar_system_id: SolarSystemId) -> PyRep {
    let snap = get_system_tidi_snapshot(ctx, solar_system_id);
    let pending_rep = match &snap.pending_transition {
        Some(p) => PyRep::keyval([
            ("fromFactor", PyRep::Real(p.from_factor)),
            ("toFactor", PyRep::Real(p.to_factor)),
            ("reason", PyRep::String(p.reason.clone())),
            ("announcedAtSecs", PyRep::Real(p.announced_at_secs)),
            ("applyAtSecs", PyRep::Real(p.apply_at_secs)),
            ("targetStamp", PyRep::Integer(p.target_stamp as i64)),
            ("latenessMs", PyRep::Real(p.lateness_ms)),
        ]),
        None => PyRep::None,
    };
    let summary = format!(
        "sys={} factor={:.2} lateness={:.1}ms reason={} pending={} auto={} pinned={}",
        snap.solar_system_id,
        snap.factor,
        snap.lateness_ms,
        snap.reason,
        snap.pending_transition
            .as_ref()
            .map(|p| format!("{:.2}@{:.1}s", p.to_factor, p.apply_at_secs))
            .unwrap_or_else(|| "none".to_string()),
        snap.enabled,
        snap.pinned,
    );
    PyRep::keyval([
        ("solarSystemID", PyRep::Integer(snap.solar_system_id as i64)),
        ("factor", PyRep::Real(snap.factor)),
        ("latenessMs", PyRep::Real(snap.lateness_ms)),
        (
            "packetPerfLatencyMs",
            snap.packet_perf_latency_ms.map(PyRep::Real).unwrap_or(PyRep::None),
        ),
        ("reason", PyRep::String(snap.reason)),
        ("pendingTransition", pending_rep),
        ("enabled", PyRep::Bool(snap.enabled)),
        ("pinned", PyRep::Bool(snap.pinned)),
        (
            "consecutiveLowLoadWindows",
            PyRep::Integer(snap.consecutive_low_load_windows as i64),
        ),
        ("summary", PyRep::String(summary)),
    ])
}

/// Reads the live Time Dilation factor (`0.10..=1.0`, default `1.0`) for `solar_system_id`.
pub fn get_system_tidi_factor(ctx: &ServerContext, solar_system_id: u32) -> f64 {
    if let Some((_, h)) = ctx
        .systems
        .active_system_handles()
        .into_iter()
        .find(|(id, _)| *id == solar_system_id)
    {
        return h.tidi_factor();
    }
    if let Some(m) = ctx
        .systems
        .cluster_nodes
        .read()
        .ok()
        .and_then(|cn| cn.manual_tidi_overrides.get(&solar_system_id).copied())
    {
        return m.clamp(0.10, 1.0);
    }
    ctx.db.with_snapshot(|snap| {
        let nid = -(7_500_000_000_000_i64.saturating_add(solar_system_id as i64));
        snap.owner_notes
            .get(&nid)
            .and_then(|n| serde_json::from_str::<f64>(&n.note).ok())
            .unwrap_or(1.0)
            .clamp(0.10, 1.0)
    })
}

/// Enables or disables automatic Time Dilation (`auto_tidi_enabled` for node-load TiDi and
/// `latency_auto_tidi_enabled` for the `#1081` latency autoscaler). Disabling via `/autotidi off`
/// clears pending latency transitions cleanly.
pub fn set_auto_cluster_tidi_enabled(ctx: &ServerContext, enabled: bool) {
    let mut cn = ctx
        .systems
        .cluster_nodes
        .write()
        .unwrap_or_else(|e| e.into_inner());
    cn.auto_tidi_enabled = enabled;
    cn.latency_auto_tidi_enabled = enabled;
    for a in cn.system_tidi_autoscalers.values_mut() {
        a.set_enabled(enabled);
    }
}

/// Enables or disables only the per-system latency TiDi autoscaler (`#1081`, default `true`).
pub fn set_latency_auto_tidi_enabled(ctx: &ServerContext, enabled: bool) {
    let mut cn = ctx
        .systems
        .cluster_nodes
        .write()
        .unwrap_or_else(|e| e.into_inner());
    cn.latency_auto_tidi_enabled = enabled;
    for a in cn.system_tidi_autoscalers.values_mut() {
        a.set_enabled(enabled);
    }
}

/// Returns whether the per-system latency TiDi autoscaler is enabled (`true` by default).
pub fn is_latency_auto_tidi_enabled(ctx: &ServerContext) -> bool {
    ctx.systems
        .cluster_nodes
        .read()
        .map(|cn| cn.latency_auto_tidi_enabled)
        .unwrap_or(true)
}

/// Returns whether automatic background load-induced Time Dilation is enabled.
pub fn is_auto_cluster_tidi_enabled(ctx: &ServerContext) -> bool {
    ctx.systems
        .cluster_nodes
        .read()
        .map(|cn| cn.auto_tidi_enabled)
        .unwrap_or(false)
}

/// Configures the per-worker-node active load threshold above which automatic Time Dilation engages.
pub fn set_cluster_node_load_threshold(ctx: &ServerContext, threshold: usize) {
    let mut cn = ctx
        .systems
        .cluster_nodes
        .write()
        .unwrap_or_else(|e| e.into_inner());
    cn.node_load_tidi_threshold = threshold.max(1);
}

/// DERIVED: Computes Time Dilation factor (`0.10..=1.0`) from aggregate worker-node load units.
pub fn compute_tidi_from_node_load(load_units: usize, threshold: usize) -> f64 {
    let cap = threshold.max(1) as f64;
    if (load_units as f64) <= cap {
        1.0
    } else {
        (((cap / (load_units as f64)).clamp(0.10, 1.0)) * 100.0).round() / 100.0
    }
}

/// Resolves the worker node currently hosting `solar_system_id` (`feat:serverops.node-balancing`).
pub fn get_system_worker_node(ctx: &ServerContext, solar_system_id: u32) -> u32 {
    let cn = ctx
        .systems
        .cluster_nodes
        .read()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(&override_node) = cn.system_node_overrides.get(&solar_system_id) {
        return override_node;
    }
    if let Some(persisted) = ctx.db.with_snapshot(|snap| {
        let nid = -(7_600_000_000_000_i64.saturating_add(solar_system_id as i64));
        snap.owner_notes
            .get(&nid)
            .and_then(|n| serde_json::from_str::<u32>(&n.note).ok())
    }) {
        if cn.reinforced_nodes.get(&persisted).copied().unwrap_or(solar_system_id) == solar_system_id {
            return persisted;
        }
    }
    let candidate = default_constellation_worker_node(ctx, solar_system_id, &cn.worker_nodes);
    if cn.reinforced_nodes.get(&candidate).is_some_and(|&owner| owner != solar_system_id) {
        cn.worker_nodes
            .iter()
            .copied()
            .find(|n| !cn.reinforced_nodes.contains_key(n))
            .unwrap_or(1)
    } else {
        candidate
    }
}

/// Computes the aggregate live simulation load across all active solar systems hosted on `node_id`.
pub fn get_worker_node_load(ctx: &ServerContext, node_id: u32) -> usize {
    ctx.systems
        .active_system_handles()
        .into_iter()
        .filter(|(sys_id, _)| get_system_worker_node(ctx, *sys_id) == node_id)
        .map(|(_, h)| h.active_entity_and_cycle_load())
        .sum()
}

/// Recomputes load-induced Time Dilation across all active worker nodes, updating each hosted
/// `SystemHandle`'s tick rate and emitting `DoSimClockRebase` whenever a system's TiDi changes.
pub fn recompute_cluster_node_tidi(ctx: &ServerContext) -> HashMap<u32, f64> {
    let active = ctx.systems.active_system_handles();
    if active.is_empty() {
        return HashMap::new();
    }
    let (threshold, manual_overrides) = {
        let cn = ctx
            .systems
            .cluster_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        (cn.node_load_tidi_threshold.max(1), cn.manual_tidi_overrides.clone())
    };
    let mut node_loads: HashMap<u32, usize> = HashMap::new();
    let mut sys_nodes: HashMap<u32, u32> = HashMap::new();
    for (sys_id, handle) in &active {
        let node_id = get_system_worker_node(ctx, *sys_id);
        sys_nodes.insert(*sys_id, node_id);
        *node_loads.entry(node_id).or_insert(0) += handle.active_entity_and_cycle_load();
    }

    let mut result = HashMap::with_capacity(active.len());
    for (sys_id, handle) in active {
        let target_factor = if let Some(&manual) = manual_overrides.get(&sys_id) {
            manual.clamp(0.10, 1.0)
        } else {
            let load = node_loads.get(&sys_nodes[&sys_id]).copied().unwrap_or(0);
            compute_tidi_from_node_load(load, threshold)
        };
        let old_factor = handle.tidi_factor();
        if (target_factor - old_factor).abs() >= 0.005 {
            handle.set_tidi_factor_raw(target_factor);
            persist_system_tidi_note(ctx, sys_id, target_factor);
            emit_sim_clock_rebase(ctx, sys_id, old_factor, target_factor);
        }
        result.insert(sys_id, target_factor);
    }
    result
}

/// Assigns or reinforces `solar_system_id` onto an isolated cluster node (`feat:serverops.node-balancing`).
/// When `dedicated_node_id` is `Some(node_id)`, marks `node_id` as a reinforced fleet-fight node
/// dedicated exclusively to `solar_system_id`, migrates any sibling systems off `node_id` onto the
/// least-loaded general worker node, registers the node address in `MachoClusterState`, and recomputes TiDi.
pub fn assign_or_reinforce_system_node(
    ctx: &ServerContext,
    solar_system_id: u32,
    dedicated_node_id: Option<u32>,
) -> u32 {
    let Some(node_id) = dedicated_node_id else {
        return get_system_worker_node(ctx, solar_system_id);
    };
    let now = ctx.now_unix();
    let active_ids: Vec<u32> = ctx
        .systems
        .active_system_handles()
        .into_iter()
        .map(|(id, _)| id)
        .collect();

    let mut migrated_siblings: Vec<(u32, u32)> = Vec::new();
    {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        cn.reinforced_nodes.retain(|_, &mut sid| sid != solar_system_id);
        cn.reinforced_nodes.insert(node_id, solar_system_id);
        cn.system_node_overrides.insert(solar_system_id, node_id);
        if !cn.worker_nodes.contains(&node_id) && node_id <= 16 {
            cn.worker_nodes.push(node_id);
        }
        let non_reinforced: Vec<u32> = cn
            .worker_nodes
            .iter()
            .copied()
            .filter(|n| *n != node_id && !cn.reinforced_nodes.contains_key(n))
            .collect();
        let fallback_pool = if non_reinforced.is_empty() {
            vec![1_u32]
        } else {
            non_reinforced
        };

        for (idx, sib_id) in active_ids.into_iter().filter(|&id| id != solar_system_id).enumerate() {
            let cur_override = cn.system_node_overrides.get(&sib_id).copied();
            let cur_default = default_constellation_worker_node(ctx, sib_id, &cn.worker_nodes);
            if cur_override == Some(node_id) || (cur_override.is_none() && cur_default == node_id) {
                let target_worker = fallback_pool[idx % fallback_pool.len()];
                cn.system_node_overrides.insert(sib_id, target_worker);
                migrated_siblings.push((sib_id, target_worker));
            }
        }
    }

    if let Ok(mut cluster) = ctx.cluster_state.write() {
        let port = 26_000_u32.saturating_add(node_id);
        cluster
            .node_addresses
            .insert(format!("127.0.0.1:{port}"), node_id as i64);
    }

    ctx.db.with_mut_snapshot(|snap| {
        let nid = -(7_600_000_000_000_i64.saturating_add(solar_system_id as i64));
        save_json_note(
            snap,
            nid,
            -76,
            solar_system_id as i64,
            format!("node:{solar_system_id}"),
            &node_id,
            now,
        );
        for &(sib_id, target_worker) in &migrated_siblings {
            let sib_nid = -(7_600_000_000_000_i64.saturating_add(sib_id as i64));
            save_json_note(
                snap,
                sib_nid,
                -76,
                sib_id as i64,
                format!("node:{sib_id}"),
                &target_worker,
                now,
            );
        }
    });

    let _ = recompute_cluster_node_tidi(ctx);
    node_id
}

/// Allocates a dedicated reinforced cluster node for a heavy fleet-fight solar system, isolating
/// its simulation load from neighboring systems in the same constellation (`feat:serverops.node-balancing`).
pub fn reinforce_solar_system_for_fleet_fight(ctx: &ServerContext, solar_system_id: u32) -> u32 {
    let dedicated_id = {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let id = cn.next_dedicated_node_id.max(100);
        cn.next_dedicated_node_id = id + 1;
        id
    };
    assign_or_reinforce_system_node(ctx, solar_system_id, Some(dedicated_id))
}

/// Rebalances multi-system overloaded general worker nodes by migrating secondary active systems
/// onto the least-loaded non-reinforced worker node (`feat:serverops.node-balancing`).
pub fn rebalance_overloaded_worker_nodes(ctx: &ServerContext) -> usize {
    let active = ctx.systems.active_system_handles();
    if active.len() < 2 {
        return 0;
    }
    let (threshold, workers, reinforced) = {
        let cn = ctx
            .systems
            .cluster_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        (
            cn.node_load_tidi_threshold.max(1),
            cn.worker_nodes.clone(),
            cn.reinforced_nodes.clone(),
        )
    };
    let general_workers: Vec<u32> = workers
        .into_iter()
        .filter(|n| !reinforced.contains_key(n))
        .collect();
    if general_workers.len() < 2 {
        return 0;
    }

    let mut per_node_systems: HashMap<u32, Vec<(u32, usize)>> = HashMap::new();
    let mut node_totals: HashMap<u32, usize> = general_workers.iter().map(|&n| (n, 0)).collect();
    for (sys_id, h) in &active {
        let node = get_system_worker_node(ctx, *sys_id);
        if reinforced.contains_key(&node) {
            continue;
        }
        let load = h.active_entity_and_cycle_load();
        *node_totals.entry(node).or_insert(0) += load;
        per_node_systems.entry(node).or_default().push((*sys_id, load));
    }

    let mut migrations: Vec<(u32, u32)> = Vec::new();
    for (&node, systems) in &mut per_node_systems {
        let total = node_totals.get(&node).copied().unwrap_or(0);
        if total <= threshold || systems.len() < 2 {
            continue;
        }
        systems.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        // Keep the heaviest system on `node` and migrate lighter sibling systems onto least-loaded workers
        for &(sib_sys, sib_load) in systems.iter().skip(1) {
            if sib_load == 0 {
                continue;
            }
            if let Some((&best_node, best_load)) = node_totals
                .iter()
                .filter(|(&n, _)| n != node)
                .min_by_key(|(&n, &l)| (l, n))
            {
                if *best_load + sib_load < total {
                    migrations.push((sib_sys, best_node));
                    *node_totals.entry(best_node).or_insert(0) += sib_load;
                    if let Some(cur) = node_totals.get_mut(&node) {
                        *cur = cur.saturating_sub(sib_load);
                    }
                }
            }
        }
    }

    if !migrations.is_empty() {
        let now = ctx.now_unix();
        {
            let mut cn = ctx
                .systems
                .cluster_nodes
                .write()
                .unwrap_or_else(|e| e.into_inner());
            for &(sys_id, dst_node) in &migrations {
                cn.system_node_overrides.insert(sys_id, dst_node);
            }
        }
        ctx.db.with_mut_snapshot(|snap| {
            for &(sys_id, dst_node) in &migrations {
                let nid = -(7_600_000_000_000_i64.saturating_add(sys_id as i64));
                save_json_note(
                    snap,
                    nid,
                    -76,
                    sys_id as i64,
                    format!("node:{sys_id}"),
                    &dst_node,
                    now,
                );
            }
        });
        let _ = recompute_cluster_node_tidi(ctx);
    }
    migrations.len()
}

fn emit_cluster_shutdown_initiated(
    ctx: &ServerContext,
    shutdown_when_unix: u64,
    duration_minutes: i64,
) -> Vec<crate::router::cache_notifications::PendingMachoNotification> {
    // V24 client `OnClusterShutdownInitiated(explanationLabel, when, duration)` takes 3 arguments
    // and requires `when > blue.os.GetWallclockTime()` for `FormatTimeIntervalWritten`.
    // Rebase virtual `now_unix` timestamps into client wallclock `WallFileTime` (`now_unix - unrebased_clock_offset_secs`),
    // matching `machoNet.GetTime` and `SafeLogoffTimer2` when `timeControl.AdvanceClock` has shifted sim time (#1586).
    let effective_when_unix = shutdown_when_unix.max(ctx.now_unix().saturating_add(60));
    let when = ctx.virtual_unix_to_machonet_wall_filetime(effective_when_unix);
    ctx.emit_typed(
        NotificationTarget::All,
        crate::router::notify_registry::OnClusterShutdownInitiated {
            explanation_label: "UI/Shared/ShutdownNotificationTitle".into(),
            when,
            duration: duration_minutes,
        },
    )
}

/// Checks countdown thresholds (`60m`, `15m`, `5m` before daily 11:00 UTC downtime) and broadcasts
/// 3-argument `OnClusterShutdownInitiated(explanationLabel, whenFiletime, durationMinutes)` once per
/// threshold per day (`feat:serverops.downtime`).
pub fn step_downtime_countdown_warnings(ctx: &ServerContext, now_unix: u64) -> Vec<u64> {
    let dt_sec = ctx.systems.downtime_utc_secs_of_day();
    let upcoming_dt_unix = crate::system_actor::next_downtime_unix_secs(now_unix, 86_400, dt_sec);
    let secs_until_dt = upcoming_dt_unix.saturating_sub(now_unix);
    if secs_until_dt == 0 || secs_until_dt > DOWNTIME_WARNING_THRESHOLDS_SECS[0] {
        return Vec::new();
    }
    let dt_day_key = upcoming_dt_unix / 86_400;
    let has_new_warning = ctx.db.with_snapshot(|snap| {
        let st = load_downtime_state(snap);
        let emitted = st.emitted_warnings_by_day.get(&dt_day_key);
        DOWNTIME_WARNING_THRESHOLDS_SECS.iter().any(|&threshold| {
            secs_until_dt <= threshold && !emitted.is_some_and(|e| e.contains(&threshold))
        })
    });
    if !has_new_warning {
        return Vec::new();
    }
    let newly_crossed: Vec<u64> = ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_downtime_state(snap);
        let emitted = st.emitted_warnings_by_day.entry(dt_day_key).or_default();
        let mut fired = Vec::new();
        for &threshold in &DOWNTIME_WARNING_THRESHOLDS_SECS {
            if secs_until_dt <= threshold && !emitted.contains(&threshold) {
                emitted.push(threshold);
                fired.push(threshold);
            }
        }
        if !fired.is_empty() {
            // Keep bounded history
            for _ in 0..st.emitted_warnings_by_day.len().saturating_sub(8) {
                if let Some(&oldest) = st.emitted_warnings_by_day.keys().next() {
                    st.emitted_warnings_by_day.remove(&oldest);
                } else {
                    break;
                }
            }
            save_downtime_state(snap, &st);
        }
        fired
    });

    for _ in &newly_crossed {
        emit_cluster_shutdown_initiated(ctx, upcoming_dt_unix, DOWNTIME_DURATION_MINUTES);
    }
    newly_crossed
}

/// Enables or disables automatic scheduled daily downtime shutdown (`scheduled_downtime_enabled`, default `true`).
pub fn set_scheduled_downtime_enabled(ctx: &ServerContext, enabled: bool) {
    let mut cn = ctx
        .systems
        .cluster_nodes
        .write()
        .unwrap_or_else(|e| e.into_inner());
    cn.scheduled_downtime_enabled = enabled;
}

/// Returns whether automatic scheduled daily downtime shutdown is enabled (`true` by default).
pub fn is_scheduled_downtime_enabled(ctx: &ServerContext) -> bool {
    ctx.systems
        .cluster_nodes
        .read()
        .map(|cn| cn.scheduled_downtime_enabled)
        .unwrap_or(true)
}

/// Returns true if a downtime countdown warning was emitted for the UTC day containing `now_unix`.
pub fn has_downtime_countdown_armed_for_day(ctx: &ServerContext, now_unix: u64) -> bool {
    let day_key = now_unix / 86_400;
    ctx.db.with_snapshot(|snap| {
        load_downtime_state(snap)
            .emitted_warnings_by_day
            .get(&day_key)
            .is_some_and(|v| !v.is_empty())
    })
}

/// Enters active cluster downtime shutdown: emits `OnClusterShutdownInitiated`, marks
/// `shutdown_in_progress = true` (rejecting non-GM `authentication.Login` with `ClusterShuttingDown`),
/// disconnects active non-GM transport sessions, and releases non-GM online session locks (`feat:serverops.downtime`).
pub fn initiate_cluster_downtime_shutdown(ctx: &ServerContext) -> usize {
    let now = ctx.now_unix();
    let shutdown_when = now.saturating_add((DOWNTIME_DURATION_MINUTES.max(1) as u64) * 60);
    let shutdown_notifs =
        emit_cluster_shutdown_initiated(ctx, shutdown_when, DOWNTIME_DURATION_MINUTES);

    if let Ok(mut cluster) = ctx.cluster_state.write() {
        cluster.shutdown_in_progress = true;
        cluster.clients_terminated = true;
        cluster.shutdown_graceful = Some(true);
        cluster.shutdown_reason = Some("DailyClusterDowntime".into());
        cluster.termination_reason = Some("Daily cluster downtime".into());
    }

    let gm_uids: BTreeSet<u64> = ctx.db.with_snapshot(|snap| {
        snap.accounts
            .values()
            .filter(|a| {
            crate::router::ServerContext::has_gm_role_mask(
                a.role,
                crate::router::ServerContext::ROLE_GM_CANONICAL_MASK,
            )
        })
            .map(|a| a.user_id)
            .collect()
    });
    let mut gm_session_ids = BTreeSet::new();
    let mut non_gm_users = BTreeSet::new();
    let mut non_gm_session_ids = BTreeSet::new();
    for (uid, sid) in ctx.db.online_sessions_snapshot() {
        if gm_uids.contains(&uid) {
            gm_session_ids.insert(sid);
        } else {
            non_gm_users.insert(uid);
            non_gm_session_ids.insert(sid);
        }
    }
    let now_unix = ctx.now_unix();
    let mut non_gm_char_ids = BTreeSet::new();
    if let Ok(bound) = ctx.bound_objects.read() {
        for entry in bound.values() {
            if !gm_session_ids.contains(&entry.session_id) && entry.character_id > 0 {
                non_gm_char_ids.insert(entry.character_id);
            }
        }
    }
    ctx.db.with_snapshot(|snap| {
        for (&uid, os) in &snap.sessions {
            if gm_uids.contains(&uid) {
                gm_session_ids.insert(os.session_id);
            } else {
                non_gm_users.insert(uid);
                non_gm_session_ids.insert(os.session_id);
                if let Some(cid) = os.character_id {
                    non_gm_char_ids.insert(cid);
                }
            }
        }
    });

    let closer_sids: Vec<u64> = ctx
        .session_closers
        .read()
        .map(|g| g.keys().copied().collect())
        .unwrap_or_default();

    // Disconnect non-GM live and headless sessions BEFORE purging `snap.sessions` so
    // `disconnect_session` triggers `logoff_character_sync` for headless sessions too (`#851`).
    let mut disconnected = BTreeSet::new();
    for sid in closer_sids {
        if gm_session_ids.contains(&sid) || !disconnected.insert(sid) {
            continue;
        }
        ctx.disconnect_session(sid, "ClusterShutdown", "Daily cluster downtime");
        ctx.release_session_bindings(sid);
        ctx.quasar_gateway.unsubscribe_session(sid);
    }
    for sid in &non_gm_session_ids {
        if !disconnected.insert(*sid) {
            continue;
        }
        ctx.disconnect_session(*sid, "ClusterShutdown", "Daily cluster downtime");
        ctx.release_session_bindings(*sid);
        ctx.quasar_gateway.unsubscribe_session(*sid);
    }

    ctx.db.with_mut_snapshot(|snap| {
        for cid in &non_gm_char_ids {
            pause_milestone_playtime_in_snap(snap, *cid, now_unix);
        }
        snap.sessions.retain(|&uid, _| gm_uids.contains(&uid));
    });
    for uid in non_gm_users {
        let _ = ctx.db.release_online_lock(uid, 0);
    }

    let preserved_shutdown_notifs: Vec<_> = shutdown_notifs
        .into_iter()
        .filter(|n| non_gm_char_ids.contains(&n.recipient_char_id))
        .collect();
    ctx.restore_pending_notifications(preserved_shutdown_notifs);

    disconnected.len()
}

fn clear_cluster_shutdown_flags(ctx: &ServerContext) {
    if let Ok(mut cluster) = ctx.cluster_state.write() {
        cluster.shutdown_in_progress = false;
        cluster.clients_terminated = false;
        cluster.shutdown_reason = None;
        cluster.termination_reason = None;
    }
}

fn apply_cluster_downtime_restart_in_snap(snap: &mut WorldStateSnapshot, now_unix: u64) -> u64 {
    let mut st = load_downtime_state(snap);
    st.cluster_restart_epoch = st.cluster_restart_epoch.saturating_add(1);
    st.last_maintenance_unix = now_unix;
    st.last_shutdown_epoch_day = Some(now_unix / 86_400);
    st.downtime_until_unix = None;
    let epoch = st.cluster_restart_epoch;
    save_downtime_state(snap, &st);
    epoch
}

/// Completes cluster restart following daily downtime maintenance, clearing `shutdown_in_progress`
/// so pilots can authenticate and enter space on the restarted cluster (`feat:serverops.downtime`).
pub fn complete_cluster_downtime_restart(ctx: &ServerContext) -> u64 {
    let now = ctx.now_unix();
    clear_cluster_shutdown_flags(ctx);
    ctx.db
        .with_mut_snapshot(|snap| apply_cluster_downtime_restart_in_snap(snap, now))
}

fn resolve_non_void_system_region(sde: &eve_sde::SdeRegistry, location_id: i64) -> Option<u32> {
    let sys_u32 = u32::try_from(location_id).ok()?;
    if is_solar_system_id(sde, location_id) && !is_void_system(sde, sys_u32) {
        return sde.solar_systems.get(&sys_u32).map(|s| s.region_id);
    }
    None
}

fn resolve_tx_region_id(ctx: &ServerContext, snap: &WorldStateSnapshot, location_id: i64) -> Option<u32> {
    if let Some(station) = ctx.sde.stations.get(&location_id) {
        if station.region_id > 0 {
            return Some(station.region_id);
        }
        return ctx.sde.solar_systems.get(&station.solar_system_id).map(|s| s.region_id);
    }
    if let Some(region_id) = resolve_non_void_system_region(&ctx.sde, location_id) {
        return Some(region_id);
    }
    if let Some(st) = snap.structures.get(&location_id) {
        return ctx
            .sde
            .solar_systems
            .get(&st.solar_system_id)
            .map(|s| s.region_id);
    }
    for sys in ctx.sde.solar_systems.values() {
        if sys.stations.iter().any(|st| st.station_id == location_id) {
            return Some(sys.region_id);
        }
    }
    None
}

fn rollup_24h_market_history(ctx: &ServerContext, snap: &mut WorldStateSnapshot, now: u64) -> i64 {
    let window_start = now.saturating_sub(86_400);
    let date_str = eve_db::snapshot_ext::unix_secs_to_date_string(now);
    // Group fills in (window_start..=now] by (region_id, type_id)
    #[derive(Default)]
    struct DayAgg {
        earliest_ts: u64,
        open_price: f64,
        latest_ts: u64,
        close_price: f64,
        high: f64,
        low: f64,
        total_value: f64,
        total_vol: i64,
        orders: i64,
    }
    let mut aggs: HashMap<(u32, u32), DayAgg> = HashMap::new();
    for tx in snap.market_transactions.values() {
        if tx.quantity <= 0 || tx.date_unix <= window_start || tx.date_unix > now {
            continue;
        }
        let Some(region_id) = resolve_tx_region_id(ctx, snap, tx.location_id) else {
            continue;
        };
        let px = tx.price.to_f64_isk();
        let entry = aggs.entry((region_id, tx.type_id)).or_insert_with(|| DayAgg {
            earliest_ts: tx.date_unix,
            open_price: px,
            latest_ts: tx.date_unix,
            close_price: px,
            high: px,
            low: px,
            total_value: 0.0,
            total_vol: 0,
            orders: 0,
        });
        if tx.date_unix < entry.earliest_ts {
            entry.earliest_ts = tx.date_unix;
            entry.open_price = px;
        }
        if tx.date_unix >= entry.latest_ts {
            entry.latest_ts = tx.date_unix;
            entry.close_price = px;
        }
        if px > entry.high {
            entry.high = px;
        }
        if px < entry.low {
            entry.low = px;
        }
        entry.total_value += px * (tx.quantity as f64);
        entry.total_vol = entry.total_vol.saturating_add(tx.quantity);
        entry.orders = entry.orders.saturating_add(1);
    }

    let count = aggs.len() as i64;
    for ((region_id, type_id), agg) in aggs {
        if agg.total_vol <= 0 {
            continue;
        }
        let avg = ((agg.total_value / (agg.total_vol as f64)) * 100.0).round() / 100.0;
        let rec = MarketHistoryDayRecord {
            date: date_str.clone(),
            average: avg,
            highest: agg.high,
            lowest: agg.low,
            order_count: agg.orders,
            volume: agg.total_vol,
            open_price: Some(agg.open_price),
            close_price: Some(agg.close_price),
        };
        let series = snap.market_history.entry((region_id, type_id)).or_default();
        if let Some(existing) = series.iter_mut().find(|d| d.date == date_str) {
            *existing = rec;
        } else {
            series.push(rec);
            series.sort_by(|a, b| a.date.cmp(&b.date));
            if series.len() > 400 {
                let drop_n = series.len() - 400;
                series.drain(0..drop_n);
            }
        }
    }
    count
}

/// Runs all daily maintenance jobs on the world state without changing cluster shutdown flags (`feat:serverops.daily-jobs`).
pub fn execute_daily_maintenance_jobs(ctx: &ServerContext) -> HashMap<String, i64> {
    let now = ctx.now_unix();
    let seconds_in_day = now % 86_400;
    let dt_sec = ctx.systems.downtime_utc_secs_of_day();
    let is_1100_utc_window =
        seconds_in_day >= dt_sec && seconds_in_day < dt_sec.saturating_add(900);

    let expired_raffles = sweep_expired_raffles(ctx) as i64;
    let auto_paid_bills = process_due_automatic_bills(ctx) as i64;
    prune_offline_fleets_and_channels(ctx);
    let evacuated_abyssal = if is_1100_utc_window {
        crate::services::pve_special_sites::evacuate_abyssal_pockets_for_downtime(ctx)
    } else {
        0
    };
    let (npc_wrecks_cleaned, mission_npcs_respawned) =
        crate::sp6_lifecycle::cleanup_npc_wrecks_and_reset_missions_on_downtime(ctx);
    let daily_goals_reset = ctx.quasar_gateway.progression.daily_goals.reset_daily_goals_on_downtime(now) as i64;
    let wormhole_sites_despawned =
        super::wormhole_pve_escalations::process_wormhole_sites_on_downtime(ctx);

    // 1. Respawn fully depleted SDE ore belts and depleted ice belts in all active solar system actors
    let mut respawned_belt_asteroids = 0_i64;
    for (_, handle) in ctx.systems.active_system_handles() {
        respawned_belt_asteroids += handle.respawn_depleted_belts_on_downtime() as i64;
    }

    let (
        replenished_asteroids,
        expired_order_list,
        expired_contracts,
        sov_decayed,
        rolled_up_market_pairs,
        recomputed_sci_systems,
        mission_declines_reset,
        ess_rolled_over,
        changed_sov_notifications,
    ) = ctx.db.with_mut_snapshot(|snap| {
        let mut ast_count = respawned_belt_asteroids;
        // Replenish persisted `snap.asteroids` for unloaded systems: fully depleted belts (`Asteroids_and_ore.md:69`) + ice (`group_id == 465`)
        let active_sys_set: BTreeSet<u32> = ctx
            .systems
            .active_system_handles()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let mut unloaded_belts: HashMap<(u32, i64), Vec<i64>> = HashMap::new();
        for (&aid, arec) in &snap.asteroids {
            if !active_sys_set.contains(&arec.solar_system_id) && arec.belt_id > 0 {
                unloaded_belts
                    .entry((arec.solar_system_id, arec.belt_id))
                    .or_default()
                    .push(aid);
            }
        }
        let mut aids_to_restore: BTreeSet<i64> = BTreeSet::new();
        let mut restored_unloaded_belts: Vec<i64> = Vec::new();
        for ((_, belt_id), aids) in unloaded_belts {
            let all_empty = aids
                .iter()
                .all(|id| snap.asteroids.get(id).is_some_and(|a| a.quantity <= 0));
            if all_empty {
                aids_to_restore.extend(aids);
                restored_unloaded_belts.push(belt_id);
            }
        }
        for belt_id in restored_unloaded_belts {
            snap.mining_and_ess_state
                .belt_respawn_due_unix
                .remove(&belt_id);
        }
        for (&aid, arec) in &snap.asteroids {
            if !active_sys_set.contains(&arec.solar_system_id) {
                let is_ice = ctx
                    .sde
                    .types
                    .get(&arec.type_id)
                    .is_some_and(|t| t.group_id == 465);
                if is_ice && arec.quantity < arec.initial_quantity {
                    aids_to_restore.insert(aid);
                }
            }
        }
        for aid in aids_to_restore {
            if let Some(arec) = snap.asteroids.get_mut(&aid) {
                if arec.initial_quantity > 0 && arec.quantity < arec.initial_quantity {
                    arec.quantity = arec.initial_quantity;
                    ast_count += 1;
                }
            }
        }

        // Also replenish in-space ore & ice inventory items (`category_id == 25`, including Ice `group_id == 465`)
        for item in snap.items.values_mut() {
            if is_solar_system_id(&ctx.sde, item.location_id)
                && ctx
                    .sde
                    .types
                    .get(&item.type_id)
                    .is_some_and(|t| t.category_id == 25)
            {
                let target_qty = item
                    .dynamic_attributes
                    .get(&1805)
                    .copied()
                    .unwrap_or(25_000.0) as i32;
                if item.quantity < target_qty {
                    item.quantity = target_qty;
                    ast_count += 1;
                }
            }
        }

        // 2. 24h Market History OHLCV Roll-Up
        let rolled_up_market_pairs = rollup_24h_market_history(ctx, snap, now);

        // 3. 28d Industry System Cost Indices Recompute
        let sci_rows = compute_industry_system_cost_indices(&ctx.sde, snap, now);
        let active_sci_count = sci_rows
            .iter()
            .filter(|v| {
                v["cost_indices"].as_array().is_some_and(|arr| {
                    arr.iter().any(|e| {
                        let ci = e["cost_index"]
                            .as_f64()
                            .unwrap_or(BASELINE_SYSTEM_COST_INDEX);
                        (ci - BASELINE_SYSTEM_COST_INDEX).abs() > 1e-9
                    })
                })
            })
            .count() as i64;
        let meta_val = serde_json::json!({
            "recomputed_at_unix": now,
            "total_systems": sci_rows.len(),
            "active_systems": active_sci_count,
        });
        snap.service_state_blobs
            .remove("industry_system_cost_indices_daily");
        let _ = snap
            .kv_mut(eve_db::Ns::IndustrySystemCostIndicesDaily)
            .set_with_unix(0, "", &meta_val, now);

        // 4. Expired Market Orders (Contracts resolved with full client notifications after snapshot unlock)
        let expired_order_list = crate::world_seeder::sweep_expired_orders(snap, now);
        let exp_contracts = 0_i64;

        // 5. Sovereignty Index Decay across military & industrial indices + ADM vulnerability rollover + stale ESS link cleanup
        let mut sov_hubs_by_sys: HashMap<u32, Vec<(i64, u32)>> = HashMap::new();
        for s in snap.structures.values() {
            if s.type_id == type_ids::SOVEREIGNTY_HUB && s.state != "Destroyed" {
                if let Some((start_s, end_s)) = snap
                    .sov_runtime
                    .adm_vulnerability_windows
                    .get(&s.structure_id)
                    .or_else(|| snap.structure_vulnerability_windows.get(&s.structure_id))
                    .copied()
                {
                    let dur_s = (end_s + 86_400 - (start_s % 86_400)) % 86_400;
                    let center_hour = (((start_s + dur_s / 2) % 86_400) / 3_600) as u32;
                    sov_hubs_by_sys
                        .entry(s.solar_system_id)
                        .or_default()
                        .push((s.structure_id, center_hour));
                }
            }
        }
        let mut sov_cnt = 0_i64;
        let mut ess_reset_systems: BTreeSet<u32> = BTreeSet::new();
        let mut decayed_hubs: Vec<(i64, u32)> = Vec::new();
        let mut changed_sov: Vec<(u32, HashMap<String, i64>)> = Vec::new();
        for (&sys_id, sov) in snap.system_states.iter_mut() {
            if sov.ess_linked_character_id.is_some()
                || sov.ess_link_started_tick.is_some()
                || sov.ess_cycle_started_unix > 0
            {
                sov.ess_linked_character_id = None;
                sov.ess_link_started_tick = None;
                sov.ess_cycle_started_unix = 0;
                ess_reset_systems.insert(sys_id);
            }
            let mut decayed_here = false;
            if sov.sov_alliance_id.is_some() {
                if sov.military_index > 1 {
                    sov.military_index -= 1;
                    decayed_here = true;
                }
                if sov.industrial_index > 1 {
                    sov.industrial_index -= 1;
                    decayed_here = true;
                }
            } else {
                if sov.military_index > 0 {
                    sov.military_index -= 1;
                    decayed_here = true;
                }
                if sov.industrial_index > 0 {
                    sov.industrial_index -= 1;
                    decayed_here = true;
                }
            }
            if decayed_here {
                sov_cnt += 1;
                if let Some(hubs) = sov_hubs_by_sys.get(&sys_id) {
                    decayed_hubs.extend(hubs.iter().copied());
                }
                changed_sov.push((
                    sys_id,
                    HashMap::from([
                        ("militaryIndex".into(), i64::from(sov.military_index)),
                        ("industrialIndex".into(), i64::from(sov.industrial_index)),
                        ("strategicIndex".into(), i64::from(sov.strategic_index)),
                    ]),
                ));
            }
        }

        for (sys_id, st) in std::mem::take(&mut snap.mining_and_ess_state.ess_reserve_pulses) {
            if st.reserve_linked_character_id.is_some()
                || st.reserve_link_started_tick.is_some()
                || st.link_started_unix.is_some()
                || st.unlocked_until_unix > 0
                || st.pulses_remaining > 0
                || st.pulses_total > 0
            {
                ess_reset_systems.insert(sys_id);
            }
        }
        let ess_cnt = ess_reset_systems.len() as i64;

        for (hub_id, center_hour) in decayed_hubs {
            let _ = apply_adm_scaled_vulnerability_window_in_snap(
                snap,
                hub_id,
                center_hour,
            );
        }

        // 6. Daily Mission Decline Cooldown Reset & LP Log Retention Sweep
        let before_declines = snap.last_mission_decline_times.len();
        snap.last_mission_decline_times
            .retain(|_, &mut ts| now.saturating_sub(ts) < 4 * 3_600);
        let declines_cleared = before_declines.saturating_sub(snap.last_mission_decline_times.len()) as i64;
        for logs in snap.char_lp_logs.values_mut() {
            if logs.len() > 500 {
                let drop_n = logs.len() - 500;
                logs.drain(0..drop_n);
            }
        }

        (
            ast_count,
            expired_order_list,
            exp_contracts,
            sov_cnt,
            rolled_up_market_pairs,
            sci_rows.len() as i64,
            declines_cleared,
            ess_cnt,
            changed_sov,
        )
    });

    let expired_orders = expired_order_list.len() as i64;
    emit_expired_order_notifications(ctx, &expired_order_list);
    let expired_contracts =
        expired_contracts.max(sweep_expired_contracts_and_notify(ctx, now) as i64);
    for (sys_id, _dev_indices) in changed_sov_notifications {
        emit_dev_index_changed(ctx, sys_id);
    }
    let fw_captured = crate::services::fw_services::process_pending_fw_captures_on_downtime(ctx) as i64;

    HashMap::from([
        ("is1100UtcWindow".into(), i64::from(is_1100_utc_window)),
        ("replenishedAsteroids".into(), replenished_asteroids),
        ("respawnedBeltAsteroids".into(), respawned_belt_asteroids),
        ("rolledUpMarketHistoryPairs".into(), rolled_up_market_pairs),
        ("recomputedIndustrySystems".into(), recomputed_sci_systems),
        ("expiredMarketOrders".into(), expired_orders),
        ("expiredContracts".into(), expired_contracts),
        ("sovSystemsDecayed".into(), sov_decayed),
        ("missionDeclinesReset".into(), mission_declines_reset),
        ("essBanksRolledOver".into(), ess_rolled_over),
        ("autoPaidBills".into(), auto_paid_bills),
        ("expiredRaffles".into(), expired_raffles),
        ("dailyGoalsReset".into(), daily_goals_reset),
        ("evacuatedAbyssalPilots".into(), evacuated_abyssal),
        ("npcWrecksCleaned".into(), npc_wrecks_cleaned as i64),
        ("missionNpcsRespawned".into(), mission_npcs_respawned as i64),
        ("wormholeSitesDespawned".into(), wormhole_sites_despawned as i64),
        ("fwSystemsCaptured".into(), fw_captured),
    ])
}

/// Returns `true` when daily downtime is currently active in persisted DB state (`downtime_until_unix > now`).
pub fn is_downtime_active_in_db(ctx: &ServerContext) -> bool {
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        load_downtime_state(snap)
            .downtime_until_unix
            .is_some_and(|until| now < until)
    })
}

/// Begins the scheduled `11:00–11:15 UTC` daily downtime window (`tick_background_cluster`):
/// disconnects non-GM sessions, runs daily maintenance jobs, and keeps `shutdown_in_progress = true`
/// until the 15-minute maintenance window completes (`feat:serverops.downtime`).
pub fn start_daily_downtime_window(ctx: &ServerContext) -> HashMap<String, i64> {
    let now = ctx.now_unix();
    let disconnected = initiate_cluster_downtime_shutdown(ctx) as i64;
    let mut report = execute_daily_maintenance_jobs(ctx);
    let until = now.saturating_add((DOWNTIME_DURATION_MINUTES as u64) * 60);
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_downtime_state(snap);
        st.downtime_until_unix = Some(until);
        save_downtime_state(snap, &st);
    });
    report.insert("disconnectedSessions".into(), disconnected);
    report
}

/// Completes a scheduled daily downtime window once `now_unix` reaches `downtime_until_unix`.
pub fn maybe_complete_scheduled_downtime_restart(ctx: &ServerContext, now_unix: u64) -> Option<u64> {
    // Do not short-circuit on in-memory `ctx.is_shutting_down()`: if the server restarts against
    // its existing SQLite DB during the `11:00–11:15 UTC` downtime window, `shutdown_in_progress`
    // reinitializes to `false` while persisted `downtime_until_unix` remains `Some(until)`, so the
    // scheduled window must still complete and clear once `now_unix >= until`.
    let due = ctx.db.with_snapshot(|snap| {
        load_downtime_state(snap)
            .downtime_until_unix
            .is_some_and(|until| now_unix >= until)
    });
    if !due {
        return None;
    }
    let completed_epoch = ctx.db.with_mut_snapshot(|snap| {
        let still_due = load_downtime_state(snap)
            .downtime_until_unix
            .is_some_and(|until| now_unix >= until);
        if still_due {
            Some(apply_cluster_downtime_restart_in_snap(snap, now_unix))
        } else {
            None
        }
    });
    if completed_epoch.is_some() {
        clear_cluster_shutdown_flags(ctx);
    }
    completed_epoch
}

/// Executes an atomic 11:00 UTC cluster downtime & restart rollover (`run_daily_downtime_and_jobs`):
/// disconnects non-GM sessions, runs all daily world-state maintenance jobs, and completes cluster
/// restart (`feat:serverops.downtime`, `feat:serverops.daily-jobs`).
pub fn run_daily_downtime_and_jobs(ctx: &ServerContext) -> HashMap<String, i64> {
    let disconnected = initiate_cluster_downtime_shutdown(ctx) as i64;
    let mut report = execute_daily_maintenance_jobs(ctx);
    let restart_epoch = complete_cluster_downtime_restart(ctx) as i64;
    report.insert("disconnectedSessions".into(), disconnected);
    report.insert("clusterRestartEpoch".into(), restart_epoch);
    report
}

/// Enforces GM or Admin privileges on administrative `machoNet` / `cluster` RPCs (`#432`).
pub fn require_gm_or_admin(session: &SessionState) -> Result<(), BridgeRpcError> {
    ServerContext::require_auth(session)?;
    if !crate::router::ServerContext::has_canonical_gm_role(session) {
        return Err(BridgeRpcError::insufficient_role(
            ServerContext::ROLE_GM_CANONICAL_MASK,
            session.role,
            "cluster_admin",
            "Cluster administration RPC requires GM or Admin role",
        ));
    }
    Ok(())
}

/// Dispatches privileged `machoNet` and `cluster` administrative RPCs (`#432`).
pub fn handle_admin_cluster_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !matches!(
        method,
        "AddClusterNode"
            | "RemoveClusterNode"
            | "AdminBroadcast"
            | "SetServiceState"
            | "ReinforceNode"
            | "RebalanceNodes"
    ) {
        return None;
    }
    if let Err(e) = require_gm_or_admin(session) {
        return Some(Err(e));
    }
    let res = match method {
        "AddClusterNode" => {
            let explicit_id = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| kwargs.get("nodeID").or_else(|| kwargs.get("node_id")).and_then(|a| a.as_i64()));
            if let Some(id) = explicit_id {
                if id <= 0 {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidArgument".into(),
                        message: "AddClusterNode requires a positive nodeID".into(),
                        client_error: None,
                    }));
                }
            }
            let addr_arg = args
                .get(1)
                .and_then(|a| a.as_str())
                .or_else(|| args.first().and_then(|a| a.as_str()))
                .or_else(|| kwargs.get("address").or_else(|| kwargs.get("addr")).and_then(|a| a.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut state = ctx.cluster_state.write().unwrap_or_else(|e| e.into_inner());
            let next_id = state.node_addresses.values().copied().max().unwrap_or(1).max(1) + 1;
            let node_id = explicit_id.unwrap_or(next_id);
            let addr = addr_arg
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("127.0.0.1:{}", 26000 + node_id));
            state.node_addresses.insert(addr.clone(), node_id);
            drop(state);
            ctx.db.with_mut_snapshot(|snap| {
                let table = snap
                    .cluster_and_runtime
                    .cluster_node_table
                    .get_or_insert_with(std::collections::BTreeMap::new);
                table.insert(node_id.to_string(), addr);
            });
            Ok(PyRep::Integer(node_id))
        }
        "RemoveClusterNode" => {
            let node_id = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| kwargs.get("nodeID").or_else(|| kwargs.get("node_id")).and_then(|a| a.as_i64()))
                .unwrap_or(0);
            if node_id <= 1 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "RemoveClusterNode requires a removable secondary nodeID > 1".into(),
                    client_error: None,
                }));
            }
            if let Ok(mut state) = ctx.cluster_state.write() {
                state.node_addresses.retain(|_, &mut nid| nid != node_id);
                state.shutdown_complete_nodes.retain(|&nid| nid != node_id);
            }
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(table) = snap.cluster_and_runtime.cluster_node_table.as_mut() {
                    table.remove(&node_id.to_string());
                }
            });
            let _ = recompute_cluster_node_tidi(ctx);
            Ok(PyRep::Bool(true))
        }
        "AdminBroadcast" => {
            let msg = args
                .first()
                .and_then(|a| a.as_str())
                .or_else(|| kwargs.get("message").or_else(|| kwargs.get("msg")).and_then(|a| a.as_str()))
                .map(str::trim)
                .unwrap_or("");
            if msg.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "AdminBroadcast requires a non-empty message".into(),
                    client_error: None,
                }));
            }
            crate::services::notify_emitters_skills_trade_godma::emit_server_message_broadcast(ctx, msg);
            let now = ctx.now_unix();
            ctx.db.with_mut_snapshot(|snap| {
                let log = &mut snap.cluster_and_runtime.cluster_admin_broadcasts;
                if log.len() >= 100 {
                    log.drain(0..log.len().saturating_sub(99));
                }
                log.push(serde_json::json!({ "message": msg, "timestamp_unix": now }));
            });
            Ok(PyRep::Bool(true))
        }
        "SetServiceState" => {
            let svc_name = args
                .first()
                .and_then(|a| a.as_str())
                .or_else(|| kwargs.get("service").or_else(|| kwargs.get("serviceName")).and_then(|a| a.as_str()))
                .map(str::trim)
                .unwrap_or("");
            if svc_name.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "SetServiceState requires a service name".into(),
                    client_error: None,
                }));
            }
            let enabled = match args
                .get(1)
                .or_else(|| kwargs.get("state"))
                .or_else(|| kwargs.get("enabled"))
            {
                Some(PyRep::Bool(b)) => *b,
                Some(PyRep::Integer(i)) => *i != 0,
                Some(PyRep::String(s)) => !matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "stopped" | "offline" | "disabled" | "down"
                ),
                _ => true,
            };
            ctx.db.with_mut_snapshot(|snap| {
                snap.cluster_and_runtime
                    .cluster_service_states
                    .insert(svc_name.to_string(), enabled);
            });
            Ok(PyRep::Bool(true))
        }
        "ReinforceNode" => {
            let sys_arg = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| kwargs.get("solarSystemID").or_else(|| kwargs.get("solar_system_id")).and_then(|a| a.as_i64()));
            let node_arg = args
                .get(1)
                .and_then(|a| a.as_i64())
                .or_else(|| kwargs.get("nodeID").or_else(|| kwargs.get("node_id")).and_then(|a| a.as_i64()));
            let target_node = node_arg.and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0);
            if let Some(sys_u32) = sys_arg.and_then(|s| u32::try_from(s).ok()).filter(|s| ctx.sde.solar_systems.contains_key(s)) {
                let assigned = assign_or_reinforce_system_node(ctx, sys_u32, target_node);
                Ok(PyRep::Integer(i64::from(assigned)))
            } else if let Some(nid) = target_node.or_else(|| sys_arg.and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0)) {
                if let Ok(mut state) = ctx.cluster_state.write() {
                    let addr = format!("127.0.0.1:{}", 26000 + nid);
                    state.node_addresses.entry(addr).or_insert(i64::from(nid));
                }
                Ok(PyRep::Integer(i64::from(nid)))
            } else {
                Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "ReinforceNode requires a valid solarSystemID or positive nodeID".into(),
                    client_error: None,
                })
            }
        }
        "RebalanceNodes" => {
            let migrated = rebalance_overloaded_worker_nodes(ctx);
            let _ = recompute_cluster_node_tidi(ctx);
            Ok(PyRep::Integer(migrated as i64))
        }
        _ => unreachable!(),
    };
    Some(res)
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    // Preserve macho_cluster_mgmt::handle's pre-dispatch calls_received counter.
    let _ = crate::services::macho_cluster_mgmt::record_call_if_cluster_service(ctx, service);
    handle_admin_cluster_rpc(ctx, session, method, args, kwargs)
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("machoNet", "AddClusterNode", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)), // rpc-lint: allow legacy machoNet admin cluster method migrated 1:1 from handle_admin_cluster_rpc
    rpc_entry("machoNet", "RemoveClusterNode", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)), // rpc-lint: allow legacy machoNet admin cluster method migrated 1:1 from handle_admin_cluster_rpc
    rpc_entry("machoNet", "AdminBroadcast", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)), // rpc-lint: allow legacy machoNet admin cluster method migrated 1:1 from handle_admin_cluster_rpc
    rpc_entry("machoNet", "SetServiceState", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)), // rpc-lint: allow legacy machoNet admin cluster method migrated 1:1 from handle_admin_cluster_rpc
    rpc_entry("machoNet", "ReinforceNode", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)), // rpc-lint: allow legacy machoNet admin cluster method migrated 1:1 from handle_admin_cluster_rpc
    rpc_entry("machoNet", "RebalanceNodes", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)), // rpc-lint: allow legacy machoNet admin cluster method migrated 1:1 from handle_admin_cluster_rpc
    rpc_entry("cluster", "AddClusterNode", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("cluster", "RemoveClusterNode", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("cluster", "AdminBroadcast", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("cluster", "SetServiceState", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("cluster", "ReinforceNode", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("cluster", "RebalanceNodes", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
];

#[cfg(test)]
fn unix_to_filetime(unix_secs: u64) -> i64 {
    eve_db::clock::WallFileTime::from_unix_secs_saturating(unix_secs).as_ticks()
}

#[cfg(test)] #[path = "serverops_cluster_tests.rs"] mod serverops_cluster_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    fn real_v24_sde() -> eve_sde::SdeRegistry {
        if let Some(sde) = crate::with_default_sde_db_path(|def| {
            def.exists()
                .then(|| eve_sde::SdeRegistry::open(def).expect("open default V24 evomu_sde.sqlite"))
        }) {
            return sde;
        }
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for _ in 0..6 {
            let candidate = dir.join("data/evomu_sde.sqlite");
            if candidate.exists() {
                return eve_sde::SdeRegistry::open(&candidate).expect("open V24 evomu_sde.sqlite");
            }
            if !dir.pop() {
                break;
            }
        }
        panic!("data/evomu_sde.sqlite not found");
    }

    #[test]
    fn resolve_non_void_system_region_excludes_void_systems() {
        let sde = real_v24_sde();
        assert_eq!(resolve_non_void_system_region(&sde, 30_000_021), Some(10_000_070)); // Pochven
        assert_eq!(resolve_non_void_system_region(&sde, 30_100_000), Some(10_001_000)); // Zarzakh
        assert_eq!(resolve_non_void_system_region(&sde, 31_000_001), Some(11_000_033)); // Wormhole
        assert_eq!(resolve_non_void_system_region(&sde, 32_000_001), Some(12_000_001)); // Abyssal
        assert_eq!(resolve_non_void_system_region(&sde, 34_000_001), None); // Void V-001
        assert_eq!(resolve_non_void_system_region(&sde, 36_000_001), None); // Void GPMS-01
    }

    #[test]
    fn unix_to_filetime_ticks_matches_wall_filetime_and_saturates() {
        assert_eq!(unix_to_filetime_ticks(0), eve_db::WallFileTime::UNIX_EPOCH.as_ticks());
        assert_eq!(
            unix_to_filetime_ticks(1_700_000_000),
            eve_db::WallFileTime::from_unix_secs_saturating(1_700_000_000).as_ticks()
        );
        assert_eq!(unix_to_filetime_ticks(1_700_000_000), 133_444_736_000_000_000);
        assert_eq!(unix_to_filetime_ticks(u64::MAX), i64::MAX);
    }
}

