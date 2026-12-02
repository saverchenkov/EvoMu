//! Shared types and default data for Quasar Payment, PLEX Vault, and NES Store.

use crate::quasar_gateway::{
    require_admin_role, NoticeScope, PublicGatewayRouter, STATUS_BAD_REQUEST, STATUS_FORBIDDEN,
    STATUS_INTERNAL_ERROR, STATUS_NOT_FOUND,
};
use eve_db::{WorldRepository, WorldStateSnapshot};
use eve_proto::pb;
use eve_proto::quasar::{
    DynamicQuasarMessage, DynamicValue, GoogleAny, GoogleTimestamp, TYPE_GOOGLEAPIS_PREFIX,
};
use std::sync::{Arc, RwLock};

/// Virtual store products (e.g., Omega license or weekly SP) carry `type_id == 0` instead of an SDE item type.
pub const VIRTUAL_PRODUCT_TYPE_ID: u32 = 0;

fn try_encode_plex_balance_changed_notice(
    tx_id: u64,
    amount: i64,
    balance_after: i64,
    now_unix: u64,
) -> Result<GoogleAny, pb::PbError> {
    // V24.01 `eve_public.plex.vault.transaction.Attributes` (`#893`):
    //   field 1 (`timestamp`): `google.protobuf.Timestamp`
    //   field 2 (`amount_transferred`): `eve_public.plex.Currency` (field 1: `total_in_cents`, sint64 zigzag)
    //   field 3 (`resulting_balance`): `eve_public.plex.Currency` (field 1: `total_in_cents`, sint64 zigzag)
    pb::message("eve_public.plex.vault.api.BalanceChangedNotice")
        .set("identifier.sequential", tx_id as i64)
        .set(
            "attributes.timestamp",
            GoogleTimestamp::from_unix(now_unix as i64, 0),
        )
        .set("attributes.amount_transferred.total_in_cents", amount * 100)
        .set(
            "attributes.resulting_balance.total_in_cents",
            balance_after * 100,
        )
        .to_any()
}

#[cfg(test)]
pub(crate) fn encode_plex_balance_changed_notice(
    _user_id: u64,
    tx_id: u64,
    amount: i64,
    balance_after: i64,
    _description: &str,
    now_unix: u64,
) -> GoogleAny {
    try_encode_plex_balance_changed_notice(tx_id, amount, balance_after, now_unix).unwrap_or_else(
        |e| {
            tracing::warn!("failed to encode BalanceChangedNotice: {e}");
            GoogleAny::default()
        },
    )
}

pub(crate) fn notice_user_scope(user_id: u64, context: &str) -> Option<NoticeScope> {
    match i32::try_from(user_id) {
        Ok(uid) if uid > 0 => Some(NoticeScope::User(uid)),
        _ => {
            tracing::warn!(
                user_id,
                context,
                "cannot target Quasar user notice outside positive i32 range"
            );
            None
        }
    }
}

pub(crate) fn queue_plex_balance_changed_notice(
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    user_id: u64,
    tx_id: u64,
    amount: i64,
    balance_after: i64,
    _description: &str,
    now_unix: u64,
) {
    let Some(scope) = notice_user_scope(user_id, "BalanceChangedNotice") else {
        return;
    };
    match try_encode_plex_balance_changed_notice(tx_id, amount, balance_after, now_unix) {
        Ok(any) => crate::quasar_gateway::queue_notice(queued_notices, scope, any, now_unix),
        Err(e) => tracing::warn!("failed to encode BalanceChangedNotice for user {user_id}: {e}"),
    }
}

pub fn emit_balance_changed_notice(
    router_notices: &RwLock<Vec<(NoticeScope, GoogleAny)>>,
    user_id: u64,
    tx_id: u64,
    amount: i64,
    balance_after: i64,
    _description: &str,
    now_unix: u64,
) {
    let Some(scope) = notice_user_scope(user_id, "BalanceChangedNotice") else {
        return;
    };
    match try_encode_plex_balance_changed_notice(tx_id, amount, balance_after, now_unix) {
        Ok(notice) => router_notices
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((scope, notice)),
        Err(e) => tracing::warn!("failed to encode BalanceChangedNotice for user {user_id}: {e}"),
    }
}

/// Encodes and immediately publishes `eve_public.plex.vault.api.BalanceChangedNotice` to
/// connected Quasar subscribers for `user_id` (`NoticeScope::User`).
pub fn publish_plex_balance_changed_notice(
    gateway: &PublicGatewayRouter,
    user_id: u64,
    tx_id: u64,
    amount: i64,
    balance_after: i64,
    now_unix: u64,
) {
    let Some(scope) = notice_user_scope(user_id, "BalanceChangedNotice") else {
        return;
    };
    match try_encode_plex_balance_changed_notice(tx_id, amount, balance_after, now_unix) {
        Ok(notice) => {
            let _ = gateway.publish_notice_isolated(
                scope,
                "quasar_payment_store.plex_balance_changed_notice",
                notice,
                now_unix,
            );
        }
        Err(e) => tracing::warn!("failed to encode BalanceChangedNotice for user {user_id}: {e}"),
    }
}

/// Atomically deducts `quantity` PLEX from `char_id`'s PLEX Vault and appends a `plex_tx_logs`
/// entry, returning `(user_id, tx_id, -quantity, balance_after)` on success or `None` on
/// non-positive quantity or insufficient vault balance.
pub(crate) fn deduct_plex_vault_and_log(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    quantity: i64,
    description: &str,
    now_unix: u64,
) -> Option<(u64, u64, i64, i64)> {
    if quantity <= 0 {
        return None;
    }
    let rem_plex = snap.adjust_plex_vault(char_id, -quantity)?;
    snap.next_entity_id += 1;
    let tx_id = snap.next_entity_id as u64;
    let user_id = snap
        .characters
        .get(&char_id)
        .map(|c| c.user_id)
        .unwrap_or(char_id as u64);
    record_plex_transaction(snap, tx_id, user_id, -quantity, rem_plex, description, now_unix);
    Some((user_id, tx_id, -quantity, rem_plex))
}

pub fn cancel_user_payment_schedule(
    db: &WorldRepository,
    router_notices: &RwLock<Vec<(NoticeScope, GoogleAny)>>,
    uid: u64,
    sched_id: u64,
) -> bool {
    let removed_type = db.with_mut_snapshot(|snap| {
        let scheds = &mut snap.quasar_commerce.payment_schedules;
        let stype = scheds
            .iter()
            .find(|s| s.id == sched_id && s.user_id == uid)
            .map(|s| s.schedule_type);
        if stype.is_some() {
            scheds.retain(|s| !(s.id == sched_id && s.user_id == uid));
        }
        stype
    });

    if let Some(sched_type) = removed_type {
        if let Some(scope) = notice_user_scope(uid, "CancelledNotice") {
            match pb::message("eve_public.payment.schedule.api.CancelledNotice")
                .set("schedule.sequential", sched_id)
                .set("type", sched_type)
                .to_any()
            {
                Ok(notice) => router_notices
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((scope, notice)),
                Err(e) => tracing::warn!("failed to encode schedule CancelledNotice: {e}"),
            }
        }
    }
    removed_type.is_some()
}

pub fn process_due_payment_schedules(
    db: &WorldRepository,
    router_notices: &RwLock<Vec<(NoticeScope, GoogleAny)>>,
    now_unix: u64,
) {
    let has_due = db.with_snapshot(|snap| {
        snap.quasar_commerce
            .payment_schedules
            .iter()
            .any(|s| s.next_payment_unix > 0 && s.next_payment_unix <= now_unix)
    });
    if !has_due {
        return;
    }
    let failed_scheds: Vec<(u64, u64, u32)> = db.with_mut_snapshot(|snap| {
        if !snap
            .quasar_commerce
            .payment_schedules
            .iter()
            .any(|s| s.next_payment_unix > 0 && s.next_payment_unix <= now_unix)
        {
            return Vec::new();
        }
        let catalog = read_store_catalog(snap);
        let tokens = snap.quasar_commerce.payment_tokens.clone();
        let next_entity_id = &mut snap.next_entity_id;
        let commerce = &mut *snap.quasar_commerce;
        let scheds = &mut commerce.payment_schedules;
        let receipts = &mut commerce.payment_receipts;
        let mut omega_renewals: Vec<(u64, u64)> = Vec::new();
        let mut failed = Vec::new();
        scheds.retain_mut(|s| {
            if s.next_payment_unix == 0 || s.next_payment_unix > now_unix {
                return true;
            }
            if tokens.iter().any(|t| t.user_id == s.user_id && t.is_quick_pay && !t.consumed) {
                let interval_secs = u64::from(s.interval_days.max(1)) * 86_400;
                s.next_payment_unix = now_unix + interval_secs;
                let numeric_offer_id = s
                    .offer_id
                    .strip_prefix("VEVC-")
                    .unwrap_or(&s.offer_id)
                    .parse::<u32>()
                    .ok();
                let offer = numeric_offer_id
                    .and_then(|oid| catalog.offers.iter().find(|o| o.id == oid));
                let amount_in_cents = offer.and_then(|o| o.price_cents).unwrap_or(0);
                let currency = offer
                    .and_then(|o| o.currency.clone())
                    .unwrap_or_else(|| "USD".to_string());
                *next_entity_id += 1;
                let rid = *next_entity_id as u64;
                receipts.push(PaymentReceiptRecord {
                    receipt_id: rid,
                    user_id: s.user_id,
                    offer_id: s.offer_id.clone(),
                    amount_in_cents,
                    currency,
                    timestamp_unix: now_unix,
                });
                if s.schedule_type == 1 {
                    omega_renewals.push((s.user_id, interval_secs));
                }
                true
            } else {
                failed.push((s.user_id, s.id, s.schedule_type));
                false
            }
        });
        for (uid, interval_secs) in omega_renewals {
            let _ = crate::services::quasar_auth_user::try_activate_user_omega_license_in_snapshot(
                snap,
                uid,
                interval_secs,
                now_unix,
            );
        }
        failed
    });

    if !failed_scheds.is_empty() {
        for (uid, sched_id, sched_type) in failed_scheds {
            let notice_bytes = match pb::message("eve_public.payment.schedule.api.CancelledNotice")
                .set("schedule.sequential", sched_id)
                .set("type", sched_type)
                .encode()
            {
                Ok(bytes) => bytes,
                Err(e) => {
                    tracing::warn!("failed to encode schedule CancelledNotice for {sched_id}: {e}");
                    continue;
                }
            };
            let Some(scope) = notice_user_scope(uid, "PaymentFailedNotice/CancelledNotice") else {
                continue;
            };
            router_notices
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .push((
                    scope.clone(),
                    GoogleAny {
                        type_url: format!(
                            "{TYPE_GOOGLEAPIS_PREFIX}eve_public.payment.schedule.api.PaymentFailedNotice"
                        ),
                        value: notice_bytes.clone(),
                    },
                ));
            router_notices
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .push((
                    scope.clone(),
                    GoogleAny {
                        type_url: format!(
                            "{TYPE_GOOGLEAPIS_PREFIX}eve_public.payment.schedule.api.CancelledNotice"
                        ),
                        value: notice_bytes,
                    },
                ));
        }
    }
}

pub fn upsert_user_payment_schedule_in_snapshot(
    snap: &mut eve_db::WorldStateSnapshot,
    uid: u64,
    schedule_type: u32,
    next_payment_unix: u64,
    offer_id: &str,
    interval_days: u32,
    now_unix: u64,
) -> u64 {
    let existing_id = snap
        .quasar_commerce
        .payment_schedules
        .iter_mut()
        .find(|s| s.user_id == uid && s.schedule_type == schedule_type)
        .map(|existing| {
            existing.next_payment_unix = next_payment_unix;
            existing.offer_id = offer_id.to_string();
            existing.interval_days = interval_days;
            existing.id
        });
    if let Some(id) = existing_id {
        id
    } else {
        snap.next_entity_id += 1;
        let id = snap.next_entity_id as u64;
        snap.quasar_commerce
            .payment_schedules
            .push(PaymentScheduleRecord {
                id,
                user_id: uid,
                schedule_type,
                next_payment_unix,
                offer_id: offer_id.to_string(),
                interval_days,
                created_unix: now_unix,
            });
        id
    }
}

pub fn publish_schedule_set_notice(
    pending_notices: &RwLock<Vec<(NoticeScope, GoogleAny)>>,
    user_id: u64,
    sched_id: u64,
    schedule_type: u32,
) {
    let Some(scope) = notice_user_scope(user_id, "SetNotice") else {
        return;
    };
    match pb::message("eve_public.payment.schedule.api.SetNotice")
        .set("schedule.sequential", sched_id)
        .set("type", schedule_type)
        .to_any()
    {
        Ok(notice) => pending_notices
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((scope, notice)),
        Err(e) => tracing::warn!("failed to encode schedule SetNotice: {e}"),
    }
}

/// Extracts `eve_public.Page` `(size, offset)` from nested field `field_num`, falling back to
/// `(default_size, 0)` when omitted or invalid.
pub(crate) fn parse_page_request(
    dyn_msg: &DynamicQuasarMessage,
    field_num: u32,
    default_size: usize,
) -> (usize, usize) {
    match dyn_msg.get(field_num) {
        Some(DynamicValue::Message(page)) => {
            let sz = page
                .get(1)
                .and_then(|v| match v {
                    DynamicValue::Uint32(u) if *u > 0 => Some(*u as usize),
                    DynamicValue::Int32(i) if *i > 0 => Some(*i as usize),
                    DynamicValue::Uint64(u) if *u > 0 => Some(*u as usize),
                    _ => None,
                })
                .unwrap_or(default_size);
            let off = page
                .get(2)
                .and_then(|v| match v {
                    DynamicValue::String(s) => s.parse::<usize>().ok(),
                    _ => None,
                })
                .unwrap_or(0);
            (sz, off)
        }
        _ => (default_size, 0),
    }
}

/// Returns `(page_slice, next_page_token)` for `items` starting at `offset` with max `page_size`.
pub(crate) fn paginate_slice<T>(
    items: &[T],
    offset: usize,
    page_size: usize,
) -> (&[T], Option<String>) {
    let end = offset.saturating_add(page_size).min(items.len());
    let slice = if offset < items.len() {
        &items[offset..end]
    } else {
        &[]
    };
    let next_tok = (end < items.len()).then(|| end.to_string());
    (slice, next_tok)
}

/// Parses an `eve_public.store.Catalog` enum field (0 when omitted or invalid).
pub(crate) fn parse_catalog_field(dyn_msg: &DynamicQuasarMessage, field_num: u32) -> u32 {
    match dyn_msg.get(field_num) {
        Some(DynamicValue::Enum(v)) if *v >= 0 => *v as u32,
        Some(DynamicValue::Int32(v)) if *v >= 0 => *v as u32,
        Some(DynamicValue::Int64(v)) if *v >= 0 => *v as u32,
        Some(DynamicValue::Uint32(v)) => *v,
        Some(DynamicValue::Uint64(v)) => *v as u32,
        _ => 0,
    }
}

/// Matches an offer against `eve_public.store.Catalog` (`0=UNSPECIFIED`, `1=NES`, `2=REAL_MONEY`).
pub(crate) fn offer_matches_catalog(offer: &StoreOffer, catalog: u32) -> bool {
    match catalog {
        0 => true,
        1 => offer.price_plex > 0 || offer.price_cents.is_none(),
        2 => matches!(offer.price_cents, Some(c) if c > 0),
        _ => false,
    }
}

/// Explicit Omega license duration (in seconds per unit) carried on a `StoreProduct`,
/// returning `None` for non-Omega, unconfigured, or physical inventory products (`type_id > 0`).
pub fn omega_license_duration_secs_for_product(product: &StoreProduct) -> Option<u64> {
    if product.type_id != VIRTUAL_PRODUCT_TYPE_ID {
        return None;
    }
    match product.entitlement {
        StoreProductEntitlement::OmegaLicense { duration_secs } if duration_secs > 0 => {
            Some(duration_secs)
        }
        _ => None,
    }
}

pub fn is_omega_license_product(product: &StoreProduct) -> bool {
    omega_license_duration_secs_for_product(product).is_some()
}

/// Explicit weekly free SP grant configured on a virtual `StoreProduct` (`type_id == 0`).
pub fn weekly_free_sp_amount_for_product(product: &StoreProduct) -> Option<u32> {
    if product.type_id != VIRTUAL_PRODUCT_TYPE_ID {
        return None;
    }
    match product.entitlement {
        StoreProductEntitlement::WeeklyFreeSkillPoints { sp_amount } if sp_amount > 0 => {
            Some(sp_amount)
        }
        _ => None,
    }
}

pub fn is_omega_weekly_sp_offer(
    offer: &StoreOffer,
    catalog: &StoreCatalog,
    _offer_tags: &[String],
) -> bool {
    if offer.price_plex != 0 || offer.price_cents.is_some_and(|c| c > 0) {
        return false;
    }
    offer.product_ids.iter().any(|pid| {
        catalog
            .products
            .iter()
            .find(|p| p.id == *pid)
            .and_then(weekly_free_sp_amount_for_product)
            .is_some()
    })
}

/// Returns whether a store catalog offer is eligible for FastCheckout advertising and billing.
///
/// Weekly Omega Free SP claim offers belong exclusively to `storeManager`, and unpriced,
/// zero-price, or negative-price catalog offers cannot be billed in FastCheckout.
pub fn is_fast_checkout_catalog_offer(
    offer: &StoreOffer,
    catalog: &StoreCatalog,
    offer_tags: &[String],
) -> bool {
    if is_omega_weekly_sp_offer(offer, catalog, offer_tags) {
        return false;
    }
    offer.price_plex > 0
        || (offer.price_plex == 0 && offer.price_cents.is_some_and(|c| c > 0))
}

pub fn resolve_omega_weekly_free_sp_grant(
    snap: &WorldStateSnapshot,
    offer_id: i64,
) -> Option<i64> {
    let catalog = read_store_catalog(snap);
    let offer = catalog.offers.iter().find(|o| i64::from(o.id) == offer_id)?;
    let offer_tags = read_store_offer_tags(snap);
    let tags = offer_tags.get(&offer.id).map(Vec::as_slice).unwrap_or(&[]);
    if !is_omega_weekly_sp_offer(offer, &catalog, tags) {
        return None;
    }
    let sp_from_products: i64 = offer
        .product_ids
        .iter()
        .filter_map(|pid| catalog.products.iter().find(|p| p.id == *pid))
        .filter_map(|p| {
            weekly_free_sp_amount_for_product(p)
                .map(|sp| i64::from(sp).saturating_mul(i64::from(offer.product_link_multiplier(p.id))))
        })
        .fold(0_i64, i64::saturating_add);
    (sp_from_products > 0).then_some(sp_from_products)
}

pub fn is_omega_store_offer(
    offer: &StoreOffer,
    catalog: &StoreCatalog,
    offer_tags: &[String],
) -> bool {
    !is_omega_weekly_sp_offer(offer, catalog, offer_tags)
        && offer.product_ids.iter().any(|pid| {
            catalog
                .products
                .iter()
                .find(|p| p.id == *pid)
                .is_some_and(is_omega_license_product)
        })
}

pub fn compute_omega_license_duration_secs(
    offer: &StoreOffer,
    catalog: &StoreCatalog,
    offer_tags: &[String],
    purchase_qty: u32,
) -> Option<u64> {
    if is_omega_weekly_sp_offer(offer, catalog, offer_tags) {
        return None;
    }
    let base_secs: u64 = offer
        .product_ids
        .iter()
        .filter_map(|pid| catalog.products.iter().find(|p| p.id == *pid))
        .filter_map(|p| {
            omega_license_duration_secs_for_product(p)
                .map(|secs| secs.saturating_mul(u64::from(offer.product_link_multiplier(p.id))))
        })
        .fold(0_u64, u64::saturating_add);
    if base_secs == 0 {
        return None;
    }
    Some(base_secs.saturating_mul(u64::from(purchase_qty.max(1))))
}

pub(crate) fn find_targeted_offer_record_for_user<'a>(
    snap: &'a WorldStateSnapshot,
    offer: &StoreOffer,
    uid: u64,
) -> Option<&'a eve_db::TargetedOfferAdminRecord> {
    let id_str = offer.id.to_string();
    let direct_key = format!("{uid}:{id_str}");
    snap.quasar_commerce
        .targeted_offers
        .get(&direct_key)
        .or_else(|| {
            snap.quasar_commerce.targeted_offers.values().find(|r| {
                let stripped = r
                    .catalogue_entry_name
                    .strip_prefix("VEVC-")
                    .or_else(|| r.catalogue_entry_name.strip_prefix("vevc-"))
                    .unwrap_or(&r.catalogue_entry_name);
                r.user_id == uid
                    && (stripped == id_str || r.catalogue_entry_name == offer.name)
            })
        })
}

pub fn is_user_eligible_for_targeted_offer(
    snap: &WorldStateSnapshot,
    offer: &StoreOffer,
    uid: u64,
    now_unix: u64,
) -> bool {
    if !offer.targeted {
        return true;
    }
    if uid == 0 {
        return false;
    }
    let Some(rec) = find_targeted_offer_record_for_user(snap, offer, uid) else {
        return false;
    };
    rec.promoted
        && !rec.retracted
        && (rec.earliest_reissue_unix <= 0 || now_unix >= rec.earliest_reissue_unix as u64)
}

pub fn is_user_eligible_for_target_audience_offer(
    snap: &WorldStateSnapshot,
    offer: &StoreOffer,
    uid: u64,
    now_unix: u64,
) -> bool {
    if uid == 0 {
        return false;
    }
    if offer.targeted {
        return is_user_eligible_for_targeted_offer(snap, offer, uid, now_unix);
    }
    find_targeted_offer_record_for_user(snap, offer, uid).is_some_and(|rec| {
        rec.promoted
            && !rec.retracted
            && (rec.earliest_reissue_unix <= 0 || now_unix >= rec.earliest_reissue_unix as u64)
    })
}

pub fn encode_eligible_targeted_offer_list_response(
    snap: &WorldStateSnapshot,
    uid: u64,
    dyn_msg: &DynamicQuasarMessage,
    now_unix: u64,
) -> Result<Vec<u8>, (u32, String)> {
    let uid_i32 = i32::try_from(uid).map_err(|_| {
        (
            STATUS_BAD_REQUEST,
            format!("User ID {uid} overflows 32-bit Quasar identifier"),
        )
    })?;
    let cat = read_store_catalog(snap);
    let eligible: Vec<StoreOffer> = cat
        .offers
        .into_iter()
        .filter(|o| is_user_eligible_for_target_audience_offer(snap, o, uid, now_unix))
        .collect();
    let (page_size, offset) = parse_page_request(dyn_msg, 1, 50);
    let (slice, next_tok) = paginate_slice(&eligible, offset, page_size);
    let mut out = pb::message("eve_public.store.targetaudience.offer.api.ListResponse");
    for off in slice {
        out = out.add_with("offer_ids", |entry| {
            entry
                .set("user_id.sequential", uid_i32)
                .set("catalogue_entry.name", off.id.to_string())
        });
    }
    if let Some(tok) = next_tok {
        out = out.set("next_page.token", tok);
    }
    out.encode()
        .map_err(|e| (STATUS_INTERNAL_ERROR, format!("Failed to encode targetaudience ListResponse: {e}")))
}

pub fn encode_targeted_offer_list_response(
    offers: &[StoreOffer],
    uid: u64,
    dyn_msg: &DynamicQuasarMessage,
) -> Result<Vec<u8>, (u32, String)> {
    let uid_i32 = i32::try_from(uid).map_err(|_| {
        (
            STATUS_BAD_REQUEST,
            format!("User ID {uid} overflows 32-bit Quasar identifier"),
        )
    })?;
    let (page_size, offset) = parse_page_request(dyn_msg, 1, 50);
    let targeted: Vec<&StoreOffer> = offers.iter().filter(|o| o.targeted).collect();
    let (slice, next_tok) = paginate_slice(&targeted, offset, page_size);
    let mut out = pb::message("eve_public.store.targetaudience.offer.api.ListResponse");
    for off in slice {
        out = out.add_with("offer_ids", |entry| {
            entry
                .set("user_id.sequential", uid_i32)
                .set("catalogue_entry.name", off.id.to_string())
        });
    }
    if let Some(tok) = next_tok {
        out = out.set("next_page.token", tok);
    }
    out.encode()
        .map_err(|e| (STATUS_INTERNAL_ERROR, format!("Failed to encode targetaudience ListResponse: {e}")))
}

pub fn publish_quick_pay_added_notice(
    pending_notices: &RwLock<Vec<(NoticeScope, GoogleAny)>>,
    user_id: u64,
    token_id: u32,
) {
    let Some(scope) = notice_user_scope(user_id, "QuickPayAddedNotice") else {
        return;
    };
    match pb::message("eve_public.payment.token.api.QuickPayAddedNotice")
        .set("token.sequential", token_id)
        .to_any()
    {
        Ok(notice) => pending_notices
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((scope, notice)),
        Err(e) => tracing::warn!("failed to encode QuickPayAddedNotice: {e}"),
    }
}

pub fn add_user_quick_pay_token(
    db: &WorldRepository,
    pending_notices: &RwLock<Vec<(NoticeScope, GoogleAny)>>,
    uid: u64,
    token: PaymentTokenRecord,
) {
    db.with_mut_snapshot(|snap| {
        let tokens = &mut snap.quasar_commerce.payment_tokens;
        tokens.retain(|t| !(t.id == token.id && t.user_id == uid));
        tokens.push(token.clone());
    });
    if token.is_quick_pay {
        publish_quick_pay_added_notice(pending_notices, uid, token.id);
    }
}

pub fn register_user_payment_token(
    ctx: &crate::router::ServerContext,
    uid: u64,
    token: PaymentTokenRecord,
) {
    let token_id = token.id;
    let is_qp = token.is_quick_pay;
    ctx.db.with_mut_snapshot(|snap| {
        let tokens = &mut snap.quasar_commerce.payment_tokens;
        tokens.retain(|t| !(t.id == token_id && t.user_id == uid));
        tokens.push(token);
    });
    if is_qp {
        let Some(scope) = notice_user_scope(uid, "QuickPayAddedNotice") else {
            return;
        };
        match pb::message("eve_public.payment.token.api.QuickPayAddedNotice")
            .set("token.sequential", token_id)
            .to_any()
        {
            Ok(notice) => {
                let _ = ctx
                    .quasar_gateway
                    .publish_notice(scope, notice, ctx.now_unix());
            }
            Err(e) => tracing::warn!("failed to encode QuickPayAddedNotice: {e}"),
        }
    }
}

pub use eve_db::{
    PaymentReceiptRecord, PaymentScheduleRecord, PaymentTokenRecord, PlexTransactionRecord,
    StoreCatalog, StoreCategory, StoreOffer, StoreProduct, StoreProductEntitlement,
};

pub fn get_plex_transactions(snap: &eve_db::WorldStateSnapshot) -> Vec<PlexTransactionRecord> {
    snap.quasar_commerce.plex_tx_logs.clone()
}

pub fn record_plex_transaction(
    snap: &mut eve_db::WorldStateSnapshot,
    tx_id: u64,
    user_id: u64,
    amount: i64,
    balance_after: i64,
    description: &str,
    now_unix: u64,
) {
    let logs = &mut snap.quasar_commerce.plex_tx_logs;
    if logs.len() >= 1000 {
        logs.remove(0);
    }
    logs.push(PlexTransactionRecord {
        id: tx_id,
        user_id,
        amount,
        balance_after,
        timestamp_unix: now_unix,
        description: description.to_string(),
    });
}

pub fn save_store_catalog(snap: &mut eve_db::WorldStateSnapshot, catalog: &StoreCatalog) {
    snap.quasar_commerce.nes_store_catalog = Some(catalog.clone());
}

fn ensure_offer_tag(
    tags_map: &mut std::collections::HashMap<u32, Vec<String>>,
    offer_id: u32,
    tag: &str,
) {
    let entry = tags_map.entry(offer_id).or_default();
    if !entry.iter().any(|existing| existing.eq_ignore_ascii_case(tag)) {
        entry.push(tag.to_string());
    }
}

fn ensure_default_store_offer_metadata(
    snap: &mut eve_db::WorldStateSnapshot,
    cat: &mut StoreCatalog,
) {
    if !cat.products.iter().any(|p| p.id == 105) {
        cat.products.push(StoreProduct {
            id: 105,
            name: "15,000 Free Skill Points".into(),
            description: "Omega weekly 15,000 free Skill Points".into(),
            type_id: 0,
            quantity: 15_000,
            entitlement: StoreProductEntitlement::WeeklyFreeSkillPoints { sp_amount: 15_000 },
        });
    } else if cat
        .offers
        .iter()
        .any(|o| o.id == 1005 && o.product_ids.contains(&105))
    {
        // Legacy DB upgrade: migrate pre-entitlement default seed product 105 using its own quantity.
        if let Some(prod_105) = cat.products.iter_mut().find(|p| p.id == 105) {
            if prod_105.type_id == VIRTUAL_PRODUCT_TYPE_ID
                && prod_105.quantity > 0
                && matches!(prod_105.entitlement, StoreProductEntitlement::None)
            {
                prod_105.entitlement = StoreProductEntitlement::WeeklyFreeSkillPoints {
                    sp_amount: prod_105.quantity,
                };
            }
        }
    }
    if !cat.offers.iter().any(|o| o.id == 1005) {
        cat.offers.push(StoreOffer {
            id: 1005,
            name: "Omega Weekly 15,000 Free SP".into(),
            description: "Claim 15,000 free Skill Points once per week with active Omega".into(),
            category_id: 3,
            price_plex: 0,
            product_ids: vec![105],
            product_quantities: Default::default(),
            targeted: false,
            price_cents: None,
            currency: None,
        });
    }
    ensure_offer_tag(
        &mut snap.quasar_commerce.nes_store_offer_tags,
        1005,
        "omega-weekly-free-sp",
    );

    if let Some(omega_offer) = cat.offers.iter_mut().find(|o| o.id == 1001) {
        if omega_offer.price_cents.is_none() {
            omega_offer.price_cents = Some(1_999);
        }
        if omega_offer
            .currency
            .as_deref()
            .is_none_or(|c| c.trim().is_empty())
        {
            omega_offer.currency = Some("USD".into());
        }
        if omega_offer.product_ids.is_empty() {
            omega_offer.product_ids = vec![101];
        }
        if omega_offer.product_ids.contains(&101) {
            if let Some(prod_101) = cat.products.iter_mut().find(|p| p.id == 101) {
                if prod_101.type_id == VIRTUAL_PRODUCT_TYPE_ID
                    && prod_101.quantity > 0
                    && matches!(prod_101.entitlement, StoreProductEntitlement::None)
                {
                    prod_101.entitlement = StoreProductEntitlement::OmegaLicense {
                        duration_secs: u64::from(prod_101.quantity).saturating_mul(30 * 86_400),
                    };
                }
            } else {
                cat.products.push(StoreProduct {
                    id: 101,
                    name: "30 Days Omega Clone State".into(),
                    description: "30 Days Omega clone subscription".into(),
                    type_id: 0,
                    quantity: 1,
                    entitlement: StoreProductEntitlement::OmegaLicense {
                        duration_secs: 30 * 86_400,
                    },
                });
            }
        }
        for tag in ["UpsellStarterPack", "omega"] {
            ensure_offer_tag(&mut snap.quasar_commerce.nes_store_offer_tags, 1001, tag);
        }
    }
}

pub fn ensure_store_catalog_seeded(
    snap: &mut eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
) {
    if let Some(mut cat) = snap.quasar_commerce.nes_store_catalog.take() {
        ensure_default_store_offer_metadata(snap, &mut cat);
        snap.quasar_commerce.nes_store_catalog = Some(cat);
        return;
    }
    let type_name = |tid: u32, fallback: &str| {
        sde.types
            .get(&tid)
            .map(|t| t.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    let cat_name = |cid: u32, fallback: &str| {
        sde.categories
            .get(&cid)
            .map(|c| c.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    let categories = vec![
        StoreCategory { id: 1, name: "Clone State & Omega".into(), description: "Omega Clone State subscriptions".into() },
        StoreCategory { id: 2, name: cat_name(91, "Ship SKINs"), description: "Permanent Ship Cosmetic Licenses".into() },
        StoreCategory { id: 3, name: cat_name(5, "Accessories"), description: "Pilot services and skill extraction".into() },
        StoreCategory { id: 4, name: cat_name(30, "Apparel"), description: "Pilot customizations and vanity items".into() },
    ];
    let mut products = vec![
        StoreProduct { id: 101, name: "30 Days Omega Clone State".into(), description: "30 Days Omega clone subscription".into(), type_id: 0, quantity: 1, entitlement: StoreProductEntitlement::OmegaLicense { duration_secs: 30 * 86_400 } },
        StoreProduct { id: 102, name: type_name(34599, "Multiple Pilot Training Certificate"), description: type_name(34599, "Multiple Pilot Training Certificate"), type_id: 34599, quantity: 1, entitlement: StoreProductEntitlement::None },
        StoreProduct { id: 103, name: type_name(40519, "Skill Extractor"), description: type_name(40519, "Skill Extractor"), type_id: 40519, quantity: 1, entitlement: StoreProductEntitlement::None },
        StoreProduct { id: 104, name: type_name(3966, "Men's 'Esquire' Coat (black/gold)"), description: type_name(3966, "Men's 'Esquire' Coat (black/gold)"), type_id: 3966, quantity: 1, entitlement: StoreProductEntitlement::None },
        StoreProduct { id: 105, name: "15,000 Free Skill Points".into(), description: "Omega weekly 15,000 free Skill Points".into(), type_id: 0, quantity: 15_000, entitlement: StoreProductEntitlement::WeeklyFreeSkillPoints { sp_amount: 15_000 } },
    ];
    let mut offers = vec![
        StoreOffer { id: 1001, name: "30 Days Omega Clone State".into(), description: "30 Days Omega clone subscription".into(), category_id: 1, price_plex: 500, product_ids: vec![101], targeted: false, price_cents: Some(1_999), currency: Some("USD".into()), ..Default::default() },
        StoreOffer { id: 1002, name: type_name(34599, "Multiple Pilot Training Certificate"), description: type_name(34599, "Multiple Pilot Training Certificate"), category_id: 3, price_plex: 110, product_ids: vec![102], targeted: false, price_cents: Some(499), currency: Some("USD".into()), ..Default::default() },
        StoreOffer { id: 1003, name: type_name(40519, "Skill Extractor"), description: type_name(40519, "Skill Extractor"), category_id: 3, price_plex: 140, product_ids: vec![103], targeted: false, price_cents: Some(699), currency: Some("USD".into()), ..Default::default() },
        StoreOffer { id: 1004, name: type_name(3966, "Men's 'Esquire' Coat (black/gold)"), description: type_name(3966, "Men's 'Esquire' Coat (black/gold)"), category_id: 4, price_plex: 75, product_ids: vec![104], targeted: true, price_cents: Some(399), currency: Some("USD".into()), ..Default::default() },
        StoreOffer { id: 1005, name: "Omega Weekly 15,000 Free SP".into(), description: "Claim 15,000 free Skill Points once per week with active Omega".into(), category_id: 3, price_plex: 0, product_ids: vec![105], targeted: false, price_cents: None, currency: None, ..Default::default() },
    ];
    if sde.skin_licenses.len() > 20 {
        let mut skin_tids: Vec<u32> = sde
            .skin_licenses
            .keys()
            .copied()
            .filter(|tid| sde.types.contains_key(tid))
            .collect();
        skin_tids.sort_unstable();
        for (idx, tid) in skin_tids.into_iter().take(24).enumerate() {
            let pid = 200 + idx as u32;
            let oid = 2001 + idx as u32;
            let name = type_name(tid, &format!("Ship SKIN {tid}"));
            let plex = 55i64 + i64::from(tid % 4) * 55;
            products.push(StoreProduct {
                id: pid,
                name: name.clone(),
                description: name.clone(),
                type_id: tid,
                quantity: 1,
                entitlement: StoreProductEntitlement::None,
            });
            offers.push(StoreOffer {
                id: oid,
                name,
                description: "Published V24 Ship SKIN".into(),
                category_id: 2,
                price_plex: plex,
                product_ids: vec![pid],
                targeted: idx % 4 == 0,
                price_cents: None,
                currency: None,
                ..Default::default()
            });
        }
    }
    let mut catalog = StoreCatalog { categories, products, offers };
    ensure_default_store_offer_metadata(snap, &mut catalog);
    save_store_catalog(snap, &catalog);
}

/// NES store catalog (categories, products, offers) persisted in `WorldStateSnapshot.quasar_commerce`.
/// Read persisted New Eden Store catalog from `WorldStateSnapshot.quasar_commerce.nes_store_catalog`.
pub fn read_store_catalog(snap: &eve_db::WorldStateSnapshot) -> StoreCatalog {
    snap.quasar_commerce
        .nes_store_catalog
        .clone()
        .unwrap_or_default()
}

pub fn read_store_offer_tags(
    snap: &eve_db::WorldStateSnapshot,
) -> std::collections::HashMap<u32, Vec<String>> {
    snap.quasar_commerce.nes_store_offer_tags.clone()
}

pub fn save_store_offer_tags(
    snap: &mut eve_db::WorldStateSnapshot,
    tags: &std::collections::HashMap<u32, Vec<String>>,
) {
    snap.quasar_commerce.nes_store_offer_tags = tags.clone();
}

pub(crate) fn deliver_store_hangar_items_in_snapshot(
    snap: &mut WorldStateSnapshot,
    sde: Option<&eve_sde::SdeRegistry>,
    cid: i64,
    target_station: i64,
    items_to_deliver: &[(u32, i32)],
    merge_existing: bool,
) -> Result<Vec<eve_db::InventoryItemRecord>, StorePurchaseError> {
    let singleton_policy = if sde.is_some() {
        crate::domain::items::ItemSingletonPolicy::ShipOnlyFromSde
    } else {
        crate::domain::items::ItemSingletonPolicy::Fixed(false)
    };
    let mut granted = Vec::with_capacity(items_to_deliver.len());
    for &(type_id, deliver_qty) in items_to_deliver {
        let req = crate::domain::items::GrantItemRequest::explicit(
            cid,
            target_station,
            eve_db::InventoryFlag::Hangar,
            type_id,
            deliver_qty,
        )
        .with_singleton_policy(singleton_policy)
        .with_merge_existing_stack(merge_existing);
        let outcome = crate::domain::items::grant_item_in_snap(sde, snap, None, req).map_err(
            |e| match e.kind {
                crate::domain::DomainErrorKind::InvalidInput => {
                    if e.message.to_ascii_lowercase().contains("overflow") {
                        StorePurchaseError::Overflow(e.message)
                    } else if e.message.contains("location_id") {
                        StorePurchaseError::MissingDeliveryStation(e.message)
                    } else {
                        StorePurchaseError::InvalidQuantity(e.message)
                    }
                }
                crate::domain::DomainErrorKind::NotFound => {
                    StorePurchaseError::TargetCharacterNotFound(e.message)
                }
                crate::domain::DomainErrorKind::PreconditionFailed => {
                    StorePurchaseError::MissingDeliveryStation(e.message)
                }
                _ => StorePurchaseError::PersistenceFailure(e.message),
            },
        )?;
        granted.push(outcome.item);
    }
    Ok(granted)
}

pub(crate) use super::store_purchase_engine::*;

pub(crate) fn emit_store_purchase_notices(
    pending_notices: &Arc<RwLock<Vec<(NoticeScope, GoogleAny)>>>,
    outcome: &StorePurchaseOutcome,
    emit_balance_notice: bool,
    now_unix: u64,
) {
    if outcome.idempotent_replay {
        return;
    }
    if emit_balance_notice {
        emit_balance_changed_notice(
            pending_notices,
            outcome.buyer_user_id,
            outcome.tx_id,
            outcome.net_plex_delta,
            outcome.new_plex_balance,
            &outcome.tx_description,
            now_unix,
        );
    }
    if let Some(ref notice) = outcome.omega_notice {
        if let Some(scope) = notice_user_scope(outcome.omega_target_user_id, "OmegaNotice") {
            pending_notices
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .push((scope, notice.clone()));
        }
    }
    if let Some(sched_id) = outcome.schedule_id {
        publish_schedule_set_notice(pending_notices, outcome.omega_target_user_id, sched_id, 1);
    }
}

pub fn register_plex_vault_extra_handlers(
    router: &PublicGatewayRouter,
    _db: Arc<WorldRepository>,
    free_fast_checkout_plex: Arc<std::sync::atomic::AtomicBool>,
) {
    // 1. eve_public.plex.vault.api.PurchaseRequest -> PurchaseResponse
    let pending_purch = Arc::clone(&router.pending_notices);
    let allow_free_plex = free_fast_checkout_plex;
    let sde_purch = Arc::clone(&router.sde);
    router.register_db_handler(
        "eve_public.plex.vault.api.PurchaseRequest",
        Arc::new(move |ctx, db, any, dyn_msg| {
            let uid = ctx
                .effective_user_id()
                .filter(|&u| u > 0)
                .ok_or_else(|| (STATUS_FORBIDDEN, "User authentication required".to_string()))?
                as u64;
            ensure_quasar_wire_u32_quantity(&any.value, false)
                .map_err(|msg| (STATUS_BAD_REQUEST, msg))?;
            let offer_id = dyn_msg
                .get(1)
                .and_then(|v| match v {
                    DynamicValue::Message(m) => m.get(1).and_then(parse_quasar_positive_u64_id),
                    other => parse_quasar_positive_u64_id(other),
                })
                .ok_or_else(|| {
                    (
                        STATUS_BAD_REQUEST,
                        "Missing or invalid store offer ID".to_string(),
                    )
                })?;

            let qty = match dyn_msg.get(2) {
                None => 1u32,
                Some(v) => parse_quasar_positive_u32_checked(v).ok_or_else(|| {
                    (
                        STATUS_BAD_REQUEST,
                        "Purchase quantity must be a positive u32 integer".to_string(),
                    )
                })?,
            };

            let gift_char_id = match dyn_msg.get(3) {
                Some(DynamicValue::Message(gm)) => match gm.get(3) {
                    Some(DynamicValue::Message(cm)) => match cm.get(1) {
                        None => None,
                        Some(val) => {
                            let parsed = match val {
                                DynamicValue::Uint64(c) => i64::try_from(*c).ok(),
                                DynamicValue::Int64(c) => Some(*c),
                                DynamicValue::Uint32(c) => Some(i64::from(*c)),
                                DynamicValue::Int32(c) => Some(i64::from(*c)),
                                _ => None,
                            };
                            match parsed {
                                Some(0) => None,
                                Some(c) if c > 0 => Some(c),
                                _ => {
                                    return Err((
                                        STATUS_BAD_REQUEST,
                                        "Invalid gift recipient character ID".to_string(),
                                    ))
                                }
                            }
                        }
                    },
                    _ => None,
                },
                _ => None,
            };
            let now_unix = ctx.now_unix();
            let idem_key = ctx
                .idempotency_key
                .clone()
                .filter(|k| !k.is_empty())
                .or_else(|| extract_quasar_store_idempotency_key(dyn_msg));
            let input = StorePurchaseInput {
                channel: StorePurchaseChannel::PlexVaultQuasar,
                buyer_user_id: uid,
                active_char_id: ctx.effective_character_id().map(|c| c as i64),
                gift_char_id,
                session_station_id: None,
                offer_id,
                quantity: qty,
                now_unix,
                payment: StorePurchasePaymentSpec::PlexVault {
                    allow_free_when_zero: allow_free_plex
                        .load(std::sync::atomic::Ordering::Relaxed),
                },
                fast_checkout_mode: false,
                tx_description_mode: StoreTxDescriptionMode::NesOfferNameUpper,
                idempotency_key: idem_key.as_deref(),
                sde: Some(&sde_purch),
            };

            let outcome = db
                .try_with_mut_snapshot(|snap| purchase_store_offer_in_snapshot(snap, &input))
                .map_err(store_purchase_error_to_quasar)?;

            emit_store_purchase_notices(&pending_purch, &outcome, true, now_unix);
            Ok(GoogleAny {
                type_url: format!(
                    "{TYPE_GOOGLEAPIS_PREFIX}eve_public.plex.vault.api.PurchaseResponse"
                ),
                value: Vec::new(),
            })
        }),
    );

    // 2. eve.plex.vault.assetholding.operation.api.GetRequest -> GetResponse
    router.register_db_handler(
        "eve.plex.vault.assetholding.operation.api.GetRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            let caller_uid = ctx.effective_user_id().map(|u| u as u64);
            let is_admin = require_admin_role(ctx).is_ok();
            if caller_uid.is_none() && !is_admin {
                return Err((STATUS_FORBIDDEN, "User authentication required".to_string()));
            }
            let op_id = match dyn_msg.get(1) {
                Some(DynamicValue::Message(m)) => match m.get(1) {
                    Some(DynamicValue::Bytes(b)) if !b.is_empty() => {
                        std::str::from_utf8(b)
                            .ok()
                            .and_then(|s| s.parse::<u64>().ok())
                            .or_else(|| (b.len() >= 8).then(|| u64::from_be_bytes(b[b.len() - 8..].try_into().unwrap())))
                    }
                    Some(DynamicValue::Uint64(v)) => Some(*v),
                    Some(DynamicValue::Int64(v)) if *v > 0 => Some(*v as u64),
                    _ => None,
                },
                Some(DynamicValue::Uint64(v)) => Some(*v),
                _ => None,
            }
            .filter(|&id| id > 0)
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing operation Identifier".to_string()))?;

            let tx = db
                .with_snapshot(|snap| get_plex_transactions(snap).into_iter().find(|t| t.id == op_id))
                .ok_or_else(|| (STATUS_NOT_FOUND, format!("PLEX operation {op_id} not found")))?;
            if !is_admin && caller_uid != Some(tx.user_id) {
                return Err((STATUS_FORBIDDEN, "Cannot query another user's PLEX operation".to_string()));
            }

            let user_seq = i32::try_from(tx.user_id).map_err(|_| {
                (
                    STATUS_INTERNAL_ERROR,
                    format!("PLEX operation user ID {} overflows i32", tx.user_id),
                )
            })?;
            pb::message("eve.plex.vault.assetholding.operation.api.GetResponse")
                .set("operation.user.sequential", user_seq)
                .set(
                    "operation.balance_change.total_in_cents",
                    tx.amount.abs() * 100,
                )
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 3. eve.plex.vault.transaction.invoice.api.admin.RecordInvoiceRequest -> RecordInvoiceResponse
    router.register_db_handler(
        "eve.plex.vault.transaction.invoice.api.admin.RecordInvoiceRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            require_admin_role(ctx)?;
            let inv_uuid = match dyn_msg.get(1) {
                Some(DynamicValue::Message(m)) => match m.get(1) {
                    Some(DynamicValue::Bytes(b)) if !b.is_empty() => Some(b.clone()),
                    Some(DynamicValue::String(s)) if !s.is_empty() => Some(s.as_bytes().to_vec()),
                    _ => None,
                },
                _ => None,
            }
            .ok_or_else(|| (STATUS_BAD_REQUEST, "Missing invoice Identifier.uuid".to_string()))?;
            let hex: String = inv_uuid.iter().map(|b| format!("{b:02x}")).collect();
            db.with_mut_snapshot(|snap| {
                let list = &mut snap.quasar_commerce.plex_invoices;
                if !list.contains(&hex) {
                    if list.len() >= 1000 {
                        list.remove(0);
                    }
                    list.push(hex);
                }
            });
            Ok(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve.plex.vault.transaction.invoice.api.admin.RecordInvoiceResponse"),
                value: Vec::new(),
            })
        }),
    );

    // 4. eve_public.store.offer.api.GetAllByTagRequest -> GetAllByTagResponse
    router.register_db_handler(
        "eve_public.store.offer.api.GetAllByTagRequest",
        Arc::new(move |_ctx, db, _any, dyn_msg| {
            let catalog = parse_catalog_field(dyn_msg, 1);
            let tag = match dyn_msg.get(2) {
                Some(DynamicValue::String(s)) => s.trim().to_string(),
                _ => String::new(),
            };
            if tag.is_empty() {
                return Err((STATUS_BAD_REQUEST, "Store offer tag is required".into()));
            }
            let (page_size, offset) = parse_page_request(dyn_msg, 3, usize::MAX);
            let matching_ids = db.with_snapshot(|snap| {
                let cat = read_store_catalog(snap);
                let tags_map = read_store_offer_tags(snap);
                cat.offers
                    .into_iter()
                    .filter(|o| {
                        !o.targeted
                            && offer_matches_catalog(o, catalog)
                            && tags_map
                                .get(&o.id)
                                .is_some_and(|ts| ts.iter().any(|t| t.eq_ignore_ascii_case(&tag)))
                    })
                    .map(|o| o.id)
                    .collect::<Vec<_>>()
            });
            let (slice, next_tok) = paginate_slice(&matching_ids, offset, page_size);
            let mut out = pb::message("eve_public.store.offer.api.GetAllByTagResponse");
            for oid in slice {
                out = out.add_with("offers", |off| off.set("store_offer", oid.to_string()));
            }
            if let Some(tok) = next_tok {
                out = out.set("next_page.token", tok);
            }
            out.to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 5. eve.store.admin.api.{CreateCategoryRequest,CreateProductRequest,CreateOfferRequest}
    router.register_db_handler(
        "eve.store.admin.api.CreateCategoryRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            require_admin_role(ctx)?;
            let attrs = match dyn_msg.get(1) {
                Some(DynamicValue::Message(m)) => m,
                _ => return Err((STATUS_BAD_REQUEST, "Missing category attributes".into())),
            };
            let name = match attrs.get(1) {
                Some(DynamicValue::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                _ => return Err((STATUS_BAD_REQUEST, "Category name is required".into())),
            };
            let cat_enum = match attrs.get(6) {
                Some(DynamicValue::Int32(v)) if *v > 0 => *v as u64,
                Some(DynamicValue::Uint32(v)) if *v > 0 => *v as u64,
                _ => 1,
            };
            let id = db.with_mut_snapshot(|snap| {
                let mut catalog = read_store_catalog(snap);
                let next_id = catalog.categories.iter().map(|c| c.id).max().unwrap_or(0) + 1;
                catalog.categories.push(StoreCategory {
                    id: next_id,
                    name: name.clone(),
                    description: name,
                });
                save_store_catalog(snap, &catalog);
                next_id
            });
            pb::message("eve.store.admin.api.CreateCategoryResponse")
                .set("category.sequential", id)
                .set("category.catalog", cat_enum as i32)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    fn parse_dyn_positive_u32(v: &DynamicValue) -> Option<u32> {
        match v {
            DynamicValue::Uint32(n) if *n > 0 => Some(*n),
            DynamicValue::Uint64(n) if *n > 0 => u32::try_from(*n).ok(),
            DynamicValue::Int32(n) if *n > 0 => Some(*n as u32),
            DynamicValue::Int64(n) if *n > 0 => u32::try_from(*n).ok(),
            DynamicValue::Message(m) => match m.get(1) {
                Some(DynamicValue::Uint32(n)) if *n > 0 => Some(*n),
                Some(DynamicValue::Uint64(n)) if *n > 0 => u32::try_from(*n).ok(),
                Some(DynamicValue::Int32(n)) if *n > 0 => Some(*n as u32),
                Some(DynamicValue::Int64(n)) if *n > 0 => u32::try_from(*n).ok(),
                _ => None,
            },
            _ => None,
        }
    }

    router.register_db_handler(
        "eve.store.admin.api.CreateProductRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            require_admin_role(ctx)?;
            let cat_enum = match dyn_msg.get(1) {
                Some(DynamicValue::Int32(v)) if *v > 0 => *v as u64,
                Some(DynamicValue::Uint32(v)) if *v > 0 => *v as u64,
                _ => 1,
            };
            let attrs = match dyn_msg.get(2) {
                Some(DynamicValue::Message(m)) => m,
                _ => return Err((STATUS_BAD_REQUEST, "Missing product attributes".into())),
            };
            let name = match attrs.get(1) {
                Some(DynamicValue::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                _ => return Err((STATUS_BAD_REQUEST, "Product name is required".into())),
            };
            let type_id = match attrs.get(2) {
                Some(DynamicValue::Message(item)) => match item.get(1) {
                    Some(DynamicValue::Message(tid)) => match tid.get(1) {
                        Some(DynamicValue::Uint32(v)) => *v,
                        Some(DynamicValue::Uint64(v)) => *v as u32,
                        Some(DynamicValue::Int32(v)) if *v > 0 => *v as u32,
                        Some(DynamicValue::Int64(v)) if *v > 0 => *v as u32,
                        _ => 0,
                    },
                    _ => 0,
                },
                _ => 0,
            };
            let quantity = attrs
                .get(2)
                .and_then(|v| match v {
                    DynamicValue::Message(item) => item.get(2).and_then(parse_dyn_positive_u32),
                    _ => None,
                })
                .or_else(|| attrs.get(3).and_then(parse_dyn_positive_u32))
                .unwrap_or(1);
            let parse_lic_secs = |v: &DynamicValue| -> Option<u64> {
                match v {
                    DynamicValue::Uint64(n) if *n > 0 => Some(*n),
                    DynamicValue::Int64(n) if *n > 0 => Some(*n as u64),
                    DynamicValue::Uint32(n) if *n > 0 => Some(u64::from(*n)),
                    DynamicValue::Int32(n) if *n > 0 => Some(u64::from(*n as u32)),
                    _ => None,
                }
            };
            let entitlement = if type_id == VIRTUAL_PRODUCT_TYPE_ID {
                match attrs.get(6) {
                    Some(DynamicValue::Message(lic)) => {
                        let dur_secs = match lic.get(1) {
                            Some(DynamicValue::Message(dur)) => dur.get(1).and_then(parse_lic_secs),
                            Some(other) => parse_lic_secs(other),
                            None => None,
                        };
                        let lic_type = match lic.get(2) {
                            Some(DynamicValue::String(s)) => s.trim(),
                            _ => "",
                        };
                        match dur_secs {
                            Some(secs)
                                if lic_type.is_empty()
                                    || lic_type.eq_ignore_ascii_case("eve_clonestate_omega") =>
                            {
                                StoreProductEntitlement::OmegaLicense {
                                    duration_secs: secs,
                                }
                            }
                            _ => StoreProductEntitlement::None,
                        }
                    }
                    _ => StoreProductEntitlement::None,
                }
            } else {
                StoreProductEntitlement::None
            };
            let id = db.with_mut_snapshot(|snap| {
                let mut catalog = read_store_catalog(snap);
                let next_id = catalog.products.iter().map(|p| p.id).max().unwrap_or(100) + 1;
                catalog.products.push(StoreProduct {
                    id: next_id,
                    name: name.clone(),
                    description: name,
                    type_id,
                    quantity,
                    entitlement,
                });
                save_store_catalog(snap, &catalog);
                next_id
            });
            pb::message("eve.store.admin.api.CreateProductResponse")
                .set("product.sequential", id)
                .set("product.catalog", cat_enum as i32)
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    let pending_adm_off = Arc::clone(&router.pending_notices);
    router.register_db_handler(
        "eve.store.admin.api.CreateOfferRequest",
        Arc::new(move |ctx, db, _any, dyn_msg| {
            require_admin_role(ctx)?;
            let attrs = match dyn_msg.get(1) {
                Some(DynamicValue::Message(m)) => m,
                _ => return Err((STATUS_BAD_REQUEST, "Missing offer attributes".into())),
            };
            let name = match attrs.get(1) {
                Some(DynamicValue::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                _ => return Err((STATUS_BAD_REQUEST, "Offer name is required".into())),
            };
            let price_plex = match attrs.get(5) {
                Some(DynamicValue::Message(pp)) => match pp.get(1) {
                    Some(DynamicValue::Int64(c)) => *c / 100,
                    Some(DynamicValue::Uint64(c)) => (*c as i64) / 100,
                    Some(DynamicValue::Int32(c)) => (*c as i64) / 100,
                    Some(DynamicValue::Uint32(c)) => (*c as i64) / 100,
                    _ => 0,
                },
                _ => 0,
            };
            let targeted = matches!(attrs.get(7), Some(DynamicValue::Bool(true)) | Some(DynamicValue::Uint64(1)));
            let (price_cents, currency) = match attrs.get(3) {
                Some(DynamicValue::Repeated(list)) => list
                    .iter()
                    .find_map(|v| match v {
                        DynamicValue::Message(cp) => {
                            let amt = match cp.get(2) {
                                Some(DynamicValue::Int64(c)) if *c > 0 => Some(*c as u64),
                                Some(DynamicValue::Uint64(c)) if *c > 0 => Some(*c),
                                Some(DynamicValue::Int32(c)) if *c > 0 => Some(*c as u64),
                                Some(DynamicValue::Uint32(c)) if *c > 0 => Some(*c as u64),
                                _ => None,
                            }?;
                            let code = match cp.get(1) {
                                Some(DynamicValue::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                                _ => "USD".to_string(),
                            };
                            Some((Some(amt), Some(code)))
                        }
                        _ => None,
                    })
                    .unwrap_or((None, None)),
                _ => (None, None),
            };
            let tags: Vec<String> = match attrs.get(16) {
                Some(DynamicValue::String(s)) if !s.trim().is_empty() => {
                    vec![s.trim().to_string()]
                }
                Some(DynamicValue::Repeated(list)) => list
                    .iter()
                    .filter_map(|v| match v {
                        DynamicValue::String(s) if !s.trim().is_empty() => {
                            Some(s.trim().to_string())
                        }
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            fn parse_proto_varint_field1(mut bytes: &[u8]) -> Option<u32> {
                if bytes.len() < 2 || bytes[0] != 0x08 {
                    return None;
                }
                bytes = &bytes[1..];
                let mut val = 0_u64;
                let mut shift = 0_u32;
                for &b in bytes {
                    val |= u64::from(b & 0x7f) << shift;
                    if b & 0x80 == 0 {
                        return u32::try_from(val).ok().filter(|&v| v > 0);
                    }
                    shift = shift.saturating_add(7);
                    if shift >= 64 {
                        break;
                    }
                }
                None
            }
            fn parse_nested_proto_varint_field1(bytes: &[u8]) -> Option<u32> {
                if bytes.len() >= 4 && bytes[0] == 0x0a {
                    let len = usize::from(bytes[1]);
                    if bytes.len() >= 2 + len {
                        return parse_proto_varint_field1(&bytes[2..2 + len]);
                    }
                }
                parse_proto_varint_field1(bytes)
            }
            let extract_cat_id = |v: &DynamicValue| -> Option<u32> {
                match v {
                    DynamicValue::Message(m) => match m.get(1) {
                        Some(DynamicValue::Uint32(u)) => Some(*u),
                        Some(DynamicValue::Uint64(u)) => Some(*u as u32),
                        Some(DynamicValue::Int32(i)) if *i > 0 => Some(*i as u32),
                        Some(DynamicValue::Int64(i)) if *i > 0 => Some(*i as u32),
                        _ => None,
                    },
                    DynamicValue::String(s) => parse_proto_varint_field1(s.as_bytes()),
                    DynamicValue::Bytes(b) => parse_proto_varint_field1(b),
                    _ => None,
                }
            };
            let category_id = match attrs.get(17) {
                Some(DynamicValue::Repeated(list)) => list.first().and_then(extract_cat_id).unwrap_or(1),
                Some(single) => extract_cat_id(single).unwrap_or(1),
                None => 1,
            };
            let extract_prod_link = |v: &DynamicValue| -> Option<(u32, Option<u32>)> {
                match v {
                    DynamicValue::Message(pm) => {
                        let pid = match pm.get(1) {
                            Some(DynamicValue::Message(pid)) => match pid.get(1) {
                                Some(DynamicValue::Uint32(u)) => Some(*u),
                                Some(DynamicValue::Uint64(u)) => Some(*u as u32),
                                Some(DynamicValue::Int32(i)) if *i > 0 => Some(*i as u32),
                                Some(DynamicValue::Int64(i)) if *i > 0 => Some(*i as u32),
                                _ => None,
                            },
                            Some(DynamicValue::String(s)) => parse_proto_varint_field1(s.as_bytes()),
                            Some(DynamicValue::Bytes(b)) => parse_proto_varint_field1(b),
                            _ => None,
                        }?;
                        // `eve.store.admin.offer.Attributes.Product.quantity` is field #2 (`int32`).
                        let link_qty = pm.get(2).and_then(parse_dyn_positive_u32);
                        Some((pid, link_qty))
                    }
                    DynamicValue::String(s) => {
                        parse_nested_proto_varint_field1(s.as_bytes()).map(|pid| (pid, None))
                    }
                    DynamicValue::Bytes(b) => {
                        parse_nested_proto_varint_field1(b).map(|pid| (pid, None))
                    }
                    _ => None,
                }
            };
            let product_links: Vec<(u32, Option<u32>)> = match attrs.get(18) {
                Some(DynamicValue::Repeated(list)) => list.iter().filter_map(extract_prod_link).collect(),
                Some(single) => extract_prod_link(single).into_iter().collect(),
                None => Vec::new(),
            };
            // Deduplicate repeated product links while checked-accumulating their quantities
            // so `product_ids` and `product_quantities[pid]` stay aligned across all consumers.
            let mut product_ids: Vec<u32> = Vec::with_capacity(product_links.len());
            let mut accumulated_quantities: std::collections::BTreeMap<u32, u32> =
                std::collections::BTreeMap::new();
            for &(pid, link_qty) in &product_links {
                let unit_qty = link_qty.unwrap_or(1).max(1);
                match accumulated_quantities.get_mut(&pid) {
                    Some(total) => {
                        *total = total.checked_add(unit_qty).ok_or_else(|| {
                            (
                                STATUS_BAD_REQUEST,
                                format!("Offer product {pid} link quantity overflows u32"),
                            )
                        })?;
                    }
                    None => {
                        product_ids.push(pid);
                        accumulated_quantities.insert(pid, unit_qty);
                    }
                }
            }
            let product_quantities: std::collections::BTreeMap<u32, u32> = accumulated_quantities
                .into_iter()
                .filter(|&(_, qty)| qty > 1)
                .collect();
            let is_weekly_sp_tagged = price_plex == 0
                && price_cents.is_none()
                && tags.iter().any(|t| {
                    matches!(
                        t.to_ascii_lowercase().as_str(),
                        "omega-weekly-free-sp" | "omega-weekly" | "omega_weekly_sp" | "weekly-free-sp"
                    )
                });
            enum CreateOfferTxErr {
                SharedWeeklySpProduct(u32),
                Wal(String),
            }
            impl eve_db::FromWalError for CreateOfferTxErr {
                fn from_wal_error(err: String) -> Self {
                    Self::Wal(err)
                }
            }
            let id = db
                .try_with_mut_snapshot(|snap| -> Result<u32, CreateOfferTxErr> {
                    let mut catalog = read_store_catalog(snap);
                    if is_weekly_sp_tagged {
                        for &pid in &product_ids {
                            if let Some(prod) = catalog.products.iter().find(|p| p.id == pid) {
                                if prod.type_id == VIRTUAL_PRODUCT_TYPE_ID
                                    && matches!(prod.entitlement, StoreProductEntitlement::None)
                                    && catalog.offers.iter().any(|o| o.product_ids.contains(&pid))
                                {
                                    return Err(CreateOfferTxErr::SharedWeeklySpProduct(pid));
                                }
                            }
                        }
                        for prod in &mut catalog.products {
                            if product_ids.contains(&prod.id)
                                && prod.type_id == VIRTUAL_PRODUCT_TYPE_ID
                                && matches!(prod.entitlement, StoreProductEntitlement::None)
                            {
                                prod.entitlement =
                                    StoreProductEntitlement::WeeklyFreeSkillPoints {
                                        sp_amount: prod.quantity.max(1),
                                    };
                            }
                        }
                    }
                    let next_id = catalog.offers.iter().map(|o| o.id).max().unwrap_or(1000) + 1;
                    catalog.offers.push(StoreOffer {
                        id: next_id,
                        name: name.clone(),
                        description: name,
                        category_id,
                        price_plex,
                        product_ids,
                        product_quantities,
                        targeted,
                        price_cents,
                        currency,
                    });
                    save_store_catalog(snap, &catalog);
                    if !tags.is_empty() {
                        let mut tags_map = read_store_offer_tags(snap);
                        tags_map.insert(next_id, tags);
                        save_store_offer_tags(snap, &tags_map);
                    }
                    Ok(next_id)
                })
                .map_err(|e| match e {
                    CreateOfferTxErr::SharedWeeklySpProduct(pid) => (
                        STATUS_BAD_REQUEST,
                        format!(
                            "Product {pid} is already linked by another offer; declare weekly SP on an unshared product"
                        ),
                    ),
                    CreateOfferTxErr::Wal(msg) => {
                        (STATUS_INTERNAL_ERROR, msg)
                    }
                })?;
            if targeted {
                let uid = ctx.effective_user_id().unwrap_or(1);
                match pb::message("eve_public.store.targetaudience.offer.api.PromotedNotice")
                    .set("offer_id.user_id.sequential", uid)
                    .set("offer_id.catalogue_entry.name", id.to_string())
                    .to_any()
                {
                    Ok(notice) => pending_adm_off
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((NoticeScope::Broadcast, notice)),
                    Err(e) => tracing::warn!("failed to encode PromotedNotice: {e}"),
                }
            }
            pb::message("eve.store.admin.api.CreateOfferResponse")
                .set("offer.store_offer", id.to_string())
                .to_any()
                .map_err(|e| (STATUS_INTERNAL_ERROR, e.to_string()))
        }),
    );

    // 6. eve.payment.purchase.api.CreditCardRequest -> fail-closed (real-money backend disabled)
    router.register_handler(
        "eve.payment.purchase.api.CreditCardRequest",
        Arc::new(move |_ctx, _any, _dyn_msg| {
            // feat:quasar.payment acceptance: real-money backend is disabled by design.
            Err((
                STATUS_FORBIDDEN,
                "Real-money payment backend is disabled".into(),
            ))
        }),
    );
}

#[cfg(test)]
#[path = "quasar_payment_store_types_tests.rs"]
mod quasar_payment_store_types_tests;
