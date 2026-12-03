//! Targeted unit and mutation-killing tests for `accounts.rs`.

use super::*;

#[test]
fn sha256_hmac_constant_time_and_base64url_primitives() {
    // Empty and multi-block SHA-256 vectors
    let empty_sha = sha256_bytes(b"");
    assert_eq!(
        empty_sha[..4],
        [0xe3, 0xb0, 0xc4, 0x42]
    );
    let long_msg = vec![b'a'; 128];
    let long_sha = sha256_bytes(&long_msg);
    assert_ne!(long_sha, empty_sha);

    // constant_time_eq
    assert!(constant_time_eq(b"evomu-secret", b"evomu-secret"));
    assert!(!constant_time_eq(b"evomu-secret", b"evomu-secreX"));
    assert!(!constant_time_eq(b"short", b"longer"));

    // HMAC-SHA256 with short key (<= 64B) and long key (> 64B)
    let mac_short = hmac_sha256(b"short-key", b"payload");
    let mac_long = hmac_sha256(&[0x42u8; 80], b"payload");
    assert_ne!(mac_short, mac_long);
    assert_eq!(mac_short, hmac_sha256(b"short-key", b"payload"));

    // Base64URL encode/decode roundtrips for 1, 2, 3, 4+ byte lengths
    for len in 0..=10 {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 0xf3) as u8).collect();
        let encoded = base64url_encode_no_pad(&bytes);
        assert!(!encoded.contains('='));
        let decoded = base64url_decode_no_pad(&encoded).expect("decode valid base64url");
        assert_eq!(decoded, bytes);
    }
    // Standard base64 characters '+' and '/' and trailing '=' padding are also accepted on decode
    assert_eq!(base64url_decode_no_pad("ab+/==").unwrap().len(), 3);
    assert!(base64url_decode_no_pad("bad!char").is_err());
    assert!(base64url_decode_no_pad("a").is_err()); // chunk len 1 is invalid
}

#[test]
fn password_hashing_legacy_sha256_and_account_provisioning_roles_and_bans() {
    let repo = WorldRepository::with_demo_seed();

    // Argon2id salted password hash & legacy sha256$v1$ verification
    let uid = repo.provision_player_account("unit_pilot", "pw_alpha");
    assert!(uid > 0);
    assert_eq!(repo.provision_player_account("unit_pilot", "pw_alpha"), uid);
    assert_eq!(repo.find_user_id_by_username("unit_pilot"), Some(uid));
    assert!(repo.authenticate_at("unit_pilot", "wrong_pw", 1_700_000_000).is_err());

    // Legacy sha256$v1$ credential verification
    let legacy_hash = WorldRepository::hash_password_with_salt_sha256_legacy("unit_pilot", "0123456789abcdef", "legacy_pw");
    repo.with_mut_snapshot(|snap| {
        snap.accounts.get_mut("unit_pilot").unwrap().password_token = legacy_hash;
    });
    assert!(repo.authenticate_at("unit_pilot", "legacy_pw", 1_700_000_000).is_ok());
    assert!(repo.authenticate_at("unit_pilot", "wrong_pw", 1_700_000_000).is_err());

    // Provision GM account idempotently
    repo.provision_gm_account("gm_unit", "gm_pass", 90_999_001, "GM Unit");
    repo.provision_gm_account("gm_unit", "gm_pass", 90_999_001, "GM Unit");
    let gm_acc = repo.authenticate_at("gm_unit", "gm_pass", 1_700_000_000).unwrap();
    assert_eq!(gm_acc.role & service_roles::ROLE_GM_DEFAULT, service_roles::ROLE_GM_DEFAULT);
    // Refuses to ban, suspend, or kick an account holding ROLE_ADMIN
    assert!(repo.ban_account("gm_unit", 2_000_000_000, "test").is_err());
    assert!(repo.suspend_account("gm_unit", 2_000_000_000, "test").is_err());
    assert!(repo.kick_user(gm_acc.user_id, "test", 1_700_000_000).is_none());

    // Role bitmask update by username and by numeric ID
    let (r_uid, r_name, prev_role) = repo.set_account_role("unit_pilot", service_roles::ROLE_PLAYER_DEFAULT | service_roles::ROLE_GML).unwrap();
    assert_eq!(r_uid, uid);
    assert_eq!(r_name, "unit_pilot");
    assert_eq!(prev_role, service_roles::ROLE_PLAYER_DEFAULT);
    let (_, _, prev_role2) = repo.set_account_role(&uid.to_string(), service_roles::ROLE_PLAYER_DEFAULT).unwrap();
    assert_eq!(prev_role2, service_roles::ROLE_PLAYER_DEFAULT | service_roles::ROLE_GML);

    // Ban, Suspend, Expiration, and Unban by username or ID
    repo.ban_account_by_id_or_username(&uid.to_string(), 1_700_000_500, "RMT").unwrap();
    assert!(matches!(
        repo.authenticate_at("unit_pilot", "legacy_pw", 1_700_000_499),
        Err(DbError::AccountBanned { until_unix: 1_700_000_500, .. })
    ));
    // At exact expiry timestamp (now_unix >= until), clear_expired_ban lifts the ban
    assert!(repo.clear_expired_ban_by_id(uid, 1_700_000_500));
    assert!(repo.authenticate_at("unit_pilot", "legacy_pw", 1_700_000_500).is_ok());

    repo.suspend_account_by_id_or_username("unit_pilot", 1_700_000_900, "SUSPENDED:Spam").unwrap();
    assert!(matches!(
        repo.authenticate_at("unit_pilot", "legacy_pw", 1_700_000_600),
        Err(DbError::AccountSuspended { until_unix: 1_700_000_900, reason }) if reason == "Spam"
    ));
    repo.unsuspend_account_by_id_or_username(&uid.to_string()).unwrap();
    assert!(repo.authenticate_at("unit_pilot", "legacy_pw", 1_700_000_600).is_ok());
}

#[test]
fn online_session_locks_alpha_conflict_kick_and_sso_pkce_lifecycle() {
    let repo = WorldRepository::with_demo_seed();
    // JWT signing secret validation (< 32 bytes rejected)
    assert!(repo.set_jwt_signing_secret(b"too-short").is_err());
    let kid_before = repo.jwt_key_id();
    repo.set_jwt_signing_secret(&[0x55u8; 32]).unwrap();
    assert_ne!(repo.jwt_key_id(), kid_before);

    // Online session lock acquisition, displacement, and Alpha computer_hash conflict
    assert_eq!(repo.online_session_count(), 0);
    let displaced = repo
        .acquire_online_lock_with_computer_hash(1, 101, Some(90_000_001), Some("hw-1".into()), false, 1_700_000_000)
        .unwrap();
    assert!(displaced.is_none());
    assert_eq!(repo.online_session_count(), 1);
    assert_eq!(repo.online_sessions_snapshot(), vec![(1, 101)]);
    assert!(repo.get_online_session(1).is_some());

    // Competing session without allow_displace is rejected with AlreadyLoggedIn
    assert_eq!(
        repo.acquire_online_lock(1, 102, Some(90_000_001), false, 1_700_000_005),
        Err(DbError::AlreadyLoggedIn { user_id: 1, active_session_id: 101 })
    );
    assert_eq!(
        repo.check_session_revoked(1, 102, 1_700_000_005).map(|(code, _)| code),
        Some("MultiLoginBlocked".into())
    );

    // Second Alpha account on the same computer_hash triggers conflict
    let u2 = repo.provision_player_account("alpha_two", "pw2");
    assert!(repo.has_alpha_computer_hash_conflict(u2, 202, "hw-1"));
    assert!(!repo.has_alpha_computer_hash_conflict(u2, 202, "hw-2"));

    // Displacing session 101 marks 101 as displaced
    let disp = repo.acquire_online_lock(1, 102, Some(90_000_001), true, 1_700_000_010).unwrap();
    assert_eq!(disp.unwrap().session_id, 101);
    assert_eq!(
        repo.check_session_revoked(1, 101, 1_700_000_010).map(|(code, _)| code),
        Some("SessionKicked".into())
    );

    // PKCE + SSO token exchange, refresh, launcher authentication, and kick revocation
    let verifier = "pkce-secret-verifier-0123456789abcdef";
    let challenge = base64url_encode_no_pad(&sha256_bytes(verifier.as_bytes()));
    assert!(repo.authorize_pkce("demo", "demo-secret", 90_000_001, "evomu-launcher", "https://localhost/cb", vec!["esi-mail".into()], &challenge, "plain", 1_700_000_000).is_err());
    let code = repo
        .authorize_pkce("demo", "demo-secret", 90_000_001, "evomu-launcher", "https://localhost/cb", vec!["esi-mail".into()], &challenge, "S256", 1_700_000_000)
        .unwrap();
    let bundle = repo.exchange_pkce_code(&code, "evomu-launcher", verifier, 1_700_000_010).unwrap();
    let claims = repo.verify_sso_access_token(&bundle.access_token, 1_700_000_020).unwrap();
    assert_eq!(claims.character_id, 90_000_001);

    // Authenticate directly using the SSO JWT access token
    let sso_acc = repo.authenticate_at("__sso__", &bundle.access_token, 1_700_000_020).unwrap();
    assert_eq!(sso_acc.user_id, 1);

    // Rotate refresh token
    let refreshed = repo.refresh_sso_token(&bundle.refresh_token, "evomu-launcher", 1_700_000_030).unwrap();
    assert!(repo.refresh_sso_token(&bundle.refresh_token, "evomu-launcher", 1_700_000_031).is_err());

    // Kick user revokes active session and SSO tokens
    let kicked_sess = repo.kick_user(1, "GM Kick", 1_700_000_040);
    assert!(kicked_sess.is_some());
    assert_eq!(repo.kicked_reason(1), Some("GM Kick".into()));
    assert!(repo.verify_sso_access_token(&refreshed.access_token, 1_700_000_040).is_err());
    repo.clear_revocation_on_fresh_login(1, 102);
    assert!(repo.kicked_reason(1).is_none());
    assert!(!repo.release_online_lock(1, 102));
}

#[test]
fn auth_sqlite_dedicated_connection_fail_closed_persistence_and_lock_ordering_838_879_907() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "evomu_auth_sqlite_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("world.sqlite");

    let repo = WorldRepository::open_sqlite(&db_path).expect("open_sqlite");
    repo.with_mut_snapshot(WorldRepository::populate_demo_snapshot);
    repo.ensure_auth_sqlite_connection()
        .expect("dedicated auth sqlite connection");

    // 1. Minting tokens persists to SQLite; fault injection fails closed BEFORE mutating auth_runtime (#879).
    let verifier = "pkce-secret-verifier-0123456789abcdef";
    let challenge = base64url_encode_no_pad(&sha256_bytes(verifier.as_bytes()));
    let code = repo
        .authorize_pkce(
            "demo",
            "demo-secret",
            90_000_001,
            "evomu-launcher",
            "https://localhost/cb",
            vec!["esi-mail".into()],
            &challenge,
            "S256",
            1_700_000_100,
        )
        .unwrap();
    let bundle = repo
        .exchange_pkce_code(&code, "evomu-launcher", verifier, 1_700_000_102)
        .unwrap();
    assert!(repo.verify_sso_access_token(&bundle.access_token, 1_700_000_105).is_ok());

    repo.set_auth_sqlite_fault_for_test(true);

    // Fault on JWT secret rotation: fails closed and preserves existing secret.
    let old_kid = repo.jwt_key_id();
    let secret_err = repo.set_jwt_signing_secret(&[0x77u8; 32]).unwrap_err();
    assert!(secret_err.contains("Injected auth SQLite persistence failure"));
    assert_eq!(repo.jwt_key_id(), old_kid);

    // Fault on refresh token rotation: fails closed and leaves existing refresh token unrevoked in memory.
    let refresh_err = repo
        .refresh_sso_token(&bundle.refresh_token, "evomu-launcher", 1_700_000_110)
        .unwrap_err();
    assert!(matches!(refresh_err, DbError::PersistenceFailure(_)));

    // Fault on revoke_sso_refresh_token: fails closed and leaves access token valid in memory.
    let revoke_err = repo
        .try_revoke_sso_refresh_token(&bundle.refresh_token)
        .unwrap_err();
    assert!(matches!(revoke_err, DbError::PersistenceFailure(_)));
    assert!(repo.verify_sso_access_token(&bundle.access_token, 1_700_000_115).is_ok());

    // Fault on kick_user: fails closed and does not mark user kicked in memory.
    let kick_err = repo
        .try_kick_user(1, "Faulted Kick", 1_700_000_120)
        .unwrap_err();
    assert!(matches!(kick_err, DbError::PersistenceFailure(_)));
    assert!(repo.kicked_reason(1).is_none());

    // Clear fault: operations now persist to SQLite and apply in memory.
    repo.set_auth_sqlite_fault_for_test(false);
    let rotated = repo
        .refresh_sso_token(&bundle.refresh_token, "evomu-launcher", 1_700_000_125)
        .expect("refresh succeeds after fault cleared");
    assert!(repo
        .try_revoke_sso_refresh_token(&rotated.refresh_token)
        .expect("revoke succeeds"));
    assert!(repo
        .verify_sso_access_token(&rotated.access_token, 1_700_000_130)
        .is_err());

    repo.try_kick_user(1, "Durable Kick", 1_700_000_135)
        .expect("kick succeeds");
    assert_eq!(repo.kicked_reason(1), Some("Durable Kick".into()));

    // Fault on clear_revocation_on_fresh_login: fails closed and preserves kicked state.
    repo.set_auth_sqlite_fault_for_test(true);
    assert!(matches!(
        repo.try_clear_revocation_on_fresh_login(1, 500),
        Err(DbError::PersistenceFailure(_))
    ));
    assert_eq!(repo.kicked_reason(1), Some("Durable Kick".into()));

    // Verify reopened repository sees identical durable state (#879).
    let reopened = WorldRepository::open_sqlite(&db_path).expect("reopen_sqlite");
    assert_eq!(reopened.kicked_reason(1), Some("Durable Kick".into()));
    assert!(reopened
        .verify_sso_access_token(&rotated.access_token, 1_700_000_130)
        .is_err());

    repo.set_auth_sqlite_fault_for_test(false);
    repo.try_clear_revocation_on_fresh_login(1, 500)
        .expect("clear kick succeeds");
    assert!(repo.kicked_reason(1).is_none());

    // 2. Lock-order regression (#838): holding `sqlite_conn` (world write lock) on another thread
    // does NOT block auth operations because auth uses its own dedicated SQLite connection and
    // never acquires `inner` while holding `auth_runtime`.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let repo_ref = &repo;
    let fresh_bundle = std::thread::scope(|s| {
        let holder = s.spawn(move || {
            repo_ref.with_sqlite_conn(|_world_conn_guard| {
                locked_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        });
        locked_rx.recv().unwrap();
        let code2 = repo
            .authorize_pkce(
                "demo",
                "demo-secret",
                90_000_001,
                "evomu-launcher",
                "https://localhost/cb",
                vec!["esi-mail".into()],
                &challenge,
                "S256",
                1_700_000_200,
            )
            .unwrap();
        let bundle = repo
            .exchange_pkce_code(&code2, "evomu-launcher", verifier, 1_700_000_202)
            .expect("auth mint succeeds even while world sqlite_conn mutex is held");
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        bundle
    });
    assert!(repo
        .verify_sso_access_token(&fresh_bundle.access_token, 1_700_000_205)
        .is_ok());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn provision_gm_account_seeds_legal_ship_skills_and_preserves_idempotency() {
    let sde = {
        let _env_guard = crate::lock_test_env_read();
        eve_sde::SdeRegistry::with_canonical_seed()
    };

    let repo = WorldRepository::new_empty();
    repo.provision_gm_account("isd_legal", "gm-pass", 90_000_099, "ISD Treasury");

    let gm_char = repo.get_character(90_000_099).expect("GM character seeded");
    let gm_items = repo.get_items_for_character(90_000_099);
    assert_eq!(gm_items.len(), 1);
    let active_ship = gm_items
        .iter()
        .find(|it| it.item_id == gm_char.active_ship_id)
        .expect("active ship item present");
    assert_eq!(active_ship.type_id, 587);

    let required =
        WorldRepository::collect_transitive_required_skills_for_types(&sde, [active_ship.type_id]);
    assert_eq!(required.get(&3327), Some(&1));
    assert_eq!(required.get(&3329), Some(&1));

    repo.with_snapshot(|snap| {
        let gm_skills = &snap.skills[&90_000_099];
        assert_eq!(gm_skills[&3327].level, 1);
        assert_eq!(gm_skills[&3327].skill_points, 250.0);
        assert_eq!(gm_skills[&3329].level, 1);
        assert_eq!(gm_skills[&3329].skill_points, 500.0);
        assert!(
            !gm_skills.contains_key(&3363),
            "GM ship seeding must not implicitly train Corporation Management (3363)"
        );
        for (skill_id, req_lvl) in &required {
            assert!(gm_skills[skill_id].level >= *req_lvl);
        }
        let hist = &snap.skill_history[&90_000_099];
        assert_eq!(hist.len(), gm_skills.len());
        assert!(hist.windows(2).all(|w| w[0].skill_type_id < w[1].skill_type_id));
    });

    // Idempotent re-provisioning must preserve custom GM skill edits.
    repo.with_mut_snapshot(|snap| {
        snap.skills
            .get_mut(&90_000_099)
            .unwrap()
            .get_mut(&3327)
            .unwrap()
            .level = 5;
    });
    repo.provision_gm_account("isd_legal", "gm-pass", 90_000_099, "ISD Treasury");
    repo.with_snapshot(|snap| {
        assert_eq!(snap.skills[&90_000_099][&3327].level, 5);
    });

    // Offline / missing-SDE fallback also provisions Rifter (587) required skills cleanly.
    let offline_repo = crate::without_default_sde(|| {
        let offline = WorldRepository::new_empty();
        offline.provision_gm_account("isd_offline", "gm-pass", 90_000_098, "ISD Offline");
        offline
    });
    offline_repo.with_snapshot(|snap| {
        assert_eq!(snap.skills[&90_000_098][&3327].level, 1);
        assert_eq!(snap.skills[&90_000_098][&3327].skill_points, 250.0);
        assert_eq!(snap.skills[&90_000_098][&3329].level, 1);
        assert_eq!(snap.skills[&90_000_098][&3329].skill_points, 500.0);
        assert_eq!(snap.skill_history[&90_000_098].len(), 2);
    });
}

#[test]
fn provision_gm_account_backfills_missing_skills_for_preexisting_bare_char() {
    let repo = WorldRepository::new_in_memory().expect("in-memory repo");
    repo.provision_gm_account("gm_seed_ref", "pw", 90_000_001, "GM Seed Ref");
    repo.with_mut_snapshot(|snap| {
        let mut bare = snap.characters[&90_000_001].clone();
        bare.character_id = 90_000_197;
        bare.race_id = 0;
        bare.bloodline_id = 0;
        snap.characters.insert(90_000_197, bare);
        snap.skills.remove(&90_000_197);

        let mut custom = snap.characters[&90_000_001].clone();
        custom.character_id = 90_000_196;
        snap.characters.insert(90_000_196, custom);
        snap.skills.insert(90_000_196, HashMap::new());
    });

    repo.provision_gm_account("gm_bare", "pw", 90_000_197, "GM Bare");
    repo.provision_gm_account("gm_custom", "pw", 90_000_196, "GM Custom");

    repo.with_snapshot(|snap| {
        assert_eq!(snap.characters[&90_000_197].race_id, 1);
        assert_eq!(snap.skills[&90_000_197][&3327].level, 1);
        assert_eq!(snap.skills[&90_000_197][&3329].level, 1);
        assert_eq!(
            snap.skill_history[&90_000_197].len(),
            snap.skills[&90_000_197].len()
        );
        // Existing explicit skills map (even if empty) is preserved intact.
        assert!(snap.skills[&90_000_196].is_empty());
    });
}

#[test]
fn provision_gm_account_backfills_missing_skills_for_existing_gm_char_and_active_ship() {
    let sde = {
        let _env_guard = crate::lock_test_env_read();
        eve_sde::SdeRegistry::with_canonical_seed()
    };

    let repo = WorldRepository::new_in_memory().expect("in-memory repo");

    // Seed three already-provisioned GM accounts (valid credentials + race/bloodline > 0):
    // - 90_000_191: Rifter (587) active ship, skills map later removed (F-01 early-return regression)
    // - 90_000_192: Caracal (621) + fitted Damage Control II (2048, LoSlot0) + Cargo blaster (3170), skills map later removed
    // - 90_000_193: Explicit empty Some(HashMap::new()) skills map, must stay empty across re-provisioning
    repo.provision_gm_account("gm_existing_rifter", "pw", 90_000_191, "GM Existing Rifter");
    repo.provision_gm_account("gm_existing_caracal", "pw", 90_000_192, "GM Existing Caracal");
    repo.provision_gm_account("gm_existing_empty", "pw", 90_000_193, "GM Existing Empty");

    let caracal_ship_id = repo
        .get_character(90_000_192)
        .expect("caracal char seeded")
        .active_ship_id;

    repo.with_mut_snapshot(|snap| {
        // Case 1: valid account & valid race/bloodline, missing skills entry
        snap.skills.remove(&90_000_191);
        snap.skill_history.remove(&90_000_191);

        // Case 2: valid account & valid race/bloodline with non-587 active ship + fitted module, missing skills entry
        let ship = snap
            .items
            .get_mut(&caracal_ship_id)
            .expect("caracal active ship item");
        ship.type_id = 621; // Caracal
        let fitted_dc_id = snap.alloc_entity_id();
        snap.items.insert(
            fitted_dc_id,
            InventoryItemRecord {
                item_id: fitted_dc_id,
                type_id: 2048, // Damage Control II
                owner_id: 90_000_192,
                location_id: caracal_ship_id,
                flag: InventoryFlag::LoSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        let cargo_blaster_id = snap.alloc_entity_id();
        snap.items.insert(
            cargo_blaster_id,
            InventoryItemRecord {
                item_id: cargo_blaster_id,
                type_id: 3170, // Light Ion Blaster II in Cargo (must NOT drive ship-fitting backfill)
                owner_id: 90_000_192,
                location_id: caracal_ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        snap.skills.remove(&90_000_192);
        snap.skill_history.remove(&90_000_192);

        // Case 3: explicit empty skills map on existing valid GM account
        snap.skills.insert(90_000_193, HashMap::new());
        snap.skill_history.remove(&90_000_193);
    });

    repo.provision_gm_account("gm_existing_rifter", "pw", 90_000_191, "GM Existing Rifter");
    repo.provision_gm_account("gm_existing_caracal", "pw", 90_000_192, "GM Existing Caracal");
    repo.provision_gm_account("gm_existing_empty", "pw", 90_000_193, "GM Existing Empty");

    let expected_rifter =
        WorldRepository::collect_transitive_required_skills_for_types(&sde, [587]);
    let expected_caracal =
        WorldRepository::collect_transitive_required_skills_for_types(&sde, [621, 2048]);

    repo.with_snapshot(|snap| {
        // Rifter backfill
        let rifter_skills = &snap.skills[&90_000_191];
        assert_eq!(rifter_skills.len(), expected_rifter.len());
        for (skill_id, req_lvl) in &expected_rifter {
            assert_eq!(rifter_skills[skill_id].level, *req_lvl);
        }
        assert_eq!(snap.skill_history[&90_000_191].len(), rifter_skills.len());

        // Caracal + Damage Control II backfill (no Rifter-only 3329, no Cargo-only 12210)
        let caracal_skills = &snap.skills[&90_000_192];
        assert_eq!(caracal_skills.len(), expected_caracal.len());
        assert_eq!(caracal_skills[&3334].level, 1); // Caldari Cruiser
        assert_eq!(caracal_skills[&3394].level, 4); // Hull Upgrades 4 for Damage Control II
        assert!(!caracal_skills.contains_key(&3329));
        assert!(!caracal_skills.contains_key(&12210));
        for (skill_id, req_lvl) in &expected_caracal {
            assert_eq!(caracal_skills[skill_id].level, *req_lvl);
        }
        assert_eq!(snap.skill_history[&90_000_192].len(), caracal_skills.len());

        // Explicit empty map preserved even for already-valid GM account/char
        assert!(snap.skills[&90_000_193].is_empty());
    });

    // Subsequent re-provisioning hits already_complete and preserves custom skill edits.
    repo.with_mut_snapshot(|snap| {
        snap.skills
            .get_mut(&90_000_192)
            .unwrap()
            .get_mut(&3334)
            .unwrap()
            .level = 5;
    });
    repo.provision_gm_account("gm_existing_caracal", "pw", 90_000_192, "GM Existing Caracal");
    repo.with_snapshot(|snap| {
        assert_eq!(snap.skills[&90_000_192][&3334].level, 5);
    });
}

#[test]
fn online_session_lease_verifies_in_snapshot_without_auth_runtime_lock() {
    let repo = WorldRepository::new_empty();
    let uid = repo.provision_player_account("lease_pilot", "pw");
    let now = 1_750_000_000_u64;

    repo.acquire_online_lock(uid, 1001, Some(90_100_001), true, now)
        .expect("S1 acquires online lock");
    assert!(repo.session_owns_online_lease(Some(uid), 1001, 90_100_001, now));
    let lease = repo
        .check_online_session_lease(Some(uid), 1001, 90_100_001, true, now)
        .expect("pre-tx lease verification succeeds");

    // Inside a world write transaction, `verify_in_snapshot` inspects only `snap.sessions` and
    // `snap.accounts` without acquiring `auth_runtime`, preventing `writer -> auth_runtime` lock cycles.
    repo.with_mut_snapshot(|snap| lease.verify_in_snapshot(snap, now))
        .expect("in-tx lease snapshot verification passes while S1 holds lock");

    // Displacing S1 with S2 atomically updates `snap.sessions` so S1's snapshot token is rejected.
    repo.acquire_online_lock(uid, 1002, Some(90_100_001), true, now + 1)
        .expect("S2 displaces S1");
    let disp_err = repo
        .with_mut_snapshot(|snap| lease.verify_in_snapshot(snap, now + 1))
        .expect_err("in-tx snapshot verification rejects displaced lease");
    assert_eq!(disp_err, SessionLeaseError::DisplacedOrClosed);

    // Kicking S2 atomically removes `snap.sessions[uid]` so S2's token is also rejected in-tx.
    let lease_s2 = repo
        .check_online_session_lease(Some(uid), 1002, 90_100_001, true, now + 1)
        .expect("S2 lease valid before kick");
    repo.try_kick_user(uid, "GM kick", now + 2)
        .expect("kick succeeds");
    let kick_err = repo
        .with_mut_snapshot(|snap| lease_s2.verify_in_snapshot(snap, now + 2))
        .expect_err("in-tx snapshot verification rejects kicked session purely from snap.sessions");
    assert_eq!(kick_err, SessionLeaseError::DisplacedOrClosed);
    assert!(!repo.session_owns_online_lease(Some(uid), 1002, 90_100_001, now + 2));

    // Releasing an online lock removes `snap.sessions[uid]` atomically too.
    repo.clear_revocation_on_fresh_login(uid, 1003);
    repo.acquire_online_lock(uid, 1003, Some(90_100_001), true, now + 3)
        .expect("S3 acquires lock");
    let lease_s3 = repo
        .check_online_session_lease(Some(uid), 1003, 90_100_001, true, now + 3)
        .expect("S3 lease valid before release");
    assert!(repo.release_online_lock(uid, 1003));
    let rel_err = repo
        .with_mut_snapshot(|snap| lease_s3.verify_in_snapshot(snap, now + 3))
        .expect_err("in-tx snapshot verification rejects released lease");
    assert_eq!(rel_err, SessionLeaseError::DisplacedOrClosed);
}

#[test]
fn online_lock_and_release_rollback_auth_runtime_atomically_on_sqlite_commit_fault() {
    let dir = std::env::temp_dir();
    let db_path = dir.join(format!(
        "evomu_accounts_commit_fault_{}.sqlite",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&db_path);
    let repo = WorldRepository::open_sqlite(&db_path).expect("open_sqlite");
    let uid = repo.provision_player_account("fault_pilot", "pw");
    let cid_a = repo.with_mut_snapshot(|snap| {
        let cid = 90_100_501_i64;
        snap.characters.insert(
            cid,
            CharacterRecord {
                character_id: cid,
                user_id: uid,
                name: "FaultPilotA".into(),
                ..Default::default()
            },
        );
        cid
    });
    let cid_b = repo.with_mut_snapshot(|snap| {
        let cid = 90_100_502_i64;
        snap.characters.insert(
            cid,
            CharacterRecord {
                character_id: cid,
                user_id: uid,
                name: "FaultPilotB".into(),
                ..Default::default()
            },
        );
        cid
    });
    let now = 1_750_100_000_u64;

    repo.acquire_online_lock(uid, 2001, Some(cid_a), true, now)
        .expect("S1 acquires online lock before fault");
    let lease_s1 = repo
        .check_online_session_lease(Some(uid), 2001, cid_a, true, now)
        .expect("S1 lease valid");

    // Aborting `acquire_online_lock_with_computer_hash` at SQLite commit (`character_login_stats`)
    // must keep `auth_runtime.online_sessions`, `displaced_sessions`, and `snap.sessions` intact.
    repo.set_fault_plan_for_test(crate::TxFaultPlan::FailAtCommit);
    let err = repo
        .acquire_online_lock_with_computer_hash(uid, 2002, Some(cid_b), None, true, now + 1)
        .expect_err("SQLite commit fault must abort S2 lock displacement");
    assert!(matches!(err, DbError::PersistenceFailure(_)));
    assert_eq!(repo.get_online_session(uid).map(|s| s.session_id), Some(2001));
    assert_eq!(
        repo.read_state().sessions.get(&uid).map(|s| s.session_id),
        Some(2001)
    );
    assert_eq!(repo.check_session_revoked(uid, 2001, now + 1), None);
    assert!(repo.session_owns_online_lease(Some(uid), 2001, cid_a, now + 1));
    repo.with_mut_snapshot(|snap| lease_s1.verify_in_snapshot(snap, now + 1))
        .expect("S1 lease remains valid in snap.sessions after aborted displacement");

    // Aborting `release_online_lock` at SQLite commit (`character_login_stats` logout timestamp)
    // must keep both `auth_runtime.online_sessions` and `snap.sessions` owning S1.
    repo.set_fault_plan_for_test(crate::TxFaultPlan::FailAtCommit);
    assert!(
        !repo.release_online_lock(uid, 2001),
        "aborted release_online_lock commit must return false"
    );
    assert_eq!(repo.get_online_session(uid).map(|s| s.session_id), Some(2001));
    assert_eq!(
        repo.read_state().sessions.get(&uid).map(|s| s.session_id),
        Some(2001)
    );
    assert!(repo.session_owns_online_lease(Some(uid), 2001, cid_a, now + 2));

    // Clean commit succeeds and removes both mirrors together.
    assert!(repo.release_online_lock(uid, 2001));
    assert_eq!(repo.get_online_session(uid), None);
    assert_eq!(repo.read_state().sessions.get(&uid), None);

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

#[test]
fn provision_accounts_record_account_created_unix() {
    use crate::clock::ServerClock as _;
    let repo = WorldRepository::with_demo_seed();
    let vclock = std::sync::Arc::new(crate::clock::VirtualServerClock::with_fixed_base(1_812_345_678));
    repo.set_clock(std::sync::Arc::clone(&vclock) as std::sync::Arc<dyn crate::clock::ServerClock>);
    let p_uid = repo.provision_player_account("dated_player", "pw1");
    repo.provision_gm_account("dated_gm", "pw2", 90_000_250, "Dated GM");
    let g_uid = repo.find_user_id_by_username("dated_gm").expect("gm uid");
    vclock.advance_secs(500);
    // Re-provisioning preserves original creation timestamp.
    assert_eq!(repo.provision_player_account("dated_player", "pw1"), p_uid);
    repo.with_snapshot(|snap| {
        assert_eq!(
            snap.cluster_and_runtime.account_created_unix.get(&p_uid).copied(),
            Some(1_812_345_678)
        );
        assert_eq!(
            snap.cluster_and_runtime.account_created_unix.get(&g_uid).copied(),
            Some(1_812_345_678)
        );
    });

    // Re-provisioning legacy accounts (zero-char or newer-char) preserves older legacy FILETIME creation timestamp.
    let legacy_ts = 1_640_000_000_u64;
    let legacy_ft = crate::clock::WallFileTime::from_unix_secs_saturating(legacy_ts).as_ticks();
    let legacy_player_uid = repo.provision_player_account("legacy_zero_char", "pw_old");
    repo.provision_gm_account("legacy_gm_older_ft", "pw_gm", 90_000_251, "Legacy GM");
    let legacy_gm_uid = repo.find_user_id_by_username("legacy_gm_older_ft").expect("legacy gm uid");
    repo.try_with_mut_snapshot(|snap| {
        snap.cluster_and_runtime.account_created_unix.remove(&legacy_player_uid);
        snap.cluster_and_runtime.account_created_unix.remove(&legacy_gm_uid);
        if let Some(ch) = snap.characters.get_mut(&90_000_251) {
            ch.create_date_unix = 1_750_000_000;
        }
        snap.item_custom_names.insert(
            -10_000_004,
            serde_json::json!({
                "account_create_date": {
                    legacy_player_uid.to_string(): legacy_ft,
                    legacy_gm_uid.to_string(): legacy_ft,
                }
            })
            .to_string(),
        );
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap();
    vclock.advance_secs(1_000);
    assert_eq!(repo.provision_player_account("legacy_zero_char", "pw_new"), legacy_player_uid);
    repo.provision_gm_account("legacy_gm_older_ft", "pw_gm2", 90_000_251, "Legacy GM");
    repo.with_snapshot(|snap| {
        assert_eq!(
            snap.cluster_and_runtime.account_created_unix.get(&legacy_player_uid).copied(),
            Some(legacy_ts)
        );
        assert_eq!(
            snap.cluster_and_runtime.account_created_unix.get(&legacy_gm_uid).copied(),
            Some(legacy_ts)
        );
    });
}

#[test]
fn release_online_lock_preserves_displaced_state_when_unreleased_and_revocation_variants_are_typed() {
    let repo = WorldRepository::with_demo_seed();
    let uid = repo.provision_player_account("rev_typed_user", "strong-pass");
    let now = 1_800_000_000_u64;

    // 1. S1 acquires online lock; S2 displaces S1.
    repo.acquire_online_lock(uid, 5001, Some(90_000_001), true, now)
        .expect("S1 acquires lock");
    let displaced = repo
        .acquire_online_lock(uid, 5002, Some(90_000_001), true, now + 1)
        .expect("S2 displaces S1");
    assert_eq!(displaced.as_ref().map(|r| r.session_id), Some(5001));

    // 2. Unreleased `release_online_lock(uid, 5001)` returns `false` and MUST NOT erase
    //    `displaced_sessions[5001]` — even after S2 subsequently logs out cleanly.
    assert!(!repo.release_online_lock(uid, 5001));
    assert!(repo.release_online_lock(uid, 5002));
    let rev_displaced = repo
        .check_session_revoked_reason(uid, 5001, now + 2)
        .expect("displaced revocation must persist after failed release_online_lock");
    assert!(matches!(rev_displaced, SessionRevocation::Displaced { .. }));
    assert_eq!(rev_displaced.code(), "SessionKicked");
    assert!(rev_displaced.is_displaced());
    assert!(rev_displaced.is_session_mismatch());
    assert!(!rev_displaced.is_multi_login_blocked());

    // 3. MultiLoginBlocked variant when another session holds the active lock.
    repo.acquire_online_lock(uid, 5003, None, true, now + 3)
        .expect("S3 acquires lock");
    let rev_multi = repo
        .check_session_revoked_reason(uid, 5004, now + 4)
        .expect("competing session gets MultiLoginBlocked");
    assert_eq!(
        rev_multi,
        SessionRevocation::MultiLoginBlocked {
            user_id: uid,
            active_session_id: 5003,
        }
    );
    assert_eq!(rev_multi.code(), "MultiLoginBlocked");
    assert!(rev_multi.is_multi_login_blocked());
    assert!(rev_multi.is_displaced());
    assert!(rev_multi.is_session_mismatch());

    // 4. Administrative kick yields `SessionRevocation::Kicked` (distinct from `Displaced`).
    let _ = repo.kick_user(uid, "Admin kick test", now + 5);
    let rev_kick = repo
        .check_session_revoked_reason(uid, 5003, now + 6)
        .expect("kicked session gets Kicked variant");
    assert_eq!(
        rev_kick,
        SessionRevocation::Kicked {
            reason: "Admin kick test".to_string(),
        }
    );
    assert_eq!(rev_kick.code(), "SessionKicked");
    assert!(rev_kick.is_session_mismatch());
    assert!(!rev_kick.is_displaced());
    assert!(!rev_kick.is_multi_login_blocked());

    // 5. Account suspension & ban yield typed non-mismatch variants and flow into `SessionLeaseError::Revoked`.
    repo.clear_revocation_on_fresh_login(uid, 5005);
    repo.acquire_online_lock(uid, 5005, Some(90_000_001), true, now + 7)
        .expect("S5 acquires lock");
    repo.suspend_account("rev_typed_user", now + 600, "Susp reason")
        .expect("suspend");
    let rev_susp = repo
        .check_session_revoked_reason(uid, 5005, now + 8)
        .expect("suspended revocation");
    assert_eq!(
        rev_susp,
        SessionRevocation::AccountSuspended {
            until_unix: now + 600,
            reason: "Susp reason".to_string(),
        }
    );
    assert!(!rev_susp.is_session_mismatch());
    assert!(!rev_susp.is_displaced());
    assert_eq!(
        repo.check_online_session_lease(Some(uid), 5005, 90_000_001, true, now + 8),
        Err(SessionLeaseError::Revoked(rev_susp))
    );

    repo.ban_account("rev_typed_user", now + 1200, "Ban reason")
        .expect("ban");
    let rev_ban = repo
        .check_session_revoked_reason(uid, 5005, now + 9)
        .expect("banned revocation");
    assert_eq!(
        rev_ban,
        SessionRevocation::UserBanned {
            until_unix: now + 1200,
            reason: "Ban reason".to_string(),
        }
    );
    assert!(!rev_ban.is_session_mismatch());
    assert!(!rev_ban.is_displaced());
}

#[test]
fn displaced_sessions_are_ttl_pruned_and_capacity_bounded() {
    let repo = WorldRepository::with_demo_seed();
    let uid = repo.provision_player_account("displace_bound_user", "strong-pass");
    let now = 1_800_000_000_u64;

    // Repeated displacements on one account must cap `displaced_sessions` at
    // `MAX_DISPLACED_SESSIONS` via deterministic FIFO eviction without dropping fresh entries.
    let total_sessions = crate::types::MAX_DISPLACED_SESSIONS as u64 + 25;
    for sid in 1..=total_sessions {
        repo.acquire_online_lock(uid, sid, Some(90_000_001), true, now)
            .expect("acquire/displace lock");
    }
    let last_displaced = total_sessions - 1;
    let active_sid = total_sessions;
    {
        let rt = repo.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(rt.displaced_sessions.len(), crate::types::MAX_DISPLACED_SESSIONS);
        assert!(rt.displaced_session_order.len() <= crate::types::MAX_DISPLACED_SESSIONS * 4);
        assert!(
            !rt.displaced_sessions.contains_key(&1),
            "oldest displaced session must be FIFO-evicted once capacity cap is hit"
        );
        assert!(
            rt.displaced_sessions.contains_key(&last_displaced),
            "most recently displaced session must remain recorded"
        );
    }

    // Kicking the active session records it in `displaced_sessions` while preserving the cap.
    let kicked = repo
        .try_kick_user(uid, "Flood displacement kick", now + 1)
        .expect("kick succeeds")
        .expect("active session kicked");
    assert_eq!(kicked.session_id, active_sid);
    {
        let rt = repo.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(rt.displaced_sessions.len(), crate::types::MAX_DISPLACED_SESSIONS);
        assert!(rt.displaced_sessions.contains_key(&active_sid));
    }

    // While within TTL, `last_displaced` cannot re-acquire the online lock and reports Displaced.
    repo.clear_revocation_on_fresh_login(uid, active_sid + 1);
    assert!(matches!(
        repo.acquire_online_lock(uid, last_displaced, Some(90_000_001), true, now + 10),
        Err(DbError::ValidationError(_))
    ));
    assert!(matches!(
        repo.check_session_revoked_reason(uid, last_displaced, now + 10),
        Some(SessionRevocation::Displaced { .. })
    ));

    // Once past `DISPLACED_SESSION_TTL_SECS`, lookups stop honoring expired entries and
    // `prune_expired_auth_runtime` removes all expired records + order queue tombstones.
    let after_ttl = now + crate::types::DISPLACED_SESSION_TTL_SECS + 2;
    assert_eq!(
        repo.check_session_revoked_reason(uid, last_displaced, after_ttl),
        None
    );
    let pruned = repo.prune_expired_auth_runtime(after_ttl);
    assert!(pruned >= crate::types::MAX_DISPLACED_SESSIONS);
    let rt = repo.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
    assert!(rt.displaced_sessions.is_empty());
    assert!(rt.displaced_session_order.is_empty());
}
