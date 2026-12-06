//! Social-layer security, validation, node graph, C9 typed-handler, and GM/character tests (`#1682`).
//!
//! Relocated from `crates/eve-server` to keep crate layering acyclic while preserving every
//! assertion under [`crate::service_layer_bundle`].

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::{
    corp_roles, ContractRecord, CorpMemberRoleAssignment, CorporationRecord, InventoryFlag,
    InventoryItemRecord, IskCents, JumpCloneRecord, NpeProgressRecord, PersistedNegKind,
    PersistedWarNegotiation, UpwellStructureRecord, VirtualServerClock, WarRecord,
    WorldRepository, WorldStateSnapshot, CharacterRecord,
};
use eve_destiny::{Ball, CombatState, DVec3, MovementMode, SlimItemMeta};
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn new_social_ctx(now_unix: u64) -> ServerContext {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), db)
        .with_service_layer_bundle(crate::service_layer_bundle());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
    ctx
}

fn mk_char(
    snap: &WorldStateSnapshot,
    id: i64,
    uid: u64,
    corp: i64,
    st: i64,
    ship: i64,
) -> CharacterRecord {
    let mut ch = snap.characters.values().next().unwrap().clone();
    ch.character_id = id;
    ch.user_id = uid;
    ch.name = format!("Pilot_{id}");
    ch.corporation_id = corp;
    ch.station_id = Some(st);
    ch.home_station_id = st;
    ch.active_ship_id = ship;
    ch.clone_grade = 2;
    ch.balance = IskCents(1_000_000_000_00);
    ch
}

fn mk_sess(uid: i64, cid: i64, corp: i64, roles: u64, st: i64, ship: i64) -> SessionState {
    let mut s = SessionState::default();
    s.user_id = Some(uid as u64);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp);
    s.corp_role = roles;
    s.station_id = Some(st);
    s.solar_system_id = Some(30000142);
    s.ship_id = Some(ship);
    s
}

#[allow(clippy::too_many_arguments)]
fn custom_type(
    sde: &SdeRegistry,
    type_id: u32,
    group_id: u32,
    category_id: u32,
    volume: f64,
    capacity: f64,
    name: &str,
    attrs: &[(u16, f64)],
    effects: &[u16],
) -> InvType {
    let mut t = sde.types.get(&587).expect("Rifter seed").clone();
    t.type_id = type_id;
    t.group_id = group_id;
    t.category_id = category_id;
    t.volume = volume;
    t.capacity = capacity;
    t.name = name.into();
    t.default_attributes.clear();
    for &(k, v) in attrs {
        t.default_attributes.insert(k, v);
    }
    t.effect_ids = effects.to_vec();
    t
}

fn make_gm_qa_ctx() -> ServerContext {
    let mut sde = (*shared_sde()).clone();
    let specs: &[(u32, u32, u32, f64, f64, &str, &[(u16, f64)], &[u16])] = &[
        (
            996_001,
            25,
            6,
            2_500.0,
            200.0,
            "Warp Frigate",
            &[
                (600, 5.0),
                (153, 5e-5),
                (482, 500.0),
                (4, 1_000_000.0),
                (12, 4.0),
                (13, 4.0),
                (14, 4.0),
                (1137, 3.0),
                (1547, 1.0),
            ],
            &[],
        ),
        (996_002, 513, 6, 500_000.0, 200_000.0, "Obelisk Freighter", &[(600, 1.5), (153, 2e-5), (482, 2_000.0)], &[]),
        (996_003, 941, 6, 250_000.0, 40_000.0, "Orca", &[(600, 2.0), (153, 3e-5), (482, 2_000.0)], &[]),
        (996_004, 485, 6, 500_000.0, 10_000.0, "Naglfar Capital", &[(600, 1.5), (153, 2e-5), (482, 5_000.0)], &[]),
        (996_005, 193, 7, 5.0, 0.0, "Covert Ops Cloaking Device II", &[(1034, 1.0)], &[12]),
        (996_006, 330, 7, 5.0, 0.0, "Improved Cloaking Device II", &[], &[12]),
        (996_007, 46, 7, 5.0, 0.0, "1MN Afterburner II", &[(12, 1.0)], &[12]),
        (996_008, 60, 7, 5.0, 0.0, "Damage Control II", &[(11, 1.0)], &[11]),
        (996_009, 773, 7, 5.0, 0.0, "Small Trimark Armor Pump I", &[(2663, 1.0), (1547, 1.0)], &[2663]),
        (996_010, 954, 32, 5.0, 0.0, "Tengu Offensive", &[(3772, 1.0)], &[3772]),
        (996_011, 100, 18, 5.0, 0.0, "Hobgoblin II", &[], &[]),
    ];
    for &(tid, gid, cat, vol, cap, name, attrs, effects) in specs {
        sde.types.insert(tid, custom_type(&sde, tid, gid, cat, vol, cap, name, attrs, effects));
    }
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db)
        .with_service_layer_bundle(crate::service_layer_bundle());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx
}

#[allow(clippy::too_many_arguments)]
fn put_item(
    ctx: &ServerContext,
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id,
                owner_id,
                location_id,
                flag,
                quantity,
                singleton,
                version: 1,
                ..Default::default()
            },
        );
    });
}

#[allow(clippy::too_many_arguments)]
async fn spawn_ship(
    ctx: &ServerContext,
    sys_id: u32,
    ball_id: i64,
    type_id: u32,
    group_id: u32,
    owner_id: i64,
    pos: DVec3,
    cap: f64,
    scrambled: bool,
    cloaked: bool,
) {
    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys.remove_ball(ball_id).await;
    let _ = sys
        .spawn_ball_with_meta(
            Ball {
                id: ball_id,
                type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 1_000.0,
                max_shield_hp: 1_000.0,
                armor_hp: 1_000.0,
                max_armor_hp: 1_000.0,
                structure_hp: 1_000.0,
                max_structure_hp: 1_000.0,
                capacitor: cap,
                max_capacitor: 1_000.0,
                warp_scramble_strength: if scrambled { 2 } else { 0 },
                is_cloaked: cloaked,
                ..Default::default()
            },
            SlimItemMeta {
                group_id,
                category_id: 6,
                owner_id,
                char_id: Some(owner_id),
                corp_id: 98_000_001,
                ..Default::default()
            },
        )
        .await;
}

#[tokio::test]
async fn r6_t3_01_biomass_destroys_ephemeral_implants_boosters_clones_and_protects_contracts() {
    let now = 1_700_000_000;
    let ctx = new_social_ctx(now);
    let (st, corp, ceo, ch) = (60003760, 98_500_001, 90_500_001, 90_500_002);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            corp,
            {
                let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp;
                __corp.name = "BioCorp".into();
                __corp.ticker = "BIO".into();
                __corp.ceo_id = ceo;
                __corp.hq_station_id = Some(st);
                __corp.members = [ceo, ch].into();
                __corp.member_roles = [(ceo, u64::MAX), (ch, 0)].into();
                __corp
            },
        );
        let c_rec = mk_char(snap, ch, 7001, corp, st, 77_000_002);
        snap.characters.insert(ch, c_rec);
        for (id, tid, oid, loc, flag) in [
            (77_000_001, 27, corp, st, InventoryFlag::CorpSAG1),
            (77_000_002, 670, ch, st, InventoryFlag::Hangar),
            (77_000_003, 9899, ch, ch, InventoryFlag::Implant),
            (77_000_004, 28674, ch, ch, InventoryFlag::Booster),
            (77_000_005, 3468, ch, st, InventoryFlag::Hangar),
            (77_000_006, 27, ch, st, InventoryFlag::Locked),
        ] {
            snap.items.insert(
                id,
                InventoryItemRecord {
                    item_id: id,
                    type_id: tid,
                    owner_id: oid,
                    location_id: loc,
                    flag,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        snap.active_implants.insert(ch, vec![9899]);
        snap.jump_clones.insert(
            ch,
            vec![JumpCloneRecord {
                jump_clone_id: 1,
                location_id: st,
                character_id: ch,
                implants: vec![20499],
            }],
        );
        snap.contracts.insert(
            88_000_001,
            ContractRecord {
                contract_id: 88_000_001,
                issuer_id: ceo,
                acceptor_id: Some(ch),
                contract_type: "ItemExchange".into(),
                status: "InProgress".into(),
                title: "Locked".into(),
                start_station_id: st,
                end_station_id: st,
                item_ids: vec![77_000_006],
                expiration_unix: now + 86_400,
                ..Default::default()
            },
        );
    });

    let mut s = mk_sess(7001, ch, corp, 0, st, 77_000_002);
    let kw = HashMap::new();
    ctx.dispatch_rpc(
        &mut s,
        "charUnboundMgr",
        None,
        "PrepareCharacterForDelete",
        &[PyRep::Integer(ch)],
        &kw,
        None,
    )
    .await
    .unwrap();
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now + 36_001)));
    ctx.dispatch_rpc(
        &mut s,
        "charUnboundMgr",
        None,
        "DeleteCharacter",
        &[PyRep::Integer(ch)],
        &kw,
        None,
    )
    .await
    .unwrap();
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&77_000_003));
        assert!(!snap.items.contains_key(&77_000_004));
        assert!(!snap.items.contains_key(&77_000_005));
        assert!(!snap.active_implants.contains_key(&ch));
        assert!(!snap.jump_clones.contains_key(&ch));
        assert_ne!(snap.items[&77_000_006].flag, InventoryFlag::CorpSAG1);
        assert_eq!(snap.items[&77_000_002].flag, InventoryFlag::CorpSAG1);
    });
}

#[tokio::test]
async fn r6_t3_03_personnel_manager_escalation_title_delay_and_role_drop_stasis_enforced() {
    let ctx = new_social_ctx(1_700_000_000);
    let (st, corp, ceo, pm, target) =
        (60003760, 98_500_020, 90_500_020, 90_500_021, 90_500_022);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            corp,
            {
                let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp;
                __corp.name = "GovCorp".into();
                __corp.ticker = "GOVC".into();
                __corp.ceo_id = ceo;
                __corp.hq_station_id = Some(st);
                __corp.members = [ceo, pm, target].into();
                __corp.member_roles = [
                    (ceo, u64::MAX),
                    (pm, corp_roles::ROLE_PERSONNEL_MANAGER),
                    (target, 0),
                ]
                .into();
                __corp
            },
        );
        snap.corp_governance
            .entry(corp)
            .or_default()
            .titles
            .insert(1, ("Treasury".into(), 1u64 << 13));
        for (cid, r) in [
            (ceo, u64::MAX),
            (pm, corp_roles::ROLE_PERSONNEL_MANAGER),
            (target, 0),
        ] {
            let c_rec = mk_char(snap, cid, cid as u64, corp, st, 0);
            snap.characters.insert(cid, c_rec);
            snap.corp_role_assignments.insert(
                (corp, cid),
                CorpMemberRoleAssignment {
                    character_id: cid,
                    roles: r,
                    ..Default::default()
                },
            );
        }
    });

    let mut pm_s = mk_sess(pm, pm, corp, corp_roles::ROLE_PERSONNEL_MANAGER, st, 0);
    let kw = HashMap::new();
    for (prop, val) in [("grantableRoles", (1i64 << 13) | (1i64 << 32)), ("titleMask", 1)] {
        assert_eq!(
            ctx.dispatch_rpc(
                &mut pm_s,
                "corpRegistry",
                None,
                "ExecuteActions",
                &[
                    PyRep::List(vec![PyRep::Integer(pm)]),
                    PyRep::List(vec![PyRep::Tuple(vec![
                        PyRep::String("set".into()),
                        PyRep::String(prop.into()),
                        PyRep::Integer(val),
                    ])]),
                ],
                &kw,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "CrpAccessDenied"
        );
    }

    let mut ceo_s = mk_sess(ceo, ceo, corp, u64::MAX, st, 0);
    ctx.dispatch_rpc(
        &mut ceo_s,
        "corpRegistry",
        None,
        "ExecuteActions",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::String("SetTitle".into()),
            PyRep::Integer(target),
            PyRep::Integer(1),
        ])])],
        &kw,
        None,
    )
    .await
    .unwrap();
    ctx.db.with_snapshot(|snap| {
        assert!(snap.corp_governance[&corp]
            .pending_title_role_grants
            .contains_key(&target));
        assert!(!snap.corp_governance[&corp]
            .role_drop_timestamps
            .contains_key(&target));
    });

    ctx.dispatch_rpc(
        &mut ceo_s,
        "corpRegistry",
        None,
        "ExecuteActions",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::String("SetTitle".into()),
            PyRep::Integer(target),
            PyRep::Integer(0),
        ])])],
        &kw,
        None,
    )
    .await
    .unwrap();
    ctx.db.with_snapshot(|snap| {
        assert!(snap.corp_governance[&corp]
            .role_drop_timestamps
            .contains_key(&target));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_t3_05_war_surrender_cannot_be_reaccepted_to_drain_corp_wallet() {
    let now = 1_700_000_000;
    let ctx = new_social_ctx(now);
    let (loser, winner, l_ceo, w_ceo, war_id) =
        (98_500_040, 98_500_041, 90_500_040, 90_500_041, 55_001i64);
    ctx.db.with_mut_snapshot(|snap| {
        for (cid, ceo, bal) in [
            (loser, l_ceo, 5_000_000_000i64),
            (winner, w_ceo, 100_000_000i64),
        ] {
            let mut corp_rec = {
                let mut __corp = CorporationRecord::default();
                __corp.corporation_id = cid;
                __corp.name = "WarCorp".into();
                __corp.ticker = "WAR".into();
                __corp.ceo_id = ceo;
                __corp.members = [ceo].into();
                __corp.member_roles = [(ceo, u64::MAX)].into();
                __corp.set_division_balance(1, IskCents(bal * 100));
                __corp
            };
            corp_rec.ensure_wallet_divisions();
            corp_rec.wallet_divisions[0].balance = IskCents(bal * 100);
            snap.corporations.insert(cid, corp_rec);
            let c_rec = mk_char(snap, ceo, ceo as u64, cid, 60003760, 0);
            snap.characters.insert(ceo, c_rec);
        }
        snap.structures.insert(
            1_000_000_999_001,
            UpwellStructureRecord {
                structure_id: 1_000_000_999_001,
                owner_corp_id: loser,
                state: "Online".into(),
                ..Default::default()
            },
        );
        snap.wars.insert(
            war_id,
            WarRecord {
                war_id,
                aggressor_corp_id: winner,
                defender_corp_id: loser,
                mutual: false,
                started_unix: now - 3600,
                active: true,
            },
        );
        for nid in [1i64, 2i64] {
            snap.war_state.negotiations.push(PersistedWarNegotiation {
                id: nid,
                war_id,
                kind: PersistedNegKind::Surrender,
                from_corp: loser,
                isk: IskCents(1_000_000_000 * 100),
                message: "Surrender".into(),
                status: eve_db::PersistedNegStatus::Offered,
                effective_unix: None,
                expires_unix: None,
            });
        }
        snap.war_state.next_negotiation_id = 2;
    });

    let mut w_s = mk_sess(w_ceo, w_ceo, winner, u64::MAX, 60003760, 0);
    let kw = HashMap::new();
    ctx.dispatch_rpc(
        &mut w_s,
        "warRegistry",
        None,
        "AcceptSurrender",
        &[PyRep::Integer(1)],
        &kw,
        None,
    )
    .await
    .unwrap();
    let err2 = ctx
        .dispatch_rpc(
            &mut w_s,
            "warRegistry",
            None,
            "AcceptSurrender",
            &[PyRep::Integer(2)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err2.code, "NegotiationNotFound");
    let err_replay = ctx
        .dispatch_rpc(
            &mut w_s,
            "warRegistry",
            None,
            "AcceptSurrender",
            &[PyRep::Integer(1)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_replay.code, "NegotiationNotFound");

    let mut l_s = mk_sess(l_ceo, l_ceo, loser, u64::MAX, 60003760, 0);
    assert_eq!(
        ctx.dispatch_rpc(
            &mut l_s,
            "warRegistry",
            None,
            "CreateSurrenderNegotiation",
            &[
                PyRep::Integer(war_id),
                PyRep::Real(1_000_000_000.0),
                PyRep::String("Retry".into()),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "WarAlreadyEnding"
    );

    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.corporations[&loser].wallet_divisions[0].balance,
            IskCents(4_000_000_000 * 100)
        );
        assert_eq!(
            snap.corporations[&winner].wallet_divisions[0].balance,
            IskCents(1_100_000_000 * 100)
        );
    });
}

/// `#458`: Rejects out-of-order `node_id` jumps and enforces strict key count,
/// value byte length, and serialized JSON blob size bounds in `node_graph.process_client_graph_message`.
#[tokio::test]
async fn r7_458_node_graph_client_message_bounds_blackboard_and_rejects_arbitrary_node_jump() {
    let ctx = crate::test_helpers::test_ctx();
    let cid = 90_000_001_i64;
    let mut sess = crate::test_helpers::auth_session(1, cid, 98_000_001, 30_000_142);
    let kw = HashMap::new();
    let graph_id = 777_002_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.npe_progress.insert(
            cid,
            NpeProgressRecord {
                character_id: cid,
                node_graph_id: graph_id as u32,
                current_node_id: 10,
                completed: false,
                career_goal_progress: HashMap::new(),
                claimed_goals: HashSet::new(),
            },
        );
    });

    let jump_err = ctx
        .dispatch_rpc(
            &mut sess,
            "node_graph",
            None,
            "process_client_graph_message",
            &[
                PyRep::Integer(graph_id),
                PyRep::Integer(25),
                PyRep::String("client_step".into()),
                PyRep::Integer(1),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(jump_err.code, "InvalidArgument");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.npe_progress[&cid].current_node_id),
        10
    );

    let huge_val = "A".repeat(4096);
    ctx.dispatch_rpc(
        &mut sess,
        "node_graph",
        None,
        "process_client_graph_message",
        &[
            PyRep::Integer(graph_id),
            PyRep::Integer(10),
            PyRep::String("client_step".into()),
            PyRep::String(huge_val),
        ],
        &kw,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        ctx.db.with_snapshot(|s| s.npe_progress[&cid].current_node_id),
        11
    );

    let mut rejected = false;
    for i in 0..80 {
        let res = ctx
            .dispatch_rpc(
                &mut sess,
                "node_graph",
                None,
                "process_client_graph_message",
                &[
                    PyRep::Integer(graph_id),
                    PyRep::Integer(10),
                    PyRep::String(format!("flood_key_{i}")),
                    PyRep::String("payload".into()),
                ],
                &kw,
                None,
            )
            .await;
        if res.is_err() {
            rejected = true;
            break;
        }
    }
    assert!(rejected, "flooding beyond 64 keys must return an error");

    ctx.db.with_snapshot(|snap| {
        let parsed = &snap.node_graph_state.node_graph_blackboards[&(cid, graph_id)];
        let raw = serde_json::to_string(parsed).unwrap();
        assert!(raw.len() <= 8192, "blackboard JSON size must stay <= 8192 bytes");
        assert!(parsed.len() <= 64, "blackboard key count must stay <= 64");
        assert!(
            parsed["client_step"].len() <= 1024,
            "blackboard value length must stay <= 1024"
        );
    });
}

#[tokio::test]
async fn character_name_syntax_bloodlines_and_char_unbound_mgr() {
    let ctx = make_gm_qa_ctx();
    let kw = HashMap::new();
    let mut sess = SessionState {
        user_id: Some(1),
        ..Default::default()
    };

    let long_name = "A".repeat(38);
    for (name, expected) in [
        ("Al", false),
        (long_name.as_str(), false),
        (" CCP Test", false),
        ("John  Doe", false),
        ("CCP Helper", false),
        ("Selene O'Neill-Stark", true),
    ] {
        assert_eq!(
            ctx.dispatch_rpc(
                &mut sess,
                "charUnboundMgr",
                None,
                "ValidateNameEx",
                &[PyRep::String(name.into())],
                &kw,
                None,
            )
            .await
            .expect("ValidateNameEx"),
            PyRep::Bool(expected),
            "name syntax check failed for {name:?}"
        );
    }

    let bloodline_ids: Vec<u32> = ctx.sde.bloodlines.keys().copied().collect();
    assert!(!bloodline_ids.is_empty());
    for bl in bloodline_ids {
        let rand_name = ctx
            .dispatch_rpc(
                &mut sess,
                "charUnboundMgr",
                None,
                "GetValidRandomName",
                &[PyRep::Integer(i64::from(bl))],
                &kw,
                None,
            )
            .await
            .expect("GetValidRandomName");
        assert!(
            rand_name.as_str().is_some_and(|s| !s.is_empty()),
            "expected non-empty random name for bloodline {bl}: {rand_name:?}"
        );
    }

    let list_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "GetCharactersToSelect",
            &[],
            &kw,
            None,
        )
        .await
        .unwrap();
    assert!(!matches!(list_rep, PyRep::None));
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "ValidateNameEx",
            &[PyRep::String("Valid Pilot 99".into())],
            &kw,
            None,
        )
        .await
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "ValidateNameEx",
            &[PyRep::String("x".into())],
            &kw,
            None,
        )
        .await
        .unwrap(),
        PyRep::Bool(false)
    );
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "GetValidRandomName",
            &[PyRep::Integer(1)],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "GetValidRandomName",
            &[PyRep::Integer(999_999)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidBloodline"
    );

    let doll = PyRep::Dict(vec![(PyRep::String("pose".into()), PyRep::Integer(1))]);
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidCharacterName"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[PyRep::String("Valid Pilot Name".into())],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidArgument"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()),
                PyRep::Integer(1),
                PyRep::Integer(1),
                PyRep::Integer(5),
                PyRep::Integer(1),
                PyRep::Dict(vec![]),
                PyRep::Dict(vec![]),
                PyRep::Integer(11),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidDollInfo"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()),
                PyRep::Integer(1),
                PyRep::Integer(1),
                PyRep::Integer(5),
                PyRep::Integer(1),
                doll.clone(),
                doll.clone(),
                PyRep::Integer(11),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidGender"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()),
                PyRep::Integer(1),
                PyRep::Integer(999_999),
                PyRep::Integer(1),
                PyRep::Integer(1),
                doll.clone(),
                doll.clone(),
                PyRep::Integer(11),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "CharacterCreationFailed"
    );

    let anc = ctx.sde.ancestries.values().next().expect("seed ancestry");
    let bl_race = ctx.sde.bloodlines[&anc.bloodline_id].race_id;
    let school_id = ctx
        .sde
        .schools
        .values()
        .find(|s| s.race_id == bl_race)
        .expect("seed school")
        .school_id;
    let new_cid = ctx
        .dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()),
                PyRep::Integer(1),
                PyRep::Integer(anc.bloodline_id as i64),
                PyRep::Integer(1),
                PyRep::Integer(anc.ancestry_id as i64),
                doll.clone(),
                doll,
                PyRep::Integer(school_id as i64),
                PyRep::None,
                PyRep::Integer(30_000_142),
            ],
            &kw,
            None,
        )
        .await
        .unwrap()
        .as_i64()
        .unwrap();
    assert!(new_cid > 0);

    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(new_cid)],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert_eq!(sess.character_id, Some(new_cid));
}

#[tokio::test]
async fn character_gm_slash_commands_and_qa_tools_deep() {
    let ctx = make_gm_qa_ctx();
    let kw = HashMap::new();
    let sys_id = 30_000_142u32;
    let c1 = 90_000_001i64;
    let ship_id = 1_800_001i64;
    put_item(
        &ctx,
        ship_id,
        996_001,
        c1,
        sys_id as i64,
        InventoryFlag::None,
        1,
        true,
    );
    ctx.db
        .with_mut_snapshot(|snap| snap.characters.get_mut(&c1).unwrap().active_ship_id = ship_id);
    spawn_ship(&ctx, sys_id, ship_id, 996_001, 25, c1, DVec3::ZERO, 50.0, false, false).await;

    let mut sess = SessionState {
        user_id: Some(1),
        character_id: Some(c1),
        corporation_id: Some(98_000_001),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };

    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "publicQaToolsServer",
            None,
            "SlashCmd",
            &[PyRep::String("/heal".into())],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InsufficientRole"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "publicQaToolsServer",
            None,
            "CanGiveItemForMultifit",
            &[],
            &kw,
            None,
        )
        .await
        .unwrap(),
        PyRep::Bool(false)
    );

    sess.role |= service_roles::ROLE_GML
        | service_roles::ROLE_ADMIN
        | service_roles::ROLE_QA
        | service_roles::ROLE_PROGRAMMER;
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "publicQaToolsServer",
            None,
            "CanGiveItemForMultifit",
            &[],
            &kw,
            None,
        )
        .await
        .unwrap(),
        PyRep::Bool(true)
    );

    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/heal".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    let spawn_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/spawn 996001 1".into())],
            &kw,
            None,
        )
        .await
        .unwrap();
    let spawned_id = spawn_rep
        .dict_get("spawnedID")
        .or_else(|| spawn_rep.dict_get("itemID"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if spawned_id > 0 {
        let _ = ctx
            .dispatch_rpc(
                &mut sess,
                "slash",
                None,
                "SlashCmd",
                &[PyRep::String(format!("/kill {spawned_id}"))],
                &kw,
                None,
            )
            .await;
    }

    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/setattr me 37 555.0".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/getattr me 37".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    for tid in [996_007u32, 996_008, 996_009, 996_011] {
        let fit_res = ctx
            .dispatch_rpc(
                &mut sess,
                "slash",
                None,
                "SlashCmd",
                &[PyRep::String(format!("/fit me {tid}"))],
                &kw,
                None,
            )
            .await;
        assert!(
            fit_res.is_ok(),
            "expected /fit me {tid} to succeed: {fit_res:?}"
        );
    }
    let sub_err = ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/fit me 996010".into())],
            &kw,
            None,
        )
        .await
        .expect_err("subsystem must not fit onto non-T3C frigate");
    assert_eq!(sub_err.code, "FittingValidationFailed");
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/location".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/online".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/tidi 0.5".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/reinforce".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/autotidi 250".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/energy 100".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
    assert!(ctx
        .dispatch_rpc(
            &mut sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/secstatus 2.5".into())],
            &kw,
            None,
        )
        .await
        .is_ok());
}

#[tokio::test]
async fn quasar_c9_social_typed_handlers_direct_dispatch_wire_shapes() {
    let ctx = crate::test_helpers::test_ctx();
    let corp_id = 98_000_001_i64;
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        90_000_001,
        corp_id,
        "C9 Direct Corp",
        "C9DC",
        false,
        u64::MAX,
        None,
    );
    let uid = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&90_000_001).unwrap().user_id);
    let mut sess = SessionState::new(93_602);
    sess.user_id = Some(uid);
    sess.character_id = Some(90_000_001);
    ctx.sync_session(&mut sess);
    let kw = HashMap::new();

    let leave = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "CanLeaveCurrentCorporation",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("CanLeaveCurrentCorporation");
    assert!(matches!(leave, PyRep::Tuple(parts) if parts.len() == 3));

    let reinf = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "GetStructureReinforceDefault",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetStructureReinforceDefault");
    assert_eq!(reinf, PyRep::Tuple(vec![PyRep::Integer(18), PyRep::Integer(0)]));

    let audit = ctx
        .dispatch_rpc(
            &mut sess,
            "corpmgr",
            None,
            "AuditMember",
            &[PyRep::Integer(90_000_001)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("corpmgr.AuditMember");
    assert!(matches!(
        audit,
        PyRep::Tuple(parts) if parts.len() == 2 && matches!(&parts[0], PyRep::Rowset { .. })
    ));

    let peace = ctx
        .dispatch_rpc(
            &mut sess,
            "peaceTreatyMgr",
            None,
            "GetPeaceTreatiesForSession",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetPeaceTreatiesForSession");
    assert_eq!(
        peace,
        PyRep::Tuple(vec![PyRep::List(Vec::new()), PyRep::List(Vec::new())])
    );
}

#[tokio::test]
async fn social_corp_and_contact_rpc_args_reject_unchecked_defaults() {
    let ctx = crate::test_helpers::test_ctx();
    let mut sess = crate::test_helpers::auth_session(1, 90_000_001, 98_000_001, 30_000_142);
    let kw = HashMap::new();

    let err_div = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "PayoutDividend",
            &[PyRep::Bool(false), PyRep::Real(f64::NAN)],
            &kw,
            None,
        )
        .await
        .expect_err("PayoutDividend(NaN) must fail");
    assert_eq!(err_div.code, "InvalidArgument");

    ctx.db.with_mut_snapshot(|s| {
        let mut target = s.characters.values().next().expect("demo char seeded").clone();
        target.character_id = 991_006;
        target.name = "Contact Target".into();
        s.characters.insert(991_006, target);
    });
    let err_contact = ctx
        .dispatch_rpc(
            &mut sess,
            "charMgr",
            None,
            "AddContact",
            &[PyRep::Integer(991_006), PyRep::Real(5.0), PyRep::Integer(2)],
            &kw,
            None,
        )
        .await
        .expect_err("AddContact with non-bool 2 for inWatchlist must fail");
    assert_eq!(err_contact.code, "InvalidArgument");
}
