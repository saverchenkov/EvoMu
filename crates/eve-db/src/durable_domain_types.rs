//! Serializable domain state types for `D-6` Batch 3: Corporation Governance, Crimewatch, and Warfare durability.

use crate::types::IskCents;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

pub mod tuple_map_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashMap;
    use std::hash::Hash;

    pub fn serialize<S, K1, K2, V>(
        map: &HashMap<(K1, K2), V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K1: Serialize + Copy + Ord,
        K2: Serialize + Copy + Ord,
        V: Serialize,
    {
        let mut entries: Vec<((K1, K2), &V)> =
            map.iter().map(|(&(k1, k2), v)| ((k1, k2), v)).collect();
        entries.sort_by_key(|&(k, _)| k);
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D, K1, K2, V>(deserializer: D) -> Result<HashMap<(K1, K2), V>, D::Error>
    where
        D: Deserializer<'de>,
        K1: Deserialize<'de> + Eq + Hash,
        K2: Deserialize<'de> + Eq + Hash,
        V: Deserialize<'de>,
    {
        let entries: Vec<((K1, K2), V)> = Vec::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

pub mod cow_tuple_map_serde {
    use crate::cow::CowMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S, K1, K2, V>(
        map: &CowMap<(K1, K2), V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K1: Serialize + Copy + Ord,
        K2: Serialize + Copy + Ord,
        V: Serialize,
    {
        let entries: Vec<((K1, K2), &V)> =
            map.iter().map(|(&(k1, k2), v)| ((k1, k2), v)).collect();
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D, K1, K2, V>(
        deserializer: D,
    ) -> Result<CowMap<(K1, K2), V>, D::Error>
    where
        D: Deserializer<'de>,
        K1: Deserialize<'de> + Ord + Clone,
        K2: Deserialize<'de> + Ord + Clone,
        V: Deserialize<'de> + Clone,
    {
        let entries: Vec<((K1, K2), V)> = Vec::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

pub mod sorted_set_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashSet;
    use std::hash::Hash;

    pub fn serialize<S, T>(set: &HashSet<T>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize + Ord,
    {
        let mut items: Vec<&T> = set.iter().collect();
        items.sort_unstable();
        items.serialize(serializer)
    }

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<HashSet<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de> + Eq + Hash,
    {
        let items: Vec<T> = Vec::deserialize(deserializer)?;
        Ok(items.into_iter().collect())
    }
}

pub mod sorted_map_of_sets_serde {
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::{HashMap, HashSet};
    use std::hash::Hash;

    struct SortedSetRef<'a, V>(&'a HashSet<V>);

    impl<V: Serialize + Ord> Serialize for SortedSetRef<'_, V> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            super::sorted_set_serde::serialize(self.0, serializer)
        }
    }

    pub fn serialize<S, K, V>(
        map: &HashMap<K, HashSet<V>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K: Serialize + Ord,
        V: Serialize + Ord,
    {
        let mut entries: Vec<(&K, &HashSet<V>)> = map.iter().collect();
        entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let mut ser_map = serializer.serialize_map(Some(entries.len()))?;
        for (k, set) in entries {
            ser_map.serialize_entry(k, &SortedSetRef(set))?;
        }
        ser_map.end()
    }

    pub fn deserialize<'de, D, K, V>(
        deserializer: D,
    ) -> Result<HashMap<K, HashSet<V>>, D::Error>
    where
        D: Deserializer<'de>,
        K: Deserialize<'de> + Eq + Hash,
        V: Deserialize<'de> + Eq + Hash,
    {
        HashMap::<K, HashSet<V>>::deserialize(deserializer)
    }
}

pub mod cow_cell_tuple_map_serde {
    use crate::cow::CowCell;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashMap;
    use std::hash::Hash;

    pub fn serialize<S, K1, K2, V>(
        cell: &CowCell<HashMap<(K1, K2), V>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K1: Serialize + Copy + Ord,
        K2: Serialize + Copy + Ord,
        V: Serialize,
    {
        super::tuple_map_serde::serialize(cell.as_inner(), serializer)
    }

    pub fn deserialize<'de, D, K1, K2, V>(
        deserializer: D,
    ) -> Result<CowCell<HashMap<(K1, K2), V>>, D::Error>
    where
        D: Deserializer<'de>,
        K1: Deserialize<'de> + Eq + Hash,
        K2: Deserialize<'de> + Eq + Hash,
        V: Deserialize<'de>,
    {
        super::tuple_map_serde::deserialize(deserializer).map(CowCell::new)
    }
}

pub mod cow_cell_sorted_set_serde {
    use crate::cow::CowCell;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashSet;
    use std::hash::Hash;

    pub fn serialize<S, T>(cell: &CowCell<HashSet<T>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize + Ord,
    {
        super::sorted_set_serde::serialize(cell.as_inner(), serializer)
    }

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<CowCell<HashSet<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de> + Eq + Hash,
    {
        super::sorted_set_serde::deserialize(deserializer).map(CowCell::new)
    }
}

pub mod cow_cell_sorted_map_of_sets_serde {
    use crate::cow::CowCell;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::{HashMap, HashSet};
    use std::hash::Hash;

    pub fn serialize<S, K, V>(
        cell: &CowCell<HashMap<K, HashSet<V>>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K: Serialize + Ord,
        V: Serialize + Ord,
    {
        super::sorted_map_of_sets_serde::serialize(cell.as_inner(), serializer)
    }

    pub fn deserialize<'de, D, K, V>(
        deserializer: D,
    ) -> Result<CowCell<HashMap<K, HashSet<V>>>, D::Error>
    where
        D: Deserializer<'de>,
        K: Deserialize<'de> + Eq + Hash,
        V: Deserialize<'de> + Eq + Hash,
    {
        super::sorted_map_of_sets_serde::deserialize(deserializer).map(CowCell::new)
    }
}

pub mod cow_map_entity_kv_serde {
    use crate::cow::CowMap;
    use crate::service_domains::{EntityKvKey, EntityKvRow};
    use serde::de::{MapAccess, Visitor};
    use serde::ser::SerializeMap;
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S>(
        map: &CowMap<EntityKvKey, EntityKvRow>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut ser_map = serializer.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            ser_map.serialize_entry(&k.to_map_key_string(), v)?;
        }
        ser_map.end()
    }

    pub fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<CowMap<EntityKvKey, EntityKvRow>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct KvMapVisitor;
        impl<'de> Visitor<'de> for KvMapVisitor {
            type Value = CowMap<EntityKvKey, EntityKvRow>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of 'ns|entity_id|sub_key' strings to EntityKvRow")
            }

            fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut entries = Vec::with_capacity(access.size_hint().unwrap_or(0));
                while let Some((k_str, row)) = access.next_entry::<String, EntityKvRow>()? {
                    let key = EntityKvKey::from_map_key_str(&k_str)
                        .map_err(serde::de::Error::custom)?;
                    entries.push((key, row));
                }
                Ok(entries.into_iter().collect())
            }
        }

        deserializer.deserialize_map(KvMapVisitor)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpGovState {
    #[serde(default)]
    pub role_audit_log: Vec<(i64, i64, u64, u64, u64)>,
    #[serde(default)]
    pub pending_role_grants: HashMap<i64, (u64, u64)>,
    #[serde(default)]
    pub pending_title_role_grants: HashMap<i64, (u64, u64)>,
    #[serde(default)]
    pub pending_scoped_role_grants: HashMap<i64, (u64, u64, u64, u64)>,
    #[serde(default)]
    pub pending_auto_kicks: HashMap<i64, u64>,
    #[serde(default)]
    pub member_account_keys: HashMap<i64, i64>,
    #[serde(default)]
    pub member_notes: HashMap<i64, String>,
    #[serde(default)]
    pub action_log: Vec<(String, i64, u64)>,
    #[serde(default)]
    pub titles: HashMap<i64, (String, u64)>,
    #[serde(default)]
    pub member_titles: HashMap<i64, u64>,
    #[serde(default)]
    pub shares: HashMap<i64, i64>,
    #[serde(default)]
    pub company_shares: i64,
    #[serde(default)]
    pub bulletins: Vec<(i64, String, String, i64, u64)>,
    #[serde(default)]
    pub recruitment_ads: Vec<(i64, String, String, u64, i64)>,
    #[serde(default)]
    pub contacts: HashMap<i64, (f64, u64)>,
    #[serde(default)]
    pub labels: HashMap<i64, (String, u32)>,
    #[serde(default)]
    pub welcome_mail: (bool, String, String),
    #[serde(default)]
    pub restrict_corp_mails: bool,
    #[serde(default)]
    pub accept_structures: bool,
    #[serde(default)]
    pub accept_structures_set: bool,
    #[serde(default)]
    pub reinforce_hour: u8,
    #[serde(default)]
    pub reinforce_weekday: u8,
    #[serde(default)]
    pub friendly_fire_legal: bool,
    #[serde(default)]
    pub pending_friendly_fire: Option<(bool, u64)>,
    #[serde(default)]
    pub logo: (i64, i64, i64, i64),
    #[serde(default)]
    pub logo_extra_colors: (i64, i64),
    #[serde(default)]
    pub applications_enabled: Option<bool>,
    #[serde(default)]
    pub medals: Vec<(i64, String, String, i64, u64)>,
    #[serde(default)]
    pub medal_recipients: Vec<(i64, i64, i64, String, i64)>,
    #[serde(default)]
    pub medal_graphics: HashMap<i64, Vec<(i64, i64, String, i64)>>,
    #[serde(default)]
    pub member_bases: HashMap<i64, i64>,
    #[serde(default)]
    pub member_divisions: HashMap<i64, (i64, i64)>,
    #[serde(default)]
    pub next_bulletin_id: i64,
    #[serde(default)]
    pub role_drop_timestamps: HashMap<i64, u64>,
    #[serde(default)]
    pub created_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedAllianceMeta {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub logo: (i64, i64, i64, i64),
    #[serde(default)]
    pub emblem_entitlements: bool,
    #[serde(default)]
    pub dictatorial: bool,
    #[serde(default)]
    pub executor_votes: HashMap<i64, i64>,
    #[serde(default)]
    pub contacts: HashMap<i64, (f64, u64)>,
    #[serde(default)]
    pub bulletins: Vec<(i64, String, String, i64, u64)>,
    #[serde(default)]
    pub applications: Vec<(i64, String, u64, String, Option<u64>)>,
    #[serde(default)]
    pub pending_leaves: HashMap<i64, u64>,
    #[serde(default)]
    pub employment_history: Vec<(i64, u64, Option<u64>)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedProjectDetails {
    #[serde(default)]
    pub wallet_division: u8,
    #[serde(default)]
    pub max_per_character: Option<u64>,
    #[serde(default)]
    pub expires_unix: Option<u64>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub filter_id: Option<i64>,
    #[serde(default)]
    pub char_contributions: HashMap<i64, u64>,
    #[serde(default)]
    pub closed: bool,
    #[serde(default)]
    pub expired: bool,
    #[serde(default)]
    pub min_pilot_age_days: Option<u64>,
    #[serde(default)]
    pub allowed_faction_id: Option<i64>,
    #[serde(default)]
    pub contributions_by_char: HashMap<i64, u64>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub creator_id: i64,
    #[serde(default)]
    pub created_unix: u64,
    #[serde(default)]
    pub auto_payout_on_contribution: bool,
    #[serde(default)]
    pub batch_size: u64,
    #[serde(default)]
    pub committed_participants: Vec<i64>,
    #[serde(default)]
    pub uuid_bytes: Vec<u8>,
    #[serde(default)]
    pub initial_escrow: IskCents,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedAllianceWarState {
    #[serde(default)]
    pub alliances: HashMap<i64, PersistedAllianceMeta>,
    #[serde(default)]
    pub project_meta: HashMap<i64, (String, bool, bool)>,
    #[serde(default)]
    pub project_details: HashMap<i64, PersistedProjectDetails>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedWarMeta {
    #[serde(default)]
    pub war_hq_id: Option<i64>,
    #[serde(default)]
    pub open_for_allies: bool,
    #[serde(default)]
    pub finish_at_unix: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersistedNegKind {
    #[default]
    Surrender,
    Ally,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PersistedNegStatus {
    #[default]
    #[serde(alias = "offered", alias = "Pending", alias = "pending")]
    Offered,
    #[serde(alias = "accepted")]
    Accepted,
    #[serde(alias = "declined")]
    Declined,
    #[serde(alias = "retracted")]
    Retracted,
    #[serde(alias = "cancelled")]
    Cancelled,
    #[serde(
        rename = "GMDeactivated",
        alias = "gmdeactivated",
        alias = "gm_deactivated",
        alias = "GmDeactivated"
    )]
    GmDeactivated,
    #[serde(alias = "expired")]
    Expired,
}

impl PersistedNegStatus {
    /// Canonical EVE wire string for this negotiation status.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Offered => "Offered",
            Self::Accepted => "Accepted",
            Self::Declined => "Declined",
            Self::Retracted => "Retracted",
            Self::Cancelled => "Cancelled",
            Self::GmDeactivated => "GMDeactivated",
            Self::Expired => "Expired",
        }
    }
}

impl std::fmt::Display for PersistedNegStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedWarNegotiation {
    pub id: i64,
    pub war_id: i64,
    pub kind: PersistedNegKind,
    pub from_corp: i64,
    pub isk: IskCents,
    pub message: String,
    pub status: PersistedNegStatus,
    pub effective_unix: Option<u64>,
    #[serde(default)]
    pub expires_unix: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedPeaceTreaty {
    pub war_id: i64,
    pub corp_a: i64,
    pub corp_b: i64,
    pub expiry_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedWarState {
    #[serde(default)]
    pub wars: HashMap<i64, PersistedWarMeta>,
    #[serde(default)]
    pub negotiations: Vec<PersistedWarNegotiation>,
    #[serde(default)]
    pub next_negotiation_id: i64,
    #[serde(default, with = "tuple_map_serde")]
    pub mutual_invites: HashMap<(i64, i64), u64>,
    #[serde(default)]
    pub blocked_mutual_invites: HashMap<i64, bool>,
    #[serde(default)]
    pub peace_treaties: Vec<PersistedPeaceTreaty>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedBattlefieldRecord {
    pub instance_id: i64,
    pub solar_system_id: u32,
    pub faction_id: i64,
    pub name: String,
    pub capture_progress: f64,
    pub completed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedFwState {
    #[serde(default)]
    pub system_victory_points: HashMap<u32, i64>,
    #[serde(default)]
    pub system_advantage: HashMap<u32, (f64, f64)>,
    #[serde(default)]
    pub battlefield_instances: Vec<PersistedBattlefieldRecord>,
    #[serde(default)]
    pub battlefield_zones: HashMap<i64, [i64; 3]>,
    #[serde(default)]
    pub battlefield_participants: HashMap<i64, Vec<i64>>,
    #[serde(default)]
    pub battlefield_pilot_seconds: HashMap<i64, HashMap<i64, u64>>,
    #[serde(default)]
    pub battlefield_waves: HashMap<i64, u32>,
    #[serde(default)]
    pub battlefield_respawn_unix: HashMap<u32, u64>,
    #[serde(default)]
    pub fw_complexes: HashMap<i64, (u32, String, i64, f64, bool)>,
    #[serde(default)]
    pub ihub_lp_donations: HashMap<u32, i64>,
    #[serde(default)]
    pub ihub_tiers: HashMap<u32, u8>,
    #[serde(default)]
    pub ihub_vulnerable: HashMap<u32, bool>,
    #[serde(default)]
    pub ihub_vulnerable_since_unix: HashMap<u32, u64>,
    #[serde(default)]
    pub last_ihub_attacked_unix: HashMap<u32, u64>,
    /// Pending FW system captures awaiting daily downtime: `solar_system_id -> new_occupier_faction_id`.
    #[serde(default)]
    pub pending_downtime_captures: HashMap<u32, i64>,
    #[serde(default)]
    pub corp_war_factions: HashMap<i64, i64>,
    /// Pilots inside a FW complex pocket after `keeper.ActivateAccelerationGate`: `complex_id -> Vec<(char_id, ship_id)>`.
    #[serde(default)]
    pub complex_occupants: HashMap<i64, Vec<(i64, i64)>>,
    /// Active FW Supply Cache / Supply Depot / Listening Post targets in space: `entity_id -> (solar_system_id, site_kind, faction_id)`.
    #[serde(default)]
    pub supply_sites: HashMap<i64, (u32, String, i64)>,
    /// Direct individual militia enlistments (`character_id -> faction_id`), preserved across corporation withdrawal.
    #[serde(default)]
    pub direct_enlisted_chars: HashMap<i64, i64>,
    /// Last unix timestamp when an active FW complex capture was stepped: `complex_id -> last_step_unix`.
    #[serde(default)]
    pub complex_last_step_unix: HashMap<i64, u64>,
    /// Militia faction currently holding progress on each active FW complex: `complex_id -> faction_id`.
    #[serde(default)]
    pub complex_capturing_faction: HashMap<i64, i64>,
    /// Accumulated capture seconds elapsed inside complex: `complex_id -> elapsed_seconds`.
    #[serde(default)]
    pub complex_seconds_elapsed: HashMap<i64, u64>,
    /// Defender NPC guard clearance status inside complex: `complex_id -> cleared`.
    #[serde(default)]
    pub complex_guards_cleared: HashMap<i64, bool>,
    /// Per-tier complex respawn cooldown timestamps: `"system_id:tier" -> respawn_unix`.
    #[serde(default)]
    pub complex_tier_cooldowns: HashMap<String, u64>,
    /// Spawned NPC wave entity IDs inside battlefield sites: `battlefield_id -> Vec<i64>`.
    #[serde(default)]
    pub battlefield_npc_waves: HashMap<i64, Vec<i64>>,
    /// Timestamped FW PvP kill and victory-point events for rolling `yesterday` / `lastWeek` / `total` leaderboards.
    #[serde(default)]
    pub stat_events: Vec<PersistedFwStatEvent>,
    /// Pruned historical kills and victory points older than 7 days, folded by character ID.
    #[serde(default)]
    pub historical_char_totals: HashMap<i64, (i64, i64)>,
    /// Pruned historical kills and victory points older than 7 days, folded by corporation ID.
    #[serde(default)]
    pub historical_corp_totals: HashMap<i64, (i64, i64)>,
    /// Pruned historical kills and victory points older than 7 days, folded by faction ID.
    #[serde(default)]
    pub historical_fac_totals: HashMap<i64, (i64, i64)>,
    /// Pruned historical kills and victory points older than 7 days, folded by alliance ID.
    #[serde(default)]
    pub historical_ally_totals: HashMap<i64, (i64, i64)>,
}

/// Timestamped FW PvP kill and victory-point event for rolling `yesterday` / `lastWeek` / `total` leaderboards.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedFwStatEvent {
    pub timestamp_unix: u64,
    pub character_id: i64,
    pub corporation_id: i64,
    pub alliance_id: Option<i64>,
    pub faction_id: i64,
    pub kills: i64,
    pub victory_points: i64,
}

/// One upgrade installed into a Sovereignty Hub (`eve_public.sovereignty.hub.upgrade`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedHubUpgrade {
    /// SDE installation type (`invTypes` row in a Sovereignty Hub upgrade group).
    pub type_id: u32,
    /// Operator-requested online flag (`UpgradeConfiguration.online`).
    pub online: bool,
    /// `true` while the upgrade is starved of fuel / power (`POWER_STATE_LOW`).
    #[serde(default)]
    pub low_power: bool,
}

/// Workforce transfer mode of a Sovereignty Hub (`eve_public.sovereignty.hub.workforce.Configuration`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersistedWorkforceMode {
    #[default]
    Inactive,
    Import { sources: Vec<u32> },
    Export { destination: Option<u32>, amount: u64 },
    Transit,
}

/// Mutable Equinox runtime state of a Sovereignty Hub structure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedSovHubData {
    pub hub_id: i64,
    #[serde(default)]
    pub upgrades: Vec<PersistedHubUpgrade>,
    /// Fuel bay: fuel type id -> units.
    #[serde(default)]
    pub fuel: BTreeMap<u32, u32>,
    #[serde(default)]
    pub workforce: PersistedWorkforceMode,
    /// Unix seconds of the last fuel-burn simulation / configuration change.
    #[serde(default)]
    pub last_updated_unix: u64,
}

/// Mercenary Den runtime state (`eve_public.sovereignty.mercenaryden`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedMercenaryDen {
    pub den_id: i64,
    pub type_id: u32,
    pub owner_char_id: i64,
    pub skyhook_id: i64,
    pub solar_system_id: u32,
    pub planet_id: i64,
    pub enabled: bool,
    pub cargo_extraction_enabled: bool,
    pub development_level: u32,
    pub anarchy_level: u32,
    pub infomorphs: u32,
    pub simulated_at_unix: u64,
    pub next_activity_generation_unix: u64,
}

/// Mercenary Tactical Operation offered by a den (`eve_public.sovereignty.mercenaryden.activity`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedMercenaryActivity {
    pub uuid: Vec<u8>,
    pub den_id: i64,
    pub solar_system_id: u32,
    pub dungeon_id: u32,
    pub started: bool,
    pub started_by: i64,
    pub expiry_unix: u64,
    pub development_impact: i32,
    pub anarchy_impact: i32,
    pub infomorph_bonus: u32,
}

/// Active Entosis Link cycle state stored in `PersistedSovState` (cleared on restart hydrate, `#1541` Track G2b-2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ActiveEntosisLinkRecord {
    pub ship_id: i64,
    pub char_id: i64,
    pub side_id: i64,
    pub module_id: i64,
    pub target_id: i64,
    pub cycle_index: u32,
    pub cycle_duration_s: f64,
    pub started_unix: u64,
    pub expires_unix: u64,
    pub is_capital: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedSovState {
    #[serde(default)]
    pub fuel_access_groups: HashMap<i64, i64>,
    #[serde(default)]
    pub hacked_hubs: HashMap<i64, u64>,
    #[serde(default)]
    pub skyhook_reagents: HashMap<i64, (u32, u64)>,
    #[serde(default)]
    pub skyhook_hackable: HashMap<i64, bool>,
    /// Persisted orbital skyhook activation state (`skyhook_id -> active`), independent of
    /// `UpwellStructureRecord.state`. Defaults to `true` when absent.
    #[serde(default)]
    pub skyhook_active: BTreeMap<i64, bool>,
    #[serde(default)]
    pub skyhook_planets: HashMap<i64, i64>,
    /// Scheduled skyhook theft vulnerability windows: skyhook id -> (start, end) unix seconds.
    #[serde(default)]
    pub skyhook_theft_windows: HashMap<i64, (u64, u64)>,
    #[serde(default)]
    pub sov_hubs: HashMap<i64, PersistedSovHubData>,
    #[serde(default)]
    pub mercenary_dens: HashMap<i64, PersistedMercenaryDen>,
    /// Activities keyed by hex-encoded UUID.
    #[serde(default)]
    pub mercenary_activities: BTreeMap<String, PersistedMercenaryActivity>,
    #[serde(default)]
    pub next_mercenary_activity_seq: u64,
    /// Skyhook secure/insecure reagent bays: `skyhook_id -> (reagent_type_id, secure_qty, insecure_qty, last_cycle_unix)`.
    #[serde(default)]
    pub skyhook_reagent_bays: HashMap<i64, (u32, u64, u64, u64)>,
    /// Mercenary Den reinforcement & shield state: `den_id -> (reinforced_until_unix, vuln_window_end_unix, shield_pct)`.
    #[serde(default)]
    pub mercenary_den_reinforcement: HashMap<i64, (u64, u64, u8)>,
    /// Mercenary Den sovereignty owner tax percentage: `den_id -> tax_pct`.
    #[serde(default)]
    pub mercenary_den_tax_pct: HashMap<i64, u8>,
    /// Constellation Command Nodes spawned for a reinforced Sovereignty Hub: `node_id -> (hub_id, solar_system_id, capturing_alliance_id)`.
    #[serde(default)]
    pub command_nodes: HashMap<i64, (i64, u32, i64)>,
    /// Accumulated NPC kills per null-sec system for Military Index progression.
    #[serde(default)]
    pub sov_npc_kills: HashMap<u32, u64>,
    /// Accumulated mined units per null-sec system for Industrial Index progression.
    #[serde(default)]
    pub sov_mined_units: HashMap<u32, u64>,
    /// ADM-scaled unix vulnerability windows for sovereignty hubs/structures: `structure_id -> (start_unix, end_unix)`.
    #[serde(default)]
    pub adm_vulnerability_windows: HashMap<i64, (u64, u64)>,
    /// Sub-unit batch rate & remainder `(batch_qty, rem)` for exact 1 Hz Skyhook reagent maturity.
    #[serde(default)]
    pub skyhook_maturity_rem: HashMap<i64, (u64, u128)>,
    /// Sub-24h elapsed seconds remainder per Mercenary Den (`den_id -> secs < 86_400`).
    #[serde(default)]
    pub mercenary_den_evo_rem: HashMap<i64, u64>,
    /// Last unix timestamp at which hourly planetary reagent output was harvested into a Skyhook's insecure bay.
    #[serde(default)]
    pub skyhook_last_harvest_unix: HashMap<i64, u64>,
    /// Active 10-minute Skyhook Reagent Silo ship links: `skyhook_id -> (char_id, ship_id, completes_at_unix, orig_max_vel)`.
    #[serde(default)]
    pub skyhook_silo_links: HashMap<i64, (i64, i64, u64, f64)>,
    /// Post-warmup ADM-scaled Entosis capture progress: `target_id -> (ship_id, char_id, alliance_id, accumulated_secs, last_tick_unix)`.
    #[serde(default)]
    pub entosis_capture_progress: HashMap<i64, (i64, i64, i64, f64, u64)>,
    /// Tenebrex Cyno Jammer 5-minute spool-up completion timestamps (`structure_id -> ready_unix`) and notification state.
    #[serde(default)]
    pub tenebrex_spool_ready_unix: HashMap<i64, u64>,
    #[serde(default)]
    pub tenebrex_spool_notified: HashMap<i64, bool>,
    /// Unix timestamp when system sovereignty was claimed (`solar_system_id -> claimed_unix`) for Strategic Index progression.
    #[serde(default)]
    pub sov_claimed_since_unix: HashMap<u32, u64>,
    /// Active Mercenary Tactical Operation target entities in space (`entity_id -> activity_uuid_hex`).
    #[serde(default)]
    pub mto_site_balls: HashMap<i64, String>,
    /// Constellation Command Node capture scores per reinforced Sovereignty Hub (`hub_id -> Vec<(alliance_id, score)>`).
    #[serde(default)]
    pub command_node_scores: HashMap<i64, Vec<(i64, f64)>>,
    /// Active Sovereignty Hub Threat Detection anomaly NPC entity IDs (`ball_id`) persisted across restarts.
    #[serde(default)]
    pub sov_upgrade_combat_npcs: BTreeSet<i64>,
    /// Allocated space entity IDs spawned per Sovereignty Hub upgrade site (`anomaly_id -> Vec<ball_id>`),
    /// persisted so despawning and anomaly-clear checks track exact spawned entities rather than
    /// recomputing arithmetic ID ranges.
    #[serde(default)]
    pub sov_upgrade_site_entities: HashMap<String, Vec<i64>>,
    /// Last unix timestamp when Sovereignty Development Indices (Military/Industrial) were decayed for `solar_system_id`.
    #[serde(default)]
    pub sov_dev_decay_last_unix: HashMap<u32, u64>,
    /// Last unix timestamp when unattended Command Nodes were regenerated for `hub_id`.
    #[serde(default)]
    pub command_node_regen_last_unix: HashMap<i64, u64>,
    /// Active Entosis Link cycles keyed by `ship_id` (crash-lost across restarts, `#1541` Track G2b-2).
    #[serde(default)]
    pub entosis_active_links: HashMap<i64, ActiveEntosisLinkRecord>,
    /// Entosis Link per-target cycle counts keyed by `(target_id, ship_id)` (crash-lost across restarts, `#1541` Track G2b-2).
    #[serde(default, with = "crate::durable_domain_types::tuple_map_serde")]
    pub entosis_target_cycles: HashMap<(i64, i64), u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedInsurgencyCampaign {
    pub campaign_id: i64,
    pub pirate_faction_id: i64,
    pub target_faction_id: i64,
    pub fob_solar_system_id: u32,
    pub systems: Vec<u32>,
    pub created_at_unix: u64,
    pub forecasting_end_unix: u64,
    pub active_end_unix: u64,
    pub winddown_end_unix: u64,
    #[serde(default)]
    pub corruption_points: HashMap<u32, i64>,
    #[serde(default)]
    pub suppression_points: HashMap<u32, i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedInsurgencySiteRecord {
    pub instance_id: i64,
    pub solar_system_id: u32,
    pub site_type: String,
    pub name: String,
    pub corruption_reward: f64,
    pub completed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedIceHeistRecord {
    pub instance_id: i64,
    pub solar_system_id: u32,
    pub pirate_tankers_saved: u32,
    pub empire_tankers_saved: u32,
    pub completed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedInsurgencyState {
    #[serde(default)]
    pub campaigns: HashMap<i64, PersistedInsurgencyCampaign>,
    #[serde(default)]
    pub insurgency_instances: Vec<PersistedInsurgencySiteRecord>,
    #[serde(default)]
    pub ice_heist_instances: Vec<PersistedIceHeistRecord>,
    #[serde(default)]
    pub pirate_ambition_modifier: HashMap<i64, u8>,
    #[serde(default)]
    pub empire_ambition_modifier: HashMap<i64, u8>,
    #[serde(default)]
    pub fob_armor_reinforced_until: HashMap<i64, u64>,
    #[serde(default)]
    pub campaign_contributions: HashMap<i64, Vec<(i64, i64, i64)>>,
    #[serde(default)]
    pub campaign_outcomes: HashMap<i64, String>,
    #[serde(default)]
    pub surrender_ihub_vulnerable_unix: HashMap<u32, u64>,
    #[serde(default, with = "sorted_set_serde")]
    pub active_state_notified: HashSet<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedCrimeWatchState {
    pub character_id: i64,
    /// 60-second weapon timer: blocks docking, jumping stargates, or ejecting.
    pub weapon_timer_until_unix: u64,
    /// 15-minute (900s) PvP aggression timer: prevents safe logoff and emergency warp cloaking.
    pub pvp_timer_until_unix: u64,
    /// 15-minute (900s) Suspect flag: allows free engagement by any pilot in high-sec / low-sec.
    pub suspect_flag_until_unix: u64,
    /// 15-minute (900s) Criminal flag: free engagement everywhere + triggers CONCORD in high-sec.
    pub criminal_flag_until_unix: u64,
    /// Pending CONCORD arrival: `(system_id, arrival_unix, criminal_ship_id, victim_char_id)`.
    pub pending_concord_arrival: Option<(u32, u64, i64, i64)>,
}

impl PersistedCrimeWatchState {
    pub fn is_weapon_timer_active(&self, now_unix: u64) -> bool {
        self.weapon_timer_until_unix > now_unix
    }

    pub fn is_pvp_active(&self, now_unix: u64) -> bool {
        self.pvp_timer_until_unix > now_unix
    }

    pub fn is_suspect(&self, now_unix: u64) -> bool {
        self.suspect_flag_until_unix > now_unix
    }

    pub fn is_criminal(&self, now_unix: u64) -> bool {
        self.criminal_flag_until_unix > now_unix
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedAggressionRecord {
    pub aggressor_char_id: i64,
    pub victim_char_id: i64,
    pub system_id: u32,
    pub started_unix: u64,
    pub expires_unix: u64,
    pub is_legal: bool,
    pub is_pod: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedSecStatusTransaction {
    pub timestamp_unix: u64,
    pub old_sec: f64,
    pub new_sec: f64,
    pub delta: f64,
    pub reason: String,
    pub solar_system_id: u32,
    #[serde(default)]
    pub event_type_id: i64,
    #[serde(default)]
    pub other_owner_id: Option<i64>,
    #[serde(default)]
    pub other_type_id: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillmailAttackerEntry {
    pub character_id: i64,
    pub corporation_id: i64,
    pub alliance_id: Option<i64>,
    pub ship_type_id: u32,
    pub weapon_type_id: u32,
    pub damage_done: f64,
    pub final_blow: bool,
    pub security_status: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillmailItemEntry {
    pub type_id: u32,
    pub flag: u16,
    pub qty_dropped: i32,
    pub qty_destroyed: i32,
    pub singleton: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DetailedKillmail {
    pub kill_id: i64,
    pub kill_time_unix: u64,
    pub solar_system_id: u32,
    pub victim_character_id: i64,
    pub victim_corporation_id: i64,
    pub victim_alliance_id: Option<i64>,
    pub victim_ship_type_id: u32,
    pub victim_damage_taken: f64,
    pub victim_position: [f64; 3],
    pub attackers: Vec<KillmailAttackerEntry>,
    pub dropped_items: Vec<KillmailItemEntry>,
    pub destroyed_items: Vec<KillmailItemEntry>,
    pub total_value_isk: f64,
    pub killmail_hash: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedAssistLogEntry {
    pub attacker_char_id: i64,
    pub corporation_id: i64,
    pub alliance_id: Option<i64>,
    pub ship_type_id: u32,
    pub weapon_type_id: u32,
    pub damage_done: f64,
    pub is_ewar: bool,
    pub last_action_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedContainerLifetimeEntry {
    pub item_id: i64,
    pub solar_system_id: u32,
    pub type_id: u32,
    pub owner_id: i64,
    pub created_unix: u64,
    pub lifetime_secs: u64,
    pub is_abandoned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedCombatCrimewatchState {
    #[serde(default)]
    pub sec_status_transactions: HashMap<i64, Vec<PersistedSecStatusTransaction>>,
    #[serde(default)]
    pub safety_levels: HashMap<i64, i32>,
    #[serde(default)]
    pub drone_settings: HashMap<i64, (bool, bool)>,
    #[serde(default)]
    pub limited_engagements: HashMap<i64, HashMap<i64, u64>>,
    #[serde(default)]
    pub npc_timers: HashMap<i64, u64>,
    #[serde(default)]
    pub crimewatch_timer_states: HashMap<i64, (i64, i64, i64, i64, i64)>,
    #[serde(default)]
    pub crimewatch_timer_triggered_at: HashMap<i64, [u64; 5]>,
    #[serde(default, with = "tuple_map_serde")]
    pub npc_sec_gain_intervals: HashMap<(i64, i32), (u64, f64)>,
    #[serde(default)]
    pub disapproval_flags: HashMap<i64, u64>,
    #[serde(default, with = "tuple_map_serde")]
    pub duel_challenges: HashMap<(i64, i64), u64>,
    #[serde(default)]
    pub corp_aggression_settings: HashMap<i64, bool>,
    #[serde(default)]
    pub player_bounty_pool: HashMap<i64, f64>,
    #[serde(default)]
    pub bounty_contributions: HashMap<i64, Vec<(i64, f64)>>,
    #[serde(default)]
    pub bounty_hunter_claimed: HashMap<i64, f64>,
    #[serde(default)]
    pub kill_right_expires_unix: HashMap<i64, u64>,
    #[serde(default)]
    pub kill_right_restricted_to: HashMap<i64, i64>,
    #[serde(default)]
    pub detailed_killmails: HashMap<i64, DetailedKillmail>,
    #[serde(default, with = "tuple_map_serde")]
    pub pending_bounty_ticks: HashMap<(u32, i64), f64>,
    #[serde(default, with = "tuple_map_serde")]
    pub bounty_tick_next_flush_unix: HashMap<(u32, i64), u64>,
    #[serde(default, with = "tuple_map_serde")]
    pub pending_bounty_tick_started_unix: HashMap<(u32, i64), u64>,
    #[serde(default)]
    pub modified_system_securities: HashMap<u32, f64>,
    #[serde(default)]
    pub ess_reserve_unlocked_until: HashMap<u32, u64>,
    #[serde(default)]
    pub ess_reserve_bank_thefts: HashMap<u32, Vec<(i64, f64, u64)>>,
    #[serde(default)]
    pub ess_main_bank_thefts: HashMap<u32, Vec<(i64, f64, u64)>>,
    /// Target Spectrum Breaker self scan-resolution/sensor-strength penalty expiry timestamps (Unix secs) keyed by `ship_id` (`#1541` Track G2b-3).
    #[serde(default)]
    pub tsb_self_penalty_until: HashMap<i64, u64>,
    /// Disruptive Lance and superweapon caster navigation lock expiry timestamps (Unix secs) keyed by `ship_id` (`#1541` Track G2b-4).
    #[serde(default)]
    pub lance_caster_lock_until: HashMap<i64, u64>,
    /// Disruptive Lance victim debuff expiry timestamps (Unix secs) keyed by `ship_id` (`#1541` Track G2b-4).
    #[serde(default)]
    pub lance_victim_debuff_until: HashMap<i64, u64>,
    /// Killmail aggression/EWAR assist logs keyed by victim `ship_id` or `char_id` (`#1541` Track G3s-1).
    #[serde(default)]
    pub aggression_assist_log: HashMap<i64, Vec<PersistedAssistLogEntry>>,
    /// Clone Soldier belt respawn cooldown timestamps (Unix secs) keyed by `solar_system_id` (`#1541` Track G3s-1).
    #[serde(default)]
    pub clone_soldier_cooldown_until: HashMap<u32, u64>,
    /// NPC ball IDs whose kill bounty has already been credited (`#1541` Track G3s-1).
    #[serde(default)]
    pub bounty_credited_balls: HashSet<i64>,
    /// Solar system IDs with an active deployed Counter-Insurgency sentry gun (`#1541` Track G3s-1).
    #[serde(default)]
    pub ci_sentry_deployed_systems: HashSet<u32>,
    /// Tracked lifetime & abandonment metadata for space containers, wrecks, and mobile warp disruptors keyed by `item_id` (`#1541` Track G3s-2a).
    #[serde(default)]
    pub container_lifetimes: HashMap<i64, PersistedContainerLifetimeEntry>,
    /// Fleet/ALSC shipping storage access grants keyed by `(container_id, char_id)` (`#1541` Track G3s-2a).
    #[serde(default, with = "sorted_set_serde")]
    pub authorized_shipping_storage: HashSet<(i64, i64)>,
    #[serde(default)]
    pub recently_destroyed_item_ids: VecDeque<i64>,
}

impl PersistedCombatCrimewatchState {
    /// Maximum number of recently destroyed item/ball IDs retained for stale `dogmaIM.ItemGetInfo`
    /// queries and drone-scoop guards (`#1032`).
    pub const MAX_RECENTLY_DESTROYED_ITEM_IDS: usize = 1_024;

    /// Records an item or ball ID whose inventory/space state was destroyed so late client
    /// `dogmaIM.ItemGetInfo` queries return `None` instead of `TypeNotFound` and scoop paths
    /// reject stale balls (`#1032`).
    pub fn record_destroyed_item_id(&mut self, item_id: i64) {
        if item_id <= 0 {
            return;
        }
        if let Some(pos) = self
            .recently_destroyed_item_ids
            .iter()
            .position(|&existing| existing == item_id)
        {
            self.recently_destroyed_item_ids.remove(pos);
        } else if self.recently_destroyed_item_ids.len() >= Self::MAX_RECENTLY_DESTROYED_ITEM_IDS {
            self.recently_destroyed_item_ids.pop_front();
        }
        self.recently_destroyed_item_ids.push_back(item_id);
    }

    /// Returns `true` if `item_id` was recently destroyed in combat or space cleanup (`#1032`).
    pub fn is_recently_destroyed_item_id(&self, item_id: i64) -> bool {
        item_id > 0 && self.recently_destroyed_item_ids.contains(&item_id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SocialContactNotificationRecord {
    pub notification_id: i64,
    pub sender_character_id: i64,
    pub send_date_unix: u64,
    pub standing_level: f64,
    pub message: String,
}

/// Durable character session-change cooldown record persisted in `Sp6PersistedState` (`#1541` Track I).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionChangeTimerRecord {
    pub expires_unix: u64,
    pub system_id: u32,
    pub started_tick: u64,
    pub reason: String,
}
#[cfg(test)] #[path = "durable_domain_types_unit_tests.rs"] mod durable_domain_types_unit_tests;


