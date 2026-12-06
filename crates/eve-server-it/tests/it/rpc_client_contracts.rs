//! Reverse-engineered V24.01 client RPC & Notification contract acceptance suite.
//!
//! Loads `.agents/skills/evomu-adversarial-review/references/parity/sources/client_expectations.json`
//! (extracted directly from the V24.01 client bytecode `code.ccp`), seeds non-empty world state
//! across all server domains, dispatches each RPC call-site signature, and validates every returned
//! `PyRep` and emitted `On*` notification against the client's consumer expectations (`reply_shape`
//! and `notify.reads`).

use crate::common;
use eve_db::*;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<eve_sde::SdeRegistry> {
    static SDE: OnceLock<Arc<eve_sde::SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        Arc::new(
            eve_sde::SdeRegistry::open(&eve_sde::SdeRegistry::default_db_path())
                .expect("open sde"),
        )
    }))
}

fn isolate_bug_queue_dir(ctx: &ServerContext) {
    let dir = std::env::temp_dir().join(format!(
        "evomu_rpc_contracts_bugs_{}",
        uuid::Uuid::new_v4()
    ));
    ctx.bug_reporting.set_queue_dir_override(Some(dir));
}

fn cleanup_isolated_bug_queue_dir(ctx: &ServerContext) {
    let dir = ctx.bug_reporting.effective_queue_dir();
    if dir.starts_with(std::env::temp_dir()) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

async fn shared_comprehensive_ctx() -> Arc<ServerContext> {
    static BASE: tokio::sync::OnceCell<(Arc<eve_sde::SdeRegistry>, WorldStateSnapshot)> =
        tokio::sync::OnceCell::const_new();
    let (sde, snap) = BASE
        .get_or_init(|| async {
            let sde = shared_sde();
            let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
            let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
            common::ensure_quasar_tap_hook_installed(&ctx);
            isolate_bug_queue_dir(&ctx);
            let mut gm = SessionState::new(99_998);
            gm.user_id = Some(1);
            gm.character_id = Some(99_999_998);
            gm.role = eve_machonet::service_roles::ROLE_GM_MASK;
            ctx.dispatch_rpc(&mut gm, "seasonManager", None, "reload_fsd_data", &[], &HashMap::new(), None)
                .await
                .expect("reload_fsd_data");
            ctx.drain_notifications_for_char(99_999_998);
            ctx.db.with_mut_snapshot(|s| {
                s.seasons_and_campaigns.season_states.remove(&99_999_998);
            });
            seed_comprehensive_world(&ctx);
            cleanup_isolated_bug_queue_dir(&ctx);
            (sde, ctx.db.with_snapshot(|s| s.clone()))
        })
        .await;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    db.with_mut_snapshot(|s| *s = snap.clone());
    let ctx = Arc::new(ServerContext::with_sde_and_repository(Arc::clone(sde), db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::ensure_quasar_tap_hook_installed(&ctx);
    isolate_bug_queue_dir(&ctx);
    ctx
}

fn shared_demo_ctx() -> Arc<ServerContext> {
    static SNAP: OnceLock<WorldStateSnapshot> = OnceLock::new();
    let sde = shared_sde();
    let snap = SNAP
        .get_or_init(|| eve_db::WorldRepository::with_demo_seed().with_snapshot(|s| s.clone()))
        .clone();
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    db.with_mut_snapshot(|s| *s = snap);
    let ctx = Arc::new(ServerContext::with_sde_and_repository(sde, db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    isolate_bug_queue_dir(&ctx);
    ctx
}

const CHAR_ID: i64 = 90_000_001;
const OTHER_CHAR_ID: i64 = 90_000_002;
const CORP_ID: i64 = 98_000_001;
const OTHER_CORP_ID: i64 = 98_000_002;
const ALLIANCE_ID: i64 = 99_000_001;
const STATION_ID: i64 = 60_003_760;
const SYSTEM_ID: u32 = 30_000_142;
const SOV_SYSTEM_ID: u32 = 30_001_161;
const SHIP_ID: i64 = 100_000_001;
const MODULE_ID: i64 = 100_000_005;
const HANGAR_ITEM_ID: i64 = 100_000_003;
const BPO_ITEM_ID: i64 = 100_000_007;
const ALSC_CONTAINER_ID: i64 = 100_000_020;
const SIPHON_ID: i64 = 100_000_021;
const SPACE_CAN_ID: i64 = 100_000_022;
const ACTIVE_DRONE_ID: i64 = 100_000_030;
const ACTIVE_FIGHTER_ID: i64 = 100_000_031;
const STRUCTURE_ID: i64 = 1_030_000_000_001;
const SOV_HUB_ID: i64 = 1_030_000_000_002;
const SKYHOOK_ID: i64 = 1_030_000_000_003;
const PLANET_ID: i64 = 40_009_082;
const FLEET_ID: i64 = 500_001;
const WING_ID: i64 = 501_001;
const SQUAD_ID: i64 = 502_001;
const CONTRACT_ID: i64 = 600_001;
const WAR_ID: i64 = 1;
const AGENT_ID: i64 = 3_008_416;
const FOLDER_ID: i64 = 910_001;
const BOOKMARK_ID: i64 = 900_001;

/// Client-only methods on `invCacheContainer` or client-internal debug hooks that are not server RPCs.
const CLIENT_ONLY_PSEUDO_RPCS: &[&str] = &[
    "DB2.CallProc",
    "debug.Exec",
    "cache.Rowset",
    "cache.Setting",
    "invbroker.GetCapacity",
    "invbroker.GetItem",
    "invbroker.GetSelfInvItem",
    "invbroker.ListByFlags",
    "invbroker.ListCargo",
    "invbroker.ListDroneBay",
    "invbroker.ListFighterBay",
    "invbroker.ListHardwareModules",
    "invbroker.OnItemChange",
    "invbroker.typeID",
];

/// RPCs that are intentionally `UnimplementedRPC` (`removed_from_live`, `dead_client_code`, or
/// documented FSD data gaps in `supervisor_triage.json`) and are explicitly asserted by existing
/// negative tests to return `UnimplementedRPC`.
const INTENTIONALLY_UNIMPLEMENTED_RPCS: &[&str] = &[
    "abyssal_content_manager.GenerateAbyssEncounterContent",
    "abyssal_content_manager.GenerateContentFromExistingPlan",
    "abyssal_content_manager.GetContentDetailsForShipLocation",
    "abyssal_content_manager.generate_abyss_npc_spawn_report",
    "inventoryAssetHoldingMgr.is_item_failure_enabled",
    "inventoryAssetHoldingMgr.is_item_validation_enabled",
    "inventoryAssetHoldingMgr.set_item_failure_enabled",
    "inventoryAssetHoldingMgr.set_item_validation_enabled",
    "kiringMgr.ActivateRedeemingCode",
    "kiringMgr.PerformKiringServerSideAuthenticationFromCode",
    "kiringMgr.PlaceKiringOrder",
    "localizationServer.ReloadFSDPickle",
    "milestoneMgr.ClaimRewards",
    "node_graph.qa_start_node",
    "node_graph.qa_start_node_graph",
    "node_graph.qa_stop_active_nodes",
    "node_graph.qa_stop_node",
    "node_graph.qa_stop_node_graph",
    "node_graph.qa_subscribe",
    "node_graph.qa_unsubscribe",
];

fn expectations_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.agents/skills/evomu-adversarial-review/references/parity/sources/client_expectations.json")
}

fn seed_comprehensive_world(ctx: &ServerContext) {
    common::pin_clock(ctx);

    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acct) = snap.accounts.get_mut("demo") {
            acct.role = u64::MAX;
        }
        if let Some(ch) = snap.characters.get_mut(&CHAR_ID) {
            ch.corporation_id = CORP_ID;
            ch.alliance_id = Some(ALLIANCE_ID);
            ch.war_faction_id = Some(500_001);
            ch.fleet_id = Some(FLEET_ID);
            ch.free_skill_points = 250_000.0;
            ch.loyalty_points.insert(1_000_035, 100_000);
            ch.loyalty_points.insert(1_000_125, 100_000);
            ch.standings.insert(1_000_035, 5.0);
            ch.standings.insert(AGENT_ID, 5.0);
            ch.standings.insert(OTHER_CHAR_ID, 2.0);
        }
        let char_skills = snap.skills.entry(CHAR_ID).or_default();
        char_skills.insert(
            28164,
            TrainedSkillRecord {
                type_id: 28164,
                level: 5,
                skill_points: 1_280_000.0,
            },
        );
        // Remote Sensing (13279) is required by GetPlanetResourceInfo / GetResourceData to survey planets.
        char_skills.insert(
            13279,
            TrainedSkillRecord {
                type_id: 13279,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        if let Some(corp) = snap.corporations.get_mut(&CORP_ID) {
            corp.alliance_id = Some(ALLIANCE_ID);
            corp.hq_station_id = Some(STATION_ID);
            corp.description = "Demo Corp Description".into();
            corp.url = "https://evomu.local".into();
            corp.applications.insert(
                1,
                CorpApplicationRecord {
                    application_id: 1,
                    character_id: OTHER_CHAR_ID,
                    corporation_id: CORP_ID,
                    message: "Please let me join".into(),
                    created_unix: now,
                    status: "Pending".into(),
                },
            );
        }
        snap.corporations.insert(
            OTHER_CORP_ID,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = OTHER_CORP_ID;
                __corp.name = "Rival Corp".into();
                __corp.ticker = "RIVL".into();
                __corp.ceo_id = OTHER_CHAR_ID;
                __corp.alliance_id = None;
                __corp.tax_rate = 0.10;
                __corp.members = HashSet::from([OTHER_CHAR_ID]);
                __corp.member_roles = HashMap::from([(OTHER_CHAR_ID, u64::MAX)]);
                __corp.wallet_divisions = CorporationRecord::default_wallet_divisions(IskCents::from_isk(
                    50_000_000,
                ));
                let __mw = IskCents::from_isk(50_000_000);
                if __mw.0 != 0 { __corp.set_division_balance(1, __mw); } else { __corp.ensure_wallet_divisions(); }
                __corp },
        );
        snap.alliances.insert(
            ALLIANCE_ID,
            AllianceRecord {
                alliance_id: ALLIANCE_ID,
                name: "Demo Alliance".into(),
                short_name: "DMAL".into(),
                executor_corp_id: CORP_ID,
                member_corp_ids: HashSet::from([CORP_ID]),
            },
        );
        snap.wars.insert(
            WAR_ID,
            WarRecord {
                war_id: WAR_ID,
                aggressor_corp_id: CORP_ID,
                defender_corp_id: OTHER_CORP_ID,
                mutual: false,
                started_unix: now.saturating_sub(3600),
                active: true,
            },
        );
        snap.set_skill_queue(
            CHAR_ID,
            vec![SkillQueueEntry {
                type_id: 3300,
                target_level: 5,
                start_sp: 45_255.0,
                end_sp: 256_000.0,
                duration_seconds: 3600.0,
                started_at_unix: Some(now),
            }],
        );
        snap.jump_clones.insert(
            CHAR_ID,
            vec![JumpCloneRecord {
                jump_clone_id: 300_001,
                character_id: CHAR_ID,
                location_id: STATION_ID,
                implants: vec![9899],
            }],
        );
        snap.active_implants.insert(CHAR_ID, vec![9899]);
        snap.saved_fittings.insert(
            400_001,
            SavedFittingRecord {
                fitting_id: 400_001,
                owner_id: CHAR_ID,
                name: "Standard Rifter".into(),
                ship_type_id: 587,
                description: "Test Rifter Fitting".into(),
                items: vec![(2889, InventoryFlag::HiSlot0, 1)],
            },
        );
        snap.wallet_journal.push(WalletJournalEntry {
            entry_id: 1,
            character_id: CHAR_ID,
            entry_type: "BountyPrize".into(),
            amount: IskCents::from_isk(100_000),
            balance_after: IskCents::from_isk(1_000_100_000),
            reason: "NPC bounty".into(),
        });
        snap.contracts.insert(
            CONTRACT_ID,
            ContractRecord {
                contract_id: CONTRACT_ID,
                issuer_id: CHAR_ID,
                issuer_corp_id: CORP_ID,
                assignee_id: OTHER_CHAR_ID,
                acceptor_id: None,
                contract_type: "ItemExchange".into(),
                status: "Outstanding".into(),
                availability: "Public".into(),
                start_station_id: STATION_ID,
                end_station_id: STATION_ID,
                price: IskCents::from_isk(100_000),
                reward: IskCents::ZERO,
                collateral: IskCents::ZERO,
                buyout: IskCents::from_isk(200_000),
                current_bid: IskCents::ZERO,
                current_bidder_id: None,
                item_ids: vec![100_000_004],
                requested_items: vec![],
                bid_history: vec![],
                expiration_unix: now + 86_400,
                date_issued_unix: now,
                title: "Seeded Contract".into(),
                for_corp: false,
                num_days: 1,
            },
        );
        snap.industry_jobs.insert(
            800_001,
            IndustryJobRecord {
                job_id: 800_001,
                installer_id: CHAR_ID,
                facility_id: STATION_ID,
                blueprint_item_id: BPO_ITEM_ID,
                blueprint_type_id: 691,
                activity_id: 1,
                runs: 1,
                product_type_id: 587,
                status: "Active".into(),
                duration_seconds: 3600,
                start_unix: now.saturating_sub(7200),
                ..Default::default()
            },
        );
        snap.planetary_colonies.insert(
            (CHAR_ID, PLANET_ID),
            PlanetaryColonyRecord {
                planet_id: PLANET_ID,
                owner_id: CHAR_ID,
                solar_system_id: SYSTEM_ID,
                command_center_level: 3,
                pins_count: 2,
                extracted_commodities: HashMap::from([(2268, 500)]),
                last_extracted_unix: now.saturating_sub(600),
            },
        );
        snap.next_entity_id += 1;
        let pi_launch_id = snap.next_entity_id;
        let pi_launch_pos = [1.5e10, 2.5e8, -1.5e8];
        snap.items.insert(
            pi_launch_id,
            InventoryItemRecord {
                item_id: pi_launch_id,
                type_id: 2263,
                owner_id: CHAR_ID,
                location_id: i64::from(SYSTEM_ID),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_positions.insert(pi_launch_id, pi_launch_pos);
        let pi_meta = snap
            .sp6_lifecycle
            .space_object_meta
            .entry(pi_launch_id)
            .or_default();
        pi_meta.created_unix = Some(now.saturating_sub(60));
        pi_meta.planet_id = Some(PLANET_ID);
        snap.next_entity_id += 1;
        let pi_launch_comm_id = snap.next_entity_id;
        snap.items.insert(
            pi_launch_comm_id,
            InventoryItemRecord {
                item_id: pi_launch_comm_id,
                type_id: 2268,
                owner_id: CHAR_ID,
                location_id: pi_launch_id,
                flag: InventoryFlag::Hangar,
                quantity: 100,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        eve_server::services::mission_fixture::insert(
            snap,
            eve_server::services::mission_fixture::MissionFixture::accepted(
                CHAR_ID,
                1,
                AGENT_ID,
                SYSTEM_ID,
            )
            .current_room_id(1)
            .bookmark_id(Some(BOOKMARK_ID)),
        );
        snap.standing_transactions.entry(CHAR_ID).or_default().push(
            StandingTransactionRecord {
                event_id: 1,
                from_id: 1_000_035,
                to_id: CHAR_ID,
                modification: 0.25,
                event_type_id: 33,
            },
        );
        snap.bookmark_folders.insert(
            FOLDER_ID,
            BookmarkFolderRecord {
                folder_id: FOLDER_ID,
                owner_id: CHAR_ID,
                folder_name: "Personal Locations".into(),
                is_shared: true,
                corporation_id: Some(CORP_ID),
                description: "Seeded Folder".into(),
                ..Default::default()
            },
        );
        snap.bookmarks.insert(
            BOOKMARK_ID,
            BookmarkRecord {
                bookmark_id: BOOKMARK_ID,
                owner_id: CHAR_ID,
                label: "Home Spot".into(),
                solar_system_id: SYSTEM_ID,
                x: 10_000.0,
                y: 20_000.0,
                z: 30_000.0,
                item_id: Some(STATION_ID),
                memo: "Note".into(),
                folder_id: Some(FOLDER_ID),
                is_shared: true,
            },
        );
        snap.mails.push(MailRecord {
            message_id: 1,
            sender_id: OTHER_CHAR_ID,
            recipient_id: CHAR_ID,
            subject: "Welcome".into(),
            body: "Hello Capsuleer".into(),
        });
        snap.mail_labels.entry(CHAR_ID).or_default().push(MailLabelRecord {
            label_id: 1,
            name: "Important".into(),
            color: "#ffffff".into(),
        });
        snap.fleets.insert(
            FLEET_ID,
            FleetRecord {
                fleet_id: FLEET_ID,
                boss_id: CHAR_ID,
                members: vec![CHAR_ID, OTHER_CHAR_ID],
                wings: vec![WING_ID],
                squads: vec![SQUAD_ID],
                free_move: true,
                is_registered: true,
                wing_details: HashMap::from([(
                    WING_ID,
                    FleetWingRecord {
                        wing_id: WING_ID,
                        name: "Wing 1".into(),
                        commander_id: None,
                        squad_ids: vec![SQUAD_ID],
                    },
                )]),
                squad_details: HashMap::from([(
                    SQUAD_ID,
                    FleetSquadRecord {
                        squad_id: SQUAD_ID,
                        wing_id: WING_ID,
                        name: "Squad 1".into(),
                        commander_id: None,
                    },
                )]),
                member_details: HashMap::from([
                    (
                        CHAR_ID,
                        FleetMemberRecord {
                            character_id: CHAR_ID,
                            role: FleetRole::FleetCommander,
                            wing_id: None,
                            squad_id: None,
                            takes_fleet_warp: true,
                            accepts_regroup: true,
                            accepts_conduit_jumps: true,
                            job: 1,
                            role_name: "Fleet Commander".into(),
                            join_time_unix: now,
                        },
                    ),
                    (
                        OTHER_CHAR_ID,
                        FleetMemberRecord {
                            character_id: OTHER_CHAR_ID,
                            role: FleetRole::SquadMember,
                            wing_id: Some(WING_ID),
                            squad_id: Some(SQUAD_ID),
                            takes_fleet_warp: true,
                            accepts_regroup: true,
                            accepts_conduit_jumps: true,
                            job: 0,
                            role_name: "Squad Member".into(),
                            join_time_unix: now,
                        },
                    ),
                ]),
                invites: HashSet::new(),
                motd: "Fleet MOTD".into(),
            },
        );
        snap.structures.insert(
            STRUCTURE_ID,
            UpwellStructureRecord {
                structure_id: STRUCTURE_ID,
                type_id: 35832, // Astrahus
                owner_corp_id: CORP_ID,
                solar_system_id: SYSTEM_ID,
                name: "Jita Trade Citadel".into(),
                position: [100_000.0, 200_000.0, 300_000.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1_000,
                shield_hp: 5_000.0,
                armor_hp: 5_000.0,
                hull_hp: 5_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.killmails.insert(
            1,
            KillmailRecord {
                kill_id: 1,
                victim_character_id: OTHER_CHAR_ID,
                attacker_character_id: CHAR_ID,
                solar_system_id: SYSTEM_ID,
                ship_type_id: 587,
                total_value_isk: 500_000.0,
                killed_unix: now.saturating_sub(600),
                victim_corp_id: OTHER_CORP_ID,
                victim_alliance_id: None,
                attacker_corp_id: CORP_ID,
                attacker_alliance_id: Some(ALLIANCE_ID),
                affiliations_stamped: false,
            },
        );
        snap.kill_rights.insert(
            1,
            KillRightRecord {
                kill_right_id: 1,
                owner_id: CHAR_ID,
                target_id: OTHER_CHAR_ID,
                activation_fee: IskCents::from_isk(1_000_000),
                is_active_suspect: false,
            },
        );
        snap.owner_notes.insert(
            1,
            OwnerNoteRecord {
                note_id: 1,
                character_id: CHAR_ID,
                item_id: CHAR_ID,
                label: "N:My Note".into(),
                note: "Note body".into(),
                timestamp_unix: now,
            },
        );
        snap.system_states.insert(
            SOV_SYSTEM_ID,
            SystemDynamicState {
                solar_system_id: SOV_SYSTEM_ID,
                dbs_multiplier: 1.35,
                sov_alliance_id: Some(ALLIANCE_ID),
                military_index: 2,
                industrial_index: 2,
                strategic_index: 3,
                ..Default::default()
            },
        );
        snap.structures.insert(
            SOV_HUB_ID,
            UpwellStructureRecord {
                structure_id: SOV_HUB_ID,
                type_id: 32_458, // Sovereignty Hub
                owner_corp_id: CORP_ID,
                solar_system_id: SOV_SYSTEM_ID,
                name: "Sov Test Hub".into(),
                position: [150_000.0, 250_000.0, 350_000.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1_000,
                shield_hp: 5_000.0,
                armor_hp: 5_000.0,
                hull_hp: 5_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.sov_runtime.sov_hubs.insert(
            SOV_HUB_ID,
            eve_db::durable_domain_types::PersistedSovHubData {
                hub_id: SOV_HUB_ID,
                ..Default::default()
            },
        );
        snap.structures.insert(
            SKYHOOK_ID,
            UpwellStructureRecord {
                structure_id: SKYHOOK_ID,
                type_id: eve_server::services::sov_services::TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: CORP_ID,
                solar_system_id: SOV_SYSTEM_ID,
                name: "Sov Test Skyhook".into(),
                position: [250_000.0, 250_000.0, 350_000.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1_000,
                shield_hp: eve_server::services::sov_gameplay::SKYHOOK_BASE_SHIELD_HP,
                armor_hp: eve_server::services::sov_gameplay::SKYHOOK_BASE_ARMOR_HP,
                hull_hp: eve_server::services::sov_gameplay::SKYHOOK_BASE_HULL_HP,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            ALSC_CONTAINER_ID,
            InventoryItemRecord {
                item_id: ALSC_CONTAINER_ID,
                type_id: 17_363, // Audit Log Secure Container (group 448)
                owner_id: CHAR_ID,
                location_id: STATION_ID,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            SIPHON_ID,
            InventoryItemRecord {
                item_id: SIPHON_ID,
                type_id: 33_477, // Small Mobile Siphon Unit
                owner_id: CHAR_ID,
                location_id: SYSTEM_ID as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            SPACE_CAN_ID,
            InventoryItemRecord {
                item_id: SPACE_CAN_ID,
                type_id: 23, // Cargo Container (space jetcan)
                owner_id: CHAR_ID,
                location_id: SYSTEM_ID as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            ACTIVE_DRONE_ID,
            InventoryItemRecord {
                item_id: ACTIVE_DRONE_ID,
                type_id: 2_454, // Hobgoblin I
                owner_id: CHAR_ID,
                location_id: SYSTEM_ID as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            ACTIVE_FIGHTER_ID,
            InventoryItemRecord {
                item_id: ACTIVE_FIGHTER_ID,
                type_id: 23_057, // Dragonfly I
                owner_id: CHAR_ID,
                location_id: SYSTEM_ID as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.pve_special_sites.interference_by_system.insert(
            SYSTEM_ID,
            eve_db::SystemInterferenceRecord {
                solar_system_id: SYSTEM_ID,
                interference_level: 0.15,
                band: 1,
                last_updated_sec: now,
            },
        );

        let plex_oid = snap.alloc_entity_id();
        snap.market_orders.insert(
            plex_oid,
            MarketOrderRecord {
                order_id: plex_oid,
                owner_id: 1_000_035,
                station_id: STATION_ID,
                region_id: 10_000_002,
                type_id: 44_992,
                is_bid: false,
                price: IskCents::from_isk(5_000_000),
                vol_entered: 100,
                vol_remaining: 100,
                min_volume: 1,
                is_npc: true,
                escrow: IskCents(0),
            },
        );
    });

    let now = ctx.now_unix();
    eve_server::services::account_services::with_store(ctx, |_snap, store| {
        let pet_id = store.alloc_id();
        let msg_id = store.alloc_message_id();
        store.petitions.insert(
            pet_id,
            eve_server::services::petitioner_ops::PetitionEntry {
                petition_id: pet_id,
                petitioner_cid: CHAR_ID,
                subject: "Contract test petition".into(),
                description: "Initial issue".into(),
                category_id: 1,
                queue_id: 1,
                status: "claimed".into(),
                claimed_by: Some(OTHER_CHAR_ID),
                escalated: false,
                unread: true,
                last_unread_message_id: msg_id,
                rating: None,
                response_time_rating: None,
                helpfulness_rating: None,
                attitude_rating: None,
                rating_comment: String::new(),
                messages: vec![
                    (CHAR_ID, "Initial issue".into(), now),
                    (OTHER_CHAR_ID, "GM reply".into(), now + 1),
                ],
                logs: vec![("Created".into(), CHAR_ID, now)],
            },
        );
    });
}

fn unwrap_envelope(rep: &PyRep, preserve_cached_obj: bool) -> PyRep {
    match rep {
        PyRep::SubStream(inner) | PyRep::SubStruct(inner) => {
            unwrap_envelope(inner, preserve_cached_obj)
        }
        PyRep::ChecksumedStream { body, .. } => unwrap_envelope(body, preserve_cached_obj),
        PyRep::Object { type_name, args }
            if type_name == eve_proto::marshal::V24_CACHED_METHOD_CALL_RESULT_CLASS
                || type_name == "objectCaching.CachedMethodCallResult"
                || type_name == "util.CachedMethodCallResult"
                || type_name == "utillib.CachedMethodCallResult" =>
        {
            if let PyRep::Tuple(items) = args.as_ref() {
                if let Some(sub) = items.get(1) {
                    return unwrap_envelope(sub, preserve_cached_obj);
                }
            }
            rep.clone()
        }
        PyRep::Object { type_name, args }
            if !preserve_cached_obj
                && (type_name == eve_proto::marshal::V24_CACHED_OBJECT_CLASS
                    || type_name == eve_proto::marshal::V24_CACHE_HINT_CLASS
                    || type_name == "objectCaching.CachedObject"
                    || type_name == "util.CachedObject") =>
        {
            if let PyRep::Tuple(items) = args.as_ref() {
                if let Some(PyRep::Buffer(bytes) | PyRep::Bytes(bytes)) = items.get(4) {
                    if let Ok(decoded) = eve_proto::marshal::decode(bytes) {
                        return unwrap_envelope(&decoded, preserve_cached_obj);
                    }
                }
            }
            rep.clone()
        }
        _ => rep.clone(),
    }
}

fn rowset_row_to_keyval(columns: &[String], row: &[PyRep]) -> PyRep {
    let mut map = HashMap::with_capacity(columns.len());
    for (i, col) in columns.iter().enumerate() {
        map.insert(col.clone(), row.get(i).cloned().unwrap_or(PyRep::None));
    }
    PyRep::KeyVal(map)
}

fn crowset_descriptor_columns(rep: &PyRep) -> Option<Vec<String>> {
    if let PyRep::ObjectEx { header, dict, .. } = rep {
        if let PyRep::Tuple(items) = header.as_ref() {
            // Canonical Python `__reduce_ex__(2)` layout (`DBRowDescriptor::build_crowset` /
            // `build_cindexed_rowset` and live V24 wire):
            // `((Token("...CRowset"),), {"header": DBRowDescriptor, ...})`
            if let Some(desc_rep) = items.get(1).and_then(|state| match state {
                PyRep::Dict(entries) => entries
                    .iter()
                    .find(|(k, _)| k.as_str() == Some("header"))
                    .map(|(_, v)| v),
                PyRep::KeyVal(map) => map.get("header"),
                _ => None,
            }) {
                if let Some(defs) = eve_proto::extract_dbrow_header_col_defs(desc_rep) {
                    return Some(defs.into_iter().map(|(n, _)| n).collect());
                }
            }
            // Fallback for constructor-arg style `((Token("...CRowset"), DBRowDescriptor), ...)`
            if let Some(PyRep::Tuple(args)) = items.first() {
                if let Some(desc_rep) = args.get(1).and_then(|t| {
                    if let PyRep::Tuple(inner) = t {
                        inner.first()
                    } else {
                        Some(t)
                    }
                }) {
                    if let Some(defs) = eve_proto::extract_dbrow_header_col_defs(desc_rep) {
                        return Some(defs.into_iter().map(|(n, _)| n).collect());
                    }
                }
            }
        }
        if let Some((_, desc_rep)) = dict.iter().find(|(k, _)| k.as_str() == Some("header")) {
            if let Some(defs) = eve_proto::extract_dbrow_header_col_defs(desc_rep) {
                return Some(defs.into_iter().map(|(n, _)| n).collect());
            }
        }
    }
    None
}

fn parse_path_segments(path: &str) -> Vec<String> {
    if path == "$" || path.is_empty() {
        return Vec::new();
    }
    let mut segs = Vec::new();
    let mut rest = path;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix(".keys()") {
            segs.push(".keys()".to_string());
            rest = after;
        } else if let Some(after) = rest.strip_prefix(".values()") {
            segs.push(".values()".to_string());
            rest = after;
        } else if let Some(after) = rest.strip_prefix(".items()") {
            segs.push(".items()".to_string());
            rest = after;
        } else if let Some(after) = rest.strip_prefix("[]") {
            segs.push("[]".to_string());
            rest = after;
        } else if let Some(after) = rest.strip_prefix("[*]") {
            segs.push("[*]".to_string());
            rest = after;
        } else if rest.starts_with('[') {
            if let Some(end) = rest.find(']') {
                segs.push(rest[..=end].to_string());
                rest = &rest[end + 1..];
            } else {
                break;
            }
        } else if let Some(after) = rest.strip_prefix('.') {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            segs.push(format!(".{}", &after[..end]));
            rest = &after[end..];
        } else {
            break;
        }
    }
    segs
}

fn step_segment(val: &PyRep, seg: &str) -> Vec<PyRep> {
    let val = unwrap_envelope(val, false);
    if matches!(val, PyRep::None) {
        return Vec::new();
    }
    match seg {
        "[]" => match &val {
            PyRep::List(items) | PyRep::Tuple(items) | PyRep::Set(items) | PyRep::PySet(items) => {
                items.clone()
            }
            PyRep::Rowset { columns, rows } | PyRep::TupleSet { columns, rows } => rows
                .iter()
                .map(|r| rowset_row_to_keyval(columns, r))
                .collect(),
            PyRep::IndexRowset { columns, items, .. } => items
                .iter()
                .map(|(_, r)| rowset_row_to_keyval(columns, r))
                .collect(),
            PyRep::Dict(entries) => {
                if entries.first().is_some_and(|(_, v)| {
                    matches!(
                        v,
                        PyRep::KeyVal(_)
                            | PyRep::DBRow { .. }
                            | PyRep::Object { .. }
                            | PyRep::ObjectEx { .. }
                    )
                }) {
                    entries.iter().map(|(_, v)| v.clone()).collect()
                } else {
                    entries.iter().map(|(k, _)| k.clone()).collect()
                }
            }
            PyRep::ObjectEx { list, dict, .. } => {
                if val.is_crowset() {
                    list.clone()
                } else if val.is_cindexed_rowset() {
                    dict.iter().map(|(k, _)| k.clone()).collect()
                } else if !list.is_empty() {
                    list.clone()
                } else {
                    dict.iter().map(|(k, _)| k.clone()).collect()
                }
            }
            _ => Vec::new(),
        },
        "[*]" => match &val {
            PyRep::Dict(entries) => entries.iter().map(|(_, v)| v.clone()).collect(),
            PyRep::KeyVal(map) => map.values().cloned().collect(),
            PyRep::IndexRowset { columns, items, .. } => items
                .iter()
                .map(|(_, r)| rowset_row_to_keyval(columns, r))
                .collect(),
            PyRep::List(items) | PyRep::Tuple(items) => items.clone(),
            PyRep::Rowset { columns, rows } | PyRep::TupleSet { columns, rows } => rows
                .iter()
                .map(|r| rowset_row_to_keyval(columns, r))
                .collect(),
            PyRep::ObjectEx { list, dict, .. } => {
                if val.is_cindexed_rowset() || !dict.is_empty() {
                    dict.iter().map(|(_, v)| v.clone()).collect()
                } else {
                    list.clone()
                }
            }
            _ => Vec::new(),
        },
        ".keys()" => match &val {
            PyRep::Dict(entries) => vec![PyRep::List(entries.iter().map(|(k, _)| k.clone()).collect())],
            PyRep::KeyVal(map) => {
                vec![PyRep::List(map.keys().cloned().map(PyRep::String).collect())]
            }
            PyRep::IndexRowset { items, .. } => {
                vec![PyRep::List(items.iter().map(|(k, _)| k.clone()).collect())]
            }
            PyRep::ObjectEx { dict, .. } => {
                vec![PyRep::List(dict.iter().map(|(k, _)| k.clone()).collect())]
            }
            _ => Vec::new(),
        },
        ".values()" => match &val {
            PyRep::Dict(entries) => vec![PyRep::List(entries.iter().map(|(_, v)| v.clone()).collect())],
            PyRep::KeyVal(map) => vec![PyRep::List(map.values().cloned().collect())],
            PyRep::IndexRowset { columns, items, .. } => vec![PyRep::List(
                items
                    .iter()
                    .map(|(_, r)| rowset_row_to_keyval(columns, r))
                    .collect(),
            )],
            PyRep::ObjectEx { dict, .. } => {
                vec![PyRep::List(dict.iter().map(|(_, v)| v.clone()).collect())]
            }
            _ => Vec::new(),
        },
        ".items()" => match &val {
            PyRep::Dict(entries) => vec![PyRep::List(
                entries
                    .iter()
                    .map(|(k, v)| PyRep::Tuple(vec![k.clone(), v.clone()]))
                    .collect(),
            )],
            PyRep::KeyVal(map) => vec![PyRep::List(
                map.iter()
                    .map(|(k, v)| PyRep::Tuple(vec![PyRep::String(k.clone()), v.clone()]))
                    .collect(),
            )],
            PyRep::IndexRowset { columns, items, .. } => vec![PyRep::List(
                items
                    .iter()
                    .map(|(k, r)| PyRep::Tuple(vec![k.clone(), rowset_row_to_keyval(columns, r)]))
                    .collect(),
            )],
            PyRep::ObjectEx { dict, .. } => vec![PyRep::List(
                dict.iter()
                    .map(|(k, v)| PyRep::Tuple(vec![k.clone(), v.clone()]))
                    .collect(),
            )],
            _ => Vec::new(),
        },
        _ if seg.starts_with('.') => {
            let attr = &seg[1..];
            if let Some(v) = get_attr(&val, attr) {
                vec![v]
            } else {
                Vec::new()
            }
        }
        _ if seg.starts_with('[') && seg.ends_with(']') => {
            let inner = &seg[1..seg.len() - 1];
            if let Some(str_key) = inner.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                if let Some(v) = get_subscript_str(&val, str_key) {
                    vec![v]
                } else {
                    Vec::new()
                }
            } else if let Ok(idx) = inner.parse::<isize>() {
                if let Some(v) = get_subscript_int(&val, idx) {
                    vec![v]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

fn get_attr(val: &PyRep, attr: &str) -> Option<PyRep> {
    match val {
        PyRep::KeyVal(map) => {
            if attr == "__dict__" {
                return Some(val.clone());
            }
            map.get(attr).cloned()
        }
        PyRep::DBRow {
            header, columns, ..
        } => {
            if attr == "__header__" || attr == "header" {
                return Some((**header).clone());
            }
            if attr == "__keys__" || attr == "__columns__" || attr == "columns" {
                return Some(PyRep::List(
                    columns
                        .iter()
                        .map(|(k, _)| PyRep::String(k.clone()))
                        .collect(),
                ));
            }
            if attr == "line" {
                return Some(PyRep::List(columns.iter().map(|(_, v)| v.clone()).collect()));
            }
            if let Some((_, v)) = columns.iter().find(|(k, _)| k == attr) {
                return Some(v.clone());
            }
            // C++ `blue.DBRow` virtual properties on `invItem` rows (`DBRowDescriptor::inv_item_header`)
            if attr == "flag" {
                if let Some((_, v)) = columns.iter().find(|(k, _)| k == "flagID") {
                    return Some(v.clone());
                }
            }
            if attr == "stacksize" {
                if let Some((_, v)) = columns.iter().find(|(k, _)| k == "quantity") {
                    let q = v.as_i64().unwrap_or(1);
                    return Some(PyRep::Integer(q.max(1)));
                }
            }
            if attr == "singleton" {
                if let Some((_, v)) = columns.iter().find(|(k, _)| k == "quantity") {
                    let q = v.as_i64().unwrap_or(1);
                    return Some(PyRep::Integer(if q < 0 { -q } else { 0 }));
                }
            }
            None
        }
        PyRep::Rowset { columns, rows } | PyRep::TupleSet { columns, rows } => match attr {
            "columns" | "__columns__" | "header" => Some(PyRep::List(
                columns.iter().cloned().map(PyRep::String).collect(),
            )),
            "lines" => Some(PyRep::List(
                rows.iter().cloned().map(PyRep::List).collect(),
            )),
            _ => rows
                .first()
                .and_then(|r| rowset_row_to_keyval(columns, r).dict_get(attr).cloned()),
        },
        PyRep::IndexRowset {
            key_column,
            columns,
            items,
        } => match attr {
            "columns" | "__columns__" | "header" => Some(PyRep::List(
                columns.iter().cloned().map(PyRep::String).collect(),
            )),
            "key" => Some(PyRep::String(key_column.clone())),
            "items" => Some(PyRep::Dict(
                items
                    .iter()
                    .map(|(k, r)| (k.clone(), rowset_row_to_keyval(columns, r)))
                    .collect(),
            )),
            _ => None,
        },
        PyRep::Object { type_name, args } => {
            if type_name.ends_with(".Row") || type_name == "Row" {
                if let PyRep::Tuple(parts) = args.as_ref() {
                    if let (Some(PyRep::List(cols)), Some(PyRep::List(vals))) =
                        (parts.first(), parts.get(1))
                    {
                        if attr == "header" || attr == "columns" || attr == "__columns__" {
                            return Some(PyRep::List(cols.clone()));
                        }
                        if attr == "line" {
                            return Some(PyRep::List(vals.clone()));
                        }
                        for (i, c) in cols.iter().enumerate() {
                            if c.as_str() == Some(attr) {
                                return Some(vals.get(i).cloned().unwrap_or(PyRep::None));
                            }
                        }
                    }
                }
            }
            if type_name.ends_with("SlimItem") {
                return get_attr(args, attr)
                    .or_else(|| get_subscript_str(args, attr))
                    .or(Some(PyRep::None));
            }
            get_attr(args, attr).or_else(|| get_subscript_str(args, attr))
        }
        PyRep::ObjectEx { header, dict, .. } => {
            if attr == "header" || attr == "__header__" {
                return Some((**header).clone());
            }
            dict.iter()
                .find(|(k, _)| k.as_str() == Some(attr))
                .map(|(_, v)| v.clone())
        }
        _ => None,
    }
}

fn get_subscript_str(val: &PyRep, key: &str) -> Option<PyRep> {
    match val {
        PyRep::KeyVal(map) => map.get(key).cloned(),
        PyRep::Dict(entries) => entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v.clone()),
        PyRep::DBRow { columns, .. } => columns
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone()),
        PyRep::Object { type_name, args } => {
            if type_name.ends_with(".Row") || type_name == "Row" {
                if let PyRep::Tuple(parts) = args.as_ref() {
                    if let (Some(PyRep::List(cols)), Some(PyRep::List(vals))) =
                        (parts.first(), parts.get(1))
                    {
                        if key == "header" || key == "columns" {
                            return Some(PyRep::List(cols.clone()));
                        }
                        if key == "line" {
                            return Some(PyRep::List(vals.clone()));
                        }
                        for (i, c) in cols.iter().enumerate() {
                            if c.as_str() == Some(key) {
                                return Some(vals.get(i).cloned().unwrap_or(PyRep::None));
                            }
                        }
                    }
                }
            }
            get_subscript_str(args, key)
        }
        PyRep::ObjectEx { dict, .. } => dict
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v.clone()),
        _ => None,
    }
}

fn get_subscript_int(val: &PyRep, idx: isize) -> Option<PyRep> {
    let resolve_idx = |len: usize| -> Option<usize> {
        if idx >= 0 {
            let u = idx as usize;
            (u < len).then_some(u)
        } else {
            let back = (-idx) as usize;
            (back <= len).then(|| len - back)
        }
    };
    match val {
        PyRep::Tuple(items) | PyRep::List(items) => {
            resolve_idx(items.len()).map(|i| items[i].clone())
        }
        PyRep::Rowset { columns, rows } => resolve_idx(rows.len())
            .map(|i| rowset_row_to_keyval(columns, &rows[i])),
        PyRep::TupleSet { rows, .. } => {
            if idx == 0 || idx == 1 {
                // Note: TupleSet wire format is `(columns, rows)` when unpacked as 2-tuple,
                // OR indexed by row if converted to Rowset.
                resolve_idx(rows.len()).map(|i| PyRep::List(rows[i].clone()))
            } else {
                resolve_idx(rows.len()).map(|i| PyRep::List(rows[i].clone()))
            }
        }
        PyRep::DBRow { columns, .. } => {
            resolve_idx(columns.len()).map(|i| columns[i].1.clone())
        }
        PyRep::Object { type_name, args } => {
            if type_name.ends_with(".Row") || type_name == "Row" {
                if let PyRep::Tuple(parts) = args.as_ref() {
                    if let Some(PyRep::List(vals)) = parts.get(1) {
                        return resolve_idx(vals.len()).map(|i| vals[i].clone());
                    }
                } else if let Some(PyRep::List(vals)) = get_subscript_str(args, "line") {
                    return resolve_idx(vals.len()).map(|i| vals[i].clone());
                }
            }
            get_subscript_int(args, idx)
        }
        PyRep::Dict(entries) => entries
            .iter()
            .find(|(k, _)| k.as_i64() == Some(idx as i64))
            .map(|(_, v)| v.clone()),
        PyRep::IndexRowset { columns, items, .. } => items
            .iter()
            .find(|(k, _)| k.as_i64() == Some(idx as i64))
            .map(|(_, r)| rowset_row_to_keyval(columns, r)),
        PyRep::ObjectEx { list, dict, .. } => {
            if val.is_crowset() || !list.is_empty() {
                resolve_idx(list.len()).map(|i| list[i].clone())
            } else {
                dict.iter()
                    .find(|(k, _)| k.as_i64() == Some(idx as i64))
                    .map(|(_, v)| v.clone())
            }
        }
        _ => None,
    }
}

fn resolve_path(root: &PyRep, path: &str) -> Vec<PyRep> {
    let segs = parse_path_segments(path);
    let mut current = vec![root.clone()];
    for seg in segs {
        let mut next = Vec::new();
        for v in &current {
            next.extend(step_segment(v, &seg));
        }
        current = next;
        if current.is_empty() {
            break;
        }
    }
    current
}

fn has_column_in_collection(val: &PyRep, col: &str) -> bool {
    let val = unwrap_envelope(val, false);
    let matches_col = |cols: &[String]| -> bool {
        cols.iter().any(|c| c == col)
            || (col == "flag" && cols.iter().any(|c| c == "flagID"))
            || ((col == "stacksize" || col == "singleton") && cols.iter().any(|c| c == "quantity"))
    };
    match &val {
        PyRep::Rowset { columns, .. }
        | PyRep::IndexRowset { columns, .. }
        | PyRep::TupleSet { columns, .. } => matches_col(columns),
        PyRep::ObjectEx { list, .. } if val.is_crowset() || val.is_cindexed_rowset() => {
            if let Some(cols) = crowset_descriptor_columns(&val) {
                return matches_col(&cols);
            }
            list.first().is_some_and(|r| get_attr(r, col).is_some())
        }
        _ => false,
    }
}

/// Validates a `PyRep` response against the client's `reply_shape` expectations
/// by delegating to the strict validator in [`eve_testkit::client_contract`] (`C-1`, `#912`).
fn validate_reply_shape(
    ctx: &ServerContext,
    rpc_name: &str,
    raw_reply: &PyRep,
    reply_shape: &serde_json::Map<String, Value>,
) -> Vec<String> {
    let sem = eve_testkit::client_contract::SemanticLookupContext {
        sde: &ctx.sde,
        db: &ctx.db,
    };
    eve_testkit::client_contract::validate_reply_shape(
        Some(&sem),
        rpc_name,
        raw_reply,
        reply_shape,
    )
}

fn parse_const_repr(s: &str) -> PyRep {
    if s == "null" || s == "None" {
        PyRep::None
    } else if s == "True" || s == "true" {
        PyRep::Bool(true)
    } else if s == "False" || s == "false" {
        PyRep::Bool(false)
    } else if s == "()" {
        PyRep::Tuple(Vec::new())
    } else if let Some(inner) = s.strip_prefix('"').and_then(|x| x.strip_suffix('"')) {
        PyRep::String(inner.to_string())
    } else if let Ok(i) = s.parse::<i64>() {
        PyRep::Integer(i)
    } else if let Ok(f) = s.parse::<f64>() {
        PyRep::Real(f)
    } else {
        PyRep::String(s.to_string())
    }
}

fn arg_from_expr(expr: &str, service: &str, method: &str, idx: usize) -> Option<PyRep> {
    if expr.is_empty() || expr == "?" || expr == "reply$" {
        return None;
    }
    let e = expr.to_ascii_lowercase();
    let m = method.to_ascii_lowercase();
    if e.ends_with("itemids") || e.ends_with("items") || e == "ids" || e.ends_with("_ids") {
        return Some(PyRep::List(vec![PyRep::Integer(HANGAR_ITEM_ID)]));
    }
    if service == "entity" && e == "keys()" {
        return Some(PyRep::List(vec![PyRep::Integer(ACTIVE_DRONE_ID)]));
    }
    if e.ends_with("droneids") || e.contains("drones") {
        return Some(PyRep::List(vec![PyRep::Integer(ACTIVE_DRONE_ID)]));
    }
    if e == "fighterid" {
        return Some(PyRep::Integer(ACTIVE_FIGHTER_ID));
    }
    if service == "fighterMgr" && method == "ExecuteMovementCommandOnFighters" && e.ends_with("fighterids") {
        return Some(PyRep::List(vec![PyRep::Integer(ACTIVE_FIGHTER_ID)]));
    }
    if e == "recruiters" {
        return Some(PyRep::List(vec![PyRep::Integer(CHAR_ID)]));
    }
    if e == "days" {
        return Some(PyRep::Integer(7));
    }
    if e == "addeddays" {
        return Some(PyRep::Integer(1));
    }
    if e == "adid" || e == "ad_id" {
        return Some(PyRep::Integer(1));
    }
    if e.ends_with("contactids") || e.ends_with("memberids") || e.ends_with("charids") {
        return Some(PyRep::List(vec![PyRep::Integer(OTHER_CHAR_ID)]));
    }
    if e.contains("structureid") {
        return Some(PyRep::Integer(STRUCTURE_ID));
    }
    if e.contains("stationid") {
        return Some(PyRep::Integer(STATION_ID));
    }
    if e.contains("solarsystemid") || e.contains("systemid") {
        return Some(PyRep::Integer(SYSTEM_ID as i64));
    }
    if e.contains("constellationid") {
        return Some(PyRep::Integer(20_000_020));
    }
    if e.contains("regionid") {
        return Some(PyRep::Integer(10_000_002));
    }
    if e.contains("planetid") {
        return Some(PyRep::Integer(PLANET_ID));
    }
    if e.contains("fleetid") {
        return Some(PyRep::Integer(FLEET_ID));
    }
    if e.contains("wingid") {
        return Some(PyRep::Integer(WING_ID));
    }
    if e.contains("squadid") {
        return Some(PyRep::Integer(SQUAD_ID));
    }
    if e.contains("warid") {
        return Some(PyRep::Integer(WAR_ID));
    }
    if e.contains("contractid") {
        return Some(PyRep::Integer(CONTRACT_ID));
    }
    if e.contains("agentid") {
        return Some(PyRep::Integer(AGENT_ID));
    }
    if e.contains("dungeonid") {
        return Some(PyRep::Integer(262));
    }
    if e.contains("archetypeid") {
        return Some(PyRep::Integer(20));
    }
    if e.contains("folderid") || e.contains("subfolderid") {
        return Some(PyRep::Integer(FOLDER_ID));
    }
    if e.contains("bookmarkid") || e.contains("voucherid") {
        return Some(PyRep::Integer(BOOKMARK_ID));
    }
    if e.contains("fittingid") {
        return Some(PyRep::Integer(400_001));
    }
    if e.contains("jumpcloneid") || e.contains("cloneid") {
        return Some(PyRep::Integer(300_001));
    }
    if e.contains("jobid") {
        return Some(PyRep::Integer(800_001));
    }
    if e.contains("allianceid") {
        return Some(PyRep::Integer(ALLIANCE_ID));
    }
    if e.contains("corpid") || e.contains("corporationid") {
        if service.contains("war") || m.contains("declare") || m.contains("defender") || m.contains("enemy") {
            return Some(PyRep::Integer(OTHER_CORP_ID));
        }
        return Some(PyRep::Integer(CORP_ID));
    }
    if e.contains("charid") || e.contains("characterid") || e.contains("memberid") || e.contains("pilotid") {
        if service.starts_with("fleet")
            || (service == "entity" && matches!(method, "CmdAssist" | "CmdGuard"))
            || m.contains("invite")
            || m.contains("kick")
            || m.contains("move")
            || m.contains("target")
        {
            return Some(PyRep::Integer(OTHER_CHAR_ID));
        }
        return Some(PyRep::Integer(CHAR_ID));
    }
    if e.contains("shipid") {
        return Some(PyRep::Integer(SHIP_ID));
    }
    if e.contains("moduleid") {
        return Some(PyRep::Integer(MODULE_ID));
    }
    if e.contains("blueprintid") || e.contains("bpoid") {
        return Some(PyRep::Integer(BPO_ITEM_ID));
    }
    if e.contains("itemid") || e.contains("item_id") {
        if idx == 0 && (service == "dogmaIM" || service == "ship") {
            return Some(PyRep::Integer(MODULE_ID));
        }
        return Some(PyRep::Integer(HANGAR_ITEM_ID));
    }
    if e == "resourcetypeid" && service == "planetMgr" {
        // Aqueous Liquids (2268) is a valid PI P0 resource harvested on Jita IV (PLANET_ID, Gas).
        return Some(PyRep::Integer(2268));
    }
    if e.contains("typeid") || e.contains("type_id") {
        if service == "marketProxy" {
            return Some(PyRep::Integer(34));
        } else if service == "skillMgr2" {
            return Some(PyRep::Integer(3300));
        }
        return Some(PyRep::Integer(587));
    }
    if e.contains("groupid") || e.contains("group_id") {
        return Some(PyRep::Integer(25));
    }
    if e.contains("categoryid") || e.contains("category_id") {
        return Some(PyRep::Integer(6));
    }
    if e.contains("factionid") || e.contains("faction_id") {
        return Some(PyRep::Integer(500_001));
    }
    if e.contains("flag") {
        return Some(PyRep::Integer(4));
    }
    if e.contains("locationid") {
        return Some(PyRep::Integer(STATION_ID));
    }
    if e.contains("ownerid") {
        return Some(PyRep::Integer(CHAR_ID));
    }
    if e == "name"
        || e == "title"
        || e == "label"
        || e == "description"
        || e == "memo"
        || e == "reason"
        || e == "note"
        || e == "motd"
        || e == "body"
        || e == "subject"
        || e == "text"
        || e == "message"
        || e == "password"
        || e == "search"
        || e == "query"
        || e == "ticker"
        || e == "url"
        || e == "comments"
        || (e == "petition" && service == "petitioner")
    {
        return Some(PyRep::String("Test".to_string()));
    }
    if e == "forcorp" {
        return Some(PyRep::Bool(false));
    }
    None
}

fn default_domain_arg(service: &str, method: &str, idx: usize) -> PyRep {
    let m_low = method.to_ascii_lowercase();
    if m_low.contains("items") || m_low.contains("ids") || m_low.starts_with("multi") {
        if idx == 0 {
            return PyRep::List(vec![PyRep::Integer(HANGAR_ITEM_ID)]);
        }
    }
    match service {
        "charMgr" | "charUnboundMgr" | "skillMgr2" | "onlineStatus" | "paperDollServer"
        | "jumpCloneSvc" | "certificateMgr" | "charFittingMgr" | "characterEnergyMgr"
        | "characterMiningLedger" => match idx {
            0 => PyRep::Integer(CHAR_ID),
            1 => PyRep::Integer(1),
            _ => PyRep::Integer(1),
        },
        "corpRegistry" | "corpmgr" | "corporationSvc" | "corpStationMgr" | "corpBookmarkMgr"
        | "corpFittingMgr" | "corpMiningLedger" | "corpRecProxy" | "voteManager" => match idx {
            0 => PyRep::Integer(CORP_ID),
            1 => PyRep::Integer(CHAR_ID),
            _ => PyRep::Integer(1),
        },
        "allianceRegistry" | "allianceFittingMgr" => match idx {
            0 => PyRep::Integer(ALLIANCE_ID),
            1 => PyRep::Integer(CORP_ID),
            _ => PyRep::Integer(1),
        },
        "warRegistry" | "warStatisticMgr" | "warsInfoMgr" | "mutualWarInviteMgr"
        | "peaceTreatyMgr" => match idx {
            0 => PyRep::Integer(WAR_ID),
            1 => PyRep::Integer(OTHER_CORP_ID),
            _ => PyRep::Integer(1),
        },
        "fleetMgr" | "fleetObjectHandler" | "fleetProxy" => match idx {
            0 => PyRep::Integer(OTHER_CHAR_ID),
            1 => PyRep::Integer(WING_ID),
            2 => PyRep::Integer(SQUAD_ID),
            _ => PyRep::Integer(1),
        },
        "structure"
        | "structureAssetSafety"
        | "structureCargoDelivery"
        | "structureCompressionMgr"
        | "structureControl"
        | "structureCynoBeaconMgr"
        | "structureDeliveries"
        | "structureDeployment"
        | "structureDirectory"
        | "structureDocking"
        | "structureGuests"
        | "structureHangarViewMgr"
        | "structureJumpBridgeMgr"
        | "structureSettings"
        | "structureVulnerability" => match idx {
            0 => PyRep::Integer(STRUCTURE_ID),
            1 => PyRep::Integer(1),
            _ => PyRep::Integer(1),
        },
        "station" | "stationSvc" | "repairSvc" | "reprocessingSvc" | "insuranceSvc" => match idx {
            0 => PyRep::Integer(SHIP_ID),
            1 => PyRep::Integer(STATION_ID),
            _ => PyRep::Integer(1),
        },
        "invbroker" | "dogmaIM" | "ship" | "repackagingSvc" | "itemLocking" => match idx {
            0 if service == "invbroker" && method == "GetInventory" => PyRep::Integer(10_004),
            0 => PyRep::Integer(MODULE_ID),
            1 => PyRep::Integer(4), // Hangar flag
            _ => PyRep::Integer(1),
        },
        "marketProxy" => match idx {
            0 => PyRep::Integer(34), // Tritanium typeID
            1 => PyRep::Integer(1),
            _ => PyRep::Integer(1),
        },
        "contractProxy" => match idx {
            0 => PyRep::Integer(CONTRACT_ID),
            1 => PyRep::Integer(1),
            _ => PyRep::Integer(1),
        },
        "planetMgr" | "planetBaseBroker" | "planetOrbitalRegistryBroker" | "colonyResourcesMgr" => {
            match idx {
                0 => PyRep::Integer(PLANET_ID),
                1 => PyRep::Integer(SYSTEM_ID as i64),
                _ => PyRep::Integer(1),
            }
        }
        "agentMgr" | "missionMgr" | "missionTrackerMgr" => match idx {
            0 => PyRep::Integer(AGENT_ID),
            1 => PyRep::Integer(1),
            _ => PyRep::Integer(1),
        },
        "bookmark" | "accessGroupBookmarkMgr" => match idx {
            0 => PyRep::Integer(FOLDER_ID),
            1 => PyRep::Integer(BOOKMARK_ID),
            _ => PyRep::Integer(1),
        },
        "map" | "sovMgr" | "devIndexManager" | "fwWarzoneSolarsystem" | "insurgencySolarsystem"
        | "solarsystemInterferenceMgr" | "essMgr" | "dynamicBountyMgr"
        | "dynamicResourceCacheMgr" => match idx {
            0 => PyRep::Integer(SYSTEM_ID as i64),
            1 => PyRep::Integer(1),
            _ => PyRep::Integer(1),
        },
        "LPStoreMgr" | "LPSvc" => match idx {
            0 => PyRep::Integer(1_000_035),
            1 => PyRep::Integer(3_414),
            _ => PyRep::Integer(1),
        },
        _ => PyRep::Integer(1),
    }
}

fn build_candidate_arg_sets(
    service: &str,
    method: &str,
    arity: usize,
    arg_consts: &[Option<String>],
    arg_exprs: &[String],
) -> Vec<Vec<PyRep>> {
    if service == "miningScanMgr" && method == "perform_scan" {
        return vec![vec![PyRep::Integer(MODULE_ID)]];
    }
    if (service == "devIndexManager" && method == "GetDevelopmentIndicesForSystem")
        || (service == "sovMgr" && method == "GetSovHubFuelAccessGroup")
    {
        return vec![
            vec![PyRep::Integer(SOV_SYSTEM_ID as i64)],
            vec![PyRep::Integer(SYSTEM_ID as i64)],
        ];
    }
    if service == "sovMgr" && method == "DestroySkyhooks" {
        return vec![vec![PyRep::List(vec![PyRep::Integer(SKYHOOK_ID)])]];
    }
    if service == "beyonce" && method == "GetCapacityOfSiphon" {
        return vec![vec![PyRep::Integer(SIPHON_ID)]];
    }
    if service == "beyonce" && method == "GetContainerExpiryDate" {
        return vec![vec![PyRep::Integer(SPACE_CAN_ID)]];
    }
    if service == "invbroker" && method == "HasExistingPasswordSet" {
        return vec![
            vec![PyRep::Integer(1)],
            vec![PyRep::Integer(2)],
        ];
    }
    let mut base = Vec::with_capacity(arity);
    for i in 0..arity {
        if let Some(Some(c)) = arg_consts.get(i) {
            base.push(parse_const_repr(c));
        } else if let Some(expr) = arg_exprs.get(i) {
            if let Some(inferred) = arg_from_expr(expr, service, method, i) {
                base.push(inferred);
            } else {
                base.push(default_domain_arg(service, method, i));
            }
        } else {
            base.push(default_domain_arg(service, method, i));
        }
    }
    let mut candidates = vec![base.clone()];
    let first_inferred = arg_exprs
        .first()
        .and_then(|e| arg_from_expr(e, service, method, 0))
        .is_some();
    if arity > 0 && arg_consts.first().and_then(|x| x.as_ref()).is_none() && !first_inferred {
        for alt0 in [
            PyRep::Integer(CHAR_ID),
            PyRep::Integer(SHIP_ID),
            PyRep::Integer(HANGAR_ITEM_ID),
            PyRep::Integer(STATION_ID),
            PyRep::Integer(STRUCTURE_ID),
            PyRep::Integer(1),
            PyRep::String("Test".to_string()),
            PyRep::List(vec![PyRep::Integer(HANGAR_ITEM_ID)]),
        ] {
            let mut v = base.clone();
            v[0] = alt0;
            if !candidates.contains(&v) {
                candidates.push(v);
            }
        }
    }
    candidates
}

fn bind_for_service(
    ctx: &ServerContext,
    sess: &SessionState,
    service: &str,
    method: &str,
) -> Option<u64> {
    let obj_id = match service {
        "populationCap" | "skillMgr2" | "charMgr" | "jumpCloneSvc" | "crimewatch" => CHAR_ID,
        "beyonce" | "scanMgr" | "devIndexManager" | "posMgr" | "keeper" => SYSTEM_ID as i64,
        "dogmaIM" | "ship" => sess.ship_id.unwrap_or(SHIP_ID),
        "invbroker"
            if matches!(
                method,
                "ALSCConfigGet"
                    | "ALSCConfigSet"
                    | "ALSCLockItems"
                    | "ALSCLogGet"
                    | "ALSCUnlockItems"
                    | "HasExistingPasswordSet"
                    | "RetrievePassword"
                    | "SetPassword"
            ) =>
        {
            ALSC_CONTAINER_ID
        }
        "invbroker" | "station" | "corpStationMgr" | "repairSvc" | "reprocessingSvc"
        | "insuranceSvc" => sess
            .station_id
            .or(sess.structure_id)
            .unwrap_or(STATION_ID),
        "planetMgr" => PLANET_ID,
        "fleetObjectHandler" => FLEET_ID,
        "corpRegistry" | "corpmgr" => CORP_ID,
        "allianceRegistry" => ALLIANCE_ID,
        "warRegistry" | "warStatisticMgr" => WAR_ID,
        "contractProxy" => CONTRACT_ID,
        "structure" => STRUCTURE_ID,
        "agentMgr" => AGENT_ID,
        "trademgr" | "voucher" | "i2" => 1,
        _ => return None,
    };
    ctx.bind_object(sess, service, obj_id).ok()
}

#[derive(Clone, Copy, Debug)]
enum SessionProfile {
    DockedStation,
    InSpace,
    DockedStructure,
}

fn restore_session_profile(ctx: &ServerContext, sess: &mut SessionState, profile: SessionProfile) {
    let (station_id, structure_id) = match profile {
        SessionProfile::DockedStation => (Some(STATION_ID), None),
        SessionProfile::InSpace => (None, None),
        SessionProfile::DockedStructure => (None, Some(STRUCTURE_ID)),
    };
    sess.user_id = Some(1);
    sess.character_id = Some(CHAR_ID);
    sess.role = u64::MAX;
    sess.corporation_id = Some(CORP_ID);
    sess.alliance_id = Some(ALLIANCE_ID);
    sess.station_id = station_id;
    sess.structure_id = structure_id;
    sess.solar_system_id = Some(SYSTEM_ID);
    sess.constellation_id = Some(20_000_020);
    sess.region_id = Some(10_000_002);
    sess.ship_id = Some(SHIP_ID);
    sess.fleet_id = Some(FLEET_ID);
    eve_server::services::space_destiny::clear_session_change_timer(ctx, CHAR_ID);
    if let Some(sys_handle) = ctx.systems.get_handle(SYSTEM_ID) {
        sys_handle.clear_warp_tracking(SHIP_ID);
    }
    ctx.clear_ship_reactivation_delays(SHIP_ID);
    if ctx
        .cluster_state
        .read()
        .is_ok_and(|cs| cs.shutdown_in_progress)
    {
        if let Ok(mut cs) = ctx.cluster_state.write() {
            cs.shutdown_in_progress = false;
        }
    }
    let (expected_ship_location_id, expected_ship_flag) = match profile {
        SessionProfile::DockedStation => (STATION_ID, InventoryFlag::Hangar),
        SessionProfile::InSpace => (i64::from(SYSTEM_ID), InventoryFlag::None),
        SessionProfile::DockedStructure => (STRUCTURE_ID, InventoryFlag::Hangar),
    };
    let needs_db_sync = ctx.db.with_snapshot(|snap| {
        snap.characters.get(&CHAR_ID).is_some_and(|ch| {
            ch.station_id != station_id
                || ch.structure_id != structure_id
                || ch.solar_system_id != SYSTEM_ID
                || ch.active_ship_id != SHIP_ID
                || ch.corporation_id != CORP_ID
                || ch.alliance_id != Some(ALLIANCE_ID)
                || ch.fleet_id != Some(FLEET_ID)
        }) || snap.items.get(&SHIP_ID).is_some_and(|ship| {
            ship.location_id != expected_ship_location_id || ship.flag != expected_ship_flag
        })
            || snap.crimewatch_states.contains_key(&CHAR_ID)
            || snap.sp6_lifecycle.safe_logoffs.contains_key(&CHAR_ID)
            || snap.sp6_lifecycle.self_destructs.contains_key(&CHAR_ID)
            || snap.sp6_lifecycle.disconnected_ships.contains_key(&SHIP_ID)
            || snap.sp6_lifecycle.abyssal_sessions.contains_key(&CHAR_ID)
            || snap.sp6_lifecycle.pvp_timers_until.contains_key(&CHAR_ID)
            || snap.sp6_lifecycle.npc_timers_until.contains_key(&CHAR_ID)
            || snap
                .sp6_lifecycle
                .weapon_timers_until
                .contains_key(&CHAR_ID)
            || snap
                .sp6_lifecycle
                .criminal_timers_until
                .contains_key(&CHAR_ID)
    });
    if needs_db_sync {
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&CHAR_ID) {
                ch.station_id = station_id;
                ch.structure_id = structure_id;
                ch.solar_system_id = SYSTEM_ID;
                ch.active_ship_id = SHIP_ID;
                ch.corporation_id = CORP_ID;
                ch.alliance_id = Some(ALLIANCE_ID);
                ch.fleet_id = Some(FLEET_ID);
            }
            if let Some(ship) = snap.items.get_mut(&SHIP_ID) {
                ship.location_id = expected_ship_location_id;
                ship.flag = expected_ship_flag;
            }
            snap.crimewatch_states.remove(&CHAR_ID);
            snap.sp6_lifecycle.safe_logoffs.remove(&CHAR_ID);
            snap.sp6_lifecycle.self_destructs.remove(&CHAR_ID);
            snap.sp6_lifecycle.disconnected_ships.remove(&SHIP_ID);
            snap.sp6_lifecycle.abyssal_sessions.remove(&CHAR_ID);
            snap.sp6_lifecycle.pvp_timers_until.remove(&CHAR_ID);
            snap.sp6_lifecycle.npc_timers_until.remove(&CHAR_ID);
            snap.sp6_lifecycle.weapon_timers_until.remove(&CHAR_ID);
            snap.sp6_lifecycle.criminal_timers_until.remove(&CHAR_ID);
        });
    }
}

fn assert_world_invariants_before_reset(ctx: &ServerContext, rpc_key: &str) {
    let ratchet =
        eve_testkit::pre_check::WorldInvariantsRatchet::load_default().unwrap_or_default();
    let inv_snap = ctx.db.with_snapshot(|s| s.clone());
    let inv = eve_testkit::pre_check::check_world_invariants(&inv_snap, Some(&ctx.sde));
    let unexpected_inv: Vec<_> = inv
        .into_iter()
        .filter(|v| {
            !ratchet
                .allowed_invariant_violations
                .contains(&v.ratchet_id())
        })
        .collect();
    assert!(
        unexpected_inv.is_empty(),
        "Destructive RPC `{rpc_key}` violated world invariants before snapshot reset: {unexpected_inv:#?}"
    );
}

fn is_destructive_rpc(service: &str, method: &str) -> bool {
    let m = method.to_ascii_lowercase();
    matches!(
        (service, method),
        ("authentication", "Logout")
            | ("dogmaIM", "Overload")
            | ("userSvc", "UserLogOffCharacter")
            | ("charUnboundMgr", "DeleteCharacter" | "PrepareCharacterForDelete")
            | ("machoNet", "TerminateAllClients" | "GracefulShutdown")
            | ("sessionMgr", "EndAllGameSessions")
            | ("ship", "Eject" | "SelfDestruct" | "Undock")
            | ("entity", "CmdAbandonDrone" | "CmdReturnBay")
            | ("fighterMgr", "CmdAbandonFighter")
            | ("stationSvc", "Undock")
            | ("structureDocking", "Undock")
    ) || m.starts_with("delete")
        || m.starts_with("remove")
        || m.starts_with("destroy")
        || m.starts_with("leave")
        || m.starts_with("kick")
        || m.starts_with("abandon")
        || m.starts_with("reprocess")
        || m.starts_with("repackage")
        || m.starts_with("unanchor")
        || m.starts_with("abort")
        || m.starts_with("cancel")
        || m.starts_with("trash")
        || m.starts_with("extract")
}

fn prepare_contract_link_all_weapons_probe(ctx: &ServerContext) -> Option<i64> {
    let inserted = ctx.db.with_mut_snapshot(|snap| {
        let autocannon_count = snap
            .items
            .values()
            .filter(|it| {
                it.location_id == SHIP_ID
                    && it.type_id == 2889
                    && matches!(it.flag as u16, 27..=34)
            })
            .count();
        if autocannon_count >= 2 {
            return None;
        }
        snap.next_entity_id += 1;
        let second_cannon_id = snap.next_entity_id;
        snap.items.insert(
            second_cannon_id,
            InventoryItemRecord {
                item_id: second_cannon_id,
                type_id: 2889, // Second 200mm AutoCannon II for LinkAllWeapons InSpace probe
                owner_id: CHAR_ID,
                location_id: SHIP_ID,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        Some(second_cannon_id)
    });
    if inserted.is_some() {
        ctx.invalidate_ship_fitting(SHIP_ID);
    }
    inserted
}

fn cleanup_contract_link_all_weapons_probe(ctx: &ServerContext, extra_weapon_id: Option<i64>) {
    if let Some(id) = extra_weapon_id {
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&id);
            snap.weapon_banks.remove(&SHIP_ID);
        });
        ctx.invalidate_ship_fitting(SHIP_ID);
    }
}

struct AssistGuardTargetRestore {
    was_station_id: Option<i64>,
    was_structure_id: Option<i64>,
    was_solar_system_id: u32,
    was_active_ship_id: i64,
    was_ship_location_id: i64,
    was_ship_flag: InventoryFlag,
    was_fleet: Option<FleetRecord>,
}

async fn prepare_contract_assist_guard_target(
    ctx: &ServerContext,
) -> Option<AssistGuardTargetRestore> {
    const OTHER_SHIP_ID: i64 = 100_000_002;
    let restore = ctx.db.with_mut_snapshot(|snap| {
        let was_fleet = snap.fleets.get(&FLEET_ID).cloned();
        let fleet = snap.fleets.entry(FLEET_ID).or_insert_with(|| FleetRecord {
            fleet_id: FLEET_ID,
            boss_id: CHAR_ID,
            wings: vec![WING_ID],
            squads: vec![SQUAD_ID],
            free_move: true,
            is_registered: true,
            ..Default::default()
        });
        if !fleet.members.contains(&CHAR_ID) {
            fleet.members.push(CHAR_ID);
        }
        if !fleet.members.contains(&OTHER_CHAR_ID) {
            fleet.members.push(OTHER_CHAR_ID);
        }
        let ch = snap.characters.get_mut(&OTHER_CHAR_ID)?;
        let (was_ship_location_id, was_ship_flag) = snap
            .items
            .get(&OTHER_SHIP_ID)
            .map_or((STATION_ID, InventoryFlag::Hangar), |it| {
                (it.location_id, it.flag)
            });
        let prev = AssistGuardTargetRestore {
            was_station_id: ch.station_id,
            was_structure_id: ch.structure_id,
            was_solar_system_id: ch.solar_system_id,
            was_active_ship_id: ch.active_ship_id,
            was_ship_location_id,
            was_ship_flag,
            was_fleet,
        };
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = SYSTEM_ID;
        ch.active_ship_id = OTHER_SHIP_ID;
        if let Some(ship) = snap.items.get_mut(&OTHER_SHIP_ID) {
            ship.location_id = i64::from(SYSTEM_ID);
            ship.flag = InventoryFlag::None;
        }
        Some(prev)
    })?;
    let sys_handle = ctx.systems.get_or_spawn(SYSTEM_ID);
    let _ = sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: OTHER_SHIP_ID,
            type_id: 587,
            position: glam::DVec3::new(10_500.0, 20_000.0, 30_000.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.5,
            mass: 1_350_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    Some(restore)
}

async fn cleanup_contract_assist_guard_target(
    ctx: &ServerContext,
    restore: Option<AssistGuardTargetRestore>,
) {
    const OTHER_SHIP_ID: i64 = 100_000_002;
    let Some(prev) = restore else {
        return;
    };
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(fleet) = prev.was_fleet {
            snap.fleets.insert(FLEET_ID, fleet);
        } else {
            snap.fleets.remove(&FLEET_ID);
        }
        if let Some(ch) = snap.characters.get_mut(&OTHER_CHAR_ID) {
            ch.station_id = prev.was_station_id;
            ch.structure_id = prev.was_structure_id;
            ch.solar_system_id = prev.was_solar_system_id;
            ch.active_ship_id = prev.was_active_ship_id;
        }
        if let Some(ship) = snap.items.get_mut(&OTHER_SHIP_ID) {
            ship.location_id = prev.was_ship_location_id;
            ship.flag = prev.was_ship_flag;
        }
    });
    if let Some(sys_handle) = ctx.systems.get_handle(SYSTEM_ID) {
        let _ = sys_handle.remove_ball(OTHER_SHIP_ID).await;
    }
}

async fn reset_contract_space_drones_and_fighters(ctx: &ServerContext) {
    let sys_handle = ctx.systems.get_or_spawn(SYSTEM_ID);
    for (ball_id, type_id, pos) in [
        (SHIP_ID, 587_u32, glam::DVec3::new(10_000.0, 20_000.0, 30_000.0)),
        (SIPHON_ID, 33_477_u32, glam::DVec3::new(11_000.0, 20_000.0, 30_000.0)),
        (SPACE_CAN_ID, 23_u32, glam::DVec3::new(12_000.0, 20_000.0, 30_000.0)),
        (ACTIVE_DRONE_ID, 2_454_u32, glam::DVec3::new(13_500.0, 20_000.0, 30_000.0)),
        (ACTIVE_FIGHTER_ID, 23_057_u32, glam::DVec3::new(10_500.0, 20_000.0, 30_000.0)),
    ] {
        let _ = sys_handle
            .spawn_ball(eve_destiny::Ball {
                id: ball_id,
                type_id,
                position: pos,
                velocity: glam::DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.5,
                mass: 1_350_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            })
            .await;
    }
    let _ = sys_handle
        .set_ball_position(SHIP_ID, glam::DVec3::new(10_000.0, 20_000.0, 30_000.0))
        .await;
    let _ = sys_handle
        .set_ball_position(ACTIVE_DRONE_ID, glam::DVec3::new(13_500.0, 20_000.0, 30_000.0))
        .await;
    let _ = sys_handle.try_update_combat_state(SHIP_ID, |cs| {
        cs.is_cloaked = false;
        cs.is_tethered = false;
        cs.cloak_velocity_multiplier = None;
    });
    eve_server::services::drone_test_helpers::seed_active_drone(
        ctx,
        eve_server::services::combat_crimewatch::DroneSpaceState {
            ball_id: ACTIVE_DRONE_ID,
            drone_item_id: ACTIVE_DRONE_ID,
            type_id: 2_454,
            group_id: 100,
            owner_char_id: CHAR_ID,
            original_owner_char_id: CHAR_ID,
            parent_ship_id: SHIP_ID,
            solar_system_id: SYSTEM_ID,
            target_id: None,
            activity_state: 0,
            assist_char_id: None,
            guard_char_id: None,
            is_abandoned: false,
            is_sentry: false,
            bandwidth_used: 5.0,
            max_velocity: 2_600.0,
            optimal_range: 2_000.0,
            damage_vector: eve_destiny::DamageVector {
                em: 0.0,
                thermal: 20.0,
                kinetic: 0.0,
                explosive: 0.0,
            },
            shield_repair_amount: 0.0,
            armor_repair_amount: 0.0,
            hull_repair_amount: 0.0,
            web_speed_factor: 0.0,
            neut_amount: 0.0,
            ecm_strength: 0.0,
            tp_sig_bonus_pct: 0.0,
        },
    );
    eve_server::services::fighter_test_helpers::insert_active_fighter(
        ctx,
        ACTIVE_FIGHTER_ID,
        eve_server::router::ActiveFighterSquadron {
            ball_id: ACTIVE_FIGHTER_ID,
            item_id: ACTIVE_FIGHTER_ID,
            type_id: 23_057,
            owner_char_id: CHAR_ID,
            parent_ship_id: SHIP_ID,
            tube_index: 0,
            squadron_size: 9,
            target_id: None,
            is_abandoned: false,
            mwd_active: false,
        },
    );
}

#[tokio::test]
async fn test_all_client_rpc_call_sites_and_reply_shape_contracts() {
    let raw = std::fs::read_to_string(expectations_path()).expect("read client_expectations.json");
    let root: Value = serde_json::from_str(&raw).expect("parse client_expectations.json");
    let rpc_map = root["rpc"].as_object().expect("rpc map");

    let ctx = shared_comprehensive_ctx().await;

    let mut sess = SessionState::new(77_001);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(CHAR_ID)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("SelectCharacterID");

    // Spawn the active ship ball (plus deployed siphon, space container, active drone & active fighter) in Jita
    reset_contract_space_drones_and_fighters(&ctx).await;
    eve_server::services::pve_exploration::ensure_system_pve_sites_seeded(&ctx, SYSTEM_ID).await;

    let base_snapshot = ctx.db.with_snapshot(|snap| snap.clone());

    // Partition into non-destructive (read/query) first, then destructive/mutating second
    let mut non_destructive = Vec::new();
    let mut destructive = Vec::new();
    for (rpc_key, rpc_val) in rpc_map {
        if CLIENT_ONLY_PSEUDO_RPCS.contains(&rpc_key.as_str())
            || INTENTIONALLY_UNIMPLEMENTED_RPCS.contains(&rpc_key.as_str())
        {
            continue;
        }
        let Some((svc, meth)) = rpc_key.split_once('.') else {
            continue;
        };
        if is_destructive_rpc(svc, meth) {
            destructive.push((rpc_key.clone(), svc.to_string(), meth.to_string(), rpc_val));
        } else {
            non_destructive.push((rpc_key.clone(), svc.to_string(), meth.to_string(), rpc_val));
        }
    }

    let mut saw_unimplemented_rpcs = BTreeSet::new();
    let mut shape_violations = Vec::new();
    let mut succeeded_rpcs = BTreeSet::new();
    let mut all_emitted_notifs: Vec<(String, Vec<PyRep>)> = Vec::new();

    struct PendingSig {
        rpc_key: String,
        service: String,
        method: String,
        kw: HashMap<String, PyRep>,
        candidates: Vec<Vec<PyRep>>,
        effective_shape: serde_json::Map<String, Value>,
        destructive: bool,
    }

    let mut pending_sigs = Vec::new();
    for (rpc_key, service, method, rpc_val) in non_destructive.into_iter().chain(destructive) {
        let is_destr = is_destructive_rpc(&service, &method);
        let reply_shape = rpc_val["reply_shape"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let sites = rpc_val["call_sites"]
            .as_array()
            .cloned()
            .unwrap_or_default();

        // Deduplicate call-site signatures by (args_len, kwargs_keys, arg_consts, arg_exprs)
        let mut unique_sigs: BTreeMap<
            (usize, Vec<String>, Vec<Option<String>>, Vec<String>),
            Vec<String>,
        > = BTreeMap::new();
        for s in &sites {
            let arity = s["args"].as_u64().unwrap_or(0) as usize;
            let kwargs_keys: Vec<String> = s["kwargs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let arg_consts: Vec<Option<String>> = s["arg_consts"]
                .as_array()
                .map(|a| a.iter().map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let arg_exprs: Vec<String> = s["arg_exprs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| x.as_str().unwrap_or("?").to_string())
                        .collect()
                })
                .unwrap_or_default();
            let site_uses: Vec<String> = s["uses"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let key = (arity, kwargs_keys, arg_consts, arg_exprs);
            unique_sigs.entry(key).or_default().extend(site_uses);
        }
        if unique_sigs.is_empty() {
            unique_sigs.insert(
                (0, Vec::new(), Vec::new(), Vec::new()),
                Vec::new(),
            );
        }

        for ((arity, kwargs_keys, arg_consts, arg_exprs), site_uses) in unique_sigs {
            let mut kw = HashMap::new();
            for k in &kwargs_keys {
                if k != "?" {
                    let kw_val = arg_from_expr(k, &service, &method, 0)
                        .unwrap_or(PyRep::Integer(1));
                    kw.insert(k.clone(), kw_val);
                }
            }
            let candidates =
                build_candidate_arg_sets(&service, &method, arity, &arg_consts, &arg_exprs);
            let effective_shape = if rpc_key == "slash.SlashCmd" {
                let mut m = serde_json::Map::new();
                for u in &site_uses {
                    if let Some((p, op)) = u.split_once(' ') {
                        m.entry(p.to_string())
                            .or_insert_with(|| Value::Array(Vec::new()))
                            .as_array_mut()
                            .unwrap()
                            .push(Value::String(op.to_string()));
                    }
                }
                m
            } else {
                reply_shape.clone()
            };
            pending_sigs.push(PendingSig {
                rpc_key: rpc_key.clone(),
                service: service.clone(),
                method: method.clone(),
                kw,
                candidates,
                effective_shape,
                destructive: is_destr,
            });
        }
    }

    let total_unique_rpcs: BTreeSet<String> =
        pending_sigs.iter().map(|p| p.rpc_key.clone()).collect();
    let mut rpc_paths_checked: BTreeMap<String, usize> = BTreeMap::new();
    let mut rpc_non_vacuous: BTreeSet<String> = BTreeSet::new();

    // Multi-profile execution (strictly on client transport `Some("machoNet:26000")`, C-1 #912):
    // Pass 1: Docked in NPC Station
    // Pass 2: In Space (undocked with active ship ball)
    // Pass 3: Docked in Upwell Structure
    for profile in [
        SessionProfile::DockedStation,
        SessionProfile::InSpace,
        SessionProfile::DockedStructure,
    ] {
        let mut next_pending = Vec::new();
        for sig in pending_sigs {
            let mut sig_ok = false;
            for cand_args in &sig.candidates {
                ctx.release_session_rate_bucket(sess.session_id);
                restore_session_profile(&ctx, &mut sess, profile);
                if matches!(profile, SessionProfile::InSpace)
                    && matches!(sig.service.as_str(), "entity" | "fighterMgr" | "ship")
                {
                    reset_contract_space_drones_and_fighters(&ctx).await;
                }
                let temp_link_weapon_id = if matches!(profile, SessionProfile::InSpace)
                    && sig.rpc_key == "dogmaIM.LinkAllWeapons"
                {
                    prepare_contract_link_all_weapons_probe(&ctx)
                } else {
                    None
                };
                let assist_target_restore = if matches!(profile, SessionProfile::InSpace)
                    && matches!(sig.rpc_key.as_str(), "entity.CmdAssist" | "entity.CmdGuard")
                {
                    prepare_contract_assist_guard_target(&ctx).await
                } else {
                    None
                };
                let bound_id = bind_for_service(&ctx, &sess, &sig.service, &sig.method);
                let res = ctx
                    .dispatch_rpc(
                        &mut sess,
                        &sig.service,
                        bound_id,
                        &sig.method,
                        cand_args,
                        &sig.kw,
                        Some("machoNet:26000"),
                    )
                    .await;
                for (ev, nargs) in sess.drain_notifications() {
                    all_emitted_notifs.push((ev, nargs));
                }
                for n in ctx.drain_notifications_for_char(CHAR_ID) {
                    all_emitted_notifs.push((n.event, n.args));
                }

                match res {
                    Ok(rep) => {
                        succeeded_rpcs.insert(sig.rpc_key.clone());
                        sig_ok = true;
                        let sem = eve_testkit::client_contract::SemanticLookupContext {
                            sde: &ctx.sde,
                            db: &ctx.db,
                        };
                        let outcome = eve_testkit::client_contract::validate_reply_shape_with_metrics(
                            Some(&sem),
                            &sig.rpc_key,
                            &rep,
                            &sig.effective_shape,
                        );
                        *rpc_paths_checked.entry(sig.rpc_key.clone()).or_insert(0) +=
                            outcome.paths_checked;
                        if matches!(
                            outcome.classification(),
                            eve_testkit::client_contract::RpcValidationClass::Validated { .. }
                        ) {
                            rpc_non_vacuous.insert(sig.rpc_key.clone());
                        }
                        shape_violations.extend(outcome.violations);
                        if sig.destructive {
                            assert_world_invariants_before_reset(&ctx, &sig.rpc_key);
                            ctx.db
                                .with_mut_snapshot(|snap| *snap = base_snapshot.clone());
                            ctx.invalidate_ship_fitting(SHIP_ID);
                            reset_contract_space_drones_and_fighters(&ctx).await;
                        }
                    }
                    Err(e) if e.code == "UnimplementedRPC" => {
                        saw_unimplemented_rpcs.insert(sig.rpc_key.clone());
                    }
                    Err(_) => {}
                }
                cleanup_contract_assist_guard_target(&ctx, assist_target_restore).await;
                cleanup_contract_link_all_weapons_probe(&ctx, temp_link_weapon_id);
                if sig_ok {
                    break;
                }
            }
            if !sig_ok {
                next_pending.push(sig);
            }
        }
        pending_sigs = next_pending;
    }
    cleanup_isolated_bug_queue_dir(&ctx);

    let unimplemented_rpcs: BTreeSet<String> = saw_unimplemented_rpcs
        .into_iter()
        .filter(|k| !succeeded_rpcs.contains(k))
        .collect();

    // Validate all emitted notifications against `notify` expectations (both arity and `reads`)
    let notify_map = root["notify"].as_object().expect("notify map");
    let sem = eve_testkit::client_contract::SemanticLookupContext {
        sde: &ctx.sde,
        db: &ctx.db,
    };
    let mut notify_violations = Vec::new();
    for (ev, nargs) in &all_emitted_notifs {
        notify_violations.extend(
            eve_testkit::client_contract::validate_notification_contract(
                Some(&sem),
                notify_map,
                ev,
                nargs,
            ),
        );
    }

    let mut report = eve_testkit::client_contract::ContractSweepReport {
        expectations_version: root
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("unversioned-main")
            .to_string(),
        expectations_sha256: eve_proto::quasar::sha256_hex(raw.as_bytes()),
        ..Default::default()
    };
    for rpc_key in &total_unique_rpcs {
        if succeeded_rpcs.contains(rpc_key) {
            if rpc_non_vacuous.contains(rpc_key) {
                report.validated.insert(
                    rpc_key.clone(),
                    rpc_paths_checked.get(rpc_key).copied().unwrap_or(1),
                );
            } else {
                report.vacuous.insert(rpc_key.clone());
            }
        } else if unimplemented_rpcs.contains(rpc_key) {
            report.unimplemented.insert(rpc_key.clone());
        } else {
            report.domain_rejected.insert(rpc_key.clone());
        }
    }
    report.shape_violations = shape_violations;
    report.notify_violations = notify_violations;

    report.print_summary();
    for u in &report.unimplemented {
        println!("  [UNIMPLEMENTED] {u}");
    }
    for v in &report.shape_violations {
        println!("  [SHAPE VIOLATION] {v}");
    }
    for nv in &report.notify_violations {
        println!("  [NOTIFY VIOLATION] {nv}");
    }

    let ratchet = eve_testkit::client_contract::ClientContractRatchet::load_default()
        .expect("load client_contract_ratchet.json");
    ratchet
        .verify_expectations_integrity(raw.as_bytes(), &root)
        .expect("verify client_expectations.json version and sha256");
    ratchet
        .assert_sweep_report(&report)
        .expect("client contract sweep must satisfy ratchet");
    common::assert_teardown_invariants(&ctx);
}

#[tokio::test]
async fn test_destiny_ballpark_and_slim_item_client_contracts() {
    let raw = std::fs::read_to_string(expectations_path()).expect("read client_expectations.json");
    let root: Value = serde_json::from_str(&raw).expect("parse client_expectations.json");
    let destiny_map = root["destiny"].as_object().expect("destiny map");
    let slim_shape = destiny_map["ProcessBallAdd"]["param_shapes"]["slimItem"]
        .as_object()
        .expect("ProcessBallAdd slimItem shape");

    let ctx = shared_comprehensive_ctx().await;

    let mut sess = SessionState::new(77_101);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(CHAR_ID)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("SelectCharacterID");

    // Undock into space so ballpark state and destiny updates are generated
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "stationSvc",
            None,
            "Undock",
            &[],
            &HashMap::new(),
            None,
        )
        .await;
    let sys_handle = ctx.systems.get_or_spawn(SYSTEM_ID);
    let (_, set_state_bag, set_state_updates) = sys_handle
        .get_set_state(SHIP_ID)
        .await
        .expect("get_set_state");

    let beyonce_oid = ctx
        .bind_object(&sess, "beyonce", SYSTEM_ID as i64)
        .expect("bind beyonce");
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(beyonce_oid),
            "UpdateStateRequest",
            &[],
            &HashMap::new(),
            None,
        )
        .await;
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(beyonce_oid),
            "CmdGotoDirection",
            &[PyRep::Real(1.0), PyRep::Real(0.0), PyRep::Real(0.0)],
            &HashMap::new(),
            None,
        )
        .await;
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(beyonce_oid),
            "CmdSetSpeedFraction",
            &[PyRep::Real(0.75)],
            &HashMap::new(),
            None,
        )
        .await;
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(beyonce_oid),
            "CmdStop",
            &[],
            &HashMap::new(),
            None,
        )
        .await;

    let mut destiny_violations = Vec::new();
    let set_state_shape = destiny_map["SetState"]["param_shapes"]["bag"]
        .as_object()
        .expect("SetState bag shape");
    destiny_violations.extend(validate_reply_shape(
        &ctx,
        "destiny:Park.SetState[bag]",
        &set_state_bag,
        set_state_shape,
    ));

    // Validate every SlimItem in `set_state_bag.slims` against `Park.ProcessBallAdd`'s `slimItem` contract
    for slim in resolve_path(&set_state_bag, ".slims[]") {
        destiny_violations.extend(validate_reply_shape(
            &ctx,
            "destiny:Park.ProcessBallAdd[slimItem]",
            &slim,
            slim_shape,
        ));
    }

    // Collect all `DoDestinyUpdate` lists from `set_state_updates`, observer queue, and session notifications
    let mut update_lists = vec![set_state_updates];
    if let Ok((_, _, obs_updates)) = sys_handle.drain_observer_updates(SHIP_ID).await {
        update_lists.push(obs_updates);
    }
    for (ev, nargs) in sess.drain_notifications() {
        if ev == "DoDestinyUpdate" {
            if let Some(first) = nargs.into_iter().next() {
                update_lists.push(first);
            }
        }
    }
    for n in ctx.drain_notifications_for_char(CHAR_ID) {
        if n.event == "DoDestinyUpdate" {
            if let Some(first) = n.args.into_iter().next() {
                update_lists.push(first);
            }
        }
    }

    let mut validated_instructions = 0usize;
    for list_rep in &update_lists {
        let PyRep::List(entries) = list_rep else {
            continue;
        };
        for entry in entries {
            let PyRep::Tuple(pair) = entry else {
                destiny_violations.push(format!("DoDestinyUpdate entry is not 2-tuple: {entry:?}"));
                continue;
            };
            let Some(PyRep::Tuple(call_pair)) = pair.get(1) else {
                destiny_violations.push(format!(
                    "DoDestinyUpdate instruction is not (func_name, args): {entry:?}"
                ));
                continue;
            };
            let Some(func_name) = call_pair.first().and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(PyRep::Tuple(fargs) | PyRep::List(fargs)) = call_pair.get(1) else {
                continue;
            };
            let Some(dspec) = destiny_map.get(func_name) else {
                destiny_violations.push(format!(
                    "DoDestinyUpdate emitted unknown Park instruction `{func_name}`"
                ));
                continue;
            };
            validated_instructions += 1;
            let arity_min = dspec["arity_min"].as_u64().unwrap_or(0) as usize;
            let arity_max = dspec["arity_max"].as_u64().unwrap_or(usize::MAX as u64) as usize;
            if fargs.len() < arity_min || fargs.len() > arity_max {
                destiny_violations.push(format!(
                    "destiny:Park.{func_name}: emitted {} args, client expects {arity_min}..={arity_max} ({fargs:?})",
                    fargs.len()
                ));
                continue;
            }
            if let (Some(params), Some(pshapes)) = (
                dspec["params"].as_array(),
                dspec["param_shapes"].as_object(),
            ) {
                for (idx, pval) in params.iter().enumerate() {
                    if let Some(pname) = pval.as_str() {
                        if let (Some(pshape), Some(arg_val)) =
                            (pshapes.get(pname).and_then(|x| x.as_object()), fargs.get(idx))
                        {
                            destiny_violations.extend(validate_reply_shape(
                                &ctx,
                                &format!("destiny:Park.{func_name}[{pname}]"),
                                arg_val,
                                pshape,
                            ));
                        }
                    }
                }
            }
            if func_name == "AddBalls2" {
                if let Some(chunk) = fargs.first() {
                    for slim in resolve_path(chunk, "[1][][0]") {
                        let slim_obj = match slim {
                            PyRep::Dict(_) => PyRep::Object {
                                type_name: "foo.SlimItem".into(),
                                args: Box::new(slim),
                            },
                            other => other,
                        };
                        destiny_violations.extend(validate_reply_shape(
                            &ctx,
                            "destiny:AddBalls2->ProcessBallAdd[slimItem]",
                            &slim_obj,
                            slim_shape,
                        ));
                    }
                }
            }
        }
    }

    assert!(
        validated_instructions >= 3,
        "Expected at least 3 DoDestinyUpdate instructions to be validated, got {validated_instructions}"
    );
    assert!(
        destiny_violations.is_empty(),
        "Found destiny ballpark / SlimItem contract violations: {destiny_violations:#?}"
    );
}

#[tokio::test]
async fn test_quasar_public_gateway_client_contracts() {
    use eve_proto::quasar::{
        EvePublicRequest, EvePublicResponse, GoogleAny, WireMessage, TYPE_GOOGLEAPIS_PREFIX,
    };

    fn extract_created_uuid(rsp: &EvePublicResponse, label: &str) -> [u8; 16] {
        assert_eq!(
            rsp.status_code, 200,
            "Pre-seeding `{label}` failed with {}: {}",
            rsp.status_code, rsp.status_message
        );
        let payload = rsp
            .payload
            .as_ref()
            .unwrap_or_else(|| panic!("`{label}` CreateResponse missing payload"));
        let outer = WireMessage::decode(&payload.value)
            .unwrap_or_else(|e| panic!("decode `{label}` CreateResponse: {e}"));
        let ident_bytes = outer
            .fields
            .iter()
            .find(|f| f.field_number == 1)
            .and_then(|f| f.value.as_bytes())
            .unwrap_or_else(|| panic!("`{label}` CreateResponse missing field 1 Identifier"));
        let inner = WireMessage::decode(ident_bytes)
            .unwrap_or_else(|e| panic!("decode `{label}` Identifier: {e}"));
        let uuid_bytes = inner
            .fields
            .iter()
            .find(|f| f.field_number == 1)
            .and_then(|f| f.value.as_bytes())
            .unwrap_or_else(|| panic!("`{label}` Identifier missing field 1 uuid"));
        <[u8; 16]>::try_from(uuid_bytes)
            .unwrap_or_else(|_| panic!("`{label}` uuid must be 16 bytes, got {}", uuid_bytes.len()))
    }

    let ctx = shared_comprehensive_ctx().await;
    common::ensure_quasar_tap_hook_installed(&ctx);

    let mut sess = SessionState::new(77_201);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(CHAR_ID)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("SelectCharacterID");

    let handler_names: Vec<String> = {
        let guard = ctx
            .quasar_gateway
            .handlers
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut keys: Vec<String> = guard.keys().cloned().collect();
        keys.sort();
        keys
    };
    assert!(
        handler_names.len() >= 100,
        "Expected >= 100 registered Quasar handlers, got {}",
        handler_names.len()
    );

    let now_unix = ctx.now_unix();
    let build_msg = |type_name: &str| {
        eve_proto::pb::message_with_registry(Arc::clone(&ctx.quasar_gateway.descriptors), type_name)
    };
    let send_quasar = |req_type: &str, value: Vec<u8>| {
        let req = EvePublicRequest {
            correlation_uuid: b"contract-test-01".to_vec(),
            payload: Some(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{req_type}"),
                value,
            }),
            application_instance_uuid: b"contract-app-001".to_vec(),
            ..Default::default()
        };
        let mut rsp = ctx
            .quasar_gateway
            .handle_public_request(&sess, &req, None, false, now_unix);
        eve_quasar_grpc::quasar_grpc::normalize_quasar_client_response(
            &ctx.quasar_gateway.descriptors,
            &mut rsp,
        );
        rsp
    };

    let skill_type_id = ctx
        .sde
        .types
        .iter()
        .filter(|(_, info)| info.published && info.category_id == 16)
        .map(|(&id, _)| id)
        .min()
        .unwrap_or(3300);
    let region_id = ctx.sde.regions.keys().copied().min().unwrap_or(10_000_002);
    let constellation_id = ctx
        .sde
        .constellations
        .keys()
        .copied()
        .min()
        .unwrap_or(20_000_020);
    let solar_system_id = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .min()
        .unwrap_or(30_000_142);

    // Pre-seed one kept skill plan, two disposable plans (deleted by legacy and character
    // DeleteRequest sweeps), and two milestones on the kept plan so every `#936` skill-plan
    // handler executes cleanly regardless of alphabetical sweep order.
    let keep_plan_uuid = extract_created_uuid(
        &send_quasar(
            "eve_public.character.skill.plan.CreateRequest",
            build_msg("eve_public.character.skill.plan.CreateRequest")
                .set("skill_plan.name", "Sweep Kept Skill Plan")
                .set(
                    "skill_plan.description",
                    "Kept plan for Quasar contract sweep",
                )
                .add_with("skill_plan.skill_requirements", |req| {
                    req.set("skill_type.sequential", skill_type_id as u64)
                        .set("level", 3u32)
                })
                .must_encode(),
        ),
        "eve_public.character.skill.plan.CreateRequest (kept)",
    );
    let del_legacy_plan_uuid = extract_created_uuid(
        &send_quasar(
            "eve_public.skill.plan.CreateRequest",
            build_msg("eve_public.skill.plan.CreateRequest")
                .set("skill_plan.name", "Sweep Disposable Legacy Plan")
                .set(
                    "skill_plan.description",
                    "Disposable plan for legacy DeleteRequest",
                )
                .must_encode(),
        ),
        "eve_public.skill.plan.CreateRequest (disposable)",
    );
    let del_char_plan_uuid = extract_created_uuid(
        &send_quasar(
            "eve_public.character.skill.plan.CreateRequest",
            build_msg("eve_public.character.skill.plan.CreateRequest")
                .set("skill_plan.name", "Sweep Disposable Char Plan")
                .set(
                    "skill_plan.description",
                    "Disposable plan for character DeleteRequest",
                )
                .must_encode(),
        ),
        "eve_public.character.skill.plan.CreateRequest (disposable)",
    );
    let keep_milestone_uuid = extract_created_uuid(
        &send_quasar(
            "eve_public.character.skill.plan.milestone.CreateRequest",
            build_msg("eve_public.character.skill.plan.milestone.CreateRequest")
                .set("milestone.skill_plan.uuid", keep_plan_uuid)
                .set(
                    "milestone.skill.skill_type.sequential",
                    skill_type_id as u64,
                )
                .set("milestone.skill.level", 3u32)
                .set("milestone.description", "Sweep Kept Milestone")
                .must_encode(),
        ),
        "eve_public.character.skill.plan.milestone.CreateRequest (kept)",
    );
    let del_milestone_uuid = extract_created_uuid(
        &send_quasar(
            "eve_public.character.skill.plan.milestone.CreateRequest",
            build_msg("eve_public.character.skill.plan.milestone.CreateRequest")
                .set("milestone.skill_plan.uuid", keep_plan_uuid)
                .set(
                    "milestone.skill.skill_type.sequential",
                    skill_type_id as u64,
                )
                .set("milestone.skill.level", 2u32)
                .set("milestone.description", "Sweep Disposable Milestone")
                .must_encode(),
        ),
        "eve_public.character.skill.plan.milestone.CreateRequest (disposable)",
    );
    if let Ok(mut q) = ctx.quasar_gateway.pending_notices.write() {
        q.clear();
    }

    let mut gateway_violations = Vec::new();
    let mut tap_violations = Vec::new();
    let mut tapped_handlers = BTreeSet::new();
    let mut untapped_handlers: BTreeMap<String, (u32, String)> = BTreeMap::new();

    for req_type in &handler_names {
        let payload_bytes = match req_type.as_str() {
            "eve_public.skill.plan.CreateRequest"
            | "eve_public.character.skill.plan.CreateRequest" => build_msg(req_type)
                .set("skill_plan.name", "Sweep Ephemeral Plan")
                .set(
                    "skill_plan.description",
                    "Created during Quasar contract sweep",
                )
                .add_with("skill_plan.skill_requirements", |req| {
                    req.set("skill_type.sequential", skill_type_id as u64)
                        .set("level", 3u32)
                })
                .must_encode(),
            "eve_public.skill.plan.DeleteRequest" => build_msg(req_type)
                .set("skill_plan.uuid", del_legacy_plan_uuid)
                .must_encode(),
            "eve_public.character.skill.plan.DeleteRequest" => build_msg(req_type)
                .set("skill_plan.uuid", del_char_plan_uuid)
                .must_encode(),
            "eve_public.skill.plan.GetRequest"
            | "eve_public.skill.plan.SetActiveRequest"
            | "eve_public.character.skill.plan.GetRequest"
            | "eve_public.character.skill.plan.GetSharedRequest"
            | "eve_public.character.skill.plan.SetActiveRequest"
            | "eve_public.character.skill.plan.milestone.GetAllRequest" => build_msg(req_type)
                .set("skill_plan.uuid", keep_plan_uuid)
                .must_encode(),
            "eve_public.character.skill.plan.SetNameRequest" => build_msg(req_type)
                .set("skill_plan.uuid", keep_plan_uuid)
                .set("name", "Sweep Renamed Skill Plan")
                .must_encode(),
            "eve_public.character.skill.plan.SetDescriptionRequest" => build_msg(req_type)
                .set("skill_plan.uuid", keep_plan_uuid)
                .set("description", "Sweep Updated Skill Plan Description")
                .must_encode(),
            "eve_public.character.skill.plan.SetSkillRequirementsRequest" => build_msg(req_type)
                .set("skill_plan.uuid", keep_plan_uuid)
                .add_with("requirements", |req| {
                    req.set("skill_type.sequential", skill_type_id as u64)
                        .set("level", 4u32)
                })
                .must_encode(),
            "eve_public.character.skill.plan.milestone.CreateRequest" => build_msg(req_type)
                .set("milestone.skill_plan.uuid", keep_plan_uuid)
                .set(
                    "milestone.skill.skill_type.sequential",
                    skill_type_id as u64,
                )
                .set("milestone.skill.level", 4u32)
                .set("milestone.description", "Sweep Ephemeral Milestone")
                .must_encode(),
            "eve_public.character.skill.plan.milestone.DeleteRequest" => build_msg(req_type)
                .set("milestone.uuid", del_milestone_uuid)
                .must_encode(),
            "eve_public.character.skill.plan.milestone.SetDescriptionRequest" => {
                build_msg(req_type)
                    .set("identifier.uuid", keep_milestone_uuid)
                    .set("description", "Sweep Updated Milestone Description")
                    .must_encode()
            }
            "eve.skilltype.GetRequest" => build_msg(req_type)
                .set("type.sequential", skill_type_id as u64)
                .must_encode(),
            "eve.skill.character.api.GetLevelRequest" => build_msg(req_type)
                .set("character.sequential", CHAR_ID as u32)
                .set("skill.sequential", skill_type_id as u64)
                .must_encode(),
            "eve.character.implant.GetActiveImplantsByCharacterRequest" => build_msg(req_type)
                .set("character.sequential", CHAR_ID as u32)
                .must_encode(),
            "eve.constellation.GetRequest" => build_msg(req_type)
                .set("constellation.sequential", constellation_id as u64)
                .must_encode(),
            "eve.region.GetRequest" => build_msg(req_type)
                .set("region.sequential", region_id as u64)
                .must_encode(),
            "eve_public.solarsystem.api.GetRequest" => build_msg(req_type)
                .set("solar_system.sequential", solar_system_id as u64)
                .must_encode(),
            _ => Vec::new(),
        };

        let rsp = send_quasar(req_type, payload_bytes);
        if rsp.status_code == 500
            || rsp
                .status_message
                .starts_with("Unknown Quasar protobuf message type")
            || rsp.status_message.starts_with("Quasar handler for ")
        {
            untapped_handlers.insert(
                req_type.clone(),
                (rsp.status_code, rsp.status_message.clone()),
            );
            gateway_violations.push(format!(
                "Quasar request `{req_type}` returned unexpected status {} ({})",
                rsp.status_code, rsp.status_message
            ));
            continue;
        }
        if rsp.status_code == 200 {
            tapped_handlers.insert(req_type.clone());
            let notice_anys: Vec<GoogleAny> = ctx
                .quasar_gateway
                .pending_notices
                .write()
                .map(|mut q| q.drain(..).map(|(_, n)| n).collect())
                .unwrap_or_default();
            tap_violations.extend(common::tap_quasar_exchange(
                &ctx,
                req_type,
                &rsp,
                &notice_anys,
            ));
        } else {
            untapped_handlers.insert(
                req_type.clone(),
                (rsp.status_code, rsp.status_message.clone()),
            );
        }
    }

    let tap_ratchet = eve_testkit::quasar_tap::QuasarTapRatchet::load_default()
        .expect("load quasar_tap_ratchet.json");
    println!(
        "=== QUASAR CONTRACT REPORT: registered_handlers={}, tapped_200={}, untapped_non200={}, gateway_violations={}, tap_violations={} ===",
        handler_names.len(),
        tapped_handlers.len(),
        untapped_handlers.len(),
        gateway_violations.len(),
        tap_violations.len()
    );
    if !untapped_handlers.is_empty() {
        let untapped_list: Vec<String> = untapped_handlers
            .iter()
            .map(|(name, (code, msg))| format!("{name} ({code}: {msg})"))
            .collect();
        println!(
            "=== G-06 UNTAPPED QUASAR HANDLERS ({}): {:?} ===",
            untapped_list.len(),
            untapped_list
        );
    }
    assert!(
        gateway_violations.is_empty(),
        "Found Quasar Public Gateway contract violations: {gateway_violations:#?}"
    );
    eve_testkit::quasar_tap::assert_quasar_tap_ratchet(&tap_violations, &tap_ratchet)
        .expect("Quasar Public Gateway tap must satisfy ratchet");

    assert_eq!(
        tapped_handlers.len() + untapped_handlers.len(),
        handler_names.len(),
        "G3 sweep accounting must partition all registered Quasar handlers"
    );
    const QUASAR_TAPPED_FLOOR: usize = 180;
    assert!(
        tapped_handlers.len() >= QUASAR_TAPPED_FLOOR,
        "Expected >= {QUASAR_TAPPED_FLOOR} Quasar handlers to return 200 and undergo payload tapping, got {} (untapped={:?})",
        tapped_handlers.len(),
        untapped_handlers.keys().collect::<Vec<_>>()
    );

    const SKILL_PLAN_936_ENDPOINTS: &[&str] = &[
        "eve_public.skill.plan.DeleteRequest",
        "eve_public.skill.plan.SetActiveRequest",
        "eve_public.character.skill.plan.SetActiveRequest",
        "eve_public.character.skill.plan.SetNameRequest",
        "eve_public.character.skill.plan.SetDescriptionRequest",
        "eve_public.character.skill.plan.SetSkillRequirementsRequest",
        "eve_public.character.skill.plan.DeleteRequest",
        "eve_public.character.skill.plan.milestone.DeleteRequest",
        "eve_public.character.skill.plan.milestone.SetDescriptionRequest",
    ];
    let untapped_936: Vec<(&str, Option<&(u32, String)>)> = SKILL_PLAN_936_ENDPOINTS
        .iter()
        .copied()
        .filter(|ep| !tapped_handlers.contains(*ep))
        .map(|ep| (ep, untapped_handlers.get(ep)))
        .collect();
    assert!(
        untapped_936.is_empty(),
        "G-06 regression: `#936` skill-plan endpoints were left untapped in sweep: {untapped_936:#?}"
    );

    let untapped_skill_plans: Vec<(&String, Option<&(u32, String)>)> = handler_names
        .iter()
        .filter(|h| {
            h.starts_with("eve_public.skill.plan.")
                || h.starts_with("eve_public.character.skill.plan.")
        })
        .filter(|h| !tapped_handlers.contains(*h))
        .map(|h| (h, untapped_handlers.get(h)))
        .collect();
    assert!(
        untapped_skill_plans.is_empty(),
        "All registered `eve_public.{{,character.}}skill.plan.*` endpoints must be tapped with 200: {untapped_skill_plans:#?}"
    );

    let tapped_endpoints = ctx.quasar_gateway.tapped_quasar_endpoints();
    let untapped_endpoints = ctx.quasar_gateway.untapped_quasar_endpoints();
    let uncovered_handlers: Vec<&String> = handler_names
        .iter()
        .filter(|h| !tapped_endpoints.contains_key(*h))
        .collect();
    println!(
        "=== G-06 QUASAR LIVE TAP FLOOR: tapped_unique={}, handler_count={}, uncovered={}, untapped={} ===",
        tapped_endpoints.len(),
        handler_names.len(),
        uncovered_handlers.len(),
        untapped_endpoints.len()
    );
    assert!(
        tapped_endpoints.len() >= 100 && tapped_endpoints.len() >= handler_names.len(),
        "Expected >= max(100, {}) live-tapped Quasar endpoints, got {}",
        handler_names.len(),
        tapped_endpoints.len()
    );
    assert!(
        uncovered_handlers.is_empty(),
        "Registered Quasar handlers bypassed live tap hook: {uncovered_handlers:#?}"
    );
    assert!(
        untapped_endpoints.is_empty(),
        "handle_public_request executed without tap hook installed: {untapped_endpoints:#?}"
    );
    common::assert_teardown_invariants(&ctx);
}

#[tokio::test]
async fn test_world_invariants_and_persist_reload_equivalence_guard_908() {
    let demo_repo = eve_db::WorldRepository::with_demo_seed();
    let sde = shared_sde();
    eve_testkit::pre_check::assert_world_and_pre_guards(&demo_repo, Some(&sde), true);

    let comp_ctx = shared_comprehensive_ctx().await;
    {
        let _guard = common::teardown_guard(&comp_ctx);
    }
    {
        let corrupted = shared_comprehensive_ctx().await;
        let _opt_out_guard = common::teardown_guard(&corrupted).opt_out_for_intentional_corruption();
        corrupted.db.inject_unpersisted_mutation_for_test(|snap| {
            if let Some(ch) = snap.characters.values_mut().next() {
                ch.security_status = 9.99;
            }
        });
    }
    let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let corrupted_sync = eve_db::WorldRepository::with_demo_seed();
        let ctx_p = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::new(corrupted_sync)).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
        isolate_bug_queue_dir(&ctx_p);
        let _guard = common::teardown_guard(&ctx_p);
        ctx_p.db.inject_unpersisted_mutation_for_test(|snap| {
            if let Some(ch) = snap.characters.values_mut().next() {
                ch.security_status = 9.99;
            }
        });
        panic!("simulated test failure");
    }));
    assert!(panic_res.is_err());
    common::assert_teardown_invariants(&comp_ctx);
}

#[tokio::test]
async fn test_v24_live_client_bug_report_regressions_330_to_352() {
    // parity: rpc:RWManager.solarsystem_contains_rw_instances
    eve_testkit::attest(&["rpc:RWManager.solarsystem_contains_rw_instances"]);
    let ctx = shared_demo_ctx();
    common::pin_clock(&ctx);

    let mut sess = SessionState::new(77_301);
    sess.address = "127.0.0.1:54321".into();
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let kw = HashMap::new();
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(CHAR_ID)],
        &kw,
        Some("machoNet:26000"),
    )
    .await
    .expect("SelectCharacterID");

    // 1. #333: BugReportingService IPv6 loopback normalization
    let cfg_map = eve_server::bug_reporting::build_client_global_config(&ctx, Some("::1"));
    let url_opt = cfg_map
        .get("bugReporting_BugReportServer")
        .and_then(|v| v.as_str());
    assert!(
        url_opt.is_none_or(|u| u.starts_with("http://127.0.0.1:")),
        "IPv6 loopback hint must normalize to 127.0.0.1, got {url_opt:?}"
    );

    // 2. #330, #336: storeManager auto-seeds on live client session and normalizes to PyRep::Dict on machoNet:26000
    for method in ["get_categories", "get_products", "get_offers"] {
        let rep = ctx
            .dispatch_rpc(
                &mut sess,
                "storeManager",
                None,
                method,
                &[PyRep::Integer(4)],
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .expect(method);
        let PyRep::List(items) = rep else {
            panic!("storeManager.{method} must return non-empty List, got {rep:?}");
        };
        assert!(
            !items.is_empty(),
            "storeManager.{method} must not be empty for live client"
        );
        assert!(
            matches!(items.first(), Some(PyRep::Dict(_))),
            "storeManager.{method} items on machoNet:26000 must be PyRep::Dict for VGS json subscripting"
        );
    }

    // 3. #338: alert.GetLogModeForError with Dict input returns (Dict, Dict)
    let log_mode_rsp = ctx
        .dispatch_rpc(
            &mut sess,
            "alert",
            None,
            "GetLogModeForError",
            &[PyRep::Dict(vec![(PyRep::Integer(12345), PyRep::None)])],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("alert.GetLogModeForError");
    match log_mode_rsp {
        PyRep::Tuple(items) if items.len() == 2 => {
            assert!(matches!(items[0], PyRep::Dict(_)));
            assert!(matches!(items[1], PyRep::Dict(_)));
        }
        other => panic!("Expected (Dict, Dict) from alert.GetLogModeForError, got {other:?}"),
    }

    // 4. #334, #339-#341, #344, #347, #350-#352: /whoami, /setskill, and 9-field OnServerSkillsChanged KeyVal
    sess.role = eve_db::service_roles::ROLE_GM_DEFAULT;
    let whoami_rsp = ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/whoami".into())],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("/whoami");
    assert!(
        whoami_rsp
            .as_str()
            .is_some_and(|s| s.contains("charID=90000001")),
        "/whoami must include charID: {whoami_rsp:?}"
    );

    let _ = sess.drain_notifications();
    let _ = ctx.drain_notifications_for_char(CHAR_ID);
    ctx.dispatch_rpc(
        &mut sess,
        "slash",
        None,
        "SlashCmd",
        &[PyRep::String("/setskill me 3300 4".into())],
        &kw,
        Some("machoNet:26000"),
    )
    .await
    .expect("/setskill");
    let mut notifs = sess.drain_notifications();
    for n in ctx.drain_notifications_for_char(CHAR_ID) {
        notifs.push((n.event, n.args));
    }
    let skill_ev = notifs
        .iter()
        .find(|(ev, _)| ev == "OnServerSkillsChanged")
        .expect("OnServerSkillsChanged must be emitted by /setskill");
    assert_eq!(skill_ev.1.len(), 3);
    if let PyRep::Dict(entries) = &skill_ev.1[0] {
        let info = &entries[0].1;
        for req_field in [
            "typeID",
            "skillLevel",
            "trainedSkillLevel",
            "effectiveSkillLevel",
            "activeSkillLevel",
            "virtualSkillLevel",
            "skillPoints",
            "trainedSkillPoints",
            "skillRank",
        ] {
            assert!(
                info.dict_get(req_field).is_some(),
                "OnServerSkillsChanged skillInfo missing `{req_field}`: {info:?}"
            );
        }
    } else {
        panic!("Expected Dict in OnServerSkillsChanged arg0");
    }

    // 5. #335, #337, #342, #343, #345, #346: Undock -> GetSystemScanMgr (SubStruct) -> ConeScan (radians) -> WarpTo (6-tuple) -> CmdDock
    ctx.advance_secs(11);
    ctx.dispatch_rpc(
        &mut sess,
        "stationSvc",
        None,
        "Undock",
        &[PyRep::Integer(STATION_ID)],
        &kw,
        Some("machoNet:26000"),
    )
    .await
    .expect("Undock");
    ctx.advance_secs(11);

    let scan_mgr_sub = ctx
        .dispatch_rpc(
            &mut sess,
            "scanMgr",
            None,
            "GetSystemScanMgr",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("scanMgr.GetSystemScanMgr");
    assert!(
        matches!(scan_mgr_sub, PyRep::SubStruct(_)),
        "scanMgr.GetSystemScanMgr on machoNet:26000 must return bound PyRep::SubStruct, got {scan_mgr_sub:?}"
    );
    let cone_res = ctx
        .dispatch_rpc(
            &mut sess,
            "scanMgr",
            None,
            "ConeScan",
            &[
                PyRep::Real(std::f64::consts::TAU),
                PyRep::Real(2_147_483_647_000.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(1.0),
            ],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("scanMgr.ConeScan");
    assert!(matches!(cone_res, PyRep::List(_)));

    let warp_py = eve_destiny::wire::encode_destiny_event(
        1,
        &eve_destiny::DestinyEvent::WarpTo {
            ball_id: sess.ship_id.unwrap_or(SHIP_ID),
            destination: [100_000.0, 200_000.0, 300_000.0],
            warp_speed_au_s: 3.0,
        },
        None,
    );
    if let PyRep::Tuple(outer) = warp_py {
        if let PyRep::Tuple(items) = &outer[1] {
            if let PyRep::Tuple(args) = &items[1] {
                assert_eq!(
                    args.len(),
                    6,
                    "DestinyEvent::WarpTo must marshal 6 arguments (ballID, x, y, z, stopDist, warpSpeed)"
                );
            } else {
                panic!("Expected Tuple args in WarpTo");
            }
        }
    }

    let _ = sess.drain_notifications();
    let _ = ctx.drain_notifications_for_char(CHAR_ID);
    let active_ship_id = sess.ship_id.unwrap_or(SHIP_ID);
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        None,
        "CmdDock",
        &[
            PyRep::Integer(STATION_ID),
            PyRep::Integer(active_ship_id),
        ],
        &kw,
        Some("machoNet:26000"),
    )
    .await
    .expect("beyonce.CmdDock");
    assert_eq!(sess.station_id, Some(STATION_ID));
    let mut dock_notifs = sess.drain_notifications();
    for n in ctx.drain_notifications_for_char(CHAR_ID) {
        dock_notifs.push((n.event, n.args));
    }
    assert!(
        dock_notifs.iter().any(|(ev, _)| ev == "OnDockingAccepted"),
        "beyonce.CmdDock must emit OnDockingAccepted"
    );
    assert!(
        dock_notifs.iter().any(|(ev, _)| ev == "OnSessionChanged"),
        "beyonce.CmdDock must emit OnSessionChanged"
    );

    let user_err = eve_machonet::wrapped_user_error_body(6, "DockingRequestDenied: Too far");
    if let PyRep::Tuple(outer) = user_err {
        if let PyRep::Tuple(inner) = &outer[2] {
            if let PyRep::SubStream(sub) = &inner[0] {
                if let PyRep::ObjectEx { header, .. } = sub.as_ref() {
                    if let PyRep::Tuple(hdr) = header.as_ref() {
                        assert_eq!(
                            hdr[0].as_str(),
                            Some("eveexceptions.UserError"),
                            "Domain RPC errors must wrap as eveexceptions.UserError"
                        );
                    }
                }
            }
        }
    }

    // 6. #353: In-space reconnect (`SelectCharacterID` -> 1Hz tick -> `beyonce.MachoBindObject`)
    // must always emit `SetState` at index 0 of `DoDestinyUpdate` (`state[0][1][0] == "SetState"`),
    // even when stopping an emergency return-warp queues `DestinyEvent::Stop` before `push_set_state`.
    ctx.advance_secs(11);
    ctx.dispatch_rpc(
        &mut sess,
        "stationSvc",
        None,
        "Undock",
        &[PyRep::Integer(STATION_ID)],
        &kw,
        Some("machoNet:26000"),
    )
    .await
    .expect("Undock for #353");
    let undocked_ship_id = sess.ship_id.expect("ship_id in space");
    let undocked_sys_id = sess.solar_system_id.expect("solar_system_id in space");
    let sys_handle = ctx.systems.get_or_spawn(undocked_sys_id);
    // Simulate disconnect emergency warp + reconnect return-warp active when `beyonce.MachoBindObject` runs:
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.observer_events.remove(&undocked_ship_id);
            let cur_pos = bp
                .balls
                .get(&undocked_ship_id)
                .map(|b| b.position)
                .unwrap_or(glam::DVec3::ZERO);
            let _ = bp.set_mode(
                undocked_ship_id,
                eve_destiny::MovementMode::new_warp(
                    cur_pos,
                    cur_pos + glam::DVec3::new(500_000.0, 0.0, 0.0),
                    3.0,
                ),
            );
            // Simulate 1Hz tick draining the pre-bind `observer_events` before `beyonce.MachoBindObject`
            bp.observer_events.remove(&undocked_ship_id);
        })
        .await;
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        None,
        "MachoBindObject",
        &[PyRep::Integer(undocked_sys_id as i64), PyRep::None],
        &kw,
        Some("machoNet:26000"),
    )
    .await
    .expect("beyonce.MachoBindObject on in-space reconnect");
    let (_tick, obs_evs, updates_pyrep) = sys_handle
        .drain_observer_updates(undocked_ship_id)
        .await
        .expect("drain_observer_updates after MachoBindObject");
    assert!(
        matches!(
            obs_evs.first(),
            Some(eve_destiny::DestinyEvent::SetState { observer_ball_id }) if *observer_ball_id == undocked_ship_id
        ),
        "#353: SetState must be at index 0 of observer_events after MachoBindObject stops emergency return-warp, got {obs_evs:?}"
    );
    if let PyRep::List(entries) = &updates_pyrep {
        let first_action = entries
            .first()
            .and_then(|e| match e {
                PyRep::Tuple(t) => t.get(1),
                _ => None,
            })
            .and_then(|a| match a {
                PyRep::Tuple(t) => t.first(),
                _ => None,
            })
            .and_then(|n| n.as_str());
        assert_eq!(
            first_action,
            Some("SetState"),
            "#353: V24.01 michelle.Park.FlushState & RealFlushState require state[0][1][0] == 'SetState' at index 0, got {updates_pyrep:?}"
        );
    } else {
        panic!("Expected PyRep::List from drain_observer_updates");
    }

    // Verify NPC entity SlimItem (`category_id == 11`) includes standing thresholds required by
    // `spacecomponents/client/components/entitystandings.pyj:63`.
    let npc_ball = eve_destiny::Ball {
        id: 800_000_001,
        type_id: 4025,
        position: glam::DVec3::ZERO,
        velocity: glam::DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 553.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    let npc_slim = eve_destiny::wire::slim_item_dict(
        &npc_ball,
        &eve_destiny::SlimItemMeta {
            group_id: 523,
            category_id: 11,
            owner_id: 1000125,
            ..Default::default()
        },
    );
    assert_eq!(
        npc_slim.dict_get("hostile_response_threshold"),
        Some(&PyRep::Real(11.0)),
        "#353: NPC SlimItem must include hostile_response_threshold"
    );
    assert_eq!(
        npc_slim.dict_get("friendly_response_threshold"),
        Some(&PyRep::Real(11.0)),
        "#353: NPC SlimItem must include friendly_response_threshold"
    );

    // Verify `eve_public.character.skill.plan.GetActiveRequest` returns a 16-zero-byte nil UUID
    // when no skill plan is tracked (`uuid.UUID(bytes=response.skill_plan.uuid) == uuid.UUID(int=0)`).
    let _ = crate::quasar_progression_complete::quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.character.skill.plan.SetActiveRequest",
        Vec::new(),
    )
    .await;
    let active_sp_rsp = crate::quasar_progression_complete::quasar_rpc(
        &ctx,
        &mut sess,
        "eve_public.character.skill.plan.GetActiveRequest",
        Vec::new(),
    )
    .await;
    assert_eq!(active_sp_rsp.status_code, 200);
    let active_sp_wm = eve_proto::quasar::WireMessage::decode(
        &active_sp_rsp.payload.expect("GetActiveResponse payload").value,
    )
    .expect("decode GetActiveResponse");
    let sp_id_bytes = active_sp_wm
        .fields
        .iter()
        .find(|f| f.field_number == 1)
        .and_then(|f| f.value.as_bytes())
        .expect("GetActiveResponse.skill_plan field 1");
    let sp_id_wm = eve_proto::quasar::WireMessage::decode(sp_id_bytes)
        .expect("decode GetActiveResponse.skill_plan Identifier");
    let uuid_bytes = sp_id_wm
        .fields
        .iter()
        .find(|f| f.field_number == 1)
        .and_then(|f| f.value.as_bytes())
        .expect("GetActiveResponse.skill_plan.uuid field 1");
    assert_eq!(
        uuid_bytes,
        &[0u8; 16],
        "#353: Untracked skill plan must return 16-byte nil UUID (uuid.UUID(int=0)), not empty bytes"
    );

    // 7. #354: `stationSvc.GetStation` (wrapped by `MapSvc.GetStation` and consumed by
    // `Info.UpdateDataStation` in `eve/client/script/ui/shared/info/infosvc.pyj:2703`)
    // must include `regionID`, `constellationID`, and `solarSystemID` on the returned `KeyVal`.
    let station_kv = ctx
        .dispatch_rpc(
            &mut sess,
            "stationSvc",
            None,
            "GetStation",
            &[PyRep::Integer(60_003_466)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("stationSvc.GetStation(60003466)");
    for req_field in [
        "stationID",
        "stationName",
        "description",
        "solarSystemID",
        "constellationID",
        "regionID",
        "stationTypeID",
        "ownerID",
        "operationID",
        "serviceMask",
        "services",
        "reprocessingEfficiency",
        "reprocessingStationsTake",
    ] {
        assert!(
            station_kv.dict_get(req_field).is_some(),
            "#354: stationSvc.GetStation KeyVal missing `{req_field}`: {station_kv:?}"
        );
    }

    // 8. #614: RWManager RPCs unblocked when opening LP Store in station services
    let mut unauth_rw = SessionState::new(77_309);
    assert!(
        ctx.dispatch_rpc(
            &mut unauth_rw,
            "RWManager",
            None,
            "solarsystem_contains_rw_instances",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .is_err(),
        "RWManager.solarsystem_contains_rw_instances must reject unauthenticated sessions"
    );
    let rw_sys = ctx
        .dispatch_rpc(
            &mut sess,
            "RWManager",
            None,
            "solarsystem_contains_rw_instances",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("RWManager.solarsystem_contains_rw_instances must succeed");
    assert_eq!(rw_sys, PyRep::Bool(false));

    let rw_stations = ctx
        .dispatch_rpc(
            &mut sess,
            "RWManager",
            None,
            "get_closest_rw_stations",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("RWManager.get_closest_rw_stations must succeed");
    assert_eq!(rw_stations, PyRep::Dict(Vec::new()));
    cleanup_isolated_bug_queue_dir(&ctx);
}

#[test]
fn test_crowset_descriptor_columns_reads_canonical_empty_rowsets() {
    use eve_proto::{DBRowDescriptor, DbColumnType};

    let desc = DBRowDescriptor::new([
        ("warID", DbColumnType::I8),
        ("declaredByID", DbColumnType::I8),
        ("againstID", DbColumnType::I8),
    ]);

    let empty_crowset = desc.build_crowset(Vec::new());
    assert!(empty_crowset.is_crowset());
    assert_eq!(
        crowset_descriptor_columns(&empty_crowset).as_deref(),
        Some(&[
            "warID".to_string(),
            "declaredByID".to_string(),
            "againstID".to_string(),
        ][..])
    );
    assert!(has_column_in_collection(&empty_crowset, "warID"));
    assert!(!has_column_in_collection(&empty_crowset, "missingCol"));

    let empty_cindexed = desc.build_cindexed_rowset("warID", Vec::new());
    assert!(empty_cindexed.is_cindexed_rowset());
    assert!(has_column_in_collection(&empty_cindexed, "warID"));

    let legacy_arg_crowset = PyRep::ObjectEx {
        is_type_2: true,
        header: Box::new(PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Token("carbon.common.script.sys.crowset.CRowset".into()),
            desc.to_pyrep(),
        ])])),
        list: Vec::new(),
        dict: Vec::new(),
    };
    assert!(has_column_in_collection(&legacy_arg_crowset, "warID"));
}

/// Validates and normalizes ephemeral `beyonceBoundID` / `boundResult[0]` integer handles across
/// independent C-2 `ServerContext`s so per-context bound ID allocations do not cause false diffs
/// while malformed or unbound IDs still register as differences.
fn canonicalize_c2_ephemeral_beyonce_bound(
    ctx: &ServerContext,
    session: &SessionState,
    rep: &PyRep,
) -> PyRep {
    let PyRep::KeyVal(map) = rep else {
        return rep.clone();
    };
    let Some(PyRep::Integer(bid)) = map.get("beyonceBoundID") else {
        return rep.clone();
    };
    let Ok(bound_id) = u64::try_from(*bid) else {
        return rep.clone();
    };
    if bound_id == 0 {
        return rep.clone();
    }
    let Ok(entry) = ctx.verify_bound_object(session, bound_id) else {
        return rep.clone();
    };
    if entry.service != "beyonce" {
        return rep.clone();
    }
    let mut normalized = map.clone();
    let canonical_sentinel = PyRep::String("__canonical_beyonce_bound_id__".to_string());
    if let Some(bound_res) = normalized.get_mut("boundResult") {
        match bound_res {
            PyRep::List(items) | PyRep::Tuple(items) => {
                let Some(first) = items.first_mut() else {
                    return rep.clone();
                };
                if *first != PyRep::Integer(*bid) {
                    return rep.clone();
                }
                *first = canonical_sentinel.clone();
            }
            _ => return rep.clone(),
        }
    }
    normalized.insert("beyonceBoundID".to_string(), canonical_sentinel);
    PyRep::KeyVal(normalized)
}

fn parse_c2_gwdev_jwt(rep: &PyRep) -> Option<(Value, Value)> {
    let PyRep::String(tok) = rep else {
        return None;
    };
    let mut parts = tok.split('.');
    let header_b64 = parts.next()?;
    let payload_b64 = parts.next()?;
    let sig_b64 = parts.next()?;
    if parts.next().is_some()
        || header_b64.is_empty()
        || payload_b64.is_empty()
        || sig_b64.is_empty()
    {
        return None;
    }
    if eve_db::accounts::base64url_decode_no_pad(sig_b64).is_err() {
        return None;
    }
    let header_bytes = eve_db::accounts::base64url_decode_no_pad(header_b64).ok()?;
    let payload_bytes = eve_db::accounts::base64url_decode_no_pad(payload_b64).ok()?;
    let header_val: Value = serde_json::from_slice(&header_bytes).ok()?;
    let header_obj = header_val.as_object()?;
    if header_obj.get("alg").and_then(|v| v.as_str()) != Some("HS256")
        || header_obj.get("typ").and_then(|v| v.as_str()) != Some("JWT")
    {
        return None;
    }
    let mut payload_val: Value = serde_json::from_slice(&payload_bytes).ok()?;
    let payload_obj = payload_val.as_object_mut()?;
    let jti = payload_obj.get("jti").and_then(|v| v.as_str())?;
    if !jti.starts_with("gwdev-") {
        return None;
    }
    payload_obj.insert(
        "jti".to_string(),
        Value::String("__canonical_gwdev_jti__".to_string()),
    );
    Some((header_val, payload_val))
}

fn canonicalize_c2_gwdev_jwt_pair(raw_rep: &PyRep, wire_rep: &PyRep) -> (PyRep, PyRep) {
    if let (Some((r_hdr, r_claims)), Some((w_hdr, w_claims))) =
        (parse_c2_gwdev_jwt(raw_rep), parse_c2_gwdev_jwt(wire_rep))
    {
        if r_hdr == w_hdr && r_claims == w_claims {
            let sentinel = PyRep::String("__canonical_gwdev_jwt__".to_string());
            return (sentinel.clone(), sentinel);
        }
    }
    (raw_rep.clone(), wire_rep.clone())
}

fn is_valid_c2_xmpp_auth_token(rep: &PyRep) -> Option<usize> {
    let PyRep::String(tok) = rep else {
        return None;
    };
    if tok.len() == 64 && tok.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Some(tok.len())
    } else {
        None
    }
}

fn canonicalize_c2_xmpp_token_pair(raw_rep: &PyRep, wire_rep: &PyRep) -> (PyRep, PyRep) {
    if let (Some(r_len), Some(w_len)) = (
        is_valid_c2_xmpp_auth_token(raw_rep),
        is_valid_c2_xmpp_auth_token(wire_rep),
    ) {
        if r_len == w_len {
            let sentinel = PyRep::String(format!("__canonical_xmpp_auth_token_{r_len}__"));
            return (sentinel.clone(), sentinel);
        }
    }
    (raw_rep.clone(), wire_rep.clone())
}

fn canonicalize_c2_layer_damage_pair(raw_rep: &PyRep, wire_rep: &PyRep) -> (PyRep, PyRep) {
    const MAX_WALLCLOCK_SKEW_TICKS: i128 = 600_000_000; // 60 seconds in Win32 FILETIME ticks
    let (PyRep::Dict(r_entries), PyRep::Dict(w_entries)) = (raw_rep, wire_rep) else {
        return (raw_rep.clone(), wire_rep.clone());
    };
    if r_entries.len() != w_entries.len() {
        return (raw_rep.clone(), wire_rep.clone());
    }
    let sentinel = PyRep::String("__canonical_sim_ft__".to_string());
    let mut r_norm = Vec::with_capacity(r_entries.len());
    let mut w_norm = Vec::with_capacity(w_entries.len());
    for ((rk, rv), (wk, wv)) in r_entries.iter().zip(w_entries.iter()) {
        if rk != wk || !matches!(rk, PyRep::Integer(_)) {
            return (raw_rep.clone(), wire_rep.clone());
        }
        let (PyRep::KeyVal(rmap), PyRep::KeyVal(wmap)) = (rv, wv) else {
            return (raw_rep.clone(), wire_rep.clone());
        };
        if rmap.len() != wmap.len() {
            return (raw_rep.clone(), wire_rep.clone());
        }
        for (k, r_val) in rmap {
            if k != "shieldInfo" && wmap.get(k) != Some(r_val) {
                return (raw_rep.clone(), wire_rep.clone());
            }
        }
        let (Some(PyRep::Tuple(rtup)), Some(PyRep::Tuple(wtup))) =
            (rmap.get("shieldInfo"), wmap.get("shieldInfo"))
        else {
            return (raw_rep.clone(), wire_rep.clone());
        };
        if rtup.len() != 3 || wtup.len() != 3 || rtup[0] != wtup[0] || rtup[1] != wtup[1] {
            return (raw_rep.clone(), wire_rep.clone());
        }
        let (PyRep::Integer(r_ft), PyRep::Integer(w_ft)) = (&rtup[2], &wtup[2]) else {
            return (raw_rep.clone(), wire_rep.clone());
        };
        if *r_ft <= 0
            || *w_ft <= 0
            || (i128::from(*r_ft) - i128::from(*w_ft)).abs() > MAX_WALLCLOCK_SKEW_TICKS
        {
            return (raw_rep.clone(), wire_rep.clone());
        }
        let mut r_entry_map = rmap.clone();
        let mut w_entry_map = wmap.clone();
        r_entry_map.insert(
            "shieldInfo".to_string(),
            PyRep::Tuple(vec![rtup[0].clone(), rtup[1].clone(), sentinel.clone()]),
        );
        w_entry_map.insert(
            "shieldInfo".to_string(),
            PyRep::Tuple(vec![wtup[0].clone(), wtup[1].clone(), sentinel.clone()]),
        );
        r_norm.push((rk.clone(), PyRep::KeyVal(r_entry_map)));
        w_norm.push((wk.clone(), PyRep::KeyVal(w_entry_map)));
    }
    (PyRep::Dict(r_norm), PyRep::Dict(w_norm))
}

fn canonicalize_c2_nonbound_reply_pair(
    raw_b: &PyRep,
    wire_b: &PyRep,
    rpc_key: &str,
) -> (PyRep, PyRep) {
    match rpc_key {
        "userSvc.GetUserToken" => canonicalize_c2_gwdev_jwt_pair(raw_b, wire_b),
        "chatAuthenticationService.GetAuthenticationToken" => {
            canonicalize_c2_xmpp_token_pair(raw_b, wire_b)
        }
        "dogmaIM.GetLayerDamageValuesByItems" => {
            canonicalize_c2_layer_damage_pair(raw_b, wire_b)
        }
        _ => (raw_b.clone(), wire_b.clone()),
    }
}

fn canonicalize_c2_reply_pair(
    ctx_raw: &ServerContext,
    sess_raw: &SessionState,
    raw_rep: &PyRep,
    ctx_wire: &ServerContext,
    sess_wire: &SessionState,
    wire_rep: &PyRep,
    rpc_key: &str,
) -> (PyRep, PyRep) {
    let raw_b = canonicalize_c2_ephemeral_beyonce_bound(ctx_raw, sess_raw, raw_rep);
    let wire_b = canonicalize_c2_ephemeral_beyonce_bound(ctx_wire, sess_wire, wire_rep);
    canonicalize_c2_nonbound_reply_pair(&raw_b, &wire_b, rpc_key)
}

/// `[C-2 / #926, C-9 / #1189]` Enforces the falling `raw_dispatch_ratchet.json` baseline on
/// `tests/it/` and ratchets catalog RPC divergence (`differing_replies`) between legacy
/// `caller_trace = None` and `ClientHarness` down toward `0`.
#[tokio::test]
async fn test_c2_raw_dispatch_ratchet_and_none_vs_wire_harness_diff_count() {
    use eve_testkit::client_harness::{ContractValidationMode, RawDispatchRatchet};

    let ratchet = RawDispatchRatchet::load_default().expect("load raw_dispatch_ratchet.json");
    let scan = ratchet
        .verify_default()
        .expect("tests/it raw dispatch ratchet must pass");
    let common_rs_raw = scan.per_file_raw_none.get("common.rs").copied().unwrap_or(0);
    assert_eq!(
        common_rs_raw, 0,
        "tests/it/common.rs must have zero raw caller_trace = None dispatch_rpc calls"
    );

    let raw = std::fs::read_to_string(expectations_path()).expect("read client_expectations.json");
    let root: Value = serde_json::from_str(&raw).expect("parse client_expectations.json");
    let rpc_map = root["rpc"].as_object().expect("rpc map");

    let ctx_raw = shared_comprehensive_ctx().await;
    let ctx_wire = shared_comprehensive_ctx().await;
    common::pin_clock(&ctx_raw);
    common::pin_clock(&ctx_wire);
    let raw_caller_trace: Option<&str> = None;

    let mut sess_raw = SessionState::new(77_101);
    common::login_pilot(&ctx_raw, &mut sess_raw, "demo", "demo-secret").await;
    ctx_raw
        .dispatch_rpc(
            &mut sess_raw,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(CHAR_ID)],
            &HashMap::new(),
            raw_caller_trace,
        )
        .await
        .expect("raw SelectCharacterID");
    sess_raw.drain_notifications();
    ctx_raw.drain_notifications_for_char(CHAR_ID);

    let mut harness = common::new_wire_harness(&ctx_wire, 77_101)
        .with_mode(ContractValidationMode::ReportOnly);
    harness
        .call_ok(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("demo".into()),
                PyRep::String("demo-secret".into()),
            ],
            &HashMap::new(),
        )
        .await;
    harness
        .call_ok(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(CHAR_ID)],
            &HashMap::new(),
        )
        .await;
    harness.drain_notifications();
    harness.drain_frames();

    for ctx_pair in [&ctx_raw, &ctx_wire] {
        reset_contract_space_drones_and_fighters(ctx_pair).await;
    }

    let raw_base_snapshot = ctx_raw.db.with_snapshot(|snap| snap.clone());
    let wire_base_snapshot = ctx_wire.db.with_snapshot(|snap| snap.clone());

    struct MeasureSig {
        rpc_key: String,
        service: String,
        method: String,
        kw: HashMap<String, PyRep>,
        candidates: Vec<Vec<PyRep>>,
        destructive: bool,
    }

    let mut non_destructive = Vec::new();
    let mut destructive = Vec::new();
    for (rpc_key, rpc_val) in rpc_map {
        if CLIENT_ONLY_PSEUDO_RPCS.contains(&rpc_key.as_str())
            || INTENTIONALLY_UNIMPLEMENTED_RPCS.contains(&rpc_key.as_str())
        {
            continue;
        }
        let Some((svc, meth)) = rpc_key.split_once('.') else {
            continue;
        };
        if is_destructive_rpc(svc, meth) {
            destructive.push((rpc_key.clone(), svc.to_string(), meth.to_string(), rpc_val));
        } else {
            non_destructive.push((rpc_key.clone(), svc.to_string(), meth.to_string(), rpc_val));
        }
    }

    let mut pending = Vec::new();
    for (rpc_key, service, method, rpc_val) in non_destructive.into_iter().chain(destructive) {
        let sites = rpc_val["call_sites"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let first_site = sites.first();
        let arity = first_site
            .and_then(|s| s["args"].as_u64())
            .unwrap_or(0) as usize;
        let kwargs_keys: Vec<String> = first_site
            .and_then(|s| s["kwargs"].as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let arg_consts: Vec<Option<String>> = first_site
            .and_then(|s| s["arg_consts"].as_array())
            .map(|a| a.iter().map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let arg_exprs: Vec<String> = first_site
            .and_then(|s| s["arg_exprs"].as_array())
            .map(|a| {
                a.iter()
                    .map(|x| x.as_str().unwrap_or("?").to_string())
                    .collect()
            })
            .unwrap_or_default();
        let mut kw = HashMap::new();
        for k in &kwargs_keys {
            if k != "?" {
                let kw_val =
                    arg_from_expr(k, &service, &method, 0).unwrap_or(PyRep::Integer(1));
                kw.insert(k.clone(), kw_val);
            }
        }
        let candidates =
            build_candidate_arg_sets(&service, &method, arity, &arg_consts, &arg_exprs);
        let is_destr = is_destructive_rpc(&service, &method);
        pending.push(MeasureSig {
            rpc_key,
            service,
            method,
            kw,
            candidates,
            destructive: is_destr,
        });
    }

    let mut resolved_rpcs = BTreeSet::new();
    let mut both_ok_rpcs = BTreeSet::new();
    let mut differing_rpcs = BTreeMap::<String, (String, String)>::new();
    let mut differing_by_service = BTreeMap::<String, usize>::new();
    let mut error_diff_rpcs = BTreeSet::new();

    for profile in [
        SessionProfile::DockedStation,
        SessionProfile::InSpace,
        SessionProfile::DockedStructure,
    ] {
        for sig in &pending {
            if resolved_rpcs.contains(&sig.rpc_key) {
                continue;
            }
            for cand_args in &sig.candidates {
                ctx_raw.release_session_rate_bucket(sess_raw.session_id);
                ctx_wire.release_session_rate_bucket(harness.transport().inner.session.session_id);
                restore_session_profile(&ctx_raw, &mut sess_raw, profile);
                restore_session_profile(
                    &ctx_wire,
                    &mut harness.transport_mut().inner.session,
                    profile,
                );
                if matches!(profile, SessionProfile::InSpace)
                    && matches!(sig.service.as_str(), "entity" | "fighterMgr" | "ship")
                {
                    reset_contract_space_drones_and_fighters(&ctx_raw).await;
                    reset_contract_space_drones_and_fighters(&ctx_wire).await;
                }
                let (temp_raw_weapon_id, temp_wire_weapon_id) =
                    if matches!(profile, SessionProfile::InSpace)
                        && sig.rpc_key == "dogmaIM.LinkAllWeapons"
                    {
                        (
                            prepare_contract_link_all_weapons_probe(&ctx_raw),
                            prepare_contract_link_all_weapons_probe(&ctx_wire),
                        )
                    } else {
                        (None, None)
                    };
                let (raw_assist_restore, wire_assist_restore) =
                    if matches!(profile, SessionProfile::InSpace)
                        && matches!(sig.rpc_key.as_str(), "entity.CmdAssist" | "entity.CmdGuard")
                    {
                        (
                            prepare_contract_assist_guard_target(&ctx_raw).await,
                            prepare_contract_assist_guard_target(&ctx_wire).await,
                        )
                    } else {
                        (None, None)
                    };
                let bound_raw =
                    bind_for_service(&ctx_raw, &sess_raw, &sig.service, &sig.method);
                let bound_wire = bind_for_service(
                    &ctx_wire,
                    &harness.transport().inner.session,
                    &sig.service,
                    &sig.method,
                );

                let raw_res = ctx_raw
                    .dispatch_rpc(
                        &mut sess_raw,
                        &sig.service,
                        bound_raw,
                        &sig.method,
                        cand_args,
                        &sig.kw,
                        raw_caller_trace,
                    )
                    .await;
                sess_raw.drain_notifications();
                ctx_raw.drain_notifications_for_char(CHAR_ID);

                let wire_out = harness
                    .call_exchange(
                        &sig.service,
                        bound_wire,
                        &sig.method,
                        cand_args,
                        &sig.kw,
                    )
                    .await;
                harness.drain_notifications();
                harness.drain_frames();

                match (&raw_res, &wire_out.result) {
                    (Ok(raw_rep), Ok(wire_rep)) => {
                        both_ok_rpcs.insert(sig.rpc_key.clone());
                        resolved_rpcs.insert(sig.rpc_key.clone());
                        let (raw_cmp, wire_cmp) = canonicalize_c2_reply_pair(
                            &ctx_raw,
                            &sess_raw,
                            raw_rep,
                            &ctx_wire,
                            &harness.transport().inner.session,
                            wire_rep,
                            &sig.rpc_key,
                        );
                        if raw_cmp != wire_cmp {
                            *differing_by_service
                                .entry(sig.service.clone())
                                .or_insert(0) += 1;
                            differing_rpcs.insert(
                                sig.rpc_key.clone(),
                                (format!("{raw_rep:?}"), format!("{wire_rep:?}")),
                            );
                        }
                    }
                    (Ok(_), Err(_)) | (Err(_), Ok(_)) => {
                        error_diff_rpcs.insert(sig.rpc_key.clone());
                    }
                    (Err(re), Err(we)) if re.code != we.code || re.message != we.message => {
                        error_diff_rpcs.insert(sig.rpc_key.clone());
                    }
                    (Err(_), Err(_)) => {}
                }

                if sig.destructive {
                    assert_world_invariants_before_reset(&ctx_raw, &sig.rpc_key);
                    assert_world_invariants_before_reset(&ctx_wire, &sig.rpc_key);
                    ctx_raw
                        .db
                        .with_mut_snapshot(|snap| *snap = raw_base_snapshot.clone());
                    ctx_wire
                        .db
                        .with_mut_snapshot(|snap| *snap = wire_base_snapshot.clone());
                    reset_contract_space_drones_and_fighters(&ctx_raw).await;
                    reset_contract_space_drones_and_fighters(&ctx_wire).await;
                }
                cleanup_contract_assist_guard_target(&ctx_raw, raw_assist_restore).await;
                cleanup_contract_assist_guard_target(&ctx_wire, wire_assist_restore).await;
                cleanup_contract_link_all_weapons_probe(&ctx_raw, temp_raw_weapon_id);
                cleanup_contract_link_all_weapons_probe(&ctx_wire, temp_wire_weapon_id);

                if resolved_rpcs.contains(&sig.rpc_key) {
                    break;
                }
            }
        }
    }

    println!(
        "[C-2 Measurement] raw_dispatch_ratchet: calls={}/{} files={}/{} (common.rs={})",
        scan.raw_none_calls,
        ratchet.max_raw_dispatch_calls,
        scan.files_with_raw_none,
        ratchet.max_files_with_raw_dispatch,
        common_rs_raw
    );
    println!(
        "[C-2 Measurement] caller_trace=None vs ClientHarness wire path: both_ok={} differing_replies={} error_diffs={}",
        both_ok_rpcs.len(),
        differing_rpcs.len(),
        error_diff_rpcs.len()
    );
    for (svc, cnt) in &differing_by_service {
        println!("  [C-2 Service Diffs] {svc}: {cnt}");
    }
    for (rpc, _) in differing_rpcs.iter().take(25) {
        println!("  [C-2 Reply Diff] {rpc}");
    }

    cleanup_isolated_bug_queue_dir(&ctx_raw);
    cleanup_isolated_bug_queue_dir(&ctx_wire);

    let compat_ratchet = eve_testkit::client_compat_ratchet::ClientCompatRatchet::load_default()
        .expect("load client_compat_ratchet.json");
    let max_differing = compat_ratchet
        .max_transport_differing_replies
        .unwrap_or_else(|| {
            panic!(
                "client_compat_ratchet.json `max_transport_differing_replies` is unset; pin observed differing_replies={}",
                differing_rpcs.len()
            )
        });
    assert!(
        differing_rpcs.len() <= max_differing,
        "caller_trace=None vs ClientHarness wire differing_replies={} exceeded falling ratchet max_transport_differing_replies={max_differing}",
        differing_rpcs.len()
    );
}

/// `[C-2 / #926]` Exercises `ClientHarness` live against `ServerContext` socket-loop framing
/// (`CallRsp`, `SessionChangeNotification` enrichment, `OnSessionChanged` suppression,
/// `MachoBindObject` `SubStruct(SubStream)` bound wrapper, `DoDestinyUpdate(SetState)`,
/// `ErrorResponse` wire mapping, and wrong-shape failure enforcement).
#[tokio::test]
async fn test_c2_client_harness_wire_frames_and_wrong_shape_rejection() {
    use eve_testkit::client_contract::SemanticLookupContext;
    use eve_testkit::client_harness::{
        extract_bound_id_from_wire_rep, ClientErrorResponse, ClientHarness, ClientWireExchange,
        ClientWireFrame, ClientWireFrameKind, ClientWireTransport,
    };
    use std::future::Future;
    use std::pin::Pin;

    let ctx = shared_comprehensive_ctx().await;
    let kw = HashMap::new();
    let mut harness = common::new_wire_harness(&ctx, 77_201);

    let login_out = harness
        .call_exchange(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("demo".into()),
                PyRep::String("demo-secret".into()),
            ],
            &kw,
        )
        .await;
    assert!(login_out.result.is_ok(), "Login must succeed");
    assert!(
        login_out
            .frames
            .iter()
            .any(|f| matches!(f.kind, ClientWireFrameKind::CallRsp { .. })),
        "Login wire exchange must include a CallRsp frame"
    );

    let sel_out = harness
        .call_exchange(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(CHAR_ID)],
            &kw,
        )
        .await;
    assert!(sel_out.result.is_ok(), "SelectCharacterID must succeed");
    assert!(
        !sel_out.session_change_packets.is_empty(),
        "SelectCharacterID must emit SessionChangeNotification frame"
    );
    assert!(
        !sel_out
            .notifications
            .iter()
            .any(|(ev, _)| ev == "OnSessionChanged"),
        "Internal OnSessionChanged trigger must be suppressed once SessionChangeNotification is emitted"
    );

    let undock_out = harness
        .call_exchange("stationSvc", None, "Undock", &[], &kw)
        .await;
    assert!(
        undock_out.result.is_ok(),
        "Undock must succeed: {:?}",
        undock_out.result
    );
    assert!(
        !undock_out.session_change_packets.is_empty(),
        "Undock must emit SessionChangeNotification clearing stationid"
    );

    let bind_out = harness
        .call_exchange(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(SYSTEM_ID as i64), PyRep::None],
            &kw,
        )
        .await;
    let bind_rep = bind_out
        .result
        .expect("beyonce.MachoBindObject must succeed");
    let PyRep::Tuple(ref bind_tup) = bind_rep else {
        panic!("wire MachoBindObject must return a 2-tuple, got {bind_rep:?}");
    };
    assert!(
        matches!(bind_tup.first(), Some(PyRep::SubStruct(_))),
        "wire MachoBindObject must wrap bound ref in SubStruct(SubStream), got {bind_rep:?}"
    );
    let beyonce_bid = extract_bound_id_from_wire_rep(&bind_rep)
        .expect("extract_bound_id_from_wire_rep must decode SubStruct(SubStream)");
    assert!(
        !bind_out.destiny_batches.is_empty(),
        "binding beyonce in space via ClientHarness must emit DoDestinyUpdate(SetState)"
    );
    let dest_idx = bind_out
        .frames
        .iter()
        .position(|f| matches!(
            f.kind,
            ClientWireFrameKind::DoDestinyUpdate {
                has_set_state: true,
                ..
            }
        ))
        .expect("DoDestinyUpdate with has_set_state=true must be present in beyonce bind frames");
    let rsp_idx = bind_out
        .frames
        .iter()
        .position(|f| matches!(f.kind, ClientWireFrameKind::CallRsp { .. }))
        .expect("CallRsp must be present in beyonce bind frames");
    assert!(
        dest_idx < rsp_idx,
        "DoDestinyUpdate(SetState) ({dest_idx}) must precede CallRsp ({rsp_idx})"
    );

    let update_state_rep = harness
        .call_ok("beyonce", Some(beyonce_bid), "UpdateStateRequest", &[], &kw)
        .await;
    assert_eq!(update_state_rep, PyRep::None);

    let err_out = harness
        .call_exchange("charUnboundMgr", None, "SelectCharacterID", &[], &kw)
        .await;
    let err: ClientErrorResponse = err_out
        .result
        .expect_err("missing characterID must map to ClientErrorResponse");
    assert_eq!(err.code, "InvalidArgument");
    assert_ne!(err.wire_body, PyRep::None);
    assert!(matches!(
        err_out.frames.first().map(|f| &f.kind),
        Some(ClientWireFrameKind::ErrorResponse { .. })
    ));

    // Verify wrong reply shapes immediately fail the calling test inside tests/it/.
    struct BadShapeTransport;
    impl ClientWireTransport for BadShapeTransport {
        fn send_wire_call<'a>(
            &'a mut self,
            _service: &'a str,
            _bound_id: Option<u64>,
            _method: &'a str,
            _args: &'a [PyRep],
            _kwargs: &'a HashMap<String, PyRep>,
        ) -> Pin<Box<dyn Future<Output = ClientWireExchange> + Send + 'a>> {
            Box::pin(async move {
                ClientWireExchange {
                    rpc_result: Ok(PyRep::None),
                    frames: vec![ClientWireFrame {
                        kind: ClientWireFrameKind::CallRsp {
                            call_id: 1,
                            reply: PyRep::None,
                        },
                        wire_packet: PyRep::None,
                    }],
                    marshal_errors: Vec::new(),
                }
            })
        }

        fn semantic_lookup(&self) -> Option<SemanticLookupContext<'_>> {
            None
        }
    }

    let join_err = tokio::spawn(async move {
        let mut bad_harness = ClientHarness::new(BadShapeTransport);
        let _ = bad_harness
            .call("stationSvc", None, "GetAllianceSystems", &[], &HashMap::new())
            .await;
    })
    .await
    .expect_err("ClientHarness must fail the test when a handler returns a wrong reply shape");
    assert!(join_err.is_panic());
}

#[tokio::test]
async fn test_restore_session_profile_and_c2_beyonce_canonicalization() {
    assert!(is_destructive_rpc("ship", "Undock"));

    let ctx_a = shared_comprehensive_ctx().await;
    let ctx_b = shared_comprehensive_ctx().await;

    let mut sess_a = SessionState::new(77_201);
    sess_a.user_id = Some(1);
    let mut sess_b = SessionState::new(77_202);
    sess_b.user_id = Some(1);

    for (profile, expected_loc, expected_flag) in [
        (SessionProfile::DockedStation, STATION_ID, InventoryFlag::Hangar),
        (SessionProfile::InSpace, i64::from(SYSTEM_ID), InventoryFlag::None),
        (SessionProfile::DockedStructure, STRUCTURE_ID, InventoryFlag::Hangar),
        (SessionProfile::DockedStation, STATION_ID, InventoryFlag::Hangar),
    ] {
        restore_session_profile(&ctx_a, &mut sess_a, profile);
        let ship_pos = ctx_a
            .db
            .with_snapshot(|s| s.items.get(&SHIP_ID).map(|it| (it.location_id, it.flag)));
        assert_eq!(ship_pos, Some((expected_loc, expected_flag)));
    }

    restore_session_profile(&ctx_a, &mut sess_a, SessionProfile::InSpace);
    restore_session_profile(&ctx_b, &mut sess_b, SessionProfile::InSpace);

    let bid_a = ctx_a
        .bind_object(&sess_a, "beyonce", i64::from(SYSTEM_ID))
        .expect("bind beyonce A");
    let bid_b_first = ctx_b
        .bind_object(&sess_b, "beyonce", i64::from(SYSTEM_ID))
        .expect("bind beyonce B first");
    assert_eq!(
        bid_a, bid_b_first,
        "independent ServerContexts start bound IDs at the same baseline"
    );
    let bid_b = ctx_b
        .bind_object(&sess_b, "beyonce", i64::from(SYSTEM_ID))
        .expect("bind beyonce B second");

    let mk_undock_rep = |bid: u64, ready_at_ft: i64| {
        PyRep::keyval([
            ("solarSystemID", PyRep::Integer(i64::from(SYSTEM_ID))),
            ("shipID", PyRep::Integer(SHIP_ID)),
            ("beyonceBoundID", PyRep::Integer(bid as i64)),
            (
                "boundResult",
                PyRep::List(vec![PyRep::Integer(bid as i64), PyRep::Integer(ready_at_ft)]),
            ),
        ])
    };

    let rep_a = mk_undock_rep(bid_a, 123_456);
    let rep_b = mk_undock_rep(bid_b, 123_456);
    assert_ne!(
        rep_a, rep_b,
        "subsequent bound ID allocation on ctx_b must produce a distinct bound ID"
    );
    assert_eq!(
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_a, &sess_a, &rep_a),
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_b, &sess_b, &rep_b),
    );

    // Non-matching ready_at_ft, mismatched boundResult[0], or bogus unbound ID must still differ.
    let rep_b_diff_time = mk_undock_rep(bid_b, 999_999);
    assert_ne!(
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_a, &sess_a, &rep_a),
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_b, &sess_b, &rep_b_diff_time),
    );

    let rep_b_mismatched_br = PyRep::keyval([
        ("solarSystemID", PyRep::Integer(i64::from(SYSTEM_ID))),
        ("shipID", PyRep::Integer(SHIP_ID)),
        ("beyonceBoundID", PyRep::Integer(bid_b as i64)),
        (
            "boundResult",
            PyRep::List(vec![PyRep::Integer(bid_b as i64 + 1), PyRep::Integer(123_456)]),
        ),
    ]);
    assert_ne!(
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_a, &sess_a, &rep_a),
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_b, &sess_b, &rep_b_mismatched_br),
    );

    let rep_b_unbound = mk_undock_rep(bid_b + 999_999, 123_456);
    assert_ne!(
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_a, &sess_a, &rep_a),
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_b, &sess_b, &rep_b_unbound),
    );

    let rep_b_zero = mk_undock_rep(0, 123_456);
    assert_ne!(
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_a, &sess_a, &rep_a),
        canonicalize_c2_ephemeral_beyonce_bound(&ctx_b, &sess_b, &rep_b_zero),
    );

    cleanup_isolated_bug_queue_dir(&ctx_a);
    cleanup_isolated_bug_queue_dir(&ctx_b);
}

#[test]
fn test_c2_token_and_layer_damage_canonicalizers_reject_shape_and_claim_diffs() {
    use eve_db::accounts::base64url_encode_no_pad;

    let make_jwt = |header: Value, payload: Value, sig_bytes: &[u8]| -> PyRep {
        let h = base64url_encode_no_pad(&serde_json::to_vec(&header).unwrap());
        let p = base64url_encode_no_pad(&serde_json::to_vec(&payload).unwrap());
        let s = base64url_encode_no_pad(sig_bytes);
        PyRep::String(format!("{h}.{p}.{s}"))
    };

    let hdr_hs256 = serde_json::json!({"alg": "HS256", "typ": "JWT"});
    let base_claims = |jti: &str| {
        serde_json::json!({
            "iss": "https://login.eveonline.com",
            "sub": "CHARACTER:EVE:90000001",
            "aud": "evomu-gateway",
            "exp": 1_800_086_400_u64,
            "iat": 1_800_000_000_u64,
            "tenant": "tranquility",
            "jti": jti
        })
    };

    let jwt_a = make_jwt(hdr_hs256.clone(), base_claims("gwdev-1-1-instA-1"), b"sigA");
    let jwt_b = make_jwt(hdr_hs256.clone(), base_claims("gwdev-1-1-instB-7"), b"sigB");
    let (norm_a, norm_b) = canonicalize_c2_gwdev_jwt_pair(&jwt_a, &jwt_b);
    assert_eq!(norm_a, norm_b, "identical JWT claims with distinct gwdev jti/sig must match");

    // Negative JWT cases: changed claims, wrong header, non-gwdev jti, malformed segments
    for bad_jwt in [
        make_jwt(
            hdr_hs256.clone(),
            serde_json::json!({
                "iss": "https://login.eveonline.com",
                "sub": "CHARACTER:EVE:90000002",
                "aud": "evomu-gateway",
                "exp": 1_800_086_400_u64,
                "iat": 1_800_000_000_u64,
                "tenant": "tranquility",
                "jti": "gwdev-1-1-instB-7"
            }),
            b"sigB",
        ),
        make_jwt(
            hdr_hs256.clone(),
            serde_json::json!({
                "iss": "https://login.eveonline.com",
                "sub": "CHARACTER:EVE:90000001",
                "exp": 1_800_086_400_u64,
                "iat": 1_800_000_000_u64,
                "tenant": "tranquility",
                "jti": "gwdev-1-1-instB-7"
            }),
            b"sigB",
        ),
        make_jwt(
            serde_json::json!({"alg": "HS512", "typ": "JWT"}),
            base_claims("gwdev-1-1-instB-7"),
            b"sigB",
        ),
        make_jwt(hdr_hs256.clone(), base_claims("nongw-1-1-instB-7"), b"sigB"),
        PyRep::String("not.a.valid!sig".into()),
        PyRep::String("only.two".into()),
        PyRep::Integer(42),
    ] {
        let (ra, rb) = canonicalize_c2_gwdev_jwt_pair(&jwt_a, &bad_jwt);
        assert_ne!(ra, rb, "mismatched or malformed JWT must remain unequal: {bad_jwt:?}");
    }

    // XMPP auth token canonicalizer
    let xmpp_a = PyRep::String("0123456789abcdef".repeat(4));
    let xmpp_b = PyRep::String("fedcba9876543210".repeat(4));
    let (xa, xb) = canonicalize_c2_xmpp_token_pair(&xmpp_a, &xmpp_b);
    assert_eq!(xa, xb, "valid 64-char lowercase hex XMPP tokens must match");

    for bad_xmpp in [
        PyRep::String(String::new()),
        PyRep::String("0123456789abcdef".repeat(2)),
        PyRep::String("0123456789ABCDEF".repeat(4)),
        PyRep::String(format!("{}z", "0".repeat(63))),
        PyRep::Integer(1),
    ] {
        let (ra, rb) = canonicalize_c2_xmpp_token_pair(&xmpp_a, &bad_xmpp);
        assert_ne!(ra, rb, "invalid/mismatched XMPP token must remain unequal: {bad_xmpp:?}");
    }

    // Layer damage sim_ft canonicalizer
    let mk_dmg = |item_id: i64, ratio: f64, tau: f64, sim_ft: i64, armor: f64, hull: f64| {
        PyRep::Dict(vec![(
            PyRep::Integer(item_id),
            PyRep::keyval([
                (
                    "shieldInfo",
                    PyRep::Tuple(vec![
                        PyRep::Real(ratio),
                        PyRep::Real(tau),
                        PyRep::Integer(sim_ft),
                    ]),
                ),
                ("armorDamage", PyRep::Real(armor)),
                ("hullDamage", PyRep::Real(hull)),
            ]),
        )])
    };
    let dmg_base = mk_dmg(100_000_001, 1.0, 20_000.0, 134_000_000_000_000_000, 0.0, 0.0);
    let dmg_near = mk_dmg(
        100_000_001,
        1.0,
        20_000.0,
        134_000_000_000_000_000 + 600_000_000,
        0.0,
        0.0,
    );
    let (da, db) = canonicalize_c2_layer_damage_pair(&dmg_base, &dmg_near);
    assert_eq!(da, db, "sim_ft within 60s FILETIME window with identical damage values must match");

    for bad_dmg in [
        mk_dmg(
            100_000_001,
            1.0,
            20_000.0,
            134_000_000_000_000_000 + 600_000_001,
            0.0,
            0.0,
        ),
        mk_dmg(100_000_001, 1.0, 20_000.0, 0, 0.0, 0.0),
        mk_dmg(100_000_001, 1.0, 20_000.0, -100, 0.0, 0.0),
        mk_dmg(100_000_001, 0.9, 20_000.0, 134_000_000_000_000_000, 0.0, 0.0),
        mk_dmg(100_000_001, 1.0, 25_000.0, 134_000_000_000_000_000, 0.0, 0.0),
        mk_dmg(100_000_001, 1.0, 20_000.0, 134_000_000_000_000_000, 10.0, 0.0),
        mk_dmg(100_000_001, 1.0, 20_000.0, 134_000_000_000_000_000, 0.0, 5.0),
        mk_dmg(100_000_002, 1.0, 20_000.0, 134_000_000_000_000_000, 0.0, 0.0),
        PyRep::Dict(vec![(
            PyRep::Integer(100_000_001),
            PyRep::keyval([("armorDamage", PyRep::Real(0.0)), ("hullDamage", PyRep::Real(0.0))]),
        )]),
    ] {
        let (ra, rb) = canonicalize_c2_layer_damage_pair(&dmg_base, &bad_dmg);
        assert_ne!(ra, rb, "mismatched layer damage or excessive clock skew must remain unequal: {bad_dmg:?}");
    }

    // Unrelated RPC keys must never invoke these narrow canonicalizers.
    for (a, b) in [(&jwt_a, &jwt_b), (&xmpp_a, &xmpp_b), (&dmg_base, &dmg_near)] {
        let (ra, rb) = canonicalize_c2_nonbound_reply_pair(a, b, "otherSvc.OtherMethod");
        assert_ne!(ra, rb, "unrelated rpc_key must not canonicalize ephemeral reply pairs");
    }
}
