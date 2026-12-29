//! `PeerstoreDir` may name any directory, also the data directory or the one with the wallets. The
//! peer databases of both backends may add files to it, and move their own snapshot aside when it is
//! damaged. Everything else in it, and what lies at the path itself, belongs to the operator:
//! go-zenon-v1 renames nothing (`internal/storage/pebble/db.go`).

use std::any::Any;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use zenon_common::fs_lock::{DirLock, ScratchDir};

use crate::discover::clock::SystemClock;
use crate::discover::database::{NodeDb, NodeDbLimits};
use crate::modern::backend::peerdb::PeerDb;
use crate::peer_error::P2pError;

const LOCK_FILE: &str = "ZENON.LOCK";

struct Store {
    snapshot: &'static str,
    /// Opens the store as the node does. It is closed when the result is dropped.
    open: fn(&Path) -> Result<Box<dyn Any>, P2pError>,
}

static STORES: [Store; 2] = [
    Store {
        snapshot: "nodedb.snap",
        open: |dir| {
            Ok(Box::new(NodeDb::open(
                dir.to_str().unwrap(),
                Arc::new(SystemClock),
                NodeDbLimits::default(),
                &[],
            )?))
        },
    },
    Store {
        snapshot: "peerdb.snap",
        open: |dir| Ok(Box::new(PeerDb::open_or_recover(dir)?)),
    },
];

#[derive(Debug, PartialEq)]
enum Entry {
    File(Vec<u8>),
    Dir,
    Link(PathBuf),
}

type Tree = BTreeMap<PathBuf, Entry>;

/// All that is below `dir`, by path.
fn tree(dir: &Path) -> Tree {
    let mut found = Tree::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            let what = if kind.is_symlink() {
                Entry::Link(fs::read_link(&path).unwrap())
            } else if kind.is_dir() {
                dirs.push(path.clone());
                Entry::Dir
            } else {
                Entry::File(fs::read(&path).unwrap())
            };
            found.insert(path, what);
        }
    }
    found
}

/// Takes the files of `store` in `dir` out of `found`.
fn without_store(mut found: Tree, dir: &Path, store: &Store) -> Tree {
    for name in [LOCK_FILE, store.snapshot] {
        found.remove(&dir.join(name));
    }
    found
}

/// Fills `dir` like a data directory that is also the `PeerstoreDir`, with something that is no
/// snapshot in place of the one of the other store.
fn fill_data_dir(dir: &Path, store: &Store) {
    for sub in ["wallet", "libp2p-peerstore", "network"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
        fs::write(dir.join(sub).join("file"), sub).unwrap();
    }
    for file in ["config.json", "network-private-key", "nodedb.snap.bak"] {
        fs::write(dir.join(file), file).unwrap();
    }
    let other = STORES.iter().find(|other| other.snapshot != store.snapshot);
    fs::write(dir.join(other.unwrap().snapshot), "other").unwrap();
}

#[test]
fn a_store_starts_empty_next_to_other_files() {
    for store in &STORES {
        let root = ScratchDir::new("p2p_peerstore_dir").unwrap();
        let wallets = root.path().join("wallet");
        fs::create_dir(&wallets).unwrap();
        for file in ["producer", ".hidden", "version"] {
            fs::write(wallets.join(file), "key file").unwrap();
        }
        let data = root.path().join("data");
        fill_data_dir(&data, store);
        for dir in [&wallets, &data] {
            let before = tree(root.path());
            for _ in 0..2 {
                drop((store.open)(dir).expect("opens"));
                let after = without_store(tree(root.path()), dir, store);
                assert_eq!(after, before, "{} in {}", store.snapshot, dir.display());
            }
            // For the next directory.
            for name in [LOCK_FILE, store.snapshot] {
                let _ = fs::remove_file(dir.join(name));
            }
        }
    }
}

#[test]
fn only_the_corrupt_snapshot_is_moved_aside() {
    for store in &STORES {
        let root = ScratchDir::new("p2p_peerstore_dir").unwrap();
        let dir = root.path().join("data");
        fill_data_dir(&dir, store);
        let before = tree(root.path());
        for damaged in ["first", "second"] {
            fs::write(dir.join(store.snapshot), damaged).unwrap();
            drop((store.open)(&dir).expect("starts empty"));
            let mut after = without_store(tree(root.path()), &dir, store);
            let prefix = format!("{}.corrupt-", store.snapshot);
            let mut kept = Vec::new();
            after.retain(|path, entry| {
                let name = path.file_name().unwrap().to_string_lossy();
                let aside = name.starts_with(&prefix) && path.parent() == Some(&dir);
                if let (true, Entry::File(bytes)) = (aside, &*entry) {
                    kept.push(String::from_utf8(bytes.clone()).unwrap());
                }
                !aside
            });
            assert_eq!(after, before, "{}", store.snapshot);
            kept.sort();
            let all: &[&str] = if damaged == "first" {
                &["first"]
            } else {
                &["first", "second"]
            };
            assert_eq!(kept, all, "{}", store.snapshot);
        }
    }
}

/// Whoever locks the directory while the snapshot is moved would go on with another store.
#[test]
fn the_directory_stays_locked_while_the_snapshot_is_moved() {
    for store in &STORES {
        let root = ScratchDir::new("p2p_peerstore_dir").unwrap();
        for round in 0..100 {
            let dir = root.path().join(round.to_string());
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(store.snapshot), "damaged").unwrap();
            let opened = AtomicBool::new(false);
            std::thread::scope(|threads| {
                let other = threads.spawn(|| {
                    // Not before the store has locked it.
                    while !dir.join(LOCK_FILE).exists() {
                        std::hint::spin_loop();
                    }
                    while !opened.load(Ordering::SeqCst) {
                        if let Ok(lock) = DirLock::acquire(&dir, LOCK_FILE) {
                            return Some(lock);
                        }
                    }
                    None
                });
                let ours = (store.open)(&dir);
                opened.store(true, Ordering::SeqCst);
                let other = other.join().unwrap();
                assert_ne!(ours.is_ok(), other.is_some(), "round {round}");
            });
        }
    }
}

#[test]
fn a_file_at_the_path_is_an_error() {
    for store in &STORES {
        let root = ScratchDir::new("p2p_peerstore_dir").unwrap();
        let path = root.path().join("network-private-key");
        fs::write(&path, "key").unwrap();
        let before = tree(root.path());
        assert!((store.open)(&path).is_err(), "{}", store.snapshot);
        assert!((store.open)(&path.join("sub")).is_err());
        assert_eq!(tree(root.path()), before, "{}", store.snapshot);
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_at_the_path_is_followed_and_stays() {
    use std::os::unix::fs::symlink;
    for store in &STORES {
        let root = ScratchDir::new("p2p_peerstore_dir").unwrap();
        let volume = root.path().join("volume");
        fill_data_dir(&volume, store);
        fs::write(root.path().join("file"), "file").unwrap();
        for (link, target) in [
            ("to-dir", "volume"),
            ("to-file", "file"),
            ("dangling", "gone"),
        ] {
            symlink(target, root.path().join(link)).unwrap();
        }
        let before = tree(root.path());
        for link in ["to-file", "dangling"] {
            assert!((store.open)(&root.path().join(link)).is_err(), "{link}");
            assert_eq!(tree(root.path()), before, "{} {link}", store.snapshot);
        }

        let link = root.path().join("to-dir");
        drop((store.open)(&link).expect("opens"));
        assert_eq!(without_store(tree(root.path()), &volume, store), before);
        fs::write(volume.join(store.snapshot), "damaged").unwrap();
        drop((store.open)(&link).expect("starts empty"));
        let after = tree(root.path());
        for (path, entry) in &before {
            assert_eq!(after.get(path), Some(entry), "{}", path.display());
        }
        let own = after.keys().filter(|path| !before.contains_key(*path));
        for path in own {
            assert_eq!(path.parent(), Some(&*volume), "{}", path.display());
        }
    }
}
