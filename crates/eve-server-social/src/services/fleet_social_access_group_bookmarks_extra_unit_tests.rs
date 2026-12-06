//! Extra branch-coverage and mutation-killing unit tests for `fleet_social_access_group_bookmarks.rs`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::fleet_social::fleet_social_access_group_bookmarks::{
    acl_folder_updates_arg, folder_access_level, handle, AccessLevel, FOLDER_UPDATED,
};
use crate::services::fleet_social::fleet_social_fleet_ops::fleet_social_fleet_ops_tests::test_ctx_and_clock;
use eve_db::{BookmarkFolderRecord, BookmarkRecord};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use std::collections::HashMap;

fn make_session(char_id: i64, corp_id: i64, role: u64) -> SessionState {
    SessionState {
        user_id: Some(char_id as u64),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        alliance_id: Some(99_000_001),
        solar_system_id: Some(30_000_142),
        corp_role: role,
        ..Default::default()
    }
}

async fn call_agbm(
    ctx: &ServerContext,
    sess: &mut SessionState,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let kw = HashMap::new();
    handle(ctx, sess, "accessGroupBookmarkMgr", method, args, &kw)
        .await
        .expect("accessGroupBookmarkMgr method handled")
}

#[test]
fn folder_access_level_subfolders_groups_and_legacy_fallbacks() {
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let owner_id = 100_000_001_i64;
    let peer_id = 100_000_002_i64;
    let outsider_id = 100_000_003_i64;
    let dir_id = 100_000_004_i64;
    let npc_peer_id = 100_000_005_i64;
    let corp_id = 98_200_001_i64;
    let npc_corp_id = 1_000_009_i64;

    let peer_grunt = make_session(peer_id, corp_id, 0);
    let peer_stale_dir = make_session(peer_id, corp_id, u64::MAX);
    let dir_sess = make_session(dir_id, corp_id, 0);
    let npc_stale_dir = make_session(npc_peer_id, npc_corp_id, u64::MAX);
    let outsider_sess = make_session(outsider_id, 1_000_010, 0);

    ctx.db.with_mut_snapshot(|snap| {
        let template = snap.characters.values().next().cloned().unwrap();
        for (cid, ccorp) in [
            (owner_id, corp_id),
            (peer_id, corp_id),
            (dir_id, corp_id),
            (outsider_id, 1_000_010),
            (npc_peer_id, npc_corp_id),
        ] {
            let mut ch = template.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.corporation_id = ccorp;
            ch.alliance_id = None;
            snap.characters.insert(cid, ch);
        }
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.ceo_id = owner_id;
        corp.members.extend([owner_id, peer_id, dir_id]);
        corp.member_roles
            .insert(dir_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);

        snap.access_groups.insert(601, vec![peer_id]); // admin
        snap.access_groups.insert(602, vec![peer_id]); // use
        snap.access_groups.insert(603, vec![peer_id]); // view
        snap.bookmark_folder_acls.insert(20, vec![outsider_id]);

        // Parent folder 10 (shared, use_group_id = 602) and child subfolder 11, orphan subfolder 12
        snap.bookmark_folders.insert(
            10,
            BookmarkFolderRecord {
                folder_id: 10,
                owner_id,
                folder_name: "Parent".into(),
                is_shared: true,
                use_group_id: Some(602),
                ..Default::default()
            },
        );
        snap.bookmark_subfolder_parents.insert(11, 10);
        snap.bookmark_subfolder_parents.insert(12, 9999);
    });

    let upd_arg = acl_folder_updates_arg(
        10,
        FOLDER_UPDATED,
        PyRep::Tuple(vec![PyRep::String("Parent".into()), PyRep::String(String::new())]),
    );
    assert_eq!(upd_arg.len(), 1);
    let PyRep::List(upd_entries) = &upd_arg[0] else {
        panic!("expected outer list of folder updates");
    };
    assert_eq!(upd_entries.len(), 1);
    let PyRep::Tuple(upd_parts) = &upd_entries[0] else {
        panic!("expected 3-tuple update entry");
    };
    assert_eq!(upd_parts[1], PyRep::String("folderUpdated".into()));
    assert_eq!(
        upd_parts[2],
        PyRep::Tuple(vec![PyRep::String("Parent".into()), PyRep::String(String::new())])
    );

    ctx.db.with_snapshot(|snap| {
        // Subfolder with existing parent inherits parent's access level; orphan subfolder gets None
        let sf_rec = BookmarkFolderRecord {
            folder_id: 11,
            owner_id: 0,
            is_shared: true,
            ..Default::default()
        };
        assert_eq!(
            folder_access_level(snap, &peer_grunt, peer_id, &sf_rec),
            AccessLevel::Use
        );
        let orphan_sf = BookmarkFolderRecord {
            folder_id: 12,
            owner_id,
            is_shared: true,
            ..Default::default()
        };
        assert_eq!(
            folder_access_level(snap, &peer_grunt, owner_id, &orphan_sf),
            AccessLevel::None
        );

        // Shared folder with admin_group_id vs view_group_id vs non-member corp director (no corp override when group configured)
        let admin_grp_f = BookmarkFolderRecord {
            folder_id: 13,
            owner_id,
            is_shared: true,
            admin_group_id: Some(601),
            ..Default::default()
        };
        assert_eq!(
            folder_access_level(snap, &peer_grunt, peer_id, &admin_grp_f),
            AccessLevel::Admin
        );

        let view_grp_f = BookmarkFolderRecord {
            folder_id: 14,
            owner_id,
            is_shared: true,
            corporation_id: Some(corp_id),
            view_group_id: Some(603),
            ..Default::default()
        };
        assert_eq!(
            folder_access_level(snap, &peer_grunt, peer_id, &view_grp_f),
            AccessLevel::View
        );
        assert_eq!(
            folder_access_level(snap, &outsider_sess, outsider_id, &view_grp_f),
            AccessLevel::None
        );

        // Legacy shared folder (no group IDs): DB director -> Admin, stale session.corp_role without DB role -> Use, grunt -> Use, ACL member -> Use.
        // NPC corp with stale session.corp_role = u64::MAX must also reject Admin fail-closed (stays Use).
        let legacy_f = BookmarkFolderRecord {
            folder_id: 20,
            owner_id,
            is_shared: true,
            corporation_id: Some(corp_id),
            ..Default::default()
        };
        assert_eq!(
            folder_access_level(snap, &dir_sess, dir_id, &legacy_f),
            AccessLevel::Admin
        );
        assert_eq!(
            folder_access_level(snap, &peer_stale_dir, peer_id, &legacy_f),
            AccessLevel::Use
        );
        assert_eq!(
            folder_access_level(snap, &peer_grunt, peer_id, &legacy_f),
            AccessLevel::Use
        );
        assert_eq!(
            folder_access_level(snap, &outsider_sess, outsider_id, &legacy_f),
            AccessLevel::Use
        );
        let npc_legacy_f = BookmarkFolderRecord {
            folder_id: 21,
            owner_id,
            is_shared: true,
            corporation_id: Some(npc_corp_id),
            ..Default::default()
        };
        assert_eq!(
            folder_access_level(snap, &npc_stale_dir, npc_peer_id, &npc_legacy_f),
            AccessLevel::Use
        );
    });
}

#[tokio::test]
async fn add_update_delete_folder_limits_permissions_and_cascading_cleanup() {
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let owner_id = 100_000_010_i64;
    let viewer_id = 100_000_011_i64;
    let corp_id = 1_000_009_i64;
    let mut owner_sess = make_session(owner_id, corp_id, u64::MAX);
    let mut viewer_sess = make_session(viewer_id, 1_000_010, 0);

    ctx.db.with_mut_snapshot(|snap| {
        snap.access_groups.insert(701, vec![owner_id]);
        snap.access_groups.insert(702, vec![viewer_id]);
    });

    // 7-arg shared AddFolder without adminGroupID -> BookmarkAccessDenied
    assert_eq!(
        call_agbm(
            &ctx,
            &mut owner_sess,
            "AddFolder",
            &[
                PyRep::Bool(false),
                PyRep::String("SharedNoAdmin".into()),
                PyRep::String("".into()),
                PyRep::None,
                PyRep::None,
                PyRep::None,
                PyRep::None,
            ],
        )
        .await
        .unwrap_err()
        .code,
        "BookmarkAccessDenied"
    );

    // 7-arg shared AddFolder where caller is not in adminGroupID -> BookmarkAccessDenied
    assert_eq!(
        call_agbm(
            &ctx,
            &mut viewer_sess,
            "AddFolder",
            &[
                PyRep::Bool(false),
                PyRep::String("SharedNotMember".into()),
                PyRep::String("".into()),
                PyRep::Integer(701),
                PyRep::None,
                PyRep::None,
                PyRep::None,
            ],
        )
        .await
        .unwrap_err()
        .code,
        "BookmarkAccessDenied"
    );

    // Legacy 3-arg shared AddFolder by non-director -> BookmarkAccessDenied
    assert_eq!(
        call_agbm(
            &ctx,
            &mut viewer_sess,
            "AddFolder",
            &[
                PyRep::String("LegacyShared".into()),
                PyRep::Bool(true),
                PyRep::List(vec![PyRep::Integer(viewer_id)]),
            ],
        )
        .await
        .unwrap_err()
        .code,
        "BookmarkAccessDenied"
    );

    // Valid 7-arg shared AddFolder by admin_group_id member
    let shared = call_agbm(
        &ctx,
        &mut owner_sess,
        "AddFolder",
        &[
            PyRep::Bool(false),
            PyRep::String("SharedOps".into()),
            PyRep::String("Ops".into()),
            PyRep::Integer(701),
            PyRep::Integer(701),
            PyRep::None,
            PyRep::Integer(702),
        ],
    )
    .await
    .unwrap();
    let shared_fid = shared.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();
    assert_eq!(shared.dict_get("isShared"), Some(&PyRep::Bool(true)));

    // 7-arg UpdateFolder returns Integer access level (4)
    let upd7 = call_agbm(
        &ctx,
        &mut owner_sess,
        "UpdateFolder",
        &[
            PyRep::Integer(shared_fid),
            PyRep::String("SharedOpsRenamed".into()),
            PyRep::String("NewDesc".into()),
            PyRep::Integer(701),
            PyRep::None,
            PyRep::None,
            PyRep::Integer(702),
        ],
    )
    .await
    .unwrap();
    assert_eq!(upd7, PyRep::Integer(4));

    // Viewer cannot UpdateFolder or DeleteFolder
    assert_eq!(
        call_agbm(
            &ctx,
            &mut viewer_sess,
            "UpdateFolder",
            &[PyRep::Integer(shared_fid), PyRep::String("Hack".into())],
        )
        .await
        .unwrap_err()
        .code,
        "UserError"
    );
    assert_eq!(
        call_agbm(
            &ctx,
            &mut viewer_sess,
            "DeleteFolder",
            &[PyRep::Integer(shared_fid)],
        )
        .await
        .unwrap_err()
        .code,
        "UserError"
    );

    // Personal folder limit: max 5 personal folders
    for i in 0..5 {
        call_agbm(
            &ctx,
            &mut viewer_sess,
            "AddFolder",
            &[PyRep::Bool(true), PyRep::String(format!("Pers_{i}"))],
        )
        .await
        .expect("create personal folder");
    }
    assert_eq!(
        call_agbm(
            &ctx,
            &mut viewer_sess,
            "AddFolder",
            &[PyRep::Bool(true), PyRep::String("Pers_Overflow".into())],
        )
        .await
        .unwrap_err()
        .code,
        "MaxPersonalFoldersReached"
    );

    // Create subfolder and bookmark inside shared_fid, then DeleteFolder cascades
    let sf = call_agbm(
        &ctx,
        &mut owner_sess,
        "CreateSubfolder",
        &[PyRep::Integer(shared_fid), PyRep::String("SubA".into())],
    )
    .await
    .unwrap();
    let sfid = sf.dict_get("subfolderID").and_then(|v| v.as_i64()).unwrap();

    // UpdateFolder & DeleteFolder reject subfolder IDs
    assert_eq!(
        call_agbm(
            &ctx,
            &mut owner_sess,
            "UpdateFolder",
            &[PyRep::Integer(sfid), PyRep::String("Bad".into())],
        )
        .await
        .unwrap_err()
        .code,
        "UserError"
    );
    assert_eq!(
        call_agbm(&ctx, &mut owner_sess, "DeleteFolder", &[PyRep::Integer(sfid)])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(
            901,
            BookmarkRecord {
                bookmark_id: 901,
                owner_id,
                solar_system_id: 30_000_142,
                folder_id: Some(sfid),
                label: "InSub".into(),
                x: 0.0,
                y: 0.0,
                z: 0.0,
                item_id: None,
                memo: String::new(),
                is_shared: true,
            },
        );
    });
    call_agbm(&ctx, &mut owner_sess, "DeleteFolder", &[PyRep::Integer(shared_fid)])
        .await
        .expect("delete root folder");
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.bookmark_folders.contains_key(&sfid));
        assert!(!snap.bookmarks.contains_key(&901));
    });
}

#[tokio::test]
async fn subfolder_and_known_folders_edge_cases_and_delegated_ops() {
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let owner_id = 100_000_020_i64;
    let corp_id = 98_200_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().unwrap();
        ch.character_id = owner_id;
        ch.user_id = owner_id as u64;
        ch.corporation_id = corp_id;
        ch.alliance_id = None;
        snap.characters.insert(owner_id, ch);
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.ceo_id = owner_id + 1;
        corp.members.insert(owner_id);
        corp.member_roles
            .insert(owner_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);
    });
    let mut sess = make_session(owner_id, corp_id, 0);

    // Create personal root folder (max 5 subfolders allowed)
    let root = call_agbm(
        &ctx,
        &mut sess,
        "AddFolder",
        &[PyRep::Bool(true), PyRep::String("MyPersonal".into())],
    )
    .await
    .unwrap();
    let pfid = root.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();

    let mut first_sfid = 0;
    for i in 0..5 {
        let sf = call_agbm(
            &ctx,
            &mut sess,
            "CreateSubfolder",
            &[PyRep::Integer(pfid), PyRep::String(format!("S{i}"))],
        )
        .await
        .unwrap();
        if i == 0 {
            first_sfid = sf.dict_get("subfolderID").and_then(|v| v.as_i64()).unwrap();
        }
    }
    // 6th subfolder on personal folder -> MaxSubfoldersReached
    assert_eq!(
        call_agbm(
            &ctx,
            &mut sess,
            "CreateSubfolder",
            &[PyRep::Integer(pfid), PyRep::String("S5".into())],
        )
        .await
        .unwrap_err()
        .code,
        "MaxSubfoldersReached"
    );
    // Cannot create subfolder inside a subfolder
    assert_eq!(
        call_agbm(
            &ctx,
            &mut sess,
            "CreateSubfolder",
            &[PyRep::Integer(first_sfid), PyRep::String("Nested".into())],
        )
        .await
        .unwrap_err()
        .code,
        "UserError"
    );

    // 2-arg UpdateSubfolder passing parent folder ID resolves first child subfolder
    let upd2 = call_agbm(
        &ctx,
        &mut sess,
        "UpdateSubfolder",
        &[PyRep::Integer(pfid), PyRep::String("RenamedFirst".into())],
    )
    .await
    .unwrap();
    assert_eq!(upd2.dict_get("subfolderID"), Some(&PyRep::Integer(first_sfid)));

    // 1-arg DeleteSubfolder
    let del1 = call_agbm(&ctx, &mut sess, "DeleteSubfolder", &[PyRep::Integer(first_sfid)])
        .await
        .unwrap();
    assert_eq!(del1, PyRep::List(vec![PyRep::Integer(first_sfid)]));

    // MaxActiveSharedFoldersReached when activating a 4th folder (pfid is already active #1)
    for i in 0..3 {
        let f = call_agbm(
            &ctx,
            &mut sess,
            "AddFolder",
            &[PyRep::String(format!("Shared_{i}")), PyRep::Bool(true)],
        )
        .await
        .unwrap();
        let fid = f.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();
        if i < 2 {
            call_agbm(
                &ctx,
                &mut sess,
                "AddToKnownFolders",
                &[PyRep::Integer(fid), PyRep::Bool(true)],
            )
            .await
            .expect("activate folder");
        } else {
            // Unset known state inserted by AddFolder so we test AddToKnownFolders hitting 3-active cap
            ctx.db.with_mut_snapshot(|s| {
                s.bookmark_folder_known_by.remove(&(fid, owner_id));
            });
            assert_eq!(
                call_agbm(
                    &ctx,
                    &mut sess,
                    "AddToKnownFolders",
                    &[PyRep::Integer(fid), PyRep::Bool(true)],
                )
                .await
                .unwrap_err()
                .code,
                "MaxActiveSharedFoldersReached"
            );
        }
    }

    // Delegated bookmark operations through handle()
    let bm = call_agbm(
        &ctx,
        &mut sess,
        "BookmarkStaticLocation",
        &[
            PyRep::Integer(30_000_142),
            PyRep::Integer(pfid),
            PyRep::String("Spot".into()),
            PyRep::String("Memo".into()),
            PyRep::Integer(5),
        ],
    )
    .await
    .unwrap();
    let PyRep::Tuple(bm_tup) = bm else {
        panic!("expected 8-tuple from BookmarkStaticLocation");
    };
    let bid = bm_tup[0].as_i64().unwrap();
    assert!(call_agbm(&ctx, &mut sess, "GetMyActiveBookmarks", &[]).await.is_ok());
    assert!(call_agbm(
        &ctx,
        &mut sess,
        "UpdateBookmark",
        &[
            PyRep::Integer(bid),
            PyRep::Integer(pfid),
            PyRep::String("Spot2".into()),
            PyRep::String("Memo2".into()),
        ],
    )
    .await
    .is_ok());
    assert!(call_agbm(
        &ctx,
        &mut sess,
        "CopyBookmarksToFolderAndSubfolder",
        &[PyRep::Integer(pfid), PyRep::None, PyRep::List(vec![PyRep::Integer(bid)])],
    )
    .await
    .is_ok());
    assert!(call_agbm(
        &ctx,
        &mut sess,
        "MoveBookmarksToFolderAndSubfolder",
        &[PyRep::Integer(pfid), PyRep::None, PyRep::List(vec![PyRep::Integer(bid)])],
    )
    .await
    .is_ok());
    assert!(call_agbm(
        &ctx,
        &mut sess,
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bid)])],
    )
    .await
    .is_ok());
}

#[tokio::test]
async fn shared_bookmark_creator_revoked_or_view_only_cannot_bypass_acl() {
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let owner_id = 100_000_030_i64;
    let creator_id = 100_000_031_i64;
    let corp_id = 98_200_003_i64;
    let other_corp_id = 1_000_010_i64;

    // NPC corp 1_000_009 with stale session.corp_role = u64::MAX fails closed on legacy shared AddFolder.
    let mut npc_stale_sess = make_session(owner_id, 1_000_009, u64::MAX);
    assert_eq!(
        call_agbm(
            &ctx,
            &mut npc_stale_sess,
            "AddFolder",
            &[PyRep::Bool(false), PyRep::String("NpcSharedDenied".into())],
        )
        .await
        .unwrap_err()
        .code,
        "BookmarkAccessDenied"
    );

    ctx.db.with_mut_snapshot(|snap| {
        let template = snap.characters.values().next().cloned().unwrap();
        for (cid, ccorp) in [(owner_id, corp_id), (creator_id, other_corp_id)] {
            let mut ch = template.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.corporation_id = ccorp;
            ch.alliance_id = None;
            snap.characters.insert(cid, ch);
        }
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.ceo_id = owner_id + 10;
        corp.members.insert(owner_id);
        snap.corporations.insert(corp_id, corp);
        snap.corp_role_assignments.insert(
            (corp_id, owner_id),
            eve_db::CorpMemberRoleAssignment {
                character_id: owner_id,
                roles: eve_db::corp_roles::ROLE_DIRECTOR,
                ..Default::default()
            },
        );
    });
    let mut owner_sess = make_session(owner_id, corp_id, 0);
    let mut creator_sess = make_session(creator_id, other_corp_id, 0);

    // Owner creates shared folder with access groups: creator_id initially has Use access via use_group_id
    let use_gid = 910_001_i64;
    let view_gid = 910_002_i64;
    let added = call_agbm(
        &ctx,
        &mut owner_sess,
        "AddFolder",
        &[PyRep::Bool(false), PyRep::String("SharedACL".into())],
    )
    .await
    .unwrap();
    let shared_fid = added.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        let folder = snap.bookmark_folders.get_mut(&shared_fid).unwrap();
        folder.use_group_id = Some(use_gid);
        folder.view_group_id = Some(view_gid);
        snap.access_groups.insert(use_gid, vec![creator_id]);
        snap.access_groups.insert(view_gid, vec![]);
    });

    let bm_res = call_agbm(
        &ctx,
        &mut creator_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::Integer(30_000_142),
            PyRep::Integer(shared_fid),
            PyRep::String("SharedSpot".into()),
            PyRep::String("Memo".into()),
            PyRep::Integer(1),
        ],
    )
    .await
    .unwrap();
    let PyRep::Tuple(bm_tup) = bm_res else {
        panic!("expected tuple");
    };
    let shared_bm_id = bm_tup[0].as_i64().unwrap();

    // Downgrade creator_id to View (1): can copy into personal folder, must NOT copy into shared folder or update/delete/move
    ctx.db.with_mut_snapshot(|snap| {
        snap.access_groups.insert(use_gid, vec![]);
        snap.access_groups.insert(view_gid, vec![creator_id]);
    });
    assert!(call_agbm(
        &ctx,
        &mut creator_sess,
        "CopyBookmarksToFolderAndSubfolder",
        &[
            PyRep::Integer(creator_id),
            PyRep::None,
            PyRep::List(vec![PyRep::Integer(shared_bm_id)]),
        ],
    )
    .await
    .is_ok());
    assert!(call_agbm(
        &ctx,
        &mut creator_sess,
        "CopyBookmarksToFolderAndSubfolder",
        &[
            PyRep::Integer(shared_fid),
            PyRep::None,
            PyRep::List(vec![PyRep::Integer(shared_bm_id)]),
        ],
    )
    .await
    .is_err());
    assert!(call_agbm(
        &ctx,
        &mut creator_sess,
        "UpdateBookmark",
        &[
            PyRep::Integer(shared_bm_id),
            PyRep::Integer(shared_fid),
            PyRep::String("Tamper".into()),
            PyRep::String("Tamper".into()),
        ],
    )
    .await
    .is_err());
    assert!(call_agbm(
        &ctx,
        &mut creator_sess,
        "MoveBookmarksToFolderAndSubfolder",
        &[
            PyRep::Integer(shared_fid),
            PyRep::None,
            PyRep::List(vec![PyRep::Integer(shared_bm_id)]),
        ],
    )
    .await
    .is_err());
    assert!(call_agbm(
        &ctx,
        &mut creator_sess,
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(shared_bm_id)])],
    )
    .await
    .is_err());

    // Revoke creator_id completely (None = 0): even copy to personal folder must now fail
    ctx.db.with_mut_snapshot(|snap| {
        snap.access_groups.insert(view_gid, vec![]);
    });
    assert!(call_agbm(
        &ctx,
        &mut creator_sess,
        "CopyBookmarksToFolderAndSubfolder",
        &[
            PyRep::Integer(creator_id),
            PyRep::None,
            PyRep::List(vec![PyRep::Integer(shared_bm_id)]),
        ],
    )
    .await
    .is_err());
    assert!(ctx.db.with_snapshot(|s| s.bookmarks.contains_key(&shared_bm_id)));
}

#[tokio::test]
async fn coverage_sweep_effective_corp_folder_subfolder_known_info_and_search() {
    use crate::services::fleet_social::fleet_social_access_group_bookmarks::effective_char_corp_and_alliance;
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let corp_id = 98_100_001_i64;
    let alliance_id = 99_100_001_i64;
    let other_corp_id = 98_100_002_i64;
    let ceo_id = 100_000_111_i64;
    let outsider_id = 100_000_112_i64;

    // Seed character with NPC corp vs player corp + session overrides for effective_char_corp_and_alliance
    ctx.db.with_mut_snapshot(|snap| {
        let mut base = snap.characters.values().next().unwrap().clone();
        base.character_id = ceo_id;
        base.corporation_id = 1_000_999;
        base.alliance_id = None;
        snap.characters.insert(ceo_id, base.clone());
        base.character_id = outsider_id;
        snap.characters.insert(outsider_id, base);
        snap.corporations.insert(
            corp_id,
            { let mut __corp = eve_db::CorporationRecord::default(); __corp.corporation_id = corp_id; __corp.name = "TestCorp".into(); __corp.ticker = "TCRP".into(); __corp.ceo_id = ceo_id; __corp.alliance_id = Some(alliance_id); __corp.members = [ceo_id].into_iter().collect(); __corp.ensure_wallet_divisions(); __corp },
        );
        let mut ally = eve_db::AllianceRecord::default();
        ally.alliance_id = alliance_id;
        ally.executor_corp_id = corp_id;
        ally.member_corp_ids.insert(corp_id);
        snap.alliances.insert(alliance_id, ally);
    });
    // Outsider in NPC corp -> session player corp (not member/ceo) must NOT override
    let mut sess_outsider = make_session(outsider_id, corp_id, 1);
    sess_outsider.alliance_id = None;
    assert_eq!(
        ctx.db.with_snapshot(|s| effective_char_corp_and_alliance(s, &sess_outsider, outsider_id)),
        (Some(1_000_999), None)
    );
    // CEO in NPC corp in DB -> session player corp must NOT override DB NPC corp even for ceo_id
    let mut sess_npc = make_session(ceo_id, corp_id, 1);
    assert_eq!(
        ctx.db.with_snapshot(|s| effective_char_corp_and_alliance(s, &sess_npc, ceo_id)),
        (Some(1_000_999), None)
    );
    // Player corp on character keeps char's corp regardless of session corp override
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&ceo_id).unwrap().corporation_id = corp_id;
        snap.characters.get_mut(&ceo_id).unwrap().alliance_id = Some(alliance_id);
    });
    sess_npc.corporation_id = Some(other_corp_id);
    assert_eq!(
        ctx.db.with_snapshot(|s| effective_char_corp_and_alliance(s, &sess_npc, ceo_id)),
        (Some(corp_id), Some(alliance_id))
    );
    // Unknown char returns (None, None) (never falls back to session corporation_id / alliance_id)
    assert_eq!(
        ctx.db.with_snapshot(|s| effective_char_corp_and_alliance(s, &sess_npc, 999_999_999)),
        (None, None)
    );
    // Player corp on character + session has NPC/no corp -> keeps char's corp
    sess_npc.corporation_id = Some(1_000_125);
    assert_eq!(
        ctx.db.with_snapshot(|s| effective_char_corp_and_alliance(s, &sess_npc, ceo_id)),
        (Some(corp_id), Some(alliance_id))
    );
    sess_npc.corporation_id = None;
    assert_eq!(
        ctx.db.with_snapshot(|s| effective_char_corp_and_alliance(s, &sess_npc, ceo_id)),
        (Some(corp_id), Some(alliance_id))
    );

    // Unknown RPC method returns None
    let kw = HashMap::new();
    let unknown_method = ["Unmapped", "Method"].concat();
    assert!(handle(&ctx, &mut sess_npc, "accessGroupBookmarkMgr", &unknown_method, &[], &kw).await.is_none());

    // Corp/alliance membership in is_in_access_group (L78, L83)
    let grp_corp = 920_001_i64;
    let grp_ally = 920_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.access_groups.insert(grp_corp, vec![corp_id]);
        snap.access_groups.insert(grp_ally, vec![alliance_id]);
    });
    let f_corp = BookmarkFolderRecord {
        folder_id: 920_100,
        owner_id: outsider_id,
        folder_name: "GrpCorp".into(),
        is_shared: true,
        corporation_id: Some(other_corp_id),
        description: String::new(),
        admin_group_id: Some(grp_corp),
        manage_group_id: None,
        use_group_id: None,
        view_group_id: Some(grp_ally),
    };
    assert_eq!(
        ctx.db.with_snapshot(|s| folder_access_level(s, &sess_npc, ceo_id, &f_corp)),
        AccessLevel::Admin
    );

    // AddFolder integer shared flag (L297), and without DB corp (L336), and MaxSharedFoldersReached (L361-364)
    let mut sess_nocorp = SessionState {
        user_id: Some(outsider_id as u64),
        character_id: Some(outsider_id),
        corporation_id: None,
        corp_role: 1,
        ..Default::default()
    };
    assert_eq!(
        call_agbm(&ctx, &mut sess_nocorp, "AddFolder", &[PyRep::String("FailNoCorp".into()), PyRep::Integer(1)])
            .await
            .unwrap_err()
            .code,
        "BookmarkAccessDenied"
    );

    let mut ceo_sess = make_session(ceo_id, corp_id, 1);
    ceo_sess.corporation_id = None; // AddFolder populates session.corporation_id from db_corp_id (L312)
    let shared_ok = call_agbm(&ctx, &mut ceo_sess, "AddFolder", &[PyRep::String("SharedInt".into()), PyRep::Integer(1)])
        .await
        .unwrap();
    let sfid = shared_ok.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();
    assert_eq!(ceo_sess.corporation_id, Some(corp_id));

    // Seed 29 more shared folders in corp_id to hit MaxSharedFoldersReached on 31st
    ctx.db.with_mut_snapshot(|snap| {
        for i in 0..29 {
            let id = 921_000 + i;
            snap.bookmark_folders.insert(
                id,
                BookmarkFolderRecord {
                    folder_id: id,
                    owner_id: ceo_id,
                    folder_name: format!("Bulk{i}"),
                    is_shared: true,
                    corporation_id: Some(corp_id),
                    ..Default::default()
                },
            );
        }
    });
    assert_eq!(
        call_agbm(&ctx, &mut ceo_sess, "AddFolder", &[PyRep::Bool(false), PyRep::String("OverLimit".into())])
            .await
            .unwrap_err()
            .code,
        "MaxSharedFoldersReached"
    );

    // UpdateFolder: missing folder (L508), legacy ACL list non-empty + empty clear (L537, L542-547)
    assert_eq!(
        call_agbm(&ctx, &mut ceo_sess, "UpdateFolder", &[PyRep::Integer(999_999), PyRep::String("X".into())])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );
    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateFolder",
        &[PyRep::Integer(sfid), PyRep::String("SharedInt2".into()), PyRep::List(vec![PyRep::Integer(ceo_id)])],
    )
    .await
    .unwrap();
    assert_eq!(ctx.db.with_snapshot(|s| s.bookmark_folder_acls.get(&sfid).cloned()), Some(vec![ceo_id]));
    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateFolder",
        &[PyRep::Integer(sfid), PyRep::String("SharedInt3".into()), PyRep::List(vec![])],
    )
    .await
    .unwrap();
    assert!(ctx.db.with_snapshot(|s| !s.bookmark_folder_acls.contains_key(&sfid)));
    // 7-arg UpdateFolder with all None clears bookmark_folder_acls (L537)
    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateFolder",
        &[
            PyRep::Integer(sfid),
            PyRep::String("SharedInt4".into()),
            PyRep::String("desc".into()),
            PyRep::None,
            PyRep::None,
            PyRep::None,
            PyRep::None,
        ],
    )
    .await
    .unwrap();

    // CreateSubfolder & UpdateSubfolder & DeleteSubfolder error + notification paths
    assert_eq!(
        call_agbm(&ctx, &mut ceo_sess, "CreateSubfolder", &[]).await.unwrap_err().code,
        "InvalidArgument"
    );
    assert_eq!(
        call_agbm(&ctx, &mut ceo_sess, "CreateSubfolder", &[PyRep::Integer(999_999), PyRep::String("Sub".into())])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );
    let mut outsider_sess = make_session(outsider_id, other_corp_id, 0);
    assert_eq!(
        call_agbm(&ctx, &mut outsider_sess, "CreateSubfolder", &[PyRep::Integer(sfid), PyRep::String("Sub".into())])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );
    let sub_ok = call_agbm(&ctx, &mut ceo_sess, "CreateSubfolder", &[PyRep::Integer(sfid), PyRep::String("SubA".into())])
        .await
        .unwrap();
    let sub_id = sub_ok.dict_get("subfolderID").and_then(|v| v.as_i64()).unwrap();

    // Create another parent folder to test wrong-parent checks
    let pf_other = call_agbm(&ctx, &mut ceo_sess, "AddFolder", &[PyRep::Bool(true), PyRep::String("OtherP".into())])
        .await
        .unwrap()
        .dict_get("folderID")
        .and_then(|v| v.as_i64())
        .unwrap();

    // UpdateSubfolder errors (L790-812) and shared corp notification (L827-834)
    assert_eq!(
        call_agbm(&ctx, &mut ceo_sess, "UpdateSubfolder", &[PyRep::Integer(pf_other), PyRep::Integer(sub_id), PyRep::String("Bad".into())])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );
    assert_eq!(
        call_agbm(&ctx, &mut ceo_sess, "UpdateSubfolder", &[PyRep::Integer(sfid), PyRep::Integer(999_998), PyRep::String("Bad".into())])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );
    assert_eq!(
        call_agbm(&ctx, &mut outsider_sess, "UpdateSubfolder", &[PyRep::Integer(sfid), PyRep::Integer(sub_id), PyRep::String("Denied".into())])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );
    call_agbm(&ctx, &mut ceo_sess, "UpdateSubfolder", &[PyRep::Integer(sfid), PyRep::Integer(sub_id), PyRep::String("SubRenamed".into())])
        .await
        .unwrap();

    // Add a bookmark inside sfid linked via bookmark_subfolders so AddToKnownFolders returns it (L1020-1038)
    // and DeleteSubfolder / DeleteFolder clean it up (L636, L894-903)
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(
            922_001,
            BookmarkRecord {
                bookmark_id: 922_001,
                owner_id: ceo_id,
                label: "InSub".into(),
                solar_system_id: 30_000_142,
                x: 1.0,
                y: 2.0,
                z: 3.0,
                item_id: None,
                memo: "M".into(),
                folder_id: Some(sfid),
                is_shared: true,
            },
        );
        snap.bookmark_subfolders.insert(922_001, sub_id);
        snap.bookmarks.insert(
            922_002,
            BookmarkRecord {
                bookmark_id: 922_002,
                owner_id: ceo_id,
                label: "DirectSub".into(),
                solar_system_id: 30_000_142,
                x: 1.0,
                y: 2.0,
                z: 3.0,
                item_id: None,
                memo: "M2".into(),
                folder_id: Some(sub_id),
                is_shared: true,
            },
        );
    });

    // AddToKnownFolders / UpdateKnownFolderState error paths (L931-966) + active bookmarks list (L1020-1038)
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "AddToKnownFolders", &[]).await.unwrap_err().code, "InvalidArgument");
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "AddToKnownFolders", &[PyRep::Integer(sub_id)]).await.unwrap_err().code, "UserError");
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "AddToKnownFolders", &[PyRep::Integer(999_997)]).await.unwrap_err().code, "UserError");
    assert_eq!(call_agbm(&ctx, &mut outsider_sess, "AddToKnownFolders", &[PyRep::Integer(sfid)]).await.unwrap_err().code, "UserError");
    // Unsubscribe ceo first so UpdateKnownFolderState hits "Folder is not in known folders" (L956), then re-add via AddToKnownFolders
    ctx.db.with_mut_snapshot(|s| {
        s.bookmark_folder_known_by.remove(&(sfid, ceo_id));
    });
    assert_eq!(
        call_agbm(&ctx, &mut ceo_sess, "UpdateKnownFolderState", &[PyRep::Integer(sfid), PyRep::Integer(1)])
            .await
            .unwrap_err()
            .code,
        "UserError"
    );
    let known_res = call_agbm(&ctx, &mut ceo_sess, "AddToKnownFolders", &[PyRep::Integer(sfid), PyRep::Bool(true)])
        .await
        .unwrap();
    let PyRep::Tuple(tup) = known_res else { panic!("expected tuple"); };
    assert!(matches!(&tup[1], PyRep::List(bms) if bms.len() == 1));

    // SearchFoldersWithAdminAccess (L1224-1240)
    let search_res = call_agbm(&ctx, &mut ceo_sess, "SearchFoldersWithAdminAccess", &[PyRep::String("sharedint".into())])
        .await
        .unwrap();
    assert!(format!("{search_res:?}").contains("SharedInt4"));

    // GetFolderInfo errors (L1162-1180)
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "GetFolderInfo", &[]).await.unwrap_err().code, "UserError");
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "GetFolderInfo", &[PyRep::Integer(999_996)]).await.unwrap_err().code, "UserError");
    assert_eq!(call_agbm(&ctx, &mut outsider_sess, "GetFolderInfo", &[PyRep::Integer(sfid)]).await.unwrap_err().code, "UserError");

    // RemoveFromKnownFolders errors (L1116-1131)
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "RemoveFromKnownFolders", &[]).await.unwrap_err().code, "InvalidArgument");
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "RemoveFromKnownFolders", &[PyRep::Integer(999_995)]).await.unwrap_err().code, "UserError");

    // DeleteSubfolder errors + success cleaning 922_001/922_002 + notification (L864-916)
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "DeleteSubfolder", &[PyRep::Integer(pf_other), PyRep::Integer(sub_id)]).await.unwrap_err().code, "UserError");
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "DeleteSubfolder", &[PyRep::Integer(sfid), PyRep::Integer(999_994)]).await.unwrap_err().code, "UserError");
    assert_eq!(call_agbm(&ctx, &mut outsider_sess, "DeleteSubfolder", &[PyRep::Integer(sfid), PyRep::Integer(sub_id)]).await.unwrap_err().code, "UserError");
    call_agbm(&ctx, &mut ceo_sess, "DeleteSubfolder", &[PyRep::Integer(sfid), PyRep::Integer(sub_id)]).await.unwrap();
    assert!(ctx.db.with_snapshot(|s| !s.bookmarks.contains_key(&922_001) && !s.bookmarks.contains_key(&922_002)));

    // Re-create a subfolder and bookmark inside sfid, then DeleteFolder (L596, L609, L636)
    let sub2_id = call_agbm(&ctx, &mut ceo_sess, "CreateSubfolder", &[PyRep::Integer(sfid), PyRep::String("SubB".into())])
        .await
        .unwrap()
        .dict_get("subfolderID")
        .and_then(|v| v.as_i64())
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(
            922_003,
            BookmarkRecord {
                bookmark_id: 922_003,
                owner_id: ceo_id,
                label: "Casc".into(),
                solar_system_id: 30_000_142,
                x: 0.0,
                y: 0.0,
                z: 0.0,
                item_id: None,
                memo: String::new(),
                folder_id: Some(sub2_id),
                is_shared: true,
            },
        );
    });
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "DeleteFolder", &[]).await.unwrap_err().code, "InvalidArgument");
    assert_eq!(call_agbm(&ctx, &mut ceo_sess, "DeleteFolder", &[PyRep::Integer(999_993)]).await.unwrap_err().code, "UserError");
    call_agbm(&ctx, &mut ceo_sess, "DeleteFolder", &[PyRep::Integer(sfid)]).await.unwrap();
    assert!(ctx.db.with_snapshot(|s| !s.bookmarks.contains_key(&922_003)));
}

#[tokio::test]
async fn shared_bookmarks_folder_updated_emissions_match_v24_shapes_and_client_contracts() {
    use crate::router::notify_registry::all_registered_notifications;
    use crate::router::notify_shape_check::check_notification_shape;
    use eve_testkit::client_contract::{validate_notification_contract, ClientContractRatchet};

    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let uid_ceo = ctx.db.provision_player_account("ceo7i", "ceo7i-secret");
    let uid_peer = ctx.db.provision_player_account("peer7i", "peer7i-secret");
    let ceo_id = ctx
        .db
        .create_character(uid_ceo, "Ceo SevenI", 1, 1, 11, 17, &ctx.sde)
        .expect("create ceo")
        .character_id;
    let peer_id = ctx
        .db
        .create_character(uid_peer, "Peer SevenI", 1, 1, 11, 17, &ctx.sde)
        .expect("create peer")
        .character_id;
    let corp_id = 98_250_001_i64;
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&ceo_id) {
            c.corporation_id = corp_id;
        }
        if let Some(c) = snap.characters.get_mut(&peer_id) {
            c.corporation_id = corp_id;
        }
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.ceo_id = ceo_id;
        corp.members.extend([ceo_id, peer_id]);
        corp.member_roles
            .insert(ceo_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);
    });
    ctx.db
        .acquire_online_lock(uid_ceo, 50_001, Some(ceo_id), false, now)
        .expect("online lock ceo");
    ctx.db
        .acquire_online_lock(uid_peer, 50_002, Some(peer_id), false, now)
        .expect("online lock peer");

    let mut ceo_sess = make_session(ceo_id, corp_id, eve_db::corp_roles::ROLE_DIRECTOR);
    ceo_sess.user_id = Some(uid_ceo);
    let mut peer_sess = make_session(peer_id, corp_id, 0);
    peer_sess.user_id = Some(uid_peer);

    let folder_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[PyRep::String("SharedContracts".into()), PyRep::Bool(true)],
    )
    .await
    .unwrap();
    let sfid = folder_rep.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();

    call_agbm(
        &ctx,
        &mut peer_sess,
        "AddToKnownFolders",
        &[PyRep::Integer(sfid), PyRep::Bool(true)],
    )
    .await
    .unwrap();

    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateFolder",
        &[
            PyRep::Integer(sfid),
            PyRep::String("SharedContractsRenamed".into()),
            PyRep::String("UpdatedDesc".into()),
        ],
    )
    .await
    .unwrap();

    let sub_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "CreateSubfolder",
        &[PyRep::Integer(sfid), PyRep::String("SubOne".into())],
    )
    .await
    .unwrap();
    let sub_id = sub_rep.dict_get("subfolderID").and_then(|v| v.as_i64()).unwrap();

    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateSubfolder",
        &[PyRep::Integer(sfid), PyRep::Integer(sub_id), PyRep::String("SubTwo".into())],
    )
    .await
    .unwrap();

    let bm_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::Integer(30_000_142),
            PyRep::Integer(sfid),
            PyRep::String("SpotA".into()),
            PyRep::String("MemoA".into()),
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let PyRep::Tuple(bm_tup) = bm_rep else {
        panic!("expected 8-tuple from BookmarkStaticLocation");
    };
    let bid = bm_tup[0].as_i64().unwrap();
    assert_eq!(bm_tup[1], PyRep::Integer(30_000_142));
    assert_eq!(bm_tup[2], PyRep::Integer(5));
    assert_eq!(bm_tup[6], PyRep::Integer(30_000_142));
    assert_eq!(bm_tup[7], PyRep::Integer(sfid));

    let upd_bm_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateBookmark",
        &[
            PyRep::Integer(bid),
            PyRep::String("SpotB".into()),
            PyRep::String("MemoB".into()),
            PyRep::Integer(sfid),
        ],
    )
    .await
    .unwrap();
    assert_eq!(upd_bm_rep.dict_get("bookmarkID"), Some(&PyRep::Integer(bid)));
    assert_eq!(upd_bm_rep.dict_get("updated"), Some(&PyRep::Bool(true)));
    assert_eq!(upd_bm_rep.dict_get("expiryUnix"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|s| {
        let b = s.bookmarks.get(&bid).expect("updated bookmark in DB");
        assert_eq!(b.label, "SpotB");
        assert_eq!(b.memo, "MemoB");
        assert_eq!(b.folder_id, Some(sfid));
    });

    call_agbm(
        &ctx,
        &mut ceo_sess,
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bid)])],
    )
    .await
    .unwrap();

    call_agbm(
        &ctx,
        &mut ceo_sess,
        "DeleteSubfolder",
        &[PyRep::Integer(sfid), PyRep::Integer(sub_id)],
    )
    .await
    .unwrap();

    let entry = all_registered_notifications()
        .into_iter()
        .find(|e| e.event == "OnSharedBookmarksFolderUpdated")
        .expect("OnSharedBookmarksFolderUpdated registered");
    let contracts = ClientContractRatchet::load_default_cached();
    let notify_map = contracts.expectations["notify"]
        .as_object()
        .expect("notify map");

    let peer_notifs = ctx.drain_notifications_for_char(peer_id);
    let mut seen_tags = std::collections::HashSet::new();
    let mut saw_added_fields = false;
    let mut saw_updated_fields = false;
    for n in &peer_notifs {
        if n.event != "OnSharedBookmarksFolderUpdated" {
            continue;
        }
        check_notification_shape(entry, &n.args)
            .unwrap_or_else(|e| panic!("shape check failed: {e}"));
        let violations = validate_notification_contract(
            None,
            notify_map,
            "OnSharedBookmarksFolderUpdated",
            &n.args,
        );
        assert!(
            violations.is_empty(),
            "client_contract failed for {n:?}: {violations:?}"
        );
        if let Some(PyRep::List(entries)) = n.args.first() {
            for e in entries {
                if let PyRep::Tuple(parts) = e {
                    if let Some(tag) = parts.get(1).and_then(|v| v.as_str()) {
                        seen_tags.insert(tag.to_string());
                        if tag == "bookmarksAdded" {
                            if let Some(PyRep::List(bms)) = parts.get(2) {
                                assert_eq!(bms.len(), 1);
                                assert_eq!(bms[0].dict_get("bookmarkID"), Some(&PyRep::Integer(bid)));
                                assert_eq!(bms[0].dict_get("folderID"), Some(&PyRep::Integer(sfid)));
                                assert_eq!(bms[0].dict_get("label"), Some(&PyRep::String("SpotA".into())));
                                assert_eq!(bms[0].dict_get("memo"), Some(&PyRep::String("MemoA".into())));
                                assert_eq!(bms[0].dict_get("note"), Some(&PyRep::String("MemoA".into())));
                                assert_eq!(bms[0].dict_get("expiry"), Some(&PyRep::None));
                                saw_added_fields = true;
                            }
                        } else if tag == "bookmarksUpdated" {
                            if let Some(PyRep::List(bms)) = parts.get(2) {
                                assert_eq!(bms.len(), 1);
                                assert_eq!(bms[0].dict_get("bookmarkID"), Some(&PyRep::Integer(bid)));
                                assert_eq!(bms[0].dict_get("folderID"), Some(&PyRep::Integer(sfid)));
                                assert_eq!(bms[0].dict_get("label"), Some(&PyRep::String("SpotB".into())));
                                assert_eq!(bms[0].dict_get("memo"), Some(&PyRep::String("MemoB".into())));
                                assert_eq!(bms[0].dict_get("note"), Some(&PyRep::String("MemoB".into())));
                                assert_eq!(bms[0].dict_get("expiry"), Some(&PyRep::None));
                                saw_updated_fields = true;
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(saw_added_fields, "missing bookmarksAdded KeyVal field checks");
    assert!(saw_updated_fields, "missing bookmarksUpdated KeyVal field checks");
    for expected in [
        "folderUpdated",
        "subfolderAdded",
        "subfolderUpdated",
        "bookmarksAdded",
        "bookmarksUpdated",
        "bookmarksRemoved",
        "subfolderRemoved",
    ] {
        assert!(
            seen_tags.contains(expected),
            "expected emission for {expected}, saw {seen_tags:?}"
        );
    }
}

#[tokio::test]
async fn remove_from_known_folders_rejects_unauthorized_and_withholds_revoked_metadata() {
    use crate::services::fleet_social::fleet_social_bookmarks::handle_bookmarks;

    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let uid_ceo = ctx.db.provision_player_account("ceo7i_acl", "ceo7i-secret");
    let uid_peer = ctx.db.provision_player_account("peer7i_acl", "peer7i-secret");
    let uid_out = ctx.db.provision_player_account("out7i_acl", "out7i-secret");
    let ceo_id = ctx
        .db
        .create_character(uid_ceo, "Ceo Acl", 1, 1, 11, 17, &ctx.sde)
        .expect("create ceo")
        .character_id;
    let peer_id = ctx
        .db
        .create_character(uid_peer, "Peer Acl", 1, 1, 11, 17, &ctx.sde)
        .expect("create peer")
        .character_id;
    let outsider_id = ctx
        .db
        .create_character(uid_out, "Outsider Acl", 1, 1, 11, 17, &ctx.sde)
        .expect("create outsider")
        .character_id;
    let corp_id = 98_250_002_i64;
    let rival_corp_id = 98_250_003_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&ceo_id) {
            c.corporation_id = corp_id;
        }
        if let Some(c) = snap.characters.get_mut(&peer_id) {
            c.corporation_id = corp_id;
        }
        if let Some(c) = snap.characters.get_mut(&outsider_id) {
            c.corporation_id = rival_corp_id;
        }
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.ceo_id = ceo_id;
        corp.members.extend([ceo_id, peer_id]);
        corp.member_roles
            .insert(ceo_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);
    });
    let now = ctx.now_unix();
    ctx.db
        .acquire_online_lock(uid_ceo, 50_011, Some(ceo_id), false, now)
        .expect("online lock ceo");
    ctx.db
        .acquire_online_lock(uid_peer, 50_012, Some(peer_id), false, now)
        .expect("online lock peer");
    ctx.db
        .acquire_online_lock(uid_out, 50_013, Some(outsider_id), false, now)
        .expect("online lock outsider");
    let mut ceo_sess = make_session(ceo_id, corp_id, eve_db::corp_roles::ROLE_DIRECTOR);
    ceo_sess.user_id = Some(uid_ceo);
    let mut peer_sess = make_session(peer_id, corp_id, 0);
    peer_sess.user_id = Some(uid_peer);
    let mut outsider_sess = make_session(outsider_id, rival_corp_id, 0);
    outsider_sess.user_id = Some(uid_out);
    let kw = HashMap::new();

    // Create CEO private folder, CEO shared corp folder, and a subfolder inside the shared folder
    let priv_fid = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[PyRep::Bool(true), PyRep::String("SecretPersonalName".into())],
    )
    .await
    .unwrap()
    .dict_get("folderID")
    .and_then(|v| v.as_i64())
    .unwrap();
    let shared_fid = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[PyRep::String("SecretSharedOps".into()), PyRep::Bool(true)],
    )
    .await
    .unwrap()
    .dict_get("folderID")
    .and_then(|v| v.as_i64())
    .unwrap();
    let sub_id = call_agbm(
        &ctx,
        &mut ceo_sess,
        "CreateSubfolder",
        &[PyRep::Integer(shared_fid), PyRep::String("SecretSub".into())],
    )
    .await
    .unwrap()
    .dict_get("subfolderID")
    .and_then(|v| v.as_i64())
    .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(f) = snap.bookmark_folders.get_mut(&shared_fid) {
            f.description = "Confidential Tactical Description".into();
        }
        if let Some(f) = snap.bookmark_folders.get_mut(&priv_fid) {
            f.description = "Confidential Private Description".into();
        }
    });
    ctx.drain_notifications_for_char(outsider_id);

    // 1. Unsubscribed outsider cannot read private or rival shared folder names/descriptions via either service
    for target_fid in [priv_fid, shared_fid] {
        let ag_err = call_agbm(
            &ctx,
            &mut outsider_sess,
            "RemoveFromKnownFolders",
            &[PyRep::Integer(target_fid)],
        )
        .await
        .unwrap_err();
        assert_eq!(ag_err.code, "BookmarkFolderAccessDenied");
        assert!(!ag_err.message.contains("Secret"));
        assert!(!ag_err.message.contains("Confidential"));

        let bm_err = handle_bookmarks(
            &ctx,
            &mut outsider_sess,
            "bookmark",
            "RemoveFromKnownFolders",
            &[PyRep::Integer(target_fid)],
            &kw,
        )
        .await
        .expect("bookmark.RemoveFromKnownFolders handled")
        .unwrap_err();
        assert_eq!(bm_err.code, "BookmarkFolderAccessDenied");
        assert!(!bm_err.message.contains("Secret"));
        assert!(!bm_err.message.contains("Confidential"));
    }
    // Consistent subfolder rejection across bookmark.RemoveFromKnownFolders and accessGroupBookmarkMgr
    let ag_sub_err = call_agbm(
        &ctx,
        &mut ceo_sess,
        "RemoveFromKnownFolders",
        &[PyRep::Integer(sub_id)],
    )
    .await
    .unwrap_err();
    assert_eq!(ag_sub_err.code, "UserError");
    let bm_sub_err = handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "RemoveFromKnownFolders",
        &[PyRep::Integer(sub_id)],
        &kw,
    )
    .await
    .expect("bookmark.RemoveFromKnownFolders handled")
    .unwrap_err();
    assert_eq!(bm_sub_err.code, "FolderNotFound");
    assert!(
        ctx.drain_notifications_for_char(outsider_id).is_empty(),
        "unauthorized RemoveFromKnownFolders must not emit notifications"
    );

    // 2. Previously subscribed peer whose ACL access was revoked may still unsubscribe,
    //    receives OnSharedBookmarksFoldersAccessLost, and does NOT receive updated folder metadata.
    for via_bookmark_svc in [false, true] {
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(corp) = snap.corporations.get_mut(&corp_id) {
                corp.members.insert(peer_id);
            }
            if let Some(c) = snap.characters.get_mut(&peer_id) {
                c.corporation_id = corp_id;
            }
        });
        peer_sess.corporation_id = Some(corp_id);
        call_agbm(
            &ctx,
            &mut peer_sess,
            "AddToKnownFolders",
            &[PyRep::Integer(shared_fid), PyRep::Bool(true)],
        )
        .await
        .unwrap();
        ctx.drain_notifications_for_char(peer_id);

        // Revoke peer's access after subscription
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(corp) = snap.corporations.get_mut(&corp_id) {
                corp.members.remove(&peer_id);
            }
            if let Some(c) = snap.characters.get_mut(&peer_id) {
                c.corporation_id = rival_corp_id;
            }
        });
        peer_sess.corporation_id = Some(rival_corp_id);

        let res = if via_bookmark_svc {
            handle_bookmarks(
                &ctx,
                &mut peer_sess,
                "bookmark",
                "RemoveFromKnownFolders",
                &[PyRep::Integer(shared_fid)],
                &kw,
            )
            .await
            .expect("bookmark.RemoveFromKnownFolders handled")
            .unwrap()
        } else {
            call_agbm(
                &ctx,
                &mut peer_sess,
                "RemoveFromKnownFolders",
                &[PyRep::Integer(shared_fid)],
            )
            .await
            .unwrap()
        };
        assert_eq!(
            res,
            PyRep::keyval([
                ("folderID", PyRep::Integer(shared_fid)),
                ("subscribed", PyRep::Bool(false)),
            ])
        );
        assert!(
            ctx.db
                .with_snapshot(|s| !s.bookmark_folder_known_by.contains_key(&(shared_fid, peer_id)))
        );
        let peer_notifs = ctx.drain_notifications_for_char(peer_id);
        assert!(
            peer_notifs
                .iter()
                .any(|n| n.event == "OnSharedBookmarksFoldersAccessLost"),
            "revoked subscriber must still receive access-lost cleanup"
        );
        assert!(
            !peer_notifs
                .iter()
                .any(|n| n.event == "OnSharedBookmarksFolderUpdated"),
            "revoked subscriber must not receive folder_name/description metadata: {peer_notifs:?}"
        );
    }
}

#[tokio::test]
async fn on_shared_bookmarks_folder_updated_enforces_acl_viewers_and_blocks_leaks() {
    use crate::services::fleet_social::fleet_social_access_group_bookmarks::{
        BOOKMARKS_ADDED, BOOKMARKS_REMOVED, BOOKMARKS_UPDATED, SUBFOLDER_ADDED,
        SUBFOLDER_REMOVED, SUBFOLDER_UPDATED,
    };
    use crate::services::fleet_social::fleet_social_bookmarks::handle_bookmarks;
    use crate::services::fleet_social::sweep_expired_bookmarks_and_notify;
    use crate::services::station_structure::structure_upwell_ops::{
        load_ext_state, save_ext_state, AccessGroupRecord,
    };
    use crate::services::structure_acl_defense_rules::{
        ACL_ROLE_ADMIN, ACL_ROLE_EXCLUDED, ACL_ROLE_MEMBER,
    };

    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let uid_ceo = ctx.db.provision_player_account("r3_ceo", "r3-secret");
    let uid_viewer = ctx.db.provision_player_account("r3_viewer", "r3-secret");
    let uid_unauth = ctx.db.provision_player_account("r3_unauth", "r3-secret");
    let uid_excl = ctx.db.provision_player_account("r3_excl", "r3-secret");
    let uid_guest = ctx.db.provision_player_account("r3_guest", "r3-secret");
    let uid_bystander = ctx.db.provision_player_account("r3_bystander", "r3-secret");

    let ceo_id = ctx.db.create_character(uid_ceo, "R3 CEO", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let viewer_id = ctx.db.create_character(uid_viewer, "R3 Viewer", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let unauth_id = ctx.db.create_character(uid_unauth, "R3 Unauth", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let excl_id = ctx.db.create_character(uid_excl, "R3 Excl", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let guest_id = ctx.db.create_character(uid_guest, "R3 Guest", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let bystander_id = ctx.db.create_character(uid_bystander, "R3 Bystander", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;

    let corp_a = 98_260_001_i64;
    let corp_b = 1_000_002_i64; // NPC-corp style shared corp
    let station_id = ctx.sde.stations.keys().next().copied().expect("station in SDE");
    let solar_system_id = ctx.sde.stations.get(&station_id).map(|s| s.solar_system_id).unwrap_or(30_000_142);

    let admin_gid = 80_901_i64;
    let use_gid = 80_902_i64;
    let view_gid = 80_903_i64;
    let corp_excl_gid = 80_904_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for cid in [ceo_id, viewer_id, unauth_id, excl_id] {
            if let Some(c) = snap.characters.get_mut(&cid) {
                c.corporation_id = corp_a;
            }
        }
        for cid in [guest_id, bystander_id] {
            if let Some(c) = snap.characters.get_mut(&cid) {
                c.corporation_id = corp_b;
            }
        }
        let mut corp_rec_a = eve_db::CorporationRecord::default();
        corp_rec_a.corporation_id = corp_a;
        corp_rec_a.ceo_id = ceo_id;
        corp_rec_a.members.extend([ceo_id, viewer_id, unauth_id, excl_id]);
        corp_rec_a.member_roles.insert(ceo_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_a, corp_rec_a);

        let mut corp_rec_b = eve_db::CorporationRecord::default();
        corp_rec_b.corporation_id = corp_b;
        corp_rec_b.members.extend([guest_id, bystander_id]);
        snap.corporations.insert(corp_b, corp_rec_b);

        let mut ext = load_ext_state(snap);
        ext.owner_groups.insert(
            admin_gid,
            AccessGroupRecord {
                group_id: admin_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "R3 Admin".into(),
                description: String::new(),
                members: [(ceo_id, ACL_ROLE_ADMIN)].into_iter().collect(),
            },
        );
        ext.owner_groups.insert(
            use_gid,
            AccessGroupRecord {
                group_id: use_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "R3 Use".into(),
                description: String::new(),
                members: [(guest_id, ACL_ROLE_MEMBER)].into_iter().collect(),
            },
        );
        ext.owner_groups.insert(
            view_gid,
            AccessGroupRecord {
                group_id: view_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "R3 View".into(),
                description: String::new(),
                members: [
                    (viewer_id, ACL_ROLE_MEMBER),
                    (excl_id, ACL_ROLE_EXCLUDED),
                ]
                .into_iter()
                .collect(),
            },
        );
        ext.owner_groups.insert(
            corp_excl_gid,
            AccessGroupRecord {
                group_id: corp_excl_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "R3 Corp With Excluded".into(),
                description: String::new(),
                members: [
                    (corp_a, ACL_ROLE_MEMBER),
                    (excl_id, ACL_ROLE_EXCLUDED),
                ]
                .into_iter()
                .collect(),
            },
        );
        save_ext_state(snap, &ext);
    });

    let now = ctx.now_unix();
    let all_pilots = [
        (uid_ceo, ceo_id, 60_001),
        (uid_viewer, viewer_id, 60_002),
        (uid_unauth, unauth_id, 60_003),
        (uid_excl, excl_id, 60_004),
        (uid_guest, guest_id, 60_005),
        (uid_bystander, bystander_id, 60_006),
    ];
    for (uid, cid, lock_id) in all_pilots {
        ctx.db.acquire_online_lock(uid, lock_id, Some(cid), false, now).expect("online lock");
        ctx.drain_notifications_for_char(cid);
    }

    let make_sess = |uid, cid, corp, role| {
        let mut s = make_session(cid, corp, role);
        s.user_id = Some(uid);
        s.solar_system_id = Some(solar_system_id);
        s.station_id = Some(station_id);
        s
    };
    let mut ceo_sess = make_sess(uid_ceo, ceo_id, corp_a, eve_db::corp_roles::ROLE_DIRECTOR);
    let mut viewer_sess = make_sess(uid_viewer, viewer_id, corp_a, 0);
    let mut guest_sess = make_sess(uid_guest, guest_id, corp_b, 0);

    let drain_folder_updates = |cid: i64| -> Vec<String> {
        ctx.drain_notifications_for_char(cid)
            .into_iter()
            .filter(|n| n.event == "OnSharedBookmarksFolderUpdated")
            .map(|n| match n.args.first() {
                Some(PyRep::List(updates)) => updates
                    .iter()
                    .filter_map(|u| match u {
                        PyRep::Tuple(parts) => parts.get(1).and_then(|t| t.as_str()).map(str::to_string),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(","),
                _ => String::new(),
            })
            .collect()
    };
    let assert_deliveries = |op: &str, expected_type: &str, allowed: &[i64], blocked: &[i64]| {
        for &cid in allowed {
            let evs = drain_folder_updates(cid);
            assert!(
                evs.iter().any(|e| e == expected_type),
                "{op}: expected {expected_type} for authorized viewer {cid}, got {evs:?}"
            );
        }
        for &cid in blocked {
            let evs = drain_folder_updates(cid);
            assert!(
                evs.is_empty(),
                "{op}: unauthorized/excluded character {cid} must receive 0 updates, got {evs:?}"
            );
        }
    };

    let blocked_all = [unauth_id, excl_id, bystander_id];
    let allowed_all = [ceo_id, viewer_id, guest_id];

    // (a) ACL-group folder via accessGroupBookmarkMgr operations
    let f_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[
            PyRep::Bool(false),
            PyRep::String("SecretACL".into()),
            PyRep::String("Classified".into()),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(use_gid),
            PyRep::Integer(view_gid),
        ],
    )
    .await
    .unwrap();
    let fid = f_rep.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();
    assert_deliveries("AddFolder", FOLDER_UPDATED, &allowed_all, &blocked_all);

    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateFolder",
        &[PyRep::Integer(fid), PyRep::String("SecretACL2".into()), PyRep::String("Classified2".into())],
    )
    .await
    .unwrap();
    assert_deliveries("UpdateFolder", FOLDER_UPDATED, &allowed_all, &blocked_all);

    let sub_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "CreateSubfolder",
        &[PyRep::Integer(fid), PyRep::String("SubSecret".into())],
    )
    .await
    .unwrap();
    let sub_id = sub_rep.dict_get("subfolderID").and_then(|v| v.as_i64()).unwrap();
    assert_deliveries("CreateSubfolder", SUBFOLDER_ADDED, &allowed_all, &blocked_all);

    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateSubfolder",
        &[PyRep::Integer(fid), PyRep::Integer(sub_id), PyRep::String("SubSecret2".into())],
    )
    .await
    .unwrap();
    assert_deliveries("UpdateSubfolder", SUBFOLDER_UPDATED, &allowed_all, &blocked_all);

    let bm1_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("SecretBM".into()),
            PyRep::Integer(station_id),
            PyRep::String("secret memo".into()),
            PyRep::Integer(fid),
            PyRep::Integer(sub_id),
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm1_id = match bm1_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    assert_deliveries("BookmarkStaticLocation(ceo)", BOOKMARKS_ADDED, &allowed_all, &blocked_all);

    // (b) Cross-corp / NPC-corp guest editor adds, updates, deletes bookmark -> NO leak to corp_b bystander
    let bm_guest_rep = call_agbm(
        &ctx,
        &mut guest_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("GuestBM".into()),
            PyRep::Integer(station_id),
            PyRep::String("guest memo".into()),
            PyRep::Integer(fid),
            PyRep::None,
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm_guest_id = match bm_guest_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    assert_deliveries("BookmarkStaticLocation(guest)", BOOKMARKS_ADDED, &allowed_all, &blocked_all);

    call_agbm(
        &ctx,
        &mut guest_sess,
        "UpdateBookmark",
        &[
            PyRep::Integer(bm_guest_id),
            PyRep::String("GuestBM2".into()),
            PyRep::String("guest memo2".into()),
            PyRep::Integer(fid),
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    assert_deliveries("UpdateBookmark(guest)", BOOKMARKS_UPDATED, &allowed_all, &blocked_all);

    call_agbm(
        &ctx,
        &mut guest_sess,
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bm_guest_id)]), PyRep::Integer(fid)],
    )
    .await
    .unwrap();
    assert_deliveries("DeleteBookmarks(guest)", BOOKMARKS_REMOVED, &allowed_all, &blocked_all);

    // Legacy bookmark service routes on ACL folder must enforce the same ACL viewer set
    let kw = HashMap::new();
    let leg_rep = handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "BookmarkLocation",
        &[
            PyRep::String("LegacyBM".into()),
            PyRep::Integer(station_id),
            PyRep::String("legacy memo".into()),
            PyRep::Integer(fid),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let bm_leg_id = leg_rep.dict_get("bookmarkID").and_then(|v| v.as_i64()).unwrap();
    assert_deliveries("bookmark.BookmarkLocation", BOOKMARKS_ADDED, &allowed_all, &blocked_all);

    handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "UpdateBookmark",
        &[
            PyRep::Integer(bm_leg_id),
            PyRep::String("LegacyBM2".into()),
            PyRep::String("legacy memo2".into()),
            PyRep::Integer(fid),
            PyRep::Integer(0),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_deliveries("bookmark.UpdateBookmark", BOOKMARKS_UPDATED, &allowed_all, &blocked_all);

    handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bm_leg_id)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_deliveries("bookmark.DeleteBookmarks", BOOKMARKS_REMOVED, &allowed_all, &blocked_all);

    // Expiry sweep (caller = None) via fleet_social::sweep_expired_bookmarks_and_notify respects ACL viewers
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmark_expiries.insert(bm1_id, now - 10);
    });
    let swept = sweep_expired_bookmarks_and_notify(&ctx, now);
    assert!(swept.contains(&bm1_id));
    assert_deliveries("sweep_expired_bookmarks_and_notify", BOOKMARKS_REMOVED, &allowed_all, &blocked_all);

    call_agbm(&ctx, &mut ceo_sess, "DeleteSubfolder", &[PyRep::Integer(fid), PyRep::Integer(sub_id)]).await.unwrap();
    assert_deliveries("DeleteSubfolder", SUBFOLDER_REMOVED, &allowed_all, &blocked_all);

    // Excluded corp-mate blocked even when corp_a is a group member
    let f_excl_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[
            PyRep::Bool(false),
            PyRep::String("CorpAclExcl".into()),
            PyRep::String(String::new()),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(use_gid),
            PyRep::Integer(corp_excl_gid),
        ],
    )
    .await
    .unwrap();
    let _f_excl_id = f_excl_rep.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();
    assert_deliveries(
        "AddFolder(corp_excl)",
        FOLDER_UPDATED,
        &[ceo_id, viewer_id, unauth_id, guest_id],
        &[excl_id, bystander_id],
    );

    // (c) AddToKnownFolders / UpdateKnownFolderState / bookmark.AddToKnownFolders deliver ONLY to caller
    call_agbm(&ctx, &mut viewer_sess, "AddToKnownFolders", &[PyRep::Integer(fid), PyRep::Bool(true)])
        .await
        .unwrap();
    assert_deliveries(
        "AddToKnownFolders(viewer)",
        FOLDER_UPDATED,
        &[viewer_id],
        &[ceo_id, unauth_id, excl_id, guest_id, bystander_id],
    );

    call_agbm(&ctx, &mut viewer_sess, "UpdateKnownFolderState", &[PyRep::Integer(fid), PyRep::Bool(false)])
        .await
        .unwrap();
    assert_deliveries(
        "UpdateKnownFolderState(viewer)",
        FOLDER_UPDATED,
        &[viewer_id],
        &[ceo_id, unauth_id, excl_id, guest_id, bystander_id],
    );

    handle_bookmarks(
        &ctx,
        &mut viewer_sess,
        "bookmark",
        "AddToKnownFolders",
        &[PyRep::Integer(fid), PyRep::Bool(true)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_deliveries(
        "bookmark.AddToKnownFolders(viewer)",
        FOLDER_UPDATED,
        &[viewer_id],
        &[ceo_id, unauth_id, excl_id, guest_id, bystander_id],
    );
}

#[tokio::test]
async fn subfolder_targeted_bookmark_notifications_normalize_root_folder_id_and_enforce_acl() {
    use crate::services::fleet_social::fleet_social_access_group_bookmarks::{
        BOOKMARKS_ADDED, BOOKMARKS_REMOVED, BOOKMARKS_UPDATED,
    };
    use crate::services::fleet_social::fleet_social_bookmarks::handle_bookmarks;
    use crate::services::fleet_social::sweep_expired_bookmarks_and_notify;
    use crate::services::station_structure::structure_upwell_ops::{
        load_ext_state, save_ext_state, AccessGroupRecord,
    };
    use crate::services::structure_acl_defense_rules::{
        ACL_ROLE_ADMIN, ACL_ROLE_EXCLUDED, ACL_ROLE_MEMBER,
    };

    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let uid_ceo = ctx.db.provision_player_account("bf03_ceo", "bf03-secret");
    let uid_viewer = ctx.db.provision_player_account("bf03_viewer", "bf03-secret");
    let uid_unauth = ctx.db.provision_player_account("bf03_unauth", "bf03-secret");
    let uid_excl = ctx.db.provision_player_account("bf03_excl", "bf03-secret");

    let ceo_id = ctx.db.create_character(uid_ceo, "BF03 CEO", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let viewer_id = ctx.db.create_character(uid_viewer, "BF03 Viewer", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let unauth_id = ctx.db.create_character(uid_unauth, "BF03 Unauth", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let excl_id = ctx.db.create_character(uid_excl, "BF03 Excl", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;

    let corp_a = 98_270_001_i64;
    let station_id = ctx.sde.stations.keys().next().copied().expect("station in SDE");
    let solar_system_id = ctx.sde.stations.get(&station_id).map(|s| s.solar_system_id).unwrap_or(30_000_142);

    let admin_gid = 81_901_i64;
    let view_gid = 81_902_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for cid in [ceo_id, viewer_id, unauth_id, excl_id] {
            if let Some(c) = snap.characters.get_mut(&cid) {
                c.corporation_id = corp_a;
            }
        }
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_a;
        corp.ceo_id = ceo_id;
        corp.members.extend([ceo_id, viewer_id, unauth_id, excl_id]);
        corp.member_roles.insert(ceo_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_a, corp);

        let mut ext = load_ext_state(snap);
        ext.owner_groups.insert(
            admin_gid,
            AccessGroupRecord {
                group_id: admin_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "BF03 Admin".into(),
                description: String::new(),
                members: [(ceo_id, ACL_ROLE_ADMIN)].into_iter().collect(),
            },
        );
        ext.owner_groups.insert(
            view_gid,
            AccessGroupRecord {
                group_id: view_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "BF03 View".into(),
                description: String::new(),
                members: [
                    (viewer_id, ACL_ROLE_MEMBER),
                    (excl_id, ACL_ROLE_EXCLUDED),
                ]
                .into_iter()
                .collect(),
            },
        );
        save_ext_state(snap, &ext);
    });

    let now = ctx.now_unix();
    for (uid, cid, lock_id) in [
        (uid_ceo, ceo_id, 61_001),
        (uid_viewer, viewer_id, 61_002),
        (uid_unauth, unauth_id, 61_003),
        (uid_excl, excl_id, 61_004),
    ] {
        ctx.db.acquire_online_lock(uid, lock_id, Some(cid), false, now).expect("online lock");
        ctx.drain_notifications_for_char(cid);
    }

    let mut ceo_sess = make_session(ceo_id, corp_a, eve_db::corp_roles::ROLE_DIRECTOR);
    ceo_sess.user_id = Some(uid_ceo);
    ceo_sess.solar_system_id = Some(solar_system_id);
    ceo_sess.station_id = Some(station_id);

    let f_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[
            PyRep::Bool(false),
            PyRep::String("RootBF03".into()),
            PyRep::String("Root Desc".into()),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(view_gid),
        ],
    )
    .await
    .unwrap();
    let root_fid = f_rep.dict_get("folderID").and_then(|v| v.as_i64()).unwrap();

    let sub_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "CreateSubfolder",
        &[PyRep::Integer(root_fid), PyRep::String("SubBF03".into())],
    )
    .await
    .unwrap();
    let sub_id = sub_rep.dict_get("subfolderID").and_then(|v| v.as_i64()).unwrap();
    for cid in [ceo_id, viewer_id, unauth_id, excl_id] {
        ctx.drain_notifications_for_char(cid);
    }

    let extract_updates = |cid: i64| -> Vec<(i64, String, PyRep)> {
        ctx.drain_notifications_for_char(cid)
            .into_iter()
            .filter(|n| n.event == "OnSharedBookmarksFolderUpdated")
            .flat_map(|n| match n.args.into_iter().next() {
                Some(PyRep::List(entries)) => entries
                    .into_iter()
                    .filter_map(|e| match e {
                        PyRep::Tuple(mut parts) if parts.len() == 3 => {
                            let target_fid = match parts.remove(0) {
                                PyRep::Tuple(t) => t.first().and_then(|v| v.as_i64()).unwrap_or(-1),
                                _ => -1,
                            };
                            let tag = parts.remove(0).as_str().unwrap_or_default().to_string();
                            let payload = parts.remove(0);
                            Some((target_fid, tag, payload))
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect()
    };

    let assert_bm_payload_root = |op: &str, expected_tag: &str, expected_bm_id: i64| {
        for cid in [unauth_id, excl_id] {
            let blocked = extract_updates(cid);
            assert!(blocked.is_empty(), "{op}: unauthorized char {cid} leaked {blocked:?}");
        }
        for cid in [ceo_id, viewer_id] {
            let ups = extract_updates(cid);
            assert_eq!(ups.len(), 1, "{op}: expected 1 update for {cid}, got {ups:?}");
            let (target_fid, tag, payload) = &ups[0];
            assert_eq!(*target_fid, root_fid, "{op}: outer folder key must be root_fid {root_fid}, got {target_fid}");
            assert_eq!(tag, expected_tag, "{op}: tag mismatch");
            let PyRep::List(bms) = payload else {
                panic!("{op}: expected bookmark list, got {payload:?}");
            };
            assert_eq!(bms.len(), 1);
            let kv = &bms[0];
            assert_eq!(kv.dict_get("bookmarkID").and_then(|v| v.as_i64()), Some(expected_bm_id));
            assert_eq!(kv.dict_get("folderID").and_then(|v| v.as_i64()), Some(root_fid));
            assert_eq!(kv.dict_get("subfolderID").and_then(|v| v.as_i64()), Some(sub_id));
        }
    };

    // 1. Subfolder-targeted accessGroupBookmarkMgr.BookmarkStaticLocation (bm.folder_id == Some(sub_id))
    let bm1_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("SubStatic".into()),
            PyRep::Integer(station_id),
            PyRep::String("sub static memo".into()),
            PyRep::Integer(sub_id),
            PyRep::None,
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm1_id = match bm1_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    ctx.db.with_snapshot(|s| assert_eq!(s.bookmarks.get(&bm1_id).unwrap().folder_id, Some(sub_id)));
    assert_bm_payload_root("agbm.BookmarkStaticLocation(sub_id)", BOOKMARKS_ADDED, bm1_id);

    // 2. Subfolder-targeted bookmark.BookmarkLocation (bm.folder_id == Some(sub_id))
    let kw = HashMap::new();
    let bm2_rep = handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "BookmarkLocation",
        &[
            PyRep::String("SubLegacy".into()),
            PyRep::Integer(station_id),
            PyRep::String("sub legacy memo".into()),
            PyRep::Integer(sub_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let bm2_id = bm2_rep.dict_get("bookmarkID").and_then(|v| v.as_i64()).unwrap();
    ctx.db.with_snapshot(|s| assert_eq!(s.bookmarks.get(&bm2_id).unwrap().folder_id, Some(sub_id)));
    assert_bm_payload_root("bookmark.BookmarkLocation(sub_id)", BOOKMARKS_ADDED, bm2_id);

    // 3. Subfolder-targeted UpdateBookmark via both services
    call_agbm(
        &ctx,
        &mut ceo_sess,
        "UpdateBookmark",
        &[
            PyRep::Integer(bm1_id),
            PyRep::String("SubStatic2".into()),
            PyRep::String("sub static memo2".into()),
            PyRep::Integer(sub_id),
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    assert_bm_payload_root("agbm.UpdateBookmark(sub_id)", BOOKMARKS_UPDATED, bm1_id);

    handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "UpdateBookmark",
        &[
            PyRep::Integer(bm2_id),
            PyRep::String("SubLegacy2".into()),
            PyRep::String("sub legacy memo2".into()),
            PyRep::Integer(sub_id),
            PyRep::Integer(0),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_bm_payload_root("bookmark.UpdateBookmark(sub_id)", BOOKMARKS_UPDATED, bm2_id);

    // 4. Coalesced DeleteBookmarks across root_fid + sub_id in both services
    let bm_root1_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("RootBM1".into()),
            PyRep::Integer(station_id),
            PyRep::String(String::new()),
            PyRep::Integer(root_fid),
            PyRep::None,
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm_root1 = match bm_root1_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    let bm_root2_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("RootBM2".into()),
            PyRep::Integer(station_id),
            PyRep::String(String::new()),
            PyRep::Integer(root_fid),
            PyRep::None,
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm_root2 = match bm_root2_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    for cid in [ceo_id, viewer_id, unauth_id, excl_id] {
        ctx.drain_notifications_for_char(cid);
    }

    let assert_coalesced_removed = |op: &str, expected_ids: &[i64]| {
        for cid in [unauth_id, excl_id] {
            let blocked = extract_updates(cid);
            assert!(blocked.is_empty(), "{op}: unauthorized char {cid} leaked {blocked:?}");
        }
        for cid in [ceo_id, viewer_id] {
            let ups = extract_updates(cid);
            assert_eq!(ups.len(), 1, "{op}: expected 1 coalesced update for {cid}, got {ups:?}");
            let (target_fid, tag, payload) = &ups[0];
            assert_eq!(*target_fid, root_fid, "{op}: coalesced removal must use root_fid");
            assert_eq!(tag, BOOKMARKS_REMOVED);
            let PyRep::List(ids_rep) = payload else {
                panic!("{op}: expected removed id list, got {payload:?}");
            };
            let mut got: Vec<i64> = ids_rep.iter().filter_map(|v| v.as_i64()).collect();
            got.sort_unstable();
            let mut want = expected_ids.to_vec();
            want.sort_unstable();
            assert_eq!(got, want, "{op}: removed bookmark IDs mismatch");
        }
    };

    call_agbm(
        &ctx,
        &mut ceo_sess,
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bm1_id), PyRep::Integer(bm_root1)])],
    )
    .await
    .unwrap();
    assert_coalesced_removed("agbm.DeleteBookmarks(mixed root+sub)", &[bm1_id, bm_root1]);

    handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bm2_id), PyRep::Integer(bm_root2)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_coalesced_removed("bookmark.DeleteBookmarks(mixed root+sub)", &[bm2_id, bm_root2]);

    // 5. Coalesced sweep_expired_bookmarks_and_notify across root_fid + sub_id
    let bm_exp_sub_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("ExpSub".into()),
            PyRep::Integer(station_id),
            PyRep::String(String::new()),
            PyRep::Integer(sub_id),
            PyRep::None,
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm_exp_sub = match bm_exp_sub_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    let bm_exp_root_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("ExpRoot".into()),
            PyRep::Integer(station_id),
            PyRep::String(String::new()),
            PyRep::Integer(root_fid),
            PyRep::None,
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm_exp_root = match bm_exp_root_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmark_expiries.insert(bm_exp_sub, now - 10);
        snap.bookmark_expiries.insert(bm_exp_root, now - 10);
    });
    for cid in [ceo_id, viewer_id, unauth_id, excl_id] {
        ctx.drain_notifications_for_char(cid);
    }

    let swept = sweep_expired_bookmarks_and_notify(&ctx, now);
    assert!(swept.contains(&bm_exp_sub) && swept.contains(&bm_exp_root));
    assert_coalesced_removed("sweep_expired_bookmarks_and_notify(mixed root+sub)", &[bm_exp_sub, bm_exp_root]);
}

#[tokio::test]
async fn bookmark_update_bookmark_syncs_subfolder_id_across_folder_and_subfolder_moves() {
    use crate::services::fleet_social::fleet_social_access_group_bookmarks::BOOKMARKS_UPDATED;
    use crate::services::fleet_social::fleet_social_bookmarks::handle_bookmarks;
    use crate::services::station_structure::structure_upwell_ops::{
        load_ext_state, save_ext_state, AccessGroupRecord,
    };
    use crate::services::structure_acl_defense_rules::{ACL_ROLE_ADMIN, ACL_ROLE_MEMBER};

    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let uid_ceo = ctx.db.provision_player_account("bf02_ceo", "bf02-secret");
    let uid_viewer = ctx.db.provision_player_account("bf02_viewer", "bf02-secret");
    let uid_unauth = ctx.db.provision_player_account("bf02_unauth", "bf02-secret");

    let ceo_id = ctx.db.create_character(uid_ceo, "BF02 CEO", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let viewer_id = ctx.db.create_character(uid_viewer, "BF02 Viewer", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;
    let unauth_id = ctx.db.create_character(uid_unauth, "BF02 Unauth", 1, 1, 11, 17, &ctx.sde).unwrap().character_id;

    let corp_a = 98_280_001_i64;
    let station_id = ctx.sde.stations.keys().next().copied().expect("station in SDE");
    let solar_system_id = ctx.sde.stations.get(&station_id).map(|s| s.solar_system_id).unwrap_or(30_000_142);

    let admin_gid = 82_901_i64;
    let view_gid = 82_902_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for cid in [ceo_id, viewer_id, unauth_id] {
            if let Some(c) = snap.characters.get_mut(&cid) {
                c.corporation_id = corp_a;
            }
        }
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_a;
        corp.ceo_id = ceo_id;
        corp.members.extend([ceo_id, viewer_id, unauth_id]);
        corp.member_roles.insert(ceo_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_a, corp);

        let mut ext = load_ext_state(snap);
        ext.owner_groups.insert(
            admin_gid,
            AccessGroupRecord {
                group_id: admin_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "BF02 Admin".into(),
                description: String::new(),
                members: [(ceo_id, ACL_ROLE_ADMIN)].into_iter().collect(),
            },
        );
        ext.owner_groups.insert(
            view_gid,
            AccessGroupRecord {
                group_id: view_gid,
                creator_id: ceo_id,
                owner_corp_id: corp_a,
                name: "BF02 View".into(),
                description: String::new(),
                members: [(viewer_id, ACL_ROLE_MEMBER)].into_iter().collect(),
            },
        );
        save_ext_state(snap, &ext);
    });

    let now = ctx.now_unix();
    for (uid, cid, lock_id) in [
        (uid_ceo, ceo_id, 62_001),
        (uid_viewer, viewer_id, 62_002),
        (uid_unauth, unauth_id, 62_003),
    ] {
        ctx.db.acquire_online_lock(uid, lock_id, Some(cid), false, now).expect("online lock");
        ctx.drain_notifications_for_char(cid);
    }

    let mut ceo_sess = make_session(ceo_id, corp_a, eve_db::corp_roles::ROLE_DIRECTOR);
    ceo_sess.user_id = Some(uid_ceo);
    ceo_sess.solar_system_id = Some(solar_system_id);
    ceo_sess.station_id = Some(station_id);

    let f1 = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[
            PyRep::Bool(false),
            PyRep::String("BF02_F1".into()),
            PyRep::String(String::new()),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(view_gid),
        ],
    )
    .await
    .unwrap()
    .dict_get("folderID")
    .and_then(|v| v.as_i64())
    .unwrap();
    let sf1 = call_agbm(&ctx, &mut ceo_sess, "CreateSubfolder", &[PyRep::Integer(f1), PyRep::String("SF1".into())])
        .await
        .unwrap()
        .dict_get("subfolderID")
        .and_then(|v| v.as_i64())
        .unwrap();

    let f2 = call_agbm(
        &ctx,
        &mut ceo_sess,
        "AddFolder",
        &[
            PyRep::Bool(false),
            PyRep::String("BF02_F2".into()),
            PyRep::String(String::new()),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(admin_gid),
            PyRep::Integer(view_gid),
        ],
    )
    .await
    .unwrap()
    .dict_get("folderID")
    .and_then(|v| v.as_i64())
    .unwrap();
    let sf2 = call_agbm(&ctx, &mut ceo_sess, "CreateSubfolder", &[PyRep::Integer(f2), PyRep::String("SF2".into())])
        .await
        .unwrap()
        .dict_get("subfolderID")
        .and_then(|v| v.as_i64())
        .unwrap();

    let bm_rep = call_agbm(
        &ctx,
        &mut ceo_sess,
        "BookmarkStaticLocation",
        &[
            PyRep::String("InitialSF1".into()),
            PyRep::Integer(station_id),
            PyRep::String("memo".into()),
            PyRep::Integer(f1),
            PyRep::Integer(sf1),
            PyRep::Integer(0),
        ],
    )
    .await
    .unwrap();
    let bm_id = match bm_rep {
        PyRep::Tuple(items) => items[0].as_i64().unwrap(),
        other => panic!("expected 8-tuple, got {other:?}"),
    };
    ctx.db.with_snapshot(|s| assert_eq!(s.bookmark_subfolders.get(&bm_id), Some(&sf1)));
    for cid in [ceo_id, viewer_id, unauth_id] {
        ctx.drain_notifications_for_char(cid);
    }

    let assert_updated = |op: &str, expected_root: i64, expected_sf: Option<i64>| {
        assert!(
            ctx.drain_notifications_for_char(unauth_id)
                .into_iter()
                .all(|n| n.event != "OnSharedBookmarksFolderUpdated"),
            "{op}: unauthorized char leaked"
        );
        for cid in [ceo_id, viewer_id] {
            let ups: Vec<(i64, String, PyRep)> = ctx
                .drain_notifications_for_char(cid)
                .into_iter()
                .filter(|n| n.event == "OnSharedBookmarksFolderUpdated")
                .flat_map(|n| match n.args.into_iter().next() {
                    Some(PyRep::List(entries)) => entries
                        .into_iter()
                        .filter_map(|e| match e {
                            PyRep::Tuple(mut parts) if parts.len() == 3 => {
                                let fid = match parts.remove(0) {
                                    PyRep::Tuple(t) => t.first().and_then(|v| v.as_i64()).unwrap_or(-1),
                                    _ => -1,
                                };
                                let tag = parts.remove(0).as_str().unwrap_or_default().to_string();
                                Some((fid, tag, parts.remove(0)))
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                })
                .collect();
            assert_eq!(ups.len(), 1, "{op}: expected 1 update for {cid}, got {ups:?}");
            assert_eq!(ups[0].0, expected_root, "{op}: wrong outer root folderID");
            assert_eq!(ups[0].1, BOOKMARKS_UPDATED, "{op}: wrong tag");
            let PyRep::List(bms) = &ups[0].2 else {
                panic!("{op}: expected bookmark list");
            };
            assert_eq!(bms.len(), 1);
            assert_eq!(bms[0].dict_get("folderID").and_then(|v| v.as_i64()), Some(expected_root));
            assert_eq!(bms[0].dict_get("subfolderID").and_then(|v| v.as_i64()), expected_sf);
        }
    };

    let kw = HashMap::new();

    // 1. Move F1/SF1 -> shared root F2 via bookmark.UpdateBookmark: clears stale SF1
    handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "UpdateBookmark",
        &[
            PyRep::Integer(bm_id),
            PyRep::String("MovedF2".into()),
            PyRep::String("to f2".into()),
            PyRep::Integer(f2),
            PyRep::Integer(0),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.bookmarks.get(&bm_id).unwrap().folder_id, Some(f2));
        assert_eq!(s.bookmark_subfolders.get(&bm_id), None);
    });
    assert_updated("bookmark.UpdateBookmark(F1/SF1 -> F2)", f2, None);

    // 2. Move back to F1/SF1 so bookmark_subfolders[bm_id] == SF1 again
    handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "UpdateBookmark",
        &[
            PyRep::Integer(bm_id),
            PyRep::String("BackSF1".into()),
            PyRep::String("to sf1".into()),
            PyRep::Integer(sf1),
            PyRep::Integer(0),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    ctx.db.with_snapshot(|s| assert_eq!(s.bookmark_subfolders.get(&bm_id), Some(&sf1)));
    assert_updated("bookmark.UpdateBookmark(F2 -> SF1)", f1, Some(sf1));

    // 3. Move SF1 -> SF2 via bookmark.UpdateBookmark: emits F2 + SF2 (never stale SF1)
    handle_bookmarks(
        &ctx,
        &mut ceo_sess,
        "bookmark",
        "UpdateBookmark",
        &[
            PyRep::Integer(bm_id),
            PyRep::String("MovedSF2".into()),
            PyRep::String("to sf2".into()),
            PyRep::Integer(sf2),
            PyRep::Integer(0),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.bookmarks.get(&bm_id).unwrap().folder_id, Some(sf2));
        assert_eq!(s.bookmark_subfolders.get(&bm_id), Some(&sf2));
    });
    assert_updated("bookmark.UpdateBookmark(SF1 -> SF2)", f2, Some(sf2));
}
