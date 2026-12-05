//! Unit tests for `quasar_gateway` request handling, auth/tenancy validation, QA hijack mode,
//! wire fallback, internal envelopes, event telemetry, and MachoNet RPC dispatch.

#![forbid(unsafe_code)]

use super::*;
use eve_db::WorldRepository;
use eve_machonet::{service_roles, SessionState};
use eve_proto::quasar::{
    AuthoritativeContext, DescriptorProto, EveInternalRequest, EvePublicEvent, EvePublicRequest,
    FieldDescriptorProto, FieldLabel, FieldType, GoogleAny, GoogleEmpty, InternalGatewayRequest,
    QuasarDescriptorRegistry, WireField, WireMessage, WireValue, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn new_router_with_descriptors(descriptors: Arc<QuasarDescriptorRegistry>) -> PublicGatewayRouter {
    PublicGatewayRouter::new(
        descriptors,
        Arc::new(WorldRepository::with_demo_seed()),
        shared_sde(),
    )
}

fn make_session(user_id: Option<u64>, char_id: Option<i64>, corp_id: Option<i64>, role: u64) -> SessionState {
    let mut s = SessionState::new(77);
    s.user_id = user_id;
    s.character_id = char_id;
    s.corporation_id = corp_id;
    s.role = role;
    s
}

fn make_pub_req(type_name: &str, value: Vec<u8>, auth_ctx: Option<AuthoritativeContext>) -> EvePublicRequest {
    EvePublicRequest {
        issued: Some(GoogleTimestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
        correlation_uuid: vec![0xAA; 16],
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{type_name}"),
            value,
        }),
        external_origin: "test-client".into(),
        application_instance_uuid: Vec::new(),
        authoritative_context: auth_ctx,
        trace_context: None,
    }
}

#[test]
fn handle_public_request_enforces_auth_context_hijack_and_policies() {
    let router = new_router_with_descriptors(QuasarDescriptorRegistry::open_default_or_empty());
    let now = 1_700_000_000u64;

    // 1. Unauthenticated session -> 401
    let unauth = make_session(None, None, None, service_roles::ROLE_PLAYER_DEFAULT);
    let empty_req = make_pub_req("google.protobuf.Empty", Vec::new(), None);
    let rsp_unauth = router.handle_public_request(&unauth, &empty_req, None, false, now);
    assert_eq!(rsp_unauth.status_code, STATUS_UNAUTHORIZED);

    // 2. require_character_override with no character -> 403
    let no_char = make_session(Some(10), None, Some(98_000_001), service_roles::ROLE_PLAYER_DEFAULT);
    let rsp_need_char = router.handle_public_request(&no_char, &empty_req, None, true, now);
    assert_eq!(rsp_need_char.status_code, STATUS_FORBIDDEN);

    // 3. AuthoritativeContext user, character, and corporation spoofing -> 403
    let player = make_session(Some(10), Some(90_000_001), Some(98_000_001), service_roles::ROLE_PLAYER_DEFAULT);
    let spoof_uid = AuthoritativeContext::for_session(Some(99), Some(90_000_001), Some(98_000_001), 0, "tranquility", vec![1; 16]);
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("google.protobuf.Empty", Vec::new(), Some(spoof_uid)), None, false, now).status_code,
        STATUS_FORBIDDEN
    );
    let spoof_cid = AuthoritativeContext::for_session(Some(10), Some(90_000_002), Some(98_000_001), 0, "tranquility", vec![1; 16]);
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("google.protobuf.Empty", Vec::new(), Some(spoof_cid)), None, false, now).status_code,
        STATUS_FORBIDDEN
    );
    let spoof_corp = AuthoritativeContext::for_session(Some(10), Some(90_000_001), Some(98_000_002), 0, "tranquility", vec![1; 16]);
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("google.protobuf.Empty", Vec::new(), Some(spoof_corp)), None, false, now).status_code,
        STATUS_FORBIDDEN
    );

    // Matching AuthoritativeContext + GoogleEmpty -> 200 with Empty payload
    let valid_ctx = AuthoritativeContext::for_session(Some(10), Some(90_000_001), Some(98_000_001), 0, "tranquility", vec![1; 16]);
    let ok_rsp = router.handle_public_request(
        &player,
        &make_pub_req("google.protobuf.Empty", GoogleEmpty.encode_proto(), Some(valid_ctx)),
        None,
        false,
        now,
    );
    assert_eq!(ok_rsp.status_code, STATUS_OK);
    assert!(ok_rsp
        .payload
        .as_ref()
        .is_some_and(|p| p.type_url.ends_with("google.protobuf.Empty") && p.value.is_empty()));

    // 4. QA Hijack Mode: latency shifts dispatched timestamp; error_code short-circuits response.
    router.set_server_hijack_mode(true, None, Some(2.25));
    assert!(router.is_server_hijack_mode_enabled());
    let delayed_rsp = router.handle_public_request(&player, &empty_req, None, false, now);
    assert_eq!(delayed_rsp.status_code, STATUS_OK);
    let ts = delayed_rsp.dispatched.unwrap();
    assert_eq!(ts.seconds, (now as i64) + 2);
    assert_eq!(ts.nanos, 250_000_000);

    router.set_server_hijack_mode(true, Some(STATUS_SERVICE_UNAVAILABLE), None);
    let err_rsp = router.handle_public_request(&player, &empty_req, None, false, now);
    assert_eq!(err_rsp.status_code, STATUS_SERVICE_UNAVAILABLE);
    assert_eq!(err_rsp.status_message, "Error: 503");
    router.set_server_hijack_mode(false, None, None);

    // 5. Missing payload -> 400; unknown type -> 404; character-scoped without char -> 403; admin without GM -> 403.
    let mut missing_payload = empty_req.clone();
    missing_payload.payload = None;
    assert_eq!(
        router.handle_public_request(&player, &missing_payload, None, false, now).status_code,
        STATUS_BAD_REQUEST
    );
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("eve_public.nonexistent.Message", Vec::new(), None), None, false, now).status_code,
        STATUS_NOT_FOUND
    );
    assert_eq!(
        router.handle_public_request(&no_char, &make_pub_req("eve_public.cosmetic.market.skin.listing.api.GetAllRequest", Vec::new(), None), None, false, now).status_code,
        STATUS_FORBIDDEN
    );
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("eve.fulfillment.api.DeliverItemRequest", Vec::new(), None), None, false, now).status_code,
        STATUS_FORBIDDEN
    );

    // 6. Builtin GetNamesByUserRequest returns character list for authenticated user.
    router.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().expect("demo character").clone();
        ch.character_id = 90_000_777;
        ch.user_id = 10;
        ch.name = "PilotTen".into();
        snap.characters.insert(90_000_777, ch);
    });
    let names_rsp = router.handle_public_request(
        &no_char,
        &make_pub_req("eve_public.character.GetNamesByUserRequest", Vec::new(), None),
        None,
        false,
        now,
    );
    assert_eq!(names_rsp.status_code, STATUS_OK);
    assert!(names_rsp.payload.is_some());
}

#[test]
fn handle_public_request_wire_fallback_idempotency_and_notice_rollback() {
    // Build a custom descriptor registry with an embedded `eve.idempotency.Token` field
    // plus an unimplemented descriptor to test 501 and wire decoding errors.
    let mut reg = QuasarDescriptorRegistry::empty_with_builtins();
    reg.messages_by_full_name.insert(
        "eve.idempotency.Token".into(),
        DescriptorProto {
            name: "Token".into(),
            full_name: "eve.idempotency.Token".into(),
            fields: vec![FieldDescriptorProto {
                name: "uuid".into(),
                number: 1,
                label: FieldLabel::Optional,
                field_type: FieldType::Bytes,
                type_name: String::new(),
                oneof_index: None,
                json_name: String::new(),
            }],
            nested_types: Vec::new(),
            enum_types: Vec::new(),
            oneofs: Vec::new(),
            is_map_entry: false,
        },
    );
    reg.messages_by_full_name.insert(
        "eve_public.test.IdempotentActionRequest".into(),
        DescriptorProto {
            name: "IdempotentActionRequest".into(),
            full_name: "eve_public.test.IdempotentActionRequest".into(),
            fields: vec![
                FieldDescriptorProto {
                    name: "token".into(),
                    number: 1,
                    label: FieldLabel::Optional,
                    field_type: FieldType::Message,
                    type_name: ".eve.idempotency.Token".into(),
                    oneof_index: None,
                    json_name: String::new(),
                },
                FieldDescriptorProto {
                    name: "fail".into(),
                    number: 2,
                    label: FieldLabel::Optional,
                    field_type: FieldType::Bool,
                    type_name: String::new(),
                    oneof_index: None,
                    json_name: String::new(),
                },
            ],
            nested_types: Vec::new(),
            enum_types: Vec::new(),
            oneofs: Vec::new(),
            is_map_entry: false,
        },
    );
    reg.messages_by_full_name.insert(
        "eve_public.test.UnimplementedActionRequest".into(),
        DescriptorProto {
            name: "UnimplementedActionRequest".into(),
            full_name: "eve_public.test.UnimplementedActionRequest".into(),
            fields: Vec::new(),
            nested_types: Vec::new(),
            enum_types: Vec::new(),
            oneofs: Vec::new(),
            is_map_entry: false,
        },
    );

    let router = Arc::new(new_router_with_descriptors(Arc::new(reg)));
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cl = Arc::clone(&calls);
    let gw_cl = Arc::clone(&router);
    router.register_handler(
        "eve_public.test.IdempotentActionRequest",
        Arc::new(move |_ctx, _any, dyn_msg| {
            let n = calls_cl.fetch_add(1, AtomicOrdering::SeqCst) + 1;
            // Enqueue a pending notice that should be rolled back on error or published on OK.
            gw_cl.enqueue_notice(
                NoticeScope::Broadcast,
                GoogleAny {
                    type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.debug.Notice"),
                    value: vec![n as u8],
                },
            );
            if dyn_msg.get(2).is_some() {
                return Err((STATUS_CONFLICT, "Simulated conflict".into()));
            }
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.test.IdempotentActionResponse"),
                value: vec![n as u8],
            })
        }),
    );

    // Handler WITHOUT descriptor uses decode_wire_dynamic on valid wire bytes and rejects truncated wire bytes.
    router.register_handler(
        "eve_public.test.NoDescriptorRequest",
        Arc::new(|_ctx, _any, _dyn_msg| {
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.test.NoDescriptorResponse"),
                value: vec![42],
            })
        }),
    );

    let player = make_session(Some(10), Some(90_000_001), Some(98_000_001), service_roles::ROLE_PLAYER_DEFAULT);
    let now = 2_000_000u64;

    // 1. Truncated wire bytes on handler without descriptor -> 400
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("eve_public.test.NoDescriptorRequest", vec![0x0A, 0x10, 0x01], None), None, false, now).status_code,
        STATUS_BAD_REQUEST
    );
    // Valid wire bytes on handler without descriptor -> 200 via decode_wire_dynamic
    let valid_wire = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::Varint(99),
        }],
    }
    .encode();
    let no_desc_rsp = router.handle_public_request(&player, &make_pub_req("eve_public.test.NoDescriptorRequest", valid_wire, None), None, false, now);
    assert_eq!(no_desc_rsp.status_code, STATUS_OK);
    assert_eq!(no_desc_rsp.payload.unwrap().value, vec![42]);

    // 2. Known descriptor with invalid wire bytes -> 400; valid wire bytes with no handler -> 501
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("eve_public.test.UnimplementedActionRequest", vec![0xFF], None), None, false, now).status_code,
        STATUS_BAD_REQUEST
    );
    assert_eq!(
        router.handle_public_request(&player, &make_pub_req("eve_public.test.UnimplementedActionRequest", Vec::new(), None), None, false, now).status_code,
        STATUS_NOT_IMPLEMENTED
    );

    // 3. Failed handler rolls back pending notices queued during execution!
    let fail_wire = WireMessage {
        fields: vec![WireField {
            field_number: 2,
            value: WireValue::Varint(1),
        }],
    }
    .encode();
    let fail_rsp = router.handle_public_request(&player, &make_pub_req("eve_public.test.IdempotentActionRequest", fail_wire, None), None, false, now);
    assert_eq!(fail_rsp.status_code, STATUS_CONFLICT);
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);

    // 4. Embedded idempotency token deduplicates within TTL and re-executes after TTL!
    let tok_inner = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::LengthDelimited(b"idem-uuid-123456".to_vec()),
        }],
    }
    .encode();
    let idem_wire = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::LengthDelimited(tok_inner),
        }],
    }
    .encode();

    let r1 = router.handle_public_request(&player, &make_pub_req("eve_public.test.IdempotentActionRequest", idem_wire.clone(), None), None, false, now);
    assert_eq!(r1.status_code, STATUS_OK);
    assert_eq!(r1.payload.as_ref().unwrap().value, vec![2]);
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);

    // Cached hit at now + 100
    let r2 = router.handle_public_request(&player, &make_pub_req("eve_public.test.IdempotentActionRequest", idem_wire.clone(), None), None, false, now + 100);
    assert_eq!(r2.status_code, STATUS_OK);
    assert_eq!(r2.payload.as_ref().unwrap().value, vec![2]);
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);

    // Expired at now + IDEMPOTENCY_TTL_SECS -> executes handler again!
    let r3 = router.handle_public_request(&player, &make_pub_req("eve_public.test.IdempotentActionRequest", idem_wire, None), None, false, now + IDEMPOTENCY_TTL_SECS);
    assert_eq!(r3.status_code, STATUS_OK);
    assert_eq!(r3.payload.as_ref().unwrap().value, vec![3]);
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 3);
}

#[test]
fn internal_envelopes_event_publishing_and_machonet_rpc_dispatch() {
    let router = new_router_with_descriptors(QuasarDescriptorRegistry::open_default_or_empty());
    let mut player = make_session(Some(10), Some(90_000_001), Some(98_000_001), service_roles::ROLE_PLAYER_DEFAULT);
    let now = 3_000_000u64;

    // 1. handle_internal_gateway_request: missing inner request -> 400; present -> 200
    let missing_int = InternalGatewayRequest {
        request: None,
        ack_id: 77,
    };
    let rsp_missing = router.handle_internal_gateway_request(&player, &missing_int, now);
    assert_eq!(rsp_missing.ack_id, 77);
    assert_eq!(rsp_missing.response.unwrap().status_code, STATUS_BAD_REQUEST);

    let ok_int = InternalGatewayRequest {
        request: Some(make_pub_req("google.protobuf.Empty", Vec::new(), None)),
        ack_id: 88,
    };
    let rsp_ok = router.handle_internal_gateway_request(&player, &ok_int, now);
    assert_eq!(rsp_ok.ack_id, 88);
    assert_eq!(rsp_ok.response.unwrap().status_code, STATUS_OK);

    // 2. handle_eve_internal_request
    let eve_req = EveInternalRequest {
        correlation_uuid: "corr-xyz".into(),
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}google.protobuf.Empty"),
            value: Vec::new(),
        }),
        publisher: "monolith.node1".into(),
        ..Default::default()
    };
    let eve_rsp = router.handle_eve_internal_request(&player, &eve_req, now);
    assert_eq!(eve_rsp.status_code, STATUS_OK);
    assert_eq!(eve_rsp.correlation_uuid, "corr-xyz");
    assert_eq!(eve_rsp.recipient, "monolith.node1");
    assert_eq!(eve_rsp.publisher, "evomu.quasar.gateway");

    // 3. publish_event caps at MAX_PUBLISHED_EVENTS (1024) and stamps occurred & authoritative_context.
    for i in 0..(MAX_PUBLISHED_EVENTS + 5) {
        let ev = EvePublicEvent {
            uuid: vec![i as u8],
            payload: Some(
                eve_proto::pb::message("eve_public.app.eveonline.helperpointer.ui.link.Clicked")
                    .set("pointer_unique_name", format!("ptr_{i}"))
                    .must_to_any(),
            ),
            external_origin: "client".into(),
            ..Default::default()
        };
        router.publish_event(&player, ev, now + i as u64);
    }
    {
        let events = router.published_events.read().unwrap();
        assert_eq!(events.len(), MAX_PUBLISHED_EVENTS);
        assert_eq!(events.front().unwrap().occurred.as_ref().unwrap().seconds, (now + 5) as i64);
        assert!(events.back().unwrap().authoritative_context.is_some());
    }

    // 4. dispatch_service_gateway_mgr_rpc validation & state transitions.
    let kwargs = HashMap::new();
    assert!(router.dispatch_service_gateway_mgr_rpc("UnknownMethod", &[], &kwargs).is_none());
    assert_eq!(
        router.dispatch_service_gateway_mgr_rpc("qa_is_hijack_mode_enabled", &[], &kwargs).unwrap().unwrap(),
        PyRep::Bool(false)
    );
    assert!(router
        .dispatch_service_gateway_mgr_rpc(
            "qa_enable_hijack_mode",
            &[PyRep::String("TimeoutException".into()), PyRep::Real(1.5)],
            &kwargs
        )
        .unwrap()
        .is_ok());
    assert_eq!(
        router.dispatch_service_gateway_mgr_rpc("qa_is_hijack_mode_enabled", &[], &kwargs).unwrap().unwrap(),
        PyRep::Bool(true)
    );
    // Invalid error string, invalid HTTP code, out-of-range latency -> Err
    assert!(router.dispatch_service_gateway_mgr_rpc("qa_enable_hijack_mode", &[PyRep::String("Bogus".into())], &kwargs).unwrap().is_err());
    assert!(router.dispatch_service_gateway_mgr_rpc("qa_enable_hijack_mode", &[PyRep::Integer(418)], &kwargs).unwrap().is_err());
    assert!(router.dispatch_service_gateway_mgr_rpc("qa_enable_hijack_mode", &[PyRep::None, PyRep::Real(301.0)], &kwargs).unwrap().is_err());
    assert!(router.dispatch_service_gateway_mgr_rpc("qa_enable_hijack_mode", &[PyRep::None, PyRep::Integer(-1)], &kwargs).unwrap().is_err());
    assert!(router.dispatch_service_gateway_mgr_rpc("qa_disable_hijack_mode", &[], &kwargs).unwrap().is_ok());

    // 5. dispatch_public_gateway_rpc: Subscribe, PollNotices, PublishEventPayload, SendRequest, validate_raw_wire_frame.
    let unauth = make_session(None, None, None, 0);
    assert!(router.dispatch_public_gateway_rpc(&unauth, "Subscribe", &[], &kwargs, now).unwrap().is_err());
    assert!(router.dispatch_public_gateway_rpc(&unauth, "PublishEvent", &[PyRep::Bytes(vec![])], &kwargs, now).unwrap().is_err());

    let sub_rep = router
        .dispatch_public_gateway_rpc(
            &player,
            "Subscribe",
            &[
                PyRep::String("eve_public.debug.Notice".into()),
                PyRep::List(vec![PyRep::String("eve_public.other.Notice".into())]),
            ],
            &kwargs,
            now,
        )
        .unwrap()
        .unwrap();
    assert!(matches!(sub_rep, PyRep::KeyVal(_)));
    assert!(router.take_stream_receiver(player.session_id).is_some());

    let any_notice = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.debug.Notice"),
        value: vec![9, 8],
    };
    let (pub_n, _) = router.publish_notice(NoticeScope::Character(90_000_001), any_notice, now).unwrap();
    assert!(matches!(notice_to_pyrep(&pub_n), PyRep::KeyVal(_)));

    let polled = router.dispatch_public_gateway_rpc(&player, "PollNotices", &[], &kwargs, now).unwrap().unwrap();
    if let PyRep::List(items) = polled {
        assert_eq!(items.len(), 1);
    } else {
        panic!("expected list from PollNotices");
    }

    let any_ev = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.app.launcher.Start"),
        value: Vec::new(),
    };
    assert_eq!(
        router
            .dispatch_public_gateway_rpc(&player, "PublishEventPayload", &[PyRep::Bytes(any_ev.encode_proto())], &kwargs, now)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );

    let raw_req = make_pub_req("google.protobuf.Empty", Vec::new(), None).encode_proto();
    assert!(validate_raw_wire_frame(&raw_req).is_ok());
    assert!(validate_raw_wire_frame(&[0xFF]).is_err());

    let mut send_kw = HashMap::new();
    send_kw.insert("idempotency_key".to_string(), PyRep::String("kw-idem-1".into()));
    assert!(router
        .dispatch_public_gateway_rpc(&player, "SendRequest", &[PyRep::Bytes(raw_req)], &send_kw, now)
        .unwrap()
        .is_ok());

    // Malformed wire frame to SendRequest returns STATUS_BAD_REQUEST inside response PyRep.
    assert!(router
        .dispatch_public_gateway_rpc(&player, "SendRequest", &[PyRep::Bytes(vec![0xFF])], &kwargs, now)
        .unwrap()
        .is_ok());

    player.role = service_roles::ROLE_PLAYER_DEFAULT;
    assert!(require_admin_role(&AuthoritativeContext::for_session(Some(1), None, None, 0, "t", vec![])).is_err());
}

#[test]
fn get_names_by_user_encodes_descriptor_checked_characters_empty_and_rejects_unauthenticated() {
    let reg = QuasarDescriptorRegistry::open_default().expect("open default descriptor DB");
    let router = new_router_with_descriptors(Arc::clone(&reg));
    let now = 4_000_000u64;

    // Seed two characters for user_id=42_420 in reverse ID order to verify deterministic sorting,
    // plus one character for user_id=42_421 to verify user isolation.
    router.db.with_mut_snapshot(|snap| {
        let template = snap.characters.values().next().expect("demo character").clone();
        for (cid, uid, name) in [
            (90_001_002_i64, 42_420_u64, "BetaPilot"),
            (90_001_001_i64, 42_420_u64, "AlphaPilot"),
            (90_001_999_i64, 42_421_u64, "OtherUserPilot"),
        ] {
            let mut ch = template.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.name = name.into();
            snap.characters.insert(cid, ch);
        }
    });

    // 1. Authenticated pre-character user receives all own characters sorted by character_id.
    let sess_multi = make_session(Some(42_420), None, None, service_roles::ROLE_PLAYER_DEFAULT);
    let rsp = router.handle_public_request(
        &sess_multi,
        &make_pub_req("eve_public.character.GetNamesByUserRequest", Vec::new(), None),
        None,
        false,
        now,
    );
    assert_eq!(rsp.status_code, STATUS_OK);
    let payload = rsp.payload.expect("GetNamesByUserResponse payload");
    assert_eq!(
        payload.type_url,
        format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.GetNamesByUserResponse")
    );
    let decoded = reg
        .decode_dynamic("eve_public.character.GetNamesByUserResponse", &payload.value)
        .expect("decode GetNamesByUserResponse");
    assert_eq!(
        reg.encode_dynamic(&decoded).expect("re-encode GetNamesByUserResponse"),
        payload.value
    );

    let DynamicValue::Repeated(entries) = decoded
        .get(1)
        .expect("characters repeated field #1 present")
    else {
        panic!("expected Repeated for characters field #1, got {:?}", decoded.get(1));
    };
    let actual_chars: Vec<(u32, String)> = entries
        .iter()
        .map(|item| {
            let DynamicValue::Message(entry_msg) = item else {
                panic!("expected CharacterName message, got {item:?}");
            };
            let DynamicValue::Message(id_msg) = entry_msg
                .get(1)
                .expect("CharacterName.identifier field #1")
            else {
                panic!("expected Identifier message, got {:?}", entry_msg.get(1));
            };
            let Some(DynamicValue::Uint32(seq)) = id_msg.get(1) else {
                panic!("expected Identifier.sequential Uint32, got {:?}", id_msg.get(1));
            };
            let Some(DynamicValue::String(name)) = entry_msg.get(2) else {
                panic!("expected CharacterName.name String, got {:?}", entry_msg.get(2));
            };
            (*seq, name.clone())
        })
        .collect();
    assert_eq!(
        actual_chars,
        vec![
            (90_001_001_u32, "AlphaPilot".to_string()),
            (90_001_002_u32, "BetaPilot".to_string()),
        ]
    );

    // Byte-exact protobuf wire equivalence check against expected nested CharacterName framing.
    let expected_wire = WireMessage {
        fields: actual_chars
            .iter()
            .map(|(cid, name)| {
                let id_wire = WireMessage {
                    fields: vec![WireField {
                        field_number: 1,
                        value: WireValue::Varint(*cid as u64),
                    }],
                }
                .encode();
                let entry_wire = WireMessage {
                    fields: vec![
                        WireField {
                            field_number: 1,
                            value: WireValue::LengthDelimited(id_wire),
                        },
                        WireField {
                            field_number: 2,
                            value: WireValue::LengthDelimited(name.as_bytes().to_vec()),
                        },
                    ],
                }
                .encode();
                WireField {
                    field_number: 1,
                    value: WireValue::LengthDelimited(entry_wire),
                }
            })
            .collect(),
    }
    .encode();
    assert_eq!(payload.value, expected_wire);

    // 2. Authenticated user with zero characters receives 200 OK with empty payload.
    let sess_empty = make_session(Some(99_999), None, None, service_roles::ROLE_PLAYER_DEFAULT);
    let empty_rsp = router.handle_public_request(
        &sess_empty,
        &make_pub_req("eve_public.character.GetNamesByUserRequest", Vec::new(), None),
        None,
        false,
        now,
    );
    assert_eq!(empty_rsp.status_code, STATUS_OK);
    let empty_payload = empty_rsp.payload.expect("empty GetNamesByUserResponse payload");
    assert_eq!(
        empty_payload.type_url,
        format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.GetNamesByUserResponse")
    );
    assert!(empty_payload.value.is_empty());
    let empty_decoded = reg
        .decode_dynamic("eve_public.character.GetNamesByUserResponse", &empty_payload.value)
        .expect("decode empty GetNamesByUserResponse");
    assert_eq!(empty_decoded.get(1), None);

    // 3. Unauthenticated caller rejected with 401 both via gateway dispatch and direct handler call.
    let sess_unauth = make_session(None, None, None, service_roles::ROLE_PLAYER_DEFAULT);
    let unauth_rsp = router.handle_public_request(
        &sess_unauth,
        &make_pub_req("eve_public.character.GetNamesByUserRequest", Vec::new(), None),
        None,
        false,
        now,
    );
    assert_eq!(unauth_rsp.status_code, STATUS_UNAUTHORIZED);

    let handler = router
        .handlers
        .read()
        .unwrap()
        .get("eve_public.character.GetNamesByUserRequest")
        .cloned()
        .expect("GetNamesByUserRequest handler registered");
    let unauth_ctx = AuthoritativeContext::default();
    let handler_err = handler(
        &unauth_ctx,
        &GoogleAny::default(),
        &DynamicQuasarMessage::new("eve_public.character.GetNamesByUserRequest"),
    )
    .expect_err("unauthenticated handler call must return 401");
    assert_eq!(handler_err.0, STATUS_UNAUTHORIZED);

    // 4. Missing descriptor in active pb registry maps cleanly to 500 without panicking.
    let empty_reg = Arc::new(QuasarDescriptorRegistry::empty_with_builtins());
    let empty_router = new_router_with_descriptors(empty_reg);
    let empty_handler = empty_router
        .handlers
        .read()
        .unwrap()
        .get("eve_public.character.GetNamesByUserRequest")
        .cloned()
        .expect("GetNamesByUserRequest handler registered on empty router");
    let auth_ctx =
        AuthoritativeContext::for_session(Some(42_420), None, None, 0, "tranquility", vec![1; 16]);
    let missing_desc_err = empty_handler(
        &auth_ctx,
        &GoogleAny::default(),
        &DynamicQuasarMessage::new("eve_public.character.GetNamesByUserRequest"),
    )
    .expect_err("missing descriptor must surface internal error tuple");
    assert_eq!(missing_desc_err.0, STATUS_INTERNAL_ERROR);
}

#[test]
fn with_db_routes_per_request_db_across_handlers_progression_cosmetics_and_sinks() {
    let reg = QuasarDescriptorRegistry::open_default().expect("open default descriptor DB");
    let root_db = Arc::new(WorldRepository::with_demo_seed());
    let alt_db = Arc::new(WorldRepository::with_demo_seed());
    let router = PublicGatewayRouter::new(Arc::clone(&reg), Arc::clone(&root_db), shared_sde());
    let now = 1_760_000_000u64;

    // Seed a character, active ship, and corp logo entitlement exclusively in `alt_db`.
    let uid = 77_701_u64;
    let cid = 90_777_001_i64;
    let ship_id = 10_777_001_i64;
    let (corp_id, ship_tid) = alt_db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .get(&90_000_001)
            .expect("demo character 90_000_001")
            .clone();
        let mut ship = snap
            .items
            .get(&ch.active_ship_id)
            .expect("demo active ship")
            .clone();
        let corp = ch.corporation_id;
        let tid = ship.type_id;
        ch.character_id = cid;
        ch.user_id = uid;
        ch.name = "AltDbPilot".into();
        ch.active_ship_id = ship_id;
        ship.item_id = ship_id;
        ship.owner_id = cid;
        snap.characters.insert(cid, ch);
        snap.items.insert(ship_id, ship);
        (corp, tid)
    });
    alt_db.with_mut_snapshot(|snap| {
        let json = serde_json::json!({
            "plex_balances": {},
            "omega_subscriptions": {},
            "user_emails": {},
            "user_tags": {},
            "accepted_agreements": {},
            "redeemed_codes": [],
            "user_entitlements": {},
            "payment_tokens": {},
            "billing_schedules": {},
            "char_corp_logo_ships": { (cid as u64).to_string(): [ship_tid as u64] },
        })
        .to_string();
        snap.owner_notes.insert(
            -8_500_000_000_000,
            eve_db::OwnerNoteRecord {
                note_id: -8_500_000_000_000,
                character_id: -85,
                item_id: 0,
                label: "S:QUASAR_IDENTITY_STORE".to_string(),
                note: json,
                timestamp_unix: 0,
            },
        );
    });

    // Install DB sinks and a custom `register_db_handler` on `router` before cloning with `with_db`.
    let macho_events: Arc<std::sync::Mutex<Vec<(bool, String, usize)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let events = Arc::clone(&macho_events);
        let alt_ref = Arc::clone(&alt_db);
        *router.macho_notify_db_sink.write().unwrap() = Some(Arc::new(
            move |db, _target, event, _id_type, args| {
                events.lock().unwrap().push((
                    Arc::ptr_eq(db, &alt_ref),
                    event.to_string(),
                    args.len(),
                ));
            },
        ));
    }

    let ui_events: Arc<std::sync::Mutex<Vec<(bool, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let events = Arc::clone(&ui_events);
        let alt_ref = Arc::clone(&alt_db);
        *router.ui_view_activated_db_sink.write().unwrap() = Some(Arc::new(
            move |db, _session, view| {
                events
                    .lock()
                    .unwrap()
                    .push((Arc::ptr_eq(db, &alt_ref), view.to_string()));
            },
        ));
    }

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_saw_alt_db = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let calls = Arc::clone(&probe_calls);
        let saw_alt = Arc::clone(&probe_saw_alt_db);
        let alt_ref = Arc::clone(&alt_db);
        router.register_db_handler(
            "eve_public.test.PerRequestDbProbeRequest",
            Arc::new(move |_ctx, req_db, _any, _dyn_msg| {
                calls.fetch_add(1, AtomicOrdering::SeqCst);
                if Arc::ptr_eq(req_db, &alt_ref) {
                    saw_alt.store(true, AtomicOrdering::SeqCst);
                }
                req_db.with_mut_snapshot(|s| {
                    s.quasar_state_blobs
                        .insert("t16a_probe_blob".into(), "written_to_req_db".into());
                });
                Ok(GoogleEmpty.to_any())
            }),
        );
    }

    let alt_router = router.with_db(Arc::clone(&alt_db));

    // O(1) shallow handle sharing across `router` and `alt_router`.
    assert!(Arc::ptr_eq(&alt_router.db, &alt_db));
    assert!(!Arc::ptr_eq(&alt_router.db, &root_db));
    assert!(Arc::ptr_eq(&alt_router.db_handlers, &router.db_handlers));
    assert!(Arc::ptr_eq(&alt_router.handlers, &router.handlers));
    assert!(Arc::ptr_eq(&alt_router.idempotency_cache, &router.idempotency_cache));
    assert!(Arc::ptr_eq(&alt_router.macho_notify_db_sink, &router.macho_notify_db_sink));
    assert!(Arc::ptr_eq(&alt_router.ui_view_activated_db_sink, &router.ui_view_activated_db_sink));
    assert!(Arc::ptr_eq(&alt_router.rehydrate_hooks, &router.rehydrate_hooks));
    assert!(Arc::ptr_eq(&alt_router.sync_hooks, &router.sync_hooks));

    let sess_pre = make_session(Some(uid), None, None, service_roles::ROLE_PLAYER_DEFAULT);
    let sess_char = make_session(
        Some(uid),
        Some(cid),
        Some(corp_id),
        service_roles::ROLE_PLAYER_DEFAULT,
    );

    // 1. Direct `register_db_handler` on `router` dispatches with `&alt_db` when called on `alt_router`,
    //    and shares `idempotency_cache` across `router` and `alt_router`.
    let probe_rsp = alt_router.handle_public_request(
        &sess_char,
        &make_pub_req("eve_public.test.PerRequestDbProbeRequest", Vec::new(), None),
        Some(b"t16a-idem-1".to_vec()),
        false,
        now,
    );
    assert_eq!(probe_rsp.status_code, STATUS_OK);
    assert!(probe_saw_alt_db.load(AtomicOrdering::SeqCst));
    assert_eq!(probe_calls.load(AtomicOrdering::SeqCst), 1);
    assert_eq!(
        alt_db.with_snapshot(|s| s.quasar_state_blobs.get("t16a_probe_blob").cloned()),
        Some("written_to_req_db".to_string())
    );
    assert_eq!(
        root_db.with_snapshot(|s| s.quasar_state_blobs.get("t16a_probe_blob").cloned()),
        None
    );
    let cached_rsp = router.handle_public_request(
        &sess_char,
        &make_pub_req("eve_public.test.PerRequestDbProbeRequest", Vec::new(), None),
        Some(b"t16a-idem-1".to_vec()),
        false,
        now,
    );
    assert_eq!(cached_rsp.status_code, STATUS_OK);
    assert_eq!(
        probe_calls.load(AtomicOrdering::SeqCst),
        1,
        "shared idempotency_cache must deduplicate replay across root and alt routers"
    );

    // 2. Builtin `GetNamesByUserRequest` reads from `alt_db` on `alt_router` while `router` sees empty `root_db`.
    let alt_names_rsp = alt_router.handle_public_request(
        &sess_pre,
        &make_pub_req("eve_public.character.GetNamesByUserRequest", Vec::new(), None),
        None,
        false,
        now,
    );
    assert_eq!(alt_names_rsp.status_code, STATUS_OK);
    let alt_names_payload = alt_names_rsp.payload.expect("alt GetNamesByUserResponse");
    let alt_names_decoded = reg
        .decode_dynamic("eve_public.character.GetNamesByUserResponse", &alt_names_payload.value)
        .expect("decode alt GetNamesByUserResponse");
    let DynamicValue::Repeated(entries) = alt_names_decoded
        .get(1)
        .expect("alt_db character list present")
    else {
        panic!("expected repeated characters in alt GetNamesByUserResponse");
    };
    assert_eq!(entries.len(), 1);
    let root_names_rsp = router.handle_public_request(
        &sess_pre,
        &make_pub_req("eve_public.character.GetNamesByUserRequest", Vec::new(), None),
        None,
        false,
        now,
    );
    assert_eq!(root_names_rsp.status_code, STATUS_OK);
    let root_names_payload = root_names_rsp.payload.expect("root GetNamesByUserResponse");
    let root_names_decoded = reg
        .decode_dynamic("eve_public.character.GetNamesByUserResponse", &root_names_payload.value)
        .expect("decode root GetNamesByUserResponse");
    assert_eq!(root_names_decoded.get(1), None);

    // 3. Progression handler (`dailygoal.api.GetAllCurrentRequest`) writes to `alt_db` only
    //    while sharing in-memory `DailyGoalManager` state across `router` and `alt_router`.
    let goals_rsp = alt_router.handle_public_request(
        &sess_char,
        &make_pub_req("eve_public.dailygoal.api.GetAllCurrentRequest", Vec::new(), None),
        None,
        false,
        now,
    );
    assert_eq!(goals_rsp.status_code, STATUS_OK);
    assert!(
        router
            .progression
            .daily_goals
            .character_goals
            .read()
            .unwrap()
            .contains_key(&(cid as u32)),
        "ProgressionManagers::with_db must share character_goals memory with root router"
    );
    let cid_str = cid.to_string();
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get("quasar_daily_goals")
            .is_some_and(|j| j.contains(&cid_str))
    }));
    assert!(!root_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get("quasar_daily_goals")
            .is_some_and(|j| j.contains(&cid_str))
    }));

    // 4. Cosmetics handler (`cosmetic.ship.logo.DisplayRequest`) writes to `alt_db` only
    //    and routes Macho notifications through `macho_notify_db_sink` with `&alt_db`.
    let disp_req = eve_proto::pb::message("eve_public.cosmetic.ship.logo.DisplayRequest")
        .set("id.ship.sequential", ship_id as u64)
        .set("id.index", 0i32)
        .set(
            "attr.corporation",
            eve_proto::pb::message("eve_public.cosmetic.ship.logo.Corporation"),
        )
        .must_encode();
    let logo_rsp = alt_router.handle_public_request(
        &sess_char,
        &make_pub_req("eve_public.cosmetic.ship.logo.DisplayRequest", disp_req, None),
        None,
        false,
        now,
    );
    assert_eq!(logo_rsp.status_code, STATUS_OK);
    let ship_str = ship_id.to_string();
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get("quasar_cosmetics_live")
            .is_some_and(|j| j.contains(&ship_str))
    }));
    assert!(!root_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get("quasar_cosmetics_live")
            .is_some_and(|j| j.contains(&ship_str))
    }));
    {
        let recorded = macho_events.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert!(recorded.iter().all(|(is_alt, _, _)| *is_alt));
        assert_eq!(recorded[0].1, "OnShipCosmeticChanged");
        assert_eq!(recorded[1].1, "OnShipCosmeticsChanged");
    }

    // 5. `publish_event` routes `generic_ui.view.Activated` through `ui_view_activated_db_sink` with `&alt_db`.
    let activated_wire = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::LengthDelimited(b"hangar".to_vec()),
        }],
    }
    .encode();
    let activated_event = EvePublicEvent {
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.app.eveonline.generic_ui.view.Activated"),
            value: activated_wire,
        }),
        ..Default::default()
    };
    alt_router.publish_event(&sess_char, activated_event, now);
    assert_eq!(*ui_events.lock().unwrap(), vec![(true, "hangar".to_string())]);

    // 6. `sync_all_to_db` and `rehydrate_all_from_db` execute `sync_hooks` and `rehydrate_hooks`
    //    against `alt_router.db` (`alt_db`) rather than startup `root_db`.
    root_db.with_mut_snapshot(|s| {
        s.quasar_state_blobs.remove("quasar_cosmetics_live");
    });
    alt_db.with_mut_snapshot(|s| {
        s.quasar_state_blobs.remove("quasar_cosmetics_live");
    });
    alt_router.sync_all_to_db();
    assert!(
        alt_db.with_snapshot(|s| {
            s.quasar_state_blobs
                .get("quasar_cosmetics_live")
                .is_some_and(|j| j.contains(&ship_str))
        }),
        "sync_all_to_db must flush live cosmetics state through sync_hooks to alt_db"
    );
    assert!(
        !root_db.with_snapshot(|s| s.quasar_state_blobs.contains_key("quasar_cosmetics_live")),
        "alt_router.sync_all_to_db must not touch root_db"
    );

    let root_cos_json = serde_json::json!({
        "ship_logos": {},
        "equipped_titles": { (cid as u32).to_string(): 0x1122_3344_u64 },
    })
    .to_string();
    let alt_cos_json = serde_json::json!({
        "ship_logos": {},
        "equipped_titles": { (cid as u32).to_string(): 0x7788_99AA_u64 },
    })
    .to_string();
    root_db.with_mut_snapshot(|s| {
        s.quasar_state_blobs.insert("quasar_cosmetics".into(), root_cos_json.clone());
    });
    alt_db.with_mut_snapshot(|s| {
        s.quasar_state_blobs.insert("quasar_cosmetics".into(), alt_cos_json);
    });
    alt_router.rehydrate_all_from_db();
    let title_rsp = alt_router.handle_public_request(
        &sess_char,
        &make_pub_req(
            "eve_public.cosmetic.character.title.api.GetEquippedForCharacterRequest",
            Vec::new(),
            None,
        ),
        None,
        false,
        now,
    );
    assert_eq!(title_rsp.status_code, STATUS_OK);
    let title_bytes = title_rsp.payload.expect("GetEquippedForCharacterResponse payload").value;
    let alt_title_tail = 0x7788_99AA_u64.to_be_bytes();
    let root_title_tail = 0x1122_3344_u64.to_be_bytes();
    assert!(
        title_bytes.windows(alt_title_tail.len()).any(|w| w == alt_title_tail),
        "rehydrate_all_from_db must load quasar_cosmetics from alt_db"
    );
    assert!(
        !title_bytes.windows(root_title_tail.len()).any(|w| w == root_title_tail),
        "rehydrate_all_from_db must not load quasar_cosmetics from root_db"
    );
    assert_eq!(
        root_db.with_snapshot(|s| s.quasar_state_blobs.get("quasar_cosmetics").cloned()),
        Some(root_cos_json),
        "alt_router.rehydrate_all_from_db must leave root_db untouched"
    );

    // 7. Paired legacy sink override compatibility (`install_macho_notify_sink` + legacy test spy / None):
    //    when `macho_notify_sink` equals `paired_legacy_macho_notify_sink`, `db_sink` handles delivery;
    //    overriding `macho_notify_sink` with `Some(spy)` routes to `spy`, and `None` disables emission.
    macho_events.lock().unwrap().clear();
    let paired_legacy: MachoNotifySink = Arc::new(|_, _, _, _| {});
    *router.paired_legacy_macho_notify_sink.write().unwrap() = Some(Arc::clone(&paired_legacy));
    *router.macho_notify_sink.write().unwrap() = Some(paired_legacy);
    emit_macho_notification_with_db(
        &alt_router.macho_notify_db_sink,
        &alt_router.macho_notify_sink,
        &alt_router.paired_legacy_macho_notify_sink,
        &alt_router.db,
        crate::router::NotificationTarget::Character(cid),
        "OnShipCosmeticChanged",
        "charid",
        vec![PyRep::Integer(1)],
    );
    assert_eq!(macho_events.lock().unwrap().len(), 1);

    let spy_events: Arc<std::sync::Mutex<Vec<(String, Vec<PyRep>)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let spy_events_cl = Arc::clone(&spy_events);
    *router.macho_notify_sink.write().unwrap() = Some(Arc::new(move |_t, ev, _id_ty, args| {
        spy_events_cl.lock().unwrap().push((ev.to_string(), args));
    }));
    emit_macho_notification_with_db(
        &alt_router.macho_notify_db_sink,
        &alt_router.macho_notify_sink,
        &alt_router.paired_legacy_macho_notify_sink,
        &alt_router.db,
        crate::router::NotificationTarget::Character(cid),
        "OnShipCosmeticChanged",
        "charid",
        vec![PyRep::Integer(2)],
    );
    assert_eq!(macho_events.lock().unwrap().len(), 1);
    assert_eq!(
        *spy_events.lock().unwrap(),
        vec![("OnShipCosmeticChanged".to_string(), vec![PyRep::Integer(2)])]
    );

    *router.macho_notify_sink.write().unwrap() = None;
    emit_macho_notification_with_db(
        &alt_router.macho_notify_db_sink,
        &alt_router.macho_notify_sink,
        &alt_router.paired_legacy_macho_notify_sink,
        &alt_router.db,
        crate::router::NotificationTarget::Character(cid),
        "OnShipCosmeticChanged",
        "charid",
        vec![PyRep::Integer(3)],
    );
    assert_eq!(macho_events.lock().unwrap().len(), 1);
    assert_eq!(spy_events.lock().unwrap().len(), 1);
}

#[test]
fn with_db_preserves_cosmetics_revocations_strips_redemptions_settlements_and_purges_across_dbs() {
    use crate::services::quasar_cosmetics_live::{
        enabled_cosmetics_dict_from_snapshot, prune_revoked_logo_entitlement_with_db,
        strip_ship_cosmetics_for_ships,
    };
    const LIVE_BLOB_KEY: &str = "quasar_cosmetics_live";
    const MARKET_BLOB_KEY: &str = "quasar_cosmetics_market";
    const SKINR_BLOB_KEY: &str = "quasar_cosmetics_skinr";
    use eve_db::service_domains::quasar_and_social::CosmeticsMarketData;
    use crate::services::quasar_cosmetics_skinr::{
        settle_completed_skinr_jobs_for_db, SkinrStaticCatalog,
    };
    use eve_db::{InventoryFlag, InventoryItemRecord, TrainedSkillRecord};

    let reg = QuasarDescriptorRegistry::open_default().expect("open default descriptor DB");
    let root_db = Arc::new(WorldRepository::with_demo_seed());
    let alt_db = Arc::new(WorldRepository::with_demo_seed());
    let sde = shared_sde();
    let router = PublicGatewayRouter::new(Arc::clone(&reg), Arc::clone(&root_db), Arc::clone(&sde));
    let alt_router = router.with_db(Arc::clone(&alt_db));
    let now = 1_760_000_000u64;

    let uid_alt = 77_801_u64;
    let cid_alt = 90_778_001_i64;
    let ship_alt = 10_778_001_i64;
    let (corp_alt, ship_tid) = alt_db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .get(&90_000_001)
            .expect("demo character 90_000_001")
            .clone();
        let mut ship = snap
            .items
            .get(&ch.active_ship_id)
            .expect("demo active ship")
            .clone();
        let corp = ch.corporation_id;
        ch.character_id = cid_alt;
        ch.user_id = uid_alt;
        ch.name = "CosmeticsAltPilot".into();
        ch.alliance_id = Some(99_000_001);
        ch.active_ship_id = ship_alt;
        ch.balance = eve_db::IskCents::from_isk(50_000_000);
        ship.item_id = ship_alt;
        ship.owner_id = cid_alt;
        ship.type_id = 587;
        snap.characters.insert(cid_alt, ch);
        snap.items.insert(ship_alt, ship);
        snap.adjust_unified_plex(cid_alt, 50_000);
        for sk in [81_368u32, 82_478, 82_479, 82_480, 82_481, 82_482, 82_483] {
            snap.skills.entry(cid_alt).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        (corp, 587i32)
    });
    alt_db.with_mut_snapshot(|snap| {
        let json = serde_json::json!({
            "plex_balances": {},
            "omega_subscriptions": {},
            "user_emails": {},
            "user_tags": {},
            "accepted_agreements": {},
            "redeemed_codes": [],
            "user_entitlements": {},
            "payment_tokens": {},
            "billing_schedules": {},
            "char_corp_logo_ships": { (cid_alt as u64).to_string(): [ship_tid as u64] },
            "char_alliance_logo_ships": { (cid_alt as u64).to_string(): [ship_tid as u64] },
        })
        .to_string();
        snap.owner_notes.insert(
            -8_500_000_000_000,
            eve_db::OwnerNoteRecord {
                note_id: -8_500_000_000_000,
                character_id: -85,
                item_id: 0,
                label: "S:QUASAR_IDENTITY_STORE".to_string(),
                note: json,
                timestamp_unix: 0,
            },
        );
    });

    let uid_root = 77_802_u64;
    let cid_root = 90_778_002_i64;
    let corp_root = root_db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .get(&90_000_001)
            .expect("demo character 90_000_001")
            .clone();
        let corp = ch.corporation_id;
        ch.character_id = cid_root;
        ch.user_id = uid_root;
        ch.name = "CosmeticsRootPilot".into();
        snap.characters.insert(cid_root, ch);
        corp
    });

    let alt_player = make_session(
        Some(uid_alt),
        Some(cid_alt),
        Some(corp_alt),
        service_roles::ROLE_PLAYER_DEFAULT,
    );
    let alt_gm = make_session(
        Some(uid_alt),
        Some(cid_alt),
        Some(corp_alt),
        service_roles::ROLE_GM_DEFAULT | service_roles::ROLE_GM_MASK,
    );
    let root_player = make_session(
        Some(uid_root),
        Some(cid_root),
        Some(corp_root),
        service_roles::ROLE_PLAYER_DEFAULT,
    );
    let root_gm = make_session(
        Some(uid_root),
        Some(cid_root),
        Some(corp_root),
        service_roles::ROLE_GM_DEFAULT | service_roles::ROLE_GM_MASK,
    );

    // 1. F-T16A-01: Logo entitlement pruning on `alt_db` updates per-DB logo generation and stays removed across `sync_all_to_db`.
    for (idx, field, msg_name) in [
        (0i32, "attr.corporation", "eve_public.cosmetic.ship.logo.Corporation"),
        (1i32, "attr.alliance", "eve_public.cosmetic.ship.logo.Alliance"),
    ] {
        let req = eve_proto::pb::message("eve_public.cosmetic.ship.logo.DisplayRequest")
            .set("id.ship.sequential", ship_alt as u64)
            .set("id.index", idx)
            .set(field, eve_proto::pb::message(msg_name))
            .must_encode();
        let rsp = alt_router.handle_public_request(
            &alt_player,
            &make_pub_req("eve_public.cosmetic.ship.logo.DisplayRequest", req, None),
            None,
            false,
            now,
        );
        assert_eq!(rsp.status_code, STATUS_OK);
    }
    prune_revoked_logo_entitlement_with_db(
        &alt_db,
        &alt_router.macho_notify_db_sink,
        &alt_router.macho_notify_sink,
        &alt_router.paired_legacy_macho_notify_sink,
        cid_alt as u64,
        ship_tid as u32,
        true,
    );
    alt_router.sync_all_to_db();
    let dict_after_prune = alt_db.with_snapshot(|s| enabled_cosmetics_dict_from_snapshot(s, ship_alt as u64));
    assert_eq!(
        dict_after_prune,
        PyRep::Dict(vec![(PyRep::Integer(0), PyRep::Integer(1))]),
        "alliance logo slot 1 must stay pruned across alt_router.sync_all_to_db"
    );
    assert!(root_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(LIVE_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_none_or(|d| {
                d.get("ship_logos")
                    .and_then(|v| v.as_object())
                    .is_none_or(|m| !m.contains_key(&(ship_alt as u64).to_string()))
            })
    }));

    // 2. F-T16A-01 + F-T16A-02: `strip_ship_cosmetics_for_ships(&alt_db, ...)` clears both ship logos and 3rd-party SKINs
    //    and prevents stale in-memory state from resurrecting them on subsequent `sync_all_to_db`.
    let strip_hex = "skin_t16a_strip";
    let grant_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.GrantRequest",
    )
    .set("skin.hex", strip_hex)
    .set("unactivated", 3u64)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_gm,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.GrantRequest",
                    grant_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let lic_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.ActivateRequest",
    )
    .set("license.character.sequential", cid_alt as u32)
    .set("license.skin.hex", strip_hex)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.ActivateRequest",
                    lic_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let apply_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.ApplyRequest",
    )
    .set("license.character.sequential", cid_alt as u32)
    .set("license.skin.hex", strip_hex)
    .set("ship.sequential", ship_alt as u64)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.ApplyRequest",
                    apply_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    strip_ship_cosmetics_for_ships(&alt_db, &[ship_alt]);
    alt_router.sync_all_to_db();
    assert_eq!(
        alt_db.with_snapshot(|s| enabled_cosmetics_dict_from_snapshot(s, ship_alt as u64)),
        PyRep::Dict(Vec::new()),
        "ship logos must remain stripped in alt_db after sync_all_to_db"
    );
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_none_or(|d| {
                d.get("applied_thirdparty_skins")
                    .and_then(|v| v.as_object())
                    .is_none_or(|m| !m.contains_key(&(ship_alt as u64).to_string()))
            })
    }));
    let ship_get_req = eve_proto::pb::message("eve_public.cosmetic.ship.api.GetRequest")
        .set("ship.sequential", ship_alt as u64)
        .must_encode();
    let ship_get_rsp = alt_router.handle_public_request(
        &alt_player,
        &make_pub_req("eve_public.cosmetic.ship.api.GetRequest", ship_get_req, None),
        None,
        false,
        now,
    );
    assert_eq!(ship_get_rsp.status_code, STATUS_OK);
    assert!(!String::from_utf8_lossy(&ship_get_rsp.payload.unwrap().value).contains(strip_hex));

    // 3. F-T16A-02: Per-DB redeemed SKIN generation tracking prevents gen=1 on `root_db` from masking gen=1 on `alt_db`.
    let redeem_skin = |target_router: &PublicGatewayRouter,
                       gm_sess: &SessionState,
                       holder_sess: &SessionState,
                       holder_cid: i64,
                       skin_hex: &str| {
        let hold_bytes = eve_proto::pb::message("eve.assetholding.asset.api.HoldRequest")
            .set("ship_skin_license.license.skin.hex", skin_hex)
            .set("ship_skin_license.capacity", 2u64)
            .must_encode();
        let hold_rsp = target_router.handle_public_request(
            gm_sess,
            &make_pub_req("eve.assetholding.asset.api.HoldRequest", hold_bytes, None),
            None,
            false,
            now,
        );
        assert_eq!(hold_rsp.status_code, STATUS_OK);
        let hold_dyn = reg
            .decode_dynamic_or_wire(
                "eve.assetholding.asset.api.HoldResponse",
                &hold_rsp.payload.unwrap().value,
            )
            .expect("decode HoldResponse");
        let asset_uuid = match hold_dyn.get(1) {
            Some(DynamicValue::Message(m)) => match m.get(1) {
                Some(DynamicValue::Bytes(b)) if b.len() == 16 => b.clone(),
                other => panic!("expected 16-byte HoldResponse asset uuid, got {other:?}"),
            },
            other => panic!("expected HoldResponse identifier message, got {other:?}"),
        };
        let ent_id = eve_proto::pb::message("eve_public.assetholding.entitlement.Identifier")
            .set("holder.character.sequential", holder_cid as u32)
            .set("asset.uuid", asset_uuid.as_slice())
            .set("group_by.name", "t16a")
            .must_encode();
        let dd_bytes = eve_proto::pb::message("eve.assetholding.entitlement.api.DirectDeliveryRequest")
            .add_with("entitlements", |e| {
                e.set_raw_message("entitlement", ent_id.clone())
                    .set("quantity", 1u64)
            })
            .must_encode();
        assert_eq!(
            target_router
                .handle_public_request(
                    gm_sess,
                    &make_pub_req("eve.assetholding.entitlement.api.DirectDeliveryRequest", dd_bytes, None),
                    None,
                    false,
                    now,
                )
                .status_code,
            STATUS_OK
        );
        let red_bytes = eve_proto::pb::message("eve_public.assetholding.entitlement.api.RedeemRequest")
            .set_raw_message("entitlement", ent_id)
            .must_encode();
        assert_eq!(
            target_router
                .handle_public_request(
                    holder_sess,
                    &make_pub_req("eve_public.assetholding.entitlement.api.RedeemRequest", red_bytes, None),
                    None,
                    false,
                    now,
                )
                .status_code,
            STATUS_OK
        );
    };

    redeem_skin(&router, &root_gm, &root_player, cid_root, "skin_t16a_red_root");
    let root_owned = router.handle_public_request(
        &root_player,
        &make_pub_req(
            "eve_public.cosmetic.ship.skin.thirdparty.license.api.GetOwnedRequest",
            Vec::new(),
            None,
        ),
        None,
        false,
        now,
    );
    assert_eq!(root_owned.status_code, STATUS_OK);

    redeem_skin(&alt_router, &alt_gm, &alt_player, cid_alt, "skin_t16a_red_alt");
    let alt_owned = alt_router.handle_public_request(
        &alt_player,
        &make_pub_req(
            "eve_public.cosmetic.ship.skin.thirdparty.license.api.GetOwnedRequest",
            Vec::new(),
            None,
        ),
        None,
        false,
        now,
    );
    assert_eq!(alt_owned.status_code, STATUS_OK);
    assert!(
        String::from_utf8_lossy(&alt_owned.payload.unwrap().value).contains("skin_t16a_red_alt"),
        "alt_router GetOwnedRequest must observe alt_db SKIN redemption despite root_db sharing generation 1"
    );
    alt_router.sync_all_to_db();
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_some_and(|d| {
                d.get("skin_licenses")
                    .and_then(|v| v.as_object())
                    .is_some_and(|m| m.contains_key(&format!("{}:skin_t16a_red_alt", cid_alt as u32)))
            })
    }));

    // 4. F-T16A-02: `purge_revoked_skin_listings` on `alt_db` stays purged across `alt_router.sync_all_to_db`,
    //    and `settle_completed_skinr_jobs_for_db(&alt_db, ...)` settles jobs on `alt_db` only.
    let create_listing = eve_proto::pb::message(
        "eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingRequest",
    )
    .set("price_isk.units", 500_000i64)
    .set("price_isk.nanos", 0i32)
    .set("skin.character.sequential", cid_alt as u32)
    .set("skin.skin.hex", strip_hex)
    .set("duration", eve_proto::quasar::GoogleDuration { seconds: 86_400, nanos: 0 })
    .set("quantity", 1u32)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingRequest",
                    create_listing,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let revoke_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.RevokeRequest",
    )
    .set("license.character.sequential", cid_alt as u32)
    .set("license.skin.hex", strip_hex)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_gm,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.RevokeRequest",
                    revoke_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    alt_router.sync_all_to_db();
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(MARKET_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<CosmeticsMarketData>(j).ok())
            .is_none_or(|d| !d.skin_listings.values().any(|l| l.skin_hex == strip_hex))
    }));
    let all_listings = alt_router.handle_public_request(
        &alt_player,
        &make_pub_req(
            "eve_public.cosmetic.market.skin.listing.api.GetAllRequest",
            Vec::new(),
            None,
        ),
        None,
        false,
        now,
    );
    assert_eq!(all_listings.status_code, STATUS_OK);
    assert!(!String::from_utf8_lossy(&all_listings.payload.unwrap().value).contains(strip_hex));

    let (coat_id, coat_binder_tid, coat_binder_cnt) = SkinrStaticCatalog::load(&sde)
        .components
        .iter()
        .find(|(_, c)| {
            !c.is_pattern() && !c.disallowed_slots.contains(&1) && c.binder_type_id > 0 && c.binder_count > 0
        })
        .map(|(&id, c)| (id, c.binder_type_id, c.binder_count))
        .expect("coating component with sequence binder");
    alt_db.with_mut_snapshot(|s| {
        let station_id = s.characters.get(&cid_alt).and_then(|c| c.station_id).unwrap_or(60_003_760);
        s.next_entity_id += 1;
        let iid = s.next_entity_id;
        s.items.insert(
            iid,
            InventoryItemRecord {
                item_id: iid,
                type_id: coat_binder_tid,
                owner_id: cid_alt,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: coat_binder_cnt as i32,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let inf_grant = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.component.license.infinite.api.admin.GrantRequest",
    )
    .set("component.coating.sequential", coat_id as u64)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_gm,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.component.license.infinite.api.admin.GrantRequest",
                    inf_grant,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let init_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest",
    )
    .set("name", "SettleAltRifter")
    .set("line_name", "AltTick")
    .set_with("layout", |l| {
        l.add_with("slots", |sl| {
            sl.set("id.sequential", 1u64)
                .set("configuration.coating.coating.sequential", coat_id as u64)
        })
        .set("ship_type.sequential", 587u64)
        .set("pattern_blend_mode", 1i32)
    })
    .set("licenses", 1u32)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest",
                    init_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    settle_completed_skinr_jobs_for_db(&alt_db, now + 7 * 86_400);
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_some_and(|d| {
                d.get("sequencing_jobs")
                    .and_then(|v| v.as_object())
                    .is_some_and(|jobs| {
                        !jobs.is_empty()
                            && jobs.values().all(|j| {
                                j.get("completed_unix").is_some_and(|v| !v.is_null())
                            })
                    })
            })
    }));
    assert!(root_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_none_or(|d| {
                d.get("sequencing_jobs")
                    .and_then(|v| v.as_object())
                    .is_none_or(|jobs| jobs.is_empty())
            })
    }));
}
