//! `pve_content_providers` — Lifecycle [`SystemContentProvider`] registrations for
//! special sites (incursions, Drifter hives, Triglavian minor victories, seasonal events)
//! and dynamic resource/mining sites (`#1542` Track 2a).

#![forbid(unsafe_code)]

use crate::rng::MechanicRng;
use crate::router::ServerContext;
use crate::services::combat_crimewatch::ExtendedNpcEntity;
use crate::system_actor::{
    AsteroidState, SystemActivationError, SystemContentMaintenanceContext, SystemContentProvider,
    SystemContentProviderMetadata, SystemContentSeedContext, SystemHandle, SystemRegistry,
};
use eve_db::lock_rank::AnyRwLock;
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

/// Applies insert-if-absent and removal mutations on `systems`'s NPC runtime for system activation
/// (`0` DB writes, `#1541`, `#1542`).
pub(crate) fn update_extended_npc_entities(
    systems: &SystemRegistry,
    solar_system_id: SolarSystemId,
    inserts: Vec<(i64, ExtendedNpcEntity)>,
    removals: &[i64],
) {
    super::combat_crimewatch::apply_extended_npc_updates_in_system(
        systems,
        solar_system_id,
        inserts.into_iter().map(|(_, ent)| ent),
        removals,
    );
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
        super::fleet_social_scanning::emit_signal_tracker_deltas_with_db(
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
        let registry = ctx.registry;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            super::pve_special_sites::seed_special_sites_in_activation(
                &mut sink,
                &sde,
                &db,
                registry,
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
                ctx.registry,
            );
        }
        if !is_db_writer_uncontended(&db) {
            return Ok(());
        }
        super::pve_special_sites_seasonal::tick_seasonal_event_sites_for_system_sync(
            sde.as_ref(),
            db.as_ref(),
            ctx.registry,
            ctx.handle,
            ctx.solar_system_id,
            ctx.now_unix_secs,
        );
        Ok(())
    }

    fn expire(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if !is_db_writer_uncontended(&db) {
            return Ok(());
        }
        super::pve_special_sites_seasonal::expire_seasonal_event_sites_for_system_sync(
            sde.as_ref(),
            db.as_ref(),
            ctx.registry,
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
        let registry = ctx.registry;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            super::mining_sites::seed_resource_sites_in_activation(
                &mut sink,
                sde.as_ref(),
                db.as_ref(),
                registry,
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
                ctx.registry,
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
                ctx.registry,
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
    systems: &SystemRegistry,
) {
    let sys_id = sink.solar_system_id();
    let now = sink.now_unix_secs();
    super::pve_exploration_seeding::rehydrate_exploration_sites_in_activation(
        sink,
        sde.as_ref(),
        db,
        systems,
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
                    registry,
                );
            });
        }
    }
}

struct ExplorationSitesContentProvider {
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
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
        let registry = ctx.registry;
        run_or_defer_seed(&self.deferred_seed_systems, &db, sys_id, || {
            let mut sink = ActivationBallSink::SeedCtx(ctx);
            seed_or_rehydrate_exploration_on_activation(&mut sink, &sde, &db, registry);
        });
        Ok(())
    }

    fn tick(&self, ctx: &SystemContentMaintenanceContext<'_>) -> Result<(), String> {
        let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if take_deferred_if_uncontended(&self.deferred_seed_systems, &db, ctx.solar_system_id) {
            let mut sink = ActivationBallSink::from_live_handle(ctx, &sde);
            seed_or_rehydrate_exploration_on_activation(&mut sink, &sde, &db, ctx.registry);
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
                ctx.registry,
                &self.mechanic_rng,
            );
        }
        Ok(())
    }
}

struct WormholeContentProvider {
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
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
            );
        }
        Ok(())
    }
}

fn map_deadspace_complex_rows(
    ctx: &ServerContext,
    session_sys: Option<u32>,
) -> Vec<Vec<eve_proto::PyRep>> {
    use eve_proto::PyRep;
    let mut rows: Vec<Vec<PyRep>> = super::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
        reg.sites_by_system
            .values()
            .flatten()
            .filter(|s| !s.cleared)
            .map(|s| {
                vec![
                    PyRep::Integer(i64::from(s.solar_system_id)),
                    PyRep::Integer(i64::from(s.dungeon_id)),
                    PyRep::Integer(i64::from(s.ded_rating.unwrap_or(1))),
                    PyRep::String(s.dungeon_name.clone()),
                ]
            })
            .collect()
    });
    if rows.is_empty() {
        if let Some(sys_id) = session_sys {
            let sec = ctx
                .sde
                .solar_systems
                .get(&sys_id)
                .map(|s| s.security_status)
                .unwrap_or(0.9);
            for (did, name, _, tier, _) in
                super::pve_exploration::anomaly_dungeons_for_system(&ctx.sde, sys_id, sec)
            {
                rows.push(vec![
                    PyRep::Integer(i64::from(sys_id)),
                    PyRep::Integer(i64::from(did)),
                    PyRep::Integer(i64::from(tier)),
                    PyRep::String(name.to_string()),
                ]);
            }
        }
    }
    rows
}

fn map_deadspace_agent_rows(ctx: &ServerContext, char_id: i64) -> Vec<Vec<eve_proto::PyRep>> {
    use eve_proto::PyRep;
    super::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
        reg.escalations_by_char
            .get(&char_id)
            .into_iter()
            .flatten()
            .map(|e| {
                vec![
                    PyRep::Integer(i64::from(e.destination_solar_system_id)),
                    PyRep::Integer(i64::from(e.expedition_dungeon_id)),
                    PyRep::Integer(i64::from(e.step_index.max(1))),
                    PyRep::String(e.expedition_name.clone()),
                ]
            })
            .collect()
    })
}

fn register_dynamic_cosmic_anomaly_instance(
    ctx: &ServerContext,
    sys_id: u32,
    dungeon_id: u32,
    now_unix: u64,
) -> (String, i64, String) {
    super::pve_exploration::with_pve_exploration_reg(ctx, |reg| {
        let seq = (reg.sites_by_system.get(&sys_id).map_or(0, Vec::len) + 1) as u32;
        let out_inst_id = 910_000_000 + i64::from(seq);
        let out_anom_id = format!("ANM-{sys_id}-{seq:03}");
        let out_name = format!("Dynamic Combat Anomaly #{seq}");
        let site = super::pve_exploration::PveSiteInstance {
            site_id: out_anom_id.clone(),
            dungeon_id,
            dungeon_name: out_name.clone(),
            solar_system_id: sys_id,
            site_category: "CombatAnomaly".into(),
            position: [175_000.0, 25_000.0, -40_000.0],
            signal_strength: 1.0,
            current_room: 1,
            total_rooms: 1,
            current_wave: 1,
            total_waves: 2,
            created_unix: now_unix,
            lifetime_seconds: 86_400,
            ..Default::default()
        };
        reg.sites_by_system.entry(sys_id).or_default().push(site);
        (out_anom_id, out_inst_id, out_name)
    })
}

fn find_active_dungeon_id_for_exit(
    ctx: &ServerContext,
    sys_id: u32,
    ship_pos: [f64; 3],
) -> Option<u32> {
    super::pve_dungeon_runtime::find_active_dungeon_id_at_position(ctx, sys_id, ship_pos).or_else(
        || {
            super::pve_exploration::with_pve_exploration_reg(ctx, |reg| {
                reg.sites_by_system.get(&sys_id).and_then(|sites| {
                    sites
                        .iter()
                        .find(|s| {
                            let dx = s.position[0] - ship_pos[0];
                            let dy = s.position[1] - ship_pos[1];
                            let dz = s.position[2] - ship_pos[2];
                            (dx * dx + dy * dy + dz * dz).sqrt() <= 150_000.0
                        })
                        .map(|s| s.dungeon_id)
                })
            })
        },
    )
}

fn security_mgr_active_sentry_gun_ball_ids(
    ctx: &ServerContext,
    sys_id: u32,
    type_id: u32,
) -> Vec<i64> {
    super::combat_crimewatch::extended_npcs_in_system(ctx, sys_id)
        .into_iter()
        .filter(|n| n.type_id == type_id)
        .map(|n| n.ball_id)
        .collect()
}

fn character_services_clear_upwell_timers_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    structure_ids: &[i64],
    now: u64,
) {
    let mut ext = super::station_structure::structure_upwell_ops::load_ext_state(snap);
    for &sid in structure_ids {
        if let Some(u) = ext.unanchoring_until_unix.get_mut(&sid) {
            if *u > now {
                *u = now;
            }
        }
        if let Some(life) = ext.lifecycle.get_mut(&sid) {
            if life.repair_until_unix.is_some_and(|t| t > now) {
                life.repair_until_unix = Some(now);
            }
        }
    }
    super::station_structure::structure_upwell_ops::save_ext_state(snap, &ext);
}

fn fast_checkout_metenox_hourly_materials(
    sde: &SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    efficiency: f64,
    now_unix: u64,
) -> Result<Vec<(eve_sde::TypeId, u64)>, eve_proto::BridgeRpcError> {
    super::mining_advanced::mining_compression::inspect_metenox_drill(
        sde,
        snap,
        structure_id,
        char_id,
        efficiency,
        now_unix,
    )
    .map(|info| info.hourly_materials)
}

fn account_handle_character_logoff_or_disconnect(ctx: &ServerContext, char_id: i64) {
    let _ = crate::sp6_lifecycle::handle_character_logoff_or_disconnect_sync(ctx, char_id);
}

fn seasons_tactical_break_gate_cloak<'a>(
    ctx: &'a ServerContext,
    handle: &'a SystemHandle,
    char_id: i64,
    ship_id: i64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(async move {
        let events = super::space_destiny::break_ship_protection(
            ctx,
            handle,
            char_id,
            ship_id,
            crate::system_actor::ProtectionBreakReason::SubwarpMovement,
        )
        .await;
        events.gate_cloak_broken
    })
}

fn dispatch_ensure_zarzakh_patrols_and_gate_guns<'a>(
    ctx: &'a ServerContext,
    solar_system_id: u32,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let _ = super::combat_crimewatch::combat_npc_ai::ensure_zarzakh_patrols_and_gate_guns(
            ctx,
            solar_system_id,
        )
        .await;
    })
}

/// Registers default PvE, Homefront, resource, exploration, and wormhole [`SystemContentProvider`]
/// hooks on `registry` in deterministic activation order (`#1542`). Safe to invoke idempotently.
pub(crate) fn register_default_pve_content_providers(
    registry: &SystemRegistry,
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    mechanic_rng: Arc<MechanicRng>,
) -> Result<(), SystemActivationError> {
    crate::combat::domain_hooks::register_default_world_sim_domain_hooks(&sde);
    #[cfg(any(test, feature = "testkit"))]
    crate::router::service_runtime_state::register_seed_mining_sites_test_hook(
        &db,
        |ctx, sys_id| Box::pin(super::mining_sites::seed_system_mining_sites_from_sde(ctx, sys_id)),
    );
    crate::services::operations_manager::register_operations_pve_hooks(
        &sde,
        crate::services::operations_manager::OperationsPveHooks {
            register_operation_dungeon_instance:
                super::pve_dungeon_runtime_rpc::register_sde_operation_dungeon_instance,
            validate_npe_start_or_entry: super::air_npe_nodegraph_pocket::validate_npe_start_or_entry,
            on_start_tutorial: super::air_npe_nodegraph_runner::on_start_tutorial,
            on_skip_air_npe: super::air_npe_nodegraph_runner::on_skip_air_npe,
            try_client_npe_event: super::air_npe_nodegraph_runner::try_client_npe_event,
            on_server_gameplay_event: super::air_npe_nodegraph_runner::on_server_gameplay_event,
        },
    );
    crate::services::map_service::register_map_world_sim_hooks(
        &sde,
        crate::services::map_service::MapWorldSimHooks {
            active_cyno_beacon_counts:
                super::inventory_fitting::fitting_cyno_portal::active_cyno_beacon_counts,
            is_cyno_inhibited: super::structure_acl_defense_rules::is_cyno_inhibited,
            deadspace_complex_rows: map_deadspace_complex_rows,
            deadspace_agent_rows: map_deadspace_agent_rows,
            collect_all_warzone_systems: super::sov_warzone_dynamic::collect_all_warzone_systems,
        },
    );
    crate::services::notify_emitters_space_dungeons::register_space_dungeon_pve_hooks(
        &sde,
        crate::services::notify_emitters_space_dungeons::SpaceDungeonPveHooks {
            register_dynamic_cosmic_anomaly: register_dynamic_cosmic_anomaly_instance,
            find_active_dungeon_id_for_exit: find_active_dungeon_id_for_exit,
            ewar_jamming_type: super::inventory_fitting::fitting_ewar_capital::ewar_jamming_type,
            remove_projected_remote_assistance:
                super::tactical_modules::remove_projected_remote_assistance,
        },
    );
    crate::services::security_mgr::register_security_mgr_world_sim_hooks(
        &sde,
        crate::services::security_mgr::SecurityMgrWorldSimHooks {
            update_system_security_status:
                super::combat_crimewatch::crimewatch_timers::update_system_security_status,
            active_sentry_gun_ball_ids: security_mgr_active_sentry_gun_ball_ids,
        },
    );
    crate::services::cluster_macho_misc_services::register_misc_waypoints_hooks(
        &sde,
        crate::services::cluster_macho_misc_services::MiscWaypointsWorldSimHooks {
            sync_waypoints_on_login: super::nav_warp_interdiction::sync_waypoints_on_login,
            sync_waypoints_from_char_settings:
                super::nav_warp_interdiction::sync_waypoints_from_char_settings,
        },
    );
    crate::services::notify_emitters_missing2::register_brain_effect_tuples_hook(
        &sde,
        crate::services::notify_emitters_missing2::BrainEffectTuplesHook {
            build_character_brain_effect_tuples:
                super::inventory_fitting::fitting_module_cycles::build_character_brain_effect_tuples,
        },
    );
    crate::services::lookup_svc::register_lookup_world_sim_hooks(
        &sde,
        crate::services::lookup_svc::LookupWorldSimHooks {
            is_in_space_structure_state:
                super::station_structure::structure_lifecycle::is_in_space_structure_state,
            evaluate_character_structure_access_in_snap:
                super::station_structure::structure_upwell_ops::evaluate_character_structure_access_in_snap,
        },
    );
    crate::services::client_login::register_client_login_world_sim_hooks(
        &sde,
        crate::services::client_login::ClientLoginWorldSimHooks {
            handle_get_my_dockable_structures:
                super::station_structure::structure_profiles_directory::handle_get_my_dockable_structures,
        },
    );
    crate::services::notify_emitters_character_services::register_character_services_world_sim_hooks(
        &sde,
        crate::services::notify_emitters_character_services::CharacterServicesWorldSimHooks {
            add_victory_points: super::fw_services::add_victory_points,
            clear_upwell_timers_in_snap: character_services_clear_upwell_timers_in_snap,
            sync_all_structures: |ctx| {
                let _ = super::station_structure::structure_lifecycle::sync_all_structures(ctx);
            },
            gm_set_structure_state:
                super::station_structure::structure_lifecycle::gm_set_structure_state,
            emit_crimewatch_timer_notifications:
                super::combat_crimewatch::crimewatch_timers::emit_crimewatch_timer_notifications,
        },
    );
    crate::services::lookup_svc::register_fast_checkout_mining_hooks(
        &sde,
        crate::services::lookup_svc::FastCheckoutMiningHooks {
            derive_moon_ores_from_sde: super::mining_advanced::derive_moon_ores_from_sde,
            metenox_drill_hourly_materials: fast_checkout_metenox_hourly_materials,
            evaluate_character_structure_access_in_snap:
                super::station_structure::structure_upwell_ops::evaluate_character_structure_access_in_snap,
            resolve_structure_moon_id: super::mining_advanced::resolve_structure_moon_id,
        },
    );
    crate::services::notify_emitters_seasons_tactical::register_seasons_tactical_world_sim_hooks(
        &sde,
        crate::services::notify_emitters_seasons_tactical::SeasonsTacticalWorldSimHooks {
            break_gate_cloak_protection: seasons_tactical_break_gate_cloak,
            extract_id_collection: super::combat_crimewatch::extract_id_collection,
            is_wear_only_non_singleton_crystal:
                super::inventory_fitting::fitting_ewar_capital::is_wear_only_non_singleton_crystal,
            set_modules_reload_until: super::inventory_fitting::set_modules_reload_until,
            emit_godma_charge_sublocation_prime:
                super::inventory_fitting::fitting_module_cycles::emit_godma_charge_sublocation_prime,
            emit_charge_sublocation_quantity_change:
                super::inventory_fitting::fitting_module_cycles::emit_charge_sublocation_quantity_change,
        },
    );
    crate::services::serverops_cluster::register_serverops_world_sim_hooks(
        &sde,
        crate::services::serverops_cluster::ServerOpsWorldSimHooks {
            evacuate_abyssal_pockets_for_downtime:
                super::pve_special_sites::evacuate_abyssal_pockets_for_downtime,
            cleanup_npc_wrecks_and_reset_missions_on_downtime:
                crate::sp6_lifecycle::cleanup_npc_wrecks_and_reset_missions_on_downtime,
            process_wormhole_sites_on_downtime:
                super::wormhole_pve_escalations::process_wormhole_sites_on_downtime,
            process_pending_fw_captures_on_downtime:
                super::fw_services::process_pending_fw_captures_on_downtime,
        },
    );
    crate::services::account_services::register_account_world_sim_hooks(
        &sde,
        crate::services::account_services::AccountWorldSimHooks {
            handle_character_logoff_or_disconnect: account_handle_character_logoff_or_disconnect,
        },
    );
    crate::services::jump_clone_names::register_jump_clone_world_sim_hooks(
        &sde,
        crate::services::jump_clone_names::JumpCloneWorldSimHooks {
            leave_space_in_snap: crate::sp6_lifecycle::leave_space_in_snap,
        },
    );
    crate::router::dispatch::register_dispatch_world_sim_hooks(
        &sde,
        crate::router::dispatch::DispatchWorldSimHooks {
            ensure_zarzakh_patrols_and_gate_guns: dispatch_ensure_zarzakh_patrols_and_gate_guns,
        },
    );
    crate::system_actor::register_system_actor_persistence_hooks(
        &sde,
        crate::system_actor::SystemActorPersistenceHooks {
            populate_persisted_space_objects_with_warps:
                crate::sp6_lifecycle::populate_persisted_space_objects_with_warps,
        },
    );
    let providers: [Arc<dyn SystemContentProvider>; 5] = [
        Arc::new(SpecialSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(ResourceSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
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
            mechanic_rng,
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(WormholeContentProvider {
            sde,
            db,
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
