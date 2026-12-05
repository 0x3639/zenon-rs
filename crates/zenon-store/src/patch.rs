//! Byte-exact `goleveldb.Batch.Dump()` patch codec and zero-alloc streaming `ChangesHash`.
//!
//! Record wire format (`PORTING.md` §2.2), concatenated in insertion order (duplicates kept):
//! - `Put(k, v)`:  `[0x01] || uvarint(|k|) || k || uvarint(|v|) || v`
//! - `Delete(k)`:  `[0x00] || uvarint(|k|) || k`
//!
//! An empty patch dumps to `[]` and hashes to `SHA3-256("")`.

use zenon_common::crypto::Sha3Stream;
use zenon_common::types::Hash;

use crate::error::StoreError;

/// `goleveldb` `keyTypeDel`.
pub const TAG_DELETE: u8 = 0x00;
/// `goleveldb` `keyTypeVal`.
pub const TAG_PUT: u8 = 0x01;

const MAX_UVARINT_LEN: usize = 10;

/// Encodes `x` as a Go `binary.PutUvarint` LEB128 varint into a stack buffer.
#[inline]
fn uvarint(mut x: u64) -> ([u8; MAX_UVARINT_LEN], usize) {
    let mut buf = [0u8; MAX_UVARINT_LEN];
    let mut i = 0;
    while x >= 0x80 {
        buf[i] = (x as u8) | 0x80;
        x >>= 7;
        i += 1;
    }
    buf[i] = x as u8;
    (buf, i + 1)
}

/// Decodes a Go `binary.Uvarint` (rejecting truncation and > 64-bit overflow).
fn read_uvarint(buf: &[u8]) -> Result<(u64, usize), StoreError> {
    let mut x = 0u64;
    let mut shift = 0u32;
    for (i, &b) in buf.iter().enumerate().take(MAX_UVARINT_LEN) {
        if b < 0x80 {
            if i == MAX_UVARINT_LEN - 1 && b > 1 {
                return Err(StoreError::corrupt("patch: uvarint overflows u64"));
            }
            return Ok((x | (u64::from(b) << shift), i + 1));
        }
        x |= u64::from(b & 0x7f) << shift;
        shift += 7;
    }
    Err(StoreError::corrupt(if buf.len() < MAX_UVARINT_LEN {
        "patch: truncated uvarint"
    } else {
        "patch: uvarint overflows u64"
    }))
}

/// Appends one `Batch.Dump()` record for `key` (`val = None` encodes a delete) to `buf`.
#[inline]
pub fn append_entry_to_buf(buf: &mut Vec<u8>, key: &[u8], val: Option<&[u8]>) {
    let (kl, kn) = uvarint(key.len() as u64);
    buf.push(if val.is_some() { TAG_PUT } else { TAG_DELETE });
    buf.extend_from_slice(&kl[..kn]);
    buf.extend_from_slice(key);
    if let Some(v) = val {
        let (vl, vn) = uvarint(v.len() as u64);
        buf.extend_from_slice(&vl[..vn]);
        buf.extend_from_slice(v);
    }
}

/// Exact encoded size of one record (for buffer pre-sizing).
#[inline]
pub fn entry_encoded_len(key: &[u8], val: Option<&[u8]>) -> usize {
    1 + uvarint(key.len() as u64).1
        + key.len()
        + val.map_or(0, |v| uvarint(v.len() as u64).1 + v.len())
}

/// Streams `Batch.Dump()` records straight into SHA3-256 with zero heap allocations.
#[derive(Clone, Default)]
pub struct PatchHasher(Sha3Stream);

impl PatchHasher {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn push(&mut self, key: &[u8], val: Option<&[u8]>) {
        let (kl, kn) = uvarint(key.len() as u64);
        self.0
            .update(&[if val.is_some() { TAG_PUT } else { TAG_DELETE }]);
        self.0.update(&kl[..kn]);
        self.0.update(key);
        if let Some(v) = val {
            let (vl, vn) = uvarint(v.len() as u64);
            self.0.update(&vl[..vn]);
            self.0.update(v);
        }
    }

    pub fn finish(self) -> Hash {
        self.0.finalize_hash()
    }
}

/// SHA3-256 of the `Batch.Dump()` encoding of `entries`, without materializing the dump.
pub fn stream_patch_hash<'a>(
    entries: impl IntoIterator<Item = (&'a [u8], Option<&'a [u8]>)>,
) -> Hash {
    let mut h = PatchHasher::new();
    for (k, v) in entries {
        h.push(k, v);
    }
    h.finish()
}

/// Ordered list of puts/deletes stored directly in its canonical `Batch.Dump()` encoding.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Patch {
    buf: Vec<u8>,
    len: usize,
}

impl std::fmt::Debug for Patch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Patch")
            .field("len", &self.len)
            .field("bytes", &self.buf.len())
            .finish()
    }
}

impl Patch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-allocates `bytes` of dump capacity.
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            buf: Vec::with_capacity(bytes),
            len: 0,
        }
    }

    pub fn put(&mut self, key: &[u8], val: &[u8]) {
        append_entry_to_buf(&mut self.buf, key, Some(val));
        self.len += 1;
    }

    pub fn delete(&mut self, key: &[u8]) {
        append_entry_to_buf(&mut self.buf, key, None);
        self.len += 1;
    }

    /// Number of records (including duplicates).
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Size of [`Patch::dump`] in bytes.
    pub fn encoded_len(&self) -> usize {
        self.buf.len()
    }

    /// Records in insertion order; `None` value = delete.
    pub fn iter(&self) -> PatchIter<'_> {
        PatchIter { rest: &self.buf }
    }

    /// Borrowed canonical dump bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// `goleveldb.Batch.Dump()` bytes.
    pub fn dump(&self) -> Vec<u8> {
        self.buf.clone()
    }

    /// Appends the dump bytes to `out` (pooled-buffer reuse).
    pub fn dump_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.buf);
    }

    /// `SHA3-256(dump())` (`ChangesHash` / `PatchHash`).
    pub fn hash(&self) -> Hash {
        let mut s = Sha3Stream::new();
        s.update(&self.buf);
        s.finalize_hash()
    }

    /// Strictly parses a dump (never panics; rejects bad tags, truncation, varint overflow).
    pub fn from_dump(data: &[u8]) -> Result<Self, StoreError> {
        let mut rest = data;
        let mut len = 0usize;
        while !rest.is_empty() {
            let (_, _, used) = parse_record(rest)?;
            rest = &rest[used..];
            len += 1;
        }
        Ok(Self {
            buf: data.to_vec(),
            len,
        })
    }

    /// Takes the canonical dump bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// One parsed record: `(key, value, bytes_consumed)` (`None` value = delete).
type ParsedRecord<'a> = (&'a [u8], Option<&'a [u8]>, usize);

/// Parses one record.
fn parse_record(buf: &[u8]) -> Result<ParsedRecord<'_>, StoreError> {
    let tag = buf[0];
    if tag != TAG_PUT && tag != TAG_DELETE {
        return Err(StoreError::corrupt(format!(
            "patch: invalid record tag {tag:#04x}"
        )));
    }
    let mut pos = 1;
    let take = |pos: &mut usize| -> Result<&[u8], StoreError> {
        let (n, used) = read_uvarint(&buf[*pos..])?;
        *pos += used;
        let n = usize::try_from(n)
            .ok()
            .filter(|&n| n <= buf.len() - *pos)
            .ok_or_else(|| StoreError::corrupt("patch: record length exceeds input"))?;
        let s = &buf[*pos..*pos + n];
        *pos += n;
        Ok(s)
    };
    let key = take(&mut pos)?;
    let val = if tag == TAG_PUT {
        Some(take(&mut pos)?)
    } else {
        None
    };
    Ok((key, val, pos))
}

/// Iterator over a validated [`Patch`].
pub struct PatchIter<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for PatchIter<'a> {
    type Item = (&'a [u8], Option<&'a [u8]>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let (k, v, used) = parse_record(self.rest).expect("Patch buffer is always canonical");
        self.rest = &self.rest[used..];
        Some((k, v))
    }
}

impl<'a> IntoIterator for &'a Patch {
    type Item = (&'a [u8], Option<&'a [u8]>);
    type IntoIter = PatchIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Returns a new [`Patch`] dropping every record whose key is present in `keys` while preserving
/// exact insertion order for all remaining puts and deletes (1:1 port of Go `db.RemoveKeys`, used
/// by `chain/momentum_pool.go`).
#[must_use]
pub fn remove_keys(patch: &Patch, keys: &[&[u8]]) -> Patch {
    let skip: std::collections::HashSet<&[u8]> = keys.iter().copied().collect();
    let mut out = Patch::with_capacity(patch.encoded_len());
    for (k, opt_v) in patch.iter() {
        if skip.contains(k) {
            continue;
        }
        match opt_v {
            Some(v) => out.put(k, v),
            None => out.delete(k),
        }
    }
    out
}

/// Returns a new [`Patch`] prepending `prefix` to every `Put` value while leaving `Delete`
/// records unchanged in insertion order (1:1 port of Go `db.PrefixPatchValues`).
#[must_use]
pub fn prefix_patch_values(patch: &Patch, prefix: &[u8]) -> Patch {
    let mut out = Patch::with_capacity(patch.encoded_len());
    let mut buf = Vec::new();
    for (k, opt_v) in patch.iter() {
        match opt_v {
            Some(v) => {
                buf.clear();
                buf.extend_from_slice(prefix);
                buf.extend_from_slice(v);
                out.put(k, &buf);
            }
            None => out.delete(k),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use zenon_common::crypto::sha3_256;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    use super::*;

    #[test]
    fn empty_patch_and_golden_bytes() {
        let p = Patch::new();
        assert!(p.dump().is_empty());
        assert_eq!(p.hash(), Hash(sha3_256(b"")));
        assert_eq!(stream_patch_hash([]), Hash(sha3_256(b"")));

        let mut p = Patch::new();
        p.put(b"k", b"vv");
        p.delete(b"k");
        p.put(b"k", b"");
        assert_eq!(
            p.dump(),
            [1, 1, b'k', 2, b'v', b'v', 0, 1, b'k', 1, 1, b'k', 0]
        );
        assert_eq!(p.len(), 3);
        let big = vec![7u8; 300];
        let mut q = Patch::new();
        q.put(&big, &[]);
        assert_eq!(&q.dump()[..4], &[1, 0xac, 0x02, 7]);
        assert_eq!(q.encoded_len(), entry_encoded_len(&big, Some(&[])));
    }

    #[test]
    fn remove_keys_and_prefix_patch_values_preserve_order_and_deletes() {
        let mut p = Patch::new();
        p.put(b"a", b"1");
        p.delete(b"b");
        p.put(b"c", b"");
        p.put(b"a", b"2");
        p.delete(b"c");

        let filtered = remove_keys(&p, &[b"b", b"c"]);
        let ops: Vec<(&[u8], Option<&[u8]>)> = filtered.iter().collect();
        assert_eq!(
            ops,
            vec![(b"a".as_slice(), Some(b"1".as_slice())), (b"a", Some(b"2"))]
        );

        let prefixed = prefix_patch_values(&p, &[0x00]);
        let pops: Vec<(&[u8], Option<&[u8]>)> = prefixed.iter().collect();
        assert_eq!(
            pops,
            vec![
                (b"a".as_slice(), Some(&[0x00, b'1'][..])),
                (b"b", None),
                (b"c", Some(&[0x00][..])),
                (b"a", Some(&[0x00, b'2'][..])),
                (b"c", None),
            ]
        );
    }

    #[test]
    fn from_dump_rejects_corruption_without_panicking() {
        for bad in [
            &[2u8, 0][..],
            &[1, 1],
            &[1, 2, b'k'],
            &[0, 0x80],
            &[1, 0, 5, 1],
            &[
                0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02,
            ],
        ] {
            assert!(
                matches!(Patch::from_dump(bad), Err(StoreError::Corrupt(_))),
                "{bad:?}"
            );
        }
        assert_eq!(
            read_uvarint(&[0xff; 9].iter().chain(&[1]).copied().collect::<Vec<_>>())
                .unwrap()
                .0,
            u64::MAX
        );
    }

    #[test]
    fn prop_patch_dump_roundtrip_and_streaming_hash() {
        check_prop("prop_patch_dump_roundtrip_and_streaming_hash", |g| {
            let ops = g.vec_of(0..=12, |g| {
                let k = g.bytes(0..=40);
                let v = if g.bool() {
                    Some(g.bytes(0..=200))
                } else {
                    None
                };
                (k, v)
            });
            let mut p = Patch::new();
            let mut manual = Vec::new();
            for (k, v) in &ops {
                match v {
                    Some(v) => p.put(k, v),
                    None => p.delete(k),
                }
                manual.push(if v.is_some() { TAG_PUT } else { TAG_DELETE });
                let (kl, kn) = uvarint(k.len() as u64);
                manual.extend_from_slice(&kl[..kn]);
                manual.extend_from_slice(k);
                if let Some(v) = v {
                    let (vl, vn) = uvarint(v.len() as u64);
                    manual.extend_from_slice(&vl[..vn]);
                    manual.extend_from_slice(v);
                }
            }
            prop_assert_eq!(p.dump(), manual.clone());
            prop_assert_eq!(
                p.encoded_len(),
                ops.iter()
                    .map(|(k, v)| entry_encoded_len(k, v.as_deref()))
                    .sum::<usize>()
            );
            let parsed = Patch::from_dump(&manual).map_err(|e| e.to_string())?;
            prop_assert_eq!(&parsed, &p);
            let got: Vec<(Vec<u8>, Option<Vec<u8>>)> = parsed
                .iter()
                .map(|(k, v)| (k.to_vec(), v.map(<[u8]>::to_vec)))
                .collect();
            prop_assert_eq!(got, ops.clone());
            let want = Hash(sha3_256(&manual));
            prop_assert_eq!(p.hash(), want);
            prop_assert_eq!(
                stream_patch_hash(ops.iter().map(|(k, v)| (k.as_slice(), v.as_deref()))),
                want
            );
            // Every strict prefix that cuts a record must be rejected, never panic.
            if !manual.is_empty() {
                let cut = g.range_usize(0..=manual.len() - 1);
                let r = Patch::from_dump(&manual[..cut]);
                let boundary = {
                    let mut pos = 0;
                    let mut ok = cut == 0;
                    for (k, v) in &ops {
                        pos += entry_encoded_len(k, v.as_deref());
                        ok |= pos == cut;
                    }
                    ok
                };
                prop_assert!(r.is_ok() == boundary);
            }
            Ok(())
        });
    }
}
