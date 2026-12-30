//! The full pages of a [`TimestampIndex`](super::TimestampIndex) in a file.
//!
//! They are all in the history as well, but between everything else: a start would have to read
//! 17 GiB for them on Alphanet, instead of 60 MiB.
//!
//! Page `p` is at `p * PAGE_BYTES`: the hash of its last momentum, its first timestamp (`u64` LE),
//! the seconds from there to each of its timestamps (`u32` LE), and the CRC-32C of all that.
//!
//! Nothing relies on the file. A page counts if the chain has the momentum with this hash at the
//! height where the page ends. The hash of a momentum covers its timestamp and the hash of the one
//! before, so then the whole page is of this chain. One that a crash has cut off, or that a rollback
//! has left behind, is read from the history and written again. So nothing waits for the disk.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use zenon_common::types::{Hash, HASH_SIZE};
use zenon_store::height_log::crc32c;

use super::time_index::{TimePage, TIMESTAMP_PAGE_SIZE};

const CRC_AT: usize = HASH_SIZE + 8 + 4 * TIMESTAMP_PAGE_SIZE;
pub(super) const PAGE_BYTES: usize = CRC_AT + 4;

/// The page as it is in the file. `last` is the hash of its last momentum.
pub(super) fn encode(page: &TimePage, last: Hash) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(PAGE_BYTES);
    bytes.extend_from_slice(&last.0);
    bytes.extend_from_slice(&page.first.to_le_bytes());
    for seconds in page.since_first.iter() {
        bytes.extend_from_slice(&seconds.to_le_bytes());
    }
    bytes.extend_from_slice(&crc32c(&bytes).to_le_bytes());
    bytes
}

fn decode(bytes: &[u8], last: Hash) -> Option<TimePage> {
    let (content, crc) = bytes.split_at(CRC_AT);
    let (hash, content) = content.split_at(HASH_SIZE);
    if hash != last.0 || crc != crc32c(&bytes[..CRC_AT]).to_le_bytes() {
        return None;
    }
    let (first, since_first) = content.split_at(8);
    let mut page = TimePage::starting_at(u64::from_le_bytes(first.try_into().ok()?));
    let (since_first, _) = since_first.as_chunks::<4>();
    for (to, from) in page.since_first.iter_mut().zip(since_first) {
        *to = u32::from_le_bytes(*from);
    }
    Some(page)
}

pub(super) struct TimestampFile(PathBuf);

impl TimestampFile {
    pub(super) fn in_dir(dir: &Path) -> Self {
        Self(dir.join("timestamps.dat"))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    /// The page `number`, if it is the one that ends with the momentum `last`.
    pub(super) fn read(&self, number: u64, last: Hash) -> Option<TimePage> {
        let mut file = File::open(&self.0).ok()?;
        file.seek(SeekFrom::Start(number * PAGE_BYTES as u64))
            .ok()?;
        let mut bytes = vec![0; PAGE_BYTES];
        file.read_exact(&mut bytes).ok()?;
        decode(&bytes, last)
    }

    pub(super) fn write(&self, number: u64, page: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.0)?;
        file.seek(SeekFrom::Start(number * PAGE_BYTES as u64))?;
        file.write_all(page)
    }
}
