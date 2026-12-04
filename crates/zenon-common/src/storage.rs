//! Backend-agnostic KV traits (`KvRead`, `KvWrite`), [`KvError`], [`prefix_end`], and in-memory
//! [`MemKv`] shared by `L1` siblings (`zenon-abi`, `zenon-store`) without an `L1 -> L1` DAG edge.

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
}

/// Returns the smallest byte string strictly greater than every key starting with `prefix`,
/// or `None` (unbounded upper end) if `prefix` is empty or consists solely of `0xFF` bytes.
pub fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let last = prefix.iter().rposition(|&b| b != 0xFF)?;
    let mut end = prefix[..=last].to_vec();
    end[last] += 1;
    Some(end)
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
}
