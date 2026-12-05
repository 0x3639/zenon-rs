import Base
import ./elections_index.bend as M

# One witness per elections_index mutant in mutants.py: a single concrete case
# of a named law, computed directly on elections_index.bend (without importing
# LAWS.bend or PROOF.bend). Every witness must print True on the model and
# False with its mutant applied.

# Witness inputs (kept small for fast Peano Nat evaluation)
# ---------------------------------------------------------

def deleg_base_moms() -> +List<M.MomBatch>:
  [
    M.MomBatch{1n, [
      M.DPillarPut{1n, 11n, 0n},
      M.DPillarPut{2n, 12n, 0n},
      M.DZnnSet{10n, 20n},
      M.DDelegPut{10n, 1n}
    ]}
  ]

def deleg_unwind_extra() -> +List<M.MomBatch>:
  [
    M.MomBatch{2n, [
      M.DZnnSet{10n, 15n},
      M.DDelegPut{10n, 1n},
      M.DDelegPut{10n, 2n}
    ]}
  ]

def four_pillars() -> +List<M.PillarDeleg>:
  [
    M.PillarDeleg{1n, 11n, 40n},
    M.PillarDeleg{2n, 12n, 30n},
    M.PillarDeleg{3n, 13n, 20n},
    M.PillarDeleg{4n, 14n, 10n}
  ]

def tied_weight_pillars() -> +List<M.PillarDeleg>:
  [
    M.PillarDeleg{2n, 12n, 50n},
    M.PillarDeleg{1n, 11n, 50n}
  ]

def unsorted_small_pillars() -> +List<M.PillarDeleg>:
  [
    M.PillarDeleg{2n, 12n, 10n},
    M.PillarDeleg{1n, 11n, 30n}
  ]

def three_pillars() -> +List<M.PillarDeleg>:
  [
    M.PillarDeleg{1n, 11n, 30n},
    M.PillarDeleg{2n, 12n, 20n},
    M.PillarDeleg{3n, 13n, 10n}
  ]

def pt_left_bad() -> M.Point:
  M.Point{1n, 9n, 10n, 2n, 2n}

def pt_right() -> M.Point:
  M.Point{5n, 8n, 15n, 3n, 3n}

def pt_stale() -> M.Point:
  M.Point{1n, 7n, 10n, 2n, 2n}

def pt_fresh() -> M.Point:
  M.Point{1n, 12n, 10n, 2n, 2n}

# Witnesses (17 total — one per elections_index mutant in mutants.py)
# -------------------------------------------------------------------

# 1. LAW 3: revoking pillar 1 (revoke_time = 5 > 0) removes it from active_pillars.
def deleg_index_includes_revoked_pillar() -> Bool:
  +idx0 = M.DelegIdx.apply_moms(deleg_base_moms(), M.DelegIdx.empty(), M.FullState.empty())
  +fs0 = M.FullState.apply_moms(deleg_base_moms(), M.FullState.empty())
  +idx1 = M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), 2n, [M.DPillarPut{1n, 11n, 5n}])
  M.MaybeNat.is_none(M.NatMap.get(M.DelegIdx.ap_of(idx1), 1n))

# 2. LAW 4: redelegating backer 10 (bal 20) from pillar 1 to pillar 2 conserves
# total weight (20) and drops pillar 1's weight to 0.
def deleg_redelegate_forgets_old_weight() -> Bool:
  +idx0 = M.DelegIdx.apply_moms(deleg_base_moms(), M.DelegIdx.empty(), M.FullState.empty())
  +fs0 = M.FullState.apply_moms(deleg_base_moms(), M.FullState.empty())
  +idx1 = M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), 2n, [M.DDelegPut{10n, 2n}])
  +ws1 = M.DelegIdx.ws_of(idx1)
  Bool.and(Nat.is_eq(M.NatMap.sum_vals(ws1), 20n),
    Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws1, 1n), 0n),
      Nat.is_eq(M.NatMap.get_or_zero(ws1, 2n), 20n)))

# 3. LAW 6: ZNN balance update on non-delegating address 99 leaves scoped_znn unchanged.
def deleg_znn_updates_non_backer() -> Bool:
  +idx0 = M.DelegIdx.apply_moms(deleg_base_moms(), M.DelegIdx.empty(), M.FullState.empty())
  +fs0 = M.FullState.apply_moms(deleg_base_moms(), M.FullState.empty())
  +idx1 = M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), 2n, [M.DZnnSet{99n, 50n}])
  M.NatMap.eq(M.DelegIdx.sz_of(idx1), M.DelegIdx.sz_of(idx0))

# 4. LAW 7: within a single momentum, [DZnnSet{20, 30}, DDelegPut{20, 1}] and
# [DDelegPut{20, 1}, DZnnSet{20, 30}] yield identical pillar weight and scoped_znn.
def deleg_same_mom_ignores_patch_znn() -> Bool:
  +idx0 = M.DelegIdx.empty()
  +idx_zd = M.DelegIdx.apply_mom(idx0, Nil{}, 1n, [M.DZnnSet{20n, 30n}, M.DDelegPut{20n, 1n}])
  +idx_dz = M.DelegIdx.apply_mom(idx0, Nil{}, 1n, [M.DDelegPut{20n, 1n}, M.DZnnSet{20n, 30n}])
  Bool.and(M.NatMap.eq(M.DelegIdx.sz_of(idx_zd), M.DelegIdx.sz_of(idx_dz)),
    Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx_zd), 1n), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx_dz), 1n)))

# 5. LAW 8: unwinding a momentum that touched backer 10 twice (none -> 1 -> 2)
# restores exact pre-momentum state (backer 10 not delegated, weight 0).
def deleg_unwind_applies_forward_order() -> Bool:
  +idx0 = M.DelegIdx.empty()
  +idx1 = M.DelegIdx.apply_moms(deleg_unwind_extra(), idx0, M.FullState.empty())
  +unwound = M.DelegIdx.unwind_n(1n, idx1)
  M.DelegIdx.eq(unwound, idx0)

# 6. LAW 9: SortPD.sort breaks weight ties by ascending name (1 before 2).
def sort_pd_tie_breaks_descending_name() -> Bool:
  M.SortPD.spec_ordered(M.SortPD.sort(tied_weight_pillars()))

# 7. LAW 10: select_producers on empty delegations returns ErrNoActivePillars{}.
def select_producers_empty_returns_ok() -> Bool:
  M.ElectionOut.eq(M.Election.select_producers(Nil{}, 4n, 2n, 1n), M.ErrNoActivePillars{})

# 8. LAW 11: GoRandV1.Perm(3) consumes exact 3 PRNG draws (including i=0 tap).
def perm_skips_i0_rng_draw() -> Bool:
  +po = M.Rng.perm(M.Rng.init(1n), 3n)
  Nat.is_eq(M.Rng.draws_of(M.PermOut.rng_of(po)), 3n)

# 9. LAW 13: small group (len=2 < node_count=4) is sort-invariant (groupA sorted
# before small-group fill, matching Go election_algorithm.go:105).
def election_skips_group_a_sort() -> Bool:
  +ds = unsorted_small_pillars()
  M.ElectionOut.eq(
    M.Election.select_producers(M.SortPD.sort(ds), 4n, 2n, 1n),
    M.Election.select_producers(ds, 4n, 2n, 1n))

# 10. LAW 13: small-group fill re-seeds RNG each round (Go election_algorithm.go:113),
# so 3 pillars filling 6 slots repeats the exact round-1 block twice.
def election_skips_round_reseed() -> Bool:
  +ga = three_pillars()
  +blk = M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(1n), M.SortPD.len(ga))))
  M.SortPD.eq(
    M.SelOut.sel_of(M.Election.filter_random_small(ga, 6n, 1n)),
    M.PDList.take(M.Election.repeat_block(6n, blk), 6n))

# 11. LAW 14: with 4 distinct pillars and node_count=4, rand_count=2,
# select_producers returns 4 pairwise-distinct producers (tested at seeds 1 and 2).
def filter_random_allows_duplicate_from_group_a() -> Bool:
  Bool.and(
    M.Election.result_unique_names(M.Election.select_producers(four_pillars(), 4n, 2n, 1n)),
    M.Election.result_unique_names(M.Election.select_producers(four_pillars(), 4n, 2n, 2n)))

# 12. LAW 15: Point.left_append rejects left.end_hash (9) != right.prev_hash (5).
def point_left_append_skips_end_hash_check() -> Bool:
  M.PointOut.eq(M.Point.left_append(pt_right(), pt_left_bad()), M.ErrEndHashMismatch{})

# 13. LAW 16: PointsCache.resolve invalidates cached stale end_hash (7 != 12).
def point_cache_serves_stale_end_hash() -> Bool:
  +ro = M.PointsCache.resolve([M.PointEntry{3n, pt_stale()}], 3n, True{}, 12n, pt_fresh())
  Nat.is_eq(M.Point.end_hash_of(M.ResolveOut.pt_of(ro)), 12n)

# 14. LAW 18: EpochCache.get_or_compute never stores a non-canonical epoch into
# epoch_proof_cache (is_canonical == False{} leaves epoch uncached).
def epoch_cache_stores_non_canonical_epoch() -> Bool:
  +r_nc = M.EpochCache.get_or_compute(M.EpochCache.empty(), 2n, 99n, True{}, False{}, [four_pillars()])
  M.EpochMap.is_none(M.EpochMap.get(M.EpochCache.entries_of(M.EpochLookupOut.cache_of(r_nc)), 2n))

# 15. LAW 19/20: exact depth == 30 (frontier=40, target=10, fin=0) MUST be allowed (ReorgOk).
def reorg_cap_uses_ge_30_instead_of_gt_30() -> Bool:
  M.ReorgOutcome.eq(M.Reorg.check(40n, 10n, 0n), M.ReorgOk{})

# 16. LAW 20: target < finalized (frontier=40, target=25, fin=30) MUST return ErrFinalized.
def finality_watermark_ignores_floor() -> Bool:
  M.ReorgOutcome.eq(M.Reorg.check(40n, 25n, 30n), M.ErrFinalized{})

# 17. LAW 22: Watermark.advance never regresses below current watermark (advance(20, 10) >= 20).
def finality_watermark_allows_regression() -> Bool:
  Nat.is_ge(M.Watermark.advance(20n, 10n), 20n)

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("deleg-index-includes-revoked-pillar " ++ Bool.show(deleg_index_includes_revoked_pillar()))
    IO.print("deleg-redelegate-forgets-old-weight " ++ Bool.show(deleg_redelegate_forgets_old_weight()))
    IO.print("deleg-znn-updates-non-backer " ++ Bool.show(deleg_znn_updates_non_backer()))
    IO.print("deleg-same-mom-ignores-patch-znn " ++ Bool.show(deleg_same_mom_ignores_patch_znn()))
    IO.print("deleg-unwind-applies-forward-order " ++ Bool.show(deleg_unwind_applies_forward_order()))
    IO.print("sort-pd-tie-breaks-descending-name " ++ Bool.show(sort_pd_tie_breaks_descending_name()))
    IO.print("select-producers-empty-returns-ok " ++ Bool.show(select_producers_empty_returns_ok()))
    IO.print("perm-skips-i0-rng-draw " ++ Bool.show(perm_skips_i0_rng_draw()))
    IO.print("election-skips-group-a-sort " ++ Bool.show(election_skips_group_a_sort()))
    IO.print("election-skips-round-reseed " ++ Bool.show(election_skips_round_reseed()))
    IO.print("filter-random-allows-duplicate-from-group-a " ++ Bool.show(filter_random_allows_duplicate_from_group_a()))
    IO.print("point-left-append-skips-end-hash-check " ++ Bool.show(point_left_append_skips_end_hash_check()))
    IO.print("point-cache-serves-stale-end-hash " ++ Bool.show(point_cache_serves_stale_end_hash()))
    IO.print("epoch-cache-stores-non-canonical-epoch " ++ Bool.show(epoch_cache_stores_non_canonical_epoch()))
    IO.print("reorg-cap-uses-ge-30-instead-of-gt-30 " ++ Bool.show(reorg_cap_uses_ge_30_instead_of_gt_30()))
    IO.print("finality-watermark-ignores-floor " ++ Bool.show(finality_watermark_ignores_floor()))
    IO.print("finality-watermark-allows-regression " ++ Bool.show(finality_watermark_allows_regression()))
