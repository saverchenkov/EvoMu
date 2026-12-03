//! Account management, Argon2id credentials, session locks, and OAuth2/PKCE SSO tokens.

use crate::persistence::WorldRepository;
use crate::sqlite_store;
use crate::types::*;
use std::collections::HashMap;

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, val) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(val);
        }
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256_bytes(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner_in = Vec::with_capacity(64 + message.len());
    inner_in.extend_from_slice(&ipad);
    inner_in.extend_from_slice(message);
    let inner_hash = sha256_bytes(&inner_in);

    let mut outer_in = Vec::with_capacity(64 + 32);
    outer_in.extend_from_slice(&opad);
    outer_in.extend_from_slice(&inner_hash);
    sha256_bytes(&outer_in)
}

const B64URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn base64url_encode_no_pad(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64URL_ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[(triple & 0x3f) as usize] as char);
        }
    }
    out
}

pub fn base64url_decode_no_pad(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim_end_matches('=');
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return Err("Invalid base64url character".into()),
        };
        vals.push(v as u32);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    for chunk in vals.chunks(4) {
        match chunk.len() {
            4 => {
                let n = (chunk[0] << 18) | (chunk[1] << 12) | (chunk[2] << 6) | chunk[3];
                out.extend_from_slice(&[((n >> 16) & 0xff) as u8, ((n >> 8) & 0xff) as u8, (n & 0xff) as u8]);
            }
            3 => {
                let n = (chunk[0] << 18) | (chunk[1] << 12) | (chunk[2] << 6);
                out.extend_from_slice(&[((n >> 16) & 0xff) as u8, ((n >> 8) & 0xff) as u8]);
            }
            2 => {
                let n = (chunk[0] << 18) | (chunk[1] << 12);
                out.push(((n >> 16) & 0xff) as u8);
            }
            _ => return Err("Invalid base64url length".into()),
        }
    }
    Ok(out)
}

pub mod service_roles {
    /// `ROLE_GMS` (`1 << 38` = `274877906944`)
    pub const ROLE_GMS: u64 = 0x0000_0040_0000_0000;
    /// `ROLE_WORLDMOD` (`1 << 49` = `0x0002_0000_0000_0000`)
    pub const ROLE_WORLDMOD: u64 = 0x0002_0000_0000_0000;
    /// `ROLE_GMH` (`1 << 53` = `9007199254740992`)
    pub const ROLE_GMH: u64 = 0x0020_0000_0000_0000;
    /// `ROLE_GML` (`1 << 54` = `18014398509481984`)
    pub const ROLE_GML: u64 = 0x0040_0000_0000_0000;
    /// `ROLE_CONTENT` (`1 << 55` = `36028797018963968`)
    pub const ROLE_CONTENT: u64 = 0x0080_0000_0000_0000;
    /// `ROLE_ADMIN` (`1 << 56` = `72057594037927936`)
    pub const ROLE_ADMIN: u64 = 0x0100_0000_0000_0000;
    /// `ROLE_PLAYER` (`1 << 61` = `2305843009213693952`)
    pub const ROLE_PLAYER: u64 = 0x2000_0000_0000_0000;
    /// `ROLE_LOGIN` (`1 << 62` = `4611686018427387904`)
    pub const ROLE_LOGIN: u64 = 0x4000_0000_0000_0000;
    /// Default role mask for standard player accounts (`0` GM bits).
    pub const ROLE_PLAYER_DEFAULT: u64 = ROLE_PLAYER | ROLE_LOGIN;
    /// Combined GM / admin authorization bitmask (`ROLE_GML | ROLE_GMH | ROLE_GMS | ROLE_ADMIN | ROLE_WORLDMOD`).
    pub const ROLE_GM_MASK: u64 = ROLE_GML | ROLE_GMH | ROLE_GMS | ROLE_ADMIN | ROLE_WORLDMOD;
    /// Default role mask for provisioned GM / admin accounts.
    pub const ROLE_GM_DEFAULT: u64 = ROLE_PLAYER_DEFAULT | ROLE_GM_MASK;
}

fn legacy_account_create_date_unix(snap: &WorldStateSnapshot, uid: u64) -> Option<u64> {
    #[derive(serde::Deserialize, Default)]
    struct LegacyAccountCreateDateStore {
        #[serde(default)]
        account_create_date: HashMap<u64, i64>,
    }
    let json = snap.item_custom_names.get(&-10_000_004)?;
    let parsed: LegacyAccountCreateDateStore = serde_json::from_str(json).ok()?;
    let ticks = parsed.account_create_date.get(&uid).copied()?;
    crate::clock::WallFileTime::from_ticks(ticks)
        .to_unix_secs_floor()
        .filter(|&u| u > 0)
}

/// Resolves the initial `account_created_unix` timestamp for an account lacking a typed entry,
/// taking the earlier of any legacy `AccountServicesStore.account_create_date` FILETIME (passed
/// explicitly or parsed from `item_custom_names[-10_000_004]`) and the earliest positive
/// `character.create_date_unix`, falling back to `now_unix` only when neither exists.
pub fn resolve_legacy_account_created_unix(
    snap: &WorldStateSnapshot,
    uid: u64,
    legacy_store_ticks_override: Option<i64>,
    now_unix: u64,
) -> u64 {
    let legacy_store_unix = legacy_store_ticks_override
        .and_then(|ticks| {
            crate::clock::WallFileTime::from_ticks(ticks)
                .to_unix_secs_floor()
                .filter(|&u| u > 0)
        })
        .or_else(|| legacy_account_create_date_unix(snap, uid));
    let earliest_char_unix = snap
        .characters
        .values()
        .filter(|c| c.user_id == uid && c.create_date_unix > 0)
        .map(|c| c.create_date_unix)
        .min();
    match (legacy_store_unix, earliest_char_unix) {
        (Some(s), Some(c)) => s.min(c),
        (Some(s), None) => s,
        (None, Some(c)) => c,
        (None, None) => now_unix,
    }
}

impl WorldRepository {
    /// Generates a 32-byte (256-bit) cryptographically random secret from OS CSPRNG (cross-platform),
    /// or from `EVOMU_SSO_JWT_SECRET` when explicitly configured with at least 32 bytes (`R34-P0-1`).
    pub(crate) fn generate_random_secret_32() -> [u8; 32] {
        if let Ok(env_secret) = std::env::var("EVOMU_SSO_JWT_SECRET") {
            let trimmed = env_secret.trim();
            if trimmed.len() >= 32 {
                return sha256_bytes(trimmed.as_bytes());
            }
        }
        let mut secret = [0u8; 32];
        getrandom::getrandom(&mut secret)
            .expect("OS CSPRNG must be available to initialize JWT signing secret");
        secret
    }

    /// Generates a 16-byte random per-account salt encoded as 32 lowercase hex characters from OS CSPRNG (cross-platform).
    pub(crate) fn generate_random_salt_hex() -> String {
        let mut salt_bytes = [0u8; 16];
        getrandom::getrandom(&mut salt_bytes)
            .expect("OS CSPRNG must be available to generate password salt");
        salt_bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Computes a salted Argon2id (`v=19, m=19456, t=2, p=1` OWASP minimum) credential digest
    /// (`$argon2id$v=19$m=19456,t=2,p=1$<salt_hex>$<digest_hex>`) from an explicit per-account
    /// salt and raw client password token without any pass-the-hash bypass (`D-4`, `R21-P1-3`).
    pub fn hash_password_with_salt(username: &str, salt_hex: &str, raw_password_token: &str) -> String {
        Self::hash_password_with_params(username, salt_hex, raw_password_token, 19_456, 2, 1)
    }

    fn hash_password_with_params(
        username: &str, salt_hex: &str, raw_password_token: &str,
        m_cost: u32, t_cost: u32, p_cost: u32,
    ) -> String {
        use argon2::{Algorithm, Argon2, Params, Version};
        let params =
            Params::new(m_cost, t_cost, p_cost, Some(32)).expect("valid Argon2id parameters");
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let salt_material = format!("evomu-auth-argon2id:{username}:{salt_hex}");
        let mut digest = [0u8; 32];
        argon2
            .hash_password_into(
                raw_password_token.as_bytes(),
                salt_material.as_bytes(),
                &mut digest,
            )
            .expect("Argon2id hash_password_into succeeds");
        use std::fmt::Write as _;
        let mut out = format!("$argon2id$v=19$m={m_cost},t={t_cost},p={p_cost}${salt_hex}$");
        for byte in digest {
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    fn hash_password_with_salt_sha256_legacy(
        username: &str,
        salt_hex: &str,
        raw_password_token: &str,
    ) -> String {
        let mut digest = sha256_bytes(
            format!("evomu-auth-v1:{salt_hex}:{username}:{raw_password_token}").as_bytes(),
        );
        for round in 0..256u16 {
            let mut input =
                Vec::with_capacity(64 + salt_hex.len() + username.len() + raw_password_token.len());
            input.extend_from_slice(&digest);
            input.extend_from_slice(&round.to_be_bytes());
            input.extend_from_slice(salt_hex.as_bytes());
            input.push(b':');
            input.extend_from_slice(username.as_bytes());
            input.push(b':');
            input.extend_from_slice(raw_password_token.as_bytes());
            digest = sha256_bytes(&input);
        }
        use std::fmt::Write as _;
        let mut hex = format!("sha256$v1${salt_hex}$");
        for byte in digest {
            let _ = write!(&mut hex, "{byte:02x}");
        }
        hex
    }

    /// Derives a newly salted Argon2id credential digest (`$argon2id$v=19$m=19456,t=2,p=1$<salt_hex>$<digest_hex>`)
    /// using a fresh 16-byte random per-account salt (`D-4`, `OF-24`, `R21-P1-3`).
    pub fn hash_password_token(username: &str, raw_password_token: &str) -> String {
        let salt_hex = Self::generate_random_salt_hex();
        Self::hash_password_with_salt(username, &salt_hex, raw_password_token)
    }

    pub fn provision_player_account(&self, username: &str, password_token: &str) -> u64 {
        if let Ok(existing) = self.authenticate(username, password_token) {
            return existing.user_id;
        }
        let hashed_token = Self::hash_password_token(username, password_token);
        let created_at_unix = self.now_unix_secs();
        let user_id = self.try_with_mut_snapshot(|snap| {
            if let Some(existing) = snap.accounts.get_mut(username) {
                existing.password_token = hashed_token;
                let existing_uid = existing.user_id;
                let fallback_created = resolve_legacy_account_created_unix(
                    snap,
                    existing_uid,
                    None,
                    created_at_unix,
                );
                snap.cluster_and_runtime
                    .account_created_unix
                    .entry(existing_uid)
                    .or_insert(fallback_created);
                return Ok::<u64, std::convert::Infallible>(existing_uid);
            }
            let user_id = snap.accounts.values().map(|a| a.user_id).max().unwrap_or(0) + 1;
            snap.accounts.insert(
                username.to_string(),
                AccountRecord {
                    user_id,
                    username: username.to_string(),
                    password_token: hashed_token,
                    role: service_roles::ROLE_PLAYER_DEFAULT,
                    banned_until_unix: None,
                    ban_reason: None,
                },
            );
            snap.cluster_and_runtime
                .account_created_unix
                .entry(user_id)
                .or_insert(created_at_unix);
            Ok::<u64, std::convert::Infallible>(user_id)
        })
        .unwrap();
        let _ = self.commit_entity_counter_sync();
        user_id
    }

    /// Explicitly and idempotently provisions a GM / administrator account (`role = ROLE_GM_DEFAULT`) outside of the default player seed (`R23-P1-4`, `S-9`).
    pub fn provision_gm_account(
        &self,
        username: &str,
        password_token: &str,
        char_id: i64,
        char_name: &str,
    ) {
        let already_complete = self.authenticate(username, password_token).is_ok()
            && self.with_snapshot(|snap| {
                snap.characters.get(&char_id).is_some_and(|c| {
                    c.race_id > 0 && c.bloodline_id > 0 && snap.skills.contains_key(&char_id)
                })
            });
        if already_complete {
            return;
        }
        let hashed_token = Self::hash_password_token(username, password_token);
        // Resolve SDE outside `try_with_mut_snapshot` to preserve lock ordering with test env guards.
        let mut root_type_ids = vec![587_u32];
        self.with_snapshot(|snap| {
            if let Some(ch) = snap.characters.get(&char_id) {
                if !snap.skills.contains_key(&char_id) && ch.active_ship_id > 0 {
                    if let Some(ship) = snap.items.get(&ch.active_ship_id) {
                        if !root_type_ids.contains(&ship.type_id) {
                            root_type_ids.push(ship.type_id);
                        }
                        for it in snap.items.values() {
                            if it.location_id == ch.active_ship_id
                                && WorldStateSnapshot::is_fitted_slot_flag(it.flag)
                                && !root_type_ids.contains(&it.type_id)
                            {
                                root_type_ids.push(it.type_id);
                            }
                        }
                    }
                }
            }
        });
        let shared_sde = Self::open_skill_sde_subset_for_types(&root_type_ids);
        let default_gm_ship_skills = if let Some(sde) = shared_sde.as_deref() {
            Self::derived_skills_for_types(sde, [587])
        } else {
            HashMap::from([
                (
                    3327,
                    TrainedSkillRecord {
                        type_id: 3327,
                        level: 1,
                        skill_points: 250.0,
                    },
                ),
                (
                    3329,
                    TrainedSkillRecord {
                        type_id: 3329,
                        level: 1,
                        skill_points: 500.0,
                    },
                ),
            ])
        };
        let created_at_unix = self.now_unix_secs();
        let _ = self.try_with_mut_snapshot(|snap| {
            let user_id = if let Some(existing) = snap.accounts.get_mut(username) {
                existing.password_token = hashed_token;
                existing.role |= service_roles::ROLE_GM_DEFAULT;
                let existing_uid = existing.user_id;
                let fallback_created = resolve_legacy_account_created_unix(
                    snap,
                    existing_uid,
                    None,
                    created_at_unix,
                );
                snap.cluster_and_runtime
                    .account_created_unix
                    .entry(existing_uid)
                    .or_insert(fallback_created);
                existing_uid
            } else {
                let uid = snap
                    .accounts
                    .values()
                    .map(|a| a.user_id)
                    .max()
                    .unwrap_or(99)
                    .max(99)
                    + 1;
                snap.accounts.insert(
                    username.to_string(),
                    AccountRecord {
                        user_id: uid,
                        username: username.to_string(),
                        password_token: hashed_token,
                        role: service_roles::ROLE_GM_DEFAULT,
                        banned_until_unix: None,
                        ban_reason: None,
                    },
                );
                snap.cluster_and_runtime
                    .account_created_unix
                    .entry(uid)
                    .or_insert(created_at_unix);
                uid
            };
            if !snap.characters.contains_key(&char_id) {
                let ship_id = snap.alloc_entity_id();
                snap.characters.insert(
                    char_id,
                    CharacterRecord {
                        character_id: char_id, user_id, name: char_name.to_string(),
                        corporation_id: 1_000_006, alliance_id: None, war_faction_id: None,
                        station_id: Some(60_003_760), structure_id: None, solar_system_id: 30_000_142,
                        constellation_id: 20_000_020, region_id: 10_000_002, active_ship_id: ship_id,
                        balance: IskCents::from_isk(1_000_000_000), plex_balance: 0,
                        loyalty_points: HashMap::new(), standings: HashMap::new(),
                        security_status: 5.0, clone_grade: 2, home_station_id: 60_003_760,
                        race_id: 1, bloodline_id: 1, ancestry_id: 11, school_id: 17,
                        neural: NeuralAttributes::default(), skill_points: 50_000_000.0,
                        activity_status: None, free_skill_points: 0.0,
                        last_clone_jump_unix: 0, jump_fatigue_minutes: 0.0,
                        jump_cooldown_until_unix: 0, jump_fatigue_until_unix: 0,
                        description: String::new(), title: String::new(), gender: 0,
                        create_date_unix: 1704067200, fleet_id: None,
                        autopilot_waypoints: Vec::new(), version: 1, system_epoch: 1,
                    },
                );
                snap.items.insert(
                    ship_id,
                    InventoryItemRecord {
                        item_id: ship_id, type_id: 587, owner_id: char_id,
                        location_id: 60_003_760, flag: InventoryFlag::Hangar, quantity: 1,
                        singleton: true, version: 1, dynamic_attributes: HashMap::new(),
                        source_mutaplasmid_id: None, insured_payout_isk: 0.0,
                        is_blueprint_copy: false, blueprint_runs_remaining: None,
                    },
                );
                let char_skills = snap.skills.entry(char_id).or_default();
                Self::merge_skill_records_max(char_skills, default_gm_ship_skills);
                let history = Self::char_creation_skill_history(char_skills);
                snap.skill_history.entry(char_id).or_insert(history);
                snap.account_plex_vault.insert(user_id, 10_000);
            } else if let Some(existing_active_ship_id) =
                snap.characters.get_mut(&char_id).map(|existing_char| {
                    if existing_char.race_id == 0 || existing_char.bloodline_id == 0 {
                        existing_char.race_id = 1;
                        existing_char.bloodline_id = 1;
                        if existing_char.ancestry_id == 0 {
                            existing_char.ancestry_id = 11;
                        }
                        if existing_char.school_id == 0 {
                            existing_char.school_id = 17;
                        }
                        existing_char.version += 1;
                    }
                    existing_char.active_ship_id
                })
            {
                if !snap.skills.contains_key(&char_id) {
                    let backfill_skills = shared_sde
                        .as_deref()
                        .and_then(|sde| {
                            let ship = (existing_active_ship_id > 0)
                                .then(|| snap.items.get(&existing_active_ship_id))
                                .flatten()?;
                            sde.types.get(&ship.type_id)?;
                            let mut type_ids = vec![ship.type_id];
                            for it in snap.items.values() {
                                if it.location_id == existing_active_ship_id
                                    && WorldStateSnapshot::is_fitted_slot_flag(it.flag)
                                {
                                    type_ids.push(it.type_id);
                                }
                            }
                            Some(Self::derived_skills_for_types(sde, type_ids))
                        })
                        .unwrap_or(default_gm_ship_skills);
                    let history = Self::char_creation_skill_history(&backfill_skills);
                    snap.skills.insert(char_id, backfill_skills);
                    snap.skill_history.entry(char_id).or_insert(history);
                }
            }
            Ok::<(), std::convert::Infallible>(())
        });
        let _ = self.commit_entity_counter_sync();
    }

    /// Configures and persists an explicit per-deployment SSO JWT HS256 signing secret, requiring
    /// at least 32 bytes (256 bits) of key material (`R34-P0-1`, `D-4`).
    pub fn set_jwt_signing_secret(&self, raw_secret: &[u8]) -> Result<(), String> {
        if raw_secret.len() < 32 {
            return Err(format!(
                "SSO JWT signing secret must be at least 32 bytes, got {}",
                raw_secret.len()
            ));
        }
        let key = sha256_bytes(raw_secret);
        self.with_auth_sqlite_conn(|conn| sqlite_store::save_jwt_secret(conn, &key))?;
        let mut rt = self.inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
        rt.jwt_signing_secret = key;
        Ok(())
    }

    pub fn authenticate(
        &self,
        username: &str,
        password_token: &str,
    ) -> Result<AccountRecord, DbError> {
        self.authenticate_at(username, password_token, self.now_unix_secs())
    }

    /// Authenticates `username` against `password_token` (or a signed SSO JWT access token) at
    /// `now_unix`, enforcing account ban/suspension checks and constant-time Argon2id verification (`D-4`).
    pub fn authenticate_at(
        &self,
        username: &str,
        password_token: &str,
        now_unix: u64,
    ) -> Result<AccountRecord, DbError> {
        // Support signed OAuth2/PKCE SSO JWT access token authentication
        if password_token.matches('.').count() == 2 {
            if let Ok(claims) = self.verify_sso_access_token(password_token, now_unix) {
                if !claims
                    .aud
                    .iter()
                    .any(|a| matches!(a.as_str(), "evomu-launcher" | "eveLauncherTQ"))
                {
                    return Err(DbError::InvalidCredentials);
                }
                let target_username = {
                    let guard = self.read_state();
                    let acc = if username.is_empty()
                        || username == "__sso__"
                        || username == "EVE-SSO-CONNECTION"
                    {
                        guard
                            .accounts
                            .values()
                            .find(|a| a.user_id == claims.user_id)
                    } else {
                        guard
                            .accounts
                            .get(username)
                            .filter(|a| a.user_id == claims.user_id)
                    }
                    .ok_or(DbError::InvalidCredentials)?;
                    acc.username.clone()
                };
                self.clear_expired_ban(&target_username, now_unix);
                let guard = self.read_state();
                let acc = guard.accounts.get(&target_username).ok_or(DbError::InvalidCredentials)?;
                acc.check_active_restriction(now_unix)?;
                return Ok(acc.clone());
            }
        }

        self.clear_expired_ban(username, now_unix);
        let guard = self.read_state();
        let acc = guard
            .accounts
            .get(username)
            .ok_or(DbError::InvalidCredentials)?;
        acc.check_active_restriction(now_unix)?;
        let candidate_hash = if let Some(rest) = acc.password_token.strip_prefix("$argon2id$v=19$")
        {
            let Some((params_segment, tail)) = rest.split_once('$') else {
                return Err(DbError::InvalidCredentials);
            };
            let Some((salt_hex, _digest_hex)) = tail.split_once('$') else {
                return Err(DbError::InvalidCredentials);
            };
            let mut m_cost = 19_456u32;
            let mut t_cost = 2u32;
            let mut p_cost = 1u32;
            for kv in params_segment.split(',') {
                if let Some(v) = kv.strip_prefix("m=") {
                    m_cost = v.parse().map_err(|_| DbError::InvalidCredentials)?;
                } else if let Some(v) = kv.strip_prefix("t=") {
                    t_cost = v.parse().map_err(|_| DbError::InvalidCredentials)?;
                } else if let Some(v) = kv.strip_prefix("p=") {
                    p_cost = v.parse().map_err(|_| DbError::InvalidCredentials)?;
                }
            }
            Self::hash_password_with_params(
                &acc.username,
                salt_hex,
                password_token,
                m_cost,
                t_cost,
                p_cost,
            )
        } else if let Some(rest) = acc.password_token.strip_prefix("sha256$v1$") {
            let Some((salt_hex, _digest_hex)) = rest.split_once('$') else {
                return Err(DbError::InvalidCredentials);
            };
            Self::hash_password_with_salt_sha256_legacy(&acc.username, salt_hex, password_token)
        } else {
            return Err(DbError::InvalidCredentials);
        };
        if !constant_time_eq(acc.password_token.as_bytes(), candidate_hash.as_bytes()) {
            return Err(DbError::InvalidCredentials);
        }
        Ok(acc.clone())
    }

    /// Bans an account by `username` until `banned_until_unix` with `reason`, persists the ban to
    /// SQLite, revokes all SSO refresh tokens for the user, and kicks any active online session (`D-4`).
    /// Refuses to ban accounts holding `ROLE_ADMIN`.
    pub fn ban_account(
        &self,
        username: &str,
        banned_until_unix: u64,
        reason: &str,
    ) -> Result<u64, DbError> {
        let (user_id, prev_until, prev_reason) = self.try_with_mut_snapshot(|snap| {
            let acc = snap
                .accounts
                .get_mut(username)
                .ok_or_else(|| DbError::ValidationError(format!("Unknown account '{username}'")))?;
            if (acc.role & service_roles::ROLE_ADMIN) != 0 {
                return Err(DbError::ValidationError(format!(
                    "Cannot ban administrator account '{username}'"
                )));
            }
            let prev_until = acc.banned_until_unix;
            let prev_reason = acc.ban_reason.clone();
            acc.banned_until_unix = Some(banned_until_unix);
            acc.ban_reason = Some(reason.to_string());
            Ok((acc.user_id, prev_until, prev_reason))
        })?;
        if let Err(e) = self.try_kick_user(user_id, reason, self.now_unix_secs()) {
            let _ = self.try_with_mut_snapshot(|snap| {
                if let Some(acc) = snap.accounts.get_mut(username) {
                    acc.banned_until_unix = prev_until;
                    acc.ban_reason = prev_reason;
                }
                Ok::<(), DbError>(())
            });
            return Err(e);
        }
        Ok(user_id)
    }

    /// Suspends an account by `username` until `suspended_until_unix` with `reason`, persists the
    /// suspension to SQLite, revokes all SSO refresh tokens for the user, and kicks any active online session (`D-4`).
    /// Refuses to suspend accounts holding `ROLE_ADMIN`.
    pub fn suspend_account(
        &self,
        username: &str,
        suspended_until_unix: u64,
        reason: &str,
    ) -> Result<u64, DbError> {
        let clean_reason = reason.strip_prefix("SUSPENDED:").unwrap_or(reason);
        let stored_reason = format!("SUSPENDED:{clean_reason}");
        let (user_id, prev_until, prev_reason) = self.try_with_mut_snapshot(|snap| {
            let acc = snap
                .accounts
                .get_mut(username)
                .ok_or_else(|| DbError::ValidationError(format!("Unknown account '{username}'")))?;
            if (acc.role & service_roles::ROLE_ADMIN) != 0 {
                return Err(DbError::ValidationError(format!(
                    "Cannot suspend administrator account '{username}'"
                )));
            }
            let prev_until = acc.banned_until_unix;
            let prev_reason = acc.ban_reason.clone();
            acc.banned_until_unix = Some(suspended_until_unix);
            acc.ban_reason = Some(stored_reason);
            Ok((acc.user_id, prev_until, prev_reason))
        })?;
        if let Err(e) = self.try_kick_user(user_id, clean_reason, self.now_unix_secs()) {
            let _ = self.try_with_mut_snapshot(|snap| {
                if let Some(acc) = snap.accounts.get_mut(username) {
                    acc.banned_until_unix = prev_until;
                    acc.ban_reason = prev_reason;
                }
                Ok::<(), DbError>(())
            });
            return Err(e);
        }
        Ok(user_id)
    }

    /// Lifts any active ban or suspension on `username` and persists the update to SQLite (`D-4`).
    pub fn unban_account(&self, username: &str) -> Result<u64, DbError> {
        let (user_id, prev_until, prev_reason) = self.try_with_mut_snapshot(|snap| {
            let acc = snap
                .accounts
                .get_mut(username)
                .ok_or_else(|| DbError::ValidationError(format!("Unknown account '{username}'")))?;
            let prev_until = acc.banned_until_unix.take();
            let prev_reason = acc.ban_reason.take();
            Ok((acc.user_id, prev_until, prev_reason))
        })?;
        let was_kicked = self
            .inner
            .auth_runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .kicked_users
            .contains_key(&user_id);
        if was_kicked {
            if let Err(e) =
                self.with_auth_sqlite_conn(|conn| sqlite_store::persist_clear_kicked_user(conn, user_id))
            {
                let _ = self.try_with_mut_snapshot(|snap| {
                    if let Some(acc) = snap.accounts.get_mut(username) {
                        acc.banned_until_unix = prev_until;
                        acc.ban_reason = prev_reason;
                    }
                    Ok::<(), DbError>(())
                });
                return Err(DbError::PersistenceFailure(e));
            }
            let mut rt = self.inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
            rt.kicked_users.remove(&user_id);
        }
        Ok(user_id)
    }

    /// Lifts any active ban or suspension resolving target by either numeric `user_id` or string `username`.
    pub fn unban_account_by_id_or_username(&self, target: &str) -> Result<(u64, String), DbError> {
        let (user_id, username, prev_until, prev_reason) = self.try_with_mut_snapshot(|snap| {
            let target_trimmed = target.trim();
            let parsed_id = target_trimmed.parse::<u64>().ok();
            let acc = if let Some(uid) = parsed_id {
                snap.accounts
                    .values_mut()
                    .find(|a| a.user_id == uid)
                    .ok_or_else(|| DbError::ValidationError(format!("Unknown account ID '{uid}'")))?
            } else {
                snap.accounts
                    .get_mut(target_trimmed)
                    .ok_or_else(|| DbError::ValidationError(format!("Unknown account '{target_trimmed}'")))?
            };
            let prev_until = acc.banned_until_unix.take();
            let prev_reason = acc.ban_reason.take();
            Ok((acc.user_id, acc.username.clone(), prev_until, prev_reason))
        })?;
        let was_kicked = self
            .inner
            .auth_runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .kicked_users
            .contains_key(&user_id);
        if was_kicked {
            if let Err(e) =
                self.with_auth_sqlite_conn(|conn| sqlite_store::persist_clear_kicked_user(conn, user_id))
            {
                let _ = self.try_with_mut_snapshot(|snap| {
                    if let Some(acc) = snap.accounts.get_mut(&username) {
                        acc.banned_until_unix = prev_until;
                        acc.ban_reason = prev_reason;
                    }
                    Ok::<(), DbError>(())
                });
                return Err(DbError::PersistenceFailure(e));
            }
            let mut rt = self.inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
            rt.kicked_users.remove(&user_id);
        }
        Ok((user_id, username))
    }

    /// Alias for lifting a suspension on `username` (`D-4`).
    pub fn unsuspend_account(&self, username: &str) -> Result<u64, DbError> {
        self.unban_account(username)
    }

    /// Lifts a suspension resolving target by either numeric `user_id` or string `username` (`feat:account.account-bans`).
    pub fn unsuspend_account_by_id_or_username(
        &self,
        target: &str,
    ) -> Result<(u64, String), DbError> {
        self.unban_account_by_id_or_username(target)
    }

    /// Suspends an account by numeric `account_id` (`user_id`) OR `username` until `suspended_until_unix` with `reason`,
    /// persists the suspension to SQLite, revokes SSO tokens, and kicks active session (`feat:account.account-bans`, `feat:admin.gm-ban`).
    pub fn suspend_account_by_id_or_username(
        &self,
        target: &str,
        suspended_until_unix: u64,
        reason: &str,
    ) -> Result<u64, DbError> {
        let username = {
            let guard = self.read_state();
            if let Ok(uid) = target.trim().parse::<u64>() {
                guard
                    .accounts
                    .values()
                    .find(|a| a.user_id == uid)
                    .map(|a| a.username.clone())
                    .or_else(|| guard.accounts.get(target.trim()).map(|a| a.username.clone()))
            } else {
                guard.accounts.get(target.trim()).map(|a| a.username.clone())
            }
            .ok_or_else(|| DbError::ValidationError(format!("Unknown account '{target}'")))?
        };
        self.suspend_account(&username, suspended_until_unix, reason)
    }

    /// Updates and persists the 64-bit service role bitmask (`service_roles::ROLE_*`) for an account
    /// identified by `username` or numeric `user_id` (`feat:account.account-roles`).
    /// Returns `(user_id, username, previous_role)`.
    pub fn set_account_role(
        &self,
        target: &str,
        new_role: u64,
    ) -> Result<(u64, String, u64), DbError> {
        self.try_with_mut_snapshot(|snap| {
            let target_trimmed = target.trim();
            let parsed_id = target_trimmed.parse::<u64>().ok();
            let acc = if let Some(uid) = parsed_id {
                snap.accounts
                    .values_mut()
                    .find(|a| a.user_id == uid)
                    .ok_or_else(|| {
                        DbError::ValidationError(format!("Unknown account ID '{uid}'"))
                    })?
            } else {
                snap.accounts.get_mut(target_trimmed).ok_or_else(|| {
                    DbError::ValidationError(format!("Unknown account '{target_trimmed}'"))
                })?
            };
            let prev_role = acc.role;
            acc.role = new_role;
            Ok((acc.user_id, acc.username.clone(), prev_role))
        })
    }

    /// Checks and automatically clears any expired ban or suspension on `username` at `now_unix`,
    /// persisting the unbanned state to SQLite (`feat:account.account-bans`).
    pub fn clear_expired_ban(&self, username: &str, now_unix: u64) -> bool {
        let has_expired = {
            let guard = self.read_state();
            guard
                .accounts
                .get(username)
                .and_then(|a| a.banned_until_unix)
                .is_some_and(|until| now_unix >= until)
        };
        if has_expired {
            let _ = self.unban_account(username);
        }
        has_expired
    }

    /// Checks and automatically clears any expired ban or suspension on `user_id` at `now_unix`,
    /// persisting the unbanned state to SQLite (`feat:account.account-bans`).
    pub fn clear_expired_ban_by_id(&self, user_id: u64, now_unix: u64) -> bool {
        let uname = {
            let guard = self.read_state();
            guard
                .accounts
                .values()
                .find(|a| a.user_id == user_id)
                .map(|a| a.username.clone())
        };
        uname.is_some_and(|username| self.clear_expired_ban(&username, now_unix))
    }

    /// Bans an account by numeric `account_id` (user_id) OR `username` until `banned_until_unix` with `reason`,
    /// persists the ban to SQLite, revokes SSO tokens, and kicks active session (`feat:admin.gm-ban`).
    pub fn ban_account_by_id_or_username(
        &self,
        target: &str,
        banned_until_unix: u64,
        reason: &str,
    ) -> Result<u64, DbError> {
        let username = {
            let guard = self.read_state();
            if let Ok(uid) = target.trim().parse::<u64>() {
                guard
                    .accounts
                    .values()
                    .find(|a| a.user_id == uid)
                    .map(|a| a.username.clone())
                    .or_else(|| guard.accounts.get(target.trim()).map(|a| a.username.clone()))
            } else {
                guard.accounts.get(target.trim()).map(|a| a.username.clone())
            }
            .ok_or_else(|| DbError::ValidationError(format!("Unknown account '{target}'")))?
        };
        self.ban_account(&username, banned_until_unix, reason)
    }

    /// Clears prior kick/displacement revocation markers ONLY when `authentication.Login` succeeds
    /// with verified credentials (`R36-P1-3`), failing closed if SQLite persistence fails (`#879`).
    pub fn try_clear_revocation_on_fresh_login(
        &self,
        user_id: u64,
        session_id: u64,
    ) -> Result<(), DbError> {
        let was_kicked = self
            .inner
            .auth_runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .kicked_users
            .contains_key(&user_id);
        if was_kicked {
            self.with_auth_sqlite_conn(|conn| {
                sqlite_store::persist_clear_kicked_user(conn, user_id)
            })
            .map_err(DbError::PersistenceFailure)?;
        }
        let mut rt = self.inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
        rt.kicked_users.remove(&user_id);
        rt.remove_displaced_session(session_id);
        Ok(())
    }

    /// Clears prior kick/displacement revocation markers ONLY when `authentication.Login` succeeds
    /// with verified credentials (`R36-P1-3`).
    pub fn clear_revocation_on_fresh_login(&self, user_id: u64, session_id: u64) {
        let _ = self.try_clear_revocation_on_fresh_login(user_id, session_id);
    }

    /// Acquires the single-active-session online lock for `user_id` (`D-4`, `multiLoginBlocker`).
    pub fn acquire_online_lock(
        &self,
        user_id: u64,
        session_id: u64,
        character_id: Option<i64>,
        allow_displace: bool,
        now_unix: u64,
    ) -> Result<Option<OnlineSessionRecord>, DbError> {
        self.acquire_online_lock_with_computer_hash(
            user_id,
            session_id,
            character_id,
            None,
            allow_displace,
            now_unix,
        )
    }

    /// Acquires the single-active-session online lock for `user_id` with optional `computer_hash` (`D-4`, `multiLoginBlocker`).
    /// Returns `Err(DbError::AlreadyLoggedIn)` if a different `session_id` already holds the lock
    /// and `allow_displace` is `false`. When `allow_displace` is `true`, displaces and returns the
    /// previous `OnlineSessionRecord`. Refuses if `user_id` is currently kicked or `session_id` has
    /// been displaced (`R36-P1-3`).
    pub fn acquire_online_lock_with_computer_hash(
        &self,
        user_id: u64,
        session_id: u64,
        character_id: Option<i64>,
        computer_hash: Option<String>,
        allow_displace: bool,
        now_unix: u64,
    ) -> Result<Option<OnlineSessionRecord>, DbError> {
        self.tx("acquire_online_lock_with_computer_hash", |wtx| {
            let username = {
                let acc = wtx
                    .snap
                    .accounts
                    .values()
                    .find(|a| a.user_id == user_id)
                    .ok_or(DbError::InvalidCredentials)?;
                acc.check_active_restriction(now_unix)?;
                acc.username.clone()
            };
            // Lock order is strictly `writer` (rank 40) -> `auth_runtime` (rank 60).
            // Validate under `auth_runtime.read()` and defer `auth_runtime.write()` to
            // `wtx.effects.on_commit` so aborted/faulted SQLite commits never desync
            // `auth_runtime` from `snap.sessions`.
            let (session_rec, prev_char_id, displaced) = {
                let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
                if let Some(reason) = rt.active_displaced_reason(session_id, now_unix) {
                    return Err(DbError::ValidationError(format!(
                        "Session kicked: {reason}"
                    )));
                }
                if let Some((_, reason)) = rt.kicked_users.get(&user_id) {
                    return Err(DbError::ValidationError(format!(
                        "Session kicked by GM: {reason}"
                    )));
                }
                if let Some(existing) = rt.online_sessions.get(&user_id) {
                    if existing.session_id != session_id && !allow_displace {
                        // If an earlier session only authenticated (`computer_hash: None, character_id: None`)
                        // and has not yet completed `multiLoginBlocker.Login(computerhash)` or character selection,
                        // whereas the current session is explicitly claiming `multiLoginBlocker.Login(computerhash)`,
                        // allow the first `multiLoginBlocker.Login(computerhash)` caller to claim the multi-login slot.
                        let earlier_unclaimed = existing.computer_hash.is_none()
                            && existing.character_id.is_none()
                            && computer_hash.is_some();
                        if !earlier_unclaimed {
                            return Err(DbError::AlreadyLoggedIn {
                                user_id,
                                active_session_id: existing.session_id,
                            });
                        }
                    }
                }
                let effective_hash = computer_hash.or_else(|| {
                    rt.online_sessions
                        .get(&user_id)
                        .filter(|prev| prev.session_id == session_id)
                        .and_then(|prev| prev.computer_hash.clone())
                });
                let existing = rt.online_sessions.get(&user_id).cloned();
                let prev_char_id = existing.as_ref().and_then(|prev| prev.character_id);
                let displaced = existing.filter(|prev| {
                    prev.session_id != session_id
                        && (allow_displace
                            || prev.computer_hash.is_some()
                            || prev.character_id.is_some())
                });
                let session_rec = OnlineSessionRecord {
                    user_id,
                    username,
                    session_id,
                    character_id,
                    connected_at_unix: now_unix,
                    computer_hash: effective_hash,
                };
                (session_rec, prev_char_id, displaced)
            };

            wtx.snap.sessions.insert(user_id, session_rec.clone());
            if let Some(prev_cid) = prev_char_id {
                if Some(prev_cid) != character_id {
                    let st = wtx.snap.character_login_stats.entry(prev_cid).or_default();
                    st.last_logout_unix = now_unix;
                }
            }
            if let Some(cid) = character_id {
                if prev_char_id != Some(cid) {
                    let st = wtx.snap.character_login_stats.entry(cid).or_default();
                    st.last_login_unix = now_unix;
                    st.logins_count = st.logins_count.saturating_add(1);
                }
            }

            let inner = std::sync::Arc::clone(&self.inner);
            let displaced_sid = displaced.as_ref().map(|prev| prev.session_id);
            wtx.effects.on_commit(move |_| {
                let mut rt = inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
                rt.online_sessions.insert(user_id, session_rec);
                if let Some(prev_sid) = displaced_sid {
                    rt.online_session_ips.remove(&user_id);
                    rt.record_displaced_session(
                        prev_sid,
                        now_unix,
                        "Displaced by concurrent login on same account".to_string(),
                    );
                } else {
                    rt.prune_displaced_sessions(now_unix);
                }
            });
            Ok(displaced)
        })
    }

    /// Checks whether another active online session blocks `user_id` (`session_id`)
    /// under V24 `multiLoginBlocker.Login(computerhash)` Alpha clone concurrency rules.
    pub fn has_alpha_computer_hash_conflict(
        &self,
        user_id: u64,
        session_id: u64,
        computer_hash: &str,
    ) -> bool {
        let computer_hash = computer_hash.trim();
        let guard = self.read_state();
        let is_user_alpha = |uid: u64| -> bool {
            let mut chars: Vec<&CharacterRecord> = guard
                .characters
                .values()
                .filter(|c| c.user_id == uid)
                .collect();
            if chars.is_empty() {
                return true;
            }
            chars.sort_by_key(|c| c.character_id);
            chars.iter().all(|c| c.clone_grade <= 1)
        };
        if computer_hash.is_empty() {
            return is_user_alpha(user_id);
        }
        let other_users: Vec<u64> = {
            let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
            rt.online_sessions
                .values()
                .filter(|s| {
                    s.session_id != session_id
                        && s.user_id != user_id
                        && s.computer_hash.as_deref().map(str::trim) == Some(computer_hash)
                })
                .map(|s| s.user_id)
                .collect()
        };
        if other_users.is_empty() {
            return false;
        }
        if is_user_alpha(user_id) {
            return true;
        }
        other_users.into_iter().any(is_user_alpha)
    }

    /// Releases the active online session lock for `user_id` if held by `session_id` (or unconditionally when `session_id == 0`).
    ///
    /// Leaves `displaced_sessions` untouched when this call releases nothing (`released == false`)
    /// so delayed cleanup of a displaced session can still observe its displacement revocation.
    pub fn release_online_lock(&self, user_id: u64, session_id: u64) -> bool {
        let needs_update = {
            let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
            rt.online_sessions
                .get(&user_id)
                .is_some_and(|existing| session_id == 0 || existing.session_id == session_id)
        };
        if !needs_update {
            return false;
        }
        let now_unix = self.now_unix_secs();
        self.tx::<bool, crate::TxError>("release_online_lock", |wtx| {
            let (logged_out_char_id, released) = {
                let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
                if let Some(existing) = rt.online_sessions.get(&user_id) {
                    if session_id == 0 || existing.session_id == session_id {
                        (existing.character_id, true)
                    } else {
                        (None, false)
                    }
                } else {
                    (None, false)
                }
            };
            if released {
                wtx.snap.sessions.remove(&user_id);
                if let Some(cid) = logged_out_char_id {
                    let st = wtx.snap.character_login_stats.entry(cid).or_default();
                    st.last_logout_unix = now_unix;
                }
                let inner = std::sync::Arc::clone(&self.inner);
                wtx.effects.on_commit(move |_| {
                    let mut rt = inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
                    let should_remove = rt
                        .online_sessions
                        .get(&user_id)
                        .is_some_and(|existing| session_id == 0 || existing.session_id == session_id);
                    if should_remove {
                        rt.online_sessions.remove(&user_id);
                        rt.online_session_ips.remove(&user_id);
                        rt.remove_displaced_session(session_id);
                    }
                });
            }
            Ok(released)
        })
        .unwrap_or_else(|err| {
            tracing::error!(
                user_id,
                session_id,
                error = %err,
                "release_online_lock transaction aborted"
            );
            false
        })
    }

    /// Prunes expired or excess `displaced_sessions` markers relative to `now_unix`.
    pub fn prune_displaced_sessions(&self, now_unix: u64) -> usize {
        let mut rt = self.inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
        rt.prune_displaced_sessions(now_unix)
    }

    /// Returns the currently active online session for `user_id`, if any (`D-4`).
    pub fn get_online_session(&self, user_id: u64) -> Option<OnlineSessionRecord> {
        let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        rt.online_sessions.get(&user_id).cloned()
    }

    /// Returns the currently active online session matching `session_id`, if any.
    pub fn find_online_session_by_id(&self, session_id: u64) -> Option<OnlineSessionRecord> {
        let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        rt.online_sessions
            .values()
            .find(|os| os.session_id == session_id)
            .cloned()
    }

    /// Returns the total number of currently active online sessions across the cluster (`P-6`).
    pub fn online_session_count(&self) -> u32 {
        let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        rt.online_sessions.len() as u32
    }

    /// Returns `(user_id, session_id)` for all currently active online sessions (`feat:serverops.downtime`).
    pub fn online_sessions_snapshot(&self) -> Vec<(u64, u64)> {
        let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        rt.online_sessions
            .iter()
            .map(|(&uid, rec)| (uid, rec.session_id))
            .collect()
    }

    /// Looks up `user_id` for `username` (`D-4`).
    pub fn find_user_id_by_username(&self, username: &str) -> Option<u64> {
        let guard = self.read_state();
        guard.accounts.get(username).map(|a| a.user_id)
    }

    /// Checks whether an active session (`user_id`, `session_id`) has been banned, suspended, kicked, displaced,
    /// or blocked by an existing online lock held by another session, returning a typed [`SessionRevocation`].
    pub fn check_session_revoked_reason(
        &self,
        user_id: u64,
        session_id: u64,
        now_unix: u64,
    ) -> Option<SessionRevocation> {
        self.clear_expired_ban_by_id(user_id, now_unix);
        {
            let guard = self.read_state();
            if let Some(acc) = guard.accounts.values().find(|a| a.user_id == user_id) {
                match acc.check_active_restriction(now_unix) {
                    Err(DbError::AccountBanned { until_unix, reason }) => {
                        return Some(SessionRevocation::UserBanned { until_unix, reason });
                    }
                    Err(DbError::AccountSuspended { until_unix, reason }) => {
                        return Some(SessionRevocation::AccountSuspended { until_unix, reason });
                    }
                    _ => {}
                }
            }
        }
        let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        // Check `kicked_users` before `displaced_sessions` because `try_kick_user` records the
        // kicked session in both maps; preserving the distinction lets teardown distinguish an
        // administrative kick from a multi-login displacement without a second lock read.
        if let Some((_, reason)) = rt.kicked_users.get(&user_id) {
            return Some(SessionRevocation::Kicked {
                reason: reason.clone(),
            });
        }
        if let Some(reason) = rt.active_displaced_reason(session_id, now_unix) {
            return Some(SessionRevocation::Displaced {
                reason: reason.to_string(),
            });
        }
        if let Some(active) = rt.online_sessions.get(&user_id) {
            if active.session_id != session_id {
                return Some(SessionRevocation::MultiLoginBlocked {
                    user_id,
                    active_session_id: active.session_id,
                });
            }
        }
        None
    }

    /// Legacy `(code, message)` view over [`Self::check_session_revoked_reason`].
    pub fn check_session_revoked(
        &self,
        user_id: u64,
        session_id: u64,
        now_unix: u64,
    ) -> Option<(String, String)> {
        self.check_session_revoked_reason(user_id, session_id, now_unix)
            .map(SessionRevocation::into_code_and_message)
    }

    /// Kicks `user_id` from any active online session, records the kick timestamp/reason, and revokes
    /// all active SSO refresh tokens for `user_id` (`D-4`, `#879`, `#907`).
    /// Fails closed with `Err(DbError::PersistenceFailure(_))` if durable SQLite persistence fails.
    pub fn try_kick_user(
        &self,
        user_id: u64,
        reason: &str,
        now_unix: u64,
    ) -> Result<Option<OnlineSessionRecord>, DbError> {
        {
            let guard = self.read_state();
            if let Some(acc) = guard.accounts.values().find(|a| a.user_id == user_id) {
                if (acc.role & service_roles::ROLE_ADMIN) != 0 {
                    return Ok(None);
                }
            }
        }
        let (revoked_token_hashes, jtis_to_revoke, last_auth_now_unix) = {
            let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
            let cutoff = rt.last_auth_now_unix.max(now_unix);
            let mut hashes = Vec::new();
            let mut jtis = Vec::new();
            for (token_hash, rec) in &rt.refresh_tokens {
                if rec.user_id == user_id
                    && (rec.expires_at_unix == 0 || cutoff == 0 || cutoff <= rec.expires_at_unix)
                {
                    hashes.push(token_hash.clone());
                    if !rec.last_access_token_jti.is_empty() {
                        jtis.push((
                            rec.last_access_token_jti.clone(),
                            rec.last_access_token_exp_unix,
                        ));
                    }
                }
            }
            (hashes, jtis, cutoff)
        };

        self.with_auth_sqlite_conn(|conn| {
            sqlite_store::persist_kicked_user(
                conn,
                user_id,
                now_unix,
                reason,
                &revoked_token_hashes,
                &jtis_to_revoke,
                last_auth_now_unix,
            )
        })
        .map_err(DbError::PersistenceFailure)?;

        // Lock order is strictly `writer` (rank 40) -> `auth_runtime` (rank 60); defer the
        // `auth_runtime.write()` mutation to `wtx.effects.on_commit` so aborted commits stay atomic.
        let reason_owned = reason.to_string();
        self.tx("try_kick_user", |wtx| -> Result<Option<OnlineSessionRecord>, DbError> {
            let removed = {
                let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
                rt.online_sessions.get(&user_id).cloned()
            };
            if removed.is_some() {
                wtx.snap.sessions.remove(&user_id);
            }
            let inner = std::sync::Arc::clone(&self.inner);
            wtx.effects.on_commit(move |_| {
                let mut rt = inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
                sqlite_store::prune_auth_runtime_locked(&mut rt, now_unix);
                rt.kicked_users
                    .insert(user_id, (now_unix, reason_owned.clone()));
                for (_token_hash, rec) in rt.refresh_tokens.iter_mut() {
                    if rec.user_id == user_id {
                        rec.revoked = true;
                    }
                }
                for (jti, exp) in &jtis_to_revoke {
                    rt.revoked_jtis.insert(jti.clone());
                    if *exp > 0 {
                        rt.revoked_jti_expiries.insert(jti.clone(), *exp);
                    }
                }
                if let Some(prev) = rt.online_sessions.remove(&user_id) {
                    rt.online_session_ips.remove(&user_id);
                    rt.record_displaced_session(prev.session_id, now_unix, reason_owned);
                } else {
                    rt.online_session_ips.remove(&user_id);
                }
            });
            Ok(removed)
        })
    }

    /// Kicks `user_id` from any active online session, records the kick timestamp/reason, and revokes
    /// all active SSO refresh tokens for `user_id` (`D-4`). Refuses to kick accounts with `ROLE_ADMIN`.
    pub fn kick_user(
        &self,
        user_id: u64,
        reason: &str,
        now_unix: u64,
    ) -> Option<OnlineSessionRecord> {
        self.try_kick_user(user_id, reason, now_unix).ok().flatten()
    }

    /// Returns the kick reason if `user_id` was kicked and has not yet re-authenticated.
    pub fn kicked_reason(&self, user_id: u64) -> Option<String> {
        let rt = self.inner.auth_runtime.read().unwrap_or_else(|e| e.into_inner());
        rt.kicked_users.get(&user_id).map(|(_, r)| r.clone())
    }

    /// Binds the normalized peer IP address of an active `:26000` MachoNet session (`user_id`, `session_id`)
    /// so local-dev Quasar gRPC connections (`#472`) can verify same-IP active-session provenance.
    pub fn set_online_session_peer_ip(&self, user_id: u64, session_id: u64, peer_addr: &str) {
        let trimmed = peer_addr.trim();
        if trimmed.is_empty() {
            return;
        }
        let parsed_ip = trimmed
            .parse::<std::net::SocketAddr>()
            .map(|sa| sa.ip())
            .or_else(|_| trimmed.parse::<std::net::IpAddr>());
        let Ok(raw_ip) = parsed_ip else {
            return;
        };
        let norm_ip = crate::gateway_tokens::normalize_peer_ip(raw_ip);
        let mut rt = self.inner.auth_runtime.write().unwrap_or_else(|e| e.into_inner());
        if rt
            .online_sessions
            .get(&user_id)
            .is_some_and(|os| os.session_id == session_id)
        {
            rt.online_session_ips.insert(user_id, (session_id, norm_ip));
        }
    }

    /// Verifies that `(user_id, session_id, char_id)` still holds a valid online session lease
    /// outside any world snapshot lock and returns a [`VerifiedSessionLease`] token that can be
    /// re-verified inside a world write transaction without acquiring `auth_runtime` (`RT-58`, `RT-62`).
    pub fn check_online_session_lease(
        &self,
        user_id: Option<u64>,
        session_id: u64,
        char_id: i64,
        entry_had_online_lease: bool,
        now_unix: u64,
    ) -> Result<VerifiedSessionLease, SessionLeaseError> {
        let Some(uid) = user_id else {
            if entry_had_online_lease {
                return Err(SessionLeaseError::LostAccountBinding);
            }
            return Ok(VerifiedSessionLease {
                user_id: None,
                session_id,
                char_id,
                entry_had_online_lease: false,
                expected_session: None,
            });
        };
        if let Some(revocation) = self.check_session_revoked_reason(uid, session_id, now_unix) {
            return Err(SessionLeaseError::Revoked(revocation));
        }
        let expected_session = self.get_online_session(uid);
        let still_valid = match expected_session.as_ref() {
            Some(os) => {
                os.session_id == session_id && os.character_id.is_none_or(|cid| cid == char_id)
            }
            None => !entry_had_online_lease,
        };
        if !still_valid {
            return Err(SessionLeaseError::DisplacedOrClosed);
        }
        Ok(VerifiedSessionLease {
            user_id: Some(uid),
            session_id,
            char_id,
            entry_had_online_lease,
            expected_session,
        })
    }

    /// Returns `true` if `(user_id, session_id, char_id)` currently owns an active non-revoked
    /// online session lease (`RT-62`).
    pub fn session_owns_online_lease(
        &self,
        user_id: Option<u64>,
        session_id: u64,
        char_id: i64,
        now_unix: u64,
    ) -> bool {
        user_id.is_some()
            && self
                .check_online_session_lease(user_id, session_id, char_id, true, now_unix)
                .is_ok()
    }
}

/// Typed reason why a session (`user_id`, `session_id`) is revoked or blocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRevocation {
    /// Account is actively banned until `until_unix`.
    UserBanned { until_unix: u64, reason: String },
    /// Account is actively suspended until `until_unix`.
    AccountSuspended { until_unix: u64, reason: String },
    /// Account was kicked by an administrator or cluster downtime teardown.
    Kicked { reason: String },
    /// Session was displaced by a newer login on the same account.
    Displaced { reason: String },
    /// Account is currently locked by another active session (`active_session_id`).
    MultiLoginBlocked { user_id: u64, active_session_id: u64 },
}

impl SessionRevocation {
    /// Stable protocol/RPC error code for wire serialization and logging.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UserBanned { .. } => "UserBanned",
            Self::AccountSuspended { .. } => "AccountSuspended",
            Self::Kicked { .. } | Self::Displaced { .. } => "SessionKicked",
            Self::MultiLoginBlocked { .. } => "MultiLoginBlocked",
        }
    }

    /// Human-readable revocation message matching existing client/audit expectations.
    pub fn message(&self) -> String {
        match self {
            Self::UserBanned { until_unix, reason } => {
                format!("Account is banned until unix timestamp {until_unix}: {reason}")
            }
            Self::AccountSuspended { until_unix, reason } => {
                format!("Account is suspended until unix timestamp {until_unix}: {reason}")
            }
            Self::Kicked { reason } | Self::Displaced { reason } => reason.clone(),
            Self::MultiLoginBlocked {
                user_id,
                active_session_id,
            } => format!(
                "Account user_id={user_id} is locked by active session {active_session_id}; call multiLoginBlocker.Login to displace"
            ),
        }
    }

    /// Returns `true` when the revocation represents a kick or multi-login displacement
    /// that maps to `ClientError::SessionMismatch`.
    pub fn is_session_mismatch(&self) -> bool {
        matches!(
            self,
            Self::Kicked { .. } | Self::Displaced { .. } | Self::MultiLoginBlocked { .. }
        )
    }

    /// Returns `true` when this session was superseded by another session on the same account
    /// (as opposed to an account ban, suspension, or administrative kick).
    pub fn is_displaced(&self) -> bool {
        matches!(self, Self::Displaced { .. } | Self::MultiLoginBlocked { .. })
    }

    /// Returns `true` when the account is locked by another session and the caller may still
    /// invoke `multiLoginBlocker.Login` to displace it.
    pub fn is_multi_login_blocked(&self) -> bool {
        matches!(self, Self::MultiLoginBlocked { .. })
    }

    /// Converts into the legacy `(code, message)` representation.
    pub fn into_code_and_message(self) -> (String, String) {
        let code = self.code().to_string();
        let message = self.message();
        (code, message)
    }
}

/// Error returned when verifying whether an active character session still holds a valid online
/// lease (`RT-58`, `RT-62`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionLeaseError {
    /// Session held an online lease at entry, then lost its account binding (`user_id == None`).
    LostAccountBinding,
    /// Account or session was banned, suspended, kicked, displaced, or multi-login blocked.
    Revoked(SessionRevocation),
    /// Online lease was displaced or closed, or no longer matches in the world snapshot.
    DisplacedOrClosed,
}

/// Pre-transaction lease token captured before entering a world write transaction (`RT-58`, `RT-62`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSessionLease {
    pub user_id: Option<u64>,
    pub session_id: u64,
    pub char_id: i64,
    pub entry_had_online_lease: bool,
    pub expected_session: Option<OnlineSessionRecord>,
}

impl VerifiedSessionLease {
    /// Re-verifies this pre-checked lease purely against `WorldStateSnapshot` inside a write
    /// transaction without acquiring `auth_runtime` (`RT-58`).
    pub fn verify_in_snapshot(
        &self,
        snap: &WorldStateSnapshot,
        now_unix: u64,
    ) -> Result<(), SessionLeaseError> {
        let Some(uid) = self.user_id else {
            return if self.entry_had_online_lease {
                Err(SessionLeaseError::LostAccountBinding)
            } else {
                Ok(())
            };
        };
        if let Some(acc) = snap.accounts.values().find(|a| a.user_id == uid) {
            match acc.check_active_restriction(now_unix) {
                Err(DbError::AccountBanned { until_unix, reason }) => {
                    return Err(SessionLeaseError::Revoked(SessionRevocation::UserBanned {
                        until_unix,
                        reason,
                    }));
                }
                Err(DbError::AccountSuspended { until_unix, reason }) => {
                    return Err(SessionLeaseError::Revoked(
                        SessionRevocation::AccountSuspended { until_unix, reason },
                    ));
                }
                _ => {}
            }
        }
        let matches = match (&self.expected_session, snap.sessions.get(&uid)) {
            (Some(expected), Some(current)) => {
                current.session_id == expected.session_id
                    && current.connected_at_unix == expected.connected_at_unix
                    && current.character_id.is_none_or(|cid| cid == self.char_id)
            }
            (Some(_), None) => false,
            (None, Some(current)) => {
                !self.entry_had_online_lease
                    && current.session_id == self.session_id
                    && current.character_id.is_none_or(|cid| cid == self.char_id)
            }
            (None, None) => !self.entry_had_online_lease,
        };
        if !matches {
            return Err(SessionLeaseError::DisplacedOrClosed);
        }
        Ok(())
    }
}
#[cfg(test)] #[path = "accounts_unit_tests.rs"] mod accounts_unit_tests;
#[cfg(test)]
#[path = "accounts_edges_tests.rs"]
mod accounts_edges_tests;

