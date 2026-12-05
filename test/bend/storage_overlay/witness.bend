import Base
import ./storage_overlay.bend as M

# One witness per storage_overlay mutant in mutants.py: a single case of a
# named law, computed directly on storage_overlay.bend (without importing
# LAWS.bend or PROOF.bend). Every witness must print True on the model and
# False with its mutant applied.

# Readings, as in LAWS.bend
# -------------------------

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

def same_value_span(+a: M.ValueSpan, +b: M.ValueSpan) -> Bool:
  match a b:
    case M.Live{x} M.Live{y}:
      Nat.is_eq(x, y)
    case M.Deleted{} M.Deleted{}:
      True{}
    case _ _:
      False{}

def same_slot(+a: M.Slot, +b: M.Slot) -> Bool:
  match a b:
    case M.Untouched{} M.Untouched{}:
      True{}
    case M.Touched{x} M.Touched{y}:
      same_value_span(x, y)
    case _ _:
      False{}

def same_ov_entries(+a: +List<M.OvEntry>, +b: +List<M.OvEntry>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{M.OvEntry{ka, sa}, ta} Con{M.OvEntry{kb, sb}, tb}:
      Bool.and(Nat.is_eq(ka, kb), Bool.and(same_slot(sa, sb), same_ov_entries(ta, tb)))
    case _ _:
      False{}

def same_undo(+a: +List<M.UndoEntry>, +b: +List<M.UndoEntry>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{M.UndoEntry{ka, pa}, ta} Con{M.UndoEntry{kb, pb}, tb}:
      Bool.and(Nat.is_eq(ka, kb), Bool.and(same_slot(pa, pb), same_undo(ta, tb)))
    case _ _:
      False{}

def same_overlay(+a: M.Overlay, +b: M.Overlay) -> Bool:
  match a b:
    case M.Overlay{ea, ua, ca} M.Overlay{eb, ub, cb}:
      Bool.and(same_ov_entries(ea, eb), Bool.and(same_undo(ua, ub), same_maybe_nat(ca, cb)))

def same_cached_val(+a: M.CachedVal, +b: M.CachedVal) -> Bool:
  match a b:
    case M.CacheAbsent{} M.CacheAbsent{}:
      True{}
    case M.CachePresent{x} M.CachePresent{y}:
      Nat.is_eq(x, y)
    case _ _:
      False{}

def same_cache_entries(+a: +List<M.CacheEntry>, +b: +List<M.CacheEntry>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Con{M.CacheEntry{ka, va}, ta} Con{M.CacheEntry{kb, vb}, tb}:
      Bool.and(Nat.is_eq(ka, kb), Bool.and(same_cached_val(va, vb), same_cache_entries(ta, tb)))
    case _ _:
      False{}

def same_shard(+a: M.Shard, +b: M.Shard) -> Bool:
  match a b:
    case M.Shard{ta, ea} M.Shard{tb, eb}:
      Bool.and(Nat.is_eq(ta, tb), same_cache_entries(ea, eb))

# Witness inputs
# --------------

def empty_kv() -> +List<M.Kv>:
  Nil{}

def base_k1_42() -> +List<M.Kv>:
  [M.Kv{1n, 42n}]

def snap_k1_10() -> +List<M.Kv>:
  [M.Kv{1n, 10n}]

def dup_ov() -> M.Overlay:
  M.Overlay{[M.OvEntry{1n, M.Touched{M.Live{20n}}}, M.OvEntry{1n, M.Touched{M.Live{10n}}}], Nil{}, None{}}

def batch_ops_stage_only() -> +List<M.BatchOp>:
  [M.BStage{[M.PatchItem{1n, M.PatchPut{7n}}]}]

def batch_ops_freeze() -> +List<M.BatchOp>:
  [M.BStage{[M.PatchItem{1n, M.PatchPut{7n}}]}, M.BFreezeFlush{}]

def fwd_del_k1() -> +List<M.PatchItem>:
  [M.PatchItem{1n, M.PatchDel{}}]

def shard_5_empty() -> M.Shard:
  M.Shard{5n, Nil{}}

def shard_5_k1_99() -> M.Shard:
  M.Shard{5n, [M.CacheEntry{1n, M.CachePresent{99n}}]}

def shards_single_5() -> +List<M.Shard>:
  [M.Shard{5n, Nil{}}]

def cc_row_1_50() -> +List<M.CacheRow>:
  [M.CacheRow{1n, M.CacheVal{50n}}]

def cc_row_2_50() -> +List<M.CacheRow>:
  [M.CacheRow{2n, M.CacheVal{50n}}]

def cc_rows_1_2() -> +List<M.CacheRow>:
  [M.CacheRow{1n, M.CacheVal{10n}}, M.CacheRow{2n, M.CacheVal{20n}}]

# Witnesses (16 total — one per storage_overlay mutant in mutants.py)
# -------------------------------------------------------------------

# LAW 1: reset() when saved_cp == None is a strict no-op.
def overlay_reset_without_save_unwinds() -> Bool:
  +ov = M.Overlay.put(M.Overlay.empty(), 1n, 10n)
  same_overlay(M.Overlay.reset(ov), ov)

# LAW 3: done() clears saved_cp = None so subsequent reset() preserves mutations.
def overlay_done_keeps_savepoint() -> Bool:
  +ov = M.Overlay.put(M.Overlay.save(M.Overlay.empty()), 1n, 10n)
  same_overlay(M.Overlay.reset(M.Overlay.done(ov)), M.Overlay{M.Overlay.entries_of(ov), M.Overlay.undo_of(ov), None{}})

# LAW 5 (read fallthrough): rolling back a post-save put on an untouched key falls through to base.
def overlay_get_untouched_returns_none() -> Bool:
  +ov_r = M.Overlay.reset(M.Overlay.apply_ops([M.OvPut{1n, 99n}], M.Overlay.save(M.Overlay.empty())))
  +base = base_k1_42()
  Bool.and(same_maybe_nat(M.Overlay.get(ov_r, base, 1n), M.KvMap.get(base, 1n)), same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch(ov_r), 1n), None{}))

# LAW 5 (patch omission): rolling back a post-save put on an untouched key omits it from Patch (never Deleted).
def overlay_rollback_leaves_tombstone() -> Bool:
  +ov_r = M.Overlay.reset(M.Overlay.apply_ops([M.OvPut{1n, 99n}], M.Overlay.save(M.Overlay.empty())))
  +base = base_k1_42()
  Bool.and(same_maybe_nat(M.Overlay.get(ov_r, base, 1n), M.KvMap.get(base, 1n)), same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch(ov_r), 1n), None{}))

# LAW 7: explicit delete(k) hides base AND emits PatchDel{} in Patch.
def overlay_delete_sets_untouched() -> Bool:
  +ov_d = M.Overlay.delete(M.Overlay.empty(), 1n)
  +base = base_k1_42()
  Bool.and(same_maybe_nat(M.Overlay.get(ov_d, base, 1n), None{}), same_maybe_patch_op(M.Patch.lookup(M.Overlay.into_patch(ov_d), 1n), Some{M.PatchDel{}}))

# LAW 8 (order): into_patch emits strictly ascending keys.
def patch_insert_unsorted() -> Bool:
  +ov = M.Overlay.put(M.Overlay.put(M.Overlay.empty(), 1n, 10n), 2n, 20n)
  M.Patch.is_strictly_sorted(M.Overlay.into_patch(ov))

# LAW 8 (dedup): into_patch collapses duplicate keys so output stays strictly sorted.
def patch_insert_duplicates_key() -> Bool:
  M.Patch.is_strictly_sorted(M.Overlay.into_patch(dup_ov()))

# LAW 11 (staging): B_staging overrides base before flush.
def batch_read_skips_staging() -> Bool:
  +ops = batch_ops_stage_only()
  +base = empty_kv()
  same_maybe_nat(M.Batch.effective_get(M.Batch.run(ops, M.Batch.init(base)), 1n), M.KvMap.get(M.Serial.run(ops, base), 1n))

# LAW 11 (frozen): B_frozen overrides base after freeze_flush while unflushed.
def batch_read_skips_frozen() -> Bool:
  +ops = batch_ops_freeze()
  +base = empty_kv()
  same_maybe_nat(M.Batch.effective_get(M.Batch.run(ops, M.Batch.init(base)), 1n), M.KvMap.get(M.Serial.run(ops, base), 1n))

# LAW 13: rb_patch restores deleted present key back to Some{42}.
def rb_synth_always_deletes() -> Bool:
  +fwd = fwd_del_k1()
  +m = base_k1_42()
  same_maybe_nat(M.KvMap.get(M.Patch.apply_to_map(M.Patch.synth_rb_map(fwd, m), M.Patch.apply_to_map(fwd, m)), 1n), M.KvMap.get(m, 1n))

# LAW 17: stale prefetcher fill (snap_tx_id = 4 != shard.tx = 5) is discarded.
def hot_cache_accepts_stale_prefetch() -> Bool:
  +sh = shard_5_empty()
  same_shard(M.Shard.prefetch_fill(sh, 4n, 1n, M.CachePresent{99n}), sh)

# LAW 18: reader on FrontierView(4) bypasses shard at tx_id = 5 and reads snapshot value 10.
def hot_cache_reader_ignores_tx_id() -> Bool:
  +sh = shard_5_k1_99()
  +snap = snap_k1_10()
  same_maybe_nat(M.Frontier.read(sh, 4n, snap, 1n), M.KvMap.get(snap, 1n))

# LAW 20: pop() strictly advances committed_tx_id = cur_tx + 1 across all shards.
def hot_cache_pop_reuses_old_tx_id() -> Bool:
  +shards = shards_single_5()
  Bool.and(M.HotCache.all_shards_at(M.HotCache.step_tx(shards, 5n, True{}, Nil{}), 6n), Nat.is_gt(M.HotCache.next_tx_id(5n, True{}), 5n))

# LAW 21: CacheExtractor::delete writes [0x01] CacheEmpty{} shadowing earlier height 1 value 50.
def chain_cache_delete_phys_instead_of_empty() -> Bool:
  +rows = cc_row_1_50()
  Nat.is_eq(M.ChainCache.find_value(M.ChainCache.write_empty(rows, 2n), 2n), 0n)

# LAW 24 (baseline retention): prune_account_cache(5) keeps baseline row at height 2 for q = 5.
def chain_cache_prune_drops_baseline() -> Bool:
  +rows = cc_row_2_50()
  Bool.and(Nat.is_eq(M.ChainCache.find_value(M.ChainCache.prune(rows, 5n), 5n), M.ChainCache.find_value(rows, 5n)), Nat.is_le(M.ChainCache.count_le(M.ChainCache.prune(rows, 5n), 5n), 1n))

# LAW 24 (expired eviction): prune_account_cache(5) drops strictly expired row at height 1 so count_le <= 1.
def chain_cache_prune_keeps_expired() -> Bool:
  +rows = cc_rows_1_2()
  Bool.and(Nat.is_eq(M.ChainCache.find_value(M.ChainCache.prune(rows, 5n), 5n), M.ChainCache.find_value(rows, 5n)), Nat.is_le(M.ChainCache.count_le(M.ChainCache.prune(rows, 5n), 5n), 1n))

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("overlay-reset-without-save-unwinds " ++ Bool.show(overlay_reset_without_save_unwinds()))
    IO.print("overlay-done-keeps-savepoint " ++ Bool.show(overlay_done_keeps_savepoint()))
    IO.print("overlay-get-untouched-returns-none " ++ Bool.show(overlay_get_untouched_returns_none()))
    IO.print("overlay-rollback-leaves-tombstone " ++ Bool.show(overlay_rollback_leaves_tombstone()))
    IO.print("overlay-delete-sets-untouched " ++ Bool.show(overlay_delete_sets_untouched()))
    IO.print("patch-insert-unsorted " ++ Bool.show(patch_insert_unsorted()))
    IO.print("patch-insert-duplicates-key " ++ Bool.show(patch_insert_duplicates_key()))
    IO.print("batch-read-skips-staging " ++ Bool.show(batch_read_skips_staging()))
    IO.print("batch-read-skips-frozen " ++ Bool.show(batch_read_skips_frozen()))
    IO.print("rb-synth-always-deletes " ++ Bool.show(rb_synth_always_deletes()))
    IO.print("hot-cache-accepts-stale-prefetch " ++ Bool.show(hot_cache_accepts_stale_prefetch()))
    IO.print("hot-cache-reader-ignores-tx-id " ++ Bool.show(hot_cache_reader_ignores_tx_id()))
    IO.print("hot-cache-pop-reuses-old-tx-id " ++ Bool.show(hot_cache_pop_reuses_old_tx_id()))
    IO.print("chain-cache-delete-phys-instead-of-empty " ++ Bool.show(chain_cache_delete_phys_instead_of_empty()))
    IO.print("chain-cache-prune-drops-baseline " ++ Bool.show(chain_cache_prune_drops_baseline()))
    IO.print("chain-cache-prune-keeps-expired " ++ Bool.show(chain_cache_prune_keeps_expired()))
