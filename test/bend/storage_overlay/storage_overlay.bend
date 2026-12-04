import Base

# A formal model of Zenon v2's storage overlay, lexicographic Patch determinism,
# Stage-5 double-buffered BatchCommitter & rb_patch left-inverse, 256-shard
# HotStateCache C1 coherence, and ChainCache 3-state [0x01] shadow & pruning
# (crates/zenon-store/src/{overlay,patch,batch_committer,hot_cache,historical}.rs
# and zenon-chain ChainCache [0x01] empty-value tagging).
#
#   crate / subsystem                           model
#   -----------------                           -----
#   FlatOverlay save/reset/done & ValueSpan     Overlay.{put,delete,save,reset,done,get}
#   FlatOverlay::into_sorted_patch / Dump       Patch.insert_sorted / Overlay.into_patch
#   StagedBatchView & Stage-5 flusher           Batch.{stage,freeze_flush,flush_frozen,drain,pop}
#   0-miss rb_patch synthesis & native delete   Patch.{synth_rb_map,synth_rb_staged,apply_to_map}
#   HotStateCache C1 committed_tx_id == T       Shard.{prefetch_fill,read_for_tx} / HotCache.step_tx
#   ChainCache [0x01] shadow & baseline prune   ChainCache.{put,write_empty,phys_delete,find_value,prune}

# =============================================================================
# 0. Base Key-Value Map (NomState with native physical deletes)
# =============================================================================

type Kv is Data:
  Kv{key: Nat, val: Nat}

def KvMap.get(+m: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:
  match m:
    case Nil{}:
      None{}
    case Con{Kv{hk, hv}, t}:
      Bool.pick(Maybe<&2, Nat>, Nat.is_eq(k, hk), Some{hv}, KvMap.get(t, k))

def KvMap.del(+m: +List<Kv>, +k: Nat) -> +List<Kv>:
  match m:
    case Nil{}:
      Nil{}
    case Con{Kv{hk, hv}, t}:
      Bool.pick(+List<Kv>, Nat.is_eq(hk, k), KvMap.del(t, k), Con{Kv{hk, hv}, KvMap.del(t, k)})

def KvMap.set(+m: +List<Kv>, +k: Nat, +v: Nat) -> +List<Kv>:
  Con{Kv{k, v}, KvMap.del(m, k)}

# =============================================================================
# 1. FlatOverlay: nested save/reset/done & untouched-vs-tombstone exactness
# =============================================================================

type ValueSpan is Data:
  Live{val: Nat}
  Deleted{}

# Slot state for a key inside FlatOverlay's entry table:
#   Untouched{}    <-> None             (falls through to base, omitted from Patch)
#   Touched{span}  <-> Some(ValueSpan)  (Live{v} or explicit Deleted{} tombstone)
type Slot is Data:
  Untouched{}
  Touched{span: ValueSpan}

type OvEntry is Data:
  OvEntry{key: Nat, slot: Slot}

type UndoEntry is Data:
  UndoEntry{key: Nat, prev: Slot}

type Overlay is Data:
  Overlay{entries: +List<OvEntry>, undo: +List<UndoEntry>, saved_cp: Maybe<&2, Nat>}

type OvOp is Data:
  OvPut{key: Nat, val: Nat}
  OvDel{key: Nat}

type OvAction is Data:
  ActPut{key: Nat, val: Nat}
  ActDel{key: Nat}
  ActSave{}
  ActReset{}
  ActDone{}

def Undo.len(+u: +List<UndoEntry>) -> Nat:
  match u:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Undo.len(t)

def Overlay.entries_of(+ov: Overlay) -> +List<OvEntry>:
  match ov:
    case Overlay{es, u, cp}:
      es

def Overlay.undo_of(+ov: Overlay) -> +List<UndoEntry>:
  match ov:
    case Overlay{es, u, cp}:
      u

def Overlay.cp_of(+ov: Overlay) -> Maybe<&2, Nat>:
  match ov:
    case Overlay{es, u, cp}:
      cp

def Overlay.empty() -> Overlay:
  Overlay{Nil{}, Nil{}, None{}}

def Overlay.slot_of(+es: +List<OvEntry>, +k: Nat) -> Slot:
  match es:
    case Nil{}:
      Untouched{}
    case Con{OvEntry{hk, hs}, t}:
      Bool.pick(Slot, Nat.is_eq(k, hk), hs, Overlay.slot_of(t, k))

def Overlay.remove_key(+es: +List<OvEntry>, +k: Nat) -> +List<OvEntry>:
  match es:
    case Nil{}:
      Nil{}
    case Con{OvEntry{hk, hs}, t}:
      Bool.pick(+List<OvEntry>, Nat.is_eq(hk, k), Overlay.remove_key(t, k), Con{OvEntry{hk, hs}, Overlay.remove_key(t, k)})

# Keeps the entry indexed even when slot == Untouched{} (modeling OpenIndex slot
# retention after reset(), so get() must fall through on Untouched{}).
def Overlay.set_slot(+es: +List<OvEntry>, +k: Nat, +s: Slot) -> +List<OvEntry>:
  Con{OvEntry{k, s}, Overlay.remove_key(es, k)}

def Overlay.get_slot(+s: Slot, +fallback: Maybe<&2, Nat>) -> Maybe<&2, Nat>:
  match s:
    case Untouched{}:
      fallback
    case Touched{Live{v}}:
      Some{v}
    case Touched{Deleted{}}:
      None{}

def Overlay.get_over(+ov: Overlay, +fallback: Maybe<&2, Nat>, +k: Nat) -> Maybe<&2, Nat>:
  match ov:
    case Overlay{es, u, cp}:
      Overlay.get_slot(Overlay.slot_of(es, k), fallback)

def Overlay.get(+ov: Overlay, +base: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:
  Overlay.get_over(ov, KvMap.get(base, k), k)

def Overlay.put(+ov: Overlay, +k: Nat, +v: Nat) -> Overlay:
  match ov:
    case Overlay{es, u, cp}:
      +prev = Overlay.slot_of(es, k)
      Overlay{Overlay.set_slot(es, k, Touched{Live{v}}), Con{UndoEntry{k, prev}, u}, cp}

def Overlay.delete(+ov: Overlay, +k: Nat) -> Overlay:
  match ov:
    case Overlay{es, u, cp}:
      +prev = Overlay.slot_of(es, k)
      Overlay{Overlay.set_slot(es, k, Touched{Deleted{}}), Con{UndoEntry{k, prev}, u}, cp}

def Overlay.apply_op(+ov: Overlay, +op: OvOp) -> Overlay:
  match op:
    case OvPut{k, v}:
      Overlay.put(ov, k, v)
    case OvDel{k}:
      Overlay.delete(ov, k)

def Overlay.apply_ops(+ops: +List<OvOp>, +ov: Overlay) -> Overlay:
  match ops:
    case Nil{}:
      ov
    case Con{op, t}:
      Overlay.apply_ops(t, Overlay.apply_op(ov, op))

def Overlay.save(+ov: Overlay) -> Overlay:
  match ov:
    case Overlay{es, u, cp}:
      Overlay{es, u, Some{Undo.len(u)}}

def Overlay.done(+ov: Overlay) -> Overlay:
  match ov:
    case Overlay{es, u, cp}:
      Overlay{es, u, None{}}

def Overlay.restore_slot(+es: +List<OvEntry>, +k: Nat, +prev: Slot) -> +List<OvEntry>:
  match prev:
    case Untouched{}:
      Overlay.set_slot(es, k, Untouched{})
    case Touched{sp}:
      Overlay.set_slot(es, k, Touched{sp})

def Overlay.unwind(+u: +List<UndoEntry>, +es: +List<OvEntry>, +cp: Nat) -> Overlay:
  match u:
    case Nil{}:
      Overlay{es, Nil{}, None{}}
    case Con{UndoEntry{k, prev}, rest}:
      Bool.pick(Overlay, Nat.is_gt(1n+Undo.len(rest), cp), Overlay.unwind(rest, Overlay.restore_slot(es, k, prev), cp), Overlay{es, Con{UndoEntry{k, prev}, rest}, None{}})

def Overlay.reset(+ov: Overlay) -> Overlay:
  match ov:
    case Overlay{es, u, None{}}:
      Overlay{es, u, None{}}
    case Overlay{es, u, Some{cp}}:
      Overlay.unwind(u, es, cp)

def Overlay.apply_action(+ov: Overlay, +a: OvAction) -> Overlay:
  match a:
    case ActPut{k, v}:
      Overlay.put(ov, k, v)
    case ActDel{k}:
      Overlay.delete(ov, k)
    case ActSave{}:
      Overlay.save(ov)
    case ActReset{}:
      Overlay.reset(ov)
    case ActDone{}:
      Overlay.done(ov)

def Overlay.run_actions(+as: +List<OvAction>, +ov: Overlay) -> Overlay:
  match as:
    case Nil{}:
      ov
    case Con{a, t}:
      Overlay.run_actions(t, Overlay.apply_action(ov, a))

# =============================================================================
# 2. Canonical Lexicographic Patch & ChangesHash Determinism
# =============================================================================

type PatchOp is Data:
  PatchDel{}          # 0x00 delete record
  PatchPut{val: Nat}  # 0x01 put record

type PatchItem is Data:
  PatchItem{key: Nat, op: PatchOp}

def Patch.len(+p: +List<PatchItem>) -> Nat:
  match p:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Patch.len(t)

def Patch.lookup(+p: +List<PatchItem>, +k: Nat) -> Maybe<&2, PatchOp>:
  match p:
    case Nil{}:
      None{}
    case Con{PatchItem{hk, hop}, t}:
      Bool.pick(Maybe<&2, PatchOp>, Nat.is_eq(k, hk), Some{hop}, Patch.lookup(t, k))

def Patch.insert_sorted.cmp(+c: Cmp, +k: Nat, +op: PatchOp, +hk: Nat, +hop: PatchOp, +t: +List<PatchItem>, +rec: +List<PatchItem>) -> +List<PatchItem>:
  match c:
    case LT{}:
      Con{PatchItem{k, op}, Con{PatchItem{hk, hop}, t}}
    case EQ{}:
      Con{PatchItem{k, op}, t}
    case GT{}:
      Con{PatchItem{hk, hop}, rec}

def Patch.insert_sorted(+p: +List<PatchItem>, +k: Nat, +op: PatchOp) -> +List<PatchItem>:
  match p:
    case Nil{}:
      [PatchItem{k, op}]
    case Con{PatchItem{hk, hop}, t}:
      Patch.insert_sorted.cmp(Nat.cmp(k, hk), k, op, hk, hop, t, Patch.insert_sorted(t, k, op))

def Patch.all_gt(+p: +List<PatchItem>, +k: Nat) -> Bool:
  match p:
    case Nil{}:
      True{}
    case Con{PatchItem{hk, _}, t}:
      Bool.and(Nat.is_lt(k, hk), Patch.all_gt(t, hk))

def Patch.is_strictly_sorted(+p: +List<PatchItem>) -> Bool:
  match p:
    case Nil{}:
      True{}
    case Con{PatchItem{hk, _}, t}:
      Patch.all_gt(t, hk)

def Patch.remove(+p: +List<PatchItem>, +k: Nat) -> +List<PatchItem>:
  match p:
    case Nil{}:
      Nil{}
    case Con{PatchItem{hk, hop}, t}:
      Bool.pick(+List<PatchItem>, Nat.is_eq(hk, k), Patch.remove(t, k), Con{PatchItem{hk, hop}, Patch.remove(t, k)})

def Overlay.into_patch_entries(+es: +List<OvEntry>) -> +List<PatchItem>:
  match es:
    case Nil{}:
      Nil{}
    case Con{OvEntry{k, Untouched{}}, t}:
      Patch.remove(Overlay.into_patch_entries(t), k)
    case Con{OvEntry{k, Touched{Live{v}}}, t}:
      Patch.insert_sorted(Overlay.into_patch_entries(t), k, PatchPut{v})
    case Con{OvEntry{k, Touched{Deleted{}}}, t}:
      Patch.insert_sorted(Overlay.into_patch_entries(t), k, PatchDel{})

def Overlay.into_patch(+ov: Overlay) -> +List<PatchItem>:
  match ov:
    case Overlay{es, u, cp}:
      Overlay.into_patch_entries(es)

# =============================================================================
# 3. Stage-5 Double-Buffered BatchCommitter & rb_patch Left-Inverse
# =============================================================================

def Patch.apply_item(+item: PatchItem, +m: +List<Kv>) -> +List<Kv>:
  match item:
    case PatchItem{k, PatchPut{v}}:
      KvMap.set(m, k, v)
    case PatchItem{k, PatchDel{}}:
      KvMap.del(m, k)

# Applies a patch to a NomState Map with native physical deletes (KvMap.del).
def Patch.apply_to_map(+p: +List<PatchItem>, +m: +List<Kv>) -> +List<Kv>:
  match p:
    case Nil{}:
      m
    case Con{item, t}:
      Patch.apply_item(item, Patch.apply_to_map(t, m))

# Composes newer patch over older patch (newer overrides older on same key).
def Patch.compose(+newer: +List<PatchItem>, +older: +List<PatchItem>) -> +List<PatchItem>:
  match newer:
    case Nil{}:
      older
    case Con{PatchItem{k, op}, t}:
      Patch.insert_sorted(Patch.compose(t, older), k, op)

def Patch.read_over.go(+m: Maybe<&2, PatchOp>, +fallback: Maybe<&2, Nat>) -> Maybe<&2, Nat>:
  match m:
    case None{}:
      fallback
    case Some{PatchDel{}}:
      None{}
    case Some{PatchPut{v}}:
      Some{v}

def Patch.read_over(+p: +List<PatchItem>, +fallback: Maybe<&2, Nat>, +k: Nat) -> Maybe<&2, Nat>:
  Patch.read_over.go(Patch.lookup(p, k), fallback)

type BatchState is Data:
  BatchState{base: +List<Kv>, frozen: +List<PatchItem>, staging: +List<PatchItem>, rbs: +List<+List<PatchItem>>}

type BatchOp is Data:
  BStage{patch: +List<PatchItem>}
  BFreezeFlush{}
  BFlushFrozen{}

type BatchAction is Data:
  BAStage{patch: +List<PatchItem>}
  BAFreezeFlush{}
  BAFlushFrozen{}
  BADrain{}
  BAPop{}

def Batch.init(+base: +List<Kv>) -> BatchState:
  BatchState{base, Nil{}, Nil{}, Nil{}}

def Batch.base_of(+bs: BatchState) -> +List<Kv>:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      base

def Batch.frozen_of(+bs: BatchState) -> +List<PatchItem>:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      frozen

def Batch.staging_of(+bs: BatchState) -> +List<PatchItem>:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      staging

# Stage-4 read hierarchy: B_staging -> B_frozen -> base.
def Batch.read_staged(+staging: +List<PatchItem>, +frozen: +List<PatchItem>, +base: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:
  +from_frozen = Patch.read_over(frozen, KvMap.get(base, k), k)
  Patch.read_over(staging, from_frozen, k)

def Batch.effective_get(+bs: BatchState, +k: Nat) -> Maybe<&2, Nat>:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      Batch.read_staged(staging, frozen, base, k)

def Batch.read_full_state(+ov: Overlay, +bs: BatchState, +k: Nat) -> Maybe<&2, Nat>:
  Overlay.get_over(ov, Batch.effective_get(bs, k), k)

# Inverse rb_patch entry from prior value:
#   prior == Some{old_v} -> PatchPut{old_v} (restores value after overwrite or native delete)
#   prior == None{}      -> PatchDel{}      (removes key after put-over-absent or no-op delete)
def Patch.synth_rb_entry(+k: Nat, +prior: Maybe<&2, Nat>) -> PatchItem:
  match prior:
    case None{}:
      PatchItem{k, PatchDel{}}
    case Some{old_v}:
      PatchItem{k, PatchPut{old_v}}

def Patch.synth_rb_map(+fwd: +List<PatchItem>, +m: +List<Kv>) -> +List<PatchItem>:
  match fwd:
    case Nil{}:
      Nil{}
    case Con{PatchItem{k, _}, t}:
      Con{Patch.synth_rb_entry(k, KvMap.get(m, k)), Patch.synth_rb_map(t, m)}

def Patch.synth_rb_staged(+fwd: +List<PatchItem>, +bs: BatchState) -> +List<PatchItem>:
  match fwd:
    case Nil{}:
      Nil{}
    case Con{PatchItem{k, _}, t}:
      Con{Patch.synth_rb_entry(k, Batch.effective_get(bs, k)), Patch.synth_rb_staged(t, bs)}

def Batch.stage(+bs: BatchState, +fwd: +List<PatchItem>) -> BatchState:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      +rb = Patch.synth_rb_staged(fwd, BatchState{base, frozen, staging, rbs})
      BatchState{base, frozen, Patch.compose(fwd, staging), Con{rb, rbs}}

def Batch.flush_frozen(+bs: BatchState) -> BatchState:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      BatchState{Patch.apply_to_map(frozen, base), Nil{}, staging, rbs}

def Batch.freeze_flush(+bs: BatchState) -> BatchState:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      BatchState{Patch.apply_to_map(frozen, base), staging, Nil{}, rbs}

def Batch.drain(+bs: BatchState) -> BatchState:
  match bs:
    case BatchState{base, frozen, staging, rbs}:
      +b1 = Patch.apply_to_map(frozen, base)
      +b2 = Patch.apply_to_map(staging, b1)
      BatchState{b2, Nil{}, Nil{}, rbs}

def Batch.pop_drained(+bs: BatchState) -> BatchState:
  match bs:
    case BatchState{base, frozen, staging, Nil{}}:
      BatchState{base, Nil{}, Nil{}, Nil{}}
    case BatchState{base, frozen, staging, Con{rb, rest}}:
      BatchState{Patch.apply_to_map(rb, base), Nil{}, Nil{}, rest}

def Batch.pop_one(+bs: BatchState) -> BatchState:
  Batch.pop_drained(Batch.drain(bs))

def Batch.pop_n(+n: Nat, +bs: BatchState) -> BatchState:
  match n:
    case 0n:
      bs
    case 1n+np:
      Batch.pop_n(np, Batch.pop_one(bs))

def Batch.step(+bs: BatchState, +op: BatchOp) -> BatchState:
  match op:
    case BStage{p}:
      Batch.stage(bs, p)
    case BFreezeFlush{}:
      Batch.freeze_flush(bs)
    case BFlushFrozen{}:
      Batch.flush_frozen(bs)

def Batch.run(+ops: +List<BatchOp>, +bs: BatchState) -> BatchState:
  match ops:
    case Nil{}:
      bs
    case Con{op, t}:
      Batch.run(t, Batch.step(bs, op))

def Batch.stage_heights(+hs: +List<+List<PatchItem>>, +bs: BatchState) -> BatchState:
  match hs:
    case Nil{}:
      bs
    case Con{h, t}:
      Batch.stage_heights(t, Batch.stage(bs, h))

def Batch.run_actions(+as: +List<BatchAction>, +bs: BatchState) -> BatchState:
  match as:
    case Nil{}:
      bs
    case Con{BAStage{p}, t}:
      Batch.run_actions(t, Batch.stage(bs, p))
    case Con{BAFreezeFlush{}, t}:
      Batch.run_actions(t, Batch.freeze_flush(bs))
    case Con{BAFlushFrozen{}, t}:
      Batch.run_actions(t, Batch.flush_frozen(bs))
    case Con{BADrain{}, t}:
      Batch.run_actions(t, Batch.drain(bs))
    case Con{BAPop{}, t}:
      Batch.run_actions(t, Batch.pop_one(bs))

# Serial reference model: ignores double-buffering flush/freeze boundaries and
# applies every height's patch directly to the base map.
def Serial.step(+m: +List<Kv>, +op: BatchOp) -> +List<Kv>:
  match op:
    case BStage{p}:
      Patch.apply_to_map(p, m)
    case BFreezeFlush{}:
      m
    case BFlushFrozen{}:
      m

def Serial.run(+ops: +List<BatchOp>, +m: +List<Kv>) -> +List<Kv>:
  match ops:
    case Nil{}:
      m
    case Con{op, t}:
      Serial.run(t, Serial.step(m, op))

def Patches.len(+hs: +List<+List<PatchItem>>) -> Nat:
  match hs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+Patches.len(t)

def Patches.all_sorted(+hs: +List<+List<PatchItem>>) -> Bool:
  match hs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(Patch.is_strictly_sorted(h), Patches.all_sorted(t))

# =============================================================================
# 4. HotStateCache C1 committed_tx_id == T Coherence Contract
# =============================================================================

type CachedVal is Data:
  CacheAbsent{}
  CachePresent{val: Nat}

type CacheEntry is Data:
  CacheEntry{key: Nat, val: CachedVal}

type Shard is Data:
  Shard{committed_tx_id: Nat, entries: +List<CacheEntry>}

type ShardMut is Data:
  ShardMut{shard_idx: Nat, patch: +List<PatchItem>}

type HotAction is Data:
  HAPrefetch{shard_idx: Nat, snap_tx_id: Nat, key: Nat, val: CachedVal}
  HACommit{cur_tx: Nat, is_pop: Bool, muts: +List<ShardMut>}

def Cache.from_maybe(+m: Maybe<&2, Nat>) -> CachedVal:
  match m:
    case None{}:
      CacheAbsent{}
    case Some{v}:
      CachePresent{v}

def Cache.to_maybe(+c: CachedVal) -> Maybe<&2, Nat>:
  match c:
    case CacheAbsent{}:
      None{}
    case CachePresent{v}:
      Some{v}

def CacheEntries.get(+es: +List<CacheEntry>, +k: Nat) -> Maybe<&2, CachedVal>:
  match es:
    case Nil{}:
      None{}
    case Con{CacheEntry{hk, hv}, t}:
      Bool.pick(Maybe<&2, CachedVal>, Nat.is_eq(k, hk), Some{hv}, CacheEntries.get(t, k))

def CacheEntries.del(+es: +List<CacheEntry>, +k: Nat) -> +List<CacheEntry>:
  match es:
    case Nil{}:
      Nil{}
    case Con{CacheEntry{hk, hv}, t}:
      Bool.pick(+List<CacheEntry>, Nat.is_eq(hk, k), CacheEntries.del(t, k), Con{CacheEntry{hk, hv}, CacheEntries.del(t, k)})

def CacheEntries.set(+es: +List<CacheEntry>, +k: Nat, +v: CachedVal) -> +List<CacheEntry>:
  Con{CacheEntry{k, v}, CacheEntries.del(es, k)}

def CacheEntries.apply_item(+item: PatchItem, +es: +List<CacheEntry>) -> +List<CacheEntry>:
  match item:
    case PatchItem{k, PatchPut{v}}:
      CacheEntries.set(es, k, CachePresent{v})
    case PatchItem{k, PatchDel{}}:
      CacheEntries.set(es, k, CacheAbsent{})

def CacheEntries.apply_patch(+p: +List<PatchItem>, +es: +List<CacheEntry>) -> +List<CacheEntry>:
  match p:
    case Nil{}:
      es
    case Con{item, t}:
      CacheEntries.apply_item(item, CacheEntries.apply_patch(t, es))

def Shard.tx_id(+sh: Shard) -> Nat:
  match sh:
    case Shard{tx, es}:
      tx

# C1 Rule 3: Stage-3 prefetcher fill is discarded unless snap_tx_id == shard.committed_tx_id.
def Shard.prefetch_fill(+sh: Shard, +snap_tx_id: Nat, +k: Nat, +val: CachedVal) -> Shard:
  match sh:
    case Shard{tx, es}:
      Bool.pick(Shard, Nat.is_eq(snap_tx_id, tx), Shard{tx, CacheEntries.set(es, k, val)}, Shard{tx, es})

# C1 Rule 4: Reader on FrontierView(T) may read shard ONLY when shard.committed_tx_id == T.
def Shard.read_for_tx(+sh: Shard, +reader_tx_id: Nat, +k: Nat) -> Maybe<&2, CachedVal>:
  match sh:
    case Shard{tx, es}:
      Bool.pick(Maybe<&2, CachedVal>, Nat.is_eq(tx, reader_tx_id), CacheEntries.get(es, k), None{})

def Frontier.read.go(+hit: Maybe<&2, CachedVal>, +snap: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:
  match hit:
    case None{}:
      KvMap.get(snap, k)
    case Some{cv}:
      Cache.to_maybe(cv)

def Frontier.read(+sh: Shard, +reader_tx_id: Nat, +snap: +List<Kv>, +k: Nat) -> Maybe<&2, Nat>:
  Frontier.read.go(Shard.read_for_tx(sh, reader_tx_id, k), snap, k)

def Shard.apply_patch(+sh: Shard, +new_tx_id: Nat, +p: +List<PatchItem>) -> Shard:
  match sh:
    case Shard{tx, es}:
      Shard{new_tx_id, CacheEntries.apply_patch(p, es)}

# C1 Rule 2: BOTH commit and pop() strictly advance committed_tx_id = prev + 1
# (never reusing an old tx_id on pop()).
def HotCache.next_tx_id(+cur_tx: Nat, +is_pop: Bool) -> Nat:
  match is_pop:
    case False{}:
      1n+cur_tx
    case True{}:
      1n+cur_tx

def ShardMuts.patch_for(+muts: +List<ShardMut>, +idx: Nat) -> +List<PatchItem>:
  match muts:
    case Nil{}:
      Nil{}
    case Con{ShardMut{si, p}, t}:
      Bool.pick(+List<PatchItem>, Nat.is_eq(si, idx), Patch.compose(p, ShardMuts.patch_for(t, idx)), ShardMuts.patch_for(t, idx))

def HotCache.step_shards_go(+shards: +List<Shard>, +idx: Nat, +new_tx: Nat, +muts: +List<ShardMut>) -> +List<Shard>:
  match shards:
    case Nil{}:
      Nil{}
    case Con{sh, t}:
      Con{Shard.apply_patch(sh, new_tx, ShardMuts.patch_for(muts, idx)), HotCache.step_shards_go(t, 1n+idx, new_tx, muts)}

def HotCache.step_tx(+shards: +List<Shard>, +cur_tx: Nat, +is_pop: Bool, +muts: +List<ShardMut>) -> +List<Shard>:
  +new_tx = HotCache.next_tx_id(cur_tx, is_pop)
  HotCache.step_shards_go(shards, 0n, new_tx, muts)

def HotCache.all_shards_at(+shards: +List<Shard>, +tx: Nat) -> Bool:
  match shards:
    case Nil{}:
      True{}
    case Con{Shard{stx, _}, t}:
      Bool.and(Nat.is_eq(stx, tx), HotCache.all_shards_at(t, tx))

def HotCache.prefetch_at(+shards: +List<Shard>, +idx: Nat, +snap_tx: Nat, +k: Nat, +v: CachedVal) -> +List<Shard>:
  match shards idx:
    case Nil{} _:
      Nil{}
    case Con{sh, t} 0n:
      Con{Shard.prefetch_fill(sh, snap_tx, k, v), t}
    case Con{sh, t} 1n+ip:
      Con{sh, HotCache.prefetch_at(t, ip, snap_tx, k, v)}

def HotCache.get_shard(+shards: +List<Shard>, +idx: Nat) -> Shard:
  match shards idx:
    case Nil{} _:
      Shard{0n, Nil{}}
    case Con{sh, t} 0n:
      sh
    case Con{sh, t} 1n+ip:
      HotCache.get_shard(t, ip)

def HotCache.run_actions(+as: +List<HotAction>, +shards: +List<Shard>) -> +List<Shard>:
  match as:
    case Nil{}:
      shards
    case Con{HAPrefetch{si, stx, k, v}, t}:
      HotCache.run_actions(t, HotCache.prefetch_at(shards, si, stx, k, v))
    case Con{HACommit{cur_tx, is_pop, muts}, t}:
      HotCache.run_actions(t, HotCache.step_tx(shards, cur_tx, is_pop, muts))

# =============================================================================
# 5. ChainCache 3-State [0x01] Empty-Value Shadow & Baseline-Preserving Prune
# =============================================================================

# 3-state ChainCache entry at height h:
#   - Absent (physically removed from B+Tree: not present in list)
#   - CacheEmpty{}    <-> 1-byte [0x01] value written by CacheExtractor::delete
#   - CacheVal{val}   <-> [0x01] || val written by CacheExtractor::put
type CacheCell is Data:
  CacheEmpty{}
  CacheVal{val: Nat}

type CacheRow is Data:
  CacheRow{height: Nat, cell: CacheCell}

type CacheAction is Data:
  CAPut{height: Nat, val: Nat}
  CAEmpty{height: Nat}
  CAPhysDel{height: Nat}
  CAPrune{ack_h: Nat}

def ChainCache.cell_to_val(+c: CacheCell) -> Nat:
  match c:
    case CacheEmpty{}:
      0n
    case CacheVal{v}:
      v

def ChainCache.rows_len(+rs: +List<CacheRow>) -> Nat:
  match rs:
    case Nil{}:
      0n
    case Con{_, t}:
      1n+ChainCache.rows_len(t)

def ChainCache.all_gt(+rs: +List<CacheRow>, +h: Nat) -> Bool:
  match rs:
    case Nil{}:
      True{}
    case Con{CacheRow{rh, _}, t}:
      Bool.and(Nat.is_lt(h, rh), ChainCache.all_gt(t, rh))

def ChainCache.is_sorted(+rs: +List<CacheRow>) -> Bool:
  match rs:
    case Nil{}:
      True{}
    case Con{CacheRow{rh, _}, t}:
      ChainCache.all_gt(t, rh)

def ChainCache.all_le(+rs: +List<CacheRow>, +bound: Nat) -> Bool:
  match rs:
    case Nil{}:
      True{}
    case Con{CacheRow{rh, _}, t}:
      Bool.and(Nat.is_le(rh, bound), ChainCache.all_le(t, bound))

def ChainCache.has_height(+rs: +List<CacheRow>, +h: Nat) -> Bool:
  match rs:
    case Nil{}:
      False{}
    case Con{CacheRow{rh, _}, t}:
      Bool.or(Nat.is_eq(rh, h), ChainCache.has_height(t, h))

def ChainCache.count_le(+rs: +List<CacheRow>, +bound: Nat) -> Nat:
  match rs:
    case Nil{}:
      0n
    case Con{CacheRow{rh, _}, t}:
      Bool.pick(Nat, Nat.is_le(rh, bound), 1n+ChainCache.count_le(t, bound), ChainCache.count_le(t, bound))

def ChainCache.upsert.cmp(+c: Cmp, +h: Nat, +cell: CacheCell, +rh: Nat, +rc: CacheCell, +t: +List<CacheRow>, +rec: +List<CacheRow>) -> +List<CacheRow>:
  match c:
    case LT{}:
      Con{CacheRow{h, cell}, Con{CacheRow{rh, rc}, t}}
    case EQ{}:
      Con{CacheRow{h, cell}, t}
    case GT{}:
      Con{CacheRow{rh, rc}, rec}

def ChainCache.upsert(+rs: +List<CacheRow>, +h: Nat, +cell: CacheCell) -> +List<CacheRow>:
  match rs:
    case Nil{}:
      [CacheRow{h, cell}]
    case Con{CacheRow{rh, rc}, t}:
      ChainCache.upsert.cmp(Nat.cmp(h, rh), h, cell, rh, rc, t, ChainCache.upsert(t, h, cell))

def ChainCache.put(+rs: +List<CacheRow>, +h: Nat, +v: Nat) -> +List<CacheRow>:
  ChainCache.upsert(rs, h, CacheVal{v})

# Physical delete (used by pop() rollback and prune_account_cache).
def ChainCache.phys_delete(+rs: +List<CacheRow>, +h: Nat) -> +List<CacheRow>:
  match rs:
    case Nil{}:
      Nil{}
    case Con{CacheRow{rh, rc}, t}:
      Bool.pick(+List<CacheRow>, Nat.is_eq(rh, h), ChainCache.phys_delete(t, h), Con{CacheRow{rh, rc}, ChainCache.phys_delete(t, h)})

# Logical delete (CacheExtractor::delete): writes 1-byte [0x01] CacheEmpty{},
# shadowing heights < h in reverse find_value lookup.
def ChainCache.write_empty(+rs: +List<CacheRow>, +h: Nat) -> +List<CacheRow>:
  ChainCache.upsert(rs, h, CacheEmpty{})

def ChainCache.find_cell_go(+rs: +List<CacheRow>, +q: Nat, +best: Maybe<&2, CacheCell>) -> Maybe<&2, CacheCell>:
  match rs:
    case Nil{}:
      best
    case Con{CacheRow{rh, rc}, t}:
      Bool.pick(Maybe<&2, CacheCell>, Nat.is_le(rh, q), ChainCache.find_cell_go(t, q, Some{rc}), best)

def ChainCache.find_cell(+rs: +List<CacheRow>, +q: Nat) -> Maybe<&2, CacheCell>:
  ChainCache.find_cell_go(rs, q, None{})

def ChainCache.unwrap_cell(+m: Maybe<&2, CacheCell>) -> Nat:
  match m:
    case None{}:
      0n
    case Some{c}:
      ChainCache.cell_to_val(c)

def ChainCache.find_value(+rs: +List<CacheRow>, +q: Nat) -> Nat:
  ChainCache.unwrap_cell(ChainCache.find_cell(rs, q))

def ChainCache.cons_opt(+m: Maybe<&2, CacheRow>, +t: +List<CacheRow>) -> +List<CacheRow>:
  match m:
    case None{}:
      t
    case Some{r}:
      Con{r, t}

# Baseline-preserving prune_account_cache(ack_h): drops all strictly expired
# entries < baseline_h while retaining the single highest entry <= ack_h as
# baseline and all entries > ack_h.
def ChainCache.prune_go(+rs: +List<CacheRow>, +ack_h: Nat, +base: Maybe<&2, CacheRow>) -> +List<CacheRow>:
  match rs:
    case Nil{}:
      ChainCache.cons_opt(base, Nil{})
    case Con{CacheRow{rh, rc}, t}:
      Bool.pick(+List<CacheRow>, Nat.is_le(rh, ack_h), ChainCache.prune_go(t, ack_h, Some{CacheRow{rh, rc}}), ChainCache.cons_opt(base, Con{CacheRow{rh, rc}, t}))

def ChainCache.prune(+rs: +List<CacheRow>, +ack_h: Nat) -> +List<CacheRow>:
  ChainCache.prune_go(rs, ack_h, None{})

def ChainCache.run_actions(+as: +List<CacheAction>, +rs: +List<CacheRow>) -> +List<CacheRow>:
  match as:
    case Nil{}:
      rs
    case Con{CAPut{h, v}, t}:
      ChainCache.run_actions(t, ChainCache.put(rs, h, v))
    case Con{CAEmpty{h}, t}:
      ChainCache.run_actions(t, ChainCache.write_empty(rs, h))
    case Con{CAPhysDel{h}, t}:
      ChainCache.run_actions(t, ChainCache.phys_delete(rs, h))
    case Con{CAPrune{ack_h}, t}:
      ChainCache.run_actions(t, ChainCache.prune(rs, ack_h))

# =============================================================================
# Trace query envelope (consumed by trace.bend for Rust differential testing)
# =============================================================================

type Query is Data:
  QOverlay{base: +List<Kv>, actions: +List<OvAction>, queries: +List<Nat>}
  QBatch{base: +List<Kv>, actions: +List<BatchAction>, queries: +List<Nat>}
  QHotCache{shards: +List<Shard>, actions: +List<HotAction>, snap: +List<Kv>, reader_tx: Nat, shard_idx: Nat, queries: +List<Nat>}
  QChainCache{rows: +List<CacheRow>, actions: +List<CacheAction>, queries: +List<Nat>}
