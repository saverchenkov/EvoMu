//! Per-service context authorization checks and transition invalidation for bound object monikers.

use crate::router::context::{BoundObjectEntry, ServerContext};
use eve_machonet::SessionState;

fn is_direct_location_or_ship(session: &SessionState, object_id: i64) -> bool {
    session.ship_id == Some(object_id)
        || session.station_id == Some(object_id)
        || session.structure_id == Some(object_id)
        || session.solar_system_id.map(i64::from) == Some(object_id)
}

/// Checks whether a session's `dogmaIM` moniker may also bind a station, Upwell structure,
/// or character home station in the current solar system.
pub(crate) fn is_dogma_station_or_structure_accessible(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    ctx.sde
        .stations
        .get(&object_id)
        .is_some_and(|st| Some(st.solar_system_id) == session.solar_system_id)
        || ctx.db.with_snapshot(|snap| {
            snap.structures
                .get(&object_id)
                .is_some_and(|st| Some(st.solar_system_id) == session.solar_system_id)
                || snap
                    .characters
                    .get(&char_id)
                    .is_some_and(|c| c.home_station_id == object_id)
        })
}

/// Single authoritative fleet-membership accessor (`AUTHZ-52`).
///
/// Strictly requires membership in a live `FleetRecord` in `snap.fleets` (`members` or
/// `member_details`) with zero fallback to stale `session.fleet_id` or `char.fleet_id` hints.
pub(crate) fn character_fleet_id_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) -> Option<i64> {
    if char_id <= 0 {
        return None;
    }
    snap.fleets
        .values()
        .find(|fl| fl.members.contains(&char_id) || fl.member_details.contains_key(&char_id))
        .map(|fl| fl.fleet_id)
}

/// Returns `true` iff `char_a` and `char_b` belong to the same live fleet (`AUTHZ-52`).
pub(crate) fn are_characters_in_same_fleet_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    char_a: i64,
    char_b: i64,
) -> bool {
    if char_a <= 0 || char_b <= 0 {
        return false;
    }
    if char_a == char_b {
        return character_fleet_id_in_snap(snap, char_a).is_some();
    }
    let Some(fid_a) = character_fleet_id_in_snap(snap, char_a) else {
        return false;
    };
    character_fleet_id_in_snap(snap, char_b) == Some(fid_a)
}

/// Authoritative per-service descriptor driving bind, verify, and transition invalidation for all
/// `36` bindable services (`AUTHZ-55`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BindableService {
    PopulationCap,
    Beyonce,
    ScanMgr,
    Entity,
    Ship,
    DogmaIm,
    Invbroker,
    Station,
    StationSvc,
    CorpStationMgr,
    RepairSvc,
    ReprocessingSvc,
    InsuranceSvc,
    SkillMgr2,
    CharMgr,
    JumpCloneSvc,
    Crimewatch,
    // rpc-lint: allow internal bound object alias for invbroker
    I2,
    CorpRegistry,
    Corpmgr,
    OfficeManager,
    AllianceRegistry,
    FleetObjectHandler,
    PlanetMgr,
    PlanetOrbitalRegistryBroker,
    Structure,
    PosMgr,
    Trademgr,
    WarRegistry,
    WarStatisticMgr,
    DevIndexManager,
    Voucher,
    ContractProxy,
    Keeper,
    AgentMgr,
    TourneyMgr,
}

impl BindableService {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 36] = [
        Self::PopulationCap,
        Self::Beyonce,
        Self::ScanMgr,
        Self::Entity,
        Self::Ship,
        Self::DogmaIm,
        Self::Invbroker,
        Self::Station,
        Self::StationSvc,
        Self::CorpStationMgr,
        Self::RepairSvc,
        Self::ReprocessingSvc,
        Self::InsuranceSvc,
        Self::SkillMgr2,
        Self::CharMgr,
        Self::JumpCloneSvc,
        Self::Crimewatch,
        Self::I2,
        Self::CorpRegistry,
        Self::Corpmgr,
        Self::OfficeManager,
        Self::AllianceRegistry,
        Self::FleetObjectHandler,
        Self::PlanetMgr,
        Self::PlanetOrbitalRegistryBroker,
        Self::Structure,
        Self::PosMgr,
        Self::Trademgr,
        Self::WarRegistry,
        Self::WarStatisticMgr,
        Self::DevIndexManager,
        Self::Voucher,
        Self::ContractProxy,
        Self::Keeper,
        Self::AgentMgr,
        Self::TourneyMgr,
    ];

    pub(crate) fn from_name(service: &str) -> Option<Self> {
        match service {
            "populationCap" => Some(Self::PopulationCap),
            "beyonce" => Some(Self::Beyonce),
            "scanMgr" => Some(Self::ScanMgr),
            "entity" => Some(Self::Entity),
            "ship" => Some(Self::Ship),
            "dogmaIM" => Some(Self::DogmaIm),
            "invbroker" => Some(Self::Invbroker),
            "station" => Some(Self::Station),
            "stationSvc" => Some(Self::StationSvc),
            "corpStationMgr" => Some(Self::CorpStationMgr),
            "repairSvc" => Some(Self::RepairSvc),
            "reprocessingSvc" => Some(Self::ReprocessingSvc),
            "insuranceSvc" => Some(Self::InsuranceSvc),
            "skillMgr2" => Some(Self::SkillMgr2),
            "charMgr" => Some(Self::CharMgr),
            "jumpCloneSvc" => Some(Self::JumpCloneSvc),
            "crimewatch" => Some(Self::Crimewatch),
            // rpc-lint: allow internal bound object alias for invbroker
            "i2" => Some(Self::I2),
            "corpRegistry" => Some(Self::CorpRegistry),
            "corpmgr" => Some(Self::Corpmgr),
            "officeManager" => Some(Self::OfficeManager),
            "allianceRegistry" => Some(Self::AllianceRegistry),
            "fleetObjectHandler" => Some(Self::FleetObjectHandler),
            "planetMgr" => Some(Self::PlanetMgr),
            "planetOrbitalRegistryBroker" => Some(Self::PlanetOrbitalRegistryBroker),
            "structure" => Some(Self::Structure),
            "posMgr" => Some(Self::PosMgr),
            "trademgr" => Some(Self::Trademgr),
            "warRegistry" => Some(Self::WarRegistry),
            "warStatisticMgr" => Some(Self::WarStatisticMgr),
            "devIndexManager" => Some(Self::DevIndexManager),
            "voucher" => Some(Self::Voucher),
            "contractProxy" => Some(Self::ContractProxy),
            "keeper" => Some(Self::Keeper),
            "agentMgr" => Some(Self::AgentMgr),
            "tourneyMgr" => Some(Self::TourneyMgr),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::PopulationCap => "populationCap",
            Self::Beyonce => "beyonce",
            Self::ScanMgr => "scanMgr",
            Self::Entity => "entity",
            Self::Ship => "ship",
            Self::DogmaIm => "dogmaIM",
            Self::Invbroker => "invbroker",
            Self::Station => "station",
            Self::StationSvc => "stationSvc",
            Self::CorpStationMgr => "corpStationMgr",
            Self::RepairSvc => "repairSvc",
            Self::ReprocessingSvc => "reprocessingSvc",
            Self::InsuranceSvc => "insuranceSvc",
            Self::SkillMgr2 => "skillMgr2",
            Self::CharMgr => "charMgr",
            Self::JumpCloneSvc => "jumpCloneSvc",
            Self::Crimewatch => "crimewatch",
            // rpc-lint: allow internal bound object alias for invbroker
            Self::I2 => "i2",
            Self::CorpRegistry => "corpRegistry",
            Self::Corpmgr => "corpmgr",
            Self::OfficeManager => "officeManager",
            Self::AllianceRegistry => "allianceRegistry",
            Self::FleetObjectHandler => "fleetObjectHandler",
            Self::PlanetMgr => "planetMgr",
            Self::PlanetOrbitalRegistryBroker => "planetOrbitalRegistryBroker",
            Self::Structure => "structure",
            Self::PosMgr => "posMgr",
            Self::Trademgr => "trademgr",
            Self::WarRegistry => "warRegistry",
            Self::WarStatisticMgr => "warStatisticMgr",
            Self::DevIndexManager => "devIndexManager",
            Self::Voucher => "voucher",
            Self::ContractProxy => "contractProxy",
            Self::Keeper => "keeper",
            Self::AgentMgr => "agentMgr",
            Self::TourneyMgr => "tourneyMgr",
        }
    }

    /// Evaluates bind/verify authorization for `self` using the exact same rules for both bind and
    /// subsequent bound-call verification (`AUTHZ-46`, `AUTHZ-47`, `AUTHZ-55`).
    fn authorize(
        self,
        ctx: &ServerContext,
        session: &SessionState,
        char_id: i64,
        object_id: i64,
        is_simulated_stub: bool,
        enforce_session_char_match: bool,
    ) -> bool {
        if object_id < 0 {
            return false;
        }
        match self {
            Self::PopulationCap => object_id == char_id,
            Self::Beyonce | Self::ScanMgr | Self::Entity => {
                session.solar_system_id.map(i64::from) == Some(object_id)
            }
            Self::Ship => is_direct_location_or_ship(session, object_id),
            Self::DogmaIm => {
                is_direct_location_or_ship(session, object_id)
                    || ((!enforce_session_char_match || Some(char_id) == session.character_id)
                        && is_dogma_station_or_structure_accessible(ctx, session, char_id, object_id))
            }
            Self::Invbroker => {
                if enforce_session_char_match && Some(char_id) != session.character_id {
                    return false;
                }
                if is_simulated_stub {
                    object_id > 0
                        && crate::router::binding::binding_helpers::is_live_simulated_ship_stub_for_session(
                            ctx, session, char_id, object_id,
                        )
                } else {
                    authorize_invbroker_binding(ctx, session, char_id, object_id)
                }
            }
            Self::Station
            | Self::StationSvc
            | Self::CorpStationMgr
            | Self::RepairSvc
            | Self::ReprocessingSvc
            | Self::InsuranceSvc => {
                session.station_id == Some(object_id) || session.structure_id == Some(object_id)
            }
            Self::SkillMgr2 | Self::CharMgr | Self::JumpCloneSvc => {
                Some(object_id) == session.character_id
                    || session.solar_system_id.map(i64::from) == Some(object_id)
                    || session.station_id == Some(object_id)
                    || session.structure_id == Some(object_id)
                    || object_id == 0
            }
            Self::Crimewatch => is_authorized_crimewatch_target(ctx, session, object_id),
            Self::I2 => session.has_gm_role() && object_id > 0,
            Self::CorpRegistry | Self::Corpmgr => {
                object_id > 0
                    && (session.corporation_id == Some(object_id)
                        || session.station_id == Some(object_id)
                        || session.structure_id == Some(object_id))
            }
            Self::OfficeManager => {
                authorize_office_manager_binding(ctx, session, char_id, object_id)
            }
            Self::AllianceRegistry => object_id > 0 && session.alliance_id == Some(object_id),
            Self::FleetObjectHandler => {
                object_id > 0
                    && ctx.db.with_snapshot(|snap| {
                        character_fleet_id_in_snap(snap, char_id) == Some(object_id)
                    })
            }
            Self::PlanetMgr => authorize_planet_binding(ctx, session, char_id, object_id),
            Self::PlanetOrbitalRegistryBroker => {
                is_solar_system_id(ctx, object_id)
                    && session.solar_system_id.map(i64::from) == Some(object_id)
            }
            Self::Structure => authorize_structure_binding(ctx, session, object_id),
            Self::PosMgr => authorize_pos_binding(ctx, session, object_id),
            Self::Trademgr => authorize_trade_binding(ctx, session, object_id),
            // `warRegistry` serves public read-only `GetWars` lookups for any
            // valid corp or alliance ID (for example during `war_cso.OnSessionChanged`
            // right after `facWarMgr.JoinFactionAsCharacter` updates `corpid`),
            // while mutating war actions check membership/roles inside the service.
            Self::WarRegistry => {
                object_id > 0
                    && (session.corporation_id == Some(object_id)
                        || session.alliance_id == Some(object_id)
                        || ctx.sde.npc_corporations.contains_key(&object_id)
                        || ctx.db.with_snapshot(|snap| {
                            snap.corporations.contains_key(&object_id)
                                || snap.alliances.contains_key(&object_id)
                        }))
            }
            Self::WarStatisticMgr => authorize_war_stat_binding(ctx, session, char_id, object_id),
            Self::DevIndexManager => {
                object_id > 0
                    && (session.solar_system_id.map(i64::from) == Some(object_id)
                        || session.constellation_id.map(i64::from) == Some(object_id)
                        || session.region_id.map(i64::from) == Some(object_id))
            }
            Self::Voucher => {
                object_id > 0 && (object_id == char_id || session.corporation_id == Some(object_id))
            }
            Self::ContractProxy => {
                object_id > 0
                    && (object_id == char_id
                        || session.corporation_id == Some(object_id)
                        || session.station_id == Some(object_id)
                        || session.structure_id == Some(object_id)
                        || session.solar_system_id.map(i64::from) == Some(object_id))
            }
            Self::Keeper => authorize_keeper_binding(ctx, session, object_id),
            Self::AgentMgr => authorize_agent_binding(ctx, object_id),
            Self::TourneyMgr => authorize_tourney_binding(ctx, session, char_id, object_id),
        }
    }

    /// Evaluates whether a bound entry for `self` must be invalidated by a session transition.
    /// Exhaustively covers all `36` [`BindableService`] variants with zero wildcard fallback (`AUTHZ-55`).
    #[allow(clippy::too_many_arguments)]
    fn should_invalidate(
        self,
        ctx: &ServerContext,
        tctx: &TransitionSnapshotContext,
        entry: &BoundObjectEntry,
        system_id: u32,
        active_dock_id: Option<i64>,
        reason: &str,
    ) -> bool {
        let char_id = entry.character_id;
        let oid = entry.object_id;
        let is_space_jump =
            crate::router::binding_transition_policy::is_space_jump_transition_reason(reason);
        let is_docked = active_dock_id.is_some()
            || matches!(
                reason,
                "dock" | "podding" | "clone_jump" | "turbo_dock" | "self_destruct_clone"
            );
        let is_corp_change = reason == "corp_change";
        let is_fleet_change = reason == "fleet_change";
        let is_ship_change = matches!(reason, "board_or_eject" | "ship_loss" | "clone_swap");

        match self {
            Self::Invbroker => {
                let regular_inv_in_ctx = tctx.inv_in_ctx
                    || (!entry.is_simulated_stub
                        && crate::router::binding::binding_helpers::resolve_missing_dynamic_ship_stub_type_id(
                            ctx, char_id, oid,
                        )
                        .is_some());
                crate::router::binding_transition_policy::should_invalidate_invbroker_bound_object(
                    ctx,
                    entry,
                    system_id,
                    active_dock_id,
                    reason,
                    regular_inv_in_ctx,
                )
            }
            // Character-lifetime or GM/static services: never invalidated by scene/corp/fleet/ship transitions.
            Self::PopulationCap => oid != char_id,
            Self::I2 => oid <= 0,
            Self::AgentMgr => !authorize_agent_binding(ctx, oid),
            Self::TourneyMgr => !tctx.tourney_target_exists,
            // Location-or-character services: keep `char_id` / `0`, drop stale station/system bindings on scene transition.
            Self::SkillMgr2 | Self::CharMgr | Self::JumpCloneSvc => {
                if is_corp_change || is_fleet_change || is_ship_change {
                    false
                } else {
                    oid != char_id
                        && oid != 0
                        && active_dock_id != Some(oid)
                        && oid != i64::from(system_id)
                }
            }
            Self::Beyonce | Self::ScanMgr | Self::Entity => {
                if is_corp_change || is_fleet_change {
                    false
                } else if is_ship_change {
                    oid != i64::from(system_id)
                } else {
                    is_docked || is_space_jump || oid != i64::from(system_id)
                }
            }
            Self::PlanetOrbitalRegistryBroker => {
                if is_corp_change || is_fleet_change || is_ship_change {
                    false
                } else {
                    is_space_jump || oid != i64::from(system_id)
                }
            }
            Self::PlanetMgr => {
                if is_corp_change || is_fleet_change || is_ship_change {
                    false
                } else {
                    !tctx.planet_in_ctx
                }
            }
            Self::Keeper | Self::DevIndexManager => {
                if is_corp_change || is_fleet_change || is_ship_change {
                    false
                } else if eve_sde::classification::is_solar_system_id_range(oid) {
                    is_docked || is_space_jump || oid != i64::from(system_id)
                } else {
                    false
                }
            }
            Self::PosMgr => {
                if is_fleet_change || is_ship_change {
                    false
                } else if is_corp_change {
                    tctx.oid_is_structure && !tctx.struct_in_ctx
                } else if eve_sde::classification::is_solar_system_id_range(oid) {
                    is_docked || is_space_jump || oid != i64::from(system_id)
                } else {
                    false
                }
            }
            Self::Crimewatch => {
                if is_corp_change || is_fleet_change || is_ship_change || oid == char_id || oid == 0
                {
                    false
                } else if is_docked && active_dock_id == Some(oid) {
                    false
                } else {
                    is_space_jump || oid != i64::from(system_id)
                }
            }
            Self::Station
            | Self::StationSvc
            | Self::CorpStationMgr
            | Self::RepairSvc
            | Self::ReprocessingSvc
            | Self::InsuranceSvc => {
                if is_corp_change || is_fleet_change {
                    false
                } else {
                    active_dock_id != Some(oid)
                }
            }
            Self::OfficeManager => {
                if is_fleet_change {
                    false
                } else if is_corp_change {
                    tctx.corp_id
                        .is_some_and(|cid| oid != cid && active_dock_id != Some(oid))
                } else {
                    active_dock_id != Some(oid) && tctx.corp_id != Some(oid)
                }
            }
            Self::Structure => {
                if is_fleet_change {
                    false
                } else if is_corp_change {
                    tctx.oid_is_structure && !tctx.struct_in_ctx
                } else {
                    !tctx.struct_in_ctx
                }
            }
            Self::Ship | Self::DogmaIm => {
                if is_corp_change || is_fleet_change {
                    false
                } else {
                    tctx.ship_id.is_some_and(|sid| oid != sid)
                        && active_dock_id != Some(oid)
                        && oid != i64::from(system_id)
                }
            }
            Self::CorpRegistry | Self::Corpmgr => {
                if is_fleet_change || is_ship_change {
                    false
                } else {
                    tctx.corp_id.is_some_and(|cid| oid != cid)
                }
            }
            Self::AllianceRegistry => {
                if is_fleet_change || is_ship_change {
                    false
                } else if is_corp_change {
                    tctx.alliance_id != Some(oid)
                } else {
                    tctx.corp_id.is_some() && tctx.alliance_id != Some(oid)
                }
            }
            Self::FleetObjectHandler => {
                if is_corp_change || is_ship_change {
                    false
                } else if is_fleet_change {
                    tctx.fleet_id != Some(oid)
                } else {
                    tctx.corp_id.is_some() && tctx.fleet_id != Some(oid)
                }
            }
            Self::WarRegistry => {
                if is_fleet_change || is_ship_change {
                    false
                } else {
                    tctx.corp_id
                        .is_some_and(|cid| oid != cid && tctx.alliance_id != Some(oid))
                }
            }
            Self::WarStatisticMgr => {
                if is_corp_change {
                    !tctx.war_participant_in_ctx
                } else {
                    false
                }
            }
            Self::Voucher => {
                if is_corp_change {
                    tctx.corp_id.is_some_and(|cid| oid != cid && oid != char_id)
                } else {
                    false
                }
            }
            Self::ContractProxy => {
                if is_fleet_change || is_ship_change {
                    false
                } else if is_corp_change {
                    tctx.corp_id.is_some_and(|cid| {
                        oid != cid
                            && oid != char_id
                            && active_dock_id != Some(oid)
                            && oid != i64::from(system_id)
                    })
                } else {
                    oid != char_id
                        && tctx.corp_id != Some(oid)
                        && active_dock_id != Some(oid)
                        && oid != i64::from(system_id)
                }
            }
            Self::Trademgr => {
                if is_fleet_change || is_ship_change {
                    false
                } else if is_corp_change {
                    tctx.oid_is_structure && !tctx.struct_in_ctx && !tctx.trade_active_participant
                } else {
                    !tctx.trade_in_ctx
                }
            }
        }
    }
}

/// All `36` service names handled by [`BindableService`] / [`authorize_service_binding`].
pub const BINDABLE_SERVICES: &[&str] = &[
    "populationCap",
    "beyonce",
    "scanMgr",
    "entity",
    "ship",
    "dogmaIM",
    "invbroker",
    "station",
    "stationSvc",
    "corpStationMgr",
    "repairSvc",
    "reprocessingSvc",
    "insuranceSvc",
    "skillMgr2",
    "charMgr",
    "jumpCloneSvc",
    "crimewatch",
    "i2", // rpc-lint: allow internal bound object alias for invbroker
    "corpRegistry",
    "corpmgr",
    "officeManager",
    "allianceRegistry",
    "fleetObjectHandler",
    "planetMgr",
    "planetOrbitalRegistryBroker",
    "structure",
    "posMgr",
    "trademgr",
    "warRegistry",
    "warStatisticMgr",
    "devIndexManager",
    "voucher",
    "contractProxy",
    "keeper",
    "agentMgr",
    "tourneyMgr",
];

struct TransitionSnapshotContext {
    ship_id: Option<i64>,
    corp_id: Option<i64>,
    alliance_id: Option<i64>,
    fleet_id: Option<i64>,
    oid_is_structure: bool,
    struct_in_ctx: bool,
    inv_in_ctx: bool,
    planet_in_ctx: bool,
    war_participant_in_ctx: bool,
    trade_active_participant: bool,
    trade_in_ctx: bool,
    tourney_target_exists: bool,
}

/// Verifies whether `session` (with active character `char_id`) is authorized
/// to bind `service` to `object_id`.
pub(super) fn authorize_service_binding(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    service: &str,
    object_id: i64,
) -> bool {
    BindableService::from_name(service)
        .is_some_and(|svc| svc.authorize(ctx, session, char_id, object_id, false, false))
}

/// Verifies whether a previously bound object entry remains valid in `session`.
pub(super) fn verify_service_binding_context(
    ctx: &ServerContext,
    session: &SessionState,
    entry: &BoundObjectEntry,
) -> bool {
    BindableService::from_name(entry.service.as_str()).is_some_and(|svc| {
        svc.authorize(
            ctx,
            session,
            entry.character_id,
            entry.object_id,
            entry.is_simulated_stub,
            true,
        )
    })
}

/// Returns `true` when `entry` belongs to `char_id` and is invalidated by a session transition.
pub(super) fn should_invalidate_bound_object(
    ctx: &ServerContext,
    entry: &BoundObjectEntry,
    system_id: u32,
    active_dock_id: Option<i64>,
    reason: &str,
) -> bool {
    if crate::router::binding_transition_policy::is_non_invalidating_transition_reason(reason) {
        return false;
    }
    let Some(svc) = BindableService::from_name(entry.service.as_str()) else {
        return true;
    };
    let char_id = entry.character_id;
    let oid = entry.object_id;
    let now_unix = ctx.now_unix();
    let trade_active_participant = if svc == BindableService::Trademgr {
        let tmp_sess = SessionState {
            character_id: Some(char_id),
            ..Default::default()
        };
        crate::router::binding::binding_helpers::is_active_trade_participant(ctx, &tmp_sess, oid)
    } else {
        false
    };
    let tctx = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id);
        let ship_id = ch.map(|c| c.active_ship_id).filter(|&id| id > 0);
        let corp_id = ch.map(|c| c.corporation_id).filter(|&id| id > 0);
        let alliance_id = ch.and_then(|c| c.alliance_id);
        let fleet_id = character_fleet_id_in_snap(snap, char_id);
        let dock_is_structure =
            active_dock_id.is_some_and(|did| snap.structures.contains_key(&did));
        let oid_is_structure = snap.structures.contains_key(&oid);
        let struct_in_ctx = active_dock_id == Some(oid)
            || snap
                .structures
                .get(&oid)
                .is_some_and(|st| st.solar_system_id == system_id || Some(st.owner_corp_id) == corp_id);
        let station_id = active_dock_id.filter(|_| !dock_is_structure);
        let structure_id = active_dock_id.filter(|_| dock_is_structure);
        let station_in_sys = ctx
            .sde
            .stations
            .get(&oid)
            .is_some_and(|st| st.solar_system_id == system_id);
        let inv_in_ctx = oid == char_id
            || ship_id == Some(oid)
            || active_dock_id == Some(oid)
            || ((active_dock_id.is_none() || dock_is_structure) && oid == i64::from(system_id))
            || station_in_sys
            || snap
                .structures
                .get(&oid)
                .is_some_and(|st| st.solar_system_id == system_id)
            || snap.items.get(&oid).is_some_and(|it| {
                station_id == Some(it.location_id)
                    || structure_id == Some(it.location_id)
                    || ship_id == Some(it.location_id)
                    || (active_dock_id.is_none() && it.location_id == i64::from(system_id))
            });
        let planet_in_ctx = snap.planetary_colonies.contains_key(&(char_id, oid))
            || ctx
                .sde
                .solar_systems
                .get(&system_id)
                .is_some_and(|sys| sys.planet_ids.contains(&oid));
        let war_participant_in_ctx = snap.wars.contains_key(&oid)
            && (alliance_id.filter(|&a| a > 0).is_some_and(|aid| {
                crate::router::binding::binding_helpers::is_war_participant(
                    snap, oid, 0, Some(aid), now_unix,
                )
            }) || corp_id.is_some_and(|cid| {
                crate::router::binding::binding_helpers::is_war_participant(
                    snap, oid, cid, None, now_unix,
                )
            }));
        let is_region = u32::try_from(oid)
            .ok()
            .is_some_and(|rid| ctx.sde.regions.contains_key(&rid));
        let trade_in_ctx = trade_active_participant
            || active_dock_id == Some(oid)
            || oid == i64::from(system_id)
            || is_region
            || station_in_sys
            || struct_in_ctx;
        let tourney_target_exists = snap.tourney_state.matches.contains_key(&oid)
            || snap.tourney_state.tournaments.contains_key(&oid)
            || snap.tourney_state.arena_systems.contains_key(&oid);
        TransitionSnapshotContext {
            ship_id,
            corp_id,
            alliance_id,
            fleet_id,
            oid_is_structure,
            struct_in_ctx,
            inv_in_ctx,
            planet_in_ctx,
            war_participant_in_ctx,
            trade_active_participant,
            trade_in_ctx,
            tourney_target_exists,
        }
    });
    svc.should_invalidate(ctx, &tctx, entry, system_id, active_dock_id, reason)
}

fn fold_role_bits(bits: &[u64; 7]) -> u64 {
    bits.iter().copied().fold(0u64, |acc, bit| acc | bit)
}

/// Checks whether `role_mask` holds Director or any corporate hangar/office/deliveries role
/// (used only for the top-level corp office root item `type_id == TYPE_CORP_OFFICE`).
pub(crate) fn has_corp_hangar_or_director_role(role_mask: u64) -> bool {
    let hangar_mask = fold_role_bits(&eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE)
        | fold_role_bits(&eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY)
        | fold_role_bits(&eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE);
    let deliveries_and_office_mask = eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_TAKE
        | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_QUERY
        | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE
        | eve_db::corp_roles::ROLE_STATION_MANAGER
        | eve_db::corp_roles::ROLE_FACTORY_MANAGER
        | eve_db::corp_roles::ROLE_TRADER;
    eve_db::corp_roles::has_role(role_mask, eve_db::corp_roles::ROLE_DIRECTOR)
        || (role_mask & (hangar_mask | deliveries_and_office_mask)) != 0
}

/// Per-division corporate inventory role check for a specific inventory flag (`AUTHZ-48`).
pub(crate) fn has_corp_role_for_flag(role_mask: u64, flag: eve_db::InventoryFlag) -> bool {
    if eve_db::corp_roles::has_role(role_mask, eve_db::corp_roles::ROLE_DIRECTOR) {
        return true;
    }
    if let Some(div_idx) = eve_db::corp_division_from_flag_id(flag as i64) {
        let div_mask = eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[div_idx]
            | eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[div_idx]
            | eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[div_idx];
        return (role_mask & div_mask) != 0;
    }
    match flag {
        eve_db::InventoryFlag::CorpDeliveries
        | eve_db::InventoryFlag::Deliveries
        | eve_db::InventoryFlag::CapsuleerDeliveries => {
            let mask = eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_QUERY
                | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_TAKE
                | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE
                | eve_db::corp_roles::ROLE_TRADER
                | eve_db::corp_roles::ROLE_FACTORY_MANAGER;
            (role_mask & mask) != 0
        }
        eve_db::InventoryFlag::Hangar => {
            let div0_mask = eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[0]
                | eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[0]
                | eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[0]
                | eve_db::corp_roles::ROLE_STATION_MANAGER;
            (role_mask & div0_mask) != 0
        }
        _ => (role_mask & eve_db::corp_roles::ROLE_STATION_MANAGER) != 0,
    }
}

fn is_corp_division_or_deliveries_flag(flag: eve_db::InventoryFlag) -> bool {
    eve_db::corp_division_from_flag_id(flag as i64).is_some()
        || matches!(
            flag,
            eve_db::InventoryFlag::CorpDeliveries
                | eve_db::InventoryFlag::Deliveries
                | eve_db::InventoryFlag::CapsuleerDeliveries
        )
}

/// Authorizes `char_id` (in corporation `corp_id`) to bind/open corp-owned inventory item `it`
/// strictly against `it`'s enclosing division flag and root station/structure location (`AUTHZ-48`).
pub(crate) fn has_corp_role_for_inventory_item_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    it: &eve_db::InventoryItemRecord,
    docked: Option<i64>,
    now_unix: u64,
) -> bool {
    if corp_id <= 0 {
        return false;
    }
    let mut enclosing_flag = is_corp_division_or_deliveries_flag(it.flag).then_some(it.flag);
    let mut cur_loc = it.location_id;
    let mut visited = [0i64; 8];
    for idx in 0..visited.len() {
        if cur_loc <= 0
            || ctx.sde.stations.contains_key(&cur_loc)
            || snap.structures.contains_key(&cur_loc)
            || u32::try_from(cur_loc).is_ok_and(|sid| ctx.sde.solar_systems.contains_key(&sid))
        {
            break;
        }
        if visited[..idx].contains(&cur_loc) {
            break;
        }
        visited[idx] = cur_loc;
        let Some(parent) = snap.items.get(&cur_loc) else {
            break;
        };
        if parent.type_id == crate::router::binding::binding_helpers::TYPE_CORP_OFFICE {
            // Stop at corp offices (type_id 27) after advancing to the station/structure so an
            // office item's own flag (e.g. CorpSAG1/CorpHangar) never overrides a nested child
            // container's CorpSAG2..=CorpSAG7 division flag (R2-02).
            if parent.location_id > 0 && parent.location_id != cur_loc {
                cur_loc = parent.location_id;
            }
            break;
        }
        if is_corp_division_or_deliveries_flag(parent.flag) {
            enclosing_flag = Some(parent.flag);
        }
        if parent.location_id <= 0 || parent.location_id == cur_loc {
            break;
        }
        cur_loc = parent.location_id;
    }
    let role_loc = if cur_loc > 0
        && (ctx.sde.stations.contains_key(&cur_loc) || snap.structures.contains_key(&cur_loc))
    {
        Some(cur_loc)
    } else {
        docked.or((it.location_id > 0).then_some(it.location_id))
    };
    let actor = eve_db::CorpActor::resolve_for_corp(
        snap,
        &ctx.sde,
        corp_id,
        char_id,
        role_loc,
        now_unix,
    );
    if !actor.is_player_corp_member() {
        return false;
    }
    let (is_ceo, role_mask) = (actor.is_ceo, actor.effective_roles);
    if is_ceo || eve_db::corp_roles::has_role(role_mask, eve_db::corp_roles::ROLE_DIRECTOR) {
        return true;
    }
    if it.type_id == crate::router::binding::binding_helpers::TYPE_CORP_OFFICE {
        return has_corp_hangar_or_director_role(role_mask);
    }
    has_corp_role_for_flag(role_mask, enclosing_flag.unwrap_or(it.flag))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn is_item_chain_in_reach(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    it: &eve_db::InventoryItemRecord,
    docked: Option<i64>,
    hangar_loc_id: i64,
    now_unix: u64,
) -> bool {
    let mut cur_loc = it.location_id;
    let mut visited = [0i64; 8];
    for idx in 0..visited.len() {
        if cur_loc == hangar_loc_id || Some(cur_loc) == session.ship_id {
            return true;
        }
        if visited[..idx].contains(&cur_loc) {
            return false;
        }
        visited[idx] = cur_loc;
        let Some(parent) = snap.items.get(&cur_loc) else {
            return false;
        };
        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .filter(|&c| c > 0);
        let parent_ok = session.has_gm_role()
            || parent.owner_id == char_id
            || caller_corp.is_some_and(|cid| {
                cid == parent.owner_id
                    && (parent.type_id
                        == crate::router::binding::binding_helpers::TYPE_CORP_OFFICE
                        || has_corp_role_for_inventory_item_in_snap(
                            ctx, snap, cid, char_id, parent, docked, now_unix,
                        ))
            });
        if !parent_ok {
            return false;
        }
        cur_loc = parent.location_id;
    }
    cur_loc == hangar_loc_id || Some(cur_loc) == session.ship_id
}

#[allow(clippy::too_many_arguments)]
fn authorize_invbroker_item_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    it: &eve_db::InventoryItemRecord,
    now_unix: u64,
    docked: Option<i64>,
    hangar_loc_id: i64,
    foreign_ship_pos_pair: Option<(glam::DVec3, glam::DVec3)>,
) -> bool {
    if crate::router::binding::binding_helpers::is_locked_space_container_item(it) {
        return false;
    }
    if crate::router::binding::binding_helpers::is_open_space_jetcan_in_range_in_snap(
        ctx, snap, session, it, docked,
    ) {
        return true;
    }
    if crate::router::binding::binding_helpers::is_foreign_ship_bay_or_nested_container_reachable_in_snap(
        ctx,
        snap,
        session,
        char_id,
        it,
        docked,
        true,
        docked.unwrap_or(0),
        foreign_ship_pos_pair,
        false,
    ) {
        return true;
    }
    if !is_item_chain_in_reach(ctx, snap, session, char_id, it, docked, hangar_loc_id, now_unix) {
        return false;
    }
    if session.has_gm_role() || it.owner_id == char_id {
        return true;
    }
    let caller_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .filter(|&cid| cid > 0);
    if let Some(corp_id) = caller_corp {
        if it.owner_id == corp_id
            && has_corp_role_for_inventory_item_in_snap(
                ctx, snap, corp_id, char_id, it, docked, now_unix,
            )
        {
            return true;
        }
    }
    false
}

fn authorize_office_manager_binding(
    _ctx: &ServerContext,
    session: &SessionState,
    _char_id: i64,
    object_id: i64,
) -> bool {
    object_id > 0
        && session.station_id.or(session.structure_id).is_some()
        && (session.station_id == Some(object_id)
            || session.structure_id == Some(object_id)
            || session.corporation_id == Some(object_id))
}

fn authorize_war_stat_binding(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    if object_id <= 0 {
        return false;
    }
    let now_unix = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        if !snap.wars.contains_key(&object_id) {
            return false;
        }
        if session.has_gm_role() {
            return true;
        }
        // Resolve the corporation/alliance strictly from DB character/corp state (never stale
        // session fields) and reject characters excluded from a player corp roster (`F7`).
        let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now_unix);
        if actor.is_excluded || actor.corp_id <= 0 {
            return false;
        }
        actor.alliance_id.is_some_and(|aid| {
            crate::router::binding::binding_helpers::is_war_participant(
                snap, object_id, 0, Some(aid), now_unix,
            )
        }) || crate::router::binding::binding_helpers::is_war_participant(
            snap,
            object_id,
            actor.corp_id,
            None,
            now_unix,
        )
    })
}

fn authorize_keeper_binding(
    ctx: &ServerContext,
    session: &SessionState,
    object_id: i64,
) -> bool {
    if object_id <= 0 {
        return false;
    }
    if session.solar_system_id.map(i64::from) == Some(object_id) {
        return true;
    }
    session.has_gm_role()
        && u32::try_from(object_id)
            .ok()
            .is_some_and(|dungeon_id| ctx.sde.dungeons.contains_key(&dungeon_id))
}

fn authorize_agent_binding(ctx: &ServerContext, object_id: i64) -> bool {
    object_id > 0 && ctx.sde.agents.contains_key(&object_id)
}

fn match_includes_caller(m: &eve_db::TourneyMatch, session: &SessionState, char_id: i64) -> bool {
    session.has_gm_role()
        || m.referees.contains(&char_id)
        || m.red_players.iter().any(|p| p.character_id == char_id)
        || m.blue_players.iter().any(|p| p.character_id == char_id)
}

fn authorize_tourney_binding(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    if object_id <= 0 {
        return false;
    }
    ctx.db.with_snapshot(|snap| {
        let store = &snap.tourney_state;
        if let Some(m) = store.matches.get(&object_id) {
            return match_includes_caller(m, session, char_id);
        }
        if store.tournaments.contains_key(&object_id) {
            return session.has_gm_role()
                || store
                    .matches
                    .values()
                    .any(|m| m.tourney_id == object_id && match_includes_caller(m, session, char_id));
        }
        if store.arena_systems.contains_key(&object_id) {
            return session.has_gm_role()
                || store.matches.values().any(|m| {
                    m.solar_system_id == object_id && match_includes_caller(m, session, char_id)
                });
        }
        false
    })
}

fn authorize_invbroker_binding(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    if object_id <= 0 {
        return false;
    }
    let now_unix = ctx.now_unix();
    if Some(object_id) == session.character_id
        || Some(object_id) == session.ship_id
        || Some(object_id) == session.station_id
        || Some(object_id) == session.structure_id
        || (session.station_id.is_none()
            && session.solar_system_id.map(i64::from) == Some(object_id))
        || ctx
            .sde
            .stations
            .get(&object_id)
            .is_some_and(|st| Some(st.solar_system_id) == session.solar_system_id)
    {
        return true;
    }
    let docked = session.station_id.or(session.structure_id);
    let hangar_loc_id = docked
        .or_else(|| session.solar_system_id.map(i64::from))
        .unwrap_or(0);
    if ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&object_id)
            .is_some_and(crate::router::binding::binding_helpers::is_locked_space_container_item)
    }) {
        return false;
    }
    if docked.is_none()
        && crate::router::binding::binding_helpers::is_authorized_shipping_storage_in_space(
            ctx, session, char_id, object_id,
        )
    {
        return true;
    }
    let foreign_ship_pos_pair = if docked.is_none() {
        crate::router::binding::binding_helpers::resolve_foreign_ship_bay_pos_pair(
            ctx, session, char_id, object_id,
        )
    } else {
        None
    };
    let in_snap = ctx.db.with_snapshot(|snap| {
        if let Some(st) = snap.structures.get(&object_id) {
            return Some(st.solar_system_id) == session.solar_system_id;
        }
        match crate::router::binding::binding_helpers::check_crab_loot_access_in_snap(
            snap,
            &ctx.sde,
            object_id,
            char_id,
            session.has_gm_role(),
            now_unix,
        ) {
            Ok(Some(true)) => {
                let in_sys = snap
                    .crab_beacons
                    .beacons
                    .get(&object_id)
                    .is_some_and(|rec| Some(rec.solar_system_id) == session.solar_system_id);
                return docked.is_none() && in_sys;
            }
            Ok(Some(false)) | Err(_) => return false,
            Ok(None) => {}
        }
        snap.items.get(&object_id).is_some_and(|it| {
            authorize_invbroker_item_in_snap(
                ctx,
                snap,
                session,
                char_id,
                it,
                now_unix,
                docked,
                hangar_loc_id,
                foreign_ship_pos_pair,
            )
        })
    });
    if in_snap {
        return true;
    }
    session.user_id.is_some()
        && Some(char_id) == session.character_id
        && crate::router::binding::binding_helpers::resolve_missing_dynamic_ship_stub_type_id(
            ctx, char_id, object_id,
        )
        .is_some()
}

fn authorize_planet_binding(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    if object_id <= 0 {
        return false;
    }
    session.solar_system_id.is_some_and(|sys_id| {
        ctx.sde
            .solar_systems
            .get(&sys_id)
            .is_some_and(|sys| sys.planet_ids.contains(&object_id))
    }) || ctx
        .db
        .with_snapshot(|snap| snap.planetary_colonies.contains_key(&(char_id, object_id)))
}

fn authorize_structure_binding(ctx: &ServerContext, session: &SessionState, object_id: i64) -> bool {
    if object_id <= 0 {
        return false;
    }
    session.structure_id == Some(object_id)
        || ctx.db.with_snapshot(|snap| {
            snap.structures.get(&object_id).is_some_and(|st| {
                Some(st.solar_system_id) == session.solar_system_id
                    || Some(st.owner_corp_id) == session.corporation_id
            })
        })
}

fn authorize_pos_binding(ctx: &ServerContext, session: &SessionState, object_id: i64) -> bool {
    if object_id <= 0 {
        return false;
    }
    session.solar_system_id.map(i64::from) == Some(object_id)
        || session.station_id == Some(object_id)
        || session.structure_id == Some(object_id)
        || session.corporation_id == Some(object_id)
        || ctx.db.with_snapshot(|snap| {
            snap.structures.get(&object_id).is_some_and(|st| {
                Some(st.solar_system_id) == session.solar_system_id
                    || Some(st.owner_corp_id) == session.corporation_id
            })
        })
}

fn authorize_trade_binding(ctx: &ServerContext, session: &SessionState, object_id: i64) -> bool {
    if object_id <= 0 {
        return false;
    }
    if crate::router::binding::binding_helpers::is_active_trade_participant(
        ctx, session, object_id,
    ) {
        return true;
    }
    session.station_id == Some(object_id)
        || session.structure_id == Some(object_id)
        || session.solar_system_id.map(i64::from) == Some(object_id)
        || u32::try_from(object_id)
            .ok()
            .is_some_and(|rid| ctx.sde.regions.contains_key(&rid))
        || ctx
            .sde
            .stations
            .get(&object_id)
            .is_some_and(|st| Some(st.solar_system_id) == session.solar_system_id)
        || ctx.db.with_snapshot(|snap| {
            snap.structures.get(&object_id).is_some_and(|st| {
                Some(st.solar_system_id) == session.solar_system_id
                    || Some(st.owner_corp_id) == session.corporation_id
            })
        })
}

pub(super) fn is_solar_system_id(ctx: &ServerContext, object_id: i64) -> bool {
    ctx.resolve_solar_system_location_id(object_id).is_some()
}

fn is_authorized_crimewatch_target(
    ctx: &ServerContext,
    session: &SessionState,
    object_id: i64,
) -> bool {
    Some(object_id) == session.character_id
        || session.solar_system_id.map(i64::from) == Some(object_id)
        || session.station_id == Some(object_id)
        || session.structure_id == Some(object_id)
        || object_id == 0
        || session.station_id.and_then(|st| {
            ctx.sde
                .stations
                .get(&st)
                .map(|s| i64::from(s.solar_system_id))
        }) == Some(object_id)
        || session.structure_id.is_some_and(|sid| {
            ctx.db.with_snapshot(|snap| {
                snap.structures
                    .get(&sid)
                    .is_some_and(|st| i64::from(st.solar_system_id) == object_id)
            })
        })
}
