//! `quasar_achievements_ops` — Admin RPC handlers and notice publishers for AIR Achievements
//! (`feat:quasar.achievement`, `quasar:eveProto/generated/eve_public/achievement/api/admin/requests_pb2.pyj`).

#![forbid(unsafe_code)]

use crate::quasar_gateway::{
    queue_notice, require_admin_role, NoticeScope, PublicGatewayRouter, QuasarDbHandlerFn,
    STATUS_BAD_REQUEST, STATUS_FORBIDDEN, STATUS_NOT_FOUND, STATUS_PRECONDITION_FAILED,
};
use super::quasar_achievements::{
    emit_achievement_notices, extract_u32_ident, extract_u64_val, AchievementManager,
    RewardClaimFilter,
};
use eve_db::WorldRepository;
use eve_proto::pb;
use eve_proto::quasar::{sha256_hex, DynamicValue, GoogleAny, GoogleTimestamp};
use std::sync::{Arc, RwLock};

fn id_to_uuid(id: u32) -> [u8; 16] {
    let mut uuid = [0u8; 16];
    uuid[12..16].copy_from_slice(&id.to_be_bytes());
    uuid
}

fn queue_category_progressed_notice(
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    cid: u32,
    cat_id: u32,
    score: u32,
    now_unix: u64,
) -> Result<(), (u32, String)> {
    let cat_prog = pb::message("eve_public.achievement.category.api.ProgressedNotice")
        .set("category.uuid", id_to_uuid(cat_id))
        .set("score", score)
        .to_any_or_internal_err()?;
    queue_notice(queued_notices, NoticeScope::Character(cid), cat_prog, now_unix);
    Ok(())
}

pub fn publish_achievement_milestone_reached_notice(
    gateway: &crate::quasar_gateway::PublicGatewayRouter,
    cid: u32,
    aid: u32,
    milestone_id: u32,
) {
    if let Some(notice) = crate::quasar_gateway::pb_to_any_or_log(
        "quasar_achievements_ops.publish_achievement_milestone_reached_notice",
        pb::message("eve_public.achievement.milestone.api.ReachedNotice")
            .set("achievement.uuid", id_to_uuid(aid))
            .set("milestone.uuid", id_to_uuid(milestone_id)),
    ) {
        gateway
            .pending_notices
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((crate::quasar_gateway::NoticeScope::Character(cid), notice));
    }
}

pub fn publish_achievement_version_check_notice(
    gateway: &crate::quasar_gateway::PublicGatewayRouter,
    major: u64,
    minor: u64,
    patch: u64,
) {
    if let Some(notice) = crate::quasar_gateway::pb_to_any_or_log(
        "quasar_achievements_ops.publish_achievement_version_check_notice",
        pb::message("eve_public.achievement.definition.version.api.CheckVersionNotice")
            .set("version.major", major as u32)
            .set("version.minor", minor as u32)
            .set("version.patch", patch as u32),
    ) {
        gateway
            .pending_notices
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((crate::quasar_gateway::NoticeScope::Broadcast, notice));
    }
}

pub fn publish_achievement_category_progress_notice(
    gateway: &crate::quasar_gateway::PublicGatewayRouter,
    cid: u32,
    category_id: u32,
    score: u32,
) {
    if let Some(notice) = crate::quasar_gateway::pb_to_any_or_log(
        "quasar_achievements_ops.publish_achievement_category_progress_notice",
        pb::message("eve_public.achievement.category.api.ProgressedNotice")
            .set("category.uuid", id_to_uuid(category_id))
            .set("score", score),
    ) {
        gateway
            .pending_notices
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((crate::quasar_gateway::NoticeScope::Character(cid), notice));
    }
}

pub fn publish_achievement_category_milestone_notice(
    gateway: &crate::quasar_gateway::PublicGatewayRouter,
    cid: u32,
    category_id: u32,
    milestone_id: u32,
) {
    if let Some(notice) = crate::quasar_gateway::pb_to_any_or_log(
        "quasar_achievements_ops.publish_achievement_category_milestone_notice",
        pb::message("eve_public.achievement.category.milestone.api.ReachedNotice")
            .set("category.uuid", id_to_uuid(category_id))
            .set("milestone.uuid", id_to_uuid(milestone_id)),
    ) {
        gateway
            .pending_notices
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((crate::quasar_gateway::NoticeScope::Character(cid), notice));
    }
}

/// Registers all admin handlers for achievement progress, completion, reset, and version control.
pub fn register_achievement_admin_handlers(
    router: &PublicGatewayRouter,
    manager: Arc<AchievementManager>,
) {
    // 1. eve_public.achievement.api.admin.AddProgressRequest -> AddProgressResponse
    let mgr_prog_base = Arc::clone(&manager);
    let q_prog = Arc::clone(&router.queued_notices);
    let desc_prog = Arc::clone(&router.descriptors);
    let progress_handler: QuasarDbHandlerFn = Arc::new(move |ctx, db, _any, dyn_msg| {
        require_admin_role(ctx)?;
        let Some(cid) = ctx.effective_character_id() else {
            return Err((STATUS_FORBIDDEN, "Active character required".into()));
        };
        let aid = dyn_msg
            .get(1)
            .and_then(extract_u32_ident)
            .filter(|&id| id > 0)
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing or invalid achievement ID".into()))?;
        let delta = dyn_msg
            .get(2)
            .and_then(extract_u64_val)
            .or_else(|| dyn_msg.get(4).and_then(extract_u64_val))
            .filter(|&d| d > 0)
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing or invalid progress delta".into()))?;

        let mgr_prog = mgr_prog_base.with_db(Arc::clone(db));
        let Some(outcome) = mgr_prog.add_progress_with_outcomes(cid, aid, delta, ctx.now_unix())
        else {
            return Err((STATUS_NOT_FOUND, "Achievement not found".into()));
        };
        mgr_prog.save_to_db();

        emit_achievement_notices(
            &q_prog,
            &desc_prog,
            cid,
            aid,
            outcome.achievement.def.category_id,
            outcome.achievement.progress,
            outcome.cat_score,
            outcome.cat_score_changed,
            outcome.just_completed,
            &outcome.new_ach_milestones,
            &outcome.new_cat_milestones,
            ctx.now_unix(),
        );

        pb::message("eve_public.achievement.api.admin.AddProgressResponse")
            .to_any_or_internal_err()
    });
    router.register_db_handler(
        "eve_public.achievement.api.admin.AddProgressRequest",
        Arc::clone(&progress_handler),
    );
    router.register_db_handler(
        "eve_public.achievement.api.admin.ProgressAchievementRequest",
        progress_handler,
    );

    // 2. eve_public.achievement.api.admin.CompleteRequest -> CompleteResponse
    let mgr_comp_base = Arc::clone(&manager);
    let q_comp = Arc::clone(&router.queued_notices);
    let desc_comp = Arc::clone(&router.descriptors);
    let complete_handler: QuasarDbHandlerFn = Arc::new(move |ctx, db, _any, dyn_msg| {
        require_admin_role(ctx)?;
        let Some(cid) = ctx.effective_character_id() else {
            return Err((STATUS_FORBIDDEN, "Active character required".into()));
        };
        let aid = dyn_msg
            .get(1)
            .and_then(extract_u32_ident)
            .filter(|&id| id > 0)
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing or invalid achievement ID".into()))?;
        let mgr_comp = mgr_comp_base.with_db(Arc::clone(db));
        let outcome = mgr_comp.mark_completed_with_outcomes(cid, aid, ctx.now_unix())?;
        mgr_comp.save_to_db();

        emit_achievement_notices(
            &q_comp,
            &desc_comp,
            cid,
            aid,
            outcome.achievement.def.category_id,
            outcome.achievement.progress,
            outcome.cat_score,
            outcome.cat_score_changed,
            outcome.just_completed,
            &outcome.new_ach_milestones,
            &outcome.new_cat_milestones,
            ctx.now_unix(),
        );

        pb::message("eve_public.achievement.api.admin.CompleteResponse")
            .to_any_or_internal_err()
    });
    router.register_db_handler(
        "eve_public.achievement.api.admin.CompleteRequest",
        Arc::clone(&complete_handler),
    );
    router.register_db_handler(
        "eve_public.achievement.api.admin.CompleteAchievementRequest",
        Arc::clone(&complete_handler),
    );
    router.register_db_handler(
        "eve_public.achievement.api.admin.UnlockAchievementRequest",
        complete_handler,
    );

    // 3. eve_public.achievement.api.admin.ResetRequest -> ResetResponse
    let mgr_base = Arc::clone(&manager);
    let q_reset = Arc::clone(&router.queued_notices);
    router.register_db_handler(
        "eve_public.achievement.api.admin.ResetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            require_admin_role(ctx)?;
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let aid = dyn_msg
                .get(1)
                .and_then(extract_u32_ident)
                .filter(|&id| id > 0)
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing or invalid achievement ID".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let (_, score_update) = mgr.reset_achievement_with_category_score(cid, aid)?;
            mgr.save_to_db();
            if let Some((cat_id, new_score)) = score_update {
                queue_category_progressed_notice(&q_reset, cid, cat_id, new_score, ctx.now_unix())?;
            }
            pb::message("eve_public.achievement.api.admin.ResetResponse")
                .to_any_or_internal_err()
        }),
    );

    // 4. eve_public.achievement.api.admin.ResetAllRequest -> ResetAllResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.achievement.api.admin.ResetAllRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            require_admin_role(ctx)?;
            if let Some(cid) = ctx.effective_character_id() {
                let mgr = mgr_base.with_db(Arc::clone(db));
                mgr.reset_all(cid);
                mgr.save_to_db();
            }
            pb::message("eve_public.achievement.api.admin.ResetAllResponse")
                .to_any_or_internal_err()
        }),
    );

    // 5. eve_public.achievement.category.api.admin.ResetRequest -> ResetResponse
    let mgr_cat_base = Arc::clone(&manager);
    let q_cat_reset = Arc::clone(&router.queued_notices);
    router.register_db_handler(
        "eve_public.achievement.category.api.admin.ResetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            require_admin_role(ctx)?;
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let cat_id = dyn_msg
                .get(1)
                .and_then(extract_u32_ident)
                .filter(|&id| id > 0)
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing category identifier".into()))?;
            let mgr_cat_reset = mgr_cat_base.with_db(Arc::clone(db));
            mgr_cat_reset.reset_category(cid, cat_id);

            queue_category_progressed_notice(&q_cat_reset, cid, cat_id, 0, ctx.now_unix())?;

            pb::message("eve_public.achievement.category.api.admin.ResetResponse")
                .to_any_or_internal_err()
        }),
    );

    // 6. eve.achievement.definition.version.api.admin.SetDefaultVersionRequest
    let q_ver = Arc::clone(&router.queued_notices);
    router.register_handler(
        "eve.achievement.definition.version.api.admin.SetDefaultVersionRequest",
        Arc::new(move |ctx, _any, _dyn| {
            require_admin_role(ctx)?;
            let ver_notice =
                pb::message("eve_public.achievement.definition.version.api.CheckVersionNotice")
                    .set("version.major", 24u32)
                    .set("version.minor", 1u32)
                    .set("version.patch", 0u32)
                    .to_any_or_internal_err()?;

            queue_notice(&q_ver, NoticeScope::Broadcast, ver_notice, ctx.now_unix());
            pb::message("eve.achievement.definition.version.api.admin.SetDefaultVersionResponse")
                .to_any_or_internal_err()
        }),
    );
}

fn seed_client_achievements_storage(mgr: &AchievementManager) {
    let fb = mgr.flatbuffer_bytes();
    let count = mgr.definitions.len().max(mgr.sde_achievement_count);
    let version = format!("24.1.{count}");
    super::quasar_achievements::seed_or_upgrade_achievements_flatbuffer(&version, &fb);
}

fn build_unclaimed_rewards_response(
    type_url: &str,
    mgr: &AchievementManager,
    cid: u32,
) -> Result<eve_proto::quasar::GoogleAny, (u32, String)> {
    let achievements = mgr.get_or_init_achievements(cid);
    let mut msg = pb::message(type_url);
    for a in &achievements {
        if a.unclaimed_reward_count == 0 || (a.def.reward_isk <= 0 && a.def.reward_sp <= 0) {
            continue;
        }
        let ms_ids: Vec<u32> = if !a.reached_milestones.is_empty() {
            a.reached_milestones
                .iter()
                .rev()
                .take(a.unclaimed_reward_count as usize)
                .copied()
                .rev()
                .collect()
        } else {
            (1..=a.unclaimed_reward_count).collect()
        };
        for m_id in ms_ids {
            let rew_uuid = super::quasar_achievements::achievement_reward_uuid(a.def.id, m_id);
            msg = msg.add_with("rewards", |rew| {
                rew.set("achievement_source.achievement.uuid", id_to_uuid(a.def.id))
                    .set("achievement_source.milestone.uuid", id_to_uuid(m_id))
                    .add_with("unclaimed_rewards", |ident| ident.set("uuid", rew_uuid))
            });
        }
    }
    msg.to_any_or_internal_err()
}

pub fn register_achievement_handlers(
    router: &PublicGatewayRouter,
    _db: Arc<WorldRepository>,
    manager: Arc<AchievementManager>,
) {
    if manager.sde_achievement_count > 0 {
        seed_client_achievements_storage(&manager);
    }

    // 1. eve_public.achievement.api.GetRequest -> GetResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.achievement.api.GetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            let aid_opt = dyn_msg.get(1).and_then(extract_u32_ident);
            let aid = match aid_opt {
                Some(id) if id > 0 => {
                    if !mgr.definitions.iter().any(|d| d.id == id) {
                        return Err((STATUS_NOT_FOUND, "Achievement not found".into()));
                    }
                    id
                }
                Some(_) => return Err((STATUS_BAD_REQUEST, "Invalid achievement ID".into())),
                None => return Err((STATUS_BAD_REQUEST, "Missing achievement ID".into())),
            };

            let achievements = mgr.get_or_init_achievements(cid);
            let a = achievements
                .iter()
                .find(|x| x.def.id == aid)
                .ok_or_else(|| (STATUS_NOT_FOUND, "Achievement not found".into()))?;

            let ts_proto = GoogleTimestamp {
                seconds: a.completed_date.unwrap_or(1_700_000_000) as i64,
                nanos: 0,
            };
            let pts_per_ms = a.def.score / (a.def.milestone_targets.len().max(1) as u32);
            let mut msg = pb::message("eve_public.achievement.api.GetResponse");
            if a.completed {
                msg = msg.set("completed_date", ts_proto.clone());
            } else {
                msg = msg.set("not_completed", true);
            }
            msg = msg.set("progress_value", a.progress);
            for m_id in &a.reached_milestones {
                msg = msg.add_with("reached_milestones", |rm| {
                    rm.set("milestone.uuid", id_to_uuid(*m_id))
                        .set("reached_date", ts_proto.clone())
                        .set("category_points_awarded", pts_per_ms)
                });
            }

            msg.to_any_or_internal_err()
        }),
    );

    // 2. eve_public.achievement.category.api.GetRequest -> GetResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.achievement.category.api.GetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let cat_id = dyn_msg
                .get(1)
                .and_then(extract_u32_ident)
                .filter(|&id| id > 0)
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing category identifier".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let score = mgr.category_score(cid, cat_id);
            let reached_milestones = mgr.reached_category_milestones(cid, cat_id);
            let mut msg = pb::message("eve_public.achievement.category.api.GetResponse")
                .set("score", score);
            for rm in reached_milestones {
                let ts = GoogleTimestamp {
                    seconds: rm.reached_date as i64,
                    nanos: 0,
                };
                msg = msg.add_with("reached_milestones", |entry| {
                    entry
                        .set("milestone.uuid", id_to_uuid(rm.milestone_id))
                        .set("reached_date", ts)
                });
            }
            msg.to_any_or_internal_err()
        }),
    );

    // 3. eve_public.achievement.showcase.api.GetCharacterScoreRequest -> GetCharacterScoreResponse
    let mgr_sc_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.achievement.showcase.api.GetCharacterScoreRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_cid = match dyn_msg.get(1) {
                None => cid,
                Some(DynamicValue::Message(m)) if m.get(1).is_none() => cid,
                Some(v) => extract_u32_ident(v)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "Invalid character identifier".into()))?,
            };

            let mgr_sc = mgr_sc_base.with_db(Arc::clone(db));
            let score = mgr_sc.total_character_score(target_cid);
            pb::message("eve_public.achievement.showcase.api.GetCharacterScoreResponse")
                .set("score", score)
                .to_any_or_internal_err()
        }),
    );

    // 4. eve_public.achievement.reward.api.GetUnclaimedRequest -> GetUnclaimedResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.achievement.reward.api.GetUnclaimedRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            build_unclaimed_rewards_response(
                "eve_public.achievement.reward.api.GetUnclaimedResponse",
                &mgr,
                cid,
            )
        }),
    );

    // 5. eve_public.achievement.reward.api.ClaimRequest -> ClaimResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve_public.achievement.reward.api.ClaimRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mut filter = RewardClaimFilter::default();
            if let Some(DynamicValue::Message(src)) = dyn_msg.get(1) {
                if let Some(v) = src.get(1) {
                    filter.achievement_id = Some(
                        extract_u32_ident(v)
                            .filter(|&id| id > 0)
                            .ok_or_else(|| (STATUS_BAD_REQUEST, "Invalid achievement identifier".into()))?,
                    );
                }
                if let Some(v) = src.get(2) {
                    filter.milestone_id = Some(
                        extract_u32_ident(v)
                            .filter(|&id| id > 0)
                            .ok_or_else(|| (STATUS_BAD_REQUEST, "Invalid milestone identifier".into()))?,
                    );
                }
            } else if let Some(DynamicValue::Message(src)) = dyn_msg.get(2) {
                if let Some(v) = src.get(1) {
                    filter.category_id = Some(
                        extract_u32_ident(v)
                            .filter(|&id| id > 0)
                            .ok_or_else(|| (STATUS_BAD_REQUEST, "Invalid category identifier".into()))?,
                    );
                }
                if let Some(v) = src.get(2) {
                    filter.milestone_id = Some(
                        extract_u32_ident(v)
                            .filter(|&id| id > 0)
                            .ok_or_else(|| (STATUS_BAD_REQUEST, "Invalid milestone identifier".into()))?,
                    );
                }
            }
            let mgr = mgr_base.with_db(Arc::clone(db));
            let has_configured_payout = mgr.get_or_init_achievements(cid).into_iter().any(|a| {
                a.unclaimed_reward_count > 0
                    && (a.def.reward_isk > 0 || a.def.reward_sp > 0)
                    && filter.achievement_id.is_none_or(|id| a.def.id == id)
                    && filter.category_id.is_none_or(|cat| a.def.category_id == cat)
            });
            if !has_configured_payout {
                return Err((
                    STATUS_PRECONDITION_FAILED,
                    "No operator-configured achievement reward payouts are claimable; client FSD `achievements.static` ships no server CDN reward definitions".into(),
                ));
            }
            let claimed = mgr.claim_rewards_filtered(cid, db, &filter);
            if claimed == 0 {
                return Err((
                    STATUS_PRECONDITION_FAILED,
                    "No matching unclaimed achievement rewards".into(),
                ));
            }
            pb::message("eve_public.achievement.reward.api.ClaimResponse")
                .to_any_or_internal_err()
        }),
    );

    // 6. eve_public.achievement.definition.api.cdn.GetLatestRequest -> GetLatestResponse
    // V24.02 FlatbufferContentProvider.fetch treats any non-200 status as GenericError
    // and skips downloading whenever checkpoint.version matches local current_version
    // (GetLatestResponse has only field 1 checkpoint). Always return 200 OK with the
    // authoritative 24.1.<count> checkpoint so matching clients skip re-download and
    // stale clients upgrade without 503 startup exceptions.
    let mgr_cdn = Arc::clone(&manager);
    let esi_port_cdn = Arc::clone(&router.esi_port);
    router.register_handler(
        "eve_public.achievement.definition.api.cdn.GetLatestRequest",
        Arc::new(move |_ctx, _any, _dyn_msg| {
            let count = mgr_cdn.sde_achievement_count;
            let hash = &mgr_cdn.sde_achievement_hash;
            let cdn_base = crate::quasar_gateway::resolve_cdn_base_url(
                esi_port_cdn.load(std::sync::atomic::Ordering::Acquire),
            );
            let url = format!("{cdn_base}/achievements/v24.1.{count}/{hash}.fb");

            let fb = mgr_cdn.flatbuffer_bytes();
            let crc_val = crate::router::cache_notifications::crc32_ieee(&fb) as u32;
            let msg = pb::message("eve_public.achievement.definition.api.cdn.GetLatestResponse")
                .set("checkpoint.url", &url)
                .set("checkpoint.crc.crc", crc_val)
                .set_with("checkpoint.version", |ver| {
                    ver.set("major", 24u32)
                        .set("minor", 1u32)
                        .set("patch", count as u32)
                });

            msg.to_any_or_internal_err()
        }),
    );

    // 7-11. Admin handlers (AddProgress, Complete, Reset, ResetAll, Category Reset)
    register_achievement_admin_handlers(router, Arc::clone(&manager));

    // 12. eve.achievement.api.GetRequest -> GetResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve.achievement.api.GetRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            let mgr = mgr_base.with_db(Arc::clone(db));
            let score = ctx
                .effective_character_id()
                .map(|cid| mgr.total_character_score(cid))
                .unwrap_or(0);
            pb::message("eve.achievement.api.GetResponse")
                .set("not_completed", true)
                .set("progress_value", score as u64)
                .to_any_or_internal_err()
        }),
    );

    // 13. eve.achievement.category.api.GetRequest -> GetResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve.achievement.category.api.GetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let cat_id = dyn_msg
                .get(1)
                .and_then(extract_u32_ident)
                .filter(|&id| id > 0)
                .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing category identifier".into()))?;
            let mgr = mgr_base.with_db(Arc::clone(db));
            let score = ctx
                .effective_character_id()
                .map(|cid| mgr.category_score(cid, cat_id))
                .unwrap_or(0);
            pb::message("eve.achievement.category.api.GetResponse")
                .set("score", score)
                .to_any_or_internal_err()
        }),
    );

    // 14. eve.achievement.definition.api.GetLatestRequest -> GetLatestResponse
    let mgr_cdn_eve = Arc::clone(&manager);
    router.register_handler(
        "eve.achievement.definition.api.GetLatestRequest",
        Arc::new(move |_ctx, _any, _dyn| {
            let json_bytes = serde_json::to_vec(&*mgr_cdn_eve.definitions).unwrap_or_default();
            let hash = sha256_hex(&json_bytes);
            pb::message("eve.achievement.definition.api.GetLatestResponse")
                .set("checkpoint.url", &hash)
                .to_any_or_internal_err()
        }),
    );

    // 15. eve.achievement.definition.version.api.ListRequest -> ListResponse
    router.register_handler(
        "eve.achievement.definition.version.api.ListRequest",
        Arc::new(move |_ctx, _any, _dyn| {
            pb::message("eve.achievement.definition.version.api.ListResponse")
                .add_with("versions", |v| {
                    v.set("major", 24u32)
                        .set("minor", 1u32)
                        .set("patch", 1u32)
                        .add("build_tags", "air-achievements")
                })
                .to_any_or_internal_err()
        }),
    );

    // 16. eve.achievement.definition.version.api.GetDefaultVersionRequest -> GetDefaultVersionResponse
    router.register_handler(
        "eve.achievement.definition.version.api.GetDefaultVersionRequest",
        Arc::new(move |_ctx, _any, _dyn| {
            pb::message("eve.achievement.definition.version.api.GetDefaultVersionResponse")
                .set("version.major", 24u32)
                .set("version.minor", 1u32)
                .set("version.patch", 1u32)
                .add("version.build_tags", "air-achievements")
                .to_any_or_internal_err()
        }),
    );

    // 17. eve.achievement.reward.api.GetUnclaimedRequest -> GetUnclaimedResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve.achievement.reward.api.GetUnclaimedRequest",
        Arc::new(move |ctx, db, _any, _dyn| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            build_unclaimed_rewards_response(
                "eve.achievement.reward.api.GetUnclaimedResponse",
                &mgr,
                cid,
            )
        }),
    );

    // 18. eve.achievement.showcase.api.GetCharacterScoreRequest -> GetCharacterScoreResponse
    let mgr_base = Arc::clone(&manager);
    router.register_db_handler(
        "eve.achievement.showcase.api.GetCharacterScoreRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let Some(cid) = ctx.effective_character_id() else {
                return Err((STATUS_FORBIDDEN, "Active character required".into()));
            };
            let target_cid = match dyn_msg.get(1) {
                None => cid,
                Some(DynamicValue::Message(m)) if m.get(1).is_none() => cid,
                Some(v) => extract_u32_ident(v)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| (STATUS_BAD_REQUEST, "Invalid character identifier".into()))?,
            };
            let mgr = mgr_base.with_db(Arc::clone(db));
            let score = mgr.total_character_score(target_cid);
            pb::message("eve.achievement.showcase.api.GetCharacterScoreResponse")
                .set("score", score)
                .to_any_or_internal_err()
        }),
    );
}

#[cfg(test)]
#[path = "quasar_achievements_ops_tests.rs"]
mod quasar_achievements_ops_tests;

