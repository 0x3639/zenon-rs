//! `HeightLog`: append-only per-height history (`MomentumProto`, forward `Patch`, `RollbackPatch`).
//!
//! Layout under `<dir>/history/`:
//! - `heights.idx`: dense 16-byte LE entries at `(height - 1) * 16`:
//!   `seg_id: u16 || flags: u16 (bit 0 = present) || offset: u32 || total_len: u32 || crc32c: u32`.
//! - `seg_NNNNNN.dat`: rolling segments of records
//!   `u32 height_lo || u32 mom_len || u32 patch_len || u32 rb_len || mom || patch || rb`,
//!   each protected by a Castagnoli CRC-32C over the whole record.
//!
//! Writes (`append_batch`, `pop_above`, `reconcile_to`) are serialized by an internal writer mutex
//! and take `&self`, so a single `Arc<HeightLog>` is shared by the flusher and lock-free readers.
//! Durability order: segment bytes are `fdatasync`ed before the index entries that reference them.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::error::StoreError;
use crate::snap_file::sync_dir;

pub const IDX_ENTRY_LEN: u64 = 16;
pub const RECORD_HEADER_LEN: usize = 16;
pub const DEFAULT_SEGMENT_MAX_BYTES: u64 = 256 * 1024 * 1024;
const FLAG_PRESENT: u16 = 1;
const IDX_FILE: &str = "heights.idx";

// === CRC-32C (Castagnoli, reflected polynomial 0x82F63B78) ===

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0x82F6_3B78
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// CRC-32C (iSCSI / Castagnoli) of `data`.
pub fn crc32c(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| {
        CRC32C_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8)
    })
}

// === Positional I/O ===

fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let n = std::os::windows::fs::FileExt::seek_read(
                file,
                &mut buf[done..],
                offset + done as u64,
            )?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
        }
        Ok(())
    }
}

fn pwrite(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let n = std::os::windows::fs::FileExt::seek_write(
                file,
                &buf[done..],
                offset + done as u64,
            )?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            done += n;
        }
        Ok(())
    }
}

fn open_rw(path: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(path)
}

// === Records & index entries ===

/// Borrowed record to append for `height`.
#[derive(Clone, Copy, Debug)]
pub struct HeightRecordRef<'a> {
    pub height: u64,
    pub momentum: &'a [u8],
    pub patch: &'a [u8],
    pub rollback: &'a [u8],
}

/// Owned record read back from the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeightRecord {
    pub height: u64,
    pub momentum: Vec<u8>,
    pub patch: Vec<u8>,
    pub rollback: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IdxEntry {
    seg_id: u16,
    flags: u16,
    offset: u32,
    total_len: u32,
    crc32c: u32,
}

impl IdxEntry {
    fn encode(&self) -> [u8; IDX_ENTRY_LEN as usize] {
        let mut b = [0u8; IDX_ENTRY_LEN as usize];
        b[0..2].copy_from_slice(&self.seg_id.to_le_bytes());
        b[2..4].copy_from_slice(&self.flags.to_le_bytes());
        b[4..8].copy_from_slice(&self.offset.to_le_bytes());
        b[8..12].copy_from_slice(&self.total_len.to_le_bytes());
        b[12..16].copy_from_slice(&self.crc32c.to_le_bytes());
        b
    }

    fn decode(b: &[u8; IDX_ENTRY_LEN as usize]) -> Self {
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes"));
        Self {
            seg_id: u16_at(0),
            flags: u16_at(2),
            offset: u32_at(4),
            total_len: u32_at(8),
            crc32c: u32_at(12),
        }
    }

    #[inline]
    fn is_present(&self) -> bool {
        self.flags & FLAG_PRESENT != 0
    }

    fn end(&self) -> u64 {
        u64::from(self.offset) + u64::from(self.total_len)
    }
}

/// Tunables (`segment_max_bytes` is lowered in tests to exercise segment rollover).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeightLogConfig {
    pub segment_max_bytes: u64,
}

impl Default for HeightLogConfig {
    fn default() -> Self {
        Self {
            segment_max_bytes: DEFAULT_SEGMENT_MAX_BYTES,
        }
    }
}

struct Writer {
    active_seg: u16,
    active_len: u64,
    buf: Vec<u8>,
    idx_buf: Vec<u8>,
}

/// Advances `reorg_epoch` to odd on enter and back to even on drop so an I/O error
/// inside `pop_above` can never leave the SeqLock stuck odd.
struct ReorgGuard<'a>(&'a AtomicU64);

impl<'a> ReorgGuard<'a> {
    fn enter(epoch: &'a AtomicU64) -> Self {
        epoch.fetch_add(1, Ordering::AcqRel);
        std::sync::atomic::fence(Ordering::Release);
        Self(epoch)
    }
}

impl Drop for ReorgGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Release);
    }
}

/// Append-only, CRC-protected, segment-rolling per-height history log.
pub struct HeightLog {
    dir: PathBuf,
    cfg: HeightLogConfig,
    idx: File,
    segments: RwLock<Vec<Arc<File>>>,
    tip: AtomicU64,
    /// SeqLock counter: even = quiescent, odd = `pop_above` in progress.
    reorg_epoch: AtomicU64,
    /// B2: Set to `true` on [`Self::close`] (called by `VersionedStore::stop`/`Drop`) to revoke
    /// all live views and prevent stale reads across in-process reopens.
    closed: AtomicBool,
    writer: Mutex<Writer>,
    /// Momentum bytes of height 1, kept after a CRC-verified read together with the
    /// `reorg_epoch` they were read at (see [`Self::read_momentum_at_epoch`]).
    first_momentum: Mutex<Option<(u64, Arc<Vec<u8>>)>>,
    /// Full-record reads, counted for the unit tests only.
    #[cfg(test)]
    record_reads: AtomicU64,
}

fn seg_path(dir: &Path, id: u16) -> PathBuf {
    dir.join(format!("seg_{id:06}.dat"))
}

fn corrupt_at(height: u64, what: &str) -> StoreError {
    StoreError::corrupt(format!("height log: {what} at height {height}"))
}

impl HeightLog {
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        Self::open_with(dir, HeightLogConfig::default())
    }

    /// Opens (creating if needed) `<dir>/history/`.
    ///
    /// Trims ONLY a torn partial (`< 16B`) index tail; all complete index entries and all segment
    /// files are preserved intact until [`Self::reconcile_to`] inspects or truncates them against
    /// the CoW B+Tree's authoritative frontier height.
    pub fn open_with(dir: &Path, cfg: HeightLogConfig) -> Result<Self, StoreError> {
        if cfg.segment_max_bytes == 0 || cfg.segment_max_bytes > u64::from(u32::MAX) {
            return Err(StoreError::InvalidArgument(
                "segment_max_bytes must be in 1..=u32::MAX".into(),
            ));
        }
        let dir = dir.join("history");
        fs::create_dir_all(&dir)?;
        let idx = open_rw(&dir.join(IDX_FILE), true)?;

        let mut seg_count = 0u16;
        while seg_path(&dir, seg_count).exists() {
            seg_count = seg_count
                .checked_add(1)
                .ok_or_else(|| StoreError::corrupt("height log: too many segments"))?;
        }
        if seg_count == 0 {
            File::create(seg_path(&dir, 0))?;
            sync_dir(&dir)?;
            seg_count = 1;
        }
        let mut segments = Vec::with_capacity(seg_count as usize);
        for id in 0..seg_count {
            segments.push(Arc::new(open_rw(&seg_path(&dir, id), false)?));
        }

        let log = Self {
            dir,
            cfg,
            idx,
            segments: RwLock::new(segments),
            tip: AtomicU64::new(0),
            reorg_epoch: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            writer: Mutex::new(Writer {
                active_seg: 0,
                active_len: 0,
                buf: Vec::new(),
                idx_buf: Vec::new(),
            }),
            first_momentum: Mutex::new(None),
            #[cfg(test)]
            record_reads: AtomicU64::new(0),
        };

        // Trim ONLY a partial (< 16B) torn index tail; never silently drop complete entries
        // and never mutate segment files from an unverified index entry (B4).
        let idx_len = log.idx.metadata()?.len();
        let complete = idx_len / IDX_ENTRY_LEN;
        if idx_len % IDX_ENTRY_LEN != 0 {
            log.idx.set_len(complete * IDX_ENTRY_LEN)?;
            log.idx.sync_data()?;
        }
        log.tip.store(complete, Ordering::Release);

        {
            let mut w = log.writer.lock().expect("writer lock");
            // N11: Never trim or delete segment files on `open_with`; leave ALL segment
            // truncation strictly to `reconcile_to(btree_frontier)` once the CoW B+Tree's
            // authoritative frontier height is known.
            log.set_writer_to_last_segment(&mut w)?;
        }
        Ok(log)
    }

    fn set_writer_to_last_segment(&self, w: &mut Writer) -> Result<(), StoreError> {
        let segs = self.segments.read().expect("segments lock");
        let last = (segs.len() - 1) as u16;
        w.active_seg = last;
        w.active_len = segs[last as usize].metadata()?.len();
        Ok(())
    }

    /// Current durable tip (0 = empty).
    pub fn tip_height(&self) -> u64 {
        self.tip.load(Ordering::Acquire)
    }

    /// Monotonic SeqLock epoch (even = quiescent, odd = [`Self::pop_above`] in progress).
    #[inline]
    pub fn reorg_epoch(&self) -> u64 {
        self.reorg_epoch.load(Ordering::Acquire)
    }

    /// Marks this [`HeightLog`] handle closed and advances `reorg_epoch` by `+2` under the writer
    /// lock so any concurrent reader racing `close()` observes `e2 != e1` and returns
    /// [`StoreError::Closed`] (B2: prevents stale or cross-fork reads after in-process reopen).
    ///
    /// Recovers gracefully from a poisoned writer mutex so `Drop` paths can never panic (N23).
    pub(crate) fn close(&self) {
        let _w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        self.closed.store(true, Ordering::Release);
        self.reorg_epoch.fetch_add(2, Ordering::AcqRel);
    }

    /// Returns `true` once [`Self::close`] has been called on this handle.
    #[inline]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn read_entry(&self, height: u64) -> Result<IdxEntry, StoreError> {
        let mut b = [0u8; IDX_ENTRY_LEN as usize];
        pread(&self.idx, &mut b, (height - 1) * IDX_ENTRY_LEN).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                corrupt_at(height, "truncated index entry")
            } else {
                e.into()
            }
        })?;
        let e = IdxEntry::decode(&b);
        if !e.is_present() {
            return Err(corrupt_at(height, "missing index entry"));
        }
        Ok(e)
    }

    fn read_record_unchecked(&self, height: u64) -> Result<HeightRecord, StoreError> {
        #[cfg(test)]
        self.record_reads.fetch_add(1, Ordering::Relaxed);
        let e = self.read_entry(height)?;
        let seg = self
            .segments
            .read()
            .expect("segments lock")
            .get(e.seg_id as usize)
            .cloned()
            .ok_or_else(|| corrupt_at(height, "unknown segment"))?;
        if (e.total_len as usize) < RECORD_HEADER_LEN {
            return Err(corrupt_at(height, "short record"));
        }
        let mut rec = vec![0u8; e.total_len as usize];
        pread(&seg, &mut rec, u64::from(e.offset)).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                corrupt_at(height, "truncated record")
            } else {
                e.into()
            }
        })?;
        if crc32c(&rec) != e.crc32c {
            return Err(corrupt_at(height, "crc32c mismatch"));
        }
        let u32_at =
            |i: usize| u32::from_le_bytes(rec[i..i + 4].try_into().expect("4 bytes")) as usize;
        let (mom_len, patch_len, rb_len) = (u32_at(4), u32_at(8), u32_at(12));
        if u32_at(0) as u32 != height as u32
            || RECORD_HEADER_LEN + mom_len + patch_len + rb_len != rec.len()
        {
            return Err(corrupt_at(height, "inconsistent record header"));
        }
        let mut rest = rec.split_off(RECORD_HEADER_LEN);
        let mut tail = rest.split_off(mom_len);
        let rollback = tail.split_off(patch_len);
        Ok(HeightRecord {
            height,
            momentum: rest,
            patch: tail,
            rollback,
        })
    }

    /// Opens a SeqLock read: fails with [`StoreError::Closed`] once closed, or with
    /// [`StoreError::StaleSnapshot`] while a reorg is in progress or when `expected_epoch` is
    /// set and differs; otherwise returns the epoch the read must still observe at its end.
    fn pin_epoch(&self, expected_epoch: Option<u64>) -> Result<u64, StoreError> {
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        let e1 = self.reorg_epoch.load(Ordering::Acquire);
        if (e1 & 1) == 1 || expected_epoch.is_some_and(|exp| exp != e1) {
            return Err(StoreError::StaleSnapshot);
        }
        Ok(e1)
    }

    /// Reads and CRC-verifies `height` via lock-free SeqLock positional reads.
    ///
    /// Returns [`StoreError::Closed`] if [`Self::close`] has been called, or
    /// [`StoreError::StaleSnapshot`] if a reorg (`pop_above`) is in progress, raced with
    /// the read, or moved `reorg_epoch` away from `expected_epoch`.
    pub fn read_record_at_epoch(
        &self,
        height: u64,
        expected_epoch: Option<u64>,
    ) -> Result<HeightRecord, StoreError> {
        let e1 = self.pin_epoch(expected_epoch)?;
        let res = if height == 0 || height > self.tip_height() {
            Err(StoreError::NotFound)
        } else {
            self.read_record_unchecked(height)
        };
        std::sync::atomic::fence(Ordering::Acquire);
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        let e2 = self.reorg_epoch.load(Ordering::Acquire);
        if e2 != e1 {
            return Err(if self.is_closed() {
                StoreError::Closed
            } else {
                StoreError::StaleSnapshot
            });
        }
        res
    }

    /// Reads the momentum bytes of `height` with the SeqLock checks of
    /// [`Self::read_record_at_epoch`].
    ///
    /// Height 1's record also carries the whole genesis state patch (16 MiB on Alphanet) and is
    /// read by every `GetMomentumBeforeTime` estimate that lands on it (one height per second of
    /// distance), so its momentum bytes are kept after the first CRC-verified read, tagged with the
    /// `reorg_epoch` of that read. Every call still fails with [`StoreError::Closed`] or
    /// [`StoreError::StaleSnapshot`] exactly as an uncached read would, and any `pop_above`,
    /// `reconcile_to` or `close` moves the epoch, so the next call reads the record again.
    pub fn read_momentum_at_epoch(
        &self,
        height: u64,
        expected_epoch: Option<u64>,
    ) -> Result<Vec<u8>, StoreError> {
        if height != 1 {
            return Ok(self.read_record_at_epoch(height, expected_epoch)?.momentum);
        }
        let e1 = self.pin_epoch(expected_epoch)?;
        let cached = self
            .first_momentum
            .lock()
            .expect("first momentum lock")
            .as_ref()
            .filter(|(epoch, _)| *epoch == e1)
            .map(|(_, momentum)| Arc::clone(momentum));
        if let Some(momentum) = cached {
            std::sync::atomic::fence(Ordering::Acquire);
            if self.is_closed() {
                return Err(StoreError::Closed);
            }
            if self.reorg_epoch.load(Ordering::Acquire) != e1 {
                return Err(StoreError::StaleSnapshot);
            }
            return Ok(momentum.as_ref().clone());
        }
        // `Some(e1)`: the record is only cached if no reorg or close overlapped the read.
        let record = self.read_record_at_epoch(1, Some(e1))?;
        *self.first_momentum.lock().expect("first momentum lock") =
            Some((e1, Arc::new(record.momentum.clone())));
        Ok(record.momentum)
    }

    pub fn read_patch_at_epoch(
        &self,
        height: u64,
        expected_epoch: Option<u64>,
    ) -> Result<Vec<u8>, StoreError> {
        Ok(self.read_record_at_epoch(height, expected_epoch)?.patch)
    }

    pub fn read_rollback_at_epoch(
        &self,
        height: u64,
        expected_epoch: Option<u64>,
    ) -> Result<Vec<u8>, StoreError> {
        Ok(self.read_record_at_epoch(height, expected_epoch)?.rollback)
    }

    /// Reads and CRC-verifies the full record of `height` (lock-free positional reads).
    pub fn read_record(&self, height: u64) -> Result<HeightRecord, StoreError> {
        self.read_record_at_epoch(height, None)
    }

    pub fn read_momentum(&self, height: u64) -> Result<Vec<u8>, StoreError> {
        self.read_momentum_at_epoch(height, None)
    }

    pub fn read_patch(&self, height: u64) -> Result<Vec<u8>, StoreError> {
        self.read_patch_at_epoch(height, None)
    }

    pub fn read_rollback(&self, height: u64) -> Result<Vec<u8>, StoreError> {
        self.read_rollback_at_epoch(height, None)
    }

    /// Appends a contiguous batch starting at `tip + 1`, then `fdatasync`s data before index.
    pub fn append_batch(&self, records: &[HeightRecordRef<'_>]) -> Result<(), StoreError> {
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        if records.is_empty() {
            return Ok(());
        }
        let mut w = self.writer.lock().expect("writer lock");
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        let tip = self.tip_height();
        for (i, r) in records.iter().enumerate() {
            if r.height != tip + 1 + i as u64 {
                return Err(StoreError::InvalidArgument(format!(
                    "height log: expected height {}, got {}",
                    tip + 1 + i as u64,
                    r.height
                )));
            }
        }
        let res = self.append_locked(&mut w, tip, records);
        if res.is_err() {
            // Roll the writer cursor (and any half-written segment bytes) back to the durable tip.
            let _ = self.truncate_to(&mut w, tip);
        }
        res
    }

    fn append_locked(
        &self,
        w: &mut Writer,
        tip: u64,
        records: &[HeightRecordRef<'_>],
    ) -> Result<(), StoreError> {
        let max = self.cfg.segment_max_bytes;
        let mut touched = vec![w.active_seg];
        let mut new_segment = false;
        let mut chunk_start = w.active_len;
        w.buf.clear();
        w.idx_buf.clear();
        for r in records {
            let total = RECORD_HEADER_LEN + r.momentum.len() + r.patch.len() + r.rollback.len();
            let total32 = u32::try_from(total).map_err(|_| {
                StoreError::InvalidArgument("height log: record exceeds 4 GiB".into())
            })?;
            if w.active_len > 0 && w.active_len + total as u64 > max {
                self.flush_chunk(w, chunk_start)?;
                let next = w
                    .active_seg
                    .checked_add(1)
                    .ok_or_else(|| StoreError::corrupt("height log: segment id overflow"))?;
                let file = open_rw(&seg_path(&self.dir, next), true)?;
                file.set_len(0)?;
                self.segments
                    .write()
                    .expect("segments lock")
                    .push(Arc::new(file));
                w.active_seg = next;
                w.active_len = 0;
                chunk_start = 0;
                touched.push(next);
                new_segment = true;
            }
            if w.active_len + total as u64 > u64::from(u32::MAX) {
                return Err(StoreError::InvalidArgument(
                    "height log: segment offset exceeds u32".into(),
                ));
            }
            let start = w.buf.len();
            for len in [
                r.height as u32,
                r.momentum.len() as u32,
                r.patch.len() as u32,
                r.rollback.len() as u32,
            ] {
                w.buf.extend_from_slice(&len.to_le_bytes());
            }
            w.buf.extend_from_slice(r.momentum);
            w.buf.extend_from_slice(r.patch);
            w.buf.extend_from_slice(r.rollback);
            let entry = IdxEntry {
                seg_id: w.active_seg,
                flags: FLAG_PRESENT,
                offset: w.active_len as u32,
                total_len: total32,
                crc32c: crc32c(&w.buf[start..]),
            };
            w.idx_buf.extend_from_slice(&entry.encode());
            w.active_len += total as u64;
        }
        self.flush_chunk(w, chunk_start)?;
        {
            let segs = self.segments.read().expect("segments lock");
            for id in touched {
                segs[id as usize].sync_data()?;
            }
        }
        if new_segment {
            sync_dir(&self.dir)?;
        }
        pwrite(&self.idx, &w.idx_buf, tip * IDX_ENTRY_LEN)?;
        self.idx.sync_data()?;
        self.tip
            .store(tip + records.len() as u64, Ordering::Release);
        Ok(())
    }

    /// Writes the pending record bytes of the active segment at `chunk_start`.
    fn flush_chunk(&self, w: &mut Writer, chunk_start: u64) -> Result<(), StoreError> {
        if !w.buf.is_empty() {
            let seg =
                Arc::clone(&self.segments.read().expect("segments lock")[w.active_seg as usize]);
            pwrite(&seg, &w.buf, chunk_start)?;
            w.buf.clear();
        }
        Ok(())
    }

    /// Drops every height above `target_height` (no-op when `target_height >= tip`).
    ///
    /// Wraps truncation in the `reorg_epoch` SeqLock (odd before mutating `tip`/files, even
    /// after `sync_data` completes) so concurrent readers receive [`StoreError::StaleSnapshot`]
    /// rather than spurious corruption or cross-fork data.
    pub fn pop_above(&self, target_height: u64) -> Result<(), StoreError> {
        let mut w = self.writer.lock().expect("writer lock");
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        if target_height >= self.tip_height() {
            return Ok(());
        }
        let _reorg = ReorgGuard::enter(&self.reorg_epoch);
        self.tip.store(target_height, Ordering::Release);
        self.truncate_to(&mut w, target_height)
    }

    /// Aligns the log with the B+Tree frontier after a crash:
    /// - For `btree_frontier_height > 0`: verifies `tip >= frontier` AND full CRC-32C integrity
    ///   of `btree_frontier_height` BEFORE mutating any index or segment file; only then trims
    ///   any uncommitted tail `> btree_frontier_height` (or unindexed segment bytes past tip).
    /// - For `btree_frontier_height == 0`: drops any uncommitted tail and stale segments.
    pub fn reconcile_to(&self, btree_frontier_height: u64) -> Result<(), StoreError> {
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        let tip = self.tip_height();
        if tip < btree_frontier_height {
            return Err(StoreError::corrupt(format!(
                "height log tip {tip} is behind the B+Tree frontier {btree_frontier_height}"
            )));
        }
        if btree_frontier_height == 0 {
            if tip > 0 {
                self.pop_above(0)?;
            } else {
                let mut w = self.writer.lock().expect("writer lock");
                self.trim_segment_tail(&mut w, 0, 0)?;
            }
            return Ok(());
        }
        // B4: CRC-verify the frontier record BEFORE truncating anything so a rotted frontier
        // entry never destroys committed segment files.
        self.read_record(btree_frontier_height)?;
        if tip > btree_frontier_height {
            self.pop_above(btree_frontier_height)?;
        } else {
            let mut w = self.writer.lock().expect("writer lock");
            let e = self.read_entry(btree_frontier_height)?;
            self.trim_segment_tail(&mut w, e.seg_id, e.end())?;
        }
        Ok(())
    }

    /// Truncates index and segments to exactly the records of heights `1..=height`.
    fn truncate_to(&self, w: &mut Writer, height: u64) -> Result<(), StoreError> {
        let (seg_id, seg_len) = if height == 0 {
            (0, 0)
        } else {
            let e = self.read_entry(height)?;
            (e.seg_id, e.end())
        };
        {
            let segs = self.segments.read().expect("segments lock");
            let Some(active) = segs.get(seg_id as usize) else {
                return Err(corrupt_at(height, "unknown segment"));
            };
            let current_len = active.metadata()?.len();
            if current_len < seg_len {
                return Err(corrupt_at(height, "truncated segment"));
            }
        }
        self.idx.set_len(height * IDX_ENTRY_LEN)?;
        self.idx.sync_data()?;
        self.trim_segment_tail(w, seg_id, seg_len)
    }

    /// Truncates `seg_id` down to `seg_len`, removes any segments after `seg_id`, and updates `w`.
    ///
    /// Returns [`StoreError::Corrupt`] if `seg_id` is shorter than `seg_len` — NEVER extends a
    /// short segment with zero bytes (B4).
    fn trim_segment_tail(
        &self,
        w: &mut Writer,
        seg_id: u16,
        seg_len: u64,
    ) -> Result<(), StoreError> {
        let removed = {
            let mut segs = self.segments.write().expect("segments lock");
            let active = segs.get(seg_id as usize).ok_or_else(|| {
                StoreError::corrupt(format!("height log: unknown segment {seg_id}"))
            })?;
            let current_len = active.metadata()?.len();
            if current_len < seg_len {
                return Err(StoreError::corrupt(format!(
                    "height log: segment {seg_id} truncated ({current_len} < expected {seg_len})"
                )));
            }
            if current_len > seg_len {
                active.set_len(seg_len)?;
                active.sync_data()?;
            }
            let extra = segs.len() - (seg_id as usize + 1);
            segs.truncate(seg_id as usize + 1);
            extra
        };
        for i in 0..removed {
            fs::remove_file(seg_path(&self.dir, seg_id + 1 + i as u16))?;
        }
        if removed > 0 {
            sync_dir(&self.dir)?;
        }
        w.active_seg = seg_id;
        w.active_len = seg_len;
        Ok(())
    }

    /// Number of segment files currently backing the log.
    pub fn segment_count(&self) -> usize {
        self.segments.read().expect("segments lock").len()
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::fs_lock::ScratchDir;
    use zenon_testkit::{check_prop_with, prop_assert, prop_assert_eq, PropConfig};

    use super::*;

    fn rec(h: u64, salt: u8) -> HeightRecord {
        let n = (h as usize * 7 + salt as usize) % 50;
        HeightRecord {
            height: h,
            momentum: vec![salt; n],
            patch: (0..n as u8).collect(),
            rollback: vec![h as u8; n / 2],
        }
    }

    fn append(log: &HeightLog, recs: &[HeightRecord]) -> Result<(), StoreError> {
        let refs: Vec<_> = recs
            .iter()
            .map(|r| HeightRecordRef {
                height: r.height,
                momentum: &r.momentum,
                patch: &r.patch,
                rollback: &r.rollback,
            })
            .collect();
        log.append_batch(&refs)
    }

    #[test]
    fn crc32c_known_vectors() {
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(&[0u8; 32]), 0x8A91_36AA);
    }

    #[test]
    fn rollover_reopen_bitflip_pop_and_reconcile() {
        let dir = ScratchDir::new("zenon_store_hlog").unwrap();
        let cfg = HeightLogConfig {
            segment_max_bytes: 128,
        };
        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        let recs: Vec<_> = (1..=20).map(|h| rec(h, 3)).collect();
        append(&log, &recs[..5]).unwrap();
        append(&log, &recs[5..]).unwrap();
        assert!(
            log.segment_count() > 3,
            "rollover must create several segments"
        );
        assert!(matches!(
            append(&log, &[rec(22, 0)]),
            Err(StoreError::InvalidArgument(_))
        ));
        assert!(matches!(log.read_record(0), Err(StoreError::NotFound)));
        assert!(matches!(log.read_record(21), Err(StoreError::NotFound)));
        drop(log);

        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        assert_eq!(log.tip_height(), 20);
        for r in &recs {
            assert_eq!(&log.read_record(r.height).unwrap(), r);
            assert_eq!(log.read_rollback(r.height).unwrap(), r.rollback);
        }

        // Bit-flip in the segment holding height 7 is detected.
        let e = log.read_entry(7).unwrap();
        let path = seg_path(&log.dir, e.seg_id);
        let mut bytes = fs::read(&path).unwrap();
        bytes[e.offset as usize + RECORD_HEADER_LEN] ^= 0x40;
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(log.read_momentum(7), Err(StoreError::Corrupt(_))));
        bytes[e.offset as usize + RECORD_HEADER_LEN] ^= 0x40;
        fs::write(&path, &bytes).unwrap();

        log.pop_above(9).unwrap();
        assert_eq!(log.tip_height(), 9);
        assert!(matches!(log.read_record(10), Err(StoreError::NotFound)));
        let seg_after_pop = log.segment_count();
        assert!(!seg_path(&log.dir, seg_after_pop as u16).exists());
        let new: Vec<_> = (10..=12).map(|h| rec(h, 9)).collect();
        append(&log, &new).unwrap();
        assert_eq!(log.read_record(11).unwrap(), new[1]);

        assert!(matches!(log.reconcile_to(13), Err(StoreError::Corrupt(_))));
        log.reconcile_to(10).unwrap();
        assert_eq!(log.tip_height(), 10);
        log.pop_above(0).unwrap();
        assert_eq!((log.tip_height(), log.segment_count()), (0, 1));
        drop(log);
        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        assert_eq!(log.tip_height(), 0);
        append(&log, &[rec(1, 1)]).unwrap();
        assert_eq!(log.read_record(1).unwrap(), rec(1, 1));
    }

    #[test]
    fn torn_index_tail_reconcile_and_committed_bit_rot_preserved() {
        let dir = ScratchDir::new("zenon_store_hlog_torn").unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        let recs: Vec<_> = (1..=4).map(|h| rec(h, 5)).collect();
        append(&log, &recs).unwrap();
        let hist = log.dir.clone();
        let h4_end = log.read_entry(4).unwrap().end();
        drop(log);

        // 1) Partial (< 16B) torn index tail trimmed on open_with; unindexed segment garbage
        //    left untouched on open_with (N11) and trimmed strictly by reconcile_to(4).
        let mut idx = fs::OpenOptions::new()
            .append(true)
            .open(hist.join(IDX_FILE))
            .unwrap();
        io::Write::write_all(&mut idx, &[1, 2, 3, 4, 5, 6, 7]).unwrap();
        let mut seg = fs::OpenOptions::new()
            .append(true)
            .open(seg_path(&hist, 0))
            .unwrap();
        io::Write::write_all(&mut seg, b"garbage").unwrap();
        drop((idx, seg));

        let log = HeightLog::open(dir.path()).unwrap();
        assert_eq!(log.tip_height(), 4);
        assert_eq!(
            fs::metadata(hist.join(IDX_FILE)).unwrap().len(),
            4 * IDX_ENTRY_LEN
        );
        assert_eq!(
            fs::metadata(seg_path(&hist, 0)).unwrap().len(),
            h4_end + 7,
            "open_with must leave segments untouched until reconcile_to"
        );
        log.reconcile_to(4).unwrap();
        assert_eq!(fs::metadata(seg_path(&hist, 0)).unwrap().len(), h4_end);
        drop(log);

        // 2) Complete-but-CRC-bad uncommitted entry at height 5 (> btree_frontier = 4):
        //    NOT silently truncated by open_with; cleaned up by reconcile_to(4).
        let mut idx2 = fs::read(hist.join(IDX_FILE)).unwrap();
        let mut bogus = IdxEntry::decode(&idx2[48..64].try_into().unwrap());
        bogus.offset = bogus.end() as u32;
        bogus.crc32c ^= 1;
        idx2.extend_from_slice(&bogus.encode());
        fs::write(hist.join(IDX_FILE), &idx2).unwrap();

        let log = HeightLog::open(dir.path()).unwrap();
        assert_eq!(
            log.tip_height(),
            5,
            "open_with must not silently drop complete entries"
        );
        assert!(matches!(log.read_record(5), Err(StoreError::Corrupt(_))));
        log.reconcile_to(4).unwrap();
        assert_eq!(log.tip_height(), 4);
        assert_eq!(
            fs::metadata(hist.join(IDX_FILE)).unwrap().len(),
            4 * IDX_ENTRY_LEN
        );
        assert_eq!(fs::metadata(seg_path(&hist, 0)).unwrap().len(), h4_end);
        assert_eq!(log.read_record(4).unwrap(), recs[3]);
        drop(log);

        // 3) Committed bit rot at tip height 4 (== btree_frontier = 4): preserved on open_with
        //    and explicitly reported as Corrupt by both read_record(4) and reconcile_to(4).
        let mut seg_bytes = fs::read(seg_path(&hist, 0)).unwrap();
        let last_idx = seg_bytes.len() - 1;
        seg_bytes[last_idx] ^= 0x80;
        fs::write(seg_path(&hist, 0), &seg_bytes).unwrap();

        let log = HeightLog::open(dir.path()).unwrap();
        assert_eq!(
            log.tip_height(),
            4,
            "committed bit rot must not be silently truncated"
        );
        assert!(matches!(log.read_record(4), Err(StoreError::Corrupt(_))));
        assert!(matches!(log.reconcile_to(4), Err(StoreError::Corrupt(_))));
        assert_eq!(log.tip_height(), 4);
        drop(log);

        // Restore byte, reopen, reconcile, and confirm append resumes cleanly at height 5.
        seg_bytes[last_idx] ^= 0x80;
        fs::write(seg_path(&hist, 0), &seg_bytes).unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        log.reconcile_to(4).unwrap();
        append(&log, &[rec(5, 1)]).unwrap();
        assert_eq!(log.read_record(5).unwrap(), rec(5, 1));
    }

    /// Phase 8 Gate 5 / Tier 3 regression (`RS-27`): a cold `znnd` sync stalled 22 s at Alphanet
    /// height 27,070 re-reading the 16 MiB genesis record for every `GetMomentumBeforeTime`
    /// estimate. Height 1's momentum is read once per `reorg_epoch`; stale pins, reorgs that
    /// replace height 1 and `close` behave exactly as for an uncached read.
    #[test]
    fn first_momentum_is_read_once_per_reorg_epoch() {
        let dir = ScratchDir::new("zenon_store_hlog_first").unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        let mut genesis = rec(1, 3);
        genesis.patch = vec![0x5a; 1 << 20];
        let fork_a = [genesis.clone(), rec(2, 3), rec(3, 3)];
        append(&log, &fork_a).unwrap();
        let reads = |log: &HeightLog| log.record_reads.load(Ordering::Relaxed);

        let epoch_a = log.reorg_epoch();
        for _ in 0..100 {
            assert_eq!(log.read_momentum(1).unwrap(), genesis.momentum);
            assert_eq!(
                log.read_momentum_at_epoch(1, Some(epoch_a)).unwrap(),
                genesis.momentum
            );
        }
        assert_eq!(reads(&log), 1, "height 1 must be read once per epoch");
        // Other heights and the full record are never served from the cache.
        assert_eq!(log.read_momentum(2).unwrap(), fork_a[1].momentum);
        assert_eq!(log.read_record(1).unwrap(), genesis);
        assert_eq!(reads(&log), 3);

        // A reorg above height 1 moves the epoch: stale pins fail closed even though the bytes
        // are cached, and the next read goes back to the record.
        log.pop_above(1).unwrap();
        let epoch_b = log.reorg_epoch();
        assert_ne!(epoch_b, epoch_a);
        assert!(matches!(
            log.read_momentum_at_epoch(1, Some(epoch_a)),
            Err(StoreError::StaleSnapshot)
        ));
        assert_eq!(
            log.read_momentum_at_epoch(1, Some(epoch_b)).unwrap(),
            genesis.momentum
        );
        assert_eq!(reads(&log), 4);

        // A reorg that replaces height 1 itself never serves the old bytes.
        log.pop_above(0).unwrap();
        assert!(matches!(log.read_momentum(1), Err(StoreError::NotFound)));
        let other = rec(1, 9);
        assert_ne!(other.momentum, genesis.momentum);
        append(&log, std::slice::from_ref(&other)).unwrap();
        assert_eq!(log.read_momentum(1).unwrap(), other.momentum);
        assert_eq!(log.read_momentum(1).unwrap(), other.momentum);
        assert_eq!(reads(&log), 5);

        log.close();
        assert!(matches!(log.read_momentum(1), Err(StoreError::Closed)));
    }

    #[test]
    fn reorg_epoch_pins_prevent_cross_fork_bleed() {
        let dir = ScratchDir::new("zenon_store_hlog_epoch").unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        assert_eq!(log.reorg_epoch(), 0);
        let fork_a: Vec<_> = (1..=4).map(|h| rec(h, 11)).collect();
        append(&log, &fork_a).unwrap();
        let epoch_a = log.reorg_epoch();
        assert_eq!(epoch_a, 0);
        assert_eq!(
            log.read_momentum_at_epoch(4, Some(epoch_a)).unwrap(),
            fork_a[3].momentum
        );
        assert_eq!(
            log.read_patch_at_epoch(4, Some(epoch_a)).unwrap(),
            fork_a[3].patch
        );
        assert_eq!(
            log.read_rollback_at_epoch(4, Some(epoch_a)).unwrap(),
            fork_a[3].rollback
        );

        // No-op pop_above does not bump epoch.
        log.pop_above(4).unwrap();
        assert_eq!(log.reorg_epoch(), epoch_a);

        // Real reorg bumps epoch by +2 (even -> odd -> even) and invalidates fork-A pins even
        // after fork B re-populates heights 3..=4.
        log.pop_above(2).unwrap();
        let epoch_b = log.reorg_epoch();
        assert_eq!(epoch_b, epoch_a + 2);
        let fork_b: Vec<_> = (3..=4).map(|h| rec(h, 99)).collect();
        append(&log, &fork_b).unwrap();

        assert!(matches!(
            log.read_record_at_epoch(4, Some(epoch_a)),
            Err(StoreError::StaleSnapshot)
        ));
        assert!(matches!(
            log.read_momentum_at_epoch(3, Some(epoch_a)),
            Err(StoreError::StaleSnapshot)
        ));
        assert!(matches!(
            log.read_patch_at_epoch(3, Some(epoch_a)),
            Err(StoreError::StaleSnapshot)
        ));
        assert!(matches!(
            log.read_rollback_at_epoch(3, Some(epoch_a)),
            Err(StoreError::StaleSnapshot)
        ));
        assert_eq!(
            log.read_record_at_epoch(4, Some(epoch_b)).unwrap(),
            fork_b[1]
        );
    }

    #[test]
    fn concurrent_pop_reappend_vs_readers_zero_corrupt() {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::time::{Duration, Instant};

        let dir = ScratchDir::new("zenon_store_hlog_seqlock").unwrap();
        // Small segment size forces cross-segment rollover/unlink during concurrent pops.
        let cfg = HeightLogConfig {
            segment_max_bytes: 128,
        };
        let log = Arc::new(HeightLog::open_with(dir.path(), cfg).unwrap());
        let base: Vec<_> = (1..=6).map(|h| rec(h, 1)).collect();
        append(&log, &base).unwrap();

        struct ExitMark(Arc<AtomicUsize>);
        impl Drop for ExitMark {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Release);
            }
        }

        const READERS: usize = 4;
        const WAIT_TIMEOUT: Duration = Duration::from_secs(10);
        let pinned_epoch = log.reorg_epoch();
        let ready_readers = Arc::new(AtomicUsize::new(0));
        let exited_readers = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let stale_hits = Arc::new(AtomicU64::new(0));
        let ok_reads = Arc::new(AtomicU64::new(0));

        let mut handles = Vec::new();
        for tid in 0..READERS as u64 {
            let log = Arc::clone(&log);
            let ready_readers = Arc::clone(&ready_readers);
            let exited_readers = Arc::clone(&exited_readers);
            let stop = Arc::clone(&stop);
            let stale_hits = Arc::clone(&stale_hits);
            let ok_reads = Arc::clone(&ok_reads);
            handles.push(std::thread::spawn(move || {
                let _exit_mark = ExitMark(exited_readers);
                let mut h = 3u64 + (tid % 4);
                // B5: complete at least one initial Ok read before signaling readiness so heavy
                // parallel CPU load cannot starve readers before the writer loop finishes.
                let init = log
                    .read_record(h)
                    .expect("initial committed height readable");
                assert_eq!(init, rec(h, 1));
                ok_reads.fetch_add(1, Ordering::Relaxed);
                ready_readers.fetch_add(1, Ordering::Release);

                while !stop.load(Ordering::Acquire) {
                    match log.read_record(h) {
                        Ok(r) => {
                            assert_eq!(r.height, h);
                            // Momentum bytes are filled with the record's fork salt; verify
                            // internal payload consistency against `rec(h, salt)`.
                            if let Some(&salt) = r.momentum.first() {
                                assert_eq!(r, rec(h, salt), "torn cross-fork record");
                            }
                            ok_reads.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(StoreError::NotFound) => {}
                        Err(StoreError::StaleSnapshot) => {
                            stale_hits.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => panic!("unexpected error under concurrent reorg: {e}"),
                    }
                    // Pinned epoch 0 must NEVER return fork-B (salt != 1) bytes.
                    match log.read_record_at_epoch(h, Some(pinned_epoch)) {
                        Ok(r) => {
                            if let Some(&salt) = r.momentum.first() {
                                assert_eq!(salt, 1, "fork-B bleed through pinned epoch");
                            }
                        }
                        Err(StoreError::StaleSnapshot) => {
                            stale_hits.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(StoreError::NotFound) => {}
                        Err(e) => panic!("unexpected pinned-read error: {e}"),
                    }
                    h = if h >= 6 { 3 } else { h + 1 };
                }
            }));
        }

        // Wait until all 4 readers have observed an initial committed Ok read (N12 bounded wait).
        let ready_deadline = Instant::now() + WAIT_TIMEOUT;
        while ready_readers.load(Ordering::Acquire) < READERS {
            if exited_readers.load(Ordering::Acquire) > 0 {
                stop.store(true, Ordering::Release);
                for h in handles {
                    h.join().expect("reader thread panicked before ready");
                }
                panic!("reader thread exited unexpectedly before signaling ready");
            }
            if Instant::now() >= ready_deadline {
                stop.store(true, Ordering::Release);
                for h in handles {
                    h.join().expect("reader thread clean");
                }
                panic!(
                    "timed out waiting for all {READERS} reader threads to complete initial Ok read"
                );
            }
            std::thread::yield_now();
        }

        let deadline = Instant::now() + Duration::from_millis(800);
        let mut salt = 2u8;
        let mut reorgs = 0u64;
        while reorgs < 60 && (reorgs < 10 || Instant::now() < deadline) {
            if exited_readers.load(Ordering::Acquire) > 0 {
                break;
            }
            log.pop_above(2).unwrap();
            let fork: Vec<_> = (3..=6).map(|h| rec(h, salt)).collect();
            append(&log, &fork).unwrap();
            salt = salt.wrapping_add(1).max(2);
            reorgs += 1;
        }
        // Now `reorg_epoch > pinned_epoch`; wait (bounded, N12) for at least one reader pass to
        // observe `StaleSnapshot` (or fail fast if a reader thread exited/panicked).
        let stale_deadline = Instant::now() + WAIT_TIMEOUT;
        while stale_hits.load(Ordering::Relaxed) == 0 {
            if exited_readers.load(Ordering::Acquire) > 0 {
                break;
            }
            if Instant::now() >= stale_deadline {
                stop.store(true, Ordering::Release);
                for h in handles {
                    h.join().expect("reader thread clean");
                }
                panic!(
                    "timed out waiting for SeqLock StaleSnapshot observation after {reorgs} reorgs"
                );
            }
            std::thread::yield_now();
        }
        stop.store(true, Ordering::Release);
        for h in handles {
            h.join().expect("reader thread clean");
        }
        assert!(reorgs >= 10, "expected multiple reorg cycles, got {reorgs}");
        assert!(
            stale_hits.load(Ordering::Relaxed) > 0,
            "expected SeqLock StaleSnapshot detections under contention"
        );
        assert!(
            ok_reads.load(Ordering::Relaxed) >= READERS as u64,
            "expected successful concurrent reads"
        );
        assert_eq!(
            log.reorg_epoch() & 1,
            0,
            "reorg_epoch must be even when quiescent"
        );
    }

    fn snapshot_segments(hist: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut map = std::collections::BTreeMap::new();
        for entry in fs::read_dir(hist).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("seg_") && name.ends_with(".dat") {
                map.insert(name, fs::read(entry.path()).unwrap());
            }
        }
        map
    }

    fn fixed_rec(h: u64, salt: u8) -> HeightRecord {
        HeightRecord {
            height: h,
            momentum: vec![salt; 16],
            patch: vec![h as u8; 8],
            rollback: vec![salt ^ 0xff; 8],
        }
    }

    #[test]
    fn b4_uncommitted_garbage_index_entry_preserves_committed_segments() {
        let dir = ScratchDir::new("zenon_store_hlog_b4_garbage").unwrap();
        // Each `fixed_rec` is 16 + 16 + 8 + 8 = 48 bytes -> 12 heights span 12 segments.
        let cfg = HeightLogConfig {
            segment_max_bytes: 48,
        };
        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        let recs: Vec<_> = (1..=12).map(|h| fixed_rec(h, 7)).collect();
        append(&log, &recs).unwrap();
        assert_eq!(log.segment_count(), 12);
        let hist = log.dir.clone();
        drop(log);

        let before = snapshot_segments(&hist);
        assert_eq!(before.len(), 12);

        // Append garbage uncommitted height-13 entry pointing at seg_id=0, offset=0, total_len=16.
        let mut idx = fs::read(hist.join(IDX_FILE)).unwrap();
        let garbage = IdxEntry {
            seg_id: 0,
            flags: FLAG_PRESENT,
            offset: 0,
            total_len: 16,
            crc32c: 0xDEAD_BEEF,
        };
        idx.extend_from_slice(&garbage.encode());
        fs::write(hist.join(IDX_FILE), &idx).unwrap();

        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        assert_eq!(log.tip_height(), 13);
        assert_eq!(
            snapshot_segments(&hist),
            before,
            "open_with must leave all 12 committed segments byte-identical"
        );

        log.reconcile_to(12).unwrap();
        assert_eq!(log.tip_height(), 12);
        assert_eq!(snapshot_segments(&hist), before);
        assert!(matches!(log.read_record(13), Err(StoreError::NotFound)));
        for r in &recs {
            assert_eq!(&log.read_record(r.height).unwrap(), r);
        }
    }

    #[test]
    fn b4_rotted_committed_tip_index_seg_id_preserves_all_segments() {
        let dir = ScratchDir::new("zenon_store_hlog_b4_rotted").unwrap();
        let cfg = HeightLogConfig {
            segment_max_bytes: 48,
        };
        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        let recs: Vec<_> = (1..=6).map(|h| fixed_rec(h, 9)).collect();
        append(&log, &recs[..5]).unwrap();
        assert_eq!(log.segment_count(), 5);
        let hist = log.dir.clone();
        drop(log);

        let before = snapshot_segments(&hist);
        assert_eq!(before.len(), 5);

        // Flip seg_id on committed tip height 5 (index offset 4 * 16) to 0.
        let mut idx = fs::read(hist.join(IDX_FILE)).unwrap();
        let mut e5 = IdxEntry::decode(&idx[64..80].try_into().unwrap());
        assert_eq!(e5.seg_id, 4);
        e5.seg_id = 0;
        idx[64..80].copy_from_slice(&e5.encode());
        fs::write(hist.join(IDX_FILE), &idx).unwrap();

        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        assert_eq!(snapshot_segments(&hist), before);
        assert!(matches!(log.reconcile_to(5), Err(StoreError::Corrupt(_))));
        assert_eq!(
            snapshot_segments(&hist),
            before,
            "reconcile_to(5) on rotted tip must leave all 5 segments byte-identical"
        );
        drop(log);

        // Even with an uncommitted height-6 entry above the rotted frontier height 5,
        // reconcile_to(5) must verify height 5 BEFORE calling pop_above (zero mutations!).
        let mut idx2 = fs::read(hist.join(IDX_FILE)).unwrap();
        let idx_len_with_6 = {
            let garbage6 = IdxEntry {
                seg_id: 0,
                flags: FLAG_PRESENT,
                offset: 0,
                total_len: 16,
                crc32c: 0xBAD0_C0DE,
            };
            idx2.extend_from_slice(&garbage6.encode());
            idx2.len() as u64
        };
        fs::write(hist.join(IDX_FILE), &idx2).unwrap();

        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        assert!(matches!(log.reconcile_to(5), Err(StoreError::Corrupt(_))));
        assert_eq!(snapshot_segments(&hist), before);
        assert_eq!(
            fs::metadata(hist.join(IDX_FILE)).unwrap().len(),
            idx_len_with_6,
            "reconcile_to must not truncate heights.idx when frontier fails CRC"
        );
    }

    #[test]
    fn b4_empty_idx_with_segments_preserves_segments_until_reconcile() {
        let dir = ScratchDir::new("zenon_store_hlog_b4_empty_idx").unwrap();
        let cfg = HeightLogConfig {
            segment_max_bytes: 48,
        };
        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        let recs: Vec<_> = (1..=5).map(|h| fixed_rec(h, 3)).collect();
        append(&log, &recs).unwrap();
        assert_eq!(log.segment_count(), 5);
        let hist = log.dir.clone();
        drop(log);

        let before = snapshot_segments(&hist);
        assert_eq!(before.len(), 5);

        // Wipe heights.idx (`complete == 0`) while segments 0..=4 hold committed records.
        fs::write(hist.join(IDX_FILE), b"").unwrap();

        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        assert_eq!(log.tip_height(), 0);
        assert_eq!(
            snapshot_segments(&hist),
            before,
            "open_with must leave segments untouched when heights.idx is empty"
        );
        assert!(matches!(log.reconcile_to(5), Err(StoreError::Corrupt(_))));
        assert_eq!(snapshot_segments(&hist), before);

        // Reconciling an empty B+Tree (`btree_frontier == 0`) cleans up stale uncommitted segments.
        log.reconcile_to(0).unwrap();
        assert_eq!(log.segment_count(), 1);
        assert_eq!(fs::metadata(seg_path(&hist, 0)).unwrap().len(), 0);
    }

    #[test]
    fn b4_trim_segment_tail_rejects_short_segment_without_extending() {
        let dir = ScratchDir::new("zenon_store_hlog_b4_short_seg").unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        append(&log, &[fixed_rec(1, 1), fixed_rec(2, 2)]).unwrap();
        let e2 = log.read_entry(2).unwrap();
        let hist = log.dir.clone();
        drop(log);

        // Shorten seg_000000.dat by 4 bytes below e2.end().
        let seg0 = seg_path(&hist, 0);
        let short_len = e2.end() - 4;
        OpenOptions::new()
            .write(true)
            .open(&seg0)
            .unwrap()
            .set_len(short_len)
            .unwrap();

        let log = HeightLog::open(dir.path()).unwrap();
        assert_eq!(fs::metadata(&seg0).unwrap().len(), short_len);
        let mut w = log.writer.lock().expect("writer lock");
        let res = log.trim_segment_tail(&mut w, e2.seg_id, e2.end());
        assert!(matches!(res, Err(StoreError::Corrupt(_))));
        assert_eq!(
            fs::metadata(&seg0).unwrap().len(),
            short_len,
            "trim_segment_tail must never zero-extend a truncated segment"
        );
    }

    #[test]
    fn n11_truncated_idx_preserves_all_committed_segments() {
        // N11: 12 committed heights across 12 segments; truncate heights.idx to 8 entries
        // (height 8 itself passes CRC-32C!). `open_with` MUST NOT trim segments 8..=11, and
        // `reconcile_to(12)` MUST return Corrupt while leaving all 12 segments byte-identical.
        let dir = ScratchDir::new("zenon_store_hlog_n11_trunc_idx").unwrap();
        let cfg = HeightLogConfig {
            segment_max_bytes: 48,
        };
        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        let recs: Vec<_> = (1..=12).map(|h| fixed_rec(h, 5)).collect();
        append(&log, &recs).unwrap();
        assert_eq!(log.segment_count(), 12);
        let hist = log.dir.clone();
        drop(log);

        let before = snapshot_segments(&hist);
        assert_eq!(before.len(), 12);

        // Truncate heights.idx to 8 complete entries (height 8 is valid and passes CRC).
        OpenOptions::new()
            .write(true)
            .open(hist.join(IDX_FILE))
            .unwrap()
            .set_len(8 * IDX_ENTRY_LEN)
            .unwrap();

        let log = HeightLog::open_with(dir.path(), cfg).unwrap();
        assert_eq!(log.tip_height(), 8);
        assert_eq!(
            snapshot_segments(&hist),
            before,
            "open_with must leave all 12 committed segments untouched when heights.idx is truncated"
        );
        assert!(matches!(log.reconcile_to(12), Err(StoreError::Corrupt(_))));
        assert_eq!(
            snapshot_segments(&hist),
            before,
            "reconcile_to(12) must leave all 12 committed segments byte-identical"
        );
    }

    #[test]
    fn close_revokes_reads_and_all_write_paths() {
        let dir = ScratchDir::new("zenon_store_hlog_close").unwrap();
        let log = Arc::new(HeightLog::open(dir.path()).unwrap());
        let recs: Vec<_> = (1..=3).map(|h| rec(h, 2)).collect();
        append(&log, &recs).unwrap();
        assert_eq!(log.read_record(2).unwrap(), recs[1]);
        let epoch_before = log.reorg_epoch();

        // N22: close() revokes reads AND every write path (append_batch, pop_above, reconcile_to).
        log.close();
        assert!(log.is_closed());
        assert!(log.reorg_epoch() >= epoch_before + 2);
        assert!(matches!(log.read_record(1), Err(StoreError::Closed)));
        assert!(matches!(
            log.read_record_at_epoch(1, Some(epoch_before)),
            Err(StoreError::Closed)
        ));
        assert!(matches!(log.read_momentum(1), Err(StoreError::Closed)));
        assert!(matches!(log.read_patch(1), Err(StoreError::Closed)));
        assert!(matches!(log.read_rollback(1), Err(StoreError::Closed)));
        assert!(matches!(
            append(&log, &[rec(4, 9)]),
            Err(StoreError::Closed)
        ));
        assert!(matches!(log.pop_above(1), Err(StoreError::Closed)));
        assert!(matches!(log.reconcile_to(2), Err(StoreError::Closed)));

        // N23: close() never panics even if the writer mutex was poisoned.
        let dir2 = ScratchDir::new("zenon_store_hlog_poison").unwrap();
        let log2 = Arc::new(HeightLog::open(dir2.path()).unwrap());
        let log2_bg = Arc::clone(&log2);
        let joined = std::thread::spawn(move || {
            let _guard = log2_bg.writer.lock().unwrap();
            panic!("intentional writer lock poison for N23 test");
        })
        .join();
        assert!(joined.is_err());
        log2.close();
        assert!(log2.is_closed());
        assert!(matches!(log2.read_record(1), Err(StoreError::Closed)));
    }

    #[test]
    fn prop_height_log_matches_model_across_pops_and_reopens() {
        // fsync-bound (`Durability::Immediate` / `fdatasync`): capped at 48 cases to keep CI fast.
        check_prop_with(
            "prop_height_log_matches_model",
            PropConfig::from_env().cases(PropConfig::from_env().cases.min(48)),
            |g| {
                let dir = ScratchDir::new("zenon_store_hlog_prop").map_err(|e| e.to_string())?;
                let cfg = HeightLogConfig {
                    segment_max_bytes: g.range_u64(16..=300),
                };
                let mut log = HeightLog::open_with(dir.path(), cfg).map_err(|e| e.to_string())?;
                let mut model: Vec<HeightRecord> = Vec::new();
                for step in 0..g.range_usize(1..=12) {
                    match g.range_u64(0..=5) {
                        0 => {
                            let target = g.range_u64(0..=model.len() as u64);
                            log.pop_above(target).map_err(|e| e.to_string())?;
                            model.truncate(target as usize);
                        }
                        1 => {
                            drop(log);
                            log =
                                HeightLog::open_with(dir.path(), cfg).map_err(|e| e.to_string())?;
                        }
                        _ => {
                            let n = g.range_u64(1..=4);
                            let batch: Vec<_> = (0..n)
                                .map(|i| HeightRecord {
                                    height: model.len() as u64 + 1 + i,
                                    momentum: g.bytes(0..=40),
                                    patch: g.bytes(0..=40),
                                    rollback: g.bytes(0..=40),
                                })
                                .collect();
                            append(&log, &batch).map_err(|e| e.to_string())?;
                            model.extend(batch);
                        }
                    }
                    prop_assert_eq!(log.tip_height(), model.len() as u64);
                    for r in &model {
                        prop_assert_eq!(
                            &log.read_record(r.height)
                                .map_err(|e| format!("step {step}: {e}"))?,
                            r
                        );
                    }
                    prop_assert!(matches!(
                        log.read_record(model.len() as u64 + 1),
                        Err(StoreError::NotFound)
                    ));
                }
                Ok(())
            },
        );
    }
}
