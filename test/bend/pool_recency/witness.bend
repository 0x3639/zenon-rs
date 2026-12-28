import Base
import ./pool_recency.bend as M

# One witness per pool_recency mutant in mutants.py: a single case of a named
# law, computed directly on pool_recency.bend (without importing LAWS.bend or
# PROOF.bend). Every witness must print True on the model and False with its
# mutant applied.

# Readings, as in LAWS.bend
# -------------------------

def same_bool(+a: Bool, +b: Bool) -> Bool:
  match a b:
    case True{} True{}:
      True{}
    case False{} False{}:
      True{}
    case _ _:
      False{}

def same_ack_outcome(+a: M.AckOutcome, +b: M.AckOutcome) -> Bool:
  match a b:
    case M.AckOk{} M.AckOk{}:
      True{}
    case M.ErrNotCanonical{} M.ErrNotCanonical{}:
      True{}
    case M.ErrStaleSpork{} M.ErrStaleSpork{}:
      True{}
    case _ _:
      False{}

def same_acct_view(+a: M.AcctView, +b: M.AcctView) -> Bool:
  match a b:
    case M.ViewStable{ha, hsa, ba} M.ViewStable{hb, hsb, bb}:
      Bool.and(Nat.is_eq(ha, hb), Bool.and(Nat.is_eq(hsa, hsb), Nat.is_eq(ba, bb)))
    case M.ViewPooled{ha, ba, ca} M.ViewPooled{hb, bb, cb}:
      Bool.and(Nat.is_eq(ha, hb), Bool.and(Nat.is_eq(ba, bb), Nat.is_eq(ca, cb)))
    case _ _:
      False{}

def all_blocks_below_cut(+bs: +List<M.FilterBlock>, +addr: Nat, +cut_h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{M.FilterBlock{a, h, _, _}, t}:
      Bool.and(Bool.pick(Bool, Nat.is_eq(a, addr), Nat.is_lt(h, cut_h), True{}), all_blocks_below_cut(t, addr, cut_h))

# Witness inputs
# --------------

def blk_h3() -> M.PoolBlock:
  M.PoolBlock{1n, 3n, 10n, 10n, 40n, 2n, 1n, 1n}

def blk_h7() -> M.PoolBlock:
  M.PoolBlock{1n, 7n, 10n, 10n, 50n, 1n, 1n, 1n}

def batch_b1() -> M.PoolBatch:
  M.PoolBatch{1n, 0n, [blk_h7()]}

def batch_b2() -> M.PoolBatch:
  M.PoolBatch{2n, 0n, [blk_h3()]}

# N35/B4 multi-block fork-point witness (matching Go TestAccountPool_BatchCompetesAtItsForkPoint):
# existing competitor at height 1 has ratio 10/10 = 1, hash 5;
# incoming 2-block batch has first(h=1) with higher ratio 50/10 = 5, hash 1,
# but head(h=2) with tied ratio 10/10 = 1 and larger hash 9 >= 5 -> MUST be refused!
def pool_fork_comp() -> M.AcctPool:
  M.AcctPool{0n, 100n, [M.PoolBatch{1n, 0n, [M.PoolBlock{1n, 5n, 10n, 10n, 10n, 1n, 1n, 1n}]}]}

def cand_strong_first_weak_head() -> M.PoolBatch:
  M.PoolBatch{2n, 0n, [
    M.PoolBlock{1n, 1n, 50n, 10n, 5n, 2n, 1n, 1n},
    M.PoolBlock{2n, 9n, 10n, 10n, 5n, 2n, 1n, 1n}
  ]}

def batch_overspend() -> M.PoolBatch:
  M.PoolBatch{3n, 0n, [M.PoolBlock{1n, 1n, 10n, 10n, 80n, 3n, 1n, 1n}]}

def pool_below_stable() -> M.AcctPool:
  M.AcctPool{5n, 100n, [M.PoolBatch{1n, 3n, [M.PoolBlock{4n, 9n, 10n, 10n, 10n, 1n, 1n, 1n}]}]}

def batch_below_stable() -> M.PoolBatch:
  M.PoolBatch{2n, 3n, [M.PoolBlock{4n, 1n, 10n, 10n, 10n, 2n, 1n, 1n}]}

def contract_receive_batch() -> M.PoolBatch:
  M.PoolBatch{7n, 0n, [M.PoolBlock{1n, 11n, 0n, 0n, 0n, 7n, 1n, 0n}, M.PoolBlock{2n, 12n, 0n, 0n, 0n, 7n, 1n, 2n}]}

def pool_contract_receive() -> M.AcctPool:
  M.AcctPool{0n, 100n, [contract_receive_batch()]}

# B3 chain: A(h1) <- B(h2) <- C(h3)
def batch_a() -> M.PoolBatch:
  M.PoolBatch{10n, 0n, [M.PoolBlock{1n, 101n, 10n, 10n, 10n, 10n, 1n, 1n}]}

def batch_a_diff_sig() -> M.PoolBatch:
  M.PoolBatch{10n, 0n, [M.PoolBlock{1n, 101n, 10n, 10n, 10n, 10n, 1n, 3n}]}

def batch_b() -> M.PoolBatch:
  M.PoolBatch{11n, 1n, [M.PoolBlock{2n, 102n, 10n, 10n, 10n, 11n, 1n, 1n}]}

def batch_c() -> M.PoolBatch:
  M.PoolBatch{12n, 2n, [M.PoolBlock{3n, 103n, 10n, 10n, 10n, 12n, 1n, 1n}]}

def pool_abc() -> M.AcctPool:
  M.AcctPool{0n, 100n, [batch_c(), batch_b(), batch_a()]}

def sys_abc() -> M.PoolSystem:
  M.PoolSystem{[M.StableAcct{1n, 0n, 0n, 100n}], [M.AcctMgrEntry{1n, pool_abc()}], 3n, 1n}

# B1 duplicate-descendant setup: base(1), batch [d2(2), H3(3)], tip(4) = 4 blocks / 3 batches.
def batch_desc_base() -> M.PoolBatch:
  M.PoolBatch{20n, 0n, [M.PoolBlock{1n, 201n, 10n, 10n, 10n, 20n, 1n, 1n}]}

def batch_desc_mid() -> M.PoolBatch:
  M.PoolBatch{21n, 1n, [
    M.PoolBlock{2n, 202n, 10n, 10n, 10n, 21n, 1n, 1n},
    M.PoolBlock{3n, 203n, 10n, 10n, 10n, 21n, 1n, 1n}
  ]}

def batch_desc_tip() -> M.PoolBatch:
  M.PoolBatch{22n, 3n, [M.PoolBlock{4n, 204n, 10n, 10n, 10n, 22n, 1n, 1n}]}

def pool_with_desc() -> M.AcctPool:
  M.AcctPool{0n, 100n, [batch_desc_tip(), batch_desc_mid(), batch_desc_base()]}

def batch_d2_copy() -> M.PoolBatch:
  M.PoolBatch{99n, 1n, [M.PoolBlock{2n, 202n, 10n, 10n, 10n, 99n, 1n, 1n}]}

# B3.3 modified-descendant batch: head H3(3) is byte-identical (sig=1),
# descendant d2'(2) has same (height, hash) but modified sig_tag = 9 != 1.
def batch_desc_mid_mod() -> M.PoolBatch:
  M.PoolBatch{21n, 1n, [
    M.PoolBlock{2n, 202n, 10n, 10n, 10n, 21n, 1n, 9n},
    M.PoolBlock{3n, 203n, 10n, 10n, 10n, 21n, 1n, 1n}
  ]}

def opt_blk_sig_tag(+m: Maybe<&2, M.PoolBlock>) -> Nat:
  match m:
    case None{}:
      0n
    case Some{M.PoolBlock{_, _, _, _, _, _, _, st}}:
      st

# An embedded contract's receive [send(1), receive(2)]: its `sig_tag` is even and is
# the ChangesHash of the receive, 0n for none; `tp` is the plasma it says it used.
def contract_batch(+tp: Nat, +changes_hash: Nat) -> M.PoolBatch:
  M.PoolBatch{31n, 0n, [M.PoolBlock{1n, 301n, 0n, 0n, 10n, 31n, 1n, 0n}, M.PoolBlock{2n, 302n, tp, tp, 0n, 31n, 1n, changes_hash}]}

def contract_tip() -> M.PoolBatch:
  M.PoolBatch{32n, 2n, [M.PoolBlock{3n, 303n, 0n, 0n, 0n, 32n, 1n, 6n}]}

def pool_contract(+tp: Nat, +changes_hash: Nat) -> M.AcctPool:
  M.AcctPool{0n, 100n, [contract_tip(), contract_batch(tp, changes_hash)]}

# Another receive on the same previous block. No plasma on both sides is a tie, and
# its hash is the smaller one, so by price alone it wins.
def contract_rival() -> M.PoolBatch:
  M.PoolBatch{33n, 0n, [M.PoolBlock{1n, 201n, 0n, 0n, 5n, 33n, 1n, 4n}]}

# The plasma and the number of batches of what is pending.
def opt_blk_plasma(+m: Maybe<&2, M.PoolBlock>) -> Nat:
  match m:
    case None{}:
      0n
    case Some{M.PoolBlock{_, _, tp, _, _, _, _, _}}:
      tp

def plasma_at(+p: M.AcctPool, +h: Nat) -> Nat:
  opt_blk_plasma(M.Batches.find_by_height(M.AcctPool.batches_of(p), h))

def batch_count(+p: M.AcctPool) -> Nat:
  M.Batches.len(M.AcctPool.batches_of(p))

def pool_two_batches() -> M.AcctPool:
  M.AcctPool{0n, 100n, [
    M.PoolBatch{2n, 1n, [M.PoolBlock{2n, 6n, 10n, 10n, 10n, 2n, 5n, 1n}]},
    M.PoolBatch{1n, 0n, [M.PoolBlock{1n, 5n, 10n, 10n, 10n, 1n, 3n, 1n}]}
  ]}

def pool_high_ack() -> M.AcctPool:
  M.AcctPool{0n, 100n, [M.PoolBatch{1n, 0n, [M.PoolBlock{1n, 5n, 10n, 10n, 10n, 1n, 20n, 1n}]}]}

def cfg_height_1() -> M.AckConfig:
  M.AckConfig{M.HashHeight{100n, 1n}, 1n, [M.SporkRec{1n, True{}, 0n, 0n}], [M.CanonEntry{1n, 100n}]}

def cfg_active_100() -> M.AckConfig:
  M.AckConfig{
    M.HashHeight{1000n, 100n},
    1n,
    [M.SporkRec{1n, True{}, 10n, 10n}],
    [M.CanonEntry{105n, 555n}, M.CanonEntry{100n, 1000n}, M.CanonEntry{50n, 500n}, M.CanonEntry{5n, 50n}]
  }

# B2 delayed-activation config: spork 2 has enforcement_h = 90, cache_active_h = 95,
# parent_h = 100 -> ack 92 MUST be ErrStaleSpork{}, ack 95 MUST be AckOk{}.
def cfg_delayed_spork() -> M.AckConfig:
  M.AckConfig{
    M.HashHeight{1000n, 100n},
    1n,
    [M.SporkRec{1n, True{}, 10n, 10n}, M.SporkRec{2n, True{}, 90n, 95n}],
    [M.CanonEntry{100n, 1000n}, M.CanonEntry{95n, 950n}, M.CanonEntry{92n, 920n}]
  }

# B5 height-1 cache rule (chain/cache/spork.go:19): parent_h = 5, SporkRec{1, True, 0, 0} ->
# ack 1 MUST return ErrStaleSpork{} (height 1 is never spork-active in cache), ack 2 MUST return AckOk{}.
def cfg_height1_cache() -> M.AckConfig:
  M.AckConfig{
    M.HashHeight{500n, 5n},
    1n,
    [M.SporkRec{1n, True{}, 0n, 0n}],
    [M.CanonEntry{5n, 500n}, M.CanonEntry{2n, 200n}, M.CanonEntry{1n, 100n}]
  }

def filter_cut_blocks() -> +List<M.FilterBlock>:
  [
    M.FilterBlock{1n, 1n, False{}, M.HashHeight{500n, 50n}},
    M.FilterBlock{1n, 2n, False{}, M.HashHeight{50n, 5n}},
    M.FilterBlock{1n, 3n, False{}, M.HashHeight{500n, 50n}}
  ]

def sys_empty_funded() -> M.PoolSystem:
  M.PoolSystem{[M.StableAcct{1n, 0n, 0n, 100n}], Nil{}, 0n, 0n}

def ibd_updates() -> +List<M.MomUpdate>:
  [M.MomUpdate{1n, 1n, 101n, 90n, batch_a()}]

# Witnesses (30 total — one per pool_recency mutant in mutants.py)
# ----------------------------------------------------------------

# LAW 1: higher_priority(a, a) is strictly False (equal hash never replaces itself).
def priority_tie_uses_le() -> Bool:
  Bool.not(M.Pool.higher_priority(blk_h7(), blk_h7()))

# LAW 2: on tied plasma ratio, strictly smaller hash wins (3 < 7).
def priority_tie_reverses_hash() -> Bool:
  same_bool(M.Pool.higher_priority(blk_h3(), blk_h7()), Nat.is_lt(3n, 7n))

# LAW 4 (B4/N35): multi-block batch competes by Batch.head(cand) against Batch.first(comp)
# (not Batch.first(cand)); strong first + losing head MUST be refused.
def priority_uses_first_not_head() -> Bool:
  Bool.not(M.PoolStepOut.is_ok(M.AcctPool.insert(pool_fork_comp(), cand_strong_first_weak_head(), False{})))

# LAW 3: different-id replacement drops b1 atomically so pending_spend == 40 and len == 1.
def replace_keeps_old_batch() -> Bool:
  +res = M.PoolStepOut.pool(M.AcctPool.insert(M.AcctPool{0n, 100n, [batch_b1()]}, batch_b2(), False{}))
  Bool.and(Nat.is_eq(M.AcctPool.pending_spend(res), 40n), Nat.is_eq(M.Batches.len(M.AcctPool.batches_of(res)), 1n))

# LAW 5: overspending batch (spend 80 > stable_bal 50) is refused so pending_spend <= stable_bal.
def insert_skips_balance_check() -> Bool:
  +res = M.AcctPool.apply_action(M.AcctPool.init(0n, 50n), M.PAInsert{batch_overspend(), False{}})
  Nat.is_le(M.AcctPool.pending_spend(res), M.AcctPool.stable_bal_of(res))

# LAW 6: inserting a batch targeting prev_h = 3 < stable_h = 5 is refused even when force == True.
def insert_allows_below_stable() -> Bool:
  Bool.not(M.PoolStepOut.is_ok(M.AcctPool.insert(pool_below_stable(), batch_below_stable(), True{})))

# LAW 8: popping a 2-block ContractReceive + descendant batch (batch_id = 7) leaves zero blocks with batch_id = 7.
def pop_drops_only_last_block() -> Bool:
  Bool.not(M.Batches.has_batch_id(M.AcctPool.batches_of(M.AcctPool.pop(pool_contract_receive())), 7n))

# LAW 10 (B3): on chain A(h1) <- B(h2) <- C(h3), force-adding identical A,
# force-adding byte-different same-id A, and committing A via commit_momentum_slow
# all retain later pending blocks B(h2) <- C(h3) intact.
def force_add_drops_later_pending() -> Bool:
  +p_same = M.PoolStepOut.pool(M.AcctPool.insert(pool_abc(), batch_a(), True{}))
  +p_diff = M.PoolStepOut.pool(M.AcctPool.insert(pool_abc(), batch_a_diff_sig(), True{}))
  +s_comm = M.PoolSystem.commit_momentum_slow(sys_abc(), ibd_updates(), 1n, True{})
  +ok_same = Bool.and(Nat.is_eq(M.Batches.len(M.AcctPool.batches_of(p_same)), 3n), Nat.is_eq(M.AcctPool.frontier_h(p_same), 3n))
  +ok_diff = Bool.and(Nat.is_eq(M.Batches.len(M.AcctPool.batches_of(p_diff)), 3n), Nat.is_eq(M.AcctPool.frontier_h(p_diff), 3n))
  +ok_comm = Nat.is_eq(M.PoolSystem.uncommitted_count_of(s_comm), 2n)
  Bool.and(ok_same, Bool.and(ok_diff, ok_comm))

# LAW 10b (B1): on base(1), batch [d2(2), H3(3)], tip(4), a copy of the pending descendant d2
# is refused if it is not forced and a no-op if it is, both leaving cnt == 4, batches == 3.
def insert_ignores_pending_descendant_dup() -> Bool:
  +o_nonf = M.AcctPool.insert(pool_with_desc(), batch_d2_copy(), False{})
  +o_forc = M.AcctPool.insert(pool_with_desc(), batch_d2_copy(), True{})
  +p_nonf = M.PoolStepOut.pool(o_nonf)
  +p_forc = M.PoolStepOut.pool(o_forc)
  +ok_nonf = Bool.and(Bool.not(M.PoolStepOut.is_ok(o_nonf)), Bool.and(Nat.is_eq(M.AcctPool.block_count(p_nonf), 4n), Nat.is_eq(M.Batches.len(M.AcctPool.batches_of(p_nonf)), 3n)))
  +ok_forc = Bool.and(M.PoolStepOut.is_ok(o_forc), Bool.and(Nat.is_eq(M.AcctPool.block_count(p_forc), 4n), Nat.is_eq(M.Batches.len(M.AcctPool.batches_of(p_forc)), 3n)))
  Bool.and(ok_nonf, ok_forc)

# LAW 10a/b (B3.3): on base(1), [d2(2, sig=1), H3(3, sig=1)], tip(4), forced re-add of
# [d2'(2, sig=9), H3(3, sig=1)] MUST replace the batch (storing d2' with sig=9) and keep tip(4).
def dup_check_compares_head_bytes_only() -> Bool:
  +o = M.AcctPool.insert(pool_with_desc(), batch_desc_mid_mod(), True{})
  +p = M.PoolStepOut.pool(o)
  +sig_at_2 = opt_blk_sig_tag(M.Batches.find_by_height(M.AcctPool.batches_of(p), 2n))
  Bool.and(M.PoolStepOut.is_ok(o), Bool.and(Nat.is_eq(sig_at_2, 9n), Bool.and(Nat.is_eq(M.AcctPool.block_count(p), 4n), Nat.is_eq(M.Batches.len(M.AcctPool.batches_of(p)), 3n))))

# LAW 3: a contract's batch with a ChangesHash stays, whatever another one's price is.
def better_price_replaces_immutable_batch() -> Bool:
  +o = M.AcctPool.insert(pool_contract(0n, 2n), contract_rival(), False{})
  Bool.and(Bool.not(M.PoolStepOut.is_ok(o)), Nat.is_eq(batch_count(M.PoolStepOut.pool(o)), 2n))

# LAW 3: without a ChangesHash the price decides as for a user's block.
def immutable_ignores_changes_hash() -> Bool:
  +o = M.AcctPool.insert(pool_contract(0n, 0n), contract_rival(), False{})
  Bool.and(M.PoolStepOut.is_ok(o), Nat.is_eq(batch_count(M.PoolStepOut.pool(o)), 1n))

# LAW 3: the `sig_tag` of a user's block is a signature, so a smaller hash replaces it.
def immutable_ignores_embedded() -> Bool:
  M.PoolStepOut.is_ok(M.AcctPool.insert(M.AcctPool{0n, 100n, [batch_b1()]}, batch_b2(), False{}))

# LAW 10b: the pending batch A(h1) once more is refused, and so is a pending contract's.
def repeat_is_accepted() -> Bool:
  +o_user = M.AcctPool.insert(pool_abc(), batch_a(), False{})
  +o_contract = M.AcctPool.insert(pool_contract(0n, 2n), contract_batch(0n, 2n), False{})
  Bool.and(Bool.not(M.PoolStepOut.is_ok(o_user)), Bool.not(M.PoolStepOut.is_ok(o_contract)))

# LAW 10b: a contract receive without plasma takes the place of the copy that says 5.
def plasma_correction_refused() -> Bool:
  +o = M.AcctPool.insert(pool_contract(5n, 2n), contract_batch(0n, 2n), False{})
  Bool.and(M.PoolStepOut.is_ok(o), Nat.is_eq(plasma_at(M.PoolStepOut.pool(o), 2n), 0n))

# LAW 10b: the other way round the copy that says 5 is refused.
def any_copy_replaces_contract_receive() -> Bool:
  +o = M.AcctPool.insert(pool_contract(0n, 2n), contract_batch(5n, 2n), False{})
  Bool.and(Bool.not(M.PoolStepOut.is_ok(o)), Nat.is_eq(plasma_at(M.PoolStepOut.pool(o), 2n), 0n))

# LAW 10b: what is pending above the corrected receive stays.
def plasma_correction_drops_later_pending() -> Bool:
  +o = M.AcctPool.insert(pool_contract(5n, 2n), contract_batch(0n, 2n), False{})
  Nat.is_eq(batch_count(M.PoolStepOut.pool(o)), 2n)

# LAW 11: rebase advancing stable_h to 1 drops confirmed batch 1 and retains exact valid suffix batch 2.
def rebase_drops_valid_suffix() -> Bool:
  +rebased = M.AcctPool.rebase(pool_two_batches(), 1n, 100n, 10n)
  Nat.is_eq(M.Batches.len(M.AcctPool.batches_of(rebased)), 1n)

# LAW 12: rebase(..., mom_fh = 10) evicts batch acknowledging height 20 > 10.
def rebase_keeps_ack_above_frontier() -> Bool:
  +rebased = M.AcctPool.rebase(pool_high_ack(), 0n, 100n, 10n)
  M.Batches.all_ack_le(M.AcctPool.batches_of(rebased), 10n)

# LAW 13: Height-1/genesis rule: at parent.height == 1, AckReq.check always accepts.
def ack_enforces_at_height_1() -> Bool:
  same_ack_outcome(M.AckReq.check(cfg_height_1(), False{}, M.HashHeight{999n, 5n}), M.AckOk{})

# LAW 14: embedded contract blocks are unconditionally exempt from AckReq.check.
def ack_checks_embedded() -> Bool:
  same_ack_outcome(M.AckReq.check(cfg_active_100(), True{}, M.HashHeight{999n, 500n}), M.AckOk{})

# LAW 15 (upper bound): active AckReq rejects user block acknowledging height 105 > parent 100.
def ack_allows_above_parent() -> Bool:
  same_ack_outcome(M.AckReq.check(cfg_active_100(), False{}, M.HashHeight{555n, 105n}), M.ErrNotCanonical{})

# LAW 15 (canonical hash): non-canonical hash at valid height 50 (999 != 500) returns ErrNotCanonical{}.
def ack_skips_canonical_hash_check() -> Bool:
  same_ack_outcome(M.AckReq.check(cfg_active_100(), False{}, M.HashHeight{999n, 50n}), M.ErrNotCanonical{})

# LAW 16 (B2): delayed spork activation (enforcement_h=90, cache_active_h=95, parent_h=100):
# ack 92 MUST return ErrStaleSpork{} and ack 95 MUST return AckOk{}.
def ack_uses_enforcement_height_not_cache_active() -> Bool:
  +o92 = M.AckReq.check(cfg_delayed_spork(), False{}, M.HashHeight{920n, 92n})
  +o95 = M.AckReq.check(cfg_delayed_spork(), False{}, M.HashHeight{950n, 95n})
  Bool.and(same_ack_outcome(o92, M.ErrStaleSpork{}), same_ack_outcome(o95, M.AckOk{}))

# LAW 16 (B5): height-1 cache rule (chain/cache/spork.go:19): parent=5, SporkRec{1, True, 0, 0}:
# ack 1 MUST return ErrStaleSpork{} and ack 2 MUST return AckOk{}.
def ack_height1_active() -> Bool:
  +o1 = M.AckReq.check(cfg_height1_cache(), False{}, M.HashHeight{100n, 1n})
  +o2 = M.AckReq.check(cfg_height1_cache(), False{}, M.HashHeight{200n, 2n})
  Bool.and(same_ack_outcome(o1, M.ErrStaleSpork{}), same_ack_outcome(o2, M.AckOk{}))

# LAW 17: AckReq.filter drops failing block at h=2 AND later block at h=3 of same account.
def ack_filter_keeps_blocks_above_cut() -> Bool:
  +kept = M.AckReq.filter(cfg_active_100(), filter_cut_blocks())
  all_blocks_below_cut(kept, 1n, 2n)

# LAW 18: PoolSystem.insert keeps uncommitted_count == Mgrs.count_blocks(managers).
def uncommitted_count_not_updated() -> Bool:
  M.PoolSystem.well_formed(M.PoolSystem.insert(sys_empty_funded(), 1n, batch_b1(), False{}))

# LAW 19: IBD fast-path commit agrees identically with slow path on StableAccountView.
def ibd_fast_path_skips_stable_update() -> Bool:
  +fast = M.PoolSystem.commit_momentum_fast(sys_empty_funded(), ibd_updates(), 1n, True{})
  +slow = M.PoolSystem.commit_momentum_slow(sys_empty_funded(), ibd_updates(), 1n, True{})
  same_acct_view(M.PoolSystem.account_view(fast, 1n), M.PoolSystem.account_view(slow, 1n))

# LAW 20 (N36): failed commit (ok == False) via commit_momentum_slow restores snapshot
# so uncommitted_count matches commit_momentum_fast (0, not leaked force_add_all blocks).
def slow_failed_commit_skips_restore() -> Bool:
  +fast = M.PoolSystem.commit_momentum_fast(sys_empty_funded(), ibd_updates(), 1n, False{})
  +slow = M.PoolSystem.commit_momentum_slow(sys_empty_funded(), ibd_updates(), 1n, False{})
  Nat.is_eq(M.PoolSystem.uncommitted_count_of(fast), M.PoolSystem.uncommitted_count_of(slow))

# LAW 21 (N37): read_account on unpooled address returns ViewStable without allocating a manager.
def read_miss_allocates_empty_manager() -> Bool:
  +ro = M.PoolSystem.read_account(sys_empty_funded(), 1n)
  Nat.is_eq(M.Mgrs.len(M.PoolSystem.managers_of(M.ReadOutcome.pool_of(ro))), 0n)

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("priority-tie-uses-le " ++ Bool.show(priority_tie_uses_le()))
    IO.print("priority-tie-reverses-hash " ++ Bool.show(priority_tie_reverses_hash()))
    IO.print("priority-uses-first-not-head " ++ Bool.show(priority_uses_first_not_head()))
    IO.print("replace-keeps-old-batch " ++ Bool.show(replace_keeps_old_batch()))
    IO.print("insert-skips-balance-check " ++ Bool.show(insert_skips_balance_check()))
    IO.print("insert-allows-below-stable " ++ Bool.show(insert_allows_below_stable()))
    IO.print("pop-drops-only-last-block " ++ Bool.show(pop_drops_only_last_block()))
    IO.print("force-add-drops-later-pending " ++ Bool.show(force_add_drops_later_pending()))
    IO.print("insert-ignores-pending-descendant-dup " ++ Bool.show(insert_ignores_pending_descendant_dup()))
    IO.print("dup-check-compares-head-bytes-only " ++ Bool.show(dup_check_compares_head_bytes_only()))
    IO.print("better-price-replaces-immutable-batch " ++ Bool.show(better_price_replaces_immutable_batch()))
    IO.print("immutable-ignores-changes-hash " ++ Bool.show(immutable_ignores_changes_hash()))
    IO.print("immutable-ignores-embedded " ++ Bool.show(immutable_ignores_embedded()))
    IO.print("repeat-is-accepted " ++ Bool.show(repeat_is_accepted()))
    IO.print("plasma-correction-refused " ++ Bool.show(plasma_correction_refused()))
    IO.print("any-copy-replaces-contract-receive " ++ Bool.show(any_copy_replaces_contract_receive()))
    IO.print("plasma-correction-drops-later-pending " ++ Bool.show(plasma_correction_drops_later_pending()))
    IO.print("rebase-drops-valid-suffix " ++ Bool.show(rebase_drops_valid_suffix()))
    IO.print("rebase-keeps-ack-above-frontier " ++ Bool.show(rebase_keeps_ack_above_frontier()))
    IO.print("ack-enforces-at-height-1 " ++ Bool.show(ack_enforces_at_height_1()))
    IO.print("ack-checks-embedded " ++ Bool.show(ack_checks_embedded()))
    IO.print("ack-allows-above-parent " ++ Bool.show(ack_allows_above_parent()))
    IO.print("ack-skips-canonical-hash-check " ++ Bool.show(ack_skips_canonical_hash_check()))
    IO.print("ack-uses-enforcement-height-not-cache-active " ++ Bool.show(ack_uses_enforcement_height_not_cache_active()))
    IO.print("ack-height1-active " ++ Bool.show(ack_height1_active()))
    IO.print("ack-filter-keeps-blocks-above-cut " ++ Bool.show(ack_filter_keeps_blocks_above_cut()))
    IO.print("uncommitted-count-not-updated " ++ Bool.show(uncommitted_count_not_updated()))
    IO.print("ibd-fast-path-skips-stable-update " ++ Bool.show(ibd_fast_path_skips_stable_update()))
    IO.print("slow-failed-commit-skips-restore " ++ Bool.show(slow_failed_commit_skips_restore()))
    IO.print("read-miss-allocates-empty-manager " ++ Bool.show(read_miss_allocates_empty_manager()))
