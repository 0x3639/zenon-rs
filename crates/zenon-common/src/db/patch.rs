//! Ordered, replayable `Patch` with byte-for-byte `goleveldb.Batch.Dump()` parity.
//!
//! 1:1 port of Go `common/db/patch.go`.
//!
//! Wire format (`goleveldb/leveldb/batch.go`):
//! - `Put(key, value)`: `[0x01] || uvarint(key.len()) || key || uvarint(value.len()) || value`
//! - `Delete(key)`:     `[0x00] || uvarint(key.len()) || key`
//!
//! where `uvarint` is standard unsigned LEB128 (`encoding/binary.PutUvarint`).

use std::collections::HashSet;

use crate::bytes::join_bytes;
use crate::encoding::hex::encode_hex;
use crate::types::Hash;

use super::interfaces::{Db, DbError, PatchReplayer, RawDb};
use super::keys::EXISTS_BYTE;
use super::leveldb::WriteBatch;

const KEY_TYPE_DEL: u8 = 0x00;
const KEY_TYPE_VAL: u8 = 0x01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PatchEntryIndex {
    key_type: u8,
    key_pos: usize,
    key_len: usize,
    value_pos: usize,
    value_len: usize,
}

/// Ordered, serializable batch of `Put` and `Delete` operations (`db.Patch`).
///
/// Preserves exact insertion order (including duplicate keys if appended twice) and dumps
/// byte-for-byte identically to `github.com/syndtr/goleveldb/leveldb.Batch.Dump()`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    data: Vec<u8>,
    index: Vec<PatchEntryIndex>,
}

impl Patch {
    /// Creates a new, empty `Patch`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Restores a `Patch` from bytes produced by [`Patch::dump`].
    ///
    /// Strictly validates record tags, varints, and slice bounds without panicking on
    /// untrusted/malformed input (`common/db/patch_fuzz_test.go`).
    pub fn from_dump(data: &[u8]) -> Result<Self, DbError> {
        let mut index = Vec::new();
        let mut offset = 0usize;

        while offset < data.len() {
            let key_type = data[offset];
            if key_type != KEY_TYPE_DEL && key_type != KEY_TYPE_VAL {
                return Err(DbError::InvalidPatchDump(format!(
                    "bad record: invalid type {key_type:#x}"
                )));
            }
            offset += 1;

            let (key_len_u64, n) = decode_uvarint(&data[offset..])?;
            offset += n;
            let key_len = usize::try_from(key_len_u64)
                .map_err(|_| DbError::InvalidPatchDump("bad record: key length overflow".into()))?;
            let key_end = offset.checked_add(key_len).ok_or_else(|| {
                DbError::InvalidPatchDump("bad record: key bounds overflow".into())
            })?;
            if key_end > data.len() {
                return Err(DbError::InvalidPatchDump(
                    "bad record: invalid key length".into(),
                ));
            }
            let key_pos = offset;
            offset = key_end;

            let (value_pos, value_len) = if key_type == KEY_TYPE_VAL {
                let (val_len_u64, vn) = decode_uvarint(&data[offset..])?;
                offset += vn;
                let val_len = usize::try_from(val_len_u64).map_err(|_| {
                    DbError::InvalidPatchDump("bad record: value length overflow".into())
                })?;
                let val_end = offset.checked_add(val_len).ok_or_else(|| {
                    DbError::InvalidPatchDump("bad record: value bounds overflow".into())
                })?;
                if val_end > data.len() {
                    return Err(DbError::InvalidPatchDump(
                        "bad record: invalid value length".into(),
                    ));
                }
                let vp = offset;
                offset = val_end;
                (vp, val_len)
            } else {
                (0, 0)
            };

            index.push(PatchEntryIndex {
                key_type,
                key_pos,
                key_len,
                value_pos,
                value_len,
            });
        }

        Ok(Self {
            data: data.to_vec(),
            index,
        })
    }

    /// Appends a `Put(key, value)` operation to this patch.
    pub fn put(&mut self, key: &[u8], value: &[u8]) {
        self.data.push(KEY_TYPE_VAL);
        encode_uvarint(key.len() as u64, &mut self.data);
        let key_pos = self.data.len();
        self.data.extend_from_slice(key);
        encode_uvarint(value.len() as u64, &mut self.data);
        let value_pos = self.data.len();
        self.data.extend_from_slice(value);
        self.index.push(PatchEntryIndex {
            key_type: KEY_TYPE_VAL,
            key_pos,
            key_len: key.len(),
            value_pos,
            value_len: value.len(),
        });
    }

    /// Appends a `Delete(key)` operation to this patch.
    pub fn delete(&mut self, key: &[u8]) {
        self.data.push(KEY_TYPE_DEL);
        encode_uvarint(key.len() as u64, &mut self.data);
        let key_pos = self.data.len();
        self.data.extend_from_slice(key);
        self.index.push(PatchEntryIndex {
            key_type: KEY_TYPE_DEL,
            key_pos,
            key_len: key.len(),
            value_pos: 0,
            value_len: 0,
        });
    }

    /// Replays all recorded operations in insertion order into `replayer`.
    pub fn replay<R: PatchReplayer + ?Sized>(&self, replayer: &mut R) {
        for entry in &self.index {
            let k = &self.data[entry.key_pos..entry.key_pos + entry.key_len];
            match entry.key_type {
                KEY_TYPE_VAL => {
                    let v = &self.data[entry.value_pos..entry.value_pos + entry.value_len];
                    replayer.put(k, v);
                }
                KEY_TYPE_DEL => {
                    replayer.delete(k);
                }
                _ => unreachable!("validated record type"),
            }
        }
    }

    /// Returns the raw `goleveldb.Batch.Dump()` byte representation.
    #[inline]
    pub fn dump(&self) -> &[u8] {
        &self.data
    }

    /// Number of operations recorded in this patch.
    #[inline]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// Returns `true` if no operations are recorded.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Clears all operations from this patch.
    pub fn reset(&mut self) {
        self.data.clear();
        self.index.clear();
    }

    /// Returns the SHA3-256 hash of [`Patch::dump`] (`db.PatchHash`).
    #[inline]
    pub fn hash(&self) -> Hash {
        Hash::new(self.dump())
    }
}

impl PatchReplayer for Patch {
    fn put(&mut self, key: &[u8], value: &[u8]) {
        Patch::put(self, key, value);
    }

    fn delete(&mut self, key: &[u8]) {
        Patch::delete(self, key);
    }
}

fn encode_uvarint(mut x: u64, out: &mut Vec<u8>) {
    while x >= 0x80 {
        out.push((x as u8) | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
}

fn decode_uvarint(buf: &[u8]) -> Result<(u64, usize), DbError> {
    let mut x: u64 = 0;
    let mut s: u32 = 0;
    for (i, &b) in buf.iter().enumerate() {
        if i == 10 {
            return Err(DbError::InvalidPatchDump("uvarint overflow".into()));
        }
        if b < 0x80 {
            if i == 9 && b > 1 {
                return Err(DbError::InvalidPatchDump("uvarint overflow".into()));
            }
            return Ok((x | (u64::from(b) << s), i + 1));
        }
        x |= u64::from(b & 0x7f) << s;
        s += 7;
    }
    Err(DbError::InvalidPatchDump(
        "unexpected EOF in uvarint".into(),
    ))
}

/// Returns the SHA3-256 hash of `patch.dump()`, used for `AccountBlock.ChangesHash`
/// and `Momentum.ChangesHash` (`db.PatchHash`).
#[inline]
pub fn patch_hash(patch: &Patch) -> Hash {
    patch.hash()
}

/// Returns a copy of `patch` with every operation on any key in `keys` omitted (`db.RemoveKeys`).
pub fn remove_keys(patch: &Patch, keys: &[&[u8]]) -> Patch {
    struct KeyFilter<'a> {
        out: Patch,
        skip: HashSet<&'a [u8]>,
    }

    impl PatchReplayer for KeyFilter<'_> {
        fn put(&mut self, key: &[u8], value: &[u8]) {
            if !self.skip.contains(key) {
                self.out.put(key, value);
            }
        }

        fn delete(&mut self, key: &[u8]) {
            if !self.skip.contains(key) {
                self.out.delete(key);
            }
        }
    }

    let mut filter = KeyFilter {
        out: Patch::new(),
        skip: keys.iter().copied().collect(),
    };
    patch.replay(&mut filter);
    filter.out
}

/// Renders `patch` as one hex `"key - value"` (or `"key - DELETE"`) line per operation
/// in insertion order (`db.DebugPatch`).
pub fn debug_patch(patch: &Patch) -> String {
    struct Printer {
        dump: String,
    }
    impl PatchReplayer for Printer {
        fn put(&mut self, key: &[u8], value: &[u8]) {
            self.dump
                .push_str(&format!("{} - {}\n", encode_hex(key), encode_hex(value)));
        }

        fn delete(&mut self, key: &[u8]) {
            self.dump
                .push_str(&format!("{} - DELETE\n", encode_hex(key)));
        }
    }

    let mut printer = Printer {
        dump: String::new(),
    };
    patch.replay(&mut printer);
    printer.dump
}

/// Renders the full visible contents of `db` as one hex `"key - value"` line per pair
/// in ascending key order (`db.DebugDB`).
///
/// # Panics
/// Panics on iteration error, matching Go's `db.DebugDB`.
pub fn debug_db(db: &dyn Db) -> String {
    let mut iter = db.new_iterator(&[]);
    let mut s = String::new();
    while iter.next() {
        let Some(value) = iter.value() else {
            continue;
        };
        let Some(key) = iter.key() else {
            continue;
        };
        s.push_str(&format!("{} - {}\n", encode_hex(key), encode_hex(value)));
    }
    if let Some(err) = iter.error() {
        panic!("debug_db iterator error: {err}");
    }
    iter.release();
    s
}

/// Copies the entire visible contents of `db` into a [`Patch`] of `Put` operations
/// in ascending key order (`db.DumpDB`).
///
/// # Panics
/// Panics on iteration error, matching Go's `db.DumpDB`.
pub fn dump_db(db: &dyn Db) -> Patch {
    let mut p = Patch::new();
    let mut iter = db.new_iterator(&[]);
    while iter.next() {
        if let (Some(key), Some(value)) = (iter.key(), iter.value()) {
            p.put(key, value);
        }
    }
    if let Some(err) = iter.error() {
        panic!("dump_db iterator error: {err}");
    }
    iter.release();
    p
}

/// Returns a new [`Patch`] with every `Put` value prefixed by `prefix`; `Delete` operations
/// are copied unchanged (`db.PrefixPatchValues`).
pub fn prefix_patch_values(patch: &Patch, prefix: &[u8]) -> Patch {
    struct Prefixer<'a> {
        prefix: &'a [u8],
        out: Patch,
    }
    impl PatchReplayer for Prefixer<'_> {
        fn put(&mut self, key: &[u8], value: &[u8]) {
            let prefixed = join_bytes(&[self.prefix, value]);
            self.out.put(key, &prefixed);
        }

        fn delete(&mut self, key: &[u8]) {
            self.out.delete(key);
        }
    }

    let mut p = Prefixer {
        prefix,
        out: Patch::new(),
    };
    patch.replay(&mut p);
    p.out
}

/// Replays `patch` onto `db` in insertion order, stopping at the first error (`db.ApplyPatch`).
pub fn apply_patch(db: &dyn Db, patch: &Patch) -> Result<(), DbError> {
    struct Applier<'a> {
        db: &'a dyn Db,
        err: Option<DbError>,
    }
    impl PatchReplayer for Applier<'_> {
        fn put(&mut self, key: &[u8], value: &[u8]) {
            if self.err.is_some() {
                return;
            }
            if let Err(e) = self.db.put(key, value) {
                self.err = Some(e);
            }
        }

        fn delete(&mut self, key: &[u8]) {
            if self.err.is_some() {
                return;
            }
            if let Err(e) = self.db.delete(key) {
                self.err = Some(e);
            }
        }
    }

    let mut applier = Applier { db, err: None };
    patch.replay(&mut applier);
    match applier.err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Appends a logical `patch` to a raw on-disk [`WriteBatch`] under `prefix` with the
/// matching `EnableDeleteDb` encoding (`full_delete = false` writes empty `[]` tombstones;
/// `full_delete = true` issues physical deletes).
///
/// Mirrors Go's `db.AppendPatchToLevelDBBatch`.
pub fn append_patch_to_batch(
    batch: &mut WriteBatch,
    prefix: &[u8],
    patch: &Patch,
    full_delete: bool,
) {
    struct BatchApplier<'a> {
        batch: &'a mut WriteBatch,
        prefix: &'a [u8],
        full_delete: bool,
    }
    impl PatchReplayer for BatchApplier<'_> {
        fn put(&mut self, key: &[u8], value: &[u8]) {
            self.batch.put(
                join_bytes(&[self.prefix, key]),
                join_bytes(&[EXISTS_BYTE, value]),
            );
        }

        fn delete(&mut self, key: &[u8]) {
            let full_key = join_bytes(&[self.prefix, key]);
            if self.full_delete {
                self.batch.delete(full_key);
            } else {
                self.batch.put(full_key, Vec::new());
            }
        }
    }

    let mut applier = BatchApplier {
        batch,
        prefix,
        full_delete,
    };
    patch.replay(&mut applier);
}

/// Replays `patch` onto a raw backend with first-write-wins semantics (`db.ApplyWithoutOverride`):
/// keys already present in `raw` are untouched; new values are stored with `[0x00] || value`
/// and deletes become explicit `[]` tombstones.
pub(crate) fn apply_without_override(raw: &dyn RawDb, patch: &Patch) -> Result<(), DbError> {
    struct ApplierWO<'a> {
        raw: &'a dyn RawDb,
        err: Option<DbError>,
    }
    impl PatchReplayer for ApplierWO<'_> {
        fn put(&mut self, key: &[u8], value: &[u8]) {
            if self.err.is_some() {
                return;
            }
            match self.raw.has(key) {
                Err(e) => self.err = Some(e),
                Ok(true) => {}
                Ok(false) => {
                    if let Err(e) = self.raw.put(key, &join_bytes(&[EXISTS_BYTE, value])) {
                        self.err = Some(e);
                    }
                }
            }
        }

        fn delete(&mut self, key: &[u8]) {
            if self.err.is_some() {
                return;
            }
            match self.raw.has(key) {
                Err(e) => self.err = Some(e),
                Ok(true) => {}
                Ok(false) => {
                    // Deleted key is stored as empty [] tombstone (same encoding as on-disk frontier).
                    if let Err(e) = self.raw.put(key, &[]) {
                        self.err = Some(e);
                    }
                }
            }
        }
    }

    let mut applier = ApplierWO { raw, err: None };
    patch.replay(&mut applier);
    match applier.err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Computes the inverse of `patch` relative to the current state of `db` (`db.RollbackPatch`).
///
/// For every key touched by `patch`, records the current value in `db` (or `Delete` if
/// absent). Any read error other than [`DbError::NotFound`] aborts and is returned.
pub fn rollback_patch(db: &dyn Db, patch: &Patch) -> Result<Patch, DbError> {
    struct RollbackBuilder<'a> {
        db: &'a dyn Db,
        rb: Patch,
        err: Option<DbError>,
    }

    impl RollbackBuilder<'_> {
        fn record(&mut self, key: &[u8]) {
            if self.err.is_some() {
                return;
            }
            match self.db.get(key) {
                Ok(val) => self.rb.put(key, &val),
                Err(DbError::NotFound) => self.rb.delete(key),
                Err(e) => {
                    self.err = Some(DbError::Other(format!(
                        "can't read {} to build the rollback patch: {e}",
                        encode_hex(key)
                    )));
                }
            }
        }
    }

    impl PatchReplayer for RollbackBuilder<'_> {
        fn put(&mut self, key: &[u8], _value: &[u8]) {
            self.record(key);
        }

        fn delete(&mut self, key: &[u8]) {
            self.record(key);
        }
    }

    let mut builder = RollbackBuilder {
        db,
        rb: Patch::new(),
        err: None,
    };
    patch.replay(&mut builder);
    if let Some(e) = builder.err {
        return Err(e);
    }
    Ok(builder.rb)
}
