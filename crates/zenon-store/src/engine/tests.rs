//! `RedbEngine` vs `MemEngine` vs `BTreeMap` model parity.

use std::collections::BTreeMap;
use std::sync::Arc;

use zenon_common::fs_lock::ScratchDir;
use zenon_testkit::{check_prop_with, prop_assert, prop_assert_eq, PropConfig};

use super::*;

type Model = [BTreeMap<Vec<u8>, Vec<u8>>; TableId::COUNT];

fn collect(it: KvIter) -> Vec<(Vec<u8>, Vec<u8>)> {
    it.map(|r| r.expect("range item")).collect()
}

fn model_range(
    m: &BTreeMap<Vec<u8>, Vec<u8>>,
    start: &[u8],
    end: &[u8],
) -> Vec<(Vec<u8>, Vec<u8>)> {
    m.iter()
        .filter(|(k, _)| k.as_slice() >= start && (end.is_empty() || k.as_slice() < end))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn assert_send_sync<T: Send + Sync + 'static>() {}

#[test]
fn engines_are_send_sync_and_prefix_bounds() {
    assert_send_sync::<RedbEngine>();
    assert_send_sync::<MemEngine>();
    assert_send_sync::<Arc<dyn StateSnapshot>>();
    assert_eq!(prefix_upper_bound(b""), None);
    assert_eq!(prefix_upper_bound(&[0xff, 0xff]), None);
    assert_eq!(prefix_upper_bound(&[0x01, 0xff]), Some(vec![0x02]));
    assert_eq!(prefix_upper_bound(&[0x00]), Some(vec![0x01]));
    assert_eq!(
        prefix_upper_bound(&[0x12, 0xfe, 0xff, 0xff]),
        Some(vec![0x12, 0xff])
    );
}

fn exercise_engine(engine: &dyn StateBackend) {
    assert_eq!(engine.commit_tx_id().unwrap(), 0);
    let s0 = engine.snapshot().unwrap();
    assert_eq!(s0.tx_id(), 0);

    let mut b = WriteBatch::new();
    b.put(TableId::NomMeta, COMMIT_TX_ID_KEY, [9u8; 8]);
    assert!(matches!(
        engine.commit_batch(b),
        Err(StoreError::InvalidArgument(_))
    ));
    assert_eq!(
        engine.commit_tx_id().unwrap(),
        0,
        "rejected batch must not bump tx_id"
    );

    let huge = vec![0xabu8; 70_000];
    let mut b = WriteBatch::new();
    b.put(TableId::NomState, Vec::new(), b"empty-key".to_vec());
    b.put(TableId::NomState, vec![0xff], b"ff".to_vec());
    b.put(
        TableId::NomState,
        vec![0xff, 0xff, 0x00],
        b"ffff00".to_vec(),
    );
    b.put(TableId::NomState, vec![0x01], b"one".to_vec());
    b.put(TableId::NomState, huge.clone(), huge.clone());
    b.put(TableId::Consensus, b"k".to_vec(), b"first".to_vec());
    b.put(TableId::Consensus, b"k".to_vec(), b"second".to_vec());
    assert_eq!(engine.commit_batch(b).unwrap(), 1);

    let s1 = engine.snapshot().unwrap();
    assert_eq!(s1.tx_id(), 1);
    assert_eq!(
        s1.get(TableId::NomState, b"").unwrap(),
        Some(b"empty-key".to_vec())
    );
    assert_eq!(
        s1.get(TableId::NomState, &huge).unwrap(),
        Some(huge.clone())
    );
    assert_eq!(
        s1.get(TableId::Consensus, b"k").unwrap(),
        Some(b"second".to_vec()),
        "last write wins"
    );
    assert_eq!(
        s1.get(TableId::ChainCache, b"k").unwrap(),
        None,
        "tables are isolated"
    );
    assert_eq!(
        s1.get(TableId::NomMeta, COMMIT_TX_ID_KEY).unwrap(),
        Some(1u64.to_be_bytes().to_vec())
    );

    let ff: Vec<_> = collect(s1.prefix_range(TableId::NomState, &[0xff]).unwrap())
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(ff, vec![vec![0xff], vec![0xff, 0xff, 0x00]]);
    let rev: Vec<_> = collect(s1.prefix_range(TableId::NomState, &[0xff]).unwrap())
        .into_iter()
        .rev()
        .map(|(k, _)| k)
        .collect();
    let rev_native: Vec<_> = s1
        .prefix_range(TableId::NomState, &[0xff])
        .unwrap()
        .rev()
        .map(|r| r.unwrap().0)
        .collect();
    assert_eq!(rev, rev_native);
    assert_eq!(
        collect(s1.prefix_range(TableId::NomState, b"").unwrap()).len(),
        5
    );
    assert!(collect(s1.range(TableId::NomState, &[0x05], &[0x02]).unwrap()).is_empty());

    let mut b = WriteBatch::new();
    b.delete(TableId::NomState, Vec::new());
    b.delete(TableId::NomState, b"absent".to_vec());
    assert_eq!(engine.commit_batch(b).unwrap(), 2);
    assert_eq!(
        engine.commit_batch(WriteBatch::new()).unwrap(),
        3,
        "empty batches still bump tx_id"
    );

    // Snapshot isolation: older snapshots keep their tx_id and contents.
    assert_eq!(s0.tx_id(), 0);
    assert_eq!(s0.get(TableId::NomState, &[0x01]).unwrap(), None);
    assert_eq!(
        s1.get(TableId::NomState, b"").unwrap(),
        Some(b"empty-key".to_vec())
    );
    let s3 = engine.snapshot().unwrap();
    assert_eq!(
        (s3.tx_id(), s3.get(TableId::NomState, b"").unwrap()),
        (3, None)
    );
}

#[test]
fn mem_engine_contract() {
    exercise_engine(&MemEngine::new());
}

#[test]
fn redb_engine_contract_reopen_and_dir_lock() {
    let dir = ScratchDir::new("zenon_store_redb").unwrap();
    {
        let engine = RedbEngine::open(dir.path(), 1 << 20).unwrap();
        exercise_engine(&engine);
        assert!(matches!(
            RedbEngine::open(dir.path(), 1 << 20),
            Err(StoreError::InvalidArgument(_))
        ));
    }
    let engine = RedbEngine::open(dir.path(), 1 << 20).unwrap();
    assert_eq!(
        engine.commit_tx_id().unwrap(),
        3,
        "tx_id persists across reopen"
    );
    assert_eq!(
        engine
            .snapshot()
            .unwrap()
            .get(TableId::NomState, &[0x01])
            .unwrap(),
        Some(b"one".to_vec())
    );
}

#[test]
fn prop_redb_mem_model_parity_tx_id_monotonic() {
    // fsync-bound (`Durability::Immediate` / `fdatasync`): capped at 48 cases to keep CI fast.
    check_prop_with(
        "prop_redb_mem_model_parity",
        PropConfig::from_env().cases(PropConfig::from_env().cases.min(48)),
        |g| {
            let dir = ScratchDir::new("zenon_store_redb_prop").map_err(|e| e.to_string())?;
            let mut redb = RedbEngine::open(dir.path(), 1 << 20).map_err(|e| e.to_string())?;
            let mem = MemEngine::new();
            let mut model: Model = Default::default();
            let key = |g: &mut zenon_testkit::Gen<'_>| -> Vec<u8> {
                let alphabet = [0x00u8, 0x01, 0x7f, 0xfe, 0xff];
                g.vec_of(0..=3, |g| *g.one_of(&alphabet))
            };
            let mut tx = 0u64;
            for _ in 0..g.range_usize(1..=8) {
                if g.range_u64(0..=6) == 0 {
                    drop(redb);
                    redb = RedbEngine::open(dir.path(), 1 << 20).map_err(|e| e.to_string())?;
                }
                let mut batch = WriteBatch::new();
                for _ in 0..g.range_usize(0..=6) {
                    let t = *g.one_of(&[
                        TableId::NomState,
                        TableId::ChainCache,
                        TableId::Consensus,
                        TableId::NomMeta,
                    ]);
                    let k = key(g);
                    if t == TableId::NomMeta && k == COMMIT_TX_ID_KEY {
                        continue;
                    }
                    if g.bool() {
                        let v = g.bytes(0..=8);
                        model[t.idx()].insert(k.clone(), v.clone());
                        batch.put(t, k, v);
                    } else {
                        model[t.idx()].remove(&k);
                        batch.delete(t, k);
                    }
                }
                tx += 1;
                prop_assert_eq!(
                    redb.commit_batch(batch.clone())
                        .map_err(|e| e.to_string())?,
                    tx
                );
                prop_assert_eq!(mem.commit_batch(batch).map_err(|e| e.to_string())?, tx);
                model[TableId::NomMeta.idx()]
                    .insert(COMMIT_TX_ID_KEY.to_vec(), tx.to_be_bytes().to_vec());

                let (rs, ms) = (
                    redb.snapshot().map_err(|e| e.to_string())?,
                    mem.snapshot().map_err(|e| e.to_string())?,
                );
                prop_assert_eq!((rs.tx_id(), ms.tx_id()), (tx, tx));
                for t in TableId::ALL {
                    let (start, end) = (key(g), key(g));
                    let want = model_range(&model[t.idx()], &start, &end);
                    let r = collect(rs.range(t, &start, &end).map_err(|e| e.to_string())?);
                    let m = collect(ms.range(t, &start, &end).map_err(|e| e.to_string())?);
                    prop_assert_eq!(&r, &want);
                    prop_assert_eq!(&m, &want);
                    let rr: Vec<_> = rs
                        .range(t, &start, &end)
                        .map_err(|e| e.to_string())?
                        .rev()
                        .map(|x| x.unwrap())
                        .collect();
                    prop_assert!(rr.iter().eq(want.iter().rev()));
                    let prefix = key(g);
                    let want_p: Vec<_> = model[t.idx()]
                        .iter()
                        .filter(|(k, _)| k.starts_with(&prefix))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    prop_assert_eq!(
                        collect(rs.prefix_range(t, &prefix).map_err(|e| e.to_string())?),
                        want_p.clone()
                    );
                    prop_assert_eq!(
                        collect(ms.prefix_range(t, &prefix).map_err(|e| e.to_string())?),
                        want_p
                    );
                    let probe = key(g);
                    let want_v = model[t.idx()].get(&probe).cloned();
                    prop_assert_eq!(
                        rs.get(t, &probe).map_err(|e| e.to_string())?,
                        want_v.clone()
                    );
                    prop_assert_eq!(ms.get(t, &probe).map_err(|e| e.to_string())?, want_v);
                }
            }
            Ok(())
        },
    );
}
