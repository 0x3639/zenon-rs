//! Detection of go-zenon LevelDB databases inside a `zenon-rs` data directory.
//!
//! `zenon-rs` persists `nom/`, `cache/`, `consensus/`, and `network/` with the pure-Rust `fjall`
//! LSM engine (`PORTING.md` storage contract), whose on-disk format is unrelated to the
//! `goleveldb` format go-zenon writes into the same sub-directories. Opening `fjall` on top of a
//! go-zenon directory would silently start a fresh, empty ledger next to the operator's real
//! one, so every store is inspected **before** any `fjall` file is created:
//!
//! - LevelDB files (`MANIFEST-*`, `*.ldb`, or a `CURRENT` file naming a manifest) **without**
//!   `fjall` markers (`version` file / `keyspaces` folder) fail closed with
//!   [`ZenonError::LegacyLevelDbDataDir`].
//! - LevelDB files **alongside** `fjall` markers (a mixed directory) log a prominent warning and
//!   continue, since `fjall` owns the readable state there.

use std::fs;
use std::path::{Path, PathBuf};

use zenon_common::logs::targets;

use crate::zenon::interfaces::ZenonError;

/// Data-directory sub-directories backed by `fjall` in `zenon-rs` (and LevelDB in go-zenon).
pub const STORE_SUBDIRS: &[&str] = &["nom", "cache", "consensus", "network"];

/// What a single store directory contains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreLayout {
    /// Contains go-zenon LevelDB files.
    pub leveldb: bool,
    /// Contains `fjall` database markers.
    pub fjall: bool,
}

/// Inspects `dir` for LevelDB and `fjall` markers without creating anything.
///
/// LevelDB detection deliberately ignores the `LOCK` file and relies on a `CURRENT` file only
/// when it names a `MANIFEST-` file, because on case-insensitive filesystems (macOS default)
/// LevelDB's `CURRENT`/`LOCK` collide with `fjall`'s lowercase `current`/`lock` names.
pub fn inspect_store_dir(dir: &Path) -> std::io::Result<StoreLayout> {
    let mut layout = StoreLayout::default();
    // A missing path or a non-directory holds no database; opening it later reports the
    // real error (e.g. a regular file blocking the store) exactly as before.
    match fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(layout),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(layout),
        Err(err) => return Err(err),
    }
    let entries = fs::read_dir(dir)?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_dir = entry.file_type()?.is_dir();
        if is_dir {
            if name == "keyspaces" {
                layout.fjall = true;
            }
            continue;
        }
        if name == "version" {
            layout.fjall = true;
        } else if name.starts_with("MANIFEST-") || name.ends_with(".ldb") {
            layout.leveldb = true;
        } else if name == "CURRENT" {
            let content = fs::read(entry.path()).unwrap_or_default();
            if content.starts_with(b"MANIFEST-") {
                layout.leveldb = true;
            }
        }
    }
    Ok(layout)
}

/// Checks every store sub-directory of `data_dir` before any `fjall` database is opened.
///
/// Returns [`ZenonError::LegacyLevelDbDataDir`] for go-zenon LevelDB stores without `fjall`
/// markers, and warns (via `tracing::warn!` and stderr) for mixed directories, returning the
/// emitted warnings.
pub fn check_data_dir(data_dir: &Path) -> Result<Vec<String>, ZenonError> {
    let mut legacy: Vec<PathBuf> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for sub in STORE_SUBDIRS {
        let dir = data_dir.join(sub);
        let layout = inspect_store_dir(&dir).map_err(|err| {
            ZenonError::Other(format!("inspect data directory {}: {err}", dir.display()))
        })?;
        match (layout.leveldb, layout.fjall) {
            (true, false) => legacy.push(dir),
            (true, true) => {
                let msg = format!(
                    "WARNING: {} contains both go-zenon LevelDB files and zenon-rs fjall files; \
                     zenon-rs only reads the fjall database and ignores the LevelDB files",
                    dir.display()
                );
                tracing::warn!(target: targets::ZENON, dir = %dir.display(), "{msg}");
                eprintln!("{msg}");
                warnings.push(msg);
            }
            _ => {}
        }
    }
    if legacy.is_empty() {
        return Ok(warnings);
    }
    let dirs = legacy
        .iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let msg = format!(
        "data directory {} contains a go-zenon LevelDB database ({dirs}); zenon-rs stores the \
         ledger with the fjall engine and cannot read go-zenon LevelDB databases. Start zenon-rs \
         with a fresh --data path (and let it sync), or move the go-zenon data directory aside",
        data_dir.display()
    );
    tracing::error!(target: targets::ZENON, data_dir = %data_dir.display(), "{msg}");
    eprintln!("{msg}");
    Err(ZenonError::LegacyLevelDbDataDir(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_leveldb_files(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("CURRENT"), b"MANIFEST-000002\n").unwrap();
        fs::write(dir.join("MANIFEST-000002"), b"\x00manifest").unwrap();
        fs::write(dir.join("000005.ldb"), b"\x00table").unwrap();
        fs::write(dir.join("000006.log"), b"").unwrap();
        fs::write(dir.join("LOG"), b"leveldb log").unwrap();
    }

    fn list_tree(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for entry in walk(dir) {
            out.push(entry.strip_prefix(dir).unwrap().display().to_string());
        }
        out.sort();
        out
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(entries) = fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                out.push(p.clone());
                if p.is_dir() {
                    out.extend(walk(&p));
                }
            }
        }
        out
    }

    #[test]
    fn test_inspect_detects_leveldb_and_fjall_markers() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            inspect_store_dir(&dir.path().join("missing")).unwrap(),
            StoreLayout::default()
        );

        let ldb = dir.path().join("ldb");
        write_leveldb_files(&ldb);
        assert_eq!(
            inspect_store_dir(&ldb).unwrap(),
            StoreLayout {
                leveldb: true,
                fjall: false
            }
        );

        // A CURRENT file that does not name a manifest is not LevelDB evidence on its own
        // (case-insensitive filesystems alias it with fjall's `current`).
        let only_current = dir.path().join("only-current");
        fs::create_dir_all(&only_current).unwrap();
        fs::write(only_current.join("CURRENT"), b"\x01\x02").unwrap();
        assert!(!inspect_store_dir(&only_current).unwrap().leveldb);

        let fj = dir.path().join("fjall");
        fs::create_dir_all(fj.join("keyspaces")).unwrap();
        fs::write(fj.join("version"), b"3").unwrap();
        assert_eq!(
            inspect_store_dir(&fj).unwrap(),
            StoreLayout {
                leveldb: false,
                fjall: true
            }
        );
    }

    #[test]
    fn test_go_leveldb_data_dir_rejected_before_any_fjall_file_is_written() {
        let dir = TempDir::new().unwrap();
        write_leveldb_files(&dir.path().join("nom"));
        let before = list_tree(dir.path());

        let err = check_data_dir(dir.path()).unwrap_err();
        assert!(matches!(err, ZenonError::LegacyLevelDbDataDir(_)), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("go-zenon LevelDB"), "{msg}");
        assert!(msg.contains("fjall"), "{msg}");
        assert!(msg.contains("--data"), "{msg}");
        assert_eq!(list_tree(dir.path()), before, "check must not create files");

        // Full engine construction must fail the same way and write ZERO fjall files.
        let cfg = crate::zenon::ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            genesis_config: Some(zenon_genesis::make_embedded_genesis_config().unwrap()),
            ..crate::zenon::ZenonConfig::default()
        };
        let err = crate::zenon::ZenonImpl::new(cfg)
            .err()
            .expect("must fail closed");
        assert!(matches!(err, ZenonError::LegacyLevelDbDataDir(_)), "{err}");
        assert_eq!(
            list_tree(dir.path()),
            before,
            "no fjall files may be created"
        );
    }

    #[test]
    fn test_each_store_subdir_is_checked() {
        for sub in STORE_SUBDIRS {
            let dir = TempDir::new().unwrap();
            write_leveldb_files(&dir.path().join(sub));
            let err = check_data_dir(dir.path()).unwrap_err();
            assert!(err.to_string().contains(sub), "{sub}: {err}");
        }
    }

    #[test]
    fn test_mixed_dir_warns_and_continues() {
        let dir = TempDir::new().unwrap();
        let consensus = dir.path().join("consensus");
        write_leveldb_files(&consensus);
        fs::create_dir_all(consensus.join("keyspaces")).unwrap();
        fs::write(consensus.join("version"), b"3").unwrap();

        let warnings = check_data_dir(dir.path()).expect("mixed directory continues");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("both go-zenon LevelDB files and zenon-rs fjall files"),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("consensus"), "{warnings:?}");
    }

    #[test]
    fn test_fresh_and_fjall_dirs_pass() {
        let dir = TempDir::new().unwrap();
        assert!(check_data_dir(dir.path()).unwrap().is_empty());
        fs::create_dir_all(dir.path().join("nom/keyspaces")).unwrap();
        fs::write(dir.path().join("nom/version"), b"3").unwrap();
        assert!(check_data_dir(dir.path()).unwrap().is_empty());
    }
}
