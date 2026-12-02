use super::*;
use std::sync::Arc;

#[test]
fn jump_session_lease_returns_typed_session_kicked_client_error() {
    let ctx = Arc::new(ServerContext::new());
    let mut sess = SessionState::new(11_111);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);

    ctx.db
        .acquire_online_lock(1, 11_111, Some(90_000_001), true, ctx.now_unix())
        .expect("lock by S1");
    ctx.db
        .acquire_online_lock(1, 22_222, Some(90_000_001), true, ctx.now_unix())
        .expect("S2 displaces S1");

    let err = check_jump_session_lease(&ctx, &sess, 90_000_001, true)
        .expect_err("displaced session must fail jump lease check");
    assert_eq!(err.code, "SessionKicked");
    assert!(
        matches!(
            err.client_error.as_deref(),
            Some(eve_proto::ClientError::SessionMismatch(_))
        ),
        "expected typed ClientError::SessionMismatch, got {:?}",
        err.client_error
    );

    let unrevoked = SessionState::new(33_333);
    let mut unrevoked_with_user = unrevoked;
    unrevoked_with_user.user_id = Some(1);
    unrevoked_with_user.character_id = Some(90_000_001);
    let err_multi = check_jump_session_lease(&ctx, &unrevoked_with_user, 90_000_001, true)
        .expect_err("non-owner session must fail jump lease check");
    assert_eq!(err_multi.code, "MultiLoginBlocked");
    assert!(
        matches!(
            err_multi.client_error.as_deref(),
            Some(eve_proto::ClientError::SessionMismatch(_))
        ),
        "expected typed ClientError::SessionMismatch on MultiLoginBlocked, got {:?}",
        err_multi.client_error
    );
}

#[tokio::test]
async fn zarzakh_gate_jump_displaced_or_failed_preserves_isk_and_ball() {
    let ctx = Arc::new(ServerContext::new());
    let char_id = 90_000_001_i64;
    let (old_sys, ship_id, zarzakh_gate_id, dest_gate_id) = ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&char_id];
        let (gate_id, dest_gate_id) = ctx
            .sde
            .jumps
            .iter()
            .find(|(_, j)| j.to_solar_system_id == SOLAR_SYSTEM_ZARZAKH)
            .map(|(&gid, j)| (gid, j.destination_stargate_id))
            .expect("SDE must include a stargate leading to Zarzakh");
        (ch.solar_system_id, ch.active_ship_id, gate_id, dest_gate_id)
    });
    let gate_from_sys = ctx.sde.jumps[&zarzakh_gate_id].from_solar_system_id;
    let gate_pos = ctx.sde.jumps[&zarzakh_gate_id].position;
    let start_isk = eve_db::IskCents::from_isk(500_000_000);
    let trig_gate = if old_sys == gate_from_sys {
        (zarzakh_gate_id, dest_gate_id)
    } else {
        ctx.db.with_mut_snapshot(|s| {
            let ch = s.characters.get_mut(&char_id).unwrap();
            ch.solar_system_id = gate_from_sys;
            ch.station_id = None;
            ch.structure_id = None;
            if let Some(sh) = s.items.get_mut(&ship_id) {
                sh.location_id = i64::from(gate_from_sys);
                sh.flag = eve_db::InventoryFlag::None;
            }
        });
        (zarzakh_gate_id, dest_gate_id)
    };
    let _ = trig_gate;

    ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&char_id).unwrap();
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = gate_from_sys;
        ch.balance = start_isk;
        if let Some(sh) = s.items.get_mut(&ship_id) {
            sh.location_id = i64::from(gate_from_sys);
            sh.flag = eve_db::InventoryFlag::None;
        }
    });
    let sys_handle = ctx.systems.get_or_spawn(gate_from_sys);
    sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: gate_pos + DVec3::new(500.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.5,
            mass: 1_200_000.0,
            radius: 40.0,
            speed_fraction: 1.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .expect("spawn ball near Zarzakh gate");

    let mut sess = SessionState::new(33_001);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(gate_from_sys);
    sess.ship_id = Some(ship_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("S1 online lock");

    let ctx_displace = Arc::clone(&ctx);
    let hook: PreTakeBallHook = Box::new(move || {
        let ctx_d = Arc::clone(&ctx_displace);
        Box::pin(async move {
            let _ = ctx_d.db.acquire_online_lock(
                1,
                33_002,
                None,
                true,
                ctx_d.now_unix(),
            );
        })
    });
    set_pre_take_ball_hook_for_test(&ctx, char_id, Some(hook));

    let mut kw = HashMap::new();
    kw.insert("confirmToll".to_string(), PyRep::Bool(true));
    let err = handle(
        &ctx,
        &mut sess,
        None,
        "beyonce",
        "CmdStargateJump",
        &[PyRep::Integer(zarzakh_gate_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect_err("displaced Zarzakh jump must fail");
    assert_eq!(err.code, "SessionKicked");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.characters[&char_id].balance),
        start_isk,
        "displaced Zarzakh jump must not debit gate toll"
    );
    assert!(
        sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_some(),
        "ship ball must remain in origin system after displaced jump"
    );

    // Also verify refund_zarzakh_gate_toll restores debited toll cleanly on rollback.
    let half_isk = eve_db::IskCents::from_isk(499_990_000);
    let toll_cents = eve_db::IskCents::from_isk(10_000);
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&char_id).unwrap().balance = half_isk;
    });
    refund_zarzakh_gate_toll(&ctx, char_id, Some(toll_cents))
        .expect("refund_zarzakh_gate_toll must succeed on valid character");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.characters[&char_id].balance),
        start_isk,
        "refund_zarzakh_gate_toll must restore exact debited ISK"
    );
    assert!(
        ctx.db.with_snapshot(|s| {
            s.wallet_journal
                .iter()
                .any(|j| j.character_id == char_id && j.entry_type == "zarzakh_gate_toll_refund" && j.amount == toll_cents)
        }),
    "refund must record a zarzakh_gate_toll_refund journal entry"
    );
}

#[tokio::test]
async fn displaced_jump_before_gate_activate_emits_no_gate_fx_or_stop_warp() {
    let ctx = Arc::new(ServerContext::new());
    let char_id = 90_000_001_i64;
    let old_sys = 30_000_142_u32;
    let gate = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == old_sys)
        .cloned()
        .expect("SDE stargate in 30000142");
    let ship_id = ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = old_sys;
        ch.station_id = None;
        ch.structure_id = None;
        let ship_id = ch.active_ship_id;
        if let Some(sh) = s.items.get_mut(&ship_id) {
            sh.location_id = i64::from(old_sys);
            sh.flag = eve_db::InventoryFlag::None;
        }
        ship_id
    });
    let sys_handle = ctx.systems.get_or_spawn(old_sys);
    sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: gate.position + DVec3::new(500.0, 0.0, 0.0),
            velocity: DVec3::new(100.0, 0.0, 0.0),
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 1.0,
            mode: eve_destiny::MovementMode::Warp {
                origin: gate.position + DVec3::new(200_000.0, 0.0, 0.0),
                destination: gate.position,
                warp_speed_au_s: 3.0,
                total_distance: 200_000.0,
                phase: eve_destiny::WarpPhase::Decelerating,
                elapsed_warp_time: 10.0,
            },
        })
        .await
        .expect("spawn warping ball");

    ctx.advance_secs(12);
    let mut sess = SessionState::new(34_001);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(old_sys);
    sess.ship_id = Some(ship_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("S1 online lock");
    ctx.db
        .acquire_online_lock(1, 34_002, Some(char_id), true, ctx.now_unix())
        .expect("S2 displaces S1");

    let kw = HashMap::new();
    let err = handle(
        &ctx,
        &mut sess,
        None,
        "beyonce",
        "CmdStargateJump",
        &[PyRep::Integer(gate.stargate_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect_err("displaced jump before GateActivate must fail");
    assert_eq!(err.code, "SessionKicked");

    let (_tick, evs, _updates, _seq) = sys_handle
        .drain_observer_updates_with_seq(ship_id)
        .await
        .expect("drain observer updates");
    assert!(
        !evs.iter().any(|ev| matches!(
            ev,
            eve_destiny::DestinyEvent::OnClientControllerEvent { event_name, .. }
                if event_name == "GateActivate"
        ) || matches!(
            ev,
            eve_destiny::DestinyEvent::OnSpecialFXTimed { guid, .. }
                if guid == "effects.JumpOut"
        )),
        "displaced jump must emit neither GateActivate nor effects.JumpOut: {evs:?}"
    );
    let (_, ball) = sys_handle
        .get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .expect("ball remains in old system");
    assert!(
        matches!(ball.mode, eve_destiny::MovementMode::Warp { .. }),
        "displaced jump must not force-stop warp before GateActivate: {:?}",
        ball.mode
    );
}

#[test]
fn commit_stargate_db_transition_rejects_displaced_session_atomically() {
    let ctx = ServerContext::new();
    let char_id = 90_000_001_i64;
    let old_sys = 30_000_142_u32;
    let dest_sys = 30_000_144_u32;
    let (ship_id, before_ver, before_epoch) = ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = old_sys;
        ch.station_id = None;
        ch.structure_id = None;
        let ship_id = ch.active_ship_id;
        if let Some(sh) = s.items.get_mut(&ship_id) {
            sh.location_id = i64::from(old_sys);
            sh.flag = eve_db::InventoryFlag::None;
        }
        (ship_id, ch.version, ch.system_epoch)
    });

    let mut sess = SessionState::new(35_001);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(old_sys);
    sess.ship_id = Some(ship_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("S1 online lock");
    // S2 takes online lock before atomic commit runs.
    ctx.db
        .acquire_online_lock(1, 35_002, Some(char_id), true, ctx.now_unix())
        .expect("S2 displaces S1");

    let err = commit_stargate_db_transition(
        &ctx,
        &sess,
        char_id,
        ship_id,
        dest_sys,
        Some((None, None, old_sys)),
        true,
        DVec3::ZERO,
        None,
        None,
    )
    .expect_err("atomic commit must reject displaced session");
    assert_eq!(err.code, "SessionKicked");

    ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&char_id];
        assert_eq!(ch.solar_system_id, old_sys);
        assert_eq!(ch.version, before_ver);
        assert_eq!(ch.system_epoch, before_epoch);
        assert_eq!(s.items[&ship_id].location_id, i64::from(old_sys));
    });
}

#[tokio::test]
async fn zarzakh_gate_jump_displaced_with_concurrent_toll_refunds_only_own_debit() {
    let ctx = Arc::new(ServerContext::new());
    let char_id = 90_000_001_i64;
    let (zarzakh_gate_id, dest_gate_id) = ctx
        .sde
        .jumps
        .iter()
        .find(|(_, j)| j.to_solar_system_id == SOLAR_SYSTEM_ZARZAKH)
        .map(|(&gid, j)| (gid, j.destination_stargate_id))
        .expect("SDE must include a stargate leading to Zarzakh");
    let gate_from_sys = ctx.sde.jumps[&zarzakh_gate_id].from_solar_system_id;
    let gate_pos = ctx.sde.jumps[&zarzakh_gate_id].position;
    let start_isk = eve_db::IskCents::from_isk(500_000_000);

    let ship_id = ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = gate_from_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.balance = start_isk;
        let sh_id = ch.active_ship_id;
        if let Some(sh) = s.items.get_mut(&sh_id) {
            sh.location_id = i64::from(gate_from_sys);
            sh.flag = eve_db::InventoryFlag::None;
        }
        sh_id
    });
    let ball = eve_destiny::Ball {
        id: ship_id,
        type_id: 587,
        position: gate_pos + DVec3::new(500.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.5,
        mass: 1_200_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    let sys_handle = ctx.systems.get_or_spawn(gate_from_sys);
    sys_handle
        .spawn_ball(ball.clone())
        .await
        .expect("spawn ball near Zarzakh gate");

    let mut sess = SessionState::new(34_001);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(gate_from_sys);
    sess.ship_id = Some(ship_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("S1 online lock");

    let mut kw = HashMap::new();
    kw.insert("confirmToll".to_string(), PyRep::Bool(true));

    let ctx_hook = Arc::clone(&ctx);
    let kw_hook = kw.clone();
    let ball_hook = ball.clone();
    set_post_take_ball_hook_for_test(
        &ctx,
        char_id,
        Some(Box::new(move || {
            Box::pin(async move {
                // Under single-transaction R10, while S1 is paused after `take_ball` and before
                // commit, S2 displaces S1 and debits a concurrent Zarzakh toll for `char_id`.
                let _ = ctx_hook.db.acquire_online_lock(
                    1,
                    34_002,
                    Some(char_id),
                    true,
                    ctx_hook.now_unix(),
                );
                let s2_toll =
                    crate::services::space_navigation_advanced::process_zarzakh_gate_toll_with_amount(
                        &ctx_hook,
                        char_id,
                        ship_id,
                        zarzakh_gate_id,
                        dest_gate_id,
                        &ball_hook,
                        &[],
                        &kw_hook,
                    )
                    .expect("S2 Zarzakh toll succeeds")
                    .expect("S2 toll debited");
                assert_eq!(s2_toll, eve_db::IskCents::from_isk(10_000));
            })
        })),
    );

    let err = handle(
        &ctx,
        &mut sess,
        None,
        "beyonce",
        "CmdStargateJump",
        &[PyRep::Integer(zarzakh_gate_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect_err("displaced S1 jump must unwind cleanly");
    assert_eq!(err.code, "SessionKicked");

    // Because S1 debits toll inside the atomic transition tx (`R10`), displaced S1 never debits ISK;
    // only S2's concurrent 10k toll remains deducted.
    let expected_after_s2_debit = eve_db::IskCents::from_isk(499_990_000);
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.characters[&char_id].balance,
            expected_after_s2_debit,
            "displaced S1 must not debit its own toll, preserving S2's concurrent 10k ISK debit"
        );
    });
    assert!(
        sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_some(),
        "ship ball must be restored cleanly in origin system"
    );

    // Also verify post-commit rollback (`rollback_stargate_db_transition`) after a concurrent
    // toll debit refunds ONLY S1's own committed toll and leaves S2's toll intact.
    let s1_bal_after_commit = ctx.db.with_snapshot(|s| s.characters[&char_id].balance);
    let mut sess_s2 = SessionState::new(34_002);
    sess_s2.user_id = Some(1);
    sess_s2.character_id = Some(char_id);
    sess_s2.solar_system_id = Some(gate_from_sys);
    sess_s2.ship_id = Some(ship_id);
    let now_u = ctx.now_unix();
    let (_ch, db_rb) = commit_stargate_db_transition(
        &ctx,
        &sess_s2,
        char_id,
        ship_id,
        SOLAR_SYSTEM_ZARZAKH,
        Some((None, None, gate_from_sys)),
        true,
        gate_pos,
        None,
        Some(StargateZarzakhDbPlan {
            toll_cents: Some(eve_db::IskCents::from_isk(10_000)),
            ship_mass_kg: ball.mass,
            dest_gate_id,
            lock_expires_unix: now_u + ZARZAKH_GATE_LOCK_SECS,
        }),
    )
    .expect("single-tx Zarzakh transition commits");
    // Simulate another concurrent 10k toll after commit; rolling back `db_rb` must restore
    // only S1's own 10k toll (`499_990_000 - 10_000 = 499_980_000` after rollback + concurrent).
    let concurrent_toll =
        crate::services::space_navigation_advanced::process_zarzakh_gate_toll_with_amount(
            &ctx,
            char_id,
            ship_id,
            zarzakh_gate_id,
            dest_gate_id,
            &ball,
            &[],
            &kw,
        )
        .expect("concurrent toll succeeds")
        .expect("concurrent toll debited");
    assert_eq!(concurrent_toll, eve_db::IskCents::from_isk(10_000));
    assert!(rollback_stargate_db_transition(
        &ctx,
        char_id,
        &db_rb,
        db_rb.debited_zarzakh_toll,
    ));
    let expected_after_concurrent_and_rollback =
        eve_db::IskCents(s1_bal_after_commit.0 - concurrent_toll.0);
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.characters[&char_id].balance,
            expected_after_concurrent_and_rollback,
            "post-commit rollback must refund only this jump's 10k toll"
        );
        assert!(
            !s.zarzakh_gate_locks.contains_key(&char_id),
            "post-commit rollback must revert zarzakh_gate_locks atomically"
        );
        let refunds: Vec<_> = s
            .wallet_journal
            .iter()
            .filter(|j| j.character_id == char_id && j.entry_type == "zarzakh_gate_toll_refund")
            .collect();
        assert_eq!(refunds.len(), 1);
        assert_eq!(refunds[0].amount, eve_db::IskCents::from_isk(10_000));
    });
}

#[derive(Clone, Copy)]
struct DestAttackerSpec {
    target_ship_id: i64,
    atk_char_id: i64,
    atk_ship_id: i64,
    atk_scram_id: i64,
    scram_type_id: u32,
    atk_master_gun_id: i64,
    atk_slave_gun_id: i64,
    gun_type_id: u32,
    atk_ammo_tid: u32,
}

struct RollbackChargeFixture {
    gate: eve_sde::StargateJump,
    char_id: i64,
    ship_id: i64,
    ab_mod_id: i64,
    master_gun_id: i64,
    slave_gun_id: i64,
    origin_ammo_tid: u32,
    atk: DestAttackerSpec,
    sess: SessionState,
    old_handle: crate::system_actor::SystemHandle,
    dest_handle: crate::system_actor::SystemHandle,
}

async fn setup_rollback_charge_and_attacker_fixture(
    ctx: &Arc<ServerContext>,
    seed: i64,
) -> RollbackChargeFixture {
    let gate = ctx
        .sde
        .jumps
        .values()
        .filter(|j| {
            j.from_solar_system_id != j.to_solar_system_id
                && j.from_solar_system_id != SOLAR_SYSTEM_ZARZAKH
                && j.to_solar_system_id != SOLAR_SYSTEM_ZARZAKH
                && ctx
                    .sde
                    .solar_systems
                    .get(&j.from_solar_system_id)
                    .is_some_and(|s| s.security_status >= 0.45 && s.region_id != 10_000_070)
                && ctx
                    .sde
                    .solar_systems
                    .get(&j.to_solar_system_id)
                    .is_some_and(|s| s.security_status >= 0.45 && s.region_id != 10_000_070)
                && ctx.sde.jumps.contains_key(&j.destination_stargate_id)
        })
        .min_by_key(|j| j.stargate_id)
        .cloned()
        .expect("SDE must contain a non-Zarzakh non-Pochven highsec roundtrip stargate");

    let char_id = 91_467_000 + seed * 10 + 1;
    let ship_id = 899_467_000 + seed * 100 + 1;
    let ab_mod_id = ship_id + 10;
    let master_gun_id = ship_id + 11;
    let slave_gun_id = ship_id + 12;

    let atk_char_id = 91_467_000 + seed * 10 + 2;
    let atk_ship_id = 899_467_000 + seed * 100 + 50;
    let atk_scram_id = atk_ship_id + 10;
    let atk_master_gun_id = atk_ship_id + 11;
    let atk_slave_gun_id = atk_ship_id + 12;

    let ship_type_id = 587_u32;
    let ab_type_id = ctx
        .sde
        .types
        .values()
        .filter(|t| t.group_id == 46 && t.published)
        .min_by_key(|t| t.type_id)
        .map(|t| t.type_id)
        .unwrap_or(12058);
    let gun_type_id = ctx
        .sde
        .types
        .values()
        .filter(|t| t.group_id == 55 && t.published)
        .min_by_key(|t| t.type_id)
        .map(|t| t.type_id)
        .unwrap_or(484);
    let scram_type_id = ctx
        .sde
        .types
        .values()
        .filter(|t| t.group_id == 52 && t.published)
        .min_by_key(|t| t.type_id)
        .map(|t| t.type_id)
        .unwrap_or(3242);
    let origin_ammo_tid = ctx
        .sde
        .types
        .values()
        .filter(|t| t.category_id == 8 && t.published)
        .min_by_key(|t| t.type_id)
        .map(|t| t.type_id)
        .unwrap_or(200);
    let atk_ammo_tid = origin_ammo_tid;

    let uid = ctx
        .db
        .provision_player_account(&format!("rb1467_{char_id}"), "pw");
    let atk_uid = ctx
        .db
        .provision_player_account(&format!("rb1467_atk_{atk_char_id}"), "pw");

    let origin_pos = gate.position + DVec3::new(500.0, 0.0, 0.0);
    ctx.db.with_mut_snapshot(|snap| {
        let template = snap
            .characters
            .values()
            .next()
            .cloned()
            .expect("demo seed character");
        let mut ch = template.clone();
        ch.character_id = char_id;
        ch.user_id = uid;
        ch.solar_system_id = gate.from_solar_system_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);

        let mut atk_ch = template;
        atk_ch.character_id = atk_char_id;
        atk_ch.user_id = atk_uid;
        atk_ch.solar_system_id = gate.to_solar_system_id;
        atk_ch.station_id = None;
        atk_ch.structure_id = None;
        atk_ch.active_ship_id = atk_ship_id;
        snap.characters.insert(atk_char_id, atk_ch);

        for (iid, tid, owner, loc, flag) in [
            (ship_id, ship_type_id, char_id, i64::from(gate.from_solar_system_id), eve_db::InventoryFlag::None),
            (ab_mod_id, ab_type_id, char_id, ship_id, eve_db::InventoryFlag::MedSlot0),
            (master_gun_id, gun_type_id, char_id, ship_id, eve_db::InventoryFlag::HiSlot0),
            (slave_gun_id, gun_type_id, char_id, ship_id, eve_db::InventoryFlag::HiSlot1),
            (atk_ship_id, ship_type_id, atk_char_id, i64::from(gate.to_solar_system_id), eve_db::InventoryFlag::None),
            (atk_scram_id, scram_type_id, atk_char_id, atk_ship_id, eve_db::InventoryFlag::MedSlot0),
            (atk_master_gun_id, gun_type_id, atk_char_id, atk_ship_id, eve_db::InventoryFlag::HiSlot0),
            (atk_slave_gun_id, gun_type_id, atk_char_id, atk_ship_id, eve_db::InventoryFlag::HiSlot1),
        ] {
            snap.items.insert(
                iid,
                eve_db::InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: owner,
                    location_id: loc,
                    flag,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            if loc == ship_id || loc == atk_ship_id {
                snap.module_online_states.insert(iid, true);
            }
        }
        snap.item_positions.insert(ship_id, origin_pos.to_array());

        // Origin fit: uncharged active AB + charged master turret + charge-only slave turret.
        snap.module_active_states.insert(ab_mod_id);
        snap.module_active_states.insert(master_gun_id);
        snap.module_active_charges.insert(master_gun_id, origin_ammo_tid);
        snap.module_active_charges.insert(slave_gun_id, origin_ammo_tid);

        // Attacker fit: active scram + active master turret + charge-only slave turret.
        snap.module_active_states.insert(atk_scram_id);
        snap.module_active_states.insert(atk_master_gun_id);
        snap.module_active_charges.insert(atk_master_gun_id, atk_ammo_tid);
        snap.module_active_charges.insert(atk_slave_gun_id, atk_ammo_tid);
    });

    let old_handle = ctx.systems.get_or_spawn(gate.from_solar_system_id);
    let origin_cs = ctx.build_ship_combat_state(char_id, ship_id, ship_type_id);
    old_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_id,
                type_id: ship_type_id,
                position: origin_pos,
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.0,
                mass: 1_100_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            origin_cs,
        )
        .await
        .expect("spawn origin ball");
    old_handle
        .add_module_cycle(crate::system_actor::ActiveModuleCycle {
            ship_id,
            module_id: ab_mod_id,
            module_type_id: ab_type_id,
            owner_char_id: Some(char_id),
            effect_name: "moduleBonusAfterburner".into(),
            repeat: 100,
            duration_s: 10.0,
            cap_need_per_cycle: 10.0,
            speed_boost_factor: 1.5,
            ..Default::default()
        })
        .await
        .expect("add origin ab cycle");
    old_handle
        .add_module_cycle(crate::system_actor::ActiveModuleCycle {
            ship_id,
            module_id: master_gun_id,
            module_type_id: gun_type_id,
            owner_char_id: Some(char_id),
            effect_name: "targetAttack".into(),
            repeat: 100,
            duration_s: 10.0,
            cap_need_per_cycle: 1.0,
            linked_turrets: vec![slave_gun_id],
            ammo_type_id: Some(origin_ammo_tid),
            ..Default::default()
        })
        .await
        .expect("add origin master gun cycle");

    let dest_handle = ctx.systems.get_or_spawn(gate.to_solar_system_id);
    let atk_cs = ctx.build_ship_combat_state(atk_char_id, atk_ship_id, ship_type_id);
    dest_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: atk_ship_id,
                type_id: ship_type_id,
                position: DVec3::new(1_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.0,
                mass: 1_100_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            atk_cs,
        )
        .await
        .expect("spawn attacker ball");

    let mut sess = SessionState::new(77_000 + seed as u64);
    sess.user_id = Some(uid);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(gate.from_solar_system_id);
    sess.ship_id = Some(ship_id);
    ctx.db
        .acquire_online_lock(uid, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("online lock");

    RollbackChargeFixture {
        gate,
        char_id,
        ship_id,
        ab_mod_id,
        master_gun_id,
        slave_gun_id,
        origin_ammo_tid,
        atk: DestAttackerSpec {
            target_ship_id: ship_id,
            atk_char_id,
            atk_ship_id,
            atk_scram_id,
            scram_type_id,
            atk_master_gun_id,
            atk_slave_gun_id,
            gun_type_id,
            atk_ammo_tid,
        },
        sess,
        old_handle,
        dest_handle,
    }
}

async fn attach_dest_attacker_cycles_on(
    dest_handle: &crate::system_actor::SystemHandle,
    atk: DestAttackerSpec,
) {
    dest_handle
        .add_module_cycle(crate::system_actor::ActiveModuleCycle {
            ship_id: atk.atk_ship_id,
            module_id: atk.atk_scram_id,
            module_type_id: atk.scram_type_id,
            owner_char_id: Some(atk.atk_char_id),
            effect_name: "warpScramble".into(),
            target_id: Some(atk.target_ship_id),
            repeat: 100,
            duration_s: 10.0,
            ..Default::default()
        })
        .await
        .expect("add dest attacker scram cycle");
    dest_handle
        .add_module_cycle(crate::system_actor::ActiveModuleCycle {
            ship_id: atk.atk_ship_id,
            module_id: atk.atk_master_gun_id,
            module_type_id: atk.gun_type_id,
            owner_char_id: Some(atk.atk_char_id),
            effect_name: "targetAttack".into(),
            target_id: Some(atk.target_ship_id),
            repeat: 100,
            duration_s: 10.0,
            linked_turrets: vec![atk.atk_slave_gun_id],
            ammo_type_id: Some(atk.atk_ammo_tid),
            ..Default::default()
        })
        .await
        .expect("add dest attacker linked gun cycle");
}

#[tokio::test]
async fn post_spawn_rollback_preserves_origin_db_active_states_charges_and_cleans_attacker_cycles() {
    let ctx = Arc::new(ServerContext::new());
    let mut fx = setup_rollback_charge_and_attacker_fixture(&ctx, 1).await;

    let dest_handle_hook = fx.dest_handle.clone();
    let ship_id = fx.ship_id;
    let atk = fx.atk;
    let (materialized_tx, mut materialized_rx) = tokio::sync::oneshot::channel::<bool>();

    crate::system_actor::set_spawn_ball_with_meta_pre_reply_hook_for_test(
        fx.gate.to_solar_system_id,
        fx.ship_id,
        Some(Box::new(move || {
            Box::pin(async move {
                let present = dest_handle_hook
                    .get_ball_snapshot(ship_id)
                    .await
                    .unwrap()
                    .is_some();
                if present {
                    attach_dest_attacker_cycles_on(&dest_handle_hook, atk).await;
                }
                let _ = materialized_tx.send(present);
                std::future::pending::<()>().await;
            })
        })),
    );

    let args = [PyRep::Integer(fx.gate.stargate_id)];
    let kw = HashMap::new();
    {
        let mut jump_fut = Box::pin(handle(
            &ctx,
            &mut fx.sess,
            None,
            "beyonce",
            "CmdStargateJump",
            &args,
            &kw,
        ));
        tokio::select! {
            biased;
            res = &mut materialized_rx => {
                assert!(
                    res.expect("pre_reply_hook signal"),
                    "destination ball must be materialized before cancellation"
                );
            }
            res = &mut jump_fut => {
                panic!("expected future cancellation during pre_reply_hook suspension, got {res:?}");
            }
        }
        drop(jump_fut);
    }

    let mut rolled_back = false;
    for _ in 0..100 {
        let dest_gone = fx
            .dest_handle
            .get_ball_snapshot(fx.ship_id)
            .await
            .unwrap()
            .is_none();
        let orig_back = fx
            .old_handle
            .get_ball_snapshot(fx.ship_id)
            .await
            .unwrap()
            .is_some();
        if dest_gone && orig_back {
            rolled_back = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        rolled_back,
        "post-spawn cancellation must remove destination ball and restore origin ball"
    );
    let _ = fx.dest_handle.flush_condition_checkpoint().await;

    // Origin DB `module_active_states` and `module_active_charges` (including charge-only slave turret)
    // must survive `RemoveBallIfToken`, while destination attacker DB states must be cleared.
    ctx.db.with_snapshot(|snap| {
        assert!(
            snap.module_active_states.contains(&fx.ab_mod_id),
            "restored origin AB must remain in DB module_active_states"
        );
        assert!(
            snap.module_active_states.contains(&fx.master_gun_id),
            "restored origin master weapon must remain in DB module_active_states"
        );
        assert!(
            !snap.module_active_states.contains(&fx.slave_gun_id),
            "charge-only linked slave turret must not be fabricated in module_active_states"
        );
        assert!(
            !snap.module_active_charges.contains_key(&fx.ab_mod_id),
            "uncharged origin AB must not gain a module_active_charges entry"
        );
        assert_eq!(
            snap.module_active_charges.get(&fx.master_gun_id).copied(),
            Some(fx.origin_ammo_tid),
            "origin master weapon charge must survive RemoveBallIfToken"
        );
        assert_eq!(
            snap.module_active_charges.get(&fx.slave_gun_id).copied(),
            Some(fx.origin_ammo_tid),
            "origin linked slave turret charge must survive RemoveBallIfToken"
        );

        assert!(!snap.module_active_states.contains(&fx.atk.atk_scram_id));
        assert!(!snap.module_active_states.contains(&fx.atk.atk_master_gun_id));
        assert!(!snap.module_active_charges.contains_key(&fx.atk.atk_master_gun_id));
        assert!(!snap.module_active_charges.contains_key(&fx.atk.atk_slave_gun_id));
    });

    // Origin actor cycles must survive in sync and keep advancing; destination attacker cycles must stop.
    assert!(fx.old_handle.view().active_module_ships.contains(&fx.ship_id));
    assert!(fx.old_handle.has_module_cycle(fx.ship_id, fx.ab_mod_id).await);
    assert!(fx.old_handle.has_module_cycle(fx.ship_id, fx.master_gun_id).await);
    assert!(!fx.dest_handle.has_module_cycle(fx.atk.atk_ship_id, fx.atk.atk_scram_id).await);
    assert!(!fx.dest_handle.has_module_cycle(fx.atk.atk_ship_id, fx.atk.atk_master_gun_id).await);

    let atk_notes = ctx.drain_notifications_for_char(fx.atk.atk_char_id);
    assert!(
        atk_notes.iter().any(|n| n.event == "OnGodmaShipEffect"),
        "destination attacker targeting rolled-back ship must receive OnGodmaShipEffect deactivation"
    );
    let orig_notes = ctx.drain_notifications_for_char(fx.char_id);
    assert!(
        !orig_notes.iter().any(|n| n.event == "OnGodmaShipEffect"),
        "origin ship must not receive OnGodmaShipEffect deactivation during post-spawn rollback"
    );

    fx.old_handle.step_manual(1.0).await.expect("origin step advances");
    let ship_id = fx.ship_id;
    let ab_mod_id = fx.ab_mod_id;
    let master_gun_id = fx.master_gun_id;
    let (ab_elapsed, gun_elapsed) = fx
        .old_handle
        .test_with_actor_state_async(move |st| {
            let ab = st
                .active_module_cycles
                .iter()
                .find(|c| c.ship_id == ship_id && c.module_id == ab_mod_id)
                .map(|c| c.elapsed_s);
            let gun = st
                .active_module_cycles
                .iter()
                .find(|c| c.ship_id == ship_id && c.module_id == master_gun_id)
                .map(|c| c.elapsed_s);
            (ab, gun)
        })
        .await;
    assert!(ab_elapsed.is_some_and(|e| e >= 0.99), "origin AB cycle must keep advancing: {ab_elapsed:?}");
    assert!(gun_elapsed.is_some_and(|e| e >= 0.99), "origin gun cycle must keep advancing: {gun_elapsed:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deferred_under_lock_post_spawn_rollback_preserves_db_active_states_and_slave_charges() {
    let ctx = Arc::new(ServerContext::new());
    let fx = setup_rollback_charge_and_attacker_fixture(&ctx, 2).await;

    let taken = fx
        .old_handle
        .take_ball_preserving_db(fx.ship_id)
        .await
        .expect("take origin ball preserving DB");
    let mut guard = StargateRollbackGuard::new(
        &ctx,
        fx.char_id,
        fx.ship_id,
        TakenBallGuard::new(fx.old_handle.clone(), taken.clone()),
    );
    let (_ch, db_rb) = commit_stargate_db_transition(
        &ctx,
        &fx.sess,
        fx.char_id,
        fx.ship_id,
        fx.gate.to_solar_system_id,
        Some((None, None, fx.gate.from_solar_system_id)),
        true,
        DVec3::new(1_000.0, 0.0, 0.0),
        taken.combat_state.as_ref(),
        None,
    )
    .expect("commit_stargate_db_transition succeeds");

    assert_eq!(db_rb.prev_active_mods, vec![fx.ab_mod_id, fx.master_gun_id]);
    assert_eq!(
        db_rb.prev_active_charges,
        vec![
            (fx.master_gun_id, fx.origin_ammo_tid),
            (fx.slave_gun_id, fx.origin_ammo_tid),
        ]
    );
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.module_active_states.contains(&fx.ab_mod_id));
        assert!(!snap.module_active_states.contains(&fx.master_gun_id));
        assert!(!snap.module_active_charges.contains_key(&fx.master_gun_id));
        assert!(
            !snap.module_active_charges.contains_key(&fx.slave_gun_id),
            "commit_stargate_db_transition must clear charge-only slave turret charges too"
        );
    });
    guard.record_db_commit(db_rb);

    let spawn_token = next_stargate_spawn_token(&ctx);
    let mut dest_ball = taken.ball.clone();
    dest_ball.position = DVec3::new(1_000.0, 0.0, 0.0);
    guard.record_dest_spawn_target(fx.dest_handle.clone(), fx.ship_id, spawn_token);
    fx.dest_handle
        .spawn_ball_with_meta_tagged(
            dest_ball,
            taken.combat_state.clone().unwrap_or_default(),
            ctx.build_ship_slim_meta(fx.char_id, 587),
            spawn_token,
        )
        .await
        .expect("materialize tagged destination ball");

    attach_dest_attacker_cycles_on(&fx.dest_handle, fx.atk).await;

    if cfg!(any(debug_assertions, feature = "lock-rank")) {
        ctx.db.with_mut_snapshot(|_| {
            drop(guard);
        });
    } else {
        drop(guard);
    }

    let mut rolled_back = false;
    for _ in 0..100 {
        let db_restored = ctx.db.with_snapshot(|snap| {
            snap.characters[&fx.char_id].solar_system_id == fx.gate.from_solar_system_id
                && snap.module_active_states.contains(&fx.ab_mod_id)
                && snap.module_active_states.contains(&fx.master_gun_id)
                && snap.module_active_charges.get(&fx.master_gun_id).copied() == Some(fx.origin_ammo_tid)
                && snap.module_active_charges.get(&fx.slave_gun_id).copied() == Some(fx.origin_ammo_tid)
        });
        let dest_gone = fx
            .dest_handle
            .get_ball_snapshot(fx.ship_id)
            .await
            .unwrap()
            .is_none();
        let orig_back = fx
            .old_handle
            .get_ball_snapshot(fx.ship_id)
            .await
            .unwrap()
            .is_some();
        let atk_stopped = !fx.dest_handle.has_module_cycle(fx.atk.atk_ship_id, fx.atk.atk_scram_id).await
            && !fx.dest_handle.has_module_cycle(fx.atk.atk_ship_id, fx.atk.atk_master_gun_id).await;
        if db_restored && dest_gone && orig_back && atk_stopped {
            rolled_back = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        rolled_back,
        "deferred post-spawn rollback must restore DB active states/slave charges + origin cycles while deactivating destination attacker"
    );

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.module_active_states.contains(&fx.slave_gun_id));
        assert!(!snap.module_active_charges.contains_key(&fx.ab_mod_id));
        assert!(!snap.module_active_states.contains(&fx.atk.atk_scram_id));
        assert!(!snap.module_active_states.contains(&fx.atk.atk_master_gun_id));
        assert!(!snap.module_active_charges.contains_key(&fx.atk.atk_master_gun_id));
        assert!(!snap.module_active_charges.contains_key(&fx.atk.atk_slave_gun_id));
    });
    assert!(fx.old_handle.view().active_module_ships.contains(&fx.ship_id));
    assert!(fx.old_handle.has_module_cycle(fx.ship_id, fx.ab_mod_id).await);
    assert!(fx.old_handle.has_module_cycle(fx.ship_id, fx.master_gun_id).await);
}

#[test]
fn commit_stargate_db_transition_rejects_unknown_dest_system_and_refund_errors_on_bad_input() {
    let ctx = ServerContext::new();
    let char_id = 90_000_001_i64;
    let old_sys = 30_000_142_u32;
    let unknown_dest_sys = 39_999_999_u32;
    let ship_id = ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = old_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id
    });
    let mut sess = SessionState::new(36_001);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(old_sys);
    sess.ship_id = Some(ship_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("online lock");

    let err = commit_stargate_db_transition(
        &ctx,
        &sess,
        char_id,
        ship_id,
        unknown_dest_sys,
        Some((None, None, old_sys)),
        true,
        DVec3::ZERO,
        None,
        None,
    )
    .expect_err("missing SDE solar system must be rejected without hardcoded fallback IDs");
    assert_eq!(err.code, "UnknownSolarSystem");

    let missing_err = refund_zarzakh_gate_toll(&ctx, -999_999, Some(eve_db::IskCents::from_isk(100)))
        .expect_err("refund for missing character must return explicit Err");
    assert!(missing_err.contains("missing"));

    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&char_id).unwrap().balance = eve_db::IskCents(i64::MAX - 5);
    });
    let overflow_err = refund_zarzakh_gate_toll(&ctx, char_id, Some(eve_db::IskCents(100)))
        .expect_err("refund overflow must return explicit Err");
    assert!(overflow_err.contains("overflow"));
}
