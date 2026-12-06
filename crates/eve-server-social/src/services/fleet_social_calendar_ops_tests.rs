use super::*;
use crate::services::fleet_social::fleet_social_fleet_ops::fleet_social_fleet_ops_tests::test_ctx_and_clock;

fn make_session(char_id: i64, corp_id: i64) -> SessionState {
    SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(30_000_142),
        corp_role: u64::MAX,
        ..Default::default()
    }
}

#[test]
fn ccp_and_character_calendar_event_lifecycle() {
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let char_id = 100_000_001;
    let corp_id = 1_000_009;
    let mut session = make_session(char_id, corp_id);
    let now_ft = (ctx.now_unix() as i64 + 11_644_473_600) * 10_000_000;
    let future_ft = now_ft + 3600 * 10_000_000;

    assert!(!has_calendar_manager_role(false, 0));
    assert!(has_calendar_manager_role(true, 0));
    assert!(has_calendar_manager_role(false, eve_db::corp_roles::ROLE_DIRECTOR));
    assert!(has_calendar_manager_role(false, ROLE_CHAT_MANAGER));

    assert!(create_ccp_calendar_event(&ctx, char_id, now_ft - 10, 60, 1, "past", "desc").is_err());
    assert!(create_ccp_calendar_event(&ctx, char_id, future_ft, 20_000, 1, "long", "desc").is_err());
    assert!(create_ccp_calendar_event(&ctx, char_id, future_ft, 60, 1, "  ", "desc").is_err());

    let ccp_ev = create_ccp_calendar_event(&ctx, char_id, future_ft, 60, 1, "live event", "details").unwrap();
    assert_eq!(ccp_ev.dict_get("ownerID").and_then(|v| v.as_i64()), Some(1));

    let created = handle_calendar_create(
        &ctx,
        &mut session,
        "CreatePersonalEvent",
        &[
            PyRep::Integer(future_ft),
            PyRep::Integer(90),
            PyRep::String("roam op".into()),
            PyRep::String("bring tackle".into()),
            PyRep::Integer(1),
            PyRep::List(vec![PyRep::Integer(100_000_002)]),
        ],
    )
    .unwrap();
    let eid = created.dict_get("eventID").and_then(|v| v.as_i64()).unwrap();

    let upd_parts = handle_calendar_mutate(
        &ctx,
        &mut session,
        "UpdateEventParticipants",
        &[
            PyRep::Integer(eid),
            PyRep::List(vec![PyRep::Integer(100_000_003)]),
            PyRep::List(vec![PyRep::Integer(100_000_002)]),
        ],
    )
    .unwrap();
    assert_eq!(upd_parts.dict_get("eventID").and_then(|v| v.as_i64()), Some(eid));

    let edited = handle_calendar_mutate(
        &ctx,
        &mut session,
        "EditPersonalEvent",
        &[
            PyRep::Integer(eid),
            PyRep::Integer(future_ft),
            PyRep::Integer(future_ft + 600 * 10_000_000),
            PyRep::Integer(120),
            PyRep::String("roam op updated".into()),
            PyRep::String("updated desc".into()),
            PyRep::Integer(1),
        ],
    )
    .unwrap();
    assert_eq!(edited.dict_get("eventID").and_then(|v| v.as_i64()), Some(eid));

    let mut invitee_session = make_session(100_000_003, corp_id);
    let rsvp = handle_calendar_mutate(
        &ctx,
        &mut invitee_session,
        "SendEventResponse",
        &[PyRep::Integer(eid), PyRep::Integer(char_id), PyRep::Integer(4)],
    )
    .unwrap();
    assert_eq!(rsvp.dict_get("status").and_then(|v| v.as_i64()), Some(4));

    let svc = "calendarMgr";
    let details = handle_calendar_get(&ctx, &mut session, svc, "GetEventDetails", &[PyRep::Integer(eid)])
        .unwrap()
        .unwrap();
    assert_eq!(details.dict_get("eventID").and_then(|v| v.as_i64()), Some(eid));

    let responses = handle_calendar_get(&ctx, &mut session, svc, "GetResponsesToEvent", &[PyRep::Integer(eid)])
        .unwrap()
        .unwrap();
    assert!(!matches!(responses, PyRep::None));

    let char_resps = handle_calendar_get(&ctx, &mut invitee_session, svc, "GetResponsesForCharacter", &[])
        .unwrap()
        .unwrap();
    assert!(!matches!(char_resps, PyRep::None));

    let list_all = handle_calendar_get(&ctx, &mut session, svc, "GetEventList", &[])
        .unwrap()
        .unwrap();
    let PyRep::ObjectEx { list: mgr_rows, .. } = list_all else {
        panic!("expected CRowset from calendarMgr.GetEventList");
    };
    assert_eq!(mgr_rows.len(), 2);
    assert!(mgr_rows.iter().all(|r| matches!(r, PyRep::DBRow { .. })));

    let proxy_nonempty = handle_calendar_get(&ctx, &mut session, "calendarProxy", "GetEventList", &[])
        .unwrap()
        .unwrap();
    let PyRep::List(proxy_tables) = proxy_nonempty else {
        panic!("expected list from calendarProxy.GetEventList");
    };
    assert_eq!(proxy_tables.len(), 1);
    let PyRep::ObjectEx { list: proxy_rows, .. } = &proxy_tables[0] else {
        panic!("expected CRowset inside calendarProxy.GetEventList");
    };
    assert_eq!(proxy_rows.len(), 2);
    assert!(proxy_rows.iter().all(|r| matches!(r, PyRep::DBRow { .. })));

    let proxy_empty = handle_calendar_get(
        &ctx,
        &mut session,
        "calendarProxy",
        "GetEventList",
        &[PyRep::Integer(2), PyRep::Integer(2099)],
    )
    .unwrap()
    .unwrap();
    let PyRep::List(empty_tables) = proxy_empty else {
        panic!("expected list from empty calendarProxy.GetEventList");
    };
    let PyRep::ObjectEx { list: empty_rows, .. } = &empty_tables[0] else {
        panic!("expected CRowset for empty calendarProxy.GetEventList");
    };
    assert!(empty_rows.is_empty());

    let deleted = handle_calendar_mutate(&ctx, &mut session, "DeleteEvent", &[PyRep::Integer(eid)]).unwrap();
    assert_eq!(deleted.dict_get("deleted").and_then(|v| v.as_bool()), Some(true));
}

#[test]
fn calendar_events_anchor_to_wallclock_across_advance_clock() {
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let char_id = 100_000_011;
    let corp_id = 98_000_111;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            eve_db::CharacterRecord {
                character_id: char_id,
                user_id: 1,
                name: "Calendar Wallclock Pilot".into(),
                corporation_id: corp_id,
                ..Default::default()
            },
        );
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Wallclock Ops Corp".into();
        corp.ticker = "WOC".into();
        corp.ceo_id = char_id;
        corp.members.insert(char_id);
        corp.member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);
    });
    let mut session = make_session(char_id, corp_id);

    // Simulate >21h of cumulative AdvanceClock offsets (`#1763`) while keeping wallclock fixed.
    ctx.advance_secs_without_sim_clock_rebase(75_600);
    let wall_ft = ctx.now_machonet_wallclock_filetime_ticks();
    let sim_ft = (ctx.now_unix() as i64 + 11_644_473_600) * 10_000_000;
    assert_eq!(sim_ft - wall_ft, 75_600 * 10_000_000);

    // Client anchors `dateTime` to `machoNet.GetTime()` + 1h, which is 20h behind sim_ft.
    let one_hour_future_wall = wall_ft + 3_600 * 10_000_000;
    let two_hours_future_wall = wall_ft + 7_200 * 10_000_000;
    let past_wall = wall_ft - 1;

    let ccp_ev = create_ccp_calendar_event(
        &ctx,
        1,
        one_hour_future_wall,
        60,
        1,
        "CCP News",
        "Anchored to wallclock",
    )
    .expect("create_ccp_calendar_event must accept GetTime()+1h after AdvanceClock");
    assert!(ccp_ev.dict_get("eventID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    let personal_ev = handle_calendar_create(
        &ctx,
        &mut session,
        "CreatePersonalEvent",
        &[
            PyRep::Integer(one_hour_future_wall),
            PyRep::Integer(60),
            PyRep::String("Personal Wallclock Op".into()),
            PyRep::String("Anchored to GetTime".into()),
            PyRep::Integer(1),
        ],
    )
    .expect("CreatePersonalEvent must accept GetTime()+1h after AdvanceClock");
    let personal_eid = personal_ev.dict_get("eventID").and_then(|v| v.as_i64()).expect("personal eid");

    let corp_ev = handle_calendar_create(
        &ctx,
        &mut session,
        "CreateCorporationEvent",
        &[
            PyRep::Integer(one_hour_future_wall),
            PyRep::Integer(45),
            PyRep::String("Corp Wallclock Op".into()),
            PyRep::String("Anchored to GetTime".into()),
            PyRep::Integer(0),
        ],
    )
    .expect("CreateCorporationEvent must accept GetTime()+1h after AdvanceClock");
    assert!(corp_ev.dict_get("eventID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    let edited = handle_calendar_mutate(
        &ctx,
        &mut session,
        "EditPersonalEvent",
        &[
            PyRep::Integer(personal_eid),
            PyRep::Integer(one_hour_future_wall),
            PyRep::Integer(two_hours_future_wall),
            PyRep::Integer(90),
            PyRep::String("Personal Wallclock Op Edited".into()),
            PyRep::String("Rescheduled".into()),
            PyRep::Integer(1),
        ],
    )
    .expect("EditPersonalEvent must accept GetTime()+2h after AdvanceClock");
    assert_eq!(edited.dict_get("eventID").and_then(|v| v.as_i64()), Some(personal_eid));
    let details = handle_calendar_get(
        &ctx,
        &mut session,
        "calendarMgr",
        "GetEventDetails",
        &[PyRep::Integer(personal_eid)],
    )
    .unwrap()
    .expect("GetEventDetails after edit");
    assert_eq!(details.dict_get("dateTime").and_then(|v| v.as_i64()), Some(two_hours_future_wall));

    let past_err = handle_calendar_create(
        &ctx,
        &mut session,
        "CreatePersonalEvent",
        &[
            PyRep::Integer(past_wall),
            PyRep::Integer(30),
            PyRep::String("Past Event".into()),
            PyRep::String("Before wallclock".into()),
            PyRep::Integer(0),
        ],
    )
    .expect_err("event before wallclock GetTime() must still be rejected");
    assert_eq!(past_err.code, "UserError");
    assert!(past_err.message.contains("in the past"));
}
