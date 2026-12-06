//! Unit tests for `starter_characters` startup character provisioning.

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use eve_db::WorldRepository;
use eve_sde::SdeRegistry;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        Arc::new(SdeRegistry::open(SdeRegistry::default_db_path()).expect("open default SDE"))
    }))
}

fn fast_test_context() -> ServerContext {
    let db = Arc::new(WorldRepository::with_demo_seed());
    ServerContext::with_sde_and_repository(shared_sde(), db)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starter_char_options_guard_isolates_context_session_user_and_ignores_client_kwargs() {
    let ctx_a = fast_test_context();
    let ctx_b = fast_test_context();
    ctx_a
        .feature_flags
        .write()
        .expect("feature_flags lock")
        .starter_plex_balance = 321;

    let uid_a = ctx_a.db.provision_player_account("guard_pilot_a", "pw_a");
    let uid_other = ctx_a.db.provision_player_account("guard_pilot_b", "pw_b");

    let sid_1 = allocate_starter_provision_session_id(&ctx_a);
    let sid_2 = allocate_starter_provision_session_id(&ctx_a);
    let sid_b = allocate_starter_provision_session_id(&ctx_b);
    assert_ne!(sid_1, 0);
    assert_ne!(sid_1, sid_2);
    assert!(sid_1 >= (1_u64 << 62) && sid_1 < (1_u64 << 63));
    assert!(sid_2 >= (1_u64 << 62) && sid_2 < (1_u64 << 63));
    assert_eq!(sid_b, sid_1, "synthetic session ID counters must be isolated per ServerContext");

    let unauth = SessionState::new(sid_1);
    assert_eq!(
        starter_char_options_for_session(&ctx_a, &unauth),
        StarterCharOptions::default()
    );

    let mut sess_target = SessionState::new(sid_1);
    sess_target.user_id = Some(uid_a);
    let mut sess_zero_sid = SessionState::new(0);
    sess_zero_sid.user_id = Some(uid_a);
    let mut sess_other_sid = SessionState::new(sid_2);
    sess_other_sid.user_id = Some(uid_a);
    let mut sess_other_uid = SessionState::new(sid_1);
    sess_other_uid.user_id = Some(uid_other);

    assert_eq!(
        starter_char_options_for_session(&ctx_a, &sess_target),
        StarterCharOptions::default()
    );

    {
        let _outer = StarterCharOptionsGuard::enter(
            &ctx_a,
            sid_1,
            uid_a,
            StarterCharOptions {
                grant_default_starter_plex: false,
            },
        );
        assert_eq!(
            starter_char_options_for_session(&ctx_a, &sess_target),
            StarterCharOptions {
                grant_default_starter_plex: false,
            }
        );
        // Concurrent session_id == 0, distinct synthetic session_id, distinct user_id,
        // and distinct ServerContext all keep default options without colliding.
        assert_eq!(
            starter_char_options_for_session(&ctx_a, &sess_zero_sid),
            StarterCharOptions::default()
        );
        assert_eq!(
            starter_char_options_for_session(&ctx_a, &sess_other_sid),
            StarterCharOptions::default()
        );
        assert_eq!(
            starter_char_options_for_session(&ctx_a, &sess_other_uid),
            StarterCharOptions::default()
        );
        assert_eq!(
            starter_char_options_for_session(&ctx_b, &sess_target),
            StarterCharOptions::default()
        );

        // Nested guard restores previous value on drop.
        {
            let _inner = StarterCharOptionsGuard::enter(
                &ctx_a,
                sid_1,
                uid_a,
                StarterCharOptions {
                    grant_default_starter_plex: true,
                },
            );
            assert_eq!(
                starter_char_options_for_session(&ctx_a, &sess_target),
                StarterCharOptions {
                    grant_default_starter_plex: true,
                }
            );
        }
        assert_eq!(
            starter_char_options_for_session(&ctx_a, &sess_target),
            StarterCharOptions {
                grant_default_starter_plex: false,
            }
        );
    }

    // Outer guard drop restores default and leaves no leaked entries in cluster_misc_state.
    assert_eq!(
        starter_char_options_for_session(&ctx_a, &sess_target),
        StarterCharOptions::default()
    );
    assert!(
        ctx_a
            .cluster_misc_state
            .lock()
            .unwrap()
            .starter_char_options
            .is_empty()
    );
}
