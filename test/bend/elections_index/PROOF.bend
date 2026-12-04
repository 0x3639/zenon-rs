import Base
import ../ledger/nat.bend as N
import ../plasma/arith.bend as A
import ./elections_index.bend as M
import ./LAWS.bend as Laws

# Machine-checked proofs of all 22 laws in elections_index/LAWS.bend.
# Verified by native Bend 2.0.40 and Lean 4.34.0 --verdict.
# Zero @unsafe, zero ?TODO.

# =============================================================================
# 0. Shared Bool / Nat / Cmp / NatMap / PointMap Lemmas
# =============================================================================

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

def or_intro_l(+a: Bool, +b: Bool, ea: {a == True{} : Bool}) -> {Bool.or(a, b) == True{} : Bool}:
  %Equal.sym(Bool, a, True{}, ea) : {Bool.or(_, b) == True{} : Bool}
  {==}

def or_intro_r(+a: Bool, +b: Bool, eb: {b == True{} : Bool}) -> {Bool.or(a, b) == True{} : Bool}:
  %Equal.sym(Bool, b, True{}, eb) : {Bool.or(a, _) == True{} : Bool}
  A.or_true_r(a)

def or_false_l(+a: Bool, +b: Bool, e: {Bool.or(a, b) == False{} : Bool}) -> {a == False{} : Bool}:
  match a:
    case False{}:
      {==}
    case True{}:
      Empty.absurd({True{} == False{} : Bool}, A.true_is_not_false(e))

def or_false_r(+a: Bool, +b: Bool, e: {Bool.or(a, b) == False{} : Bool}) -> {b == False{} : Bool}:
  match a:
    case False{}:
      e
    case True{}:
      Empty.absurd({b == False{} : Bool}, A.true_is_not_false(e))

def not_false_is_true(+b: Bool, e: {b == False{} : Bool}) -> {Bool.not(b) == True{} : Bool}:
  %Equal.sym(Bool, b, False{}, e) : {Bool.not(_) == True{} : Bool}
  {==}

def not_true_elim(+b: Bool, e: {Bool.not(b) == True{} : Bool}) -> {b == False{} : Bool}:
  match b:
    case False{}:
      {==}
    case True{}:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))

def cmp_eq_sym(+a: Nat, +b: Nat) -> {Nat.is_eq(a, b) == Nat.is_eq(b, a) : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      cmp_eq_sym(ap, bp)

def cmp_eq_is_eq(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == EQ{} : Cmp}) -> {a == b : Nat}:
  N.is_eq_sound(a, b, Equal.cong(Cmp, Bool, Cmp.is_eq, Nat.cmp(a, b), EQ{}, e))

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

def cmp_lt_flip(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == LT{} : Cmp}) -> {Nat.cmp(b, a) == GT{} : Cmp}:
  Equal.trans(Cmp, Nat.cmp(b, a), Cmp.flip(Nat.cmp(a, b)), GT{}, Equal.sym(Cmp, Cmp.flip(Nat.cmp(a, b)), Nat.cmp(b, a), cmp_flip(a, b)), Equal.cong(Cmp, Cmp, Cmp.flip, Nat.cmp(a, b), LT{}, e))

def cmp_gt_flip(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == GT{} : Cmp}) -> {Nat.cmp(b, a) == LT{} : Cmp}:
  Equal.trans(Cmp, Nat.cmp(b, a), Cmp.flip(Nat.cmp(a, b)), LT{}, Equal.sym(Cmp, Cmp.flip(Nat.cmp(a, b)), Nat.cmp(b, a), cmp_flip(a, b)), Equal.cong(Cmp, Cmp, Cmp.flip, Nat.cmp(a, b), GT{}, e))

def cmp_same(+a: Nat) -> {Nat.cmp(a, a) == EQ{} : Cmp}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      cmp_same(ap)

def cmp_lt_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_lt(a, b) == True{} : Bool}, bc: {Nat.is_lt(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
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
      cmp_lt_trans(ap, bp, cp, ab, bc)

def cmp_lt_to_eq_false(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      cmp_lt_to_eq_false(ap, bp, e)

def cmp_lt_is_lt(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == LT{} : Cmp}) -> {Nat.is_lt(a, b) == True{} : Bool}:
  Equal.cong(Cmp, Bool, Cmp.is_lt, Nat.cmp(a, b), LT{}, e)

def cmp_gt_is_lt(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == GT{} : Cmp}) -> {Nat.is_lt(b, a) == True{} : Bool}:
  Equal.cong(Cmp, Bool, Cmp.is_lt, Nat.cmp(b, a), LT{}, cmp_gt_flip(a, b, e))

def cmp_gt_is_gt(+a: Nat, +b: Nat, e: {Nat.cmp(a, b) == GT{} : Cmp}) -> {Nat.is_gt(a, b) == True{} : Bool}:
  Equal.cong(Cmp, Bool, Cmp.is_gt, Nat.cmp(a, b), GT{}, e)

def lt_is_cmp_lt_go(+c: Cmp, e: {Cmp.is_lt(c) == True{} : Bool}) -> {c == LT{} : Cmp}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      Empty.absurd({EQ{} == LT{} : Cmp}, N.false_is_not_true(e))
    case GT{}:
      Empty.absurd({GT{} == LT{} : Cmp}, N.false_is_not_true(e))

def lt_is_cmp_lt(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.cmp(a, b) == LT{} : Cmp}:
  lt_is_cmp_lt_go(Nat.cmp(a, b), e)

def gt_is_cmp_gt(+a: Nat, +b: Nat, e: {Nat.is_gt(a, b) == True{} : Bool}) -> {Nat.cmp(a, b) == GT{} : Cmp}:
  +e1 = Equal.trans(Bool, Nat.is_lt(b, a), Nat.is_gt(a, b), True{}, Equal.sym(Bool, Nat.is_gt(a, b), Nat.is_lt(b, a), A.cmp_swap_lt_gt(a, b)), e)
  cmp_lt_flip(b, a, lt_is_cmp_lt(b, a, e1))

def le_refl(+a: Nat) -> {Nat.is_le(a, a) == True{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      le_refl(ap)

def ge_refl(+a: Nat) -> {Nat.is_ge(a, a) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_ge(a, a), Nat.is_le(a, a), True{}, A.cmp_swap_le_ge(a, a), le_refl(a))

def le_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}, bc: {Nat.is_le(b, c) == True{} : Bool}) -> {Nat.is_le(a, c) == True{} : Bool}:
  match a b c:
    case 0n _ _:
      A.le_zero(c)
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_le(1n+ap, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 1n+ap 1n+bp 1n+cp:
      le_trans(ap, bp, cp, ab, bc)

def ge_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_ge(a, b) == True{} : Bool}, bc: {Nat.is_ge(b, c) == True{} : Bool}) -> {Nat.is_ge(a, c) == True{} : Bool}:
  +cb = Equal.trans(Bool, Nat.is_le(c, b), Nat.is_ge(b, c), True{}, Equal.sym(Bool, Nat.is_ge(b, c), Nat.is_le(c, b), A.cmp_swap_le_ge(b, c)), bc)
  +ba = Equal.trans(Bool, Nat.is_le(b, a), Nat.is_ge(a, b), True{}, Equal.sym(Bool, Nat.is_ge(a, b), Nat.is_le(b, a), A.cmp_swap_le_ge(a, b)), ab)
  Equal.trans(Bool, Nat.is_ge(a, c), Nat.is_le(c, a), True{}, A.cmp_swap_le_ge(a, c), le_trans(c, b, a, cb, ba))

def lt_le_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_lt(a, b) == True{} : Bool}, bc: {Nat.is_le(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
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

def le_lt_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}, bc: {Nat.is_lt(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
  match a b c:
    case 0n 0n 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 0n 0n 1n+cp:
      {==}
    case 0n 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 0n 1n+bp 1n+cp:
      {==}
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_lt(1n+ap, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(bc))
    case 1n+ap 1n+bp 1n+cp:
      le_lt_trans(ap, bp, cp, ab, bc)

def lt_to_le(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_le(a, b) == True{} : Bool}:
  match a b:
    case 0n _:
      A.le_zero(b)
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      lt_to_le(ap, bp, e)

def lt_to_gt_false(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_gt(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({False{} == False{} : Bool}, N.false_is_not_true(e))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      lt_to_gt_false(ap, bp, e)

def is_le_is_not_gt(+a: Nat, +b: Nat) -> {Nat.is_le(a, b) == Bool.not(Nat.is_gt(a, b)) : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      is_le_is_not_gt(ap, bp)

def is_lt_zero_false(+a: Nat) -> {Nat.is_lt(a, 0n) == False{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      {==}

def sub_add_l(+a: Nat, +b: Nat) -> {Nat.sub(Nat.add(a, b), a) == b : Nat}:
  match a:
    case 0n:
      match b:
        case 0n:
          {==}
        case 1n+bp:
          {==}
    case 1n+ap:
      sub_add_l(ap, b)

def sub_add_r(+a: Nat, +b: Nat) -> {Nat.sub(Nat.add(a, b), b) == a : Nat}:
  %N.add_comm(b, a) : {Nat.sub(_, b) == a : Nat}
  sub_add_l(b, a)

def is_gt_of_le_false(+a: Nat, +b: Nat, e: {Nat.is_le(a, b) == False{} : Bool}) -> {Nat.is_gt(a, b) == True{} : Bool}:
  match a b:
    case 0n _:
      Empty.absurd({Nat.is_gt(0n, b) == True{} : Bool}, A.true_is_not_false(Equal.trans(Bool, True{}, Nat.is_le(0n, b), False{}, Equal.sym(Bool, Nat.is_le(0n, b), True{}, A.le_zero(b)), e)))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      is_gt_of_le_false(ap, bp, e)

def lt_succ_self(+a: Nat) -> {Nat.is_lt(a, 1n+a) == True{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      lt_succ_self(ap)

def min_le_l_go(+a: Nat, +b: Nat, +c: Bool, e: {Nat.is_le(a, b) == c : Bool}) -> {Nat.is_le(Bool.pick(Nat, c, a, b), a) == True{} : Bool}:
  match c:
    case True{}:
      le_refl(a)
    case False{}:
      lt_to_le(b, a, Equal.trans(Bool, Nat.is_lt(b, a), Nat.is_gt(a, b), True{}, Equal.sym(Bool, Nat.is_gt(a, b), Nat.is_lt(b, a), A.cmp_swap_lt_gt(a, b)), is_gt_of_le_false(a, b, e)))

def min_le_l(+a: Nat, +b: Nat) -> {Nat.is_le(M.NatUtil.min(a, b), a) == True{} : Bool}:
  min_le_l_go(a, b, Nat.is_le(a, b), {==})

def min_le_r_go(+a: Nat, +b: Nat, +c: Bool, e: {Nat.is_le(a, b) == c : Bool}) -> {Nat.is_le(Bool.pick(Nat, c, a, b), b) == True{} : Bool}:
  match c:
    case True{}:
      e
    case False{}:
      le_refl(b)

def min_le_r(+a: Nat, +b: Nat) -> {Nat.is_le(M.NatUtil.min(a, b), b) == True{} : Bool}:
  min_le_r_go(a, b, Nat.is_le(a, b), {==})

def pd_eq_refl(+p: M.PillarDeleg) -> {M.PillarDeleg.eq(p, p) == True{} : Bool}:
  match p:
    case M.PillarDeleg{n, prod, w}:
      and_intro(Nat.is_eq(n, n), Bool.and(Nat.is_eq(prod, prod), Nat.is_eq(w, w)), N.is_eq_same(n), and_intro(Nat.is_eq(prod, prod), Nat.is_eq(w, w), N.is_eq_same(prod), N.is_eq_same(w)))

def sortpd_eq_refl(+xs: +List<M.PillarDeleg>) -> {M.SortPD.eq(xs, xs) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      and_intro(M.PillarDeleg.eq(h, h), M.SortPD.eq(t, t), pd_eq_refl(h), sortpd_eq_refl(t))

def pt_eq_refl(+p: M.Point) -> {M.Point.eq(p, p) == True{} : Bool}:
  match p:
    case M.Point{ph, eh, tw, ex, fa}:
      and_intro(Nat.is_eq(ph, ph), Bool.and(Nat.is_eq(eh, eh), Bool.and(Nat.is_eq(tw, tw), Bool.and(Nat.is_eq(ex, ex), Nat.is_eq(fa, fa)))),
        N.is_eq_same(ph),
        and_intro(Nat.is_eq(eh, eh), Bool.and(Nat.is_eq(tw, tw), Bool.and(Nat.is_eq(ex, ex), Nat.is_eq(fa, fa))),
          N.is_eq_same(eh),
          and_intro(Nat.is_eq(tw, tw), Bool.and(Nat.is_eq(ex, ex), Nat.is_eq(fa, fa)),
            N.is_eq_same(tw),
            and_intro(Nat.is_eq(ex, ex), Nat.is_eq(fa, fa), N.is_eq_same(ex), N.is_eq_same(fa)))))

def maybe_pt_eq_refl(+mp: Maybe<&2, M.Point>) -> {M.MaybePoint.eq(mp, mp) == True{} : Bool}:
  match mp:
    case None{}:
      {==}
    case Some{p}:
      pt_eq_refl(p)

def ptmap_eq_refl(+m: +List<M.PointEntry>) -> {M.PointMap.eq(m, m) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PointEntry{k, v}, t}:
      and_intro(Nat.is_eq(k, k), Bool.and(M.Point.eq(v, v), M.PointMap.eq(t, t)),
        N.is_eq_same(k),
        and_intro(M.Point.eq(v, v), M.PointMap.eq(t, t), pt_eq_refl(v), ptmap_eq_refl(t)))

# =============================================================================
# Domain 4 Proofs: FinalityWatermark & Exact Go 30-Deep Reorg Cap (Laws 19-22)
# =============================================================================

# Law 19
def Laws.finality_watermark_zero_preserves_exact_go_30_cap(frontier, target):
  %Equal.sym(Bool, Nat.is_lt(target, 0n), False{}, is_lt_zero_false(target)) : {Bool.pick(M.ReorgOutcome, _, M.ErrFinalized{}, M.Reorg.check_depth(frontier, target)) == M.Reorg.check_go(frontier, target) : M.ReorgOutcome}
  {==}

def pick_gt_le_30(+c: Bool, +a: M.ReorgOutcome, +b: M.ReorgOutcome) -> {Bool.pick(M.ReorgOutcome, c, a, b) == Bool.pick(M.ReorgOutcome, Bool.not(c), b, a) : M.ReorgOutcome}:
  match c:
    case True{}:
      {==}
    case False{}:
      {==}

# Law 20
def Laws.finality_watermark_clamps_reorg_depth(frontier, target, finalized):
  +p_swap = pick_gt_le_30(Nat.is_gt(Nat.sub(frontier, target), 30n), M.ErrTooDeep{}, M.ReorgOk{})
  +p_not = Equal.cong(Bool, M.ReorgOutcome, b => Bool.pick(M.ReorgOutcome, b, M.ReorgOk{}, M.ErrTooDeep{}), Bool.not(Nat.is_gt(Nat.sub(frontier, target), 30n)), Nat.is_le(Nat.sub(frontier, target), 30n), Equal.sym(Bool, Nat.is_le(Nat.sub(frontier, target), 30n), Bool.not(Nat.is_gt(Nat.sub(frontier, target), 30n)), is_le_is_not_gt(Nat.sub(frontier, target), 30n)))
  +p_inner = Equal.trans(M.ReorgOutcome, Bool.pick(M.ReorgOutcome, Nat.is_gt(Nat.sub(frontier, target), 30n), M.ErrTooDeep{}, M.ReorgOk{}), Bool.pick(M.ReorgOutcome, Bool.not(Nat.is_gt(Nat.sub(frontier, target), 30n)), M.ReorgOk{}, M.ErrTooDeep{}), Bool.pick(M.ReorgOutcome, Nat.is_le(Nat.sub(frontier, target), 30n), M.ReorgOk{}, M.ErrTooDeep{}), p_swap, p_not)
  +p_mid = Equal.cong(M.ReorgOutcome, M.ReorgOutcome, o => Bool.pick(M.ReorgOutcome, Nat.is_gt(target, frontier), M.ErrAboveFrontier{}, o), Bool.pick(M.ReorgOutcome, Nat.is_gt(Nat.sub(frontier, target), 30n), M.ErrTooDeep{}, M.ReorgOk{}), Bool.pick(M.ReorgOutcome, Nat.is_le(Nat.sub(frontier, target), 30n), M.ReorgOk{}, M.ErrTooDeep{}), p_inner)
  Equal.cong(M.ReorgOutcome, M.ReorgOutcome, o => Bool.pick(M.ReorgOutcome, Nat.is_lt(target, finalized), M.ErrFinalized{}, o), M.Reorg.check_depth(frontier, target), Bool.pick(M.ReorgOutcome, Nat.is_gt(target, frontier), M.ErrAboveFrontier{}, Bool.pick(M.ReorgOutcome, Nat.is_le(Nat.sub(frontier, target), 30n), M.ReorgOk{}, M.ErrTooDeep{})), p_mid)

def is_ok_pick_false(+c: Bool, +o: M.ReorgOutcome, e: {M.Reorg.is_ok(o) == False{} : Bool}) -> {M.Reorg.is_ok(Bool.pick(M.ReorgOutcome, c, M.ErrFinalized{}, o)) == False{} : Bool}:
  match c:
    case True{}:
      {==}
    case False{}:
      e

def is_ok_pick_above_false(+c: Bool, +o: M.ReorgOutcome, e: {M.Reorg.is_ok(o) == False{} : Bool}) -> {M.Reorg.is_ok(Bool.pick(M.ReorgOutcome, c, M.ErrAboveFrontier{}, o)) == False{} : Bool}:
  match c:
    case True{}:
      {==}
    case False{}:
      e

# Law 21
def Laws.reorg_depth_strictly_above_30_always_rejected(target, extra, finalized):
  +sub_eq = sub_add_l(target, Nat.add(31n, extra))
  +gt_eq = Equal.cong(Nat, Bool, x => Nat.is_gt(x, 30n), Nat.sub(Nat.add(target, Nat.add(31n, extra)), target), Nat.add(31n, extra), sub_eq)
  +inner_ok = Equal.cong(Bool, Bool, b => M.Reorg.is_ok(Bool.pick(M.ReorgOutcome, b, M.ErrTooDeep{}, M.ReorgOk{})), Nat.is_gt(Nat.sub(Nat.add(target, Nat.add(31n, extra)), target), 30n), True{}, gt_eq)
  +mid_ok = is_ok_pick_above_false(Nat.is_gt(target, Nat.add(target, Nat.add(31n, extra))), Bool.pick(M.ReorgOutcome, Nat.is_gt(Nat.sub(Nat.add(target, Nat.add(31n, extra)), target), 30n), M.ErrTooDeep{}, M.ReorgOk{}), inner_ok)
  is_ok_pick_false(Nat.is_lt(target, finalized), M.Reorg.check_depth(Nat.add(target, Nat.add(31n, extra)), target), mid_ok)

def watermark_advance_ge_go(+cur: Nat, +h: Nat, +c: Bool, e: {Nat.is_ge(h, cur) == c : Bool}) -> {Nat.is_ge(Bool.pick(Nat, c, h, cur), cur) == True{} : Bool}:
  match c:
    case True{}:
      e
    case False{}:
      ge_refl(cur)

def watermark_advance_ge(+cur: Nat, +h: Nat) -> {Nat.is_ge(M.Watermark.advance(cur, h), cur) == True{} : Bool}:
  watermark_advance_ge_go(cur, h, Nat.is_ge(h, cur), {==})

# Law 22
def Laws.finality_watermark_monotonic_across_advances(hs, cur):
  match hs:
    case Nil{}:
      ge_refl(cur)
    case Con{h, t}:
      +next = M.Watermark.advance(cur, h)
      ge_trans(M.Watermark.run_advances(t, next), next, cur, Laws.finality_watermark_monotonic_across_advances(t, next), watermark_advance_ge(cur, h))

# =============================================================================
# Domain 3 Proofs: Points, EndHash Continuity & 0-Loop EpochCache (Laws 15-18)
# =============================================================================

# Law 15
def Laws.point_left_append_enforces_end_hash_continuity(right, left):
  match right left:
    case M.Point{r_prev, r_end, r_w, r_exp, r_fac} M.Point{l_prev, l_end, l_w, l_exp, l_fac}:
      {==}

def ptmap_get_set_eq_pick(+k: Nat, +v: M.Point, +ek: Nat, +ev: M.Point, +t: +List<M.PointEntry>, +c: Cmp, e: {Nat.cmp(k, ek) == c : Cmp}, ih: {M.PointMap.get(M.PointMap.set(t, k, v), k) == Some{v} : Maybe<&2, M.Point>}) -> {M.PointMap.get(M.PointMap.set_pick(c, k, v, ek, ev, t, M.PointMap.set(t, k, v)), k) == Some{v} : Maybe<&2, M.Point>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.PointMap.get_pick(_, v, M.PointMap.get(Con{M.PointEntry{ek, ev}, t}, k)) == Some{v} : Maybe<&2, M.Point>}
      {==}
    case EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), EQ{}, e) : {M.PointMap.get_pick(_, v, M.PointMap.get(t, k)) == Some{v} : Maybe<&2, M.Point>}
      {==}
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, e) : {M.PointMap.get_pick(_, ev, M.PointMap.get(M.PointMap.set(t, k, v), k)) == Some{v} : Maybe<&2, M.Point>}
      ih

def ptmap_get_set_eq(+m: +List<M.PointEntry>, +k: Nat, +v: M.Point) -> {M.PointMap.get(M.PointMap.set(m, k, v), k) == Some{v} : Maybe<&2, M.Point>}:
  match m:
    case Nil{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.PointMap.get_pick(_, v, None{}) == Some{v} : Maybe<&2, M.Point>}
      {==}
    case Con{M.PointEntry{ek, ev}, t}:
      ptmap_get_set_eq_pick(k, v, ek, ev, t, Nat.cmp(k, ek), {==}, ptmap_get_set_eq(t, k, v))

def resolve_hit_ok_go(+cache: +List<M.PointEntry>, +tick: Nat, +cached: M.Point, +canon_end_hash: Nat, +fresh: M.Point, +b: Bool, e: {Nat.is_eq(M.Point.end_hash_of(cached), canon_end_hash) == b : Bool}, got: {M.PointMap.get(cache, tick) == Some{cached} : Maybe<&2, M.Point>}, fresh_ok: {M.Point.end_hash_of(fresh) == canon_end_hash : Nat}) -> {Bool.and(Nat.is_eq(M.Point.end_hash_of(M.ResolveOut.pt_of(Bool.pick(M.ResolveOut, b, M.ResolveOut{cached, cache, True{}}, M.ResolveOut{fresh, M.PointMap.set(cache, tick, fresh), False{}}))), canon_end_hash), M.MaybePoint.eq(M.PointMap.get(M.ResolveOut.cache_of(Bool.pick(M.ResolveOut, b, M.ResolveOut{cached, cache, True{}}, M.ResolveOut{fresh, M.PointMap.set(cache, tick, fresh), False{}})), tick), Some{M.ResolveOut.pt_of(Bool.pick(M.ResolveOut, b, M.ResolveOut{cached, cache, True{}}, M.ResolveOut{fresh, M.PointMap.set(cache, tick, fresh), False{}}))})) == True{} : Bool}:
  match b:
    case True{}:
      %Equal.sym(Maybe<&2, M.Point>, M.PointMap.get(cache, tick), Some{cached}, got) : {Bool.and(Nat.is_eq(M.Point.end_hash_of(cached), canon_end_hash), M.MaybePoint.eq(_, Some{cached})) == True{} : Bool}
      and_intro(Nat.is_eq(M.Point.end_hash_of(cached), canon_end_hash), M.Point.eq(cached, cached), e, pt_eq_refl(cached))
    case False{}:
      +eh_eq = Equal.trans(Bool, Nat.is_eq(M.Point.end_hash_of(fresh), canon_end_hash), Nat.is_eq(canon_end_hash, canon_end_hash), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, canon_end_hash), M.Point.end_hash_of(fresh), canon_end_hash, fresh_ok), N.is_eq_same(canon_end_hash))
      +g_eq = Equal.trans(Bool, M.MaybePoint.eq(M.PointMap.get(M.PointMap.set(cache, tick, fresh), tick), Some{fresh}), M.MaybePoint.eq(Some{fresh}, Some{fresh}), True{}, Equal.cong(Maybe<&2, M.Point>, Bool, m => M.MaybePoint.eq(m, Some{fresh}), M.PointMap.get(M.PointMap.set(cache, tick, fresh), tick), Some{fresh}, ptmap_get_set_eq(cache, tick, fresh)), pt_eq_refl(fresh))
      and_intro(Nat.is_eq(M.Point.end_hash_of(fresh), canon_end_hash), M.MaybePoint.eq(M.PointMap.get(M.PointMap.set(cache, tick, fresh), tick), Some{fresh}), eh_eq, g_eq)

def resolve_hit_ok(+cache: +List<M.PointEntry>, +tick: Nat, +cached: M.Point, +canon_end_hash: Nat, +fresh: M.Point, got: {M.PointMap.get(cache, tick) == Some{cached} : Maybe<&2, M.Point>}, fresh_ok: {M.Point.end_hash_of(fresh) == canon_end_hash : Nat}) -> {Bool.and(Nat.is_eq(M.Point.end_hash_of(M.ResolveOut.pt_of(M.PointsCache.resolve_finished_hit(cache, tick, cached, canon_end_hash, fresh))), canon_end_hash), M.MaybePoint.eq(M.PointMap.get(M.ResolveOut.cache_of(M.PointsCache.resolve_finished_hit(cache, tick, cached, canon_end_hash, fresh)), tick), Some{M.ResolveOut.pt_of(M.PointsCache.resolve_finished_hit(cache, tick, cached, canon_end_hash, fresh))})) == True{} : Bool}:
  resolve_hit_ok_go(cache, tick, cached, canon_end_hash, fresh, Nat.is_eq(M.Point.end_hash_of(cached), canon_end_hash), {==}, got, fresh_ok)

def resolve_finished_ok_go(+cache: +List<M.PointEntry>, +tick: Nat, +canon_end_hash: Nat, +fresh: M.Point, +f: Maybe<&2, M.Point>, ef: {M.PointMap.get(cache, tick) == f : Maybe<&2, M.Point>}, fresh_ok: {M.Point.end_hash_of(fresh) == canon_end_hash : Nat}) -> {Bool.and(Nat.is_eq(M.Point.end_hash_of(M.ResolveOut.pt_of(M.PointsCache.resolve_finished(f, cache, tick, canon_end_hash, fresh))), canon_end_hash), M.MaybePoint.eq(M.PointMap.get(M.ResolveOut.cache_of(M.PointsCache.resolve_finished(f, cache, tick, canon_end_hash, fresh)), tick), Some{M.ResolveOut.pt_of(M.PointsCache.resolve_finished(f, cache, tick, canon_end_hash, fresh))})) == True{} : Bool}:
  match f:
    case None{}:
      +eh_eq = Equal.trans(Bool, Nat.is_eq(M.Point.end_hash_of(fresh), canon_end_hash), Nat.is_eq(canon_end_hash, canon_end_hash), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, canon_end_hash), M.Point.end_hash_of(fresh), canon_end_hash, fresh_ok), N.is_eq_same(canon_end_hash))
      +g_eq = Equal.trans(Bool, M.MaybePoint.eq(M.PointMap.get(M.PointMap.set(cache, tick, fresh), tick), Some{fresh}), M.MaybePoint.eq(Some{fresh}, Some{fresh}), True{}, Equal.cong(Maybe<&2, M.Point>, Bool, m => M.MaybePoint.eq(m, Some{fresh}), M.PointMap.get(M.PointMap.set(cache, tick, fresh), tick), Some{fresh}, ptmap_get_set_eq(cache, tick, fresh)), pt_eq_refl(fresh))
      and_intro(Nat.is_eq(M.Point.end_hash_of(fresh), canon_end_hash), M.MaybePoint.eq(M.PointMap.get(M.PointMap.set(cache, tick, fresh), tick), Some{fresh}), eh_eq, g_eq)
    case Some{cached}:
      resolve_hit_ok(cache, tick, cached, canon_end_hash, fresh, ef, fresh_ok)

# Law 16
def Laws.point_cache_invalidates_stale_end_hash(cache, tick, is_finished, canon_end_hash, fresh, sorted, fresh_ok):
  match is_finished:
    case False{}:
      +eh_eq = Equal.trans(Bool, Nat.is_eq(M.Point.end_hash_of(fresh), canon_end_hash), Nat.is_eq(canon_end_hash, canon_end_hash), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, canon_end_hash), M.Point.end_hash_of(fresh), canon_end_hash, fresh_ok), N.is_eq_same(canon_end_hash))
      and_intro(Nat.is_eq(M.Point.end_hash_of(fresh), canon_end_hash), Bool.and(M.PointMap.eq(cache, cache), True{}), eh_eq, and_intro(M.PointMap.eq(cache, cache), True{}, ptmap_eq_refl(cache), {==}))
    case True{}:
      resolve_finished_ok_go(cache, tick, canon_end_hash, fresh, M.PointMap.get(cache, tick), {==}, fresh_ok)

def ptmap_keys_gt_to_sorted(+m: +List<M.PointEntry>, +lo: Nat, e: {M.PointMap.keys_gt(m, lo) == True{} : Bool}) -> {M.PointMap.sorted(m) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PointEntry{ek, _}, t}:
      and_true_r(Nat.is_gt(ek, lo), M.PointMap.keys_gt(t, ek), e)

def ptmap_filter_lt_nil(+b: Bool) -> {None{} == Bool.pick(Maybe<&2, M.Point>, b, None{}, None{}) : Maybe<&2, M.Point>}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def ptmap_get_none_of_keys_gt(+m: +List<M.PointEntry>, +lo: Nat, +k: Nat, +kg: {M.PointMap.keys_gt(m, lo) == True{} : Bool}, +le: {Nat.is_le(k, lo) == True{} : Bool}) -> {M.PointMap.get(m, k) == None{} : Maybe<&2, M.Point>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PointEntry{ek, ev}, t}:
      +gt_ek = and_true_l(Nat.is_gt(ek, lo), M.PointMap.keys_gt(t, ek), kg)
      +lt_lo_ek = Equal.trans(Bool, Nat.is_lt(lo, ek), Nat.is_gt(ek, lo), True{}, Equal.sym(Bool, Nat.is_gt(ek, lo), Nat.is_lt(lo, ek), A.cmp_swap_lt_gt(ek, lo)), gt_ek)
      +lt_k_ek = le_lt_trans(k, lo, ek, le, lt_lo_ek)
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, lt_is_cmp_lt(k, ek, lt_k_ek)) : {M.PointMap.get_pick(_, ev, M.PointMap.get(t, k)) == None{} : Maybe<&2, M.Point>}
      {==}

def ptmap_del_range_step(+ek: Nat, +ev: M.Point, +t: +List<M.PointEntry>, +lo: Nat, +hi: Nat, +q: Nat, +in_r: Bool, +c: Cmp, +e_in: {Bool.and(Nat.is_le(lo, ek), Nat.is_le(ek, hi)) == in_r : Bool}, +ec: {Nat.cmp(q, ek) == c : Cmp}, +kgt: {M.PointMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.PointMap.get(M.PointMap.delete_range(t, lo, hi), q) == Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, M.PointMap.get(t, q)) : Maybe<&2, M.Point>}) -> {M.PointMap.get(Bool.pick(+List<M.PointEntry>, in_r, M.PointMap.delete_range(t, lo, hi), Con{M.PointEntry{ek, ev}, M.PointMap.delete_range(t, lo, hi)}), q) == Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, M.PointMap.get_pick(c, ev, M.PointMap.get(t, q))) : Maybe<&2, M.Point>}:
  match in_r c:
    case True{} LT{}:
      +t_none = ptmap_get_none_of_keys_gt(t, ek, q, kgt, lt_to_le(q, ek, cmp_lt_is_lt(q, ek, ec)))
      Equal.trans(Maybe<&2, M.Point>, M.PointMap.get(M.PointMap.delete_range(t, lo, hi), q), Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, M.PointMap.get(t, q)), Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, None{}), ih, Equal.cong(Maybe<&2, M.Point>, Maybe<&2, M.Point>, m => Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, m), M.PointMap.get(t, q), None{}, t_none))
    case True{} EQ{}:
      +qe = cmp_eq_is_eq(q, ek, ec)
      +q_in = Equal.trans(Bool, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), Bool.and(Nat.is_le(lo, ek), Nat.is_le(ek, hi)), True{}, Equal.cong(Nat, Bool, x => Bool.and(Nat.is_le(lo, x), Nat.is_le(x, hi)), q, ek, qe), e_in)
      %Equal.sym(Bool, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), True{}, q_in) : {M.PointMap.get(M.PointMap.delete_range(t, lo, hi), q) == Bool.pick(Maybe<&2, M.Point>, _, None{}, Some{ev}) : Maybe<&2, M.Point>}
      Equal.trans(Maybe<&2, M.Point>, M.PointMap.get(M.PointMap.delete_range(t, lo, hi), q), Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, M.PointMap.get(t, q)), None{}, ih, Equal.cong(Bool, Maybe<&2, M.Point>, b => Bool.pick(Maybe<&2, M.Point>, b, None{}, M.PointMap.get(t, q)), Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), True{}, q_in))
    case True{} GT{}:
      ih
    case False{} LT{}:
      %Equal.sym(Cmp, Nat.cmp(q, ek), LT{}, ec) : {M.PointMap.get_pick(_, ev, M.PointMap.get(M.PointMap.delete_range(t, lo, hi), q)) == Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, None{}) : Maybe<&2, M.Point>}
      ptmap_filter_lt_nil(Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)))
    case False{} EQ{}:
      +qe = cmp_eq_is_eq(q, ek, ec)
      +q_out = Equal.trans(Bool, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), Bool.and(Nat.is_le(lo, ek), Nat.is_le(ek, hi)), False{}, Equal.cong(Nat, Bool, x => Bool.and(Nat.is_le(lo, x), Nat.is_le(x, hi)), q, ek, qe), e_in)
      %Equal.sym(Cmp, Nat.cmp(q, ek), EQ{}, ec) : {M.PointMap.get_pick(_, ev, M.PointMap.get(M.PointMap.delete_range(t, lo, hi), q)) == Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, Some{ev}) : Maybe<&2, M.Point>}
      %Equal.sym(Bool, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), False{}, q_out) : {Some{ev} == Bool.pick(Maybe<&2, M.Point>, _, None{}, Some{ev}) : Maybe<&2, M.Point>}
      {==}
    case False{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(q, ek), GT{}, ec) : {M.PointMap.get_pick(_, ev, M.PointMap.get(M.PointMap.delete_range(t, lo, hi), q)) == Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, M.PointMap.get(t, q)) : Maybe<&2, M.Point>}
      ih

def ptmap_get_delete_range(+m: +List<M.PointEntry>, +lo: Nat, +hi: Nat, +q: Nat, +s: {M.PointMap.sorted(m) == True{} : Bool}) -> {M.PointMap.get(M.PointMap.delete_range(m, lo, hi), q) == Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)), None{}, M.PointMap.get(m, q)) : Maybe<&2, M.Point>}:
  match m:
    case Nil{}:
      ptmap_filter_lt_nil(Bool.and(Nat.is_le(lo, q), Nat.is_le(q, hi)))
    case Con{M.PointEntry{ek, ev}, t}:
      ptmap_del_range_step(ek, ev, t, lo, hi, q, Bool.and(Nat.is_le(lo, ek), Nat.is_le(ek, hi)), Nat.cmp(q, ek), {==}, {==}, s, ptmap_get_delete_range(t, lo, hi, q, ptmap_keys_gt_to_sorted(t, ek, s)))

def cursor_min_strictly_lt(+prev: Maybe<&2, Nat>, +bound: Nat) -> {M.Cursor.strictly_lt(M.Cursor.min(prev, M.Cursor.pred_of(bound)), bound) == True{} : Bool}:
  match prev bound:
    case None{} 0n:
      {==}
    case None{} 1n+_:
      {==}
    case Some{_} 0n:
      {==}
    case Some{k} 1n+bp:
      le_lt_trans(M.NatUtil.min(k, bp), bp, 1n+bp, min_le_r(k, bp), lt_succ_self(bp))

def cursor_min_le_l(+a: Maybe<&2, Nat>, +b: Maybe<&2, Nat>) -> {M.Cursor.le(M.Cursor.min(a, b), a) == True{} : Bool}:
  match a b:
    case None{} None{}:
      {==}
    case None{} Some{_}:
      {==}
    case Some{_} None{}:
      {==}
    case Some{x} Some{y}:
      min_le_l(x, y)

# Law 17
def Laws.delete_momentum_invalidates_reorged_points_and_cursors(ps, del_tick, frontier_tick, mult_pred, q_tick, q_epoch, p_sorted, e_sorted):
  match ps:
    case M.PointsState{periods, epochs, prev_p, prev_e}:
      +t_tick = M.PointsState.target_tick(del_tick, frontier_tick)
      +t_epoch = Nat.div(t_tick, 1n+mult_pred)
      +del_epoch = Nat.div(del_tick, 1n+mult_pred)
      +p_hi = M.Cursor.max_nat(prev_p, del_tick)
      +e_hi = M.Cursor.max_nat(prev_e, del_epoch)
      +p_eq = ptmap_get_delete_range(periods, t_tick, p_hi, q_tick, p_sorted)
      +e_eq = ptmap_get_delete_range(epochs, t_epoch, e_hi, q_epoch, e_sorted)
      +want_p = Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(t_tick, q_tick), Nat.is_le(q_tick, p_hi)), None{}, M.PointMap.get(periods, q_tick))
      +want_e = Bool.pick(Maybe<&2, M.Point>, Bool.and(Nat.is_le(t_epoch, q_epoch), Nat.is_le(q_epoch, e_hi)), None{}, M.PointMap.get(epochs, q_epoch))
      +p_ok = Equal.trans(Bool, M.MaybePoint.eq(M.PointMap.get(M.PointMap.delete_range(periods, t_tick, p_hi), q_tick), want_p), M.MaybePoint.eq(want_p, want_p), True{}, Equal.cong(Maybe<&2, M.Point>, Bool, m => M.MaybePoint.eq(m, want_p), M.PointMap.get(M.PointMap.delete_range(periods, t_tick, p_hi), q_tick), want_p, p_eq), maybe_pt_eq_refl(want_p))
      +e_ok = Equal.trans(Bool, M.MaybePoint.eq(M.PointMap.get(M.PointMap.delete_range(epochs, t_epoch, e_hi), q_epoch), want_e), M.MaybePoint.eq(want_e, want_e), True{}, Equal.cong(Maybe<&2, M.Point>, Bool, m => M.MaybePoint.eq(m, want_e), M.PointMap.get(M.PointMap.delete_range(epochs, t_epoch, e_hi), q_epoch), want_e, e_eq), maybe_pt_eq_refl(want_e))
      +new_p = M.Cursor.min(prev_p, M.Cursor.pred_of(t_tick))
      +new_e = M.Cursor.min(prev_e, M.Cursor.pred_of(t_epoch))
      and_intro(M.MaybePoint.eq(M.PointMap.get(M.PointMap.delete_range(periods, t_tick, p_hi), q_tick), want_p),
        Bool.and(M.MaybePoint.eq(M.PointMap.get(M.PointMap.delete_range(epochs, t_epoch, e_hi), q_epoch), want_e),
          Bool.and(M.Cursor.strictly_lt(new_p, t_tick),
            Bool.and(M.Cursor.le(new_p, prev_p),
              Bool.and(M.Cursor.strictly_lt(new_e, t_epoch),
                M.Cursor.le(new_e, prev_e))))),
        p_ok,
        and_intro(M.MaybePoint.eq(M.PointMap.get(M.PointMap.delete_range(epochs, t_epoch, e_hi), q_epoch), want_e),
          Bool.and(M.Cursor.strictly_lt(new_p, t_tick),
            Bool.and(M.Cursor.le(new_p, prev_p),
              Bool.and(M.Cursor.strictly_lt(new_e, t_epoch),
                M.Cursor.le(new_e, prev_e)))),
          e_ok,
          and_intro(M.Cursor.strictly_lt(new_p, t_tick),
            Bool.and(M.Cursor.le(new_p, prev_p),
              Bool.and(M.Cursor.strictly_lt(new_e, t_epoch),
                M.Cursor.le(new_e, prev_e))),
            cursor_min_strictly_lt(prev_p, t_tick),
            and_intro(M.Cursor.le(new_p, prev_p),
              Bool.and(M.Cursor.strictly_lt(new_e, t_epoch),
                M.Cursor.le(new_e, prev_e)),
              cursor_min_le_l(prev_p, M.Cursor.pred_of(t_tick)),
              and_intro(M.Cursor.strictly_lt(new_e, t_epoch),
                M.Cursor.le(new_e, prev_e),
                cursor_min_strictly_lt(prev_e, t_epoch),
                cursor_min_le_l(prev_e, M.Cursor.pred_of(t_epoch)))))))

def mk_epoch_cache(+es: +List<M.EpochEntry>) -> M.EpochCache:
  M.EpochCache{es}

# Law 18
def Laws.epoch_delegation_zero_loop_matches_tick_scan(ec, epoch, proof_hash, fork_hash, ticks, fork_ticks, neq):
  +expected = M.EpochCache.compute_epoch_avg(ticks)
  +expected_fk = M.EpochCache.compute_epoch_avg(fork_ticks)
  +c1 = mk_epoch_cache(M.EpochMap.set(Nil{}, epoch, proof_hash, expected))
  +hit_self = Equal.trans(Maybe<&2, +List<M.PillarDeleg>>,
    M.EpochCache.lookup_verified(M.EpochMap.get([M.EpochEntry{epoch, M.EpochVal{proof_hash, expected}}], epoch), proof_hash),
    M.EpochCache.lookup_verified(Some{M.EpochVal{proof_hash, expected}}, proof_hash),
    Some{expected},
    Equal.cong(Cmp, Maybe<&2, +List<M.PillarDeleg>>, c => M.EpochCache.lookup_verified(M.EpochMap.get_pick(c, M.EpochVal{proof_hash, expected}, None{}), proof_hash), Nat.cmp(epoch, epoch), EQ{}, cmp_same(epoch)),
    Equal.cong(Bool, Maybe<&2, +List<M.PillarDeleg>>, b => Bool.pick(Maybe<&2, +List<M.PillarDeleg>>, b, Some{expected}, None{}), Nat.is_eq(proof_hash, proof_hash), True{}, N.is_eq_same(proof_hash)))
  +miss_fork = Equal.trans(Maybe<&2, +List<M.PillarDeleg>>,
    M.EpochCache.lookup_verified(M.EpochMap.get([M.EpochEntry{epoch, M.EpochVal{proof_hash, expected}}], epoch), fork_hash),
    M.EpochCache.lookup_verified(Some{M.EpochVal{proof_hash, expected}}, fork_hash),
    None{},
    Equal.cong(Cmp, Maybe<&2, +List<M.PillarDeleg>>, c => M.EpochCache.lookup_verified(M.EpochMap.get_pick(c, M.EpochVal{proof_hash, expected}, None{}), fork_hash), Nat.cmp(epoch, epoch), EQ{}, cmp_same(epoch)),
    Equal.cong(Bool, Maybe<&2, +List<M.PillarDeleg>>, b => Bool.pick(Maybe<&2, +List<M.PillarDeleg>>, b, Some{expected}, None{}), Nat.is_eq(proof_hash, fork_hash), False{}, neq))
  +r2_eq = Equal.cong(Maybe<&2, +List<M.PillarDeleg>>, M.EpochLookupOut, hv => M.EpochCache.get_or_compute_go(hv, c1, epoch, proof_hash, True{}, True{}, ticks), M.EpochCache.lookup_verified(M.EpochMap.get([M.EpochEntry{epoch, M.EpochVal{proof_hash, expected}}], epoch), proof_hash), Some{expected}, hit_self)
  +rfk_eq = Equal.cong(Maybe<&2, +List<M.PillarDeleg>>, M.EpochLookupOut, hv => M.EpochCache.get_or_compute_go(hv, c1, epoch, fork_hash, True{}, False{}, fork_ticks), M.EpochCache.lookup_verified(M.EpochMap.get([M.EpochEntry{epoch, M.EpochVal{proof_hash, expected}}], epoch), fork_hash), None{}, miss_fork)
  +r2_hit = Equal.cong(M.EpochLookupOut, Bool, o => M.EpochLookupOut.hit_of(o), M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks), M.EpochLookupOut{expected, c1, True{}}, r2_eq)
  +r2_del = Equal.trans(Bool, M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks)), expected), M.SortPD.eq(expected, expected), True{}, Equal.cong(M.EpochLookupOut, Bool, o => M.SortPD.eq(M.EpochLookupOut.delegs_of(o), expected), M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks), M.EpochLookupOut{expected, c1, True{}}, r2_eq), sortpd_eq_refl(expected))
  +rfk_miss = Equal.cong(M.EpochLookupOut, Bool, o => Bool.not(M.EpochLookupOut.hit_of(o)), M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks), M.EpochLookupOut{expected_fk, c1, False{}}, rfk_eq)
  +rfk_del = Equal.trans(Bool, M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), expected_fk), M.SortPD.eq(expected_fk, expected_fk), True{}, Equal.cong(M.EpochLookupOut, Bool, o => M.SortPD.eq(M.EpochLookupOut.delegs_of(o), expected_fk), M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks), M.EpochLookupOut{expected_fk, c1, False{}}, rfk_eq), sortpd_eq_refl(expected_fk))
  +rfk_cache = Equal.cong(M.EpochLookupOut, M.EpochCache, o => M.EpochLookupOut.cache_of(o), M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks), M.EpochLookupOut{expected_fk, c1, False{}}, rfk_eq)
  +r3_eq = Equal.trans(M.EpochLookupOut, M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks), M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks), M.EpochLookupOut{expected, c1, True{}}, Equal.cong(M.EpochCache, M.EpochLookupOut, c => M.EpochCache.get_or_compute(c, epoch, proof_hash, True{}, True{}, ticks), M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), c1, rfk_cache), r2_eq)
  +r3_hit = Equal.cong(M.EpochLookupOut, Bool, o => M.EpochLookupOut.hit_of(o), M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks), M.EpochLookupOut{expected, c1, True{}}, r3_eq)
  +r3_del = Equal.trans(Bool, M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)), expected), M.SortPD.eq(expected, expected), True{}, Equal.cong(M.EpochLookupOut, Bool, o => M.SortPD.eq(M.EpochLookupOut.delegs_of(o), expected), M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks), M.EpochLookupOut{expected, c1, True{}}, r3_eq), sortpd_eq_refl(expected))
  and_intro(M.SortPD.eq(expected, expected),
    Bool.and(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks)),
      Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks)), expected),
        Bool.and(Bool.not(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks))),
          Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), expected_fk),
            Bool.and(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)),
              M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)), expected)))))),
    sortpd_eq_refl(expected),
    and_intro(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks)),
      Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks)), expected),
        Bool.and(Bool.not(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks))),
          Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), expected_fk),
            Bool.and(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)),
              M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)), expected))))),
      r2_hit,
      and_intro(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, proof_hash, True{}, True{}, ticks)), expected),
        Bool.and(Bool.not(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks))),
          Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), expected_fk),
            Bool.and(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)),
              M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)), expected)))),
        r2_del,
        and_intro(Bool.not(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks))),
          Bool.and(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), expected_fk),
            Bool.and(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)),
              M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)), expected))),
          rfk_miss,
          and_intro(M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), expected_fk),
            Bool.and(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)),
              M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)), expected)),
            rfk_del,
            and_intro(M.EpochLookupOut.hit_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)),
              M.SortPD.eq(M.EpochLookupOut.delegs_of(M.EpochCache.get_or_compute(M.EpochLookupOut.cache_of(M.EpochCache.get_or_compute(c1, epoch, fork_hash, True{}, False{}, fork_ticks)), epoch, proof_hash, True{}, True{}, ticks)), expected),
              r3_hit, r3_del))))))

# =============================================================================
# Domain 2 Proofs: ElectionAlgorithm & GoRandV1 Perm (Laws 9-14)
# =============================================================================

# --- Law 9: SortPD.sort ordering, length, idempotence ---

def is_le_of_not_lt(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == False{} : Bool}) -> {Nat.is_le(b, a) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_le(b, a), Bool.not(Nat.is_lt(a, b)), True{},
    Equal.trans(Bool, Nat.is_le(b, a), Bool.not(Nat.is_gt(b, a)), Bool.not(Nat.is_lt(a, b)),
      is_le_is_not_gt(b, a),
      Equal.cong(Bool, Bool, Bool.not, Nat.is_gt(b, a), Nat.is_lt(a, b), A.cmp_swap_lt_gt(b, a))),
    not_false_is_true(Nat.is_lt(a, b), e))

def lt_eq_or_gt(+a: Nat, +b: Nat) -> {Bool.or(Nat.is_gt(a, b), Bool.or(Nat.is_eq(a, b), Nat.is_lt(a, b))) == True{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      lt_eq_or_gt(ap, bp)

def eq_to_gt_false(+a: Nat, +b: Nat, e: {Nat.is_eq(a, b) == True{} : Bool}) -> {Nat.is_gt(a, b) == False{} : Bool}:
  +eq = N.is_eq_sound(a, b, e)
  %Equal.sym(Nat, a, b, eq) : {Nat.is_gt(_, b) == False{} : Bool}
  Equal.cong(Cmp, Bool, Cmp.is_gt, Nat.cmp(b, b), EQ{}, cmp_same(b))

def less_implies_spec_pair_go(+na: Nat, +wa: Nat, +nb: Nat, +wb: Nat, +gt: Bool, e_gt: {Nat.is_gt(wa, wb) == gt : Bool}, +e: {Bool.or(gt, Bool.and(Nat.is_eq(wa, wb), Nat.is_lt(na, nb))) == True{} : Bool}) -> {Bool.or(gt, Bool.and(Nat.is_eq(wa, wb), Nat.is_le(na, nb))) == True{} : Bool}:
  match gt:
    case True{}:
      {==}
    case False{}:
      +eq_w = and_true_l(Nat.is_eq(wa, wb), Nat.is_lt(na, nb), e)
      +lt_n = and_true_r(Nat.is_eq(wa, wb), Nat.is_lt(na, nb), e)
      and_intro(Nat.is_eq(wa, wb), Nat.is_le(na, nb), eq_w, lt_to_le(na, nb, lt_n))

def less_implies_spec_pair(+a: M.PillarDeleg, +b: M.PillarDeleg, e: {M.PillarDeleg.less(a, b) == True{} : Bool}) -> {M.SortPD.spec_pair(a, b) == True{} : Bool}:
  match a b:
    case M.PillarDeleg{na, _, wa} M.PillarDeleg{nb, _, wb}:
      less_implies_spec_pair_go(na, wa, nb, wb, Nat.is_gt(wa, wb), {==}, e)

def not_less_implies_spec_rev_cmp(+na: Nat, +wa: Nat, +nb: Nat, +wb: Nat, +c: Cmp, ec: {Nat.cmp(wa, wb) == c : Cmp}, e: {Bool.or(Cmp.is_gt(c), Bool.and(Cmp.is_eq(c), Nat.is_lt(na, nb))) == False{} : Bool}) -> {Bool.or(Nat.is_gt(wb, wa), Bool.and(Nat.is_eq(wb, wa), Nat.is_le(nb, na))) == True{} : Bool}:
  match c:
    case GT{}:
      Empty.absurd({Bool.or(Nat.is_gt(wb, wa), Bool.and(Nat.is_eq(wb, wa), Nat.is_le(nb, na))) == True{} : Bool}, A.true_is_not_false(e))
    case LT{}:
      +wb_gt = cmp_gt_is_gt(wb, wa, cmp_lt_flip(wa, wb, ec))
      or_intro_l(Nat.is_gt(wb, wa), Bool.and(Nat.is_eq(wb, wa), Nat.is_le(nb, na)), wb_gt)
    case EQ{}:
      +wa_eq_wb = cmp_eq_is_eq(wa, wb, ec)
      %Equal.sym(Nat, wa, wb, wa_eq_wb) : {Bool.or(Nat.is_gt(wb, _), Bool.and(Nat.is_eq(wb, _), Nat.is_le(nb, na))) == True{} : Bool}
      +nb_le_na = is_le_of_not_lt(na, nb, e)
      or_intro_r(Nat.is_gt(wb, wb), Bool.and(Nat.is_eq(wb, wb), Nat.is_le(nb, na)), and_intro(Nat.is_eq(wb, wb), Nat.is_le(nb, na), N.is_eq_same(wb), nb_le_na))

def not_less_implies_spec_rev(+a: M.PillarDeleg, +b: M.PillarDeleg, e: {M.PillarDeleg.less(a, b) == False{} : Bool}) -> {M.SortPD.spec_pair(b, a) == True{} : Bool}:
  match a b:
    case M.PillarDeleg{na, _, wa} M.PillarDeleg{nb, _, wb}:
      not_less_implies_spec_rev_cmp(na, wa, nb, wb, Nat.cmp(wa, wb), {==}, e)

def bool_not_not(+b: Bool) -> {Bool.not(Bool.not(b)) == b : Bool}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def spec_pair_implies_not_less_cmp(+na: Nat, +wa: Nat, +nb: Nat, +wb: Nat, +c: Cmp, ec: {Nat.cmp(wa, wb) == c : Cmp}, e: {Bool.or(Cmp.is_gt(c), Bool.and(Cmp.is_eq(c), Nat.is_le(na, nb))) == True{} : Bool}) -> {Bool.or(Nat.is_gt(wb, wa), Bool.and(Nat.is_eq(wb, wa), Nat.is_lt(nb, na))) == False{} : Bool}:
  match c:
    case LT{}:
      Empty.absurd({Bool.or(Nat.is_gt(wb, wa), Bool.and(Nat.is_eq(wb, wa), Nat.is_lt(nb, na))) == False{} : Bool}, N.false_is_not_true(e))
    case GT{}:
      +wb_lt_wa = cmp_gt_is_lt(wa, wb, ec)
      +wb_gt_f = lt_to_gt_false(wb, wa, wb_lt_wa)
      +wb_eq_f = cmp_lt_to_eq_false(wb, wa, wb_lt_wa)
      %Equal.sym(Bool, Nat.is_gt(wb, wa), False{}, wb_gt_f) : {Bool.or(_, Bool.and(Nat.is_eq(wb, wa), Nat.is_lt(nb, na))) == False{} : Bool}
      %Equal.sym(Bool, Nat.is_eq(wb, wa), False{}, wb_eq_f) : {Bool.and(_, Nat.is_lt(nb, na)) == False{} : Bool}
      {==}
    case EQ{}:
      +wa_eq_wb = cmp_eq_is_eq(wa, wb, ec)
      %Equal.sym(Nat, wa, wb, wa_eq_wb) : {Bool.or(Nat.is_gt(wb, _), Bool.and(Nat.is_eq(wb, _), Nat.is_lt(nb, na))) == False{} : Bool}
      +gt_f = eq_to_gt_false(wb, wb, N.is_eq_same(wb))
      %Equal.sym(Bool, Nat.is_gt(wb, wb), False{}, gt_f) : {Bool.or(_, Bool.and(Nat.is_eq(wb, wb), Nat.is_lt(nb, na))) == False{} : Bool}
      %Equal.sym(Bool, Nat.is_eq(wb, wb), True{}, N.is_eq_same(wb)) : {Bool.and(_, Nat.is_lt(nb, na)) == False{} : Bool}
      +nb_gt_na_f = Equal.trans(Bool, Nat.is_lt(nb, na), Nat.is_gt(na, nb), False{}, Equal.sym(Bool, Nat.is_gt(na, nb), Nat.is_lt(nb, na), A.cmp_swap_lt_gt(na, nb)), Equal.sym(Bool, False{}, Nat.is_gt(na, nb), Equal.trans(Bool, False{}, Bool.not(Nat.is_le(na, nb)), Nat.is_gt(na, nb), Equal.cong(Bool, Bool, Bool.not, True{}, Nat.is_le(na, nb), Equal.sym(Bool, Nat.is_le(na, nb), True{}, e)), Equal.trans(Bool, Bool.not(Nat.is_le(na, nb)), Bool.not(Bool.not(Nat.is_gt(na, nb))), Nat.is_gt(na, nb), Equal.cong(Bool, Bool, Bool.not, Nat.is_le(na, nb), Bool.not(Nat.is_gt(na, nb)), is_le_is_not_gt(na, nb)), bool_not_not(Nat.is_gt(na, nb))))))
      nb_gt_na_f

def spec_pair_implies_not_less(+a: M.PillarDeleg, +b: M.PillarDeleg, e: {M.SortPD.spec_pair(a, b) == True{} : Bool}) -> {M.PillarDeleg.less(b, a) == False{} : Bool}:
  match a b:
    case M.PillarDeleg{na, _, wa} M.PillarDeleg{nb, _, wb}:
      spec_pair_implies_not_less_cmp(na, wa, nb, wb, Nat.cmp(wa, wb), {==}, e)

def insert_ordered_from_pick(+x: M.PillarDeleg, +h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +prev: M.PillarDeleg, +b: Bool, eb: {M.PillarDeleg.less(h, x) == b : Bool}, ord_h: {M.SortPD.spec_ordered_from(Con{h, t}, prev) == True{} : Bool}, px: {M.SortPD.spec_pair(prev, x) == True{} : Bool}, ih: {M.SortPD.spec_pair(h, x) == True{} : Bool} -> {M.SortPD.spec_ordered_from(M.SortPD.insert(x, t), h) == True{} : Bool}) -> {M.SortPD.spec_ordered_from(Bool.pick(+List<M.PillarDeleg>, b, Con{h, M.SortPD.insert(x, t)}, Con{x, Con{h, t}}), prev) == True{} : Bool}:
  match b:
    case True{}:
      +ph = and_true_l(M.SortPD.spec_pair(prev, h), M.SortPD.spec_ordered_from(t, h), ord_h)
      and_intro(M.SortPD.spec_pair(prev, h), M.SortPD.spec_ordered_from(M.SortPD.insert(x, t), h), ph, ih(less_implies_spec_pair(h, x, eb)))
    case False{}:
      +ord_t = and_true_r(M.SortPD.spec_pair(prev, h), M.SortPD.spec_ordered_from(t, h), ord_h)
      +xh = not_less_implies_spec_rev(h, x, eb)
      and_intro(M.SortPD.spec_pair(prev, x), Bool.and(M.SortPD.spec_pair(x, h), M.SortPD.spec_ordered_from(t, h)), px, and_intro(M.SortPD.spec_pair(x, h), M.SortPD.spec_ordered_from(t, h), xh, ord_t))

def insert_ordered_from(+xs: +List<M.PillarDeleg>, +x: M.PillarDeleg, +prev: M.PillarDeleg, +ord: {M.SortPD.spec_ordered_from(xs, prev) == True{} : Bool}, +px: {M.SortPD.spec_pair(prev, x) == True{} : Bool}) -> {M.SortPD.spec_ordered_from(M.SortPD.insert(x, xs), prev) == True{} : Bool}:
  match xs:
    case Nil{}:
      and_intro(M.SortPD.spec_pair(prev, x), True{}, px, {==})
    case Con{h, t}:
      +ord_t = and_true_r(M.SortPD.spec_pair(prev, h), M.SortPD.spec_ordered_from(t, h), ord)
      insert_ordered_from_pick(x, h, t, prev, M.PillarDeleg.less(h, x), {==}, ord, px, hx => insert_ordered_from(t, x, h, ord_t, hx))

def insert_ordered_pick(+x: M.PillarDeleg, +h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +b: Bool, eb: {M.PillarDeleg.less(h, x) == b : Bool}, ord_t: {M.SortPD.spec_ordered_from(t, h) == True{} : Bool}) -> {M.SortPD.spec_ordered(Bool.pick(+List<M.PillarDeleg>, b, Con{h, M.SortPD.insert(x, t)}, Con{x, Con{h, t}})) == True{} : Bool}:
  match b:
    case True{}:
      insert_ordered_from(t, x, h, ord_t, less_implies_spec_pair(h, x, eb))
    case False{}:
      and_intro(M.SortPD.spec_pair(x, h), M.SortPD.spec_ordered_from(t, h), not_less_implies_spec_rev(h, x, eb), ord_t)

def insert_ordered(+xs: +List<M.PillarDeleg>, +x: M.PillarDeleg, ord: {M.SortPD.spec_ordered(xs) == True{} : Bool}) -> {M.SortPD.spec_ordered(M.SortPD.insert(x, xs)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      insert_ordered_pick(x, h, t, M.PillarDeleg.less(h, x), {==}, ord)

def sort_ordered(+xs: +List<M.PillarDeleg>) -> {M.SortPD.spec_ordered(M.SortPD.sort(xs)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      insert_ordered(M.SortPD.sort(t), h, sort_ordered(t))

def insert_len_pick(+x: M.PillarDeleg, +h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +b: Bool, ih: {M.SortPD.len(M.SortPD.insert(x, t)) == 1n+M.SortPD.len(t) : Nat}) -> {M.SortPD.len(Bool.pick(+List<M.PillarDeleg>, b, Con{h, M.SortPD.insert(x, t)}, Con{x, Con{h, t}})) == 1n+(1n+M.SortPD.len(t)) : Nat}:
  match b:
    case True{}:
      %ih : {1n+M.SortPD.len(M.SortPD.insert(x, t)) == 1n+_ : Nat}
      {==}
    case False{}:
      {==}

def insert_len(+xs: +List<M.PillarDeleg>, +x: M.PillarDeleg) -> {M.SortPD.len(M.SortPD.insert(x, xs)) == 1n+M.SortPD.len(xs) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      insert_len_pick(x, h, t, M.PillarDeleg.less(h, x), insert_len(t, x))

def sort_len(+xs: +List<M.PillarDeleg>) -> {M.SortPD.len(M.SortPD.sort(xs)) == M.SortPD.len(xs) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      Equal.trans(Nat, M.SortPD.len(M.SortPD.insert(h, M.SortPD.sort(t))), 1n+M.SortPD.len(M.SortPD.sort(t)), 1n+M.SortPD.len(t), insert_len(M.SortPD.sort(t), h), Equal.cong(Nat, Nat, k => 1n+k, M.SortPD.len(M.SortPD.sort(t)), M.SortPD.len(t), sort_len(t)))

def sort_id_of_ordered(+xs: +List<M.PillarDeleg>, +ord: {M.SortPD.spec_ordered(xs) == True{} : Bool}) -> {M.SortPD.sort(xs) == xs : +List<M.PillarDeleg>}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, Nil{}}:
      {==}
    case Con{h, Con{h2, t}}:
      +ph = and_true_l(M.SortPD.spec_pair(h, h2), M.SortPD.spec_ordered_from(t, h2), ord)
      +ord_t = and_true_r(M.SortPD.spec_pair(h, h2), M.SortPD.spec_ordered_from(t, h2), ord)
      +ih = sort_id_of_ordered(Con{h2, t}, ord_t)
      +nl = spec_pair_implies_not_less(h, h2, ph)
      %Equal.sym(+List<M.PillarDeleg>, M.SortPD.sort(Con{h2, t}), Con{h2, t}, ih) : {M.SortPD.insert(h, _) == Con{h, Con{h2, t}} : +List<M.PillarDeleg>}
      %Equal.sym(Bool, M.PillarDeleg.less(h2, h), False{}, nl) : {Bool.pick(+List<M.PillarDeleg>, _, Con{h2, M.SortPD.insert(h, t)}, Con{h, Con{h2, t}}) == Con{h, Con{h2, t}} : +List<M.PillarDeleg>}
      {==}

def sort_idempotent(+xs: +List<M.PillarDeleg>) -> {M.SortPD.sort(M.SortPD.sort(xs)) == M.SortPD.sort(xs) : +List<M.PillarDeleg>}:
  sort_id_of_ordered(M.SortPD.sort(xs), sort_ordered(xs))

# Law 9
def Laws.sort_pd_strict_order_and_deterministic(xs):
  +s = M.SortPD.sort(xs)
  +o_ok = sort_ordered(xs)
  +l_ok = Equal.trans(Bool, Nat.is_eq(M.SortPD.len(s), M.SortPD.len(xs)), Nat.is_eq(M.SortPD.len(xs), M.SortPD.len(xs)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, M.SortPD.len(xs)), M.SortPD.len(s), M.SortPD.len(xs), sort_len(xs)), N.is_eq_same(M.SortPD.len(xs)))
  +i_ok = Equal.trans(Bool, M.SortPD.eq(M.SortPD.sort(s), s), M.SortPD.eq(s, s), True{}, Equal.cong(+List<M.PillarDeleg>, Bool, ys => M.SortPD.eq(ys, s), M.SortPD.sort(s), s, sort_idempotent(xs)), sortpd_eq_refl(s))
  and_intro(M.SortPD.spec_ordered(s), Bool.and(Nat.is_eq(M.SortPD.len(s), M.SortPD.len(xs)), M.SortPD.eq(M.SortPD.sort(s), s)), o_ok, and_intro(Nat.is_eq(M.SortPD.len(s), M.SortPD.len(xs)), M.SortPD.eq(M.SortPD.sort(s), s), l_ok, i_ok))

# --- Law 10: Empty delegations -> ErrNoActivePillars ---

# Law 10
def Laws.select_producers_empty_returns_err(node_count, rand_count, seed):
  {==}

# --- Law 11: GoRandV1 Perm(n) i=0 tap & bijection ---

def le_pred_to_lt_succ(+a: Nat, +b: Nat, e: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_lt(a, 1n+b) == True{} : Bool}:
  match a b:
    case 0n _:
      {==}
    case 1n+ap 0n:
      Empty.absurd({Nat.is_lt(1n+ap, 1n) == True{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      le_pred_to_lt_succ(ap, bp, e)

def lt_succ_to_le(+a: Nat, +b: Nat, e: {Nat.is_lt(a, 1n+b) == True{} : Bool}) -> {Nat.is_le(a, b) == True{} : Bool}:
  match a b:
    case 0n _:
      A.le_zero(b)
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_lt(ap, 0n), True{}, Equal.sym(Bool, Nat.is_lt(ap, 0n), False{}, is_lt_zero_false(ap)), e)))
    case 1n+ap 1n+bp:
      lt_succ_to_le(ap, bp, e)

def lt_succ_neq_to_lt(+a: Nat, +b: Nat, lt: {Nat.is_lt(a, 1n+b) == True{} : Bool}, neq: {Nat.is_eq(a, b) == False{} : Bool}) -> {Nat.is_lt(a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({False{} == True{} : Bool}, A.true_is_not_false(neq))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_lt(ap, 0n), True{}, Equal.sym(Bool, Nat.is_lt(ap, 0n), False{}, is_lt_zero_false(ap)), lt)))
    case 1n+ap 1n+bp:
      lt_succ_neq_to_lt(ap, bp, lt, neq)

def mod_lt(+a: Nat, +bp: Nat) -> {Nat.is_lt(Nat.mod(a, 1n+bp), 1n+bp) == True{} : Bool}:
  le_pred_to_lt_succ(Nat.mod(a, 1n+bp), bp, A.mod_le_pred(a, bp))

def natlist_len_snoc(+xs: +List<Nat>, +v: Nat) -> {M.NatList.len(M.NatList.snoc(xs, v)) == 1n+M.NatList.len(xs) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{_, t}:
      %natlist_len_snoc(t, v) : {1n+M.NatList.len(M.NatList.snoc(t, v)) == 1n+_ : Nat}
      {==}

def natlist_len_set(+xs: +List<Nat>, +j: Nat, +v: Nat) -> {M.NatList.len(M.NatList.set(xs, j, v)) == M.NatList.len(xs) : Nat}:
  match xs j:
    case Nil{} _:
      {==}
    case Con{_, _} 0n:
      {==}
    case Con{_, t} 1n+jp:
      %natlist_len_set(t, jp, v) : {1n+M.NatList.len(M.NatList.set(t, jp, v)) == 1n+_ : Nat}
      {==}

def natlist_all_lt_mono(+xs: +List<Nat>, +b: Nat, +e: {M.NatList.all_lt(xs, b) == True{} : Bool}) -> {M.NatList.all_lt(xs, 1n+b) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +hl = and_true_l(Nat.is_lt(h, b), M.NatList.all_lt(t, b), e)
      +tl = and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), e)
      and_intro(Nat.is_lt(h, 1n+b), M.NatList.all_lt(t, 1n+b), cmp_lt_trans(h, b, 1n+b, hl, lt_succ_self(b)), natlist_all_lt_mono(t, b, tl))

def natlist_all_lt_snoc(+xs: +List<Nat>, +v: Nat, +b: Nat, +ex: {M.NatList.all_lt(xs, b) == True{} : Bool}, +ev: {Nat.is_lt(v, b) == True{} : Bool}) -> {M.NatList.all_lt(M.NatList.snoc(xs, v), b) == True{} : Bool}:
  match xs:
    case Nil{}:
      and_intro(Nat.is_lt(v, b), True{}, ev, {==})
    case Con{h, t}:
      +hl = and_true_l(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
      +tl = and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
      and_intro(Nat.is_lt(h, b), M.NatList.all_lt(M.NatList.snoc(t, v), b), hl, natlist_all_lt_snoc(t, v, b, tl, ev))

def natlist_all_lt_set(+xs: +List<Nat>, +j: Nat, +v: Nat, +b: Nat, +ex: {M.NatList.all_lt(xs, b) == True{} : Bool}, +ev: {Nat.is_lt(v, b) == True{} : Bool}) -> {M.NatList.all_lt(M.NatList.set(xs, j, v), b) == True{} : Bool}:
  match xs j:
    case Nil{} _:
      {==}
    case Con{h, t} 0n:
      +tl = and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
      and_intro(Nat.is_lt(v, b), M.NatList.all_lt(t, b), ev, tl)
    case Con{h, t} 1n+jp:
      +hl = and_true_l(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
      +tl = and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
      and_intro(Nat.is_lt(h, b), M.NatList.all_lt(M.NatList.set(t, jp, v), b), hl, natlist_all_lt_set(t, jp, v, b, tl, ev))

def natlist_not_contains_of_all_lt(+xs: +List<Nat>, +b: Nat, +ex: {M.NatList.all_lt(xs, b) == True{} : Bool}) -> {M.NatList.contains(xs, b) == False{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +hl = and_true_l(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
      +tl = and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
      %Equal.sym(Bool, Nat.is_eq(h, b), False{}, cmp_lt_to_eq_false(h, b, hl)) : {Bool.or(_, M.NatList.contains(t, b)) == False{} : Bool}
      natlist_not_contains_of_all_lt(t, b, tl)

def natlist_contains_snoc_false(+xs: +List<Nat>, +v: Nat, +k: Nat, +ex: {M.NatList.contains(xs, k) == False{} : Bool}, +neq: {Nat.is_eq(v, k) == False{} : Bool}) -> {M.NatList.contains(M.NatList.snoc(xs, v), k) == False{} : Bool}:
  match xs:
    case Nil{}:
      %Equal.sym(Bool, Nat.is_eq(v, k), False{}, neq) : {Bool.or(_, False{}) == False{} : Bool}
      {==}
    case Con{h, t}:
      +hf = or_false_l(Nat.is_eq(h, k), M.NatList.contains(t, k), ex)
      +tf = or_false_r(Nat.is_eq(h, k), M.NatList.contains(t, k), ex)
      %Equal.sym(Bool, Nat.is_eq(h, k), False{}, hf) : {Bool.or(_, M.NatList.contains(M.NatList.snoc(t, v), k)) == False{} : Bool}
      natlist_contains_snoc_false(t, v, k, tf, neq)

def natlist_all_unique_snoc(+xs: +List<Nat>, +v: Nat, +eu: {M.NatList.all_unique(xs) == True{} : Bool}, +enc: {M.NatList.contains(xs, v) == False{} : Bool}) -> {M.NatList.all_unique(M.NatList.snoc(xs, v)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      +hn = not_true_elim(M.NatList.contains(t, h), and_true_l(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu))
      +tu = and_true_r(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu)
      +hv_f = or_false_l(Nat.is_eq(h, v), M.NatList.contains(t, v), enc)
      +tv_f = or_false_r(Nat.is_eq(h, v), M.NatList.contains(t, v), enc)
      +vh_f = Equal.trans(Bool, Nat.is_eq(v, h), Nat.is_eq(h, v), False{}, cmp_eq_sym(v, h), hv_f)
      +nc_snoc = natlist_contains_snoc_false(t, v, h, hn, vh_f)
      and_intro(Bool.not(M.NatList.contains(M.NatList.snoc(t, v), h)), M.NatList.all_unique(M.NatList.snoc(t, v)), not_false_is_true(M.NatList.contains(M.NatList.snoc(t, v), h), nc_snoc), natlist_all_unique_snoc(t, v, tu, tv_f))

def natlist_get_lt(+xs: +List<Nat>, +j: Nat, +b: Nat, ex: {M.NatList.all_lt(xs, b) == True{} : Bool}, jl: {Nat.is_lt(j, M.NatList.len(xs)) == True{} : Bool}) -> {Nat.is_lt(M.NatList.get_or_zero(xs, j), b) == True{} : Bool}:
  match xs j:
    case Nil{} _:
      Empty.absurd({Nat.is_lt(0n, b) == True{} : Bool}, N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_lt(j, 0n), True{}, Equal.sym(Bool, Nat.is_lt(j, 0n), False{}, is_lt_zero_false(j)), jl)))
    case Con{h, t} 0n:
      and_true_l(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex)
    case Con{h, t} 1n+jp:
      natlist_get_lt(t, jp, b, and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), ex), jl)

def natlist_get_in(+xs: +List<Nat>, +j: Nat, jl: {Nat.is_lt(j, M.NatList.len(xs)) == True{} : Bool}) -> {M.NatList.contains(xs, M.NatList.get_or_zero(xs, j)) == True{} : Bool}:
  match xs j:
    case Nil{} _:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_lt(j, 0n), True{}, Equal.sym(Bool, Nat.is_lt(j, 0n), False{}, is_lt_zero_false(j)), jl)))
    case Con{h, t} 0n:
      or_intro_l(Nat.is_eq(h, h), M.NatList.contains(t, h), N.is_eq_same(h))
    case Con{h, t} 1n+jp:
      or_intro_r(Nat.is_eq(h, M.NatList.get_or_zero(t, jp)), M.NatList.contains(t, M.NatList.get_or_zero(t, jp)), natlist_get_in(t, jp, jl))

def neq_of_not_in_and_in_go(+xs: +List<Nat>, +a: Nat, +b: Nat, +c: Bool, e: {Nat.is_eq(a, b) == c : Bool}, na: {M.NatList.contains(xs, a) == False{} : Bool}, ib: {M.NatList.contains(xs, b) == True{} : Bool}) -> {c == False{} : Bool}:
  match c:
    case False{}:
      {==}
    case True{}:
      +ab = N.is_eq_sound(a, b, e)
      +ib2 = Equal.trans(Bool, M.NatList.contains(xs, a), M.NatList.contains(xs, b), True{}, Equal.cong(Nat, Bool, k => M.NatList.contains(xs, k), a, b, ab), ib)
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(Equal.trans(Bool, False{}, M.NatList.contains(xs, a), True{}, Equal.sym(Bool, M.NatList.contains(xs, a), False{}, na), ib2)))

def natlist_neq_not_in_in(+xs: +List<Nat>, +a: Nat, +b: Nat, na: {M.NatList.contains(xs, a) == False{} : Bool}, ib: {M.NatList.contains(xs, b) == True{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  neq_of_not_in_and_in_go(xs, a, b, Nat.is_eq(a, b), {==}, na, ib)

def natlist_set_contains_false(+xs: +List<Nat>, +j: Nat, +v: Nat, +k: Nat, +ex: {M.NatList.contains(xs, k) == False{} : Bool}, +neq: {Nat.is_eq(v, k) == False{} : Bool}) -> {M.NatList.contains(M.NatList.set(xs, j, v), k) == False{} : Bool}:
  match xs j:
    case Nil{} _:
      {==}
    case Con{h, t} 0n:
      +tf = or_false_r(Nat.is_eq(h, k), M.NatList.contains(t, k), ex)
      %Equal.sym(Bool, Nat.is_eq(v, k), False{}, neq) : {Bool.or(_, M.NatList.contains(t, k)) == False{} : Bool}
      tf
    case Con{h, t} 1n+jp:
      +hf = or_false_l(Nat.is_eq(h, k), M.NatList.contains(t, k), ex)
      +tf = or_false_r(Nat.is_eq(h, k), M.NatList.contains(t, k), ex)
      %Equal.sym(Bool, Nat.is_eq(h, k), False{}, hf) : {Bool.or(_, M.NatList.contains(M.NatList.set(t, jp, v), k)) == False{} : Bool}
      natlist_set_contains_false(t, jp, v, k, tf, neq)

def natlist_set_not_contains_old(+xs: +List<Nat>, +j: Nat, +v: Nat, +eu: {M.NatList.all_unique(xs) == True{} : Bool}, +jl: {Nat.is_lt(j, M.NatList.len(xs)) == True{} : Bool}, +enc: {M.NatList.contains(xs, v) == False{} : Bool}) -> {M.NatList.contains(M.NatList.set(xs, j, v), M.NatList.get_or_zero(xs, j)) == False{} : Bool}:
  match xs j:
    case Nil{} _:
      {==}
    case Con{h, t} 0n:
      +hn = not_true_elim(M.NatList.contains(t, h), and_true_l(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu))
      +hv_f = or_false_l(Nat.is_eq(h, v), M.NatList.contains(t, v), enc)
      +vh_f = Equal.trans(Bool, Nat.is_eq(v, h), Nat.is_eq(h, v), False{}, cmp_eq_sym(v, h), hv_f)
      %Equal.sym(Bool, Nat.is_eq(v, h), False{}, vh_f) : {Bool.or(_, M.NatList.contains(t, h)) == False{} : Bool}
      hn
    case Con{h, t} 1n+jp:
      +hn = not_true_elim(M.NatList.contains(t, h), and_true_l(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu))
      +tu = and_true_r(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu)
      +tv_f = or_false_r(Nat.is_eq(h, v), M.NatList.contains(t, v), enc)
      +old_in = natlist_get_in(t, jp, jl)
      +h_neq_old = natlist_neq_not_in_in(t, h, M.NatList.get_or_zero(t, jp), hn, old_in)
      %Equal.sym(Bool, Nat.is_eq(h, M.NatList.get_or_zero(t, jp)), False{}, h_neq_old) : {Bool.or(_, M.NatList.contains(M.NatList.set(t, jp, v), M.NatList.get_or_zero(t, jp))) == False{} : Bool}
      natlist_set_not_contains_old(t, jp, v, tu, jl, tv_f)

def natlist_set_unique(+xs: +List<Nat>, +j: Nat, +v: Nat, +eu: {M.NatList.all_unique(xs) == True{} : Bool}, +enc: {M.NatList.contains(xs, v) == False{} : Bool}) -> {M.NatList.all_unique(M.NatList.set(xs, j, v)) == True{} : Bool}:
  match xs j:
    case Nil{} _:
      {==}
    case Con{h, t} 0n:
      +tu = and_true_r(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu)
      +tv_f = or_false_r(Nat.is_eq(h, v), M.NatList.contains(t, v), enc)
      and_intro(Bool.not(M.NatList.contains(t, v)), M.NatList.all_unique(t), not_false_is_true(M.NatList.contains(t, v), tv_f), tu)
    case Con{h, t} 1n+jp:
      +hn = not_true_elim(M.NatList.contains(t, h), and_true_l(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu))
      +tu = and_true_r(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), eu)
      +hv_f = or_false_l(Nat.is_eq(h, v), M.NatList.contains(t, v), enc)
      +tv_f = or_false_r(Nat.is_eq(h, v), M.NatList.contains(t, v), enc)
      +vh_f = Equal.trans(Bool, Nat.is_eq(v, h), Nat.is_eq(h, v), False{}, cmp_eq_sym(v, h), hv_f)
      +nc_set = natlist_set_contains_false(t, jp, v, h, hn, vh_f)
      and_intro(Bool.not(M.NatList.contains(M.NatList.set(t, jp, v), h)), M.NatList.all_unique(M.NatList.set(t, jp, v)), not_false_is_true(M.NatList.contains(M.NatList.set(t, jp, v), h), nc_set), natlist_set_unique(t, jp, v, tu, tv_f))

type PermStepInv<+arr: +List<Nat>, +i: Nat> is Data:
  PermStepInv{
    len_eq: {M.NatList.len(arr) == i : Nat},
    lt: {M.NatList.all_lt(arr, i) == True{} : Bool},
    uniq: {M.NatList.all_unique(arr) == True{} : Bool}
  }

def perm_step_preserves_go(+arr: +List<Nat>, +i: Nat, +j: Nat, +eq: Bool, +e_eq: {Nat.is_eq(j, i) == eq : Bool}, +len_eq: {M.NatList.len(arr) == i : Nat}, +lt: {M.NatList.all_lt(arr, i) == True{} : Bool}, +uniq: {M.NatList.all_unique(arr) == True{} : Bool}, +j_lt: {Nat.is_lt(j, 1n+i) == True{} : Bool}) -> PermStepInv<Bool.pick(+List<Nat>, eq, M.NatList.snoc(arr, i), M.NatList.snoc(M.NatList.set(arr, j, i), M.NatList.get_or_zero(arr, j))), 1n+i>:
  match eq:
    case True{}:
      +l1 = Equal.trans(Nat, M.NatList.len(M.NatList.snoc(arr, i)), 1n+M.NatList.len(arr), 1n+i, natlist_len_snoc(arr, i), Equal.cong(Nat, Nat, k => 1n+k, M.NatList.len(arr), i, len_eq))
      +lt1 = natlist_all_lt_snoc(arr, i, 1n+i, natlist_all_lt_mono(arr, i, lt), lt_succ_self(i))
      +u1 = natlist_all_unique_snoc(arr, i, uniq, natlist_not_contains_of_all_lt(arr, i, lt))
      PermStepInv{l1, lt1, u1}
    case False{}:
      +j_lt_i = lt_succ_neq_to_lt(j, i, j_lt, e_eq)
      +j_lt_len = Equal.trans(Bool, Nat.is_lt(j, M.NatList.len(arr)), Nat.is_lt(j, i), True{}, Equal.cong(Nat, Bool, k => Nat.is_lt(j, k), M.NatList.len(arr), i, len_eq), j_lt_i)
      +not_in_i = natlist_not_contains_of_all_lt(arr, i, lt)
      +arr1 = M.NatList.set(arr, j, i)
      +old = M.NatList.get_or_zero(arr, j)
      +l_set = Equal.trans(Nat, M.NatList.len(arr1), M.NatList.len(arr), i, natlist_len_set(arr, j, i), len_eq)
      +l1 = Equal.trans(Nat, M.NatList.len(M.NatList.snoc(arr1, old)), 1n+M.NatList.len(arr1), 1n+i, natlist_len_snoc(arr1, old), Equal.cong(Nat, Nat, k => 1n+k, M.NatList.len(arr1), i, l_set))
      +lt_set = natlist_all_lt_set(arr, j, i, 1n+i, natlist_all_lt_mono(arr, i, lt), lt_succ_self(i))
      +old_lt = cmp_lt_trans(old, i, 1n+i, natlist_get_lt(arr, j, i, lt, j_lt_len), lt_succ_self(i))
      +lt1 = natlist_all_lt_snoc(arr1, old, 1n+i, lt_set, old_lt)
      +u_set = natlist_set_unique(arr, j, i, uniq, not_in_i)
      +not_in_old = natlist_set_not_contains_old(arr, j, i, uniq, j_lt_len, not_in_i)
      +u1 = natlist_all_unique_snoc(arr1, old, u_set, not_in_old)
      PermStepInv{l1, lt1, u1}

type PermGoInv<+po: M.PermOut, +r: M.Rng, +i: Nat, +rem: Nat> is Data:
  PermGoInv{
    draws_eq: {M.Rng.draws_of(M.PermOut.rng_of(po)) == Nat.add(M.Rng.draws_of(r), rem) : Nat},
    len_eq: {M.NatList.len(M.PermOut.idxs_of(po)) == Nat.add(i, rem) : Nat},
    lt: {M.NatList.all_lt(M.PermOut.idxs_of(po), Nat.add(i, rem)) == True{} : Bool},
    uniq: {M.NatList.all_unique(M.PermOut.idxs_of(po)) == True{} : Bool}
  }

def PermGoInv.draws_of(+po: M.PermOut, +r: M.Rng, +i: Nat, +rem: Nat, inv: PermGoInv<po, r, i, rem>) -> {M.Rng.draws_of(M.PermOut.rng_of(po)) == Nat.add(M.Rng.draws_of(r), rem) : Nat}:
  match inv:
    case PermGoInv{d, _, _, _}:
      d

def PermGoInv.len_of(+po: M.PermOut, +r: M.Rng, +i: Nat, +rem: Nat, inv: PermGoInv<po, r, i, rem>) -> {M.NatList.len(M.PermOut.idxs_of(po)) == Nat.add(i, rem) : Nat}:
  match inv:
    case PermGoInv{_, l, _, _}:
      l

def PermGoInv.lt_of(+po: M.PermOut, +r: M.Rng, +i: Nat, +rem: Nat, inv: PermGoInv<po, r, i, rem>) -> {M.NatList.all_lt(M.PermOut.idxs_of(po), Nat.add(i, rem)) == True{} : Bool}:
  match inv:
    case PermGoInv{_, _, lt, _}:
      lt

def PermGoInv.uniq_of(+po: M.PermOut, +r: M.Rng, +i: Nat, +rem: Nat, inv: PermGoInv<po, r, i, rem>) -> {M.NatList.all_unique(M.PermOut.idxs_of(po)) == True{} : Bool}:
  match inv:
    case PermGoInv{_, _, _, u}:
      u

def mk_rng(+st: Nat, +dr: Nat) -> M.Rng:
  M.Rng{st, dr}

def perm_go_preserves(+rem: Nat, +r: M.Rng, +i: Nat, +arr: +List<Nat>, inv: PermStepInv<arr, i>) -> PermGoInv<M.Rng.perm_go(rem, r, i, arr), r, i, rem>:
  match rem:
    case 0n:
      match inv:
        case PermStepInv{len_eq, lt, uniq}:
          +de = Equal.sym(Nat, Nat.add(M.Rng.draws_of(r), 0n), M.Rng.draws_of(r), N.add_zero(M.Rng.draws_of(r)))
          +le = Equal.trans(Nat, M.NatList.len(arr), i, Nat.add(i, 0n), len_eq, Equal.sym(Nat, Nat.add(i, 0n), i, N.add_zero(i)))
          +lt2 = Equal.trans(Bool, M.NatList.all_lt(arr, Nat.add(i, 0n)), M.NatList.all_lt(arr, i), True{}, Equal.cong(Nat, Bool, k => M.NatList.all_lt(arr, k), Nat.add(i, 0n), i, N.add_zero(i)), lt)
          PermGoInv{de, le, lt2, uniq}
    case 1n+rp:
      match r inv:
        case M.Rng{st, dr} PermStepInv{len_eq, lt, uniq}:
          +next_st = Nat.mod(Nat.add(Nat.mul(st, 5n), 3n), 61n)
          +j = Nat.mod(next_st, 1n+i)
          +r1 = mk_rng(next_st, 1n+dr)
          +arr1 = M.Rng.perm_step(arr, i, j)
          +j_lt = mod_lt(next_st, i)
          +step_inv = perm_step_preserves_go(arr, i, j, Nat.is_eq(j, i), {==}, len_eq, lt, uniq, j_lt)
          +po1 = M.Rng.perm_go(rp, r1, 1n+i, arr1)
          +ih = perm_go_preserves(rp, r1, 1n+i, arr1, step_inv)
          +de1 = PermGoInv.draws_of(po1, r1, 1n+i, rp, ih)
          +le1 = PermGoInv.len_of(po1, r1, 1n+i, rp, ih)
          +lt1 = PermGoInv.lt_of(po1, r1, 1n+i, rp, ih)
          +u1 = PermGoInv.uniq_of(po1, r1, 1n+i, rp, ih)
          +de2 = Equal.trans(Nat, M.Rng.draws_of(M.PermOut.rng_of(po1)), 1n+Nat.add(dr, rp), Nat.add(dr, 1n+rp), de1, Equal.sym(Nat, Nat.add(dr, 1n+rp), 1n+Nat.add(dr, rp), N.add_succ(dr, rp)))
          +le2 = Equal.trans(Nat, M.NatList.len(M.PermOut.idxs_of(po1)), 1n+Nat.add(i, rp), Nat.add(i, 1n+rp), le1, Equal.sym(Nat, Nat.add(i, 1n+rp), 1n+Nat.add(i, rp), N.add_succ(i, rp)))
          +lt2 = Equal.trans(Bool, M.NatList.all_lt(M.PermOut.idxs_of(po1), Nat.add(i, 1n+rp)), M.NatList.all_lt(M.PermOut.idxs_of(po1), 1n+Nat.add(i, rp)), True{}, Equal.cong(Nat, Bool, k => M.NatList.all_lt(M.PermOut.idxs_of(po1), k), Nat.add(i, 1n+rp), 1n+Nat.add(i, rp), N.add_succ(i, rp)), lt1)
          PermGoInv{de2, le2, lt2, u1}

def perm_inv(+r: M.Rng, +n: Nat) -> PermGoInv<M.Rng.perm(r, n), r, 0n, n>:
  match n:
    case 0n:
      PermGoInv{Equal.sym(Nat, Nat.add(M.Rng.draws_of(r), 0n), M.Rng.draws_of(r), N.add_zero(M.Rng.draws_of(r))), {==}, {==}, {==}}
    case 1n+np:
      perm_go_preserves(1n+np, r, 0n, Nil{}, PermStepInv{{==}, {==}, {==}})

# Law 11
def Laws.perm_consumes_tap_at_i0_and_bijection(r, n):
  +po = M.Rng.perm(r, n)
  +idxs = M.PermOut.idxs_of(po)
  +r1 = M.PermOut.rng_of(po)
  +inv = perm_inv(r, n)
  +de = PermGoInv.draws_of(po, r, 0n, n, inv)
  +le = PermGoInv.len_of(po, r, 0n, n, inv)
  +lt = PermGoInv.lt_of(po, r, 0n, n, inv)
  +u = PermGoInv.uniq_of(po, r, 0n, n, inv)
  +d_ok = Equal.trans(Bool, Nat.is_eq(M.Rng.draws_of(r1), Nat.add(M.Rng.draws_of(r), n)), Nat.is_eq(Nat.add(M.Rng.draws_of(r), n), Nat.add(M.Rng.draws_of(r), n)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, Nat.add(M.Rng.draws_of(r), n)), M.Rng.draws_of(r1), Nat.add(M.Rng.draws_of(r), n), de), N.is_eq_same(Nat.add(M.Rng.draws_of(r), n)))
  +l_ok = Equal.trans(Bool, Nat.is_eq(M.NatList.len(idxs), n), Nat.is_eq(n, n), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, n), M.NatList.len(idxs), n, le), N.is_eq_same(n))
  and_intro(Nat.is_eq(M.Rng.draws_of(r1), Nat.add(M.Rng.draws_of(r), n)), Bool.and(Nat.is_eq(M.NatList.len(idxs), n), Bool.and(M.NatList.all_lt(idxs, n), M.NatList.all_unique(idxs))), d_ok, and_intro(Nat.is_eq(M.NatList.len(idxs), n), Bool.and(M.NatList.all_lt(idxs, n), M.NatList.all_unique(idxs)), l_ok, and_intro(M.NatList.all_lt(idxs, n), M.NatList.all_unique(idxs), lt, u)))

# --- Law 12: filter_by_weight partition ---

def pdlist_take_drop(+xs: +List<M.PillarDeleg>, +n: Nat) -> {M.PDList.append(M.PDList.take(xs, n), M.PDList.drop(xs, n)) == xs : +List<M.PillarDeleg>}:
  match xs n:
    case _ 0n:
      {==}
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      %pdlist_take_drop(t, np) : {Con{h, M.PDList.append(M.PDList.take(t, np), M.PDList.drop(t, np))} == Con{h, _} : +List<M.PillarDeleg>}
      {==}

def pdlist_len_append(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>) -> {M.SortPD.len(M.PDList.append(xs, ys)) == Nat.add(M.SortPD.len(xs), M.SortPD.len(ys)) : Nat}:
  match xs:
    case Nil{}:
      {==}
    case Con{_, t}:
      %pdlist_len_append(t, ys) : {1n+M.SortPD.len(M.PDList.append(t, ys)) == 1n+_ : Nat}
      {==}

def pdlist_len_take(+xs: +List<M.PillarDeleg>, +n: Nat, e: {Nat.is_le(n, M.SortPD.len(xs)) == True{} : Bool}) -> {M.SortPD.len(M.PDList.take(xs, n)) == n : Nat}:
  match xs n:
    case _ 0n:
      {==}
    case Nil{} 1n+np:
      Empty.absurd({0n == 1n+np : Nat}, N.false_is_not_true(e))
    case Con{_, t} 1n+np:
      %pdlist_len_take(t, np, e) : {1n+M.SortPD.len(M.PDList.take(t, np)) == 1n+_ : Nat}
      {==}

def filter_by_weight_ok_go(+delegs: +List<M.PillarDeleg>, +node_count: Nat, +le: Bool, ele: {Nat.is_le(M.SortPD.len(delegs), node_count) == le : Bool}) -> {Bool.and(Nat.is_eq(Nat.add(M.SortPD.len(M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count)))), M.SortPD.len(M.SplitPD.gb_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count))))), M.SortPD.len(delegs)), Bool.pick(Bool, le, Bool.and(M.SortPD.eq(M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count))), delegs), Nat.is_eq(M.SortPD.len(M.SplitPD.gb_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count)))), 0n)), Bool.and(Nat.is_eq(M.SortPD.len(M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count)))), node_count), Bool.and(M.SortPD.spec_ordered(M.PDList.append(M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count))), M.SplitPD.gb_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count))))), M.SortPD.eq(M.PDList.append(M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count))), M.SplitPD.gb_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), node_count)))), M.SortPD.sort(delegs)))))) == True{} : Bool}:
  match le:
    case True{}:
      +c_eq = Equal.trans(Bool, Nat.is_eq(Nat.add(M.SortPD.len(delegs), 0n), M.SortPD.len(delegs)), Nat.is_eq(M.SortPD.len(delegs), M.SortPD.len(delegs)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, M.SortPD.len(delegs)), Nat.add(M.SortPD.len(delegs), 0n), M.SortPD.len(delegs), N.add_zero(M.SortPD.len(delegs))), N.is_eq_same(M.SortPD.len(delegs)))
      and_intro(Nat.is_eq(Nat.add(M.SortPD.len(delegs), 0n), M.SortPD.len(delegs)), Bool.and(M.SortPD.eq(delegs, delegs), True{}), c_eq, and_intro(M.SortPD.eq(delegs, delegs), True{}, sortpd_eq_refl(delegs), {==}))
    case False{}:
      +s = M.SortPD.sort(delegs)
      +ga = M.PDList.take(s, node_count)
      +gb = M.PDList.drop(s, node_count)
      +cat = M.PDList.append(ga, gb)
      +cat_eq = pdlist_take_drop(s, node_count)
      +sum_eq = Equal.trans(Nat, Nat.add(M.SortPD.len(ga), M.SortPD.len(gb)), M.SortPD.len(cat), M.SortPD.len(delegs), Equal.sym(Nat, M.SortPD.len(cat), Nat.add(M.SortPD.len(ga), M.SortPD.len(gb)), pdlist_len_append(ga, gb)), Equal.trans(Nat, M.SortPD.len(cat), M.SortPD.len(s), M.SortPD.len(delegs), Equal.cong(+List<M.PillarDeleg>, Nat, ys => M.SortPD.len(ys), cat, s, cat_eq), sort_len(delegs)))
      +c_ok = Equal.trans(Bool, Nat.is_eq(Nat.add(M.SortPD.len(ga), M.SortPD.len(gb)), M.SortPD.len(delegs)), Nat.is_eq(M.SortPD.len(delegs), M.SortPD.len(delegs)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, M.SortPD.len(delegs)), Nat.add(M.SortPD.len(ga), M.SortPD.len(gb)), M.SortPD.len(delegs), sum_eq), N.is_eq_same(M.SortPD.len(delegs)))
      +gt_d = is_gt_of_le_false(M.SortPD.len(delegs), node_count, ele)
      +lt_nc = Equal.trans(Bool, Nat.is_lt(node_count, M.SortPD.len(delegs)), Nat.is_gt(M.SortPD.len(delegs), node_count), True{}, Equal.sym(Bool, Nat.is_gt(M.SortPD.len(delegs), node_count), Nat.is_lt(node_count, M.SortPD.len(delegs)), A.cmp_swap_lt_gt(M.SortPD.len(delegs), node_count)), gt_d)
      +le_nc = Equal.trans(Bool, Nat.is_le(node_count, M.SortPD.len(s)), Nat.is_le(node_count, M.SortPD.len(delegs)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(node_count, k), M.SortPD.len(s), M.SortPD.len(delegs), sort_len(delegs)), lt_to_le(node_count, M.SortPD.len(delegs), lt_nc))
      +ga_l = pdlist_len_take(s, node_count, le_nc)
      +ga_ok = Equal.trans(Bool, Nat.is_eq(M.SortPD.len(ga), node_count), Nat.is_eq(node_count, node_count), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, node_count), M.SortPD.len(ga), node_count, ga_l), N.is_eq_same(node_count))
      +ord_ok = Equal.trans(Bool, M.SortPD.spec_ordered(cat), M.SortPD.spec_ordered(s), True{}, Equal.cong(+List<M.PillarDeleg>, Bool, ys => M.SortPD.spec_ordered(ys), cat, s, cat_eq), sort_ordered(delegs))
      +eq_ok = Equal.trans(Bool, M.SortPD.eq(cat, s), M.SortPD.eq(s, s), True{}, Equal.cong(+List<M.PillarDeleg>, Bool, ys => M.SortPD.eq(ys, s), cat, s, cat_eq), sortpd_eq_refl(s))
      and_intro(Nat.is_eq(Nat.add(M.SortPD.len(ga), M.SortPD.len(gb)), M.SortPD.len(delegs)), Bool.and(Nat.is_eq(M.SortPD.len(ga), node_count), Bool.and(M.SortPD.spec_ordered(cat), M.SortPD.eq(cat, s))), c_ok, and_intro(Nat.is_eq(M.SortPD.len(ga), node_count), Bool.and(M.SortPD.spec_ordered(cat), M.SortPD.eq(cat, s)), ga_ok, and_intro(M.SortPD.spec_ordered(cat), M.SortPD.eq(cat, s), ord_ok, eq_ok)))

# Law 12
def Laws.filter_by_weight_top_n_and_reserve_partition(delegs, node_count):
  filter_by_weight_ok_go(delegs, node_count, Nat.is_le(M.SortPD.len(delegs), node_count), {==})

# --- Law 13: Exact slot count & sort-invariance ---

def pdlist_len_gather(+xs: +List<M.PillarDeleg>, +idxs: +List<Nat>) -> {M.SortPD.len(M.PDList.gather(xs, idxs)) == M.NatList.len(idxs) : Nat}:
  match idxs:
    case Nil{}:
      {==}
    case Con{_, t}:
      %pdlist_len_gather(xs, t) : {1n+M.SortPD.len(M.PDList.gather(xs, t)) == 1n+_ : Nat}
      {==}

def natlist_len_take(+xs: +List<Nat>, +n: Nat, e: {Nat.is_le(n, M.NatList.len(xs)) == True{} : Bool}) -> {M.NatList.len(M.NatList.take(xs, n)) == n : Nat}:
  match xs n:
    case _ 0n:
      {==}
    case Nil{} 1n+np:
      Empty.absurd({0n == 1n+np : Nat}, N.false_is_not_true(e))
    case Con{_, t} 1n+np:
      %natlist_len_take(t, np, e) : {1n+M.NatList.len(M.NatList.take(t, np)) == 1n+_ : Nat}
      {==}

def natlist_len_drop(+xs: +List<Nat>, +n: Nat) -> {M.NatList.len(M.NatList.drop(xs, n)) == Nat.sub(M.NatList.len(xs), n) : Nat}:
  match xs n:
    case Nil{} 0n:
      {==}
    case Nil{} 1n+_:
      {==}
    case Con{_, t} 0n:
      {==}
    case Con{_, t} 1n+np:
      natlist_len_drop(t, np)

def sub_add_cancel_le(+a: Nat, +b: Nat, e: {Nat.is_le(b, a) == True{} : Bool}) -> {Nat.add(Nat.sub(a, b), b) == a : Nat}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({1n+bp == 0n : Nat}, N.false_is_not_true(e))
    case 1n+ap 0n:
      N.add_zero(1n+ap)
    case 1n+ap 1n+bp:
      Equal.trans(Nat, Nat.add(Nat.sub(ap, bp), 1n+bp), 1n+Nat.add(Nat.sub(ap, bp), bp), 1n+ap, N.add_succ(Nat.sub(ap, bp), bp), Equal.cong(Nat, Nat, k => 1n+k, Nat.add(Nat.sub(ap, bp), bp), ap, sub_add_cancel_le(ap, bp, e)))

def sub_self_zero(+a: Nat) -> {Nat.sub(a, a) == 0n : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      sub_self_zero(ap)

def le_add_r(+a: Nat, +b: Nat) -> {Nat.is_le(a, Nat.add(a, b)) == True{} : Bool}:
  match a:
    case 0n:
      A.le_zero(b)
    case 1n+ap:
      le_add_r(ap, b)

def le_add_l(+a: Nat, +b: Nat) -> {Nat.is_le(b, Nat.add(a, b)) == True{} : Bool}:
  %N.add_comm(b, a) : {Nat.is_le(b, _) == True{} : Bool}
  le_add_r(b, a)

def le_add_mono_l(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_le(Nat.add(a, c), Nat.add(b, c)) == True{} : Bool}:
  match a b:
    case 0n _:
      le_add_l(b, c)
    case 1n+ap 0n:
      Empty.absurd({Nat.is_le(1n+Nat.add(ap, c), c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp:
      le_add_mono_l(ap, bp, c, ab)

def le_add_mono_r(+c: Nat, +a: Nat, +b: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_le(Nat.add(c, a), Nat.add(c, b)) == True{} : Bool}:
  match c:
    case 0n:
      ab
    case 1n+cp:
      le_add_mono_r(cp, a, b, ab)

def sub_sub_le(+a: Nat, +b: Nat, e: {Nat.is_le(b, a) == True{} : Bool}) -> {Nat.sub(a, Nat.sub(a, b)) == b : Nat}:
  %sub_add_cancel_le(a, b, e) : {Nat.sub(_, Nat.sub(a, b)) == b : Nat}
  sub_add_l(Nat.sub(a, b), b)

def small_step_len_go(+ga: +List<M.PillarDeleg>, +total: Nat, +seed: Nat, +fp: Nat, +acc: +List<M.PillarDeleg>, +r: M.Rng, +d: Nat, +need: Bool, en: {Nat.is_lt(M.SortPD.len(acc), total) == need : Bool}, ga_pos: {Nat.is_le(1n, M.SortPD.len(ga)) == True{} : Bool}, reach: {Nat.is_le(total, Nat.add(M.SortPD.len(acc), 1n+fp)) == True{} : Bool}) -> {Nat.is_le(total, Nat.add(M.SortPD.len(M.SmallState.acc_of(M.Election.small_step(need, ga, seed, M.SmallState{acc, r, d}))), fp)) == True{} : Bool}:
  match need:
    case False{}:
      +tot_le_acc = is_le_of_not_lt(M.SortPD.len(acc), total, en)
      le_trans(total, M.SortPD.len(acc), Nat.add(M.SortPD.len(acc), fp), tot_le_acc, le_add_r(M.SortPD.len(acc), fp))
    case True{}:
      +po = M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga))
      +p_len = PermGoInv.len_of(po, M.Rng.init(seed), 0n, M.SortPD.len(ga), perm_inv(M.Rng.init(seed), M.SortPD.len(ga)))
      +g_len = Equal.trans(Nat, M.SortPD.len(M.PDList.gather(ga, M.PermOut.idxs_of(po))), M.NatList.len(M.PermOut.idxs_of(po)), M.SortPD.len(ga), pdlist_len_gather(ga, M.PermOut.idxs_of(po)), p_len)
      +acc1_len = Equal.trans(Nat, M.SortPD.len(M.PDList.append(acc, M.PDList.gather(ga, M.PermOut.idxs_of(po)))), Nat.add(M.SortPD.len(acc), M.SortPD.len(M.PDList.gather(ga, M.PermOut.idxs_of(po)))), Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), pdlist_len_append(acc, M.PDList.gather(ga, M.PermOut.idxs_of(po))), Equal.cong(Nat, Nat, k => Nat.add(M.SortPD.len(acc), k), M.SortPD.len(M.PDList.gather(ga, M.PermOut.idxs_of(po))), M.SortPD.len(ga), g_len))
      +step1 = le_add_mono_r(M.SortPD.len(acc), 1n, M.SortPD.len(ga), ga_pos)
      +step2 = Equal.trans(Bool, Nat.is_le(1n+M.SortPD.len(acc), Nat.add(M.SortPD.len(acc), M.SortPD.len(ga))), Nat.is_le(Nat.add(M.SortPD.len(acc), 1n), Nat.add(M.SortPD.len(acc), M.SortPD.len(ga))), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(k, Nat.add(M.SortPD.len(acc), M.SortPD.len(ga))), 1n+M.SortPD.len(acc), Nat.add(M.SortPD.len(acc), 1n), Equal.sym(Nat, Nat.add(M.SortPD.len(acc), 1n), 1n+M.SortPD.len(acc), Equal.trans(Nat, Nat.add(M.SortPD.len(acc), 1n), 1n+Nat.add(M.SortPD.len(acc), 0n), 1n+M.SortPD.len(acc), N.add_succ(M.SortPD.len(acc), 0n), Equal.cong(Nat, Nat, k => 1n+k, Nat.add(M.SortPD.len(acc), 0n), M.SortPD.len(acc), N.add_zero(M.SortPD.len(acc)))))), step1)
      +step3 = le_add_mono_l(1n+M.SortPD.len(acc), Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), fp, step2)
      +step4 = Equal.trans(Bool, Nat.is_le(Nat.add(M.SortPD.len(acc), 1n+fp), Nat.add(Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), fp)), Nat.is_le(1n+Nat.add(M.SortPD.len(acc), fp), Nat.add(Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), fp)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(k, Nat.add(Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), fp)), Nat.add(M.SortPD.len(acc), 1n+fp), 1n+Nat.add(M.SortPD.len(acc), fp), N.add_succ(M.SortPD.len(acc), fp)), step3)
      +step5 = le_trans(total, Nat.add(M.SortPD.len(acc), 1n+fp), Nat.add(Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), fp), reach, step4)
      Equal.trans(Bool, Nat.is_le(total, Nat.add(M.SortPD.len(M.PDList.append(acc, M.PDList.gather(ga, M.PermOut.idxs_of(po)))), fp)), Nat.is_le(total, Nat.add(Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), fp)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(total, Nat.add(k, fp)), M.SortPD.len(M.PDList.append(acc, M.PDList.gather(ga, M.PermOut.idxs_of(po)))), Nat.add(M.SortPD.len(acc), M.SortPD.len(ga)), acc1_len), step5)

def small_go_reaches(+fuel: Nat, +ga: +List<M.PillarDeleg>, +total: Nat, +seed: Nat, +st: M.SmallState, +ga_pos: {Nat.is_le(1n, M.SortPD.len(ga)) == True{} : Bool}, reach: {Nat.is_le(total, Nat.add(M.SortPD.len(M.SmallState.acc_of(st)), fuel)) == True{} : Bool}) -> {Nat.is_le(total, M.SortPD.len(M.SmallState.acc_of(M.Election.filter_random_small_go(fuel, ga, total, seed, st)))) == True{} : Bool}:
  match fuel st:
    case 0n M.SmallState{acc, _, _}:
      Equal.trans(Bool, Nat.is_le(total, M.SortPD.len(acc)), Nat.is_le(total, Nat.add(M.SortPD.len(acc), 0n)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(total, k), M.SortPD.len(acc), Nat.add(M.SortPD.len(acc), 0n), Equal.sym(Nat, Nat.add(M.SortPD.len(acc), 0n), M.SortPD.len(acc), N.add_zero(M.SortPD.len(acc)))), reach)
    case 1n+fp M.SmallState{acc, r, d}:
      +need = Nat.is_lt(M.SortPD.len(acc), total)
      +next_reach = small_step_len_go(ga, total, seed, fp, acc, r, d, need, {==}, ga_pos, reach)
      small_go_reaches(fp, ga, total, seed, M.Election.small_step(need, ga, seed, M.SmallState{acc, r, d}), ga_pos, next_reach)

def filter_random_small_len(+ga: +List<M.PillarDeleg>, +total: Nat, +seed: Nat, ga_pos: {Nat.is_le(1n, M.SortPD.len(ga)) == True{} : Bool}) -> {M.SortPD.len(M.SelOut.sel_of(M.Election.filter_random_small(ga, total, seed))) == total : Nat}:
  +st = M.Election.filter_random_small_go(total, ga, total, seed, M.SmallState{Nil{}, M.Rng.init(seed), 0n})
  pdlist_len_take(M.SmallState.acc_of(st), total, small_go_reaches(total, ga, total, seed, M.SmallState{Nil{}, M.Rng.init(seed), 0n}, ga_pos, le_refl(total)))

def pdlist_append_nil_r(+xs: +List<M.PillarDeleg>) -> {M.PDList.append(xs, Nil{}) == xs : +List<M.PillarDeleg>}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, r => Con{h, r}, M.PDList.append(t, Nil{}), t, pdlist_append_nil_r(t))

def pdlist_append_assoc(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +zs: +List<M.PillarDeleg>) -> {M.PDList.append(M.PDList.append(xs, ys), zs) == M.PDList.append(xs, M.PDList.append(ys, zs)) : +List<M.PillarDeleg>}:
  match xs:
    case Nil{}:
      {==}
    case Con{h, t}:
      Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, r => Con{h, r}, M.PDList.append(M.PDList.append(t, ys), zs), M.PDList.append(t, M.PDList.append(ys, zs)), pdlist_append_assoc(t, ys, zs))

def repeat_block_snoc(+k: Nat, +blk: +List<M.PillarDeleg>) -> {M.PDList.append(M.Election.repeat_block(k, blk), blk) == M.Election.repeat_block(1n+k, blk) : +List<M.PillarDeleg>}:
  match k:
    case 0n:
      Equal.sym(+List<M.PillarDeleg>, M.PDList.append(blk, Nil{}), blk, pdlist_append_nil_r(blk))
    case 1n+kp:
      Equal.trans(+List<M.PillarDeleg>,
        M.PDList.append(M.PDList.append(blk, M.Election.repeat_block(kp, blk)), blk),
        M.PDList.append(blk, M.PDList.append(M.Election.repeat_block(kp, blk), blk)),
        M.PDList.append(blk, M.Election.repeat_block(1n+kp, blk)),
        pdlist_append_assoc(blk, M.Election.repeat_block(kp, blk), blk),
        Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, r => M.PDList.append(blk, r), M.PDList.append(M.Election.repeat_block(kp, blk), blk), M.Election.repeat_block(1n+kp, blk), repeat_block_snoc(kp, blk)))

def repeat_block_add(+a: Nat, +b: Nat, +blk: +List<M.PillarDeleg>) -> {M.Election.repeat_block(Nat.add(a, b), blk) == M.PDList.append(M.Election.repeat_block(a, blk), M.Election.repeat_block(b, blk)) : +List<M.PillarDeleg>}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      Equal.trans(+List<M.PillarDeleg>,
        M.PDList.append(blk, M.Election.repeat_block(Nat.add(ap, b), blk)),
        M.PDList.append(blk, M.PDList.append(M.Election.repeat_block(ap, blk), M.Election.repeat_block(b, blk))),
        M.PDList.append(M.PDList.append(blk, M.Election.repeat_block(ap, blk)), M.Election.repeat_block(b, blk)),
        Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, r => M.PDList.append(blk, r), M.Election.repeat_block(Nat.add(ap, b), blk), M.PDList.append(M.Election.repeat_block(ap, blk), M.Election.repeat_block(b, blk)), repeat_block_add(ap, b, blk)),
        Equal.sym(+List<M.PillarDeleg>, M.PDList.append(M.PDList.append(blk, M.Election.repeat_block(ap, blk)), M.Election.repeat_block(b, blk)), M.PDList.append(blk, M.PDList.append(M.Election.repeat_block(ap, blk), M.Election.repeat_block(b, blk))), pdlist_append_assoc(blk, M.Election.repeat_block(ap, blk), M.Election.repeat_block(b, blk))))

def pdlist_take_zero(+ys: +List<M.PillarDeleg>) -> {M.PDList.take(ys, 0n) == Nil{} : +List<M.PillarDeleg>}:
  match ys:
    case Nil{}:
      {==}
    case Con{_, _}:
      {==}

def pdlist_take_append_le(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +n: Nat, le: {Nat.is_le(n, M.SortPD.len(xs)) == True{} : Bool}) -> {M.PDList.take(M.PDList.append(xs, ys), n) == M.PDList.take(xs, n) : +List<M.PillarDeleg>}:
  match xs n:
    case Nil{} 0n:
      pdlist_take_zero(ys)
    case Con{_, _} 0n:
      {==}
    case Nil{} 1n+np:
      Empty.absurd({M.PDList.take(ys, 1n+np) == Nil{} : +List<M.PillarDeleg>}, N.false_is_not_true(le))
    case Con{h, t} 1n+np:
      Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, r => Con{h, r}, M.PDList.take(M.PDList.append(t, ys), np), M.PDList.take(t, np), pdlist_take_append_le(t, ys, np, le))

type SmallPeriodic<+st: M.SmallState, +blk: +List<M.PillarDeleg>, +total: Nat, +fuel: Nat> is Data:
  SmallPeriodic{
    k: Nat,
    k_le: {Nat.is_le(Nat.add(k, fuel), total) == True{} : Bool},
    acc_eq: {M.SmallState.acc_of(st) == M.Election.repeat_block(k, blk) : +List<M.PillarDeleg>}
  }

def small_step_periodic(+ga: +List<M.PillarDeleg>, +total: Nat, +seed: Nat, +fp: Nat, +acc: +List<M.PillarDeleg>, +r: M.Rng, +d: Nat, +need: Bool, +k: Nat, k_le: {Nat.is_le(Nat.add(k, 1n+fp), total) == True{} : Bool}, acc_eq: {acc == M.Election.repeat_block(k, M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga))))) : +List<M.PillarDeleg>}) -> SmallPeriodic<M.Election.small_step(need, ga, seed, M.SmallState{acc, r, d}), M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga)))), total, fp>:
  match need:
    case False{}:
      +fp_le = le_add_mono_r(k, fp, 1n+fp, lt_to_le(fp, 1n+fp, lt_succ_self(fp)))
      SmallPeriodic{k, le_trans(Nat.add(k, fp), Nat.add(k, 1n+fp), total, fp_le, k_le), acc_eq}
    case True{}:
      +blk = M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga))))
      +k1_le = Equal.trans(Bool, Nat.is_le(Nat.add(1n+k, fp), total), Nat.is_le(Nat.add(k, 1n+fp), total), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, total), 1n+Nat.add(k, fp), Nat.add(k, 1n+fp), Equal.sym(Nat, Nat.add(k, 1n+fp), 1n+Nat.add(k, fp), N.add_succ(k, fp))), k_le)
      +acc1_eq = Equal.trans(+List<M.PillarDeleg>, M.PDList.append(acc, blk), M.PDList.append(M.Election.repeat_block(k, blk), blk), M.Election.repeat_block(1n+k, blk), Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, r0 => M.PDList.append(r0, blk), acc, M.Election.repeat_block(k, blk), acc_eq), repeat_block_snoc(k, blk))
      SmallPeriodic{1n+k, k1_le, acc1_eq}

def small_go_periodic(+fuel: Nat, +ga: +List<M.PillarDeleg>, +total: Nat, +seed: Nat, +st: M.SmallState, sp: SmallPeriodic<st, M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga)))), total, fuel>) -> SmallPeriodic<M.Election.filter_random_small_go(fuel, ga, total, seed, st), M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga)))), total, 0n>:
  match fuel st sp:
    case 0n M.SmallState{_, _, _} SmallPeriodic{k, k_le, acc_eq}:
      SmallPeriodic{k, k_le, acc_eq}
    case 1n+fp M.SmallState{acc, r, d} SmallPeriodic{k, k_le, acc_eq}:
      +need = Nat.is_lt(M.SortPD.len(acc), total)
      small_go_periodic(fp, ga, total, seed, M.Election.small_step(need, ga, seed, M.SmallState{acc, r, d}), small_step_periodic(ga, total, seed, fp, acc, r, d, need, k, k_le, acc_eq))

def filter_random_small_repeats_fin(+ga: +List<M.PillarDeleg>, +total: Nat, +seed: Nat, +st: M.SmallState, +sp: SmallPeriodic<st, M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga)))), total, 0n>, reach: {Nat.is_le(total, M.SortPD.len(M.SmallState.acc_of(st))) == True{} : Bool}) -> {M.PDList.take(M.SmallState.acc_of(st), total) == M.PDList.take(M.Election.repeat_block(total, M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga))))), total) : +List<M.PillarDeleg>}:
  match sp:
    case SmallPeriodic{k, k0_le, acc_eq}:
      +blk = M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga))))
      +k_le = Equal.trans(Bool, Nat.is_le(k, total), Nat.is_le(Nat.add(k, 0n), total), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, total), k, Nat.add(k, 0n), Equal.sym(Nat, Nat.add(k, 0n), k, N.add_zero(k))), k0_le)
      +tot_split = Equal.trans(Nat, Nat.add(k, Nat.sub(total, k)), Nat.add(Nat.sub(total, k), k), total, N.add_comm(k, Nat.sub(total, k)), sub_add_cancel_le(total, k, k_le))
      +rb_split = Equal.trans(+List<M.PillarDeleg>, M.Election.repeat_block(total, blk), M.Election.repeat_block(Nat.add(k, Nat.sub(total, k)), blk), M.PDList.append(M.Election.repeat_block(k, blk), M.Election.repeat_block(Nat.sub(total, k), blk)), Equal.cong(Nat, +List<M.PillarDeleg>, n => M.Election.repeat_block(n, blk), total, Nat.add(k, Nat.sub(total, k)), Equal.sym(Nat, Nat.add(k, Nat.sub(total, k)), total, tot_split)), repeat_block_add(k, Nat.sub(total, k), blk))
      +tot_le_rbk = Equal.trans(Bool, Nat.is_le(total, M.SortPD.len(M.Election.repeat_block(k, blk))), Nat.is_le(total, M.SortPD.len(M.SmallState.acc_of(st))), True{}, Equal.cong(+List<M.PillarDeleg>, Bool, ys => Nat.is_le(total, M.SortPD.len(ys)), M.Election.repeat_block(k, blk), M.SmallState.acc_of(st), Equal.sym(+List<M.PillarDeleg>, M.SmallState.acc_of(st), M.Election.repeat_block(k, blk), acc_eq)), reach)
      +tk_eq = Equal.trans(+List<M.PillarDeleg>, M.PDList.take(M.Election.repeat_block(total, blk), total), M.PDList.take(M.PDList.append(M.Election.repeat_block(k, blk), M.Election.repeat_block(Nat.sub(total, k), blk)), total), M.PDList.take(M.Election.repeat_block(k, blk), total), Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, ys => M.PDList.take(ys, total), M.Election.repeat_block(total, blk), M.PDList.append(M.Election.repeat_block(k, blk), M.Election.repeat_block(Nat.sub(total, k), blk)), rb_split), pdlist_take_append_le(M.Election.repeat_block(k, blk), M.Election.repeat_block(Nat.sub(total, k), blk), total, tot_le_rbk))
      Equal.trans(+List<M.PillarDeleg>, M.PDList.take(M.SmallState.acc_of(st), total), M.PDList.take(M.Election.repeat_block(k, blk), total), M.PDList.take(M.Election.repeat_block(total, blk), total), Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, ys => M.PDList.take(ys, total), M.SmallState.acc_of(st), M.Election.repeat_block(k, blk), acc_eq), Equal.sym(+List<M.PillarDeleg>, M.PDList.take(M.Election.repeat_block(total, blk), total), M.PDList.take(M.Election.repeat_block(k, blk), total), tk_eq))

def mk_small_state(+acc: +List<M.PillarDeleg>, +r: M.Rng, +d: Nat) -> M.SmallState:
  M.SmallState{acc, r, d}

def filter_random_small_repeats(+ga: +List<M.PillarDeleg>, +total: Nat, +seed: Nat, ga_pos: {Nat.is_le(1n, M.SortPD.len(ga)) == True{} : Bool}) -> {M.SelOut.sel_of(M.Election.filter_random_small(ga, total, seed)) == M.PDList.take(M.Election.repeat_block(total, M.PDList.gather(ga, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga))))), total) : +List<M.PillarDeleg>}:
  +st0 = mk_small_state(Nil{}, M.Rng.init(seed), 0n)
  +st_fin = M.Election.filter_random_small_go(total, ga, total, seed, st0)
  +sp = small_go_periodic(total, ga, total, seed, st0, SmallPeriodic{0n, le_refl(total), {==}})
  +reach = small_go_reaches(total, ga, total, seed, st0, ga_pos, le_refl(total))
  filter_random_small_repeats_fin(ga, total, seed, st_fin, sp, reach)

def filter_random_full_len(+ga: +List<M.PillarDeleg>, +gb: +List<M.PillarDeleg>, +total: Nat, +rand_count: Nat, +seed: Nat, +le_rc: {Nat.is_le(rand_count, total) == True{} : Bool}) -> {M.SortPD.len(M.SelOut.sel_of(M.Election.filter_random_full(ga, gb, total, rand_count, seed))) == total : Nat}:
  +top_total = Nat.sub(total, rand_count)
  +po1 = M.Rng.perm(M.Rng.init(seed), total)
  +top_idxs = M.PermOut.idxs_of(po1)
  +p1_len = PermGoInv.len_of(po1, M.Rng.init(seed), 0n, total, perm_inv(M.Rng.init(seed), total))
  +tt_le_tot = Equal.trans(Bool, Nat.is_le(top_total, total), Nat.is_le(top_total, Nat.add(top_total, rand_count)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(top_total, k), total, Nat.add(top_total, rand_count), Equal.sym(Nat, Nat.add(top_total, rand_count), total, sub_add_cancel_le(total, rand_count, le_rc))), le_add_r(top_total, rand_count))
  +tt_le_p1 = Equal.trans(Bool, Nat.is_le(top_total, M.NatList.len(top_idxs)), Nat.is_le(top_total, total), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(top_total, k), M.NatList.len(top_idxs), total, p1_len), tt_le_tot)
  +top_len = Equal.trans(Nat, M.SortPD.len(M.PDList.gather(ga, M.NatList.take(top_idxs, top_total))), M.NatList.len(M.NatList.take(top_idxs, top_total)), top_total, pdlist_len_gather(ga, M.NatList.take(top_idxs, top_total)), natlist_len_take(top_idxs, top_total, tt_le_p1))
  +drop_len = Equal.trans(Nat, M.NatList.len(M.NatList.drop(top_idxs, top_total)), Nat.sub(M.NatList.len(top_idxs), top_total), rand_count, natlist_len_drop(top_idxs, top_total), Equal.trans(Nat, Nat.sub(M.NatList.len(top_idxs), top_total), Nat.sub(total, top_total), rand_count, Equal.cong(Nat, Nat, k => Nat.sub(k, top_total), M.NatList.len(top_idxs), total, p1_len), sub_sub_le(total, rand_count, le_rc)))
  +ga_u = M.PDList.gather(ga, M.NatList.drop(top_idxs, top_total))
  +ga_u_len = Equal.trans(Nat, M.SortPD.len(ga_u), M.NatList.len(M.NatList.drop(top_idxs, top_total)), rand_count, pdlist_len_gather(ga, M.NatList.drop(top_idxs, top_total)), drop_len)
  +gb_ext = M.PDList.append(gb, ga_u)
  +gb_ext_len = Equal.trans(Nat, M.SortPD.len(gb_ext), Nat.add(M.SortPD.len(gb), M.SortPD.len(ga_u)), Nat.add(M.SortPD.len(gb), rand_count), pdlist_len_append(gb, ga_u), Equal.cong(Nat, Nat, k => Nat.add(M.SortPD.len(gb), k), M.SortPD.len(ga_u), rand_count, ga_u_len))
  +po2 = M.Rng.perm(M.Rng.init(1n+seed), M.SortPD.len(gb_ext))
  +p2_len = PermGoInv.len_of(po2, M.Rng.init(1n+seed), 0n, M.SortPD.len(gb_ext), perm_inv(M.Rng.init(1n+seed), M.SortPD.len(gb_ext)))
  +rc_le_gb = Equal.trans(Bool, Nat.is_le(rand_count, M.SortPD.len(gb_ext)), Nat.is_le(rand_count, Nat.add(M.SortPD.len(gb), rand_count)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(rand_count, k), M.SortPD.len(gb_ext), Nat.add(M.SortPD.len(gb), rand_count), gb_ext_len), le_add_l(M.SortPD.len(gb), rand_count))
  +rc_le_p2 = Equal.trans(Bool, Nat.is_le(rand_count, M.NatList.len(M.PermOut.idxs_of(po2))), Nat.is_le(rand_count, M.SortPD.len(gb_ext)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(rand_count, k), M.NatList.len(M.PermOut.idxs_of(po2)), M.SortPD.len(gb_ext), p2_len), rc_le_gb)
  +rand_len = Equal.trans(Nat, M.SortPD.len(M.PDList.gather(gb_ext, M.NatList.take(M.PermOut.idxs_of(po2), rand_count))), M.NatList.len(M.NatList.take(M.PermOut.idxs_of(po2), rand_count)), rand_count, pdlist_len_gather(gb_ext, M.NatList.take(M.PermOut.idxs_of(po2), rand_count)), natlist_len_take(M.PermOut.idxs_of(po2), rand_count, rc_le_p2))
  +top_sel = M.PDList.gather(ga, M.NatList.take(top_idxs, top_total))
  +rand_sel = M.PDList.gather(gb_ext, M.NatList.take(M.PermOut.idxs_of(po2), rand_count))
  Equal.trans(Nat, M.SortPD.len(M.PDList.append(top_sel, rand_sel)), Nat.add(M.SortPD.len(top_sel), M.SortPD.len(rand_sel)), total, pdlist_len_append(top_sel, rand_sel), Equal.trans(Nat, Nat.add(M.SortPD.len(top_sel), M.SortPD.len(rand_sel)), Nat.add(top_total, rand_count), total, Equal.trans(Nat, Nat.add(M.SortPD.len(top_sel), M.SortPD.len(rand_sel)), Nat.add(top_total, M.SortPD.len(rand_sel)), Nat.add(top_total, rand_count), Equal.cong(Nat, Nat, k => Nat.add(k, M.SortPD.len(rand_sel)), M.SortPD.len(top_sel), top_total, top_len), Equal.cong(Nat, Nat, k => Nat.add(top_total, k), M.SortPD.len(rand_sel), rand_count, rand_len)), sub_add_cancel_le(total, rand_count, le_rc)))

def filter_random_len_go(+ga: +List<M.PillarDeleg>, +gb: +List<M.PillarDeleg>, +total: Nat, +rand_count: Nat, +seed: Nat, +is_small: Bool, es: {Nat.is_lt(M.SortPD.len(ga), total) == is_small : Bool}, ga_pos: {Nat.is_le(1n, M.SortPD.len(ga)) == True{} : Bool}, le_rc: {Nat.is_le(rand_count, total) == True{} : Bool}) -> {M.SortPD.len(M.SelOut.sel_of(Bool.pick(M.SelOut, is_small, M.Election.filter_random_small(ga, total, seed), M.Election.filter_random_full(ga, gb, total, rand_count, seed)))) == total : Nat}:
  match is_small:
    case True{}:
      filter_random_small_len(ga, total, seed, ga_pos)
    case False{}:
      filter_random_full_len(ga, gb, total, rand_count, seed, le_rc)

def shuffle_order_len(+selected: +List<M.PillarDeleg>, +prior_draws: Nat, +seed: Nat) -> {M.Election.result_len(M.Election.shuffle_order(selected, prior_draws, seed)) == Some{M.SortPD.len(selected)} : Maybe<&2, Nat>}:
  +po3 = M.Rng.perm(M.Rng.init(seed), M.SortPD.len(selected))
  +p3_len = PermGoInv.len_of(po3, M.Rng.init(seed), 0n, M.SortPD.len(selected), perm_inv(M.Rng.init(seed), M.SortPD.len(selected)))
  +l = Equal.trans(Nat, M.SortPD.len(M.PDList.gather(selected, M.PermOut.idxs_of(po3))), M.NatList.len(M.PermOut.idxs_of(po3)), M.SortPD.len(selected), pdlist_len_gather(selected, M.PermOut.idxs_of(po3)), p3_len)
  Equal.cong(Nat, Maybe<&2, Nat>, k => Some{k}, M.SortPD.len(M.PDList.gather(selected, M.PermOut.idxs_of(po3))), M.SortPD.len(selected), l)

def filter_by_weight_ga_pos_go(+h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +nc: Nat, +le: Bool, ele: {Nat.is_le(1n+M.SortPD.len(t), 1n+nc) == le : Bool}) -> {Nat.is_le(1n, M.SortPD.len(M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{Con{h, t}, Nil{}}, M.Election.split_sorted(M.SortPD.sort(Con{h, t}), 1n+nc))))) == True{} : Bool}:
  match le:
    case True{}:
      A.le_zero(M.SortPD.len(t))
    case False{}:
      +s = M.SortPD.sort(Con{h, t})
      +gt_d = is_gt_of_le_false(1n+M.SortPD.len(t), 1n+nc, ele)
      +lt_nc = Equal.trans(Bool, Nat.is_lt(1n+nc, 1n+M.SortPD.len(t)), Nat.is_gt(1n+M.SortPD.len(t), 1n+nc), True{}, Equal.sym(Bool, Nat.is_gt(1n+M.SortPD.len(t), 1n+nc), Nat.is_lt(1n+nc, 1n+M.SortPD.len(t)), A.cmp_swap_lt_gt(1n+M.SortPD.len(t), 1n+nc)), gt_d)
      +le_nc = Equal.trans(Bool, Nat.is_le(1n+nc, M.SortPD.len(s)), Nat.is_le(1n+nc, 1n+M.SortPD.len(t)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(1n+nc, k), M.SortPD.len(s), 1n+M.SortPD.len(t), sort_len(Con{h, t})), lt_to_le(1n+nc, 1n+M.SortPD.len(t), lt_nc))
      +ga_l = pdlist_len_take(s, 1n+nc, le_nc)
      Equal.trans(Bool, Nat.is_le(1n, M.SortPD.len(M.PDList.take(s, 1n+nc))), Nat.is_le(1n, 1n+nc), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(1n, k), M.SortPD.len(M.PDList.take(s, 1n+nc)), 1n+nc, ga_l), A.le_zero(nc))

def select_producers_len(+h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +node_count: Nat, +rand_count: Nat, +seed: Nat, le_rc: {Nat.is_le(rand_count, node_count) == True{} : Bool}) -> {M.Election.result_len(M.Election.select_producers(Con{h, t}, node_count, rand_count, seed)) == Some{node_count} : Maybe<&2, Nat>}:
  match node_count:
    case 0n:
      +sp = M.Election.filter_by_weight(Con{h, t}, 0n)
      +ga = M.SplitPD.ga_of(sp)
      +gb = M.SplitPD.gb_of(sp)
      +ga_s = M.SortPD.sort(ga)
      +gb_s = M.SortPD.sort(gb)
      +so = M.Election.filter_random(ga, gb, 0n, rand_count, seed)
      +is_s_f = is_lt_zero_false(M.SortPD.len(ga_s))
      +so_eq = Equal.cong(Bool, M.SelOut, b => Bool.pick(M.SelOut, b, M.Election.filter_random_small(ga_s, 0n, seed), M.Election.filter_random_full(ga_s, gb_s, 0n, rand_count, seed)), Nat.is_lt(M.SortPD.len(ga_s), 0n), False{}, is_s_f)
      +sel_l = Equal.trans(Nat, M.SortPD.len(M.SelOut.sel_of(so)), M.SortPD.len(M.SelOut.sel_of(M.Election.filter_random_full(ga_s, gb_s, 0n, rand_count, seed))), 0n, Equal.cong(M.SelOut, Nat, x => M.SortPD.len(M.SelOut.sel_of(x)), so, M.Election.filter_random_full(ga_s, gb_s, 0n, rand_count, seed), so_eq), filter_random_full_len(ga_s, gb_s, 0n, rand_count, seed, le_rc))
      Equal.trans(Maybe<&2, Nat>, M.Election.result_len(M.Election.shuffle_order(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed)), Some{M.SortPD.len(M.SelOut.sel_of(so))}, Some{0n}, shuffle_order_len(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed), Equal.cong(Nat, Maybe<&2, Nat>, k => Some{k}, M.SortPD.len(M.SelOut.sel_of(so)), 0n, sel_l))
    case 1n+nc:
      +sp = M.Election.filter_by_weight(Con{h, t}, 1n+nc)
      +ga = M.SplitPD.ga_of(sp)
      +gb = M.SplitPD.gb_of(sp)
      +ga_s = M.SortPD.sort(ga)
      +gb_s = M.SortPD.sort(gb)
      +so = M.Election.filter_random(ga, gb, 1n+nc, rand_count, seed)
      +ga_pos = filter_by_weight_ga_pos_go(h, t, nc, Nat.is_le(1n+M.SortPD.len(t), 1n+nc), {==})
      +ga_s_pos = Equal.trans(Bool, Nat.is_le(1n, M.SortPD.len(ga_s)), Nat.is_le(1n, M.SortPD.len(ga)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(1n, k), M.SortPD.len(ga_s), M.SortPD.len(ga), sort_len(ga)), ga_pos)
      +sel_l = filter_random_len_go(ga_s, gb_s, 1n+nc, rand_count, seed, Nat.is_lt(M.SortPD.len(ga_s), 1n+nc), {==}, ga_s_pos, le_rc)
      Equal.trans(Maybe<&2, Nat>, M.Election.result_len(M.Election.shuffle_order(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed)), Some{M.SortPD.len(M.SelOut.sel_of(so))}, Some{1n+nc}, shuffle_order_len(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed), Equal.cong(Nat, Maybe<&2, Nat>, k => Some{k}, M.SortPD.len(M.SelOut.sel_of(so)), 1n+nc, sel_l))

def election_out_eq_refl(+o: M.ElectionOut) -> {M.ElectionOut.eq(o, o) == True{} : Bool}:
  match o:
    case M.ErrNoActivePillars{}:
      {==}
    case M.ElectOk{ps, d}:
      and_intro(M.SortPD.eq(ps, ps), Nat.is_eq(d, d), sortpd_eq_refl(ps), N.is_eq_same(d))

def select_nonempty_is_body(+ds: +List<M.PillarDeleg>, +node_count: Nat, +rand_count: Nat, +seed: Nat, ne: {Nat.is_le(1n, M.SortPD.len(ds)) == True{} : Bool}) -> {M.Election.select_producers(ds, node_count, rand_count, seed) == M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), seed) : M.ElectionOut}:
  match ds:
    case Nil{}:
      Empty.absurd({M.ErrNoActivePillars{} == M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(Nil{}, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(Nil{}, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(Nil{}, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(Nil{}, node_count)), node_count, rand_count, seed)), seed) : M.ElectionOut}, N.false_is_not_true(ne))
    case Con{_, _}:
      {==}

def select_sort_inv_go(+ds: +List<M.PillarDeleg>, +node_count: Nat, +rand_count: Nat, +seed: Nat, +le: Bool, +ele: {Nat.is_le(M.SortPD.len(ds), node_count) == le : Bool}, +ds_ne: {Nat.is_le(1n, M.SortPD.len(ds)) == True{} : Bool}) -> {M.Election.select_producers(M.SortPD.sort(ds), node_count, rand_count, seed) == M.Election.select_producers(ds, node_count, rand_count, seed) : M.ElectionOut}:
  match le:
    case True{}:
      +s = M.SortPD.sort(ds)
      +sl = sort_len(ds)
      +s_ne = Equal.trans(Bool, Nat.is_le(1n, M.SortPD.len(s)), Nat.is_le(1n, M.SortPD.len(ds)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(1n, k), M.SortPD.len(s), M.SortPD.len(ds), sl), ds_ne)
      +body_s = select_nonempty_is_body(s, node_count, rand_count, seed, s_ne)
      +body_ds = select_nonempty_is_body(ds, node_count, rand_count, seed, ds_ne)
      +s_le_t = Equal.trans(Bool, Nat.is_le(M.SortPD.len(s), node_count), Nat.is_le(M.SortPD.len(ds), node_count), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(k, node_count), M.SortPD.len(s), M.SortPD.len(ds), sl), ele)
      +fbw_ds = Equal.cong(Bool, M.SplitPD, b => Bool.pick(M.SplitPD, b, M.SplitPD{ds, Nil{}}, M.Election.split_sorted(s, node_count)), Nat.is_le(M.SortPD.len(ds), node_count), True{}, ele)
      +fbw_s = Equal.cong(Bool, M.SplitPD, b => Bool.pick(M.SplitPD, b, M.SplitPD{s, Nil{}}, M.Election.split_sorted(M.SortPD.sort(s), node_count)), Nat.is_le(M.SortPD.len(s), node_count), True{}, s_le_t)
      +fr_s = Equal.cong(M.SplitPD, M.SelOut, sp => M.Election.filter_random(M.SplitPD.ga_of(sp), M.SplitPD.gb_of(sp), node_count, rand_count, seed), M.Election.filter_by_weight(s, node_count), M.SplitPD{s, Nil{}}, fbw_s)
      +fr_ds = Equal.cong(M.SplitPD, M.SelOut, sp => M.Election.filter_random(M.SplitPD.ga_of(sp), M.SplitPD.gb_of(sp), node_count, rand_count, seed), M.Election.filter_by_weight(ds, node_count), M.SplitPD{ds, Nil{}}, fbw_ds)
      +fr_idem = Equal.cong(+List<M.PillarDeleg>, M.SelOut, ga => Bool.pick(M.SelOut, Nat.is_lt(M.SortPD.len(ga), node_count), M.Election.filter_random_small(ga, node_count, seed), M.Election.filter_random_full(ga, Nil{}, node_count, rand_count, seed)), M.SortPD.sort(s), s, sort_idempotent(ds))
      +fr_eq = Equal.trans(M.SelOut, M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(s, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(s, node_count)), node_count, rand_count, seed), M.Election.filter_random(ds, Nil{}, node_count, rand_count, seed), M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed), Equal.trans(M.SelOut, M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(s, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(s, node_count)), node_count, rand_count, seed), M.Election.filter_random(s, Nil{}, node_count, rand_count, seed), M.Election.filter_random(ds, Nil{}, node_count, rand_count, seed), fr_s, fr_idem), Equal.sym(M.SelOut, M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed), M.Election.filter_random(ds, Nil{}, node_count, rand_count, seed), fr_ds))
      +body_eq = Equal.cong(M.SelOut, M.ElectionOut, so => M.Election.shuffle_order(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed), M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(s, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(s, node_count)), node_count, rand_count, seed), M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed), fr_eq)
      Equal.trans(M.ElectionOut, M.Election.select_producers(s, node_count, rand_count, seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), seed), M.Election.select_producers(ds, node_count, rand_count, seed), Equal.trans(M.ElectionOut, M.Election.select_producers(s, node_count, rand_count, seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(s, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(s, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(s, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(s, node_count)), node_count, rand_count, seed)), seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), seed), body_s, body_eq), Equal.sym(M.ElectionOut, M.Election.select_producers(ds, node_count, rand_count, seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), seed), body_ds))
    case False{}:
      +s = M.SortPD.sort(ds)
      +sl = sort_len(ds)
      +s_ne = Equal.trans(Bool, Nat.is_le(1n, M.SortPD.len(s)), Nat.is_le(1n, M.SortPD.len(ds)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(1n, k), M.SortPD.len(s), M.SortPD.len(ds), sl), ds_ne)
      +body_s = select_nonempty_is_body(s, node_count, rand_count, seed, s_ne)
      +body_ds = select_nonempty_is_body(ds, node_count, rand_count, seed, ds_ne)
      +s_le_f = Equal.trans(Bool, Nat.is_le(M.SortPD.len(s), node_count), Nat.is_le(M.SortPD.len(ds), node_count), False{}, Equal.cong(Nat, Bool, k => Nat.is_le(k, node_count), M.SortPD.len(s), M.SortPD.len(ds), sl), ele)
      +fbw_ds = Equal.cong(Bool, M.SplitPD, b => Bool.pick(M.SplitPD, b, M.SplitPD{ds, Nil{}}, M.Election.split_sorted(s, node_count)), Nat.is_le(M.SortPD.len(ds), node_count), False{}, ele)
      +fbw_s1 = Equal.cong(Bool, M.SplitPD, b => Bool.pick(M.SplitPD, b, M.SplitPD{s, Nil{}}, M.Election.split_sorted(M.SortPD.sort(s), node_count)), Nat.is_le(M.SortPD.len(s), node_count), False{}, s_le_f)
      +fbw_s2 = Equal.cong(+List<M.PillarDeleg>, M.SplitPD, ys => M.Election.split_sorted(ys, node_count), M.SortPD.sort(s), s, sort_idempotent(ds))
      +fbw_eq = Equal.trans(M.SplitPD, M.Election.filter_by_weight(s, node_count), M.Election.split_sorted(s, node_count), M.Election.filter_by_weight(ds, node_count), Equal.trans(M.SplitPD, M.Election.filter_by_weight(s, node_count), M.Election.split_sorted(M.SortPD.sort(s), node_count), M.Election.split_sorted(s, node_count), fbw_s1, fbw_s2), Equal.sym(M.SplitPD, M.Election.filter_by_weight(ds, node_count), M.Election.split_sorted(s, node_count), fbw_ds))
      +body_eq = Equal.cong(M.SplitPD, M.ElectionOut, sp => M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(sp), M.SplitPD.gb_of(sp), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(sp), M.SplitPD.gb_of(sp), node_count, rand_count, seed)), seed), M.Election.filter_by_weight(s, node_count), M.Election.filter_by_weight(ds, node_count), fbw_eq)
      Equal.trans(M.ElectionOut, M.Election.select_producers(s, node_count, rand_count, seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), seed), M.Election.select_producers(ds, node_count, rand_count, seed), Equal.trans(M.ElectionOut, M.Election.select_producers(s, node_count, rand_count, seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(s, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(s, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(s, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(s, node_count)), node_count, rand_count, seed)), seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), seed), body_s, body_eq), Equal.sym(M.ElectionOut, M.Election.select_producers(ds, node_count, rand_count, seed), M.Election.shuffle_order(M.SelOut.sel_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), M.SelOut.draws_of(M.Election.filter_random(M.SplitPD.ga_of(M.Election.filter_by_weight(ds, node_count)), M.SplitPD.gb_of(M.Election.filter_by_weight(ds, node_count)), node_count, rand_count, seed)), seed), body_ds))

def select_reseed_ok_go(+ga_s: +List<M.PillarDeleg>, +node_count: Nat, +seed: Nat, +is_lt: Bool, ga_pos: {Nat.is_le(1n, M.SortPD.len(ga_s)) == True{} : Bool}) -> {Bool.pick(Bool, is_lt, M.SortPD.eq(M.SelOut.sel_of(M.Election.filter_random_small(ga_s, node_count, seed)), M.PDList.take(M.Election.repeat_block(node_count, M.PDList.gather(ga_s, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga_s))))), node_count)), True{}) == True{} : Bool}:
  match is_lt:
    case False{}:
      {==}
    case True{}:
      +blk = M.PDList.gather(ga_s, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga_s))))
      +rep = M.PDList.take(M.Election.repeat_block(node_count, blk), node_count)
      +eq_sel = filter_random_small_repeats(ga_s, node_count, seed, ga_pos)
      Equal.trans(Bool, M.SortPD.eq(M.SelOut.sel_of(M.Election.filter_random_small(ga_s, node_count, seed)), rep), M.SortPD.eq(rep, rep), True{}, Equal.cong(+List<M.PillarDeleg>, Bool, ys => M.SortPD.eq(ys, rep), M.SelOut.sel_of(M.Election.filter_random_small(ga_s, node_count, seed)), rep, eq_sel), sortpd_eq_refl(rep))

# Law 13
def Laws.select_producers_exact_slot_count_and_determinism(h, t, node_count, rand_count, seed, le_rc):
  +ds = Laws.mk_pd_cons(h, t)
  +out = M.Election.select_producers(ds, node_count, rand_count, seed)
  +len_eq = select_producers_len(h, t, node_count, rand_count, seed, le_rc)
  +len_ok = Equal.trans(Bool, M.MaybeNat.eq(M.Election.result_len(out), Some{node_count}), M.MaybeNat.eq(Some{node_count}, Some{node_count}), True{}, Equal.cong(Maybe<&2, Nat>, Bool, m => M.MaybeNat.eq(m, Some{node_count}), M.Election.result_len(out), Some{node_count}, len_eq), N.is_eq_same(node_count))
  +ds_ne = A.le_zero(M.SortPD.len(t))
  +sel_eq = select_sort_inv_go(ds, node_count, rand_count, seed, Nat.is_le(M.SortPD.len(ds), node_count), {==}, ds_ne)
  +sort_ok = Equal.trans(Bool, M.ElectionOut.eq(M.Election.select_producers(M.SortPD.sort(ds), node_count, rand_count, seed), out), M.ElectionOut.eq(out, out), True{}, Equal.cong(M.ElectionOut, Bool, o => M.ElectionOut.eq(o, out), M.Election.select_producers(M.SortPD.sort(ds), node_count, rand_count, seed), out, sel_eq), election_out_eq_refl(out))
  +ga_s = M.SortPD.sort(ds)
  +ga_s_pos = Equal.trans(Bool, Nat.is_le(1n, M.SortPD.len(ga_s)), Nat.is_le(1n, M.SortPD.len(ds)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(1n, k), M.SortPD.len(ga_s), M.SortPD.len(ds), sort_len(ds)), ds_ne)
  +blk = M.PDList.gather(ga_s, M.PermOut.idxs_of(M.Rng.perm(M.Rng.init(seed), M.SortPD.len(ga_s))))
  +reseed_ok = select_reseed_ok_go(ga_s, node_count, seed, Nat.is_lt(M.SortPD.len(ds), node_count), ga_s_pos)
  and_intro(M.MaybeNat.eq(M.Election.result_len(out), Some{node_count}),
    Bool.and(M.ElectionOut.eq(M.Election.select_producers(M.SortPD.sort(ds), node_count, rand_count, seed), out),
      Bool.pick(Bool, Nat.is_lt(M.SortPD.len(ds), node_count),
        M.SortPD.eq(M.SelOut.sel_of(M.Election.filter_random_small(ga_s, node_count, seed)),
          M.PDList.take(M.Election.repeat_block(node_count, blk), node_count)),
        True{})),
    len_ok,
    and_intro(M.ElectionOut.eq(M.Election.select_producers(M.SortPD.sort(ds), node_count, rand_count, seed), out),
      Bool.pick(Bool, Nat.is_lt(M.SortPD.len(ds), node_count),
        M.SortPD.eq(M.SelOut.sel_of(M.Election.filter_random_small(ga_s, node_count, seed)),
          M.PDList.take(M.Election.repeat_block(node_count, blk), node_count)),
        True{}),
      sort_ok, reseed_ok))

# --- Law 14: Unique producers when len(delegs) >= node_count >= 1 ---

def or_swap(+a: Bool, +b: Bool, +c: Bool) -> {Bool.or(a, Bool.or(b, c)) == Bool.or(b, Bool.or(a, c)) : Bool}:
  match a b:
    case False{} False{}:
      {==}
    case False{} True{}:
      {==}
    case True{} False{}:
      {==}
    case True{} True{}:
      {==}

def pdlist_insert_has_name_go(+x: M.PillarDeleg, +h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +k: Nat, +b: Bool, ih: {M.PDList.has_name(M.SortPD.insert(x, t), k) == Bool.or(Nat.is_eq(M.PillarDeleg.name_of(x), k), M.PDList.has_name(t, k)) : Bool}) -> {M.PDList.has_name(Bool.pick(+List<M.PillarDeleg>, b, Con{h, M.SortPD.insert(x, t)}, Con{x, Con{h, t}}), k) == Bool.or(Nat.is_eq(M.PillarDeleg.name_of(x), k), M.PDList.has_name(Con{h, t}, k)) : Bool}:
  match x h b:
    case M.PillarDeleg{nx, px, wx} M.PillarDeleg{nh, ph, wh} True{}:
      +p1 = Equal.cong(Bool, Bool, r => Bool.or(Nat.is_eq(nh, k), r), M.PDList.has_name(M.SortPD.insert(M.PillarDeleg{nx, px, wx}, t), k), Bool.or(Nat.is_eq(nx, k), M.PDList.has_name(t, k)), ih)
      Equal.trans(Bool, Bool.or(Nat.is_eq(nh, k), M.PDList.has_name(M.SortPD.insert(M.PillarDeleg{nx, px, wx}, t), k)), Bool.or(Nat.is_eq(nh, k), Bool.or(Nat.is_eq(nx, k), M.PDList.has_name(t, k))), Bool.or(Nat.is_eq(nx, k), Bool.or(Nat.is_eq(nh, k), M.PDList.has_name(t, k))), p1, or_swap(Nat.is_eq(nh, k), Nat.is_eq(nx, k), M.PDList.has_name(t, k)))
    case M.PillarDeleg{_, _, _} M.PillarDeleg{_, _, _} False{}:
      {==}

def pdlist_insert_has_name(+xs: +List<M.PillarDeleg>, +x: M.PillarDeleg, +k: Nat) -> {M.PDList.has_name(M.SortPD.insert(x, xs), k) == Bool.or(Nat.is_eq(M.PillarDeleg.name_of(x), k), M.PDList.has_name(xs, k)) : Bool}:
  match xs x:
    case Nil{} M.PillarDeleg{_, _, _}:
      {==}
    case Con{h, t} M.PillarDeleg{nx, px, wx}:
      pdlist_insert_has_name_go(M.PillarDeleg{nx, px, wx}, h, t, k, M.PillarDeleg.less(h, M.PillarDeleg{nx, px, wx}), pdlist_insert_has_name(t, M.PillarDeleg{nx, px, wx}, k))

def pdlist_sort_has_name(+xs: +List<M.PillarDeleg>, +k: Nat) -> {M.PDList.has_name(M.SortPD.sort(xs), k) == M.PDList.has_name(xs, k) : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.PillarDeleg{nh, ph, wh}, t}:
      Equal.trans(Bool, M.PDList.has_name(M.SortPD.insert(M.PillarDeleg{nh, ph, wh}, M.SortPD.sort(t)), k), Bool.or(Nat.is_eq(nh, k), M.PDList.has_name(M.SortPD.sort(t), k)), Bool.or(Nat.is_eq(nh, k), M.PDList.has_name(t, k)), pdlist_insert_has_name(M.SortPD.sort(t), M.PillarDeleg{nh, ph, wh}, k), Equal.cong(Bool, Bool, r => Bool.or(Nat.is_eq(nh, k), r), M.PDList.has_name(M.SortPD.sort(t), k), M.PDList.has_name(t, k), pdlist_sort_has_name(t, k)))

def pdlist_insert_unique_go(+x: M.PillarDeleg, +h: M.PillarDeleg, +t: +List<M.PillarDeleg>, +b: Bool, +eu: {M.PDList.unique_names(Con{h, t}) == True{} : Bool}, +enc: {M.PDList.has_name(Con{h, t}, M.PillarDeleg.name_of(x)) == False{} : Bool}, ih: {M.PDList.unique_names(M.SortPD.insert(x, t)) == True{} : Bool}) -> {M.PDList.unique_names(Bool.pick(+List<M.PillarDeleg>, b, Con{h, M.SortPD.insert(x, t)}, Con{x, Con{h, t}})) == True{} : Bool}:
  match x h b:
    case M.PillarDeleg{nx, px, wx} M.PillarDeleg{nh, ph, wh} False{}:
      and_intro(Bool.not(M.PDList.has_name(Con{M.PillarDeleg{nh, ph, wh}, t}, nx)), M.PDList.unique_names(Con{M.PillarDeleg{nh, ph, wh}, t}), not_false_is_true(M.PDList.has_name(Con{M.PillarDeleg{nh, ph, wh}, t}, nx), enc), eu)
    case M.PillarDeleg{nx, px, wx} M.PillarDeleg{nh, ph, wh} True{}:
      +hn_f = not_true_elim(M.PDList.has_name(t, nh), and_true_l(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), eu))
      +nh_nx_f = or_false_l(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx), enc)
      +nx_nh_f = Equal.trans(Bool, Nat.is_eq(nx, nh), Nat.is_eq(nh, nx), False{}, cmp_eq_sym(nx, nh), nh_nx_f)
      +or_f = Equal.trans(Bool, Bool.or(Nat.is_eq(nx, nh), M.PDList.has_name(t, nh)), M.PDList.has_name(t, nh), False{}, Equal.cong(Bool, Bool, r => Bool.or(r, M.PDList.has_name(t, nh)), Nat.is_eq(nx, nh), False{}, nx_nh_f), hn_f)
      +has_ins_f = Equal.trans(Bool, M.PDList.has_name(M.SortPD.insert(M.PillarDeleg{nx, px, wx}, t), nh), Bool.or(Nat.is_eq(nx, nh), M.PDList.has_name(t, nh)), False{}, pdlist_insert_has_name(t, M.PillarDeleg{nx, px, wx}, nh), or_f)
      and_intro(Bool.not(M.PDList.has_name(M.SortPD.insert(M.PillarDeleg{nx, px, wx}, t), nh)), M.PDList.unique_names(M.SortPD.insert(M.PillarDeleg{nx, px, wx}, t)), not_false_is_true(M.PDList.has_name(M.SortPD.insert(M.PillarDeleg{nx, px, wx}, t), nh), has_ins_f), ih)

def pdlist_insert_unique(+xs: +List<M.PillarDeleg>, +x: M.PillarDeleg, +eu: {M.PDList.unique_names(xs) == True{} : Bool}, +enc: {M.PDList.has_name(xs, M.PillarDeleg.name_of(x)) == False{} : Bool}) -> {M.PDList.unique_names(M.SortPD.insert(x, xs)) == True{} : Bool}:
  match xs x:
    case Nil{} M.PillarDeleg{_, _, _}:
      {==}
    case Con{M.PillarDeleg{nh, ph, wh}, t} M.PillarDeleg{nx, px, wx}:
      +tu = and_true_r(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), eu)
      +t_enc = or_false_r(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx), enc)
      pdlist_insert_unique_go(M.PillarDeleg{nx, px, wx}, M.PillarDeleg{nh, ph, wh}, t, M.PillarDeleg.less(M.PillarDeleg{nh, ph, wh}, M.PillarDeleg{nx, px, wx}), eu, enc, pdlist_insert_unique(t, M.PillarDeleg{nx, px, wx}, tu, t_enc))

def pdlist_sort_unique(+xs: +List<M.PillarDeleg>, +eu: {M.PDList.unique_names(xs) == True{} : Bool}) -> {M.PDList.unique_names(M.SortPD.sort(xs)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.PillarDeleg{nh, ph, wh}, t}:
      +hn_f = not_true_elim(M.PDList.has_name(t, nh), and_true_l(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), eu))
      +tu = and_true_r(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), eu)
      +s_hn_f = Equal.trans(Bool, M.PDList.has_name(M.SortPD.sort(t), nh), M.PDList.has_name(t, nh), False{}, pdlist_sort_has_name(t, nh), hn_f)
      pdlist_insert_unique(M.SortPD.sort(t), M.PillarDeleg{nh, ph, wh}, pdlist_sort_unique(t, tu), s_hn_f)

def or_assoc(+a: Bool, +b: Bool, +c: Bool) -> {Bool.or(a, Bool.or(b, c)) == Bool.or(Bool.or(a, b), c) : Bool}:
  match a:
    case False{}:
      {==}
    case True{}:
      {==}

def pdlist_has_name_append_ok(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +k: Nat) -> {M.PDList.has_name(M.PDList.append(xs, ys), k) == Bool.or(M.PDList.has_name(xs, k), M.PDList.has_name(ys, k)) : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.PillarDeleg{nh, _, _}, t}:
      +p1 = Equal.cong(Bool, Bool, r => Bool.or(Nat.is_eq(nh, k), r), M.PDList.has_name(M.PDList.append(t, ys), k), Bool.or(M.PDList.has_name(t, k), M.PDList.has_name(ys, k)), pdlist_has_name_append_ok(t, ys, k))
      Equal.trans(Bool, Bool.or(Nat.is_eq(nh, k), M.PDList.has_name(M.PDList.append(t, ys), k)), Bool.or(Nat.is_eq(nh, k), Bool.or(M.PDList.has_name(t, k), M.PDList.has_name(ys, k))), Bool.or(Bool.or(Nat.is_eq(nh, k), M.PDList.has_name(t, k)), M.PDList.has_name(ys, k)), p1, or_assoc(Nat.is_eq(nh, k), M.PDList.has_name(t, k), M.PDList.has_name(ys, k)))

type SplitUniq<+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>> is Data:
  SplitUniq{
    ux: {M.PDList.unique_names(xs) == True{} : Bool},
    uy: {M.PDList.unique_names(ys) == True{} : Bool},
    disj: {M.PDList.disjoint(xs, ys) == True{} : Bool}
  }

def SplitUniq.ux_of(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, s: SplitUniq<xs, ys>) -> {M.PDList.unique_names(xs) == True{} : Bool}:
  match s:
    case SplitUniq{ux, _, _}:
      ux

def SplitUniq.uy_of(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, s: SplitUniq<xs, ys>) -> {M.PDList.unique_names(ys) == True{} : Bool}:
  match s:
    case SplitUniq{_, uy, _}:
      uy

def SplitUniq.disj_of(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, s: SplitUniq<xs, ys>) -> {M.PDList.disjoint(xs, ys) == True{} : Bool}:
  match s:
    case SplitUniq{_, _, d}:
      d

def pdlist_append_unique_elim(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +eu: {M.PDList.unique_names(M.PDList.append(xs, ys)) == True{} : Bool}) -> SplitUniq<xs, ys>:
  match xs:
    case Nil{}:
      SplitUniq{{==}, eu, {==}}
    case Con{M.PillarDeleg{nh, _, _}, t}:
      +hn_f = not_true_elim(M.PDList.has_name(M.PDList.append(t, ys), nh), and_true_l(Bool.not(M.PDList.has_name(M.PDList.append(t, ys), nh)), M.PDList.unique_names(M.PDList.append(t, ys)), eu))
      +tu_app = and_true_r(Bool.not(M.PDList.has_name(M.PDList.append(t, ys), nh)), M.PDList.unique_names(M.PDList.append(t, ys)), eu)
      +or_f = Equal.trans(Bool, Bool.or(M.PDList.has_name(t, nh), M.PDList.has_name(ys, nh)), M.PDList.has_name(M.PDList.append(t, ys), nh), False{}, Equal.sym(Bool, M.PDList.has_name(M.PDList.append(t, ys), nh), Bool.or(M.PDList.has_name(t, nh), M.PDList.has_name(ys, nh)), pdlist_has_name_append_ok(t, ys, nh)), hn_f)
      +ht_f = or_false_l(M.PDList.has_name(t, nh), M.PDList.has_name(ys, nh), or_f)
      +hy_f = or_false_r(M.PDList.has_name(t, nh), M.PDList.has_name(ys, nh), or_f)
      +ih = pdlist_append_unique_elim(t, ys, tu_app)
      +ut = SplitUniq.ux_of(t, ys, ih)
      +uy = SplitUniq.uy_of(t, ys, ih)
      +dt = SplitUniq.disj_of(t, ys, ih)
      SplitUniq{and_intro(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), not_false_is_true(M.PDList.has_name(t, nh), ht_f), ut), uy, and_intro(Bool.not(M.PDList.has_name(ys, nh)), M.PDList.disjoint(t, ys), not_false_is_true(M.PDList.has_name(ys, nh), hy_f), dt)}

def pdlist_append_unique_intro(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +ux: {M.PDList.unique_names(xs) == True{} : Bool}, +uy: {M.PDList.unique_names(ys) == True{} : Bool}, +disj: {M.PDList.disjoint(xs, ys) == True{} : Bool}) -> {M.PDList.unique_names(M.PDList.append(xs, ys)) == True{} : Bool}:
  match xs:
    case Nil{}:
      uy
    case Con{M.PillarDeleg{nh, _, _}, t}:
      +ht_f = not_true_elim(M.PDList.has_name(t, nh), and_true_l(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), ux))
      +ut = and_true_r(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), ux)
      +hy_f = not_true_elim(M.PDList.has_name(ys, nh), and_true_l(Bool.not(M.PDList.has_name(ys, nh)), M.PDList.disjoint(t, ys), disj))
      +dt = and_true_r(Bool.not(M.PDList.has_name(ys, nh)), M.PDList.disjoint(t, ys), disj)
      +or_f = Equal.trans(Bool, Bool.or(M.PDList.has_name(t, nh), M.PDList.has_name(ys, nh)), M.PDList.has_name(ys, nh), False{}, Equal.cong(Bool, Bool, r => Bool.or(r, M.PDList.has_name(ys, nh)), M.PDList.has_name(t, nh), False{}, ht_f), hy_f)
      +app_f = Equal.trans(Bool, M.PDList.has_name(M.PDList.append(t, ys), nh), Bool.or(M.PDList.has_name(t, nh), M.PDList.has_name(ys, nh)), False{}, pdlist_has_name_append_ok(t, ys, nh), or_f)
      and_intro(Bool.not(M.PDList.has_name(M.PDList.append(t, ys), nh)), M.PDList.unique_names(M.PDList.append(t, ys)), not_false_is_true(M.PDList.has_name(M.PDList.append(t, ys), nh), app_f), pdlist_append_unique_intro(t, ys, ut, uy, dt))

def pdlist_disjoint_not_in_go(+nh: Nat, +t: +List<M.PillarDeleg>, +k: Nat, +ys: +List<M.PillarDeleg>, +eq: Bool, e_eq: {Nat.is_eq(nh, k) == eq : Bool}, hy_f: {M.PDList.has_name(ys, nh) == False{} : Bool}, in_or: {Bool.or(eq, M.PDList.has_name(t, k)) == True{} : Bool}, ih: {M.PDList.has_name(t, k) == True{} : Bool} -> {M.PDList.has_name(ys, k) == False{} : Bool}) -> {M.PDList.has_name(ys, k) == False{} : Bool}:
  match eq:
    case True{}:
      +nk = N.is_eq_sound(nh, k, e_eq)
      Equal.trans(Bool, M.PDList.has_name(ys, k), M.PDList.has_name(ys, nh), False{}, Equal.cong(Nat, Bool, n => M.PDList.has_name(ys, n), k, nh, Equal.sym(Nat, nh, k, nk)), hy_f)
    case False{}:
      ih(in_or)

def pdlist_disjoint_not_in(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +k: Nat, +disj: {M.PDList.disjoint(xs, ys) == True{} : Bool}, +in_xs: {M.PDList.has_name(xs, k) == True{} : Bool}) -> {M.PDList.has_name(ys, k) == False{} : Bool}:
  match xs:
    case Nil{}:
      Empty.absurd({M.PDList.has_name(ys, k) == False{} : Bool}, N.false_is_not_true(in_xs))
    case Con{M.PillarDeleg{nh, _, _}, t}:
      +hy_f = not_true_elim(M.PDList.has_name(ys, nh), and_true_l(Bool.not(M.PDList.has_name(ys, nh)), M.PDList.disjoint(t, ys), disj))
      +dt = and_true_r(Bool.not(M.PDList.has_name(ys, nh)), M.PDList.disjoint(t, ys), disj)
      pdlist_disjoint_not_in_go(nh, t, k, ys, Nat.is_eq(nh, k), {==}, hy_f, in_xs, in_t => pdlist_disjoint_not_in(t, ys, k, dt, in_t))

def pdlist_disjoint_cons_r_tail(+xs: +List<M.PillarDeleg>, +nh: Nat, +ph: Nat, +wh: Nat, +t: +List<M.PillarDeleg>, +disj: {M.PDList.disjoint(xs, Con{M.PillarDeleg{nh, ph, wh}, t}) == True{} : Bool}) -> {M.PDList.disjoint(xs, t) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.PillarDeleg{nx, _, _}, xt}:
      +c_f = not_true_elim(Bool.or(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx)), and_true_l(Bool.not(Bool.or(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx))), M.PDList.disjoint(xt, Con{M.PillarDeleg{nh, ph, wh}, t}), disj))
      +t_f = or_false_r(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx), c_f)
      +dt = and_true_r(Bool.not(Bool.or(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx))), M.PDList.disjoint(xt, Con{M.PillarDeleg{nh, ph, wh}, t}), disj)
      and_intro(Bool.not(M.PDList.has_name(t, nx)), M.PDList.disjoint(xt, t), not_false_is_true(M.PDList.has_name(t, nx), t_f), pdlist_disjoint_cons_r_tail(xt, nh, ph, wh, t, dt))

def pdlist_disjoint_cons_r_head(+xs: +List<M.PillarDeleg>, +nh: Nat, +ph: Nat, +wh: Nat, +t: +List<M.PillarDeleg>, +disj: {M.PDList.disjoint(xs, Con{M.PillarDeleg{nh, ph, wh}, t}) == True{} : Bool}) -> {M.PDList.has_name(xs, nh) == False{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.PillarDeleg{nx, _, _}, xt}:
      +c_f = not_true_elim(Bool.or(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx)), and_true_l(Bool.not(Bool.or(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx))), M.PDList.disjoint(xt, Con{M.PillarDeleg{nh, ph, wh}, t}), disj))
      +nh_nx_f = or_false_l(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx), c_f)
      +nx_nh_f = Equal.trans(Bool, Nat.is_eq(nx, nh), Nat.is_eq(nh, nx), False{}, cmp_eq_sym(nx, nh), nh_nx_f)
      +dt = and_true_r(Bool.not(Bool.or(Nat.is_eq(nh, nx), M.PDList.has_name(t, nx))), M.PDList.disjoint(xt, Con{M.PillarDeleg{nh, ph, wh}, t}), disj)
      %Equal.sym(Bool, Nat.is_eq(nx, nh), False{}, nx_nh_f) : {Bool.or(_, M.PDList.has_name(xt, nh)) == False{} : Bool}
      pdlist_disjoint_cons_r_head(xt, nh, ph, wh, t, dt)

def pdlist_disjoint_flip(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +disj: {M.PDList.disjoint(xs, ys) == True{} : Bool}) -> {M.PDList.disjoint(ys, xs) == True{} : Bool}:
  match ys:
    case Nil{}:
      {==}
    case Con{M.PillarDeleg{nh, ph, wh}, t}:
      and_intro(Bool.not(M.PDList.has_name(xs, nh)), M.PDList.disjoint(t, xs), not_false_is_true(M.PDList.has_name(xs, nh), pdlist_disjoint_cons_r_head(xs, nh, ph, wh, t, disj)), pdlist_disjoint_flip(xs, t, pdlist_disjoint_cons_r_tail(xs, nh, ph, wh, t, disj)))

def pdlist_disjoint_append_l(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +zs: +List<M.PillarDeleg>, +dx: {M.PDList.disjoint(xs, zs) == True{} : Bool}, +dy: {M.PDList.disjoint(ys, zs) == True{} : Bool}) -> {M.PDList.disjoint(M.PDList.append(xs, ys), zs) == True{} : Bool}:
  match xs:
    case Nil{}:
      dy
    case Con{M.PillarDeleg{nh, _, _}, t}:
      +h_ok = and_true_l(Bool.not(M.PDList.has_name(zs, nh)), M.PDList.disjoint(t, zs), dx)
      +dt = and_true_r(Bool.not(M.PDList.has_name(zs, nh)), M.PDList.disjoint(t, zs), dx)
      and_intro(Bool.not(M.PDList.has_name(zs, nh)), M.PDList.disjoint(M.PDList.append(t, ys), zs), h_ok, pdlist_disjoint_append_l(t, ys, zs, dt, dy))

def pdlist_get_has_name(+xs: +List<M.PillarDeleg>, +i: Nat, il: {Nat.is_lt(i, M.SortPD.len(xs)) == True{} : Bool}) -> {M.PDList.has_name(xs, M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i))) == True{} : Bool}:
  match xs i:
    case Nil{} _:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_lt(i, 0n), True{}, Equal.sym(Bool, Nat.is_lt(i, 0n), False{}, is_lt_zero_false(i)), il)))
    case Con{M.PillarDeleg{nh, _, _}, t} 0n:
      or_intro_l(Nat.is_eq(nh, nh), M.PDList.has_name(t, nh), N.is_eq_same(nh))
    case Con{M.PillarDeleg{nh, _, _}, t} 1n+ip:
      or_intro_r(Nat.is_eq(nh, M.PillarDeleg.name_of(M.PDList.get_or_default(t, ip))), M.PDList.has_name(t, M.PillarDeleg.name_of(M.PDList.get_or_default(t, ip))), pdlist_get_has_name(t, ip, il))

def pdlist_unique_index_inj(+xs: +List<M.PillarDeleg>, +i: Nat, +j: Nat, eu: {M.PDList.unique_names(xs) == True{} : Bool}, il: {Nat.is_lt(i, M.SortPD.len(xs)) == True{} : Bool}, jl: {Nat.is_lt(j, M.SortPD.len(xs)) == True{} : Bool}, neq: {M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)) == M.PillarDeleg.name_of(M.PDList.get_or_default(xs, j)) : Nat}) -> {i == j : Nat}:
  match xs i j:
    case Nil{} _ _:
      Empty.absurd({i == j : Nat}, N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_lt(i, 0n), True{}, Equal.sym(Bool, Nat.is_lt(i, 0n), False{}, is_lt_zero_false(i)), il)))
    case Con{_, _} 0n 0n:
      {==}
    case Con{M.PillarDeleg{nh, _, _}, t} 0n 1n+jp:
      +hn_f = not_true_elim(M.PDList.has_name(t, nh), and_true_l(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), eu))
      +in_t = pdlist_get_has_name(t, jp, jl)
      +in_t2 = Equal.trans(Bool, M.PDList.has_name(t, nh), M.PDList.has_name(t, M.PillarDeleg.name_of(M.PDList.get_or_default(t, jp))), True{}, Equal.cong(Nat, Bool, k => M.PDList.has_name(t, k), nh, M.PillarDeleg.name_of(M.PDList.get_or_default(t, jp)), neq), in_t)
      Empty.absurd({0n == 1n+jp : Nat}, N.false_is_not_true(Equal.trans(Bool, False{}, M.PDList.has_name(t, nh), True{}, Equal.sym(Bool, M.PDList.has_name(t, nh), False{}, hn_f), in_t2)))
    case Con{M.PillarDeleg{nh, _, _}, t} 1n+ip 0n:
      +hn_f = not_true_elim(M.PDList.has_name(t, nh), and_true_l(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), eu))
      +in_t = pdlist_get_has_name(t, ip, il)
      +in_t2 = Equal.trans(Bool, M.PDList.has_name(t, nh), M.PDList.has_name(t, M.PillarDeleg.name_of(M.PDList.get_or_default(t, ip))), True{}, Equal.cong(Nat, Bool, k => M.PDList.has_name(t, k), nh, M.PillarDeleg.name_of(M.PDList.get_or_default(t, ip)), Equal.sym(Nat, M.PillarDeleg.name_of(M.PDList.get_or_default(t, ip)), nh, neq)), in_t)
      Empty.absurd({1n+ip == 0n : Nat}, N.false_is_not_true(Equal.trans(Bool, False{}, M.PDList.has_name(t, nh), True{}, Equal.sym(Bool, M.PDList.has_name(t, nh), False{}, hn_f), in_t2)))
    case Con{M.PillarDeleg{nh, _, _}, t} 1n+ip 1n+jp:
      +tu = and_true_r(Bool.not(M.PDList.has_name(t, nh)), M.PDList.unique_names(t), eu)
      Equal.cong(Nat, Nat, k => 1n+k, ip, jp, pdlist_unique_index_inj(t, ip, jp, tu, il, jl, neq))

def pdlist_name_neq_of_idx_neq_go(+xs: +List<M.PillarDeleg>, +i: Nat, +j: Nat, +b: Bool, eb: {Nat.is_eq(M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, j))) == b : Bool}, eu: {M.PDList.unique_names(xs) == True{} : Bool}, il: {Nat.is_lt(i, M.SortPD.len(xs)) == True{} : Bool}, jl: {Nat.is_lt(j, M.SortPD.len(xs)) == True{} : Bool}, ij_neq: {Nat.is_eq(i, j) == False{} : Bool}) -> {b == False{} : Bool}:
  match b:
    case False{}:
      {==}
    case True{}:
      +ij = pdlist_unique_index_inj(xs, i, j, eu, il, jl, N.is_eq_sound(M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, j)), eb))
      +eq_t = Equal.trans(Bool, Nat.is_eq(i, j), Nat.is_eq(j, j), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, j), i, j, ij), N.is_eq_same(j))
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_eq(i, j), True{}, Equal.sym(Bool, Nat.is_eq(i, j), False{}, ij_neq), eq_t)))

def pdlist_has_name_cons(+p: M.PillarDeleg, +t: +List<M.PillarDeleg>, +k: Nat) -> {M.PDList.has_name(Con{p, t}, k) == Bool.or(Nat.is_eq(M.PillarDeleg.name_of(p), k), M.PDList.has_name(t, k)) : Bool}:
  match p:
    case M.PillarDeleg{_, _, _}:
      {==}

def pdlist_unique_cons(+p: M.PillarDeleg, +t: +List<M.PillarDeleg>) -> {M.PDList.unique_names(Con{p, t}) == Bool.and(Bool.not(M.PDList.has_name(t, M.PillarDeleg.name_of(p))), M.PDList.unique_names(t)) : Bool}:
  match p:
    case M.PillarDeleg{_, _, _}:
      {==}

def pdlist_disjoint_cons(+p: M.PillarDeleg, +t: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>) -> {M.PDList.disjoint(Con{p, t}, ys) == Bool.and(Bool.not(M.PDList.has_name(ys, M.PillarDeleg.name_of(p))), M.PDList.disjoint(t, ys)) : Bool}:
  match p:
    case M.PillarDeleg{_, _, _}:
      {==}

def pdlist_gather_not_has_name(+idxs: +List<Nat>, +xs: +List<M.PillarDeleg>, +k: Nat, +eu: {M.PDList.unique_names(xs) == True{} : Bool}, +alt: {M.NatList.all_lt(idxs, M.SortPD.len(xs)) == True{} : Bool}, +kl: {Nat.is_lt(k, M.SortPD.len(xs)) == True{} : Bool}, +nc: {M.NatList.contains(idxs, k) == False{} : Bool}) -> {M.PDList.has_name(M.PDList.gather(xs, idxs), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))) == False{} : Bool}:
  match idxs:
    case Nil{}:
      {==}
    case Con{i, t}:
      +il = and_true_l(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), alt)
      +tl = and_true_r(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), alt)
      +ik_f = or_false_l(Nat.is_eq(i, k), M.NatList.contains(t, k), nc)
      +tk_f = or_false_r(Nat.is_eq(i, k), M.NatList.contains(t, k), nc)
      +n_neq = pdlist_name_neq_of_idx_neq_go(xs, i, k, Nat.is_eq(M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))), {==}, eu, il, kl, ik_f)
      +step = Equal.trans(Bool, Bool.or(Nat.is_eq(M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))), M.PDList.has_name(M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k)))), M.PDList.has_name(M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))), False{}, Equal.cong(Bool, Bool, r => Bool.or(r, M.PDList.has_name(M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k)))), Nat.is_eq(M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))), False{}, n_neq), pdlist_gather_not_has_name(t, xs, k, eu, tl, kl, tk_f))
      Equal.trans(Bool, M.PDList.has_name(Con{M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t)}, M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))), Bool.or(Nat.is_eq(M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))), M.PDList.has_name(M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k)))), False{}, pdlist_has_name_cons(M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, k))), step)

def pdlist_gather_unique(+idxs: +List<Nat>, +xs: +List<M.PillarDeleg>, +eu: {M.PDList.unique_names(xs) == True{} : Bool}, +alt: {M.NatList.all_lt(idxs, M.SortPD.len(xs)) == True{} : Bool}, +au: {M.NatList.all_unique(idxs) == True{} : Bool}) -> {M.PDList.unique_names(M.PDList.gather(xs, idxs)) == True{} : Bool}:
  match idxs:
    case Nil{}:
      {==}
    case Con{i, t}:
      +il = and_true_l(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), alt)
      +tl = and_true_r(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), alt)
      +ni = not_true_elim(M.NatList.contains(t, i), and_true_l(Bool.not(M.NatList.contains(t, i)), M.NatList.all_unique(t), au))
      +tu = and_true_r(Bool.not(M.NatList.contains(t, i)), M.NatList.all_unique(t), au)
      +nh_f = pdlist_gather_not_has_name(t, xs, i, eu, tl, il, ni)
      +body = and_intro(Bool.not(M.PDList.has_name(M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)))), M.PDList.unique_names(M.PDList.gather(xs, t)), not_false_is_true(M.PDList.has_name(M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i))), nh_f), pdlist_gather_unique(t, xs, eu, tl, tu))
      Equal.trans(Bool, M.PDList.unique_names(Con{M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t)}), Bool.and(Bool.not(M.PDList.has_name(M.PDList.gather(xs, t), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)))), M.PDList.unique_names(M.PDList.gather(xs, t))), True{}, pdlist_unique_cons(M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t)), body)

def pdlist_gather_disjoint(+i1: +List<Nat>, +i2: +List<Nat>, +xs: +List<M.PillarDeleg>, +eu: {M.PDList.unique_names(xs) == True{} : Bool}, +l1: {M.NatList.all_lt(i1, M.SortPD.len(xs)) == True{} : Bool}, +l2: {M.NatList.all_lt(i2, M.SortPD.len(xs)) == True{} : Bool}, +disj: {M.NatList.disjoint(i1, i2) == True{} : Bool}) -> {M.PDList.disjoint(M.PDList.gather(xs, i1), M.PDList.gather(xs, i2)) == True{} : Bool}:
  match i1:
    case Nil{}:
      {==}
    case Con{i, t}:
      +il = and_true_l(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), l1)
      +tl = and_true_r(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), l1)
      +ni = not_true_elim(M.NatList.contains(i2, i), and_true_l(Bool.not(M.NatList.contains(i2, i)), M.NatList.disjoint(t, i2), disj))
      +dt = and_true_r(Bool.not(M.NatList.contains(i2, i)), M.NatList.disjoint(t, i2), disj)
      +nh_f = pdlist_gather_not_has_name(i2, xs, i, eu, l2, il, ni)
      +body = and_intro(Bool.not(M.PDList.has_name(M.PDList.gather(xs, i2), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)))), M.PDList.disjoint(M.PDList.gather(xs, t), M.PDList.gather(xs, i2)), not_false_is_true(M.PDList.has_name(M.PDList.gather(xs, i2), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i))), nh_f), pdlist_gather_disjoint(t, i2, xs, eu, tl, l2, dt))
      Equal.trans(Bool, M.PDList.disjoint(Con{M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t)}, M.PDList.gather(xs, i2)), Bool.and(Bool.not(M.PDList.has_name(M.PDList.gather(xs, i2), M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)))), M.PDList.disjoint(M.PDList.gather(xs, t), M.PDList.gather(xs, i2))), True{}, pdlist_disjoint_cons(M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t), M.PDList.gather(xs, i2)), body)

def pdlist_gather_disjoint_other(+idxs: +List<Nat>, +xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +alt: {M.NatList.all_lt(idxs, M.SortPD.len(xs)) == True{} : Bool}, +disj: {M.PDList.disjoint(xs, ys) == True{} : Bool}) -> {M.PDList.disjoint(M.PDList.gather(xs, idxs), ys) == True{} : Bool}:
  match idxs:
    case Nil{}:
      {==}
    case Con{i, t}:
      +il = and_true_l(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), alt)
      +tl = and_true_r(Nat.is_lt(i, M.SortPD.len(xs)), M.NatList.all_lt(t, M.SortPD.len(xs)), alt)
      +in_xs = pdlist_get_has_name(xs, i, il)
      +not_in_ys = pdlist_disjoint_not_in(xs, ys, M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)), disj, in_xs)
      +body = and_intro(Bool.not(M.PDList.has_name(ys, M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)))), M.PDList.disjoint(M.PDList.gather(xs, t), ys), not_false_is_true(M.PDList.has_name(ys, M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i))), not_in_ys), pdlist_gather_disjoint_other(t, xs, ys, tl, disj))
      Equal.trans(Bool, M.PDList.disjoint(Con{M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t)}, ys), Bool.and(Bool.not(M.PDList.has_name(ys, M.PillarDeleg.name_of(M.PDList.get_or_default(xs, i)))), M.PDList.disjoint(M.PDList.gather(xs, t), ys)), True{}, pdlist_disjoint_cons(M.PDList.get_or_default(xs, i), M.PDList.gather(xs, t), ys), body)

def natlist_all_lt_take(+xs: +List<Nat>, +n: Nat, +b: Nat, +alt: {M.NatList.all_lt(xs, b) == True{} : Bool}) -> {M.NatList.all_lt(M.NatList.take(xs, n), b) == True{} : Bool}:
  match xs n:
    case _ 0n:
      {==}
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      and_intro(Nat.is_lt(h, b), M.NatList.all_lt(M.NatList.take(t, np), b), and_true_l(Nat.is_lt(h, b), M.NatList.all_lt(t, b), alt), natlist_all_lt_take(t, np, b, and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), alt)))

def natlist_all_lt_drop(+xs: +List<Nat>, +n: Nat, +b: Nat, +alt: {M.NatList.all_lt(xs, b) == True{} : Bool}) -> {M.NatList.all_lt(M.NatList.drop(xs, n), b) == True{} : Bool}:
  match xs n:
    case _ 0n:
      alt
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      natlist_all_lt_drop(t, np, b, and_true_r(Nat.is_lt(h, b), M.NatList.all_lt(t, b), alt))

def natlist_contains_take_false(+xs: +List<Nat>, +n: Nat, +k: Nat, +nc: {M.NatList.contains(xs, k) == False{} : Bool}) -> {M.NatList.contains(M.NatList.take(xs, n), k) == False{} : Bool}:
  match xs n:
    case _ 0n:
      {==}
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      +hf = or_false_l(Nat.is_eq(h, k), M.NatList.contains(t, k), nc)
      +tf = or_false_r(Nat.is_eq(h, k), M.NatList.contains(t, k), nc)
      %Equal.sym(Bool, Nat.is_eq(h, k), False{}, hf) : {Bool.or(_, M.NatList.contains(M.NatList.take(t, np), k)) == False{} : Bool}
      natlist_contains_take_false(t, np, k, tf)

def natlist_contains_drop_false(+xs: +List<Nat>, +n: Nat, +k: Nat, +nc: {M.NatList.contains(xs, k) == False{} : Bool}) -> {M.NatList.contains(M.NatList.drop(xs, n), k) == False{} : Bool}:
  match xs n:
    case _ 0n:
      nc
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      natlist_contains_drop_false(t, np, k, or_false_r(Nat.is_eq(h, k), M.NatList.contains(t, k), nc))

def natlist_all_unique_take(+xs: +List<Nat>, +n: Nat, +au: {M.NatList.all_unique(xs) == True{} : Bool}) -> {M.NatList.all_unique(M.NatList.take(xs, n)) == True{} : Bool}:
  match xs n:
    case _ 0n:
      {==}
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      +hn = not_true_elim(M.NatList.contains(t, h), and_true_l(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), au))
      +tu = and_true_r(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), au)
      and_intro(Bool.not(M.NatList.contains(M.NatList.take(t, np), h)), M.NatList.all_unique(M.NatList.take(t, np)), not_false_is_true(M.NatList.contains(M.NatList.take(t, np), h), natlist_contains_take_false(t, np, h, hn)), natlist_all_unique_take(t, np, tu))

def natlist_all_unique_drop(+xs: +List<Nat>, +n: Nat, +au: {M.NatList.all_unique(xs) == True{} : Bool}) -> {M.NatList.all_unique(M.NatList.drop(xs, n)) == True{} : Bool}:
  match xs n:
    case _ 0n:
      au
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      natlist_all_unique_drop(t, np, and_true_r(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), au))

def natlist_disjoint_take_drop(+xs: +List<Nat>, +n: Nat, +au: {M.NatList.all_unique(xs) == True{} : Bool}) -> {M.NatList.disjoint(M.NatList.take(xs, n), M.NatList.drop(xs, n)) == True{} : Bool}:
  match xs n:
    case _ 0n:
      {==}
    case Nil{} 1n+_:
      {==}
    case Con{h, t} 1n+np:
      +hn = not_true_elim(M.NatList.contains(t, h), and_true_l(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), au))
      +tu = and_true_r(Bool.not(M.NatList.contains(t, h)), M.NatList.all_unique(t), au)
      and_intro(Bool.not(M.NatList.contains(M.NatList.drop(t, np), h)), M.NatList.disjoint(M.NatList.take(t, np), M.NatList.drop(t, np)), not_false_is_true(M.NatList.contains(M.NatList.drop(t, np), h), natlist_contains_drop_false(t, np, h, hn)), natlist_disjoint_take_drop(t, np, tu))

def filter_random_full_unique(+ga: +List<M.PillarDeleg>, +gb: +List<M.PillarDeleg>, +total: Nat, +rand_count: Nat, +seed: Nat, +ga_len: {M.SortPD.len(ga) == total : Nat}, +u_ga: {M.PDList.unique_names(ga) == True{} : Bool}, +u_gb: {M.PDList.unique_names(gb) == True{} : Bool}, +disj_ab: {M.PDList.disjoint(ga, gb) == True{} : Bool}) -> {M.PDList.unique_names(M.SelOut.sel_of(M.Election.filter_random_full(ga, gb, total, rand_count, seed))) == True{} : Bool}:
  +top_total = Nat.sub(total, rand_count)
  +po1 = M.Rng.perm(M.Rng.init(seed), total)
  +top_idxs = M.PermOut.idxs_of(po1)
  +inv1 = perm_inv(M.Rng.init(seed), total)
  +p1_lt = PermGoInv.lt_of(po1, M.Rng.init(seed), 0n, total, inv1)
  +p1_u = PermGoInv.uniq_of(po1, M.Rng.init(seed), 0n, total, inv1)
  +p1_lt_ga = Equal.trans(Bool, M.NatList.all_lt(top_idxs, M.SortPD.len(ga)), M.NatList.all_lt(top_idxs, total), True{}, Equal.cong(Nat, Bool, k => M.NatList.all_lt(top_idxs, k), M.SortPD.len(ga), total, ga_len), p1_lt)
  +tk1 = M.NatList.take(top_idxs, top_total)
  +dr1 = M.NatList.drop(top_idxs, top_total)
  +tk1_lt = natlist_all_lt_take(top_idxs, top_total, M.SortPD.len(ga), p1_lt_ga)
  +dr1_lt = natlist_all_lt_drop(top_idxs, top_total, M.SortPD.len(ga), p1_lt_ga)
  +tk1_u = natlist_all_unique_take(top_idxs, top_total, p1_u)
  +dr1_u = natlist_all_unique_drop(top_idxs, top_total, p1_u)
  +disj_td = natlist_disjoint_take_drop(top_idxs, top_total, p1_u)
  +top_sel = M.PDList.gather(ga, tk1)
  +ga_u = M.PDList.gather(ga, dr1)
  +u_top = pdlist_gather_unique(tk1, ga, u_ga, tk1_lt, tk1_u)
  +u_gau = pdlist_gather_unique(dr1, ga, u_ga, dr1_lt, dr1_u)
  +disj_top_gau = pdlist_gather_disjoint(tk1, dr1, ga, u_ga, tk1_lt, dr1_lt, disj_td)
  +disj_gau_gb = pdlist_gather_disjoint_other(dr1, ga, gb, dr1_lt, disj_ab)
  +disj_gb_gau = pdlist_disjoint_flip(ga_u, gb, disj_gau_gb)
  +gb_ext = M.PDList.append(gb, ga_u)
  +u_gbext = pdlist_append_unique_intro(gb, ga_u, u_gb, u_gau, disj_gb_gau)
  +disj_top_gb = pdlist_gather_disjoint_other(tk1, ga, gb, tk1_lt, disj_ab)
  +disj_gb_top = pdlist_disjoint_flip(top_sel, gb, disj_top_gb)
  +disj_gau_top = pdlist_disjoint_flip(top_sel, ga_u, disj_top_gau)
  +disj_gbext_top = pdlist_disjoint_append_l(gb, ga_u, top_sel, disj_gb_top, disj_gau_top)
  +po2 = M.Rng.perm(M.Rng.init(1n+seed), M.SortPD.len(gb_ext))
  +r_idxs = M.PermOut.idxs_of(po2)
  +inv2 = perm_inv(M.Rng.init(1n+seed), M.SortPD.len(gb_ext))
  +p2_lt = PermGoInv.lt_of(po2, M.Rng.init(1n+seed), 0n, M.SortPD.len(gb_ext), inv2)
  +p2_u = PermGoInv.uniq_of(po2, M.Rng.init(1n+seed), 0n, M.SortPD.len(gb_ext), inv2)
  +tk2 = M.NatList.take(r_idxs, rand_count)
  +tk2_lt = natlist_all_lt_take(r_idxs, rand_count, M.SortPD.len(gb_ext), p2_lt)
  +tk2_u = natlist_all_unique_take(r_idxs, rand_count, p2_u)
  +rand_sel = M.PDList.gather(gb_ext, tk2)
  +u_rand = pdlist_gather_unique(tk2, gb_ext, u_gbext, tk2_lt, tk2_u)
  +disj_rand_top = pdlist_gather_disjoint_other(tk2, gb_ext, top_sel, tk2_lt, disj_gbext_top)
  +disj_top_rand = pdlist_disjoint_flip(rand_sel, top_sel, disj_rand_top)
  pdlist_append_unique_intro(top_sel, rand_sel, u_top, u_rand, disj_top_rand)

def filter_by_weight_full_split(+delegs: +List<M.PillarDeleg>, +total: Nat, +le: Bool, ele: {Nat.is_le(M.SortPD.len(delegs), total) == le : Bool}, enough: {Nat.is_le(total, M.SortPD.len(delegs)) == True{} : Bool}, uniq: {M.PDList.unique_names(delegs) == True{} : Bool}) -> SplitUniq<M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), total))), M.SplitPD.gb_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), total)))>:
  match le:
    case True{}:
      SplitUniq{uniq, {==}, pdlist_disjoint_flip(Nil{}, delegs, {==})}
    case False{}:
      +s = M.SortPD.sort(delegs)
      +u_s = pdlist_sort_unique(delegs, uniq)
      +u_cat = Equal.trans(Bool, M.PDList.unique_names(M.PDList.append(M.PDList.take(s, total), M.PDList.drop(s, total))), M.PDList.unique_names(s), True{}, Equal.cong(+List<M.PillarDeleg>, Bool, ys => M.PDList.unique_names(ys), M.PDList.append(M.PDList.take(s, total), M.PDList.drop(s, total)), s, pdlist_take_drop(s, total)), u_s)
      pdlist_append_unique_elim(M.PDList.take(s, total), M.PDList.drop(s, total), u_cat)

def le_antisym(+a: Nat, +b: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}, ba: {Nat.is_le(b, a) == True{} : Bool}) -> {a == b : Nat}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({0n == 1n+bp : Nat}, N.false_is_not_true(ba))
    case 1n+ap 0n:
      Empty.absurd({1n+ap == 0n : Nat}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp:
      Equal.cong(Nat, Nat, k => 1n+k, ap, bp, le_antisym(ap, bp, ab, ba))

def filter_by_weight_ga_len_eq(+delegs: +List<M.PillarDeleg>, +total: Nat, +le: Bool, ele: {Nat.is_le(M.SortPD.len(delegs), total) == le : Bool}, enough: {Nat.is_le(total, M.SortPD.len(delegs)) == True{} : Bool}) -> {M.SortPD.len(M.SplitPD.ga_of(Bool.pick(M.SplitPD, le, M.SplitPD{delegs, Nil{}}, M.Election.split_sorted(M.SortPD.sort(delegs), total)))) == total : Nat}:
  match le:
    case True{}:
      le_antisym(M.SortPD.len(delegs), total, ele, enough)
    case False{}:
      +s = M.SortPD.sort(delegs)
      +le_s = Equal.trans(Bool, Nat.is_le(total, M.SortPD.len(s)), Nat.is_le(total, M.SortPD.len(delegs)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(total, k), M.SortPD.len(s), M.SortPD.len(delegs), sort_len(delegs)), enough)
      pdlist_len_take(s, total, le_s)

def shuffle_order_unique(+sel: +List<M.PillarDeleg>, +d: Nat, +seed: Nat, u: {M.PDList.unique_names(sel) == True{} : Bool}) -> {M.Election.result_unique_names(M.Election.shuffle_order(sel, d, seed)) == True{} : Bool}:
  +po3 = M.Rng.perm(M.Rng.init(seed), M.SortPD.len(sel))
  +inv3 = perm_inv(M.Rng.init(seed), M.SortPD.len(sel))
  +p3_lt = PermGoInv.lt_of(po3, M.Rng.init(seed), 0n, M.SortPD.len(sel), inv3)
  +p3_u = PermGoInv.uniq_of(po3, M.Rng.init(seed), 0n, M.SortPD.len(sel), inv3)
  pdlist_gather_unique(M.PermOut.idxs_of(po3), sel, u, p3_lt, p3_u)

def lt_self_false(+a: Nat) -> {Nat.is_lt(a, a) == False{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      lt_self_false(ap)

def pdlist_disjoint_sort_r(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +disj: {M.PDList.disjoint(xs, ys) == True{} : Bool}) -> {M.PDList.disjoint(xs, M.SortPD.sort(ys)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.PillarDeleg{nh, _, _}, t}:
      +hy = and_true_l(Bool.not(M.PDList.has_name(ys, nh)), M.PDList.disjoint(t, ys), disj)
      +dt = and_true_r(Bool.not(M.PDList.has_name(ys, nh)), M.PDList.disjoint(t, ys), disj)
      +hs = Equal.trans(Bool, Bool.not(M.PDList.has_name(M.SortPD.sort(ys), nh)), Bool.not(M.PDList.has_name(ys, nh)), True{}, Equal.cong(Bool, Bool, Bool.not, M.PDList.has_name(M.SortPD.sort(ys), nh), M.PDList.has_name(ys, nh), pdlist_sort_has_name(ys, nh)), hy)
      and_intro(Bool.not(M.PDList.has_name(M.SortPD.sort(ys), nh)), M.PDList.disjoint(t, M.SortPD.sort(ys)), hs, pdlist_disjoint_sort_r(t, ys, dt))

def pdlist_disjoint_sort(+xs: +List<M.PillarDeleg>, +ys: +List<M.PillarDeleg>, +disj: {M.PDList.disjoint(xs, ys) == True{} : Bool}) -> {M.PDList.disjoint(M.SortPD.sort(xs), M.SortPD.sort(ys)) == True{} : Bool}:
  pdlist_disjoint_flip(M.SortPD.sort(ys), M.SortPD.sort(xs), pdlist_disjoint_sort_r(M.SortPD.sort(ys), xs, pdlist_disjoint_flip(xs, M.SortPD.sort(ys), pdlist_disjoint_sort_r(xs, ys, disj))))

def select_unique_core(+delegs: +List<M.PillarDeleg>, +nc_pred: Nat, +total: Nat, +rand_count: Nat, +seed: Nat, +teq: {total == 1n+nc_pred : Nat}, +enough: {Nat.is_le(total, M.SortPD.len(delegs)) == True{} : Bool}, +uniq: {M.PDList.unique_names(delegs) == True{} : Bool}) -> {M.Election.result_unique_names(M.Election.select_producers(delegs, total, rand_count, seed)) == True{} : Bool}:
  +one_le_tot = Equal.trans(Bool, Nat.is_le(1n, total), Nat.is_le(1n, 1n+nc_pred), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(1n, k), total, 1n+nc_pred, teq), A.le_zero(nc_pred))
  +d_ne = le_trans(1n, total, M.SortPD.len(delegs), one_le_tot, enough)
  +sp = M.Election.filter_by_weight(delegs, total)
  +ga = M.SplitPD.ga_of(sp)
  +gb = M.SplitPD.gb_of(sp)
  +ga_s = M.SortPD.sort(ga)
  +gb_s = M.SortPD.sort(gb)
  +ga_len = filter_by_weight_ga_len_eq(delegs, total, Nat.is_le(M.SortPD.len(delegs), total), {==}, enough)
  +ga_s_len = Equal.trans(Nat, M.SortPD.len(ga_s), M.SortPD.len(ga), total, sort_len(ga), ga_len)
  +is_small_f = Equal.trans(Bool, Nat.is_lt(M.SortPD.len(ga_s), total), Nat.is_lt(total, total), False{}, Equal.cong(Nat, Bool, k => Nat.is_lt(k, total), M.SortPD.len(ga_s), total, ga_s_len), lt_self_false(total))
  +su = filter_by_weight_full_split(delegs, total, Nat.is_le(M.SortPD.len(delegs), total), {==}, enough, uniq)
  +u_ga_s = pdlist_sort_unique(ga, SplitUniq.ux_of(ga, gb, su))
  +u_gb_s = pdlist_sort_unique(gb, SplitUniq.uy_of(ga, gb, su))
  +disj_s = pdlist_disjoint_sort(ga, gb, SplitUniq.disj_of(ga, gb, su))
  +so = M.Election.filter_random(ga, gb, total, rand_count, seed)
  +so_full = M.Election.filter_random_full(ga_s, gb_s, total, rand_count, seed)
  +so_eq = Equal.cong(Bool, M.SelOut, b => Bool.pick(M.SelOut, b, M.Election.filter_random_small(ga_s, total, seed), so_full), Nat.is_lt(M.SortPD.len(ga_s), total), False{}, is_small_f)
  +u_sel = Equal.trans(Bool, M.PDList.unique_names(M.SelOut.sel_of(so)), M.PDList.unique_names(M.SelOut.sel_of(so_full)), True{}, Equal.cong(M.SelOut, Bool, s => M.PDList.unique_names(M.SelOut.sel_of(s)), so, so_full, so_eq), filter_random_full_unique(ga_s, gb_s, total, rand_count, seed, ga_s_len, u_ga_s, u_gb_s, disj_s))
  +shuf_ok = shuffle_order_unique(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed, u_sel)
  +body_eq = select_nonempty_is_body(delegs, total, rand_count, seed, d_ne)
  Equal.trans(Bool, M.Election.result_unique_names(M.Election.select_producers(delegs, total, rand_count, seed)), M.Election.result_unique_names(M.Election.shuffle_order(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed)), True{}, Equal.cong(M.ElectionOut, Bool, o => M.Election.result_unique_names(o), M.Election.select_producers(delegs, total, rand_count, seed), M.Election.shuffle_order(M.SelOut.sel_of(so), M.SelOut.draws_of(so), seed), body_eq), shuf_ok)

# Law 14
def Laws.select_producers_unique_when_enough_pillars(delegs, nc_pred, rand_count, seed, enough, le_rc, uniq):
  select_unique_core(delegs, nc_pred, 1n+nc_pred, rand_count, seed, {==}, enough, uniq)

# =============================================================================
# Domain 1 Proofs: Incremental DelegationIndex vs FullState Scan (Laws 1-8)
# =============================================================================

# --- 1a. NatMap Sorted / Nonzero / Commutativity / Sum Library ---

def natmap_eq_refl(+m: +List<M.NatEntry>) -> {M.NatMap.eq(m, m) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{k, v}, t}:
      and_intro(Nat.is_eq(k, k), Bool.and(Nat.is_eq(v, v), M.NatMap.eq(t, t)),
        N.is_eq_same(k),
        and_intro(Nat.is_eq(v, v), M.NatMap.eq(t, t), N.is_eq_same(v), natmap_eq_refl(t)))

def natmap_keys_gt_mono(+m: +List<M.NatEntry>, +lo1: Nat, +lo2: Nat, lt: {Nat.is_lt(lo1, lo2) == True{} : Bool}, +kg: {M.NatMap.keys_gt(m, lo2) == True{} : Bool}) -> {M.NatMap.keys_gt(m, lo1) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, _}, t}:
      +gt2 = and_true_l(Nat.is_gt(ek, lo2), M.NatMap.keys_gt(t, ek), kg)
      +kgt = and_true_r(Nat.is_gt(ek, lo2), M.NatMap.keys_gt(t, ek), kg)
      +lt2 = Equal.trans(Bool, Nat.is_lt(lo2, ek), Nat.is_gt(ek, lo2), True{}, Equal.sym(Bool, Nat.is_gt(ek, lo2), Nat.is_lt(lo2, ek), A.cmp_swap_lt_gt(ek, lo2)), gt2)
      +lt1 = cmp_lt_trans(lo1, lo2, ek, lt, lt2)
      +gt1 = Equal.trans(Bool, Nat.is_gt(ek, lo1), Nat.is_lt(lo1, ek), True{}, A.cmp_swap_lt_gt(ek, lo1), lt1)
      and_intro(Nat.is_gt(ek, lo1), M.NatMap.keys_gt(t, ek), gt1, kgt)

def natmap_keys_gt_to_sorted(+m: +List<M.NatEntry>, +lo: Nat, e: {M.NatMap.keys_gt(m, lo) == True{} : Bool}) -> {M.NatMap.sorted(m) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, _}, t}:
      and_true_r(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), e)

def natmap_get_none_of_keys_gt(+m: +List<M.NatEntry>, +lo: Nat, +k: Nat, +kg: {M.NatMap.keys_gt(m, lo) == True{} : Bool}, +le: {Nat.is_le(k, lo) == True{} : Bool}) -> {M.NatMap.get(m, k) == None{} : Maybe<&2, Nat>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      +gt_ek = and_true_l(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), kg)
      +lt_lo_ek = Equal.trans(Bool, Nat.is_lt(lo, ek), Nat.is_gt(ek, lo), True{}, Equal.sym(Bool, Nat.is_gt(ek, lo), Nat.is_lt(lo, ek), A.cmp_swap_lt_gt(ek, lo)), gt_ek)
      +lt_k_ek = le_lt_trans(k, lo, ek, le, lt_lo_ek)
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, lt_is_cmp_lt(k, ek, lt_k_ek)) : {M.NatMap.get_pick(_, ev, M.NatMap.get(t, k)) == None{} : Maybe<&2, Nat>}
      {==}

def natmap_set_keys_gt_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +lo: Nat, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, +gt_k: {Nat.is_gt(k, lo) == True{} : Bool}, +gt_ek: {Nat.is_gt(ek, lo) == True{} : Bool}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {Nat.is_gt(k, ek) == True{} : Bool} -> {M.NatMap.keys_gt(M.NatMap.set(t, k, v), ek) == True{} : Bool}) -> {M.NatMap.keys_gt(M.NatMap.set_pick(c, k, v, ek, ev, t, M.NatMap.set(t, k, v)), lo) == True{} : Bool}:
  match c:
    case LT{}:
      +ek_gt_k = cmp_gt_is_gt(ek, k, cmp_lt_flip(k, ek, ec))
      and_intro(Nat.is_gt(k, lo), Bool.and(Nat.is_gt(ek, k), M.NatMap.keys_gt(t, ek)), gt_k, and_intro(Nat.is_gt(ek, k), M.NatMap.keys_gt(t, ek), ek_gt_k, kgt))
    case EQ{}:
      and_intro(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), gt_ek, kgt)
    case GT{}:
      and_intro(Nat.is_gt(ek, lo), M.NatMap.keys_gt(M.NatMap.set(t, k, v), ek), gt_ek, ih(cmp_gt_is_gt(k, ek, ec)))

def natmap_set_keys_gt(+m: +List<M.NatEntry>, +lo: Nat, +k: Nat, +v: Nat, +kg: {M.NatMap.keys_gt(m, lo) == True{} : Bool}, +gt_k: {Nat.is_gt(k, lo) == True{} : Bool}) -> {M.NatMap.keys_gt(M.NatMap.set(m, k, v), lo) == True{} : Bool}:
  match m:
    case Nil{}:
      and_intro(Nat.is_gt(k, lo), True{}, gt_k, {==})
    case Con{M.NatEntry{ek, ev}, t}:
      +gt_ek = and_true_l(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), kg)
      +kgt = and_true_r(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), kg)
      natmap_set_keys_gt_pick(k, v, ek, ev, t, lo, Nat.cmp(k, ek), {==}, gt_k, gt_ek, kgt, gt_ke => natmap_set_keys_gt(t, ek, k, v, kgt, gt_ke))

def natmap_set_sorted_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}) -> {M.NatMap.sorted(M.NatMap.set_pick(c, k, v, ek, ev, t, M.NatMap.set(t, k, v))) == True{} : Bool}:
  match c:
    case LT{}:
      +ek_gt_k = cmp_gt_is_gt(ek, k, cmp_lt_flip(k, ek, ec))
      and_intro(Nat.is_gt(ek, k), M.NatMap.keys_gt(t, ek), ek_gt_k, kgt)
    case EQ{}:
      kgt
    case GT{}:
      natmap_set_keys_gt(t, ek, k, v, kgt, cmp_gt_is_gt(k, ek, ec))

def natmap_set_sorted(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.sorted(M.NatMap.set(m, k, v)) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_set_sorted_pick(k, v, ek, ev, t, Nat.cmp(k, ek), {==}, s)

def natmap_del_keys_gt_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +lo: Nat, +c: Cmp, +gt_ek: {Nat.is_gt(ek, lo) == True{} : Bool}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.keys_gt(M.NatMap.del(t, k), ek) == True{} : Bool}) -> {M.NatMap.keys_gt(M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k)), lo) == True{} : Bool}:
  match c:
    case LT{}:
      and_intro(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), gt_ek, kgt)
    case EQ{}:
      +lt_lo_ek = Equal.trans(Bool, Nat.is_lt(lo, ek), Nat.is_gt(ek, lo), True{}, Equal.sym(Bool, Nat.is_gt(ek, lo), Nat.is_lt(lo, ek), A.cmp_swap_lt_gt(ek, lo)), gt_ek)
      natmap_keys_gt_mono(t, lo, ek, lt_lo_ek, kgt)
    case GT{}:
      and_intro(Nat.is_gt(ek, lo), M.NatMap.keys_gt(M.NatMap.del(t, k), ek), gt_ek, ih)

def natmap_del_keys_gt(+m: +List<M.NatEntry>, +lo: Nat, +k: Nat, +kg: {M.NatMap.keys_gt(m, lo) == True{} : Bool}) -> {M.NatMap.keys_gt(M.NatMap.del(m, k), lo) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      +gt_ek = and_true_l(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), kg)
      +kgt = and_true_r(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), kg)
      natmap_del_keys_gt_pick(k, ek, ev, t, lo, Nat.cmp(k, ek), gt_ek, kgt, natmap_del_keys_gt(t, ek, k, kgt))

def natmap_del_sorted_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}) -> {M.NatMap.sorted(M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k))) == True{} : Bool}:
  match c:
    case LT{}:
      kgt
    case EQ{}:
      natmap_keys_gt_to_sorted(t, ek, kgt)
    case GT{}:
      natmap_del_keys_gt(t, ek, k, kgt)

def natmap_del_sorted(+m: +List<M.NatEntry>, +k: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.sorted(M.NatMap.del(m, k)) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_del_sorted_pick(k, ek, ev, t, Nat.cmp(k, ek), s)

def natmap_set_opt_sorted(+m: +List<M.NatEntry>, +k: Nat, +ov: Maybe<&2, Nat>, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.sorted(M.NatMap.set_opt(m, k, ov)) == True{} : Bool}:
  match ov:
    case None{}:
      natmap_del_sorted(m, k, s)
    case Some{v}:
      natmap_set_sorted(m, k, v, s)

def natmap_set_nonzero_sorted_go(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +b: Bool, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.sorted(Bool.pick(+List<M.NatEntry>, b, M.NatMap.del(m, k), M.NatMap.set(m, k, v))) == True{} : Bool}:
  match b:
    case True{}:
      natmap_del_sorted(m, k, s)
    case False{}:
      natmap_set_sorted(m, k, v, s)

def natmap_set_nonzero_sorted(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.sorted(M.NatMap.set_nonzero(m, k, v)) == True{} : Bool}:
  natmap_set_nonzero_sorted_go(m, k, v, Nat.is_eq(v, 0n), s)

def natmap_set_all_nonzero_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, +ev_gt: {Nat.is_gt(ev, 0n) == True{} : Bool}, +tnz: {M.NatMap.all_nonzero(t) == True{} : Bool}, +v_gt: {Nat.is_gt(v, 0n) == True{} : Bool}, ih: {M.NatMap.all_nonzero(M.NatMap.set(t, k, v)) == True{} : Bool}) -> {M.NatMap.all_nonzero(M.NatMap.set_pick(c, k, v, ek, ev, t, M.NatMap.set(t, k, v))) == True{} : Bool}:
  match c:
    case LT{}:
      and_intro(Nat.is_gt(v, 0n), Bool.and(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t)), v_gt, and_intro(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), ev_gt, tnz))
    case EQ{}:
      and_intro(Nat.is_gt(v, 0n), M.NatMap.all_nonzero(t), v_gt, tnz)
    case GT{}:
      and_intro(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(M.NatMap.set(t, k, v)), ev_gt, ih)

def natmap_set_all_nonzero(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +nz: {M.NatMap.all_nonzero(m) == True{} : Bool}, +v_gt: {Nat.is_gt(v, 0n) == True{} : Bool}) -> {M.NatMap.all_nonzero(M.NatMap.set(m, k, v)) == True{} : Bool}:
  match m:
    case Nil{}:
      and_intro(Nat.is_gt(v, 0n), True{}, v_gt, {==})
    case Con{M.NatEntry{ek, ev}, t}:
      +ev_gt = and_true_l(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), nz)
      +tnz = and_true_r(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), nz)
      natmap_set_all_nonzero_pick(k, v, ek, ev, t, Nat.cmp(k, ek), ev_gt, tnz, v_gt, natmap_set_all_nonzero(t, k, v, tnz, v_gt))

def natmap_del_all_nonzero_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, +ev_gt: {Nat.is_gt(ev, 0n) == True{} : Bool}, +tnz: {M.NatMap.all_nonzero(t) == True{} : Bool}, ih: {M.NatMap.all_nonzero(M.NatMap.del(t, k)) == True{} : Bool}) -> {M.NatMap.all_nonzero(M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k))) == True{} : Bool}:
  match c:
    case LT{}:
      and_intro(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), ev_gt, tnz)
    case EQ{}:
      tnz
    case GT{}:
      and_intro(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(M.NatMap.del(t, k)), ev_gt, ih)

def natmap_del_all_nonzero(+m: +List<M.NatEntry>, +k: Nat, +nz: {M.NatMap.all_nonzero(m) == True{} : Bool}) -> {M.NatMap.all_nonzero(M.NatMap.del(m, k)) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      +ev_gt = and_true_l(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), nz)
      +tnz = and_true_r(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), nz)
      natmap_del_all_nonzero_pick(k, ek, ev, t, Nat.cmp(k, ek), ev_gt, tnz, natmap_del_all_nonzero(t, k, tnz))

def natmap_set_nonzero_all_nonzero(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +nz: {M.NatMap.all_nonzero(m) == True{} : Bool}) -> {M.NatMap.all_nonzero(M.NatMap.set_nonzero(m, k, v)) == True{} : Bool}:
  match v:
    case 0n:
      natmap_del_all_nonzero(m, k, nz)
    case 1n+vp:
      natmap_set_all_nonzero(m, k, 1n+vp, nz, {==})

def natmap_get_set_eq_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, ih: {M.NatMap.get(M.NatMap.set(t, k, v), k) == Some{v} : Maybe<&2, Nat>}) -> {M.NatMap.get(M.NatMap.set_pick(c, k, v, ek, ev, t, M.NatMap.set(t, k, v)), k) == Some{v} : Maybe<&2, Nat>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.NatMap.get_pick(_, v, M.NatMap.get(Con{M.NatEntry{ek, ev}, t}, k)) == Some{v} : Maybe<&2, Nat>}
      {==}
    case EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), EQ{}, ec) : {M.NatMap.get_pick(_, v, M.NatMap.get(t, k)) == Some{v} : Maybe<&2, Nat>}
      {==}
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.get_pick(_, ev, M.NatMap.get(M.NatMap.set(t, k, v), k)) == Some{v} : Maybe<&2, Nat>}
      ih

def natmap_get_set_eq(+m: +List<M.NatEntry>, +k: Nat, +v: Nat) -> {M.NatMap.get(M.NatMap.set(m, k, v), k) == Some{v} : Maybe<&2, Nat>}:
  match m:
    case Nil{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.NatMap.get_pick(_, v, None{}) == Some{v} : Maybe<&2, Nat>}
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_get_set_eq_pick(k, v, ek, ev, t, Nat.cmp(k, ek), {==}, natmap_get_set_eq(t, k, v))

def cmp_neq_cases(+a: Nat, +b: Nat, +c: Cmp, ec: {Nat.cmp(a, b) == c : Cmp}, neq: {Nat.is_eq(a, b) == False{} : Bool}) -> {c == EQ{} : Cmp} -> Empty:
  match c:
    case LT{}:
      e => N.false_is_not_true(Equal.cong(Cmp, Bool, Cmp.is_eq, LT{}, EQ{}, e))
    case EQ{}:
      _ => A.true_is_not_false(Equal.trans(Bool, True{}, Nat.is_eq(a, b), False{}, Equal.sym(Bool, Nat.is_eq(a, b), True{}, Equal.cong(Cmp, Bool, Cmp.is_eq, Nat.cmp(a, b), EQ{}, ec)), neq))
    case GT{}:
      e => N.false_is_not_true(Equal.cong(Cmp, Bool, Cmp.is_eq, GT{}, EQ{}, e))

def natmap_get_set_neq_nil(+k1: Nat, +k2: Nat, +v: Nat, +c: Cmp, ec: {Nat.cmp(k2, k1) == c : Cmp}, neq: {Nat.is_eq(k2, k1) == False{} : Bool}) -> {M.NatMap.get_pick(c, v, None{}) == None{} : Maybe<&2, Nat>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      Empty.absurd({Some{v} == None{} : Maybe<&2, Nat>}, cmp_neq_cases(k2, k1, EQ{}, ec, neq, {==}))
    case GT{}:
      {==}

def natmap_get_set_neq_lt(+k1: Nat, +k2: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c12: Cmp, e12: {Nat.cmp(k2, k1) == c12 : Cmp}, e1e: {Nat.cmp(k1, ek) == LT{} : Cmp}, neq: {Nat.is_eq(k2, k1) == False{} : Bool}) -> {M.NatMap.get_pick(c12, v, M.NatMap.get(Con{M.NatEntry{ek, ev}, t}, k2)) == M.NatMap.get(Con{M.NatEntry{ek, ev}, t}, k2) : Maybe<&2, Nat>}:
  match c12:
    case LT{}:
      +lt2e = cmp_lt_trans(k2, k1, ek, cmp_lt_is_lt(k2, k1, e12), cmp_lt_is_lt(k1, ek, e1e))
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, lt_is_cmp_lt(k2, ek, lt2e)) : {None{} == M.NatMap.get_pick(_, ev, M.NatMap.get(t, k2)) : Maybe<&2, Nat>}
      {==}
    case EQ{}:
      Empty.absurd({Some{v} == M.NatMap.get(Con{M.NatEntry{ek, ev}, t}, k2) : Maybe<&2, Nat>}, cmp_neq_cases(k2, k1, EQ{}, e12, neq, {==}))
    case GT{}:
      {==}

def natmap_get_set_neq_eq(+k1: Nat, +k2: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c2e: Cmp, e2e: {Nat.cmp(k2, ek) == c2e : Cmp}, e1e: {Nat.cmp(k1, ek) == EQ{} : Cmp}, neq: {Nat.is_eq(k2, k1) == False{} : Bool}) -> {M.NatMap.get_pick(c2e, v, M.NatMap.get(t, k2)) == M.NatMap.get_pick(c2e, ev, M.NatMap.get(t, k2)) : Maybe<&2, Nat>}:
  match c2e:
    case LT{}:
      {==}
    case EQ{}:
      +k2_ek = cmp_eq_is_eq(k2, ek, e2e)
      +k1_ek = cmp_eq_is_eq(k1, ek, e1e)
      +k2_k1 = Equal.trans(Nat, k2, ek, k1, k2_ek, Equal.sym(Nat, k1, ek, k1_ek))
      +eq_t = Equal.trans(Bool, Nat.is_eq(k2, k1), Nat.is_eq(k1, k1), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, k1), k2, k1, k2_k1), N.is_eq_same(k1))
      Empty.absurd({Some{v} == Some{ev} : Maybe<&2, Nat>}, A.true_is_not_false(Equal.trans(Bool, True{}, Nat.is_eq(k2, k1), False{}, Equal.sym(Bool, Nat.is_eq(k2, k1), True{}, eq_t), neq)))
    case GT{}:
      {==}

def natmap_get_set_neq_gt(+k1: Nat, +k2: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c2e: Cmp, ih: {M.NatMap.get(M.NatMap.set(t, k1, v), k2) == M.NatMap.get(t, k2) : Maybe<&2, Nat>}) -> {M.NatMap.get_pick(c2e, ev, M.NatMap.get(M.NatMap.set(t, k1, v), k2)) == M.NatMap.get_pick(c2e, ev, M.NatMap.get(t, k2)) : Maybe<&2, Nat>}:
  match c2e:
    case LT{}:
      {==}
    case EQ{}:
      {==}
    case GT{}:
      ih

def natmap_get_set_neq_pick(+k1: Nat, +k2: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c1e: Cmp, e1e: {Nat.cmp(k1, ek) == c1e : Cmp}, neq: {Nat.is_eq(k2, k1) == False{} : Bool}, ih: {M.NatMap.get(M.NatMap.set(t, k1, v), k2) == M.NatMap.get(t, k2) : Maybe<&2, Nat>}) -> {M.NatMap.get(M.NatMap.set_pick(c1e, k1, v, ek, ev, t, M.NatMap.set(t, k1, v)), k2) == M.NatMap.get(Con{M.NatEntry{ek, ev}, t}, k2) : Maybe<&2, Nat>}:
  match c1e:
    case LT{}:
      natmap_get_set_neq_lt(k1, k2, v, ek, ev, t, Nat.cmp(k2, k1), {==}, e1e, neq)
    case EQ{}:
      natmap_get_set_neq_eq(k1, k2, v, ek, ev, t, Nat.cmp(k2, ek), {==}, e1e, neq)
    case GT{}:
      natmap_get_set_neq_gt(k1, k2, v, ek, ev, t, Nat.cmp(k2, ek), ih)

def natmap_get_set_neq(+m: +List<M.NatEntry>, +k1: Nat, +k2: Nat, +v: Nat, +neq: {Nat.is_eq(k2, k1) == False{} : Bool}) -> {M.NatMap.get(M.NatMap.set(m, k1, v), k2) == M.NatMap.get(m, k2) : Maybe<&2, Nat>}:
  match m:
    case Nil{}:
      natmap_get_set_neq_nil(k1, k2, v, Nat.cmp(k2, k1), {==}, neq)
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_get_set_neq_pick(k1, k2, v, ek, ev, t, Nat.cmp(k1, ek), {==}, neq, natmap_get_set_neq(t, k1, k2, v, neq))

def natmap_get_del_eq_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.get(M.NatMap.del(t, k), k) == None{} : Maybe<&2, Nat>}) -> {M.NatMap.get(M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k)), k) == None{} : Maybe<&2, Nat>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, ec) : {M.NatMap.get_pick(_, ev, M.NatMap.get(t, k)) == None{} : Maybe<&2, Nat>}
      {==}
    case EQ{}:
      +ke = cmp_eq_is_eq(k, ek, ec)
      natmap_get_none_of_keys_gt(t, ek, k, kgt, Equal.trans(Bool, Nat.is_le(k, ek), Nat.is_le(ek, ek), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, ek), k, ek, ke), le_refl(ek)))
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.get_pick(_, ev, M.NatMap.get(M.NatMap.del(t, k), k)) == None{} : Maybe<&2, Nat>}
      ih

def natmap_get_del_eq(+m: +List<M.NatEntry>, +k: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.get(M.NatMap.del(m, k), k) == None{} : Maybe<&2, Nat>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_get_del_eq_pick(k, ek, ev, t, Nat.cmp(k, ek), {==}, s, natmap_get_del_eq(t, k, natmap_keys_gt_to_sorted(t, ek, s)))

def natmap_get_del_neq_eq(+k1: Nat, +k2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c2e: Cmp, e2e: {Nat.cmp(k2, ek) == c2e : Cmp}, e1e: {Nat.cmp(k1, ek) == EQ{} : Cmp}, neq: {Nat.is_eq(k2, k1) == False{} : Bool}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}) -> {M.NatMap.get(t, k2) == M.NatMap.get_pick(c2e, ev, M.NatMap.get(t, k2)) : Maybe<&2, Nat>}:
  match c2e:
    case LT{}:
      natmap_get_none_of_keys_gt(t, ek, k2, kgt, lt_to_le(k2, ek, cmp_lt_is_lt(k2, ek, e2e)))
    case EQ{}:
      +k2_k1 = Equal.trans(Nat, k2, ek, k1, cmp_eq_is_eq(k2, ek, e2e), Equal.sym(Nat, k1, ek, cmp_eq_is_eq(k1, ek, e1e)))
      +eq_t = Equal.trans(Bool, Nat.is_eq(k2, k1), Nat.is_eq(k1, k1), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, k1), k2, k1, k2_k1), N.is_eq_same(k1))
      Empty.absurd({M.NatMap.get(t, k2) == Some{ev} : Maybe<&2, Nat>}, A.true_is_not_false(Equal.trans(Bool, True{}, Nat.is_eq(k2, k1), False{}, Equal.sym(Bool, Nat.is_eq(k2, k1), True{}, eq_t), neq)))
    case GT{}:
      {==}

def natmap_get_del_neq_gt(+k1: Nat, +k2: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c2e: Cmp, ih: {M.NatMap.get(M.NatMap.del(t, k1), k2) == M.NatMap.get(t, k2) : Maybe<&2, Nat>}) -> {M.NatMap.get_pick(c2e, ev, M.NatMap.get(M.NatMap.del(t, k1), k2)) == M.NatMap.get_pick(c2e, ev, M.NatMap.get(t, k2)) : Maybe<&2, Nat>}:
  match c2e:
    case LT{}:
      {==}
    case EQ{}:
      {==}
    case GT{}:
      ih

def natmap_get_del_neq_pick(+k1: Nat, +k2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c1e: Cmp, e1e: {Nat.cmp(k1, ek) == c1e : Cmp}, neq: {Nat.is_eq(k2, k1) == False{} : Bool}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.get(M.NatMap.del(t, k1), k2) == M.NatMap.get(t, k2) : Maybe<&2, Nat>}) -> {M.NatMap.get(M.NatMap.del_pick(c1e, ek, ev, t, M.NatMap.del(t, k1)), k2) == M.NatMap.get(Con{M.NatEntry{ek, ev}, t}, k2) : Maybe<&2, Nat>}:
  match c1e:
    case LT{}:
      {==}
    case EQ{}:
      natmap_get_del_neq_eq(k1, k2, ek, ev, t, Nat.cmp(k2, ek), {==}, e1e, neq, kgt)
    case GT{}:
      natmap_get_del_neq_gt(k1, k2, ev, t, Nat.cmp(k2, ek), ih)

def natmap_get_del_neq(+m: +List<M.NatEntry>, +k1: Nat, +k2: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}, +neq: {Nat.is_eq(k2, k1) == False{} : Bool}) -> {M.NatMap.get(M.NatMap.del(m, k1), k2) == M.NatMap.get(m, k2) : Maybe<&2, Nat>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_get_del_neq_pick(k1, k2, ek, ev, t, Nat.cmp(k1, ek), {==}, neq, s, natmap_get_del_neq(t, k1, k2, natmap_keys_gt_to_sorted(t, ek, s), neq))

def natmap_get_or_zero_set_nz_eq(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.get_or_zero(M.NatMap.set_nonzero(m, k, v), k) == v : Nat}:
  match v:
    case 0n:
      Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.del(m, k), k), None{}, natmap_get_del_eq(m, k, s))
    case 1n+vp:
      Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(m, k, 1n+vp), k), Some{1n+vp}, natmap_get_set_eq(m, k, 1n+vp))

def natmap_get_or_zero_set_nz_neq(+m: +List<M.NatEntry>, +k1: Nat, +k2: Nat, +v: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}, +neq: {Nat.is_eq(k2, k1) == False{} : Bool}) -> {M.NatMap.get_or_zero(M.NatMap.set_nonzero(m, k1, v), k2) == M.NatMap.get_or_zero(m, k2) : Nat}:
  match v:
    case 0n:
      Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.del(m, k1), k2), M.NatMap.get(m, k2), natmap_get_del_neq(m, k1, k2, s, neq))
    case 1n+vp:
      Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(m, k1, 1n+vp), k2), M.NatMap.get(m, k2), natmap_get_set_neq(m, k1, k2, 1n+vp, neq))

# Same-key idempotence / cancellation laws for NatMap
def natmap_set_set_same_pick(+k: Nat, +v1: Nat, +v2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, ih: {M.NatMap.set(M.NatMap.set(t, k, v1), k, v2) == M.NatMap.set(t, k, v2) : +List<M.NatEntry>}) -> {M.NatMap.set(M.NatMap.set_pick(c, k, v1, ek, ev, t, M.NatMap.set(t, k, v1)), k, v2) == M.NatMap.set_pick(c, k, v2, ek, ev, t, M.NatMap.set(t, k, v2)) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.NatMap.set_pick(_, k, v2, k, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k, v2)) == Con{M.NatEntry{k, v2}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}
      {==}
    case EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), EQ{}, ec) : {M.NatMap.set_pick(_, k, v2, ek, v1, t, M.NatMap.set(t, k, v2)) == Con{M.NatEntry{ek, v2}, t} : +List<M.NatEntry>}
      {==}
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.set_pick(_, k, v2, ek, ev, M.NatMap.set(t, k, v1), M.NatMap.set(M.NatMap.set(t, k, v1), k, v2)) == Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k, v2)} : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.set(M.NatMap.set(t, k, v1), k, v2), M.NatMap.set(t, k, v2), ih)

def natmap_set_set_same(+m: +List<M.NatEntry>, +k: Nat, +v1: Nat, +v2: Nat) -> {M.NatMap.set(M.NatMap.set(m, k, v1), k, v2) == M.NatMap.set(m, k, v2) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.NatMap.set_pick(_, k, v2, k, v1, Nil{}, [M.NatEntry{k, v2}]) == [M.NatEntry{k, v2}] : +List<M.NatEntry>}
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_set_set_same_pick(k, v1, v2, ek, ev, t, Nat.cmp(k, ek), {==}, natmap_set_set_same(t, k, v1, v2))

def natmap_del_set_same_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, ih: {M.NatMap.del(M.NatMap.set(t, k, v), k) == M.NatMap.del(t, k) : +List<M.NatEntry>}) -> {M.NatMap.del(M.NatMap.set_pick(c, k, v, ek, ev, t, M.NatMap.set(t, k, v)), k) == M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k)) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.NatMap.del_pick(_, k, v, Con{M.NatEntry{ek, ev}, t}, M.NatMap.del(Con{M.NatEntry{ek, ev}, t}, k)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}
      {==}
    case EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), EQ{}, ec) : {M.NatMap.del_pick(_, ek, v, t, M.NatMap.del(t, k)) == t : +List<M.NatEntry>}
      {==}
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.set(t, k, v), M.NatMap.del(M.NatMap.set(t, k, v), k)) == Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k)} : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.del(M.NatMap.set(t, k, v), k), M.NatMap.del(t, k), ih)

def natmap_del_set_same(+m: +List<M.NatEntry>, +k: Nat, +v: Nat) -> {M.NatMap.del(M.NatMap.set(m, k, v), k) == M.NatMap.del(m, k) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      %Equal.sym(Cmp, Nat.cmp(k, k), EQ{}, cmp_same(k)) : {M.NatMap.del_pick(_, k, v, Nil{}, Nil{}) == Nil{} : +List<M.NatEntry>}
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_del_set_same_pick(k, v, ek, ev, t, Nat.cmp(k, ek), {==}, natmap_del_set_same(t, k, v))

def natmap_set_keys_gt_prepend(+m: +List<M.NatEntry>, +lo: Nat, +k: Nat, +v: Nat, +kg: {M.NatMap.keys_gt(m, lo) == True{} : Bool}, +le: {Nat.is_le(k, lo) == True{} : Bool}) -> {M.NatMap.set(m, k, v) == Con{M.NatEntry{k, v}, m} : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      +gt_ek = and_true_l(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), kg)
      +lt_lo_ek = Equal.trans(Bool, Nat.is_lt(lo, ek), Nat.is_gt(ek, lo), True{}, Equal.sym(Bool, Nat.is_gt(ek, lo), Nat.is_lt(lo, ek), A.cmp_swap_lt_gt(ek, lo)), gt_ek)
      +lt_k_ek = le_lt_trans(k, lo, ek, le, lt_lo_ek)
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, lt_is_cmp_lt(k, ek, lt_k_ek)) : {M.NatMap.set_pick(_, k, v, ek, ev, t, M.NatMap.set(t, k, v)) == Con{M.NatEntry{k, v}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}
      {==}

def natmap_del_keys_gt_id(+m: +List<M.NatEntry>, +lo: Nat, +k: Nat, +kg: {M.NatMap.keys_gt(m, lo) == True{} : Bool}, +le: {Nat.is_le(k, lo) == True{} : Bool}) -> {M.NatMap.del(m, k) == m : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      +gt_ek = and_true_l(Nat.is_gt(ek, lo), M.NatMap.keys_gt(t, ek), kg)
      +lt_lo_ek = Equal.trans(Bool, Nat.is_lt(lo, ek), Nat.is_gt(ek, lo), True{}, Equal.sym(Bool, Nat.is_gt(ek, lo), Nat.is_lt(lo, ek), A.cmp_swap_lt_gt(ek, lo)), gt_ek)
      +lt_k_ek = le_lt_trans(k, lo, ek, le, lt_lo_ek)
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, lt_is_cmp_lt(k, ek, lt_k_ek)) : {M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}
      {==}

def natmap_set_del_same_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.set(M.NatMap.del(t, k), k, v) == M.NatMap.set(t, k, v) : +List<M.NatEntry>}) -> {M.NatMap.set(M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k)), k, v) == M.NatMap.set_pick(c, k, v, ek, ev, t, M.NatMap.set(t, k, v)) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, ec) : {M.NatMap.set_pick(_, k, v, ek, ev, t, M.NatMap.set(t, k, v)) == Con{M.NatEntry{k, v}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}
      {==}
    case EQ{}:
      +ke = cmp_eq_is_eq(k, ek, ec)
      +p1 = natmap_set_keys_gt_prepend(t, ek, k, v, kgt, Equal.trans(Bool, Nat.is_le(k, ek), Nat.is_le(ek, ek), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, ek), k, ek, ke), le_refl(ek)))
      Equal.trans(+List<M.NatEntry>, M.NatMap.set(t, k, v), Con{M.NatEntry{k, v}, t}, Con{M.NatEntry{ek, v}, t}, p1, Equal.cong(Nat, +List<M.NatEntry>, x => Con{M.NatEntry{x, v}, t}, k, ek, ke))
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.set_pick(_, k, v, ek, ev, M.NatMap.del(t, k), M.NatMap.set(M.NatMap.del(t, k), k, v)) == Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k, v)} : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.set(M.NatMap.del(t, k), k, v), M.NatMap.set(t, k, v), ih)

def natmap_set_del_same(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.set(M.NatMap.del(m, k), k, v) == M.NatMap.set(m, k, v) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_set_del_same_pick(k, v, ek, ev, t, Nat.cmp(k, ek), {==}, s, natmap_set_del_same(t, k, v, natmap_keys_gt_to_sorted(t, ek, s)))

def natmap_del_del_same_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.del(M.NatMap.del(t, k), k) == M.NatMap.del(t, k) : +List<M.NatEntry>}) -> {M.NatMap.del(M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k)), k) == M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k)) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, ec) : {M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}
      {==}
    case EQ{}:
      +ke = cmp_eq_is_eq(k, ek, ec)
      natmap_del_keys_gt_id(t, ek, k, kgt, Equal.trans(Bool, Nat.is_le(k, ek), Nat.is_le(ek, ek), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, ek), k, ek, ke), le_refl(ek)))
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.del(t, k), M.NatMap.del(M.NatMap.del(t, k), k)) == Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k)} : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.del(M.NatMap.del(t, k), k), M.NatMap.del(t, k), ih)

def natmap_del_del_same(+m: +List<M.NatEntry>, +k: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.del(M.NatMap.del(m, k), k) == M.NatMap.del(m, k) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_del_del_same_pick(k, ek, ev, t, Nat.cmp(k, ek), {==}, s, natmap_del_del_same(t, k, natmap_keys_gt_to_sorted(t, ek, s)))

def natmap_set_opt_same(+m: +List<M.NatEntry>, +k: Nat, +ov1: Maybe<&2, Nat>, +ov2: Maybe<&2, Nat>, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.set_opt(M.NatMap.set_opt(m, k, ov1), k, ov2) == M.NatMap.set_opt(m, k, ov2) : +List<M.NatEntry>}:
  match ov1 ov2:
    case None{} None{}:
      natmap_del_del_same(m, k, s)
    case None{} Some{v2}:
      natmap_set_del_same(m, k, v2, s)
    case Some{v1} None{}:
      natmap_del_set_same(m, k, v1)
    case Some{v1} Some{v2}:
      natmap_set_set_same(m, k, v1, v2)

def natmap_set_opt_get_id_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ec: {Nat.cmp(k, ek) == c : Cmp}, +ov: Maybe<&2, Nat>, eov: {M.NatMap.get(t, k) == ov : Maybe<&2, Nat>}, ih: {M.NatMap.set_opt(t, k, ov) == t : +List<M.NatEntry>}) -> {M.NatMap.set_opt(Con{M.NatEntry{ek, ev}, t}, k, M.NatMap.get_pick(c, ev, ov)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), LT{}, ec) : {M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}
      {==}
    case EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k, ek), EQ{}, ec) : {M.NatMap.set_pick(_, k, ev, ek, ev, t, M.NatMap.set(t, k, ev)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}
      {==}
    case GT{}:
      match ov:
        case None{}:
          %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}
          Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.del(t, k), t, ih)
        case Some{v}:
          %Equal.sym(Cmp, Nat.cmp(k, ek), GT{}, ec) : {M.NatMap.set_pick(_, k, v, ek, ev, t, M.NatMap.set(t, k, v)) == Con{M.NatEntry{ek, ev}, t} : +List<M.NatEntry>}
          Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.set(t, k, v), t, ih)

def natmap_set_opt_get_id(+m: +List<M.NatEntry>, +k: Nat) -> {M.NatMap.set_opt(m, k, M.NatMap.get(m, k)) == m : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_set_opt_get_id_pick(k, ek, ev, t, Nat.cmp(k, ek), {==}, M.NatMap.get(t, k), {==}, natmap_set_opt_get_id(t, k))

def natmap_set_nz_same(+m: +List<M.NatEntry>, +k: Nat, +v1: Nat, +v2: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.set_nonzero(M.NatMap.set_nonzero(m, k, v1), k, v2) == M.NatMap.set_nonzero(m, k, v2) : +List<M.NatEntry>}:
  match v1 v2:
    case 0n 0n:
      natmap_del_del_same(m, k, s)
    case 0n 1n+vp2:
      natmap_set_del_same(m, k, 1n+vp2, s)
    case 1n+vp1 0n:
      natmap_del_set_same(m, k, 1n+vp1)
    case 1n+vp1 1n+vp2:
      natmap_set_set_same(m, k, 1n+vp1, 1n+vp2)

def maybe_some_inj(+a: Nat, +b: Nat, e: {Some{a} == Some{b} : Maybe<&2, Nat>}) -> {a == b : Nat}:
  Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), Some{a}, Some{b}, e)

def natmap_get_nz_gt_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, +ev_gt: {Nat.is_gt(ev, 0n) == True{} : Bool}, eg: {M.NatMap.get_pick(c, ev, M.NatMap.get(t, k)) == Some{v} : Maybe<&2, Nat>}, ih: {M.NatMap.get(t, k) == Some{v} : Maybe<&2, Nat>} -> {Nat.is_gt(v, 0n) == True{} : Bool}) -> {Nat.is_gt(v, 0n) == True{} : Bool}:
  match c:
    case LT{}:
      Empty.absurd({Nat.is_gt(v, 0n) == True{} : Bool}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{v}, None{}, Equal.sym(Maybe<&2, Nat>, None{}, Some{v}, eg))))
    case EQ{}:
      +ev_v = maybe_some_inj(ev, v, eg)
      Equal.trans(Bool, Nat.is_gt(v, 0n), Nat.is_gt(ev, 0n), True{}, Equal.cong(Nat, Bool, x => Nat.is_gt(x, 0n), v, ev, Equal.sym(Nat, ev, v, ev_v)), ev_gt)
    case GT{}:
      ih(eg)

def natmap_get_nz_gt(+m: +List<M.NatEntry>, +k: Nat, +v: Nat, +nz: {M.NatMap.all_nonzero(m) == True{} : Bool}, eg: {M.NatMap.get(m, k) == Some{v} : Maybe<&2, Nat>}) -> {Nat.is_gt(v, 0n) == True{} : Bool}:
  match m:
    case Nil{}:
      Empty.absurd({Nat.is_gt(v, 0n) == True{} : Bool}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{v}, None{}, Equal.sym(Maybe<&2, Nat>, None{}, Some{v}, eg))))
    case Con{M.NatEntry{ek, ev}, t}:
      +ev_gt = and_true_l(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), nz)
      +tnz = and_true_r(Nat.is_gt(ev, 0n), M.NatMap.all_nonzero(t), nz)
      natmap_get_nz_gt_pick(k, v, ek, ev, t, Nat.cmp(k, ek), ev_gt, eg, eg2 => natmap_get_nz_gt(t, k, v, tnz, eg2))

def gt_zero_to_eq_zero_false(+v: Nat, e: {Nat.is_gt(v, 0n) == True{} : Bool}) -> {Nat.is_eq(v, 0n) == False{} : Bool}:
  match v:
    case 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))
    case 1n+_:
      {==}

def natmap_set_nz_get_id_go(+m: +List<M.NatEntry>, +k: Nat, +ov: Maybe<&2, Nat>, +eov: {M.NatMap.get(m, k) == ov : Maybe<&2, Nat>}, +nz: {M.NatMap.all_nonzero(m) == True{} : Bool}) -> {M.NatMap.set_nonzero(m, k, M.NatMap.get_or_zero.go(ov)) == m : +List<M.NatEntry>}:
  match ov:
    case None{}:
      Equal.trans(+List<M.NatEntry>, M.NatMap.del(m, k), M.NatMap.set_opt(m, k, M.NatMap.get(m, k)), m, Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.NatMap.set_opt(m, k, x), None{}, M.NatMap.get(m, k), Equal.sym(Maybe<&2, Nat>, M.NatMap.get(m, k), None{}, eov)), natmap_set_opt_get_id(m, k))
    case Some{v}:
      +v_gt = natmap_get_nz_gt(m, k, v, nz, eov)
      +v_neq0 = gt_zero_to_eq_zero_false(v, v_gt)
      %Equal.sym(Bool, Nat.is_eq(v, 0n), False{}, v_neq0) : {Bool.pick(+List<M.NatEntry>, _, M.NatMap.del(m, k), M.NatMap.set(m, k, v)) == m : +List<M.NatEntry>}
      Equal.trans(+List<M.NatEntry>, M.NatMap.set(m, k, v), M.NatMap.set_opt(m, k, M.NatMap.get(m, k)), m, Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.NatMap.set_opt(m, k, x), Some{v}, M.NatMap.get(m, k), Equal.sym(Maybe<&2, Nat>, M.NatMap.get(m, k), Some{v}, eov)), natmap_set_opt_get_id(m, k))

def natmap_set_nz_get_id(+m: +List<M.NatEntry>, +k: Nat, +nz: {M.NatMap.all_nonzero(m) == True{} : Bool}) -> {M.NatMap.set_nonzero(m, k, M.NatMap.get_or_zero(m, k)) == m : +List<M.NatEntry>}:
  natmap_set_nz_get_id_go(m, k, M.NatMap.get(m, k), {==}, nz)

# Distinct-key commutativity for NatMap.set / NatMap.del / NatMap.set_nonzero
def natmap_set_comm_nil(+k1: Nat, +v1: Nat, +k2: Nat, +v2: Nat, +c: Cmp, +ec: {Nat.cmp(k1, k2) == c : Cmp}, +neq: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.NatMap.set([M.NatEntry{k1, v1}], k2, v2) == M.NatMap.set([M.NatEntry{k2, v2}], k1, v1) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      +gt21 = cmp_lt_flip(k1, k2, ec)
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, gt21) : {M.NatMap.set_pick(_, k2, v2, k1, v1, Nil{}, [M.NatEntry{k2, v2}]) == M.NatMap.set_pick(Nat.cmp(k1, k2), k1, v1, k2, v2, Nil{}, [M.NatEntry{k1, v1}]) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, k2), LT{}, ec) : {Con{M.NatEntry{k1, v1}, [M.NatEntry{k2, v2}]} == M.NatMap.set_pick(_, k1, v1, k2, v2, Nil{}, [M.NatEntry{k1, v1}]) : +List<M.NatEntry>}
      {==}
    case EQ{}:
      Empty.absurd({M.NatMap.set([M.NatEntry{k1, v1}], k2, v2) == M.NatMap.set([M.NatEntry{k2, v2}], k1, v1) : +List<M.NatEntry>}, cmp_neq_cases(k1, k2, EQ{}, ec, neq, {==}))
    case GT{}:
      +lt21 = cmp_gt_flip(k1, k2, ec)
      %Equal.sym(Cmp, Nat.cmp(k2, k1), LT{}, lt21) : {M.NatMap.set_pick(_, k2, v2, k1, v1, Nil{}, [M.NatEntry{k2, v2}]) == M.NatMap.set_pick(Nat.cmp(k1, k2), k1, v1, k2, v2, Nil{}, [M.NatEntry{k1, v1}]) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, k2), GT{}, ec) : {Con{M.NatEntry{k2, v2}, [M.NatEntry{k1, v1}]} == M.NatMap.set_pick(_, k1, v1, k2, v2, Nil{}, [M.NatEntry{k1, v1}]) : +List<M.NatEntry>}
      {==}

def natmap_set_comm_lt_lt(+k1: Nat, +v1: Nat, +k2: Nat, +v2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c12: Cmp, +e12: {Nat.cmp(k1, k2) == c12 : Cmp}, +e1e: {Nat.cmp(k1, ek) == LT{} : Cmp}, +e2e: {Nat.cmp(k2, ek) == LT{} : Cmp}, +neq: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.NatMap.set(Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}}, k2, v2) == M.NatMap.set(Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, ev}, t}}, k1, v1) : +List<M.NatEntry>}:
  match c12:
    case LT{}:
      +gt21 = cmp_lt_flip(k1, k2, e12)
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, gt21) : {M.NatMap.set_pick(_, k2, v2, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k2, v2)) == M.NatMap.set_pick(Nat.cmp(k1, k2), k1, v1, k2, v2, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1)) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, k2), LT{}, e12) : {Con{M.NatEntry{k1, v1}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k2, v2)} == M.NatMap.set_pick(_, k1, v1, k2, v2, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1)) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2e) : {Con{M.NatEntry{k1, v1}, M.NatMap.set_pick(_, k2, v2, ek, ev, t, M.NatMap.set(t, k2, v2))} == Con{M.NatEntry{k1, v1}, Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, ev}, t}}} : +List<M.NatEntry>}
      {==}
    case EQ{}:
      Empty.absurd({M.NatMap.set(Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}}, k2, v2) == M.NatMap.set(Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, ev}, t}}, k1, v1) : +List<M.NatEntry>}, cmp_neq_cases(k1, k2, EQ{}, e12, neq, {==}))
    case GT{}:
      +lt21 = cmp_gt_flip(k1, k2, e12)
      %Equal.sym(Cmp, Nat.cmp(k2, k1), LT{}, lt21) : {M.NatMap.set_pick(_, k2, v2, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k2, v2)) == M.NatMap.set_pick(Nat.cmp(k1, k2), k1, v1, k2, v2, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1)) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, k2), GT{}, e12) : {Con{M.NatEntry{k2, v2}, Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}}} == M.NatMap.set_pick(_, k1, v1, k2, v2, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1)) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), LT{}, e1e) : {Con{M.NatEntry{k2, v2}, Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}}} == Con{M.NatEntry{k2, v2}, M.NatMap.set_pick(_, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1))} : +List<M.NatEntry>}
      {==}

def natmap_set_comm_pick(+k1: Nat, +v1: Nat, +k2: Nat, +v2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c1: Cmp, +c2: Cmp, +e1: {Nat.cmp(k1, ek) == c1 : Cmp}, +e2: {Nat.cmp(k2, ek) == c2 : Cmp}, +neq: {Nat.is_eq(k1, k2) == False{} : Bool}, ih: {M.NatMap.set(M.NatMap.set(t, k1, v1), k2, v2) == M.NatMap.set(M.NatMap.set(t, k2, v2), k1, v1) : +List<M.NatEntry>}) -> {M.NatMap.set(M.NatMap.set_pick(c1, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1)), k2, v2) == M.NatMap.set(M.NatMap.set_pick(c2, k2, v2, ek, ev, t, M.NatMap.set(t, k2, v2)), k1, v1) : +List<M.NatEntry>}:
  match c1 c2:
    case LT{} LT{}:
      natmap_set_comm_lt_lt(k1, v1, k2, v2, ek, ev, t, Nat.cmp(k1, k2), {==}, e1, e2, neq)
    case LT{} EQ{}:
      +k2_eq = cmp_eq_is_eq(k2, ek, e2)
      +gt21 = Equal.trans(Cmp, Nat.cmp(k2, k1), Nat.cmp(ek, k1), GT{}, Equal.cong(Nat, Cmp, x => Nat.cmp(x, k1), k2, ek, k2_eq), cmp_lt_flip(k1, ek, e1))
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, gt21) : {M.NatMap.set_pick(_, k2, v2, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k2, v2)) == M.NatMap.set(Con{M.NatEntry{ek, v2}, t}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k2, ek), EQ{}, e2) : {Con{M.NatEntry{k1, v1}, M.NatMap.set_pick(_, k2, v2, ek, ev, t, M.NatMap.set(t, k2, v2))} == M.NatMap.set(Con{M.NatEntry{ek, v2}, t}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), LT{}, e1) : {Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, v2}, t}} == M.NatMap.set_pick(_, k1, v1, ek, v2, t, M.NatMap.set(t, k1, v1)) : +List<M.NatEntry>}
      {==}
    case LT{} GT{}:
      +lt12 = cmp_lt_trans(k1, ek, k2, cmp_lt_is_lt(k1, ek, e1), cmp_gt_is_lt(k2, ek, e2))
      +gt21 = cmp_lt_flip(k1, k2, lt_is_cmp_lt(k1, k2, lt12))
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, gt21) : {M.NatMap.set_pick(_, k2, v2, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k2, v2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k2, v2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {Con{M.NatEntry{k1, v1}, M.NatMap.set_pick(_, k2, v2, ek, ev, t, M.NatMap.set(t, k2, v2))} == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k2, v2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), LT{}, e1) : {Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k2, v2)}} == M.NatMap.set_pick(_, k1, v1, ek, ev, M.NatMap.set(t, k2, v2), M.NatMap.set(M.NatMap.set(t, k2, v2), k1, v1)) : +List<M.NatEntry>}
      {==}
    case EQ{} LT{}:
      +k1_eq = cmp_eq_is_eq(k1, ek, e1)
      +gt12 = Equal.trans(Cmp, Nat.cmp(k1, k2), Nat.cmp(ek, k2), GT{}, Equal.cong(Nat, Cmp, x => Nat.cmp(x, k2), k1, ek, k1_eq), cmp_lt_flip(k2, ek, e2))
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2) : {M.NatMap.set_pick(_, k2, v2, ek, v1, t, M.NatMap.set(t, k2, v2)) == M.NatMap.set(Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, ev}, t}}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, k2), GT{}, gt12) : {Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, v1}, t}} == M.NatMap.set_pick(_, k1, v1, k2, v2, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1)) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), EQ{}, e1) : {Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, v1}, t}} == Con{M.NatEntry{k2, v2}, M.NatMap.set_pick(_, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1))} : +List<M.NatEntry>}
      {==}
    case EQ{} EQ{}:
      +k1_k2 = Equal.trans(Nat, k1, ek, k2, cmp_eq_is_eq(k1, ek, e1), Equal.sym(Nat, k2, ek, cmp_eq_is_eq(k2, ek, e2)))
      +eq_t = Equal.trans(Bool, Nat.is_eq(k1, k2), Nat.is_eq(k2, k2), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, k2), k1, k2, k1_k2), N.is_eq_same(k2))
      Empty.absurd({M.NatMap.set(Con{M.NatEntry{ek, v1}, t}, k2, v2) == M.NatMap.set(Con{M.NatEntry{ek, v2}, t}, k1, v1) : +List<M.NatEntry>}, A.true_is_not_false(Equal.trans(Bool, True{}, Nat.is_eq(k1, k2), False{}, Equal.sym(Bool, Nat.is_eq(k1, k2), True{}, eq_t), neq)))
    case EQ{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {M.NatMap.set_pick(_, k2, v2, ek, v1, t, M.NatMap.set(t, k2, v2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k2, v2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), EQ{}, e1) : {Con{M.NatEntry{ek, v1}, M.NatMap.set(t, k2, v2)} == M.NatMap.set_pick(_, k1, v1, ek, ev, M.NatMap.set(t, k2, v2), M.NatMap.set(M.NatMap.set(t, k2, v2), k1, v1)) : +List<M.NatEntry>}
      {==}
    case GT{} LT{}:
      +lt21 = cmp_lt_trans(k2, ek, k1, cmp_lt_is_lt(k2, ek, e2), cmp_gt_is_lt(k1, ek, e1))
      +gt12 = cmp_lt_flip(k2, k1, lt_is_cmp_lt(k2, k1, lt21))
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2) : {M.NatMap.set_pick(_, k2, v2, ek, ev, M.NatMap.set(t, k1, v1), M.NatMap.set(M.NatMap.set(t, k1, v1), k2, v2)) == M.NatMap.set(Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, ev}, t}}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, k2), GT{}, gt12) : {Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k1, v1)}} == M.NatMap.set_pick(_, k1, v1, k2, v2, Con{M.NatEntry{ek, ev}, t}, M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1)) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), GT{}, e1) : {Con{M.NatEntry{k2, v2}, Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k1, v1)}} == Con{M.NatEntry{k2, v2}, M.NatMap.set_pick(_, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1))} : +List<M.NatEntry>}
      {==}
    case GT{} EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), EQ{}, e2) : {M.NatMap.set_pick(_, k2, v2, ek, ev, M.NatMap.set(t, k1, v1), M.NatMap.set(M.NatMap.set(t, k1, v1), k2, v2)) == M.NatMap.set(Con{M.NatEntry{ek, v2}, t}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), GT{}, e1) : {Con{M.NatEntry{ek, v2}, M.NatMap.set(t, k1, v1)} == M.NatMap.set_pick(_, k1, v1, ek, v2, t, M.NatMap.set(t, k1, v1)) : +List<M.NatEntry>}
      {==}
    case GT{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {M.NatMap.set_pick(_, k2, v2, ek, ev, M.NatMap.set(t, k1, v1), M.NatMap.set(M.NatMap.set(t, k1, v1), k2, v2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k2, v2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), GT{}, e1) : {Con{M.NatEntry{ek, ev}, M.NatMap.set(M.NatMap.set(t, k1, v1), k2, v2)} == M.NatMap.set_pick(_, k1, v1, ek, ev, M.NatMap.set(t, k2, v2), M.NatMap.set(M.NatMap.set(t, k2, v2), k1, v1)) : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.set(M.NatMap.set(t, k1, v1), k2, v2), M.NatMap.set(M.NatMap.set(t, k2, v2), k1, v1), ih)

def natmap_set_comm(+m: +List<M.NatEntry>, +k1: Nat, +v1: Nat, +k2: Nat, +v2: Nat, +neq: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.NatMap.set(M.NatMap.set(m, k1, v1), k2, v2) == M.NatMap.set(M.NatMap.set(m, k2, v2), k1, v1) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      natmap_set_comm_nil(k1, v1, k2, v2, Nat.cmp(k1, k2), {==}, neq)
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_set_comm_pick(k1, v1, k2, v2, ek, ev, t, Nat.cmp(k1, ek), Nat.cmp(k2, ek), {==}, {==}, neq, natmap_set_comm(t, k1, v1, k2, v2, neq))

def natmap_del_comm_pick(+k1: Nat, +k2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c1: Cmp, +c2: Cmp, +e1: {Nat.cmp(k1, ek) == c1 : Cmp}, +e2: {Nat.cmp(k2, ek) == c2 : Cmp}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.del(M.NatMap.del(t, k1), k2) == M.NatMap.del(M.NatMap.del(t, k2), k1) : +List<M.NatEntry>}) -> {M.NatMap.del(M.NatMap.del_pick(c1, ek, ev, t, M.NatMap.del(t, k1)), k2) == M.NatMap.del(M.NatMap.del_pick(c2, ek, ev, t, M.NatMap.del(t, k2)), k1) : +List<M.NatEntry>}:
  match c1 c2:
    case LT{} LT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2) : {M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k2)) == M.NatMap.del(Con{M.NatEntry{ek, ev}, t}, k1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), LT{}, e1) : {Con{M.NatEntry{ek, ev}, t} == M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k1)) : +List<M.NatEntry>}
      {==}
    case LT{} EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), EQ{}, e2) : {M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k2)) == M.NatMap.del(t, k1) : +List<M.NatEntry>}
      Equal.sym(+List<M.NatEntry>, M.NatMap.del(t, k1), t, natmap_del_keys_gt_id(t, ek, k1, kgt, lt_to_le(k1, ek, cmp_lt_is_lt(k1, ek, e1))))
    case LT{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k2)) == M.NatMap.del(Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)}, k1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), LT{}, e1) : {Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)} == M.NatMap.del_pick(_, ek, ev, M.NatMap.del(t, k2), M.NatMap.del(M.NatMap.del(t, k2), k1)) : +List<M.NatEntry>}
      {==}
    case EQ{} LT{}:
      %Equal.sym(Cmp, Nat.cmp(k1, ek), EQ{}, e1) : {M.NatMap.del(t, k2) == M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k1)) : +List<M.NatEntry>}
      natmap_del_keys_gt_id(t, ek, k2, kgt, lt_to_le(k2, ek, cmp_lt_is_lt(k2, ek, e2)))
    case EQ{} EQ{}:
      +k1_k2 = Equal.trans(Nat, k1, ek, k2, cmp_eq_is_eq(k1, ek, e1), Equal.sym(Nat, k2, ek, cmp_eq_is_eq(k2, ek, e2)))
      Equal.cong(Nat, +List<M.NatEntry>, x => M.NatMap.del(t, x), k2, k1, Equal.sym(Nat, k1, k2, k1_k2))
    case EQ{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(k1, ek), EQ{}, e1) : {M.NatMap.del(t, k2) == M.NatMap.del_pick(_, ek, ev, M.NatMap.del(t, k2), M.NatMap.del(M.NatMap.del(t, k2), k1)) : +List<M.NatEntry>}
      {==}
    case GT{} LT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.del(t, k1), M.NatMap.del(M.NatMap.del(t, k1), k2)) == M.NatMap.del(Con{M.NatEntry{ek, ev}, t}, k1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), GT{}, e1) : {Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k1)} == M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k1)) : +List<M.NatEntry>}
      {==}
    case GT{} EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), EQ{}, e2) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.del(t, k1), M.NatMap.del(M.NatMap.del(t, k1), k2)) == M.NatMap.del(t, k1) : +List<M.NatEntry>}
      {==}
    case GT{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.del(t, k1), M.NatMap.del(M.NatMap.del(t, k1), k2)) == M.NatMap.del(Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)}, k1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), GT{}, e1) : {Con{M.NatEntry{ek, ev}, M.NatMap.del(M.NatMap.del(t, k1), k2)} == M.NatMap.del_pick(_, ek, ev, M.NatMap.del(t, k2), M.NatMap.del(M.NatMap.del(t, k2), k1)) : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.del(M.NatMap.del(t, k1), k2), M.NatMap.del(M.NatMap.del(t, k2), k1), ih)

def natmap_del_comm(+m: +List<M.NatEntry>, +k1: Nat, +k2: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.del(M.NatMap.del(m, k1), k2) == M.NatMap.del(M.NatMap.del(m, k2), k1) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_del_comm_pick(k1, k2, ek, ev, t, Nat.cmp(k1, ek), Nat.cmp(k2, ek), {==}, {==}, s, natmap_del_comm(t, k1, k2, natmap_keys_gt_to_sorted(t, ek, s)))

def natmap_del_set_comm_nil(+k1: Nat, +v1: Nat, +k2: Nat, +c: Cmp, ec: {Nat.cmp(k2, k1) == c : Cmp}, neq: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.NatMap.del([M.NatEntry{k1, v1}], k2) == [M.NatEntry{k1, v1}] : +List<M.NatEntry>}:
  match c:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, k1), LT{}, ec) : {M.NatMap.del_pick(_, k1, v1, Nil{}, Nil{}) == [M.NatEntry{k1, v1}] : +List<M.NatEntry>}
      {==}
    case EQ{}:
      +neq2 = Equal.trans(Bool, Nat.is_eq(k2, k1), Nat.is_eq(k1, k2), False{}, cmp_eq_sym(k2, k1), neq)
      Empty.absurd({M.NatMap.del([M.NatEntry{k1, v1}], k2) == [M.NatEntry{k1, v1}] : +List<M.NatEntry>}, cmp_neq_cases(k2, k1, EQ{}, ec, neq2, {==}))
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, ec) : {M.NatMap.del_pick(_, k1, v1, Nil{}, Nil{}) == [M.NatEntry{k1, v1}] : +List<M.NatEntry>}
      {==}

def natmap_del_set_comm_lt_lt(+k1: Nat, +v1: Nat, +k2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c21: Cmp, e21: {Nat.cmp(k2, k1) == c21 : Cmp}, e2e: {Nat.cmp(k2, ek) == LT{} : Cmp}, neq: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.NatMap.del(Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}}, k2) == Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}:
  match c21:
    case LT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, k1), LT{}, e21) : {M.NatMap.del_pick(_, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.del(Con{M.NatEntry{ek, ev}, t}, k2)) == Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}
      {==}
    case EQ{}:
      +neq2 = Equal.trans(Bool, Nat.is_eq(k2, k1), Nat.is_eq(k1, k2), False{}, cmp_eq_sym(k2, k1), neq)
      Empty.absurd({M.NatMap.del(Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}}, k2) == Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}, cmp_neq_cases(k2, k1, EQ{}, e21, neq2, {==}))
    case GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, e21) : {M.NatMap.del_pick(_, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.del(Con{M.NatEntry{ek, ev}, t}, k2)) == Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2e) : {Con{M.NatEntry{k1, v1}, M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k2))} == Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}} : +List<M.NatEntry>}
      {==}

def natmap_del_set_comm_pick(+k1: Nat, +v1: Nat, +k2: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c1: Cmp, +c2: Cmp, +e1: {Nat.cmp(k1, ek) == c1 : Cmp}, +e2: {Nat.cmp(k2, ek) == c2 : Cmp}, +neq: {Nat.is_eq(k1, k2) == False{} : Bool}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.del(M.NatMap.set(t, k1, v1), k2) == M.NatMap.set(M.NatMap.del(t, k2), k1, v1) : +List<M.NatEntry>}) -> {M.NatMap.del(M.NatMap.set_pick(c1, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1)), k2) == M.NatMap.set(M.NatMap.del_pick(c2, ek, ev, t, M.NatMap.del(t, k2)), k1, v1) : +List<M.NatEntry>}:
  match c1 c2:
    case LT{} LT{}:
      %Equal.sym(Cmp, Nat.cmp(k1, ek), LT{}, e1) : {M.NatMap.del(Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, t}}, k2) == M.NatMap.set_pick(_, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1)) : +List<M.NatEntry>}
      natmap_del_set_comm_lt_lt(k1, v1, k2, ek, ev, t, Nat.cmp(k2, k1), {==}, e2, neq)
    case LT{} EQ{}:
      +k2_eq = cmp_eq_is_eq(k2, ek, e2)
      +gt21 = Equal.trans(Cmp, Nat.cmp(k2, k1), Nat.cmp(ek, k1), GT{}, Equal.cong(Nat, Cmp, x => Nat.cmp(x, k1), k2, ek, k2_eq), cmp_lt_flip(k1, ek, e1))
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, gt21) : {M.NatMap.del_pick(_, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.del(Con{M.NatEntry{ek, ev}, t}, k2)) == M.NatMap.set(t, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k2, ek), EQ{}, e2) : {Con{M.NatEntry{k1, v1}, M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k2))} == M.NatMap.set(t, k1, v1) : +List<M.NatEntry>}
      Equal.sym(+List<M.NatEntry>, M.NatMap.set(t, k1, v1), Con{M.NatEntry{k1, v1}, t}, natmap_set_keys_gt_prepend(t, ek, k1, v1, kgt, lt_to_le(k1, ek, cmp_lt_is_lt(k1, ek, e1))))
    case LT{} GT{}:
      +lt12 = cmp_lt_trans(k1, ek, k2, cmp_lt_is_lt(k1, ek, e1), cmp_gt_is_lt(k2, ek, e2))
      +gt21 = cmp_lt_flip(k1, k2, lt_is_cmp_lt(k1, k2, lt12))
      %Equal.sym(Cmp, Nat.cmp(k2, k1), GT{}, gt21) : {M.NatMap.del_pick(_, k1, v1, Con{M.NatEntry{ek, ev}, t}, M.NatMap.del(Con{M.NatEntry{ek, ev}, t}, k2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {Con{M.NatEntry{k1, v1}, M.NatMap.del_pick(_, ek, ev, t, M.NatMap.del(t, k2))} == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), LT{}, e1) : {Con{M.NatEntry{k1, v1}, Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)}} == M.NatMap.set_pick(_, k1, v1, ek, ev, M.NatMap.del(t, k2), M.NatMap.set(M.NatMap.del(t, k2), k1, v1)) : +List<M.NatEntry>}
      {==}
    case EQ{} LT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2) : {M.NatMap.del_pick(_, ek, v1, t, M.NatMap.del(t, k2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), EQ{}, e1) : {Con{M.NatEntry{ek, v1}, t} == M.NatMap.set_pick(_, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1)) : +List<M.NatEntry>}
      {==}
    case EQ{} EQ{}:
      +k1_k2 = Equal.trans(Nat, k1, ek, k2, cmp_eq_is_eq(k1, ek, e1), Equal.sym(Nat, k2, ek, cmp_eq_is_eq(k2, ek, e2)))
      +eq_t = Equal.trans(Bool, Nat.is_eq(k1, k2), Nat.is_eq(k2, k2), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(x, k2), k1, k2, k1_k2), N.is_eq_same(k2))
      Empty.absurd({M.NatMap.del(Con{M.NatEntry{ek, v1}, t}, k2) == M.NatMap.set(t, k1, v1) : +List<M.NatEntry>}, A.true_is_not_false(Equal.trans(Bool, True{}, Nat.is_eq(k1, k2), False{}, Equal.sym(Bool, Nat.is_eq(k1, k2), True{}, eq_t), neq)))
    case EQ{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {M.NatMap.del_pick(_, ek, v1, t, M.NatMap.del(t, k2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), EQ{}, e1) : {Con{M.NatEntry{ek, v1}, M.NatMap.del(t, k2)} == M.NatMap.set_pick(_, k1, v1, ek, ev, M.NatMap.del(t, k2), M.NatMap.set(M.NatMap.del(t, k2), k1, v1)) : +List<M.NatEntry>}
      {==}
    case GT{} LT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), LT{}, e2) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.set(t, k1, v1), M.NatMap.del(M.NatMap.set(t, k1, v1), k2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, t}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), GT{}, e1) : {Con{M.NatEntry{ek, ev}, M.NatMap.set(t, k1, v1)} == M.NatMap.set_pick(_, k1, v1, ek, ev, t, M.NatMap.set(t, k1, v1)) : +List<M.NatEntry>}
      {==}
    case GT{} EQ{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), EQ{}, e2) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.set(t, k1, v1), M.NatMap.del(M.NatMap.set(t, k1, v1), k2)) == M.NatMap.set(t, k1, v1) : +List<M.NatEntry>}
      {==}
    case GT{} GT{}:
      %Equal.sym(Cmp, Nat.cmp(k2, ek), GT{}, e2) : {M.NatMap.del_pick(_, ek, ev, M.NatMap.set(t, k1, v1), M.NatMap.del(M.NatMap.set(t, k1, v1), k2)) == M.NatMap.set(Con{M.NatEntry{ek, ev}, M.NatMap.del(t, k2)}, k1, v1) : +List<M.NatEntry>}
      %Equal.sym(Cmp, Nat.cmp(k1, ek), GT{}, e1) : {Con{M.NatEntry{ek, ev}, M.NatMap.del(M.NatMap.set(t, k1, v1), k2)} == M.NatMap.set_pick(_, k1, v1, ek, ev, M.NatMap.del(t, k2), M.NatMap.set(M.NatMap.del(t, k2), k1, v1)) : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{ek, ev}, r}, M.NatMap.del(M.NatMap.set(t, k1, v1), k2), M.NatMap.set(M.NatMap.del(t, k2), k1, v1), ih)

def natmap_del_set_comm(+m: +List<M.NatEntry>, +k1: Nat, +v1: Nat, +k2: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}, +neq: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.NatMap.del(M.NatMap.set(m, k1, v1), k2) == M.NatMap.set(M.NatMap.del(m, k2), k1, v1) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      natmap_del_set_comm_nil(k1, v1, k2, Nat.cmp(k2, k1), {==}, neq)
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_del_set_comm_pick(k1, v1, k2, ek, ev, t, Nat.cmp(k1, ek), Nat.cmp(k2, ek), {==}, {==}, neq, s, natmap_del_set_comm(t, k1, v1, k2, natmap_keys_gt_to_sorted(t, ek, s), neq))

def natmap_set_nz_comm(+m: +List<M.NatEntry>, +k1: Nat, +v1: Nat, +k2: Nat, +v2: Nat, +s: {M.NatMap.sorted(m) == True{} : Bool}, +neq: {Nat.is_eq(k1, k2) == False{} : Bool}) -> {M.NatMap.set_nonzero(M.NatMap.set_nonzero(m, k1, v1), k2, v2) == M.NatMap.set_nonzero(M.NatMap.set_nonzero(m, k2, v2), k1, v1) : +List<M.NatEntry>}:
  match v1 v2:
    case 0n 0n:
      natmap_del_comm(m, k1, k2, s)
    case 0n 1n+vp2:
      +neq2 = Equal.trans(Bool, Nat.is_eq(k2, k1), Nat.is_eq(k1, k2), False{}, cmp_eq_sym(k2, k1), neq)
      Equal.sym(+List<M.NatEntry>, M.NatMap.del(M.NatMap.set(m, k2, 1n+vp2), k1), M.NatMap.set(M.NatMap.del(m, k1), k2, 1n+vp2), natmap_del_set_comm(m, k2, 1n+vp2, k1, s, neq2))
    case 1n+vp1 0n:
      natmap_del_set_comm(m, k1, 1n+vp1, k2, s, neq)
    case 1n+vp1 1n+vp2:
      natmap_set_comm(m, k1, 1n+vp1, k2, 1n+vp2, neq)

# NatMap.sum_vals lemmas for Laws 4 & 5
def sub_zero_r(+a: Nat) -> {Nat.sub(a, 0n) == a : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      {==}

def sub_add_assoc_le(+a: Nat, +b: Nat, +c: Nat, le: {Nat.is_le(c, a) == True{} : Bool}) -> {Nat.sub(Nat.add(a, b), c) == Nat.add(Nat.sub(a, c), b) : Nat}:
  match a c:
    case 0n 0n:
      sub_zero_r(b)
    case 0n 1n+cp:
      Empty.absurd({Nat.sub(b, 1n+cp) == b : Nat}, N.false_is_not_true(le))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+cp:
      sub_add_assoc_le(ap, b, cp, le)

def sub_add_assoc_r_le(+a: Nat, +b: Nat, +c: Nat, le: {Nat.is_le(c, b) == True{} : Bool}) -> {Nat.sub(Nat.add(a, b), c) == Nat.add(a, Nat.sub(b, c)) : Nat}:
  %N.add_comm(b, a) : {Nat.sub(_, c) == Nat.add(a, Nat.sub(b, c)) : Nat}
  %N.add_comm(Nat.sub(b, c), a) : {Nat.sub(Nat.add(b, a), c) == _ : Nat}
  sub_add_assoc_le(b, a, c, le)

def natmap_get_le_sum_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ih: {Nat.is_le(M.NatMap.get_or_zero(t, k), M.NatMap.sum_vals(t)) == True{} : Bool}) -> {Nat.is_le(M.NatMap.get_or_zero.go(M.NatMap.get_pick(c, ev, M.NatMap.get(t, k))), Nat.add(ev, M.NatMap.sum_vals(t))) == True{} : Bool}:
  match c:
    case LT{}:
      A.le_zero(Nat.add(ev, M.NatMap.sum_vals(t)))
    case EQ{}:
      le_add_r(ev, M.NatMap.sum_vals(t))
    case GT{}:
      le_trans(M.NatMap.get_or_zero(t, k), M.NatMap.sum_vals(t), Nat.add(ev, M.NatMap.sum_vals(t)), ih, le_add_l(ev, M.NatMap.sum_vals(t)))

def natmap_get_le_sum(+m: +List<M.NatEntry>, +k: Nat) -> {Nat.is_le(M.NatMap.get_or_zero(m, k), M.NatMap.sum_vals(m)) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_get_le_sum_pick(k, ek, ev, t, Nat.cmp(k, ek), natmap_get_le_sum(t, k))

def natmap_sum_del_pick(+k: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ih: {M.NatMap.sum_vals(M.NatMap.del(t, k)) == Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)) : Nat}) -> {M.NatMap.sum_vals(M.NatMap.del_pick(c, ek, ev, t, M.NatMap.del(t, k))) == Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero.go(M.NatMap.get_pick(c, ev, M.NatMap.get(t, k)))) : Nat}:
  match c:
    case LT{}:
      Equal.sym(Nat, Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), 0n), Nat.add(ev, M.NatMap.sum_vals(t)), sub_zero_r(Nat.add(ev, M.NatMap.sum_vals(t))))
    case EQ{}:
      Equal.sym(Nat, Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), ev), M.NatMap.sum_vals(t), sub_add_l(ev, M.NatMap.sum_vals(t)))
    case GT{}:
      Equal.trans(Nat, Nat.add(ev, M.NatMap.sum_vals(M.NatMap.del(t, k))), Nat.add(ev, Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k))), Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero(t, k)), Equal.cong(Nat, Nat, r => Nat.add(ev, r), M.NatMap.sum_vals(M.NatMap.del(t, k)), Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)), ih), Equal.sym(Nat, Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero(t, k)), Nat.add(ev, Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k))), sub_add_assoc_r_le(ev, M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k), natmap_get_le_sum(t, k))))

def natmap_sum_del(+m: +List<M.NatEntry>, +k: Nat) -> {M.NatMap.sum_vals(M.NatMap.del(m, k)) == Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)) : Nat}:
  match m:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_sum_del_pick(k, ek, ev, t, Nat.cmp(k, ek), natmap_sum_del(t, k))

def natmap_sum_set_pick(+k: Nat, +v: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +c: Cmp, ih: {M.NatMap.sum_vals(M.NatMap.set(t, k, v)) == Nat.add(Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)), v) : Nat}) -> {M.NatMap.sum_vals(M.NatMap.set_pick(c, k, v, ek, ev, t, M.NatMap.set(t, k, v))) == Nat.add(Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero.go(M.NatMap.get_pick(c, ev, M.NatMap.get(t, k)))), v) : Nat}:
  match c:
    case LT{}:
      +p1 = N.add_comm(v, Nat.add(ev, M.NatMap.sum_vals(t)))
      Equal.trans(Nat, Nat.add(v, Nat.add(ev, M.NatMap.sum_vals(t))), Nat.add(Nat.add(ev, M.NatMap.sum_vals(t)), v), Nat.add(Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), 0n), v), p1, Equal.cong(Nat, Nat, r => Nat.add(r, v), Nat.add(ev, M.NatMap.sum_vals(t)), Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), 0n), Equal.sym(Nat, Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), 0n), Nat.add(ev, M.NatMap.sum_vals(t)), sub_zero_r(Nat.add(ev, M.NatMap.sum_vals(t))))))
    case EQ{}:
      Equal.trans(Nat, Nat.add(v, M.NatMap.sum_vals(t)), Nat.add(M.NatMap.sum_vals(t), v), Nat.add(Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), ev), v), N.add_comm(v, M.NatMap.sum_vals(t)), Equal.cong(Nat, Nat, r => Nat.add(r, v), M.NatMap.sum_vals(t), Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), ev), Equal.sym(Nat, Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), ev), M.NatMap.sum_vals(t), sub_add_l(ev, M.NatMap.sum_vals(t)))))
    case GT{}:
      +p1 = Equal.cong(Nat, Nat, r => Nat.add(ev, r), M.NatMap.sum_vals(M.NatMap.set(t, k, v)), Nat.add(Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)), v), ih)
      +p2 = Equal.sym(Nat, Nat.add(Nat.add(ev, Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k))), v), Nat.add(ev, Nat.add(Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)), v)), N.add_assoc(ev, Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)), v))
      +p3 = Equal.cong(Nat, Nat, r => Nat.add(r, v), Nat.add(ev, Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k))), Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero(t, k)), Equal.sym(Nat, Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero(t, k)), Nat.add(ev, Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k))), sub_add_assoc_r_le(ev, M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k), natmap_get_le_sum(t, k))))
      Equal.trans(Nat, Nat.add(ev, M.NatMap.sum_vals(M.NatMap.set(t, k, v))), Nat.add(ev, Nat.add(Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)), v)), Nat.add(Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero(t, k)), v), p1, Equal.trans(Nat, Nat.add(ev, Nat.add(Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k)), v)), Nat.add(Nat.add(ev, Nat.sub(M.NatMap.sum_vals(t), M.NatMap.get_or_zero(t, k))), v), Nat.add(Nat.sub(Nat.add(ev, M.NatMap.sum_vals(t)), M.NatMap.get_or_zero(t, k)), v), p2, p3))

def natmap_sum_set(+m: +List<M.NatEntry>, +k: Nat, +v: Nat) -> {M.NatMap.sum_vals(M.NatMap.set(m, k, v)) == Nat.add(Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)), v) : Nat}:
  match m:
    case Nil{}:
      N.add_zero(v)
    case Con{M.NatEntry{ek, ev}, t}:
      natmap_sum_set_pick(k, v, ek, ev, t, Nat.cmp(k, ek), natmap_sum_set(t, k, v))

def natmap_sum_set_nz(+m: +List<M.NatEntry>, +k: Nat, +v: Nat) -> {M.NatMap.sum_vals(M.NatMap.set_nonzero(m, k, v)) == Nat.add(Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)), v) : Nat}:
  match v:
    case 0n:
      Equal.trans(Nat, M.NatMap.sum_vals(M.NatMap.del(m, k)), Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)), Nat.add(Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)), 0n), natmap_sum_del(m, k), Equal.sym(Nat, Nat.add(Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)), 0n), Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)), N.add_zero(Nat.sub(M.NatMap.sum_vals(m), M.NatMap.get_or_zero(m, k)))))
    case 1n+vp:
      natmap_sum_set(m, k, 1n+vp)

def natmap_sum_adjust_add(+m: +List<M.NatEntry>, +k: Nat, +d: Nat) -> {M.NatMap.sum_vals(M.DelegIdx.adjust_weight(m, k, d, True{})) == Nat.add(M.NatMap.sum_vals(m), d) : Nat}:
  +cur = M.NatMap.get_or_zero(m, k)
  +p1 = natmap_sum_set_nz(m, k, Nat.add(cur, d))
  +p2 = Equal.sym(Nat, Nat.add(Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), cur), d), Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), Nat.add(cur, d)), N.add_assoc(Nat.sub(M.NatMap.sum_vals(m), cur), cur, d))
  +p3 = Equal.cong(Nat, Nat, r => Nat.add(r, d), Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), cur), M.NatMap.sum_vals(m), sub_add_cancel_le(M.NatMap.sum_vals(m), cur, natmap_get_le_sum(m, k)))
  Equal.trans(Nat, M.NatMap.sum_vals(M.DelegIdx.adjust_weight(m, k, d, True{})), Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), Nat.add(cur, d)), Nat.add(M.NatMap.sum_vals(m), d), p1, Equal.trans(Nat, Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), Nat.add(cur, d)), Nat.add(Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), cur), d), Nat.add(M.NatMap.sum_vals(m), d), p2, p3))

def natmap_sum_adjust_sub(+m: +List<M.NatEntry>, +k: Nat, +d: Nat, le: {Nat.is_le(d, M.NatMap.get_or_zero(m, k)) == True{} : Bool}) -> {M.NatMap.sum_vals(M.DelegIdx.adjust_weight(m, k, d, False{})) == Nat.sub(M.NatMap.sum_vals(m), d) : Nat}:
  +cur = M.NatMap.get_or_zero(m, k)
  +p1 = natmap_sum_set_nz(m, k, Nat.sub(cur, d))
  +p2 = Equal.sym(Nat, Nat.sub(Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), cur), d), Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), Nat.sub(cur, d)), sub_add_assoc_r_le(Nat.sub(M.NatMap.sum_vals(m), cur), cur, d, le))
  +p3 = Equal.cong(Nat, Nat, r => Nat.sub(r, d), Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), cur), M.NatMap.sum_vals(m), sub_add_cancel_le(M.NatMap.sum_vals(m), cur, natmap_get_le_sum(m, k)))
  Equal.trans(Nat, M.NatMap.sum_vals(M.DelegIdx.adjust_weight(m, k, d, False{})), Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), Nat.sub(cur, d)), Nat.sub(M.NatMap.sum_vals(m), d), p1, Equal.trans(Nat, Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), Nat.sub(cur, d)), Nat.sub(Nat.add(Nat.sub(M.NatMap.sum_vals(m), cur), cur), d), Nat.sub(M.NatMap.sum_vals(m), d), p2, p3))

# --- 1b. PillarMap, overlay_znn, scope_znn & canonical full_weights ---

def pm_keys_gt(+m: +List<M.PillarRec>, +lo: Nat) -> Bool:
  match m:
    case Nil{}:
      True{}
    case Con{M.PillarRec{ek, _, _}, t}:
      Bool.and(Nat.is_gt(ek, lo), pm_keys_gt(t, ek))

def pm_sorted(+m: +List<M.PillarRec>) -> Bool:
  match m:
    case Nil{}:
      True{}
    case Con{M.PillarRec{ek, _, _}, t}:
      pm_keys_gt(t, ek)

def pm_keys_gt_mono(+m: +List<M.PillarRec>, +lo1: Nat, +lo2: Nat, lt: {Nat.is_lt(lo1, lo2) == True{} : Bool}, +kg: {pm_keys_gt(m, lo2) == True{} : Bool}) -> {pm_keys_gt(m, lo1) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{ek, _, _}, t}:
      +gt2 = and_true_l(Nat.is_gt(ek, lo2), pm_keys_gt(t, ek), kg)
      +kgt = and_true_r(Nat.is_gt(ek, lo2), pm_keys_gt(t, ek), kg)
      +lt2 = Equal.trans(Bool, Nat.is_lt(lo2, ek), Nat.is_gt(ek, lo2), True{}, Equal.sym(Bool, Nat.is_gt(ek, lo2), Nat.is_lt(lo2, ek), A.cmp_swap_lt_gt(ek, lo2)), gt2)
      +gt1 = Equal.trans(Bool, Nat.is_gt(ek, lo1), Nat.is_lt(lo1, ek), True{}, A.cmp_swap_lt_gt(ek, lo1), cmp_lt_trans(lo1, lo2, ek, lt, lt2))
      and_intro(Nat.is_gt(ek, lo1), pm_keys_gt(t, ek), gt1, kgt)

def pm_keys_gt_to_sorted(+m: +List<M.PillarRec>, +lo: Nat, e: {pm_keys_gt(m, lo) == True{} : Bool}) -> {pm_sorted(m) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{ek, _, _}, t}:
      and_true_r(Nat.is_gt(ek, lo), pm_keys_gt(t, ek), e)

def pm_set_keys_gt_pick(+n: Nat, +prod: Nat, +rev: Nat, +en: Nat, +eprod: Nat, +erev: Nat, +t: +List<M.PillarRec>, +lo: Nat, +c: Cmp, ec: {Nat.cmp(n, en) == c : Cmp}, +gt_n: {Nat.is_gt(n, lo) == True{} : Bool}, +gt_en: {Nat.is_gt(en, lo) == True{} : Bool}, +kgt: {pm_keys_gt(t, en) == True{} : Bool}, ih: {Nat.is_gt(n, en) == True{} : Bool} -> {pm_keys_gt(M.PillarMap.set(t, M.PillarRec{n, prod, rev}), en) == True{} : Bool}) -> {pm_keys_gt(M.PillarMap.set_pick(c, M.PillarRec{n, prod, rev}, M.PillarRec{en, eprod, erev}, t, M.PillarMap.set(t, M.PillarRec{n, prod, rev})), lo) == True{} : Bool}:
  match c:
    case LT{}:
      +en_gt_n = cmp_gt_is_gt(en, n, cmp_lt_flip(n, en, ec))
      and_intro(Nat.is_gt(n, lo), Bool.and(Nat.is_gt(en, n), pm_keys_gt(t, en)), gt_n, and_intro(Nat.is_gt(en, n), pm_keys_gt(t, en), en_gt_n, kgt))
    case EQ{}:
      +n_en = cmp_eq_is_eq(n, en, ec)
      %Equal.sym(Nat, n, en, n_en) : {Bool.and(Nat.is_gt(_, lo), pm_keys_gt(t, _)) == True{} : Bool}
      and_intro(Nat.is_gt(en, lo), pm_keys_gt(t, en), gt_en, kgt)
    case GT{}:
      and_intro(Nat.is_gt(en, lo), pm_keys_gt(M.PillarMap.set(t, M.PillarRec{n, prod, rev}), en), gt_en, ih(cmp_gt_is_gt(n, en, ec)))

def pm_set_keys_gt(+m: +List<M.PillarRec>, +lo: Nat, +n: Nat, +prod: Nat, +rev: Nat, +kg: {pm_keys_gt(m, lo) == True{} : Bool}, +gt_n: {Nat.is_gt(n, lo) == True{} : Bool}) -> {pm_keys_gt(M.PillarMap.set(m, M.PillarRec{n, prod, rev}), lo) == True{} : Bool}:
  match m:
    case Nil{}:
      and_intro(Nat.is_gt(n, lo), True{}, gt_n, {==})
    case Con{M.PillarRec{en, eprod, erev}, t}:
      +gt_en = and_true_l(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      +kgt = and_true_r(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      pm_set_keys_gt_pick(n, prod, rev, en, eprod, erev, t, lo, Nat.cmp(n, en), {==}, gt_n, gt_en, kgt, gt_ne => pm_set_keys_gt(t, en, n, prod, rev, kgt, gt_ne))

def pm_set_sorted_pick(+n: Nat, +prod: Nat, +rev: Nat, +en: Nat, +eprod: Nat, +erev: Nat, +t: +List<M.PillarRec>, +c: Cmp, ec: {Nat.cmp(n, en) == c : Cmp}, +kgt: {pm_keys_gt(t, en) == True{} : Bool}) -> {pm_sorted(M.PillarMap.set_pick(c, M.PillarRec{n, prod, rev}, M.PillarRec{en, eprod, erev}, t, M.PillarMap.set(t, M.PillarRec{n, prod, rev}))) == True{} : Bool}:
  match c:
    case LT{}:
      +en_gt_n = cmp_gt_is_gt(en, n, cmp_lt_flip(n, en, ec))
      and_intro(Nat.is_gt(en, n), pm_keys_gt(t, en), en_gt_n, kgt)
    case EQ{}:
      +n_en = cmp_eq_is_eq(n, en, ec)
      %Equal.sym(Nat, n, en, n_en) : {pm_keys_gt(t, _) == True{} : Bool}
      kgt
    case GT{}:
      pm_set_keys_gt(t, en, n, prod, rev, kgt, cmp_gt_is_gt(n, en, ec))

def pm_set_sorted(+m: +List<M.PillarRec>, +n: Nat, +prod: Nat, +rev: Nat, +s: {pm_sorted(m) == True{} : Bool}) -> {pm_sorted(M.PillarMap.set(m, M.PillarRec{n, prod, rev})) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, erev}, t}:
      pm_set_sorted_pick(n, prod, rev, en, eprod, erev, t, Nat.cmp(n, en), {==}, s)

def pm_del_keys_gt_pick(+n: Nat, +en: Nat, +eprod: Nat, +erev: Nat, +t: +List<M.PillarRec>, +lo: Nat, +c: Cmp, +gt_en: {Nat.is_gt(en, lo) == True{} : Bool}, +kgt: {pm_keys_gt(t, en) == True{} : Bool}, ih: {pm_keys_gt(M.PillarMap.del(t, n), en) == True{} : Bool}) -> {pm_keys_gt(M.PillarMap.del_pick(c, M.PillarRec{en, eprod, erev}, t, M.PillarMap.del(t, n)), lo) == True{} : Bool}:
  match c:
    case LT{}:
      and_intro(Nat.is_gt(en, lo), pm_keys_gt(t, en), gt_en, kgt)
    case EQ{}:
      +lt_lo_en = Equal.trans(Bool, Nat.is_lt(lo, en), Nat.is_gt(en, lo), True{}, Equal.sym(Bool, Nat.is_gt(en, lo), Nat.is_lt(lo, en), A.cmp_swap_lt_gt(en, lo)), gt_en)
      pm_keys_gt_mono(t, lo, en, lt_lo_en, kgt)
    case GT{}:
      and_intro(Nat.is_gt(en, lo), pm_keys_gt(M.PillarMap.del(t, n), en), gt_en, ih)

def pm_del_keys_gt(+m: +List<M.PillarRec>, +lo: Nat, +n: Nat, +kg: {pm_keys_gt(m, lo) == True{} : Bool}) -> {pm_keys_gt(M.PillarMap.del(m, n), lo) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, erev}, t}:
      +gt_en = and_true_l(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      +kgt = and_true_r(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      pm_del_keys_gt_pick(n, en, eprod, erev, t, lo, Nat.cmp(n, en), gt_en, kgt, pm_del_keys_gt(t, en, n, kgt))

def pm_del_sorted_pick(+n: Nat, +en: Nat, +eprod: Nat, +erev: Nat, +t: +List<M.PillarRec>, +c: Cmp, +kgt: {pm_keys_gt(t, en) == True{} : Bool}) -> {pm_sorted(M.PillarMap.del_pick(c, M.PillarRec{en, eprod, erev}, t, M.PillarMap.del(t, n))) == True{} : Bool}:
  match c:
    case LT{}:
      kgt
    case EQ{}:
      pm_keys_gt_to_sorted(t, en, kgt)
    case GT{}:
      pm_del_keys_gt(t, en, n, kgt)

def pm_del_sorted(+m: +List<M.PillarRec>, +n: Nat, +s: {pm_sorted(m) == True{} : Bool}) -> {pm_sorted(M.PillarMap.del(m, n)) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, erev}, t}:
      pm_del_sorted_pick(n, en, eprod, erev, t, Nat.cmp(n, en), s)

def active_entries_keys_gt(+m: +List<M.PillarRec>, +lo: Nat, +kg: {pm_keys_gt(m, lo) == True{} : Bool}) -> {M.NatMap.keys_gt(M.PillarMap.active_entries(m), lo) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, 0n}, t}:
      +gt_en = and_true_l(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      +kgt = and_true_r(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      and_intro(Nat.is_gt(en, lo), M.NatMap.keys_gt(M.PillarMap.active_entries(t), en), gt_en, active_entries_keys_gt(t, en, kgt))
    case Con{M.PillarRec{en, eprod, 1n+_}, t}:
      +gt_en = and_true_l(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      +kgt = and_true_r(Nat.is_gt(en, lo), pm_keys_gt(t, en), kg)
      +lt_lo_en = Equal.trans(Bool, Nat.is_lt(lo, en), Nat.is_gt(en, lo), True{}, Equal.sym(Bool, Nat.is_gt(en, lo), Nat.is_lt(lo, en), A.cmp_swap_lt_gt(en, lo)), gt_en)
      natmap_keys_gt_mono(M.PillarMap.active_entries(t), lo, en, lt_lo_en, active_entries_keys_gt(t, en, kgt))

def active_entries_sorted(+m: +List<M.PillarRec>, +s: {pm_sorted(m) == True{} : Bool}) -> {M.NatMap.sorted(M.PillarMap.active_entries(m)) == True{} : Bool}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, erev}, t}:
      match erev:
        case 0n:
          active_entries_keys_gt(t, en, s)
        case 1n+_:
          active_entries_sorted(t, pm_keys_gt_to_sorted(t, en, s))

def active_entries_set_active_pick(+n: Nat, +prod: Nat, +en: Nat, +eprod: Nat, +erev: Nat, +t: +List<M.PillarRec>, +c: Cmp, +ec: {Nat.cmp(n, en) == c : Cmp}, +kgt: {pm_keys_gt(t, en) == True{} : Bool}, ih: {M.PillarMap.active_entries(M.PillarMap.set(t, M.PillarRec{n, prod, 0n})) == M.NatMap.set(M.PillarMap.active_entries(t), n, prod) : +List<M.NatEntry>}) -> {M.PillarMap.active_entries(M.PillarMap.set_pick(c, M.PillarRec{n, prod, 0n}, M.PillarRec{en, eprod, erev}, t, M.PillarMap.set(t, M.PillarRec{n, prod, 0n}))) == M.NatMap.set(M.PillarMap.active_entries(Con{M.PillarRec{en, eprod, erev}, t}), n, prod) : +List<M.NatEntry>}:
  match erev c:
    case 0n LT{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), LT{}, ec) : {Con{M.NatEntry{n, prod}, Con{M.NatEntry{en, eprod}, M.PillarMap.active_entries(t)}} == M.NatMap.set_pick(_, n, prod, en, eprod, M.PillarMap.active_entries(t), M.NatMap.set(M.PillarMap.active_entries(t), n, prod)) : +List<M.NatEntry>}
      {==}
    case 1n+_ LT{}:
      Equal.sym(+List<M.NatEntry>, M.NatMap.set(M.PillarMap.active_entries(t), n, prod), Con{M.NatEntry{n, prod}, M.PillarMap.active_entries(t)}, natmap_set_keys_gt_prepend(M.PillarMap.active_entries(t), en, n, prod, active_entries_keys_gt(t, en, kgt), lt_to_le(n, en, cmp_lt_is_lt(n, en, ec))))
    case 0n EQ{}:
      +n_en = cmp_eq_is_eq(n, en, ec)
      %Equal.sym(Cmp, Nat.cmp(n, en), EQ{}, ec) : {Con{M.NatEntry{n, prod}, M.PillarMap.active_entries(t)} == M.NatMap.set_pick(_, n, prod, en, eprod, M.PillarMap.active_entries(t), M.NatMap.set(M.PillarMap.active_entries(t), n, prod)) : +List<M.NatEntry>}
      Equal.cong(Nat, +List<M.NatEntry>, x => Con{M.NatEntry{x, prod}, M.PillarMap.active_entries(t)}, n, en, n_en)
    case 1n+_ EQ{}:
      +n_en = cmp_eq_is_eq(n, en, ec)
      Equal.sym(+List<M.NatEntry>, M.NatMap.set(M.PillarMap.active_entries(t), n, prod), Con{M.NatEntry{n, prod}, M.PillarMap.active_entries(t)}, natmap_set_keys_gt_prepend(M.PillarMap.active_entries(t), en, n, prod, active_entries_keys_gt(t, en, kgt), Equal.trans(Bool, Nat.is_le(n, en), Nat.is_le(en, en), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, en), n, en, n_en), le_refl(en))))
    case 0n GT{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), GT{}, ec) : {Con{M.NatEntry{en, eprod}, M.PillarMap.active_entries(M.PillarMap.set(t, M.PillarRec{n, prod, 0n}))} == M.NatMap.set_pick(_, n, prod, en, eprod, M.PillarMap.active_entries(t), M.NatMap.set(M.PillarMap.active_entries(t), n, prod)) : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{en, eprod}, r}, M.PillarMap.active_entries(M.PillarMap.set(t, M.PillarRec{n, prod, 0n})), M.NatMap.set(M.PillarMap.active_entries(t), n, prod), ih)
    case 1n+_ GT{}:
      ih

def active_entries_set_active(+m: +List<M.PillarRec>, +n: Nat, +prod: Nat, +s: {pm_sorted(m) == True{} : Bool}) -> {M.PillarMap.active_entries(M.PillarMap.set(m, M.PillarRec{n, prod, 0n})) == M.NatMap.set(M.PillarMap.active_entries(m), n, prod) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, erev}, t}:
      active_entries_set_active_pick(n, prod, en, eprod, erev, t, Nat.cmp(n, en), {==}, s, active_entries_set_active(t, n, prod, pm_keys_gt_to_sorted(t, en, s)))

def active_entries_set_rev_pick(+n: Nat, +prod: Nat, +rp: Nat, +en: Nat, +eprod: Nat, +erev: Nat, +t: +List<M.PillarRec>, +c: Cmp, +ec: {Nat.cmp(n, en) == c : Cmp}, +kgt: {pm_keys_gt(t, en) == True{} : Bool}, ih: {M.PillarMap.active_entries(M.PillarMap.set(t, M.PillarRec{n, prod, 1n+rp})) == M.NatMap.del(M.PillarMap.active_entries(t), n) : +List<M.NatEntry>}) -> {M.PillarMap.active_entries(M.PillarMap.set_pick(c, M.PillarRec{n, prod, 1n+rp}, M.PillarRec{en, eprod, erev}, t, M.PillarMap.set(t, M.PillarRec{n, prod, 1n+rp}))) == M.NatMap.del(M.PillarMap.active_entries(Con{M.PillarRec{en, eprod, erev}, t}), n) : +List<M.NatEntry>}:
  match erev c:
    case 0n LT{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), LT{}, ec) : {Con{M.NatEntry{en, eprod}, M.PillarMap.active_entries(t)} == M.NatMap.del_pick(_, en, eprod, M.PillarMap.active_entries(t), M.NatMap.del(M.PillarMap.active_entries(t), n)) : +List<M.NatEntry>}
      {==}
    case 1n+_ LT{}:
      Equal.sym(+List<M.NatEntry>, M.NatMap.del(M.PillarMap.active_entries(t), n), M.PillarMap.active_entries(t), natmap_del_keys_gt_id(M.PillarMap.active_entries(t), en, n, active_entries_keys_gt(t, en, kgt), lt_to_le(n, en, cmp_lt_is_lt(n, en, ec))))
    case 0n EQ{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), EQ{}, ec) : {M.PillarMap.active_entries(t) == M.NatMap.del_pick(_, en, eprod, M.PillarMap.active_entries(t), M.NatMap.del(M.PillarMap.active_entries(t), n)) : +List<M.NatEntry>}
      {==}
    case 1n+_ EQ{}:
      +n_en = cmp_eq_is_eq(n, en, ec)
      Equal.sym(+List<M.NatEntry>, M.NatMap.del(M.PillarMap.active_entries(t), n), M.PillarMap.active_entries(t), natmap_del_keys_gt_id(M.PillarMap.active_entries(t), en, n, active_entries_keys_gt(t, en, kgt), Equal.trans(Bool, Nat.is_le(n, en), Nat.is_le(en, en), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, en), n, en, n_en), le_refl(en))))
    case 0n GT{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), GT{}, ec) : {Con{M.NatEntry{en, eprod}, M.PillarMap.active_entries(M.PillarMap.set(t, M.PillarRec{n, prod, 1n+rp}))} == M.NatMap.del_pick(_, en, eprod, M.PillarMap.active_entries(t), M.NatMap.del(M.PillarMap.active_entries(t), n)) : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{en, eprod}, r}, M.PillarMap.active_entries(M.PillarMap.set(t, M.PillarRec{n, prod, 1n+rp})), M.NatMap.del(M.PillarMap.active_entries(t), n), ih)
    case 1n+_ GT{}:
      ih

def active_entries_set_rev(+m: +List<M.PillarRec>, +n: Nat, +prod: Nat, +rp: Nat, +s: {pm_sorted(m) == True{} : Bool}) -> {M.PillarMap.active_entries(M.PillarMap.set(m, M.PillarRec{n, prod, 1n+rp})) == M.NatMap.del(M.PillarMap.active_entries(m), n) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, erev}, t}:
      active_entries_set_rev_pick(n, prod, rp, en, eprod, erev, t, Nat.cmp(n, en), {==}, s, active_entries_set_rev(t, n, prod, rp, pm_keys_gt_to_sorted(t, en, s)))

def active_entries_put(+m: +List<M.PillarRec>, +n: Nat, +prod: Nat, +rev: Nat, +s: {pm_sorted(m) == True{} : Bool}) -> {M.PillarMap.active_entries(M.PillarMap.set(m, M.PillarRec{n, prod, rev})) == Bool.pick(+List<M.NatEntry>, Nat.is_eq(rev, 0n), M.NatMap.set(M.PillarMap.active_entries(m), n, prod), M.NatMap.del(M.PillarMap.active_entries(m), n)) : +List<M.NatEntry>}:
  match rev:
    case 0n:
      active_entries_set_active(m, n, prod, s)
    case 1n+rp:
      active_entries_set_rev(m, n, prod, rp, s)

def active_entries_del_pick(+n: Nat, +en: Nat, +eprod: Nat, +erev: Nat, +t: +List<M.PillarRec>, +c: Cmp, +ec: {Nat.cmp(n, en) == c : Cmp}, +kgt: {pm_keys_gt(t, en) == True{} : Bool}, ih: {M.PillarMap.active_entries(M.PillarMap.del(t, n)) == M.NatMap.del(M.PillarMap.active_entries(t), n) : +List<M.NatEntry>}) -> {M.PillarMap.active_entries(M.PillarMap.del_pick(c, M.PillarRec{en, eprod, erev}, t, M.PillarMap.del(t, n))) == M.NatMap.del(M.PillarMap.active_entries(Con{M.PillarRec{en, eprod, erev}, t}), n) : +List<M.NatEntry>}:
  match erev c:
    case 0n LT{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), LT{}, ec) : {Con{M.NatEntry{en, eprod}, M.PillarMap.active_entries(t)} == M.NatMap.del_pick(_, en, eprod, M.PillarMap.active_entries(t), M.NatMap.del(M.PillarMap.active_entries(t), n)) : +List<M.NatEntry>}
      {==}
    case 1n+_ LT{}:
      Equal.sym(+List<M.NatEntry>, M.NatMap.del(M.PillarMap.active_entries(t), n), M.PillarMap.active_entries(t), natmap_del_keys_gt_id(M.PillarMap.active_entries(t), en, n, active_entries_keys_gt(t, en, kgt), lt_to_le(n, en, cmp_lt_is_lt(n, en, ec))))
    case 0n EQ{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), EQ{}, ec) : {M.PillarMap.active_entries(t) == M.NatMap.del_pick(_, en, eprod, M.PillarMap.active_entries(t), M.NatMap.del(M.PillarMap.active_entries(t), n)) : +List<M.NatEntry>}
      {==}
    case 1n+_ EQ{}:
      +n_en = cmp_eq_is_eq(n, en, ec)
      Equal.sym(+List<M.NatEntry>, M.NatMap.del(M.PillarMap.active_entries(t), n), M.PillarMap.active_entries(t), natmap_del_keys_gt_id(M.PillarMap.active_entries(t), en, n, active_entries_keys_gt(t, en, kgt), Equal.trans(Bool, Nat.is_le(n, en), Nat.is_le(en, en), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, en), n, en, n_en), le_refl(en))))
    case 0n GT{}:
      %Equal.sym(Cmp, Nat.cmp(n, en), GT{}, ec) : {Con{M.NatEntry{en, eprod}, M.PillarMap.active_entries(M.PillarMap.del(t, n))} == M.NatMap.del_pick(_, en, eprod, M.PillarMap.active_entries(t), M.NatMap.del(M.PillarMap.active_entries(t), n)) : +List<M.NatEntry>}
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{en, eprod}, r}, M.PillarMap.active_entries(M.PillarMap.del(t, n)), M.NatMap.del(M.PillarMap.active_entries(t), n), ih)
    case 1n+_ GT{}:
      ih

def active_entries_del(+m: +List<M.PillarRec>, +n: Nat, +s: {pm_sorted(m) == True{} : Bool}) -> {M.PillarMap.active_entries(M.PillarMap.del(m, n)) == M.NatMap.del(M.PillarMap.active_entries(m), n) : +List<M.NatEntry>}:
  match m:
    case Nil{}:
      {==}
    case Con{M.PillarRec{en, eprod, erev}, t}:
      active_entries_del_pick(n, en, eprod, erev, t, Nat.cmp(n, en), {==}, s, active_entries_del(t, n, pm_keys_gt_to_sorted(t, en, s)))

# overlay_znn: exact first-order representation of zs_cur = apply(patch_znn, base_znn)
def overlay_znn(+pz: +List<M.NatEntry>, +base: +List<M.NatEntry>) -> +List<M.NatEntry>:
  match pz:
    case Nil{}:
      base
    case Con{M.NatEntry{k, v}, t}:
      M.NatMap.set(overlay_znn(t, base), k, v)

def overlay_znn_get_pick(+ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +base: +List<M.NatEntry>, +a: Nat, +c: Cmp, +ec: {Nat.cmp(a, ek) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, ek) == True{} : Bool}, ih: {M.NatMap.get_or_zero(overlay_znn(t, base), a) == M.DelegIdx.lookup_bal_pick(M.NatMap.get(t, a), M.NatMap.get_or_zero(base, a)) : Nat}) -> {M.NatMap.get_or_zero(M.NatMap.set(overlay_znn(t, base), ek, ev), a) == M.DelegIdx.lookup_bal_pick(M.NatMap.get_pick(c, ev, M.NatMap.get(t, a)), M.NatMap.get_or_zero(base, a)) : Nat}:
  match c:
    case LT{}:
      +neq = cmp_lt_to_eq_false(a, ek, cmp_lt_is_lt(a, ek, ec))
      +p1 = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(overlay_znn(t, base), ek, ev), a), M.NatMap.get(overlay_znn(t, base), a), natmap_get_set_neq(overlay_znn(t, base), ek, a, ev, neq))
      +t_none = natmap_get_none_of_keys_gt(t, ek, a, kgt, lt_to_le(a, ek, cmp_lt_is_lt(a, ek, ec)))
      +p2 = Equal.cong(Maybe<&2, Nat>, Nat, x => M.DelegIdx.lookup_bal_pick(x, M.NatMap.get_or_zero(base, a)), M.NatMap.get(t, a), None{}, t_none)
      Equal.trans(Nat, M.NatMap.get_or_zero(M.NatMap.set(overlay_znn(t, base), ek, ev), a), M.NatMap.get_or_zero(overlay_znn(t, base), a), M.NatMap.get_or_zero(base, a), p1, Equal.trans(Nat, M.NatMap.get_or_zero(overlay_znn(t, base), a), M.DelegIdx.lookup_bal_pick(M.NatMap.get(t, a), M.NatMap.get_or_zero(base, a)), M.NatMap.get_or_zero(base, a), ih, p2))
    case EQ{}:
      +ae = cmp_eq_is_eq(a, ek, ec)
      %Equal.sym(Nat, a, ek, ae) : {M.NatMap.get_or_zero(M.NatMap.set(overlay_znn(t, base), ek, ev), _) == ev : Nat}
      Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(overlay_znn(t, base), ek, ev), ek), Some{ev}, natmap_get_set_eq(overlay_znn(t, base), ek, ev))
    case GT{}:
      +lt_ea = cmp_gt_is_lt(a, ek, ec)
      +neq = Equal.trans(Bool, Nat.is_eq(a, ek), Nat.is_eq(ek, a), False{}, cmp_eq_sym(a, ek), cmp_lt_to_eq_false(ek, a, lt_ea))
      +p1 = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(overlay_znn(t, base), ek, ev), a), M.NatMap.get(overlay_znn(t, base), a), natmap_get_set_neq(overlay_znn(t, base), ek, a, ev, neq))
      Equal.trans(Nat, M.NatMap.get_or_zero(M.NatMap.set(overlay_znn(t, base), ek, ev), a), M.NatMap.get_or_zero(overlay_znn(t, base), a), M.DelegIdx.lookup_bal_pick(M.NatMap.get(t, a), M.NatMap.get_or_zero(base, a)), p1, ih)

def overlay_znn_get(+pz: +List<M.NatEntry>, +base: +List<M.NatEntry>, +a: Nat, +spz: {M.NatMap.sorted(pz) == True{} : Bool}) -> {M.NatMap.get_or_zero(overlay_znn(pz, base), a) == M.DelegIdx.lookup_bal_pick(M.NatMap.get(pz, a), M.NatMap.get_or_zero(base, a)) : Nat}:
  match pz:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      overlay_znn_get_pick(ek, ev, t, base, a, Nat.cmp(a, ek), {==}, spz, overlay_znn_get(t, base, a, natmap_keys_gt_to_sorted(t, ek, spz)))

def overlay_znn_set_pick(+a: Nat, +bal: Nat, +ek: Nat, +ev: Nat, +t: +List<M.NatEntry>, +base: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(a, ek) == c : Cmp}, ih: {M.NatMap.set(overlay_znn(t, base), a, bal) == overlay_znn(M.NatMap.set(t, a, bal), base) : +List<M.NatEntry>}) -> {M.NatMap.set(M.NatMap.set(overlay_znn(t, base), ek, ev), a, bal) == overlay_znn(M.NatMap.set_pick(c, a, bal, ek, ev, t, M.NatMap.set(t, a, bal)), base) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      +ae = cmp_eq_is_eq(a, ek, ec)
      %Equal.sym(Nat, a, ek, ae) : {M.NatMap.set(M.NatMap.set(overlay_znn(t, base), ek, ev), _, bal) == M.NatMap.set(overlay_znn(t, base), ek, bal) : +List<M.NatEntry>}
      natmap_set_set_same(overlay_znn(t, base), ek, ev, bal)
    case GT{}:
      +neq = cmp_lt_to_eq_false(ek, a, cmp_gt_is_lt(a, ek, ec))
      Equal.trans(+List<M.NatEntry>, M.NatMap.set(M.NatMap.set(overlay_znn(t, base), ek, ev), a, bal), M.NatMap.set(M.NatMap.set(overlay_znn(t, base), a, bal), ek, ev), M.NatMap.set(overlay_znn(M.NatMap.set(t, a, bal), base), ek, ev), natmap_set_comm(overlay_znn(t, base), ek, ev, a, bal, neq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.set(r, ek, ev), M.NatMap.set(overlay_znn(t, base), a, bal), overlay_znn(M.NatMap.set(t, a, bal), base), ih))

def overlay_znn_set(+pz: +List<M.NatEntry>, +base: +List<M.NatEntry>, +a: Nat, +bal: Nat) -> {M.NatMap.set(overlay_znn(pz, base), a, bal) == overlay_znn(M.NatMap.set(pz, a, bal), base) : +List<M.NatEntry>}:
  match pz:
    case Nil{}:
      {==}
    case Con{M.NatEntry{ek, ev}, t}:
      overlay_znn_set_pick(a, bal, ek, ev, t, base, Nat.cmp(a, ek), {==}, overlay_znn_set(t, base, a, bal))

# scope_znn lemmas
def scope_znn_get_pick(+b: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(b, eb) == c : Cmp}, ih: {M.NatMap.get(M.FullState.scope_znn(t, zs), b) == M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(t, b), Some{M.NatMap.get_or_zero(zs, b)}) : Maybe<&2, Nat>}) -> {M.NatMap.get_pick(c, M.NatMap.get_or_zero(zs, eb), M.NatMap.get(M.FullState.scope_znn(t, zs), b)) == M.DelegIdx.opt_bal_for_pillar(M.NatMap.get_pick(c, ep, M.NatMap.get(t, b)), Some{M.NatMap.get_or_zero(zs, b)}) : Maybe<&2, Nat>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      +be = cmp_eq_is_eq(b, eb, ec)
      Equal.cong(Nat, Maybe<&2, Nat>, x => Some{M.NatMap.get_or_zero(zs, x)}, eb, b, Equal.sym(Nat, b, eb, be))
    case GT{}:
      ih

def scope_znn_get(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat) -> {M.NatMap.get(M.FullState.scope_znn(ds, zs), b) == M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}) : Maybe<&2, Nat>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      scope_znn_get_pick(b, eb, ep, t, zs, Nat.cmp(b, eb), {==}, scope_znn_get(t, zs, b))

def opt_bal_id_of_scope_go(+op: Maybe<&2, Nat>, +bal: Nat) -> {M.DelegIdx.opt_bal_for_pillar(op, M.DelegIdx.opt_bal_for_pillar(op, Some{bal})) == M.DelegIdx.opt_bal_for_pillar(op, Some{bal}) : Maybe<&2, Nat>}:
  match op:
    case None{}:
      {==}
    case Some{_}:
      {==}

def scope_znn_opt_bal_id(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat) -> {M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)) == M.NatMap.get(M.FullState.scope_znn(ds, zs), b) : Maybe<&2, Nat>}:
  %Equal.sym(Maybe<&2, Nat>, M.NatMap.get(M.FullState.scope_znn(ds, zs), b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), scope_znn_get(ds, zs, b)) : {M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), _) == _ : Maybe<&2, Nat>}
  opt_bal_id_of_scope_go(M.NatMap.get(ds, b), M.NatMap.get_or_zero(zs, b))

def lookup_bal_after_patch_eq_go(+op: Maybe<&2, Nat>, +bal: Nat) -> {M.DelegIdx.lookup_bal_pick(M.DelegIdx.opt_bal_for_pillar(op, Some{bal}), bal) == bal : Nat}:
  match op:
    case None{}:
      {==}
    case Some{_}:
      {==}

def lookup_bal_eq_zs_go(+ov: Maybe<&2, Nat>, +ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +base: +List<M.NatEntry>, +b: Nat, eov: {M.NatMap.get(M.FullState.scope_znn(ds, zs), b) == M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}) : Maybe<&2, Nat>}, ez: {M.NatMap.get_or_zero(zs, b) == M.DelegIdx.lookup_bal_pick(ov, M.NatMap.get_or_zero(base, b)) : Nat}) -> {M.DelegIdx.lookup_bal_pick(ov, M.DelegIdx.lookup_bal_after_patch(M.FullState.scope_znn(ds, zs), base, b)) == M.NatMap.get_or_zero(zs, b) : Nat}:
  match ov:
    case Some{v}:
      Equal.sym(Nat, M.NatMap.get_or_zero(zs, b), v, ez)
    case None{}:
      %Equal.sym(Maybe<&2, Nat>, M.NatMap.get(M.FullState.scope_znn(ds, zs), b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), eov) : {M.DelegIdx.lookup_bal_pick(_, M.NatMap.get_or_zero(base, b)) == M.NatMap.get_or_zero(zs, b) : Nat}
      %ez : {M.DelegIdx.lookup_bal_pick(M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), _) == M.NatMap.get_or_zero(zs, b) : Nat}
      lookup_bal_after_patch_eq_go(M.NatMap.get(ds, b), M.NatMap.get_or_zero(zs, b))

def lookup_bal_eq_zs(+pz: +List<M.NatEntry>, +ds: +List<M.NatEntry>, +base: +List<M.NatEntry>, +b: Nat, +spz: {M.NatMap.sorted(pz) == True{} : Bool}) -> {M.DelegIdx.lookup_bal(pz, M.FullState.scope_znn(ds, overlay_znn(pz, base)), base, b) == M.NatMap.get_or_zero(overlay_znn(pz, base), b) : Nat}:
  lookup_bal_eq_zs_go(M.NatMap.get(pz, b), ds, overlay_znn(pz, base), base, b, scope_znn_get(ds, overlay_znn(pz, base), b), overlay_znn_get(pz, base, b, spz))

def scope_znn_set_ds_pick(+b: Nat, +p: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(b, eb) == c : Cmp}, ih: {M.FullState.scope_znn(M.NatMap.set(t, b, p), zs) == M.NatMap.set(M.FullState.scope_znn(t, zs), b, M.NatMap.get_or_zero(zs, b)) : +List<M.NatEntry>}) -> {M.FullState.scope_znn(M.NatMap.set_pick(c, b, p, eb, ep, t, M.NatMap.set(t, b, p)), zs) == M.NatMap.set_pick(c, b, M.NatMap.get_or_zero(zs, b), eb, M.NatMap.get_or_zero(zs, eb), M.FullState.scope_znn(t, zs), M.NatMap.set(M.FullState.scope_znn(t, zs), b, M.NatMap.get_or_zero(zs, b))) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      +be = cmp_eq_is_eq(b, eb, ec)
      Equal.cong(Nat, +List<M.NatEntry>, x => Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, x)}, M.FullState.scope_znn(t, zs)}, eb, b, Equal.sym(Nat, b, eb, be))
    case GT{}:
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, r}, M.FullState.scope_znn(M.NatMap.set(t, b, p), zs), M.NatMap.set(M.FullState.scope_znn(t, zs), b, M.NatMap.get_or_zero(zs, b)), ih)

def scope_znn_set_ds(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat, +p: Nat) -> {M.FullState.scope_znn(M.NatMap.set(ds, b, p), zs) == M.NatMap.set(M.FullState.scope_znn(ds, zs), b, M.NatMap.get_or_zero(zs, b)) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      scope_znn_set_ds_pick(b, p, eb, ep, t, zs, Nat.cmp(b, eb), {==}, scope_znn_set_ds(t, zs, b, p))

def scope_znn_del_ds_pick(+b: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, ih: {M.FullState.scope_znn(M.NatMap.del(t, b), zs) == M.NatMap.del(M.FullState.scope_znn(t, zs), b) : +List<M.NatEntry>}) -> {M.FullState.scope_znn(M.NatMap.del_pick(c, eb, ep, t, M.NatMap.del(t, b)), zs) == M.NatMap.del_pick(c, eb, M.NatMap.get_or_zero(zs, eb), M.FullState.scope_znn(t, zs), M.NatMap.del(M.FullState.scope_znn(t, zs), b)) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      {==}
    case GT{}:
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, r}, M.FullState.scope_znn(M.NatMap.del(t, b), zs), M.NatMap.del(M.FullState.scope_znn(t, zs), b), ih)

def scope_znn_del_ds(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat) -> {M.FullState.scope_znn(M.NatMap.del(ds, b), zs) == M.NatMap.del(M.FullState.scope_znn(ds, zs), b) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      scope_znn_del_ds_pick(b, eb, ep, t, zs, Nat.cmp(b, eb), scope_znn_del_ds(t, zs, b))

def scope_znn_keys_gt(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +lo: Nat, +kg: {M.NatMap.keys_gt(ds, lo) == True{} : Bool}) -> {M.NatMap.keys_gt(M.FullState.scope_znn(ds, zs), lo) == True{} : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, _}, t}:
      and_intro(Nat.is_gt(eb, lo), M.NatMap.keys_gt(M.FullState.scope_znn(t, zs), eb), and_true_l(Nat.is_gt(eb, lo), M.NatMap.keys_gt(t, eb), kg), scope_znn_keys_gt(t, zs, eb, and_true_r(Nat.is_gt(eb, lo), M.NatMap.keys_gt(t, eb), kg)))

def scope_znn_sorted(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +s: {M.NatMap.sorted(ds) == True{} : Bool}) -> {M.NatMap.sorted(M.FullState.scope_znn(ds, zs)) == True{} : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, _}, t}:
      scope_znn_keys_gt(t, zs, eb, s)

def scope_znn_set_zs_keys_gt(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +lo: Nat, +a: Nat, +bal: Nat, +kg: {M.NatMap.keys_gt(ds, lo) == True{} : Bool}, +le: {Nat.is_le(a, lo) == True{} : Bool}) -> {M.FullState.scope_znn(ds, M.NatMap.set(zs, a, bal)) == M.FullState.scope_znn(ds, zs) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, _}, t}:
      +gt_eb = and_true_l(Nat.is_gt(eb, lo), M.NatMap.keys_gt(t, eb), kg)
      +kgt = and_true_r(Nat.is_gt(eb, lo), M.NatMap.keys_gt(t, eb), kg)
      +lt_lo_eb = Equal.trans(Bool, Nat.is_lt(lo, eb), Nat.is_gt(eb, lo), True{}, Equal.sym(Bool, Nat.is_gt(eb, lo), Nat.is_lt(lo, eb), A.cmp_swap_lt_gt(eb, lo)), gt_eb)
      +lt_a_eb = le_lt_trans(a, lo, eb, le, lt_lo_eb)
      +neq = Equal.trans(Bool, Nat.is_eq(eb, a), Nat.is_eq(a, eb), False{}, cmp_eq_sym(eb, a), cmp_lt_to_eq_false(a, eb, lt_a_eb))
      +g_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), eb), M.NatMap.get(zs, eb), natmap_get_set_neq(zs, a, eb, bal, neq))
      +ih = scope_znn_set_zs_keys_gt(t, zs, eb, a, bal, kgt, lt_to_le(a, eb, lt_a_eb))
      Equal.trans(+List<M.NatEntry>, Con{M.NatEntry{eb, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.FullState.scope_znn(t, zs)}, Equal.cong(Nat, +List<M.NatEntry>, v => Con{M.NatEntry{eb, v}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(zs, eb), g_eq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, r}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal)), M.FullState.scope_znn(t, zs), ih))

def scope_znn_set_zs_none_pick(+a: Nat, +bal: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(a, eb) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, eb) == True{} : Bool}, enone: {M.NatMap.get_pick(c, ep, M.NatMap.get(t, a)) == None{} : Maybe<&2, Nat>}, ih: {M.NatMap.get(t, a) == None{} : Maybe<&2, Nat>} -> {M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal)) == M.FullState.scope_znn(t, zs) : +List<M.NatEntry>}) -> {M.FullState.scope_znn(Con{M.NatEntry{eb, ep}, t}, M.NatMap.set(zs, a, bal)) == M.FullState.scope_znn(Con{M.NatEntry{eb, ep}, t}, zs) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      +lt_aeb = cmp_lt_is_lt(a, eb, ec)
      +neq = Equal.trans(Bool, Nat.is_eq(eb, a), Nat.is_eq(a, eb), False{}, cmp_eq_sym(eb, a), cmp_lt_to_eq_false(a, eb, lt_aeb))
      +g_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), eb), M.NatMap.get(zs, eb), natmap_get_set_neq(zs, a, eb, bal, neq))
      +t_eq = scope_znn_set_zs_keys_gt(t, zs, eb, a, bal, kgt, lt_to_le(a, eb, lt_aeb))
      Equal.trans(+List<M.NatEntry>, Con{M.NatEntry{eb, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.FullState.scope_znn(t, zs)}, Equal.cong(Nat, +List<M.NatEntry>, v => Con{M.NatEntry{eb, v}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(zs, eb), g_eq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, r}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal)), M.FullState.scope_znn(t, zs), t_eq))
    case EQ{}:
      Empty.absurd({M.FullState.scope_znn(Con{M.NatEntry{eb, ep}, t}, M.NatMap.set(zs, a, bal)) == M.FullState.scope_znn(Con{M.NatEntry{eb, ep}, t}, zs) : +List<M.NatEntry>}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{ep}, None{}, enone)))
    case GT{}:
      +lt_eba = cmp_gt_is_lt(a, eb, ec)
      +neq = cmp_lt_to_eq_false(eb, a, lt_eba)
      +g_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), eb), M.NatMap.get(zs, eb), natmap_get_set_neq(zs, a, eb, bal, neq))
      +t_eq = ih(enone)
      Equal.trans(+List<M.NatEntry>, Con{M.NatEntry{eb, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.FullState.scope_znn(t, zs)}, Equal.cong(Nat, +List<M.NatEntry>, v => Con{M.NatEntry{eb, v}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(zs, eb), g_eq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, r}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal)), M.FullState.scope_znn(t, zs), t_eq))

def scope_znn_set_zs_none(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +a: Nat, +bal: Nat, +s: {M.NatMap.sorted(ds) == True{} : Bool}, enone: {M.NatMap.get(ds, a) == None{} : Maybe<&2, Nat>}) -> {M.FullState.scope_znn(ds, M.NatMap.set(zs, a, bal)) == M.FullState.scope_znn(ds, zs) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      scope_znn_set_zs_none_pick(a, bal, eb, ep, t, zs, Nat.cmp(a, eb), {==}, s, enone, en2 => scope_znn_set_zs_none(t, zs, a, bal, natmap_keys_gt_to_sorted(t, eb, s), en2))

def scope_znn_set_zs_some_pick(+a: Nat, +p: Nat, +bal: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(a, eb) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, eb) == True{} : Bool}, esome: {M.NatMap.get_pick(c, ep, M.NatMap.get(t, a)) == Some{p} : Maybe<&2, Nat>}, ih: {M.NatMap.get(t, a) == Some{p} : Maybe<&2, Nat>} -> {M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal)) == M.NatMap.set(M.FullState.scope_znn(t, zs), a, bal) : +List<M.NatEntry>}) -> {M.FullState.scope_znn(Con{M.NatEntry{eb, ep}, t}, M.NatMap.set(zs, a, bal)) == M.NatMap.set_pick(c, a, bal, eb, M.NatMap.get_or_zero(zs, eb), M.FullState.scope_znn(t, zs), M.NatMap.set(M.FullState.scope_znn(t, zs), a, bal)) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      Empty.absurd({M.FullState.scope_znn(Con{M.NatEntry{eb, ep}, t}, M.NatMap.set(zs, a, bal)) == Con{M.NatEntry{a, bal}, M.FullState.scope_znn(Con{M.NatEntry{eb, ep}, t}, zs)} : +List<M.NatEntry>}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{p}, None{}, Equal.sym(Maybe<&2, Nat>, None{}, Some{p}, esome))))
    case EQ{}:
      +ae = cmp_eq_is_eq(a, eb, ec)
      +g_eq = Equal.trans(Nat, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), a), bal, Equal.cong(Nat, Nat, x => M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), x), eb, a, Equal.sym(Nat, a, eb, ae)), Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), a), Some{bal}, natmap_get_set_eq(zs, a, bal)))
      +t_eq = scope_znn_set_zs_keys_gt(t, zs, eb, a, bal, kgt, Equal.trans(Bool, Nat.is_le(a, eb), Nat.is_le(eb, eb), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, eb), a, eb, ae), le_refl(eb)))
      Equal.trans(+List<M.NatEntry>, Con{M.NatEntry{eb, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, bal}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, bal}, M.FullState.scope_znn(t, zs)}, Equal.cong(Nat, +List<M.NatEntry>, v => Con{M.NatEntry{eb, v}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), bal, g_eq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{eb, bal}, r}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal)), M.FullState.scope_znn(t, zs), t_eq))
    case GT{}:
      +lt_eba = cmp_gt_is_lt(a, eb, ec)
      +neq = cmp_lt_to_eq_false(eb, a, lt_eba)
      +g_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), eb), M.NatMap.get(zs, eb), natmap_get_set_neq(zs, a, eb, bal, neq))
      +t_eq = ih(esome)
      Equal.trans(+List<M.NatEntry>, Con{M.NatEntry{eb, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, M.NatMap.set(M.FullState.scope_znn(t, zs), a, bal)}, Equal.cong(Nat, +List<M.NatEntry>, v => Con{M.NatEntry{eb, v}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal))}, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(zs, eb), g_eq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Con{M.NatEntry{eb, M.NatMap.get_or_zero(zs, eb)}, r}, M.FullState.scope_znn(t, M.NatMap.set(zs, a, bal)), M.NatMap.set(M.FullState.scope_znn(t, zs), a, bal), t_eq))

def scope_znn_set_zs_some(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +a: Nat, +p: Nat, +bal: Nat, +s: {M.NatMap.sorted(ds) == True{} : Bool}, esome: {M.NatMap.get(ds, a) == Some{p} : Maybe<&2, Nat>}) -> {M.FullState.scope_znn(ds, M.NatMap.set(zs, a, bal)) == M.NatMap.set(M.FullState.scope_znn(ds, zs), a, bal) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      Empty.absurd({Nil{} == [M.NatEntry{a, bal}] : +List<M.NatEntry>}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{p}, None{}, Equal.sym(Maybe<&2, Nat>, None{}, Some{p}, esome))))
    case Con{M.NatEntry{eb, ep}, t}:
      scope_znn_set_zs_some_pick(a, p, bal, eb, ep, t, zs, Nat.cmp(a, eb), {==}, s, esome, es2 => scope_znn_set_zs_some(t, zs, a, p, bal, natmap_keys_gt_to_sorted(t, eb, s), es2))

# Canonical full_weights map & adjust_weight algebra
def full_weights(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>) -> +List<M.NatEntry>:
  match ds:
    case Nil{}:
      Nil{}
    case Con{M.NatEntry{b, p}, t}:
      M.DelegIdx.adjust_weight(full_weights(t, zs), p, M.NatMap.get_or_zero(zs, b), True{})

def full_weights_sorted(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>) -> {M.NatMap.sorted(full_weights(ds, zs)) == True{} : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{b, p}, t}:
      natmap_set_nonzero_sorted(full_weights(t, zs), p, Nat.add(M.NatMap.get_or_zero(full_weights(t, zs), p), M.NatMap.get_or_zero(zs, b)), full_weights_sorted(t, zs))

def full_weights_nz(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>) -> {M.NatMap.all_nonzero(full_weights(ds, zs)) == True{} : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{b, p}, t}:
      natmap_set_nonzero_all_nonzero(full_weights(t, zs), p, Nat.add(M.NatMap.get_or_zero(full_weights(t, zs), p), M.NatMap.get_or_zero(zs, b)), full_weights_nz(t, zs))

def adjust_weight_get_eq(+ws: +List<M.NatEntry>, +p: Nat, +d: Nat, +is_add: Bool, +s: {M.NatMap.sorted(ws) == True{} : Bool}) -> {M.NatMap.get_or_zero(M.DelegIdx.adjust_weight(ws, p, d, is_add), p) == Bool.pick(Nat, is_add, Nat.add(M.NatMap.get_or_zero(ws, p), d), Nat.sub(M.NatMap.get_or_zero(ws, p), d)) : Nat}:
  natmap_get_or_zero_set_nz_eq(ws, p, Bool.pick(Nat, is_add, Nat.add(M.NatMap.get_or_zero(ws, p), d), Nat.sub(M.NatMap.get_or_zero(ws, p), d)), s)

def adjust_weight_get_neq(+ws: +List<M.NatEntry>, +p1: Nat, +p2: Nat, +d: Nat, +is_add: Bool, +s: {M.NatMap.sorted(ws) == True{} : Bool}, +neq: {Nat.is_eq(p2, p1) == False{} : Bool}) -> {M.NatMap.get_or_zero(M.DelegIdx.adjust_weight(ws, p1, d, is_add), p2) == M.NatMap.get_or_zero(ws, p2) : Nat}:
  natmap_get_or_zero_set_nz_neq(ws, p1, p2, Bool.pick(Nat, is_add, Nat.add(M.NatMap.get_or_zero(ws, p1), d), Nat.sub(M.NatMap.get_or_zero(ws, p1), d)), s, neq)

def full_weights_get_scan_go(+ep: Nat, +p: Nat, +bal: Nat, +wt: +List<M.NatEntry>, +sw: Nat, +eq: Bool, +eeq: {Nat.is_eq(ep, p) == eq : Bool}, +swt: {M.NatMap.sorted(wt) == True{} : Bool}, ih: {M.NatMap.get_or_zero(wt, p) == sw : Nat}) -> {M.NatMap.get_or_zero(M.DelegIdx.adjust_weight(wt, ep, bal, True{}), p) == Nat.add(Bool.pick(Nat, eq, bal, 0n), sw) : Nat}:
  match eq:
    case True{}:
      +epp = N.is_eq_sound(ep, p, eeq)
      %Equal.sym(Nat, ep, p, epp) : {M.NatMap.get_or_zero(M.DelegIdx.adjust_weight(wt, _, bal, True{}), p) == Nat.add(bal, sw) : Nat}
      +g1 = adjust_weight_get_eq(wt, p, bal, True{}, swt)
      Equal.trans(Nat, M.NatMap.get_or_zero(M.DelegIdx.adjust_weight(wt, p, bal, True{}), p), Nat.add(M.NatMap.get_or_zero(wt, p), bal), Nat.add(bal, sw), g1, Equal.trans(Nat, Nat.add(M.NatMap.get_or_zero(wt, p), bal), Nat.add(bal, M.NatMap.get_or_zero(wt, p)), Nat.add(bal, sw), N.add_comm(M.NatMap.get_or_zero(wt, p), bal), Equal.cong(Nat, Nat, k => Nat.add(bal, k), M.NatMap.get_or_zero(wt, p), sw, ih)))
    case False{}:
      +neq = Equal.trans(Bool, Nat.is_eq(p, ep), Nat.is_eq(ep, p), False{}, cmp_eq_sym(p, ep), eeq)
      Equal.trans(Nat, M.NatMap.get_or_zero(M.DelegIdx.adjust_weight(wt, ep, bal, True{}), p), M.NatMap.get_or_zero(wt, p), sw, adjust_weight_get_neq(wt, ep, p, bal, True{}, swt, neq), ih)

def full_weights_get_eq_scan(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +p: Nat) -> {M.NatMap.get_or_zero(full_weights(ds, zs), p) == M.FullState.scan_weight(ds, zs, p) : Nat}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      full_weights_get_scan_go(ep, p, M.NatMap.get_or_zero(zs, eb), full_weights(t, zs), M.FullState.scan_weight(t, zs, p), Nat.is_eq(ep, p), {==}, full_weights_sorted(t, zs), full_weights_get_eq_scan(t, zs, p))

def adjust_weight_add_sub_cancel(+ws: +List<M.NatEntry>, +p: Nat, +d: Nat, +s: {M.NatMap.sorted(ws) == True{} : Bool}, +nz: {M.NatMap.all_nonzero(ws) == True{} : Bool}) -> {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p, d, True{}), p, d, False{}) == ws : +List<M.NatEntry>}:
  +cur = M.NatMap.get_or_zero(ws, p)
  +ws1 = M.DelegIdx.adjust_weight(ws, p, d, True{})
  +g1 = adjust_weight_get_eq(ws, p, d, True{}, s)
  +sub_eq = Equal.trans(Nat, Nat.sub(M.NatMap.get_or_zero(ws1, p), d), Nat.sub(Nat.add(cur, d), d), cur, Equal.cong(Nat, Nat, k => Nat.sub(k, d), M.NatMap.get_or_zero(ws1, p), Nat.add(cur, d), g1), sub_add_r(cur, d))
  Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(ws1, p, Nat.sub(M.NatMap.get_or_zero(ws1, p), d)), M.NatMap.set_nonzero(ws1, p, cur), ws, Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(ws1, p, k), Nat.sub(M.NatMap.get_or_zero(ws1, p), d), cur, sub_eq), Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(M.NatMap.set_nonzero(ws, p, Nat.add(cur, d)), p, cur), M.NatMap.set_nonzero(ws, p, cur), ws, natmap_set_nz_same(ws, p, Nat.add(cur, d), cur, s), natmap_set_nz_get_id(ws, p, nz)))

def adjust_weight_sub_add_cancel(+ws: +List<M.NatEntry>, +p: Nat, +d: Nat, +s: {M.NatMap.sorted(ws) == True{} : Bool}, +nz: {M.NatMap.all_nonzero(ws) == True{} : Bool}, le: {Nat.is_le(d, M.NatMap.get_or_zero(ws, p)) == True{} : Bool}) -> {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p, d, False{}), p, d, True{}) == ws : +List<M.NatEntry>}:
  +cur = M.NatMap.get_or_zero(ws, p)
  +ws1 = M.DelegIdx.adjust_weight(ws, p, d, False{})
  +g1 = adjust_weight_get_eq(ws, p, d, False{}, s)
  +add_eq = Equal.trans(Nat, Nat.add(M.NatMap.get_or_zero(ws1, p), d), Nat.add(Nat.sub(cur, d), d), cur, Equal.cong(Nat, Nat, k => Nat.add(k, d), M.NatMap.get_or_zero(ws1, p), Nat.sub(cur, d), g1), sub_add_cancel_le(cur, d, le))
  Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(ws1, p, Nat.add(M.NatMap.get_or_zero(ws1, p), d)), M.NatMap.set_nonzero(ws1, p, cur), ws, Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(ws1, p, k), Nat.add(M.NatMap.get_or_zero(ws1, p), d), cur, add_eq), Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(M.NatMap.set_nonzero(ws, p, Nat.sub(cur, d)), p, cur), M.NatMap.set_nonzero(ws, p, cur), ws, natmap_set_nz_same(ws, p, Nat.sub(cur, d), cur, s), natmap_set_nz_get_id(ws, p, nz)))

def adjust_weight_add_comm_go(+ws: +List<M.NatEntry>, +p1: Nat, +d1: Nat, +p2: Nat, +d2: Nat, +eq: Bool, +eeq: {Nat.is_eq(p1, p2) == eq : Bool}, +s: {M.NatMap.sorted(ws) == True{} : Bool}) -> {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p1, d1, True{}), p2, d2, True{}) == M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p2, d2, True{}), p1, d1, True{}) : +List<M.NatEntry>}:
  match eq:
    case True{}:
      +p12 = N.is_eq_sound(p1, p2, eeq)
      %Equal.sym(Nat, p1, p2, p12) : {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, _, d1, True{}), p2, d2, True{}) == M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p2, d2, True{}), _, d1, True{}) : +List<M.NatEntry>}
      +cur = M.NatMap.get_or_zero(ws, p2)
      +w1 = M.DelegIdx.adjust_weight(ws, p2, d1, True{})
      +w2 = M.DelegIdx.adjust_weight(ws, p2, d2, True{})
      +lhs1 = Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(w1, p2, Nat.add(M.NatMap.get_or_zero(w1, p2), d2)), M.NatMap.set_nonzero(w1, p2, Nat.add(Nat.add(cur, d1), d2)), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.add(cur, d1), d2)), Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w1, p2, Nat.add(k, d2)), M.NatMap.get_or_zero(w1, p2), Nat.add(cur, d1), adjust_weight_get_eq(ws, p2, d1, True{}, s)), natmap_set_nz_same(ws, p2, Nat.add(cur, d1), Nat.add(Nat.add(cur, d1), d2), s))
      +rhs1 = Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(w2, p2, Nat.add(M.NatMap.get_or_zero(w2, p2), d1)), M.NatMap.set_nonzero(w2, p2, Nat.add(Nat.add(cur, d2), d1)), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.add(cur, d2), d1)), Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w2, p2, Nat.add(k, d1)), M.NatMap.get_or_zero(w2, p2), Nat.add(cur, d2), adjust_weight_get_eq(ws, p2, d2, True{}, s)), natmap_set_nz_same(ws, p2, Nat.add(cur, d2), Nat.add(Nat.add(cur, d2), d1), s))
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w1, p2, d2, True{}), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.add(cur, d1), d2)), M.DelegIdx.adjust_weight(w2, p2, d1, True{}), lhs1, Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.add(cur, d1), d2)), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.add(cur, d2), d1)), M.DelegIdx.adjust_weight(w2, p2, d1, True{}), Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(ws, p2, k), Nat.add(Nat.add(cur, d1), d2), Nat.add(Nat.add(cur, d2), d1), N.add_swap(cur, d1, d2)), Equal.sym(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w2, p2, d1, True{}), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.add(cur, d2), d1)), rhs1)))
    case False{}:
      +neq21 = Equal.trans(Bool, Nat.is_eq(p2, p1), Nat.is_eq(p1, p2), False{}, cmp_eq_sym(p2, p1), eeq)
      +w1 = M.DelegIdx.adjust_weight(ws, p1, d1, True{})
      +w2 = M.DelegIdx.adjust_weight(ws, p2, d2, True{})
      +g2 = adjust_weight_get_neq(ws, p1, p2, d1, True{}, s, neq21)
      +g1 = adjust_weight_get_neq(ws, p2, p1, d2, True{}, s, eeq)
      +lhs1 = Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w1, p2, Nat.add(k, d2)), M.NatMap.get_or_zero(w1, p2), M.NatMap.get_or_zero(ws, p2), g2)
      +rhs1 = Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w2, p1, Nat.add(k, d1)), M.NatMap.get_or_zero(w2, p1), M.NatMap.get_or_zero(ws, p1), g1)
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w1, p2, d2, True{}), M.NatMap.set_nonzero(w1, p2, Nat.add(M.NatMap.get_or_zero(ws, p2), d2)), M.DelegIdx.adjust_weight(w2, p1, d1, True{}), lhs1, Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(w1, p2, Nat.add(M.NatMap.get_or_zero(ws, p2), d2)), M.NatMap.set_nonzero(w2, p1, Nat.add(M.NatMap.get_or_zero(ws, p1), d1)), M.DelegIdx.adjust_weight(w2, p1, d1, True{}), natmap_set_nz_comm(ws, p1, Nat.add(M.NatMap.get_or_zero(ws, p1), d1), p2, Nat.add(M.NatMap.get_or_zero(ws, p2), d2), s, eeq), Equal.sym(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w2, p1, d1, True{}), M.NatMap.set_nonzero(w2, p1, Nat.add(M.NatMap.get_or_zero(ws, p1), d1)), rhs1)))

def adjust_weight_add_comm(+ws: +List<M.NatEntry>, +p1: Nat, +d1: Nat, +p2: Nat, +d2: Nat, +s: {M.NatMap.sorted(ws) == True{} : Bool}) -> {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p1, d1, True{}), p2, d2, True{}) == M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p2, d2, True{}), p1, d1, True{}) : +List<M.NatEntry>}:
  adjust_weight_add_comm_go(ws, p1, d1, p2, d2, Nat.is_eq(p1, p2), {==}, s)

def adjust_weight_add_sub_comm_go(+ws: +List<M.NatEntry>, +p1: Nat, +d1: Nat, +p2: Nat, +d2: Nat, +eq: Bool, +eeq: {Nat.is_eq(p1, p2) == eq : Bool}, +s: {M.NatMap.sorted(ws) == True{} : Bool}, le2: {Nat.is_le(d2, M.NatMap.get_or_zero(ws, p2)) == True{} : Bool}) -> {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p1, d1, True{}), p2, d2, False{}) == M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p2, d2, False{}), p1, d1, True{}) : +List<M.NatEntry>}:
  match eq:
    case True{}:
      +p12 = N.is_eq_sound(p1, p2, eeq)
      %Equal.sym(Nat, p1, p2, p12) : {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, _, d1, True{}), p2, d2, False{}) == M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p2, d2, False{}), _, d1, True{}) : +List<M.NatEntry>}
      +cur = M.NatMap.get_or_zero(ws, p2)
      +w1 = M.DelegIdx.adjust_weight(ws, p2, d1, True{})
      +w2 = M.DelegIdx.adjust_weight(ws, p2, d2, False{})
      +lhs1 = Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(w1, p2, Nat.sub(M.NatMap.get_or_zero(w1, p2), d2)), M.NatMap.set_nonzero(w1, p2, Nat.sub(Nat.add(cur, d1), d2)), M.NatMap.set_nonzero(ws, p2, Nat.sub(Nat.add(cur, d1), d2)), Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w1, p2, Nat.sub(k, d2)), M.NatMap.get_or_zero(w1, p2), Nat.add(cur, d1), adjust_weight_get_eq(ws, p2, d1, True{}, s)), natmap_set_nz_same(ws, p2, Nat.add(cur, d1), Nat.sub(Nat.add(cur, d1), d2), s))
      +rhs1 = Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(w2, p2, Nat.add(M.NatMap.get_or_zero(w2, p2), d1)), M.NatMap.set_nonzero(w2, p2, Nat.add(Nat.sub(cur, d2), d1)), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.sub(cur, d2), d1)), Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w2, p2, Nat.add(k, d1)), M.NatMap.get_or_zero(w2, p2), Nat.sub(cur, d2), adjust_weight_get_eq(ws, p2, d2, False{}, s)), natmap_set_nz_same(ws, p2, Nat.sub(cur, d2), Nat.add(Nat.sub(cur, d2), d1), s))
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w1, p2, d2, False{}), M.NatMap.set_nonzero(ws, p2, Nat.sub(Nat.add(cur, d1), d2)), M.DelegIdx.adjust_weight(w2, p2, d1, True{}), lhs1, Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(ws, p2, Nat.sub(Nat.add(cur, d1), d2)), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.sub(cur, d2), d1)), M.DelegIdx.adjust_weight(w2, p2, d1, True{}), Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(ws, p2, k), Nat.sub(Nat.add(cur, d1), d2), Nat.add(Nat.sub(cur, d2), d1), sub_add_assoc_le(cur, d1, d2, le2)), Equal.sym(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w2, p2, d1, True{}), M.NatMap.set_nonzero(ws, p2, Nat.add(Nat.sub(cur, d2), d1)), rhs1)))
    case False{}:
      +neq21 = Equal.trans(Bool, Nat.is_eq(p2, p1), Nat.is_eq(p1, p2), False{}, cmp_eq_sym(p2, p1), eeq)
      +w1 = M.DelegIdx.adjust_weight(ws, p1, d1, True{})
      +w2 = M.DelegIdx.adjust_weight(ws, p2, d2, False{})
      +g2 = adjust_weight_get_neq(ws, p1, p2, d1, True{}, s, neq21)
      +g1 = adjust_weight_get_neq(ws, p2, p1, d2, False{}, s, eeq)
      +lhs1 = Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w1, p2, Nat.sub(k, d2)), M.NatMap.get_or_zero(w1, p2), M.NatMap.get_or_zero(ws, p2), g2)
      +rhs1 = Equal.cong(Nat, +List<M.NatEntry>, k => M.NatMap.set_nonzero(w2, p1, Nat.add(k, d1)), M.NatMap.get_or_zero(w2, p1), M.NatMap.get_or_zero(ws, p1), g1)
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w1, p2, d2, False{}), M.NatMap.set_nonzero(w1, p2, Nat.sub(M.NatMap.get_or_zero(ws, p2), d2)), M.DelegIdx.adjust_weight(w2, p1, d1, True{}), lhs1, Equal.trans(+List<M.NatEntry>, M.NatMap.set_nonzero(w1, p2, Nat.sub(M.NatMap.get_or_zero(ws, p2), d2)), M.NatMap.set_nonzero(w2, p1, Nat.add(M.NatMap.get_or_zero(ws, p1), d1)), M.DelegIdx.adjust_weight(w2, p1, d1, True{}), natmap_set_nz_comm(ws, p1, Nat.add(M.NatMap.get_or_zero(ws, p1), d1), p2, Nat.sub(M.NatMap.get_or_zero(ws, p2), d2), s, eeq), Equal.sym(+List<M.NatEntry>, M.DelegIdx.adjust_weight(w2, p1, d1, True{}), M.NatMap.set_nonzero(w2, p1, Nat.add(M.NatMap.get_or_zero(ws, p1), d1)), rhs1)))

def adjust_weight_add_sub_comm(+ws: +List<M.NatEntry>, +p1: Nat, +d1: Nat, +p2: Nat, +d2: Nat, +s: {M.NatMap.sorted(ws) == True{} : Bool}, le2: {Nat.is_le(d2, M.NatMap.get_or_zero(ws, p2)) == True{} : Bool}) -> {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p1, d1, True{}), p2, d2, False{}) == M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(ws, p2, d2, False{}), p1, d1, True{}) : +List<M.NatEntry>}:
  adjust_weight_add_sub_comm_go(ws, p1, d1, p2, d2, Nat.is_eq(p1, p2), {==}, s, le2)

def scan_weight_le_of_get_pick(+b: Nat, +p: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(b, eb) == c : Cmp}, eg: {M.NatMap.get_pick(c, ep, M.NatMap.get(t, b)) == Some{p} : Maybe<&2, Nat>}, ih: {M.NatMap.get(t, b) == Some{p} : Maybe<&2, Nat>} -> {Nat.is_le(M.NatMap.get_or_zero(zs, b), M.FullState.scan_weight(t, zs, p)) == True{} : Bool}) -> {Nat.is_le(M.NatMap.get_or_zero(zs, b), M.FullState.scan_weight(Con{M.NatEntry{eb, ep}, t}, zs, p)) == True{} : Bool}:
  match c:
    case LT{}:
      Empty.absurd({Nat.is_le(M.NatMap.get_or_zero(zs, b), M.FullState.scan_weight(Con{M.NatEntry{eb, ep}, t}, zs, p)) == True{} : Bool}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{p}, None{}, Equal.sym(Maybe<&2, Nat>, None{}, Some{p}, eg))))
    case EQ{}:
      +be = cmp_eq_is_eq(b, eb, ec)
      +epp = maybe_some_inj(ep, p, eg)
      %Equal.sym(Nat, ep, p, epp) : {Nat.is_le(M.NatMap.get_or_zero(zs, b), Nat.add(Bool.pick(Nat, Nat.is_eq(_, p), M.NatMap.get_or_zero(zs, eb), 0n), M.FullState.scan_weight(t, zs, p))) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_eq(p, p), True{}, N.is_eq_same(p)) : {Nat.is_le(M.NatMap.get_or_zero(zs, b), Nat.add(Bool.pick(Nat, _, M.NatMap.get_or_zero(zs, eb), 0n), M.FullState.scan_weight(t, zs, p))) == True{} : Bool}
      %Equal.sym(Nat, b, eb, be) : {Nat.is_le(M.NatMap.get_or_zero(zs, _), Nat.add(M.NatMap.get_or_zero(zs, eb), M.FullState.scan_weight(t, zs, p))) == True{} : Bool}
      le_add_r(M.NatMap.get_or_zero(zs, eb), M.FullState.scan_weight(t, zs, p))
    case GT{}:
      le_trans(M.NatMap.get_or_zero(zs, b), M.FullState.scan_weight(t, zs, p), M.FullState.scan_weight(Con{M.NatEntry{eb, ep}, t}, zs, p), ih(eg), le_add_l(Bool.pick(Nat, Nat.is_eq(ep, p), M.NatMap.get_or_zero(zs, eb), 0n), M.FullState.scan_weight(t, zs, p)))

def scan_weight_le_of_get(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat, +p: Nat, eg: {M.NatMap.get(ds, b) == Some{p} : Maybe<&2, Nat>}) -> {Nat.is_le(M.NatMap.get_or_zero(zs, b), M.FullState.scan_weight(ds, zs, p)) == True{} : Bool}:
  match ds:
    case Nil{}:
      Empty.absurd({Nat.is_le(M.NatMap.get_or_zero(zs, b), 0n) == True{} : Bool}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{p}, None{}, Equal.sym(Maybe<&2, Nat>, None{}, Some{p}, eg))))
    case Con{M.NatEntry{eb, ep}, t}:
      scan_weight_le_of_get_pick(b, p, eb, ep, t, zs, Nat.cmp(b, eb), {==}, eg, eg2 => scan_weight_le_of_get(t, zs, b, p, eg2))

def full_weights_le_of_get(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat, +p: Nat, eg: {M.NatMap.get(ds, b) == Some{p} : Maybe<&2, Nat>}) -> {Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(full_weights(ds, zs), p)) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(full_weights(ds, zs), p)), Nat.is_le(M.NatMap.get_or_zero(zs, b), M.FullState.scan_weight(ds, zs, p)), True{}, Equal.cong(Nat, Bool, k => Nat.is_le(M.NatMap.get_or_zero(zs, b), k), M.NatMap.get_or_zero(full_weights(ds, zs), p), M.FullState.scan_weight(ds, zs, p), full_weights_get_eq_scan(ds, zs, p)), scan_weight_le_of_get(ds, zs, b, p, eg))

def full_weights_del_gt_go(+b: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +op: Maybe<&2, Nat>, +eop: {M.NatMap.get(t, b) == op : Maybe<&2, Nat>}, ih: {M.DelegIdx.sub_old_backer(full_weights(t, zs), op, M.DelegIdx.opt_bal_for_pillar(op, Some{M.NatMap.get_or_zero(zs, b)})) == full_weights(M.NatMap.del(t, b), zs) : +List<M.NatEntry>}) -> {M.DelegIdx.sub_old_backer(M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), op, M.DelegIdx.opt_bal_for_pillar(op, Some{M.NatMap.get_or_zero(zs, b)})) == M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(t, b), zs), ep, M.NatMap.get_or_zero(zs, eb), True{}) : +List<M.NatEntry>}:
  match op:
    case None{}:
      Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, ep, M.NatMap.get_or_zero(zs, eb), True{}), full_weights(t, zs), full_weights(M.NatMap.del(t, b), zs), ih)
    case Some{old_p}:
      +le_b = full_weights_le_of_get(t, zs, b, old_p, eop)
      +comm = adjust_weight_add_sub_comm(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), old_p, M.NatMap.get_or_zero(zs, b), full_weights_sorted(t, zs), le_b)
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), old_p, M.NatMap.get_or_zero(zs, b), False{}), M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(full_weights(t, zs), old_p, M.NatMap.get_or_zero(zs, b), False{}), ep, M.NatMap.get_or_zero(zs, eb), True{}), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(t, b), zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), comm, Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, ep, M.NatMap.get_or_zero(zs, eb), True{}), M.DelegIdx.adjust_weight(full_weights(t, zs), old_p, M.NatMap.get_or_zero(zs, b), False{}), full_weights(M.NatMap.del(t, b), zs), ih))

def full_weights_del_ds_pick(+b: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(b, eb) == c : Cmp}, ih: {M.DelegIdx.sub_old_backer(full_weights(t, zs), M.NatMap.get(t, b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(t, b), Some{M.NatMap.get_or_zero(zs, b)})) == full_weights(M.NatMap.del(t, b), zs) : +List<M.NatEntry>}) -> {M.DelegIdx.sub_old_backer(M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), M.NatMap.get_pick(c, ep, M.NatMap.get(t, b)), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get_pick(c, ep, M.NatMap.get(t, b)), Some{M.NatMap.get_or_zero(zs, b)})) == full_weights(M.NatMap.del_pick(c, eb, ep, t, M.NatMap.del(t, b)), zs) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      +be = cmp_eq_is_eq(b, eb, ec)
      %Equal.sym(Nat, b, eb, be) : {M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), ep, M.NatMap.get_or_zero(zs, _), False{}) == full_weights(t, zs) : +List<M.NatEntry>}
      adjust_weight_add_sub_cancel(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), full_weights_sorted(t, zs), full_weights_nz(t, zs))
    case GT{}:
      full_weights_del_gt_go(b, eb, ep, t, zs, M.NatMap.get(t, b), {==}, ih)

def full_weights_del_ds_opt(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat) -> {M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)})) == full_weights(M.NatMap.del(ds, b), zs) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      full_weights_del_ds_pick(b, eb, ep, t, zs, Nat.cmp(b, eb), {==}, full_weights_del_ds_opt(t, zs, b))

def full_weights_del_ds(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat) -> {M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)) == full_weights(M.NatMap.del(ds, b), zs) : +List<M.NatEntry>}:
  %Equal.sym(Maybe<&2, Nat>, M.NatMap.get(M.FullState.scope_znn(ds, zs), b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), scope_znn_get(ds, zs, b)) : {M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), _) == full_weights(M.NatMap.del(ds, b), zs) : +List<M.NatEntry>}
  full_weights_del_ds_opt(ds, zs, b)

def full_weights_set_ds_del_pick(+b: Nat, +new_p: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(b, eb) == c : Cmp}, ih: {full_weights(M.NatMap.set(t, b, new_p), zs) == M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(t, b), zs), new_p, M.NatMap.get_or_zero(zs, b), True{}) : +List<M.NatEntry>}) -> {full_weights(M.NatMap.set_pick(c, b, new_p, eb, ep, t, M.NatMap.set(t, b, new_p)), zs) == M.DelegIdx.adjust_weight(full_weights(M.NatMap.del_pick(c, eb, ep, t, M.NatMap.del(t, b)), zs), new_p, M.NatMap.get_or_zero(zs, b), True{}) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      {==}
    case EQ{}:
      +be = cmp_eq_is_eq(b, eb, ec)
      Equal.cong(Nat, +List<M.NatEntry>, x => M.DelegIdx.adjust_weight(full_weights(t, zs), new_p, M.NatMap.get_or_zero(zs, x), True{}), eb, b, Equal.sym(Nat, b, eb, be))
    case GT{}:
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(full_weights(M.NatMap.set(t, b, new_p), zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(t, b), zs), new_p, M.NatMap.get_or_zero(zs, b), True{}), ep, M.NatMap.get_or_zero(zs, eb), True{}), M.DelegIdx.adjust_weight(M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(t, b), zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), new_p, M.NatMap.get_or_zero(zs, b), True{}), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, ep, M.NatMap.get_or_zero(zs, eb), True{}), full_weights(M.NatMap.set(t, b, new_p), zs), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(t, b), zs), new_p, M.NatMap.get_or_zero(zs, b), True{}), ih), adjust_weight_add_comm(full_weights(M.NatMap.del(t, b), zs), new_p, M.NatMap.get_or_zero(zs, b), ep, M.NatMap.get_or_zero(zs, eb), full_weights_sorted(M.NatMap.del(t, b), zs)))

def full_weights_set_ds_from_del(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat, +new_p: Nat) -> {full_weights(M.NatMap.set(ds, b, new_p), zs) == M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, b), zs), new_p, M.NatMap.get_or_zero(zs, b), True{}) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      full_weights_set_ds_del_pick(b, new_p, eb, ep, t, zs, Nat.cmp(b, eb), {==}, full_weights_set_ds_from_del(t, zs, b, new_p))

def full_weights_set_ds(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat, +new_p: Nat) -> {M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Some{new_p}, Some{M.NatMap.get_or_zero(zs, b)}) == full_weights(M.NatMap.set(ds, b, new_p), zs) : +List<M.NatEntry>}:
  Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), new_p, M.NatMap.get_or_zero(zs, b), True{}), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, b), zs), new_p, M.NatMap.get_or_zero(zs, b), True{}), full_weights(M.NatMap.set(ds, b, new_p), zs), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, new_p, M.NatMap.get_or_zero(zs, b), True{}), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), full_weights(M.NatMap.del(ds, b), zs), full_weights_del_ds(ds, zs, b)), Equal.sym(+List<M.NatEntry>, full_weights(M.NatMap.set(ds, b, new_p), zs), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, b), zs), new_p, M.NatMap.get_or_zero(zs, b), True{}), full_weights_set_ds_from_del(ds, zs, b, new_p)))

def full_weights_set_zs_keys_gt(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +lo: Nat, +a: Nat, +bal: Nat, +kg: {M.NatMap.keys_gt(ds, lo) == True{} : Bool}, +le: {Nat.is_le(a, lo) == True{} : Bool}) -> {full_weights(ds, M.NatMap.set(zs, a, bal)) == full_weights(ds, zs) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      +gt_eb = and_true_l(Nat.is_gt(eb, lo), M.NatMap.keys_gt(t, eb), kg)
      +kgt = and_true_r(Nat.is_gt(eb, lo), M.NatMap.keys_gt(t, eb), kg)
      +lt_lo_eb = Equal.trans(Bool, Nat.is_lt(lo, eb), Nat.is_gt(eb, lo), True{}, Equal.sym(Bool, Nat.is_gt(eb, lo), Nat.is_lt(lo, eb), A.cmp_swap_lt_gt(eb, lo)), gt_eb)
      +lt_a_eb = le_lt_trans(a, lo, eb, le, lt_lo_eb)
      +neq = Equal.trans(Bool, Nat.is_eq(eb, a), Nat.is_eq(a, eb), False{}, cmp_eq_sym(eb, a), cmp_lt_to_eq_false(a, eb, lt_a_eb))
      +g_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), eb), M.NatMap.get(zs, eb), natmap_get_set_neq(zs, a, eb, bal, neq))
      +ih = full_weights_set_zs_keys_gt(t, zs, eb, a, bal, kgt, lt_to_le(a, eb, lt_a_eb))
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(full_weights(t, M.NatMap.set(zs, a, bal)), ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), full_weights(t, M.NatMap.set(zs, a, bal)), full_weights(t, zs), ih), Equal.cong(Nat, +List<M.NatEntry>, v => M.DelegIdx.adjust_weight(full_weights(t, zs), ep, v, True{}), M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(zs, eb), g_eq))

def full_weights_set_zs_none_pick(+a: Nat, +bal: Nat, +eb: Nat, +ep: Nat, +t: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +c: Cmp, +ec: {Nat.cmp(a, eb) == c : Cmp}, +kgt: {M.NatMap.keys_gt(t, eb) == True{} : Bool}, enone: {M.NatMap.get_pick(c, ep, M.NatMap.get(t, a)) == None{} : Maybe<&2, Nat>}, ih: {M.NatMap.get(t, a) == None{} : Maybe<&2, Nat>} -> {full_weights(t, M.NatMap.set(zs, a, bal)) == full_weights(t, zs) : +List<M.NatEntry>}) -> {full_weights(Con{M.NatEntry{eb, ep}, t}, M.NatMap.set(zs, a, bal)) == full_weights(Con{M.NatEntry{eb, ep}, t}, zs) : +List<M.NatEntry>}:
  match c:
    case LT{}:
      +lt_aeb = cmp_lt_is_lt(a, eb, ec)
      +neq = Equal.trans(Bool, Nat.is_eq(eb, a), Nat.is_eq(a, eb), False{}, cmp_eq_sym(eb, a), cmp_lt_to_eq_false(a, eb, lt_aeb))
      +g_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), eb), M.NatMap.get(zs, eb), natmap_get_set_neq(zs, a, eb, bal, neq))
      +t_eq = full_weights_set_zs_keys_gt(t, zs, eb, a, bal, kgt, lt_to_le(a, eb, lt_aeb))
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(full_weights(t, M.NatMap.set(zs, a, bal)), ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), full_weights(t, M.NatMap.set(zs, a, bal)), full_weights(t, zs), t_eq), Equal.cong(Nat, +List<M.NatEntry>, v => M.DelegIdx.adjust_weight(full_weights(t, zs), ep, v, True{}), M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(zs, eb), g_eq))
    case EQ{}:
      Empty.absurd({full_weights(Con{M.NatEntry{eb, ep}, t}, M.NatMap.set(zs, a, bal)) == full_weights(Con{M.NatEntry{eb, ep}, t}, zs) : +List<M.NatEntry>}, N.false_is_not_true(Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), Some{ep}, None{}, enone)))
    case GT{}:
      +lt_eba = cmp_gt_is_lt(a, eb, ec)
      +neq = cmp_lt_to_eq_false(eb, a, lt_eba)
      +g_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), eb), M.NatMap.get(zs, eb), natmap_get_set_neq(zs, a, eb, bal, neq))
      +t_eq = ih(enone)
      Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(full_weights(t, M.NatMap.set(zs, a, bal)), ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), M.DelegIdx.adjust_weight(full_weights(t, zs), ep, M.NatMap.get_or_zero(zs, eb), True{}), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, ep, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), True{}), full_weights(t, M.NatMap.set(zs, a, bal)), full_weights(t, zs), t_eq), Equal.cong(Nat, +List<M.NatEntry>, v => M.DelegIdx.adjust_weight(full_weights(t, zs), ep, v, True{}), M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), eb), M.NatMap.get_or_zero(zs, eb), g_eq))

def full_weights_set_zs_none(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +a: Nat, +bal: Nat, +s: {M.NatMap.sorted(ds) == True{} : Bool}, enone: {M.NatMap.get(ds, a) == None{} : Maybe<&2, Nat>}) -> {full_weights(ds, M.NatMap.set(zs, a, bal)) == full_weights(ds, zs) : +List<M.NatEntry>}:
  match ds:
    case Nil{}:
      {==}
    case Con{M.NatEntry{eb, ep}, t}:
      full_weights_set_zs_none_pick(a, bal, eb, ep, t, zs, Nat.cmp(a, eb), {==}, s, enone, en2 => full_weights_set_zs_none(t, zs, a, bal, natmap_keys_gt_to_sorted(t, eb, s), en2))

def full_weights_set_zs_some(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +a: Nat, +p: Nat, +bal: Nat, +s: {M.NatMap.sorted(ds) == True{} : Bool}, +esome: {M.NatMap.get(ds, a) == Some{p} : Maybe<&2, Nat>}) -> {M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), a)), Some{p}, Some{bal}) == full_weights(ds, M.NatMap.set(zs, a, bal)) : +List<M.NatEntry>}:
  +sub_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), a)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, a), M.NatMap.get(M.FullState.scope_znn(ds, zs), a)), full_weights(M.NatMap.del(ds, a), zs), Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.sub_old_backer(full_weights(ds, zs), x, M.NatMap.get(M.FullState.scope_znn(ds, zs), a)), Some{p}, M.NatMap.get(ds, a), Equal.sym(Maybe<&2, Nat>, M.NatMap.get(ds, a), Some{p}, esome)), full_weights_del_ds(ds, zs, a))
  +del_none = full_weights_set_zs_none(M.NatMap.del(ds, a), zs, a, bal, natmap_del_sorted(ds, a, s), natmap_get_del_eq(ds, a, s))
  +ds_same = Equal.trans(+List<M.NatEntry>, M.NatMap.set(ds, a, p), M.NatMap.set_opt(ds, a, M.NatMap.get(ds, a)), ds, Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.NatMap.set_opt(ds, a, x), Some{p}, M.NatMap.get(ds, a), Equal.sym(Maybe<&2, Nat>, M.NatMap.get(ds, a), Some{p}, esome)), natmap_set_opt_get_id(ds, a))
  +bal_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, a, bal), a), Some{bal}, natmap_get_set_eq(zs, a, bal))
  +rhs_step = Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), zs), p, bal, True{}), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), p, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), a), True{}), full_weights(ds, M.NatMap.set(zs, a, bal)), Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), zs), p, bal, True{}), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), p, bal, True{}), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), p, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), a), True{}), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, p, bal, True{}), full_weights(M.NatMap.del(ds, a), zs), full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), Equal.sym(+List<M.NatEntry>, full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), full_weights(M.NatMap.del(ds, a), zs), del_none)), Equal.cong(Nat, +List<M.NatEntry>, v => M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), p, v, True{}), bal, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), a), Equal.sym(Nat, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), a), bal, bal_eq))), Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), p, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), a), True{}), full_weights(M.NatMap.set(ds, a, p), M.NatMap.set(zs, a, bal)), full_weights(ds, M.NatMap.set(zs, a, bal)), Equal.sym(+List<M.NatEntry>, full_weights(M.NatMap.set(ds, a, p), M.NatMap.set(zs, a, bal)), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), M.NatMap.set(zs, a, bal)), p, M.NatMap.get_or_zero(M.NatMap.set(zs, a, bal), a), True{}), full_weights_set_ds_from_del(ds, M.NatMap.set(zs, a, bal), a, p)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, m => full_weights(m, M.NatMap.set(zs, a, bal)), M.NatMap.set(ds, a, p), ds, ds_same)))
  Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), a)), p, bal, True{}), M.DelegIdx.adjust_weight(full_weights(M.NatMap.del(ds, a), zs), p, bal, True{}), full_weights(ds, M.NatMap.set(zs, a, bal)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.adjust_weight(r, p, bal, True{}), M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), a)), full_weights(M.NatMap.del(ds, a), zs), sub_eq), rhs_step)

# --- 1c. set_backer Left-Inverse, SyncedData, MomSynced & Laws 1-8 ---

def fs_ps(+fs: M.FullState) -> +List<M.PillarRec>:
  match fs:
    case M.FullState{ps, _, _}:
      ps

def fs_ds(+fs: M.FullState) -> +List<M.NatEntry>:
  match fs:
    case M.FullState{_, ds, _}:
      ds

def fs_zs(+fs: M.FullState) -> +List<M.NatEntry>:
  match fs:
    case M.FullState{_, _, zs}:
      zs

def deleg_undo_of(+idx: M.DelegIdx) -> +List<M.UndoFrame>:
  match idx:
    case M.DelegIdx{_, _, _, _, _, u}:
      u

def mom_idx(+st: M.MomStep) -> M.DelegIdx:
  match st:
    case M.MomStep{idx, _, _}:
      idx

def mom_pz(+st: M.MomStep) -> +List<M.NatEntry>:
  match st:
    case M.MomStep{_, pz, _}:
      pz

def mom_ops(+st: M.MomStep) -> +List<M.UndoOp>:
  match st:
    case M.MomStep{_, _, ops}:
      ops

def mk_deleg_idx(+fh: Nat, +ap: +List<M.NatEntry>, +bp: +List<M.NatEntry>, +sz: +List<M.NatEntry>, +ws: +List<M.NatEntry>, +undo: +List<M.UndoFrame>) -> M.DelegIdx:
  M.DelegIdx{fh, ap, bp, sz, ws, undo}

def mk_mom_step(+idx: M.DelegIdx, +pz: +List<M.NatEntry>, +ops: +List<M.UndoOp>) -> M.MomStep:
  M.MomStep{idx, pz, ops}

def deleg_mk_same(+idx: M.DelegIdx) -> {M.DelegIdx{M.DelegIdx.fh_of(idx), M.DelegIdx.ap_of(idx), M.DelegIdx.bp_of(idx), M.DelegIdx.sz_of(idx), M.DelegIdx.ws_of(idx), deleg_undo_of(idx)} == idx : M.DelegIdx}:
  match idx:
    case M.DelegIdx{_, _, _, _, _, _}:
      {==}

def sub_add_new_cancel(+ws: +List<M.NatEntry>, +next_p: Maybe<&2, Nat>, +next_b: Maybe<&2, Nat>, +s: {M.NatMap.sorted(ws) == True{} : Bool}, +nz: {M.NatMap.all_nonzero(ws) == True{} : Bool}) -> {M.DelegIdx.sub_old_backer(M.DelegIdx.add_new_backer(ws, next_p, next_b), next_p, M.DelegIdx.opt_bal_for_pillar(next_p, next_b)) == ws : +List<M.NatEntry>}:
  match next_p:
    case None{}:
      {==}
    case Some{new_p}:
      adjust_weight_add_sub_cancel(ws, new_p, M.NatMap.get_or_zero.go(next_b), s, nz)

def add_sub_old_cancel_go(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat, +op: Maybe<&2, Nat>, +eop: {M.NatMap.get(ds, b) == op : Maybe<&2, Nat>}) -> {M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), op, M.DelegIdx.opt_bal_for_pillar(op, Some{M.NatMap.get_or_zero(zs, b)})), op, M.DelegIdx.opt_bal_for_pillar(op, Some{M.NatMap.get_or_zero(zs, b)})) == full_weights(ds, zs) : +List<M.NatEntry>}:
  match op:
    case None{}:
      {==}
    case Some{old_p}:
      +le_b = full_weights_le_of_get(ds, zs, b, old_p, eop)
      adjust_weight_sub_add_cancel(full_weights(ds, zs), old_p, M.NatMap.get_or_zero(zs, b), full_weights_sorted(ds, zs), full_weights_nz(ds, zs), le_b)

def add_sub_old_cancel(+ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +b: Nat) -> {M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)) == full_weights(ds, zs) : +List<M.NatEntry>}:
  %Equal.sym(Maybe<&2, Nat>, M.NatMap.get(M.FullState.scope_znn(ds, zs), b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), scope_znn_get(ds, zs, b)) : {M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), _), M.NatMap.get(ds, b), _) == full_weights(ds, zs) : +List<M.NatEntry>}
  add_sub_old_cancel_go(ds, zs, b, M.NatMap.get(ds, b), {==})

def sub_old_backer_sorted(+ws: +List<M.NatEntry>, +op: Maybe<&2, Nat>, +ob: Maybe<&2, Nat>, +s: {M.NatMap.sorted(ws) == True{} : Bool}) -> {M.NatMap.sorted(M.DelegIdx.sub_old_backer(ws, op, ob)) == True{} : Bool}:
  match op:
    case None{}:
      s
    case Some{old_p}:
      natmap_set_nonzero_sorted(ws, old_p, Nat.sub(M.NatMap.get_or_zero(ws, old_p), M.NatMap.get_or_zero.go(ob)), s)

def sub_old_backer_nz(+ws: +List<M.NatEntry>, +op: Maybe<&2, Nat>, +ob: Maybe<&2, Nat>, +nz: {M.NatMap.all_nonzero(ws) == True{} : Bool}) -> {M.NatMap.all_nonzero(M.DelegIdx.sub_old_backer(ws, op, ob)) == True{} : Bool}:
  match op:
    case None{}:
      nz
    case Some{old_p}:
      natmap_set_nonzero_all_nonzero(ws, old_p, Nat.sub(M.NatMap.get_or_zero(ws, old_p), M.NatMap.get_or_zero.go(ob)), nz)

def natmap_get_set_opt_eq(+m: +List<M.NatEntry>, +k: Nat, +ov: Maybe<&2, Nat>, +s: {M.NatMap.sorted(m) == True{} : Bool}) -> {M.NatMap.get(M.NatMap.set_opt(m, k, ov), k) == ov : Maybe<&2, Nat>}:
  match ov:
    case None{}:
      natmap_get_del_eq(m, k, s)
    case Some{v}:
      natmap_get_set_eq(m, k, v)

def set_backer_undo_core(+fh: Nat, +ap: +List<M.NatEntry>, +ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +undo: +List<M.UndoFrame>, +b: Nat, +next_p: Maybe<&2, Nat>, +next_b: Maybe<&2, Nat>, +ds_s: {M.NatMap.sorted(ds) == True{} : Bool}) -> {M.DelegIdx.set_backer(M.DelegIdx.set_backer(M.DelegIdx{fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo}, b, next_p, next_b), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)) == M.DelegIdx{fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo} : M.DelegIdx}:
  +sz = M.FullState.scope_znn(ds, zs)
  +ws = full_weights(ds, zs)
  +prev_p = M.NatMap.get(ds, b)
  +prev_b = M.NatMap.get(sz, b)
  +ws1 = M.DelegIdx.sub_old_backer(ws, prev_p, prev_b)
  +ws2 = M.DelegIdx.add_new_backer(ws1, next_p, next_b)
  +bp2 = M.NatMap.set_opt(ds, b, next_p)
  +nb_opt = M.DelegIdx.opt_bal_for_pillar(next_p, next_b)
  +sz2 = M.NatMap.set_opt(sz, b, nb_opt)
  +g_bp2 = natmap_get_set_opt_eq(ds, b, next_p, ds_s)
  +g_sz2 = natmap_get_set_opt_eq(sz, b, nb_opt, scope_znn_sorted(ds, zs, ds_s))
  +w_cancel1 = Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), M.DelegIdx.sub_old_backer(ws2, next_p, nb_opt), ws1, Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), M.DelegIdx.sub_old_backer(ws2, next_p, M.NatMap.get(sz2, b)), M.DelegIdx.sub_old_backer(ws2, next_p, nb_opt), Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.sub_old_backer(ws2, x, M.NatMap.get(sz2, b)), M.NatMap.get(bp2, b), next_p, g_bp2), Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.sub_old_backer(ws2, next_p, x), M.NatMap.get(sz2, b), nb_opt, g_sz2)), sub_add_new_cancel(ws1, next_p, next_b, sub_old_backer_sorted(ws, prev_p, prev_b, full_weights_sorted(ds, zs)), sub_old_backer_nz(ws, prev_p, prev_b, full_weights_nz(ds, zs))))
  +w_final = Equal.trans(+List<M.NatEntry>, M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), M.DelegIdx.add_new_backer(ws1, prev_p, prev_b), ws, Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.add_new_backer(r, prev_p, prev_b), M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), ws1, w_cancel1), add_sub_old_cancel(ds, zs, b))
  +bp_final = Equal.trans(+List<M.NatEntry>, M.NatMap.set_opt(bp2, b, prev_p), M.NatMap.set_opt(ds, b, prev_p), ds, natmap_set_opt_same(ds, b, next_p, prev_p, ds_s), natmap_set_opt_get_id(ds, b))
  +sz_final = Equal.trans(+List<M.NatEntry>, M.NatMap.set_opt(sz2, b, M.DelegIdx.opt_bal_for_pillar(prev_p, prev_b)), M.NatMap.set_opt(sz2, b, prev_b), sz, Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.NatMap.set_opt(sz2, b, x), M.DelegIdx.opt_bal_for_pillar(prev_p, prev_b), prev_b, scope_znn_opt_bal_id(ds, zs, b)), Equal.trans(+List<M.NatEntry>, M.NatMap.set_opt(sz2, b, prev_b), M.NatMap.set_opt(sz, b, prev_b), sz, natmap_set_opt_same(sz, b, nb_opt, prev_b, scope_znn_sorted(ds, zs, ds_s)), natmap_set_opt_get_id(sz, b)))
  +c1 = Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx{fh, ap, r, M.NatMap.set_opt(sz2, b, M.DelegIdx.opt_bal_for_pillar(prev_p, prev_b)), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), undo}, M.NatMap.set_opt(bp2, b, prev_p), ds, bp_final)
  +c2 = Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx{fh, ap, ds, r, M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), undo}, M.NatMap.set_opt(sz2, b, M.DelegIdx.opt_bal_for_pillar(prev_p, prev_b)), sz, sz_final)
  +c3 = Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx{fh, ap, ds, sz, r, undo}, M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), ws, w_final)
  Equal.trans(M.DelegIdx, M.DelegIdx{fh, ap, M.NatMap.set_opt(bp2, b, prev_p), M.NatMap.set_opt(sz2, b, M.DelegIdx.opt_bal_for_pillar(prev_p, prev_b)), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), undo}, M.DelegIdx{fh, ap, ds, M.NatMap.set_opt(sz2, b, M.DelegIdx.opt_bal_for_pillar(prev_p, prev_b)), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), undo}, M.DelegIdx{fh, ap, ds, sz, ws, undo}, c1, Equal.trans(M.DelegIdx, M.DelegIdx{fh, ap, ds, M.NatMap.set_opt(sz2, b, M.DelegIdx.opt_bal_for_pillar(prev_p, prev_b)), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), undo}, M.DelegIdx{fh, ap, ds, sz, M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws2, M.NatMap.get(bp2, b), M.NatMap.get(sz2, b)), prev_p, prev_b), undo}, M.DelegIdx{fh, ap, ds, sz, ws, undo}, c2, c3))

type SyncedData<+idx: M.DelegIdx, +fs: M.FullState> is Data:
  SyncedData{
    ps_s: {pm_sorted(fs_ps(fs)) == True{} : Bool},
    ds_s: {M.NatMap.sorted(fs_ds(fs)) == True{} : Bool},
    zs_s: {M.NatMap.sorted(fs_zs(fs)) == True{} : Bool},
    ap_eq: {M.DelegIdx.ap_of(idx) == M.PillarMap.active_entries(fs_ps(fs)) : +List<M.NatEntry>},
    bp_eq: {M.DelegIdx.bp_of(idx) == fs_ds(fs) : +List<M.NatEntry>},
    sz_eq: {M.DelegIdx.sz_of(idx) == M.FullState.scope_znn(fs_ds(fs), fs_zs(fs)) : +List<M.NatEntry>},
    ws_eq: {M.DelegIdx.ws_of(idx) == full_weights(fs_ds(fs), fs_zs(fs)) : +List<M.NatEntry>}
  }

type MomSynced<+st: M.MomStep, +fs: M.FullState, +base_znn: +List<M.NatEntry>, +idx_start: M.DelegIdx> is Data:
  MomSynced{
    sd: SyncedData<mom_idx(st), fs>,
    pz_s: {M.NatMap.sorted(mom_pz(st)) == True{} : Bool},
    zs_ov: {fs_zs(fs) == overlay_znn(mom_pz(st), base_znn) : +List<M.NatEntry>},
    fh_eq: {M.DelegIdx.fh_of(mom_idx(st)) == M.DelegIdx.fh_of(idx_start) : Nat},
    undo_eq: {M.DelegIdx.apply_undo_ops(mom_ops(st), mom_idx(st)) == idx_start : M.DelegIdx}
  }

def set_opt_ap_undo_put(+ap: +List<M.NatEntry>, +n: Nat, +prod: Nat, +rev: Nat, +s: {M.NatMap.sorted(ap) == True{} : Bool}) -> {M.NatMap.set_opt(Bool.pick(+List<M.NatEntry>, Nat.is_eq(rev, 0n), M.NatMap.set(ap, n, prod), M.NatMap.del(ap, n)), n, M.NatMap.get(ap, n)) == ap : +List<M.NatEntry>}:
  match rev:
    case 0n:
      Equal.trans(+List<M.NatEntry>, M.NatMap.set_opt(M.NatMap.set(ap, n, prod), n, M.NatMap.get(ap, n)), M.NatMap.set_opt(ap, n, M.NatMap.get(ap, n)), ap, natmap_set_opt_same(ap, n, Some{prod}, M.NatMap.get(ap, n), s), natmap_set_opt_get_id(ap, n))
    case 1n+_:
      Equal.trans(+List<M.NatEntry>, M.NatMap.set_opt(M.NatMap.del(ap, n), n, M.NatMap.get(ap, n)), M.NatMap.set_opt(ap, n, M.NatMap.get(ap, n)), ap, natmap_set_opt_same(ap, n, None{}, M.NatMap.get(ap, n), s), natmap_set_opt_get_id(ap, n))

def idx_from_synced_eq(+fh: Nat, +ap: +List<M.NatEntry>, +bp: +List<M.NatEntry>, +sz: +List<M.NatEntry>, +ws: +List<M.NatEntry>, +undo: +List<M.UndoFrame>, +ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, bp_eq: {bp == ds : +List<M.NatEntry>}, sz_eq: {sz == M.FullState.scope_znn(ds, zs) : +List<M.NatEntry>}, ws_eq: {ws == full_weights(ds, zs) : +List<M.NatEntry>}) -> {M.DelegIdx{fh, ap, bp, sz, ws, undo} == M.DelegIdx{fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo} : M.DelegIdx}:
  +c1 = Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx{fh, ap, r, sz, ws, undo}, bp, ds, bp_eq)
  +c2 = Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx{fh, ap, ds, r, ws, undo}, sz, M.FullState.scope_znn(ds, zs), sz_eq)
  +c3 = Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx{fh, ap, ds, M.FullState.scope_znn(ds, zs), r, undo}, ws, full_weights(ds, zs), ws_eq)
  Equal.trans(M.DelegIdx, M.DelegIdx{fh, ap, bp, sz, ws, undo}, M.DelegIdx{fh, ap, ds, sz, ws, undo}, M.DelegIdx{fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo}, c1, Equal.trans(M.DelegIdx, M.DelegIdx{fh, ap, ds, sz, ws, undo}, M.DelegIdx{fh, ap, ds, M.FullState.scope_znn(ds, zs), ws, undo}, M.DelegIdx{fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo}, c2, c3))

def apply_znn_set_synced(+fh: Nat, +ap: +List<M.NatEntry>, +bp: +List<M.NatEntry>, +sz: +List<M.NatEntry>, +ws: +List<M.NatEntry>, +undo: +List<M.UndoFrame>, +pz: +List<M.NatEntry>, +ops: +List<M.UndoOp>, +ps: +List<M.PillarRec>, +ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>, +base: +List<M.NatEntry>, +idx_start: M.DelegIdx, +addr: Nat, +bal: Nat, +bpe: Maybe<&2, Nat>, +ebpe: {M.NatMap.get(bp, addr) == bpe : Maybe<&2, Nat>}, +ps_s: {pm_sorted(ps) == True{} : Bool}, +ds_s: {M.NatMap.sorted(ds) == True{} : Bool}, +zs_s: {M.NatMap.sorted(zs) == True{} : Bool}, +ap_eq: {ap == M.PillarMap.active_entries(ps) : +List<M.NatEntry>}, +bp_eq: {bp == ds : +List<M.NatEntry>}, +sz_eq: {sz == M.FullState.scope_znn(ds, zs) : +List<M.NatEntry>}, +ws_eq: {ws == full_weights(ds, zs) : +List<M.NatEntry>}, +pz_s: {M.NatMap.sorted(pz) == True{} : Bool}, +zs_ov: {zs == overlay_znn(pz, base) : +List<M.NatEntry>}, +fh_eq: {fh == M.DelegIdx.fh_of(idx_start) : Nat}, +undo_eq: {M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, ap, bp, sz, ws, undo}) == idx_start : M.DelegIdx}) -> MomSynced<M.DelegIdx.apply_znn_set_go(bpe, M.DelegIdx{fh, ap, bp, sz, ws, undo}, M.NatMap.set(pz, addr, bal), ops, addr, bal), M.FullState{ps, ds, M.NatMap.set(zs, addr, bal)}, base, idx_start>:
  match bpe:
    case None{}:
      +pz1 = M.NatMap.set(pz, addr, bal)
      +zs1 = M.NatMap.set(zs, addr, bal)
      +zs1_s = natmap_set_sorted(zs, addr, bal, zs_s)
      +pz1_s = natmap_set_sorted(pz, addr, bal, pz_s)
      +zs1_ov = Equal.trans(+List<M.NatEntry>, zs1, M.NatMap.set(overlay_znn(pz, base), addr, bal), overlay_znn(pz1, base), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.set(r, addr, bal), zs, overlay_znn(pz, base), zs_ov), overlay_znn_set(pz, base, addr, bal))
      +ds_get = Equal.trans(Maybe<&2, Nat>, M.NatMap.get(ds, addr), M.NatMap.get(bp, addr), None{}, Equal.cong(+List<M.NatEntry>, Maybe<&2, Nat>, r => M.NatMap.get(r, addr), ds, bp, Equal.sym(+List<M.NatEntry>, bp, ds, bp_eq)), ebpe)
      +sz1_eq = Equal.trans(+List<M.NatEntry>, sz, M.FullState.scope_znn(ds, zs), M.FullState.scope_znn(ds, zs1), sz_eq, Equal.sym(+List<M.NatEntry>, M.FullState.scope_znn(ds, zs1), M.FullState.scope_znn(ds, zs), scope_znn_set_zs_none(ds, zs, addr, bal, ds_s, ds_get)))
      +ws1_eq = Equal.trans(+List<M.NatEntry>, ws, full_weights(ds, zs), full_weights(ds, zs1), ws_eq, Equal.sym(+List<M.NatEntry>, full_weights(ds, zs1), full_weights(ds, zs), full_weights_set_zs_none(ds, zs, addr, bal, ds_s, ds_get)))
      MomSynced{SyncedData{ps_s, ds_s, zs1_s, ap_eq, bp_eq, sz1_eq, ws1_eq}, pz1_s, zs1_ov, fh_eq, undo_eq}
    case Some{p}:
      +pz1 = M.NatMap.set(pz, addr, bal)
      +zs1 = M.NatMap.set(zs, addr, bal)
      +zs1_s = natmap_set_sorted(zs, addr, bal, zs_s)
      +pz1_s = natmap_set_sorted(pz, addr, bal, pz_s)
      +zs1_ov = Equal.trans(+List<M.NatEntry>, zs1, M.NatMap.set(overlay_znn(pz, base), addr, bal), overlay_znn(pz1, base), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.set(r, addr, bal), zs, overlay_znn(pz, base), zs_ov), overlay_znn_set(pz, base, addr, bal))
      +ds_get = Equal.trans(Maybe<&2, Nat>, M.NatMap.get(ds, addr), M.NatMap.get(bp, addr), Some{p}, Equal.cong(+List<M.NatEntry>, Maybe<&2, Nat>, r => M.NatMap.get(r, addr), ds, bp, Equal.sym(+List<M.NatEntry>, bp, ds, bp_eq)), ebpe)
      +idx0 = mk_deleg_idx(fh, ap, bp, sz, ws, undo)
      +idx_canon = mk_deleg_idx(fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo)
      +idx_eq = idx_from_synced_eq(fh, ap, bp, sz, ws, undo, ds, zs, bp_eq, sz_eq, ws_eq)
      +bp1_eq = Equal.trans(+List<M.NatEntry>, M.NatMap.set(bp, addr, p), M.NatMap.set(ds, addr, p), ds, Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.set(r, addr, p), bp, ds, bp_eq), Equal.trans(+List<M.NatEntry>, M.NatMap.set(ds, addr, p), M.NatMap.set_opt(ds, addr, M.NatMap.get(ds, addr)), ds, Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.NatMap.set_opt(ds, addr, x), Some{p}, M.NatMap.get(ds, addr), Equal.sym(Maybe<&2, Nat>, M.NatMap.get(ds, addr), Some{p}, ds_get)), natmap_set_opt_get_id(ds, addr)))
      +sz1_eq = Equal.trans(+List<M.NatEntry>, M.NatMap.set(sz, addr, bal), M.NatMap.set(M.FullState.scope_znn(ds, zs), addr, bal), M.FullState.scope_znn(ds, zs1), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.set(r, addr, bal), sz, M.FullState.scope_znn(ds, zs), sz_eq), Equal.sym(+List<M.NatEntry>, M.FullState.scope_znn(ds, zs1), M.NatMap.set(M.FullState.scope_znn(ds, zs), addr, bal), scope_znn_set_zs_some(ds, zs, addr, p, bal, ds_s, ds_get)))
      +ws_sub_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, addr), M.NatMap.get(sz, addr)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, addr), M.NatMap.get(sz, addr)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(bp, addr), M.NatMap.get(sz, addr)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(r, M.NatMap.get(bp, addr), M.NatMap.get(sz, addr)), ws, full_weights(ds, zs), ws_eq), Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(bp, addr), M.NatMap.get(sz, addr)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(sz, addr)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.sub_old_backer(full_weights(ds, zs), x, M.NatMap.get(sz, addr)), M.NatMap.get(bp, addr), Some{p}, ebpe), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(r, addr)), sz, M.FullState.scope_znn(ds, zs), sz_eq))), {==})
      +ws1_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, addr), M.NatMap.get(sz, addr)), Some{p}, Some{bal}), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), Some{p}, Some{bal}), full_weights(ds, zs1), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.add_new_backer(r, Some{p}, Some{bal}), M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, addr), M.NatMap.get(sz, addr)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), Some{p}, M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), ws_sub_eq), full_weights_set_zs_some(ds, zs, addr, p, bal, ds_s, ds_get))
      +idx1 = M.DelegIdx.set_backer(idx0, addr, Some{p}, Some{bal})
      +undo_step_canon = set_backer_undo_core(fh, ap, ds, zs, undo, addr, Some{p}, Some{bal}, ds_s)
      +undo_step = Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(idx1, addr, Some{p}, M.NatMap.get(sz, addr)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, M.NatMap.get(ds, addr), M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), idx0, Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(idx1, addr, Some{p}, M.NatMap.get(sz, addr)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, Some{p}, M.NatMap.get(sz, addr)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, M.NatMap.get(ds, addr), M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), Equal.cong(M.DelegIdx, M.DelegIdx, ix => M.DelegIdx.set_backer(M.DelegIdx.set_backer(ix, addr, Some{p}, Some{bal}), addr, Some{p}, M.NatMap.get(sz, addr)), idx0, idx_canon, idx_eq), Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, Some{p}, M.NatMap.get(sz, addr)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, M.NatMap.get(ds, addr), M.NatMap.get(sz, addr)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, M.NatMap.get(ds, addr), M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), Equal.cong(Maybe<&2, Nat>, M.DelegIdx, x => M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, x, M.NatMap.get(sz, addr)), Some{p}, M.NatMap.get(ds, addr), Equal.sym(Maybe<&2, Nat>, M.NatMap.get(ds, addr), Some{p}, ds_get)), Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, M.NatMap.get(ds, addr), M.NatMap.get(r, addr)), sz, M.FullState.scope_znn(ds, zs), sz_eq))), Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, addr, Some{p}, Some{bal}), addr, M.NatMap.get(ds, addr), M.NatMap.get(M.FullState.scope_znn(ds, zs), addr)), idx_canon, idx0, undo_step_canon, Equal.sym(M.DelegIdx, idx0, idx_canon, idx_eq)))
      +undo1 = Equal.trans(M.DelegIdx, M.DelegIdx.apply_undo_ops(ops, M.DelegIdx.set_backer(idx1, addr, Some{p}, M.NatMap.get(sz, addr))), M.DelegIdx.apply_undo_ops(ops, idx0), idx_start, Equal.cong(M.DelegIdx, M.DelegIdx, ix => M.DelegIdx.apply_undo_ops(ops, ix), M.DelegIdx.set_backer(idx1, addr, Some{p}, M.NatMap.get(sz, addr)), idx0, undo_step), undo_eq)
      MomSynced{SyncedData{ps_s, ds_s, zs1_s, ap_eq, bp1_eq, sz1_eq, ws1_eq}, pz1_s, zs1_ov, fh_eq, undo1}

def apply_delta_mom_synced(+st: M.MomStep, +fs: M.FullState, +base: +List<M.NatEntry>, +idx_start: M.DelegIdx, +d: M.MomDelta, +ms: MomSynced<st, fs, base, idx_start>) -> MomSynced<M.DelegIdx.apply_delta_mom(st, base, d), M.FullState.apply_delta(fs, d), base, idx_start>:
  match st fs d ms:
    case M.MomStep{M.DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} M.FullState{ps, ds, zs} M.DPillarPut{n, prod, rev} MomSynced{SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}, pz_s, zs_ov, fh_eq, undo_eq}:
      +ap_s = Equal.trans(Bool, M.NatMap.sorted(ap), M.NatMap.sorted(M.PillarMap.active_entries(ps)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.sorted(r), ap, M.PillarMap.active_entries(ps), ap_eq), active_entries_sorted(ps, ps_s))
      +next_ap = Bool.pick(+List<M.NatEntry>, Nat.is_eq(rev, 0n), M.NatMap.set(ap, n, prod), M.NatMap.del(ap, n))
      +ap1_eq = Equal.trans(+List<M.NatEntry>, next_ap, Bool.pick(+List<M.NatEntry>, Nat.is_eq(rev, 0n), M.NatMap.set(M.PillarMap.active_entries(ps), n, prod), M.NatMap.del(M.PillarMap.active_entries(ps), n)), M.PillarMap.active_entries(M.PillarMap.set(ps, M.PillarRec{n, prod, rev})), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => Bool.pick(+List<M.NatEntry>, Nat.is_eq(rev, 0n), M.NatMap.set(r, n, prod), M.NatMap.del(r, n)), ap, M.PillarMap.active_entries(ps), ap_eq), Equal.sym(+List<M.NatEntry>, M.PillarMap.active_entries(M.PillarMap.set(ps, M.PillarRec{n, prod, rev})), Bool.pick(+List<M.NatEntry>, Nat.is_eq(rev, 0n), M.NatMap.set(M.PillarMap.active_entries(ps), n, prod), M.NatMap.del(M.PillarMap.active_entries(ps), n)), active_entries_put(ps, n, prod, rev, ps_s)))
      +ap_back = set_opt_ap_undo_put(ap, n, prod, rev, ap_s)
      +undo1 = Equal.trans(M.DelegIdx, M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, M.NatMap.set_opt(next_ap, n, M.NatMap.get(ap, n)), bp, sz, ws, undo}), M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, ap, bp, sz, ws, undo}), idx_start, Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, r, bp, sz, ws, undo}), M.NatMap.set_opt(next_ap, n, M.NatMap.get(ap, n)), ap, ap_back), undo_eq)
      MomSynced{SyncedData{pm_set_sorted(ps, n, prod, rev, ps_s), ds_s, zs_s, ap1_eq, bp_eq, sz_eq, ws_eq}, pz_s, zs_ov, fh_eq, undo1}
    case M.MomStep{M.DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} M.FullState{ps, ds, zs} M.DPillarDel{n} MomSynced{SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}, pz_s, zs_ov, fh_eq, undo_eq}:
      +ap_s = Equal.trans(Bool, M.NatMap.sorted(ap), M.NatMap.sorted(M.PillarMap.active_entries(ps)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.sorted(r), ap, M.PillarMap.active_entries(ps), ap_eq), active_entries_sorted(ps, ps_s))
      +ap1_eq = Equal.trans(+List<M.NatEntry>, M.NatMap.del(ap, n), M.NatMap.del(M.PillarMap.active_entries(ps), n), M.PillarMap.active_entries(M.PillarMap.del(ps, n)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.del(r, n), ap, M.PillarMap.active_entries(ps), ap_eq), Equal.sym(+List<M.NatEntry>, M.PillarMap.active_entries(M.PillarMap.del(ps, n)), M.NatMap.del(M.PillarMap.active_entries(ps), n), active_entries_del(ps, n, ps_s)))
      +ap_back = Equal.trans(+List<M.NatEntry>, M.NatMap.set_opt(M.NatMap.del(ap, n), n, M.NatMap.get(ap, n)), M.NatMap.set_opt(ap, n, M.NatMap.get(ap, n)), ap, natmap_set_opt_same(ap, n, None{}, M.NatMap.get(ap, n), ap_s), natmap_set_opt_get_id(ap, n))
      +undo1 = Equal.trans(M.DelegIdx, M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, M.NatMap.set_opt(M.NatMap.del(ap, n), n, M.NatMap.get(ap, n)), bp, sz, ws, undo}), M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, ap, bp, sz, ws, undo}), idx_start, Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, r, bp, sz, ws, undo}), M.NatMap.set_opt(M.NatMap.del(ap, n), n, M.NatMap.get(ap, n)), ap, ap_back), undo_eq)
      MomSynced{SyncedData{pm_del_sorted(ps, n, ps_s), ds_s, zs_s, ap1_eq, bp_eq, sz_eq, ws_eq}, pz_s, zs_ov, fh_eq, undo1}
    case M.MomStep{M.DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} M.FullState{ps, ds, zs} M.DDelegPut{b, p} MomSynced{SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}, pz_s, zs_ov, fh_eq, undo_eq}:
      +idx0 = mk_deleg_idx(fh, ap, bp, sz, ws, undo)
      +idx_canon = mk_deleg_idx(fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo)
      +idx_eq = idx_from_synced_eq(fh, ap, bp, sz, ws, undo, ds, zs, bp_eq, sz_eq, ws_eq)
      +bal = M.DelegIdx.lookup_bal(pz, sz, base, b)
      +bal_eq = Equal.trans(Nat, bal, M.DelegIdx.lookup_bal(pz, M.FullState.scope_znn(ds, overlay_znn(pz, base)), base, b), M.NatMap.get_or_zero(zs, b), Equal.trans(Nat, bal, M.DelegIdx.lookup_bal(pz, M.FullState.scope_znn(ds, zs), base, b), M.DelegIdx.lookup_bal(pz, M.FullState.scope_znn(ds, overlay_znn(pz, base)), base, b), Equal.cong(+List<M.NatEntry>, Nat, r => M.DelegIdx.lookup_bal(pz, r, base, b), sz, M.FullState.scope_znn(ds, zs), sz_eq), Equal.cong(+List<M.NatEntry>, Nat, r => M.DelegIdx.lookup_bal(pz, M.FullState.scope_znn(ds, r), base, b), zs, overlay_znn(pz, base), zs_ov)), Equal.trans(Nat, M.DelegIdx.lookup_bal(pz, M.FullState.scope_znn(ds, overlay_znn(pz, base)), base, b), M.NatMap.get_or_zero(overlay_znn(pz, base), b), M.NatMap.get_or_zero(zs, b), lookup_bal_eq_zs(pz, ds, base, b, pz_s), Equal.cong(+List<M.NatEntry>, Nat, r => M.NatMap.get_or_zero(r, b), overlay_znn(pz, base), zs, Equal.sym(+List<M.NatEntry>, zs, overlay_znn(pz, base), zs_ov))))
      +bp1_eq = Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.set(r, b, p), bp, ds, bp_eq)
      +sz1_eq = Equal.trans(+List<M.NatEntry>, M.NatMap.set(sz, b, bal), M.NatMap.set(M.FullState.scope_znn(ds, zs), b, M.NatMap.get_or_zero(zs, b)), M.FullState.scope_znn(M.NatMap.set(ds, b, p), zs), Equal.trans(+List<M.NatEntry>, M.NatMap.set(sz, b, bal), M.NatMap.set(M.FullState.scope_znn(ds, zs), b, bal), M.NatMap.set(M.FullState.scope_znn(ds, zs), b, M.NatMap.get_or_zero(zs, b)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.set(r, b, bal), sz, M.FullState.scope_znn(ds, zs), sz_eq), Equal.cong(Nat, +List<M.NatEntry>, v => M.NatMap.set(M.FullState.scope_znn(ds, zs), b, v), bal, M.NatMap.get_or_zero(zs, b), bal_eq)), Equal.sym(+List<M.NatEntry>, M.FullState.scope_znn(M.NatMap.set(ds, b, p), zs), M.NatMap.set(M.FullState.scope_znn(ds, zs), b, M.NatMap.get_or_zero(zs, b)), scope_znn_set_ds(ds, zs, b, p)))
      +ws_sub_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(r, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), ws, full_weights(ds, zs), ws_eq), Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(r, b), M.NatMap.get(sz, b)), bp, ds, bp_eq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(r, b)), sz, M.FullState.scope_znn(ds, zs), sz_eq))), {==})
      +ws1_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), Some{p}, Some{bal}), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Some{p}, Some{M.NatMap.get_or_zero(zs, b)}), full_weights(M.NatMap.set(ds, b, p), zs), Equal.trans(+List<M.NatEntry>, M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), Some{p}, Some{bal}), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Some{p}, Some{bal}), M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Some{p}, Some{M.NatMap.get_or_zero(zs, b)}), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.add_new_backer(r, Some{p}, Some{bal}), M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), ws_sub_eq), Equal.cong(Nat, +List<M.NatEntry>, v => M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Some{p}, Some{v}), bal, M.NatMap.get_or_zero(zs, b), bal_eq)), full_weights_set_ds(ds, zs, b, p))
      +idx1 = M.DelegIdx.set_backer(idx0, b, Some{p}, Some{bal})
      +undo_step_canon = set_backer_undo_core(fh, ap, ds, zs, undo, b, Some{p}, Some{bal}, ds_s)
      +undo_step = Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), idx0, Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(M.DelegIdx, M.DelegIdx, ix => M.DelegIdx.set_backer(M.DelegIdx.set_backer(ix, b, Some{p}, Some{bal}), b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), idx0, idx_canon, idx_eq), Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(ds, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(r, b), M.NatMap.get(sz, b)), bp, ds, bp_eq), Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(ds, b), M.NatMap.get(r, b)), sz, M.FullState.scope_znn(ds, zs), sz_eq))), Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, Some{p}, Some{bal}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), idx_canon, idx0, undo_step_canon, Equal.sym(M.DelegIdx, idx0, idx_canon, idx_eq)))
      +undo1 = Equal.trans(M.DelegIdx, M.DelegIdx.apply_undo_ops(ops, M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b))), M.DelegIdx.apply_undo_ops(ops, idx0), idx_start, Equal.cong(M.DelegIdx, M.DelegIdx, ix => M.DelegIdx.apply_undo_ops(ops, ix), M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), idx0, undo_step), undo_eq)
      MomSynced{SyncedData{ps_s, natmap_set_sorted(ds, b, p, ds_s), zs_s, ap_eq, bp1_eq, sz1_eq, ws1_eq}, pz_s, zs_ov, fh_eq, undo1}
    case M.MomStep{M.DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} M.FullState{ps, ds, zs} M.DDelegDel{b} MomSynced{SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}, pz_s, zs_ov, fh_eq, undo_eq}:
      +idx0 = mk_deleg_idx(fh, ap, bp, sz, ws, undo)
      +idx_canon = mk_deleg_idx(fh, ap, ds, M.FullState.scope_znn(ds, zs), full_weights(ds, zs), undo)
      +idx_eq = idx_from_synced_eq(fh, ap, bp, sz, ws, undo, ds, zs, bp_eq, sz_eq, ws_eq)
      +bp1_eq = Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.del(r, b), bp, ds, bp_eq)
      +sz1_eq = Equal.trans(+List<M.NatEntry>, M.NatMap.del(sz, b), M.NatMap.del(M.FullState.scope_znn(ds, zs), b), M.FullState.scope_znn(M.NatMap.del(ds, b), zs), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.NatMap.del(r, b), sz, M.FullState.scope_znn(ds, zs), sz_eq), Equal.sym(+List<M.NatEntry>, M.FullState.scope_znn(M.NatMap.del(ds, b), zs), M.NatMap.del(M.FullState.scope_znn(ds, zs), b), scope_znn_del_ds(ds, zs, b)))
      +ws1_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), full_weights(M.NatMap.del(ds, b), zs), Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(r, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), ws, full_weights(ds, zs), ws_eq), Equal.trans(+List<M.NatEntry>, M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(sz, b)), M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(r, b), M.NatMap.get(sz, b)), bp, ds, bp_eq), Equal.cong(+List<M.NatEntry>, +List<M.NatEntry>, r => M.DelegIdx.sub_old_backer(full_weights(ds, zs), M.NatMap.get(ds, b), M.NatMap.get(r, b)), sz, M.FullState.scope_znn(ds, zs), sz_eq))), full_weights_del_ds(ds, zs, b))
      +idx1 = M.DelegIdx.set_backer(idx0, b, None{}, None{})
      +undo_step_canon = set_backer_undo_core(fh, ap, ds, zs, undo, b, None{}, None{}, ds_s)
      +undo_step = Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), idx0, Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(M.DelegIdx, M.DelegIdx, ix => M.DelegIdx.set_backer(M.DelegIdx.set_backer(ix, b, None{}, None{}), b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), idx0, idx_canon, idx_eq), Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(ds, b), M.NatMap.get(sz, b)), M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(r, b), M.NatMap.get(sz, b)), bp, ds, bp_eq), Equal.cong(+List<M.NatEntry>, M.DelegIdx, r => M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(ds, b), M.NatMap.get(r, b)), sz, M.FullState.scope_znn(ds, zs), sz_eq))), Equal.trans(M.DelegIdx, M.DelegIdx.set_backer(M.DelegIdx.set_backer(idx_canon, b, None{}, None{}), b, M.NatMap.get(ds, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b)), idx_canon, idx0, undo_step_canon, Equal.sym(M.DelegIdx, idx0, idx_canon, idx_eq)))
      +undo1 = Equal.trans(M.DelegIdx, M.DelegIdx.apply_undo_ops(ops, M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b))), M.DelegIdx.apply_undo_ops(ops, idx0), idx_start, Equal.cong(M.DelegIdx, M.DelegIdx, ix => M.DelegIdx.apply_undo_ops(ops, ix), M.DelegIdx.set_backer(idx1, b, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), idx0, undo_step), undo_eq)
      MomSynced{SyncedData{ps_s, natmap_del_sorted(ds, b, ds_s), zs_s, ap_eq, bp1_eq, sz1_eq, ws1_eq}, pz_s, zs_ov, fh_eq, undo1}
    case M.MomStep{M.DelegIdx{fh, ap, bp, sz, ws, undo}, pz, ops} M.FullState{ps, ds, zs} M.DZnnSet{addr, bal} MomSynced{SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}, pz_s, zs_ov, fh_eq, undo_eq}:
      apply_znn_set_synced(fh, ap, bp, sz, ws, undo, pz, ops, ps, ds, zs, base, idx_start, addr, bal, M.NatMap.get(bp, addr), {==}, ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq, pz_s, zs_ov, fh_eq, undo_eq)

def apply_deltas_mom_synced(+deltas: +List<M.MomDelta>, +st: M.MomStep, +fs: M.FullState, +base: +List<M.NatEntry>, +idx_start: M.DelegIdx, ms: MomSynced<st, fs, base, idx_start>) -> MomSynced<M.DelegIdx.apply_deltas_mom(deltas, st, base), M.FullState.apply_deltas(deltas, fs), base, idx_start>:
  match deltas:
    case Nil{}:
      ms
    case Con{d, t}:
      apply_deltas_mom_synced(t, M.DelegIdx.apply_delta_mom(st, base, d), M.FullState.apply_delta(fs, d), base, idx_start, apply_delta_mom_synced(st, fs, base, idx_start, d, ms))

type MomRes<+idx1: M.DelegIdx, +fs1: M.FullState, +idx0: M.DelegIdx> is Data:
  MomRes{
    sd: SyncedData<idx1, fs1>,
    unwind_eq: {M.DelegIdx.unwind_one(idx1) == idx0 : M.DelegIdx}
  }

def finish_mom_res(+prev_h: Nat, +h: Nat, +st: M.MomStep, +fs1: M.FullState, +base: +List<M.NatEntry>, +idx0: M.DelegIdx, ms: MomSynced<st, fs1, base, idx0>, ph_eq: {prev_h == M.DelegIdx.fh_of(idx0) : Nat}) -> MomRes<M.DelegIdx.finish_mom(prev_h, h, st), fs1, idx0>:
  match st ms:
    case M.MomStep{M.DelegIdx{fh, ap, bp, sz, ws, undo}, _, ops} MomSynced{SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}, _, _, fh_eq, undo_eq}:
      +ph_fh = Equal.trans(Nat, prev_h, M.DelegIdx.fh_of(idx0), fh, ph_eq, Equal.sym(Nat, fh, M.DelegIdx.fh_of(idx0), fh_eq))
      +u_eq = Equal.trans(M.DelegIdx, M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{prev_h, ap, bp, sz, ws, undo}), M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{fh, ap, bp, sz, ws, undo}), idx0, Equal.cong(Nat, M.DelegIdx, k => M.DelegIdx.apply_undo_ops(ops, M.DelegIdx{k, ap, bp, sz, ws, undo}), prev_h, fh, ph_fh), undo_eq)
      MomRes{SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}, u_eq}

def fs_zs_eq_znn_of(+fs: M.FullState) -> {fs_zs(fs) == M.FullState.znn_of(fs) : +List<M.NatEntry>}:
  match fs:
    case M.FullState{_, _, _}:
      {==}

def apply_mom_res(+idx0: M.DelegIdx, +fs0: M.FullState, +h: Nat, +deltas: +List<M.MomDelta>, sd: SyncedData<idx0, fs0>) -> MomRes<M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), h, deltas), M.FullState.apply_deltas(deltas, fs0), idx0>:
  +base = M.FullState.znn_of(fs0)
  +st0 = mk_mom_step(idx0, Nil{}, Nil{})
  +ms1 = apply_deltas_mom_synced(deltas, st0, fs0, base, idx0, MomSynced{sd, {==}, fs_zs_eq_znn_of(fs0), {==}, {==}})
  finish_mom_res(M.DelegIdx.fh_of(idx0), h, M.DelegIdx.apply_deltas_mom(deltas, st0, base), M.FullState.apply_deltas(deltas, fs0), base, idx0, ms1, {==})

def MomRes.sd_of(+idx1: M.DelegIdx, +fs1: M.FullState, +idx0: M.DelegIdx, r: MomRes<idx1, fs1, idx0>) -> SyncedData<idx1, fs1>:
  match r:
    case MomRes{sd, _}:
      sd

def MomRes.unwind_of(+idx1: M.DelegIdx, +fs1: M.FullState, +idx0: M.DelegIdx, r: MomRes<idx1, fs1, idx0>) -> {M.DelegIdx.unwind_one(idx1) == idx0 : M.DelegIdx}:
  match r:
    case MomRes{_, u}:
      u

def apply_moms_synced_from(+moms: +List<M.MomBatch>, +idx: M.DelegIdx, +fs: M.FullState, sd: SyncedData<idx, fs>) -> SyncedData<M.DelegIdx.apply_moms(moms, idx, fs), M.FullState.apply_moms(moms, fs)>:
  match moms:
    case Nil{}:
      sd
    case Con{M.MomBatch{h, ds}, rest}:
      +idx1 = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, ds)
      +fs1 = M.FullState.apply_deltas(ds, fs)
      +sd1 = MomRes.sd_of(idx1, fs1, idx, apply_mom_res(idx, fs, h, ds, sd))
      apply_moms_synced_from(rest, idx1, fs1, sd1)

def apply_moms_synced(+moms: +List<M.MomBatch>) -> SyncedData<Laws.idx_after(moms), Laws.fs_after(moms)>:
  apply_moms_synced_from(moms, M.DelegIdx.empty(), M.FullState.empty(), SyncedData{{==}, {==}, {==}, {==}, {==}, {==}, {==}})

def unwind_n_succ_r(+n: Nat, +idx: M.DelegIdx) -> {M.DelegIdx.unwind_n(1n+n, idx) == M.DelegIdx.unwind_one(M.DelegIdx.unwind_n(n, idx)) : M.DelegIdx}:
  match n:
    case 0n:
      {==}
    case 1n+np:
      unwind_n_succ_r(np, M.DelegIdx.unwind_one(idx))

def unwind_moms_exact(+extra: +List<M.MomBatch>, +idx: M.DelegIdx, +fs: M.FullState, sd: SyncedData<idx, fs>) -> {M.DelegIdx.unwind_n(M.MomList.len(extra), M.DelegIdx.apply_moms(extra, idx, fs)) == idx : M.DelegIdx}:
  match extra:
    case Nil{}:
      {==}
    case Con{M.MomBatch{h, ds}, rest}:
      +idx1 = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, ds)
      +fs1 = M.FullState.apply_deltas(ds, fs)
      +res1 = apply_mom_res(idx, fs, h, ds, sd)
      +sd1 = MomRes.sd_of(idx1, fs1, idx, res1)
      +u1 = MomRes.unwind_of(idx1, fs1, idx, res1)
      +ih = unwind_moms_exact(rest, idx1, fs1, sd1)
      +fin = M.DelegIdx.apply_moms(rest, idx1, fs1)
      Equal.trans(M.DelegIdx, M.DelegIdx.unwind_n(1n+M.MomList.len(rest), fin), M.DelegIdx.unwind_one(M.DelegIdx.unwind_n(M.MomList.len(rest), fin)), idx, unwind_n_succ_r(M.MomList.len(rest), fin), Equal.trans(M.DelegIdx, M.DelegIdx.unwind_one(M.DelegIdx.unwind_n(M.MomList.len(rest), fin)), M.DelegIdx.unwind_one(idx1), idx, Equal.cong(M.DelegIdx, M.DelegIdx, ix => M.DelegIdx.unwind_one(ix), M.DelegIdx.unwind_n(M.MomList.len(rest), fin), idx1, ih), u1))

# --- Law 1: delegation_index_matches_full_scan ---
def check_synced_at_of_sd(+idx: M.DelegIdx, +fs: M.FullState, +p: Nat, sd: SyncedData<idx, fs>) -> {M.DelegIdx.check_synced_at(idx, fs, p) == True{} : Bool}:
  match idx fs sd:
    case M.DelegIdx{_, ap, bp, sz, ws, _} M.FullState{ps, ds, zs} SyncedData{_, _, _, ap_eq, bp_eq, sz_eq, ws_eq}:
      +ap_ok = Equal.trans(Bool, M.NatMap.eq(ap, M.PillarMap.active_entries(ps)), M.NatMap.eq(M.PillarMap.active_entries(ps), M.PillarMap.active_entries(ps)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.eq(r, M.PillarMap.active_entries(ps)), ap, M.PillarMap.active_entries(ps), ap_eq), natmap_eq_refl(M.PillarMap.active_entries(ps)))
      +bp_ok = Equal.trans(Bool, M.NatMap.eq(bp, ds), M.NatMap.eq(ds, ds), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.eq(r, ds), bp, ds, bp_eq), natmap_eq_refl(ds))
      +sz_ok = Equal.trans(Bool, M.NatMap.eq(sz, M.FullState.scope_znn(ds, zs)), M.NatMap.eq(M.FullState.scope_znn(ds, zs), M.FullState.scope_znn(ds, zs)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.eq(r, M.FullState.scope_znn(ds, zs)), sz, M.FullState.scope_znn(ds, zs), sz_eq), natmap_eq_refl(M.FullState.scope_znn(ds, zs)))
      +w_eq = Equal.trans(Nat, M.NatMap.get_or_zero(ws, p), M.NatMap.get_or_zero(full_weights(ds, zs), p), M.FullState.scan_weight(ds, zs, p), Equal.cong(+List<M.NatEntry>, Nat, r => M.NatMap.get_or_zero(r, p), ws, full_weights(ds, zs), ws_eq), full_weights_get_eq_scan(ds, zs, p))
      +ws_ok = Equal.trans(Bool, Nat.is_eq(M.NatMap.get_or_zero(ws, p), M.FullState.scan_weight(ds, zs, p)), Nat.is_eq(M.FullState.scan_weight(ds, zs, p), M.FullState.scan_weight(ds, zs, p)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, M.FullState.scan_weight(ds, zs, p)), M.NatMap.get_or_zero(ws, p), M.FullState.scan_weight(ds, zs, p), w_eq), N.is_eq_same(M.FullState.scan_weight(ds, zs, p)))
      and_intro(M.NatMap.eq(ap, M.PillarMap.active_entries(ps)), Bool.and(M.NatMap.eq(bp, ds), Bool.and(M.NatMap.eq(sz, M.FullState.scope_znn(ds, zs)), Nat.is_eq(M.NatMap.get_or_zero(ws, p), M.FullState.scan_weight(ds, zs, p)))), ap_ok, and_intro(M.NatMap.eq(bp, ds), Bool.and(M.NatMap.eq(sz, M.FullState.scope_znn(ds, zs)), Nat.is_eq(M.NatMap.get_or_zero(ws, p), M.FullState.scan_weight(ds, zs, p))), bp_ok, and_intro(M.NatMap.eq(sz, M.FullState.scope_znn(ds, zs)), Nat.is_eq(M.NatMap.get_or_zero(ws, p), M.FullState.scan_weight(ds, zs, p)), sz_ok, ws_ok)))

def Laws.delegation_index_matches_full_scan(moms, p):
  check_synced_at_of_sd(Laws.idx_after(moms), Laws.fs_after(moms), p, apply_moms_synced(moms))

# --- Law 2: delegation_index_sorted_output_matches_full_scan ---
def build_delegs_eq(+actives: +List<M.NatEntry>, +ds: +List<M.NatEntry>, +zs: +List<M.NatEntry>) -> {M.DelegIdx.build_delegs(actives, full_weights(ds, zs)) == M.FullState.build_delegs(actives, ds, zs) : +List<M.PillarDeleg>}:
  match actives:
    case Nil{}:
      {==}
    case Con{M.NatEntry{name, prod}, t}:
      +w_eq = full_weights_get_eq_scan(ds, zs, name)
      +ih = build_delegs_eq(t, ds, zs)
      Equal.trans(+List<M.PillarDeleg>, Con{M.PillarDeleg{name, prod, M.NatMap.get_or_zero(full_weights(ds, zs), name)}, M.DelegIdx.build_delegs(t, full_weights(ds, zs))}, Con{M.PillarDeleg{name, prod, M.FullState.scan_weight(ds, zs, name)}, M.DelegIdx.build_delegs(t, full_weights(ds, zs))}, Con{M.PillarDeleg{name, prod, M.FullState.scan_weight(ds, zs, name)}, M.FullState.build_delegs(t, ds, zs)}, Equal.cong(Nat, +List<M.PillarDeleg>, w => Con{M.PillarDeleg{name, prod, w}, M.DelegIdx.build_delegs(t, full_weights(ds, zs))}, M.NatMap.get_or_zero(full_weights(ds, zs), name), M.FullState.scan_weight(ds, zs, name), w_eq), Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, r => Con{M.PillarDeleg{name, prod, M.FullState.scan_weight(ds, zs, name)}, r}, M.DelegIdx.build_delegs(t, full_weights(ds, zs)), M.FullState.build_delegs(t, ds, zs), ih))

def compute_delegations_eq_of_sd(+idx: M.DelegIdx, +fs: M.FullState, sd: SyncedData<idx, fs>) -> {M.DelegIdx.compute_delegations(idx) == M.FullState.compute_delegations(fs) : +List<M.PillarDeleg>}:
  match idx fs sd:
    case M.DelegIdx{_, ap, _, _, ws, _} M.FullState{ps, ds, zs} SyncedData{_, _, _, ap_eq, _, _, ws_eq}:
      +b1 = Equal.cong(+List<M.NatEntry>, +List<M.PillarDeleg>, a => M.DelegIdx.build_delegs(a, ws), ap, M.PillarMap.active_entries(ps), ap_eq)
      +b2 = Equal.cong(+List<M.NatEntry>, +List<M.PillarDeleg>, w => M.DelegIdx.build_delegs(M.PillarMap.active_entries(ps), w), ws, full_weights(ds, zs), ws_eq)
      +b3 = build_delegs_eq(M.PillarMap.active_entries(ps), ds, zs)
      Equal.cong(+List<M.PillarDeleg>, +List<M.PillarDeleg>, xs => M.SortPD.sort(xs), M.DelegIdx.build_delegs(ap, ws), M.FullState.build_delegs(M.PillarMap.active_entries(ps), ds, zs), Equal.trans(+List<M.PillarDeleg>, M.DelegIdx.build_delegs(ap, ws), M.DelegIdx.build_delegs(M.PillarMap.active_entries(ps), ws), M.FullState.build_delegs(M.PillarMap.active_entries(ps), ds, zs), b1, Equal.trans(+List<M.PillarDeleg>, M.DelegIdx.build_delegs(M.PillarMap.active_entries(ps), ws), M.DelegIdx.build_delegs(M.PillarMap.active_entries(ps), full_weights(ds, zs)), M.FullState.build_delegs(M.PillarMap.active_entries(ps), ds, zs), b2, b3)))

def Laws.delegation_index_sorted_output_matches_full_scan(moms):
  compute_delegations_eq_of_sd(Laws.idx_after(moms), Laws.fs_after(moms), apply_moms_synced(moms))

# --- Law 3: pillar_revoke_excludes_from_active_and_preserves_backers ---
def revoke_ok_of_sd(+idx: M.DelegIdx, +fs: M.FullState, +h: Nat, +name: Nat, +prod: Nat, +rev_p: Nat, sd: SyncedData<idx, fs>) -> {Bool.and(M.MaybeNat.is_none(M.NatMap.get(M.DelegIdx.ap_of(M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DPillarPut{name, prod, 1n+rev_p}])), name)), Bool.and(M.NatMap.eq(M.DelegIdx.bp_of(M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DPillarPut{name, prod, 1n+rev_p}])), M.DelegIdx.bp_of(idx)), M.NatMap.eq(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DPillarPut{name, prod, 1n+rev_p}])), M.DelegIdx.ws_of(idx)))) == True{} : Bool}:
  match idx fs sd:
    case M.DelegIdx{fh, ap, bp, sz, ws, undo} M.FullState{ps, _, _} SyncedData{ps_s, _, _, ap_eq, _, _, _}:
      +ap_s = Equal.trans(Bool, M.NatMap.sorted(ap), M.NatMap.sorted(M.PillarMap.active_entries(ps)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.sorted(r), ap, M.PillarMap.active_entries(ps), ap_eq), active_entries_sorted(ps, ps_s))
      +g_none = Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), M.NatMap.get(M.NatMap.del(ap, name), name), None{}, natmap_get_del_eq(ap, name, ap_s))
      and_intro(M.MaybeNat.is_none(M.NatMap.get(M.NatMap.del(ap, name), name)), Bool.and(M.NatMap.eq(bp, bp), M.NatMap.eq(ws, ws)), g_none, and_intro(M.NatMap.eq(bp, bp), M.NatMap.eq(ws, ws), natmap_eq_refl(bp), natmap_eq_refl(ws)))

def Laws.pillar_revoke_excludes_from_active_and_preserves_backers(moms, h, name, prod, rev_p):
  revoke_ok_of_sd(Laws.idx_after(moms), Laws.fs_after(moms), h, name, prod, rev_p, apply_moms_synced(moms))

# --- Law 4: redelegate_conserves_total_weight_and_moves_exact_balance ---
def redelegate_step_ok(+idx1: M.DelegIdx, +fs1: M.FullState, +h2: Nat, +b: Nat, +old_p: Nat, +new_p: Nat, +bal: Nat, +sd1: SyncedData<idx1, fs1>, +bp_b: {M.NatMap.get(fs_ds(fs1), b) == Some{old_p} : Maybe<&2, Nat>}, +zs_b: {M.NatMap.get_or_zero(fs_zs(fs1), b) == bal : Nat}, +neq: {Nat.is_eq(old_p, new_p) == False{} : Bool}) -> {Bool.and(Nat.is_eq(M.NatMap.sum_vals(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegPut{b, new_p}]))), M.NatMap.sum_vals(M.DelegIdx.ws_of(idx1))), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegPut{b, new_p}])), old_p), Nat.sub(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx1), old_p), bal)), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegPut{b, new_p}])), new_p), Nat.add(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx1), new_p), bal)), M.NatMap.all_nonzero(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegPut{b, new_p}])))))) == True{} : Bool}:
  match idx1 fs1 sd1:
    case M.DelegIdx{fh, ap, bp, sz, ws, undo} M.FullState{ps, ds, zs} SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}:
      +ws_s = Equal.trans(Bool, M.NatMap.sorted(ws), M.NatMap.sorted(full_weights(ds, zs)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.sorted(r), ws, full_weights(ds, zs), ws_eq), full_weights_sorted(ds, zs))
      +ws_nz = Equal.trans(Bool, M.NatMap.all_nonzero(ws), M.NatMap.all_nonzero(full_weights(ds, zs)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.all_nonzero(r), ws, full_weights(ds, zs), ws_eq), full_weights_nz(ds, zs))
      +g_bp = Equal.trans(Maybe<&2, Nat>, M.NatMap.get(bp, b), M.NatMap.get(ds, b), Some{old_p}, Equal.cong(+List<M.NatEntry>, Maybe<&2, Nat>, r => M.NatMap.get(r, b), bp, ds, bp_eq), bp_b)
      +g_sz = Equal.trans(Maybe<&2, Nat>, M.NatMap.get(sz, b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), Some{bal}, Equal.trans(Maybe<&2, Nat>, M.NatMap.get(sz, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), Equal.cong(+List<M.NatEntry>, Maybe<&2, Nat>, r => M.NatMap.get(r, b), sz, M.FullState.scope_znn(ds, zs), sz_eq), scope_znn_get(ds, zs, b)), Equal.trans(Maybe<&2, Nat>, M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), M.DelegIdx.opt_bal_for_pillar(Some{old_p}, Some{M.NatMap.get_or_zero(zs, b)}), Some{bal}, Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, x => M.DelegIdx.opt_bal_for_pillar(x, Some{M.NatMap.get_or_zero(zs, b)}), M.NatMap.get(ds, b), Some{old_p}, bp_b), Equal.cong(Nat, Maybe<&2, Nat>, v => Some{v}, M.NatMap.get_or_zero(zs, b), bal, zs_b)))
      +lbal = M.DelegIdx.lookup_bal(Nil{}, sz, zs, b)
      +lbal_eq = Equal.cong(Maybe<&2, Nat>, Nat, x => M.DelegIdx.lookup_bal_pick(x, M.NatMap.get_or_zero(zs, b)), M.NatMap.get(sz, b), Some{bal}, g_sz)
      +ws1 = M.DelegIdx.adjust_weight(ws, old_p, bal, False{})
      +ws2_raw = M.DelegIdx.add_new_backer(M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b)), Some{new_p}, Some{lbal})
      +ws2_c = M.DelegIdx.adjust_weight(ws1, new_p, bal, True{})
      +ws2_eq = Equal.trans(+List<M.NatEntry>, ws2_raw, M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, Some{bal}), new_p, bal, True{}), ws2_c, Equal.trans(+List<M.NatEntry>, ws2_raw, M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, M.NatMap.get(sz, b)), new_p, lbal, True{}), M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, Some{bal}), new_p, bal, True{}), Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, x, M.NatMap.get(sz, b)), new_p, lbal, True{}), M.NatMap.get(bp, b), Some{old_p}, g_bp), Equal.trans(+List<M.NatEntry>, M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, M.NatMap.get(sz, b)), new_p, lbal, True{}), M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, Some{bal}), new_p, lbal, True{}), M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, Some{bal}), new_p, bal, True{}), Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, x), new_p, lbal, True{}), M.NatMap.get(sz, b), Some{bal}, g_sz), Equal.cong(Nat, +List<M.NatEntry>, v => M.DelegIdx.adjust_weight(M.DelegIdx.sub_old_backer(ws, Some{old_p}, Some{bal}), new_p, v, True{}), lbal, bal, lbal_eq))), {==})
      +le_bal_ws = Equal.trans(Bool, Nat.is_le(bal, M.NatMap.get_or_zero(ws, old_p)), Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(full_weights(ds, zs), old_p)), True{}, Equal.trans(Bool, Nat.is_le(bal, M.NatMap.get_or_zero(ws, old_p)), Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(ws, old_p)), Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(full_weights(ds, zs), old_p)), Equal.cong(Nat, Bool, v => Nat.is_le(v, M.NatMap.get_or_zero(ws, old_p)), bal, M.NatMap.get_or_zero(zs, b), Equal.sym(Nat, M.NatMap.get_or_zero(zs, b), bal, zs_b)), Equal.cong(+List<M.NatEntry>, Bool, r => Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(r, old_p)), ws, full_weights(ds, zs), ws_eq)), full_weights_le_of_get(ds, zs, b, old_p, bp_b))
      +le_bal_sum = le_trans(bal, M.NatMap.get_or_zero(ws, old_p), M.NatMap.sum_vals(ws), le_bal_ws, natmap_get_le_sum(ws, old_p))
      +sum_eq = Equal.trans(Nat, M.NatMap.sum_vals(ws2_raw), M.NatMap.sum_vals(ws2_c), M.NatMap.sum_vals(ws), Equal.cong(+List<M.NatEntry>, Nat, r => M.NatMap.sum_vals(r), ws2_raw, ws2_c, ws2_eq), Equal.trans(Nat, M.NatMap.sum_vals(ws2_c), Nat.add(M.NatMap.sum_vals(ws1), bal), M.NatMap.sum_vals(ws), natmap_sum_adjust_add(ws1, new_p, bal), Equal.trans(Nat, Nat.add(M.NatMap.sum_vals(ws1), bal), Nat.add(Nat.sub(M.NatMap.sum_vals(ws), bal), bal), M.NatMap.sum_vals(ws), Equal.cong(Nat, Nat, k => Nat.add(k, bal), M.NatMap.sum_vals(ws1), Nat.sub(M.NatMap.sum_vals(ws), bal), natmap_sum_adjust_sub(ws, old_p, bal, le_bal_ws)), sub_add_cancel_le(M.NatMap.sum_vals(ws), bal, le_bal_sum))))
      +ws1_s = natmap_set_nonzero_sorted(ws, old_p, Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal), ws_s)
      +old_eq = Equal.trans(Nat, M.NatMap.get_or_zero(ws2_raw, old_p), M.NatMap.get_or_zero(ws2_c, old_p), Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal), Equal.cong(+List<M.NatEntry>, Nat, r => M.NatMap.get_or_zero(r, old_p), ws2_raw, ws2_c, ws2_eq), Equal.trans(Nat, M.NatMap.get_or_zero(ws2_c, old_p), M.NatMap.get_or_zero(ws1, old_p), Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal), adjust_weight_get_neq(ws1, new_p, old_p, bal, True{}, ws1_s, neq), adjust_weight_get_eq(ws, old_p, bal, False{}, ws_s)))
      +neq2 = Equal.trans(Bool, Nat.is_eq(new_p, old_p), Nat.is_eq(old_p, new_p), False{}, cmp_eq_sym(new_p, old_p), neq)
      +new_eq = Equal.trans(Nat, M.NatMap.get_or_zero(ws2_raw, new_p), M.NatMap.get_or_zero(ws2_c, new_p), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal), Equal.cong(+List<M.NatEntry>, Nat, r => M.NatMap.get_or_zero(r, new_p), ws2_raw, ws2_c, ws2_eq), Equal.trans(Nat, M.NatMap.get_or_zero(ws2_c, new_p), Nat.add(M.NatMap.get_or_zero(ws1, new_p), bal), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal), adjust_weight_get_eq(ws1, new_p, bal, True{}, ws1_s), Equal.cong(Nat, Nat, k => Nat.add(k, bal), M.NatMap.get_or_zero(ws1, new_p), M.NatMap.get_or_zero(ws, new_p), adjust_weight_get_neq(ws, old_p, new_p, bal, False{}, ws_s, neq2))))
      +nz_ok = Equal.trans(Bool, M.NatMap.all_nonzero(ws2_raw), M.NatMap.all_nonzero(ws2_c), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.all_nonzero(r), ws2_raw, ws2_c, ws2_eq), natmap_set_nonzero_all_nonzero(ws1, new_p, Nat.add(M.NatMap.get_or_zero(ws1, new_p), bal), natmap_set_nonzero_all_nonzero(ws, old_p, Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal), ws_nz)))
      +b_sum = Equal.trans(Bool, Nat.is_eq(M.NatMap.sum_vals(ws2_raw), M.NatMap.sum_vals(ws)), Nat.is_eq(M.NatMap.sum_vals(ws), M.NatMap.sum_vals(ws)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, M.NatMap.sum_vals(ws)), M.NatMap.sum_vals(ws2_raw), M.NatMap.sum_vals(ws), sum_eq), N.is_eq_same(M.NatMap.sum_vals(ws)))
      +b_old = Equal.trans(Bool, Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, old_p), Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal)), Nat.is_eq(Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal), Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal)), M.NatMap.get_or_zero(ws2_raw, old_p), Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal), old_eq), N.is_eq_same(Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal)))
      +b_new = Equal.trans(Bool, Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, new_p), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal)), Nat.is_eq(Nat.add(M.NatMap.get_or_zero(ws, new_p), bal), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, Nat.add(M.NatMap.get_or_zero(ws, new_p), bal)), M.NatMap.get_or_zero(ws2_raw, new_p), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal), new_eq), N.is_eq_same(Nat.add(M.NatMap.get_or_zero(ws, new_p), bal)))
      and_intro(Nat.is_eq(M.NatMap.sum_vals(ws2_raw), M.NatMap.sum_vals(ws)), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, old_p), Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal)), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, new_p), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal)), M.NatMap.all_nonzero(ws2_raw))), b_sum, and_intro(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, old_p), Nat.sub(M.NatMap.get_or_zero(ws, old_p), bal)), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, new_p), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal)), M.NatMap.all_nonzero(ws2_raw)), b_old, and_intro(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, new_p), Nat.add(M.NatMap.get_or_zero(ws, new_p), bal)), M.NatMap.all_nonzero(ws2_raw), b_new, nz_ok)))

def setup_mom_gets(+fs0: M.FullState, +b: Nat, +p: Nat, +bal: Nat) -> {M.NatMap.get(fs_ds(M.FullState.apply_deltas(Laws.mk_setup_mom(b, p, bal), fs0)), b) == Some{p} : Maybe<&2, Nat>}:
  match fs0:
    case M.FullState{_, ds, _}:
      natmap_get_set_eq(ds, b, p)

def setup_mom_znn(+fs0: M.FullState, +b: Nat, +p: Nat, +bal: Nat) -> {M.NatMap.get_or_zero(fs_zs(M.FullState.apply_deltas(Laws.mk_setup_mom(b, p, bal), fs0)), b) == bal : Nat}:
  match fs0:
    case M.FullState{_, _, zs}:
      Equal.cong(Maybe<&2, Nat>, Nat, x => M.NatMap.get_or_zero.go(x), M.NatMap.get(M.NatMap.set(zs, b, bal), b), Some{bal}, natmap_get_set_eq(zs, b, bal))

def Laws.redelegate_conserves_total_weight_and_moves_exact_balance(moms, h1, h2, b, old_p, new_p, bal, neq):
  +idx0 = Laws.idx_after(moms)
  +fs0 = Laws.fs_after(moms)
  +m1 = Laws.mk_setup_mom(b, old_p, bal)
  +idx1 = M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), h1, m1)
  +fs1 = M.FullState.apply_deltas(m1, fs0)
  +sd1 = MomRes.sd_of(idx1, fs1, idx0, apply_mom_res(idx0, fs0, h1, m1, apply_moms_synced(moms)))
  redelegate_step_ok(idx1, fs1, h2, b, old_p, new_p, bal, sd1, setup_mom_gets(fs0, b, old_p, bal), setup_mom_znn(fs0, b, old_p, bal), neq)

# --- Law 5: undelegate_removes_backer_and_subtracts_exact_weight ---
def undelegate_step_ok(+idx1: M.DelegIdx, +fs1: M.FullState, +h2: Nat, +b: Nat, +p: Nat, +bal: Nat, +sd1: SyncedData<idx1, fs1>, +bp_b: {M.NatMap.get(fs_ds(fs1), b) == Some{p} : Maybe<&2, Nat>}, +zs_b: {M.NatMap.get_or_zero(fs_zs(fs1), b) == bal : Nat}) -> {Bool.and(M.MaybeNat.is_none(M.NatMap.get(M.DelegIdx.bp_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegDel{b}])), b)), Bool.and(M.MaybeNat.is_none(M.NatMap.get(M.DelegIdx.sz_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegDel{b}])), b)), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegDel{b}])), p), Nat.sub(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx1), p), bal)), Nat.is_eq(M.NatMap.sum_vals(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx1, M.FullState.znn_of(fs1), h2, [M.DDelegDel{b}]))), Nat.sub(M.NatMap.sum_vals(M.DelegIdx.ws_of(idx1)), bal))))) == True{} : Bool}:
  match idx1 fs1 sd1:
    case M.DelegIdx{fh, ap, bp, sz, ws, undo} M.FullState{ps, ds, zs} SyncedData{ps_s, ds_s, zs_s, ap_eq, bp_eq, sz_eq, ws_eq}:
      +bp_s = Equal.trans(Bool, M.NatMap.sorted(bp), M.NatMap.sorted(ds), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.sorted(r), bp, ds, bp_eq), ds_s)
      +sz_s = Equal.trans(Bool, M.NatMap.sorted(sz), M.NatMap.sorted(M.FullState.scope_znn(ds, zs)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.sorted(r), sz, M.FullState.scope_znn(ds, zs), sz_eq), scope_znn_sorted(ds, zs, ds_s))
      +ws_s = Equal.trans(Bool, M.NatMap.sorted(ws), M.NatMap.sorted(full_weights(ds, zs)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.sorted(r), ws, full_weights(ds, zs), ws_eq), full_weights_sorted(ds, zs))
      +bp_n = Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), M.NatMap.get(M.NatMap.del(bp, b), b), None{}, natmap_get_del_eq(bp, b, bp_s))
      +sz_n = Equal.cong(Maybe<&2, Nat>, Bool, x => M.MaybeNat.is_none(x), M.NatMap.get(M.NatMap.del(sz, b), b), None{}, natmap_get_del_eq(sz, b, sz_s))
      +g_bp = Equal.trans(Maybe<&2, Nat>, M.NatMap.get(bp, b), M.NatMap.get(ds, b), Some{p}, Equal.cong(+List<M.NatEntry>, Maybe<&2, Nat>, r => M.NatMap.get(r, b), bp, ds, bp_eq), bp_b)
      +g_sz = Equal.trans(Maybe<&2, Nat>, M.NatMap.get(sz, b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), Some{bal}, Equal.trans(Maybe<&2, Nat>, M.NatMap.get(sz, b), M.NatMap.get(M.FullState.scope_znn(ds, zs), b), M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), Equal.cong(+List<M.NatEntry>, Maybe<&2, Nat>, r => M.NatMap.get(r, b), sz, M.FullState.scope_znn(ds, zs), sz_eq), scope_znn_get(ds, zs, b)), Equal.trans(Maybe<&2, Nat>, M.DelegIdx.opt_bal_for_pillar(M.NatMap.get(ds, b), Some{M.NatMap.get_or_zero(zs, b)}), M.DelegIdx.opt_bal_for_pillar(Some{p}, Some{M.NatMap.get_or_zero(zs, b)}), Some{bal}, Equal.cong(Maybe<&2, Nat>, Maybe<&2, Nat>, x => M.DelegIdx.opt_bal_for_pillar(x, Some{M.NatMap.get_or_zero(zs, b)}), M.NatMap.get(ds, b), Some{p}, bp_b), Equal.cong(Nat, Maybe<&2, Nat>, v => Some{v}, M.NatMap.get_or_zero(zs, b), bal, zs_b)))
      +ws2_raw = M.DelegIdx.sub_old_backer(ws, M.NatMap.get(bp, b), M.NatMap.get(sz, b))
      +ws2_c = M.DelegIdx.adjust_weight(ws, p, bal, False{})
      +ws2_eq = Equal.trans(+List<M.NatEntry>, ws2_raw, M.DelegIdx.sub_old_backer(ws, Some{p}, M.NatMap.get(sz, b)), ws2_c, Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.sub_old_backer(ws, x, M.NatMap.get(sz, b)), M.NatMap.get(bp, b), Some{p}, g_bp), Equal.cong(Maybe<&2, Nat>, +List<M.NatEntry>, x => M.DelegIdx.sub_old_backer(ws, Some{p}, x), M.NatMap.get(sz, b), Some{bal}, g_sz))
      +le_bal_ws = Equal.trans(Bool, Nat.is_le(bal, M.NatMap.get_or_zero(ws, p)), Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(full_weights(ds, zs), p)), True{}, Equal.trans(Bool, Nat.is_le(bal, M.NatMap.get_or_zero(ws, p)), Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(ws, p)), Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(full_weights(ds, zs), p)), Equal.cong(Nat, Bool, v => Nat.is_le(v, M.NatMap.get_or_zero(ws, p)), bal, M.NatMap.get_or_zero(zs, b), Equal.sym(Nat, M.NatMap.get_or_zero(zs, b), bal, zs_b)), Equal.cong(+List<M.NatEntry>, Bool, r => Nat.is_le(M.NatMap.get_or_zero(zs, b), M.NatMap.get_or_zero(r, p)), ws, full_weights(ds, zs), ws_eq)), full_weights_le_of_get(ds, zs, b, p, bp_b))
      +p_eq = Equal.trans(Nat, M.NatMap.get_or_zero(ws2_raw, p), M.NatMap.get_or_zero(ws2_c, p), Nat.sub(M.NatMap.get_or_zero(ws, p), bal), Equal.cong(+List<M.NatEntry>, Nat, r => M.NatMap.get_or_zero(r, p), ws2_raw, ws2_c, ws2_eq), adjust_weight_get_eq(ws, p, bal, False{}, ws_s))
      +s_eq = Equal.trans(Nat, M.NatMap.sum_vals(ws2_raw), M.NatMap.sum_vals(ws2_c), Nat.sub(M.NatMap.sum_vals(ws), bal), Equal.cong(+List<M.NatEntry>, Nat, r => M.NatMap.sum_vals(r), ws2_raw, ws2_c, ws2_eq), natmap_sum_adjust_sub(ws, p, bal, le_bal_ws))
      +b_p = Equal.trans(Bool, Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, p), Nat.sub(M.NatMap.get_or_zero(ws, p), bal)), Nat.is_eq(Nat.sub(M.NatMap.get_or_zero(ws, p), bal), Nat.sub(M.NatMap.get_or_zero(ws, p), bal)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, Nat.sub(M.NatMap.get_or_zero(ws, p), bal)), M.NatMap.get_or_zero(ws2_raw, p), Nat.sub(M.NatMap.get_or_zero(ws, p), bal), p_eq), N.is_eq_same(Nat.sub(M.NatMap.get_or_zero(ws, p), bal)))
      +b_s = Equal.trans(Bool, Nat.is_eq(M.NatMap.sum_vals(ws2_raw), Nat.sub(M.NatMap.sum_vals(ws), bal)), Nat.is_eq(Nat.sub(M.NatMap.sum_vals(ws), bal), Nat.sub(M.NatMap.sum_vals(ws), bal)), True{}, Equal.cong(Nat, Bool, k => Nat.is_eq(k, Nat.sub(M.NatMap.sum_vals(ws), bal)), M.NatMap.sum_vals(ws2_raw), Nat.sub(M.NatMap.sum_vals(ws), bal), s_eq), N.is_eq_same(Nat.sub(M.NatMap.sum_vals(ws), bal)))
      and_intro(M.MaybeNat.is_none(M.NatMap.get(M.NatMap.del(bp, b), b)), Bool.and(M.MaybeNat.is_none(M.NatMap.get(M.NatMap.del(sz, b), b)), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, p), Nat.sub(M.NatMap.get_or_zero(ws, p), bal)), Nat.is_eq(M.NatMap.sum_vals(ws2_raw), Nat.sub(M.NatMap.sum_vals(ws), bal)))), bp_n, and_intro(M.MaybeNat.is_none(M.NatMap.get(M.NatMap.del(sz, b), b)), Bool.and(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, p), Nat.sub(M.NatMap.get_or_zero(ws, p), bal)), Nat.is_eq(M.NatMap.sum_vals(ws2_raw), Nat.sub(M.NatMap.sum_vals(ws), bal))), sz_n, and_intro(Nat.is_eq(M.NatMap.get_or_zero(ws2_raw, p), Nat.sub(M.NatMap.get_or_zero(ws, p), bal)), Nat.is_eq(M.NatMap.sum_vals(ws2_raw), Nat.sub(M.NatMap.sum_vals(ws), bal)), b_p, b_s)))

def Laws.undelegate_removes_backer_and_subtracts_exact_weight(moms, h1, h2, b, p, bal):
  +idx0 = Laws.idx_after(moms)
  +fs0 = Laws.fs_after(moms)
  +m1 = Laws.mk_setup_mom(b, p, bal)
  +idx1 = M.DelegIdx.apply_mom(idx0, M.FullState.znn_of(fs0), h1, m1)
  +fs1 = M.FullState.apply_deltas(m1, fs0)
  +sd1 = MomRes.sd_of(idx1, fs1, idx0, apply_mom_res(idx0, fs0, h1, m1, apply_moms_synced(moms)))
  undelegate_step_ok(idx1, fs1, h2, b, p, bal, sd1, setup_mom_gets(fs0, b, p, bal), setup_mom_znn(fs0, b, p, bal))

# --- Law 6: non_delegating_znn_change_preserves_index_and_weights ---
def non_deleg_znn_ok_core(+idx: M.DelegIdx, +fs: M.FullState, +h: Nat, +addr: Nat, +bal: Nat, not_backer: {M.NatMap.get(M.DelegIdx.bp_of(idx), addr) == None{} : Maybe<&2, Nat>}) -> {Bool.and(M.NatMap.eq(M.DelegIdx.ap_of(M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DZnnSet{addr, bal}])), M.DelegIdx.ap_of(idx)), Bool.and(M.NatMap.eq(M.DelegIdx.bp_of(M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DZnnSet{addr, bal}])), M.DelegIdx.bp_of(idx)), Bool.and(M.NatMap.eq(M.DelegIdx.sz_of(M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DZnnSet{addr, bal}])), M.DelegIdx.sz_of(idx)), M.NatMap.eq(M.DelegIdx.ws_of(M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, [M.DZnnSet{addr, bal}])), M.DelegIdx.ws_of(idx))))) == True{} : Bool}:
  match idx:
    case M.DelegIdx{fh, ap, bp, sz, ws, undo}:
      %Equal.sym(Maybe<&2, Nat>, M.NatMap.get(bp, addr), None{}, not_backer) : {Bool.and(M.NatMap.eq(M.DelegIdx.ap_of(M.DelegIdx.finish_mom(fh, h, M.DelegIdx.apply_znn_set_go(_, M.DelegIdx{fh, ap, bp, sz, ws, undo}, [M.NatEntry{addr, bal}], Nil{}, addr, bal))), ap), Bool.and(M.NatMap.eq(M.DelegIdx.bp_of(M.DelegIdx.finish_mom(fh, h, M.DelegIdx.apply_znn_set_go(_, M.DelegIdx{fh, ap, bp, sz, ws, undo}, [M.NatEntry{addr, bal}], Nil{}, addr, bal))), bp), Bool.and(M.NatMap.eq(M.DelegIdx.sz_of(M.DelegIdx.finish_mom(fh, h, M.DelegIdx.apply_znn_set_go(_, M.DelegIdx{fh, ap, bp, sz, ws, undo}, [M.NatEntry{addr, bal}], Nil{}, addr, bal))), sz), M.NatMap.eq(M.DelegIdx.ws_of(M.DelegIdx.finish_mom(fh, h, M.DelegIdx.apply_znn_set_go(_, M.DelegIdx{fh, ap, bp, sz, ws, undo}, [M.NatEntry{addr, bal}], Nil{}, addr, bal))), ws)))) == True{} : Bool}
      and_intro(M.NatMap.eq(ap, ap), Bool.and(M.NatMap.eq(bp, bp), Bool.and(M.NatMap.eq(sz, sz), M.NatMap.eq(ws, ws))), natmap_eq_refl(ap), and_intro(M.NatMap.eq(bp, bp), Bool.and(M.NatMap.eq(sz, sz), M.NatMap.eq(ws, ws)), natmap_eq_refl(bp), and_intro(M.NatMap.eq(sz, sz), M.NatMap.eq(ws, ws), natmap_eq_refl(sz), natmap_eq_refl(ws))))

def Laws.non_delegating_znn_change_preserves_index_and_weights(moms, h, addr, bal, not_backer):
  non_deleg_znn_ok_core(Laws.idx_after(moms), Laws.fs_after(moms), h, addr, bal, not_backer)

# --- Law 7: same_momentum_znn_and_delegate_order_independent ---
def fullstate_zd_eq_dz(+fs: M.FullState, +b: Nat, +p: Nat, +bal: Nat) -> {M.FullState.apply_deltas([M.DZnnSet{b, bal}, M.DDelegPut{b, p}], fs) == M.FullState.apply_deltas([M.DDelegPut{b, p}, M.DZnnSet{b, bal}], fs) : M.FullState}:
  match fs:
    case M.FullState{_, _, _}:
      {==}

def same_mom_order_ok_core(+idx1: M.DelegIdx, +idx2: M.DelegIdx, +fs1: M.FullState, +fs2: M.FullState, +p: Nat, +sd1: SyncedData<idx1, fs1>, +sd2: SyncedData<idx2, fs2>, +fseq: {fs1 == fs2 : M.FullState}) -> {Bool.and(M.SortPD.eq(M.DelegIdx.compute_delegations(idx1), M.DelegIdx.compute_delegations(idx2)), Bool.and(M.NatMap.eq(M.DelegIdx.sz_of(idx1), M.DelegIdx.sz_of(idx2)), Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx1), p), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p)))) == True{} : Bool}:
  match sd1 sd2:
    case SyncedData{ps1_s, ds1_s, zs1_s, ap1_eq, bp1_eq, sz1_eq, ws1_eq} SyncedData{ps2_s, ds2_s, zs2_s, ap2_eq, bp2_eq, sz2_eq, ws2_eq}:
      +cd_eq = Equal.trans(+List<M.PillarDeleg>, M.DelegIdx.compute_delegations(idx1), M.FullState.compute_delegations(fs2), M.DelegIdx.compute_delegations(idx2), Equal.trans(+List<M.PillarDeleg>, M.DelegIdx.compute_delegations(idx1), M.FullState.compute_delegations(fs1), M.FullState.compute_delegations(fs2), compute_delegations_eq_of_sd(idx1, fs1, SyncedData{ps1_s, ds1_s, zs1_s, ap1_eq, bp1_eq, sz1_eq, ws1_eq}), Equal.cong(M.FullState, +List<M.PillarDeleg>, f => M.FullState.compute_delegations(f), fs1, fs2, fseq)), Equal.sym(+List<M.PillarDeleg>, M.DelegIdx.compute_delegations(idx2), M.FullState.compute_delegations(fs2), compute_delegations_eq_of_sd(idx2, fs2, SyncedData{ps2_s, ds2_s, zs2_s, ap2_eq, bp2_eq, sz2_eq, ws2_eq})))
      +sz_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.sz_of(idx1), M.FullState.scope_znn(fs_ds(fs2), fs_zs(fs2)), M.DelegIdx.sz_of(idx2), Equal.trans(+List<M.NatEntry>, M.DelegIdx.sz_of(idx1), M.FullState.scope_znn(fs_ds(fs1), fs_zs(fs1)), M.FullState.scope_znn(fs_ds(fs2), fs_zs(fs2)), sz1_eq, Equal.cong(M.FullState, +List<M.NatEntry>, f => M.FullState.scope_znn(fs_ds(f), fs_zs(f)), fs1, fs2, fseq)), Equal.sym(+List<M.NatEntry>, M.DelegIdx.sz_of(idx2), M.FullState.scope_znn(fs_ds(fs2), fs_zs(fs2)), sz2_eq))
      +ws_eq = Equal.trans(+List<M.NatEntry>, M.DelegIdx.ws_of(idx1), full_weights(fs_ds(fs2), fs_zs(fs2)), M.DelegIdx.ws_of(idx2), Equal.trans(+List<M.NatEntry>, M.DelegIdx.ws_of(idx1), full_weights(fs_ds(fs1), fs_zs(fs1)), full_weights(fs_ds(fs2), fs_zs(fs2)), ws1_eq, Equal.cong(M.FullState, +List<M.NatEntry>, f => full_weights(fs_ds(f), fs_zs(f)), fs1, fs2, fseq)), Equal.sym(+List<M.NatEntry>, M.DelegIdx.ws_of(idx2), full_weights(fs_ds(fs2), fs_zs(fs2)), ws2_eq))
      +cd_ok = Equal.trans(Bool, M.SortPD.eq(M.DelegIdx.compute_delegations(idx1), M.DelegIdx.compute_delegations(idx2)), M.SortPD.eq(M.DelegIdx.compute_delegations(idx2), M.DelegIdx.compute_delegations(idx2)), True{}, Equal.cong(+List<M.PillarDeleg>, Bool, xs => M.SortPD.eq(xs, M.DelegIdx.compute_delegations(idx2)), M.DelegIdx.compute_delegations(idx1), M.DelegIdx.compute_delegations(idx2), cd_eq), sortpd_eq_refl(M.DelegIdx.compute_delegations(idx2)))
      +sz_ok = Equal.trans(Bool, M.NatMap.eq(M.DelegIdx.sz_of(idx1), M.DelegIdx.sz_of(idx2)), M.NatMap.eq(M.DelegIdx.sz_of(idx2), M.DelegIdx.sz_of(idx2)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => M.NatMap.eq(r, M.DelegIdx.sz_of(idx2)), M.DelegIdx.sz_of(idx1), M.DelegIdx.sz_of(idx2), sz_eq), natmap_eq_refl(M.DelegIdx.sz_of(idx2)))
      +ws_ok = Equal.trans(Bool, Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx1), p), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p)), Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p)), True{}, Equal.cong(+List<M.NatEntry>, Bool, r => Nat.is_eq(M.NatMap.get_or_zero(r, p), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p)), M.DelegIdx.ws_of(idx1), M.DelegIdx.ws_of(idx2), ws_eq), N.is_eq_same(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p)))
      and_intro(M.SortPD.eq(M.DelegIdx.compute_delegations(idx1), M.DelegIdx.compute_delegations(idx2)), Bool.and(M.NatMap.eq(M.DelegIdx.sz_of(idx1), M.DelegIdx.sz_of(idx2)), Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx1), p), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p))), cd_ok, and_intro(M.NatMap.eq(M.DelegIdx.sz_of(idx1), M.DelegIdx.sz_of(idx2)), Nat.is_eq(M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx1), p), M.NatMap.get_or_zero(M.DelegIdx.ws_of(idx2), p)), sz_ok, ws_ok))

def mk_dz_mom(+b: Nat, +p: Nat, +bal: Nat) -> +List<M.MomDelta>:
  [M.DDelegPut{b, p}, M.DZnnSet{b, bal}]

def Laws.same_momentum_znn_and_delegate_order_independent(moms, h, b, p, bal):
  +idx = Laws.idx_after(moms)
  +fs = Laws.fs_after(moms)
  +sd = apply_moms_synced(moms)
  +m_zd = Laws.mk_setup_mom(b, p, bal)
  +m_dz = mk_dz_mom(b, p, bal)
  +idx_zd = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, m_zd)
  +idx_dz = M.DelegIdx.apply_mom(idx, M.FullState.znn_of(fs), h, m_dz)
  +fs_zd = M.FullState.apply_deltas(m_zd, fs)
  +fs_dz = M.FullState.apply_deltas(m_dz, fs)
  +sd_zd = MomRes.sd_of(idx_zd, fs_zd, idx, apply_mom_res(idx, fs, h, m_zd, sd))
  +sd_dz = MomRes.sd_of(idx_dz, fs_dz, idx, apply_mom_res(idx, fs, h, m_dz, sd))
  same_mom_order_ok_core(idx_zd, idx_dz, fs_zd, fs_dz, p, sd_zd, sd_dz, fullstate_zd_eq_dz(fs, b, p, bal))

# --- Law 8: unwind_reorg_restores_exact_pre_momentum_index ---
def Laws.unwind_reorg_restores_exact_pre_momentum_index(base, extra):
  unwind_moms_exact(extra, Laws.idx_after(base), Laws.fs_after(base), apply_moms_synced(base))
