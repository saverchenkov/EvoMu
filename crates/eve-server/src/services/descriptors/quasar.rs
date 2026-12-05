//! `quasar` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::service_layer_bundle::{
    ContextGameplayEventHook, ContextLifecycleHook, ServiceGameplayEvent, ServiceLayerBundle,
};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};
use crate::router::ServerContext;

/// Compiled RPC modules owned by the `quasar` family.
pub const RPC_MODULES: &[CompiledRpcModule] = &[CompiledRpcModule {
    file: "quasar_gateway_helpers.rs",
    rpcs: crate::quasar_gateway::RPCS,
}];

/// RPC family descriptor for `quasar`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "quasar",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `quasar` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[];

/// Slash-command family descriptor for `quasar`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "quasar",
    commands: SLASH_COMMANDS,
};

fn handle_quasar_gameplay_event(ctx: &ServerContext, event: ServiceGameplayEvent<'_>) {
    match event {
        ServiceGameplayEvent::SignatureScanned {
            char_id,
            solar_system_id,
        } => {
            ctx.quasar_gateway
                .progression
                .career_goals
                .on_career_gameplay_event(
                    char_id as u32,
                    crate::services::quasar_career_goals::solar_system_career_event(
                        &ctx.sde,
                        "exploration",
                        solar_system_id,
                    ),
                    1,
                    &ctx.quasar_gateway,
                );
            ctx.quasar_gateway
                .progression
                .extra
                .on_campaign_gameplay_event(
                    char_id as u32,
                    crate::services::quasar_campaign_state::CampaignEvent {
                        method: "ScanSignature",
                        type_id: None,
                        solar_system_id: Some(solar_system_id),
                        faction_id: None,
                    },
                    1,
                    ctx.now_unix(),
                    &ctx.quasar_gateway,
                );
        }
        ServiceGameplayEvent::CombatSiteCompleted {
            char_id,
            solar_system_id,
            site_category,
        } => {
            crate::services::quasar_career_goals::record_combat_site_completion_in_system(
                &ctx.quasar_gateway,
                &ctx.sde,
                solar_system_id,
                char_id,
                site_category,
            );
        }
    }
}

/// Ordered `ServerContext` startup hooks owned by the `quasar` service layer.
pub const QUASAR_CONTEXT_STARTUP_HOOKS: &[ContextLifecycleHook] = &[ContextLifecycleHook {
    name: "quasar.install_macho_notify_sink",
    handler: crate::services::quasar_cosmetics_live::install_macho_notify_sink,
}];

/// Ordered runtime gameplay-event hooks owned by the `quasar` service layer.
pub const QUASAR_GAMEPLAY_EVENT_HOOKS: &[ContextGameplayEventHook] = &[ContextGameplayEventHook {
    name: "quasar.progression_gameplay_event",
    handler: handle_quasar_gameplay_event,
}];

/// Pre-extraction [`ServiceLayerBundle`] carrying `quasar` startup and progression gameplay-event
/// hooks (`#1682` Track 5c).
pub const fn quasar_lifecycle_bundle() -> ServiceLayerBundle {
    ServiceLayerBundle::new("quasar_lifecycle")
        .with_context_startup_hooks(QUASAR_CONTEXT_STARTUP_HOOKS)
        .with_gameplay_event_hooks(QUASAR_GAMEPLAY_EVENT_HOOKS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quasar_lifecycle_bundle_installs_notify_sink_and_gameplay_hooks() {
        let bundle = quasar_lifecycle_bundle();
        assert_eq!(bundle.name, "quasar_lifecycle");
        assert_eq!(
            bundle
                .context_startup_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["quasar.install_macho_notify_sink"]
        );
        assert_eq!(
            bundle
                .gameplay_event_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["quasar.progression_gameplay_event"]
        );

        let ctx = ServerContext::new();
        assert!(ctx
            .installed_service_layer_bundles()
            .contains(&"quasar_lifecycle"));
        assert!(ctx
            .quasar_gateway
            .macho_notify_sink
            .read()
            .unwrap()
            .is_some());

        // Verify `mark_signature_scanned` and `CombatSiteCompleted` advance Quasar career goals
        // and campaign objectives through the `quasar_lifecycle` gameplay-event hook.
        let char_id = 90_000_001_i64;
        let non_starter_sys = 30_000_142_u32;
        let now_s = ctx.now_unix();
        ctx.quasar_gateway
            .progression
            .extra
            .register_campaign(
                crate::services::quasar_campaign_state::CampaignRecord {
                    id: 99_501,
                    name: "ScanCampaignBundleTest".to_string(),
                    scheduled_start_unix: now_s.saturating_sub(10),
                    state: crate::services::quasar_campaign_state::CAMPAIGN_STATE_ACTIVE,
                    objectives: vec![99_502],
                    ..Default::default()
                },
                vec![crate::services::quasar_campaign_state::CampaignObjectiveRecord {
                    id: 99_502,
                    campaign_id: 99_501,
                    name: "ScanInJita".to_string(),
                    target_progress: 5,
                    committed_participants: vec![char_id as u32],
                    contribution_method: "ScanSignature".to_string(),
                    parameters: vec![crate::services::quasar_campaign_state::ObjectiveParameter {
                        key: "solar_system".to_string(),
                        values: vec![non_starter_sys.to_string()],
                    }],
                    state: crate::services::quasar_campaign_state::OBJECTIVE_STATE_ACTIVE,
                    ..Default::default()
                }],
                Vec::new(),
            )
            .expect("register ScanSignature campaign");

        assert!(ctx.mark_signature_scanned(char_id, non_starter_sys, 998_321));
        ctx.emit_service_layer_gameplay_event(ServiceGameplayEvent::CombatSiteCompleted {
            char_id,
            solar_system_id: non_starter_sys,
            site_category: "CombatAnomaly",
        });

        let goals = ctx
            .quasar_gateway
            .progression
            .career_goals
            .get_or_init_goals(char_id as u32);
        assert!(goals
            .iter()
            .any(|g| g.def.activity_kind == "exploration" && g.progress >= 1));
        assert!(goals
            .iter()
            .any(|g| g.def.goal_label == "EnforcerCompleteCombatSites5" && g.progress == 1));
        let camp_prog = ctx
            .quasar_gateway
            .progression
            .extra
            .campaign_objectives
            .read()
            .unwrap()
            .get(&99_502)
            .map(|o| o.current_progress);
        assert_eq!(camp_prog, Some(1));
    }
}
