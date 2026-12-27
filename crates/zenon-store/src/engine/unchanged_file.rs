//! A database file that is read and never written.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::RwLock;

use redb::{BackendError, StorageBackend};

use crate::height_log::pread;

const PAGE: u64 = 4096;

/// The file below a database that has to stay as it is. `redb` writes also to one that is only
/// read: the mark that it is open, and the repair after a crash. All of that stays in memory here.
#[derive(Debug)]
pub(super) struct UnchangedFile {
    file: File,
    changed: RwLock<Changed>,
}

#[derive(Debug)]
struct Changed {
    len: u64,
    /// What follows in the file has been cut off.
    file_len: u64,
    pages: HashMap<u64, Box<[u8]>>,
}

impl Changed {
    fn check(&self, offset: u64, len: usize) -> io::Result<()> {
        match offset.checked_add(len as u64) {
            Some(end) if end <= self.len => Ok(()),
            _ => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

impl UnchangedFile {
    pub(super) fn new(file: File) -> io::Result<Self> {
        let len = file.metadata()?.len();
        Ok(Self {
            file,
            changed: RwLock::new(Changed {
                len,
                file_len: len,
                pages: HashMap::new(),
            }),
        })
    }

    fn read_file(&self, changed: &Changed, offset: u64, out: &mut [u8]) -> io::Result<()> {
        let there = changed.file_len.saturating_sub(offset);
        let there = usize::try_from(there).map_or(out.len(), |there| there.min(out.len()));
        let (there, cut_off) = out.split_at_mut(there);
        cut_off.fill(0);
        pread(&self.file, there, offset)
    }
}

/// Where `len` bytes from `offset` on are: the pages, and for each its bytes in it and in them.
fn pages(offset: u64, len: usize) -> impl Iterator<Item = (u64, usize, std::ops::Range<usize>)> {
    let mut done = 0;
    std::iter::from_fn(move || {
        let at = offset + done as u64;
        let in_page = (at % PAGE) as usize;
        let part = (len - done).min(PAGE as usize - in_page);
        (part > 0).then(|| {
            done += part;
            (at / PAGE, in_page, done - part..done)
        })
    })
}

impl StorageBackend for UnchangedFile {
    fn len(&self) -> Result<u64, BackendError> {
        Ok(self.changed.read().expect("changed pages").len)
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), BackendError> {
        let changed = self.changed.read().expect("changed pages");
        changed.check(offset, out.len())?;
        self.read_file(&changed, offset, out)?;
        if !changed.pages.is_empty() {
            for (page, from, part) in pages(offset, out.len()) {
                if let Some(page) = changed.pages.get(&page) {
                    let len = part.len();
                    out[part].copy_from_slice(&page[from..from + len]);
                }
            }
        }
        Ok(())
    }

    fn set_len(&self, len: u64) -> Result<(), BackendError> {
        let mut changed = self.changed.write().expect("changed pages");
        changed.len = len;
        changed.file_len = changed.file_len.min(len);
        changed.pages.retain(|page, _| page * PAGE < len);
        if let Some(last) = changed.pages.get_mut(&(len / PAGE)) {
            last[(len % PAGE) as usize..].fill(0);
        }
        Ok(())
    }

    fn sync_data(&self) -> Result<(), BackendError> {
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BackendError> {
        let mut changed = self.changed.write().expect("changed pages");
        changed.check(offset, data.len())?;
        for (page, from, part) in pages(offset, data.len()) {
            if !changed.pages.contains_key(&page) {
                let mut old = vec![0; PAGE as usize].into_boxed_slice();
                self.read_file(&changed, page * PAGE, &mut old)?;
                changed.pages.insert(page, old);
            }
            let page = changed.pages.get_mut(&page).expect("the page");
            page[from..from + part.len()].copy_from_slice(&data[part]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use redb::backends::InMemoryBackend;
    use zenon_common::fs_lock::ScratchDir;
    use zenon_testkit::{check_prop_with, prop_assert, prop_assert_eq, PropConfig};

    use super::*;

    #[test]
    fn what_ends_after_the_last_byte_there_can_be_is_refused() {
        let dir = ScratchDir::new("unchanged-file").unwrap();
        let file = File::create_new(dir.path().join("file")).unwrap();
        let file = UnchangedFile::new(file).unwrap();
        file.set_len(u64::MAX).unwrap();
        assert!(file.read(u64::MAX - 2, &mut [0; 3]).is_err());
        assert!(file.write(u64::MAX - 2, &[0; 3]).is_err());
        assert!(file.changed.read().unwrap().pages.is_empty());
    }

    /// Whatever is done to it, it reads like a file that does change, and the file stays.
    #[test]
    fn prop_an_unchanged_file_reads_like_one_that_changes() {
        let dir = ScratchDir::new("unchanged-file").unwrap();
        let path = dir.path().join("file");
        let config = PropConfig::from_env().cases(200);
        check_prop_with(
            "an_unchanged_file_reads_like_one_that_changes",
            config,
            |g| {
                let len = g.range_u64(0..=3 * PAGE);
                let before: Vec<u8> = (0..len).map(|at| (at % 251) as u8).collect();
                std::fs::write(&path, &before).unwrap();
                let unchanged = UnchangedFile::new(File::open(&path).unwrap()).unwrap();
                let model = InMemoryBackend::new();
                model.set_len(len).unwrap();
                model.write(0, &before).unwrap();
                for _ in 0..8 {
                    let len = model.len().unwrap();
                    if g.bool() {
                        let len = g.range_u64(0..=5 * PAGE);
                        unchanged.set_len(len).unwrap();
                        model.set_len(len).unwrap();
                    } else {
                        let from = g.range_u64(0..=len);
                        let data = vec![g.u8(); g.range_u64(0..=len - from) as usize];
                        unchanged.write(from, &data).unwrap();
                        model.write(from, &data).unwrap();
                    }
                    let len = model.len().unwrap();
                    prop_assert_eq!(unchanged.len().unwrap(), len);
                    let from = g.range_u64(0..=len);
                    let mut found = vec![1; g.range_u64(0..=len - from) as usize];
                    let mut want = vec![2; found.len()];
                    unchanged.read(from, &mut found).unwrap();
                    model.read(from, &mut want).unwrap();
                    prop_assert_eq!(found, want);
                    prop_assert!(unchanged.read(len, &mut [0]).is_err());
                    prop_assert!(unchanged.write(len, &[0]).is_err());
                }
                prop_assert_eq!(std::fs::read(&path).unwrap(), before);
                Ok(())
            },
        );
    }
}
