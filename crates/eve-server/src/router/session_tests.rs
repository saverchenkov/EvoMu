//! Unit and mutation-killing tests for `router::session`.

use crate::router::context::{BoundObjectEntry, ServerContext};
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_sde::SdeRegistry;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

#[test]
fn is_shutting_down_reflects_cluster_state_flag() {
    let ctx = test_ctx();
    assert!(!ctx.is_shutting_down());

    ctx.cluster_state
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .shutdown_in_progress = true;
    assert!(ctx.is_shutting_down());

    ctx.cluster_state
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .shutdown_in_progress = false;
    assert!(!ctx.is_shutting_down());
}

#[test]
fn require_auth_rejects_unauthenticated_and_returns_user_id_when_authenticated() {
    let mut session = SessionState::new(1);
    session.user_id = None;

    let err =
        ServerContext::require_auth(&session).expect_err("unauthenticated session must fail");
    let err_dbg = format!("{err:?}");
    assert!(
        err_dbg.contains("Unauthorized") && err_dbg.contains("Authentication required"),
        "unexpected error: {err_dbg}"
    );

    session.user_id = Some(42_001);
    let uid =
        ServerContext::require_auth(&session).expect("authenticated session must succeed");
    assert_eq!(uid, 42_001);
}

#[test]
fn require_gm_role_checks_auth_and_gm_bitmask() {
    let mut session = SessionState::new(2);
    session.user_id = None;
    session.role = u64::MAX;

    let unauth_err =
        ServerContext::require_gm_role(&session).expect_err("unauthenticated GM must fail");
    assert!(format!("{unauth_err:?}").contains("Unauthorized"));

    session.user_id = Some(77_777);
    session.role = 0;
    let non_gm_err = ServerContext::require_gm_role(&session).expect_err("non-GM user must fail");
    let non_gm_dbg = format!("{non_gm_err:?}");
    assert!(
        non_gm_dbg.contains("CustomError") && non_gm_dbg.contains("GM/Admin role required"),
        "unexpected non-GM error: {non_gm_dbg}"
    );

    session.role = u64::MAX;
    let uid = ServerContext::require_gm_role(&session).expect("GM user must succeed");
    assert_eq!(uid, 77_777);
}

#[test]
fn require_character_validates_both_user_and_character_id() {
    let mut session = SessionState::new(3);
    session.user_id = None;
    session.character_id = Some(90_000_001);

    let unauth_err =
        ServerContext::require_character(&session).expect_err("missing user_id must fail");
    assert!(format!("{unauth_err:?}").contains("Unauthorized"));

    session.user_id = Some(1001);
    session.character_id = None;
    let no_char_err =
        ServerContext::require_character(&session).expect_err("missing character_id must fail");
    let no_char_dbg = format!("{no_char_err:?}");
    assert!(
        no_char_dbg.contains("CharacterNotSelected")
            && no_char_dbg.contains("Character selection required"),
        "unexpected no-char error: {no_char_dbg}"
    );

    session.character_id = Some(90_000_001);
    let (uid, cid) =
        ServerContext::require_character(&session).expect("valid character session must succeed");
    assert_eq!(uid, 1001);
    assert_eq!(cid, 90_000_001);
}

#[test]
fn require_bound_system_validates_presence_and_service_name_and_returns_system_id() {
    let missing_err = ServerContext::require_bound_system(None, "bound_svc_a")
        .expect_err("missing bound object must fail");
    assert_eq!(missing_err.code.as_bytes(), b"BoundObjectRequired");
    assert!(missing_err.message.contains("bound_svc_a"));

    let entry = BoundObjectEntry {
        bound_id: 100,
        session_id: 10,
        user_id: 1001,
        character_id: 90_000_001,
        service: "bound_svc_b".to_string(),
        object_id: 30_000_142,
        oid_str: "N=1:100".to_string(),
        ref_id: 1,
        is_simulated_stub: false,
    };

    let mismatch_err = ServerContext::require_bound_system(Some(&entry), "bound_svc_a")
        .expect_err("mismatched bound service must fail");
    assert_eq!(mismatch_err.code.as_bytes(), b"InvalidBoundService");
    assert!(mismatch_err.message.contains("bound_svc_b"));
    assert!(mismatch_err.message.contains("bound_svc_a"));

    let sys_id = ServerContext::require_bound_system(Some(&entry), "bound_svc_b")
        .expect("matching bound service must succeed");
    assert_eq!(sys_id, 30_000_142);
}

#[test]
fn is_shutting_down_recovers_poisoned_lock_and_role_service_boundaries() {
    use eve_machonet::service_roles::{
        ROLE_ADMIN, ROLE_GMH, ROLE_GML, ROLE_PLAYER, ROLE_QA,
    };

    let ctx = test_ctx();
    ctx.cluster_state.write().unwrap().shutdown_in_progress = true;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = ctx.cluster_state.write().unwrap();
        panic!("deliberately poison cluster_state rwlock");
    }));
    assert!(ctx.cluster_state.is_poisoned());
    assert!(
        !ctx.is_shutting_down(),
        "is_shutting_down falls back to false on poisoned RwLock via unwrap_or(false)"
    );

    let mut sess = SessionState::new(8_900);
    sess.user_id = Some(99);
    for gm_mask in [ROLE_GML, ROLE_GMH, ROLE_ADMIN] {
        sess.role = gm_mask;
        assert_eq!(ServerContext::require_gm_role(&sess).unwrap(), 99);
    }
    sess.role = ROLE_PLAYER | ROLE_QA;
    let qa_err = ServerContext::require_gm_role(&sess).unwrap_err();
    assert_eq!(qa_err.code, "CustomError");

    // Case-sensitive bound service match and boundary object_id values
    let entry = BoundObjectEntry {
        bound_id: 77,
        session_id: 8_900,
        user_id: 99,
        character_id: 90_000_001,
        service: "beyonce".to_string(),
        object_id: 30_000_142,
        oid_str: "30000142".to_string(),
        ref_id: 0,
        is_simulated_stub: false,
    };
    let case_err = ServerContext::require_bound_system(Some(&entry), "BEYONCE").unwrap_err(); // rpc-lint: allow test fixture
    assert_eq!(case_err.code, "InvalidBoundService");
    assert_eq!(
        ServerContext::require_bound_system(Some(&entry), "beyonce").unwrap(),
        30_000_142
    );
}

#[test]
fn canonical_scene_and_undocked_space_guards_enforce_docking_and_structure_control() {
    let ctx = test_ctx();
    let cid = 90_000_001_i64;
    let st_id = 1_000_000_009_001_i64;
    let ship_id = 100_000_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.station_id = Some(60_003_760);
            ch.structure_id = None;
            ch.solar_system_id = 30_000_142;
            ch.active_ship_id = ship_id;
        }
    });

    let mut no_char = SessionState::new(8_900_9);
    no_char.user_id = Some(1);
    no_char.role = eve_machonet::service_roles::ROLE_GMH;
    assert_eq!(ctx.require_in_space_scene(&no_char).unwrap_err().code, "CharacterNotSelected");
    assert_eq!(ctx.require_docked_scene(&no_char).unwrap_err().code, "CharacterNotSelected");

    let mut sess = SessionState::new(8_901);
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    // DB station_id is Some while session fields are None: strict catches DB dock, non-strict inspects session only,
    // and central require_in_space_scene rejects unhydrated/DB-docked sessions rather than passing both gates.
    assert!(!ctx.is_session_docked(&sess));
    assert!(ctx.is_session_docked_strict(&sess));
    assert_eq!(ctx.require_in_space_scene(&sess).unwrap_err().code, "NotInSpace");
    assert_eq!(
        ctx.require_undocked_space_system(&sess, "NotInSpace", "docked", true, false)
            .unwrap_err()
            .code,
        "NotInSpace"
    );
    assert_eq!(ctx.require_docked_scene(&sess).unwrap(), 60_003_760);

    // Explicit session station dock is caught by both non-strict & strict.
    sess.station_id = Some(60_003_760);
    assert!(ctx.is_session_docked(&sess));
    assert_eq!(ctx.require_in_space_scene(&sess).unwrap_err().code, "NotInSpace");
    sess.station_id = None;

    // Setting solar_system_id without DB clear: strict still catches DB dock, non-strict sees space.
    sess.solar_system_id = Some(30_000_142);
    sess.ship_id = Some(ship_id);
    assert!(!ctx.is_session_docked(&sess));
    assert!(ctx.is_session_docked_strict(&sess));
    assert_eq!(ctx.require_in_space_scene(&sess).unwrap_err().code, "NotInSpace");
    assert_eq!(ctx.require_docked_scene(&sess).unwrap_err().code, "MustBeDocked");
    assert_eq!(
        ctx.require_undocked_space_system(&sess, "ShipDocked", "docked", true, false)
            .unwrap_err()
            .code,
        "ShipDocked"
    );
    assert_eq!(
        ctx.require_undocked_space_ship(&sess, "ShipDocked", "docked", false, false)
            .unwrap(),
        (cid, 30_000_142, ship_id)
    );

    // Even if session claims structure control over ship_id, DB station_id still rejects strict dock check.
    sess.structure_id = Some(ship_id);
    assert!(!ctx.is_session_docked(&sess));
    assert!(ctx.is_session_docked_strict(&sess));
    sess.structure_id = None;

    // Clear DB dock too -> strict allows undocked; missing ship/system hit canonical errors.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.station_id = None;
        }
    });
    assert!(!ctx.is_session_docked_strict(&sess));
    assert_eq!(
        ctx.require_undocked_space_ship(&sess, "ShipDocked", "docked", true, false)
            .unwrap(),
        (cid, 30_000_142, ship_id)
    );
    sess.ship_id = None;
    assert_eq!(
        ctx.require_undocked_space_ship(&sess, "ShipDocked", "docked", true, false)
            .unwrap_err()
            .code,
        "NoActiveShip"
    );
    sess.solar_system_id = None;
    assert_eq!(
        ctx.require_undocked_space_system(&sess, "ShipDocked", "docked", true, false)
            .unwrap_err()
            .code,
        "NoSolarSystem"
    );

    // DB structure-docked with stale session.ship_id == Some(st_id) must STILL report docked from DB fields,
    // including when sess.solar_system_id and sess.structure_id are also stale.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.structure_id = Some(st_id);
            ch.active_ship_id = ship_id;
        }
    });
    sess.solar_system_id = None;
    sess.structure_id = None;
    sess.ship_id = Some(st_id);
    assert!(ctx.is_session_docked_strict(&sess));
    assert_eq!(ctx.require_in_space_scene(&sess).unwrap_err().code, "NotInSpace");
    assert_eq!(ctx.require_docked_scene(&sess).unwrap(), st_id);

    sess.solar_system_id = Some(30_000_142);
    sess.structure_id = Some(st_id);
    sess.ship_id = Some(st_id);
    assert!(ctx.is_session_docked_strict(&sess));
    assert_eq!(ctx.require_in_space_scene(&sess).unwrap_err().code, "NotInSpace");

    // Upwell structure docked vs active structure control (`structure_id == ship_id`):
    // allow_structure_control=true exempts active control while allow_structure_control=false rejects it.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.structure_id = Some(st_id);
            ch.active_ship_id = st_id;
        }
    });
    sess.solar_system_id = Some(30_000_142);
    sess.structure_id = Some(st_id);
    sess.ship_id = Some(ship_id);
    assert!(ctx.is_session_docked(&sess));
    assert!(ctx.is_session_docked_strict(&sess));
    assert_eq!(ctx.require_docked_scene(&sess).unwrap(), st_id);

    sess.ship_id = Some(st_id);
    assert!(!ctx.is_session_docked(&sess));
    assert!(!ctx.is_session_docked_strict(&sess));
    assert!(ctx.is_session_docked_strict_policy(&sess, false));
    assert!(ctx.require_in_space_scene(&sess).is_ok());
    assert_eq!(ctx.require_docked_scene(&sess).unwrap_err().code, "MustBeDocked");
    assert_eq!(
        ctx.require_undocked_space_ship(&sess, "ShipDocked", "docked", true, true)
            .unwrap(),
        (cid, 30_000_142, st_id)
    );
    assert_eq!(
        ctx.require_undocked_space_ship(&sess, "NotInSpace", "docked", false, false)
            .unwrap_err()
            .code,
        "NotInSpace"
    );
}

#[test]
fn resolve_character_and_session_solar_system_id_cover_session_db_fallback_and_zero_rejection() {
    let ctx = test_ctx();
    let cid = 90_000_001_i64;
    let db_sys = 30_000_142_u32;
    let sess_sys = 30_002_187_u32;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.solar_system_id = db_sys;
        }
    });

    let mut sess = SessionState::new(8_902);
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(sess_sys);

    // Positive session solar_system_id wins over persisted DB character row.
    assert_eq!(
        ctx.resolve_character_solar_system_id(&sess, cid),
        Some(sess_sys)
    );
    assert_eq!(ctx.resolve_session_solar_system_id(&sess).unwrap(), sess_sys);

    // Missing or zero session solar_system_id falls back to persisted DB character row.
    for unset_sess in [None, Some(0)] {
        sess.solar_system_id = unset_sess;
        assert_eq!(
            ctx.resolve_character_solar_system_id(&sess, cid),
            Some(db_sys)
        );
        assert_eq!(ctx.resolve_session_solar_system_id(&sess).unwrap(), db_sys);
    }

    // Zero DB solar_system_id fails closed rather than returning system 0.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.solar_system_id = 0;
        }
    });
    assert_eq!(ctx.resolve_character_solar_system_id(&sess, cid), None);
    let err_zero_db = ctx
        .resolve_session_solar_system_id(&sess)
        .expect_err("zero DB solar_system_id must fail closed");
    assert_eq!(err_zero_db.code, "NotInSpace");
    assert!(matches!(
        err_zero_db.client_error.as_deref(),
        Some(eve_proto::ClientError::CustomInfo(_))
    ));

    // Missing character_id relies solely on positive session solar_system_id.
    sess.character_id = None;
    sess.solar_system_id = Some(sess_sys);
    assert_eq!(ctx.resolve_session_solar_system_id(&sess).unwrap(), sess_sys);
    for unset_sess in [None, Some(0)] {
        sess.solar_system_id = unset_sess;
        let err_no_char = ctx
            .resolve_session_solar_system_id(&sess)
            .expect_err("missing character and session solar_system_id must fail closed");
        assert_eq!(err_no_char.code, "NotInSpace");
        assert!(matches!(
            err_no_char.client_error.as_deref(),
            Some(eve_proto::ClientError::CustomInfo(_))
        ));
    }
}
