//! `pve_content_providers` — Lifecycle [`SystemContentProvider`] registrations for
//! special sites (incursions, Drifter hives, Triglavian minor victories, seasonal events)
//! and dynamic resource/mining sites (`#1542` Track 2a).

#![forbid(unsafe_code)]

use crate::rng::MechanicRng;
use crate::router::ServerContext;
use crate::services::combat_crimewatch::{CombatRuntimeState, ExtendedNpcEntity};
use crate::system_actor::{
    AsteroidState, SystemActivationError, SystemContentMaintenanceContext, SystemContentProvider,
    SystemContentProviderMetadata, SystemContentSeedContext, SystemHandle, SystemRegistry,
};
use eve_db::lock_rank::{AnyRwLock, RankedRwLock, RANK_LEAF};
use eve_db::WorldRepository;
use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
use eve_sde::{SdeRegistry, SolarSystemId};
use glam::DVec3;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

pub(crate) const PROVIDER_SPECIAL_SITES: &str = "pve_special_sites";
pub(crate) const PROVIDER_HOMEFRONT_SITES: &str = "pve_homefront_sites";
pub(crate) const PROVIDER_RESOURCE_SITES: &str = "resource_sites";
pub(crate) const PROVIDER_EXPLORATION_SITES: &str = "exploration_sites";
pub(crate) const PROVIDER_WORMHOLE_SITES: &str = "wormhole_sites";

/// Rehydrates a persisted [`ExtendedNpcEntity`] ball into [`ActivationBallSink`] with zero DB writes (`#1542`).
pub(crate) fn spawn_npc_entity_ball_in_sink(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &SdeRegistry,
    entity: &ExtendedNpcEntity,
) {
    if target.has_ball(entity.ball_id) {
        return;
    }
    let sde_type = sde.types.get(&entity.type_id);
    let cs = ServerContext::build_type_combat_state_from_sde_seeded(
        sde,
        entity.type_id,
        entity.ball_id.unsigned_abs(),
    );
    let fac_owner = if entity.faction_id > 0 {
        i64::from(entity.faction_id)
    } else {
        500_005
    };
    let ball = Ball {
        id: entity.ball_id,
        type_id: entity.type_id,
        position: entity.spawn_position,
        velocity: DVec3::ZERO,
        max_velocity: sde_type
            .and_then(|t| t.default_attributes.get(&37).copied())
            .unwrap_or(350.0),
        inertia: 1.0,
        mass: sde_type
            .map(|t| t.mass)
            .filter(|&m| m > 0.0)
            .unwrap_or(2_500_000.0),
        radius: sde_type
            .map(|t| t.radius)
            .filter(|&r| r > 0.0)
            .unwrap_or(45.0),
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let meta = SlimItemMeta {
        group_id: sde_type.map(|t| t.group_id).unwrap_or(959),
        category_id: sde_type.map(|t| t.category_id).unwrap_or(11),
        owner_id: fac_owner,
        char_id: None,
        corp_id: super::combat_crimewatch::combat_npc_ai::resolve_npc_corp_id_for_sde_faction(
            sde, fac_owner,
        ),
        alliance_id: -1,
        security_status: -1.0,
        is_cloaked: false,
        name: sde_type
            .map(|t| t.name.clone())
            .filter(|n| !n.is_empty()),
        ..Default::default()
    };
    target.spawn_ball_with_meta(ball, cs, meta);
}

/// Syncs `combat_ephemeral` with persisted DB state (`0` DB writes) and applies in-memory
/// `npc_entities` insertions/removals for read-pure rehydration (`#1542` `BF-05`/`BF-06`).
pub(crate) fn sync_and_update_ephemeral_npc_entities_no_db_write(
    db: &WorldRepository,
    combat_ephemeral: &dyn AnyRwLock<CombatRuntimeState>,
    inserts: Vec<(i64, ExtendedNpcEntity)>,
    removals: &[i64],
) {
    super::combat_crimewatch::rehydrate_combat_runtime_locks_with_hook(
        db,
        combat_ephemeral,
        false,
        || {},
    );
    if inserts.is_empty() && removals.is_empty() {
        return;
    }
    let mut rt = combat_ephemeral
        .write()
        .unwrap_or_else(|e| e.into_inner());
    for (bid, ent) in inserts {
        rt.npc_entities.entry(bid).or_insert(ent);
    }
    for bid in removals {
        rt.npc_entities.remove(bid);
    }
}

/// Builds default [`SlimItemMeta`] from SDE type metadata for activation/lifecycle static balls
/// so live `try_spawn_ball_with_meta` calls match seed-context metadata and grid `AddBalls2` visibility.
pub(crate) fn build_default_slim_meta_from_sde(sde: &SdeRegistry, type_id: u32) -> SlimItemMeta {
    let (group_id, category_id, name) = sde
        .types
        .get(&type_id)
        .map(|t| {
            (
                t.group_id,
                t.category_id,
                (!t.name.is_empty()).then(|| t.name.clone()),
            )
        })
        .unwrap_or((0, 0, None));
    SlimItemMeta {
        group_id,
        category_id,
        owner_id: 1,
        char_id: None,
        corp_id: -1,
        alliance_id: -1,
        security_status: 0.0,
        is_cloaked: false,
        name,
        ..Default::default()
    }
}

/// Abstracts `Cold -> Loading -> Live` activation seeding (`SeedCtx`) vs deferred live-actor
/// maintenance replay (`LiveHandle`) after `WorldRepository::writer` contention (`#1542`).
pub(crate) enum ActivationBallSink<'a, 'b> {
    SeedCtx(&'a mut SystemContentSeedContext<'b>),
    LiveHandle {
        solar_system_id: SolarSystemId,
        registry: &'a SystemRegistry,
        handle: &'a SystemHandle,
        sde: &'a Arc<SdeRegistry>,
        now_unix: u64,
        existing_balls: HashSet<i64>,
    },
}

impl<'a, 'b> ActivationBallSink<'a, 'b> {
    pub(crate) fn from_live_handle_parts(
        solar_system_id: SolarSystemId,
        registry: &'a SystemRegistry,
        handle: &'a SystemHandle,
        sde: &'a Arc<SdeRegistry>,
        now_unix: u64,
    ) -> Self {
        let existing_balls = handle.view().balls.keys().copied().collect();
        Self::LiveHandle {
            solar_system_id,
            registry,
            handle,
            sde,
            now_unix,
            existing_balls,
        }
    }

    pub(crate) fn from_live_handle(
        ctx: &'a SystemContentMaintenanceContext<'_>,
        sde: &'a Arc<SdeRegistry>,
    ) -> Self {
        Self::from_live_handle_parts(
            ctx.solar_system_id,
            ctx.registry,
            ctx.handle,
            sde,
            ctx.now_unix_secs,
        )
    }

    pub(crate) fn solar_system_id(&self) -> SolarSystemId {
        match self {
            Self::SeedCtx(s) => s.solar_system_id,
            Self::LiveHandle { solar_system_id, .. } => *solar_system_id,
        }
    }

    pub(crate) fn db_read_safe(&self) -> bool {
        match self {
            Self::SeedCtx(s) => s.db_read_safe,
            Self::LiveHandle { .. } => true,
        }
    }

    pub(crate) fn now_unix_secs(&self) -> u64 {
        match self {
            Self::SeedCtx(s) => s.now_unix_secs(),
            Self::LiveHandle { now_unix, .. } => *now_unix,
        }
    }

    pub(crate) fn has_ball(&self, bid: i64) -> bool {
        match self {
            Self::SeedCtx(s) => s.ballpark.balls.contains_key(&bid),
            Self::LiveHandle { existing_balls, .. } => existing_balls.contains(&bid),
        }
    }

    pub(crate) fn stage_post_commit<F>(&mut self, cb: F)
    where
        F: FnOnce() + Send + 'static,
    {
        match self {
            Self::SeedCtx(s) => s.stage_post_commit(cb),
            Self::LiveHandle { .. } => cb(),
        }
    }

    pub(crate) fn stage_post_commit_with_handle<F>(&mut self, cb: F)
    where
        F: FnOnce(&SystemHandle, &SystemRegistry) + Send + 'static,
    {
        match self {
            Self::SeedCtx(s) => s.stage_post_commit_with_handle(cb),
            Self::LiveHandle { handle, registry, .. } => cb(handle, registry),
        }
    }

    pub(crate) fn emit_signal_tracker_deltas(
        &self,
        db: &WorldRepository,
        sde: &SdeRegistry,
        added_anoms: &[eve_db::CosmicAnomalyRecord],
        removed_anom_ids: &[String],
        added_sigs: &[eve_db::CosmicSignatureRecord],
        removed_sig_ids: &[String],
    ) {
        if added_anoms.is_empty()
            && removed_anom_ids.is_empty()
            && added_sigs.is_empty()
            && removed_sig_ids.is_empty()
        {
            return;
        }
        let registry = match self {
            Self::SeedCtx(s) => s.registry,
            Self::LiveHandle { registry, .. } => registry,
        };
        super::fleet_social::fleet_social_scanning::emit_signal_tracker_deltas_with_db(
            db,
            sde,
            registry
                .pending_notifications_opt()
                .map(|p| p as &dyn AnyRwLock<_>),
            registry.notify_tx_opt(),
            self.solar_system_id(),
            added_anoms,
            removed_anom_ids,
            added_sigs,
            removed_sig_ids,
        );
    }

    pub(crate) fn spawn_ball(&mut self, ball: Ball) {
        match self {
            Self::SeedCtx(s) => s.spawn_ball(ball),
            Self::LiveHandle { .. } => self.spawn_ball_with_combat(ball, CombatState::default()),
        }
    }

    pub(crate) fn spawn_ball_with_combat(&mut self, ball: Ball, cs: CombatState) {
        match self {
            Self::SeedCtx(s) => s.spawn_ball_with_combat(ball, cs),
            Self::LiveHandle { handle, sde, existing_balls, .. } => {
                existing_balls.insert(ball.id);
                let meta = build_default_slim_meta_from_sde(sde, ball.type_id);
                handle.try_spawn_ball_with_meta(ball, cs, meta);
            }
        }
    }

    pub(crate) fn spawn_ball_with_meta(&mut self, ball: Ball, cs: CombatState, meta: SlimItemMeta) {
        match self {
            Self::SeedCtx(s) => s.spawn_ball_with_meta(ball, cs, meta),
            Self::LiveHandle { handle, existing_balls, .. } => {
                existing_balls.insert(ball.id);
                handle.try_spawn_ball_with_meta(ball, cs, meta);
            }
        }
    }

    pub(crate) fn spawn_asteroid(&mut self, asteroid: AsteroidState, ball: Ball) {
        match self {
            Self::SeedCtx(s) => s.spawn_asteroid(asteroid, ball),
            Self::LiveHandle { handle, existing_balls, .. } => {
                existing_balls.insert(ball.id);
                handle.try_spawn_asteroid(asteroid, ball);
            }
        }
    }

    pub(crate) fn remove_ball(&mut self, bid: i64) {
        match self {
            Self::SeedCtx(s) => {
                let _ = s.ballpark.remove_ball(bid);
            }
            Self::LiveHandle { handle, existing_balls, .. } => {
                existing_balls.remove(&bid);
                handle.try_remove_ball(bid);
            }
        }
    }

    pub(crate) fn claim_special_site_ball(&mut self, bid: i64) -> bool {
        match self {
            Self::SeedCtx(s) => s.claim_special_site_ball(bid),
            Self::LiveHandle { registry, solar_system_id, .. } => {
                registry.claim_special_site_ball(*solar_system_id, bid)
            }
        }
    }

    pub(crate) fn claim_wh_ore_anomaly_hydration(&mut self, anomaly_id: &str) -> bool {
        match self {
            Self::SeedCtx(s) => s.claim_wh_ore_anomaly_hydration(anomaly_id),
            Self::LiveHandle { registry, solar_system_id, .. } => {
                registry.claim_wh_ore_anomaly_hydration(*solar_system_id, anomaly_id)
            }
        }
    }

    pub(crate) fn snapshot_balls(&self) -> Vec<Ball> {
        match self {
            Self::SeedCtx(s) => s.ballpark.balls.values().cloned().collect(),
            Self::LiveHandle { handle, .. } => handle.view().balls.values().cloned().collect(),
        }
    }
}

fn is_db_writer_uncontended(db: &WorldRepository) -> bool {
    db.try_with_sqlite_conn(|_| ()).is_some()
}

fn has_live_player_presence(
    db: &WorldRepository,
    handle: &SystemHandle,
    sys_id: SolarSystemId,
) -> bool {
    if handle.event_tx.receiver_count() > 0 {
        return true;
    }
    let view = handle.view();
    db.with_snapshot(|snap| {
        snap.characters.values().any(|ch| {
            ch.solar_system_id == sys_id
                && ch.station_id.is_none()
                && ch.structure_id.is_none()
                && ch.active_ship_id > 0
                && view.balls.contains_key(&ch.active_ship_id)
        })
    })
}

fn run_or_defer_seed(
    deferred: &Mutex<HashSet<SolarSystemId>>,
    db: &WorldRepository,
    sys_id: SolarSystemId,
    run: impl FnOnce(),
) {
    if !is_db_writer_uncontended(db) {
        deferred
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(sys_id);
        return;
    }
    deferred
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&sys_id);
    run();
}

fn take_deferred_if_uncontended(
    deferred: &Mutex<HashSet<SolarSystemId>>,
    db: &WorldRepository,
    sys_id: SolarSystemId,
) -> bool {
    let mut guard = deferred.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.contains(&sys_id) {
        return false;
    }
    if !is_db_writer_uncontended(db) {
        return false;
    }
    guard.remove(&sys_id)
}

struct SpecialSitesContentProvider {
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    combat_ephemeral: Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
    deferred_seed_systems: Mutex<HashSet<SolarSystemId>>,
}

impl SystemContentProvider for SpecialSitesContentProvider {
    fn name(&self) -> &'static str {
        PROVIDER_SPECIAL_SITES
    }

    fn metadata(&self) -> SystemContentProviderMetadata {
        SystemContentProviderMetadata {
            name: self.name(),
            has_tick: true,
            has_expire: true,
        }
    }

    fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        let sys_id = ctx.solar_system_id;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            super::pve_special_sites::seed_special_sites_in_activation(
                &mut sink,
                &sde,
                &db,
                &*self.combat_ephemeral,
            );
        });
        Ok(())
    }

    fn tick(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if take_deferred_if_uncontended(&self.deferred_seed_systems, &db, ctx.solar_system_id) {
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            super::pve_special_sites::seed_special_sites_in_activation(
                &mut sink,
                &sde,
                &db,
                &*self.combat_ephemeral,
            );
        }
        if !is_db_writer_uncontended(&db) {
            return Ok(());
        }
        super::pve_special_sites_seasonal::tick_seasonal_event_sites_for_system_sync(
            sde.as_ref(),
            db.as_ref(),
            &*self.combat_ephemeral,
            ctx.handle,
            ctx.solar_system_id,
            ctx.now_unix_secs,
        );
        Ok(())
    }

    fn expire(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if !is_db_writer_uncontended(&db) {
            return Ok(());
        }
        super::pve_special_sites_seasonal::expire_seasonal_event_sites_for_system_sync(
            db.as_ref(),
            &*self.combat_ephemeral,
            Some(ctx.handle),
            ctx.solar_system_id,
            ctx.now_unix_secs,
        );
        Ok(())
    }
}

struct ResourceSitesContentProvider {
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    combat_ephemeral: Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
    mechanic_rng: Arc<MechanicRng>,
    deferred_seed_systems: Mutex<HashSet<SolarSystemId>>,
}

impl SystemContentProvider for ResourceSitesContentProvider {
    fn name(&self) -> &'static str {
        PROVIDER_RESOURCE_SITES
    }

    fn metadata(&self) -> SystemContentProviderMetadata {
        SystemContentProviderMetadata {
            name: self.name(),
            has_tick: true,
            has_expire: false,
        }
    }

    fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        let sys_id = ctx.solar_system_id;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            super::mining_sites::seed_resource_sites_in_activation(
                &mut sink,
                sde.as_ref(),
                db.as_ref(),
                &*self.combat_ephemeral,
                &self.mechanic_rng,
            );
        });
        Ok(())
    }

    fn tick(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if take_deferred_if_uncontended(&self.deferred_seed_systems, &db, ctx.solar_system_id) {
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            super::mining_sites::seed_resource_sites_in_activation(
                &mut sink,
                sde.as_ref(),
                db.as_ref(),
                &*self.combat_ephemeral,
                &self.mechanic_rng,
            );
        }
        if !is_db_writer_uncontended(&db) {
            return Ok(());
        }
        if has_live_player_presence(&db, ctx.handle, ctx.solar_system_id) {
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            super::mining_sites::seed_unseeded_resource_sites_for_live_system_sync(
                &mut sink,
                sde.as_ref(),
                db.as_ref(),
                &*self.combat_ephemeral,
                &self.mechanic_rng,
            );
        }
        super::mining_sites::tick_resource_sites_for_system_sync(
            sde.as_ref(),
            db.as_ref(),
            ctx.handle,
            ctx.solar_system_id,
            ctx.now_unix_secs,
        );
        Ok(())
    }
}

struct HomefrontSitesContentProvider {
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    deferred_seed_systems: Mutex<HashSet<SolarSystemId>>,
}

impl SystemContentProvider for HomefrontSitesContentProvider {
    fn name(&self) -> &'static str {
        PROVIDER_HOMEFRONT_SITES
    }

    fn metadata(&self) -> SystemContentProviderMetadata {
        SystemContentProviderMetadata {
            name: self.name(),
            has_tick: true,
            has_expire: false,
        }
    }

    fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        let sys_id = ctx.solar_system_id;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            super::pve_homefront_lifecycle::seed_homefront_sites_in_activation(
                &mut sink,
                sde.as_ref(),
                db.as_ref(),
            );
        });
        Ok(())
    }

    fn tick(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if take_deferred_if_uncontended(&self.deferred_seed_systems, &db, ctx.solar_system_id) {
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            super::pve_homefront_lifecycle::seed_homefront_sites_in_activation(
                &mut sink,
                sde.as_ref(),
                db.as_ref(),
            );
        }
        if !is_db_writer_uncontended(&db)
            || !has_live_player_presence(&db, ctx.handle, ctx.solar_system_id)
        {
            return Ok(());
        }
        let sys_id = ctx.solar_system_id;
        let eligible_hf = super::pve_homefront_sites::HOMEFRONT_SYSTEMS.contains(&sys_id)
            || super::pve_special_sites_ops::is_homefront_exordium_system(sde.as_ref(), sys_id);
        if eligible_hf {
            let needs_records = db.with_snapshot(|snap| {
                !snap.pve_special_sites.homefront_sites.contains_key(&sys_id)
            });
            if needs_records {
                super::pve_special_sites::with_pve_special_reg_db(
                    &db,
                    ctx.now_unix_secs,
                    |reg| {
                        super::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
                            sde.as_ref(),
                            reg,
                            sys_id,
                        );
                    },
                );
            }
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            super::pve_homefront_lifecycle::seed_homefront_sites_in_activation(
                &mut sink,
                sde.as_ref(),
                db.as_ref(),
            );
        }
        Ok(())
    }
}

fn seed_or_rehydrate_exploration_on_activation(
    sink: &mut ActivationBallSink<'_, '_>,
    sde: &Arc<SdeRegistry>,
    db: &Arc<WorldRepository>,
    combat_ephemeral: &Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
) {
    let sys_id = sink.solar_system_id();
    let now = sink.now_unix_secs();
    super::pve_exploration_seeding::rehydrate_exploration_sites_in_activation(
        sink,
        sde.as_ref(),
        db,
        combat_ephemeral,
    );
    let is_pochven = sde
        .solar_systems
        .get(&sys_id)
        .is_some_and(|s| s.region_id == super::space_destiny::space_pochven_wormholes::POCHVEN_REGION_ID);
    if is_pochven && sink.db_read_safe() {
        let already_seeded = super::pve_exploration::read_pve_exploration_reg_db(
            db,
            now,
            |reg| reg.seeded_systems.get(&sys_id).copied().unwrap_or(false),
        );
        if !already_seeded {
            let sde_cl = Arc::clone(sde);
            let db_cl = Arc::clone(db);
            let combat_cl = Arc::clone(combat_ephemeral);
            sink.stage_post_commit_with_handle(move |handle, registry| {
                let mut live_sink = ActivationBallSink::from_live_handle_parts(
                    sys_id,
                    registry,
                    handle,
                    &sde_cl,
                    now,
                );
                super::pve_exploration_seeding::seed_pochven_hypnosian_sites_in_activation(
                    &mut live_sink,
                    &sde_cl,
                    &db_cl,
                    &*combat_cl,
                );
            });
        }
    }
}

struct ExplorationSitesContentProvider {
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    combat_ephemeral: Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
    mechanic_rng: Arc<MechanicRng>,
    deferred_seed_systems: Mutex<HashSet<SolarSystemId>>,
}

impl SystemContentProvider for ExplorationSitesContentProvider {
    fn name(&self) -> &'static str {
        PROVIDER_EXPLORATION_SITES
    }

    fn metadata(&self) -> SystemContentProviderMetadata {
        SystemContentProviderMetadata {
            name: self.name(),
            has_tick: true,
            has_expire: false,
        }
    }

    fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        let sys_id = ctx.solar_system_id;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            seed_or_rehydrate_exploration_on_activation(
                &mut sink,
                &sde,
                &db,
                &self.combat_ephemeral,
            );
        });
        Ok(())
    }

    fn tick(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if take_deferred_if_uncontended(&self.deferred_seed_systems, &db, ctx.solar_system_id) {
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            seed_or_rehydrate_exploration_on_activation(
                &mut sink,
                &sde,
                &db,
                &self.combat_ephemeral,
            );
        }
        if !is_db_writer_uncontended(&db)
            || !has_live_player_presence(&db, ctx.handle, ctx.solar_system_id)
        {
            return Ok(());
        }
        let already_seeded = super::pve_exploration::read_pve_exploration_reg_db(
            &db,
            ctx.now_unix_secs,
            |reg| {
                reg.seeded_systems
                    .get(&ctx.solar_system_id)
                    .copied()
                    .unwrap_or(false)
            },
        );
        if !already_seeded {
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            super::pve_exploration_seeding::seed_exploration_sites_in_activation(
                &mut sink,
                &sde,
                &db,
                &self.combat_ephemeral,
                &self.mechanic_rng,
            );
        }
        Ok(())
    }
}

struct WormholeContentProvider {
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    combat_ephemeral: Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
    deferred_seed_systems: Mutex<HashSet<SolarSystemId>>,
}

impl SystemContentProvider for WormholeContentProvider {
    fn name(&self) -> &'static str {
        PROVIDER_WORMHOLE_SITES
    }

    fn metadata(&self) -> SystemContentProviderMetadata {
        SystemContentProviderMetadata {
            name: self.name(),
            has_tick: true,
            has_expire: false,
        }
    }

    fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        let sys_id = ctx.solar_system_id;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            super::space_destiny::space_pochven_wormholes::hydrate_pochven_wormholes_in_activation(
                &mut sink,
                &sde,
                &db,
                &self.combat_ephemeral,
            );
        });
        Ok(())
    }

    fn tick(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if take_deferred_if_uncontended(&self.deferred_seed_systems, &db, ctx.solar_system_id) {
            let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            super::space_destiny::space_pochven_wormholes::hydrate_pochven_wormholes_in_activation(
                &mut sink,
                &sde,
                &db,
                &self.combat_ephemeral,
            );
        }
        Ok(())
    }
}

/// Registers default PvE, Homefront, resource, exploration, and wormhole [`SystemContentProvider`]
/// hooks on `registry` in deterministic activation order (`#1542`). Safe to invoke idempotently.
pub(crate) fn register_default_pve_content_providers(
    registry: &SystemRegistry,
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    combat_ephemeral: Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
    mechanic_rng: Arc<MechanicRng>,
) -> Result<(), SystemActivationError> {
    let providers: [Arc<dyn SystemContentProvider>; 5] = [
        Arc::new(SpecialSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
            combat_ephemeral: Arc::clone(&combat_ephemeral),
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(ResourceSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
            combat_ephemeral: Arc::clone(&combat_ephemeral),
            mechanic_rng: Arc::clone(&mechanic_rng),
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(HomefrontSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(ExplorationSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
            combat_ephemeral: Arc::clone(&combat_ephemeral),
            mechanic_rng,
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(WormholeContentProvider {
            sde,
            db,
            combat_ephemeral,
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
    ];
    for provider in providers {
        let _ = registry.register_content_provider(provider)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "pve_content_providers_tests.rs"]
mod pve_content_providers_tests;
