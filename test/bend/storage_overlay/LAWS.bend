import Base
import ./storage_overlay.bend as M

# The rule: Zenon v2's storage overlay, lexicographic Patch determinism,
# Stage-5 double-buffered BatchCommitter & rb_patch left-inverse, HotStateCache
# C1 committed_tx_id == T coherence, and ChainCache 3-state [0x01] empty-value
# shadow & baseline-preserving prune hold universally over all inputs.
#
# 24 universal laws across 5 domains:
#   1-7.   FlatOverlay nested save/reset/done & untouched-vs-tombstone exactness
#   8-10.  Lexicographic ChangesHash / Patch determinism
#   11-16. BatchCommitter Stage-5 read hierarchy & rb_patch left-inverse
#   17-20. HotStateCache C1 committed_tx_id == T coherence contract
#   21-24. ChainCache 3-state [0x01] empty-value shadow & baseline-preserving prune

# Readings used by laws (replicated in witness.bend)
# --------------------------------------------------

def same_maybe_nat(+a: Maybe<&2, Nat>, +b: Maybe<&2, Nat>) -> Bool:
  match a b:
    case None{} None{}:
      True{}
    case Some{x} Some{y}:
      Nat.is_eq(x, y)
    case _ _:
      False{}

def same_patch_op(+a: M.PatchOp, +b: M.PatchOp) -> Bool:
  match a b:
    case M.PatchDel{} M.PatchDel{}:
      True{}
    case M.PatchPut{x} M.PatchPut{y}:
      Nat.is_eq(x, y)
    case _ _:
      False{}

def same_maybe_patch_op(+a: Maybe<&2, M.PatchOp>, +b: Maybe<&2, M.PatchOp>) -> Bool:
  match a b:
    case None{} None{}:
      True{}
    case Some{x} Some{y}:
      same_patch_op(x, y)
    case _ _:
      False{}

def cached_matches_snap(+hit: Maybe<&2, M.CachedVal>, +want: Maybe<&2, Nat>) -> Bool:
  match hit:
    case None{}:
      True{}
    case Some{cv}:
      same_maybe_nat(M.Cache.to_maybe(cv), want)

def shard_coherent_key(+sh: M.Shard, +snap: +List<M.Kv>, +k: Nat) -> Bool:
  match sh:
    case M.Shard{tx, es}:
      cached_matches_snap(M.CacheEntries.get(es, k), M.KvMap.get(snap, k))

# =============================================================================
# 1. FlatOverlay save/reset/done & untouched-vs-tombstone exactness (Laws 1-7)
# =============================================================================

# LAW 1. reset() when saved_cp == None is a strict no-op (before any save()).
law overlay_reset_without_save_noop:
  for +es: +List<M.OvEntry>
  for +u: +List<M.UndoEntry>
  {M.Overlay.reset(M.Overlay{es, u, None{}}) == M.Overlay{es, u, None{}} : M.Overlay}

# LAW 2. reset() clears saved_cp = None so a second reset() is a strict no-op.
law overlay_reset_twice_idempotent:
  for +ov: M.Overlay
  {M.Overlay.reset(M.Overlay.reset(ov)) == M.Overlay.reset(ov) : M.Overlay}

# LAW 3. done() preserves all overlay mutations and clears saved_cp = None so a
# subsequent reset() leaves the overlay identical to pre-done entries & undo.
law overlay_done_preserves_mutations_and_clears_savepoint:
  for +es: +List<M.OvEntry>
  for +u: +List<M.UndoEntry>
  for +cp: Maybe<&2, Nat>
  {M.Overlay.reset(M.Overlay.done(M.Overlay{es, u, cp})) == M.Overlay{es, u, None{}} : M.Overlay}

# LAW 4. Multi-step rollback exactness: save() followed by ANY sequence of
# puts/deletes followed by reset() restores every key's exact pre-save Slot.
law overlay_save_ops_reset_restores_slots:
  for +ov: M.Overlay
  for +ops: +List<M.OvOp>
  for +q: Nat
  {M.Overlay.slot_of(M.Overlay.entries_of(M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay.save(ov)))), q) == M.Overlay.slot_of(M.Overlay.entries_of(ov), q) : M.Slot}

# LAW 5. Rolling back post-save mutations on an untouched key restores Untouched:
# get() falls through to base AND the key is completely omitted from Patch
# (NEVER emitted as Some(Deleted)!).
law overlay_rollback_untouched_falls_through_and_omits_patch:
  for +ov: M.Overlay
  for +ops: +List<M.OvOp>
  for +base: +List<M.Kv>
  for +k: Nat
  for untouched: {M.Overlay.slot_of(M.Overlay.entries_of(ov), k) == M.Untouched{} : M.Slot}
  {Bool.and(same_maybe_nat(M.Overlay.get(M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay.save(ov))), base, k), M.KvMap.get(base, k)), same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch(M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay.save(ov)))), k), None{})) == True{} : Bool}

# LAW 6. Rolling back post-save overwrites/deletes on a previously mutated key
# restores the exact pre-save value on get().
law overlay_rollback_restores_presave_value:
  for +ov: M.Overlay
  for +ops: +List<M.OvOp>
  for +base: +List<M.Kv>
  for +k: Nat
  for +v0: Nat
  {M.Overlay.get(M.Overlay.reset(M.Overlay.apply_ops(ops, M.Overlay.save(M.Overlay.put(ov, k, v0)))), base, k) == Some{v0} : Maybe<&2, Nat>}

# LAW 7. Explicit delete(k) (not rolled back) hides base on get() AND
# unconditionally emits PatchDel{} (0x00) in Patch even when k is absent in base.
law overlay_explicit_delete_emits_patch_tombstone:
  for +ov: M.Overlay
  for +base: +List<M.Kv>
  for +k: Nat
  {Bool.and(same_maybe_nat(M.Overlay.get(M.Overlay.delete(ov, k), base, k), None{}), same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch(M.Overlay.delete(ov, k)), k), Some{M.PatchDel{}})) == True{} : Bool}

# =============================================================================
# 2. Lexicographic ChangesHash / Patch Determinism (Laws 8-10)
# =============================================================================

# LAW 8. Canonical Patch emission is strictly sorted in ascending key order
# (implying lexicographic determinism and zero duplicate keys).
law patch_strictly_sorted_no_dups:
  for +ov: M.Overlay
  {M.Patch.is_strictly_sorted(M.Overlay.into_patch(ov)) == True{} : Bool}

# LAW 9. Insertion-order independence: putting two distinct keys k1 != k2 in
# either order emits the exact same canonical sorted Patch.
law patch_order_independent:
  for +ov: M.Overlay
  for +k1: Nat
  for +v1: Nat
  for +k2: Nat
  for +v2: Nat
  for ne: {Nat.is_ne(k1, k2) == True{} : Bool}
  {M.Overlay.into_patch(M.Overlay.put(M.Overlay.put(ov, k1, v1), k2, v2)) == M.Overlay.into_patch(M.Overlay.put(M.Overlay.put(ov, k2, v2), k1, v1)) : +List<M.PatchItem>}

# LAW 10. Overwriting a key keeps only the latest value in Patch with no
# duplicate keys.
law patch_overwrite_keeps_latest:
  for +ov: M.Overlay
  for +k: Nat
  for +v1: Nat
  for +v2: Nat
  {M.Overlay.into_patch(M.Overlay.put(M.Overlay.put(ov, k, v1), k, v2)) == M.Overlay.into_patch(M.Overlay.put(ov, k, v2)) : +List<M.PatchItem>}

# =============================================================================
# 3. BatchCommitter Stage-5 Read Hierarchy & rb_patch Left-Inverse (Laws 11-16)
# =============================================================================

# LAW 11. Stage-5 double-buffered read hierarchy (B_staging -> B_frozen -> base)
# agrees identically with serial single-height commits for any sequence of
# BStage, BFreezeFlush, and BFlushFrozen operations.
law batch_read_hierarchy_matches_serial:
  for +ops: +List<M.BatchOp>
  for +base: +List<M.Kv>
  for +q: Nat
  {M.Batch.effective_get(M.Batch.run(ops, M.Batch.init(base)), q) == M.KvMap.get(M.Serial.run(ops, base), q) : Maybe<&2, Nat>}

# LAW 12. Full 4-tier read hierarchy (FlatOverlay -> B_staging -> B_frozen -> base)
# matches reading FlatOverlay directly over serial committed state.
law batch_overlay_read_matches_serial:
  for +ov: M.Overlay
  for +ops: +List<M.BatchOp>
  for +base: +List<M.Kv>
  for +q: Nat
  {M.Batch.read_full_state(ov, M.Batch.run(ops, M.Batch.init(base)), q) == M.Overlay.get(ov, M.Serial.run(ops, base), q) : Maybe<&2, Nat>}

# LAW 13. Left-inverse theorem across native physical NomState deletes:
# synthesizing rb_patch from pre-state m and applying rb_patch after applying a
# forward patch reconstructs exact pre-state m across all 4 cases
# (Put-over-Absent, Put-over-Present, Delete-over-Present, Delete-over-Absent).
law rb_patch_left_inverse_native_delete:
  for +fwd: +List<M.PatchItem>
  for +m: +List<M.Kv>
  for +q: Nat
  {M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(fwd, m), M.Patch.apply_to_map(fwd, m)), q) == M.KvMap.get(m, q) : Maybe<&2, Nat>}

# LAW 14. 0-miss in-RAM rb_patch synthesis over staged double-buffered state
# produces the exact identical rb_patch as synthesizing against serial state.
law batch_synth_rb_matches_serial:
  for +ops: +List<M.BatchOp>
  for +base: +List<M.Kv>
  for +fwd: +List<M.PatchItem>
  {M.Patch.synth_rb_staged(fwd, M.Batch.run(ops, M.Batch.init(base))) == M.Patch.synth_rb_map(fwd, M.Serial.run(ops, base)) : +List<M.PatchItem>}

# LAW 15. Stage-5 drain() flushes both B_frozen and B_staging durably into base,
# leaving staging == Nil{}, frozen == Nil{}, and base matching prior effective_get.
law batch_drain_flushes_durably:
  for +bs: M.BatchState
  for +q: Nat
  {Bool.and(Nat.is_eq(M.Patch.len(M.Batch.staging_of(M.Batch.drain(bs))), 0n), Bool.and(Nat.is_eq(M.Patch.len(M.Batch.frozen_of(M.Batch.drain(bs))), 0n), same_maybe_nat(M.KvMap.get(M.Batch.base_of(M.Batch.drain(bs)), q), M.Batch.effective_get(bs, q)))) == True{} : Bool}

# LAW 16. Multi-height pop() restores exact ancestor state across any sequence
# of height patches.
law batch_pop_restores_ancestor_multi_height:
  for +hs: +List<+List<M.PatchItem>>
  for +base: +List<M.Kv>
  for +q: Nat
  {M.Batch.effective_get(M.Batch.pop_n(M.Patches.len(hs), M.Batch.stage_heights(hs, M.Batch.init(base))), q) == M.KvMap.get(base, q) : Maybe<&2, Nat>}

# =============================================================================
# 4. HotStateCache C1 committed_tx_id == T Coherence Contract (Laws 17-20)
# =============================================================================

# LAW 17. C1 Rule 3: A prefetcher fill carrying stale snap_tx_id != shard.committed_tx_id
# is unconditionally discarded and cannot poison current shard state.
law hot_cache_stale_prefetch_discarded:
  for +sh: M.Shard
  for +snap_tx_id: Nat
  for +k: Nat
  for +val: M.CachedVal
  for stale: {Nat.is_ne(snap_tx_id, M.Shard.tx_id(sh)) == True{} : Bool}
  {M.Shard.prefetch_fill(sh, snap_tx_id, k, val) == sh : M.Shard}

# LAW 18. C1 Rule 4: A reader on FrontierView(T) bypasses any shard whose
# committed_tx_id != T and falls back cleanly to its pinned Snapshot(T), never
# observing a torn mix of new cached values and old uncached values.
law hot_cache_reader_bypasses_mismatched_tx_id:
  for +sh: M.Shard
  for +reader_tx_id: Nat
  for +snap: +List<M.Kv>
  for +k: Nat
  for mismatch: {Nat.is_ne(M.Shard.tx_id(sh), reader_tx_id) == True{} : Bool}
  {M.Frontier.read(sh, reader_tx_id, snap, k) == M.KvMap.get(snap, k) : Maybe<&2, Nat>}

# LAW 19. C1 commit coherence preservation: applying a patch p and advancing
# tx_id -> 1 + tx_id preserves exact FrontierView(1 + tx_id) agreement with the
# committed snapshot across both positive and negative cached hits.
law hot_cache_commit_preserves_reader_coherence:
  for +sh: M.Shard
  for +p: +List<M.PatchItem>
  for +snap: +List<M.Kv>
  for +k: Nat
  for coherent: {shard_coherent_key(sh, snap, k) == True{} : Bool}
  {M.Frontier.read(M.Shard.apply_patch(sh, 1n+M.Shard.tx_id(sh), p), 1n+M.Shard.tx_id(sh), M.Patch.apply_to_map(p, snap), k) == M.KvMap.get(M.Patch.apply_to_map(p, snap), k) : Maybe<&2, Nat>}

# LAW 20. C1 Rule 2: BOTH commit (is_pop=False) and pop() (is_pop=True) advance
# committed_tx_id strictly monotonically across ALL shards (even untouched
# shards), never reusing an old tx_id after pop().
law hot_cache_commit_and_pop_advance_all_shards_monotonically:
  for +shards: +List<M.Shard>
  for +cur_tx: Nat
  for +is_pop: Bool
  for +muts: +List<M.ShardMut>
  {Bool.and(M.HotCache.all_shards_at(M.HotCache.step_tx(shards, cur_tx, is_pop, muts), 1n+cur_tx), Nat.is_gt(M.HotCache.next_tx_id(cur_tx, is_pop), cur_tx)) == True{} : Bool}

# =============================================================================
# 5. ChainCache 3-State [0x01] Shadow & Baseline-Preserving Prune (Laws 21-24)
# =============================================================================

# LAW 21. CacheExtractor::delete writes PresentEmpty ([0x01]) at height h,
# shadowing all earlier heights <= h so find_value(q) == 0 for every q >= h.
law chain_cache_empty_shadow_zeros_at_and_after:
  for +rows: +List<M.CacheRow>
  for +h: Nat
  for +q: Nat
  for sorted: {M.ChainCache.is_sorted(rows) == True{} : Bool}
  for hist: {M.ChainCache.all_le(rows, h) == True{} : Bool}
  for ge: {Nat.is_ge(q, h) == True{} : Bool}
  {M.ChainCache.find_value(M.ChainCache.write_empty(rows, h), q) == 0n : Nat}

# LAW 22. Writing PresentEmpty ([0x01]) at height h preserves find_value(q) for
# every earlier historical height q < h.
law chain_cache_empty_preserves_earlier_heights:
  for +rows: +List<M.CacheRow>
  for +h: Nat
  for +q: Nat
  for earlier: {Nat.is_lt(q, h) == True{} : Bool}
  {M.ChainCache.find_value(M.ChainCache.write_empty(rows, h), q) == M.ChainCache.find_value(rows, q) : Nat}

# LAW 23. Physical delete (pop() / prune) removes a freshly written [0x01] entry
# at height h (restoring Absent), re-exposing earlier unpruned entries for all q.
law chain_cache_phys_delete_exposes_earlier:
  for +rows: +List<M.CacheRow>
  for +h: Nat
  for +q: Nat
  for absent: {M.ChainCache.has_height(rows, h) == False{} : Bool}
  {M.ChainCache.find_value(M.ChainCache.phys_delete(M.ChainCache.write_empty(rows, h), h), q) == M.ChainCache.find_value(rows, q) : Nat}

# LAW 24. Baseline-preserving prune_account_cache(ack_h): deletes all strictly
# expired keys < baseline_h (leaving count_le <= 1) while preserving the single
# highest entry <= ack_h so find_value(q) is invariant for every q >= ack_h.
law chain_cache_prune_preserves_find_value_ge_ack:
  for +rows: +List<M.CacheRow>
  for +ack_h: Nat
  for +q: Nat
  for sorted: {M.ChainCache.is_sorted(rows) == True{} : Bool}
  for ge: {Nat.is_ge(q, ack_h) == True{} : Bool}
  {Bool.and(Nat.is_eq(M.ChainCache.find_value(M.ChainCache.prune(rows, ack_h), q), M.ChainCache.find_value(rows, q)), Nat.is_le(M.ChainCache.count_le(M.ChainCache.prune(rows, ack_h), ack_h), 1n)) == True{} : Bool}
