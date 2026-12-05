//! `AtomicSnapFile`: crash-safe whole-file snapshots with a SHA3-256 integrity envelope.
//!
//! Envelope: `b"ZSNP" || version: u32_le || payload_len: u32_le || sha3_256(payload) || payload`.
//! `save` writes a `0600` sibling `.tmp` via `create_new`, `sync_all`s it, atomically renames it
//! over the target, then syncs the parent directory.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use zenon_common::crypto::sha3_256;

use crate::error::StoreError;

pub const SNAP_MAGIC: [u8; 4] = *b"ZSNP";
pub const SNAP_HEADER_LEN: usize = 4 + 4 + 4 + 32;

/// Removes the temp file on drop unless the rename succeeded.
struct TmpGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TmpGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_private(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Fsyncs a directory so a completed `rename`/`create` survives power loss (no-op off Unix).
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Atomic, checksummed snapshot file helpers.
pub struct AtomicSnapFile;

impl AtomicSnapFile {
    /// Builds the on-disk envelope for `payload`.
    pub fn encode(version: u32, payload: &[u8]) -> Result<Vec<u8>, StoreError> {
        let len = u32::try_from(payload.len())
            .map_err(|_| StoreError::InvalidArgument("snapshot payload exceeds 4 GiB".into()))?;
        let mut out = Vec::with_capacity(SNAP_HEADER_LEN + payload.len());
        out.extend_from_slice(&SNAP_MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&sha3_256(payload));
        out.extend_from_slice(payload);
        Ok(out)
    }

    /// Verifies magic, exact length, and SHA3-256, returning `(version, payload)`.
    pub fn decode(bytes: &[u8]) -> Result<(u32, Vec<u8>), StoreError> {
        if bytes.len() < SNAP_HEADER_LEN || bytes[..4] != SNAP_MAGIC {
            return Err(StoreError::corrupt("snapshot: bad magic or short header"));
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes"));
        let len = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")) as usize;
        let payload = &bytes[SNAP_HEADER_LEN..];
        if payload.len() != len {
            return Err(StoreError::corrupt(format!(
                "snapshot: payload length {} != header {len}",
                payload.len()
            )));
        }
        if sha3_256(payload)[..] != bytes[12..44] {
            return Err(StoreError::corrupt("snapshot: sha3-256 mismatch"));
        }
        Ok((version, payload.to_vec()))
    }

    pub fn save(path: &Path, version: u32, payload: &[u8]) -> Result<(), StoreError> {
        let envelope = Self::encode(version, payload)?;
        let name = path.file_name().ok_or_else(|| {
            StoreError::InvalidArgument(format!("not a file path: {}", path.display()))
        })?;
        let mut tmp_name = name.to_os_string();
        tmp_name.push(".tmp");
        let tmp = path.with_file_name(tmp_name);
        let mut file = match create_private(&tmp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // Stale temp file from a crashed save: the target is still intact, so reclaim it.
                fs::remove_file(&tmp)?;
                create_private(&tmp)?
            }
            other => other?,
        };
        let mut guard = TmpGuard {
            path: tmp,
            armed: true,
        };
        file.write_all(&envelope)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&guard.path, path)?;
        guard.armed = false;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        sync_dir(parent)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<(u32, Vec<u8>), StoreError> {
        match fs::read(path) {
            Ok(bytes) => Self::decode(&bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(StoreError::NotFound),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use zenon_common::fs_lock::ScratchDir;
    use zenon_testkit::{check_prop, prop_assert, prop_assert_eq};

    use super::*;

    #[test]
    fn save_load_overwrite_missing_and_stale_tmp() {
        let dir = ScratchDir::new("zenon_store_snap").unwrap();
        let path = dir.path().join("state.snap");
        assert!(matches!(
            AtomicSnapFile::load(&path),
            Err(StoreError::NotFound)
        ));
        AtomicSnapFile::save(&path, 1, b"hello").unwrap();
        assert_eq!(AtomicSnapFile::load(&path).unwrap(), (1, b"hello".to_vec()));
        fs::write(dir.path().join("state.snap.tmp"), b"crashed").unwrap();
        AtomicSnapFile::save(&path, 2, b"").unwrap();
        assert_eq!(AtomicSnapFile::load(&path).unwrap(), (2, Vec::new()));
        assert!(!dir.path().join("state.snap.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn prop_snapshot_tamper_and_truncation_detected() {
        check_prop("prop_snapshot_tamper_and_truncation_detected", |g| {
            let version = g.u32();
            let payload = g.bytes(0..=256);
            let env = AtomicSnapFile::encode(version, &payload).map_err(|e| e.to_string())?;
            prop_assert_eq!(
                AtomicSnapFile::decode(&env).map_err(|e| e.to_string())?,
                (version, payload.clone())
            );
            let cut = g.range_usize(0..=env.len() - 1);
            prop_assert!(matches!(
                AtomicSnapFile::decode(&env[..cut]),
                Err(StoreError::Corrupt(_))
            ));
            let mut flipped = env.clone();
            let i = g.choose_index(env.len());
            flipped[i] ^= 1 << g.range_u64(0..=7);
            // Flipping the version field is undetectable by design (it is caller metadata).
            if !(4..8).contains(&i) {
                prop_assert!(matches!(
                    AtomicSnapFile::decode(&flipped),
                    Err(StoreError::Corrupt(_))
                ));
            }
            Ok(())
        });
    }
}
