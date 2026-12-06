//! Unit tests for configurable free Fast-Checkout PLEX packs, starter PLEX grants,
//! and New Eden Store PLEX spending.

#![forbid(unsafe_code)]

use crate::config::{FeatureFlagsConfig, ServerConfig, StarterCharacterConfig};

#[test]
fn config_parses_fast_checkout_and_starter_plex_flags_and_validates_bounds() {
    let def_flags = FeatureFlagsConfig::default();
    assert!(!def_flags.free_fast_checkout_plex);
    assert_eq!(def_flags.starter_plex_balance, 0);
    assert_eq!(StarterCharacterConfig::default().initial_balance_plex, None);

    let repo_toml = include_str!("../../../evomu.toml");
    let repo_cfg = ServerConfig::from_toml_str(repo_toml).expect("parse repo evomu.toml");
    assert!(repo_cfg.feature_flags.free_fast_checkout_plex);
    assert_eq!(repo_cfg.feature_flags.starter_plex_balance, 50_000);

    let custom_toml = r#"
[feature_flags]
free_fast_checkout_plex = true
starter_plex_balance = 12500

[[player_accounts]]
username = "alpha"
password_token = "secret"

[player_accounts.starter_character]
name = "Alpha Pilot"
bloodline_id = 1
gender = 0
ancestry_id = 11
school_id = 17
initial_balance_plex = 7500
"#;
    let custom_cfg = ServerConfig::from_toml_str(custom_toml).expect("parse custom config");
    assert!(custom_cfg.feature_flags.free_fast_checkout_plex);
    assert_eq!(custom_cfg.feature_flags.starter_plex_balance, 12_500);
    assert_eq!(
        custom_cfg.player_accounts[0]
            .starter_character
            .as_ref()
            .and_then(|s| s.initial_balance_plex),
        Some(7_500)
    );

    let neg_global = ServerConfig::from_toml_str("[feature_flags]\nstarter_plex_balance = -1\n")
        .expect_err("negative starter_plex_balance must error");
    assert!(neg_global.contains("starter_plex_balance"));

    let neg_char = ServerConfig::from_toml_str(
        "[[player_accounts]]\nusername = \"bad\"\npassword_token = \"pw\"\n\
         [player_accounts.starter_character]\nname = \"Bad\"\nbloodline_id = 1\n\
         gender = 0\nancestry_id = 11\nschool_id = 17\ninitial_balance_plex = -5\n",
    )
    .expect_err("negative initial_balance_plex must error");
    assert!(neg_char.contains("initial_balance_plex"));
}
