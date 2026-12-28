//! The start of a fork, held until the rest makes it longer than the local branch
//! (`reorg_stage.go`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use zenon_common::types::Hash;
use zenon_nom::{decode_detailed_momentum, encode_detailed_momentum, DetailedMomentum};

use super::cache::CachedBlock;
use crate::chain_bridge::MAX_SIDE_CHAIN_ROLLBACK_DEPTH;
use crate::error::ProtocolError;

/// Most memory the held momentums take. The rest goes to a file (`ReorgStageMemBytes`).
pub const STAGE_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Most momentums held. With as many a fork is longer than any branch it may replace.
pub(super) const MAX_STAGED: usize = MAX_SIDE_CHAIN_ROLLBACK_DEPTH as usize + 1;

const FILE_PREFIX: &str = "zenon-reorg-stage-";
const FILE_SUFFIX: &str = ".rlp";

struct Staged {
    hash: Hash,
    height: u64,
    deliverer: Arc<str>,
    bytes: u64,
    place: Place,
}

enum Place {
    Memory(Arc<DetailedMomentum>),
    /// Its encoding, at this offset and of this length in the file.
    File(u64, usize),
}

/// Removed when dropped.
struct SpillFile {
    path: PathBuf,
    file: File,
    end: u64,
}

impl SpillFile {
    fn create(dir: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = dir.join(format!("{FILE_PREFIX}{pid}-{n}{FILE_SUFFIX}"));
            match options.open(&path) {
                Ok(file) => return Ok(Self { path, file, end: 0 }),
                // Left by a crashed process that had the same id.
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<Place> {
        self.file.seek(SeekFrom::Start(self.end))?;
        self.file.write_all(bytes)?;
        let at = self.end;
        self.end += bytes.len() as u64;
        Ok(Place::File(at, bytes.len()))
    }

    fn read(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; len];
        self.file.seek(SeekFrom::Start(at))?;
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Momentums taken from the cache of one session that end at or below the local head.
///
/// Handed over alone they would be refused, since a fork is only taken once it is longer than
/// the local branch. Left in the cache they could fill it before the rest arrives. Everything
/// but the momentum itself stays in memory, so one read back is still held against the peer
/// that delivered it.
pub(super) struct Stage {
    dir: PathBuf,
    max_bytes: u64,
    held: Vec<Staged>,
    /// Memory the held momentums take.
    bytes: u64,
    file: Option<SpillFile>,
}

impl Stage {
    pub(super) fn new(dir: Option<&Path>) -> Self {
        Self {
            dir: dir.map_or_else(std::env::temp_dir, Path::to_path_buf),
            max_bytes: STAGE_MAX_BYTES,
            held: Vec::new(),
            bytes: 0,
            file: None,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.held.len()
    }

    /// Holds `blocks` behind those held already, in the file once memory is used up.
    pub(super) fn add(&mut self, blocks: Vec<CachedBlock>) -> Result<(), ProtocolError> {
        for block in blocks {
            let hash = block.dm.momentum.hash;
            let place = if block.bytes <= self.max_bytes - self.bytes {
                self.bytes += block.bytes;
                Place::Memory(block.dm)
            } else {
                self.spill(&block.dm)
                    .map_err(|err| failed("hold", hash, err))?
            };
            self.held.push(Staged {
                hash,
                height: block.height,
                deliverer: block.deliverer,
                bytes: block.bytes,
                place,
            });
        }
        Ok(())
    }

    fn spill(&mut self, dm: &DetailedMomentum) -> io::Result<Place> {
        let encoded = encode_detailed_momentum(dm).map_err(io::Error::other)?;
        let file = match &mut self.file {
            Some(file) => file,
            none => none.insert(SpillFile::create(&self.dir)?),
        };
        file.append(&encoded)
    }

    /// Takes everything held, in order. The file is gone afterwards.
    pub(super) fn take(&mut self) -> Result<Vec<CachedBlock>, ProtocolError> {
        self.bytes = 0;
        let mut file = self.file.take();
        std::mem::take(&mut self.held)
            .into_iter()
            .map(|staged| {
                let dm = match (staged.place, &mut file) {
                    (Place::Memory(dm), _) => dm,
                    (Place::File(at, len), Some(file)) => load(file, at, len, staged.hash)
                        .map_err(|err| failed("read", staged.hash, err))?,
                    (Place::File(..), None) => {
                        return Err(failed("read", staged.hash, io::ErrorKind::NotFound.into()))
                    }
                };
                Ok(CachedBlock {
                    dm,
                    deliverer: staged.deliverer,
                    height: staged.height,
                    bytes: staged.bytes,
                })
            })
            .collect()
    }

    /// Drops everything held.
    pub(super) fn clear(&mut self) {
        self.held.clear();
        self.bytes = 0;
        self.file = None;
    }
}

fn load(
    file: &mut SpillFile,
    at: u64,
    len: usize,
    hash: Hash,
) -> io::Result<Arc<DetailedMomentum>> {
    let dm = decode_detailed_momentum(&file.read(at, len)?).map_err(io::Error::other)?;
    if dm.momentum.hash != hash {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "it has a different hash",
        ));
    }
    Ok(Arc::new(dm))
}

fn failed(what: &str, hash: Hash, err: io::Error) -> ProtocolError {
    ProtocolError::msg(format!("can't {what} staged momentum {hash}: {err}"))
}

/// Deletes the files a crashed process left in `dir`, which must belong to this node alone.
pub(super) fn remove_stale_files(dir: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    let mut result = Ok(());
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let stale = name
            .to_str()
            .is_some_and(|name| name.starts_with(FILE_PREFIX) && name.ends_with(FILE_SUFFIX));
        if !stale || !entry.file_type()?.is_file() {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => result = Err(err),
            _ => {}
        }
    }
    result
}
