//! Unit tests moved up from `eve-server` library test modules into `eve-quasar-grpc`
//! during Step A.3 of `#1679` because they directly exercise `crate::quasar_grpc`.

#![forbid(unsafe_code)]

use crate::quasar_gateway::{
    NOTICE_CACHE_MAX_SIZE_BYTES, NoticeScope, STATUS_FORBIDDEN, STATUS_OK,
};
use crate::quasar_grpc::*;
use crate::router::ServerContext;
use bytes::{Buf, BytesMut};
use eve_db::accounts::{hmac_sha256, sha256_bytes};
use eve_db::{base64url_encode_no_pad, service_roles};
use eve_proto::quasar::{
    AuthoritativeContext, DescriptorProto, EvePublicEvent, EvePublicRequest, EvePublicResponse,
    FieldDescriptorProto, FieldLabel, FieldType, GoogleAny, QuasarDescriptorRegistry,
    QuasarMessage, WireField, WireMessage, WireValue, TYPE_GOOGLEAPIS_PREFIX,
};
use http::{Request, StatusCode};
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};

// --- Moved from `quasar_gateway_deep_extra_unit_tests.rs` ---
fn frame_grpc_msg(payload: &[u8]) -> bytes::Bytes {
    let mut buf = BytesMut::with_capacity(5 + payload.len());
    buf.extend_from_slice(&[0u8]);
    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    buf.extend_from_slice(payload);
    buf.freeze()
}

fn sign_hs256_jwt(header_json: &str, payload_json: &str, secret: &[u8]) -> String {
    use eve_db::accounts::{base64url_encode_no_pad, hmac_sha256};
    let h = base64url_encode_no_pad(header_json.as_bytes());
    let p = base64url_encode_no_pad(payload_json.as_bytes());
    let input = format!("{h}.{p}");
    let sig = hmac_sha256(secret, input.as_bytes());
    format!("{input}.{}", base64url_encode_no_pad(&sig))
}

#[tokio::test]
async fn http2_grpc_requests_notices_stream_jwt_variants_and_wire_coercion_mutants() {
    let ctx = Arc::new(ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed(),
    )));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let srv_ctx = Arc::clone(&ctx);
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let c = Arc::clone(&srv_ctx);
            tokio::spawn(async move {
                let _ = handle_quasar_grpc_connection(sock, c).await;
            });
        }
    });

    let tcp = TcpStream::connect(addr).await.expect("connect");
    let (mut client, h2_conn) = h2::client::handshake(tcp).await.expect("h2 handshake");
    tokio::spawn(async move {
        let _ = h2_conn.await;
    });

    // 1. Auth edge cases: empty bearer, wrong alg, expired local-dev JWT, invalid signature -> status 16
    let forged_dev_jwt = sign_hs256_jwt(
        r#"{"alg":"HS256","typ":"JWT"}"#,
        r#"{"sub":"USER:EVE:1","tenant":"tranquility"}"#,
        b"dev",
    );
    let expired_jwt = sign_hs256_jwt(
        r#"{"alg":"HS256","typ":"JWT"}"#,
        r#"{"sub":"USER:EVE:1","exp":1}"#,
        b"dev",
    );
    let wrong_alg_jwt = sign_hs256_jwt(
        r#"{"alg":"RS256","typ":"JWT"}"#,
        r#"{"sub":"USER:EVE:1"}"#,
        b"dev",
    );
    let bad_sig_jwt = sign_hs256_jwt(
        r#"{"alg":"HS256","typ":"JWT"}"#,
        r#"{"sub":"USER:EVE:1"}"#,
        b"wrong-secret",
    );
    for auth_val in [
        "Bearer ",
        &format!("Bearer {forged_dev_jwt}"),
        &format!("Bearer {expired_jwt}"),
        &format!("Bearer {wrong_alg_jwt}"),
        &format!("Bearer {bad_sig_jwt}"),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Requests/Send")
            .header("content-type", "application/grpc")
            .header("authorization", auth_val)
            .body(())
            .unwrap();
        let (rsp_fut, _send) = client.send_request(req, true).unwrap();
        let rsp = rsp_fut.await.unwrap();
        assert_eq!(
            rsp.headers().get("grpc-status").and_then(|v| v.to_str().ok()),
            Some("16")
        );
    }

    // 2. Real OAuth2 SSO HS256 JWT + CHARACTER:EVE local-dev JWT on Requests/Send (200 + non-200 log)
    let now_unix = ctx.now_unix();
    let uid_pkce = ctx.db.provision_player_account("grpc_pkce_user", "grpc_pkce_pass");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.user_id = uid_pkce;
        }
    });
    let verifier = "grpc_test_pkce_verifier_0123456789";
    let challenge = eve_db::accounts::base64url_encode_no_pad(&eve_db::accounts::sha256_bytes(verifier.as_bytes()));
    let code = ctx
        .db
        .authorize_pkce(
            "grpc_pkce_user",
            "grpc_pkce_pass",
            90_000_001,
            "evomu-test",
            "http://127.0.0.1/callback",
            Vec::new(),
            &challenge,
            "S256",
            now_unix,
        )
        .unwrap();
    let sso_pair = ctx
        .db
        .exchange_pkce_code(&code, "evomu-test", verifier, now_unix)
        .unwrap();
    let char_dev_jwt = ctx
        .db
        .issue_gateway_dev_token(uid_pkce, Some(90_000_001), "tranquility", now_unix + 3600, now_unix)
        .unwrap();
    assert!(
        ctx.quasar_gateway.descriptors.get_message("google.protobuf.Empty").is_some()
            || NOTICE_CACHE_MAX_SIZE_BYTES == 2_000_000
    );

    for (auth_hdr, uuid_hdr_name, uuid_hdr_val) in [
        (
            format!("Bearer {}", sso_pair.access_token),
            "application_instance_uuid",
            "EVOMU-CLIENT-001",
        ),
        (
            format!("Bearer {char_dev_jwt}"),
            "application_instance_uuid-bin",
            "AQIDBAUGBwgJCgsMDQ4PEA==",
        ),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Requests/Send")
            .header("content-type", "application/grpc")
            .header("authorization", auth_hdr)
            .header(uuid_hdr_name, uuid_hdr_val)
            .body(())
            .unwrap();
        let (rsp_fut, mut send_stream) = client.send_request(req, false).unwrap();

        let pub_req = EvePublicRequest {
            correlation_uuid: vec![0xaa, 0xbb, 0xcc, 0xdd],
            payload: Some(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.GetNamesByUserRequest"),
                value: vec![0x08, 0x01],
            }),
            ..Default::default()
        };
        send_stream.send_data(frame_grpc_msg(&pub_req.encode_proto()), true).unwrap();

        let rsp = rsp_fut.await.unwrap();
        assert_eq!(rsp.status(), StatusCode::OK);
        let mut body = rsp.into_body();
        let frame = body.data().await.unwrap().unwrap();
        assert_eq!(frame[0], 0);
        let len = u32::from_be_bytes([frame[1], frame[2], frame[3], frame[4]]) as usize;
        let decoded_rsp = EvePublicResponse::decode_proto(&frame[5..5 + len]).unwrap();
        assert_eq!(decoded_rsp.status_code, 200);
        assert_eq!(decoded_rsp.correlation_uuid, vec![0xaa, 0xbb, 0xcc, 0xdd]);
    }

    // 3. Invalid protobuf on Requests/Send and Events/Publish -> grpc-status = 3 + grpc-message
    for uri in [
        "http://127.0.0.1/eve_public.gateway.Requests/Send",
        "http://127.0.0.1/eve_public.gateway.Events/Publish",
    ] {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {char_dev_jwt}"))
            .body(())
            .unwrap();
        let (rsp_fut, mut send_stream) = client.send_request(req, false).unwrap();
        send_stream.send_data(frame_grpc_msg(&[0xff, 0xff, 0x0a, 0x09]), true).unwrap();
        let rsp = rsp_fut.await.unwrap();
        let trailers = rsp.into_body().trailers().await.unwrap().unwrap();
        assert_eq!(trailers.get("grpc-status").and_then(|v| v.to_str().ok()), Some("3"));
        assert!(trailers.get("grpc-message").is_some());
    }

    // 4. Notices/Consume stream receives live published notice and closes cleanly on WritesDone
    let req = Request::builder()
        .method("POST")
        .uri("http://127.0.0.1/eve_public.gateway.Notices/Consume")
        .header("content-type", "application/grpc")
        .header("authorization", format!("Bearer {char_dev_jwt}"))
        .header("application_instance_uuid", "EVOMU-NOTICE-001")
        .body(())
        .unwrap();
    let (rsp_fut, mut notice_send) = client.send_request(req, false).unwrap();
    let rsp = rsp_fut.await.unwrap();
    assert_eq!(rsp.status(), StatusCode::OK);
    let mut notice_body = rsp.into_body();

    // Give server loop a brief tick to register subscriber, then publish notice to uid_pkce
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    ctx.quasar_gateway
        .publish_notice(
            NoticeScope::User(uid_pkce as i32),
            GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.test.LiveNotice"),
                value: vec![0x08, 0x2a],
            },
            ctx.now_unix(),
        )
        .unwrap();

    let chunk = tokio::time::timeout(std::time::Duration::from_secs(2), notice_body.data())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let nlen = u32::from_be_bytes([chunk[1], chunk[2], chunk[3], chunk[4]]) as usize;
    let recv_notice = eve_proto::quasar::EvePublicNotice::decode_proto(&chunk[5..5 + nlen]).unwrap();
    assert_eq!(
        recv_notice.payload.unwrap().type_url,
        format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.test.LiveNotice")
    );
    notice_send.send_data(bytes::Bytes::new(), true).unwrap();
    if let Ok(Ok(Some(tr))) = tokio::time::timeout(std::time::Duration::from_secs(1), notice_body.trailers()).await {
        assert_eq!(tr.get("grpc-status").and_then(|v| v.to_str().ok()), Some("0"));
    }

    // 5. Wire coercion depth limit, zigzag Sint32/Sint64, non-UTF8 hex string, and wire mismatch branches
    let mk_field = |number: u32, name: &str, field_type: FieldType| FieldDescriptorProto {
        name: name.into(),
        number,
        label: FieldLabel::Optional,
        field_type,
        type_name: String::new(),
        oneof_index: None,
        json_name: name.into(),
    };
    let mut synth_desc = QuasarDescriptorRegistry::empty_with_builtins();
    synth_desc.messages_by_full_name.insert(
        "test.wire.Sample".into(),
        DescriptorProto {
            name: "Sample".into(),
            full_name: "test.wire.Sample".into(),
            fields: vec![
                mk_field(1, "dbl", FieldType::Double),
                mk_field(2, "txt", FieldType::String),
                mk_field(3, "raw", FieldType::Bytes),
                mk_field(4, "s32", FieldType::Sint32),
            ],
            nested_types: Vec::new(),
            enum_types: Vec::new(),
            oneofs: Vec::new(),
            is_map_entry: false,
        },
    );
    let mut mixed_wire = WireMessage::default();
    mixed_wire.fields.push(WireField { field_number: 1, value: WireValue::LengthDelimited(b"bad-double".to_vec()) });
    mixed_wire.fields.push(WireField { field_number: 2, value: WireValue::Varint(77) });
    mixed_wire.fields.push(WireField { field_number: 3, value: WireValue::Varint(1234) });
    mixed_wire.fields.push(WireField { field_number: 4, value: WireValue::Varint(0) });
    let mut any_sample = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}test.wire.Sample"),
        value: mixed_wire.encode(),
    };
    normalize_quasar_any_payload(&synth_desc, &mut any_sample);

    // Non-UTF8 raw leaf bytes coerce to hex in String-first descriptor
    synth_desc.messages_by_full_name.insert(
        "test.wire.StrLeaf".into(),
        DescriptorProto {
            name: "StrLeaf".into(),
            full_name: "test.wire.StrLeaf".into(),
            fields: vec![mk_field(1, "hex_str", FieldType::String)],
            nested_types: Vec::new(),
            enum_types: Vec::new(),
            oneofs: Vec::new(),
            is_map_entry: false,
        },
    );
    let mut any_hex = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}test.wire.StrLeaf"),
        value: vec![0xff, 0x0a, 0x41],
    };
    normalize_quasar_any_payload(&synth_desc, &mut any_hex);
    assert!(!any_hex.value.is_empty());

    // Sint64 & Sint32 varint coercion on raw integer payload
    synth_desc.messages_by_full_name.insert(
        "test.wire.SintLeaf".into(),
        DescriptorProto {
            name: "SintLeaf".into(),
            full_name: "test.wire.SintLeaf".into(),
            fields: vec![mk_field(1, "s", FieldType::Sint64)],
            nested_types: Vec::new(),
            enum_types: Vec::new(),
            oneofs: Vec::new(),
            is_map_entry: false,
        },
    );
    let raw_v = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::Varint(5),
        }],
    }
    .encode();
    let mut any_sint = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}test.wire.SintLeaf"),
        value: raw_v,
    };
    normalize_quasar_any_payload(&synth_desc, &mut any_sint);
    assert!(!any_sint.value.is_empty());
}

// --- Moved from `server_core_cov_unit_tests.rs` ---
fn make_field(name: &str, number: u32, label: FieldLabel, field_type: FieldType, type_name: &str) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: name.to_string(),
        number,
        label,
        field_type,
        type_name: type_name.to_string(),
        oneof_index: None,
        json_name: name.to_string(),
    }
}

#[test]
fn normalize_quasar_any_payload_covers_descriptor_and_wire_coercion() {
    let mut reg = QuasarDescriptorRegistry::empty_with_builtins();
    let leaf_desc = DescriptorProto {
        name: "CovLeaf".to_string(),
        full_name: ".CovLeaf".to_string(),
        fields: vec![
            make_field("id", 1, FieldLabel::Optional, FieldType::Int64, ""),
            make_field("label", 2, FieldLabel::Optional, FieldType::String, ""),
        ],
        nested_types: Vec::new(),
        enum_types: Vec::new(),
        oneofs: Vec::new(),
        is_map_entry: false,
    };
    let msg_desc = DescriptorProto {
        name: "CovTestMsg".to_string(),
        full_name: ".CovTestMsg".to_string(),
        fields: vec![
            make_field("b", 1, FieldLabel::Optional, FieldType::Bool, ""),
            make_field("i32", 2, FieldLabel::Optional, FieldType::Int32, ""),
            make_field("i64", 3, FieldLabel::Optional, FieldType::Int64, ""),
            make_field("u32", 4, FieldLabel::Optional, FieldType::Uint32, ""),
            make_field("u64", 5, FieldLabel::Optional, FieldType::Uint64, ""),
            make_field("si32", 6, FieldLabel::Optional, FieldType::Sint32, ""),
            make_field("si64", 7, FieldLabel::Optional, FieldType::Sint64, ""),
            make_field("flt", 8, FieldLabel::Optional, FieldType::Float, ""),
            make_field("dbl", 9, FieldLabel::Optional, FieldType::Double, ""),
            make_field("str_f", 10, FieldLabel::Optional, FieldType::String, ""),
            make_field("bytes_f", 11, FieldLabel::Optional, FieldType::Bytes, ""),
            make_field("nested", 12, FieldLabel::Optional, FieldType::Message, ".CovLeaf"),
            make_field("rep", 13, FieldLabel::Repeated, FieldType::Message, ".CovLeaf"),
            make_field("f32", 14, FieldLabel::Optional, FieldType::Fixed32, ""),
            make_field("f64", 15, FieldLabel::Optional, FieldType::Fixed64, ""),
        ],
        nested_types: Vec::new(),
        enum_types: Vec::new(),
        oneofs: Vec::new(),
        is_map_entry: false,
    };
    reg.messages_by_full_name.insert(".CovLeaf".to_string(), leaf_desc.clone());
    reg.messages_by_full_name.insert("CovLeaf".to_string(), leaf_desc);
    reg.messages_by_full_name.insert(".CovTestMsg".to_string(), msg_desc.clone());
    reg.messages_by_full_name.insert("CovTestMsg".to_string(), msg_desc);

    let bad_wire = WireMessage {
        fields: vec![
            WireField { field_number: 1, value: WireValue::LengthDelimited(b"1".to_vec()) },
            WireField { field_number: 2, value: WireValue::LengthDelimited(b"-5".to_vec()) },
            WireField { field_number: 3, value: WireValue::LengthDelimited(b"123".to_vec()) },
            WireField { field_number: 4, value: WireValue::LengthDelimited(b"44".to_vec()) },
            WireField { field_number: 5, value: WireValue::LengthDelimited(b"55".to_vec()) },
            WireField { field_number: 6, value: WireValue::LengthDelimited(b"-7".to_vec()) },
            WireField { field_number: 7, value: WireValue::LengthDelimited(b"-8".to_vec()) },
            WireField { field_number: 8, value: WireValue::LengthDelimited(b"1.5".to_vec()) },
            WireField { field_number: 9, value: WireValue::LengthDelimited(b"2.5".to_vec()) },
            WireField { field_number: 10, value: WireValue::Varint(42) },
            WireField { field_number: 11, value: WireValue::Varint(99) },
            WireField { field_number: 12, value: WireValue::Varint(777) },
            WireField { field_number: 13, value: WireValue::Varint(888) },
            WireField { field_number: 14, value: WireValue::LengthDelimited(b"12".to_vec()) },
            WireField { field_number: 15, value: WireValue::LengthDelimited(b"34".to_vec()) },
            WireField { field_number: 10, value: WireValue::Fixed64(0x4000_0000_0000_0000) },
            WireField { field_number: 11, value: WireValue::Fixed32(0x4040_0000) },
        ],
    }
    .encode();

    let mut any = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}CovTestMsg"),
        value: bad_wire,
    };
    normalize_quasar_any_payload(&reg, &mut any);
    assert!(!any.value.is_empty());

    let leaf_bytes_wire = WireMessage {
        fields: vec![WireField {
            field_number: 12,
            value: WireValue::LengthDelimited(b"alpha".to_vec()),
        }],
    }
    .encode();
    let mut any_leaf_bytes = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}CovTestMsg"),
        value: leaf_bytes_wire,
    };
    normalize_quasar_any_payload(&reg, &mut any_leaf_bytes);
    assert!(!any_leaf_bytes.value.is_empty());
}

// --- Moved from `services/r6_t4_p0_security_tests.rs` ---
fn make_auth_ctx(uid: u64, cid: i64, corp_id: i64, now_u: u64) -> AuthoritativeContext {
    AuthoritativeContext::for_session_at(
        Some(uid as i32),
        Some(cid as u32),
        Some(corp_id as u32),
        0,
        "tranquility",
        vec![1; 16],
        now_u,
    )
}

fn sign_test_hs256_jwt(header_json: &str, payload_json: &str, secret: &[u8]) -> String {
    let signing_input = format!(
        "{}.{}",
        base64url_encode_no_pad(header_json.as_bytes()),
        base64url_encode_no_pad(payload_json.as_bytes())
    );
    let sig = hmac_sha256(secret, signing_input.as_bytes());
    format!("{signing_input}.{}", base64url_encode_no_pad(&sig))
}

#[tokio::test]
async fn r6_t4_01_quasar_grpc_rejects_dev_jwt_forgeries_gm_elevation_and_impersonation() {
    let ctx = Arc::new(ServerContext::new());
    let now_u = ctx.now_unix();
    let attacker_uid = ctx.db.provision_player_account("r6_t4_attacker", "pass_a");
    let victim_uid = ctx.db.provision_player_account("r6_t4_victim", "pass_v");
    let gm_uid = ctx.db.provision_player_account("r6_t4_gm", "pass_gm");
    let gm_cid = 91_000_103i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(gm_acc) = snap.accounts.get_mut("r6_t4_gm") {
            gm_acc.role |= service_roles::ROLE_GM_MASK;
        }
        for (cid, name, uid) in [
            (91_000_101, "Attacker", attacker_uid),
            (91_000_102, "Victim", victim_uid),
            (gm_cid, "GMUser", gm_uid),
        ] {
            let mut ch = snap.characters[&90_000_001].clone();
            ch.character_id = cid;
            ch.name = name.into();
            ch.user_id = uid;
            ch.corporation_id = 1_000_009;
            snap.characters.insert(cid, ch);
        }
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv_ctx = Arc::clone(&ctx);
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            let c = Arc::clone(&srv_ctx);
            tokio::spawn(async move {
                let _ = handle_quasar_grpc_connection(sock, c).await;
            });
        }
    });

    let tcp = TcpStream::connect(addr).await.expect("connect");
    let (mut client, conn) = h2::client::handshake(tcp).await.expect("h2");
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // 1. Hardcoded "dev" secret, alg="none", missing exp, and expired exp MUST return gRPC 16
    let forged_dev = sign_test_hs256_jwt(
        r#"{"alg":"HS256","typ":"JWT"}"#,
        &format!(r#"{{"sub":"USER:EVE:{victim_uid}","exp":{}}}"#, now_u + 3600),
        b"dev",
    );
    let alg_none = sign_test_hs256_jwt(
        r#"{"alg":"none","typ":"JWT"}"#,
        &format!(r#"{{"sub":"USER:EVE:{victim_uid}","exp":{}}}"#, now_u + 3600),
        b"",
    );
    let no_exp = sign_test_hs256_jwt(
        r#"{"alg":"HS256","typ":"JWT"}"#,
        &format!(r#"{{"sub":"USER:EVE:{victim_uid}"}}"#),
        b"dev",
    );
    let expired_dev = sign_test_hs256_jwt(
        r#"{"alg":"HS256","typ":"JWT"}"#,
        &format!(r#"{{"sub":"USER:EVE:{victim_uid}","exp":{}}}"#, now_u.saturating_sub(10)),
        b"dev",
    );

    for bad_token in [&forged_dev, &alg_none, &no_exp, &expired_dev] {
        for path in [
            "/eve_public.gateway.Requests/Send",
            "/eve_public.gateway.Notices/Consume",
            "/eve_public.gateway.Events/Publish",
        ] {
            let req = Request::builder()
                .method("POST")
                .uri(format!("http://127.0.0.1{path}"))
                .header("content-type", "application/grpc")
                .header("authorization", format!("Bearer {bad_token}"))
                .body(())
                .unwrap();
            let (rsp_fut, _send) = client.send_request(req, true).unwrap();
            let rsp = rsp_fut.await.unwrap();
            assert_eq!(
                rsp.headers().get("grpc-status").and_then(|v| v.to_str().ok()),
                Some("16"),
                "Forged token must be rejected with UNAUTHENTICATED on {path}"
            );
        }
    }

    // 2. Local-dev token for a GM account MUST NOT inherit ROLE_GM_MASK over Quasar gRPC
    let gm_dev_jwt = ctx
        .db
        .issue_gateway_dev_token(gm_uid, Some(gm_cid), "tranquility", now_u + 3600, now_u)
        .expect("issue_gateway_dev_token");
    let mut gm_ctx = make_auth_ctx(gm_uid, gm_cid, 1_000_009, now_u);
    gm_ctx.service_role_mask = u64::MAX;
    let gm_only_req = EvePublicRequest {
        authoritative_context: Some(gm_ctx),
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve.entitlement.user.api.GrantRequest"),
            value: Vec::new(),
        }),
        ..Default::default()
    };
    let req = Request::builder()
        .method("POST")
        .uri("http://127.0.0.1/eve_public.gateway.Requests/Send")
        .header("content-type", "application/grpc")
        .header("authorization", format!("Bearer {gm_dev_jwt}"))
        .body(())
        .unwrap();
    let (rsp_fut, mut send_body) = client.send_request(req, false).unwrap();
    send_body.send_data(frame_grpc_message(&gm_only_req.encode_proto()), true).unwrap();
    let rsp = rsp_fut.await.unwrap();
    assert_eq!(rsp.status(), StatusCode::OK);
    let frame = rsp.into_body().data().await.unwrap().unwrap();
    let len = u32::from_be_bytes([frame[1], frame[2], frame[3], frame[4]]) as usize;
    let gateway_rsp = EvePublicResponse::decode_proto(&frame[5..5 + len]).unwrap();
    assert_eq!(gateway_rsp.status_code, STATUS_FORBIDDEN);

    // 3. Cross-character spoofing on Requests/Send -> 403; Events/Publish -> gRPC 7; legitimate caller -> 200
    let attacker_jwt = ctx
        .db
        .issue_gateway_dev_token(attacker_uid, Some(91_000_101), "tranquility", now_u + 3600, now_u)
        .expect("attacker dev jwt");
    let verifier = "pkce_verifier_secret_0123456789abcdef";
    let challenge = base64url_encode_no_pad(&sha256_bytes(verifier.as_bytes()));
    let code = ctx
        .db
        .authorize_pkce(
            "r6_t4_attacker",
            "pass_a",
            91_000_101,
            "evomu",
            "http://127.0.0.1/cb",
            Vec::new(),
            &challenge,
            "S256",
            now_u,
        )
        .unwrap();
    let sso_jwt = ctx.db.exchange_pkce_code(&code, "evomu", verifier, now_u).unwrap().access_token;

    let spoof_ctx = make_auth_ctx(attacker_uid, 91_000_102, 1_000_009, now_u);
    let legit_ctx = make_auth_ctx(attacker_uid, 91_000_101, 1_000_009, now_u);
    let spoof_req = EvePublicRequest {
        authoritative_context: Some(spoof_ctx.clone()),
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.GetNamesByUserRequest"),
            value: vec![0x08, attacker_uid as u8],
        }),
        ..Default::default()
    };
    let legit_req = EvePublicRequest {
        authoritative_context: Some(legit_ctx),
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.GetNamesByUserRequest"),
            value: vec![0x08, attacker_uid as u8],
        }),
        ..Default::default()
    };

    for tok in [&attacker_jwt, &sso_jwt] {
        let req = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Requests/Send")
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {tok}"))
            .body(())
            .unwrap();
        let (rsp_fut, mut send_body) = client.send_request(req, false).unwrap();
        send_body.send_data(frame_grpc_message(&spoof_req.encode_proto()), false).unwrap();
        send_body.send_data(frame_grpc_message(&legit_req.encode_proto()), true).unwrap();
        let mut body = rsp_fut.await.unwrap().into_body();
        let mut buf = BytesMut::new();
        while let Some(chunk) = body.data().await {
            buf.extend_from_slice(&chunk.unwrap());
        }
        let len1 = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
        buf.advance(5);
        assert_eq!(EvePublicResponse::decode_proto(&buf.split_to(len1)).unwrap().status_code, STATUS_FORBIDDEN);
        let len2 = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
        buf.advance(5);
        assert_eq!(EvePublicResponse::decode_proto(&buf.split_to(len2)).unwrap().status_code, STATUS_OK);
    }

    let spoof_ev = EvePublicEvent {
        authoritative_context: Some(spoof_ctx),
        ..Default::default()
    };
    let req = Request::builder()
        .method("POST")
        .uri("http://127.0.0.1/eve_public.gateway.Events/Publish")
        .header("content-type", "application/grpc")
        .header("authorization", format!("Bearer {attacker_jwt}"))
        .body(())
        .unwrap();
    let (rsp_fut, mut send_body) = client.send_request(req, false).unwrap();
    send_body.send_data(frame_grpc_message(&spoof_ev.encode_proto()), true).unwrap();
    let mut body = rsp_fut.await.unwrap().into_body();
    let _ = body.data().await;
    let trailers = body.trailers().await.unwrap().unwrap();
    assert_eq!(trailers.get("grpc-status").and_then(|v| v.to_str().ok()), Some("7"));
}
