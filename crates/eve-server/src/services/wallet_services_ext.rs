//! `wallet_services_ext` — Corporation Bills (`billMgr`), New Eden Store (`storeManager`),
//! Station Direct Trade (`trademgr`), HyperNet Relay (`raffleProxy`), Legacy Starbase (`posMgr`)
//! stubs, and Cluster Operations (`TiDi`, Node Balancing, Daily Downtime Jobs).

#![forbid(unsafe_code)]

use crate::router::{BoundObjectEntry, NotificationTarget, ServerContext};
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, DBRowDescriptor, PyRep};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub use crate::services::hypernet_raffle_ops::{
    ALLOWED_RAFFLE_SIZES, HYPERCORE_TYPE_ID, RAFFLE_DURATION_SECS, RaffleStateRecord,
    compute_required_hypercores, sweep_expired_raffles,
};

fn rpc_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CorpBillRecord {
    pub bill_id: i64,
    pub bill_type_id: i64,
    pub debtor_id: i64,
    pub creditor_id: i64,
    pub amount_cents: i64,
    pub due_unix: u64,
    pub interest: f64,
    pub external_id: i64,
    pub external_id2: i64,
    pub paid: bool,
    pub paid_by_division: Option<u16>,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CorpAutoPaySettings {
    pub division_id: u16,
    pub enabled_bill_types: BTreeMap<i64, bool>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TradeSessionState {
    pub trade_id: i64,
    pub station_id: i64,
    pub char_a: i64,
    pub char_b: i64,
    pub items_a: Vec<(i64, i32)>,
    pub items_b: Vec<(i64, i32)>,
    pub money_a_cents: i64,
    pub money_b_cents: i64,
    pub accept_a: bool,
    pub accept_b: bool,
    pub completed: bool,
    pub cancelled: bool,
}

pub(crate) fn trade_note_id(trade_id: i64) -> i64 {
    -(7_300_000_000_000_i64.saturating_add(trade_id.abs()))
}

/// Returns `true` if `session`'s character participates in open station trade `trade_id`.
pub fn is_active_trade_participant(
    ctx: &ServerContext,
    session: &SessionState,
    trade_id: i64,
) -> bool {
    let Some(char_id) = session.character_id else {
        return false;
    };
    ctx.db.with_snapshot(|snap| {
        snap.owner_notes
            .get(&trade_note_id(trade_id))
            .and_then(|n| serde_json::from_str::<TradeSessionState>(&n.note).ok())
            .is_some_and(|t| {
                !t.completed && !t.cancelled && (t.char_a == char_id || t.char_b == char_id)
            })
    })
}

pub fn cancel_open_trades_for_character_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
) -> Vec<(i64, i64, i64)> {
    let mut removed = Vec::new();
    let mut to_remove = Vec::new();
    for (&nid, note) in &snap.owner_notes {
        if note.character_id != -73 {
            continue;
        }
        if let Ok(tr) = serde_json::from_str::<TradeSessionState>(&note.note) {
            if tr.completed || tr.cancelled {
                to_remove.push(nid);
            } else if tr.char_a == char_id || tr.char_b == char_id {
                to_remove.push(nid);
                removed.push((tr.trade_id, tr.char_a, tr.char_b));
            }
        }
    }
    for nid in to_remove {
        snap.owner_notes.remove(&nid);
    }
    removed
}

/// Releases `trademgr` bound objects and emits `OnTradeCancel` for each cancelled trade tuple
/// `(trade_id, char_a, char_b)`. Call strictly after DB transaction commit.
pub fn notify_cancelled_trades(ctx: &ServerContext, cancelled: &[(i64, i64, i64)]) {
    for &(trade_id, char_a, char_b) in cancelled {
        ctx.release_bound_objects_for_object("trademgr", trade_id);
        for party in [char_a, char_b] {
            ctx.emit_typed(
                NotificationTarget::Character(party),
                crate::router::notify_registry::OnTradeCancel {
                    container_id: trade_id,
                },
            );
        }
    }
}

pub fn cancel_open_trades_for_character(ctx: &ServerContext, char_id: i64) {
    let cancelled = ctx
        .db
        .with_mut_snapshot(|snap| cancel_open_trades_for_character_in_snap(snap, char_id));
    notify_cancelled_trades(ctx, &cancelled);
}

pub(super) fn bill_note_id(bill_id: i64) -> i64 {
    -(7_100_000_000_000_i64.saturating_add(bill_id.abs()))
}

pub(super) fn autopay_note_id(corp_id: i64) -> i64 {
    -(7_200_000_000_000_i64.saturating_add(corp_id.abs()))
}

pub(super) fn save_json_note<T: serde::Serialize>(
    snap: &mut eve_db::WorldStateSnapshot,
    note_id: i64,
    owner_tag: i64,
    item_id: i64,
    label: String,
    val: &T,
    now_unix: u64,
) {
    if let Ok(note) = serde_json::to_string(val) {
        snap.owner_notes.insert(
            note_id,
            eve_db::OwnerNoteRecord {
                note_id,
                character_id: owner_tag,
                item_id,
                label,
                note,
                timestamp_unix: now_unix,
            },
        );
    }
}

/// Builds a string-keyed `PyRep::Dict` matching the VGS `storeManager` JSON wire contract.
fn store_kv_dict<'a>(entries: impl IntoIterator<Item = (&'a str, PyRep)>) -> PyRep {
    PyRep::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (PyRep::String(k.to_string()), v))
            .collect(),
    )
}

fn handle_store_get_categories(
    ctx: &ServerContext,
    _session: &SessionState,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let catalog = ctx
        .db
        .with_snapshot(crate::services::quasar_payment_store::read_store_catalog);
    let mut items: Vec<PyRep> = Vec::new();
    for c in catalog.categories {
        let root_id = c.id as i64;
        let sub_id = root_id * 100 + 1;
        items.push(store_kv_dict([
            ("id", PyRep::Integer(root_id)),
            ("name", PyRep::String(c.name.clone())),
            ("description", PyRep::String(c.description.clone())),
            ("href", PyRep::String(String::new())),
            ("parent", PyRep::None),
            ("tags", PyRep::List(Vec::new())),
        ]));
        items.push(store_kv_dict([
            ("id", PyRep::Integer(sub_id)),
            ("name", PyRep::String(c.name)),
            ("description", PyRep::String(c.description)),
            ("href", PyRep::String(String::new())),
            ("parent", store_kv_dict([("id", PyRep::Integer(root_id))])),
            ("tags", PyRep::List(Vec::new())),
        ]));
    }
    Some(Ok(PyRep::List(items)))
}

fn handle_store_get_products(
    ctx: &ServerContext,
    _session: &SessionState,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let catalog = ctx
        .db
        .with_snapshot(crate::services::quasar_payment_store::read_store_catalog);
    let prods: Vec<PyRep> = catalog
        .products
        .into_iter()
        .map(|p| {
            store_kv_dict([
                ("id", PyRep::Integer(p.id as i64)),
                ("productID", PyRep::Integer(p.id as i64)),
                ("name", PyRep::String(p.name.clone())),
                ("productName", PyRep::String(p.name)),
                ("description", PyRep::String(p.description)),
                ("typeID", PyRep::Integer(p.type_id as i64)),
                ("typeId", PyRep::Integer(p.type_id as i64)),
                ("quantity", PyRep::Integer(p.quantity as i64)),
                ("href", PyRep::String(String::new())),
                ("imageUrl", PyRep::String(String::new())),
            ])
        })
        .collect();
    Some(Ok(PyRep::List(prods)))
}

fn handle_store_get_offers(
    ctx: &ServerContext,
    _session: &SessionState,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let catalog = ctx
        .db
        .with_snapshot(crate::services::quasar_payment_store::read_store_catalog);
    let products_by_id: HashMap<_, _> = catalog
        .products
        .iter()
        .cloned()
        .map(|p| (p.id, p))
        .collect();
    let offers: Vec<PyRep> = catalog
        .offers
        .into_iter()
        .filter(|o| !o.targeted && !(o.price_plex == 0 && o.price_cents.is_some_and(|c| c > 0)))
        .map(|o| {
            let prod_reps: Vec<PyRep> = o
                .product_ids
                .iter()
                .map(|pid| {
                    if let Some(p) = products_by_id.get(pid) {
                        store_kv_dict([
                            ("id", PyRep::Integer(p.id as i64)),
                            ("productID", PyRep::Integer(p.id as i64)),
                            ("typeID", PyRep::Integer(p.type_id as i64)),
                            ("typeId", PyRep::Integer(p.type_id as i64)),
                            (
                                "quantity",
                                PyRep::Integer(i64::from(o.effective_product_quantity(p))),
                            ),
                            ("name", PyRep::String(p.name.clone())),
                            ("productName", PyRep::String(p.name.clone())),
                            ("imageUrl", PyRep::String(String::new())),
                        ])
                    } else {
                        store_kv_dict([
                            ("id", PyRep::Integer(*pid as i64)),
                            ("productID", PyRep::Integer(*pid as i64)),
                            ("typeID", PyRep::Integer(*pid as i64)),
                            ("typeId", PyRep::Integer(*pid as i64)),
                            (
                                "quantity",
                                PyRep::Integer(i64::from(o.product_link_multiplier(*pid))),
                            ),
                            ("name", PyRep::String(format!("Product {pid}"))),
                            ("productName", PyRep::String(format!("Product {pid}"))),
                            ("imageUrl", PyRep::String(String::new())),
                        ])
                    }
                })
                .collect();
            let root_cat_id = o.category_id as i64;
            let sub_cat_id = root_cat_id * 100 + 1;
            store_kv_dict([
                ("id", PyRep::Integer(o.id as i64)),
                ("offerID", PyRep::Integer(o.id as i64)),
                ("name", PyRep::String(o.name)),
                ("description", PyRep::String(o.description)),
                ("href", PyRep::String(String::new())),
                ("imageUrl", PyRep::String(String::new())),
                ("label", PyRep::None),
                ("canPurchase", PyRep::Bool(true)),
                ("singlePurchase", PyRep::Bool(false)),
                ("categoryID", PyRep::Integer(root_cat_id)),
                (
                    "categories",
                    PyRep::List(vec![
                        store_kv_dict([("id", PyRep::Integer(root_cat_id))]),
                        store_kv_dict([("id", PyRep::Integer(sub_cat_id))]),
                    ]),
                ),
                ("currency", PyRep::String("PLX".into())),
                ("price", PyRep::Integer(o.price_plex)),
                ("plexPrice", PyRep::Integer(o.price_plex)),
                (
                    "offerPricings",
                    PyRep::List(vec![store_kv_dict([
                        ("currency", PyRep::String("PLX".into())),
                        ("price", PyRep::Integer(o.price_plex)),
                        ("basePrice", PyRep::Integer(o.price_plex)),
                    ])]),
                ),
                ("products", PyRep::List(prod_reps)),
                ("quantity", PyRep::Integer(1)),
            ])
        })
        .collect();
    Some(Ok(PyRep::List(offers)))
}

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        // --- New Eden Store (`storeManager`, `feat:wallet.nes-store` & `feat:removed.aurum-currency`) ---
        // parity: rpc:storeManager.get_categories
        ("storeManager", "get_categories") | ("storeManager", "GetCategories") => {
            handle_store_get_categories(ctx, session)
        }
        // parity: rpc:storeManager.get_products
        ("storeManager", "get_products") | ("storeManager", "GetProducts") => {
            handle_store_get_products(ctx, session)
        }
        // parity: rpc:storeManager.get_offers
        ("storeManager", "get_offers") => handle_store_get_offers(ctx, session),
        // parity: rpc:storeManager.can_purchase_offer, rpc:storeManager.buy_offer
        ("storeManager", "can_purchase_offer") | ("storeManager", "buy_offer") => {
            let (user_id, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let offer_id = match args
                .first()
                .or_else(|| kwargs.get("offer_id").or_else(|| kwargs.get("offerID")))
                .and_then(|a| match a {
                    PyRep::Integer(i) => Some(*i),
                    PyRep::String(s) => s.trim_start_matches("VEVC-").parse::<i64>().ok(),
                    _ => None,
                }) {
                Some(id) if id > 0 => id,
                _ => {
                    return Some(Err(rpc_err(
                        "InvalidArguments",
                        "storeManager offer_id must be a positive integer",
                    )))
                }
            };
            let currency = args
                .get(1)
                .and_then(|a| a.as_str())
                .or_else(|| kwargs.get("currency").and_then(|v| v.as_str()))
                .unwrap_or("PLX");
            if currency.eq_ignore_ascii_case("AUR") || currency.eq_ignore_ascii_case("AURUM") {
                return Some(Err(rpc_err(
                    "AurumCurrencyRemoved",
                    "Legacy Aurum (AUR) currency was removed; New Eden Store offers use PLEX (PLX)",
                )));
            }
            if !currency.eq_ignore_ascii_case("PLX") && !currency.eq_ignore_ascii_case("PLEX") {
                return Some(Err(rpc_err(
                    "InvalidCurrency",
                    format!("Unsupported store currency: {currency}"),
                )));
            }
            let qty = match args.get(2).or_else(|| kwargs.get("quantity")) {
                None | Some(PyRep::None) => 1u32,
                Some(val) => match val
                    .as_i64()
                    .and_then(|q| u32::try_from(q).ok())
                    .filter(|&q| q > 0)
                {
                    Some(q) => q,
                    None => {
                        return Some(Err(rpc_err(
                            "InvalidQuantity",
                            "Purchase quantity must be a positive integer",
                        )))
                    }
                },
            };

            let map_store_err = |err: crate::services::quasar_payment_store_types::StorePurchaseError| {
                use crate::services::quasar_payment_store_types::StorePurchaseError as E;
                match err {
                    E::OfferNotFound(m) => rpc_err("OfferNotFound", m),
                    E::InvalidOffer(m)
                    | E::UnfulfillableVirtualOffer(m)
                    | E::PaymentUnavailable(m)
                    | E::PaymentTokenRequired(m)
                    | E::PaymentTokenNotFound(m)
                    | E::PaymentTokenForbidden(m)
                    | E::PaymentTokenInvalid(m) => rpc_err("InvalidOffer", m),
                    E::InvalidQuantity(m) | E::Overflow(m) => rpc_err("InvalidQuantity", m),
                    E::TargetedNotEligible(m) => rpc_err("TargetedOfferNotEligible", m),
                    E::GiftRecipientNotFound(m)
                    | E::NoDeliveryCharacter(m)
                    | E::TargetCharacterNotFound(m)
                    | E::TargetCharacterForbidden(m) => rpc_err("CharacterNotFound", m),
                    E::MissingDeliveryStation(m) => rpc_err("InvalidLocation", m),
                    E::InsufficientPlex { required, available } => rpc_err(
                        "InsufficientPlexBalance",
                        format!("Need {required} PLEX in vault, have {available}"),
                    ),
                    E::IdempotencyConflict(m) => rpc_err("IdempotencyConflict", m),
                    E::PersistenceFailure(m) => rpc_err("PersistenceFailure", m),
                }
            };

            let now_unix = ctx.now_unix();
            if let Some(weekly_res) = try_handle_store_omega_weekly_free_sp_offer(
                ctx,
                session,
                offer_id,
                method == "buy_offer",
                map_store_err,
            ) {
                return Some(weekly_res);
            }

            let idem_key =
                crate::services::quasar_payment_store_types::extract_rpc_idempotency_key(kwargs);
            let input = crate::services::quasar_payment_store_types::StorePurchaseInput {
                channel: crate::services::quasar_payment_store_types::StorePurchaseChannel::StoreManager,
                buyer_user_id: user_id as u64,
                active_char_id: Some(char_id),
                gift_char_id: None,
                session_station_id: session.station_id.or(session.structure_id),
                offer_id: offer_id as u64,
                quantity: qty,
                now_unix,
                payment: crate::services::quasar_payment_store_types::StorePurchasePaymentSpec::PlexVault {
                    allow_free_when_zero: ctx.feature_flags_snapshot().free_fast_checkout_plex,
                },
                fast_checkout_mode: false,
                tx_description_mode:
                    crate::services::quasar_payment_store_types::StoreTxDescriptionMode::NesOfferNameLower,
                idempotency_key: idem_key.as_deref(),
                sde: Some(&ctx.sde),
            };

            if method == "can_purchase_offer" {
                let can_buy = ctx
                    .db
                    .with_snapshot(|snap| {
                        crate::services::quasar_payment_store_types::can_purchase_store_offer_in_snapshot(
                            snap, &input,
                        )
                    })
                    .map(PyRep::Bool)
                    .map_err(map_store_err);
                return Some(can_buy);
            }

            let outcome = match ctx
                .db
                .try_with_mut_snapshot(|snap| {
                    crate::services::quasar_payment_store_types::purchase_store_offer_in_snapshot(
                        snap, &input,
                    )
                })
                .map_err(map_store_err)
            {
                Ok(o) => o,
                Err(e) => return Some(Err(e)),
            };
            crate::services::quasar_payment_store_types::emit_store_purchase_notices(
                &ctx.quasar_gateway.pending_notices,
                &outcome,
                true,
                now_unix,
            );
            Some(Ok(PyRep::keyval([
                ("success", PyRep::Bool(true)),
                ("offerID", PyRep::Integer(offer_id)),
                ("plexSpent", PyRep::Integer(outcome.plex_spent)),
                ("plexRemaining", PyRep::Integer(outcome.new_plex_balance)),
                ("deliveredItemID", PyRep::Integer(outcome.delivered_item_id)),
            ])))
        }

        // --- Station Direct Trade (`trademgr`, `feat:wallet.trade-window`) ---
        // Router dispatch routes `trademgr` via `inventory_bound` / `inventory_fitting`; keep
        // this arm so unit tests invoking `wallet_services_ext::handle` directly continue to hit it.
        ("trademgr", "InitiateTrade") => Some(
            initiate_trade_session(ctx, session, args).map(|bid| ctx.bound_object_wire_rep(bid)),
        ),
        ("trademgr", _) => handle_trademgr_rpc(ctx, session, None, method, args, kwargs),

        // --- HyperNet Relay (`raffleProxy`, `feat:wallet.hypernet-relay` & `feat:wallet.hypernet-hypercore-sizing-expiry`) ---
        ("raffleProxy", _) => {
            crate::services::hypernet_raffle_ops::handle(ctx, session, service, method, args, kwargs)
        }

        _ => None,
    }
}

/// Tuesday 11:00 UTC downtime weekly window ID (`feat:skills.omega-weekly-free-sp`).
/// Epoch `0` is Thursday 1970-01-01 00:00:00 UTC; Tuesday 11:00 UTC is +471,600s from Thursday 00:00 UTC.
pub(crate) fn current_tuesday_downtime_week_id(now_unix: u64) -> u64 {
    now_unix.saturating_add(604_800 - 471_600) / 604_800
}

fn can_claim_omega_weekly_free_sp_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    user_id: u64,
    char_id: i64,
    now_unix: u64,
) -> bool {
    let Some(ch) = snap.characters.get(&char_id) else {
        return false;
    };
    let exp_opt = super::account_services::subscription_expiry_for_user(snap, ch.user_id);
    let is_omega = ch.clone_grade >= 2 && exp_opt.map(|u| u > now_unix).unwrap_or(true);
    if !is_omega {
        return false;
    }
    let week_id = current_tuesday_downtime_week_id(now_unix);
    let last_week = snap
        .kv(eve_db::Ns::OmegaWeeklySpClaim)
        .get::<u64>(user_id as i64, "");
    last_week != Some(week_id)
}

fn claim_omega_weekly_free_sp_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    user_id: u64,
    char_id: i64,
    grant: i64,
    now_unix: u64,
) -> Result<f64, BridgeRpcError> {
    let exp_opt = super::account_services::subscription_expiry_for_user(snap, user_id);
    let clone_grade = snap
        .characters
        .get(&char_id)
        .ok_or_else(|| {
            BridgeRpcError::new("CharacterNotFound", format!("Character {char_id} not found"))
        })?
        .clone_grade;
    let is_omega = clone_grade >= 2 && exp_opt.map(|u| u > now_unix).unwrap_or(true);
    if !is_omega {
        return Err(BridgeRpcError::new(
            "OmegaRequired",
            "Omega clone state is required to claim the weekly free SP offer",
        ));
    }
    let week_id = current_tuesday_downtime_week_id(now_unix);
    let uid_i64 = user_id as i64;
    let last_week = snap
        .kv(eve_db::Ns::OmegaWeeklySpClaim)
        .get::<u64>(uid_i64, "");
    if last_week == Some(week_id) {
        return Err(BridgeRpcError::new(
            "WeeklyOfferAlreadyClaimed",
            "Weekly free SP offer has already been claimed this week",
        ));
    }
    snap.kv_mut(eve_db::Ns::OmegaWeeklySpClaim)
        .set_with_unix(uid_i64, "", &week_id, now_unix)
        .map_err(|e| BridgeRpcError::new("ServiceStateLimitExceeded", e))?;
    let ch = snap.characters.get_mut(&char_id).ok_or_else(|| {
        BridgeRpcError::new("CharacterNotFound", format!("Character {char_id} not found"))
    })?;
    ch.free_skill_points += grant as f64;
    Ok(ch.free_skill_points)
}

/// Atomically resolves weekly free SP offer eligibility and either checks claimability
/// (`is_buy == false`) or commits the grant (`is_buy == true`) in a single snapshot transaction.
/// Returns `None` if `offer_id` is not a weekly free SP offer so callers can fall through
/// cleanly to standard store purchase handling without TOCTOU between read and commit snapshots.
pub(crate) fn try_handle_store_omega_weekly_free_sp_offer(
    ctx: &ServerContext,
    session: &mut SessionState,
    offer_id: i64,
    is_buy: bool,
    map_store_err: impl Fn(crate::services::quasar_payment_store_types::StorePurchaseError) -> BridgeRpcError,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (user_id, char_id) = match ServerContext::require_character(session) {
        Ok(ids) => ids,
        Err(e) => return Some(Err(e)),
    };
    let now_unix = ctx.now_unix();
    if !is_buy {
        return match ctx.db.with_snapshot(|snap| {
            let Some(_sp_grant) =
                crate::services::quasar_payment_store_types::resolve_eligible_omega_weekly_free_sp_grant(
                    snap, user_id, char_id, offer_id, now_unix,
                )
                .map_err(&map_store_err)?
            else {
                return Ok(None);
            };
            Ok(Some(PyRep::Bool(can_claim_omega_weekly_free_sp_in_snap(
                snap, user_id, char_id, now_unix,
            ))))
        }) {
            Ok(Some(rep)) => Some(Ok(rep)),
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        };
    }

    enum WeeklyClaimOutcome {
        NotWeeklyOffer,
        Granted { grant: i64, new_free_sp: f64 },
    }
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(sp_grant) =
            crate::services::quasar_payment_store_types::resolve_eligible_omega_weekly_free_sp_grant(
                snap, user_id, char_id, offer_id, now_unix,
            )
            .map_err(&map_store_err)?
        else {
            return Ok(WeeklyClaimOutcome::NotWeeklyOffer);
        };
        let grant = sp_grant.max(1);
        let new_free_sp =
            claim_omega_weekly_free_sp_in_snap(snap, user_id, char_id, grant, now_unix)?;
        Ok(WeeklyClaimOutcome::Granted { grant, new_free_sp })
    });
    match res {
        Ok(WeeklyClaimOutcome::NotWeeklyOffer) => None,
        Ok(WeeklyClaimOutcome::Granted { grant, new_free_sp }) => {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnFreeSkillPointsChanged {
                    new_free_skill_points: new_free_sp,
                },
            );
            Some(Ok(PyRep::keyval([
                ("offerID", PyRep::Integer(offer_id)),
                ("freeSkillPointsGranted", PyRep::Integer(grant)),
                ("freeSkillPoints", PyRep::Real(new_free_sp)),
            ])))
        }
        Err(e) => Some(Err(e)),
    }
}

#[cfg(test)]
pub(crate) fn handle_omega_weekly_free_sp_offer(
    ctx: &ServerContext,
    session: &mut SessionState,
    offer_id: i64,
    sp_grant: i64,
    is_buy: bool,
) -> Result<PyRep, BridgeRpcError> {
    let (user_id, char_id) = ServerContext::require_character(session)?;
    let now_unix = ctx.now_unix();

    if !is_buy {
        let can_claim = ctx
            .db
            .with_snapshot(|snap| can_claim_omega_weekly_free_sp_in_snap(snap, user_id, char_id, now_unix));
        return Ok(PyRep::Bool(can_claim));
    }

    let grant = sp_grant.max(1);
    let new_free_sp = ctx.db.try_with_mut_snapshot(|snap| {
        claim_omega_weekly_free_sp_in_snap(snap, user_id, char_id, grant, now_unix)
    })?;

    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnFreeSkillPointsChanged {
            new_free_skill_points: new_free_sp,
        },
    );
    Ok(PyRep::keyval([
        ("offerID", PyRep::Integer(offer_id)),
        ("freeSkillPointsGranted", PyRep::Integer(grant)),
        ("freeSkillPoints", PyRep::Real(new_free_sp)),
    ]))
}

/// Checks whether `target_char_id` has blocked `sender_char_id` across all authoritative
/// contact-block stores on `ServerContext` (ESI runtime contacts, in-memory social blocklist,
/// and persisted DB contacts), avoiding an upward `economy -> social` module dependency.
fn is_contact_blocked_by(ctx: &ServerContext, target_char_id: i64, sender_char_id: i64) -> bool {
    let esi_blocked = ctx
        .esi_state
        .char_contacts
        .read()
        .ok()
        .and_then(|map| map.get(&target_char_id).cloned())
        .and_then(|list| list.into_iter().find(|c| c.contact_id == sender_char_id))
        .is_some_and(|c| c.is_blocked);
    if esi_blocked {
        return true;
    }
    let social_blocked = ctx
        .social_extras
        .lock()
        .ok()
        .and_then(|s| s.blocked.get(&target_char_id).map(|b| b.contains(&sender_char_id)))
        .unwrap_or(false);
    if social_blocked {
        return true;
    }
    ctx.db.with_snapshot(|snap| {
        snap.char_contacts
            .get(&target_char_id)
            .is_some_and(|list| list.iter().any(|c| c.contact_id == sender_char_id && c.is_blocked))
    })
}

/// Starts a direct station trade with the partner character and returns the initiator's
/// verified bound sub-object ID for `trademgr`.
pub fn initiate_trade_session(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<u64, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(station_id) = session.station_id.or(session.structure_id) else {
        return Err(rpc_err(
            "NotDockedAtStation",
            "Character must be docked to initiate a direct trade",
        ));
    };
    let Some(partner_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(rpc_err(
            "InvalidArgument",
            "InitiateTrade requires target charID",
        ));
    };
    if partner_id == char_id {
        return Err(rpc_err("InvalidArgument", "Cannot trade with yourself"));
    }
    if is_contact_blocked_by(ctx, partner_id, char_id)
        || is_contact_blocked_by(ctx, char_id, partner_id)
    {
        return Err(rpc_err(
            "ContactBlocked",
            "Direct trade blocked by character contact settings",
        ));
    }
    let partner_uid = ctx.db.with_snapshot(|snap| {
        snap.characters
            .get(&partner_id)
            .map(|p| p.user_id)
            .ok_or_else(|| rpc_err("CharacterNotFound", "Trade partner not found"))
    })?;
    if !ctx.is_character_online(partner_id, partner_uid) {
        return Err(rpc_err(
            "PartnerNotOnline",
            "Trade partner is not currently online",
        ));
    }
    let now = ctx.now_unix();
    let trade_id = ctx.db.try_with_mut_snapshot(|snap| {
        let partner = snap
            .characters
            .get(&partner_id)
            .ok_or_else(|| rpc_err("CharacterNotFound", "Trade partner not found"))?;
        if partner.station_id.or(partner.structure_id) != Some(station_id) {
            return Err(rpc_err(
                "PartnerNotInStation",
                "Trade partner must be docked at the same station or structure",
            ));
        }
        let mut stale_nids = Vec::new();
        for (&nid, note) in &snap.owner_notes {
            if note.character_id != -73 {
                continue;
            }
            if let Ok(tr) = serde_json::from_str::<TradeSessionState>(&note.note) {
                if tr.completed || tr.cancelled {
                    stale_nids.push(nid);
                } else if tr.char_a == char_id
                    || tr.char_b == char_id
                    || tr.char_a == partner_id
                    || tr.char_b == partner_id
                {
                    return Err(rpc_err(
                        "TradeAlreadyActive",
                        "Character or partner already has an active direct trade session",
                    ));
                }
            }
        }
        for nid in stale_nids {
            snap.owner_notes.remove(&nid);
        }
        snap.next_entity_id += 1;
        let trade_id = snap.next_entity_id;
        let state = TradeSessionState {
            trade_id,
            station_id,
            char_a: char_id,
            char_b: partner_id,
            items_a: Vec::new(),
            items_b: Vec::new(),
            money_a_cents: 0,
            money_b_cents: 0,
            accept_a: false,
            accept_b: false,
            completed: false,
            cancelled: false,
        };
        save_json_note(
            snap,
            trade_note_id(trade_id),
            -73,
            trade_id,
            format!("trade:{trade_id}"),
            &state,
            now,
        );
        Ok(trade_id)
    })?;
    let bid_a = match ctx.bind_verified_sub_object(session, "trademgr", trade_id) {
        Ok(bid) => bid,
        Err(e) => {
            let _ = ctx.db.with_mut_snapshot(|snap| {
                snap.owner_notes.remove(&trade_note_id(trade_id));
            });
            return Err(e);
        }
    };
    let (_, partner_wire_rep) =
        match ctx.bind_sub_object_for_notification(partner_id, None, "trademgr", trade_id) {
            Ok(bound) => bound,
            Err(e) => {
                ctx.release_bound_objects_for_object("trademgr", trade_id);
                let _ = ctx.db.with_mut_snapshot(|snap| {
                    snap.owner_notes.remove(&trade_note_id(trade_id));
                });
                return Err(e);
            }
        };
    // Per V24 `PVPTradeService.StartTradeSession`, the initiator receives `tradeSession` as the
    // `InitiateTrade` CallRsp return value; only the partner receives `OnTradeInitiate`.
    ctx.emit_typed(
        NotificationTarget::Character(partner_id),
        crate::router::notify_registry::OnTradeInitiate {
            char_id,
            trade_session: partner_wire_rep,
            trade_items: PyRep::List(vec![]),
        },
    );
    Ok(bid_a)
}

/// Handles both bound `tradeSession` calls (`List`, `GetSelfInvItem`, `GetItem`, `GetCapacity`,
/// `Add`, `MultiAdd`, `OfferMoney`, `MakeOffer`, `Abort`) and legacy unbound `trademgr` calls.
pub fn handle_trademgr_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !matches!(
        method,
        "List"
            | "GetSelfInvItem"
            | "GetItem"
            | "GetCapacity"
            | "AddItem"
            | "Add"
            | "MultiAdd"
            | "OfferMoney"
            | "MakeOffer"
            | "Abort"
    ) {
        return None;
    }
    let (trade_id, action_args) = if let Some(entry) = bound_entry.filter(|b| b.service == "trademgr")
    {
        (entry.object_id, args)
    } else if let Some(PyRep::Integer(id)) = args.first() {
        let resolved = if *id <= 0 {
            0
        } else if let Ok(entry) = ctx.verify_bound_object(session, *id as u64) {
            if entry.service == "trademgr" {
                entry.object_id
            } else {
                *id
            }
        } else {
            *id
        };
        (resolved, &args[1..])
    } else {
        (0, args)
    };
    handle_trade_action(ctx, session, trade_id, method, action_args, kwargs)
}

fn extract_trade_seq(rep: &PyRep) -> Option<&[PyRep]> {
    match rep {
        PyRep::List(items)
        | PyRep::Tuple(items)
        | PyRep::PySet(items)
        | PyRep::Set(items) => Some(items.as_slice()),
        PyRep::ObjectEx { list, .. } => Some(list.as_slice()),
        _ => None,
    }
}

fn extract_manifest_item_id(rep: &PyRep) -> Option<i64> {
    rep.as_i64()
        .or_else(|| rep.dict_get("itemID").and_then(|v| v.as_i64()))
}

fn validate_trade_manifest(manifest: &PyRep, tr: &TradeSessionState) -> bool {
    if let Some(cid) = manifest.dict_get("tradeContainerID").and_then(|v| v.as_i64()) {
        if cid != tr.trade_id {
            return false;
        }
    }
    let Some(money_seq) = manifest.dict_get("money").and_then(extract_trade_seq) else {
        return false;
    };
    if money_seq.len() != 2 {
        return false;
    }
    let Some(m0) = money_seq[0].as_f64().filter(|m| m.is_finite() && *m >= 0.0) else {
        return false;
    };
    let Some(m1) = money_seq[1].as_f64().filter(|m| m.is_finite() && *m >= 0.0) else {
        return false;
    };
    let c0 = (m0 * 100.0).round() as i64;
    let c1 = (m1 * 100.0).round() as i64;
    if (c0 - tr.money_a_cents).abs() > 1 || (c1 - tr.money_b_cents).abs() > 1 {
        return false;
    }
    let Some(items_seq) = manifest.dict_get("tradeItems").and_then(extract_trade_seq) else {
        return false;
    };
    let mut manifest_ids = BTreeSet::new();
    for entry in items_seq {
        let Some(iid) = extract_manifest_item_id(entry) else {
            return false;
        };
        manifest_ids.insert(iid);
    }
    let expected_ids: BTreeSet<i64> = tr
        .items_a
        .iter()
        .chain(tr.items_b.iter())
        .map(|&(iid, _)| iid)
        .collect();
    manifest_ids == expected_ids
}

fn build_trade_list_rep(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    tr: &TradeSessionState,
) -> PyRep {
    let header = DBRowDescriptor::inv_item_header();
    let mut rows = Vec::with_capacity(tr.items_a.len() + tr.items_b.len());
    for &(iid, qty) in tr.items_a.iter().chain(tr.items_b.iter()) {
        if let Some(orig) = snap.items.get(&iid) {
            let mut virtual_row = orig.clone();
            virtual_row.location_id = tr.trade_id;
            virtual_row.flag = InventoryFlag::Hangar;
            virtual_row.quantity = qty;
            rows.push(header.build_dbrow(super::inventory_bound::item_to_packed_cells(
                ctx,
                &virtual_row,
            )));
        }
    }
    let money_a = IskCents(tr.money_a_cents).to_wire_f64();
    let money_b = IskCents(tr.money_b_cents).to_wire_f64();
    PyRep::keyval([
        ("tradeContainerID", PyRep::Integer(tr.trade_id)),
        ("stationID", PyRep::Integer(tr.station_id)),
        (
            "traders",
            PyRep::List(vec![PyRep::Integer(tr.char_a), PyRep::Integer(tr.char_b)]),
        ),
        ("items", PyRep::List(rows)),
        (
            "money",
            PyRep::List(vec![PyRep::Real(money_a), PyRep::Real(money_b)]),
        ),
        (
            "state",
            PyRep::List(vec![
                PyRep::Integer(i64::from(tr.accept_a)),
                PyRep::Integer(i64::from(tr.accept_b)),
            ]),
        ),
        ("myAccept", PyRep::Bool(tr.accept_a)),
        ("herAccept", PyRep::Bool(tr.accept_b)),
        ("myMoney", PyRep::Real(money_a)),
        ("herMoney", PyRep::Real(money_b)),
        ("completed", PyRep::Bool(tr.completed)),
        ("cancelled", PyRep::Bool(tr.cancelled)),
    ])
}

fn build_trade_self_inv_item(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    tr: &TradeSessionState,
) -> PyRep {
    let type_id = ctx
        .sde
        .stations
        .get(&tr.station_id)
        .map(|s| s.station_type_id)
        .or_else(|| snap.structures.get(&tr.station_id).map(|s| s.type_id))
        .unwrap_or(1529);
    let (group_id, category_id) = ctx
        .sde
        .types
        .get(&type_id)
        .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
        .unwrap_or((15, 3));
    DBRowDescriptor::inv_item_header().build_dbrow(vec![
        PyRep::Integer(tr.trade_id),
        PyRep::Integer(i64::from(type_id)),
        PyRep::Integer(char_id),
        PyRep::Integer(tr.station_id),
        PyRep::Integer(InventoryFlag::Hangar as i64),
        PyRep::Integer(-1),
        PyRep::Integer(group_id),
        PyRep::Integer(category_id),
        PyRep::String(String::new()),
    ])
}

fn stage_trade_item_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    session_ship_id: Option<i64>,
    is_a: bool,
    tr: &mut TradeSessionState,
    item_id: i64,
    qty_opt: Option<i64>,
) -> Result<(), BridgeRpcError> {
    let item = snap
        .items
        .get(&item_id)
        .ok_or_else(|| rpc_err("ItemNotFound", "Item not found"))?;
    let active_ship_id = snap.characters.get(&char_id).map(|c| c.active_ship_id);
    let has_contents = snap
        .items
        .values()
        .any(|child| child.item_id != item_id && child.location_id == item_id && child.quantity > 0);
    if item.owner_id != char_id
        || item.location_id != tr.station_id
        || item.flag != InventoryFlag::Hangar
        || Some(item_id) == active_ship_id
        || snap.is_character_boarded_or_saved_ship(char_id, session_ship_id, item_id)
        || snap.is_item_locked_excluding_trade(item_id, Some(tr.trade_id))
        || has_contents
    {
        return Err(rpc_err(
            "InvalidTradeItem",
            "Item must be an unlocked, empty item in station hangar (not active ship)",
        ));
    }
    if snap
        .item_custom_names
        .get(&item_id)
        .is_some_and(|s| s.starts_with("courier_cargo:"))
    {
        return Err(rpc_err(
            "InvalidTradeItem",
            "Courier mission items cannot be traded",
        ));
    }
    let raw_qty = qty_opt.unwrap_or(item.quantity as i64);
    let Some(qty) = i32::try_from(raw_qty).ok().filter(|&q| q >= 1) else {
        return Err(rpc_err(
            "InvalidQuantity",
            "Quantity must be a positive integer between 1 and i32::MAX",
        ));
    };
    if item.singleton && qty != item.quantity {
        return Err(rpc_err(
            "CannotSplitSingleton",
            "Assembled items cannot be split",
        ));
    }
    let items_list = if is_a {
        &mut tr.items_a
    } else {
        &mut tr.items_b
    };
    if let Some(existing_entry) = items_list.iter_mut().find(|(id, _)| *id == item_id) {
        let Some(new_total) = existing_entry.1.checked_add(qty).filter(|&t| t <= item.quantity) else {
            return Err(rpc_err(
                "InsufficientQuantity",
                "Offered quantity exceeds available item stack",
            ));
        };
        existing_entry.1 = new_total;
    } else {
        if qty > item.quantity {
            return Err(rpc_err(
                "InsufficientQuantity",
                "Offered quantity exceeds available item stack",
            ));
        }
        items_list.push((item_id, qty));
    }
    Ok(())
}

/// Serializes a transferred station trade item into the V24 KeyVal shape expected by `OnTradeComplete`.
fn trade_item_to_keyval(ctx: &ServerContext, item: &eve_db::InventoryItemRecord) -> PyRep {
    let (group_id, category_id) = ctx
        .sde
        .types
        .get(&item.type_id)
        .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
        .unwrap_or((0, 0));
    let singleton_val = if item.is_blueprint_copy {
        2
    } else if item.singleton {
        1
    } else {
        0
    };
    let qty_val = if item.is_blueprint_copy {
        -2
    } else if item.singleton {
        -1
    } else {
        i64::from(item.quantity)
    };
    PyRep::keyval([
        ("itemID", PyRep::Integer(item.item_id)),
        ("typeID", PyRep::Integer(i64::from(item.type_id))),
        ("ownerID", PyRep::Integer(item.owner_id)),
        ("locationID", PyRep::Integer(item.location_id)),
        ("flagID", PyRep::Integer(item.flag as i64)),
        ("quantity", PyRep::Integer(qty_val)),
        ("stacksize", PyRep::Integer(i64::from(item.quantity))),
        ("singleton", PyRep::Integer(singleton_val)),
        ("groupID", PyRep::Integer(group_id)),
        ("categoryID", PyRep::Integer(category_id)),
        ("customInfo", PyRep::String(String::new())),
    ])
}

fn verify_party_items_for_completion(
    snap: &eve_db::WorldStateSnapshot,
    owner_id: i64,
    station_id: i64,
    trade_id: i64,
    items: &[(i64, i32)],
) -> Result<(), BridgeRpcError> {
    let active_ship_id = snap.characters.get(&owner_id).map(|c| c.active_ship_id);
    for &(iid, q) in items {
        let Some(it) = snap.items.get(&iid) else {
            return Err(rpc_err("ItemNotFound", "Offered item missing"));
        };
        let has_contents = snap
            .items
            .values()
            .any(|child| child.item_id != iid && child.location_id == iid && child.quantity > 0);
        if it.owner_id != owner_id
            || it.location_id != station_id
            || it.flag != InventoryFlag::Hangar
            || it.quantity < q
            || Some(iid) == active_ship_id
            || snap.is_character_boarded_or_saved_ship(owner_id, None, iid)
            || snap.is_item_locked_excluding_trade(iid, Some(trade_id))
            || has_contents
        {
            return Err(rpc_err("InvalidTradeItem", "Offered item no longer available"));
        }
        if it.singleton && q != it.quantity {
            return Err(rpc_err("CannotSplitSingleton", "Assembled items cannot be split"));
        }
    }
    Ok(())
}

fn transfer_party_items_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    from_char: i64,
    to_char: i64,
    station_id: i64,
    items: &[(i64, i32)],
    item_diffs: &mut Vec<(i64, Option<InventoryItemRecord>, Option<InventoryItemRecord>)>,
) -> Result<(), BridgeRpcError> {
    for &(iid, q) in items {
        let (pre_item, new_item) = if let Some(it) = snap.items.get_mut(&iid) {
            if it.owner_id != from_char || it.location_id != station_id {
                return Err(rpc_err("InvalidTradeItem", "Offered item no longer available"));
            }
            if it.singleton && q != it.quantity {
                return Err(rpc_err("CannotSplitSingleton", "Assembled items cannot be split"));
            }
            let pre = it.clone();
            if q < it.quantity {
                it.quantity = it.quantity.checked_sub(q).ok_or_else(|| {
                    rpc_err("InvalidTradeItem", "Underflow calculating remaining quantity")
                })?;
                it.version += 1;
                let mut new_it = it.clone();
                new_it.owner_id = to_char;
                new_it.location_id = station_id;
                new_it.flag = InventoryFlag::Hangar;
                new_it.quantity = q;
                new_it.version = 1;
                (pre, Some(new_it))
            } else if q == it.quantity {
                it.owner_id = to_char;
                it.flag = InventoryFlag::Hangar;
                it.version += 1;
                (pre, None)
            } else {
                return Err(rpc_err("InvalidTradeItem", "Offered item quantity exceeded"));
            }
        } else {
            return Err(rpc_err("ItemNotFound", "Offered item missing"));
        };
        snap.sp6_lifecycle.self_destructs.remove(&iid);
        let post_src = snap.items.get(&iid).cloned();
        item_diffs.push((from_char, Some(pre_item), post_src));
        if let Some(mut new_it) = new_item {
            snap.next_entity_id += 1;
            let new_iid = snap
                .next_entity_id
                .max(snap.items.keys().copied().max().unwrap_or(1_000_000) + 1);
            snap.next_entity_id = new_iid;
            new_it.item_id = new_iid;
            snap.items.insert(new_iid, new_it.clone());
            item_diffs.push((to_char, None, Some(new_it)));
        }
    }
    Ok(())
}

fn handle_trade_action(
    ctx: &ServerContext,
    session: &mut SessionState,
    trade_id: i64,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let now = ctx.now_unix();
    let mut added_item_ids: Vec<i64> = Vec::new();
    let mut item_diffs: Vec<(i64, Option<InventoryItemRecord>, Option<InventoryItemRecord>)> =
        Vec::new();
    let mut custom_reply: Option<PyRep> = None;
    let mut manifest_error = false;
    enum TradeActionOutcome {
        Ok(TradeSessionState),
        ClosedStale,
        UndockedCancelled(TradeSessionState),
    }
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let nid = if trade_id > 0 {
            trade_note_id(trade_id)
        } else {
            snap.owner_notes
                .values()
                .filter(|n| n.character_id == -73)
                .filter_map(|n| serde_json::from_str::<TradeSessionState>(&n.note).ok())
                .find(|t| !t.completed && !t.cancelled && (t.char_a == char_id || t.char_b == char_id))
                .map(|t| trade_note_id(t.trade_id))
                .ok_or_else(|| rpc_err("TradeNotFound", "No active trade session found"))?
        };
        let Some(note) = snap.owner_notes.get(&nid) else {
            return Err(rpc_err(
                if trade_id > 0 { "CustomInfo" } else { "TradeNotFound" },
                "Trade session is already closed or not found",
            ));
        };
        let mut tr: TradeSessionState = serde_json::from_str(&note.note)
            .map_err(|_| rpc_err("TradeNotFound", "Corrupt trade session"))?;
        if tr.completed || tr.cancelled {
            snap.owner_notes.remove(&nid);
            return Ok(TradeActionOutcome::ClosedStale);
        }
        let is_a = tr.char_a == char_id;
        if !is_a && tr.char_b != char_id {
            return Err(rpc_err("AccessDenied", "Character is not a participant in this trade"));
        }
        let docked_a = snap.characters.get(&tr.char_a).and_then(|c| c.station_id.or(c.structure_id));
        let docked_b = snap.characters.get(&tr.char_b).and_then(|c| c.station_id.or(c.structure_id));
        if docked_a != Some(tr.station_id) || docked_b != Some(tr.station_id) {
            tr.cancelled = true;
            snap.owner_notes.remove(&nid);
            if method != "Abort" {
                return Ok(TradeActionOutcome::UndockedCancelled(tr));
            }
            return Ok(TradeActionOutcome::Ok(tr));
        }

        match method {
            "List" => {
                custom_reply = Some(build_trade_list_rep(ctx, snap, &tr));
            }
            "GetSelfInvItem" | "GetItem" => {
                custom_reply = Some(build_trade_self_inv_item(ctx, snap, char_id, &tr));
            }
            "GetCapacity" => {
                let used_volume: f64 = tr
                    .items_a
                    .iter()
                    .chain(tr.items_b.iter())
                    .filter_map(|&(iid, qty)| {
                        snap.items
                            .get(&iid)
                            .and_then(|it| ctx.sde.types.get(&it.type_id))
                            .map(|t| t.volume * f64::from(qty))
                    })
                    .sum();
                custom_reply = Some(PyRep::keyval([
                    ("capacity", PyRep::Real(1_000_000_000.0)),
                    ("used", PyRep::Real(used_volume)),
                ]));
            }
            "Abort" => {
                tr.cancelled = true;
                snap.owner_notes.remove(&nid);
            }
            "AddItem" => {
                let item_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
                let qty_opt = args
                    .get(1)
                    .or_else(|| kwargs.get("qty"))
                    .and_then(|a| a.as_i64());
                stage_trade_item_in_snap(
                    snap,
                    char_id,
                    session.ship_id,
                    is_a,
                    &mut tr,
                    item_id,
                    qty_opt,
                )?;
                tr.accept_a = false;
                tr.accept_b = false;
                save_json_note(snap, nid, -73, tr.trade_id, format!("trade:{}", tr.trade_id), &tr, now);
                added_item_ids.push(item_id);
            }
            "Add" => {
                let item_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
                let qty_opt = kwargs
                    .get("qty")
                    .or_else(|| args.get(2))
                    .and_then(|a| a.as_i64());
                stage_trade_item_in_snap(
                    snap,
                    char_id,
                    session.ship_id,
                    is_a,
                    &mut tr,
                    item_id,
                    qty_opt,
                )?;
                tr.accept_a = false;
                tr.accept_b = false;
                save_json_note(snap, nid, -73, tr.trade_id, format!("trade:{}", tr.trade_id), &tr, now);
                added_item_ids.push(item_id);
            }
            "MultiAdd" => {
                let ids: Vec<i64> = args
                    .first()
                    .and_then(extract_trade_seq)
                    .map(|seq| seq.iter().filter_map(|v| v.as_i64()).collect())
                    .unwrap_or_default();
                for &item_id in &ids {
                    stage_trade_item_in_snap(
                        snap,
                        char_id,
                        session.ship_id,
                        is_a,
                        &mut tr,
                        item_id,
                        None,
                    )?;
                    added_item_ids.push(item_id);
                }
                if !ids.is_empty() {
                    tr.accept_a = false;
                    tr.accept_b = false;
                    save_json_note(snap, nid, -73, tr.trade_id, format!("trade:{}", tr.trade_id), &tr, now);
                }
            }
            "OfferMoney" => {
                let isk = args.first().and_then(|a| a.as_f64()).unwrap_or(0.0);
                if !isk.is_finite() || isk < 0.0 {
                    return Err(rpc_err("InvalidArgument", "Offered ISK must be non-negative"));
                }
                let cents = if isk > 0.0 {
                    super::wallet_ledger::parse_transfer_isk_cents(isk)?
                } else {
                    IskCents(0)
                };
                let bal = snap.characters.get(&char_id).map(|c| c.balance).unwrap_or(IskCents(0));
                if bal.0 < cents.0 {
                    return Err(rpc_err("NotEnoughMoney", "Insufficient ISK for trade offer"));
                }
                if is_a {
                    tr.money_a_cents = cents.0;
                } else {
                    tr.money_b_cents = cents.0;
                }
                tr.accept_a = false;
                tr.accept_b = false;
                save_json_note(snap, nid, -73, tr.trade_id, format!("trade:{}", tr.trade_id), &tr, now);
            }
            "MakeOffer" => {
                let mut manifest_mismatch = false;
                let accept = match args.first() {
                    Some(rep)
                        if matches!(
                            rep,
                            PyRep::KeyVal(_)
                                | PyRep::Dict(_)
                                | PyRep::ObjectEx { .. }
                                | PyRep::Object { .. }
                        ) =>
                    {
                        if validate_trade_manifest(rep, &tr) {
                            true
                        } else {
                            manifest_mismatch = true;
                            false
                        }
                    }
                    Some(rep) => rep.as_bool().unwrap_or(true),
                    None => true,
                };
                if manifest_mismatch {
                    tr.accept_a = false;
                    tr.accept_b = false;
                    manifest_error = true;
                    save_json_note(snap, nid, -73, tr.trade_id, format!("trade:{}", tr.trade_id), &tr, now);
                } else {
                    if is_a {
                        tr.accept_a = accept;
                    } else {
                        tr.accept_b = accept;
                    }
                    if tr.accept_a && tr.accept_b {
                        let bal_a = snap.characters.get(&tr.char_a).map(|c| c.balance.0).unwrap_or(0);
                        let bal_b = snap.characters.get(&tr.char_b).map(|c| c.balance.0).unwrap_or(0);
                        if bal_a < tr.money_a_cents || bal_b < tr.money_b_cents {
                            return Err(rpc_err("NotEnoughMoney", "Participant lacks ISK to complete trade"));
                        }
                        verify_party_items_for_completion(snap, tr.char_a, tr.station_id, tr.trade_id, &tr.items_a)?;
                        verify_party_items_for_completion(snap, tr.char_b, tr.station_id, tr.trade_id, &tr.items_b)?;
                        transfer_party_items_in_snap(
                            snap,
                            tr.char_a,
                            tr.char_b,
                            tr.station_id,
                            &tr.items_a,
                            &mut item_diffs,
                        )?;
                        transfer_party_items_in_snap(
                            snap,
                            tr.char_b,
                            tr.char_a,
                            tr.station_id,
                            &tr.items_b,
                            &mut item_diffs,
                        )?;
                        let net_to_b = tr.money_a_cents.checked_sub(tr.money_b_cents).ok_or_else(|| {
                            rpc_err("Overflow", "Trade ISK delta overflow")
                        })?;
                        if net_to_b != 0 {
                            if let Some(ca) = snap.characters.get_mut(&tr.char_a) {
                                ca.balance = IskCents(ca.balance.0.checked_sub(net_to_b).ok_or_else(|| {
                                    rpc_err("Overflow", "Wallet balance overflow during trade")
                                })?);
                                let ba = ca.balance;
                                snap.append_journal(
                                    tr.char_a,
                                    "PlayerTrading",
                                    IskCents(net_to_b.abs()),
                                    ba,
                                    format!("Direct station trade {} with {}", tr.trade_id, tr.char_b),
                                );
                            }
                            if let Some(cb) = snap.characters.get_mut(&tr.char_b) {
                                cb.balance = IskCents(cb.balance.0.checked_add(net_to_b).ok_or_else(|| {
                                    rpc_err("Overflow", "Wallet balance overflow during trade")
                                })?);
                                let bb = cb.balance;
                                snap.append_journal(
                                    tr.char_b,
                                    "PlayerTrading",
                                    IskCents(net_to_b.abs()),
                                    bb,
                                    format!("Direct station trade {} with {}", tr.trade_id, tr.char_a),
                                );
                            }
                        }
                        tr.completed = true;
                        snap.owner_notes.remove(&nid);
                    } else {
                        save_json_note(snap, nid, -73, tr.trade_id, format!("trade:{}", tr.trade_id), &tr, now);
                    }
                }
            }
            _ => {}
        }
        Ok(TradeActionOutcome::Ok(tr))
    });
    match res {
        Ok(TradeActionOutcome::ClosedStale) => {
            if trade_id > 0 {
                ctx.release_bound_objects_for_object("trademgr", trade_id);
            }
            Some(Err(rpc_err("CustomInfo", "Trade session is already closed")))
        }
        Ok(TradeActionOutcome::UndockedCancelled(tr)) => {
            ctx.release_bound_objects_for_object("trademgr", tr.trade_id);
            for party in [tr.char_a, tr.char_b] {
                ctx.emit_typed(
                    NotificationTarget::Character(party),
                    crate::router::notify_registry::OnTradeCancel {
                        container_id: tr.trade_id,
                    },
                );
            }
            Some(Err(rpc_err(
                "NotDockedAtStation",
                "Both trade participants must remain docked at the trade station",
            )))
        }
        Ok(TradeActionOutcome::Ok(tr)) => {
            let mut completed_trade_items: Vec<PyRep> = Vec::new();
            if tr.completed {
                for (_fallback_char, pre, post) in item_diffs {
                    if let Some(ref p) = post {
                        if pre.as_ref().is_none_or(|pr| pr.owner_id != p.owner_id) {
                            completed_trade_items.push(trade_item_to_keyval(ctx, p));
                        }
                    }
                }
                let mut traded_ids = Vec::new();
                for &(iid, _) in tr.items_a.iter().chain(tr.items_b.iter()) {
                    let _ = crate::services::combat_crimewatch::combat_wrecks_killmails::void_ship_insurance_contract(ctx, iid);
                    traded_ids.push(iid);
                }
                if !traded_ids.is_empty() {
                    crate::services::quasar_cosmetics_live::strip_ship_cosmetics_for_ships(&ctx.db, &traded_ids);
                }
            }
            for party in [tr.char_a, tr.char_b] {
                match method {
                    "Abort" => {
                        ctx.emit_typed(
                            NotificationTarget::Character(party),
                            crate::router::notify_registry::OnTradeCancel {
                                container_id: tr.trade_id,
                            },
                        );
                    }
                    "OfferMoney" => {
                        ctx.emit_typed(
                            NotificationTarget::Character(party),
                            crate::router::notify_registry::OnTradeOfferReset {
                                container_id: tr.trade_id,
                                manifest_error: false,
                            },
                        );
                        ctx.emit_typed(
                            NotificationTarget::Character(party),
                            crate::router::notify_registry::OnTradeMoneyOffer {
                                container_id: tr.trade_id,
                                money: [
                                    IskCents(tr.money_a_cents).to_wire_f64(),
                                    IskCents(tr.money_b_cents).to_wire_f64(),
                                ],
                            },
                        );
                    }
                    "AddItem" | "Add" | "MultiAdd" => {
                        ctx.emit_typed(
                            NotificationTarget::Character(party),
                            crate::router::notify_registry::OnTradeOfferReset {
                                container_id: tr.trade_id,
                                manifest_error: false,
                            },
                        );
                        ctx.emit_typed(
                            NotificationTarget::Character(party),
                            crate::router::notify_registry::OnTradeOffer {
                                container_id: tr.trade_id,
                                state: [tr.accept_a, tr.accept_b],
                            },
                        );
                        if party != char_id && !added_item_ids.is_empty() {
                            crate::services::notify_emitters_skills_trade_godma::emit_priming_needed_for_trade_items(
                                ctx,
                                party,
                                &added_item_ids,
                            );
                        }
                    }
                    "MakeOffer" => {
                        if manifest_error {
                            ctx.emit_typed(
                                NotificationTarget::Character(party),
                                crate::router::notify_registry::OnTradeOfferReset {
                                    container_id: tr.trade_id,
                                    manifest_error: true,
                                },
                            );
                        }
                        ctx.emit_typed(
                            NotificationTarget::Character(party),
                            crate::router::notify_registry::OnTradeOffer {
                                container_id: tr.trade_id,
                                state: [tr.accept_a, tr.accept_b],
                            },
                        );
                        if tr.completed {
                            ctx.emit_typed(
                                NotificationTarget::Character(party),
                                crate::router::notify_registry::OnTradeComplete {
                                    container_id: tr.trade_id,
                                    items: PyRep::List(completed_trade_items.clone()),
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
            if tr.completed || tr.cancelled {
                ctx.release_bound_objects_for_object("trademgr", tr.trade_id);
            }
            Some(Ok(custom_reply.unwrap_or_else(|| {
                PyRep::keyval([
                    ("tradeContainerID", PyRep::Integer(tr.trade_id)),
                    ("myAccept", PyRep::Bool(tr.accept_a)),
                    ("herAccept", PyRep::Bool(tr.accept_b)),
                    ("myMoney", PyRep::Real(IskCents(tr.money_a_cents).to_wire_f64())),
                    ("herMoney", PyRep::Real(IskCents(tr.money_b_cents).to_wire_f64())),
                    ("completed", PyRep::Bool(tr.completed)),
                    ("cancelled", PyRep::Bool(tr.cancelled)),
                ])
            })))
        }
        Err(e) => Some(Err(e)),
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_trademgr_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    _service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move {
        let res = handle_trademgr_rpc(ctx, session, bound_entry, method, args, kwargs);
        if matches!(&res, Some(Ok(_))) && matches!(method, "List" | "Add" | "MultiAdd") {
            crate::services::space_destiny::space_nav_travel::post_inventory_fitting_hook(
                ctx,
                session,
                bound_entry,
                method,
                args,
            )
            .await;
        }
        res
    })
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("storeManager", "get_categories", RpcDispatchHandler::Sync(handle)),
    rpc_entry("storeManager", "GetCategories", RpcDispatchHandler::Sync(handle)),
    rpc_entry("storeManager", "get_products", RpcDispatchHandler::Sync(handle)),
    rpc_entry("storeManager", "GetProducts", RpcDispatchHandler::Sync(handle)),
    rpc_entry("storeManager", "get_offers", RpcDispatchHandler::Sync(handle)),
    rpc_entry("storeManager", "can_purchase_offer", RpcDispatchHandler::Sync(handle)),
    rpc_entry("storeManager", "buy_offer", RpcDispatchHandler::Sync(handle)),
    rpc_entry("trademgr", "List", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "GetSelfInvItem", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "GetItem", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "GetCapacity", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "AddItem", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "Add", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "MultiAdd", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "OfferMoney", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "MakeOffer", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
    rpc_entry("trademgr", "Abort", RpcDispatchHandler::BoundAsync(dispatch_trademgr_rpc)),
];

#[cfg(test)]
#[path = "wallet_services_ext_tests.rs"]
mod wallet_services_ext_tests;

