//! Tests for [`crate::router::slash_registry`] enforcing 1-to-1 bijection between advertised
//! remote slash commands, role enforcement, `/help` output, central dispatcher routing, and
//! shrink-only legacy leading-slash prefix parsing outside the canonical registry (`#1193`).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

fn auth_session(uid: u64, cid: i64, corp_id: i64, sys_id: u32) -> SessionState {
    let mut s = SessionState::new(100);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Strips trailing inline `#[cfg(test)]` test modules so source checks scan only production code.
fn production_prefix(src: &str) -> &str {
    for marker in ["\n#[cfg(test)]\nmod ", "\n#[cfg(test)] #[path"] {
        if let Some(idx) = src.find(marker) {
            return &src[..idx];
        }
    }
    src
}

fn read_server_or_social_src(rel: &str) -> String {
    let server_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let primary = server_root.join(rel);
    if primary.exists() {
        return fs::read_to_string(&primary).expect(rel);
    }
    let crates_dir = server_root
        .parent()
        .and_then(Path::parent)
        .expect("crates dir");
    for krate in ["eve-server-economy", "eve-server-social"] {
        let cand = crates_dir.join(krate).join("src").join(rel);
        if cand.exists() {
            return fs::read_to_string(&cand)
                .unwrap_or_else(|e| panic!("read {rel} from {krate}: {e}"));
        }
    }
    panic!("read {rel}: missing from eve-server, eve-server-economy, and eve-server-social")
}

#[test]
fn slash_registry_bijection_no_duplicates_and_handler_binding_ratchet() {
    let all = all_remote_slash_commands();
    assert_eq!(all.len(), 27, "expected exact 27 built-in eve-server advertised slash commands");
    assert!(
        all.windows(2).all(|w| w[0] < w[1]),
        "advertised slash command list must remain sorted and strictly unique"
    );

    let full_mask = u64::MAX;
    let derived_all = remote_slash_commands_for_role(full_mask);
    assert_eq!(derived_all.as_slice(), all);

    assert_eq!(PENDING_SLASH_HANDLER_COUNT, 0);
    assert_eq!(SLASH_COMMAND_REGISTRY.len(), all.len());
    for bound in [
        "achievements",
        "advancetime",
        "campaign",
        "chatban",
        "chatunban",
        "cleartimers",
        "completeindustry",
        "completeskills",
        "fastcheckout",
        "fastforward",
        "ff",
        "finishjobs",
        "finishskills",
        "finishstructure",
        "fwcapture",
        "industrytimer",
        "operation",
        "pd",
        "setomega",
        "setunderage",
        "shutdown",
        "spawnanomaly",
        "structure",
        "structuretimer",
        "survey",
        "trainskills",
        "upwelltimer",
    ] {
        assert!(
            lookup_slash_entry(bound).is_some(),
            "Built-in command '/{bound}' must be registered in SLASH_COMMAND_REGISTRY"
        );
    }
    assert!(matches!(
        lookup_slash_entry("pd").map(|e| e.handler),
        Some(SlashHandler::Sync(_))
    ));
    for async_core in ["advancetime", "fastforward", "ff"] {
        assert!(
            matches!(
                lookup_slash_entry(async_core).map(|e| e.handler),
                Some(SlashHandler::Async(_))
            ),
            "Built-in async command '/{async_core}' must bind SlashHandler::Async"
        );
    }

    let mut seen_names = HashSet::new();
    let mut advertised_count = 0usize;
    for entry in SLASH_COMMAND_REGISTRY {
        assert!(!entry.name.is_empty(), "empty slash command name in registry");
        assert!(
            entry.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "slash command name '{}' must be lowercase ASCII alphanumeric",
            entry.name
        );
        assert!(
            seen_names.insert(entry.name),
            "duplicate slash command name '{}' in SLASH_COMMAND_REGISTRY",
            entry.name
        );
        for &alias in entry.aliases {
            assert!(
                seen_names.insert(alias),
                "alias '{}' collides with another registry name/alias",
                alias
            );
        }
        assert!(
            entry.usage.starts_with('/'),
            "usage for '{}' must start with '/'",
            entry.name
        );
        assert!(
            !entry.description.is_empty(),
            "description for '{}' must not be empty",
            entry.name
        );
        assert_ne!(
            entry.min_role, 0,
            "slash command '{}' must have a non-zero required role mask",
            entry.name
        );
        if entry.advertised {
            advertised_count += 1;
        }
        let with_slash = format!("/{}", entry.name);
        assert_eq!(
            lookup_slash_entry(&with_slash).map(|e| e.name),
            Some(entry.name)
        );
        assert_eq!(
            lookup_slash_entry_icase(&entry.name.to_ascii_uppercase()).map(|e| e.name),
            Some(entry.name)
        );
        assert_eq!(slash_command_usage(entry.name), entry.detailed_usage);
        assert_eq!(slash_command_usage(&with_slash), entry.detailed_usage);
    }
    assert_eq!(advertised_count, all.len());
}

#[test]
fn slash_registry_role_enforcement_and_help_parity() {
    let qa_gm = service_roles::ROLE_QA | service_roles::ROLE_GM_MASK;
    let structure_gm = service_roles::ROLE_ADMIN | service_roles::ROLE_GMH | service_roles::ROLE_GML;

    assert_eq!(
        required_slash_role("/"),
        service_roles::ROLE_QA
            | service_roles::ROLE_SPAWN
            | service_roles::ROLE_ROLEADMIN
            | service_roles::ROLE_GM_MASK
    );
    assert_eq!(required_slash_role(""), service_roles::ROLE_GM_MASK);
    assert_eq!(required_slash_role("/survey status"), qa_gm);
    assert_eq!(required_slash_role("/structure state 1001 110"), structure_gm);
    assert_eq!(required_slash_role("/achievements reset"), service_roles::ROLE_GM_MASK);
    assert_eq!(required_slash_role("/advancetime 60"), service_roles::ROLE_GM_MASK);
    assert_eq!(required_slash_role("/pd config 100 200 100 10 5"), service_roles::ROLE_GM_MASK);

    assert_eq!(
        format_remote_command_list_reason(service_roles::ROLE_PLAYER),
        "Commands: []"
    );
    let gm_reason = format_remote_command_list_reason(service_roles::ROLE_GM_MASK);
    assert!(gm_reason.starts_with("Commands: ['"));
    assert!(gm_reason.contains("'achievements'"));
    assert!(gm_reason.contains("'structure'"));
    assert!(!gm_reason.contains("'/achievements'"));

    let help_all = format_slash_help(service_roles::ROLE_GM_MASK, None);
    assert!(help_all.starts_with("Available slash commands (27): "));
    assert!(!help_all.contains('\n'));
    assert!(format_slash_help(service_roles::ROLE_GM_MASK, Some("/pd")).contains("/pd"));
    assert!(format_slash_help(service_roles::ROLE_GM_MASK, Some("achievements"))
        .contains("no detailed usage entry"));
    assert!(format_slash_help(service_roles::ROLE_GMS, Some("structure"))
        .contains("requires a higher role"));
    assert!(format_slash_help(service_roles::ROLE_GM_MASK, Some("nonexistent_cmd"))
        .contains("Unknown slash command '/nonexistent_cmd'"));
}

#[test]
fn slash_invocation_parser_and_central_dispatcher_routing() {
    assert!(is_slash_command("  /heal"));
    assert!(!is_slash_command("heal"));
    assert!(is_slash_list_query(" / "));
    assert!(!is_slash_list_query("/help"));

    let inv = parse_slash_invocation("  /WHOAMI  foo bar ").expect("invocation");
    assert_eq!(inv.raw, "/WHOAMI  foo bar");
    assert_eq!(inv.head_raw, "WHOAMI");
    assert_eq!(inv.head_lower, "whoami");
    assert_eq!(inv.rest, "foo bar");
    assert!(inv.had_whitespace_after_head);
    assert_eq!(
        parse_slash_invocation("/setomega").map(|i| i.had_whitespace_after_head),
        Some(false)
    );
    assert!(parse_slash_invocation("not_a_slash").is_none());

    let ctx = test_ctx();
    let demo_uid = ctx
        .db
        .with_snapshot(|s| s.accounts.values().next().map(|a| a.user_id))
        .expect("seeded account");
    let mut sess = auth_session(demo_uid, 90_000_001, 1_000_009, 30_000_142);

    // List query parity on both services.
    sess.role = service_roles::ROLE_PLAYER;
    for svc in ["slash", "publicQaToolsServer"] {
        let SlashDispatchOutcome::Handled(Err(err)) =
            dispatch_slash_command(&ctx, &sess, svc, &[PyRep::String("/".into())])
        else {
            panic!("expected Handled Err for '/' on {svc}");
        };
        if svc == "publicQaToolsServer" {
            assert_eq!(err.code, "InsufficientRole"); // rpc-lint: allow MachoNet error code assertion
        } else {
            assert_eq!(err.code, "SlashError");
            assert_eq!(err.message, "Commands: []");
        }
    }

    // Unknown and unprivileged rejections happen centrally at the dispatcher.
    let SlashDispatchOutcome::Handled(Err(role_err)) =
        dispatch_slash_command(&ctx, &sess, "slash", &[PyRep::String("/pd bonus 5".into())])
    else {
        panic!("expected InsufficientRole");
    };
    assert_eq!(role_err.code, "InsufficientRole"); // rpc-lint: allow MachoNet error code assertion

    sess.role = service_roles::ROLE_GM_MASK;
    for bad in ["/does_not_exist_cmd", "plain chat line"] {
        let SlashDispatchOutcome::Handled(Err(unk)) =
            dispatch_slash_command(&ctx, &sess, "slash", &[PyRep::String(bad.into())])
        else {
            panic!("expected UnknownSlashCommand for {bad}");
        };
        assert_eq!(unk.code, "UnknownSlashCommand"); // rpc-lint: allow MachoNet error code assertion
    }

    let SlashDispatchOutcome::Handled(Err(struct_err)) = dispatch_slash_command(
        &ctx,
        &sess,
        "slash",
        &[PyRep::String("/STRUCTURE state".into())],
    ) else {
        panic!("expected Handled Err for malformed /STRUCTURE state");
    };
    assert_eq!(struct_err.code, "InvalidSlashArgument"); // rpc-lint: allow MachoNet error code assertion

    for async_cmd in ["/advancetime 60", "/fastforward 60", "/ff 60"] {
        assert!(
            matches!(
                dispatch_slash_command(
                    &ctx,
                    &sess,
                    "slash",
                    &[PyRep::String(async_cmd.into())],
                ),
                SlashDispatchOutcome::RequiresAsync
            ),
            "expected RequiresAsync on sync fast-path for {async_cmd}"
        );
    }

    // Bound Batch-1 rows execute cleanly via central dispatch.
    let SlashDispatchOutcome::Handled(Ok(pd_rep)) = dispatch_slash_command(
        &ctx,
        &sess,
        "slash",
        &[PyRep::String("/pd config 100 200 100 10 5".into())],
    ) else {
        panic!("expected Handled Ok for /pd");
    };
    assert_eq!(pd_rep.dict_get("configured"), Some(&PyRep::Bool(true)));

    let SlashDispatchOutcome::Handled(Ok(op_rep)) = dispatch_slash_command(
        &ctx,
        &sess,
        "publicQaToolsServer",
        &[PyRep::String("/operation reveal_ui".into())],
    ) else {
        panic!("expected Handled Ok for /operation");
    };
    assert_eq!(op_rep, PyRep::Bool(true));

    let SlashDispatchOutcome::Handled(Ok(survey_rep)) = dispatch_slash_command(
        &ctx,
        &sess,
        "slash",
        &[PyRep::String("/survey schedule 9901 3600 34:5".into())],
    ) else {
        panic!("expected Handled Ok for /survey");
    };
    assert_eq!(survey_rep.dict_get("surveyID"), Some(&PyRep::Integer(9901)));

    let SlashDispatchOutcome::Handled(Ok(underage_rep)) = dispatch_slash_command(
        &ctx,
        &sess,
        "slash",
        &[PyRep::String(format!("/setunderage {demo_uid} true"))],
    ) else {
        panic!("expected Handled Ok for /setunderage");
    };
    assert_eq!(underage_rep.dict_get("underage"), Some(&PyRep::Bool(true)));

    let SlashDispatchOutcome::Handled(Err(omega_err)) = dispatch_slash_command(
        &ctx,
        &sess,
        "slash",
        &[PyRep::String("/setomega 999999999 100".into())],
    ) else {
        panic!("expected AccountNotFound for /setomega");
    };
    assert_eq!(omega_err.code, "AccountNotFound"); // rpc-lint: allow MachoNet error code assertion
}

#[test]
fn shrink_only_legacy_slash_prefix_parsing_outside_registry() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root from CARGO_MANIFEST_DIR");
    let roots = eve_testkit::workspace_layout::server_source_roots(workspace_root)
        .unwrap_or_else(|e| panic!("discover server source roots: {e}"));
    assert!(!roots.is_empty(), "expected server-family crate source roots");

    // Canonical registry + HTTP URL route handlers (never slash commands).
    let exempt_rel_paths: HashSet<&str> = [
        "bug_reporting.rs",
        "esi/router.rs",
        "router/slash_registry.rs",
        "sso.rs",
    ]
    .into_iter()
    .collect();

    // All GM slash command parsing now routes through `slash_registry`; 0 legacy
    // leading-slash prefix chains or `strip_slash_command*` helpers remain.
    let shrink_only_max_by_file: BTreeMap<String, usize> = BTreeMap::new();

    let mut observed: BTreeMap<String, usize> = BTreeMap::new();
    let mut unexpected_violations = Vec::new();
    let mut scanned_files = 0usize;
    for root in &roots {
        let mut files = Vec::new();
        collect_rs_files(&root.src_dir, &mut files);
        files.sort();

        for path in files {
            let Ok(rel) = path.strip_prefix(&root.src_dir) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let fname = rel_str.rsplit('/').next().unwrap_or(rel_str.as_str());
            if rel_str.starts_with("tests/")
                || rel_str.contains("/tests/")
                || fname == "tests.rs"
                || fname.ends_with("_tests.rs")
                || fname.ends_with("_test.rs")
                || exempt_rel_paths.contains(rel_str.as_str())
            {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            scanned_files += 1;
            let display_rel = root.ratchet_key_for_src_rel(&rel_str);
            let prod = production_prefix(&raw);
            let mut file_hits = 0usize;
            for (idx, line) in prod.lines().enumerate() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("//") {
                    continue;
                }
                if line.contains("strip_prefix(\"/")
                    || line.contains("starts_with(\"/")
                    || line.contains("strip_slash_command")
                {
                    file_hits += 1;
                    if eve_testkit::workspace_layout::lookup_baseline_count(
                        &shrink_only_max_by_file,
                        &display_rel,
                        Some("crates/eve-server/src/"),
                    )
                    .is_none()
                    {
                        unexpected_violations.push(format!("{display_rel}:{}: {trimmed}", idx + 1));
                    }
                }
            }
            if file_hits > 0 {
                observed.insert(display_rel, file_hits);
            }
        }
    }
    assert!(
        scanned_files > 0,
        "expected production files across server-family crates"
    );

    assert!(
        unexpected_violations.is_empty(),
        "found unmigrated leading-slash prefix checks outside deferred Track 1 chains:\n{}",
        unexpected_violations.join("\n")
    );
    assert!(
        shrink_only_max_by_file.is_empty() && observed.is_empty(),
        "expected 0 legacy slash prefix parse sites remaining, got {observed:?}"
    );
    for (rel, max_hits) in &shrink_only_max_by_file {
        let actual = observed.get(rel).copied().unwrap_or(0);
        assert!(
            actual <= *max_hits,
            "shrink-only slash prefix parse regression in {rel}: actual={actual} > max={max_hits}"
        );
    }
}

#[test]
fn slash_case_insensitive_role_policy_and_structure_gm_parity() {
    assert_eq!(required_slash_role("/structure state 1001 110"), ROLE_STRUCTURE_GM);
    assert_eq!(required_slash_role("/STRUCTURE state 1001 110"), ROLE_STRUCTURE_GM);
    assert_eq!(required_slash_role("/Structure state 1001 110"), ROLE_STRUCTURE_GM);
    assert_ne!(ROLE_STRUCTURE_GM, service_roles::ROLE_GM_MASK);
    assert_eq!(
        service_roles::ROLE_GML & ROLE_HIGH_GM,
        0,
        "ROLE_GML must not satisfy ROLE_HIGH_GM gate"
    );
    assert_eq!(
        service_roles::ROLE_GMS & ROLE_STRUCTURE_GM,
        0,
        "ROLE_GMS must not satisfy /structure ROLE_STRUCTURE_GM gate"
    );
    assert_eq!(
        service_roles::ROLE_WORLDMOD & ROLE_STRUCTURE_GM,
        0,
        "ROLE_WORLDMOD must not satisfy /structure ROLE_STRUCTURE_GM gate"
    );
}

async fn exec_slash_async(
    ctx: &crate::router::ServerContext,
    sess: &mut eve_machonet::SessionState,
    svc: &str,
    cmd: &str,
) -> Result<PyRep, BridgeRpcError> {
    dispatch_slash_command_async(ctx, sess, svc, &[PyRep::String(cmd.into())]).await
}

#[tokio::test]
async fn slash_registry_batch3_gm_tools_and_notify_emitters_parity() {
    let ctx = test_ctx();
    let demo_uid = ctx
        .db
        .with_snapshot(|s| s.accounts.values().next().map(|a| a.user_id))
        .expect("seeded account");
    let cid = 90_000_001_i64;
    let ship_id = ctx
        .db
        .with_snapshot(|s| s.characters.get(&cid).map(|c| c.active_ship_id))
        .unwrap_or(0);
    let mut sess = auth_session(demo_uid, cid, 98_000_001, 30_000_142);
    if ship_id > 0 {
        sess.ship_id = Some(ship_id);
    }
    sess.role = service_roles::ROLE_GM_MASK
        | service_roles::ROLE_SPAWN
        | service_roles::ROLE_QA
        | service_roles::ROLE_ADMIN;

    // 1. Derived role matches legacy auth_cache policy + case/whitespace gates for eve-server commands.
    for cmd in [
        "/achievements reset",
        "/advancetime 60",
        "/campaign enroll 1",
        "/chatban 90000001 60",
        "/chatunban 90000001",
        "/cleartimers",
        "/completeindustry",
        "/completeskills",
        "/fastcheckout 1",
        "/FastCheckout 1",
        "/fastforward 60",
        "/ff 60",
        "/finishjobs",
        "/finishskills",
        "/finishstructure",
        "/fwcapture 30000142 100",
        "/industrytimer",
        "/shutdown cancel",
        "/spawnanomaly",
        "/structure state 1001 110",
        "/STRUCTURE state 1001 110",
        "/structuretimer",
        "/trainskills",
        "/upwelltimer",
    ] {
        assert_ne!(required_slash_role(cmd), 0, "expected non-zero role for '{cmd}'");
    }
    for bad in ["/achievements", "/campaign", "/shutdown"] {
        let err = exec_slash_async(&ctx, &mut sess, "slash", bad)
            .await
            .expect_err("must return UnknownSlashCommand");
        assert_eq!(err.code, "UnknownSlashCommand", "{bad}"); // rpc-lint: allow MachoNet error code assertion
    }

    // 2. Narrower role gates: ROLE_QA and ROLE_STRUCTURE_GM.
    let mut qa_sess = auth_session(demo_uid, cid, 98_000_001, 30_000_142);
    qa_sess.role = service_roles::ROLE_QA;
    assert!(
        exec_slash_async(&ctx, &mut qa_sess, "publicQaToolsServer", "/survey schedule 99001 300")
            .await
            .is_ok()
    );
    let qa_ff_err = exec_slash_async(&ctx, &mut qa_sess, "publicQaToolsServer", "/ff 10")
        .await
        .expect_err("ROLE_QA must be denied /ff");
    assert_eq!(qa_ff_err.code, "InsufficientRole"); // rpc-lint: allow MachoNet error code assertion

    let mut gms_sess = auth_session(demo_uid, cid, 98_000_001, 30_000_142);
    gms_sess.role = service_roles::ROLE_GMS;
    let struct_role_err = exec_slash_async(&ctx, &mut gms_sess, "slash", "/STRUCTURE state 1001 110")
        .await
        .expect_err("ROLE_GMS must be denied /STRUCTURE");
    assert_eq!(struct_role_err.code, "InsufficientRole"); // rpc-lint: allow MachoNet error code assertion

    // 3. End-to-end registry execution for eve-server non-social slash handlers.
    let campaign_id = ctx
        .sde
        .load_cfsd_nested("res:/staticdata/seasonalcampaignsloginrewards.fsdbinary")
        .ok()
        .and_then(|raw| raw.keys().filter_map(|k| k.parse::<i64>().ok()).min())
        .unwrap_or(1);
    let enroll_cmd = format!("/Campaign Enroll {campaign_id}");
    for ok_cmd in [
        "/Achievements Reset",
        "/ChatBan 90000002 60",
        "/ChatUnban 90000002",
        enroll_cmd.as_str(),
        "/Shutdown Cancel",
        "/FastCheckout 1",
        "/SpawnAnomaly",
        "/FwCapture 30000142 100",
        "/AdvanceTime 30",
        "/FastForward 15",
        "/FF 10",
        "/CompleteSkills",
        "/TrainSkills",
        "/FinishSkills",
        "/UpwellTimer",
        "/StructureTimer",
        "/FinishStructure",
        "/CompleteIndustry",
        "/FinishJobs",
        "/IndustryTimer",
        "/ClearTimers",
    ] {
        assert!(exec_slash_async(&ctx, &mut sess, "slash", ok_cmd).await.is_ok(), "{ok_cmd}");
    }
}

#[test]
fn typed_giveisk_and_setskill_argument_parsers_enforce_contract() {
    let caller_cid = 90_000_001_i64;

    // GiveIskArgs valid forms
    assert_eq!(
        GiveIskArgs::parse(caller_cid, "2500").expect("plain amount"),
        GiveIskArgs {
            target_char_id: caller_cid,
            amount_cents: eve_db::IskCents::from_isk(2_500),
        }
    );
    assert_eq!(
        GiveIskArgs::parse(caller_cid, "  me   1000  ").expect("me target"),
        GiveIskArgs {
            target_char_id: caller_cid,
            amount_cents: eve_db::IskCents::from_isk(1_000),
        }
    );
    assert_eq!(
        GiveIskArgs::parse(caller_cid, "SELF 42").expect("self target"),
        GiveIskArgs {
            target_char_id: caller_cid,
            amount_cents: eve_db::IskCents::from_isk(42),
        }
    );
    assert_eq!(
        GiveIskArgs::parse(caller_cid, "90000002 500").expect("explicit char id"),
        GiveIskArgs {
            target_char_id: 90_000_002,
            amount_cents: eve_db::IskCents::from_isk(500),
        }
    );

    for bad in [
        "",
        "   ",
        "me",
        "0 100",
        "-1 100",
        "badtarget 100",
        "100 200 300",
        "10.5",
        "notanumber",
        "0",
        "-5",
        "me -5",
    ] {
        let err = GiveIskArgs::parse(caller_cid, bad)
            .expect_err(&format!("expected GiveIskArgs::parse({bad:?}) to reject"));
        assert_eq!(err.code, "InvalidSlashArgument", "for {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(ClientError::User {
                key: UserErrorKey::SlashError,
                ..
            })
        ));
    }

    let overflow_err = GiveIskArgs::parse(caller_cid, "922337203685477580")
        .expect_err("cent multiplication overflow must reject");
    assert_eq!(overflow_err.code, "BalanceOverflow");
    assert!(matches!(
        overflow_err.client_error.as_deref(),
        Some(ClientError::User {
            key: UserErrorKey::SlashError,
            ..
        })
    ));

    // SetSkillArgs valid forms
    assert_eq!(
        SetSkillArgs::parse(caller_cid, "3300 5").expect("plain skill"),
        SetSkillArgs {
            target_char_id: caller_cid,
            skill_type_id: 3300,
            level: 5,
        }
    );
    assert_eq!(
        SetSkillArgs::parse(caller_cid, " me 3300 0 ").expect("me level 0"),
        SetSkillArgs {
            target_char_id: caller_cid,
            skill_type_id: 3300,
            level: 0,
        }
    );
    assert_eq!(
        SetSkillArgs::parse(caller_cid, "SELF 3333 3").expect("self level 3"),
        SetSkillArgs {
            target_char_id: caller_cid,
            skill_type_id: 3333,
            level: 3,
        }
    );
    assert_eq!(
        SetSkillArgs::parse(caller_cid, "90000002 3300 4").expect("explicit target"),
        SetSkillArgs {
            target_char_id: 90_000_002,
            skill_type_id: 3300,
            level: 4,
        }
    );

    for bad in [
        "",
        "3300",
        "0 3300 3",
        "-7 3300 3",
        "badtarget 3300 3",
        "3300 3 extra",
        "0 3",
        "notanid 3",
        "3300 -1",
        "3300 6",
        "3300 five",
    ] {
        let err = SetSkillArgs::parse(caller_cid, bad)
            .expect_err(&format!("expected SetSkillArgs::parse({bad:?}) to reject"));
        assert_eq!(err.code, "InvalidSlashArgument", "for {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(ClientError::User {
                key: UserErrorKey::SlashError,
                ..
            })
        ));
    }
}

#[test]
fn track2_wallet_and_skill_domain_parity_source_guard() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    // 1. No `domain/gm_*.rs` shadow domain files exist; shared domain ops must live in real domains.
    let domain_entries = fs::read_dir(src_root.join("domain")).expect("read src/domain");
    for entry in domain_entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        assert!(
            !name_str.starts_with("gm_"),
            "forbidden GM-only domain module: domain/{name_str}"
        );
    }

    // 2. `character_gm_auth_slash.rs` delegates `/giveisk` and `/giveskill`/`/setskill` to shared domain ops
    //    and retains zero direct wallet balance or trained-skill table mutations.
    let auth_raw = read_server_or_social_src("services/character_gm_auth_slash.rs");
    let auth_prod = production_prefix(&auth_raw);
    for forbidden in [
        "reconcile_skill_queue_after_set_skill",
        "ch.balance =",
        "snap.skills",
        "skills_map.insert",
        "skills_map.remove",
        "ch.skill_points =",
    ] {
        assert!(
            !auth_prod.contains(forbidden),
            "services/auth_cache.rs production code must not contain raw table edit `{forbidden}`"
        );
    }
    assert!(
        auth_prod.contains("credit_character_reward_tx("),
        "dispatch_giveisk_slash must route through domain::career_goals::credit_character_reward_tx"
    );
    assert!(
        auth_prod.contains("set_character_skill_level("),
        "dispatch_setskill_slash must route through domain::skills::set_character_skill_level"
    );

    // 3. Shared domain functions have genuine non-GM gameplay callers.
    for rel in [
        "services/quasar_daily_goals.rs",
        "services/quasar_career_goals.rs",
    ] {
        let raw = fs::read_to_string(src_root.join(rel)).expect(rel);
        assert!(
            production_prefix(&raw).contains("credit_character_reward_tx("),
            "{rel} must call shared domain::career_goals::credit_character_reward_tx"
        );
    }

    let char_skills_raw = read_server_or_social_src("services/character_skills.rs");
    let char_skills_prod = production_prefix(&char_skills_raw);
    assert!(
        char_skills_prod.contains("apply_free_skill_points_to_skill("),
        "character_skills.rs must call domain::skills::apply_free_skill_points_to_skill"
    );
    assert!(
        char_skills_prod.contains("apply_character_skill_update_in_snap("),
        "character_skills.rs must call domain::skills::apply_character_skill_update_in_snap"
    );

    for rel in [
        "services/character_skills_helpers.rs",
        "services/character_skill_ops.rs",
    ] {
        let raw = read_server_or_social_src(rel);
        assert!(
            production_prefix(&raw).contains("apply_character_skill_update_in_snap("),
            "{rel} must call shared domain::skills::apply_character_skill_update_in_snap"
        );
    }
}

#[test]
fn typed_giveitem_argument_parser_enforces_contract() {
    let caller_cid = 90_000_001_i64;
    let other_cid = 90_000_002_i64;
    let ctx = test_ctx();

    assert_eq!(
        GiveItemArgs::parse(caller_cid, "34").expect("single typeID"),
        GiveItemArgs::Explicit {
            target_char_id: caller_cid,
            type_id: 34,
            quantity: 1,
        }
    );
    assert_eq!(
        GiveItemArgs::parse(caller_cid, " me 34 ").expect("me typeID"),
        GiveItemArgs::Explicit {
            target_char_id: caller_cid,
            type_id: 34,
            quantity: 1,
        }
    );
    assert_eq!(
        GiveItemArgs::parse(caller_cid, "SELF 587").expect("self ship"),
        GiveItemArgs::Explicit {
            target_char_id: caller_cid,
            type_id: 587,
            quantity: 1,
        }
    );
    assert_eq!(
        GiveItemArgs::parse(caller_cid, "90000002 34 50").expect("explicit target qty"),
        GiveItemArgs::Explicit {
            target_char_id: other_cid,
            type_id: 34,
            quantity: 50,
        }
    );
    assert_eq!(
        GiveItemArgs::parse(caller_cid, "ME 484 2").expect("me typeID qty"),
        GiveItemArgs::Explicit {
            target_char_id: caller_cid,
            type_id: 484,
            quantity: 2,
        }
    );

    assert_eq!(
        GiveItemArgs::parse(caller_cid, "34 50")
            .unwrap()
            .resolve(&ctx.sde, |id| id == other_cid)
            .expect("typeID qty"),
        ResolvedGiveItemArgs {
            target_char_id: caller_cid,
            type_id: 34,
            quantity: 50,
        }
    );
    assert_eq!(
        GiveItemArgs::parse(caller_cid, "90000002 34")
            .unwrap()
            .resolve(&ctx.sde, |id| id == other_cid)
            .expect("charID typeID"),
        ResolvedGiveItemArgs {
            target_char_id: other_cid,
            type_id: 34,
            quantity: 1,
        }
    );
    assert_eq!(
        GiveItemArgs::parse(caller_cid, "999999999 1")
            .unwrap()
            .resolve(&ctx.sde, |id| id == other_cid)
            .expect("unknown typeID with non-type qty"),
        ResolvedGiveItemArgs {
            target_char_id: caller_cid,
            type_id: 999_999_999,
            quantity: 1,
        }
    );
    let missing_char = GiveItemArgs::parse(caller_cid, "999888777 34")
        .unwrap()
        .resolve(&ctx.sde, |id| id == other_cid)
        .expect_err("unknown charID with valid SDE typeID must fail");
    assert_eq!(missing_char.code, "CharacterNotFound");
    assert_eq!(missing_char.message, "Character 999888777 not found");
    assert!(missing_char.client_error.is_none());

    for bad in [
        "",
        "   ",
        "0",
        "-5",
        "notatype",
        "badtarget 34",
        "badtarget 34 5",
        "0 34 5",
        "-1 34 5",
        "90000002 0 5",
        "90000002 badtype 5",
        "90000002 34 0",
        "90000002 34 -3",
        "34 0",
        "34 -2",
        "me 0",
        "me badtype",
        "1 2 3 4",
    ] {
        let err = GiveItemArgs::parse(caller_cid, bad)
            .expect_err(&format!("expected GiveItemArgs::parse({bad:?}) to reject"));
        assert_eq!(err.code, "InvalidSlashArgument", "for {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(ClientError::User {
                key: UserErrorKey::SlashError,
                ..
            })
        ));
    }
}

#[test]
fn track2_items_domain_parity_source_guard() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    // 1. `character_gm_auth_slash.rs` routes `/giveitem` and `/createitem` through `domain::items`
    //    with zero raw `snap.items.insert` or `InventoryItemRecord` construction.
    let auth_raw = read_server_or_social_src("services/character_gm_auth_slash.rs");
    let auth_prod = production_prefix(&auth_raw);
    for forbidden in [
        "handle_slash_give_item",
        "snap.items.insert",
        "InventoryItemRecord",
    ] {
        assert!(
            !auth_prod.contains(forbidden),
            "services/auth_cache.rs production code must not contain `{forbidden}`"
        );
    }
    assert!(
        auth_prod.contains("grant_character_item_tx("),
        "dispatch_giveitem_slash must route through domain::items::grant_character_item_tx"
    );

    // 2. `domain/items.rs` delegates storage to `eve_db::WorldStateSnapshot::mint_inventory_item_with_id_in_snap`
    //    and relies on commit ChangeSet delta projection without hand-written notifications.
    let items_raw = fs::read_to_string(src_root.join("domain/items.rs")).expect("domain/items.rs");
    let items_prod = production_prefix(&items_raw);
    assert!(items_prod.contains("mint_inventory_item_with_id_in_snap("));
    assert!(!items_prod.contains("items.insert("));
    assert!(!items_prod.contains("emit_"));
    assert!(!items_prod.contains("notify_"));

    // 3. Real non-GM gameplay item creation flows share `domain::items::grant_item_in_snap`.
    for rel in [
        "services/account_services.rs",
        "services/crate_loot_service.rs",
        "services/project_discovery_rewards.rs",
        "services/operations_manager_helpers.rs",
        "services/campaigns_and_milestones.rs",
        "services/season_manager.rs",
        "services/lp_store.rs",
        "services/notify_emitters_skills_trade_godma.rs",
    ] {
        let raw = read_server_or_social_src(rel);
        let prod = production_prefix(&raw);
        assert!(
            prod.contains("grant_item_in_snap("),
            "{rel} must call shared domain::items::grant_item_in_snap"
        );
        assert!(
            !prod.contains("snap.items.insert"),
            "{rel} production code must not insert raw rows into snap.items directly"
        );
    }
}

#[test]
fn typed_heal_and_kill_argument_parsers_enforce_contract() {
    assert_eq!(
        parse_heal_slash_args("").expect("empty /heal"),
        HealSlashArgs {
            target: HealSlashTarget::SelfShip,
        }
    );
    for alias in ["  ", "me", "ME", "myship", "self", "  \"me\"  "] {
        assert_eq!(
            parse_heal_slash_args(alias).expect("self alias /heal"),
            HealSlashArgs {
                target: HealSlashTarget::SelfShip,
            },
            "for {alias:?}"
        );
    }
    assert_eq!(
        parse_heal_slash_args(" 90000002 ").expect("explicit ID /heal"),
        HealSlashArgs {
            target: HealSlashTarget::EntityOrCharId(90_000_002),
        }
    );
    for bad in ["0", "-5", "badtarget", "me extra", "90000002 1", "\"\""] {
        let err = parse_heal_slash_args(bad).expect_err("bad /heal arg must fail");
        assert_eq!(err.code, "InvalidSlashArgument", "for /heal {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(ClientError::User {
                key: UserErrorKey::SlashError,
                ..
            })
        ));
    }

    for alias in ["me", "MYSHIP", "self", " \"self\" "] {
        assert_eq!(
            parse_kill_slash_args(alias).expect("self alias /kill"),
            KillSlashArgs {
                target: KillSlashTarget::SelfChar,
            },
            "for {alias:?}"
        );
    }
    assert_eq!(
        parse_kill_slash_args(" 950001 ").expect("explicit ID /kill"),
        KillSlashArgs {
            target: KillSlashTarget::EntityOrCharId(950_001),
        }
    );
    for bad in ["", "   ", "0", "-1", "badtarget", "me extra", "950001 2", "\"\""] {
        let err = parse_kill_slash_args(bad).expect_err("bad /kill arg must fail");
        assert_eq!(err.code, "InvalidSlashArgument", "for /kill {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(ClientError::User {
                key: UserErrorKey::SlashError,
                ..
            })
        ));
    }
}

#[test]
fn typed_teleport_argument_parser_enforces_contract() {
    assert_eq!(
        parse_teleport_slash_args("30000144").expect("[loc]"),
        TeleportSlashArgs {
            target: TeleportSlashTarget::SelfChar,
            location_id: 30_000_144,
            noblock: false,
        }
    );
    for alias in ["me", "ME", "myship", " \"MYSHIP\" "] {
        assert_eq!(
            parse_teleport_slash_args(&format!("{alias} 30000144")).expect("[me, loc]"),
            TeleportSlashArgs {
                target: TeleportSlashTarget::SelfChar,
                location_id: 30_000_144,
                noblock: false,
            },
            "for [{alias}, loc]"
        );
        assert_eq!(
            parse_teleport_slash_args(&format!("60003760 {alias}")).expect("[loc, me]"),
            TeleportSlashArgs {
                target: TeleportSlashTarget::SelfChar,
                location_id: 60_003_760,
                noblock: false,
            },
            "for [loc, {alias}]"
        );
    }
    assert_eq!(
        parse_teleport_slash_args("90000002 30000142").expect("[char_id, loc]"),
        TeleportSlashArgs {
            target: TeleportSlashTarget::CharId(90_000_002),
            location_id: 30_000_142,
            noblock: false,
        }
    );

    // `noblock` stripping (case-insensitive) across all valid argument shapes
    assert_eq!(
        parse_teleport_slash_args("30000144 noblock").expect("[loc, noblock]"),
        TeleportSlashArgs {
            target: TeleportSlashTarget::SelfChar,
            location_id: 30_000_144,
            noblock: true,
        }
    );
    assert_eq!(
        parse_teleport_slash_args("me 30000144 NOBLOCK").expect("[me, loc, noblock]"),
        TeleportSlashArgs {
            target: TeleportSlashTarget::SelfChar,
            location_id: 30_000_144,
            noblock: true,
        }
    );
    assert_eq!(
        parse_teleport_slash_args("60003760 myship noblock").expect("[loc, myship, noblock]"),
        TeleportSlashArgs {
            target: TeleportSlashTarget::SelfChar,
            location_id: 60_003_760,
            noblock: true,
        }
    );
    assert_eq!(
        parse_teleport_slash_args("90000002 30000142 noblock").expect("[char_id, loc, noblock]"),
        TeleportSlashArgs {
            target: TeleportSlashTarget::CharId(90_000_002),
            location_id: 30_000_142,
            noblock: true,
        }
    );

    for bad in [
        "",
        "   ",
        "noblock",
        "\"\"",
        "0",
        "-5",
        "badloc",
        "me 0",
        "0 me",
        "me me",
        "me -10",
        "self 30000144",
        "90000002 0",
        "0 30000144",
        "90000002 badloc",
        "me 30000144 extra",
        "90000002 30000144 extra",
    ] {
        let err = parse_teleport_slash_args(bad).expect_err("bad teleport arg must fail");
        assert_eq!(err.code, "InvalidSlashArgument", "for /tr {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(ClientError::User {
                key: UserErrorKey::SlashError,
                ..
            })
        ));
    }
}

#[test]
fn track2_combat_domain_parity_source_guard() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    let helpers_raw = read_server_or_social_src("services/character_gm_helpers.rs");
    let helpers_prod = production_prefix(&helpers_raw);
    assert!(helpers_prod.contains("restore_ship_vital_state("));
    for forbidden in ["get_or_spawn", "snap.items.values_mut", "heal_combat_state("] {
        assert!(
            !helpers_prod.contains(forbidden),
            "character_gm_helpers.rs must not contain `{forbidden}`"
        );
    }

    let tools_raw = read_server_or_social_src("services/character_gm_tools.rs");
    let tools_prod = production_prefix(&tools_raw);
    let kill_start = tools_prod
        .find("pub(crate) fn dispatch_kill_slash")
        .expect("dispatch_kill_slash");
    let kill_end = tools_prod[kill_start..]
        .find("pub(crate) fn dispatch_location_slash")
        .map(|off| kill_start + off)
        .expect("dispatch_location_slash");
    let kill_fn = &tools_prod[kill_start..kill_end];
    assert!(kill_fn.contains("destroy_entity_in_system("));
    for forbidden in ["get_or_spawn", "execute_death_pipeline(", "snap.items.insert", "10_000.0"] {
        assert!(
            !kill_fn.contains(forbidden),
            "dispatch_kill_slash must not contain `{forbidden}`"
        );
    }

    let combat_ops_raw =
        fs::read_to_string(src_root.join("domain/combat_ops.rs")).expect("domain/combat_ops.rs");
    let combat_ops_prod = production_prefix(&combat_ops_raw);
    assert!(!combat_ops_prod.contains("get_or_spawn"));
    assert!(!combat_ops_prod.contains("items.insert("));

    let repair_raw = read_server_or_social_src("services/repair_service.rs");
    let repair_prod = production_prefix(&repair_raw);
    assert!(repair_prod.contains("clear_ship_and_fitted_damage_in_snap("));
    assert!(repair_prod.contains("clear_fitted_module_damage_in_cache("));
}

#[test]
fn track2_transition_domain_parity_source_guard() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let auth_raw = read_server_or_social_src("services/character_gm_auth_slash.rs");
    let auth_prod = production_prefix(&auth_raw);
    let tp_start = auth_prod
        .find("async fn handle_slash_teleport(")
        .expect("handle_slash_teleport");
    let tp_tail = &auth_prod[tp_start..];
    assert!(tp_tail.contains("parse_teleport_slash_args("));
    assert!(tp_tail.contains("relocate_character_in_space("));
    for forbidden in [
        "get_or_spawn",
        "take_ball(",
        "leave_space_in_snap(",
        "set_character_solar_system(",
        "execute_session_transition_sync(",
    ] {
        assert!(
            !tp_tail.contains(forbidden),
            "handle_slash_teleport must not contain `{forbidden}`"
        );
    }

    let shipcaster_raw = fs::read_to_string(src_root.join("services/shipcaster_ops_starter.rs"))
        .expect("services/shipcaster_ops_starter.rs");
    let shipcaster_prod = production_prefix(&shipcaster_raw);
    let sc_start = shipcaster_prod
        .find("pub async fn execute_shipcaster_jump(")
        .expect("execute_shipcaster_jump");
    let sc_fn = &shipcaster_prod[sc_start..];
    assert!(
        sc_fn.contains("relocate_character_in_space(")
            || sc_fn.contains("relocate_character_in_space_with_pre_spawn(")
    );
    for forbidden in [
        "get_or_spawn",
        "take_ball(",
        "restore_ball(",
        "leave_space_in_snap(",
        "set_character_solar_system(",
        "execute_session_transition_sync(",
    ] {
        assert!(
            !sc_fn.contains(forbidden),
            "execute_shipcaster_jump must not contain `{forbidden}`"
        );
    }

    let cyno_raw = fs::read_to_string(src_root.join("services/space_cyno_filaments.rs"))
        .expect("services/space_cyno_filaments.rs");
    let cyno_prod = production_prefix(&cyno_raw);
    let wh_start = cyno_prod
        .find("async fn execute_legacy_wormhole_jump(")
        .expect("execute_legacy_wormhole_jump");
    let wh_end = cyno_prod[wh_start..]
        .find("async fn handle_random_jump_filament(")
        .map(|off| wh_start + off)
        .expect("end of execute_legacy_wormhole_jump");
    let wh_fn = &cyno_prod[wh_start..wh_end];
    assert!(wh_fn.contains("relocate_character_in_space("));
    for forbidden in [
        "get_or_spawn",
        "take_ball(",
        "restore_ball(",
        "leave_space_in_snap(",
        "set_character_solar_system(",
        "execute_session_transition_sync(",
    ] {
        assert!(
            !wh_fn.contains(forbidden),
            "execute_legacy_wormhole_jump must not contain `{forbidden}`"
        );
    }

    let transitions_raw =
        fs::read_to_string(src_root.join("domain/transitions.rs")).expect("domain/transitions.rs");
    let transitions_prod = production_prefix(&transitions_raw);
    assert!(!transitions_prod.contains("get_or_spawn"));
}

#[test]
fn typed_fit_and_load_argument_parsers_enforce_contract() {
    assert_eq!(
        parse_fit_slash_args("2048").expect("single type_id"),
        FitSlashArgs::CallerShip {
            type_id: 2048,
            explicit_flag: None,
        }
    );
    for alias in ["me", "ME", "myship", "\"MYSHIP\""] {
        assert_eq!(
            parse_fit_slash_args(&format!(" {alias} 2048 ")).expect("alias type_id"),
            FitSlashArgs::CallerShip {
                type_id: 2048,
                explicit_flag: None,
            },
            "for {alias:?}"
        );
        assert_eq!(
            parse_fit_slash_args(&format!("{alias} 2048 11")).expect("alias type_id flag"),
            FitSlashArgs::CallerShip {
                type_id: 2048,
                explicit_flag: Some(eve_db::InventoryFlag::LoSlot0),
            },
            "for {alias:?}"
        );
    }
    assert_eq!(
        parse_fit_slash_args("100000001 2048").expect("ship_id type_id"),
        FitSlashArgs::NumericPrefix {
            first: 100_000_001,
            second: 2048,
            third_flag: None,
        }
    );
    assert_eq!(
        parse_fit_slash_args("100000001 2048 11").expect("ship_id type_id flag"),
        FitSlashArgs::NumericPrefix {
            first: 100_000_001,
            second: 2048,
            third_flag: Some(eve_db::InventoryFlag::LoSlot0),
        }
    );
    assert_eq!(
        parse_fit_slash_args("484 27").expect("type_id flag"),
        FitSlashArgs::NumericPrefix {
            first: 484,
            second: 27,
            third_flag: None,
        }
    );
    for bad in [
        "",
        "   ",
        "me",
        "myship",
        "0",
        "-5",
        "notatype",
        "me 0",
        "me badtype",
        "me 2048 0",
        "me 2048 badflag",
        "me 2048 11 extra",
        "100000001 0",
        "100000001 bad",
        "100000001 2048 0",
        "100000001 2048 bad",
        "100000001 2048 11 extra",
        "\"\"",
    ] {
        let err = parse_fit_slash_args(bad).expect_err(&format!("expected /fit {bad:?} to reject"));
        assert_eq!(err.code, "InvalidSlashArgument", "for /fit {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(eve_proto::ClientError::User {
                key: eve_proto::UserErrorKey::SlashError,
                ..
            })
        ));
    }

    assert_eq!(
        parse_load_slash_args("34").expect("single type_id"),
        LoadSlashArgs::Caller {
            type_id: 34,
            quantity: 1,
        }
    );
    for alias in ["me", "ME", "myship", " \"me\" "] {
        assert_eq!(
            parse_load_slash_args(&format!("{alias} 34")).expect("alias type_id"),
            LoadSlashArgs::Caller {
                type_id: 34,
                quantity: 1,
            },
            "for {alias:?}"
        );
        assert_eq!(
            parse_load_slash_args(&format!("{alias} 34 250 ")).expect("alias type_id qty"),
            LoadSlashArgs::Caller {
                type_id: 34,
                quantity: 250,
            },
            "for {alias:?}"
        );
    }
    assert_eq!(
        parse_load_slash_args("60003760 34 50").expect("target type_id qty"),
        LoadSlashArgs::TargetId {
            target_id: 60_003_760,
            type_id: 34,
            quantity: 50,
        }
    );
    assert_eq!(
        parse_load_slash_args("34 15").expect("numeric pair"),
        LoadSlashArgs::NumericPair {
            first: 34,
            second: 15,
        }
    );
    for bad in [
        "",
        "   ",
        "me",
        "myship",
        "0",
        "-3",
        "notatype",
        "me 0",
        "me badtype",
        "me 34 0",
        "me 34 -5",
        "me 34 badqty",
        "me 34 5 extra",
        "60003760 0 5",
        "60003760 34 0",
        "60003760 34 -1",
        "34 0",
        "34 -2",
        "badtarget 34 5",
        "60003760 34 5 extra",
        "\"\"",
    ] {
        let err =
            parse_load_slash_args(bad).expect_err(&format!("expected /load {bad:?} to reject"));
        assert_eq!(err.code, "InvalidSlashArgument", "for /load {bad:?}");
        assert!(matches!(
            err.client_error.as_deref(),
            Some(eve_proto::ClientError::User {
                key: eve_proto::UserErrorKey::SlashError,
                ..
            })
        ));
    }
}

#[test]
fn track2_fitting_domain_parity_source_guard() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");

    // 1. No `domain/gm_*.rs` modules and `domain/fitting.rs` must stay free of wire-protocol types.
    let mut domain_files = Vec::new();
    collect_rs_files(&src_root.join("domain"), &mut domain_files);
    assert!(
        domain_files.iter().all(|p| !p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("gm_"))),
        "domain/ must never contain GM-only `gm_*.rs` forks"
    );

    let fitting_raw =
        fs::read_to_string(src_root.join("domain/fitting.rs")).expect("domain/fitting.rs");
    let fitting_prod = production_prefix(&fitting_raw);
    for forbidden in [
        "PyRep",
        "BridgeRpcError",
        "serde_json::Value",
        "RouteExecutionResult",
    ] {
        assert!(
            !fitting_prod.contains(forbidden),
            "domain/fitting.rs must not reference `{forbidden}`"
        );
    }

    // 2. `/fit` and `/load` delegate to `parse_fit_slash_args` / `parse_load_slash_args` and
    // shared domain primitives without raw `snap.items.insert` or `module_online_states.insert`.
    let gm_raw = read_server_or_social_src("services/character_gm_tools.rs");
    let gm_prod = production_prefix(&gm_raw);
    let fit_start = gm_prod
        .find("pub(crate) fn dispatch_fit_slash(")
        .expect("dispatch_fit_slash");
    let load_start = gm_prod
        .find("pub(crate) fn dispatch_load_slash(")
        .expect("dispatch_load_slash");
    let kill_start = gm_prod[load_start..]
        .find("pub(crate) fn dispatch_kill_slash")
        .map(|off| load_start + off)
        .expect("dispatch_kill_slash");
    let fit_fn = &gm_prod[fit_start..load_start];
    let load_fn = &gm_prod[load_start..kill_start];

    assert!(fit_fn.contains("parse_fit_slash_args("));
    assert!(fit_fn.contains("fit_newly_minted_item_tx("));
    assert!(fit_fn.contains("emit_module_fitted_notifications("));
    assert!(!fit_fn.contains("snap.items.insert"));
    assert!(!fit_fn.contains("module_online_states.insert"));

    assert!(load_fn.contains("parse_load_slash_args("));
    assert!(load_fn.contains("grant_item_in_snap("));
    assert!(!load_fn.contains("snap.items.insert"));
    assert!(!load_fn.contains("module_online_states.insert"));

    // 3. Real non-GM gameplay fitting flows share `domain::fitting` + `emit_module_fitted_notifications`.
    for rel in [
        "services/inventory_fitting.rs",
        "services/inventory_stacking.rs",
        "services/fitting_saved_apply.rs",
    ] {
        let raw = fs::read_to_string(src_root.join(rel)).expect(rel);
        let prod = production_prefix(&raw);
        assert!(
            prod.contains("emit_module_fitted_notifications("),
            "{rel} must call shared emit_module_fitted_notifications"
        );
        assert!(
            prod.contains("record_fitted_module_online_state_in_snap("),
            "{rel} must call domain::fitting::record_fitted_module_online_state_in_snap"
        );
        assert!(
            !prod.contains("snap.module_online_states.insert("),
            "{rel} production code must not mutate snap.module_online_states directly"
        );
        assert!(
            !prod.contains("OnModuleFitted {"),
            "{rel} production code must emit OnModuleFitted via emit_module_fitted_notifications"
        );
    }
}

#[test]
fn slash_registry_matches_advertised_commands_and_roles() {
    let advertised = all_remote_slash_commands();
    let registry_advertised: Vec<&'static str> = SLASH_COMMAND_REGISTRY
        .iter()
        .filter(|entry| entry.advertised)
        .map(|entry| entry.name)
        .collect();
    assert_eq!(
        registry_advertised, advertised,
        "advertised remote slash command list must stay in 1-to-1 bijection with SLASH_COMMAND_REGISTRY"
    );

    let mut seen_names = HashSet::new();
    for entry in SLASH_COMMAND_REGISTRY {
        assert!(
            seen_names.insert(entry.name),
            "duplicate command name '{}' in SLASH_COMMAND_REGISTRY",
            entry.name
        );
        assert!(
            !entry.usage.is_empty() && !entry.description.is_empty(),
            "slash command '{}' must declare non-empty usage and description",
            entry.name
        );
        let cmd_with_arg = format!("/{} 1", entry.name);
        assert_eq!(
            required_slash_role(&cmd_with_arg),
            entry.min_role,
            "role policy mismatch for '{}'",
            entry.name
        );
        if entry.case_insensitive {
            let upper_cmd = format!("/{} 1", entry.name.to_ascii_uppercase());
            assert_eq!(
                required_slash_role(&upper_cmd),
                entry.min_role,
                "case-insensitive entry '{}' must keep min_role when uppercased",
                entry.name
            );
        }
    }

    for role_mask in [
        0_u64,
        service_roles::ROLE_PLAYER_DEFAULT,
        service_roles::ROLE_QA,
        service_roles::ROLE_SPAWN,
        ROLE_STRUCTURE_GM,
        service_roles::ROLE_GMS,
        service_roles::ROLE_GMH,
        service_roles::ROLE_ADMIN,
        service_roles::ROLE_GM_MASK | service_roles::ROLE_SPAWN | service_roles::ROLE_QA,
    ] {
        let mut expected_for_role: Vec<&'static str> = SLASH_COMMAND_REGISTRY
            .iter()
            .filter(|entry| entry.advertised && (role_mask & entry.min_role) != 0)
            .map(|entry| entry.name)
            .collect();
        expected_for_role.sort_unstable();
        let mut actual_for_role = remote_slash_commands_for_role(role_mask);
        actual_for_role.sort_unstable();
        assert_eq!(
            actual_for_role, expected_for_role,
            "remote_slash_commands_for_role mismatch for mask 0x{role_mask:x}"
        );
    }

    let ws_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf();
    let guard_report = eve_testkit::slash_domain_guard::verify_workspace_slash_domain_closure(&ws_root)
        .expect("workspace slash-domain closure guard must report 0 violations and 0 outside slash strip_prefix");
    assert!(
        guard_report.scanned_slash_files >= 6,
        "expected all monitored slash files scanned, got {}",
        guard_report.scanned_slash_files
    );
}

#[test]
fn typed_parsers_validate_spawn_unspawn_setattr_soak_deadwarp_wreck_sysjunk_backintime() {
    // 1. /spawn
    assert_eq!(
        parse_spawn_slash_args("606").expect("/spawn 606"),
        SpawnSlashArgs::Caller {
            type_id: 606,
            quantity: 1
        }
    );
    assert_eq!(
        parse_spawn_slash_args("me 587 3").expect("/spawn me 587 3"),
        SpawnSlashArgs::Caller {
            type_id: 587,
            quantity: 3
        }
    );
    let pair_char = parse_spawn_slash_args("90000002 587").expect("/spawn char pair");
    assert_eq!(
        pair_char
            .resolve(90_000_001, |id| id == 90_000_002)
            .expect("char target resolved"),
        ResolvedSpawnSlashArgs {
            target_char_id: 90_000_002,
            type_id: 587,
            quantity: 1
        }
    );
    let pair_qty = parse_spawn_slash_args("1230 4").expect("/spawn asteroid qty pair");
    assert_eq!(
        pair_qty
            .resolve(90_000_001, |_| false)
            .expect("qty pair resolved"),
        ResolvedSpawnSlashArgs {
            target_char_id: 90_000_001,
            type_id: 1230,
            quantity: 4
        }
    );
    for bad in ["", "me", "587 0", "587 101", "587 abc", "bad 587 1"] {
        assert_eq!(
            parse_spawn_slash_args(bad)
                .and_then(|p| p.resolve(90_000_001, |_| false))
                .expect_err(bad)
                .code,
            "InvalidSlashArgument"
        );
    }
    assert_eq!(
        parse_spawn_slash_args("99999999 587 2")
            .and_then(|p| p.resolve(90_000_001, |_| false))
            .expect_err("unknown 3-arg /spawn target")
            .code,
        "CharacterNotFound"
    );
    assert_eq!(
        parse_spawn_slash_args("90000001 587 2")
            .and_then(|p| p.resolve(90_000_001, |_| false))
            .expect("caller self ID 3-arg /spawn"),
        ResolvedSpawnSlashArgs {
            target_char_id: 90_000_001,
            type_id: 587,
            quantity: 2,
        }
    );

    // 2. /spawnnpc
    assert_eq!(
        parse_spawn_npc_slash_args("587").expect("/spawnnpc 587"),
        SpawnNpcSlashArgs {
            target: SpawnNpcTarget::Caller,
            type_id: 587
        }
    );
    assert_eq!(
        parse_spawn_npc_slash_args("self 10002").expect("/spawnnpc self"),
        SpawnNpcSlashArgs {
            target: SpawnNpcTarget::Caller,
            type_id: 10_002
        }
    );
    assert_eq!(
        parse_spawn_npc_slash_args("90000002 587").expect("/spawnnpc target"),
        SpawnNpcSlashArgs {
            target: SpawnNpcTarget::ExplicitCharId(90_000_002),
            type_id: 587
        }
    );
    for bad in ["", "0 587", "bad 587", "me bad", "me 587 extra"] {
        assert_eq!(
            parse_spawn_npc_slash_args(bad).expect_err(bad).code,
            "InvalidSlashArgument"
        );
    }

    // 3. /unspawn
    assert_eq!(
        parse_unspawn_slash_args("10000042").expect("/unspawn"),
        UnspawnSlashArgs {
            target_id: 10_000_042
        }
    );
    for bad in ["", "0", "-5", "abc", "1 2"] {
        assert_eq!(
            parse_unspawn_slash_args(bad).expect_err(bad).code,
            "InvalidSlashArgument"
        );
    }

    // 4. /setattr
    assert_eq!(
        parse_setattr_slash_args("\"me\" 9 512.5").expect("/setattr quoted me"),
        SetAttrSlashArgs {
            target: SetAttrTarget::SelfShip,
            attr_id: 9,
            value: 512.5
        }
    );
    assert_eq!(
        parse_setattr_slash_args("7001 3 25.0").expect("/setattr item"),
        SetAttrSlashArgs {
            target: SetAttrTarget::ItemOrCharId(7001),
            attr_id: 3,
            value: 25.0
        }
    );
    for bad in ["", "me 3", "bad 3 1.0", "me bad 1.0", "me 3 NaN", "me 3 inf", "me 3 1.0 extra"] {
        assert_eq!(
            parse_setattr_slash_args(bad).expect_err(bad).code,
            "InvalidSlashArgument"
        );
    }

    // 5. /spawnwreck (`InvalidArguments`)
    assert_eq!(
        parse_spawnwreck_slash_args("606").expect("/spawnwreck 606"),
        SpawnWreckSlashArgs::Caller {
            source_type_id: 606,
            count: 1
        }
    );
    let wreck_pair = parse_spawnwreck_slash_args("606 3").expect("/spawnwreck 606 3");
    assert_eq!(
        wreck_pair
            .resolve(90_000_001, |_| false)
            .expect("wreck count resolved"),
        ResolvedSpawnWreckSlashArgs {
            target_char_id: 90_000_001,
            source_type_id: 606,
            count: 3
        }
    );
    for bad in ["", "0", "me", "606 0", "606 51", "606 bad"] {
        assert_eq!(
            parse_spawnwreck_slash_args(bad)
                .and_then(|p| p.resolve(90_000_001, |_| false))
                .expect_err(bad)
                .code,
            "InvalidArguments"
        );
    }
    assert_eq!(
        parse_spawnwreck_slash_args("99999999 587 2")
            .and_then(|p| p.resolve(90_000_001, |_| false))
            .expect_err("unknown 3-arg /spawnwreck target")
            .code,
        "CharacterNotFound"
    );
    assert_eq!(
        parse_spawnwreck_slash_args("90000001 587 2")
            .and_then(|p| p.resolve(90_000_001, |_| false))
            .expect("caller self ID 3-arg /spawnwreck"),
        ResolvedSpawnWreckSlashArgs {
            target_char_id: 90_000_001,
            source_type_id: 587,
            count: 2,
        }
    );

    // 6. /soak (`InvalidArguments`)
    assert_eq!(
        parse_soak_slash_args("logi 4").expect("/soak logi 4"),
        SoakSlashArgs::Logi(SoakLogiAction::Start { count: 4 })
    );
    assert_eq!(
        parse_soak_slash_args("logi status").expect("/soak logi status"),
        SoakSlashArgs::Logi(SoakLogiAction::Status)
    );
    assert_eq!(
        parse_soak_slash_args("stop").expect("/soak stop"),
        SoakSlashArgs::Logi(SoakLogiAction::Stop)
    );
    for bad in ["", "logi 0", "logi 51", "logi abc", "other 2"] {
        assert_eq!(
            parse_soak_slash_args(bad).expect_err(bad).code,
            "InvalidArguments"
        );
    }

    // 7. /deadwarp (`InvalidArguments`)
    assert_eq!(parse_deadwarp_slash_args("").expect("default"), DeadwarpSlashArgs::Start);
    assert_eq!(parse_deadwarp_slash_args("STATUS").expect("status"), DeadwarpSlashArgs::Status);
    assert_eq!(parse_deadwarp_slash_args("stop").expect("stop"), DeadwarpSlashArgs::Stop);
    for bad in ["bogus", "status extra"] {
        assert_eq!(
            parse_deadwarp_slash_args(bad).expect_err(bad).code,
            "InvalidArguments"
        );
    }

    // 8. /sysjunkclear (`InvalidArguments`)
    assert_eq!(
        parse_sysjunkclear_slash_args("   ").expect("/sysjunkclear"),
        SysJunkClearSlashArgs
    );
    assert_eq!(
        parse_sysjunkclear_slash_args("extra").expect_err("extra").code,
        "InvalidArguments"
    );

    // 9. /backintime (`InvalidArguments`)
    assert_eq!(parse_backintime_slash_args("").expect("empty"), BackInTimeSlashArgs);
    assert_eq!(parse_backintime_slash_args("ME").expect("me"), BackInTimeSlashArgs);
    for bad in ["other", "me extra"] {
        assert_eq!(
            parse_backintime_slash_args(bad).expect_err(bad).code,
            "InvalidArguments"
        );
    }
}

fn dummy_slash_sync_handler(
    _ctx: &crate::router::ServerContext,
    _session: &eve_machonet::SessionState,
    _inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    Ok(PyRep::None)
}

#[tokio::test]
async fn slash_family_descriptors_assemble_identical_registry_and_route_every_family() {
    let descriptors = crate::default_slash_family_descriptors();
    let families: Vec<&str> = descriptors.iter().map(|d| d.family).collect();
    assert_eq!(
        families,
        vec![
            "foundation",
            "quasar",
            "meta",
            "pve",
            "structures",
            "space",
        ]
    );

    let reg = SlashRegistry::try_from_descriptors(descriptors)
        .expect("default slash family descriptors must assemble cleanly");
    let reg_default = SlashRegistry::default_compiled();
    assert_eq!(reg.all_entries().len(), SLASH_COMMAND_REGISTRY.len());
    assert_eq!(reg_default.all_entries().len(), 27);
    assert_eq!(reg.all_remote_slash_commands(), all_remote_slash_commands());

    for role_mask in [
        0_u64,
        service_roles::ROLE_PLAYER_DEFAULT,
        service_roles::ROLE_QA,
        service_roles::ROLE_SPAWN,
        ROLE_STRUCTURE_GM,
        ROLE_HIGH_GM,
        ROLE_GM,
        u64::MAX,
    ] {
        assert_eq!(
            reg.remote_slash_commands_for_role(role_mask),
            remote_slash_commands_for_role(role_mask),
            "remote_slash_commands_for_role parity mismatch for 0x{role_mask:x}"
        );
        assert_eq!(
            reg.format_remote_command_list_reason(role_mask),
            format_remote_command_list_reason(role_mask),
            "format_remote_command_list_reason parity mismatch for 0x{role_mask:x}"
        );
        assert_eq!(
            reg.format_slash_help(role_mask, None),
            format_slash_help(role_mask, None),
            "format_slash_help(None) parity mismatch for 0x{role_mask:x}"
        );
        for topic in ["advancetime", "structure", "pd", "nonexistent"] {
            assert_eq!(
                reg.format_slash_help(role_mask, Some(topic)),
                format_slash_help(role_mask, Some(topic)),
                "format_slash_help({topic}) parity mismatch for 0x{role_mask:x}"
            );
        }
    }

    for entry in SLASH_COMMAND_REGISTRY {
        let cmd = format!("/{} 1", entry.name);
        assert_eq!(reg.required_slash_role(&cmd), required_slash_role(&cmd));
        assert_eq!(
            reg.slash_command_usage(entry.name),
            slash_command_usage(entry.name)
        );
        assert_eq!(
            reg.lookup_entry(&cmd).map(|e| e.name),
            Some(entry.name)
        );
    }

    // Route commands from core eve-server slash families (foundation, meta) via SlashRegistry
    // and confirm exact parity with module-level dispatch_slash_command / _async.
    let ctx = test_ctx();
    let demo_uid = ctx
        .db
        .with_snapshot(|s| s.accounts.values().next().map(|a| a.user_id))
        .expect("seeded account");
    let cid = 90_000_001_i64;
    let mut sess = auth_session(demo_uid, cid, 98_000_001, 30_000_142);
    sess.role = service_roles::ROLE_GM_MASK | service_roles::ROLE_QA | service_roles::ROLE_SPAWN;

    for (svc, cmd) in [
        // foundation family
        ("publicQaToolsServer", "/operation reveal_ui"),
        ("slash", "/cleartimers"),
        // meta family
        ("slash", "/survey schedule 9902 3600 34:5"),
    ] {
        let args = [PyRep::String(cmd.into())];
        let SlashDispatchOutcome::Handled(reg_sync) =
            reg.dispatch_slash_command(&ctx, &sess, svc, &args)
        else {
            panic!("expected sync Handled from SlashRegistry for {cmd}");
        };
        let SlashDispatchOutcome::Handled(free_sync) =
            dispatch_slash_command(&ctx, &sess, svc, &args)
        else {
            panic!("expected sync Handled from dispatch_slash_command for {cmd}");
        };
        assert_eq!(
            reg_sync.as_ref().map_err(|e| &e.code),
            free_sync.as_ref().map_err(|e| &e.code),
            "sync dispatch parity mismatch for {cmd}"
        );
        assert!(reg_sync.is_ok(), "expected Ok for {cmd}, got {reg_sync:?}");

        let reg_async = reg
            .dispatch_slash_command_async(&ctx, &mut sess, svc, &args)
            .await;
        assert!(reg_async.is_ok(), "expected async Ok for {cmd}, got {reg_async:?}");
    }

    // Exact-case vs case-insensitive and unknown command parity on SlashRegistry.
    let upper_structure_err = reg
        .dispatch_slash_command_async(
            &ctx,
            &mut sess,
            "slash",
            &[PyRep::String("/STRUCTURE state".into())],
        )
        .await
        .expect_err("/STRUCTURE state without args returns InvalidSlashArgument");
    assert_eq!(upper_structure_err.code, "InvalidSlashArgument"); // rpc-lint: allow MachoNet error code assertion

    let unknown_err = reg
        .dispatch_slash_command_async(
            &ctx,
            &mut sess,
            "slash",
            &[PyRep::String("/definitely_unknown_cmd".into())],
        )
        .await
        .expect_err("unknown slash command must be rejected");
    assert_eq!(unknown_err.code, "UnknownSlashCommand"); // rpc-lint: allow MachoNet error code assertion

    let upper_cleartimers = reg
        .dispatch_slash_command_async(
            &ctx,
            &mut sess,
            "slash",
            &[PyRep::String("/CLEARTIMERS".into())],
        )
        .await
        .expect("/CLEARTIMERS must match case-insensitively");
    assert_ne!(upper_cleartimers, PyRep::Bool(false));
}

#[test]
fn slash_family_descriptors_reject_duplicates_across_families_and_invalid_entries() {
    static CMDS_A: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "alpha",
        &["alp"],
        true,
        ROLE_GM,
        "/alpha",
        None,
        "Alpha test command",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];
    static CMDS_B: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "beta",
        &[],
        true,
        ROLE_QA_GM,
        "/beta",
        None,
        "Beta test command",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];
    static CMDS_DUP_ALPHA: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "alpha",
        &[],
        true,
        ROLE_GM,
        "/alpha",
        None,
        "Duplicate alpha command",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];
    static CMDS_ALIAS_COLLISION: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "gamma",
        &["ALP"],
        true,
        ROLE_GM,
        "/gamma",
        None,
        "Alias collision command",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];
    static CMDS_BAD_NAME: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "/leading_slash",
        &[],
        true,
        ROLE_GM,
        "/leading_slash",
        None,
        "Invalid leading slash name",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];
    static CMDS_BAD_USAGE: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "nousage",
        &[],
        true,
        ROLE_GM,
        "   ",
        None,
        "Missing usage",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];

    // Disjoint families + empty family assemble cleanly with sorted advertised list and alias lookup.
    let reg = SlashRegistry::try_from_descriptors(&[
        SlashFamilyDescriptor {
            family: "fam_b",
            commands: CMDS_B,
        },
        SlashFamilyDescriptor {
            family: "fam_empty",
            commands: &[],
        },
        SlashFamilyDescriptor {
            family: "fam_a",
            commands: CMDS_A,
        },
    ])
    .expect("disjoint slash descriptors must succeed");
    assert_eq!(reg.all_remote_slash_commands(), &["alpha", "beta"]);
    assert_eq!(reg.lookup_entry("/alp").map(|e| e.name), Some("alpha"));
    assert_eq!(reg.lookup_entry_icase("/ALP").map(|e| e.name), Some("alpha"));

    // Duplicate command across two distinct families fails.
    let dup_err = SlashRegistry::try_from_descriptors(&[
        SlashFamilyDescriptor {
            family: "fam_a",
            commands: CMDS_A,
        },
        SlashFamilyDescriptor {
            family: "fam_dup",
            commands: CMDS_DUP_ALPHA,
        },
    ])
    .expect_err("duplicate slash command across families must fail");
    assert!(
        dup_err.contains("duplicate slash command registration: 'alpha'"),
        "unexpected error: {dup_err}"
    );

    // Case-insensitive alias collision across families fails.
    let alias_err = SlashRegistry::try_from_descriptors(&[
        SlashFamilyDescriptor {
            family: "fam_a",
            commands: CMDS_A,
        },
        SlashFamilyDescriptor {
            family: "fam_gamma",
            commands: CMDS_ALIAS_COLLISION,
        },
    ])
    .expect_err("duplicate slash alias across families must fail");
    assert!(
        alias_err.contains("duplicate slash command alias 'ALP'"),
        "unexpected error: {alias_err}"
    );

    // Invalid metadata fails cleanly.
    assert!(SlashRegistry::try_from_descriptors(&[SlashFamilyDescriptor {
        family: "",
        commands: CMDS_A,
    }])
    .is_err());
    assert!(SlashRegistry::try_from_descriptors(&[SlashFamilyDescriptor {
        family: "bad_name",
        commands: CMDS_BAD_NAME,
    }])
    .is_err());
    assert!(SlashRegistry::try_from_descriptors(&[SlashFamilyDescriptor {
        family: "bad_usage",
        commands: CMDS_BAD_USAGE,
    }])
    .is_err());
}

#[test]
#[should_panic(expected = "duplicate slash command registration: 'dupcmd'")]
fn slash_family_descriptors_duplicate_across_families_panics_on_from_descriptors() {
    static CMDS_1: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "dupcmd",
        &[],
        true,
        ROLE_GM,
        "/dupcmd",
        None,
        "First dupcmd",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];
    static CMDS_2: &[SlashCommandEntry] = &[SlashCommandEntry::exact(
        "dupcmd",
        &[],
        true,
        ROLE_GM,
        "/dupcmd",
        None,
        "Second dupcmd",
        SlashHandler::Sync(dummy_slash_sync_handler),
    )];

    let _ = SlashRegistry::from_descriptors(&[
        SlashFamilyDescriptor {
            family: "fam_one",
            commands: CMDS_1,
        },
        SlashFamilyDescriptor {
            family: "fam_two",
            commands: CMDS_2,
        },
    ]);
}

#[test]
fn slash_registry_source_has_zero_direct_service_references() {
    let src_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let raw = fs::read_to_string(src_root.join("router/slash_registry.rs"))
        .expect("read router/slash_registry.rs");
    let prod = eve_testkit::classification_ratchet::clean_non_test_source(&raw);
    assert!(
        !prod.contains("crate::services::")
            && !prod.contains("services::")
            && !prod.contains("gm_auth_slash"),
        "router/slash_registry.rs production source must contain zero direct service module references"
    );

    let ratchet = eve_testkit::layer_ratchet::LayerRatchet::load_default()
        .expect("load layer_ratchet.json");
    let report = ratchet.scan(&src_root).expect("scan crates/eve-server/src");
    let key = "crates/eve-server/src/router/slash_registry.rs";
    assert!(
        report.production.file_layers.contains_key(key),
        "layer_ratchet report missing scanned key {key}"
    );
    let wrong = report
        .production
        .per_file_wrong_direction
        .get(key)
        .copied()
        .unwrap_or(0);
    assert_eq!(
        wrong, 0,
        "router/slash_registry.rs must have 0 wrong-direction layer_ratchet edges, got {wrong}"
    );
}
