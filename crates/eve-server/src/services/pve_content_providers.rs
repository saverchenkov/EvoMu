//! `pve_content_providers` — Lifecycle [`SystemContentProvider`] registrations for
//! special sites (incursions, Drifter hives, Triglavian minor victories, seasonal events)
//! and dynamic resource/mining sites (`#1542` Track 2a).

#![forbid(unsafe_code)]

use crate::rng::MechanicRng;
use crate::services::combat_crimewatch::CombatRuntimeState;
use crate::services::space_mining_harvest::PhasedAsteroidFieldState;
use crate::system_actor::{
    AsteroidState, SystemActivationError, SystemContentMaintenanceContext, SystemContentProvider,
    SystemContentProviderMetadata, SystemContentSeedContext, SystemHandle, SystemRegistry,
};
use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};
use eve_db::WorldRepository;
use eve_destiny::{Ball, CombatState, SlimItemMeta};
use eve_sde::{SdeRegistry, SolarSystemId};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub(crate) const PROVIDER_SPECIAL_SITES: &str = "pve_special_sites";
pub(crate) const PROVIDER_HOMEFRONT_SITES: &str = "pve_homefront_sites";
pub(crate) const PROVIDER_RESOURCE_SITES: &str = "resource_sites";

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
    pub(crate) fn from_live_handle(
        ctx: &'a SystemContentMaintenanceContext<'_>,
        sde: &'a Arc<SdeRegistry>,
    ) -> Self {
        let existing_balls = ctx.handle.view().balls.keys().copied().collect();
        Self::LiveHandle {
            solar_system_id: ctx.solar_system_id,
            registry: ctx.registry,
            handle: ctx.handle,
            sde,
            now_unix: ctx.now_unix_secs,
            existing_balls,
        }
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

    pub(crate) fn spawn_ball(&mut self, ball: Ball) {
        self.spawn_ball_with_combat(ball, CombatState::default());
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
    phased_fields: Arc<RankedRwLock<HashMap<u32, PhasedAsteroidFieldState>, RANK_LEAF>>,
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
                &*self.phased_fields,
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
                &*self.phased_fields,
            );
        }
        if !is_db_writer_uncontended(&db) {
            return Ok(());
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
        let db = ctx.db.cloned().unwrap_or_else(|| Arc::clone(&self.db));
        if take_deferred_if_uncontended(&self.deferred_seed_systems, &db, ctx.solar_system_id) {
            let sde = ctx.sde.cloned().unwrap_or_else(|| Arc::clone(&self.sde));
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

/// Registers default PvE, Homefront, and resource [`SystemContentProvider`] hooks on
/// `registry` in deterministic activation order (`#1542`). Safe to invoke idempotently.
pub(crate) fn register_default_pve_content_providers(
    registry: &SystemRegistry,
    sde: Arc<SdeRegistry>,
    db: Arc<WorldRepository>,
    combat_ephemeral: Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
    mechanic_rng: Arc<MechanicRng>,
    phased_fields: Arc<RankedRwLock<HashMap<u32, PhasedAsteroidFieldState>, RANK_LEAF>>,
) -> Result<(), SystemActivationError> {
    let providers: [Arc<dyn SystemContentProvider>; 3] = [
        Arc::new(SpecialSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
            combat_ephemeral: Arc::clone(&combat_ephemeral),
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(HomefrontSitesContentProvider {
            sde: Arc::clone(&sde),
            db: Arc::clone(&db),
            deferred_seed_systems: Mutex::new(HashSet::new()),
        }),
        Arc::new(ResourceSitesContentProvider {
            sde,
            db,
            combat_ephemeral,
            mechanic_rng,
            phased_fields,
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
mod tests;
