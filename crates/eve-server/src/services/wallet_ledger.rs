//! `wallet_ledger` — corporation wallet transfers, the wallet journal (`account.GetTransactions`),
//! market transaction history (`marketProxy.CharGetTransactions` / `CorpGetTransactions`) and PLEX
//! Vault deposits (`invbroker.DepositPlexToVault`).
//!
//! Call shapes follow the V24 client bytecode:
//! - `account.GiveCashFromCorpAccount(toID, amount, fromAccountKey, toAccountKey=..., reason=...)`
//!   (`eve/client/script/ui/shared/neocom/wallet/transferMoneyWnd.pyj`)
//! - `account.GetTransactions(accountKey, year, month, isCorp)` (`ui/services/accountsvc.pyj`)
//! - `marketProxy.CharGetTransactions(fromDate)`, `CorpGetTransactions(fromDate, accountKey)`
//!   (`ui/shared/marketSvc.pyj`)
//! - `invbroker.DepositPlexToVault(locationID, itemID, quantity, invoiceType)`
//!   (`ui/shared/inventory/plexVault.pyj`)

#![forbid(unsafe_code)]

use super::market_contracts::PLEX_TYPE_ID;
use crate::router::{NotificationTarget, RpcArgs, ServerContext};
use eve_db::corp_roles;
use eve_db::ledger::{ref_types, JournalContext, JournalEntryInput, JournalMeta, ACCOUNTING_KEY_CASH};
use eve_db::{InventoryFlag, IskCents};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, DBRowDescriptor, DbColumnType, PyRep};
use std::collections::HashMap;

fn rpc_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError { code: code.into(), message: message.into(), client_error: None }
}

/// Windows FILETIME (100 ns ticks since 1601-01-01) for a unix timestamp.
fn filetime(unix: u64) -> i64 {
    (unix as i64 + 11_644_473_600) * 10_000_000
}

fn unix_from_filetime(ft: i64) -> u64 {
    (ft / 10_000_000 - 11_644_473_600).max(0) as u64
}

/// (year, month) of a unix timestamp in UTC.
fn year_month(unix: u64) -> (i64, i64) {
    // Days since 1970-01-01 -> civil date (Howard Hinnant's algorithm).
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m)
}

/// Divisions 1..=7 map to account keys 1000..=1006 (`appConst.accountingKeyCash..Cash7`).
fn division_of(account_key: i64) -> Option<u8> {
    (1000..=1006).contains(&account_key).then(|| (account_key - 999) as u8)
}

/// Maximum UTF-8 character count permitted in caller-supplied wallet transfer memos.
pub(crate) const MAX_WALLET_REASON_CHARS: usize = 256;
/// Maximum UTF-8 byte count permitted in caller-supplied wallet transfer memos.
pub(crate) const MAX_WALLET_REASON_BYTES: usize = 512;

/// Validates that a floating-point ISK transfer amount converts to at least one whole cent (`0.01` ISK).
pub(crate) fn parse_transfer_isk_cents(amount_isk: f64) -> Result<IskCents, BridgeRpcError> {
    let amount = IskCents::from_f64_isk(amount_isk);
    if amount.0 <= 0 {
        return Err(rpc_err(
            "InvalidArgument",
            format!("Transfer amount must be at least 0.01 ISK (got {amount_isk})"),
        ));
    }
    Ok(amount)
}

/// Extracts and validates an optional wallet transfer memo string within character and byte caps.
pub(crate) fn extract_wallet_reason<'a>(
    rpc: &RpcArgs<'a>,
    idx: usize,
) -> Result<&'a str, BridgeRpcError> {
    Ok(rpc
        .opt_str_max(idx, "reason", MAX_WALLET_REASON_CHARS, MAX_WALLET_REASON_BYTES)?
        .unwrap_or(""))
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
        ("account", "GiveCashFromCorpAccount") => {
            if args.len() == 3 && matches!(args.get(2), Some(PyRep::Real(_))) && matches!(args.get(0), Some(PyRep::Integer(1..=7))) {
                None
            } else {
                Some(handle_give_cash_from_corp(ctx, session, args, kwargs))
            }
        }
        ("account", "GetTransactions") => Some(handle_get_journal(ctx, session, args)),
        ("account", "GetEntryTypes") => Some(handle_get_entry_types()),
        ("marketProxy", "CharGetTransactions") => {
            Some(handle_market_transactions(ctx, session, args, false))
        }
        ("marketProxy", "CorpGetTransactions") => {
            Some(handle_market_transactions(ctx, session, args, true))
        }
        ("invbroker", "DepositPlexToVault") => Some(handle_deposit_plex(ctx, session, args, kwargs)),
        ("invbroker", "WithdrawPlexFromVault") => {
            Some(handle_withdraw_plex(ctx, session, args, kwargs))
        }
        _ => None,
    }
}

fn handle_give_cash_from_corp(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    give_cash_from_corp(ctx, session, args, kwargs)
}

fn handle_get_journal(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    get_journal(ctx, session, args)
}

/// Canonical wallet journal entry types exposed to both Macho (`account.GetEntryTypes`)
/// and Quasar (`eve.accounting.entrytype.GetAllRequest`).
pub(crate) const JOURNAL_ENTRY_TYPES: &[(i32, &str, &str)] = &[
    (0, "Undefined", "Undefined"),
    (1, "Player Trading", "Direct trade between players"),
    (eve_db::ledger::ref_types::MARKET_TRANSACTION, "Market Transaction", "Market buy or sell transaction"),
    (eve_db::ledger::ref_types::PLAYER_DONATION, "Player Donation", "Direct ISK transfer between players"),
    (17, "Bounty Prize", "NPC bounty payout"),
    (eve_db::ledger::ref_types::INSURANCE, "Insurance", "Insurance payout"),
    (33, "Agent Mission Reward", "Agent mission reward"),
    (34, "Agent Mission Time Bonus Reward", "Agent mission time bonus reward"),
    (eve_db::ledger::ref_types::CORPORATION_ACCOUNT_WITHDRAWAL, "Corporation Account Withdrawal", "Corporation wallet transfer"),
    (eve_db::ledger::ref_types::MARKET_ESCROW, "Market Escrow", "Market order buy escrow"),
    (eve_db::ledger::ref_types::BROKER_FEE, "Brokers Fee", "Market broker fee"),
    (eve_db::ledger::ref_types::TRANSACTION_TAX, "Transaction Tax", "Market sales tax"),
    (56, "Manufacturing", "Industry job installation and facility fee"),
    (eve_db::ledger::ref_types::CONTRACT_COLLATERAL, "Contract Collateral", "Contract courier collateral"),
    (eve_db::ledger::ref_types::CONTRACT_REWARD, "Contract Reward", "Contract courier reward"),
    (eve_db::ledger::ref_types::CONTRACT_PRICE, "Contract Price", "Contract item exchange price"),
    (eve_db::ledger::ref_types::CONTRACT_BROKERS_FEE, "Contract Brokers Fee", "Contract broker fee"),
    (85, "Bounty Prizes", "Solar system bounty prize payout"),
];

fn handle_get_entry_types() -> Result<PyRep, BridgeRpcError> {
    use eve_proto::{DBRowDescriptor, DbColumnType};

    let descriptor = DBRowDescriptor::new([
        ("entryTypeID", DbColumnType::I4),
        ("entryTypeName", DbColumnType::WStr),
        ("entryTypeNameID", DbColumnType::I4),
        ("description", DbColumnType::WStr),
    ]);
    let rows = JOURNAL_ENTRY_TYPES
        .iter()
        .map(|&(id, name, desc)| {
            vec![
                PyRep::Integer(i64::from(id)),
                PyRep::String(name.to_string()),
                PyRep::None,
                PyRep::String(desc.to_string()),
            ]
        })
        .collect();
    Ok(descriptor.build_crowset(rows))
}

fn handle_market_transactions(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    is_corp: bool,
) -> Result<PyRep, BridgeRpcError> {
    market_transactions(ctx, session, args, is_corp)
}

fn handle_deposit_plex(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    deposit_plex(ctx, session, args, kwargs)
}

fn handle_withdraw_plex(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    withdraw_plex(ctx, session, args, kwargs)
}

fn give_cash_from_corp(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::new(args, kwargs);
    let to_id = rpc.req_positive_i64(0, "toID")?;
    let amount_isk = rpc.req_positive_f64(1, "amount")?;
    let from_key = rpc.opt_i64(2, "fromAccountKey")?.unwrap_or(0);
    let to_key = rpc.opt_i64(3, "toAccountKey")?.filter(|k| *k != 0);
    let reason = extract_wallet_reason(&rpc, 4)?;
    let from_div = division_of(from_key)
        .ok_or_else(|| rpc_err("InvalidAccountKey", format!("fromAccountKey {from_key} is not a corp wallet division")))?;
    let amount = parse_transfer_isk_cents(amount_isk)?;
    let reason = reason.to_string();
    let now = ctx.now_unix();
    ctx.db.try_with_mut_snapshot(|snap| {
        let corp_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .ok_or_else(|| rpc_err("CharacterNotFound", "character not found"))?;
        if !snap.corporations.contains_key(&corp_id) {
            return Err(rpc_err("CorporationNotFound", format!("Corporation {corp_id} not found")));
        }
        let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(corp_id, char_id, None, now);
        let take_role = corp_roles::ROLE_ACCOUNT_CAN_TAKE[(from_div - 1) as usize];
        if !is_ceo
            && !corp_roles::has_role(eff_roles, corp_roles::ROLE_DIRECTOR)
            && !corp_roles::has_role(eff_roles, take_role)
        {
            return Err(rpc_err(
                "CrpAccessDenied",
                format!("Withdrawing from wallet division {from_div} requires Director or Account Take {from_div}"),
            ));
        }
        let corp = snap
            .corporations
            .get_mut(&corp_id)
            .ok_or_else(|| rpc_err("CorporationNotFound", format!("Corporation {corp_id} not found")))?;
        let new_from = corp
            .debit_division(from_div, amount)
            .ok_or_else(|| rpc_err("NotEnoughMoney", "Insufficient funds in the source wallet division"))?;
        let internal = to_id == corp_id;
        let (rid, rkey, rbal): (i64, i32, IskCents) = if internal {
            let to_div = to_key
                .and_then(division_of)
                .ok_or_else(|| rpc_err("InvalidAccountKey", "toAccountKey required for a division transfer"))?;
            let nb = corp.credit_division(to_div, amount);
            (corp_id, to_div as i32 + 999, nb)
        } else if let Some(ch) = snap.characters.get_mut(&to_id) {
            ch.balance = ch.balance.checked_add(amount).unwrap_or(ch.balance);
            (to_id, ACCOUNTING_KEY_CASH, ch.balance)
        } else if let Some(other) = snap.corporations.get_mut(&to_id) {
            let mw = other.credit_division(1, amount);
            (to_id, ACCOUNTING_KEY_CASH, mw)
        } else {
            return Err(rpc_err("InvalidRecipient", format!("Recipient {to_id} not found")));
        };
        let desc = if reason.is_empty() { format!("Corporation transfer by {char_id}") } else { reason.clone() };
        let meta = JournalMeta::new(ref_types::CORPORATION_ACCOUNT_WITHDRAWAL, corp_id, to_id, now)
            .with_context(JournalContext::Character, char_id);
        snap.append_journal_entry(JournalEntryInput {
            owner_id: corp_id,
            entry_type: "CorporationAccountWithdrawal",
            amount: IskCents(-amount.0),
            balance_after: new_from,
            reason: desc.clone(),
            meta: meta.clone().with_account_key(from_key as i32),
        });
        snap.append_journal_entry(JournalEntryInput {
            owner_id: rid,
            entry_type: "CorporationAccountWithdrawal",
            amount,
            balance_after: rbal,
            reason: desc,
            meta: meta.with_account_key(rkey),
        });
        Ok(())
    })?;
    Ok(PyRep::None)
}

fn get_journal(ctx: &ServerContext, session: &SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::positional(args);
    let account_key = rpc.opt_i32(0, "accountKey")?.unwrap_or(ACCOUNTING_KEY_CASH);
    let year = rpc.opt_i64(1, "year")?;
    let month = rpc.opt_i64(2, "month")?;
    let is_corp = rpc.opt_bool(3, "isCorp")?.unwrap_or(false);
    let now = ctx.now_unix();
    let rows = ctx.db.with_snapshot(|snap| -> Result<Vec<Vec<PyRep>>, BridgeRpcError> {
        let owner = if is_corp {
            let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
            if !snap.corporations.contains_key(&corp_id) {
                return Err(rpc_err("CorporationNotFound", "no corporation"));
            }
            let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(corp_id, char_id, None, now);
            let div_take = division_of(i64::from(account_key))
                .map(|div| corp_roles::ROLE_ACCOUNT_CAN_TAKE[(div - 1) as usize])
                .unwrap_or(0);
            let allowed_mask = corp_roles::ROLE_DIRECTOR
                | corp_roles::ROLE_ACCOUNTANT
                | corp_roles::ROLE_JUNIOR_ACCOUNTANT
                | div_take;
            if !is_ceo && (eff_roles & allowed_mask) == 0 {
                return Err(rpc_err(
                    "CrpAccessDenied",
                    "Corporation journal requires Director, Accountant, Junior Accountant, or Account Take for the division",
                ));
            }
            corp_id
        } else {
            char_id
        };
        Ok(snap
            .wallet_journal
            .iter()
            .rev()
            .filter(|j| j.character_id == owner)
            .filter_map(|j| snap.wallet_journal_meta.get(&j.entry_id).map(|m| (j, m)))
            .filter(|(_, m)| m.account_key == account_key)
            .filter(|(_, m)| {
                let (y, mo) = year_month(m.date_unix);
                year.map_or(true, |v| v == y) && month.map_or(true, |v| v == mo)
            })
            .map(|(j, m)| {
                let reference_id = if m.ref_type_id == ref_types::INSURANCE && m.context != JournalContext::Type {
                    670
                } else {
                    m.context_id
                };
                vec![
                    PyRep::Integer(j.entry_id),
                    PyRep::Integer(filetime(m.date_unix)),
                    PyRep::Integer(reference_id),
                    PyRep::Integer(m.ref_type_id as i64),
                    PyRep::Integer(m.first_party_id),
                    PyRep::Integer(m.second_party_id),
                    PyRep::Integer(m.account_key as i64),
                    PyRep::Real(j.amount.to_wire_f64()),
                    PyRep::Real(j.balance_after.to_wire_f64()),
                    PyRep::String(j.reason.clone()),
                ]
            })
            .collect())
    })?;
    let descriptor = DBRowDescriptor::new([
        ("transactionID", DbColumnType::I8),
        ("transactionDate", DbColumnType::FileTime),
        ("referenceID", DbColumnType::I8),
        ("entryTypeID", DbColumnType::I4),
        ("ownerID1", DbColumnType::I8),
        ("ownerID2", DbColumnType::I8),
        ("accountKey", DbColumnType::I4),
        ("amount", DbColumnType::R8),
        ("balance", DbColumnType::R8),
        ("description", DbColumnType::WStr),
    ]);
    Ok(descriptor.build_crowset(rows))
}

fn market_transactions(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    corp: bool,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::positional(args);
    let from_unix = rpc.opt_i64(0, "fromDate")?.map(unix_from_filetime).unwrap_or(0);
    let corp_key = if corp { rpc.opt_i32(1, "accountKey")?.unwrap_or(1000) } else { ACCOUNTING_KEY_CASH };
    let now = ctx.now_unix();
    let rows = ctx.db.with_snapshot(|snap| -> Result<Vec<Vec<PyRep>>, BridgeRpcError> {
        let owner = if corp {
            let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
            if !snap.corporations.contains_key(&corp_id) {
                return Err(rpc_err("CorporationNotFound", "no corporation"));
            }
            let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(corp_id, char_id, None, now);
            let div_take = division_of(i64::from(corp_key))
                .map(|div| corp_roles::ROLE_ACCOUNT_CAN_TAKE[(div - 1) as usize])
                .unwrap_or(0);
            let allowed_mask = corp_roles::ROLE_DIRECTOR
                | corp_roles::ROLE_ACCOUNTANT
                | corp_roles::ROLE_JUNIOR_ACCOUNTANT
                | corp_roles::ROLE_TRADER
                | div_take;
            if !is_ceo && (eff_roles & allowed_mask) == 0 {
                return Err(rpc_err(
                    "CrpAccessDenied",
                    "Corporation transactions require Director, Accountant, Junior Accountant, Trader, or Account Take for the division",
                ));
            }
            corp_id
        } else {
            char_id
        };
        Ok(snap
            .market_transactions
            .values()
            .rev()
            .filter(|t| t.date_unix >= from_unix)
            .filter(|t| {
                (t.buyer_id == owner && t.buyer_account_key == corp_key)
                    || (t.seller_id == owner && t.seller_account_key == corp_key)
            })
            .map(|t| {
                vec![
                    PyRep::Integer(t.transaction_id),
                    PyRep::Integer(filetime(t.date_unix)),
                    PyRep::Integer(t.type_id as i64),
                    PyRep::Integer(t.quantity),
                    PyRep::Real(t.price.to_wire_f64()),
                    PyRep::Integer(t.location_id),
                    PyRep::Integer(t.buyer_id),
                    PyRep::Integer(t.seller_id),
                    PyRep::Integer(corp_key as i64),
                    PyRep::Integer(t.buyer_account_key as i64),
                    PyRep::Integer(t.seller_account_key as i64),
                    PyRep::Integer(t.journal_ref_id),
                ]
            })
            .collect())
    })?;
    let descriptor = DBRowDescriptor::new([
        ("transactionID", DbColumnType::I8),
        ("transactionDate", DbColumnType::FileTime),
        ("typeID", DbColumnType::I4),
        ("quantity", DbColumnType::I4),
        ("price", DbColumnType::R8),
        ("stationID", DbColumnType::I8),
        ("buyerID", DbColumnType::I8),
        ("sellerID", DbColumnType::I8),
        ("accountID", DbColumnType::I8),
        ("buyerAccountID", DbColumnType::I4),
        ("sellerAccountID", DbColumnType::I4),
        ("journalRefID", DbColumnType::I8),
    ]);
    Ok(descriptor.build_crowset(rows))
}

#[derive(Default)]
struct DepositPlexOutcome {
    entity_id: i64,
    user_id: u64,
    tx_id: u64,
    rem_plex: i64,
    qty: i64,
}

fn deposit_plex_inner(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    args: &[PyRep],
) -> Result<DepositPlexOutcome, BridgeRpcError> {
    let rpc = RpcArgs::positional(args);
    let location_id = rpc.req_positive_i64(0, "locationID")?;
    let item_id = rpc.req_positive_i64(1, "itemID")?;
    let qty = rpc.req_positive_i64(2, "quantity")?;
    let Ok(qty_i32) = i32::try_from(qty) else {
        return Err(rpc_err("InvalidArgument", "quantity exceeds stack limit"));
    };
    let docked = session.station_id.or(session.structure_id);
    if docked != Some(location_id) {
        return Err(rpc_err("NotDockedAtLocation", "PLEX can only be deposited from the hangar you are docked in"));
    }
    if ctx.db.with_snapshot(|snap| snap.is_item_in_alsc_lock(item_id)) {
        return Err(rpc_err("ItemLocked", "PLEX item is locked in an Audit Log Secure Container"));
    }
    ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(persisted_dock) = snap
            .characters
            .get(&char_id)
            .and_then(|c| c.station_id.or(c.structure_id))
        {
            if persisted_dock != location_id {
                return Err(rpc_err(
                    "NotDockedAtLocation",
                    "Character is not physically docked at this location",
                ));
            }
        }
        let item = snap.items.get(&item_id).cloned().ok_or_else(|| rpc_err("ItemNotFound", "item not found"))?;
        if snap.is_item_locked_in_contract_or_job(item_id) {
            return Err(rpc_err(
                "ItemLocked",
                "PLEX item is escrowed in an active contract, job, direct trade, or HyperNet raffle",
            ));
        }
        let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        if ext.asset_safety_wraps.values().any(|w| {
            !w.retrieval_fee_paid
                && (w.wrap_id == item_id
                    || w.wrap_id == item.location_id
                    || w.item_ids.contains(&item_id))
        }) {
            return Err(rpc_err("ItemLocked", "PLEX item is sealed inside an Asset Safety wrap"));
        }
        if item.location_id != location_id {
            return Err(rpc_err("ItemNotFound", "PLEX item is not in your hangar at this location"));
        }
        let corp_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        if item.owner_id == char_id {
            if item.flag != InventoryFlag::Hangar {
                return Err(rpc_err("ItemNotFound", "PLEX item is not in your hangar at this location"));
            }
        } else if corp_id > 0 && item.owner_id == corp_id && eve_db::is_corp_hangar_flag(item.flag) {
            crate::services::inventory_bound::validate_corp_source_item_take_access_in_snap(
                ctx, snap, char_id, corp_id, &item,
            )?;
        } else {
            return Err(rpc_err("ItemNotFound", "PLEX item is not in your hangar at this location"));
        }
        if item.type_id != PLEX_TYPE_ID {
            return Err(rpc_err("NotPlex", "only PLEX can be deposited into the PLEX Vault"));
        }
        if item.quantity < qty_i32 {
            return Err(rpc_err("NotEnoughQuantity", "stack has fewer units than requested"));
        }
        let mut opts = eve_db::ConsumeExactOptions::for_character_stack(char_id);
        opts.expected_owner_id = item.owner_id;
        opts.required_location_id = Some(location_id);
        opts.required_flag = Some(item.flag);
        snap.consume_exact_item_quantity(item_id, qty_i32, opts)
            .map_err(|e| rpc_err("ItemLocked", e.to_string()))?;
        let rem_plex = snap.adjust_plex_vault(char_id, qty).ok_or_else(|| rpc_err("VaultError", "vault update failed"))?;
        snap.next_entity_id += 1;
        let tx_id = snap.next_entity_id as u64;
        let user_id = snap.characters.get(&char_id).map(|c| c.user_id).unwrap_or(char_id as u64);
        crate::services::quasar_payment_store::record_plex_transaction(
            snap,
            tx_id,
            user_id,
            qty,
            rem_plex,
            "PLEX Vault Deposit from hangar",
            ctx.now_unix(),
        );
        Ok(DepositPlexOutcome {
            entity_id: snap.next_entity_id,
            user_id,
            tx_id,
            rem_plex,
            qty,
        })
    })
}

fn deposit_plex(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let DepositPlexOutcome {
        entity_id,
        user_id,
        tx_id,
        rem_plex,
        qty,
    } = match deposit_plex_inner(ctx, session, char_id, args) {
            Ok(v) => v,
            Err(e) => {
                if let Some(reference) = kwargs.get("reference").or_else(|| args.get(3)).cloned() {
                    super::notify_emitters_missing::emit_plex_deposit_failed(ctx, char_id, &e.code, reference);
                }
                return Err(e);
            }
        };
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnPlexDeposited {
            reference: entity_id,
        },
    );
    crate::services::quasar_payment_store::emit_balance_changed_notice(
        &ctx.quasar_gateway.pending_notices,
        user_id,
        tx_id,
        qty,
        rem_plex,
        "PLEX Vault Deposit from hangar",
        ctx.now_unix(),
    );
    Ok(PyRep::Integer(entity_id))
}

struct WithdrawPlexOutcome {
    final_item_id: i64,
    user_id: u64,
    tx_id: u64,
    rem_plex: i64,
    qty: i64,
}

impl Default for WithdrawPlexOutcome {
    fn default() -> Self {
        Self {
            final_item_id: 0,
            user_id: 0,
            tx_id: 0,
            rem_plex: 0,
            qty: 0,
        }
    }
}

fn withdraw_plex_inner(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<WithdrawPlexOutcome, BridgeRpcError> {

    let mut qty = kwargs
        .get("quantity")
        .or_else(|| kwargs.get("qty"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let mut location_id_opt = kwargs
        .get("locationID")
        .or_else(|| kwargs.get("location_id"))
        .and_then(|v| v.as_i64());
    let mut flag_opt = kwargs
        .get("flag")
        .or_else(|| kwargs.get("flagID"))
        .and_then(|v| v.as_i64());

    if qty <= 0 {
        if let Some(first_num) = args.first().and_then(|a| a.as_i64()) {
            if let Some(sec_num) = args.get(1).and_then(|a| a.as_i64()) {
                let sec_is_loc = session.station_id == Some(sec_num)
                    || session.structure_id == Some(sec_num)
                    || session.ship_id == Some(sec_num);
                if sec_is_loc || (sec_num > 10_000_000 && first_num <= 10_000_000) {
                    qty = first_num;
                    location_id_opt = Some(sec_num);
                } else {
                    location_id_opt = Some(first_num);
                    qty = sec_num;
                }
                if flag_opt.is_none() {
                    // V24 callers pass `(qty, locationID, invoiceType, flagID[, otherPartyID])`
                    // where `args[2]` is string `InvoiceType` and `args[3]` is `flagID`;
                    // legacy 3-arg callers/tests pass `(qty, locationID, flagID)` at `args[2]`.
                    if args.len() >= 4 {
                        flag_opt = args.get(3).and_then(|a| a.as_i64());
                    } else if args.len() == 3 {
                        flag_opt = args.get(2).and_then(|a| a.as_i64());
                    }
                }
            } else {
                qty = first_num;
            }
        }
    }

    if qty <= 0 {
        return Err(rpc_err("InvalidArgument", "Withdraw quantity must be positive"));
    }
    let qty_i32 = i32::try_from(qty).map_err(|_| {
        rpc_err("InvalidArgument", "Withdraw quantity exceeds maximum stack size (i32::MAX)")
    })?;

    let (target_location, target_flag) = match location_id_opt {
        Some(loc) => {
            let is_docked = session.station_id == Some(loc) || session.structure_id == Some(loc);
            let is_active_ship = session.ship_id == Some(loc);
            if !is_docked && !is_active_ship {
                return Err(rpc_err(
                    "NotDockedAtLocation",
                    "PLEX can only be withdrawn into your current station hangar, structure hangar, or active ship cargo",
                ));
            }
            let fl = flag_opt.map(|f| InventoryFlag::from_u16(f as u16)).unwrap_or_else(|| {
                if is_active_ship {
                    InventoryFlag::Cargo
                } else {
                    InventoryFlag::Hangar
                }
            });
            let valid_flag = (is_docked && fl == InventoryFlag::Hangar)
                || (is_active_ship && fl == InventoryFlag::Cargo);
            if !valid_flag {
                return Err(rpc_err(
                    "InvalidFlag",
                    "PLEX can only be withdrawn into Hangar (4) or Cargo (5)",
                ));
            }
            (loc, fl)
        }
        None => {
            if let Some(st_id) = session.station_id.or(session.structure_id) {
                (st_id, InventoryFlag::Hangar)
            } else if let Some(ship_id) = session.ship_id {
                (ship_id, InventoryFlag::Cargo)
            } else {
                return Err(rpc_err(
                    "NotDockedAtLocation",
                    "PLEX can only be withdrawn into your current station hangar, structure hangar, or active ship cargo",
                ));
            }
        }
    };

    ctx.db.try_with_mut_snapshot(|snap| {
        let vault_bal = snap.plex_vault_balance(char_id);
        if vault_bal < qty {
            return Err(rpc_err(
                "NotEnoughPlex",
                format!("Insufficient PLEX in account vault ({vault_bal} available, {qty} requested)"),
            ));
        }
        let existing_item = snap
            .items
            .values()
            .find(|i| {
                i.owner_id == char_id
                    && i.location_id == target_location
                    && i.flag == target_flag
                    && i.type_id == PLEX_TYPE_ID
                    && !i.singleton
            })
            .map(|i| (i.item_id, i.quantity));
        if let Some((_, cur_q)) = existing_item {
            if cur_q.checked_add(qty_i32).is_none() {
                return Err(rpc_err(
                    "InvalidArgument",
                    "Merged PLEX stack would overflow i32::MAX",
                ));
            }
        }
        let rem_plex = snap.adjust_plex_vault(char_id, -qty)
            .ok_or_else(|| rpc_err("VaultError", "Failed to deduct PLEX from vault"))?;
        snap.next_entity_id += 1;
        let tx_id = snap.next_entity_id as u64;
        let user_id = snap.characters.get(&char_id).map(|c| c.user_id).unwrap_or(char_id as u64);
        crate::services::quasar_payment_store::record_plex_transaction(
            snap,
            tx_id,
            user_id,
            -qty,
            rem_plex,
            "PLEX Vault Withdrawal to hangar",
            ctx.now_unix(),
        );

        let final_item_id = if let Some((eid, _)) = existing_item {
            let it = snap.items.get_mut(&eid).unwrap();
            it.quantity += qty_i32;
            it.version += 1;
            eid
        } else {
            snap.next_entity_id += 1;
            let nid = snap.next_entity_id;
            let new_rec = eve_db::InventoryItemRecord {
                item_id: nid,
                type_id: PLEX_TYPE_ID,
                owner_id: char_id,
                location_id: target_location,
                flag: target_flag,
                quantity: qty_i32,
                singleton: false,
                version: 1,
                ..Default::default()
            };
            snap.items.insert(nid, new_rec);
            nid
        };

        Ok(WithdrawPlexOutcome {
            final_item_id,
            user_id,
            tx_id,
            rem_plex,
            qty,
        })
    })
}

fn withdraw_plex(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let WithdrawPlexOutcome {
        final_item_id,
        user_id,
        tx_id,
        rem_plex,
        qty,
    } = match withdraw_plex_inner(ctx, session, char_id, args, kwargs) {
            Ok(v) => v,
            Err(e) => {
                // `args[3]` is `flagID` (e.g. Hangar=4) on V24 `WithdrawPlexFromVault`, not a caller
                // reference; only explicit `kwargs["reference"]` enables async `OnPlexWithdrawFailed`.
                if let Some(reference) = kwargs.get("reference").cloned() {
                    super::notify_emitters_missing::emit_plex_withdraw_failed(ctx, char_id, &e.code, reference);
                }
                return Err(e);
            }
        };
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnPlexItemAddedToInventory {
            item_id: final_item_id,
            reference: tx_id as i64,
        },
    );
    crate::services::quasar_payment_store::emit_balance_changed_notice(
        &ctx.quasar_gateway.pending_notices,
        user_id,
        tx_id,
        -qty,
        rem_plex,
        "PLEX Vault Withdrawal to hangar",
        ctx.now_unix(),
    );
    // V24 `sellMulti.pyj` and `plexVault.pyj` pass this reply directly to
    // `PlexWithdrawalListener`, which checks `OnPlexItemAddedToInventory.reference == reply`.
    Ok(PyRep::Integer(tx_id as i64))
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle(ctx, session, service, method, args, kwargs)
}

/// Transfers ISK between two distinct corporation wallet divisions (`1..=7`) for the 3-arg
/// `account.GiveCashFromCorpAccount(fromDivision, toDivision, amountISK)` shape.
pub(crate) fn give_cash_between_corp_divisions(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(corp_id) = ctx.db.with_snapshot(|snap| {
        let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, ctx.now_unix());
        (actor.char_in_db && actor.corp_id > 0).then_some(actor.corp_id)
    }) else {
        return Err(BridgeRpcError::new(
            "NoCorporation",
            "Character has no active corporation",
        ));
    };
    let rpc = RpcArgs::new(args, kwargs);
    let from_div_i = rpc
        .req_i64(0, "fromDivision")
        .map_err(|e| BridgeRpcError::new("InvalidTransferDivision", e.message))?;
    let to_div_i = rpc
        .req_i64(1, "toDivision")
        .map_err(|e| BridgeRpcError::new("InvalidTransferDivision", e.message))?;
    let amount_isk = rpc.req_positive_f64(2, "amountISK")?;
    let (Ok(from_div), Ok(to_div)) = (u8::try_from(from_div_i), u8::try_from(to_div_i)) else {
        return Err(BridgeRpcError::new(
            "InvalidTransferDivision",
            "Source and target wallet divisions must be distinct (1..=7)",
        ));
    };
    if from_div == to_div || !(1..=7).contains(&from_div) || !(1..=7).contains(&to_div) {
        return Err(BridgeRpcError::new(
            "InvalidTransferDivision",
            "Source and target wallet divisions must be distinct (1..=7)",
        ));
    }
    let transfer_amount = parse_transfer_isk_cents(amount_isk)?;
    let _ = extract_wallet_reason(&rpc, 3)?;
    let now_unix = ctx.now_unix();
    ctx.db.try_with_mut_snapshot(|snap| {
        let actor = eve_db::CorpActor::resolve_for_corp(
            snap, &ctx.sde, corp_id, char_id, None, now_unix,
        );
        if !snap.corporations.contains_key(&corp_id) {
            return Err(BridgeRpcError::new(
                "CorporationNotFound",
                format!("Corporation {corp_id} not found"),
            ));
        }
        let take_bit = corp_roles::ROLE_ACCOUNT_CAN_TAKE[usize::from(from_div - 1)];
        if !actor.has_any_role(corp_roles::ROLE_DIRECTOR | take_bit) {
            return Err(BridgeRpcError::new(
                "CorpRoleDenied",
                "Transferring between corp wallet divisions requires Director or source wallet division take role",
            ));
        }
        let corp = snap.corporations.get_mut(&corp_id).ok_or_else(|| {
            BridgeRpcError::new(
                "CorporationNotFound",
                format!("Corporation {corp_id} not found"),
            )
        })?;
        corp.ensure_wallet_divisions();
        let source_bal = corp.division_balance(from_div);
        let new_source = source_bal.checked_sub(transfer_amount).ok_or_else(|| {
            BridgeRpcError::new(
                "InsufficientDivisionFunds",
                "Insufficient funds in source wallet division",
            )
        })?;
        corp.set_division_balance(from_div, new_source);
        let new_target = corp.credit_division(to_div, transfer_amount);
        snap.next_entity_id += 2;
        let eid = snap.next_entity_id;
        let reason = format!("Corp wallet division transfer div {from_div} -> div {to_div}");
        snap.corp_wallet_journals
            .entry((corp_id, i64::from(from_div)))
            .or_default()
            .push(eve_db::CorpWalletJournalRecord {
                id: eid - 1,
                date_unix: now_unix,
                ref_type: "corporation_account_withdrawal".into(),
                first_party_id: Some(corp_id),
                second_party_id: Some(corp_id),
                amount: -amount_isk,
                balance: new_source.to_wire_f64(),
                description: reason.clone(),
                reason: Some(reason.clone()),
            });
        snap.corp_wallet_journals
            .entry((corp_id, i64::from(to_div)))
            .or_default()
            .push(eve_db::CorpWalletJournalRecord {
                id: eid,
                date_unix: now_unix,
                ref_type: "corporation_account_withdrawal".into(),
                first_party_id: Some(corp_id),
                second_party_id: Some(corp_id),
                amount: amount_isk,
                balance: new_target.to_wire_f64(),
                description: reason.clone(),
                reason: Some(reason),
            });
        Ok(())
    })?;
    Ok(PyRep::keyval([
        ("fromDivisionID", PyRep::Integer(from_div as i64)),
        ("toDivisionID", PyRep::Integer(to_div as i64)),
        ("transferredISK", PyRep::Real(amount_isk)),
    ]))
}

/// Dispatches `account.GiveCashFromCorpAccount` via [`handle`] and handles the 3-arg
/// division-to-division transfer shape `(1..=7, _, Real)` via [`give_cash_between_corp_divisions`]
/// so the registered `RPCS` entry never returns `None`.
fn dispatch_give_cash_from_corp(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Some(res) = handle(ctx, session, service, method, args, kwargs) {
        return Some(res);
    }
    Some(give_cash_between_corp_divisions(ctx, session, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry(
        "account",
        "GiveCashFromCorpAccount",
        RpcDispatchHandler::Sync(dispatch_give_cash_from_corp),
    ),
    rpc_entry("account", "GetTransactions", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("account", "GetEntryTypes", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("invbroker", "DepositPlexToVault", RpcDispatchHandler::Sync(dispatch_rpc)),
    rpc_entry("invbroker", "WithdrawPlexFromVault", RpcDispatchHandler::Sync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "wallet_ledger_tests.rs"]
mod wallet_ledger_tests;

#[path = "wallet_ledger_cov_unit_tests.rs"]
#[cfg(test)]
mod wallet_ledger_cov_unit_tests;

#[cfg(test)]
mod t3c2_tests {
    use super::*;
    use crate::router::cache_notifications::{
        flush_staged_dispatch_notifications, DispatchScope,
    };
    use crate::router::ServerContext;
    use eve_db::{InventoryFlag, InventoryItemRecord};

    #[tokio::test]
    async fn plex_vault_deposit_and_withdraw_use_commit_projection_without_duplicates() {
        let ctx = ServerContext::new();
        let (char_id, corp_id, station_id) = (90_000_001_i64, 98_000_001_i64, 60_003_760_i64);
        let uid = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
        ctx.db.acquire_online_lock(uid, 93_201, Some(char_id), true, 1_700_000_500).expect("lock");
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(c) = snap.characters.get_mut(&char_id) {
                c.station_id = Some(station_id);
                c.structure_id = None;
                c.corporation_id = corp_id;
            }
            let corp = snap
                .corporations
                .entry(corp_id)
                .or_insert_with(|| eve_db::CorporationRecord::new(corp_id, "Vault Corp", "VLTC", char_id));
            corp.ceo_id = char_id;
            corp.members.insert(char_id);
            snap.items.insert(70_991, InventoryItemRecord {
                item_id: 70_991, type_id: PLEX_TYPE_ID, owner_id: char_id,
                location_id: station_id, flag: InventoryFlag::Hangar, quantity: 50,
                singleton: false, ..Default::default()
            });
            snap.items.insert(70_992, InventoryItemRecord {
                item_id: 70_992, type_id: PLEX_TYPE_ID, owner_id: corp_id,
                location_id: station_id, flag: InventoryFlag::CorpSAG1, quantity: 40,
                singleton: false, ..Default::default()
            });
            let cur = snap.plex_vault_balance(char_id);
            snap.adjust_plex_vault(char_id, -cur);
        });
        let _ = ctx.drain_notifications_for_char(char_id);
        let mut sess = SessionState {
            user_id: Some(uid), character_id: Some(char_id), corporation_id: Some(corp_id),
            solar_system_id: Some(30_000_142), station_id: Some(station_id), ..Default::default()
        };
        let kw = HashMap::new();

        // Personal deposit, corp CorpSAG1 deposit, and withdraw each emit 1 OnItemChange (0 duplicate)
        // exclusively via always-on commit-time projection.
        {
            let scope = std::sync::Arc::new(DispatchScope::new(
                None,
                &*ctx.pending_notifications,
                &ctx.notify_tx,
            ));
            let scoped = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope));
            handle(&scoped, &mut sess, "invbroker", "DepositPlexToVault",
                &[PyRep::Integer(station_id), PyRep::Integer(70_991), PyRep::Integer(5)], &kw)
                .unwrap().unwrap();
            flush_staged_dispatch_notifications(
                Some(scope.as_ref()),
                &*scoped.pending_notifications,
                &scoped.notify_tx,
            );
        }
        let dep_enabled = ctx.drain_notifications_for_char(char_id);
        assert_eq!(dep_enabled.iter().filter(|n| n.event == "OnItemChange").count(), 1);

        {
            let scope = std::sync::Arc::new(DispatchScope::new(
                None,
                &*ctx.pending_notifications,
                &ctx.notify_tx,
            ));
            let scoped = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope));
            handle(&scoped, &mut sess, "invbroker", "DepositPlexToVault",
                &[PyRep::Integer(station_id), PyRep::Integer(70_992), PyRep::Integer(15)], &kw)
                .unwrap().unwrap();
            flush_staged_dispatch_notifications(
                Some(scope.as_ref()),
                &*scoped.pending_notifications,
                &scoped.notify_tx,
            );
        }
        let dep_corp = ctx.drain_notifications_for_char(char_id);
        let corp_item_changes: Vec<_> = dep_corp.iter().filter(|n| n.event == "OnItemChange").collect();
        assert_eq!(corp_item_changes.len(), 1);
        assert_eq!(corp_item_changes[0].id_type, "corpid");

        {
            let scope = std::sync::Arc::new(DispatchScope::new(
                None,
                &*ctx.pending_notifications,
                &ctx.notify_tx,
            ));
            let scoped = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope));
            handle(&scoped, &mut sess, "invbroker", "WithdrawPlexFromVault",
                &[PyRep::Integer(5), PyRep::Integer(station_id)], &kw)
                .unwrap().unwrap();
            flush_staged_dispatch_notifications(
                Some(scope.as_ref()),
                &*scoped.pending_notifications,
                &scoped.notify_tx,
            );
        }
        let wd_enabled = ctx.drain_notifications_for_char(char_id);
        assert_eq!(wd_enabled.iter().filter(|n| n.event == "OnItemChange").count(), 1);
    }
}

