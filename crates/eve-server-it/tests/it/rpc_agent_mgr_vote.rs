//! Integration tests covering open RPC parity rows for `agentMgr` (11 rows) and `voteManager` (10 rows).
//!
//! Covers:
//! - Agent attributes & solar system: `agentID`, `corporationID`, `factionID`, `solarsystemID`,
//!   `stationID`, `GetSolarSystemOfAgent`
//! - Career & Epic Arcs: `GetCompletedCareerAgentIDs`, `GetDisabledMissions`,
//!   `GetMessagesForEpicArcMissions`, `GetMyEpicArcStatus`, `GetPlausibleMissionIDs`
//! - Corporation voting & cases: `CanViewVotes`, `CanRunForCEO`, `GetVoteCasesByCorporation`,
//!   `GetVoteCase`, `GetVoteCaseOptions`, `GetVotes`, `InsertVoteCase`, `InsertVote`,
//!   `GetCorpSanctionedActions`, `ActivateSanctionedAction`

use crate::common;
use eve_db::{CorporationRecord, IskCents, TrainedSkillRecord};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;
use eve_server::services::mission_fixture::{self, MissionFixture};
use std::collections::{HashMap, HashSet};

const PILOT1: i64 = 90_000_001;
const CANDIDATE_CEO: i64 = 90_000_002;
const SYS_JITA: u32 = 30_000_142;
const KNOWN_AGENT_ID: i64 = 3011110;
const CAREER_AGENT_ID: i64 = 3018920;

async fn setup_pilot(
    ctx: &ServerContext,
    session_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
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
    sess
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None)
        .await
}

#[tokio::test]
async fn test_agent_mgr_attributes_and_system() {
    // parity: rpc:agentMgr.agentID, rpc:agentMgr.corporationID, rpc:agentMgr.factionID, rpc:agentMgr.solarsystemID, rpc:agentMgr.stationID, rpc:agentMgr.GetSolarSystemOfAgent
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let mut sess = setup_pilot(&ctx, 503, "demo", "demo-secret", PILOT1).await;
    sess.solar_system_id = Some(SYS_JITA);

    let agent_sde = ctx
        .sde
        .agents
        .get(&KNOWN_AGENT_ID)
        .expect("Known agent must exist in SDE");
    let exp_corp = agent_sde.corporation_id;
    let exp_faction = ctx
        .sde
        .npc_corporations
        .get(&exp_corp)
        .and_then(|c| c.faction_id)
        .unwrap_or(500001);
    let exp_sys = agent_sde.solar_system_id.unwrap_or(30000142) as i64;
    let exp_station = agent_sde.station_id.unwrap_or(60003760);

    // 1. agentMgr.agentID
    let aid_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "agentID",
        &[PyRep::Integer(KNOWN_AGENT_ID)],
    )
    .await
    .expect("agentMgr.agentID");
    assert_eq!(aid_res, PyRep::Integer(KNOWN_AGENT_ID));

    // 2. agentMgr.corporationID
    let corp_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "corporationID",
        &[PyRep::Integer(KNOWN_AGENT_ID)],
    )
    .await
    .expect("agentMgr.corporationID");
    assert_eq!(corp_res, PyRep::Integer(exp_corp));

    // 3. agentMgr.factionID
    let fact_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "factionID",
        &[PyRep::Integer(KNOWN_AGENT_ID)],
    )
    .await
    .expect("agentMgr.factionID");
    assert_eq!(fact_res, PyRep::Integer(exp_faction as i64));

    // 4. agentMgr.solarsystemID
    let sys_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "solarsystemID",
        &[PyRep::Integer(KNOWN_AGENT_ID)],
    )
    .await
    .expect("agentMgr.solarsystemID");
    assert_eq!(sys_res, PyRep::Integer(exp_sys));

    // 5. agentMgr.stationID
    let sta_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "stationID",
        &[PyRep::Integer(KNOWN_AGENT_ID)],
    )
    .await
    .expect("agentMgr.stationID");
    assert_eq!(sta_res, PyRep::Integer(exp_station));

    // 6. agentMgr.GetSolarSystemOfAgent
    let get_sys_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetSolarSystemOfAgent",
        &[PyRep::Integer(KNOWN_AGENT_ID)],
    )
    .await
    .expect("agentMgr.GetSolarSystemOfAgent");
    assert_eq!(get_sys_res, PyRep::Integer(exp_sys));

    // Unknown agent returns error
    let unknown_err = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetSolarSystemOfAgent",
        &[PyRep::Integer(99_999_999)],
    )
    .await
    .expect_err("GetSolarSystemOfAgent for unknown agent must fail");
    assert_eq!(unknown_err.code, "UnknownAgent");
}

#[tokio::test]
async fn test_agent_mgr_career_and_epic_arcs() {
    // parity: rpc:agentMgr.GetCompletedCareerAgentIDs, rpc:agentMgr.GetDisabledMissions, rpc:agentMgr.GetMessagesForEpicArcMissions, rpc:agentMgr.GetMyEpicArcStatus
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let mut sess = setup_pilot(&ctx, 504, "demo", "demo-secret", PILOT1).await;

    // Seed a completed career agent mission for PILOT1
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            MissionFixture::new(PILOT1, 9901, CAREER_AGENT_ID, 30012547, "Completed"),
        );
    });

    // 1. agentMgr.GetCompletedCareerAgentIDs
    let completed_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetCompletedCareerAgentIDs",
        &[PyRep::List(vec![
            PyRep::Integer(CAREER_AGENT_ID),
            PyRep::Integer(3_018_935),
        ])],
    )
    .await
    .expect("agentMgr.GetCompletedCareerAgentIDs");
    match completed_res {
        PyRep::Dict(entries) => {
            assert!(
                entries.contains(&(PyRep::Integer(CAREER_AGENT_ID), PyRep::Bool(true))),
                "Completed career agents dict must map CAREER_AGENT_ID -> true: {entries:?}"
            );
            assert!(
                entries.contains(&(PyRep::Integer(3_018_935), PyRep::Bool(false))),
                "Uncompleted queried career agent must map to false so agents.pyj never hits KeyError: {entries:?}"
            );
        }
        other => panic!("Expected PyRep::Dict from GetCompletedCareerAgentIDs, got: {other:?}"),
    }

    // 2. agentMgr.GetDisabledMissions
    let disabled_res = rpc(&ctx, &mut sess, "agentMgr", "GetDisabledMissions", &[])
        .await
        .expect("agentMgr.GetDisabledMissions");
    assert_eq!(disabled_res, PyRep::List(Vec::new()));

    // 3. agentMgr.GetPlausibleMissionIDs
    let plausible_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetPlausibleMissionIDs",
        &[],
    )
    .await
    .expect("agentMgr.GetPlausibleMissionIDs");
    match plausible_res {
        PyRep::List(mids) => {
            assert!(!mids.is_empty(), "Plausible missions list must not be empty");
            assert!(mids.len() <= 25, "Plausible missions sample should be <= 25");
        }
        other => panic!("Expected PyRep::List from GetPlausibleMissionIDs, got: {other:?}"),
    }

    // 4. agentMgr.GetMyEpicArcStatus -> dict {epicArcID: {missionID: KeyVal}} (#639)
    let epic_status_res = rpc(&ctx, &mut sess, "agentMgr", "GetMyEpicArcStatus", &[])
        .await
        .expect("agentMgr.GetMyEpicArcStatus");
    assert!(matches!(epic_status_res, PyRep::Dict(_)));

    // 5. agentMgr.GetMessagesForEpicArcMissions
    let epic_msgs_res = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetMessagesForEpicArcMissions",
        &[],
    )
    .await
    .expect("agentMgr.GetMessagesForEpicArcMissions");
    assert!(matches!(
        eve_testkit::client_contract::unwrap_envelope(&epic_msgs_res, false),
        PyRep::Dict(_)
    ));
}

#[tokio::test]
async fn test_vote_manager_cases_and_actions() {
    // parity: rpc:voteManager.CanViewVotes, rpc:voteManager.CanRunForCEO, rpc:voteManager.GetVoteCasesByCorporation, rpc:voteManager.GetVoteCase, rpc:voteManager.GetVoteCaseOptions, rpc:voteManager.GetVotes, rpc:voteManager.InsertVoteCase, rpc:voteManager.InsertVote, rpc:voteManager.GetCorpSanctionedActions, rpc:voteManager.ActivateSanctionedAction
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let mut sess = setup_pilot(&ctx, 505, "demo", "demo-secret", PILOT1).await;
    let corp_id = 98_000_101_i64;

    // 1. CanViewVotes & CanRunForCEO without Corporation Management skill (3363)
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(PILOT1).or_default().remove(&3363);
    });
    let can_view_init = rpc(&ctx, &mut sess, "voteManager", "CanViewVotes", &[])
        .await
        .expect("voteManager.CanViewVotes init");
    assert_eq!(can_view_init, PyRep::Bool(false));

    let can_run_init = rpc(&ctx, &mut sess, "voteManager", "CanRunForCEO", &[])
        .await
        .expect("voteManager.CanRunForCEO init");
    assert_eq!(can_run_init, PyRep::Bool(false));

    // Train Corporation Management skill level 5
    ctx.db.with_mut_snapshot(|snap| {
        let sk = snap.skills.entry(PILOT1).or_default();
        sk.insert(
            3363,
            TrainedSkillRecord {
                type_id: 3363,
                level: 5,
                skill_points: 256_000.0,
            },
        );

        // Seed player corporation with PILOT1 as CEO and initial director
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "EvoMu Shareholder Collective".into();
                __corp.ticker = "ESHC".into();
                __corp.ceo_id = PILOT1;
                __corp.alliance_id = None;
                __corp.tax_rate = 0.05;
                __corp.members = HashSet::from([PILOT1, CANDIDATE_CEO]);
                __corp.member_roles = HashMap::from([(PILOT1, u64::MAX)]);
                __corp.applications = HashMap::new();
                __corp.description = "Corporate governance voting test corporation".into();
                __corp.url = "".into();
                __corp.hq_station_id = None;
                __corp.wallet_divisions = Vec::new();
                let __mw = IskCents::from_isk(10_000_000);
                if __mw.0 != 0 { __corp.set_division_balance(1, __mw); } else { __corp.ensure_wallet_divisions(); }
                __corp },
        );
        if let Some(ch) = snap.characters.get_mut(&PILOT1) {
            ch.corporation_id = corp_id;
        }
        if let Some(ch) = snap.characters.get_mut(&CANDIDATE_CEO) {
            ch.corporation_id = corp_id;
        }
    });
    sess.corporation_id = Some(corp_id);

    // Verify CanViewVotes and CanRunForCEO now return true
    let can_view_trained = rpc(&ctx, &mut sess, "voteManager", "CanViewVotes", &[])
        .await
        .expect("voteManager.CanViewVotes trained");
    assert_eq!(can_view_trained, PyRep::Bool(true));

    let can_run_trained = rpc(&ctx, &mut sess, "voteManager", "CanRunForCEO", &[])
        .await
        .expect("voteManager.CanRunForCEO trained");
    assert_eq!(can_run_trained, PyRep::Bool(true));

    // 2. voteManager.InsertVoteCase (V24 layout with custom voteCaseOptions Rowset)
    let custom_opts = PyRep::rowset(
        vec!["optionText", "parameter", "parameter1", "parameter2"],
        vec![
            vec![
                PyRep::String("Elect Candidate CEO".into()),
                PyRep::Integer(CANDIDATE_CEO),
                PyRep::None,
                PyRep::None,
            ],
            vec![
                PyRep::String("Keep Current Leadership".into()),
                PyRep::Integer(0),
                PyRep::None,
                PyRep::None,
            ],
        ],
    );
    let insert_case_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "InsertVoteCase",
        &[
            PyRep::Integer(corp_id),
            PyRep::String("CEO Election 2026".into()),
            PyRep::String("Elect candidate as new corporation CEO".into()),
            PyRep::Integer(0), // voteType = 0 (CEO Election)
            custom_opts,
            PyRep::Integer(1), // 1 day duration
        ],
    )
    .await
    .expect("voteManager.InsertVoteCase");
    let case_id = insert_case_res
        .dict_get("voteCaseID")
        .and_then(|v| match v {
            PyRep::Integer(i) => Some(*i),
            _ => None,
        })
        .expect("voteCaseID in InsertVoteCase result");
    assert_eq!(insert_case_res.dict_get("voteType"), Some(&PyRep::Integer(0)));
    assert_eq!(
        insert_case_res.dict_get("parameter"),
        Some(&PyRep::Integer(CANDIDATE_CEO))
    );

    let has_case = ctx.db.with_snapshot(|snap| {
        snap.corp_vote_cases
            .get(&case_id)
            .is_some_and(|c| c.corporation_id == corp_id && c.options.len() == 2)
    });
    assert!(
        has_case,
        "InsertVoteCase must persist vote case and custom options in snapshot corp_vote_cases"
    );

    // Non-member candidate fails with CandidateNotMember
    let invalid_cand_err = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "InsertVoteCase",
        &[
            PyRep::String("Hostile Takeover".into()),
            PyRep::String("Attempt election of non-member outsider".into()),
            PyRep::Integer(0), // CEO Election
            PyRep::Integer(99_999_999),
        ],
    )
    .await
    .expect_err("CEO election for non-member must fail");
    assert_eq!(invalid_cand_err.code, "CandidateNotMember");

    // 3. voteManager.GetVoteCasesByCorporation (default grouped {2: CRowset, 1: CRowset}, open status=2, closed status=1)
    let cases_grouped = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetVoteCasesByCorporation",
        &[PyRep::Integer(corp_id)],
    )
    .await
    .expect("voteManager.GetVoteCasesByCorporation default");
    let PyRep::Dict(grouped_entries) = &cases_grouped else {
        panic!("expected Dict {{2: CRowset, 1: CRowset}}, got {cases_grouped:?}");
    };
    let open_crowset = grouped_entries
        .iter()
        .find(|(k, _)| k == &PyRep::Integer(2))
        .map(|(_, v)| v)
        .expect("key 2 open CRowset");
    assert_eq!(open_crowset.crowset_rows().expect("open CRowset").len(), 1);
    let closed_crowset = grouped_entries
        .iter()
        .find(|(k, _)| k == &PyRep::Integer(1))
        .map(|(_, v)| v)
        .expect("key 1 closed CRowset");
    assert_eq!(closed_crowset.crowset_rows().expect("closed CRowset").len(), 0);

    let cases_open = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetVoteCasesByCorporation",
        &[PyRep::Integer(corp_id), PyRep::Integer(2)],
    )
    .await
    .expect("voteManager.GetVoteCasesByCorporation open");
    assert_eq!(cases_open.crowset_rows().expect("expected CRowset").len(), 1);
    let cases_closed = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetVoteCasesByCorporation",
        &[PyRep::Integer(corp_id), PyRep::Integer(1)],
    )
    .await
    .expect("voteManager.GetVoteCasesByCorporation closed");
    assert_eq!(
        cases_closed.crowset_rows().expect("expected CRowset").len(),
        0,
        "open vote case must not appear in closed filter"
    );

    // 4. voteManager.GetVoteCase (2-arg (corpID, voteCaseID) + VoteCaseNotFound on unknown/wrong corp)
    assert!(
        rpc(
            &ctx,
            &mut sess,
            "voteManager",
            "GetVoteCase",
            &[PyRep::Integer(corp_id), PyRep::Integer(999_999)]
        )
        .await
        .is_err(),
        "unknown voteCaseID must return VoteCaseNotFound"
    );
    assert!(
        rpc(
            &ctx,
            &mut sess,
            "voteManager",
            "GetVoteCase",
            &[PyRep::Integer(98_999_999), PyRep::Integer(case_id)]
        )
        .await
        .is_err(),
        "wrong corpID must return VoteCaseNotFound"
    );
    let single_case_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetVoteCase",
        &[PyRep::Integer(corp_id), PyRep::Integer(case_id)],
    )
    .await
    .expect("voteManager.GetVoteCase");
    assert!(matches!(single_case_res, PyRep::DBRow { .. }));
    assert!(
        single_case_res
            .dbrow_get("startDateTime")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            >= 116_444_736_000_000_000
    );

    // 5. voteManager.GetVoteCaseOptions (persisted custom options + VoteCaseNotFound on wrong corp)
    assert!(
        rpc(
            &ctx,
            &mut sess,
            "voteManager",
            "GetVoteCaseOptions",
            &[PyRep::Integer(98_999_999), PyRep::Integer(case_id)]
        )
        .await
        .is_err()
    );
    let opts_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetVoteCaseOptions",
        &[PyRep::Integer(corp_id), PyRep::Integer(case_id)],
    )
    .await
    .expect("voteManager.GetVoteCaseOptions");
    if let PyRep::Rowset { columns, rows } = &opts_res {
        assert!(columns.contains(&"parameter".to_string()));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][2], PyRep::String("Elect Candidate CEO".into()));
        assert_eq!(rows[0][3], PyRep::Integer(CANDIDATE_CEO));
    } else {
        panic!("expected Rowset from GetVoteCaseOptions");
    }

    // 6. voteManager.InsertVote (vote for option 1: "Elect Candidate CEO")
    let insert_vote_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "InsertVote",
        &[
            PyRep::Integer(case_id),
            PyRep::Integer(1), // Option 1 ("Elect Candidate CEO")
        ],
    )
    .await
    .expect("voteManager.InsertVote");
    assert_eq!(
        insert_vote_res.dict_get("voteCaseID"),
        Some(&PyRep::Integer(case_id))
    );
    assert_eq!(insert_vote_res.dict_get("optionID"), Some(&PyRep::Integer(1)));

    let has_ballot = ctx.db.with_snapshot(|snap| {
        snap.corp_vote_ballots
            .get(&(case_id, PILOT1))
            .is_some_and(|b| b.option_id == 1)
    });
    assert!(
        has_ballot,
        "InsertVote must persist vote record in snapshot corp_vote_ballots"
    );

    // Cross-corporation InsertVote & ActivateSanctionedAction must fail with CorpAccessDenied
    const OUTSIDER_CHAR: i64 = 90_000_999;
    const OUTSIDER_CORP: i64 = 98_999_999;
    ctx.db.with_mut_snapshot(|snap| {
        let mut outsider = snap.characters[&CANDIDATE_CEO].clone();
        outsider.character_id = OUTSIDER_CHAR;
        outsider.user_id = 999;
        outsider.name = "Outsider Voter".into();
        outsider.corporation_id = OUTSIDER_CORP;
        snap.characters.insert(OUTSIDER_CHAR, outsider);
        let mut ocorp = CorporationRecord::default();
        ocorp.corporation_id = OUTSIDER_CORP;
        ocorp.name = "Outsider Corp".into();
        ocorp.ticker = "OUTS".into();
        ocorp.ceo_id = OUTSIDER_CHAR;
        ocorp.members = HashSet::from([OUTSIDER_CHAR]);
        ocorp.member_roles = HashMap::from([(OUTSIDER_CHAR, u64::MAX)]);
        snap.corporations.insert(OUTSIDER_CORP, ocorp);
    });
    let mut outsider_sess = SessionState::new(506);
    outsider_sess.user_id = Some(999);
    outsider_sess.character_id = Some(OUTSIDER_CHAR);
    outsider_sess.corporation_id = Some(OUTSIDER_CORP);
    outsider_sess.corp_role = u64::MAX;
    let cross_vote_err = rpc(
        &ctx,
        &mut outsider_sess,
        "voteManager",
        "InsertVote",
        &[PyRep::Integer(case_id), PyRep::Integer(1)],
    )
    .await
    .expect_err("Cross-corp InsertVote must fail");
    assert_eq!(cross_vote_err.code, "CorpAccessDenied");
    let cross_act_err = rpc(
        &ctx,
        &mut outsider_sess,
        "voteManager",
        "ActivateSanctionedAction",
        &[PyRep::Integer(case_id)],
    )
    .await
    .expect_err("Cross-corp ActivateSanctionedAction must fail");
    assert!(matches!(
        cross_act_err.code.as_str(),
        "CorpAccessDenied" | "CorpRoleDenied"
    ));

    // 7. voteManager.GetVotes
    let votes_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetVotes",
        &[PyRep::Integer(corp_id), PyRep::Integer(case_id)],
    )
    .await
    .expect("voteManager.GetVotes");
    assert!(matches!(votes_res, PyRep::Rowset { .. }));

    // 8. voteManager.GetCorpSanctionedActions
    let sa_early_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetCorpSanctionedActions",
        &[PyRep::Integer(corp_id)],
    )
    .await
    .expect("voteManager.GetCorpSanctionedActions early");
    if let PyRep::Rowset { rows, .. } = &sa_early_res {
        assert_eq!(rows.len(), 0, "No sanctioned actions while vote is still open");
    }

    // 9. Activating before voting period ends fails with VoteStillOpen
    let early_act_err = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "ActivateSanctionedAction",
        &[PyRep::Integer(case_id)],
    )
    .await
    .expect_err("Activating sanctioned action early must fail");
    assert_eq!(early_act_err.code, "VoteStillOpen");

    // Advance clock past the 24-hour voting window (86,400s)
    ctx.advance_secs(86_401);

    // After voting ends and passed, GetCorpSanctionedActions returns the case
    let sa_ready_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "GetCorpSanctionedActions",
        &[PyRep::Integer(corp_id)],
    )
    .await
    .expect("voteManager.GetCorpSanctionedActions ready");
    if let PyRep::Rowset { rows, .. } = &sa_ready_res {
        assert_eq!(rows.len(), 1, "Passed vote case must appear in sanctioned actions");
    }

    // 10. voteManager.ActivateSanctionedAction
    let act_res = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "ActivateSanctionedAction",
        &[PyRep::Integer(case_id)],
    )
    .await
    .expect("voteManager.ActivateSanctionedAction");
    assert_eq!(act_res.dict_get("voteCaseID"), Some(&PyRep::Integer(case_id)));
    assert_eq!(act_res.dict_get("activated"), Some(&PyRep::Bool(true)));

    // Verify DB snapshot reflects new CEO and executed flag
    let (new_ceo, is_executed) = ctx.db.with_snapshot(|snap| {
        let ceo = snap.corporations.get(&corp_id).map(|c| c.ceo_id);
        let exec = snap.corp_vote_cases.get(&case_id).map(|c| c.executed).unwrap_or(false);
        (ceo, exec)
    });
    assert_eq!(
        new_ceo,
        Some(CANDIDATE_CEO),
        "ActivateSanctionedAction must mutate CEO ID in world snapshot"
    );
    assert!(is_executed, "ActivateSanctionedAction must set executed flag in snapshot");

    // Activating again fails with VoteAlreadyActivated
    let double_act_err = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "ActivateSanctionedAction",
        &[PyRep::Integer(case_id)],
    )
    .await
    .expect_err("Activating already activated sanctioned action must fail");
    assert_eq!(double_act_err.code, "VoteAlreadyActivated");
}

#[tokio::test]
async fn test_r3_track4_agents_skills_corp_and_clones_regressions() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let mut sess = setup_pilot(&ctx, 1401, "demo", "demo-secret", PILOT1).await;

    // 1. Issue #132: BuyDatacores rejects i64-to-i32 overflow / out-of-range qty
    let (rnd_agent_id, rnd_station_id) = ctx
        .sde
        .agents
        .values()
        .find(|a| (a.agent_type_id == 4 || a.division_id == 18) && a.station_id.is_some())
        .map(|a| (a.agent_id, a.station_id.unwrap()))
        .unwrap_or((KNOWN_AGENT_ID, 60_003_760));
    sess.station_id = Some(rnd_station_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT1) {
            ch.station_id = Some(rnd_station_id);
        }
    });
    let dc_err = rpc(
        &ctx,
        &mut sess,
        "agentMgr",
        "DoAction",
        &[
            PyRep::Integer(14), // BuyDatacores
            PyRep::Integer(rnd_agent_id),
            PyRep::Integer(4_294_967_295), // i64 that truncates to -1 as i32
        ],
    )
    .await
    .expect_err("BuyDatacores with i64 > 100_000 must fail");
    assert_eq!(dc_err.code, "InvalidDatacoreQuantity");

    // 2. Issue #133: ApplyFreeSkillPoints enforces skill prerequisites and Alpha 5M SP cap
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT1) {
            ch.clone_grade = 1; // Alpha
            ch.skill_points = 5_000_000.0;
            ch.free_skill_points = 100_000.0;
        }
        let sk = snap.skills.entry(PILOT1).or_default();
        sk.insert(3380, TrainedSkillRecord { type_id: 3380, level: 1, skill_points: 250.0 });
    });
    let alpha_sp_err = rpc(
        &ctx,
        &mut sess,
        "skillMgr2",
        "ApplyFreeSkillPoints",
        &[PyRep::Integer(3380), PyRep::Integer(10_000)],
    )
    .await
    .expect_err("Alpha clone at 5M SP cannot apply free SP");
    assert_eq!(alpha_sp_err.code, "AlphaCloneSpCapExceeded");

    // 3. Issue #134 & #136: Sanctioned share creation credits corporation treasury, and PayoutDividend excludes treasury shares
    let corp_id = 98_400_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "R3 Governance Corp".into();
                __corp.ticker = "R3GC".into();
                __corp.ceo_id = PILOT1;
                __corp.members = HashSet::from([PILOT1, CANDIDATE_CEO]);
                __corp.member_roles = HashMap::from([(PILOT1, u64::MAX), (CANDIDATE_CEO, 0)]);
                __corp.set_division_balance(1, IskCents::from_isk(10_000_000));
                __corp },
        );
        if let Some(c) = snap.corporations.get_mut(&corp_id) {
            c.ensure_wallet_divisions();
        }
        if let Some(ch) = snap.characters.get_mut(&PILOT1) {
            ch.corporation_id = corp_id;
        }
        if let Some(ch) = snap.characters.get_mut(&CANDIDATE_CEO) {
            ch.corporation_id = corp_id;
        }
        let gov = snap.corp_governance.entry(corp_id).or_default();
        gov.company_shares = 500;
        gov.shares.insert(corp_id, 500);
        gov.shares.insert(PILOT1, 500);
    });
    sess.corporation_id = Some(corp_id);
    sess.corp_role = u64::MAX;

    // Non-shareholder member CANDIDATE_CEO cannot vote when shares exist
    let vc_rep = rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "InsertVoteCase",
        &[
            PyRep::String("Mint 1000 Shares".into()),
            PyRep::String("Issue new treasury shares".into()),
            PyRep::Integer(5), // Create Shares
            PyRep::Integer(1_000),
        ],
    )
    .await
    .expect("InsertVoteCase share creation");
    let share_vc_id = vc_rep.dict_get("voteCaseID").and_then(|v| v.as_i64()).unwrap();

    let mut non_sh_sess = setup_pilot(&ctx, 1402, "other", "other-secret", CANDIDATE_CEO).await;
    non_sh_sess.corporation_id = Some(corp_id);
    non_sh_sess.corp_role = 0;
    let non_sh_vote = rpc(
        &ctx,
        &mut non_sh_sess,
        "voteManager",
        "InsertVote",
        &[PyRep::Integer(share_vc_id), PyRep::Integer(1)],
    )
    .await
    .expect_err("Zero-share member must not vote when shares exist");
    assert_eq!(non_sh_vote.code, "CorpAccessDenied");

    // Shareholder PILOT1 votes Yes and activates after voting closes -> shares go to corp_id treasury
    rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "InsertVote",
        &[PyRep::Integer(share_vc_id), PyRep::Integer(1)],
    )
    .await
    .expect("Shareholder vote");
    ctx.advance_secs(86_401);
    rpc(
        &ctx,
        &mut sess,
        "voteManager",
        "ActivateSanctionedAction",
        &[PyRep::Integer(share_vc_id)],
    )
    .await
    .expect("ActivateSanctionedAction share creation");
    let (treasury_shares, pilot_shares) = ctx.db.with_snapshot(|snap| {
        let g = &snap.corp_governance[&corp_id];
        (
            g.shares.get(&corp_id).copied().unwrap_or(0),
            g.shares.get(&PILOT1).copied().unwrap_or(0),
        )
    });
    assert_eq!(treasury_shares, 1_500, "New shares must be minted to corporation treasury");
    assert_eq!(pilot_shares, 500, "Activating director must not personally receive newly minted shares");

    // PayoutDividend to shareholders pays PILOT1 their proportional share (500 / 2000 = 25%) without burning treasury shares
    let p1_bal_before = ctx.db.get_character(PILOT1).unwrap().balance;
    let corp_bal_before = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].wallet_divisions[0].balance);
    rpc(
        &ctx,
        &mut sess,
        "corpRegistry",
        "PayoutDividend",
        &[PyRep::Real(1_000_000.0), PyRep::Bool(true), PyRep::Integer(1)],
    )
    .await
    .expect("PayoutDividend excluding treasury shares");
    let p1_bal_after = ctx.db.get_character(PILOT1).unwrap().balance;
    let corp_bal_after = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].wallet_divisions[0].balance);
    assert_eq!(p1_bal_after.0 - p1_bal_before.0, 25_000_000);
    assert_eq!(corp_bal_before.0 - corp_bal_after.0, 25_000_000);

    // 4. Issue #135: Non-director cannot call UpdateAttributes
    let upd_err = rpc(&ctx, &mut non_sh_sess, "corpRegistry", "UpdateAttributes", &[])
        .await
        .expect_err("Non-director UpdateAttributes must fail");
    assert_eq!(upd_err.code, "CorpRoleDenied");
}
