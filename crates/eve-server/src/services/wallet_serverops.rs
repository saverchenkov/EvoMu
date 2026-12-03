//! `wallet_serverops` — personal wallet transfers, CSPA charge settings, and cluster/server-ops
//! endpoints the V24 client calls during normal operation.
//!
//! Handles:
//! - `account.GiveCash(toID, amount, reason)` — player donation with both journals + `OnAccountChange`
//! - `account.SetContactCost(cost)` / `account.GetDefaultContactCost()` — CSPA charge for strangers
//! - `machoNet.GetClusterGameStatisticsForClient()` — online pilot counts per solar system
//! - `pingService.Ping()` — latency probe answered with the authoritative server blue time
//! - client telemetry sinks: `eventLog`, `clientStatLogger`, `alert`, `infoGatheringMgr`, `eveguard_report`
//! - `localizationServer.GetAllTextChanges()` — server-side text overrides (none configured)
//! - `FastCheckoutService` — real-money PLEX checkout, served as disabled (no payment provider)

#![forbid(unsafe_code)]

use super::wallet_services_ext;
pub use super::wallet_services_ext::*;
pub use super::serverops_cluster::*;

use crate::router::{NotificationTarget, RpcArgs, ServerContext};
use eve_db::{InventoryFlag, IskCents, WorldStateSnapshot};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ItemQty, ItemQtyError, PyRep};
use std::collections::{BTreeMap, HashMap};
use tracing::debug;

fn rpc_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError { code: code.into(), message: message.into(), client_error: None }
}

fn enforce_caller_ship_not_cloaked(
    ctx: &ServerContext,
    session: &SessionState,
    message: &str,
) -> Result<(), BridgeRpcError> {
    crate::services::inventory_fitting::fitting_module_cycles::enforce_ship_not_cloaked_sync(
        ctx,
        session.solar_system_id,
        session.ship_id,
        crate::services::inventory_fitting::fitting_module_cycles::CloakGuardScope::AnyCloakIncludingGate,
        message,
    )
}

fn check_starbase_corp_role(
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    corp_id: i64,
    role_mask: u64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if session.has_gm_role() {
        return Ok(());
    }
    if corp_id <= 0 {
        return Err(rpc_err(
            "RoleNotAuthorized",
            "Starbase operations require player corporation membership",
        ));
    }
    let (is_ceo, eff_roles) =
        snap.effective_corp_roles_at_db(corp_id, char_id, None, now_unix);
    if is_ceo || (eff_roles & role_mask) != 0 {
        Ok(())
    } else {
        Err(rpc_err(
            "RoleNotAuthorized",
            "Starbase operations require Director or Starbase role",
        ))
    }
}

fn check_starbase_auth_with_mask(
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    structure_id: i64,
    role_mask: u64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if session.has_gm_role() { return Ok(()); }
    let owner_corp = snap.structures.get(&structure_id).map(|s| s.owner_corp_id)
        .or_else(|| snap.items.get(&structure_id).map(|i| i.owner_id))
        .ok_or_else(|| rpc_err("StructureNotFound", format!("Starbase structure {structure_id} not found")))?;
    let char_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    if owner_corp != char_corp && !(char_id > 0 && owner_corp == char_id) {
        return Err(rpc_err("NotStarbaseOwner", format!("Structure {structure_id} owned by {owner_corp}, caller belongs to {char_corp}")));
    }
    if owner_corp == char_id { return Ok(()); }
    check_starbase_corp_role(snap, session, char_id, char_corp, role_mask, now_unix)
}

fn check_starbase_auth(
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    structure_id: i64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    check_starbase_auth_with_mask(
        snap,
        session,
        char_id,
        structure_id,
        eve_db::corp_roles::ROLE_DIRECTOR
            | eve_db::corp_roles::ROLE_STARBASE_CONFIG
            | eve_db::corp_roles::ROLE_INFRASTRUCTURE_TACTICIAN,
        now_unix,
    )
}

fn check_starbase_fuel_auth(
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    structure_id: i64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    check_starbase_auth_with_mask(
        snap,
        session,
        char_id,
        structure_id,
        eve_db::corp_roles::ROLE_DIRECTOR
            | eve_db::corp_roles::ROLE_STARBASE_CONFIG
            | eve_db::corp_roles::ROLE_INFRASTRUCTURE_TACTICIAN
            | eve_db::corp_roles::ROLE_STARBASE_CARETAKER,
        now_unix,
    )
}

fn check_starbase_defense_auth(
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    structure_id: i64,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    check_starbase_auth_with_mask(
        snap,
        session,
        char_id,
        structure_id,
        eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_INFRASTRUCTURE_TACTICIAN,
        now_unix,
    )
}

fn compute_starbase_consumption_factor(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    tower_id: i64,
) -> (f64, u32, u32) {
    let char_rec = snap.characters.get(&char_id);
    let fallback_sys = session
        .solar_system_id
        .or_else(|| char_rec.map(|c| c.solar_system_id))
        .unwrap_or(0);
    let fallback_corp = session
        .corporation_id
        .or_else(|| char_rec.map(|c| c.corporation_id))
        .unwrap_or(0);
    let (sys_id, owner_id, tower_type_id) = snap
        .structures
        .get(&tower_id)
        .map(|s| (s.solar_system_id, s.owner_corp_id, s.type_id))
        .or_else(|| {
            snap.items.get(&tower_id).map(|i| {
                (
                    u32::try_from(i.location_id).unwrap_or(fallback_sys),
                    i.owner_id,
                    i.type_id,
                )
            })
        })
        .unwrap_or((fallback_sys, fallback_corp, 12_235));
    let tower_corp_id = if snap.corporations.contains_key(&owner_id) {
        owner_id
    } else {
        snap.characters
            .get(&owner_id)
            .map(|c| c.corporation_id)
            .unwrap_or(owner_id)
    };
    let tower_ally = snap
        .corporations
        .get(&tower_corp_id)
        .and_then(|c| c.alliance_id);
    let sov_ally = snap
        .system_states
        .get(&sys_id)
        .and_then(|st| st.sov_alliance_id);
    let has_fuel_table = ctx
        .sde
        .control_tower_resources_for_purpose(tower_type_id, 1)
        .map(|rows| !rows.is_empty())
        .unwrap_or(false)
        || ctx.sde.types.contains_key(&tower_type_id);
    let factor = match (has_fuel_table, sov_ally, tower_ally) {
        (true, Some(s), Some(t)) if s == t && s > 0 => 0.75,
        _ => 1.0,
    };
    (factor, sys_id, tower_type_id)
}

fn compute_silo_capacity(ctx: &ServerContext, snap: &WorldStateSnapshot, item_id: i64) -> f64 {
    if let Some(it) = snap.items.get(&item_id) {
        if let Some(&dyn_cap) = it.dynamic_attributes.get(&eve_sde::attr_ids::CAPACITY) {
            if dyn_cap > 0.0 {
                return dyn_cap;
            }
        }
        let base_cap = ctx
            .sde
            .types
            .get(&it.type_id)
            .map(|t| t.capacity)
            .filter(|&c| c > 0.0)
            .unwrap_or(20_000.0);
        let parent_tower_type = snap
            .structures
            .get(&it.location_id)
            .map(|s| s.type_id)
            .or_else(|| snap.items.get(&it.location_id).map(|p| p.type_id));
        let bonus_pct = parent_tower_type
            .and_then(|tid| ctx.sde.types.get(&tid))
            .and_then(|t| t.default_attributes.get(&757).copied())
            .unwrap_or(0.0);
        return base_cap * (1.0 + (bonus_pct / 100.0).max(0.0));
    }
    if let Some(st) = snap.structures.get(&item_id) {
        if let Some(cap) = ctx
            .sde
            .types
            .get(&st.type_id)
            .map(|t| t.capacity)
            .filter(|&c| c > 0.0)
        {
            return cap;
        }
    }
    20_000.0
}

const MAX_STARBASE_PERM_FLAG_CHARS: usize = 32;
const MAX_STARBASE_PERM_FLAG_BYTES: usize = 64;
const MAX_STARBASE_PASSWORD_CHARS: usize = 128;
const MAX_STARBASE_PASSWORD_BYTES: usize = 256;

fn perm_rep_to_flag(rep: &PyRep) -> Result<Option<String>, BridgeRpcError> {
    match rep {
        PyRep::None => Ok(None),
        PyRep::String(_) | PyRep::Bytes(_) => {
            let s = crate::router::check_str_rep_max(
                rep,
                "permFlag",
                MAX_STARBASE_PERM_FLAG_CHARS,
                MAX_STARBASE_PERM_FLAG_BYTES,
            )?;
            Ok(Some(s.to_string()))
        }
        _ => Ok(perm_int_to_flag(rep)),
    }
}

fn perm_int_to_flag(rep: &PyRep) -> Option<String> {
    rep.as_i64().map(|v| match v {
        2 => "alliance".to_string(),
        3 => "starbase".to_string(),
        _ => "corp".to_string(),
    })
}

fn extract_deploy_flags_from_rep(
    rep: &PyRep,
) -> Result<Option<(String, String, String, String)>, BridgeRpcError> {
    match rep {
        PyRep::Object { type_name, args } if type_name.ends_with("Row") => {
            if let PyRep::Tuple(items) = args.as_ref() {
                if let (Some(PyRep::List(cols)), Some(PyRep::List(vals))) =
                    (items.first(), items.get(1))
                {
                    let mut map = HashMap::new();
                    for (c, v) in cols.iter().zip(vals.iter()) {
                        if let Some(k) = c.as_str() {
                            if let Some(f) = perm_rep_to_flag(v)? {
                                map.insert(k.to_string(), f);
                            }
                        }
                    }
                    return Ok(Some((
                        map.remove("anchor").unwrap_or_else(|| "corp".into()),
                        map.remove("unanchor").unwrap_or_else(|| "corp".into()),
                        map.remove("online").unwrap_or_else(|| "corp".into()),
                        map.remove("offline").unwrap_or_else(|| "corp".into()),
                    )));
                }
            }
            Ok(None)
        }
        PyRep::KeyVal(map) => Ok(Some((
            map.get("anchor")
                .map(perm_rep_to_flag)
                .transpose()?
                .flatten()
                .unwrap_or_else(|| "corp".into()),
            map.get("unanchor")
                .map(perm_rep_to_flag)
                .transpose()?
                .flatten()
                .unwrap_or_else(|| "corp".into()),
            map.get("online")
                .map(perm_rep_to_flag)
                .transpose()?
                .flatten()
                .unwrap_or_else(|| "corp".into()),
            map.get("offline")
                .map(perm_rep_to_flag)
                .transpose()?
                .flatten()
                .unwrap_or_else(|| "corp".into()),
        ))),
        PyRep::Dict(entries) => {
            let mut map = HashMap::new();
            for (k, v) in entries {
                if let Some(ks) = k.as_str() {
                    if let Some(f) = perm_rep_to_flag(v)? {
                        map.insert(ks.to_string(), f);
                    }
                }
            }
            Ok(Some((
                map.remove("anchor").unwrap_or_else(|| "corp".into()),
                map.remove("unanchor").unwrap_or_else(|| "corp".into()),
                map.remove("online").unwrap_or_else(|| "corp".into()),
                map.remove("offline").unwrap_or_else(|| "corp".into()),
            )))
        }
        _ => Ok(None),
    }
}

fn handle_run_moon_process_cycle_for_tower(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::new(args, kwargs);
    let tower_id = rpc.req_positive_i64(0, "towerID")?;
    enforce_caller_ship_not_cloaked(ctx, session, "Cannot run moon process cycle while cloaked")?;
    let harvest_raw = ctx
        .sde
        .types
        .get(&16_221)
        .and_then(|t| t.default_attributes.get(&726).copied())
        .filter(|v| v.is_finite() && *v >= 1.0)
        .unwrap_or(100.0);
    let harvest_amount_default = if harvest_raw >= f64::from(i32::MAX) {
        ItemQty::STACK_MAX
    } else {
        ItemQty::try_from_i64(harvest_raw as i64).unwrap_or(ItemQty::ONE)
    };

    let now_unix = ctx.now_unix();
    ctx.db.try_with_mut_snapshot(|snap| -> Result<PyRep, BridgeRpcError> {
        check_starbase_auth(snap, session, char_id, tower_id, now_unix)?;
        let (factor, sys_id, raw_tower_type_id) =
            compute_starbase_consumption_factor(ctx, snap, session, char_id, tower_id);
        let tower_type_id = if ctx
            .sde
            .control_tower_resources_for_purpose(raw_tower_type_id, 1)
            .map(|r| !r.is_empty())
            .unwrap_or(false)
        {
            raw_tower_type_id
        } else {
            12_235
        };
        let sys_sec = ctx
            .sde
            .solar_systems
            .get(&sys_id)
            .map(|s| s.security_status)
            .unwrap_or(0.0);
        let sys_faction = ctx.sde.solar_system_faction_id(sys_id);
        let fuel_reqs = ctx
            .sde
            .control_tower_hourly_fuel_requirements(tower_type_id, sys_sec, sys_faction, factor)
            .unwrap_or_default();
        let hourly_fuel_blocks: u32 = fuel_reqs
            .iter()
            .map(|(_, qty)| *qty)
            .sum::<u32>()
            .max(1);

        // Deduct required resources from fuel items stored inside the tower when present.
        for &(req_type_id, req_qty) in &fuel_reqs {
            let mut rem = i64::from(req_qty);
            let mut fuel_stacks: Vec<(i64, i64, i32)> = snap
                .items
                .items_in_location(tower_id)
                .filter(|item| item.type_id == req_type_id && item.quantity > 0)
                .map(|item| (item.item_id, item.owner_id, item.quantity))
                .collect();
            fuel_stacks.sort_unstable_by_key(|&(iid, _, _)| iid);
            for (iid, owner_id, avail) in fuel_stacks {
                if rem <= 0 {
                    break;
                }
                let take = i32::try_from(i64::from(avail).min(rem)).unwrap_or(avail);
                if take <= 0 {
                    continue;
                }
                let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(
                    None,
                    owner_id,
                    eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
                );
                opts.reject_fitted = false;
                opts.reject_non_empty_container = false;
                if snap.consume_exact_item_quantity(iid, take, opts).is_ok() {
                    rem -= i64::from(take);
                }
            }
        }

        let remaining_tower_fuel = if let Some(st) = snap.structures.get_mut(&tower_id) {
            st.fuel_blocks = st.fuel_blocks.saturating_sub(hourly_fuel_blocks);
            i64::from(st.fuel_blocks)
        } else {
            0
        };

        let tower_owner_id = snap
            .structures
            .get(&tower_id)
            .map(|s| s.owner_corp_id)
            .or_else(|| snap.items.get(&tower_id).map(|i| i.owner_id))
            .unwrap_or(char_id);

        let mut linked_silos = snap
            .starbase_settings
            .get(&tower_id)
            .map(|s| s.linked_resources.clone())
            .unwrap_or_default();
        for item in snap.items.items_in_location(tower_id) {
            if item.type_id == 14_343
                && snap.orbital_provision_types.contains_key(&item.item_id)
                && !linked_silos.contains(&item.item_id)
            {
                linked_silos.push(item.item_id);
            }
        }

        let mut cycle_entries = Vec::with_capacity(linked_silos.len());
        for silo_id in linked_silos {
            let prov_type_id = snap
                .orbital_provision_types
                .get(&silo_id)
                .copied()
                .or_else(|| snap.orbital_provision_types.get(&tower_id).copied())
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0)
                .unwrap_or(16_634);
            let unit_vol = ctx
                .sde
                .types
                .get(&prov_type_id)
                .map(|t| t.volume)
                .filter(|&v| v > 0.0)
                .unwrap_or(1.0);
            let silo_cap = compute_silo_capacity(ctx, snap, silo_id);
            let cap_units_f = (silo_cap / unit_vol).floor();
            let max_units: i64 = if cap_units_f.is_nan() || cap_units_f <= 0.0 {
                0
            } else if cap_units_f >= (i64::MAX as f64) {
                i64::MAX
            } else {
                cap_units_f as i64
            };

            let mut existing_stack_id = None;
            let mut current_units: i64 = 0;
            for it in snap.items.items_in_location(silo_id) {
                if existing_stack_id.is_none() && it.type_id == prov_type_id {
                    existing_stack_id = Some(it.item_id);
                }
                current_units = current_units.saturating_add(i64::from(it.quantity.max(0)));
            }
            let room_units = max_units.saturating_sub(current_units).max(0);
            let added_qty_opt = (room_units > 0)
                .then(|| harvest_amount_default.as_i64().min(room_units))
                .and_then(|u| ItemQty::try_from_i64(u).ok());

            let (added_units, new_total_units): (i64, i64) = if let Some(added_qty) = added_qty_opt {
                let add_i32 = added_qty
                    .try_into_stack_i32()
                    .map_err(|e| e.into_rpc_error("InvalidQuantity"))?;
                if let Some(stack_id) = existing_stack_id {
                    let stack = snap.items.get_mut(&stack_id).expect("existing silo stack");
                    stack.quantity = stack
                        .quantity
                        .checked_add(add_i32)
                        .ok_or_else(|| ItemQtyError::Overflow.into_rpc_error("InvalidQuantity"))?;
                    (i64::from(add_i32), i64::from(stack.quantity))
                } else {
                    let new_id = snap.alloc_entity_id();
                    snap.items.insert(
                        new_id,
                        eve_db::InventoryItemRecord {
                            item_id: new_id,
                            type_id: prov_type_id,
                            owner_id: tower_owner_id,
                            location_id: silo_id,
                            flag: InventoryFlag::Unlocked,
                            quantity: add_i32,
                            singleton: false,
                            version: 1,
                            ..Default::default()
                        },
                    );
                    (i64::from(add_i32), i64::from(add_i32))
                }
            } else {
                let total = existing_stack_id
                    .and_then(|id| snap.items.get(&id).map(|it| i64::from(it.quantity)))
                    .unwrap_or(current_units);
                (0, total)
            };

            cycle_entries.push(PyRep::Tuple(vec![
                PyRep::Integer(silo_id),
                PyRep::Integer(i64::from(prov_type_id)),
                PyRep::Integer(added_units),
                PyRep::Integer(new_total_units),
                PyRep::Integer(i64::from(hourly_fuel_blocks)),
                PyRep::Integer(remaining_tower_fuel),
            ]));
        }

        Ok(PyRep::List(cycle_entries))
    })
}

/// Writes a corporation or personal bill into `snap` and returns `(bill_id, is_corp_debtor, bill_kv)`
/// so callers inside `try_with_mut_snapshot` can persist bills atomically with debits.
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_bill_in_snapshot(
    snap: &mut WorldStateSnapshot,
    now_unix: u64,
    bill_type_id: i64,
    debtor_id: i64,
    creditor_id: i64,
    amount_isk: f64,
    due_unix: u64,
    interest: f64,
    external_id: i64,
    external_id2: i64,
) -> (i64, bool, PyRep) {
    let amount_cents = IskCents::from_f64_isk(amount_isk).0;
    snap.next_entity_id += 1;
    let bill_id = snap.next_entity_id;
    let rec = CorpBillRecord {
        bill_id,
        bill_type_id,
        debtor_id,
        creditor_id,
        amount_cents,
        due_unix,
        interest,
        external_id,
        external_id2,
        paid: false,
        paid_by_division: None,
    };
    save_json_note(
        snap,
        bill_note_id(bill_id),
        -71,
        bill_id,
        format!("bill:{bill_id}"),
        &rec,
        now_unix,
    );
    let is_corp_debtor = snap.corporations.contains_key(&debtor_id);
    let bill_kv = PyRep::keyval([
        ("billID", PyRep::Integer(bill_id)),
        ("billTypeID", PyRep::Integer(bill_type_id)),
        ("debtorID", PyRep::Integer(debtor_id)),
        ("creditorID", PyRep::Integer(creditor_id)),
        ("amount", PyRep::Real(amount_isk)),
        ("dueDateTime", PyRep::Integer(i64::try_from(due_unix).unwrap_or(i64::MAX))),
        ("interest", PyRep::Real(interest)),
        ("externalID", PyRep::Integer(external_id)),
        ("externalID2", PyRep::Integer(external_id2)),
    ]);
    (bill_id, is_corp_debtor, bill_kv)
}

/// Emits the `OnBillReceived` notification after a bill snapshot transaction commits.
pub(crate) fn emit_bill_received(
    ctx: &ServerContext,
    debtor_id: i64,
    is_corp_debtor: bool,
    bill_kv: PyRep,
) {
    if is_corp_debtor {
        ctx.emit_typed(
            NotificationTarget::Corporation(debtor_id),
            crate::router::notify_registry::OnBillReceived {
                bill: Some(bill_kv),
            },
        );
    } else {
        ctx.emit_typed_with_id_type(
            NotificationTarget::Character(debtor_id),
            "charid",
            crate::router::notify_registry::OnBillReceived {
                bill: Some(bill_kv),
            },
        );
    }
}

/// Creates a corporation or personal bill (office rent `bill_type_id = 2`, infrastructure `6`, alliance maintenance `5`).
pub fn create_bill(
    ctx: &ServerContext,
    bill_type_id: i64,
    debtor_id: i64,
    creditor_id: i64,
    amount_isk: f64,
    due_unix: u64,
    interest: f64,
    external_id: i64,
    external_id2: i64,
) -> i64 {
    let now = ctx.now_unix();
    let (bill_id, is_corp_debtor, bill_kv) = ctx.db.with_mut_snapshot(|snap| {
        create_bill_in_snapshot(
            snap,
            now,
            bill_type_id,
            debtor_id,
            creditor_id,
            amount_isk,
            due_unix,
            interest,
            external_id,
            external_id2,
        )
    });
    emit_bill_received(ctx, debtor_id, is_corp_debtor, bill_kv);
    bill_id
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


pub(super) fn bill_to_row(b: &CorpBillRecord) -> Vec<PyRep> {
    vec![
        PyRep::Integer(b.bill_id),
        PyRep::Integer(b.bill_type_id),
        PyRep::Integer(b.debtor_id),
        PyRep::Integer(b.creditor_id),
        PyRep::Real(IskCents(b.amount_cents).to_wire_f64()),
        PyRep::Integer(super::market_trading::unix_to_filetime(b.due_unix)),
        PyRep::Real(b.interest),
        PyRep::Integer(b.external_id),
        PyRep::Integer(i64::from(b.paid)),
        PyRep::Integer(b.external_id2),
    ]
}

pub(super) fn bill_columns() -> Vec<&'static str> {
    vec![
        "billID",
        "billTypeID",
        "debtorID",
        "creditorID",
        "amount",
        "dueDateTime",
        "interest",
        "externalID",
        "paid",
        "externalID2",
    ]
}

/// NPC corporation that collects market sales tax (`ownerID2` of tax journal entries), looked up
/// by name in the SDE NPC corporation table.
pub fn tax_collector_id(ctx: &ServerContext) -> i64 {
    ctx.sde
        .npc_corporations
        .values()
        .find(|c| c.name == "Secure Commerce Commission")
        .map(|c| c.corporation_id)
        .unwrap_or(0)
}

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Some(res) = super::wallet_ledger::handle(ctx, session, service, method, args, kwargs) {
        return Some(res);
    }
    if let Some(res) = wallet_services_ext::handle(ctx, session, service, method, args, kwargs) {
        return Some(res);
    }
    match (service, method) {
        // --- Legacy Starbase (`posMgr`) handlers (`feat:removed.pos-towers`, `OF-15`) ---
        ("posMgr", "GetControlTowers") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let tower_rows: Vec<PyRep> = ctx.db.with_snapshot(|snap| {
                let corp_id = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .unwrap_or(0);
                if corp_id == 0 {
                    return Vec::new();
                }
                snap.structures
                    .values()
                    .filter(|st| st.owner_corp_id == corp_id)
                    .map(|st| {
                        let kv = PyRep::keyval([
                            ("structureID", PyRep::Integer(st.structure_id)),
                            ("typeID", PyRep::Integer(i64::from(st.type_id))),
                            ("solarSystemID", PyRep::Integer(i64::from(st.solar_system_id))),
                            ("name", PyRep::String(st.name.clone())),
                            ("state", PyRep::String(st.state.clone())),
                        ]);
                        PyRep::Tuple(vec![
                            PyRep::Integer(st.structure_id),
                            PyRep::Integer(i64::from(st.type_id)),
                            kv,
                        ])
                    })
                    .collect()
            });
            Some(Ok(PyRep::List(tower_rows)))
        }
        ("posMgr", "GetMoonForTower") => {
            let rpc = RpcArgs::new(args, kwargs);
            let tower_id = match rpc.req_i64(0, "towerID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let moon_id = ctx.db.with_snapshot(|snap| {
                if tower_id <= 0 {
                    return None;
                }
                if let Some(st) = snap.structures.get(&tower_id) {
                    return crate::services::mining_advanced::resolve_structure_moon_id(
                        &ctx.sde,
                        st.solar_system_id,
                        st.position,
                    );
                }
                if let Some(item) = snap.items.get(&tower_id) {
                    if (40_000_000..=49_999_999).contains(&item.location_id) {
                        return Some(item.location_id);
                    }
                    if let Some(moon_attr) = item.dynamic_attributes.get(&600).copied().or_else(|| item.dynamic_attributes.get(&601).copied()) {
                        let mid = moon_attr as i64;
                        if (40_000_000..=49_999_999).contains(&mid) {
                            return Some(mid);
                        }
                    }
                    if let Ok(sys_id) = u32::try_from(item.location_id) {
                        if (30_000_000..=33_000_000).contains(&sys_id) {
                            return crate::services::mining_advanced::resolve_structure_moon_id(&ctx.sde, sys_id, [0.0, 0.0, 0.0]);
                        }
                    }
                }
                None
            });
            Some(Ok(moon_id.map(PyRep::Integer).unwrap_or(PyRep::None)))
        }
        ("posMgr", "GetMoonProcessInfoForTower") => {
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rep = ctx.db.with_snapshot(|snap| {
                if let Some(&prov) = snap.orbital_provision_types.get(&item_id) {
                    return PyRep::Integer(prov);
                }
                if let Some(st) = snap.starbase_settings.get(&item_id) {
                    if !st.linked_resources.is_empty() {
                        let harvest_rate = ctx
                            .sde
                            .types
                            .get(&16_221)
                            .and_then(|t| t.default_attributes.get(&726).copied())
                            .unwrap_or(100.0) as i64;
                        let rows: Vec<PyRep> = st
                            .linked_resources
                            .iter()
                            .map(|&silo_id| {
                                let prov_type = snap
                                    .orbital_provision_types
                                    .get(&silo_id)
                                    .copied()
                                    .unwrap_or(16_634);
                                let stored_qty: i64 = snap
                                    .items
                                    .items_in_location(silo_id)
                                    .map(|it| i64::from(it.quantity.max(0)))
                                    .sum();
                                let cap = compute_silo_capacity(ctx, snap, silo_id) as i64;
                                PyRep::Tuple(vec![
                                    PyRep::Integer(silo_id),
                                    PyRep::Integer(prov_type),
                                    PyRep::Integer(harvest_rate),
                                    PyRep::Integer(stored_qty),
                                    PyRep::Integer(cap),
                                    PyRep::Integer(40),
                                ])
                            })
                            .collect();
                        return PyRep::List(rows);
                    }
                }
                PyRep::None
            });
            Some(Ok(rep))
        }
        ("posMgr", "SetSessionCheck") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let session_valid = session.character_id == Some(char_id)
                && session.user_id.is_some()
                && ctx.db.with_snapshot(|snap| snap.characters.contains_key(&char_id));
            Some(Ok(PyRep::Bool(session_valid)))
        }
        ("posMgr", "AnchorOrbital") => {
            Some(crate::services::station_structure_handlers::handle_anchor_orbital(ctx, session, args))
        }

        ("posMgr", "AssumeStructureControl") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            if let Err(e) = enforce_caller_ship_not_cloaked(
                ctx,
                session,
                "Cannot assume structure control while cloaked",
            ) {
                return Some(Err(e));
            }
            let is_tower_owner = ctx.db.with_snapshot(|snap| {
                let owner_id = snap.items.get(&item_id).map(|i| i.owner_id).or_else(|| snap.structures.get(&item_id).map(|s| s.owner_corp_id));
                let corp_id = session
                    .corporation_id
                    .or_else(|| snap.characters.get(&char_id).map(|c| c.corporation_id))
                    .unwrap_or(0);
                owner_id == Some(char_id) || (corp_id != 0 && owner_id == Some(corp_id))
            });
            if !is_tower_owner {
                if let Some(ship_id) = session.ship_id {
                    if !crate::services::inventory_fitting::can_enter_forcefield(ctx, char_id, ship_id, item_id) {
                        return Some(Err(rpc_err("ForcefieldPasswordMismatch", "Ship forcefield password does not match starbase password")));
                    }
                }
            }
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                check_starbase_defense_auth(snap, session, char_id, item_id, now_unix)?;
                snap.starbase_settings.entry(item_id).or_default().active_controller_id = Some(char_id);
                Ok(())
            });
            if let Err(e) = res { return Some(Err(e)); }
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnAssumeStructureControl {
                    char_id: Some(char_id),
                    item_id: Some(item_id),
                },
            );
            Some(Ok(PyRep::None))
        }

        ("posMgr", "RelinquishStructureControl") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            if let Err(e) = enforce_caller_ship_not_cloaked(
                ctx,
                session,
                "Cannot relinquish structure control while cloaked",
            ) {
                return Some(Err(e));
            }
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<u32, BridgeRpcError> {
                check_starbase_defense_auth(snap, session, char_id, item_id, now_unix)?;
                let st_sys_id = snap
                    .structures
                    .get(&item_id)
                    .map(|s| s.solar_system_id)
                    .or_else(|| {
                        snap.items
                            .get(&item_id)
                            .and_then(|it| ctx.resolve_solar_system_location_id(it.location_id))
                    })
                    .or(session.solar_system_id)
                    .unwrap_or(0);
                if let Some(st) = snap.starbase_settings.get_mut(&item_id) {
                    if st.active_controller_id == Some(char_id) { st.active_controller_id = None; }
                }
                Ok(st_sys_id)
            });
            let st_sys_id = match res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Some(scene) =
                crate::router::notify_registry::BallparkScene::try_solar_system(st_sys_id)
            {
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnTargetOBO {
                        scene,
                        what: "clear".into(),
                        sid: item_id,
                        tid: None,
                        reason: None,
                    },
                );
            }
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnRelinquishStructureControl {
                    char_id: Some(char_id),
                    item_id: Some(item_id),
                },
            );
            Some(Ok(PyRep::None))
        }

        ("posMgr", "GetStarbasePermissions") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| -> Result<PyRep, BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                let settings = snap.starbase_settings.get(&item_id);
                let (anchor, unanchor, online, offline) = if let Some(s) = settings {
                    (
                        if s.anchor == "alliance" { 2 } else if s.anchor == "starbase" { 3 } else { 1 },
                        if s.unanchor == "alliance" { 2 } else if s.unanchor == "starbase" { 3 } else { 1 },
                        if s.online == "alliance" { 2 } else if s.online == "starbase" { 3 } else { 1 },
                        if s.offline == "alliance" { 2 } else if s.offline == "starbase" { 3 } else { 1 },
                    )
                } else {
                    (1, 1, 1, 1)
                };
                let deploy = PyRep::Object {
                    type_name: "util.Row".into(),
                    args: Box::new(PyRep::Tuple(vec![
                        PyRep::List(vec![PyRep::String("anchor".into()), PyRep::String("unanchor".into()), PyRep::String("online".into()), PyRep::String("offline".into())]),
                        PyRep::List(vec![PyRep::Integer(anchor), PyRep::Integer(unanchor), PyRep::Integer(online), PyRep::Integer(offline)]),
                    ])),
                };
                let usage = PyRep::rowset(
                    vec!["structureID", "viewput", "viewputtake", "use"],
                    vec![vec![PyRep::Integer(item_id), PyRep::Integer(anchor), PyRep::Integer(unanchor), PyRep::Integer(online)]],
                );
                Ok(PyRep::Tuple(vec![deploy, usage]))
            });
            Some(res)
        }

        ("posMgr", "SetStarbasePermissions") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let (flag_anchor, flag_unanchor, flag_online, flag_offline) = match args
                .get(1)
                .map(extract_deploy_flags_from_rep)
                .transpose()
            {
                Ok(Some(Some(extracted))) => extracted,
                Err(e) => return Some(Err(e)),
                Ok(Some(None) | None) => {
                    let extract_perm = |idx: usize, kw: &str| -> Result<String, BridgeRpcError> {
                        match rpc.opt_str_max(
                            idx,
                            kw,
                            MAX_STARBASE_PERM_FLAG_CHARS,
                            MAX_STARBASE_PERM_FLAG_BYTES,
                        ) {
                            Ok(Some(v)) => Ok(v.to_string()),
                            Ok(None) => Ok("corp".to_string()),
                            Err(e) => match args.get(idx).and_then(perm_int_to_flag) {
                                Some(s) => Ok(s),
                                None => Err(e),
                            },
                        }
                    };
                    let fa = match extract_perm(1, "anchor") {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    let fu = match extract_perm(2, "unanchor") {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    let fon = match extract_perm(3, "online") {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    let foff = match extract_perm(4, "offline") {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    (fa, fu, fon, foff)
                }
            };
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                let entry = snap.starbase_settings.entry(item_id).or_default();
                entry.anchor = flag_anchor;
                entry.unanchor = flag_unanchor;
                entry.online = flag_online;
                entry.offline = flag_offline;
                Ok(())
            });
            Some(res.map(|()| PyRep::None))
        }

        ("posMgr", "GetTowerNotificationSettings") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| -> Result<PyRep, BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                let (send_fuel, show_cal) = snap
                    .starbase_settings
                    .get(&item_id)
                    .map(|s| (s.notify_fuel, s.notify_calendar))
                    .unwrap_or((true, false));
                Ok(PyRep::Object {
                    type_name: "util.Row".into(),
                    args: Box::new(PyRep::Tuple(vec![
                        PyRep::List(vec![PyRep::String("sendFuelNotifications".into()), PyRep::String("showInCalendar".into())]),
                        PyRep::List(vec![PyRep::Bool(send_fuel), PyRep::Bool(show_cal)]),
                    ])),
                })
            });
            Some(res)
        }

        ("posMgr", "SetTowerNotifications") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let show_calendar = match rpc.opt_bool(1, "showInCalendar") { Ok(v) => v.unwrap_or(false), Err(e) => return Some(Err(e)) };
            let send_fuel = match rpc.opt_bool(2, "sendFuelNotifications") { Ok(v) => v.unwrap_or(true), Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                let s = snap.starbase_settings.entry(item_id).or_default();
                s.notify_fuel = send_fuel;
                s.notify_calendar = show_calendar;
                Ok(())
            });
            Some(res.map(|()| PyRep::None))
        }

        ("posMgr", "GetTowerSentrySettings") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| -> Result<PyRep, BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                let (standing, status, status_drop, corp_war, standing_owner_id) = if let Some(s) = snap.starbase_settings.get(&item_id) {
                    (
                        s.attack_standing_threshold.unwrap_or(0.0),
                        s.attack_security_status_threshold.unwrap_or(0.0),
                        s.attack_if_other_security_status_dropping,
                        s.attack_if_at_war,
                        session
                            .character_id
                            .and_then(|cid| snap.characters.get(&cid).map(|c| c.corporation_id))
                            .unwrap_or(0),
                    )
                } else {
                    (
                        0.0,
                        0.0,
                        false,
                        true,
                        session
                            .character_id
                            .and_then(|cid| snap.characters.get(&cid).map(|c| c.corporation_id))
                            .unwrap_or(0),
                    )
                };
                Ok(PyRep::Object {
                    type_name: "util.Row".into(),
                    args: Box::new(PyRep::Tuple(vec![
                        PyRep::List(vec![
                            PyRep::String("standing".into()),
                            PyRep::String("status".into()),
                            PyRep::String("statusDrop".into()),
                            PyRep::String("corpWar".into()),
                            PyRep::String("standingOwnerID".into()),
                        ]),
                        PyRep::List(vec![
                            PyRep::Real(standing),
                            PyRep::Real(status),
                            PyRep::Bool(status_drop),
                            PyRep::Bool(corp_war),
                            PyRep::Integer(standing_owner_id),
                        ]),
                    ])),
                })
            });
            Some(res)
        }

        ("posMgr", "SetTowerSentrySettings") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let standing = match rpc.opt_finite_f64(1, "standing") { Ok(v) => v.unwrap_or(0.0), Err(e) => return Some(Err(e)) };
            let status = match rpc.opt_finite_f64(2, "status") { Ok(v) => v.unwrap_or(0.0), Err(e) => return Some(Err(e)) };
            let status_drop = match rpc.opt_bool(3, "statusDrop") { Ok(v) => v.unwrap_or(false), Err(e) => return Some(Err(e)) };
            let corp_war = match rpc.opt_bool(4, "corpWar") { Ok(v) => v.unwrap_or(false), Err(e) => return Some(Err(e)) };
            let use_alliance = match rpc.opt_bool(5, "useAlliance") { Ok(v) => v.unwrap_or(false), Err(e) => return Some(Err(e)) };

            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                let entry = snap.starbase_settings.entry(item_id).or_default();
                entry.use_alliance_standings = use_alliance;
                entry.attack_if_other_security_status_dropping = status_drop;
                entry.attack_if_at_war = corp_war;
                entry.attack_standing_threshold = Some(standing);
                entry.attack_security_status_threshold = Some(status);
                Ok(())
            });
            Some(res.map(|()| PyRep::None))
        }

        ("posMgr", "SetTowerPassword") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let new_password: Option<String> = match args.get(1) {
                Some(PyRep::Bool(false) | PyRep::Integer(0) | PyRep::None) => None,
                _ => match rpc.req_str_max(
                    1,
                    "password",
                    MAX_STARBASE_PASSWORD_CHARS,
                    MAX_STARBASE_PASSWORD_BYTES,
                ) {
                    Ok(v) => Some(v.to_string()),
                    Err(e) => return Some(Err(e)),
                },
            };
            let allow_corp = match rpc.opt_bool(2, "allowCorp") { Ok(v) => v.unwrap_or(true), Err(e) => return Some(Err(e)) };
            let allow_alliance = match rpc.opt_bool(3, "allowAlliance") { Ok(v) => v.unwrap_or(true), Err(e) => return Some(Err(e)) };

            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                let st = snap.starbase_settings.entry(item_id).or_default();
                if let Some(pw) = new_password {
                    st.password = Some(pw);
                }
                st.allow_corporation_members = allow_corp;
                st.allow_alliance_members = allow_alliance;
                Ok(())
            });
            Some(res.map(|()| PyRep::None))
        }

        ("posMgr", "GetConsumptionFactor") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let tower_id = match rpc.req_positive_i64(0, "towerID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| -> Result<PyRep, BridgeRpcError> {
                check_starbase_fuel_auth(snap, session, char_id, tower_id, now_unix)?;
                let factor = compute_starbase_consumption_factor(ctx, snap, session, char_id, tower_id).0;
                Ok(PyRep::Real(factor))
            });
            Some(res)
        }

        ("posMgr", "GetSiloCapacityByItemID") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let item_id = match rpc.req_positive_i64(0, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| -> Result<PyRep, BridgeRpcError> {
                check_starbase_fuel_auth(snap, session, char_id, item_id, now_unix)?;
                Ok(PyRep::Real(compute_silo_capacity(ctx, snap, item_id)))
            });
            Some(res)
        }

        ("posMgr", "LinkResourceForTower") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let tower_id = match rpc.req_positive_i64(0, "towerID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let target_ids = match rpc.req_id_or_id_list(1, "targetIDs") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                check_starbase_auth(snap, session, char_id, tower_id, now_unix)?;
                let tower_corp = snap.structures.get(&tower_id).map(|s| s.owner_corp_id).unwrap_or(0);
                let st = snap.starbase_settings.entry(tower_id).or_default();
                for tid in &target_ids {
                    if *tid > 0 {
                        let is_valid_target = if let Some(target_struct) = snap.structures.get(tid) {
                            target_struct.owner_corp_id == tower_corp
                        } else if let Some(item) = snap.items.get(tid) {
                            item.location_id == tower_id && item.type_id == 14343
                        } else {
                            false
                        };
                        if !is_valid_target {
                            return Err(rpc_err("InvalidLinkTarget", format!("Target {tid} is not a valid structure or silo for tower {tower_id}")));
                        }
                        if !st.linked_resources.contains(tid) {
                            st.linked_resources.push(*tid);
                        }
                    }
                }
                Ok(())
            });
            Some(res.map(|()| PyRep::None))
        }

        ("posMgr", "RunMoonProcessCycleforTower") => {
            Some(handle_run_moon_process_cycle_for_tower(ctx, session, args, kwargs))
        }

        ("posMgr", "ChangeStructureProvisionType") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = RpcArgs::new(args, kwargs);
            let tower_id = match rpc.req_positive_i64(0, "towerID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let item_id = match rpc.req_positive_i64(1, "itemID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let provision_type_raw = match rpc.req_i64(2, "provisionTypeID") { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let provision_type = match u32::try_from(provision_type_raw) {
                Ok(t) => t,
                Err(_) => return Some(Err(rpc_err("InvalidTypeID", "Provision type ID must be a valid positive 32-bit integer"))),
            };
            let is_valid_moon_mat = ctx.sde.types.get(&provision_type).map(|t| t.group_id == 427).unwrap_or(false);
            if !is_valid_moon_mat {
                return Some(Err(rpc_err("InvalidProvisionType", format!("Type {provision_type} is not a valid moon material (group 427)"))));
            }
            let now_unix = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                if snap.structures.contains_key(&item_id) {
                    check_starbase_auth(snap, session, char_id, item_id, now_unix)?;
                } else {
                    check_starbase_auth(snap, session, char_id, tower_id, now_unix)?;
                    let tower_corp = snap
                        .structures
                        .get(&tower_id)
                        .map(|s| s.owner_corp_id)
                        .or_else(|| snap.items.get(&tower_id).map(|i| i.owner_id))
                        .unwrap_or(0);
                    let Some(item) = snap.items.get(&item_id).filter(|i| {
                        session.has_gm_role()
                            || i.owner_id == char_id
                            || (tower_corp > 0 && i.owner_id == tower_corp)
                    }) else {
                        return Err(BridgeRpcError::with_rejection(
                            "InvalidTarget",
                            format!("Target {item_id} not found"),
                            eve_proto::UserErrorKey::ItemNotFound,
                            [] as [(&str, eve_proto::UserErrorArg); 0],
                            eve_proto::RejectionFacts::InvalidTarget {
                                target_id: Some(item_id),
                                module_id: None,
                                reason: "target_not_found".to_owned(),
                            },
                        ));
                    };
                    if !(item.location_id == tower_id && item.type_id == 14343) {
                        if item.type_id == 14343 {
                            return Err(BridgeRpcError::with_rejection(
                                "InvalidTarget",
                                format!("Target {item_id} is not an anchored silo for tower {tower_id}"),
                                eve_proto::UserErrorKey::ItemNotFound,
                                [] as [(&str, eve_proto::UserErrorArg); 0],
                                eve_proto::RejectionFacts::InvalidTarget {
                                    target_id: Some(item_id),
                                    module_id: None,
                                    reason: "not_anchored_at_tower".to_owned(),
                                },
                            ));
                        }
                        let group_name = ctx
                            .sde
                            .types
                            .get(&item.type_id)
                            .and_then(|t| ctx.sde.groups.get(&t.group_id))
                            .map(|g| g.name.as_str())
                            .unwrap_or("Unknown");
                        return Err(BridgeRpcError::invalid_target_group(
                            Some(item_id),
                            group_name,
                            "not_anchored_silo",
                            format!("Target {item_id} is not an anchored silo for tower {tower_id}"),
                        ));
                    }
                }
                snap.orbital_provision_types.insert(item_id, i64::from(provision_type));
                Ok(())
            });
            Some(res.map(|()| PyRep::None))
        }

        ("posMgr", "UnanchorOrbital") => Some(
            crate::services::station_structure_handlers::handle_unanchor_orbital(ctx, session, args),
        ),

        // --- Corporation & Personal Bills (`billMgr`, `feat:wallet.bills`) ---
        ("billMgr", "GetCorporationBills") | ("billMgr", "GetCorporationBillsReceivable") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let is_receivable = method == "GetCorporationBillsReceivable";
            let res = ctx.db.with_snapshot(|snap| {
                let caller_corp = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .unwrap_or(0);
                let target_corp = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0);
                let corp_id = match target_corp {
                    Some(cid) if cid != caller_corp => {
                        return Err(rpc_err(
                            "CorpAccessDenied",
                            "Cannot query bills for a foreign corporation",
                        ));
                    }
                    Some(cid) => cid,
                    None => caller_corp,
                };
                if corp_id != 0 {
                    let (is_ceo, roles) =
                        snap.effective_corp_roles_at_db(corp_id, char_id, None, ctx.now_unix());
                    let has_privs = is_ceo
                        || eve_db::corp_roles::has_role(roles, eve_db::corp_roles::ROLE_DIRECTOR)
                        || eve_db::corp_roles::has_role(roles, eve_db::corp_roles::ROLE_ACCOUNTANT)
                        || eve_db::corp_roles::has_role(roles, eve_db::corp_roles::ROLE_JUNIOR_ACCOUNTANT);
                    if !has_privs {
                        return Err(rpc_err(
                            "CorpRoleRequired",
                            "Director or accountant role required to view corporation bills",
                        ));
                    }
                }
                let mut bills: Vec<CorpBillRecord> = snap
                    .owner_notes
                    .values()
                    .filter(|n| n.character_id == -71)
                    .filter_map(|n| serde_json::from_str::<CorpBillRecord>(&n.note).ok())
                    .filter(|b| {
                        if is_receivable {
                            b.creditor_id == corp_id
                        } else {
                            !b.paid && (b.debtor_id == corp_id || b.debtor_id == char_id)
                        }
                    })
                    .collect();
                bills.sort_by_key(|b| b.bill_id);
                Ok(bills.iter().map(bill_to_row).collect())
            });
            match res {
                Ok(rows) => Some(Ok(PyRep::rowset(bill_columns(), rows))),
                Err(e) => Some(Err(e)),
            }
        }
        ("billMgr", "CharPayBill") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(bill_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(rpc_err("InvalidArgument", "CharPayBill requires billID")));
            };
            let now = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let nid = bill_note_id(bill_id);
                let Some(note) = snap.owner_notes.get(&nid) else {
                    return Err(rpc_err("BillNotFound", format!("Bill {bill_id} not found")));
                };
                let mut bill: CorpBillRecord = serde_json::from_str(&note.note)
                    .map_err(|_| rpc_err("BillNotFound", "Corrupt bill record"))?;
                if bill.paid {
                    return Err(rpc_err("BillAlreadyPaid", "Bill is already paid"));
                }
                if bill.debtor_id != char_id {
                    return Err(rpc_err(
                        "AccessDenied",
                        format!("Bill {bill_id} does not belong to character {char_id}"),
                    ));
                }
                let amt = IskCents(bill.amount_cents);
                let ch = snap
                    .characters
                    .get_mut(&char_id)
                    .ok_or_else(|| rpc_err("CharacterNotFound", "Character not found"))?;
                let new_bal = ch
                    .balance
                    .checked_sub(amt)
                    .ok_or_else(|| rpc_err("NotEnoughMoney", "Insufficient ISK to pay bill"))?;
                ch.balance = new_bal;
                snap.append_journal(
                    char_id,
                    "BillPayment",
                    amt,
                    new_bal,
                    format!("Paid bill {bill_id}"),
                );
                if let Some(cred) = snap.corporations.get_mut(&bill.creditor_id) {
                    cred.credit_division(1, amt);
                }
                bill.paid = true;
                save_json_note(snap, nid, -71, bill_id, format!("bill:{bill_id}"), &bill, now);
                Ok(new_bal)
            });
            match res {
                Ok(_bal) => Some(Ok(PyRep::Bool(true))),
                Err(e) => Some(Err(e)),
            }
        }
        ("billMgr", "PayCorporationBill") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(bill_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(rpc_err("InvalidArgument", "PayCorporationBill requires billID")));
            };
            let from_account_key = u16::try_from(
                args.get(1)
                    .and_then(|a| a.as_i64())
                    .or_else(|| kwargs.get("fromAccountKey").and_then(|v| v.as_i64()))
                    .unwrap_or(1000)
                    .clamp(1000, 1006),
            )
            .unwrap_or(1000);
            let div_id = u8::try_from(from_account_key - 999).unwrap_or(1);
            let now = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
                let nid = bill_note_id(bill_id);
                let Some(note) = snap.owner_notes.get(&nid) else {
                    return Err(rpc_err("BillNotFound", format!("Bill {bill_id} not found")));
                };
                let mut bill: CorpBillRecord = serde_json::from_str(&note.note)
                    .map_err(|_| rpc_err("BillNotFound", "Corrupt bill record"))?;
                if bill.paid {
                    return Err(rpc_err("BillAlreadyPaid", "Bill is already paid"));
                }
                if bill.debtor_id != corp_id {
                    return Err(rpc_err("AccessDenied", "Bill does not belong to caller corporation"));
                }
                let amt = IskCents(bill.amount_cents);
                crate::services::market_trading::market_orders_corp_auth::require_corp_accountant_spend_role(
                    snap,
                    corp_id,
                    char_id,
                    from_account_key,
                    now,
                    "CorpRoleRequired",
                )?;
                let corp = snap.corporations.get_mut(&corp_id)
                    .ok_or_else(|| rpc_err("CorporationNotFound", "Corporation not found"))?;
                let bal_after = corp
                    .debit_division(div_id, amt)
                    .ok_or_else(|| rpc_err("NotEnoughMoney", "Insufficient corporation division ISK to pay bill"))?;
                snap.append_journal(corp_id, "BillPayment", amt, bal_after, format!("Paid corporation bill {bill_id}"));
                if let Some(cred) = snap.corporations.get_mut(&bill.creditor_id) {
                    cred.credit_division(1, amt);
                }
                bill.paid = true;
                bill.paid_by_division = Some(from_account_key);
                save_json_note(snap, nid, -71, bill_id, format!("bill:{bill_id}"), &bill, now);
                Ok(())
            });
            Some(res.map(|()| PyRep::Bool(true)))
        }
        ("billMgr", "GetAutomaticPaySettings") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rep = ctx.db.with_snapshot(|snap| {
                let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
                let ap = snap.owner_notes.get(&autopay_note_id(corp_id))
                    .and_then(|n| serde_json::from_str::<CorpAutoPaySettings>(&n.note).ok())
                    .unwrap_or(CorpAutoPaySettings { division_id: 1000, enabled_bill_types: BTreeMap::new() });
                let mut bill_types = ap.enabled_bill_types;
                for bt in 1..=7 {
                    bill_types.entry(bt).or_insert(false);
                }
                let mut inner: Vec<(PyRep, PyRep)> = bill_types
                    .into_iter()
                    .map(|(bt, enabled)| (PyRep::Integer(bt), PyRep::Bool(enabled)))
                    .collect();
                inner.push((PyRep::String("divisionID".into()), PyRep::Integer(i64::from(ap.division_id.max(1000)))));
                PyRep::Dict(vec![(PyRep::Integer(corp_id), PyRep::Dict(inner))])
            });
            Some(Ok(rep))
        }
        ("billMgr", "SendAutomaticPaySettings") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
                if !snap.corporations.contains_key(&corp_id) {
                    return Err(rpc_err("CorporationNotFound", "Corporation not found"));
                }
                let mut ap = snap.owner_notes.get(&autopay_note_id(corp_id))
                    .and_then(|n| serde_json::from_str::<CorpAutoPaySettings>(&n.note).ok())
                    .unwrap_or(CorpAutoPaySettings { division_id: 1000, enabled_bill_types: BTreeMap::new() });
                if let Some(PyRep::Dict(entries)) = args.first() {
                    for (k, v) in entries {
                        if let Some(bt) = k.as_i64() {
                            if let PyRep::Dict(inner) = v {
                                for (ik, iv) in inner {
                                    if let Some(ibt) = ik.as_i64() {
                                        ap.enabled_bill_types.insert(ibt, iv.as_bool().unwrap_or(false));
                                    } else if ik.as_str() == Some("divisionID") {
                                        ap.division_id = u16::try_from(
                                            iv.as_i64().unwrap_or(1000).clamp(1000, 1006),
                                        )
                                        .unwrap_or(1000);
                                    }
                                }
                            } else {
                                ap.enabled_bill_types.insert(bt, v.as_bool().unwrap_or(false));
                            }
                        } else if k.as_str() == Some("divisionID") {
                            ap.division_id = u16::try_from(
                                v.as_i64().unwrap_or(1000).clamp(1000, 1006),
                            )
                            .unwrap_or(1000);
                        }
                    }
                }
                crate::services::market_trading::market_orders_corp_auth::require_corp_accountant_spend_role(
                    snap,
                    corp_id,
                    char_id,
                    ap.division_id.max(1000),
                    now,
                    "CorpRoleRequired",
                )?;
                save_json_note(snap, autopay_note_id(corp_id), -72, corp_id, format!("autopay:{corp_id}"), &ap, now);
                Ok(())
            });
            if let Err(e) = res {
                return Some(Err(e));
            }
            let _ = process_due_automatic_bills(ctx);
            Some(Ok(PyRep::Bool(true)))
        }
        ("account", "GiveCash") => Some(handle_give_cash(ctx, session, args, kwargs)),
        ("account", "SetContactCost") => Some(handle_set_contact_cost(ctx, session, args)),
        ("account", "GetDefaultContactCost") => Some(handle_get_default_contact_cost(ctx, session)),
        ("machoNet", "GetClusterGameStatisticsForClient") => Some(Ok(handle_cluster_statistics(ctx))),
        // Authoritative server wallclock latency probe (`blue.os.GetWallclockTime()`).
        ("pingService", "Ping") => Some(Ok(PyRep::Integer(ctx.now_blueos_filetime_ticks()))),
        ("localizationServer", "GetAllTextChanges") => {
            Some(crate::services::notify_emitters_skills_trade_godma::handle_get_all_text_changes(ctx, session, args))
        }
        ("localizationServer", "UpdateLocalizationQAWrap") => {
            Some(crate::services::notify_emitters_skills_trade_godma::handle_update_localization_qa_wrap(ctx, session, args))
        }
        ("localizationServer", "ReloadFSDPickle") => Some(handle_reload_fsd_pickle(ctx, session, args)),
        ("clientStatLogger", "LogString") => {
            if let Err(e) = ServerContext::require_auth(session) {
                return Some(Err(e));
            }
            let log_msg: String = args.first().and_then(|a| a.as_str()).unwrap_or("").chars().take(500).collect();
            ctx.db.with_mut_snapshot(|snap| {
                let list = &mut snap.cluster_and_runtime.client_stat_logger_strings;
                list.push(log_msg);
                if list.len() > 256 {
                    let trim = list.len() - 256;
                    list.drain(0..trim);
                }
            });
            Some(Ok(PyRep::None))
        }
        ("eveguard_report", "heartbeat_started") | ("eveguard_report", "heartbeat_stopped") => {
            // const-ok: fire-and-forget client telemetry sink returns None after logging
            debug!(session_id = session.session_id, char_id = ?session.character_id, service, method, arg_count = args.len(), "client telemetry received");
            Some(Ok(PyRep::None))
        }
        _ => None,
    }
}

fn handle_reload_fsd_pickle(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    ServerContext::require_auth(session)?;
    let qa = eve_db::service_roles::ROLE_GMH
        | eve_db::service_roles::ROLE_GML
        | eve_machonet::service_roles::ROLE_PROGRAMMER
        | eve_machonet::service_roles::ROLE_CONTENT;
    if !session.has_gm_role() && (session.role & qa) == 0 {
        return Err(BridgeRpcError {
            code: "RoleRequired".into(),
            message: "localizationServer.ReloadFSDPickle requires GM or Content/Programmer role".into(),
            client_error: None,
        });
    }
    if args.is_empty() {
        crate::services::notify_emitters_missing2::emit_update_localization_text_cache(
            ctx,
            crate::router::NotificationTarget::All,
            None,
        );
        Ok(PyRep::Bool(true))
    } else {
        Err(BridgeRpcError {
            code: "UnimplementedRPC".into(),
            message: "FSD pickle hot-reloading is not implemented".into(),
            client_error: None,
        })
    }
}

fn handle_give_cash(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::new(args, kwargs);
    let to_id = rpc.req_positive_i64(0, "toID")?;
    let amount_isk = rpc.req_positive_f64(1, "amount")?;
    let reason = super::wallet_ledger::extract_wallet_reason(&rpc, 2)?;
    if to_id == char_id {
        return Err(rpc_err("InvalidArgument", "Cannot give ISK to yourself"));
    }
    let amount = super::wallet_ledger::parse_transfer_isk_cents(amount_isk)?;
    let now = ctx.now_unix();
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let target_is_char = snap.characters.contains_key(&to_id);
        if !target_is_char && !snap.corporations.contains_key(&to_id) {
            return Err(rpc_err("InvalidRecipient", format!("Recipient {to_id} not found")));
        }
        let sender = snap.characters.get_mut(&char_id)
            .ok_or_else(|| rpc_err("CharacterNotFound", format!("Character {char_id} not found")))?;
        let new_sender_bal = sender.balance.checked_sub(amount)
            .ok_or_else(|| rpc_err("NotEnoughMoney", "Not enough ISK in wallet for this transfer"))?;
        sender.balance = new_sender_bal;
        let journal_reason = if reason.is_empty() { format!("Player donation to {to_id}") } else { format!("Player donation to {to_id}: {reason}") };
        let meta = eve_db::ledger::JournalMeta::new(eve_db::ledger::ref_types::PLAYER_DONATION, char_id, to_id, now)
            .with_context(eve_db::ledger::JournalContext::Character, char_id);
        snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
            owner_id: char_id,
            entry_type: "PlayerDonation",
            amount: IskCents(-amount.0),
            balance_after: new_sender_bal,
            reason: journal_reason,
            meta: meta.clone(),
        });

        let recipient_bal = if target_is_char {
            let rec = snap.characters.get_mut(&to_id).expect("checked above");
            rec.balance = rec.balance.checked_add(amount).unwrap_or(rec.balance);
            rec.balance
        } else {
            let corp = snap.corporations.get_mut(&to_id).expect("checked above");
            corp.credit_division(1, amount)
        };
        let rec_reason = if reason.is_empty() { format!("Player donation from {char_id}") } else { format!("Player donation from {char_id}: {reason}") };
        snap.append_journal_entry(eve_db::ledger::JournalEntryInput {
            owner_id: to_id,
            entry_type: "PlayerDonation",
            amount,
            balance_after: recipient_bal,
            reason: rec_reason,
            meta,
        });
        Ok((new_sender_bal, recipient_bal, target_is_char))
    })?;
    let (sender_bal, _recipient_bal, _target_is_char) = res;
    Ok(PyRep::Real(sender_bal.to_wire_f64()))
}

fn handle_set_contact_cost(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::positional(args);
    let cost = rpc
        .opt_non_negative_f64(0, "cost")?
        .map(IskCents::from_f64_isk);
    ctx.db.with_mut_snapshot(|snap| match cost {
        Some(c) if c.0 > 0 => { snap.character_cspa_charges.insert(char_id, c); }
        _ => { snap.character_cspa_charges.remove(&char_id); }
    });
    Ok(PyRep::None)
}

fn handle_get_default_contact_cost(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let cost = ctx.db.with_snapshot(|snap| snap.character_cspa_charges.get(&char_id).copied());
    Ok(match cost {
        Some(c) => PyRep::Real(c.to_wire_f64()),
        None => PyRep::None,
    })
}

/// `(pilotsPerSystem, dockedPerSystem, statDivisor)` built from the live online-session registry.
/// DERIVED shape: mirrors the cluster session statistics tuple (total + docked per solarSystemID).
fn handle_cluster_statistics(ctx: &ServerContext) -> PyRep {
    let mut totals: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
    ctx.db.with_snapshot(|snap| {
        for ch in snap.characters.values() {
            if !ctx.is_character_online(ch.character_id, ch.user_id) {
                continue;
            }
            let entry = totals.entry(i64::from(ch.solar_system_id)).or_insert((0, 0));
            entry.0 += 1;
            if ch.station_id.is_some() || ch.structure_id.is_some() {
                entry.1 += 1;
            }
        }
    });
    let pilots = totals.iter().map(|(sys, (total, _))| (PyRep::Integer(*sys), PyRep::Integer(*total))).collect();
    let docked = totals.iter().map(|(sys, (_, d))| (PyRep::Integer(*sys), PyRep::Integer(*d))).collect();
    PyRep::Tuple(vec![PyRep::Dict(pilots), PyRep::Dict(docked), PyRep::Real(1.0)])
}

use crate::router::rpc_registry::{
    rpc_entry, rpc_entry_with_caller, RpcCallerClass, RpcDispatchHandler, RpcEntry,
};

fn dispatch_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    // Preserve macho_cluster_mgmt::handle's pre-fallthrough calls_received["machoNet"] counter.
    if service == "machoNet" {
        if let Ok(mut state) = ctx.cluster_state.write() {
            *state.calls_received.entry(service.to_string()).or_insert(0) += 1;
        }
    }
    handle(ctx, session, service, method, args, kwargs)
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("posMgr", "GetControlTowers", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "GetMoonForTower", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "GetMoonProcessInfoForTower", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "SetSessionCheck", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "AssumeStructureControl", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "RelinquishStructureControl", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "GetStarbasePermissions", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "SetStarbasePermissions", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "GetTowerNotificationSettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "SetTowerNotifications", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "GetTowerSentrySettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "SetTowerSentrySettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "SetTowerPassword", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "GetConsumptionFactor", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "GetSiloCapacityByItemID", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "LinkResourceForTower", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "RunMoonProcessCycleforTower", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("posMgr", "ChangeStructureProvisionType", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("billMgr", "GetCorporationBills", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("billMgr", "GetCorporationBillsReceivable", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("billMgr", "CharPayBill", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("billMgr", "PayCorporationBill", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("billMgr", "GetAutomaticPaySettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("billMgr", "SendAutomaticPaySettings", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("account", "GiveCash", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("account", "SetContactCost", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("account", "GetDefaultContactCost", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry_with_caller("machoNet", "GetClusterGameStatisticsForClient", RpcCallerClass::Account, RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry_with_caller("pingService", "Ping", RpcCallerClass::Account, RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry_with_caller("localizationServer", "GetAllTextChanges", RpcCallerClass::Account, RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("localizationServer", "UpdateLocalizationQAWrap", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("localizationServer", "ReloadFSDPickle", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry_with_caller("clientStatLogger", "LogString", RpcCallerClass::Account, RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry_with_caller("eveguard_report", "heartbeat_started", RpcCallerClass::Account, RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry_with_caller("eveguard_report", "heartbeat_stopped", RpcCallerClass::Account, RpcDispatchHandler::Sync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "wallet_serverops_tests.rs"]
mod wallet_serverops_tests;

#[path = "wallet_serverops_cov_unit_tests.rs"]
#[cfg(test)]
mod wallet_serverops_cov_unit_tests;

#[cfg(test)]
mod qty_tests {
    use super::*;
    use eve_db::{InventoryFlag, InventoryItemRecord, UpwellStructureRecord, WorldRepository};
    use eve_sde::SdeRegistry;
    use std::collections::HashMap;
    use std::sync::Arc;

    #[test]
    fn moon_process_cycle_rejects_silo_stack_overflow_cleanly() {
        let sde = Arc::new(SdeRegistry::with_canonical_seed());
        let db = Arc::new(WorldRepository::with_demo_seed());
        let ctx = ServerContext::with_sde_and_repository(sde, db);
        let char_id = 90_000_001_i64;
        let corp_id = 98_000_001_i64;
        let sys_id = 30_000_142_u32;
        let tower_id = 96_990_001_i64;
        let silo_id = 96_990_002_i64;
        let stack_id = 96_990_003_i64;
        let prov_tid = 16_634_u32;

        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
            }
            snap.structures.insert(
                tower_id,
                UpwellStructureRecord {
                    structure_id: tower_id,
                    type_id: 16_213,
                    owner_corp_id: corp_id,
                    solar_system_id: sys_id,
                    position: [1_000.0, 0.0, 0.0],
                    state: "Online".into(),
                    ..Default::default()
                },
            );
            snap.items.insert(
                silo_id,
                InventoryItemRecord {
                    item_id: silo_id,
                    type_id: 14_343,
                    owner_id: corp_id,
                    location_id: tower_id,
                    quantity: 1,
                    singleton: true,
                    dynamic_attributes: HashMap::from([(eve_sde::attr_ids::CAPACITY, 1e11)]),
                    ..Default::default()
                },
            );
            snap.starbase_settings
                .entry(tower_id)
                .or_default()
                .linked_resources
                .push(silo_id);
            snap.orbital_provision_types.insert(silo_id, i64::from(prov_tid));
            snap.items.insert(
                stack_id,
                InventoryItemRecord {
                    item_id: stack_id,
                    type_id: prov_tid,
                    owner_id: corp_id,
                    location_id: silo_id,
                    flag: InventoryFlag::Unlocked,
                    quantity: i32::MAX - 5,
                    ..Default::default()
                },
            );
        });

        let mut sess = SessionState {
            user_id: Some(1),
            character_id: Some(char_id),
            corporation_id: Some(corp_id),
            corp_role: eve_db::corp_roles::ROLE_STARBASE_CONFIG,
            solar_system_id: Some(sys_id),
            ..Default::default()
        };
        let err = handle_run_moon_process_cycle_for_tower(
            &ctx,
            &mut sess,
            &[PyRep::Integer(tower_id)],
            &HashMap::new(),
        )
        .unwrap_err();
        assert_eq!(err.code, "InvalidQuantity");
        assert_eq!(
            ctx.db.with_snapshot(|s| s.items.get(&stack_id).map(|i| i.quantity)),
            Some(i32::MAX - 5)
        );
    }
}



