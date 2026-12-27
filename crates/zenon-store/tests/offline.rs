//! What `znnd rollback` needs from the store: it goes back as deep as it is told to
//! ([`VersionedStore::pop_nom_to`]), and takes the chain cache there on its own.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zenon_common::fs_lock::ScratchDir;
use zenon_common::types::{Hash, HashHeight};
use zenon_store::{
    FlushPolicy, FrontierView, HeightLog, HeightLogConfig, MomentumCommitInput, Patch, RedbEngine,
    StateBackend, StateSnapshot, StoreConfig, StoreError, TableId, TableWrite, VersionedStore,
    WriteBatch, FRONTIER_IDENTIFIER_KEY,
};

/// Stores only what it is told to, in segments so small that a rollback removes whole files.
fn config() -> StoreConfig {
    StoreConfig {
        height_log: HeightLogConfig {
            segment_max_bytes: 4000,
        },
        flush_policy: FlushPolicy {
            max_count: usize::MAX,
            max_staged_bytes: usize::MAX,
            max_age: Duration::from_secs(3600),
        },
        ..StoreConfig::default()
    }
}

/// Copies the directory after each commit and before each snapshot, as a crash would leave it.
struct CrashingBackend {
    db: RedbEngine,
    dir: PathBuf,
    copies: Mutex<Option<Vec<ScratchDir>>>,
}

impl CrashingBackend {
    fn crash(&self) {
        if let Some(copies) = self.copies.lock().unwrap().as_mut() {
            copies.push(copy_of(&self.dir));
        }
    }
}

impl StateBackend for CrashingBackend {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        self.crash();
        self.db.snapshot()
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        self.crash();
        let done = self.db.commit_batch(batch);
        self.crash();
        done
    }
}

fn open(dir: &Path) -> (Arc<CrashingBackend>, VersionedStore) {
    let backend = Arc::new(CrashingBackend {
        db: RedbEngine::open(dir, 4 * 1024 * 1024).unwrap(),
        dir: dir.to_path_buf(),
        copies: Mutex::new(None),
    });
    let shared = Arc::clone(&backend) as Arc<dyn StateBackend>;
    let history = Arc::new(HeightLog::open_with(dir, config().height_log).unwrap());
    let store = VersionedStore::from_parts_in_dir(shared, history, Some(dir), config()).unwrap();
    (backend, store)
}

fn copy_of(dir: &Path) -> ScratchDir {
    fn copy(from: &Path, to: &Path) {
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let (from, to) = (entry.path(), to.join(entry.file_name()));
            if from.is_dir() {
                std::fs::create_dir(&to).unwrap();
                copy(&from, &to);
            } else {
                std::fs::copy(&from, to).unwrap();
            }
        }
    }
    let copied = ScratchDir::new("zenon_store_offline_copy").unwrap();
    copy(dir, copied.path());
    copied
}

fn id(height: u64) -> HashHeight {
    HashHeight::new(Hash::new(&height.to_be_bytes()), height)
}

/// Touches every table, and also a key that is written only once.
fn add(store: &mut VersionedStore, height: u64) {
    let text = format!("written at {height}").into_bytes();
    let mut state = Patch::new();
    state.put(b"\x03balance", &text);
    state.put(&[b"\x03at", &height.to_be_bytes()[..]].concat(), &text);
    if height > 1 {
        state.delete(&[b"\x03at", &(height - 1).to_be_bytes()[..]].concat());
    }
    state.put(&[&[0x09], &height.to_be_bytes()[..]].concat(), &[7; 200]);
    let mut cache = Patch::new();
    cache.put(b"\x03plasma", &text);
    cache.put(&[b"\x03at", &height.to_be_bytes()[..]].concat(), &text);
    store
        .stage_momentum(MomentumCommitInput {
            identifier: id(height),
            momentum_proto: format!("momentum {height}").into_bytes(),
            nom_patch: state,
            chain_cache_patch: cache,
            consensus_ops: vec![TableWrite::Put(b"point".to_vec(), text)],
            meta_ops: Vec::new(),
        })
        .unwrap();
}

/// Adds the momentums in pieces, so that the write-once keys are in more than one file.
fn extend(store: &mut VersionedStore, heights: std::ops::RangeInclusive<u64>) {
    for height in heights {
        add(store, height);
        if height % 40 == 0 {
            store.drain().unwrap();
        }
    }
    store.drain().unwrap();
}

fn rows(view: &FrontierView, table: TableId) -> Vec<(Vec<u8>, Vec<u8>)> {
    let rows = view.range(table, &[], &[]).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

/// What `view` says about the chain: the state and every momentum with its patches.
fn chain(view: &FrontierView) -> Vec<String> {
    let records = (0..=view.frontier().height + 1).map(|height| {
        let momentum = view.read_momentum(height).unwrap();
        let patches = [view.read_patch(height), view.read_rollback(height)];
        let patches = patches.map(|patch| patch.unwrap().map(|patch| patch.dump()));
        format!("{height}: {momentum:?} {patches:?}")
    });
    let state = rows(view, TableId::NomState).into_iter();
    let state = state.map(|row| format!("{row:?}"));
    std::iter::once(format!("{:?}", view.frontier()))
        .chain(records)
        .chain(state)
        .collect()
}

fn chain_cache(view: &FrontierView) -> [Vec<(Vec<u8>, Vec<u8>)>; 2] {
    [TableId::ChainCache, TableId::ChainCacheRb].map(|table| rows(view, table))
}

/// Further than the chain cache can go back, which stays where it is until it is taken along.
#[test]
fn the_chain_goes_back_alone_and_the_chain_cache_follows() {
    let dirs = [150, 60, 170].map(|height| {
        let dir = ScratchDir::new("zenon_store_pop_nom").unwrap();
        let (_, mut store) = open(dir.path());
        extend(&mut store, 1..=height);
        (dir, store)
    });
    let [(_dir, mut store), (_, straight), (_dir2, mut ahead)] = dirs;
    let cache = chain_cache(&store.frontier_view());
    let old = store.pinned_staged_view();
    assert!(store.pop_to(49).is_err());
    store.pop_nom_to(60).unwrap();

    assert_eq!(
        chain(&store.frontier_view()),
        chain(&straight.frontier_view())
    );
    assert_eq!(chain_cache(&store.frontier_view()), cache);
    // Nobody reads the store of a command, so nothing of the 90 momentums is kept for readers.
    assert_eq!(store.height_log().removed_bytes(), 0);
    assert!(matches!(
        old.read_momentum(61),
        Err(StoreError::StaleSnapshot)
    ));
    assert!(old.read_momentum(60).unwrap().is_some());

    ahead.pop_nom_to(100).unwrap();
    let before = chain(&ahead.frontier_view());
    ahead.pop_chain_cache(170, 100).unwrap();
    assert_eq!(chain(&ahead.frontier_view()), before);
    let [cache, rollbacks] = chain_cache(&ahead.frontier_view());
    extend(&mut store, 61..=100);
    store.clear_chain_cache().unwrap();
    let frontier = (FRONTIER_IDENTIFIER_KEY.to_vec(), id(100).serialize());
    assert!(cache.contains(&frontier), "{cache:?}");
    assert_eq!(cache.len(), 102);
    let heights = rollbacks.iter().map(|(key, _)| key.clone());
    let expected = (71..=100_u64).map(|height| height.to_be_bytes().to_vec());
    assert!(heights.eq(expected));

    // It is all or nothing.
    let refused = ahead.pop_chain_cache(100, 69).unwrap_err();
    assert!(refused.to_string().contains("height 70 is outside"));
    assert_eq!(chain_cache(&ahead.frontier_view()), [cache, rollbacks]);
    // The next momentums go on from both.
    extend(&mut ahead, 101..=103);
    ahead.pop_to(99).unwrap();
}

/// Whichever step of a rollback a crash follows, the chain is at the old height or at the new one.
#[test]
fn a_crash_leaves_a_chain_that_has_gone_back_or_has_not() {
    let dir = ScratchDir::new("zenon_store_pop_nom_crash").unwrap();
    let (backend, mut store) = open(dir.path());
    extend(&mut store, 1..=90);
    let state = |store: &VersionedStore| {
        let view = store.frontier_view();
        (chain(&view), chain_cache(&view))
    };
    let mut crash = |change: &dyn Fn(&mut VersionedStore)| {
        let before = state(&store);
        *backend.copies.lock().unwrap() = Some(Vec::new());
        change(&mut store);
        let copies = backend.copies.lock().unwrap().take().unwrap();
        let after = state(&store);
        assert_eq!(copies.len(), 3);
        for (step, copy) in copies.iter().enumerate() {
            let (_, mut store) = open(copy.path());
            assert!(
                state(&store)
                    == if step == 0 {
                        before.clone()
                    } else {
                        after.clone()
                    }
            );
            // The same again, whatever was there.
            change(&mut store);
            assert!(state(&store) == after);
        }
    };
    crash(&|store| store.pop_nom_to(50).unwrap());
    crash(&|store| {
        let cache = store.frontier_view();
        let cache = cache.get(TableId::ChainCache, FRONTIER_IDENTIFIER_KEY);
        let cache = HashHeight::deserialize(&cache.unwrap().unwrap()).unwrap();
        store.pop_chain_cache(cache.height, 50).unwrap();
    });
}
