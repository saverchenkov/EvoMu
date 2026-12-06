//! Integration tests for open `feat:structures.*` parity rows.

#![forbid(unsafe_code)]

use eve_db::{InventoryFlag, InventoryItemRecord, UpwellStructureRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;
use eve_server::services::station_structure::structure_lifecycle as life;
use eve_server::services::station_structure::structure_upwell_ops::{load_ext_state, save_ext_state};
use glam::DVec3;
use std::collections::HashMap;

const OWNER: i64 = 90_000_001;
const OTHER_PILOT: i64 = 90_000_002;
const JITA: u32 = 30_000_144;

async fn rpc(ctx: &ServerContext, sess: &mut SessionState, service: &str, method: &str, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None).await
}

fn grant(ctx: &ServerContext, owner: i64, location: i64, type_id: u32, flag: InventoryFlag, qty: i32) -> i64 {
    ctx.db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.items.insert(id, InventoryItemRecord {
            item_id: id, type_id, owner_id: owner, location_id: location,
            flag, quantity: qty, singleton: qty == 1, version: 1, ..Default::default()
        });
        id
    })
}

async fn pilot_in_space(ctx: &ServerContext, sess_id: u64, char_id: i64, corp_name: &str, ticker: &str) -> SessionState {
    let mut sess = SessionState::new(sess_id);
    rpc(ctx, &mut sess, "authentication", "Login", &[PyRep::String("demo".into()), PyRep::String("demo-secret".into())]).await.expect("Login");
    rpc(ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(char_id)]).await.expect("Select");
    ctx.advance_secs(12);
    rpc(ctx, &mut sess, "corpRegistry", "AddCorporation", &[PyRep::String(corp_name.into()), PyRep::String(ticker.into())]).await.expect("AddCorporation");
    ctx.advance_secs(7 * 86_400 + 12);
    let ship_id = sess.ship_id.expect("ship");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = JITA;
            ch.station_id = None;
        }
        if let Some(it) = snap.items.get_mut(&ship_id) {
            it.location_id = i64::from(JITA);
        }
    });
    sess.solar_system_id = Some(JITA);
    sess.station_id = None;
    let pos = DVec3::new(0.0, 5.0e9, 0.0);
    let _ = ctx.systems.get_or_spawn(JITA).spawn_ball(Ball {
        id: ship_id, type_id: 587, position: pos, velocity: DVec3::ZERO,
        max_velocity: 300.0, inertia: 2.0, mass: 1_000_000.0, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop,
    }).await;
    sess
}

async fn anchor_upwell(ctx: &ServerContext, sess: &mut SessionState, type_id: u32, name: &str) -> Result<PyRep, BridgeRpcError> {
    let ship = sess.ship_id.expect("ship");
    let char_id = sess.character_id.expect("char");
    grant(ctx, char_id, ship, type_id, InventoryFlag::Cargo, 1);
    rpc(ctx, sess, "structureDeployment", "Anchor", &[PyRep::Integer(i64::from(type_id)), PyRep::String(name.into())]).await
}

fn extract_id(rep: &PyRep) -> i64 {
    rep.as_i64().unwrap_or_else(|| rep.dict_get("structureID").and_then(|v| v.as_i64()).expect("structureID"))
}

#[tokio::test]
async fn test_palatine_keepstar_cluster_uniqueness() {

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = pilot_in_space(&ctx, 1, OWNER, "Palatine Corp", "PALA").await;
    let null_sys = ctx.sde.solar_systems.values()
        .find(|s| s.security_status <= 0.0 && s.solar_system_id < 31_000_000 && s.region_id != life::POCHVEN_REGION_ID)
        .map(|s| s.solar_system_id)
        .expect("nullsec system");
    sess.solar_system_id = Some(null_sys);
    let ship = sess.ship_id.expect("ship");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.solar_system_id = null_sys;
        }
    });
    let _ = ctx.systems.get_or_spawn(null_sys).spawn_ball_with_meta(
        Ball { id: ship, type_id: 587, position: DVec3::new(9.0e12, 9.0e12, 9.0e12), velocity: DVec3::ZERO, max_velocity: 300.0, inertia: 1.0, mass: 1.0e6, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        ctx.build_ship_combat_state(OWNER, ship, 587),
        ctx.build_ship_slim_meta(OWNER, 587),
    ).await;

    let first = anchor_upwell(&ctx, &mut sess, life::PALATINE_KEEPSTAR_TYPE_ID, "Palatine One").await;
    assert!(first.is_ok(), "first Palatine Keepstar should anchor: {first:?}");

    ctx.systems.get_or_spawn(null_sys).set_ball_position(ship, DVec3::new(9.0e12, 9.0e12 + 5.0e9, 9.0e12)).await;

    let second = anchor_upwell(&ctx, &mut sess, life::PALATINE_KEEPSTAR_TYPE_ID, "Palatine Two").await;
    let err = second.expect_err("second Palatine Keepstar must be rejected");
    assert_eq!(err.code, "PalatineKeepstarLimitReached");
}

#[tokio::test]
async fn test_quantum_core_gate_and_anchoring_onlining_phases() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = pilot_in_space(&ctx, 2, OWNER, "Core Gate Corp", "CORE").await;

    // Verify all 8 Upwell hulls require distinct matching Quantum Cores
    let hulls = [35832u32, 35833, 35834, 35825, 35826, 35827, 35835, 35836];
    let mut core_ids = std::collections::HashSet::new();
    for h in hulls {
        let cid = life::structure_profile(&ctx, h).expect("hull profile").core_type_id.expect("core_type_id");
        assert!(core_ids.insert(cid), "hull {h} must have a unique Quantum Core type");
    }

    // 1. Deployed structure starts in AnchorVulnerable (15 min) with hull HP only
    let st_id = extract_id(&anchor_upwell(&ctx, &mut sess, 35832, "Astrahus Alpha").await.expect("Anchor Astrahus"));
    let profile = life::structure_profile(&ctx, 35832).expect("Astrahus profile");
    let st = ctx.db.with_snapshot(|s| s.structures.get(&st_id).cloned().expect("structure"));
    assert_eq!(st.state, life::STATE_ANCHOR_VULNERABLE);
    assert_eq!(st.shield_hp, 0.0);
    assert_eq!(st.armor_hp, 0.0);
    assert_eq!(st.hull_hp, profile.hull_hp);

    // Pause while taking >= 10% of damage cap during AnchorVulnerable
    let before_until = st.reinforced_until_unix;
    let dmg_pause = ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        let out = life::apply_structure_damage(&ctx, snap, &mut ext, st_id, 600.0, 1.0, OTHER_PILOT, ctx.now_unix()).expect("damage");
        save_ext_state(snap, &ext);
        out
    });
    assert!(dmg_pause.repair_paused, "qualifying damage must pause AnchorVulnerable timer");
    assert!(dmg_pause.reinforced_until_unix > before_until);

    // Killable without timers during AnchorVulnerable
    let doomed_id = 770_001;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(doomed_id, UpwellStructureRecord {
            structure_id: doomed_id, type_id: 35832, owner_corp_id: st.owner_corp_id,
            solar_system_id: JITA, name: "Doomed Anchor".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_ANCHOR_VULNERABLE.into(), quantum_core_installed: false, fuel_blocks: 0,
            shield_hp: 0.0, armor_hp: 0.0, hull_hp: 100.0, reinforced_until_unix: ctx.now_unix() + 900,
            last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        let mut ext = load_ext_state(snap);
        let out = life::apply_structure_damage(&ctx, snap, &mut ext, doomed_id, 500.0, 1.0, OTHER_PILOT, ctx.now_unix()).expect("kill");
        save_ext_state(snap, &ext);
        assert_eq!(out.state, life::STATE_DESTROYED);
        assert!(out.destruction.is_some(), "structure in AnchorVulnerable must die without reinforcement timers");
    });

    // 2. Advance past AnchorVulnerable -> Anchoring (24 h invulnerable)
    ctx.advance_secs(life::ANCHOR_VULNERABLE_SECS + 10);
    rpc(&ctx, &mut sess, "structureGuests", "GetGuests", &[PyRep::Integer(st_id)]).await.expect("sync");
    let st = ctx.db.with_snapshot(|s| s.structures.get(&st_id).cloned().expect("structure"));
    assert_eq!(st.state, life::STATE_ANCHORING);
    let invuln_err = ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        life::apply_structure_damage(&ctx, snap, &mut ext, st_id, 500.0, 1.0, OTHER_PILOT, ctx.now_unix())
    }).expect_err("Anchoring must be invulnerable");
    assert_eq!(invuln_err.code, "StructureReinforcedInvulnerable");

    // 3. Advance 24 h -> NoCore; service module cannot be brought online without Quantum Core
    ctx.advance_secs(life::ANCHORING_SECS + 1);
    rpc(&ctx, &mut sess, "structureGuests", "GetGuests", &[PyRep::Integer(st_id)]).await.expect("sync");
    let st = ctx.db.with_snapshot(|s| s.structures.get(&st_id).cloned().expect("structure"));
    assert_eq!(st.state, life::STATE_NO_CORE);

    let srv_id = grant(&ctx, st.owner_corp_id, st_id, 35894, InventoryFlag::ServiceSlot0, 1);
    let online_no_core = rpc(&ctx, &mut sess, "dogmaIM", "SetModuleOnline", &[PyRep::Integer(st_id), PyRep::Integer(srv_id)]).await;
    assert_eq!(online_no_core.expect_err("service module must not online without Quantum Core").code, "QuantumCoreRequired");

    // Wrong-hull Quantum Core (Fortizar core in Astrahus) must NOT install
    let fortizar_core = life::structure_profile(&ctx, 35833).expect("Fortizar").core_type_id.expect("Fortizar core");
    let wrong_core_item = grant(&ctx, st.owner_corp_id, st_id, fortizar_core, InventoryFlag::StructureDeedBay, 1);
    rpc(&ctx, &mut sess, "structureGuests", "GetGuests", &[PyRep::Integer(st_id)]).await.expect("sync");
    let st_still_nocore = ctx.db.with_snapshot(|s| s.structures.get(&st_id).cloned().expect("structure"));
    assert_eq!(st_still_nocore.state, life::STATE_NO_CORE);
    assert!(!st_still_nocore.quantum_core_installed);
    ctx.db.with_mut_snapshot(|snap| { snap.items.remove(&wrong_core_item); });

    // 4. Install matching Astrahus Quantum Core (56201) -> Onlining (15 min)
    let core_type = profile.core_type_id.expect("Astrahus core type");
    grant(&ctx, st.owner_corp_id, st_id, core_type, InventoryFlag::StructureDeedBay, 1);
    rpc(&ctx, &mut sess, "structureGuests", "GetGuests", &[PyRep::Integer(st_id)]).await.expect("sync");
    let st = ctx.db.with_snapshot(|s| s.structures.get(&st_id).cloned().expect("structure"));
    assert_eq!(st.state, life::STATE_ONLINING);
    assert!(st.quantum_core_installed);

    // Pause while taking >= 10% of damage cap during Onlining
    let onlining_until = st.reinforced_until_unix;
    let online_pause = ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        let out = life::apply_structure_damage(&ctx, snap, &mut ext, st_id, 600.0, 1.0, OTHER_PILOT, ctx.now_unix()).expect("damage");
        save_ext_state(snap, &ext);
        out
    });
    assert!(online_pause.repair_paused, "qualifying damage must pause Onlining timer");
    assert!(online_pause.reinforced_until_unix > onlining_until);

    // Killable without timers during Onlining
    let doomed_online_id = 770_002;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(doomed_online_id, UpwellStructureRecord {
            structure_id: doomed_online_id, type_id: 35832, owner_corp_id: st.owner_corp_id,
            solar_system_id: JITA, name: "Doomed Onlining".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_ONLINING.into(), quantum_core_installed: true, fuel_blocks: 100,
            shield_hp: 0.0, armor_hp: 0.0, hull_hp: 100.0, reinforced_until_unix: ctx.now_unix() + 900,
            last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        let mut ext = load_ext_state(snap);
        let out = life::apply_structure_damage(&ctx, snap, &mut ext, doomed_online_id, 500.0, 1.0, OTHER_PILOT, ctx.now_unix()).expect("kill");
        save_ext_state(snap, &ext);
        assert_eq!(out.state, life::STATE_DESTROYED);
        assert!(out.destruction.is_some(), "structure in Onlining must die without reinforcement timers");
    });

    // Advance past Onlining -> ShieldVulnerable (structure, armor, and shield fully healed)
    ctx.advance_secs(life::ONLINING_SECS + 10);
    rpc(&ctx, &mut sess, "structureGuests", "GetGuests", &[PyRep::Integer(st_id)]).await.expect("sync");
    let st = ctx.db.with_snapshot(|s| s.structures.get(&st_id).cloned().expect("structure"));
    assert_eq!(st.state, life::STATE_SHIELD_VULNERABLE);
    assert!(st.shield_hp >= profile.shield_hp);
    assert!(st.armor_hp >= profile.armor_hp);
    assert!(st.hull_hp >= profile.hull_hp);

    // 5. Destroy structure -> Quantum Core drops with 100% certainty in space/wreck
    let destroy_out = ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        let out = life::destroy_structure(&ctx, snap, &mut ext, st_id, OTHER_PILOT, ctx.now_unix());
        save_ext_state(snap, &ext);
        out
    });
    let dropped_core = destroy_out.dropped_core_item_id.expect("Quantum Core must drop 100% on destruction");
    let core_exists = ctx.db.with_snapshot(|snap| snap.items.get(&dropped_core).is_some_and(|i| i.type_id == core_type));
    assert!(core_exists, "Quantum Core item must exist in dropped items");
}

#[tokio::test]
async fn test_fitting_state_locks_and_pochven_anchoring() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = pilot_in_space(&ctx, 3, OWNER, "Fit Lock Corp", "FLCK").await;

    let st_id = extract_id(&anchor_upwell(&ctx, &mut sess, 35832, "Astrahus Fit").await.expect("Anchor"));
    let profile = life::structure_profile(&ctx, 35832).expect("profile");
    let mod_id = grant(&ctx, OWNER, st_id, 35894, InventoryFlag::Hangar, 1);

    // Refit refused while AnchorVulnerable -> StructureFittingLockedInState
    let saved_station = sess.station_id;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.station_id = None;
            ch.structure_id = Some(st_id);
        }
    });
    sess.station_id = None;
    sess.structure_id = Some(st_id);
    let err_anchor = rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(mod_id), PyRep::Integer(st_id), PyRep::Integer(InventoryFlag::ServiceSlot0 as i64)]).await
        .expect_err("refit must be refused while AnchorVulnerable");
    assert_eq!(err_anchor.code, "StructureFittingLockedInState");

    // Refit refused while Onlining -> StructureFittingLockedInState
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.state = life::STATE_ONLINING.into();
        }
    });
    let err_onlining = rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(mod_id), PyRep::Integer(st_id), PyRep::Integer(InventoryFlag::ServiceSlot0 as i64)]).await
        .expect_err("refit must be refused while Onlining");
    assert_eq!(err_onlining.code, "StructureFittingLockedInState");

    // Refit refused while Reinforced -> StructureFittingLockedInState
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.state = life::STATE_ARMOR_REINFORCED.into();
        }
    });
    let err_reinf = rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(mod_id), PyRep::Integer(st_id), PyRep::Integer(InventoryFlag::ServiceSlot0 as i64)]).await
        .expect_err("refit must be refused while Reinforced");
    assert_eq!(err_reinf.code, "StructureFittingLockedInState");

    // Refit refused while Repairing -> StructureRepairingCannotRefit
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.state = life::STATE_SHIELD_VULNERABLE.into();
            st.shield_hp = profile.shield_hp;
            st.armor_hp = profile.armor_hp;
            st.hull_hp = profile.hull_hp;
        }
        let mut ext = load_ext_state(snap);
        ext.lifecycle.entry(st_id).or_default().repair_until_unix = Some(ctx.now_unix() + 600);
        save_ext_state(snap, &ext);
    });
    let err_repairing = rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(mod_id), PyRep::Integer(st_id), PyRep::Integer(InventoryFlag::ServiceSlot0 as i64)]).await
        .expect_err("refit must be refused while repairing");
    assert_eq!(err_repairing.code, "StructureRepairingCannotRefit");

    // Refit refused while damaged / under attack -> StructureDamagedCannotRefit
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        ext.lifecycle.entry(st_id).or_default().repair_until_unix = None;
        save_ext_state(snap, &ext);
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.shield_hp = profile.shield_hp * 0.85;
        }
    });
    let err_damaged = rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(mod_id), PyRep::Integer(st_id), PyRep::Integer(InventoryFlag::ServiceSlot0 as i64)]).await
        .expect_err("refit must be refused when shields < 100%");
    assert_eq!(err_damaged.code, "StructureDamagedCannotRefit");

    // Transition to ShieldVulnerable with full shields -> refit succeeds
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.shield_hp = profile.shield_hp;
        }
    });
    let ok_refit = rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(mod_id), PyRep::Integer(st_id), PyRep::Integer(InventoryFlag::ServiceSlot0 as i64)]).await;
    assert!(ok_refit.is_ok(), "refit must succeed at full shields in ShieldVulnerable: {ok_refit:?}");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.structure_id = None;
            ch.station_id = saved_station;
        }
    });
    sess.structure_id = None;
    sess.station_id = saved_station;

    // Pochven anchoring restrictions: Upwell refused, existing ones remain, Customs Office requires >= 1.5 Triglavian standing
    let pochven_sys = ctx.sde.solar_systems.values().find(|s| s.region_id == life::POCHVEN_REGION_ID).map(|s| s.solar_system_id).expect("Pochven system");
    let existing_poch_id = 770_099;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(existing_poch_id, UpwellStructureRecord {
            structure_id: existing_poch_id, type_id: 35832, owner_corp_id: 98_000_001,
            solar_system_id: pochven_sys, name: "Existing Pochven Astrahus".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_SHIELD_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 100,
            shield_hp: profile.shield_hp, armor_hp: profile.armor_hp, hull_hp: profile.hull_hp,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
    });

    sess.solar_system_id = Some(pochven_sys);
    let ship = sess.ship_id.expect("ship");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.solar_system_id = pochven_sys;
        }
    });
    let _ = ctx.systems.get_or_spawn(pochven_sys).spawn_ball_with_meta(
        Ball { id: ship, type_id: 587, position: DVec3::new(9.0e12, 9.0e12, 9.0e12), velocity: DVec3::ZERO, max_velocity: 300.0, inertia: 1.0, mass: 1.0e6, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        ctx.build_ship_combat_state(OWNER, ship, 587),
        ctx.build_ship_slim_meta(OWNER, 587),
    ).await;
    let poch_upwell = anchor_upwell(&ctx, &mut sess, 35832, "Pochven Astrahus").await;
    assert_eq!(poch_upwell.expect_err("Pochven Upwell must fail").code, "AnchoringDisallowedInPochven");

    // Existing Pochven Upwell structure remains intact
    life::sync_all_structures(&ctx);
    let poch_info = rpc(&ctx, &mut sess, "structureDirectory", "GetStructureInfo", &[PyRep::Integer(existing_poch_id)]).await;
    assert!(poch_info.is_ok(), "existing Upwell structure in Pochven must remain: {poch_info:?}");

    let planet_pos = ctx.sde.celestials_in_system(pochven_sys)
        .into_iter()
        .find(|c| c.group_id == 7)
        .map(|c| c.position)
        .unwrap_or(DVec3::ZERO);
    ctx.systems.get_or_spawn(pochven_sys).set_ball_position(ship, planet_pos + DVec3::new(50_000_000.0, 0.0, 0.0)).await;
    let gantry_id = grant(&ctx, OWNER, ship, 3962, InventoryFlag::Cargo, 1);
    let low_standing = rpc(&ctx, &mut sess, "posMgr", "AnchorOrbital", &[PyRep::Integer(gantry_id)]).await;
    assert_eq!(low_standing.expect_err("Pochven POCO with < 1.5 Trig standing must fail").code, "InsufficientTriglavianStanding");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.standings.insert(500_026, 2.0);
        }
    });
    let ok_standing = rpc(&ctx, &mut sess, "posMgr", "AnchorOrbital", &[PyRep::Integer(gantry_id)]).await;
    assert!(ok_standing.is_ok(), "Pochven POCO with >= 1.5 Trig standing should succeed: {ok_standing:?}");
}

#[tokio::test]
async fn test_reinforce_hour_hack_reveal_and_ewar_immunity() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = pilot_in_space(&ctx, 4, OWNER, "Hack Owner Corp", "HACK").await;
    let st_id = extract_id(&anchor_upwell(&ctx, &mut sess, 35832, "Astrahus Hack").await.expect("Anchor"));

    // Spawn structure ball & hacker ship ball in Jita
    let st_pos = ctx.db.with_snapshot(|s| DVec3::from_array(s.structures.get(&st_id).expect("st").position));
    let jita_sys = ctx.systems.get_or_spawn(JITA);
    let _ = jita_sys.spawn_ball(Ball {
        id: st_id, type_id: 35832, position: st_pos, velocity: DVec3::ZERO,
        max_velocity: 0.0, inertia: 1.0, mass: 1.0e9, radius: 1_000.0, speed_fraction: 0.0, mode: MovementMode::Stop,
    }).await;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OTHER_PILOT) {
            ch.user_id = 1;
            ch.solar_system_id = JITA;
            ch.station_id = None;
        }
    });
    let mut hacker_sess = SessionState::new(5);
    rpc(&ctx, &mut hacker_sess, "authentication", "Login", &[PyRep::String("demo".into()), PyRep::String("demo-secret".into())]).await.expect("Login");
    rpc(&ctx, &mut hacker_sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(OTHER_PILOT)]).await.expect("Select");
    ctx.advance_secs(12);
    hacker_sess.solar_system_id = Some(JITA);
    hacker_sess.station_id = None;
    let hacker_ship = hacker_sess.ship_id.expect("hacker_ship");
    let _ = jita_sys.spawn_ball(Ball {
        id: hacker_ship, type_id: 587, position: st_pos + DVec3::new(900.0, 0.0, 0.0), velocity: DVec3::ZERO,
        max_velocity: 300.0, inertia: 2.0, mass: 1_000_000.0, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop,
    }).await;
    let _ = jita_sys.add_target_lock(hacker_ship, eve_destiny::TargetLock {
        target_id: st_id, lock_time_ms: 0.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None,
    }).await;

    // EWAR immunity: activate ECM, dampener, weapon disruptor, target painter, web, warp scrambler, and energy neutralizer
    let ewar_groups = [201u32, 208, 291, 379, 65, 52, 71];
    for (idx, grp) in ewar_groups.into_iter().enumerate() {
        let mod_tid = ctx.sde.types.values().find(|t| t.group_id == grp).map(|t| t.type_id).unwrap_or_else(|| panic!("missing EWAR group {grp}"));
        let flag = InventoryFlag::from_u16(19 + idx as u16);
        let mod_id = grant(&ctx, OTHER_PILOT, hacker_ship, mod_tid, flag, 1);
        let act = rpc(&ctx, &mut hacker_sess, "dogmaIM", "Activate", &[PyRep::Integer(mod_id), PyRep::String("default".into()), PyRep::Integer(st_id)]).await
            .unwrap_or_else(|e| panic!("EWAR group {grp} activate failed: {e:?}"));
        assert_eq!(act.dict_get("immune"), Some(&PyRep::Bool(true)), "structure must be immune to EWAR group {grp}");
        assert_eq!(act.dict_get("ewarAssistRecorded"), Some(&PyRep::Bool(false)), "EWAR group {grp} must have no effect");
    }

    // Non-member cannot see reinforce hour before hack
    let before = rpc(&ctx, &mut hacker_sess, "structureDirectory", "GetStructureInfo", &[PyRep::Integer(st_id)]).await.expect("GetStructureInfo before");
    assert_eq!(before.dict_get("reinforceHour"), Some(&PyRep::None), "reinforceHour must be hidden before hack");

    // Data Analyzer hack reveals reinforce hour to hacker
    let data_an_ii = ctx.sde.types.values().find(|t| t.name == "Data Analyzer II").map(|t| t.type_id).unwrap_or(22175);
    let memetic_rig = ctx.sde.types.values().find(|t| t.name == "Memetic Algorithm Bank II").map(|t| t.type_id);
    let heron_tid = ctx.sde.types.values().find(|t| t.name == "Buzzard").map(|t| t.type_id).unwrap_or(605);
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(OTHER_PILOT).or_default().insert(21_718, eve_db::TrainedSkillRecord {
            type_id: 21_718, level: 5, skill_points: 256_000.0,
        });
        if let Some(sh) = snap.items.get_mut(&hacker_ship) {
            sh.type_id = heron_tid;
        }
    });
    let _data_mod = grant(&ctx, OTHER_PILOT, hacker_ship, data_an_ii, InventoryFlag::MedSlot7, 1);
    if let Some(rig_tid) = memetic_rig {
        let _r0 = grant(&ctx, OTHER_PILOT, hacker_ship, rig_tid, InventoryFlag::RigSlot0, 1);
        let _r1 = grant(&ctx, OTHER_PILOT, hacker_ship, rig_tid, InventoryFlag::RigSlot1, 1);
    }
    let start = rpc(&ctx, &mut hacker_sess, "hackingMgr", "StartNewGameInstance", &[PyRep::Integer(st_id)]).await.expect("StartNewGameInstance");
    assert_eq!(start.dict_get("status").and_then(|v| v.as_str()), Some("InProgress"));
    let grid_size = start.dict_get("gridSize").and_then(|v| v.as_i64()).unwrap_or(24) as u32;
    let mut revealed: std::collections::HashSet<u32> = std::collections::HashSet::from([0]);
    let mut non_blocking: std::collections::HashSet<u32> = std::collections::HashSet::from([0]);
    let mut blockers: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut core_tile: Option<u32> = None;
    let mut won = false;
    for _ in 0..(grid_size * 4) {
        let target = if let Some(c) = core_tile {
            c
        } else if let Some(t) = (0..grid_size).find(|&t| {
            !revealed.contains(&t)
                && non_blocking
                    .iter()
                    .any(|&adj| eve_server::services::pve_hacking_sites::hacking_hex_distance(adj, t) == 1)
        }) {
            t
        } else if let Some(&b) = blockers.iter().next() {
            for slot in 0..4_i64 {
                let _ = rpc(&ctx, &mut hacker_sess, "hackingMgr", "UsedUtilityElementOnVirus", &[PyRep::Integer(st_id), PyRep::Integer(slot), PyRep::Integer(b as i64)]).await;
            }
            b
        } else {
            break;
        };
        if core_tile == Some(target) {
            for slot in 0..4_i64 {
                let _ = rpc(&ctx, &mut hacker_sess, "hackingMgr", "UsedUtilityElementOnVirus", &[PyRep::Integer(st_id), PyRep::Integer(slot), PyRep::Integer(target as i64)]).await;
            }
        }
        let step = rpc(&ctx, &mut hacker_sess, "hackingMgr", "ClickedOnTile", &[PyRep::Integer(st_id), PyRep::Integer(target as i64)]).await
            .unwrap_or_else(|e| panic!("ClickedOnTile({target}) failed: {e:?}"));
        revealed.insert(target);
        let status = step.dict_get("status").and_then(|v| v.as_str()).unwrap_or("");
        if status == "Won" {
            won = true;
            break;
        }
        if status == "Failed" {
            break;
        }
        let kind = step.dict_get("nodeKind").and_then(|v| v.as_str()).unwrap_or("");
        let coh = step.dict_get("nodeCoherence").and_then(|v| v.as_i64()).unwrap_or(0);
        if kind == "SystemCore" && coh > 0 {
            core_tile = Some(target);
        } else if matches!(kind, "Firewall" | "Antivirus" | "RestorationNode" | "VirusSuppressor") && coh > 0 {
            blockers.insert(target);
        } else {
            blockers.remove(&target);
            non_blocking.insert(target);
        }
    }
    assert!(won, "Data Analyzer hack must complete with Won");

    let after = rpc(&ctx, &mut hacker_sess, "structureDirectory", "GetStructureInfo", &[PyRep::Integer(st_id)]).await.expect("GetStructureInfo after");
    assert!(after.dict_get("reinforceHour").and_then(|v| v.as_i64()).is_some(), "reinforceHour must be revealed after hack");
}

#[allow(unused_imports, dead_code)]
mod structure_reinforce_tether_and_fulcrum {
    use super::*;

// Integration tests for Upwell structure reinforcement, tethering, and fulcrum parity rows.


use eve_db::{InventoryFlag, InventoryItemRecord, UpwellStructureRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;
use eve_server::services::space_destiny::space_nav_travel::sync_tether;
use eve_server::services::station_structure::structure_lifecycle as life;
use eve_server::services::station_structure::structure_upwell_ops::{load_ext_state, save_ext_state};
use glam::DVec3;
use std::collections::HashMap;

const OWNER: i64 = 90_000_001;
const OTHER_PILOT: i64 = 90_000_002;
const JITA: u32 = 30_000_142;
const FULCRUM_STATION_ID: i64 = 60_015_187;

async fn rpc(ctx: &ServerContext, sess: &mut SessionState, service: &str, method: &str, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None).await
}

fn grant(ctx: &ServerContext, owner: i64, location: i64, type_id: u32, flag: InventoryFlag, qty: i32) -> i64 {
    ctx.db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.items.insert(id, InventoryItemRecord {
            item_id: id, type_id, owner_id: owner, location_id: location,
            flag, quantity: qty, singleton: qty == 1, version: 1, ..Default::default()
        });
        id
    })
}

async fn pilot_in_space_user(ctx: &ServerContext, sess_id: u64, user: &str, char_id: i64, corp_name: &str, ticker: &str) -> SessionState {
    let mut sess = SessionState::new(sess_id);
    rpc(ctx, &mut sess, "authentication", "Login", &[PyRep::String(user.into()), PyRep::String("demo-secret".into())]).await.expect("Login");
    rpc(ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(char_id)]).await.expect("Select");
    ctx.advance_secs(12);
    rpc(ctx, &mut sess, "corpRegistry", "AddCorporation", &[PyRep::String(corp_name.into()), PyRep::String(ticker.into())]).await.expect("AddCorporation");
    ctx.advance_secs(12);
    rpc(ctx, &mut sess, "structureDocking", "Undock", &[]).await.expect("Undock");
    let st_pos = ctx.sde.stations.values().find(|s| s.solar_system_id == JITA).map(|s| s.position).unwrap_or(DVec3::ZERO);
    let pos = st_pos + DVec3::new(0.0, 5.0e9, 0.0);
    ctx.systems.get_or_spawn(JITA).set_ball_position(sess.ship_id.expect("ship"), pos).await;
    sess
}

async fn pilot_in_space(ctx: &ServerContext, sess_id: u64, char_id: i64, corp_name: &str, ticker: &str) -> SessionState {
    pilot_in_space_user(ctx, sess_id, "demo", char_id, corp_name, ticker).await
}

#[test]
fn test_reinforce_durations_and_exit_time_rules() {

    // Armor reinforcement durations table
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Medium, life::SpaceClass::Wormhole, life::PowerState::FullPower), Some(216_000));
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Medium, life::SpaceClass::LowNullSec, life::PowerState::FullPower), Some(302_400));
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Medium, life::SpaceClass::HighSec, life::PowerState::FullPower), Some(388_800));
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Medium, life::SpaceClass::WarHq, life::PowerState::FullPower), Some(86_400));
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Large, life::SpaceClass::HighSec, life::PowerState::FullPower), Some(86_400));
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::XLarge, life::SpaceClass::LowNullSec, life::PowerState::FullPower), Some(86_400));
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Flex, life::SpaceClass::LowNullSec, life::PowerState::FullPower), None);
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Large, life::SpaceClass::LowNullSec, life::PowerState::Abandoned), None);
    assert_eq!(life::armor_reinforcement_secs(life::HullClass::Large, life::SpaceClass::LowNullSec, life::PowerState::LowPower), None);

    // Hull reinforcement durations table
    assert_eq!(life::hull_reinforcement_secs(life::HullClass::Large, life::SpaceClass::Wormhole, life::PowerState::FullPower), Some(129_600));
    assert_eq!(life::hull_reinforcement_secs(life::HullClass::Large, life::SpaceClass::LowNullSec, life::PowerState::FullPower), Some(216_000));
    assert_eq!(life::hull_reinforcement_secs(life::HullClass::XLarge, life::SpaceClass::HighSec, life::PowerState::FullPower), Some(388_800));
    assert_eq!(life::hull_reinforcement_secs(life::HullClass::Large, life::SpaceClass::WarHq, life::PowerState::FullPower), Some(86_400));
    assert_eq!(life::hull_reinforcement_secs(life::HullClass::Flex, life::SpaceClass::LowNullSec, life::PowerState::FullPower), Some(1_800));
    assert_eq!(life::hull_reinforcement_secs(life::HullClass::Medium, life::SpaceClass::HighSec, life::PowerState::FullPower), None);
    assert_eq!(life::hull_reinforcement_secs(life::HullClass::Large, life::SpaceClass::HighSec, life::PowerState::Abandoned), None);

    // Jitter never rolling over UTC day
    let base_exit = 1_700_006_400;
    let jittered = life::apply_reinforce_jitter(base_exit, -10_800, 10_800);
    assert_eq!(jittered / 86_400, base_exit / 86_400, "jitter must never roll exit to previous UTC day");
    let late_exit = 1_700_092_000;
    let jittered_late = life::apply_reinforce_jitter(late_exit, 10_800, 10_800);
    assert_eq!(jittered_late / 86_400, late_exit / 86_400, "jitter must never roll exit to next UTC day");

    // In-flow transitions: Large structure (Fortizar 35833) in Low-sec with online service module
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let lowsec_sys = ctx.sde.solar_systems.values().find(|s| s.security_status > 0.0 && s.security_status < 0.45).map(|s| s.solar_system_id).expect("lowsec");
    let fort_prof = life::structure_profile(&ctx, 35833).expect("Fortizar profile");
    let fort_id = 780_001;
    let t0 = 1_700_010_000u64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(fort_id, UpwellStructureRecord {
            structure_id: fort_id, type_id: 35833, owner_corp_id: 98_000_001,
            solar_system_id: lowsec_sys, name: "Fortizar Flow".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_SHIELD_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 100,
            shield_hp: 100.0, armor_hp: fort_prof.armor_hp, hull_hp: fort_prof.hull_hp,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        snap.items.insert(fort_id + 1, InventoryItemRecord {
            item_id: fort_id + 1, type_id: 35892, owner_id: 98_000_001, location_id: fort_id,
            flag: InventoryFlag::ServiceSlot0, quantity: 1, singleton: true, ..Default::default()
        });
        snap.module_online_states.insert(fort_id + 1, true);
        snap.structure_vulnerability_windows.insert(fort_id, (18, 0));
        let mut ext = load_ext_state(snap);
        // Simulate a 2-hour shield fight before depletion: exit time must be anchored to shield_fight_started_unix (t0), not fight duration
        ext.lifecycle.entry(fort_id).or_default().shield_fight_started_unix = Some(t0);
        let out_sh = life::apply_structure_damage(&ctx, snap, &mut ext, fort_id, 500.0, 1.0, OTHER_PILOT, t0 + 7_200).expect("deplete shield");
        assert_eq!(out_sh.state, life::STATE_ARMOR_REINFORCED);
        let unjittered_armor = ext.lifecycle.get(&fort_id).and_then(|l| l.unjittered_reinforce_exit_unix).expect("unjittered armor exit");
        assert_eq!((unjittered_armor % 86_400) / 3_600, 18, "exit hour must match owner's chosen hour (18:00 UTC)");
        assert_eq!(unjittered_armor, life::next_reinforce_exit(t0 + 86_400, 18), "armor exit must be computed from shield fight start, not fight duration");

        // Transition to ArmorVulnerable and deplete armor -> HullReinforced anchored to shield fight date (t0 + 24h + 2.5d)
        let armor_exit = out_sh.reinforced_until_unix;
        life::sync_structure(&ctx, snap, &mut ext, fort_id, armor_exit + 1);
        assert_eq!(snap.structures.get(&fort_id).unwrap().state, life::STATE_ARMOR_VULNERABLE);
        if let Some(s) = snap.structures.get_mut(&fort_id) { s.armor_hp = 100.0; }
        let out_ar = life::apply_structure_damage(&ctx, snap, &mut ext, fort_id, 500.0, 1.0, OTHER_PILOT, armor_exit + 3_600).expect("deplete armor");
        assert_eq!(out_ar.state, life::STATE_HULL_REINFORCED);
        let unjittered_hull = ext.lifecycle.get(&fort_id).and_then(|l| l.unjittered_reinforce_exit_unix).expect("unjittered hull exit");
        assert_eq!(unjittered_hull, life::next_reinforce_exit(t0 + 86_400 + 216_000, 18), "shield fight date must fix later hull timer date");
        save_ext_state(snap, &ext);
    });

    // Low-power Large structure skips armor reinforcement and goes straight to ArmorVulnerable
    let lp_id = 780_002;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(lp_id, UpwellStructureRecord {
            structure_id: lp_id, type_id: 35833, owner_corp_id: 98_000_001,
            solar_system_id: lowsec_sys, name: "LowPower Fortizar".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_SHIELD_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 0,
            shield_hp: 100.0, armor_hp: fort_prof.armor_hp, hull_hp: fort_prof.hull_hp,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        let mut ext = load_ext_state(snap);
        let out = life::apply_structure_damage(&ctx, snap, &mut ext, lp_id, 500.0, 1.0, OTHER_PILOT, t0).expect("deplete low-power shield");
        assert_eq!(out.state, life::STATE_ARMOR_VULNERABLE, "low-power Large/XL must skip armor reinforcement");
        save_ext_state(snap, &ext);
    });

    // Medium structure (Astrahus 35832) has no hull timer -> ArmorVulnerable goes straight to HullVulnerable
    let med_id = 780_003;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(med_id, UpwellStructureRecord {
            structure_id: med_id, type_id: 35832, owner_corp_id: 98_000_001,
            solar_system_id: lowsec_sys, name: "Medium Astrahus".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_ARMOR_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 100,
            shield_hp: 0.0, armor_hp: 100.0, hull_hp: 100_000.0,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        let mut ext = load_ext_state(snap);
        let out = life::apply_structure_damage(&ctx, snap, &mut ext, med_id, 500.0, 1.0, OTHER_PILOT, t0).expect("deplete medium armor");
        assert_eq!(out.state, life::STATE_HULL_VULNERABLE, "Medium structure must skip hull reinforcement");
        save_ext_state(snap, &ext);
    });
}

#[test]
fn test_repair_timer_pause_threshold_and_vulnerability_window() {

    assert_eq!(life::REPAIR_SHIELD_ARMOR_SECS, 900);
    assert_eq!(life::REPAIR_HULL_SECS, 1_800);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let profile = life::structure_profile(&ctx, 35832).expect("Astrahus profile");
    let now = ctx.now_unix();

    // 1. Armor vulnerability window (15 min): pauses on >= 10% damage cap, does NOT pause below 10%, repairs to 100%
    let st_armor = 781_001;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(st_armor, UpwellStructureRecord {
            structure_id: st_armor, type_id: 35832, owner_corp_id: 98_000_001,
            solar_system_id: JITA, name: "Armor Repair Test".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_ARMOR_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 100,
            shield_hp: 0.0, armor_hp: profile.armor_hp * 0.5, hull_hp: profile.hull_hp,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        let mut ext = load_ext_state(snap);
        ext.lifecycle.entry(st_armor).or_default().repair_until_unix = Some(now + life::REPAIR_SHIELD_ARMOR_SECS);
        // Qualifying damage (>= 10% damage cap) pauses repair timer
        let paused = life::apply_structure_damage(&ctx, snap, &mut ext, st_armor, 600.0, 1.0, OTHER_PILOT, now + 100).expect("qualifying");
        assert!(paused.repair_paused, "damage >= 10% of damage cap must pause armor repair timer");
        let after_pause = ext.lifecycle.get(&st_armor).and_then(|l| l.repair_until_unix).expect("repair_until");
        assert!(after_pause > now + life::REPAIR_SHIELD_ARMOR_SECS);

        // Below-threshold damage (< 10% damage cap) does NOT pause repair timer
        let not_paused = life::apply_structure_damage(&ctx, snap, &mut ext, st_armor, 200.0, 1.0, OTHER_PILOT, now + 105).expect("below threshold");
        assert!(!not_paused.repair_paused, "damage < 10% of damage cap must not pause repair timer");
        assert_eq!(ext.lifecycle.get(&st_armor).and_then(|l| l.repair_until_unix), Some(after_pause));

        // Uninterrupted countdown to 0 repairs all hull, armor, and shields back to 100% and returns to ShieldVulnerable
        life::sync_structure(&ctx, snap, &mut ext, st_armor, after_pause + 1);
        save_ext_state(snap, &ext);
    });
    let st = ctx.db.with_snapshot(|snap| snap.structures.get(&st_armor).cloned().expect("structure"));
    assert_eq!(st.state, life::STATE_SHIELD_VULNERABLE);
    assert!(st.shield_hp >= profile.shield_hp);
    assert!(st.armor_hp >= profile.armor_hp);
    assert!(st.hull_hp >= profile.hull_hp);

    // 2. Hull vulnerability window (30 min = 1800s) & Abandoned structure rules
    let st_hull = 781_002;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(st_hull, UpwellStructureRecord {
            structure_id: st_hull, type_id: 35832, owner_corp_id: 98_000_001,
            solar_system_id: JITA, name: "Abandoned Hull Repair Test".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_HULL_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 0,
            shield_hp: 0.0, armor_hp: 0.0, hull_hp: profile.hull_hp * 0.5,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        let mut ext = load_ext_state(snap);
        ext.lifecycle.entry(st_hull).or_default().low_power_since_unix = Some(now - life::ABANDON_AFTER_LOW_POWER_SECS - 10);
        assert_eq!(life::power_state(&ctx, snap, &ext, snap.structures.get(&st_hull).unwrap(), now), life::PowerState::Abandoned);
        let out = life::apply_structure_damage(&ctx, snap, &mut ext, st_hull, 200.0, 1.0, OTHER_PILOT, now).expect("abandoned hull damage");
        assert!(!out.repair_paused);
        let hull_repair_until = ext.lifecycle.get(&st_hull).and_then(|l| l.repair_until_unix).expect("hull repair_until");
        assert_eq!(hull_repair_until, now + life::REPAIR_HULL_SECS, "hull repair timer must be 30 min (1800s)");
        // Not repaired after 15 min
        life::sync_structure(&ctx, snap, &mut ext, st_hull, now + 900);
        assert_eq!(snap.structures.get(&st_hull).unwrap().state, life::STATE_HULL_VULNERABLE);
        // Repaired to 100% ShieldVulnerable after 30 min
        life::sync_structure(&ctx, snap, &mut ext, st_hull, hull_repair_until + 1);
        save_ext_state(snap, &ext);
    });
    let st_h = ctx.db.with_snapshot(|snap| snap.structures.get(&st_hull).cloned().expect("structure"));
    assert_eq!(st_h.state, life::STATE_SHIELD_VULNERABLE);
    assert!(st_h.shield_hp >= profile.shield_hp);
    assert!(st_h.armor_hp >= profile.armor_hp);
    assert!(st_h.hull_hp >= profile.hull_hp);
}

#[tokio::test]
async fn test_tether_eligibility_restrictions_and_docking_lock() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = pilot_in_space(&ctx, 6, OWNER, "Tether Corp", "TETH").await;
    let ship = sess.ship_id.expect("ship");
    let st_pos = ctx.systems.get_or_spawn(JITA).get_ball_snapshot(ship).await.expect("q").expect("b").1.position;
    let profile = life::structure_profile(&ctx, 35832).expect("profile");
    let st_id = 782_001;
    let owner_corp = ctx.db.get_character(OWNER).expect("owner").corporation_id;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(st_id, UpwellStructureRecord {
            structure_id: st_id, type_id: 35832, owner_corp_id: owner_corp,
            solar_system_id: JITA, name: "Astrahus Tether".into(), position: st_pos.to_array(),
            state: life::STATE_SHIELD_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 100,
            shield_hp: profile.shield_hp, armor_hp: profile.armor_hp, hull_hp: profile.hull_hp,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
    });

    // Damage shield, armor, and hull (using expect, never if-let) and verify passive repair + untargetability
    let sys = ctx.systems.get_or_spawn(JITA);
    let mut cs = sys.get_combat_state(ship).await.expect("query").expect("combat state");
    cs.shield_hp = cs.max_shield_hp * 0.5;
    cs.armor_hp = cs.max_armor_hp * 0.5;
    cs.structure_hp = cs.max_structure_hp * 0.5;
    sys.set_combat_state(ship, cs).await.expect("set combat state");

    sync_tether(&ctx, OWNER, JITA, ship).await;
    let cs_teth = sys.get_combat_state(ship).await.expect("query").expect("cs");
    assert!(cs_teth.is_tethered, "ship with docking rights at cored structure must tether");
    assert!(cs_teth.shield_hp > cs_teth.max_shield_hp * 0.5, "tethered ship must receive passive shield repair");
    assert!(cs_teth.armor_hp > cs_teth.max_armor_hp * 0.5, "tethered ship must receive passive armor repair");
    assert!(cs_teth.structure_hp > cs_teth.max_structure_hp * 0.5, "tethered ship must receive passive hull repair");

    // Tethered ship cannot be targeted
    let hostile_ship = 999_001;
    let mut hostile_sess = SessionState::new(7);
    hostile_sess.user_id = Some(2);
    hostile_sess.character_id = Some(OTHER_PILOT);
    hostile_sess.solar_system_id = Some(JITA);
    hostile_sess.ship_id = Some(hostile_ship);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OTHER_PILOT) {
            ch.active_ship_id = hostile_ship;
            ch.solar_system_id = JITA;
        }
        snap.items.insert(hostile_ship, InventoryItemRecord {
            item_id: hostile_ship, type_id: 587, owner_id: OTHER_PILOT, location_id: i64::from(JITA),
            flag: InventoryFlag::None, quantity: 1, singleton: true, ..Default::default()
        });
    });
    let _ = sys.spawn_ball_with_meta(
        Ball { id: hostile_ship, type_id: 587, position: st_pos + DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 300.0, inertia: 1.0, mass: 1.0e6, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        ctx.build_ship_combat_state(OTHER_PILOT, hostile_ship, 587),
        ctx.build_ship_slim_meta(OTHER_PILOT, 587),
    ).await;
    let lock_err = rpc(&ctx, &mut hostile_sess, "dogmaIM", "AddTarget", &[PyRep::Integer(ship)]).await
        .expect_err("tethered ship must not be targetable");
    assert_eq!(lock_err.code, "TargetInvulnerable");

    // Blocked actions while tethered: offensive module / smartbomb -> CantActivateWhileTethered
    let sb_tid = ctx.sde.types.values().find(|t| t.group_id == 72).map(|t| t.type_id).expect("smartbomb");
    let sb_id = grant(&ctx, OWNER, ship, sb_tid, InventoryFlag::HiSlot0, 1);
    let sb_err = rpc(&ctx, &mut sess, "dogmaIM", "Activate", &[PyRep::Integer(sb_id), PyRep::String("default".into())]).await
        .expect_err("smartbomb must be refused while tethered");
    assert_eq!(sb_err.code, "CantActivateWhileTethered");

    // Tether breaks on: locking a target
    let _ = sys.add_target_lock(ship, eve_destiny::TargetLock {
        target_id: hostile_ship, lock_time_ms: 0.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None,
    }).await;
    sync_tether(&ctx, OWNER, JITA, ship).await;
    assert!(!sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered, "tether must break on locking a target");
    let _ = sys.remove_target_lock(ship, hostile_ship).await;
    sync_tether(&ctx, OWNER, JITA, ship).await;
    assert!(sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered);

    // Tether breaks on: activating a bastion / cyno module (group 515 / 658)
    let cyno_tid = ctx.sde.types.values().find(|t| t.group_id == 658).map(|t| t.type_id).expect("cyno");
    let cyno_id = grant(&ctx, OWNER, ship, cyno_tid, InventoryFlag::HiSlot1, 1);
    ctx.db.with_mut_snapshot(|snap| { snap.module_active_states.insert(cyno_id); });
    sync_tether(&ctx, OWNER, JITA, ship).await;
    assert!(!sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered, "tether must break on cyno/bastion module");
    ctx.db.with_mut_snapshot(|snap| { snap.module_active_states.remove(&cyno_id); });
    sync_tether(&ctx, OWNER, JITA, ship).await;
    assert!(sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered);

    // Tether breaks on: leaving 10 km-from-docking-ring range
    sys.set_ball_position(ship, st_pos + DVec3::new(500_000.0, 0.0, 0.0)).await;
    sync_tether(&ctx, OWNER, JITA, ship).await;
    assert!(!sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered, "tether must break beyond docking perimeter");
    sys.set_ball_position(ship, st_pos).await;

    // Tether refused for: structure without quantum core, unpiloted ship, warp-scrambled ship
    ctx.db.with_mut_snapshot(|snap| { snap.structures.get_mut(&st_id).unwrap().quantum_core_installed = false; });
    sync_tether(&ctx, OWNER, JITA, ship).await;
    assert!(!sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered, "tether refused without quantum core");
    ctx.db.with_mut_snapshot(|snap| { snap.structures.get_mut(&st_id).unwrap().quantum_core_installed = true; });

    // Unpiloted ship (char_id == 0)
    sync_tether(&ctx, 0, JITA, ship).await;
    assert!(!sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered, "tether refused for unpiloted ship");

    // Warp-scrambled ship
    let mut cs_scram = sys.get_combat_state(ship).await.expect("q").expect("cs");
    cs_scram.warp_scramble_strength = 2;
    sys.set_combat_state(ship, cs_scram).await.expect("set scram");
    sync_tether(&ctx, OWNER, JITA, ship).await;
    assert!(!sys.get_combat_state(ship).await.expect("q").expect("cs").is_tethered, "tether refused when warp-scrambled");
}

#[tokio::test]
async fn test_asset_safety_fulcrum_and_reprocessing_rigs() {

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = pilot_in_space(&ctx, 8, OWNER, "Asset Fulcrum Corp", "ASFC").await;

    // 1. Asset safety: 20-day transit timer, 0.5% same-system fee, 15% cross-system/lowsec fee, wormhole loot drop
    assert_eq!(life::ASSET_SAFETY_AUTO_DELIVERY_SECS, 20 * 86_400);
    let lowsec_station_rec = ctx.sde.stations.values()
        .find(|st| ctx.sde.solar_systems.get(&st.solar_system_id).is_some_and(|s| s.security_status > 0.0 && s.security_status < 0.45))
        .expect("lowsec station");
    let lowsec_sys = lowsec_station_rec.solar_system_id;
    let lowsec_station = lowsec_station_rec.station_id;
    let null_sys = 30_001_161; // HED-GP (stationless nullsec)
    let null_station_id = life::nearest_npc_station_from_pos(&ctx, null_sys, DVec3::ZERO).expect("null nearest lowsec");
    let null_station_sys = ctx.sde.stations.get(&null_station_id).unwrap().solar_system_id;
    assert_ne!(null_station_sys, null_sys, "null-sec auto delivery transits cross-system to low-sec");

    let st_same = 783_001;
    let st_auto = 783_002;
    let st_wh = 783_003;
    let wh_sys = ctx.sde.solar_systems.values().find(|s| s.solar_system_id >= 31_000_000).map(|s| s.solar_system_id).expect("wormhole");

    let (wrap_same, wrap_auto) = ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.balance = eve_db::IskCents::from_f64_isk(1_000_000_000.0);
        }
        for (sid, sys_id) in [(st_same, lowsec_sys), (st_auto, null_sys), (st_wh, wh_sys)] {
            snap.structures.insert(sid, UpwellStructureRecord {
                structure_id: sid, type_id: 35832, owner_corp_id: 98_000_001,
                solar_system_id: sys_id, name: format!("AS {sid}"), position: [0.0, 0.0, 0.0],
                state: life::STATE_SHIELD_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 100,
                shield_hp: 100.0, armor_hp: 100.0, hull_hp: 100.0,
                reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
            });
            snap.items.insert(sid + 50, InventoryItemRecord {
                item_id: sid + 50, type_id: 587, owner_id: OWNER, location_id: sid,
                flag: InventoryFlag::Hangar, quantity: 10, singleton: false, ..Default::default()
            });
        }
        let mut ext = load_ext_state(snap);
        let out_same = life::destroy_structure(&ctx, snap, &mut ext, st_same, OTHER_PILOT, ctx.now_unix());
        let out_auto = life::destroy_structure(&ctx, snap, &mut ext, st_auto, OTHER_PILOT, ctx.now_unix());
        let out_wh = life::destroy_structure(&ctx, snap, &mut ext, st_wh, OTHER_PILOT, ctx.now_unix());
        save_ext_state(snap, &ext);
        assert!(out_wh.asset_safety_wrap_ids.is_empty(), "wormhole structure must not create asset safety wraps");
        assert!(out_wh.dropped_item_ids.contains(&(st_wh + 50)), "wormhole structure items must drop as loot");
        (out_same.asset_safety_wrap_ids[0], out_auto.asset_safety_wrap_ids[0])
    });

    // Advance 6 days -> same-system claim charges 0.5% fee
    ctx.advance_secs(6 * 86_400);
    let bal_before_same = ctx.db.get_character(OWNER).unwrap().balance.to_wire_f64();
    let res_same = rpc(&ctx, &mut sess, "structureAssetSafety", "MoveSafetyWrapToStructure", &[PyRep::Integer(wrap_same), PyRep::Integer(lowsec_station)]).await.expect("same-system claim");
    let fee_same = res_same.dict_get("feePaidISK").and_then(|v| v.as_f64()).expect("feePaidISK");
    let bal_after_same = ctx.db.get_character(OWNER).unwrap().balance.to_wire_f64();
    assert!(fee_same > 0.0 && (bal_before_same - bal_after_same - fee_same).abs() < 0.01);

    // Advance 15 more days (total 21 days >= 20 days) -> auto-delivered cross-system to null_station_id, claim charges 15% fee (30x the 0.5% fee!)
    ctx.advance_secs(15 * 86_400);
    let res_auto = rpc(&ctx, &mut sess, "structureAssetSafety", "MoveSafetyWrapToStructure", &[PyRep::Integer(wrap_auto), PyRep::Integer(null_station_id)]).await.expect("auto-delivered claim");
    let fee_auto = res_auto.dict_get("feePaidISK").and_then(|v| v.as_f64()).expect("feePaidISK");
    assert!((fee_auto / fee_same - 30.0).abs() < 0.1, "15% fee must be 30x the 0.5% same-system fee: {fee_auto} vs {fee_same}");

    // 2. Fulcrum alignment services: real ship in space in Zarzakh
    let fulcrum_st = ctx.sde.stations.get(&FULCRUM_STATION_ID).expect("Fulcrum station in SDE");
    let zarzakh_sys = fulcrum_st.solar_system_id;
    let ship = sess.ship_id.expect("ship");
    sess.solar_system_id = Some(zarzakh_sys);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.solar_system_id = zarzakh_sys;
            ch.war_faction_id = Some(500_001); // Amarr militia
        }
    });
    let z_sys = ctx.systems.get_or_spawn(zarzakh_sys);
    let _ = z_sys.spawn_ball_with_meta(
        Ball { id: ship, type_id: 587, position: fulcrum_st.position + DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 300.0, inertia: 1.0, mass: 1.0e6, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        ctx.build_ship_combat_state(OWNER, ship, 587),
        ctx.build_ship_slim_meta(OWNER, 587),
    ).await;

    // Both beyonce.CmdDock and stationSvc.Dock reject Empire militia (500_001..=500_004)
    let empire_dock_beyonce = rpc(&ctx, &mut sess, "beyonce", "CmdDock", &[PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(empire_dock_beyonce.expect_err("Fulcrum must refuse Empire militia via beyonce").code, "FulcrumRefusesEmpireMilitia");
    let empire_dock_station = rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(FULCRUM_STATION_ID), PyRep::Integer(ship)]).await;
    assert_eq!(empire_dock_station.expect_err("Fulcrum must refuse Empire militia via stationSvc").code, "FulcrumRefusesEmpireMilitia");

    // Clear personal militia, enlist corporation in Gallente militia (500_004) -> still refused on both entrypoints
    let owner_corp_id = ctx.db.get_character(OWNER).unwrap().corporation_id;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) { ch.war_faction_id = None; }
        snap.fw_runtime.corp_war_factions.insert(owner_corp_id, 500_004);
    });
    assert_eq!(rpc(&ctx, &mut sess, "beyonce", "CmdDock", &[PyRep::Integer(FULCRUM_STATION_ID)]).await.expect_err("corp Empire militia beyonce").code, "FulcrumRefusesEmpireMilitia");
    assert_eq!(rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(FULCRUM_STATION_ID), PyRep::Integer(ship)]).await.expect_err("corp Empire militia stationSvc").code, "FulcrumRefusesEmpireMilitia");

    // Clear corp militia -> neutral character with 60s weapons timer refuses docking on both entrypoints
    ctx.db.with_mut_snapshot(|snap| {
        snap.fw_runtime.corp_war_factions.remove(&owner_corp_id);
    });
    let t_now = ctx.now_unix();
    ctx.crimewatch.write().unwrap().states.entry(OWNER).or_default().weapon_timer_until_unix = t_now + 60;
    let wpn_dock_beyonce = rpc(&ctx, &mut sess, "beyonce", "CmdDock", &[PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(wpn_dock_beyonce.expect_err("Fulcrum must refuse weapons timer via beyonce").code, "FulcrumRefusesTimerActive");
    let wpn_dock_station = rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(FULCRUM_STATION_ID), PyRep::Integer(ship)]).await;
    assert_eq!(wpn_dock_station.expect_err("Fulcrum must refuse weapons timer via stationSvc").code, "FulcrumRefusesTimerActive");
    ctx.crimewatch.write().unwrap().states.entry(OWNER).or_default().weapon_timer_until_unix = 0;

    // Retribution timer refuses docking on both entrypoints
    eve_server::combat::crimewatch_tail_test_helpers::set_disapproval_flag(&ctx, OWNER, t_now + 300);
    let retrib_dock_beyonce = rpc(&ctx, &mut sess, "beyonce", "CmdDock", &[PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(retrib_dock_beyonce.expect_err("Fulcrum must refuse retribution timer via beyonce").code, "FulcrumRefusesTimerActive");
    let retrib_dock_station = rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(FULCRUM_STATION_ID), PyRep::Integer(ship)]).await;
    assert_eq!(retrib_dock_station.expect_err("Fulcrum must refuse retribution timer via stationSvc").code, "FulcrumRefusesTimerActive");
    eve_server::combat::crimewatch_tail_test_helpers::clear_disapproval_flag(&ctx, OWNER);

    // Active 15-minute capsuleer PvP logoff timer (`pvp_timer_until_unix`) with expired weapons timer MUST allow docking
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        let st = cw.states.entry(OWNER).or_default();
        st.weapon_timer_until_unix = 0;
        st.pvp_timer_until_unix = t_now + 900;
        assert!(st.is_pvp_active(t_now) && !st.is_weapon_timer_active(t_now));
    }
    let ok_dock = rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(FULCRUM_STATION_ID), PyRep::Integer(ship)]).await;
    assert!(ok_dock.is_ok(), "pilot with only 15m pvp_timer_until_unix must dock at Fulcrum: {ok_dock:?}");
    sess.station_id = Some(FULCRUM_STATION_ID);

    // Neutral character gets all 5 standard services: repair, fitting, market, insurance, industry
    // 1. Repair (service 13)
    let rep_standing = rpc(&ctx, &mut sess, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(13), PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(rep_standing.expect("repair standing check"), PyRep::Bool(true));
    let rep_all = rpc(&ctx, &mut sess, "repairSvc", "RepairAll", &[]).await;
    assert!(rep_all.is_ok(), "neutral repair at Fulcrum: {rep_all:?}");

    // 2. Fitting (service 17)
    let fit_standing = rpc(&ctx, &mut sess, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(17), PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(fit_standing.expect("fitting standing check"), PyRep::Bool(true));

    // 3. Market (service 7)
    let mkt_standing = rpc(&ctx, &mut sess, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(7), PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(mkt_standing.expect("market standing check"), PyRep::Bool(true));
    let mkt_tx = rpc(&ctx, &mut sess, "marketProxy", "CharGetTransactions", &[]).await;
    assert!(mkt_tx.is_ok(), "neutral market transactions at Fulcrum: {mkt_tx:?}");

    // 4. Insurance (service 21)
    let ins_standing = rpc(&ctx, &mut sess, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(21), PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(ins_standing.expect("insurance standing check"), PyRep::Bool(true));
    let ins_prices = rpc(&ctx, &mut sess, "insuranceSvc", "GetInsurancePrices", &[]).await;
    assert!(ins_prices.is_ok(), "neutral insurance prices at Fulcrum: {ins_prices:?}");

    // 5. Industry (service 14)
    let ind_standing = rpc(&ctx, &mut sess, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(14), PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(ind_standing.expect("industry standing check"), PyRep::Bool(true));
    let ind_jobs = rpc(&ctx, &mut sess, "industryManager", "GetJobCounts", &[]).await;
    assert!(ind_jobs.is_ok(), "neutral industry job counts at Fulcrum: {ind_jobs:?}");

    // Jump clone needs pirate-enlisted character; corp office needs pirate-enlisted corporation
    let clone_neutral = rpc(&ctx, &mut sess, "jumpCloneSvc", "InstallCloneInStation", &[]).await;
    assert_eq!(clone_neutral.expect_err("Fulcrum clone requires pirate enlistment").code, "FulcrumCloneRequiresPirateEnlistment");
    let office_neutral = rpc(&ctx, &mut sess, "officeManager", "RentOffice", &[PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(office_neutral.expect_err("Fulcrum office requires pirate enlistment").code, "FulcrumOfficeRequiresPirateEnlistment");

    // Direct-enlisted character in Angels (500_011) inside an UN-ENLISTED corporation:
    // - jumpCloneSvc.InstallCloneInStation succeeds (character is pirate-enlisted)
    // - officeManager.RentOffice STILL fails with FulcrumOfficeRequiresPirateEnlistment!
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.war_faction_id = Some(500_011);
        }
        snap.fw_runtime.direct_enlisted_chars.insert(OWNER, 500_011);
        if let Some(corp) = snap.corporations.get_mut(&owner_corp_id) {
            corp.set_division_balance(1, eve_db::IskCents::from_f64_isk(100_000_000.0));
        }
        snap.skills.entry(OWNER).or_default().insert(24242, eve_db::TrainedSkillRecord { type_id: 24242, level: 5, skill_points: 256_000.0 });
    });
    assert!(rpc(&ctx, &mut sess, "jumpCloneSvc", "InstallCloneInStation", &[]).await.is_ok(), "pirate-enlisted clone install should succeed");
    let office_char_only = rpc(&ctx, &mut sess, "officeManager", "RentOffice", &[PyRep::Integer(FULCRUM_STATION_ID)]).await;
    assert_eq!(office_char_only.expect_err("un-enlisted corp must fail RentOffice even if caller is direct-enlisted").code, "FulcrumOfficeRequiresPirateEnlistment");

    // Enlist the corporation itself in Angel Cartel (500_011) -> officeManager.RentOffice succeeds, deducts fee, creates office item
    ctx.db.with_mut_snapshot(|snap| {
        snap.fw_runtime.corp_war_factions.insert(owner_corp_id, 500_011);
    });
    let corp_bal_before = ctx.db.with_snapshot(|s| s.corporations[&owner_corp_id].division_balance(1));
    assert!(rpc(&ctx, &mut sess, "officeManager", "RentOffice", &[PyRep::Integer(FULCRUM_STATION_ID)]).await.is_ok(), "pirate-enlisted corp office rent should succeed");
    ctx.db.with_snapshot(|s| {
        assert!(s.corporations[&owner_corp_id].division_balance(1) < corp_bal_before, "office rental fee deducted");
        assert!(s.items.values().any(|i| i.owner_id == owner_corp_id && i.location_id == FULCRUM_STATION_ID && i.type_id == 27), "office folder created");
    });

    // Authoritative unseeded Tranquility Angel Cartel (1_000_138 / 1_000_436) and Guristas (1_000_127 / 1_000_437) LP store offers
    let angel_rep = rpc(&ctx, &mut sess, "LPStoreMgr", "GetAvailableOffersFromCorp", &[PyRep::Integer(1_000_138)]).await.expect("Angel LP store");
    let PyRep::List(ref a_offers) = angel_rep else { panic!("expected list of Angel offers"); };
    assert!(a_offers.len() >= 250, "Angel Cartel LP store must return real Tranquility catalog");
    let a_off = a_offers.iter().find(|o| o.dict_get("offerID").and_then(|v| v.as_i64()) == Some(3838)).expect("Angel offer 3838");
    assert_eq!(a_off.dict_get("corpID").and_then(|v| v.as_i64()), Some(1_000_138));
    assert_eq!(a_off.dict_get("typeID").and_then(|v| v.as_i64()), Some(20_498));
    assert_eq!(a_off.dict_get("lpCost").and_then(|v| v.as_i64()), Some(23_625));
    assert_eq!(a_off.dict_get("iskCost").and_then(|v| v.as_f64()), Some(23_625_000.0));
    let PyRep::List(ref angel_militia) = rpc(&ctx, &mut sess, "LPStoreMgr", "GetAvailableOffersFromCorp", &[PyRep::Integer(1_000_436)]).await.expect("Malakim Zealots LP store") else { panic!("list"); };
    assert!(angel_militia.len() >= 300 && angel_militia.iter().any(|o| o.dict_get("offerID").and_then(|v| v.as_i64()) == Some(3838)));

    let guristas_rep = rpc(&ctx, &mut sess, "LPStoreMgr", "GetAvailableOffersFromCorp", &[PyRep::Integer(1_000_127)]).await.expect("Guristas LP store");
    let PyRep::List(ref g_offers) = guristas_rep else { panic!("expected list of Guristas offers"); };
    assert!(g_offers.len() >= 300, "Guristas LP store must return real Tranquility catalog");
    let g_off = g_offers.iter().find(|o| o.dict_get("offerID").and_then(|v| v.as_i64()) == Some(3938)).expect("Guristas offer 3938");
    assert_eq!(g_off.dict_get("corpID").and_then(|v| v.as_i64()), Some(1_000_127));
    assert_eq!(g_off.dict_get("typeID").and_then(|v| v.as_i64()), Some(20_121));
    assert_eq!(g_off.dict_get("lpCost").and_then(|v| v.as_i64()), Some(23_625));
    assert_eq!(g_off.dict_get("iskCost").and_then(|v| v.as_f64()), Some(23_625_000.0));
    let PyRep::List(ref guri_militia) = rpc(&ctx, &mut sess, "LPStoreMgr", "GetAvailableOffersFromCorp", &[PyRep::Integer(1_000_437)]).await.expect("Commando Guri LP store") else { panic!("list"); };
    assert!(guri_militia.len() >= 350 && guri_militia.iter().any(|o| o.dict_get("offerID").and_then(|v| v.as_i64()) == Some(3938)));

    // 3. Genuine rigged Upwell Athanor refinery (`35835`, `>= 1_000_000_000_000`) via `reprocessingSvc.GetQuotes`
    // In null-sec (`null_sys`), Athanor (`hull_mult = 1.02`) + T2 M-Set Asteroid Ore Grading Processor II (`46634`,
    // `attr 717 = 0.53`, `attr 2357 = 1.12`) yields `0.53 * 1.12 * 1.02 = 0.605472` (`24_218` Tritanium from `10_000` Veldspar).
    let refinery_id = 1_000_000_889_001i64;
    let ore_id = ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(refinery_id, UpwellStructureRecord {
            structure_id: refinery_id, type_id: 35835, owner_corp_id: owner_corp_id,
            solar_system_id: null_sys, name: "Rigged Null Athanor".into(), position: [0.0, 0.0, 0.0],
            state: life::STATE_SHIELD_VULNERABLE.into(), quantum_core_installed: true, fuel_blocks: 200,
            shield_hp: 1000.0, armor_hp: 1000.0, hull_hp: 1000.0,
            reinforced_until_unix: 0, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        snap.items.insert(refinery_id + 1, InventoryItemRecord {
            item_id: refinery_id + 1, type_id: 35899, owner_id: owner_corp_id, location_id: refinery_id,
            flag: InventoryFlag::ServiceSlot0, quantity: 1, singleton: true, ..Default::default()
        });
        snap.items.insert(refinery_id + 2, InventoryItemRecord {
            item_id: refinery_id + 2, type_id: 46634, owner_id: owner_corp_id, location_id: refinery_id,
            flag: InventoryFlag::RigSlot0, quantity: 1, singleton: true, ..Default::default()
        });
        snap.module_online_states.insert(refinery_id + 1, true);
        snap.module_online_states.insert(refinery_id + 2, true);
        if let Some(ch) = snap.characters.get_mut(&OWNER) {
            ch.solar_system_id = null_sys;
            ch.station_id = None;
            ch.structure_id = Some(refinery_id);
        }
        if let Some(skills) = snap.skills.get_mut(&OWNER) {
            skills.remove(&3385);
            skills.remove(&3389);
            skills.remove(&12195);
        }
        snap.next_entity_id += 1;
        let oid = snap.next_entity_id;
        snap.items.insert(oid, InventoryItemRecord {
            item_id: oid, type_id: 1230, owner_id: OWNER, location_id: refinery_id,
            flag: InventoryFlag::Hangar, quantity: 10_000, singleton: false, ..Default::default()
        });
        oid
    });
    sess.solar_system_id = Some(null_sys);
    sess.station_id = None;
    sess.structure_id = Some(refinery_id);
    let PyRep::Tuple(q_parts) = rpc(&ctx, &mut sess, "reprocessingSvc", "GetQuotes", &[PyRep::List(vec![PyRep::Integer(ore_id)])]).await.expect("rigged GetQuotes") else {
        panic!("expected 3-tuple of quotes from reprocessingSvc.GetQuotes");
    };
    assert_eq!(q_parts.len(), 3);
    let PyRep::Dict(ref eff_entries) = q_parts[1] else { panic!("efficiency dict"); };
    let rigged_base = eff_entries.iter().find(|(k, _)| k.as_i64() == Some(1230)).and_then(|(_, v)| v.as_f64()).expect("stationBaseYield for 1230");
    let expected_rigged = 0.53 * 1.12 * 1.02;
    assert!((rigged_base - expected_rigged).abs() < 1e-6 && rigged_base > 0.51, "rigged base yield {rigged_base} must match {expected_rigged}");
    let PyRep::Dict(ref quote_entries) = q_parts[2] else { panic!("rawQuotes dict"); };
    assert_eq!(quote_entries.len(), 1);
    let recs = quote_entries[0].1.dict_get("recoverables").and_then(|v| v.crowset_rows()).expect("recoverables crowset");
    let trit_out = recs.iter().find(|r| r.dict_get("typeID").and_then(|v| v.as_i64()) == Some(34)).expect("Tritanium output");
    assert_eq!(trit_out.dict_get("client").and_then(|v| v.as_i64()), Some(24_218));
}

}
