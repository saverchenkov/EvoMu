//! Cross-layer integration tests for `eve_server::starter_characters` and PLEX grants (`#1682`).
//!
//! Covers `provision_starter_characters` and direct `charUnboundMgr.{CreateCharacterWithDoll, DeleteCharacter}`
//! with [`eve_server_social::service_layer_bundle`] wired onto [`ServerContext`].

#![forbid(unsafe_code)]

use eve_db::{IskCents, ServerClock, VirtualServerClock, WorldRepository};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use eve_server::config::{
    FeatureFlagsConfig, PlayerAccountConfig, ServerConfig, StarterCharacterConfig,
};
use eve_server::router::{apply_character_transition_in_snap, ServerContext, TransitionLocation};
use eve_server::services::quasar_payment_store::get_plex_transactions;
use eve_server::starter_characters::{
    grant_starter_plex_in_snapshot, provision_starter_characters, should_grant_default_starter_plex,
    StarterCharOptions,
};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

async fn wire_rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    bound_id: Option<u64>,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let mut harness = crate::common::borrow_wire_harness(ctx, sess)
        .with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly);
    harness.transport_mut().preserve_char_notifications = true;
    harness
        .call_exchange(service, bound_id, method, args, kwargs)
        .await
        .result
        .map_err(|err| eve_proto::BridgeRpcError {
            code: err.code,
            message: err.message,
            client_error: None,
        })
}

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        Arc::new(SdeRegistry::open(SdeRegistry::default_db_path()).expect("open default SDE"))
    }))
}

fn starter_test_context(base_unix: Option<u64>) -> Arc<ServerContext> {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), db)
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    if let Some(ts) = base_unix {
        let clock = Arc::new(VirtualServerClock::with_fixed_base(ts));
        ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    }
    Arc::new(ctx)
}

fn fast_checkout_test_ctx(free_fast_checkout_plex: bool, starter_plex_balance: i64) -> ServerContext {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let mut ctx = ServerContext::with_sde_and_repository(shared_sde(), db)
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.set_free_fast_checkout_plex(free_fast_checkout_plex);
    ctx.feature_flags.write().unwrap().starter_plex_balance = starter_plex_balance;
    ctx
}

fn starter_cfg(name: &str, initial_balance_plex: Option<i64>) -> StarterCharacterConfig {
    StarterCharacterConfig {
        name: name.to_string(),
        bloodline_id: 1,
        gender: 0,
        ancestry_id: 11,
        school_id: 17,
        solar_system_id: Some(30_000_142),
        station_id: Some(60_003_760),
        initial_balance_isk: Some(1_000_000_000),
        initial_balance_plex,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_starter_characters_creates_overrides_and_skips_invalid_or_existing() {
    let ctx = starter_test_context(Some(1_800_000_000));

    let uid_custom = ctx.db.provision_player_account("pilot_custom", "pass_custom");
    let uid_default = ctx.db.provision_player_account("pilot_default", "pass_default");
    let uid_existing = ctx.db.provision_player_account("pilot_existing", "pass_existing");

    ctx.db.with_mut_snapshot(|snap| {
        let mut existing_ch = snap.characters.values().next().expect("demo char").clone();
        existing_ch.character_id = 90_055_001;
        existing_ch.user_id = uid_existing;
        existing_ch.name = "AlreadyExists".to_string();
        snap.characters.insert(90_055_001, existing_ch);
    });

    let mut cfg = ServerConfig::default();
    cfg.player_accounts = vec![
        PlayerAccountConfig {
            username: "pilot_custom".into(),
            password_token: "pass_custom".into(),
            starter_character: None,
        },
        PlayerAccountConfig {
            username: "pilot_custom".into(),
            password_token: "wrong_pass".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "ShouldNotCreate".into(),
                bloodline_id: 1,
                gender: 1,
                ancestry_id: 1,
                school_id: 11,
                ..Default::default()
            }),
        },
        PlayerAccountConfig {
            username: "pilot_existing".into(),
            password_token: "pass_existing".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "SecondCharIgnored".into(),
                bloodline_id: 1,
                gender: 1,
                ancestry_id: 1,
                school_id: 11,
                ..Default::default()
            }),
        },
        PlayerAccountConfig {
            username: "pilot_custom".into(),
            password_token: "pass_custom".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "CustomStarter".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: Some(30_000_142),
                station_id: Some(60_008_494),
                initial_balance_isk: Some(12_345_678),
                initial_balance_plex: None,
            }),
        },
        PlayerAccountConfig {
            username: "pilot_default".into(),
            password_token: "pass_default".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "DefaultStarter".into(),
                bloodline_id: 3,
                gender: 0,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: None,
                station_id: None,
                initial_balance_isk: None,
                initial_balance_plex: None,
            }),
        },
    ];

    let created = provision_starter_characters(&ctx, &cfg).await;
    assert_eq!(created.len(), 2);

    let custom_chars = ctx.db.get_characters_for_user(uid_custom);
    assert_eq!(custom_chars.len(), 1);
    let custom_ch = &custom_chars[0];
    assert_eq!(custom_ch.character_id, created[0]);
    assert_eq!(custom_ch.name, "CustomStarter");
    assert_eq!(custom_ch.station_id, Some(60_008_494));
    assert_eq!(custom_ch.home_station_id, 60_008_494);
    assert_eq!(custom_ch.balance, IskCents::from_isk(12_345_678));

    let ship_loc = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&custom_ch.active_ship_id)
            .map(|it| it.location_id)
    });
    assert_eq!(ship_loc, Some(60_008_494));

    let default_chars = ctx.db.get_characters_for_user(uid_default);
    assert_eq!(default_chars.len(), 1);
    assert_eq!(default_chars[0].character_id, created[1]);
    assert_eq!(default_chars[0].name, "DefaultStarter");
    assert_ne!(default_chars[0].balance, IskCents::from_isk(12_345_678));

    assert!(provision_starter_characters(&ctx, &cfg).await.is_empty());

    let uid_bad = ctx.db.provision_player_account("pilot_bad", "pass_bad");
    let mut bad_cfg = ServerConfig::default();
    bad_cfg.player_accounts.push(PlayerAccountConfig {
        username: "pilot_bad".into(),
        password_token: "pass_bad".into(),
        starter_character: Some(StarterCharacterConfig {
            name: "BadSchoolStarter".into(),
            bloodline_id: 999_999,
            gender: 1,
            ancestry_id: 999_999,
            school_id: 999_999,
            ..Default::default()
        }),
    });
    let created_bad = provision_starter_characters(&ctx, &bad_cfg).await;
    assert!(created_bad.is_empty());
    assert!(ctx.db.get_characters_for_user(uid_bad).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starter_plex_grant_is_one_time_per_account_across_creations_and_deletions() {
    let ctx = starter_test_context(Some(1_800_000_000));
    ctx.feature_flags
        .write()
        .expect("feature_flags lock poisoned")
        .starter_plex_balance = 500;
    let uid = ctx.db.provision_player_account("plex_pilot", "plex_pass");

    let (bloodline_id, ancestry_id, school_id) = ctx
        .sde
        .races
        .values()
        .next()
        .map(|_| (1_u32, 11_u32, 17_u32))
        .unwrap_or((1, 11, 17));

    let mut session = SessionState::new(901);
    session.user_id = Some(uid);
    session.address = "127.0.0.1:26000".into();

    let non_empty_info = || {
        PyRep::Dict(vec![(
            PyRep::String("head".into()),
            PyRep::Integer(1),
        )])
    };
    let c1 = wire_rpc(
        &ctx,
        &mut session,
        "charUnboundMgr",
        None,
        "CreateCharacterWithDoll",
        &[
            PyRep::String("FirstStarterPlex".into()),
            PyRep::Integer(i64::from(bloodline_id)),
            PyRep::Integer(1),
            PyRep::Integer(i64::from(ancestry_id)),
            non_empty_info(),
            non_empty_info(),
            PyRep::Integer(i64::from(school_id)),
        ],
        &HashMap::new(),
    )
    .await
    .expect("first char")
    .as_i64()
    .expect("char id");
    assert_eq!(ctx.db.with_snapshot(|s| s.plex_vault_balance(c1)), 500);

    let c2 = wire_rpc(
        &ctx,
        &mut session,
        "charUnboundMgr",
        None,
        "CreateCharacterWithDoll",
        &[
            PyRep::String("SecondStarterPlex".into()),
            PyRep::Integer(i64::from(bloodline_id)),
            PyRep::Integer(1),
            PyRep::Integer(i64::from(ancestry_id)),
            non_empty_info(),
            non_empty_info(),
            PyRep::Integer(i64::from(school_id)),
        ],
        &HashMap::new(),
    )
    .await
    .expect("second char")
    .as_i64()
    .expect("char id");
    assert_eq!(ctx.db.with_snapshot(|s| s.plex_vault_balance(c2)), 500);

    let prep_del = wire_rpc(
        &ctx,
        &mut session,
        "charUnboundMgr",
        None,
        "PrepareCharacterForDelete",
        &[PyRep::Integer(c2)],
        &HashMap::new(),
    )
    .await
    .expect("prepare second starter char delete");
    assert!(prep_del.as_i64().is_some());
    ctx.advance_virtual_clock(eve_server_social::services::character_lifecycle::BIOMASS_DELAY_SECS + 10);

    let del_res = wire_rpc(
        &ctx,
        &mut session,
        "charUnboundMgr",
        None,
        "DeleteCharacter",
        &[PyRep::Integer(c2)],
        &HashMap::new(),
    )
    .await
    .expect("delete second starter char");
    assert_eq!(del_res.dict_get("deleted"), Some(&PyRep::Bool(true)));
    let c3 = wire_rpc(
        &ctx,
        &mut session,
        "charUnboundMgr",
        None,
        "CreateCharacterWithDoll",
        &[
            PyRep::String("ThirdStarterPlex".into()),
            PyRep::Integer(i64::from(bloodline_id)),
            PyRep::Integer(1),
            PyRep::Integer(i64::from(ancestry_id)),
            non_empty_info(),
            non_empty_info(),
            PyRep::Integer(i64::from(school_id)),
        ],
        &HashMap::new(),
    )
    .await
    .expect("third char")
    .as_i64()
    .expect("char id");
    assert_eq!(ctx.db.with_snapshot(|s| s.plex_vault_balance(c3)), 500);

    let txs: Vec<_> = ctx
        .db
        .with_snapshot(get_plex_transactions)
        .into_iter()
        .filter(|t| t.user_id == uid)
        .collect();
    assert_eq!(txs.len(), 1);
    assert!(txs[0].id > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starter_station_transition_resolves_system_when_none_moves_ship_and_skips_validation() {
    let ctx = starter_test_context(Some(1_800_000_000));

    let target_station = ctx
        .sde
        .stations
        .values()
        .find(|s| s.solar_system_id != 30_000_142)
        .expect("non-Jita SDE station")
        .clone();
    let expected_sys = ctx
        .sde
        .solar_systems
        .get(&target_station.solar_system_id)
        .expect("station solar system in SDE");

    let uid_none_sys = ctx
        .db
        .provision_player_account("pilot_station_none_sys", "pw_1");
    let uid_other_sys = ctx
        .db
        .provision_player_account("pilot_station_other_sys", "pw_2");

    let mut cfg = ServerConfig::default();
    cfg.player_accounts = vec![
        PlayerAccountConfig {
            username: "pilot_station_none_sys".into(),
            password_token: "pw_1".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "StationNoneSys".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: None,
                station_id: Some(target_station.station_id),
                initial_balance_isk: None,
                initial_balance_plex: None,
            }),
        },
        PlayerAccountConfig {
            username: "pilot_station_other_sys".into(),
            password_token: "pw_2".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "StationOtherSys".into(),
                bloodline_id: 3,
                gender: 0,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: Some(30_000_142),
                station_id: Some(target_station.station_id),
                initial_balance_isk: None,
                initial_balance_plex: None,
            }),
        },
    ];

    let created = provision_starter_characters(&ctx, &cfg).await;
    assert_eq!(created.len(), 2);

    let c_none = created[0];
    let c_other = created[1];
    ctx.db.with_snapshot(|snap| {
        for (cid, label) in [(c_none, "solar_system_id=None"), (c_other, "solar_system_id=Jita")] {
            let ch = &snap.characters[&cid];
            assert_eq!(
                ch.user_id,
                if cid == c_none {
                    uid_none_sys
                } else {
                    uid_other_sys
                }
            );
            assert_eq!(ch.station_id, Some(target_station.station_id), "{label}");
            assert_eq!(ch.home_station_id, target_station.station_id, "{label}");
            assert_eq!(ch.solar_system_id, target_station.solar_system_id, "{label}");
            assert_eq!(ch.constellation_id, expected_sys.constellation_id, "{label}");
            assert_eq!(ch.region_id, expected_sys.region_id, "{label}");
            assert!(ch.structure_id.is_none(), "{label}");
            let ship_item = &snap.items[&ch.active_ship_id];
            assert_eq!(
                ship_item.location_id, target_station.station_id,
                "move_ship_item=true must place starter ship in station for {label}"
            );
        }
    });

    let synthetic_station_id = 69_999_123_i64;
    ctx.db
        .try_with_mut_snapshot(|snap| {
            let err = apply_character_transition_in_snap(
                snap,
                &ctx.sde,
                c_none,
                TransitionLocation::Station {
                    solar_system_id: Some(30_000_142),
                    station_id: synthetic_station_id,
                },
                None,
                true,
                true,
            )
            .expect_err("validate_destination=true must reject non-SDE station");
            assert!(matches!(err, eve_db::DbError::InvalidDestinationLocation { .. }));

            apply_character_transition_in_snap(
                snap,
                &ctx.sde,
                c_none,
                TransitionLocation::Station {
                    solar_system_id: Some(30_000_142),
                    station_id: synthetic_station_id,
                },
                None,
                true,
                false,
            )?;
            let ch = &snap.characters[&c_none];
            assert_eq!(ch.station_id, Some(synthetic_station_id));
            assert_eq!(ch.solar_system_id, 30_000_142);
            assert_eq!(snap.items[&ch.active_ship_id].location_id, synthetic_station_id);
            Ok::<(), eve_db::DbError>(())
        })
        .expect("validate_destination=false transition succeeds");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starter_create_character_ignores_client_plex_spoof_kwargs() {
    let ctx_a = starter_test_context(None);
    ctx_a
        .feature_flags
        .write()
        .expect("feature_flags lock")
        .starter_plex_balance = 321;
    let uid_a = ctx_a.db.provision_player_account("guard_pilot_a", "pw_a");

    let mut client_sess = SessionState::new(905);
    client_sess.user_id = Some(uid_a);
    let mut spoof_kwargs = HashMap::new();
    spoof_kwargs.insert("grant_default_starter_plex".into(), PyRep::Bool(false));
    spoof_kwargs.insert("skipDefaultStarterPlex".into(), PyRep::Bool(true));
    let non_empty_info = || PyRep::Dict(vec![(PyRep::String("head".into()), PyRep::Integer(1))]);
    let cid = wire_rpc(
        &ctx_a,
        &mut client_sess,
        "charUnboundMgr",
        None,
        "CreateCharacterWithDoll",
        &[
            PyRep::String("ClientSpoofCheck".into()),
            PyRep::Integer(1),
            PyRep::Integer(1),
            PyRep::Integer(11),
            non_empty_info(),
            non_empty_info(),
            PyRep::Integer(17),
        ],
        &spoof_kwargs,
    )
    .await
    .expect("client CreateCharacterWithDoll succeeds")
    .as_i64()
    .expect("char id");
    assert_eq!(ctx_a.db.with_snapshot(|s| s.plex_vault_balance(cid)), 321);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provision_starter_characters_returns_created_ids_and_enforces_edge_boundaries() {
    let ctx = starter_test_context(Some(1_850_000_100));

    let uid_new_custom = ctx.db.provision_player_account("edge_new_1", "pw_1");
    let uid_new_suppressed = ctx.db.provision_player_account("edge_new_2", "pw_2");
    let uid_existing_none = ctx.db.provision_player_account("edge_ex_none", "pw_3");
    let uid_existing_equal = ctx.db.provision_player_account("edge_ex_eq", "pw_4");
    let uid_existing_legacy = ctx.db.provision_player_account("edge_ex_leg", "pw_5");

    ctx.db.with_mut_snapshot(|snap| {
        let base_ch = snap.characters[&90_000_001].clone();
        for (cid, uid, name, legacy_plex) in [
            (90_088_101, uid_existing_none, "ExistingNone", 0),
            (90_088_102, uid_existing_equal, "ExistingEqual", 0),
            (90_088_103, uid_existing_legacy, "ExistingLegacy", 300),
        ] {
            let mut ch = base_ch.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.name = name.into();
            ch.plex_balance = legacy_plex;
            snap.characters.insert(cid, ch);
        }
        snap.account_plex_vault.insert(uid_existing_equal, 500);
        snap.account_plex_vault.insert(uid_existing_legacy, 100);
    });

    let non_jita_station = ctx
        .sde
        .stations
        .values()
        .find(|s| s.solar_system_id != 30_000_142)
        .expect("non-Jita station")
        .station_id;

    let mut cfg = ServerConfig::default();
    cfg.feature_flags = FeatureFlagsConfig {
        starter_plex_balance: 450,
        ..Default::default()
    };
    cfg.player_accounts = vec![
        PlayerAccountConfig {
            username: "edge_new_1".into(),
            password_token: "pw_1".into(),
            starter_character: None,
        },
        PlayerAccountConfig {
            username: "  edge_new_1  ".into(),
            password_token: "  pw_1  ".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "EdgeCustomOne".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: Some(30_000_142),
                station_id: Some(non_jita_station),
                initial_balance_isk: Some(7_654_321),
                initial_balance_plex: None,
            }),
        },
        PlayerAccountConfig {
            username: "edge_new_2".into(),
            password_token: "pw_2".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "EdgeSuppressedTwo".into(),
                bloodline_id: 3,
                gender: 0,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: None,
                station_id: None,
                initial_balance_isk: None,
                initial_balance_plex: Some(0),
            }),
        },
        PlayerAccountConfig {
            username: "edge_ex_none".into(),
            password_token: "pw_3".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "IgnoredExNone".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                initial_balance_plex: None,
                ..Default::default()
            }),
        },
        PlayerAccountConfig {
            username: "edge_ex_eq".into(),
            password_token: "pw_4".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "IgnoredExEq".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                initial_balance_plex: Some(500),
                ..Default::default()
            }),
        },
        PlayerAccountConfig {
            username: "edge_ex_leg".into(),
            password_token: "pw_5".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "IgnoredExLeg".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                initial_balance_plex: Some(500),
                ..Default::default()
            }),
        },
    ];

    let created = provision_starter_characters(&ctx, &cfg).await;
    let c1 = ctx.db.get_characters_for_user(uid_new_custom)[0].character_id;
    let c2 = ctx.db.get_characters_for_user(uid_new_suppressed)[0].character_id;
    assert_eq!(created, vec![c1, c2]);
    assert!(c1 > 1 && c2 > 1 && c1 != c2);

    ctx.db.with_snapshot(|snap| {
        let ch1 = &snap.characters[&c1];
        assert_eq!(ch1.station_id, Some(non_jita_station));
        assert_eq!(ch1.home_station_id, non_jita_station);
        assert_eq!(ch1.balance, IskCents::from_isk(7_654_321));
        assert_eq!(snap.unified_plex_balance_for_user(uid_new_custom), 450);

        assert_eq!(snap.unified_plex_balance_for_user(uid_new_suppressed), 0);
        assert_eq!(snap.unified_plex_balance_for_user(uid_existing_none), 0);
        assert_eq!(snap.unified_plex_balance_for_user(uid_existing_equal), 500);
        assert_eq!(snap.unified_plex_balance_for_user(uid_existing_legacy), 500);
        assert_eq!(snap.characters[&90_088_103].plex_balance, 0);
    });

    let txs_new1: Vec<_> = ctx
        .db
        .with_snapshot(get_plex_transactions)
        .into_iter()
        .filter(|t| t.user_id == uid_new_custom)
        .collect();
    assert_eq!(txs_new1.len(), 1);
    assert_eq!(txs_new1[0].amount, 450);
    assert_eq!(txs_new1[0].balance_after, 450);
    assert_eq!(txs_new1[0].timestamp_unix, 1_850_000_100);

    let txs_suppressed: Vec<_> = ctx
        .db
        .with_snapshot(get_plex_transactions)
        .into_iter()
        .filter(|t| t.user_id == uid_new_suppressed)
        .collect();
    assert!(txs_suppressed.is_empty());

    let txs_legacy: Vec<_> = ctx
        .db
        .with_snapshot(get_plex_transactions)
        .into_iter()
        .filter(|t| t.user_id == uid_existing_legacy)
        .collect();
    assert_eq!(txs_legacy.len(), 1);
    assert_eq!(txs_legacy[0].amount, 100);
    assert_eq!(txs_legacy[0].balance_after, 500);
}

#[tokio::test]
async fn provision_starter_characters_three_tier_plex_precedence_and_error_isolation() {
    let ctx = starter_test_context(Some(1_800_000_000));
    ctx.feature_flags
        .write()
        .expect("feature_flags lock poisoned")
        .starter_plex_balance = 125;

    let uid_none_cfg = ctx.db.provision_player_account("acct_no_starter", "pw1");
    let uid_existing = ctx.db.provision_player_account("acct_existing_char", "pw2");
    let uid_flag = ctx.db.provision_player_account("acct_ctx_flag", "pw_flag");
    let uid_override = ctx.db.provision_player_account("acct_explicit_plex", "pw_ovr");

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters[&90_000_001].clone();
        ch.character_id = 90_077_001;
        ch.user_id = uid_existing;
        ch.name = "ExistingPilot".into();
        snap.characters.insert(ch.character_id, ch);
    });

    let mut cfg = ServerConfig::default();
    cfg.feature_flags = FeatureFlagsConfig {
        starter_plex_balance: 50,
        ..Default::default()
    };
    cfg.player_accounts = vec![
        PlayerAccountConfig {
            username: "acct_no_starter".into(),
            password_token: "pw1".into(),
            starter_character: None,
        },
        PlayerAccountConfig {
            username: "acct_existing_char".into(),
            password_token: "pw2".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "ShouldSkipExisting".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                ..Default::default()
            }),
        },
        PlayerAccountConfig {
            username: "missing_or_wrong_pw".into(),
            password_token: "wrong".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "AuthFailed".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                ..Default::default()
            }),
        },
        PlayerAccountConfig {
            username: "  acct_ctx_flag  ".into(),
            password_token: "  pw_flag  ".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "CtxFlagPilot".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: Some(30_000_142),
                station_id: Some(60_008_494),
                initial_balance_isk: None,
                initial_balance_plex: None,
            }),
        },
        PlayerAccountConfig {
            username: "acct_explicit_plex".into(),
            password_token: "pw_ovr".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "ExplicitPlexPilot".into(),
                bloodline_id: 3,
                gender: 0,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: None,
                station_id: Some(60_008_494),
                initial_balance_isk: Some(7_777_000),
                initial_balance_plex: Some(750),
            }),
        },
        PlayerAccountConfig {
            username: "acct_no_starter".into(),
            password_token: "pw1".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "InvalidBloodline".into(),
                bloodline_id: 999_999,
                gender: 1,
                ancestry_id: 999_999,
                school_id: 999_999,
                ..Default::default()
            }),
        },
    ];

    let created1 = provision_starter_characters(&ctx, &cfg).await;
    assert_eq!(created1.len(), 2);
    assert!(ctx.db.get_characters_for_user(uid_none_cfg).is_empty());

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.account_plex_vault.get(&uid_flag).copied(), Some(125));
        assert_eq!(snap.account_plex_vault.get(&uid_override).copied(), Some(750));
        let ch_flag = &snap.characters[&created1[0]];
        assert_eq!(ch_flag.station_id, Some(60_008_494));
        assert_eq!(ch_flag.home_station_id, 60_008_494);
        assert_eq!(snap.items[&ch_flag.active_ship_id].location_id, 60_008_494);
        let ch_ovr = &snap.characters[&created1[1]];
        assert_eq!(ch_ovr.balance, IskCents::from_isk(7_777_000));
    });

    let ctx_cfg_fallback = starter_test_context(Some(1_800_001_000));
    ctx_cfg_fallback
        .feature_flags
        .write()
        .expect("feature_flags lock poisoned")
        .starter_plex_balance = 0;
    let uid_cfg_fallback = ctx_cfg_fallback
        .db
        .provision_player_account("acct_cfg_fallback", "pw_cfg");
    let uid_zero_plex = ctx_cfg_fallback
        .db
        .provision_player_account("acct_zero_plex", "pw_zero");
    let mut cfg2 = ServerConfig::default();
    cfg2.feature_flags.starter_plex_balance = 50;
    cfg2.player_accounts = vec![
        PlayerAccountConfig {
            username: "acct_cfg_fallback".into(),
            password_token: "pw_cfg".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "CfgFallbackPilot".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                ..Default::default()
            }),
        },
        PlayerAccountConfig {
            username: "acct_zero_plex".into(),
            password_token: "pw_zero".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "ZeroPlexPilot".into(),
                bloodline_id: 3,
                gender: 0,
                ancestry_id: 19,
                school_id: 14,
                initial_balance_plex: Some(0),
                ..Default::default()
            }),
        },
    ];
    let created2 = provision_starter_characters(&ctx_cfg_fallback, &cfg2).await;
    assert_eq!(created2.len(), 2);
    ctx_cfg_fallback.db.with_snapshot(|snap| {
        assert_eq!(snap.account_plex_vault.get(&uid_cfg_fallback).copied(), Some(50));
        assert_eq!(snap.account_plex_vault.get(&uid_zero_plex).copied(), None);
    });
}

#[tokio::test]
async fn create_character_and_starter_provisioning_plex_grants_and_sqlite_roundtrip() {
    let ctx_zero = fast_checkout_test_ctx(true, 0);
    let uid0 = ctx_zero.db.provision_player_account("client0", "pw");
    let mut sess0 = SessionState::new(0);
    sess0.user_id = Some(uid0);
    let create_args = vec![
        PyRep::String("Client Zero Pilot".into()),
        PyRep::Integer(1),
        PyRep::Integer(0),
        PyRep::Integer(11),
        PyRep::Dict(vec![
            (PyRep::String("bloodlineID".into()), PyRep::Integer(1)),
            (PyRep::String("genderID".into()), PyRep::Integer(0)),
        ]),
        PyRep::Dict(vec![(PyRep::String("poseSelection".into()), PyRep::Integer(0))]),
        PyRep::Integer(17),
    ];
    let cid0 = wire_rpc(
        &ctx_zero,
        &mut sess0,
        "charUnboundMgr",
        None,
        "CreateCharacterWithDoll",
        &create_args,
        &HashMap::new(),
    )
    .await
    .expect("rpc ok")
    .as_i64()
    .expect("char id");
    assert_eq!(ctx_zero.db.with_snapshot(|s| s.plex_vault_balance(cid0)), 0);

    let ctx_client = fast_checkout_test_ctx(true, 50_000);
    let uid_client = ctx_client.db.provision_player_account("client50k", "pw");
    let mut sess_client = SessionState::new(0);
    sess_client.user_id = Some(uid_client);
    let cid_client = wire_rpc(
        &ctx_client,
        &mut sess_client,
        "charUnboundMgr",
        None,
        "CreateCharacterWithDoll",
        &create_args,
        &HashMap::new(),
    )
    .await
    .expect("rpc ok")
    .as_i64()
    .expect("char id");
    assert_eq!(
        ctx_client.db.with_snapshot(|s| s.plex_vault_balance(cid_client)),
        50_000
    );

    let ctx = fast_checkout_test_ctx(true, 50_000);
    let uid_def = ctx.db.provision_player_account("starter_def", "pw");
    let uid_custom = ctx.db.provision_player_account("starter_custom", "pw");
    let uid_none_plex = ctx.db.provision_player_account("starter_zero", "pw");
    let mut cfg = ServerConfig::default();
    cfg.feature_flags.starter_plex_balance = 50_000;
    cfg.player_accounts = vec![
        PlayerAccountConfig {
            username: "starter_def".into(),
            password_token: "pw".into(),
            starter_character: Some(starter_cfg("Starter Default Plex", None)),
        },
        PlayerAccountConfig {
            username: "starter_custom".into(),
            password_token: "pw".into(),
            starter_character: Some(starter_cfg("Starter Custom Plex", Some(25_000))),
        },
        PlayerAccountConfig {
            username: "starter_zero".into(),
            password_token: "pw".into(),
            starter_character: Some(starter_cfg("Starter Zero Plex", Some(0))),
        },
    ];

    let created = provision_starter_characters(&ctx, &cfg).await;
    assert_eq!(created.len(), 3);
    assert_eq!(ctx.db.with_snapshot(|s| s.plex_vault_balance(created[0])), 50_000);
    assert_eq!(ctx.db.with_snapshot(|s| s.plex_vault_balance(created[1])), 25_000);
    assert_eq!(ctx.db.with_snapshot(|s| s.plex_vault_balance(created[2])), 0);

    let created_again = provision_starter_characters(&ctx, &cfg).await;
    assert!(created_again.is_empty());
    assert_eq!(ctx.db.with_snapshot(|s| s.plex_vault_balance(created[0])), 50_000);

    let txs = ctx.db.with_snapshot(get_plex_transactions);
    assert!(txs
        .iter()
        .any(|t| t.user_id == uid_def && t.amount == 50_000 && t.description == "Starter PLEX Grant"));
    assert!(txs
        .iter()
        .any(|t| t.user_id == uid_custom && t.amount == 25_000 && t.description == "Starter PLEX Grant"));
    assert!(!txs.iter().any(|t| t.user_id == uid_none_plex));

    let tmp_dir = std::env::temp_dir().join(format!(
        "evomu_starter_plex_test_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let db_path = tmp_dir.join("world.sqlite");
    let mut cfg1 = ServerConfig::default();
    cfg1.sde_path = SdeRegistry::default_db_path().display().to_string();
    cfg1.world_db_path = db_path.display().to_string();
    cfg1.feature_flags.starter_plex_balance = 50_000;
    cfg1.player_accounts = vec![PlayerAccountConfig {
        username: "persist_pilot".into(),
        password_token: "pw".into(),
        starter_character: Some(starter_cfg("Persist Pilot", None)),
    }];
    let ctx1 = ServerContext::from_config(&cfg1)
        .expect("from_config")
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let ids = provision_starter_characters(&ctx1, &cfg1).await;
    assert_eq!(ids.len(), 1);
    drop(ctx1);

    let repo2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"));
    let (bal_after, txs_after) =
        repo2.with_snapshot(|s| (s.plex_vault_balance(ids[0]), get_plex_transactions(s)));
    assert_eq!(bal_after, 50_000);
    assert!(txs_after
        .iter()
        .any(|t| t.amount == 50_000 && t.description == "Starter PLEX Grant"));
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[tokio::test]
async fn starter_characters_plex_grants_feature_flag_fallback_and_error_paths() {
    assert!(should_grant_default_starter_plex(
        StarterCharOptions::default()
    ));
    assert!(!should_grant_default_starter_plex(StarterCharOptions {
        grant_default_starter_plex: false,
    }));
    let ctx_arc = starter_test_context(Some(1_800_000_000));
    let ctx = Arc::try_unwrap(ctx_arc).unwrap_or_else(|_| panic!("unique Arc"));

    ctx.db.with_mut_snapshot(|snap| {
        let before = snap.account_plex_vault.get(&1).copied().unwrap_or(0);
        grant_starter_plex_in_snapshot(snap, 1, 90_000_001, 0, 1_800_000_000);
        grant_starter_plex_in_snapshot(snap, 1, 90_000_001, -50, 1_800_000_000);
        assert_eq!(snap.account_plex_vault.get(&1).copied().unwrap_or(0), before);

        grant_starter_plex_in_snapshot(snap, 777, 999_888_777, 250, 1_800_000_000);
        assert_eq!(snap.account_plex_vault.get(&777).copied(), Some(250));
    });

    ctx.feature_flags.write().unwrap().starter_plex_balance = 125;

    let uid_flag = ctx.db.provision_player_account("pilot_flag_plex", "pw_flag");
    let uid_override = ctx.db.provision_player_account("pilot_ovr_plex", "pw_ovr");
    let _uid_bad_school = ctx.db.provision_player_account("pilot_bad_school", "pw_bad");

    let mut cfg = ServerConfig::default();
    cfg.player_accounts = vec![
        PlayerAccountConfig {
            username: "pilot_flag_plex".into(),
            password_token: "pw_flag".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "FlagPlexPilot".into(),
                bloodline_id: 3,
                gender: 1,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: Some(30_000_142),
                station_id: Some(60_008_494),
                initial_balance_isk: None,
                initial_balance_plex: None,
            }),
        },
        PlayerAccountConfig {
            username: "pilot_ovr_plex".into(),
            password_token: "pw_ovr".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "OverridePlexPilot".into(),
                bloodline_id: 3,
                gender: 0,
                ancestry_id: 19,
                school_id: 14,
                solar_system_id: Some(30_000_142),
                station_id: Some(60_008_494),
                initial_balance_isk: Some(500_000),
                initial_balance_plex: Some(500),
            }),
        },
        PlayerAccountConfig {
            username: "pilot_bad_school".into(),
            password_token: "pw_bad".into(),
            starter_character: Some(StarterCharacterConfig {
                name: "BadSchoolPilot".into(),
                bloodline_id: 999_999,
                gender: 1,
                ancestry_id: 999_999,
                school_id: 999_999,
                ..Default::default()
            }),
        },
    ];

    let created = provision_starter_characters(&ctx, &cfg).await;
    assert_eq!(created.len(), 2);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.account_plex_vault.get(&uid_flag).copied(), Some(125));
        assert_eq!(snap.account_plex_vault.get(&uid_override).copied(), Some(500));
        assert_eq!(snap.characters[&created[0]].station_id, Some(60_008_494));
    });
}
