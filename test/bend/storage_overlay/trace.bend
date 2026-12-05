import Base
import ./storage_overlay.bend as M

# Deterministic trace printer for the storage_overlay formal model, consumed by
# layer-local Rust differential parity tests in crates/zenon-store/tests/bend_storage_overlay.rs.
# Self-contained (depends only on Base and ./storage_overlay.bend).
#
# Trace.one(q) format per Query variant:
#   QOverlay{base, actions, queries}
#     -> "ov gets" ++ <" none" | " <v>">... ++ " patch" ++ <" <k>:put:<v>" | " <k>:del">...
#   QBatch{base, actions, queries}
#     -> "batch gets" ++ <" none" | " <v>">... ++ " staged <n> frozen <m>"
#   QHotCache{shards, actions, snap, reader_tx, shard_idx, queries}
#     -> "hc txids" ++ <" <tx>">... ++ " reads" ++ <" none" | " <v>">...
#   QChainCache{rows, actions, queries}
#     -> "cc len <n> vals" ++ <" <v>">...
#
# Trace.run(qs) joins each Trace.one(q) with " | " (empty string on Nil{}).

def Trace.maybe_nat(+m: Maybe<&2, Nat>) -> String:
  match m:
    case None{}:
      "none"
    case Some{v}:
      Nat.show(v)

def Trace.ov_gets(+ov: M.Overlay, +base: +List<M.Kv>, +qs: +List<Nat>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{k, t}:
      " " ++ Trace.maybe_nat(M.Overlay.get(ov, base, k)) ++ Trace.ov_gets(ov, base, t)

def Trace.patch_op(+op: M.PatchOp) -> String:
  match op:
    case M.PatchDel{}:
      "del"
    case M.PatchPut{v}:
      "put:" ++ Nat.show(v)

def Trace.patch_items(+p: +List<M.PatchItem>) -> String:
  match p:
    case Nil{}:
      ""
    case Con{M.PatchItem{k, op}, t}:
      " " ++ Nat.show(k) ++ ":" ++ Trace.patch_op(op) ++ Trace.patch_items(t)

def Trace.batch_gets(+bs: M.BatchState, +qs: +List<Nat>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{k, t}:
      " " ++ Trace.maybe_nat(M.Batch.effective_get(bs, k)) ++ Trace.batch_gets(bs, t)

def Trace.shard_txids(+shs: +List<M.Shard>) -> String:
  match shs:
    case Nil{}:
      ""
    case Con{M.Shard{tx, _}, t}:
      " " ++ Nat.show(tx) ++ Trace.shard_txids(t)

def Trace.hc_reads(+sh: M.Shard, +reader_tx: Nat, +snap: +List<M.Kv>, +qs: +List<Nat>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{k, t}:
      " " ++ Trace.maybe_nat(M.Frontier.read(sh, reader_tx, snap, k)) ++ Trace.hc_reads(sh, reader_tx, snap, t)

def Trace.cc_vals(+rs: +List<M.CacheRow>, +qs: +List<Nat>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{q, t}:
      " " ++ Nat.show(M.ChainCache.find_value(rs, q)) ++ Trace.cc_vals(rs, t)

def Trace.one(+q: M.Query) -> String:
  match q:
    case M.QOverlay{base, actions, queries}:
      +ov = M.Overlay.run_actions(actions, M.Overlay.empty())
      "ov gets" ++ Trace.ov_gets(ov, base, queries) ++ " patch" ++ Trace.patch_items(M.Overlay.into_patch(ov))
    case M.QBatch{base, actions, queries}:
      +bs = M.Batch.run_actions(actions, M.Batch.init(base))
      "batch gets" ++ Trace.batch_gets(bs, queries) ++ " staged " ++ Nat.show(M.Patch.len(M.Batch.staging_of(bs))) ++ " frozen " ++ Nat.show(M.Patch.len(M.Batch.frozen_of(bs)))
    case M.QHotCache{shards, actions, snap, reader_tx, shard_idx, queries}:
      +shs = M.HotCache.run_actions(actions, shards)
      +sh = M.HotCache.get_shard(shs, shard_idx)
      "hc txids" ++ Trace.shard_txids(shs) ++ " reads" ++ Trace.hc_reads(sh, reader_tx, snap, queries)
    case M.QChainCache{rows, actions, queries}:
      +rs = M.ChainCache.run_actions(actions, rows)
      "cc len " ++ Nat.show(M.ChainCache.rows_len(rs)) ++ " vals" ++ Trace.cc_vals(rs, queries)

def Trace.join(+qs: +List<M.Query>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{q, Nil{}}:
      Trace.one(q)
    case Con{q, Con{q2, rest}}:
      Trace.one(q) ++ " | " ++ Trace.join(Con{q2, rest})

def Trace.run(+qs: +List<M.Query>) -> String:
  Trace.join(qs)
