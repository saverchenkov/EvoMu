//! Unit tests for `fleet_social_fleet_ops` broadcasts, warps, MOTD, options, and preferences.
#[allow(unused_imports)]
use super::*;

pub(crate) use crate::router::context_test_helpers_tests::{
    clone_char_with, seed_multi_member_fleet, test_ctx_and_clock, test_ctx_with_clock,
};

#[cfg(test)]
#[path = "fleet_social_fleet_ops_preferences_tests.rs"]
mod fleet_social_fleet_ops_preferences_tests;

#[cfg(test)]
#[path = "fleet_social_fleet_ops_warp_tests.rs"]
mod fleet_social_fleet_ops_warp_tests;

#[cfg(test)]
#[path = "fleet_social_fleet_ops_extra_unit_tests.rs"]
mod fleet_social_fleet_ops_extra_unit_tests;
