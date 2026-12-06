//! `eve-server-social` — Extracted social domain service layer crate (`#1678`, `#1682`).
//!
//! Owns characters, skills, certificates, clones/implants, corporations, alliances, wars,
//! fleets, mail, mailing lists, bookmarks, chat/XMPP, and social GM/soak slash commands.
//! Wires all RPC tables, slash commands, startup seeds, teardown hooks, lifecycle hooks, and
//! gameplay-event hooks into [`eve_server::router::ServerContext`] via [`service_layer_bundle`].

#![forbid(unsafe_code)]
#![deny(clippy::large_futures)]

// Re-export `eve_server` top-level items while shadowing `services` with our local explicit
// `pub mod services` facade so moved modules keep `crate::services::…` paths collision-free.
#[allow(unused_imports)]
pub(crate) use eve_server::*;

pub mod services;

use crate::router::rpc_fault_policy::{
    quiet, RpcFaultPolicyRule, WARP_DESTINATION_GONE_CODES, WARP_DOCKING_APPROACH_CODES,
    WARP_IN_WARP_CODES, WARP_TOO_SHORT_CODES,
};
use crate::router::rpc_registry::CompiledRpcModule;
use crate::router::service_layer_bundle::ServiceLayerBundle;
use eve_proto::UserErrorKey;
use crate::router::startup_seeds::{
    needs_legacy_rec_ad_migration, StartupGlobalSeedAction, StartupGlobalSeedEntry,
};
use crate::router::teardown_registry::{
    TeardownHookHandler, TeardownHookId, TeardownHookRegistration,
};

/// Ordered global `ServerContext` startup seed entries owned by `eve-server-social`.
pub const SOCIAL_STARTUP_HOOKS: &[StartupGlobalSeedEntry] = &[
    StartupGlobalSeedEntry {
        name: "legacy_corp_recruitment_ads",
        action: StartupGlobalSeedAction::ConditionalMutSnapshot {
            needs_write: needs_legacy_rec_ad_migration,
            apply: services::fleet_social::fleet_social_corp_gov::ensure_corp_rec_ads_populated_in_snap,
        },
    },
    StartupGlobalSeedEntry {
        name: "social_extras_mailing_lists",
        action: StartupGlobalSeedAction::Context(
            services::fleet_social::fleet_social_persistence::ensure_social_extras_mailing_lists_seeded,
        ),
    },
];

/// Ordered per-character teardown slot registrations owned by `eve-server-social`.
pub const SOCIAL_TEARDOWN_REGISTRATIONS: &[TeardownHookRegistration] = &[
    TeardownHookRegistration {
        id: TeardownHookId::NotifyWatchlistPresence,
        handler: TeardownHookHandler::NotifyWatchlistPresence(
            services::character_skills::notify_watchlist_presence,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::FleetSocialOnCharacterLogout,
        handler: TeardownHookHandler::FleetSocialOnCharacterLogout(
            services::fleet_social::fleet_social_notify::on_character_logout,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::FleetSocialHandleCharacterDisconnect,
        handler: TeardownHookHandler::FleetSocialHandleCharacterDisconnect(
            services::fleet_social::fleet_social_notify::handle_character_disconnect,
        ),
    },
    TeardownHookRegistration {
        id: TeardownHookId::RevokeXmppAuthToken,
        handler: TeardownHookHandler::RevokeXmppAuthToken(
            services::fleet_social::revoke_xmpp_auth_token,
        ),
    },
];

/// Sorted list of handler-audited read-only `(service, method)` RPC pairs owned by `eve-server-social` (`65` entries).
pub const SOCIAL_READ_ONLY_RPCS: &[(&str, &str)] = &[
    ("accessGroupBookmarkMgr", "GetFolderInfo"),
    ("accessGroupBookmarkMgr", "SearchFoldersWithAdminAccess"),
    ("allianceRegistry", "GetAllianceBulletins"),
    ("allianceRegistry", "GetAllianceContacts"),
    ("allianceRegistry", "GetAllianceSovereigntyStructuresInfo"),
    ("allianceRegistry", "GetBillBalance"),
    ("allianceRegistry", "GetBills"),
    ("allianceRegistry", "GetBillsReceivable"),
    ("allianceRegistry", "GetBulletins"),
    ("allianceRegistry", "GetCapitalSystemInfo"),
    ("allianceRegistry", "GetLabels"),
    ("allianceRegistry", "GetPrimeTimeInfo"),
    ("allianceRegistry", "GetRankedAlliances"),
    ("bookmark", "GetFolders"),
    ("certificateMgr", "GetCertificateCategories"), // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
    ("certificateMgr", "GetCertificateClasses"), // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
    ("certificateMgr", "GetCertificatesByCharacter"), // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
    ("certificateMgr", "GetMyCertificates"), // rpc-lint: allow crucible legacy service certificateMgr in rpc_service_catalog.json
    ("charMgr", "GetAssetWorth"),
    ("charMgr", "GetCharacterDescription"),
    ("charMgr", "GetContactList"),
    ("charMgr", "GetContacts"),
    ("charMgr", "GetEmployementRecordAndCharacterTransfers"),
    ("charMgr", "GetLabels"),
    ("charMgr", "GetOwnerNote"),
    ("charMgr", "GetOwnerNoteLabels"),
    ("charMgr", "GetPrivateInfo"),
    ("charMgr", "GetPublicInfo3"),
    ("charMgr", "GetSettingsInfo"),
    ("charMgr", "ListStations"),
    ("charUnboundMgr", "GetValidRandomName"),
    ("charUnboundMgr", "ListStations"),
    ("charUnboundMgr", "ValidateNameEx"),
    ("corpRegistry", "GetEveOwners"),
    ("corpRegistry", "GetInfoWindowDataForChar"),
    ("corpRegistry", "GetMyApplications"),
    ("corpRegistry", "GetMyOldApplications"),
    ("corpRegistry", "GetRecentKills"),
    ("corpRegistry", "GetRecentLosses"),
    ("corpRegistry", "GetSuggestedAllianceShortNames"),
    ("corpRegistry", "GetSuggestedTickerNames"),
    ("corpmgr", "GetCorporationIDForCharacter"),
    ("corporationSvc", "GetEmployementRecordAndCharacterTransfers"),
    ("expertSystemMgr", "GetMyExpertSystems"),
    ("fleetMgr", "GetBroadcastFilter"), // rpc-lint: allow auditor acceptance text feat:fleet.broadcast-scope-and-filter
    ("fleetObjectHandler", "GetBroadcastFilter"), // rpc-lint: allow auditor acceptance text feat:fleet.broadcast-scope-and-filter
    ("fleetProxy", "GetAvailableFleetAds"),
    ("fleetProxy", "GetFleetAdsForChar"),
    ("fleetProxy", "GetMyFleetFinderAdvert"),
    ("home_station", "get_next_remote_change_time"),
    ("jumpCloneSvc", "GetCloneState"),
    ("jumpCloneSvc", "GetShipCloneState"),
    ("jumpCloneSvc", "GetStationCloneState"),
    ("jumpCloneSvc", "ValidateInstallJumpClone"),
    ("onlineStatus", "GetInitialState"),
    ("onlineStatus", "GetOnlineStatus"),
    ("paperDollServer", "GetMyPaperDollData"),
    ("paperDollServer", "GetPaperDollData"),
    ("paperDollServer", "GetPaperDollDataBatch"),
    ("paperDollServer", "GetPaperDollPortraitDataFor"),
    ("skillMgr2", "GetImplants"),
    ("skillMgr2", "GetRespecInfo"),
    ("skillMgr2", "GetSkillHistory"),
    ("standingMgr", "GetCharStandings"),
    ("standingMgr", "GetStandingTransactions"),
];

/// Declarative RPC fault-policy rules owned by `eve-server-social` (`#1195`).
pub const SOCIAL_FAULT_POLICY_RULES: &[RpcFaultPolicyRule] = &[
    quiet("fleetMgr", "WarpToMember", WARP_IN_WARP_CODES, UserErrorKey::ShipInWarp),
    quiet("fleetMgr", "WarpToMember", WARP_DOCKING_APPROACH_CODES, UserErrorKey::DockingApproach),
    quiet("fleetMgr", "WarpToMember", WARP_TOO_SHORT_CODES, UserErrorKey::WarpTooShort),
    quiet("fleetMgr", "WarpToMember", WARP_DESTINATION_GONE_CODES, UserErrorKey::WarpDestinationGone),
    quiet("fleetObjectHandler", "WarpToMember", WARP_IN_WARP_CODES, UserErrorKey::ShipInWarp),
    quiet("fleetObjectHandler", "WarpToMember", WARP_DOCKING_APPROACH_CODES, UserErrorKey::DockingApproach),
    quiet("fleetObjectHandler", "WarpToMember", WARP_TOO_SHORT_CODES, UserErrorKey::WarpTooShort),
    quiet("fleetObjectHandler", "WarpToMember", WARP_DESTINATION_GONE_CODES, UserErrorKey::WarpDestinationGone),
];

/// Returns all compiled RPC modules owned by `eve-server-social`.
pub const fn compiled_rpc_modules() -> &'static [CompiledRpcModule] {
    services::descriptors::social::RPC_MODULES
}

/// Complete [`ServiceLayerBundle`] wiring the extracted `social` service layer into a
/// [`ServerContext`].
pub const fn service_layer_bundle() -> ServiceLayerBundle {
    ServiceLayerBundle::new("social")
        .with_rpc_descriptors(&[services::descriptors::social::RPC_DESCRIPTOR])
        .with_read_only_rpcs(SOCIAL_READ_ONLY_RPCS)
        .with_fault_policy_rules(SOCIAL_FAULT_POLICY_RULES)
        .with_slash_descriptors(&[services::descriptors::social::SLASH_DESCRIPTOR])
        .with_startup_hooks(SOCIAL_STARTUP_HOOKS)
        .with_teardown_registrations(SOCIAL_TEARDOWN_REGISTRATIONS)
        .with_context_startup_hooks(services::descriptors::social::SOCIAL_CONTEXT_STARTUP_HOOKS)
        .with_downtime_hooks(services::descriptors::social::SOCIAL_DOWNTIME_HOOKS)
        .with_periodic_tick_hooks(services::descriptors::social::SOCIAL_PERIODIC_TICK_HOOKS)
        .with_gameplay_event_hooks(services::descriptors::social::SOCIAL_GAMEPLAY_EVENT_HOOKS)
}

#[cfg(test)]
#[path = "social_test_helpers_tests.rs"]
pub mod test_helpers;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root two levels above crates/eve-server-social")
            .to_path_buf()
    }

    #[test]
    fn compiled_rpc_module_files_match_disk_and_have_non_empty_entries() {
        let root = workspace_root();
        let services_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/services");
        let mut registered_files = BTreeSet::new();

        for module in compiled_rpc_modules() {
            assert!(
                registered_files.insert(module.file),
                "duplicate module path in eve-server-social RPC_MODULES: {}",
                module.file
            );
            assert!(
                !module.rpcs.is_empty(),
                "social module {} must export at least one RPCS entry",
                module.file
            );
            let full = root.join(module.file);
            assert!(
                full.is_file(),
                "compiled social RPC module missing on disk: {}",
                full.display()
            );
        }

        // Guard against orphan service files in `crates/eve-server-social/src/services/` declaring
        // `const RPCS` without being included in `descriptors::social::RPC_MODULES`.
        for entry in std::fs::read_dir(&services_dir).expect("read eve-server-social src/services") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("utf-8 file name");
            if file_name == "mod.rs"
                || file_name.ends_with("_tests.rs")
                || file_name.ends_with("_unit_tests.rs")
                || file_name.ends_with("_edges_tests.rs")
            {
                continue;
            }
            let raw = std::fs::read_to_string(&path).expect("read social service source");
            if raw.contains("const RPCS: &[RpcEntry]") {
                let rel_key = format!("crates/eve-server-social/src/services/{file_name}");
                assert!(
                    registered_files.contains(rel_key.as_str()),
                    "unregistered RPCS module in eve-server-social: {rel_key}"
                );
            }
        }
    }

    #[test]
    fn social_read_only_rpcs_are_sorted_unique_and_registered_as_read_on_bundle_context() {
        for pair in SOCIAL_READ_ONLY_RPCS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "SOCIAL_READ_ONLY_RPCS must be strictly sorted and unique; found {:?} before {:?}",
                pair[0],
                pair[1]
            );
        }
        let ctx = crate::test_helpers::test_ctx();
        let reg = &ctx.rpc_registry;
        for &(svc, meth) in SOCIAL_READ_ONLY_RPCS {
            let entry = reg
                .lookup(svc, meth)
                .unwrap_or_else(|| panic!("missing social read-only entry for {svc}.{meth}"));
            assert_eq!(
                entry.access,
                crate::router::rpc_registry::RpcAccess::Read,
                "expected Read access for {svc}.{meth}"
            );
        }
        assert!(reg.validate_fault_policy_table(SOCIAL_FAULT_POLICY_RULES).is_ok());
    }

    #[tokio::test]
    async fn social_bundle_help_slash_lists_additional_bundle_commands() {
        use crate::router::slash_registry::{
            dispatch_slash_command_async, SlashCommandEntry, SlashFamilyDescriptor, SlashHandler,
            SlashInvocation, ROLE_GM,
        };
        use eve_proto::{BridgeRpcError, PyRep};

        fn extra_bundle_ping(
            _ctx: &crate::router::ServerContext,
            _session: &eve_machonet::SessionState,
            inv: &SlashInvocation<'_>,
        ) -> Result<PyRep, BridgeRpcError> {
            Ok(PyRep::String(format!("extra_bundle:{}", inv.rest)))
        }

        static EXTRA_SLASH: &[SlashCommandEntry] = &[SlashCommandEntry {
            name: "socialbundleping",
            aliases: &["sbping"],
            min_role: ROLE_GM,
            advertised: true,
            case_insensitive: true,
            usage: "/socialbundleping [arg]",
            description: "social bundle help test",
            detailed_usage: Some("Usage: /socialbundleping [arg] - social bundle help test"),
            handler: SlashHandler::Sync(extra_bundle_ping),
        }];
        static EXTRA_DESC: &[SlashFamilyDescriptor] = &[SlashFamilyDescriptor {
            family: "social_extra_bundle_test",
            commands: EXTRA_SLASH,
        }];

        let ctx = crate::test_helpers::test_ctx().with_service_layer_bundle(
            ServiceLayerBundle::new("social_extra_help_test").with_slash_descriptors(EXTRA_DESC),
        );
        let mut session = crate::test_helpers::auth_session(1, 90_000_001, 1_000_009, 30_000_142);
        session.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;

        let direct = dispatch_slash_command_async(
            &ctx,
            &mut session,
            "slash",
            &[PyRep::String("/sbping hi".to_string())],
        )
        .await
        .expect("extra bundle slash command");
        assert_eq!(direct, PyRep::String("extra_bundle:hi".to_string()));

        let help_all = dispatch_slash_command_async(
            &ctx,
            &mut session,
            "slash",
            &[PyRep::String("/help".to_string())],
        )
        .await
        .expect("/help lists bundle commands");
        let PyRep::String(help_str) = help_all else {
            panic!("expected string /help output, got {help_all:?}");
        };
        assert!(
            help_str.contains("/socialbundleping"),
            "/help output must include later bundle commands: {help_str}"
        );

        let help_topic = dispatch_slash_command_async(
            &ctx,
            &mut session,
            "slash",
            &[PyRep::String("/help socialbundleping".to_string())],
        )
        .await
        .expect("/help socialbundleping succeeds");
        assert_eq!(
            help_topic,
            PyRep::String("Usage: /socialbundleping [arg] - social bundle help test".to_string())
        );
    }

    #[tokio::test]
    async fn social_startup_hooks_preserve_restart_state_and_reads_never_lazy_seed() {
        use crate::router::startup_seeds::StartupGlobalSeedRegistry;
        use eve_db::MailingListRecord;
        use eve_proto::PyRep;

        let hook_names: Vec<&str> = StartupGlobalSeedRegistry::from_entries(SOCIAL_STARTUP_HOOKS)
            .entries()
            .iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(
            hook_names,
            vec!["legacy_corp_recruitment_ads", "social_extras_mailing_lists"]
        );

        let ctx = crate::test_helpers::test_ctx();
        let custom_corp_id = 9_800_123_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.fleet_and_social_ops.corp_recruitment_ads.clear();
            snap.corp_governance
                .entry(custom_corp_id)
                .or_default()
                .recruitment_ads
                .push((
                    4242,
                    "Legacy Startup Ad".into(),
                    "Migrated once".into(),
                    1,
                    90_000_001,
                ));
            snap.mailing_lists.insert(
                7_100_001,
                MailingListRecord {
                    list_id: 7_100_001,
                    name: "Startup Synced List".into(),
                    owner_id: 90_000_001,
                    ..Default::default()
                },
            );
        });

        let ctx_restarted = crate::router::ServerContext::with_sde_and_repository(
            std::sync::Arc::clone(&ctx.sde),
            std::sync::Arc::clone(&ctx.db),
        )
        .with_service_layer_bundle(crate::service_layer_bundle());

        ctx_restarted.db.with_snapshot(|snap| {
            assert_eq!(snap.fleet_and_social_ops.corp_recruitment_ads.len(), 1);
            assert_eq!(snap.fleet_and_social_ops.corp_recruitment_ads[0].ad_id, 4242);
            assert_eq!(
                snap.fleet_and_social_ops.corp_recruitment_ads[0].corp_id,
                custom_corp_id
            );
        });
        assert!(ctx_restarted
            .social_extras()
            .lock()
            .unwrap()
            .mailing_lists
            .contains_key(&7_100_001));

        let mut sess = crate::test_helpers::auth_session(1, 90_000_001, 1_000_009, 30_000_142);
        let kw = std::collections::HashMap::new();
        let commits_before = ctx_restarted.db.tx_commit_count();
        let epoch_before = ctx_restarted.db.state_epoch();

        assert!(ctx_restarted
            .dispatch_rpc(
                &mut sess,
                "corpRecProxy",
                None,
                "GetRecruitmentAdsByCorpID",
                &[PyRep::Integer(1_000_009)],
                &kw,
                None,
            )
            .await
            .is_ok());
        assert!(ctx_restarted
            .dispatch_rpc(&mut sess, "mailMgr", None, "GetMailHeaders", &[], &kw, None)
            .await
            .is_ok());
        assert!(ctx_restarted
            .dispatch_rpc(&mut sess, "mailMgr", None, "SyncMail", &[], &kw, None)
            .await
            .is_ok());
        assert!(ctx_restarted
            .dispatch_rpc(
                &mut sess,
                "mailingListsMgr",
                None,
                "GetJoinedLists",
                &[],
                &kw,
                None,
            )
            .await
            .is_ok());
        assert_eq!(ctx_restarted.db.tx_commit_count(), commits_before);
        assert_eq!(ctx_restarted.db.state_epoch(), epoch_before);
    }

    #[tokio::test]
    async fn social_tick_and_startup_fleet_cleanup_hooks_execute_through_bundle() {
        use eve_db::{FleetMemberRecord, FleetRecord, FleetRole, VirtualServerClock};
        use eve_proto::PyRep;

        let ctx = crate::test_helpers::test_ctx();
        let base_now = 1_800_000_000_u64;
        let clock = std::sync::Arc::new(VirtualServerClock::with_fixed_base(base_now));
        ctx.set_clock(clock);

        let char_id = 90_000_001_i64;
        let guest_char = 90_000_002_i64;
        let fleet_id = 8_880_011_i64;
        let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
        let now_ft = ctx.now_blueos_filetime_ticks();

        let ship_id = 100_000_777_i64;
        let sys_id = 30_000_142_u32;
        ctx.db
            .acquire_online_lock(1, 501, Some(char_id), true, base_now)
            .unwrap();
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        sys_h
            .spawn_ball(eve_destiny::Ball {
                id: ship_id,
                type_id: 587,
                position: glam::DVec3::ZERO,
                velocity: glam::DVec3::ZERO,
                max_velocity: 123.0,
                inertia: 2.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            })
            .await
            .unwrap();
        let _ = sys_h
            .set_combat_state(
                ship_id,
                eve_destiny::CombatState {
                    shield_hp: 1.0,
                    max_shield_hp: 1.0,
                    armor_hp: 1.0,
                    max_armor_hp: 1.0,
                    structure_hp: 1.0,
                    max_structure_hp: 1.0,
                    capacitor: 1.0,
                    max_capacitor: 1.0,
                    ..Default::default()
                },
            )
            .await;

        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.station_id = None;
                ch.structure_id = None;
                ch.solar_system_id = sys_id;
                ch.active_ship_id = ship_id;
            }
            snap.items.insert(
                ship_id,
                crate::test_helpers::make_fighter_item(
                    ship_id,
                    587,
                    char_id,
                    i64::from(sys_id),
                    eve_db::InventoryFlag::None,
                    1,
                ),
            );
            snap.node_graph_state
                .expert_systems
                .entry(char_id)
                .or_default()
                .insert(
                    1001,
                    eve_db::service_domains::ExpertSystemRecord {
                        type_id: 1001,
                        inserted_at_ft: now_ft - 10_000_000,
                        expires_at_ft: now_ft,
                        skills_granted: [(3300, 3)].into_iter().collect(),
                    },
                );
            let gov = snap.corp_governance.entry(corp_id).or_default();
            gov.friendly_fire_legal = false;
            gov.pending_friendly_fire = Some((true, base_now + 1));
        });
        let _ = ctx.drain_notifications_for_char(char_id);
        let expected = ctx.build_ship_combat_state(char_id, ship_id, 587);
        assert_eq!(ctx.tick_wall_second(), 1);

        let notifs = ctx.drain_notifications_for_char(char_id);
        assert!(notifs.iter().any(|n| n.event == "OnExpertSystemsUpdated"));
        assert!(notifs.iter().any(|n| n.event == "OnServerSkillsChanged"));
        let (_, ball) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        let exp_vel = expected.base_max_velocity.expect("base_max_velocity");
        assert!((ball.max_velocity - exp_vel).abs() < 1e-3);
        let cs = sys_h
            .test_with_ballpark_async(move |bp| bp.combat_states.get(&ship_id).cloned().unwrap())
            .await;
        assert!((cs.max_shield_hp - expected.max_shield_hp).abs() < 1e-3);
        ctx.db.with_snapshot(|snap| {
            assert!(snap
                .node_graph_state
                .expert_systems
                .get(&char_id)
                .map_or(true, |m| m.is_empty()));
            assert!(snap.corp_governance[&corp_id].friendly_fire_legal);
            assert!(snap.corp_governance[&corp_id].pending_friendly_fire.is_none());
        });

        // Persisted fleets dissolve automatically when restarted context installs social bundle.
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&char_id).unwrap().fleet_id = Some(fleet_id);
            snap.characters.get_mut(&guest_char).unwrap().fleet_id = Some(fleet_id);
            let mut fl = FleetRecord {
                fleet_id,
                boss_id: char_id,
                ..Default::default()
            };
            fl.member_details.insert(
                guest_char,
                FleetMemberRecord {
                    character_id: guest_char,
                    role: FleetRole::SquadMember,
                    ..Default::default()
                },
            );
            snap.fleets.insert(fleet_id, fl);
        });
        let guest_sess = crate::test_helpers::auth_session(2, guest_char, corp_id, 30_000_142);
        let flt_bid = ctx
            .bind_verified_sub_object(&guest_sess, "fleetObjectHandler", fleet_id)
            .expect("fleetObjectHandler binding succeeds while fleet is active");

        let restarted = crate::router::ServerContext::with_sde_and_repository(
            std::sync::Arc::clone(&ctx.sde),
            std::sync::Arc::clone(&ctx.db),
        )
        .with_service_layer_bundle(crate::service_layer_bundle());
        restarted.db.with_snapshot(|snap| {
            assert!(!snap.fleets.contains_key(&fleet_id));
            assert_eq!(snap.characters[&char_id].fleet_id, None);
            assert_eq!(snap.characters[&guest_char].fleet_id, None);
        });
        assert!(restarted.verify_bound_object(&guest_sess, flt_bid).is_err());

        // Login + SelectCharacterID + gameplay beyonce.GetFormations succeeds cleanly on freshly created character.
        let census_ctx = crate::test_helpers::test_ctx();
        let census_uid = census_ctx.db.provision_player_account("social_census_u", "pw");
        let created = census_ctx
            .db
            .create_character(census_uid, "Social Census Pilot", 1, 1, 11, 17, &census_ctx.sde)
            .expect("create clean character");
        let mut csess = eve_machonet::SessionState::new(34);
        let kw = std::collections::HashMap::new();
        assert!(census_ctx
            .dispatch_rpc(
                &mut csess,
                "authentication",
                None,
                "Login",
                &[PyRep::String("social_census_u".into()), PyRep::String("pw".into())],
                &kw,
                None,
            )
            .await
            .is_ok());
        assert!(census_ctx
            .dispatch_rpc(
                &mut csess,
                "charUnboundMgr",
                None,
                "SelectCharacterID",
                &[PyRep::Integer(created.character_id)],
                &kw,
                None,
            )
            .await
            .is_ok());
        assert!(census_ctx
            .dispatch_rpc(&mut csess, "beyonce", None, "GetFormations", &[], &kw, None)
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn social_and_combined_rpc_registry_allowlist_catalog_and_caller_classes() {
        use crate::router::rpc_registry::{RpcCallerClass, RpcRegistry};
        use eve_proto::PyRep;

        let ctx = crate::test_helpers::test_ctx();
        let registry = &ctx.rpc_registry;
        let social_reg = RpcRegistry::from_descriptors(&[services::descriptors::social::RPC_DESCRIPTOR]);

        assert_eq!(services::descriptors::social::RPC_MODULES.len(), 26);
        assert_eq!(social_reg.all_entries().len(), 671);
        assert_eq!(registry.all_entries().len(), 1962);

        let unique_pairs: BTreeSet<(&str, &str)> = registry
            .all_entries()
            .iter()
            .map(|e| (e.service, e.method))
            .collect();
        assert_eq!(unique_pairs.len(), registry.all_entries().len());

        // Track 2B/2C/2D/2E extracted social module counts
        let social_files: std::collections::HashSet<&str> = services::descriptors::social::RPC_MODULES
            .iter()
            .map(|m| m.file)
            .collect();
        for (rel_file, expected_len) in [
            ("crates/eve-server-social/src/services/fleet_social_access_group_bookmarks.rs", 17usize),
            ("crates/eve-server-social/src/services/fleet_social_finder_tactical.rs", 33),
            ("crates/eve-server-social/src/services/fleet_social_bookmarks.rs", 19),
            ("crates/eve-server-social/src/services/character_skill_ops.rs", 5),
            ("crates/eve-server-social/src/services/corp_registry_ops.rs", 10),
            ("crates/eve-server-social/src/services/character_clones_implants.rs", 23),
            ("crates/eve-server-social/src/services/character_skills_helpers.rs", 18),
            ("crates/eve-server-social/src/services/character_contacts.rs", 41),
            ("crates/eve-server-social/src/services/fleet_social_fleet_ops.rs", 47),
            ("crates/eve-server-social/src/services/fleet_social_fleets.rs", 25),
            ("crates/eve-server-social/src/services/fleet_social_chat_auth_ops.rs", 6),
            ("crates/eve-server-social/src/services/fleet_social_mail.rs", 42),
            ("crates/eve-server-social/src/services/mailing_lists_ops.rs", 27),
            ("crates/eve-server-social/src/services/social_corp_fleet.rs", 58),
            ("crates/eve-server-social/src/services/social_wars.rs", 62),
            ("crates/eve-server-social/src/services/fleet_social_corp_gov.rs", 55),
            ("crates/eve-server-social/src/services/fleet_social_corp_tail_dispatch.rs", 23),
            ("crates/eve-server-social/src/services/fleet_social.rs", 14),
            ("crates/eve-server-social/src/services/fleet_social_chat.rs", 46),
            ("crates/eve-server-social/src/services/character_lifecycle.rs", 16),
            ("crates/eve-server-social/src/services/character_skills.rs", 15),
            ("crates/eve-server-social/src/services/character_gm_tools.rs", 7),
            ("crates/eve-server-social/src/services/fleet_social_corps.rs", 47),
        ] {
            assert!(social_files.contains(rel_file), "missing social module {rel_file}");
            let m = services::descriptors::social::RPC_MODULES
                .iter()
                .find(|m| m.file == rel_file)
                .unwrap();
            assert_eq!(m.rpcs.len(), expected_len, "unexpected RPC count for {rel_file}");
        }

        // Combined caller-class invariants (11 / 95 / 8 / 7 / 27 across 1962 RPCs)
        let count_class = |target: RpcCallerClass| -> usize {
            registry.all_entries().iter().filter(|e| e.caller == target).count()
        };
        assert_eq!(count_class(RpcCallerClass::PreAuth), 11);
        assert_eq!(count_class(RpcCallerClass::Account), 95);
        assert_eq!(count_class(RpcCallerClass::SeniorGm), 8);
        assert_eq!(count_class(RpcCallerClass::Qa), 7);
        assert_eq!(count_class(RpcCallerClass::Gm), 27);
        assert_eq!(registry.lookup("charUnboundMgr", "SelectCharacterID").unwrap().caller, RpcCallerClass::Account);
        assert_eq!(registry.lookup("charUnboundMgr", "ListStations").unwrap().caller, RpcCallerClass::Character);
        assert_eq!(registry.lookup("publicQaToolsServer", "SlashCmd").unwrap().caller, RpcCallerClass::Qa);
        assert_eq!(registry.lookup("slash", "SlashCmd").unwrap().caller, RpcCallerClass::Gm);
        assert_eq!(registry.lookup("warRegistry", "GMJoinDefender").unwrap().caller, RpcCallerClass::SeniorGm);
        assert_eq!(registry.lookup("charUnboundMgr", "GetQAStarterSystemIDs").unwrap().caller, RpcCallerClass::SeniorGm);

        // Zero non-binding gaps between combined registry (core + social) and rpc_negative_matrix_allowlist.json
        let root = workspace_root();
        let allowlist_raw = std::fs::read_to_string(
            root.join("crates/eve-testkit/ratchets/rpc_negative_matrix_allowlist.json"),
        )
        .expect("read allowlist json");
        let allowlist_val: serde_json::Value = serde_json::from_str(&allowlist_raw).unwrap();
        let allowlist_obj = allowlist_val["rpcs"].as_object().unwrap();
        let compiled_keys: BTreeSet<String> = registry
            .all_entries()
            .iter()
            .map(|e| format!("{}.{}", e.service, e.method))
            .collect();
        let allowlist_keys: BTreeSet<String> = allowlist_obj.keys().cloned().collect();
        let missing_allowlist: Vec<String> = compiled_keys.difference(&allowlist_keys).cloned().collect();
        assert!(missing_allowlist.is_empty(), "compiled missing allowlist: {missing_allowlist:?}");
        let mut binding_only = 0usize;
        let mut non_binding_gaps = Vec::new();
        for key in allowlist_keys.difference(&compiled_keys) {
            if key.ends_with(".MachoBindObject") || key.ends_with(".MachoResolveObject") {
                binding_only += 1;
            } else {
                non_binding_gaps.push(key.clone());
            }
        }
        assert!(non_binding_gaps.is_empty(), "non-binding allowlist gaps: {non_binding_gaps:?}");
        assert_eq!(binding_only, 72);

        // Verify combined registry covers all active cataloged services
        let catalog_raw = std::fs::read_to_string(root.join("docs/index/rpc_service_catalog.json"))
            .expect("read rpc_service_catalog.json");
        let catalog_val: serde_json::Value = serde_json::from_str(&catalog_raw).unwrap();
        let catalog_map = catalog_val.as_object().unwrap();
        let registered_services: BTreeSet<&str> = registry.all_entries().iter().map(|e| e.service).collect();
        let bindable: BTreeSet<&str> = crate::router::binding_auth::BINDABLE_SERVICES.iter().copied().collect();
        let exempt_unimpl: BTreeSet<&str> = [
            "abyssal_content_manager",
            "inventoryAssetHoldingMgr",
            "missionMgr",
            "planetBaseBroker",
        ]
        .into_iter()
        .collect();
        let missing_active: Vec<&str> = catalog_map
            .iter()
            .filter(|(_, meta)| {
                meta.get("surface_category")
                    .and_then(|v| v.as_str())
                    .unwrap_or("v24_active")
                    != "crucible_legacy_only"
            })
            .map(|(svc, _)| svc.as_str())
            .filter(|svc| {
                !registered_services.contains(svc)
                    && !bindable.contains(svc)
                    && !exempt_unimpl.contains(svc)
            })
            .collect();
        assert!(missing_active.is_empty(), "missing active catalog services: {missing_active:?}");

        // account_services does not shadow character_lifecycle RPCs & guards locked/deleting chars
        let char_lifecycle_rpcs = crate::services::character_lifecycle::RPCS;
        let account_services_rpcs = crate::DEFAULT_COMPILED_RPC_MODULES
            .iter()
            .find(|m| m.file == "services/account_services.rs")
            .expect("account_services.rs in eve-server")
            .rpcs;
        for entry in char_lifecycle_rpcs {
            assert!(registry.lookup(entry.service, entry.method).is_some());
            assert!(
                !account_services_rpcs
                    .iter()
                    .any(|acc| acc.service == entry.service && acc.method == entry.method),
                "account_services must not shadow {}.{}",
                entry.service,
                entry.method
            );
        }

        let kw = std::collections::HashMap::new();
        let mut unauth_sess = eve_machonet::SessionState::new(98_510);
        let unauth_err = ctx
            .dispatch_rpc(&mut unauth_sess, "charUnboundMgr", None, "GetNumCharacters", &[], &kw, None)
            .await
            .expect_err("unauthenticated GetNumCharacters fails");
        assert_eq!(unauth_err.code, "Unauthorized");

        let mut auth_sess = eve_machonet::SessionState::new(98_511);
        auth_sess.user_id = Some(98_511);
        auth_sess.character_id = Some(90_000_001);
        let base_char = ctx.db.with_snapshot(|snap| snap.characters[&90_000_001].clone());
        let (locked_cid, deleting_cid, third_cid) = (98_511_001_i64, 98_511_002_i64, 98_511_003_i64);
        ctx.db.with_mut_snapshot(|snap| {
            for cid in [locked_cid, deleting_cid, third_cid] {
                let mut ch = base_char.clone();
                ch.character_id = cid;
                ch.user_id = 98_511;
                snap.characters.insert(cid, ch);
            }
            snap.cluster_and_runtime.character_locks.insert(locked_cid, "gm_lock".into());
        });
        assert!(ctx
            .dispatch_rpc(
                &mut auth_sess,
                "charUnboundMgr",
                None,
                "PrepareCharacterForDelete",
                &[PyRep::Integer(deleting_cid)],
                &kw,
                None,
            )
            .await
            .is_ok());
        assert_eq!(
            ctx.dispatch_rpc(
                &mut auth_sess,
                "charUnboundMgr",
                None,
                "CreateCharacterWithDoll",
                &[PyRep::String("ValidPilot".into())],
                &kw,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "MaxCharacterSlotsReached"
        );
        assert_eq!(
            ctx.dispatch_rpc(
                &mut auth_sess,
                "charUnboundMgr",
                None,
                "SelectCharacterID",
                &[PyRep::Integer(locked_cid)],
                &kw,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "CharacterLocked"
        );

        // Live dispatch of extracted social Track 2B/2C/2D/2E/2G RPCs & hooks
        let mut sess = crate::test_helpers::auth_session(1, 90_000_001, 98_000_001, 30_000_142);
        sess.station_id = Some(60_003_760);
        sess.role = crate::router::ServerContext::ROLE_GM_CANONICAL_MASK | eve_machonet::service_roles::ROLE_QA;
        assert!(!matches!(
            ctx.dispatch_rpc(&mut sess, "characterEnergyMgr", None, "GetMyEnergyState", &[], &kw, None).await.unwrap(),
            PyRep::None
        ));
        assert!(ctx.dispatch_rpc(&mut sess, "skillMgr2", None, "GetSkillChangesForISIS", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "corpRegistry", None, "GetSuggestedTickerNames", &[PyRep::String("Alpha Beta".into())], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "charMgr", None, "SaveCharacterSetting", &[PyRep::String("s_t2d".into()), PyRep::Integer(1)], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "charMgr", None, "GetSettingsInfo", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "charMgr", None, "DeleteCharacterSetting", &[PyRep::String("s_t2d".into())], &kw, None).await.is_ok());
        assert!(matches!(ctx.dispatch_rpc(&mut sess, "mailMgr", None, "GetLabels", &[], &kw, None).await, Ok(PyRep::Dict(_))));
        assert!(matches!(ctx.dispatch_rpc(&mut sess, "mailingListsMgr", None, "GetJoinedLists", &[], &kw, None).await, Ok(PyRep::Dict(_))));
        ctx.social_extras().lock().unwrap().blocked.entry(90_000_002).or_default().insert(90_000_001);
        assert_eq!(
            ctx.dispatch_rpc(
                &mut sess,
                "mailMgr",
                None,
                "SendMail",
                &[PyRep::List(vec![PyRep::Integer(90_000_002)]), PyRep::String("Blocked".into()), PyRep::String("Body".into())],
                &kw,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "ContactBlocked"
        );
        assert!(ctx.dispatch_rpc(&mut sess, "officeManager", None, "GetEmptyOfficeCount", &[PyRep::Integer(60_003_760)], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "fleetSvc", None, "InitFleet", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "warRegistry", None, "GetWars", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "corpRecProxy", None, "GetRecruitmentAdsByCorpID", &[PyRep::Integer(98_000_001)], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "corpmgr", None, "GetDivisionNames", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "LSC", None, "GetChannels", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "charMgr", None, "GetCharacterCreationDate", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "GetNumCharacters", &[], &kw, None).await.is_ok());
        assert!(matches!(ctx.dispatch_rpc(&mut sess, "skillMgr2", None, "GetSkills", &[], &kw, None).await.unwrap(), PyRep::Dict(_)));
        assert!(matches!(ctx.dispatch_rpc(&mut sess, "skillMgr2", None, "GetSkills", &[], &kw, Some("machoNet:26000")).await.unwrap(), PyRep::Dict(_)));
        assert!(matches!(ctx.dispatch_rpc(&mut sess, "corpmgr", None, "getwalletdivisions", &[PyRep::Integer(98_000_001)], &kw, None).await.unwrap(), PyRep::Rowset { .. }));
        assert!(ctx.dispatch_rpc(&mut sess, "skillMgr2", None, "GetRespecInfo", &[], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "jumpCloneSvc", None, "GetShipCloneState", &[], &kw, None).await.is_ok());
        assert!(registry.lookup("charUnboundMgr", "CreateCharacterWithDoll").is_some());
        assert!(registry.lookup("skillMgr2", "AbortTraining").is_some());
        assert!(registry.lookup("corpmgr", "allianceID").is_some());
        assert!(registry.lookup("corpRegistry", "UpdateLogo").is_some());
        assert!(ctx.dispatch_rpc(&mut sess, "publicQaToolsServer", None, "SlashCmd", &[PyRep::String("/whoami".into())], &kw, None).await.is_ok());
        assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/help".into())], &kw, None).await.is_ok());

        for (svc, meth) in [
            ("characterEnergyMgr", "UnregisteredEnergyMethod"), // rpc-lint: allow negative dispatch test fixture
            ("expertSystemMgr", "UnregisteredExpertMethod"), // rpc-lint: allow negative dispatch test fixture
            ("node_graph", "unregistered_graph_method"), // rpc-lint: allow negative dispatch test fixture
            ("certificateMgr", "UnregisteredCertMethod"), // rpc-lint: allow negative dispatch test fixture
            ("fleetProxy", "UnregisteredFleetProxyMethod"), // rpc-lint: allow negative dispatch test fixture
            ("corporationSvc", "UnregisteredCorpSvcMethod"), // rpc-lint: allow negative dispatch test fixture
        ] {
            assert_eq!(
                ctx.dispatch_rpc(&mut sess, svc, None, meth, &[], &kw, None)
                    .await
                    .unwrap_err()
                    .code,
                "UnimplementedRPC"
            );
        }

        // Abyssal guard on XmppChatMgr.AddCharacterToChannel + SelectCharacterID lifecycle hooks + beyonce.GetFormations bootstrap
        ctx.mark_space_ballpark_bootstrapped(sess.session_id, 90_000_001, 30_000_142);
        assert!(ctx.mark_brain_primed_for_session(sess.session_id, 90_000_001));
        assert!(ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &kw, None).await.is_ok());
        assert!(!ctx.is_space_ballpark_bootstrapped(sess.session_id, 90_000_001, 30_000_142));
        assert!(ctx.mark_brain_primed_for_session(sess.session_id, 90_000_001));

        ctx.db.with_mut_snapshot(|snap| {
            let ch = snap.characters.get_mut(&90_000_001).unwrap();
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = 32_000_001;
        });
        sess.station_id = None;
        sess.solar_system_id = Some(32_000_001);
        assert_eq!(
            ctx.dispatch_rpc(
                &mut sess,
                "XmppChatMgr",
                None,
                "AddCharacterToChannel",
                &[PyRep::String("solarsystemid2:32000001".into())],
                &kw,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "LocalChannelDisabledInAbyssalSpace"
        );
        assert_eq!(
            ctx.dispatch_rpc(
                &mut sess,
                "LSC",
                None,
                "JoinChannel",
                &[PyRep::String("solarsystemid2:32000001".into())],
                &kw,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "LocalChannelDisabledInAbyssalSpace"
        );

        let ship_id = ctx.db.with_mut_snapshot(|snap| {
            let ch = snap.characters.get_mut(&90_000_001).unwrap();
            ch.solar_system_id = 30_000_142;
            let sid = ch.active_ship_id;
            if let Some(ship) = snap.items.get_mut(&sid) {
                ship.location_id = 30_000_142;
            }
            sid
        });
        sess.solar_system_id = Some(30_000_142);
        sess.ship_id = Some(ship_id);
        ctx.clear_space_ballpark_bootstrapped(90_000_001);
        assert!(matches!(
            ctx.dispatch_rpc(&mut sess, "beyonce", None, "GetFormations", &[], &kw, None).await.unwrap(),
            PyRep::Tuple(_)
        ));
        assert!(ctx.is_space_ballpark_bootstrapped(sess.session_id, 90_000_001, 30_000_142));
    }
}

#[cfg(test)]
mod social_router_dispatch_tests;
#[cfg(test)]
mod social_security_regression_tests;
