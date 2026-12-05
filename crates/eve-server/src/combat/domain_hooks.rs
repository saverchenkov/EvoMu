//! `world-sim` implementation of [`WorldSimDomainHooks`] (`#1682`).
//!
//! Registered automatically on [`eve_sde::SdeRegistry`] during [`ServerContext`] startup via
//! [`crate::services::pve_content_providers::register_default_pve_content_providers`], keeping
//! `domain` (`platform`) free of upward imports into `combat`, `sp6_lifecycle`, or `world-sim` services.

#![forbid(unsafe_code)]

use crate::domain::world_sim_hooks::{
    register_world_sim_domain_hooks, DeathPipelineHookOutcome, DeathPipelineHookRequest,
    TrackedNpcDeathOutcome, UnifiedShipDamageSnapshot, WorldSimDomainHooks,
};
use crate::router::ServerContext;
use crate::system_actor::SystemHandle;
use eve_db::WorldStateSnapshot;
use eve_destiny::CombatState;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

struct DefaultWorldSimDomainHooks;

impl WorldSimDomainHooks for DefaultWorldSimDomainHooks {
    fn clear_ship_combat_damage_in_snap(&self, snap: &mut WorldStateSnapshot, ship_id: i64) {
        crate::sp6_lifecycle::clear_ship_combat_damage_in_snap(snap, ship_id);
    }

    fn apply_active_dbuffs_and_system_effects_to_ship_attrs(
        &self,
        ctx: &ServerContext,
        ship_id: i64,
        attrs: &mut HashMap<u16, f64>,
    ) {
        crate::services::inventory_fitting::fitting_scanners_superweapons::apply_active_dbuffs_and_system_effects_to_ship_attrs(
            ctx, ship_id, attrs,
        );
    }

    fn read_unified_ship_damage_state(
        &self,
        ctx: &ServerContext,
        snap: &WorldStateSnapshot,
        ship_id: i64,
        type_id: u32,
        fallback_maxes_hull_armor_shield: Option<(f64, f64, f64)>,
    ) -> UnifiedShipDamageSnapshot {
        let state = crate::sp6_lifecycle::read_unified_ship_damage_state(
            ctx,
            snap,
            ship_id,
            type_id,
            fallback_maxes_hull_armor_shield,
        );
        UnifiedShipDamageSnapshot {
            max_shield: state.max_shield,
            shield_hp: state.shield_hp,
            shield_damage: state.shield_damage,
            max_armor: state.max_armor,
            armor_damage: state.armor_damage,
            max_hull: state.max_hull,
            hull_damage: state.hull_damage,
        }
    }

    fn execute_death_pipeline<'a>(
        &'a self,
        ctx: &'a ServerContext,
        req: DeathPipelineHookRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeathPipelineHookOutcome, String>> + Send + 'a>> {
        Box::pin(async move {
            let outcome = Box::pin(crate::combat::death_pipeline::execute_death_pipeline(
                ctx,
                req.sys_id,
                req.victim_char_id,
                req.victim_ship_id,
                req.attacker_char_id,
                req.victim_pos,
                req.rng_seed,
            ))
            .await?;
            Ok(DeathPipelineHookOutcome {
                wreck_item_id: outcome.wreck_item_id,
                killmail_id: outcome.killmail_id,
                ejected_capsule_id: outcome.ejected_capsule_id,
            })
        })
    }

    fn on_space_entity_destroyed<'a>(
        &'a self,
        ctx: &'a ServerContext,
        sys_id: u32,
        killer_char_id: Option<i64>,
        target_ball_id: i64,
        target_type_id: u32,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            crate::services::fw_gameplay::on_space_entity_destroyed(
                ctx,
                sys_id,
                killer_char_id,
                target_ball_id,
                target_type_id,
            )
            .await;
        })
    }

    fn spawn_npc_wreck_and_loot_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        solar_system_id: u32,
        owner_char_id: i64,
        pos: DVec3,
        now_unix: u64,
        wreck_type_id: u32,
        loot_entries: &[(u32, i32, bool)],
    ) -> i64 {
        crate::combat::npc_ai::spawn_npc_wreck_and_loot_in_snap(
            snap,
            solar_system_id,
            owner_char_id,
            pos,
            now_unix,
            wreck_type_id,
            loot_entries,
        )
    }

    fn finalize_tracked_npc_destruction<'a>(
        &'a self,
        ctx: &'a ServerContext,
        handle: &'a SystemHandle,
        sys_id: u32,
        npc_id: i64,
        killer_char_id: i64,
        now_unix: u64,
        victim_pos: DVec3,
    ) -> Pin<Box<dyn Future<Output = Option<Result<TrackedNpcDeathOutcome, String>>> + Send + 'a>>
    {
        Box::pin(async move {
            if !handle.view().npc_spawn_entity_ids.contains(&npc_id) {
                return None;
            }
            let (entity, cs_until) = handle
                .npc_spawns_remove_and_cooldown(npc_id, now_unix)
                .await?;
            let res = crate::combat::npc_ai::finalize_clone_soldier_cooldown_and_npc_death(
                ctx,
                sys_id,
                &entity,
                cs_until,
                killer_char_id,
                now_unix,
                crate::combat::npc_ai::NpcDestroyedOptions {
                    skip_death_hook_duplicates: true,
                    live_pos_override: Some(victim_pos),
                },
            )
            .map(|out| TrackedNpcDeathOutcome {
                bounty_isk: out.bounty_isk,
                wreck_id: out.wreck_id,
                wreck_type_id: out.wreck_type_id,
                wreck_pos: out.wreck_pos,
                killmail_id: out.killmail_id,
            });
            Some(res)
        })
    }

    fn record_solar_system_jump(&self, ctx: &ServerContext, char_id: i64, dest_sys_id: u32) {
        crate::services::map_service::record_solar_system_jump(ctx, char_id, dest_sys_id);
    }

    fn enter_space_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        ship_id: i64,
        solar_system_id: u32,
    ) -> u64 {
        crate::sp6_lifecycle::enter_space_in_snap(snap, ship_id, solar_system_id)
    }

    fn leave_space_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        ship_id: i64,
        cs: Option<&CombatState>,
        dest_in_space_system: Option<u32>,
        persist_position: Option<[f64; 3]>,
    ) -> u64 {
        crate::sp6_lifecycle::leave_space_in_snap(
            snap,
            ship_id,
            cs,
            dest_in_space_system,
            persist_position,
        )
    }

    fn abort_self_destruct_for_ship(&self, ctx: &ServerContext, ship_id: i64) -> bool {
        crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, ship_id)
    }

    fn abandon_drones_and_fighters_without_wake_sync(
        &self,
        ctx: &ServerContext,
        char_id: i64,
        ship_id: i64,
        sys_id: u32,
    ) {
        crate::sp6_lifecycle::abandon_drones_and_fighters_without_wake_sync(
            ctx, char_id, ship_id, sys_id,
        );
    }

    fn finish_deactivate_ship_modules_effects(
        &self,
        ctx: &ServerContext,
        char_id: i64,
        solar_system_id: Option<u32>,
        ship_id: i64,
        active_mods: Vec<i64>,
        cleared_overloads: bool,
        invalidate_cache: bool,
    ) {
        crate::services::space_navigation_advanced::finish_deactivate_ship_modules_effects(
            ctx,
            char_id,
            solar_system_id,
            ship_id,
            active_mods,
            cleared_overloads,
            invalidate_cache,
        );
    }
}

/// Registers the default `world-sim` [`WorldSimDomainHooks`] implementation on `sde` idempotently.
pub(crate) fn register_default_world_sim_domain_hooks(sde: &SdeRegistry) {
    register_world_sim_domain_hooks(sde, Arc::new(DefaultWorldSimDomainHooks));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn world_sim_domain_hooks_register_on_server_context_and_are_idempotent() {
        let bare_sde = eve_sde::SdeRegistry::with_canonical_seed();
        assert!(
            crate::domain::world_sim_hooks::try_world_sim_domain_hooks(&bare_sde).is_none(),
            "fresh SdeRegistry must start without WorldSimDomainHooks"
        );

        let ctx = ServerContext::new();
        let registered = crate::domain::world_sim_hooks::try_world_sim_domain_hooks(&ctx.sde)
            .expect("ServerContext::new() must register WorldSimDomainHooks");

        // Re-invoking registration must succeed idempotently while keeping the first instance.
        register_default_world_sim_domain_hooks(&ctx.sde);
        let after = crate::domain::world_sim_hooks::world_sim_domain_hooks(&ctx.sde);
        assert!(std::sync::Arc::ptr_eq(&registered, &after));
    }
}
