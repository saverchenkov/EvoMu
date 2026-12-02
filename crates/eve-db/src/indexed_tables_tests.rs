use super::*;
use crate::cow::{reset_thread_cow_full_touch_for_test, thread_cow_full_touch_for_test};
use crate::persistence::WorldRepository;
use crate::tx_engine::{TxError, TxFaultPlan};
use crate::types::{IskCents, WorldStateSnapshot};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

const ITEM_LOCS: [i64; 5] = [60_003_760, 60_008_494, 30_000_142, 1_000_000_001, 2_000_000_002];
const ITEM_OWNERS: [i64; 4] = [90_000_001, 90_000_002, 98_000_001, 0];
const ITEM_FLAGS: [InventoryFlag; 5] = [
    InventoryFlag::None,
    InventoryFlag::Hangar,
    InventoryFlag::Cargo,
    InventoryFlag::HiSlot0,
    InventoryFlag::DroneBay,
];

const CHAR_SHIPS: [i64; 5] = [0, -1, 100_000_001, 100_000_002, 100_000_003];
const CHAR_CORPS: [i64; 4] = [98_000_001, 98_000_002, 1_000_009, 0];

fn make_item(
    item_id: i64,
    type_id_seed: i64,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id: 34 + ((type_id_seed.unsigned_abs() % 50) as u32),
        owner_id,
        location_id,
        flag,
        quantity,
        singleton: quantity == 1,
        version: 1,
        ..Default::default()
    }
}

fn make_char(
    character_id: i64,
    user_seed: i64,
    active_ship_id: i64,
    corporation_id: i64,
) -> CharacterRecord {
    CharacterRecord {
        character_id,
        user_id: (user_seed.unsigned_abs() % 100) + 1,
        name: format!("Pilot {character_id}"),
        corporation_id,
        active_ship_id,
        solar_system_id: 30_000_142,
        ..Default::default()
    }
}

struct TestTempDir {
    path: std::path::PathBuf,
}

impl TestTempDir {
    fn new(tag: &str) -> Self {
        let mut path = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        path.push(format!("evomu_1543_{tag}_{pid}_{nanos}"));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Differential twin for [`IndexedItemTable`] that rebuilds its secondary indexes cleanly from
/// `rows` after every single operation (`Test #8`).
#[derive(Clone, Default)]
struct DiffTwinItemTable {
    rows: BTreeMap<i64, InventoryItemRecord>,
    by_location: BTreeMap<i64, BTreeSet<i64>>,
    by_location_flag: BTreeMap<(i64, u16), BTreeSet<i64>>,
    by_owner: BTreeMap<i64, BTreeSet<i64>>,
}

impl DiffTwinItemTable {
    fn rebuild(&mut self) {
        self.by_location.clear();
        self.by_location_flag.clear();
        self.by_owner.clear();
        for (&k, rec) in &self.rows {
            self.by_location.entry(rec.location_id).or_default().insert(k);
            self.by_location_flag
                .entry((rec.location_id, rec.flag as u16))
                .or_default()
                .insert(k);
            self.by_owner.entry(rec.owner_id).or_default().insert(k);
        }
    }

    fn ids_in_location(&self, loc: i64) -> Vec<i64> {
        self.by_location
            .get(&loc)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    fn ids_in_location_with_flag(&self, loc: i64, flag: InventoryFlag) -> Vec<i64> {
        self.by_location_flag
            .get(&(loc, flag as u16))
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    fn ids_owned_by(&self, owner: i64) -> Vec<i64> {
        self.by_owner
            .get(&owner)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    fn descendant_ids(&self, root_id: i64) -> Vec<i64> {
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        visited.insert(root_id);
        let mut q = VecDeque::new();
        q.push_back(root_id);
        while let Some(pid) = q.pop_front() {
            for cid in self.ids_in_location(pid) {
                if visited.insert(cid) {
                    out.push(cid);
                    q.push_back(cid);
                }
            }
        }
        out
    }
}

/// Differential twin for [`IndexedCharacterTable`] that rebuilds its secondary indexes cleanly from
/// `rows` after every single operation (`Test #8`).
#[derive(Clone, Default)]
struct DiffTwinCharTable {
    rows: BTreeMap<i64, CharacterRecord>,
    by_active_ship: BTreeMap<i64, BTreeSet<i64>>,
    by_corporation: BTreeMap<i64, BTreeSet<i64>>,
}

impl DiffTwinCharTable {
    fn rebuild(&mut self) {
        self.by_active_ship.clear();
        self.by_corporation.clear();
        for (&k, ch) in &self.rows {
            if ch.active_ship_id > 0 {
                self.by_active_ship
                    .entry(ch.active_ship_id)
                    .or_default()
                    .insert(k);
            }
            self.by_corporation
                .entry(ch.corporation_id)
                .or_default()
                .insert(k);
        }
    }

    fn ids_by_active_ship(&self, ship_id: i64) -> Vec<i64> {
        if ship_id <= 0 {
            return Vec::new();
        }
        self.by_active_ship
            .get(&ship_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    fn ids_by_corporation(&self, corp_id: i64) -> Vec<i64> {
        self.by_corporation
            .get(&corp_id)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }
}

fn verify_item_table_against_twin(
    table: &IndexedItemTable,
    twin: &DiffTwinItemTable,
    candidate_keys: &[i64],
) {
    // (b) Raw index matches pending-old rebuild BEFORE overlay calls ensure_indexes().
    table.assert_raw_index_matches_pending_old();
    // (a) Overlaid view matches brute-force rebuild (and lazily rebuilds if index was dropped).
    table.assert_overlaid_matches_rebuild();

    assert_eq!(table.len(), twin.rows.len());
    assert_eq!(table.is_empty(), twin.rows.is_empty());

    let from_twin: IndexedItemTable = twin.rows.clone().into();
    assert_eq!(table, &from_twin);

    for k in candidate_keys {
        assert_eq!(table.get(k), twin.rows.get(k));
        assert_eq!(table.contains_key(k), twin.rows.contains_key(k));
    }

    let mut test_locs: Vec<i64> = ITEM_LOCS.to_vec();
    test_locs.extend_from_slice(candidate_keys);
    test_locs.push(999_999_999);
    for loc in test_locs {
        let got_ids: Vec<i64> = table.ids_in_location(loc).collect();
        let want_ids = twin.ids_in_location(loc);
        assert_eq!(got_ids, want_ids, "ids_in_location({loc})");

        let got_recs: Vec<&InventoryItemRecord> = table.items_in_location(loc).collect();
        let want_recs: Vec<&InventoryItemRecord> =
            want_ids.iter().filter_map(|id| twin.rows.get(id)).collect();
        assert_eq!(got_recs, want_recs, "items_in_location({loc})");

        for &flag in &ITEM_FLAGS {
            let got_f_ids: Vec<i64> = table.ids_in_location_with_flag(loc, flag).collect();
            let want_f_ids = twin.ids_in_location_with_flag(loc, flag);
            assert_eq!(
                got_f_ids, want_f_ids,
                "ids_in_location_with_flag({loc}, {flag:?})"
            );

            let got_f_recs: Vec<&InventoryItemRecord> =
                table.items_in_location_with_flag(loc, flag).collect();
            let want_f_recs: Vec<&InventoryItemRecord> = want_f_ids
                .iter()
                .filter_map(|id| twin.rows.get(id))
                .collect();
            assert_eq!(got_f_recs, want_f_recs);
        }
    }

    let mut test_owners = ITEM_OWNERS.to_vec();
    test_owners.push(999_999_999);
    for owner in test_owners {
        let got_ids: Vec<i64> = table.ids_owned_by(owner).collect();
        let want_ids = twin.ids_owned_by(owner);
        assert_eq!(got_ids, want_ids, "ids_owned_by({owner})");

        let got_recs: Vec<&InventoryItemRecord> = table.items_owned_by(owner).collect();
        let want_recs: Vec<&InventoryItemRecord> =
            want_ids.iter().filter_map(|id| twin.rows.get(id)).collect();
        assert_eq!(got_recs, want_recs);
    }

    for &root in ITEM_LOCS.iter().chain(candidate_keys.iter().take(4)) {
        let got_desc = table.descendant_ids(root);
        let want_desc = twin.descendant_ids(root);
        assert_eq!(got_desc, want_desc, "descendant_ids({root})");
        let got_desc_recs: Vec<&InventoryItemRecord> = table.descendants(root);
        let want_desc_recs: Vec<&InventoryItemRecord> = want_desc
            .iter()
            .filter_map(|id| twin.rows.get(id))
            .collect();
        assert_eq!(got_desc_recs, want_desc_recs);
    }
}

fn verify_char_table_against_twin(
    table: &IndexedCharacterTable,
    twin: &DiffTwinCharTable,
    candidate_keys: &[i64],
) {
    table.assert_raw_index_matches_pending_old();
    table.assert_overlaid_matches_rebuild();

    assert_eq!(table.len(), twin.rows.len());
    assert_eq!(table.is_empty(), twin.rows.is_empty());

    let from_twin: IndexedCharacterTable = twin.rows.clone().into();
    assert_eq!(table, &from_twin);

    for k in candidate_keys {
        assert_eq!(table.get(k), twin.rows.get(k));
        assert_eq!(table.contains_key(k), twin.rows.contains_key(k));
    }

    let mut test_ships = CHAR_SHIPS.to_vec();
    test_ships.push(999_999_999);
    for ship in test_ships {
        let got_ids: Vec<i64> = table.ids_by_active_ship(ship).collect();
        let want_ids = twin.ids_by_active_ship(ship);
        assert_eq!(got_ids, want_ids, "ids_by_active_ship({ship})");

        let got_recs: Vec<&CharacterRecord> = table.characters_by_active_ship(ship).collect();
        let want_recs: Vec<&CharacterRecord> =
            want_ids.iter().filter_map(|id| twin.rows.get(id)).collect();
        assert_eq!(got_recs, want_recs);
        assert_eq!(
            table.character_by_active_ship(ship),
            want_recs.first().copied()
        );
    }

    let mut test_corps = CHAR_CORPS.to_vec();
    test_corps.push(999_999_999);
    for corp in test_corps {
        let got_ids: Vec<i64> = table.ids_by_corporation(corp).collect();
        let want_ids = twin.ids_by_corporation(corp);
        assert_eq!(got_ids, want_ids, "ids_by_corporation({corp})");

        let got_recs: Vec<&CharacterRecord> = table.characters_by_corporation(corp).collect();
        let want_recs: Vec<&CharacterRecord> =
            want_ids.iter().filter_map(|id| twin.rows.get(id)).collect();
        assert_eq!(got_recs, want_recs);
    }
}

#[derive(Debug, Clone)]
enum ItemOp {
    Insert {
        key: i64,
        use_different_item_id: bool,
        loc_idx: usize,
        owner_idx: usize,
        flag_idx: usize,
        qty: i32,
    },
    InsertArc {
        key: i64,
        loc_idx: usize,
        owner_idx: usize,
        flag_idx: usize,
    },
    Remove {
        key: i64,
    },
    RemoveEntry {
        key: i64,
    },
    /// Key-changing (or non-indexed) `get_mut` left pending across step boundary!
    GetMutLeavePending {
        key: i64,
        change_loc: Option<usize>,
        change_owner: Option<usize>,
        change_flag: Option<usize>,
        bump_qty: i32,
    },
    EntryAndModifyOrInsert {
        key: i64,
        mod_loc_idx: usize,
        mod_flag_idx: usize,
        ins_loc_idx: usize,
        ins_owner_idx: usize,
        ins_flag_idx: usize,
        post_loc_idx: Option<usize>,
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
    ValuesMutAll {
        shift_loc_idx: usize,
        bump_qty: i32,
    },
    IterMutEven {
        shift_owner_idx: usize,
    },
    ExtendTwo {
        k1: i64,
        k2: i64,
        loc_idx: usize,
        owner_idx: usize,
        flag_idx: usize,
    },
    Clear,
    RebuildIndexes,
    CloneAndRoundtripJson,
    RollbackClone {
        temp_key: i64,
        temp_loc_idx: usize,
    },
}

#[derive(Debug, Clone)]
enum CharOp {
    Insert {
        key: i64,
        use_different_char_id: bool,
        ship_idx: usize,
        corp_idx: usize,
    },
    InsertArc {
        key: i64,
        ship_idx: usize,
        corp_idx: usize,
    },
    Remove {
        key: i64,
    },
    RemoveEntry {
        key: i64,
    },
    /// Key-changing `get_mut` left pending across step boundary!
    GetMutLeavePending {
        key: i64,
        change_ship: Option<usize>,
        change_corp: Option<usize>,
        bump_isk: i64,
    },
    EntryAndModifyOrInsert {
        key: i64,
        mod_ship_idx: usize,
        ins_ship_idx: usize,
        ins_corp_idx: usize,
        post_ship_idx: Option<usize>,
    },
    EntryOrDefaultMut {
        key: i64,
        ship_idx: usize,
        corp_idx: usize,
    },
    Retain {
        drop_even_keys: bool,
        new_ship_idx: usize,
        new_corp_idx: usize,
    },
    ValuesMutAll {
        shift_corp_idx: usize,
    },
    IterMutEven {
        shift_ship_idx: usize,
    },
    ExtendTwo {
        k1: i64,
        k2: i64,
        ship_idx: usize,
        corp_idx: usize,
    },
    Clear,
    RebuildIndexes,
    CloneAndRoundtripJson,
    RollbackClone {
        temp_key: i64,
        temp_ship_idx: usize,
    },
}

fn arb_item_op() -> impl Strategy<Value = ItemOp> {
    let key = 1_i64..=16_i64;
    let loc = 0..ITEM_LOCS.len();
    let owner = 0..ITEM_OWNERS.len();
    let flag = 0..ITEM_FLAGS.len();
    prop_oneof![
        4 => (key.clone(), any::<bool>(), loc.clone(), owner.clone(), flag.clone(), 1..=50_i32)
            .prop_map(|(key, use_different_item_id, loc_idx, owner_idx, flag_idx, qty)| ItemOp::Insert {
                key,
                use_different_item_id,
                loc_idx,
                owner_idx,
                flag_idx,
                qty,
            }),
        2 => (key.clone(), loc.clone(), owner.clone(), flag.clone())
            .prop_map(|(key, loc_idx, owner_idx, flag_idx)| ItemOp::InsertArc {
                key,
                loc_idx,
                owner_idx,
                flag_idx,
            }),
        2 => key.clone().prop_map(|key| ItemOp::Remove { key }),
        2 => key.clone().prop_map(|key| ItemOp::RemoveEntry { key }),
        6 => (
            key.clone(),
            proptest::option::of(loc.clone()),
            proptest::option::of(owner.clone()),
            proptest::option::of(flag.clone()),
            0..=5_i32,
        )
            .prop_map(|(key, change_loc, change_owner, change_flag, bump_qty)| {
                ItemOp::GetMutLeavePending {
                    key,
                    change_loc,
                    change_owner,
                    change_flag,
                    bump_qty,
                }
            }),
        3 => (
            key.clone(),
            loc.clone(),
            flag.clone(),
            loc.clone(),
            owner.clone(),
            flag.clone(),
            proptest::option::of(loc.clone()),
        )
            .prop_map(|(key, mod_loc_idx, mod_flag_idx, ins_loc_idx, ins_owner_idx, ins_flag_idx, post_loc_idx)| {
                ItemOp::EntryAndModifyOrInsert {
                    key,
                    mod_loc_idx,
                    mod_flag_idx,
                    ins_loc_idx,
                    ins_owner_idx,
                    ins_flag_idx,
                    post_loc_idx,
                }
            }),
        2 => (key.clone(), loc.clone(), flag.clone())
            .prop_map(|(key, loc_idx, flag_idx)| ItemOp::EntryOrDefaultMut { key, loc_idx, flag_idx }),
        2 => (any::<bool>(), loc.clone(), flag.clone())
            .prop_map(|(drop_even_keys, new_loc_idx, new_flag_idx)| ItemOp::Retain {
                drop_even_keys,
                new_loc_idx,
                new_flag_idx,
            }),
        1 => (loc.clone(), 1..=3_i32).prop_map(|(shift_loc_idx, bump_qty)| ItemOp::ValuesMutAll {
            shift_loc_idx,
            bump_qty,
        }),
        1 => owner.clone().prop_map(|shift_owner_idx| ItemOp::IterMutEven { shift_owner_idx }),
        2 => (key.clone(), key.clone(), loc.clone(), owner.clone(), flag.clone())
            .prop_map(|(k1, k2, loc_idx, owner_idx, flag_idx)| ItemOp::ExtendTwo {
                k1,
                k2,
                loc_idx,
                owner_idx,
                flag_idx,
            }),
        1 => Just(ItemOp::Clear),
        1 => Just(ItemOp::RebuildIndexes),
        2 => Just(ItemOp::CloneAndRoundtripJson),
        2 => (key, loc).prop_map(|(temp_key, temp_loc_idx)| ItemOp::RollbackClone {
            temp_key,
            temp_loc_idx,
        }),
    ]
}

fn apply_item_op(
    table: &mut IndexedItemTable,
    twin: &mut DiffTwinItemTable,
    op: ItemOp,
) {
    match op {
        ItemOp::Insert {
            key,
            use_different_item_id,
            loc_idx,
            owner_idx,
            flag_idx,
            qty,
        } => {
            let item_id = if use_different_item_id {
                key + 5_000
            } else {
                key
            };
            let rec = make_item(
                item_id,
                key,
                ITEM_OWNERS[owner_idx],
                ITEM_LOCS[loc_idx],
                ITEM_FLAGS[flag_idx],
                qty,
            );
            assert_eq!(table.insert(key, rec.clone()), twin.rows.insert(key, rec));
        }
        ItemOp::InsertArc {
            key,
            loc_idx,
            owner_idx,
            flag_idx,
        } => {
            let rec = Arc::new(make_item(
                key,
                key,
                ITEM_OWNERS[owner_idx],
                ITEM_LOCS[loc_idx],
                ITEM_FLAGS[flag_idx],
                9,
            ));
            let prev_t = table.insert_arc(key, Arc::clone(&rec)).map(|a| (*a).clone());
            let prev_r = twin.rows.insert(key, (*rec).clone());
            assert_eq!(prev_t, prev_r);
        }
        ItemOp::Remove { key } => {
            assert_eq!(table.remove(&key), twin.rows.remove(&key));
        }
        ItemOp::RemoveEntry { key } => {
            assert_eq!(table.remove_entry(&key), twin.rows.remove_entry(&key));
        }
        ItemOp::GetMutLeavePending {
            key,
            change_loc,
            change_owner,
            change_flag,
            bump_qty,
        } => {
            let t_mut = table.get_mut(&key);
            let r_mut = twin.rows.get_mut(&key);
            assert_eq!(t_mut.is_some(), r_mut.is_some());
            if let (Some(t), Some(r)) = (t_mut, r_mut) {
                if let Some(li) = change_loc {
                    t.location_id = ITEM_LOCS[li];
                    r.location_id = ITEM_LOCS[li];
                }
                if let Some(oi) = change_owner {
                    t.owner_id = ITEM_OWNERS[oi];
                    r.owner_id = ITEM_OWNERS[oi];
                }
                if let Some(fi) = change_flag {
                    t.flag = ITEM_FLAGS[fi];
                    r.flag = ITEM_FLAGS[fi];
                }
                t.quantity += bump_qty;
                r.quantity += bump_qty;
            }
        }
        ItemOp::EntryAndModifyOrInsert {
            key,
            mod_loc_idx,
            mod_flag_idx,
            ins_loc_idx,
            ins_owner_idx,
            ins_flag_idx,
            post_loc_idx,
        } => {
            let mod_loc = ITEM_LOCS[mod_loc_idx];
            let mod_flag = ITEM_FLAGS[mod_flag_idx];
            let ins_loc = ITEM_LOCS[ins_loc_idx];
            let ins_owner = ITEM_OWNERS[ins_owner_idx];
            let ins_flag = ITEM_FLAGS[ins_flag_idx];
            let t = table
                .entry(key)
                .and_modify(|it| {
                    it.location_id = mod_loc;
                    it.flag = mod_flag;
                })
                .or_insert(make_item(key, key, ins_owner, ins_loc, ins_flag, 7));
            let r = twin
                .rows
                .entry(key)
                .and_modify(|it| {
                    it.location_id = mod_loc;
                    it.flag = mod_flag;
                })
                .or_insert(make_item(key, key, ins_owner, ins_loc, ins_flag, 7));
            if let Some(post_idx) = post_loc_idx {
                t.location_id = ITEM_LOCS[post_idx];
                r.location_id = ITEM_LOCS[post_idx];
            }
        }
        ItemOp::EntryOrDefaultMut {
            key,
            loc_idx,
            flag_idx,
        } => {
            let t = table.entry(key).or_default();
            t.item_id = key;
            t.location_id = ITEM_LOCS[loc_idx];
            t.flag = ITEM_FLAGS[flag_idx];

            let r = twin.rows.entry(key).or_default();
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
            twin.rows.retain(|&k, it| {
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
            assert!(!table.has_pending());
        }
        ItemOp::ValuesMutAll {
            shift_loc_idx,
            bump_qty,
        } => {
            let loc = ITEM_LOCS[shift_loc_idx];
            for it in table.values_mut() {
                it.location_id = loc;
                it.quantity += bump_qty;
            }
            for it in twin.rows.values_mut() {
                it.location_id = loc;
                it.quantity += bump_qty;
            }
            assert!(!table.is_indexes_materialized());
            assert!(!table.has_pending());
        }
        ItemOp::IterMutEven { shift_owner_idx } => {
            let owner = ITEM_OWNERS[shift_owner_idx];
            for (&k, it) in table.iter_mut() {
                if k % 2 == 0 {
                    it.owner_id = owner;
                }
            }
            for (&k, it) in twin.rows.iter_mut() {
                if k % 2 == 0 {
                    it.owner_id = owner;
                }
            }
            assert!(!table.is_indexes_materialized());
            assert!(!table.has_pending());
        }
        ItemOp::ExtendTwo {
            k1,
            k2,
            loc_idx,
            owner_idx,
            flag_idx,
        } => {
            let r1 = make_item(
                k1,
                k1,
                ITEM_OWNERS[owner_idx],
                ITEM_LOCS[loc_idx],
                ITEM_FLAGS[flag_idx],
                11,
            );
            let r2 = make_item(
                k2,
                k2,
                ITEM_OWNERS[owner_idx],
                ITEM_LOCS[(loc_idx + 1) % ITEM_LOCS.len()],
                ITEM_FLAGS[flag_idx],
                12,
            );
            table.extend([(k1, r1.clone()), (k2, r2.clone())]);
            twin.rows.extend([(k1, r1), (k2, r2)]);
        }
        ItemOp::Clear => {
            table.clear();
            twin.rows.clear();
            assert!(!table.has_pending());
        }
        ItemOp::RebuildIndexes => {
            table.rebuild_indexes();
            assert!(table.is_indexes_materialized());
            assert!(!table.has_pending());
        }
        ItemOp::CloneAndRoundtripJson => {
            let had_pending = table.has_pending();
            let was_mat = table.is_indexes_materialized();
            let cloned = table.clone();
            assert_eq!(cloned.has_pending(), had_pending);
            if was_mat {
                assert!(table.indexes_ptr_eq(&cloned));
            }
            assert!(table.ptr_eq(&cloned));
            assert_eq!(&cloned, table);
            cloned.assert_indexes_consistent();

            let json = serde_json::to_string(table).expect("serialize IndexedItemTable");
            let decoded: IndexedItemTable =
                serde_json::from_str(&json).expect("deserialize IndexedItemTable");
            assert!(!decoded.has_pending());
            assert!(decoded.is_indexes_materialized());
            decoded.assert_indexes_consistent();
            assert_eq!(&decoded, table);
        }
        ItemOp::RollbackClone {
            temp_key,
            temp_loc_idx,
        } => {
            let before = table.clone();
            if table.is_indexes_materialized() {
                assert!(before.indexes_ptr_eq(table));
            }
            table.insert(
                temp_key,
                make_item(
                    temp_key,
                    temp_key,
                    ITEM_OWNERS[0],
                    ITEM_LOCS[temp_loc_idx],
                    InventoryFlag::Cargo,
                    3,
                ),
            );
            if let Some(mut_it) = table.get_mut(&temp_key) {
                mut_it.location_id = ITEM_LOCS[(temp_loc_idx + 1) % ITEM_LOCS.len()];
            }
            table.assert_indexes_consistent();
            // Wholesale rollback restores rows, index, and slot together (`D8`).
            *table = before;
        }
    }
    twin.rebuild();
}

fn arb_char_op() -> impl Strategy<Value = CharOp> {
    let key = 1_i64..=12_i64;
    let ship = 0..CHAR_SHIPS.len();
    let corp = 0..CHAR_CORPS.len();
    prop_oneof![
        4 => (key.clone(), any::<bool>(), ship.clone(), corp.clone())
            .prop_map(|(key, use_different_char_id, ship_idx, corp_idx)| CharOp::Insert {
                key,
                use_different_char_id,
                ship_idx,
                corp_idx,
            }),
        2 => (key.clone(), ship.clone(), corp.clone())
            .prop_map(|(key, ship_idx, corp_idx)| CharOp::InsertArc {
                key,
                ship_idx,
                corp_idx,
            }),
        2 => key.clone().prop_map(|key| CharOp::Remove { key }),
        2 => key.clone().prop_map(|key| CharOp::RemoveEntry { key }),
        6 => (
            key.clone(),
            proptest::option::of(ship.clone()),
            proptest::option::of(corp.clone()),
            0..=100_i64,
        )
            .prop_map(|(key, change_ship, change_corp, bump_isk)| CharOp::GetMutLeavePending {
                key,
                change_ship,
                change_corp,
                bump_isk,
            }),
        3 => (
            key.clone(),
            ship.clone(),
            ship.clone(),
            corp.clone(),
            proptest::option::of(ship.clone()),
        )
            .prop_map(|(key, mod_ship_idx, ins_ship_idx, ins_corp_idx, post_ship_idx)| {
                CharOp::EntryAndModifyOrInsert {
                    key,
                    mod_ship_idx,
                    ins_ship_idx,
                    ins_corp_idx,
                    post_ship_idx,
                }
            }),
        2 => (key.clone(), ship.clone(), corp.clone())
            .prop_map(|(key, ship_idx, corp_idx)| CharOp::EntryOrDefaultMut {
                key,
                ship_idx,
                corp_idx,
            }),
        2 => (any::<bool>(), ship.clone(), corp.clone())
            .prop_map(|(drop_even_keys, new_ship_idx, new_corp_idx)| CharOp::Retain {
                drop_even_keys,
                new_ship_idx,
                new_corp_idx,
            }),
        1 => corp.clone().prop_map(|shift_corp_idx| CharOp::ValuesMutAll { shift_corp_idx }),
        1 => ship.clone().prop_map(|shift_ship_idx| CharOp::IterMutEven { shift_ship_idx }),
        2 => (key.clone(), key.clone(), ship.clone(), corp.clone())
            .prop_map(|(k1, k2, ship_idx, corp_idx)| CharOp::ExtendTwo {
                k1,
                k2,
                ship_idx,
                corp_idx,
            }),
        1 => Just(CharOp::Clear),
        1 => Just(CharOp::RebuildIndexes),
        2 => Just(CharOp::CloneAndRoundtripJson),
        2 => (key, ship).prop_map(|(temp_key, temp_ship_idx)| CharOp::RollbackClone {
            temp_key,
            temp_ship_idx,
        }),
    ]
}

fn apply_char_op(
    table: &mut IndexedCharacterTable,
    twin: &mut DiffTwinCharTable,
    op: CharOp,
) {
    match op {
        CharOp::Insert {
            key,
            use_different_char_id,
            ship_idx,
            corp_idx,
        } => {
            let cid = if use_different_char_id {
                key + 5_000
            } else {
                key
            };
            let rec = make_char(cid, key, CHAR_SHIPS[ship_idx], CHAR_CORPS[corp_idx]);
            assert_eq!(table.insert(key, rec.clone()), twin.rows.insert(key, rec));
        }
        CharOp::InsertArc {
            key,
            ship_idx,
            corp_idx,
        } => {
            let rec = Arc::new(make_char(
                key,
                key,
                CHAR_SHIPS[ship_idx],
                CHAR_CORPS[corp_idx],
            ));
            let prev_t = table.insert_arc(key, Arc::clone(&rec)).map(|a| (*a).clone());
            let prev_r = twin.rows.insert(key, (*rec).clone());
            assert_eq!(prev_t, prev_r);
        }
        CharOp::Remove { key } => {
            assert_eq!(table.remove(&key), twin.rows.remove(&key));
        }
        CharOp::RemoveEntry { key } => {
            assert_eq!(table.remove_entry(&key), twin.rows.remove_entry(&key));
        }
        CharOp::GetMutLeavePending {
            key,
            change_ship,
            change_corp,
            bump_isk,
        } => {
            let t_mut = table.get_mut(&key);
            let r_mut = twin.rows.get_mut(&key);
            assert_eq!(t_mut.is_some(), r_mut.is_some());
            if let (Some(t), Some(r)) = (t_mut, r_mut) {
                if let Some(si) = change_ship {
                    t.active_ship_id = CHAR_SHIPS[si];
                    r.active_ship_id = CHAR_SHIPS[si];
                }
                if let Some(ci) = change_corp {
                    t.corporation_id = CHAR_CORPS[ci];
                    r.corporation_id = CHAR_CORPS[ci];
                }
                t.balance = IskCents(t.balance.0 + bump_isk);
                r.balance = IskCents(r.balance.0 + bump_isk);
            }
        }
        CharOp::EntryAndModifyOrInsert {
            key,
            mod_ship_idx,
            ins_ship_idx,
            ins_corp_idx,
            post_ship_idx,
        } => {
            let mod_ship = CHAR_SHIPS[mod_ship_idx];
            let ins_ship = CHAR_SHIPS[ins_ship_idx];
            let ins_corp = CHAR_CORPS[ins_corp_idx];
            let t = table
                .entry(key)
                .and_modify(|ch| {
                    ch.active_ship_id = mod_ship;
                })
                .or_insert_with_key(|&k| make_char(k, k, ins_ship, ins_corp));
            let r = twin
                .rows
                .entry(key)
                .and_modify(|ch| {
                    ch.active_ship_id = mod_ship;
                })
                .or_insert_with(|| make_char(key, key, ins_ship, ins_corp));
            if let Some(si) = post_ship_idx {
                t.active_ship_id = CHAR_SHIPS[si];
                r.active_ship_id = CHAR_SHIPS[si];
            }
        }
        CharOp::EntryOrDefaultMut {
            key,
            ship_idx,
            corp_idx,
        } => {
            let t = table.entry(key).or_default();
            t.character_id = key;
            t.active_ship_id = CHAR_SHIPS[ship_idx];
            t.corporation_id = CHAR_CORPS[corp_idx];

            let r = twin.rows.entry(key).or_default();
            r.character_id = key;
            r.active_ship_id = CHAR_SHIPS[ship_idx];
            r.corporation_id = CHAR_CORPS[corp_idx];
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
            twin.rows.retain(|&k, ch| {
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
            assert!(!table.has_pending());
        }
        CharOp::ValuesMutAll { shift_corp_idx } => {
            let corp = CHAR_CORPS[shift_corp_idx];
            for ch in table.values_mut() {
                ch.corporation_id = corp;
            }
            for ch in twin.rows.values_mut() {
                ch.corporation_id = corp;
            }
            assert!(!table.is_indexes_materialized());
            assert!(!table.has_pending());
        }
        CharOp::IterMutEven { shift_ship_idx } => {
            let ship = CHAR_SHIPS[shift_ship_idx];
            for (&k, ch) in table.iter_mut() {
                if k % 2 == 0 {
                    ch.active_ship_id = ship;
                }
            }
            for (&k, ch) in twin.rows.iter_mut() {
                if k % 2 == 0 {
                    ch.active_ship_id = ship;
                }
            }
            assert!(!table.is_indexes_materialized());
            assert!(!table.has_pending());
        }
        CharOp::ExtendTwo {
            k1,
            k2,
            ship_idx,
            corp_idx,
        } => {
            let r1 = make_char(k1, k1, CHAR_SHIPS[ship_idx], CHAR_CORPS[corp_idx]);
            let r2 = make_char(
                k2,
                k2,
                CHAR_SHIPS[(ship_idx + 1) % CHAR_SHIPS.len()],
                CHAR_CORPS[corp_idx],
            );
            table.extend([(k1, r1.clone()), (k2, r2.clone())]);
            twin.rows.extend([(k1, r1), (k2, r2)]);
        }
        CharOp::Clear => {
            table.clear();
            twin.rows.clear();
            assert!(!table.has_pending());
        }
        CharOp::RebuildIndexes => {
            table.rebuild_indexes();
            assert!(table.is_indexes_materialized());
            assert!(!table.has_pending());
        }
        CharOp::CloneAndRoundtripJson => {
            let cloned = table.clone();
            assert_eq!(cloned.has_pending(), table.has_pending());
            if table.is_indexes_materialized() {
                assert!(table.indexes_ptr_eq(&cloned));
            }
            assert!(table.ptr_eq(&cloned));
            assert_eq!(&cloned, table);
            cloned.assert_indexes_consistent();

            let json = serde_json::to_string(table).expect("serialize IndexedCharacterTable");
            let decoded: IndexedCharacterTable =
                serde_json::from_str(&json).expect("deserialize IndexedCharacterTable");
            assert!(!decoded.has_pending());
            assert!(decoded.is_indexes_materialized());
            decoded.assert_indexes_consistent();
            assert_eq!(&decoded, table);
        }
        CharOp::RollbackClone {
            temp_key,
            temp_ship_idx,
        } => {
            let before = table.clone();
            table.insert(
                temp_key,
                make_char(temp_key, temp_key, CHAR_SHIPS[temp_ship_idx], CHAR_CORPS[0]),
            );
            if let Some(mut_ch) = table.get_mut(&temp_key) {
                mut_ch.active_ship_id = CHAR_SHIPS[(temp_ship_idx + 1) % CHAR_SHIPS.len()];
            }
            table.assert_indexes_consistent();
            *table = before;
        }
    }
    twin.rebuild();
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, ..ProptestConfig::default() })]

    #[test]
    fn prop_indexed_item_table_matches_twin_and_split_invariants(
        ops in proptest::collection::vec(arb_item_op(), 1..90)
    ) {
        let mut table = IndexedItemTable::new();
        let mut twin = DiffTwinItemTable::default();
        let keys: Vec<i64> = (1..=16).collect();
        for op in ops {
            apply_item_op(&mut table, &mut twin, op);
            verify_item_table_against_twin(&table, &twin, &keys);
        }
    }

    #[test]
    fn prop_indexed_character_table_matches_twin_and_split_invariants(
        ops in proptest::collection::vec(arb_char_op(), 1..90)
    ) {
        let mut table = IndexedCharacterTable::new();
        let mut twin = DiffTwinCharTable::default();
        let keys: Vec<i64> = (1..=12).collect();
        for op in ops {
            apply_char_op(&mut table, &mut twin, op);
            verify_char_table_against_twin(&table, &twin, &keys);
        }
    }
}

/// Test #2: For EVERY mutator, force a follow-up on the SAME key right after a key-changing `get_mut`.
#[test]
fn forced_same_key_followup_for_every_item_mutator_after_key_changing_get_mut() {
    let loc_a = 60_003_760;
    let loc_b = 60_008_494;
    let loc_c = 30_000_142;
    let owner_a = 90_000_001;
    let owner_b = 90_000_002;
    let owner_c = 98_000_001;
    let key = 42_i64;

    let setup_pending = || -> (IndexedItemTable, DiffTwinItemTable) {
        let mut t = IndexedItemTable::new();
        let mut twin = DiffTwinItemTable::default();
        let rec = make_item(key, key, owner_a, loc_a, InventoryFlag::Hangar, 1);
        t.insert(key, rec.clone());
        t.insert(10, make_item(10, 10, owner_a, loc_a, InventoryFlag::Hangar, 1));
        t.insert(90, make_item(90, 90, owner_a, loc_b, InventoryFlag::Cargo, 1));
        twin.rows.insert(key, rec);
        twin.rows
            .insert(10, make_item(10, 10, owner_a, loc_a, InventoryFlag::Hangar, 1));
        twin.rows
            .insert(90, make_item(90, 90, owner_a, loc_b, InventoryFlag::Cargo, 1));
        let it = t.get_mut(&key).unwrap();
        it.location_id = loc_b;
        it.owner_id = owner_b;
        it.flag = InventoryFlag::Cargo;
        let rt = twin.rows.get_mut(&key).unwrap();
        rt.location_id = loc_b;
        rt.owner_id = owner_b;
        rt.flag = InventoryFlag::Cargo;
        twin.rebuild();
        assert!(t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
        (t, twin)
    };

    // 1. get_mut on same key again
    {
        let (mut t, mut twin) = setup_pending();
        let it = t.get_mut(&key).unwrap();
        it.location_id = loc_c;
        it.owner_id = owner_c;
        it.flag = InventoryFlag::HiSlot0;
        let rt = twin.rows.get_mut(&key).unwrap();
        rt.location_id = loc_c;
        rt.owner_id = owner_c;
        rt.flag = InventoryFlag::HiSlot0;
        twin.rebuild();
        assert!(t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 2. insert on same key
    {
        let (mut t, mut twin) = setup_pending();
        let new_rec = make_item(key, key, owner_c, loc_c, InventoryFlag::DroneBay, 5);
        t.insert(key, new_rec.clone());
        twin.rows.insert(key, new_rec);
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 3. insert_arc on same key
    {
        let (mut t, mut twin) = setup_pending();
        let new_rec = make_item(key, key, owner_c, loc_c, InventoryFlag::DroneBay, 5);
        t.insert_arc(key, Arc::new(new_rec.clone()));
        twin.rows.insert(key, new_rec);
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 4. remove on same key
    {
        let (mut t, mut twin) = setup_pending();
        assert_eq!(t.remove(&key), twin.rows.remove(&key));
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 5. remove_entry on same key
    {
        let (mut t, mut twin) = setup_pending();
        assert_eq!(t.remove_entry(&key), twin.rows.remove_entry(&key));
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 6. entry(same_key).or_insert(...)
    {
        let (mut t, mut twin) = setup_pending();
        let r = t
            .entry(key)
            .or_insert(make_item(key, key, owner_a, loc_a, InventoryFlag::None, 1));
        r.location_id = loc_c;
        twin.rows.get_mut(&key).unwrap().location_id = loc_c;
        twin.rebuild();
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 7. entry(same_key).or_insert_with(...)
    {
        let (mut t, mut twin) = setup_pending();
        let r = t
            .entry(key)
            .or_insert_with(|| make_item(key, key, owner_a, loc_a, InventoryFlag::None, 1));
        r.owner_id = owner_c;
        twin.rows.get_mut(&key).unwrap().owner_id = owner_c;
        twin.rebuild();
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 8. entry(same_key).and_modify(...).or_insert(...)
    {
        let (mut t, mut twin) = setup_pending();
        t.entry(key)
            .and_modify(|it| it.location_id = loc_c)
            .or_insert_with(|| unreachable!());
        twin.rows.get_mut(&key).unwrap().location_id = loc_c;
        twin.rebuild();
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 9a. retain dropping same key
    {
        let (mut t, mut twin) = setup_pending();
        t.retain(|&id, _| id != key);
        twin.rows.retain(|&id, _| id != key);
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 9b. retain keeping + mutating same key
    {
        let (mut t, mut twin) = setup_pending();
        t.retain(|&id, it| {
            if id == key {
                it.location_id = loc_c;
                it.flag = InventoryFlag::HiSlot0;
            }
            true
        });
        twin.rows.get_mut(&key).unwrap().location_id = loc_c;
        twin.rows.get_mut(&key).unwrap().flag = InventoryFlag::HiSlot0;
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 10. clear
    {
        let (mut t, mut twin) = setup_pending();
        t.clear();
        twin.rows.clear();
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 11. iter_mut touching same key
    {
        let (mut t, mut twin) = setup_pending();
        for (&id, it) in t.iter_mut() {
            if id == key {
                it.location_id = loc_c;
            }
        }
        twin.rows.get_mut(&key).unwrap().location_id = loc_c;
        twin.rebuild();
        assert!(!t.is_indexes_materialized());
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 12. values_mut touching same key
    {
        let (mut t, mut twin) = setup_pending();
        for it in t.values_mut() {
            if it.item_id == key {
                it.owner_id = owner_c;
            }
        }
        twin.rows.get_mut(&key).unwrap().owner_id = owner_c;
        twin.rebuild();
        assert!(!t.is_indexes_materialized());
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 13. extend updating same key
    {
        let (mut t, mut twin) = setup_pending();
        let rep = make_item(key, key, owner_c, loc_c, InventoryFlag::HiSlot0, 3);
        t.extend([(key, rep.clone())]);
        twin.rows.extend([(key, rep)]);
        twin.rebuild();
        assert!(!t.has_pending());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
    // 14. rebuild_indexes
    {
        let (mut t, twin) = setup_pending();
        t.rebuild_indexes();
        assert!(!t.has_pending());
        assert!(t.is_indexes_materialized());
        verify_item_table_against_twin(&t, &twin, &[10, key, 90]);
    }
}

/// Test #2 (Character mirror): every mutator on same key right after key-changing `get_mut`.
#[test]
fn forced_same_key_followup_for_every_character_mutator_after_key_changing_get_mut() {
    let key = 90_000_042_i64;
    let ship_a = 100_000_001;
    let ship_b = 100_000_002;
    let ship_c = 100_000_003;
    let corp_a = 98_000_001;
    let corp_b = 98_000_002;
    let corp_c = 1_000_009;

    let setup_pending = || -> (IndexedCharacterTable, DiffTwinCharTable) {
        let mut t = IndexedCharacterTable::new();
        let mut twin = DiffTwinCharTable::default();
        t.insert(90_000_010, make_char(90_000_010, 1, ship_a, corp_a));
        t.insert(key, make_char(key, 2, ship_a, corp_a));
        t.insert(90_000_090, make_char(90_000_090, 3, ship_b, corp_b));
        twin.rows
            .insert(90_000_010, make_char(90_000_010, 1, ship_a, corp_a));
        twin.rows.insert(key, make_char(key, 2, ship_a, corp_a));
        twin.rows
            .insert(90_000_090, make_char(90_000_090, 3, ship_b, corp_b));
        let ch = t.get_mut(&key).unwrap();
        ch.active_ship_id = ship_b;
        ch.corporation_id = corp_b;
        let rt = twin.rows.get_mut(&key).unwrap();
        rt.active_ship_id = ship_b;
        rt.corporation_id = corp_b;
        twin.rebuild();
        assert!(t.has_pending());
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
        (t, twin)
    };

    // 1. get_mut -> pod (0)
    {
        let (mut t, mut twin) = setup_pending();
        let ch = t.get_mut(&key).unwrap();
        ch.active_ship_id = 0;
        ch.corporation_id = corp_c;
        let rt = twin.rows.get_mut(&key).unwrap();
        rt.active_ship_id = 0;
        rt.corporation_id = corp_c;
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    // 2. insert
    {
        let (mut t, mut twin) = setup_pending();
        let rec = make_char(key, 2, ship_c, corp_c);
        t.insert(key, rec.clone());
        twin.rows.insert(key, rec);
        twin.rebuild();
        assert!(!t.has_pending());
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    // 3. insert_arc
    {
        let (mut t, mut twin) = setup_pending();
        let rec = make_char(key, 2, ship_c, corp_c);
        t.insert_arc(key, Arc::new(rec.clone()));
        twin.rows.insert(key, rec);
        twin.rebuild();
        assert!(!t.has_pending());
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    // 4 & 5. remove & remove_entry
    {
        let (mut t, mut twin) = setup_pending();
        assert_eq!(t.remove(&key), twin.rows.remove(&key));
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    {
        let (mut t, mut twin) = setup_pending();
        assert_eq!(t.remove_entry(&key), twin.rows.remove_entry(&key));
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    // 6-8. entry chains
    {
        let (mut t, mut twin) = setup_pending();
        let ch = t
            .entry(key)
            .and_modify(|c| c.active_ship_id = ship_c)
            .or_insert(make_char(key, 2, ship_a, corp_a));
        ch.corporation_id = corp_c;
        let rt = twin.rows.get_mut(&key).unwrap();
        rt.active_ship_id = ship_c;
        rt.corporation_id = corp_c;
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    // 9. retain
    {
        let (mut t, mut twin) = setup_pending();
        t.retain(|&id, ch| {
            if id == key {
                ch.active_ship_id = -1;
            }
            true
        });
        twin.rows.get_mut(&key).unwrap().active_ship_id = -1;
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    // 10-14. clear, iter_mut, values_mut, extend, rebuild_indexes
    {
        let (mut t, mut twin) = setup_pending();
        t.clear();
        twin.rows.clear();
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    {
        let (mut t, mut twin) = setup_pending();
        for (&id, ch) in t.iter_mut() {
            if id == key {
                ch.corporation_id = corp_c;
            }
        }
        twin.rows.get_mut(&key).unwrap().corporation_id = corp_c;
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    {
        let (mut t, mut twin) = setup_pending();
        for ch in t.values_mut() {
            if ch.character_id == key {
                ch.active_ship_id = ship_c;
            }
        }
        twin.rows.get_mut(&key).unwrap().active_ship_id = ship_c;
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    {
        let (mut t, mut twin) = setup_pending();
        let rep = make_char(key, 2, ship_c, corp_c);
        t.extend([(key, rep.clone())]);
        twin.rows.extend([(key, rep)]);
        twin.rebuild();
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
    {
        let (mut t, twin) = setup_pending();
        t.rebuild_indexes();
        assert!(!t.has_pending());
        verify_char_table_against_twin(&t, &twin, &[90_000_010, key, 90_000_090]);
    }
}

/// Test #3: Entry chains (`and_modify` changing key followed by `or_insert`, and `or_insert_with` on
/// vacant followed by key change through returned `&mut`).
#[test]
fn entry_chains_and_modify_and_vacant_post_insert_mutations() {
    let mut items = IndexedItemTable::new();
    items.insert(
        10,
        make_item(10, 10, 90_001, 60_003_760, InventoryFlag::Hangar, 1),
    );

    // 1. Occupied: and_modify changes key (`60_003_760 -> 60_008_494`), then or_insert hands out
    //    `&mut` captured at `60_008_494` (`D2`), caller moves again to `30_000_142`.
    let r = items
        .entry(10)
        .and_modify(|it| {
            it.location_id = 60_008_494;
            it.flag = InventoryFlag::Cargo;
        })
        .or_insert(make_item(
            10,
            10,
            90_001,
            1_000_000_001,
            InventoryFlag::None,
            1,
        ));
    r.location_id = 30_000_142;
    r.flag = InventoryFlag::HiSlot0;
    assert!(items.has_pending());
    items.assert_indexes_consistent();
    assert_eq!(items.ids_in_location(30_000_142).collect::<Vec<_>>(), vec![10]);
    assert!(items.ids_in_location(60_008_494).next().is_none());

    // 2. Vacant: `or_insert_with` inserts at `60_003_760`, caller mutates returned `&mut` to `60_008_494`.
    let v = items.entry(20).or_insert_with(|| {
        make_item(20, 20, 90_001, 60_003_760, InventoryFlag::Hangar, 4)
    });
    v.location_id = 60_008_494;
    v.owner_id = 90_002;
    assert!(items.has_pending());
    items.assert_indexes_consistent();
    assert_eq!(items.ids_in_location(60_008_494).collect::<Vec<_>>(), vec![20]);
    assert_eq!(items.ids_owned_by(90_002).collect::<Vec<_>>(), vec![20]);
    assert!(items.ids_in_location(60_003_760).next().is_none());

    // Character table mirrors.
    let mut chars = IndexedCharacterTable::new();
    chars.insert(1, make_char(1, 1, 100_001, 98_001));
    let ch1 = chars
        .entry(1)
        .and_modify(|c| {
            c.active_ship_id = 100_002;
            c.corporation_id = 98_002;
        })
        .or_insert(make_char(1, 1, 100_003, 98_003));
    ch1.active_ship_id = 100_003;
    assert!(chars.has_pending());
    chars.assert_indexes_consistent();
    assert_eq!(chars.ids_by_active_ship(100_003).collect::<Vec<_>>(), vec![1]);

    let ch2 = chars
        .entry(2)
        .or_insert_with(|| make_char(2, 2, 100_001, 98_001));
    ch2.active_ship_id = 0;
    ch2.corporation_id = 98_002;
    assert!(chars.has_pending());
    chars.assert_indexes_consistent();
    assert!(chars.ids_by_active_ship(100_001).next().is_none());
    assert_eq!(chars.ids_by_corporation(98_002).collect::<Vec<_>>(), vec![1, 2]);
}

/// Test #4: Clone while pending shares raw index (`D6`), and two clones stay accurate as they diverge.
#[test]
fn clone_while_pending_shares_indexes_and_both_clones_diverge_safely() {
    let mut t1 = IndexedItemTable::new();
    t1.insert(10, make_item(10, 10, 90_001, 60_003_760, InventoryFlag::Hangar, 1));
    t1.insert(20, make_item(20, 20, 90_001, 60_003_760, InventoryFlag::Hangar, 1));

    let row = t1.get_mut(&10).unwrap();
    row.location_id = 60_008_494;
    row.flag = InventoryFlag::Cargo;
    assert!(t1.has_pending());

    let mut t2 = t1.clone();
    assert!(t1.ptr_eq(&t2));
    assert!(t1.indexes_ptr_eq(&t2));
    assert!(t2.has_pending());
    t1.assert_indexes_consistent();
    t2.assert_indexes_consistent();

    // Diverge t1 (move 10 further + insert 30) and t2 (remove 10 + move 20) independently.
    t1.get_mut(&10).unwrap().location_id = 30_000_142;
    t1.insert(30, make_item(30, 30, 90_002, 30_000_142, InventoryFlag::Cargo, 1));
    t2.remove(&10);
    t2.get_mut(&20).unwrap().owner_id = 90_002;

    t1.assert_indexes_consistent();
    t2.assert_indexes_consistent();
    assert_eq!(t1.ids_in_location(30_000_142).collect::<Vec<_>>(), vec![10, 30]);
    assert_eq!(t1.ids_in_location(60_003_760).collect::<Vec<_>>(), vec![20]);
    assert!(t2.ids_in_location(30_000_142).next().is_none());
    assert!(t2.ids_in_location(60_008_494).next().is_none());
    assert_eq!(t2.ids_owned_by(90_002).collect::<Vec<_>>(), vec![20]);

    // Character mirror.
    let mut c1 = IndexedCharacterTable::new();
    c1.insert(1, make_char(1, 1, 100_001, 98_001));
    c1.get_mut(&1).unwrap().active_ship_id = 100_002;
    let mut c2 = c1.clone();
    assert!(c1.indexes_ptr_eq(&c2));
    assert!(c2.has_pending());
    c1.get_mut(&1).unwrap().corporation_id = 98_002;
    c2.remove(&1);
    c1.assert_indexes_consistent();
    c2.assert_indexes_consistent();
    assert_eq!(c1.ids_by_corporation(98_002).collect::<Vec<_>>(), vec![1]);
    assert!(c2.is_empty());
}

/// Test #5 & Contract §4.2: Committed tx ending in key-changing `get_mut`, read back via `read_state()`,
/// then erroring, panicking, and `FailAtCommit` transactions on top of it, plus SQLite reopen.
#[test]
fn sqlite_tx_committed_pending_get_mut_read_state_and_rollbacks() {
    let dir = TestTempDir::new("sqlite_rollback_d7");
    let db_path = dir.path().join("world.sqlite");

    let station_id = 60_003_760_i64;
    let other_station = 60_008_494_i64;
    let ship_a = 200_100_001_i64;
    let ship_b = 200_100_002_i64;
    let cargo_id = 200_100_003_i64;
    let char_a = 90_100_001_i64;
    let char_b = 90_100_002_i64;
    let corp_a = 98_100_001_i64;
    let corp_b = 98_100_002_i64;

    {
        let repo = WorldRepository::open_sqlite(&db_path).expect("open_sqlite");

        // 1. Seed baseline.
        repo.tx("seed_indexed", |wtx| -> Result<(), TxError> {
            wtx.snap
                .characters
                .insert(char_a, make_char(char_a, char_a, ship_a, corp_a));
            wtx.snap
                .characters
                .insert(char_b, make_char(char_b, char_b, 0, corp_b));
            wtx.snap.items.insert(
                ship_a,
                make_item(ship_a, ship_a, char_a, station_id, InventoryFlag::Hangar, 1),
            );
            wtx.snap.items.insert(
                ship_b,
                make_item(ship_b, ship_b, char_b, station_id, InventoryFlag::Hangar, 1),
            );
            wtx.snap.items.insert(
                cargo_id,
                make_item(cargo_id, cargo_id, char_a, ship_a, InventoryFlag::Cargo, 10),
            );
            Ok(())
        })
        .expect("seed tx");

        // 2. Committed tx whose LAST operations are key-changing `get_mut`s (no trailing settle inside closure).
        repo.tx("commit_ending_in_get_mut", |wtx| -> Result<(), TxError> {
            let it = wtx.snap.items.get_mut(&cargo_id).expect("cargo_id");
            it.location_id = ship_b;
            it.owner_id = char_b;
            it.flag = InventoryFlag::Hangar;

            let ch = wtx.snap.characters.get_mut(&char_a).expect("char_a");
            ch.active_ship_id = ship_b;
            ch.corporation_id = corp_b;
            Ok(())
        })
        .expect("commit_ending_in_get_mut");

        // Read back via `read_state()` — D7 settled before publishing!
        let published = repo.read_state();
        assert!(!published.items.has_pending());
        assert!(!published.characters.has_pending());
        assert!(published.items.is_indexes_materialized());
        assert!(published.characters.is_indexes_materialized());
        published.items.assert_indexes_consistent();
        published.characters.assert_indexes_consistent();
        assert_eq!(
            published.items.ids_in_location(ship_b).collect::<Vec<_>>(),
            vec![cargo_id]
        );
        assert!(published.items.ids_in_location(ship_a).next().is_none());
        assert_eq!(
            published
                .characters
                .ids_by_active_ship(ship_b)
                .collect::<Vec<_>>(),
            vec![char_a]
        );
        assert_eq!(
            published
                .characters
                .ids_by_corporation(corp_b)
                .collect::<Vec<_>>(),
            vec![char_a, char_b]
        );

        // Also verify committing a tx that dropped indexes via `values_mut()` rebuilds before publish (`D7`).
        repo.tx("commit_after_values_mut", |wtx| -> Result<(), TxError> {
            for it in wtx.snap.items.values_mut() {
                if it.item_id == ship_b {
                    it.location_id = other_station;
                }
            }
            Ok(())
        })
        .expect("commit_after_values_mut");
        let after_vm = repo.read_state();
        assert!(after_vm.items.is_indexes_materialized());
        assert!(!after_vm.items.has_pending());
        after_vm.items.assert_indexes_consistent();
        assert_eq!(
            after_vm
                .items
                .ids_in_location(other_station)
                .collect::<Vec<_>>(),
            vec![ship_b]
        );

        // 3a. Erroring tx on top (mutating via key-changing get_mut before returning Err).
        let err_res: Result<(), TxError> = repo.tx("err_rollback", |wtx| {
            let it = wtx.snap.items.get_mut(&cargo_id).unwrap();
            it.location_id = other_station;
            let ch = wtx.snap.characters.get_mut(&char_b).unwrap();
            ch.active_ship_id = ship_a;
            Err(TxError::Persist("intentional tx error".into()))
        });
        assert!(err_res.is_err());

        // 3b. Panicking tx on top (mutating via key-changing get_mut before panic!).
        let panic_res: Result<(), TxError> = repo.tx("panic_rollback", |wtx| {
            let it = wtx.snap.items.get_mut(&cargo_id).unwrap();
            it.location_id = station_id;
            let ch = wtx.snap.characters.get_mut(&char_a).unwrap();
            ch.active_ship_id = 0;
            panic!("intentional tx panic");
        });
        assert!(matches!(panic_res, Err(TxError::Panicked { .. })));

        // 3c. FailAtCommit tx on top (`D8`: wholesale rollback discards pending mutations).
        repo.set_fault_plan_for_test(TxFaultPlan::FailAtCommit);
        let fault_res = repo.tx("fault_at_commit_rollback", |wtx| -> Result<(), TxError> {
            let it = wtx.snap.items.get_mut(&cargo_id).unwrap();
            it.location_id = other_station;
            let ch = wtx.snap.characters.get_mut(&char_b).unwrap();
            ch.corporation_id = corp_a;
            Ok(())
        });
        assert!(fault_res.is_err());

        // Verify read_state() still matches committed post-step-2 state.
        let still_ok = repo.read_state();
        assert!(!still_ok.items.has_pending());
        assert!(!still_ok.characters.has_pending());
        still_ok.items.assert_indexes_consistent();
        still_ok.characters.assert_indexes_consistent();
        assert_eq!(
            still_ok.items.ids_in_location(ship_b).collect::<Vec<_>>(),
            vec![cargo_id]
        );
        assert_eq!(
            still_ok.items.ids_in_location(other_station).collect::<Vec<_>>(),
            vec![ship_b]
        );
        assert_eq!(
            still_ok
                .characters
                .ids_by_active_ship(ship_b)
                .collect::<Vec<_>>(),
            vec![char_a]
        );
        assert_eq!(
            still_ok
                .characters
                .ids_by_corporation(corp_b)
                .collect::<Vec<_>>(),
            vec![char_a, char_b]
        );
    }

    // 4. Reopen from SQLite and verify immediate index consistency on load.
    let reopened = WorldRepository::open_sqlite(&db_path).expect("reopen_sqlite");
    let state = reopened.read_state();
    assert!(!state.items.has_pending());
    assert!(!state.characters.has_pending());
    state.items.assert_indexes_consistent();
    state.characters.assert_indexes_consistent();
    assert_eq!(
        state.items.ids_in_location(ship_b).collect::<Vec<_>>(),
        vec![cargo_id]
    );
    assert_eq!(
        state
            .items
            .ids_in_location(other_station)
            .collect::<Vec<_>>(),
        vec![ship_b]
    );
    assert_eq!(
        state
            .characters
            .ids_by_active_ship(ship_b)
            .collect::<Vec<_>>(),
        vec![char_a]
    );
    assert_eq!(
        state
            .characters
            .ids_by_corporation(corp_b)
            .collect::<Vec<_>>(),
        vec![char_a, char_b]
    );
}

/// Test #6: Panics inside `and_modify`, `retain`, and `or_insert_with` closures leave indexes
/// completely consistent and unwind-safe.
#[test]
fn panics_in_and_modify_retain_and_or_insert_with_stay_consistent() {
    // Items: and_modify panic (key mutated before panic -> pending holds old key!)
    let mut items = IndexedItemTable::new();
    items.insert(
        10,
        make_item(10, 10, 90_001, 60_003_760, InventoryFlag::Hangar, 1),
    );
    items.insert(
        20,
        make_item(20, 20, 90_001, 60_003_760, InventoryFlag::Hangar, 1),
    );

    let r1 = catch_unwind(AssertUnwindSafe(|| {
        let _ = items.entry(10).and_modify(|it| {
            it.location_id = 60_008_494;
            it.flag = InventoryFlag::Cargo;
            panic!("panic in item and_modify");
        });
    }));
    assert!(r1.is_err());
    assert!(items.has_pending());
    items.assert_indexes_consistent();
    assert_eq!(
        items.ids_in_location(60_008_494).collect::<Vec<_>>(),
        vec![10]
    );

    // Items: retain panic mid-iteration (raw index dropped, pending cleared)
    let r2 = catch_unwind(AssertUnwindSafe(|| {
        items.retain(|&k, it| {
            if k == 10 {
                it.location_id = 30_000_142;
                true
            } else {
                panic!("panic in item retain");
            }
        });
    }));
    assert!(r2.is_err());
    assert!(!items.is_indexes_materialized());
    assert!(!items.has_pending());
    items.assert_indexes_consistent();
    assert_eq!(
        items.ids_in_location(30_000_142).collect::<Vec<_>>(),
        vec![10]
    );

    // Items: or_insert_with panic on vacant key (key not inserted, indexes untouched)
    let r3 = catch_unwind(AssertUnwindSafe(|| {
        let _ = items.entry(99).or_insert_with(|| -> InventoryItemRecord {
            panic!("panic in item or_insert_with");
        });
    }));
    assert!(r3.is_err());
    assert!(!items.contains_key(&99));
    items.assert_indexes_consistent();

    // Characters mirror.
    let mut chars = IndexedCharacterTable::new();
    chars.insert(1, make_char(1, 1, 100_001, 98_001));
    chars.insert(2, make_char(2, 2, 100_001, 98_001));

    let c1 = catch_unwind(AssertUnwindSafe(|| {
        let _ = chars.entry(1).and_modify(|ch| {
            ch.active_ship_id = 100_002;
            ch.corporation_id = 98_002;
            panic!("panic in char and_modify");
        });
    }));
    assert!(c1.is_err());
    assert!(chars.has_pending());
    chars.assert_indexes_consistent();
    assert_eq!(chars.ids_by_active_ship(100_002).collect::<Vec<_>>(), vec![1]);

    let c2 = catch_unwind(AssertUnwindSafe(|| {
        chars.retain(|&k, ch| {
            if k == 1 {
                ch.active_ship_id = 0;
                true
            } else {
                panic!("panic in char retain");
            }
        });
    }));
    assert!(c2.is_err());
    assert!(!chars.is_indexes_materialized());
    assert!(!chars.has_pending());
    chars.assert_indexes_consistent();
    assert!(chars.ids_by_active_ship(100_002).next().is_none());

    let c3 = catch_unwind(AssertUnwindSafe(|| {
        let _ = chars.entry(99).or_insert_with(|| -> CharacterRecord {
            panic!("panic in char or_insert_with");
        });
    }));
    assert!(c3.is_err());
    assert!(!chars.contains_key(&99));
    chars.assert_indexes_consistent();
}

/// Test #7 & D4: Ordering with pending ID below, inside, and above the returned range, plus `&self`
/// query after `values_mut()`/`iter_mut()` dropped the index.
#[test]
fn pending_overlay_ordering_below_inside_above_and_dropped_index_query() {
    let target_loc = 60_003_760_i64;
    let other_loc = 60_008_494_i64;
    let owner = 90_000_001_i64;

    // 1. Moving INTO target range at below (5), inside (15), above (40).
    for (moving_id, want) in [
        (5_i64, vec![5_i64, 10, 20, 30]),
        (15_i64, vec![10_i64, 15, 20, 30]),
        (40_i64, vec![10_i64, 20, 30, 40]),
    ] {
        let mut t = IndexedItemTable::new();
        for id in [10, 20, 30] {
            t.insert(id, make_item(id, id, owner, target_loc, InventoryFlag::Hangar, 1));
        }
        t.insert(
            moving_id,
            make_item(moving_id, moving_id, owner, other_loc, InventoryFlag::Cargo, 1),
        );
        let r = t.get_mut(&moving_id).unwrap();
        r.location_id = target_loc;
        r.flag = InventoryFlag::Hangar;
        assert!(t.has_pending());
        assert_eq!(t.ids_in_location(target_loc).collect::<Vec<_>>(), want);
        assert_eq!(
            t.ids_in_location_with_flag(target_loc, InventoryFlag::Hangar)
                .collect::<Vec<_>>(),
            want
        );
        assert!(t.ids_in_location(other_loc).next().is_none());
        t.assert_indexes_consistent();
    }

    // 2. Moving OUT OF target range at first (10), middle (20), last (30).
    for (leaving_id, want) in [
        (10_i64, vec![20_i64, 30]),
        (20_i64, vec![10_i64, 30]),
        (30_i64, vec![10_i64, 20]),
    ] {
        let mut t = IndexedItemTable::new();
        for id in [10, 20, 30] {
            t.insert(id, make_item(id, id, owner, target_loc, InventoryFlag::Hangar, 1));
        }
        t.get_mut(&leaving_id).unwrap().location_id = other_loc;
        assert!(t.has_pending());
        assert_eq!(t.ids_in_location(target_loc).collect::<Vec<_>>(), want);
        assert_eq!(t.ids_in_location(other_loc).collect::<Vec<_>>(), vec![leaving_id]);
        t.assert_indexes_consistent();
    }

    // 3. Characters active_ship ordering below/inside/above.
    for (moving_id, want) in [
        (5_i64, vec![5_i64, 10, 20, 30]),
        (15_i64, vec![10_i64, 15, 20, 30]),
        (40_i64, vec![10_i64, 20, 30, 40]),
    ] {
        let mut c = IndexedCharacterTable::new();
        for id in [10, 20, 30] {
            c.insert(id, make_char(id, id, 100_001, 98_001));
        }
        c.insert(moving_id, make_char(moving_id, moving_id, 0, 98_002));
        c.get_mut(&moving_id).unwrap().active_ship_id = 100_001;
        assert!(c.has_pending());
        assert_eq!(c.ids_by_active_ship(100_001).collect::<Vec<_>>(), want);
        c.assert_indexes_consistent();
    }

    // 4. D4: `&self` query on a table whose index was dropped returns exact results (and rebuilds).
    let mut dropped = IndexedItemTable::new();
    dropped.insert(1, make_item(1, 1, owner, target_loc, InventoryFlag::Hangar, 1));
    dropped.insert(2, make_item(2, 2, owner, target_loc, InventoryFlag::Hangar, 1));
    for it in dropped.values_mut() {
        if it.item_id == 2 {
            it.location_id = other_loc;
            it.flag = InventoryFlag::Cargo;
        }
    }
    assert!(!dropped.is_indexes_materialized());
    assert_eq!(dropped.ids_in_location(other_loc).collect::<Vec<_>>(), vec![2]);
    assert!(dropped.is_indexes_materialized());
    assert_eq!(dropped.ids_in_location(target_loc).collect::<Vec<_>>(), vec![1]);
}

#[test]
fn descendants_bfs_order_and_cycle_guard() {
    let mut table = IndexedItemTable::new();
    let station = 60_003_760_i64;
    let ship = 100_001_i64;
    let can_a = 100_002_i64;
    let can_b = 100_003_i64;
    let nested_mod = 100_004_i64;
    let cargo_item = 100_005_i64;

    table.insert(ship, make_item(ship, ship, 90_001, station, InventoryFlag::Hangar, 1));
    table.insert(can_a, make_item(can_a, can_a, 90_001, ship, InventoryFlag::Cargo, 1));
    table.insert(can_b, make_item(can_b, can_b, 90_001, ship, InventoryFlag::Cargo, 1));
    table.insert(nested_mod, make_item(nested_mod, nested_mod, 90_001, can_a, InventoryFlag::None, 1));
    table.insert(cargo_item, make_item(cargo_item, cargo_item, 90_001, can_b, InventoryFlag::None, 5));

    assert_eq!(
        table.descendant_ids(station),
        vec![ship, can_a, can_b, nested_mod, cargo_item]
    );
    assert_eq!(table.descendants(station).len(), 5);

    // Cycle safety: self-loop (both with child `nested_mod` and standalone), 2-cycle, and 3-cycle
    // terminate cleanly without emitting `root_id`.
    table.get_mut(&can_a).unwrap().location_id = can_a;
    assert_eq!(table.descendant_ids(can_a), vec![nested_mod]);

    let self_only = 199_999_i64;
    table.insert(
        self_only,
        make_item(self_only, self_only, 90_001, self_only, InventoryFlag::Cargo, 1),
    );
    assert!(table.descendant_ids(self_only).is_empty());

    let pair_a = 200_010_i64;
    let pair_b = 200_011_i64;
    table.insert(pair_a, make_item(pair_a, pair_a, 90_001, pair_b, InventoryFlag::Cargo, 1));
    table.insert(pair_b, make_item(pair_b, pair_b, 90_001, pair_a, InventoryFlag::Cargo, 1));
    assert_eq!(table.descendant_ids(pair_a), vec![pair_b]);

    let c1 = 200_001_i64;
    let c2 = 200_002_i64;
    let c3 = 200_003_i64;
    table.insert(c1, make_item(c1, c1, 90_001, c3, InventoryFlag::Cargo, 1));
    table.insert(c2, make_item(c2, c2, 90_001, c1, InventoryFlag::Cargo, 1));
    table.insert(c3, make_item(c3, c3, 90_001, c2, InventoryFlag::Cargo, 1));
    assert_eq!(table.descendant_ids(c1), vec![c2, c3]);

    // Unsettled pending edge inside BFS still traverses accurately (`D4`).
    let leaf = 200_004_i64;
    table.insert(leaf, make_item(leaf, leaf, 90_001, station, InventoryFlag::Hangar, 1));
    table.get_mut(&leaf).unwrap().location_id = c3;
    assert_eq!(table.descendant_ids(c1), vec![c2, c3, leaf]);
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

    for (id, flag) in [
        (1_000_001, InventoryFlag::Hangar),
        (1_000_002, InventoryFlag::Hangar),
        (1_000_003, InventoryFlag::Hangar),
        (container_id, InventoryFlag::Cargo),
        (1_000_005, InventoryFlag::Cargo),
    ] {
        table.insert(id, make_item(id, id, target_owner, target_loc, flag, 1));
    }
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
        "indexed queries must never invoke full-table touch walks"
    );
    assert!(
        query_elapsed < Duration::from_millis(10),
        "1M-item indexed queries took {query_elapsed:?} (expected < 10ms)"
    );

    // O(1) structural clone + single-row indexed mutation + overlaid queries on 1M-item table.
    let t_clone_mut = Instant::now();
    let before = table.clone();
    assert!(before.ptr_eq(&table));
    assert!(before.indexes_ptr_eq(&table));
    if let Some(item) = table.get_mut(&1_000_005) {
        item.location_id = 999_000_002;
    }
    let after_before: Vec<i64> = before.ids_in_location(target_loc).collect();
    let after_old: Vec<i64> = table.ids_in_location(target_loc).collect();
    let after_new: Vec<i64> = table.ids_in_location(999_000_002).collect();
    let clone_mut_elapsed = t_clone_mut.elapsed();
    assert_eq!(
        thread_cow_full_touch_for_test(),
        0,
        "clone + single-row get_mut + overlaid queries must perform 0 full-table touches"
    );
    assert!(
        clone_mut_elapsed < Duration::from_millis(10),
        "1M-item O(1) clone + get_mut + overlaid query took {clone_mut_elapsed:?} (expected < 10ms)"
    );
    assert_eq!(
        after_before,
        vec![1_000_001, 1_000_002, 1_000_003, container_id, 1_000_005]
    );
    assert_eq!(
        after_old,
        vec![1_000_001, 1_000_002, 1_000_003, container_id]
    );
    assert_eq!(after_new, vec![1_000_005]);
}

#[test]
fn snapshot_clone_sharing_non_indexed_mutation_get_any_item_mut_and_json_roundtrip() {
    let mut snap = WorldStateSnapshot::default();
    snap.items.insert(
        10,
        make_item(10, 10, 90_001, 60_003_760, InventoryFlag::Hangar, 5),
    );
    snap.characters
        .insert(90_001, make_char(90_001, 90_001, 10, 98_001));

    let cloned = snap.clone();
    assert!(snap.items.ptr_eq(&cloned.items));
    assert!(snap.items.indexes_ptr_eq(&cloned.items));
    assert!(snap.characters.ptr_eq(&cloned.characters));
    assert!(snap.characters.indexes_ptr_eq(&cloned.characters));

    // Non-indexed mutation followed by settle preserves index OrdSet structural sharing.
    let mut non_idx_edit = cloned;
    non_idx_edit.items.get_mut(&10).unwrap().quantity += 3;
    non_idx_edit.characters.get_mut(&90_001).unwrap().balance = IskCents(42_000);
    non_idx_edit.settle_secondary_indexes();
    assert!(snap.items.indexes_ptr_eq(&non_idx_edit.items));
    assert!(snap.characters.indexes_ptr_eq(&non_idx_edit.characters));
    assert!(!snap.items.ptr_eq(&non_idx_edit.items));

    // get_any_item_mut + materialize_transient_item keep persistent indexes accurate via `&mut`.
    non_idx_edit.insert_transient_item(make_item(
        20,
        20,
        90_001,
        30_000_142,
        InventoryFlag::None,
        1,
    ));
    assert!(!non_idx_edit.items.contains_key(&20));
    if let Some(tr) = non_idx_edit.get_any_item_mut(20) {
        tr.location_id = 60_003_760;
    }
    assert!(non_idx_edit.items.ids_in_location(60_003_760).all(|id| id != 20));

    if let Some(mat) = non_idx_edit.materialize_transient_item(20) {
        mat.flag = InventoryFlag::Cargo;
    }
    non_idx_edit.items.assert_indexes_consistent();
    assert_eq!(
        non_idx_edit
            .items
            .ids_in_location_with_flag(60_003_760, InventoryFlag::Cargo)
            .collect::<Vec<_>>(),
        vec![20]
    );

    // Move persistent item via get_any_item_mut.
    if let Some(it) = non_idx_edit.get_any_item_mut(10) {
        it.location_id = 60_008_494;
    }
    non_idx_edit.items.assert_indexes_consistent();

    // JSON WorldStateSnapshot roundtrip immediately rebuilds settled indexes.
    non_idx_edit.settle_secondary_indexes();
    let json = serde_json::to_string(&non_idx_edit).expect("serialize snapshot");
    let reloaded: WorldStateSnapshot = serde_json::from_str(&json).expect("deserialize snapshot");
    assert!(reloaded.items.is_indexes_materialized());
    assert!(!reloaded.items.has_pending());
    assert!(reloaded.characters.is_indexes_materialized());
    assert!(!reloaded.characters.has_pending());
    reloaded.items.assert_indexes_consistent();
    reloaded.characters.assert_indexes_consistent();
    assert_eq!(
        reloaded
            .items
            .ids_in_location(60_008_494)
            .collect::<Vec<_>>(),
        vec![10]
    );
    assert_eq!(
        reloaded
            .characters
            .ids_by_active_ship(10)
            .collect::<Vec<_>>(),
        vec![90_001]
    );
}

#[test]
fn full_table_walk_counter_zero_on_indexed_queries_point_ops_debug_eq_and_serde() {
    let station = 60_003_760_i64;
    let ship = 100_001_i64;
    let owner = 90_001_i64;
    let corp = 98_001_i64;

    let mut items = IndexedItemTable::with_capacity(8);
    items.insert(ship, make_item(ship, ship, owner, station, InventoryFlag::Hangar, 1));
    items.insert_arc(
        100_002,
        Arc::new(make_item(
            100_002,
            100_002,
            owner,
            ship,
            InventoryFlag::Cargo,
            5,
        )),
    );
    items
        .entry(100_003)
        .and_modify(|r| r.quantity += 1)
        .or_insert(make_item(
            100_003,
            100_003,
            owner,
            ship,
            InventoryFlag::HiSlot0,
            1,
        ));
    items.extend([(
        100_004,
        make_item(100_004, 100_004, owner, station, InventoryFlag::Hangar, 2),
    )]);
    if let Some(r) = items.get_mut(&100_004) {
        r.location_id = ship;
    }
    assert_eq!(items.remove(&100_003).map(|r| r.item_id), Some(100_003));
    items.insert(
        100_005,
        make_item(100_005, 100_005, owner, station, InventoryFlag::Hangar, 1),
    );
    assert!(items.remove_entry(&100_005).is_some());
    items.settle_and_ensure_index();
    items.rebuild_indexes();

    // Point lookups, range, diff, indexed queries, Debug, PartialEq, Clone, serde round-trip.
    assert_eq!(items.len(), 3);
    assert!(!items.is_empty());
    assert!(items.contains_key(&ship));
    assert!(items.get(&ship).is_some());
    assert!(items.get_arc(&ship).is_some());
    assert!(items.get_key_value(&ship).is_some());
    assert_eq!(items[&ship].item_id, ship);
    assert_eq!(items.range(ship..=100_004).count(), 3);
    assert_eq!(items.as_cow_map().len(), 3);

    assert_eq!(items.ids_in_location(station).collect::<Vec<_>>(), vec![ship]);
    assert_eq!(items.items_in_location(station).count(), 1);
    assert_eq!(
        items
            .ids_in_location_with_flag(ship, InventoryFlag::Cargo)
            .collect::<Vec<_>>(),
        vec![100_002]
    );
    assert_eq!(
        items
            .items_in_location_with_flag(ship, InventoryFlag::Cargo)
            .count(),
        1
    );
    assert_eq!(items.ids_owned_by(owner).count(), 3);
    assert_eq!(items.items_owned_by(owner).count(), 3);
    assert_eq!(items.descendant_ids(station), vec![ship, 100_002, 100_004]);
    assert_eq!(items.descendants(station).len(), 3);

    let cloned_items = items.clone();
    assert!(items.ptr_eq(&cloned_items));
    assert!(items.row_ptr_eq(&cloned_items, &ship));
    assert_eq!(items.diff(&cloned_items).count(), 0);
    assert_eq!(items, cloned_items);
    let debug_items = format!("{items:?}");
    assert!(debug_items.contains(&ship.to_string()));
    let items_json = serde_json::to_string(&items).expect("serialize items");
    let items_de: IndexedItemTable =
        serde_json::from_str(&items_json).expect("deserialize items");
    assert_eq!(items_de, items);
    assert_eq!(items.full_table_walk_count(), 0);
    assert_eq!(cloned_items.full_table_walk_count(), 0);
    assert_eq!(items_de.full_table_walk_count(), 0);

    // Constructors from std maps / CowMap also start at 0 walks.
    let from_cow: IndexedItemTable = items.as_cow_map().clone().into();
    let mut btree = BTreeMap::new();
    btree.insert(ship, items[&ship].clone());
    let from_btree: IndexedItemTable = btree.into();
    let mut hmap = std::collections::HashMap::new();
    hmap.insert(ship, items[&ship].clone());
    let from_hash: IndexedItemTable = hmap.into();
    assert_eq!(from_cow.full_table_walk_count(), 0);
    assert_eq!(from_btree.full_table_walk_count(), 0);
    assert_eq!(from_hash.full_table_walk_count(), 0);

    // Lazy rebuild (after dropping index via values_mut) must record 0 walks once counter is reset.
    let _ = items.values_mut().count();
    assert!(!items.is_indexes_materialized());
    items.reset_full_table_walk_count();
    assert_eq!(items.items_in_location(station).count(), 1);
    assert!(items.is_indexes_materialized());
    assert_eq!(items.full_table_walk_count(), 0);
    let _ = items.values_mut().count();
    items.reset_full_table_walk_count();
    let rebuilt_via_clone = items.clone();
    assert_eq!(items.full_table_walk_count(), 0);
    assert_eq!(rebuilt_via_clone.full_table_walk_count(), 0);
    items.clear();
    assert_eq!(items.full_table_walk_count(), 0);

    // Character table mirror.
    let mut chars = IndexedCharacterTable::new();
    chars.insert(owner, make_char(owner, owner, ship, corp));
    chars.insert_arc(
        90_002,
        Arc::new(make_char(90_002, 90_002, 0, corp)),
    );
    chars.entry(90_003).and_modify(|c| c.active_ship_id = 0).or_insert(make_char(
        90_003, 90_003, 100_009, corp,
    ));
    assert!(chars.remove(&90_003).is_some());
    chars.rebuild_indexes();
    assert_eq!(chars.ids_by_active_ship(ship).collect::<Vec<_>>(), vec![owner]);
    assert_eq!(chars.characters_by_active_ship(ship).count(), 1);
    assert_eq!(
        chars.character_by_active_ship(ship).map(|c| c.character_id),
        Some(owner)
    );
    assert_eq!(
        chars.ids_by_corporation(corp).collect::<Vec<_>>(),
        vec![owner, 90_002]
    );
    assert_eq!(chars.characters_by_corporation(corp).count(), 2);
    assert_eq!(chars.range(owner..=90_002).count(), 2);
    let cloned_chars = chars.clone();
    assert_eq!(chars, cloned_chars);
    let debug_chars = format!("{chars:?}");
    assert!(debug_chars.contains(&owner.to_string()));
    let chars_json = serde_json::to_string(&chars).expect("serialize chars");
    let chars_de: IndexedCharacterTable =
        serde_json::from_str(&chars_json).expect("deserialize chars");
    assert_eq!(chars_de, chars);
    assert_eq!(chars.full_table_walk_count(), 0);
    assert_eq!(chars_de.full_table_walk_count(), 0);
    let _ = chars.iter_mut().count();
    chars.reset_full_table_walk_count();
    assert_eq!(chars.characters_by_corporation(corp).count(), 2);
    assert_eq!(chars.full_table_walk_count(), 0);
    chars.clear();
    assert_eq!(chars.full_table_walk_count(), 0);
}

#[test]
fn full_table_walk_counter_increments_exactly_once_per_full_walk_method() {
    let mut items = IndexedItemTable::new();
    items.insert(1, make_item(1, 1, 90_001, 60_003_760, InventoryFlag::Hangar, 1));
    items.insert(2, make_item(2, 2, 90_001, 60_003_760, InventoryFlag::Cargo, 2));
    assert_eq!(items.full_table_walk_count(), 0);

    assert_eq!(items.iter().count(), 2);
    assert_eq!(items.full_table_walk_count(), 1);

    assert_eq!(items.keys().count(), 2);
    assert_eq!(items.full_table_walk_count(), 2);

    assert_eq!(items.values().count(), 2);
    assert_eq!(items.full_table_walk_count(), 3);

    assert_eq!(items.iter_mut().count(), 2);
    assert_eq!(items.full_table_walk_count(), 4);

    assert_eq!(items.values_mut().count(), 2);
    assert_eq!(items.full_table_walk_count(), 5);

    items.retain(|_, _| true);
    assert_eq!(items.full_table_walk_count(), 6);

    let mut ref_count = 0usize;
    for _ in &items {
        ref_count += 1;
    }
    assert_eq!(ref_count, 2);
    assert_eq!(
        items.full_table_walk_count(),
        7,
        "IntoIterator for &IndexedItemTable must not double-count"
    );

    let mut mut_ref_count = 0usize;
    for _ in &mut items {
        mut_ref_count += 1;
    }
    assert_eq!(mut_ref_count, 2);
    assert_eq!(
        items.full_table_walk_count(),
        8,
        "IntoIterator for &mut IndexedItemTable must not double-count"
    );

    let items_observer = items.clone();
    assert_eq!(items_observer.full_table_walk_count(), 8);
    assert_eq!(items.into_iter().count(), 2);
    assert_eq!(items_observer.full_table_walk_count(), 9);

    let mut chars = IndexedCharacterTable::new();
    chars.insert(90_001, make_char(90_001, 90_001, 100_001, 98_001));
    chars.insert(90_002, make_char(90_002, 90_002, 100_002, 98_001));
    assert_eq!(chars.full_table_walk_count(), 0);

    assert_eq!(chars.iter().count(), 2);
    assert_eq!(chars.full_table_walk_count(), 1);

    assert_eq!(chars.keys().count(), 2);
    assert_eq!(chars.full_table_walk_count(), 2);

    assert_eq!(chars.values().count(), 2);
    assert_eq!(chars.full_table_walk_count(), 3);

    assert_eq!(chars.iter_mut().count(), 2);
    assert_eq!(chars.full_table_walk_count(), 4);

    assert_eq!(chars.values_mut().count(), 2);
    assert_eq!(chars.full_table_walk_count(), 5);

    chars.retain(|_, _| true);
    assert_eq!(chars.full_table_walk_count(), 6);

    let mut c_ref_count = 0usize;
    for _ in &chars {
        c_ref_count += 1;
    }
    assert_eq!(c_ref_count, 2);
    assert_eq!(
        chars.full_table_walk_count(),
        7,
        "IntoIterator for &IndexedCharacterTable must not double-count"
    );

    let mut c_mut_ref_count = 0usize;
    for _ in &mut chars {
        c_mut_ref_count += 1;
    }
    assert_eq!(c_mut_ref_count, 2);
    assert_eq!(
        chars.full_table_walk_count(),
        8,
        "IntoIterator for &mut IndexedCharacterTable must not double-count"
    );

    let chars_observer = chars.clone();
    assert_eq!(chars_observer.full_table_walk_count(), 8);
    assert_eq!(chars.into_iter().count(), 2);
    assert_eq!(chars_observer.full_table_walk_count(), 9);
}

#[test]
fn full_table_walk_counter_clone_sharing_reset_and_detach() {
    let mut items_a = IndexedItemTable::new();
    items_a.insert(1, make_item(1, 1, 90_001, 60_003_760, InventoryFlag::Hangar, 1));
    let items_b = items_a.clone();
    assert_eq!(items_a.values().count(), 1);
    assert_eq!(items_a.full_table_walk_count(), 1);
    assert_eq!(items_b.full_table_walk_count(), 1);

    assert_eq!(items_b.keys().count(), 1);
    assert_eq!(items_a.full_table_walk_count(), 2);
    assert_eq!(items_b.full_table_walk_count(), 2);

    items_b.reset_full_table_walk_count();
    assert_eq!(items_a.full_table_walk_count(), 0);
    assert_eq!(items_b.full_table_walk_count(), 0);

    assert_eq!(items_a.iter().count(), 1);
    assert_eq!(items_b.full_table_walk_count(), 1);

    let mut items_c = items_a.clone();
    items_c.detach_full_table_walk_counter();
    assert_eq!(items_c.full_table_walk_count(), 0);
    assert_eq!(items_a.full_table_walk_count(), 1);
    assert_eq!(items_b.full_table_walk_count(), 1);

    assert_eq!(items_c.values().count(), 1);
    assert_eq!(items_c.keys().count(), 1);
    let items_d = items_c.clone();
    assert_eq!(items_d.iter().count(), 1);
    assert_eq!(items_c.full_table_walk_count(), 3);
    assert_eq!(items_d.full_table_walk_count(), 3);
    assert_eq!(items_a.full_table_walk_count(), 1);
    assert_eq!(items_b.full_table_walk_count(), 1);

    let mut chars_a = IndexedCharacterTable::new();
    chars_a.insert(90_001, make_char(90_001, 90_001, 100_001, 98_001));
    let chars_b = chars_a.clone();
    assert_eq!(chars_a.values().count(), 1);
    assert_eq!(chars_b.full_table_walk_count(), 1);
    chars_b.reset_full_table_walk_count();
    assert_eq!(chars_a.full_table_walk_count(), 0);
    assert_eq!(chars_a.keys().count(), 1);

    let mut chars_c = chars_a.clone();
    chars_c.detach_full_table_walk_counter();
    assert_eq!(chars_c.full_table_walk_count(), 0);
    assert_eq!(chars_a.full_table_walk_count(), 1);
    assert_eq!(chars_c.iter().count(), 1);
    assert_eq!(chars_c.full_table_walk_count(), 1);
    assert_eq!(chars_a.full_table_walk_count(), 1);
}

#[test]
fn world_state_snapshot_and_repo_full_table_walk_counter_helpers() {
    let mut snap = WorldStateSnapshot::default();
    snap.items.insert(
        10,
        make_item(10, 10, 90_001, 60_003_760, InventoryFlag::Hangar, 1),
    );
    snap.characters
        .insert(90_001, make_char(90_001, 90_001, 10, 98_001));
    assert_eq!(snap.full_table_walk_counts(), (0, 0));

    assert_eq!(snap.items.values().count(), 1);
    assert_eq!(snap.items.keys().count(), 1);
    assert_eq!(snap.characters.values().count(), 1);
    assert_eq!(snap.full_table_walk_counts(), (2, 1));

    let mut detached = snap.clone();
    assert_eq!(detached.full_table_walk_counts(), (2, 1));
    detached.detach_full_table_walk_counters();
    assert_eq!(detached.full_table_walk_counts(), (0, 0));
    assert_eq!(snap.full_table_walk_counts(), (2, 1));

    assert_eq!(detached.characters.iter().count(), 1);
    assert_eq!(detached.full_table_walk_counts(), (0, 1));
    assert_eq!(snap.full_table_walk_counts(), (2, 1));

    snap.reset_full_table_walk_counts();
    assert_eq!(snap.full_table_walk_counts(), (0, 0));
    assert_eq!(detached.full_table_walk_counts(), (0, 1));

    let repo = WorldRepository::new_empty();
    repo.tx("seed_walk_counter_test", |wtx| -> Result<(), TxError> {
        wtx.snap.items.insert(
            50,
            make_item(50, 50, 90_050, 60_003_760, InventoryFlag::Hangar, 1),
        );
        wtx.snap
            .characters
            .insert(90_050, make_char(90_050, 90_050, 50, 98_001));
        Ok(())
    })
    .expect("seed_walk_counter_test");

    let initial = repo.read_state();
    initial.reset_full_table_walk_counts();
    assert_eq!(initial.full_table_walk_counts(), (0, 0));

    // Indexed queries through read_state() record 0 walks.
    assert_eq!(initial.items.items_in_location(60_003_760).count(), 1);
    assert_eq!(
        initial
            .characters
            .character_by_active_ship(50)
            .map(|c| c.character_id),
        Some(90_050)
    );
    assert_eq!(repo.read_state().full_table_walk_counts(), (0, 0));

    // Full walks inside a transaction accumulate onto published clones cleanly.
    repo.tx("walk_inside_tx", |wtx| -> Result<(), TxError> {
        assert_eq!(wtx.snap.items.values().count(), 1);
        assert_eq!(wtx.snap.characters.iter().count(), 1);
        Ok(())
    })
    .expect("walk_inside_tx");
    assert_eq!(repo.read_state().full_table_walk_counts(), (1, 1));

    repo.read_state().reset_full_table_walk_counts();
    repo.tx("indexed_inside_tx", |wtx| -> Result<(), TxError> {
        assert_eq!(wtx.snap.items.items_in_location(60_003_760).count(), 1);
        assert_eq!(wtx.snap.characters.characters_by_active_ship(50).count(), 1);
        Ok(())
    })
    .expect("indexed_inside_tx");
    assert_eq!(repo.read_state().full_table_walk_counts(), (0, 0));
}

#[test]
fn indexed_alliance_table_pending_stale_duplicate_removal_preserves_active_owner() {
    use crate::types::AllianceRecord;

    let mut alliances = IndexedAllianceTable::new();
    let aid_a = 99_300_001_i64;
    let aid_b = 99_300_002_i64;
    let corp_c = 98_300_001_i64;

    // Seed `aid_a` first with `corp_c`, then `aid_b` claims `corp_c` in `by_member_corp` while
    // leaving a stale duplicate `corp_c` inside `aid_a.member_corp_ids`.
    alliances.insert(
        aid_a,
        AllianceRecord {
            alliance_id: aid_a,
            name: "Alliance A".into(),
            short_name: "ALLA".into(),
            executor_corp_id: 98_300_010,
            member_corp_ids: [corp_c].into_iter().collect(),
        },
    );
    alliances.insert(
        aid_b,
        AllianceRecord {
            alliance_id: aid_b,
            name: "Alliance B".into(),
            short_name: "ALLB".into(),
            executor_corp_id: corp_c,
            member_corp_ids: [corp_c].into_iter().collect(),
        },
    );
    alliances.settle_and_ensure_index();
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));

    // Removing the stale duplicate from `aid_a` leaves `aid_a` pending; `alliance_of_corp(corp_c)`
    // must keep returning `Some(aid_b)` both while pending and after settling.
    alliances
        .get_mut(&aid_a)
        .unwrap()
        .member_corp_ids
        .remove(&corp_c);
    assert!(!alliances.is_settled_with_index());
    assert_eq!(
        alliances.alliance_of_corp(corp_c),
        Some(aid_b),
        "stale removal from aid_a must not mask active owner aid_b while pending"
    );
    alliances.settle_and_ensure_index();
    assert!(alliances.is_settled_with_index());
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));

    // Non-positive alliance IDs inserted and removed must never enter `by_member_corp` or mask `aid_b`.
    alliances.insert(
        0,
        AllianceRecord {
            alliance_id: 0,
            name: "Invalid".into(),
            short_name: "INV".into(),
            executor_corp_id: corp_c,
            member_corp_ids: [corp_c].into_iter().collect(),
        },
    );
    alliances.settle_and_ensure_index();
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));
    alliances.get_mut(&0).unwrap().member_corp_ids.remove(&corp_c);
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));
    alliances.settle_and_ensure_index();
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));
}

#[test]
fn unrelated_alliance_edit_with_stale_duplicate_member_preserves_active_owner() {
    use crate::types::AllianceRecord;

    let mut alliances = IndexedAllianceTable::new();
    let aid_a = 99_300_101_i64;
    let aid_b = 99_300_102_i64;
    let corp_c = 98_300_101_i64;
    let corp_d = 98_300_102_i64;

    // Seed `aid_a` first with `corp_c`, then `aid_b` claims `corp_c` in `by_member_corp` while
    // `corp_c` remains as a stale duplicate in `aid_a.member_corp_ids`.
    alliances.insert(
        aid_a,
        AllianceRecord {
            alliance_id: aid_a,
            name: "Alliance A".into(),
            short_name: "ALLA".into(),
            executor_corp_id: 98_300_110,
            member_corp_ids: [corp_c].into_iter().collect(),
        },
    );
    alliances.insert(
        aid_b,
        AllianceRecord {
            alliance_id: aid_b,
            name: "Alliance B".into(),
            short_name: "ALLB".into(),
            executor_corp_id: corp_c,
            member_corp_ids: [corp_c].into_iter().collect(),
        },
    );
    alliances.settle_and_ensure_index();
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));

    // Unrelated mutable edit on `aid_a` (renaming and adding `corp_d`) while stale `corp_c`
    // stays in `aid_a.member_corp_ids` must preserve `Some(aid_b)` for `corp_c` while pending
    // and after settle, while registering newly added `corp_d` under `aid_a`.
    {
        let al_a = alliances.get_mut(&aid_a).unwrap();
        al_a.name = "Alliance A Renamed".into();
        al_a.member_corp_ids.insert(corp_d);
    }
    assert!(!alliances.is_settled_with_index());
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));
    assert_eq!(alliances.alliance_of_corp(corp_d), Some(aid_a));
    alliances.settle_and_ensure_index();
    assert!(alliances.is_settled_with_index());
    assert_eq!(alliances.alliance_of_corp(corp_c), Some(aid_b));
    assert_eq!(alliances.alliance_of_corp(corp_d), Some(aid_a));

    // If `aid_b` later drops `corp_c`, an unrelated edit on `aid_a` must not resurrect the
    // stale duplicate into active ownership.
    alliances.get_mut(&aid_b).unwrap().member_corp_ids.remove(&corp_c);
    alliances.settle_and_ensure_index();
    assert_eq!(alliances.alliance_of_corp(corp_c), None);

    alliances.get_mut(&aid_a).unwrap().short_name = "AL2A".into();
    assert_eq!(alliances.alliance_of_corp(corp_c), None);
    alliances.settle_and_ensure_index();
    assert_eq!(alliances.alliance_of_corp(corp_c), None);
}
