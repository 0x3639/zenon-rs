import Base
import ./elections_index.bend as M

# 22 universal laws for Zenon v2's incremental DelegationIndex, Consensus
# Election Algorithm (GoRandV1 Perm), Points / EndHash continuity (B11 #6) &
# 0-loop epoch delegation cache, and FinalityWatermark reorg clamping.
# Every law is proved in PROOF.bend without @unsafe or ?TODO.

# =============================================================================
# Domain 1: Incremental DelegationIndex vs FullState Scan (8 laws)
# =============================================================================

def idx_after(+moms: +List<M.MomBatch>) -> M.DelegIdx:
  M.DelegIdx.apply_moms(moms, M.DelegIdx.empty(), M.FullState.empty())

def fs_after(+moms: +List<M.MomBatch>) -> M.FullState:
  M.FullState.apply_moms(moms, M.FullState.empty())

# Law 1: Master equivalence — after any sequence of momenta with arbitrary
# pillar/delegation/ZNN deltas, incremental DelegationIndex matches full-state
# active_pillars, backer_to_pillar, delegator-scoped ZNN balances, and
# pillar_weights at every pillar p.
law delegation_index_matches_full_scan:
  for +moms: +List<M.MomBatch>
  for +p: Nat
  {M.DelegIdx.check_synced_at(idx_after(moms), fs_after(moms), p) == True{} : Bool}

# Law 2: Sorted ComputePillarDelegations output from DelegationIndex is
# structurally identical to brute-force FullState.compute_delegations.
law delegation_index_sorted_output_matches_full_scan:
  for +moms: +List<M.MomBatch>
  {M.DelegIdx.compute_delegations(idx_after(moms)) == M.FullState.compute_delegations(fs_after(moms)) : +List<M.PillarDeleg>}

def revoke_ok(+moms: +List<M.MomBatch>, +h: Nat, +name: Nat, +prod: Nat, +rev_p: Nat) -> Bool:
  +idx = idx_after(moms)
  +fs = fs_after(moms)
  +idx1 = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DPillarPut{name, prod, 1n+rev_p}])
  Bool.and(M.MaybeNat.is_none(M.NatMap.get(M.DelegIdx.ap_of(idx1), name)),
    Bool.and(M.NatMap.eq(M.DelegIdx.bp_of(idx1), M.DelegIdx.bp_of(idx)),
      M.NatMap.eq(M.DelegIdx.ws_of(idx1), M.DelegIdx.ws_of(idx))))

# Law 3: Revoking a pillar (revoke_time > 0) removes it from active_pillars
# while preserving all backer delegations and pillar weights untouched.
law pillar_revoke_excludes_from_active_and_preserves_backers:
  for +moms: +List<M.MomBatch>
  for +h: Nat
  for +name: Nat
  for +prod: Nat
  for +rev_p: Nat
  {revoke_ok(moms, h, name, prod, rev_p) == True{} : Bool}

def mk_setup_mom(+b: Nat, +p: Nat, +bal: Nat) -> +List<M.MomDelta>:
  [M.DZnnSet{b, bal}, M.DDelegPut{b, p}]

def redelegate_ok(+moms: +List<M.MomBatch>, +h1: Nat, +h2: Nat, +b: Nat, +old_p: Nat, +new_p: Nat, +bal: Nat) -> Bool:
  +idx0 = idx_after(moms)
  +fs0 = fs_after(moms)
  +m1 = mk_setup_mom(b, old_p, bal)
  +idx1 = M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), h1, m1)
  +fs1 = M.FullState.apply_deltas(m1, fs0)
  +idx2 = M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegPut{b, new_p}])
  +ws1 = M.DelegIdx.ws_of(idx1)
  +ws2 = M.DelegIdx.ws_of(idx2)
  Bool.and(Nat.is_eq(M.NatMap.sum_vals(ws2), M.NatMap.sum_vals(ws1)),
    Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2, old_p), Nat.sub(M.NatMap.get_or_zero(ws1, old_p), bal)),
      Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2, new_p), Nat.add(M.NatMap.get_or_zero(ws1, new_p), bal)),
        M.NatMap.all_nonzero(ws2))))

# Law 4: Redelegating a backer from old_p to new_p (old_p != new_p) conserves
# total delegated weight, subtracts exact balance from old_p, adds exact
# balance to new_p, and leaves zero-weight pillars pruned.
law redelegate_conserves_total_weight_and_moves_exact_balance:
  for +moms: +List<M.MomBatch>
  for +h1: Nat
  for +h2: Nat
  for +b: Nat
  for +old_p: Nat
  for +new_p: Nat
  for +bal: Nat
  for neq: {Nat.is_eq(old_p, new_p) == False{} : Bool}
  {redelegate_ok(moms, h1, h2, b, old_p, new_p, bal) == True{} : Bool}

def undelegate_ok(+moms: +List<M.MomBatch>, +h1: Nat, +h2: Nat, +b: Nat, +p: Nat, +bal: Nat) -> Bool:
  +idx0 = idx_after(moms)
  +fs0 = fs_after(moms)
  +m1 = mk_setup_mom(b, p, bal)
  +idx1 = M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), h1, m1)
  +fs1 = M.FullState.apply_deltas(m1, fs0)
  +idx2 = M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegDel{b}])
  +ws1 = M.DelegIdx.ws_of(idx1)
  +ws2 = M.DelegIdx.ws_of(idx2)
  Bool.and(M.MaybeNat.is_none(M.NatMap.get(M.DelegIdx.bp_of(idx2), b)),
    Bool.and(M.MaybeNat.is_none(M.NatMap.get(M.DelegIdx.sz_of(idx2), b)),
      Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2, p), Nat.sub(M.NatMap.get_or_zero(ws1, p), bal)),
        Nat.is_eq(M.NatMap.sum_vals(ws2), Nat.sub(M.NatMap.sum_vals(ws1), bal)))))

# Law 5: Undelegating removes backer from both backer_to_pillar and scoped_znn
# and subtracts its exact balance from the pillar and total weight.
law undelegate_removes_backer_and_subtracts_exact_weight:
  for +moms: +List<M.MomBatch>
  for +h1: Nat
  for +h2: Nat
  for +b: Nat
  for +p: Nat
  for +bal: Nat
  {undelegate_ok(moms, h1, h2, b, p, bal) == True{} : Bool}

def non_deleg_znn_ok(+moms: +List<M.MomBatch>, +h: Nat, +addr: Nat, +bal: Nat) -> Bool:
  +idx = idx_after(moms)
  +fs = fs_after(moms)
  +idx1 = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DZnnSet{addr, bal}])
  Bool.and(M.NatMap.eq(M.DelegIdx.ap_of(idx1), M.DelegIdx.ap_of(idx)),
    Bool.and(M.NatMap.eq(M.DelegIdx.bp_of(idx1), M.DelegIdx.bp_of(idx)),
      Bool.and(M.NatMap.eq(M.DelegIdx.sz_of(idx1), M.DelegIdx.sz_of(idx)),
        M.NatMap.eq(M.DelegIdx.ws_of(idx1), M.DelegIdx.ws_of(idx)))))

# Law 6: A ZNN balance change on a non-delegating address does not pollute
# scoped_znn or change active_pillars, backer_to_pillar, or pillar_weights.
law non_delegating_znn_change_preserves_index_and_weights:
  for +moms: +List<M.MomBatch>
  for +h: Nat
  for +addr: Nat
  for +bal: Nat
  for not_backer: {M.NatMap.get(M.DelegIdx.bp_of(idx_after(moms)), addr) == None{} : Maybe<&2, Nat>}
  {non_deleg_znn_ok(moms, h, addr, bal) == True{} : Bool}

def same_mom_order_ok(+moms: +List<M.MomBatch>, +h: Nat, +b: Nat, +p: Nat, +bal: Nat) -> Bool:
  +idx = idx_after(moms)
  +fs = fs_after(moms)
  +idx_zd = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DZnnSet{b, bal}, M.DDelegPut{b, p}])
  +idx_dz = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DDelegPut{b, p}, M.DZnnSet{b, bal}])
  Bool.and(M.SortPD.eq(M.DelegIdx.compute_delegations(idx_zd), M.DelegIdx.compute_delegations(idx_dz)),
    Bool.and(M.NatMap.eq(M.DelegIdx.sz_of(idx_zd), M.DelegIdx.sz_of(idx_dz)),
      Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx_zd), p), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx_dz), p))))

# Law 7: Within a single momentum, [DZnnSet{b, bal}, DDelegPut{b, p}] and
# [DDelegPut{b, p}, DZnnSet{b, bal}] yield identical delegations, scoped_znn,
# and pillar weights (via patch_znn lookup).
law same_momentum_znn_and_delegate_order_independent:
  for +moms: +List<M.MomBatch>
  for +h: Nat
  for +b: Nat
  for +p: Nat
  for +bal: Nat
  {same_mom_order_ok(moms, h, b, p, bal) == True{} : Bool}

# Law 8: Unwinding len(extra) momenta via reverse-order UndoFrame ops restores
# the exact pre-reorg DelegationIndex structurally.
law unwind_reorg_restores_exact_pre_momentum_index:
  for +base: +List<M.MomBatch>
  for +extra: +List<M.MomBatch>
  {M.DelegIdx.unwind_n(M.MomList.len(extra), M.DelegIdx.apply_moms(extra, idx_after(base), fs_after(base))) == idx_after(base) : M.DelegIdx}

# =============================================================================
# Domain 2: ElectionAlgorithm & GoRandV1 Perm (6 laws)
# =============================================================================

def sort_pd_ok(+xs: +List<M.PillarDeleg>) -> Bool:
  +s = M.SortPD.sort(xs)
  Bool.and(M.SortPD.spec_ordered(s),
    Bool.and(Nat.is_eq(M.SortPD.len(s), M.SortPD.len(xs)),
      M.SortPD.eq(M.SortPD.sort(s), s)))

# Law 9: SortPD.sort satisfies the independent descending-weight /
# ascending-name specification, preserves length, and is idempotent.
law sort_pd_strict_order_and_deterministic:
  for +xs: +List<M.PillarDeleg>
  {sort_pd_ok(xs) == True{} : Bool}

# Law 10: Empty active delegation list always fails with ErrNoActivePillars.
law select_producers_empty_returns_err:
  for +node_count: Nat
  for +rand_count: Nat
  for +seed: Nat
  {M.Election.select_producers(Nil{}, node_count, rand_count, seed) == M.ErrNoActivePillars{} : M.ElectionOut}

def perm_ok(+r: M.Rng, +n: Nat) -> Bool:
  +po = M.Rng.perm(r, n)
  +idxs = M.PermOut.idxs_of(po)
  +r1 = M.PermOut.rng_of(po)
  Bool.and(Nat.is_eq(M.Rng.draws_of(r1), Nat.add(M.Rng.draws_of(r), n)),
    Bool.and(Nat.is_eq(M.NatList.len(idxs), n),
      Bool.and(M.NatList.all_lt(idxs, n), M.NatList.all_unique(idxs))))

# Law 11: GoRandV1.Perm(n) consumes exact n PRNG draws (including the i = 0
# Intn(1) tap) and outputs a length-n bijection of {0..n-1}.
law perm_consumes_tap_at_i0_and_bijection:
  for +r: M.Rng
  for +n: Nat
  {perm_ok(r, n) == True{} : Bool}

def filter_by_weight_ok(+delegs: +List<M.PillarDeleg>, +node_count: Nat) -> Bool:
  +sp = M.Election.filter_by_weight(delegs, node_count)
  +ga = M.SplitPD.ga_of(sp)
  +gb = M.SplitPD.gb_of(sp)
  +cat = M.PDList.append(ga, gb)
  Bool.and(Nat.is_eq(Nat.add(M.SortPD.len(ga), M.SortPD.len(gb)), M.SortPD.len(delegs)),
    Bool.pick(Bool, Nat.is_le(M.SortPD.len(delegs), node_count),
      Bool.and(M.SortPD.eq(ga, delegs), Nat.is_eq(M.SortPD.len(gb), 0n)),
      Bool.and(Nat.is_eq(M.SortPD.len(ga), node_count),
        Bool.and(M.SortPD.spec_ordered(cat), M.SortPD.eq(cat, M.SortPD.sort(delegs))))))

# Law 12: filter_by_weight preserves total count, passes through unchanged when
# len <= node_count, and partitions SortPD.sort into exact top node_count + reserve
# when len > node_count.
law filter_by_weight_top_n_and_reserve_partition:
  for +delegs: +List<M.PillarDeleg>
  for +node_count: Nat
  {filter_by_weight_ok(delegs, node_count) == True{} : Bool}

def mk_pd_cons(+h: M.PillarDeleg, +t: +List<M.PillarDeleg>) -> +List<M.PillarDeleg>:
  Con{h, t}

def select_count_and_det_ok(+h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +node_count: Nat, +rand_count: Nat, +seed: Nat) -> Bool:
  +ds = mk_pd_cons(h, t)
  +out = M.Election.select_producers(ds, node_count, rand_count, seed)
  +len_ok = M.MaybeNat.eq(M.Election.result_len(out), Some{node_count})
  +sort_inv = M.ElectionOut.eq(M.Election.select_producers(M.SortPD.sort(ds), node_count, rand_count, seed), out)
  +ga_s = M.SortPD.sort(ds)
  +blk = M.PDList.gather(ga_s, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga_s))))
  +reseed_ok = Bool.pick(Bool, Nat.is_lt(M.SortPD.len(ds), node_count),
    M.SortPD.eq(M.SelOut.sel_of(M.Election.filter_random_small(ga_s, node_count, seed)),
      M.PDList.take(M.Election.repeat_block(node_count, blk), node_count)),
    True{})
  Bool.and(len_ok, Bool.and(sort_inv, reseed_ok))

# Law 13: For any non-empty delegations and rand_count <= node_count,
# select_producers returns exact node_count slots, is universally invariant
# under pre-sorting across ALL sizes (including small groups len <= node_count,
# matching Go election_algorithm.go:105), and re-seeds each small-group fill
# round identically (matching Go election_algorithm.go:113).
law select_producers_exact_slot_count_and_determinism:
  for +h: M.PillarDeleg
  for +t: +List<M.PillarDeleg>
  for +node_count: Nat
  for +rand_count: Nat
  for +seed: Nat
  for le_rc: {Nat.is_le(rand_count, node_count) == True{} : Bool}
  {select_count_and_det_ok(h, t, node_count, rand_count, seed) == True{} : Bool}

# Law 14: When len(delegs) >= node_count >= 1, rand_count <= node_count, and
# input pillar names are distinct, select_producers never selects a duplicate
# pillar (second-chance reserve includes only unselected groupA pillars).
law select_producers_unique_when_enough_pillars:
  for +delegs: +List<M.PillarDeleg>
  for +nc_pred: Nat
  for +rand_count: Nat
  for +seed: Nat
  for enough: {Nat.is_le(1n+nc_pred, M.SortPD.len(delegs)) == True{} : Bool}
  for le_rc: {Nat.is_le(rand_count, 1n+nc_pred) == True{} : Bool}
  for uniq: {M.PDList.unique_names(delegs) == True{} : Bool}
  {M.Election.result_unique_names(M.Election.select_producers(delegs, 1n+nc_pred, rand_count, seed)) == True{} : Bool}

# =============================================================================
# Domain 3: Points, EndHash Continuity (B11 #6) & 0-Loop EpochCache (4 laws)
# =============================================================================

# Law 15: Point.left_append enforces strict left.end_hash == right.prev_hash
# continuity (B11 #6) and sums total_weight, expected, and factual on match.
law point_left_append_enforces_end_hash_continuity:
  for +right: M.Point
  for +left: M.Point
  {M.Point.left_append(right, left)
    == Bool.pick(M.PointOut, Nat.is_eq(M.Point.end_hash_of(left), M.Point.prev_hash_of(right)),
         M.PointOk{M.Point{M.Point.prev_hash_of(left), M.Point.end_hash_of(right), Nat.add(M.Point.total_weight_of(right), M.Point.total_weight_of(left)), Nat.add(M.Point.expected_of(right), M.Point.expected_of(left)), Nat.add(M.Point.factual_of(right), M.Point.factual_of(left))}},
         M.ErrEndHashMismatch{})
    : M.PointOut}

def point_cache_ok(+cache: +List<M.PointEntry>, +tick: Nat, +is_finished: Bool, +canon_end_hash: Nat, +fresh: M.Point) -> Bool:
  +ro = M.PointsCache.resolve(cache, tick, is_finished, canon_end_hash, fresh)
  +pt = M.ResolveOut.pt_of(ro)
  +c1 = M.ResolveOut.cache_of(ro)
  +hit = M.ResolveOut.hit_of(ro)
  Bool.and(Nat.is_eq(M.Point.end_hash_of(pt), canon_end_hash),
    Bool.pick(Bool, is_finished,
      M.MaybePoint.eq(M.PointMap.get(c1, tick), Some{pt}),
      Bool.and(M.PointMap.eq(c1, cache), Bool.not(hit))))

# Law 16: PointsCache.resolve never serves a stale EndHash (B11 #6): on
# finished ticks it validates cached.end_hash == canon_end_hash (evicting and
# replacing on mismatch), and on unfinished ticks it neither serves nor mutates
# the finished cache.
law point_cache_invalidates_stale_end_hash:
  for +cache: +List<M.PointEntry>
  for +tick: Nat
  for +is_finished: Bool
  for +canon_end_hash: Nat
  for +fresh: M.Point
  for sorted: {M.PointMap.sorted(cache) == True{} : Bool}
  for fresh_ok: {M.Point.end_hash_of(fresh) == canon_end_hash : Nat}
  {point_cache_ok(cache, tick, is_finished, canon_end_hash, fresh) == True{} : Bool}

def delete_mom_ok(+ps: M.PointsState, +del_tick: Nat, +frontier_tick: Maybe<&2, Nat>, +mult_pred: Nat, +q_tick: Nat, +q_epoch: Nat) -> Bool:
  +t_tick = M.PointsState.target_tick(del_tick, frontier_tick)
  +t_epoch = Nat.div(t_tick, 1n+mult_pred)
  +del_epoch = Nat.div(del_tick, 1n+mult_pred)
  +p_hi = M.Cursor.max_nat(M.PointsState.last_period_of(ps), del_tick)
  +e_hi = M.Cursor.max_nat(M.PointsState.last_epoch_of(ps), del_epoch)
  +ps1 = M.PointsState.delete_momentum(ps, del_tick, frontier_tick, 1n+mult_pred)
  +want_p = Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(t_tick, q_tick), Nat.is_le(q_tick, p_hi)), None{}, M.PointMap.get(M.PointsState.periods_of(ps), q_tick))
  +want_e = Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(t_epoch, q_epoch), Nat.is_le(q_epoch, e_hi)), None{}, M.PointMap.get(M.PointsState.epochs_of(ps), q_epoch))
  Bool.and(M.MaybePoint.eq(M.PointMap.get(M.PointsState.periods_of(ps1), q_tick), want_p),
    Bool.and(M.MaybePoint.eq(M.PointMap.get(M.PointsState.epochs_of(ps1), q_epoch), want_e),
      Bool.and(M.Cursor.strictly_lt(M.PointsState.last_period_of(ps1), t_tick),
        Bool.and(M.Cursor.le(M.PointsState.last_period_of(ps1), M.PointsState.last_period_of(ps)),
          Bool.and(M.Cursor.strictly_lt(M.PointsState.last_epoch_of(ps1), t_epoch),
            M.Cursor.le(M.PointsState.last_epoch_of(ps1), M.PointsState.last_epoch_of(ps)))))))

# Law 17: Production PointsImpl::delete_momentum (points.rs:218-275).
# Note (RS-26): Go consensus/points.go DeleteMomentum is a no-op; v2
# intentionally rewinds last_completed_period / last_completed_epoch strictly
# below target_tick = min(frontier_tick, del_tick) (to -1 / None{} when
# target == 0, never advancing) and deletes existing stored period/epoch keys
# in [target..=max(prev, deleted)] (skipping absent keys, preserving all
# earlier keys verbatim) while preserving strict B11 #6 EndHash validation on
# every subsequent read (Laws 15-16).
law delete_momentum_invalidates_reorged_points_and_cursors:
  for +ps: M.PointsState
  for +del_tick: Nat
  for +frontier_tick: Maybe<&2, Nat>
  for +mult_pred: Nat
  for +q_tick: Nat
  for +q_epoch: Nat
  for p_sorted: {M.PointMap.sorted(M.PointsState.periods_of(ps)) == True{} : Bool}
  for e_sorted: {M.PointMap.sorted(M.PointsState.epochs_of(ps)) == True{} : Bool}
  {delete_mom_ok(ps, del_tick, frontier_tick, mult_pred, q_tick, q_epoch) == True{} : Bool}

def epoch_cache_ok(+ec: M.EpochCache, +epoch: Nat, +proof_hash: Nat, +fork_hash: Nat, +ticks: +List<+List<M.PillarDeleg>>, +fork_ticks: +List<+List<M.PillarDeleg>>) -> Bool:
  +ec0 = M.EpochCache.on_delete_momentum(ec)
  +r_nc = M.EpochCache.get_or_compute(ec0, epoch, fork_hash, True{}, False{}, fork_ticks)
  +r1 = M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(r_nc), epoch, proof_hash, True{}, True{}, ticks)
  +r2 = M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(r1), epoch, proof_hash, True{}, True{}, ticks)
  +r_fk = M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(r1), epoch, fork_hash, True{}, False{}, fork_ticks)
  +r3 = M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(r_fk), epoch, proof_hash, True{}, True{}, ticks)
  +expected = M.EpochCache.compute_epoch_avg(ticks)
  +expected_fk = M.EpochCache.compute_epoch_avg(fork_ticks)
  Bool.and(M.EpochMap.is_none(M.EpochMap.get(M.EpochCache.entries_of(M.EpochLookupOut.cache_of(r_nc)), epoch)),
    Bool.and(Bool.not(M.EpochLookupOut.hit_of(r1)),
      Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(r1), expected),
        Bool.and(M.EpochLookupOut.hit_of(r2),
          Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(r2), expected),
            Bool.and(Bool.not(M.EpochLookupOut.hit_of(r_fk)),
              Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(r_fk), expected_fk),
                Bool.and(M.EpochLookupOut.hit_of(r3),
                  M.SortPD.eq(M.EpochLookupOut.delegs_of(r3), expected)))))))))

# Law 18: Production ElectionManager::epoch_proof_cache (election.rs:472-583,
# 626-630) keyed by (epoch, proof_hash) with canonical-branch gating:
# non-canonical/forked epochs never enter or overwrite the cache, canonical
# epochs match full multi-tick compute_epoch_avg on both cold compute and
# subsequent 0-loop cache hit, and a forked proof_hash != proof_hash is never
# served as a canonical cache hit.
law epoch_delegation_zero_loop_matches_tick_scan:
  for +ec: M.EpochCache
  for +epoch: Nat
  for +proof_hash: Nat
  for +fork_hash: Nat
  for +ticks: +List<+List<M.PillarDeleg>>
  for +fork_ticks: +List<+List<M.PillarDeleg>>
  for neq: {Nat.is_eq(proof_hash, fork_hash) == False{} : Bool}
  {epoch_cache_ok(ec, epoch, proof_hash, fork_hash, ticks, fork_ticks) == True{} : Bool}

# =============================================================================
# Domain 4: FinalityWatermark & Exact Go 30-Deep Reorg Cap (4 laws)
# =============================================================================

# Law 19: With FinalityWatermark at default 0, Reorg.check matches Go's
# chain_bridge.go:483 exact > 30 cap byte-for-byte (depth 30 allowed, 31 rejected).
law finality_watermark_zero_preserves_exact_go_30_cap:
  for +frontier: Nat
  for +target: Nat
  {M.Reorg.check(frontier, target, 0n) == M.Reorg.check_go(frontier, target) : M.ReorgOutcome}

# Law 20: FinalityWatermark strictly rejects target < finalized with ErrFinalized
# before frontier/depth checks, and allows iff finalized <= target <= frontier
# and frontier - target <= 30.
law finality_watermark_clamps_reorg_depth:
  for +frontier: Nat
  for +target: Nat
  for +finalized: Nat
  {M.Reorg.check(frontier, target, finalized)
    == Bool.pick(M.ReorgOutcome, Nat.is_lt(target, finalized),
         M.ErrFinalized{},
         Bool.pick(M.ReorgOutcome, Nat.is_gt(target, frontier),
           M.ErrAboveFrontier{},
           Bool.pick(M.ReorgOutcome, Nat.is_le(Nat.sub(frontier, target), 30n),
             M.ReorgOk{},
             M.ErrTooDeep{})))
    : M.ReorgOutcome}

# Law 21: Any reorg depth strictly above 30 (>= 31) is always rejected regardless
# of watermark height.
law reorg_depth_strictly_above_30_always_rejected:
  for +target: Nat
  for +extra: Nat
  for +finalized: Nat
  {M.Reorg.is_ok(M.Reorg.check(Nat.add(target, Nat.add(31n, extra)), target, finalized)) == False{} : Bool}

# Law 22: FinalityWatermark is monotonically non-decreasing across any sequence
# of advance notifications.
law finality_watermark_monotonic_across_advances:
  for +hs: +List<Nat>
  for +cur: Nat
  {Nat.is_ge(M.Watermark.run_advances(hs, cur), cur) == True{} : Bool}
