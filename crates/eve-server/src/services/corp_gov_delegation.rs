//! Extracted corporation/alliance governance delegation helpers (`corp_gov_delegation`).
//!
//! Pure structural extraction preserving existing corporation, session, and alliance authorization checks.

#![forbid(unsafe_code)]

use super::fleet_social::fleet_social_corps::{read_corp_gov, with_corp_gov};
use crate::router::notify_registry::{OnCapitalSystemChanged, OnCorpWalletBillsChanged, OnUpdateCapitalInfo};
use crate::router::{cache_notifications::NotificationTarget, RpcArgs, ServerContext};
use eve_db::{corp_roles, CorpRecruitmentAd};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ClientError, PyRep, UserErrorKey};
use std::collections::{HashMap, HashSet};

pub(crate) fn load_corp_rec_ads(ctx: &ServerContext) -> Vec<CorpRecruitmentAd> {
    let mut ads: Vec<CorpRecruitmentAd> = ctx
        .db
        .with_snapshot(|snap| snap.fleet_and_social_ops.corp_recruitment_ads.clone());
    if ads.is_empty() {
        read_corp_gov(ctx, |g| {
            for (&cid, state) in g.iter() {
                for (aid, title, desc, mask, rec_id) in &state.recruitment_ads {
                    ads.push(CorpRecruitmentAd {
                        ad_id: *aid,
                        corp_id: cid,
                        title: title.clone(),
                        description: desc.clone(),
                        type_mask: *mask,
                        recruiter_id: *rec_id,
                        recruiters: (*rec_id > 0).then_some(*rec_id).into_iter().collect(),
                        created_unix: 0,
                        expiry_unix: u64::MAX,
                        days: 30,
                        lang_mask: 0,
                    });
                }
            }
        });
    }
    ads
}

const V24_SEARCH_CORP_ADS_KWARGS: &[&str] = &[
    "excludeAlliances",
    "excludeFriendlyFire",
    "spRestriction",
    "maxISKTaxRate",
    "maxLPTaxRate",
    "searchTimeMask",
    "otherMask",
];

struct SearchCorpAdsQuery {
    is_v24: bool,
    type_mask: u64,
    lang_mask: u64,
    exclude_alliances: bool,
    exclude_friendly_fire: bool,
    min_members: Option<i64>,
    max_members: Option<i64>,
    max_isk_tax_rate: Option<f64>,
    max_lp_tax_rate: Option<f64>,
}

/// Converts Unix seconds to Windows FILETIME (100ns ticks since 1601-01-01 UTC) without
/// wrapping `i64` for sentinel timestamps such as `u64::MAX`.
fn safe_unix_to_filetime(unix_secs: u64) -> i64 {
    let ticks = (u128::from(unix_secs) + 11_644_473_600_u128).saturating_mul(10_000_000_u128);
    ticks.min(i64::MAX as u128) as i64
}

/// Extracts an optional non-negative integer filter/bound where Python `None` and `False`
/// both mean "unset / no filter", while `True`, negative integers, and non-integer types
/// fail cleanly via `RpcArgs::opt_u64` (`InvalidArgument`).
fn opt_non_negative_filter_i64(
    rpc: &RpcArgs<'_>,
    idx: usize,
    kw_names: &[&str],
) -> Result<Option<i64>, BridgeRpcError> {
    if matches!(
        rpc.get_raw_any(idx, kw_names),
        None | Some(PyRep::Bool(false))
    ) {
        return Ok(None);
    }
    let val = if rpc
        .args()
        .get(idx)
        .is_some_and(|v| !matches!(v, PyRep::None))
    {
        let primary = kw_names.first().copied().unwrap_or("");
        rpc.opt_u64(idx, primary)?
    } else {
        let mut found = None;
        for &kw in kw_names {
            if !kw.is_empty()
                && rpc
                    .kwargs()
                    .get(kw)
                    .is_some_and(|v| !matches!(v, PyRep::None))
            {
                found = rpc.opt_u64(idx, kw)?;
                break;
            }
        }
        found
    };
    Ok(val.map(|v| v as i64))
}

fn opt_non_negative_filter_u64(
    rpc: &RpcArgs<'_>,
    idx: usize,
    kw_names: &[&str],
) -> Result<Option<u64>, BridgeRpcError> {
    opt_non_negative_filter_i64(rpc, idx, kw_names).map(|opt| opt.map(|v| v as u64))
}

/// Parses `corpRecProxy.SearchCorpAds` supporting both:
/// - The live V24 11-argument wire signature from `Corporation.GetRecruitmentAdsByCriteria`
///   (`eve/client/script/ui/services/corporation/base_corporation.pyj:826`):
///   `(typeMask, langMask, excludeAlliances, excludeFriendlyFire, spRestriction,
///     minMembers, maxMembers, maxISKTaxRate, maxLPTaxRate, searchTimeMask, otherMask)`
/// - Legacy 1..=4-argument calls: `(typeMask, langMask, minMembers, maxMembers)`.
fn parse_search_corp_ads_args(
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<SearchCorpAdsQuery, BridgeRpcError> {
    let rpc = RpcArgs::new(args, kwargs);
    let type_mask =
        opt_non_negative_filter_u64(&rpc, 0, &["typeMask", "searchMask"])?.unwrap_or(0);
    let lang_mask =
        opt_non_negative_filter_u64(&rpc, 1, &["langMask", "languageMask", "searchLangMask"])?
            .unwrap_or(0);
    let has_v24_kwarg = V24_SEARCH_CORP_ADS_KWARGS
        .iter()
        .any(|k| kwargs.contains_key(*k));
    let is_v24 = args.len() >= 5 || has_v24_kwarg;

    if is_v24 {
        let exclude_alliances = rpc.opt_boolish(2, "excludeAlliances")?.unwrap_or(false);
        let exclude_friendly_fire = rpc.opt_boolish(3, "excludeFriendlyFire")?.unwrap_or(false);
        // Validate wire types for spRestriction, searchTimeMask, and otherMask even though
        // `CorpRecruitmentAd` does not yet persist per-ad `min_sp`, `hour_mask1`, or `other_mask`.
        let _sp_restriction = opt_non_negative_filter_u64(&rpc, 4, &["spRestriction"])?;
        let min_members = opt_non_negative_filter_i64(&rpc, 5, &["minMembers"])?;
        let max_members = opt_non_negative_filter_i64(&rpc, 6, &["maxMembers"])?;
        let max_isk_tax_rate = rpc.opt_non_negative_f64(7, "maxISKTaxRate")?;
        let max_lp_tax_rate = rpc.opt_non_negative_f64(8, "maxLPTaxRate")?;
        let _search_time_mask = opt_non_negative_filter_u64(&rpc, 9, &["searchTimeMask"])?;
        let _other_mask = opt_non_negative_filter_u64(&rpc, 10, &["otherMask"])?;
        Ok(SearchCorpAdsQuery {
            is_v24: true,
            type_mask,
            lang_mask,
            exclude_alliances,
            exclude_friendly_fire,
            min_members,
            max_members,
            max_isk_tax_rate,
            max_lp_tax_rate,
        })
    } else {
        let min_members = opt_non_negative_filter_i64(&rpc, 2, &["minMembers"])?;
        let max_members = opt_non_negative_filter_i64(&rpc, 3, &["maxMembers"])?;
        Ok(SearchCorpAdsQuery {
            is_v24: false,
            type_mask,
            lang_mask,
            exclude_alliances: false,
            exclude_friendly_fire: false,
            min_members,
            max_members,
            max_isk_tax_rate: None,
            max_lp_tax_rate: None,
        })
    }
}

pub(crate) fn handle_corp_rec_queries(
    ctx: &ServerContext,
    corp_id: i64,
    now_unix: u64,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let rpc = RpcArgs::new(args, kwargs);
    let (filter_corp, filter_ad, search_query) = match (|| -> Result<_, BridgeRpcError> {
        let filter_corp = match method {
            "GetRecruitmentAdsByCorpID" => rpc.opt_i64(0, "corporationID")?.or(Some(corp_id)),
            "GetRecruitmentAdsForCorporation" => Some(corp_id),
            _ => None,
        };
        let filter_ad = if method == "GetRecruitmentAd" {
            rpc.opt_i64(0, "adID")?
        } else {
            None
        };
        let search_query = if method == "SearchCorpAds" {
            Some(parse_search_corp_ads_args(args, kwargs)?)
        } else {
            None
        };
        Ok((filter_corp, filter_ad, search_query))
    })() {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let ads = load_corp_rec_ads(ctx);
    if let Some(query) = search_query {
        let mut legacy_rows = Vec::new();
        let mut v24_entries = Vec::new();
        ctx.db.with_snapshot(|snap| {
            for ad in &ads {
                if now_unix >= ad.expiry_unix
                    || (query.type_mask != 0 && (ad.type_mask & query.type_mask) == 0)
                    || (query.lang_mask != 0 && (ad.lang_mask & query.lang_mask) == 0)
                {
                    continue;
                }
                let corp = snap.corporations.get(&ad.corp_id);
                let member_count = corp.map(|c| c.members.len()).unwrap_or(1) as i64;
                let alliance_id = corp.and_then(|c| c.alliance_id);
                let isk_tax_rate = corp.map(|c| c.tax_rate).unwrap_or(0.0);
                let lp_tax_rate = corp.map(|c| c.effective_lp_tax_rate()).unwrap_or(0.0);
                let friendly_fire_legal = snap.corp_governance.get(&ad.corp_id).is_some_and(|s| {
                    if let Some((pending_ff, eff_unix)) = s.pending_friendly_fire {
                        if now_unix >= eff_unix {
                            pending_ff
                        } else {
                            s.friendly_fire_legal
                        }
                    } else {
                        s.friendly_fire_legal
                    }
                });
                if (query.exclude_alliances && alliance_id.is_some())
                    || (query.exclude_friendly_fire && friendly_fire_legal)
                    || query.min_members.is_some_and(|min_m| member_count < min_m)
                    || query
                        .max_members
                        .is_some_and(|max_m| max_m > 0 && member_count > max_m)
                    || query
                        .max_isk_tax_rate
                        .is_some_and(|max_tax| isk_tax_rate > max_tax)
                    || query
                        .max_lp_tax_rate
                        .is_some_and(|max_tax| lp_tax_rate > max_tax)
                {
                    continue;
                }
                if query.is_v24 {
                    // V24 `Corporation.GetRecruitementEntryDataList` unpacks each result as
                    // `(grade, advert)` and reads advert attributes (`createDateTime`,
                    // `expiryDateTime`, `corporationID`, `allianceID`, `channelID`, `minSP`,
                    // `memberCount`, `adID`, `title`, `description`, `typeMask`, `langMask`,
                    // `otherMask`, `hourMask1`).
                    let requested_bits =
                        query.type_mask.count_ones() + query.lang_mask.count_ones();
                    let grade = if requested_bits == 0 {
                        100_i64
                    } else {
                        let matched_bits = (ad.type_mask & query.type_mask).count_ones()
                            + (ad.lang_mask & query.lang_mask).count_ones();
                        ((u64::from(matched_bits) * 100) / u64::from(requested_bits)) as i64
                    };
                    let created_unix = if ad.created_unix > 0 {
                        ad.created_unix
                    } else {
                        now_unix
                    };
                    let effective_expiry_unix = if ad.expiry_unix == u64::MAX {
                        now_unix.saturating_add(u64::from(ad.days.max(1)).saturating_mul(86_400))
                    } else {
                        ad.expiry_unix
                    };
                    let advert = PyRep::keyval([
                        ("adID", PyRep::Integer(ad.ad_id)),
                        ("corporationID", PyRep::Integer(ad.corp_id)),
                        (
                            "allianceID",
                            alliance_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                        ),
                        ("channelID", PyRep::None),
                        (
                            "createDateTime",
                            PyRep::Integer(safe_unix_to_filetime(created_unix)),
                        ),
                        (
                            "expiryDateTime",
                            PyRep::Integer(safe_unix_to_filetime(effective_expiry_unix)),
                        ),
                        ("minSP", PyRep::Integer(0)),
                        ("memberCount", PyRep::Integer(member_count)),
                        ("title", PyRep::String(ad.title.clone())),
                        ("description", PyRep::String(ad.description.clone())),
                        ("typeMask", PyRep::Integer(ad.type_mask as i64)),
                        ("langMask", PyRep::Integer(ad.lang_mask as i64)),
                        ("otherMask", PyRep::Integer(0)),
                        ("hourMask1", PyRep::Integer(0)),
                        ("recruiterID", PyRep::Integer(ad.recruiter_id)),
                    ]);
                    v24_entries.push(PyRep::Tuple(vec![PyRep::Integer(grade), advert]));
                } else {
                    legacy_rows.push(vec![
                        PyRep::Integer(ad.ad_id),
                        PyRep::Integer(ad.corp_id),
                        PyRep::String(ad.title.clone()),
                        PyRep::String(ad.description.clone()),
                        PyRep::Integer(ad.type_mask as i64),
                        PyRep::Integer(ad.recruiter_id),
                    ]);
                }
            }
        });
        if query.is_v24 {
            return Some(Ok(PyRep::List(v24_entries)));
        }
        return Some(Ok(PyRep::rowset(
            vec![
                "adID",
                "corporationID",
                "title",
                "description",
                "typeMask",
                "recruiterID",
            ],
            legacy_rows,
        )));
    }
    let mut rows = Vec::new();
    for ad in &ads {
        if filter_corp.is_some_and(|fc| fc != ad.corp_id)
            || filter_ad.is_some_and(|fa| fa != ad.ad_id)
        {
            continue;
        }
        rows.push(vec![
            PyRep::Integer(ad.ad_id),
            PyRep::Integer(ad.corp_id),
            PyRep::String(ad.title.clone()),
            PyRep::String(ad.description.clone()),
            PyRep::Integer(ad.type_mask as i64),
            PyRep::Integer(ad.recruiter_id),
        ]);
    }
    Some(Ok(PyRep::rowset(
        vec![
            "adID",
            "corporationID",
            "title",
            "description",
            "typeMask",
            "recruiterID",
        ],
        rows,
    )))
}

pub(crate) fn handle_get_wallet_divisions_info(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let is_gm = ServerContext::has_canonical_gm_role(session);
    let explicit_corp_id = match RpcArgs::positional(args).opt_i64(0, "corporationID") {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let now_unix = ctx.now_unix();
    let res = ctx.db.with_snapshot(|snap| {
        let caller_actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now_unix);
        let corp_id = explicit_corp_id.unwrap_or(caller_actor.corp_id);
        if eve_db::is_npc_corporation(&ctx.sde, corp_id) {
            let msg = "NPC corporations do not expose player wallet divisions";
            return Err(BridgeRpcError::with_client_error(
                "CorpRoleDenied",
                msg,
                ClientError::CustomInfo(msg.into()),
            ));
        }
        let Some(corp) = snap.corporations.get(&corp_id) else {
            let msg = format!("Corporation {corp_id} not found");
            return Err(BridgeRpcError::with_client_error(
                "CorporationNotFound",
                msg.clone(),
                ClientError::CustomInfo(msg),
            ));
        };
        if !is_gm {
            let target_actor =
                eve_db::CorpActor::resolve_for_corp(snap, &ctx.sde, corp_id, char_id, None, now_unix);
            if corp_id != caller_actor.corp_id || target_actor.require_member().is_err() {
                let msg =
                    "Viewing corporation wallet divisions requires membership in the target corporation";
                return Err(BridgeRpcError::with_client_error(
                    "CorpRoleDenied",
                    msg,
                    ClientError::CustomInfo(msg.into()),
                ));
            }
            if !target_actor.is_ceo
                && !corp_roles::has_role(target_actor.effective_roles, corp_roles::ROLE_ACCOUNTANT)
                && !corp_roles::has_role(
                    target_actor.effective_roles,
                    corp_roles::ROLE_JUNIOR_ACCOUNTANT,
                )
            {
                let msg = "Viewing corporation wallet divisions requires Accountant role";
                return Err(BridgeRpcError::with_client_error(
                    "CorpRoleDenied",
                    msg,
                    ClientError::CustomInfo(msg.into()),
                ));
            }
        }
        let rows: Vec<Vec<PyRep>> = (1..=7u8)
            .map(|d| {
                let name = corp
                    .wallet_divisions
                    .iter()
                    .find(|w| w.division_id == d)
                    .map(|w| w.name.clone())
                    .unwrap_or_else(|| {
                        if d == 1 {
                            "Master Wallet".into()
                        } else {
                            format!("Division {d}")
                        }
                    });
                vec![
                    PyRep::Integer(d as i64),
                    PyRep::String(name),
                    PyRep::Real(corp.division_balance(d).to_wire_f64()),
                    PyRep::Integer(999 + i64::from(d)),
                ]
            })
            .collect();
        Ok(rows)
    });
    match res {
        Ok(rows) => Some(Ok(PyRep::rowset(
            vec!["divisionID", "name", "balance", "key"],
            rows,
        ))),
        Err(e) => Some(Err(e)),
    }
}

pub(crate) fn handle_get_shares_by_shareholder(
    ctx: &ServerContext,
    is_gm: bool,
    char_id: i64,
    corp_id: i64,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let rpc = RpcArgs::positional(args);
    let (target_sh_id, corp_shares) = if rpc.len() >= 2 {
        let req_corp = matches!(
            rpc.get_raw(0, "corpShares"),
            Some(PyRep::Bool(true) | PyRep::Integer(1))
        );
        let explicit = match rpc.opt_i64(1, "shareholderID") {
            Ok(v) => v.unwrap_or(if req_corp { corp_id } else { char_id }),
            Err(e) => return Some(Err(e)),
        };
        (explicit, req_corp || explicit == corp_id)
    } else {
        match rpc.get_raw(0, "shareholderID") {
            None | Some(PyRep::Bool(false) | PyRep::Integer(0)) => (char_id, false),
            Some(PyRep::Bool(true) | PyRep::Integer(1)) => (corp_id, true),
            Some(_) => match rpc.req_i64(0, "shareholderID") {
                Ok(n) => (n, n == corp_id),
                Err(e) => return Some(Err(e)),
            },
        }
    };
    if !is_gm {
        if corp_shares {
            if target_sh_id != corp_id || corp_id <= 0 {
                return Some(Err(BridgeRpcError::with_client_error(
                    "CrpAccessDenied",
                    format!("Cannot view shares for entity {target_sh_id}"),
                    ClientError::user(UserErrorKey::CrpAccessDenied),
                )));
            }
            let now_unix = ctx.now_unix();
            let can_view_corp_shares = ctx.db.with_snapshot(|snap| {
                eve_db::CorpActor::resolve_for_corp(
                    snap, &ctx.sde, corp_id, char_id, None, now_unix,
                )
                .is_director()
            });
            if !can_view_corp_shares {
                return Some(Err(BridgeRpcError::with_client_error(
                    "CrpAccessDenied",
                    "Only CEO or Directors can view corporation-held shares",
                    ClientError::user(UserErrorKey::CrpAccessDenied),
                )));
            }
        } else if target_sh_id != char_id {
            return Some(Err(BridgeRpcError::with_client_error(
                "CrpAccessDenied",
                format!("Cannot view shares held by third-party entity {target_sh_id}"),
                ClientError::user(UserErrorKey::CrpAccessDenied),
            )));
        }
    }
    let rows: Vec<Vec<PyRep>> = with_corp_gov(ctx, |g| {
        let mut out = Vec::new();
        for (&cid, cgov) in g.iter() {
            if let Some(&cnt) = cgov.shares.get(&target_sh_id) {
                if cnt > 0 {
                    out.push(vec![
                        PyRep::Integer(target_sh_id),
                        PyRep::Integer(cid),
                        PyRep::Integer(cnt),
                    ]);
                }
            }
        }
        out
    });
    Some(Ok(PyRep::rowset(
        vec!["shareholderID", "corporationID", "shares"],
        rows,
    )))
}

pub(crate) fn encode_corp_roles(names: &[String]) -> u64 {
    let mut mask = 0u64;
    for name in names {
        for &(bit, client_name, esi_name) in crate::esi::corp_governance_routes::CORP_ROLE_DEFINITIONS
        {
            if name == esi_name || name == client_name {
                mask |= bit;
            }
        }
    }
    mask
}

const TITLE_ROLE_COLS: [&str; 8] = [
    "roles",
    "grantableRoles",
    "rolesAtHQ",
    "grantableRolesAtHQ",
    "rolesAtBase",
    "grantableRolesAtBase",
    "rolesAtOther",
    "grantableRolesAtOther",
];

pub(crate) fn parse_title_row_cells(
    cols: Option<&[String]>,
    cells: &[PyRep],
) -> Option<(i64, String, [u64; 8])> {
    let col_idx = |name: &str, default_idx: usize| -> usize {
        cols.and_then(|c| c.iter().position(|n| n == name))
            .unwrap_or(default_idx)
    };
    let tid = cells.get(col_idx("titleID", 0)).and_then(PyRep::as_i64)?;
    if tid <= 0 {
        return None;
    }
    let tname = cells
        .get(col_idx("titleName", 1))
        .and_then(PyRep::as_str)
        .unwrap_or("")
        .to_string();
    let mut masks = [0u64; 8];
    for (i, col_name) in TITLE_ROLE_COLS.iter().enumerate() {
        let idx = col_idx(col_name, i + 2);
        masks[i] = (cells.get(idx).and_then(PyRep::as_i64).unwrap_or(0) as u64)
            & !corp_roles::ROLE_DIRECTOR;
    }
    Some((tid, tname, masks))
}

pub(crate) fn parse_title_dict_entry(entry: &PyRep) -> Option<(i64, String, [u64; 8])> {
    let tid = entry.dict_get("titleID").and_then(PyRep::as_i64)?;
    if tid <= 0 {
        return None;
    }
    let tname = entry
        .dict_get("titleName")
        .and_then(PyRep::as_str)
        .unwrap_or("")
        .to_string();
    let mut masks = [0u64; 8];
    for (i, col_name) in TITLE_ROLE_COLS.iter().enumerate() {
        masks[i] = (entry.dict_get(col_name).and_then(PyRep::as_i64).unwrap_or(0) as u64)
            & !corp_roles::ROLE_DIRECTOR;
    }
    Some((tid, tname, masks))
}

pub(crate) fn parse_title_update_rows(args: &[PyRep]) -> Vec<(i64, String, [u64; 8])> {
    let rpc = RpcArgs::positional(args);
    if let Some(first) = rpc.get_raw(0, "") {
        match first {
            PyRep::Rowset { columns, rows } => {
                let out: Vec<_> = rows
                    .iter()
                    .filter_map(|r| parse_title_row_cells(Some(columns), r))
                    .collect();
                if !out.is_empty() {
                    return out;
                }
            }
            PyRep::Object { args: obj_args, .. } => {
                if let (
                    Some(PyRep::List(hdr) | PyRep::Tuple(hdr)),
                    Some(PyRep::List(lines) | PyRep::Tuple(lines)),
                ) = (obj_args.dict_get("header"), obj_args.dict_get("lines"))
                {
                    let cols: Vec<String> = hdr
                        .iter()
                        .filter_map(|c| c.as_str().map(String::from))
                        .collect();
                    let out: Vec<_> = lines
                        .iter()
                        .filter_map(|line| match line {
                            PyRep::List(cells) | PyRep::Tuple(cells) => {
                                parse_title_row_cells(Some(&cols), cells)
                            }
                            _ => parse_title_dict_entry(line),
                        })
                        .collect();
                    if !out.is_empty() {
                        return out;
                    }
                }
                if let Some(single) = parse_title_dict_entry(first) {
                    return vec![single];
                }
            }
            PyRep::List(entries) | PyRep::Tuple(entries) => {
                let out: Vec<_> = entries
                    .iter()
                    .filter_map(|entry| match entry {
                        PyRep::List(cells) | PyRep::Tuple(cells) => {
                            parse_title_row_cells(None, cells)
                        }
                        _ => parse_title_dict_entry(entry),
                    })
                    .collect();
                if !out.is_empty() {
                    return out;
                }
            }
            _ => {
                if let Some(single) = parse_title_dict_entry(first) {
                    return vec![single];
                }
            }
        }
    }
    let title_id = rpc.opt_i64(0, "titleID").ok().flatten().unwrap_or(1).max(1);
    let title_name = rpc
        .opt_str(1, "titleName")
        .ok()
        .flatten()
        .unwrap_or("Squad Leader")
        .to_string();
    let mut masks = [0u64; 8];
    for (i, col_name) in TITLE_ROLE_COLS.iter().enumerate() {
        masks[i] = (rpc.opt_i64(i + 2, col_name).ok().flatten().unwrap_or(0) as u64)
            & !corp_roles::ROLE_DIRECTOR;
    }
    vec![(title_id, title_name, masks)]
}

pub(crate) fn handle_get_titles(
    ctx: &ServerContext,
    corp_id: i64,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let mut by_id: std::collections::BTreeMap<i64, (String, [u64; 8])> =
        std::collections::BTreeMap::new();
    ctx.db.with_snapshot(|snap| {
        if snap.corporations.contains_key(&corp_id) {
            for i in 0..16 {
                by_id.insert(1i64 << i, (String::new(), [0; 8]));
            }
        }
        if let Some(entries) = snap.corp_titles.get(&corp_id) {
            for t in entries {
                by_id.insert(
                    t.title_id,
                    (
                        t.name.clone(),
                        [
                            encode_corp_roles(&t.roles),
                            encode_corp_roles(&t.grantable_roles),
                            encode_corp_roles(&t.roles_at_hq),
                            encode_corp_roles(&t.grantable_roles_at_hq),
                            encode_corp_roles(&t.roles_at_base),
                            encode_corp_roles(&t.grantable_roles_at_base),
                            encode_corp_roles(&t.roles_at_other),
                            encode_corp_roles(&t.grantable_roles_at_other),
                        ],
                    ),
                );
            }
        }
        if let Some(gov) = snap.corp_governance.get(&corp_id) {
            for (&tid, (tname, rmask)) in &gov.titles {
                by_id
                    .entry(tid)
                    .and_modify(|(n, masks)| {
                        *n = tname.clone();
                        masks[0] |= *rmask;
                    })
                    .or_insert_with(|| (tname.clone(), [*rmask, 0, 0, 0, 0, 0, 0, 0]));
            }
        }
    });
    let header: Vec<PyRep> = [
        "titleID",
        "titleName",
        "roles",
        "grantableRoles",
        "rolesAtHQ",
        "grantableRolesAtHQ",
        "rolesAtBase",
        "grantableRolesAtBase",
        "rolesAtOther",
        "grantableRolesAtOther",
    ]
    .into_iter()
    .map(|col| PyRep::String(col.into()))
    .collect();
    let entries: Vec<(PyRep, PyRep)> = by_id
        .into_iter()
        .map(|(tid, (tname, masks))| {
            let line = vec![
                PyRep::Integer(tid),
                PyRep::String(tname),
                PyRep::Integer(masks[0] as i64),
                PyRep::Integer(masks[1] as i64),
                PyRep::Integer(masks[2] as i64),
                PyRep::Integer(masks[3] as i64),
                PyRep::Integer(masks[4] as i64),
                PyRep::Integer(masks[5] as i64),
                PyRep::Integer(masks[6] as i64),
                PyRep::Integer(masks[7] as i64),
            ];
            let row_obj = PyRep::Object {
                type_name: "util.Row".into(),
                args: Box::new(PyRep::Tuple(vec![
                    PyRep::List(header.clone()),
                    PyRep::List(line),
                ])),
            };
            (PyRep::Integer(tid), row_obj)
        })
        .collect();
    Some(Ok(PyRep::Dict(entries)))
}

pub(crate) fn handle_get_recruiters(
    ctx: &ServerContext,
    corp_id: i64,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let ads = load_corp_rec_ads(ctx);
    let rpc = RpcArgs::positional(args);
    let (target_corp, target_ad) = if rpc.len() >= 2 {
        let tc = match rpc.opt_i64(0, "corpID") {
            Ok(v) => v.unwrap_or(corp_id),
            Err(e) => return Some(Err(e)),
        };
        let ta = match rpc.opt_i64(1, "adID") {
            Ok(v) => v.unwrap_or(1),
            Err(e) => return Some(Err(e)),
        };
        (tc, ta)
    } else {
        let ta = match rpc.opt_i64(0, "adID") {
            Ok(v) => v.unwrap_or(1),
            Err(e) => return Some(Err(e)),
        };
        let tc = ads
            .iter()
            .find(|a| a.ad_id == ta)
            .map(|a| a.corp_id)
            .unwrap_or(corp_id);
        (tc, ta)
    };
    let recruiters: Vec<PyRep> = ads
        .iter()
        .find(|a| a.corp_id == target_corp && a.ad_id == target_ad)
        .map(|ad| {
            if !ad.recruiters.is_empty() {
                ad.recruiters
                    .iter()
                    .filter(|&&id| id > 0)
                    .map(|&id| PyRep::Integer(id))
                    .collect()
            } else if ad.recruiter_id > 0 {
                vec![PyRep::Integer(ad.recruiter_id)]
            } else {
                Vec::new()
            }
        })
        .unwrap_or_default();
    Some(Ok(PyRep::List(recruiters)))
}

pub(crate) fn require_corp_director_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    char_id: i64,
    now_unix: u64,
) -> Result<i64, BridgeRpcError> {
    let actor = eve_db::CorpActor::resolve(snap, sde, char_id, now_unix);
    if actor.is_director() {
        Ok(actor.corp_id)
    } else {
        let msg = "Director or CEO role is required";
        Err(BridgeRpcError::with_client_error(
            "CorpRoleDenied",
            msg,
            ClientError::CustomInfo(msg.into()),
        ))
    }
}

/// Returns the caller's alliance ID inside `snap` when the caller's corporation is that alliance's executor and caller is CEO/Director.
pub(crate) fn require_executor_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    char_id: i64,
    now_unix: u64,
) -> Result<i64, BridgeRpcError> {
    let actor = eve_db::CorpActor::resolve(snap, sde, char_id, now_unix);
    // Resolve the corporation's alliance from DB corp records even when an enrolled
    // character is excluded from `corp.members`, so non-member/non-director errors take
    // precedence over `NotInAlliance` on an executor corporation.
    let corp_alliance_id = if actor.corp_id > 0 {
        eve_db::corp_actor::resolve_corp_alliance_id(
            snap,
            sde,
            actor.corp_id,
            snap.characters.get(&char_id),
        )
    } else {
        None
    };
    match corp_alliance_id
        .filter(|&aid| aid > 0)
        .and_then(|aid| snap.alliances.get(&aid).map(|a| (aid, a.executor_corp_id)))
    {
        Some((aid, exec_corp)) if actor.corp_id > 0 && exec_corp == actor.corp_id => {
            if actor.is_director() {
                Ok(aid)
            } else {
                let msg = "Director or CEO role is required";
                Err(BridgeRpcError::with_client_error(
                    "CorpRoleDenied",
                    msg,
                    ClientError::CustomInfo(msg.into()),
                ))
            }
        }
        Some(_) => {
            let msg = "Only the executor corporation can manage the alliance";
            Err(BridgeRpcError::with_client_error(
                "NotAllianceExecutor",
                msg,
                ClientError::CustomInfo(msg.into()),
            ))
        }
        None => {
            let msg = "Your corporation is not in an alliance";
            Err(BridgeRpcError::with_client_error(
                "NotInAlliance",
                msg,
                ClientError::CustomInfo(msg.into()),
            ))
        }
    }
}

/// Returns the caller's alliance ID when the caller's corporation is that alliance's executor and caller is CEO/Director.
#[cfg(test)]
pub(crate) fn require_executor(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<i64, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    ctx.db
        .with_snapshot(|snap| require_executor_in_snap(snap, &ctx.sde, char_id, now_unix))
}

pub(crate) fn read_alliance_sov_cfg(
    snap: &eve_db::WorldStateSnapshot,
    aid: i64,
    now_unix: u64,
) -> eve_db::AllianceSovConfig {
    let mut cfg = snap
        .cluster_and_runtime
        .alliance_sov_cfg
        .get(&aid)
        .cloned()
        .unwrap_or_default();
    if cfg.capital_valid_after_unix > 0 && now_unix >= cfg.capital_valid_after_unix {
        if let Some(pending) = cfg.pending_capital_system_id.take() {
            cfg.capital_system_id = Some(pending);
        }
        cfg.capital_valid_after_unix = 0;
    }
    if cfg.prime_valid_after_unix > 0 && now_unix >= cfg.prime_valid_after_unix {
        cfg.current_prime_hour = cfg.new_prime_hour;
        cfg.prime_valid_after_unix = 0;
    }
    cfg
}

pub(crate) fn write_alliance_sov_cfg(
    snap: &mut eve_db::WorldStateSnapshot,
    aid: i64,
    cfg: &eve_db::AllianceSovConfig,
) {
    snap.cluster_and_runtime
        .alliance_sov_cfg
        .insert(aid, cfg.clone());
}

pub(crate) fn resolve_alliance_id_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    char_id: i64,
    bound_obj_id: Option<i64>,
    now_unix: u64,
) -> Result<i64, BridgeRpcError> {
    if let Some(id) = bound_obj_id.filter(|&id| id > 0) {
        return Ok(id);
    }
    let actor = eve_db::CorpActor::resolve(snap, sde, char_id, now_unix);
    if let Some(aid) = actor.alliance_id.filter(|&id| id > 0) {
        return Ok(aid);
    }
    let msg = "Character is not in an alliance";
    Err(BridgeRpcError::with_client_error(
        "NotInAlliance",
        msg,
        ClientError::CustomInfo(msg.into()),
    ))
}

pub(crate) fn handle_get_capital_system_info(
    ctx: &ServerContext,
    session: &SessionState,
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    let cfg = ctx.db.with_snapshot(|snap| -> Result<eve_db::AllianceSovConfig, BridgeRpcError> {
        let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix)?;
        let mut cfg = read_alliance_sov_cfg(snap, aid, now_unix);
        if cfg.capital_system_id.is_none() {
            let sov_sys = snap
                .system_states
                .iter()
                .filter(|(_, st)| st.sov_alliance_id == Some(aid))
                .map(|(&sys_id, _)| sys_id as i64)
                .min();
            cfg.capital_system_id = sov_sys.or_else(|| {
                snap.characters
                    .get(&char_id)
                    .map(|c| c.solar_system_id as i64)
                    .or(session.solar_system_id.map(i64::from))
            });
        }
        Ok(cfg)
    })?;
    let valid_after = if cfg.capital_valid_after_unix > 0 {
        super::market_trading::unix_to_filetime(cfg.capital_valid_after_unix)
    } else {
        0
    };
    Ok(PyRep::keyval([
        (
            "currentCapitalSystem",
            cfg.capital_system_id
                .map(PyRep::Integer)
                .unwrap_or(PyRep::None),
        ),
        (
            "newCapitalSystem",
            cfg.pending_capital_system_id
                .map(PyRep::Integer)
                .unwrap_or(PyRep::None),
        ),
        ("newCapitalSystemValidAfter", PyRep::Integer(valid_after)),
    ]))
}

pub(crate) fn handle_set_capital_system(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::positional(args);
    let sys_id = rpc.req_u32(0, "solarSystemID")?;
    let _ = rpc.req_positive_i64(0, "solarSystemID")?;
    let sys_id_i64 = i64::from(sys_id);
    if !ctx.sde.solar_systems.contains_key(&sys_id) {
        let msg = format!("Unknown solar system {sys_id}");
        return Err(BridgeRpcError::with_client_error(
            "InvalidSolarSystem",
            msg.clone(),
            ClientError::CustomInfo(msg),
        ));
    }
    let now_unix = ctx.now_unix();
    let (aid, old_cap) = ctx
        .db
        .try_with_mut_snapshot(|snap| -> Result<(i64, Option<i64>), BridgeRpcError> {
            let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
            let mut cfg = read_alliance_sov_cfg(snap, aid, now_unix);
            let prev = cfg.capital_system_id;
            cfg.pending_capital_system_id = Some(sys_id_i64);
            cfg.capital_valid_after_unix = now_unix + 7 * 86_400;
            write_alliance_sov_cfg(snap, aid, &cfg);
            Ok((aid, prev))
        })?;
    ctx.emit_typed(NotificationTarget::Alliance(aid), OnUpdateCapitalInfo {});
    ctx.emit_typed(
        NotificationTarget::Alliance(aid),
        OnCapitalSystemChanged {
            change: PyRep::Tuple(vec![
                PyRep::Integer(aid),
                old_cap.map(PyRep::Integer).unwrap_or(PyRep::None),
                PyRep::Integer(sys_id_i64),
            ]),
        },
    );
    Ok(PyRep::Bool(true))
}

pub(crate) fn handle_cancel_capital_system_transition(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    let aid = ctx
        .db
        .try_with_mut_snapshot(|snap| -> Result<i64, BridgeRpcError> {
            let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
            let mut cfg = read_alliance_sov_cfg(snap, aid, now_unix);
            if cfg.pending_capital_system_id.is_none() {
                let msg = "No pending capital system transition to cancel";
                return Err(BridgeRpcError::with_client_error(
                    "NoCapitalSystemTransition",
                    msg,
                    ClientError::CustomInfo(msg.into()),
                ));
            }
            cfg.pending_capital_system_id = None;
            cfg.capital_valid_after_unix = 0;
            write_alliance_sov_cfg(snap, aid, &cfg);
            Ok(aid)
        })?;
    ctx.emit_typed(NotificationTarget::Alliance(aid), OnUpdateCapitalInfo {});
    Ok(PyRep::Bool(true))
}

pub(crate) fn handle_get_prime_time_info(
    ctx: &ServerContext,
    session: &SessionState,
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    let cfg = ctx
        .db
        .with_snapshot(|snap| -> Result<eve_db::AllianceSovConfig, BridgeRpcError> {
            let aid =
                resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix)?;
            Ok(read_alliance_sov_cfg(snap, aid, now_unix))
        })?;
    let valid_after = if cfg.prime_valid_after_unix > 0 {
        super::market_trading::unix_to_filetime(cfg.prime_valid_after_unix)
    } else {
        0
    };
    Ok(PyRep::keyval([
        ("currentPrimeHour", PyRep::Integer(cfg.current_prime_hour)),
        ("newPrimeHour", PyRep::Integer(cfg.new_prime_hour)),
        ("newPrimeHourValidAfter", PyRep::Integer(valid_after)),
    ]))
}

pub(crate) fn handle_set_prime_hour(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let hour = RpcArgs::positional(args).req_i64(0, "hour")?;
    if !(0..=23).contains(&hour) {
        let msg = format!("Prime hour must be 0..=23, got {hour}");
        return Err(BridgeRpcError::with_client_error(
            "InvalidPrimeHour",
            msg.clone(),
            ClientError::CustomInfo(msg),
        ));
    }
    let now_unix = ctx.now_unix();
    let aid = ctx
        .db
        .try_with_mut_snapshot(|snap| -> Result<i64, BridgeRpcError> {
            let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
            let mut cfg = read_alliance_sov_cfg(snap, aid, now_unix);
            cfg.new_prime_hour = hour;
            cfg.prime_valid_after_unix = now_unix + 48 * 3600;
            write_alliance_sov_cfg(snap, aid, &cfg);
            Ok(aid)
        })?;
    ctx.emit_typed(NotificationTarget::Alliance(aid), OnUpdateCapitalInfo {});
    Ok(PyRep::Bool(true))
}

pub(crate) fn handle_get_alliance_sov_structures_info(
    ctx: &ServerContext,
    session: &SessionState,
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    let (structures_list, campaigns_list, scores_list) = ctx.db.with_snapshot(
        |snap| -> Result<(Vec<PyRep>, Vec<PyRep>, Vec<PyRep>), BridgeRpcError> {
            let aid =
                resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix)?;
        let member_corps: HashSet<i64> = snap
            .alliances
            .get(&aid)
            .map(|a| a.member_corp_ids.clone())
            .unwrap_or_default();
        let mut sov_struct_ids = HashSet::new();
        let mut sov_structs: Vec<&eve_db::UpwellStructureRecord> = snap
            .structures
            .values()
            .filter(|s| {
                let owned_by_alliance = member_corps.contains(&s.owner_corp_id)
                    || snap
                        .system_states
                        .get(&s.solar_system_id)
                        .is_some_and(|st| st.sov_alliance_id == Some(aid));
                let is_sov_type = matches!(s.type_id, 32226 | 32458 | 81242)
                    || snap.sov_runtime.sov_hubs.contains_key(&s.structure_id);
                owned_by_alliance && is_sov_type
            })
            .collect();
        sov_structs.sort_by_key(|s| s.structure_id);

        let mut structures_out = Vec::with_capacity(sov_structs.len());
        for s in sov_structs {
            sov_struct_ids.insert(s.structure_id);
            let (vuln_start, vuln_end) = snap
                .sov_runtime
                .adm_vulnerability_windows
                .get(&s.structure_id)
                .map(|&(st, en)| {
                    (
                        super::market_trading::unix_to_filetime(st),
                        super::market_trading::unix_to_filetime(en),
                    )
                })
                .unwrap_or((0, 0));
            let adm = snap
                .system_states
                .get(&s.solar_system_id)
                .map(|st| {
                    1.0 + f64::from(st.military_index.min(5)) * 0.4
                        + f64::from(st.industrial_index.min(5)) * 0.4
                        + f64::from(st.strategic_index.min(5)) * 0.2
                })
                .unwrap_or(1.0);
            structures_out.push(PyRep::keyval([
                ("itemID", PyRep::Integer(s.structure_id)),
                ("typeID", PyRep::Integer(i64::from(s.type_id))),
                ("solarSystemID", PyRep::Integer(i64::from(s.solar_system_id))),
                ("allianceID", PyRep::Integer(aid)),
                ("vulnerabilityOccupancyLevel", PyRep::Real(adm)),
                ("vulnerableStartTime", PyRep::Integer(vuln_start)),
                ("vulnerableEndTime", PyRep::Integer(vuln_end)),
            ]));
        }

        let mut seen_campaigns = std::collections::BTreeMap::<i64, (u32, i64)>::new();
        for &(hub_id, sys_id, cap_aid) in snap.sov_runtime.command_nodes.values() {
            if sov_struct_ids.contains(&hub_id)
                || snap
                    .system_states
                    .get(&sys_id)
                    .is_some_and(|st| st.sov_alliance_id == Some(aid))
            {
                seen_campaigns.entry(hub_id).or_insert((sys_id, cap_aid));
            }
        }
        let mut campaigns_out = Vec::with_capacity(seen_campaigns.len());
        let mut scores_out = Vec::new();
        for (hub_id, (sys_id, _cap_aid)) in seen_campaigns {
            campaigns_out.push(PyRep::keyval([
                ("campaignID", PyRep::Integer(hub_id)),
                ("sourceItemID", PyRep::Integer(hub_id)),
                ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                ("eventType", PyRep::Integer(8)),
                (
                    "startTime",
                    PyRep::Integer(super::market_trading::unix_to_filetime(now_unix)),
                ),
            ]));
        }
        let mut score_hub_ids: Vec<i64> = snap
            .sov_runtime
            .command_node_scores
            .keys()
            .copied()
            .filter(|hub_id| {
                sov_struct_ids.contains(hub_id)
                    || snap
                        .structures
                        .get(hub_id)
                        .is_some_and(|s| member_corps.contains(&s.owner_corp_id))
            })
            .collect();
        score_hub_ids.sort_unstable();
        for hub_id in score_hub_ids {
            if let Some(entries) = snap.sov_runtime.command_node_scores.get(&hub_id) {
                for &(team_id, score) in entries {
                    scores_out.push(PyRep::keyval([
                        ("sourceItemID", PyRep::Integer(hub_id)),
                        ("teamID", PyRep::Integer(team_id)),
                        ("score", PyRep::Real(score)),
                    ]));
                }
            }
        }
        Ok((structures_out, campaigns_out, scores_out))
    })?;
    Ok(PyRep::Tuple(vec![
        PyRep::List(structures_list),
        PyRep::List(campaigns_list),
        PyRep::List(scores_list),
    ]))
}

pub(crate) fn handle_get_alliance_bill_balance(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let bill_id_opt = RpcArgs::positional(args)
        .get_raw(0, "billID")
        .and_then(|v| v.as_i64())
        .filter(|&id| id > 0);
    let now_unix = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix)?;
        if let Some(bill_id) = bill_id_opt {
            let Some(note) = snap
                .owner_notes
                .get(&super::wallet_services_ext::bill_note_id(bill_id))
            else {
                let msg = format!("Bill {bill_id} not found");
                return Err(BridgeRpcError::with_client_error(
                    "BillNotFound",
                    msg.clone(),
                    ClientError::CustomInfo(msg),
                ));
            };
            let bill: super::wallet_services_ext::CorpBillRecord =
                serde_json::from_str(&note.note).map_err(|_| {
                    let msg = "Corrupt bill record";
                    BridgeRpcError::with_client_error(
                        "BillNotFound",
                        msg,
                        ClientError::CustomInfo(msg.into()),
                    )
                })?;
            if bill.debtor_id != aid && bill.creditor_id != aid {
                return Err(BridgeRpcError::with_client_error(
                    "AccessDenied",
                    "Bill does not belong to caller alliance",
                    ClientError::user(UserErrorKey::AccessDenied),
                ));
            }
            let bal = if bill.paid {
                0.0
            } else {
                eve_db::IskCents(bill.amount_cents).to_wire_f64()
            };
            Ok(PyRep::Real(bal))
        } else {
            let total_cents: i64 = snap
                .owner_notes
                .values()
                .filter(|n| n.character_id == -71)
                .filter_map(|n| {
                    serde_json::from_str::<super::wallet_services_ext::CorpBillRecord>(&n.note).ok()
                })
                .filter(|b| !b.paid && b.debtor_id == aid)
                .map(|b| b.amount_cents)
                .sum();
            Ok(PyRep::Real(eve_db::IskCents(total_cents).to_wire_f64()))
        }
    })
}

pub(crate) fn handle_get_alliance_bills(
    ctx: &ServerContext,
    session: &SessionState,
    receivable: bool,
    bound_obj_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();
    let rows = ctx.db.with_snapshot(|snap| -> Result<Vec<Vec<PyRep>>, BridgeRpcError> {
        let aid = resolve_alliance_id_in_snap(snap, &ctx.sde, char_id, bound_obj_id, now_unix)?;
        let mut bills: Vec<super::wallet_services_ext::CorpBillRecord> = snap
            .owner_notes
            .values()
            .filter(|n| n.character_id == -71)
            .filter_map(|n| {
                serde_json::from_str::<super::wallet_services_ext::CorpBillRecord>(&n.note).ok()
            })
            .filter(|b| {
                if receivable {
                    b.creditor_id == aid
                } else {
                    !b.paid && b.debtor_id == aid
                }
            })
            .collect();
        bills.sort_by_key(|b| b.bill_id);
        Ok(bills
            .iter()
            .map(super::wallet_serverops::bill_to_row)
            .collect::<Vec<_>>())
    })?;
    Ok(PyRep::rowset(super::wallet_serverops::bill_columns(), rows))
}

pub(crate) fn handle_pay_alliance_bill(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::new(args, kwargs);
    let bill_id = rpc.req_positive_i64(0, "billID")?;
    let from_account_key = rpc
        .opt_i64(1, "fromAccountKey")?
        .unwrap_or(1000)
        .clamp(1000, 1006) as u16;
    let div_id = (from_account_key - 999) as u8;
    let now_unix = ctx.now_unix();
    let aid = ctx
        .db
        .try_with_mut_snapshot(|snap| -> Result<i64, BridgeRpcError> {
            let aid = require_executor_in_snap(snap, &ctx.sde, char_id, now_unix)?;
            let corp_id = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now_unix).corp_id;
            let nid = super::wallet_services_ext::bill_note_id(bill_id);
            let Some(note) = snap.owner_notes.get(&nid) else {
                let msg = format!("Bill {bill_id} not found");
                return Err(BridgeRpcError::with_client_error(
                    "BillNotFound",
                    msg.clone(),
                    ClientError::CustomInfo(msg),
                ));
            };
            let mut bill: super::wallet_services_ext::CorpBillRecord =
                serde_json::from_str(&note.note).map_err(|_| {
                    let msg = "Corrupt bill record";
                    BridgeRpcError::with_client_error(
                        "BillNotFound",
                        msg,
                        ClientError::CustomInfo(msg.into()),
                    )
                })?;
            if bill.paid {
                let msg = "Bill is already paid";
                return Err(BridgeRpcError::with_client_error(
                    "BillAlreadyPaid",
                    msg,
                    ClientError::CustomInfo(msg.into()),
                ));
            }
            if bill.debtor_id != aid {
                return Err(BridgeRpcError::with_client_error(
                    "AccessDenied",
                    "Bill does not belong to caller alliance",
                    ClientError::user(UserErrorKey::AccessDenied),
                ));
            }
            super::market_trading::market_orders_corp_auth::require_corp_accountant_spend_role(
                snap,
                corp_id,
                char_id,
                from_account_key,
                now_unix,
                "CorpRoleRequired",
            )?;
            let amt = eve_db::IskCents(bill.amount_cents);
            let corp = snap.corporations.get_mut(&corp_id).ok_or_else(|| {
                let msg = "Executor corporation not found";
                BridgeRpcError::with_client_error(
                    "CorporationNotFound",
                    msg,
                    ClientError::CustomInfo(msg.into()),
                )
            })?;
            let bal_after = corp.debit_division(div_id, amt).ok_or_else(|| {
                BridgeRpcError::with_client_error(
                    "NotEnoughMoney",
                    "Insufficient corporation division ISK to pay alliance bill",
                    ClientError::user(UserErrorKey::NotEnoughMoney),
                )
            })?;
            snap.append_journal(
                corp_id,
                "BillPayment",
                amt,
                bal_after,
                format!("Paid alliance bill {bill_id}"),
            );
            let cred_corp = snap
                .alliances
                .get(&bill.creditor_id)
                .map(|a| a.executor_corp_id)
                .unwrap_or(bill.creditor_id);
            if let Some(cred) = snap.corporations.get_mut(&cred_corp) {
                cred.credit_division(1, amt);
            }
            bill.paid = true;
            bill.paid_by_division = Some(from_account_key);
            super::wallet_services_ext::save_json_note(
                snap,
                nid,
                -71,
                bill_id,
                format!("bill:{bill_id}"),
                &bill,
                now_unix,
            );
            Ok(aid)
        })?;
    ctx.emit_typed_with_id_type(
        NotificationTarget::Alliance(aid),
        "allianceid",
        OnCorpWalletBillsChanged {},
    );
    Ok(PyRep::Bool(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eve_db::{AllianceRecord, CorporationRecord};

    fn setup_alliance_exec_ctx() -> (ServerContext, SessionState, i64, i64) {
        let ctx = ServerContext::new();
        let char_id = 90_550_001_i64;
        let corp_id = 98_550_001_i64;
        let aid = 99_550_001_i64;
        ctx.db.with_mut_snapshot(|snap| {
            let mut ch = snap.characters.values().next().unwrap().clone();
            ch.character_id = char_id;
            ch.corporation_id = corp_id;
            ch.alliance_id = Some(aid);
            snap.characters.insert(char_id, ch);

            let mut corp = CorporationRecord::default();
            corp.corporation_id = corp_id;
            corp.name = "Delegation Exec Corp".into();
            corp.ticker = "DEXEC".into();
            corp.ceo_id = char_id;
            corp.alliance_id = Some(aid);
            corp.members = HashSet::from([char_id]);
            corp.member_roles = HashMap::new();
            corp.ensure_wallet_divisions();
            snap.corporations.insert(corp_id, corp);

            snap.alliances.insert(
                aid,
                AllianceRecord {
                    alliance_id: aid,
                    name: "Delegation Alliance".into(),
                    short_name: "DALL".into(),
                    executor_corp_id: corp_id,
                    member_corp_ids: HashSet::from([corp_id]),
                },
            );
        });
        let mut sess = SessionState::new(9_550);
        sess.user_id = Some(9_550);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(corp_id);
        sess.alliance_id = Some(aid);
        sess.corp_role = u64::MAX;
        (ctx, sess, corp_id, aid)
    }

    #[test]
    fn set_capital_system_rejects_u32_truncation_and_non_positive_ids() {
        let (ctx, sess, _, aid) = setup_alliance_exec_ctx();
        let wrapped_jita = (1_i64 << 32) + 30_000_142;
        assert_eq!(
            handle_set_capital_system(&ctx, &sess, &[PyRep::Integer(wrapped_jita)])
                .unwrap_err()
                .code,
            "InvalidArgument"
        );
        for bad in [0_i64, -1_i64] {
            assert_eq!(
                handle_set_capital_system(&ctx, &sess, &[PyRep::Integer(bad)])
                    .unwrap_err()
                    .code,
                "InvalidArgument"
            );
        }
        assert_eq!(
            handle_set_capital_system(&ctx, &sess, &[PyRep::Integer(30_000_142)]).unwrap(),
            PyRep::Bool(true)
        );
        let stored = ctx
            .db
            .with_snapshot(|snap| read_alliance_sov_cfg(snap, aid, 0).pending_capital_system_id);
        assert_eq!(stored, Some(30_000_142));
    }

    #[test]
    fn get_alliance_bill_balance_handles_optional_and_non_int_contract_args() {
        let (ctx, sess, _, aid) = setup_alliance_exec_ctx();
        for arg in [
            vec![],
            vec![PyRep::None],
            vec![PyRep::Integer(0)],
            vec![PyRep::String("Test".into())],
        ] {
            let bal = handle_get_alliance_bill_balance(&ctx, &sess, &arg, Some(aid)).unwrap();
            assert_eq!(bal, PyRep::Real(0.0));
        }
    }

    #[test]
    fn search_corp_ads_rejects_negative_masks_and_accepts_language_mask_kwarg() {
        let (ctx, mut sess, corp_id, _) = setup_alliance_exec_ctx();
        let empty_kw = HashMap::new();
        assert_eq!(
            handle_corp_rec_queries(
                &ctx,
                corp_id,
                0,
                "SearchCorpAds",
                &[PyRep::Integer(-1)],
                &empty_kw,
            )
            .unwrap()
            .unwrap_err()
            .code,
            "InvalidArgument"
        );
        assert_eq!(
            handle_corp_rec_queries(
                &ctx,
                corp_id,
                0,
                "SearchCorpAds",
                &[PyRep::Integer(0), PyRep::Integer(-2)],
                &empty_kw,
            )
            .unwrap()
            .unwrap_err()
            .code,
            "InvalidArgument"
        );
        let bad_kw = HashMap::from([("languageMask".into(), PyRep::Integer(-3))]);
        assert_eq!(
            handle_corp_rec_queries(&ctx, corp_id, 0, "SearchCorpAds", &[PyRep::Integer(0)], &bad_kw)
                .unwrap()
                .unwrap_err()
                .code,
            "InvalidArgument"
        );
        let ok_kw = HashMap::from([("languageMask".into(), PyRep::Integer(4))]);
        assert!(
            handle_corp_rec_queries(&ctx, corp_id, 0, "SearchCorpAds", &[PyRep::Integer(0)], &ok_kw)
                .unwrap()
                .is_ok()
        );
        sess.role = eve_machonet::service_roles::ROLE_GMH;
        assert!(
            handle_get_wallet_divisions_info(&ctx, &mut sess, &[PyRep::Integer(corp_id)])
                .unwrap()
                .is_ok()
        );
    }

    #[test]
    fn alliance_delegation_ignores_stale_session_alliance_id_and_uses_db() {
        let (ctx, mut sess, _, aid) = setup_alliance_exec_ctx();
        sess.alliance_id = Some(99_999_999);
        assert!(handle_get_prime_time_info(&ctx, &sess, None).is_ok());
        assert!(handle_set_prime_hour(&ctx, &sess, &[PyRep::Integer(18)]).is_ok());
        let prime = handle_get_prime_time_info(&ctx, &sess, None).unwrap();
        assert_eq!(prime.dict_get("newPrimeHour"), Some(&PyRep::Integer(18)));
        assert!(ctx.db.with_snapshot(|s| read_alliance_sov_cfg(s, aid, 0).new_prime_hour == 18));

        // Character without an alliance in DB is rejected even if session.alliance_id is forged.
        sess.character_id = Some(99_888_777);
        assert_eq!(
            handle_get_prime_time_info(&ctx, &sess, None).unwrap_err().code,
            "NotInAlliance"
        );
    }

    fn seed_search_corp_ads_world() -> (ServerContext, i64, i64, i64, u64) {
        let ctx = ServerContext::new();
        let now = 1_750_000_000_u64;
        let corp_small = 98_610_001_i64; // 3 members, no alliance, FF=false, ISK 5%, LP 5%
        let corp_mid = 98_610_002_i64; // 10 members, in alliance, FF=true, ISK 10%, LP 15%
        let corp_large = 98_610_003_i64; // 25 members, no alliance, FF pending->true at now+1000, ISK 2%, LP 2%
        let alliance_id = 99_610_001_i64;

        ctx.db.with_mut_snapshot(|snap| {
            snap.fleet_and_social_ops.corp_recruitment_ads.clear();
            snap.corp_governance.clear();

            let mut small = CorporationRecord::new(corp_small, "Small Corp", "SML", 90_610_001);
            small.tax_rate = 0.05;
            small.loyalty_point_tax_rate = Some(0.05);
            small.members = (1..=3).map(|i| 90_610_000 + i).collect();
            snap.corporations.insert(corp_small, small);

            let mut mid = CorporationRecord::new(corp_mid, "Mid Alliance Corp", "MID", 90_620_001);
            mid.alliance_id = Some(alliance_id);
            mid.tax_rate = 0.10;
            mid.loyalty_point_tax_rate = Some(0.15);
            mid.members = (1..=10).map(|i| 90_620_000 + i).collect();
            snap.corporations.insert(corp_mid, mid);
            snap.corp_governance
                .entry(corp_mid)
                .or_default()
                .friendly_fire_legal = true;

            let mut large = CorporationRecord::new(corp_large, "Large Corp", "LRG", 90_630_001);
            large.tax_rate = 0.02;
            large.loyalty_point_tax_rate = Some(0.02);
            large.members = (1..=25).map(|i| 90_630_000 + i).collect();
            snap.corporations.insert(corp_large, large);
            snap.corp_governance
                .entry(corp_large)
                .or_default()
                .pending_friendly_fire = Some((true, now + 1_000));

            snap.fleet_and_social_ops.corp_recruitment_ads.extend([
                CorpRecruitmentAd {
                    ad_id: 101,
                    corp_id: corp_small,
                    title: "Small Explorers".into(),
                    description: "Highsec exploration".into(),
                    type_mask: 301_993_984,
                    recruiter_id: 90_610_001,
                    recruiters: vec![90_610_001],
                    created_unix: now - 3_600,
                    expiry_unix: now + 86_400 * 14,
                    days: 14,
                    lang_mask: 128,
                },
                CorpRecruitmentAd {
                    ad_id: 102,
                    corp_id: corp_mid,
                    title: "Mid Alliance PvP".into(),
                    description: "Alliance fleets".into(),
                    type_mask: 0x1000, // subset bit of 301_993_984 (0x1200_1000)
                    recruiter_id: 90_620_001,
                    recruiters: vec![90_620_001],
                    created_unix: now - 1_800,
                    expiry_unix: now + 86_400 * 7,
                    days: 7,
                    lang_mask: 128,
                },
                CorpRecruitmentAd {
                    ad_id: 103,
                    corp_id: corp_large,
                    title: "Large Industry".into(),
                    description: "Unlimited mining".into(),
                    type_mask: 301_993_984,
                    recruiter_id: 90_630_001,
                    recruiters: vec![90_630_001],
                    created_unix: 0,
                    expiry_unix: u64::MAX, // legacy sentinel expiry must not wrap FILETIME
                    days: 28,
                    lang_mask: 128,
                },
                CorpRecruitmentAd {
                    ad_id: 104,
                    corp_id: corp_small,
                    title: "Expired Ad".into(),
                    description: "Old listing".into(),
                    type_mask: 301_993_984,
                    recruiter_id: 90_610_001,
                    recruiters: vec![90_610_001],
                    created_unix: now - 86_400 * 30,
                    expiry_unix: now - 1,
                    days: 14,
                    lang_mask: 128,
                },
            ]);
        });
        (ctx, corp_small, corp_mid, corp_large, now)
    }

    fn v24_ad_ids_and_grades(rep: &PyRep) -> Vec<(i64, i64)> {
        let PyRep::List(items) = rep else {
            panic!("expected V24 List of (grade, KeyVal), got {rep:?}");
        };
        items
            .iter()
            .map(|item| {
                let PyRep::Tuple(pair) = item else {
                    panic!("expected (grade, advert) tuple, got {item:?}");
                };
                assert_eq!(pair.len(), 2);
                let grade = pair[0].as_i64().expect("integer grade");
                let ad_id = pair[1]
                    .dict_get("adID")
                    .and_then(PyRep::as_i64)
                    .expect("advert.adID");
                (ad_id, grade)
            })
            .collect()
    }

    fn rowset_ad_ids(rep: &PyRep) -> Vec<i64> {
        let PyRep::Rowset { rows, .. } = rep else {
            panic!("expected legacy Rowset, got {rep:?}");
        };
        rows.iter()
            .map(|row| row[0].as_i64().expect("row adID"))
            .collect()
    }

    #[test]
    fn search_corp_ads_accepts_live_v24_11_arg_payload_and_returns_graded_adverts() {
        let (ctx, corp_small, corp_mid, _, now) = seed_search_corp_ads_world();
        let kw = HashMap::new();
        // Exact live V24 client payload from #1729:
        // (typeMask, langMask, excludeAlliances, excludeFriendlyFire, spRestriction,
        //  minMembers, maxMembers, maxISKTaxRate, maxLPTaxRate, searchTimeMask, otherMask)
        let live_v24_args = [
            PyRep::Integer(301_993_984),
            PyRep::Integer(128),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::None,
            PyRep::Integer(0),
            PyRep::Integer(12_600),
            PyRep::Real(1.0),
            PyRep::Real(1.0),
            PyRep::Integer(16_128),
            PyRep::Integer(0),
        ];

        let rep = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &live_v24_args, &kw)
            .unwrap()
            .expect("live V24 SearchCorpAds payload must succeed");

        let pairs = v24_ad_ids_and_grades(&rep);
        assert_eq!(
            pairs.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![101, 102, 103],
            "active matching ads returned, expired ad 104 excluded"
        );
        // Full bitmask match (ad 101, 103) scores 100; partial typeMask match (ad 102) scores < 100.
        assert_eq!(pairs[0], (101, 100));
        assert!(pairs[1].1 > 0 && pairs[1].1 < 100);
        assert_eq!(pairs[2], (103, 100));

        // Verify all 15 V24 client-read attributes on KeyVal entries and non-wrapping FILETIME.
        let PyRep::List(items) = &rep else {
            unreachable!()
        };
        let now_ft = safe_unix_to_filetime(now);
        for item in items {
            let PyRep::Tuple(pair) = item else {
                unreachable!()
            };
            let adv = &pair[1];
            for required in [
                "adID",
                "corporationID",
                "allianceID",
                "channelID",
                "createDateTime",
                "expiryDateTime",
                "minSP",
                "memberCount",
                "title",
                "description",
                "typeMask",
                "langMask",
                "otherMask",
                "hourMask1",
                "recruiterID",
            ] {
                assert!(
                    adv.dict_get(required).is_some(),
                    "missing required V24 advert field '{required}'"
                );
            }
            let expiry_ft = adv
                .dict_get("expiryDateTime")
                .and_then(PyRep::as_i64)
                .unwrap();
            assert!(
                expiry_ft > now_ft,
                "active ad expiryDateTime ({expiry_ft}) must exceed now ({now_ft})"
            );
            let cid = adv.dict_get("corporationID").and_then(PyRep::as_i64).unwrap();
            if cid == corp_mid {
                assert_eq!(
                    adv.dict_get("allianceID").and_then(PyRep::as_i64),
                    Some(99_610_001)
                );
                assert_eq!(adv.dict_get("memberCount").and_then(PyRep::as_i64), Some(10));
            }
        }
    }

    #[test]
    fn search_corp_ads_v24_filters_alliance_friendly_fire_members_taxes_and_false_unset() {
        let (ctx, corp_small, _, _, now) = seed_search_corp_ads_world();
        let kw = HashMap::new();

        // excludeAlliances = true (and boolish Integer(1)) drops corp_mid (ad 102).
        for excl_alliance in [PyRep::Bool(true), PyRep::Integer(1)] {
            let args = [
                PyRep::Integer(0),
                PyRep::Integer(0),
                excl_alliance,
                PyRep::Bool(false),
                PyRep::None,
                PyRep::Integer(0),
                PyRep::Integer(12_600),
                PyRep::Real(1.0),
                PyRep::Real(1.0),
                PyRep::Integer(0),
                PyRep::Integer(0),
            ];
            let rep = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &args, &kw)
                .unwrap()
                .unwrap();
            assert_eq!(
                v24_ad_ids_and_grades(&rep)
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect::<Vec<_>>(),
                vec![101, 103]
            );
        }

        // excludeFriendlyFire = true drops corp_mid immediately, and also drops corp_large once
        // its pending_friendly_fire matures at now + 1000.
        let ff_args = [
            PyRep::Integer(0),
            PyRep::Integer(0),
            PyRep::Bool(false),
            PyRep::Bool(true),
            PyRep::None,
            PyRep::Integer(0),
            PyRep::Integer(12_600),
            PyRep::Real(1.0),
            PyRep::Real(1.0),
            PyRep::Integer(0),
            PyRep::Integer(0),
        ];
        let before_mature =
            handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &ff_args, &kw)
                .unwrap()
                .unwrap();
        assert_eq!(
            v24_ad_ids_and_grades(&before_mature)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![101, 103]
        );
        let after_mature = handle_corp_rec_queries(
            &ctx,
            corp_small,
            now + 1_000,
            "SearchCorpAds",
            &ff_args,
            &kw,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            v24_ad_ids_and_grades(&after_mature)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![101]
        );

        // minMembers = 5, maxMembers = 20 selects only corp_mid (10 members).
        let member_args = [
            PyRep::Integer(0),
            PyRep::Integer(0),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::None,
            PyRep::Integer(5),
            PyRep::Integer(20),
            PyRep::Real(1.0),
            PyRep::Real(1.0),
            PyRep::Integer(0),
            PyRep::Integer(0),
        ];
        let rep = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &member_args, &kw)
            .unwrap()
            .unwrap();
        assert_eq!(
            v24_ad_ids_and_grades(&rep)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![102]
        );

        // Bool(false) / None across optional V24 filters acts as unset / no filter.
        let unset_args = [
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::None,
            PyRep::None,
            PyRep::Bool(false),
            PyRep::Bool(false),
        ];
        let rep = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &unset_args, &kw)
            .unwrap()
            .unwrap();
        assert_eq!(
            v24_ad_ids_and_grades(&rep)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![101, 102, 103]
        );

        // maxISKTaxRate = 0.05 keeps small (5%) and large (2%), excludes mid (10%).
        let tax_args = [
            PyRep::Integer(0),
            PyRep::Integer(0),
            PyRep::Bool(false),
            PyRep::Bool(false),
            PyRep::None,
            PyRep::None,
            PyRep::None,
            PyRep::Real(0.05),
            PyRep::Real(1.0),
            PyRep::Integer(0),
            PyRep::Integer(0),
        ];
        let rep = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &tax_args, &kw)
            .unwrap()
            .unwrap();
        assert_eq!(
            v24_ad_ids_and_grades(&rep)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![101, 103]
        );

        // maxLPTaxRate = 0.04 keeps only large (2% LP tax).
        let lp_kw = HashMap::from([
            ("maxLPTaxRate".to_string(), PyRep::Real(0.04)),
            ("minMembers".to_string(), PyRep::Bool(false)),
        ]);
        let rep = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &[], &lp_kw)
            .unwrap()
            .unwrap();
        assert_eq!(
            v24_ad_ids_and_grades(&rep)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            vec![103]
        );
    }

    #[test]
    fn search_corp_ads_legacy_4_arg_supports_bool_false_and_numeric_bounds() {
        let (ctx, corp_small, _, _, now) = seed_search_corp_ads_world();
        let kw = HashMap::new();

        // Exact member window [5, 20] -> corp_mid (10 members) as legacy Rowset.
        let rep = handle_corp_rec_queries(
            &ctx,
            corp_small,
            now,
            "SearchCorpAds",
            &[
                PyRep::Integer(0),
                PyRep::Integer(0),
                PyRep::Integer(5),
                PyRep::Integer(20),
            ],
            &kw,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rowset_ad_ids(&rep), vec![102]);

        // minMembers = Bool(false) -> no lower bound, maxMembers = 20 -> small (3) & mid (10).
        let rep = handle_corp_rec_queries(
            &ctx,
            corp_small,
            now,
            "SearchCorpAds",
            &[
                PyRep::Integer(0),
                PyRep::Integer(0),
                PyRep::Bool(false),
                PyRep::Integer(20),
            ],
            &kw,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rowset_ad_ids(&rep), vec![101, 102]);

        // minMembers = 5, maxMembers = Bool(false) -> mid (10) & large (25).
        let rep = handle_corp_rec_queries(
            &ctx,
            corp_small,
            now,
            "SearchCorpAds",
            &[
                PyRep::Integer(0),
                PyRep::Integer(0),
                PyRep::Integer(5),
                PyRep::Bool(false),
            ],
            &kw,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rowset_ad_ids(&rep), vec![102, 103]);

        // Both Bool(false) -> all 3 active ads.
        let rep = handle_corp_rec_queries(
            &ctx,
            corp_small,
            now,
            "SearchCorpAds",
            &[
                PyRep::Integer(0),
                PyRep::Integer(0),
                PyRep::Bool(false),
                PyRep::Bool(false),
            ],
            &kw,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rowset_ad_ids(&rep), vec![101, 102, 103]);
    }

    #[test]
    fn search_corp_ads_rejects_malformed_types_and_bounds_in_v24_and_legacy_shapes() {
        let (ctx, corp_small, _, _, now) = seed_search_corp_ads_world();
        let kw = HashMap::new();

        let base_v24 = || {
            vec![
                PyRep::Integer(301_993_984),
                PyRep::Integer(128),
                PyRep::Bool(false),
                PyRep::Bool(false),
                PyRep::None,
                PyRep::Integer(0),
                PyRep::Integer(12_600),
                PyRep::Real(1.0),
                PyRep::Real(1.0),
                PyRep::Integer(16_128),
                PyRep::Integer(0),
            ]
        };

        // Invalid types on integer/mask slots (0, 1, 4, 5, 6, 9, 10)
        for idx in [0usize, 1, 4, 5, 6, 9, 10] {
            for bad in [
                PyRep::String("garbage".into()),
                PyRep::List(vec![]),
                PyRep::Dict(vec![]),
                PyRep::Bool(true),
                PyRep::Integer(-1),
            ] {
                let mut args = base_v24();
                args[idx] = bad.clone();
                let err = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &args, &kw)
                    .unwrap()
                    .unwrap_err();
                assert_eq!(
                    err.code, "InvalidArgument",
                    "V24 arg[{idx}] with {bad:?} must reject"
                );
            }
        }

        // Invalid types on boolish slots (2 = excludeAlliances, 3 = excludeFriendlyFire)
        for idx in [2usize, 3] {
            for bad in [
                PyRep::String("yes".into()),
                PyRep::List(vec![]),
                PyRep::Dict(vec![]),
                PyRep::Integer(2),
                PyRep::Integer(-1),
            ] {
                let mut args = base_v24();
                args[idx] = bad.clone();
                let err = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &args, &kw)
                    .unwrap()
                    .unwrap_err();
                assert_eq!(
                    err.code, "InvalidArgument",
                    "V24 bool arg[{idx}] with {bad:?} must reject"
                );
            }
        }

        // Invalid types / non-finite / negative values on tax rate slots (7, 8)
        for idx in [7usize, 8] {
            for bad in [
                PyRep::Real(f64::NAN),
                PyRep::Real(f64::INFINITY),
                PyRep::Real(-0.01),
                PyRep::String("0.5".into()),
                PyRep::Bool(true),
            ] {
                let mut args = base_v24();
                args[idx] = bad.clone();
                let err = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &args, &kw)
                    .unwrap()
                    .unwrap_err();
                assert_eq!(
                    err.code, "InvalidArgument",
                    "V24 float arg[{idx}] with {bad:?} must reject"
                );
            }
        }

        // Legacy 4-arg invalid types for minMembers (arg[2]) and maxMembers (arg[3])
        for (idx, bad) in [
            (2usize, PyRep::String("five".into())),
            (2, PyRep::List(vec![])),
            (2, PyRep::Dict(vec![])),
            (2, PyRep::Bool(true)),
            (2, PyRep::Integer(-5)),
            (3, PyRep::String("twenty".into())),
            (3, PyRep::Dict(vec![])),
            (3, PyRep::Bool(true)),
            (3, PyRep::Integer(-1)),
        ] {
            let mut args = vec![
                PyRep::Integer(0),
                PyRep::Integer(0),
                PyRep::Integer(0),
                PyRep::Integer(100),
            ];
            args[idx] = bad.clone();
            let err = handle_corp_rec_queries(&ctx, corp_small, now, "SearchCorpAds", &args, &kw)
                .unwrap()
                .unwrap_err();
            assert_eq!(
                err.code, "InvalidArgument",
                "legacy arg[{idx}] with {bad:?} must reject"
            );
        }
    }
}
