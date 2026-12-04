//! `combat_npc_ai` — Extended NPC AI, Factions, Clone Soldiers, EWAR, Remote Repair, Bounties & Multi-Wave Encounters (`C-4`).

#![forbid(unsafe_code)]

use super::{
    commit_extended_npc_ai_step, extended_npcs_in_system, faction_police_sec_threshold,
    get_extended_npc, insert_extended_npcs, insert_extended_npcs_with_locks,
    mutate_extended_npc_any_system, mutate_extended_npcs_in_system, remove_extended_npc,
    ExtendedNpcEntity,
};
use crate::router::ServerContext;
use eve_db::InventoryFlag;
use eve_destiny::{Ball, MovementMode};
use eve_sde::attr_ids::SIGNATURE_RADIUS;
use eve_sde::classification::{cat_ids, type_ids};
use glam::DVec3;
use std::collections::{HashMap, HashSet};
use tracing::info;

const COUNTER_INSURGENCY_SENTRY_TYPE_ID: u32 = 79_507;
const INSURGENCY_ORE_RORQUAL_TYPE_ID: u32 = 79_589;
const TRANSMISSION_RELAY_TYPE_ID: u32 = 41_589;
const CAPSULE_GROUP_ID: u32 = 29;
const CAPITAL_SHIP_GROUPS: &[u32] = &[485, 547, 1538, 30, 659];
const LOGI_MODULE_GROUPS: &[u32] = &[41, 325, 585];
const DRONE_GROUPS: &[u32] = &[100, 549, 1023];

/// Strongly typed NPC behavioral archetype parsed from `ExtendedNpcEntity.archetype`
/// and derived from SDE metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NpcArchetypeKind {
    TransmissionRelay,
    SleeperSentry,
    PochvenHypnosianSleeper,
    ZarzakhGateGun,
    OuterZarzakhPatrol,
    ZarzakhPatrol,
    Sleeper,
    RogueDrone,
    EmpireSentry,
    Navy,
    Edencom,
    IncursionSansha,
    MorduCommander,
    InsurgencyPirateRoamer,
    InsurgencyEnforcer,
    CounterInsurgencySentry,
    InsurgencyAmbushTackler,
    InsurgencyAmbushOreDefender,
    InsurgencyOreRorqual,
    InsurgencyOutpostDefender,
    Officer,
    Drifter,
    Triglavian,
    CloneSoldier,
    Hauler,
    FactionPolice,
    BeltRat,
    HomefrontHostile,
    HomefrontProtecteeTarget,
    GmLogiSoak,
    Pirate,
    Other,
}

impl NpcArchetypeKind {
    pub(crate) fn parse(raw: &str) -> Self {
        match raw {
            "TransmissionRelay" => Self::TransmissionRelay,
            "SleeperSentry" => Self::SleeperSentry,
            "PochvenHypnosianSleeper" => Self::PochvenHypnosianSleeper,
            "ZarzakhGateGun" => Self::ZarzakhGateGun,
            "OuterZarzakhPatrol" => Self::OuterZarzakhPatrol,
            "ZarzakhPatrol" => Self::ZarzakhPatrol,
            "Sleeper" => Self::Sleeper,
            "RogueDrone" => Self::RogueDrone,
            "EmpireSentry" => Self::EmpireSentry,
            "Navy" | "CaldariNavy" | "MinmatarNavy" | "AmarrNavy" | "GallenteNavy" => Self::Navy,
            "EDENCOM" | "Edencom" => Self::Edencom,
            "IncursionSansha" => Self::IncursionSansha,
            "MorduCommander" => Self::MorduCommander,
            "InsurgencyPirateRoamer" => Self::InsurgencyPirateRoamer,
            "InsurgencyEnforcer" => Self::InsurgencyEnforcer,
            "CounterInsurgencySentry" => Self::CounterInsurgencySentry,
            "InsurgencyAmbushTackler" => Self::InsurgencyAmbushTackler,
            "InsurgencyAmbushOreDefender" => Self::InsurgencyAmbushOreDefender,
            "InsurgencyOreRorqual" => Self::InsurgencyOreRorqual,
            "InsurgencyOutpostDefender" => Self::InsurgencyOutpostDefender,
            "Officer" => Self::Officer,
            "Drifter" => Self::Drifter,
            "Triglavian" => Self::Triglavian,
            "CloneSoldier" => Self::CloneSoldier,
            "Hauler" => Self::Hauler,
            "FactionPolice" | "Police" => Self::FactionPolice,
            "BeltRat" => Self::BeltRat,
            "HomefrontHostile" => Self::HomefrontHostile,
            "HomefrontProtecteeTarget" => Self::HomefrontProtecteeTarget,
            "GmLogiSoak" => Self::GmLogiSoak,
            "Pirate" => Self::Pirate,
            other if other.eq_ignore_ascii_case("Edencom") => Self::Edencom,
            _ => Self::Other,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::TransmissionRelay => "TransmissionRelay",
            Self::SleeperSentry => "SleeperSentry",
            Self::PochvenHypnosianSleeper => "PochvenHypnosianSleeper",
            Self::ZarzakhGateGun => "ZarzakhGateGun",
            Self::OuterZarzakhPatrol => "OuterZarzakhPatrol",
            Self::ZarzakhPatrol => "ZarzakhPatrol",
            Self::Sleeper => "Sleeper",
            Self::RogueDrone => "RogueDrone",
            Self::EmpireSentry => "EmpireSentry",
            Self::Navy => "Navy",
            Self::Edencom => "EDENCOM",
            Self::IncursionSansha => "IncursionSansha",
            Self::MorduCommander => "MorduCommander",
            Self::InsurgencyPirateRoamer => "InsurgencyPirateRoamer",
            Self::InsurgencyEnforcer => "InsurgencyEnforcer",
            Self::CounterInsurgencySentry => "CounterInsurgencySentry",
            Self::InsurgencyAmbushTackler => "InsurgencyAmbushTackler",
            Self::InsurgencyAmbushOreDefender => "InsurgencyAmbushOreDefender",
            Self::InsurgencyOreRorqual => "InsurgencyOreRorqual",
            Self::InsurgencyOutpostDefender => "InsurgencyOutpostDefender",
            Self::Officer => "Officer",
            Self::Drifter => "Drifter",
            Self::Triglavian => "Triglavian",
            Self::CloneSoldier => "CloneSoldier",
            Self::Hauler => "Hauler",
            Self::FactionPolice => "FactionPolice",
            Self::BeltRat => "BeltRat",
            Self::HomefrontHostile => "HomefrontHostile",
            Self::HomefrontProtecteeTarget => "HomefrontProtecteeTarget",
            Self::GmLogiSoak => "GmLogiSoak",
            Self::Pirate => "Pirate",
            Self::Other => "Pirate",
        }
    }
}

pub(crate) fn derive_npc_archetype_kind_from_sde(
    sde: &eve_sde::SdeRegistry,
    npc_type_id: u32,
) -> NpcArchetypeKind {
    NpcArchetypeKind::parse(derive_npc_archetype_from_sde(sde, npc_type_id))
}

/// Derives NPC behavioral archetype dynamically from the NPC's `type_id` and `group_id` / `category_id`
/// in `ctx.sde.types` / `ctx.sde.groups` rather than accepting an arbitrary string parameter.
/// Classifies an NPC type into its AI archetype directly from [`eve_sde::SdeRegistry`].
pub fn derive_npc_archetype_from_sde(sde: &eve_sde::SdeRegistry, npc_type_id: u32) -> &'static str {
    let sde_type = sde.types.get(&npc_type_id);
    let group = sde_type.and_then(|t| sde.groups.get(&t.group_id));

    let type_name = sde_type.map(|t| t.name.as_str()).unwrap_or("");
    let group_name = group.map(|g| g.name.as_str()).unwrap_or("");
    let group_id = sde_type.map(|t| t.group_id).unwrap_or(0);
    let faction_id = sde_type.and_then(|t| t.faction_id);
    let meta_group_id = sde_type.and_then(|t| t.meta_group_id);
    let meta_level = sde_type.and_then(|t| t.meta_level).unwrap_or(0);

    // 1. Pochven Hypnosian Sleepers & Decloaked Transmission Relay / Sleeper Sentry Towers
    if npc_type_id == 41_589 {
        return "TransmissionRelay";
    }
    if crate::services::wormhole_pve_escalations::is_sleeper_sentry_type(npc_type_id) {
        return "SleeperSentry";
    }
    if type_name.contains("Hypnosian") || npc_type_id == 56680 || (56319..=56327).contains(&npc_type_id) {
        return "PochvenHypnosianSleeper";
    }

    // 1b. Zarzakh gate guns and Deathless / Outer Zarzakh pirate patrol fleets
    if matches!(npc_type_id, 78_890 | 79_183 | 79_184 | 79_185 | 73_815)
        || (group_id == 383 && type_name.contains("Deathless Retribution"))
    {
        return "ZarzakhGateGun";
    }
    if group_id == 4636
        || matches!(
            npc_type_id,
            78_891..=78_898 | 80_806..=80_809 | 80_448..=80_452 | 73_818
        )
    {
        if type_name.contains("Outer Zarzakh") || (80_448..=80_452).contains(&npc_type_id) {
            return "OuterZarzakhPatrol";
        }
        return "ZarzakhPatrol";
    }

    // 2. Sleepers: Sleeper group IDs (e.g. 959..=961, 982..=1005), Sleeper factions (500021, 500022), or group/type name
    if group_name.contains("Sleeper")
        || type_name.contains("Sleeper")
        || (959..=961).contains(&group_id)
        || (982..=1005).contains(&group_id)
        || matches!(faction_id, Some(500021 | 500022))
    {
        return "Sleeper";
    }

    // 3. Rogue Drones: Rogue Drone faction (500025), groups (287, 755..=761, 801..=805, 1174), or group name
    if group_name.contains("Rogue Drone")
        || matches!(faction_id, Some(500025))
        || group_id == 287
        || (755..=761).contains(&group_id)
        || (801..=805).contains(&group_id)
        || group_id == 1174
        || type_name.contains("Alvi")
        || type_name.contains("Alvus")
    {
        return "RogueDrone";
    }

    // 3a. Empire Gate / Station Sentry Guns (groups 99 Sentry Gun, 180 Protective Sentry Gun).
    // Sleeper and Zarzakh sentries already matched in steps 1-2; exclude 79_507 and Drifter/EDENCOM
    // sentries and evaluate ahead of step 3b so group 99/180 sentries named "Navy" or "Police"
    // classify as "EmpireSentry" rather than "Navy".
    if npc_type_id != 79_507
        && !group_name.contains("Drifter")
        && !type_name.contains("Drifter")
        && !matches!(faction_id, Some(500_024 | 500_027))
        && !group_name.contains("EDENCOM")
        && !type_name.contains("EDENCOM")
        && (matches!(group_id, 99 | 180)
            || matches!(group_name, "Sentry Gun" | "Protective Sentry Gun"))
    {
        return "EmpireSentry";
    }

    // 3b. Empire Navy / Republic Fleet / Faction Police (must precede group_id == 4034 EDENCOM check,
    // because Empire Navy & Republic Fleet hulls 52923..=52967 / 54000..=54107 share SDE group 4034 and faction_id 500027)
    if group_name.contains("Faction Drone")
        || group_name.contains("Navy")
        || type_name.contains("Navy")
        || type_name.contains("Republic Fleet")
        || group_name.contains("Police")
        || type_name.contains("Police")
        || (52923..=52967).contains(&npc_type_id)
        || (54000..=54107).contains(&npc_type_id)
    {
        return "Navy";
    }

    // 4. EDENCOM: EDENCOM faction (500027), group (4034), or group/type name
    if group_name.contains("EDENCOM")
        || type_name.contains("EDENCOM")
        || matches!(faction_id, Some(500027))
        || group_id == 4034
    {
        return "EDENCOM";
    }

    // 5. Incursion Sansha: Incursion Sansha groups (1051..=1056), or group/type name
    if group_name.contains("Incursion")
        || (1051..=1056).contains(&group_id)
        || type_name.starts_with("Outuni")
        || type_name.starts_with("Kupusam")
        || type_name.starts_with("Deltole")
    {
        return "IncursionSansha";
    }

    // 5b. Mordu's Legion Special Warfare Units (groups 1285..=1287)
    if (1285..=1287).contains(&group_id) || (33864..=33866).contains(&npc_type_id) {
        return "MorduCommander";
    }

    // 5c. Pirate Insurgency Roaming Pirates (group 4637) & Roaming Enforcers (group 4638)
    // Must precede Officer/Commander checks so high-tier/Commander-named group 4637/4638 hulls stay classified as roamers.
    if group_id == 4637 {
        return "InsurgencyPirateRoamer";
    }
    if group_id == 4638 {
        return "InsurgencyEnforcer";
    }

    // 6. Officer / Commander: SDE group name containing Officer/Commander, meta_group_id, or meta_level >= 11
    if group_name.contains("Officer")
        || group_name.contains("Commander")
        || (4795..=4804).contains(&group_id)
        || meta_group_id == Some(4) // Faction
        || meta_group_id == Some(5) // Officer
        || meta_level >= 11
    {
        return "Officer";
    }

    // 7. Drifters: Drifter faction (500024), groups (1310, 1530, 1788, 1956, 4035), or group/type name
    if group_name.contains("Drifter")
        || type_name.contains("Drifter")
        || matches!(faction_id, Some(500024))
        || group_id == 1310
        || group_id == 1530
        || group_id == 1788
        || group_id == 1956
        || group_id == 4035
    {
        return "Drifter";
    }

    // 8. Triglavians: Triglavian faction (500026), group (4028), or group/type name
    if group_name.contains("Triglavian")
        || type_name.contains("Triglavian")
        || matches!(faction_id, Some(500026))
        || group_id == 4028
        || type_name.contains("Damavik")
        || type_name.contains("Vedmak")
        || type_name.contains("Drekavac")
        || type_name.contains("Leshak")
        || type_name.contains("Raznaborg")
    {
        return "Triglavian";
    }

    // 9. Clone Soldier: type name or group name
    if type_name.contains("Clone Soldier") || group_name.contains("Clone Soldier") {
        return "CloneSoldier";
    }

    // 10. Hauler / Mining Hauler
    if group_name.contains("Hauler")
        || group_name.contains("Industrial")
        || type_name.contains("Hauler")
        || type_name.starts_with('♦')
        || group_id == 1767
    {
        return "Hauler";
    }

    // 11. Navy / Faction Police / Faction
    if group_name.contains("Faction Drone")
        || group_name.contains("Navy")
        || type_name.contains("Navy")
        || group_name.contains("Police")
        || type_name.contains("Police")
        || matches!(faction_id, Some(500001 | 500002 | 500003 | 500004))
    {
        return "Navy";
    }

    "Pirate"
}

pub fn derive_npc_archetype(ctx: &ServerContext, npc_type_id: u32) -> &'static str {
    derive_npc_archetype_from_sde(&ctx.sde, npc_type_id)
}

/// Returns whether `npc` is an Empire gate/station Sentry Gun (`EmpireSentry`, group 99/180),
/// excluding Counter-Insurgency (`79_507`), Sleeper, Zarzakh, Drifter, EDENCOM, and Rogue Drone entities.
fn is_empire_sentry_npc(ctx: &ServerContext, npc: &ExtendedNpcEntity) -> bool {
    if npc.type_id == COUNTER_INSURGENCY_SENTRY_TYPE_ID
        || crate::services::wormhole_pve_escalations::is_sleeper_sentry_type(npc.type_id)
    {
        return false;
    }
    let kind = NpcArchetypeKind::parse(&npc.archetype);
    if matches!(
        kind,
        NpcArchetypeKind::SleeperSentry
            | NpcArchetypeKind::ZarzakhGateGun
            | NpcArchetypeKind::CounterInsurgencySentry
            | NpcArchetypeKind::Drifter
            | NpcArchetypeKind::Edencom
            | NpcArchetypeKind::Sleeper
            | NpcArchetypeKind::RogueDrone
    ) {
        return false;
    }
    kind == NpcArchetypeKind::EmpireSentry
        || derive_npc_archetype_kind_from_sde(&ctx.sde, npc.type_id)
            == NpcArchetypeKind::EmpireSentry
}

/// Deterministically resolves the lowest-ID SDE NPC corporation belonging to `faction_id`,
/// returning `-1` when no matching corporation exists so Destiny wire encoding emits `None`
/// for `corpID` rather than leaking a `500_xxx` faction ID into `cfg.crptickernames.Get`.
pub(crate) fn resolve_npc_corp_id_for_sde_faction(
    sde: &eve_sde::SdeRegistry,
    faction_id: i64,
) -> i64 {
    let Ok(fid) = u32::try_from(faction_id) else {
        return -1;
    };
    sde.npc_corporations
        .values()
        .filter(|c| c.faction_id == Some(fid))
        .map(|c| c.corporation_id)
        .min()
        .unwrap_or(-1)
}

/// ServerContext convenience wrapper for [`resolve_npc_corp_id_for_sde_faction`].
pub(crate) fn resolve_npc_corp_id_for_faction(ctx: &ServerContext, faction_id: i64) -> i64 {
    resolve_npc_corp_id_for_sde_faction(&ctx.sde, faction_id)
}

/// Spawns an NPC combat entity from SDE, dynamically determining its archetype from SDE metadata.
pub async fn spawn_npc_entity_from_sde(
    ctx: &ServerContext,
    solar_system_id: u32,
    npc_type_id: u32,
    spawn_group_id: u32,
    pos: DVec3,
) -> i64 {
    spawn_specialized_npc_entity(ctx, solar_system_id, npc_type_id, "", spawn_group_id, pos).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_specialized_npc_spawn_item<F>(
    sde: &eve_sde::SdeRegistry,
    solar_system_id: u32,
    ball_id: i64,
    npc_type_id: u32,
    archetype_hint: &str,
    spawn_group_id: u32,
    pos: DVec3,
    rng_seed: u64,
    post_build: &mut F,
) -> (Ball, eve_destiny::CombatState, eve_destiny::SlimItemMeta, ExtendedNpcEntity)
where
    F: FnMut(&mut ExtendedNpcEntity),
{
    let sde_derived = derive_npc_archetype_from_sde(sde, npc_type_id);
    let archetype = if !archetype_hint.is_empty()
        && (sde_derived == NpcArchetypeKind::Pirate.as_str()
            || matches!(
                NpcArchetypeKind::parse(archetype_hint),
                NpcArchetypeKind::FactionPolice
                    | NpcArchetypeKind::Sleeper
                    | NpcArchetypeKind::CounterInsurgencySentry
                    | NpcArchetypeKind::Navy
                    | NpcArchetypeKind::ZarzakhGateGun
                    | NpcArchetypeKind::ZarzakhPatrol
                    | NpcArchetypeKind::OuterZarzakhPatrol
            ))
    {
        archetype_hint
    } else {
        sde_derived
    };
    let (ball, cs, mut entity) =
        crate::combat::npc_ai_weapons_loot::build_specialized_npc_components_for_sde(
            sde,
            solar_system_id,
            ball_id,
            npc_type_id,
            archetype,
            spawn_group_id,
            pos,
            rng_seed,
        );
    let sde_t = sde.types.get(&npc_type_id);
    let fac_owner = if entity.faction_id > 0 {
        entity.faction_id as i64
    } else {
        500_001
    };
    let npc_meta = eve_destiny::SlimItemMeta {
        group_id: sde_t.map(|t| t.group_id).unwrap_or(546),
        category_id: sde_t.map(|t| t.category_id).unwrap_or(11),
        owner_id: fac_owner,
        char_id: None,
        corp_id: resolve_npc_corp_id_for_sde_faction(sde, fac_owner),
        alliance_id: -1,
        security_status: -1.0,
        is_cloaked: false,
        name: sde_t.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
        ..Default::default()
    };
    post_build(&mut entity);
    (ball, cs, npc_meta, entity)
}

/// Synchronous activation-time spawner for specialized NPCs inside [`crate::system_actor::SystemContentSeedContext`] (`#1542`).
pub(crate) fn spawn_specialized_npc_batch_in_seed_ctx_with_start_id(
    target: &mut crate::services::pve_content_providers::ActivationBallSink<'_, '_>,
    sde: &eve_sde::SdeRegistry,
    systems: &crate::system_actor::SystemRegistry,
    specs: &[(u32, &str, u32, DVec3)],
    start_ball_id: i64,
) -> Vec<i64> {
    if specs.is_empty() {
        return Vec::new();
    }
    let solar_system_id = target.solar_system_id();
    let mut spawned_ids = Vec::with_capacity(specs.len());
    let mut built = Vec::with_capacity(specs.len());
    let base_seed = target.now_unix_secs() ^ (u64::from(solar_system_id) << 32);
    for (idx, &(npc_type_id, archetype_hint, spawn_group_id, pos)) in specs.iter().enumerate() {
        let ball_id = start_ball_id + idx as i64;
        let rng_seed = base_seed.wrapping_add(idx as u64);
        let (ball, cs, npc_meta, entity) = build_specialized_npc_spawn_item(
            sde,
            solar_system_id,
            ball_id,
            npc_type_id,
            archetype_hint,
            spawn_group_id,
            pos,
            rng_seed,
            &mut |_| {},
        );
        target.spawn_ball_with_meta(ball, cs, npc_meta);
        built.push((ball_id, entity));
        spawned_ids.push(ball_id);
    }
    crate::combat::npc_ai_weapons_loot::clear_extended_npc_weapon_runtime_with_rt(
        systems,
        solar_system_id,
        &spawned_ids,
    );
    insert_extended_npcs_with_locks(
        systems,
        solar_system_id,
        built.into_iter().map(|(_, entity)| entity),
    );
    spawned_ids
}

/// Synchronous activation-time spawner for specialized NPCs inside [`crate::system_actor::SystemContentSeedContext`] (`#1542`).
pub(crate) fn spawn_specialized_npc_batch_in_seed_ctx(
    target: &mut crate::services::pve_content_providers::ActivationBallSink<'_, '_>,
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    systems: &crate::system_actor::SystemRegistry,
    specs: &[(u32, &str, u32, DVec3)],
) -> Vec<i64> {
    if specs.is_empty() {
        return Vec::new();
    }
    let count = specs.len() as i64;
    let start_ball_id = db.with_mut_snapshot(|snap| {
        let start = snap.next_entity_id + 1;
        snap.next_entity_id += count;
        start
    });
    spawn_specialized_npc_batch_in_seed_ctx_with_start_id(
        target,
        sde,
        systems,
        specs,
        start_ball_id,
    )
}

/// Spawns multiple specialized NPC combat entities using a caller-supplied starting ball ID,
/// appending `(ball_id, entity)` to `out_entities` without committing to `db` or `npc_runtime`.
pub(crate) async fn spawn_specialized_npc_batch_with_start_id<F>(
    ctx: &ServerContext,
    solar_system_id: u32,
    specs: &[(u32, &str, u32, DVec3)],
    start_ball_id: i64,
    mut post_build: F,
    out_entities: &mut Vec<(i64, ExtendedNpcEntity)>,
) -> Vec<i64>
where
    F: FnMut(&mut ExtendedNpcEntity),
{
    if specs.is_empty() {
        return Vec::new();
    }
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return Vec::new();
    };
    let mut spawned_ids = Vec::with_capacity(specs.len());
    out_entities.reserve(specs.len());
    for (idx, &(npc_type_id, archetype_hint, spawn_group_id, pos)) in specs.iter().enumerate() {
        let ball_id = start_ball_id + idx as i64;
        let rng_seed = ctx
            .combat_rng_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (ball, cs, npc_meta, entity) = build_specialized_npc_spawn_item(
            &ctx.sde,
            solar_system_id,
            ball_id,
            npc_type_id,
            archetype_hint,
            spawn_group_id,
            pos,
            rng_seed,
            &mut post_build,
        );
        let _ = Box::pin(sys_handle.spawn_ball_with_meta(ball, cs, npc_meta)).await;
        out_entities.push((ball_id, entity));
        spawned_ids.push(ball_id);
    }
    crate::combat::npc_ai_weapons_loot::clear_extended_npc_weapon_runtime(
        ctx,
        solar_system_id,
        &spawned_ids,
    );
    spawned_ids
}

/// Spawns multiple specialized NPC combat entities in one `next_entity_id` allocation and one
/// batched `npc_runtime_store` persistence commit.
pub async fn spawn_specialized_npc_batch<F>(
    ctx: &ServerContext,
    solar_system_id: u32,
    specs: &[(u32, &str, u32, DVec3)],
    post_build: F,
) -> Vec<i64>
where
    F: FnMut(&mut ExtendedNpcEntity),
{
    if specs.is_empty() {
        return Vec::new();
    }
    if ctx.systems.get_handle(solar_system_id).is_none() {
        return Vec::new();
    }
    let count = specs.len() as i64;
    let start_ball_id = ctx.db.with_mut_snapshot(|snap| {
        let start = snap.next_entity_id + 1;
        snap.next_entity_id += count;
        start
    });
    let mut built = Vec::with_capacity(specs.len());
    let spawned_ids = spawn_specialized_npc_batch_with_start_id(
        ctx,
        solar_system_id,
        specs,
        start_ball_id,
        post_build,
        &mut built,
    )
    .await;
    if !built.is_empty() {
        insert_extended_npcs(
            ctx,
            solar_system_id,
            built.into_iter().map(|(_, entity)| entity),
        );
    }
    spawned_ids
}

/// Spawns a specialized NPC combat entity from SDE (`feat:npc.drifters`, `feat:npc.triglavians`, `feat:npc.sleepers`,
/// `feat:npc.edencom-npc`, `feat:npc.rogue-drones`, `feat:npc.incursion-npc`, `feat:npc.navy-npc`,
/// `feat:npc.clone-soldier-spawns`, `feat:npc.officer-npc`, `feat:npc.npc-hauler`).
pub async fn spawn_specialized_npc_entity(
    ctx: &ServerContext,
    solar_system_id: u32,
    npc_type_id: u32,
    archetype_hint: &str,
    spawn_group_id: u32,
    pos: DVec3,
) -> i64 {
    spawn_specialized_npc_batch(
        ctx,
        solar_system_id,
        &[(npc_type_id, archetype_hint, spawn_group_id, pos)],
        |_| {},
    )
    .await
    .into_iter()
    .next()
    .unwrap_or(0)
}

/// Determines if a candidate ball is hostile to EDENCOM or matches primary target hostility/fleet.
pub fn is_candidate_hostile_to_edencom(
    ctx: &ServerContext,
    npc: &ExtendedNpcEntity,
    cand_id: i64,
    target_id: i64,
) -> bool {
    let cand_char_opt = ctx.db.with_snapshot(|snap| {
        snap.characters
            .character_by_active_ship(cand_id)
            .map(|c| (c.character_id, c.fleet_id))
    });
    if let Some((cid, cand_fleet_id)) = cand_char_opt {
        let standing = ctx.db.with_snapshot(|snap| {
            snap.characters
                .get(&cid)
                .and_then(|c| c.standings.get(&(npc.faction_id as i64)).copied())
                .unwrap_or(0.0)
        });
        if standing < 0.0 {
            return true;
        }
        let target_fleet_id = ctx.db.with_snapshot(|snap| {
            snap.characters
                .character_by_active_ship(target_id)
                .and_then(|c| c.fleet_id)
        });
        if let (Some(cfid), Some(tfid)) = (cand_fleet_id, target_fleet_id) {
            if cfid == tfid && cfid != 0 {
                return true;
            }
        }
        return false;
    }

    let drone_owner_opt = ctx
        .systems
        .find_active_drone(cand_id)
        .map(|(_, d)| d.owner_char_id)
        .or_else(|| {
        ctx.db.with_snapshot(|snap| {
            snap.items
                .get(&cand_id)
                .and_then(|item| snap.characters.get(&item.owner_id))
                .map(|c| c.character_id)
        })
    });
    if let Some(owner_cid) = drone_owner_opt {
        let is_target_owner = ctx.db.with_snapshot(|snap| {
            snap.characters
                .get(&owner_cid)
                .map(|c| c.active_ship_id == target_id)
                .unwrap_or(false)
        });
        if is_target_owner {
            return true;
        }
        let standing = ctx.db.with_snapshot(|snap| {
            snap.characters
                .get(&owner_cid)
                .and_then(|c| c.standings.get(&(npc.faction_id as i64)).copied())
                .unwrap_or(0.0)
        });
        return standing < 0.0;
    }

    let other_npc_opt = get_extended_npc(ctx, npc.solar_system_id, cand_id);
    if let Some(other_npc) = other_npc_opt {
        if matches!(
            NpcArchetypeKind::parse(&other_npc.archetype),
            NpcArchetypeKind::Triglavian
                | NpcArchetypeKind::Sleeper
                | NpcArchetypeKind::PochvenHypnosianSleeper
                | NpcArchetypeKind::Drifter
                | NpcArchetypeKind::RogueDrone
                | NpcArchetypeKind::BeltRat
                | NpcArchetypeKind::Officer
                | NpcArchetypeKind::Pirate
        ) {
            return true;
        }
        if matches!(other_npc.faction_id, 500026 | 500024 | 500021 | 500025 | 500010..=500020) {
            return true;
        }
        return false;
    }

    false
}

/// Steps extended NPC AI (`feat:npc.npc-ai-targeting`, `feat:npc.npc-ewar-application`, `feat:npc.npc-remote-repair`,
/// `feat:npc.npc-target-switching`, `feat:npc.npc-standings-aggression`, `feat:npc.drifters`, `feat:npc.triglavians`,
/// `feat:npc.sleepers`, `feat:npc.edencom-npc`).
#[derive(Clone, Copy)]
struct BallSnapshotLite {
    position: DVec3,
    type_id: u32,
    radius: f64,
    max_velocity: f64,
    mode_is_warp: bool,
    is_cloaked_or_dead: bool,
}

struct CandidateOwnerMeta {
    standings: HashMap<i64, f64>,
    is_low_sec_criminal: bool,
    war_faction_id: Option<i64>,
    is_capsule: bool,
    owner_active_ship_id: Option<i64>,
    has_criminal_flag: bool,
    has_suspect_flag: bool,
    has_disapproval_flag: bool,
    sentry_aggression_origin: Option<DVec3>,
    pilot_is_pirate: bool,
    pilot_is_campaign_pirate: bool,
    is_active_player_ship: bool,
}

struct PrecomputedCandidate {
    cand_id: i64,
    position: DVec3,
    is_player_drone: bool,
    is_capital: bool,
    sig_radius: f64,
    has_ewar: bool,
    has_logi: bool,
    drone_sig: f64,
    drone_state: Option<(i64, Option<i64>, f64)>,
    owner: Option<CandidateOwnerMeta>,
}

pub fn step_extended_npc_ai_sync(ctx: &ServerContext, solar_system_id: u32) {
    crate::services::mobile_deployables_ext::step_system_deployables_sync(ctx, solar_system_id);
    if let Some(hook) = crate::services::lookup_svc::try_gm_soak_step_hook(&ctx.sde) {
        (hook.step_gm_soak_and_deadwarp_for_system)(ctx, solar_system_id);
    }
    crate::services::pve_homefront_sites::tick_homefront_operations_for_system_sync(
        ctx,
        solar_system_id,
    );
    let mut npcs_in_sys = extended_npcs_in_system(ctx, solar_system_id);
    let (has_scram, prev_npc_scram_targets, is_debugged) =
        ctx.systems.read_npc_runtime_for_system_with(solar_system_id, |part| {
            let has_scram = !part.npc_scrambled_ships.is_empty();
            let prev_scram = part.npc_scrambled_ships.clone();
            let debugged = !part.behavior_debugging_active.is_empty();
            (has_scram, prev_scram, debugged)
        });
    let has_system_weapon_runtime =
        crate::combat::npc_ai_weapons_loot::with_extended_npc_weapon_runtime(
            ctx,
            solar_system_id,
            |wrt| !wrt.is_empty(),
        );
    if npcs_in_sys.is_empty() && has_system_weapon_runtime {
        crate::combat::npc_ai_weapons_loot::finalize_system_weapon_runtime_step(
            ctx,
            solar_system_id,
            &[],
            &HashSet::new(),
            &HashSet::new(),
        );
    }
    let active_sentry_checks: Vec<(i64, DVec3)> = ctx
        .systems
        .get_handle(solar_system_id)
        .map(|h| {
            h.view()
                .sentry_gun_aggression
                .iter()
                .filter(|(&key_ship, st)| {
                    st.active_on_grid
                        && (st.offender_ship_id <= 0 || st.offender_ship_id == key_ship)
                })
                .map(|(&ship_id, st)| (ship_id, st.sentry_origin))
                .collect()
        })
        .unwrap_or_default();
    if npcs_in_sys.is_empty() && !has_scram && active_sentry_checks.is_empty() {
        return;
    }
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };

    let has_edencom_npc = npcs_in_sys
        .iter()
        .any(|n| NpcArchetypeKind::parse(&n.archetype) == NpcArchetypeKind::Edencom);
    let has_sleeper_sentry = npcs_in_sys
        .iter()
        .any(|n| NpcArchetypeKind::parse(&n.archetype) == NpcArchetypeKind::SleeperSentry);

    let (
        lite_balls,
        cand_ball_ids,
        mut dead_npc_set,
        stale_sentry_ships,
        view_sigs,
        edencom_ball_ids,
    ): (
        HashMap<i64, BallSnapshotLite>,
        Vec<i64>,
        HashSet<i64>,
        Vec<i64>,
        HashMap<i64, (Option<f64>, Option<f64>)>,
        Vec<i64>,
    ) = {
        let view = sys_handle.view();
        let mut stale_sentry_ships = Vec::new();
        for &(ship_id, sentry_origin) in &active_sentry_checks {
            let still_on_grid = view.balls.get(&ship_id).is_some_and(|b| {
                !matches!(b.mode, MovementMode::Warp { .. })
                    && b.position.distance(sentry_origin) <= 500_000.0
                    && view
                        .combat_states
                        .get(&ship_id)
                        .is_none_or(|cs| cs.structure_hp > 0.0)
            });
            if !still_on_grid {
                stale_sentry_ships.push(ship_id);
            }
        }
        if npcs_in_sys.is_empty() && !has_scram {
            (
                HashMap::new(),
                Vec::new(),
                HashSet::new(),
                stale_sentry_ships,
                HashMap::new(),
                Vec::new(),
            )
        } else {
            let mut lites = HashMap::new();
            let mut cand_ids = Vec::new();
            let mut dead_npcs = HashSet::new();
            let sigs: HashMap<i64, (Option<f64>, Option<f64>)> = view
                .combat_states
                .iter()
                .map(|(&id, cs)| {
                    (
                        id,
                        (
                            (cs.signature_radius > 0.0).then_some(cs.signature_radius),
                            cs.base_signature_radius.filter(|&s| s > 0.0),
                        ),
                    )
                })
                .collect();
            let edencom_ids = if has_edencom_npc {
                view.balls
                    .iter()
                    .filter(|&(&id, b)| {
                        !(40_000_000..80_000_000).contains(&id)
                            && crate::combat::npc_ai_weapons_loot::is_edencom_arc_combatant_type(
                                &ctx.sde,
                                b.type_id,
                            )
                    })
                    .map(|(&id, _)| id)
                    .collect()
            } else {
                Vec::new()
            };

            let to_lite = |id: i64, b: &Ball| -> BallSnapshotLite {
                let is_cloaked_or_dead = view
                    .combat_states
                    .get(&id)
                    .is_some_and(|cs| cs.blocks_targeted_effect() || cs.structure_hp <= 0.0);
                BallSnapshotLite {
                    position: b.position,
                    type_id: b.type_id,
                    radius: b.radius,
                    max_velocity: b.max_velocity,
                    mode_is_warp: matches!(b.mode, MovementMode::Warp { .. }),
                    is_cloaked_or_dead,
                }
            };

            for npc in &npcs_in_sys {
                let npc_dead = view
                    .combat_states
                    .get(&npc.ball_id)
                    .is_some_and(|cs| cs.structure_hp <= 0.0);
                if npc_dead {
                    dead_npcs.insert(npc.ball_id);
                } else if let Some(b) = view.balls.get(&npc.ball_id) {
                    lites.entry(npc.ball_id).or_insert_with(|| to_lite(npc.ball_id, b));
                } else {
                    dead_npcs.insert(npc.ball_id);
                }
                for &tid in npc
                    .aggression_threat
                    .keys()
                    .chain(npc.threat_table.keys())
                    .chain(npc.target_id.iter())
                {
                    if !lites.contains_key(&tid) {
                        if let Some(tb) = view.balls.get(&tid) {
                            lites.insert(tid, to_lite(tid, tb));
                        }
                    }
                }
            }

            if dead_npcs.len() < npcs_in_sys.len() {
                for (&id, b) in &view.balls {
                    let is_targetable_cat = ctx
                        .sde
                        .types
                        .get(&b.type_id)
                        .is_none_or(|t| matches!(t.category_id, 6 | 11 | 18 | 65));
                    if !is_targetable_cat {
                        continue;
                    }
                    let lite = *lites.entry(id).or_insert_with(|| to_lite(id, b));
                    if b.type_id != 26468 && !lite.mode_is_warp && !lite.is_cloaked_or_dead {
                        cand_ids.push(id);
                    }
                }
            }

            (
                lites,
                cand_ids,
                dead_npcs,
                stale_sentry_ships,
                sigs,
                edencom_ids,
            )
        }
    };
    if !stale_sentry_ships.is_empty() {
        let _ = sys_handle.deactivate_sentry_gun_aggression_sync(Some(stale_sentry_ships));
    }
    if npcs_in_sys.is_empty() && !has_scram {
        return;
    }

    let mut non_npc_drones: Vec<(i64, Option<(u32, i64, Option<i64>, f64)>)> = Vec::new();
    if !cand_ball_ids.is_empty() {
        let sys_view_opt = ctx.systems.get_handle(solar_system_id).map(|h| h.hydrated_view());
        let npc_ids_in_sys: HashSet<i64> = extended_npcs_in_system(ctx, solar_system_id)
            .into_iter()
            .map(|n| n.ball_id)
            .collect();
        for cid in cand_ball_ids {
            if !npc_ids_in_sys.contains(&cid) {
                let drone_info = sys_view_opt
                    .as_ref()
                    .and_then(|v| v.active_drones_in_space.get(&cid))
                    .map(|d| (d.type_id, d.activity_state, d.target_id, d.damage_vector.total()));
                non_npc_drones.push((cid, drone_info));
            }
        }
    }

    let now_unix = ctx.now_unix();
    let sys_sec = ctx
        .sde
        .solar_systems
        .get(&solar_system_id)
        .map(|sys| sys.security_status)
        .unwrap_or(0.0);
    let sec_threshold = faction_police_sec_threshold(sys_sec).unwrap_or(-5.0);

    let precomputed_cands: Vec<PrecomputedCandidate> = if non_npc_drones.is_empty() {
        Vec::new()
    } else {
        struct RawCand {
            cand_id: i64,
            position: DVec3,
            is_player_drone: bool,
            is_capital: bool,
            sig_radius: f64,
            has_ewar: bool,
            has_logi: bool,
            drone_sig: f64,
            drone_state: Option<(i64, Option<i64>, f64)>,
            owner_cid: Option<i64>,
            standings: HashMap<i64, f64>,
            is_low_sec_criminal: bool,
            war_faction_id: Option<i64>,
            is_capsule: bool,
            owner_active_ship_id: Option<i64>,
            is_active_player_ship: bool,
        }

        let mut raws: Vec<RawCand> = ctx.db.with_snapshot(|snap| {
            let mut ewar_locs: HashSet<i64> = HashSet::new();
            let mut logi_locs: HashSet<i64> = HashSet::new();
            let cand_id_set: HashSet<i64> = non_npc_drones.iter().map(|&(id, _)| id).collect();
            if !snap.module_active_states.is_empty() {
                for &aid in &snap.module_active_states {
                    if let Some(it) = snap.items.get(&aid) {
                        if cand_id_set.contains(&it.location_id) {
                            if let Some(mt) = ctx.sde.types.get(&it.type_id) {
                                if matches!(mt.group_id, 52 | 65 | 201 | 208 | 291 | 357) {
                                    ewar_locs.insert(it.location_id);
                                }
                                if LOGI_MODULE_GROUPS.contains(&mt.group_id) {
                                    logi_locs.insert(it.location_id);
                                }
                            }
                        }
                    }
                }
            }

            let mut active_ship_to_char: HashMap<i64, i64> = HashMap::new();
            for &cid_ball in &cand_id_set {
                if let Some(ch) = snap.characters.character_by_active_ship(cid_ball) {
                    active_ship_to_char.insert(cid_ball, ch.character_id);
                }
            }

            let mut out = Vec::new();
            for (cand_id, drone_info) in non_npc_drones {
                let Some(lite) = lite_balls.get(&cand_id) else {
                    continue;
                };
                let is_player_drone = drone_info.is_some()
                    || snap.items.get(&cand_id).is_some_and(|item| {
                        ctx.sde
                            .types
                            .get(&item.type_id)
                            .is_some_and(|t| {
                                t.category_id == cat_ids::DRONE
                                    || DRONE_GROUPS.contains(&t.group_id)
                            })
                    });
                if lite.max_velocity <= 0.0 && !is_player_drone {
                    continue;
                }
                let (owner_cid, is_active_player_ship) = if is_player_drone {
                    let ocid = snap
                        .items
                        .get(&cand_id)
                        .and_then(|item| snap.characters.get(&item.owner_id))
                        .map(|c| c.character_id);
                    (ocid, false)
                } else {
                    let ocid = active_ship_to_char.get(&cand_id).copied();
                    (ocid, ocid.is_some())
                };

                let item_opt = snap.items.get(&cand_id);
                let st = item_opt.and_then(|i| ctx.sde.types.get(&i.type_id));
                let is_capital = st.is_some_and(|t| CAPITAL_SHIP_GROUPS.contains(&t.group_id));
                let sig_radius = st
                    .and_then(|t| t.default_attributes.get(&SIGNATURE_RADIUS).copied())
                    .unwrap_or(40.0);
                let has_ewar = ewar_locs.contains(&cand_id);
                let has_logi = logi_locs.contains(&cand_id);
                let is_capsule = item_opt
                    .map(|i| {
                        type_ids::is_capsule(i.type_id)
                            || ctx
                                .sde
                                .types
                                .get(&i.type_id)
                                .is_some_and(|t| t.group_id == CAPSULE_GROUP_ID)
                    })
                    .unwrap_or(false);

                let (drone_sig, drone_state) = if is_player_drone {
                    let d_tid = drone_info.map(|d| d.0).unwrap_or(lite.type_id);
                    let d_sig = ctx
                        .sde
                        .types
                        .get(&d_tid)
                        .and_then(|t| t.default_attributes.get(&SIGNATURE_RADIUS).copied())
                        .unwrap_or(25.0);
                    let d_state = drone_info.map(|(_, act, tid, dps)| (act, tid, dps));
                    (d_sig, d_state)
                } else {
                    (0.0, None)
                };

                let (standings, is_low_sec_criminal, war_faction_id, owner_active_ship_id) =
                    if let Some(cid) = owner_cid {
                        let char_rec = snap.characters.get(&cid);
                        let s = char_rec.map(|c| c.standings.clone()).unwrap_or_default();
                        let sec = char_rec.map(|c| c.security_status).unwrap_or(0.0);
                        let wf = char_rec.and_then(|c| c.war_faction_id);
                        let osid = char_rec.map(|c| c.active_ship_id);
                        (s, sec <= sec_threshold || sec <= -5.0, wf, osid)
                    } else {
                        (HashMap::new(), false, None, None)
                    };

                out.push(RawCand {
                    cand_id,
                    position: lite.position,
                    is_player_drone,
                    is_capital,
                    sig_radius,
                    has_ewar,
                    has_logi,
                    drone_sig,
                    drone_state,
                    owner_cid,
                    standings,
                    is_low_sec_criminal,
                    war_faction_id,
                    is_capsule,
                    owner_active_ship_id,
                    is_active_player_ship,
                });
            }
            out
        });

        if raws.iter().any(|r| r.is_player_drone && r.owner_cid.is_none()) {
            let sys_view_opt = ctx.systems.get_handle(solar_system_id).map(|h| h.hydrated_view());
            let fallback_owners: HashMap<i64, i64> = sys_view_opt
                .as_ref()
                .map(|v| {
                    raws.iter()
                        .filter(|r| r.is_player_drone && r.owner_cid.is_none())
                        .filter_map(|r| {
                            v.active_drones_in_space
                                .get(&r.cand_id)
                                .map(|d| (r.cand_id, d.owner_char_id))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !fallback_owners.is_empty() {
                ctx.db.with_snapshot(|snap| {
                    for r in &mut raws {
                        if r.owner_cid.is_none() {
                            if let Some(&cid) = fallback_owners.get(&r.cand_id) {
                                r.owner_cid = Some(cid);
                                let char_rec = snap.characters.get(&cid);
                                r.standings = char_rec.map(|c| c.standings.clone()).unwrap_or_default();
                                let sec = char_rec.map(|c| c.security_status).unwrap_or(0.0);
                                r.is_low_sec_criminal = sec <= sec_threshold || sec <= -5.0;
                                r.war_faction_id = char_rec.and_then(|c| c.war_faction_id);
                                r.owner_active_ship_id = char_rec.map(|c| c.active_ship_id);
                            }
                        }
                    }
                });
            }
        }

        let owner_cid_set: HashSet<i64> = raws.iter().filter_map(|r| r.owner_cid).collect();
        let owner_cids: Vec<i64> = owner_cid_set.iter().copied().collect();

        let cw_flags: HashMap<i64, (bool, bool)> = if owner_cids.is_empty() {
            HashMap::new()
        } else if let Ok(cw) = ctx.crimewatch.read() {
            owner_cids
                .iter()
                .map(|&cid| {
                    let st = cw.states.get(&cid);
                    (
                        cid,
                        (
                            st.is_some_and(|s| s.is_criminal(now_unix)),
                            st.is_some_and(|s| s.is_suspect(now_unix)),
                        ),
                    )
                })
                .collect()
        } else {
            HashMap::new()
        };

        let disapproval_cids: HashSet<i64> = if owner_cids.is_empty() {
            HashSet::new()
        } else {
            ctx.db.with_snapshot(|snap| {
                let flags = &snap.combat_crimewatch_state.disapproval_flags;
                owner_cids
                    .iter()
                    .copied()
                    .filter(|cid| flags.get(cid).copied().is_some_and(|exp| now_unix < exp))
                    .collect()
            })
        };
        let active_sentry_origins: HashMap<i64, (i64, DVec3)> = if owner_cids.is_empty() {
            HashMap::new()
        } else {
            sys_handle
                .view()
                .sentry_gun_aggression
                .iter()
                .filter(|(&key_ship, st)| {
                    st.active_on_grid
                        && (st.offender_ship_id <= 0 || st.offender_ship_id == key_ship)
                })
                .map(|(&key_ship, st)| (key_ship, (st.offender_char_id, st.sentry_origin)))
                .collect()
        };

        let campaign_pirate_cids: HashMap<i64, bool> = owner_cids
            .iter()
            .map(|&cid| {
                (
                    cid,
                    crate::services::security_mgr::is_pilot_aligned_with_insurgency_pirate(
                        ctx,
                        solar_system_id,
                        cid,
                    ),
                )
            })
            .collect();

        raws.into_iter()
            .map(|r| {
                let owner = r.owner_cid.map(|cid| {
                    let (has_criminal_flag, has_suspect_flag) =
                        cw_flags.get(&cid).copied().unwrap_or((false, false));
                    let sentry_aggression_origin = if r.is_player_drone {
                        None
                    } else {
                        active_sentry_origins
                            .get(&r.cand_id)
                            .and_then(|&(offender_cid, origin)| {
                                if offender_cid <= 0 || offender_cid == cid {
                                    Some(origin)
                                } else {
                                    None
                                }
                            })
                    };
                    CandidateOwnerMeta {
                        standings: r.standings,
                        is_low_sec_criminal: r.is_low_sec_criminal,
                        war_faction_id: r.war_faction_id,
                        is_capsule: r.is_capsule,
                        owner_active_ship_id: r.owner_active_ship_id,
                        has_criminal_flag,
                        has_suspect_flag,
                        has_disapproval_flag: disapproval_cids.contains(&cid),
                        sentry_aggression_origin,
                        pilot_is_pirate: r
                            .war_faction_id
                            .is_some_and(crate::services::security_mgr::is_pirate_militia_faction),
                        pilot_is_campaign_pirate: campaign_pirate_cids
                            .get(&cid)
                            .copied()
                            .unwrap_or(false),
                        is_active_player_ship: r.is_active_player_ship,
                    }
                });
                PrecomputedCandidate {
                    cand_id: r.cand_id,
                    position: r.position,
                    is_player_drone: r.is_player_drone,
                    is_capital: r.is_capital,
                    sig_radius: r.sig_radius,
                    has_ewar: r.has_ewar,
                    has_logi: r.has_logi,
                    drone_sig: r.drone_sig,
                    drone_state: r.drone_state,
                    owner,
                }
            })
            .collect()
    };

    let cand_by_id: HashMap<i64, &PrecomputedCandidate> = precomputed_cands
        .iter()
        .map(|c| (c.cand_id, c))
        .collect();

    let mut active_npc_scram_targets: HashSet<i64> = HashSet::new();
    let mut dead_npcs_to_remove: Vec<i64> = Vec::new();
    let mut updated_npcs = Vec::new();
    let mut destroyed_in_call: HashSet<i64> = HashSet::new();
    let mut cached_c_stage = None;
    let mut cached_s_stage = None;
    let mut cached_sentry_disabled = None;

    let sim_elapsed_secs = if has_sleeper_sentry {
        sys_handle.sim_elapsed_secs()
    } else {
        0.0
    };
    let edencom_meta = has_edencom_npc.then(|| {
        std::sync::Arc::new(crate::combat::npc_ai_weapons_loot::EdencomHostilityMeta::collect(
            ctx,
            solar_system_id,
            &edencom_ball_ids,
        ))
    });

    let mut capital_ball_ids: HashSet<i64> = precomputed_cands
        .iter()
        .filter(|c| c.is_capital)
        .map(|c| c.cand_id)
        .collect();
    let mut missing_cap_lookup: Vec<i64> = Vec::new();
    for (&bid, lite) in &lite_balls {
        if let Some(t) = ctx.sde.types.get(&lite.type_id) {
            if crate::services::wormhole_pve_seeding::is_any_capital_group(t.group_id) {
                capital_ball_ids.insert(bid);
            }
        } else if !cand_by_id.contains_key(&bid) {
            missing_cap_lookup.push(bid);
        }
    }
    if !missing_cap_lookup.is_empty() {
        ctx.db.with_snapshot(|snap| {
            for bid in missing_cap_lookup {
                if let Some(item) = snap.items.get(&bid) {
                    if let Some(t) = ctx.sde.types.get(&item.type_id) {
                        if crate::services::wormhole_pve_seeding::is_any_capital_group(t.group_id)
                        {
                            capital_ball_ids.insert(bid);
                        }
                    }
                }
            }
        });
    }

    let mut target_sig_radii: HashMap<i64, f64> = HashMap::with_capacity(lite_balls.len());
    for (&bid, lite) in &lite_balls {
        let (cs_sig_opt, base_sig_opt) = view_sigs.get(&bid).copied().unwrap_or((None, None));
        let eff_sig = if base_sig_opt.is_some() {
            cs_sig_opt.unwrap_or(40.0)
        } else {
            let raw_sde = cand_by_id
                .get(&bid)
                .map(|c| c.sig_radius)
                .filter(|&s| s > 0.0)
                .or_else(|| {
                    ctx.sde
                        .types
                        .get(&lite.type_id)
                        .and_then(|t| {
                            t.default_attributes
                                .get(&eve_sde::attr_ids::SIGNATURE_RADIUS)
                                .copied()
                        })
                        .filter(|&s| s > 0.0)
                })
                .unwrap_or(lite.radius.max(40.0));
            ctx.effective_target_signature_radius(bid, cs_sig_opt.unwrap_or(raw_sde))
        };
        target_sig_radii.insert(bid, eff_sig.max(1.0));
    }
    let target_sig_radii = std::sync::Arc::new(target_sig_radii);

    let mut group_peer_ids_by_group: HashMap<u32, Vec<i64>> = HashMap::new();
    for n in &npcs_in_sys {
        if !dead_npc_set.contains(&n.ball_id) {
            group_peer_ids_by_group
                .entry(n.spawn_group_id)
                .or_default()
                .push(n.ball_id);
        }
    }

    let mut attacked_npc_ids: HashSet<i64> = HashSet::new();

    for npc_val in npcs_in_sys.drain(..) {
        let nid = npc_val.ball_id;
        if dead_npc_set.contains(&nid) || destroyed_in_call.contains(&nid) {
            dead_npcs_to_remove.push(nid);
            continue;
        }
        let Some(&npc_ball) = lite_balls.get(&nid) else {
            dead_npc_set.insert(nid);
            dead_npcs_to_remove.push(nid);
            continue;
        };
        let orig_npc = npc_val.clone();
        let mut npc = npc_val;

        if is_debugged {
            info!(
                target: "ai::behavior",
                npc_id = nid,
                solar_system_id,
                archetype = %npc.archetype,
                target_id = ?npc.target_id,
                "NPC behavior decision execution tick"
            );
        }

        let arch_kind = NpcArchetypeKind::parse(&npc.archetype);
        if matches!(
            arch_kind,
            NpcArchetypeKind::TransmissionRelay | NpcArchetypeKind::GmLogiSoak
        ) || npc.type_id == TRANSMISSION_RELAY_TYPE_ID
            || npc_ball.mode_is_warp
        {
            if npc_ball.mode_is_warp && npc.target_id.is_some() {
                npc.target_id = None;
                updated_npcs.push((nid, npc));
            }
            continue;
        }

        let is_empire_sentry = is_empire_sentry_npc(ctx, &npc);
        if is_empire_sentry
            && *cached_sentry_disabled.get_or_insert_with(|| {
                crate::services::combat_npc_police::is_sentry_disabled_by_corruption(
                    ctx,
                    solar_system_id,
                )
            })
        {
            npc.aggression_threat.clear();
            npc.threat_table.clear();
            if npc.target_id.is_some() {
                npc.target_id = None;
                npc.entropic_cycles = 0;
            }
            if npc != orig_npc {
                updated_npcs.push((nid, npc));
            }
            continue;
        }

        // 0. Sleeper spawn leash (`feat:npc.sleeper-capacitor-immunity-and-leash`):
        // Pulling a Sleeper > 200 km from its spawn position triggers immediate teleport back to spawn.
        if matches!(
            arch_kind,
            NpcArchetypeKind::Sleeper | NpcArchetypeKind::PochvenHypnosianSleeper
        ) && npc_ball.position.distance(npc.spawn_position) > 200_000.0
        {
            sys_handle.try_set_ball_position(nid, npc.spawn_position);
            continue;
        }

        // 1. Remote Repair (`feat:npc.npc-remote-repair`, `feat:npc.sleepers`):
        // If not ECM-jammed, repair damaged fellow NPCs in the same `spawn_group_id` within `remote_rep_range`.
        if !npc.ecm_jammed && (npc.remote_shield_rep > 0.0 || npc.remote_armor_rep > 0.0) {
            if let Some(peers) = group_peer_ids_by_group.get(&npc.spawn_group_id) {
                let peers_in_range: Vec<i64> = peers
                    .iter()
                    .copied()
                    .filter(|&pid| {
                        pid != nid
                            && !destroyed_in_call.contains(&pid)
                            && lite_balls
                                .get(&pid)
                                .is_some_and(|pb| npc_ball.position.distance(pb.position) <= npc.remote_rep_range)
                    })
                    .collect();
                if !peers_in_range.is_empty() {
                    if let Err(err) = sys_handle.apply_npc_remote_repairs_sync(
                        peers_in_range,
                        npc.remote_shield_rep,
                        npc.remote_armor_rep,
                    ) {
                        tracing::warn!(
                            solar_system_id,
                            npc_ball_id = nid,
                            error = %err,
                            "step_extended_npc_ai_sync: ApplyNpcRemoteRepairs failed"
                        );
                    }
                }
            }
        }

        // 2. Target Selection & Switching (`feat:npc.npc-target-switching`, `feat:npc.npc-standings-aggression`):
        for (&tid, &threat) in &npc.threat_table {
            npc.aggression_threat.entry(tid).or_insert(threat);
        }
        // Prune any targets in `aggression_threat` / `threat_table` that are no longer on grid (> 150 km, or > 250 km / 500 km for sentries),
        // warped out (`MovementMode::Warp`), lost lock (`is_cloaked`), or destroyed (`structure_hp <= 0.0`).
        let max_engage_range = if npc.type_id == 79_507 || is_empire_sentry {
            npc.optimal_range.max(500_000.0)
        } else if matches!(
            arch_kind,
            NpcArchetypeKind::SleeperSentry | NpcArchetypeKind::ZarzakhGateGun
        ) {
            npc.optimal_range.max(250_000.0)
        } else {
            150_000.0
        };
        let valid_target = |tid: i64| -> bool {
            if destroyed_in_call.contains(&tid) {
                return false;
            }
            let Some(tb) = lite_balls.get(&tid) else {
                return false;
            };
            tb.position.distance(npc_ball.position) <= max_engage_range
                && !tb.mode_is_warp
                && !tb.is_cloaked_or_dead
        };
        if !npc.aggression_threat.is_empty() {
            npc.aggression_threat.retain(|&tid, _| valid_target(tid));
        }
        if !npc.threat_table.is_empty() {
            npc.threat_table.retain(|&tid, _| valid_target(tid));
        }
        if npc.target_id.is_some_and(|tid| !valid_target(tid)) {
            npc.target_id = None;
        }

        // Add any hostile ships or active player drones within grid aggro range that pass standings aggression check
        if !precomputed_cands.is_empty() {
            let is_police = arch_kind == NpcArchetypeKind::FactionPolice;
            let is_insurgency_pirate = arch_kind == NpcArchetypeKind::InsurgencyPirateRoamer;
            let is_insurgency_enforcer = arch_kind == NpcArchetypeKind::InsurgencyEnforcer;
            let is_ci_sentry = arch_kind == NpcArchetypeKind::CounterInsurgencySentry
                || npc.type_id == COUNTER_INSURGENCY_SENTRY_TYPE_ID;
            let is_ambush_tackler = arch_kind == NpcArchetypeKind::InsurgencyAmbushTackler;
            let is_ore_defender = arch_kind == NpcArchetypeKind::InsurgencyAmbushOreDefender;
            let is_ore_rorqual = npc.type_id == INSURGENCY_ORE_RORQUAL_TYPE_ID
                || arch_kind == NpcArchetypeKind::InsurgencyOreRorqual;
            let is_outpost_defender = arch_kind == NpcArchetypeKind::InsurgencyOutpostDefender;
            let is_navy = !is_empire_sentry
                && (arch_kind == NpcArchetypeKind::Navy
                    || (matches!(npc.faction_id, 500001..=500004)
                        && !is_ci_sentry
                        && !is_insurgency_enforcer
                        && !matches!(
                            arch_kind,
                            NpcArchetypeKind::BeltRat
                                | NpcArchetypeKind::Pirate
                                | NpcArchetypeKind::FactionPolice
                        )));
            let is_pirate = !is_empire_sentry
                && matches!(
                    arch_kind,
                    NpcArchetypeKind::BeltRat
                        | NpcArchetypeKind::Pirate
                        | NpcArchetypeKind::Officer
                        | NpcArchetypeKind::CloneSoldier
                        | NpcArchetypeKind::MorduCommander
                );
            let is_homefront_hostile = matches!(
                arch_kind,
                NpcArchetypeKind::HomefrontHostile
                    | NpcArchetypeKind::HomefrontProtecteeTarget
            );
            let is_edencom = arch_kind == NpcArchetypeKind::Edencom;
            let is_zarzakh_gun = arch_kind == NpcArchetypeKind::ZarzakhGateGun;
            let is_zarzakh_patrol = matches!(
                arch_kind,
                NpcArchetypeKind::ZarzakhPatrol | NpcArchetypeKind::OuterZarzakhPatrol
            );

            let max_acquire_range = if npc.type_id == COUNTER_INSURGENCY_SENTRY_TYPE_ID
                || is_empire_sentry
            {
                npc.optimal_range.max(500_000.0)
            } else if arch_kind == NpcArchetypeKind::SleeperSentry || is_zarzakh_gun {
                npc.optimal_range.max(250_000.0)
            } else if arch_kind == NpcArchetypeKind::Drifter {
                npc.optimal_range.max(100_000.0)
            } else {
                75_000.0
            };
            let max_range = max_acquire_range.min(max_engage_range);

            for cand in &precomputed_cands {
                let cand_id = cand.cand_id;
                if cand_id == nid || destroyed_in_call.contains(&cand_id) {
                    continue;
                }
                let dist = npc_ball.position.distance(cand.position);
                if dist > max_range {
                    continue;
                }

                if let Some(owner) = cand.owner.as_ref() {
                    // Capsules (pods) are never engaged by Faction Police, Empire Navy, Empire Sentry Guns, Insurgency Enforcers, or Counter-Insurgency Sentries
                    if (is_police || is_navy || is_insurgency_enforcer || is_ci_sentry || is_empire_sentry)
                        && owner.is_capsule
                    {
                        continue;
                    }
                    let standing = owner
                        .standings
                        .get(&(npc.faction_id as i64))
                        .copied()
                        .unwrap_or(0.0);
                    let is_criminal = owner.is_low_sec_criminal || owner.has_criminal_flag;
                    let pilot_is_same_pirate = if npc.faction_id != 0 {
                        owner.war_faction_id == Some(i64::from(npc.faction_id))
                    } else {
                        owner.pilot_is_campaign_pirate
                    };
                    let owner_already_threat = owner.owner_active_ship_id.is_some_and(|osid| {
                        npc.aggression_threat.contains_key(&osid) || npc.threat_table.contains_key(&osid)
                    });

                    let should_skip = if is_pirate || is_homefront_hostile {
                        false
                    } else if is_insurgency_pirate {
                        let c_stage = *cached_c_stage.get_or_insert_with(|| {
                            crate::services::insurgency_services::insurgency_system_corruption_stage(
                                ctx,
                                solar_system_id,
                            )
                        });
                        c_stage < 2 || pilot_is_same_pirate
                    } else if is_insurgency_enforcer {
                        let s_stage = *cached_s_stage.get_or_insert_with(|| {
                            crate::services::security_mgr::insurgency_system_suppression_stage(
                                ctx,
                                solar_system_id,
                            )
                        });
                        s_stage < 3 || !owner.pilot_is_pirate
                    } else if is_ci_sentry {
                        !owner.pilot_is_pirate && !owner.has_criminal_flag
                    } else if is_ambush_tackler {
                        pilot_is_same_pirate
                    } else if is_ore_defender {
                        !owner.pilot_is_pirate
                    } else if is_ore_rorqual {
                        true
                    } else if is_outpost_defender {
                        if npc.faction_id == 500_018 { !owner.pilot_is_pirate } else { pilot_is_same_pirate }
                    } else if is_zarzakh_gun {
                        !owner.has_criminal_flag && !owner.has_suspect_flag && !owner.has_disapproval_flag
                    } else if is_zarzakh_patrol {
                        owner.pilot_is_pirate && !owner.has_disapproval_flag
                    } else if is_navy {
                        standing > -5.0 && !is_criminal
                    } else if is_police {
                        !is_criminal && standing > -5.0
                    } else if is_empire_sentry {
                        // Gate/station Sentry Guns engage only active criminal timers or on-grid
                        // illegal aggressors on THIS sentry's 500 km grid (plus direct retaliation
                        // via `aggression_threat`), never off-grid aggressors, other sentry grids,
                        // reshipped ships, or non-criminal low sec-status / negative-standing pilots.
                        let on_this_sentry_grid = owner.sentry_aggression_origin.is_some_and(|origin| {
                            npc_ball.position.distance(origin) <= 500_000.0
                                && cand.position.distance(origin) <= 500_000.0
                        });
                        !owner.has_criminal_flag && !on_this_sentry_grid
                    } else if is_edencom {
                        standing >= 0.0 && !is_criminal
                    } else {
                        standing >= 5.0 && !is_criminal
                    };
                    if should_skip
                        && !owner_already_threat
                        && !npc.aggression_threat.contains_key(&cand_id)
                        && !npc.threat_table.contains_key(&cand_id)
                    {
                        continue;
                    }
                } else if !npc.aggression_threat.contains_key(&cand_id) && !npc.threat_table.contains_key(&cand_id) {
                    continue;
                }

                // DERIVED: threat weighting combines hull class/drone base, signature radius (attr 552), proximity, DPS, EWAR (1.5x), and logistics (1.3x).
                let sig_weight = (cand.sig_radius / 40.0).clamp(0.5, 5.0) * 10.0;
                let role_mult = if cand.has_ewar { 1.5 } else if cand.has_logi { 1.3 } else { 1.0 };
                let (drone_sig, drone_dps, drone_attacking) = if cand.is_player_drone {
                    let attacking = cand.drone_state.is_some_and(|(act, tid, _)| {
                        act == 1 && (tid.is_none() || tid == Some(npc.ball_id))
                    });
                    let d_dps = if attacking {
                        cand.drone_state.map(|(_, _, dps)| dps).unwrap_or(15.0)
                    } else {
                        0.0
                    };
                    (cand.drone_sig, d_dps, attacking)
                } else {
                    (0.0, 0.0, false)
                };
                let base_threat = if cand.is_capital {
                    if arch_kind == NpcArchetypeKind::Sleeper {
                        1_000.0
                    } else {
                        (200.0 + sig_weight) * role_mult
                    }
                } else if cand.is_player_drone {
                    let sig_bonus = (drone_sig / 25.0).clamp(0.5, 4.0) * 5.0;
                    if drone_attacking {
                        let prox_bonus = (10_000.0 / dist.max(500.0)).clamp(0.0, 20.0);
                        let dps_bonus = (drone_dps / 10.0).clamp(0.0, 25.0);
                        (140.0 + prox_bonus + sig_bonus + dps_bonus) * role_mult
                    } else {
                        (55.0 + sig_bonus * 0.5) * role_mult
                    }
                } else {
                    (100.0 + sig_weight) * role_mult
                };
                let entry = npc.aggression_threat.entry(cand_id).or_insert(base_threat);
                if cand.is_player_drone && !drone_attacking {
                    *entry = base_threat;
                } else if *entry < base_threat {
                    *entry = base_threat;
                }
            }
        }

        npc.threat_table = npc.aggression_threat.clone();

        // Pick highest-threat valid target on grid (breaking equal-threat ties deterministically by lowest ball ID)
        let next_target = npc
            .aggression_threat
            .iter()
            .max_by(|a, b| {
                a.1.partial_cmp(b.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.0.cmp(a.0))
            })
            .map(|(&tid, _)| tid);
        if npc.target_id != next_target {
            npc.entropic_cycles = 0;
        }
        npc.target_id = next_target;

        let Some(target_id) = npc.target_id else {
            if npc != orig_npc {
                updated_npcs.push((nid, npc));
            }
            continue;
        };
        let Some(&target_ball) = lite_balls.get(&target_id) else {
            npc.target_id = None;
            if npc != orig_npc {
                updated_npcs.push((nid, npc));
            }
            continue;
        };
        let dist = npc_ball.position.distance(target_ball.position);

        // 3. Preload weapon runtime & checks outside Ballpark write lock (`#1396` / lock-order rule),
        // then apply NPC EWAR & Archetype Weapon Application synchronously on Ballpark.
        let is_capital_target = capital_ball_ids.contains(&target_id);
        let sleeper_sentry_can_fire = if arch_kind == NpcArchetypeKind::SleeperSentry {
            let interval_s =
                crate::combat::npc_ai::compute_sleeper_sentry_interval_s(ctx, npc.type_id);
            dist <= npc.optimal_range
                && crate::services::wormhole_pve_escalations::can_sentry_fire_and_record(
                    ctx,
                    nid,
                    interval_s,
                    sim_elapsed_secs,
                )
        } else {
            false
        };
        attacked_npc_ids.insert(nid);
        let mut weapon_rt =
            crate::combat::npc_ai_weapons_loot::take_or_init_extended_npc_weapon_runtime(
                ctx,
                solar_system_id,
                &npc,
            );
        let atk_out = match sys_handle.execute_extended_npc_attack_sync(
            crate::system_actor::ExtendedNpcAttackActorInput {
                sde: std::sync::Arc::clone(&ctx.sde),
                mechanic_rng: std::sync::Arc::clone(&ctx.mechanic_rng),
                npc,
                weapon_rt,
                target_id,
                target_radius: target_ball.radius,
                dist,
                target_sig_radii: std::sync::Arc::clone(&target_sig_radii),
                is_capital_target,
                sleeper_sentry_can_fire,
                edencom_meta: edencom_meta.as_ref().map(std::sync::Arc::clone),
                destroyed_in_call: destroyed_in_call.clone(),
                target_already_scrammed: active_npc_scram_targets.contains(&target_id),
            },
        ) {
            Ok(out) => out,
            Err(err) => {
                tracing::warn!(
                    solar_system_id,
                    npc_ball_id = nid,
                    target_id,
                    error = %err,
                    "step_extended_npc_ai_sync: ExecuteExtendedNpcAttack failed"
                );
                continue;
            }
        };
        npc = atk_out.npc;
        weapon_rt = atk_out.weapon_rt;
        let destroyed_in_tick = atk_out.destroyed_in_tick;
        let homefront_damage_events = atk_out.homefront_damage_events;
        if atk_out.scrammed_target {
            active_npc_scram_targets.insert(target_id);
        }
        let did_aggress = atk_out.did_aggress;
        if !destroyed_in_call.contains(&nid) {
            crate::combat::npc_ai_weapons_loot::store_extended_npc_weapon_runtime(
                ctx,
                solar_system_id,
                nid,
                weapon_rt,
            );
        }
        for (atk_id, dst_id, app) in homefront_damage_events {
            crate::services::pve_homefront_sites::on_homefront_combat_damage_event_sync(
                ctx, None, atk_id, dst_id, app,
            );
        }
        if !destroyed_in_tick.is_empty() {
            for &(_, did, _) in &destroyed_in_tick {
                destroyed_in_call.insert(did);
            }
            crate::combat::npc_ai::handle_npc_ai_ball_destructions(ctx, solar_system_id, destroyed_in_tick);
        }
        if did_aggress {
            let may_be_player_ship = cand_by_id
                .get(&target_id)
                .and_then(|c| c.owner.as_ref())
                .is_none_or(|o| o.is_active_player_ship);
            if may_be_player_ship {
                let now_u = ctx.now_unix();
                let min_fresh = now_u.saturating_add(crate::sp6_lifecycle::NPC_TIMER_SECS.saturating_sub(5));
                if let Some(target_char_id) = ctx.db.with_snapshot(|snap| {
                    let cid = snap
                        .characters
                        .character_by_active_ship(target_id)
                        .map(|c| c.character_id)?;
                    if snap.sp6_lifecycle.disconnected_ships.get(&cid).is_some_and(|d| !d.removed_from_space) {
                        return None;
                    }
                    let sp_u = snap.sp6_lifecycle.npc_timers_until.get(&cid).copied().unwrap_or(0);
                    (snap.sp6_lifecycle.safe_logoffs.contains_key(&cid) || sp_u < min_fresh).then_some(cid)
                }) {
                    crate::sp6_lifecycle::record_npc_aggression_timer(ctx, target_char_id, now_u);
                }
            }
        }

        if npc != orig_npc {
            updated_npcs.push((nid, npc));
        }
    }

    let expired_npc_scram_targets: Vec<i64> = prev_npc_scram_targets
        .into_iter()
        .filter(|tid| !active_npc_scram_targets.contains(tid))
        .collect();
    if !expired_npc_scram_targets.is_empty() {
        if let Err(err) = sys_handle.clear_npc_scram_targets_sync(expired_npc_scram_targets) {
            tracing::warn!(
                solar_system_id,
                error = %err,
                "step_extended_npc_ai_sync: ClearNpcScramTargets failed"
            );
        }
    }

    let cleared_ids: Vec<i64> = dead_npcs_to_remove
        .iter()
        .copied()
        .chain(destroyed_in_call.iter().copied())
        .collect();
    let need_scram_write = !active_npc_scram_targets.is_empty() || has_scram;
    if !dead_npcs_to_remove.is_empty() || !updated_npcs.is_empty() {
        commit_extended_npc_ai_step(
            ctx,
            solar_system_id,
            &dead_npcs_to_remove,
            updated_npcs
                .into_iter()
                .filter(|(nid, _)| !destroyed_in_call.contains(nid)),
        );
    }
    if need_scram_write {
        ctx.systems
            .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
                part.npc_scrambled_ships = active_npc_scram_targets;
            });
    }
    if !cleared_ids.is_empty() || has_system_weapon_runtime || !attacked_npc_ids.is_empty() {
        crate::combat::npc_ai_weapons_loot::finalize_system_weapon_runtime_step(
            ctx,
            solar_system_id,
            &cleared_ids,
            &destroyed_in_call,
            &attacked_npc_ids,
        );
    }
}

/// Accumulates threat against an NPC (`npc_ball_id`) from `attacker_ball_id` based on
/// weapon damage dealt, EWAR application (`1.5x` weight), remote logistics (`1.3x` weight),
/// and the attacker's signature radius (`attr 552`) (`feat:npc.npc-target-switching`).
pub fn record_npc_threat_event(
    ctx: &ServerContext,
    npc_ball_id: i64,
    attacker_ball_id: i64,
    damage_dealt: f64,
    is_ewar: bool,
    is_logistics: bool,
) {
    record_npc_threat_event_with_attacker_char(
        ctx,
        npc_ball_id,
        attacker_ball_id,
        None,
        damage_dealt,
        is_ewar,
        is_logistics,
    );
}

/// Variant of [`record_npc_threat_event`] that accepts an already-resolved `attacker_char_opt`
/// when the combat call site knows the character ID, avoiding a character-table lookup.
pub(crate) fn record_npc_threat_event_with_attacker_char(
    ctx: &ServerContext,
    npc_ball_id: i64,
    attacker_ball_id: i64,
    attacker_char_opt: Option<i64>,
    damage_dealt: f64,
    is_ewar: bool,
    is_logistics: bool,
) {
    let (sig_radius, attacker_char_opt) = ctx.db.with_snapshot(|snap| {
        let sig = snap
            .items
            .get(&attacker_ball_id)
            .and_then(|i| ctx.sde.types.get(&i.type_id))
            .and_then(|t| t.default_attributes.get(&SIGNATURE_RADIUS).copied())
            .unwrap_or(40.0);
        let char_opt = attacker_char_opt.or_else(|| {
            snap.characters
                .character_by_active_ship(attacker_ball_id)
                .map(|c| c.character_id)
                .or_else(|| {
                    snap.items
                        .get(&attacker_ball_id)
                        .map(|i| i.owner_id)
                        .filter(|&cid| snap.characters.contains_key(&cid))
                })
        });
        (sig, char_opt)
    });
    // DERIVED: signature radius bonus relative to 40m baseline; EWAR 1.5x and logistics 1.3x multipliers.
    let sig_weight = (sig_radius / 40.0).clamp(0.5, 5.0) * 10.0;
    let role_mult = if is_ewar { 1.5 } else if is_logistics { 1.3 } else { 1.0 };
    let delta = (damage_dealt.max(if is_ewar || is_logistics { 120.0 } else { 0.0 }) + sig_weight) * role_mult;
    let mining_sys_opt = [npc_ball_id, npc_ball_id - 1_000_000, npc_ball_id - 2_000_000].into_iter()
        .find_map(|id| ctx.living_world.get_convoy(id))
        .filter(|c| c.archetype == crate::living_world::NpcArchetype::MiningOp).map(|c| c.current_system_id);
    if let Some(sys_id) = mining_sys_opt {
        mutate_extended_npcs_in_system(ctx, sys_id, move |npc| {
            if NpcArchetypeKind::parse(&npc.archetype) == NpcArchetypeKind::Navy {
                let entry = npc.aggression_threat.entry(attacker_ball_id).or_insert(100.0);
                *entry += delta;
                npc.threat_table.insert(attacker_ball_id, *entry);
            }
        });
    }
    let relay_sys_opt = mutate_extended_npc_any_system(ctx, npc_ball_id, move |npc| {
        let arch = NpcArchetypeKind::parse(&npc.archetype);
        if arch == NpcArchetypeKind::TransmissionRelay || npc.type_id == TRANSMISSION_RELAY_TYPE_ID
        {
            return Some(npc.solar_system_id);
        }
        if arch == NpcArchetypeKind::Drifter
            && npc.drifter_overshield_hp > 0.0
            && damage_dealt > 0.0
        {
            npc.drifter_overshield_hp = (npc.drifter_overshield_hp - damage_dealt).max(0.0);
        }
        let entry = npc.aggression_threat.entry(attacker_ball_id).or_insert(100.0);
        *entry += delta;
        npc.threat_table.insert(attacker_ball_id, *entry);
        None
    })
    .flatten();
    if damage_dealt.is_finite() && damage_dealt > 0.0 && !is_ewar && !is_logistics {
        crate::services::pve_homefront_sites::on_homefront_combat_damage_event_sync(
            ctx,
            attacker_char_opt,
            attacker_ball_id,
            npc_ball_id,
            damage_dealt,
        );
    }
    if let Some(relay_sys) = relay_sys_opt {
        let _ = crate::services::wormhole_pve_escalations::on_decloaked_relay_attacked_sync(
            ctx,
            relay_sys,
            npc_ball_id,
        );
    }
}

pub async fn step_extended_npc_ai(ctx: &ServerContext, solar_system_id: u32) {
    step_extended_npc_ai_sync(ctx, solar_system_id);
}

/// Queues an NPC bounty kill into the 20-minute (`1,200s`) bounty tick accumulator (`feat:combat.bounty-payout-npc`)
/// and drops archetype-specific loot (Clone Soldier tags, Officer modules, Sleeper blue loot, Hauler minerals).
pub async fn destroy_specialized_npc_and_queue_bounty(
    ctx: &ServerContext,
    solar_system_id: u32,
    npc_ball_id: i64,
    killer_char_id: i64,
) -> (i64, f64, Vec<u32>) {
    destroy_specialized_npc_with_hint(ctx, solar_system_id, npc_ball_id, killer_char_id, None).await
}

pub async fn destroy_specialized_npc_with_hint(
    ctx: &ServerContext,
    solar_system_id: u32,
    npc_ball_id: i64,
    killer_char_id: i64,
    hint: Option<(u32, DVec3)>,
) -> (i64, f64, Vec<u32>) {
    Box::pin(destroy_specialized_npc_with_hint_inner(
        ctx,
        solar_system_id,
        npc_ball_id,
        killer_char_id,
        hint,
    ))
    .await
}

async fn destroy_specialized_npc_with_hint_inner(
    ctx: &ServerContext,
    solar_system_id: u32,
    npc_ball_id: i64,
    killer_char_id: i64,
    hint: Option<(u32, DVec3)>,
) -> (i64, f64, Vec<u32>) {
    let sys_handle_opt = ctx.systems.get_handle(solar_system_id);
    let ball_opt = match sys_handle_opt.as_ref() {
        Some(sys_handle) => sys_handle
            .get_ball_snapshot(npc_ball_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b),
        None => None,
    };
    let pos = ball_opt
        .as_ref()
        .map(|b| b.position)
        .or_else(|| hint.map(|(_, p)| p))
        .unwrap_or(DVec3::ZERO);
    if let Some(ref sys_handle) = sys_handle_opt {
        let _ = sys_handle.remove_ball(npc_ball_id).await;
    }
    crate::services::notify_emitters_fleet_combat::clear_destroyed_target_tag(ctx, npc_ball_id);

    let npc_opt = remove_extended_npc(ctx, solar_system_id, npc_ball_id).or_else(|| {
        ctx.systems
            .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
                part.destroyed_npc_cache.remove(&npc_ball_id)
            })
    });
    crate::combat::npc_ai_weapons_loot::clear_extended_npc_weapon_runtime(
        ctx,
        solar_system_id,
        &[npc_ball_id],
    );
    let convoy_opt = ctx.living_world.get_convoy(npc_ball_id);
    let mining_hauler_convoy = convoy_opt.is_none().then(|| ctx.living_world.get_mining_hauler_convoy(npc_ball_id)).flatten();
    let had_tracked_npc = npc_opt.is_some() || convoy_opt.is_some() || mining_hauler_convoy.is_some();
    let sde_bounty = |tid: u32| -> f64 {
        ctx.sde.types.get(&tid).and_then(|t| t.default_attributes.get(&481).copied()).unwrap_or(0.0)
    };
    let (archetype, bounty_isk, tag_drop_opt, npc_type_id, faction_id, custom_loot, npc_item_owner_opt) = match npc_opt {
        Some(n) => (n.archetype, n.bounty_isk, n.tag_drop_type_id, Some(n.type_id), n.faction_id, n.custom_cargo_loot, None),
        None => {
            if let Some(ref conv) = convoy_opt {
                ("Hauler".to_string(), sde_bounty(conv.ship_type_id), None, Some(conv.ship_type_id), 500_001, Some((conv.cargo_type_id, conv.cargo_quantity as i64)), None)
            } else if mining_hauler_convoy.is_some() {
                let tid = ball_opt.as_ref().map(|b| b.type_id).or_else(|| hint.map(|(t, _)| t)).unwrap_or(648);
                let cargo = ctx.db.with_mut_snapshot(|snap| {
                    let found = snap.items.iter().find(|(_, i)| i.location_id == npc_ball_id && i.flag == InventoryFlag::Cargo && i.quantity > 0).map(|(&id, i)| (id, i.type_id, i.quantity as i64));
                    if let Some((id, _, _)) = found { snap.items.remove(&id); }
                    found.map(|(_, t, q)| (t, q))
                });
                ("Hauler".to_string(), sde_bounty(tid), None, Some(tid), 500_001, cargo, None)
            } else {
                let item_info = ctx.db.with_snapshot(|snap| {
                    snap.get_any_item(npc_ball_id)
                        .map(|i| (i.type_id, (i.owner_id > 0).then_some(i.owner_id)))
                });
                let tid = ball_opt
                    .as_ref()
                    .map(|b| b.type_id)
                    .or_else(|| hint.map(|(t, _)| t))
                    .or_else(|| item_info.map(|(t, _)| t));
                ("BeltRat".to_string(), tid.map(sde_bounty).unwrap_or(0.0), None, tid, 0, None, item_info.and_then(|(_, o)| o))
            }
        }
    };
    let effective_custom_loot = custom_loot.or_else(|| {
        convoy_opt.as_ref().map(|c| (c.cargo_type_id, c.cargo_quantity as i64))
    });
    if npc_type_id == Some(41_589) || archetype == "TransmissionRelay" {
        let _ = crate::services::wormhole_pve_escalations::on_decloaked_relay_attacked_sync(
            ctx,
            solar_system_id,
            npc_ball_id,
        );
    }
    if convoy_opt.is_some() {
        ctx.living_world.mark_convoy_destroyed(npc_ball_id);
    }
    if let Some(tid) = npc_type_id {
        crate::services::sov_gameplay::on_space_entity_destroyed_ext(
            ctx,
            solar_system_id,
            (killer_char_id > 0).then_some(killer_char_id),
            npc_ball_id,
            tid,
            had_tracked_npc,
        );
    }
    if archetype == "CloneSoldier" {
        let until = ctx.now_unix().saturating_add(1_200);
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .clone_soldier_cooldown_until
                .insert(solar_system_id, until);
        });
    }

    let effective_bounty = if solar_system_id >= 31_000_000 || archetype == "Sleeper" {
        0.0
    } else {
        let inc_mult = crate::services::pve_special_sites::get_incursion_effects_for_system(ctx, solar_system_id)
            .map(|e| (1.0 - e.bounty_penalty).clamp(0.0, 1.0))
            .unwrap_or(1.0);
        bounty_isk * inc_mult
    };

    if npc_type_id == Some(crate::services::pve_fob_observatory::WORLD_ARK_BOSS_TYPE_ID) {
        crate::services::pve_fob_observatory::on_world_ark_boss_killed(ctx, solar_system_id, killer_char_id).await;
    }

    crate::combat::crimewatch::credit_specialized_npc_bounty_and_sec_status(
        ctx,
        solar_system_id,
        npc_ball_id,
        killer_char_id,
        effective_bounty,
    );
    if killer_char_id > 0 {
        if let Some(tid) = npc_type_id {
            let _ = crate::services::agents_missions::agents_standings_arcs::apply_npc_kill_faction_standing_loss(
                ctx,
                solar_system_id,
                killer_char_id,
                tid,
                (faction_id > 0).then_some(faction_id),
                npc_item_owner_opt,
                ctx.now_unix(),
            );
        }
        crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(ctx, killer_char_id, &["DamageNPCShips", "DestroyNPCShips"], 1, Some(solar_system_id as i64));
    }

    let wreck_type_id = crate::combat::npc_ai_weapons_loot::resolve_npc_wreck_type_id(
        &ctx.sde,
        npc_type_id,
        Some(archetype.as_str()),
    );

    let mut dropped_types = Vec::new();
    if let Some(tag_tid) = tag_drop_opt {
        dropped_types.push(tag_tid);
    }
    if let Some((custom_tid, _)) = effective_custom_loot {
        if !dropped_types.contains(&custom_tid) {
            dropped_types.push(custom_tid);
        }
    }

    // Query SDE type materials and dogma attributes
    if let Some(tid) = npc_type_id {
        if let Some(mats) = ctx.sde.type_materials.get(&tid) {
            for m in mats {
                if !dropped_types.contains(&m.material_type_id) {
                    dropped_types.push(m.material_type_id);
                }
            }
        }
    }

    let sde_type = npc_type_id.and_then(|tid| ctx.sde.types.get(&tid));
    let effective_faction = sde_type
        .and_then(|t| t.faction_id)
        .or(if faction_id > 0 { Some(faction_id) } else { None });

    // Derive salvage and loot dynamically from SDE queries (ctx.sde.types, ctx.sde.groups, ctx.sde.npc_factions)
    match archetype.as_str() {
        "PochvenHypnosianSleeper" => {
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(_, t)| t.name == "Interstellar Navigation Logs") {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
        "Drifter" if npc_type_id == Some(37_473) => {
            for &tid in &[30_747_u32, 30_744_u32, 30_259_u32] {
                if ctx.sde.types.contains_key(&tid) && !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
        "Sleeper" => {
            let comp_gid = ctx
                .sde
                .groups
                .iter()
                .find(|(_, g)| g.name == "Sleeper Components")
                .map(|(&gid, _)| gid)
                .unwrap_or(880);
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(&id, t)| {
                t.group_id == comp_gid && (id == 30744 || t.name == "Neural Network Analyzer")
            }) {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
            let anc_gid = ctx
                .sde
                .groups
                .iter()
                .find(|(_, g)| g.name == "Ancient Salvage")
                .map(|(&gid, _)| gid)
                .unwrap_or(966);
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(&id, t)| {
                t.group_id == anc_gid && (id == 30259 || t.name == "Melted Nanoribbons")
            }) {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
        "Officer" | "MorduCommander" => {
            if let Some(tid) = npc_type_id
                .and_then(|ntid| crate::services::combat_crimewatch::combat_npc_encounters::resolve_officer_or_commander_sde_drop(ctx, ntid))
                .map(|(tid, _)| tid)
                .or_else(|| {
                    ctx.sde
                        .types
                        .iter()
                        .find(|(&id, t)| id == 14254 || (t.group_id == 52 && t.name.contains("Cormack")))
                        .map(|(&tid, _)| tid)
                })
            {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
        "Hauler" => {
            if let Some(ref conv) = convoy_opt {
                if !dropped_types.contains(&conv.cargo_type_id) { dropped_types.push(conv.cargo_type_id); }
            } else if let Some((custom_tid, _)) = custom_loot {
                if !dropped_types.contains(&custom_tid) { dropped_types.push(custom_tid); }
            }
            for tid in [34u32, 35, 36, 3828] {
                if !dropped_types.contains(&tid) { dropped_types.push(tid); }
            }
        }
        "RogueDrone" => {
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(&id, t)| {
                id == 11732 || t.name.contains("Drone Alloy") || t.name == "Sheen Compound"
            }) {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
        "Triglavian" => {
            let data_gid = ctx
                .sde
                .groups
                .iter()
                .find(|(_, g)| g.name == "Triglavian Data")
                .map(|(&gid, _)| gid)
                .unwrap_or(1995);
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(&id, t)| {
                id == 48121 || t.name == "Triglavian Survey Database" || (t.group_id == data_gid && t.name.contains("Survey Database"))
            }) {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
            let mat_gid = ctx
                .sde
                .groups
                .iter()
                .find(|(_, g)| g.name == "Abyssal Materials")
                .map(|(&gid, _)| gid)
                .unwrap_or(1996);
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(&id, t)| {
                id == 48112 || t.name == "Zero-Point Condensate" || (t.group_id == mat_gid && t.name.contains("Zero-Point"))
            }) {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
        "EDENCOM" | "Edencom" => {
            let salvage_gid = ctx
                .sde
                .groups
                .iter()
                .find(|(_, g)| g.name == "Salvaged Materials")
                .map(|(&gid, _)| gid)
                .unwrap_or(754);
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(_, t)| {
                t.group_id == salvage_gid && t.name == "Alloyed Tritanium Bar"
            }) {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
        _ => {
            let salvage_gid = ctx
                .sde
                .groups
                .iter()
                .find(|(_, g)| g.name == "Salvaged Materials")
                .map(|(&gid, _)| gid)
                .unwrap_or(754);
            let faction_name = effective_faction
                .and_then(|fid| ctx.sde.npc_factions.get(&fid).map(|f| f.name.as_str()))
                .unwrap_or("");
            let salvage_name = if faction_name.contains("Caldari") || faction_name.contains("Guristas") {
                "Alloyed Tritanium Bar"
            } else if faction_name.contains("Minmatar") || faction_name.contains("Angel") {
                "Armor Plates"
            } else if faction_name.contains("Amarr") || faction_name.contains("Blood") || faction_name.contains("Sansha") {
                "Burned Logic Circuit"
            } else if faction_name.contains("Gallente") || faction_name.contains("Serpentis") {
                "Artificial Neural Network"
            } else {
                "Metal Scraps"
            };
            if let Some((&tid, _)) = ctx.sde.types.iter().find(|(_, t)| {
                (t.group_id == salvage_gid && t.name == salvage_name) || t.name == salvage_name
            }) {
                if !dropped_types.contains(&tid) {
                    dropped_types.push(tid);
                }
            }
        }
    }

    let mut ammo_qty_override: Option<(u32, i32)> = None;
    if !matches!(archetype.as_str(), "TransmissionRelay" | "Hauler") {
        if let Some(tid) = npc_type_id {
            let (profile, _) = crate::combat::npc_ai_weapons_loot::inspect_npc_sde_profile(
                &ctx.sde,
                tid,
                Some(bounty_isk),
                effective_faction.unwrap_or(0),
            );
            if let Some((ammo_tid, ammo_qty)) =
                crate::combat::npc_ai_weapons_loot::resolve_npc_weapon_ammo_loot(
                    &ctx.sde,
                    Some(tid),
                    &profile,
                    effective_faction,
                )
            {
                if !dropped_types.contains(&ammo_tid) {
                    dropped_types.push(ammo_tid);
                }
                ammo_qty_override = Some((ammo_tid, ammo_qty));
            }
        }
    }

    let loot_entries: Vec<(u32, i32, bool)> = dropped_types
        .iter()
        .map(|&ltid| {
            let is_bpc = matches!(ltid, 33817 | 33819 | 33821);
            let qty = if let Some((_, custom_qty)) = effective_custom_loot.filter(|(t, _)| *t == ltid) {
                eve_proto::ItemQty::try_from_i64(custom_qty.max(1))
                    .and_then(eve_proto::ItemQty::try_into_stack_i32)
                    .unwrap_or(i32::MAX)
            } else if let Some(ref conv) = convoy_opt {
                if conv.cargo_type_id == ltid {
                    conv.cargo_quantity.max(1)
                } else if ltid == 34 || ltid == 35 {
                    50_000
                } else {
                    1
                }
            } else if let Some((_, ammo_qty)) = ammo_qty_override.filter(|(t, _)| *t == ltid) {
                ammo_qty
            } else if ltid == 34 || ltid == 35 {
                50_000
            } else {
                1
            };
            (ltid, qty, is_bpc)
        })
        .collect();
    let now_unix = ctx.now_unix();
    let wreck_id = ctx.db.with_mut_snapshot(|snap| {
        crate::combat::npc_ai::spawn_npc_wreck_and_loot_in_snap(
            snap,
            solar_system_id,
            killer_char_id,
            pos,
            now_unix,
            wreck_type_id,
            &loot_entries,
        )
    });

    if let Some(ref sys_handle) = sys_handle_opt {
        let wreck_sde = ctx.sde.types.get(&wreck_type_id);
        let _ = sys_handle
            .spawn_ball_with_meta(
                Ball {
                    id: wreck_id,
                    type_id: wreck_type_id,
                    position: pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 50_000.0,
                    radius: 30.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                ctx.build_type_combat_state(wreck_type_id),
                eve_destiny::SlimItemMeta {
                    group_id: wreck_sde.map(|t| t.group_id).unwrap_or(186),
                    category_id: wreck_sde.map(|t| t.category_id).unwrap_or(2),
                    owner_id: killer_char_id,
                    char_id: None,
                    corp_id: -1,
                    alliance_id: -1,
                    security_status: 0.0,
                    is_cloaked: false,
                    name: wreck_sde.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                    ..Default::default()
                },
            )
            .await;
    }
    crate::services::combat_crimewatch::combat_wrecks_killmails::register_container_lifetime(
        ctx,
        wreck_id,
        solar_system_id,
        wreck_type_id,
        killer_char_id,
        now_unix,
        false,
    );

    // Check if `npc_ball_id` was an encounter wave trigger (`feat:npc.npc-spawn-encounter`)
    crate::services::agents_missions::on_mission_npc_destroyed_core(
        &ctx.db,
        solar_system_id,
        npc_ball_id,
        (killer_char_id > 0).then_some(killer_char_id),
    );
    crate::services::space_mining_harvest::on_wormhole_ore_guard_destroyed_db(&ctx.db, npc_ball_id);
    crate::services::combat_crimewatch::combat_npc_encounters::step_encounter_wave_on_kill(ctx, solar_system_id, npc_ball_id, pos).await;

    // PvE exploration sites & escalations: progress waves, clear sites, roll escalations (`feat:pve.escalations`, `feat:pve.expeditions`)
    crate::services::pve_exploration::handle_pve_site_npc_destruction(ctx, solar_system_id, npc_ball_id, killer_char_id).await;

    // Multi-room dungeon runtime triggers (`OnKill`, gate unlocks, wave spawns, completion) (`feat:pve.dungeon-system`)
    crate::services::pve_dungeon_runtime::on_dungeon_npc_killed(ctx, solar_system_id, npc_ball_id, killer_char_id).await;

    crate::services::combat_crimewatch::combat_npc_encounters::record_npc_kill_progression(ctx, killer_char_id, npc_type_id);

    (wreck_id, effective_bounty, dropped_types)
}

pub(crate) fn apply_zarzakh_gate_gun_ewar(
    sde: &eve_sde::SdeRegistry,
    npc_type_id: u32,
    bp: &mut eve_destiny::Ballpark,
    target_id: i64,
    target_radius: f64,
    dist: f64,
) {
    let gun_type = sde.types.get(&npc_type_id).or_else(|| sde.types.get(&79_183));
    let attr = |aid: u16, def: f64| {
        gun_type
            .and_then(|t| t.default_attributes.get(&aid).copied())
            .unwrap_or(def)
    };
    let tp_range = attr(2524, 250_000.0);
    let tp_sig_pct = attr(554, 50.0);
    let ecm_range = attr(2532, 75_000.0);
    let ecm_dur_s = (attr(2822, 15_000.0) / 1_000.0).max(5.0);
    if dist <= tp_range {
        if let Some(t_cs) = bp.combat_states.get_mut(&target_id) {
            if t_cs.base_signature_radius.is_none() {
                t_cs.base_signature_radius = Some(if t_cs.signature_radius > 0.0 {
                    t_cs.signature_radius
                } else {
                    target_radius.max(35.0)
                });
            }
            t_cs.tp_sig_multiplier = Some(1.0 + tp_sig_pct / 100.0);
        }
        bp.recompute_ball_attributes(target_id);
    }
    if dist <= ecm_range && ecm_dur_s > 0.0 {
        bp.apply_ecm_jam(target_id, ecm_dur_s);
        bp.clear_target_locks(target_id);
    }
}

/// Ensures Zarzakh gate guns and Deathless / Outer Zarzakh pirate patrol fleets are present
/// at Zarzakh (`30_100_000`) gates/stations and at Zarzakh-linked gates and stations in adjacent k-space systems.
pub async fn ensure_zarzakh_patrols_and_gate_guns(ctx: &ServerContext, solar_system_id: u32) -> Vec<i64> {
    const ZARZAKH_SYSTEM_ID: u32 = 30_100_000;
    let mut specs: Vec<(u32, &'static str, u32, DVec3)> = Vec::new();
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return Vec::new();
    };

    let existing_anchors: Vec<(String, DVec3)> = extended_npcs_in_system(ctx, solar_system_id)
        .into_iter()
        .filter(|n| {
            matches!(
                n.archetype.as_str(),
                "ZarzakhGateGun" | "ZarzakhPatrol" | "OuterZarzakhPatrol"
            )
        })
        .filter_map(|n| {
            sys_handle
                .get_ball_position_sync(n.ball_id)
                .map(|pos| (n.archetype, pos))
        })
        .collect();

    let has_nearby = |arch: &str, center: DVec3| {
        existing_anchors
            .iter()
            .any(|(existing_arch, pos)| existing_arch == arch && pos.distance(center) <= 25_000.0)
    };

    if solar_system_id == ZARZAKH_SYSTEM_ID {
        let mut gate_positions: Vec<DVec3> = ctx
            .sde
            .stargates()
            .values()
            .filter(|g| g.from_solar_system_id == ZARZAKH_SYSTEM_ID)
            .map(|g| g.position)
            .collect();
        gate_positions.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.z.total_cmp(&b.z)));
        for pos in gate_positions {
            if !has_nearby("ZarzakhGateGun", pos) {
                specs.push((79_183, "ZarzakhGateGun", 0, pos + DVec3::new(3_500.0, 0.0, 0.0)));
            }
            if !has_nearby("ZarzakhPatrol", pos) {
                specs.push((78_891, "ZarzakhPatrol", 0, pos + DVec3::new(-3_500.0, 1_500.0, 0.0)));
                specs.push((78_896, "ZarzakhPatrol", 0, pos + DVec3::new(1_500.0, -3_500.0, 0.0)));
            }
        }
    } else {
        let mut outer_gates: Vec<DVec3> = ctx
            .sde
            .stargates()
            .values()
            .filter(|g| g.from_solar_system_id == solar_system_id && g.to_solar_system_id == ZARZAKH_SYSTEM_ID)
            .map(|g| g.position)
            .collect();
        if outer_gates.is_empty() {
            return Vec::new();
        }
        outer_gates.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.z.total_cmp(&b.z)));
        for pos in outer_gates {
            if !has_nearby("OuterZarzakhPatrol", pos) {
                specs.push((80_448, "OuterZarzakhPatrol", 0, pos + DVec3::new(3_500.0, 1_000.0, 0.0)));
                specs.push((80_451, "OuterZarzakhPatrol", 0, pos + DVec3::new(-3_500.0, -1_000.0, 0.0)));
            }
        }
        for st in ctx.sde.stations.values().filter(|s| s.solar_system_id == solar_system_id) {
            if !has_nearby("OuterZarzakhPatrol", st.position) {
                specs.push((80_449, "OuterZarzakhPatrol", 0, st.position + DVec3::new(4_500.0, 1_200.0, 0.0)));
                specs.push((80_452, "OuterZarzakhPatrol", 0, st.position + DVec3::new(-4_500.0, -1_200.0, 0.0)));
            }
        }
    }

    if specs.is_empty() {
        return Vec::new();
    }
    spawn_specialized_npc_batch(ctx, solar_system_id, &specs, |_| {}).await
}

pub use crate::services::combat_crimewatch::combat_npc_encounters::{
    create_custom_encounter_site, create_encounter_wave_site, flush_npc_bounty_tick,
    step_encounter_wave_on_kill,
};
#[cfg(test)]
#[path = "combat_npc_ai_tests.rs"] pub(crate) mod combat_npc_ai_tests;
#[cfg(test)]
#[path = "combat_npc_ai_edges_b4_tests.rs"]
mod combat_npc_ai_edges_b4_tests;

#[cfg(test)]
#[path = "combat_npc_ai_edges2_tests.rs"]
pub(crate) mod combat_npc_ai_edges2_tests;
