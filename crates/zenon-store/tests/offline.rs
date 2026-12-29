//! What `znnd rollback` needs from the store: it looks before it changes anything
//! ([`UnchangedStore`]), goes back as deep as it is told to ([`VersionedStore::pop_nom_to`]),
//! takes the chain cache there on its own, and gives the space back ([`compact_store`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use zenon_common::fs_lock::ScratchDir;
use zenon_common::types::{Hash, HashHeight};
use zenon_store::{
    compact_store, FlushPolicy, FrontierView, HeightLog, HeightLogConfig, MomentumCommitInput,
    Patch, RedbEngine, StateBackend, StateSnapshot, StoreConfig, StoreError, TableId, TableWrite,
    UnchangedStore, VersionedStore, WriteBatch, FRONTIER_IDENTIFIER_KEY,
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

type Files = BTreeMap<PathBuf, (SystemTime, Vec<u8>)>;

/// Every file below `dir`, with what is in it and when it was written.
fn files(dir: &Path) -> Files {
    let mut found = Files::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            let written = path.metadata().unwrap().modified().unwrap();
            let bytes = std::fs::read(&path).unwrap();
            found.insert(path, (written, bytes));
        }
    }
    found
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

fn unchanged(dir: &Path) -> Result<Option<UnchangedStore>, StoreError> {
    UnchangedStore::open(dir, config())
}

/// Also what a crash has left: a database to be repaired, momentums that were not committed, and
/// files that belong to nobody.
#[test]
fn a_store_is_read_without_changing_a_byte() {
    let dir = ScratchDir::new("zenon_store_unchanged").unwrap();
    let (backend, mut store) = open(dir.path());
    extend(&mut store, 1..=90);
    let expected = chain(&store.frontier_view());
    let cache = chain_cache(&store.frontier_view());
    *backend.copies.lock().unwrap() = Some(Vec::new());
    add(&mut store, 91);
    store.drain().unwrap();
    let mut crashed = backend.copies.lock().unwrap().take().unwrap();
    let crashed = crashed.remove(0);
    let next_to = |file: &str| crashed.path().join("write_once").join(file);
    std::fs::write(next_to("run_00000000000000ff.tmp"), b"half a run").unwrap();
    store.pop_to(90).unwrap();
    store.stop().unwrap();
    drop((store, backend));

    let index = |dir: &ScratchDir| dir.path().join("history/heights.idx");
    let [closed, more] = [&dir, &crashed].map(|dir| index(dir).metadata().unwrap().len());
    assert!(more > closed, "{more} {closed}");

    for dir in [&dir, &crashed] {
        let before = files(dir.path());
        let store = unchanged(dir.path()).unwrap().unwrap();
        assert_eq!(store.frontier(), id(90));
        let view = store.view().unwrap();
        assert_eq!(chain(view), expected);
        assert_eq!(chain_cache(view), cache);
        assert_eq!(view.height_log().tip_height(), 90);
        // Nobody else gets at the files meanwhile.
        let other = RedbEngine::open(dir.path(), 4096).err().unwrap();
        assert!(other.to_string().contains("locked"), "{other}");
        drop(store);
        assert!(files(dir.path()) == before);
    }
    // The files that a normal start would have changed.
    let before = files(crashed.path());
    drop(open(crashed.path()));
    assert!(files(crashed.path()) != before);
}

#[test]
fn a_directory_without_a_store_stays_empty() {
    let dir = ScratchDir::new("zenon_store_unchanged_none").unwrap();
    assert!(unchanged(dir.path()).unwrap().is_none());
    assert!(unchanged(&dir.path().join("none")).unwrap().is_none());
    assert!(files(dir.path()).is_empty());

    // A node that was killed in its first moments.
    drop(RedbEngine::open(dir.path(), 4096).unwrap());
    let store = unchanged(dir.path()).unwrap().unwrap();
    assert_eq!(store.frontier(), HashHeight::ZERO);
    drop(store);
    std::fs::write(dir.path().join("state.db"), b"").unwrap();
    let store = unchanged(dir.path()).unwrap().unwrap();
    assert_eq!(store.frontier(), HashHeight::ZERO);
    drop(store);

    std::fs::write(dir.path().join("state.db"), b"no database").unwrap();
    assert!(unchanged(dir.path()).is_err());
    assert_eq!(
        std::fs::read(dir.path().join("state.db")).unwrap(),
        b"no database"
    );
}

/// Whoever has the lock next may change the files.
#[test]
fn nothing_is_read_from_a_store_that_is_closed() {
    let dir = ScratchDir::new("zenon_store_unchanged_closed").unwrap();
    let (backend, mut store) = open(dir.path());
    extend(&mut store, 1..=5);
    store.stop().unwrap();
    drop((store, backend));

    let store = unchanged(dir.path()).unwrap().unwrap();
    let view = store.view().unwrap();
    let mut rows = view.range(TableId::NomState, &[], &[]).unwrap();
    let history = Arc::clone(view.height_log());
    assert!(rows.next().unwrap().is_ok());
    history.read_record(5).unwrap();
    drop(store);
    assert!(matches!(rows.next(), Some(Err(StoreError::Closed))));
    assert!(matches!(history.read_record(5), Err(StoreError::Closed)));
}

/// The history must hold what the database says, and its last momentum must be whole.
#[test]
fn a_store_with_a_damaged_history_is_not_read() {
    let dir = ScratchDir::new("zenon_store_unchanged_damaged").unwrap();
    let (backend, mut store) = open(dir.path());
    extend(&mut store, 1..=5);
    store.stop().unwrap();
    drop((store, backend));
    let index = dir.path().join("history/heights.idx");
    let whole = std::fs::read(&index).unwrap();
    std::fs::write(&index, &whole[..whole.len() - 1]).unwrap();
    let store = unchanged(dir.path()).unwrap().unwrap();
    let refused = store.view().err().unwrap().to_string();
    assert!(refused.contains("tip 4 is behind"), "{refused}");
    std::fs::write(&index, whole).unwrap();
    store.view().unwrap();
    drop(store);

    let segment = dir.path().join("history/seg_000000.dat");
    let mut bytes = std::fs::read(&segment).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(segment, bytes).unwrap();
    let store = unchanged(dir.path()).unwrap().unwrap();
    assert!(matches!(store.view(), Err(StoreError::Corrupt(_))));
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
    ahead.pop_chain_cache(100).unwrap();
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
    let refused = ahead.pop_chain_cache(69).unwrap_err();
    assert!(refused.to_string().contains("height 70 is outside"));
    assert_eq!(chain_cache(&ahead.frontier_view()), [cache, rollbacks]);
    // The next momentums go on from both.
    extend(&mut ahead, 101..=103);
    ahead.pop_to(99).unwrap();
}

/// go-zenon-v1 `VersionedStore.PopTo`.
#[test]
fn a_chain_cache_goes_back_from_its_own_height() {
    let dir = ScratchDir::new("zenon_store_pop_cache").unwrap();
    let (backend, mut store) = open(dir.path());
    extend(&mut store, 1..=5);
    store.pop_chain_cache(1).unwrap();
    let [cache, rollbacks] = chain_cache(&store.frontier_view());
    assert_eq!((cache.len(), rollbacks.len()), (3, 1));

    // Neither above it nor to where it is.
    *backend.copies.lock().unwrap() = Some(Vec::new());
    for height in [2, 5, u64::MAX] {
        let refused = store.pop_chain_cache(height).unwrap_err();
        assert!(
            matches!(refused, StoreError::InvalidArgument(_)),
            "{refused}"
        );
    }
    store.pop_chain_cache(1).unwrap();
    assert!(backend.copies.lock().unwrap().take().unwrap().is_empty());
    assert_eq!(chain_cache(&store.frontier_view()), [cache, rollbacks]);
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
    crash(&|store| store.pop_chain_cache(50).unwrap());
}

#[test]
fn a_compacted_store_is_smaller_and_says_the_same() {
    let dir = ScratchDir::new("zenon_store_compact").unwrap();
    let (backend, mut store) = open(dir.path());
    // Otherwise the store may have done it already. The commits themselves leave a run of this size.
    store.write_once().stop_merging();
    extend(&mut store, 1..=2300);
    store.pop_nom_to(2290).unwrap();
    store.pop_nom_to(300).unwrap();
    let expected = (
        chain(&store.frontier_view()),
        chain_cache(&store.frontier_view()),
    );
    assert!(store.write_once_run_count() > 1);
    store.stop().unwrap();
    drop((store, backend));

    let size = |part: &str| -> usize {
        let files = files(dir.path());
        let of_part = files.iter().filter(|(path, _)| {
            let path = path.strip_prefix(dir.path()).unwrap();
            path.starts_with(part)
        });
        of_part.map(|(_, (_, bytes))| bytes.len()).sum()
    };
    let before = ["state.db", "write_once"].map(size);
    compact_store(dir.path(), config()).unwrap();
    let after = ["state.db", "write_once"].map(size);
    assert!(
        after[0] < before[0] && after[1] < before[1],
        "{before:?} {after:?}"
    );

    let (_, mut store) = open(dir.path());
    let view = store.frontier_view();
    assert!((chain(&view), chain_cache(&view)) == expected);
    assert_eq!(store.write_once_run_count(), 1);
    // Two keys of each momentum that is left, and nothing of the 2,000 others.
    assert_eq!(store.write_once_manifest().runs[0].entry_count, 600);
    extend(&mut store, 301..=310);
    store.stop().unwrap();
    drop(store);

    // Again, and with nothing to do for the write-once files.
    compact_store(dir.path(), config()).unwrap();
    let smallest = size("state.db");
    compact_store(dir.path(), config()).unwrap();
    assert!(size("state.db") <= smallest);
}

#[test]
fn an_empty_store_can_be_compacted() {
    let dir = ScratchDir::new("zenon_store_compact_empty").unwrap();
    let (backend, mut store) = open(dir.path());
    extend(&mut store, 1..=80);
    store.pop_nom_to(0).unwrap();
    store.stop().unwrap();
    drop((store, backend));
    compact_store(dir.path(), config()).unwrap();
    let (_, mut store) = open(dir.path());
    assert_eq!(store.durable_frontier(), HashHeight::ZERO);
    assert!(store.write_once_run_count() <= 1);
    extend(&mut store, 1..=2);
}
