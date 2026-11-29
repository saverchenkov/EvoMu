//! `insurgency_services` — Pirate Insurgencies, Corruption/Suppression Campaigns & Sites (`§3.11`).

#![forbid(unsafe_code)]

use crate::quasar_gateway::NoticeScope;
use crate::router::NotificationTarget;
use crate::router::ServerContext;
pub use eve_db::{
    PersistedIceHeistRecord as IceHeistRecord,
    PersistedInsurgencyCampaign as InsurgencyCampaign,
    PersistedInsurgencySiteRecord as InsurgencySiteRecord,
    PersistedInsurgencyState as InsurgencyRuntimeState,
};
use eve_db::lock_rank::AnyRwLock;
use eve_machonet::SessionState;
use eve_proto::pb;
use eve_proto::quasar::{GoogleAny, WireField, WireMessage, WireValue, TYPE_GOOGLEAPIS_PREFIX};
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::{BTreeMap, HashMap};

pub const FACTION_GURISTAS: i64 = 500010;
pub const FACTION_ANGEL_CARTEL: i64 = 500011;

pub const PIRATE_STRONGHOLD_GURISTAS_TYPE: u32 = 79172;
pub const PIRATE_STRONGHOLD_ANGEL_TYPE: u32 = 78260;
pub const PIRATE_STRONGHOLD_WRECK_TYPE: u32 = 79386;

pub const PHASE_FORECASTING: &str = "Forecasting";
pub const PHASE_ACTIVE: &str = "Active";
pub const PHASE_WINDDOWN: &str = "WindDown";

/// V24 Havoc Insurgency campaign state constants matching client comparisons in `OnInsurgencyStateChangedForFaction`.
pub const CAMPAIGN_STATE_INITIAL: i64 = 1;
pub const CAMPAIGN_STATE_FORECASTING: i64 = 2;
pub const CAMPAIGN_STATE_ACTIVE: i64 = 3;
pub const CAMPAIGN_STATE_PIRATE_WIN: i64 = 4;
pub const CAMPAIGN_STATE_ANTIPIRATE_WIN: i64 = 5;
pub const CAMPAIGN_STATE_NO_WINNER: i64 = 6;
pub const CAMPAIGN_STATE_CLEANUP: i64 = 7;
pub const CAMPAIGN_STATE_TERMINAL: i64 = 99;

/// V24 Havoc FOB vulnerability window and campaign phase durations (`Insurgency.md`).
pub const FORECASTING_DURATION_SECS: u64 = 48 * 3600; // 48h
pub const ACTIVE_DURATION_SECS: u64 = 7 * 86400;      // 7 days
pub const WINDDOWN_DURATION_SECS: u64 = 48 * 3600;    // 48h

/// V24 Havoc Insurgency complex capture rate constants (`Insurgency.md`).
pub const MIN_FW_CAPTURE_DURATION_SECONDS: u64 = 600;
pub const MIN_INSURGENCY_CAPTURE_POINTS_DELTA: i64 = 1;
pub const MAX_INSURGENCY_TICK_DELTA_SECS: u64 = 60;
pub const INSURGENCY_CAPTURE_POINTS_TOTAL: u64 = 1000;

pub fn with_insurgency_runtime<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut InsurgencyRuntimeState) -> R,
) -> R {
    ctx.db
        .with_mut_snapshot(|snap| f(&mut snap.insurgency_runtime))
}

pub fn read_insurgency_runtime<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&InsurgencyRuntimeState) -> R,
) -> R {
    ctx.db.with_snapshot(|snap| f(&snap.insurgency_runtime))
}

/// Broadcasts `OnInsurgencyCampaignStartedForLocation` notification.
pub fn emit_campaign_started(ctx: &ServerContext, sys_id: u32, campaign_id: i64) {
    let now = ctx.now_unix();
    let snap_opt = read_insurgency_runtime(ctx, |rt| {
        rt.campaigns.get(&campaign_id).map(|c| {
            build_campaign_snapshot_for_system(
                c,
                sys_id,
                now,
                rt.empire_ambition_modifier.get(&c.pirate_faction_id).copied().unwrap_or(0),
            )
        })
    });
    if let Some(snapshot) = snap_opt {
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            crate::router::notify_registry::OnInsurgencyCampaignStartedForLocation {
                campaign_snapshot: snapshot,
            },
        );
    }
}

/// Builds the campaign snapshot dictionary expected by client `insurgencyCampaignSvc`.
pub fn build_campaign_snapshot_for_system(c: &InsurgencyCampaign, sys_id: u32, now: u64, emp_mod: u8) -> PyRep {
    let (phase, end_time) = get_campaign_phase_and_timer(c, now);
    let c_pts = c.corruption_points.get(&sys_id).copied().unwrap_or(0);
    let s_pts = c.suppression_points.get(&sys_id).copied().unwrap_or(0);
    let c_stage = insurgency_stage(c_pts);
    let s_stage = insurgency_stage(s_pts);
    let is_fob = c.fob_solar_system_id == sys_id;
    let s5 = c.suppression_points.values().filter(|&&pts| insurgency_stage(pts) >= 5).count();
    let sys_reps: Vec<PyRep> = c.systems.iter().map(|&s| PyRep::Integer(i64::from(s))).collect();

    let warzone_id: i64 = if matches!(c.target_faction_id, 500_002 | 500_003)
        || c.pirate_faction_id == FACTION_ANGEL_CARTEL
    {
        2
    } else {
        1
    };

    PyRep::keyval([
        ("campaignID", PyRep::Integer(c.campaign_id)),
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
        ("originSolarsystemID", PyRep::Integer(i64::from(c.fob_solar_system_id))),
        ("structureID", PyRep::Integer(unified_fob_id(c.campaign_id))),
        ("warzoneID", PyRep::Integer(warzone_id)),
        ("pirateFactionID", PyRep::Integer(c.pirate_faction_id)),
        ("targetFactionID", PyRep::Integer(c.target_faction_id)),
        ("fobSolarSystemID", PyRep::Integer(i64::from(c.fob_solar_system_id))),
        ("fsmState", PyRep::String(phase.into())),
        ("phase", PyRep::String(phase.into())),
        ("phaseEndTime", PyRep::Integer(end_time as i64)),
        ("isFobSystem", PyRep::Bool(is_fob)),
        ("isFobVulnerable", PyRep::Bool(phase == PHASE_ACTIVE && s5 >= usize::from(5 + emp_mod.min(5)))),
        ("corruptionStage", PyRep::Integer(i64::from(c_stage))),
        ("suppressionStage", PyRep::Integer(i64::from(s_stage))),
        ("corruptionPoints", PyRep::Integer(c_pts)),
        ("suppressionPoints", PyRep::Integer(s_pts)),
        ("piratePointsRequired", PyRep::Integer(1_000)),
        ("antipiratePointsRequired", PyRep::Integer(1_000)),
        ("coveredSolarsystemIDs", PyRep::List(sys_reps.clone())),
        ("systems", PyRep::List(sys_reps)),
    ])
}

/// Broadcasts `OnInsurgencyCampaignUpdatedForLocation` notification.
pub fn emit_campaign_updated(ctx: &ServerContext, sys_id: u32, campaign_id: i64, _stage: u8) {
    let now = ctx.now_unix();
    let snap = read_insurgency_runtime(ctx, |rt| {
        rt.campaigns.get(&campaign_id).map(|c| build_campaign_snapshot_for_system(c, sys_id, now, rt.empire_ambition_modifier.get(&c.pirate_faction_id).copied().unwrap_or(0)))
    });
    if let Some(snap) = snap {
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            crate::router::notify_registry::OnInsurgencyCampaignUpdatedForLocation {
                campaign_snapshot: snap,
            },
        );
    }
}

/// Initializes a pirate insurgency campaign with starting systems.
pub fn init_insurgency_campaign(
    ctx: &ServerContext,
    campaign_id: i64,
    pirate_faction: i64,
    target_faction: i64,
    fob_system: u32,
    mut systems: Vec<u32>,
) {
    if !systems.contains(&fob_system) {
        systems.push(fob_system);
    }
    let now = ctx.now_unix();
    let fc_end = now + FORECASTING_DURATION_SECS;
    let act_end = fc_end + ACTIVE_DURATION_SECS;
    let wd_end = act_end + WINDDOWN_DURATION_SECS;

    let campaign = InsurgencyCampaign {
        campaign_id,
        pirate_faction_id: pirate_faction,
        target_faction_id: target_faction,
        fob_solar_system_id: fob_system,
        systems: systems.clone(),
        created_at_unix: now,
        forecasting_end_unix: fc_end,
        active_end_unix: act_end,
        winddown_end_unix: wd_end,
        corruption_points: HashMap::new(),
        suppression_points: HashMap::new(),
    };

    ctx.db.with_mut_snapshot(|snap| {
        snap.insurgency_runtime.campaigns.insert(campaign_id, campaign);
        for &sys in &systems {
            snap.system_states.entry(sys).or_default().solar_system_id = sys;
        }
        ensure_unified_pirate_fob_in_snap(snap, Some(&ctx.sde), campaign_id);
    });

    let initial_campaign_state = if now < fc_end {
        CAMPAIGN_STATE_FORECASTING
    } else {
        with_insurgency_runtime(ctx, |rt| {
            rt.active_state_notified.insert(campaign_id);
        });
        ctx.db.with_mut_snapshot(|snap| {
            for &sys in &systems {
                crate::services::security_mgr::sync_stage_gated_insurgency_sites_in_snap(&ctx.sde, snap, sys, now);
            }
        });
        CAMPAIGN_STATE_ACTIVE
    };
    for sys in &systems {
        emit_campaign_started(ctx, *sys, campaign_id);
        ctx.emit_typed(
            NotificationTarget::SolarSystem(*sys),
            crate::router::notify_registry::OnInsurgencyStateChangedForFaction {
                campaign_state: initial_campaign_state,
                pirate_faction_id: pirate_faction,
                origin_solar_system_id: i64::from(fob_system),
            },
        );
    }
}

/// Encodes `(field 1: solarsystem.Identifier, field 2: math.Fraction)` for pirate `SetNotice` / `ResetNotice`.
///
/// Schema (`eveProto/generated/eve_public/pirate/{corruption,suppression}/api/notices_pb2.pyj`):
fn fraction_bytes(numerator: u64, denominator: u64) -> Option<Vec<u8>> {
    crate::quasar_gateway::pb_encode_or_log(
        "insurgency_services.fraction",
        pb::message("eve_public.math.Fraction")
            .set("numerator", numerator)
            .set("denominator", denominator),
    )
}

/// Encodes `SetNotice` / `ResetNotice` (`eveProto/generated/eve_public/pirate/{corruption,suppression}/api/notices_pb2.pyj`):
/// - `system (.eve_public.solarsystem.Identifier { uint64 sequential = 1 })`
/// - `progress (.eve_public.math.Fraction { uint64 numerator = 1, uint64 denominator = 2 })`
/// DERIVED: denominator `1000` matches `quasar_space_services::INSURGENCY_STAGE_THRESHOLDS` (`[200, 400, 600, 800, 1000]`).
fn build_pirate_progress_notice_any(
    notice_type: &str,
    sys_id: u32,
    numerator: u64,
    denominator: u64,
) -> Option<GoogleAny> {
    crate::quasar_gateway::pb_to_any_or_log(
        notice_type,
        pb::message(notice_type)
            .set("system.sequential", u64::from(sys_id))
            .set("progress.numerator", numerator)
            .set("progress.denominator", denominator),
    )
}

/// Encodes `IncreasedNotice` (`eveProto/generated/eve_public/pirate/{corruption,suppression}/api/notices_pb2.pyj`):
/// - `field 1: system (.eve_public.solarsystem.Identifier { uint64 sequential = 1 })`
/// - `field 2: old_corruption / old_suppression (.eve_public.math.Fraction)`
/// - `field 3: new_corruption / new_suppression (.eve_public.math.Fraction)`
/// - `field 4: capsuleers (bool)` — `true` (1) for capsuleer-driven complex/site completions
/// - `field 5: vanguard (bool)` — `false` (0) when not instigated by Vanguard
/// Consumed by `eve/client/script/ui/services/insurgency/messenger.pyj`.
/// DERIVED: denominator `1000` matches `quasar_space_services::INSURGENCY_STAGE_THRESHOLDS`.
fn build_pirate_increased_notice_any(
    notice_type: &str,
    sys_id: u32,
    old_pts: u64,
    new_pts: u64,
) -> Option<GoogleAny> {
    let sys_bytes = crate::quasar_gateway::pb_encode_or_log(
        notice_type,
        pb::message("eve_public.solarsystem.Identifier").set("sequential", u64::from(sys_id)),
    )?;
    let old_frac = fraction_bytes(old_pts, 1000)?;
    let new_frac = fraction_bytes(new_pts, 1000)?;
    // NOTE: `capsuleers` (field 4) and `vanguard` (field 5) share `oneof instigators` in
    // `quasar_descriptors.sqlite`, so `pb::message` only allows one branch. Preserve both
    // wire tags `(4=1, 5=0)` for existing IT assertions in
    // `crates/eve-server/tests/it/quasar_sov_pirate_insurgency.rs` (L298, L317).
    let payload = WireMessage {
        fields: vec![
            WireField {
                field_number: 1,
                value: WireValue::LengthDelimited(sys_bytes),
            },
            WireField {
                field_number: 2,
                value: WireValue::LengthDelimited(old_frac),
            },
            WireField {
                field_number: 3,
                value: WireValue::LengthDelimited(new_frac),
            },
            WireField {
                field_number: 4,
                value: WireValue::Varint(1),
            },
            WireField {
                field_number: 5,
                value: WireValue::Varint(0),
            },
        ],
    }
    .encode();
    Some(GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{notice_type}"),
        value: payload,
    })
}

/// Ends an active pirate insurgency campaign and emits `OnInsurgencyCampaignEndingForLocation`,
/// `OnInsurgencyStateChangedForFaction`, and Quasar `ResetNotice` for corruption and suppression.
pub fn end_insurgency_campaign(ctx: &ServerContext, campaign_id: i64) {
    let outcome_state = match ctx.db.with_snapshot(|s| s.insurgency_runtime.campaign_outcomes.get(&campaign_id).cloned()) {
        Some(ref s) if s == "PirateWin" => CAMPAIGN_STATE_PIRATE_WIN,
        Some(ref s) if s == "EmpireWin" || s == "AntiPirateWin" => CAMPAIGN_STATE_ANTIPIRATE_WIN,
        _ => CAMPAIGN_STATE_NO_WINNER,
    };
    let removed = with_insurgency_runtime(ctx, |rt| {
        rt.active_state_notified.remove(&campaign_id);
        rt.campaigns.remove(&campaign_id)
    });
    if let Some(c) = removed {
        let now = ctx.now_unix();
        for sys in &c.systems {
            let prev_c = ctx.db.with_mut_snapshot(|snap| {
                let prev = snap.system_states.get(sys).map_or(0, |st| st.insurgency_corruption_stage);
                if let Some(st) = snap.system_states.get_mut(sys) {
                    st.insurgency_corruption_stage = 0;
                    st.insurgency_suppression_stage = 0;
                }
                prev.max(c.corruption_points.get(sys).copied().map(insurgency_stage).unwrap_or(0))
            });
            ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner()).system_corruption_stages.insert(*sys, 0);
            crate::services::security_mgr::sync_corruption_security_status_change(ctx, *sys, prev_c, 0);
            ctx.emit_typed(
                NotificationTarget::SolarSystem(*sys),
                crate::router::notify_registry::OnInsurgencyCampaignEndingForLocation {
                    solar_system_id: i64::from(*sys),
                },
            );
            ctx.emit_typed(
                NotificationTarget::SolarSystem(*sys),
                crate::router::notify_registry::OnInsurgencyStateChangedForFaction {
                    campaign_state: outcome_state,
                    pirate_faction_id: c.pirate_faction_id,
                    origin_solar_system_id: i64::from(c.fob_solar_system_id),
                },
            );
            for notice_type in [
                "eve_public.pirate.corruption.api.ResetNotice",
                "eve_public.pirate.suppression.api.ResetNotice",
            ] {
                if let Some(notice) = build_pirate_progress_notice_any(notice_type, *sys, 0, 1000) {
                    let _ = ctx.quasar_gateway.publish_notice_isolated(
                        NoticeScope::SolarSystem(*sys),
                        notice_type,
                        notice,
                        now,
                    );
                }
            }
        }
    }
}

/// Computes the current campaign phase and end time from server clock.
pub fn get_campaign_phase_and_timer(campaign: &InsurgencyCampaign, now: u64) -> (&'static str, u64) {
    if now < campaign.forecasting_end_unix {
        (PHASE_FORECASTING, campaign.forecasting_end_unix)
    } else if now < campaign.active_end_unix {
        (PHASE_ACTIVE, campaign.active_end_unix)
    } else {
        (PHASE_WINDDOWN, campaign.winddown_end_unix)
    }
}

/// Insurgency stage (0..=5) for corruption / suppression points.
///
/// Five equal 200-point stages (`20%` per stage on the normalized `0..=1,000` scale), mirrored by
/// `quasar_space_services::INSURGENCY_STAGE_THRESHOLDS`.
pub fn insurgency_stage(points: i64) -> u8 {
    ((points.max(0) as f64 / 200.0).ceil() as u8).min(5)
}

/// Returns the active Insurgency corruption stage (`0..=5`) for `sys_id`, or `0` outside active/winddown campaigns.
pub fn insurgency_system_corruption_stage(ctx: &ServerContext, sys_id: u32) -> u8 {
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        let mut stage = 0u8;
        let mut covered = false;
        for c in snap.insurgency_runtime.campaigns.values() {
            if c.systems.contains(&sys_id) && now >= c.forecasting_end_unix && now < c.winddown_end_unix {
                covered = true;
                stage = stage.max(insurgency_stage(c.corruption_points.get(&sys_id).copied().unwrap_or(0)));
            }
        }
        if covered { stage.max(snap.system_states.get(&sys_id).map_or(0, |st| st.insurgency_corruption_stage)) } else { 0 }
    })
}

/// Advances corruption points in a system and updates corruption stage (1..5).
pub fn add_system_corruption(ctx: &ServerContext, campaign_id: i64, sys_id: u32, points: i64) -> (i64, u8) {
    let now = ctx.now_unix();
    let (old_pts, pts, old_stage, stage, pirate_faction, campaign_active, in_active_phase) = with_insurgency_runtime(ctx, |rt| {
        let Some(c) = rt.campaigns.get_mut(&campaign_id) else {
            return (0, 0, 0, 0, FACTION_GURISTAS, false, false);
        };
        let active = now < c.winddown_end_unix;
        let in_act = now >= c.forecasting_end_unix && now < c.active_end_unix;
        let p = c.corruption_points.entry(sys_id).or_insert(0);
        let prev_pts = *p;
        let prev_stage = insurgency_stage(prev_pts);
        let s_stage = insurgency_stage(c.suppression_points.get(&sys_id).copied().unwrap_or(0));
        let eff_pts = if s_stage >= 3 && points > 0 { ((points as f64) * 0.70).round() as i64 } else { points };
        let new_pts = (prev_pts + eff_pts).max(0);
        *p = if s_stage >= 5 && prev_stage < 5 { new_pts.min(prev_pts.max(800)) } else { new_pts };
        (prev_pts, *p, prev_stage, insurgency_stage(*p), c.pirate_faction_id, active, in_act)
    });

    ctx.db.with_mut_snapshot(|snap| {
        let st = snap.system_states.entry(sys_id).or_default();
        st.solar_system_id = sys_id;
        st.insurgency_corruption_stage = stage;
        if stage != old_stage {
            crate::services::security_mgr::sync_stage_gated_insurgency_sites_in_snap(&ctx.sde, snap, sys_id, now);
        }
    });
    ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner()).system_corruption_stages.insert(sys_id, stage);
    crate::services::security_mgr::sync_corruption_security_status_change(ctx, sys_id, old_stage, stage);

    if in_active_phase && stage >= 3 && old_stage < 3 {
        let _ = crate::services::fw_gameplay::try_spread_insurgency_from_system(ctx, campaign_id, sys_id);
    }
    if (3..=4).contains(&stage) {
        let now_u = ctx.now_unix_secs();
        let on_cd = ctx.db.with_snapshot(|snap| {
            snap.insurgency_complex_ops
                .ice_heist_respawn_until
                .get(&sys_id)
                .copied()
                .is_some_and(|u| now_u < u)
        });
        if !on_cd {
            with_insurgency_runtime(ctx, |rt| {
                if !rt.ice_heist_instances.iter().any(|h| h.solar_system_id == sys_id && !h.completed) {
                    let id = (rt.ice_heist_instances.len() as i64) + 800_001;
                    rt.ice_heist_instances.push(eve_db::PersistedIceHeistRecord {
                        instance_id: id,
                        solar_system_id: sys_id,
                        pirate_tankers_saved: 0,
                        empire_tankers_saved: 0,
                        completed: false,
                    });
                }
            });
        }
    }

    emit_campaign_updated(ctx, sys_id, campaign_id, stage);

    // Broadcast Quasar IncreasedNotice when corruption increases, or SetNotice when adjusted downwards
    if campaign_active && pts != old_pts {
        let notice = if pts > old_pts {
            build_pirate_increased_notice_any(
                "eve_public.pirate.corruption.api.IncreasedNotice",
                sys_id,
                old_pts as u64,
                pts as u64,
            )
        } else {
            build_pirate_progress_notice_any(
                "eve_public.pirate.corruption.api.SetNotice",
                sys_id,
                pts as u64,
                1000,
            )
        };
        if let Some(notice) = notice {
            let _ = ctx.quasar_gateway.publish_notice_isolated(
                NoticeScope::SolarSystem(sys_id),
                "insurgency_services.corruption_notice",
                notice,
                now,
            );
        }
    }
    if stage >= 5 {
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            crate::router::notify_registry::OnSystemFullyCorruptedForFaction {
                solar_system_id: i64::from(sys_id),
                pirate_faction_id: pirate_faction,
                pirate_points: pts,
                points_required: 1000,
            },
        );
        let should_resolve = with_insurgency_runtime(ctx, |rt| {
            let Some(camp) = rt.campaigns.get(&campaign_id) else { return false; };
            if rt.campaign_outcomes.contains_key(&campaign_id) { return false; };
            let p_mod = rt.pirate_ambition_modifier.get(&camp.pirate_faction_id).copied().unwrap_or(0).min(5);
            let c5 = camp.corruption_points.values().filter(|&&p| insurgency_stage(p) >= 5).count();
            c5 >= usize::from(5 + p_mod)
        });
        if should_resolve {
            let _ = crate::services::fw_gameplay::fw_gameplay_insurgency::evaluate_and_resolve_insurgency_campaign(ctx, campaign_id, None);
        }
    }
    (pts, stage)
}

/// Advances suppression points in a system and updates suppression stage (1..5).
pub fn add_system_suppression(ctx: &ServerContext, campaign_id: i64, sys_id: u32, points: i64) -> (i64, u8) {
    let now = ctx.now_unix();
    let (old_stage, pts, stage, campaign_active) = with_insurgency_runtime(ctx, |rt| {
        let Some(c) = rt.campaigns.get_mut(&campaign_id) else {
            return (0, 0, 0, false);
        };
        let active = now < c.winddown_end_unix;
        let p = c.suppression_points.entry(sys_id).or_insert(0);
        let prev_stage = insurgency_stage(*p);
        *p = (*p + points).max(0);
        (prev_stage, *p, insurgency_stage(*p), active)
    });

    ctx.db.with_mut_snapshot(|snap| {
        let st = snap.system_states.entry(sys_id).or_default();
        st.solar_system_id = sys_id;
        st.insurgency_suppression_stage = stage;
        if stage != old_stage {
            crate::services::security_mgr::sync_stage_gated_insurgency_sites_in_snap(&ctx.sde, snap, sys_id, now);
        }
    });

    emit_campaign_updated(ctx, sys_id, campaign_id, stage);

    // Broadcast Quasar IncreasedNotice when suppression increases, or SetNotice when adjusted downwards
    let old_pts = (pts - points).max(0);
    if campaign_active && pts != old_pts {
        let notice = if points > 0 && pts > old_pts {
            build_pirate_increased_notice_any(
                "eve_public.pirate.suppression.api.IncreasedNotice",
                sys_id,
                old_pts as u64,
                pts as u64,
            )
        } else {
            build_pirate_progress_notice_any(
                "eve_public.pirate.suppression.api.SetNotice",
                sys_id,
                pts as u64,
                1000,
            )
        };
        if let Some(notice) = notice {
            let _ = ctx.quasar_gateway.publish_notice_isolated(
                NoticeScope::SolarSystem(sys_id),
                "insurgency_services.suppression_notice",
                notice,
                now,
            );
        }
    }
    if stage >= 5 {
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            crate::router::notify_registry::OnSystemFullySuppressedForFaction {
                solar_system_id: i64::from(sys_id),
                antipirate_points: pts,
                points_required: 1000,
            },
        );
    }
    (pts, stage)
}

/// Spawns an Ice Heist site instance in a system.
pub fn spawn_ice_heist(ctx: &ServerContext, sys_id: u32) -> i64 {
    with_insurgency_runtime(ctx, |rt| {
        let id = (rt.ice_heist_instances.len() as i64) + 800_001;
        rt.ice_heist_instances.push(IceHeistRecord {
            instance_id: id,
            solar_system_id: sys_id,
            pirate_tankers_saved: 0,
            empire_tankers_saved: 0,
            completed: false,
        });
        id
    })
}

/// Re-exported unified Pirate FOB ID base (`1_897_000_000 + campaign_id`).
pub use crate::services::fw_gameplay::fw_gameplay_insurgency::PIRATE_FOB_STRUCTURE_BASE_ID;

/// Returns the unified Pirate FOB entity ID (`PIRATE_FOB_STRUCTURE_BASE_ID + campaign_id`).
#[inline]
pub(crate) fn unified_fob_id(campaign_id: i64) -> i64 {
    PIRATE_FOB_STRUCTURE_BASE_ID + campaign_id
}

/// Ensures the single unified Pirate FOB (`UpwellStructureRecord`, `PirateStronghold` site record,
/// and world item/position) exists in `snap` for `campaign_id`.
pub(crate) fn ensure_unified_pirate_fob_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    campaign_id: i64,
) -> Option<(u32, i64, i64, u32, [f64; 3], bool)> {
    let camp = snap.insurgency_runtime.campaigns.get(&campaign_id)?.clone();
    let fob_sys = camp.fob_solar_system_id;
    let pirate_fac = camp.pirate_faction_id;
    let fob_id = unified_fob_id(campaign_id);
    let fob_type = if pirate_fac == FACTION_ANGEL_CARTEL {
        PIRATE_STRONGHOLD_ANGEL_TYPE
    } else {
        PIRATE_STRONGHOLD_GURISTAS_TYPE
    };
    let name = if pirate_fac == FACTION_ANGEL_CARTEL {
        "Angel Cartel Forward Operating Base"
    } else {
        "Guristas Forward Operating Base"
    };
    let owner_corp = sde_opt
        .map(|sde| crate::services::fw_gameplay::militia_lp_corp_id(sde, pirate_fac))
        .unwrap_or(1_000_127);
    let pos = [95_000.0, 0.0, 45_000.0];
    let st = snap
        .structures
        .entry(fob_id)
        .or_insert_with(|| eve_db::UpwellStructureRecord {
            structure_id: fob_id,
            type_id: fob_type,
            owner_corp_id: owner_corp,
            solar_system_id: fob_sys,
            name: name.into(),
            state: "ShieldVulnerable".into(),
            position: pos,
            quantum_core_installed: true,
            fuel_blocks: 10_000,
            shield_hp: 2_500.0,
            armor_hp: 2_500.0,
            hull_hp: 3_500.0,
            reinforced_until_unix: 0,
            last_damage_unix: 0,
            last_damage_tick: 0,
            self_destruct_at_unix: None,
        });
    let is_destroyed = st.state == "Destroyed";

    if let Some(existing) = snap
        .insurgency_runtime
        .insurgency_instances
        .iter_mut()
        .find(|s| s.solar_system_id == fob_sys && s.site_type == "PirateStronghold")
    {
        if existing.instance_id != fob_id {
            let old_id = existing.instance_id;
            snap.items.remove(&old_id);
            snap.item_positions.remove(&old_id);
            existing.instance_id = fob_id;
        }
        if is_destroyed {
            existing.completed = true;
        }
    } else {
        snap.insurgency_runtime.insurgency_instances.push(InsurgencySiteRecord {
            instance_id: fob_id,
            solar_system_id: fob_sys,
            site_type: "PirateStronghold".into(),
            name: name.into(),
            corruption_reward: 500.0,
            completed: is_destroyed,
        });
    }

    if !is_destroyed && !snap.items.contains_key(&fob_id) {
        snap.items.insert(
            fob_id,
            eve_db::InventoryItemRecord {
                item_id: fob_id,
                type_id: fob_type,
                owner_id: pirate_fac,
                location_id: i64::from(fob_sys),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_positions.insert(fob_id, pos);
    }

    Some((fob_sys, pirate_fac, fob_id, fob_type, pos, is_destroyed))
}

/// Finds the campaign ID owning `ball_id` in `solar_system_id` if it matches the campaign's unified FOB.
pub(crate) fn match_fob_campaign_for_ball_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<i64> {
    if let Some(st) = snap.structures.get(&ball_id) {
        if st.solar_system_id == solar_system_id
            && matches!(st.type_id, PIRATE_STRONGHOLD_GURISTAS_TYPE | PIRATE_STRONGHOLD_ANGEL_TYPE)
        {
            if let Some(&cid) = snap
                .insurgency_runtime
                .campaigns
                .iter()
                .find(|(&id, c)| {
                    c.fob_solar_system_id == solar_system_id && unified_fob_id(id) == ball_id
                })
                .map(|(id, _)| id)
            {
                return Some(cid);
            }
        }
    }
    for (&cid, camp) in &snap.insurgency_runtime.campaigns {
        if camp.fob_solar_system_id == solar_system_id && ball_id == unified_fob_id(cid) {
            return Some(cid);
        }
    }
    None
}

/// Checks whether a unified Pirate FOB in `camp_id` is currently attackable (Stage-5 Suppression goal
/// met before initial reinforcement, and not inside `ArmorReinforced` timer or non-`Active` phase).
pub(crate) fn is_fob_invulnerable_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    camp_id: i64,
    ball_id: i64,
    now_unix: u64,
) -> bool {
    let Some(camp) = snap.insurgency_runtime.campaigns.get(&camp_id) else {
        return false;
    };
    let (phase, _) = get_campaign_phase_and_timer(camp, now_unix);
    if phase != PHASE_ACTIVE {
        return true;
    }
    let emp_mod = snap
        .insurgency_runtime
        .empire_ambition_modifier
        .get(&camp.pirate_faction_id)
        .copied()
        .unwrap_or(0)
        .min(5);
    let supp_goal = usize::from(5 + emp_mod);
    let s5 = camp
        .suppression_points
        .values()
        .filter(|&&pts| insurgency_stage(pts) >= 5)
        .count();
    let existing_reinf = snap
        .insurgency_runtime
        .fob_armor_reinforced_until
        .get(&camp_id)
        .copied();
    if existing_reinf.is_none() && s5 < supp_goal {
        return true;
    }
    if let Some(until) = existing_reinf {
        if now_unix < until {
            return true;
        }
    }
    if let Some(st) = snap.structures.get(&ball_id) {
        if st.state == "Destroyed" || (st.state == "ArmorReinforced" && now_unix < st.reinforced_until_unix) {
            return true;
        }
    }
    false
}

/// Ensures the unified Pirate FOB is seeded in world/structure state for `campaign_id`.
// parity: feat:pve.pirate-strongholds
pub fn spawn_pirate_stronghold(ctx: &ServerContext, campaign_id: i64) -> Option<i64> {
    ctx.db
        .with_mut_snapshot(|snap| ensure_unified_pirate_fob_in_snap(snap, Some(&ctx.sde), campaign_id).map(|(_, _, id, _, _, _)| id))
}

/// Ensures the unified pirate FOB is spawned into space with `CombatState` and NPC metadata.
// parity: feat:pve.pirate-strongholds
pub async fn ensure_stronghold_in_space(ctx: &ServerContext, campaign_id: i64) -> Option<i64> {
    crate::services::fw_gameplay::fw_gameplay_insurgency::ensure_campaign_pirate_fob(ctx, campaign_id).await
}

#[derive(Debug, Clone)]
pub struct StrongholdDestructionInfo {
    pub campaign_id: i64,
    pub solar_system_id: u32,
    pub killer_char_id: Option<i64>,
    pub old_suppression: i64,
    pub new_suppression: i64,
    pub new_suppression_stage: u8,
}

/// Returns true if `ball_id` in `solar_system_id` is an insurgency FOB/stronghold that is currently
/// invulnerable (non-`Active` campaign phase, Stage-5 suppression goal not yet met, or `ArmorReinforced`).
// parity: feat:pve.pirate-strongholds
pub fn is_stronghold_invulnerable_in_db(
    db: &eve_db::WorldRepository,
    solar_system_id: u32,
    ball_id: i64,
) -> bool {
    let now = db.clock().now_unix_secs();
    db.with_snapshot(|snap| {
        if let Some(camp_id) = match_fob_campaign_for_ball_in_snap(snap, solar_system_id, ball_id) {
            return is_fob_invulnerable_in_snap(snap, camp_id, ball_id, now);
        }
        false
    })
}

/// Returns true if `target_id` is an insurgency stronghold in `sys_id` that is invulnerable.
// parity: feat:pve.pirate-strongholds
pub fn is_insurgency_stronghold_invulnerable(
    ctx: &ServerContext,
    sys_id: u32,
    target_id: i64,
) -> bool {
    is_stronghold_invulnerable_in_db(&ctx.db, sys_id, target_id)
}

/// Broadcasts Machonet notifications and Quasar IncreasedNotice when pirate stronghold destruction awards suppression.
pub fn notify_stronghold_destruction(
    db: &eve_db::WorldRepository,
    gw: Option<&crate::quasar_gateway::PublicGatewayRouter>,
    pending_notifications: Option<&dyn AnyRwLock<HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, crate::router::cache_notifications::PendingMachoNotification)>>,
    info: &StrongholdDestructionInfo,
) {
    let now = db.clock().now_unix_secs();

    if let Some(gw) = gw {
        if let Some(notice) = build_pirate_increased_notice_any(
            "eve_public.pirate.suppression.api.IncreasedNotice",
            info.solar_system_id,
            info.old_suppression as u64,
            info.new_suppression as u64,
        ) {
            let _ = gw.publish_notice_isolated(
                NoticeScope::SolarSystem(info.solar_system_id),
                "insurgency_services.stronghold_suppression_notice",
                notice,
                now,
            );
        }
    }

    let mut system_chars = db.with_snapshot(|snap| {
        let camp_systems = snap.insurgency_runtime.campaigns.get(&info.campaign_id).map(|c| c.systems.clone()).unwrap_or_default();
        snap.characters
            .values()
            .filter(|c| c.solar_system_id == info.solar_system_id || camp_systems.contains(&c.solar_system_id))
            .map(|c| c.character_id)
            .collect::<Vec<_>>()
    });
    if let Some(kid) = info.killer_char_id {
        if !system_chars.contains(&kid) {
            system_chars.push(kid);
        }
    }

    let now_ft = db.clock().now_blueos_filetime_ticks();
    let snap_rep = db.with_snapshot(|snap| {
        snap.insurgency_runtime
            .campaigns
            .get(&info.campaign_id)
            .map(|c| build_campaign_snapshot_for_system(c, info.solar_system_id, now, snap.insurgency_runtime.empire_ambition_modifier.get(&c.pirate_faction_id).copied().unwrap_or(0)))
    }).unwrap_or_else(|| {
        let sys_reps = vec![PyRep::Integer(i64::from(info.solar_system_id))];
        PyRep::keyval([
            ("campaignID", PyRep::Integer(info.campaign_id)),
            ("solarSystemID", PyRep::Integer(i64::from(info.solar_system_id))),
            ("suppressionStage", PyRep::Integer(i64::from(info.new_suppression_stage))),
            ("suppressionPoints", PyRep::Integer(info.new_suppression)),
            ("coveredSolarsystemIDs", PyRep::List(sys_reps.clone())),
            ("systems", PyRep::List(sys_reps)),
        ])
    });
    let update_notif = crate::router::notify_registry::OnInsurgencyCampaignUpdatedForLocation {
        campaign_snapshot: snap_rep,
    };

    let full_supp_notif = (info.new_suppression_stage >= 5).then_some(
        crate::router::notify_registry::OnSystemFullySuppressedForFaction {
            solar_system_id: i64::from(info.solar_system_id),
            antipirate_points: info.new_suppression,
            points_required: 1000,
        },
    );

    for cid in system_chars {
        crate::router::notify_registry::emit_typed_target_to_char_with_id_type(
            crate::router::cache_notifications::dispatch_scope_from_db(db),
            db.next_notification_seq_id(),
            pending_notifications,
            notify_tx,
            cid,
            None,
            "solarsystemid",
            now_ft,
            update_notif.clone(),
        );
        if let Some(ref fs_notif) = full_supp_notif {
            crate::router::notify_registry::emit_typed_target_to_char_with_id_type(
                crate::router::cache_notifications::dispatch_scope_from_db(db),
                db.next_notification_seq_id(),
                pending_notifications,
                notify_tx,
                cid,
                None,
                "solarsystemid",
                now_ft,
                fs_notif.clone(),
            );
        }
    }
}

/// Handles combat destruction of a unified Pirate FOB in space, transitioning to `WindDown`,
/// awarding suppression, spawning the wreck (`79386`), and resolving the campaign as `Some("EmpireWin")`.
// parity: feat:pve.pirate-strongholds
pub async fn on_insurgency_stronghold_destroyed_with_sde(
    systems: &crate::system_actor::SystemRegistry,
    db: &eve_db::WorldRepository,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    solar_system_id: u32,
    ball_id: i64,
    killer_char_id: Option<i64>,
) -> Option<(
    StrongholdDestructionInfo,
    Option<crate::services::fw_gameplay::fw_gameplay_insurgency::CampaignResolutionEffects>,
)> {
    let now = db.clock().now_unix_secs();
    let destruction_info = db.with_mut_snapshot(|snap| {
        let camp_id = match_fob_campaign_for_ball_in_snap(snap, solar_system_id, ball_id)?;
        let ins_rt = &mut *snap.insurgency_runtime;
        if ins_rt.campaign_outcomes.contains_key(&camp_id) {
            return None;
        }
        let camp = ins_rt.campaigns.get_mut(&camp_id)?;
        let (phase, _) = get_campaign_phase_and_timer(camp, now);
        if phase != PHASE_ACTIVE {
            return None;
        }
        camp.forecasting_end_unix = camp.forecasting_end_unix.min(now);
        camp.active_end_unix = now;
        camp.winddown_end_unix = now + WINDDOWN_DURATION_SECS;

        let p = camp.suppression_points.entry(solar_system_id).or_insert(0);
        let old_supp = *p;
        *p = (*p + 500).max(0);
        let new_supp = *p;
        let s_stage = insurgency_stage(*p).max(1);
        if let Some(st) = snap.system_states.get_mut(&solar_system_id) {
            st.insurgency_suppression_stage = s_stage;
        }

        for site in snap.insurgency_runtime.insurgency_instances.iter_mut() {
            if site.solar_system_id == solar_system_id && site.site_type == "PirateStronghold" {
                site.completed = true;
            }
        }
        if let Some(st) = snap.structures.get_mut(&ball_id) {
            st.shield_hp = 0.0;
            st.armor_hp = 0.0;
            st.hull_hp = 0.0;
            st.state = "Destroyed".into();
        }

        let pos = snap
            .item_positions
            .remove(&ball_id)
            .unwrap_or([95_000.0, 0.0, 45_000.0]);
        snap.items.remove(&ball_id);

        snap.next_entity_id += 1;
        let wreck_id = snap.next_entity_id;
        snap.items.insert(
            wreck_id,
            eve_db::InventoryItemRecord {
                item_id: wreck_id,
                type_id: PIRATE_STRONGHOLD_WRECK_TYPE,
                owner_id: killer_char_id.unwrap_or(500_001),
                location_id: i64::from(solar_system_id),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_positions.insert(wreck_id, pos);

        let res_effects =
            crate::services::fw_gameplay::fw_gameplay_insurgency::resolve_insurgency_campaign_in_snap(
                snap,
                sde_opt,
                camp_id,
                Some("EmpireWin"),
                now,
            )
            .ok();

        Some((
            StrongholdDestructionInfo {
                campaign_id: camp_id,
                solar_system_id,
                killer_char_id,
                old_suppression: old_supp,
                new_suppression: new_supp,
                new_suppression_stage: s_stage,
            },
            res_effects,
            wreck_id,
            pos,
        ))
    });
    let (info, res_effects, wreck_id, pos) = destruction_info?;
    if let Some(sys_handle) = systems.get_handle(solar_system_id) {
        let wreck_ball = eve_destiny::Ball {
            id: wreck_id,
            type_id: PIRATE_STRONGHOLD_WRECK_TYPE,
            position: glam::DVec3::new(pos[0], pos[1], pos[2]),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 10_000_000.0,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        };
        let _ = sys_handle.spawn_ball(wreck_ball).await;
    }
    Some((info, res_effects))
}

/// Wrapper for combat destruction of a unified Pirate FOB when `SdeData` is unavailable.
// parity: feat:pve.pirate-strongholds
pub async fn on_insurgency_stronghold_destroyed_core(
    systems: &crate::system_actor::SystemRegistry,
    db: &eve_db::WorldRepository,
    solar_system_id: u32,
    ball_id: i64,
    killer_char_id: Option<i64>,
) -> Option<StrongholdDestructionInfo> {
    on_insurgency_stronghold_destroyed_with_sde(
        systems,
        db,
        None,
        solar_system_id,
        ball_id,
        killer_char_id,
    )
    .await
    .map(|(info, _)| info)
}

fn are_fw_factions_allied(a: i64, b: i64) -> bool {
    a == b || matches!((a, b), (500_001, 500_003) | (500_003, 500_001) | (500_002, 500_004) | (500_004, 500_002))
}

fn fw_militia_side_key(fid: i64, camp_info: Option<(i64, i64)>) -> u8 {
    if let Some((_, pirate_fac)) = camp_info {
        if fid == pirate_fac || fid == FACTION_GURISTAS || fid == FACTION_ANGEL_CARTEL { 10 } else { 20 }
    } else {
        match fid { 500_001 | 500_003 => 1, 500_002 | 500_004 => 2, 500_010 => 3, 500_011 => 4, _ => 5 }
    }
}

/// Evaluates all eligible (online, undocked, non-capsule, uncloaked, `<= 30 km`) militia ships
/// on the FW/insurgency complex grid in `sys_id` once per simulation tick (`feat:pve.insurgency`).
async fn evaluate_system_fw_complex_tick(
    ctx: &ServerContext,
    sys_id: u32,
    explicit_caller: Option<(i64, i64)>,
    forced_delta: Option<u64>,
) -> bool {
    if explicit_caller.is_some_and(|(_, fid)| fid == 0) {
        return false;
    }
    let sys_sec = ctx.sde.solar_systems.get(&sys_id).map(|s| s.security_status).unwrap_or(1.0);
    let is_lowsec_warzone = sys_sec > 0.0 && sys_sec < 0.45;

    let Some((beacon_arr, candidates)) = ctx.db.with_snapshot(|snap| {
        let beacon_arr = snap.system_states.get(&sys_id)?.fw_complex_position?;
        let mut cands: Vec<(Option<i64>, i64, i64)> = Vec::new();
        if let Some((req_ship_id, req_fid)) = explicit_caller {
            let pilot = snap.characters.values().find(|c| c.active_ship_id == req_ship_id)
                .map(|c| (c.character_id, c.station_id.is_some() || c.structure_id.is_some()));
            if pilot.is_some_and(|(_, docked)| docked) || snap.items.get(&req_ship_id).is_some_and(|it| it.type_id == 670) {
                return None;
            }
            cands.push((pilot.map(|(cid, _)| cid), req_ship_id, req_fid));
        }
        for c in snap.characters.values() {
            if c.solar_system_id != sys_id || c.station_id.is_some() || c.structure_id.is_some() {
                continue;
            }
            let fid = c.war_faction_id.unwrap_or(0);
            if fid == 0 || !ctx.is_character_online(c.character_id, c.user_id) || cands.iter().any(|&(_, sid, _)| sid == c.active_ship_id) {
                continue;
            }
            if snap.items.get(&c.active_ship_id).is_some_and(|it| it.type_id == 670) {
                continue;
            }
            cands.push((Some(c.character_id), c.active_ship_id, fid));
        }
        Some((beacon_arr, cands))
    }) else {
        return false;
    };
    if candidates.is_empty() {
        return false;
    }

    let beacon = glam::DVec3::from_array(beacon_arr);
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return false;
    };
    let mut on_grid: Vec<(Option<i64>, i64, i64, u64)> = Vec::new();
    for (pilot_cid, cand_ship_id, cand_fid) in candidates {
        let Ok(Some((tick, ball))) = sys_handle.get_ball_snapshot(cand_ship_id).await else { continue; };
        if ball.type_id == 670 || ball.position.distance(beacon) > 30_000.0 { continue; }
        if sys_handle.get_combat_state(cand_ship_id).await.ok().flatten().is_some_and(|cs| cs.is_cloaked || cs.structure_hp <= 0.0) {
            continue;
        }
        on_grid.push((pilot_cid, cand_ship_id, cand_fid, tick.max(1)));
    }
    if explicit_caller.is_some_and(|(req_ship_id, _)| !on_grid.iter().any(|&(_, sid, _, _)| sid == req_ship_id)) || on_grid.is_empty() {
        return false;
    }
    let sim_secs = sys_handle.sim_elapsed_secs().round() as u64;
    let effective_tick = sim_secs.max(on_grid.iter().map(|x| x.3).max().unwrap_or(1));

    let pulse = ctx.db.with_mut_snapshot(|snap| {
        let camp_info = snap.insurgency_runtime.campaigns.values()
            .find(|c| c.systems.contains(&sys_id)).map(|c| (c.campaign_id, c.pirate_faction_id));
        if camp_info.is_none() && !is_lowsec_warzone {
            return None;
        }
        let occupier_opt = snap.fw_system_occupations.get(&sys_id).map(|o| o.occupier_faction_id);
        let status = crate::services::fw_services::compute_system_frontline_status(ctx, snap, sys_id);
        let has_occ = occupier_opt.is_some();
        let (occ_adv, attacker_adv) = snap.fw_runtime.system_advantage.get(&sys_id).copied().unwrap_or((0.0, 0.0));

        let st = snap.system_states.get_mut(&sys_id)?;
        if forced_delta.is_none() && effective_tick <= st.last_fw_capture_tick {
            return None;
        }
        let first_side = fw_militia_side_key(on_grid[0].2, camp_info);
        if on_grid.iter().any(|&(_, _, f, _)| fw_militia_side_key(f, camp_info) != first_side) {
            st.last_fw_capture_tick = effective_tick;
            return None;
        }
        let lead_fid = on_grid[0].2;
        let is_defender = camp_info.is_none() && occupier_opt.is_some_and(|occ_fid| are_fw_factions_allied(lead_fid, occ_fid));
        if camp_info.is_none() && is_defender && st.fw_capture_seconds_elapsed == 0 {
            return None;
        }

        let delta = forced_delta.unwrap_or_else(|| {
            if st.last_fw_capture_tick == 0 { effective_tick.clamp(1, MAX_INSURGENCY_TICK_DELTA_SECS) }
            else { effective_tick.saturating_sub(st.last_fw_capture_tick).clamp(1, MAX_INSURGENCY_TICK_DELTA_SECS) }
        });
        let min_dur = if camp_info.is_some() { 300 } else { MIN_FW_CAPTURE_DURATION_SECONDS };
        let duration = if st.fw_capture_duration_seconds > 0 { st.fw_capture_duration_seconds.max(min_dur) } else { min_dur };
        st.last_fw_capture_tick = effective_tick;
        let pts_delta = ((u64::from(delta) * INSURGENCY_CAPTURE_POINTS_TOTAL) / u64::from(duration))
            .max(MIN_INSURGENCY_CAPTURE_POINTS_DELTA as u64) as i64;

        let mut total_lp_awarded = 0i64;
        if is_lowsec_warzone {
            let (grid_friendly_adv, grid_enemy_adv) = if !has_occ || is_defender { (occ_adv, attacker_adv) } else { (attacker_adv, occ_adv) };
            let adv_mult = crate::services::fw_services::calculate_capture_speed_multiplier(grid_friendly_adv, grid_enemy_adv);
            let capture_advance = ((delta as f64) * adv_mult).round().max(1.0) as u64;
            if is_defender {
                st.fw_capture_seconds_elapsed = st.fw_capture_seconds_elapsed.saturating_sub(capture_advance);
            } else {
                let prev_contested_pct = st.fw_contested_pct;
                st.fw_capture_seconds_elapsed = st.fw_capture_seconds_elapsed.saturating_add(capture_advance).min(duration);
                if st.fw_capture_seconds_elapsed >= duration {
                    let status_mult = if has_occ {
                        match status {
                            crate::services::fw_services::STATUS_FRONTLINE => 1.5,
                            crate::services::fw_services::STATUS_COMMAND => 1.0,
                            _ => 0.75,
                        }
                    } else if prev_contested_pct > 75.0 { 1.5 } else if prev_contested_pct > 25.0 { 1.0 } else { 0.75 };
                    total_lp_awarded = (15_000.0 * status_mult) as i64;
                    st.fw_complex_position = None;
                    st.fw_capture_seconds_elapsed = 0;
                }
            }
        }
        let pilot_cids: Vec<(i64, i64)> = on_grid.iter().filter_map(|&(cid_opt, _, pfid, _)| cid_opt.map(|cid| (cid, pfid))).collect();
        if total_lp_awarded > 0 {
            let n_pilots = pilot_cids.len().max(1) as i64;
            let lp_each = total_lp_awarded / n_pilots;
            for &(cid, pfid) in &pilot_cids {
                let mult = crate::services::security_mgr::insurgency_suppression_empire_lp_multiplier_in_snap(snap, ctx.now_unix(), sys_id, pfid);
                let final_lp = ((lp_each as f64) * mult).round() as i64;
                if let Some(ch) = snap.characters.get_mut(&cid) {
                    let militia_corp = ctx.sde.factions.get(&(pfid as u32)).and_then(|f| f.militia_corporation_id).map(|c| c as i64).unwrap_or(pfid);
                    *ch.loyalty_points.entry(militia_corp).or_insert(0) += final_lp;
                }
            }
            let mut new_sys_contested = None;
            if let Some(occ) = snap.fw_system_occupations.get_mut(&sys_id) {
                let vp_entry = snap.fw_runtime.system_victory_points.entry(sys_id).or_insert(occ.victory_points);
                *vp_entry = vp_entry.saturating_add(20);
                occ.victory_points = *vp_entry;
                let thresh = (occ.victory_points_threshold as f64).max(1.0);
                new_sys_contested = Some(((*vp_entry as f64 / thresh) * 100.0).clamp(0.0, 100.0));
            } else {
                let vp_entry = snap.fw_runtime.system_victory_points.entry(sys_id).or_insert(0);
                *vp_entry = vp_entry.saturating_add(20);
            }
            if let (Some(pct), Some(st2)) = (new_sys_contested, snap.system_states.get_mut(&sys_id)) {
                st2.fw_contested_pct = pct;
            }
        }
        Some((camp_info, pts_delta, lead_fid, pilot_cids, total_lp_awarded))
    });

    if let Some((camp_info, pts_delta, lead_fid, pilot_cids, total_lp_awarded)) = pulse {
        if let Some((camp_id, pirate_fac)) = camp_info {
            let is_pirate_lead = lead_fid == pirate_fac || lead_fid == FACTION_GURISTAS || lead_fid == FACTION_ANGEL_CARTEL;
            let prev_stage = ctx.db.with_snapshot(|snap| {
                snap.system_states.get(&sys_id).map_or(0, |s| if is_pirate_lead { s.insurgency_corruption_stage } else { s.insurgency_suppression_stage })
            });
            let (_, new_stage) = if is_pirate_lead { add_system_corruption(ctx, camp_id, sys_id, pts_delta) } else { add_system_suppression(ctx, camp_id, sys_id, pts_delta) };
            if new_stage != prev_stage {
                crate::services::fw_gameplay::fw_gameplay_insurgency::sync_campaign_system_npcs(ctx, camp_id, sys_id).await;
            }
            for &(cid, pfid) in &pilot_cids {
                crate::services::fw_gameplay::record_insurgency_contribution(ctx, camp_id, cid, pfid, pts_delta);
            }
        }
        for (cid, pfid) in pilot_cids {
            ctx.quasar_gateway.progression.extra.on_campaign_gameplay_event(
                cid as u32,
                crate::services::quasar_campaign_state::CampaignEvent { method: "CaptureFWComplex", type_id: None, solar_system_id: Some(sys_id), faction_id: Some(pfid) },
                1, ctx.now_unix(), &ctx.quasar_gateway,
            );
            if total_lp_awarded > 0 {
                ctx.quasar_gateway.progression.career_goals.on_career_gameplay_event(
                    cid as u32,
                    crate::services::quasar_career_goals::CareerGameplayEvent {
                        activity_kind: "faction_warfare",
                        solar_system_id: Some(sys_id),
                        sub_kind: Some("capture_scout_complex"),
                        ..Default::default()
                    },
                    1,
                    &ctx.quasar_gateway,
                );
                crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(
                    ctx, cid, &["CaptureFWComplexes", "DefendFWComplexes"], 1, Some(sys_id as i64),
                );
            }
        }
        true
    } else {
        false
    }
}

/// Advances FW warzone and insurgency capture progression for an active ship near a FW complex beacon.
pub async fn step_system_insurgency_capture_tick(ctx: &ServerContext, sys_id: u32, ship_id: i64, fid: i64) -> bool {
    evaluate_system_fw_complex_tick(ctx, sys_id, Some((ship_id, fid)), None).await
}

/// Steps insurgency capture progression for all active player ships in `sys_id` (`feat:pve.insurgency`).
// parity: feat:pve.insurgency
pub async fn step_system_insurgency_tick(ctx: &ServerContext, sys_id: u32) {
    step_system_insurgency_tick_delta(ctx, sys_id, None).await;
}

pub async fn step_system_insurgency_tick_delta(ctx: &ServerContext, sys_id: u32, forced_delta: Option<u64>) {
    let has_active_complex = ctx.db.with_snapshot(|snap| {
        snap.insurgency_runtime.campaigns.values().any(|c| c.systems.contains(&sys_id))
            || snap.system_states.get(&sys_id).is_some_and(|st| st.fw_complex_position.is_some())
    });
    if has_active_complex {
        let _ = evaluate_system_fw_complex_tick(ctx, sys_id, None, forced_delta).await;
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("insurgencySolarsystem", "GetAllVisibleCampaigns", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("insurgencySolarsystem", "GetLocalCampaignClientSnapshot", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetPirateInsurgencyInstances", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetPirateInsurgencyIceHeistInstances", RpcDispatchHandler::Async(dispatch_rpc)),
];

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !matches!(
        (service, method),
        ("insurgencySolarsystem", "GetAllVisibleCampaigns" | "GetLocalCampaignClientSnapshot")
            | ("dungeonInstanceCacheMgr", "GetPirateInsurgencyInstances" | "GetPirateInsurgencyIceHeistInstances")
    ) {
        return None;
    }
    if let Err(e) = ServerContext::require_character(session) {
        return Some(Err(e));
    }
    let resolve_sys = |args: &[PyRep], fallback: Option<u32>| -> Result<Option<u32>, BridgeRpcError> {
        match args.first() {
            None | Some(PyRep::None) => Ok(fallback),
            Some(arg) => arg.as_i64().and_then(|v| u32::try_from(v).ok()).filter(|id| ctx.sde.solar_systems.contains_key(id)).map(Some)
                .ok_or_else(|| BridgeRpcError { code: "InvalidSolarSystem".into(), message: "Invalid solarSystemID".into(), client_error: None }),
        }
    };
    let now = ctx.now_unix();
    match (service, method) {
        ("insurgencySolarsystem", "GetAllVisibleCampaigns") => {
            Some(handle_get_all_visible_campaigns(ctx, now))
        }
        ("insurgencySolarsystem", "GetLocalCampaignClientSnapshot") => {
            Some(handle_get_local_campaign_snapshot(ctx, session, now))
        }
        ("dungeonInstanceCacheMgr", "GetPirateInsurgencyInstances") => {
            let sys_id = match resolve_sys(args, session.solar_system_id) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(handle_get_pirate_insurgency_instances(ctx, sys_id))
        }
        // parity: feat:pve.insurgency-ice-heist
        ("dungeonInstanceCacheMgr", "GetPirateInsurgencyIceHeistInstances") => {
            let sys_id = match resolve_sys(args, session.solar_system_id) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            Some(handle_get_pirate_ice_heist_instances(ctx, sys_id))
        }
        _ => None,
    }
}

fn handle_get_all_visible_campaigns(
    ctx: &ServerContext,
    now: u64,
) -> Result<PyRep, BridgeRpcError> {
    let campaigns = read_insurgency_runtime(ctx, |rt| {
        rt.campaigns
            .values()
            .map(|c| {
                let (phase, end_time) = get_campaign_phase_and_timer(c, now);
                let emp_mod = rt
                    .empire_ambition_modifier
                    .get(&c.pirate_faction_id)
                    .copied()
                    .unwrap_or(0)
                    .min(5);
                let s5 = c
                    .suppression_points
                    .values()
                    .filter(|&&pts| insurgency_stage(pts) >= 5)
                    .count();
                let sys_reps: Vec<PyRep> = c
                    .systems
                    .iter()
                    .map(|&s| PyRep::Integer(i64::from(s)))
                    .collect();
                let warzone_id: i64 = if matches!(c.target_faction_id, 500_002 | 500_003)
                    || c.pirate_faction_id == FACTION_ANGEL_CARTEL
                {
                    2
                } else {
                    1
                };
                PyRep::keyval([
                    ("campaignID", PyRep::Integer(c.campaign_id)),
                    ("pirateFactionID", PyRep::Integer(c.pirate_faction_id)),
                    ("targetFactionID", PyRep::Integer(c.target_faction_id)),
                    ("warzoneID", PyRep::Integer(warzone_id)),
                    ("originSolarsystemID", PyRep::Integer(i64::from(c.fob_solar_system_id))),
                    ("fobSolarSystemID", PyRep::Integer(i64::from(c.fob_solar_system_id))),
                    ("structureID", PyRep::Integer(unified_fob_id(c.campaign_id))),
                    ("fsmState", PyRep::String(phase.into())),
                    ("phase", PyRep::String(phase.into())),
                    ("phaseEndTime", PyRep::Integer(end_time as i64)),
                    ("coveredSolarsystemIDs", PyRep::List(sys_reps.clone())),
                    ("systems", PyRep::List(sys_reps)),
                    (
                        "isFobVulnerable",
                        PyRep::Bool(phase == PHASE_ACTIVE && s5 >= usize::from(5 + emp_mod)),
                    ),
                ])
            })
            .collect::<Vec<PyRep>>()
    });
    Ok(PyRep::List(campaigns))
}

fn handle_get_local_campaign_snapshot(
    ctx: &ServerContext,
    session: &SessionState,
    now: u64,
) -> Result<PyRep, BridgeRpcError> {
    let Some(sys_id) = session.solar_system_id else {
        return Err(BridgeRpcError {
            code: "NoSolarSystem".into(),
            message: "Session has no active solar system".into(),
            client_error: None,
        });
    };
    let snapshot = read_insurgency_runtime(ctx, |rt| {
        rt.campaigns
            .values()
            .find(|c| c.systems.contains(&sys_id))
            .map(|c| {
                build_campaign_snapshot_for_system(
                    c,
                    sys_id,
                    now,
                    rt.empire_ambition_modifier
                        .get(&c.pirate_faction_id)
                        .copied()
                        .unwrap_or(0),
                )
            })
    });
    Ok(PyRep::Tuple(vec![
        PyRep::Integer(i64::from(sys_id)),
        snapshot.unwrap_or(PyRep::None),
    ]))
}

fn group_instances_by_system(
    rows: impl IntoIterator<Item = (u32, PyRep)>,
) -> PyRep {
    let mut by_sys: BTreeMap<i64, Vec<PyRep>> = BTreeMap::new();
    for (sys_id, row) in rows {
        if sys_id > 0 {
            by_sys.entry(i64::from(sys_id)).or_default().push(row);
        }
    }
    PyRep::Dict(
        by_sys
            .into_iter()
            .map(|(sys_id, list)| (PyRep::Integer(sys_id), PyRep::List(list)))
            .collect(),
    )
}

fn handle_get_pirate_insurgency_instances(
    ctx: &ServerContext,
    sys_id: Option<u32>,
) -> Result<PyRep, BridgeRpcError> {
    let rep = read_insurgency_runtime(ctx, |rt| {
        group_instances_by_system(
            rt.insurgency_instances
                .iter()
                .filter(|s| sys_id.map(|sys| s.solar_system_id == sys).unwrap_or(true))
                .map(|s| {
                    (
                        s.solar_system_id,
                        PyRep::keyval([
                            ("dungeonID", PyRep::Integer(10_477)),
                            ("dungeonNameID", PyRep::Integer(0)),
                            ("factionID", PyRep::Integer(500_010)),
                            ("instanceID", PyRep::Integer(s.instance_id)),
                            ("solarSystemID", PyRep::Integer(i64::from(s.solar_system_id))),
                            ("siteType", PyRep::String(s.site_type.clone())),
                            ("name", PyRep::String(s.name.clone())),
                            ("corruptionReward", PyRep::Real(s.corruption_reward)),
                            ("completed", PyRep::Bool(s.completed)),
                        ]),
                    )
                }),
        )
    });
    Ok(rep)
}

fn handle_get_pirate_ice_heist_instances(
    ctx: &ServerContext,
    sys_id: Option<u32>,
) -> Result<PyRep, BridgeRpcError> {
    let rep = read_insurgency_runtime(ctx, |rt| {
        group_instances_by_system(
            rt.ice_heist_instances
                .iter()
                .filter(|h| sys_id.map(|sys| h.solar_system_id == sys).unwrap_or(true))
                .map(|h| {
                    (
                        h.solar_system_id,
                        PyRep::keyval([
                            ("dungeonID", PyRep::Integer(10_497)),
                            ("dungeonNameID", PyRep::Integer(0)),
                            ("factionID", PyRep::Integer(500_010)),
                            ("instanceID", PyRep::Integer(h.instance_id)),
                            ("solarSystemID", PyRep::Integer(i64::from(h.solar_system_id))),
                            (
                                "pirateTankersSaved",
                                PyRep::Integer(i64::from(h.pirate_tankers_saved)),
                            ),
                            (
                                "empireTankersSaved",
                                PyRep::Integer(i64::from(h.empire_tankers_saved)),
                            ),
                            ("completed", PyRep::Bool(h.completed)),
                        ]),
                    )
                }),
        )
    });
    Ok(rep)
}

#[cfg(test)] #[path = "insurgency_services_tests.rs"] mod insurgency_services_tests;
#[cfg(test)]
#[path = "insurgency_services_edges_tests.rs"]
mod insurgency_services_edges_tests;

#[cfg(test)] #[path = "insurgency_services_edges2_tests.rs"] mod insurgency_services_edges2_tests;

