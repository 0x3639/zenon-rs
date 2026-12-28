use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::Duration;

use zenon_common::fs_lock::ScratchDir;
use zenon_testkit::{check_prop, prop_assert, prop_assert_eq, Gen};

use super::merge::{EndOfMerge, MergeJob};
use super::tests::mk_wo_hash_key;
use super::*;

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

/// How long something may take that must not wait for a merge. The merge would never end.
const AT_ONCE: Duration = Duration::from_secs(60);

fn key(id: u64) -> Vec<u8> {
    mk_wo_hash_key(0x01, id)
}

fn put(id: u64, value: impl AsRef<[u8]>) -> RawEntry {
    (key(id), Some(value.as_ref().to_vec()))
}

fn puts(ids: Range<u64>, value: &str) -> Vec<RawEntry> {
    ids.map(|id| put(id, format!("{value} {id}"))).collect()
}

fn apply(model: &mut Model, entries: &[RawEntry]) {
    for (k, v) in entries {
        match v {
            Some(v) => model.insert(k.clone(), v.clone()),
            None => model.remove(k),
        };
    }
}

fn contents(snapshot: &WriteOnceSnapshot) -> Model {
    let all: Result<Model, _> = snapshot.range(&[], &[]).unwrap().collect();
    all.unwrap()
}

/// Commits `entries`, and returns the manifest that is on the disk then.
fn commit(store: &WriteOnceStore, entries: Vec<RawEntry>) -> Vec<u8> {
    let prepared = store.prepare_commit(entries, 1, 1).unwrap();
    let manifest = prepared.manifest_bytes().to_vec();
    store.activate_committed(prepared);
    manifest
}

/// Commits `entries` as a run of their own, whatever could be merged with them.
fn commit_run(store: &WriteOnceStore, mut entries: Vec<RawEntry>) -> Vec<u8> {
    entries.sort();
    let fresh = Fresh {
        entries,
        min_height: 1,
        max_height: 1,
    };
    let mut prepared = store.begin_prepare().unwrap();
    let base = store.state.lock().base();
    store.prepare_runs(&mut prepared, base, 0, fresh).unwrap();
    let manifest = prepared.manifest_bytes().to_vec();
    store.activate_committed(prepared);
    manifest
}

fn begin(store: &WriteOnceStore, runs: Range<usize>) -> Arc<MergeJob> {
    let mut st = store.state.lock();
    store.begin_merge_of(&mut st, runs).unwrap()
}

fn file_names(dir: &ScratchDir) -> Vec<String> {
    let files = fs::read_dir(dir.path().join(WRITE_ONCE_DIR_NAME)).unwrap();
    let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.collect();
    names.sort();
    names
}

/// The files that belong to the store, and no others.
fn files_of(store: &WriteOnceStore) -> Vec<String> {
    let mut names: Vec<_> = store
        .manifest()
        .runs
        .iter()
        .map(|run| run_file_name(run.run_id))
        .collect();
    names.sort();
    names
}

/// What a crash leaves: the files as they are now, without those that go away meanwhile.
fn crash(dir: &ScratchDir) -> ScratchDir {
    let copy = ScratchDir::new("zenon_wo_crash").unwrap();
    let to = copy.path().join(WRITE_ONCE_DIR_NAME);
    fs::create_dir_all(&to).unwrap();
    for name in file_names(dir) {
        let from = dir.path().join(WRITE_ONCE_DIR_NAME).join(&name);
        match fs::copy(from, to.join(&name)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            copied => assert!(copied.is_ok(), "{name}: {copied:?}"),
        }
    }
    copy
}

/// Runs `f` on a thread of its own. `None` if it takes too long.
fn at_once<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(f()));
    rx.recv_timeout(AT_ONCE).ok()
}

#[test]
fn commits_go_on_during_a_merge() {
    for persistent in [true, false] {
        let dir = ScratchDir::new("zenon_wo_beside").unwrap();
        let root = persistent.then_some(dir.path());
        let store = Arc::new(WriteOnceStore::open(root, None).unwrap());
        let mut model = Model::new();
        for (ids, value) in [(0..300, "oldest"), (200..400, "old"), (390..420, "new")] {
            apply(&mut model, &puts(ids.clone(), value));
            commit_run(&store, puts(ids, value));
        }
        let old = store.snapshot();
        let (old_model, old_files) = (model.clone(), files_of(&store));

        let merger = store.spawn_merger().unwrap();
        store.hold_a_merge(0);
        // Over, under and beside what is being merged.
        for step in 0..5 {
            let mut entries = puts(50 * step..50 * step + 10, "newest");
            entries.push((key(350 + step), None));
            entries.push(put(1_000 + step, "another"));
            apply(&mut model, &entries);
            let store = Arc::clone(&store);
            at_once(move || commit(&store, entries)).expect("a commit waits for the merge");
        }
        assert_eq!(contents(&store.snapshot()), model);
        let during = store.manifest().runs;

        store.let_the_merge_go();
        assert_eq!(store.manifest().runs, during, "only a commit changes them");
        let last = vec![(key(0), None), put(2_000, "last")];
        apply(&mut model, &last);
        let manifest = commit(&store, last);
        assert_eq!(contents(&store.snapshot()), model);
        assert_eq!(contents(&old), old_model);
        let runs = store.manifest().runs;
        assert!(runs.len() < during.len(), "{runs:?} after {during:?}");
        // Of 420 keys, none of which the merge found deleted.
        assert_eq!(runs.last().unwrap().entry_count, 420);
        for run in &runs {
            assert!(!old_files.contains(&run_file_name(run.run_id)));
        }

        if persistent {
            // The old files are there for `old`, and go when it does.
            assert!(old_files.iter().all(|f| file_names(&dir).contains(f)));
            drop(old);
            store.stop_merging();
            merger.join().unwrap();
            assert_eq!(file_names(&dir), files_of(&store));
            let again = WriteOnceStore::open(root, Some(&manifest)).unwrap();
            assert_eq!(contents(&again.snapshot()), model);
        } else {
            store.stop_merging();
            merger.join().unwrap();
        }
    }
}

/// To delete a file of gigabytes takes a while, and whoever reads last may be the chain.
#[test]
fn the_thread_that_merges_deletes_the_files() {
    let dir = ScratchDir::new("zenon_wo_unlink").unwrap();
    let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
    commit_run(&store, puts(0..10, "a"));
    commit_run(&store, puts(10..20, "b"));
    let old_files = files_of(&store);
    let read = store.snapshot();
    let job = begin(&store, 0..2);
    store.run_merge(&job).unwrap();
    drop(job);
    commit(&store, puts(20..21, "c"));
    drop(read);
    assert!(old_files.iter().all(|f| file_names(&dir).contains(f)));
    store.stop_merging();
    assert!(store.next_merge().is_none());
    assert_eq!(file_names(&dir), files_of(&store));
}

#[test]
fn a_merge_keeps_the_deletions_that_hide_something_older() {
    let store = WriteOnceStore::open(None, None).unwrap();
    commit_run(&store, puts(0..10, "oldest"));
    commit_run(&store, vec![(key(3), None), put(4, "newer")]);
    commit_run(
        &store,
        vec![(key(5), None), put(3, "newest"), (key(3_000), None)],
    );
    let mut model = contents(&store.snapshot());
    assert_eq!(model.len(), 9);
    for (runs, left) in [(0..2, 4), (0..2, 9)] {
        let job = begin(&store, runs);
        store.run_merge(&job).unwrap();
        // A run in front of it, so that its place is not the first one.
        let entry = put(100 + left, "beside");
        apply(&mut model, std::slice::from_ref(&entry));
        commit_run(&store, vec![entry]);
        assert_eq!(contents(&store.snapshot()), model);
        assert_eq!(store.manifest().runs[1].entry_count, left);
        // And away again, for the next round.
        let mut st = store.state.lock();
        st.runs.remove(0);
        model.remove(&key(100 + left));
    }
}

/// It grew by copies of itself, whose memory stayed with the process: hundreds of megabytes in a
/// sync of the main network.
#[test]
fn a_merge_makes_the_index_once() {
    let store = WriteOnceStore::open(None, None).unwrap();
    for run in 0..3 {
        commit_run(&store, puts(run * 5_000..run * 5_000 + 5_000, "a value"));
    }
    store.run_merge(&begin(&store, 0..3)).unwrap();
    commit(&store, Vec::new());
    let st = store.state.lock();
    let index = &st.runs[0].index;
    assert!(index.slots.len() > 100, "{}", index.slots.len());
    let (slots, keys) = (index.slots.capacity(), index.keys.capacity());
    assert!(
        slots >= index.slots.len() && slots * 8 < index.slots.len() * 9 + 8,
        "{slots}"
    );
    assert!(
        keys >= index.keys.len() && keys * 8 < index.keys.len() * 9 + 8,
        "{keys}"
    );
}

/// Puts, deletions, merges of any runs, failed commits and crashes, against a plain map.
#[test]
fn prop_merges_beside_commits_change_nothing() {
    fn entries(g: &mut Gen) -> Vec<RawEntry> {
        g.vec_of(0..=6, |g| {
            let value = g.bool().then(|| g.bytes(0..=8));
            (key(g.range_u64(0..=24)), value)
        })
    }
    check_prop("prop_merges_beside_commits_change_nothing", |g| {
        let dir = ScratchDir::new("zenon_wo_merges").map_err(|e| e.to_string())?;
        // Files are slow, so most rounds do without. Only they survive a crash.
        let root = (g.range_u64(0..=7) == 0).then_some(dir.path());
        let mut store = WriteOnceStore::open(root, None).unwrap();
        let (mut model, mut manifest) = (Model::new(), WriteOnceManifest::empty().encode());
        let mut job = None;
        for _ in 0..g.range_usize(1..=24) {
            let merging = store.state.lock().merge.is_some();
            match g.range_u64(0..=9) {
                0..=3 => {
                    let entries = entries(g);
                    apply(&mut model, &entries);
                    manifest = commit(&store, entries);
                }
                4 => {
                    let mut entries = entries(g);
                    entries.sort();
                    entries.dedup_by(|a, b| a.0 == b.0);
                    apply(&mut model, &entries);
                    manifest = commit_run(&store, entries);
                }
                5 => {
                    let failed = store.prepare_commit(entries(g), 1, 1).unwrap();
                    store.discard_uncommitted_after_commit_error(failed);
                }
                6 | 7 if job.is_some() => {
                    store.run_merge(&job.take().expect("begun")).unwrap();
                }
                6 | 7 if !merging && store.run_count() > 0 => {
                    let start = g.range_usize(0..=store.run_count() - 1);
                    let end = g.range_usize(start + 1..=store.run_count());
                    job = Some(begin(&store, start..end));
                }
                8 if job.is_none() && store.run_count() > 0 => {
                    let all = store.prepare_merge().unwrap();
                    manifest = all.manifest_bytes().to_vec();
                    store.activate_committed(all);
                    prop_assert!(store.run_count() <= 1);
                }
                9 if root.is_some() => {
                    // A crash, whatever is under way.
                    job = None;
                    store =
                        WriteOnceStore::open(root, Some(&manifest)).map_err(|e| e.to_string())?;
                    prop_assert_eq!(file_names(&dir), files_of(&store));
                }
                _ => {}
            }
            prop_assert_eq!(&contents(&store.snapshot()), &model);
            for id in 0..=24 {
                let got = store.snapshot().get(&key(id)).unwrap().flatten();
                prop_assert_eq!(got.as_ref(), model.get(&key(id)));
            }
        }
        Ok(())
    });
}

/// Wherever a crash comes, the store opens with the runs of the last commit, and what the merge has
/// left behind goes away.
#[test]
fn a_crash_beside_a_merge_loses_nothing() {
    let dir = ScratchDir::new("zenon_wo_crashes").unwrap();
    let store = Arc::new(WriteOnceStore::open(Some(dir.path()), None).unwrap());
    let mut model = Model::new();
    let mut manifest = Vec::new();
    for value in ["oldest", "old", "new"] {
        apply(&mut model, &puts(0..200, value));
        manifest = commit_run(&store, puts(0..200, value));
    }
    let opens = |what: &str, dir: &ScratchDir, manifest: &[u8], model: &Model| {
        let store = WriteOnceStore::open(Some(dir.path()), Some(manifest)).unwrap();
        assert_eq!(&contents(&store.snapshot()), model, "{what}");
        assert_eq!(file_names(dir), files_of(&store), "{what}");
        // It goes on, also with an id that the merge has used.
        let mut model = model.clone();
        for step in 0..3 {
            apply(&mut model, &puts(100..300 + step, "after"));
            commit_run(&store, puts(100..300 + step, "after"));
            let runs = 0..store.run_count();
            store.run_merge(&begin(&store, runs)).unwrap();
        }
        let manifest = commit(&store, vec![(key(7), None)]);
        model.remove(&key(7));
        drop(store);
        let store = WriteOnceStore::open(Some(dir.path()), Some(&manifest)).unwrap();
        assert_eq!(contents(&store.snapshot()), model, "{what}");
        assert_eq!(file_names(dir), files_of(&store), "{what}");
    };

    let merger = store.spawn_merger().unwrap();
    store.hold_a_merge(0);
    let crashed = crash(&dir);
    assert!(file_names(&crashed).iter().any(|f| f.ends_with(".tmp")));
    opens("during the merge", &crashed, &manifest, &model);

    store.let_the_merge_go();
    assert_eq!(file_names(&dir).len(), 4);
    opens("after the merge", &crash(&dir), &manifest, &model);

    let mut with_last = model.clone();
    apply(&mut with_last, &[put(9, "last")]);
    let prepared = store.prepare_commit(vec![put(9, "last")], 1, 1).unwrap();
    let last = prepared.manifest_bytes().to_vec();
    opens("before the commit", &crash(&dir), &manifest, &model);
    opens("in the commit", &crash(&dir), &last, &with_last);
    store.activate_committed(prepared);
    opens("after the commit", &crash(&dir), &last, &with_last);
    store.stop_merging();
    merger.join().unwrap();
    opens("after the deletions", &crash(&dir), &last, &with_last);
}

#[test]
fn a_stop_does_not_wait_for_a_merge() {
    let dir = ScratchDir::new("zenon_wo_stop").unwrap();
    let store = Arc::new(WriteOnceStore::open(Some(dir.path()), None).unwrap());
    commit_run(&store, puts(0..10_000, "a"));
    commit_run(&store, puts(5_000..15_000, "b"));
    let files = files_of(&store);
    let merger = store.spawn_merger().unwrap();
    // In the middle: it looks again and again whether it should go on.
    store.hold_a_merge(5_000);
    store.stop_merging();
    at_once(move || merger.join().unwrap()).expect("the merge goes on");
    assert_eq!(file_names(&dir), files);
    // None begins after that.
    let merger = store.spawn_merger().unwrap();
    at_once(move || merger.join().unwrap()).expect("another merge begins");

    // A finished one whose result no commit has fetched leaves nothing behind either.
    let store = WriteOnceStore::open(Some(dir.path()), Some(&store.manifest().encode())).unwrap();
    store.run_merge(&begin(&store, 0..2)).unwrap();
    assert_eq!(file_names(&dir).len(), 3);
    store.forget_merge();
    assert_eq!(file_names(&dir), files);
}

/// The merge leaves the deletions out, but it reads them.
#[test]
fn a_stop_does_not_wait_until_all_deletions_are_read() {
    let store = WriteOnceStore::open(None, None).unwrap();
    commit_run(&store, puts(0..100, "a"));
    commit_run(&store, (0..100).map(|id| (key(id), None)).collect());
    let runs = store.snapshot().runs.clone();
    let asked = std::cell::Cell::new(0);
    let merge = |until: usize| {
        asked.set(0);
        store.write_run(3, Fresh::NOTHING, &runs, true, |entry| {
            asked.set(asked.get() + 1);
            entry < until
        })
    };
    assert!(matches!(merge(10), Err(StoreError::Closed)));
    assert_eq!(asked.get(), 11);
    assert!(matches!(merge(100), Ok(None)));
    assert_eq!(asked.get(), 100);
}

/// The thread of a merge can be so slow to end it that a commit has fetched the result and begun
/// the next one.
#[test]
fn the_late_end_of_a_merge_leaves_the_next_one_alone() {
    let store = WriteOnceStore::open(None, None).unwrap();
    for run in 0..3 {
        commit_run(&store, puts(run * 10..run * 10 + 10, "a value"));
    }
    let first = begin(&store, 1..3);
    let late = EndOfMerge(&store, &first);
    store.run_merge(&first).unwrap();
    commit_run(&store, puts(30..40, "a value"));
    assert_eq!(store.run_count(), 3);
    let second = begin(&store, 0..3);
    drop(late);
    // A stop still finds it, and ends it.
    store.stop_merging();
    store.run_merge(&second).unwrap();
    assert!(store.state.lock().merge.is_none());
}

/// No merge begins beside a commit that is being prepared. It does once that one is given up.
#[test]
fn a_commit_that_is_given_up_holds_no_merge_up() {
    let store = Arc::new(WriteOnceStore::open(None, None).unwrap());
    commit_run(&store, puts(0..10, "a"));
    commit_run(&store, puts(10..20, "b"));
    let given_up = store.prepare_commit(Vec::new(), 1, 1).unwrap();
    let merger = store.spawn_merger().unwrap();
    // Time for the thread to look, and to begin to wait.
    std::thread::sleep(Duration::from_millis(100));
    assert!(store.state.lock().merge.is_none());
    drop(given_up);
    let deadline = Instant::now() + AT_ONCE;
    while store.state.lock().merge.is_none() {
        assert!(Instant::now() < deadline, "no merge begins");
        std::thread::sleep(Duration::from_millis(1));
    }
    store.stop_merging();
    merger.join().unwrap();
}

/// Puts something where the next merge wants to write its file.
fn block_the_next_file(dir: &ScratchDir, store: &WriteOnceStore) {
    let next = store.next_run_id.load(Ordering::Relaxed);
    let file = format!("run_{next:06}.tmp");
    fs::create_dir_all(dir.path().join(WRITE_ONCE_DIR_NAME).join(file)).unwrap();
}

#[test]
fn a_merge_that_fails_is_tried_again_later() {
    let dir = ScratchDir::new("zenon_wo_fails").unwrap();
    let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
    let mut model = Model::new();
    for value in ["a", "b"] {
        apply(&mut model, &puts(0..10, value));
        commit_run(&store, puts(0..10, value));
    }
    let due = || store.due_merge(&mut store.state.lock());
    let retry = || store.state.lock().retry;
    let mut last = Duration::ZERO;
    for _ in 0..3 {
        block_the_next_file(&dir, &store);
        store.merge_or_wait(&due().expect("two runs of a tier"));
        let (_, wait) = retry().expect("it has failed");
        assert!(
            wait >= last * 2 && !wait.is_zero(),
            "{wait:?} after {last:?}"
        );
        last = wait;
        assert!(due().is_none());
        // Commits go on.
        let entry = put(100 + wait.as_secs(), "beside");
        apply(&mut model, std::slice::from_ref(&entry));
        commit_run(&store, vec![entry]);
        assert_eq!(contents(&store.snapshot()), model);
        store.state.lock().retry = Some((Instant::now(), wait));
    }
    store.merge_or_wait(&due().expect("it is time"));
    assert_eq!(retry(), None);
    commit(&store, vec![put(1, "c")]);
    apply(&mut model, &[put(1, "c")]);
    assert_eq!(contents(&store.snapshot()), model);
}

#[test]
fn a_merge_that_fails_leaves_no_part_of_a_file() {
    let dir = ScratchDir::new("zenon_wo_part").unwrap();
    let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
    commit_run(&store, puts(0..5_000, "a"));
    commit_run(&store, puts(0..10, "b"));
    let files = files_of(&store);
    // A block in the middle of the older file rots.
    let path = dir.path().join(WRITE_ONCE_DIR_NAME).join(&files[0]);
    let mut bytes = fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    fs::write(&path, bytes).unwrap();
    let job = begin(&store, 0..2);
    assert!(matches!(store.run_merge(&job), Err(StoreError::Corrupt(_))));
    assert_eq!(file_names(&dir), files);
    assert!(store.state.lock().merge.is_none());
}

/// Fills `store` with as many runs as it may have, none of which a commit can merge.
fn fill(store: &WriteOnceStore) -> Model {
    let mut model = Model::new();
    for run in 0..WRITE_ONCE_MAX_RUNS as u64 {
        let entries = puts(run * 100..run * 100 + 8 - run % 2, "full");
        apply(&mut model, &entries);
        commit_run(store, entries);
    }
    // Too large for the first tier, and a commit begins with that.
    assert_eq!(store.manifest().runs[1].entry_count, 8);
    let mut st = store.state.lock();
    st.runs.swap(0, 1);
    drop(st);
    model
}

#[test]
fn a_commit_waits_for_a_merge_at_the_limit() {
    let dir = ScratchDir::new("zenon_wo_limit").unwrap();
    let store = Arc::new(WriteOnceStore::open(Some(dir.path()), None).unwrap());
    let mut model = fill(&store);
    assert_eq!(store.run_count(), WRITE_ONCE_MAX_RUNS);

    let merger = store.spawn_merger().unwrap();
    store.hold_a_merge(0);
    let (tx, rx) = mpsc::channel();
    let committing = Arc::clone(&store);
    apply(&mut model, &[put(1, "last")]);
    std::thread::spawn(move || tx.send(commit(&committing, vec![put(1, "last")])));
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(store.run_count(), WRITE_ONCE_MAX_RUNS);
    store.let_the_merge_go();
    rx.recv_timeout(AT_ONCE).expect("the merge has ended");
    assert!(store.run_count() <= WRITE_ONCE_MAX_RUNS);
    assert_eq!(contents(&store.snapshot()), model);
    store.stop_merging();
    merger.join().unwrap();
}

/// Only there does a commit depend on a merge.
#[test]
fn at_the_limit_a_failed_merge_fails_the_commit() {
    let dir = ScratchDir::new("zenon_wo_limit_fails").unwrap();
    let store = WriteOnceStore::open(Some(dir.path()), None).unwrap();
    let model = fill(&store);
    block_the_next_file(&dir, &store);
    assert!(matches!(
        store.prepare_commit(vec![put(1, "last")], 1, 1),
        Err(StoreError::Io(_))
    ));
    assert_eq!(contents(&store.snapshot()), model);
    // The next one tries again.
    commit(&store, vec![put(1, "last")]);
    assert!(store.run_count() <= WRITE_ONCE_MAX_RUNS);
}

/// The last commits of a node that stops neither wait for a merge nor begin one.
#[test]
fn a_stop_does_not_wait_at_the_limit() {
    let store = Arc::new(WriteOnceStore::open(None, None).unwrap());
    let mut model = fill(&store);
    let merger = store.spawn_merger().unwrap();
    store.hold_a_merge(0);
    let (tx, rx) = mpsc::channel();
    let committing = Arc::clone(&store);
    apply(&mut model, &[put(1, "last")]);
    std::thread::spawn(move || tx.send(commit(&committing, vec![put(1, "last")])));
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    store.stop_merging();
    rx.recv_timeout(AT_ONCE).expect("the commit waits");
    merger.join().unwrap();
    assert_eq!(store.run_count(), WRITE_ONCE_MAX_RUNS + 1);
    assert_eq!(contents(&store.snapshot()), model);
}

/// A store by the sizes of its runs, with merges that take time.
struct Plan {
    runs: Vec<u64>,
    /// The merge under way: how many runs lie behind it, its length, and when it is done.
    merge: Option<(usize, usize, f64)>,
    seconds: f64,
    /// How many entries were written, by commits and by merges.
    written: u64,
    most_runs: usize,
}

impl Plan {
    const BYTES_PER_ENTRY: u64 = 103;

    fn new(runs: &[u64]) -> Self {
        Self {
            runs: runs.to_vec(),
            merge: None,
            seconds: 0.0,
            written: 0,
            most_runs: 0,
        }
    }

    /// A commit of `fresh` entries `after` the last one, with merges of `speed` entries a second.
    fn commit(&mut self, fresh: u64, after: f64, speed: f64) {
        self.seconds += after;
        if let Some((behind, len, _)) = self.merge.take_if(|(.., done)| *done <= self.seconds) {
            let end = self.runs.len() - behind;
            let merged = self.runs[end - len..end].iter().sum();
            self.runs.splice(end - len..end, [merged]);
        }
        let free = self.merge.map_or(self.runs.len(), |(behind, len, _)| {
            self.runs.len() - behind - len
        });
        let newest = self.runs[..free].iter();
        let newest: Vec<_> = newest.map(|n| (*n, n * Self::BYTES_PER_ENTRY)).collect();
        let taken = plan_commit(fresh, &newest);
        let run = fresh + self.runs[..taken].iter().sum::<u64>();
        self.runs.splice(..taken, [run]);
        self.written += run;
        self.most_runs = self.most_runs.max(self.runs.len());
        if self.merge.is_none() {
            if let Some(span) = plan_merge(&self.runs) {
                let entries: u64 = self.runs[span.clone()].iter().sum();
                self.written += entries;
                let done = self.seconds + entries as f64 / speed;
                self.merge = Some((self.runs.len() - span.end, span.len(), done));
            }
        }
    }
}

/// Runs that this branch and the ones before it have left at the tip of the main network, and of a
/// store that was just synced.
const AT_THE_TIP: [u64; 12] = [
    183_114, 255_296, 254_291, 1_423_747, 471_922, 2_451_047, 2_689_930, 1_368_719, 11_581_456,
    303_438, 10_479_550, 511_148,
];
const JUST_SYNCED: [u64; 6] = [58_000, 87_000, 699_000, 922_000, 2_019_000, 28_188_000];

/// In a year at the tip no commit waits for a merge, also on a disk that is a hundred times slower
/// than the one where merges were measured (1.28 million entries a second).
#[test]
fn at_the_tip_no_commit_waits() {
    for runs in [&AT_THE_TIP[..], &JUST_SYNCED] {
        let mut plan = Plan::new(runs);
        for batch in 0..365 * 8_640u64 {
            plan.commit(1 + batch * 7 % 9, 10.0, 12_800.0);
        }
        assert!(plan.most_runs <= 24, "{} runs", plan.most_runs);
        let written = plan.written as f64 / (365.0 * 8_640.0 * 5.0);
        // It was 40,943 when a commit wrote the newest large run again to have only 12.
        assert!(written < 24.0, "{written} entries written for one");
        assert!(plan.runs.len() <= WRITE_ONCE_USUAL_RUNS + 1);
    }
}

/// As many entries as the main network has, in batches of 500 to 11,499.
#[test]
fn a_sync_does_not_write_its_entries_too_often() {
    let mut plan = Plan::new(&[]);
    let batches = (0..5_333).map(|i| i * 7_919 % 11_000 + 500);
    let entries: u64 = batches.clone().sum();
    batches.for_each(|batch| plan.commit(batch, 0.25, 1_280_000.0));
    let written = plan.written as f64 / entries as f64;
    assert!(written < 8.0, "{written} entries written for one");
    assert!(plan.most_runs < WRITE_ONCE_MAX_RUNS, "{}", plan.most_runs);
}

/// Whatever the store looks like, a commit merges small runs only.
#[test]
fn prop_a_commit_has_little_to_do() {
    check_prop("prop_a_commit_has_little_to_do", |g| {
        let runs = g.vec_of(0..=40, |g| {
            let entries = 1u64 << g.range_u64(0..=25);
            (entries, entries * g.range_u64(48..=20_000))
        });
        let fresh = 1 << g.range_u64(0..=20);
        let taken = plan_commit(fresh, &runs);
        let bytes: u64 = runs[..taken].iter().map(|(_, bytes)| bytes).sum();
        prop_assert!(bytes <= COMMIT_MERGE_MAX_BYTES);
        Ok(())
    });
}
