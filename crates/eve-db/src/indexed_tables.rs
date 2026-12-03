//! Persistent Copy-on-Write secondary-indexed tables for [`WorldStateSnapshot`] (`#1543`).
//!
//! Provides [`IndexedItemTable`] and [`IndexedCharacterTable`], drop-in replacements for
//! `CowMap<i64, InventoryItemRecord>` and `CowMap<i64, CharacterRecord>` that return plain
//! `&mut Record` from `get_mut` and `entry` chains while automatically maintaining persistent
//! `imbl::OrdSet` secondary indexes via a single-slot `pending: Option<(i64, Key)>` settled on
//! every `&mut self` operation, `Clone`, or snapshot publish, and overlaid in `O(1)` on `&self`
//! queries (`D1`–`D10`).

use crate::cow::{
    CowDiffIter, CowMap, IntoIter, Iter, IterMut, Keys, RangeIter, Values, ValuesMut,
};
use crate::types::{
    AllianceRecord, CharacterRecord, InventoryFlag, InventoryItemRecord, KillmailRecord,
};
use imbl::{OrdMap, OrdSet};
use serde::de::{Deserialize, Deserializer};
use serde::ser::{Serialize, Serializer};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::ops::{Index, RangeBounds};
#[cfg(any(test, feature = "testkit"))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

trait SecondaryIndexState<V>: Default + Clone {
    type Key: Clone + Eq;

    fn extract_key(value: &V) -> Self::Key;
    fn insert_row(&mut self, id: i64, key: Self::Key);
    fn remove_row(&mut self, id: i64, key: Self::Key);
    fn update_row(&mut self, id: i64, old: Self::Key, new: Self::Key);
}

fn build_indexes_from_rows<V, I: SecondaryIndexState<V>>(rows: &CowMap<i64, V>) -> I {
    let mut indexes = I::default();
    for (&id, rec) in rows.iter() {
        indexes.insert_row(id, I::extract_key(rec));
    }
    indexes
}

/// Ascending-ID overlay iterator combining a materialized raw `OrdSet` range with at most one
/// unsettled `pending` row (`D4`).
struct OverlaidIdIter<I> {
    raw: I,
    skip_id: Option<i64>,
    inject_id: Option<i64>,
    buffered: Option<i64>,
}

impl<I: Iterator<Item = i64>> Iterator for OverlaidIdIter<I> {
    type Item = i64;

    #[inline]
    fn next(&mut self) -> Option<i64> {
        let next_raw = loop {
            if let Some(b) = self.buffered.take() {
                break Some(b);
            }
            match self.raw.next() {
                Some(id) if Some(id) == self.skip_id => continue,
                other => break other,
            }
        };
        match (next_raw, self.inject_id) {
            (Some(r), Some(inj)) if inj <= r => {
                self.inject_id = None;
                if inj < r {
                    self.buffered = Some(r);
                }
                Some(inj)
            }
            (Some(r), _) => Some(r),
            (None, Some(inj)) => {
                self.inject_id = None;
                Some(inj)
            }
            (None, None) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ItemIndexKey {
    location_id: i64,
    owner_id: i64,
    flag: u16,
    type_id: u32,
}

#[derive(Clone, Default)]
struct ItemIndexes {
    by_location: OrdSet<(i64, i64)>,
    by_location_flag: OrdSet<(i64, u16, i64)>,
    by_owner: OrdSet<(i64, i64)>,
    // Corp office folders (type_id == 27) indexed by (corp_id, station_id, item_id) and (station_id, corp_id, item_id).
    by_corp_office: OrdSet<(i64, i64, i64)>,
    by_station_office: OrdSet<(i64, i64, i64)>,
}

const CORP_OFFICE_TYPE_ID: u32 = 27;

#[inline]
fn is_indexed_corp_office(k: &ItemIndexKey) -> bool {
    k.type_id == CORP_OFFICE_TYPE_ID && k.owner_id > 0 && k.location_id > 0
}

impl SecondaryIndexState<InventoryItemRecord> for ItemIndexes {
    type Key = ItemIndexKey;

    #[inline]
    fn extract_key(rec: &InventoryItemRecord) -> Self::Key {
        ItemIndexKey {
            location_id: rec.location_id,
            owner_id: rec.owner_id,
            flag: rec.flag as u16,
            type_id: rec.type_id,
        }
    }

    #[inline]
    fn insert_row(&mut self, id: i64, key: Self::Key) {
        self.by_location.insert((key.location_id, id));
        self.by_location_flag
            .insert((key.location_id, key.flag, id));
        self.by_owner.insert((key.owner_id, id));
        if is_indexed_corp_office(&key) {
            self.by_corp_office.insert((key.owner_id, key.location_id, id));
            self.by_station_office
                .insert((key.location_id, key.owner_id, id));
        }
    }

    #[inline]
    fn remove_row(&mut self, id: i64, key: Self::Key) {
        self.by_location.remove(&(key.location_id, id));
        self.by_location_flag
            .remove(&(key.location_id, key.flag, id));
        self.by_owner.remove(&(key.owner_id, id));
        if is_indexed_corp_office(&key) {
            self.by_corp_office
                .remove(&(key.owner_id, key.location_id, id));
            self.by_station_office
                .remove(&(key.location_id, key.owner_id, id));
        }
    }

    #[inline]
    fn update_row(&mut self, id: i64, old: Self::Key, new: Self::Key) {
        if old.location_id != new.location_id {
            self.by_location.remove(&(old.location_id, id));
            self.by_location.insert((new.location_id, id));
        }
        if old.location_id != new.location_id || old.flag != new.flag {
            self.by_location_flag
                .remove(&(old.location_id, old.flag, id));
            self.by_location_flag
                .insert((new.location_id, new.flag, id));
        }
        if old.owner_id != new.owner_id {
            self.by_owner.remove(&(old.owner_id, id));
            self.by_owner.insert((new.owner_id, id));
        }
        let was_office = is_indexed_corp_office(&old);
        let is_office = is_indexed_corp_office(&new);
        if was_office && (!is_office || old.owner_id != new.owner_id || old.location_id != new.location_id) {
            self.by_corp_office
                .remove(&(old.owner_id, old.location_id, id));
            self.by_station_office
                .remove(&(old.location_id, old.owner_id, id));
        }
        if is_office && (!was_office || old.owner_id != new.owner_id || old.location_id != new.location_id) {
            self.by_corp_office
                .insert((new.owner_id, new.location_id, id));
            self.by_station_office
                .insert((new.location_id, new.owner_id, id));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CharacterIndexKey {
    active_ship_id: i64,
    corporation_id: i64,
}

#[derive(Clone, Default)]
struct CharacterIndexes {
    by_active_ship: OrdSet<(i64, i64)>,
    by_corporation: OrdSet<(i64, i64)>,
}

impl SecondaryIndexState<CharacterRecord> for CharacterIndexes {
    type Key = CharacterIndexKey;

    #[inline]
    fn extract_key(rec: &CharacterRecord) -> Self::Key {
        CharacterIndexKey {
            active_ship_id: rec.active_ship_id,
            corporation_id: rec.corporation_id,
        }
    }

    #[inline]
    fn insert_row(&mut self, id: i64, key: Self::Key) {
        if key.active_ship_id > 0 {
            self.by_active_ship.insert((key.active_ship_id, id));
        }
        self.by_corporation.insert((key.corporation_id, id));
    }

    #[inline]
    fn remove_row(&mut self, id: i64, key: Self::Key) {
        if key.active_ship_id > 0 {
            self.by_active_ship.remove(&(key.active_ship_id, id));
        }
        self.by_corporation.remove(&(key.corporation_id, id));
    }

    #[inline]
    fn update_row(&mut self, id: i64, old: Self::Key, new: Self::Key) {
        if old.active_ship_id != new.active_ship_id {
            if old.active_ship_id > 0 {
                self.by_active_ship.remove(&(old.active_ship_id, id));
            }
            if new.active_ship_id > 0 {
                self.by_active_ship.insert((new.active_ship_id, id));
            }
        }
        if old.corporation_id != new.corporation_id {
            self.by_corporation.remove(&(old.corporation_id, id));
            self.by_corporation.insert((new.corporation_id, id));
        }
    }
}

macro_rules! define_indexed_table {
    (
        table = $table:ident,
        record = $record:ty,
        indexes = $indexes:ident,
        entry = $entry:ident,
        table_doc = $table_doc:expr,
    ) => {
        #[doc = $table_doc]
        pub struct $table {
            rows: CowMap<i64, $record>,
            indexes: OnceLock<$indexes>,
            pending: Option<(i64, <$indexes as SecondaryIndexState<$record>>::Key)>,
            #[cfg(any(test, feature = "testkit"))]
            walk_count: Arc<AtomicU64>,
        }

        impl $table {
            /// Creates an empty indexed table with materialized empty secondary indexes.
            #[inline]
            pub fn new() -> Self {
                Self {
                    rows: CowMap::new(),
                    indexes: OnceLock::from($indexes::default()),
                    pending: None,
                    #[cfg(any(test, feature = "testkit"))]
                    walk_count: Arc::new(AtomicU64::new(0)),
                }
            }

            /// Creates an empty indexed table (capacity hint accepted for `CowMap` compatibility).
            #[inline]
            pub fn with_capacity(_capacity: usize) -> Self {
                Self::new()
            }

            /// Returns the cumulative number of full-table walks recorded on this table instance
            /// and any `Clone` descendants sharing its counter (`#1543`).
            #[cfg(any(test, feature = "testkit"))]
            #[inline]
            pub fn full_table_walk_count(&self) -> u64 {
                self.walk_count.load(Ordering::Relaxed)
            }

            /// Resets the shared per-instance full-table-walk counter to `0` (`#1543`).
            #[cfg(any(test, feature = "testkit"))]
            #[inline]
            pub fn reset_full_table_walk_count(&self) {
                self.walk_count.store(0, Ordering::Relaxed);
            }

            /// Detaches this table instance onto a fresh zeroed `Arc<AtomicU64>` walk counter so
            /// subsequent operations and clones accumulate walks independently (`#1543`).
            #[cfg(any(test, feature = "testkit"))]
            #[inline]
            pub fn detach_full_table_walk_counter(&mut self) {
                self.walk_count = Arc::new(AtomicU64::new(0));
            }

            #[cfg(any(test, feature = "testkit"))]
            #[inline]
            fn record_full_table_walk(&self) {
                self.walk_count.fetch_add(1, Ordering::Relaxed);
            }

            #[inline]
            fn ensure_indexes(&self) -> &$indexes {
                self.indexes
                    .get_or_init(|| build_indexes_from_rows::<$record, $indexes>(&self.rows))
            }

            /// Re-indexes the single pending row (if its indexed keys changed) and clears `pending`.
            #[inline]
            fn settle(&mut self) {
                if let Some((id, old_key)) = self.pending.take() {
                    if let Some(indexes) = self.indexes.get_mut() {
                        match self.rows.get(&id) {
                            Some(row) => {
                                let new_key =
                                    <$indexes as SecondaryIndexState<$record>>::extract_key(row);
                                if new_key != old_key {
                                    indexes.update_row(id, old_key, new_key);
                                }
                            }
                            None => indexes.remove_row(id, old_key),
                        }
                    }
                }
            }

            /// Settles any pending row and ensures secondary indexes are materialized prior to
            /// publishing or cloning a repository working snapshot (`D7`).
            #[inline]
            pub(crate) fn settle_and_ensure_index(&mut self) {
                self.settle();
                let _ = self.ensure_indexes();
            }

            #[cfg(any(test, debug_assertions))]
            #[inline]
            pub(crate) fn is_settled_with_index(&self) -> bool {
                self.pending.is_none() && self.indexes.get().is_some()
            }

            /// Single overlay entry point for every `&self` secondary index query (`D4`).
            #[allow(dead_code)]
            #[inline]
            fn overlay_ids<'a, I, K>(
                &'a self,
                raw_iter: impl FnOnce(&'a $indexes) -> I,
                key_matches: K,
            ) -> OverlaidIdIter<I>
            where
                I: Iterator<Item = i64> + 'a,
                K: Fn(&<$indexes as SecondaryIndexState<$record>>::Key) -> bool,
            {
                let indexes = self.ensure_indexes();
                let (skip_id, inject_id) = if let Some((pid, old_key)) = self.pending.as_ref() {
                    let pid = *pid;
                    let old_matches = key_matches(old_key);
                    let cur_matches = self.rows.get(&pid).is_some_and(|row| {
                        key_matches(&<$indexes as SecondaryIndexState<$record>>::extract_key(row))
                    });
                    match (old_matches, cur_matches) {
                        (false, true) => (None, Some(pid)),
                        (true, false) => (Some(pid), None),
                        _ => (None, None),
                    }
                } else {
                    (None, None)
                };
                OverlaidIdIter {
                    raw: raw_iter(indexes),
                    skip_id,
                    inject_id,
                    buffered: None,
                }
            }

            /// Returns the number of rows in the table.
            #[inline]
            pub fn len(&self) -> usize {
                self.rows.len()
            }

            /// Returns `true` if the table contains no rows.
            #[inline]
            pub fn is_empty(&self) -> bool {
                self.rows.is_empty()
            }

            /// Removes all rows, clears any pending slot, and resets secondary indexes in `O(1)`.
            #[inline]
            pub fn clear(&mut self) {
                self.settle();
                self.pending = None;
                self.rows.clear();
                self.indexes = OnceLock::from($indexes::default());
            }

            /// Returns a reference to the row for `key` (`O(log N)`).
            #[inline]
            pub fn get(&self, key: &i64) -> Option<&$record> {
                self.rows.get(key)
            }

            /// Returns a reference to the underlying `Arc` row for `key` without cloning (`O(log N)`).
            #[inline]
            pub fn get_arc(&self, key: &i64) -> Option<&Arc<$record>> {
                self.rows.get_arc(key)
            }

            /// Returns the `(key, value)` pair for `key` (`O(log N)`).
            #[inline]
            pub fn get_key_value(&self, key: &i64) -> Option<(&i64, &$record)> {
                self.rows.get_key_value(key)
            }

            /// Returns `true` if `key` is present in the table (`O(log N)`).
            #[inline]
            pub fn contains_key(&self, key: &i64) -> bool {
                self.rows.contains_key(key)
            }

            /// Returns `true` if both tables contain `key` with pointer-equal row `Arc`s (`O(log N)`).
            #[inline]
            pub fn row_ptr_eq(&self, other: &Self, key: &i64) -> bool {
                self.rows.row_ptr_eq(&other.rows, key)
            }

            /// Returns an iterator over `(&i64, &Record)` pairs in ascending key order.
            #[inline]
            pub fn iter(&self) -> Iter<'_, i64, $record> {
                #[cfg(any(test, feature = "testkit"))]
                self.record_full_table_walk();
                self.rows.iter()
            }

            /// Returns an iterator over `&i64` keys in ascending key order.
            #[inline]
            pub fn keys(&self) -> Keys<'_, i64, $record> {
                #[cfg(any(test, feature = "testkit"))]
                self.record_full_table_walk();
                self.rows.keys()
            }

            /// Returns an iterator over `&Record` values in ascending key order.
            #[inline]
            pub fn values(&self) -> Values<'_, i64, $record> {
                #[cfg(any(test, feature = "testkit"))]
                self.record_full_table_walk();
                self.rows.values()
            }

            /// Returns an iterator over entries whose keys fall within `range` (`O(log N)`).
            #[inline]
            pub fn range<R>(&self, range: R) -> RangeIter<'_, i64, $record>
            where
                R: RangeBounds<i64>,
            {
                self.rows.range(range)
            }

            /// Returns `true` if both tables share the exact same underlying `CowMap` B-tree root (`O(1)`).
            #[inline]
            pub fn ptr_eq(&self, other: &Self) -> bool {
                self.rows.ptr_eq(&other.rows)
            }

            /// Returns a read-only view of the underlying `CowMap` (for structural diffing).
            #[inline]
            pub fn as_cow_map(&self) -> &CowMap<i64, $record> {
                &self.rows
            }

            /// Returns an `O(k log N)` iterator over structural differences from `self` to `other`.
            #[inline]
            pub fn diff<'a, 'b>(&'a self, other: &'b Self) -> CowDiffIter<'a, 'b, i64, $record> {
                self.rows.diff(&other.rows)
            }

            /// Inserts a row, settling any pending row first and updating secondary indexes incrementally.
            #[inline]
            pub fn insert(&mut self, key: i64, value: $record) -> Option<$record> {
                self.settle();
                let new_key = <$indexes as SecondaryIndexState<$record>>::extract_key(&value);
                let prev = self.rows.insert(key, value);
                if let Some(indexes) = self.indexes.get_mut() {
                    match &prev {
                        Some(old) => indexes.update_row(
                            key,
                            <$indexes as SecondaryIndexState<$record>>::extract_key(old),
                            new_key,
                        ),
                        None => indexes.insert_row(key, new_key),
                    }
                }
                prev
            }

            /// Inserts a pre-wrapped `Arc` row, settling any pending row first and updating indexes incrementally.
            #[inline]
            pub fn insert_arc(&mut self, key: i64, value: Arc<$record>) -> Option<Arc<$record>> {
                self.settle();
                let new_key = <$indexes as SecondaryIndexState<$record>>::extract_key(&value);
                let prev = self.rows.insert_arc(key, value);
                if let Some(indexes) = self.indexes.get_mut() {
                    match &prev {
                        Some(old) => indexes.update_row(
                            key,
                            <$indexes as SecondaryIndexState<$record>>::extract_key(old),
                            new_key,
                        ),
                        None => indexes.insert_row(key, new_key),
                    }
                }
                prev
            }

            /// Removes a row, settling any pending row first and updating secondary indexes incrementally.
            #[inline]
            pub fn remove(&mut self, key: &i64) -> Option<$record> {
                self.settle();
                let prev = self.rows.remove(key);
                if let (Some(indexes), Some(old)) = (self.indexes.get_mut(), &prev) {
                    indexes.remove_row(
                        *key,
                        <$indexes as SecondaryIndexState<$record>>::extract_key(old),
                    );
                }
                prev
            }

            /// Removes a row and returns `(key, value)`, settling any pending row first.
            #[inline]
            pub fn remove_entry(&mut self, key: &i64) -> Option<(i64, $record)> {
                self.settle();
                let prev = self.rows.remove_entry(key);
                if let (Some(indexes), Some((k, old))) = (self.indexes.get_mut(), &prev) {
                    indexes.remove_row(
                        *k,
                        <$indexes as SecondaryIndexState<$record>>::extract_key(old),
                    );
                }
                prev
            }

            /// Returns a mutable reference to the row for `key`, capturing its pre-mutation secondary
            /// keys in `pending` before hand-out (`D1`, `D2`).
            #[inline]
            pub fn get_mut(&mut self, key: &i64) -> Option<&mut $record> {
                self.settle();
                let row = self.rows.get_mut(key)?;
                if self.indexes.get().is_some() {
                    let old = <$indexes as SecondaryIndexState<$record>>::extract_key(row);
                    self.pending = Some((*key, old));
                }
                Some(row)
            }

            /// Gets the given key's consuming entry chain handle (`D5`).
            #[inline]
            pub fn entry(&mut self, key: i64) -> $entry<'_> {
                self.settle();
                $entry { key, table: self }
            }

            /// Invalidates cached secondary indexes and returns a mutable iterator over `(&i64, &mut Record)`.
            ///
            /// Secondary indexes are lazily rebuilt on the next indexed query or `Clone`. Increments
            /// `cow_full_touch_total` (`#[track_caller]`).
            #[track_caller]
            pub fn iter_mut(&mut self) -> IterMut<'_, i64, $record> {
                #[cfg(any(test, feature = "testkit"))]
                self.record_full_table_walk();
                self.settle();
                self.pending = None;
                self.indexes.take();
                self.rows.iter_mut()
            }

            /// Invalidates cached secondary indexes and returns a mutable iterator over `&mut Record`.
            ///
            /// Secondary indexes are lazily rebuilt on the next indexed query or `Clone`. Increments
            /// `cow_full_touch_total` (`#[track_caller]`).
            #[track_caller]
            pub fn values_mut(&mut self) -> ValuesMut<'_, i64, $record> {
                #[cfg(any(test, feature = "testkit"))]
                self.record_full_table_walk();
                self.settle();
                self.pending = None;
                self.indexes.take();
                self.rows.values_mut()
            }

            /// Retains only rows matching `f`, keeping materialized indexes synchronized even on unwind.
            #[track_caller]
            pub fn retain<F>(&mut self, mut f: F)
            where
                F: FnMut(&i64, &mut $record) -> bool,
            {
                #[cfg(any(test, feature = "testkit"))]
                self.record_full_table_walk();
                self.settle();
                // Take indexes out before iterating so any panic inside `f` leaves `self.indexes`
                // and `self.pending` empty for clean lazy rebuild instead of partial corruption.
                let mut indexes = self.indexes.take();
                self.pending = None;
                self.rows.retain(|k, row| {
                    let old = indexes
                        .as_ref()
                        .map(|_| <$indexes as SecondaryIndexState<$record>>::extract_key(row));
                    let keep = f(k, row);
                    if let (Some(idx), Some(old_key)) = (indexes.as_mut(), old) {
                        if keep {
                            let new_key =
                                <$indexes as SecondaryIndexState<$record>>::extract_key(row);
                            idx.update_row(*k, old_key, new_key);
                        } else {
                            idx.remove_row(*k, old_key);
                        }
                    }
                    keep
                });
                if let Some(idx) = indexes {
                    self.indexes = OnceLock::from(idx);
                }
            }

            /// Forces an immediate full rebuild of all secondary indexes from `self.rows`.
            pub fn rebuild_indexes(&mut self) {
                self.settle();
                self.pending = None;
                self.indexes =
                    OnceLock::from(build_indexes_from_rows::<$record, $indexes>(&self.rows));
            }
        }

        impl Clone for $table {
            #[inline]
            fn clone(&self) -> Self {
                let indexes = self.ensure_indexes().clone();
                Self {
                    rows: self.rows.clone(),
                    indexes: OnceLock::from(indexes),
                    pending: self.pending.clone(),
                    #[cfg(any(test, feature = "testkit"))]
                    walk_count: Arc::clone(&self.walk_count),
                }
            }
        }

        impl Default for $table {
            #[inline]
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Debug for $table {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_map().entries(self.rows.iter()).finish()
            }
        }

        impl PartialEq for $table {
            #[inline]
            fn eq(&self, other: &Self) -> bool {
                self.rows == other.rows
            }
        }

        impl Eq for $table {}

        impl Index<&i64> for $table {
            type Output = $record;

            #[inline]
            fn index(&self, key: &i64) -> &Self::Output {
                &self.rows[key]
            }
        }

        impl FromIterator<(i64, $record)> for $table {
            fn from_iter<T: IntoIterator<Item = (i64, $record)>>(iter: T) -> Self {
                let mut rows = CowMap::new();
                let mut indexes = $indexes::default();
                for (k, v) in iter {
                    let new_key = <$indexes as SecondaryIndexState<$record>>::extract_key(&v);
                    if let Some(old) = rows.insert(k, v) {
                        indexes.update_row(
                            k,
                            <$indexes as SecondaryIndexState<$record>>::extract_key(&old),
                            new_key,
                        );
                    } else {
                        indexes.insert_row(k, new_key);
                    }
                }
                Self {
                    rows,
                    indexes: OnceLock::from(indexes),
                    pending: None,
                    #[cfg(any(test, feature = "testkit"))]
                    walk_count: Arc::new(AtomicU64::new(0)),
                }
            }
        }

        impl Extend<(i64, $record)> for $table {
            fn extend<T: IntoIterator<Item = (i64, $record)>>(&mut self, iter: T) {
                self.settle();
                for (k, v) in iter {
                    self.insert(k, v);
                }
            }
        }

        impl IntoIterator for $table {
            type Item = (i64, $record);
            type IntoIter = IntoIter<i64, $record>;

            #[inline]
            fn into_iter(self) -> Self::IntoIter {
                #[cfg(any(test, feature = "testkit"))]
                self.record_full_table_walk();
                self.rows.into_iter()
            }
        }

        impl<'a> IntoIterator for &'a $table {
            type Item = (&'a i64, &'a $record);
            type IntoIter = Iter<'a, i64, $record>;

            #[inline]
            fn into_iter(self) -> Self::IntoIter {
                self.iter()
            }
        }

        impl<'a> IntoIterator for &'a mut $table {
            type Item = (&'a i64, &'a mut $record);
            type IntoIter = IterMut<'a, i64, $record>;

            #[inline]
            #[track_caller]
            fn into_iter(self) -> Self::IntoIter {
                self.iter_mut()
            }
        }

        impl From<HashMap<i64, $record>> for $table {
            fn from(map: HashMap<i64, $record>) -> Self {
                map.into_iter().collect()
            }
        }

        impl From<BTreeMap<i64, $record>> for $table {
            fn from(map: BTreeMap<i64, $record>) -> Self {
                map.into_iter().collect()
            }
        }

        impl From<CowMap<i64, $record>> for $table {
            fn from(rows: CowMap<i64, $record>) -> Self {
                let indexes = build_indexes_from_rows::<$record, $indexes>(&rows);
                Self {
                    rows,
                    indexes: OnceLock::from(indexes),
                    pending: None,
                    #[cfg(any(test, feature = "testkit"))]
                    walk_count: Arc::new(AtomicU64::new(0)),
                }
            }
        }

        impl<const N: usize> From<[(i64, $record); N]> for $table {
            fn from(arr: [(i64, $record); N]) -> Self {
                arr.into_iter().collect()
            }
        }

        impl Serialize for $table {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                self.rows.serialize(serializer)
            }
        }

        impl<'de> Deserialize<'de> for $table {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                CowMap::<i64, $record>::deserialize(deserializer).map(Self::from)
            }
        }

        #[doc = concat!("Consuming chain entry view into [`", stringify!($table), "`] (`#1543`).")]
        pub struct $entry<'a> {
            key: i64,
            table: &'a mut $table,
        }

        impl<'a> $entry<'a> {
            /// Ensures a row is in the entry by inserting `default` if vacant, returning `&mut Record`.
            #[inline]
            pub fn or_insert(self, default: $record) -> &'a mut $record {
                self.or_insert_with(move || default)
            }

            /// Ensures a row is in the entry by inserting `default()` if vacant, returning `&mut Record`.
            #[inline]
            pub fn or_insert_with<F: FnOnce() -> $record>(self, default: F) -> &'a mut $record {
                self.table.settle();
                if !self.table.rows.contains_key(&self.key) {
                    let val = default();
                    let inserted_key =
                        <$indexes as SecondaryIndexState<$record>>::extract_key(&val);
                    if let Some(indexes) = self.table.indexes.get_mut() {
                        indexes.insert_row(self.key, inserted_key.clone());
                    }
                    self.table.rows.insert(self.key, val);
                    if self.table.indexes.get().is_some() {
                        self.table.pending = Some((self.key, inserted_key));
                    }
                    return self
                        .table
                        .rows
                        .get_mut(&self.key)
                        .expect("newly inserted entry key must exist");
                }
                self.table
                    .get_mut(&self.key)
                    .expect("contains_key verified entry key exists")
            }

            /// Ensures a row is in the entry by inserting `default(&key)` if vacant, returning `&mut Record`.
            #[inline]
            pub fn or_insert_with_key<F: FnOnce(&i64) -> $record>(
                self,
                default: F,
            ) -> &'a mut $record {
                let key = self.key;
                self.or_insert_with(move || default(&key))
            }

            /// Ensures a row is in the entry by inserting `Default::default()` if vacant, returning `&mut Record`.
            #[inline]
            pub fn or_default(self) -> &'a mut $record {
                self.or_insert_with(<$record>::default)
            }

            /// Provides in-place mutable access to an occupied entry before chaining, capturing and
            /// settling index keys across `f` (panic-safe if `f` unwinds).
            #[inline]
            pub fn and_modify<F: FnOnce(&mut $record)>(self, f: F) -> Self {
                if let Some(row) = self.table.get_mut(&self.key) {
                    f(row);
                    self.table.settle();
                }
                self
            }

            /// Returns a reference to this entry's key.
            #[inline]
            pub fn key(&self) -> &i64 {
                &self.key
            }
        }
    };
}

define_indexed_table!(
    table = IndexedItemTable,
    record = InventoryItemRecord,
    indexes = ItemIndexes,
    entry = ItemTableEntry,
    table_doc = "Copy-on-Write inventory item table with persistent `O(log N)` secondary indexes (`by_location`, `by_location_flag`, `by_owner`).",
);

define_indexed_table!(
    table = IndexedCharacterTable,
    record = CharacterRecord,
    indexes = CharacterIndexes,
    entry = CharacterTableEntry,
    table_doc = "Copy-on-Write character table with persistent `O(log N)` secondary indexes (`by_active_ship`, `by_corporation`).",
);

impl IndexedItemTable {
    /// Returns an `O(log N + k)` iterator of map keys whose `location_id == location_id`
    /// in ascending key order.
    #[inline]
    pub fn ids_in_location(&self, location_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.overlay_ids(
            move |idx| {
                idx.by_location
                    .range((location_id, i64::MIN)..=(location_id, i64::MAX))
                    .map(|&(_, id)| id)
            },
            move |k| k.location_id == location_id,
        )
    }

    /// Returns an `O(log N + k)` iterator of corp office item IDs (`type_id == 27`) owned by `corp_id`.
    #[inline]
    pub fn corp_office_ids_for_corp(&self, corp_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.overlay_ids(
            move |idx| {
                idx.by_corp_office
                    .range((corp_id, i64::MIN, i64::MIN)..=(corp_id, i64::MAX, i64::MAX))
                    .map(|&(_, _, id)| id)
            },
            move |k| is_indexed_corp_office(k) && k.owner_id == corp_id,
        )
    }

    /// Returns an `O(log N + k)` iterator of corp office item IDs (`type_id == 27`) owned by
    /// `corp_id` at `station_id`.
    #[inline]
    pub fn corp_office_ids_at(
        &self,
        corp_id: i64,
        station_id: i64,
    ) -> impl Iterator<Item = i64> + '_ {
        self.overlay_ids(
            move |idx| {
                idx.by_corp_office
                    .range((corp_id, station_id, i64::MIN)..=(corp_id, station_id, i64::MAX))
                    .map(|&(_, _, id)| id)
            },
            move |k| {
                is_indexed_corp_office(k) && k.owner_id == corp_id && k.location_id == station_id
            },
        )
    }

    /// Returns the `O(log N)` corp office item ID for `(corp_id, station_id)` if one is rented.
    #[inline]
    pub fn corp_office_id_at(&self, corp_id: i64, station_id: i64) -> Option<i64> {
        if corp_id <= 0 || station_id <= 0 {
            return None;
        }
        self.corp_office_ids_at(corp_id, station_id).next()
    }

    /// Returns `true` if `corp_id` has an office item (`type_id == 27`) at `station_id` (`O(log N)`).
    #[inline]
    pub fn corp_has_office_at(&self, corp_id: i64, station_id: i64) -> bool {
        self.corp_office_id_at(corp_id, station_id).is_some()
    }

    /// Returns an `O(log N + k)` iterator of corp office item IDs located at `station_id`.
    #[inline]
    pub fn station_office_ids(&self, station_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.overlay_ids(
            move |idx| {
                idx.by_station_office
                    .range((station_id, i64::MIN, i64::MIN)..=(station_id, i64::MAX, i64::MAX))
                    .map(|&(_, _, id)| id)
            },
            move |k| is_indexed_corp_office(k) && k.location_id == station_id,
        )
    }

    /// Returns an `O(log N + k)` iterator of item records whose `location_id == location_id`.
    #[inline]
    pub fn items_in_location(
        &self,
        location_id: i64,
    ) -> impl Iterator<Item = &InventoryItemRecord> + '_ {
        self.ids_in_location(location_id)
            .filter_map(|id| self.rows.get(&id))
    }

    /// Returns an `O(log N + k)` iterator of map keys matching `(location_id, flag)` in ascending
    /// key order.
    #[inline]
    pub fn ids_in_location_with_flag(
        &self,
        location_id: i64,
        flag: InventoryFlag,
    ) -> impl Iterator<Item = i64> + '_ {
        let flag_u16 = flag as u16;
        self.overlay_ids(
            move |idx| {
                idx.by_location_flag
                    .range((location_id, flag_u16, i64::MIN)..=(location_id, flag_u16, i64::MAX))
                    .map(|&(_, _, id)| id)
            },
            move |k| k.location_id == location_id && k.flag == flag_u16,
        )
    }

    /// Returns an `O(log N + k)` iterator of item records matching `(location_id, flag)`.
    #[inline]
    pub fn items_in_location_with_flag(
        &self,
        location_id: i64,
        flag: InventoryFlag,
    ) -> impl Iterator<Item = &InventoryItemRecord> + '_ {
        self.ids_in_location_with_flag(location_id, flag)
            .filter_map(|id| self.rows.get(&id))
    }

    /// Returns an `O(log N + k)` iterator of map keys whose `owner_id == owner_id` in ascending
    /// key order.
    #[inline]
    pub fn ids_owned_by(&self, owner_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.overlay_ids(
            move |idx| {
                idx.by_owner
                    .range((owner_id, i64::MIN)..=(owner_id, i64::MAX))
                    .map(|&(_, id)| id)
            },
            move |k| k.owner_id == owner_id,
        )
    }

    /// Returns an `O(log N + k)` iterator of item records whose `owner_id == owner_id`.
    #[inline]
    pub fn items_owned_by(&self, owner_id: i64) -> impl Iterator<Item = &InventoryItemRecord> + '_ {
        self.ids_owned_by(owner_id)
            .filter_map(|id| self.rows.get(&id))
    }

    /// Collects all descendant map keys contained inside `root_id` (excluding `root_id`) in
    /// deterministic breadth-first order using `ids_in_location`, with a `visited` cycle guard.
    pub fn descendant_ids(&self, root_id: i64) -> Vec<i64> {
        let mut result = Vec::new();
        let mut visited = HashSet::new();
        // Seed `root_id` upfront so self-loops and ancestor cycles never loop or emit `root_id`.
        visited.insert(root_id);
        let mut queue = VecDeque::new();
        queue.push_back(root_id);
        while let Some(parent_id) = queue.pop_front() {
            for child_id in self.ids_in_location(parent_id) {
                if visited.insert(child_id) {
                    result.push(child_id);
                    queue.push_back(child_id);
                }
            }
        }
        result
    }

    /// Collects all descendant item records contained inside `root_id` in BFS order.
    pub fn descendants(&self, root_id: i64) -> Vec<&InventoryItemRecord> {
        self.descendant_ids(root_id)
            .into_iter()
            .filter_map(|id| self.rows.get(&id))
            .collect()
    }

    /// Asserts that the raw `OnceLock` secondary index matches a fresh rebuild with any
    /// unsettled `pending` row placed at its pre-mutation `old` key (`Test #1(b)`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_raw_index_matches_pending_old(&self) {
        let Some(actual) = self.indexes.get() else {
            assert!(
                self.pending.is_none(),
                "IndexedItemTable::pending set while raw index is unmaterialized"
            );
            return;
        };
        let mut expected = build_indexes_from_rows::<InventoryItemRecord, ItemIndexes>(&self.rows);
        if let Some((pid, old_key)) = self.pending {
            match self.rows.get(&pid) {
                Some(row) => {
                    let cur_key = ItemIndexes::extract_key(row);
                    expected.update_row(pid, cur_key, old_key);
                }
                None => expected.insert_row(pid, old_key),
            }
        }
        assert_eq!(
            &actual.by_location, &expected.by_location,
            "IndexedItemTable raw by_location diverged from pending-old rebuild"
        );
        assert_eq!(
            &actual.by_location_flag, &expected.by_location_flag,
            "IndexedItemTable raw by_location_flag diverged from pending-old rebuild"
        );
        assert_eq!(
            &actual.by_owner, &expected.by_owner,
            "IndexedItemTable raw by_owner diverged from pending-old rebuild"
        );
        assert_eq!(
            &actual.by_corp_office, &expected.by_corp_office,
            "IndexedItemTable raw by_corp_office diverged from pending-old rebuild"
        );
        assert_eq!(
            &actual.by_station_office, &expected.by_station_office,
            "IndexedItemTable raw by_station_office diverged from pending-old rebuild"
        );
    }

    /// Asserts that every `&self` overlaid query view matches a brute-force rebuild from `rows`,
    /// including rebuilding a dropped index cleanly (`Test #1(a)`, `D4`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_overlaid_matches_rebuild(&self) {
        let expected = build_indexes_from_rows::<InventoryItemRecord, ItemIndexes>(&self.rows);
        let mut locs: std::collections::BTreeSet<i64> =
            expected.by_location.iter().map(|&(loc, _)| loc).collect();
        let mut loc_flags: std::collections::BTreeSet<(i64, u16)> = expected
            .by_location_flag
            .iter()
            .map(|&(loc, flag, _)| (loc, flag))
            .collect();
        let mut owners: std::collections::BTreeSet<i64> =
            expected.by_owner.iter().map(|&(owner, _)| owner).collect();

        if let Some((_, old)) = self.pending {
            locs.insert(old.location_id);
            loc_flags.insert((old.location_id, old.flag));
            owners.insert(old.owner_id);
        }
        if let Some(raw) = self.indexes.get() {
            for &(loc, _) in &raw.by_location {
                locs.insert(loc);
            }
            for &(loc, flag, _) in &raw.by_location_flag {
                loc_flags.insert((loc, flag));
            }
            for &(owner, _) in &raw.by_owner {
                owners.insert(owner);
            }
        }

        for loc in locs {
            let got: Vec<i64> = self.ids_in_location(loc).collect();
            let want: Vec<i64> = expected
                .by_location
                .range((loc, i64::MIN)..=(loc, i64::MAX))
                .map(|&(_, id)| id)
                .collect();
            assert_eq!(got, want, "overlaid ids_in_location({loc}) mismatch");
        }
        for (loc, flag_u16) in loc_flags {
            let flag = InventoryFlag::from_u16(flag_u16);
            let got: Vec<i64> = self.ids_in_location_with_flag(loc, flag).collect();
            let want: Vec<i64> = expected
                .by_location_flag
                .range((loc, flag as u16, i64::MIN)..=(loc, flag as u16, i64::MAX))
                .map(|&(_, _, id)| id)
                .collect();
            assert_eq!(
                got, want,
                "overlaid ids_in_location_with_flag({loc}, {flag:?}) mismatch"
            );
        }
        for owner in owners {
            let got: Vec<i64> = self.ids_owned_by(owner).collect();
            let want: Vec<i64> = expected
                .by_owner
                .range((owner, i64::MIN)..=(owner, i64::MAX))
                .map(|&(_, id)| id)
                .collect();
            assert_eq!(got, want, "overlaid ids_owned_by({owner}) mismatch");
        }
    }

    /// Asserts both raw-index (`(b)`) and overlaid-query (`(a)`) invariants.
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_indexes_consistent(&self) {
        self.assert_raw_index_matches_pending_old();
        self.assert_overlaid_matches_rebuild();
    }

    #[cfg(test)]
    pub(crate) fn is_indexes_materialized(&self) -> bool {
        self.indexes.get().is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub(crate) fn indexes_ptr_eq(&self, other: &Self) -> bool {
        match (self.indexes.get(), other.indexes.get()) {
            (Some(a), Some(b)) => {
                a.by_location.ptr_eq(&b.by_location)
                    && a.by_location_flag.ptr_eq(&b.by_location_flag)
                    && a.by_owner.ptr_eq(&b.by_owner)
            }
            _ => false,
        }
    }
}

impl IndexedCharacterTable {
    /// Returns an `O(log N + k)` iterator of map keys whose `active_ship_id == active_ship_id`
    /// in ascending key order (always empty when `active_ship_id <= 0`).
    #[inline]
    pub fn ids_by_active_ship(&self, active_ship_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.overlay_ids(
            move |idx| {
                (active_ship_id > 0)
                    .then(|| {
                        idx.by_active_ship
                            .range((active_ship_id, i64::MIN)..=(active_ship_id, i64::MAX))
                            .map(|&(_, id)| id)
                    })
                    .into_iter()
                    .flatten()
            },
            move |k| active_ship_id > 0 && k.active_ship_id == active_ship_id,
        )
    }

    /// Returns an `O(log N + k)` iterator of characters whose `active_ship_id == active_ship_id`.
    #[inline]
    pub fn characters_by_active_ship(
        &self,
        active_ship_id: i64,
    ) -> impl Iterator<Item = &CharacterRecord> + '_ {
        self.ids_by_active_ship(active_ship_id)
            .filter_map(|id| self.rows.get(&id))
    }

    /// Returns the first character whose `active_ship_id == active_ship_id` (`O(log N)`).
    #[inline]
    pub fn character_by_active_ship(&self, active_ship_id: i64) -> Option<&CharacterRecord> {
        self.characters_by_active_ship(active_ship_id).next()
    }

    /// Returns an `O(log N + k)` iterator of map keys whose `corporation_id == corporation_id`
    /// in ascending key order.
    #[inline]
    pub fn ids_by_corporation(&self, corporation_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.overlay_ids(
            move |idx| {
                idx.by_corporation
                    .range((corporation_id, i64::MIN)..=(corporation_id, i64::MAX))
                    .map(|&(_, id)| id)
            },
            move |k| k.corporation_id == corporation_id,
        )
    }

    /// Returns an `O(log N + k)` iterator of characters whose `corporation_id == corporation_id`.
    #[inline]
    pub fn characters_by_corporation(
        &self,
        corporation_id: i64,
    ) -> impl Iterator<Item = &CharacterRecord> + '_ {
        self.ids_by_corporation(corporation_id)
            .filter_map(|id| self.rows.get(&id))
    }

    /// Asserts that the raw `OnceLock` secondary index matches a fresh rebuild with any
    /// unsettled `pending` row placed at its pre-mutation `old` key (`Test #1(b)`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_raw_index_matches_pending_old(&self) {
        let Some(actual) = self.indexes.get() else {
            assert!(
                self.pending.is_none(),
                "IndexedCharacterTable::pending set while raw index is unmaterialized"
            );
            return;
        };
        let mut expected =
            build_indexes_from_rows::<CharacterRecord, CharacterIndexes>(&self.rows);
        if let Some((pid, old_key)) = self.pending {
            match self.rows.get(&pid) {
                Some(row) => {
                    let cur_key = CharacterIndexes::extract_key(row);
                    expected.update_row(pid, cur_key, old_key);
                }
                None => expected.insert_row(pid, old_key),
            }
        }
        assert_eq!(
            &actual.by_active_ship, &expected.by_active_ship,
            "IndexedCharacterTable raw by_active_ship diverged from pending-old rebuild"
        );
        assert_eq!(
            &actual.by_corporation, &expected.by_corporation,
            "IndexedCharacterTable raw by_corporation diverged from pending-old rebuild"
        );
    }

    /// Asserts that every `&self` overlaid query view matches a brute-force rebuild from `rows`,
    /// including rebuilding a dropped index cleanly (`Test #1(a)`, `D4`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_overlaid_matches_rebuild(&self) {
        let expected = build_indexes_from_rows::<CharacterRecord, CharacterIndexes>(&self.rows);
        let mut ships: std::collections::BTreeSet<i64> = expected
            .by_active_ship
            .iter()
            .map(|&(ship, _)| ship)
            .collect();
        ships.insert(0);
        ships.insert(-1);
        let mut corps: std::collections::BTreeSet<i64> = expected
            .by_corporation
            .iter()
            .map(|&(corp, _)| corp)
            .collect();

        if let Some((_, old)) = self.pending {
            ships.insert(old.active_ship_id);
            corps.insert(old.corporation_id);
        }
        if let Some(raw) = self.indexes.get() {
            for &(ship, _) in &raw.by_active_ship {
                ships.insert(ship);
            }
            for &(corp, _) in &raw.by_corporation {
                corps.insert(corp);
            }
        }
        for ch in self.rows.values() {
            ships.insert(ch.active_ship_id);
        }

        for ship in ships {
            let got: Vec<i64> = self.ids_by_active_ship(ship).collect();
            let want: Vec<i64> = if ship > 0 {
                expected
                    .by_active_ship
                    .range((ship, i64::MIN)..=(ship, i64::MAX))
                    .map(|&(_, id)| id)
                    .collect()
            } else {
                Vec::new()
            };
            assert_eq!(got, want, "overlaid ids_by_active_ship({ship}) mismatch");
        }
        for corp in corps {
            let got: Vec<i64> = self.ids_by_corporation(corp).collect();
            let want: Vec<i64> = expected
                .by_corporation
                .range((corp, i64::MIN)..=(corp, i64::MAX))
                .map(|&(_, id)| id)
                .collect();
            assert_eq!(got, want, "overlaid ids_by_corporation({corp}) mismatch");
        }
    }

    /// Asserts both raw-index (`(b)`) and overlaid-query (`(a)`) invariants.
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_indexes_consistent(&self) {
        self.assert_raw_index_matches_pending_old();
        self.assert_overlaid_matches_rebuild();
    }

    #[cfg(test)]
    pub(crate) fn is_indexes_materialized(&self) -> bool {
        self.indexes.get().is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    #[cfg(test)]
    pub(crate) fn indexes_ptr_eq(&self, other: &Self) -> bool {
        match (self.indexes.get(), other.indexes.get()) {
            (Some(a), Some(b)) => {
                a.by_active_ship.ptr_eq(&b.by_active_ship)
                    && a.by_corporation.ptr_eq(&b.by_corporation)
            }
            _ => false,
        }
    }
}

#[derive(Clone, Default)]
struct AllianceIndexes {
    by_member_corp: OrdMap<i64, i64>,
}

impl SecondaryIndexState<AllianceRecord> for AllianceIndexes {
    type Key = OrdSet<i64>;

    #[inline]
    fn extract_key(rec: &AllianceRecord) -> Self::Key {
        rec.member_corp_ids
            .iter()
            .copied()
            .filter(|&cid| cid > 0)
            .collect()
    }

    #[inline]
    fn insert_row(&mut self, alliance_id: i64, members: Self::Key) {
        if alliance_id <= 0 {
            return;
        }
        for corp_id in members {
            self.by_member_corp.insert(corp_id, alliance_id);
        }
    }

    #[inline]
    fn remove_row(&mut self, alliance_id: i64, members: Self::Key) {
        for corp_id in members {
            if self.by_member_corp.get(&corp_id) == Some(&alliance_id) {
                self.by_member_corp.remove(&corp_id);
            }
        }
    }

    #[inline]
    fn update_row(&mut self, alliance_id: i64, old: Self::Key, new: Self::Key) {
        if alliance_id <= 0 {
            return;
        }
        for corp_id in old.iter().copied() {
            if !new.contains(&corp_id) && self.by_member_corp.get(&corp_id) == Some(&alliance_id) {
                self.by_member_corp.remove(&corp_id);
            }
        }
        for corp_id in new {
            if !old.contains(&corp_id) {
                self.by_member_corp.insert(corp_id, alliance_id);
            }
        }
    }
}

define_indexed_table!(
    table = IndexedAllianceTable,
    record = AllianceRecord,
    indexes = AllianceIndexes,
    entry = AllianceTableEntry,
    table_doc = "Copy-on-Write alliance table with an `O(log A)` persistent `corp_id -> alliance_id` index (`by_member_corp`).",
);

impl IndexedAllianceTable {
    /// Resolves the positive alliance ID owning `corp_id` via `by_member_corp` in `O(log A)`
    /// without scanning corporation or alliance tables, overlaying any pending mutable row.
    #[inline]
    pub fn alliance_of_corp(&self, corp_id: i64) -> Option<i64> {
        if corp_id <= 0 {
            return None;
        }
        let indexes = self.ensure_indexes();
        if let Some((pid, old_members)) = self.pending.as_ref() {
            if *pid > 0
                && self
                    .rows
                    .get(pid)
                    .is_some_and(|al| al.member_corp_ids.contains(&corp_id))
                && (!old_members.contains(&corp_id)
                    || indexes.by_member_corp.get(&corp_id) == Some(pid))
            {
                return Some(*pid);
            }
            if old_members.contains(&corp_id)
                && indexes.by_member_corp.get(&corp_id) == Some(pid)
            {
                return None;
            }
        }
        indexes
            .by_member_corp
            .get(&corp_id)
            .copied()
            .filter(|&aid| aid > 0)
    }
}

#[derive(Clone, Default)]
struct KillmailIndexes {
    by_party_entity: OrdSet<(i64, i64)>,
    /// Kill IDs with non-positive victim or attacker corp (`<= 0`) whose affiliation resolves
    /// through character/alliance tables at query time (`BF-03`).
    zero_corp_kills: OrdSet<i64>,
}

impl KillmailIndexes {
    #[inline]
    fn dedup_entities(keys: [i64; 4]) -> ([i64; 4], usize) {
        let mut out = [0i64; 4];
        let mut len = 0usize;
        for id in keys {
            if id > 0 && !out[..len].contains(&id) {
                out[len] = id;
                len += 1;
            }
        }
        (out, len)
    }
}

impl SecondaryIndexState<KillmailRecord> for KillmailIndexes {
    type Key = ([i64; 4], bool);

    #[inline]
    fn extract_key(km: &KillmailRecord) -> Self::Key {
        (
            [
                km.victim_corp_id,
                km.victim_alliance_id.unwrap_or(0),
                km.attacker_corp_id,
                km.attacker_alliance_id.unwrap_or(0),
            ],
            km.victim_corp_id <= 0 || km.attacker_corp_id <= 0,
        )
    }

    #[inline]
    fn insert_row(&mut self, kill_id: i64, (key, has_zero_corp): Self::Key) {
        let (ents, len) = Self::dedup_entities(key);
        for &eid in &ents[..len] {
            self.by_party_entity.insert((eid, kill_id));
        }
        if has_zero_corp {
            self.zero_corp_kills.insert(kill_id);
        }
    }

    #[inline]
    fn remove_row(&mut self, kill_id: i64, (key, has_zero_corp): Self::Key) {
        let (ents, len) = Self::dedup_entities(key);
        for &eid in &ents[..len] {
            self.by_party_entity.remove(&(eid, kill_id));
        }
        if has_zero_corp {
            self.zero_corp_kills.remove(&kill_id);
        }
    }

    #[inline]
    fn update_row(&mut self, kill_id: i64, old: Self::Key, new: Self::Key) {
        if old == new {
            return;
        }
        let (old_ents, old_len) = Self::dedup_entities(old.0);
        let (new_ents, new_len) = Self::dedup_entities(new.0);
        for &eid in &old_ents[..old_len] {
            if !new_ents[..new_len].contains(&eid) {
                self.by_party_entity.remove(&(eid, kill_id));
            }
        }
        for &eid in &new_ents[..new_len] {
            if !old_ents[..old_len].contains(&eid) {
                self.by_party_entity.insert((eid, kill_id));
            }
        }
        if old.1 && !new.1 {
            self.zero_corp_kills.remove(&kill_id);
        } else if !old.1 && new.1 {
            self.zero_corp_kills.insert(kill_id);
        }
    }
}

define_indexed_table!(
    table = IndexedKillmailTableInner,
    record = KillmailRecord,
    indexes = KillmailIndexes,
    entry = KillmailTableEntry,
    table_doc = "Internal indexed killmail storage backing [`IndexedKillmailTable`].",
);

/// Copy-on-Write killmail table indexing `(entity_id, kill_id)` pairs for O(log K) war-party
/// lookup while tracking unindexed raw `insert` / `get_mut` kill IDs outside `record_killmail`.
#[derive(Clone, Default, Debug)]
pub struct IndexedKillmailTable {
    inner: IndexedKillmailTableInner,
    raw_war_unindexed: OrdSet<i64>,
}

impl IndexedKillmailTable {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn with_capacity(_cap: usize) -> Self {
        Self::new()
    }

    #[inline]
    pub fn insert(&mut self, key: i64, value: KillmailRecord) -> Option<KillmailRecord> {
        self.raw_war_unindexed.insert(key);
        self.inner.insert(key, value)
    }

    /// Inserts a killmail already accounted for by `war_kills_index` (`record_killmail`, SQLite load).
    #[inline]
    pub(crate) fn insert_war_indexed(
        &mut self,
        key: i64,
        value: KillmailRecord,
    ) -> Option<KillmailRecord> {
        self.raw_war_unindexed.remove(&key);
        self.inner.insert(key, value)
    }

    #[inline]
    pub fn remove(&mut self, key: &i64) -> Option<KillmailRecord> {
        self.raw_war_unindexed.remove(key);
        self.inner.remove(key)
    }

    #[inline]
    pub fn clear(&mut self) {
        self.raw_war_unindexed.clear();
        self.inner.clear();
    }

    #[inline]
    pub fn get_mut(&mut self, key: &i64) -> Option<&mut KillmailRecord> {
        let row = self.inner.get_mut(key)?;
        self.raw_war_unindexed.insert(*key);
        Some(row)
    }

    #[inline]
    pub fn iter_mut(&mut self) -> IterMut<'_, i64, KillmailRecord> {
        for &id in self.inner.rows.keys() {
            self.raw_war_unindexed.insert(id);
        }
        self.inner.iter_mut()
    }

    /// Returns an `O(log K + k)` iterator of killmail IDs involving `entity_id` (corp or alliance)
    /// as either victim or attacker, sorted ascending.
    #[inline]
    pub fn ids_for_entity(&self, entity_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.inner.overlay_ids(
            move |idx| {
                (entity_id > 0)
                    .then(|| {
                        idx.by_party_entity
                            .range((entity_id, i64::MIN)..=(entity_id, i64::MAX))
                            .map(|&(_, id)| id)
                    })
                    .into_iter()
                    .flatten()
            },
            move |(k, _)| entity_id > 0 && k.contains(&entity_id),
        )
    }

    /// Returns an `O(log K + k_zero)` iterator of killmail IDs whose recorded victim or
    /// attacker corporation ID is `<= 0`, sorted ascending.
    #[inline]
    pub fn zero_corp_ids(&self) -> impl Iterator<Item = i64> + '_ {
        self.inner.overlay_ids(
            |idx| idx.zero_corp_kills.iter().copied(),
            |(_, has_zero_corp)| *has_zero_corp,
        )
    }

    /// Returns killmail IDs inserted or mutated outside `record_killmail` / `rebuild_war_kills_index`.
    #[inline]
    pub fn raw_war_unindexed(&self) -> impl Iterator<Item = i64> + '_ {
        self.raw_war_unindexed.iter().copied()
    }

    #[inline]
    pub(crate) fn clear_raw_war_unindexed(&mut self) {
        self.raw_war_unindexed.clear();
    }

    #[inline]
    pub(crate) fn settle_and_ensure_index(&mut self) {
        self.inner.settle_and_ensure_index();
    }

    #[cfg(any(test, debug_assertions))]
    #[inline]
    pub(crate) fn is_settled_with_index(&self) -> bool {
        self.inner.is_settled_with_index()
    }
}

impl std::ops::Deref for IndexedKillmailTable {
    type Target = IndexedKillmailTableInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl PartialEq for IndexedKillmailTable {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl Eq for IndexedKillmailTable {}

impl Index<&i64> for IndexedKillmailTable {
    type Output = KillmailRecord;

    #[inline]
    fn index(&self, key: &i64) -> &Self::Output {
        &self.inner[key]
    }
}

impl FromIterator<(i64, KillmailRecord)> for IndexedKillmailTable {
    fn from_iter<T: IntoIterator<Item = (i64, KillmailRecord)>>(iter: T) -> Self {
        let inner = IndexedKillmailTableInner::from_iter(iter);
        let raw_war_unindexed: OrdSet<i64> = inner.keys().copied().collect();
        Self {
            inner,
            raw_war_unindexed,
        }
    }
}

impl Extend<(i64, KillmailRecord)> for IndexedKillmailTable {
    fn extend<T: IntoIterator<Item = (i64, KillmailRecord)>>(&mut self, iter: T) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl IntoIterator for IndexedKillmailTable {
    type Item = (i64, KillmailRecord);
    type IntoIter = IntoIter<i64, KillmailRecord>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.inner.into_iter()
    }
}

impl<'a> IntoIterator for &'a IndexedKillmailTable {
    type Item = (&'a i64, &'a KillmailRecord);
    type IntoIter = Iter<'a, i64, KillmailRecord>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.inner.iter()
    }
}

impl<'a> IntoIterator for &'a mut IndexedKillmailTable {
    type Item = (&'a i64, &'a mut KillmailRecord);
    type IntoIter = IterMut<'a, i64, KillmailRecord>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl From<HashMap<i64, KillmailRecord>> for IndexedKillmailTable {
    fn from(map: HashMap<i64, KillmailRecord>) -> Self {
        map.into_iter().collect()
    }
}

impl From<BTreeMap<i64, KillmailRecord>> for IndexedKillmailTable {
    fn from(map: BTreeMap<i64, KillmailRecord>) -> Self {
        map.into_iter().collect()
    }
}

impl<const N: usize> From<[(i64, KillmailRecord); N]> for IndexedKillmailTable {
    fn from(arr: [(i64, KillmailRecord); N]) -> Self {
        arr.into_iter().collect()
    }
}

impl Serialize for IndexedKillmailTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.inner.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for IndexedKillmailTable {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let inner = IndexedKillmailTableInner::deserialize(deserializer)?;
        let raw_war_unindexed: OrdSet<i64> = inner.keys().copied().collect();
        Ok(Self {
            inner,
            raw_war_unindexed,
        })
    }
}

#[cfg(test)]
#[path = "indexed_tables_tests.rs"]
mod indexed_tables_tests;
