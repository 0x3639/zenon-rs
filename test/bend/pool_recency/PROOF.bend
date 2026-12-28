import Base
import ../ledger/nat.bend as N
import ../plasma/arith.bend as A
import ./pool_recency.bend as M
import ./LAWS.bend as Laws

# Machine-checked proofs of all 21 laws in pool_recency/LAWS.bend.
# Verified by native Bend 2.0.40 and Lean 4.34.0 --verdict.

# =============================================================================
# 0. Shared Bool / Nat / Cmp / Constructor helpers
# =============================================================================

def mk_pool(+sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>) -> M.AcctPool:
  M.AcctPool{sh, sb, bs}

def mk_batch(+bid: Nat, +ph: Nat, +blks: +List<M.PoolBlock>) -> M.PoolBatch:
  M.PoolBatch{bid, ph, blks}

def mk_cfg(+p: M.HashHeight, +dp_id: Nat, +ss: +List<M.SporkRec>, +chain: +List<M.CanonEntry>) -> M.AckConfig:
  M.AckConfig{p, dp_id, ss, chain}

def mk_sys(+st: +List<M.StableAcct>, +ms: +List<M.AcctMgrEntry>, +cnt: Nat, +mfh: Nat) -> M.PoolSystem:
  M.PoolSystem{st, ms, cnt, mfh}

def mk_cons(+b: M.PoolBatch, +bs: +List<M.PoolBatch>) -> +List<M.PoolBatch>:
  Con{b, bs}

def and_true_l(+a: Bool, +b: Bool, e: {Bool.and(a, b) == True{} : Bool}) -> {a == True{} : Bool}:
  match a:
    case False{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(e))
    case True{}:
      {==}

def and_true_r(+a: Bool, +b: Bool, e: {Bool.and(a, b) == True{} : Bool}) -> {b == True{} : Bool}:
  match a:
    case False{}:
      Empty.absurd({b == True{} : Bool}, N.false_is_not_true(e))
    case True{}:
      e

def and_intro(+a: Bool, +b: Bool, ea: {a == True{} : Bool}, eb: {b == True{} : Bool}) -> {Bool.and(a, b) == True{} : Bool}:
  %Equal.sym(Bool, a, True{}, ea) : {Bool.and(_, b) == True{} : Bool}
  eb

def and_false_r(+a: Bool) -> {Bool.and(a, False{}) == False{} : Bool}:
  match a:
    case True{}:
      {==}
    case False{}:
      {==}

def Cmp.flip(c: Cmp) -> Cmp:
  match c:
    case LT{}:
      GT{}
    case EQ{}:
      EQ{}
    case GT{}:
      LT{}

def cmp_flip(+a: Nat, +b: Nat) -> {Cmp.flip(Nat.cmp(a, b)) == Nat.cmp(b, a) : Cmp}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      cmp_flip(ap, bp)

def cmp_self_eq(+a: Nat) -> {Nat.cmp(a, a) == EQ{} : Cmp}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      cmp_self_eq(ap)

def lt_self_false(+a: Nat) -> {Nat.is_lt(a, a) == False{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      lt_self_false(ap)

def eq_is_cmp_eq_go(+c: Cmp, e: {Cmp.is_eq(c) == True{} : Bool}) -> {c == EQ{} : Cmp}:
  match c:
    case LT{}:
      Empty.absurd({LT{} == EQ{} : Cmp}, N.false_is_not_true(e))
    case EQ{}:
      {==}
    case GT{}:
      Empty.absurd({GT{} == EQ{} : Cmp}, N.false_is_not_true(e))

def eq_is_cmp_eq(+a: Nat, +b: Nat, e: {Nat.is_eq(a, b) == True{} : Bool}) -> {Nat.cmp(a, b) == EQ{} : Cmp}:
  eq_is_cmp_eq_go(Nat.cmp(a, b), e)

def gt_to_eq_false(+a: Nat, +b: Nat, e: {Nat.is_gt(a, b) == True{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))
    case 0n 1n+bp:
      Empty.absurd({False{} == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      gt_to_eq_false(ap, bp, e)

def ge_to_lt_false(+a: Nat, +b: Nat, e: {Nat.is_ge(a, b) == True{} : Bool}) -> {Nat.is_lt(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      ge_to_lt_false(ap, bp, e)

def le_to_gt_false(+a: Nat, +b: Nat, e: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_gt(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      le_to_gt_false(ap, bp, e)

def lt_imp_le(+a: Nat, +b: Nat, +lt: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_le(a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == True{} : Bool}, N.false_is_not_true(lt))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(lt))
    case 1n+ap 1n+bp:
      lt_imp_le(ap, bp, lt)

def lt_le_trans(+a: Nat, +b: Nat, +c: Nat, +ab: {Nat.is_lt(a, b) == True{} : Bool}, +bc: {Nat.is_le(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
  match a b c:
    case 0n 0n _:
      Empty.absurd({Nat.is_lt(0n, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 0n 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 0n 1n+bp 1n+cp:
      {==}
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_lt(1n+ap, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 1n+ap 1n+bp 1n+cp:
      lt_le_trans(ap, bp, cp, ab, bc)

def le_of_add_le_r(+x: Nat, +y: Nat, +z: Nat, +e: {Nat.is_le(Nat.add(x, y), z) == True{} : Bool}) -> {Nat.is_le(y, z) == True{} : Bool}:
  match x z:
    case 0n _:
      e
    case 1n+xp 0n:
      Empty.absurd({Nat.is_le(y, 0n) == True{} : Bool}, N.false_is_not_true(e))
    case 1n+xp 1n+zp:
      A.le_trans(y, zp, 1n+zp, le_of_add_le_r(xp, y, zp, e), A.le_succ(zp))

def add_pos_le_false(+a: Nat, +b: Nat, +pos: {Nat.is_gt(b, 0n) == True{} : Bool}) -> {Nat.is_le(Nat.add(a, b), a) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(pos))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({Nat.is_le(1n+Nat.add(ap, 0n), 1n+ap) == False{} : Bool}, N.false_is_not_true(pos))
    case 1n+ap 1n+bp:
      add_pos_le_false(ap, 1n+bp, {==})

def zero_le(+n: Nat) -> {Nat.is_le(0n, n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+np:
      {==}

# =============================================================================
# 1. Proofs for Laws 1-6 (AccountPool < Hash Replacement & Spend-Once)
# =============================================================================

# Law 1: priority_strict_order
def priority_irrefl(+a: M.PoolBlock) -> {Bool.not(M.Pool.higher_priority(a, a)) == True{} : Bool}:
  match a:
    case M.PoolBlock{_, ah, atp, abp, _, _, _, _}:
      +ceq = cmp_self_eq(Nat.mul(atp, abp))
      %Equal.sym(Cmp, Nat.cmp(Nat.mul(atp, abp), Nat.mul(atp, abp)), EQ{}, ceq) : {Bool.not(M.Pool.higher_priority.cmp(_, ah, ah)) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_lt(ah, ah), False{}, lt_self_false(ah)) : {Bool.not(_) == True{} : Bool}
      {==}

def lt_asym_go(+c: Cmp, +ah: Nat, +bh: Nat, +ec: {Nat.cmp(ah, bh) == c : Cmp}) -> {Bool.or(Bool.not(Cmp.is_lt(c)), Bool.not(Cmp.is_lt(Cmp.flip(c)))) == True{} : Bool}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      {==}
    case GT{}:
      {==}

def priority_asym_go(+c: Cmp, +ah: Nat, +bh: Nat) -> {Bool.or(Bool.not(M.Pool.higher_priority.cmp(c, ah, bh)), Bool.not(M.Pool.higher_priority.cmp(Cmp.flip(c), bh, ah))) == True{} : Bool}:
  match c:
    case GT{}:
      {==}
    case LT{}:
      {==}
    case EQ{}:
      %cmp_flip(ah, bh) : {Bool.or(Bool.not(Cmp.is_lt(Nat.cmp(ah, bh))), Bool.not(Cmp.is_lt(_))) == True{} : Bool}
      lt_asym_go(Nat.cmp(ah, bh), ah, bh, {==})

def priority_asym(+a: M.PoolBlock, +b: M.PoolBlock) -> {Bool.or(Bool.not(M.Pool.higher_priority(a, b)), Bool.not(M.Pool.higher_priority(b, a))) == True{} : Bool}:
  match a b:
    case M.PoolBlock{_, ah, atp, abp, _, _, _, _} M.PoolBlock{_, bh, btp, bbp, _, _, _, _}:
      +x = Nat.mul(atp, bbp)
      +y = Nat.mul(btp, abp)
      %cmp_flip(x, y) : {Bool.or(Bool.not(M.Pool.higher_priority.cmp(Nat.cmp(x, y), ah, bh)), Bool.not(M.Pool.higher_priority.cmp(_, bh, ah))) == True{} : Bool}
      priority_asym_go(Nat.cmp(x, y), ah, bh)

def Laws.priority_strict_order(a, b):
  and_intro(Bool.not(M.Pool.higher_priority(a, a)), Bool.or(Bool.not(M.Pool.higher_priority(a, b)), Bool.not(M.Pool.higher_priority(b, a))), priority_irrefl(a), priority_asym(a, b))

# Law 2: same_price_smaller_hash_wins
def Laws.same_price_smaller_hash_wins(a_ht, a_h, atp, abp, a_sp, a_bid, a_ack, a_st, b_ht, b_h, btp, bbp, b_sp, b_bid, b_ack, b_st, tied):
  +ceq = eq_is_cmp_eq(Nat.mul(atp, bbp), Nat.mul(btp, abp), tied)
  %Equal.sym(Cmp, Nat.cmp(Nat.mul(atp, bbp), Nat.mul(btp, abp)), EQ{}, ceq) : {M.Pool.higher_priority.cmp(_, a_h, b_h) == Nat.is_lt(a_h, b_h) : Bool}
  {==}

# What the laws say of embedded contracts' blocks is what the model says
def not_not(+a: Bool) -> {Bool.not(Bool.not(a)) == a : Bool}:
  match a:
    case False{}:
      {==}
    case True{}:
      {==}

def embedded_eq_spec(+tag: Nat) -> {M.SigTag.is_changes_hash(tag) == Laws.spec_is_embedded(tag) : Bool}:
  match tag:
    case 0n:
      {==}
    case 1n:
      {==}
    case 1n+1n+t:
      Equal.trans(Bool, Bool.not(Bool.not(M.SigTag.is_changes_hash(t))), M.SigTag.is_changes_hash(t), Laws.spec_is_embedded(t), not_not(M.SigTag.is_changes_hash(t)), embedded_eq_spec(t))

def immutable_eq_spec(+m: Maybe<&2, M.PoolBlock>) -> {M.PoolBlock.is_immutable(m) == Laws.spec_is_immutable(m) : Bool}:
  match m:
    case None{}:
      {==}
    case Some{M.PoolBlock{_, _, _, _, _, _, _, tag}}:
      Equal.cong(Bool, Bool, x => Bool.and(x, Nat.is_gt(tag, 0n)), M.SigTag.is_changes_hash(tag), Laws.spec_is_embedded(tag), embedded_eq_spec(tag))

def clears_plasma_eq_spec(+m1: Maybe<&2, M.PoolBlock>, +m2: Maybe<&2, M.PoolBlock>) -> {M.PoolBlock.clears_plasma(m1, m2) == Laws.spec_clears_plasma(m1, m2) : Bool}:
  match m1 m2:
    case None{} _:
      {==}
    case Some{M.PoolBlock{_, _, _, _, _, _, _, _}} None{}:
      {==}
    case Some{M.PoolBlock{_, _, tp1, bp1, _, _, _, tag1}} Some{M.PoolBlock{_, _, tp2, bp2, _, _, _, tag2}}:
      Equal.cong(Bool, Bool, x => Bool.and(Bool.and(x, Nat.is_eq(tag1, tag2)), Bool.and(Bool.or(Nat.is_gt(tp2, 0n), Nat.is_gt(bp2, 0n)), Bool.and(Nat.is_eq(tp1, 0n), Nat.is_eq(bp1, 0n)))), M.SigTag.is_changes_hash(tag2), Laws.spec_is_embedded(tag2), embedded_eq_spec(tag2))

def same_hashed_eq_spec(+xs: +List<M.PoolBlock>, +ys: +List<M.PoolBlock>) -> {M.Blocks.same_hashed(xs, ys) == Laws.spec_same_hashed(xs, ys) : Bool}:
  match xs ys:
    case Nil{} Nil{}:
      {==}
    case Nil{} Con{_, _}:
      {==}
    case Con{M.PoolBlock{_, _, _, _, _, _, _, _}, _} Nil{}:
      {==}
    case Con{M.PoolBlock{h1, hs1, tp1, bp1, sp1, bid1, ack1, tag1}, t1} Con{M.PoolBlock{h2, hs2, tp2, bp2, sp2, bid2, ack2, tag2}, t2}:
      Equal.cong(Bool, Bool, x => Bool.and(M.PoolBlock.same_hashed(M.PoolBlock{h1, hs1, tp1, bp1, sp1, bid1, ack1, tag1}, M.PoolBlock{h2, hs2, tp2, bp2, sp2, bid2, ack2, tag2}), x), M.Blocks.same_hashed(t1, t2), Laws.spec_same_hashed(t1, t2), same_hashed_eq_spec(t1, t2))

def corrects_plasma_eq_spec(+dup: M.PoolBatch, +b: M.PoolBatch) -> {M.Batch.corrects_plasma(dup, b) == Laws.spec_corrects_plasma(dup, b) : Bool}:
  +e1 = Equal.cong(Bool, Bool, x => Bool.and(Bool.and(M.Batch.same_id(dup, b), x), M.PoolBlock.clears_plasma(M.Batch.head(dup), M.Batch.head(b))), M.Blocks.same_hashed(M.Batch.blocks_of(dup), M.Batch.blocks_of(b)), Laws.spec_same_hashed(M.Batch.blocks_of(dup), M.Batch.blocks_of(b)), same_hashed_eq_spec(M.Batch.blocks_of(dup), M.Batch.blocks_of(b)))
  +e2 = Equal.cong(Bool, Bool, x => Bool.and(Bool.and(M.Batch.same_id(dup, b), Laws.spec_same_hashed(M.Batch.blocks_of(dup), M.Batch.blocks_of(b))), x), M.PoolBlock.clears_plasma(M.Batch.head(dup), M.Batch.head(b)), Laws.spec_clears_plasma(M.Batch.head(dup), M.Batch.head(b)), clears_plasma_eq_spec(M.Batch.head(dup), M.Batch.head(b)))
  Equal.trans(Bool, M.Batch.corrects_plasma(dup, b), Bool.and(Bool.and(M.Batch.same_id(dup, b), Laws.spec_same_hashed(M.Batch.blocks_of(dup), M.Batch.blocks_of(b))), M.PoolBlock.clears_plasma(M.Batch.head(dup), M.Batch.head(b))), Laws.spec_corrects_plasma(dup, b), e1, e2)

# Law 3: replacement_drops_competitor_and_descendants
def split_at_skip_gt(+above: +List<M.PoolBatch>, +b1: M.PoolBatch, +kept: +List<M.PoolBatch>, +ph: Nat, +above_gt: {Laws.batches_all_prev_gt(above, ph) == True{} : Bool}, +b1_prev: {M.Batch.prev_h(b1) == ph : Nat}) -> {M.Batches.split_at(Laws.list_append_batches(above, Con{b1, kept}), ph) == M.SplitFound{above, b1, kept} : M.SplitRes}:
  match above:
    case Nil{}:
      +eq_t = Equal.trans(Bool, Nat.is_eq(M.Batch.prev_h(b1), ph), Nat.is_eq(ph, ph), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, ph), M.Batch.prev_h(b1), ph, b1_prev), N.is_eq_same(ph))
      %Equal.sym(Bool, Nat.is_eq(M.Batch.prev_h(b1), ph), True{}, eq_t) : {Bool.pick(M.SplitRes, _, M.SplitFound{Nil{}, b1, kept}, M.Batches.split_cons(b1, M.Batches.split_at(kept, ph))) == M.SplitFound{Nil{}, b1, kept} : M.SplitRes}
      {==}
    case Con{a, t}:
      +gt_a = and_true_l(Nat.is_gt(M.Batch.prev_h(a), ph), Laws.batches_all_prev_gt(t, ph), above_gt)
      +gt_t = and_true_r(Nat.is_gt(M.Batch.prev_h(a), ph), Laws.batches_all_prev_gt(t, ph), above_gt)
      +eq_f = gt_to_eq_false(M.Batch.prev_h(a), ph, gt_a)
      +ih = split_at_skip_gt(t, b1, kept, ph, gt_t, b1_prev)
      %Equal.sym(Bool, Nat.is_eq(M.Batch.prev_h(a), ph), False{}, eq_f) : {Bool.pick(M.SplitRes, _, M.SplitFound{Nil{}, a, Laws.list_append_batches(t, Con{b1, kept})}, M.Batches.split_cons(a, M.Batches.split_at(Laws.list_append_batches(t, Con{b1, kept}), ph))) == M.SplitFound{Con{a, t}, b1, kept} : M.SplitRes}
      Equal.cong(M.SplitRes, M.SplitRes, r => M.Batches.split_cons(a, r), M.Batches.split_at(Laws.list_append_batches(t, Con{b1, kept}), ph), M.SplitFound{t, b1, kept}, ih)

def law3_pick(+immutable: Bool, +replaced: M.PoolStepOut, +refused: M.PoolStepOut) -> {Bool.pick(M.PoolStepOut, Bool.and(Bool.not(immutable), True{}), replaced, refused) == Bool.pick(M.PoolStepOut, immutable, refused, replaced) : M.PoolStepOut}:
  match immutable:
    case False{}:
      {==}
    case True{}:
      {==}

def Laws.replacement_drops_competitor_and_descendants(sh, sb, above, b1, b2, kept, wf2, same_prev, above_gt, not_old, not_ff, diff_id, not_dup, beats, fits):
  +bs = Laws.list_append_batches(above, Con{b1, kept})
  +orig = mk_pool(sh, sb, bs)
  +sp_eq = split_at_skip_gt(above, b1, kept, M.Batch.prev_h(b2), above_gt, same_prev)
  %Equal.sym(Bool, M.Batch.well_formed(b2), True{}, wf2) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.insert_valid(orig, sh, sb, bs, b2, False{}), M.PoolRefused{orig}) == Bool.pick(M.PoolStepOut, Laws.spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %Equal.sym(Bool, Nat.is_lt(M.Batch.prev_h(b2), sh), False{}, not_old) : {Bool.pick(M.PoolStepOut, _, M.PoolRefused{orig}, Bool.pick(M.PoolStepOut, Nat.is_eq(M.Batch.prev_h(b2), M.Batches.frontier_h(bs, sh)), M.AcctPool.try_push(orig, sh, sb, bs, b2), M.AcctPool.insert_replace(orig, sh, sb, bs, b2, False{}, M.Batches.split_at(bs, M.Batch.prev_h(b2))))) == Bool.pick(M.PoolStepOut, Laws.spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %Equal.sym(Bool, Nat.is_eq(M.Batch.prev_h(b2), M.Batches.frontier_h(bs, sh)), False{}, not_ff) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.try_push(orig, sh, sb, bs, b2), M.AcctPool.insert_replace(orig, sh, sb, bs, b2, False{}, M.Batches.split_at(bs, M.Batch.prev_h(b2)))) == Bool.pick(M.PoolStepOut, Laws.spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %Equal.sym(Bool, M.AcctPool.is_pending_dup_noop(bs, b2, False{}), False{}, not_dup) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.insert_repeat(orig, sh, sb, b2, False{}, M.Batches.split_at(bs, M.Batch.prev_h(b2))), M.AcctPool.insert_replace.split(orig, sh, sb, bs, b2, False{}, M.Batches.split_at(bs, M.Batch.prev_h(b2)))) == Bool.pick(M.PoolStepOut, Laws.spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %Equal.sym(M.SplitRes, M.Batches.split_at(bs, M.Batch.prev_h(b2)), M.SplitFound{above, b1, kept}, sp_eq) : {M.AcctPool.insert_replace.split(orig, sh, sb, bs, b2, False{}, _) == Bool.pick(M.PoolStepOut, Laws.spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %Equal.sym(Bool, M.Batch.same_id(b2, b1), False{}, diff_id) : {Bool.pick(M.PoolStepOut, _, Bool.pick(M.PoolStepOut, Bool.or(Bool.not(False{}), M.Batch.same_bytes(b2, b1)), M.AcctPool.insert_repeat(orig, sh, sb, b2, False{}, M.SplitFound{above, b1, kept}), M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b2)), Bool.pick(M.PoolStepOut, Bool.and(Bool.not(M.Batch.is_immutable(b1)), M.Pool.priority_ok(b2, b1, False{})), M.AcctPool.try_push(orig, sh, sb, kept, b2), M.PoolRefused{orig})) == Bool.pick(M.PoolStepOut, Laws.spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %Equal.sym(Bool, M.Pool.priority_ok(b2, b1, False{}), True{}, beats) : {Bool.pick(M.PoolStepOut, Bool.and(Bool.not(M.Batch.is_immutable(b1)), _), M.AcctPool.try_push(orig, sh, sb, kept, b2), M.PoolRefused{orig}) == Bool.pick(M.PoolStepOut, Laws.spec_is_immutable(M.Batch.head(b1)), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %immutable_eq_spec(M.Batch.head(b1)) : {Bool.pick(M.PoolStepOut, Bool.and(Bool.not(M.Batch.is_immutable(b1)), True{}), M.AcctPool.try_push(orig, sh, sb, kept, b2), M.PoolRefused{orig}) == Bool.pick(M.PoolStepOut, _, M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  %Equal.sym(Bool, Nat.is_le(Nat.add(M.Batch.spend(b2), M.Batches.spend(kept)), sb), True{}, fits) : {Bool.pick(M.PoolStepOut, Bool.and(Bool.not(M.Batch.is_immutable(b1)), True{}), Bool.pick(M.PoolStepOut, _, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}, M.PoolRefused{orig}), M.PoolRefused{orig}) == Bool.pick(M.PoolStepOut, M.Batch.is_immutable(b1), M.PoolRefused{orig}, M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}) : M.PoolStepOut}
  law3_pick(M.Batch.is_immutable(b1), M.PoolOk{M.AcctPool{sh, sb, Con{b2, kept}}}, M.PoolRefused{orig})

# Law 4: replacement_equal_or_larger_hash_rejected
def law4_pick_wf(+wf: Bool, +too_old: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +above: +List<M.PoolBatch>, +b1: M.PoolBatch, +cand: M.PoolBatch, +kept: +List<M.PoolBatch>, +ph: Nat, +cand_prev: {M.Batch.prev_h(cand) == ph : Nat}, +not_ff: {Nat.is_eq(ph, M.Batches.frontier_h(bs, sh)) == False{} : Bool}, +sp_eq: {M.Batches.split_at(bs, ph) == M.SplitFound{above, b1, kept} : M.SplitRes}, +diff_id: {M.Batch.same_id(cand, b1) == False{} : Bool}, +not_dup: {M.AcctPool.is_pending_dup_noop(bs, cand, False{}) == False{} : Bool}, +prio_f: {M.Pool.priority_ok(cand, b1, False{}) == False{} : Bool}) -> {Bool.pick(M.PoolStepOut, wf, Bool.pick(M.PoolStepOut, too_old, M.PoolRefused{orig}, Bool.pick(M.PoolStepOut, Nat.is_eq(M.Batch.prev_h(cand), M.Batches.frontier_h(bs, sh)), M.AcctPool.try_push(orig, sh, sb, bs, cand), M.AcctPool.insert_replace(orig, sh, sb, bs, cand, False{}, M.Batches.split_at(bs, M.Batch.prev_h(cand))))), M.PoolRefused{orig}) == M.PoolRefused{orig} : M.PoolStepOut}:
  match wf too_old:
    case False{} _:
      {==}
    case True{} True{}:
      {==}
    case True{} False{}:
      %Equal.sym(Nat, M.Batch.prev_h(cand), ph, cand_prev) : {Bool.pick(M.PoolStepOut, Nat.is_eq(_, M.Batches.frontier_h(bs, sh)), M.AcctPool.try_push(orig, sh, sb, bs, cand), M.AcctPool.insert_replace(orig, sh, sb, bs, cand, False{}, M.Batches.split_at(bs, _))) == M.PoolRefused{orig} : M.PoolStepOut}
      %Equal.sym(Bool, Nat.is_eq(ph, M.Batches.frontier_h(bs, sh)), False{}, not_ff) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.try_push(orig, sh, sb, bs, cand), M.AcctPool.insert_replace(orig, sh, sb, bs, cand, False{}, M.Batches.split_at(bs, ph))) == M.PoolRefused{orig} : M.PoolStepOut}
      %Equal.sym(Bool, M.AcctPool.is_pending_dup_noop(bs, cand, False{}), False{}, not_dup) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.insert_repeat(orig, sh, sb, cand, False{}, M.Batches.split_at(bs, ph)), M.AcctPool.insert_replace.split(orig, sh, sb, bs, cand, False{}, M.Batches.split_at(bs, ph))) == M.PoolRefused{orig} : M.PoolStepOut}
      %Equal.sym(M.SplitRes, M.Batches.split_at(bs, ph), M.SplitFound{above, b1, kept}, sp_eq) : {M.AcctPool.insert_replace.split(orig, sh, sb, bs, cand, False{}, _) == M.PoolRefused{orig} : M.PoolStepOut}
      %Equal.sym(Bool, M.Batch.same_id(cand, b1), False{}, diff_id) : {Bool.pick(M.PoolStepOut, _, Bool.pick(M.PoolStepOut, Bool.or(Bool.not(False{}), M.Batch.same_bytes(cand, b1)), M.AcctPool.insert_repeat(orig, sh, sb, cand, False{}, M.SplitFound{above, b1, kept}), M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, cand)), Bool.pick(M.PoolStepOut, Bool.and(Bool.not(M.Batch.is_immutable(b1)), M.Pool.priority_ok(cand, b1, False{})), M.AcctPool.try_push(orig, sh, sb, kept, cand), M.PoolRefused{orig})) == M.PoolRefused{orig} : M.PoolStepOut}
      %Equal.sym(Bool, M.Pool.priority_ok(cand, b1, False{}), False{}, prio_f) : {Bool.pick(M.PoolStepOut, Bool.and(Bool.not(M.Batch.is_immutable(b1)), _), M.AcctPool.try_push(orig, sh, sb, kept, cand), M.PoolRefused{orig}) == M.PoolRefused{orig} : M.PoolStepOut}
      %Equal.sym(Bool, Bool.and(Bool.not(M.Batch.is_immutable(b1)), False{}), False{}, and_false_r(Bool.not(M.Batch.is_immutable(b1)))) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.try_push(orig, sh, sb, kept, cand), M.PoolRefused{orig}) == M.PoolRefused{orig} : M.PoolStepOut}
      {==}

def Laws.replacement_equal_or_larger_hash_rejected(sh, sb, above, kept, bid1, ph, ht1, h1, tp1, bp1, sp1, ack1, st1, d1, cand, ht2, h2, tp2, bp2, sp2, bid2, ack2, st2, cand_prev, cand_head, above_gt, not_ff, diff_id, not_dup, tied, ge_hash):
  +b1 = mk_batch(bid1, ph, Con{M.PoolBlock{ht1, h1, tp1, bp1, sp1, bid1, ack1, st1}, d1})
  +bs = Laws.list_append_batches(above, Con{b1, kept})
  +orig = mk_pool(sh, sb, bs)
  +sp_eq = split_at_skip_gt(above, b1, kept, ph, above_gt, {==})
  +ceq = eq_is_cmp_eq(Nat.mul(tp2, bp1), Nat.mul(tp1, bp2), tied)
  +lt_f = ge_to_lt_false(h2, h1, ge_hash)
  +hp_f = Equal.trans(Bool, M.Pool.higher_priority.cmp(Nat.cmp(Nat.mul(tp2, bp1), Nat.mul(tp1, bp2)), h2, h1), Nat.is_lt(h2, h1), False{}, Equal.cong(Cmp, Bool, c => M.Pool.higher_priority.cmp(c, h2, h1), Nat.cmp(Nat.mul(tp2, bp1), Nat.mul(tp1, bp2)), EQ{}, ceq), lt_f)
  +prio_f = Equal.trans(Bool, M.Pool.priority_ok.roots(M.Batch.head(cand), M.Batch.first(b1)), M.Pool.higher_priority(M.PoolBlock{ht2, h2, tp2, bp2, sp2, bid2, ack2, st2}, M.PoolBlock{ht1, h1, tp1, bp1, sp1, bid1, ack1, st1}), False{}, Equal.cong(Maybe<&2, M.PoolBlock>, Bool, m => M.Pool.priority_ok.roots(m, M.Batch.first(b1)), M.Batch.head(cand), Some{M.PoolBlock{ht2, h2, tp2, bp2, sp2, bid2, ack2, st2}}, cand_head), hp_f)
  law4_pick_wf(M.Batch.well_formed(cand), Nat.is_lt(M.Batch.prev_h(cand), sh), orig, sh, sb, bs, above, b1, cand, kept, ph, cand_prev, not_ff, sp_eq, diff_id, not_dup, prio_f)

# Law 5: pool_spend_never_exceeds_stable_balance
def try_push_spend_go(+fits: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +ef: {Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb) == fits : Bool}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, Con{b, kept}}}, M.PoolRefused{orig}))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, Con{b, kept}}}, M.PoolRefused{orig})))) == True{} : Bool}:
  match fits:
    case True{}:
      ef
    case False{}:
      orig_ok

def try_push_spend(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(M.AcctPool.try_push(orig, sh, sb, kept, b))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(M.AcctPool.try_push(orig, sh, sb, kept, b)))) == True{} : Bool}:
  try_push_spend_go(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb), orig, sh, sb, kept, b, {==}, orig_ok)

def readd_kept_spend_pick(+ok: Bool, +later: M.PoolBatch, +t: +List<M.PoolBatch>, +sh: Nat, +sb: Nat, +cur_bs: +List<M.PoolBatch>, +eok: {Bool.and(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb))) == ok : Bool}, +cur_le: {Nat.is_le(M.Batches.spend(cur_bs), sb) == True{} : Bool}, ih: {Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb) == True{} : Bool} -> {Nat.is_le(M.Batches.spend(M.Batches.readd_kept(t, sh, sb, Con{later, cur_bs})), sb) == True{} : Bool}) -> {Nat.is_le(M.Batches.spend(Bool.pick(+List<M.PoolBatch>, ok, M.Batches.readd_kept(t, sh, sb, Con{later, cur_bs}), cur_bs)), sb) == True{} : Bool}:
  match ok:
    case False{}:
      cur_le
    case True{}:
      +r1 = and_true_r(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb)), eok)
      +fits = and_true_r(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb), r1)
      ih(fits)

def readd_kept_spend(+asc: +List<M.PoolBatch>, +sh: Nat, +sb: Nat, +cur_bs: +List<M.PoolBatch>, +cur_le: {Nat.is_le(M.Batches.spend(cur_bs), sb) == True{} : Bool}) -> {Nat.is_le(M.Batches.spend(M.Batches.readd_kept(asc, sh, sb, cur_bs)), sb) == True{} : Bool}:
  match asc:
    case Nil{}:
      cur_le
    case Con{later, t}:
      readd_kept_spend_pick(Bool.and(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb))), later, t, sh, sb, cur_bs, {==}, cur_le, fits => readd_kept_spend(t, sh, sb, Con{later, cur_bs}, fits))

def try_replace_keep_spend_go(+fits: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +ef: {Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb) == fits : Bool}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, M.Batches.readd_kept(M.Batches.rev(above, Nil{}), sh, sb, Con{b, kept})}}, M.PoolRefused{orig}))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, M.Batches.readd_kept(M.Batches.rev(above, Nil{}), sh, sb, Con{b, kept})}}, M.PoolRefused{orig})))) == True{} : Bool}:
  match fits:
    case True{}:
      readd_kept_spend(M.Batches.rev(above, Nil{}), sh, sb, Con{b, kept}, ef)
    case False{}:
      orig_ok

def try_replace_keep_spend(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)))) == True{} : Bool}:
  try_replace_keep_spend_go(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb), orig, sh, sb, above, kept, b, {==}, orig_ok)

# A corrected contract receive spends what the copy it replaces spends.
def same_hashed_spend(+xs: +List<M.PoolBlock>, +ys: +List<M.PoolBlock>, +e: {M.Blocks.same_hashed(xs, ys) == True{} : Bool}) -> {M.Blocks.spend(xs) == M.Blocks.spend(ys) : Nat}:
  match xs ys:
    case Nil{} Nil{}:
      {==}
    case Nil{} Con{M.PoolBlock{_, _, _, _, sp2, _, _, _}, t2}:
      Empty.absurd({0n == Nat.add(sp2, M.Blocks.spend(t2)) : Nat}, N.false_is_not_true(e))
    case Con{M.PoolBlock{_, _, _, _, sp1, _, _, _}, t1} Nil{}:
      Empty.absurd({Nat.add(sp1, M.Blocks.spend(t1)) == 0n : Nat}, N.false_is_not_true(e))
    case Con{M.PoolBlock{h1, hs1, _, _, sp1, _, ack1, _}, t1} Con{M.PoolBlock{h2, hs2, _, _, sp2, _, ack2, _}, t2}:
      +heads = and_true_l(Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(sp1, sp2), Nat.is_eq(ack1, ack2)))), M.Blocks.same_hashed(t1, t2), e)
      +tails = and_true_r(Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(sp1, sp2), Nat.is_eq(ack1, ack2)))), M.Blocks.same_hashed(t1, t2), e)
      +after_h = and_true_r(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(sp1, sp2), Nat.is_eq(ack1, ack2))), heads)
      +after_hs = and_true_r(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(sp1, sp2), Nat.is_eq(ack1, ack2)), after_h)
      +sp_eq = N.is_eq_sound(sp1, sp2, and_true_l(Nat.is_eq(sp1, sp2), Nat.is_eq(ack1, ack2), after_hs))
      Equal.trans(Nat, Nat.add(sp1, M.Blocks.spend(t1)), Nat.add(sp2, M.Blocks.spend(t1)), Nat.add(sp2, M.Blocks.spend(t2)), Equal.cong(Nat, Nat, x => Nat.add(x, M.Blocks.spend(t1)), sp1, sp2, sp_eq), Equal.cong(Nat, Nat, x => Nat.add(sp2, x), M.Blocks.spend(t1), M.Blocks.spend(t2), same_hashed_spend(t1, t2, tails)))

def corrects_plasma_same_id(+b: M.PoolBatch, +comp: M.PoolBatch, +e: {M.Batch.corrects_plasma(b, comp) == True{} : Bool}) -> {M.Batch.same_id(b, comp) == True{} : Bool}:
  +same = and_true_l(Bool.and(M.Batch.same_id(b, comp), M.Blocks.same_hashed(M.Batch.blocks_of(b), M.Batch.blocks_of(comp))), M.PoolBlock.clears_plasma(M.Batch.head(b), M.Batch.head(comp)), e)
  and_true_l(M.Batch.same_id(b, comp), M.Blocks.same_hashed(M.Batch.blocks_of(b), M.Batch.blocks_of(comp)), same)

def corrects_plasma_spend(+b: M.PoolBatch, +comp: M.PoolBatch, +e: {M.Batch.corrects_plasma(b, comp) == True{} : Bool}) -> {M.Batch.spend(b) == M.Batch.spend(comp) : Nat}:
  +same = and_true_l(Bool.and(M.Batch.same_id(b, comp), M.Blocks.same_hashed(M.Batch.blocks_of(b), M.Batch.blocks_of(comp))), M.PoolBlock.clears_plasma(M.Batch.head(b), M.Batch.head(comp)), e)
  same_hashed_spend(M.Batch.blocks_of(b), M.Batch.blocks_of(comp), and_true_r(M.Batch.same_id(b, comp), M.Blocks.same_hashed(M.Batch.blocks_of(b), M.Batch.blocks_of(comp)), same))

def append_spend(+xs: +List<M.PoolBatch>, +ys: +List<M.PoolBatch>) -> {M.Batches.spend(M.Batches.append(xs, ys)) == Nat.add(M.Batches.spend(xs), M.Batches.spend(ys)) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +h1 = Equal.cong(Nat, Nat, r => Nat.add(M.Batch.spend(h), r), M.Batches.spend(M.Batches.append(t, ys)), Nat.add(M.Batches.spend(t), M.Batches.spend(ys)), append_spend(t, ys))
      Equal.trans(Nat, Nat.add(M.Batch.spend(h), M.Batches.spend(M.Batches.append(t, ys))), Nat.add(M.Batch.spend(h), Nat.add(M.Batches.spend(t), M.Batches.spend(ys))), Nat.add(Nat.add(M.Batch.spend(h), M.Batches.spend(t)), M.Batches.spend(ys)), h1, Equal.sym(Nat, Nat.add(Nat.add(M.Batch.spend(h), M.Batches.spend(t)), M.Batches.spend(ys)), Nat.add(M.Batch.spend(h), Nat.add(M.Batches.spend(t), M.Batches.spend(ys))), N.add_assoc(M.Batch.spend(h), M.Batches.spend(t), M.Batches.spend(ys))))

# What the parts of a split pool spend, and `total` if there was nothing to split.
def split_spend(+sp: M.SplitRes, +total: Nat) -> Nat:
  match sp:
    case M.SplitMiss{}:
      total
    case M.SplitFound{above, comp, kept}:
      Nat.add(M.Batches.spend(above), Nat.add(M.Batch.spend(comp), M.Batches.spend(kept)))

def split_cons_spend(+b: M.PoolBatch, +r: M.SplitRes, +total: Nat, +e: {split_spend(r, total) == total : Nat}) -> {split_spend(M.Batches.split_cons(b, r), Nat.add(M.Batch.spend(b), total)) == Nat.add(M.Batch.spend(b), total) : Nat}:
  match r:
    case M.SplitMiss{}:
      {==}
    case M.SplitFound{above, comp, kept}:
      +below = Nat.add(M.Batch.spend(comp), M.Batches.spend(kept))
      Equal.trans(Nat, Nat.add(Nat.add(M.Batch.spend(b), M.Batches.spend(above)), below), Nat.add(M.Batch.spend(b), Nat.add(M.Batches.spend(above), below)), Nat.add(M.Batch.spend(b), total), N.add_assoc(M.Batch.spend(b), M.Batches.spend(above), below), Equal.cong(Nat, Nat, x => Nat.add(M.Batch.spend(b), x), Nat.add(M.Batches.spend(above), below), total, e))

def split_at_spend_pick(+eq: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +target_h: Nat, +ih: {split_spend(M.Batches.split_at(t, target_h), M.Batches.spend(t)) == M.Batches.spend(t) : Nat}) -> {split_spend(Bool.pick(M.SplitRes, eq, M.SplitFound{Nil{}, b, t}, M.Batches.split_cons(b, M.Batches.split_at(t, target_h))), M.Batches.spend(Con{b, t})) == M.Batches.spend(Con{b, t}) : Nat}:
  match eq:
    case True{}:
      {==}
    case False{}:
      split_cons_spend(b, M.Batches.split_at(t, target_h), M.Batches.spend(t), ih)

def split_at_spend(+bs: +List<M.PoolBatch>, +target_h: Nat) -> {split_spend(M.Batches.split_at(bs, target_h), M.Batches.spend(bs)) == M.Batches.spend(bs) : Nat}:
  match bs:
    case Nil{}:
      {==}
    case Con{b, t}:
      split_at_spend_pick(Nat.is_eq(M.Batch.prev_h(b), target_h), b, t, target_h, split_at_spend(t, target_h))

def insert_repeat_spend_pick(+corrects: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +comp: M.PoolBatch, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +ec: {M.Batch.corrects_plasma(b, comp) == corrects : Bool}, +orig_sb: {M.AcctPool.stable_bal_of(orig) == sb : Nat}, +parts: {split_spend(M.SplitFound{above, comp, kept}, M.AcctPool.pending_spend(orig)) == M.AcctPool.pending_spend(orig) : Nat}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, corrects, M.PoolOk{M.AcctPool{sh, sb, M.Batches.append(above, Con{b, kept})}}, M.PoolRefused{orig}))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, corrects, M.PoolOk{M.AcctPool{sh, sb, M.Batches.append(above, Con{b, kept})}}, M.PoolRefused{orig})))) == True{} : Bool}:
  match corrects:
    case False{}:
      orig_ok
    case True{}:
      +e1 = append_spend(above, Con{b, kept})
      +e2 = Equal.cong(Nat, Nat, x => Nat.add(M.Batches.spend(above), Nat.add(x, M.Batches.spend(kept))), M.Batch.spend(b), M.Batch.spend(comp), corrects_plasma_spend(b, comp, ec))
      +e3 = Equal.trans(Nat, M.Batches.spend(M.Batches.append(above, Con{b, kept})), Nat.add(M.Batches.spend(above), Nat.add(M.Batch.spend(b), M.Batches.spend(kept))), Nat.add(M.Batches.spend(above), Nat.add(M.Batch.spend(comp), M.Batches.spend(kept))), e1, e2)
      +e4 = Equal.trans(Nat, M.Batches.spend(M.Batches.append(above, Con{b, kept})), Nat.add(M.Batches.spend(above), Nat.add(M.Batch.spend(comp), M.Batches.spend(kept))), M.AcctPool.pending_spend(orig), e3, parts)
      %Equal.sym(Nat, M.Batches.spend(M.Batches.append(above, Con{b, kept})), M.AcctPool.pending_spend(orig), e4) : {Nat.is_le(_, sb) == True{} : Bool}
      %orig_sb : {Nat.is_le(M.AcctPool.pending_spend(orig), _) == True{} : Bool}
      orig_ok

def insert_repeat_spend(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +orig_sb: {M.AcctPool.stable_bal_of(orig) == sb : Nat}, +parts: {split_spend(sp, M.AcctPool.pending_spend(orig)) == M.AcctPool.pending_spend(orig) : Nat}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp)))) == True{} : Bool}:
  match force sp:
    case True{} _:
      orig_ok
    case False{} M.SplitMiss{}:
      orig_ok
    case False{} M.SplitFound{above, comp, kept}:
      insert_repeat_spend_pick(M.Batch.corrects_plasma(b, comp), orig, sh, sb, above, comp, kept, b, {==}, orig_sb, parts, orig_ok)

def insert_replace_spend_pick(+same_id: Bool, +noop: Bool, +prio: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +comp: M.PoolBatch, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +orig_sb: {M.AcctPool.stable_bal_of(orig) == sb : Nat}, +parts: {split_spend(M.SplitFound{above, comp, kept}, M.AcctPool.pending_spend(orig)) == M.AcctPool.pending_spend(orig) : Nat}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, same_id, Bool.pick(M.PoolStepOut, noop, M.AcctPool.insert_repeat(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}), M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)), Bool.pick(M.PoolStepOut, prio, M.AcctPool.try_push(orig, sh, sb, kept, b), M.PoolRefused{orig})))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, same_id, Bool.pick(M.PoolStepOut, noop, M.AcctPool.insert_repeat(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}), M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)), Bool.pick(M.PoolStepOut, prio, M.AcctPool.try_push(orig, sh, sb, kept, b), M.PoolRefused{orig}))))) == True{} : Bool}:
  match same_id noop prio:
    case True{} True{} _:
      insert_repeat_spend(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}, orig_sb, parts, orig_ok)
    case True{} False{} _:
      try_replace_keep_spend(orig, sh, sb, above, kept, b, orig_ok)
    case False{} _ True{}:
      try_push_spend(orig, sh, sb, kept, b, orig_ok)
    case False{} _ False{}:
      orig_ok

def insert_replace_spend_split(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +orig_sb: {M.AcctPool.stable_bal_of(orig) == sb : Nat}, +parts: {split_spend(sp, M.AcctPool.pending_spend(orig)) == M.AcctPool.pending_spend(orig) : Nat}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp)))) == True{} : Bool}:
  match sp:
    case M.SplitMiss{}:
      orig_ok
    case M.SplitFound{above, comp, kept}:
      insert_replace_spend_pick(M.Batch.same_id(b, comp), Bool.or(Bool.not(force), M.Batch.same_bytes(b, comp)), Bool.and(Bool.or(force, Bool.not(M.Batch.is_immutable(comp))), M.Pool.priority_ok(b, comp, force)), orig, sh, sb, above, comp, kept, b, force, orig_sb, parts, orig_ok)

def insert_replace_spend_dup(+dup: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +orig_sb: {M.AcctPool.stable_bal_of(orig) == sb : Nat}, +parts: {split_spend(sp, M.AcctPool.pending_spend(orig)) == M.AcctPool.pending_spend(orig) : Nat}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, dup, M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp), M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp)))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, dup, M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp), M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp))))) == True{} : Bool}:
  match dup:
    case True{}:
      insert_repeat_spend(orig, sh, sb, b, force, sp, orig_sb, parts, orig_ok)
    case False{}:
      insert_replace_spend_split(orig, sh, sb, bs, b, force, sp, orig_sb, parts, orig_ok)

def insert_replace_spend(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +orig_sb: {M.AcctPool.stable_bal_of(orig) == sb : Nat}, +parts: {split_spend(sp, M.AcctPool.pending_spend(orig)) == M.AcctPool.pending_spend(orig) : Nat}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(orig), M.AcctPool.stable_bal_of(orig)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(M.AcctPool.insert_replace(orig, sh, sb, bs, b, force, sp))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(M.AcctPool.insert_replace(orig, sh, sb, bs, b, force, sp)))) == True{} : Bool}:
  insert_replace_spend_dup(M.AcctPool.is_pending_dup_noop(bs, b, force), orig, sh, sb, bs, b, force, sp, orig_sb, parts, orig_ok)

def insert_valid_spend_pick(+too_old: Bool, +is_ff: Bool, +ap: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +orig_sb: {M.AcctPool.stable_bal_of(ap) == sb : Nat}, +parts: {split_spend(M.Batches.split_at(bs, M.Batch.prev_h(b)), M.AcctPool.pending_spend(ap)) == M.AcctPool.pending_spend(ap) : Nat}, +orig_ok: {Nat.is_le(M.AcctPool.pending_spend(ap), M.AcctPool.stable_bal_of(ap)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, too_old, M.PoolRefused{ap}, Bool.pick(M.PoolStepOut, is_ff, M.AcctPool.try_push(ap, sh, sb, bs, b), M.AcctPool.insert_replace(ap, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b))))))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, too_old, M.PoolRefused{ap}, Bool.pick(M.PoolStepOut, is_ff, M.AcctPool.try_push(ap, sh, sb, bs, b), M.AcctPool.insert_replace(ap, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b)))))))) == True{} : Bool}:
  match too_old is_ff:
    case True{} _:
      orig_ok
    case False{} True{}:
      try_push_spend(ap, sh, sb, bs, b, orig_ok)
    case False{} False{}:
      insert_replace_spend(ap, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b)), orig_sb, parts, orig_ok)

def insert_spend_pick(+wf: Bool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +orig_ok: {Nat.is_le(M.Batches.spend(bs), sb) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, wf, M.AcctPool.insert_valid(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force), M.PoolRefused{M.AcctPool{sh, sb, bs}}))), M.AcctPool.stable_bal_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, wf, M.AcctPool.insert_valid(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force), M.PoolRefused{M.AcctPool{sh, sb, bs}})))) == True{} : Bool}:
  match wf:
    case False{}:
      orig_ok
    case True{}:
      insert_valid_spend_pick(Nat.is_lt(M.Batch.prev_h(b), sh), Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force, {==}, split_at_spend(bs, M.Batch.prev_h(b)), orig_ok)

def take_valid_suffix_spend_pick(+keep: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +cur_h: Nat, +new_sb: Nat, +mom_fh: Nat, +acc: +List<M.PoolBatch>, +acc_spend: Nat, +ek: {Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)))) == keep : Bool}, +acc_le: {Nat.is_le(M.Batches.spend(acc), new_sb) == True{} : Bool}, ih: {Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb) == True{} : Bool} -> {Nat.is_le(M.Batches.spend(M.Batches.take_valid_suffix(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b)))), new_sb) == True{} : Bool}) -> {Nat.is_le(M.Batches.spend(Bool.pick(+List<M.PoolBatch>, keep, M.Batches.take_valid_suffix(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b))), acc)), new_sb) == True{} : Bool}:
  match keep:
    case False{}:
      acc_le
    case True{}:
      +r1 = and_true_r(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb))), ek)
      +r2 = and_true_r(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)), r1)
      +bal_ok = and_true_r(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb), r2)
      ih(bal_ok)

def take_valid_suffix_spend(+asc: +List<M.PoolBatch>, +cur_h: Nat, +new_sb: Nat, +mom_fh: Nat, +acc: +List<M.PoolBatch>, +acc_spend: Nat, +acc_eq: {acc_spend == M.Batches.spend(acc) : Nat}, +acc_le: {Nat.is_le(M.Batches.spend(acc), new_sb) == True{} : Bool}) -> {Nat.is_le(M.Batches.spend(M.Batches.take_valid_suffix(asc, cur_h, new_sb, mom_fh, acc, acc_spend)), new_sb) == True{} : Bool}:
  match asc:
    case Nil{}:
      acc_le
    case Con{b, t}:
      +next_eq = Equal.trans(Nat, Nat.add(acc_spend, M.Batch.spend(b)), Nat.add(M.Batches.spend(acc), M.Batch.spend(b)), Nat.add(M.Batch.spend(b), M.Batches.spend(acc)), Equal.cong(Nat, Nat, x => Nat.add(x, M.Batch.spend(b)), acc_spend, M.Batches.spend(acc), acc_eq), N.add_comm(M.Batches.spend(acc), M.Batch.spend(b)))
      take_valid_suffix_spend_pick(Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)))), b, t, cur_h, new_sb, mom_fh, acc, acc_spend, {==}, acc_le, bal_ok => take_valid_suffix_spend(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b)), next_eq, Equal.trans(Bool, Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(acc)), new_sb), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, new_sb), Nat.add(M.Batch.spend(b), M.Batches.spend(acc)), Nat.add(acc_spend, M.Batch.spend(b)), Equal.sym(Nat, Nat.add(acc_spend, M.Batch.spend(b)), Nat.add(M.Batch.spend(b), M.Batches.spend(acc)), next_eq)), bal_ok)))

def apply_action_spend(+ap: M.AcctPool, +act: M.PoolAction, +ok: {Nat.is_le(M.AcctPool.pending_spend(ap), M.AcctPool.stable_bal_of(ap)) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.pending_spend(M.AcctPool.apply_action(ap, act)), M.AcctPool.stable_bal_of(M.AcctPool.apply_action(ap, act))) == True{} : Bool}:
  match ap act:
    case M.AcctPool{sh, sb, bs} M.PAInsert{b, force}:
      insert_spend_pick(M.Batch.well_formed(b), sh, sb, bs, b, force, ok)
    case M.AcctPool{sh, sb, Nil{}} M.PAPop{}:
      ok
    case M.AcctPool{sh, sb, Con{top, rest}} M.PAPop{}:
      le_of_add_le_r(M.Batch.spend(top), M.Batches.spend(rest), sb, ok)
    case M.AcctPool{sh, sb, bs} M.PARebase{nsh, nsb, mfh}:
      take_valid_suffix_spend(M.Batches.drop_confirmed(M.Batches.rev(bs, Nil{}), nsh), nsh, nsb, mfh, Nil{}, 0n, {==}, zero_le(nsb))

def Laws.pool_spend_never_exceeds_stable_balance(acts, ap, init_ok):
  match acts:
    case Nil{}:
      init_ok
    case Con{a, t}:
      Laws.pool_spend_never_exceeds_stable_balance(t, M.AcctPool.apply_action(ap, a), apply_action_spend(ap, a, init_ok))

# Law 6: insert_below_stable_height_refused
def insert_below_pick(+wf: Bool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +below: {Nat.is_lt(M.Batch.prev_h(b), sh) == True{} : Bool}) -> {Bool.pick(M.PoolStepOut, wf, M.AcctPool.insert_valid(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force), M.PoolRefused{M.AcctPool{sh, sb, bs}}) == M.PoolRefused{M.AcctPool{sh, sb, bs}} : M.PoolStepOut}:
  match wf:
    case False{}:
      {==}
    case True{}:
      %Equal.sym(Bool, Nat.is_lt(M.Batch.prev_h(b), sh), True{}, below) : {Bool.pick(M.PoolStepOut, _, M.PoolRefused{M.AcctPool{sh, sb, bs}}, Bool.pick(M.PoolStepOut, Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), M.AcctPool.try_push(M.AcctPool{sh, sb, bs}, sh, sb, bs, b), M.AcctPool.insert_replace(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b))))) == M.PoolRefused{M.AcctPool{sh, sb, bs}} : M.PoolStepOut}
      {==}

def Laws.insert_below_stable_height_refused(ap, b, force, below):
  match ap:
    case M.AcctPool{sh, sb, bs}:
      insert_below_pick(M.Batch.well_formed(b), sh, sb, bs, b, force, below)

# =============================================================================
# 2. Proofs for Laws 7-11 (Atomic Batches, force_add Keep-Later & Rebase)
# =============================================================================

# Law 7: insert_then_pop_roundtrip_atomic
def Laws.insert_then_pop_roundtrip_atomic(ap, b, force, wf_b, not_old, is_ff, fits):
  match ap:
    case M.AcctPool{sh, sb, bs}:
      +orig = mk_pool(sh, sb, bs)
      %Equal.sym(Bool, M.Batch.well_formed(b), True{}, wf_b) : {M.AcctPool.pop(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, _, M.AcctPool.insert_valid(orig, sh, sb, bs, b, force), M.PoolRefused{orig}))) == orig : M.AcctPool}
      %Equal.sym(Bool, Nat.is_lt(M.Batch.prev_h(b), sh), False{}, not_old) : {M.AcctPool.pop(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, _, M.PoolRefused{orig}, Bool.pick(M.PoolStepOut, Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), M.AcctPool.try_push(orig, sh, sb, bs, b), M.AcctPool.insert_replace(orig, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b))))))) == orig : M.AcctPool}
      %Equal.sym(Bool, Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), True{}, is_ff) : {M.AcctPool.pop(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, _, M.AcctPool.try_push(orig, sh, sb, bs, b), M.AcctPool.insert_replace(orig, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b)))))) == orig : M.AcctPool}
      %Equal.sym(Bool, Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(bs)), sb), True{}, fits) : {M.AcctPool.pop(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, _, M.PoolOk{M.AcctPool{sh, sb, Con{b, bs}}}, M.PoolRefused{orig}))) == orig : M.AcctPool}
      {==}

# Law 8: pop_removes_entire_batch_id
def Laws.pop_removes_entire_batch_id(sh, sb, top, rest, fresh_id):
  fresh_id

# Law 9: batch_atomicity_invariant_preserved
def split_wf_ok(+sp: M.SplitRes, +sh: Nat, +target_h: Nat) -> Bool:
  match sp:
    case M.SplitMiss{}:
      True{}
    case M.SplitFound{_, _, kept}:
      Bool.and(Nat.is_eq(target_h, M.Batches.frontier_h(kept, sh)), M.Batches.well_formed(kept, sh))

def split_cons_wf_ok(+b: M.PoolBatch, +r: M.SplitRes, +sh: Nat, +target_h: Nat, +ok: {split_wf_ok(r, sh, target_h) == True{} : Bool}) -> {split_wf_ok(M.Batches.split_cons(b, r), sh, target_h) == True{} : Bool}:
  match r:
    case M.SplitMiss{}:
      {==}
    case M.SplitFound{_, _, _}:
      ok

def split_at_wf_pick(+eq: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +sh: Nat, +target_h: Nat, +ee: {Nat.is_eq(M.Batch.prev_h(b), target_h) == eq : Bool}, +b_prev_fh: {Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)) == True{} : Bool}, +t_wf: {M.Batches.well_formed(t, sh) == True{} : Bool}, +ih: {split_wf_ok(M.Batches.split_at(t, target_h), sh, target_h) == True{} : Bool}) -> {split_wf_ok(Bool.pick(M.SplitRes, eq, M.SplitFound{Nil{}, b, t}, M.Batches.split_cons(b, M.Batches.split_at(t, target_h))), sh, target_h) == True{} : Bool}:
  match eq:
    case True{}:
      +p_eq_t = N.is_eq_sound(M.Batch.prev_h(b), target_h, ee)
      +t_eq_fh = Equal.trans(Bool, Nat.is_eq(target_h, M.Batches.frontier_h(t, sh)), Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, M.Batches.frontier_h(t, sh)), target_h, M.Batch.prev_h(b), Equal.sym(Nat, M.Batch.prev_h(b), target_h, p_eq_t)), b_prev_fh)
      and_intro(Nat.is_eq(target_h, M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh), t_eq_fh, t_wf)
    case False{}:
      split_cons_wf_ok(b, M.Batches.split_at(t, target_h), sh, target_h, ih)

def split_at_wf(+bs: +List<M.PoolBatch>, +sh: Nat, +target_h: Nat, +wf_bs: {M.Batches.well_formed(bs, sh) == True{} : Bool}) -> {split_wf_ok(M.Batches.split_at(bs, target_h), sh, target_h) == True{} : Bool}:
  match bs:
    case Nil{}:
      {==}
    case Con{b, t}:
      +r = and_true_r(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh)), wf_bs)
      +b_prev_fh = and_true_l(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh), r)
      +t_wf = and_true_r(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh), r)
      split_at_wf_pick(Nat.is_eq(M.Batch.prev_h(b), target_h), b, t, sh, target_h, {==}, b_prev_fh, t_wf, split_at_wf(t, sh, target_h, t_wf))

# The batches above the split are on top of the batch at the split, and `fh` is
# the height of the last block of the whole stack.
def split_above_ok(+sp: M.SplitRes, +fh: Nat) -> Bool:
  match sp:
    case M.SplitMiss{}:
      True{}
    case M.SplitFound{above, comp, _}:
      Bool.and(Nat.is_eq(fh, M.Batches.frontier_h(above, M.Batch.end_h(comp))), M.Batches.well_formed(above, M.Batch.end_h(comp)))

def split_cons_above(+b: M.PoolBatch, +r: M.SplitRes, +t_fh: Nat, +wf_b: {M.Batch.well_formed(b) == True{} : Bool}, +b_prev: {Nat.is_eq(M.Batch.prev_h(b), t_fh) == True{} : Bool}, +ok: {split_above_ok(r, t_fh) == True{} : Bool}) -> {split_above_ok(M.Batches.split_cons(b, r), M.Batch.end_h(b)) == True{} : Bool}:
  match r:
    case M.SplitMiss{}:
      {==}
    case M.SplitFound{above, comp, kept}:
      +fh = M.Batches.frontier_h(above, M.Batch.end_h(comp))
      +fh_eq = and_true_l(Nat.is_eq(t_fh, fh), M.Batches.well_formed(above, M.Batch.end_h(comp)), ok)
      +above_wf = and_true_r(Nat.is_eq(t_fh, fh), M.Batches.well_formed(above, M.Batch.end_h(comp)), ok)
      +prev_eq = Equal.trans(Bool, Nat.is_eq(M.Batch.prev_h(b), fh), Nat.is_eq(t_fh, fh), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, fh), M.Batch.prev_h(b), t_fh, N.is_eq_sound(M.Batch.prev_h(b), t_fh, b_prev)), fh_eq)
      +new_wf = and_intro(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), fh), M.Batches.well_formed(above, M.Batch.end_h(comp))), wf_b, and_intro(Nat.is_eq(M.Batch.prev_h(b), fh), M.Batches.well_formed(above, M.Batch.end_h(comp)), prev_eq, above_wf))
      and_intro(Nat.is_eq(M.Batch.end_h(b), M.Batch.end_h(b)), M.Batches.well_formed(Con{b, above}, M.Batch.end_h(comp)), N.is_eq_same(M.Batch.end_h(b)), new_wf)

def split_at_above_pick(+eq: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +sh: Nat, +target_h: Nat, +wf_b: {M.Batch.well_formed(b) == True{} : Bool}, +b_prev: {Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)) == True{} : Bool}, +ih: {split_above_ok(M.Batches.split_at(t, target_h), M.Batches.frontier_h(t, sh)) == True{} : Bool}) -> {split_above_ok(Bool.pick(M.SplitRes, eq, M.SplitFound{Nil{}, b, t}, M.Batches.split_cons(b, M.Batches.split_at(t, target_h))), M.Batch.end_h(b)) == True{} : Bool}:
  match eq:
    case True{}:
      and_intro(Nat.is_eq(M.Batch.end_h(b), M.Batch.end_h(b)), True{}, N.is_eq_same(M.Batch.end_h(b)), {==})
    case False{}:
      split_cons_above(b, M.Batches.split_at(t, target_h), M.Batches.frontier_h(t, sh), wf_b, b_prev, ih)

def split_at_above(+bs: +List<M.PoolBatch>, +sh: Nat, +target_h: Nat, +wf_bs: {M.Batches.well_formed(bs, sh) == True{} : Bool}) -> {split_above_ok(M.Batches.split_at(bs, target_h), M.Batches.frontier_h(bs, sh)) == True{} : Bool}:
  match bs:
    case Nil{}:
      {==}
    case Con{b, t}:
      +wf_b = and_true_l(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh)), wf_bs)
      +r = and_true_r(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh)), wf_bs)
      +b_prev = and_true_l(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh), r)
      +t_wf = and_true_r(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, sh)), M.Batches.well_formed(t, sh), r)
      split_at_above_pick(Nat.is_eq(M.Batch.prev_h(b), target_h), b, t, sh, target_h, wf_b, b_prev, split_at_above(t, sh, target_h, t_wf))

def append_frontier(+above: +List<M.PoolBatch>, +b: M.PoolBatch, +kept: +List<M.PoolBatch>, +sh: Nat) -> {M.Batches.frontier_h(M.Batches.append(above, Con{b, kept}), sh) == M.Batches.frontier_h(above, M.Batch.end_h(b)) : Nat}:
  match above:
    case Nil{}:
      {==}
    case Con{_, _}:
      {==}

def append_wf(+above: +List<M.PoolBatch>, +b: M.PoolBatch, +kept: +List<M.PoolBatch>, +sh: Nat, +above_wf: {M.Batches.well_formed(above, M.Batch.end_h(b)) == True{} : Bool}, +new_wf: {M.Batches.well_formed(Con{b, kept}, sh) == True{} : Bool}) -> {M.Batches.well_formed(M.Batches.append(above, Con{b, kept}), sh) == True{} : Bool}:
  match above:
    case Nil{}:
      new_wf
    case Con{a, t}:
      +fh = M.Batches.frontier_h(t, M.Batch.end_h(b))
      +wf_a = and_true_l(M.Batch.well_formed(a), Bool.and(Nat.is_eq(M.Batch.prev_h(a), fh), M.Batches.well_formed(t, M.Batch.end_h(b))), above_wf)
      +r = and_true_r(M.Batch.well_formed(a), Bool.and(Nat.is_eq(M.Batch.prev_h(a), fh), M.Batches.well_formed(t, M.Batch.end_h(b))), above_wf)
      +a_prev = and_true_l(Nat.is_eq(M.Batch.prev_h(a), fh), M.Batches.well_formed(t, M.Batch.end_h(b)), r)
      +t_wf = and_true_r(Nat.is_eq(M.Batch.prev_h(a), fh), M.Batches.well_formed(t, M.Batch.end_h(b)), r)
      +rest = M.Batches.append(t, Con{b, kept})
      +prev_eq = Equal.trans(Bool, Nat.is_eq(M.Batch.prev_h(a), M.Batches.frontier_h(rest, sh)), Nat.is_eq(M.Batch.prev_h(a), fh), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(M.Batch.prev_h(a), x), M.Batches.frontier_h(rest, sh), fh, append_frontier(t, b, kept, sh)), a_prev)
      and_intro(M.Batch.well_formed(a), Bool.and(Nat.is_eq(M.Batch.prev_h(a), M.Batches.frontier_h(rest, sh)), M.Batches.well_formed(rest, sh)), wf_a, and_intro(Nat.is_eq(M.Batch.prev_h(a), M.Batches.frontier_h(rest, sh)), M.Batches.well_formed(rest, sh), prev_eq, append_wf(t, b, kept, sh, t_wf, new_wf)))

def insert_repeat_wf_pick(+corrects: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +comp: M.PoolBatch, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +fh: Nat, +ec: {M.Batch.corrects_plasma(b, comp) == corrects : Bool}, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +new_wf: {M.Batches.well_formed(Con{b, kept}, sh) == True{} : Bool}, +sp_above: {split_above_ok(M.SplitFound{above, comp, kept}, fh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, corrects, M.PoolOk{M.AcctPool{sh, sb, M.Batches.append(above, Con{b, kept})}}, M.PoolRefused{orig}))) == True{} : Bool}:
  match corrects:
    case False{}:
      orig_wf
    case True{}:
      +end_eq = N.is_eq_sound(M.Batch.end_h(b), M.Batch.end_h(comp), and_true_l(Nat.is_eq(M.Batch.end_h(b), M.Batch.end_h(comp)), Nat.is_eq(M.Batch.head_hash(b), M.Batch.head_hash(comp)), corrects_plasma_same_id(b, comp, ec)))
      +above_comp = and_true_r(Nat.is_eq(fh, M.Batches.frontier_h(above, M.Batch.end_h(comp))), M.Batches.well_formed(above, M.Batch.end_h(comp)), sp_above)
      +above_b = Equal.trans(Bool, M.Batches.well_formed(above, M.Batch.end_h(b)), M.Batches.well_formed(above, M.Batch.end_h(comp)), True{}, Equal.cong(Nat, Bool, x => M.Batches.well_formed(above, x), M.Batch.end_h(b), M.Batch.end_h(comp), end_eq), above_comp)
      append_wf(above, b, kept, sh, above_b, new_wf)

def insert_repeat_wf(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +fh: Nat, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +wf_b: {M.Batch.well_formed(b) == True{} : Bool}, +sp_ok: {split_wf_ok(sp, sh, M.Batch.prev_h(b)) == True{} : Bool}, +sp_above: {split_above_ok(sp, fh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp))) == True{} : Bool}:
  match force sp:
    case True{} _:
      orig_wf
    case False{} M.SplitMiss{}:
      orig_wf
    case False{} M.SplitFound{above, comp, kept}:
      +new_wf = and_intro(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(kept, sh)), M.Batches.well_formed(kept, sh)), wf_b, sp_ok)
      insert_repeat_wf_pick(M.Batch.corrects_plasma(b, comp), orig, sh, sb, above, comp, kept, b, fh, {==}, orig_wf, new_wf, sp_above)

def readd_kept_wf_pick(+ok: Bool, +later: M.PoolBatch, +t: +List<M.PoolBatch>, +sh: Nat, +sb: Nat, +cur_bs: +List<M.PoolBatch>, +eok: {Bool.and(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb))) == ok : Bool}, +cur_wf: {M.Batches.well_formed(cur_bs, sh) == True{} : Bool}, ih: {M.Batches.well_formed(Con{later, cur_bs}, sh) == True{} : Bool} -> {M.Batches.well_formed(M.Batches.readd_kept(t, sh, sb, Con{later, cur_bs}), sh) == True{} : Bool}) -> {M.Batches.well_formed(Bool.pick(+List<M.PoolBatch>, ok, M.Batches.readd_kept(t, sh, sb, Con{later, cur_bs}), cur_bs), sh) == True{} : Bool}:
  match ok:
    case False{}:
      cur_wf
    case True{}:
      +wf_l = and_true_l(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb)), eok)
      +r1 = and_true_r(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb)), eok)
      +contig = and_true_l(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb), r1)
      ih(and_intro(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), M.Batches.well_formed(cur_bs, sh)), wf_l, and_intro(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), M.Batches.well_formed(cur_bs, sh), contig, cur_wf)))

def readd_kept_wf(+asc: +List<M.PoolBatch>, +sh: Nat, +sb: Nat, +cur_bs: +List<M.PoolBatch>, +cur_wf: {M.Batches.well_formed(cur_bs, sh) == True{} : Bool}) -> {M.Batches.well_formed(M.Batches.readd_kept(asc, sh, sb, cur_bs), sh) == True{} : Bool}:
  match asc:
    case Nil{}:
      cur_wf
    case Con{later, t}:
      readd_kept_wf_pick(Bool.and(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb))), later, t, sh, sb, cur_bs, {==}, cur_wf, nw => readd_kept_wf(t, sh, sb, Con{later, cur_bs}, nw))

def try_push_wf_pick(+fits: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +new_wf: {M.Batches.well_formed(Con{b, kept}, sh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, Con{b, kept}}}, M.PoolRefused{orig}))) == True{} : Bool}:
  match fits:
    case True{}:
      new_wf
    case False{}:
      orig_wf

def try_replace_keep_wf_pick(+fits: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +new_wf: {M.Batches.well_formed(Con{b, kept}, sh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, M.Batches.readd_kept(M.Batches.rev(above, Nil{}), sh, sb, Con{b, kept})}}, M.PoolRefused{orig}))) == True{} : Bool}:
  match fits:
    case True{}:
      readd_kept_wf(M.Batches.rev(above, Nil{}), sh, sb, Con{b, kept}, new_wf)
    case False{}:
      orig_wf

def insert_replace_wf_pick(+same_id: Bool, +noop: Bool, +prio: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +comp: M.PoolBatch, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +new_wf: {M.Batches.well_formed(Con{b, kept}, sh) == True{} : Bool}, +repeat_wf: {M.AcctPool.well_formed(M.PoolStepOut.pool(M.AcctPool.insert_repeat(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}))) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, same_id, Bool.pick(M.PoolStepOut, noop, M.AcctPool.insert_repeat(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}), M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)), Bool.pick(M.PoolStepOut, prio, M.AcctPool.try_push(orig, sh, sb, kept, b), M.PoolRefused{orig})))) == True{} : Bool}:
  match same_id noop prio:
    case True{} True{} _:
      repeat_wf
    case True{} False{} _:
      try_replace_keep_wf_pick(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb), orig, sh, sb, above, kept, b, orig_wf, new_wf)
    case False{} _ True{}:
      try_push_wf_pick(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb), orig, sh, sb, kept, b, orig_wf, new_wf)
    case False{} _ False{}:
      orig_wf

def insert_replace_wf_split(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +wf_b: {M.Batch.well_formed(b) == True{} : Bool}, +sp_ok: {split_wf_ok(sp, sh, M.Batch.prev_h(b)) == True{} : Bool}, +fh: Nat, +sp_above: {split_above_ok(sp, fh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp))) == True{} : Bool}:
  match sp:
    case M.SplitMiss{}:
      orig_wf
    case M.SplitFound{above, comp, kept}:
      +new_wf = and_intro(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(kept, sh)), M.Batches.well_formed(kept, sh)), wf_b, sp_ok)
      insert_replace_wf_pick(M.Batch.same_id(b, comp), Bool.or(Bool.not(force), M.Batch.same_bytes(b, comp)), Bool.and(Bool.or(force, Bool.not(M.Batch.is_immutable(comp))), M.Pool.priority_ok(b, comp, force)), orig, sh, sb, above, comp, kept, b, force, orig_wf, new_wf, insert_repeat_wf(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}, fh, orig_wf, wf_b, sp_ok, sp_above))

def insert_replace_wf_dup(+dup: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +wf_b: {M.Batch.well_formed(b) == True{} : Bool}, +sp_ok: {split_wf_ok(sp, sh, M.Batch.prev_h(b)) == True{} : Bool}, +fh: Nat, +sp_above: {split_above_ok(sp, fh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, dup, M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp), M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp)))) == True{} : Bool}:
  match dup:
    case True{}:
      insert_repeat_wf(orig, sh, sb, b, force, sp, fh, orig_wf, wf_b, sp_ok, sp_above)
    case False{}:
      insert_replace_wf_split(orig, sh, sb, bs, b, force, sp, orig_wf, wf_b, sp_ok, fh, sp_above)

def insert_replace_wf(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +orig_wf: {M.AcctPool.well_formed(orig) == True{} : Bool}, +wf_b: {M.Batch.well_formed(b) == True{} : Bool}, +sp_ok: {split_wf_ok(sp, sh, M.Batch.prev_h(b)) == True{} : Bool}, +fh: Nat, +sp_above: {split_above_ok(sp, fh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(M.AcctPool.insert_replace(orig, sh, sb, bs, b, force, sp))) == True{} : Bool}:
  insert_replace_wf_dup(M.AcctPool.is_pending_dup_noop(bs, b, force), orig, sh, sb, bs, b, force, sp, orig_wf, wf_b, sp_ok, fh, sp_above)

def insert_valid_wf_pick(+too_old: Bool, +is_ff: Bool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +eff: {Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)) == is_ff : Bool}, +bs_wf: {M.Batches.well_formed(bs, sh) == True{} : Bool}, +wf_b: {M.Batch.well_formed(b) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, too_old, M.PoolRefused{M.AcctPool{sh, sb, bs}}, Bool.pick(M.PoolStepOut, is_ff, M.AcctPool.try_push(M.AcctPool{sh, sb, bs}, sh, sb, bs, b), M.AcctPool.insert_replace(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b))))))) == True{} : Bool}:
  match too_old is_ff:
    case True{} _:
      bs_wf
    case False{} True{}:
      +new_wf = and_intro(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), M.Batches.well_formed(bs, sh)), wf_b, and_intro(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), M.Batches.well_formed(bs, sh), eff, bs_wf))
      try_push_wf_pick(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(bs)), sb), M.AcctPool{sh, sb, bs}, sh, sb, bs, b, bs_wf, new_wf)
    case False{} False{}:
      insert_replace_wf(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b)), bs_wf, wf_b, split_at_wf(bs, sh, M.Batch.prev_h(b), bs_wf), M.Batches.frontier_h(bs, sh), split_at_above(bs, sh, M.Batch.prev_h(b), bs_wf))

def insert_wf_pick(+wf: Bool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +ewf: {M.Batch.well_formed(b) == wf : Bool}, +bs_wf: {M.Batches.well_formed(bs, sh) == True{} : Bool}) -> {M.AcctPool.well_formed(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, wf, M.AcctPool.insert_valid(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force), M.PoolRefused{M.AcctPool{sh, sb, bs}}))) == True{} : Bool}:
  match wf:
    case False{}:
      bs_wf
    case True{}:
      insert_valid_wf_pick(Nat.is_lt(M.Batch.prev_h(b), sh), Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), sh, sb, bs, b, force, {==}, bs_wf, ewf)

def take_valid_suffix_wf_pick(+keep: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +cur_h: Nat, +new_sh: Nat, +new_sb: Nat, +mom_fh: Nat, +acc: +List<M.PoolBatch>, +acc_spend: Nat, +ek: {Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)))) == keep : Bool}, +cur_eq: {cur_h == M.Batches.frontier_h(acc, new_sh) : Nat}, +acc_wf: {M.Batches.well_formed(acc, new_sh) == True{} : Bool}, ih: {M.Batches.well_formed(Con{b, acc}, new_sh) == True{} : Bool} -> {M.Batches.well_formed(M.Batches.take_valid_suffix(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b))), new_sh) == True{} : Bool}) -> {M.Batches.well_formed(Bool.pick(+List<M.PoolBatch>, keep, M.Batches.take_valid_suffix(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b))), acc), new_sh) == True{} : Bool}:
  match keep:
    case False{}:
      acc_wf
    case True{}:
      +wf_b = and_true_l(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb))), ek)
      +r1 = and_true_r(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb))), ek)
      +contig = and_true_l(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)), r1)
      +prev_fh = Equal.trans(Bool, Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(acc, new_sh)), Nat.is_eq(M.Batch.prev_h(b), cur_h), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(M.Batch.prev_h(b), x), M.Batches.frontier_h(acc, new_sh), cur_h, Equal.sym(Nat, cur_h, M.Batches.frontier_h(acc, new_sh), cur_eq)), contig)
      ih(and_intro(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(acc, new_sh)), M.Batches.well_formed(acc, new_sh)), wf_b, and_intro(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(acc, new_sh)), M.Batches.well_formed(acc, new_sh), prev_fh, acc_wf)))

def take_valid_suffix_wf(+asc: +List<M.PoolBatch>, +cur_h: Nat, +new_sh: Nat, +new_sb: Nat, +mom_fh: Nat, +acc: +List<M.PoolBatch>, +acc_spend: Nat, +cur_eq: {cur_h == M.Batches.frontier_h(acc, new_sh) : Nat}, +acc_wf: {M.Batches.well_formed(acc, new_sh) == True{} : Bool}) -> {M.Batches.well_formed(M.Batches.take_valid_suffix(asc, cur_h, new_sb, mom_fh, acc, acc_spend), new_sh) == True{} : Bool}:
  match asc:
    case Nil{}:
      acc_wf
    case Con{b, t}:
      take_valid_suffix_wf_pick(Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)))), b, t, cur_h, new_sh, new_sb, mom_fh, acc, acc_spend, {==}, cur_eq, acc_wf, nw => take_valid_suffix_wf(t, M.Batch.end_h(b), new_sh, new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b)), {==}, nw))

def apply_action_wf(+ap: M.AcctPool, +act: M.PoolAction, +wf: {M.AcctPool.well_formed(ap) == True{} : Bool}) -> {M.AcctPool.well_formed(M.AcctPool.apply_action(ap, act)) == True{} : Bool}:
  match ap act:
    case M.AcctPool{sh, sb, bs} M.PAInsert{b, force}:
      insert_wf_pick(M.Batch.well_formed(b), sh, sb, bs, b, force, {==}, wf)
    case M.AcctPool{sh, sb, Nil{}} M.PAPop{}:
      {==}
    case M.AcctPool{sh, sb, Con{top, rest}} M.PAPop{}:
      +r = and_true_r(M.Batch.well_formed(top), Bool.and(Nat.is_eq(M.Batch.prev_h(top), M.Batches.frontier_h(rest, sh)), M.Batches.well_formed(rest, sh)), wf)
      and_true_r(Nat.is_eq(M.Batch.prev_h(top), M.Batches.frontier_h(rest, sh)), M.Batches.well_formed(rest, sh), r)
    case M.AcctPool{sh, sb, bs} M.PARebase{nsh, nsb, mfh}:
      take_valid_suffix_wf(M.Batches.drop_confirmed(M.Batches.rev(bs, Nil{}), nsh), nsh, nsh, nsb, mfh, Nil{}, 0n, {==}, {==})

def Laws.batch_atomicity_invariant_preserved(acts, ap, wf):
  match acts:
    case Nil{}:
      wf
    case Con{a, t}:
      Laws.batch_atomicity_invariant_preserved(t, M.AcctPool.apply_action(ap, a), apply_action_wf(ap, a, wf))

# Law 10: force_add_identical_and_commit_keep_later_pending
def frontier_append_nonempty(+stack: +List<M.PoolBatch>, +b2: M.PoolBatch, +kept: +List<M.PoolBatch>, +sh: Nat) -> {M.Batches.frontier_h(Laws.list_append_batches(stack, Con{b2, kept}), sh) == M.Batches.frontier_h(stack, M.Batch.end_h(b2)) : Nat}:
  match stack:
    case Nil{}:
      {==}
    case Con{top, t}:
      {==}

def batches_spend_append(+xs: +List<M.PoolBatch>, +ys: +List<M.PoolBatch>) -> {M.Batches.spend(Laws.list_append_batches(xs, ys)) == Nat.add(M.Batches.spend(xs), M.Batches.spend(ys)) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +ih = batches_spend_append(t, ys)
      +h1 = Equal.cong(Nat, Nat, r => Nat.add(M.Batch.spend(h), r), M.Batches.spend(Laws.list_append_batches(t, ys)), Nat.add(M.Batches.spend(t), M.Batches.spend(ys)), ih)
      Equal.trans(Nat, Nat.add(M.Batch.spend(h), M.Batches.spend(Laws.list_append_batches(t, ys))), Nat.add(M.Batch.spend(h), Nat.add(M.Batches.spend(t), M.Batches.spend(ys))), Nat.add(Nat.add(M.Batch.spend(h), M.Batches.spend(t)), M.Batches.spend(ys)), h1, Equal.sym(Nat, Nat.add(Nat.add(M.Batch.spend(h), M.Batches.spend(t)), M.Batches.spend(ys)), Nat.add(M.Batch.spend(h), Nat.add(M.Batches.spend(t), M.Batches.spend(ys))), N.add_assoc(M.Batch.spend(h), M.Batches.spend(t), M.Batches.spend(ys))))

def readd_kept_keeps_all(+stack: +List<M.PoolBatch>, +sh: Nat, +sb: Nat, +b2: M.PoolBatch, +kept: +List<M.PoolBatch>, +tail_asc: +List<M.PoolBatch>, +wf: {M.Batches.well_formed(stack, M.Batch.end_h(b2)) == True{} : Bool}, +sp: {Nat.is_le(Nat.add(M.Batches.spend(stack), M.Batches.spend(Con{b2, kept})), sb) == True{} : Bool}) -> {M.Batches.readd_kept(M.Batches.rev(stack, tail_asc), sh, sb, Con{b2, kept}) == M.Batches.readd_kept(tail_asc, sh, sb, Laws.list_append_batches(stack, Con{b2, kept})) : +List<M.PoolBatch>}:
  match stack:
    case Nil{}:
      {==}
    case Con{b, t}:
      +wf_b = and_true_l(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, M.Batch.end_h(b2))), M.Batches.well_formed(t, M.Batch.end_h(b2))), wf)
      +r_wf = and_true_r(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, M.Batch.end_h(b2))), M.Batches.well_formed(t, M.Batch.end_h(b2))), wf)
      +prev_eq = and_true_l(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, M.Batch.end_h(b2))), M.Batches.well_formed(t, M.Batch.end_h(b2)), r_wf)
      +t_wf = and_true_r(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, M.Batch.end_h(b2))), M.Batches.well_formed(t, M.Batch.end_h(b2)), r_wf)
      +base = mk_cons(b2, kept)
      +sp_assoc = Equal.trans(Bool, Nat.is_le(Nat.add(M.Batch.spend(b), Nat.add(M.Batches.spend(t), M.Batches.spend(base))), sb), Nat.is_le(Nat.add(Nat.add(M.Batch.spend(b), M.Batches.spend(t)), M.Batches.spend(base)), sb), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, sb), Nat.add(M.Batch.spend(b), Nat.add(M.Batches.spend(t), M.Batches.spend(base))), Nat.add(Nat.add(M.Batch.spend(b), M.Batches.spend(t)), M.Batches.spend(base)), Equal.sym(Nat, Nat.add(Nat.add(M.Batch.spend(b), M.Batches.spend(t)), M.Batches.spend(base)), Nat.add(M.Batch.spend(b), Nat.add(M.Batches.spend(t), M.Batches.spend(base))), N.add_assoc(M.Batch.spend(b), M.Batches.spend(t), M.Batches.spend(base)))), sp)
      +t_sp = le_of_add_le_r(M.Batch.spend(b), Nat.add(M.Batches.spend(t), M.Batches.spend(base)), sb, sp_assoc)
      +ih = readd_kept_keeps_all(t, sh, sb, b2, kept, Con{b, tail_asc}, t_wf, t_sp)
      +cur = Laws.list_append_batches(t, base)
      +contig_cur = Equal.trans(Bool, Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(cur, sh)), Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, M.Batch.end_h(b2))), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(M.Batch.prev_h(b), x), M.Batches.frontier_h(cur, sh), M.Batches.frontier_h(t, M.Batch.end_h(b2)), frontier_append_nonempty(t, b2, kept, sh)), prev_eq)
      +fits_cur = Equal.trans(Bool, Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(cur)), sb), Nat.is_le(Nat.add(M.Batch.spend(b), Nat.add(M.Batches.spend(t), M.Batches.spend(base))), sb), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(M.Batch.spend(b), x), sb), M.Batches.spend(cur), Nat.add(M.Batches.spend(t), M.Batches.spend(base)), batches_spend_append(t, base)), sp_assoc)
      +ok_t = and_intro(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(cur, sh)), Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(cur)), sb)), wf_b, and_intro(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(cur, sh)), Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(cur)), sb), contig_cur, fits_cur))
      +step_eq = Equal.cong(Bool, +List<M.PoolBatch>, k => Bool.pick(+List<M.PoolBatch>, k, M.Batches.readd_kept(tail_asc, sh, sb, Con{b, cur}), cur), Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(cur, sh)), Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(cur)), sb))), True{}, ok_t)
      Equal.trans(+List<M.PoolBatch>, M.Batches.readd_kept(M.Batches.rev(t, Con{b, tail_asc}), sh, sb, base), M.Batches.readd_kept(Con{b, tail_asc}, sh, sb, cur), M.Batches.readd_kept(tail_asc, sh, sb, Con{b, cur}), ih, step_eq)

def nat_is_eq_sym(+a: Nat, +b: Nat) -> {Nat.is_eq(a, b) == Nat.is_eq(b, a) : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      nat_is_eq_sym(ap, bp)

def pool_block_eq_bytes_sym(+a: M.PoolBlock, +b: M.PoolBlock) -> {M.PoolBlock.equal_bytes(a, b) == M.PoolBlock.equal_bytes(b, a) : Bool}:
  match a b:
    case M.PoolBlock{h1, hs1, tp1, bp1, sp1, _, ack1, st1} M.PoolBlock{h2, hs2, tp2, bp2, sp2, _, ack2, st2}:
      %nat_is_eq_sym(h1, h2) : {Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2))))))) == Bool.and(_, Bool.and(Nat.is_eq(hs2, hs1), Bool.and(Nat.is_eq(tp2, tp1), Bool.and(Nat.is_eq(bp2, bp1), Bool.and(Nat.is_eq(sp2, sp1), Bool.and(Nat.is_eq(ack2, ack1), Nat.is_eq(st2, st1))))))) : Bool}
      %nat_is_eq_sym(hs1, hs2) : {Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2))))))) == Bool.and(Nat.is_eq(h1, h2), Bool.and(_, Bool.and(Nat.is_eq(tp2, tp1), Bool.and(Nat.is_eq(bp2, bp1), Bool.and(Nat.is_eq(sp2, sp1), Bool.and(Nat.is_eq(ack2, ack1), Nat.is_eq(st2, st1))))))) : Bool}
      %nat_is_eq_sym(tp1, tp2) : {Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2))))))) == Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(_, Bool.and(Nat.is_eq(bp2, bp1), Bool.and(Nat.is_eq(sp2, sp1), Bool.and(Nat.is_eq(ack2, ack1), Nat.is_eq(st2, st1))))))) : Bool}
      %nat_is_eq_sym(bp1, bp2) : {Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2))))))) == Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(_, Bool.and(Nat.is_eq(sp2, sp1), Bool.and(Nat.is_eq(ack2, ack1), Nat.is_eq(st2, st1))))))) : Bool}
      %nat_is_eq_sym(sp1, sp2) : {Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2))))))) == Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(_, Bool.and(Nat.is_eq(ack2, ack1), Nat.is_eq(st2, st1))))))) : Bool}
      %nat_is_eq_sym(ack1, ack2) : {Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2))))))) == Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(_, Nat.is_eq(st2, st1))))))) : Bool}
      %nat_is_eq_sym(st1, st2) : {Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), Nat.is_eq(st1, st2))))))) == Bool.and(Nat.is_eq(h1, h2), Bool.and(Nat.is_eq(hs1, hs2), Bool.and(Nat.is_eq(tp1, tp2), Bool.and(Nat.is_eq(bp1, bp2), Bool.and(Nat.is_eq(sp1, sp2), Bool.and(Nat.is_eq(ack1, ack2), _)))))) : Bool}
      {==}

def blocks_equal_bytes_sym(+xs: +List<M.PoolBlock>, +ys: +List<M.PoolBlock>) -> {M.Blocks.equal_bytes(xs, ys) == M.Blocks.equal_bytes(ys, xs) : Bool}:
  match xs ys:
    case Nil{} Nil{}:
      {==}
    case Nil{} Con{_, _}:
      {==}
    case Con{_, _} Nil{}:
      {==}
    case Con{x, tx} Con{y, ty}:
      %pool_block_eq_bytes_sym(x, y) : {Bool.and(M.PoolBlock.equal_bytes(x, y), M.Blocks.equal_bytes(tx, ty)) == Bool.and(_, M.Blocks.equal_bytes(ty, tx)) : Bool}
      %blocks_equal_bytes_sym(tx, ty) : {Bool.and(M.PoolBlock.equal_bytes(x, y), M.Blocks.equal_bytes(tx, ty)) == Bool.and(M.PoolBlock.equal_bytes(x, y), _) : Bool}
      {==}

def gt_succ_l(+a: Nat, +b: Nat, +gt: {Nat.is_gt(a, b) == True{} : Bool}) -> {Nat.is_gt(1n+a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == True{} : Bool}, N.false_is_not_true(gt))
    case 0n 1n+bp:
      Empty.absurd({Nat.is_gt(1n, 1n+bp) == True{} : Bool}, N.false_is_not_true(gt))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      gt_succ_l(ap, bp, gt)

def le_add_r(+a: Nat, +b: Nat) -> {Nat.is_le(a, Nat.add(a, b)) == True{} : Bool}:
  match a:
    case 0n:
      zero_le(b)
    case 1n+ap:
      le_add_r(ap, b)

def le_imp_succ_gt(+a: Nat, +b: Nat, +le: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_gt(1n+b, a) == True{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({Nat.is_gt(1n, 1n+ap) == True{} : Bool}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      le_imp_succ_gt(ap, bp, le)

def add_pos_eq_false(+a: Nat, +b: Nat, +pos: {Nat.is_gt(b, 0n) == True{} : Bool}) -> {Nat.is_eq(a, Nat.add(a, b)) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(pos))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({Nat.is_eq(1n+ap, 1n+Nat.add(ap, 0n)) == False{} : Bool}, N.false_is_not_true(pos))
    case 1n+ap 1n+bp:
      add_pos_eq_false(ap, 1n+bp, {==})

def blocks_find_match_above(+blks: +List<M.PoolBlock>, +start_h: Nat, +target_h: Nat, +owner: M.PoolBatch, +contig: {M.Blocks.heights_contig(blks, start_h) == True{} : Bool}, +gt: {Nat.is_gt(start_h, target_h) == True{} : Bool}) -> {M.Blocks.find_match_by_height(blks, target_h, owner) == M.HMiss{} : M.HeightMatch}:
  match blks:
    case Nil{}:
      {==}
    case Con{M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}, Nil{}}:
      +bh_eq = N.is_eq_sound(bh, start_h, and_true_l(Nat.is_eq(bh, start_h), True{}, contig))
      +eq_f = Equal.trans(Bool, Nat.is_eq(bh, target_h), Nat.is_eq(start_h, target_h), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, target_h), bh, start_h, bh_eq), gt_to_eq_false(start_h, target_h, gt))
      %Equal.sym(Bool, Nat.is_eq(bh, target_h), False{}, eq_f) : {Bool.pick(M.HeightMatch, _, M.HHead{owner, M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}}, M.HMiss{}) == M.HMiss{} : M.HeightMatch}
      {==}
    case Con{M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}, Con{b2, t}}:
      +bh_eq = N.is_eq_sound(bh, start_h, and_true_l(Nat.is_eq(bh, start_h), M.Blocks.heights_contig(Con{b2, t}, 1n+start_h), contig))
      +tail_c = and_true_r(Nat.is_eq(bh, start_h), M.Blocks.heights_contig(Con{b2, t}, 1n+start_h), contig)
      +eq_f = Equal.trans(Bool, Nat.is_eq(bh, target_h), Nat.is_eq(start_h, target_h), False{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, target_h), bh, start_h, bh_eq), gt_to_eq_false(start_h, target_h, gt))
      %Equal.sym(Bool, Nat.is_eq(bh, target_h), False{}, eq_f) : {Bool.pick(M.HeightMatch, _, M.HDesc{M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}}, M.Blocks.find_match_by_height(Con{b2, t}, target_h, owner)) == M.HMiss{} : M.HeightMatch}
      blocks_find_match_above(Con{b2, t}, 1n+start_h, target_h, owner, tail_c, gt_succ_l(start_h, target_h, gt))

def well_formed_frontier_ge(+stack: +List<M.PoolBatch>, +base_h: Nat, +wf: {M.Batches.well_formed(stack, base_h) == True{} : Bool}) -> {Nat.is_le(base_h, M.Batches.frontier_h(stack, base_h)) == True{} : Bool}:
  match stack:
    case Nil{}:
      A.le_refl(base_h)
    case Con{M.PoolBatch{bid, ph, blks}, t}:
      +r = and_true_r(M.Batch.well_formed(M.PoolBatch{bid, ph, blks}), Bool.and(Nat.is_eq(ph, M.Batches.frontier_h(t, base_h)), M.Batches.well_formed(t, base_h)), wf)
      +ph_eq_fh = N.is_eq_sound(ph, M.Batches.frontier_h(t, base_h), and_true_l(Nat.is_eq(ph, M.Batches.frontier_h(t, base_h)), M.Batches.well_formed(t, base_h), r))
      +t_wf = and_true_r(Nat.is_eq(ph, M.Batches.frontier_h(t, base_h)), M.Batches.well_formed(t, base_h), r)
      +b_le_fh = well_formed_frontier_ge(t, base_h, t_wf)
      +b_le_ph = Equal.trans(Bool, Nat.is_le(base_h, ph), Nat.is_le(base_h, M.Batches.frontier_h(t, base_h)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(base_h, x), ph, M.Batches.frontier_h(t, base_h), ph_eq_fh), b_le_fh)
      A.le_trans(base_h, ph, Nat.add(ph, M.Blocks.len(blks)), b_le_ph, le_add_r(ph, M.Blocks.len(blks)))

def batches_find_match_skip_above(+above: +List<M.PoolBatch>, +rest: +List<M.PoolBatch>, +target_h: Nat, +wf: {M.Batches.well_formed(above, target_h) == True{} : Bool}) -> {M.Batches.find_match_by_height(Laws.list_append_batches(above, rest), target_h) == M.Batches.find_match_by_height(rest, target_h) : M.HeightMatch}:
  match above:
    case Nil{}:
      {==}
    case Con{M.PoolBatch{bid, ph, blks}, t}:
      +wf_a = and_true_l(M.Batch.well_formed(M.PoolBatch{bid, ph, blks}), Bool.and(Nat.is_eq(ph, M.Batches.frontier_h(t, target_h)), M.Batches.well_formed(t, target_h)), wf)
      +r = and_true_r(M.Batch.well_formed(M.PoolBatch{bid, ph, blks}), Bool.and(Nat.is_eq(ph, M.Batches.frontier_h(t, target_h)), M.Batches.well_formed(t, target_h)), wf)
      +ph_eq_fh = N.is_eq_sound(ph, M.Batches.frontier_h(t, target_h), and_true_l(Nat.is_eq(ph, M.Batches.frontier_h(t, target_h)), M.Batches.well_formed(t, target_h), r))
      +t_wf = and_true_r(Nat.is_eq(ph, M.Batches.frontier_h(t, target_h)), M.Batches.well_formed(t, target_h), r)
      +wf_a_r = and_true_r(Nat.is_gt(M.Blocks.len(blks), 0n), Bool.and(M.Blocks.all_batch_id(blks, bid), M.Blocks.heights_contig(blks, 1n+ph)), wf_a)
      +contig = and_true_r(M.Blocks.all_batch_id(blks, bid), M.Blocks.heights_contig(blks, 1n+ph), wf_a_r)
      +t_le_fh = well_formed_frontier_ge(t, target_h, t_wf)
      +t_le_ph = Equal.trans(Bool, Nat.is_le(target_h, ph), Nat.is_le(target_h, M.Batches.frontier_h(t, target_h)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(target_h, x), ph, M.Batches.frontier_h(t, target_h), ph_eq_fh), t_le_fh)
      +gt = le_imp_succ_gt(target_h, ph, t_le_ph)
      +miss = blocks_find_match_above(blks, 1n+ph, target_h, M.PoolBatch{bid, ph, blks}, contig, gt)
      %Equal.sym(M.HeightMatch, M.Blocks.find_match_by_height(blks, target_h, M.PoolBatch{bid, ph, blks}), M.HMiss{}, miss) : {M.HeightMatch.or_else(_, M.Batches.find_match_by_height(Laws.list_append_batches(t, rest), target_h)) == M.Batches.find_match_by_height(rest, target_h) : M.HeightMatch}
      batches_find_match_skip_above(t, rest, target_h, t_wf)

def opt_to_hhead(+owner: M.PoolBatch, +m: Maybe<&2, M.PoolBlock>) -> M.HeightMatch:
  match m:
    case None{}:
      M.HMiss{}
    case Some{blk}:
      M.HHead{owner, blk}

def blocks_find_match_last(+blks: +List<M.PoolBlock>, +ph: Nat, +owner: M.PoolBatch, +pos: {Nat.is_gt(M.Blocks.len(blks), 0n) == True{} : Bool}, +contig: {M.Blocks.heights_contig(blks, 1n+ph) == True{} : Bool}) -> {M.Blocks.find_match_by_height(blks, Nat.add(ph, M.Blocks.len(blks)), owner) == opt_to_hhead(owner, M.Blocks.last(blks)) : M.HeightMatch}:
  match blks:
    case Nil{}:
      Empty.absurd({M.HMiss{} == M.HMiss{} : M.HeightMatch}, N.false_is_not_true(pos))
    case Con{M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}, Nil{}}:
      +add1 = Equal.trans(Nat, Nat.add(ph, 1n), 1n+Nat.add(ph, 0n), 1n+ph, N.add_succ(ph, 0n), Equal.cong(Nat, Nat, x => 1n+x, Nat.add(ph, 0n), ph, N.add_zero(ph)))
      +bh_eq = N.is_eq_sound(bh, 1n+ph, and_true_l(Nat.is_eq(bh, 1n+ph), True{}, contig))
      +eq_t = Equal.trans(Bool, Nat.is_eq(bh, Nat.add(ph, 1n)), Nat.is_eq(1n+ph, 1n+ph), True{}, Equal.trans(Bool, Nat.is_eq(bh, Nat.add(ph, 1n)), Nat.is_eq(1n+ph, Nat.add(ph, 1n)), Nat.is_eq(1n+ph, 1n+ph), Equal.cong(Nat, Bool, x => Nat.is_eq(x, Nat.add(ph, 1n)), bh, 1n+ph, bh_eq), Equal.cong(Nat, Bool, y => Nat.is_eq(1n+ph, y), Nat.add(ph, 1n), 1n+ph, add1)), N.is_eq_same(1n+ph))
      %Equal.sym(Bool, Nat.is_eq(bh, Nat.add(ph, 1n)), True{}, eq_t) : {Bool.pick(M.HeightMatch, _, M.HHead{owner, M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}}, M.HMiss{}) == M.HHead{owner, M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}} : M.HeightMatch}
      {==}
    case Con{M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}, Con{b2, t}}:
      +bh_eq = N.is_eq_sound(bh, 1n+ph, and_true_l(Nat.is_eq(bh, 1n+ph), M.Blocks.heights_contig(Con{b2, t}, 1n+1n+ph), contig))
      +tail_c = and_true_r(Nat.is_eq(bh, 1n+ph), M.Blocks.heights_contig(Con{b2, t}, 1n+1n+ph), contig)
      +add_s = N.add_succ(ph, 1n+M.Blocks.len(t))
      +eq_f = Equal.trans(Bool, Nat.is_eq(bh, Nat.add(ph, 1n+1n+M.Blocks.len(t))), Nat.is_eq(1n+ph, Nat.add(1n+ph, 1n+M.Blocks.len(t))), False{}, Equal.trans(Bool, Nat.is_eq(bh, Nat.add(ph, 1n+1n+M.Blocks.len(t))), Nat.is_eq(1n+ph, Nat.add(ph, 1n+1n+M.Blocks.len(t))), Nat.is_eq(1n+ph, Nat.add(1n+ph, 1n+M.Blocks.len(t))), Equal.cong(Nat, Bool, x => Nat.is_eq(x, Nat.add(ph, 1n+1n+M.Blocks.len(t))), bh, 1n+ph, bh_eq), Equal.cong(Nat, Bool, y => Nat.is_eq(1n+ph, y), Nat.add(ph, 1n+1n+M.Blocks.len(t)), Nat.add(1n+ph, 1n+M.Blocks.len(t)), add_s)), add_pos_eq_false(1n+ph, 1n+M.Blocks.len(t), {==}))
      %Equal.sym(Bool, Nat.is_eq(bh, Nat.add(ph, 1n+1n+M.Blocks.len(t))), False{}, eq_f) : {Bool.pick(M.HeightMatch, _, M.HDesc{M.PoolBlock{bh, hs, tp, bp, sp, bid, ack, st}}, M.Blocks.find_match_by_height(Con{b2, t}, Nat.add(ph, 1n+1n+M.Blocks.len(t)), owner)) == opt_to_hhead(owner, M.Blocks.last(Con{b2, t})) : M.HeightMatch}
      %Equal.sym(Nat, Nat.add(ph, 1n+1n+M.Blocks.len(t)), Nat.add(1n+ph, 1n+M.Blocks.len(t)), add_s) : {M.Blocks.find_match_by_height(Con{b2, t}, _, owner) == opt_to_hhead(owner, M.Blocks.last(Con{b2, t})) : M.HeightMatch}
      blocks_find_match_last(Con{b2, t}, 1n+ph, owner, {==}, tail_c)

def opt_blk_height(+m: Maybe<&2, M.PoolBlock>) -> Nat:
  match m:
    case None{}:
      0n
    case Some{M.PoolBlock{h, _, _, _, _, _, _, _}}:
      h

def blocks_last_height(+blks: +List<M.PoolBlock>, +ph: Nat, +pos: {Nat.is_gt(M.Blocks.len(blks), 0n) == True{} : Bool}, +contig: {M.Blocks.heights_contig(blks, 1n+ph) == True{} : Bool}) -> {opt_blk_height(M.Blocks.last(blks)) == Nat.add(ph, M.Blocks.len(blks)) : Nat}:
  match blks:
    case Nil{}:
      Empty.absurd({0n == Nat.add(ph, 0n) : Nat}, N.false_is_not_true(pos))
    case Con{M.PoolBlock{bh, _, _, _, _, _, _, _}, Nil{}}:
      +add1 = Equal.trans(Nat, Nat.add(ph, 1n), 1n+Nat.add(ph, 0n), 1n+ph, N.add_succ(ph, 0n), Equal.cong(Nat, Nat, x => 1n+x, Nat.add(ph, 0n), ph, N.add_zero(ph)))
      +bh_eq = N.is_eq_sound(bh, 1n+ph, and_true_l(Nat.is_eq(bh, 1n+ph), True{}, contig))
      Equal.trans(Nat, bh, 1n+ph, Nat.add(ph, 1n), bh_eq, Equal.sym(Nat, Nat.add(ph, 1n), 1n+ph, add1))
    case Con{M.PoolBlock{bh, _, _, _, _, _, _, _}, Con{b2, t}}:
      +tail_c = and_true_r(Nat.is_eq(bh, 1n+ph), M.Blocks.heights_contig(Con{b2, t}, 1n+1n+ph), contig)
      Equal.trans(Nat, opt_blk_height(M.Blocks.last(Con{b2, t})), Nat.add(1n+ph, 1n+M.Blocks.len(t)), Nat.add(ph, 1n+1n+M.Blocks.len(t)), blocks_last_height(Con{b2, t}, 1n+ph, {==}, tail_c), Equal.sym(Nat, Nat.add(ph, 1n+1n+M.Blocks.len(t)), Nat.add(1n+ph, 1n+M.Blocks.len(t)), N.add_succ(ph, 1n+M.Blocks.len(t))))

def opt_is_some(+m: Maybe<&2, M.PoolBlock>) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{_}:
      True{}

def blocks_last_is_some(+blks: +List<M.PoolBlock>, +pos: {Nat.is_gt(M.Blocks.len(blks), 0n) == True{} : Bool}) -> {opt_is_some(M.Blocks.last(blks)) == True{} : Bool}:
  match blks:
    case Nil{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(pos))
    case Con{_, Nil{}}:
      {==}
    case Con{_, Con{b2, t}}:
      blocks_last_is_some(Con{b2, t}, {==})

def or_else_opt_hhead(+b1: M.PoolBatch, +m: Maybe<&2, M.PoolBlock>, +rest: M.HeightMatch, +is_s: {opt_is_some(m) == True{} : Bool}) -> {M.HeightMatch.or_else(opt_to_hhead(b1, m), rest) == opt_to_hhead(b1, m) : M.HeightMatch}:
  match m:
    case None{}:
      Empty.absurd({rest == M.HMiss{} : M.HeightMatch}, N.false_is_not_true(is_s))
    case Some{blk}:
      {==}

def match_hhead_eq_same_bytes(+b1: M.PoolBatch, +b2: M.PoolBatch, +m1: Maybe<&2, M.PoolBlock>, +m2: Maybe<&2, M.PoolBlock>, +s1: {opt_is_some(m1) == True{} : Bool}, +s2: {opt_is_some(m2) == True{} : Bool}, +h1_eq: {opt_blk_height(m1) == M.Batch.end_h(b1) : Nat}, +h2_eq: {opt_blk_height(m2) == M.Batch.end_h(b2) : Nat}, +end_eq: {M.Batch.end_h(b2) == M.Batch.end_h(b1) : Nat}, +hash_eq: {Nat.is_eq(M.PoolBlock.hash_of_opt(m2), M.PoolBlock.hash_of_opt(m1)) == True{} : Bool}) -> {M.AcctPool.match_is_dup_noop(b2, m2, opt_to_hhead(b1, m1), True{}) == M.Blocks.equal_bytes(M.Batch.blocks_of(b2), M.Batch.blocks_of(b1)) : Bool}:
  match m1 m2:
    case None{} _:
      Empty.absurd({M.AcctPool.match_is_dup_noop(b2, m2, M.HMiss{}, True{}) == M.Blocks.equal_bytes(M.Batch.blocks_of(b2), M.Batch.blocks_of(b1)) : Bool}, N.false_is_not_true(s1))
    case Some{_} None{}:
      Empty.absurd({False{} == M.Blocks.equal_bytes(M.Batch.blocks_of(b2), M.Batch.blocks_of(b1)) : Bool}, N.false_is_not_true(s2))
    case Some{M.PoolBlock{ht1, hs1, _, _, _, _, _, _}} Some{M.PoolBlock{ht2, hs2, _, _, _, _, _, _}}:
      +ht_eq = Equal.trans(Nat, ht2, M.Batch.end_h(b2), ht1, h2_eq, Equal.trans(Nat, M.Batch.end_h(b2), M.Batch.end_h(b1), ht1, end_eq, Equal.sym(Nat, ht1, M.Batch.end_h(b1), h1_eq)))
      +ht_is_eq = Equal.trans(Bool, Nat.is_eq(ht2, ht1), Nat.is_eq(ht1, ht1), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, ht1), ht2, ht1, ht_eq), N.is_eq_same(ht1))
      +sid_t = and_intro(Nat.is_eq(ht2, ht1), Nat.is_eq(hs2, hs1), ht_is_eq, hash_eq)
      %Equal.sym(Bool, Bool.and(Nat.is_eq(ht2, ht1), Nat.is_eq(hs2, hs1)), True{}, sid_t) : {Bool.and(_, M.Blocks.equal_bytes(M.Batch.blocks_of(b1), M.Batch.blocks_of(b2))) == M.Blocks.equal_bytes(M.Batch.blocks_of(b2), M.Batch.blocks_of(b1)) : Bool}
      blocks_equal_bytes_sym(M.Batch.blocks_of(b1), M.Batch.blocks_of(b2))

def law10_dup_eq_same_bytes(+above: +List<M.PoolBatch>, +b1: M.PoolBatch, +b2: M.PoolBatch, +kept: +List<M.PoolBatch>, +wf1: {M.Batch.well_formed(b1) == True{} : Bool}, +wf2: {M.Batch.well_formed(b2) == True{} : Bool}, +same_id: {M.Batch.same_id(b2, b1) == True{} : Bool}, +above_wf: {M.Batches.well_formed(above, M.Batch.end_h(b2)) == True{} : Bool}) -> {M.AcctPool.is_pending_dup_noop(Laws.list_append_batches(above, Con{b1, kept}), b2, True{}) == M.Batch.same_bytes(b2, b1) : Bool}:
  match b1 b2:
    case M.PoolBatch{bid1, ph1, blks1} M.PoolBatch{bid2, ph2, blks2}:
      +pb1 = mk_batch(bid1, ph1, blks1)
      +pb2 = mk_batch(bid2, ph2, blks2)
      +pos1 = and_true_l(Nat.is_gt(M.Blocks.len(blks1), 0n), Bool.and(M.Blocks.all_batch_id(blks1, bid1), M.Blocks.heights_contig(blks1, 1n+ph1)), wf1)
      +r1 = and_true_r(Nat.is_gt(M.Blocks.len(blks1), 0n), Bool.and(M.Blocks.all_batch_id(blks1, bid1), M.Blocks.heights_contig(blks1, 1n+ph1)), wf1)
      +c1 = and_true_r(M.Blocks.all_batch_id(blks1, bid1), M.Blocks.heights_contig(blks1, 1n+ph1), r1)
      +pos2 = and_true_l(Nat.is_gt(M.Blocks.len(blks2), 0n), Bool.and(M.Blocks.all_batch_id(blks2, bid2), M.Blocks.heights_contig(blks2, 1n+ph2)), wf2)
      +r2 = and_true_r(Nat.is_gt(M.Blocks.len(blks2), 0n), Bool.and(M.Blocks.all_batch_id(blks2, bid2), M.Blocks.heights_contig(blks2, 1n+ph2)), wf2)
      +c2 = and_true_r(M.Blocks.all_batch_id(blks2, bid2), M.Blocks.heights_contig(blks2, 1n+ph2), r2)
      +end_eq = N.is_eq_sound(M.Batch.end_h(pb2), M.Batch.end_h(pb1), and_true_l(Nat.is_eq(M.Batch.end_h(pb2), M.Batch.end_h(pb1)), Nat.is_eq(M.Batch.head_hash(pb2), M.Batch.head_hash(pb1)), same_id))
      +hash_eq = and_true_r(Nat.is_eq(M.Batch.end_h(pb2), M.Batch.end_h(pb1)), Nat.is_eq(M.Batch.head_hash(pb2), M.Batch.head_hash(pb1)), same_id)
      +s1 = blocks_last_is_some(blks1, pos1)
      +s2 = blocks_last_is_some(blks2, pos2)
      +skip = batches_find_match_skip_above(above, Con{pb1, kept}, M.Batch.end_h(pb2), above_wf)
      +f_b1 = Equal.trans(M.HeightMatch, M.Blocks.find_match_by_height(blks1, M.Batch.end_h(pb2), pb1), M.Blocks.find_match_by_height(blks1, M.Batch.end_h(pb1), pb1), opt_to_hhead(pb1, M.Blocks.last(blks1)), Equal.cong(Nat, M.HeightMatch, h => M.Blocks.find_match_by_height(blks1, h, pb1), M.Batch.end_h(pb2), M.Batch.end_h(pb1), end_eq), blocks_find_match_last(blks1, ph1, pb1, pos1, c1))
      +f_con = Equal.trans(M.HeightMatch, M.Batches.find_match_by_height(Con{pb1, kept}, M.Batch.end_h(pb2)), M.HeightMatch.or_else(opt_to_hhead(pb1, M.Blocks.last(blks1)), M.Batches.find_match_by_height(kept, M.Batch.end_h(pb2))), opt_to_hhead(pb1, M.Blocks.last(blks1)), Equal.cong(M.HeightMatch, M.HeightMatch, x => M.HeightMatch.or_else(x, M.Batches.find_match_by_height(kept, M.Batch.end_h(pb2))), M.Blocks.find_match_by_height(blks1, M.Batch.end_h(pb2), pb1), opt_to_hhead(pb1, M.Blocks.last(blks1)), f_b1), or_else_opt_hhead(pb1, M.Blocks.last(blks1), M.Batches.find_match_by_height(kept, M.Batch.end_h(pb2)), s1))
      +f_all = Equal.trans(M.HeightMatch, M.Batches.find_match_by_height(Laws.list_append_batches(above, Con{pb1, kept}), M.Batch.end_h(pb2)), M.Batches.find_match_by_height(Con{pb1, kept}, M.Batch.end_h(pb2)), opt_to_hhead(pb1, M.Blocks.last(blks1)), skip, f_con)
      +lhs_eq = Equal.trans(Bool, M.AcctPool.is_pending_dup_noop(Laws.list_append_batches(above, Con{pb1, kept}), pb2, True{}), M.AcctPool.match_is_dup_noop(pb2, M.Blocks.last(blks2), opt_to_hhead(pb1, M.Blocks.last(blks1)), True{}), M.Blocks.equal_bytes(blks2, blks1), Equal.cong(M.HeightMatch, Bool, hm => M.AcctPool.match_is_dup_noop(pb2, M.Blocks.last(blks2), hm, True{}), M.Batches.find_match_by_height(Laws.list_append_batches(above, Con{pb1, kept}), M.Batch.end_h(pb2)), opt_to_hhead(pb1, M.Blocks.last(blks1)), f_all), match_hhead_eq_same_bytes(pb1, pb2, M.Blocks.last(blks1), M.Blocks.last(blks2), s1, s2, blocks_last_height(blks1, ph1, pos1, c1), blocks_last_height(blks2, ph2, pos2, c2), end_eq, hash_eq))
      %Equal.sym(Bool, M.Batch.same_id(pb2, pb1), True{}, same_id) : {M.AcctPool.is_pending_dup_noop(Laws.list_append_batches(above, Con{pb1, kept}), pb2, True{}) == Bool.and(_, M.Blocks.equal_bytes(blks2, blks1)) : Bool}
      lhs_eq

def law10_pick_sb(+same_b: Bool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +b1: M.PoolBatch, +b2: M.PoolBatch, +kept: +List<M.PoolBatch>, +same_id: {M.Batch.same_id(b2, b1) == True{} : Bool}, +above_wf: {M.Batches.well_formed(above, M.Batch.end_h(b2)) == True{} : Bool}, +fits_all: {Nat.is_le(Nat.add(M.Batches.spend(above), Nat.add(M.Batch.spend(b2), M.Batches.spend(kept))), sb) == True{} : Bool}) -> {Bool.pick(M.PoolStepOut, same_b, M.PoolOk{M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}}, Bool.pick(M.PoolStepOut, M.Batch.same_id(b2, b1), Bool.pick(M.PoolStepOut, same_b, M.PoolOk{M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}}, M.AcctPool.try_replace_keep(M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}, sh, sb, above, kept, b2)), Bool.pick(M.PoolStepOut, True{}, M.AcctPool.try_push(M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}, sh, sb, kept, b2), M.PoolRefused{M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}}))) == M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, same_b, Laws.list_append_batches(above, Con{b1, kept}), Laws.list_append_batches(above, Con{b2, kept}))}} : M.PoolStepOut}:
  match same_b:
    case True{}:
      {==}
    case False{}:
      +orig = mk_pool(sh, sb, Laws.list_append_batches(above, Con{b1, kept}))
      %Equal.sym(Bool, M.Batch.same_id(b2, b1), True{}, same_id) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b2), Bool.pick(M.PoolStepOut, True{}, M.AcctPool.try_push(orig, sh, sb, kept, b2), M.PoolRefused{orig})) == M.PoolOk{M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b2, kept})}} : M.PoolStepOut}
      +fits_b2 = le_of_add_le_r(M.Batches.spend(above), Nat.add(M.Batch.spend(b2), M.Batches.spend(kept)), sb, fits_all)
      %Equal.sym(Bool, Nat.is_le(Nat.add(M.Batch.spend(b2), M.Batches.spend(kept)), sb), True{}, fits_b2) : {Bool.pick(M.PoolStepOut, _, M.PoolOk{M.AcctPool{sh, sb, M.Batches.readd_kept(M.Batches.rev(above, Nil{}), sh, sb, Con{b2, kept})}}, M.PoolRefused{orig}) == M.PoolOk{M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b2, kept})}} : M.PoolStepOut}
      +rk = readd_kept_keeps_all(above, sh, sb, b2, kept, Nil{}, above_wf, fits_all)
      Equal.cong(+List<M.PoolBatch>, M.PoolStepOut, r => M.PoolOk{M.AcctPool{sh, sb, r}}, M.Batches.readd_kept(M.Batches.rev(above, Nil{}), sh, sb, Con{b2, kept}), Laws.list_append_batches(above, Con{b2, kept}), rk)

def law10_keep_later(+sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +b1: M.PoolBatch, +b2: M.PoolBatch, +kept: +List<M.PoolBatch>, +wf1: {M.Batch.well_formed(b1) == True{} : Bool}, +wf2: {M.Batch.well_formed(b2) == True{} : Bool}, +same_prev: {M.Batch.prev_h(b1) == M.Batch.prev_h(b2) : Nat}, +above_gt: {Laws.batches_all_prev_gt(above, M.Batch.prev_h(b2)) == True{} : Bool}, +not_old: {Nat.is_lt(M.Batch.prev_h(b2), sh) == False{} : Bool}, +not_ff: {Nat.is_eq(M.Batch.prev_h(b2), M.Batches.frontier_h(Laws.list_append_batches(above, Con{b1, kept}), sh)) == False{} : Bool}, +same_id: {M.Batch.same_id(b2, b1) == True{} : Bool}, +above_wf: {M.Batches.well_formed(above, M.Batch.end_h(b2)) == True{} : Bool}, +fits_all: {Nat.is_le(Nat.add(M.Batches.spend(above), Nat.add(M.Batch.spend(b2), M.Batches.spend(kept))), sb) == True{} : Bool}) -> {M.AcctPool.insert(M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}, b2, True{}) == M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), Laws.list_append_batches(above, Con{b1, kept}), Laws.list_append_batches(above, Con{b2, kept}))}} : M.PoolStepOut}:
  +bs = Laws.list_append_batches(above, Con{b1, kept})
  +orig = mk_pool(sh, sb, bs)
  +sp_eq = split_at_skip_gt(above, b1, kept, M.Batch.prev_h(b2), above_gt, same_prev)
  +dup_eq = law10_dup_eq_same_bytes(above, b1, b2, kept, wf1, wf2, same_id, above_wf)
  %Equal.sym(Bool, M.Batch.well_formed(b2), True{}, wf2) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.insert_valid(orig, sh, sb, bs, b2, True{}), M.PoolRefused{orig}) == M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), bs, Laws.list_append_batches(above, Con{b2, kept}))}} : M.PoolStepOut}
  %Equal.sym(Bool, Nat.is_lt(M.Batch.prev_h(b2), sh), False{}, not_old) : {Bool.pick(M.PoolStepOut, _, M.PoolRefused{orig}, Bool.pick(M.PoolStepOut, Nat.is_eq(M.Batch.prev_h(b2), M.Batches.frontier_h(bs, sh)), M.AcctPool.try_push(orig, sh, sb, bs, b2), M.AcctPool.insert_replace(orig, sh, sb, bs, b2, True{}, M.Batches.split_at(bs, M.Batch.prev_h(b2))))) == M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), bs, Laws.list_append_batches(above, Con{b2, kept}))}} : M.PoolStepOut}
  %Equal.sym(Bool, Nat.is_eq(M.Batch.prev_h(b2), M.Batches.frontier_h(bs, sh)), False{}, not_ff) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.try_push(orig, sh, sb, bs, b2), M.AcctPool.insert_replace(orig, sh, sb, bs, b2, True{}, M.Batches.split_at(bs, M.Batch.prev_h(b2)))) == M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), bs, Laws.list_append_batches(above, Con{b2, kept}))}} : M.PoolStepOut}
  %Equal.sym(M.SplitRes, M.Batches.split_at(bs, M.Batch.prev_h(b2)), M.SplitFound{above, b1, kept}, sp_eq) : {M.AcctPool.insert_replace(orig, sh, sb, bs, b2, True{}, _) == M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), bs, Laws.list_append_batches(above, Con{b2, kept}))}} : M.PoolStepOut}
  %Equal.sym(Bool, M.AcctPool.is_pending_dup_noop(bs, b2, True{}), M.Batch.same_bytes(b2, b1), dup_eq) : {Bool.pick(M.PoolStepOut, _, M.PoolOk{orig}, M.AcctPool.insert_replace.split(orig, sh, sb, bs, b2, True{}, M.SplitFound{above, b1, kept})) == M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), bs, Laws.list_append_batches(above, Con{b2, kept}))}} : M.PoolStepOut}
  law10_pick_sb(M.Batch.same_bytes(b2, b1), sh, sb, above, b1, b2, kept, same_id, above_wf, fits_all)

def block_same_id_eq_spec(+a: M.PoolBlock, +b: M.PoolBlock) -> {M.PoolBlock.same_id_blocks(a, b) == Laws.spec_block_same_id(a, b) : Bool}:
  match a b:
    case M.PoolBlock{_, _, _, _, _, _, _, _} M.PoolBlock{_, _, _, _, _, _, _, _}:
      {==}

def match_dup_eq_spec(+cand: M.PoolBatch, +c_blk: M.PoolBlock, +hm: M.HeightMatch, +force: Bool) -> {M.AcctPool.match_is_dup_noop(cand, Some{c_blk}, hm, force) == Laws.spec_dup_noop(cand, c_blk, hm, force) : Bool}:
  match hm:
    case M.HMiss{}:
      {==}
    case M.HHead{eb, eh}:
      Equal.cong(Bool, Bool, x => Bool.and(x, Bool.or(Bool.not(force), M.Blocks.equal_bytes(M.Batch.blocks_of(eb), M.Batch.blocks_of(cand)))), M.PoolBlock.same_id_blocks(c_blk, eh), Laws.spec_block_same_id(c_blk, eh), block_same_id_eq_spec(c_blk, eh))
    case M.HDesc{eblk}:
      Equal.cong(Bool, Bool, x => Bool.and(x, Bool.or(Bool.not(force), Bool.and(Nat.is_eq(M.Batch.len(cand), 1n), M.PoolBlock.equal_bytes(eblk, c_blk)))), M.PoolBlock.same_id_blocks(c_blk, eblk), Laws.spec_block_same_id(c_blk, eblk), block_same_id_eq_spec(c_blk, eblk))

# What a split says of the repeat `dup`, and where the law finds the same
def split_corrects(+sp: M.SplitRes, +dup: M.PoolBatch) -> Bool:
  match sp:
    case M.SplitMiss{}:
      False{}
    case M.SplitFound{_, comp, _}:
      M.Batch.corrects_plasma(dup, comp)

def split_put(+sp: M.SplitRes, +dup: M.PoolBatch) -> +List<M.PoolBatch>:
  match sp:
    case M.SplitMiss{}:
      Nil{}
    case M.SplitFound{above, _, kept}:
      M.Batches.append(above, Con{dup, kept})

def split_cons_corrects(+b: M.PoolBatch, +r: M.SplitRes, +dup: M.PoolBatch) -> {split_corrects(M.Batches.split_cons(b, r), dup) == split_corrects(r, dup) : Bool}:
  match r:
    case M.SplitMiss{}:
      {==}
    case M.SplitFound{_, _, _}:
      {==}

def split_corrects_pick(+eq: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +dup: M.PoolBatch, +ih: {split_corrects(M.Batches.split_at(t, M.Batch.prev_h(dup)), dup) == Laws.spec_corrects_pending(t, dup) : Bool}) -> {split_corrects(Bool.pick(M.SplitRes, eq, M.SplitFound{Nil{}, b, t}, M.Batches.split_cons(b, M.Batches.split_at(t, M.Batch.prev_h(dup)))), dup) == Bool.pick(Bool, eq, Laws.spec_corrects_plasma(dup, b), Laws.spec_corrects_pending(t, dup)) : Bool}:
  match eq:
    case True{}:
      corrects_plasma_eq_spec(dup, b)
    case False{}:
      +r = M.Batches.split_at(t, M.Batch.prev_h(dup))
      Equal.trans(Bool, split_corrects(M.Batches.split_cons(b, r), dup), split_corrects(r, dup), Laws.spec_corrects_pending(t, dup), split_cons_corrects(b, r, dup), ih)

def split_corrects_eq_spec(+bs: +List<M.PoolBatch>, +dup: M.PoolBatch) -> {split_corrects(M.Batches.split_at(bs, M.Batch.prev_h(dup)), dup) == Laws.spec_corrects_pending(bs, dup) : Bool}:
  match bs:
    case Nil{}:
      {==}
    case Con{b, t}:
      split_corrects_pick(Nat.is_eq(M.Batch.prev_h(b), M.Batch.prev_h(dup)), b, t, dup, split_corrects_eq_spec(t, dup))

def split_cons_put(+b: M.PoolBatch, +r: M.SplitRes, +dup: M.PoolBatch, +c: {split_corrects(M.Batches.split_cons(b, r), dup) == True{} : Bool}) -> {split_put(M.Batches.split_cons(b, r), dup) == Con{b, split_put(r, dup)} : +List<M.PoolBatch>}:
  match r:
    case M.SplitMiss{}:
      Empty.absurd({Nil{} == Con{b, Nil{}} : +List<M.PoolBatch>}, N.false_is_not_true(c))
    case M.SplitFound{_, _, _}:
      {==}

def split_put_pick(+eq: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +dup: M.PoolBatch, +c: {split_corrects(Bool.pick(M.SplitRes, eq, M.SplitFound{Nil{}, b, t}, M.Batches.split_cons(b, M.Batches.split_at(t, M.Batch.prev_h(dup)))), dup) == True{} : Bool}, ih: {split_corrects(M.Batches.split_at(t, M.Batch.prev_h(dup)), dup) == True{} : Bool} -> {split_put(M.Batches.split_at(t, M.Batch.prev_h(dup)), dup) == Laws.spec_put_in_place(t, dup) : +List<M.PoolBatch>}) -> {split_put(Bool.pick(M.SplitRes, eq, M.SplitFound{Nil{}, b, t}, M.Batches.split_cons(b, M.Batches.split_at(t, M.Batch.prev_h(dup)))), dup) == Bool.pick(+List<M.PoolBatch>, eq, Con{dup, t}, Con{b, Laws.spec_put_in_place(t, dup)}) : +List<M.PoolBatch>}:
  match eq:
    case True{}:
      {==}
    case False{}:
      +r = M.Batches.split_at(t, M.Batch.prev_h(dup))
      +c_r = Equal.trans(Bool, split_corrects(r, dup), split_corrects(M.Batches.split_cons(b, r), dup), True{}, Equal.sym(Bool, split_corrects(M.Batches.split_cons(b, r), dup), split_corrects(r, dup), split_cons_corrects(b, r, dup)), c)
      Equal.trans(+List<M.PoolBatch>, split_put(M.Batches.split_cons(b, r), dup), Con{b, split_put(r, dup)}, Con{b, Laws.spec_put_in_place(t, dup)}, split_cons_put(b, r, dup, c), Equal.cong(+List<M.PoolBatch>, +List<M.PoolBatch>, x => Con{b, x}, split_put(r, dup), Laws.spec_put_in_place(t, dup), ih(c_r)))

def split_put_eq_spec(+bs: +List<M.PoolBatch>, +dup: M.PoolBatch, +c: {split_corrects(M.Batches.split_at(bs, M.Batch.prev_h(dup)), dup) == True{} : Bool}) -> {split_put(M.Batches.split_at(bs, M.Batch.prev_h(dup)), dup) == Laws.spec_put_in_place(bs, dup) : +List<M.PoolBatch>}:
  match bs:
    case Nil{}:
      {==}
    case Con{b, t}:
      split_put_pick(Nat.is_eq(M.Batch.prev_h(b), M.Batch.prev_h(dup)), b, t, dup, c, c_t => split_put_eq_spec(t, dup, c_t))

def insert_repeat_split(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +dup: M.PoolBatch, +sp: M.SplitRes) -> {M.AcctPool.insert_repeat(orig, sh, sb, dup, False{}, sp) == Bool.pick(M.PoolStepOut, split_corrects(sp, dup), M.PoolOk{M.AcctPool{sh, sb, split_put(sp, dup)}}, M.PoolRefused{orig}) : M.PoolStepOut}:
  match sp:
    case M.SplitMiss{}:
      {==}
    case M.SplitFound{_, _, _}:
      {==}

def repeat_pick(+corrects: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +dup: M.PoolBatch, +ec: {split_corrects(M.Batches.split_at(bs, M.Batch.prev_h(dup)), dup) == corrects : Bool}) -> {Bool.pick(M.PoolStepOut, corrects, M.PoolOk{M.AcctPool{sh, sb, split_put(M.Batches.split_at(bs, M.Batch.prev_h(dup)), dup)}}, M.PoolRefused{orig}) == Bool.pick(M.PoolStepOut, corrects, M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs, dup)}}, M.PoolRefused{orig}) : M.PoolStepOut}:
  match corrects:
    case False{}:
      {==}
    case True{}:
      Equal.cong(+List<M.PoolBatch>, M.PoolStepOut, x => M.PoolOk{M.AcctPool{sh, sb, x}}, split_put(M.Batches.split_at(bs, M.Batch.prev_h(dup)), dup), Laws.spec_put_in_place(bs, dup), split_put_eq_spec(bs, dup, ec))

def repeat_eq_spec(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs_dup: +List<M.PoolBatch>, +dup: M.PoolBatch, +force_dup: Bool) -> {M.AcctPool.insert_repeat(orig, sh, sb, dup, force_dup, M.Batches.split_at(bs_dup, M.Batch.prev_h(dup))) == Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{orig}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{orig})) : M.PoolStepOut}:
  match force_dup:
    case True{}:
      {==}
    case False{}:
      +sp = M.Batches.split_at(bs_dup, M.Batch.prev_h(dup))
      %split_corrects_eq_spec(bs_dup, dup) : {M.AcctPool.insert_repeat(orig, sh, sb, dup, False{}, sp) == Bool.pick(M.PoolStepOut, _, M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{orig}) : M.PoolStepOut}
      Equal.trans(M.PoolStepOut, M.AcctPool.insert_repeat(orig, sh, sb, dup, False{}, sp), Bool.pick(M.PoolStepOut, split_corrects(sp, dup), M.PoolOk{M.AcctPool{sh, sb, split_put(sp, dup)}}, M.PoolRefused{orig}), Bool.pick(M.PoolStepOut, split_corrects(sp, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{orig}), insert_repeat_split(orig, sh, sb, dup, sp), repeat_pick(split_corrects(sp, dup), orig, sh, sb, bs_dup, dup, {==}))

def law10_repeat(+sh: Nat, +sb: Nat, +bs_dup: +List<M.PoolBatch>, +dup: M.PoolBatch, +force_dup: Bool, +hm: M.HeightMatch, +c_blk: M.PoolBlock, +wf_dup: {M.Batch.well_formed(dup) == True{} : Bool}, +dup_not_old: {Nat.is_lt(M.Batch.prev_h(dup), sh) == False{} : Bool}, +dup_not_ff: {Nat.is_eq(M.Batch.prev_h(dup), M.Batches.frontier_h(bs_dup, sh)) == False{} : Bool}, +dup_match: {M.Batches.find_match_by_height(bs_dup, M.Batch.end_h(dup)) == hm : M.HeightMatch}, +dup_head: {M.Batch.head(dup) == Some{c_blk} : Maybe<&2, M.PoolBlock>}, +dup_spec: {Laws.spec_dup_noop(dup, c_blk, hm, force_dup) == True{} : Bool}) -> {M.AcctPool.insert(M.AcctPool{sh, sb, bs_dup}, dup, force_dup) == Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{M.AcctPool{sh, sb, bs_dup}}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{M.AcctPool{sh, sb, bs_dup}})) : M.PoolStepOut}:
  +orig = mk_pool(sh, sb, bs_dup)
  +h1 = Equal.cong(Maybe<&2, M.PoolBlock>, Bool, m => M.AcctPool.match_is_dup_noop(dup, m, M.Batches.find_match_by_height(bs_dup, M.Batch.end_h(dup)), force_dup), M.Batch.head(dup), Some{c_blk}, dup_head)
  +h2 = Equal.cong(M.HeightMatch, Bool, m => M.AcctPool.match_is_dup_noop(dup, Some{c_blk}, m, force_dup), M.Batches.find_match_by_height(bs_dup, M.Batch.end_h(dup)), hm, dup_match)
  +h3 = Equal.trans(Bool, M.AcctPool.match_is_dup_noop(dup, Some{c_blk}, hm, force_dup), Laws.spec_dup_noop(dup, c_blk, hm, force_dup), True{}, match_dup_eq_spec(dup, c_blk, hm, force_dup), dup_spec)
  +dup_t = Equal.trans(Bool, M.AcctPool.is_pending_dup_noop(bs_dup, dup, force_dup), M.AcctPool.match_is_dup_noop(dup, Some{c_blk}, hm, force_dup), True{}, Equal.trans(Bool, M.AcctPool.is_pending_dup_noop(bs_dup, dup, force_dup), M.AcctPool.match_is_dup_noop(dup, Some{c_blk}, M.Batches.find_match_by_height(bs_dup, M.Batch.end_h(dup)), force_dup), M.AcctPool.match_is_dup_noop(dup, Some{c_blk}, hm, force_dup), h1, h2), h3)
  %Equal.sym(Bool, M.Batch.well_formed(dup), True{}, wf_dup) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.insert_valid(orig, sh, sb, bs_dup, dup, force_dup), M.PoolRefused{orig}) == Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{orig}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{orig})) : M.PoolStepOut}
  %Equal.sym(Bool, Nat.is_lt(M.Batch.prev_h(dup), sh), False{}, dup_not_old) : {Bool.pick(M.PoolStepOut, _, M.PoolRefused{orig}, Bool.pick(M.PoolStepOut, Nat.is_eq(M.Batch.prev_h(dup), M.Batches.frontier_h(bs_dup, sh)), M.AcctPool.try_push(orig, sh, sb, bs_dup, dup), M.AcctPool.insert_replace(orig, sh, sb, bs_dup, dup, force_dup, M.Batches.split_at(bs_dup, M.Batch.prev_h(dup))))) == Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{orig}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{orig})) : M.PoolStepOut}
  %Equal.sym(Bool, Nat.is_eq(M.Batch.prev_h(dup), M.Batches.frontier_h(bs_dup, sh)), False{}, dup_not_ff) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.try_push(orig, sh, sb, bs_dup, dup), M.AcctPool.insert_replace(orig, sh, sb, bs_dup, dup, force_dup, M.Batches.split_at(bs_dup, M.Batch.prev_h(dup)))) == Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{orig}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{orig})) : M.PoolStepOut}
  %Equal.sym(Bool, M.AcctPool.is_pending_dup_noop(bs_dup, dup, force_dup), True{}, dup_t) : {Bool.pick(M.PoolStepOut, _, M.AcctPool.insert_repeat(orig, sh, sb, dup, force_dup, M.Batches.split_at(bs_dup, M.Batch.prev_h(dup))), M.AcctPool.insert_replace.split(orig, sh, sb, bs_dup, dup, force_dup, M.Batches.split_at(bs_dup, M.Batch.prev_h(dup)))) == Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{orig}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{orig})) : M.PoolStepOut}
  repeat_eq_spec(orig, sh, sb, bs_dup, dup, force_dup)

def Laws.force_add_identical_and_commit_keep_later_pending(sh, sb, above, b1, b2, kept, wf1, wf2, same_prev, above_gt, not_old, not_ff, same_id, above_wf, fits_all, bs_dup, dup, force_dup, hm, c_blk, wf_dup, dup_not_old, dup_not_ff, dup_match, dup_head, dup_spec):
  +p1 = law10_keep_later(sh, sb, above, b1, b2, kept, wf1, wf2, same_prev, above_gt, not_old, not_ff, same_id, above_wf, fits_all)
  +p2 = law10_repeat(sh, sb, bs_dup, dup, force_dup, hm, c_blk, wf_dup, dup_not_old, dup_not_ff, dup_match, dup_head, dup_spec)
  +e1 = Equal.cong(M.PoolStepOut, Laws.StepPair, x => Laws.StepPair{x, M.AcctPool.insert(M.AcctPool{sh, sb, bs_dup}, dup, force_dup)}, M.AcctPool.insert(M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}, b2, True{}), M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), Laws.list_append_batches(above, Con{b1, kept}), Laws.list_append_batches(above, Con{b2, kept}))}}, p1)
  +e2 = Equal.cong(M.PoolStepOut, Laws.StepPair, y => Laws.StepPair{M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), Laws.list_append_batches(above, Con{b1, kept}), Laws.list_append_batches(above, Con{b2, kept}))}}, y}, M.AcctPool.insert(M.AcctPool{sh, sb, bs_dup}, dup, force_dup), Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{M.AcctPool{sh, sb, bs_dup}}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{M.AcctPool{sh, sb, bs_dup}})), p2)
  Equal.trans(Laws.StepPair, Laws.StepPair{M.AcctPool.insert(M.AcctPool{sh, sb, Laws.list_append_batches(above, Con{b1, kept})}, b2, True{}), M.AcctPool.insert(M.AcctPool{sh, sb, bs_dup}, dup, force_dup)}, Laws.StepPair{M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), Laws.list_append_batches(above, Con{b1, kept}), Laws.list_append_batches(above, Con{b2, kept}))}}, M.AcctPool.insert(M.AcctPool{sh, sb, bs_dup}, dup, force_dup)}, Laws.StepPair{M.PoolOk{M.AcctPool{sh, sb, Bool.pick(+List<M.PoolBatch>, M.Batch.same_bytes(b2, b1), Laws.list_append_batches(above, Con{b1, kept}), Laws.list_append_batches(above, Con{b2, kept}))}}, Bool.pick(M.PoolStepOut, force_dup, M.PoolOk{M.AcctPool{sh, sb, bs_dup}}, Bool.pick(M.PoolStepOut, Laws.spec_corrects_pending(bs_dup, dup), M.PoolOk{M.AcctPool{sh, sb, Laws.spec_put_in_place(bs_dup, dup)}}, M.PoolRefused{M.AcctPool{sh, sb, bs_dup}}))}, e1, e2)

# Law 11: rebase_preserves_valid_suffix_and_evicts_above_frontier
def batches_append_assoc(+xs: +List<M.PoolBatch>, +ys: +List<M.PoolBatch>, +zs: +List<M.PoolBatch>) -> {Laws.list_append_batches(Laws.list_append_batches(xs, ys), zs) == Laws.list_append_batches(xs, Laws.list_append_batches(ys, zs)) : +List<M.PoolBatch>}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      Equal.cong(+List<M.PoolBatch>, +List<M.PoolBatch>, r => Con{h, r}, Laws.list_append_batches(Laws.list_append_batches(t, ys), zs), Laws.list_append_batches(t, Laws.list_append_batches(ys, zs)), batches_append_assoc(t, ys, zs))

def batches_rev_append(+xs: +List<M.PoolBatch>, +acc: +List<M.PoolBatch>) -> {M.Batches.rev(xs, acc) == Laws.list_append_batches(M.Batches.rev(xs, Nil{}), acc) : +List<M.PoolBatch>}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +h1 = batches_rev_append(t, Con{h, acc})
      +h2 = batches_rev_append(t, Con{h, Nil{}})
      +h3 = Equal.cong(+List<M.PoolBatch>, +List<M.PoolBatch>, r => Laws.list_append_batches(r, acc), M.Batches.rev(t, Con{h, Nil{}}), Laws.list_append_batches(M.Batches.rev(t, Nil{}), Con{h, Nil{}}), h2)
      +h4 = batches_append_assoc(M.Batches.rev(t, Nil{}), Con{h, Nil{}}, acc)
      Equal.trans(+List<M.PoolBatch>, M.Batches.rev(t, Con{h, acc}), Laws.list_append_batches(M.Batches.rev(t, Nil{}), Con{h, acc}), Laws.list_append_batches(M.Batches.rev(t, Con{h, Nil{}}), acc), h1, Equal.sym(+List<M.PoolBatch>, Laws.list_append_batches(M.Batches.rev(t, Con{h, Nil{}}), acc), Laws.list_append_batches(M.Batches.rev(t, Nil{}), Con{h, acc}), Equal.trans(+List<M.PoolBatch>, Laws.list_append_batches(M.Batches.rev(t, Con{h, Nil{}}), acc), Laws.list_append_batches(Laws.list_append_batches(M.Batches.rev(t, Nil{}), Con{h, Nil{}}), acc), Laws.list_append_batches(M.Batches.rev(t, Nil{}), Con{h, acc}), h3, h4)))

def batches_rev_of_append(+xs: +List<M.PoolBatch>, +ys: +List<M.PoolBatch>, +acc: +List<M.PoolBatch>) -> {M.Batches.rev(Laws.list_append_batches(xs, ys), acc) == M.Batches.rev(ys, M.Batches.rev(xs, acc)) : +List<M.PoolBatch>}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      batches_rev_of_append(t, ys, Con{h, acc})

def batches_rev_all_end_le(+xs: +List<M.PoolBatch>, +acc: +List<M.PoolBatch>, +h: Nat, +ex: {M.Batches.all_end_le(xs, h) == True{} : Bool}, +ea: {M.Batches.all_end_le(acc, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.Batches.rev(xs, acc), h) == True{} : Bool}:
  match xs:
    case Nil{}:
      ea
    case Con{b, t}:
      +eb = and_true_l(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), ex)
      +et = and_true_r(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), ex)
      batches_rev_all_end_le(t, Con{b, acc}, h, et, and_intro(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(acc, h), eb, ea))

def drop_confirmed_all_le(+pref: +List<M.PoolBatch>, +rest: +List<M.PoolBatch>, +h: Nat, +ep: {M.Batches.all_end_le(pref, h) == True{} : Bool}) -> {M.Batches.drop_confirmed(Laws.list_append_batches(pref, rest), h) == M.Batches.drop_confirmed(rest, h) : +List<M.PoolBatch>}:
  match pref:
    case Nil{}:
      {==}
    case Con{b, t}:
      +eb = and_true_l(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), ep)
      +et = and_true_r(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), ep)
      %Equal.sym(Bool, Nat.is_le(M.Batch.end_h(b), h), True{}, eb) : {Bool.pick(+List<M.PoolBatch>, _, M.Batches.drop_confirmed(Laws.list_append_batches(t, rest), h), Con{b, Laws.list_append_batches(t, rest)}) == M.Batches.drop_confirmed(rest, h) : +List<M.PoolBatch>}
      drop_confirmed_all_le(t, rest, h, et)

def batch_end_gt_prev(+b: M.PoolBatch, +wf: {M.Batch.well_formed(b) == True{} : Bool}) -> {Nat.is_le(M.Batch.end_h(b), M.Batch.prev_h(b)) == False{} : Bool}:
  match b:
    case M.PoolBatch{bid, ph, blks}:
      +pos = and_true_l(Nat.is_gt(M.Blocks.len(blks), 0n), Bool.and(M.Blocks.all_batch_id(blks, bid), M.Blocks.heights_contig(blks, 1n+ph)), wf)
      add_pos_le_false(ph, M.Blocks.len(blks), pos)

def drop_confirmed_head_gt(+b: M.PoolBatch, +tail: +List<M.PoolBatch>, +new_sh: Nat, +b_wf: {M.Batch.well_formed(b) == True{} : Bool}, +b_prev: {Nat.is_eq(M.Batch.prev_h(b), new_sh) == True{} : Bool}) -> {M.Batches.drop_confirmed(Con{b, tail}, new_sh) == Con{b, tail} : +List<M.PoolBatch>}:
  +peq = N.is_eq_sound(M.Batch.prev_h(b), new_sh, b_prev)
  +le_f = Equal.trans(Bool, Nat.is_le(M.Batch.end_h(b), new_sh), Nat.is_le(M.Batch.end_h(b), M.Batch.prev_h(b)), False{}, Equal.cong(Nat, Bool, x => Nat.is_le(M.Batch.end_h(b), x), new_sh, M.Batch.prev_h(b), Equal.sym(Nat, M.Batch.prev_h(b), new_sh, peq)), batch_end_gt_prev(b, b_wf))
  %Equal.sym(Bool, Nat.is_le(M.Batch.end_h(b), new_sh), False{}, le_f) : {Bool.pick(+List<M.PoolBatch>, _, M.Batches.drop_confirmed(tail, new_sh), Con{b, tail}) == Con{b, tail} : +List<M.PoolBatch>}
  {==}

def drop_confirmed_rev_nonempty(+rest: +List<M.PoolBatch>, +top: M.PoolBatch, +acc: +List<M.PoolBatch>, +new_sh: Nat, +wf: {M.Batches.well_formed(Con{top, rest}, new_sh) == True{} : Bool}) -> {M.Batches.drop_confirmed(M.Batches.rev(Con{top, rest}, acc), new_sh) == M.Batches.rev(Con{top, rest}, acc) : +List<M.PoolBatch>}:
  match rest:
    case Nil{}:
      +wf_top = and_true_l(M.Batch.well_formed(top), Bool.and(Nat.is_eq(M.Batch.prev_h(top), new_sh), True{}), wf)
      +r = and_true_r(M.Batch.well_formed(top), Bool.and(Nat.is_eq(M.Batch.prev_h(top), new_sh), True{}), wf)
      +p_eq = and_true_l(Nat.is_eq(M.Batch.prev_h(top), new_sh), True{}, r)
      drop_confirmed_head_gt(top, acc, new_sh, wf_top, p_eq)
    case Con{b2, t2}:
      +r = and_true_r(M.Batch.well_formed(top), Bool.and(Nat.is_eq(M.Batch.prev_h(top), M.Batch.end_h(b2)), M.Batches.well_formed(Con{b2, t2}, new_sh)), wf)
      +rest_wf = and_true_r(Nat.is_eq(M.Batch.prev_h(top), M.Batch.end_h(b2)), M.Batches.well_formed(Con{b2, t2}, new_sh), r)
      drop_confirmed_rev_nonempty(t2, b2, Con{top, acc}, new_sh, rest_wf)

def drop_confirmed_rev_nil_or_wf(+xs: +List<M.PoolBatch>, +new_sh: Nat, +wf: {M.Batches.well_formed(xs, new_sh) == True{} : Bool}) -> {M.Batches.drop_confirmed(M.Batches.rev(xs, Nil{}), new_sh) == M.Batches.rev(xs, Nil{}) : +List<M.PoolBatch>}:
  match xs:
    case Nil{}:
      {==}
    case Con{top, rest}:
      drop_confirmed_rev_nonempty(rest, top, Nil{}, new_sh, wf)

def take_valid_suffix_keeps_all(+stack: +List<M.PoolBatch>, +new_sh: Nat, +new_sb: Nat, +mom_fh: Nat, +tail_asc: +List<M.PoolBatch>, +wf: {M.Batches.well_formed(stack, new_sh) == True{} : Bool}, +ack: {M.Batches.all_ack_le(stack, mom_fh) == True{} : Bool}, +sp: {Nat.is_le(M.Batches.spend(stack), new_sb) == True{} : Bool}) -> {M.Batches.take_valid_suffix(M.Batches.rev(stack, tail_asc), new_sh, new_sb, mom_fh, Nil{}, 0n) == M.Batches.take_valid_suffix(tail_asc, M.Batches.frontier_h(stack, new_sh), new_sb, mom_fh, stack, M.Batches.spend(stack)) : +List<M.PoolBatch>}:
  match stack:
    case Nil{}:
      {==}
    case Con{b, t}:
      +wf_b = and_true_l(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, new_sh)), M.Batches.well_formed(t, new_sh)), wf)
      +r_wf = and_true_r(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, new_sh)), M.Batches.well_formed(t, new_sh)), wf)
      +prev_eq = and_true_l(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, new_sh)), M.Batches.well_formed(t, new_sh), r_wf)
      +t_wf = and_true_r(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, new_sh)), M.Batches.well_formed(t, new_sh), r_wf)
      +ack_b = and_true_l(M.Batch.all_ack_le(b, mom_fh), M.Batches.all_ack_le(t, mom_fh), ack)
      +t_ack = and_true_r(M.Batch.all_ack_le(b, mom_fh), M.Batches.all_ack_le(t, mom_fh), ack)
      +t_sp = le_of_add_le_r(M.Batch.spend(b), M.Batches.spend(t), new_sb, sp)
      +ih = take_valid_suffix_keeps_all(t, new_sh, new_sb, mom_fh, Con{b, tail_asc}, t_wf, t_ack, t_sp)
      +sp_comm = Equal.trans(Bool, Nat.is_le(Nat.add(M.Batches.spend(t), M.Batch.spend(b)), new_sb), Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(t)), new_sb), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, new_sb), Nat.add(M.Batches.spend(t), M.Batch.spend(b)), Nat.add(M.Batch.spend(b), M.Batches.spend(t)), N.add_comm(M.Batches.spend(t), M.Batch.spend(b))), sp)
      +keep_t = and_intro(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, new_sh)), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(M.Batches.spend(t), M.Batch.spend(b)), new_sb))), wf_b, and_intro(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, new_sh)), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(M.Batches.spend(t), M.Batch.spend(b)), new_sb)), prev_eq, and_intro(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(M.Batches.spend(t), M.Batch.spend(b)), new_sb), ack_b, sp_comm)))
      +step_eq = Equal.trans(+List<M.PoolBatch>, M.Batches.take_valid_suffix(Con{b, tail_asc}, M.Batches.frontier_h(t, new_sh), new_sb, mom_fh, t, M.Batches.spend(t)), M.Batches.take_valid_suffix(tail_asc, M.Batch.end_h(b), new_sb, mom_fh, Con{b, t}, Nat.add(M.Batches.spend(t), M.Batch.spend(b))), M.Batches.take_valid_suffix(tail_asc, M.Batch.end_h(b), new_sb, mom_fh, Con{b, t}, Nat.add(M.Batch.spend(b), M.Batches.spend(t))), Equal.cong(Bool, +List<M.PoolBatch>, k => Bool.pick(+List<M.PoolBatch>, k, M.Batches.take_valid_suffix(tail_asc, M.Batch.end_h(b), new_sb, mom_fh, Con{b, t}, Nat.add(M.Batches.spend(t), M.Batch.spend(b))), t), Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(t, new_sh)), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(M.Batches.spend(t), M.Batch.spend(b)), new_sb)))), True{}, keep_t), Equal.cong(Nat, +List<M.PoolBatch>, s => M.Batches.take_valid_suffix(tail_asc, M.Batch.end_h(b), new_sb, mom_fh, Con{b, t}, s), Nat.add(M.Batches.spend(t), M.Batch.spend(b)), Nat.add(M.Batch.spend(b), M.Batches.spend(t)), N.add_comm(M.Batches.spend(t), M.Batch.spend(b))))
      Equal.trans(+List<M.PoolBatch>, M.Batches.take_valid_suffix(M.Batches.rev(t, Con{b, tail_asc}), new_sh, new_sb, mom_fh, Nil{}, 0n), M.Batches.take_valid_suffix(Con{b, tail_asc}, M.Batches.frontier_h(t, new_sh), new_sb, mom_fh, t, M.Batches.spend(t)), M.Batches.take_valid_suffix(tail_asc, M.Batch.end_h(b), new_sb, mom_fh, Con{b, t}, Nat.add(M.Batch.spend(b), M.Batches.spend(t))), ih, step_eq)

def take_valid_suffix_ack_pick(+keep: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +cur_h: Nat, +new_sb: Nat, +mom_fh: Nat, +acc: +List<M.PoolBatch>, +acc_spend: Nat, +ek: {Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)))) == keep : Bool}, +acc_ack: {M.Batches.all_ack_le(acc, mom_fh) == True{} : Bool}, ih: {M.Batches.all_ack_le(Con{b, acc}, mom_fh) == True{} : Bool} -> {M.Batches.all_ack_le(M.Batches.take_valid_suffix(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b))), mom_fh) == True{} : Bool}) -> {M.Batches.all_ack_le(Bool.pick(+List<M.PoolBatch>, keep, M.Batches.take_valid_suffix(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b))), acc), mom_fh) == True{} : Bool}:
  match keep:
    case False{}:
      acc_ack
    case True{}:
      +r1 = and_true_r(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb))), ek)
      +r2 = and_true_r(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)), r1)
      +ack_b = and_true_l(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb), r2)
      ih(and_intro(M.Batch.all_ack_le(b, mom_fh), M.Batches.all_ack_le(acc, mom_fh), ack_b, acc_ack))

def take_valid_suffix_ack(+asc: +List<M.PoolBatch>, +cur_h: Nat, +new_sb: Nat, +mom_fh: Nat, +acc: +List<M.PoolBatch>, +acc_spend: Nat, +acc_ack: {M.Batches.all_ack_le(acc, mom_fh) == True{} : Bool}) -> {M.Batches.all_ack_le(M.Batches.take_valid_suffix(asc, cur_h, new_sb, mom_fh, acc, acc_spend), mom_fh) == True{} : Bool}:
  match asc:
    case Nil{}:
      acc_ack
    case Con{b, t}:
      take_valid_suffix_ack_pick(Bool.and(M.Batch.well_formed(b), Bool.and(Nat.is_eq(M.Batch.prev_h(b), cur_h), Bool.and(M.Batch.all_ack_le(b, mom_fh), Nat.is_le(Nat.add(acc_spend, M.Batch.spend(b)), new_sb)))), b, t, cur_h, new_sb, mom_fh, acc, acc_spend, {==}, acc_ack, na => take_valid_suffix_ack(t, M.Batch.end_h(b), new_sb, mom_fh, Con{b, acc}, Nat.add(acc_spend, M.Batch.spend(b)), na))

# Law 11: rebase_drops_confirmed_keeps_valid_suffix
def Laws.rebase_drops_confirmed_keeps_valid_suffix(old_sh, old_sb, new_sh, new_sb, mom_fh, suffix_stack, confirmed_stack, conf_le, suf_wf, suf_ack, suf_spend):
  +r1 = batches_rev_of_append(suffix_stack, confirmed_stack, Nil{})
  +r2 = batches_rev_append(confirmed_stack, M.Batches.rev(suffix_stack, Nil{}))
  +r_eq = Equal.trans(+List<M.PoolBatch>, M.Batches.rev(Laws.list_append_batches(suffix_stack, confirmed_stack), Nil{}), M.Batches.rev(confirmed_stack, M.Batches.rev(suffix_stack, Nil{})), Laws.list_append_batches(M.Batches.rev(confirmed_stack, Nil{}), M.Batches.rev(suffix_stack, Nil{})), r1, r2)
  +rev_conf_le = batches_rev_all_end_le(confirmed_stack, Nil{}, new_sh, conf_le, {==})
  +d1 = Equal.cong(+List<M.PoolBatch>, +List<M.PoolBatch>, xs => M.Batches.drop_confirmed(xs, new_sh), M.Batches.rev(Laws.list_append_batches(suffix_stack, confirmed_stack), Nil{}), Laws.list_append_batches(M.Batches.rev(confirmed_stack, Nil{}), M.Batches.rev(suffix_stack, Nil{})), r_eq)
  +d2 = drop_confirmed_all_le(M.Batches.rev(confirmed_stack, Nil{}), M.Batches.rev(suffix_stack, Nil{}), new_sh, rev_conf_le)
  +d3 = drop_confirmed_rev_nil_or_wf(suffix_stack, new_sh, suf_wf)
  +d_eq = Equal.trans(+List<M.PoolBatch>, M.Batches.drop_confirmed(M.Batches.rev(Laws.list_append_batches(suffix_stack, confirmed_stack), Nil{}), new_sh), M.Batches.drop_confirmed(Laws.list_append_batches(M.Batches.rev(confirmed_stack, Nil{}), M.Batches.rev(suffix_stack, Nil{})), new_sh), M.Batches.rev(suffix_stack, Nil{}), d1, Equal.trans(+List<M.PoolBatch>, M.Batches.drop_confirmed(Laws.list_append_batches(M.Batches.rev(confirmed_stack, Nil{}), M.Batches.rev(suffix_stack, Nil{})), new_sh), M.Batches.drop_confirmed(M.Batches.rev(suffix_stack, Nil{}), new_sh), M.Batches.rev(suffix_stack, Nil{}), d2, d3))
  +t1 = Equal.cong(+List<M.PoolBatch>, +List<M.PoolBatch>, xs => M.Batches.take_valid_suffix(xs, new_sh, new_sb, mom_fh, Nil{}, 0n), M.Batches.drop_confirmed(M.Batches.rev(Laws.list_append_batches(suffix_stack, confirmed_stack), Nil{}), new_sh), M.Batches.rev(suffix_stack, Nil{}), d_eq)
  +t2 = take_valid_suffix_keeps_all(suffix_stack, new_sh, new_sb, mom_fh, Nil{}, suf_wf, suf_ack, suf_spend)
  +kept_eq = Equal.trans(+List<M.PoolBatch>, M.Batches.take_valid_suffix(M.Batches.drop_confirmed(M.Batches.rev(Laws.list_append_batches(suffix_stack, confirmed_stack), Nil{}), new_sh), new_sh, new_sb, mom_fh, Nil{}, 0n), M.Batches.take_valid_suffix(M.Batches.rev(suffix_stack, Nil{}), new_sh, new_sb, mom_fh, Nil{}, 0n), suffix_stack, t1, t2)
  Equal.cong(+List<M.PoolBatch>, M.AcctPool, bs => M.AcctPool{new_sh, new_sb, bs}, M.Batches.take_valid_suffix(M.Batches.drop_confirmed(M.Batches.rev(Laws.list_append_batches(suffix_stack, confirmed_stack), Nil{}), new_sh), new_sh, new_sb, mom_fh, Nil{}, 0n), suffix_stack, kept_eq)

# Law 12: rebase_evicts_ack_above_frontier
def Laws.rebase_evicts_ack_above_frontier(ap, new_sh, new_sb, mom_fh):
  match ap:
    case M.AcctPool{sh, sb, bs}:
      take_valid_suffix_ack(M.Batches.drop_confirmed(M.Batches.rev(bs, Nil{}), new_sh), new_sh, new_sb, mom_fh, Nil{}, 0n, {==})

# =============================================================================
# 3. Proofs for Laws 12-16 (AcknowledgementRequirement Spork-Set & Filter)
# =============================================================================

# Law 12: ack_genesis_and_prespork_accept
def is_active_false_of_gate_off(+le1: Bool, +has_dp: Bool, +ph: Nat, +e1: {Nat.is_le(ph, 1n) == le1 : Bool}, +go: {Bool.or(le1, Bool.not(has_dp)) == True{} : Bool}) -> {Bool.and(Nat.is_gt(ph, 1n), has_dp) == False{} : Bool}:
  match le1 has_dp:
    case True{} _:
      +gt_f = le_to_gt_false(ph, 1n, e1)
      %Equal.sym(Bool, Nat.is_gt(ph, 1n), False{}, gt_f) : {Bool.and(_, has_dp) == False{} : Bool}
      {==}
    case False{} False{}:
      and_false_r(Nat.is_gt(ph, 1n))
    case False{} True{}:
      Empty.absurd({Bool.and(Nat.is_gt(ph, 1n), True{}) == False{} : Bool}, N.false_is_not_true(go))

def Laws.ack_genesis_and_prespork_accept(phash, ph, dp_id, ss, chain, is_emb, ack, gate_off):
  match is_emb:
    case True{}:
      {==}
    case False{}:
      +inact = is_active_false_of_gate_off(Nat.is_le(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph), ph, {==}, gate_off)
      %Equal.sym(Bool, Bool.and(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph)), False{}, inact) : {Bool.pick(M.AckOutcome, _, M.AckReq.check_user(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, ack), M.AckOk{}) == M.AckOk{} : M.AckOutcome}
      {==}

# Law 13: ack_embedded_exempt
def Laws.ack_embedded_exempt(cfg, ack):
  {==}

# Law 14: ack_parent_fastpath_and_noncanonical_rejected
def check_user_noncanon_go(+above: Bool, +canon: Bool, +sporks_ok: Bool, +nc: {Bool.or(above, Bool.not(canon)) == True{} : Bool}) -> {Laws.same_ack_outcome(Bool.pick(M.AckOutcome, above, M.ErrNotCanonical{}, Bool.pick(M.AckOutcome, canon, Bool.pick(M.AckOutcome, sporks_ok, M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{})), M.ErrNotCanonical{}) == True{} : Bool}:
  match above canon:
    case True{} _:
      {==}
    case False{} False{}:
      {==}
    case False{} True{}:
      Empty.absurd({Laws.same_ack_outcome(Bool.pick(M.AckOutcome, sporks_ok, M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{}) == True{} : Bool}, N.false_is_not_true(nc))

def ack_parent_fastpath(+phash: Nat, +ph: Nat, +dp_id: Nat, +ss: +List<M.SporkRec>, +chain: +List<M.CanonEntry>, +act: {Bool.and(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph)) == True{} : Bool}) -> {Laws.same_ack_outcome(M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, False{}, M.HashHeight{phash, ph}), M.AckOk{}) == True{} : Bool}:
  +sp_eq = and_intro(Nat.is_eq(phash, phash), Nat.is_eq(ph, ph), N.is_eq_same(phash), N.is_eq_same(ph))
  %Equal.sym(Bool, Bool.and(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph)), True{}, act) : {Laws.same_ack_outcome(Bool.pick(M.AckOutcome, _, M.AckReq.check_user.go(phash, ph, ss, chain, phash, ph), M.AckOk{}), M.AckOk{}) == True{} : Bool}
  %Equal.sym(Bool, Bool.and(Nat.is_eq(phash, phash), Nat.is_eq(ph, ph)), True{}, sp_eq) : {Laws.same_ack_outcome(Bool.pick(M.AckOutcome, _, M.AckOk{}, Bool.pick(M.AckOutcome, Nat.is_gt(ph, ph), M.ErrNotCanonical{}, Bool.pick(M.AckOutcome, M.Canon.matches(chain, ph, phash), Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ph), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{}))), M.AckOk{}) == True{} : Bool}
  {==}

def ack_noncanon_rejected(+phash: Nat, +ph: Nat, +dp_id: Nat, +ss: +List<M.SporkRec>, +chain: +List<M.CanonEntry>, +ahash: Nat, +ah: Nat, +act: {Bool.and(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph)) == True{} : Bool}, +not_parent: {M.HashHeight.is_eq(M.HashHeight{ahash, ah}, M.HashHeight{phash, ph}) == False{} : Bool}, +noncanon: {Bool.or(Nat.is_gt(ah, ph), Bool.not(M.Canon.matches(chain, ah, ahash))) == True{} : Bool}) -> {Laws.same_ack_outcome(M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, False{}, M.HashHeight{ahash, ah}), M.ErrNotCanonical{}) == True{} : Bool}:
  %Equal.sym(Bool, Bool.and(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph)), True{}, act) : {Laws.same_ack_outcome(Bool.pick(M.AckOutcome, _, M.AckReq.check_user.go(phash, ph, ss, chain, ahash, ah), M.AckOk{}), M.ErrNotCanonical{}) == True{} : Bool}
  %Equal.sym(Bool, Bool.and(Nat.is_eq(ahash, phash), Nat.is_eq(ah, ph)), False{}, not_parent) : {Laws.same_ack_outcome(Bool.pick(M.AckOutcome, _, M.AckOk{}, Bool.pick(M.AckOutcome, Nat.is_gt(ah, ph), M.ErrNotCanonical{}, Bool.pick(M.AckOutcome, M.Canon.matches(chain, ah, ahash), Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{}))), M.ErrNotCanonical{}) == True{} : Bool}
  check_user_noncanon_go(Nat.is_gt(ah, ph), M.Canon.matches(chain, ah, ahash), M.Sporks.all_enforced_active_at(ss, ph, ah), noncanon)

def Laws.ack_parent_fastpath_and_noncanonical_rejected(phash, ph, dp_id, ss, chain, ahash, ah, gt1, dp_on, not_parent, noncanon):
  +act = and_intro(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph), gt1, dp_on)
  +p1 = ack_parent_fastpath(phash, ph, dp_id, ss, chain, act)
  +p2 = ack_noncanon_rejected(phash, ph, dp_id, ss, chain, ahash, ah, act, not_parent, noncanon)
  and_intro(Laws.same_ack_outcome(M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, False{}, M.HashHeight{phash, ph}), M.AckOk{}), Laws.same_ack_outcome(M.AckReq.check(M.AckConfig{M.HashHeight{phash, ph}, dp_id, ss, chain}, False{}, M.HashHeight{ahash, ah}), M.ErrNotCanonical{}), p1, p2)

# Law 16: ack_spork_set_freshness_and_delayed_activation
def sporks_all_active_eq(+ss: +List<M.SporkRec>, +ph: Nat, +ack_h: Nat) -> {M.Sporks.all_enforced_active_at(ss, ph, ack_h) == Laws.spec_all_enforced_active_at(ss, ph, ack_h) : Bool}:
  match ss:
    case Nil{}:
      {==}
    case Con{M.SporkRec{id, act, enf_h, cache_h}, t}:
      +ih = sporks_all_active_eq(t, ph, ack_h)
      %ih : {Bool.and(Bool.pick(Bool, Bool.and(act, Nat.is_le(enf_h, ph)), Bool.and(Nat.is_gt(ack_h, 1n), Bool.and(act, Bool.and(Nat.is_le(cache_h, ack_h), Nat.is_le(enf_h, ack_h)))), True{}), M.Sporks.all_enforced_active_at(t, ph, ack_h)) == Bool.and(Bool.pick(Bool, Bool.and(act, Nat.is_le(enf_h, ph)), Bool.and(Nat.is_gt(ack_h, 1n), Bool.and(act, Bool.and(Nat.is_le(cache_h, ack_h), Nat.is_le(enf_h, ack_h)))), True{}), _) : Bool}
      {==}

def Laws.ack_spork_set_freshness_and_delayed_activation(phash, ph, dp_id, ss, chain, ahash, ah, gt1, dp_on, not_parent, in_hi, canon):
  +act = and_intro(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph), gt1, dp_on)
  +gt_f = le_to_gt_false(ah, ph, in_hi)
  %Equal.sym(Bool, Bool.and(Nat.is_gt(ph, 1n), M.Sporks.has_enforced(ss, dp_id, ph)), True{}, act) : {Bool.pick(M.AckOutcome, _, M.AckReq.check_user.go(phash, ph, ss, chain, ahash, ah), M.AckOk{}) == Bool.pick(M.AckOutcome, Laws.spec_all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}) : M.AckOutcome}
  %Equal.sym(Bool, Bool.and(Nat.is_eq(ahash, phash), Nat.is_eq(ah, ph)), False{}, not_parent) : {Bool.pick(M.AckOutcome, _, M.AckOk{}, Bool.pick(M.AckOutcome, Nat.is_gt(ah, ph), M.ErrNotCanonical{}, Bool.pick(M.AckOutcome, M.Canon.matches(chain, ah, ahash), Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{}))) == Bool.pick(M.AckOutcome, Laws.spec_all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}) : M.AckOutcome}
  %Equal.sym(Bool, Nat.is_gt(ah, ph), False{}, gt_f) : {Bool.pick(M.AckOutcome, _, M.ErrNotCanonical{}, Bool.pick(M.AckOutcome, M.Canon.matches(chain, ah, ahash), Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{})) == Bool.pick(M.AckOutcome, Laws.spec_all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}) : M.AckOutcome}
  %Equal.sym(Bool, M.Canon.matches(chain, ah, ahash), True{}, canon) : {Bool.pick(M.AckOutcome, _, Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{}) == Bool.pick(M.AckOutcome, Laws.spec_all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}) : M.AckOutcome}
  Equal.cong(Bool, M.AckOutcome, b => Bool.pick(M.AckOutcome, b, M.AckOk{}, M.ErrStaleSpork{}), M.Sporks.all_enforced_active_at(ss, ph, ah), Laws.spec_all_enforced_active_at(ss, ph, ah), sporks_all_active_eq(ss, ph, ah))

# Law 16: ack_monotonic_advance_reorg_and_filter_cuts
def canon_preserved_matches(+m1: Maybe<&2, Nat>, +m2: Maybe<&2, Nat>, +ahash: Nat, +ok1: {M.Canon.matches.go(m1, ahash) == True{} : Bool}, +eq12: {Laws.canon_prefix_eq.go(m1, m2) == True{} : Bool}) -> {M.Canon.matches.go(m2, ahash) == True{} : Bool}:
  match m1 m2:
    case None{} _:
      Empty.absurd({M.Canon.matches.go(m2, ahash) == True{} : Bool}, N.false_is_not_true(ok1))
    case Some{x} None{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(eq12))
    case Some{x} Some{y}:
      +xy = N.is_eq_sound(x, y, eq12)
      Equal.trans(Bool, Nat.is_eq(y, ahash), Nat.is_eq(x, ahash), True{}, Equal.cong(Nat, Bool, z => Nat.is_eq(z, ahash), y, x, Equal.sym(Nat, x, y, xy)), ok1)

def check_user_valid(+same_p: Bool, +phash: Nat, +ph: Nat, +ss: +List<M.SporkRec>, +chain: +List<M.CanonEntry>, +ahash: Nat, +ah: Nat, +canon: {M.Canon.matches(chain, ah, ahash) == True{} : Bool}, +in_hi: {Nat.is_le(ah, ph) == True{} : Bool}, +sporks_ok: {M.Sporks.all_enforced_active_at(ss, ph, ah) == True{} : Bool}) -> {Bool.pick(M.AckOutcome, same_p, M.AckOk{}, Bool.pick(M.AckOutcome, Nat.is_gt(ah, ph), M.ErrNotCanonical{}, Bool.pick(M.AckOutcome, M.Canon.matches(chain, ah, ahash), Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{}))) == M.AckOk{} : M.AckOutcome}:
  match same_p:
    case True{}:
      {==}
    case False{}:
      +gt_f = le_to_gt_false(ah, ph, in_hi)
      %Equal.sym(Bool, Nat.is_gt(ah, ph), False{}, gt_f) : {Bool.pick(M.AckOutcome, _, M.ErrNotCanonical{}, Bool.pick(M.AckOutcome, M.Canon.matches(chain, ah, ahash), Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{})) == M.AckOk{} : M.AckOutcome}
      %Equal.sym(Bool, M.Canon.matches(chain, ah, ahash), True{}, canon) : {Bool.pick(M.AckOutcome, _, Bool.pick(M.AckOutcome, M.Sporks.all_enforced_active_at(ss, ph, ah), M.AckOk{}, M.ErrStaleSpork{}), M.ErrNotCanonical{}) == M.AckOk{} : M.AckOutcome}
      %Equal.sym(Bool, M.Sporks.all_enforced_active_at(ss, ph, ah), True{}, sporks_ok) : {Bool.pick(M.AckOutcome, _, M.AckOk{}, M.ErrStaleSpork{}) == M.AckOk{} : M.AckOutcome}
      {==}

def ack_check_any_active(+act: Bool, +phash: Nat, +ph: Nat, +ss: +List<M.SporkRec>, +chain: +List<M.CanonEntry>, +ahash: Nat, +ah: Nat, +canon: {M.Canon.matches(chain, ah, ahash) == True{} : Bool}, +in_hi: {Nat.is_le(ah, ph) == True{} : Bool}, +sporks_ok: {M.Sporks.all_enforced_active_at(ss, ph, ah) == True{} : Bool}) -> {Bool.pick(M.AckOutcome, act, M.AckReq.check_user.go(phash, ph, ss, chain, ahash, ah), M.AckOk{}) == M.AckOk{} : M.AckOutcome}:
  match act:
    case False{}:
      {==}
    case True{}:
      check_user_valid(Bool.and(Nat.is_eq(ahash, phash), Nat.is_eq(ah, ph)), phash, ph, ss, chain, ahash, ah, canon, in_hi, sporks_ok)

def opt_cut_le(+m: Maybe<&2, Nat>, +bound: Nat) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{c}:
      Nat.is_le(c, bound)

def cuts_min_le_r_go(+lt: Bool, +a: Nat, +b: Nat, +bound: Nat, +elt: {Nat.is_lt(a, b) == lt : Bool}, +b_le: {Nat.is_le(b, bound) == True{} : Bool}) -> {Nat.is_le(Bool.pick(Nat, lt, a, b), bound) == True{} : Bool}:
  match lt:
    case True{}:
      lt_imp_le(a, bound, lt_le_trans(a, b, bound, elt, b_le))
    case False{}:
      b_le

def cuts_min_le_r(+a: Nat, +b: Nat, +bound: Nat, +b_le: {Nat.is_le(b, bound) == True{} : Bool}) -> {Nat.is_le(M.Cuts.min_nat(a, b), bound) == True{} : Bool}:
  cuts_min_le_r_go(Nat.is_lt(a, b), a, b, bound, {==}, b_le)

def cuts_record_preserves_le_go(+eq_aa: Bool, +eq_aaddr: Bool, +a: Nat, +ch: Nat, +t: +List<M.AddrCut>, +ins_a: Nat, +ins_h: Nat, +addr: Nat, +bound: Nat, +eh: {Nat.is_eq(a, ins_a) == eq_aa : Bool}, +ea: {Nat.is_eq(a, addr) == eq_aaddr : Bool}, +pre: {opt_cut_le(Bool.pick(Maybe<&2, Nat>, eq_aaddr, Some{ch}, M.Cuts.get(t, addr)), bound) == True{} : Bool}, ih: {opt_cut_le(M.Cuts.get(t, addr), bound) == True{} : Bool} -> {opt_cut_le(M.Cuts.get(M.Cuts.record(t, ins_a, ins_h), addr), bound) == True{} : Bool}) -> {opt_cut_le(M.Cuts.get(Bool.pick(+List<M.AddrCut>, eq_aa, Con{M.AddrCut{a, M.Cuts.min_nat(ins_h, ch)}, t}, Con{M.AddrCut{a, ch}, M.Cuts.record(t, ins_a, ins_h)}), addr), bound) == True{} : Bool}:
  match eq_aa eq_aaddr:
    case True{} True{}:
      %Equal.sym(Bool, Nat.is_eq(a, addr), True{}, ea) : {opt_cut_le(Bool.pick(Maybe<&2, Nat>, _, Some{M.Cuts.min_nat(ins_h, ch)}, M.Cuts.get(t, addr)), bound) == True{} : Bool}
      cuts_min_le_r(ins_h, ch, bound, pre)
    case True{} False{}:
      %Equal.sym(Bool, Nat.is_eq(a, addr), False{}, ea) : {opt_cut_le(Bool.pick(Maybe<&2, Nat>, _, Some{M.Cuts.min_nat(ins_h, ch)}, M.Cuts.get(t, addr)), bound) == True{} : Bool}
      pre
    case False{} True{}:
      %Equal.sym(Bool, Nat.is_eq(a, addr), True{}, ea) : {opt_cut_le(Bool.pick(Maybe<&2, Nat>, _, Some{ch}, M.Cuts.get(M.Cuts.record(t, ins_a, ins_h), addr)), bound) == True{} : Bool}
      pre
    case False{} False{}:
      %Equal.sym(Bool, Nat.is_eq(a, addr), False{}, ea) : {opt_cut_le(Bool.pick(Maybe<&2, Nat>, _, Some{ch}, M.Cuts.get(M.Cuts.record(t, ins_a, ins_h), addr)), bound) == True{} : Bool}
      ih(pre)

def cuts_record_preserves_le(+cs: +List<M.AddrCut>, +ins_a: Nat, +ins_h: Nat, +addr: Nat, +bound: Nat, +pre: {opt_cut_le(M.Cuts.get(cs, addr), bound) == True{} : Bool}) -> {opt_cut_le(M.Cuts.get(M.Cuts.record(cs, ins_a, ins_h), addr), bound) == True{} : Bool}:
  match cs:
    case Nil{}:
      Empty.absurd({opt_cut_le(M.Cuts.get(Con{M.AddrCut{ins_a, ins_h}, Nil{}}, addr), bound) == True{} : Bool}, N.false_is_not_true(pre))
    case Con{M.AddrCut{a, ch}, t}:
      cuts_record_preserves_le_go(Nat.is_eq(a, ins_a), Nat.is_eq(a, addr), a, ch, t, ins_a, ins_h, addr, bound, {==}, {==}, pre, p => cuts_record_preserves_le(t, ins_a, ins_h, addr, bound, p))

def find_cuts_pick(+ok: Bool, +cuts: +List<M.AddrCut>, +a: Nat, +h: Nat, +addr: Nat, +bound: Nat, +pre: {opt_cut_le(M.Cuts.get(cuts, addr), bound) == True{} : Bool}) -> {opt_cut_le(M.Cuts.get(Bool.pick(+List<M.AddrCut>, ok, cuts, M.Cuts.record(cuts, a, h)), addr), bound) == True{} : Bool}:
  match ok:
    case True{}:
      pre
    case False{}:
      cuts_record_preserves_le(cuts, a, h, addr, bound, pre)

def find_cuts_preserves_le(+cfg: M.AckConfig, +bs: +List<M.FilterBlock>, +cuts: +List<M.AddrCut>, +addr: Nat, +bound: Nat, +pre: {opt_cut_le(M.Cuts.get(cuts, addr), bound) == True{} : Bool}) -> {opt_cut_le(M.Cuts.get(M.AckReq.find_cuts(cfg, bs, cuts), addr), bound) == True{} : Bool}:
  match bs:
    case Nil{}:
      pre
    case Con{M.FilterBlock{a, h, emb, ack}, t}:
      +ok = M.AckOutcome.is_ok(M.AckReq.check(cfg, emb, ack))
      find_cuts_preserves_le(cfg, t, Bool.pick(+List<M.AddrCut>, ok, cuts, M.Cuts.record(cuts, a, h)), addr, bound, find_cuts_pick(ok, cuts, a, h, addr, bound, pre))

def keep_block_implies_lt(+cut: Maybe<&2, Nat>, +h: Nat, +bound: Nat, +le: {opt_cut_le(cut, bound) == True{} : Bool}, +kept: {M.AckReq.keep_block(cut, h) == True{} : Bool}) -> {Nat.is_lt(h, bound) == True{} : Bool}:
  match cut:
    case None{}:
      Empty.absurd({Nat.is_lt(h, bound) == True{} : Bool}, N.false_is_not_true(le))
    case Some{c}:
      lt_le_trans(h, c, bound, kept, le)

def apply_cuts_below_pick(+keep: Bool, +eq_a: Bool, +a: Nat, +h: Nat, +emb: Bool, +ack: M.HashHeight, +t: +List<M.FilterBlock>, +cuts: +List<M.AddrCut>, +addr: Nat, +bound: Nat, +ek: {M.AckReq.keep_block(M.Cuts.get(cuts, a), h) == keep : Bool}, +ea: {Nat.is_eq(a, addr) == eq_a : Bool}, +cut_le: {opt_cut_le(M.Cuts.get(cuts, addr), bound) == True{} : Bool}, +ih: {Laws.all_blocks_below_cut(M.AckReq.apply_cuts(t, cuts), addr, bound) == True{} : Bool}) -> {Laws.all_blocks_below_cut(Bool.pick(+List<M.FilterBlock>, keep, Con{M.FilterBlock{a, h, emb, ack}, M.AckReq.apply_cuts(t, cuts)}, M.AckReq.apply_cuts(t, cuts)), addr, bound) == True{} : Bool}:
  match keep eq_a:
    case False{} _:
      ih
    case True{} False{}:
      %Equal.sym(Bool, Nat.is_eq(a, addr), False{}, ea) : {Bool.and(Bool.pick(Bool, _, Nat.is_lt(h, bound), True{}), Laws.all_blocks_below_cut(M.AckReq.apply_cuts(t, cuts), addr, bound)) == True{} : Bool}
      ih
    case True{} True{}:
      +aeq = N.is_eq_sound(a, addr, ea)
      +kept_addr = Equal.trans(Bool, M.AckReq.keep_block(M.Cuts.get(cuts, addr), h), M.AckReq.keep_block(M.Cuts.get(cuts, a), h), True{}, Equal.cong(Nat, Bool, x => M.AckReq.keep_block(M.Cuts.get(cuts, x), h), addr, a, Equal.sym(Nat, a, addr, aeq)), ek)
      +h_lt = keep_block_implies_lt(M.Cuts.get(cuts, addr), h, bound, cut_le, kept_addr)
      %Equal.sym(Bool, Nat.is_eq(a, addr), True{}, ea) : {Bool.and(Bool.pick(Bool, _, Nat.is_lt(h, bound), True{}), Laws.all_blocks_below_cut(M.AckReq.apply_cuts(t, cuts), addr, bound)) == True{} : Bool}
      and_intro(Nat.is_lt(h, bound), Laws.all_blocks_below_cut(M.AckReq.apply_cuts(t, cuts), addr, bound), h_lt, ih)

def apply_cuts_below(+bs: +List<M.FilterBlock>, +cuts: +List<M.AddrCut>, +addr: Nat, +bound: Nat, +cut_le: {opt_cut_le(M.Cuts.get(cuts, addr), bound) == True{} : Bool}) -> {Laws.all_blocks_below_cut(M.AckReq.apply_cuts(bs, cuts), addr, bound) == True{} : Bool}:
  match bs:
    case Nil{}:
      {==}
    case Con{M.FilterBlock{a, h, emb, ack}, t}:
      apply_cuts_below_pick(M.AckReq.keep_block(M.Cuts.get(cuts, a), h), Nat.is_eq(a, addr), a, h, emb, ack, t, cuts, addr, bound, {==}, {==}, cut_le, apply_cuts_below(t, cuts, addr, bound, cut_le))

def Laws.ack_monotonic_advance_reorg_and_filter_cuts(phash2, ph2, dp_id, ss2, c1, c2, ahash, ah, bs, addr, cut_h, bad_ack, canon1, preserved, adv_hi, sporks_ok, bad_fails):
  +cfg2 = mk_cfg(M.HashHeight{phash2, ph2}, dp_id, ss2, c2)
  +canon2 = canon_preserved_matches(M.Canon.get(c1, ah), M.Canon.get(c2, ah), ahash, canon1, preserved)
  +chk_ok = ack_check_any_active(M.AckReq.is_active(cfg2), phash2, ph2, ss2, c2, ahash, ah, canon2, adv_hi, sporks_ok)
  +p1 = Equal.cong(M.AckOutcome, Bool, o => Laws.same_ack_outcome(o, M.AckOk{}), M.AckReq.check(cfg2, False{}, M.HashHeight{ahash, ah}), M.AckOk{}, chk_ok)
  +init_cut_eq = Equal.cong(Bool, +List<M.AddrCut>, ok => Bool.pick(+List<M.AddrCut>, ok, Nil{}, [M.AddrCut{addr, cut_h}]), M.AckOutcome.is_ok(M.AckReq.check(cfg2, False{}, bad_ack)), False{}, bad_fails)
  +init_cut_le = Equal.trans(Bool, opt_cut_le(M.Cuts.get([M.AddrCut{addr, cut_h}], addr), cut_h), Nat.is_le(cut_h, cut_h), True{}, Equal.cong(Bool, Bool, b => opt_cut_le(Bool.pick(Maybe<&2, Nat>, b, Some{cut_h}, None{}), cut_h), Nat.is_eq(addr, addr), True{}, N.is_eq_same(addr)), A.le_refl(cut_h))
  +final_cut_le = Equal.trans(Bool, opt_cut_le(M.Cuts.get(M.AckReq.find_cuts(cfg2, Con{M.FilterBlock{addr, cut_h, False{}, bad_ack}, bs}, Nil{}), addr), cut_h), opt_cut_le(M.Cuts.get(M.AckReq.find_cuts(cfg2, bs, [M.AddrCut{addr, cut_h}]), addr), cut_h), True{}, Equal.cong(+List<M.AddrCut>, Bool, cs => opt_cut_le(M.Cuts.get(M.AckReq.find_cuts(cfg2, bs, cs), addr), cut_h), Bool.pick(+List<M.AddrCut>, M.AckOutcome.is_ok(M.AckReq.check(cfg2, False{}, bad_ack)), Nil{}, [M.AddrCut{addr, cut_h}]), [M.AddrCut{addr, cut_h}], init_cut_eq), find_cuts_preserves_le(cfg2, bs, [M.AddrCut{addr, cut_h}], addr, cut_h, init_cut_le))
  +p2 = apply_cuts_below(Con{M.FilterBlock{addr, cut_h, False{}, bad_ack}, bs}, M.AckReq.find_cuts(cfg2, Con{M.FilterBlock{addr, cut_h, False{}, bad_ack}, bs}, Nil{}), addr, cut_h, final_cut_le)
  and_intro(Laws.same_ack_outcome(M.AckReq.check(cfg2, False{}, M.HashHeight{ahash, ah}), M.AckOk{}), Laws.all_blocks_below_cut(M.AckReq.filter(cfg2, Con{M.FilterBlock{addr, cut_h, False{}, bad_ack}, bs}), addr, cut_h), p1, p2)

# =============================================================================
# 4. Proofs for Laws 17-20 (uncommitted_count == 0 IBD Fast-Path & StableView)
# =============================================================================

# Law 17: uncommitted_count_invariant_preserved
def mgrs_del_nonempty_pick(+eq: Bool, +a: Nat, +p: M.AcctPool, +t: +List<M.AcctMgrEntry>, +addr: Nat, +p_ne: {Nat.is_gt(M.AcctPool.block_count(p), 0n) == True{} : Bool}, +ih: {M.Mgrs.all_nonempty(M.Mgrs.del(t, addr)) == True{} : Bool}) -> {M.Mgrs.all_nonempty(Bool.pick(+List<M.AcctMgrEntry>, eq, M.Mgrs.del(t, addr), Con{M.AcctMgrEntry{a, p}, M.Mgrs.del(t, addr)})) == True{} : Bool}:
  match eq:
    case True{}:
      ih
    case False{}:
      and_intro(Nat.is_gt(M.AcctPool.block_count(p), 0n), M.Mgrs.all_nonempty(M.Mgrs.del(t, addr)), p_ne, ih)

def mgrs_del_nonempty(+ms: +List<M.AcctMgrEntry>, +addr: Nat, +ne: {M.Mgrs.all_nonempty(ms) == True{} : Bool}) -> {M.Mgrs.all_nonempty(M.Mgrs.del(ms, addr)) == True{} : Bool}:
  match ms:
    case Nil{}:
      {==}
    case Con{M.AcctMgrEntry{a, p}, t}:
      +p_ne = and_true_l(Nat.is_gt(M.AcctPool.block_count(p), 0n), M.Mgrs.all_nonempty(t), ne)
      +t_ne = and_true_r(Nat.is_gt(M.AcctPool.block_count(p), 0n), M.Mgrs.all_nonempty(t), ne)
      mgrs_del_nonempty_pick(Nat.is_eq(a, addr), a, p, t, addr, p_ne, mgrs_del_nonempty(t, addr, t_ne))

def mgrs_put_nonempty_wf_pick(+gt: Bool, +rest: +List<M.AcctMgrEntry>, +addr: Nat, +p: M.AcctPool, +egt: {Nat.is_gt(M.AcctPool.block_count(p), 0n) == gt : Bool}, +rest_ne: {M.Mgrs.all_nonempty(rest) == True{} : Bool}) -> {M.Mgrs.all_nonempty(Bool.pick(+List<M.AcctMgrEntry>, gt, Con{M.AcctMgrEntry{addr, p}, rest}, rest)) == True{} : Bool}:
  match gt:
    case True{}:
      and_intro(Nat.is_gt(M.AcctPool.block_count(p), 0n), M.Mgrs.all_nonempty(rest), egt, rest_ne)
    case False{}:
      rest_ne

def mgrs_put_nonempty_wf(+ms: +List<M.AcctMgrEntry>, +addr: Nat, +p: M.AcctPool, +ne: {M.Mgrs.all_nonempty(ms) == True{} : Bool}) -> {M.Mgrs.all_nonempty(M.Mgrs.put_nonempty(ms, addr, p)) == True{} : Bool}:
  mgrs_put_nonempty_wf_pick(Nat.is_gt(M.AcctPool.block_count(p), 0n), M.Mgrs.del(ms, addr), addr, p, {==}, mgrs_del_nonempty(ms, addr, ne))

def rebuild_one_nonempty_pick(+ac: Bool, +addr: Nat, +rebased: M.AcctPool, +rest: +List<M.AcctMgrEntry>, +rest_ne: {M.Mgrs.all_nonempty(rest) == True{} : Bool}) -> {M.Mgrs.all_nonempty(Bool.pick(+List<M.AcctMgrEntry>, ac, rest, M.Mgrs.put_nonempty(rest, addr, rebased))) == True{} : Bool}:
  match ac:
    case True{}:
      rest_ne
    case False{}:
      mgrs_put_nonempty_wf(rest, addr, rebased, rest_ne)

def rebuild_one_nonempty(+addr: Nat, +p: M.AcctPool, +sa: M.StableAcct, +mom_h: Nat, +rest: +List<M.AcctMgrEntry>, +rest_ne: {M.Mgrs.all_nonempty(rest) == True{} : Bool}) -> {M.Mgrs.all_nonempty(M.PoolSystem.rebuild_one(addr, p, sa, mom_h, rest)) == True{} : Bool}:
  match sa:
    case M.StableAcct{_, nsh, _, nsb}:
      rebuild_one_nonempty_pick(Nat.is_le(M.AcctPool.frontier_h(p), nsh), addr, M.AcctPool.rebase(p, nsh, nsb, mom_h), rest, rest_ne)

def rebuild_mgrs_nonempty(+ms: +List<M.AcctMgrEntry>, +new_st: +List<M.StableAcct>, +mom_h: Nat) -> {M.Mgrs.all_nonempty(M.PoolSystem.rebuild_mgrs(ms, new_st, mom_h)) == True{} : Bool}:
  match ms:
    case Nil{}:
      {==}
    case Con{M.AcctMgrEntry{addr, p}, t}:
      rebuild_one_nonempty(addr, p, M.StableMap.get(new_st, addr), mom_h, M.PoolSystem.rebuild_mgrs(t, new_st, mom_h), rebuild_mgrs_nonempty(t, new_st, mom_h))

def restore_snapshot_wf(+after: M.PoolSystem, +snap_ms: +List<M.AcctMgrEntry>, +snap_cnt: Nat, +wf: {Bool.and(Nat.is_eq(snap_cnt, M.Mgrs.count_blocks(snap_ms)), M.Mgrs.all_nonempty(snap_ms)) == True{} : Bool}) -> {M.PoolSystem.well_formed(M.PoolSystem.restore_snapshot(after, snap_ms, snap_cnt)) == True{} : Bool}:
  match after:
    case M.PoolSystem{st, _, _, mfh}:
      wf

def commit_slow_wf(+ps: M.PoolSystem, +ups: +List<M.MomUpdate>, +mom_h: Nat, +ok: Bool, +wf: {M.PoolSystem.well_formed(ps) == True{} : Bool}) -> {M.PoolSystem.well_formed(M.PoolSystem.commit_momentum_slow(ps, ups, mom_h, ok)) == True{} : Bool}:
  match ps ok:
    case M.PoolSystem{st, ms, cnt, mfh} False{}:
      restore_snapshot_wf(M.PoolSystem.force_add_all(ups, M.PoolSystem{st, ms, cnt, mfh}), ms, cnt, wf)
    case M.PoolSystem{st, ms, cnt, mfh} True{}:
      +after_force = M.PoolSystem.force_add_all(ups, M.PoolSystem{st, ms, cnt, mfh})
      +new_st = M.StableMap.apply_updates(ups, st)
      +new_ms = M.PoolSystem.rebuild_mgrs(M.PoolSystem.managers_of(after_force), new_st, mom_h)
      and_intro(Nat.is_eq(M.Mgrs.count_blocks(new_ms), M.Mgrs.count_blocks(new_ms)), M.Mgrs.all_nonempty(new_ms), N.is_eq_same(M.Mgrs.count_blocks(new_ms)), rebuild_mgrs_nonempty(M.PoolSystem.managers_of(after_force), new_st, mom_h))

def commit_fast_ibd_wf(+ps: M.PoolSystem, +ups: +List<M.MomUpdate>, +mom_h: Nat, +ok: Bool, +wf: {M.PoolSystem.well_formed(ps) == True{} : Bool}) -> {M.PoolSystem.well_formed(M.PoolSystem.commit_momentum_fast.ibd(ps, ups, mom_h, ok)) == True{} : Bool}:
  match ps ok:
    case M.PoolSystem{st, ms, cnt, mfh} False{}:
      wf
    case M.PoolSystem{st, ms, cnt, mfh} True{}:
      {==}

def commit_fast_wf_pick(+z: Bool, +ps: M.PoolSystem, +ups: +List<M.MomUpdate>, +mom_h: Nat, +ok: Bool, +wf: {M.PoolSystem.well_formed(ps) == True{} : Bool}) -> {M.PoolSystem.well_formed(Bool.pick(M.PoolSystem, z, M.PoolSystem.commit_momentum_fast.ibd(ps, ups, mom_h, ok), M.PoolSystem.commit_momentum_slow(ps, ups, mom_h, ok))) == True{} : Bool}:
  match z:
    case True{}:
      commit_fast_ibd_wf(ps, ups, mom_h, ok, wf)
    case False{}:
      commit_slow_wf(ps, ups, mom_h, ok, wf)

def sys_apply_wf(+ps: M.PoolSystem, +act: M.SysAction, +wf: {M.PoolSystem.well_formed(ps) == True{} : Bool}) -> {M.PoolSystem.well_formed(M.PoolSystem.apply_action(ps, act)) == True{} : Bool}:
  match ps act:
    case M.PoolSystem{st, ms, cnt, mfh} M.SAInsert{addr, b, force}:
      +ne = and_true_r(Nat.is_eq(cnt, M.Mgrs.count_blocks(ms)), M.Mgrs.all_nonempty(ms), wf)
      +cur = M.PoolSystem.lookup_or_stable(st, ms, addr)
      +next = M.PoolStepOut.pool(M.AcctPool.insert(cur, b, force))
      +ms2 = M.Mgrs.put_nonempty(ms, addr, next)
      and_intro(Nat.is_eq(M.Mgrs.count_blocks(ms2), M.Mgrs.count_blocks(ms2)), M.Mgrs.all_nonempty(ms2), N.is_eq_same(M.Mgrs.count_blocks(ms2)), mgrs_put_nonempty_wf(ms, addr, next, ne))
    case M.PoolSystem{st, ms, cnt, mfh} M.SAPop{addr}:
      +ne = and_true_r(Nat.is_eq(cnt, M.Mgrs.count_blocks(ms)), M.Mgrs.all_nonempty(ms), wf)
      +cur = M.PoolSystem.lookup_or_stable(st, ms, addr)
      +next = M.AcctPool.pop(cur)
      +ms2 = M.Mgrs.put_nonempty(ms, addr, next)
      and_intro(Nat.is_eq(M.Mgrs.count_blocks(ms2), M.Mgrs.count_blocks(ms2)), M.Mgrs.all_nonempty(ms2), N.is_eq_same(M.Mgrs.count_blocks(ms2)), mgrs_put_nonempty_wf(ms, addr, next, ne))
    case M.PoolSystem{st, ms, cnt, mfh} M.SACommit{ups, mh, ok}:
      commit_fast_wf_pick(Nat.is_eq(cnt, 0n), M.PoolSystem{st, ms, cnt, mfh}, ups, mh, ok, wf)

def Laws.uncommitted_count_invariant_preserved(acts, ps, wf):
  match acts:
    case Nil{}:
      wf
    case Con{a, t}:
      Laws.uncommitted_count_invariant_preserved(t, M.PoolSystem.apply_action(ps, a), sys_apply_wf(ps, a, wf))

# Law 18: ibd_fast_path_commit_equiv_slow
def split_all_end_le(+sp: M.SplitRes, +h: Nat) -> Bool:
  match sp:
    case M.SplitMiss{}:
      True{}
    case M.SplitFound{above, _, kept}:
      Bool.and(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h))

def split_cons_all_end_le(+b: M.PoolBatch, +r: M.SplitRes, +h: Nat, +eb: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +er: {split_all_end_le(r, h) == True{} : Bool}) -> {split_all_end_le(M.Batches.split_cons(b, r), h) == True{} : Bool}:
  match r:
    case M.SplitMiss{}:
      {==}
    case M.SplitFound{above, comp, kept}:
      +ea = and_true_l(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h), er)
      +ek = and_true_r(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h), er)
      and_intro(M.Batches.all_end_le(Con{b, above}, h), M.Batches.all_end_le(kept, h), and_intro(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(above, h), eb, ea), ek)

def split_at_all_end_le_pick(+eq: Bool, +b: M.PoolBatch, +t: +List<M.PoolBatch>, +target_h: Nat, +h: Nat, +eb: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +et: {M.Batches.all_end_le(t, h) == True{} : Bool}, +ih: {split_all_end_le(M.Batches.split_at(t, target_h), h) == True{} : Bool}) -> {split_all_end_le(Bool.pick(M.SplitRes, eq, M.SplitFound{Nil{}, b, t}, M.Batches.split_cons(b, M.Batches.split_at(t, target_h))), h) == True{} : Bool}:
  match eq:
    case True{}:
      et
    case False{}:
      split_cons_all_end_le(b, M.Batches.split_at(t, target_h), h, eb, ih)

def split_at_all_end_le(+bs: +List<M.PoolBatch>, +target_h: Nat, +h: Nat, +le: {M.Batches.all_end_le(bs, h) == True{} : Bool}) -> {split_all_end_le(M.Batches.split_at(bs, target_h), h) == True{} : Bool}:
  match bs:
    case Nil{}:
      {==}
    case Con{b, t}:
      +eb = and_true_l(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), le)
      +et = and_true_r(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), le)
      split_at_all_end_le_pick(Nat.is_eq(M.Batch.prev_h(b), target_h), b, t, target_h, h, eb, et, split_at_all_end_le(t, target_h, h, et))

def readd_kept_all_end_le_pick(+ok: Bool, +later: M.PoolBatch, +t: +List<M.PoolBatch>, +sh: Nat, +sb: Nat, +cur_bs: +List<M.PoolBatch>, +h: Nat, +cur_le: {M.Batches.all_end_le(cur_bs, h) == True{} : Bool}, +ih: {M.Batches.all_end_le(M.Batches.readd_kept(t, sh, sb, Con{later, cur_bs}), h) == True{} : Bool}) -> {M.Batches.all_end_le(Bool.pick(+List<M.PoolBatch>, ok, M.Batches.readd_kept(t, sh, sb, Con{later, cur_bs}), cur_bs), h) == True{} : Bool}:
  match ok:
    case True{}:
      ih
    case False{}:
      cur_le

def readd_kept_all_end_le(+asc: +List<M.PoolBatch>, +sh: Nat, +sb: Nat, +cur_bs: +List<M.PoolBatch>, +h: Nat, +asc_le: {M.Batches.all_end_le(asc, h) == True{} : Bool}, +cur_le: {M.Batches.all_end_le(cur_bs, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.Batches.readd_kept(asc, sh, sb, cur_bs), h) == True{} : Bool}:
  match asc:
    case Nil{}:
      cur_le
    case Con{later, t}:
      +el = and_true_l(Nat.is_le(M.Batch.end_h(later), h), M.Batches.all_end_le(t, h), asc_le)
      +et = and_true_r(Nat.is_le(M.Batch.end_h(later), h), M.Batches.all_end_le(t, h), asc_le)
      +ih = readd_kept_all_end_le(t, sh, sb, Con{later, cur_bs}, h, et, and_intro(Nat.is_le(M.Batch.end_h(later), h), M.Batches.all_end_le(cur_bs, h), el, cur_le))
      readd_kept_all_end_le_pick(Bool.and(M.Batch.well_formed(later), Bool.and(Nat.is_eq(M.Batch.prev_h(later), M.Batches.frontier_h(cur_bs, sh)), Nat.is_le(Nat.add(M.Batch.spend(later), M.Batches.spend(cur_bs)), sb))), later, t, sh, sb, cur_bs, h, cur_le, ih)

def try_push_all_end_le_pick(+fits: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +kept_le: {M.Batches.all_end_le(kept, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, Con{b, kept}}}, M.PoolRefused{orig}))), h) == True{} : Bool}:
  match fits:
    case True{}:
      and_intro(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(kept, h), b_ok, kept_le)
    case False{}:
      orig_le

def try_replace_keep_all_end_le_pick(+fits: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +above_le: {M.Batches.all_end_le(above, h) == True{} : Bool}, +kept_le: {M.Batches.all_end_le(kept, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, fits, M.PoolOk{M.AcctPool{sh, sb, M.Batches.readd_kept(M.Batches.rev(above, Nil{}), sh, sb, Con{b, kept})}}, M.PoolRefused{orig}))), h) == True{} : Bool}:
  match fits:
    case True{}:
      readd_kept_all_end_le(M.Batches.rev(above, Nil{}), sh, sb, Con{b, kept}, h, batches_rev_all_end_le(above, Nil{}, h, above_le, {==}), and_intro(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(kept, h), b_ok, kept_le))
    case False{}:
      orig_le

def append_all_end_le(+xs: +List<M.PoolBatch>, +ys: +List<M.PoolBatch>, +h: Nat, +xs_le: {M.Batches.all_end_le(xs, h) == True{} : Bool}, +ys_le: {M.Batches.all_end_le(ys, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.Batches.append(xs, ys), h) == True{} : Bool}:
  match xs:
    case Nil{}:
      ys_le
    case Con{b, t}:
      and_intro(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(M.Batches.append(t, ys), h), and_true_l(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), xs_le), append_all_end_le(t, ys, h, and_true_r(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(t, h), xs_le), ys_le))

def insert_repeat_all_end_le_pick(+corrects: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +sp_le: {Bool.and(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h)) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, corrects, M.PoolOk{M.AcctPool{sh, sb, M.Batches.append(above, Con{b, kept})}}, M.PoolRefused{orig}))), h) == True{} : Bool}:
  match corrects:
    case False{}:
      orig_le
    case True{}:
      +above_le = and_true_l(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h), sp_le)
      +kept_le = and_true_r(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h), sp_le)
      append_all_end_le(above, Con{b, kept}, h, above_le, and_intro(Nat.is_le(M.Batch.end_h(b), h), M.Batches.all_end_le(kept, h), b_ok, kept_le))

def insert_repeat_all_end_le(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +sp_le: {split_all_end_le(sp, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp))), h) == True{} : Bool}:
  match force sp:
    case True{} _:
      orig_le
    case False{} M.SplitMiss{}:
      orig_le
    case False{} M.SplitFound{above, comp, kept}:
      insert_repeat_all_end_le_pick(M.Batch.corrects_plasma(b, comp), orig, sh, sb, above, kept, b, h, orig_le, b_ok, sp_le)

def insert_replace_all_end_le_pick(+same_id: Bool, +noop: Bool, +prio: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +above: +List<M.PoolBatch>, +comp: M.PoolBatch, +kept: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +above_le: {M.Batches.all_end_le(above, h) == True{} : Bool}, +kept_le: {M.Batches.all_end_le(kept, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, same_id, Bool.pick(M.PoolStepOut, noop, M.AcctPool.insert_repeat(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}), M.AcctPool.try_replace_keep(orig, sh, sb, above, kept, b)), Bool.pick(M.PoolStepOut, prio, M.AcctPool.try_push(orig, sh, sb, kept, b), M.PoolRefused{orig})))), h) == True{} : Bool}:
  match same_id noop prio:
    case True{} True{} _:
      insert_repeat_all_end_le(orig, sh, sb, b, force, M.SplitFound{above, comp, kept}, h, orig_le, b_ok, and_intro(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h), above_le, kept_le))
    case True{} False{} _:
      try_replace_keep_all_end_le_pick(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb), orig, sh, sb, above, kept, b, h, orig_le, b_ok, above_le, kept_le)
    case False{} _ True{}:
      try_push_all_end_le_pick(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(kept)), sb), orig, sh, sb, kept, b, h, orig_le, b_ok, kept_le)
    case False{} _ False{}:
      orig_le

def insert_replace_all_end_le_split(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +sp_le: {split_all_end_le(sp, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp))), h) == True{} : Bool}:
  match sp:
    case M.SplitMiss{}:
      orig_le
    case M.SplitFound{above, comp, kept}:
      +ea = and_true_l(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h), sp_le)
      +ek = and_true_r(M.Batches.all_end_le(above, h), M.Batches.all_end_le(kept, h), sp_le)
      insert_replace_all_end_le_pick(M.Batch.same_id(b, comp), Bool.or(Bool.not(force), M.Batch.same_bytes(b, comp)), Bool.and(Bool.or(force, Bool.not(M.Batch.is_immutable(comp))), M.Pool.priority_ok(b, comp, force)), orig, sh, sb, above, comp, kept, b, force, h, orig_le, b_ok, ea, ek)

def insert_replace_all_end_le_dup(+dup: Bool, +orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +sp_le: {split_all_end_le(sp, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, dup, M.AcctPool.insert_repeat(orig, sh, sb, b, force, sp), M.AcctPool.insert_replace.split(orig, sh, sb, bs, b, force, sp)))), h) == True{} : Bool}:
  match dup:
    case True{}:
      insert_repeat_all_end_le(orig, sh, sb, b, force, sp, h, orig_le, b_ok, sp_le)
    case False{}:
      insert_replace_all_end_le_split(orig, sh, sb, bs, b, force, sp, h, orig_le, b_ok, sp_le)

def insert_replace_all_end_le(+orig: M.AcctPool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +sp: M.SplitRes, +h: Nat, +orig_le: {M.Batches.all_end_le(M.AcctPool.batches_of(orig), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}, +sp_le: {split_all_end_le(sp, h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(M.AcctPool.insert_replace(orig, sh, sb, bs, b, force, sp))), h) == True{} : Bool}:
  insert_replace_all_end_le_dup(M.AcctPool.is_pending_dup_noop(bs, b, force), orig, sh, sb, bs, b, force, sp, h, orig_le, b_ok, sp_le)

def insert_valid_all_end_le_pick(+too_old: Bool, +is_ff: Bool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +h: Nat, +bs_le: {M.Batches.all_end_le(bs, h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, too_old, M.PoolRefused{M.AcctPool{sh, sb, bs}}, Bool.pick(M.PoolStepOut, is_ff, M.AcctPool.try_push(M.AcctPool{sh, sb, bs}, sh, sb, bs, b), M.AcctPool.insert_replace(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b))))))), h) == True{} : Bool}:
  match too_old is_ff:
    case True{} _:
      bs_le
    case False{} True{}:
      try_push_all_end_le_pick(Nat.is_le(Nat.add(M.Batch.spend(b), M.Batches.spend(bs)), sb), M.AcctPool{sh, sb, bs}, sh, sb, bs, b, h, bs_le, b_ok, bs_le)
    case False{} False{}:
      insert_replace_all_end_le(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force, M.Batches.split_at(bs, M.Batch.prev_h(b)), h, bs_le, b_ok, split_at_all_end_le(bs, M.Batch.prev_h(b), h, bs_le))

def insert_all_end_le_pick(+wf: Bool, +sh: Nat, +sb: Nat, +bs: +List<M.PoolBatch>, +b: M.PoolBatch, +force: Bool, +h: Nat, +bs_le: {M.Batches.all_end_le(bs, h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(Bool.pick(M.PoolStepOut, wf, M.AcctPool.insert_valid(M.AcctPool{sh, sb, bs}, sh, sb, bs, b, force), M.PoolRefused{M.AcctPool{sh, sb, bs}}))), h) == True{} : Bool}:
  match wf:
    case False{}:
      bs_le
    case True{}:
      insert_valid_all_end_le_pick(Nat.is_lt(M.Batch.prev_h(b), sh), Nat.is_eq(M.Batch.prev_h(b), M.Batches.frontier_h(bs, sh)), sh, sb, bs, b, force, h, bs_le, b_ok)

def insert_all_end_le(+ap: M.AcctPool, +b: M.PoolBatch, +force: Bool, +h: Nat, +ap_le: {M.Batches.all_end_le(M.AcctPool.batches_of(ap), h) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), h) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolStepOut.pool(M.AcctPool.insert(ap, b, force))), h) == True{} : Bool}:
  match ap:
    case M.AcctPool{sh, sb, bs}:
      insert_all_end_le_pick(M.Batch.well_formed(b), sh, sb, bs, b, force, h, ap_le, b_ok)

def mgrs_del_batches_conf_pick(+eq: Bool, +a: Nat, +p: M.AcctPool, +t: +List<M.AcctMgrEntry>, +addr: Nat, +st: +List<M.StableAcct>, +p_ok: {M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))) == True{} : Bool}, +ih: {M.Mgrs.all_batches_confirmed_by(M.Mgrs.del(t, addr), st) == True{} : Bool}) -> {M.Mgrs.all_batches_confirmed_by(Bool.pick(+List<M.AcctMgrEntry>, eq, M.Mgrs.del(t, addr), Con{M.AcctMgrEntry{a, p}, M.Mgrs.del(t, addr)}), st) == True{} : Bool}:
  match eq:
    case True{}:
      ih
    case False{}:
      and_intro(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))), M.Mgrs.all_batches_confirmed_by(M.Mgrs.del(t, addr), st), p_ok, ih)

def mgrs_del_batches_conf(+ms: +List<M.AcctMgrEntry>, +addr: Nat, +st: +List<M.StableAcct>, +mc: {M.Mgrs.all_batches_confirmed_by(ms, st) == True{} : Bool}) -> {M.Mgrs.all_batches_confirmed_by(M.Mgrs.del(ms, addr), st) == True{} : Bool}:
  match ms:
    case Nil{}:
      {==}
    case Con{M.AcctMgrEntry{a, p}, t}:
      +p_ok = and_true_l(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))), M.Mgrs.all_batches_confirmed_by(t, st), mc)
      +t_ok = and_true_r(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))), M.Mgrs.all_batches_confirmed_by(t, st), mc)
      mgrs_del_batches_conf_pick(Nat.is_eq(a, addr), a, p, t, addr, st, p_ok, mgrs_del_batches_conf(t, addr, st, t_ok))

def opt_pool_batches_conf(+m: Maybe<&2, M.AcctPool>, +st: +List<M.StableAcct>, +addr: Nat) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{p}:
      M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, addr)))

def mgrs_get_batches_conf_pick(+eq: Bool, +a: Nat, +p: M.AcctPool, +t: +List<M.AcctMgrEntry>, +addr: Nat, +st: +List<M.StableAcct>, +ee: {Nat.is_eq(a, addr) == eq : Bool}, +p_ok: {M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))) == True{} : Bool}, +ih: {opt_pool_batches_conf(M.Mgrs.get(t, addr), st, addr) == True{} : Bool}) -> {opt_pool_batches_conf(Bool.pick(Maybe<&2, M.AcctPool>, eq, Some{p}, M.Mgrs.get(t, addr)), st, addr) == True{} : Bool}:
  match eq:
    case True{}:
      +aeq = N.is_eq_sound(a, addr, ee)
      Equal.trans(Bool, M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, addr))), M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))), True{}, Equal.cong(Nat, Bool, x => M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, x))), addr, a, Equal.sym(Nat, a, addr, aeq)), p_ok)
    case False{}:
      ih

def mgrs_get_batches_conf(+ms: +List<M.AcctMgrEntry>, +addr: Nat, +st: +List<M.StableAcct>, +mc: {M.Mgrs.all_batches_confirmed_by(ms, st) == True{} : Bool}) -> {opt_pool_batches_conf(M.Mgrs.get(ms, addr), st, addr) == True{} : Bool}:
  match ms:
    case Nil{}:
      {==}
    case Con{M.AcctMgrEntry{a, p}, t}:
      +p_ok = and_true_l(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))), M.Mgrs.all_batches_confirmed_by(t, st), mc)
      +t_ok = and_true_r(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, a))), M.Mgrs.all_batches_confirmed_by(t, st), mc)
      mgrs_get_batches_conf_pick(Nat.is_eq(a, addr), a, p, t, addr, st, {==}, p_ok, mgrs_get_batches_conf(t, addr, st, t_ok))

def lookup_or_stable_batches_conf(+m: Maybe<&2, M.AcctPool>, +sa: M.StableAcct, +st: +List<M.StableAcct>, +addr: Nat, +ok: {opt_pool_batches_conf(m, st, addr) == True{} : Bool}) -> {M.Batches.all_end_le(M.AcctPool.batches_of(M.PoolSystem.lookup_or_stable.go(m, sa)), M.StableAcct.height_of(M.StableMap.get(st, addr))) == True{} : Bool}:
  match m sa:
    case Some{p} _:
      ok
    case None{} M.StableAcct{_, sh, _, sb}:
      {==}

def put_nonempty_batches_conf_pick(+gt: Bool, +rest: +List<M.AcctMgrEntry>, +addr: Nat, +p: M.AcctPool, +st: +List<M.StableAcct>, +rest_c: {M.Mgrs.all_batches_confirmed_by(rest, st) == True{} : Bool}, +p_c: {M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, addr))) == True{} : Bool}) -> {M.Mgrs.all_batches_confirmed_by(Bool.pick(+List<M.AcctMgrEntry>, gt, Con{M.AcctMgrEntry{addr, p}, rest}, rest), st) == True{} : Bool}:
  match gt:
    case False{}:
      rest_c
    case True{}:
      and_intro(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(st, addr))), M.Mgrs.all_batches_confirmed_by(rest, st), p_c, rest_c)

def sys_insert_preserves_batches_conf(+ps: M.PoolSystem, +addr: Nat, +b: M.PoolBatch, +force: Bool, +new_st: +List<M.StableAcct>, +mc: {M.Mgrs.all_batches_confirmed_by(M.PoolSystem.managers_of(ps), new_st) == True{} : Bool}, +b_ok: {Nat.is_le(M.Batch.end_h(b), M.StableAcct.height_of(M.StableMap.get(new_st, addr))) == True{} : Bool}) -> {M.Mgrs.all_batches_confirmed_by(M.PoolSystem.managers_of(M.PoolSystem.insert(ps, addr, b, force)), new_st) == True{} : Bool}:
  match ps:
    case M.PoolSystem{st, ms, cnt, mfh}:
      +cur = M.PoolSystem.lookup_or_stable(st, ms, addr)
      +cur_le = lookup_or_stable_batches_conf(M.Mgrs.get(ms, addr), M.StableMap.get(st, addr), new_st, addr, mgrs_get_batches_conf(ms, addr, new_st, mc))
      +next = M.PoolStepOut.pool(M.AcctPool.insert(cur, b, force))
      +next_le = insert_all_end_le(cur, b, force, M.StableAcct.height_of(M.StableMap.get(new_st, addr)), cur_le, b_ok)
      put_nonempty_batches_conf_pick(Nat.is_gt(M.AcctPool.block_count(next), 0n), M.Mgrs.del(ms, addr), addr, next, new_st, mgrs_del_batches_conf(ms, addr, new_st, mc), next_le)

def force_add_all_batches_conf(+ups: +List<M.MomUpdate>, +ps: M.PoolSystem, +new_st: +List<M.StableAcct>, +mc: {M.Mgrs.all_batches_confirmed_by(M.PoolSystem.managers_of(ps), new_st) == True{} : Bool}, +uc: {M.Updates.confirmed_by(ups, new_st) == True{} : Bool}) -> {M.Mgrs.all_batches_confirmed_by(M.PoolSystem.managers_of(M.PoolSystem.force_add_all(ups, ps)), new_st) == True{} : Bool}:
  match ups:
    case Nil{}:
      mc
    case Con{M.MomUpdate{addr, _, _, _, b}, t}:
      +b_ok = and_true_l(Nat.is_le(M.Batch.end_h(b), M.StableAcct.height_of(M.StableMap.get(new_st, addr))), M.Updates.confirmed_by(t, new_st), uc)
      +t_ok = and_true_r(Nat.is_le(M.Batch.end_h(b), M.StableAcct.height_of(M.StableMap.get(new_st, addr))), M.Updates.confirmed_by(t, new_st), uc)
      force_add_all_batches_conf(t, M.PoolSystem.insert(ps, addr, b, True{}), new_st, sys_insert_preserves_batches_conf(ps, addr, b, True{}, new_st, mc, b_ok), t_ok)

def sys_insert_preserves_nonempty(+ps: M.PoolSystem, +addr: Nat, +b: M.PoolBatch, +force: Bool, +ne: {M.Mgrs.all_nonempty(M.PoolSystem.managers_of(ps)) == True{} : Bool}) -> {M.Mgrs.all_nonempty(M.PoolSystem.managers_of(M.PoolSystem.insert(ps, addr, b, force))) == True{} : Bool}:
  match ps:
    case M.PoolSystem{st, ms, cnt, mfh}:
      +cur = M.PoolSystem.lookup_or_stable(st, ms, addr)
      +next = M.PoolStepOut.pool(M.AcctPool.insert(cur, b, force))
      mgrs_put_nonempty_wf(ms, addr, next, ne)

def force_add_all_nonempty(+ups: +List<M.MomUpdate>, +ps: M.PoolSystem, +ne: {M.Mgrs.all_nonempty(M.PoolSystem.managers_of(ps)) == True{} : Bool}) -> {M.Mgrs.all_nonempty(M.PoolSystem.managers_of(M.PoolSystem.force_add_all(ups, ps))) == True{} : Bool}:
  match ups:
    case Nil{}:
      ne
    case Con{M.MomUpdate{addr, _, _, _, b}, t}:
      force_add_all_nonempty(t, M.PoolSystem.insert(ps, addr, b, True{}), sys_insert_preserves_nonempty(ps, addr, b, True{}, ne))

def nonempty_all_end_le_imp_frontier_le(+p: M.AcctPool, +h: Nat, +ne: {Nat.is_gt(M.AcctPool.block_count(p), 0n) == True{} : Bool}, +le: {M.Batches.all_end_le(M.AcctPool.batches_of(p), h) == True{} : Bool}) -> {Nat.is_le(M.AcctPool.frontier_h(p), h) == True{} : Bool}:
  match p:
    case M.AcctPool{sh, sb, Nil{}}:
      Empty.absurd({Nat.is_le(sh, h) == True{} : Bool}, N.false_is_not_true(ne))
    case M.AcctPool{sh, sb, Con{top, rest}}:
      and_true_l(Nat.is_le(M.Batch.end_h(top), h), M.Batches.all_end_le(rest, h), le)

def rebuild_one_confirmed(+addr: Nat, +p: M.AcctPool, +sa: M.StableAcct, +mom_h: Nat, +rest: +List<M.AcctMgrEntry>, +le: {Nat.is_le(M.AcctPool.frontier_h(p), M.StableAcct.height_of(sa)) == True{} : Bool}) -> {M.PoolSystem.rebuild_one(addr, p, sa, mom_h, rest) == rest : +List<M.AcctMgrEntry>}:
  match sa:
    case M.StableAcct{_, nsh, _, nsb}:
      %Equal.sym(Bool, Nat.is_le(M.AcctPool.frontier_h(p), nsh), True{}, le) : {Bool.pick(+List<M.AcctMgrEntry>, _, rest, M.Mgrs.put_nonempty(rest, addr, M.AcctPool.rebase(p, nsh, nsb, mom_h))) == rest : +List<M.AcctMgrEntry>}
      {==}

def rebuild_mgrs_all_confirmed_nil(+ms: +List<M.AcctMgrEntry>, +new_st: +List<M.StableAcct>, +mom_h: Nat, +mc: {M.Mgrs.all_batches_confirmed_by(ms, new_st) == True{} : Bool}, +ne: {M.Mgrs.all_nonempty(ms) == True{} : Bool}) -> {M.PoolSystem.rebuild_mgrs(ms, new_st, mom_h) == Nil{} : +List<M.AcctMgrEntry>}:
  match ms:
    case Nil{}:
      {==}
    case Con{M.AcctMgrEntry{addr, p}, t}:
      +p_bc = and_true_l(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(new_st, addr))), M.Mgrs.all_batches_confirmed_by(t, new_st), mc)
      +t_bc = and_true_r(M.Batches.all_end_le(M.AcctPool.batches_of(p), M.StableAcct.height_of(M.StableMap.get(new_st, addr))), M.Mgrs.all_batches_confirmed_by(t, new_st), mc)
      +p_ne = and_true_l(Nat.is_gt(M.AcctPool.block_count(p), 0n), M.Mgrs.all_nonempty(t), ne)
      +t_ne = and_true_r(Nat.is_gt(M.AcctPool.block_count(p), 0n), M.Mgrs.all_nonempty(t), ne)
      +p_ok = nonempty_all_end_le_imp_frontier_le(p, M.StableAcct.height_of(M.StableMap.get(new_st, addr)), p_ne, p_bc)
      Equal.trans(+List<M.AcctMgrEntry>, M.PoolSystem.rebuild_one(addr, p, M.StableMap.get(new_st, addr), mom_h, M.PoolSystem.rebuild_mgrs(t, new_st, mom_h)), M.PoolSystem.rebuild_mgrs(t, new_st, mom_h), Nil{}, rebuild_one_confirmed(addr, p, M.StableMap.get(new_st, addr), mom_h, M.PoolSystem.rebuild_mgrs(t, new_st, mom_h), p_ok), rebuild_mgrs_all_confirmed_nil(t, new_st, mom_h, t_bc, t_ne))

def Laws.ibd_fast_path_commit_equiv_slow(st, mfh, ups, mom_h, conf):
  +new_st = M.StableMap.apply_updates(ups, st)
  +after_force = M.PoolSystem.force_add_all(ups, M.PoolSystem{st, Nil{}, 0n, mfh})
  +mc = force_add_all_batches_conf(ups, M.PoolSystem{st, Nil{}, 0n, mfh}, new_st, {==}, conf)
  +ne = force_add_all_nonempty(ups, M.PoolSystem{st, Nil{}, 0n, mfh}, {==})
  +ms_nil = rebuild_mgrs_all_confirmed_nil(M.PoolSystem.managers_of(after_force), new_st, mom_h, mc, ne)
  %Equal.sym(+List<M.AcctMgrEntry>, M.PoolSystem.rebuild_mgrs(M.PoolSystem.managers_of(after_force), new_st, mom_h), Nil{}, ms_nil) : {M.PoolSystem{new_st, Nil{}, 0n, mom_h} == M.PoolSystem{new_st, _, M.Mgrs.count_blocks(_), mom_h} : M.PoolSystem}
  {==}

# Law 19: ibd_fast_path_failed_commit_equiv_slow
def force_add_all_restore(+ups: +List<M.MomUpdate>, +st: +List<M.StableAcct>, +ms: +List<M.AcctMgrEntry>, +cnt: Nat, +mfh: Nat, +snap_ms: +List<M.AcctMgrEntry>, +snap_cnt: Nat) -> {M.PoolSystem.restore_snapshot(M.PoolSystem.force_add_all(ups, M.PoolSystem{st, ms, cnt, mfh}), snap_ms, snap_cnt) == M.PoolSystem{st, snap_ms, snap_cnt, mfh} : M.PoolSystem}:
  match ups:
    case Nil{}:
      {==}
    case Con{M.MomUpdate{addr, _, _, _, b}, t}:
      +cur = M.PoolSystem.lookup_or_stable(st, ms, addr)
      +next = M.PoolStepOut.pool(M.AcctPool.insert(cur, b, True{}))
      +ms2 = M.Mgrs.put_nonempty(ms, addr, next)
      force_add_all_restore(t, st, ms2, M.Mgrs.count_blocks(ms2), mfh, snap_ms, snap_cnt)

def Laws.ibd_fast_path_failed_commit_equiv_slow(st, mfh, ups, mom_h):
  Equal.sym(M.PoolSystem, M.PoolSystem.restore_snapshot(M.PoolSystem.force_add_all(ups, M.PoolSystem{st, Nil{}, 0n, mfh}), Nil{}, 0n), M.PoolSystem{st, Nil{}, 0n, mfh}, force_add_all_restore(ups, st, Nil{}, 0n, mfh, Nil{}, 0n))

# Law 20: read_miss_returns_stable_view_no_alloc
def read_none_is_stable(+sa: M.StableAcct, +ps: M.PoolSystem, +addr: Nat) -> {M.PoolSystem.read_account.go(None{}, sa, ps, addr) == M.ReadOutcome{Laws.stable_to_view(sa), ps} : M.ReadOutcome}:
  match sa:
    case M.StableAcct{_, sh, shash, sb}:
      {==}

def Laws.read_miss_returns_stable_view_no_alloc(st, ms, cnt, mfh, addr, miss):
  +ps = mk_sys(st, ms, cnt, mfh)
  %Equal.sym(Maybe<&2, M.AcctPool>, M.Mgrs.get(ms, addr), None{}, miss) : {M.PoolSystem.read_account.go(_, M.StableMap.get(st, addr), ps, addr) == M.ReadOutcome{Laws.stable_to_view(M.StableMap.get(st, addr)), ps} : M.ReadOutcome}
  read_none_is_stable(M.StableMap.get(st, addr), ps, addr)
