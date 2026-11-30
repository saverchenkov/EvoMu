use super::*;
use crate::cow::{reset_thread_cow_full_touch_for_test, thread_cow_full_touch_for_test};
use crate::persistence::WorldRepository;
use crate::tx_engine::{TxError, TxFaultPlan};
use crate::types::{IskCents, WorldStateSnapshot};
use proptest::prelude::*;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

const ITEM_LOCS: [i64; 5] = [0, 60_003_760, 60_008_494, 100_000_001, 100_000_002];
const ITEM_OWNERS: [i64; 4] = [0, 90_000_001, 90_000_002, 98_000_001];
const ITEM_FLAGS: [InventoryFlag; 5] = [
    InventoryFlag::None,
    InventoryFlag::Hangar,
    InventoryFlag::Cargo,
    InventoryFlag::HiSlot0,
    InventoryFlag::CorpDeliveries,
];
const CHAR_SHIPS: [i64; 5] = [-5, 0, 100_000_001, 100_000_002, 100_000_003];
const CHAR_CORPS: [i64; 4] = [0, 1_000_170, 98_000_001, 98_000_002];

fn make_item(
    map_key: i64,
    record_item_id: i64,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id: record_item_id,
        type_id: 34,
        owner_id,
        location_id,
        flag,
        quantity,
        singleton: false,
        version: 1,
        ..Default::default()
    }
}

fn make_char(
    map_key: i64,
    record_char_id: i64,
    active_ship_id: i64,
    corporation_id: i64,
) -> CharacterRecord {
    CharacterRecord {
        character_id: record_char_id,
        user_id: (map_key.abs() as u64).max(1),
        name: format!("Pilot-{map_key}"),
        corporation_id,
        active_ship_id,
        balance: IskCents(1_000),
        version: 1,
        ..Default::default()
    }
}

struct TestTempDir(std::path::PathBuf);

impl TestTempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "evomu_indexed_tables_{tag}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test tempdir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn verify_item_table_against_reference(
    table: &IndexedItemTable,
    reference: &BTreeMap<i64, InventoryItemRecord>,
) {
    table.assert_indexes_consistent();
    assert_eq!(table.len(), reference.len());
    assert_eq!(table.is_empty(), reference.is_empty());

    let actual_rows: Vec<(i64, InventoryItemRecord)> =
        table.iter().map(|(&k, v)| (k, v.clone())).collect();
    let expected_rows: Vec<(i64, InventoryItemRecord)> =
        reference.iter().map(|(&k, v)| (k, v.clone())).collect();
    assert_eq!(actual_rows, expected_rows);

    for &loc in &ITEM_LOCS {
        let actual_ids: Vec<i64> = table.ids_in_location(loc).collect();
        let expected_ids: Vec<i64> = reference
            .iter()
            .filter(|(_, r)| r.location_id == loc)
            .map(|(&k, _)| k)
            .collect();
        assert_eq!(actual_ids, expected_ids, "ids_in_location({loc}) mismatch");

        let actual_recs: Vec<InventoryItemRecord> =
            table.items_in_location(loc).cloned().collect();
        let expected_recs: Vec<InventoryItemRecord> = reference
            .values()
            .filter(|r| r.location_id == loc)
            .cloned()
            .collect();
        assert_eq!(
            actual_recs, expected_recs,
            "items_in_location({loc}) mismatch"
        );

        for &flag in &ITEM_FLAGS {
            let actual_f_ids: Vec<i64> = table.ids_in_location_with_flag(loc, flag).collect();
            let expected_f_ids: Vec<i64> = reference
                .iter()
                .filter(|(_, r)| r.location_id == loc && r.flag == flag)
                .map(|(&k, _)| k)
                .collect();
            assert_eq!(
                actual_f_ids, expected_f_ids,
                "ids_in_location_with_flag({loc}, {flag:?}) mismatch"
            );

            let actual_f_recs: Vec<InventoryItemRecord> = table
                .items_in_location_with_flag(loc, flag)
                .cloned()
                .collect();
            let expected_f_recs: Vec<InventoryItemRecord> = reference
                .values()
                .filter(|r| r.location_id == loc && r.flag == flag)
                .cloned()
                .collect();
            assert_eq!(
                actual_f_recs, expected_f_recs,
                "items_in_location_with_flag({loc}, {flag:?}) mismatch"
            );
        }
    }

    for &owner in &ITEM_OWNERS {
        let actual_ids: Vec<i64> = table.ids_owned_by(owner).collect();
        let expected_ids: Vec<i64> = reference
            .iter()
            .filter(|(_, r)| r.owner_id == owner)
            .map(|(&k, _)| k)
            .collect();
        assert_eq!(actual_ids, expected_ids, "ids_owned_by({owner}) mismatch");

        let actual_recs: Vec<InventoryItemRecord> =
            table.items_owned_by(owner).cloned().collect();
        let expected_recs: Vec<InventoryItemRecord> = reference
            .values()
            .filter(|r| r.owner_id == owner)
            .cloned()
            .collect();
        assert_eq!(
            actual_recs, expected_recs,
            "items_owned_by({owner}) mismatch"
        );
    }
}

fn verify_char_table_against_reference(
    table: &IndexedCharacterTable,
    reference: &BTreeMap<i64, CharacterRecord>,
) {
    table.assert_indexes_consistent();
    assert_eq!(table.len(), reference.len());
    assert_eq!(table.is_empty(), reference.is_empty());

    let actual_rows: Vec<(i64, CharacterRecord)> =
        table.iter().map(|(&k, v)| (k, v.clone())).collect();
    let expected_rows: Vec<(i64, CharacterRecord)> =
        reference.iter().map(|(&k, v)| (k, v.clone())).collect();
    assert_eq!(actual_rows, expected_rows);

    for &ship_id in &CHAR_SHIPS {
        let actual_ids: Vec<i64> = table.ids_by_active_ship(ship_id).collect();
        let expected_ids: Vec<i64> = if ship_id <= 0 {
            Vec::new()
        } else {
            reference
                .iter()
                .filter(|(_, r)| r.active_ship_id == ship_id)
                .map(|(&k, _)| k)
                .collect()
        };
        assert_eq!(
            actual_ids, expected_ids,
            "ids_by_active_ship({ship_id}) mismatch"
        );

        let actual_recs: Vec<CharacterRecord> =
            table.characters_by_active_ship(ship_id).cloned().collect();
        let expected_recs: Vec<CharacterRecord> = if ship_id <= 0 {
            Vec::new()
        } else {
            reference
                .values()
                .filter(|r| r.active_ship_id == ship_id)
                .cloned()
                .collect()
        };
        assert_eq!(
            actual_recs, expected_recs,
            "characters_by_active_ship({ship_id}) mismatch"
        );
        assert_eq!(
            table.character_by_active_ship(ship_id).cloned(),
            expected_recs.into_iter().next()
        );
    }

    for &corp_id in &CHAR_CORPS {
        let actual_ids: Vec<i64> = table.ids_by_corporation(corp_id).collect();
        let expected_ids: Vec<i64> = reference
            .iter()
            .filter(|(_, r)| r.corporation_id == corp_id)
            .map(|(&k, _)| k)
            .collect();
        assert_eq!(
            actual_ids, expected_ids,
            "ids_by_corporation({corp_id}) mismatch"
        );

        let actual_recs: Vec<CharacterRecord> =
            table.characters_by_corporation(corp_id).cloned().collect();
        let expected_recs: Vec<CharacterRecord> = reference
            .values()
            .filter(|r| r.corporation_id == corp_id)
            .cloned()
            .collect();
        assert_eq!(
            actual_recs, expected_recs,
            "characters_by_corporation({corp_id}) mismatch"
        );
    }
}

#[derive(Debug, Clone)]
enum ItemOp {
    Insert {
        key: i64,
        synthetic_mismatch: bool,
        owner_idx: usize,
        loc_idx: usize,
        flag_idx: usize,
        qty: i32,
    },
    InsertArc {
        key: i64,
        owner_idx: usize,
        loc_idx: usize,
        flag_idx: usize,
        qty: i32,
    },
    Remove(i64),
    RemoveEntry(i64),
    GetMut {
        key: i64,
        loc_idx: usize,
        owner_idx: usize,
        flag_idx: usize,
        delta_qty: i32,
    },
    EntryAndModifyOrInsert {
        key: i64,
        loc_idx: usize,
        owner_idx: usize,
        flag_idx: usize,
    },
    EntryOccupiedInsertOrRemove {
        key: i64,
        do_remove: bool,
        loc_idx: usize,
        owner_idx: usize,
        flag_idx: usize,
    },
    EntryOrDefaultMut {
        key: i64,
        loc_idx: usize,
        flag_idx: usize,
    },
    Retain {
        drop_even_keys: bool,
        new_loc_idx: usize,
        new_flag_idx: usize,
    },
    ValuesMutMove {
        loc_idx: usize,
        flag_idx: usize,
    },
    IterMutOwner {
        owner_idx: usize,
    },
    Clear,
    CloneAndRollback {
        key: i64,
        loc_idx: usize,
    },
    JsonRoundtrip,
}

fn arb_item_op() -> impl Strategy<Value = ItemOp> {
    prop_oneof![
        4 => (1..24_i64, any::<bool>(), 0..ITEM_OWNERS.len(), 0..ITEM_LOCS.len(), 0..ITEM_FLAGS.len(), 1..100_i32)
            .prop_map(|(key, synthetic_mismatch, owner_idx, loc_idx, flag_idx, qty)| ItemOp::Insert {
                key,
                synthetic_mismatch,
                owner_idx,
                loc_idx,
                flag_idx,
                qty,
            }),
        2 => (1..24_i64, 0..ITEM_OWNERS.len(), 0..ITEM_LOCS.len(), 0..ITEM_FLAGS.len(), 1..100_i32)
            .prop_map(|(key, owner_idx, loc_idx, flag_idx, qty)| ItemOp::InsertArc {
                key,
                owner_idx,
                loc_idx,
                flag_idx,
                qty,
            }),
        2 => (1..24_i64).prop_map(ItemOp::Remove),
        1 => (1..24_i64).prop_map(ItemOp::RemoveEntry),
        4 => (1..24_i64, 0..ITEM_LOCS.len(), 0..ITEM_OWNERS.len(), 0..ITEM_FLAGS.len(), -5..20_i32)
            .prop_map(|(key, loc_idx, owner_idx, flag_idx, delta_qty)| ItemOp::GetMut {
                key,
                loc_idx,
                owner_idx,
                flag_idx,
                delta_qty,
            }),
        3 => (1..24_i64, 0..ITEM_LOCS.len(), 0..ITEM_OWNERS.len(), 0..ITEM_FLAGS.len())
            .prop_map(|(key, loc_idx, owner_idx, flag_idx)| ItemOp::EntryAndModifyOrInsert {
                key,
                loc_idx,
                owner_idx,
                flag_idx,
            }),
        2 => (1..24_i64, any::<bool>(), 0..ITEM_LOCS.len(), 0..ITEM_OWNERS.len(), 0..ITEM_FLAGS.len())
            .prop_map(|(key, do_remove, loc_idx, owner_idx, flag_idx)| ItemOp::EntryOccupiedInsertOrRemove {
                key,
                do_remove,
                loc_idx,
                owner_idx,
                flag_idx,
            }),
        2 => (1..24_i64, 0..ITEM_LOCS.len(), 0..ITEM_FLAGS.len())
            .prop_map(|(key, loc_idx, flag_idx)| ItemOp::EntryOrDefaultMut {
                key,
                loc_idx,
                flag_idx,
            }),
        1 => (any::<bool>(), 0..ITEM_LOCS.len(), 0..ITEM_FLAGS.len())
            .prop_map(|(drop_even_keys, new_loc_idx, new_flag_idx)| ItemOp::Retain {
                drop_even_keys,
                new_loc_idx,
                new_flag_idx,
            }),
        1 => (0..ITEM_LOCS.len(), 0..ITEM_FLAGS.len())
            .prop_map(|(loc_idx, flag_idx)| ItemOp::ValuesMutMove { loc_idx, flag_idx }),
        1 => (0..ITEM_OWNERS.len()).prop_map(|owner_idx| ItemOp::IterMutOwner { owner_idx }),
        1 => Just(ItemOp::Clear),
        2 => (1..24_i64, 0..ITEM_LOCS.len())
            .prop_map(|(key, loc_idx)| ItemOp::CloneAndRollback { key, loc_idx }),
        1 => Just(ItemOp::JsonRoundtrip),
    ]
}

fn apply_item_op(
    table: &mut IndexedItemTable,
    reference: &mut BTreeMap<i64, InventoryItemRecord>,
    op: ItemOp,
) {
    match op {
        ItemOp::Insert {
            key,
            synthetic_mismatch,
            owner_idx,
            loc_idx,
            flag_idx,
            qty,
        } => {
            let rec_id = if synthetic_mismatch { key + 10_000 } else { key };
            let rec = make_item(
                key,
                rec_id,
                ITEM_OWNERS[owner_idx],
                ITEM_LOCS[loc_idx],
                ITEM_FLAGS[flag_idx],
                qty,
            );
            assert_eq!(table.insert(key, rec.clone()), reference.insert(key, rec));
        }
        ItemOp::InsertArc {
            key,
            owner_idx,
            loc_idx,
            flag_idx,
            qty,
        } => {
            let rec = make_item(
                key,
                key,
                ITEM_OWNERS[owner_idx],
                ITEM_LOCS[loc_idx],
                ITEM_FLAGS[flag_idx],
                qty,
            );
            let prev = table.insert_arc(key, Arc::new(rec.clone()));
            let ref_prev = reference.insert(key, rec);
            assert_eq!(prev.as_deref(), ref_prev.as_ref());
        }
        ItemOp::Remove(key) => {
            assert_eq!(table.remove(&key), reference.remove(&key));
        }
        ItemOp::RemoveEntry(key) => {
            assert_eq!(table.remove_entry(&key), reference.remove_entry(&key));
        }
        ItemOp::GetMut {
            key,
            loc_idx,
            owner_idx,
            flag_idx,
            delta_qty,
        } => {
            if let Some(mut it) = table.get_mut(&key) {
                it.location_id = ITEM_LOCS[loc_idx];
                it.owner_id = ITEM_OWNERS[owner_idx];
                it.flag = ITEM_FLAGS[flag_idx];
                it.quantity = it.quantity.saturating_add(delta_qty);
            }
            if let Some(it) = reference.get_mut(&key) {
                it.location_id = ITEM_LOCS[loc_idx];
                it.owner_id = ITEM_OWNERS[owner_idx];
                it.flag = ITEM_FLAGS[flag_idx];
                it.quantity = it.quantity.saturating_add(delta_qty);
            }
        }
        ItemOp::EntryAndModifyOrInsert {
            key,
            loc_idx,
            owner_idx,
            flag_idx,
        } => {
            let loc = ITEM_LOCS[loc_idx];
            let owner = ITEM_OWNERS[owner_idx];
            let flag = ITEM_FLAGS[flag_idx];
            let mut g = table
                .entry(key)
                .and_modify(|it| {
                    it.location_id = loc;
                    it.flag = flag;
                })
                .or_insert_with(|| make_item(key, key, owner, loc, flag, 7));
            g.owner_id = owner;
            let r = reference
                .entry(key)
                .and_modify(|it| {
                    it.location_id = loc;
                    it.flag = flag;
                })
                .or_insert_with(|| make_item(key, key, owner, loc, flag, 7));
            r.owner_id = owner;
        }
        ItemOp::EntryOccupiedInsertOrRemove {
            key,
            do_remove,
            loc_idx,
            owner_idx,
            flag_idx,
        } => {
            let replacement = make_item(
                key,
                key,
                ITEM_OWNERS[owner_idx],
                ITEM_LOCS[loc_idx],
                ITEM_FLAGS[flag_idx],
                42,
            );
            match table.entry(key) {
                ItemTableEntry::Occupied(mut occ) => {
                    if do_remove {
                        let removed = occ.remove();
                        assert_eq!(Some(removed), reference.remove(&key));
                    } else {
                        let old = occ.insert(replacement.clone());
                        assert_eq!(Some(old), reference.insert(key, replacement));
                    }
                }
                ItemTableEntry::Vacant(vac) => {
                    assert!(!reference.contains_key(&key));
                    let _ = vac.into_key();
                }
            }
        }
        ItemOp::EntryOrDefaultMut {
            key,
            loc_idx,
            flag_idx,
        } => {
            let mut g = table.entry(key).or_default();
            g.item_id = key;
            g.location_id = ITEM_LOCS[loc_idx];
            g.flag = ITEM_FLAGS[flag_idx];

            let r = reference.entry(key).or_default();
            r.item_id = key;
            r.location_id = ITEM_LOCS[loc_idx];
            r.flag = ITEM_FLAGS[flag_idx];
        }
        ItemOp::Retain {
            drop_even_keys,
            new_loc_idx,
            new_flag_idx,
        } => {
            let new_loc = ITEM_LOCS[new_loc_idx];
            let new_flag = ITEM_FLAGS[new_flag_idx];
            table.retain(|&k, it| {
                if drop_even_keys && k % 2 == 0 {
                    false
                } else {
                    if k % 3 == 0 {
                        it.location_id = new_loc;
                        it.flag = new_flag;
                    }
                    true
                }
            });
            reference.retain(|&k, it| {
                if drop_even_keys && k % 2 == 0 {
                    false
                } else {
                    if k % 3 == 0 {
                        it.location_id = new_loc;
                        it.flag = new_flag;
                    }
                    true
                }
            });
        }
        ItemOp::ValuesMutMove { loc_idx, flag_idx } => {
            let loc = ITEM_LOCS[loc_idx];
            let flag = ITEM_FLAGS[flag_idx];
            for it in table.values_mut() {
                if it.quantity % 2 == 0 {
                    it.location_id = loc;
                    it.flag = flag;
                }
            }
            assert!(!table.is_indexes_materialized());
            for it in reference.values_mut() {
                if it.quantity % 2 == 0 {
                    it.location_id = loc;
                    it.flag = flag;
                }
            }
        }
        ItemOp::IterMutOwner { owner_idx } => {
            let owner = ITEM_OWNERS[owner_idx];
            for (&k, it) in table.iter_mut() {
                if k % 2 == 1 {
                    it.owner_id = owner;
                }
            }
            assert!(!table.is_indexes_materialized());
            for (&k, it) in reference.iter_mut() {
                if k % 2 == 1 {
                    it.owner_id = owner;
                }
            }
        }
        ItemOp::Clear => {
            table.clear();
            reference.clear();
        }
        ItemOp::CloneAndRollback { key, loc_idx } => {
            let saved_table = table.clone();
            let saved_ref = reference.clone();
            table.insert(
                key,
                make_item(
                    key,
                    key,
                    ITEM_OWNERS[0],
                    ITEM_LOCS[loc_idx],
                    InventoryFlag::Cargo,
                    99,
                ),
            );
            table.remove(&(key + 1));
            // Roll back to pre-mutation snapshot and verify pre-tx indexes remained intact.
            *table = saved_table;
            *reference = saved_ref;
        }
        ItemOp::JsonRoundtrip => {
            let json = serde_json::to_string(table).expect("serialize IndexedItemTable");
            let decoded: IndexedItemTable =
                serde_json::from_str(&json).expect("deserialize IndexedItemTable");
            assert!(decoded.is_indexes_materialized());
            assert_eq!(&decoded, table);
            *table = decoded;
        }
    }
}

#[derive(Debug, Clone)]
enum CharOp {
    Insert {
        key: i64,
        synthetic_mismatch: bool,
        ship_idx: usize,
        corp_idx: usize,
    },
    InsertArc {
        key: i64,
        ship_idx: usize,
        corp_idx: usize,
    },
    Remove(i64),
    RemoveEntry(i64),
    GetMut {
        key: i64,
        ship_idx: usize,
        corp_idx: usize,
        delta_bal: i64,
    },
    EntryAndModifyOrInsert {
        key: i64,
        ship_idx: usize,
        corp_idx: usize,
    },
    EntryOccupiedInsertOrRemove {
        key: i64,
        do_remove: bool,
        ship_idx: usize,
        corp_idx: usize,
    },
    Retain {
        drop_even_keys: bool,
        new_ship_idx: usize,
        new_corp_idx: usize,
    },
    ValuesMutCorp {
        corp_idx: usize,
    },
    IterMutShip {
        ship_idx: usize,
    },
    Clear,
    CloneAndRollback {
        key: i64,
        ship_idx: usize,
    },
    JsonRoundtrip,
}

fn arb_char_op() -> impl Strategy<Value = CharOp> {
    prop_oneof![
        4 => (1..20_i64, any::<bool>(), 0..CHAR_SHIPS.len(), 0..CHAR_CORPS.len())
            .prop_map(|(key, synthetic_mismatch, ship_idx, corp_idx)| CharOp::Insert {
                key,
                synthetic_mismatch,
                ship_idx,
                corp_idx,
            }),
        2 => (1..20_i64, 0..CHAR_SHIPS.len(), 0..CHAR_CORPS.len())
            .prop_map(|(key, ship_idx, corp_idx)| CharOp::InsertArc {
                key,
                ship_idx,
                corp_idx,
            }),
        2 => (1..20_i64).prop_map(CharOp::Remove),
        1 => (1..20_i64).prop_map(CharOp::RemoveEntry),
        4 => (1..20_i64, 0..CHAR_SHIPS.len(), 0..CHAR_CORPS.len(), -100..500_i64)
            .prop_map(|(key, ship_idx, corp_idx, delta_bal)| CharOp::GetMut {
                key,
                ship_idx,
                corp_idx,
                delta_bal,
            }),
        3 => (1..20_i64, 0..CHAR_SHIPS.len(), 0..CHAR_CORPS.len())
            .prop_map(|(key, ship_idx, corp_idx)| CharOp::EntryAndModifyOrInsert {
                key,
                ship_idx,
                corp_idx,
            }),
        2 => (1..20_i64, any::<bool>(), 0..CHAR_SHIPS.len(), 0..CHAR_CORPS.len())
            .prop_map(|(key, do_remove, ship_idx, corp_idx)| CharOp::EntryOccupiedInsertOrRemove {
                key,
                do_remove,
                ship_idx,
                corp_idx,
            }),
        1 => (any::<bool>(), 0..CHAR_SHIPS.len(), 0..CHAR_CORPS.len())
            .prop_map(|(drop_even_keys, new_ship_idx, new_corp_idx)| CharOp::Retain {
                drop_even_keys,
                new_ship_idx,
                new_corp_idx,
            }),
        1 => (0..CHAR_CORPS.len()).prop_map(|corp_idx| CharOp::ValuesMutCorp { corp_idx }),
        1 => (0..CHAR_SHIPS.len()).prop_map(|ship_idx| CharOp::IterMutShip { ship_idx }),
        1 => Just(CharOp::Clear),
        2 => (1..20_i64, 0..CHAR_SHIPS.len())
            .prop_map(|(key, ship_idx)| CharOp::CloneAndRollback { key, ship_idx }),
        1 => Just(CharOp::JsonRoundtrip),
    ]
}

fn apply_char_op(
    table: &mut IndexedCharacterTable,
    reference: &mut BTreeMap<i64, CharacterRecord>,
    op: CharOp,
) {
    match op {
        CharOp::Insert {
            key,
            synthetic_mismatch,
            ship_idx,
            corp_idx,
        } => {
            let rec_id = if synthetic_mismatch { key + 5_000 } else { key };
            let rec = make_char(key, rec_id, CHAR_SHIPS[ship_idx], CHAR_CORPS[corp_idx]);
            assert_eq!(table.insert(key, rec.clone()), reference.insert(key, rec));
        }
        CharOp::InsertArc {
            key,
            ship_idx,
            corp_idx,
        } => {
            let rec = make_char(key, key, CHAR_SHIPS[ship_idx], CHAR_CORPS[corp_idx]);
            let prev = table.insert_arc(key, Arc::new(rec.clone()));
            let ref_prev = reference.insert(key, rec);
            assert_eq!(prev.as_deref(), ref_prev.as_ref());
        }
        CharOp::Remove(key) => {
            assert_eq!(table.remove(&key), reference.remove(&key));
        }
        CharOp::RemoveEntry(key) => {
            assert_eq!(table.remove_entry(&key), reference.remove_entry(&key));
        }
        CharOp::GetMut {
            key,
            ship_idx,
            corp_idx,
            delta_bal,
        } => {
            if let Some(mut ch) = table.get_mut(&key) {
                ch.active_ship_id = CHAR_SHIPS[ship_idx];
                ch.corporation_id = CHAR_CORPS[corp_idx];
                ch.balance = IskCents(ch.balance.0.saturating_add(delta_bal));
            }
            if let Some(ch) = reference.get_mut(&key) {
                ch.active_ship_id = CHAR_SHIPS[ship_idx];
                ch.corporation_id = CHAR_CORPS[corp_idx];
                ch.balance = IskCents(ch.balance.0.saturating_add(delta_bal));
            }
        }
        CharOp::EntryAndModifyOrInsert {
            key,
            ship_idx,
            corp_idx,
        } => {
            let ship = CHAR_SHIPS[ship_idx];
            let corp = CHAR_CORPS[corp_idx];
            let mut g = table
                .entry(key)
                .and_modify(|ch| {
                    ch.active_ship_id = ship;
                })
                .or_insert_with_key(|&k| make_char(k, k, ship, corp));
            g.corporation_id = corp;
            let r = reference
                .entry(key)
                .and_modify(|ch| {
                    ch.active_ship_id = ship;
                })
                .or_insert_with(|| make_char(key, key, ship, corp));
            r.corporation_id = corp;
        }
        CharOp::EntryOccupiedInsertOrRemove {
            key,
            do_remove,
            ship_idx,
            corp_idx,
        } => {
            let replacement = make_char(key, key, CHAR_SHIPS[ship_idx], CHAR_CORPS[corp_idx]);
            match table.entry(key) {
                CharacterTableEntry::Occupied(mut occ) => {
                    if do_remove {
                        let (k, rec) = occ.remove_entry();
                        assert_eq!(Some((k, rec)), reference.remove_entry(&key));
                    } else {
                        let old = occ.insert(replacement.clone());
                        assert_eq!(Some(old), reference.insert(key, replacement));
                    }
                }
                CharacterTableEntry::Vacant(vac) => {
                    assert!(!reference.contains_key(&key));
                    let _ = vac.into_key();
                }
            }
        }
        CharOp::Retain {
            drop_even_keys,
            new_ship_idx,
            new_corp_idx,
        } => {
            let new_ship = CHAR_SHIPS[new_ship_idx];
            let new_corp = CHAR_CORPS[new_corp_idx];
            table.retain(|&k, ch| {
                if drop_even_keys && k % 2 == 0 {
                    false
                } else {
                    if k % 3 == 0 {
                        ch.active_ship_id = new_ship;
                        ch.corporation_id = new_corp;
                    }
                    true
                }
            });
            reference.retain(|&k, ch| {
                if drop_even_keys && k % 2 == 0 {
                    false
                } else {
                    if k % 3 == 0 {
                        ch.active_ship_id = new_ship;
                        ch.corporation_id = new_corp;
                    }
                    true
                }
            });
        }
        CharOp::ValuesMutCorp { corp_idx } => {
            let corp = CHAR_CORPS[corp_idx];
            for ch in table.values_mut() {
                ch.corporation_id = corp;
            }
            assert!(!table.is_indexes_materialized());
            for ch in reference.values_mut() {
                ch.corporation_id = corp;
            }
        }
        CharOp::IterMutShip { ship_idx } => {
            let ship = CHAR_SHIPS[ship_idx];
            for (&k, ch) in table.iter_mut() {
                if k % 2 == 1 {
                    ch.active_ship_id = ship;
                }
            }
            assert!(!table.is_indexes_materialized());
            for (&k, ch) in reference.iter_mut() {
                if k % 2 == 1 {
                    ch.active_ship_id = ship;
                }
            }
        }
        CharOp::Clear => {
            table.clear();
            reference.clear();
        }
        CharOp::CloneAndRollback { key, ship_idx } => {
            let saved_table = table.clone();
            let saved_ref = reference.clone();
            table.insert(key, make_char(key, key, CHAR_SHIPS[ship_idx], CHAR_CORPS[0]));
            table.remove(&(key + 1));
            *table = saved_table;
            *reference = saved_ref;
        }
        CharOp::JsonRoundtrip => {
            let json = serde_json::to_string(table).expect("serialize IndexedCharacterTable");
            let decoded: IndexedCharacterTable =
                serde_json::from_str(&json).expect("deserialize IndexedCharacterTable");
            assert!(decoded.is_indexes_materialized());
            assert_eq!(&decoded, table);
            *table = decoded;
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn prop_indexed_item_table_matches_reference_and_invariants(
        ops in proptest::collection::vec(arb_item_op(), 1..80),
    ) {
        let mut table = IndexedItemTable::new();
        let mut reference = BTreeMap::new();
        for op in ops {
            apply_item_op(&mut table, &mut reference, op);
            verify_item_table_against_reference(&table, &reference);
        }
        table.rebuild_indexes();
        verify_item_table_against_reference(&table, &reference);
    }

    #[test]
    fn prop_indexed_character_table_matches_reference_and_invariants(
        ops in proptest::collection::vec(arb_char_op(), 1..80),
    ) {
        let mut table = IndexedCharacterTable::new();
        let mut reference = BTreeMap::new();
        for op in ops {
            apply_char_op(&mut table, &mut reference, op);
            verify_char_table_against_reference(&table, &reference);
        }
        table.rebuild_indexes();
        verify_char_table_against_reference(&table, &reference);
    }
}

#[test]
fn sqlite_persistence_and_rollback_keep_item_and_character_indexes_consistent() {
    let dir = TestTempDir::new("sqlite_rollback");
    let db_path = dir.path().join("world.sqlite");

    let station_id = 60_003_760_i64;
    let ship_a = 200_100_001_i64;
    let ship_b = 200_100_002_i64;
    let box_id = 200_100_003_i64;
    let loot_id = 200_100_004_i64;
    let char_a = 90_100_001_i64;
    let char_b = 90_100_002_i64;
    let corp_a = 98_100_001_i64;
    let corp_b = 98_100_002_i64;

    {
        let repo = WorldRepository::open_sqlite(&db_path).expect("open_sqlite");
        repo.tx("seed_indexed", |wtx| -> Result<(), TxError> {
            wtx.snap
                .characters
                .insert(char_a, make_char(char_a, char_a, ship_a, corp_a));
            wtx.snap
                .characters
                .insert(char_b, make_char(char_b, char_b, 0, corp_b));
            wtx.snap.items.insert(
                ship_a,
                make_item(
                    ship_a,
                    ship_a,
                    char_a,
                    station_id,
                    InventoryFlag::Hangar,
                    1,
                ),
            );
            wtx.snap.items.insert(
                ship_b,
                make_item(
                    ship_b,
                    ship_b,
                    char_b,
                    station_id,
                    InventoryFlag::Hangar,
                    1,
                ),
            );
            wtx.snap.items.insert(
                box_id,
                make_item(box_id, box_id, char_a, ship_a, InventoryFlag::Cargo, 1),
            );
            wtx.snap.items.insert(
                loot_id,
                make_item(loot_id, loot_id, char_a, box_id, InventoryFlag::None, 25),
            );
            Ok(())
        })
        .expect("seed_indexed");

        // 1. Force a user-error rollback after mutating indexed fields via get_mut/insert/remove.
        let abort_res: Result<(), String> = repo.try_with_mut_snapshot(|snap| {
            if let Some(mut ch) = snap.characters.get_mut(&char_a) {
                ch.active_ship_id = ship_b;
                ch.corporation_id = corp_b;
            }
            if let Some(mut it) = snap.items.get_mut(&loot_id) {
                it.location_id = station_id;
                it.owner_id = char_b;
                it.flag = InventoryFlag::CorpDeliveries;
            }
            snap.items.remove(&box_id);
            snap.items.insert(
                200_100_999,
                make_item(
                    200_100_999,
                    200_100_999,
                    char_b,
                    station_id,
                    InventoryFlag::Hangar,
                    5,
                ),
            );
            Err("intentional rollback".into())
        });
        assert!(abort_res.is_err());

        // 2. Also verify a SQLite commit-fault rollback leaves pre-tx indexes intact.
        repo.set_fault_plan_for_test(TxFaultPlan::FailAtCommit);
        let fault_res: Result<(), TxError> = repo.tx("fault_rollback", |wtx| {
            if let Some(mut ch) = wtx.snap.characters.get_mut(&char_b) {
                ch.active_ship_id = ship_b;
                ch.corporation_id = corp_a;
            }
            if let Some(mut it) = wtx.snap.items.get_mut(&ship_b) {
                it.location_id = 30_000_142;
                it.flag = InventoryFlag::None;
            }
            Ok(())
        });
        assert!(fault_res.is_err());

        let snap = repo.read_state();
        snap.items.assert_indexes_consistent();
        snap.characters.assert_indexes_consistent();
        assert_eq!(snap.items.descendant_ids(ship_a), vec![box_id, loot_id]);
        assert_eq!(
            snap.characters
                .character_by_active_ship(ship_a)
                .map(|c| c.character_id),
            Some(char_a)
        );
        assert!(snap.characters.character_by_active_ship(0).is_none());
        assert_eq!(
            snap.characters.ids_by_corporation(corp_a).collect::<Vec<_>>(),
            vec![char_a]
        );
        assert_eq!(
            snap.characters.ids_by_corporation(corp_b).collect::<Vec<_>>(),
            vec![char_b]
        );
    }

    // 3. Reopen from SQLite and verify reloaded snapshot indexes & queries match committed state.
    let reopened = WorldRepository::open_sqlite(&db_path).expect("reopen_sqlite");
    let reloaded = reopened.read_state();
    reloaded.items.assert_indexes_consistent();
    reloaded.characters.assert_indexes_consistent();
    assert_eq!(
        reloaded
            .items
            .ids_in_location_with_flag(station_id, InventoryFlag::Hangar)
            .collect::<Vec<_>>(),
        vec![ship_a, ship_b]
    );
    assert_eq!(
        reloaded.items.ids_owned_by(char_a).collect::<Vec<_>>(),
        vec![ship_a, box_id, loot_id]
    );
    assert_eq!(
        reloaded.items.descendant_ids(station_id),
        vec![ship_a, ship_b, box_id, loot_id]
    );
    assert_eq!(
        reloaded
            .characters
            .character_by_active_ship(ship_a)
            .map(|c| c.character_id),
        Some(char_a)
    );
    assert!(reloaded.characters.character_by_active_ship(ship_b).is_none());
}

#[test]
fn descendants_bfs_order_and_cycle_guard() {
    let mut table = IndexedItemTable::new();
    let station = 60_003_760_i64;
    let ship = 100_i64;
    let container_outer = 200_i64;
    let container_inner = 300_i64;
    let cargo_direct = 150_i64;
    let module_fitted = 160_i64;
    let nested_a = 400_i64;
    let nested_b = 401_i64;
    let unrelated = 999_i64;

    for (id, loc, flag) in [
        (ship, station, InventoryFlag::Hangar),
        (cargo_direct, ship, InventoryFlag::Cargo),
        (module_fitted, ship, InventoryFlag::HiSlot0),
        (container_outer, ship, InventoryFlag::Cargo),
        (container_inner, container_outer, InventoryFlag::None),
        (nested_a, container_inner, InventoryFlag::None),
        (nested_b, container_inner, InventoryFlag::None),
        (unrelated, 60_008_494, InventoryFlag::Hangar),
    ] {
        table.insert(id, make_item(id, id, 90_000_001, loc, flag, 1));
    }

    // BFS order from station: [ship], then ship children sorted by ID, then outer -> inner -> nested.
    assert_eq!(
        table.descendant_ids(station),
        vec![
            ship,
            cargo_direct,
            module_fitted,
            container_outer,
            container_inner,
            nested_a,
            nested_b,
        ]
    );
    let desc_recs = table.descendants(container_outer);
    assert_eq!(
        desc_recs.iter().map(|r| r.item_id).collect::<Vec<_>>(),
        vec![container_inner, nested_a, nested_b]
    );
    assert!(table.descendant_ids(unrelated).is_empty());

    // Self-loop: A -> A must terminate cleanly and never emit root_id.
    table.insert(10, make_item(10, 10, 1, 10, InventoryFlag::Cargo, 1));
    assert_eq!(table.descendant_ids(10), Vec::<i64>::new());

    // 2-cycle: 20 -> 30 -> 20
    table.insert(20, make_item(20, 20, 1, 30, InventoryFlag::Cargo, 1));
    table.insert(30, make_item(30, 30, 1, 20, InventoryFlag::Cargo, 1));
    assert_eq!(table.descendant_ids(20), vec![30]);
    assert_eq!(table.descendant_ids(30), vec![20]);

    // 3-cycle with attached leaf: 40 <- 60 <- 50 <- 40 and leaf 70 inside 50.
    table.insert(40, make_item(40, 40, 1, 60, InventoryFlag::Cargo, 1));
    table.insert(50, make_item(50, 50, 1, 40, InventoryFlag::Cargo, 1));
    table.insert(60, make_item(60, 60, 1, 50, InventoryFlag::Cargo, 1));
    table.insert(70, make_item(70, 70, 1, 50, InventoryFlag::Cargo, 1));
    assert_eq!(table.descendant_ids(40), vec![50, 60, 70]);
    table.assert_indexes_consistent();
}

#[test]
fn scaling_one_million_items_indexed_queries_stay_sub_10ms_and_zero_full_touches() {
    let target_loc = 999_000_001_i64;
    let target_owner = 888_000_001_i64;
    let container_id = 1_000_004_i64;

    let mut table: IndexedItemTable = (1..=1_000_000_i64)
        .map(|id| {
            let loc = 60_000_000 + (id % 1_000);
            let owner = 90_000_000 + (id % 500);
            let flag = if id % 2 == 0 {
                InventoryFlag::Hangar
            } else {
                InventoryFlag::Cargo
            };
            (id, make_item(id, id, owner, loc, flag, 1))
        })
        .collect();

    // Add a 5-item hangar at a distinct location (3 Hangar + 2 Cargo, including 1 container).
    for (id, flag) in [
        (1_000_001, InventoryFlag::Hangar),
        (1_000_002, InventoryFlag::Hangar),
        (1_000_003, InventoryFlag::Hangar),
        (container_id, InventoryFlag::Cargo),
        (1_000_005, InventoryFlag::Cargo),
    ] {
        table.insert(id, make_item(id, id, target_owner, target_loc, flag, 1));
    }
    // Add 2 items nested inside `container_id`.
    table.insert(
        1_000_006,
        make_item(
            1_000_006,
            1_000_006,
            target_owner,
            container_id,
            InventoryFlag::None,
            10,
        ),
    );
    table.insert(
        1_000_007,
        make_item(
            1_000_007,
            1_000_007,
            target_owner,
            container_id,
            InventoryFlag::None,
            20,
        ),
    );
    assert_eq!(table.len(), 1_000_007);
    assert!(table.is_indexes_materialized());

    reset_thread_cow_full_touch_for_test();
    let t0 = Instant::now();
    let in_loc: Vec<i64> = table
        .items_in_location(target_loc)
        .map(|r| r.item_id)
        .collect();
    let in_hangar: Vec<i64> = table
        .items_in_location_with_flag(target_loc, InventoryFlag::Hangar)
        .map(|r| r.item_id)
        .collect();
    let owned: Vec<i64> = table
        .items_owned_by(target_owner)
        .map(|r| r.item_id)
        .collect();
    let desc = table.descendant_ids(target_loc);
    let query_elapsed = t0.elapsed();

    assert_eq!(
        in_loc,
        vec![1_000_001, 1_000_002, 1_000_003, container_id, 1_000_005]
    );
    assert_eq!(in_hangar, vec![1_000_001, 1_000_002, 1_000_003]);
    assert_eq!(
        owned,
        vec![
            1_000_001,
            1_000_002,
            1_000_003,
            container_id,
            1_000_005,
            1_000_006,
            1_000_007
        ]
    );
    assert_eq!(desc, owned);
    assert_eq!(
        thread_cow_full_touch_for_test(),
        0,
        "indexed queries must never invoke full-table touch walks (`cow_full_touch_total`)"
    );
    assert!(
        query_elapsed < Duration::from_millis(10),
        "1M-item indexed queries took {query_elapsed:?} (expected < 10ms)"
    );

    // O(1) structural clone + single-row indexed mutation on 1M-item table stays fast.
    let t_clone_mut = Instant::now();
    let before = table.clone();
    assert!(before.ptr_eq(&table));
    assert!(before.indexes_ptr_eq(&table));
    if let Some(mut item) = table.get_mut(&1_000_005) {
        item.location_id = 999_000_002;
    }
    let clone_mut_elapsed = t_clone_mut.elapsed();
    assert!(
        clone_mut_elapsed < Duration::from_millis(10),
        "1M-item O(1) clone + indexed get_mut took {clone_mut_elapsed:?} (expected < 10ms)"
    );
    assert_eq!(
        before.ids_in_location(target_loc).collect::<Vec<_>>(),
        vec![1_000_001, 1_000_002, 1_000_003, container_id, 1_000_005]
    );
    assert_eq!(
        table.ids_in_location(target_loc).collect::<Vec<_>>(),
        vec![1_000_001, 1_000_002, 1_000_003, container_id]
    );
    assert_eq!(
        table.ids_in_location(999_000_002).collect::<Vec<_>>(),
        vec![1_000_005]
    );
}

#[test]
fn clone_sharing_unwind_drop_guards_any_item_mut_and_json_roundtrip() {
    let mut snap = WorldStateSnapshot::default();
    snap.items.insert(
        10,
        make_item(10, 10, 90_001, 60_003_760, InventoryFlag::Hangar, 5),
    );
    snap.characters
        .insert(90_001, make_char(90_001, 90_001, 10, 98_001));

    // O(1) clone shares both B-tree roots and secondary index OrdSets.
    let cloned = snap.clone();
    assert!(snap.items.ptr_eq(&cloned.items));
    assert!(snap.items.indexes_ptr_eq(&cloned.items));
    assert!(snap.characters.ptr_eq(&cloned.characters));
    assert!(snap.characters.indexes_ptr_eq(&cloned.characters));

    // Non-indexed field mutation leaves secondary index OrdSets pointer-shared in O(1).
    let mut non_idx_edit = cloned;
    non_idx_edit.items.get_mut(&10).unwrap().quantity += 3;
    non_idx_edit.characters.get_mut(&90_001).unwrap().balance = IskCents(42_000);
    assert!(snap.items.indexes_ptr_eq(&non_idx_edit.items));
    assert!(snap.characters.indexes_ptr_eq(&non_idx_edit.characters));
    assert!(!snap.items.ptr_eq(&non_idx_edit.items));

    // Drop guard updates indexes even across panic unwind.
    let res_item = catch_unwind(AssertUnwindSafe(|| {
        let mut it = non_idx_edit.items.get_mut(&10).unwrap();
        it.location_id = 60_008_494;
        it.flag = InventoryFlag::Cargo;
        panic!("simulated item panic");
    }));
    assert!(res_item.is_err());
    non_idx_edit.items.assert_indexes_consistent();
    assert_eq!(
        non_idx_edit
            .items
            .ids_in_location_with_flag(60_008_494, InventoryFlag::Cargo)
            .collect::<Vec<_>>(),
        vec![10]
    );

    let res_char = catch_unwind(AssertUnwindSafe(|| {
        let mut ch = non_idx_edit.characters.get_mut(&90_001).unwrap();
        ch.active_ship_id = 0;
        ch.corporation_id = 98_002;
        panic!("simulated char panic");
    }));
    assert!(res_char.is_err());
    non_idx_edit.characters.assert_indexes_consistent();
    assert!(non_idx_edit.characters.character_by_active_ship(10).is_none());
    assert_eq!(
        non_idx_edit
            .characters
            .ids_by_corporation(98_002)
            .collect::<Vec<_>>(),
        vec![90_001]
    );

    // AnyItemMut + materialize_transient_item keep persistent indexes synchronized.
    non_idx_edit.insert_transient_item(make_item(
        20,
        20,
        90_001,
        30_000_142,
        InventoryFlag::None,
        1,
    ));
    assert!(non_idx_edit.items.get(&20).is_none());
    if let Some(mut tr) = non_idx_edit.get_any_item_mut(20) {
        tr.location_id = 30_000_144;
    }
    assert!(non_idx_edit.items.get(&20).is_none());
    if let Some(mut mat) = non_idx_edit.materialize_transient_item(20) {
        mat.location_id = 60_003_760;
        mat.flag = InventoryFlag::Hangar;
    }
    if let Some(mut pers) = non_idx_edit.get_any_item_mut(20) {
        pers.owner_id = 90_002;
    }
    non_idx_edit.items.assert_indexes_consistent();
    assert_eq!(
        non_idx_edit
            .items
            .ids_in_location_with_flag(60_003_760, InventoryFlag::Hangar)
            .collect::<Vec<_>>(),
        vec![20]
    );
    assert_eq!(
        non_idx_edit
            .items
            .ids_owned_by(90_002)
            .collect::<Vec<_>>(),
        vec![20]
    );

    // Full WorldStateSnapshot serde_json roundtrip produces immediately indexed tables.
    let raw = serde_json::to_string(&non_idx_edit).expect("serialize WorldStateSnapshot");
    let decoded: WorldStateSnapshot =
        serde_json::from_str(&raw).expect("deserialize WorldStateSnapshot");
    assert!(decoded.items.is_indexes_materialized());
    assert!(decoded.characters.is_indexes_materialized());
    decoded.items.assert_indexes_consistent();
    decoded.characters.assert_indexes_consistent();
    assert_eq!(
        decoded.items.ids_in_location(60_003_760).collect::<Vec<_>>(),
        vec![20]
    );
    assert_eq!(
        decoded
            .characters
            .ids_by_corporation(98_002)
            .collect::<Vec<_>>(),
        vec![90_001]
    );
}
