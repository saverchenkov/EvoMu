//! Domain models, record types, currency fixed-point types, and world state snapshots.

pub use eve_sde::{AttributeId, SolarSystemId, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DbError {
    #[error("Invalid credentials")]
    InvalidCredentials,
    #[error("Account banned until {until_unix}: {reason}")]
    AccountBanned { until_unix: u64, reason: String },
    #[error("Account suspended until {until_unix}: {reason}")]
    AccountSuspended { until_unix: u64, reason: String },
    #[error("Account {user_id} already has an active online session ({active_session_id})")]
    AlreadyLoggedIn { user_id: u64, active_session_id: u64 },
    #[error("Character {0} not found")]
    CharacterNotFound(i64),
    #[error("Character {0} is already undocked in space")]
    NotDocked(i64),
    #[error("Character {character_id} is not owned by user {user_id}")]
    CharacterOwnershipViolation { user_id: u64, character_id: i64 },
    #[error("Item {0} not found")]
    ItemNotFound(i64),
    #[error("Item {item_id} is not owned by character {character_id}")]
    ItemOwnershipViolation { character_id: i64, item_id: i64 },
    #[error("Item {0} is locked in escrow or an active job and cannot be modified")]
    ItemLocked(i64),
    #[error("Destination location {location_id} is not authorized for character {character_id}")]
    InvalidDestinationLocation { character_id: i64, location_id: i64 },
    #[error("Stale entity version (expected {expected}, found {actual})")]
    VersionConflict { expected: u64, actual: u64 },
    #[error("Insufficient ISK balance (required {required}, available {available})")]
    InsufficientFunds { required: i64, available: i64 },
    #[error("Alpha clone skill point cap (5,000,000 SP) exceeded")]
    AlphaCloneSpCapExceeded,
    #[error("Active ship {ship_id} is located at {ship_location_id}, not at docked station {station_id}")]
    ShipNotAtDockedStation {
        ship_id: i64,
        ship_location_id: i64,
        station_id: i64,
    },
    #[error("Domain validation error: {0}")]
    ValidationError(String),
    #[error("Durable persistence failure: {0}")]
    PersistenceFailure(String),
}

/// Converts a durable WAL/checkpoint write error into a caller's transaction error type so
/// failed disk writes abort the transaction instead of committing in memory (`R24-P1-1`).
pub trait FromWalError {
    fn from_wal_error(err: String) -> Self;
}

impl FromWalError for DbError {
    fn from_wal_error(err: String) -> Self {
        DbError::PersistenceFailure(err)
    }
}

impl FromWalError for eve_proto::BridgeRpcError {
    fn from_wal_error(err: String) -> Self {
        eve_proto::BridgeRpcError {
            code: "PersistenceFailure".into(),
            message: err,
            client_error: None,
        }
    }
}

impl FromWalError for String {
    fn from_wal_error(err: String) -> Self {
        err
    }
}

impl FromWalError for (u32, String) {
    fn from_wal_error(err: String) -> Self {
        (500, err)
    }
}

impl FromWalError for () {
    fn from_wal_error(err: String) -> Self {
        panic!("Durable WAL persistence failure: {err}");
    }
}

impl FromWalError for std::convert::Infallible {
    fn from_wal_error(err: String) -> Self {
        panic!("Durable WAL persistence failure: {err}");
    }
}

pub use eve_proto::IskCents;

/// Standard EVE inventory location flags (`invFlags`).
#[repr(u16)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InventoryFlag {
    #[default]
    None = 0,
    Wardrobe = 3,
    Hangar = 4,
    Cargo = 5,
    Skill = 7,
    LoSlot0 = 11,
    LoSlot1 = 12,
    LoSlot2 = 13,
    LoSlot3 = 14,
    LoSlot4 = 15,
    LoSlot5 = 16,
    LoSlot6 = 17,
    LoSlot7 = 18,
    MedSlot0 = 19,
    MedSlot1 = 20,
    MedSlot2 = 21,
    MedSlot3 = 22,
    MedSlot4 = 23,
    MedSlot5 = 24,
    MedSlot6 = 25,
    MedSlot7 = 26,
    HiSlot0 = 27,
    HiSlot1 = 28,
    HiSlot2 = 29,
    HiSlot3 = 30,
    HiSlot4 = 31,
    HiSlot5 = 32,
    HiSlot6 = 33,
    HiSlot7 = 34,
    /// `invFlags`: 56 = Capsule, 57 = Pilot, 62 = CorpDeliveries, 63 = Locked.
    Capsule = 56,
    Pilot = 57,
    CorpDeliveries = 62,
    Locked = 63,
    Unlocked = 64,
    Impounded = 72,
    DroneBay = 87,
    Booster = 88,
    Implant = 89,
    ShipHangar = 90,
    RigSlot0 = 92,
    RigSlot1 = 93,
    RigSlot2 = 94,
    CorpSAG1 = 116,
    CorpSAG2 = 117,
    CorpSAG3 = 118,
    CorpSAG4 = 119,
    CorpSAG5 = 120,
    CorpSAG6 = 121,
    CorpSAG7 = 122,
    SubSystemSlot0 = 125,
    SubSystemSlot1 = 126,
    SubSystemSlot2 = 127,
    SubSystemSlot3 = 128,
    SubSystemSlot4 = 129,
    SpecializedFuelBay = 133,
    SpecializedOreHold = 134,
    SpecializedGasHold = 135,
    SpecializedMineralHold = 136,
    SpecializedSalvageHold = 137,
    SpecializedShipHold = 138,
    SpecializedAmmoHold = 143,
    SpecializedCommandCenterHold = 148,
    SpecializedPlanetaryCommoditiesHold = 149,
    SpecializedMaterialBay = 151,
    FleetHangar = 155,
    FighterBay = 158,
    ServiceSlot0 = 164,
    ServiceSlot1 = 165,
    ServiceSlot2 = 166,
    ServiceSlot3 = 167,
    ServiceSlot4 = 168,
    ServiceSlot5 = 169,
    ServiceSlot6 = 170,
    ServiceSlot7 = 171,
    StructureFuel = 172,
    Deliveries = 173,
    FrigateEscapeBay = 177,
    SpecializedMobileDepotHold = 179,
    StructureDeedBay = 180,
    SpecializedIceHold = 181,
    SpecializedAsteroidHold = 182,
    SpecializedInfrastructureHold = 185,
    /// `invFlags`: 187 = CapsuleerDeliveries (`containerCapsuleerDeliveries = 10015`).
    CapsuleerDeliveries = 187,
}

impl InventoryFlag {
    #[allow(non_upper_case_globals)] pub const QuantumCoreRoom: InventoryFlag = InventoryFlag::StructureDeedBay;
    #[allow(non_upper_case_globals)] pub const OreHold: InventoryFlag = InventoryFlag::SpecializedOreHold;
    #[allow(non_upper_case_globals)] pub const GasHold: InventoryFlag = InventoryFlag::SpecializedGasHold;
    #[allow(non_upper_case_globals)] pub const IceHold: InventoryFlag = InventoryFlag::SpecializedIceHold;
    #[allow(non_upper_case_globals)] pub const MobileDepotHold: InventoryFlag = InventoryFlag::SpecializedMobileDepotHold;
    #[allow(non_upper_case_globals)] pub const InfrastructureHold: InventoryFlag = InventoryFlag::SpecializedInfrastructureHold;
    #[allow(non_upper_case_globals)] pub const CorpHangar: InventoryFlag = InventoryFlag::CorpSAG1;

    pub fn from_u16(v: u16) -> Self {
        match v {
            3 => Self::Wardrobe,
            4 => Self::Hangar,
            5 => Self::Cargo,
            7 => Self::Skill,
            11 => Self::LoSlot0,
            12 => Self::LoSlot1,
            13 => Self::LoSlot2,
            14 => Self::LoSlot3,
            15 => Self::LoSlot4,
            16 => Self::LoSlot5,
            17 => Self::LoSlot6,
            18 => Self::LoSlot7,
            19 => Self::MedSlot0,
            20 => Self::MedSlot1,
            21 => Self::MedSlot2,
            22 => Self::MedSlot3,
            23 => Self::MedSlot4,
            24 => Self::MedSlot5,
            25 => Self::MedSlot6,
            26 => Self::MedSlot7,
            27 => Self::HiSlot0,
            28 => Self::HiSlot1,
            29 => Self::HiSlot2,
            30 => Self::HiSlot3,
            31 => Self::HiSlot4,
            32 => Self::HiSlot5,
            33 => Self::HiSlot6,
            34 => Self::HiSlot7,
            56 => Self::Capsule,
            57 => Self::Pilot,
            62 => Self::CorpDeliveries,
            63 => Self::Locked,
            64 => Self::Unlocked,
            72 => Self::Impounded,
            87 => Self::DroneBay,
            88 => Self::Booster,
            89 => Self::Implant,
            90 => Self::ShipHangar,
            92 => Self::RigSlot0,
            93 => Self::RigSlot1,
            94 => Self::RigSlot2,
            116 => Self::CorpSAG1,
            117 => Self::CorpSAG2,
            118 => Self::CorpSAG3,
            119 => Self::CorpSAG4,
            120 => Self::CorpSAG5,
            121 => Self::CorpSAG6,
            122 => Self::CorpSAG7,
            125 => Self::SubSystemSlot0,
            126 => Self::SubSystemSlot1,
            127 => Self::SubSystemSlot2,
            128 => Self::SubSystemSlot3,
            129 => Self::SubSystemSlot4,
            133 => Self::SpecializedFuelBay,
            134 => Self::SpecializedOreHold,
            135 => Self::SpecializedGasHold,
            136 => Self::SpecializedMineralHold,
            137 => Self::SpecializedSalvageHold,
            138 => Self::SpecializedShipHold,
            143 => Self::SpecializedAmmoHold,
            148 => Self::SpecializedCommandCenterHold,
            149 => Self::SpecializedPlanetaryCommoditiesHold,
            151 => Self::SpecializedMaterialBay,
            155 => Self::FleetHangar,
            158 => Self::FighterBay,
            164 => Self::ServiceSlot0,
            165 => Self::ServiceSlot1,
            166 => Self::ServiceSlot2,
            167 => Self::ServiceSlot3,
            168 => Self::ServiceSlot4,
            169 => Self::ServiceSlot5,
            170 => Self::ServiceSlot6,
            171 => Self::ServiceSlot7,
            172 => Self::StructureFuel,
            173 => Self::Deliveries,
            177 => Self::FrigateEscapeBay,
            179 => Self::SpecializedMobileDepotHold,
            180 => Self::StructureDeedBay,
            181 => Self::SpecializedIceHold,
            182 => Self::SpecializedAsteroidHold,
            185 => Self::SpecializedInfrastructureHold,
            187 => Self::CapsuleerDeliveries,
            _ => Self::None,
        }
    }

    pub fn is_service_slot(&self) -> bool {
        matches!(self as &Self, Self::ServiceSlot0 | Self::ServiceSlot1 | Self::ServiceSlot2 | Self::ServiceSlot3 | Self::ServiceSlot4 | Self::ServiceSlot5 | Self::ServiceSlot6 | Self::ServiceSlot7)
    }

    /// Converts `self` to a 0-based corporation hangar division index (`0..=6`),
    /// returning `None` for non-corp-hangar flags.
    pub const fn corp_division(self) -> Option<usize> {
        corp_division_from_flag(self)
    }

    /// Converts a 0-based corporation hangar division index (`0..=6`) to its `InventoryFlag`.
    pub const fn from_corp_division(div_idx: usize) -> Option<Self> {
        corp_flag_from_division(div_idx)
    }

    /// Returns `true` iff `self` is one of `CorpSAG1..=CorpSAG7`.
    pub const fn is_corp_hangar(self) -> bool {
        is_corp_hangar_flag(self)
    }
}

/// First corporation hangar division flag (`CorpSAG1`).
/// Track 1 preserves `116` (zero behavior change); Track 2 flips atomically to V24 `115` (#1646).
pub const CORP_HANGAR_FIRST_FLAG: u16 = InventoryFlag::CorpSAG1 as u16;
/// Last corporation hangar division flag (`CorpSAG7`).
pub const CORP_HANGAR_LAST_FLAG: u16 = InventoryFlag::CorpSAG7 as u16;
/// Number of corporation hangar divisions (`CorpSAG1..=CorpSAG7`).
pub const CORP_HANGAR_DIVISION_COUNT: usize = 7;

/// All 7 corporation hangar division flags in 0-based division order (`0..7`).
pub const CORP_HANGAR_FLAGS: [InventoryFlag; CORP_HANGAR_DIVISION_COUNT] = [
    InventoryFlag::CorpSAG1,
    InventoryFlag::CorpSAG2,
    InventoryFlag::CorpSAG3,
    InventoryFlag::CorpSAG4,
    InventoryFlag::CorpSAG5,
    InventoryFlag::CorpSAG6,
    InventoryFlag::CorpSAG7,
];

/// Converts an `InventoryFlag` to a 0-based corporation hangar division index (`0..=6`),
/// returning `None` for non-corp-hangar flags.
pub const fn corp_division_from_flag(flag: InventoryFlag) -> Option<usize> {
    match flag {
        InventoryFlag::CorpSAG1 => Some(0),
        InventoryFlag::CorpSAG2 => Some(1),
        InventoryFlag::CorpSAG3 => Some(2),
        InventoryFlag::CorpSAG4 => Some(3),
        InventoryFlag::CorpSAG5 => Some(4),
        InventoryFlag::CorpSAG6 => Some(5),
        InventoryFlag::CorpSAG7 => Some(6),
        _ => None,
    }
}

/// Converts a raw numeric flag ID (`i64` / `u16`) to a 0-based corporation hangar division index (`0..=6`).
pub const fn corp_division_from_flag_id(flag_id: i64) -> Option<usize> {
    const F0: i64 = InventoryFlag::CorpSAG1 as i64;
    const F1: i64 = InventoryFlag::CorpSAG2 as i64;
    const F2: i64 = InventoryFlag::CorpSAG3 as i64;
    const F3: i64 = InventoryFlag::CorpSAG4 as i64;
    const F4: i64 = InventoryFlag::CorpSAG5 as i64;
    const F5: i64 = InventoryFlag::CorpSAG6 as i64;
    const F6: i64 = InventoryFlag::CorpSAG7 as i64;
    match flag_id {
        F0 => Some(0),
        F1 => Some(1),
        F2 => Some(2),
        F3 => Some(3),
        F4 => Some(4),
        F5 => Some(5),
        F6 => Some(6),
        _ => None,
    }
}

/// Converts a 0-based corporation hangar division index (`0..=6`) to its `InventoryFlag`.
pub const fn corp_flag_from_division(div_idx: usize) -> Option<InventoryFlag> {
    if div_idx < CORP_HANGAR_FLAGS.len() {
        Some(CORP_HANGAR_FLAGS[div_idx])
    } else {
        None
    }
}

/// Returns `true` iff `flag` is one of `CorpSAG1..=CorpSAG7`.
pub const fn is_corp_hangar_flag(flag: InventoryFlag) -> bool {
    corp_division_from_flag(flag).is_some()
}

/// Returns `true` iff raw numeric `flag_id` is one of `CorpSAG1..=CorpSAG7`.
pub const fn is_corp_hangar_flag_id(flag_id: i64) -> bool {
    corp_division_from_flag_id(flag_id).is_some()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountRecord {
    pub user_id: u64,
    pub username: String,
    pub password_token: String,
    pub role: u64,
    #[serde(default)]
    pub banned_until_unix: Option<u64>,
    #[serde(default)]
    pub ban_reason: Option<String>,
}

impl AccountRecord {
    /// Checks whether the account is currently banned or suspended at `now_unix`.
    /// Suspensions are stored in `ban_reason` prefixed with `"SUSPENDED:"` so they share SQLite durability.
    pub fn check_active_restriction(&self, now_unix: u64) -> Result<(), DbError> {
        if let Some(until) = self.banned_until_unix {
            if now_unix < until {
                let raw_reason = self.ban_reason.as_deref().unwrap_or_default();
                if let Some(susp_reason) = raw_reason.strip_prefix("SUSPENDED:") {
                    return Err(DbError::AccountSuspended {
                        until_unix: until,
                        reason: susp_reason.to_string(),
                    });
                }
                return Err(DbError::AccountBanned {
                    until_unix: until,
                    reason: raw_reason.to_string(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnlineSessionRecord {
    pub user_id: u64,
    pub username: String,
    pub session_id: u64,
    pub character_id: Option<i64>,
    pub connected_at_unix: u64,
    #[serde(default)]
    pub computer_hash: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PkceAuthCode {
    pub code: String,
    pub user_id: u64,
    pub character_id: i64,
    pub client_id: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub expires_at_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SsoTokenBundle {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
    pub refresh_token: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SsoTokenClaims {
    pub sub: String,
    pub name: String,
    pub owner: String,
    pub user_id: u64,
    pub character_id: i64,
    pub scp: Vec<String>,
    pub iss: String,
    pub aud: Vec<String>,
    pub iat: u64,
    pub exp: u64,
    pub jti: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SsoRefreshTokenRecord {
    pub refresh_token: String,
    pub user_id: u64,
    pub character_id: i64,
    pub client_id: String,
    pub scopes: Vec<String>,
    pub expires_at_unix: u64,
    pub revoked: bool,
    #[serde(default)]
    pub last_access_token_jti: String,
    #[serde(default)]
    pub last_access_token_exp_unix: u64,
}

/// Maximum age (seconds) a displaced-session revocation marker stays active before pruning
/// when no explicit disconnect or login clears it (`AUTHZ-43`).
pub(crate) const DISPLACED_SESSION_TTL_SECS: u64 = 900;
/// Hard capacity cap on [`AuthRuntimeState::displaced_sessions`] so repeated displacements
/// or kicks cannot grow memory without bound.
pub(crate) const MAX_DISPLACED_SESSIONS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DisplacedSessionRecord {
    pub(crate) seq: u64,
    pub(crate) recorded_unix: u64,
    pub(crate) reason: String,
}

#[derive(Debug, Clone)]
pub(crate) struct AuthRuntimeState {
    pub(crate) online_sessions: HashMap<u64, OnlineSessionRecord>,
    pub(crate) online_session_ips: HashMap<u64, (u64, std::net::IpAddr)>,
    pub(crate) displaced_sessions: HashMap<u64, DisplacedSessionRecord>,
    pub(crate) displaced_session_order: VecDeque<(u64, u64)>,
    pub(crate) next_displaced_seq: u64,
    pub(crate) kicked_users: HashMap<u64, (u64, String)>,
    pub(crate) pkce_codes: HashMap<String, PkceAuthCode>,
    pub(crate) refresh_tokens: HashMap<String, SsoRefreshTokenRecord>,
    pub(crate) revoked_jtis: HashSet<String>,
    pub(crate) revoked_jti_expiries: HashMap<String, u64>,
    pub(crate) last_auth_now_unix: u64,
    pub(crate) jwt_signing_secret: [u8; 32],
}

impl AuthRuntimeState {
    pub(crate) fn new(jwt_signing_secret: [u8; 32]) -> Self {
        Self {
            online_sessions: HashMap::new(),
            online_session_ips: HashMap::new(),
            kicked_users: HashMap::new(),
            displaced_sessions: HashMap::new(),
            displaced_session_order: VecDeque::new(),
            next_displaced_seq: 1,
            pkce_codes: HashMap::new(),
            refresh_tokens: HashMap::new(),
            revoked_jtis: HashSet::new(),
            revoked_jti_expiries: HashMap::new(),
            last_auth_now_unix: 0,
            jwt_signing_secret,
        }
    }

    pub(crate) fn active_displaced_reason(&self, session_id: u64, now_unix: u64) -> Option<&str> {
        self.displaced_sessions.get(&session_id).and_then(|rec| {
            let expired = now_unix > 0
                && rec.recorded_unix > 0
                && now_unix.saturating_sub(rec.recorded_unix) > DISPLACED_SESSION_TTL_SECS;
            (!expired).then_some(rec.reason.as_str())
        })
    }

    pub(crate) fn record_displaced_session(
        &mut self,
        session_id: u64,
        recorded_unix: u64,
        reason: String,
    ) {
        let seq = self.next_displaced_seq;
        self.next_displaced_seq = self.next_displaced_seq.saturating_add(1);
        self.displaced_sessions.insert(
            session_id,
            DisplacedSessionRecord {
                seq,
                recorded_unix,
                reason,
            },
        );
        self.displaced_session_order.push_back((session_id, seq));
        self.prune_displaced_sessions(recorded_unix);
    }

    pub(crate) fn remove_displaced_session(&mut self, session_id: u64) -> bool {
        let removed = self.displaced_sessions.remove(&session_id).is_some();
        self.compact_displaced_order();
        removed
    }

    pub(crate) fn prune_displaced_sessions(&mut self, now_unix: u64) -> usize {
        let mut pruned = 0;
        if now_unix > 0 {
            let before = self.displaced_sessions.len();
            self.displaced_sessions.retain(|_, rec| {
                rec.recorded_unix == 0
                    || now_unix.saturating_sub(rec.recorded_unix) <= DISPLACED_SESSION_TTL_SECS
            });
            pruned += before.saturating_sub(self.displaced_sessions.len());
        }
        while self.displaced_sessions.len() > MAX_DISPLACED_SESSIONS {
            let Some((oldest_sid, oldest_seq)) = self.displaced_session_order.pop_front() else {
                break;
            };
            if self
                .displaced_sessions
                .get(&oldest_sid)
                .is_some_and(|rec| rec.seq == oldest_seq)
            {
                self.displaced_sessions.remove(&oldest_sid);
                pruned += 1;
            }
        }
        self.compact_displaced_order();
        pruned
    }

    fn compact_displaced_order(&mut self) {
        if self.displaced_sessions.is_empty() {
            self.displaced_session_order.clear();
        } else if self.displaced_session_order.len()
            > self
                .displaced_sessions
                .len()
                .saturating_mul(4)
                .max(MAX_DISPLACED_SESSIONS)
        {
            let active = &self.displaced_sessions;
            self.displaced_session_order
                .retain(|(sid, seq)| active.get(sid).is_some_and(|rec| rec.seq == *seq));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NeuralAttributes {
    pub charisma: u8,
    pub intelligence: u8,
    pub memory: u8,
    pub perception: u8,
    pub willpower: u8,
    pub bonus_remaps: u8,
    #[serde(default)]
    pub last_remap_unix: Option<u64>,
    #[serde(default)]
    pub remap_cooldown_until_unix: Option<u64>,
}

impl NeuralAttributes {
    pub fn get_attribute_by_id(&self, attr_id: u32) -> f64 {
        match attr_id {
            164 => self.charisma as f64,
            165 => self.intelligence as f64,
            166 => self.memory as f64,
            167 => self.perception as f64,
            168 => self.willpower as f64,
            _ => self.perception as f64,
        }
    }
}

impl Default for NeuralAttributes {
    fn default() -> Self {
        Self {
            charisma: 19,
            intelligence: 20,
            memory: 20,
            perception: 20,
            willpower: 20,
            bonus_remaps: 2,
            last_remap_unix: None,
            remap_cooldown_until_unix: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterRecord {
    #[serde(default)]
    pub activity_status: Option<String>,
    pub character_id: i64,
    pub user_id: u64,
    pub name: String,
    pub corporation_id: i64,
    pub alliance_id: Option<i64>,
    #[serde(default)]
    pub war_faction_id: Option<i64>,
    pub station_id: Option<i64>,
    pub structure_id: Option<i64>,
    pub solar_system_id: SolarSystemId,
    pub constellation_id: u32,
    pub region_id: u32,
    pub active_ship_id: i64,
    pub balance: IskCents,
    pub plex_balance: i64,
    pub loyalty_points: HashMap<i64, i64>,
    pub standings: HashMap<i64, f64>,
    pub security_status: f64,
    pub clone_grade: u32, // 1 = Alpha, 2 = Omega
    pub home_station_id: i64,
    pub race_id: u32,
    pub bloodline_id: u32,
    pub ancestry_id: u32,
    pub school_id: u32,
    pub neural: NeuralAttributes,
    pub skill_points: f64,
    pub free_skill_points: f64,
    #[serde(default)]
    pub last_clone_jump_unix: u64,
    #[serde(default)]
    pub jump_fatigue_minutes: f64,
    #[serde(default)]
    pub jump_cooldown_until_unix: u64,
    #[serde(default)]
    pub jump_fatigue_until_unix: u64,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub gender: u32,
    #[serde(default)]
    pub create_date_unix: u64,
    #[serde(default)]
    pub fleet_id: Option<i64>,
    #[serde(default)]
    pub autopilot_waypoints: Vec<i64>,
    pub version: u64,
    pub system_epoch: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnerNoteRecord {
    pub note_id: i64,
    pub character_id: i64,
    pub item_id: i64,
    pub label: String,
    pub note: String,
    pub timestamp_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrainedSkillRecord {
    pub type_id: TypeId,
    pub level: u8,
    pub skill_points: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillQueueEntry {
    pub type_id: TypeId,
    pub target_level: u8,
    pub start_sp: f64,
    pub end_sp: f64,
    pub duration_seconds: f64,
    #[serde(default)]
    pub started_at_unix: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JumpCloneRecord {
    pub jump_clone_id: i64,
    pub character_id: i64,
    pub location_id: i64,
    pub implants: Vec<TypeId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InventoryItemRecord {
    pub item_id: i64,
    pub type_id: TypeId,
    pub owner_id: i64,
    pub location_id: i64,
    pub flag: InventoryFlag,
    pub quantity: i32,
    pub singleton: bool,
    pub version: u64,
    #[serde(default)]
    pub dynamic_attributes: HashMap<AttributeId, f64>,
    #[serde(default)]
    pub source_mutaplasmid_id: Option<TypeId>,
    #[serde(default)]
    pub insured_payout_isk: f64,
    #[serde(default)]
    pub is_blueprint_copy: bool,
    #[serde(default)]
    pub blueprint_runs_remaining: Option<i32>,
}

impl Default for InventoryItemRecord {
    fn default() -> Self {
        Self {
            item_id: 0,
            type_id: 0,
            owner_id: 0,
            location_id: 0,
            flag: InventoryFlag::Hangar,
            quantity: 1,
            singleton: false,
            version: 1,
            dynamic_attributes: HashMap::new(),
            source_mutaplasmid_id: None,
            insured_payout_isk: 0.0,
            is_blueprint_copy: false,
            blueprint_runs_remaining: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedFittingRecord {
    pub fitting_id: i64,
    pub owner_id: i64,
    pub name: String,
    pub ship_type_id: TypeId,
    pub description: String,
    pub items: Vec<(TypeId, InventoryFlag, i32)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarketOrderRecord {
    pub order_id: i64,
    pub owner_id: i64,
    pub station_id: i64,
    pub region_id: u32,
    pub type_id: TypeId,
    pub is_bid: bool,
    pub price: IskCents,
    pub vol_entered: i32,
    pub vol_remaining: i32,
    pub min_volume: i32,
    pub is_npc: bool,
    pub escrow: IskCents,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WalletJournalEntry {
    pub entry_id: i64,
    pub character_id: i64,
    pub entry_type: String,
    pub amount: IskCents,
    pub balance_after: IskCents,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContractRecord {
    pub contract_id: i64,
    pub issuer_id: i64,
    pub acceptor_id: Option<i64>,
    pub contract_type: String, // "ItemExchange", "Courier", "Auction"
    pub status: String,        // "Outstanding", "InProgress", "Completed", "Failed", "Expired", "Deleted", "Rejected"
    pub start_station_id: i64,
    pub end_station_id: i64,
    pub price: IskCents,
    pub reward: IskCents,
    pub collateral: IskCents,
    pub item_ids: Vec<i64>,
    #[serde(default)]
    pub expiration_unix: u64,
    #[serde(default)]
    pub issuer_corp_id: i64,
    #[serde(default)]
    pub assignee_id: i64,
    #[serde(default)]
    pub availability: String, // "Public", "Personal", "Corporation", "Alliance"
    #[serde(default)]
    pub buyout: IskCents,
    #[serde(default)]
    pub current_bid: IskCents,
    #[serde(default)]
    pub current_bidder_id: Option<i64>,
    #[serde(default)]
    pub requested_items: Vec<(TypeId, i32)>,
    #[serde(default)]
    pub bid_history: Vec<(i64, IskCents, u64)>,
    #[serde(default)]
    pub date_issued_unix: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub for_corp: bool,
    #[serde(default = "default_contract_num_days")]
    pub num_days: u32,
}

fn default_contract_num_days() -> u32 {
    1
}

impl Default for ContractRecord {
    fn default() -> Self {
        Self {
            contract_id: 0,
            issuer_id: 0,
            acceptor_id: None,
            contract_type: String::new(),
            status: String::new(),
            start_station_id: 0,
            end_station_id: 0,
            price: IskCents(0),
            reward: IskCents(0),
            collateral: IskCents(0),
            item_ids: Vec::new(),
            expiration_unix: 0,
            issuer_corp_id: 0,
            assignee_id: 0,
            availability: String::new(),
            buyout: IskCents(0),
            current_bid: IskCents(0),
            current_bidder_id: None,
            requested_items: Vec::new(),
            bid_history: Vec::new(),
            date_issued_unix: 0,
            title: String::new(),
            for_corp: false,
            num_days: 1,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndustryJobRecord {
    pub job_id: i64,
    pub installer_id: i64,
    pub facility_id: i64,
    pub blueprint_item_id: i64,
    pub blueprint_type_id: TypeId,
    pub activity_id: u8, // 1=Manufacturing, 3=TE, 4=ME, 5=Copy, 8=Invention, 9=Reaction
    pub runs: u32,
    pub product_type_id: TypeId,
    pub status: String, // "Active", "Delivered"
    pub duration_seconds: u64,
    #[serde(default)]
    pub start_unix: u64,
    #[serde(default)]
    pub blueprint_location_id: i64,
    #[serde(default)]
    pub output_location_id: i64,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub licensed_runs: Option<u32>,
    #[serde(default)]
    pub probability: Option<f32>,
    #[serde(default)]
    pub completed_unix: Option<u64>,
    #[serde(default)]
    pub completed_character_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanetaryColonyRecord {
    pub planet_id: i64,
    pub owner_id: i64,
    pub solar_system_id: SolarSystemId,
    pub command_center_level: u8,
    pub pins_count: u32,
    pub extracted_commodities: HashMap<TypeId, u64>,
    #[serde(default)]
    pub last_extracted_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NpeProgressRecord {
    pub character_id: i64,
    pub node_graph_id: u32,
    pub current_node_id: u32,
    pub completed: bool,
    pub career_goal_progress: HashMap<u32, u64>,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub claimed_goals: HashSet<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BookmarkRecord {
    pub bookmark_id: i64,
    pub owner_id: i64,
    pub label: String,
    pub solar_system_id: SolarSystemId,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    #[serde(default)]
    pub item_id: Option<i64>,
    #[serde(default)]
    pub memo: String,
    #[serde(default)]
    pub folder_id: Option<i64>,
    #[serde(default)]
    pub is_shared: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailLabelRecord {
    pub label_id: i64,
    pub name: String,
    pub color: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BookmarkFolderRecord {
    pub folder_id: i64,
    pub owner_id: i64,
    pub folder_name: String,
    #[serde(default)]
    pub is_shared: bool,
    #[serde(default)]
    pub corporation_id: Option<i64>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub admin_group_id: Option<i64>,
    #[serde(default)]
    pub manage_group_id: Option<i64>,
    #[serde(default)]
    pub use_group_id: Option<i64>,
    #[serde(default)]
    pub view_group_id: Option<i64>,
}

impl Default for BookmarkFolderRecord {
    fn default() -> Self {
        Self {
            folder_id: 0,
            owner_id: 0,
            folder_name: String::new(),
            is_shared: false,
            corporation_id: None,
            description: String::new(),
            admin_group_id: None,
            manage_group_id: None,
            use_group_id: None,
            view_group_id: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailRecord {
    pub message_id: i64,
    pub sender_id: i64,
    pub recipient_id: i64,
    pub subject: String,
    pub body: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum FleetRole {
    FleetCommander = 1,
    WingCommander = 2,
    SquadCommander = 3,
    #[default]
    SquadMember = 4,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetMemberRecord {
    pub character_id: i64,
    pub role: FleetRole,
    #[serde(default)]
    pub wing_id: Option<i64>,
    #[serde(default)]
    pub squad_id: Option<i64>,
    #[serde(default)]
    pub takes_fleet_warp: bool,
    #[serde(default = "default_true")]
    pub accepts_regroup: bool,
    #[serde(default = "default_true")]
    pub accepts_conduit_jumps: bool,
    #[serde(default)]
    pub job: u32,
    #[serde(default)]
    pub role_name: String,
    #[serde(default)]
    pub join_time_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetWingRecord {
    pub wing_id: i64,
    pub name: String,
    #[serde(default)]
    pub commander_id: Option<i64>,
    #[serde(default)]
    pub squad_ids: Vec<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetSquadRecord {
    pub squad_id: i64,
    pub wing_id: i64,
    pub name: String,
    #[serde(default)]
    pub commander_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetBroadcastRecord {
    pub broadcast_id: i64,
    pub broadcast_type: String,
    pub sender_id: i64,
    pub target_id: Option<i64>,
    pub solar_system_id: Option<SolarSystemId>,
    pub item_id: Option<i64>,
    pub created_at_ft: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FleetRecord {
    pub fleet_id: i64,
    pub boss_id: i64,
    pub members: Vec<i64>,
    pub wings: Vec<i64>,
    pub squads: Vec<i64>,
    pub free_move: bool,
    pub is_registered: bool,
    #[serde(default)]
    pub wing_details: HashMap<i64, FleetWingRecord>,
    #[serde(default)]
    pub squad_details: HashMap<i64, FleetSquadRecord>,
    #[serde(default)]
    pub member_details: HashMap<i64, FleetMemberRecord>,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub invites: HashSet<i64>,
    #[serde(default)]
    pub motd: String,
}

pub mod corp_roles {
    /// `corpRoleDirector` (V24 client `eve/common/lib/appConst.pyj`: `1 << 0`).
    pub const ROLE_DIRECTOR: u64 = 1 << 0;
    /// `corpRoleDeliveriesHangarTake` (V24 client `eve/common/lib/appConst.pyj`: `1 << 1`).
    pub const ROLE_DELIVERIES_HANGAR_TAKE: u64 = 1 << 1;
    /// `corpRoleDeliveriesHangarQuery` (V24 client `eve/common/lib/appConst.pyj`: `1 << 2`).
    pub const ROLE_DELIVERIES_HANGAR_QUERY: u64 = 1 << 2;
    /// `corpRoleDeliveriesHangarContainerTake` (V24 client `eve/common/lib/appConst.pyj`: `1 << 3`).
    pub const ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE: u64 = 1 << 3;
    pub const ROLE_PERSONNEL_MANAGER: u64 = 1 << 7;
    pub const ROLE_ACCOUNTANT: u64 = 1 << 8;
    pub const ROLE_SECURITY_OFFICER: u64 = 1 << 9;
    pub const ROLE_FACTORY_MANAGER: u64 = 1 << 10;
    pub const ROLE_STATION_MANAGER: u64 = 1 << 11;
    pub const ROLE_AUDITOR: u64 = 1 << 12;
    /// `corpRoleHangarCanTake1..7` (V24 client `appConst` / Crucible `EVE_Roles.h`: `1 << 13..=19`).
    pub const ROLE_HANGAR_CAN_TAKE: [u64; 7] = [1 << 13, 1 << 14, 1 << 15, 1 << 16, 1 << 17, 1 << 18, 1 << 19];
    /// `corpRoleHangarCanQuery1..7` (V24 client `appConst` / Crucible `EVE_Roles.h`: `1 << 20..=26`).
    pub const ROLE_HANGAR_CAN_QUERY: [u64; 7] = [1 << 20, 1 << 21, 1 << 22, 1 << 23, 1 << 24, 1 << 25, 1 << 26];
    /// `corpRoleAccountCanTake1..7` (V24 client `appConst` / Crucible `EVE_Roles.h`: `1 << 27..=33`).
    pub const ROLE_ACCOUNT_CAN_TAKE: [u64; 7] = [1 << 27, 1 << 28, 1 << 29, 1 << 30, 1 << 31, 1 << 32, 1 << 33];
    pub const ROLE_DIPLOMAT: u64 = 1 << 34;
    /// `corpRoleBrandManager` (V24 client `eve/common/lib/appConst.pyj`: `34359738368 = 1 << 35`).
    pub const ROLE_BRAND_MANAGER: u64 = 1 << 35;
    pub const ROLE_STARBASE_OPERATOR: u64 = 1 << 40;
    pub const ROLE_EQUIPMENT_CONFIG: u64 = 1 << 41;
    pub const ROLE_CONFIG_EQUIPMENT: u64 = ROLE_EQUIPMENT_CONFIG;
    /// `corpRoleContainerCanTake1..7` (V24 client `appConst` / Crucible `EVE_Roles.h`: `1 << 42..=48`).
    pub const ROLE_CONTAINER_CAN_TAKE: [u64; 7] = [1 << 42, 1 << 43, 1 << 44, 1 << 45, 1 << 46, 1 << 47, 1 << 48];
    /// `corpRoleRentOffice` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:156`: `1 << 49`).
    pub const ROLE_RENT_OFFICE: u64 = 1 << 49;
    /// `corpRoleRentFactorySlot` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:157`: `1 << 50`).
    pub const ROLE_RENT_FACTORY_FACILITY: u64 = 1 << 50;
    /// `corpRoleRentResearchSlot` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:158`: `1 << 51`).
    pub const ROLE_RENT_RESEARCH_FACILITY: u64 = 1 << 51;
    /// `corpRoleJuniorAccountant` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:159`: `1 << 52`).
    pub const ROLE_JUNIOR_ACCOUNTANT: u64 = 1 << 52;
    /// `corpRoleStarbaseConfig` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:160`: `1 << 53`).
    pub const ROLE_STARBASE_CONFIG: u64 = 1 << 53;
    /// `corpRoleTrader` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:161`: `1 << 54`).
    pub const ROLE_TRADER: u64 = 1 << 54;
    /// `corpRoleChatManager` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:162`: `1 << 55`).
    pub const ROLE_CHAT_MANAGER: u64 = 1 << 55;
    /// `corpRoleContractManager` (V24 client `eve/common/lib/appConst` / Crucible `EVE_Roles.h:163`: `1 << 56`).
    pub const ROLE_CONTRACT_MANAGER: u64 = 1 << 56;
    /// `corpRoleInfrastructureTacticalOfficer` (V24 client `appConst` / Crucible `EVE_Roles.h:164`: `1 << 57`).
    pub const ROLE_INFRASTRUCTURE_TACTICIAN: u64 = 1 << 57;
    /// `corpRoleStarbaseCaretaker` (V24 client `appConst` / Crucible `EVE_Roles.h:165`: `1 << 58`).
    pub const ROLE_STARBASE_CARETAKER: u64 = 1 << 58;
    /// `corpRoleFittingManager` (V24 client `appConst` / Crucible `EVE_Roles.h:166`: `1 << 59`).
    pub const ROLE_FITTING_MANAGER: u64 = 1 << 59;
    /// `corpRoleProjectManager` (V24 client `eve/common/lib/appConst.pyj`: `1152921504606846976 = 1 << 60`).
    pub const ROLE_PROJECT_MANAGER: u64 = 1 << 60;
    /// `corpRoleTerrestrialLogisticsOfficer` (V24 client `eve/common/lib/appConst.pyj`: `2305843009213693952 = 1 << 61`).
    pub const ROLE_TERRESTRIAL_LOGISTICS_OFFICER: u64 = 1 << 61;
    /// `corpRoleSkillPlanManager` (V24 client `eve/common/lib/appConst.pyj`: `4611686018427387904 = 1 << 62`).
    pub const ROLE_SKILL_PLAN_MANAGER: u64 = 1 << 62;
    /// Hangar division access/take (bits `13..=26`) + wallet division take (`ROLE_ACCOUNT_CAN_TAKE`, bits `27..=33`)
    /// subject to the 24-hour corporation role maturation delay.
    pub const CORP_DELAYED_DIVISION_ROLE_MASK: u64 = ((1u64 << 21) - 1) << 13;

    pub fn has_role(role_mask: u64, required: u64) -> bool {
        (role_mask & ROLE_DIRECTOR) != 0 || (role_mask & required) == required
    }

    /// Canonical corporation role definitions `(bitmask, client_role_name, esi_role_name)`
    /// shared by MachoNet `cache.Rowset("roles")`, ESI role codecs, and title bitmask resolution.
    pub const CORP_ROLE_NAMES: &[(u64, &str, &str)] = &[
        (ROLE_DIRECTOR, "Director", "Director"),
        (ROLE_DELIVERIES_HANGAR_TAKE, "Deliveries Hangar Take", "Deliveries_Take"),
        (ROLE_DELIVERIES_HANGAR_QUERY, "Deliveries Hangar Query", "Deliveries_Query"),
        (ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE, "Deliveries Hangar Container Take", "Deliveries_Container_Take"),
        (ROLE_PERSONNEL_MANAGER, "Personnel Manager", "Personnel_Manager"),
        (ROLE_ACCOUNTANT, "Accountant", "Accountant"),
        (ROLE_SECURITY_OFFICER, "Security Officer", "Security_Officer"),
        (ROLE_FACTORY_MANAGER, "Factory Manager", "Factory_Manager"),
        (ROLE_STATION_MANAGER, "Station Manager", "Station_Manager"),
        (ROLE_AUDITOR, "Auditor", "Auditor"),
        (ROLE_HANGAR_CAN_TAKE[0], "Hangar Can Take 1", "Hangar_Take_1"),
        (ROLE_HANGAR_CAN_TAKE[1], "Hangar Can Take 2", "Hangar_Take_2"),
        (ROLE_HANGAR_CAN_TAKE[2], "Hangar Can Take 3", "Hangar_Take_3"),
        (ROLE_HANGAR_CAN_TAKE[3], "Hangar Can Take 4", "Hangar_Take_4"),
        (ROLE_HANGAR_CAN_TAKE[4], "Hangar Can Take 5", "Hangar_Take_5"),
        (ROLE_HANGAR_CAN_TAKE[5], "Hangar Can Take 6", "Hangar_Take_6"),
        (ROLE_HANGAR_CAN_TAKE[6], "Hangar Can Take 7", "Hangar_Take_7"),
        (ROLE_HANGAR_CAN_QUERY[0], "Hangar Can Query 1", "Hangar_Query_1"),
        (ROLE_HANGAR_CAN_QUERY[1], "Hangar Can Query 2", "Hangar_Query_2"),
        (ROLE_HANGAR_CAN_QUERY[2], "Hangar Can Query 3", "Hangar_Query_3"),
        (ROLE_HANGAR_CAN_QUERY[3], "Hangar Can Query 4", "Hangar_Query_4"),
        (ROLE_HANGAR_CAN_QUERY[4], "Hangar Can Query 5", "Hangar_Query_5"),
        (ROLE_HANGAR_CAN_QUERY[5], "Hangar Can Query 6", "Hangar_Query_6"),
        (ROLE_HANGAR_CAN_QUERY[6], "Hangar Can Query 7", "Hangar_Query_7"),
        (ROLE_ACCOUNT_CAN_TAKE[0], "Account Can Take 1", "Account_Take_1"),
        (ROLE_ACCOUNT_CAN_TAKE[1], "Account Can Take 2", "Account_Take_2"),
        (ROLE_ACCOUNT_CAN_TAKE[2], "Account Can Take 3", "Account_Take_3"),
        (ROLE_ACCOUNT_CAN_TAKE[3], "Account Can Take 4", "Account_Take_4"),
        (ROLE_ACCOUNT_CAN_TAKE[4], "Account Can Take 5", "Account_Take_5"),
        (ROLE_ACCOUNT_CAN_TAKE[5], "Account Can Take 6", "Account_Take_6"),
        (ROLE_ACCOUNT_CAN_TAKE[6], "Account Can Take 7", "Account_Take_7"),
        (ROLE_DIPLOMAT, "Diplomat", "Diplomat"),
        (ROLE_BRAND_MANAGER, "Brand Manager", "Brand_Manager"),
        (ROLE_EQUIPMENT_CONFIG, "Equipment Config", "Config_Equipment"),
        (ROLE_CONTAINER_CAN_TAKE[0], "Container Can Take 1", "Container_Take_1"),
        (ROLE_CONTAINER_CAN_TAKE[1], "Container Can Take 2", "Container_Take_2"),
        (ROLE_CONTAINER_CAN_TAKE[2], "Container Can Take 3", "Container_Take_3"),
        (ROLE_CONTAINER_CAN_TAKE[3], "Container Can Take 4", "Container_Take_4"),
        (ROLE_CONTAINER_CAN_TAKE[4], "Container Can Take 5", "Container_Take_5"),
        (ROLE_CONTAINER_CAN_TAKE[5], "Container Can Take 6", "Container_Take_6"),
        (ROLE_CONTAINER_CAN_TAKE[6], "Container Can Take 7", "Container_Take_7"),
        (ROLE_RENT_OFFICE, "Can Rent Office", "Rent_Office"),
        (ROLE_RENT_FACTORY_FACILITY, "Can Rent Factory Slot", "Rent_Factory_Facility"),
        (ROLE_RENT_RESEARCH_FACILITY, "Can Rent Research Slot", "Rent_Research_Facility"),
        (ROLE_JUNIOR_ACCOUNTANT, "Junior Accountant", "Junior_Accountant"),
        (ROLE_STARBASE_CONFIG, "Starbase Config", "Config_Starbase_Equipment"),
        (ROLE_TRADER, "Trader", "Trader"),
        (ROLE_CHAT_MANAGER, "Chat Manager", "Communications_Officer"),
        (ROLE_CONTRACT_MANAGER, "Contract Manager", "Contract_Manager"),
        (ROLE_INFRASTRUCTURE_TACTICIAN, "Infrastructure Tactical Officer", "Starbase_Defense_Operator"),
        (ROLE_STARBASE_CARETAKER, "Starbase Caretaker", "Starbase_Fuel_Technician"),
        (ROLE_FITTING_MANAGER, "Fitting Manager", "Fitting_Manager"),
        (ROLE_PROJECT_MANAGER, "Project Manager", "Project_Manager"),
        (ROLE_TERRESTRIAL_LOGISTICS_OFFICER, "Terrestrial Logistics Officer", ""),
        (ROLE_SKILL_PLAN_MANAGER, "Skill Plan Manager", "Skill_Plan_Manager"),
    ];

    pub fn encode_corp_role_names(names: &[String]) -> u64 {
        let mut mask = 0u64;
        for name in names {
            for &(bit, client_name, esi_name) in CORP_ROLE_NAMES {
                if (!esi_name.is_empty() && name.eq_ignore_ascii_case(esi_name))
                    || name.eq_ignore_ascii_case(client_name)
                {
                    mask |= bit;
                }
            }
        }
        mask
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpApplicationRecord {
    pub application_id: i64,
    pub character_id: i64,
    pub corporation_id: i64,
    pub message: String,
    pub created_unix: u64,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpWalletDivisionRecord {
    pub division_id: u8,
    pub name: String,
    pub balance: IskCents,
}

/// Corporation banner/UI typeface configured at corporation creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CorpTypeface {
    String(String),
    Integer(i64),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorporationRecord {
    pub corporation_id: i64,
    pub name: String,
    pub ticker: String,
    pub ceo_id: i64,
    pub alliance_id: Option<i64>,
    pub tax_rate: f64,
    #[serde(default)]
    pub loyalty_point_tax_rate: Option<f64>,
    #[serde(default)]
    pub typeface: Option<CorpTypeface>,
    #[serde(default)]
    pub(crate) master_wallet: IskCents,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub members: HashSet<i64>,
    #[serde(default)]
    pub member_roles: HashMap<i64, u64>,
    #[serde(default)]
    pub applications: HashMap<i64, CorpApplicationRecord>,
    #[serde(default)]
    pub wallet_divisions: Vec<CorpWalletDivisionRecord>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub hq_station_id: Option<i64>,
}

impl CorporationRecord {
    pub fn new(
        corporation_id: i64,
        name: impl Into<String>,
        ticker: impl Into<String>,
        ceo_id: i64,
    ) -> Self {
        Self {
            corporation_id,
            name: name.into(),
            ticker: ticker.into(),
            ceo_id,
            wallet_divisions: Self::default_wallet_divisions(IskCents(0)),
            ..Default::default()
        }
    }

    pub fn with_master_wallet(mut self, balance: IskCents) -> Self {
        self.set_division_balance(1, balance);
        self
    }

    pub fn master_wallet_balance(&self) -> IskCents {
        self.division_balance(1)
    }

    /// Returns `true` when `char_id` is the CEO or an explicit member of this corporation.
    pub fn is_member_or_ceo(&self, char_id: i64) -> bool {
        self.ceo_id == char_id || self.members.contains(&char_id)
    }

    /// Returns the explicitly stored base role mask for `char_id`, if an entry exists.
    pub fn member_base_roles_opt(&self, char_id: i64) -> Option<u64> {
        self.member_roles.get(&char_id).copied()
    }

    /// Returns the explicitly stored base role mask for `char_id`, defaulting to `0`.
    pub fn member_base_roles(&self, char_id: i64) -> u64 {
        self.member_base_roles_opt(char_id).unwrap_or(0)
    }

    /// Returns the corporation's effective loyalty-point tax rate in `[0.0, 1.0]`, falling back to `tax_rate`.
    pub fn effective_lp_tax_rate(&self) -> f64 {
        self.loyalty_point_tax_rate
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(self.tax_rate)
    }

    pub fn default_wallet_divisions(master_wallet: IskCents) -> Vec<CorpWalletDivisionRecord> {
        (1..=7)
            .map(|d| CorpWalletDivisionRecord {
                division_id: d,
                name: if d == 1 {
                    "Master Wallet".to_string()
                } else {
                    format!("Division {d}")
                },
                balance: if d == 1 { master_wallet } else { IskCents(0) },
            })
            .collect()
    }

    pub fn ensure_wallet_divisions(&mut self) {
        for d in 1..=7u8 {
            if !self.wallet_divisions.iter().any(|w| w.division_id == d) {
                self.wallet_divisions.push(CorpWalletDivisionRecord {
                    division_id: d,
                    name: if d == 1 {
                        "Master Wallet".to_string()
                    } else {
                        format!("Division {d}")
                    },
                    balance: if d == 1 {
                        self.master_wallet
                    } else {
                        IskCents(0)
                    },
                });
            }
        }
        self.wallet_divisions.sort_by_key(|w| w.division_id);
        if let Some(div1) = self.wallet_divisions.iter_mut().find(|w| w.division_id == 1) {
            if div1.balance.0 == 0 && self.master_wallet.0 != 0 {
                div1.balance = self.master_wallet;
            } else {
                self.master_wallet = div1.balance;
            }
        }
    }

    pub fn division_balance(&self, division_id: u8) -> IskCents {
        if let Some(div) = self
            .wallet_divisions
            .iter()
            .find(|w| w.division_id == division_id)
        {
            if division_id == 1 && div.balance.0 == 0 && self.master_wallet.0 != 0 {
                return self.master_wallet;
            }
            return div.balance;
        }
        if division_id == 1 {
            self.master_wallet
        } else {
            IskCents(0)
        }
    }

    pub fn set_division_balance(&mut self, division_id: u8, balance: IskCents) {
        self.ensure_wallet_divisions();
        if let Some(div) = self
            .wallet_divisions
            .iter_mut()
            .find(|w| w.division_id == division_id)
        {
            div.balance = balance;
        }
        if division_id == 1 {
            self.master_wallet = balance;
        }
    }

    pub fn credit_division(&mut self, division_id: u8, amount: IskCents) -> IskCents {
        let cur = self.division_balance(division_id);
        let next = cur.checked_add(amount).unwrap_or(cur);
        self.set_division_balance(division_id, next);
        next
    }

    pub fn debit_division(&mut self, division_id: u8, amount: IskCents) -> Option<IskCents> {
        if amount.0 < 0 {
            return None;
        }
        let cur = self.division_balance(division_id);
        let next = cur.checked_sub(amount)?;
        if next.0 < 0 {
            return None;
        }
        self.set_division_balance(division_id, next);
        Some(next)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatChannelRecord {
    pub channel_id: String,
    pub name: String,
    pub motd: String,
    pub owner_id: Option<i64>,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub members: HashSet<i64>,
    pub is_system_local: bool,
    pub solar_system_id: Option<SolarSystemId>,
    pub is_private: bool,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub operators: HashSet<i64>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub is_delayed_local: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatMessageRecord {
    pub message_id: i64,
    pub channel_id: String,
    pub sender_id: i64,
    pub sender_name: String,
    pub message: String,
    pub timestamp_ft: i64,
}

/// Typed origin classification for [`CosmicSignatureRecord`].
///
/// Centralizes how scanning read paths distinguish native probe-scannable system signatures from
/// cross-system wormhole mirrors (`K162`), dungeon mirrors, phased asteroid fields, and
/// exploration-provider sites so no caller relies on divergent ad-hoc prefix checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CosmicSignatureKind {
    #[default]
    Native,
    WormholeMirror,
    DungeonSite,
    PhasedAsteroid,
    ExplorationSite,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CosmicSignatureRecord {
    pub signature_id: String,
    pub solar_system_id: SolarSystemId,
    pub sig_group: String,
    pub type_name: String,
    pub position: [f64; 3],
    pub signal_strength: f64,
    pub wormhole_type_id: Option<TypeId>,
    pub destination_system_id: Option<SolarSystemId>,
    pub created_unix: u64,
    pub lifetime_seconds: u64,
    pub max_mass_kg: f64,
    pub remaining_mass_kg: f64,
    pub max_jump_mass_kg: f64,
    pub collapsed: bool,
}

impl CosmicSignatureRecord {
    /// Returns `true` when this signature has not collapsed and has not reached its lifetime deadline.
    pub const fn is_active(&self, now_unix: u64) -> bool {
        !self.collapsed
            && (self.lifetime_seconds == 0
                || now_unix < self.created_unix.saturating_add(self.lifetime_seconds))
    }

    /// Classifies this signature's origin using one canonical rule across all scanning modules.
    pub fn classify_kind(&self) -> CosmicSignatureKind {
        let id = self.signature_id.as_str();
        if id.starts_with("K162-") {
            return CosmicSignatureKind::WormholeMirror;
        }
        if id.starts_with("DNG-") {
            return CosmicSignatureKind::DungeonSite;
        }
        if id.starts_with("PHS-") {
            return CosmicSignatureKind::PhasedAsteroid;
        }
        if id.starts_with("DED-")
            || id.starts_with("DSG-")
            || id.starts_with("GHO-")
            || id.starts_with("SLC-")
            || id
                .strip_prefix("DAT-")
                .or_else(|| id.strip_prefix("REL-"))
                .is_some_and(|rest| {
                    rest.split('-')
                        .next()
                        .and_then(|head| head.parse::<SolarSystemId>().ok())
                        == Some(self.solar_system_id)
                })
        {
            return CosmicSignatureKind::ExplorationSite;
        }
        CosmicSignatureKind::Native
    }

    /// Returns `true` when this signature is a native system signature seeded for probe scanning
    /// (excluding mirrors, dungeon proxies, phased fields, and exploration-provider overlays).
    pub fn is_native_scan_signature(&self) -> bool {
        self.classify_kind() == CosmicSignatureKind::Native
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CosmicAnomalyRecord {
    pub anomaly_id: String,
    pub solar_system_id: SolarSystemId,
    pub name: String,
    pub anomaly_type: String, // "Ore", "Combat"
    pub position: [f64; 3],
    pub signal_strength: f64, // 1.0 (always visible without probing)
    pub ore_types: Vec<TypeId>,
    pub remaining_volume: f64,
    pub created_unix: u64,
    pub lifetime_seconds: u64,
    pub cleared: bool,
}

impl CosmicAnomalyRecord {
    /// Returns `true` when this anomaly has not been cleared and has not passed its lifetime deadline.
    pub const fn is_active(&self, now_unix: u64) -> bool {
        !self.cleared
            && (self.lifetime_seconds == 0
                || now_unix < self.created_unix.saturating_add(self.lifetime_seconds))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AllianceRecord {
    pub alliance_id: i64,
    pub name: String,
    pub short_name: String,
    pub executor_corp_id: i64,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub member_corp_ids: HashSet<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WarRecord {
    pub war_id: i64,
    pub aggressor_corp_id: i64,
    pub defender_corp_id: i64,
    pub mutual: bool,
    pub started_unix: u64,
    pub active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpProjectRecord {
    pub project_id: i64,
    pub corporation_id: i64,
    pub name: String,
    pub target_quantity: u64,
    pub current_quantity: u64,
    pub isk_per_unit: IskCents,
    pub escrow_remaining: IskCents,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillmailRecord {
    pub kill_id: i64,
    pub victim_character_id: i64,
    pub attacker_character_id: i64,
    pub solar_system_id: SolarSystemId,
    pub ship_type_id: TypeId,
    pub total_value_isk: f64,
    /// Server time of the kill (`0` for legacy records written before it was recorded).
    #[serde(default)]
    pub killed_unix: u64,
    /// Victim / final-blow attacker corporation and alliance *at kill time*, so later corp
    /// changes never move a kill into or out of a war (`0` / `None` when unknown).
    #[serde(default)]
    pub victim_corp_id: i64,
    #[serde(default)]
    pub victim_alliance_id: Option<i64>,
    #[serde(default)]
    pub attacker_corp_id: i64,
    #[serde(default)]
    pub attacker_alliance_id: Option<i64>,
    /// `true` when `WorldStateSnapshot::record_killmail` definitively stamped kill-time
    /// affiliations (`*_alliance_id == None` means solo/no alliance at kill time, never later
    /// alliance membership). `false` for legacy or manually constructed raw records.
    #[serde(default)]
    pub affiliations_stamped: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillRightRecord {
    pub kill_right_id: i64,
    pub owner_id: i64,
    pub target_id: i64,
    pub activation_fee: IskCents,
    pub is_active_suspect: bool,
}

fn default_structure_hp() -> f64 {
    5_000.0
}

/// Canonical typed lifecycle state for [`UpwellStructureRecord`].
///
/// Parsing is ASCII case-insensitive so any persisted or legacy casing (such as `"destroyed"` vs
/// `"Destroyed"`) resolves identically across structure, sovereignty, and combat handlers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StructureState {
    Unanchored,
    Unanchoring,
    Anchored,
    AnchorVulnerable,
    Anchoring,
    OnlineDeprecated,
    NoCore,
    Onlining,
    OnliningVulnerable,
    Online,
    ShieldVulnerable,
    ArmorReinforced,
    ArmorVulnerable,
    HullReinforced,
    HullVulnerable,
    DeployVulnerable,
    FobInvulnerable,
    LowPower,
    Abandoned,
    Reinforced,
    Destroyed,
    Unknown,
}

impl StructureState {
    /// Parses a persisted or wire structure state string case-insensitively into a typed state.
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("Unanchored") {
            Self::Unanchored
        } else if trimmed.eq_ignore_ascii_case("Unanchoring") {
            Self::Unanchoring
        } else if trimmed.eq_ignore_ascii_case("Anchored") {
            Self::Anchored
        } else if trimmed.eq_ignore_ascii_case("AnchorVulnerable") {
            Self::AnchorVulnerable
        } else if trimmed.eq_ignore_ascii_case("Anchoring") {
            Self::Anchoring
        } else if trimmed.eq_ignore_ascii_case("OnlineDeprecated") {
            Self::OnlineDeprecated
        } else if trimmed.eq_ignore_ascii_case("NoCore") {
            Self::NoCore
        } else if trimmed.eq_ignore_ascii_case("Onlining") {
            Self::Onlining
        } else if trimmed.eq_ignore_ascii_case("OnliningVulnerable") {
            Self::OnliningVulnerable
        } else if trimmed.eq_ignore_ascii_case("Online") {
            Self::Online
        } else if trimmed.eq_ignore_ascii_case("ShieldVulnerable") {
            Self::ShieldVulnerable
        } else if trimmed.eq_ignore_ascii_case("ArmorReinforced")
            || trimmed.eq_ignore_ascii_case("ArmorReinforce")
        {
            Self::ArmorReinforced
        } else if trimmed.eq_ignore_ascii_case("ArmorVulnerable") {
            Self::ArmorVulnerable
        } else if trimmed.eq_ignore_ascii_case("HullReinforced")
            || trimmed.eq_ignore_ascii_case("HullReinforce")
        {
            Self::HullReinforced
        } else if trimmed.eq_ignore_ascii_case("HullVulnerable") {
            Self::HullVulnerable
        } else if trimmed.eq_ignore_ascii_case("DeployVulnerable") {
            Self::DeployVulnerable
        } else if trimmed.eq_ignore_ascii_case("FobInvulnerable") {
            Self::FobInvulnerable
        } else if trimmed.eq_ignore_ascii_case("LowPower") {
            Self::LowPower
        } else if trimmed.eq_ignore_ascii_case("Abandoned") {
            Self::Abandoned
        } else if trimmed.eq_ignore_ascii_case("Reinforced") {
            Self::Reinforced
        } else if trimmed.eq_ignore_ascii_case("Destroyed") {
            Self::Destroyed
        } else {
            Self::Unknown
        }
    }

    /// Returns the canonical PascalCase wire string for this structure state.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unanchored => "Unanchored",
            Self::Unanchoring => "Unanchoring",
            Self::Anchored => "Anchored",
            Self::AnchorVulnerable => "AnchorVulnerable",
            Self::Anchoring => "Anchoring",
            Self::OnlineDeprecated => "OnlineDeprecated",
            Self::NoCore => "NoCore",
            Self::Onlining => "Onlining",
            Self::OnliningVulnerable => "OnliningVulnerable",
            Self::Online => "Online",
            Self::ShieldVulnerable => "ShieldVulnerable",
            Self::ArmorReinforced => "ArmorReinforced",
            Self::ArmorVulnerable => "ArmorVulnerable",
            Self::HullReinforced => "HullReinforced",
            Self::HullVulnerable => "HullVulnerable",
            Self::DeployVulnerable => "DeployVulnerable",
            Self::FobInvulnerable => "FobInvulnerable",
            Self::LowPower => "LowPower",
            Self::Abandoned => "Abandoned",
            Self::Reinforced => "Reinforced",
            Self::Destroyed => "Destroyed",
            Self::Unknown => "Unknown",
        }
    }

    /// Returns `true` when the structure is anchored or in any active/reinforced operational state.
    pub const fn is_anchored_state(self) -> bool {
        !matches!(self, Self::Unanchored | Self::Destroyed | Self::Unknown)
    }

    /// Returns `true` when the structure has been destroyed.
    pub const fn is_destroyed(self) -> bool {
        matches!(self, Self::Destroyed)
    }

    /// Returns `true` when the structure is in a lifecycle state that forbids corporation ownership transfer.
    pub const fn blocks_corp_transfer(self) -> bool {
        matches!(
            self,
            Self::ArmorReinforced
                | Self::HullReinforced
                | Self::Reinforced
                | Self::Anchoring
                | Self::AnchorVulnerable
                | Self::Unanchoring
                | Self::Unanchored
                | Self::Destroyed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UpwellStructureRecord {
    pub structure_id: i64,
    pub type_id: TypeId,
    pub owner_corp_id: i64,
    pub solar_system_id: SolarSystemId,
    pub name: String,
    pub position: [f64; 3],
    pub state: String, // Canonical values defined by `StructureState`
    pub quantum_core_installed: bool,
    pub fuel_blocks: u32,
    #[serde(default = "default_structure_hp")]
    pub shield_hp: f64,
    #[serde(default = "default_structure_hp")]
    pub armor_hp: f64,
    #[serde(default = "default_structure_hp")]
    pub hull_hp: f64,
    #[serde(default)]
    pub reinforced_until_unix: u64,
    #[serde(default)]
    pub last_damage_tick: u64,
    #[serde(default)]
    pub last_damage_unix: u64,
    #[serde(default)]
    pub self_destruct_at_unix: Option<u64>,
}

impl UpwellStructureRecord {
    /// Parses `self.state` case-insensitively into a typed [`StructureState`].
    pub fn parsed_state(&self) -> StructureState {
        StructureState::parse(&self.state)
    }

    /// Returns `true` if the structure is destroyed regardless of stored state casing.
    pub fn is_destroyed(&self) -> bool {
        self.parsed_state().is_destroyed()
    }

    /// Writes the canonical wire representation of `state` into `self.state`.
    pub fn set_state(&mut self, state: StructureState) {
        self.state = state.as_str().to_string();
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SystemDynamicState {
    pub solar_system_id: SolarSystemId,
    pub dbs_multiplier: f64,
    pub ess_main_bank: IskCents,
    pub ess_reserve_bank: IskCents,
    #[serde(default)]
    pub ess_linked_character_id: Option<i64>,
    #[serde(default)]
    pub ess_link_started_tick: Option<u64>,
    #[serde(default)]
    pub ess_cycle_started_unix: u64,
    #[serde(default)]
    pub ess_main_bank_contributors: HashMap<i64, i64>,
    pub sov_alliance_id: Option<i64>,
    pub military_index: u8,
    pub industrial_index: u8,
    pub strategic_index: u8,
    pub fw_contested_pct: f64,
    pub insurgency_corruption_stage: u8,
    pub insurgency_suppression_stage: u8,
    pub wormhole_remaining_mass_kg: f64,
    #[serde(default)]
    pub wormhole_destination_system_id: Option<SolarSystemId>,
    #[serde(default)]
    pub signature_position: Option<[f64; 3]>,
    #[serde(default)]
    pub fw_complex_position: Option<[f64; 3]>,
    #[serde(default)]
    pub fw_capture_seconds_elapsed: u64,
    #[serde(default)]
    pub fw_capture_duration_seconds: u64,
    #[serde(default)]
    pub last_fw_capture_tick: u64,
    #[serde(default)]
    pub last_sov_claim_tick: u64,
}


#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StandingTransactionRecord {
    pub event_id: i64,
    pub from_id: i64,
    pub to_id: i64,
    pub modification: f64,
    pub event_type_id: i64,
}

/// Append-only GM slash command audit entry persisted in SQLite `gm_audit_log` (`ECO-86`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GmAuditEntry {
    pub id: i64,
    pub char_id: i64,
    pub cmd: String,
    pub ts_unix: u64,
    pub ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AsteroidRecord {
    pub asteroid_id: i64,
    pub solar_system_id: u32,
    pub belt_id: i64,
    pub type_id: u32,
    pub quantity: i64,
    pub initial_quantity: i64,
    pub position: (f64, f64, f64),
    pub radius: f64,
}


pub use crate::snapshot_ext::*;
#[cfg(test)] #[path = "types_unit_tests.rs"] mod types_unit_tests;

#[cfg(test)]
mod corp_flag_unit_tests {
    use super::*;

    #[test]
    fn corp_division_flag_roundtrip_and_boundaries() {
        assert_eq!(CORP_HANGAR_DIVISION_COUNT, 7);
        assert_eq!(CORP_HANGAR_FLAGS.len(), CORP_HANGAR_DIVISION_COUNT);
        assert_eq!(CORP_HANGAR_FIRST_FLAG, InventoryFlag::CorpSAG1 as u16);
        assert_eq!(CORP_HANGAR_LAST_FLAG, InventoryFlag::CorpSAG7 as u16);
        assert_eq!(CORP_HANGAR_FIRST_FLAG, 116);
        assert_eq!(CORP_HANGAR_LAST_FLAG, 122);

        for (i, &expected_flag) in CORP_HANGAR_FLAGS.iter().enumerate() {
            assert_eq!(corp_flag_from_division(i), Some(expected_flag));
            assert_eq!(InventoryFlag::from_corp_division(i), Some(expected_flag));
            assert_eq!(corp_division_from_flag(expected_flag), Some(i));
            assert_eq!(expected_flag.corp_division(), Some(i));
            assert_eq!(corp_division_from_flag_id(expected_flag as i64), Some(i));
            assert!(is_corp_hangar_flag(expected_flag));
            assert!(expected_flag.is_corp_hangar());
            assert!(is_corp_hangar_flag_id(expected_flag as i64));
        }

        // Out-of-range divisions
        assert_eq!(corp_flag_from_division(7), None);
        assert_eq!(corp_flag_from_division(usize::MAX), None);
        assert_eq!(InventoryFlag::from_corp_division(7), None);

        // Non-corp-hangar enum variants
        for non_corp in [
            InventoryFlag::None,
            InventoryFlag::Hangar,
            InventoryFlag::Cargo,
            InventoryFlag::CorpDeliveries,
            InventoryFlag::Locked,
            InventoryFlag::Deliveries,
        ] {
            assert_eq!(corp_division_from_flag(non_corp), None);
            assert!(!is_corp_hangar_flag(non_corp));
            assert!(!non_corp.is_corp_hangar());
            assert_eq!(corp_division_from_flag_id(non_corp as i64), None);
            assert!(!is_corp_hangar_flag_id(non_corp as i64));
        }

        // Out-of-range numeric IDs (including Track 2 boundary 115, upper bound 123, negatives, u16 wrap)
        for bad_id in [0_i64, -1, 115, 123, i64::MIN, i64::MAX, (1_i64 << 16) + 116] {
            assert_eq!(corp_division_from_flag_id(bad_id), None);
            assert!(!is_corp_hangar_flag_id(bad_id));
        }
    }
}

