//! Backend-agnostic KV traits (`KvRead`, `KvWrite`), [`KvError`], [`prefix_end`], [`PrefixedKv`],
//! and in-memory [`MemKv`] shared by `L1` siblings (`zenon-abi`, `zenon-store`) without an
//! `L1 -> L1` DAG edge.

#![forbid(unsafe_code)]

use std::collections::btree_map;
use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::Arc;

crate::define_error! {
    /// Storage errors surfaced across the `KvRead` / `KvWrite` boundary.
    #[derive(Debug, Clone, Eq, PartialEq)]
    pub enum KvError {
        NotFound => "not found",
        Closed => "storage closed",
        Corrupt(msg: String) => "storage corruption: {msg}",
        Io(msg: String) => "storage i/o error: {msg}",
        Other(msg: String) => "{msg}",
    }
}

impl KvError {
    /// Returns `true` when the requested key was absent.
    #[inline]
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
    }

    /// Returns `true` for unrecoverable disk/engine corruption (`FatalStore` in `DealWithErr`).
    #[inline]
    pub fn is_fatal_io_or_corrupt(&self) -> bool {
        matches!(self, Self::Io(_) | Self::Corrupt(_))
    }
}

impl From<std::io::Error> for KvError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Owned, double-ended key/value iterator returned by [`KvRead::iter_prefix`].
pub type KvIter<'a> = Box<dyn DoubleEndedIterator<Item = Result<(Vec<u8>, Vec<u8>), KvError>> + 'a>;

/// Entries in the order of their keys.
pub type KvEntries = Vec<(Vec<u8>, Vec<u8>)>;

/// Writes in the order of their keys, `None` for a key that they delete.
pub type KvWrites = Vec<(Vec<u8>, Option<Vec<u8>>)>;

/// Read-only key-value storage interface (implemented by `MemKv`, `FlatOverlay`, `FrontierView`,
/// and `HistoricalView`).
pub trait KvRead {
    /// Returns `Ok(Some(value))` when present, `Ok(None)` when absent.
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError>;

    /// Returns `true` when `key` is present.
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        Ok(self.get(key)?.is_some())
    }

    /// Iterates all `(key, value)` entries whose keys start with `prefix` in lexicographic order.
    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError>;

    /// Returns the first `limit` entries from `start` on whose keys are below `end`. An empty `end`
    /// is no bound.
    ///
    /// What [`Self::iter_prefix`] returns may hold copies of everything in its range. The stores
    /// of a chain read a number of entries here that depends on `limit` only.
    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        let shared = start.iter().zip(end).take_while(|(a, b)| a == b).count();
        self.iter_prefix(&start[..shared])?
            .skip_while(|entry| matches!(entry, Ok((key, _)) if key.as_slice() < start))
            .take_while(|entry| match entry {
                Ok((key, _)) => end.is_empty() || key.as_slice() < end,
                Err(_) => true,
            })
            .take(limit)
            .collect()
    }
}

/// Read-write key-value storage interface (implemented by `MemKv` and `FlatOverlay`).
pub trait KvWrite: KvRead {
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError>;

    fn delete(&mut self, key: &[u8]) -> Result<(), KvError>;
}

impl<T: KvRead + ?Sized> KvRead for &T {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        (**self).get(key)
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        (**self).has(key)
    }

    #[inline]
    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        (**self).iter_prefix(prefix)
    }

    #[inline]
    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        (**self).read_range(start, end, limit)
    }
}

impl<T: KvRead + ?Sized> KvRead for &mut T {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        (**self).get(key)
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        (**self).has(key)
    }

    #[inline]
    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        (**self).iter_prefix(prefix)
    }

    #[inline]
    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        (**self).read_range(start, end, limit)
    }
}

impl<T: KvWrite + ?Sized> KvWrite for &mut T {
    #[inline]
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        (**self).put(key, value)
    }

    #[inline]
    fn delete(&mut self, key: &[u8]) -> Result<(), KvError> {
        (**self).delete(key)
    }
}

impl<T: KvRead + ?Sized> KvRead for Box<T> {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        (**self).get(key)
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        (**self).has(key)
    }

    #[inline]
    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        (**self).iter_prefix(prefix)
    }

    #[inline]
    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        (**self).read_range(start, end, limit)
    }
}

impl<T: KvRead + ?Sized> KvRead for Arc<T> {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        (**self).get(key)
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        (**self).has(key)
    }

    #[inline]
    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        (**self).iter_prefix(prefix)
    }

    #[inline]
    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        (**self).read_range(start, end, limit)
    }
}

/// Returns the smallest byte string strictly greater than every key starting with `prefix`,
/// or `None` (unbounded upper end) if `prefix` is empty or consists solely of `0xFF` bytes.
pub fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let last = prefix.iter().rposition(|&b| b != 0xFF)?;
    let mut end = prefix[..=last].to_vec();
    end[last] += 1;
    Some(end)
}

/// The entries of `map` from `start` on whose keys are below `end` (empty: no bound).
pub fn map_range<'a, V>(
    map: &'a BTreeMap<Vec<u8>, V>,
    start: &[u8],
    end: &[u8],
) -> impl Iterator<Item = (&'a Vec<u8>, &'a V)> {
    let end_bound = if end.is_empty() {
        Bound::Unbounded
    } else {
        Bound::Excluded(end)
    };
    // `BTreeMap::range` panics if the start is behind the end.
    let some = end.is_empty() || start < end;
    some.then(|| map.range::<[u8], _>((Bound::Included(start), end_bound)))
        .into_iter()
        .flatten()
}

/// [`KvRead::read_range`] of a store that consists of writes and what lies below them. Like it,
/// `writes` and `base` return the first ones from a key on that are below another key.
pub fn read_range_over<E>(
    start: &[u8],
    end: &[u8],
    limit: usize,
    writes: impl Fn(&[u8], &[u8], usize) -> KvWrites,
    base: impl Fn(&[u8], &[u8], usize) -> Result<KvEntries, E>,
) -> Result<KvEntries, E> {
    let mut found = KvEntries::new();
    let mut start = start.to_vec();
    while found.len() < limit && (end.is_empty() || start.as_slice() < end) {
        let wanted = limit - found.len();
        let over = writes(&start, end, wanted);
        // There may be more writes behind the last one, so go no further than that.
        let next = match over.last() {
            Some((last, _)) if over.len() == wanted => Some([last.as_slice(), &[0]].concat()),
            _ => None,
        };
        // Each write can hide an entry, so this is enough for `wanted` that are left.
        let enough = wanted.saturating_add(over.len());
        let below = base(&start, next.as_deref().unwrap_or(end), enough)?;
        let below = below.into_iter().map(|(key, value)| (key, Some(value)));
        let mut merged: BTreeMap<_, _> = below.collect();
        merged.extend(over);
        let entries = merged.into_iter();
        let entries = entries.filter_map(|(key, value)| Some((key, value?)));
        found.extend(entries.take(wanted));
        let Some(next) = next else { break };
        start = next;
    }
    Ok(found)
}

/// Simple deterministic in-memory [`KvRead`] + [`KvWrite`] store backed by a [`BTreeMap`].
#[derive(Debug, Default, Clone, Eq, PartialEq)]
pub struct MemKv(BTreeMap<Vec<u8>, Vec<u8>>);

impl MemKv {
    #[inline]
    pub fn new() -> Self {
        Self(BTreeMap::new())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn iter(&self) -> btree_map::Iter<'_, Vec<u8>, Vec<u8>> {
        self.0.iter()
    }
}

impl KvRead for MemKv {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        Ok(self.0.get(key).cloned())
    }

    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        Ok(self.0.contains_key(key))
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        let lower = Bound::Included(prefix.to_vec());
        let upper = match prefix_end(prefix) {
            Some(end) => Bound::Excluded(end),
            None => Bound::Unbounded,
        };
        Ok(Box::new(
            self.0
                .range((lower, upper))
                .map(|(k, v)| Ok((k.clone(), v.clone()))),
        ))
    }

    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        let entries = map_range(&self.0, start, end).take(limit);
        Ok(entries.map(|(k, v)| (k.clone(), v.clone())).collect())
    }
}

impl KvWrite for MemKv {
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        self.0.insert(key.to_vec(), value.to_vec());
        Ok(())
    }

    fn delete(&mut self, key: &[u8]) -> Result<(), KvError> {
        self.0.remove(key);
        Ok(())
    }
}

/// Scoped key-prefix view over any [`KvRead`] (or [`KvWrite`]) store, replacing Go's `SubKv`.
///
/// Works uniformly with owned stores (`PrefixedKv::new(mem_kv, p)`), borrowed read views
/// (`PrefixedKv::new(&frontier_view, p)`), and mutable overlays
/// (`PrefixedKv::new(&mut overlay, p)`). Prepends `prefix` on every `get`/`has`/`put`/`delete`/
/// `iter_prefix`/`read_range` call and strips `prefix` from every yielded key while preserving
/// [`DoubleEndedIterator`].
#[derive(Debug, Clone)]
pub struct PrefixedKv<K> {
    inner: K,
    prefix: Vec<u8>,
}

impl<K> PrefixedKv<K> {
    /// Wraps `inner` so all KV operations are scoped under `prefix`.
    #[inline]
    pub fn new(inner: K, prefix: impl Into<Vec<u8>>) -> Self {
        Self {
            inner,
            prefix: prefix.into(),
        }
    }

    /// Returns the configured key prefix.
    #[inline]
    pub fn prefix(&self) -> &[u8] {
        &self.prefix
    }

    /// Borrows the underlying store.
    #[inline]
    pub fn inner(&self) -> &K {
        &self.inner
    }

    /// Mutably borrows the underlying store.
    #[inline]
    pub fn inner_mut(&mut self) -> &mut K {
        &mut self.inner
    }

    /// Unwraps and returns the underlying store.
    #[inline]
    pub fn into_inner(self) -> K {
        self.inner
    }

    #[inline]
    fn full_key(&self, key: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.prefix.len() + key.len());
        out.extend_from_slice(&self.prefix);
        out.extend_from_slice(key);
        out
    }

    fn strip(&self, (key, value): (Vec<u8>, Vec<u8>)) -> Result<(Vec<u8>, Vec<u8>), KvError> {
        let stripped = key.strip_prefix(self.prefix.as_slice()).ok_or_else(|| {
            KvError::Corrupt("prefixed iterator yielded key outside prefix scope".into())
        })?;
        Ok((stripped.to_vec(), value))
    }
}

impl<K: KvRead> KvRead for PrefixedKv<K> {
    #[inline]
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
        self.inner.get(&self.full_key(key))
    }

    #[inline]
    fn has(&self, key: &[u8]) -> Result<bool, KvError> {
        self.inner.has(&self.full_key(key))
    }

    fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
        let inner_iter = self.inner.iter_prefix(&self.full_key(prefix))?;
        Ok(Box::new(inner_iter.map(|item| self.strip(item?))))
    }

    fn read_range(&self, start: &[u8], end: &[u8], limit: usize) -> Result<KvEntries, KvError> {
        let end = if end.is_empty() {
            prefix_end(&self.prefix).unwrap_or_default()
        } else {
            self.full_key(end)
        };
        let entries = self.inner.read_range(&self.full_key(start), &end, limit)?;
        entries.into_iter().map(|entry| self.strip(entry)).collect()
    }
}

impl<K: KvWrite> KvWrite for PrefixedKv<K> {
    #[inline]
    fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), KvError> {
        let fk = self.full_key(key);
        self.inner.put(&fk, value)
    }

    #[inline]
    fn delete(&mut self, key: &[u8]) -> Result<(), KvError> {
        let fk = self.full_key(key);
        self.inner.delete(&fk)
    }
}

#[cfg(test)]
mod tests {
    use zenon_testkit::{check_prop, prop_assert_eq};

    use super::*;

    #[test]
    fn kv_error_predicates_and_display() {
        assert!(KvError::NotFound.is_not_found());
        assert!(!KvError::NotFound.is_fatal_io_or_corrupt());
        assert!(KvError::Corrupt("crc".into()).is_fatal_io_or_corrupt());
        assert!(KvError::Io("eio".into()).is_fatal_io_or_corrupt());
        assert!(!KvError::Closed.is_fatal_io_or_corrupt());
        assert!(!KvError::Other("misc".into()).is_fatal_io_or_corrupt());
        let io_err: KvError = std::io::Error::other("disk").into();
        assert!(io_err.is_fatal_io_or_corrupt());
        assert_eq!(KvError::NotFound.to_string(), "not found");
        assert_eq!(KvError::Closed.to_string(), "storage closed");
    }

    #[test]
    fn prefix_end_boundaries() {
        assert_eq!(prefix_end(&[]), None);
        assert_eq!(prefix_end(&[0xFF]), None);
        assert_eq!(prefix_end(&[0xFF, 0xFF, 0xFF]), None);
        assert_eq!(prefix_end(&[0x00]), Some(vec![0x01]));
        assert_eq!(prefix_end(&[0x01, 0xFF]), Some(vec![0x02]));
        assert_eq!(prefix_end(&[0x00, 0xFF, 0xFF]), Some(vec![0x01]));
        assert_eq!(prefix_end(&[0x12, 0x34]), Some(vec![0x12, 0x35]));
    }

    #[test]
    fn mem_kv_crud_has_blanket_impls_and_prefix_iter() {
        let mut kv = MemKv::new();
        assert!(kv.is_empty());
        assert_eq!(kv.len(), 0);
        assert_eq!(kv.get(b"missing").unwrap(), None);
        assert!(!kv.has(b"missing").unwrap());

        // Blanket `&mut T` write & `&T` read impls
        fn write_via_ref(w: &mut impl KvWrite) {
            w.put(b"", b"empty-key").unwrap();
            w.put(b"a", b"").unwrap();
            w.put(b"ab", b"1").unwrap();
            w.put(b"ac", b"2").unwrap();
            w.put(&[0xFF], b"f1").unwrap();
            w.put(&[0xFF, 0x00], b"f2").unwrap();
            w.put(&[0xFF, 0xFF], b"f3").unwrap();
            w.put(b"ab", b"1-updated").unwrap();
        }
        write_via_ref(&mut kv);
        assert_eq!(kv.len(), 7);
        assert!(!kv.is_empty());

        let r: &MemKv = &kv;
        assert!(r.has(b"a").unwrap());
        assert_eq!(r.get(b"a").unwrap(), Some(Vec::new()));
        assert_eq!(r.get(b"ab").unwrap(), Some(b"1-updated".to_vec()));
        assert_eq!(r.iter().count(), 7);

        let fwd: Vec<_> = r
            .iter_prefix(b"a")
            .unwrap()
            .map(|res| res.unwrap())
            .collect();
        assert_eq!(
            fwd,
            vec![
                (b"a".to_vec(), vec![]),
                (b"ab".to_vec(), b"1-updated".to_vec()),
                (b"ac".to_vec(), b"2".to_vec()),
            ]
        );
        let rev: Vec<_> = r
            .iter_prefix(b"a")
            .unwrap()
            .rev()
            .map(|res| res.unwrap())
            .collect();
        assert!(rev.iter().eq(fwd.iter().rev()));

        // Empty prefix yields all entries; all-0xFF prefix yields all 0xFF* entries.
        assert_eq!(r.iter_prefix(b"").unwrap().count(), 7);
        let ff: Vec<_> = r
            .iter_prefix(&[0xFF])
            .unwrap()
            .map(|res| res.unwrap().0)
            .collect();
        assert_eq!(ff, vec![vec![0xFF], vec![0xFF, 0x00], vec![0xFF, 0xFF]]);
        let ff2: Vec<_> = r
            .iter_prefix(&[0xFF, 0xFF])
            .unwrap()
            .map(|res| res.unwrap().0)
            .collect();
        assert_eq!(ff2, vec![vec![0xFF, 0xFF]]);

        // Blanket Arc / Box reads
        let arc_kv = Arc::new(kv.clone());
        assert_eq!(arc_kv.get(b"ac").unwrap(), Some(b"2".to_vec()));
        let box_kv: Box<dyn KvRead> = Box::new(kv.clone());
        assert!(box_kv.has(b"ac").unwrap());

        kv.delete(b"ab").unwrap();
        kv.delete(b"never-existed").unwrap();
        assert!(!kv.has(b"ab").unwrap());
        assert_eq!(kv.len(), 6);
    }

    #[test]
    fn prop_mem_kv_prefix_iter_forward_reverse_matches_filter() {
        check_prop("prop_mem_kv_prefix_iter", |g| {
            let alphabet = [0x00u8, 0x01, 0xFE, 0xFF];
            let mut kv = MemKv::new();
            let mut model = BTreeMap::new();
            for _ in 0..g.range_usize(0..=20) {
                let k = g.vec_of(0..=3, |g| *g.one_of(&alphabet));
                if g.bool() {
                    let v = g.bytes(0..=8);
                    kv.put(&k, &v).map_err(|e| e.to_string())?;
                    model.insert(k, v);
                } else {
                    kv.delete(&k).map_err(|e| e.to_string())?;
                    model.remove(&k);
                }
            }
            for _ in 0..5 {
                let prefix = g.vec_of(0..=3, |g| *g.one_of(&alphabet));
                let want: Vec<(Vec<u8>, Vec<u8>)> = model
                    .iter()
                    .filter(|(k, _)| k.starts_with(&prefix))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let fwd: Vec<_> = kv
                    .iter_prefix(&prefix)
                    .map_err(|e| e.to_string())?
                    .map(|r| r.unwrap())
                    .collect();
                let rev: Vec<_> = kv
                    .iter_prefix(&prefix)
                    .map_err(|e| e.to_string())?
                    .rev()
                    .map(|r| r.unwrap())
                    .collect();
                prop_assert_eq!(&fwd, &want);
                let want_rev: Vec<_> = want.into_iter().rev().collect();
                prop_assert_eq!(&rev, &want_rev);
            }
            Ok(())
        });
    }

    /// A store that has no range read of its own.
    struct PrefixesOnly<'a>(&'a MemKv);

    impl KvRead for PrefixesOnly<'_> {
        fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, KvError> {
            self.0.get(key)
        }

        fn iter_prefix<'a>(&'a self, prefix: &[u8]) -> Result<KvIter<'a>, KvError> {
            self.0.iter_prefix(prefix)
        }
    }

    #[test]
    fn prop_read_range_returns_the_first_entries_of_a_range() {
        check_prop("prop_read_range", |g| {
            let alphabet = [0x00u8, 0x01, 0xFE, 0xFF];
            let mut base = MemKv::new();
            let mut writes = BTreeMap::new();
            for _ in 0..g.range_usize(0..=30) {
                let key = g.vec_of(0..=3, |g| *g.one_of(&alphabet));
                let value = g.bytes(0..=2);
                match g.range_usize(0..=3) {
                    0 | 1 => base.put(&key, &value).map_err(|e| e.to_string())?,
                    2 => drop(writes.insert(key, Some(value))),
                    _ => drop(writes.insert(key, None)),
                }
            }
            let mut visible = base.0.clone();
            for (key, value) in &writes {
                match value {
                    Some(value) => visible.insert(key.clone(), value.clone()),
                    None => visible.remove(key),
                };
            }
            for _ in 0..8 {
                let start = g.vec_of(0..=3, |g| *g.one_of(&alphabet));
                let end = g.vec_of(0..=3, |g| *g.one_of(&alphabet));
                let limit = *g.one_of(&[0, 1, 2, 3, 5, usize::MAX]);
                let first_of = |entries: &BTreeMap<Vec<u8>, Vec<u8>>, prefix: &[u8]| {
                    let entries = entries.iter().filter_map(|(key, value)| {
                        let key = key.strip_prefix(prefix)?;
                        let below = end.is_empty() || key < end.as_slice();
                        (key >= start.as_slice() && below).then(|| (key.to_vec(), value.clone()))
                    });
                    entries.take(limit).collect::<KvEntries>()
                };

                let of_base = first_of(&base.0, &[]);
                let got = base.read_range(&start, &end, limit).unwrap();
                prop_assert_eq!(&got, &of_base);
                let got = PrefixesOnly(&base).read_range(&start, &end, limit);
                prop_assert_eq!(&got.unwrap(), &of_base);

                let prefix = g.vec_of(0..=2, |g| *g.one_of(&alphabet));
                let got = PrefixedKv::new(&base, prefix.clone()).read_range(&start, &end, limit);
                prop_assert_eq!(got.unwrap(), first_of(&base.0, &prefix));

                let got = read_range_over(
                    &start,
                    &end,
                    limit,
                    |start, end, n| {
                        let writes = map_range(&writes, start, end).take(n);
                        writes.map(|(k, v)| (k.clone(), v.clone())).collect()
                    },
                    |start, end, n| base.read_range(start, end, n),
                );
                prop_assert_eq!(got.unwrap(), first_of(&visible, &[]));
            }
            Ok(())
        });
    }

    /// Both can have many more entries in the range than are asked for.
    #[test]
    fn a_range_read_over_writes_takes_few_from_both() {
        let key = |n: u32| n.to_be_bytes().to_vec();
        let read = |written: u32, deleted: std::ops::Range<u32>, limit: usize| {
            let writes: BTreeMap<_, _> = (0..written)
                .filter(|n| n % 2 == 1 || deleted.contains(n))
                .map(|n| (key(n), (n % 2 == 1).then(Vec::new)))
                .collect();
            let base: BTreeMap<_, _> = (0..10_000).step_by(2).map(|n| (key(n), vec![])).collect();
            let taken = std::cell::Cell::new((0, 0));
            let found = read_range_over::<KvError>(
                &key(0),
                &[],
                limit,
                |start, end, n| {
                    let some = map_range(&writes, start, end).take(n);
                    let some: KvWrites = some.map(|(k, v)| (k.clone(), v.clone())).collect();
                    taken.set((taken.get().0 + some.len(), taken.get().1));
                    some
                },
                |start, end, n| {
                    let some = map_range(&base, start, end).take(n);
                    let some: KvEntries = some.map(|(k, v)| (k.clone(), v.clone())).collect();
                    taken.set((taken.get().0, taken.get().1 + some.len()));
                    Ok(some)
                },
            );
            let found: Vec<_> = found.unwrap().into_iter().map(|(key, _)| key).collect();
            (found, taken.get())
        };
        let all = 10_000;
        assert_eq!(read(all, 0..0, 3), ((0..3).map(key).collect(), (3, 3)));
        assert_eq!(read(all, 0..0, 0), (vec![], (0, 0)));
        assert_eq!(read(0, 0..0, 3), (vec![key(0), key(2), key(4)], (0, 3)));
        // 0, 2 and 4 are gone, so this takes three parts: 0 to 2, 3 and 4, and 5.
        assert_eq!(read(all, 0..5, 3), (vec![key(1), key(3), key(5)], (6, 3)));
    }

    #[test]
    fn prefixed_kv_isolation_and_bidirectional_iter() {
        let mut base = MemKv::new();
        base.put(b"a", b"outside-short").unwrap();
        base.put(b"acc/other/k1", b"sibling").unwrap();
        base.put(b"acc/target/", b"exact-empty-suffix").unwrap();
        base.put(b"acc/target/k1", b"v1").unwrap();
        base.put(b"acc/target/sub/x", b"vx").unwrap();
        base.put(b"acc/target/sub/y", b"vy").unwrap();
        base.put(b"acc/z", b"outside-after").unwrap();
        base.put(&[0xFF, 0x01], b"ff-1").unwrap();
        base.put(&[0xFF, 0xFF, 0x02], b"ff-2").unwrap();

        // Read-only borrowed view (`&MemKv`) isolates strictly to `acc/target/`.
        {
            let ro = PrefixedKv::new(&base, b"acc/target/".to_vec());
            assert_eq!(ro.prefix(), b"acc/target/");
            assert_eq!(ro.get(b"").unwrap(), Some(b"exact-empty-suffix".to_vec()));
            assert_eq!(ro.get(b"k1").unwrap(), Some(b"v1".to_vec()));
            assert!(ro.has(b"sub/x").unwrap());
            assert!(!ro.has(b"other/k1").unwrap());
            assert_eq!(ro.get(b"missing").unwrap(), None);

            let fwd: Vec<_> = ro
                .iter_prefix(b"")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                fwd,
                vec![
                    (b"".to_vec(), b"exact-empty-suffix".to_vec()),
                    (b"k1".to_vec(), b"v1".to_vec()),
                    (b"sub/x".to_vec(), b"vx".to_vec()),
                    (b"sub/y".to_vec(), b"vy".to_vec()),
                ]
            );
            let mut rev: Vec<_> = ro
                .iter_prefix(b"")
                .unwrap()
                .rev()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rev.reverse();
            assert_eq!(rev, fwd);

            // Sub-prefix scan strips ONLY the outer `PrefixedKv` prefix (`acc/target/`).
            let sub_fwd: Vec<_> = ro
                .iter_prefix(b"sub/")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                sub_fwd,
                vec![
                    (b"sub/x".to_vec(), b"vx".to_vec()),
                    (b"sub/y".to_vec(), b"vy".to_vec()),
                ]
            );
            let sub_rev: Vec<_> = ro
                .iter_prefix(b"sub/")
                .unwrap()
                .rev()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                sub_rev,
                vec![
                    (b"sub/y".to_vec(), b"vy".to_vec()),
                    (b"sub/x".to_vec(), b"vx".to_vec()),
                ]
            );
        }

        // Mutable view (`&mut MemKv`) writes/deletes strictly under prefix without touching siblings.
        {
            let mut rw = PrefixedKv::new(&mut base, b"acc/target/".to_vec());
            rw.put(b"k2", b"v2").unwrap();
            rw.put(b"k1", b"v1-new").unwrap();
            rw.delete(b"sub/x").unwrap();
            assert_eq!(rw.get(b"k1").unwrap(), Some(b"v1-new".to_vec()));
            assert_eq!(rw.get(b"k2").unwrap(), Some(b"v2".to_vec()));
            assert!(!rw.has(b"sub/x").unwrap());
        }
        assert_eq!(
            base.get(b"acc/target/k1").unwrap(),
            Some(b"v1-new".to_vec())
        );
        assert_eq!(base.get(b"acc/target/k2").unwrap(), Some(b"v2".to_vec()));
        assert_eq!(base.get(b"acc/target/sub/x").unwrap(), None);
        assert_eq!(
            base.get(b"acc/other/k1").unwrap(),
            Some(b"sibling".to_vec())
        );
        assert_eq!(base.get(b"a").unwrap(), Some(b"outside-short".to_vec()));

        // Nested PrefixedKv & 0xFF boundary prefix.
        {
            let outer = PrefixedKv::new(&mut base, b"acc/".to_vec());
            let mut inner = PrefixedKv::new(outer, b"target/sub/".to_vec());
            inner.put(b"z", b"vz").unwrap();
            let got: Vec<_> = inner
                .iter_prefix(b"")
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                got,
                vec![
                    (b"y".to_vec(), b"vy".to_vec()),
                    (b"z".to_vec(), b"vz".to_vec()),
                ]
            );
            let outer_back = inner.into_inner();
            assert!(outer_back.inner().has(b"acc/target/sub/z").unwrap());
        }
        let ff_view = PrefixedKv::new(&base, vec![0xFF]);
        let ff_keys: Vec<_> = ff_view
            .iter_prefix(b"")
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            ff_keys,
            vec![
                (vec![0x01], b"ff-1".to_vec()),
                (vec![0xFF, 0x02], b"ff-2".to_vec()),
            ]
        );
    }
}
