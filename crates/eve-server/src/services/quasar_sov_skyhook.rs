//! `quasar_sov_skyhook` — state-backed Equinox Orbital Skyhook query handlers (`Q-8`).
//!
//! Backs `eve_public.sovereignty.skyhook.api.GetRequest`, `GetAllLocalRequest`,
//! `GetAllByCorporationRequest`, `GetSolarSystemsWithTheftVulnerableSkyhooksRequest` and
//! `GetTheftVulnerableSkyhooksInSolarSystemRequest` with skyhook structures
//! (`TYPE_ORBITAL_SKYHOOK`) plus `sov_runtime.skyhook_reagents` / `skyhook_theft_windows`.
//! No skyhook, system or reagent is synthesized: unknown skyhooks are `NOT_FOUND` and empty
//! queries return empty lists.

#![forbid(unsafe_code)]

use super::quasar_sov_hub::{
    any, caller, id_field, require_caller_roles, required_id, RpcError, TYPE_MAGMATIC_GAS,
    TYPE_ORBITAL_SKYHOOK, TYPE_SUPERIONIC_ICE,
};
use crate::quasar_gateway::{
    require_admin_role, PublicGatewayRouter, STATUS_FORBIDDEN, STATUS_NOT_FOUND,
    STATUS_UNAUTHORIZED,
};
use eve_db::{corp_roles, WorldRepository, WorldStateSnapshot};
use eve_proto::quasar::{GoogleTimestamp, WireField, WireMessage, WireValue};
use eve_sde::SdeRegistry;
use std::collections::BTreeSet;
use std::sync::Arc;

fn is_active_skyhook_struct(s: &eve_db::UpwellStructureRecord) -> bool {
    s.type_id == TYPE_ORBITAL_SKYHOOK && !s.state.eq_ignore_ascii_case("destroyed")
}

/// Skyhook reagent maturity cycle (24 hours = 86,400 seconds).
pub const SKYHOOK_MATURITY_CYCLE_SECS: u64 = 24 * 3_600;
/// Fallback hourly planetary reagent yield constant (non-reagent or unlinked planets harvest `0`).
pub const SKYHOOK_HOURLY_REAGENT_YIELD: u64 = 50;
/// Secured and unsecured bay capacities on an Orbital Skyhook (`orbitalSkyhook/const.pyj` / Quasar `Definition`).
pub const SKYHOOK_REAGENT_BAY_CAPACITY: u64 = 25_000;
/// Secured harvest split percentage (`0..=100`): `50%` matures immediately to Secure, `50%` enters Surplus.
pub const REAGENT_SECURED_PERCENTAGE: u64 = 50;

/// Maps SDE planet type to extracted Colony Reagent (`orbitalSkyhook/const.pyj`):
/// ONLY Ice (`12`) -> Superionic Ice (`81144`) and Lava (`2015`) -> Magmatic Gas (`81143`).
/// Oceanic (`2014`), Temperate (`11`), and Barren (`2016`) planets yield Workforce only.
pub fn planet_reagent_type(planet_type_id: u32) -> Option<u32> {
    match planet_type_id {
        12 => Some(TYPE_SUPERIONIC_ICE),
        2015 => Some(TYPE_MAGMATIC_GAS),
        _ => None,
    }
}

/// Nominal hourly reagent harvest yield by planet `type_id` prior to radius scaling.
///
/// `// DERIVED:` Calibrated directly to V24 client `orbitalSkyhook/resourceRichness.pyj`
/// `PLANET_ICE = (36, 40)` and `PLANET_LAVA = (763, 946)` average cutoffs; non-reagent planets yield `0`.
pub fn planet_type_base_hourly_reagent_yield(type_id: u32) -> u64 {
    match type_id {
        12 => 36,
        2015 => 763,
        _ => 0,
    }
}

/// Computes radius-scaled V24 hourly reagent harvest rate directly from `(type_id, radius_m)`.
///
/// `// DERIVED:` Log-radius curve fitted to V24 client `orbitalSkyhook/const.pyj` size classes
/// (`ICE`: `1.048M`..`18.9M`; `LAVA`: `1.46M`..`4.16M`) and `resourceRichness.pyj` cutoffs
/// (`PLANET_ICE = (36, 40)`, `PLANET_LAVA = (763, 946)`), falling back to nominal averages when
/// `radius_m <= 0`. Non-reagent planets (including Oceanic `2014`) yield `0`.
pub fn planet_hourly_reagent_yield_for_planet(type_id: u32, radius_m: f64) -> u64 {
    if radius_m <= 0.0 || !radius_m.is_finite() {
        return planet_type_base_hourly_reagent_yield(type_id);
    }
    match type_id {
        12 => {
            let t = ((radius_m.ln() - 1_048_577.0f64.ln())
                / (18_900_000.0f64.ln() - 1_048_577.0f64.ln()))
            .clamp(0.0, 1.35);
            (22.0 + 18.0 * t).round() as u64
        }
        2015 => {
            let t = ((radius_m.ln() - 1_460_000.0f64.ln())
                / (4_160_000.0f64.ln() - 1_460_000.0f64.ln()))
            .clamp(0.0, 1.4);
            (520.0 + 426.0 * t).round() as u64
        }
        _ => 0,
    }
}

/// Computes V24 per-planet hourly reagent harvest yield from SDE celestial type and radius.
pub fn planet_hourly_reagent_yield(
    sde: &SdeRegistry,
    planet_id: Option<i64>,
    sys_id: Option<u32>,
    _reagent_type: u32,
) -> u64 {
    let (Some(pid), Some(sys)) = (planet_id, sys_id) else {
        return 0;
    };
    let Some(planet) = sde
        .celestials_in_system_slice(sys)
        .iter()
        .find(|c| c.celestial_id == pid)
    else {
        return 0;
    };
    planet_hourly_reagent_yield_for_planet(planet.type_id, planet.radius)
}

/// Computes the next 2-hour Skyhook reagent theft vulnerability window `(start, start + 7_200)`
/// every 3–4 days (`72h..=96h`) centered around the defender corporation's configured `reinforce_hour`
/// (`Orbital_Skyhook.md`).
pub fn next_skyhook_theft_window(
    skyhook_id: i64,
    prev_start: u64,
    reinforce_hour: Option<u8>,
    now_unix: u64,
) -> (u64, u64) {
    let mut start = prev_start;
    let mut cycle = 0u64;
    while start.saturating_add(7_200) <= now_unix || cycle == 0 {
        let hash = (skyhook_id.unsigned_abs())
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(cycle.saturating_add(1).wrapping_mul(1_442_695_040_888_963_407));
        let days = if (hash >> 8) % 2 == 0 { 3 } else { 4 };
        let mut next = start.saturating_add(days * 86_400);
        if let Some(rh) = reinforce_hour {
            // Align to UTC day boundary + defender reinforce_hour ± 1h bell jitter, clamped inside 3–4d cadence.
            let day_base = (next / 86_400) * 86_400;
            let jitter_secs = match hash % 3 {
                0 => -3_600i64,
                1 => 0i64,
                _ => 3_600i64,
            };
            let target = (day_base as i64)
                .saturating_add(i64::from(rh % 24) * 3_600)
                .saturating_add(jitter_secs)
                .max(0) as u64;
            if target >= start.saturating_add(259_200) && target <= start.saturating_add(345_600) {
                next = target;
            }
        }
        start = next;
        cycle = cycle.saturating_add(1);
        if cycle > 10_000 {
            let interval = 302_400u64;
            start = prev_start + ((now_unix.saturating_sub(prev_start) / interval) + 1) * interval;
            break;
        }
    }
    (start, start.saturating_add(7_200))
}

/// Rolls an expired 2-hour Skyhook theft window forward to its next 3–4 day window and clears stale hackable state.
pub fn advance_skyhook_theft_window_in_snap(
    snap: &mut WorldStateSnapshot,
    skyhook_id: i64,
    now_unix: u64,
) -> Option<(u64, u64)> {
    let reinforce_hour = snap
        .structures
        .get(&skyhook_id)
        .and_then(|st| snap.corp_governance.get(&st.owner_corp_id))
        .map(|g| g.reinforce_hour);
    let sov_rt = &mut *snap.sov_runtime;
    let window = sov_rt.skyhook_theft_windows.get_mut(&skyhook_id)?;
    if now_unix >= window.1 {
        *window = next_skyhook_theft_window(skyhook_id, window.0, reinforce_hour, now_unix);
        if now_unix < window.0 {
            sov_rt.skyhook_hackable.insert(skyhook_id, false);
        }
    }
    Some(*window)
}

/// Advances hourly planetary reagent harvesting into `insecure_qty` and linear 24h maturity from
/// `insecure_qty` into `secure_qty` using persisted `(batch_qty, rem)` remainder state so 1 Hz
/// ticks never integer-truncate maturity progress, and advances expired 3–4 day theft windows.
pub fn advance_skyhook_reagents_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    skyhook_id: i64,
    now_unix: u64,
) -> Option<(u32, u64, u64)> {
    let is_active = snap
        .sov_runtime
        .skyhook_active
        .get(&skyhook_id)
        .copied()
        .unwrap_or(true)
        && snap
            .structures
            .get(&skyhook_id)
            .is_none_or(|st| !st.state.eq_ignore_ascii_case("destroyed"));

    let mut harvested_now = 0u64;
    if is_active {
        if let Some(&(bay_reagent_type, _, _, bay_ts)) =
            snap.sov_runtime.skyhook_reagent_bays.get(&skyhook_id)
        {
            let planet_id = snap.sov_runtime.skyhook_planets.get(&skyhook_id).copied();
            let sys_id = snap.structures.get(&skyhook_id).map(|s| s.solar_system_id);
            let hourly_yield =
                planet_hourly_reagent_yield(sde, planet_id, sys_id, bay_reagent_type);
            let last_h = snap
                .sov_runtime
                .skyhook_last_harvest_unix
                .entry(skyhook_id)
                .or_insert(if bay_ts > 0 { bay_ts } else { now_unix });
            if now_unix >= last_h.saturating_add(3_600) {
                let hours = (now_unix - *last_h) / 3_600;
                *last_h = last_h.saturating_add(hours * 3_600);
                harvested_now = hours.saturating_mul(hourly_yield);
            }
        }
    }

    let (reagent_type, mut secure_qty, mut insecure_qty, mut last_ts) =
        snap.sov_runtime.skyhook_reagent_bays.get(&skyhook_id).copied()?;
    if last_ts == 0 {
        last_ts = now_unix;
    }
    let elapsed = now_unix.saturating_sub(last_ts);
    let (mut batch_qty, mut rem) = snap
        .sov_runtime
        .skyhook_maturity_rem
        .get(&skyhook_id)
        .copied()
        .unwrap_or((0, 0));

    if elapsed > 0 && insecure_qty > 0 {
        if batch_qty == 0 {
            batch_qty = insecure_qty;
        }
        let cycle = u128::from(SKYHOOK_MATURITY_CYCLE_SECS);
        let numer = u128::from(batch_qty)
            .saturating_mul(u128::from(elapsed))
            .saturating_add(rem);
        let cap_matured = (numer / cycle)
            .min(u128::from(insecure_qty))
            .min(u128::from(SKYHOOK_REAGENT_BAY_CAPACITY.saturating_sub(secure_qty))) as u64;
        insecure_qty -= cap_matured;
        secure_qty = secure_qty.saturating_add(cap_matured);
        if insecure_qty == 0 {
            batch_qty = 0;
            rem = 0;
        } else {
            rem = numer % cycle;
        }
    }
    if harvested_now > 0 {
        let to_secure = (harvested_now.saturating_mul(REAGENT_SECURED_PERCENTAGE)) / 100;
        let to_surplus = harvested_now - to_secure;
        let sec_room = SKYHOOK_REAGENT_BAY_CAPACITY.saturating_sub(secure_qty);
        let sec_add = to_secure.min(sec_room);
        let sec_spill = to_secure - sec_add;
        secure_qty = secure_qty.saturating_add(sec_add);

        let desired_insec = to_surplus.saturating_add(sec_spill);
        let insec_room = SKYHOOK_REAGENT_BAY_CAPACITY.saturating_sub(insecure_qty);
        let insec_add = desired_insec.min(insec_room);
        let insec_spill = desired_insec - insec_add;
        insecure_qty = insecure_qty.saturating_add(insec_add);

        if insec_spill > 0 {
            let extra_sec_room = SKYHOOK_REAGENT_BAY_CAPACITY.saturating_sub(secure_qty);
            secure_qty = secure_qty.saturating_add(insec_spill.min(extra_sec_room));
        }
        batch_qty = insecure_qty;
    }
    last_ts = now_unix;

    snap.sov_runtime
        .skyhook_reagent_bays
        .insert(skyhook_id, (reagent_type, secure_qty, insecure_qty, last_ts));
    snap.sov_runtime
        .skyhook_maturity_rem
        .insert(skyhook_id, (batch_qty, rem));
    snap.sov_runtime
        .skyhook_reagents
        .insert(skyhook_id, (reagent_type, secure_qty.saturating_add(insecure_qty)));
    let _ = advance_skyhook_theft_window_in_snap(snap, skyhook_id, now_unix);
    Some((reagent_type, secure_qty, insecure_qty))
}

fn is_skyhook(snap: &WorldStateSnapshot, id: i64) -> bool {
    snap.structures.get(&id).is_some_and(is_active_skyhook_struct)
}

fn advance_skyhook_state_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    id: i64,
    now: u64,
) {
    let _ = advance_skyhook_reagents_in_snap(snap, sde, id, now);
    let _ = advance_skyhook_theft_window_in_snap(snap, id, now);
}

/// `(start, end)` of the skyhook's scheduled theft window when active and open at `now`.
fn open_window(snap: &WorldStateSnapshot, id: i64, now: u64) -> Option<(u64, u64)> {
    if !is_skyhook(snap, id) {
        return None;
    }
    snap.sov_runtime
        .skyhook_theft_windows
        .get(&id)
        .copied()
        .filter(|(start, end)| *start <= now && now < *end)
}

fn wire_submsg_u64(field_number: u32, value: u64) -> WireField {
    WireField {
        field_number,
        value: WireValue::LengthDelimited(
            WireMessage {
                fields: vec![WireField {
                    field_number: 1,
                    value: WireValue::Varint(value),
                }],
            }
            .encode(),
        ),
    }
}

#[derive(Clone, Copy)]
enum SkyhookWireMode {
    /// `skyhook.api.GetResponse`: `ReagentSimulation(1=reagent, 5=reagent_type)`, `ReagentDefinition(1=reagent, 5=reagent_type)`.
    GetResponse,
    /// `skyhook.api.GetAllLocalResponse`: `ReagentSimulation(1=reagent, 5=reagent_type)`, `ReagentDefinition(1=reagent, 3=reagent_type)`.
    GetAllLocal,
    /// `skyhook.api.GetAllByCorporationResponse`: `ReagentSimulation(1=reagent_type)`, `ReagentDefinition(1=reagent_type)`.
    GetAllByCorporation,
}

/// Encodes the shared skyhook body using `GetResponse` field numbers (`quasar_sov_skyhook` tests).
fn encode_skyhook(snap: &WorldStateSnapshot, sde: &SdeRegistry, id: i64, now: u64) -> Vec<u8> {
    encode_skyhook_with_mode(snap, sde, id, now, SkyhookWireMode::GetResponse)
}

/// Encodes a `Skyhook` proto body matching the response-specific descriptor field tags in
/// `eve_public.sovereignty.skyhook.api.requests_pb2`:
/// `skyhook(1)`, `reagent_simulations(2)`, `active(3)`, `reagent_definitions(4)`,
/// `theft_vulnerability(5)`, `workforce(7)`, and `planet_resources_definitions_version(8)`.
fn encode_skyhook_with_mode(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    id: i64,
    now: u64,
    mode: SkyhookWireMode,
) -> Vec<u8> {
    let mut fields = vec![wire_submsg_u64(1, id as u64)];
    let planet_id = snap.sov_runtime.skyhook_planets.get(&id).copied();
    let sys_id = snap.structures.get(&id).map(|s| s.solar_system_id);
    if let Some((reagent_type, stock)) = snap.sov_runtime.skyhook_reagents.get(&id).copied() {
        let (sec_stock, insec_stock, sim_ts) = snap
            .sov_runtime
            .skyhook_reagent_bays
            .get(&id)
            .copied()
            .map(|(_, sec, insec, ts)| (sec, insec, if ts > 0 { ts } else { now }))
            .unwrap_or((stock, 0, now));
        let sim = WireMessage {
            fields: vec![
                WireField {
                    field_number: 1,
                    value: WireValue::Varint(sec_stock),
                },
                WireField {
                    field_number: 2,
                    value: WireValue::Varint(insec_stock),
                },
                wire_submsg_u64(3, sim_ts),
            ],
        }
        .encode();
        let maturation_or_harvest = |amt: u64| {
            WireMessage {
                fields: vec![
                    WireField {
                        field_number: 1,
                        value: WireValue::Varint(amt),
                    },
                    wire_submsg_u64(2, sim_ts),
                ],
            }
            .encode()
        };
        let mut sim_fields = vec![
            wire_submsg_u64(1, u64::from(reagent_type)),
            WireField {
                field_number: 2,
                value: WireValue::LengthDelimited(maturation_or_harvest(insec_stock)),
            },
            WireField {
                field_number: 3,
                value: WireValue::LengthDelimited(maturation_or_harvest(sec_stock)),
            },
            WireField {
                field_number: 4,
                value: WireValue::LengthDelimited(sim),
            },
        ];
        if !matches!(mode, SkyhookWireMode::GetAllByCorporation) {
            sim_fields.push(wire_submsg_u64(5, u64::from(reagent_type)));
        }
        let r = WireMessage { fields: sim_fields }.encode();
        fields.push(WireField {
            field_number: 2,
            value: WireValue::LengthDelimited(r),
        });

        let hourly_yield = planet_hourly_reagent_yield(sde, planet_id, sys_id, reagent_type);
        let amt = WireMessage {
            fields: vec![
                WireField {
                    field_number: 1,
                    value: WireValue::Varint(hourly_yield),
                },
                WireField {
                    field_number: 2,
                    value: WireValue::Varint(3_600),
                },
                WireField {
                    field_number: 3,
                    value: WireValue::Varint(REAGENT_SECURED_PERCENTAGE),
                },
                WireField {
                    field_number: 4,
                    value: WireValue::Varint(SKYHOOK_REAGENT_BAY_CAPACITY),
                },
                WireField {
                    field_number: 5,
                    value: WireValue::Varint(SKYHOOK_REAGENT_BAY_CAPACITY),
                },
            ],
        }
        .encode();
        let mut def_fields = vec![
            wire_submsg_u64(1, u64::from(reagent_type)),
            WireField {
                field_number: 2,
                value: WireValue::LengthDelimited(amt),
            },
        ];
        match mode {
            SkyhookWireMode::GetResponse => def_fields.push(wire_submsg_u64(5, u64::from(reagent_type))),
            SkyhookWireMode::GetAllLocal => def_fields.push(wire_submsg_u64(3, u64::from(reagent_type))),
            SkyhookWireMode::GetAllByCorporation => {}
        }
        let r_def = WireMessage { fields: def_fields }.encode();
        fields.push(WireField {
            field_number: 4,
            value: WireValue::LengthDelimited(r_def),
        });
    }
    let is_destroyed = snap
        .structures
        .get(&id)
        .is_some_and(|s| s.state.eq_ignore_ascii_case("destroyed"));
    let active = !is_destroyed && snap.sov_runtime.skyhook_active.get(&id).copied().unwrap_or(true);
    fields.push(WireField {
        field_number: 3,
        value: WireValue::Varint(u64::from(active)),
    });
    let theft_fields = match snap.sov_runtime.skyhook_theft_windows.get(&id).copied() {
        Some((start, end)) if !is_destroyed => vec![
            WireField {
                field_number: 1,
                value: WireValue::Varint(u64::from(start <= now && now < end)),
            },
            wire_submsg_u64(2, start),
            wire_submsg_u64(3, end),
        ],
        _ => vec![WireField {
            field_number: 1,
            value: WireValue::Varint(0),
        }],
    };
    fields.push(WireField {
        field_number: 5,
        value: WireValue::LengthDelimited(WireMessage { fields: theft_fields }.encode()),
    });
    let wf_amount = match (planet_id, sys_id) {
        (Some(pid), Some(sys_id)) if active => sde
            .celestials_in_system_slice(sys_id)
            .iter()
            .find(|c| c.celestial_id == pid)
            .map(|c| {
                let mut w = super::quasar_sov_hub::planet_yield_for_planet(c.type_id, c.radius).1;
                if w > 0 {
                    let siphoned: u64 = snap
                        .sov_runtime
                        .mercenary_dens
                        .values()
                        .filter(|d| {
                            d.solar_system_id == sys_id && d.enabled && d.planet_id == pid
                        })
                        .map(|d| {
                            let stage = super::quasar_sov_mercden::stage_for_level(d.anarchy_level);
                            let pct = super::quasar_sov_mercden::anarchy_workforce_disruption_pct(
                                stage,
                            );
                            (w * pct) / 100
                        })
                        .sum();
                    w = w.saturating_sub(siphoned);
                }
                w
            })
            .unwrap_or(0),
        _ => 0,
    };
    let wf = if wf_amount > 0 {
        WireField {
            field_number: 1,
            value: WireValue::Varint(wf_amount),
        }
    } else {
        WireField {
            field_number: 2,
            value: WireValue::Varint(1),
        }
    };
    fields.push(WireField {
        field_number: 7,
        value: WireValue::LengthDelimited(WireMessage { fields: vec![wf] }.encode()),
    });
    if planet_id.is_some() {
        fields.push(wire_submsg_u64(8, 1));
    }
    WireMessage { fields }.encode()
}

fn sorted_skyhooks(snap: &WorldStateSnapshot, pred: impl Fn(&eve_db::UpwellStructureRecord) -> bool) -> Vec<i64> {
    let mut ids: Vec<i64> = snap
        .structures
        .values()
        .filter(|s| is_active_skyhook_struct(s) && pred(s))
        .map(|s| s.structure_id)
        .collect();
    ids.sort_unstable();
    ids
}

/// Registers skyhook query handlers.
pub fn register_query_handlers(router: &PublicGatewayRouter, _db: Arc<WorldRepository>, sde: Arc<SdeRegistry>) {
    {
        let sde = Arc::clone(&sde);
        router.register_db_handler(
            "eve_public.sovereignty.skyhook.api.GetRequest",
            Arc::new(move |ctx, db, _any, dyn_msg| {
                let id = required_id(dyn_msg, 1, "Skyhook")?;
                let now = ctx.now_unix();
                let body = db.try_with_mut_snapshot(|snap| {
                    if !is_skyhook(snap, id) {
                        return Err::<Vec<u8>, RpcError>((STATUS_NOT_FOUND, format!("Skyhook {id} not found")));
                    }
                    advance_skyhook_state_in_snap(snap, &sde, id, now);
                    Ok(encode_skyhook(snap, &sde, id, now))
                })?;
                Ok(any("eve_public.sovereignty.skyhook.api.GetResponse", body))
            }),
        );
    }
    {
        let sde = Arc::clone(&sde);
        router.register_db_handler(
            "eve_public.sovereignty.skyhook.api.GetAllLocalRequest",
            Arc::new(move |ctx, db, _any, _dyn_msg| {
                let cid = ctx
                    .effective_character_id()
                    .ok_or((STATUS_UNAUTHORIZED, "Authenticated character required".to_string()))? as i64;
                let now = ctx.now_unix();
                let out = db.try_with_mut_snapshot(|snap| {
                    let sys = snap
                        .characters
                        .get(&cid)
                        .map(|c| c.solar_system_id)
                        .ok_or((STATUS_NOT_FOUND, format!("Character {cid} not found")))?;
                    let mut builder = eve_proto::pb::message(
                        "eve_public.sovereignty.skyhook.api.GetAllLocalResponse",
                    )
                    .set("solar_system.sequential", u64::from(sys));
                    for id in sorted_skyhooks(snap, |s| s.solar_system_id == sys) {
                        advance_skyhook_state_in_snap(snap, &sde, id, now);
                        builder = builder.add(
                            "skyhooks",
                            eve_proto::pb::raw_message(encode_skyhook_with_mode(
                                snap,
                                &sde,
                                id,
                                now,
                                SkyhookWireMode::GetAllLocal,
                            )),
                        );
                    }
                    builder.encode_or_internal_err()
                })?;
                Ok(any("eve_public.sovereignty.skyhook.api.GetAllLocalResponse", out))
            }),
        );
    }
    {
        let sde = Arc::clone(&sde);
        router.register_db_handler(
            "eve_public.sovereignty.skyhook.api.GetAllByCorporationRequest",
            Arc::new(move |ctx, db, _any, dyn_msg| {
                let corp = required_id(dyn_msg, 1, "Corporation")?;
                let now = ctx.now_unix();
                let out = db.try_with_mut_snapshot(|snap| {
                    if require_admin_role(ctx).is_err() {
                        let c = caller(ctx, snap)?;
                        if c.corp != corp {
                            return Err::<Vec<u8>, RpcError>((
                                STATUS_FORBIDDEN,
                                format!("Skyhooks of corporation {corp} are not owned by your corporation"),
                            ));
                        }
                        require_caller_roles(
                            &c,
                            corp_roles::ROLE_DIRECTOR
                                | corp_roles::ROLE_STATION_MANAGER
                                | corp_roles::ROLE_CONFIG_EQUIPMENT,
                            "query corporation skyhooks",
                        )?;
                    }
                    let mut builder = eve_proto::pb::message(
                        "eve_public.sovereignty.skyhook.api.GetAllByCorporationResponse",
                    );
                    for id in sorted_skyhooks(snap, |s| s.owner_corp_id == corp) {
                        advance_skyhook_state_in_snap(snap, &sde, id, now);
                        builder = builder.add(
                            "skyhooks",
                            eve_proto::pb::raw_message(encode_skyhook_with_mode(
                                snap,
                                &sde,
                                id,
                                now,
                                SkyhookWireMode::GetAllByCorporation,
                            )),
                        );
                    }
                    builder.encode_or_internal_err()
                })?;
                Ok(any("eve_public.sovereignty.skyhook.api.GetAllByCorporationResponse", out))
            }),
        );
    }
    {
        let sde = Arc::clone(&sde);
        router.register_db_handler(
            "eve_public.sovereignty.skyhook.api.GetSolarSystemsWithTheftVulnerableSkyhooksRequest",
            Arc::new(move |ctx, db, _any, _dyn_msg| {
                let now = ctx.now_unix();
                let systems: BTreeSet<u32> = db.with_mut_snapshot(|snap| {
                    let ids = sorted_skyhooks(snap, |_| true);
                    for &id in &ids {
                        advance_skyhook_state_in_snap(snap, &sde, id, now);
                    }
                    ids.into_iter()
                        .filter(|id| open_window(snap, *id, now).is_some())
                        .filter_map(|id| snap.structures.get(&id).map(|s| s.solar_system_id))
                        .collect()
                });
                let mut out = Vec::new();
                for s in systems {
                    id_field(1, u64::from(s), &mut out);
                }
                Ok(any("eve_public.sovereignty.skyhook.api.GetSolarSystemsWithTheftVulnerableSkyhooksResponse", out))
            }),
        );
    }
    {
        let sde = Arc::clone(&sde);
        router.register_db_handler(
            "eve_public.sovereignty.skyhook.api.GetTheftVulnerableSkyhooksInSolarSystemRequest",
            Arc::new(move |ctx, db, _any, dyn_msg| {
                let sys = required_id(dyn_msg, 1, "Solar system")? as u32;
                let now = ctx.now_unix();
                db.with_mut_snapshot(|snap| {
                    let mut builder = eve_proto::pb::message(
                        "eve_public.sovereignty.skyhook.api.GetTheftVulnerableSkyhooksInSolarSystemResponse",
                    );
                    for id in sorted_skyhooks(snap, |s| s.solar_system_id == sys) {
                        advance_skyhook_state_in_snap(snap, &sde, id, now);
                        if let Some((start, end)) = open_window(snap, id, now) {
                            builder = builder.add_with("skyhooks", |v| {
                                v.set("skyhook.sequential", id as u64)
                                    .set("expiry", GoogleTimestamp::from_unix(end as i64, 0))
                                    .set("start", GoogleTimestamp::from_unix(start as i64, 0))
                            });
                        }
                    }
                    builder.to_any_or_internal_err()
                })
            }),
        );
    }
}

#[cfg(test)]
#[path = "quasar_sov_skyhook_tests.rs"]
mod quasar_sov_skyhook_tests;

#[path = "quasar_sov_skyhook_cov_unit_tests.rs"]
#[cfg(test)]
mod quasar_sov_skyhook_cov_unit_tests;

#[cfg(test)]
#[path = "r8_shard_c_security_regression_tests.rs"]
mod r8_shard_c_security_regression_tests;


