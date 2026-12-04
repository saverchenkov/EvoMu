//! Typed simulation and wall-clock domain helpers (`impl ServerContext`).

use super::context::ServerContext;
use super::notify_registry::{
    DoSimClockRebase, OnCriminalTimerUpdate, OnDisapprovalTimerUpdate, OnNpcTimerUpdate,
    OnPvpTimerUpdate, OnSystemDisapprovalFlagUpdates, OnWeaponsTimerUpdate,
};
use super::NotificationTarget;
use eve_db::clock::SimFileTime;
use eve_db::PersistedCrimeWatchState;
use eve_sde::SolarSystemId;

struct ComputedCrimewatchTimerStates {
    timers: [(i64, Option<SimFileTime>); 5],
    sigs: (i64, i64, i64, i64, i64),
    next_trig: [u64; 5],
    prev_opt: Option<(i64, i64, i64, i64, i64)>,
}

impl ServerContext {
    /// Returns the server virtual clock's current wall-clock timestamp as a typed
    /// [`eve_db::clock::WallFileTime`].
    pub fn now_blueos_wall_filetime(&self) -> eve_db::clock::WallFileTime {
        eve_db::clock::WallFileTime::from_ticks(self.now_blueos_filetime_ticks())
    }

    /// Converts a wall-clock Unix timestamp (`>= 0` seconds) into a typed
    /// [`eve_db::clock::WallFileTime`] without mixing domains.
    pub fn wall_unix_to_filetime(&self, wall_unix_secs: u64) -> eve_db::clock::WallFileTime {
        eve_db::clock::WallUnixMs::from_secs_saturating(wall_unix_secs)
            .to_wall_filetime_saturating()
    }

    /// Converts a server-virtual Unix expiry/target timestamp into client-aligned
    /// [`eve_db::clock::WallFileTime`], subtracting un-rebased `/advancetime` lead
    /// (`#1586` — used for notifications compared against `blue.os.GetWallclockTimeNow()`).
    pub fn virtual_unix_to_machonet_wall_filetime(
        &self,
        virtual_unix_secs: u64,
    ) -> eve_db::clock::WallFileTime {
        let rebased_secs = virtual_unix_secs.saturating_sub(self.unrebased_clock_offset_secs());
        self.wall_unix_to_filetime(rebased_secs)
    }

    /// Returns [`Self::now_client_sim_filetime_ticks`] wrapped in [`eve_db::clock::SimFileTime`].
    pub fn now_client_sim_filetime(&self) -> eve_db::clock::SimFileTime {
        eve_db::clock::SimFileTime::from_ticks(self.now_client_sim_filetime_ticks())
    }

    /// Returns the typed [`eve_db::clock::SimFileTime`] for `solar_system_id` via
    /// [`Self::now_system_sim_filetime_ticks`].
    pub fn now_system_sim_filetime(
        &self,
        solar_system_id: Option<u32>,
    ) -> eve_db::clock::SimFileTime {
        eve_db::clock::SimFileTime::from_ticks(self.now_system_sim_filetime_ticks(solar_system_id))
    }

    /// Resolves `(char_id, ship_id)` to a solar system if in space and returns typed
    /// [`eve_db::clock::SimFileTime`] (`#1081`, `#1196`).
    pub fn now_system_sim_filetime_for_ship(
        &self,
        char_id: i64,
        ship_id: i64,
    ) -> eve_db::clock::SimFileTime {
        eve_db::clock::SimFileTime::from_ticks(
            self.now_system_sim_filetime_ticks_for_ship(char_id, ship_id),
        )
    }

    /// Resolves an undocked character's active solar system and returns its typed
    /// [`eve_db::clock::SimFileTime`], falling back to client sim time when docked.
    pub fn now_system_sim_filetime_for_char(&self, char_id: i64) -> eve_db::clock::SimFileTime {
        let sys_opt = (char_id > 0)
            .then(|| {
                self.db.with_snapshot(|s| {
                    s.characters
                        .get(&char_id)
                        .filter(|c| c.station_id.is_none() && c.structure_id.is_none())
                        .map(|c| c.solar_system_id)
                })
            })
            .flatten();
        self.now_system_sim_filetime(sys_opt)
    }

    /// Read-only projection of `solar_system_id`'s anchored simulation clock (`SimFileTime`),
    /// returning `None` when the system has no active entry in `sim_clock_anchoring`.
    pub fn peek_system_sim_filetime(&self, solar_system_id: u32) -> Option<eve_db::clock::SimFileTime> {
        let now_wall_ft = self.now_machonet_wallclock_filetime_ticks();
        let cn = self
            .systems
            .cluster_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let &(anchor_wall_ft, anchor_sim_ft, factor) = cn.sim_clock_anchoring.get(&solar_system_id)?;
        let elapsed_wall_ft = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
        let dilated_ft = ((elapsed_wall_ft as f64) * factor.clamp(0.10, 1.0)).round() as i64;
        Some(eve_db::clock::SimFileTime::from_ticks(
            anchor_sim_ft.saturating_add(dilated_ft),
        ))
    }

    /// Anchors `solar_system_id`'s simulation clock with an explicit `(sim_time - wallclock)`
    /// millisecond offset and TiDi factor (`0.10..=1.00`) for deterministic multi-domain fixtures
    /// and clock-offset testing (`#1196`), keeping `sim_clock_anchoring`, `manual_tidi_overrides`,
    /// and live `SystemHandle` synchronized.
    pub fn anchor_system_sim_clock_with_offset_ms(
        &self,
        solar_system_id: u32,
        sim_minus_wall_ms: i64,
        tidi_factor: f64,
    ) -> eve_db::clock::SolarSystemSimClock {
        let clamped_tidi =
            eve_db::clock::SolarSystemSimClock::clamp_tidi_factor(tidi_factor).unwrap_or(1.0);
        let now_wall_ft = self.now_machonet_wall_filetime();
        let now_wall_ms = now_wall_ft.to_wall_unix_ms().unwrap_or_default();
        let sim_clock = eve_db::clock::SolarSystemSimClock::new(
            now_wall_ms,
            sim_minus_wall_ms,
            eve_db::clock::DestinyStamp::from_ticks(1),
            clamped_tidi,
        )
        .unwrap_or_else(|| {
            eve_db::clock::SolarSystemSimClock::new(
                now_wall_ms,
                0,
                eve_db::clock::DestinyStamp::from_ticks(1),
                clamped_tidi,
            )
            .expect("zero-offset SolarSystemSimClock is valid")
        });
        let anchor_wall_ft = sim_clock
            .last_wall_filetime()
            .unwrap_or(now_wall_ft)
            .as_ticks();
        let anchor_sim_ft = sim_clock.sim_filetime().as_ticks();
        self.sync_anchored_system_tidi(
            solar_system_id,
            clamped_tidi,
            anchor_wall_ft,
            anchor_sim_ft,
        );
        sim_clock
    }

    /// Maps a virtual Unix timer expiry timestamp into `solar_system_id`'s
    /// [`eve_db::clock::SimFileTime`] domain (`blue.os.GetSimTime()`), preserving zero-skew
    /// equality when the system has no simulation-clock offset or TiDi active, shifting by
    /// `(sim - wall)` when anchored, and scaling remaining wall ticks by the system's active TiDi
    /// factor (`0.10..=1.0`, `#1196`). Falls back to MachoNet client wall filetime when `None`.
    pub fn virtual_unix_expiry_to_sim_filetime_for_system(
        &self,
        solar_system_id: Option<u32>,
        expiry_unix_secs: u64,
    ) -> eve_db::clock::SimFileTime {
        let macho_exp_ft = self.virtual_unix_to_machonet_wall_filetime(expiry_unix_secs);
        if let Some(sys_id) = solar_system_id {
            let now_wall_ft = self.now_machonet_wallclock_filetime_ticks();
            let anchor_opt = {
                let cn = self
                    .systems
                    .cluster_nodes
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                cn.sim_clock_anchoring.get(&sys_id).copied()
            };
            let live_factor = self.get_system_tidi_factor(sys_id);
            let (cur_sim_ft, effective_factor) =
                if let Some((anchor_wall_ft, anchor_sim_ft, anchor_factor)) = anchor_opt {
                    let clamped_anchor_factor = anchor_factor.clamp(0.10, 1.0);
                    let elapsed_wall_ft = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
                    let dilated_ft =
                        ((elapsed_wall_ft as f64) * clamped_anchor_factor).round() as i64;
                    let sim_ft = anchor_sim_ft.saturating_add(dilated_ft);
                    let eff = if (live_factor - clamped_anchor_factor).abs()
                        >= crate::system_actor::tidi_autoscaler::TIDI_MIN_CHANGE_DELTA
                    {
                        live_factor
                    } else {
                        clamped_anchor_factor
                    };
                    (sim_ft, eff)
                } else {
                    (now_wall_ft, live_factor)
                };
            let clamped_factor = if effective_factor.is_finite() {
                effective_factor.clamp(0.10, 1.0)
            } else {
                1.0
            };
            let remaining_wall_ticks = macho_exp_ft.as_ticks().saturating_sub(now_wall_ft);
            let scaled_remaining_ticks = if clamped_factor < 1.0 {
                ((remaining_wall_ticks as f64) * clamped_factor).round() as i64
            } else {
                remaining_wall_ticks
            };
            return eve_db::clock::SimFileTime::from_ticks(
                cur_sim_ft.saturating_add(scaled_remaining_ticks),
            );
        }
        eve_db::clock::SimFileTime::from_ticks(macho_exp_ft.as_ticks())
    }

    /// Maps a virtual Unix timer expiry timestamp into `char_id`'s current [`eve_db::clock::SimFileTime`]
    /// domain (`blue.os.GetSimTime()`), resolving undocked characters to their active solar system (`#1196`).
    pub fn virtual_unix_expiry_to_sim_filetime_for_char(
        &self,
        char_id: i64,
        expiry_unix_secs: u64,
    ) -> eve_db::clock::SimFileTime {
        let space_sys_opt = (char_id > 0)
            .then(|| {
                self.db.with_snapshot(|s| {
                    s.characters
                        .get(&char_id)
                        .filter(|c| c.station_id.is_none() && c.structure_id.is_none())
                        .map(|c| c.solar_system_id)
                })
            })
            .flatten();
        self.virtual_unix_expiry_to_sim_filetime_for_system(space_sys_opt, expiry_unix_secs)
    }

    /// Returns MachoNet client wall-clock time wrapped in [`eve_db::clock::WallFileTime`].
    pub fn now_machonet_wall_filetime(&self) -> eve_db::clock::WallFileTime {
        eve_db::clock::WallFileTime::from_ticks(self.now_machonet_wallclock_filetime_ticks())
    }

    /// Projects an anchored `(anchor_wall_ft, anchor_sim_ft, factor)` simulation clock forward
    /// to `now_wall_ft` under its clamped TiDi rate (`0.10..=1.0`).
    pub(crate) fn project_anchored_sim_ft(anchor: (i64, i64, f64), now_wall_ft: i64) -> i64 {
        let (anchor_wall_ft, anchor_sim_ft, factor) = anchor;
        let elapsed_wall_ft = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
        let eff = factor.clamp(0.10, 1.0);
        let dilated_elapsed_ft = ((elapsed_wall_ft as f64) * eff).round() as i64;
        anchor_sim_ft.saturating_add(dilated_elapsed_ft)
    }

    /// Reads the live Time Dilation factor (`0.10..=1.0`, default `1.0`) for `solar_system_id`.
    pub fn get_system_tidi_factor(&self, solar_system_id: u32) -> f64 {
        if let Some((_, h)) = self
            .systems
            .active_system_handles()
            .into_iter()
            .find(|(id, _)| *id == solar_system_id)
        {
            return h.tidi_factor();
        }
        if let Some(m) = self
            .systems
            .cluster_nodes
            .read()
            .ok()
            .and_then(|cn| cn.manual_tidi_overrides.get(&solar_system_id).copied())
        {
            return m.clamp(0.10, 1.0);
        }
        self.db.with_snapshot(|snap| {
            let nid = -(7_500_000_000_000_i64.saturating_add(solar_system_id as i64));
            snap.owner_notes
                .get(&nid)
                .and_then(|n| serde_json::from_str::<f64>(&n.note).ok())
                .unwrap_or(1.0)
                .clamp(0.10, 1.0)
        })
    }

    /// Persists `solar_system_id`'s manual TiDi factor into owner-note `-75`.
    pub(crate) fn persist_system_tidi_note(&self, solar_system_id: SolarSystemId, factor: f64) {
        let now = self.now_unix();
        self.db.with_mut_snapshot(|snap| {
            let nid = -(7_500_000_000_000_i64.saturating_add(solar_system_id as i64));
            if let Ok(note) = serde_json::to_string(&factor) {
                snap.owner_notes.insert(
                    nid,
                    eve_db::OwnerNoteRecord {
                        note_id: nid,
                        character_id: -75,
                        item_id: solar_system_id as i64,
                        label: format!("tidi:{solar_system_id}"),
                        note,
                        timestamp_unix: now,
                    },
                );
            }
        });
    }

    /// Computes all 5 CrimeWatch timer slots `(state_code, Option<SimFileTime>)` for `char_id`.
    pub(crate) fn compute_crimewatch_timer_states_timers(
        &self,
        char_id: i64,
        now_unix: u64,
    ) -> [(i64, Option<SimFileTime>); 5] {
        let st = self.crimewatch.state_of(char_id).unwrap_or_default();
        self.compute_crimewatch_timer_states_with_state(char_id, &st, now_unix)
            .timers
    }

    fn compute_crimewatch_timer_states_with_state(
        &self,
        char_id: i64,
        st: &PersistedCrimeWatchState,
        now_unix: u64,
    ) -> ComputedCrimewatchTimerStates {
        let (npc_exp, dis_exp, prev_opt, trig_at) = self.db.with_snapshot(|snap| {
            let cw = &snap.combat_crimewatch_state;
            (
                cw.npc_timers.get(&char_id).copied().filter(|&exp| now_unix < exp),
                cw.disapproval_flags
                    .get(&char_id)
                    .copied()
                    .filter(|&exp| now_unix < exp),
                cw.crimewatch_timer_states.get(&char_id).copied(),
                cw.crimewatch_timer_triggered_at
                    .get(&char_id)
                    .copied()
                    .unwrap_or([0; 5]),
            )
        });
        let prev = prev_opt.unwrap_or((0, 0, 0, 0, 0));
        let mut next_trig = trig_at;
        let eval = |slot: usize,
                    prev_sig: i64,
                    exp: u64,
                    active_c: i64,
                    cd_c: i64,
                    nt: &mut [u64; 5]|
         -> (i64, Option<SimFileTime>, i64) {
            let same_exp = (prev_sig >> 40) != 0 && (prev_sig & 0xFF_FFFF_FFFF) as u64 == exp;
            let c = if same_exp {
                if now_unix > nt[slot] { cd_c } else { active_c }
            } else {
                nt[slot] = now_unix;
                active_c
            };
            let exp_sim = self.virtual_unix_expiry_to_sim_filetime_for_char(char_id, exp);
            (c, Some(exp_sim), (c << 40) | (exp as i64))
        };
        let (wc, wv, ws) = if st.is_weapon_timer_active(now_unix) {
            eval(0, prev.0, st.weapon_timer_until_unix, 101, 102, &mut next_trig)
        } else {
            next_trig[0] = 0;
            (100, None, 100)
        };
        let (pc, pv, ps) = if st.is_pvp_active(now_unix) {
            eval(1, prev.1, st.pvp_timer_until_unix, 201, 202, &mut next_trig)
        } else {
            next_trig[1] = 0;
            (200, None, 200)
        };
        let (nc, nv, ns) = if let Some(exp) = npc_exp {
            eval(2, prev.2, exp, 401, 402, &mut next_trig)
        } else {
            next_trig[2] = 0;
            (400, None, 400)
        };
        let (cc, cv, cs) = if st.is_criminal(now_unix) {
            eval(3, prev.3, st.criminal_flag_until_unix, 301, 303, &mut next_trig)
        } else if st.is_suspect(now_unix) {
            eval(3, prev.3, st.suspect_flag_until_unix, 302, 304, &mut next_trig)
        } else {
            next_trig[3] = 0;
            (300, None, 300)
        };
        let (dc, dv, ds) = if let Some(exp) = dis_exp {
            eval(4, prev.4, exp, 501, 502, &mut next_trig)
        } else {
            next_trig[4] = 0;
            (500, None, 500)
        };
        ComputedCrimewatchTimerStates {
            timers: [(wc, wv), (pc, pv), (nc, nv), (cc, cv), (dc, dv)],
            sigs: (ws, ps, ns, cs, ds),
            next_trig,
            prev_opt,
        }
    }

    fn dispatch_crimewatch_timer_updates(
        &self,
        char_id: i64,
        updates: &[(&str, i64, Option<SimFileTime>)],
    ) {
        for &(ev, code, expiry_time) in updates {
            match ev {
                "OnWeaponsTimerUpdate" => {
                    self.emit_typed(
                        NotificationTarget::Character(char_id),
                        OnWeaponsTimerUpdate {
                            state: code,
                            expiry_time,
                            do_alert: None,
                        },
                    );
                }
                "OnPvpTimerUpdate" => {
                    self.emit_typed(
                        NotificationTarget::Character(char_id),
                        OnPvpTimerUpdate {
                            state: code,
                            expiry_time,
                            do_alert: None,
                        },
                    );
                }
                "OnCriminalTimerUpdate" => {
                    self.emit_typed(
                        NotificationTarget::Character(char_id),
                        OnCriminalTimerUpdate {
                            state: code,
                            expiry_time,
                            do_alert: None,
                        },
                    );
                }
                "OnNpcTimerUpdate" => {
                    self.emit_typed(
                        NotificationTarget::Character(char_id),
                        OnNpcTimerUpdate {
                            state: code,
                            expiry_time,
                            do_alert: None,
                        },
                    );
                }
                "OnDisapprovalTimerUpdate" => {
                    self.emit_typed(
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
        &self,
        char_id: i64,
        st: &PersistedCrimeWatchState,
        now_unix: u64,
        force_reemit_active: bool,
    ) {
        let ComputedCrimewatchTimerStates {
            timers:
                [
                    (weap_code, weap_val),
                    (pvp_code, pvp_val),
                    (npc_code, npc_val),
                    (crim_code, crim_val),
                    (dis_code, dis_val),
                ],
            sigs: (weap_sig, pvp_sig, npc_sig, crim_sig, dis_sig),
            next_trig,
            prev_opt,
        } = self.compute_crimewatch_timer_states_with_state(char_id, st, now_unix);
        let prev = prev_opt.unwrap_or((0, 0, 0, 0, 0));

        let is_all_idle = weap_code == 100
            && pvp_code == 200
            && npc_code == 400
            && crim_code == 300
            && dis_code == 500;
        if prev_opt.is_none() && is_all_idle {
            return;
        }
        let new_sigs = (weap_sig, pvp_sig, npc_sig, crim_sig, dis_sig);
        if !force_reemit_active && !is_all_idle && prev_opt == Some(new_sigs) {
            let same_trig = self.db.with_snapshot(|snap| {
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
        let sys_id_opt = self.db.with_mut_snapshot(|snap| {
            if is_all_idle {
                if snap.combat_crimewatch_state.crimewatch_timer_states.contains_key(&char_id)
                    || snap
                        .combat_crimewatch_state
                        .crimewatch_timer_triggered_at
                        .contains_key(&char_id)
                {
                    let cw = snap.combat_crimewatch_state.as_inner_mut();
                    cw.crimewatch_timer_states.remove(&char_id);
                    cw.crimewatch_timer_triggered_at.remove(&char_id);
                }
            } else if snap.combat_crimewatch_state.crimewatch_timer_states.get(&char_id)
                != Some(&new_sigs)
                || snap
                    .combat_crimewatch_state
                    .crimewatch_timer_triggered_at
                    .get(&char_id)
                    != Some(&next_trig)
            {
                let cw = snap.combat_crimewatch_state.as_inner_mut();
                cw.crimewatch_timer_states.insert(char_id, new_sigs);
                cw.crimewatch_timer_triggered_at.insert(char_id, next_trig);
            }
            snap.characters.get(&char_id).map(|c| c.solar_system_id)
        });
        self.dispatch_crimewatch_timer_updates(char_id, &updates);
        if let Some(sys_id) = sys_id_opt {
            if let Some((new_idles, new_suspects, new_criminals)) = crim_transition {
                if !new_idles.is_empty() || !new_suspects.is_empty() || !new_criminals.is_empty() {
                    let _ = self.notify_system_criminal_flag_updates(
                        sys_id,
                        &new_idles,
                        &new_suspects,
                        &new_criminals,
                    );
                }
            }
            if let Some((new_idles, new_naughty)) = dis_transition {
                self.emit_typed(
                    NotificationTarget::SolarSystem(sys_id),
                    OnSystemDisapprovalFlagUpdates {
                        new_idles,
                        new_naughty_boys_and_girls: new_naughty,
                    },
                );
            }
        }
    }

    /// Emits CrimeWatch timer notifications for `char_id` from explicit `st`.
    pub(crate) fn emit_crimewatch_timer_notifications_with_state(
        &self,
        char_id: i64,
        st: &PersistedCrimeWatchState,
        now_unix: u64,
    ) {
        self.emit_crimewatch_timer_notifications_inner(char_id, st, now_unix, false);
    }

    /// Re-emits active CrimeWatch timer notifications for online in-space characters whose solar system
    /// TiDi factor transitioned (`DoSimClockRebase`), recalculating [`SimFileTime`] expiries under the new
    /// dilation rate (`#1196`). Idle non-flagged pilots are skipped without notification churn.
    pub(crate) fn reemit_active_crimewatch_timers_on_tidi_change(
        &self,
        char_ids: &[i64],
        now_unix: u64,
    ) {
        for &char_id in char_ids {
            let Some(st) = self.crimewatch.state_of(char_id) else {
                // Still check combat runtime NPC/disapproval timers when char has no crimewatch struct yet.
                let st = PersistedCrimeWatchState::default();
                self.emit_crimewatch_timer_notifications_inner(char_id, &st, now_unix, true);
                continue;
            };
            self.emit_crimewatch_timer_notifications_inner(char_id, &st, now_unix, true);
        }
    }

    /// Broadcasts `DoSimClockRebase` to online in-space pilots in `solar_system_id` and re-emits
    /// active CrimeWatch timer expiries under the updated dilation factor.
    pub(crate) fn broadcast_sim_clock_rebase_to_space_chars(
        &self,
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
            let online_cids: Vec<(i64, u64)> = self
                .db
                .online_sessions_snapshot()
                .into_iter()
                .filter_map(|(uid, _)| {
                    self.db
                        .get_online_session(uid)
                        .and_then(|os| os.character_id.map(|cid| (cid, uid)))
                })
                .collect();
            self.db.with_snapshot(|snap| {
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
            let mut cn = self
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
            self.emit_typed_with_id_type(
                NotificationTarget::Character(char_id),
                "solarsystemid2",
                DoSimClockRebase {
                    times: (
                        SimFileTime::from_ticks(old_sim_ft),
                        SimFileTime::from_ticks(new_sim_ft),
                    ),
                },
            );
        }
        self.reemit_active_crimewatch_timers_on_tidi_change(&in_space_chars, self.now_unix());
    }

    /// Synchronizes `sim_clock_anchoring`, `tidi_history_systems`, `manual_tidi_overrides`,
    /// `system_tidi_autoscalers`, and `SystemHandle` for `anchor_system_sim_clock_with_offset_ms` (`#1196`)
    /// without holding `cluster_nodes` across `self.systems` (`RANK_SERVICE_STATE 35 -> RANK_SYSTEM_REGISTRY 10`),
    /// resets stale activation clamps on explicit re-anchoring, and rebases any already-in-space pilots
    /// using the true pre-anchor simulation clock delta.
    pub fn sync_anchored_system_tidi(
        &self,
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
        let existing_handle = self.systems.get_handle(solar_system_id);
        let prev_handle_tidi = existing_handle.as_ref().map(|h| h.tidi_factor());
        let now_secs = self.now_unix() as f64;
        let now_wall_ft = self.now_machonet_wallclock_filetime_ticks();

        let (prev_sim_ft, prev_effective_factor, had_override, will_emit, rebase_gen) = {
            let mut cn = self
                .systems
                .cluster_nodes
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let (prev_sim, prev_anchor_factor) = if let Some(&prev_anchor) =
                cn.sim_clock_anchoring.get(&solar_system_id)
            {
                (
                    Self::project_anchored_sim_ft(prev_anchor, now_wall_ft),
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
            self.persist_system_tidi_note(solar_system_id, clamped_tidi);
        } else if had_override {
            self.persist_system_tidi_note(solar_system_id, 1.0);
            let _ = existing_handle
                .map(|h| h.set_tidi_factor_raw(1.0))
                .unwrap_or(prev_effective_factor);
        }
        if will_emit {
            self.broadcast_sim_clock_rebase_to_space_chars(
                solar_system_id,
                prev_sim_ft,
                anchor_sim_ft,
                rebase_gen,
            );
        }
    }
}
