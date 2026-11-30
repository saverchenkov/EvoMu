//! Persistent Copy-on-Write secondary-indexed tables for [`WorldStateSnapshot`] (`#1543`).
//!
//! Provides [`IndexedItemTable`] and [`IndexedCharacterTable`], drop-in replacements for
//! `CowMap<i64, InventoryItemRecord>` and `CowMap<i64, CharacterRecord>` that automatically
//! maintain persistent `imbl::OrdSet` secondary indexes across point writes, `Drop`-guarded
//! [`ItemMut`] / [`CharacterMut`] mutations, [`Entry`] operations, `retain`, lazy invalidation on
//! `iter_mut`/`values_mut`, `O(1)` snapshot `Clone`, rollback, and `Deserialize`.

use crate::cow::{
    CowDiffIter, CowMap, CowMapEntry, CowMapOccupiedEntry, CowMapVacantEntry, IntoIter, Iter,
    IterMut, Keys, RangeIter, Values, ValuesMut,
};
use crate::types::{CharacterRecord, InventoryFlag, InventoryItemRecord};
use imbl::OrdSet;
use serde::de::{Deserialize, Deserializer};
use serde::ser::{Serialize, Serializer};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::ops::{Deref, DerefMut, Index, RangeBounds};
use std::sync::{Arc, OnceLock};

trait SecondaryIndexState<V>: Default + Clone {
    type Key: Copy + Eq;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ItemIndexKey {
    location_id: i64,
    owner_id: i64,
    flag_u16: u16,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ItemIndexes {
    by_location: OrdSet<(i64, i64)>,
    by_location_flag: OrdSet<(i64, u16, i64)>,
    by_owner: OrdSet<(i64, i64)>,
}

impl SecondaryIndexState<InventoryItemRecord> for ItemIndexes {
    type Key = ItemIndexKey;

    #[inline]
    fn extract_key(rec: &InventoryItemRecord) -> Self::Key {
        ItemIndexKey {
            location_id: rec.location_id,
            owner_id: rec.owner_id,
            flag_u16: rec.flag as u16,
        }
    }

    #[inline]
    fn insert_row(&mut self, id: i64, key: Self::Key) {
        self.by_location.insert((key.location_id, id));
        self.by_location_flag
            .insert((key.location_id, key.flag_u16, id));
        self.by_owner.insert((key.owner_id, id));
    }

    #[inline]
    fn remove_row(&mut self, id: i64, key: Self::Key) {
        self.by_location.remove(&(key.location_id, id));
        self.by_location_flag
            .remove(&(key.location_id, key.flag_u16, id));
        self.by_owner.remove(&(key.owner_id, id));
    }

    #[inline]
    fn update_row(&mut self, id: i64, old: Self::Key, new: Self::Key) {
        if old.location_id != new.location_id {
            self.by_location.remove(&(old.location_id, id));
            self.by_location.insert((new.location_id, id));
        }
        if old.location_id != new.location_id || old.flag_u16 != new.flag_u16 {
            self.by_location_flag
                .remove(&(old.location_id, old.flag_u16, id));
            self.by_location_flag
                .insert((new.location_id, new.flag_u16, id));
        }
        if old.owner_id != new.owner_id {
            self.by_owner.remove(&(old.owner_id, id));
            self.by_owner.insert((new.owner_id, id));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CharacterIndexKey {
    active_ship_id: i64,
    corporation_id: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
        mut_guard = $mut_guard:ident,
        entry = $entry:ident,
        occupied = $occupied:ident,
        vacant = $vacant:ident,
        table_doc = $table_doc:expr,
        guard_doc = $guard_doc:expr,
    ) => {
        #[doc = $table_doc]
        pub struct $table {
            rows: CowMap<i64, $record>,
            indexes: OnceLock<$indexes>,
        }

        impl $table {
            /// Creates an empty indexed table with materialized empty secondary indexes.
            #[inline]
            pub fn new() -> Self {
                Self {
                    rows: CowMap::new(),
                    indexes: OnceLock::from($indexes::default()),
                }
            }

            /// Creates an empty indexed table (capacity hint accepted for `CowMap` compatibility).
            #[inline]
            pub fn with_capacity(_capacity: usize) -> Self {
                Self::new()
            }

            #[inline]
            fn ensure_indexes(&self) -> &$indexes {
                self.indexes
                    .get_or_init(|| build_indexes_from_rows::<$record, $indexes>(&self.rows))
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

            /// Removes all rows and resets secondary indexes in `O(1)`.
            #[inline]
            pub fn clear(&mut self) {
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
                self.rows.iter()
            }

            /// Returns an iterator over `&i64` keys in ascending key order.
            #[inline]
            pub fn keys(&self) -> Keys<'_, i64, $record> {
                self.rows.keys()
            }

            /// Returns an iterator over `&Record` values in ascending key order.
            #[inline]
            pub fn values(&self) -> Values<'_, i64, $record> {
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

            /// Inserts a row, updating secondary indexes incrementally when materialized.
            #[inline]
            pub fn insert(&mut self, key: i64, value: $record) -> Option<$record> {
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

            /// Inserts a pre-wrapped `Arc` row, updating secondary indexes incrementally when materialized.
            #[inline]
            pub fn insert_arc(&mut self, key: i64, value: Arc<$record>) -> Option<Arc<$record>> {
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

            /// Removes a row, updating secondary indexes incrementally when materialized.
            #[inline]
            pub fn remove(&mut self, key: &i64) -> Option<$record> {
                let prev = self.rows.remove(key);
                if let (Some(indexes), Some(old)) = (self.indexes.get_mut(), &prev) {
                    indexes.remove_row(
                        *key,
                        <$indexes as SecondaryIndexState<$record>>::extract_key(old),
                    );
                }
                prev
            }

            /// Removes a row and returns `(key, value)`, updating secondary indexes when materialized.
            #[inline]
            pub fn remove_entry(&mut self, key: &i64) -> Option<(i64, $record)> {
                let prev = self.rows.remove_entry(key);
                if let (Some(indexes), Some((k, old))) = (self.indexes.get_mut(), &prev) {
                    indexes.remove_row(
                        *k,
                        <$indexes as SecondaryIndexState<$record>>::extract_key(old),
                    );
                }
                prev
            }

            /// Returns a `Drop`-guarded mutable reference that keeps secondary indexes consistent on drop.
            #[inline]
            pub fn get_mut(&mut self, key: &i64) -> Option<$mut_guard<'_>> {
                let _ = self.ensure_indexes();
                let indexes = self
                    .indexes
                    .get_mut()
                    .expect("indexed table indexes initialized");
                let row = self.rows.get_mut(key)?;
                let old = <$indexes as SecondaryIndexState<$record>>::extract_key(row);
                Some($mut_guard {
                    id: *key,
                    old,
                    row,
                    indexes,
                })
            }

            /// Gets the given key's entry view for in-place indexed manipulation.
            #[inline]
            pub fn entry(&mut self, key: i64) -> $entry<'_> {
                let _ = self.ensure_indexes();
                let indexes = self
                    .indexes
                    .get_mut()
                    .expect("indexed table indexes initialized");
                match self.rows.entry(key) {
                    CowMapEntry::Occupied(inner) => $entry::Occupied($occupied {
                        key,
                        inner,
                        indexes,
                    }),
                    CowMapEntry::Vacant(inner) => $entry::Vacant($vacant {
                        key,
                        inner,
                        indexes,
                    }),
                }
            }

            /// Invalidates cached secondary indexes and returns a mutable iterator over `(&i64, &mut Record)`.
            ///
            /// Secondary indexes are lazily rebuilt on the next indexed query, `get_mut`, `entry`,
            /// or `Clone`. Increments `cow_full_touch_total` (`#[track_caller]`).
            #[track_caller]
            pub fn iter_mut(&mut self) -> IterMut<'_, i64, $record> {
                self.indexes.take();
                self.rows.iter_mut()
            }

            /// Invalidates cached secondary indexes and returns a mutable iterator over `&mut Record`.
            ///
            /// Secondary indexes are lazily rebuilt on the next indexed query, `get_mut`, `entry`,
            /// or `Clone`. Increments `cow_full_touch_total` (`#[track_caller]`).
            #[track_caller]
            pub fn values_mut(&mut self) -> ValuesMut<'_, i64, $record> {
                self.indexes.take();
                self.rows.values_mut()
            }

            /// Retains only rows matching `f`, keeping materialized indexes synchronized even on unwind.
            #[track_caller]
            pub fn retain<F>(&mut self, mut f: F)
            where
                F: FnMut(&i64, &mut $record) -> bool,
            {
                // Take indexes out before iterating so any panic inside `f` leaves `self.indexes`
                // empty for clean lazy rebuild instead of partially updated.
                let mut indexes = self.indexes.take();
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
                f.debug_map().entries(self.iter()).finish()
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
                        indexes.remove_row(
                            k,
                            <$indexes as SecondaryIndexState<$record>>::extract_key(&old),
                        );
                    }
                    indexes.insert_row(k, new_key);
                }
                Self {
                    rows,
                    indexes: OnceLock::from(indexes),
                }
            }
        }

        impl Extend<(i64, $record)> for $table {
            fn extend<T: IntoIterator<Item = (i64, $record)>>(&mut self, iter: T) {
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

            #[track_caller]
            #[inline]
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

        #[doc = $guard_doc]
        pub struct $mut_guard<'a> {
            id: i64,
            old: <$indexes as SecondaryIndexState<$record>>::Key,
            row: &'a mut $record,
            indexes: &'a mut $indexes,
        }

        impl Deref for $mut_guard<'_> {
            type Target = $record;

            #[inline]
            fn deref(&self) -> &Self::Target {
                self.row
            }
        }

        impl DerefMut for $mut_guard<'_> {
            #[inline]
            fn deref_mut(&mut self) -> &mut Self::Target {
                self.row
            }
        }

        impl Drop for $mut_guard<'_> {
            #[inline]
            fn drop(&mut self) {
                let cur = <$indexes as SecondaryIndexState<$record>>::extract_key(self.row);
                if cur != self.old {
                    self.indexes.update_row(self.id, self.old, cur);
                }
            }
        }

        impl fmt::Debug for $mut_guard<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Debug::fmt(&*self.row, f)
            }
        }

        #[doc = concat!("A view into a single entry in [`", stringify!($table), "`], which may either be occupied or vacant.")]
        pub enum $entry<'a> {
            Occupied($occupied<'a>),
            Vacant($vacant<'a>),
        }

        #[doc = concat!("Occupied entry in [`", stringify!($table), "`].")]
        pub struct $occupied<'a> {
            key: i64,
            inner: CowMapOccupiedEntry<'a, i64, $record>,
            indexes: &'a mut $indexes,
        }

        #[doc = concat!("Vacant entry in [`", stringify!($table), "`].")]
        pub struct $vacant<'a> {
            key: i64,
            inner: CowMapVacantEntry<'a, i64, $record>,
            indexes: &'a mut $indexes,
        }

        impl<'a> $entry<'a> {
            /// Ensures a row is in the entry by inserting `default` if vacant, returning a
            /// drop-guarded mutable handle.
            #[inline]
            pub fn or_insert(self, default: $record) -> $mut_guard<'a> {
                match self {
                    Self::Occupied(occ) => occ.into_mut(),
                    Self::Vacant(vac) => vac.insert(default),
                }
            }

            /// Ensures a row is in the entry by inserting `default()` if vacant, returning a
            /// drop-guarded mutable handle.
            #[inline]
            pub fn or_insert_with<F: FnOnce() -> $record>(self, default: F) -> $mut_guard<'a> {
                match self {
                    Self::Occupied(occ) => occ.into_mut(),
                    Self::Vacant(vac) => vac.insert(default()),
                }
            }

            /// Ensures a row is in the entry by inserting `default(key)` if vacant, returning a
            /// drop-guarded mutable handle.
            #[inline]
            pub fn or_insert_with_key<F: FnOnce(&i64) -> $record>(
                self,
                default: F,
            ) -> $mut_guard<'a> {
                match self {
                    Self::Occupied(occ) => occ.into_mut(),
                    Self::Vacant(vac) => {
                        let val = default(vac.key());
                        vac.insert(val)
                    }
                }
            }

            /// Ensures a row is in the entry by inserting `Default::default()` if vacant.
            #[inline]
            pub fn or_default(self) -> $mut_guard<'a> {
                self.or_insert_with(<$record>::default)
            }

            /// Provides in-place mutable access to an occupied entry, keeping secondary indexes
            /// consistent immediately when `f` completes (or unwinds).
            #[inline]
            pub fn and_modify<F: FnOnce(&mut $record)>(mut self, f: F) -> Self {
                if let Self::Occupied(ref mut occ) = self {
                    let mut guard = occ.get_mut();
                    f(&mut *guard);
                }
                self
            }

            /// Returns a reference to this entry's key.
            #[inline]
            pub fn key(&self) -> &i64 {
                match self {
                    Self::Occupied(occ) => occ.key(),
                    Self::Vacant(vac) => vac.key(),
                }
            }
        }

        impl<'a> $occupied<'a> {
            #[inline]
            pub fn key(&self) -> &i64 {
                self.inner.key()
            }

            #[inline]
            pub fn get(&self) -> &$record {
                self.inner.get()
            }

            #[inline]
            pub fn get_arc(&self) -> &Arc<$record> {
                self.inner.get_arc()
            }

            #[inline]
            pub fn get_mut(&mut self) -> $mut_guard<'_> {
                let old = <$indexes as SecondaryIndexState<$record>>::extract_key(self.inner.get());
                let row = self.inner.get_mut();
                $mut_guard {
                    id: self.key,
                    old,
                    row,
                    indexes: self.indexes,
                }
            }

            #[inline]
            pub fn into_mut(self) -> $mut_guard<'a> {
                let old = <$indexes as SecondaryIndexState<$record>>::extract_key(self.inner.get());
                let row = self.inner.into_mut();
                $mut_guard {
                    id: self.key,
                    old,
                    row,
                    indexes: self.indexes,
                }
            }

            #[inline]
            pub fn insert(&mut self, value: $record) -> $record {
                let new_key = <$indexes as SecondaryIndexState<$record>>::extract_key(&value);
                let old_rec = self.inner.insert(value);
                self.indexes.update_row(
                    self.key,
                    <$indexes as SecondaryIndexState<$record>>::extract_key(&old_rec),
                    new_key,
                );
                old_rec
            }

            #[inline]
            pub fn remove(self) -> $record {
                let old_rec = self.inner.remove();
                self.indexes.remove_row(
                    self.key,
                    <$indexes as SecondaryIndexState<$record>>::extract_key(&old_rec),
                );
                old_rec
            }

            #[inline]
            pub fn remove_entry(self) -> (i64, $record) {
                let (k, old_rec) = self.inner.remove_entry();
                self.indexes.remove_row(
                    k,
                    <$indexes as SecondaryIndexState<$record>>::extract_key(&old_rec),
                );
                (k, old_rec)
            }
        }

        impl<'a> $vacant<'a> {
            #[inline]
            pub fn key(&self) -> &i64 {
                self.inner.key()
            }

            #[inline]
            pub fn into_key(self) -> i64 {
                self.inner.into_key()
            }

            #[inline]
            pub fn insert(self, value: $record) -> $mut_guard<'a> {
                let new_key = <$indexes as SecondaryIndexState<$record>>::extract_key(&value);
                self.indexes.insert_row(self.key, new_key);
                let row = self.inner.insert(value);
                $mut_guard {
                    id: self.key,
                    old: new_key,
                    row,
                    indexes: self.indexes,
                }
            }
        }
    };
}

define_indexed_table!(
    table = IndexedItemTable,
    record = InventoryItemRecord,
    indexes = ItemIndexes,
    mut_guard = ItemMut,
    entry = ItemTableEntry,
    occupied = ItemOccupiedEntry,
    vacant = ItemVacantEntry,
    table_doc = "Copy-on-Write inventory item table with persistent `O(log N)` secondary indexes (`by_location`, `by_location_flag`, `by_owner`).",
    guard_doc = "Drop-guarded mutable handle to an [`InventoryItemRecord`] that updates [`IndexedItemTable`] secondary indexes on drop.",
);

define_indexed_table!(
    table = IndexedCharacterTable,
    record = CharacterRecord,
    indexes = CharacterIndexes,
    mut_guard = CharacterMut,
    entry = CharacterTableEntry,
    occupied = CharacterOccupiedEntry,
    vacant = CharacterVacantEntry,
    table_doc = "Copy-on-Write character table with persistent `O(log N)` secondary indexes (`by_active_ship`, `by_corporation`).",
    guard_doc = "Drop-guarded mutable handle to a [`CharacterRecord`] that updates [`IndexedCharacterTable`] secondary indexes on drop.",
);

impl IndexedItemTable {
    /// Returns an `O(log N + k)` iterator of map keys whose `location_id == location_id`.
    #[inline]
    pub fn ids_in_location(&self, location_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.ensure_indexes()
            .by_location
            .range((location_id, i64::MIN)..=(location_id, i64::MAX))
            .map(|&(_, id)| id)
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

    /// Returns an `O(log N + k)` iterator of map keys matching `(location_id, flag)`.
    #[inline]
    pub fn ids_in_location_with_flag(
        &self,
        location_id: i64,
        flag: InventoryFlag,
    ) -> impl Iterator<Item = i64> + '_ {
        let flag_u16 = flag as u16;
        self.ensure_indexes()
            .by_location_flag
            .range((location_id, flag_u16, i64::MIN)..=(location_id, flag_u16, i64::MAX))
            .map(|&(_, _, id)| id)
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

    /// Returns an `O(log N + k)` iterator of map keys whose `owner_id == owner_id`.
    #[inline]
    pub fn ids_owned_by(&self, owner_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.ensure_indexes()
            .by_owner
            .range((owner_id, i64::MIN)..=(owner_id, i64::MAX))
            .map(|&(_, id)| id)
    }

    /// Returns an `O(log N + k)` iterator of item records whose `owner_id == owner_id`.
    #[inline]
    pub fn items_owned_by(&self, owner_id: i64) -> impl Iterator<Item = &InventoryItemRecord> + '_ {
        self.ids_owned_by(owner_id)
            .filter_map(|id| self.rows.get(&id))
    }

    /// Collects all descendant map keys contained inside `root_id` (excluding `root_id`) in
    /// deterministic breadth-first order using `by_location`, with a `visited` cycle guard.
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

    /// Asserts that `by_location`, `by_location_flag`, and `by_owner` match a fresh rebuild from `rows`.
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_indexes_consistent(&self) {
        let actual = self.ensure_indexes();
        let expected = build_indexes_from_rows::<InventoryItemRecord, ItemIndexes>(&self.rows);
        assert_eq!(
            actual.by_location.len(),
            self.rows.len(),
            "IndexedItemTable::by_location len mismatch against rows"
        );
        assert_eq!(
            actual.by_location_flag.len(),
            self.rows.len(),
            "IndexedItemTable::by_location_flag len mismatch against rows"
        );
        assert_eq!(
            actual.by_owner.len(),
            self.rows.len(),
            "IndexedItemTable::by_owner len mismatch against rows"
        );
        assert_eq!(
            &actual.by_location, &expected.by_location,
            "IndexedItemTable::by_location diverged from rows"
        );
        assert_eq!(
            &actual.by_location_flag, &expected.by_location_flag,
            "IndexedItemTable::by_location_flag diverged from rows"
        );
        assert_eq!(
            &actual.by_owner, &expected.by_owner,
            "IndexedItemTable::by_owner diverged from rows"
        );
    }

    #[cfg(test)]
    pub(crate) fn is_indexes_materialized(&self) -> bool {
        self.indexes.get().is_some()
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
    /// (always empty when `active_ship_id <= 0`).
    #[inline]
    pub fn ids_by_active_ship(&self, active_ship_id: i64) -> impl Iterator<Item = i64> + '_ {
        (active_ship_id > 0)
            .then(|| {
                self.ensure_indexes()
                    .by_active_ship
                    .range((active_ship_id, i64::MIN)..=(active_ship_id, i64::MAX))
                    .map(|&(_, id)| id)
            })
            .into_iter()
            .flatten()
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

    /// Returns an `O(log N + k)` iterator of map keys whose `corporation_id == corporation_id`.
    #[inline]
    pub fn ids_by_corporation(&self, corporation_id: i64) -> impl Iterator<Item = i64> + '_ {
        self.ensure_indexes()
            .by_corporation
            .range((corporation_id, i64::MIN)..=(corporation_id, i64::MAX))
            .map(|&(_, id)| id)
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

    /// Asserts that `by_active_ship` and `by_corporation` match a fresh rebuild from `rows`.
    #[cfg(any(test, feature = "testkit"))]
    pub fn assert_indexes_consistent(&self) {
        let actual = self.ensure_indexes();
        let expected = build_indexes_from_rows::<CharacterRecord, CharacterIndexes>(&self.rows);
        assert_eq!(
            actual.by_corporation.len(),
            self.rows.len(),
            "IndexedCharacterTable::by_corporation len mismatch against rows"
        );
        assert_eq!(
            &actual.by_active_ship, &expected.by_active_ship,
            "IndexedCharacterTable::by_active_ship diverged from rows"
        );
        assert_eq!(
            &actual.by_corporation, &expected.by_corporation,
            "IndexedCharacterTable::by_corporation diverged from rows"
        );
    }

    #[cfg(test)]
    pub(crate) fn is_indexes_materialized(&self) -> bool {
        self.indexes.get().is_some()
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

#[cfg(test)]
#[path = "indexed_tables_tests.rs"]
mod indexed_tables_tests;
