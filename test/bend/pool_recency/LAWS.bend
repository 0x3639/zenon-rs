import Base
import ./pool_recency.bend as M

# The rule: Zenon v2's AccountPool (same-height < hash replacement & spend-once
# conservation, embedded contracts' blocks which no price replaces, repeats of
# pending blocks which are refused, atomic ContractReceive + descendant batch
# insert/pop/rebase, real Go force_add keep-later semantics, uncommitted_count
# == 0 IBD fast-path & StableAccountView) and AcknowledgementRequirement
# (height-1 rule, embedded exemption, canonical hash check, per-spork
# cache-active delayed-activation freshness with NO max_age bound, and
# per-account prefix-cut filter) hold universally over all inputs.
#
# 21 universal laws across 4 domains:
#   1-6.   AccountPool same-height < hash replacement & spend-once conservation
#   7-12.  Atomic ContractReceive + descendant batches, force_add keep-later & rebase
#   13-17. AcknowledgementRequirement spork-set delayed activation, height-1 cache & filter
#   18-21. uncommitted_count == 0 IBD fast-path equivalence & StableAccountView

# Readings used by laws (replicated in witness.bend)
# --------------------------------------------------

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

def batches_all_prev_gt(+bs: +List<M.PoolBatch>, +h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{b, t}:
      Bool.and(Nat.is_gt(M.Batch.prev_h(b), h), batches_all_prev_gt(t, h))

def canon_prefix_eq.go(+m1: Maybe<&2, Nat>, +m2: Maybe<&2, Nat>) -> Bool:
  match m1 m2:
    case None{} None{}:
      True{}
    case Some{x} Some{y}:
      Nat.is_eq(x, y)
    case _ _:
      False{}

def canon_prefix_eq(+c1: +List<M.CanonEntry>, +c2: +List<M.CanonEntry>, +h: Nat) -> Bool:
  canon_prefix_eq.go(M.Canon.get(c1, h), M.Canon.get(c2, h))

def stable_to_view(+sa: M.StableAcct) -> M.AcctView:
  match sa:
    case M.StableAcct{_, h, hash, bal}:
      M.ViewStable{h, hash, bal}

def all_blocks_below_cut(+bs: +List<M.FilterBlock>, +addr: Nat, +cut_h: Nat) -> Bool:
  match bs:
    case Nil{}:
      True{}
    case Con{M.FilterBlock{a, h, _, _}, t}:
      Bool.and(Bool.pick(Bool, Nat.is_eq(a, addr), Nat.is_lt(h, cut_h), True{}), all_blocks_below_cut(t, addr, cut_h))

def list_append_batches(+xs: +List<M.PoolBatch>, +ys: +List<M.PoolBatch>) -> +List<M.PoolBatch>:
  match xs:
    case Nil{}:
      ys
    case Con{h, t}:
      Con{h, list_append_batches(t, ys)}

type StepPair is Data:
  StepPair{keep_later: M.PoolStepOut, dup_desc: M.PoolStepOut}

def spec_block_same_id(+a: M.PoolBlock, +b: M.PoolBlock) -> Bool:
  match a b:
    case M.PoolBlock{h1, hs1, _, _, _, _, _, _} M.PoolBlock{h2, hs2, _, _, _, _, _, _}:
      Bool.and(Nat.is_eq(h1, h2), Nat.is_eq(hs1, hs2))

# Independent whole-record duplicate no-op specification matching Go
# AccountBlock.EqualBytes() (head match compares all blocks in both batches;
# bare-descendant match requires single-block equal_bytes when forced). Only a
# forced repeat is a no-op: Law 10 says what becomes of any other.
def spec_dup_noop(+cand: M.PoolBatch, +cand_head: M.PoolBlock, +hm: M.HeightMatch, +force: Bool) -> Bool:
  match hm:
    case M.HMiss{}:
      False{}
    case M.HHead{eb, eh}:
      Bool.and(spec_block_same_id(cand_head, eh), Bool.or(Bool.not(force), M.Blocks.equal_bytes(M.Batch.blocks_of(eb), M.Batch.blocks_of(cand))))
    case M.HDesc{eblk}:
      Bool.and(spec_block_same_id(cand_head, eblk), Bool.or(Bool.not(force), Bool.and(Nat.is_eq(M.Batch.len(cand), 1n), M.PoolBlock.equal_bytes(eblk, cand_head))))

# Independent specification of what an embedded contract's block is in this model:
# its `sig_tag` is even and is its ChangesHash (0n: none). A user's is odd.
def spec_is_embedded(+tag: Nat) -> Bool:
  match tag:
    case 0n:
      True{}
    case 1n:
      False{}
    case 1n+1n+t:
      spec_is_embedded(t)

# The head of an embedded contract's batch with a ChangesHash.
def spec_is_immutable(+head: Maybe<&2, M.PoolBlock>) -> Bool:
  match head:
    case None{}:
      False{}
    case Some{M.PoolBlock{_, _, _, _, _, _, _, tag}}:
      Bool.and(spec_is_embedded(tag), Nat.is_gt(tag, 0n))

# All that the hash of a block covers is the same.
def spec_same_hashed(+xs: +List<M.PoolBlock>, +ys: +List<M.PoolBlock>) -> Bool:
  match xs ys:
    case Nil{} Nil{}:
      True{}
    case Con{M.PoolBlock{h1, hs1, _, _, sp1, _, ack1, _}, t1} Con{M.PoolBlock{h2, hs2, _, _, sp2, _, ack2, _}, t2}:
      Bool.and(Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(sp1, sp2), Nat.is_eq(ack1, ack2)))), spec_same_hashed(t1, t2))
    case _ _:
      False{}

# Both heads have the same ChangesHash, the pending one has plasma and the other
# one has none.
def spec_clears_plasma(+head: Maybe<&2, M.PoolBlock>, +pending: Maybe<&2, M.PoolBlock>) -> Bool:
  match head pending:
    case Some{M.PoolBlock{_, _, tp1, bp1, _, _, _, tag1}} Some{M.PoolBlock{_, _, tp2, bp2, _, _, _, tag2}}:
      +same_changes_hash = Bool.and(spec_is_embedded(tag2), Nat.is_eq(tag1, tag2))
      Bool.and(same_changes_hash, Bool.and(Bool.or(Nat.is_gt(tp2, 0n), Nat.is_gt(bp2, 0n)), Bool.and(Nat.is_eq(tp1, 0n), Nat.is_eq(bp1, 0n))))
    case _ _:
      False{}

# `dup` is the embedded contract's batch `b` once more, without its plasma.
def spec_corrects_plasma(+dup: M.PoolBatch, +b: M.PoolBatch) -> Bool:
  Bool.and(Bool.and(M.Batch.same_id(dup, b), spec_same_hashed(M.Batch.blocks_of(dup), M.Batch.blocks_of(b))), spec_clears_plasma(M.Batch.head(dup), M.Batch.head(b)))

# Whether `dup` corrects the pending batch on the same previous block, and the
# pending batches with `dup` in that one's place.
def spec_corrects_pending(+bs: +List<M.PoolBatch>, +dup: M.PoolBatch) -> Bool:
  match bs:
    case Nil{}:
      False{}
    case Con{b, t}:
      Bool.pick(Bool, Nat.is_eq(M.Batch.prev_h(b), M.Batch.prev_h(dup)), spec_corrects_plasma(dup, b), spec_corrects_pending(t, dup))

def spec_put_in_place(+bs: +List<M.PoolBatch>, +dup: M.PoolBatch) -> +List<M.PoolBatch>:
  match bs:
    case Nil{}:
      Nil{}
    case Con{b, t}:
      Bool.pick(+List<M.PoolBatch>, Nat.is_eq(M.Batch.prev_h(b), M.Batch.prev_h(dup)), Con{dup, t}, Con{b, spec_put_in_place(t, dup)})

# Independent specification of per-spork cache-active freshness (including height-1
# cache rule ack_h > 1 from chain/cache/spork.go:19 and delayed activation where
# cache_active_h > enforcement_h) used by Law 16.
def spec_all_enforced_active_at(+ss: +List<M.SporkRec>, +ph: Nat, +ack_h: Nat) -> Bool:
  match ss:
    case Nil{}:
      True{}
    case Con{M.SporkRec{_, act, enf_h, cache_h}, t}:
      +req = Bool.and(act, Nat.is_le(enf_h, ph))
      +ok_s = Bool.pick(Bool, req, Bool.and(Nat.is_gt(ack_h, 1n), Bool.and(act, Bool.and(Nat.is_le(cache_h, ack_h), Nat.is_le(enf_h, ack_h)))), True{})
      Bool.and(ok_s, spec_all_enforced_active_at(t, ph, ack_h))

# =============================================================================
# 1. AccountPool Same-Height < Hash Replacement & Spend-Once (Laws 1-6)
# =============================================================================

# LAW 1. Priority is strict (irreflexive & asymmetric): no block replaces itself
# (equal hash is rejected), and if a beats b then b never beats a.
law priority_strict_order:
  for +a: M.PoolBlock
  for +b: M.PoolBlock
  {Bool.and(Bool.not(M.Pool.higher_priority(a, a)), Bool.or(Bool.not(M.Pool.higher_priority(a, b)), Bool.not(M.Pool.higher_priority(b, a)))) == True{} : Bool}

# LAW 2. Exact < hash tie-break polarity on equal plasma ratio (comparing
# incoming head block vs competitor at prev_h + 1):
# when a.total_plasma * b.base_plasma == b.total_plasma * a.base_plasma,
# higher_priority(a, b) holds iff a.hash < b.hash (smaller hash wins; >= rejected).
law same_price_smaller_hash_wins:
  for +a_ht: Nat
  for +a_h: Nat
  for +atp: Nat
  for +abp: Nat
  for +a_sp: Nat
  for +a_bid: Nat
  for +a_ack: Nat
  for +a_st: Nat
  for +b_ht: Nat
  for +b_h: Nat
  for +btp: Nat
  for +bbp: Nat
  for +b_sp: Nat
  for +b_bid: Nat
  for +b_ack: Nat
  for +b_st: Nat
  for tied: {Nat.is_eq(Nat.mul(atp, bbp), Nat.mul(btp, abp)) == True{} : Bool}
  {M.Pool.higher_priority(M.PoolBlock{a_ht, a_h, atp, abp, a_sp, a_bid, a_ack, a_st}, M.PoolBlock{b_ht, b_h, btp, bbp, b_sp, b_bid, b_ack, b_st}) == Nat.is_lt(a_h, b_h) : Bool}

# LAW 3. Different-identifier higher-priority same-height replacement atomically
# replaces competitor b1 and removes ALL old later/descendant batches stacked
# above b1, leaving pending_spend == b2.spend + spend(kept) (never b1 + b2).
# If b1 is an embedded contract's and has a ChangesHash, no price replaces it: b2
# is refused and the pool stays as it is (go-zenon-v1 account_pool.go:1605-1608,
# ErrEmbeddedBlockImmutable).
law replacement_drops_competitor_and_descendants:
  for +sh: Nat
  for +sb: Nat
  for +above: +List<M.PoolBatch>
  for +b1: M.PoolBatch
  for +b2: M.PoolBatch
  for +kept: +List<M.PoolBatch>
  for wf2: {M.Batch.well_formed(b2) == True{} : Bool}
  for same_prev: {M.Batch.prev_h(b1) == M.Batch.prev_h(b2) : Nat}
  for above_gt: {batches_all_prev_gt(above, M.Batch.prev_h(b2)) == True{} : Bool}
  for not_old: {Nat.is_lt(M.Batch.prev_h(b2), sh) == False{} : Bool}
  for not_ff: {Nat.is_eq(M.Batch.prev_h(b2), M.Batches.frontier_h(list_append_batches(above, Con{b1, kept}), sh)) == False{} : Bool}
  for diff_id: {M.Batch.same_id(b2, b1) == False{} : Bool}
  for not_dup: {M.AcctPool.is_pending_dup_noop(list_append_batches(above, Con{b1, kept}), b2, False{}) == False{} : Bool}
  for beats: {M.Pool.priority_ok(b2, b1, False{}) == True{} : Bool}
  for fits: {Nat.is_le(Nat.add(M.Batch.spend(b2), M.Batches.spend(kept)), sb) == True{} : Bool}
  {M.AcctPool.insert(M.AcctPool{sh, sb, list_append_batches(above, Con{b1, kept})}, b2, False{}) == Bool.pick(M.PoolStepOut, spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{M.AcctPool{sh, sb, list_append_batches(above, Con{b1, kept})}}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}

# LAW 4. Different-identifier replacement with equal or larger head-block hash
# on equal price at the same height is unconditionally rejected on non-forced
# insert for ANY incoming batch `cand` (comparing `Batch.head(cand)` against
# competitor `Batch.first(comp)` at prev_h + 1) and leaves the pool untouched.
law replacement_equal_or_larger_hash_rejected:
  for +sh: Nat
  for +sb: Nat
  for +above: +List<M.PoolBatch>
  for +kept: +List<M.PoolBatch>
  for +bid1: Nat
  for +ph: Nat
  for +ht1: Nat
  for +h1: Nat
  for +tp1: Nat
  for +bp1: Nat
  for +sp1: Nat
  for +ack1: Nat
  for +st1: Nat
  for +d1: +List<M.PoolBlock>
  for +cand: M.PoolBatch
  for +ht2: Nat
  for +h2: Nat
  for +tp2: Nat
  for +bp2: Nat
  for +sp2: Nat
  for +bid2: Nat
  for +ack2: Nat
  for +st2: Nat
  for cand_prev: {M.Batch.prev_h(cand) == ph : Nat}
  for cand_head: {M.Batch.head(cand) == Some{M.PoolBlock{ht2, h2, tp2, bp2, sp2, bid2, ack2, st2}} : Maybe<&2, M.PoolBlock>}
  for above_gt: {batches_all_prev_gt(above, ph) == True{} : Bool}
  for not_ff: {Nat.is_eq(ph, M.Batches.frontier_h(list_append_batches(above, Con{M.PoolBatch{bid1, ph, Con{M.PoolBlock{ht1, h1, tp1, bp1, sp1, bid1, ack1, st1}, d1}}, kept}), sh)) == False{} : Bool}
  for diff_id: {M.Batch.same_id(cand, M.PoolBatch{bid1, ph, Con{M.PoolBlock{ht1, h1, tp1, bp1, sp1, bid1, ack1, st1}, d1}}) == False{} : Bool}
  for not_dup: {M.AcctPool.is_pending_dup_noop(list_append_batches(above, Con{M.PoolBatch{bid1, ph, Con{M.PoolBlock{ht1, h1, tp1, bp1, sp1, bid1, ack1, st1}, d1}}, kept}), cand, False{}) == False{} : Bool}
  for tied: {Nat.is_eq(Nat.mul(tp2, bp1), Nat.mul(tp1, bp2)) == True{} : Bool}
  for ge_hash: {Nat.is_ge(h2, h1) == True{} : Bool}
  {M.AcctPool.insert(M.AcctPool{sh, sb, list_append_batches(above, Con{M.PoolBatch{bid1, ph, Con{M.PoolBlock{ht1, h1, tp1, bp1, sp1, bid1, ack1, st1}, d1}}, kept})}, cand, False{}) == M.PoolRefused{M.AcctPool{sh, sb, list_append_batches(above, Con{M.PoolBatch{bid1, ph, Con{M.PoolBlock{ht1, h1, tp1, bp1, sp1, bid1, ack1, st1}, d1}}, kept})}} : M.PoolStepOut}

# LAW 5. Spend-once conservation: across ANY sequence of pool actions (inserts,
# replacements, forced keep-later inserts, pops, and rebases), total pending
# spend NEVER exceeds the account's confirmed stable balance.
law pool_spend_never_exceeds_stable_balance:
  for +acts: +List<M.PoolAction>
  for +ap: M.AcctPool
  for init_ok: {Nat.is_le(M.AcctPool.pending_spend(ap), M.AcctPool.stable_bal_of(ap)) == True{} : Bool}
  {Nat.is_le(M.AcctPool.pending_spend(M.AcctPool.run_actions(acts, ap)), M.AcctPool.stable_bal_of(M.AcctPool.run_actions(acts, ap))) == True{} : Bool}

# LAW 6. Stable-height barrier: inserting a batch targeting prev_h < stable_h is
# unconditionally refused (even when force == True) and leaves the pool unchanged.
law insert_below_stable_height_refused:
  for +ap: M.AcctPool
  for +b: M.PoolBatch
  for +force: Bool
  for below: {Nat.is_lt(M.Batch.prev_h(b), M.AcctPool.stable_h_of(ap)) == True{} : Bool}
  {M.AcctPool.insert(ap, b, force) == M.PoolRefused{ap} : M.PoolStepOut}

# =============================================================================
# 2. Atomic ContractReceive + Descendants, force_add Keep-Later & Rebase (7-11)
# =============================================================================

# LAW 7. Atomic insert-then-pop roundtrip: fast-forward inserting any valid
# ContractReceive + descendant batch and immediately popping restores the EXACT
# pre-insert AcctPool with zero residual descendant blocks.
law insert_then_pop_roundtrip_atomic:
  for +ap: M.AcctPool
  for +b: M.PoolBatch
  for +force: Bool
  for wf_b: {M.Batch.well_formed(b) == True{} : Bool}
  for not_old: {Nat.is_lt(M.Batch.prev_h(b), M.AcctPool.stable_h_of(ap)) == False{} : Bool}
  for is_ff: {Nat.is_eq(M.Batch.prev_h(b), M.AcctPool.frontier_h(ap)) == True{} : Bool}
  for fits: {Nat.is_le(Nat.add(M.Batch.spend(b), M.AcctPool.pending_spend(ap)), M.AcctPool.stable_bal_of(ap)) == True{} : Bool}
  {M.AcctPool.pop(M.PoolStepOut.pool(M.AcctPool.insert(ap, b, force))) == ap : M.AcctPool}

# LAW 8. Atomic batch-ID removal on pop: popping the top batch removes its parent
# AND every descendant sharing its batch_id, leaving zero blocks with that batch_id.
law pop_removes_entire_batch_id:
  for +sh: Nat
  for +sb: Nat
  for +top: M.PoolBatch
  for +rest: +List<M.PoolBatch>
  for fresh_id: {M.Batches.has_batch_id(rest, M.Batch.id_of(top)) == False{} : Bool}
  {M.Batches.has_batch_id(M.AcctPool.batches_of(M.AcctPool.pop(M.AcctPool{sh, sb, Con{top, rest}})), M.Batch.id_of(top)) == False{} : Bool}

# LAW 9. Batch atomicity & height contiguity invariant: every pool action
# (insert, replace, forced keep-later insert, pop, rebase) preserves
# AcctPool.well_formed (non-empty batches, matching batch_ids, contiguous heights).
law batch_atomicity_invariant_preserved:
  for +acts: +List<M.PoolAction>
  for +ap: M.AcctPool
  for wf: {M.AcctPool.well_formed(ap) == True{} : Bool}
  {M.AcctPool.well_formed(M.AcctPool.run_actions(acts, ap)) == True{} : Bool}

# LAW 10. Real Go AccountPool.force_add keep-later semantics & what becomes of a
# repeat (go-zenon-v1 account_pool.go:1562-1603, 1768-1816):
#   (a) At a batch boundary (`above ++ [b1] ++ kept`), force-adding an identical
#       or same-identifier byte-different copy `b2` (including `[d2', H3]` where
#       the head is byte-identical and only a descendant's stored fields differ!)
#       retains EVERY later pending batch in `above` intact above `b2`
#       (never dropping B(h2) <- C(h3)!).
#   (b) For ANY pending block matched at `Batch.end_h(dup)` anywhere in `bs_dup`
#       (head or descendant), `dup` satisfying `spec_dup_noop` is a repeat of it.
#       Forced (then all bytes are the same) it returns `PoolOk{orig}` unchanged.
#       Any other repeat is refused and changes nothing (ErrBlockAlreadyInPool, or
#       ErrAccountBlockGap if it has another previous block), with one exception:
#       a contract receive without plasma takes the place of the pending copy with
#       plasma (`spec_corrects_plasma`), and all other batches stay.
#   Scope note: committed-block duplicates (`prev_h < stable_h`) return
#   `PoolRefused` with the pool unchanged, matching the pool-unchanged post-state
#   of Go/Rust; strict mid-batch fork refusal (`SplitMiss -> PoolRefused`) and
#   whole-batch `rebase` preservation are intentional non-consensus safety
#   hardenings over Go.
law force_add_identical_and_commit_keep_later_pending:
  for +sh: Nat
  for +sb: Nat
  for +above: +List<M.PoolBatch>
  for +b1: M.PoolBatch
  for +b2: M.PoolBatch
  for +kept: +List<M.PoolBatch>
  for +wf1: {M.Batch.well_formed(b1) == True{} : Bool}
  for +wf2: {M.Batch.well_formed(b2) == True{} : Bool}
  for +same_prev: {M.Batch.prev_h(b1) == M.Batch.prev_h(b2) : Nat}
  for +above_gt: {batches_all_prev_gt(above, M.Batch.prev_h(b2)) == True{} : Bool}
  for +not_old: {Nat.is_lt(M.Batch.prev_h(b2), sh) == False{} : Bool}
  for +not_ff: {Nat.is_eq(M.Batch.prev_h(b2), M.Batches.frontier_h(list_append_batches(above, Con{b1, kept}), sh)) == False{} : Bool}
  for +same_id: {M.Batch.same_id(b2, b1) == True{} : Bool}
  for +above_wf: {M.Batches.well_formed(above, M.Batch.end_h(b2)) == True{} : Bool}
  for +fits_all: {Nat.is_le(Nat.add(M.Batches.spend(above), Nat.add(M.Batch.spend(b2), M.Batches.spend(kept))), sb) == True{} : Bool}
  for +bs_dup: +List<M.PoolBatch>
  for +dup: M.PoolBatch
  for +force_dup: Bool
  for +hm: M.HeightMatch
  for +c_blk: M.PoolBlock
  for +wf_dup: {M.Batch.well_formed(dup) == True{} : Bool}
  for +dup_not_old: {Nat.is_lt(M.Batch.prev_h(dup), sh) == False{} : Bool}
  for +dup_not_ff: {Nat.is_eq(M.Batch.prev_h(dup), M.Batches.frontier_h(bs_dup, sh)) == False{} : Bool}
  for +dup_match: {M.Batches.find_match_by_height(bs_dup, M.Batch.end_h(dup)) == hm : M.HeightMatch}
  for +dup_head: {M.Batch.head(dup) == Some{c_blk} : Maybe<&2, M.PoolBlock>}
  for +dup_spec: {spec_dup_noop(dup, c_blk, hm, force_dup) == True{} : Bool}
  {StepPair{M.AcctPool.insert(M.AcctPool{sh, sb, list_append_batches(above, Con{b1, kept})}, b2, True{}), M.AcctPool.insert(M.AcctPool{sh, sb, bs_dup}, dup, force_dup)} == StepPair{M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), list_append_batches(above, Con{b1, kept}), list_append_batches(above, Con{b2, kept}))}}, Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{M.AcctPool{sh, sb, bs_dup}}, Bool.pick(M.PoolStepOut, spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{M.AcctPool{sh, sb, bs_dup}}))} : StepPair}

# LAW 11. Exact atomic rebase suffix preservation: rebase drops the confirmed
# bottom prefix (all end_h <= new_sh) and retains the EXACT valid uncommitted
# suffix stack intact (AcctPool{new_sh, new_sb, suffix_stack}).
law rebase_drops_confirmed_keeps_valid_suffix:
  for +old_sh: Nat
  for +old_sb: Nat
  for +new_sh: Nat
  for +new_sb: Nat
  for +mom_fh: Nat
  for +suffix_stack: +List<M.PoolBatch>
  for +confirmed_stack: +List<M.PoolBatch>
  for +conf_le: {M.Batches.all_end_le(confirmed_stack, new_sh) == True{} : Bool}
  for +suf_wf: {M.Batches.well_formed(suffix_stack, new_sh) == True{} : Bool}
  for +suf_ack: {M.Batches.all_ack_le(suffix_stack, mom_fh) == True{} : Bool}
  for +suf_spend: {Nat.is_le(M.Batches.spend(suffix_stack), new_sb) == True{} : Bool}
  {M.AcctPool.rebase(M.AcctPool{old_sh, old_sb, list_append_batches(suffix_stack, confirmed_stack)}, new_sh, new_sb, mom_fh) == M.AcctPool{new_sh, new_sb, suffix_stack} : M.AcctPool}

# LAW 12. Atomic rebase eviction: after rebase to momentum frontier `mom_fh`,
# every surviving block in the pool acknowledges height <= mom_fh (any batch
# acknowledging above mom_fh is evicted atomically with all later batches).
law rebase_evicts_ack_above_frontier:
  for +ap: M.AcctPool
  for +new_sh: Nat
  for +new_sb: Nat
  for +mom_fh: Nat
  {M.Batches.all_ack_le(M.AcctPool.batches_of(M.AcctPool.rebase(ap, new_sh, new_sb, mom_fh)), mom_fh) == True{} : Bool}

# =============================================================================
# 3. AcknowledgementRequirement (go-zenon chain/acknowledgement_recency.go, 13-17)
# =============================================================================

# LAW 13. Height-1/genesis boundary & pre-spork gating: when parent.height <= 1
# OR DynamicPlasmaSpork is not yet enforced at parent, AckReq.check
# unconditionally accepts every block.
law ack_genesis_and_prespork_accept:
  for +phash: Nat
  for +ph: Nat
  for +dp_id: Nat
  for +ss: +List<M.SporkRec>
  for +chain: +List<M.CanonEntry>
  for +is_emb: Bool
  for +ack: M.HashHeight
  for gate_off: {Bool.or(Nat.is_le(ph, 1n), Bool.not(M.Sporks.has_enforced(ss, dp_id, ph))) == True{} : Bool}
  {M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, is_emb, ack) == M.AckOk{} : M.AckOutcome}

# LAW 14. Embedded contract exemption: embedded blocks are unconditionally
# accepted even when DynamicPlasmaSpork is active and ack is stale or non-canonical.
law ack_embedded_exempt:
  for +cfg: M.AckConfig
  for +ack: M.HashHeight
  {M.AckReq.check(cfg, True{}, ack) == M.AckOk{} : M.AckOutcome}

# LAW 15. Exact parent fast-path & canonicality rules (acknowledgement_recency.go:152-165):
#   - ack == parent ALWAYS returns AckOk{}
#   - when active on a user block with ack != parent, ack.height > parent.height
#     OR non-matching canonical hash ALWAYS returns ErrNotCanonical{}.
law ack_parent_fastpath_and_noncanonical_rejected:
  for +phash: Nat
  for +ph: Nat
  for +dp_id: Nat
  for +ss: +List<M.SporkRec>
  for +chain: +List<M.CanonEntry>
  for +ahash: Nat
  for +ah: Nat
  for gt1: {Nat.is_gt(ph, 1n) == True{} : Bool}
  for dp_on: {M.Sporks.has_enforced(ss, dp_id, ph) == True{} : Bool}
  for not_parent: {M.HashHeight.is_eq(M.HashHeight{ahash, ah}, M.HashHeight{phash, ph}) == False{} : Bool}
  for noncanon: {Bool.or(Nat.is_gt(ah, ph), Bool.not(M.Canon.matches(chain, ah, ahash))) == True{} : Bool}
  {Bool.and(same_ack_outcome(M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, False{}, M.HashHeight{phash, ph}), M.AckOk{}), same_ack_outcome(M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, False{}, M.HashHeight{ahash, ah}), M.ErrNotCanonical{})) == True{} : Bool}

# LAW 16. Exact per-spork cache-active freshness (including height-1 cache rule
# ack.height > 1 from chain/cache/spork.go:19 AND delayed activation where
# enforcement_h <= ack.height < cache_active_h, NO max_age bound): when active
# on a canonical user block (ack != parent, ack.height <= parent.height,
# canonical hash matches), AckReq.check returns AckOk{} iff every spork enforced
# at parent is cache-active at ack.height, and ErrStaleSpork{} otherwise.
law ack_spork_set_freshness_and_delayed_activation:
  for +phash: Nat
  for +ph: Nat
  for +dp_id: Nat
  for +ss: +List<M.SporkRec>
  for +chain: +List<M.CanonEntry>
  for +ahash: Nat
  for +ah: Nat
  for gt1: {Nat.is_gt(ph, 1n) == True{} : Bool}
  for dp_on: {M.Sporks.has_enforced(ss, dp_id, ph) == True{} : Bool}
  for not_parent: {M.HashHeight.is_eq(M.HashHeight{ahash, ah}, M.HashHeight{phash, ph}) == False{} : Bool}
  for in_hi: {Nat.is_le(ah, ph) == True{} : Bool}
  for canon: {M.Canon.matches(chain, ah, ahash) == True{} : Bool}
  {M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, False{}, M.HashHeight{ahash, ah}) == Bool.pick(M.AckOutcome, spec_all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}) : M.AckOutcome}

# LAW 17. Monotonic acceptance across frontier advances & bounded reorgs
# preserving canonical ancestor + exact per-account prefix-cut filter:
#   - Any frontier advance or reorg (c2, ph2) preserving canonical hash at ah
#     and keeping all ph2-enforced sporks cache-active at ah keeps ack accepted.
#   - AckReq.filter removes every block of an account at height >= any failing
#     block height while preserving all blocks strictly below the cut.
law ack_monotonic_advance_reorg_and_filter_cuts:
  for +phash2: Nat
  for +ph2: Nat
  for +dp_id: Nat
  for +ss2: +List<M.SporkRec>
  for +c1: +List<M.CanonEntry>
  for +c2: +List<M.CanonEntry>
  for +ahash: Nat
  for +ah: Nat
  for +bs: +List<M.FilterBlock>
  for +addr: Nat
  for +cut_h: Nat
  for +bad_ack: M.HashHeight
  for canon1: {M.Canon.matches(c1, ah, ahash) == True{} : Bool}
  for preserved: {canon_prefix_eq(c1, c2, ah) == True{} : Bool}
  for adv_hi: {Nat.is_le(ah, ph2) == True{} : Bool}
  for sporks_ok: {M.Sporks.all_enforced_active_at(ss2, ph2, ah) == True{} : Bool}
  for bad_fails: {M.AckOutcome.is_ok(M.AckReq.check(M.AckConfig{M.HashHeight{phash2, ph2}, dp_id, ss2, c2}, False{}, bad_ack)) == False{} : Bool}
  {Bool.and(same_ack_outcome(M.AckReq.check(M.AckConfig{M.HashHeight{phash2, ph2}, dp_id, ss2, c2}, False{}, M.HashHeight{ahash, ah}), M.AckOk{}), all_blocks_below_cut(M.AckReq.filter(M.AckConfig{M.HashHeight{phash2, ph2}, dp_id, ss2, c2}, Con{M.FilterBlock{addr, cut_h, False{}, bad_ack}, bs}), addr, cut_h)) == True{} : Bool}

# =============================================================================
# 4. uncommitted_count == 0 IBD Fast-Path & StableAccountView (Laws 18-21)
# =============================================================================

# LAW 18. Exact uncommitted_count & non-empty manager invariant: across ANY
# sequence of PoolSystem actions, uncommitted_count == Mgrs.count_blocks(managers)
# and no empty AccountManager is ever retained.
law uncommitted_count_invariant_preserved:
  for +acts: +List<M.SysAction>
  for +ps: M.PoolSystem
  for wf: {M.PoolSystem.well_formed(ps) == True{} : Bool}
  {M.PoolSystem.well_formed(M.PoolSystem.run_actions(acts, ps)) == True{} : Bool}

# LAW 19. IBD fast-path commit equivalence (under identical commit validity
# ok == True): when uncommitted_count == 0 (managers == Nil{}), committing any
# confirmed momentum update list via commit_momentum_fast produces the EXACT
# identical PoolSystem (and identical StableAccountView for every address) as
# running the full slow path (force_add_all + stable update + rebuild_mgrs).
law ibd_fast_path_commit_equiv_slow:
  for +st: +List<M.StableAcct>
  for +mfh: Nat
  for +ups: +List<M.MomUpdate>
  for +mom_h: Nat
  for conf: {M.Updates.confirmed_by(ups, M.StableMap.apply_updates(ups, st)) == True{} : Bool}
  {M.PoolSystem.commit_momentum_fast(M.PoolSystem{st, Nil{}, 0n, mfh}, ups, mom_h, True{}) == M.PoolSystem.commit_momentum_slow(M.PoolSystem{st, Nil{}, 0n, mfh}, ups, mom_h, True{}) : M.PoolSystem}

# LAW 20. IBD fast-path failed-momentum equivalence (under identical validation
# failure ok == False): when uncommitted_count == 0, commit_momentum_fast
# (skipping snapshot/restore) yields the EXACT identical PoolSystem as
# commit_momentum_slow (snapshot -> force_add_all -> restore_snapshot).
law ibd_fast_path_failed_commit_equiv_slow:
  for +st: +List<M.StableAcct>
  for +mfh: Nat
  for +ups: +List<M.MomUpdate>
  for +mom_h: Nat
  {M.PoolSystem.commit_momentum_fast(M.PoolSystem{st, Nil{}, 0n, mfh}, ups, mom_h, False{}) == M.PoolSystem.commit_momentum_slow(M.PoolSystem{st, Nil{}, 0n, mfh}, ups, mom_h, False{}) : M.PoolSystem}

# LAW 21. Non-allocating read-miss StableAccountView: reading an unpooled
# address via PoolSystem.read_account returns its exact StableAccountView AND
# leaves PoolSystem (managers map & uncommitted_count) strictly unchanged.
law read_miss_returns_stable_view_no_alloc:
  for +st: +List<M.StableAcct>
  for +ms: +List<M.AcctMgrEntry>
  for +cnt: Nat
  for +mfh: Nat
  for +addr: Nat
  for miss: {M.Mgrs.get(ms, addr) == None{} : Maybe<&2, M.AcctPool>}
  {M.PoolSystem.read_account(M.PoolSystem{st, ms, cnt, mfh}, addr) == M.ReadOutcome{stable_to_view(M.StableMap.get(st, addr)), M.PoolSystem{st, ms, cnt, mfh}} : M.ReadOutcome}
