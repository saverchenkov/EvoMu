//! Edge-case, validation, and environment-override unit tests for `config`.

#![forbid(unsafe_code)]

use super::*;
use uuid::Uuid;

#[test]
fn config_defaults_and_nested_player_account_validation_edges() {
    let starter = StarterCharacterConfig::default();
    assert_eq!(starter.name, "");
    assert_eq!(starter.bloodline_id, 0);
    assert_eq!(starter.gender, 0);
    assert_eq!(starter.ancestry_id, 0);
    assert_eq!(starter.school_id, 0);
    assert_eq!(starter.solar_system_id, None);
    assert_eq!(starter.station_id, None);
    assert_eq!(starter.initial_balance_isk, None);
    assert_eq!(starter.initial_balance_plex, None);

    let ff = FeatureFlagsConfig::default();
    assert!(!ff.free_fast_checkout_plex);
    assert_eq!(ff.starter_plex_balance, 0);
    assert!(!ff.allow_local_dev_gateway_jwt);

    // Multi-account config: first account valid with positive PLEX, second without starter, third negative PLEX
    let toml_ok = r#"
[[player_accounts]]
username = "p1"
password_token = "tok1"

[player_accounts.starter_character]
name = "Pilot One"
bloodline_id = 1
gender = 1
ancestry_id = 1
school_id = 11
initial_balance_plex = 250

[[player_accounts]]
username = "p2"
password_token = "tok2"
"#;
    let parsed = ServerConfig::from_toml_str(toml_ok).expect("multi-account config valid");
    assert_eq!(parsed.player_accounts.len(), 2);
    assert_eq!(
        parsed.player_accounts[0]
            .starter_character
            .as_ref()
            .unwrap()
            .initial_balance_plex,
        Some(250)
    );
    assert!(parsed.player_accounts[1].starter_character.is_none());

    let toml_bad = format!(
        "{toml_ok}\n[[player_accounts]]\nusername = \"p3\"\npassword_token = \"tok3\"\n\
         [player_accounts.starter_character]\nname = \"Bad\"\nbloodline_id = 1\ngender = 1\n\
         ancestry_id = 1\nschool_id = 11\ninitial_balance_plex = -5\n"
    );
    let err = ServerConfig::from_toml_str(&toml_bad).unwrap_err();
    assert!(
        err.contains("player_accounts[p3].starter_character.initial_balance_plex"),
        "unexpected error: {err}"
    );
}

#[test]
fn config_env_overrides_sde_gm_dev_jwt_and_error_paths() {
    let mut env: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    let tmp_dir = std::env::temp_dir().join(format!("evomu_cfg_edges_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. EVOMU_CONFIG_PATH pointing to missing file returns Err
    let missing_path = tmp_dir.join("does_not_exist.toml");
    env.insert(
        "EVOMU_CONFIG_PATH".into(),
        missing_path.to_str().unwrap().into(),
    );
    let miss_err = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned()).unwrap_err();
    assert!(miss_err.contains("Failed to read config file"));

    // 2. EVOMU_CONFIG_PATH pointing to invalid TOML returns Err
    let bad_toml = tmp_dir.join("invalid.toml");
    std::fs::write(&bad_toml, "bind_address = \"\"").unwrap();
    env.insert(
        "EVOMU_CONFIG_PATH".into(),
        bad_toml.to_str().unwrap().into(),
    );
    let bad_err = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned()).unwrap_err();
    assert!(bad_err.contains("bind_address in evomu.toml must not be empty"));

    // 3. Valid config file + EVOMU_SDE_PATH + trimmed EVOMU_DB_PATH + malformed GM/accounts + JWT flags
    let valid_toml = tmp_dir.join("valid.toml");
    std::fs::write(
        &valid_toml,
        "bind_address = \"10.0.0.5\"\n[feature_flags]\nallow_local_dev_gateway_jwt = false\n",
    )
    .unwrap();
    env.insert(
        "EVOMU_CONFIG_PATH".into(),
        valid_toml.to_str().unwrap().into(),
    );
    env.insert("EVOMU_SDE_PATH".into(), "  /opt/evomu/sde.sqlite  ".into());
    env.insert("EVOMU_DB_PATH".into(), "   ".into());
    env.insert("EVOMU_SNAPSHOT_PATH".into(), "  /opt/evomu/snap.sqlite  ".into());
    // Malformed EVOMU_GM_ACCOUNT variants should be ignored without panicking
    for bad_gm in ["no_colon", ":only_pass", "only_user:", "  :  "] {
        env.insert("EVOMU_GM_ACCOUNT".into(), bad_gm.into());
        let cfg = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned())
            .expect("bad gm spec ignored");
        assert!(cfg.admin_accounts.is_empty());
    }
    env.insert("EVOMU_GM_ACCOUNT".into(), " gm_lead : gm_secret ".into());
    env.insert("EVOMU_ALLOW_LOCAL_DEV_JWT".into(), "YES".into());

    let cfg = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned())
        .expect("valid env overrides");
    assert_eq!(cfg.bind_address, "10.0.0.5");
    assert_eq!(cfg.sde_path, "/opt/evomu/sde.sqlite");
    // Whitespace-only EVOMU_DB_PATH keeps default world_db_path (does not fall through to EVOMU_SNAPSHOT_PATH)
    assert_eq!(cfg.world_db_path, "data/evomu_world.sqlite");
    assert_eq!(cfg.admin_accounts.len(), 1);
    assert_eq!(cfg.admin_accounts[0].username, "gm_lead");
    assert_eq!(cfg.admin_accounts[0].password_token, "gm_secret");
    assert!(cfg.feature_flags.allow_local_dev_gateway_jwt);

    // 4. Test all truthy and falsy EVOMU_ALLOW_LOCAL_DEV_JWT values + unknown value
    env.insert("EVOMU_CONFIG_PATH".into(), "  ".into());
    env.remove("EVOMU_DB_PATH");
    env.insert("EVOMU_SNAPSHOT_PATH".into(), "   ".into());
    env.insert("EVOMU_SDE_PATH".into(), "   ".into());

    for truthy in ["1", "true", "yes", "on", "ON"] {
        env.insert("EVOMU_ALLOW_LOCAL_DEV_JWT".into(), truthy.into());
        let c = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned()).unwrap();
        assert!(c.feature_flags.allow_local_dev_gateway_jwt, "failed for {truthy}");
    }

    // Start from TOML with allow_local_dev_gateway_jwt = true and turn it off via falsy env vars
    std::fs::write(
        &valid_toml,
        "[feature_flags]\nallow_local_dev_gateway_jwt = true\n",
    )
    .unwrap();
    env.insert(
        "EVOMU_CONFIG_PATH".into(),
        valid_toml.to_str().unwrap().into(),
    );
    for falsy in ["0", "false", "no", "off", "False"] {
        env.insert("EVOMU_ALLOW_LOCAL_DEV_JWT".into(), falsy.into());
        let c = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned()).unwrap();
        assert!(!c.feature_flags.allow_local_dev_gateway_jwt, "failed for {falsy}");
    }

    // Unrecognized value leaves TOML value untouched
    env.insert("EVOMU_ALLOW_LOCAL_DEV_JWT".into(), "maybe".into());
    let c_unchanged = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned()).unwrap();
    assert!(c_unchanged.feature_flags.allow_local_dev_gateway_jwt);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn xmpp_port_defaults_env_filters_and_cli_parsing_edges() {
    assert_eq!(default_xmpp_port(), 5222);
    assert_eq!(ServerConfig::default().xmpp_port, 5222);
    assert_eq!(ServerConfig::from_toml_str("").unwrap().xmpp_port, 5222);

    assert_eq!(ServerConfig::parse_cli_xmpp_port(["evomu"]), Ok(None));
    assert_eq!(
        ServerConfig::parse_cli_xmpp_port(["evomu", "--xmpp-port", "5223"]),
        Ok(Some(5223))
    );
    assert_eq!(
        ServerConfig::parse_cli_xmpp_port(["evomu", "--xmpp-port=5224"]),
        Ok(Some(5224))
    );
    assert_eq!(
        ServerConfig::parse_cli_xmpp_port(["evomu", "--", "--xmpp-port", "5223"]),
        Ok(None)
    );
    assert!(ServerConfig::parse_cli_xmpp_port(["evomu", "--xmpp-port"]).is_err());
    assert!(ServerConfig::parse_cli_xmpp_port(["evomu", "--xmpp-port", "bad"]).is_err());

    let mut env: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    let c_def = ServerConfig::load_with_env_lookup(|k| env.get(k).cloned()).unwrap();
    assert_eq!(c_def.xmpp_port, 5222);

    env.insert("EVOMU_XMPP_PORT".into(), " 5555 ".into());
    env.insert("EVEMU_XMPP_PORT".into(), "6666".into());
    assert_eq!(
        ServerConfig::load_with_env_lookup(|k| env.get(k).cloned())
            .unwrap()
            .xmpp_port,
        5555
    );

    env.insert("EVOMU_XMPP_PORT".into(), "   ".into());
    env.insert("EVEMU_XMPP_PORT".into(), " 5556 ".into());
    assert_eq!(
        ServerConfig::load_with_env_lookup(|k| env.get(k).cloned())
            .unwrap()
            .xmpp_port,
        5556
    );

    env.insert("EVOMU_XMPP_PORT".into(), "   ".into());
    env.insert("EVEMU_XMPP_PORT".into(), "   ".into());
    assert_eq!(
        ServerConfig::load_with_env_lookup(|k| env.get(k).cloned())
            .unwrap()
            .xmpp_port,
        5222
    );
}
