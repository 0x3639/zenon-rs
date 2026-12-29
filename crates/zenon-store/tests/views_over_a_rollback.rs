//! A view of the store answers every read as it did when it was taken, whatever the store does
//! afterwards. go-zenon-v1 (`VersionedStore.AcquireView`, `internal/storage/versioned.go`) gets
//! that from the snapshots of its database, which hold the momentums and patches too. Here those
//! are in the `HeightLog`, where a rollback removes them, so these tests look at a rollback from
//! all sides: before, between its steps, after it, and with another branch in its place.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zenon_common::fs_lock::ScratchDir;
use zenon_common::types::{Hash, HashHeight};
use zenon_store::{
    entry_by_height_key, FlushPolicy, HeightLog, HeightLogConfig, HistoricalStepper,
    HistoricalView, MomentumCommitInput, Patch, PinnedStagedView, RedbEngine, RollbackCache,
    StateBackend, StateSnapshot, StoreConfig, StoreError, TableId, TableWrite, VersionedStore,
    WriteBatch,
};

const TABLES: [TableId; 5] = [
    TableId::NomState,
    TableId::NomMeta,
    TableId::ChainCache,
    TableId::ChainCacheRb,
    TableId::Consensus,
];

/// The database of the store, with something to do before and after each commit and before each
/// snapshot. `pop_to` commits, cuts the `HeightLog`, takes a snapshot and then shows the new view.
struct WatchedBackend {
    db: RedbEngine,
    watch: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

impl WatchedBackend {
    fn look(&self) {
        if let Some(watch) = self.watch.lock().unwrap().as_mut() {
            watch();
        }
    }
}

impl StateBackend for WatchedBackend {
    fn snapshot(&self) -> Result<Arc<dyn StateSnapshot>, StoreError> {
        self.look();
        self.db.snapshot()
    }

    fn commit_batch(&self, batch: WriteBatch) -> Result<u64, StoreError> {
        self.look();
        let done = self.db.commit_batch(batch);
        self.look();
        done
    }
}

/// Stores only what it is told to, in segments so small that a rollback removes whole files.
fn config() -> StoreConfig {
    StoreConfig {
        height_log: HeightLogConfig {
            segment_max_bytes: 700,
        },
        flush_policy: FlushPolicy {
            max_count: usize::MAX,
            max_staged_bytes: usize::MAX,
            max_age: Duration::from_secs(3600),
        },
        ..StoreConfig::default()
    }
}

fn open(dir: &ScratchDir) -> (Arc<WatchedBackend>, VersionedStore) {
    open_at(dir.path())
}

fn open_at(dir: &Path) -> (Arc<WatchedBackend>, VersionedStore) {
    let backend = Arc::new(WatchedBackend {
        db: RedbEngine::open(dir, 4 * 1024 * 1024).unwrap(),
        watch: Mutex::new(None),
    });
    let height_log = Arc::new(HeightLog::open_with(dir, config().height_log).unwrap());
    let store = VersionedStore::from_parts_in_dir(
        Arc::clone(&backend) as Arc<dyn StateBackend>,
        height_log,
        Some(dir),
        config(),
    )
    .unwrap();
    (backend, store)
}

fn id(height: u64, branch: u64) -> HashHeight {
    let mut hash = [0; 32];
    hash[..8].copy_from_slice(&height.to_be_bytes());
    hash[8..16].copy_from_slice(&branch.to_be_bytes());
    HashHeight::new(Hash::from(hash), height)
}

fn momentum(height: u64, branch: u64) -> Vec<u8> {
    format!("momentum {height} of branch {branch}").into_bytes()
}

/// Puts one momentum on top that touches every table, also the keys that are written only once.
fn add(store: &mut VersionedStore, height: u64, branch: u64) {
    let text = format!("{height} on {branch}").into_bytes();
    let mut state = Patch::new();
    state.put(b"balance", &text);
    state.put(
        &[b"height ".as_slice(), &height.to_be_bytes()].concat(),
        &text,
    );
    state.delete(&[b"height ".as_slice(), &(height - 1).to_be_bytes()].concat());
    state.put(
        &[&[0x09][..], &branch.to_be_bytes(), &height.to_be_bytes()].concat(),
        &text,
    );
    let mut cache = Patch::new();
    cache.put(b"plasma", &text);
    store
        .stage_momentum(MomentumCommitInput {
            identifier: id(height, branch),
            momentum_proto: momentum(height, branch),
            nom_patch: state,
            chain_cache_patch: cache,
            consensus_ops: vec![TableWrite::Put(b"point".to_vec(), text)],
            meta_ops: Vec::new(),
        })
        .unwrap();
}

fn add_all(store: &mut VersionedStore, heights: std::ops::RangeInclusive<u64>, branch: u64) {
    for height in heights {
        add(store, height, branch);
    }
}

fn said<T: std::fmt::Debug>(answer: Result<T, StoreError>) -> String {
    answer.map_or_else(
        |err| format!("error: {err}"),
        |value| format!("{value:02x?}"),
    )
}

/// All that `past` says about the state at `height`.
fn state(height: u64, past: Result<HistoricalView, StoreError>) -> String {
    said(past.and_then(|past| {
        let all: Vec<_> = past
            .range(TableId::NomState, &[], &[])?
            .collect::<Result<_, _>>()?;
        Ok((
            past.get(TableId::NomState, &entry_by_height_key(height))?,
            all,
        ))
    }))
}

/// Every answer a view can give, one per line: each table forwards and backwards, what the
/// `HeightLog` holds for each height, and the state at each height below, also on a walk down.
fn everything(view: &Arc<PinnedStagedView>, cache: &RollbackCache) -> Vec<String> {
    let top = view.frontier().height;
    let mut lines = vec![format!("frontier {:?}", view.frontier())];
    for height in 0..=top + 1 {
        let dump = |patch: Option<Patch>| patch.map(|patch| patch.dump());
        lines.push(format!(
            "momentum {height}: {}",
            said(view.read_momentum(height))
        ));
        lines.push(format!(
            "patch {height}: {}",
            said(view.read_patch(height).map(dump))
        ));
        lines.push(format!(
            "rollback {height}: {}",
            said(view.read_rollback(height).map(dump))
        ));
        let entry = view.get(TableId::NomState, &entry_by_height_key(height));
        lines.push(format!("entry {height}: {}", said(entry)));
    }
    for table in TABLES {
        let all = |view: &PinnedStagedView| view.range(table, &[], &[]);
        let forwards = all(view).and_then(|iter| iter.collect::<Result<Vec<_>, _>>());
        let backwards = all(view).and_then(|iter| iter.rev().collect::<Result<Vec<_>, _>>());
        lines.push(format!("{table:?}: {}", said(forwards)));
        lines.push(format!("{table:?} backwards: {}", said(backwards)));
    }
    let first = lines.len();
    for height in 0..=top {
        let past = state(height, view.historical_view(height, cache));
        lines.push(format!("state at {height}: {past}"));
    }
    let mut walk = HistoricalStepper::new(Arc::clone(view));
    for height in (0..=top).rev() {
        let walked = state(height, walk.step_to(height));
        let apart = &lines[first + height as usize];
        assert_eq!(format!("state at {height}: {walked}"), *apart);
    }
    lines
}

/// Fails on the first answers that differ, not with two walls of text.
fn assert_same(when: &str, now: &[String], then: &[String]) {
    let changed: Vec<_> = now
        .iter()
        .zip(then)
        .filter(|(now, then)| now != then)
        .map(|(now, then)| format!("\n  now  {now:.120}\n  then {then:.120}"))
        .collect();
    assert!(
        changed.is_empty() && now.len() == then.len(),
        "{when}: {} of {} answers changed:{}",
        changed.len(),
        then.len(),
        changed[..changed.len().min(3)].concat()
    );
}

/// Takes a view, on disk altogether or with its last momentums still in memory, and rolls back
/// below it, twice with another branch in between and once more far below.
fn an_old_view_stays_the_same(on_disk: bool) {
    let dir = ScratchDir::new("zenon_store_old_view").unwrap();
    let (_, mut store) = open(&dir);
    let cache = store.rollback_cache();
    add_all(&mut store, 1..=6, 1);
    store.drain().unwrap();
    add_all(&mut store, 7..=9, 1);
    if on_disk {
        store.drain().unwrap();
    }

    let first = store.pinned_staged_view();
    let then = everything(&first, &cache);
    assert!(
        !then.iter().any(|line| line.contains("error")),
        "the view must answer everything to begin with"
    );

    // One height at a time, as the chain does it.
    for target in (4..=8).rev() {
        store.pop_to(target).unwrap();
        assert_same(
            &format!("rolled back to {target}"),
            &everything(&first, &cache),
            &then,
        );
    }
    let shorter = store.pinned_staged_view();
    let shorter_then = everything(&shorter, &cache);

    add_all(&mut store, 5..=9, 2);
    store.drain().unwrap();
    let second = store.pinned_staged_view();
    let second_then = everything(&second, &cache);
    assert_same("another branch", &everything(&first, &cache), &then);

    // Below where the first one went, in one step.
    store.pop_to(2).unwrap();
    add_all(&mut store, 3..=10, 3);
    store.drain().unwrap();
    let third = store.pinned_staged_view();
    let third_then = everything(&third, &cache);
    for _ in 0..2 {
        assert_same("the first branch", &everything(&first, &cache), &then);
        assert_same("its rest", &everything(&shorter, &cache), &shorter_then);
        assert_same(
            "the second branch",
            &everything(&second, &cache),
            &second_then,
        );
        assert_same("the third branch", &everything(&third, &cache), &third_then);
    }

    // The three hold different momentums at the same height.
    for (view, branch) in [(&first, 1), (&second, 2), (&third, 3)] {
        assert_eq!(view.read_momentum(6).unwrap(), Some(momentum(6, branch)));
    }

    // A closed store answers nobody, also not with what it kept in memory.
    store.stop().unwrap();
    for height in [1, 6, 9] {
        assert!(matches!(
            first.read_momentum(height),
            Err(StoreError::Closed)
        ));
        assert!(matches!(first.read_patch(height), Err(StoreError::Closed)));
        assert!(matches!(
            first.read_rollback(height),
            Err(StoreError::Closed)
        ));
    }
}

#[test]
fn a_view_on_disk_answers_the_same_after_rollbacks() {
    an_old_view_stays_the_same(true);
}

#[test]
fn a_view_with_staged_momentums_answers_the_same_after_rollbacks() {
    an_old_view_stays_the_same(false);
}

/// The caches that views share for the state at earlier heights hold one branch. They must give
/// nothing to a view of another one, and take nothing from it.
#[test]
fn old_and_new_views_do_not_share_what_differs_between_their_branches() {
    let dir = ScratchDir::new("zenon_store_old_view_cache").unwrap();
    let (_, mut store) = open(&dir);
    let cache = store.rollback_cache();
    add_all(&mut store, 1..=9, 1);
    store.drain().unwrap();
    let old = store.pinned_staged_view();
    store.pop_to(4).unwrap();
    add_all(&mut store, 5..=9, 2);
    store.drain().unwrap();
    let new = store.pinned_staged_view();

    let balance = |view: &Arc<PinnedStagedView>, height, cache: &RollbackCache| {
        let past = view.historical_view(height, cache).unwrap();
        String::from_utf8(past.get(TableId::NomState, b"balance").unwrap().unwrap()).unwrap()
    };
    for order in [[(&old, 1), (&new, 2)], [(&new, 2), (&old, 1)]] {
        cache.purge();
        for _ in 0..2 {
            for (view, branch) in order {
                for height in 5..=9 {
                    assert_eq!(
                        balance(view, height, &cache),
                        format!("{height} on {branch}")
                    );
                }
                assert_eq!(balance(view, 3, &cache), "3 on 1");
            }
        }
    }
    // The new view does use them.
    assert!(cache.l1_len() > 0 && cache.l2_len() > 0);
}

/// Whatever the order, also up again, and with none of it in the caches, which are for those who look
/// at single heights.
#[test]
fn a_walk_over_a_view_finds_the_states_of_single_heights() {
    for on_disk in [true, false] {
        let dir = ScratchDir::new("zenon_store_walk").unwrap();
        let (_, mut store) = open(&dir);
        let cache = store.rollback_cache();
        add_all(&mut store, 1..=6, 1);
        store.drain().unwrap();
        add_all(&mut store, 7..=9, 1);
        if on_disk {
            store.drain().unwrap();
        }
        let view = store.pinned_staged_view();
        let apart = |height| state(height, view.historical_view(height, &RollbackCache::new()));

        let mut walk = HistoricalStepper::new(Arc::clone(&view));
        for height in [9, 8, 8, 5, 2, 7, 1, 0, 1, 9] {
            assert_eq!(state(height, walk.step_to(height)), apart(height));
        }
        // A state that somebody keeps does not go down with the walk.
        let kept = walk.step_to(8).unwrap();
        walk.step_to(3).unwrap();
        assert_eq!(state(8, Ok(kept)), apart(8));
        assert_eq!((cache.l1_len(), cache.l2_len()), (0, 0));

        assert!(matches!(
            walk.step_to(10),
            Err(StoreError::InvalidArgument(_))
        ));
        store.stop().unwrap();
        for height in [0, 3, 9] {
            assert!(matches!(walk.step_to(height), Err(StoreError::Closed)));
        }
    }
}

/// Between any two steps of a rollback, whoever takes a view gets all of the old state, and
/// afterwards all of the new one. Views from before read on all the time.
#[test]
fn a_view_taken_during_a_rollback_is_the_old_one() {
    let dir = ScratchDir::new("zenon_store_view_during").unwrap();
    let (backend, mut store) = open(&dir);
    let cache = store.rollback_cache();
    add_all(&mut store, 1..=9, 1);
    store.drain().unwrap();
    let old = store.pinned_staged_view();
    let then = everything(&old, &cache);

    let steps = Arc::new(AtomicUsize::new(0));
    *backend.watch.lock().unwrap() = Some(Box::new({
        let (steps, then, cache) = (Arc::clone(&steps), then.clone(), Arc::clone(&cache));
        let (shown, durable) = (store.shared_staged_view(), store.shared_frontier_view());
        move || {
            let step = steps.fetch_add(1, Ordering::Relaxed);
            let taken = shown.load();
            assert_same(&format!("step {step}"), &everything(&taken, &cache), &then);
            assert_eq!(
                durable.load().read_momentum(9).unwrap(),
                Some(momentum(9, 1))
            );
            assert_same(
                &format!("step {step}, old view"),
                &everything(&old, &cache),
                &then,
            );
        }
    }));
    store.pop_to(5).unwrap();
    *backend.watch.lock().unwrap() = None;
    assert_eq!(
        steps.load(Ordering::Relaxed),
        3,
        "looked before and after the commit, and after the cut"
    );

    let new = store.pinned_staged_view();
    assert_eq!(new.frontier(), id(5, 1));
    let now = everything(&new, &cache);
    assert!(!now.iter().any(|line| line.contains("error")), "{now:?}");
    assert_eq!(new.read_momentum(6).unwrap(), None);
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Whichever step of a rollback a crash follows, the store that opens afterwards has all of the
/// old state or all of the new one, although a view from before was looking on.
#[test]
fn a_rollback_that_a_crash_ends_is_done_or_not_done() {
    let dir = ScratchDir::new("zenon_store_rollback_crash").unwrap();
    let crashed = ScratchDir::new("zenon_store_rollback_crashed").unwrap();
    let (backend, mut store) = open(&dir);
    let cache = store.rollback_cache();
    add_all(&mut store, 1..=9, 1);
    store.drain().unwrap();
    let old = store.pinned_staged_view();
    let then = everything(&old, &cache);

    let steps = Arc::new(AtomicUsize::new(0));
    *backend.watch.lock().unwrap() = Some(Box::new({
        let steps = Arc::clone(&steps);
        let (from, to) = (dir.path().to_path_buf(), crashed.path().to_path_buf());
        move || {
            let step = steps.fetch_add(1, Ordering::Relaxed);
            copy_dir(&from, &to.join(step.to_string()));
        }
    }));
    store.pop_to(5).unwrap();
    *backend.watch.lock().unwrap() = None;
    let now = everything(&store.pinned_staged_view(), &cache);
    assert_eq!(steps.load(Ordering::Relaxed), 3);

    for (step, expected) in [&then, &now, &now].into_iter().enumerate() {
        let (_, mut store) = open_at(&crashed.path().join(step.to_string()));
        let view = store.pinned_staged_view();
        let found = everything(&view, &store.rollback_cache());
        assert_same(&format!("after step {step}"), &found, expected);
        // It goes on from there.
        let next = view.frontier().height + 1;
        add(&mut store, next, 2);
        store.drain().unwrap();
        let view = store.pinned_staged_view();
        assert_eq!(view.read_momentum(next).unwrap(), Some(momentum(next, 2)));
    }
}

/// Readers on other threads take views and read them to the end while the store goes back and
/// forth between branches. Every answer has to be the one of the branch the view was taken on.
#[test]
fn readers_never_notice_a_rollback() {
    let dir = ScratchDir::new("zenon_store_view_threads").unwrap();
    let (_, mut store) = open(&dir);
    // The branch of the momentum at each height, for every frontier that was ever shown.
    let history: Arc<Mutex<HashMap<HashHeight, Vec<u64>>>> = Arc::default();
    let mut chain = Vec::new();
    let grow = |store: &mut VersionedStore, chain: &mut Vec<u64>, branch: u64| {
        chain.push(branch);
        let height = chain.len() as u64;
        let before = history
            .lock()
            .unwrap()
            .insert(id(height, branch), chain.clone());
        assert_eq!(before, None, "two chains with the same frontier");
        add(store, height, branch);
    };
    for _ in 0..8 {
        grow(&mut store, &mut chain, 0);
    }
    store.drain().unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let read = Arc::new(AtomicUsize::new(0));
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let (stop, read, history) =
                (Arc::clone(&stop), Arc::clone(&read), Arc::clone(&history));
            let (shown, cache) = (store.shared_staged_view(), store.rollback_cache());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let view = shown.load();
                    let frontier = view.frontier();
                    let chain = history.lock().unwrap()[&frontier].clone();
                    for (at, &branch) in chain.iter().enumerate().rev() {
                        let height = at as u64 + 1;
                        assert_eq!(
                            view.read_momentum(height).unwrap(),
                            Some(momentum(height, branch))
                        );
                        let patch = view.read_patch(height).unwrap().unwrap();
                        let text = format!("{height} on {branch}").into_bytes();
                        assert!(patch
                            .iter()
                            .any(|(k, v)| k == b"balance" && v == Some(&text[..])));
                        assert!(view.read_rollback(height).unwrap().is_some());
                        let past: HistoricalView = view.historical_view(height, &cache).unwrap();
                        assert_eq!(past.get(TableId::NomState, b"balance").unwrap(), Some(text));
                    }
                    read.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();

    let until = Instant::now() + Duration::from_secs(2);
    let mut branch = 0u64;
    let mut rollbacks = 0;
    while (Instant::now() < until || rollbacks < 10) && readers.iter().all(|r| !r.is_finished()) {
        branch += 1;
        let depth = 1 + branch % 5;
        for _ in 0..depth {
            chain.pop();
            store.pop_to(chain.len() as u64).unwrap();
            rollbacks += 1;
        }
        while chain.len() < 8 {
            grow(&mut store, &mut chain, branch);
        }
        if branch.is_multiple_of(2) {
            store.drain().unwrap();
        }
    }
    stop.store(true, Ordering::Release);
    for reader in readers {
        reader.join().expect("a reader got a wrong answer");
    }
    assert!(
        read.load(Ordering::Relaxed) > 20,
        "the readers must have read"
    );
}
