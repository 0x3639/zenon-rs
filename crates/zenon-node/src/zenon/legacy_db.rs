//! Detection of databases zenon-rs v2 cannot read inside a data directory.
//!
//! zenon-rs v2 keeps the whole ledger (chain, cache and consensus tables) in one `zenon-store`
//! under `<DataDir>/nom` (`state.db` + `history/` + `write_once/`). Two older layouts share
//! the same directory names but are unreadable by v2:
//!
//! - those of a Go node, go-zenon LevelDB or go-zenon-v1 Pebble (`MANIFEST-*`, `*.ldb`, or a
//!   `CURRENT` file naming a manifest), in `nom/`, `cache/`, `consensus/` or `network/`;
//! - zenon-rs v1 `fjall` databases (`keyspaces/` folder, `version` marker) in the same
//!   sub-directories.
//!
//! Opening the v2 store on top of either would silently start a fresh, empty ledger next to the
//! operator's real one, so [`check_data_dir`] runs **before** any store file is created:
//!
//! - legacy files without a v2 store fail closed with [`ZenonError::LegacyDataDir`];
//! - legacy files next to an existing v2 store (`nom/state.db`) log a prominent warning and
//!   continue, since the v2 store owns the readable state there.

use std::fs;
use std::path::{Path, PathBuf};

use zenon_common::logs::targets;
use zenon_common::{zerror, zwarn};

use crate::zenon::config::STORE_DIR_NAME;
use crate::zenon::interfaces::ZenonError;

/// Data-directory sub-directories that hold the stores of a Go node or of zenon-rs v1.
pub const STORE_SUBDIRS: &[&str] = &["nom", "cache", "consensus", "network"];

/// File name of the v2 `redb` state database inside `<DataDir>/nom`.
pub const V2_STATE_DB_FILE: &str = "state.db";

/// What a single store directory contains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreLayout {
    /// Contains the LevelDB files of go-zenon, or the Pebble files of go-zenon-v1.
    pub leveldb: bool,
    /// Contains zenon-rs v1 `fjall` database markers.
    pub fjall: bool,
    /// Contains a zenon-rs v2 `zenon-store` state database.
    pub v2: bool,
}

impl StoreLayout {
    /// Whether the directory holds a database v2 cannot read.
    #[must_use]
    pub fn is_legacy(&self) -> bool {
        self.leveldb || self.fjall
    }

    fn describe(&self) -> &'static str {
        match (self.leveldb, self.fjall) {
            (true, true) => "files of a Go node and of zenon-rs v1",
            (true, false) => "files of a Go node",
            _ => "files of zenon-rs v1",
        }
    }
}

/// Inspects `dir` for LevelDB, v1 `fjall` and v2 store markers without creating anything.
///
/// LevelDB detection deliberately ignores the `LOCK` file and relies on a `CURRENT` file only
/// when it names a `MANIFEST-` file, because on case-insensitive filesystems (macOS default)
/// LevelDB's `CURRENT`/`LOCK` collide with `fjall`'s lowercase `current`/`lock` names.
pub fn inspect_store_dir(dir: &Path) -> std::io::Result<StoreLayout> {
    let mut layout = StoreLayout::default();
    // A missing path or a non-directory holds no database; opening it later reports the
    // real error (e.g. a regular file blocking the store).
    match fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(layout),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(layout),
        Err(err) => return Err(err),
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type()?.is_dir() {
            if name == "keyspaces" {
                layout.fjall = true;
            }
            continue;
        }
        if name == "version" {
            layout.fjall = true;
        } else if name == V2_STATE_DB_FILE {
            layout.v2 = true;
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

/// Checks every store sub-directory of `data_dir` before the v2 store is opened.
///
/// Returns [`ZenonError::LegacyDataDir`] for the stores of a Go node or of zenon-rs v1
/// when no v2 store exists yet, and warns (log + stderr) when such files sit next to an existing
/// v2 store, returning the emitted warnings.
pub fn check_data_dir(data_dir: &Path) -> Result<Vec<String>, ZenonError> {
    let inspect = |dir: &Path| {
        inspect_store_dir(dir).map_err(|err| {
            ZenonError::Other(format!("inspect data directory {}: {err}", dir.display()))
        })
    };
    let v2_present = inspect(&data_dir.join(STORE_DIR_NAME))?.v2;

    let mut legacy: Vec<(PathBuf, StoreLayout)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for sub in STORE_SUBDIRS {
        let dir = data_dir.join(sub);
        let layout = inspect(&dir)?;
        if !layout.is_legacy() {
            continue;
        }
        if v2_present {
            let msg = format!(
                "WARNING: {} contains {} next to the zenon-rs v2 store; zenon-rs only reads \
                 {}/{V2_STATE_DB_FILE} and ignores the legacy files",
                dir.display(),
                layout.describe(),
                data_dir.join(STORE_DIR_NAME).display(),
            );
            zwarn!(target: targets::ZENON, dir = %dir.display(), &msg);
            warnings.push(msg);
        } else {
            legacy.push((dir, layout));
        }
    }
    if legacy.is_empty() {
        return Ok(warnings);
    }
    let dirs = legacy
        .iter()
        .map(|(d, l)| format!("{} ({})", d.display(), l.describe()))
        .collect::<Vec<_>>()
        .join(", ");
    let msg = format!(
        "data directory {} contains a database zenon-rs cannot read: {dirs}. zenon-rs v2 stores \
         the ledger in zenon-store ({STORE_DIR_NAME}/{V2_STATE_DB_FILE}) and cannot read that of \
         go-zenon-v1, go-zenon or zenon-rs v1. Start zenon-rs with a fresh --data path (and let \
         it sync), or move the old data directory aside",
        data_dir.display()
    );
    zerror!(target: targets::ZENON, data_dir = %data_dir.display(), &msg);
    Err(ZenonError::LegacyDataDir(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenon_common::fs_lock::ScratchDir;

    fn scratch() -> ScratchDir {
        ScratchDir::new("zenon-node-legacy-db").unwrap()
    }

    fn write_leveldb_files(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("CURRENT"), b"MANIFEST-000002\n").unwrap();
        fs::write(dir.join("MANIFEST-000002"), b"\x00manifest").unwrap();
        fs::write(dir.join("000005.ldb"), b"\x00table").unwrap();
        fs::write(dir.join("000006.log"), b"").unwrap();
        fs::write(dir.join("LOG"), b"leveldb log").unwrap();
    }

    fn write_fjall_files(dir: &Path) {
        fs::create_dir_all(dir.join("keyspaces/0")).unwrap();
        fs::write(dir.join("version"), b"FJL\x03").unwrap();
        fs::write(dir.join("lock"), b"").unwrap();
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
        let dir = scratch();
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
                fjall: false,
                v2: false,
            }
        );

        // A CURRENT file that does not name a manifest is not LevelDB evidence on its own
        // (case-insensitive filesystems alias it with fjall's `current`).
        let only_current = dir.path().join("only-current");
        fs::create_dir_all(&only_current).unwrap();
        fs::write(only_current.join("CURRENT"), b"\x01\x02").unwrap();
        assert!(!inspect_store_dir(&only_current).unwrap().leveldb);

        let fj = dir.path().join("fjall");
        write_fjall_files(&fj);
        assert_eq!(
            inspect_store_dir(&fj).unwrap(),
            StoreLayout {
                leveldb: false,
                fjall: true,
                v2: false,
            }
        );

        let v2 = dir.path().join("v2");
        fs::create_dir_all(v2.join("history")).unwrap();
        fs::write(v2.join(V2_STATE_DB_FILE), b"redb").unwrap();
        assert_eq!(
            inspect_store_dir(&v2).unwrap(),
            StoreLayout {
                leveldb: false,
                fjall: false,
                v2: true,
            }
        );
    }

    #[test]
    fn test_go_leveldb_data_dir_rejected_before_any_fjall_file_is_written() {
        let dir = scratch();
        write_leveldb_files(&dir.path().join("nom"));
        let before = list_tree(dir.path());

        let err = check_data_dir(dir.path()).unwrap_err();
        assert!(matches!(err, ZenonError::LegacyDataDir(_)), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("(files of a Go node)"), "{msg}");
        assert!(
            msg.contains("go-zenon-v1, go-zenon or zenon-rs v1"),
            "{msg}"
        );
        assert!(msg.contains("--data"), "{msg}");
        assert_eq!(list_tree(dir.path()), before, "check must not create files");

        // Full engine construction must fail the same way and write ZERO store files.
        let cfg = crate::zenon::ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            ..crate::zenon::ZenonConfig::default()
        };
        let err = crate::zenon::ZenonImpl::new(cfg)
            .err()
            .expect("must fail closed");
        assert!(matches!(err, ZenonError::LegacyDataDir(_)), "{err}");
        assert_eq!(
            list_tree(dir.path()),
            before,
            "no store files may be created"
        );
    }

    /// The files that go-zenon-v1 `5bc3368` leaves in `nom/`. It has the same default directory.
    #[test]
    fn a_data_dir_of_go_zenon_v1_is_refused() {
        let dir = scratch();
        let nom = dir.path().join("nom");
        fs::create_dir_all(&nom).unwrap();
        for name in [
            "000004.sst",
            "000005.log",
            "LOCK",
            "MANIFEST-000001",
            "OPTIONS-000003",
            "marker.format-version.000012.013",
            "marker.manifest.000001.MANIFEST-000001",
        ] {
            fs::write(nom.join(name), b"pebble").unwrap();
        }
        let before = list_tree(dir.path());

        let err = check_data_dir(dir.path()).unwrap_err().to_string();
        assert!(err.contains("nom (files of a Go node)"), "{err}");
        assert_eq!(list_tree(dir.path()), before, "check must not create files");
    }

    #[test]
    fn test_v1_fjall_data_dir_rejected_before_any_store_file_is_written() {
        let dir = scratch();
        for sub in ["nom", "cache", "consensus"] {
            write_fjall_files(&dir.path().join(sub));
        }
        let before = list_tree(dir.path());

        let err = check_data_dir(dir.path()).unwrap_err();
        assert!(matches!(err, ZenonError::LegacyDataDir(_)), "{err}");
        let msg = err.to_string();
        assert!(msg.contains("(files of zenon-rs v1)"), "{msg}");
        for sub in ["nom", "cache", "consensus"] {
            assert!(msg.contains(sub), "{sub}: {msg}");
        }
        assert!(msg.contains("--data"), "{msg}");
        assert_eq!(list_tree(dir.path()), before, "check must not create files");

        let cfg = crate::zenon::ZenonConfig {
            data_dir: dir.path().to_path_buf(),
            ..crate::zenon::ZenonConfig::default()
        };
        let err = crate::zenon::ZenonImpl::new(cfg)
            .err()
            .expect("must fail closed");
        assert!(matches!(err, ZenonError::LegacyDataDir(_)), "{err}");
        assert_eq!(
            list_tree(dir.path()),
            before,
            "no store files may be created"
        );
    }

    #[test]
    fn test_each_store_subdir_is_checked() {
        for sub in STORE_SUBDIRS {
            let dir = scratch();
            write_leveldb_files(&dir.path().join(sub));
            let err = check_data_dir(dir.path()).unwrap_err();
            assert!(err.to_string().contains(sub), "{sub}: {err}");

            let dir = scratch();
            write_fjall_files(&dir.path().join(sub));
            let err = check_data_dir(dir.path()).unwrap_err();
            assert!(err.to_string().contains(sub), "{sub}: {err}");
        }
    }

    #[test]
    fn test_mixed_dir_warns_and_continues() {
        let dir = scratch();
        let nom = dir.path().join("nom");
        fs::create_dir_all(&nom).unwrap();
        fs::write(nom.join(V2_STATE_DB_FILE), b"redb").unwrap();
        let consensus = dir.path().join("consensus");
        write_leveldb_files(&consensus);
        write_fjall_files(&consensus);

        let warnings = check_data_dir(dir.path()).expect("mixed directory continues");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0]
                .contains("files of a Go node and of zenon-rs v1 next to the zenon-rs v2 store"),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("consensus"), "{warnings:?}");
    }

    #[test]
    fn test_fresh_and_v2_store_dirs_pass() {
        let dir = scratch();
        assert!(check_data_dir(dir.path()).unwrap().is_empty());
        fs::create_dir_all(dir.path().join("nom/history")).unwrap();
        fs::write(dir.path().join("nom").join(V2_STATE_DB_FILE), b"redb").unwrap();
        assert!(check_data_dir(dir.path()).unwrap().is_empty());
    }
}
