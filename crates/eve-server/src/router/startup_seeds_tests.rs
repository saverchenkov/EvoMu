//! Unit tests for `startup_seeds` registry assembly, ordering, duplicate detection,
//! restart persistence, and zero lazy-write read paths (`#1542`, `#1681`).

#![forbid(unsafe_code)]

use super::*;
use crate::quasar_gateway::STATUS_OK;
use eve_db::service_domains::quasar_and_social::{ComponentListingRecord, CosmeticsMarketData};
use eve_db::{MailingListRecord, StoreCatalog, StoreCategory, StoreOffer, StoreProduct};

const ROOKIE_HELP_CHANNEL_ID: &str = "rookie_help";
const ROOKIE_OVERVIEW_PRESET_NAME: &str = "EvoMu Rookie Overview";
const BLOB_KEY: &str = "quasar_cosmetics_market";
use eve_machonet::service_roles::ROLE_GM_DEFAULT;
use eve_machonet::SessionState;
use eve_proto::quasar::EvePublicRequest;
use eve_proto::{pb, PyRep};
use std::collections::HashMap;
use std::sync::Arc;

fn admin_session(ctx: &ServerContext) -> SessionState {
    let (char_id, corp_id, user_id) = ctx
        .db
        .with_snapshot(|snap| {
            snap.characters
                .iter()
                .next()
                .map(|(&cid, ch)| (cid, ch.corporation_id, ch.user_id))
        })
        .unwrap_or((90_000_001, 1_000_009, 1));
    SessionState {
        session_id: 7_701,
        user_id: Some(user_id),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(30_000_142),
        role: ROLE_GM_DEFAULT,
        corp_role: u64::MAX,
        ..Default::default()
    }
}

#[test]
fn startup_seed_registries_preserve_expected_entries_and_reject_duplicates() {
    let gw_reg = GatewayStartupSeedRegistry::from_entries(crate::default_gateway_startup_seeds());
    let gw_names: Vec<&str> = gw_reg.entries().iter().map(|e| e.name).collect();
    assert_eq!(
        gw_names,
        vec![
            "quasar_payment_store_catalog",
            "quasar_cosmetics_market_component_listings",
        ]
    );
    assert!(gw_reg.entries()[0].requires_store_seed_flag);
    assert!(!gw_reg.entries()[1].requires_store_seed_flag);

    let dup_gw = [gw_reg.entries()[0], gw_reg.entries()[0]];
    let err = GatewayStartupSeedRegistry::try_from_entries(&dup_gw)
        .err()
        .expect("duplicate gateway seed name must fail");
    assert!(err.contains("duplicate"), "unexpected error: {err}");

    let empty_gw = [GatewayStartupSeedEntry {
        name: " ",
        requires_store_seed_flag: false,
        action: gw_reg.entries()[0].action,
    }];
    assert!(GatewayStartupSeedRegistry::try_from_entries(&empty_gw).is_err());

    let global_reg = StartupGlobalSeedRegistry::from_entries(crate::default_startup_global_seeds());
    let global_names: Vec<&str> = global_reg.entries().iter().map(|e| e.name).collect();
    assert_eq!(
        global_names,
        vec![
            "shipcaster_sde_launchers",
            "legacy_corp_recruitment_ads",
            "legacy_omega_subscriptions",
            "social_extras_mailing_lists",
            "rookie_overview",
        ]
    );
    let dup_global = [global_reg.entries()[0], global_reg.entries()[0]];
    assert!(StartupGlobalSeedRegistry::try_from_entries(&dup_global).is_err());

    let special_reg =
        SpecialSiteGlobalSeedRegistry::from_entries(crate::default_special_site_global_seeds());
    let special_names: Vec<&str> = special_reg.entries().iter().map(|e| e.name).collect();
    assert_eq!(special_names, vec!["pve_special_site_globals"]);
    let dup_special = [special_reg.entries()[0], special_reg.entries()[0]];
    assert!(SpecialSiteGlobalSeedRegistry::try_from_entries(&dup_special).is_err());
}

#[test]
fn startup_seeds_rs_has_zero_production_services_imports() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("router")
        .join("startup_seeds.rs");
    let raw = std::fs::read_to_string(&path).expect("read startup_seeds.rs");
    assert!(
        !raw.contains("services::"),
        "router/startup_seeds.rs must not reference crate::services::*"
    );
}

#[test]
fn startup_global_seeds_populate_fresh_server_and_preserve_custom_state_on_restart() {
    let ctx = ServerContext::new();

    // Fresh startup already seeded store, component listings, SDE launchers, and rookie overview.
    assert!(ctx.db.with_snapshot(|snap| {
        snap.quasar_commerce
            .nes_store_catalog
            .as_ref()
            .is_some_and(|c| !c.offers.is_empty())
    }));
    assert!(ctx.db.with_snapshot(|snap| {
        snap.quasar_state_blobs
            .get(BLOB_KEY)
            .and_then(|json| serde_json::from_str::<CosmeticsMarketData>(json).ok())
            .is_some_and(|mkt| !mkt.component_listings.is_empty())
    }));
    {
        let guard = ctx.cluster_misc_state.lock().unwrap();
        assert!(guard.sde_initialized);
        assert!(!guard.launchers.is_empty());
        assert!(!guard.starter_launchers.is_empty());
    }
    assert!(ctx.db.with_snapshot(|snap| {
        snap.chat_channels
            .get(ROOKIE_HELP_CHANNEL_ID)
            .is_some_and(|c| c.motd.contains(ROOKIE_OVERVIEW_PRESET_NAME))
    }));

    // Re-running startup seeds on an already-seeded DB performs zero write commits.
    let commits_before = ctx.db.tx_commit_count();
    let epoch_before = ctx.db.state_epoch();
    run_startup_global_seeds(&ctx);
    assert_eq!(ctx.db.tx_commit_count(), commits_before);
    assert_eq!(ctx.db.state_epoch(), epoch_before);

    // Customize persisted store catalog, component listings, rookie_help MOTD, mailing list,
    // and add a legacy corp recruitment ad before restarting on the same WorldRepository.
    let custom_motd = "Custom Rookie Help MOTD";
    let custom_listing_key = "custom-listing-restart-preserve".to_string();
    let custom_corp_id = 9_800_123_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.quasar_commerce.nes_store_catalog = Some(StoreCatalog {
            categories: vec![StoreCategory {
                id: 99,
                name: "Custom Cat".into(),
                description: "Persisted".into(),
            }],
            products: vec![StoreProduct {
                id: 901,
                name: "Custom Prod".into(),
                description: "Persisted".into(),
                type_id: 34,
                quantity: 1,
                ..Default::default()
            }],
            offers: vec![StoreOffer {
                id: 9001,
                name: "Custom Offer".into(),
                description: "Persisted".into(),
                category_id: 99,
                price_plex: 123,
                product_ids: vec![901],
                targeted: false,
                ..Default::default()
            }],
        });

        let mut mkt = CosmeticsMarketData::default();
        mkt.component_listings.insert(
            custom_listing_key.clone(),
            ComponentListingRecord {
                uuid: [7u8; 16],
                sale_end_unix: 2_000_000_000,
                price_isk: Some(55_000),
                price_plex_cents: None,
                component_item_type_id: 34,
                bundle_size: 1,
                discount_percent: 0,
            },
        );
        snap.quasar_state_blobs.insert(
            BLOB_KEY.into(),
            serde_json::to_string(&mkt).expect("serialize custom cosmetics market"),
        );

        if let Some(chan) = snap.chat_channels.get_mut(ROOKIE_HELP_CHANNEL_ID) {
            chan.motd = custom_motd.to_string();
        }

        snap.fleet_and_social_ops.corp_recruitment_ads.clear();
        snap.corp_governance
            .entry(custom_corp_id)
            .or_default()
            .recruitment_ads
            .push((4242, "Legacy Startup Ad".into(), "Migrated once".into(), 1, 90_000_001));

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

    let ctx_restarted =
        ServerContext::with_sde_and_repository(Arc::clone(&ctx.sde), Arc::clone(&ctx.db));

    ctx_restarted.db.with_snapshot(|snap| {
        let cat = snap.quasar_commerce.nes_store_catalog.as_ref().unwrap();
        assert!(cat
            .offers
            .iter()
            .any(|o| o.id == 9001 && o.name == "Custom Offer"));
        assert!(!cat.offers.iter().any(|o| o.id == 1002));

        let mkt: CosmeticsMarketData = serde_json::from_str(
            snap.quasar_state_blobs.get(BLOB_KEY).expect("market blob"),
        )
        .unwrap();
        assert_eq!(mkt.component_listings.len(), 1);
        assert!(mkt.component_listings.contains_key(&custom_listing_key));

        assert_eq!(
            snap.chat_channels
                .get(ROOKIE_HELP_CHANNEL_ID)
                .map(|c| c.motd.as_str()),
            Some(custom_motd)
        );

        assert_eq!(snap.fleet_and_social_ops.corp_recruitment_ads.len(), 1);
        assert_eq!(snap.fleet_and_social_ops.corp_recruitment_ads[0].ad_id, 4242);
        assert_eq!(
            snap.fleet_and_social_ops.corp_recruitment_ads[0].corp_id,
            custom_corp_id
        );
    });

    let se = ctx_restarted.social_extras.lock().unwrap();
    assert!(se.mailing_lists.contains_key(&7_100_001));
}

#[tokio::test]
async fn read_rpcs_and_misc_reads_do_not_lazily_seed_or_mutate_snapshot() {
    let ctx = ServerContext::new();
    let mut sess = admin_session(&ctx);
    let kw = HashMap::new();
    let now_unix = 1_700_000_000;

    let commits_before = ctx.db.tx_commit_count();
    let epoch_before = ctx.db.state_epoch();

    let store_req = EvePublicRequest {
        payload: Some(
            pb::message("eve_public.store.offer.api.GetAllRequest")
                .to_any()
                .expect("store GetAllRequest any"),
        ),
        ..Default::default()
    };
    let store_rsp = ctx
        .quasar_gateway
        .handle_public_request(&sess, &store_req, None, false, now_unix);
    assert_eq!(store_rsp.status_code, STATUS_OK);

    let public_comp_req = EvePublicRequest {
        payload: Some(
            pb::message("eve_public.cosmetic.market.component.listing.api.GetAllRequest")
                .to_any()
                .expect("public component GetAllRequest any"),
        ),
        ..Default::default()
    };
    let public_comp_rsp = ctx.quasar_gateway.handle_public_request(
        &sess,
        &public_comp_req,
        None,
        false,
        now_unix,
    );
    assert_eq!(public_comp_rsp.status_code, STATUS_OK);

    let admin_comp_req = EvePublicRequest {
        payload: Some(
            pb::message("eve.cosmetic.market.component.listing.api.GetAllRequest")
                .to_any()
                .expect("admin component GetAllRequest any"),
        ),
        ..Default::default()
    };
    let admin_comp_rsp = ctx.quasar_gateway.handle_public_request(
        &sess,
        &admin_comp_req,
        None,
        false,
        now_unix,
    );
    assert_eq!(admin_comp_rsp.status_code, STATUS_OK);

    let corp_id = sess.corporation_id.unwrap_or(1_000_009);
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "corpRecProxy",
            None,
            "GetRecruitmentAdsByCorpID",
            &[PyRep::Integer(corp_id)],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(&mut sess, "mailMgr", None, "GetMailHeaders", &[], &kw, None)
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(&mut sess, "mailMgr", None, "SyncMail", &[], &kw, None)
        .await
        .is_ok());
    assert!(ctx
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
    let rookie_preset_id: i64 = ctx
        .db
        .with_snapshot(|snap| {
            let motd = &snap.chat_channels.get(ROOKIE_HELP_CHANNEL_ID)?.motd;
            let after = motd.split("//").nth(1)?;
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<i64>().ok()
        })
        .expect("rookie preset link id in MOTD");
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "overviewPresetMgr",
            None,
            "GetStoredPreset",
            &[PyRep::Integer(rookie_preset_id)],
            &kw,
            None,
        )
        .await
        .is_ok());
    let launchers_count = ctx.cluster_misc_state.lock().unwrap().launchers.len();
    assert!(launchers_count > 0);

    assert_eq!(ctx.db.tx_commit_count(), commits_before);
    assert_eq!(ctx.db.state_epoch(), epoch_before);

    // Removing the cosmetics market blob after startup proves the component GetAll handler
    // reads cleanly and does NOT lazily re-seed the snapshot.
    ctx.db.with_mut_snapshot(|snap| {
        snap.quasar_state_blobs.remove(BLOB_KEY);
    });
    let commits_after_wipe = ctx.db.tx_commit_count();
    let after_wipe_rsp = ctx.quasar_gateway.handle_public_request(
        &sess,
        &admin_comp_req,
        None,
        false,
        now_unix,
    );
    assert_eq!(after_wipe_rsp.status_code, STATUS_OK);
    assert_eq!(ctx.db.tx_commit_count(), commits_after_wipe);
    assert!(ctx
        .db
        .with_snapshot(|snap| !snap.quasar_state_blobs.contains_key(BLOB_KEY)));

    // Clearing runtime shipcaster state after startup and calling a read RPC that accesses
    // `with_misc_state` proves it does NOT lazily re-run `ensure_sde_initialized`.
    *ctx.cluster_misc_state.lock().unwrap() = Default::default();
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "shipCasterLandingPadMgr",
            None,
            "GetAllLandingPads",
            &[],
            &kw,
            None,
        )
        .await
        .is_ok());
    let sde_init_after_clear = ctx.cluster_misc_state.lock().unwrap().sde_initialized;
    assert!(!sde_init_after_clear);
}
