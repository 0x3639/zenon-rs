//! Wallet directory [`Manager`]: opens keyfiles and holds the decrypted [`KeyStore`]s.
//!
//! Port of go-zenon-v1 `internal/wallet/manager.go`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use zenon_common::go_fs::{go_filepath_clean, go_filepath_join, path_error};
use zenon_common::types::Address;

use crate::errors::WalletError;
use crate::keyfile::read_key_file;
use crate::keypair::KeyPair;
use crate::keystore::KeyStore;

/// Opens keyfiles and keeps their [`KeyStore`]s until [`Manager::close`], [`Manager::stop`] or
/// `Drop`, all of which scrub the secrets.
///
/// Not internally synchronized: share it as `Arc<RwLock<Manager>>` (`OWNERSHIP.tsv`).
pub struct Manager {
    dir: String,
    open: BTreeMap<String, KeyStore>,
    stopped: bool,
}

impl Manager {
    /// Creates a manager for the wallet directory `dir`, which need not exist yet.
    #[must_use]
    pub fn new(dir: &str) -> Self {
        Self {
            dir: go_filepath_clean(dir),
            open: BTreeMap::new(),
            stopped: false,
        }
    }

    /// The wallet directory.
    #[must_use]
    pub fn dir(&self) -> &str {
        &self.dir
    }

    /// Paths of the possible keyfiles in the wallet directory, sorted. Leaves out directories,
    /// hidden and temporary files and `~` backups; what the files hold is not looked at.
    pub fn list_key_files(&self) -> Result<Vec<PathBuf>, WalletError> {
        let dir = Path::new(&self.dir);
        let read_error = |err| WalletError::Io(path_error("open", dir, &err));
        let mut paths = Vec::new();
        for entry in fs::read_dir(dir).map_err(read_error)? {
            let entry = entry.map_err(read_error)?;
            let name = entry.file_name();
            let name = name.as_encoded_bytes();
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if !is_dir && !name.starts_with(b".") && !name.ends_with(b"~") {
                // Go's `filepath.Join` has no `./` in front.
                paths.push(match self.dir.as_str() {
                    "." => entry.file_name().into(),
                    _ => entry.path(),
                });
            }
        }
        paths.sort();
        Ok(paths)
    }

    /// A relative path starts at the wallet directory.
    fn resolve(&self, path: &str) -> String {
        if Path::new(path).is_absolute() {
            go_filepath_clean(path)
        } else {
            go_filepath_join(&self.dir, path)
        }
    }

    /// Reads and decrypts the keyfile at `path`, which may be anywhere and may be a symlink, and
    /// keeps the key store open.
    pub fn open(&mut self, path: &str, password: &str) -> Result<&KeyStore, WalletError> {
        if path.is_empty() {
            return Err(WalletError::EmptyKeyFilePath);
        }
        if self.stopped {
            return Err(WalletError::ManagerStopped);
        }
        let path = self.resolve(path);
        let key_store = read_key_file(&path)?.decrypt(password)?;
        self.open.remove(&path);
        Ok(self.open.entry(path).or_insert(key_store))
    }

    /// The key store opened from `path`, if it is still open.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&KeyStore> {
        self.open.get(&self.resolve(path))
    }

    /// Scrubs and forgets the key store opened from `path`; reports whether there was one.
    pub fn close(&mut self, path: &str) -> bool {
        self.open.remove(&self.resolve(path)).is_some()
    }

    /// Searches the open key stores in the order of their paths for `address`; returns its key,
    /// keyfile path and derivation index.
    pub fn find_address(&self, address: Address) -> Result<(KeyPair, &str, u32), WalletError> {
        self.open
            .iter()
            .find_map(|(path, key_store)| {
                let (key, index) = key_store.find_address(address).ok()?;
                Some((key, path.as_str(), index))
            })
            .ok_or(WalletError::AddressNotFound)
    }

    /// Scrubs every open key store and refuses to open more. May be called repeatedly.
    pub fn stop(&mut self) {
        self.stopped = true;
        self.open.clear();
    }
}
