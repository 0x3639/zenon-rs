//! Wallet directory [`Manager`] tracking encrypted [`KeyFile`]s on disk and unlocked
//! [`KeyStore`]s in memory.
//!
//! 1:1 port of Go `wallet/manager.go` following `OWNERSHIP.tsv`.

use std::collections::HashMap;
use std::env;
use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Component, Path, PathBuf};

use zenon_common::logs::targets;

use crate::errors::WalletError;
use crate::keyfile::{read_key_file, KeyFile};
use crate::keystore::KeyStore;

/// Default value filling [`Config::max_search_index`] when unset (`DefaultMaxIndex = 128`).
pub const DEFAULT_MAX_INDEX: u32 = 128;

/// Configuration for [`Manager`], matching Go `wallet.Config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Directory where encrypted key files live. Resolved to an absolute path on [`Manager::start`].
    pub wallet_dir: String,
    /// Retained for configuration compatibility; address searches use the fixed internal bound `128`.
    pub max_search_index: u32,
}

impl Config {
    /// Creates a [`Config`] for `wallet_dir` with `max_search_index = DEFAULT_MAX_INDEX`.
    pub fn new(wallet_dir: impl Into<String>) -> Self {
        Self {
            wallet_dir: wallet_dir.into(),
            max_search_index: DEFAULT_MAX_INDEX,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            wallet_dir: String::new(),
            max_search_index: DEFAULT_MAX_INDEX,
        }
    }
}

/// Manages a wallet directory, indexing known encrypted [`KeyFile`]s and retaining currently
/// unlocked [`KeyStore`]s in memory.
///
/// Mirrors Go `wallet.Manager`: not internally synchronized (wrap in
/// `Arc<parking_lot::RwLock<Manager>>` when shared across node/RPC tasks per `OWNERSHIP.tsv`).
/// All unlocked [`KeyStore`]s are zeroized on [`Manager::lock`], rescan eviction in
/// [`Manager::start`], [`Manager::stop`], and `Drop`.
pub struct Manager {
    config: Config,
    pub(crate) encrypted: HashMap<String, KeyFile>,
    pub(crate) decrypted: HashMap<String, KeyStore>,
}

impl Manager {
    /// Creates a new [`Manager`] for `config`, defaulting `max_search_index` to
    /// [`DEFAULT_MAX_INDEX`] when `0`. Call [`Manager::start`] before use.
    pub fn new(mut config: Config) -> Self {
        if config.max_search_index == 0 {
            config.max_search_index = DEFAULT_MAX_INDEX;
        }
        Self {
            config,
            encrypted: HashMap::new(),
            decrypted: HashMap::new(),
        }
    }

    /// Returns the manager's configuration (including the resolved absolute `wallet_dir`
    /// after [`Manager::start`]).
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Returns the configured wallet directory string.
    pub fn wallet_dir(&self) -> &str {
        &self.config.wallet_dir
    }

    /// Resolves `config.wallet_dir` to an absolute path, ensures the directory exists (mode `0700`
    /// on Unix), scans valid key files into `encrypted`, and re-validates unlocked stores.
    ///
    /// Mirrors Go `Manager.Start`:
    /// - An empty `wallet_dir` resolves to the current working directory.
    /// - Calling `start()` again rescans the directory: any unlocked store whose file is gone,
    ///   unreadable, invalid, or holds different encrypted key material is zeroed and dropped
    ///   with a warning logged.
    pub fn start(&mut self) -> Result<(), WalletError> {
        let abs_dir = resolve_abs_dir(&self.config.wallet_dir)?;
        self.config.wallet_dir = abs_dir;

        create_dir_all_0700(Path::new(&self.config.wallet_dir))?;
        tracing::info!(
            target: targets::WALLET,
            wallet_dir_path = %self.config.wallet_dir,
            "successfully ensured WalletDir exists"
        );

        let key_files = match self.list_entropy_files_in_standard_dir() {
            Ok(files) => files,
            Err(err) => {
                tracing::error!(target: targets::WALLET, err = %err, "wallet start err");
                return Err(err);
            }
        };

        let previous = std::mem::take(&mut self.encrypted);
        self.encrypted = HashMap::with_capacity(key_files.len());
        for kf in key_files {
            self.encrypted.insert(kf.path.clone(), kf);
        }

        let prev_decrypted = std::mem::take(&mut self.decrypted);
        for (path, mut ks) in prev_decrypted {
            let still_matches = match (previous.get(&path), self.encrypted.get(&path)) {
                (Some(old_kf), Some(new_kf)) => old_kf.same_encrypted_key(new_kf),
                _ => false,
            };
            if still_matches {
                self.decrypted.insert(path, ks);
            } else {
                ks.zero();
                tracing::warn!(
                    target: targets::WALLET,
                    path = %path,
                    "locked a key store: its key file is gone, unreadable or changed"
                );
            }
        }

        Ok(())
    }

    /// Zeroes every unlocked [`KeyStore`] and drops all known encrypted and decrypted entries.
    ///
    /// Mirrors Go `Manager.Stop`. Safe to call multiple times or before [`Manager::start`];
    /// calling [`Manager::start`] again restores the manager to usable state.
    pub fn stop(&mut self) {
        for (_, mut ks) in self.decrypted.drain() {
            ks.zero();
        }
        self.encrypted.clear();
    }

    /// Resolves `path` against `wallet_dir`: returns `path` unchanged if already absolute,
    /// otherwise joins it under `wallet_dir` (lexically cleaned, matching Go `filepath.Join`).
    ///
    /// Mirrors Go `Manager.MakePathAbsolut`.
    pub fn make_path_absolute(&self, path: &str) -> String {
        if Path::new(path).is_absolute() {
            path.to_string()
        } else {
            lexical_clean(&Path::new(&self.config.wallet_dir).join(path))
                .to_string_lossy()
                .into_owned()
        }
    }

    /// Returns a deep clone of the known [`KeyFile`] at `path`, resolving `path` against
    /// `wallet_dir` first. Returns [`WalletError::KeyStoreNotFound`] if unknown.
    ///
    /// Mirrors Go `Manager.GetKeyFile`.
    pub fn get_key_file(&self, path: &str) -> Result<KeyFile, WalletError> {
        let abs = self.make_path_absolute(path);
        self.encrypted
            .get(&abs)
            .cloned()
            .ok_or(WalletError::KeyStoreNotFound)
    }

    /// Returns a reference to the unlocked [`KeyStore`] at `path`.
    ///
    /// Returns [`WalletError::KeyStoreNotFound`] if no key file is known for `path`, or
    /// [`WalletError::KeyStoreLocked`] if the key file exists but is currently locked.
    ///
    /// Mirrors Go `Manager.GetKeyStore`.
    pub fn get_key_store(&self, path: &str) -> Result<&KeyStore, WalletError> {
        let abs = self.make_path_absolute(path);
        if !self.encrypted.contains_key(&abs) {
            return Err(WalletError::KeyStoreNotFound);
        }
        self.decrypted.get(&abs).ok_or(WalletError::KeyStoreLocked)
    }

    /// Looks up the [`KeyFile`] at `path` and decrypts it with `password` without retaining
    /// the decrypted [`KeyStore`] inside the manager.
    ///
    /// Mirrors Go `Manager.GetKeyFileAndDecrypt`.
    pub fn get_key_file_and_decrypt(
        &self,
        path: &str,
        password: &str,
    ) -> Result<KeyStore, WalletError> {
        let kf = self.get_key_file(path)?;
        kf.decrypt(password)
    }

    /// Scans `wallet_dir` on disk and returns every valid regular [`KeyFile`] (skipping
    /// directories, symlinks, non-regular entries, dotfiles `.`, backup files `~`, and
    /// unreadable or malformed files), sorted deterministically by filename.
    ///
    /// Mirrors Go `Manager.ListEntropyFilesInStandardDir`.
    pub fn list_entropy_files_in_standard_dir(&self) -> Result<Vec<KeyFile>, WalletError> {
        let mut entries: Vec<fs::DirEntry> = Vec::new();
        for entry_res in fs::read_dir(&self.config.wallet_dir)? {
            entries.push(entry_res?);
        }
        entries.sort_by_key(|e| e.file_name());

        let mut files = Vec::new();
        for entry in entries {
            // Match Go `if file.IsDir() || file.Type() != 0 { continue }`:
            // `DirEntry::file_type` does not follow symlinks, so `is_file()` is true
            // strictly for regular files.
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() {
                continue;
            }

            let file_name = entry.file_name();
            let Some(fn_str) = file_name.to_str() else {
                continue;
            };
            if fn_str.starts_with('.') || fn_str.ends_with('~') {
                continue;
            }

            let abs_file_path = Path::new(&self.config.wallet_dir).join(&file_name);
            if let Ok(kf) = read_key_file(&abs_file_path) {
                files.push(kf);
            }
        }

        Ok(files)
    }

    /// Returns a cloned snapshot of all currently indexed [`KeyFile`]s, sorted by path.
    pub fn list_key_files(&self) -> Vec<KeyFile> {
        let mut out: Vec<KeyFile> = self.encrypted.values().cloned().collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    /// Decrypts the known [`KeyFile`] at `path` using `password` and retains the unlocked
    /// [`KeyStore`] in memory.
    ///
    /// Mirrors Go `Manager.Unlock`.
    pub fn unlock(&mut self, path: &str, password: &str) -> Result<(), WalletError> {
        let abs_path = self.make_path_absolute(path);
        let kf = self.get_key_file(path)?;
        let ks = kf.decrypt(password)?;

        self.encrypted.insert(abs_path.clone(), kf);
        if let Some(mut old) = self.decrypted.insert(abs_path, ks) {
            old.zero();
        }
        Ok(())
    }

    /// Locks the key store at `path`, zeroizing its decrypted secrets and removing it from
    /// the unlocked set. No-op if not currently unlocked.
    ///
    /// Mirrors Go `Manager.Lock`.
    pub fn lock(&mut self, path: &str) {
        let abs_path = self.make_path_absolute(path);
        if let Some(mut ks) = self.decrypted.remove(&abs_path) {
            ks.zero();
        }
    }

    /// Reports whether the key store at `path` is currently unlocked.
    ///
    /// Returns [`WalletError::KeyStoreNotFound`] if no key file is known for `path`.
    ///
    /// Mirrors Go `Manager.IsUnlocked`.
    pub fn is_unlocked(&self, path: &str) -> Result<bool, WalletError> {
        let abs_path = self.make_path_absolute(path);
        if !self.encrypted.contains_key(&abs_path) {
            return Err(WalletError::KeyStoreNotFound);
        }
        Ok(self.decrypted.contains_key(&abs_path))
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Resolves `dir` to a lexically cleaned absolute path matching Go `filepath.Abs`
/// (an empty string resolves to the current working directory).
fn resolve_abs_dir(dir: &str) -> io::Result<String> {
    let raw = if dir.is_empty() {
        env::current_dir()?
    } else {
        let p = Path::new(dir);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            env::current_dir()?.join(p)
        }
    };
    Ok(lexical_clean(&raw).to_string_lossy().into_owned())
}

/// Lexically cleans a path (collapsing `.` and `..` without touching the filesystem),
/// matching Go's `filepath.Clean` on absolute paths.
fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Creates directory and parents with mode `0700` on Unix (matching Go `os.MkdirAll(dir, 0700)`).
fn create_dir_all_0700(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}
