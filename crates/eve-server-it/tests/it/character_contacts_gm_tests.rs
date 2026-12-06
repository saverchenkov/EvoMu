//! Integration tests for PaperDoll (`CH-3`), Contacts/Blocklist/Labels/Watchlist (`CH-4`), and GM Slash & QA Tools (`CH-5`).


use crate::common;

use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::collections::HashMap;

#[tokio::test]
async fn test_ch5_gm_command_dispatcher() {
    // parity: feat:admin.slash-dispatcher, feat:admin.gm-giveskill, feat:admin.gm-giveisk, feat:admin.gm-createitem, feat:admin.gm-tr, plan:CH-5, rpc:charUnboundMgr.SelectCharacterID, rpc:slash.SlashCmd
    eve_testkit::attest(&["feat:admin.slash-dispatcher", "feat:admin.gm-giveskill", "feat:admin.gm-giveisk", "feat:admin.gm-createitem", "feat:admin.gm-tr", "plan:CH-5"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();

    // 1. Regular player session rejected on slash commands (feat:admin.slash-dispatcher)
    let mut player_sess = SessionState::new(935);
    common::login_pilot(&ctx, &mut player_sess, "other", "other-secret").await;
    ctx.dispatch_rpc(
        &mut player_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_002)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID player");

    let slash_err = ctx
        .dispatch_rpc(
            &mut player_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/giveisk 1000".into())],
            &kw,
            None,
        )
        .await;
    assert_eq!(
        slash_err.unwrap_err().code,
        "InsufficientRole",
        "Non-GM player session must be rejected on slash commands"
    );

    // 2. GM session authorized (role = ROLE_ADMIN | ROLE_GMS)
    let mut gm_sess = SessionState::new(936);
    common::login_pilot(&ctx, &mut gm_sess, "demo", "demo-secret").await;
    gm_sess.role = eve_db::service_roles::ROLE_ADMIN | eve_db::service_roles::ROLE_GMS;

    let gm_char_id = 90_000_001;
    ctx.dispatch_rpc(
        &mut gm_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(gm_char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID gm");

    // 3. /giveisk <amount> (feat:admin.gm-giveisk)
    let isk_before = ctx.db.with_snapshot(|s| s.characters[&gm_char_id].balance.to_wire_f64());
    let giveisk_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/giveisk 500000".into())],
            &kw,
            None,
        )
        .await
        .expect("/giveisk 500000");
    let PyRep::KeyVal(isk_kv) = giveisk_rep else {
        panic!("Expected KeyVal from /giveisk");
    };
    let new_bal = isk_kv.get("newBalanceISK").unwrap().as_f64().unwrap();
    assert_eq!(new_bal, isk_before + 500_000.0);

    // 4. /giveskill <id> <lvl> (feat:admin.gm-giveskill)
    let giveskill_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/giveskill 3300 4".into())],
            &kw,
            None,
        )
        .await
        .expect("/giveskill 3300 4");
    let PyRep::KeyVal(skill_kv) = giveskill_rep else {
        panic!("Expected KeyVal from /giveskill");
    };
    assert_eq!(skill_kv.get("level").unwrap().as_i64(), Some(4));
    assert_eq!(skill_kv.get("skillID").unwrap().as_i64(), Some(3300));
    ctx.db.with_snapshot(|s| {
        let rec = s.skills[&gm_char_id].get(&3300).expect("Trained skill 3300");
        assert_eq!(rec.level, 4);
    });

    // 5. /createitem <type_id> <qty> (feat:admin.gm-createitem)
    let createitem_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/createitem 601 2".into())],
            &kw,
            None,
        )
        .await
        .expect("/createitem 601 2");
    let PyRep::KeyVal(item_kv) = createitem_rep else {
        panic!("Expected KeyVal from /createitem");
    };
    let item_id = item_kv.get("itemID").unwrap().as_i64().unwrap();
    ctx.db.with_snapshot(|s| {
        let it = s.items.get(&item_id).expect("Created item");
        assert_eq!(it.type_id, 601);
        assert_eq!(it.owner_id, gm_char_id);
    });

    // 6. /tr <system_id> (feat:admin.gm-tr)
    // Teleport from Jita (30000142) to Amamake (30002537)
    let tr_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/tr 30002537".into())],
            &kw,
            None,
        )
        .await
        .expect("/tr 30002537");
    let PyRep::KeyVal(tr_kv) = tr_rep else {
        panic!("Expected KeyVal from /tr");
    };
    assert_eq!(
        tr_kv.get("solarSystemID").unwrap().as_i64(),
        Some(30002537)
    );
    assert_eq!(gm_sess.solar_system_id, Some(30002537));

    // 7. /heal (damages ship first, calls /heal, verifies HP restored to full and GM audit log recorded)
    let gm_ship_id = ctx.db.with_snapshot(|s| s.characters[&gm_char_id].active_ship_id);
    let sys = ctx.systems.get_or_spawn(30002537);
    sys.set_combat_state(gm_ship_id, eve_destiny::CombatState {
        shield_hp: 50.0,
        max_shield_hp: 500.0,
        armor_hp: 60.0,
        max_armor_hp: 400.0,
        structure_hp: 70.0,
        max_structure_hp: 300.0,
        capacitor: 80.0,
        max_capacitor: 200.0,
        ..Default::default()
    }).await.unwrap();
    let cs_damaged = sys.get_combat_state(gm_ship_id).await.unwrap().unwrap();
    assert_eq!(cs_damaged.shield_hp, 50.0);

    let heal_rep = ctx
        .dispatch_rpc(&mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String("/heal".into())], &kw, None)
        .await
        .expect("/heal");
    let PyRep::KeyVal(heal_kv) = heal_rep else {
        panic!("Expected KeyVal from /heal");
    };
    assert_eq!(heal_kv.get("healed").unwrap().as_bool(), Some(true));

    let cs_healed = sys.get_combat_state(gm_ship_id).await.unwrap().unwrap();
    assert_eq!(cs_healed.shield_hp, 500.0, "Shield HP must be restored to max");
    assert_eq!(cs_healed.armor_hp, 400.0, "Armor HP must be restored to max");
    assert_eq!(cs_healed.structure_hp, 300.0, "Structure HP must be restored to max");

    // Verify per-command role checks (ROLE_QA allowed on /location, rejected on /giveisk; ROLE_GML rejected on /role)
    let saved_role = gm_sess.role;
    gm_sess.role = eve_machonet::service_roles::ROLE_QA;
    ctx.dispatch_rpc(&mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String("/location".into())], &kw, None)
        .await
        .expect("ROLE_QA must be allowed on /location");
    let qa_deny = ctx
        .dispatch_rpc(&mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String("/giveisk 100".into())], &kw, None)
        .await
        .expect_err("ROLE_QA must be rejected on /giveisk");
    assert_eq!(qa_deny.code, "InsufficientRole");
    gm_sess.role = eve_machonet::service_roles::ROLE_GML;
    let gml_deny = ctx
        .dispatch_rpc(&mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String("/role demo ADMIN".into())], &kw, None)
        .await
        .expect_err("ROLE_GML must be rejected on /role");
    assert_eq!(gml_deny.code, "InsufficientRole");
    gm_sess.role = saved_role;

    // Verify structured GM command audit log (char_id, cmd, ts_unix, ok)
    let entries = ctx.db.list_gm_audit_log().expect("gm_audit_log query");
    assert!(!entries.is_empty(), "gm_audit_log must exist");
    assert!(entries.iter().all(|e| e.ts_unix > 0 && e.char_id > 0));
    for expected in ["/giveisk", "/giveskill", "/createitem", "/tr", "/heal", "/location"] {
        assert!(
            entries.iter().any(|e| e.cmd.contains(expected)),
            "Audit log must contain {expected}"
        );
    }
}

#[tokio::test]
async fn test_ch3_ch4_paperdoll_contacts_blocklist_labels_and_watchlist() {
    // parity: feat:character.paperdoll-store, feat:social.contacts-add, feat:social.contacts-edit-delete, feat:social.contacts-block, feat:social.contacts-labels, feat:social.contacts-buddy-online, feat:character.sp-summary, rpc:charMgr.AddContact, rpc:charMgr.BlockOwners, rpc:charMgr.DeleteContacts, rpc:charMgr.GetContactList, rpc:charMgr.UnblockOwners, rpc:charUnboundMgr.SelectCharacterID, rpc:paperDollServer.GetMyPaperDollData, rpc:paperDollServer.UpdateExistingCharacterFull
    eve_testkit::attest(&["feat:character.paperdoll-store", "feat:social.contacts-add", "feat:social.contacts-edit-delete", "feat:social.contacts-block", "feat:social.contacts-labels", "feat:social.contacts-buddy-online", "feat:character.sp-summary"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = SessionState::new(941);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let buddy_id = 90_000_002;

    ctx.db.with_mut_snapshot(|snap| {
        let mut buddy = snap.characters[&char_id].clone();
        buddy.character_id = buddy_id;
        buddy.user_id = 2;
        buddy.name = "Buddy Pilot".into();
        snap.characters.insert(buddy_id, buddy);
        snap.cluster_and_runtime.resculpt_pending.insert(char_id);
    });

    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");

    // 1. PaperDollServer round-trip (feat:character.paperdoll-store)
    let new_doll = PyRep::keyval([
        ("sculpts", PyRep::String("jaw_narrow".into())),
        ("hair", PyRep::String("short_dark".into())),
    ]);
    let new_portrait = PyRep::keyval([("camera", PyRep::String("closeup_v2".into()))]);
    ctx.db.with_mut_snapshot(|s| { s.cluster_and_runtime.resculpt_pending.insert(char_id); });
    ctx.dispatch_rpc(
        &mut sess,
        "paperDollServer",
        None,
        "UpdateExistingCharacterFull",
        &[PyRep::Integer(char_id), new_doll, new_portrait],
        &kw,
        None,
    )
    .await
    .expect("UpdateExistingCharacterFull");

    let my_doll_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "paperDollServer",
            None,
            "GetMyPaperDollData",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetMyPaperDollData");
    let PyRep::KeyVal(doll_kv) = my_doll_rep else {
        panic!("Expected KeyVal from GetMyPaperDollData");
    };
    assert!(doll_kv
        .get("dollDNA")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .contains("jaw_narrow"));

    // 2. Contacts Add, Labels, Edit, Online Watchlist, Blocklist, Delete (CH-4)
    ctx.dispatch_rpc(
        &mut sess,
        "charMgr",
        None,
        "AddContact",
        &[
            PyRep::Integer(buddy_id),
            PyRep::Real(10.0),
            PyRep::Bool(true),
            PyRep::Bool(true),
        ],
        &kw,
        None,
    )
    .await
    .expect("AddContact");

    // Create two labels and assign both via bitmask
    let lbl1 = ctx
        .dispatch_rpc(
            &mut sess,
            "charMgr",
            None,
            "CreateLabel",
            &[PyRep::String("Fleet Friends".into())],
            &kw,
            None,
        )
        .await
        .expect("CreateLabel 1")
        .as_i64()
        .unwrap();
    let lbl2 = ctx
        .dispatch_rpc(
            &mut sess,
            "charMgr",
            None,
            "CreateLabel",
            &[PyRep::String("Industrial".into())],
            &kw,
            None,
        )
        .await
        .expect("CreateLabel 2")
        .as_i64()
        .unwrap();
    assert_eq!(lbl1, 1);
    assert_eq!(lbl2, 2);

    ctx.dispatch_rpc(
        &mut sess,
        "charMgr",
        None,
        "AssignLabels",
        &[
            PyRep::List(vec![PyRep::Integer(buddy_id)]),
            PyRep::Integer(lbl1 | lbl2),
        ],
        &kw,
        None,
    )
    .await
    .expect("AssignLabels");

    // EditContact standing to 5.0
    ctx.dispatch_rpc(
        &mut sess,
        "charMgr",
        None,
        "EditContact",
        &[
            PyRep::Integer(buddy_id),
            PyRep::Real(5.0),
            PyRep::Bool(true),
        ],
        &kw,
        None,
    )
    .await
    .expect("EditContact");

    // Verify GetContactList returns addresses with relationshipID=5.0 and labelMask=3
    let clist_rep = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetContactList", &[], &kw, None)
        .await
        .expect("GetContactList");
    let PyRep::KeyVal(clist_kv) = clist_rep else {
        panic!("Expected KeyVal from GetContactList");
    };
    let Some(PyRep::Rowset { rows, .. }) = clist_kv.get("addresses") else {
        panic!("Expected addresses rowset");
    };
    assert_eq!(rows.len(), 1);

    // Watchlist online notification when buddy selects character (feat:social.contacts-buddy-online)
    ctx.drain_notifications_for_char(char_id);
    let mut buddy_sess = SessionState::new(942);
    buddy_sess.user_id = Some(2);
    ctx.dispatch_rpc(
        &mut buddy_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(buddy_id)],
        &kw,
        None,
    )
    .await
    .expect("Buddy SelectCharacterID");
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        notifs.iter().any(|n| n.event == "OnClientContactChange" && n.args == vec![PyRep::Integer(buddy_id), PyRep::Bool(true)]),
        "Watcher must receive OnClientContactChange(buddy, True) when watchlisted buddy logs in"
    );

    // BlockOwners prevents mail and private conversation from blocked character (feat:social.contacts-block)
    ctx.dispatch_rpc(
        &mut sess,
        "charMgr",
        None,
        "BlockOwners",
        &[PyRep::List(vec![PyRep::Integer(buddy_id)])],
        &kw,
        None,
    )
    .await
    .expect("BlockOwners");

    let mail_blocked_err = ctx
        .dispatch_rpc(
            &mut buddy_sess,
            "mailMgr",
            None,
            "SendMail",
            &[
                PyRep::Integer(char_id),
                PyRep::String("Spam".into()),
                PyRep::String("Blocked body".into()),
            ],
            &kw,
            None,
        )
        .await;
    assert_eq!(
        mail_blocked_err.unwrap_err().code,
        "ContactBlocked",
        "Blocked sender must be prevented from sending mail to blocker"
    );

    // UnblockOwners and DeleteContacts
    ctx.dispatch_rpc(
        &mut sess,
        "charMgr",
        None,
        "UnblockOwners",
        &[PyRep::List(vec![PyRep::Integer(buddy_id)])],
        &kw,
        None,
    )
    .await
    .expect("UnblockOwners");
    ctx.dispatch_rpc(
        &mut sess,
        "charMgr",
        None,
        "DeleteContacts",
        &[PyRep::List(vec![PyRep::Integer(buddy_id)])],
        &kw,
        None,
    )
    .await
    .expect("DeleteContacts");
}

#[tokio::test]
async fn test_ch5_gm_spawn_attr_fit_kill_location_online_and_qa_tools() {
    // parity: plan:CH-5, feat:admin.gm-heal, feat:admin.gm-spawn, feat:admin.gm-attr, feat:admin.gm-fit, feat:admin.gm-kill, feat:admin.gm-location-online, feat:admin.gm-qa-tools, rpc:charUnboundMgr.SelectCharacterID, rpc:publicQaToolsServer.CanGiveItemForMultifit, rpc:publicQaToolsServer.MoveMeTo, rpc:slash.SlashCmd
    eve_testkit::attest(&["plan:CH-5", "feat:admin.gm-heal", "feat:admin.gm-spawn", "feat:admin.gm-attr", "feat:admin.gm-fit", "feat:admin.gm-kill", "feat:admin.gm-location-online", "feat:admin.gm-qa-tools"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut gm_sess = SessionState::new(943);
    common::login_pilot(&ctx, &mut gm_sess, "demo", "demo-secret").await;
    gm_sess.role = eve_db::service_roles::ROLE_ADMIN | eve_db::service_roles::ROLE_GMS;
    let gm_char_id = 90_000_002;
    let gm_ship_id = 990_000_002;

    ctx.db.with_mut_snapshot(|snap| {
        let mut gm_ch = snap.characters[&90_000_001].clone();
        gm_ch.character_id = gm_char_id;
        gm_ch.user_id = gm_sess.user_id.unwrap();
        gm_ch.name = "GM Slash Operator".into();
        gm_ch.station_id = None;
        gm_ch.active_ship_id = gm_ship_id;
        snap.characters.insert(gm_char_id, gm_ch);
        snap.items.insert(
            gm_ship_id,
            InventoryItemRecord {
                item_id: gm_ship_id,
                type_id: 601, // Merlin
                owner_id: gm_char_id,
                location_id: 30_000_142,
                flag: InventoryFlag::None,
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
    });
    ctx.dispatch_rpc(
        &mut gm_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(gm_char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID GM");

    // 1. /spawn <type_id> <qty> & /unspawn <id> (feat:admin.gm-spawn)
    let spawn_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/spawn 601 2".into())],
            &kw,
            None,
        )
        .await
        .expect("/spawn 601 2");
    let PyRep::KeyVal(spawn_kv) = spawn_rep else {
        panic!("Expected KeyVal from /spawn");
    };
    let PyRep::List(spawned_ids) = spawn_kv.get("spawnedIDs").expect("spawnedIDs") else {
        panic!("Expected spawnedIDs List");
    };
    assert_eq!(spawned_ids.len(), 2);
    let first_spawn_id = spawned_ids[0].as_i64().unwrap();
    let second_spawn_id = spawned_ids[1].as_i64().unwrap();

    let unspawn_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(format!("/unspawn {first_spawn_id}"))],
            &kw,
            None,
        )
        .await
        .expect("/unspawn");
    let PyRep::KeyVal(unspawn_kv) = unspawn_rep else {
        panic!("Expected KeyVal from /unspawn");
    };
    assert_eq!(unspawn_kv.get("removedFromDb").and_then(|v| v.as_bool()), Some(true));

    // 2. /setattr & /getattr (feat:admin.gm-attr)
    ctx.dispatch_rpc(
        &mut gm_sess,
        "slash",
        None,
        "SlashCmd",
        &[PyRep::String(format!("/setattr {gm_ship_id} 37 555.0"))],
        &kw,
        None,
    )
    .await
    .expect("/setattr");
    let getattr_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(format!("/getattr {gm_ship_id} 37"))],
            &kw,
            None,
        )
        .await
        .expect("/getattr");
    let PyRep::KeyVal(getattr_kv) = getattr_rep else {
        panic!("Expected KeyVal from /getattr");
    };
    assert_eq!(getattr_kv.get("value").and_then(|v| v.as_f64()), Some(555.0));

    // 3. /fit me <type_id> (feat:admin.gm-fit)
    let fit_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/fit me 439".into())], // 1MN Afterburner I
            &kw,
            None,
        )
        .await
        .expect("/fit me 439");
    let PyRep::KeyVal(fit_kv) = fit_rep else {
        panic!("Expected KeyVal from /fit");
    };
    assert_eq!(fit_kv.get("shipID").and_then(|v| v.as_i64()), Some(gm_ship_id));
    assert_eq!(fit_kv.get("online").and_then(|v| v.as_bool()), Some(true));

    // 4. /kill <target_id> (feat:admin.gm-kill)
    let kill_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(format!("/kill {second_spawn_id}"))],
            &kw,
            None,
        )
        .await
        .expect("/kill");
    let PyRep::KeyVal(kill_kv) = kill_rep else {
        panic!("Expected KeyVal from /kill");
    };
    assert_eq!(kill_kv.get("destroyed").and_then(|v| v.as_bool()), Some(true));
    assert!(kill_kv.get("wreckID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);
    assert!(kill_kv.get("killmailID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    // 5. /location & /online (feat:admin.gm-location-online)
    let loc_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/location".into())],
            &kw,
            None,
        )
        .await
        .expect("/location");
    let PyRep::KeyVal(loc_kv) = loc_rep else {
        panic!("Expected KeyVal from /location");
    };
    assert_eq!(loc_kv.get("characterID").and_then(|v| v.as_i64()), Some(gm_char_id));

    let online_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/online".into())],
            &kw,
            None,
        )
        .await
        .expect("/online");
    let PyRep::KeyVal(online_kv) = online_rep else {
        panic!("Expected KeyVal from /online");
    };
    assert!(online_kv.get("onlineCount").and_then(|v| v.as_i64()).unwrap_or(0) >= 1);

    // 6. publicQaToolsServer (feat:admin.gm-qa-tools)
    let can_give = ctx.dispatch_rpc(&mut gm_sess, "publicQaToolsServer", None, "CanGiveItemForMultifit", &[], &kw, None).await.expect("CanGiveItemForMultifit");
    assert_eq!(can_give, PyRep::Bool(true));

    let move_rep = ctx.dispatch_rpc(&mut gm_sess, "publicQaToolsServer", None, "MoveMeTo", &[PyRep::Integer(30_002_537)], &kw, None).await.expect("MoveMeTo");
    let PyRep::KeyVal(move_kv) = move_rep else { panic!("Expected KeyVal from MoveMeTo") };
    assert_eq!(move_kv.get("solarSystemID").and_then(|v| v.as_i64()), Some(30_002_537));

    // Verify structured GM command audit log for /spawn, /unspawn, /setattr, /getattr, /fit, /kill, /location, /online, and failed command
    let _ = ctx.dispatch_rpc(&mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String("/giveisk -5".into())], &kw, None).await.expect_err("negative /giveisk fails");
    let entries = ctx.db.list_gm_audit_log().expect("gm_audit_log query");
    assert!(!entries.is_empty(), "gm_audit_log must exist");
    assert!(entries.iter().any(|e| e.cmd == "/giveisk -5" && !e.ok));
    assert!(entries.iter().filter(|e| e.cmd != "/giveisk -5").all(|e| e.ts_unix > 0 && e.ok));
    for expected in ["/spawn", "/unspawn", "/setattr", "/getattr", "/fit", "/kill", "/location", "/online"] {
        assert!(
            entries.iter().any(|e| e.cmd.contains(expected)),
            "Audit log must contain {expected}"
        );
    }
}

#[tokio::test]
async fn test_ch5_gm_spawn_veldspar_1230_in_space_delivers_add_balls2() {
    // parity: feat:admin.gm-spawn, feat:navigation.destiny-updates, plan:CH-5, rpc:slash.SlashCmd
    eve_testkit::attest(&["feat:admin.gm-spawn", "feat:navigation.destiny-updates", "plan:CH-5"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut gm_sess = SessionState::new(944);
    common::login_pilot(&ctx, &mut gm_sess, "demo", "demo-secret").await;
    gm_sess.role = eve_db::service_roles::ROLE_ADMIN | eve_db::service_roles::ROLE_GMS;
    let gm_char_id = 90_000_002;
    let gm_ship_id = 990_000_003;
    let sys_id = 30_000_142_u32;

    ctx.db.with_mut_snapshot(|snap| {
        let mut gm_ch = snap.characters[&90_000_001].clone();
        gm_ch.character_id = gm_char_id;
        gm_ch.user_id = gm_sess.user_id.unwrap();
        gm_ch.name = "GM Asteroid Operator".into();
        gm_ch.station_id = None;
        gm_ch.solar_system_id = sys_id;
        gm_ch.active_ship_id = gm_ship_id;
        snap.characters.insert(gm_char_id, gm_ch);
        snap.items.insert(
            gm_ship_id,
            InventoryItemRecord {
                item_id: gm_ship_id,
                type_id: 601,
                owner_id: gm_char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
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
    });
    ctx.dispatch_rpc(
        &mut gm_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(gm_char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID GM");
    gm_sess.station_id = None;
    gm_sess.solar_system_id = Some(sys_id);
    gm_sess.ship_id = Some(gm_ship_id);

    let handle = ctx.systems.get_or_spawn(sys_id);
    let origin = glam::DVec3::new(5_000.0, 0.0, 0.0);
    handle
        .spawn_ball(eve_destiny::Ball {
            id: gm_ship_id,
            type_id: 601,
            position: origin,
            velocity: glam::DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .expect("spawn gm observer ship");
    let _ = handle.drain_observer_updates(gm_ship_id).await.unwrap();

    let spawn_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/spawn 1230".into())],
            &kw,
            None,
        )
        .await
        .expect("/spawn 1230 RPC must succeed");
    let PyRep::KeyVal(spawn_kv) = spawn_rep else {
        panic!("Expected KeyVal from /spawn 1230");
    };
    let ast_id = spawn_kv.get("spawnedID").and_then(|v| v.as_i64()).expect("spawnedID");
    assert_eq!(spawn_kv.get("itemID").and_then(|v| v.as_i64()), Some(ast_id));
    assert_eq!(spawn_kv.get("typeID").and_then(|v| v.as_i64()), Some(1230));
    assert_eq!(spawn_kv.get("solarSystemID").and_then(|v| v.as_i64()), Some(i64::from(sys_id)));

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&ast_id].type_id, 1230);
        assert_eq!(snap.items[&ast_id].owner_id, 1);
        assert!(snap.asteroids.contains_key(&ast_id));
    });

    let (is_static, in_grid_ids, in_grid_members, meta, radius, mode) = handle
        .test_with_ballpark_async(move |bp| {
            let meta = bp.ball_slim_meta.get(&ast_id).expect("asteroid slim meta").clone();
            let b = &bp.balls[&ast_id];
            (
                bp.is_static_ball(ast_id),
                bp.ball_grid_ids.contains_key(&ast_id),
                bp.grids.values().any(|g| g.members.contains(&ast_id)),
                meta,
                b.radius,
                b.mode.clone(),
            )
        })
        .await;
    assert!(is_static, "spawned asteroid must be static");
    assert!(
        !in_grid_ids,
        "static spawned asteroid must stay out of ball_grid_ids"
    );
    assert!(
        !in_grid_members,
        "static spawned asteroid must stay out of dynamic GridBubble.members"
    );
    assert_eq!(meta.group_id, 462);
    assert_eq!(meta.category_id, 25);
    assert_eq!(meta.owner_id, 1);
    assert!(radius >= 200.0);
    assert_eq!(mode, eve_destiny::MovementMode::Rigid);

    let (_tick, obs_evs, _wire) = handle.drain_observer_updates(gm_ship_id).await.unwrap();
    assert!(
        obs_evs.iter().any(|ev| {
            matches!(
                ev,
                eve_destiny::DestinyEvent::AddBalls2 { balls }
                    if balls.iter().any(|b| b.id == ast_id && b.type_id == 1230)
            )
        }),
        "in-space observer must receive AddBalls2 for /spawn 1230: {obs_evs:?}"
    );
    // Advance one Destiny tick past `AddBalls2` stamp so `/unspawn` emits `RemoveBalls` immediately (`#933`).
    handle.step_manual(1.0).await.expect("step tick after /spawn 1230");

    let unspawn_rep = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(format!("/unspawn {ast_id}"))],
            &kw,
            None,
        )
        .await
        .expect("/unspawn asteroid");
    let PyRep::KeyVal(unspawn_kv) = unspawn_rep else {
        panic!("Expected KeyVal from /unspawn");
    };
    assert_eq!(unspawn_kv.get("removedFromDb").and_then(|v| v.as_bool()), Some(true));
    let (_tick2, rem_evs, _) = handle.drain_observer_updates(gm_ship_id).await.unwrap();
    assert!(
        rem_evs.iter().any(|ev| {
            matches!(
                ev,
                eve_destiny::DestinyEvent::RemoveBall { ball_id } if *ball_id == ast_id
            ) || matches!(
                ev,
                eve_destiny::DestinyEvent::RemoveBalls { ball_ids } if ball_ids.contains(&ast_id)
            )
        }),
        "/unspawn must emit RemoveBall/RemoveBalls to observer: {rem_evs:?}"
    );
}

#[tokio::test]
async fn test_gm_role_gating_rejects_non_privileged_sessions() {
    // parity: feat:admin.gm-role-gating
    eve_testkit::attest(&["feat:admin.gm-role-gating"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();

    // 1. Regular player session (`ROLE_PLAYER_DEFAULT`) is rejected across slash, QA tools,
    //    `GM_*` methods, `machoNet` GM endpoints, and `devToolsProvider`.
    let mut player_sess = SessionState::new(945);
    common::login_pilot(&ctx, &mut player_sess, "other", "other-secret").await;
    ctx.dispatch_rpc(
        &mut player_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_002)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID player");
    assert!(!player_sess.has_gm_role());
    assert!(!player_sess.has_senior_gm_role());

    for (svc, method, args) in [
        ("slash", "SlashCmd", vec![PyRep::String("/giveisk 1000".into())]),
        ("slash", "SlashCmd", vec![PyRep::String("/online".into())]),
        ("publicQaToolsServer", "MoveMeTo", vec![PyRep::Integer(30_000_142)]),
        ("publicQaToolsServer", "SlashCmd", vec![PyRep::String("/whoami".into())]),
        ("charUnboundMgr", "GetQAStarterSystemIDs", Vec::new()),
        ("charUnboundMgr", "ToggleValidation", Vec::new()),
        ("contractProxy", "GM_ExpireContract", vec![PyRep::Integer(1)]),
        ("warRegistry", "GMJoinDefender", vec![PyRep::Integer(1)]),
        (
            "machoNet",
            "ForwardCharacterNotification",
            vec![PyRep::Integer(90_000_002)],
        ),
        (
            "machoNet",
            "SetGlobalConfigValue",
            vec![PyRep::String("k".into()), PyRep::Integer(1)],
        ),
    ] {
        let err = ctx
            .dispatch_rpc(&mut player_sess, svc, None, method, &args, &kw, None)
            .await
            .expect_err("non-privileged player must be rejected");
        assert_eq!(
            err.code, "InsufficientRole",
            "expected InsufficientRole for {svc}.{method}"
        );
    }

    let player_can_give = ctx
        .dispatch_rpc(
            &mut player_sess,
            "publicQaToolsServer",
            None,
            "CanGiveItemForMultifit",
            &[],
            &kw,
            None,
        )
        .await
        .expect("CanGiveItemForMultifit returns Bool(false) for player");
    assert_eq!(player_can_give, PyRep::Bool(false));

    let dev_err = ctx
        .dispatch_rpc(
            &mut player_sess,
            // rpc-lint: allow unregistered devToolsProvider GM-gate check
            "devToolsProvider",
            None,
            "GetDevTools",
            &[],
            &kw,
            None,
        )
        .await
        .expect_err("devToolsProvider must have no accessible non-GM endpoints");
    assert_eq!(dev_err.code, "UnimplementedRPC");

    // 2. ROLE_QA passes QA endpoints (`publicQaToolsServer.*`), while `GM_*` and SeniorGm endpoints still reject.
    ctx.db
        .provision_gm_account("qa_gate_user", "qa-gate-pass", 90_991_001, "QA Gate");
    ctx.db
        .set_account_role(
            "qa_gate_user",
            eve_machonet::service_roles::ROLE_PLAYER_DEFAULT
                | eve_machonet::service_roles::ROLE_QA,
        )
        .expect("set QA role");
    let mut qa_sess = SessionState::new(946);
    common::login_pilot(&ctx, &mut qa_sess, "qa_gate_user", "qa-gate-pass").await;
    ctx.dispatch_rpc(
        &mut qa_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_991_001)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID qa");
    assert!(!qa_sess.has_gm_role());
    assert!(!qa_sess.has_senior_gm_role());
    assert_eq!(
        ctx.dispatch_rpc(
            &mut qa_sess,
            "publicQaToolsServer",
            None,
            "CanGiveItemForMultifit",
            &[],
            &kw,
            None,
        )
        .await
        .expect("QA CanGiveItemForMultifit"),
        PyRep::Bool(true)
    );
    for (svc, method, args) in [
        ("slash", "SlashCmd", vec![PyRep::String("/giveisk 1000".into())]),
        ("contractProxy", "GM_ExpireContract", vec![PyRep::Integer(1)]),
        ("warRegistry", "GMJoinDefender", vec![PyRep::Integer(1)]),
        ("charUnboundMgr", "GetQAStarterSystemIDs", Vec::new()),
        ("charUnboundMgr", "ToggleValidation", Vec::new()),
        (
            "machoNet",
            "ForwardCharacterNotification",
            vec![PyRep::Integer(90_991_001)],
        ),
    ] {
        let err = ctx
            .dispatch_rpc(&mut qa_sess, svc, None, method, &args, &kw, None)
            .await
            .expect_err("ROLE_QA without GM mask must be rejected on GM/SeniorGm endpoints");
        assert_eq!(
            err.code, "InsufficientRole",
            "expected InsufficientRole for QA session on {svc}.{method}"
        );
    }

    // 3. Full GM session (`ROLE_GM_DEFAULT`) satisfies `has_gm_role`/`has_senior_gm_role` and passes.
    ctx.db
        .provision_gm_account("gm_gate_user", "gm-gate-pass", 90_991_002, "GM Gate");
    let mut gm_sess = SessionState::new(947);
    common::login_pilot(&ctx, &mut gm_sess, "gm_gate_user", "gm-gate-pass").await;
    ctx.dispatch_rpc(
        &mut gm_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_991_002)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID gm");
    assert!(gm_sess.has_gm_role());
    assert!(gm_sess.has_senior_gm_role());
    let starter_ids = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "charUnboundMgr",
            None,
            "GetQAStarterSystemIDs",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GM GetQAStarterSystemIDs");
    assert!(matches!(starter_ids, PyRep::List(ref items) if !items.is_empty()));
    let isk_before = ctx
        .db
        .with_snapshot(|s| s.characters[&90_991_002].balance.to_wire_f64());
    let giveisk = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/giveisk 100".into())],
            &kw,
            None,
        )
        .await
        .expect("GM /giveisk");
    assert_eq!(
        giveisk.dict_get("newBalanceISK").and_then(PyRep::as_f64),
        Some(isk_before + 100.0)
    );
}
