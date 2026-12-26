//! Holding the start of a fork that does not fit in memory (`reorg_stage_test.go`,
//! `downloader_reorg_stage_test.go`).

use std::path::Path;
use std::sync::atomic::AtomicBool;

use zenon_common::fs_lock::ScratchDir;
use zenon_vm::verifier::VerifierError;

use super::cache_test::Watcher;
use super::*;
use crate::downloader::cache::CachedBlock;
use crate::downloader::stage::Stage;
use crate::downloader::{BLOCK_CACHE_MAX_BYTES, STAGE_MAX_BYTES};

fn scratch() -> ScratchDir {
    ScratchDir::new("zenon_protocol_stage").expect("scratch directory")
}

fn files(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).expect("directory");
    let mut names: Vec<String> = entries
        .map(|entry| {
            let name = entry.expect("entry").file_name();
            name.into_string().expect("name")
        })
        .collect();
    names.sort_unstable();
    names
}

/// `n` momentums of `bytes` each, delivered by one peer after the other.
fn blocks(n: usize, bytes: u64) -> Vec<CachedBlock> {
    extend(&chain_of(100, 0)[99].momentum, n, 1)
        .iter()
        .enumerate()
        .map(|(i, dm)| CachedBlock {
            dm: sized(dm, bytes),
            deliverer: Arc::from(["origin", "helper", "another"][i % 3]),
            height: dm.momentum.height,
            bytes,
        })
        .collect()
}

/// More than the stage keeps in memory goes to one file and comes back as it was, in order, still
/// attributed to who delivered it. The file is gone afterwards.
#[test]
fn spills_beyond_its_memory_and_reads_back() {
    let dir = scratch();
    let mut stage = Stage::new(Some(dir.path()));
    let given: Vec<Detailed> = blocks(10, 7 * MIB).into_iter().map(|b| b.dm).collect();
    for (i, mut block) in blocks(10, 7 * MIB).into_iter().enumerate() {
        block.dm = Arc::clone(&given[i]);
        stage.add(vec![block]).expect("add");
        assert_eq!(files(dir.path()).len(), usize::from(i > 0));
    }
    assert_eq!(stage.len(), 10);
    let file = dir.path().join(&files(dir.path())[0]);
    let spilled = std::fs::metadata(&file).expect("file");
    assert!(spilled.len() > 9 * (7 * MIB - 4_096), "{}", spilled.len());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(spilled.permissions().mode() & 0o777, 0o600);
    }

    let taken = stage.take().expect("take");
    assert_eq!(taken.len(), 10);
    let mut in_memory = 0;
    for ((got, want), dm) in taken.iter().zip(blocks(10, 7 * MIB)).zip(&given) {
        assert_eq!((got.height, got.bytes), (want.height, want.bytes));
        assert_eq!(got.deliverer, want.deliverer);
        assert_eq!(got.dm, *dm);
        if Arc::ptr_eq(&got.dm, dm) {
            in_memory += got.bytes;
        }
    }
    assert!((1..=STAGE_MAX_BYTES).contains(&in_memory), "{in_memory}");
    assert_eq!(stage.len(), 0);
    assert_eq!(files(dir.path()), [] as [&str; 0]);
}

/// Clearing or dropping a stage removes its file, and a cleared one can be used again.
#[test]
fn leaves_no_file_behind() {
    let dir = scratch();
    let mut stage = Stage::new(Some(dir.path()));
    stage.add(blocks(3, 6 * MIB)).expect("add");
    assert_eq!(files(dir.path()).len(), 1);
    stage.clear();
    assert_eq!(stage.len(), 0);
    assert_eq!(files(dir.path()), [] as [&str; 0]);

    stage.add(blocks(2, 6 * MIB)).expect("add after clear");
    let taken = stage.take().expect("take after clear");
    assert_eq!(taken.len(), 2);
    assert_eq!(files(dir.path()), [] as [&str; 0]);

    stage.add(blocks(2, 6 * MIB)).expect("add after take");
    assert_eq!(files(dir.path()).len(), 1);
    drop(stage);
    assert_eq!(files(dir.path()), [] as [&str; 0]);
}

/// A file that no longer says what was written to it is an error, not a momentum.
#[test]
fn rejects_a_corrupt_file() {
    let written = blocks(3, 6 * MIB);
    let other = zenon_nom::encode_detailed_momentum(&written[2].dm).expect("encoding");
    // No encoding at all, and that of another momentum.
    for bytes in [&[0xff; 64][..], &other] {
        let dir = scratch();
        let mut stage = Stage::new(Some(dir.path()));
        stage.add(blocks(3, 6 * MIB)).expect("add");
        let file = dir.path().join(&files(dir.path())[0]);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(file)
            .expect("file");
        std::io::Write::write_all(&mut file, bytes).expect("overwrite");
        assert!(stage.take().is_err());
        assert_eq!(files(dir.path()), [] as [&str; 0]);
    }
}

/// Without a directory to write to it only takes what fits in memory.
#[test]
fn reports_a_failed_spill() {
    let dir = scratch();
    let mut stage = Stage::new(Some(&dir.path().join("missing")));
    let mut given = blocks(2, 6 * MIB).into_iter();
    stage.add(given.by_ref().take(1).collect()).expect("memory");
    assert!(stage.add(given.collect()).is_err());
}

/// What a crashed process left is removed at the start, and nothing else.
#[tokio::test]
async fn start_removes_stale_files() {
    let dir = scratch();
    for name in [
        "zenon-reorg-stage-123.rlp",
        "zenon-reorg-stage-9-1.rlp",
        "keep.rlp",
        "zenon-reorg-stage-1.txt",
    ] {
        std::fs::write(dir.path().join(name), b"x").expect("file");
    }
    std::fs::create_dir(dir.path().join("zenon-reorg-stage-dir.rlp")).expect("directory");
    let sim = |spill_dir| {
        let options = SimOptions {
            spill_dir,
            ..Default::default()
        };
        Sim::with(&chain_of(1, 0), options)
    };
    let left = [
        "keep.rlp",
        "zenon-reorg-stage-1.txt",
        "zenon-reorg-stage-dir.rlp",
    ];
    sim(Some(dir.path().to_path_buf()))
        .downloader
        .remove_stale_files();
    assert_eq!(files(dir.path()), left);
    // Neither is an error.
    sim(Some(dir.path().join("missing")))
        .downloader
        .remove_stale_files();
    sim(None).downloader.remove_stale_files();
}

/// A local chain of 20 and a fork from height 11 that ends at 21. It takes 70 MiB, more than the
/// cache.
struct LargeFork {
    dir: ScratchDir,
    ours: Vec<Detailed>,
    theirs: Vec<Detailed>,
}

impl LargeFork {
    fn new() -> Self {
        let shared = chain_of(11, 0);
        let mut theirs = grown(&shared, 10, 2);
        for dm in &mut theirs[11..] {
            *dm = sized(dm, 7 * MIB);
        }
        Self {
            dir: scratch(),
            ours: grown(&shared, 9, 1),
            theirs,
        }
    }

    fn sim(&self, options: SimOptions) -> Sim {
        let options = SimOptions {
            spill_dir: Some(self.dir.path().to_path_buf()),
            ..options
        };
        Sim::with(&self.ours, options)
    }

    fn tip(&self) -> Hash {
        self.theirs[20].momentum.hash
    }

    fn spilled(&self) -> bool {
        !files(self.dir.path()).is_empty()
    }
}

/// Such a fork is adopted: what ends below the local head waits in the file for the momentum that
/// makes the fork longer, and the cache has room for that one.
#[tokio::test(start_paused = true)]
async fn fork_larger_than_the_cache_is_adopted() {
    for per_reply in [usize::MAX, 1] {
        let fork = LargeFork::new();
        let sim = fork.sim(SimOptions::default());
        let (tip, dir) = (fork.tip(), fork.dir.path().to_path_buf());
        let waited = Arc::new(AtomicBool::new(false));
        let saw = Arc::clone(&waited);
        let pick = Box::new(move |_: &_, hashes: &[Hash]| {
            if hashes.contains(&tip) && !files(&dir).is_empty() {
                saw.store(true, Ordering::SeqCst);
            }
            Some(hashes.iter().take(per_reply).copied().collect())
        });
        let hashes = hashes_of(&fork.theirs);
        let origin = Watcher::new("origin", &sim, &fork.theirs, hashes, pick);

        let session = sim.downloader.synchronise_with(Arc::clone(&origin) as _);
        session.await.expect("session");
        sim.expect_height(&fork.theirs);
        sim.expect_untouched("origin", "large fork");
        let peak = origin.peak();
        assert!((1..=BLOCK_CACHE_MAX_BYTES).contains(&peak), "peak {peak}");
        assert!(waited.load(Ordering::SeqCst), "nothing was spilled");
        assert!(!fork.spilled(), "file left behind");
    }
}

/// A fork that never gets longer than the local branch is still handed over once nothing more is
/// coming, and its origin is held responsible.
#[tokio::test(start_paused = true)]
async fn staged_fork_is_handed_over_when_nothing_more_comes() {
    let fork = LargeFork::new();
    let sim = fork.sim(SimOptions::default());
    // The first list has the end of the fork. Later ones stop at the local height.
    let (all, short) = (hashes_of(&fork.theirs), hashes_of(&fork.theirs[..20]));
    let first = AtomicBool::new(true);
    let hashes: HashReply = Box::new(move |from, count| {
        if first.swap(false, Ordering::SeqCst) {
            all(from, count)
        } else {
            short(from, count)
        }
    });
    let dir = fork.dir.path().to_path_buf();
    let spilled = Arc::new(AtomicBool::new(false));
    let saw = Arc::clone(&spilled);
    let pick = Box::new(move |_: &_, hashes: &[Hash]| {
        saw.fetch_or(!files(&dir).is_empty(), Ordering::SeqCst);
        Some(vec![hashes[0]])
    });
    let origin = Watcher::new("origin", &sim, &fork.theirs, hashes, pick);

    let session = sim.downloader.synchronise_with(origin as _);
    let err = session.await.expect_err("not longer");
    assert!(err.is_sync_origin_rejected(), "{err}");
    assert_eq!(*sim.dropped.lock(), ["origin"]);
    sim.expect_height(&fork.ours);
    assert!(spilled.load(Ordering::SeqCst), "nothing was spilled");
    assert!(!fork.spilled(), "file left behind");
}

/// So is one that was staged completely before the last hash list turned out to hold nothing new.
#[tokio::test(start_paused = true)]
async fn staged_fork_is_handed_over_when_the_last_list_brings_nothing() {
    let shared = chain_of(11, 0);
    let ours = grown(&shared, 9, 1);
    let theirs = grown(&shared, 10, 2);
    let sim = Sim::new(&ours);
    let (all, short) = (hashes_of(&theirs), hashes_of(&theirs[..20]));
    let hashes: HashReply = Box::new(move |from, count| match from {
        21 => all(from, count),
        2 => short(from, count),
        _ => None,
    });
    let origin = SimPeer::new("origin", 600, hashes, blocks_of(&theirs, 128));
    sim.add(&origin);
    let downloader = Arc::clone(&sim.downloader);
    let session = tokio::spawn({
        let origin = Arc::clone(&origin);
        async move { downloader.synchronise_with(origin as _).await }
    });

    let last = theirs[19].momentum.hash;
    wait_for("the whole fork on the stage", || {
        let state = sim.downloader.state.lock();
        let window = state.session.as_ref().map(|session| &session.window);
        window.is_some_and(|w| w.importing.contains(&last) && !w.headers.is_empty())
    })
    .await;
    sim.downloader.deliver_hashes("origin", &[last]);

    let err = session.await.expect("session").expect_err("not longer");
    assert!(err.is_sync_origin_rejected(), "{err}");
    assert_eq!(*sim.dropped.lock(), ["origin"]);
    sim.expect_height(&ours);
}

/// Stopping the downloader while a fork waits in the file removes it and blames nobody.
#[tokio::test(start_paused = true)]
async fn stop_removes_the_file() {
    let fork = LargeFork::new();
    let sim = fork.sim(SimOptions::default());
    let tip = fork.tip();
    // The end of the fork comes once, so the session goes back to look for its start.
    let served = AtomicBool::new(false);
    let pick = Box::new(move |_: &_, hashes: &[Hash]| {
        let send = |hash: &&Hash| **hash != tip || !served.swap(true, Ordering::SeqCst);
        let send: Vec<Hash> = hashes.iter().filter(send).copied().collect();
        (!send.is_empty()).then_some(send)
    });
    let hashes = hashes_of(&fork.theirs);
    let origin = Watcher::new("origin", &sim, &fork.theirs, hashes, pick);
    let downloader = Arc::clone(&sim.downloader);
    let session = tokio::spawn(async move { downloader.synchronise_with(origin as _).await });
    wait_for("the start of the fork in the file", || fork.spilled()).await;

    sim.downloader.stop();
    let err = session.await.expect("session").expect_err("stopped");
    assert!(err.is_sync_cancelled(), "{err}");
    assert!(!fork.spilled(), "file left behind");
    sim.expect_height(&fork.ours);
    sim.expect_untouched("origin", "stop");
}

/// A momentum that failed the import after it was read back from the file still belongs to the
/// helper that delivered it. The next session with the same origin takes the fork.
#[tokio::test(start_paused = true)]
async fn deliverer_of_a_spilled_momentum_is_blamed() {
    // Neither the first, which stays in memory, nor the last, which is not staged.
    const ALTERED: usize = 14;
    let fork = LargeFork::new();
    let (tip, target) = (fork.tip(), fork.theirs[ALTERED].momentum.hash);
    let mut altered = (*fork.theirs[ALTERED]).clone();
    altered.momentum.signature[0] = 0x66;
    let altered = Arc::new(altered);

    let batches = Arc::new(Mutex::with_rank(Vec::new(), lock_rank::L7));
    let log = Arc::clone(&batches);
    let sim = fork.sim(SimOptions {
        import: Arc::new(move |chain, attribution, batch| {
            log.lock().push((attribution.clone(), batch.to_vec()));
            let signed = |dm: &Detailed| dm.momentum.signature.first() == Some(&0x66);
            let Some(at) = batch.iter().position(signed) else {
                return import_into(chain, attribution, batch);
            };
            let err = ProtocolError::side_chain_rejected(
                batch[at].momentum.identifier(),
                VerifierError::MSignatureInvalid.into(),
            );
            let culprit = attribution.culprit(batch, at, &err).cloned();
            ImportOutcome {
                imported: false,
                failure: Some(ImportFailure {
                    err,
                    momentum: batch[at].momentum.hash,
                    culprit,
                }),
            }
        }),
        ..Default::default()
    });

    // The origin does not serve the target, and holds the end of the fork back until the helper
    // has delivered the target, so that one is staged.
    let delivered = Arc::new(AtomicBool::new(false));
    let serves_all = Arc::new(AtomicBool::new(false));
    let end_served = AtomicBool::new(false);
    let (ready, all) = (Arc::clone(&delivered), Arc::clone(&serves_all));
    let from_origin = Box::new(move |_: &_, hashes: &[Hash]| {
        let all = all.load(Ordering::SeqCst);
        let serve = |hash: &&Hash| {
            if **hash == target {
                return all;
            }
            **hash != tip
                || ready.load(Ordering::SeqCst)
                || !end_served.swap(true, Ordering::SeqCst)
        };
        Some(hashes.iter().filter(serve).copied().collect())
    });
    let hashes = hashes_of(&fork.theirs);
    let origin = Watcher::new("origin", &sim, &fork.theirs, hashes, from_origin);
    let ready = Arc::clone(&delivered);
    let from_helper = Box::new(move |_: &_, hashes: &[Hash]| {
        let asked = hashes.contains(&target);
        ready.fetch_or(asked, Ordering::SeqCst);
        Some(if asked { vec![target] } else { Vec::new() })
    });
    let mut chain = fork.theirs.clone();
    chain[ALTERED] = Arc::clone(&altered);
    let _helper = Watcher::new("helper", &sim, &chain, silent_hashes(), from_helper);

    let session = sim.downloader.synchronise_with(Arc::clone(&origin) as _);
    let err = session.await.expect_err("altered momentum");
    assert!(err.is_sync_peer_rejected(), "{err}");
    assert!(!err.is_sync_origin_rejected(), "{err}");
    assert!(delivered.load(Ordering::SeqCst), "helper was not asked");

    // What failed was the whole fork, each momentum with who delivered it.
    let (attribution, batch) = batches.lock().last().cloned().expect("a batch");
    assert_eq!(&*attribution.session, "origin");
    assert_eq!(batch.len(), 10);
    for (i, (dm, deliverer)) in batch.iter().zip(&attribution.deliverers).enumerate() {
        let position = 11 + i;
        assert_eq!(dm.momentum.hash, fork.theirs[position].momentum.hash);
        let helped = position == ALTERED;
        assert_eq!(&**deliverer, if helped { "helper" } else { "origin" });
    }
    assert!(Arc::ptr_eq(&batch[0], &fork.theirs[11]), "not in memory");
    let read_back = &batch[ALTERED - 11];
    assert!(!Arc::ptr_eq(read_back, &altered), "not spilled");
    assert_eq!(**read_back, *altered);

    assert_eq!(*sim.dropped.lock(), ["helper"]);
    sim.expect_untouched("origin", "altered momentum of the helper");
    sim.expect_height(&fork.ours);
    assert!(!fork.spilled(), "file left behind");

    serves_all.store(true, Ordering::SeqCst);
    let session = sim.downloader.synchronise_with(origin as _);
    session.await.expect("next session");
    sim.expect_height(&fork.theirs);
    sim.expect_untouched("origin", "next session");
    assert_eq!(*sim.dropped.lock(), ["helper"]);
    assert!(!fork.spilled(), "file left behind");
}

/// When the local chain grows during a session, what the session has next can end below its head
/// and be staged. If the session then goes back to look for the fork, that part comes again and
/// must not be handed over twice.
#[tokio::test(start_paused = true)]
async fn going_back_forgets_what_was_staged() {
    let shared = chain_of(11, 0);
    let ours = grown(&shared, 14, 1);
    let theirs = grown(&shared, 40, 2);
    let hash_at = |height: usize| theirs[height - 1].momentum.hash;

    // The first import takes until the momentums behind it are staged.
    let downloader: Arc<OnceLock<Weak<Downloader>>> = Arc::new(OnceLock::new());
    let (session, first, staged) = (Arc::clone(&downloader), AtomicBool::new(true), hash_at(24));
    let import: ImportHook = Arc::new(move |chain, attribution, batch| {
        if first.swap(false, Ordering::SeqCst) {
            assert_eq!(batch.len(), 1);
            let downloader = session.get().and_then(Weak::upgrade).expect("downloader");
            while downloader
                .state
                .lock()
                .session
                .as_ref()
                .is_some_and(|session| !session.window.importing.contains(&staged))
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        import_into(chain, attribution, batch)
    });
    let sim = Sim::with(
        &ours[..20],
        SimOptions {
            import,
            ..Default::default()
        },
    );
    downloader
        .set(Arc::downgrade(&sim.downloader))
        .expect("set once");

    let went_back = Arc::new(AtomicBool::new(false));
    let (all, saw) = (hashes_of(&theirs), Arc::clone(&went_back));
    let hashes: HashReply = Box::new(move |from, count| {
        saw.fetch_or(from < 21, Ordering::SeqCst);
        all(from, count)
    });
    // Until the session goes back it gets one momentum, and three more once the local chain
    // reaches above them.
    let (front, behind) = (hash_at(21), hash_at(22));
    let (all, some) = (blocks_of(&theirs, 128), blocks_of(&theirs[..24], 128));
    let one = blocks_of(&theirs[..21], 1);
    let (saw, chain) = (Arc::clone(&went_back), Arc::clone(&sim.chain));
    let blocks: BlockReply = Box::new(move |hashes| {
        if saw.load(Ordering::SeqCst) {
            all(hashes)
        } else if hashes.contains(&front) {
            one(hashes)
        } else if hashes.contains(&behind) {
            *chain.canonical.lock() = ours.clone();
            some(hashes)
        } else {
            None
        }
    });
    let origin = SimPeer::new("origin", 51, hashes, blocks);
    sim.add(&origin);

    sim.sync(&origin).await.expect("session");
    assert!(went_back.load(Ordering::SeqCst), "did not look for a fork");
    sim.expect_height(&theirs);
    sim.expect_untouched("origin", "staged before going back");
}
