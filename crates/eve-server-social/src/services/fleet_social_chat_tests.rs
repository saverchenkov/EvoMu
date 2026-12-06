//! Unit tests for `fleet_social_chat` XMPP/LSC channels, moderation, delayed local, and contacts/CSPA.

#[cfg(test)]
#[path = "fleet_social_chat_channels_tests.rs"]
mod fleet_social_chat_channels_tests;

#[cfg(test)]
#[path = "fleet_social_chat_auth_ops_cov_tests.rs"]
mod fleet_social_chat_auth_ops_cov_tests;

use super::*;
use crate::services::fleet_social::fleet_social_fleet_ops::fleet_social_fleet_ops_tests::{
    clone_char_with, test_ctx_with_clock,
};
use eve_machonet::SessionState;
use std::collections::{HashMap, HashSet};

fn encode_xmpp_base64_for_test(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[test]
fn chat_auth_help_rookie_prefs_resync_and_delayed_pruning() {
    let ctx = test_ctx_with_clock(1_800_005_000);
    let kw = HashMap::new();

    // Unauthenticated rejected
    let mut unauth = SessionState::new(1);
    assert_eq!(
        handle_chat_and_social(&ctx, &mut unauth, "chatAuthenticationService", "GetAuthenticationToken", &[], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "Unauthorized"
    );

    let mut session = SessionState::new(2);
    session.user_id = Some(90_000_001);
    session.character_id = Some(90_000_001);
    session.corporation_id = Some(98_000_001);
    session.alliance_id = Some(99_000_001);
    session.fleet_id = Some(700_001);
    session.solar_system_id = Some(31_000_005); // Wormhole delayed local

    // XMPP auth token & hostname
    let tok = handle_chat_and_social(&ctx, &mut session, "chatAuthenticationService", "GetAuthenticationToken", &[], &kw)
        .unwrap()
        .unwrap();
    let tok_str = tok.as_str().unwrap();
    assert!(tok_str.len() >= 32);
    assert!(tok_str.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!tok_str.starts_with("evomu-xmpp-token-"));
    let tok_repeat = handle_chat_and_social(&ctx, &mut session, "chatAuthenticationService", "GetAuthenticationToken", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(tok_repeat.as_str().unwrap(), tok_str);
    let host = handle_chat_and_social(&ctx, &mut session, "XmppChatMgr", "Hostname", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(host.as_str().unwrap(), "chat.evomu.local");

    // GetHelpChannel across languages
    for (lang, expected) in [
        ("de", "help_de"),
        ("fr", "help_fr"),
        ("ru", "help_ru"),
        ("ja", "help_ja"),
        ("zh", "help_zh"),
        ("ko", "help_ko"),
        ("es", "help_es"),
        ("en-us", "help_en"),
    ] {
        let ch = handle_chat_and_social(
            &ctx,
            &mut session,
            "XmppChatMgr",
            "GetHelpChannel",
            &[PyRep::String(lang.into())],
            &kw,
        )
        .unwrap()
        .unwrap();
        assert_eq!(ch.as_str().unwrap(), expected);
    }

    // GetRookieChannel: recent character gets rookie_help, veteran (>30d) gets None
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.create_date_unix = 1_800_005_000 - 5 * 86_400;
        }
    });
    assert_eq!(
        handle_chat_and_social(&ctx, &mut session, "XmppChatMgr", "GetRookieChannel", &[], &kw)
            .unwrap()
            .unwrap()
            .as_str()
            .unwrap(),
        "rookie_help"
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.create_date_unix = 1_800_005_000 - 45 * 86_400;
        }
    });
    assert_eq!(
        handle_chat_and_social(&ctx, &mut session, "XmppChatMgr", "GetRookieChannel", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::None
    );

    // EnsureResourceWarsChannelExists & ResyncSystemChannelAccess in J-space (delayed local)
    let rw = handle_chat_and_social(
        &ctx,
        &mut session,
        "XmppChatMgr",
        "EnsureResourceWarsChannelExists",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::KeyVal(rw_kv) = rw else { panic!() };
    assert_eq!(rw_kv.get("channelID").unwrap().as_str().unwrap(), "resourcewars:31000005");

    let rs = handle_chat_and_social(
        &ctx,
        &mut session,
        "XmppChatMgr",
        "ResyncSystemChannelAccess",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::List(rs_list) = rs else { panic!() };
    assert!(rs_list.contains(&PyRep::String("local_31000005".into())));

    // Seed delayed speaker witness and jump to Jita (30_000_142) -> Resync prunes old delayed local
    ctx.social_extras()
        .lock()
        .unwrap()
        .delayed_local_speakers
        .insert("solarsystemid2:31000005".into(), HashSet::from([90_000_002]));
    session.solar_system_id = Some(30_000_142);
    let rs2 = handle_chat_and_social(
        &ctx,
        &mut session,
        "XmppChatMgr",
        "ResyncSystemChannelAccess",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::List(rs2_list) = rs2 else { panic!() };
    assert!(rs2_list.contains(&PyRep::String("local_30000142".into())));
    assert!(!rs2_list.contains(&PyRep::String("local_31000005".into())));
    assert!(
        ctx.social_extras()
            .lock()
            .unwrap()
            .delayed_local_speakers
            .get("solarsystemid2:31000005")
            .is_some_and(|s| s.is_empty())
    );

    // GetDeprecatedPrefsFallback returns joined channels
    let prefs = handle_chat_and_social(
        &ctx,
        &mut session,
        "XmppChatMgr",
        "GetDeprecatedPrefsFallback",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::Dict(pref_entries) = prefs else { panic!() };
    assert!(pref_entries.iter().any(|(k, _)| k.as_str() == Some("solarsystemid2:30000142")));
}

#[test]
fn chat_contacts_settings_cspa_charges_notes_and_extract_ids() {
    let ctx = test_ctx_with_clock(1_800_006_000);
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let c1 = clone_char_with(snap, 90_000_001, "Alpha", 98_000_001, 30_000_142, 100_000_001);
        let c2 = clone_char_with(snap, 90_000_012, "Stranger", 98_000_999, 30_000_142, 100_000_012);
        snap.characters.insert(90_000_001, c1);
        snap.characters.insert(90_000_012, c2);
    });

    let mut session = SessionState::new(10);
    session.user_id = Some(90_000_001);
    session.character_id = Some(90_000_001);

    // GetSettingsInfo + LogSettings
    assert!(handle_chat_and_social(&ctx, &mut session, "charMgr", "GetSettingsInfo", &[], &kw)
        .unwrap()
        .is_ok());

    let mut target_sess = SessionState::new(11);
    target_sess.user_id = Some(90_000_012);
    target_sess.character_id = Some(90_000_012);
    let log_res = handle_chat_and_social(
        &ctx,
        &mut target_sess,
        "charMgr",
        "LogSettings",
        &[PyRep::Real(5_000.0)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!((log_res.as_f64().unwrap() - 5_000.0).abs() < 1e-6);

    // CSPAChargedAction & CSPAChargedActionForMany deduct 5_000 + default 2_950 = 7_950 ISK
    let initial_bal = ctx.db.with_snapshot(|s| s.characters.get(&90_000_001).unwrap().balance.0);
    let single_fee = handle_chat_and_social(
        &ctx,
        &mut session,
        "charMgr",
        "CSPAChargedAction",
        &[PyRep::Integer(90_000_012)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!((single_fee.as_f64().unwrap() - 5_000.0).abs() < 1e-6);

    let many_fee = handle_chat_and_social(
        &ctx,
        &mut session,
        "charMgr",
        "CSPAChargedActionForMany",
        &[PyRep::List(vec![PyRep::Integer(90_000_012), PyRep::Integer(90_000_013)])],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!((many_fee.as_f64().unwrap() - 7_950.0).abs() < 1e-6);
    let after_bal = ctx.db.with_snapshot(|s| s.characters.get(&90_000_001).unwrap().balance.0);
    assert_eq!(initial_bal - after_bal, IskCents::from_isk(12_950).0);

    // Contacts delegation: AddContact -> stranger becomes friendly (0 ISK CSPA!)
    handle_chat_and_social(
        &ctx,
        &mut target_sess,
        "charMgr",
        "AddContact",
        &[PyRep::Integer(90_000_001), PyRep::Real(10.0), PyRep::Integer(0), PyRep::Bool(false), PyRep::Bool(false)],
        &kw,
    )
    .unwrap()
    .unwrap();
    let free_fee = handle_chat_and_social(
        &ctx,
        &mut session,
        "charMgr",
        "CSPAChargedAction",
        &[PyRep::Integer(90_000_012)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!((free_fee.as_f64().unwrap() - 0.0).abs() < 1e-6);

    assert!(handle_chat_and_social(&ctx, &mut session, "charMgr", "GetContactList", &[], &kw)
        .unwrap()
        .is_ok());

    // SetNote & GetNote roundtrip + extract_id_list helper + unmatched
    handle_chat_and_social(
        &ctx,
        &mut session,
        "charMgr",
        "SetNote",
        &[PyRep::Integer(90_000_012), PyRep::String("Cyno alt".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    let note = handle_chat_and_social(
        &ctx,
        &mut session,
        "charMgr",
        "GetNote",
        &[PyRep::Integer(90_000_012)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(note.as_str().unwrap(), "Cyno alt");

    assert_eq!(extract_id_list(Some(&PyRep::Tuple(vec![PyRep::Integer(10), PyRep::Integer(20)]))), vec![10, 20]);
    assert_eq!(extract_id_list(Some(&PyRep::Integer(42))), vec![42]);
    assert!(extract_id_list(None).is_empty());
    assert!(handle_chat_and_social(&ctx, &mut session, "other", "UnknownMethod", &[], &kw).is_none());
}

#[test]
fn xmpp_iq_reply_includes_query_child_for_disco_muc_and_expiring_record() {
    let bind = xmpp_iq_reply("<iq type='set' id='iq-1'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'/></iq>", "iq-1");
    assert!(bind.contains("<bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'>"));

    let disco_forme = xmpp_iq_reply(
        "<iq type='get' id='iq-2' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node='forme'></query></iq>",
        "iq-2",
    );
    assert!(disco_forme.contains("xmlns='http://jabber.org/protocol/disco#items'"));
    assert!(disco_forme.contains("node='forme'"));
    assert!(disco_forme.contains("<query"));

    let disco_info = xmpp_iq_reply(
        "<iq type='get' id='iq-3'><query xmlns='http://jabber.org/protocol/disco#info'/></iq>",
        "iq-3",
    );
    assert!(disco_info.contains("<query xmlns='http://jabber.org/protocol/disco#info'>"));
    assert!(disco_info.contains("feature var='http://jabber.org/protocol/muc'"));

    let muc_admin = xmpp_iq_reply(
        "<iq type='get' id='iq-4'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>",
        "iq-4",
    );
    assert!(muc_admin.contains("<query xmlns='http://jabber.org/protocol/muc#admin'/>"));

    let muc_owner = xmpp_iq_reply(
        "<iq type='get' id='iq-5'><query xmlns='http://jabber.org/protocol/muc#owner'/></iq>",
        "iq-5",
    );
    assert!(muc_owner.contains("<query xmlns='http://jabber.org/protocol/muc#owner'/>"));

    let exp = xmpp_iq_reply(
        "<iq type='get' id='iq-6'><query xmlns='urn:xmpp:expiring_record#search'/></iq>",
        "iq-6",
    );
    assert!(exp.contains("<query xmlns='urn:xmpp:expiring_record#search'/>"));

    let fallback = xmpp_iq_reply("<iq type='get' id='iq-7'><ping xmlns='urn:xmpp:ping'/></iq>", "iq-7");
    assert_eq!(fallback, "<iq type='result' id='iq-7'/>");
}

#[test]
fn xmpp_iq_reply_with_ctx_discovers_player_channels_by_name_forme_and_joins_by_xmpp_room_jid() {
    let ctx = test_ctx_with_clock(1_800_006_000);
    let kw = HashMap::new();
    let mut owner_sess = SessionState::new(101);
    owner_sess.user_id = Some(90_000_001);
    owner_sess.character_id = Some(90_000_001);

    // Seed a second pilot character for non-owner / private / ACL / blocklist assertions (#940)
    let other_cid = 90_000_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let base = snap.characters.get(&90_000_001).cloned().unwrap();
        let mut ch2 = base;
        ch2.character_id = other_cid;
        ch2.name = "Other Pilot".into();
        snap.characters.insert(other_cid, ch2);
    });

    let created = handle_chat_and_social(
        &ctx,
        &mut owner_sess,
        "XmppChatMgr",
        "CreatePlayerOwnedChannel",
        &[PyRep::String("Playtest Alpha".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::String(created_chan_id) = created else {
        panic!("expected CreatePlayerOwnedChannel String");
    };
    assert_eq!(created_chan_id, "player_playtest_alpha");

    // Seed a private channel and a password-protected channel owned by 90_000_001.
    ctx.db.with_mut_snapshot(|snap| {
        snap.chat_channels.insert(
            "channel:private_vault".into(),
            ChatChannelRecord {
                channel_id: "channel:private_vault".into(),
                name: "Private Vault".into(),
                motd: String::new(),
                owner_id: Some(90_000_001),
                members: std::collections::HashSet::from([90_000_001]),
                is_system_local: false,
                solar_system_id: None,
                is_private: true,
                operators: std::collections::HashSet::from([90_000_001]),
                password: None,
                is_delayed_local: false,
            },
        );
        snap.chat_channels.insert(
            "channel:secret_vault".into(),
            ChatChannelRecord {
                channel_id: "channel:secret_vault".into(),
                name: "Secret Vault".into(),
                motd: String::new(),
                owner_id: Some(90_000_001),
                members: std::collections::HashSet::from([90_000_001]),
                is_system_local: false,
                solar_system_id: None,
                is_private: false,
                operators: std::collections::HashSet::from([90_000_001]),
                password: Some("hunter2".into()),
                is_delayed_local: false,
            },
        );
    });

    // 0. Unauthenticated `xmpp_iq_reply_with_ctx` fails closed and leaks zero channels (#940).
    let unauth_forme = xmpp_iq_reply_with_ctx(
        Some(&ctx),
        "<iq type='get' id='iq-unauth' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node='forme'/></iq>",
        "iq-unauth",
    );
    assert!(unauth_forme.contains("type='error'"));
    assert!(unauth_forme.contains("<not-authorized"));
    assert!(!unauth_forme.contains("playtest_alpha"));
    assert!(!unauth_forme.contains("private_vault"));

    // Authenticate owner via SASL PLAIN + <bind>; reject unminted & deterministic fallback tokens (#940).
    let mut owner_auth = XmppStreamAuth::default();
    assert!(xmpp_authenticate_sasl_plain(
        &ctx,
        "<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>AGNoYXJfOTAwMDAwMDEAd3JvbmctdG9rZW4=</auth>",
        &mut owner_auth,
    ).is_err());
    let deterministic_b64 =
        encode_xmpp_base64_for_test(b"\0char_90000001\0evomu-xmpp-token-90000001");
    assert!(xmpp_authenticate_sasl_plain(
        &ctx,
        &format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{deterministic_b64}</auth>"),
        &mut owner_auth,
    ).is_err());

    let minted_tok = handle_chat_and_social(
        &ctx,
        &mut owner_sess,
        "chatAuthenticationService",
        "GetAuthenticationToken",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let owner_tok_str = minted_tok.as_str().unwrap();
    assert!(owner_tok_str.len() >= 32);
    assert!(!owner_tok_str.starts_with("evomu-xmpp-token-"));
    let owner_sasl_b64 =
        encode_xmpp_base64_for_test(format!("\0char_90000001\0{owner_tok_str}").as_bytes());
    xmpp_authenticate_sasl_plain(
        &ctx,
        &format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{owner_sasl_b64}</auth>"),
        &mut owner_auth,
    )
    .expect("owner SASL PLAIN");
    let bind_res = xmpp_iq_reply_with_auth_mut(
        Some(&ctx),
        Some(&mut owner_auth),
        "<iq type='set' id='iq-bind'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><resource>eve</resource></bind></iq>",
        "iq-bind",
    );
    assert!(bind_res.contains("<jid>char_90000001@chat.evomu.local/eve</jid>"));

    // 1. Authenticated owner `disco#items` with `node="byname/Playtest Alpha"` returns room JID.
    let byname = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&owner_auth),
        "<iq type='get' id='iq-byname' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node=\"byname/Playtest Alpha\"/></iq>",
        "iq-byname",
    );
    assert!(byname.contains("node='byname/Playtest Alpha'"));
    assert!(byname.contains(
        "<item jid='player_playtest_alpha@conference.chat.evomu.local' name='Playtest Alpha'/>"
    ));

    // 2. Owner `disco#items` with `node='forme'` includes `Playtest Alpha` with `node='owner'`.
    let forme = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&owner_auth),
        "<iq type='get' id='iq-forme' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node='forme'/></iq>",
        "iq-forme",
    );
    assert!(forme.contains(
        "<item jid='player_playtest_alpha@conference.chat.evomu.local' name='Playtest Alpha' node='owner'/>"
    ));

    // 3. Owner `disco#info` on `player_playtest_alpha@conference.chat.evomu.local` returns `name='Playtest Alpha'`.
    let info = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&owner_auth),
        "<iq type='get' id='iq-info' to='player_playtest_alpha@conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#info'/></iq>",
        "iq-info",
    );
    assert!(info.contains("name='Playtest Alpha'"));

    // 4. Non-owner caller cannot see private/passworded channels and never receives `node='owner'` (#940).
    let other_auth = XmppStreamAuth {
        user_id: Some(1),
        character_id: Some(other_cid),
        bound_jid: Some("char_90000002@chat.evomu.local/eve".into()),
        sasl_authenticated: true,
    };
    let other_forme_before = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&other_auth),
        "<iq type='get' id='iq-o1' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node='forme'/></iq>",
        "iq-o1",
    );
    assert!(!other_forme_before.contains("playtest_alpha"));
    assert!(!other_forme_before.contains("node='owner'"));

    let other_byname_priv = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&other_auth),
        "<iq type='get' id='iq-o2' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node=\"byname/Private Vault\"/></iq>",
        "iq-o2",
    );
    assert!(!other_byname_priv.contains("private_vault"));
    let other_info_secret = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&other_auth),
        "<iq type='get' id='iq-o3' to='player_secret_vault@conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#info'/></iq>",
        "iq-o3",
    );
    assert!(other_info_secret.contains("item-not-found"));
    assert!(!other_info_secret.contains("Secret Vault"));

    // 5. Joining via LSC using the XMPP room name `player_playtest_alpha` adds membership without owner node.
    let mut joiner_sess = SessionState::new(102);
    joiner_sess.user_id = Some(90_000_002);
    joiner_sess.character_id = Some(other_cid);
    let joined = handle_chat_and_social(
        &ctx,
        &mut joiner_sess,
        "LSC",
        "JoinChannel",
        &[PyRep::String("player_playtest_alpha".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::KeyVal(joined_kv) = joined else {
        panic!("expected JoinChannel KeyVal");
    };
    assert_eq!(
        joined_kv.get("channelID").and_then(|v| v.as_str()),
        Some("channel:playtest_alpha")
    );
    let other_forme_after = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&other_auth),
        "<iq type='get' id='iq-o4' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node='forme'/></iq>",
        "iq-o4",
    );
    assert!(other_forme_after.contains("<item jid='player_playtest_alpha@conference.chat.evomu.local' name='Playtest Alpha'/>"));
    assert!(!other_forme_after.contains("node='owner'"));

    // 6. Channel ACL deny_list, social_extras blocklist, and owner block filter discovery (#940).
    ctx.social_extras()
        .lock()
        .unwrap()
        .blocked_in_channel
        .entry("channel:playtest_alpha".into())
        .or_default()
        .insert(other_cid);
    let blocked_forme = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&other_auth),
        "<iq type='get' id='iq-o5' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node='forme'/></iq>",
        "iq-o5",
    );
    assert!(!blocked_forme.contains("playtest_alpha"));

    ctx.social_extras().lock().unwrap().blocked_in_channel.clear();
    ctx.db.with_mut_snapshot(|snap| {
        snap.chat_channel_acl
            .entry("channel:playtest_alpha".into())
            .or_default()
            .deny_list
            .insert(other_cid);
    });
    let acl_denied_byname = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&other_auth),
        "<iq type='get' id='iq-o6' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items' node=\"byname/Playtest Alpha\"/></iq>",
        "iq-o6",
    );
    assert!(!acl_denied_byname.contains("playtest_alpha"));

    ctx.db.with_mut_snapshot(|snap| {
        snap.chat_channel_acl.clear();
    });
    ctx.social_extras()
        .lock()
        .unwrap()
        .blocked
        .entry(90_000_001)
        .or_default()
        .insert(other_cid);
    let owner_blocked_bare = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&other_auth),
        "<iq type='get' id='iq-o7' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#items'/></iq>",
        "iq-o7",
    );
    assert!(!owner_blocked_bare.contains("playtest_alpha"));
}

#[test]
fn xmpp_acl_enforces_scoped_rooms_muc_admin_owner_and_token_revocation() {
    let ctx = test_ctx_with_clock(1_800_005_500);
    let kw = HashMap::new();
    let owner_cid = 90_000_001i64;
    let op_cid = 90_000_002i64;
    let member_cid = 90_000_003i64;
    let owner_uid = ctx.db.get_character(owner_cid).unwrap().user_id;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&owner_cid) {
            c1.solar_system_id = 30_000_142;
            c1.corporation_id = 98_000_001;
            c1.alliance_id = Some(99_000_001);
            c1.war_faction_id = Some(500_001);
        }
        let mut c2 = clone_char_with(snap, op_cid, "OpPilot", 98_000_002, 30_002_187, 100_000_002);
        c2.alliance_id = Some(99_000_002);
        c2.war_faction_id = Some(500_002);
        snap.characters.insert(op_cid, c2);

        let mut c3 = clone_char_with(snap, member_cid, "MemPilot", 98_000_003, 30_002_510, 100_000_003);
        c3.alliance_id = Some(99_000_003);
        c3.war_faction_id = Some(500_003);
        snap.characters.insert(member_cid, c3);

        snap.chat_channels.insert(
            "channel:playtest_alpha".into(),
            ChatChannelRecord {
                channel_id: "channel:playtest_alpha".into(),
                name: "Playtest Alpha".into(),
                motd: String::new(),
                owner_id: Some(owner_cid),
                members: HashSet::from([owner_cid, op_cid, member_cid]),
                is_system_local: false,
                solar_system_id: None,
                is_private: false,
                operators: HashSet::from([owner_cid, op_cid]),
                password: None,
                is_delayed_local: false,
            },
        );
        snap.chat_channels.insert(
            "private:vip_room".into(),
            ChatChannelRecord {
                channel_id: "private:vip_room".into(),
                name: "VIP Room".into(),
                motd: String::new(),
                owner_id: Some(owner_cid),
                members: HashSet::from([owner_cid, op_cid]),
                is_system_local: false,
                solar_system_id: None,
                is_private: true,
                operators: HashSet::from([owner_cid, op_cid]),
                password: None,
                is_delayed_local: false,
            },
        );
    });

    // 1. SelectCharacterID mints CSPRNG token (`BF-XMPP-AUTH-01`).
    let mut sel_sess = SessionState::new(77);
    sel_sess.user_id = Some(owner_uid);
    crate::services::character_skills::character_gm_tools::handle_char_unbound(
        &ctx,
        &mut sel_sess,
        "charUnboundMgr",
        "SelectCharacterID",
        &[PyRep::Integer(owner_cid)],
        &kw,
    )
    .unwrap()
    .expect("SelectCharacterID");
    // Seed active fleet + `fleetid:700001` chat channel after SelectCharacterID so
    // `on_character_select` does not purge offline fleet state and `muc#admin` exercises the
    // `fleetid:*` org-channel ACL path directly (`#1760`).
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            700_001,
            eve_db::FleetRecord {
                fleet_id: 700_001,
                boss_id: owner_cid,
                members: vec![owner_cid],
                ..Default::default()
            },
        );
        snap.chat_channels.insert(
            "fleetid:700001".into(),
            ChatChannelRecord {
                channel_id: "fleetid:700001".into(),
                name: "Fleet".into(),
                motd: String::new(),
                owner_id: Some(owner_cid),
                members: HashSet::from([owner_cid]),
                is_system_local: false,
                solar_system_id: None,
                is_private: true,
                operators: HashSet::new(),
                password: None,
                is_delayed_local: false,
            },
        );
    });
    let tok_rep = handle_chat_and_social(
        &ctx,
        &mut sel_sess,
        "chatAuthenticationService",
        "GetAuthenticationToken",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let tok_1 = tok_rep.as_str().unwrap().to_string();
    assert!(tok_1.len() >= 32);
    assert!(!tok_1.starts_with("evomu-xmpp-token-"));

    let valid_b64 = encode_xmpp_base64_for_test(format!("\0char_{owner_cid}\0{tok_1}").as_bytes());
    let mut owner_auth = XmppStreamAuth::default();
    xmpp_authenticate_sasl_plain(
        &ctx,
        &format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{valid_b64}</auth>"),
        &mut owner_auth,
    )
    .expect("minted CSPRNG token authenticates");
    owner_auth.bound_jid = Some(format!("char_{owner_cid}@chat.evomu.local/eve"));
    let op_auth = XmppStreamAuth {
        user_id: Some(2),
        character_id: Some(op_cid),
        bound_jid: Some(format!("char_{op_cid}@chat.evomu.local/eve")),
        sasl_authenticated: true,
    };
    let mem_auth = XmppStreamAuth {
        user_id: Some(3),
        character_id: Some(member_cid),
        bound_jid: Some(format!("char_{member_cid}@chat.evomu.local/eve")),
        sasl_authenticated: true,
    };

    // 2. Scoped rooms & private channels enforce caller scope/membership in presence & disco#info (`BF-XMPP-ACL-02`).
    for own_room in [
        "solarsystemid2:30000142@conference.chat.evomu.local",
        "local_30000142@conference.chat.evomu.local",
        "corpid:98000001@conference.chat.evomu.local",
        "corp_98000001@conference.chat.evomu.local",
        "allianceid:99000001@conference.chat.evomu.local",
        "fleetid:700001@conference.chat.evomu.local",
        "factionid:500001@conference.chat.evomu.local",
        "private:vip_room@conference.chat.evomu.local",
    ] {
        assert!(
            xmpp_can_join_room(&ctx, Some(&owner_auth), own_room),
            "owner must be allowed in {own_room}"
        );
        let dinfo = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&owner_auth),
            &format!("<iq type='get' id='di-ok' to='{own_room}'><query xmlns='http://jabber.org/protocol/disco#info'/></iq>"),
            "di-ok",
        );
        assert!(dinfo.contains("type='result'"), "disco#info failed for {own_room}: {dinfo}");
    }

    for foreign_room in [
        "solarsystemid2:30002187@conference.chat.evomu.local",
        "local_30002187@conference.chat.evomu.local",
        "corpid:98000002@conference.chat.evomu.local",
        "corp_98000002@conference.chat.evomu.local",
        "allianceid:99000002@conference.chat.evomu.local",
        "fleetid:700002@conference.chat.evomu.local",
        "factionid:500002@conference.chat.evomu.local",
        "constellationid:99999999@conference.chat.evomu.local",
        "regionid:99999999@conference.chat.evomu.local",
        "private:vip_room@conference.chat.evomu.local",
        "private:uncreated_room@conference.chat.evomu.local",
        "player_uncreated@conference.chat.evomu.local",
    ] {
        assert!(
            !xmpp_can_join_room(&ctx, Some(&mem_auth), foreign_room),
            "non-member must be denied {foreign_room}"
        );
        let dinfo = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&mem_auth),
            &format!("<iq type='get' id='di-deny' to='{foreign_room}'><query xmlns='http://jabber.org/protocol/disco#info'/></iq>"),
            "di-deny",
        );
        assert!(
            dinfo.contains("item-not-found"),
            "disco#info leaked {foreign_room}: {dinfo}"
        );
    }
    let node_bypass = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&mem_auth),
        "<iq type='get' id='di-node' to='conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/disco#info' node='private:vip_room'/></iq>",
        "di-node",
    );
    assert!(node_bypass.contains("item-not-found"));

    // 3. `muc#owner` allows owner_id ONLY across both `player_` and canonical `channel:` / `private:` JIDs;
    //    `muc#admin` allows owner_id + operators and rejects ordinary members / system channels / missing `to`.
    for target in [
        "player_playtest_alpha@conference.chat.evomu.local",
        "channel:playtest_alpha@conference.chat.evomu.local",
        "private:vip_room@conference.chat.evomu.local",
    ] {
        let owner_res = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&owner_auth),
            &format!("<iq type='get' id='mo-1' to='{target}'><query xmlns='http://jabber.org/protocol/muc#owner'/></iq>"),
            "mo-1",
        );
        assert!(owner_res.contains("type='result'"), "owner denied muc#owner on {target}: {owner_res}");

        let op_owner_res = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&op_auth),
            &format!("<iq type='get' id='mo-2' to='{target}'><query xmlns='http://jabber.org/protocol/muc#owner'/></iq>"),
            "mo-2",
        );
        assert!(op_owner_res.contains("not-authorized"), "operator granted muc#owner on {target}: {op_owner_res}");

        let op_admin_res = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&op_auth),
            &format!("<iq type='get' id='ma-1' to='{target}'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>"),
            "ma-1",
        );
        assert!(op_admin_res.contains("type='result'"), "operator denied muc#admin on {target}: {op_admin_res}");

        let mem_admin_res = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&mem_auth),
            &format!("<iq type='get' id='ma-2' to='{target}'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>"),
            "ma-2",
        );
        assert!(mem_admin_res.contains("not-authorized"), "member granted muc#admin on {target}: {mem_admin_res}");
    }

    let missing_to_admin = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&owner_auth),
        "<iq type='get' id='ma-no-to'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>",
        "ma-no-to",
    );
    assert!(missing_to_admin.contains("not-authorized"));
    let sys_admin = xmpp_iq_reply_with_auth(
        Some(&ctx),
        Some(&owner_auth),
        "<iq type='get' id='ma-sys' to='solarsystemid2:30000142@conference.chat.evomu.local'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>",
        "ma-sys",
    );
    assert!(sys_admin.contains("not-authorized"));

    // Positive baseline: connected fleet boss has `muc#admin` on both canonical `fleetid:700001`
    // and wire-alias `fleet_700001`, while non-member `mem_auth` is rejected.
    for fleet_jid in [
        "fleetid:700001@conference.chat.evomu.local",
        "fleet_700001@conference.chat.evomu.local",
    ] {
        let boss_admin = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&owner_auth),
            &format!("<iq type='get' id='ma-fleet-ok' to='{fleet_jid}'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>"),
            "ma-fleet-ok",
        );
        assert!(boss_admin.contains("type='result'"), "boss denied muc#admin on {fleet_jid}: {boss_admin}");
        let mem_fleet_admin = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&mem_auth),
            &format!("<iq type='get' id='ma-fleet-deny' to='{fleet_jid}'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>"),
            "ma-fleet-deny",
        );
        assert!(mem_fleet_admin.contains("not-authorized"), "non-member granted muc#admin on {fleet_jid}: {mem_fleet_admin}");
    }

    // 4. `logoff_character_sync` (disconnect) revokes the CSPRNG XMPP token (fail-closed) and
    //    denies XMPP `fleetid:`/`fleet_` joins and queries while disconnected, while preserving
    //    120s fleet grace until reconnect; `logout_character_sync` (explicit logout) clears fleet
    //    membership too.
    ctx.logoff_character_sync(owner_cid, None);
    let mut post_logoff_auth = XmppStreamAuth::default();
    assert!(xmpp_authenticate_sasl_plain(
        &ctx,
        &format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{valid_b64}</auth>"),
        &mut post_logoff_auth,
    )
    .is_err());
    for fleet_jid in [
        "fleetid:700001@conference.chat.evomu.local",
        "fleet_700001@conference.chat.evomu.local",
    ] {
        assert!(!xmpp_can_join_room(&ctx, Some(&owner_auth), fleet_jid));
        let dc_fleet_info = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&owner_auth),
            &format!("<iq type='get' id='di-dc-fleet' to='{fleet_jid}'><query xmlns='http://jabber.org/protocol/disco#info'/></iq>"),
            "di-dc-fleet",
        );
        assert!(dc_fleet_info.contains("item-not-found"));
        let dc_fleet_admin = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&owner_auth),
            &format!("<iq type='get' id='ma-dc-fleet' to='{fleet_jid}'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>"),
            "ma-dc-fleet",
        );
        assert!(dc_fleet_admin.contains("not-authorized"));
    }
    assert!(
        ctx.db
            .with_snapshot(|snap| snap.fleets.get(&700_001).is_some_and(|f| f.members.contains(&owner_cid))),
        "disconnect teardown must preserve fleet membership during 120s grace window"
    );

    // Reconnecting via SelectCharacterID restores fleet XMPP room/admin access and mints a fresh token.
    let mut recon_sess = SessionState::new(78);
    recon_sess.user_id = Some(owner_uid);
    crate::services::character_skills::character_gm_tools::handle_char_unbound(
        &ctx,
        &mut recon_sess,
        "charUnboundMgr",
        "SelectCharacterID",
        &[PyRep::Integer(owner_cid)],
        &kw,
    )
    .unwrap()
    .expect("SelectCharacterID reconnect");
    let recon_tok = handle_chat_and_social(
        &ctx,
        &mut recon_sess,
        "chatAuthenticationService",
        "GetAuthenticationToken",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap()
    .as_str()
    .unwrap()
    .to_string();
    assert_ne!(recon_tok, tok_1);
    for fleet_jid in [
        "fleetid:700001@conference.chat.evomu.local",
        "fleet_700001@conference.chat.evomu.local",
    ] {
        assert!(xmpp_can_join_room(&ctx, Some(&owner_auth), fleet_jid));
        let recon_fleet_admin = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&owner_auth),
            &format!("<iq type='get' id='ma-recon-fleet' to='{fleet_jid}'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>"),
            "ma-recon-fleet",
        );
        assert!(recon_fleet_admin.contains("type='result'"), "reconnected boss denied muc#admin on {fleet_jid}: {recon_fleet_admin}");
    }

    // Explicit logout revokes the new XMPP token and clears fleet membership immediately.
    ctx.logout_character_sync(owner_cid, None);
    let recon_b64 = encode_xmpp_base64_for_test(format!("\0char_{owner_cid}\0{recon_tok}").as_bytes());
    let mut post_logout_auth = XmppStreamAuth::default();
    assert!(xmpp_authenticate_sasl_plain(
        &ctx,
        &format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{recon_b64}</auth>"),
        &mut post_logout_auth,
    )
    .is_err());
    for fleet_jid in [
        "fleetid:700001@conference.chat.evomu.local",
        "fleet_700001@conference.chat.evomu.local",
    ] {
        assert!(!xmpp_can_join_room(&ctx, Some(&owner_auth), fleet_jid));
        let logout_fleet_admin = xmpp_iq_reply_with_auth(
            Some(&ctx),
            Some(&owner_auth),
            &format!("<iq type='get' id='ma-logout-fleet' to='{fleet_jid}'><query xmlns='http://jabber.org/protocol/muc#admin'/></iq>"),
            "ma-logout-fleet",
        );
        assert!(logout_fleet_admin.contains("not-authorized"));
    }
    assert!(ctx
        .db
        .with_snapshot(|snap| !snap.fleets.get(&700_001).is_some_and(|f| f.members.contains(&owner_cid))));
}

#[test]
fn social_extras_leaf_lock_order_and_poison_recovery_across_chat_ops() {
    let ctx = test_ctx_with_clock(1_800_006_000);
    let kw = HashMap::new();
    ctx.db.with_mut_snapshot(|snap| {
        let base = snap.characters.get(&90_000_001).cloned().unwrap();
        let mut p1 = base.clone();
        p1.solar_system_id = 31_000_005;
        snap.characters.insert(90_000_001, p1);
        let mut p2 = clone_char_with(snap, 90_000_002, "ChatPilot2", 98_000_001, 31_000_005, 100_000_002);
        p2.alliance_id = Some(99_000_001);
        p2.solar_system_id = 31_000_005;
        snap.characters.insert(90_000_002, p2);
        snap.character_cspa_charges
            .insert(90_000_002, IskCents::from_f64_isk(500.0));
    });

    // Poison `social_extras` to verify `.unwrap_or_else(|e| e.into_inner())` recovery across all handlers.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = ctx.social_extras().lock().unwrap();
        panic!("simulate social_extras poison");
    }));
    assert!(ctx.social_extras().is_poisoned());

    let mut s1 = SessionState::new(10);
    s1.user_id = Some(90_000_001);
    s1.character_id = Some(90_000_001);
    s1.corporation_id = Some(98_000_001);
    s1.solar_system_id = Some(31_000_005);

    let mut s2 = SessionState::new(11);
    s2.user_id = Some(90_000_002);
    s2.character_id = Some(90_000_002);
    s2.corporation_id = Some(98_000_001);
    s2.solar_system_id = Some(31_000_005);

    // Delayed local JoinChannel + AddCharacterToChannel + SendMessage
    let join_wh = handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "JoinChannel",
        &[PyRep::String("solarsystemid2:31000005".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(join_wh.dict_get("memberCount").and_then(|v| v.as_i64()), Some(0));
    let add_wh = handle_chat_and_social(
        &ctx,
        &mut s2,
        "XmppChatMgr",
        "AddCharacterToChannel",
        &[PyRep::String("solarsystemid2:31000005".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(add_wh.dict_get("memberCount").and_then(|v| v.as_i64()), Some(0));
    handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "SendMessage",
        &[
            PyRep::String("solarsystemid2:31000005".into()),
            PyRep::String("wh ping".into()),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    let join_wh_after = handle_chat_and_social(
        &ctx,
        &mut s2,
        "LSC",
        "JoinChannel",
        &[PyRep::String("solarsystemid2:31000005".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(join_wh_after.dict_get("memberCount").and_then(|v| v.as_i64()), Some(1));
    let add_wh_after = handle_chat_and_social(
        &ctx,
        &mut s2,
        "XmppChatMgr",
        "AddCharacterToChannel",
        &[PyRep::String("solarsystemid2:31000005".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(add_wh_after.dict_get("memberCount").and_then(|v| v.as_i64()), Some(1));
    assert!(ctx.db.with_snapshot(|snap| {
        let w = snap
            .fleet_and_social_ops
            .wh_local_witnesses
            .get("solarsystemid2:31000005:90000001")
            .unwrap();
        w.contains(&90_000_002) && !w.contains(&90_000_001)
    }));

    // Direct helper coverage for is_character_blocked_in_social_extras, is_character_blocked_in_acl,
    // clear_channel_acl_restrictions, clear_social_extras_channel_restrictions, and apply_post_access_control_social_op
    {
        let mut s = ctx.social_extras().lock().unwrap_or_else(|e| e.into_inner());
        s.blocked_in_channel
            .entry("channel:other".into())
            .or_default()
            .insert(90_000_002);
        s.blocked_in_channel
            .entry("channel:leaf-acl".into())
            .or_default()
            .insert(90_000_099);
        s.muted_in_channel
            .insert(("channel:other".into(), 90_000_002), (1_900_000_000, "m".into()));
        s.muted_in_channel
            .insert(("channel:leaf-acl".into(), 90_000_099), (1_900_000_000, "m".into()));
    }
    ctx.db.with_mut_snapshot(|snap| {
        snap.chat_channel_acl
            .entry("channel:other".into())
            .or_default()
            .deny_list
            .insert(90_000_002);
        snap.chat_channel_acl
            .entry("channel:leaf-acl".into())
            .or_default()
            .deny_list
            .insert(90_000_099);
    });
    assert!(!is_character_blocked_in_social_extras(&ctx, "channel:leaf-acl", 90_000_002));
    assert!(ctx.db.with_snapshot(|snap| !is_character_blocked_in_acl(snap, "channel:leaf-acl", 90_000_002)));

    // Player channel AccessControl modes (-2, -1, 1, 0, 3) + GrantChannelOwnership + Invite
    let join_leaf = handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "JoinChannel",
        &[PyRep::String("channel:leaf-acl".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(join_leaf.dict_get("memberCount").and_then(|v| v.as_i64()), Some(1));
    handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "AccessControl",
        &[
            PyRep::String("channel:leaf-acl".into()),
            PyRep::Integer(90_000_002),
            PyRep::Integer(-2),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!(is_character_blocked_in_social_extras(&ctx, "channel:leaf-acl", 90_000_002));
    assert!(ctx.db.with_snapshot(|snap| is_character_blocked_in_acl(snap, "channel:leaf-acl", 90_000_002)));

    // Test social-only block vs ACL-only block across JoinChannel, AddCharacterToChannel, SendMessage, ResyncSystemChannelAccess
    ctx.db.with_mut_snapshot(|snap| {
        snap.chat_channel_acl
            .get_mut("channel:leaf-acl")
            .unwrap()
            .deny_list
            .remove(&90_000_002);
        snap.chat_channels
            .get_mut("channel:leaf-acl")
            .unwrap()
            .members
            .insert(90_000_002);
    });
    assert!(handle_chat_and_social(&ctx, &mut s2, "LSC", "JoinChannel", &[PyRep::String("channel:leaf-acl".into())], &kw).unwrap().is_err());
    assert!(handle_chat_and_social(&ctx, &mut s1, "XmppChatMgr", "AddCharacterToChannel", &[PyRep::String("channel:leaf-acl".into()), PyRep::Integer(90_000_002)], &kw).unwrap().is_err());
    assert!(handle_chat_and_social(&ctx, &mut s2, "LSC", "SendMessage", &[PyRep::String("channel:leaf-acl".into()), PyRep::String("hi".into())], &kw).unwrap().is_err());

    // Now flip to ACL-only block (not in social_extras)
    ctx.social_extras()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .blocked_in_channel
        .get_mut("channel:leaf-acl")
        .unwrap()
        .remove(&90_000_002);
    ctx.db.with_mut_snapshot(|snap| {
        snap.chat_channel_acl
            .get_mut("channel:leaf-acl")
            .unwrap()
            .deny_list
            .insert(90_000_002);
    });
    assert!(handle_chat_and_social(&ctx, &mut s2, "LSC", "JoinChannel", &[PyRep::String("channel:leaf-acl".into())], &kw).unwrap().is_err());
    assert!(handle_chat_and_social(&ctx, &mut s1, "XmppChatMgr", "AddCharacterToChannel", &[PyRep::String("channel:leaf-acl".into()), PyRep::Integer(90_000_002)], &kw).unwrap().is_err());
    assert!(handle_chat_and_social(&ctx, &mut s2, "LSC", "SendMessage", &[PyRep::String("channel:leaf-acl".into()), PyRep::String("hi".into())], &kw).unwrap().is_err());

    // ResyncSystemChannelAccess: social-blocked vs ACL-blocked vs GM override
    ctx.social_extras()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .blocked_in_channel
        .entry("corpid:98000001".into())
        .or_default()
        .insert(90_000_002);
    handle_chat_and_social(&ctx, &mut s2, "XmppChatMgr", "ResyncSystemChannelAccess", &[], &kw).unwrap().unwrap();
    assert!(ctx.db.with_snapshot(|snap| !snap.chat_channels.get("corpid:98000001").is_some_and(|c| c.members.contains(&90_000_002))));
    s2.role = eve_machonet::service_roles::ROLE_GMH;
    handle_chat_and_social(&ctx, &mut s2, "XmppChatMgr", "ResyncSystemChannelAccess", &[], &kw).unwrap().unwrap();
    assert!(ctx.db.with_snapshot(|snap| snap.chat_channels.get("corpid:98000001").is_some_and(|c| c.members.contains(&90_000_002))));
    s2.role = 0;

    // AccessControl mode -1 (Mute), mode 1 (AllowAndUnmute), mode 0 (Clear), mode 3 (Transfer ownership)
    handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "AccessControl",
        &[
            PyRep::String("channel:leaf-acl".into()),
            PyRep::Integer(90_000_002),
            PyRep::Integer(-1),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!(ctx.social_extras().lock().unwrap_or_else(|e| e.into_inner()).muted_in_channel.contains_key(&("channel:leaf-acl".into(), 90_000_002)));
    handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "AccessControl",
        &[
            PyRep::String("channel:leaf-acl".into()),
            PyRep::Integer(90_000_002),
            PyRep::Integer(1),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!(!ctx.social_extras().lock().unwrap_or_else(|e| e.into_inner()).muted_in_channel.contains_key(&("channel:leaf-acl".into(), 90_000_002)));
    handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "AccessControl",
        &[
            PyRep::String("channel:leaf-acl".into()),
            PyRep::Integer(90_000_002),
            PyRep::Integer(0),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    ctx.social_extras().lock().unwrap_or_else(|e| e.into_inner()).muted_in_channel.insert(("channel:leaf-acl".into(), 90_000_002), (1_900_000_000, "m".into()));
    handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "AccessControl",
        &[
            PyRep::String("channel:leaf-acl".into()),
            PyRep::Integer(90_000_002),
            PyRep::Integer(3),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    {
        let s = ctx.social_extras().lock().unwrap_or_else(|e| e.into_inner());
        assert!(!s.muted_in_channel.contains_key(&("channel:leaf-acl".into(), 90_000_002)));
        assert!(s.muted_in_channel.contains_key(&("channel:other".into(), 90_000_002)));
        assert!(s.muted_in_channel.contains_key(&("channel:leaf-acl".into(), 90_000_099)));
        assert!(s.blocked_in_channel["channel:other"].contains(&90_000_002));
        assert!(s.blocked_in_channel["channel:leaf-acl"].contains(&90_000_099));
    }
    handle_chat_and_social(
        &ctx,
        &mut s2,
        "XmppChatMgr",
        "GrantChannelOwnership",
        &[
            PyRep::String("channel:leaf-acl".into()),
            PyRep::Integer(90_000_001),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();

    // Invite: ESI contact blocked with standing 0.0 rejects, standing 5.0 overrides block & waives CSPA
    ctx.esi_state.char_contacts.write().unwrap().insert(
        90_000_002,
        vec![crate::router::esi_runtime_state::EsiContactEntry {
            contact_id: 90_000_001,
            contact_type: "character".into(),
            standing: 0.0,
            is_watched: false,
            is_blocked: true,
            label_ids: vec![],
        }],
    );
    assert_eq!(
        handle_chat_and_social(&ctx, &mut s1, "LSC", "Invite", &[PyRep::Integer(90_000_002)], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "SenderBlockedByRecipient"
    );
    ctx.esi_state.char_contacts.write().unwrap().get_mut(&90_000_002).unwrap()[0].standing = 5.0;
    handle_chat_and_social(
        &ctx,
        &mut s1,
        "LSC",
        "Invite",
        &[PyRep::Integer(90_000_002)],
        &kw,
    )
    .unwrap()
    .unwrap();
}
