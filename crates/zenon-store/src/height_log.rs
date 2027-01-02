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
//!
//! A reader sees the log as it was when it took its [`HeightLogPin`]. Appending changes nothing for
//! it, since it does not ask above its own frontier. `pop_above` hands it the records it cuts off
//! before it touches a file ([`RemovedRecords`]), so nobody waits for the files and no file is kept.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use crate::error::StoreError;
use crate::snap_file::sync_dir;

pub const IDX_ENTRY_LEN: u64 = 16;
pub const RECORD_HEADER_LEN: usize = 16;
pub const DEFAULT_SEGMENT_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// How much memory the records that rollbacks removed may take, of all rollbacks together that
/// some reader still looks behind. As much as one batch of staged momentums.
pub const REMOVED_RECORDS_MAX_BYTES: usize = 64 * 1024 * 1024;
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

pub(crate) fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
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

// === What readers keep over a rollback ===

/// The log as the readers of the time between two rollbacks see it. Shared by all their pins.
struct Epoch {
    number: u64,
    /// Up to this height the files still hold what these readers see. A rollback lowers it before
    /// it changes a file, and after it has put what is above into `removed`.
    in_files_to: AtomicU64,
    removed: Mutex<Removed>,
}

/// The heights of one [`Epoch`] that are no longer in the files.
#[derive(Default)]
struct Removed {
    /// The highest height there was, once there has been a rollback.
    tip: u64,
    records: BTreeMap<u64, Arc<RemovedRecord>>,
}

impl Epoch {
    fn new(number: u64) -> Arc<Self> {
        Arc::new(Self {
            number,
            in_files_to: AtomicU64::new(u64::MAX),
            removed: Mutex::default(),
        })
    }

    fn is_in_files(&self, height: u64) -> bool {
        height <= self.in_files_to.load(Ordering::Acquire)
    }

    /// Notes a rollback from `tip` to `target`, and takes from `records` what these readers saw.
    /// The heights that an earlier rollback removed have another branch's records by now.
    fn roll_back(&self, target: u64, tip: u64, records: &[Arc<RemovedRecord>]) {
        let in_files_to = self.in_files_to.load(Ordering::Acquire);
        if target >= in_files_to {
            return;
        }
        let mut removed = self.removed.lock().expect("removed records lock");
        if in_files_to == u64::MAX {
            removed.tip = tip;
        }
        let theirs = records
            .iter()
            .filter(|kept| kept.record.height <= in_files_to)
            .map(|kept| (kept.record.height, Arc::clone(kept)));
        removed.records.extend(theirs);
        self.in_files_to.store(target, Ordering::Release);
    }

    fn removed_record(&self, height: u64) -> Result<Arc<RemovedRecord>, StoreError> {
        let removed = self.removed.lock().expect("removed records lock");
        if height > removed.tip {
            return Err(StoreError::NotFound);
        }
        removed
            .records
            .get(&height)
            .map(Arc::clone)
            .ok_or(StoreError::StaleSnapshot)
    }
}

/// The epoch that new readers get, and the earlier ones that still have readers.
struct Epochs {
    current: Arc<Epoch>,
    earlier: Vec<Weak<Epoch>>,
}

/// The [`HeightLog`] as it was when the pin was taken ([`HeightLog::pin`]), for as long as it is
/// held. The records that rollbacks have removed since are dropped with the last pin that sees
/// them.
#[derive(Clone)]
pub struct HeightLogPin(Arc<Epoch>);

impl HeightLogPin {
    /// How many rollbacks this log handle had seen when the pin was taken.
    #[inline]
    pub fn epoch(&self) -> u64 {
        self.0.number
    }

    /// Whether the log still holds everything up to `height` as this pin sees it, that is, no
    /// rollback since then went below `height`.
    #[inline]
    pub fn is_in_log(&self, height: u64) -> bool {
        self.0.is_in_files(height)
    }
}

/// A record that a rollback removed, and its place in the budget.
struct RemovedRecord {
    record: HeightRecord,
    bytes: usize,
    budget: Arc<RemovedBudget>,
}

impl Drop for RemovedRecord {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

struct RemovedBudget {
    used: AtomicUsize,
    max: usize,
}

/// The records a rollback is about to remove, for the readers from before it.
///
/// They come from [`HeightLog::removed_records`], and [`HeightLog::pop_above`] takes them. Those of
/// all rollbacks together stay within [`REMOVED_RECORDS_MAX_BYTES`]. A height that has no room, or
/// that was not handed over, is [`StoreError::StaleSnapshot`] for these readers.
pub struct RemovedRecords {
    records: Vec<Arc<RemovedRecord>>,
    budget: Arc<RemovedBudget>,
}

impl RemovedRecords {
    /// Keeps `record` if there is room for it.
    pub fn push(&mut self, mut record: HeightRecord) {
        // Reading cuts all three out of one buffer, which would stay as large as it was.
        record.momentum.shrink_to_fit();
        record.patch.shrink_to_fit();
        record.rollback.shrink_to_fit();
        let bytes = record.momentum.len()
            + record.patch.len()
            + record.rollback.len()
            + std::mem::size_of::<RemovedRecord>();
        let used = self.budget.used.fetch_add(bytes, Ordering::AcqRel) + bytes;
        // Gives the bytes back when it goes, also if that is now.
        let kept = Arc::new(RemovedRecord {
            record,
            bytes,
            budget: Arc::clone(&self.budget),
        });
        if used <= self.budget.max {
            self.records.push(kept);
        }
    }
}

/// Append-only, CRC-protected, segment-rolling per-height history log.
pub struct HeightLog {
    dir: PathBuf,
    cfg: HeightLogConfig,
    idx: File,
    segments: RwLock<Vec<Arc<File>>>,
    tip: AtomicU64,
    /// Locked only to take the current epoch or to note a rollback, never over file I/O.
    epochs: Mutex<Epochs>,
    removed_budget: Arc<RemovedBudget>,
    /// B2: Set to `true` on [`Self::close`] (called by `VersionedStore::stop`/`Drop`) to revoke
    /// all live views and prevent stale reads across in-process reopens.
    closed: AtomicBool,
    writer: Mutex<Writer>,
    /// Momentum bytes of height 1, kept after a CRC-verified read until a rollback removes them
    /// (see [`Self::read_momentum_at`]).
    first_momentum: Mutex<Option<Arc<Vec<u8>>>>,
    /// Full-record reads, counted for the unit tests only.
    #[cfg(test)]
    record_reads: AtomicU64,
}

fn seg_path(dir: &Path, id: u16) -> PathBuf {
    dir.join(format!("seg_{id:06}.dat"))
}

fn open_segments(
    dir: &Path,
    open: impl Fn(&Path) -> io::Result<File>,
) -> Result<Vec<Arc<File>>, StoreError> {
    let mut segments = Vec::new();
    for id in 0..=u16::MAX {
        let path = seg_path(dir, id);
        if !path.exists() {
            return Ok(segments);
        }
        segments.push(Arc::new(open(&path)?));
    }
    Err(StoreError::corrupt("height log: too many segments"))
}

fn check_reaches(tip: u64, btree_frontier_height: u64) -> Result<(), StoreError> {
    if tip < btree_frontier_height {
        return Err(StoreError::corrupt(format!(
            "height log tip {tip} is behind the B+Tree frontier {btree_frontier_height}"
        )));
    }
    Ok(())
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
        if !seg_path(&dir, 0).exists() {
            File::create(seg_path(&dir, 0))?;
            sync_dir(&dir)?;
        }
        let segments = open_segments(&dir, |path| open_rw(path, false))?;
        let log = Self::with_files(dir, cfg, idx, segments);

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

    /// Opens the log of a chain of `height` momentums and leaves its files as they are. What a
    /// crash has left above `height` is not there for the readers.
    pub(crate) fn open_unchanged(dir: &Path, height: u64) -> Result<Self, StoreError> {
        let dir = dir.join("history");
        let idx = File::open(dir.join(IDX_FILE))?;
        let segments = open_segments(&dir, |path| File::open(path))?;
        let tip = idx.metadata()?.len() / IDX_ENTRY_LEN;
        let log = Self::with_files(dir, HeightLogConfig::default(), idx, segments);
        check_reaches(tip, height)?;
        log.tip.store(height, Ordering::Release);
        if height > 0 {
            log.read_record(height)?;
        }
        Ok(log)
    }

    fn with_files(dir: PathBuf, cfg: HeightLogConfig, idx: File, segments: Vec<Arc<File>>) -> Self {
        Self {
            dir,
            cfg,
            idx,
            segments: RwLock::new(segments),
            tip: AtomicU64::new(0),
            epochs: Mutex::new(Epochs {
                current: Epoch::new(0),
                earlier: Vec::new(),
            }),
            removed_budget: Arc::new(RemovedBudget {
                used: AtomicUsize::new(0),
                max: REMOVED_RECORDS_MAX_BYTES,
            }),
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
        }
    }

    fn set_writer_to_last_segment(&self, w: &mut Writer) -> Result<(), StoreError> {
        let segs = self.segments.read().expect("segments lock");
        let last = (segs.len() - 1) as u16;
        w.active_seg = last;
        w.active_len = segs[last as usize].metadata()?.len();
        Ok(())
    }

    /// The directory of its files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Current durable tip (0 = empty).
    pub fn tip_height(&self) -> u64 {
        self.tip.load(Ordering::Acquire)
    }

    /// How many rollbacks this handle has seen ([`HeightLogPin::epoch`] of a pin taken now).
    pub fn reorg_epoch(&self) -> u64 {
        self.pin().epoch()
    }

    /// Holds on to the log as it is now.
    pub fn pin(&self) -> HeightLogPin {
        HeightLogPin(Arc::clone(
            &self.epochs.lock().expect("epochs lock").current,
        ))
    }

    /// Marks this [`HeightLog`] handle closed under the writer lock. Readers look for that after
    /// they have read, so none returns what another handle on the same directory wrote afterwards
    /// (B2), and neither does one get an answer from memory.
    ///
    /// Recovers gracefully from a poisoned writer mutex so `Drop` paths can never panic (N23).
    pub(crate) fn close(&self) {
        let _w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        self.closed.store(true, Ordering::Release);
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

    /// Reads `height` as `pin` sees it: `from_files` while they still hold the record, or else
    /// `from_memory` out of what the rollback that removed it has left.
    ///
    /// Readers learn of a rollback before a file changes ([`Self::pop_above`]). So a height that is
    /// still in the files after it was read was read as this pin sees it. If it is not, whatever
    /// came from the files is forgotten, be it an error, and the record is in memory.
    fn read_at<T>(
        &self,
        pin: &HeightLogPin,
        height: u64,
        from_files: impl FnOnce(&Epoch) -> Result<T, StoreError>,
        from_memory: impl FnOnce(&HeightRecord) -> T,
    ) -> Result<T, StoreError> {
        let epoch = &pin.0;
        let check_open = || match self.is_closed() {
            true => Err(StoreError::Closed),
            false => Ok(()),
        };
        check_open()?;
        if epoch.is_in_files(height) {
            let read = if height == 0 || height > self.tip_height() {
                Err(StoreError::NotFound)
            } else {
                from_files(epoch)
            };
            std::sync::atomic::fence(Ordering::Acquire);
            check_open()?;
            if epoch.is_in_files(height) {
                return read;
            }
        }
        Ok(from_memory(&epoch.removed_record(height)?.record))
    }

    /// Reads the full record of `height`, CRC-verified if it comes from the files.
    ///
    /// Fails with [`StoreError::Closed`] once [`Self::close`] has been called, and with
    /// [`StoreError::StaleSnapshot`] if a rollback has removed the record and there was no room to
    /// keep it ([`RemovedRecords`]).
    pub fn read_record_at(
        &self,
        pin: &HeightLogPin,
        height: u64,
    ) -> Result<HeightRecord, StoreError> {
        self.read_at(
            pin,
            height,
            |_| self.read_record_unchecked(height),
            HeightRecord::clone,
        )
    }

    /// Reads the momentum bytes of `height` like [`Self::read_record_at`].
    ///
    /// Height 1's record also carries the whole genesis state patch (16 MiB on Alphanet) and is
    /// read by every `GetMomentumBeforeTime` estimate that lands on it (one height per second of
    /// distance), so its momentum bytes are kept after the first CRC-verified read, for the readers
    /// of every epoch that has this height 1.
    pub fn read_momentum_at(&self, pin: &HeightLogPin, height: u64) -> Result<Vec<u8>, StoreError> {
        let from_files = |epoch: &Epoch| {
            if height != 1 {
                return Ok(self.read_record_unchecked(height)?.momentum);
            }
            let first = || self.first_momentum.lock().expect("first momentum lock");
            let cached = first().as_ref().map(Arc::clone);
            if let Some(momentum) = cached {
                return Ok(momentum.as_ref().clone());
            }
            let momentum = self.read_record_unchecked(1)?.momentum;
            let mut first = first();
            // A rollback that removes height 1 says so first and then empties the cache.
            if epoch.is_in_files(1) {
                *first = Some(Arc::new(momentum.clone()));
            }
            Ok(momentum)
        };
        self.read_at(pin, height, from_files, |record| record.momentum.clone())
    }

    pub fn read_patch_at(&self, pin: &HeightLogPin, height: u64) -> Result<Vec<u8>, StoreError> {
        let from_files = |_: &Epoch| Ok(self.read_record_unchecked(height)?.patch);
        self.read_at(pin, height, from_files, |record| record.patch.clone())
    }

    pub fn read_rollback_at(&self, pin: &HeightLogPin, height: u64) -> Result<Vec<u8>, StoreError> {
        let from_files = |_: &Epoch| Ok(self.read_record_unchecked(height)?.rollback);
        self.read_at(pin, height, from_files, |record| record.rollback.clone())
    }

    /// Reads and CRC-verifies the full record of `height` (lock-free positional reads).
    pub fn read_record(&self, height: u64) -> Result<HeightRecord, StoreError> {
        self.read_record_at(&self.pin(), height)
    }

    pub fn read_momentum(&self, height: u64) -> Result<Vec<u8>, StoreError> {
        self.read_momentum_at(&self.pin(), height)
    }

    pub fn read_patch(&self, height: u64) -> Result<Vec<u8>, StoreError> {
        self.read_patch_at(&self.pin(), height)
    }

    pub fn read_rollback(&self, height: u64) -> Result<Vec<u8>, StoreError> {
        self.read_rollback_at(&self.pin(), height)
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

    /// An empty list for the records that the next [`Self::pop_above`] will remove.
    pub fn removed_records(&self) -> RemovedRecords {
        RemovedRecords {
            records: Vec::new(),
            budget: Arc::clone(&self.removed_budget),
        }
    }

    /// How much memory the records take that rollbacks removed and some reader still looks behind.
    pub fn removed_bytes(&self) -> usize {
        self.removed_budget.used.load(Ordering::Acquire)
    }

    /// Drops every height above `target_height` (no-op when `target_height >= tip`).
    ///
    /// Whoever holds a [`HeightLogPin`] from before reads on as if nothing had happened, the
    /// dropped heights out of `removed`.
    pub fn pop_above(&self, target_height: u64, removed: RemovedRecords) -> Result<(), StoreError> {
        let mut w = self.writer.lock().expect("writer lock");
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        let tip = self.tip_height();
        if target_height >= tip {
            return Ok(());
        }
        self.end_epoch(target_height, tip, &removed);
        if target_height == 0 {
            *self.first_momentum.lock().expect("first momentum lock") = None;
        }
        // Nobody has to wait for what no reader needs to be freed.
        drop(removed);
        self.truncate_to(&mut w, target_height)
    }

    /// Tells all readers of the rollback, then lowers the tip for those of the next epoch.
    fn end_epoch(&self, target: u64, tip: u64, removed: &RemovedRecords) {
        let mut epochs = self.epochs.lock().expect("epochs lock");
        let next = Epoch::new(epochs.current.number + 1);
        let ended = std::mem::replace(&mut epochs.current, next);
        epochs.earlier.push(Arc::downgrade(&ended));
        // `ended` goes first: only what a pin still holds counts from here on.
        drop(ended);
        epochs.earlier.retain(|earlier| {
            earlier.upgrade().is_some_and(|epoch| {
                epoch.roll_back(target, tip, &removed.records);
                true
            })
        });
        std::sync::atomic::fence(Ordering::Release);
        self.tip.store(target, Ordering::Release);
    }

    /// Aligns the log with the B+Tree frontier after a crash:
    /// - For `btree_frontier_height > 0`: verifies `tip >= frontier` AND full CRC-32C integrity
    ///   of `btree_frontier_height` BEFORE mutating any index or segment file; only then trims
    ///   any uncommitted tail `> btree_frontier_height` (or unindexed segment bytes past tip).
    /// - For `btree_frontier_height == 0`: drops any uncommitted tail and stale segments.
    ///
    /// What it drops was never committed and may be unreadable, so nothing of it is kept in memory.
    pub fn reconcile_to(&self, btree_frontier_height: u64) -> Result<(), StoreError> {
        if self.is_closed() {
            return Err(StoreError::Closed);
        }
        let tip = self.tip_height();
        check_reaches(tip, btree_frontier_height)?;
        if btree_frontier_height == 0 {
            if tip > 0 {
                self.pop_above(0, self.removed_records())?;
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
            self.pop_above(btree_frontier_height, self.removed_records())?;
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

    /// Rolls back to `target` as `VersionedStore::pop_to` does it: whoever holds a pin from before
    /// is left the records.
    fn pop(log: &HeightLog, target: u64) -> Result<(), StoreError> {
        let mut removed = log.removed_records();
        for height in (target + 1..=log.tip_height()).rev() {
            removed.push(log.read_record(height)?);
        }
        log.pop_above(target, removed)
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

        pop(&log, 9).unwrap();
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
        pop(&log, 0).unwrap();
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
    /// estimate. Height 1's momentum is read once until a reorg replaces it; pins from before a
    /// reorg, reorgs that replace height 1 and `close` behave exactly as for an uncached read.
    #[test]
    fn first_momentum_is_read_once_per_reorg_epoch() {
        let dir = ScratchDir::new("zenon_store_hlog_first").unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        let mut genesis = rec(1, 3);
        genesis.patch = vec![0x5a; 1 << 20];
        let fork_a = [genesis.clone(), rec(2, 3), rec(3, 3)];
        append(&log, &fork_a).unwrap();
        let reads = |log: &HeightLog| log.record_reads.load(Ordering::Relaxed);

        let pin_a = log.pin();
        for _ in 0..100 {
            assert_eq!(log.read_momentum(1).unwrap(), genesis.momentum);
            assert_eq!(log.read_momentum_at(&pin_a, 1).unwrap(), genesis.momentum);
        }
        assert_eq!(reads(&log), 1, "height 1 must be read once");
        // Other heights and the full record are never served from the cache.
        assert_eq!(log.read_momentum(2).unwrap(), fork_a[1].momentum);
        assert_eq!(log.read_record(1).unwrap(), genesis);
        assert_eq!(reads(&log), 3);

        // A reorg above height 1 leaves it where it is, for the pins from before and after.
        log.pop_above(1, log.removed_records()).unwrap();
        let pin_b = log.pin();
        assert_ne!(pin_b.epoch(), pin_a.epoch());
        for _ in 0..100 {
            assert_eq!(log.read_momentum_at(&pin_a, 1).unwrap(), genesis.momentum);
            assert_eq!(log.read_momentum_at(&pin_b, 1).unwrap(), genesis.momentum);
        }
        assert_eq!(reads(&log), 3);

        // A reorg that replaces height 1 itself never serves the old bytes to a new reader, nor
        // the new ones to an old reader.
        let mut removed = log.removed_records();
        removed.push(genesis.clone());
        log.pop_above(0, removed).unwrap();
        assert!(matches!(log.read_momentum(1), Err(StoreError::NotFound)));
        let other = rec(1, 9);
        assert_ne!(other.momentum, genesis.momentum);
        append(&log, std::slice::from_ref(&other)).unwrap();
        for _ in 0..100 {
            assert_eq!(log.read_momentum(1).unwrap(), other.momentum);
            assert_eq!(log.read_momentum_at(&pin_a, 1).unwrap(), genesis.momentum);
            assert_eq!(log.read_momentum_at(&pin_b, 1).unwrap(), genesis.momentum);
        }
        assert_eq!(reads(&log), 4);

        log.close();
        assert!(matches!(log.read_momentum(1), Err(StoreError::Closed)));
        assert!(matches!(
            log.read_momentum_at(&pin_a, 1),
            Err(StoreError::Closed)
        ));
    }

    #[test]
    fn reorg_epoch_pins_prevent_cross_fork_bleed() {
        let dir = ScratchDir::new("zenon_store_hlog_epoch").unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        assert_eq!(log.reorg_epoch(), 0);
        let fork_a: Vec<_> = (1..=4).map(|h| rec(h, 11)).collect();
        append(&log, &fork_a).unwrap();
        let pin_a = log.pin();
        assert_eq!(pin_a.epoch(), 0);
        let reads_fork_a = |pin: &HeightLogPin| {
            for (h, a) in (1..).zip(&fork_a) {
                assert_eq!(log.read_record_at(pin, h).unwrap(), *a);
                assert_eq!(log.read_momentum_at(pin, h).unwrap(), a.momentum);
                assert_eq!(log.read_patch_at(pin, h).unwrap(), a.patch);
                assert_eq!(log.read_rollback_at(pin, h).unwrap(), a.rollback);
            }
            for h in [0, 5] {
                assert!(matches!(
                    log.read_record_at(pin, h),
                    Err(StoreError::NotFound)
                ));
            }
        };
        reads_fork_a(&pin_a);

        // A rollback to the tip or above is none.
        for target in [4, 9] {
            pop(&log, target).unwrap();
            assert_eq!(log.reorg_epoch(), 0);
        }
        assert!(pin_a.is_in_log(4));

        // The pin reads on in fork A, also once fork B has the same heights and another reorg has
        // gone below both.
        pop(&log, 2).unwrap();
        let pin_a2 = log.pin();
        assert_eq!(pin_a2.epoch(), 1);
        reads_fork_a(&pin_a);
        let fork_b: Vec<_> = (3..=5).map(|h| rec(h, 99)).collect();
        append(&log, &fork_b).unwrap();
        let pin_b = log.pin();
        reads_fork_a(&pin_a);
        pop(&log, 1).unwrap();
        append(&log, &[rec(2, 55), rec(3, 55)]).unwrap();
        reads_fork_a(&pin_a);
        assert_eq!(log.read_record_at(&pin_a2, 2).unwrap(), fork_a[1]);
        assert_eq!(log.read_record_at(&pin_b, 2).unwrap(), fork_a[1]);
        for (h, b) in (3..).zip(&fork_b) {
            assert_eq!(log.read_record_at(&pin_b, h).unwrap(), *b);
        }
        assert_eq!(log.read_record(3).unwrap(), rec(3, 55));

        // Up to where the forks part, the log still holds what a pin sees.
        assert!(pin_a.is_in_log(1) && !pin_a.is_in_log(2) && !pin_a.is_in_log(4));
        assert!(pin_b.is_in_log(1) && !pin_b.is_in_log(2));
        assert!(log.pin().is_in_log(3));
    }

    /// The rollback, and another branch in its place, come while a read is at the files.
    #[test]
    fn a_read_that_a_rollback_overtakes_gives_what_was_there_before() {
        let dir = ScratchDir::new("zenon_store_hlog_overtaken").unwrap();
        let log = HeightLog::open(dir.path()).unwrap();
        let fork_a: Vec<_> = (1..=5).map(|h| rec(h, 1)).collect();
        append(&log, &fork_a).unwrap();
        let read = |height: u64, meanwhile: &dyn Fn()| {
            let pin = log.pin();
            let from_files = |_: &Epoch| {
                meanwhile();
                log.read_record_unchecked(height)
            };
            log.read_at(&pin, height, from_files, HeightRecord::clone)
        };

        // The files answer with the record of the other branch.
        let got = read(4, &|| {
            pop(&log, 3).unwrap();
            append(&log, &[rec(4, 2)]).unwrap();
        });
        assert_eq!(got.unwrap(), fork_a[3]);
        // They fail, since the record is gone.
        let got = read(3, &|| pop(&log, 2).unwrap());
        assert_eq!(got.unwrap(), fork_a[2]);
        // The height stays, so what was read holds.
        let got = read(2, &|| pop(&log, 2).unwrap());
        assert_eq!(got.unwrap(), fork_a[1]);
        // Nothing was kept: better no answer than a wrong one.
        let got = read(2, &|| {
            log.pop_above(1, log.removed_records()).unwrap();
            append(&log, &[rec(2, 2)]).unwrap();
        });
        assert!(matches!(got, Err(StoreError::StaleSnapshot)));
        let got = read(1, &|| log.close());
        assert!(matches!(got, Err(StoreError::Closed)));
    }

    /// A pin never gets another record than its own, also if a rollback kept none or not all. What
    /// was kept goes with the last pin that sees it.
    #[test]
    fn removed_records_are_bounded_and_dropped_with_their_readers() {
        let dir = ScratchDir::new("zenon_store_hlog_removed").unwrap();
        let mut log = HeightLog::open(dir.path()).unwrap();
        let recs: Vec<_> = (1..=6).map(|h| fixed_rec(h, 1)).collect();
        let size = 32 + std::mem::size_of::<RemovedRecord>();
        Arc::get_mut(&mut log.removed_budget).unwrap().max = 3 * size;
        let used = HeightLog::removed_bytes;
        append(&log, &recs).unwrap();
        // One letter for each of the heights 0 to 7: its record, not found, or stale.
        let answers = |log: &HeightLog, pin: &HeightLogPin| -> String {
            (0..=7)
                .map(|h| match log.read_record_at(pin, h) {
                    Ok(r) => {
                        assert_eq!(r, recs[h as usize - 1], "another branch");
                        'r'
                    }
                    Err(StoreError::NotFound) => '-',
                    Err(StoreError::StaleSnapshot) => 's',
                    Err(e) => panic!("{e}"),
                })
                .collect()
        };

        // There is room for three, and the newest come first.
        let first = log.pin();
        pop(&log, 1).unwrap();
        assert_eq!(answers(&log, &first), "-rssrrr-");
        assert_eq!(used(&log), 3 * size);

        // As long as a reader holds them, the next rollback finds no room.
        append(&log, &recs[1..]).unwrap();
        let second = log.pin();
        pop(&log, 4).unwrap();
        assert_eq!(answers(&log, &second), "-rrrrss-");
        assert_eq!(answers(&log, &first), "-rssrrr-");

        // With the reader goes what it held.
        drop(first);
        assert_eq!(used(&log), 0);
        append(&log, &recs[4..]).unwrap();
        let third = log.pin();
        pop(&log, 4).unwrap();
        assert_eq!(answers(&log, &third), "-rrrrrr-");
        assert_eq!(used(&log), 2 * size);

        // An older reader does not hold what it can't see: it lost 5 and 6 of its own before.
        assert_eq!(answers(&log, &second), "-rrrrss-");
        drop(third);
        assert_eq!(used(&log), 0);

        // But it keeps what it shares with younger ones.
        let fourth = log.pin();
        pop(&log, 3).unwrap();
        assert_eq!(answers(&log, &fourth), "-rrrr---");
        assert_eq!(answers(&log, &second), "-rrrrss-");
        assert_eq!(used(&log), size);
        drop(fourth);
        assert_eq!(used(&log), size);
        drop(second);
        assert_eq!(used(&log), 0);

        // Nobody reads: nothing is held.
        pop(&log, 2).unwrap();
        assert_eq!(used(&log), 0);
        assert!(log.epochs.lock().unwrap().earlier.is_empty());

        // A rollback that kept nothing leaves the heights below alone.
        let fifth = log.pin();
        log.pop_above(1, log.removed_records()).unwrap();
        assert_eq!(answers(&log, &fifth), "-rs-----");
        append(&log, &[fixed_rec(2, 7)]).unwrap();
        assert_eq!(answers(&log, &fifth), "-rs-----");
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
        let pin = log.pin();
        let ready_readers = Arc::new(AtomicUsize::new(0));
        let exited_readers = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        // Reads through the pin that began after the last reorg.
        let reorgs_done = Arc::new(AtomicBool::new(false));
        let late_reads = Arc::new(AtomicU64::new(0));
        let ok_reads = Arc::new(AtomicU64::new(0));

        let mut handles = Vec::new();
        for tid in 0..READERS as u64 {
            let log = Arc::clone(&log);
            let ready_readers = Arc::clone(&ready_readers);
            let exited_readers = Arc::clone(&exited_readers);
            let stop = Arc::clone(&stop);
            let pin = pin.clone();
            let reorgs_done = Arc::clone(&reorgs_done);
            let late_reads = Arc::clone(&late_reads);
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
                        Err(e) => panic!("unexpected error under concurrent reorg: {e}"),
                    }
                    // The pin of epoch 0 gets the records of epoch 0, whatever is in the files.
                    let late = reorgs_done.load(Ordering::Acquire);
                    let pinned = log.read_record_at(&pin, h).expect("pinned read");
                    assert_eq!(pinned, rec(h, 1), "fork-B bleed through the pin");
                    late_reads.fetch_add(u64::from(late), Ordering::Relaxed);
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
            pop(&log, 2).unwrap();
            let fork: Vec<_> = (3..=6).map(|h| rec(h, salt)).collect();
            append(&log, &fork).unwrap();
            salt = salt.wrapping_add(1).max(2);
            reorgs += 1;
        }
        // Wait (bounded, N12) for reads that began behind all reorgs (or fail fast if a reader
        // thread exited/panicked).
        reorgs_done.store(true, Ordering::Release);
        let late_deadline = Instant::now() + WAIT_TIMEOUT;
        while late_reads.load(Ordering::Relaxed) < READERS as u64 {
            if exited_readers.load(Ordering::Acquire) > 0 {
                break;
            }
            if Instant::now() >= late_deadline {
                stop.store(true, Ordering::Release);
                for h in handles {
                    h.join().expect("reader thread clean");
                }
                panic!("timed out waiting for pinned reads after {reorgs} reorgs");
            }
            std::thread::yield_now();
        }
        stop.store(true, Ordering::Release);
        for h in handles {
            h.join().expect("reader thread clean");
        }
        assert!(reorgs >= 10, "expected multiple reorg cycles, got {reorgs}");
        assert!(late_reads.load(Ordering::Relaxed) >= READERS as u64);
        assert!(
            ok_reads.load(Ordering::Relaxed) >= READERS as u64,
            "expected successful concurrent reads"
        );
        assert_eq!(log.reorg_epoch(), reorgs, "one epoch per reorg");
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
        let pin_a = log.pin();
        pop(&log, 2).unwrap();
        let pin_b = log.pin();
        assert_eq!(log.read_record_at(&pin_a, 3).unwrap(), recs[2]);

        // N22: close() revokes reads AND every write path (append_batch, pop_above, reconcile_to).
        log.close();
        assert!(log.is_closed());
        assert!(matches!(log.read_record(1), Err(StoreError::Closed)));
        // Pins are no way around it, also not to a record that is in memory.
        for (pin, height) in [(&pin_a, 3), (&pin_a, 1), (&pin_b, 1)] {
            assert!(matches!(
                log.read_record_at(pin, height),
                Err(StoreError::Closed)
            ));
        }
        assert!(matches!(log.read_momentum(1), Err(StoreError::Closed)));
        assert!(matches!(log.read_patch(1), Err(StoreError::Closed)));
        assert!(matches!(log.read_rollback(1), Err(StoreError::Closed)));
        assert!(matches!(
            append(&log, &[rec(4, 9)]),
            Err(StoreError::Closed)
        ));
        assert!(matches!(
            log.pop_above(1, log.removed_records()),
            Err(StoreError::Closed)
        ));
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
                // Readers that hold on to the log, each with what it held then.
                let mut pins: Vec<(HeightLogPin, Vec<HeightRecord>)> = Vec::new();
                for step in 0..g.range_usize(1..=12) {
                    if g.bool() {
                        pins.push((log.pin(), model.clone()));
                    }
                    match g.range_u64(0..=5) {
                        0 => {
                            let target = g.range_u64(0..=model.len() as u64);
                            pop(&log, target).map_err(|e| e.to_string())?;
                            model.truncate(target as usize);
                        }
                        1 => {
                            pins.clear();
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
                    for (pin, then) in &pins {
                        for r in then {
                            prop_assert_eq!(
                                &log.read_record_at(pin, r.height)
                                    .map_err(|e| format!("step {step}, pinned: {e}"))?,
                                r
                            );
                        }
                        let tip = then.len() as u64;
                        let same = model.starts_with(then);
                        prop_assert!(!pin.is_in_log(tip) || same);
                    }
                }
                Ok(())
            },
        );
    }
}
