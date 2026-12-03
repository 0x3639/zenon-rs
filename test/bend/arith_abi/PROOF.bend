import Base
import ../ledger/nat.bend as N
import ../plasma/arith.bend as A
import ./arith_abi.bend as M
import ./LAWS.bend as Laws

# Machine-checked proofs of all 18 laws in arith_abi/LAWS.bend.
# Zero @unsafe, zero ?TODO; verified by both native Bend 2.0.40 and Lean 4.34.0 --verdict.

# =============================================================================
# Basic Nat / Bool / arithmetic helpers
# =============================================================================

def nat_pred(x: Nat) -> Nat:
  match x:
    case 0n:
      0n
    case 1n+p:
      p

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

def add_cancel_l(+c: Nat, +a: Nat, +b: Nat, e: {Nat.add(c, a) == Nat.add(c, b) : Nat}) -> {a == b : Nat}:
  match c:
    case 0n:
      e
    case 1n+cp:
      add_cancel_l(cp, a, b, Equal.cong(Nat, Nat, nat_pred, 1n+Nat.add(cp, a), 1n+Nat.add(cp, b), e))

def sub_le_l(+a: Nat, +b: Nat) -> {Nat.is_le(Nat.sub(a, b), a) == True{} : Bool}:
  match a b:
    case 0n _:
      {==}
    case 1n+ap 0n:
      A.le_refl(1n+ap)
    case 1n+ap 1n+bp:
      A.le_trans(Nat.sub(ap, bp), ap, 1n+ap, sub_le_l(ap, bp), A.le_succ(ap))

def add_sub_cancel_l(+a: Nat, +b: Nat, le: {Nat.is_le(b, a) == True{} : Bool}) -> {Nat.add(b, Nat.sub(a, b)) == a : Nat}:
  match a b:
    case _ 0n:
      A.sub_zero(a)
    case 0n 1n+bp:
      Empty.absurd({1n+Nat.add(bp, 0n) == 0n : Nat}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      %add_sub_cancel_l(ap, bp, le) : {1n+Nat.add(bp, Nat.sub(ap, bp)) == 1n+_ : Nat}
      {==}

def sub_add_cancel_l(+a: Nat, +b: Nat) -> {Nat.sub(Nat.add(a, b), a) == b : Nat}:
  match a:
    case 0n:
      A.sub_zero(b)
    case 1n+ap:
      sub_add_cancel_l(ap, b)

def sub_add_cancel_r(+a: Nat, +b: Nat) -> {Nat.sub(Nat.add(a, b), b) == a : Nat}:
  %N.add_comm(b, a) : {Nat.sub(_, b) == a : Nat}
  sub_add_cancel_l(b, a)

def lt_zero_false(+a: Nat) -> {Nat.is_lt(a, 0n) == False{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      {==}

def lt_zero_absurd(+a: Nat, h: {Nat.is_lt(a, 0n) == True{} : Bool}) -> Empty:
  N.false_is_not_true(Equal.trans(Bool, False{}, Nat.is_lt(a, 0n), True{}, Equal.sym(Bool, Nat.is_lt(a, 0n), False{}, lt_zero_false(a)), h))

def lt_iff_le_pred(+a: Nat, +bp: Nat) -> {Nat.is_lt(a, 1n+bp) == Nat.is_le(a, bp) : Bool}:
  match a bp:
    case 0n 0n:
      {==}
    case 0n 1n+bpp:
      {==}
    case 1n+ap 0n:
      lt_zero_false(ap)
    case 1n+ap 1n+bpp:
      lt_iff_le_pred(ap, bpp)

def lt_to_succ_le(+a: Nat, +b: Nat, lt: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_le(1n+a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(lt))
    case 0n 1n+bp:
      A.le_zero(bp)
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(lt))
    case 1n+ap 1n+bp:
      lt_to_succ_le(ap, bp, lt)

def succ_le_to_lt(+a: Nat, +b: Nat, le: {Nat.is_le(1n+a, b) == True{} : Bool}) -> {Nat.is_lt(a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(le))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      succ_le_to_lt(ap, bp, le)

def lt_to_eq_false(+a: Nat, +b: Nat, lt: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(lt))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == False{} : Bool}, N.false_is_not_true(lt))
    case 1n+ap 1n+bp:
      lt_to_eq_false(ap, bp, lt)

def lt_false_and_le_to_eq(+a: Nat, +b: Nat, le: {Nat.is_le(a, b) == True{} : Bool}, nlt: {Nat.is_lt(a, b) == False{} : Bool}) -> {Nat.is_eq(a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({False{} == True{} : Bool}, A.true_is_not_false(nlt))
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      lt_false_and_le_to_eq(ap, bp, le, nlt)

def le_lt_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}, bc: {Nat.is_lt(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
  succ_le_to_lt(a, c, A.le_trans(1n+a, 1n+b, c, ab, lt_to_succ_le(b, c, bc)))

def lt_le_trans(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_lt(a, b) == True{} : Bool}, bc: {Nat.is_le(b, c) == True{} : Bool}) -> {Nat.is_lt(a, c) == True{} : Bool}:
  succ_le_to_lt(a, c, A.le_trans(1n+a, b, c, lt_to_succ_le(a, b, ab), bc))

def mul_assoc(+a: Nat, +b: Nat, +c: Nat) -> {Nat.mul(Nat.mul(a, b), c) == Nat.mul(a, Nat.mul(b, c)) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      %Equal.sym(Nat, Nat.mul(Nat.add(b, Nat.mul(ap, b)), c), Nat.add(Nat.mul(b, c), Nat.mul(Nat.mul(ap, b), c)), A.mul_add_distr_r(b, Nat.mul(ap, b), c)) : {_ == Nat.add(Nat.mul(b, c), Nat.mul(ap, Nat.mul(b, c))) : Nat}
      %mul_assoc(ap, b, c) : {Nat.add(Nat.mul(b, c), Nat.mul(Nat.mul(ap, b), c)) == Nat.add(Nat.mul(b, c), _) : Nat}
      {==}

def mul_one_r(+a: Nat) -> {Nat.mul(a, 1n) == a : Nat}:
  %A.mul_comm(1n, a) : {_ == a : Nat}
  N.add_zero(a)

def double_is_mul2(+a: Nat) -> {Nat.double(a) == Nat.mul(2n, a) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      %Equal.sym(Nat, Nat.double(ap), Nat.mul(2n, ap), double_is_mul2(ap)) : {2n+_ == 1n+Nat.add(ap, 1n+Nat.add(ap, 0n)) : Nat}
      %Equal.sym(Nat, Nat.add(ap, 1n+Nat.add(ap, 0n)), 1n+Nat.add(ap, Nat.add(ap, 0n)), N.add_succ(ap, Nat.add(ap, 0n))) : {2n+Nat.add(ap, Nat.add(ap, 0n)) == 1n+_ : Nat}
      {==}

# Uniqueness of Euclidean division over Nat:
# q1 * (1+bp) + r1 == q2 * (1+bp) + r2 with r1 <= bp and r2 <= bp ==> q1 == q2 and r1 == r2.
def rem_lt_mul_succ_absurd(+r: Nat, +bp: Nat, +qp: Nat, +r2: Nat, r_le: {Nat.is_le(r, bp) == True{} : Bool}, eq: {r == Nat.add(Nat.mul(1n+qp, 1n+bp), r2) : Nat}) -> Empty:
  +b_le_rhs = A.le_trans(1n+bp, Nat.mul(1n+qp, 1n+bp), Nat.add(Nat.mul(1n+qp, 1n+bp), r2), A.le_add_r(1n+bp, Nat.mul(qp, 1n+bp)), A.le_add_r(Nat.mul(1n+qp, 1n+bp), r2))
  +b_le_r = Equal.trans(Bool, Nat.is_le(1n+bp, r), Nat.is_le(1n+bp, Nat.add(Nat.mul(1n+qp, 1n+bp), r2)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(1n+bp, x), r, Nat.add(Nat.mul(1n+qp, 1n+bp), r2), eq), b_le_rhs)
  A.succ_le_self_absurd(bp, A.le_trans(1n+bp, r, bp, b_le_r, r_le))

def divmod_unique_q(+q1: Nat, +q2: Nat, +r1: Nat, +r2: Nat, +bp: Nat, r1_le: {Nat.is_le(r1, bp) == True{} : Bool}, r2_le: {Nat.is_le(r2, bp) == True{} : Bool}, eq: {Nat.add(Nat.mul(q1, 1n+bp), r1) == Nat.add(Nat.mul(q2, 1n+bp), r2) : Nat}) -> {q1 == q2 : Nat}:
  match q1 q2:
    case 0n 0n:
      {==}
    case 0n 1n+q2p:
      Empty.absurd({0n == 1n+q2p : Nat}, rem_lt_mul_succ_absurd(r1, bp, q2p, r2, r1_le, eq))
    case 1n+q1p 0n:
      Empty.absurd({1n+q1p == 0n : Nat}, rem_lt_mul_succ_absurd(r2, bp, q1p, r1, r2_le, Equal.sym(Nat, Nat.add(Nat.mul(1n+q1p, 1n+bp), r1), r2, eq)))
    case 1n+q1p 1n+q2p:
      +e1 = Equal.trans(Nat, Nat.add(1n+bp, Nat.add(Nat.mul(q1p, 1n+bp), r1)), Nat.add(Nat.add(1n+bp, Nat.mul(q1p, 1n+bp)), r1), Nat.add(1n+bp, Nat.add(Nat.mul(q2p, 1n+bp), r2)), Equal.sym(Nat, Nat.add(Nat.add(1n+bp, Nat.mul(q1p, 1n+bp)), r1), Nat.add(1n+bp, Nat.add(Nat.mul(q1p, 1n+bp), r1)), N.add_assoc(1n+bp, Nat.mul(q1p, 1n+bp), r1)), Equal.trans(Nat, Nat.add(Nat.add(1n+bp, Nat.mul(q1p, 1n+bp)), r1), Nat.add(Nat.add(1n+bp, Nat.mul(q2p, 1n+bp)), r2), Nat.add(1n+bp, Nat.add(Nat.mul(q2p, 1n+bp), r2)), eq, N.add_assoc(1n+bp, Nat.mul(q2p, 1n+bp), r2)))
      +ih = divmod_unique_q(q1p, q2p, r1, r2, bp, r1_le, r2_le, add_cancel_l(1n+bp, Nat.add(Nat.mul(q1p, 1n+bp), r1), Nat.add(Nat.mul(q2p, 1n+bp), r2), e1))
      %ih : {1n+q1p == 1n+_ : Nat}
      {==}

def divmod_unique_r(+q1: Nat, +q2: Nat, +r1: Nat, +r2: Nat, +bp: Nat, +r1_le: {Nat.is_le(r1, bp) == True{} : Bool}, +r2_le: {Nat.is_le(r2, bp) == True{} : Bool}, +eq: {Nat.add(Nat.mul(q1, 1n+bp), r1) == Nat.add(Nat.mul(q2, 1n+bp), r2) : Nat}) -> {r1 == r2 : Nat}:
  +qe = divmod_unique_q(q1, q2, r1, r2, bp, r1_le, r2_le, eq)
  +e1 = Equal.trans(Nat, Nat.add(Nat.mul(q1, 1n+bp), r1), Nat.add(Nat.mul(q2, 1n+bp), r2), Nat.add(Nat.mul(q1, 1n+bp), r2), eq, Equal.cong(Nat, Nat, q => Nat.add(Nat.mul(q, 1n+bp), r2), q2, q1, Equal.sym(Nat, q1, q2, qe)))
  add_cancel_l(Nat.mul(q1, 1n+bp), r1, r2, e1)

def div_of_spec(+n: Nat, +q: Nat, +r: Nat, +bp: Nat, r_le: {Nat.is_le(r, bp) == True{} : Bool}, eq: {Nat.add(Nat.mul(q, 1n+bp), r) == n : Nat}) -> {Nat.div(n, 1n+bp) == q : Nat}:
  divmod_unique_q(Nat.div(n, 1n+bp), q, Nat.mod(n, 1n+bp), r, bp, A.mod_le_pred(n, bp), r_le, Equal.trans(Nat, Nat.add(Nat.mul(Nat.div(n, 1n+bp), 1n+bp), Nat.mod(n, 1n+bp)), n, Nat.add(Nat.mul(q, 1n+bp), r), A.divmod_spec(n, bp), Equal.sym(Nat, Nat.add(Nat.mul(q, 1n+bp), r), n, eq)))

def mod_of_spec(+n: Nat, +q: Nat, +r: Nat, +bp: Nat, r_le: {Nat.is_le(r, bp) == True{} : Bool}, eq: {Nat.add(Nat.mul(q, 1n+bp), r) == n : Nat}) -> {Nat.mod(n, 1n+bp) == r : Nat}:
  divmod_unique_r(Nat.div(n, 1n+bp), q, Nat.mod(n, 1n+bp), r, bp, A.mod_le_pred(n, bp), r_le, Equal.trans(Nat, Nat.add(Nat.mul(Nat.div(n, 1n+bp), 1n+bp), Nat.mod(n, 1n+bp)), n, Nat.add(Nat.mul(q, 1n+bp), r), A.divmod_spec(n, bp), Equal.sym(Nat, Nat.add(Nat.mul(q, 1n+bp), r), n, eq)))

def mod_of_le_pred(+a: Nat, +bp: Nat, le: {Nat.is_le(a, bp) == True{} : Bool}) -> {Nat.mod(a, 1n+bp) == a : Nat}:
  mod_of_spec(a, 0n, a, bp, le, {==})

def div_add_mul_l(+k: Nat, +a: Nat, +bp: Nat) -> {Nat.div(Nat.add(Nat.mul(k, 1n+bp), a), 1n+bp) == Nat.add(k, Nat.div(a, 1n+bp)) : Nat}:
  +qa = Nat.div(a, 1n+bp)
  +ra = Nat.mod(a, 1n+bp)
  +eq1 = Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(k, qa), 1n+bp), ra), Nat.add(Nat.add(Nat.mul(k, 1n+bp), Nat.mul(qa, 1n+bp)), ra), Nat.add(Nat.mul(k, 1n+bp), Nat.add(Nat.mul(qa, 1n+bp), ra)), Equal.cong(Nat, Nat, x => Nat.add(x, ra), Nat.mul(Nat.add(k, qa), 1n+bp), Nat.add(Nat.mul(k, 1n+bp), Nat.mul(qa, 1n+bp)), A.mul_add_distr_r(k, qa, 1n+bp)), N.add_assoc(Nat.mul(k, 1n+bp), Nat.mul(qa, 1n+bp), ra))
  +eq2 = Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(k, qa), 1n+bp), ra), Nat.add(Nat.mul(k, 1n+bp), Nat.add(Nat.mul(qa, 1n+bp), ra)), Nat.add(Nat.mul(k, 1n+bp), a), eq1, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(k, 1n+bp), x), Nat.add(Nat.mul(qa, 1n+bp), ra), a, A.divmod_spec(a, bp)))
  div_of_spec(Nat.add(Nat.mul(k, 1n+bp), a), Nat.add(k, qa), ra, bp, A.mod_le_pred(a, bp), eq2)

def mod_add_mul_l(+k: Nat, +a: Nat, +bp: Nat) -> {Nat.mod(Nat.add(Nat.mul(k, 1n+bp), a), 1n+bp) == Nat.mod(a, 1n+bp) : Nat}:
  +qa = Nat.div(a, 1n+bp)
  +ra = Nat.mod(a, 1n+bp)
  +eq1 = Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(k, qa), 1n+bp), ra), Nat.add(Nat.add(Nat.mul(k, 1n+bp), Nat.mul(qa, 1n+bp)), ra), Nat.add(Nat.mul(k, 1n+bp), Nat.add(Nat.mul(qa, 1n+bp), ra)), Equal.cong(Nat, Nat, x => Nat.add(x, ra), Nat.mul(Nat.add(k, qa), 1n+bp), Nat.add(Nat.mul(k, 1n+bp), Nat.mul(qa, 1n+bp)), A.mul_add_distr_r(k, qa, 1n+bp)), N.add_assoc(Nat.mul(k, 1n+bp), Nat.mul(qa, 1n+bp), ra))
  +eq2 = Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(k, qa), 1n+bp), ra), Nat.add(Nat.mul(k, 1n+bp), Nat.add(Nat.mul(qa, 1n+bp), ra)), Nat.add(Nat.mul(k, 1n+bp), a), eq1, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(k, 1n+bp), x), Nat.add(Nat.mul(qa, 1n+bp), ra), a, A.divmod_spec(a, bp)))
  mod_of_spec(Nat.add(Nat.mul(k, 1n+bp), a), Nat.add(k, qa), ra, bp, A.mod_le_pred(a, bp), eq2)

# =============================================================================
# 1. Proofs for Laws 1-6 (Signed Euclidean floor_div vs trunc_div & DP)
# =============================================================================

def norm_pos(+m: Nat) -> {M.SInt.norm(M.Pos{}, m) == M.SInt{M.Pos{}, m} : M.SInt}:
  match m:
    case 0n:
      {==}
    case 1n+mp:
      {==}

def sint_add_norm_zero_r(+s: M.Sign, +m: Nat) -> {M.SInt.add(M.SInt.norm(s, m), M.SInt{M.Pos{}, 0n}) == M.SInt.norm(s, m) : M.SInt}:
  match s m:
    case M.Pos{} 0n:
      {==}
    case M.Neg{} 0n:
      {==}
    case M.Pos{} 1n+mp:
      %N.add_zero(mp) : {M.SInt{M.Pos{}, 1n+Nat.add(mp, 0n)} == M.SInt{M.Pos{}, 1n+_} : M.SInt}
      {==}
    case M.Neg{} 1n+mp:
      {==}

def sint_mul_norm(+s: M.Sign, +m: Nat, +k: Nat) -> {M.SInt.mul_nat(M.SInt.norm(s, m), k) == M.SInt.norm(s, Nat.mul(m, k)) : M.SInt}:
  match m:
    case 0n:
      {==}
    case 1n+mp:
      {==}

# Law 1 helper for Neg case matching on r = Nat.mod(m, 1+bp).
def law1_neg_go(+m: Nat, +bp: Nat, +r: Nat, +er: {Nat.mod(m, 1n+bp) == r : Nat}) -> {M.SInt.add(M.SInt.mul_nat(M.SInt.floor_div.neg(Nat.div(m, 1n+bp), r), 1n+bp), M.SInt{M.Pos{}, M.SInt.floor_rem.neg(1n+bp, r)}) == M.SInt.norm(M.Neg{}, m) : M.SInt}:
  match r:
    case 0n:
      +q = Nat.div(m, 1n+bp)
      +qm_eq_m = Equal.trans(Nat, Nat.mul(q, 1n+bp), Nat.add(Nat.mul(q, 1n+bp), 0n), m, Equal.sym(Nat, Nat.add(Nat.mul(q, 1n+bp), 0n), Nat.mul(q, 1n+bp), N.add_zero(Nat.mul(q, 1n+bp))), Equal.trans(Nat, Nat.add(Nat.mul(q, 1n+bp), 0n), Nat.add(Nat.mul(q, 1n+bp), Nat.mod(m, 1n+bp)), m, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 1n+bp), x), 0n, Nat.mod(m, 1n+bp), Equal.sym(Nat, Nat.mod(m, 1n+bp), 0n, er)), A.divmod_spec(m, bp)))
      %Equal.sym(M.SInt, M.SInt.mul_nat(M.SInt.norm(M.Neg{}, q), 1n+bp), M.SInt.norm(M.Neg{}, Nat.mul(q, 1n+bp)), sint_mul_norm(M.Neg{}, q, 1n+bp)) : {M.SInt.add(_, M.SInt{M.Pos{}, 0n}) == M.SInt.norm(M.Neg{}, m) : M.SInt}
      %Equal.sym(M.SInt, M.SInt.add(M.SInt.norm(M.Neg{}, Nat.mul(q, 1n+bp)), M.SInt{M.Pos{}, 0n}), M.SInt.norm(M.Neg{}, Nat.mul(q, 1n+bp)), sint_add_norm_zero_r(M.Neg{}, Nat.mul(q, 1n+bp))) : {_ == M.SInt.norm(M.Neg{}, m) : M.SInt}
      Equal.cong(Nat, M.SInt, x => M.SInt.norm(M.Neg{}, x), Nat.mul(q, 1n+bp), m, qm_eq_m)
    case 1n+rp:
      +q = Nat.div(m, 1n+bp)
      +rem = Nat.sub(bp, rp)
      +big = Nat.add(1n+bp, Nat.mul(q, 1n+bp))
      +rem_le_bp = sub_le_l(bp, rp)
      +rem_lt_b = succ_le_to_lt(rem, 1n+bp, rem_le_bp)
      +rem_lt_big = lt_le_trans(rem, 1n+bp, big, rem_lt_b, A.le_add_r(1n+bp, Nat.mul(q, 1n+bp)))
      +ge_f = A.lt_to_ge_false(rem, big, rem_lt_big)
      +r_le_bp = Equal.trans(Bool, Nat.is_le(1n+rp, bp), Nat.is_le(Nat.mod(m, 1n+bp), bp), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bp), 1n+rp, Nat.mod(m, 1n+bp), Equal.sym(Nat, Nat.mod(m, 1n+bp), 1n+rp, er)), A.mod_le_pred(m, bp))
      +r_le_b = A.le_trans(1n+rp, bp, 1n+bp, r_le_bp, A.le_succ(bp))
      +b_eq = Equal.sym(Nat, Nat.add(1n+rp, rem), 1n+bp, add_sub_cancel_l(1n+bp, 1n+rp, r_le_b))
      +m_eq = Equal.trans(Nat, Nat.add(Nat.mul(q, 1n+bp), 1n+rp), Nat.add(Nat.mul(q, 1n+bp), Nat.mod(m, 1n+bp)), m, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 1n+bp), x), 1n+rp, Nat.mod(m, 1n+bp), Equal.sym(Nat, Nat.mod(m, 1n+bp), 1n+rp, er)), A.divmod_spec(m, bp))
      # big == (1+rp + rem) + q*(1+bp) == (q*(1+bp) + (1+rp)) + rem == m + rem
      +big_eq1 = Equal.cong(Nat, Nat, x => Nat.add(x, Nat.mul(q, 1n+bp)), 1n+bp, Nat.add(1n+rp, rem), b_eq)
      +big_eq2 = Equal.trans(Nat, big, Nat.add(Nat.add(1n+rp, rem), Nat.mul(q, 1n+bp)), Nat.add(Nat.mul(q, 1n+bp), Nat.add(1n+rp, rem)), big_eq1, N.add_comm(Nat.add(1n+rp, rem), Nat.mul(q, 1n+bp)))
      +big_eq3 = Equal.trans(Nat, big, Nat.add(Nat.mul(q, 1n+bp), Nat.add(1n+rp, rem)), Nat.add(Nat.add(Nat.mul(q, 1n+bp), 1n+rp), rem), big_eq2, Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(q, 1n+bp), 1n+rp), rem), Nat.add(Nat.mul(q, 1n+bp), Nat.add(1n+rp, rem)), N.add_assoc(Nat.mul(q, 1n+bp), 1n+rp, rem)))
      +big_eq_m_rem = Equal.trans(Nat, big, Nat.add(Nat.add(Nat.mul(q, 1n+bp), 1n+rp), rem), Nat.add(m, rem), big_eq3, Equal.cong(Nat, Nat, x => Nat.add(x, rem), Nat.add(Nat.mul(q, 1n+bp), 1n+rp), m, m_eq))
      +sub_eq_m = Equal.trans(Nat, Nat.sub(big, rem), Nat.sub(Nat.add(m, rem), rem), m, Equal.cong(Nat, Nat, x => Nat.sub(x, rem), big, Nat.add(m, rem), big_eq_m_rem), sub_add_cancel_r(m, rem))
      %Equal.sym(Bool, Nat.is_ge(rem, big), False{}, ge_f) : {M.SInt.sub_nat.go(_, rem, big) == M.SInt.norm(M.Neg{}, m) : M.SInt}
      Equal.cong(Nat, M.SInt, x => M.SInt.norm(M.Neg{}, x), Nat.sub(big, rem), m, sub_eq_m)

def Laws.floor_div_euclidean_identity(s, m, bp):
  match s:
    case M.Pos{}:
      %Equal.sym(M.SInt, M.SInt.norm(M.Pos{}, Nat.mul(Nat.div(m, 1n+bp), 1n+bp)), M.SInt{M.Pos{}, Nat.mul(Nat.div(m, 1n+bp), 1n+bp)}, norm_pos(Nat.mul(Nat.div(m, 1n+bp), 1n+bp))) : {M.SInt.add(_, M.SInt{M.Pos{}, Nat.mod(m, 1n+bp)}) == M.SInt.norm(M.Pos{}, m) : M.SInt}
      %A.divmod_spec(m, bp) : {M.SInt{M.Pos{}, Nat.add(Nat.mul(Nat.div(m, 1n+bp), 1n+bp), Nat.mod(m, 1n+bp))} == M.SInt.norm(M.Pos{}, _) : M.SInt}
      Equal.sym(M.SInt, M.SInt.norm(M.Pos{}, Nat.add(Nat.mul(Nat.div(m, 1n+bp), 1n+bp), Nat.mod(m, 1n+bp))), M.SInt{M.Pos{}, Nat.add(Nat.mul(Nat.div(m, 1n+bp), 1n+bp), Nat.mod(m, 1n+bp))}, norm_pos(Nat.add(Nat.mul(Nat.div(m, 1n+bp), 1n+bp), Nat.mod(m, 1n+bp))))
    case M.Neg{}:
      law1_neg_go(m, bp, Nat.mod(m, 1n+bp), {==})

# Law 2: floor_rem_in_range
def law2_neg_go(+bp: Nat, +r: Nat) -> {Nat.is_lt(M.SInt.floor_rem.neg(1n+bp, r), 1n+bp) == True{} : Bool}:
  match r:
    case 0n:
      {==}
    case 1n+rp:
      %Equal.sym(Bool, Nat.is_lt(Nat.sub(bp, rp), 1n+bp), Nat.is_le(Nat.sub(bp, rp), bp), lt_iff_le_pred(Nat.sub(bp, rp), bp)) : {_ == True{} : Bool}
      sub_le_l(bp, rp)

def Laws.floor_rem_in_range(s, m, bp):
  match s:
    case M.Pos{}:
      %Equal.sym(Bool, Nat.is_lt(Nat.mod(m, 1n+bp), 1n+bp), Nat.is_le(Nat.mod(m, 1n+bp), bp), lt_iff_le_pred(Nat.mod(m, 1n+bp), bp)) : {_ == True{} : Bool}
      A.mod_le_pred(m, bp)
    case M.Neg{}:
      law2_neg_go(bp, Nat.mod(m, 1n+bp))

# Law 3: floor_div_strictly_below_trunc_on_neg_rem
def add_neg_one(+q: Nat) -> {M.SInt{M.Neg{}, 1n+q} == M.SInt.add(M.SInt.norm(M.Neg{}, q), M.SInt{M.Neg{}, 1n}) : M.SInt}:
  match q:
    case 0n:
      {==}
    case 1n+qp:
      %Equal.sym(Nat, Nat.add(qp, 1n), 1n+Nat.add(qp, 0n), N.add_succ(qp, 0n)) : {M.SInt{M.Neg{}, 2n+qp} == M.SInt{M.Neg{}, 1n+_} : M.SInt}
      %Equal.sym(Nat, Nat.add(qp, 0n), qp, N.add_zero(qp)) : {M.SInt{M.Neg{}, 2n+qp} == M.SInt{M.Neg{}, 2n+_} : M.SInt}
      {==}

def law3_go(+q: Nat, +r: Nat, nz: {Nat.is_gt(r, 0n) == True{} : Bool}) -> {M.SInt.floor_div.neg(q, r) == M.SInt.add(M.SInt.norm(M.Neg{}, q), M.SInt{M.Neg{}, 1n}) : M.SInt}:
  match r:
    case 0n:
      Empty.absurd({M.SInt.norm(M.Neg{}, q) == M.SInt.add(M.SInt.norm(M.Neg{}, q), M.SInt{M.Neg{}, 1n}) : M.SInt}, N.false_is_not_true(nz))
    case 1n+rp:
      add_neg_one(q)

def Laws.floor_div_strictly_below_trunc_on_neg_rem(m, bp, rem_nz):
  law3_go(Nat.div(m, 1n+bp), Nat.mod(m, 1n+bp), rem_nz)

# Law 4: floor_div_eq_trunc_when_nonneg_or_exact
def law4_neg_go(+q: Nat, +r: Nat, z: {Nat.is_eq(r, 0n) == True{} : Bool}) -> {M.SInt.floor_div.neg(q, r) == M.SInt.norm(M.Neg{}, q) : M.SInt}:
  match r:
    case 0n:
      {==}
    case 1n+rp:
      Empty.absurd({M.SInt{M.Neg{}, 1n+q} == M.SInt.norm(M.Neg{}, q) : M.SInt}, N.false_is_not_true(z))

def Laws.floor_div_eq_trunc_when_nonneg_or_exact(s, m, bp, ok):
  match s:
    case M.Pos{}:
      Equal.sym(M.SInt, M.SInt.norm(M.Pos{}, Nat.div(m, 1n+bp)), M.SInt{M.Pos{}, Nat.div(m, 1n+bp)}, norm_pos(Nat.div(m, 1n+bp)))
    case M.Neg{}:
      law4_neg_go(Nat.div(m, 1n+bp), Nat.mod(m, 1n+bp), ok)

# SInt ordering & monotonicity helpers for Laws 5-6
def sint_le_refl(+a: M.SInt) -> {M.SInt.is_le(a, a) == True{} : Bool}:
  match a:
    case M.SInt{M.Pos{}, x}:
      A.le_refl(x)
    case M.SInt{M.Neg{}, x}:
      A.le_refl(x)

def sint_le_trans(+a: M.SInt, +b: M.SInt, +c: M.SInt, +ab: {M.SInt.is_le(a, b) == True{} : Bool}, +bc: {M.SInt.is_le(b, c) == True{} : Bool}) -> {M.SInt.is_le(a, c) == True{} : Bool}:
  match a b c:
    case M.SInt{M.Pos{}, x} M.SInt{M.Pos{}, y} M.SInt{M.Pos{}, z}:
      A.le_trans(x, y, z, ab, bc)
    case M.SInt{M.Pos{}, x} M.SInt{M.Pos{}, y} M.SInt{M.Neg{}, z}:
      +yz0 = and_true_l(Nat.is_eq(y, 0n), Nat.is_eq(z, 0n), bc)
      +z0 = and_true_r(Nat.is_eq(y, 0n), Nat.is_eq(z, 0n), bc)
      +y_eq_0 = N.is_eq_sound(y, 0n, yz0)
      +x_le_0 = Equal.trans(Bool, Nat.is_le(x, 0n), Nat.is_le(x, y), True{}, Equal.cong(Nat, Bool, w => Nat.is_le(x, w), 0n, y, Equal.sym(Nat, y, 0n, y_eq_0)), ab)
      +x_eq_0 = A.le_antisym(x, 0n, x_le_0, A.le_zero(x))
      and_intro(Nat.is_eq(x, 0n), Nat.is_eq(z, 0n), Equal.cong(Nat, Bool, w => Nat.is_eq(w, 0n), x, 0n, x_eq_0), z0)
    case M.SInt{M.Pos{}, x} M.SInt{M.Neg{}, y} M.SInt{M.Pos{}, z}:
      +x0 = and_true_l(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +x_eq_0 = N.is_eq_sound(x, 0n, x0)
      %Equal.sym(Nat, x, 0n, x_eq_0) : {Nat.is_le(_, z) == True{} : Bool}
      A.le_zero(z)
    case M.SInt{M.Pos{}, x} M.SInt{M.Neg{}, y} M.SInt{M.Neg{}, z}:
      +x0 = and_true_l(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +y0 = and_true_r(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +y_eq_0 = N.is_eq_sound(y, 0n, y0)
      +z_le_0 = Equal.trans(Bool, Nat.is_le(z, 0n), Nat.is_le(z, y), True{}, Equal.cong(Nat, Bool, w => Nat.is_le(z, w), 0n, y, Equal.sym(Nat, y, 0n, y_eq_0)), bc)
      +z_eq_0 = A.le_antisym(z, 0n, z_le_0, A.le_zero(z))
      and_intro(Nat.is_eq(x, 0n), Nat.is_eq(z, 0n), x0, Equal.cong(Nat, Bool, w => Nat.is_eq(w, 0n), z, 0n, z_eq_0))
    case M.SInt{M.Neg{}, x} _ M.SInt{M.Pos{}, z}:
      {==}
    case M.SInt{M.Neg{}, x} M.SInt{M.Pos{}, y} M.SInt{M.Neg{}, z}:
      +z0 = and_true_r(Nat.is_eq(y, 0n), Nat.is_eq(z, 0n), bc)
      +z_eq_0 = N.is_eq_sound(z, 0n, z0)
      %Equal.sym(Nat, z, 0n, z_eq_0) : {Nat.is_le(_, x) == True{} : Bool}
      A.le_zero(x)
    case M.SInt{M.Neg{}, x} M.SInt{M.Neg{}, y} M.SInt{M.Neg{}, z}:
      A.le_trans(z, y, x, bc, ab)

def sint_le_total_false(+a: M.SInt, +b: M.SInt, f: {M.SInt.is_le(a, b) == False{} : Bool}) -> {M.SInt.is_le(b, a) == True{} : Bool}:
  match a b:
    case M.SInt{M.Pos{}, x} M.SInt{M.Pos{}, y}:
      A.le_trans(y, 1n+y, x, A.le_succ(y), A.le_false_to_succ_le(x, y, f))
    case M.SInt{M.Neg{}, x} M.SInt{M.Pos{}, y}:
      Empty.absurd({Bool.and(Nat.is_eq(y, 0n), Nat.is_eq(x, 0n)) == True{} : Bool}, A.true_is_not_false(f))
    case M.SInt{M.Pos{}, x} M.SInt{M.Neg{}, y}:
      {==}
    case M.SInt{M.Neg{}, x} M.SInt{M.Neg{}, y}:
      A.le_trans(x, 1n+x, y, A.le_succ(x), A.le_false_to_succ_le(y, x, f))

def sint_min_mono_l_go(+ac_b: Bool, +bc_b: Bool, +a: M.SInt, +b: M.SInt, +c: M.SInt, ab: {M.SInt.is_le(a, b) == True{} : Bool}, eac: {M.SInt.is_le(a, c) == ac_b : Bool}, ebc: {M.SInt.is_le(b, c) == bc_b : Bool}) -> {M.SInt.is_le(Bool.pick(M.SInt, ac_b, a, c), Bool.pick(M.SInt, bc_b, b, c)) == True{} : Bool}:
  match ac_b bc_b:
    case True{} True{}:
      ab
    case True{} False{}:
      eac
    case False{} True{}:
      +c_le_a = sint_le_total_false(a, c, eac)
      sint_le_trans(c, a, b, c_le_a, ab)
    case False{} False{}:
      sint_le_refl(c)

def sint_min_mono_l(+a: M.SInt, +b: M.SInt, +c: M.SInt, ab: {M.SInt.is_le(a, b) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.min(a, c), M.SInt.min(b, c)) == True{} : Bool}:
  sint_min_mono_l_go(M.SInt.is_le(a, c), M.SInt.is_le(b, c), a, b, c, ab, {==}, {==})

def sint_max_mono_l_go(+ac_b: Bool, +bc_b: Bool, +a: M.SInt, +b: M.SInt, +c: M.SInt, ab: {M.SInt.is_le(a, b) == True{} : Bool}, eac: {M.SInt.is_le(a, c) == ac_b : Bool}, ebc: {M.SInt.is_le(b, c) == bc_b : Bool}) -> {M.SInt.is_le(Bool.pick(M.SInt, ac_b, c, a), Bool.pick(M.SInt, bc_b, c, b)) == True{} : Bool}:
  match ac_b bc_b:
    case True{} True{}:
      sint_le_refl(c)
    case True{} False{}:
      sint_le_total_false(b, c, ebc)
    case False{} True{}:
      sint_le_trans(a, b, c, ab, ebc)
    case False{} False{}:
      ab

def sint_max_mono_l(+a: M.SInt, +b: M.SInt, +c: M.SInt, ab: {M.SInt.is_le(a, b) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.max(a, c), M.SInt.max(b, c)) == True{} : Bool}:
  sint_max_mono_l_go(M.SInt.is_le(a, c), M.SInt.is_le(b, c), a, b, c, ab, {==}, {==})

def sint_clamp_mono(+a: M.SInt, +b: M.SInt, ab: {M.SInt.is_le(a, b) == True{} : Bool}) -> {Nat.is_le(M.SInt.clamp_nat(a), M.SInt.clamp_nat(b)) == True{} : Bool}:
  match a b:
    case M.SInt{M.Pos{}, x} M.SInt{M.Pos{}, y}:
      ab
    case M.SInt{M.Pos{}, x} M.SInt{M.Neg{}, y}:
      +x0 = and_true_l(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +x_eq_0 = N.is_eq_sound(x, 0n, x0)
      %Equal.sym(Nat, x, 0n, x_eq_0) : {Nat.is_le(_, 0n) == True{} : Bool}
      {==}
    case M.SInt{M.Neg{}, x} M.SInt{M.Pos{}, y}:
      A.le_zero(y)
    case M.SInt{M.Neg{}, x} M.SInt{M.Neg{}, y}:
      {==}

def sint_norm_neg_le_pos(+a: Nat, +b: Nat) -> {M.SInt.is_le(M.SInt.norm(M.Neg{}, a), M.SInt{M.Pos{}, b}) == True{} : Bool}:
  match a:
    case 0n:
      A.le_zero(b)
    case 1n+ap:
      {==}

def sint_norm_neg_mono(+a: Nat, +b: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.norm(M.Neg{}, b), M.SInt.norm(M.Neg{}, a)) == True{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp:
      ab

def sub_mono_l(+a: Nat, +b: Nat, +c: Nat, ab: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.is_le(Nat.sub(a, c), Nat.sub(b, c)) == True{} : Bool}:
  match a b c:
    case _ _ 0n:
      %Equal.sym(Nat, Nat.sub(a, 0n), a, A.sub_zero(a)) : {Nat.is_le(_, Nat.sub(b, 0n)) == True{} : Bool}
      %Equal.sym(Nat, Nat.sub(b, 0n), b, A.sub_zero(b)) : {Nat.is_le(a, _) == True{} : Bool}
      ab
    case 0n _ 1n+cp:
      A.le_zero(Nat.sub(b, 1n+cp))
    case 1n+ap 0n 1n+cp:
      Empty.absurd({Nat.is_le(Nat.sub(ap, cp), 0n) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 1n+cp:
      sub_mono_l(ap, bp, cp, ab)

def sint_sub_nat_le_add_go(+ge: Bool, +c: Nat, +x: Nat, +y: Nat) -> {M.SInt.is_le(M.SInt.sub_nat.go(ge, c, x), M.SInt{M.Pos{}, Nat.add(c, y)}) == True{} : Bool}:
  match ge:
    case True{}:
      A.le_trans(Nat.sub(c, x), c, Nat.add(c, y), sub_le_l(c, x), A.le_add_r(c, y))
    case False{}:
      sint_norm_neg_le_pos(Nat.sub(x, c), Nat.add(c, y))

def sint_sub_nat_le_add(+c: Nat, +x: Nat, +y: Nat) -> {M.SInt.is_le(M.SInt.sub_nat(c, x), M.SInt{M.Pos{}, Nat.add(c, y)}) == True{} : Bool}:
  sint_sub_nat_le_add_go(Nat.is_ge(c, x), c, x, y)

def sint_sub_nat_anti_r_go(+gex: Bool, +gey: Bool, +c: Nat, +y: Nat, +x: Nat, yx: {Nat.is_le(y, x) == True{} : Bool}, ex: {Nat.is_ge(c, x) == gex : Bool}, ey: {Nat.is_ge(c, y) == gey : Bool}) -> {M.SInt.is_le(M.SInt.sub_nat.go(gex, c, x), M.SInt.sub_nat.go(gey, c, y)) == True{} : Bool}:
  match gex gey:
    case True{} True{}:
      A.le_sub_anti(c, y, x, yx)
    case True{} False{}:
      +x_le_c = Equal.trans(Bool, Nat.is_le(x, c), Nat.is_ge(c, x), True{}, Equal.sym(Bool, Nat.is_ge(c, x), Nat.is_le(x, c), A.cmp_swap_le_ge(c, x)), ex)
      +y_le_c = A.le_trans(y, x, c, yx, x_le_c)
      +gey_t = Equal.trans(Bool, Nat.is_ge(c, y), Nat.is_le(y, c), True{}, A.cmp_swap_le_ge(c, y), y_le_c)
      Empty.absurd({M.SInt.is_le(M.SInt{M.Pos{}, Nat.sub(c, x)}, M.SInt.norm(M.Neg{}, Nat.sub(y, c))) == True{} : Bool}, A.true_is_not_false(Equal.trans(Bool, True{}, Nat.is_ge(c, y), False{}, Equal.sym(Bool, Nat.is_ge(c, y), True{}, gey_t), ey)))
    case False{} True{}:
      sint_norm_neg_le_pos(Nat.sub(x, c), Nat.sub(c, y))
    case False{} False{}:
      sint_norm_neg_mono(Nat.sub(y, c), Nat.sub(x, c), sub_mono_l(y, x, c, yx))

def sint_sub_nat_anti_r(+c: Nat, +y: Nat, +x: Nat, yx: {Nat.is_le(y, x) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.sub_nat(c, x), M.SInt.sub_nat(c, y)) == True{} : Bool}:
  sint_sub_nat_anti_r_go(Nat.is_ge(c, x), Nat.is_ge(c, y), c, y, x, yx, {==}, {==})

def sint_add_pos_mono_r(+c: Nat, +a: M.SInt, +b: M.SInt, +ab: {M.SInt.is_le(a, b) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.add(M.SInt{M.Pos{}, c}, a), M.SInt.add(M.SInt{M.Pos{}, c}, b)) == True{} : Bool}:
  match a b:
    case M.SInt{M.Pos{}, x} M.SInt{M.Pos{}, y}:
      A.le_add_mono(c, c, x, y, A.le_refl(c), ab)
    case M.SInt{M.Pos{}, x} M.SInt{M.Neg{}, y}:
      +x0 = and_true_l(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +y0 = and_true_r(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +x_eq_0 = N.is_eq_sound(x, 0n, x0)
      +y_eq_0 = N.is_eq_sound(y, 0n, y0)
      %Equal.sym(Nat, x, 0n, x_eq_0) : {M.SInt.is_le(M.SInt{M.Pos{}, Nat.add(c, _)}, M.SInt.sub_nat(c, y)) == True{} : Bool}
      %Equal.sym(Nat, y, 0n, y_eq_0) : {M.SInt.is_le(M.SInt{M.Pos{}, Nat.add(c, 0n)}, M.SInt.sub_nat(c, _)) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_ge(c, 0n), True{}, Equal.trans(Bool, Nat.is_ge(c, 0n), Nat.is_le(0n, c), True{}, A.cmp_swap_le_ge(c, 0n), A.le_zero(c))) : {M.SInt.is_le(M.SInt{M.Pos{}, Nat.add(c, 0n)}, M.SInt.sub_nat.go(_, c, 0n)) == True{} : Bool}
      %Equal.sym(Nat, Nat.add(c, 0n), c, N.add_zero(c)) : {Nat.is_le(_, Nat.sub(c, 0n)) == True{} : Bool}
      %Equal.sym(Nat, Nat.sub(c, 0n), c, A.sub_zero(c)) : {Nat.is_le(c, _) == True{} : Bool}
      A.le_refl(c)
    case M.SInt{M.Neg{}, x} M.SInt{M.Pos{}, y}:
      sint_sub_nat_le_add(c, x, y)
    case M.SInt{M.Neg{}, x} M.SInt{M.Neg{}, y}:
      sint_sub_nat_anti_r(c, y, x, ab)

# Exact closed form for negative floor_div:
# floor_div(Neg{m}, 1+bp) == SInt.norm(Neg{}, Nat.div(Nat.add(m, bp), 1+bp)).
def floor_div_neg_is_div_ceil_go(+m: Nat, +bp: Nat, +r: Nat, +er: {Nat.mod(m, 1n+bp) == r : Nat}) -> {M.SInt.floor_div.neg(Nat.div(m, 1n+bp), r) == M.SInt.norm(M.Neg{}, Nat.div(Nat.add(m, bp), 1n+bp)) : M.SInt}:
  match r:
    case 0n:
      +q = Nat.div(m, 1n+bp)
      +m_eq = Equal.trans(Nat, Nat.mul(q, 1n+bp), Nat.add(Nat.mul(q, 1n+bp), 0n), m, Equal.sym(Nat, Nat.add(Nat.mul(q, 1n+bp), 0n), Nat.mul(q, 1n+bp), N.add_zero(Nat.mul(q, 1n+bp))), Equal.trans(Nat, Nat.add(Nat.mul(q, 1n+bp), 0n), Nat.add(Nat.mul(q, 1n+bp), Nat.mod(m, 1n+bp)), m, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 1n+bp), x), 0n, Nat.mod(m, 1n+bp), Equal.sym(Nat, Nat.mod(m, 1n+bp), 0n, er)), A.divmod_spec(m, bp)))
      +eq_mb = Equal.cong(Nat, Nat, x => Nat.add(x, bp), Nat.mul(q, 1n+bp), m, m_eq)
      +div_eq = div_of_spec(Nat.add(m, bp), q, bp, bp, A.le_refl(bp), eq_mb)
      Equal.cong(Nat, M.SInt, x => M.SInt.norm(M.Neg{}, x), q, Nat.div(Nat.add(m, bp), 1n+bp), Equal.sym(Nat, Nat.div(Nat.add(m, bp), 1n+bp), q, div_eq))
    case 1n+rp:
      +q = Nat.div(m, 1n+bp)
      +r_le_bp = Equal.trans(Bool, Nat.is_le(1n+rp, bp), Nat.is_le(Nat.mod(m, 1n+bp), bp), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bp), 1n+rp, Nat.mod(m, 1n+bp), Equal.sym(Nat, Nat.mod(m, 1n+bp), 1n+rp, er)), A.mod_le_pred(m, bp))
      +rp_le_bp = A.le_trans(rp, 1n+rp, bp, A.le_succ(rp), r_le_bp)
      # (1+q)*(1+bp) + rp == (1+bp) + q*(1+bp) + rp == q*(1+bp) + (1+rp + bp) == (q*(1+bp) + 1+rp) + bp == m + bp
      +m_eq = Equal.trans(Nat, Nat.add(Nat.mul(q, 1n+bp), 1n+rp), Nat.add(Nat.mul(q, 1n+bp), Nat.mod(m, 1n+bp)), m, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 1n+bp), x), 1n+rp, Nat.mod(m, 1n+bp), Equal.sym(Nat, Nat.mod(m, 1n+bp), 1n+rp, er)), A.divmod_spec(m, bp))
      +e1 = N.add_assoc(1n+bp, Nat.mul(q, 1n+bp), rp)
      +e2 = Equal.cong(Nat, Nat, x => Nat.add(1n+bp, x), Nat.add(Nat.mul(q, 1n+bp), rp), Nat.add(rp, Nat.mul(q, 1n+bp)), N.add_comm(Nat.mul(q, 1n+bp), rp))
      +e3 = Equal.sym(Nat, Nat.add(Nat.add(1n+bp, rp), Nat.mul(q, 1n+bp)), Nat.add(1n+bp, Nat.add(rp, Nat.mul(q, 1n+bp))), N.add_assoc(1n+bp, rp, Nat.mul(q, 1n+bp)))
      +e4 = Equal.cong(Nat, Nat, x => Nat.add(x, Nat.mul(q, 1n+bp)), Nat.add(1n+bp, rp), Nat.add(1n+rp, bp), Equal.trans(Nat, Nat.add(1n+bp, rp), Nat.add(bp, 1n+rp), Nat.add(1n+rp, bp), A.add_succ_shift(bp, rp), N.add_comm(bp, 1n+rp)))
      +e5 = N.add_comm(Nat.add(1n+rp, bp), Nat.mul(q, 1n+bp))
      +e6 = Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(q, 1n+bp), 1n+rp), bp), Nat.add(Nat.mul(q, 1n+bp), Nat.add(1n+rp, bp)), N.add_assoc(Nat.mul(q, 1n+bp), 1n+rp, bp))
      +e7 = Equal.cong(Nat, Nat, x => Nat.add(x, bp), Nat.add(Nat.mul(q, 1n+bp), 1n+rp), m, m_eq)
      +spec = Equal.trans(Nat, Nat.add(Nat.mul(1n+q, 1n+bp), rp), Nat.add(1n+bp, Nat.add(Nat.mul(q, 1n+bp), rp)), Nat.add(m, bp), e1, Equal.trans(Nat, Nat.add(1n+bp, Nat.add(Nat.mul(q, 1n+bp), rp)), Nat.add(1n+bp, Nat.add(rp, Nat.mul(q, 1n+bp))), Nat.add(m, bp), e2, Equal.trans(Nat, Nat.add(1n+bp, Nat.add(rp, Nat.mul(q, 1n+bp))), Nat.add(Nat.add(1n+bp, rp), Nat.mul(q, 1n+bp)), Nat.add(m, bp), e3, Equal.trans(Nat, Nat.add(Nat.add(1n+bp, rp), Nat.mul(q, 1n+bp)), Nat.add(Nat.add(1n+rp, bp), Nat.mul(q, 1n+bp)), Nat.add(m, bp), e4, Equal.trans(Nat, Nat.add(Nat.add(1n+rp, bp), Nat.mul(q, 1n+bp)), Nat.add(Nat.mul(q, 1n+bp), Nat.add(1n+rp, bp)), Nat.add(m, bp), e5, Equal.trans(Nat, Nat.add(Nat.mul(q, 1n+bp), Nat.add(1n+rp, bp)), Nat.add(Nat.add(Nat.mul(q, 1n+bp), 1n+rp), bp), Nat.add(m, bp), e6, e7))))))
      +div_eq = div_of_spec(Nat.add(m, bp), 1n+q, rp, bp, rp_le_bp, spec)
      Equal.cong(Nat, M.SInt, x => M.SInt.norm(M.Neg{}, x), 1n+q, Nat.div(Nat.add(m, bp), 1n+bp), Equal.sym(Nat, Nat.div(Nat.add(m, bp), 1n+bp), 1n+q, div_eq))

def floor_div_neg_is_div_ceil(+m: Nat, +bp: Nat) -> {M.SInt.floor_div(M.SInt{M.Neg{}, m}, 1n+bp) == M.SInt.norm(M.Neg{}, Nat.div(Nat.add(m, bp), 1n+bp)) : M.SInt}:
  floor_div_neg_is_div_ceil_go(m, bp, Nat.mod(m, 1n+bp), {==})

def floor_div_mono(+a: M.SInt, +b: M.SInt, +bp: Nat, +ab: {M.SInt.is_le(a, b) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.floor_div(a, 1n+bp), M.SInt.floor_div(b, 1n+bp)) == True{} : Bool}:
  match a b:
    case M.SInt{M.Pos{}, x} M.SInt{M.Pos{}, y}:
      A.div_mono_dividend(x, y, 1n+bp, ab)
    case M.SInt{M.Pos{}, x} M.SInt{M.Neg{}, y}:
      +x0 = and_true_l(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +y0 = and_true_r(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +x_eq_0 = N.is_eq_sound(x, 0n, x0)
      +y_eq_0 = N.is_eq_sound(y, 0n, y0)
      %Equal.sym(Nat, x, 0n, x_eq_0) : {M.SInt.is_le(M.SInt.floor_div(M.SInt{M.Pos{}, _}, 1n+bp), M.SInt.floor_div(M.SInt{M.Neg{}, y}, 1n+bp)) == True{} : Bool}
      %Equal.sym(Nat, y, 0n, y_eq_0) : {M.SInt.is_le(M.SInt.floor_div(M.SInt{M.Pos{}, 0n}, 1n+bp), M.SInt.floor_div(M.SInt{M.Neg{}, _}, 1n+bp)) == True{} : Bool}
      {==}
    case M.SInt{M.Neg{}, x} M.SInt{M.Pos{}, y}:
      %Equal.sym(M.SInt, M.SInt.floor_div(M.SInt{M.Neg{}, x}, 1n+bp), M.SInt.norm(M.Neg{}, Nat.div(Nat.add(x, bp), 1n+bp)), floor_div_neg_is_div_ceil(x, bp)) : {M.SInt.is_le(_, M.SInt{M.Pos{}, Nat.div(y, 1n+bp)}) == True{} : Bool}
      sint_norm_neg_le_pos(Nat.div(Nat.add(x, bp), 1n+bp), Nat.div(y, 1n+bp))
    case M.SInt{M.Neg{}, x} M.SInt{M.Neg{}, y}:
      %Equal.sym(M.SInt, M.SInt.floor_div(M.SInt{M.Neg{}, x}, 1n+bp), M.SInt.norm(M.Neg{}, Nat.div(Nat.add(x, bp), 1n+bp)), floor_div_neg_is_div_ceil(x, bp)) : {M.SInt.is_le(_, M.SInt.floor_div(M.SInt{M.Neg{}, y}, 1n+bp)) == True{} : Bool}
      %Equal.sym(M.SInt, M.SInt.floor_div(M.SInt{M.Neg{}, y}, 1n+bp), M.SInt.norm(M.Neg{}, Nat.div(Nat.add(y, bp), 1n+bp)), floor_div_neg_is_div_ceil(y, bp)) : {M.SInt.is_le(M.SInt.norm(M.Neg{}, Nat.div(Nat.add(x, bp), 1n+bp)), _) == True{} : Bool}
      sint_norm_neg_mono(Nat.div(Nat.add(y, bp), 1n+bp), Nat.div(Nat.add(x, bp), 1n+bp), A.div_mono_dividend(Nat.add(y, bp), Nat.add(x, bp), 1n+bp, A.le_add_mono(y, x, bp, bp, ab, A.le_refl(bp))))

def sint_mul_nat_mono(+a: M.SInt, +b: M.SInt, +k: Nat, +ab: {M.SInt.is_le(a, b) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.mul_nat(a, k), M.SInt.mul_nat(b, k)) == True{} : Bool}:
  match a b:
    case M.SInt{M.Pos{}, x} M.SInt{M.Pos{}, y}:
      %Equal.sym(M.SInt, M.SInt.norm(M.Pos{}, Nat.mul(x, k)), M.SInt{M.Pos{}, Nat.mul(x, k)}, norm_pos(Nat.mul(x, k))) : {M.SInt.is_le(_, M.SInt.norm(M.Pos{}, Nat.mul(y, k))) == True{} : Bool}
      %Equal.sym(M.SInt, M.SInt.norm(M.Pos{}, Nat.mul(y, k)), M.SInt{M.Pos{}, Nat.mul(y, k)}, norm_pos(Nat.mul(y, k))) : {M.SInt.is_le(M.SInt{M.Pos{}, Nat.mul(x, k)}, _) == True{} : Bool}
      A.le_mul_mono_r(x, y, k, ab)
    case M.SInt{M.Pos{}, x} M.SInt{M.Neg{}, y}:
      +x0 = and_true_l(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +y0 = and_true_r(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n), ab)
      +x_eq_0 = N.is_eq_sound(x, 0n, x0)
      +y_eq_0 = N.is_eq_sound(y, 0n, y0)
      %Equal.sym(Nat, x, 0n, x_eq_0) : {M.SInt.is_le(M.SInt.norm(M.Pos{}, Nat.mul(_, k)), M.SInt.norm(M.Neg{}, Nat.mul(y, k))) == True{} : Bool}
      %Equal.sym(Nat, y, 0n, y_eq_0) : {M.SInt.is_le(M.SInt.norm(M.Pos{}, Nat.mul(0n, k)), M.SInt.norm(M.Neg{}, Nat.mul(_, k))) == True{} : Bool}
      {==}
    case M.SInt{M.Neg{}, x} M.SInt{M.Pos{}, y}:
      %Equal.sym(M.SInt, M.SInt.norm(M.Pos{}, Nat.mul(y, k)), M.SInt{M.Pos{}, Nat.mul(y, k)}, norm_pos(Nat.mul(y, k))) : {M.SInt.is_le(M.SInt.norm(M.Neg{}, Nat.mul(x, k)), _) == True{} : Bool}
      sint_norm_neg_le_pos(Nat.mul(x, k), Nat.mul(y, k))
    case M.SInt{M.Neg{}, x} M.SInt{M.Neg{}, y}:
      sint_norm_neg_mono(Nat.mul(y, k), Nat.mul(x, k), A.le_mul_mono_r(y, x, k, ab))

def sub_nat_mono_l(+u1: Nat, +u2: Nat, +target: Nat, +u12: {Nat.is_le(u1, u2) == True{} : Bool}, +u2t: {Nat.is_lt(u2, target) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.sub_nat(u1, target), M.SInt.sub_nat(u2, target)) == True{} : Bool}:
  +u1t = le_lt_trans(u1, u2, target, u12, u2t)
  +ge1 = A.lt_to_ge_false(u1, target, u1t)
  +ge2 = A.lt_to_ge_false(u2, target, u2t)
  %Equal.sym(Bool, Nat.is_ge(u1, target), False{}, ge1) : {M.SInt.is_le(M.SInt.sub_nat.go(_, u1, target), M.SInt.sub_nat(u2, target)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_ge(u2, target), False{}, ge2) : {M.SInt.is_le(M.SInt.norm(M.Neg{}, Nat.sub(target, u1)), M.SInt.sub_nat.go(_, u2, target)) == True{} : Bool}
  sint_norm_neg_mono(Nat.sub(target, u2), Nat.sub(target, u1), A.le_sub_anti(target, u1, u2, u12))

# Law 5: dp_step_down_monotone
def Laws.dp_step_down_monotone(cur, u1, u2, target, scale, pct, dp, u12, below):
  match target:
    case 0n:
      Empty.absurd({Nat.is_le(M.Dp.next_price(cur, u1, 0n, scale, pct, 1n+dp), M.Dp.next_price(cur, u2, 0n, scale, pct, 1n+dp)) == True{} : Bool}, lt_zero_absurd(u2, below))
    case 1n+tp:
      +u1t = le_lt_trans(u1, u2, 1n+tp, u12, below)
      +eq1 = lt_to_eq_false(u1, 1n+tp, u1t)
      +eq2 = lt_to_eq_false(u2, 1n+tp, below)
      %Equal.sym(Bool, Nat.is_eq(u1, 1n+tp), False{}, eq1) : {Nat.is_le(Bool.pick(Nat, _, cur, M.Dp.next_price.diff(cur, u1, 1n+tp, scale, pct, 1n+dp)), M.Dp.next_price(cur, u2, 1n+tp, scale, pct, 1n+dp)) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_eq(u2, 1n+tp), False{}, eq2) : {Nat.is_le(M.Dp.next_price.diff(cur, u1, 1n+tp, scale, pct, 1n+dp), Bool.pick(Nat, _, cur, M.Dp.next_price.diff(cur, u2, 1n+tp, scale, pct, 1n+dp))) == True{} : Bool}
      +h_diff = sub_nat_mono_l(u1, u2, 1n+tp, u12, below)
      +h_num = sint_mul_nat_mono(M.SInt.sub_nat(u1, 1n+tp), M.SInt.sub_nat(u2, 1n+tp), cur, h_diff)
      +h_q1 = floor_div_mono(M.SInt.mul_nat(M.SInt.sub_nat(u1, 1n+tp), cur), M.SInt.mul_nat(M.SInt.sub_nat(u2, 1n+tp), cur), tp, h_num)
      +h_ch = floor_div_mono(M.SInt.floor_div(M.SInt.mul_nat(M.SInt.sub_nat(u1, 1n+tp), cur), 1n+tp), M.SInt.floor_div(M.SInt.mul_nat(M.SInt.sub_nat(u2, 1n+tp), cur), 1n+tp), dp, h_q1)
      +h_raw = sint_add_pos_mono_r(cur, M.Dp.change(cur, u1, 1n+tp, 1n+dp), M.Dp.change(cur, u2, 1n+tp, 1n+dp), h_ch)
      +hi = M.Dp.max_next_sint(cur, pct)
      +lo = M.Dp.min_next_sint(cur, pct)
      +h_c1 = sint_min_mono_l(M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u1, 1n+tp, 1n+dp)), M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u2, 1n+tp, 1n+dp)), hi, h_raw)
      +h_c2 = sint_max_mono_l(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u1, 1n+tp, 1n+dp)), hi), M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u2, 1n+tp, 1n+dp)), hi), lo, h_c1)
      +h_fl = sint_max_mono_l(M.SInt.max(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u1, 1n+tp, 1n+dp)), hi), lo), M.SInt.max(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u2, 1n+tp, 1n+dp)), hi), lo), M.SInt{M.Pos{}, scale}, h_c2)
      sint_clamp_mono(M.SInt.max(M.SInt.max(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u1, 1n+tp, 1n+dp)), hi), lo), M.SInt{M.Pos{}, scale}), M.SInt.max(M.SInt.max(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, cur}, M.Dp.change(cur, u2, 1n+tp, 1n+dp)), hi), lo), M.SInt{M.Pos{}, scale}), h_fl)

# Law 6 helpers: strict negativity of floor_div on strictly negative dividends.
def sint_is_lt_neg_pos(+a: M.SInt, +c: Nat, le: {M.SInt.is_le(a, M.SInt{M.Pos{}, c}) == True{} : Bool}) -> {M.SInt.is_lt(a, M.SInt{M.Pos{}, 1n+c}) == True{} : Bool}:
  match a:
    case M.SInt{M.Pos{}, x}:
      +lt = succ_le_to_lt(x, 1n+c, le)
      +ge_f = A.lt_to_ge_false(x, 1n+c, lt)
      +le_f = Equal.trans(Bool, Nat.is_le(1n+c, x), Nat.is_ge(x, 1n+c), False{}, Equal.sym(Bool, Nat.is_ge(x, 1n+c), Nat.is_le(1n+c, x), A.cmp_swap_le_ge(x, 1n+c)), ge_f)
      Equal.cong(Bool, Bool, Bool.not, Nat.is_le(1n+c, x), False{}, le_f)
    case M.SInt{M.Neg{}, x}:
      {==}

def sint_lt_pos_to_nat_lt_go(+b: Bool, +x: Nat, +y: Nat, eq: {Nat.is_le(y, x) == b : Bool}, lt: {Bool.not(b) == True{} : Bool}) -> {Nat.is_lt(x, y) == True{} : Bool}:
  match b:
    case True{}:
      Empty.absurd({Nat.is_lt(x, y) == True{} : Bool}, N.false_is_not_true(lt))
    case False{}:
      succ_le_to_lt(x, y, A.le_false_to_succ_le(y, x, eq))

def sint_lt_pos_to_nat_lt(+x: Nat, +y: Nat, lt: {M.SInt.is_lt(M.SInt{M.Pos{}, x}, M.SInt{M.Pos{}, y}) == True{} : Bool}) -> {Nat.is_lt(x, y) == True{} : Bool}:
  sint_lt_pos_to_nat_lt_go(Nat.is_le(y, x), x, y, {==}, lt)

def sint_lt_to_clamp_lt(+a: M.SInt, +c: Nat, lt: {M.SInt.is_lt(a, M.SInt{M.Pos{}, 1n+c}) == True{} : Bool}) -> {Nat.is_lt(M.SInt.clamp_nat(a), 1n+c) == True{} : Bool}:
  match a:
    case M.SInt{M.Pos{}, x}:
      sint_lt_pos_to_nat_lt(x, 1n+c, lt)
    case M.SInt{M.Neg{}, x}:
      {==}

def sint_le_lt_trans_go(+ca: Bool, +a: M.SInt, +b: M.SInt, +c: M.SInt, ab: {M.SInt.is_le(a, b) == True{} : Bool}, blt: {M.SInt.is_lt(b, c) == True{} : Bool}, eca: {M.SInt.is_le(c, a) == ca : Bool}) -> {Bool.not(ca) == True{} : Bool}:
  match ca:
    case False{}:
      {==}
    case True{}:
      +cb = sint_le_trans(c, a, b, eca, ab)
      +not_cb = Equal.trans(Bool, Bool.not(True{}), Bool.not(M.SInt.is_le(c, b)), True{}, Equal.cong(Bool, Bool, Bool.not, True{}, M.SInt.is_le(c, b), Equal.sym(Bool, M.SInt.is_le(c, b), True{}, cb)), blt)
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(not_cb))

def sint_le_lt_trans(+a: M.SInt, +b: M.SInt, +c: M.SInt, ab: {M.SInt.is_le(a, b) == True{} : Bool}, blt: {M.SInt.is_lt(b, c) == True{} : Bool}) -> {M.SInt.is_lt(a, c) == True{} : Bool}:
  sint_le_lt_trans_go(M.SInt.is_le(c, a), a, b, c, ab, blt, {==})

def sint_min_lt_go(+ab_b: Bool, +a: M.SInt, +b: M.SInt, +c: M.SInt, alt: {M.SInt.is_lt(a, c) == True{} : Bool}, eab: {M.SInt.is_le(a, b) == ab_b : Bool}) -> {M.SInt.is_lt(Bool.pick(M.SInt, ab_b, a, b), c) == True{} : Bool}:
  match ab_b:
    case True{}:
      alt
    case False{}:
      sint_le_lt_trans(b, a, c, sint_le_total_false(a, b, eab), alt)

def sint_min_lt(+a: M.SInt, +b: M.SInt, +c: M.SInt, alt: {M.SInt.is_lt(a, c) == True{} : Bool}) -> {M.SInt.is_lt(M.SInt.min(a, b), c) == True{} : Bool}:
  sint_min_lt_go(M.SInt.is_le(a, b), a, b, c, alt, {==})

def sint_max_lt_go(+ab_b: Bool, +a: M.SInt, +b: M.SInt, +c: M.SInt, alt: {M.SInt.is_lt(a, c) == True{} : Bool}, blt: {M.SInt.is_lt(b, c) == True{} : Bool}) -> {M.SInt.is_lt(Bool.pick(M.SInt, ab_b, b, a), c) == True{} : Bool}:
  match ab_b:
    case True{}:
      blt
    case False{}:
      alt

def sint_max_lt(+a: M.SInt, +b: M.SInt, +c: M.SInt, alt: {M.SInt.is_lt(a, c) == True{} : Bool}, blt: {M.SInt.is_lt(b, c) == True{} : Bool}) -> {M.SInt.is_lt(M.SInt.max(a, b), c) == True{} : Bool}:
  sint_max_lt_go(M.SInt.is_le(a, b), a, b, c, alt, blt)

def sub_pos_of_lt(+a: Nat, +b: Nat, lt: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_le(1n, Nat.sub(b, a)) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(lt))
    case 0n 1n+bp:
      A.le_zero(bp)
    case 1n+ap 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(lt))
    case 1n+ap 1n+bp:
      sub_pos_of_lt(ap, bp, lt)

def le_one_mul(+a: Nat, +b: Nat, ha: {Nat.is_le(1n, a) == True{} : Bool}, hb: {Nat.is_le(1n, b) == True{} : Bool}) -> {Nat.is_le(1n, Nat.mul(a, b)) == True{} : Bool}:
  match a b:
    case 0n _:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(ha))
    case 1n+ap 0n:
      Empty.absurd({Nat.is_le(1n, Nat.mul(1n+ap, 0n)) == True{} : Bool}, N.false_is_not_true(hb))
    case 1n+ap 1n+bp:
      A.le_zero(Nat.add(bp, Nat.mul(ap, 1n+bp)))

def floor_div_le_neg1(+a: M.SInt, +bp: Nat, le: {M.SInt.is_le(a, M.SInt{M.Neg{}, 1n}) == True{} : Bool}) -> {M.SInt.is_le(M.SInt.floor_div(a, 1n+bp), M.SInt{M.Neg{}, 1n}) == True{} : Bool}:
  +h = floor_div_mono(a, M.SInt{M.Neg{}, 1n}, bp, le)
  # floor_div(Neg{1n}, 1n+bp) == norm(Neg{}, div(1+bp, 1+bp)) == Neg{1n}
  +d1 = Equal.trans(Nat, Nat.div(1n+bp, 1n+bp), Nat.div(Nat.mul(1n, 1n+bp), 1n+bp), 1n, Equal.cong(Nat, Nat, x => Nat.div(x, 1n+bp), 1n+bp, Nat.mul(1n, 1n+bp), Equal.sym(Nat, Nat.mul(1n, 1n+bp), 1n+bp, N.add_zero(1n+bp))), A.div_mul_cancel_r(1n, bp))
  +f1 = Equal.trans(M.SInt, M.SInt.floor_div(M.SInt{M.Neg{}, 1n}, 1n+bp), M.SInt.norm(M.Neg{}, Nat.div(1n+bp, 1n+bp)), M.SInt{M.Neg{}, 1n}, floor_div_neg_is_div_ceil(1n, bp), Equal.cong(Nat, M.SInt, x => M.SInt.norm(M.Neg{}, x), Nat.div(1n+bp, 1n+bp), 1n, d1))
  Equal.trans(Bool, M.SInt.is_le(M.SInt.floor_div(a, 1n+bp), M.SInt{M.Neg{}, 1n}), M.SInt.is_le(M.SInt.floor_div(a, 1n+bp), M.SInt.floor_div(M.SInt{M.Neg{}, 1n}, 1n+bp)), True{}, Equal.cong(M.SInt, Bool, x => M.SInt.is_le(M.SInt.floor_div(a, 1n+bp), x), M.SInt{M.Neg{}, 1n}, M.SInt.floor_div(M.SInt{M.Neg{}, 1n}, 1n+bp), Equal.sym(M.SInt, M.SInt.floor_div(M.SInt{M.Neg{}, 1n}, 1n+bp), M.SInt{M.Neg{}, 1n}, f1)), h)

# Law 6: dp_step_down_strict_boundary
def Laws.dp_step_down_strict_boundary(cur, used, target, scale, pct, dp, below, above_scale, above_min):
  match cur target:
    case 0n _:
      Empty.absurd({Nat.is_lt(M.Dp.next_price(0n, used, target, scale, pct, 1n+dp), 0n) == True{} : Bool}, lt_zero_absurd(scale, above_scale))
    case 1n+cp 0n:
      Empty.absurd({Nat.is_lt(M.Dp.next_price(1n+cp, used, 0n, scale, pct, 1n+dp), 1n+cp) == True{} : Bool}, lt_zero_absurd(used, below))
    case 1n+cp 1n+tp:
      +eq_f = lt_to_eq_false(used, 1n+tp, below)
      %Equal.sym(Bool, Nat.is_eq(used, 1n+tp), False{}, eq_f) : {Nat.is_lt(Bool.pick(Nat, _, 1n+cp, M.Dp.next_price.diff(1n+cp, used, 1n+tp, scale, pct, 1n+dp)), 1n+cp) == True{} : Bool}
      +ge_f = A.lt_to_ge_false(used, 1n+tp, below)
      +diff_eq = Equal.cong(Bool, M.SInt, b => M.SInt.sub_nat.go(b, used, 1n+tp), Nat.is_ge(used, 1n+tp), False{}, ge_f)
      +d_pos = sub_pos_of_lt(used, 1n+tp, below)
      +diff_le_m1 = Equal.trans(Bool, M.SInt.is_le(M.SInt.sub_nat(used, 1n+tp), M.SInt{M.Neg{}, 1n}), M.SInt.is_le(M.SInt.norm(M.Neg{}, Nat.sub(1n+tp, used)), M.SInt{M.Neg{}, 1n}), True{}, Equal.cong(M.SInt, Bool, x => M.SInt.is_le(x, M.SInt{M.Neg{}, 1n}), M.SInt.sub_nat(used, 1n+tp), M.SInt.norm(M.Neg{}, Nat.sub(1n+tp, used)), diff_eq), sint_norm_neg_mono(1n, Nat.sub(1n+tp, used), d_pos))
      +num_le_m1 = sint_le_trans(M.SInt.mul_nat(M.SInt.sub_nat(used, 1n+tp), 1n+cp), M.SInt.mul_nat(M.SInt{M.Neg{}, 1n}, 1n+cp), M.SInt{M.Neg{}, 1n}, sint_mul_nat_mono(M.SInt.sub_nat(used, 1n+tp), M.SInt{M.Neg{}, 1n}, 1n+cp, diff_le_m1), sint_norm_neg_mono(1n, Nat.mul(1n, 1n+cp), le_one_mul(1n, 1n+cp, {==}, A.le_zero(cp))))
      +q1_le_m1 = floor_div_le_neg1(M.SInt.mul_nat(M.SInt.sub_nat(used, 1n+tp), 1n+cp), tp, num_le_m1)
      +ch_le_m1 = floor_div_le_neg1(M.SInt.floor_div(M.SInt.mul_nat(M.SInt.sub_nat(used, 1n+tp), 1n+cp), 1n+tp), dp, q1_le_m1)
      # raw = Pos{1+cp} + ch <= Pos{1+cp} + Neg{1n} == Pos{cp}
      +raw_le_cp_1 = sint_add_pos_mono_r(1n+cp, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp), M.SInt{M.Neg{}, 1n}, ch_le_m1)
      +ge_cp_1 = Equal.trans(Bool, Nat.is_ge(1n+cp, 1n), Nat.is_le(1n, 1n+cp), True{}, A.cmp_swap_le_ge(1n+cp, 1n), A.le_zero(cp))
      +cp_eq = Equal.trans(M.SInt, M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.SInt{M.Neg{}, 1n}), M.SInt{M.Pos{}, Nat.sub(1n+cp, 1n)}, M.SInt{M.Pos{}, cp}, Equal.cong(Bool, M.SInt, b => M.SInt.sub_nat.go(b, 1n+cp, 1n), Nat.is_ge(1n+cp, 1n), True{}, ge_cp_1), Equal.cong(Nat, M.SInt, x => M.SInt{M.Pos{}, x}, Nat.sub(cp, 0n), cp, A.sub_zero(cp)))
      +raw_le_cp = Equal.trans(Bool, M.SInt.is_le(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), M.SInt{M.Pos{}, cp}), M.SInt.is_le(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.SInt{M.Neg{}, 1n})), True{}, Equal.cong(M.SInt, Bool, x => M.SInt.is_le(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), x), M.SInt{M.Pos{}, cp}, M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.SInt{M.Neg{}, 1n}), Equal.sym(M.SInt, M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.SInt{M.Neg{}, 1n}), M.SInt{M.Pos{}, cp}, cp_eq)), raw_le_cp_1)
      +raw_lt = sint_is_lt_neg_pos(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), cp, raw_le_cp)
      +hi = M.Dp.max_next_sint(1n+cp, pct)
      +lo = M.Dp.min_next_sint(1n+cp, pct)
      +c1_lt = sint_min_lt(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), hi, M.SInt{M.Pos{}, 1n+cp}, raw_lt)
      +c2_lt = sint_max_lt(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), hi), lo, M.SInt{M.Pos{}, 1n+cp}, c1_lt, above_min)
      +scale_le_cp = Equal.trans(Bool, Nat.is_le(scale, cp), Nat.is_lt(scale, 1n+cp), True{}, Equal.sym(Bool, Nat.is_lt(scale, 1n+cp), Nat.is_le(scale, cp), lt_iff_le_pred(scale, cp)), above_scale)
      +scale_lt = sint_is_lt_neg_pos(M.SInt{M.Pos{}, scale}, cp, scale_le_cp)
      +fl_lt = sint_max_lt(M.SInt.max(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), hi), lo), M.SInt{M.Pos{}, scale}, M.SInt{M.Pos{}, 1n+cp}, c2_lt, scale_lt)
      sint_lt_to_clamp_lt(M.SInt.max(M.SInt.max(M.SInt.min(M.SInt.add(M.SInt{M.Pos{}, 1n+cp}, M.Dp.change(1n+cp, used, 1n+tp, 1n+dp)), hi), lo), M.SInt{M.Pos{}, scale}), cp, fl_lt)

# =============================================================================
# 2. Proofs for Laws 7-10 (Modular wraparound & PoW legacy target boundary)
# =============================================================================

# Law 7: wrap_mod_lt_base
def Laws.wrap_mod_lt_base(x, bp):
  %Equal.sym(Bool, Nat.is_lt(Nat.mod(x, 1n+bp), 1n+bp), Nat.is_le(Nat.mod(x, 1n+bp), bp), lt_iff_le_pred(Nat.mod(x, 1n+bp), bp)) : {_ == True{} : Bool}
  A.mod_le_pred(x, bp)

# Law 8: wrap_mod_idempotent
def Laws.wrap_mod_idempotent(x, bp):
  mod_of_le_pred(Nat.mod(x, 1n+bp), bp, A.mod_le_pred(x, bp))

# Law 9: wrap_mod_add_hom
def Laws.wrap_mod_add_hom(x, y, bp):
  +b = {1n+bp : Nat}
  +qx = Nat.div(x, b)
  +rx = Nat.mod(x, b)
  +qy = Nat.div(y, b)
  +ry = Nat.mod(y, b)
  +qr = Nat.div(Nat.add(rx, ry), b)
  +rr = Nat.mod(Nat.add(rx, ry), b)
  # (qx + qy + qr)*b + rr == (qx*b + rx) + (qy*b + ry) == x + y
  +s1 = Equal.cong(Nat, Nat, z => Nat.add(z, rr), Nat.mul(Nat.add(Nat.add(qx, qy), qr), b), Nat.add(Nat.mul(Nat.add(qx, qy), b), Nat.mul(qr, b)), A.mul_add_distr_r(Nat.add(qx, qy), qr, b))
  +s2 = Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(Nat.add(qx, qy), qr), b), rr), Nat.add(Nat.add(Nat.mul(Nat.add(qx, qy), b), Nat.mul(qr, b)), rr), Nat.add(Nat.mul(Nat.add(qx, qy), b), Nat.add(Nat.mul(qr, b), rr)), s1, N.add_assoc(Nat.mul(Nat.add(qx, qy), b), Nat.mul(qr, b), rr))
  +s3 = Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(Nat.add(qx, qy), qr), b), rr), Nat.add(Nat.mul(Nat.add(qx, qy), b), Nat.add(Nat.mul(qr, b), rr)), Nat.add(Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), Nat.add(rx, ry)), s2, Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(qx, qy), b), Nat.add(Nat.mul(qr, b), rr)), Nat.add(Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), Nat.add(Nat.mul(qr, b), rr)), Nat.add(Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), Nat.add(rx, ry)), Equal.cong(Nat, Nat, z => Nat.add(z, Nat.add(Nat.mul(qr, b), rr)), Nat.mul(Nat.add(qx, qy), b), Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), A.mul_add_distr_r(qx, qy, b)), Equal.cong(Nat, Nat, z => Nat.add(Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), z), Nat.add(Nat.mul(qr, b), rr), Nat.add(rx, ry), A.divmod_spec(Nat.add(rx, ry), bp))))
  # (qx*b + qy*b) + (rx + ry) == (qx*b + rx) + (qy*b + ry)
  +re1 = N.add_assoc(Nat.mul(qx, b), Nat.mul(qy, b), Nat.add(rx, ry))
  +re2 = Equal.cong(Nat, Nat, z => Nat.add(Nat.mul(qx, b), z), Nat.add(Nat.mul(qy, b), Nat.add(rx, ry)), Nat.add(Nat.add(Nat.mul(qy, b), rx), ry), Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(qy, b), rx), ry), Nat.add(Nat.mul(qy, b), Nat.add(rx, ry)), N.add_assoc(Nat.mul(qy, b), rx, ry)))
  +re3 = Equal.cong(Nat, Nat, z => Nat.add(Nat.mul(qx, b), Nat.add(z, ry)), Nat.add(Nat.mul(qy, b), rx), Nat.add(rx, Nat.mul(qy, b)), N.add_comm(Nat.mul(qy, b), rx))
  +re4 = Equal.cong(Nat, Nat, z => Nat.add(Nat.mul(qx, b), z), Nat.add(Nat.add(rx, Nat.mul(qy, b)), ry), Nat.add(rx, Nat.add(Nat.mul(qy, b), ry)), N.add_assoc(rx, Nat.mul(qy, b), ry))
  +re5 = Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(qx, b), rx), Nat.add(Nat.mul(qy, b), ry)), Nat.add(Nat.mul(qx, b), Nat.add(rx, Nat.add(Nat.mul(qy, b), ry))), N.add_assoc(Nat.mul(qx, b), rx, Nat.add(Nat.mul(qy, b), ry)))
  +rearr = Equal.trans(Nat, Nat.add(Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), Nat.add(rx, ry)), Nat.add(Nat.mul(qx, b), Nat.add(Nat.mul(qy, b), Nat.add(rx, ry))), Nat.add(Nat.add(Nat.mul(qx, b), rx), Nat.add(Nat.mul(qy, b), ry)), re1, Equal.trans(Nat, Nat.add(Nat.mul(qx, b), Nat.add(Nat.mul(qy, b), Nat.add(rx, ry))), Nat.add(Nat.mul(qx, b), Nat.add(Nat.add(Nat.mul(qy, b), rx), ry)), Nat.add(Nat.add(Nat.mul(qx, b), rx), Nat.add(Nat.mul(qy, b), ry)), re2, Equal.trans(Nat, Nat.add(Nat.mul(qx, b), Nat.add(Nat.add(Nat.mul(qy, b), rx), ry)), Nat.add(Nat.mul(qx, b), Nat.add(Nat.add(rx, Nat.mul(qy, b)), ry)), Nat.add(Nat.add(Nat.mul(qx, b), rx), Nat.add(Nat.mul(qy, b), ry)), re3, Equal.trans(Nat, Nat.add(Nat.mul(qx, b), Nat.add(Nat.add(rx, Nat.mul(qy, b)), ry)), Nat.add(Nat.mul(qx, b), Nat.add(rx, Nat.add(Nat.mul(qy, b), ry))), Nat.add(Nat.add(Nat.mul(qx, b), rx), Nat.add(Nat.mul(qy, b), ry)), re4, re5))))
  +s4 = Equal.trans(Nat, Nat.add(Nat.add(Nat.mul(qx, b), rx), Nat.add(Nat.mul(qy, b), ry)), Nat.add(x, Nat.add(Nat.mul(qy, b), ry)), Nat.add(x, y), Equal.cong(Nat, Nat, z => Nat.add(z, Nat.add(Nat.mul(qy, b), ry)), Nat.add(Nat.mul(qx, b), rx), x, A.divmod_spec(x, bp)), Equal.cong(Nat, Nat, z => Nat.add(x, z), Nat.add(Nat.mul(qy, b), ry), y, A.divmod_spec(y, bp)))
  +full = Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(Nat.add(qx, qy), qr), b), rr), Nat.add(Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), Nat.add(rx, ry)), Nat.add(x, y), s3, Equal.trans(Nat, Nat.add(Nat.add(Nat.mul(qx, b), Nat.mul(qy, b)), Nat.add(rx, ry)), Nat.add(Nat.add(Nat.mul(qx, b), rx), Nat.add(Nat.mul(qy, b), ry)), Nat.add(x, y), rearr, s4))
  mod_of_spec(Nat.add(x, y), Nat.add(Nat.add(qx, qy), qr), rr, bp, A.mod_le_pred(Nat.add(rx, ry), bp), full)

# Law 10: pow_legacy_wrap_boundary
def lt_double(+a: Nat) -> {Nat.is_lt(1n+a, Nat.double(1n+a)) == True{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      lt_le_trans(1n+ap, Nat.double(1n+ap), 1n+Nat.double(1n+ap), lt_double(ap), A.le_succ(Nat.double(1n+ap)))

def sub_double_self(+a: Nat) -> {Nat.sub(Nat.double(a), a) == a : Nat}:
  +e = Equal.trans(Nat, Nat.double(a), Nat.mul(2n, a), Nat.add(a, a), double_is_mul2(a), Equal.cong(Nat, Nat, x => Nat.add(a, x), Nat.add(a, 0n), a, N.add_zero(a)))
  Equal.trans(Nat, Nat.sub(Nat.double(a), a), Nat.sub(Nat.add(a, a), a), a, Equal.cong(Nat, Nat, x => Nat.sub(x, a), Nat.double(a), Nat.add(a, a), e), sub_add_cancel_l(a, a))

def lt_self_false(+a: Nat) -> {Nat.is_lt(a, a) == False{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      lt_self_false(ap)

def Laws.pow_legacy_wrap_boundary(hp):
  +h = {2n+hp : Nat}
  +sp = Nat.double(h)
  +h_lt_sp = lt_double(1n+hp)
  +h_lt_h_f = lt_self_false(h)
  %Equal.sym(Bool, Nat.is_lt(h, sp), True{}, h_lt_sp) : {Bool.pick(Nat, _, M.Pow.target_legacy.nz(sp, h, h), 0n) == 2n : Nat}
  %Equal.sym(Bool, Nat.is_lt(h, h), False{}, h_lt_h_f) : {M.Wrap.low_u64(M.SInt.sub(M.SInt{M.Pos{}, sp}, M.SInt.trunc_div_signed(M.SInt{M.Pos{}, sp}, Bool.pick(M.SInt, _, M.SInt{M.Pos{}, h}, M.SInt.norm(M.Neg{}, Nat.sub(sp, h))))), sp) == 2n : Nat}
  +sub_eq = sub_double_self(h)
  %Equal.sym(Nat, Nat.sub(sp, h), h, sub_eq) : {M.Wrap.low_u64(M.SInt.sub(M.SInt{M.Pos{}, sp}, M.SInt.trunc_div_signed(M.SInt{M.Pos{}, sp}, M.SInt.norm(M.Neg{}, _))), sp) == 2n : Nat}
  # Nat.div(sp, h) == Nat.div(Nat.mul(2n, h), h) == 2n
  +div_eq = Equal.trans(Nat, Nat.div(sp, h), Nat.div(Nat.mul(2n, h), h), 2n, Equal.cong(Nat, Nat, x => Nat.div(x, h), sp, Nat.mul(2n, h), double_is_mul2(h)), A.div_mul_cancel_r(2n, 1n+hp))
  %Equal.sym(Nat, Nat.div(sp, h), 2n, div_eq) : {M.Wrap.low_u64(M.SInt.sub(M.SInt{M.Pos{}, sp}, M.SInt.norm(M.Neg{}, _)), sp) == 2n : Nat}
  # sp == 4 + 2*hp, so sp = 1 + (3 + 2*hp), and mod(sp + 2, sp) == mod(2, sp) == 2
  +bp = {3n+Nat.double(hp) : Nat}
  +add_mul = Equal.trans(Nat, Nat.add(sp, 2n), Nat.add(Nat.mul(1n, 1n+bp), 2n), Nat.add(Nat.mul(1n, 1n+bp), 2n), Equal.cong(Nat, Nat, x => Nat.add(x, 2n), sp, Nat.mul(1n, 1n+bp), Equal.sym(Nat, Nat.mul(1n, 1n+bp), 1n+bp, N.add_zero(1n+bp))), {==})
  +m1 = Equal.trans(Nat, Nat.mod(Nat.add(sp, 2n), 1n+bp), Nat.mod(Nat.add(Nat.mul(1n, 1n+bp), 2n), 1n+bp), Nat.mod(2n, 1n+bp), Equal.cong(Nat, Nat, x => Nat.mod(x, 1n+bp), Nat.add(sp, 2n), Nat.add(Nat.mul(1n, 1n+bp), 2n), add_mul), mod_add_mul_l(1n, 2n, bp))
  +m2 = mod_of_le_pred(2n, bp, {==})
  Equal.trans(Nat, Nat.mod(Nat.add(sp, 2n), 1n+bp), Nat.mod(2n, 1n+bp), 2n, m1, m2)

# =============================================================================
# 3. Proofs for Laws 11-13 (Bech32 convert_bits(5, 8, pad=true))
# =============================================================================

def pow_add(+a: Nat, +m: Nat, +n: Nat) -> {Nat.pow(a, Nat.add(m, n)) == Nat.mul(Nat.pow(a, m), Nat.pow(a, n)) : Nat}:
  match m:
    case 0n:
      Equal.sym(Nat, Nat.add(Nat.pow(a, n), 0n), Nat.pow(a, n), N.add_zero(Nat.pow(a, n)))
    case 1n+mp:
      %Equal.sym(Nat, Nat.pow(a, Nat.add(mp, n)), Nat.mul(Nat.pow(a, mp), Nat.pow(a, n)), pow_add(a, mp, n)) : {Nat.mul(a, _) == Nat.mul(Nat.mul(a, Nat.pow(a, mp)), Nat.pow(a, n)) : Nat}
      Equal.sym(Nat, Nat.mul(Nat.mul(a, Nat.pow(a, mp)), Nat.pow(a, n)), Nat.mul(a, Nat.mul(Nat.pow(a, mp), Nat.pow(a, n))), mul_assoc(a, Nat.pow(a, mp), Nat.pow(a, n)))

def pow_mul(+a: Nat, +m: Nat, +n: Nat) -> {Nat.pow(a, Nat.mul(m, n)) == Nat.pow(Nat.pow(a, m), n) : Nat}:
  match n:
    case 0n:
      %Equal.sym(Nat, Nat.mul(m, 0n), 0n, A.mul_zero_r(m)) : {Nat.pow(a, _) == 1n : Nat}
      {==}
    case 1n+np:
      %Equal.sym(Nat, Nat.mul(m, 1n+np), Nat.add(m, Nat.mul(m, np)), A.mul_succ_r(m, np)) : {Nat.pow(a, _) == Nat.mul(Nat.pow(a, m), Nat.pow(Nat.pow(a, m), np)) : Nat}
      %Equal.sym(Nat, Nat.pow(a, Nat.add(m, Nat.mul(m, np))), Nat.mul(Nat.pow(a, m), Nat.pow(a, Nat.mul(m, np))), pow_add(a, m, Nat.mul(m, np))) : {_ == Nat.mul(Nat.pow(a, m), Nat.pow(Nat.pow(a, m), np)) : Nat}
      %pow_mul(a, m, np) : {Nat.mul(Nat.pow(a, m), Nat.pow(a, Nat.mul(m, np))) == Nat.mul(Nat.pow(a, m), _) : Nat}
      {==}

def bits_val_acc_shift(+xs: +List<Nat>, +radix: Nat, +acc: Nat) -> {M.Bech32.bits_val_acc(xs, radix, acc) == Nat.add(Nat.mul(acc, Nat.pow(radix, M.List.len(xs))), M.Bech32.bits_val_acc(xs, radix, 0n)) : Nat}:
  match xs:
    case Nil{}:
      %Equal.sym(Nat, Nat.mul(acc, 1n), acc, mul_one_r(acc)) : {acc == Nat.add(_, 0n) : Nat}
      Equal.sym(Nat, Nat.add(acc, 0n), acc, N.add_zero(acc))
    case Con{h, t}:
      +p = Nat.pow(radix, M.List.len(t))
      +ih1 = bits_val_acc_shift(t, radix, Nat.add(Nat.mul(acc, radix), h))
      +ih2 = bits_val_acc_shift(t, radix, h)
      # (acc*radix + h)*p + v0 == acc*(radix*p) + (h*p + v0)
      +e1 = Equal.cong(Nat, Nat, x => Nat.add(x, M.Bech32.bits_val_acc(t, radix, 0n)), Nat.mul(Nat.add(Nat.mul(acc, radix), h), p), Nat.add(Nat.mul(Nat.mul(acc, radix), p), Nat.mul(h, p)), A.mul_add_distr_r(Nat.mul(acc, radix), h, p))
      +e2 = N.add_assoc(Nat.mul(Nat.mul(acc, radix), p), Nat.mul(h, p), M.Bech32.bits_val_acc(t, radix, 0n))
      +e3 = Equal.cong(Nat, Nat, x => Nat.add(x, Nat.add(Nat.mul(h, p), M.Bech32.bits_val_acc(t, radix, 0n))), Nat.mul(Nat.mul(acc, radix), p), Nat.mul(acc, Nat.mul(radix, p)), mul_assoc(acc, radix, p))
      +e4 = Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(acc, Nat.mul(radix, p)), x), Nat.add(Nat.mul(h, p), M.Bech32.bits_val_acc(t, radix, 0n)), M.Bech32.bits_val_acc(t, radix, h), Equal.sym(Nat, M.Bech32.bits_val_acc(t, radix, h), Nat.add(Nat.mul(h, p), M.Bech32.bits_val_acc(t, radix, 0n)), ih2))
      Equal.trans(Nat, M.Bech32.bits_val_acc(t, radix, Nat.add(Nat.mul(acc, radix), h)), Nat.add(Nat.mul(Nat.add(Nat.mul(acc, radix), h), p), M.Bech32.bits_val_acc(t, radix, 0n)), Nat.add(Nat.mul(acc, Nat.mul(radix, p)), M.Bech32.bits_val_acc(t, radix, h)), ih1, Equal.trans(Nat, Nat.add(Nat.mul(Nat.add(Nat.mul(acc, radix), h), p), M.Bech32.bits_val_acc(t, radix, 0n)), Nat.add(Nat.add(Nat.mul(Nat.mul(acc, radix), p), Nat.mul(h, p)), M.Bech32.bits_val_acc(t, radix, 0n)), Nat.add(Nat.mul(acc, Nat.mul(radix, p)), M.Bech32.bits_val_acc(t, radix, h)), e1, Equal.trans(Nat, Nat.add(Nat.add(Nat.mul(Nat.mul(acc, radix), p), Nat.mul(h, p)), M.Bech32.bits_val_acc(t, radix, 0n)), Nat.add(Nat.mul(Nat.mul(acc, radix), p), Nat.add(Nat.mul(h, p), M.Bech32.bits_val_acc(t, radix, 0n))), Nat.add(Nat.mul(acc, Nat.mul(radix, p)), M.Bech32.bits_val_acc(t, radix, h)), e2, Equal.trans(Nat, Nat.add(Nat.mul(Nat.mul(acc, radix), p), Nat.add(Nat.mul(h, p), M.Bech32.bits_val_acc(t, radix, 0n))), Nat.add(Nat.mul(acc, Nat.mul(radix, p)), Nat.add(Nat.mul(h, p), M.Bech32.bits_val_acc(t, radix, 0n))), Nat.add(Nat.mul(acc, Nat.mul(radix, p)), M.Bech32.bits_val_acc(t, radix, h)), e3, e4))))

# Bit-count identity: 8 * ceil(tb / 8) == tb + pad_bits_total(tb).
def total_bits_pad_spec_go(+tb: Nat, +r: Nat, +er: {Nat.mod(tb, 8n) == r : Nat}) -> {Nat.mul(8n, Nat.div(Nat.add(tb, 7n), 8n)) == Nat.add(tb, Nat.mod(Nat.sub(8n, r), 8n)) : Nat}:
  match r:
    case 0n:
      +q = Nat.div(tb, 8n)
      +tb_eq = Equal.trans(Nat, Nat.add(Nat.mul(q, 8n), 0n), Nat.add(Nat.mul(q, 8n), Nat.mod(tb, 8n)), tb, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 8n), x), 0n, Nat.mod(tb, 8n), Equal.sym(Nat, Nat.mod(tb, 8n), 0n, er)), A.divmod_spec(tb, 7n))
      +tb_q8 = Equal.trans(Nat, Nat.mul(q, 8n), Nat.add(Nat.mul(q, 8n), 0n), tb, Equal.sym(Nat, Nat.add(Nat.mul(q, 8n), 0n), Nat.mul(q, 8n), N.add_zero(Nat.mul(q, 8n))), tb_eq)
      +div_q = div_of_spec(Nat.add(tb, 7n), q, 7n, 7n, A.le_refl(7n), Equal.cong(Nat, Nat, x => Nat.add(x, 7n), Nat.mul(q, 8n), tb, tb_q8))
      %Equal.sym(Nat, Nat.div(Nat.add(tb, 7n), 8n), q, div_q) : {Nat.mul(8n, _) == Nat.add(tb, 0n) : Nat}
      %A.mul_comm(q, 8n) : {_ == Nat.add(tb, 0n) : Nat}
      Equal.trans(Nat, Nat.mul(q, 8n), tb, Nat.add(tb, 0n), tb_q8, Equal.sym(Nat, Nat.add(tb, 0n), tb, N.add_zero(tb)))
    case 1n+rp:
      +q = Nat.div(tb, 8n)
      +tb_eq = Equal.trans(Nat, Nat.add(Nat.mul(q, 8n), 1n+rp), Nat.add(Nat.mul(q, 8n), Nat.mod(tb, 8n)), tb, Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 8n), x), 1n+rp, Nat.mod(tb, 8n), Equal.sym(Nat, Nat.mod(tb, 8n), 1n+rp, er)), A.divmod_spec(tb, 7n))
      +r_le_7 = Equal.trans(Bool, Nat.is_le(1n+rp, 7n), Nat.is_le(Nat.mod(tb, 8n), 7n), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, 7n), 1n+rp, Nat.mod(tb, 8n), Equal.sym(Nat, Nat.mod(tb, 8n), 1n+rp, er)), A.mod_le_pred(tb, 7n))
      +rp_le_6 = r_le_7
      +rp_le_7 = A.le_trans(rp, 6n, 7n, rp_le_6, {==})
      # (1+q)*8 + rp == (q*8 + 1+rp) + 7 == tb + 7
      +e1 = Equal.trans(Nat, Nat.add(Nat.mul(1n+q, 8n), rp), Nat.add(8n, Nat.add(Nat.mul(q, 8n), rp)), Nat.add(tb, 7n), N.add_assoc(8n, Nat.mul(q, 8n), rp), Equal.trans(Nat, Nat.add(8n, Nat.add(Nat.mul(q, 8n), rp)), Nat.add(Nat.mul(q, 8n), Nat.add(8n, rp)), Nat.add(tb, 7n), Equal.trans(Nat, Nat.add(8n, Nat.add(Nat.mul(q, 8n), rp)), Nat.add(Nat.add(8n, Nat.mul(q, 8n)), rp), Nat.add(Nat.mul(q, 8n), Nat.add(8n, rp)), Equal.sym(Nat, Nat.add(Nat.add(8n, Nat.mul(q, 8n)), rp), Nat.add(8n, Nat.add(Nat.mul(q, 8n), rp)), N.add_assoc(8n, Nat.mul(q, 8n), rp)), Equal.trans(Nat, Nat.add(Nat.add(8n, Nat.mul(q, 8n)), rp), Nat.add(Nat.add(Nat.mul(q, 8n), 8n), rp), Nat.add(Nat.mul(q, 8n), Nat.add(8n, rp)), Equal.cong(Nat, Nat, x => Nat.add(x, rp), Nat.add(8n, Nat.mul(q, 8n)), Nat.add(Nat.mul(q, 8n), 8n), N.add_comm(8n, Nat.mul(q, 8n))), N.add_assoc(Nat.mul(q, 8n), 8n, rp))), Equal.trans(Nat, Nat.add(Nat.mul(q, 8n), Nat.add(8n, rp)), Nat.add(Nat.add(Nat.mul(q, 8n), 1n+rp), 7n), Nat.add(tb, 7n), Equal.trans(Nat, Nat.add(Nat.mul(q, 8n), Nat.add(8n, rp)), Nat.add(Nat.mul(q, 8n), Nat.add(1n+rp, 7n)), Nat.add(Nat.add(Nat.mul(q, 8n), 1n+rp), 7n), Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 8n), x), Nat.add(8n, rp), Nat.add(1n+rp, 7n), Equal.trans(Nat, Nat.add(8n, rp), Nat.add(7n, 1n+rp), Nat.add(1n+rp, 7n), A.add_succ_shift(7n, rp), N.add_comm(7n, 1n+rp))), Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(q, 8n), 1n+rp), 7n), Nat.add(Nat.mul(q, 8n), Nat.add(1n+rp, 7n)), N.add_assoc(Nat.mul(q, 8n), 1n+rp, 7n))), Equal.cong(Nat, Nat, x => Nat.add(x, 7n), Nat.add(Nat.mul(q, 8n), 1n+rp), tb, tb_eq))))
      +div_q1 = div_of_spec(Nat.add(tb, 7n), 1n+q, rp, 7n, rp_le_7, e1)
      +sub_le7 = sub_le_l(7n, rp)
      +mod_sub = mod_of_le_pred(Nat.sub(7n, rp), 7n, sub_le7)
      +r_le_8 = A.le_trans(1n+rp, 7n, 8n, r_le_7, {==})
      +sum_8 = add_sub_cancel_l(8n, 1n+rp, r_le_8)
      %Equal.sym(Nat, Nat.div(Nat.add(tb, 7n), 8n), 1n+q, div_q1) : {Nat.mul(8n, _) == Nat.add(tb, Nat.mod(Nat.sub(7n, rp), 8n)) : Nat}
      %Equal.sym(Nat, Nat.mod(Nat.sub(7n, rp), 8n), Nat.sub(7n, rp), mod_sub) : {Nat.mul(8n, 1n+q) == Nat.add(tb, _) : Nat}
      %A.mul_comm(1n+q, 8n) : {_ == Nat.add(tb, Nat.sub(7n, rp)) : Nat}
      # 8 + q*8 == q*8 + 8 == q*8 + (1+rp + (7-rp)) == (q*8 + 1+rp) + (7-rp) == tb + (7-rp)
      +r1 = N.add_comm(8n, Nat.mul(q, 8n))
      +r2 = Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(q, 8n), x), 8n, Nat.add(1n+rp, Nat.sub(7n, rp)), Equal.sym(Nat, Nat.add(1n+rp, Nat.sub(7n, rp)), 8n, sum_8))
      +r3 = Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(q, 8n), 1n+rp), Nat.sub(7n, rp)), Nat.add(Nat.mul(q, 8n), Nat.add(1n+rp, Nat.sub(7n, rp))), N.add_assoc(Nat.mul(q, 8n), 1n+rp, Nat.sub(7n, rp)))
      +r4 = Equal.cong(Nat, Nat, x => Nat.add(x, Nat.sub(7n, rp)), Nat.add(Nat.mul(q, 8n), 1n+rp), tb, tb_eq)
      Equal.trans(Nat, Nat.add(8n, Nat.mul(q, 8n)), Nat.add(Nat.mul(q, 8n), 8n), Nat.add(tb, Nat.sub(7n, rp)), r1, Equal.trans(Nat, Nat.add(Nat.mul(q, 8n), 8n), Nat.add(Nat.mul(q, 8n), Nat.add(1n+rp, Nat.sub(7n, rp))), Nat.add(tb, Nat.sub(7n, rp)), r2, Equal.trans(Nat, Nat.add(Nat.mul(q, 8n), Nat.add(1n+rp, Nat.sub(7n, rp))), Nat.add(Nat.add(Nat.mul(q, 8n), 1n+rp), Nat.sub(7n, rp)), Nat.add(tb, Nat.sub(7n, rp)), r3, r4)))

def total_bits_pad_spec(+tb: Nat) -> {Nat.mul(8n, Nat.div(Nat.add(tb, 7n), 8n)) == Nat.add(tb, M.Bech32.pad_bits_total(tb)) : Nat}:
  total_bits_pad_spec_go(tb, Nat.mod(tb, 8n), {==})

# Invariant record for convert_5to8_go(..., pad=True):
def conv_inv(+xs: +List<Nat>, +acc: Nat, +bits: Nat, +res: Maybe<&2, +List<Nat>>) -> Bool:
  match res:
    case None{}:
      False{}
    case Some{bs}:
      +tb = Nat.add(bits, Nat.mul(5n, M.List.len(xs)))
      +val_ok = Nat.is_eq(M.Bech32.bytes_val(bs), Nat.mul(M.Bech32.bits_val_acc(xs, 32n, acc), Nat.pow(2n, M.Bech32.pad_bits_total(tb))))
      +len_ok = Nat.is_eq(M.List.len(bs), Nat.div(Nat.add(tb, 7n), 8n))
      +rng_ok = M.Bech32.all_lt(bs, 256n)
      Bool.and(val_ok, Bool.and(len_ok, rng_ok))

def acc_step_bound(+acc: Nat, +v: Nat, +bits: Nat, hacc: {Nat.is_lt(acc, Nat.pow(2n, bits)) == True{} : Bool}, hv: {Nat.is_lt(v, 32n) == True{} : Bool}) -> {Nat.is_lt(Nat.add(Nat.mul(acc, 32n), v), Nat.pow(2n, Nat.add(bits, 5n))) == True{} : Bool}:
  # acc + 1 <= 2^bits, v <= 31 ==> acc*32 + v + 1 <= acc*32 + 32 = (acc+1)*32 <= 2^bits * 32 = 2^(bits+5)
  +h1 = lt_to_succ_le(acc, Nat.pow(2n, bits), hacc)
  +h2 = lt_to_succ_le(v, 32n, hv)
  +p_eq = Equal.trans(Nat, Nat.mul(Nat.pow(2n, bits), 32n), Nat.mul(Nat.pow(2n, bits), Nat.pow(2n, 5n)), Nat.pow(2n, Nat.add(bits, 5n)), {==}, Equal.sym(Nat, Nat.pow(2n, Nat.add(bits, 5n)), Nat.mul(Nat.pow(2n, bits), Nat.pow(2n, 5n)), pow_add(2n, bits, 5n)))
  +h3 = A.le_mul_mono_r(1n+acc, Nat.pow(2n, bits), 32n, h1)
  +h4 = A.le_add_mono(Nat.mul(acc, 32n), Nat.mul(acc, 32n), 1n+v, 32n, A.le_refl(Nat.mul(acc, 32n)), h2)
  # 1 + (acc*32 + v) == acc*32 + (1+v) <= acc*32 + 32 == (1+acc)*32 <= 2^bits * 32 == 2^(bits+5)
  +s_eq = Equal.sym(Nat, Nat.add(Nat.mul(acc, 32n), 1n+v), 1n+Nat.add(Nat.mul(acc, 32n), v), N.add_succ(Nat.mul(acc, 32n), v))
  +c_eq = N.add_comm(Nat.mul(acc, 32n), 32n)
  +h4b = Equal.trans(Bool, Nat.is_le(1n+Nat.add(Nat.mul(acc, 32n), v), Nat.mul(1n+acc, 32n)), Nat.is_le(Nat.add(Nat.mul(acc, 32n), 1n+v), Nat.add(Nat.mul(acc, 32n), 32n)), True{}, Equal.trans(Bool, Nat.is_le(1n+Nat.add(Nat.mul(acc, 32n), v), Nat.mul(1n+acc, 32n)), Nat.is_le(Nat.add(Nat.mul(acc, 32n), 1n+v), Nat.mul(1n+acc, 32n)), Nat.is_le(Nat.add(Nat.mul(acc, 32n), 1n+v), Nat.add(Nat.mul(acc, 32n), 32n)), Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.mul(1n+acc, 32n)), 1n+Nat.add(Nat.mul(acc, 32n), v), Nat.add(Nat.mul(acc, 32n), 1n+v), s_eq), Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(Nat.mul(acc, 32n), 1n+v), x), Nat.mul(1n+acc, 32n), Nat.add(Nat.mul(acc, 32n), 32n), Equal.sym(Nat, Nat.add(Nat.mul(acc, 32n), 32n), Nat.mul(1n+acc, 32n), c_eq))), h4)
  +h5 = A.le_trans(1n+Nat.add(Nat.mul(acc, 32n), v), Nat.mul(1n+acc, 32n), Nat.mul(Nat.pow(2n, bits), 32n), h4b, h3)
  +h6 = Equal.trans(Bool, Nat.is_le(1n+Nat.add(Nat.mul(acc, 32n), v), Nat.pow(2n, Nat.add(bits, 5n))), Nat.is_le(1n+Nat.add(Nat.mul(acc, 32n), v), Nat.mul(Nat.pow(2n, bits), 32n)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(1n+Nat.add(Nat.mul(acc, 32n), v), x), Nat.pow(2n, Nat.add(bits, 5n)), Nat.mul(Nat.pow(2n, bits), 32n), Equal.sym(Nat, Nat.mul(Nat.pow(2n, bits), 32n), Nat.pow(2n, Nat.add(bits, 5n)), p_eq)), h5)
  succ_le_to_lt(Nat.add(Nat.mul(acc, 32n), v), Nat.pow(2n, Nat.add(bits, 5n)), h6)

def pow2_pos(+n: Nat) -> {Nat.is_le(1n, Nat.pow(2n, n)) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+np:
      +ih = pow2_pos(np)
      A.le_trans(1n, Nat.pow(2n, np), Nat.add(Nat.pow(2n, np), Nat.add(Nat.pow(2n, np), 0n)), ih, A.le_add_r(Nat.pow(2n, np), Nat.add(Nat.pow(2n, np), 0n)))

def lt_false_to_ge(+a: Nat, +b: Nat, f: {Nat.is_lt(a, b) == False{} : Bool}) -> {Nat.is_le(b, a) == True{} : Bool}:
  match a b:
    case _ 0n:
      A.le_zero(a)
    case 0n 1n+bp:
      Empty.absurd({False{} == True{} : Bool}, A.true_is_not_false(f))
    case 1n+ap 1n+bp:
      lt_false_to_ge(ap, bp, f)

def div_lt_decide(+ok: Bool, +x: Nat, +k: Nat, +dp: Nat, lt: {Nat.is_lt(x, Nat.mul(k, 1n+dp)) == True{} : Bool}, eq: {Nat.is_lt(Nat.div(x, 1n+dp), k) == ok : Bool}) -> {ok == True{} : Bool}:
  match ok:
    case True{}:
      {==}
    case False{}:
      # div(x, 1+dp) >= k ==> k*(1+dp) <= div(x,1+dp)*(1+dp) <= x < k*(1+dp), absurd!
      +q = Nat.div(x, 1n+dp)
      +k_le_q = lt_false_to_ge(q, k, eq)
      +k_mul_le_q = A.le_mul_mono_r(k, q, 1n+dp, k_le_q)
      +k_mul_le_x = A.le_trans(Nat.mul(k, 1n+dp), Nat.mul(q, 1n+dp), x, k_mul_le_q, A.mul_div_le(x, 1n+dp))
      +x_le_k_mul = lt_to_succ_le(x, Nat.mul(k, 1n+dp), lt)
      +contra = A.le_trans(1n+x, Nat.mul(k, 1n+dp), x, x_le_k_mul, k_mul_le_x)
      Empty.absurd({False{} == True{} : Bool}, A.succ_le_self_absurd(x, contra))

def div_lt_of_lt_mul(+x: Nat, +k: Nat, +dp: Nat, lt: {Nat.is_lt(x, Nat.mul(k, 1n+dp)) == True{} : Bool}) -> {Nat.is_lt(Nat.div(x, 1n+dp), k) == True{} : Bool}:
  div_lt_decide(Nat.is_lt(Nat.div(x, 1n+dp), k), x, k, dp, lt, {==})

def mod_lt_of_pos(+x: Nat, +d: Nat, pos: {Nat.is_le(1n, d) == True{} : Bool}) -> {Nat.is_lt(Nat.mod(x, d), d) == True{} : Bool}:
  match d:
    case 0n:
      Empty.absurd({Nat.is_lt(Nat.mod(x, 0n), 0n) == True{} : Bool}, N.false_is_not_true(pos))
    case 1n+dp:
      %Equal.sym(Bool, Nat.is_lt(Nat.mod(x, 1n+dp), 1n+dp), Nat.is_le(Nat.mod(x, 1n+dp), dp), lt_iff_le_pred(Nat.mod(x, 1n+dp), dp)) : {_ == True{} : Bool}
      A.mod_le_pred(x, dp)

def divmod_spec_pos(+x: Nat, +d: Nat, pos: {Nat.is_le(1n, d) == True{} : Bool}) -> {Nat.add(Nat.mul(Nat.div(x, d), d), Nat.mod(x, d)) == x : Nat}:
  match d:
    case 0n:
      Empty.absurd({Nat.add(Nat.mul(0n, 0n), x) == x : Nat}, N.false_is_not_true(pos))
    case 1n+dp:
      A.divmod_spec(x, dp)

def div_lt_pos(+x: Nat, +k: Nat, +d: Nat, pos: {Nat.is_le(1n, d) == True{} : Bool}, lt: {Nat.is_lt(x, Nat.mul(k, d)) == True{} : Bool}) -> {Nat.is_lt(Nat.div(x, d), k) == True{} : Bool}:
  match d:
    case 0n:
      Empty.absurd({Nat.is_lt(Nat.div(x, 0n), k) == True{} : Bool}, N.false_is_not_true(pos))
    case 1n+dp:
      div_lt_of_lt_mul(x, k, dp, lt)

# Helper for the emit step (bits + 5 == 8 + bits2): lifts conv_inv from rest to Con{v, rest}.
def conv_emit_lift(+v: Nat, +rest: +List<Nat>, +acc: Nat, +bits: Nat, +bits2: Nat, +res: Maybe<&2, +List<Nat>>, +b_eq: {Nat.add(bits, 5n) == Nat.add(8n, bits2) : Nat}, +hacc1: {Nat.is_lt(Nat.add(Nat.mul(acc, 32n), v), Nat.pow(2n, Nat.add(bits, 5n))) == True{} : Bool}, +ih: {conv_inv(rest, Nat.mod(Nat.add(Nat.mul(acc, 32n), v), Nat.pow(2n, bits2)), bits2, res) == True{} : Bool}) -> {conv_inv(Con{v, rest}, acc, bits, M.Bech32.cons_maybe(Nat.div(Nat.add(Nat.mul(acc, 32n), v), Nat.pow(2n, bits2)), res)) == True{} : Bool}:
  match res:
    case None{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(ih))
    case Some{bs}:
      +acc1 = Nat.add(Nat.mul(acc, 32n), v)
      +sh = Nat.pow(2n, bits2)
      +byte = Nat.div(acc1, sh)
      +rem = Nat.mod(acc1, sh)
      +tb_rest = Nat.add(bits2, Nat.mul(5n, M.List.len(rest)))
      +tb_cur = Nat.add(bits, Nat.add(5n, Nat.mul(5n, M.List.len(rest))))
      # tb_cur == (bits + 5) + 5*len(rest) == (8 + bits2) + 5*len(rest) == 8 + tb_rest
      +tb_eq = Equal.trans(Nat, tb_cur, Nat.add(Nat.add(bits, 5n), Nat.mul(5n, M.List.len(rest))), Nat.add(8n, tb_rest), Equal.sym(Nat, Nat.add(Nat.add(bits, 5n), Nat.mul(5n, M.List.len(rest))), tb_cur, N.add_assoc(bits, 5n, Nat.mul(5n, M.List.len(rest)))), Equal.trans(Nat, Nat.add(Nat.add(bits, 5n), Nat.mul(5n, M.List.len(rest))), Nat.add(Nat.add(8n, bits2), Nat.mul(5n, M.List.len(rest))), Nat.add(8n, tb_rest), Equal.cong(Nat, Nat, x => Nat.add(x, Nat.mul(5n, M.List.len(rest))), Nat.add(bits, 5n), Nat.add(8n, bits2), b_eq), N.add_assoc(8n, bits2, Nat.mul(5n, M.List.len(rest)))))
      +ih_val_b = and_true_l(Nat.is_eq(M.Bech32.bytes_val(bs), Nat.mul(M.Bech32.bits_val_acc(rest, 32n, rem), Nat.pow(2n, M.Bech32.pad_bits_total(tb_rest)))), Bool.and(Nat.is_eq(M.List.len(bs), Nat.div(Nat.add(tb_rest, 7n), 8n)), M.Bech32.all_lt(bs, 256n)), ih)
      +ih_lr = and_true_r(Nat.is_eq(M.Bech32.bytes_val(bs), Nat.mul(M.Bech32.bits_val_acc(rest, 32n, rem), Nat.pow(2n, M.Bech32.pad_bits_total(tb_rest)))), Bool.and(Nat.is_eq(M.List.len(bs), Nat.div(Nat.add(tb_rest, 7n), 8n)), M.Bech32.all_lt(bs, 256n)), ih)
      +ih_len_b = and_true_l(Nat.is_eq(M.List.len(bs), Nat.div(Nat.add(tb_rest, 7n), 8n)), M.Bech32.all_lt(bs, 256n), ih_lr)
      +ih_rng = and_true_r(Nat.is_eq(M.List.len(bs), Nat.div(Nat.add(tb_rest, 7n), 8n)), M.Bech32.all_lt(bs, 256n), ih_lr)
      +ih_val = N.is_eq_sound(M.Bech32.bytes_val(bs), Nat.mul(M.Bech32.bits_val_acc(rest, 32n, rem), Nat.pow(2n, M.Bech32.pad_bits_total(tb_rest))), ih_val_b)
      +ih_len = N.is_eq_sound(M.List.len(bs), Nat.div(Nat.add(tb_rest, 7n), 8n), ih_len_b)
      # 1. byte < 256: acc1 < 2^(bits+5) == 2^(8+bits2) == 256 * sh
      +pow_b1 = Equal.trans(Nat, Nat.pow(2n, Nat.add(bits, 5n)), Nat.pow(2n, Nat.add(8n, bits2)), Nat.mul(256n, sh), Equal.cong(Nat, Nat, x => Nat.pow(2n, x), Nat.add(bits, 5n), Nat.add(8n, bits2), b_eq), pow_add(2n, 8n, bits2))
      +acc1_lt = Equal.trans(Bool, Nat.is_lt(acc1, Nat.mul(256n, sh)), Nat.is_lt(acc1, Nat.pow(2n, Nat.add(bits, 5n))), True{}, Equal.cong(Nat, Bool, x => Nat.is_lt(acc1, x), Nat.mul(256n, sh), Nat.pow(2n, Nat.add(bits, 5n)), Equal.sym(Nat, Nat.pow(2n, Nat.add(bits, 5n)), Nat.mul(256n, sh), pow_b1)), hacc1)
      +byte_lt = div_lt_pos(acc1, 256n, sh, pow2_pos(bits2), acc1_lt)
      +rng_ok = and_intro(Nat.is_lt(byte, 256n), M.Bech32.all_lt(bs, 256n), byte_lt, ih_rng)
      # 2. length: 1 + len(bs) == div(8 + (tb_rest + 7), 8) == div(tb_cur + 7, 8)
      +add8_div = div_add_mul_l(1n, Nat.add(tb_rest, 7n), 7n)
      +len_eq = Equal.trans(Nat, 1n+M.List.len(bs), 1n+Nat.div(Nat.add(tb_rest, 7n), 8n), Nat.div(Nat.add(tb_cur, 7n), 8n), Equal.cong(Nat, Nat, x => 1n+x, M.List.len(bs), Nat.div(Nat.add(tb_rest, 7n), 8n), ih_len), Equal.trans(Nat, 1n+Nat.div(Nat.add(tb_rest, 7n), 8n), Nat.div(Nat.add(8n, Nat.add(tb_rest, 7n)), 8n), Nat.div(Nat.add(tb_cur, 7n), 8n), Equal.sym(Nat, Nat.div(Nat.add(8n, Nat.add(tb_rest, 7n)), 8n), 1n+Nat.div(Nat.add(tb_rest, 7n), 8n), add8_div), Equal.cong(Nat, Nat, x => Nat.div(x, 8n), Nat.add(8n, Nat.add(tb_rest, 7n)), Nat.add(tb_cur, 7n), Equal.trans(Nat, Nat.add(8n, Nat.add(tb_rest, 7n)), Nat.add(Nat.add(8n, tb_rest), 7n), Nat.add(tb_cur, 7n), Equal.sym(Nat, Nat.add(Nat.add(8n, tb_rest), 7n), Nat.add(8n, Nat.add(tb_rest, 7n)), N.add_assoc(8n, tb_rest, 7n)), Equal.cong(Nat, Nat, x => Nat.add(x, 7n), Nat.add(8n, tb_rest), tb_cur, Equal.sym(Nat, tb_cur, Nat.add(8n, tb_rest), tb_eq))))))
      +len_ok = Equal.trans(Bool, Nat.is_eq(1n+M.List.len(bs), Nat.div(Nat.add(tb_cur, 7n), 8n)), Nat.is_eq(1n+M.List.len(bs), 1n+M.List.len(bs)), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(1n+M.List.len(bs), x), Nat.div(Nat.add(tb_cur, 7n), 8n), 1n+M.List.len(bs), Equal.sym(Nat, 1n+M.List.len(bs), Nat.div(Nat.add(tb_cur, 7n), 8n), len_eq)), N.is_eq_same(1n+M.List.len(bs)))
      # 3. pad_bits_total(tb_cur) == pad_bits_total(tb_rest)
      +mod8_eq = Equal.trans(Nat, Nat.mod(tb_cur, 8n), Nat.mod(Nat.add(8n, tb_rest), 8n), Nat.mod(tb_rest, 8n), Equal.cong(Nat, Nat, x => Nat.mod(x, 8n), tb_cur, Nat.add(8n, tb_rest), tb_eq), mod_add_mul_l(1n, tb_rest, 7n))
      +pad_eq = Equal.cong(Nat, Nat, x => Nat.mod(Nat.sub(8n, x), 8n), Nat.mod(tb_cur, 8n), Nat.mod(tb_rest, 8n), mod8_eq)
      +pad_r = M.Bech32.pad_bits_total(tb_rest)
      # 4. value conservation:
      # bytes_val(Con{byte, bs}) == byte * 256^len(bs) + bytes_val(bs)
      # 256^len(bs) == 2^(8*len(bs)) == 2^(tb_rest + pad_r) == (sh * 32^len(rest)) * 2^pad_r
      +pow256 = Equal.trans(Nat, Nat.pow(256n, M.List.len(bs)), Nat.pow(2n, Nat.mul(8n, M.List.len(bs))), Nat.mul(Nat.mul(sh, Nat.pow(32n, M.List.len(rest))), Nat.pow(2n, pad_r)), Equal.sym(Nat, Nat.pow(2n, Nat.mul(8n, M.List.len(bs))), Nat.pow(256n, M.List.len(bs)), pow_mul(2n, 8n, M.List.len(bs))), Equal.trans(Nat, Nat.pow(2n, Nat.mul(8n, M.List.len(bs))), Nat.pow(2n, Nat.add(tb_rest, pad_r)), Nat.mul(Nat.mul(sh, Nat.pow(32n, M.List.len(rest))), Nat.pow(2n, pad_r)), Equal.cong(Nat, Nat, x => Nat.pow(2n, x), Nat.mul(8n, M.List.len(bs)), Nat.add(tb_rest, pad_r), Equal.trans(Nat, Nat.mul(8n, M.List.len(bs)), Nat.mul(8n, Nat.div(Nat.add(tb_rest, 7n), 8n)), Nat.add(tb_rest, pad_r), Equal.cong(Nat, Nat, x => Nat.mul(8n, x), M.List.len(bs), Nat.div(Nat.add(tb_rest, 7n), 8n), ih_len), total_bits_pad_spec(tb_rest))), Equal.trans(Nat, Nat.pow(2n, Nat.add(tb_rest, pad_r)), Nat.mul(Nat.pow(2n, tb_rest), Nat.pow(2n, pad_r)), Nat.mul(Nat.mul(sh, Nat.pow(32n, M.List.len(rest))), Nat.pow(2n, pad_r)), pow_add(2n, tb_rest, pad_r), Equal.cong(Nat, Nat, x => Nat.mul(x, Nat.pow(2n, pad_r)), Nat.pow(2n, tb_rest), Nat.mul(sh, Nat.pow(32n, M.List.len(rest))), Equal.trans(Nat, Nat.pow(2n, tb_rest), Nat.mul(sh, Nat.pow(2n, Nat.mul(5n, M.List.len(rest)))), Nat.mul(sh, Nat.pow(32n, M.List.len(rest))), pow_add(2n, bits2, Nat.mul(5n, M.List.len(rest))), Equal.cong(Nat, Nat, x => Nat.mul(sh, x), Nat.pow(2n, Nat.mul(5n, M.List.len(rest))), Nat.pow(32n, M.List.len(rest)), pow_mul(2n, 5n, M.List.len(rest))))))))
      +p32 = Nat.pow(32n, M.List.len(rest))
      +v_rem = M.Bech32.bits_val_acc(rest, 32n, rem)
      +v_0 = M.Bech32.bits_val_acc(rest, 32n, 0n)
      +v_acc1 = M.Bech32.bits_val_acc(rest, 32n, acc1)
      # byte * (sh * p32) + v_rem == (byte * sh + rem) * p32 + v_0 == acc1 * p32 + v_0 == v_acc1
      +inner_eq = Equal.trans(Nat, Nat.add(Nat.mul(byte, Nat.mul(sh, p32)), v_rem), Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.add(Nat.mul(rem, p32), v_0)), v_acc1, Equal.trans(Nat, Nat.add(Nat.mul(byte, Nat.mul(sh, p32)), v_rem), Nat.add(Nat.mul(Nat.mul(byte, sh), p32), v_rem), Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.add(Nat.mul(rem, p32), v_0)), Equal.cong(Nat, Nat, x => Nat.add(x, v_rem), Nat.mul(byte, Nat.mul(sh, p32)), Nat.mul(Nat.mul(byte, sh), p32), Equal.sym(Nat, Nat.mul(Nat.mul(byte, sh), p32), Nat.mul(byte, Nat.mul(sh, p32)), mul_assoc(byte, sh, p32))), Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(Nat.mul(byte, sh), p32), x), v_rem, Nat.add(Nat.mul(rem, p32), v_0), bits_val_acc_shift(rest, 32n, rem))), Equal.trans(Nat, Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.add(Nat.mul(rem, p32), v_0)), Nat.add(Nat.mul(acc1, p32), v_0), v_acc1, Equal.trans(Nat, Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.add(Nat.mul(rem, p32), v_0)), Nat.add(Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.mul(rem, p32)), v_0), Nat.add(Nat.mul(acc1, p32), v_0), Equal.sym(Nat, Nat.add(Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.mul(rem, p32)), v_0), Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.add(Nat.mul(rem, p32), v_0)), N.add_assoc(Nat.mul(Nat.mul(byte, sh), p32), Nat.mul(rem, p32), v_0)), Equal.cong(Nat, Nat, x => Nat.add(x, v_0), Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.mul(rem, p32)), Nat.mul(acc1, p32), Equal.trans(Nat, Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.mul(rem, p32)), Nat.mul(Nat.add(Nat.mul(byte, sh), rem), p32), Nat.mul(acc1, p32), Equal.sym(Nat, Nat.mul(Nat.add(Nat.mul(byte, sh), rem), p32), Nat.add(Nat.mul(Nat.mul(byte, sh), p32), Nat.mul(rem, p32)), A.mul_add_distr_r(Nat.mul(byte, sh), rem, p32)), Equal.cong(Nat, Nat, x => Nat.mul(x, p32), Nat.add(Nat.mul(byte, sh), rem), acc1, divmod_spec_pos(acc1, sh, pow2_pos(bits2)))))), Equal.sym(Nat, v_acc1, Nat.add(Nat.mul(acc1, p32), v_0), bits_val_acc_shift(rest, 32n, acc1))))
      +lhs_val = M.Bech32.bytes_val(Con{byte, bs})
      +val_eq1 = Equal.trans(Nat, lhs_val, Nat.add(Nat.mul(byte, Nat.pow(256n, M.List.len(bs))), M.Bech32.bytes_val(bs)), Nat.mul(v_acc1, Nat.pow(2n, pad_r)), bits_val_acc_shift(bs, 256n, byte), Equal.trans(Nat, Nat.add(Nat.mul(byte, Nat.pow(256n, M.List.len(bs))), M.Bech32.bytes_val(bs)), Nat.add(Nat.mul(Nat.mul(byte, Nat.mul(sh, p32)), Nat.pow(2n, pad_r)), Nat.mul(v_rem, Nat.pow(2n, pad_r))), Nat.mul(v_acc1, Nat.pow(2n, pad_r)), Equal.trans(Nat, Nat.add(Nat.mul(byte, Nat.pow(256n, M.List.len(bs))), M.Bech32.bytes_val(bs)), Nat.add(Nat.mul(byte, Nat.mul(Nat.mul(sh, p32), Nat.pow(2n, pad_r))), Nat.mul(v_rem, Nat.pow(2n, pad_r))), Nat.add(Nat.mul(Nat.mul(byte, Nat.mul(sh, p32)), Nat.pow(2n, pad_r)), Nat.mul(v_rem, Nat.pow(2n, pad_r))), Equal.trans(Nat, Nat.add(Nat.mul(byte, Nat.pow(256n, M.List.len(bs))), M.Bech32.bytes_val(bs)), Nat.add(Nat.mul(byte, Nat.mul(Nat.mul(sh, p32), Nat.pow(2n, pad_r))), M.Bech32.bytes_val(bs)), Nat.add(Nat.mul(byte, Nat.mul(Nat.mul(sh, p32), Nat.pow(2n, pad_r))), Nat.mul(v_rem, Nat.pow(2n, pad_r))), Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(byte, x), M.Bech32.bytes_val(bs)), Nat.pow(256n, M.List.len(bs)), Nat.mul(Nat.mul(sh, p32), Nat.pow(2n, pad_r)), pow256), Equal.cong(Nat, Nat, x => Nat.add(Nat.mul(byte, Nat.mul(Nat.mul(sh, p32), Nat.pow(2n, pad_r))), x), M.Bech32.bytes_val(bs), Nat.mul(v_rem, Nat.pow(2n, pad_r)), ih_val)), Equal.cong(Nat, Nat, x => Nat.add(x, Nat.mul(v_rem, Nat.pow(2n, pad_r))), Nat.mul(byte, Nat.mul(Nat.mul(sh, p32), Nat.pow(2n, pad_r))), Nat.mul(Nat.mul(byte, Nat.mul(sh, p32)), Nat.pow(2n, pad_r)), Equal.sym(Nat, Nat.mul(Nat.mul(byte, Nat.mul(sh, p32)), Nat.pow(2n, pad_r)), Nat.mul(byte, Nat.mul(Nat.mul(sh, p32), Nat.pow(2n, pad_r))), mul_assoc(byte, Nat.mul(sh, p32), Nat.pow(2n, pad_r))))), Equal.trans(Nat, Nat.add(Nat.mul(Nat.mul(byte, Nat.mul(sh, p32)), Nat.pow(2n, pad_r)), Nat.mul(v_rem, Nat.pow(2n, pad_r))), Nat.mul(Nat.add(Nat.mul(byte, Nat.mul(sh, p32)), v_rem), Nat.pow(2n, pad_r)), Nat.mul(v_acc1, Nat.pow(2n, pad_r)), Equal.sym(Nat, Nat.mul(Nat.add(Nat.mul(byte, Nat.mul(sh, p32)), v_rem), Nat.pow(2n, pad_r)), Nat.add(Nat.mul(Nat.mul(byte, Nat.mul(sh, p32)), Nat.pow(2n, pad_r)), Nat.mul(v_rem, Nat.pow(2n, pad_r))), A.mul_add_distr_r(Nat.mul(byte, Nat.mul(sh, p32)), v_rem, Nat.pow(2n, pad_r))), Equal.cong(Nat, Nat, x => Nat.mul(x, Nat.pow(2n, pad_r)), Nat.add(Nat.mul(byte, Nat.mul(sh, p32)), v_rem), v_acc1, inner_eq))))
      +val_eq = Equal.trans(Nat, lhs_val, Nat.mul(v_acc1, Nat.pow(2n, pad_r)), Nat.mul(v_acc1, Nat.pow(2n, M.Bech32.pad_bits_total(tb_cur))), val_eq1, Equal.cong(Nat, Nat, x => Nat.mul(v_acc1, Nat.pow(2n, x)), pad_r, M.Bech32.pad_bits_total(tb_cur), Equal.sym(Nat, M.Bech32.pad_bits_total(tb_cur), pad_r, pad_eq)))
      +val_ok = Equal.trans(Bool, Nat.is_eq(lhs_val, Nat.mul(v_acc1, Nat.pow(2n, M.Bech32.pad_bits_total(tb_cur)))), Nat.is_eq(lhs_val, lhs_val), True{}, Equal.cong(Nat, Bool, x => Nat.is_eq(lhs_val, x), Nat.mul(v_acc1, Nat.pow(2n, M.Bech32.pad_bits_total(tb_cur))), lhs_val, Equal.sym(Nat, lhs_val, Nat.mul(v_acc1, Nat.pow(2n, M.Bech32.pad_bits_total(tb_cur))), val_eq)), N.is_eq_same(lhs_val))
      +res_cur = and_intro(Nat.is_eq(lhs_val, Nat.mul(v_acc1, Nat.pow(2n, M.Bech32.pad_bits_total(tb_cur)))), Bool.and(Nat.is_eq(1n+M.List.len(bs), Nat.div(Nat.add(tb_cur, 7n), 8n)), M.Bech32.all_lt(Con{byte, bs}, 256n)), val_ok, and_intro(Nat.is_eq(1n+M.List.len(bs), Nat.div(Nat.add(tb_cur, 7n), 8n)), M.Bech32.all_lt(Con{byte, bs}, 256n), len_ok, rng_ok))
      %Equal.sym(Nat, Nat.mul(5n, 1n+M.List.len(rest)), Nat.add(5n, Nat.mul(5n, M.List.len(rest))), A.mul_succ_r(5n, M.List.len(rest))) : {Bool.and(Nat.is_eq(lhs_val, Nat.mul(v_acc1, Nat.pow(2n, M.Bech32.pad_bits_total(Nat.add(bits, _))))), Bool.and(Nat.is_eq(1n+M.List.len(bs), Nat.div(Nat.add(Nat.add(bits, _), 7n), 8n)), M.Bech32.all_lt(Con{byte, bs}, 256n))) == True{} : Bool}
      res_cur

def acc_lt_1_is_0(+acc: Nat, h: {Nat.is_lt(acc, 1n) == True{} : Bool}) -> {acc == 0n : Nat}:
  match acc:
    case 0n:
      {==}
    case 1n+ap:
      Empty.absurd({1n+ap == 0n : Nat}, lt_zero_absurd(ap, h))

def finish_pad_lt_256(+acc: Nat, +k: Nat, +bp: Nat, hacc: {Nat.is_lt(acc, Nat.pow(2n, 1n+bp)) == True{} : Bool}, keq: {Nat.add(1n+bp, k) == 8n : Nat}) -> {Nat.is_lt(Nat.mul(acc, Nat.pow(2n, k)), 256n) == True{} : Bool}:
  # acc + 1 <= 2^(1+bp) ==> (acc+1)*2^k <= 2^(1+bp)*2^k = 2^8 = 256 ==> acc*2^k + 1 <= (acc+1)*2^k <= 256
  +h1 = lt_to_succ_le(acc, Nat.pow(2n, 1n+bp), hacc)
  +h2 = A.le_mul_mono_r(1n+acc, Nat.pow(2n, 1n+bp), Nat.pow(2n, k), h1)
  +p_eq = Equal.trans(Nat, Nat.mul(Nat.pow(2n, 1n+bp), Nat.pow(2n, k)), Nat.pow(2n, Nat.add(1n+bp, k)), 256n, Equal.sym(Nat, Nat.pow(2n, Nat.add(1n+bp, k)), Nat.mul(Nat.pow(2n, 1n+bp), Nat.pow(2n, k)), pow_add(2n, 1n+bp, k)), Equal.cong(Nat, Nat, x => Nat.pow(2n, x), Nat.add(1n+bp, k), 8n, keq))
  +h2b = Equal.trans(Bool, Nat.is_le(Nat.mul(1n+acc, Nat.pow(2n, k)), 256n), Nat.is_le(Nat.mul(1n+acc, Nat.pow(2n, k)), Nat.mul(Nat.pow(2n, 1n+bp), Nat.pow(2n, k))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.mul(1n+acc, Nat.pow(2n, k)), x), 256n, Nat.mul(Nat.pow(2n, 1n+bp), Nat.pow(2n, k)), Equal.sym(Nat, Nat.mul(Nat.pow(2n, 1n+bp), Nat.pow(2n, k)), 256n, p_eq)), h2)
  +h3 = A.le_add_mono(1n, Nat.pow(2n, k), Nat.mul(acc, Nat.pow(2n, k)), Nat.mul(acc, Nat.pow(2n, k)), pow2_pos(k), A.le_refl(Nat.mul(acc, Nat.pow(2n, k))))
  succ_le_to_lt(Nat.mul(acc, Nat.pow(2n, k)), 256n, A.le_trans(1n+Nat.mul(acc, Nat.pow(2n, k)), Nat.mul(1n+acc, Nat.pow(2n, k)), 256n, h3, h2b))

def finish_pad_inv(+acc: Nat, +bp: Nat, +k: Nat, +hacc: {Nat.is_lt(acc, Nat.pow(2n, 1n+bp)) == True{} : Bool}, +keq: {Nat.add(1n+bp, k) == 8n : Nat}, +sk: {Nat.sub(8n, 1n+bp) == k : Nat}, +pk: {M.Bech32.pad_bits_total(1n+bp) == k : Nat}, +l1: {Nat.div(Nat.add(1n+bp, 7n), 8n) == 1n : Nat}) -> {conv_inv(Nil{}, acc, 1n+bp, M.Bech32.finish_pad(acc, 1n+bp)) == True{} : Bool}:
  +byte = Nat.mul(acc, Nat.pow(2n, Nat.sub(8n, 1n+bp)))
  +lt256_k = finish_pad_lt_256(acc, k, bp, hacc, keq)
  +lt256 = Equal.trans(Bool, Nat.is_lt(byte, 256n), Nat.is_lt(Nat.mul(acc, Nat.pow(2n, k)), 256n), True{}, Equal.cong(Nat, Bool, x => Nat.is_lt(Nat.mul(acc, Nat.pow(2n, x)), 256n), Nat.sub(8n, 1n+bp), k, sk), lt256_k)
  +b_eq = Equal.trans(Nat, Nat.sub(8n, 1n+bp), k, M.Bech32.pad_bits_total(1n+bp), sk, Equal.sym(Nat, M.Bech32.pad_bits_total(1n+bp), k, pk))
  +tb_z = N.add_zero(1n+bp)
  %Equal.sym(Nat, Nat.add(1n+bp, 0n), 1n+bp, tb_z) : {Bool.and(Nat.is_eq(byte, Nat.mul(acc, Nat.pow(2n, M.Bech32.pad_bits_total(_)))), Bool.and(Nat.is_eq(1n, Nat.div(Nat.add(_, 7n), 8n)), Bool.and(Nat.is_lt(byte, 256n), True{}))) == True{} : Bool}
  %Equal.sym(Nat, Nat.div(Nat.add(1n+bp, 7n), 8n), 1n, l1) : {Bool.and(Nat.is_eq(byte, Nat.mul(acc, Nat.pow(2n, M.Bech32.pad_bits_total(1n+bp)))), Bool.and(Nat.is_eq(1n, _), Bool.and(Nat.is_lt(byte, 256n), True{}))) == True{} : Bool}
  %Equal.sym(Nat, Nat.sub(8n, 1n+bp), M.Bech32.pad_bits_total(1n+bp), b_eq) : {Bool.and(Nat.is_eq(Nat.mul(acc, Nat.pow(2n, _)), Nat.mul(acc, Nat.pow(2n, M.Bech32.pad_bits_total(1n+bp)))), Bool.and(True{}, Bool.and(Nat.is_lt(byte, 256n), True{}))) == True{} : Bool}
  +v_ok = N.is_eq_same(Nat.mul(acc, Nat.pow(2n, M.Bech32.pad_bits_total(1n+bp))))
  and_intro(Nat.is_eq(Nat.mul(acc, Nat.pow(2n, M.Bech32.pad_bits_total(1n+bp))), Nat.mul(acc, Nat.pow(2n, M.Bech32.pad_bits_total(1n+bp)))), Bool.and(True{}, Bool.and(Nat.is_lt(byte, 256n), True{})), v_ok, and_intro(Nat.is_lt(byte, 256n), True{}, lt256, {==}))

def conv_noemit_lift(+v: Nat, +rest: +List<Nat>, +acc: Nat, +bits: Nat, +res: Maybe<&2, +List<Nat>>, ih: {conv_inv(rest, Nat.add(Nat.mul(acc, 32n), v), Nat.add(bits, 5n), res) == True{} : Bool}) -> {conv_inv(Con{v, rest}, acc, bits, res) == True{} : Bool}:
  match res:
    case None{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(ih))
    case Some{bs}:
      +tb_eq = Equal.trans(Nat, Nat.add(bits, Nat.mul(5n, 1n+M.List.len(rest))), Nat.add(bits, Nat.add(5n, Nat.mul(5n, M.List.len(rest)))), Nat.add(Nat.add(bits, 5n), Nat.mul(5n, M.List.len(rest))), Equal.cong(Nat, Nat, x => Nat.add(bits, x), Nat.mul(5n, 1n+M.List.len(rest)), Nat.add(5n, Nat.mul(5n, M.List.len(rest))), A.mul_succ_r(5n, M.List.len(rest))), Equal.sym(Nat, Nat.add(Nat.add(bits, 5n), Nat.mul(5n, M.List.len(rest))), Nat.add(bits, Nat.add(5n, Nat.mul(5n, M.List.len(rest)))), N.add_assoc(bits, 5n, Nat.mul(5n, M.List.len(rest)))))
      Equal.trans(Bool, conv_inv(Con{v, rest}, acc, bits, Some{bs}), conv_inv(rest, Nat.add(Nat.mul(acc, 32n), v), Nat.add(bits, 5n), Some{bs}), True{}, Equal.cong(Nat, Bool, tb => Bool.and(Nat.is_eq(M.Bech32.bytes_val(bs), Nat.mul(M.Bech32.bits_val_acc(rest, 32n, Nat.add(Nat.mul(acc, 32n), v)), Nat.pow(2n, M.Bech32.pad_bits_total(tb)))), Bool.and(Nat.is_eq(M.List.len(bs), Nat.div(Nat.add(tb, 7n), 8n)), M.Bech32.all_lt(bs, 256n))), Nat.add(bits, Nat.mul(5n, 1n+M.List.len(rest))), Nat.add(Nat.add(bits, 5n), Nat.mul(5n, M.List.len(rest))), tb_eq), ih)

def convert_5to8_go_inv(+xs: +List<Nat>, +acc: Nat, +bits: Nat, +valid: {M.Bech32.all_lt(xs, 32n) == True{} : Bool}, +hbits: {Nat.is_lt(bits, 8n) == True{} : Bool}, +hacc: {Nat.is_lt(acc, Nat.pow(2n, bits)) == True{} : Bool}) -> {conv_inv(xs, acc, bits, M.Bech32.convert_5to8_go(xs, acc, bits, True{})) == True{} : Bool}:
  match xs bits:
    case Nil{} 0n:
      +a0 = acc_lt_1_is_0(acc, hacc)
      %Equal.sym(Nat, acc, 0n, a0) : {conv_inv(Nil{}, _, 0n, Some{Nil{}}) == True{} : Bool}
      {==}
    case Nil{} 1n:
      finish_pad_inv(acc, 0n, 7n, hacc, {==}, {==}, {==}, {==})
    case Nil{} 2n:
      finish_pad_inv(acc, 1n, 6n, hacc, {==}, {==}, {==}, {==})
    case Nil{} 3n:
      finish_pad_inv(acc, 2n, 5n, hacc, {==}, {==}, {==}, {==})
    case Nil{} 4n:
      finish_pad_inv(acc, 3n, 4n, hacc, {==}, {==}, {==}, {==})
    case Nil{} 5n:
      finish_pad_inv(acc, 4n, 3n, hacc, {==}, {==}, {==}, {==})
    case Nil{} 6n:
      finish_pad_inv(acc, 5n, 2n, hacc, {==}, {==}, {==}, {==})
    case Nil{} 7n:
      finish_pad_inv(acc, 6n, 1n, hacc, {==}, {==}, {==}, {==})
    case Nil{} 8n+bp:
      Empty.absurd({conv_inv(Nil{}, acc, 8n+bp, M.Bech32.finish_pad(acc, 8n+bp)) == True{} : Bool}, lt_zero_absurd(bp, hbits))
    case Con{v, rest} 0n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 0n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 0n, M.Bech32.step_valid(_, v, acc, 0n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +ih = convert_5to8_go_inv(rest, Nat.add(Nat.mul(acc, 32n), v), 5n, hrest, {==}, hacc1)
      conv_noemit_lift(v, rest, acc, 0n, M.Bech32.convert_5to8_go(rest, Nat.add(Nat.mul(acc, 32n), v), 5n, True{}), ih)
    case Con{v, rest} 1n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 1n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 1n, M.Bech32.step_valid(_, v, acc, 1n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +ih = convert_5to8_go_inv(rest, Nat.add(Nat.mul(acc, 32n), v), 6n, hrest, {==}, hacc1)
      conv_noemit_lift(v, rest, acc, 1n, M.Bech32.convert_5to8_go(rest, Nat.add(Nat.mul(acc, 32n), v), 6n, True{}), ih)
    case Con{v, rest} 2n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 2n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 2n, M.Bech32.step_valid(_, v, acc, 2n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +ih = convert_5to8_go_inv(rest, Nat.add(Nat.mul(acc, 32n), v), 7n, hrest, {==}, hacc1)
      conv_noemit_lift(v, rest, acc, 2n, M.Bech32.convert_5to8_go(rest, Nat.add(Nat.mul(acc, 32n), v), 7n, True{}), ih)
    case Con{v, rest} 3n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 3n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 3n, M.Bech32.step_valid(_, v, acc, 3n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +acc1 = Nat.add(Nat.mul(acc, 32n), v)
      +ih = convert_5to8_go_inv(rest, Nat.mod(acc1, 1n), 0n, hrest, {==}, mod_lt_of_pos(acc1, 1n, {==}))
      conv_emit_lift(v, rest, acc, 3n, 0n, M.Bech32.convert_5to8_go(rest, Nat.mod(acc1, 1n), 0n, True{}), {==}, hacc1, ih)
    case Con{v, rest} 4n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 4n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 4n, M.Bech32.step_valid(_, v, acc, 4n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +acc1 = Nat.add(Nat.mul(acc, 32n), v)
      +ih = convert_5to8_go_inv(rest, Nat.mod(acc1, 2n), 1n, hrest, {==}, mod_lt_of_pos(acc1, 2n, {==}))
      conv_emit_lift(v, rest, acc, 4n, 1n, M.Bech32.convert_5to8_go(rest, Nat.mod(acc1, 2n), 1n, True{}), {==}, hacc1, ih)
    case Con{v, rest} 5n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 5n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 5n, M.Bech32.step_valid(_, v, acc, 5n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +acc1 = Nat.add(Nat.mul(acc, 32n), v)
      +ih = convert_5to8_go_inv(rest, Nat.mod(acc1, 4n), 2n, hrest, {==}, mod_lt_of_pos(acc1, 4n, {==}))
      conv_emit_lift(v, rest, acc, 5n, 2n, M.Bech32.convert_5to8_go(rest, Nat.mod(acc1, 4n), 2n, True{}), {==}, hacc1, ih)
    case Con{v, rest} 6n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 6n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 6n, M.Bech32.step_valid(_, v, acc, 6n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +acc1 = Nat.add(Nat.mul(acc, 32n), v)
      +ih = convert_5to8_go_inv(rest, Nat.mod(acc1, 8n), 3n, hrest, {==}, mod_lt_of_pos(acc1, 8n, {==}))
      conv_emit_lift(v, rest, acc, 6n, 3n, M.Bech32.convert_5to8_go(rest, Nat.mod(acc1, 8n), 3n, True{}), {==}, hacc1, ih)
    case Con{v, rest} 7n:
      +hv = and_true_l(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hrest = and_true_r(Nat.is_lt(v, 32n), M.Bech32.all_lt(rest, 32n), valid)
      +hacc1 = acc_step_bound(acc, v, 7n, hacc, hv)
      %Equal.sym(Bool, Nat.is_lt(v, 32n), True{}, hv) : {conv_inv(Con{v, rest}, acc, 7n, M.Bech32.step_valid(_, v, acc, 7n, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}
      +acc1 = Nat.add(Nat.mul(acc, 32n), v)
      +ih = convert_5to8_go_inv(rest, Nat.mod(acc1, 16n), 4n, hrest, {==}, mod_lt_of_pos(acc1, 16n, {==}))
      conv_emit_lift(v, rest, acc, 7n, 4n, M.Bech32.convert_5to8_go(rest, Nat.mod(acc1, 16n), 4n, True{}), {==}, hacc1, ih)
    case Con{v, rest} 8n+bp:
      Empty.absurd({conv_inv(Con{v, rest}, acc, 8n+bp, M.Bech32.step_valid(Nat.is_lt(v, 32n), v, acc, 8n+bp, rest, True{}, +a => +b => +p => M.Bech32.convert_5to8_go(rest, a, b, p))) == True{} : Bool}, lt_zero_absurd(bp, hbits))

def conv_inv_eq_conserved(+xs: +List<Nat>, +res: Maybe<&2, +List<Nat>>) -> {Laws.bech32_conserved(xs, res) == conv_inv(xs, 0n, 0n, res) : Bool}:
  match res:
    case None{}:
      {==}
    case Some{bs}:
      {==}

# Law 11: bech32_5to8_bitstream_conserved
def Laws.bech32_5to8_bitstream_conserved(xs, valid):
  Equal.trans(Bool, Laws.bech32_conserved(xs, M.Bech32.convert_5to8(xs, True{})), conv_inv(xs, 0n, 0n, M.Bech32.convert_5to8(xs, True{})), True{}, conv_inv_eq_conserved(xs, M.Bech32.convert_5to8(xs, True{})), convert_5to8_go_inv(xs, 0n, 0n, valid, {==}, {==}))

# Laws 12 & 13 helpers: exact character length bounds for 20-byte & 10-byte payloads.
def pick_some_is_some(+b: Bool, +bs: +List<Nat>) -> {Laws.maybe_is_some(Bool.pick(Maybe<&2, +List<Nat>>, b, Some{bs}, None{})) == b : Bool}:
  match b:
    case True{}:
      {==}
    case False{}:
      {==}

def decode_ok_of_inv(+xs: +List<Nat>, +want: Nat, +res: Maybe<&2, +List<Nat>>, h: {Laws.bech32_conserved(xs, res) == True{} : Bool}) -> {Laws.maybe_is_some(M.Bech32.check_payload_len(res, want)) == Nat.is_eq(M.Bech32.out_len_pad(M.List.len(xs)), want) : Bool}:
  match res:
    case None{}:
      Empty.absurd({False{} == Nat.is_eq(M.Bech32.out_len_pad(M.List.len(xs)), want) : Bool}, N.false_is_not_true(h))
    case Some{bs}:
      +lr = and_true_r(Nat.is_eq(M.Bech32.bytes_val(bs), Nat.mul(M.Bech32.bits5_val(xs), Nat.pow(2n, M.Bech32.pad_bits(M.List.len(xs))))), Bool.and(Nat.is_eq(M.List.len(bs), M.Bech32.out_len_pad(M.List.len(xs))), M.Bech32.all_lt(bs, 256n)), h)
      +len_b = and_true_l(Nat.is_eq(M.List.len(bs), M.Bech32.out_len_pad(M.List.len(xs))), M.Bech32.all_lt(bs, 256n), lr)
      +len_eq = N.is_eq_sound(M.List.len(bs), M.Bech32.out_len_pad(M.List.len(xs)), len_b)
      %Equal.sym(Nat, M.List.len(bs), M.Bech32.out_len_pad(M.List.len(xs)), len_eq) : {Laws.maybe_is_some(Bool.pick(Maybe<&2, +List<Nat>>, Nat.is_eq(_, want), Some{bs}, None{})) == Nat.is_eq(M.Bech32.out_len_pad(M.List.len(xs)), want) : Bool}
      pick_some_is_some(Nat.is_eq(M.Bech32.out_len_pad(M.List.len(xs)), want), bs)

def gt_to_eq_false(+a: Nat, +b: Nat, gt: {Nat.is_gt(a, b) == True{} : Bool}) -> {Nat.is_eq(a, b) == False{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(gt))
    case 0n 1n+bp:
      Empty.absurd({False{} == False{} : Bool}, N.false_is_not_true(gt))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      gt_to_eq_false(ap, bp, gt)

def ge_ne_to_succ_le(+k: Nat, +n: Nat, le: {Nat.is_le(k, n) == True{} : Bool}, ne: {Nat.is_eq(n, k) == False{} : Bool}) -> {Nat.is_le(1n+k, n) == True{} : Bool}:
  match k n:
    case 0n 0n:
      Empty.absurd({False{} == True{} : Bool}, A.true_is_not_false(ne))
    case 0n 1n+np:
      A.le_zero(np)
    case 1n+kp 0n:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(le))
    case 1n+kp 1n+np:
      ge_ne_to_succ_le(kp, np, le, ne)

def out_len_20_ge31(+e31: Bool, +e32: Bool, +n: Nat, ge31: {Nat.is_le(31n, n) == True{} : Bool}, h31: {Nat.is_eq(n, 31n) == e31 : Bool}, h32: {Nat.is_eq(n, 32n) == e32 : Bool}) -> {Nat.is_eq(M.Bech32.out_len_pad(n), 20n) == Bool.or(e31, e32) : Bool}:
  match e31 e32:
    case True{} _:
      +eq = N.is_eq_sound(n, 31n, h31)
      %Equal.sym(Nat, n, 31n, eq) : {Nat.is_eq(M.Bech32.out_len_pad(_), 20n) == True{} : Bool}
      {==}
    case False{} True{}:
      +eq = N.is_eq_sound(n, 32n, h32)
      %Equal.sym(Nat, n, 32n, eq) : {Nat.is_eq(M.Bech32.out_len_pad(_), 20n) == True{} : Bool}
      {==}
    case False{} False{}:
      # n >= 31, n != 31, n != 32 ==> n >= 33 ==> 5*n + 7 >= 172 ==> div >= 21 > 20
      +ge32 = ge_ne_to_succ_le(31n, n, ge31, h31)
      +ge33 = ge_ne_to_succ_le(32n, n, ge32, h32)
      +m_ge = A.le_add_mono(165n, Nat.mul(5n, n), 7n, 7n, A.le_mul_mono_l(5n, 33n, n, ge33), A.le_refl(7n))
      +d_ge = A.div_mono_dividend(172n, Nat.add(Nat.mul(5n, n), 7n), 8n, m_ge)
      +d_gt = Equal.trans(Bool, Nat.is_gt(M.Bech32.out_len_pad(n), 20n), Nat.is_lt(20n, M.Bech32.out_len_pad(n)), True{}, A.cmp_swap_lt_gt(M.Bech32.out_len_pad(n), 20n), succ_le_to_lt(20n, M.Bech32.out_len_pad(n), d_ge))
      gt_to_eq_false(M.Bech32.out_len_pad(n), 20n, d_gt)

def out_len_20_iff_go(+le30: Bool, +n: Nat, +e30: {Nat.is_le(n, 30n) == le30 : Bool}) -> {Nat.is_eq(M.Bech32.out_len_pad(n), 20n) == Bool.or(Nat.is_eq(n, 31n), Nat.is_eq(n, 32n)) : Bool}:
  match le30:
    case True{}:
      # n <= 30 ==> 5*n + 7 <= 157 ==> div(5*n+7, 8) <= 19 < 20
      +m_le = A.le_add_mono(Nat.mul(5n, n), Nat.mul(5n, 30n), 7n, 7n, A.le_mul_mono_l(5n, n, 30n, e30), A.le_refl(7n))
      +d_le = A.div_mono_dividend(Nat.add(Nat.mul(5n, n), 7n), 157n, 8n, m_le)
      +d_lt = succ_le_to_lt(M.Bech32.out_len_pad(n), 20n, d_le)
      +lhs_f = lt_to_eq_false(M.Bech32.out_len_pad(n), 20n, d_lt)
      +n_lt31 = succ_le_to_lt(n, 31n, e30)
      +n_lt32 = lt_le_trans(n, 31n, 32n, n_lt31, {==})
      +r1 = lt_to_eq_false(n, 31n, n_lt31)
      +r2 = lt_to_eq_false(n, 32n, n_lt32)
      %Equal.sym(Bool, Nat.is_eq(n, 31n), False{}, r1) : {Nat.is_eq(M.Bech32.out_len_pad(n), 20n) == Bool.or(_, Nat.is_eq(n, 32n)) : Bool}
      %Equal.sym(Bool, Nat.is_eq(n, 32n), False{}, r2) : {Nat.is_eq(M.Bech32.out_len_pad(n), 20n) == _ : Bool}
      lhs_f
    case False{}:
      +ge31 = A.le_false_to_succ_le(n, 30n, e30)
      out_len_20_ge31(Nat.is_eq(n, 31n), Nat.is_eq(n, 32n), n, ge31, {==}, {==})

def out_len_10_ge15(+e15: Bool, +e16: Bool, +n: Nat, ge15: {Nat.is_le(15n, n) == True{} : Bool}, h15: {Nat.is_eq(n, 15n) == e15 : Bool}, h16: {Nat.is_eq(n, 16n) == e16 : Bool}) -> {Nat.is_eq(M.Bech32.out_len_pad(n), 10n) == Bool.or(e15, e16) : Bool}:
  match e15 e16:
    case True{} _:
      +eq = N.is_eq_sound(n, 15n, h15)
      %Equal.sym(Nat, n, 15n, eq) : {Nat.is_eq(M.Bech32.out_len_pad(_), 10n) == True{} : Bool}
      {==}
    case False{} True{}:
      +eq = N.is_eq_sound(n, 16n, h16)
      %Equal.sym(Nat, n, 16n, eq) : {Nat.is_eq(M.Bech32.out_len_pad(_), 10n) == True{} : Bool}
      {==}
    case False{} False{}:
      +ge16 = ge_ne_to_succ_le(15n, n, ge15, h15)
      +ge17 = ge_ne_to_succ_le(16n, n, ge16, h16)
      +m_ge = A.le_add_mono(85n, Nat.mul(5n, n), 7n, 7n, A.le_mul_mono_l(5n, 17n, n, ge17), A.le_refl(7n))
      +d_ge = A.div_mono_dividend(92n, Nat.add(Nat.mul(5n, n), 7n), 8n, m_ge)
      +d_gt = Equal.trans(Bool, Nat.is_gt(M.Bech32.out_len_pad(n), 10n), Nat.is_lt(10n, M.Bech32.out_len_pad(n)), True{}, A.cmp_swap_lt_gt(M.Bech32.out_len_pad(n), 10n), succ_le_to_lt(10n, M.Bech32.out_len_pad(n), d_ge))
      gt_to_eq_false(M.Bech32.out_len_pad(n), 10n, d_gt)

def out_len_10_iff_go(+le14: Bool, +n: Nat, +e14: {Nat.is_le(n, 14n) == le14 : Bool}) -> {Nat.is_eq(M.Bech32.out_len_pad(n), 10n) == Bool.or(Nat.is_eq(n, 15n), Nat.is_eq(n, 16n)) : Bool}:
  match le14:
    case True{}:
      +m_le = A.le_add_mono(Nat.mul(5n, n), Nat.mul(5n, 14n), 7n, 7n, A.le_mul_mono_l(5n, n, 14n, e14), A.le_refl(7n))
      +d_le = A.div_mono_dividend(Nat.add(Nat.mul(5n, n), 7n), 77n, 8n, m_le)
      +d_lt = succ_le_to_lt(M.Bech32.out_len_pad(n), 10n, d_le)
      +lhs_f = lt_to_eq_false(M.Bech32.out_len_pad(n), 10n, d_lt)
      +n_lt15 = succ_le_to_lt(n, 15n, e14)
      +n_lt16 = lt_le_trans(n, 15n, 16n, n_lt15, {==})
      +r1 = lt_to_eq_false(n, 15n, n_lt15)
      +r2 = lt_to_eq_false(n, 16n, n_lt16)
      %Equal.sym(Bool, Nat.is_eq(n, 15n), False{}, r1) : {Nat.is_eq(M.Bech32.out_len_pad(n), 10n) == Bool.or(_, Nat.is_eq(n, 16n)) : Bool}
      %Equal.sym(Bool, Nat.is_eq(n, 16n), False{}, r2) : {Nat.is_eq(M.Bech32.out_len_pad(n), 10n) == _ : Bool}
      lhs_f
    case False{}:
      +ge15 = A.le_false_to_succ_le(n, 14n, e14)
      out_len_10_ge15(Nat.is_eq(n, 15n), Nat.is_eq(n, 16n), n, ge15, {==}, {==})

# Law 12: bech32_address_payload_len_exact
def Laws.bech32_address_payload_len_exact(xs, valid):
  +inv = Laws.bech32_5to8_bitstream_conserved(xs, valid)
  +h1 = decode_ok_of_inv(xs, 20n, M.Bech32.convert_5to8(xs, True{}), inv)
  +h2 = out_len_20_iff_go(Nat.is_le(M.List.len(xs), 30n), M.List.len(xs), {==})
  Equal.trans(Bool, Laws.maybe_is_some(M.Bech32.decode_payload(xs, 20n)), Nat.is_eq(M.Bech32.out_len_pad(M.List.len(xs)), 20n), Bool.or(Nat.is_eq(M.List.len(xs), 31n), Nat.is_eq(M.List.len(xs), 32n)), h1, h2)

# Law 13: bech32_zts_payload_len_exact
def Laws.bech32_zts_payload_len_exact(xs, valid):
  +inv = Laws.bech32_5to8_bitstream_conserved(xs, valid)
  +h1 = decode_ok_of_inv(xs, 10n, M.Bech32.convert_5to8(xs, True{}), inv)
  +h2 = out_len_10_iff_go(Nat.is_le(M.List.len(xs), 14n), M.List.len(xs), {==})
  Equal.trans(Bool, Laws.maybe_is_some(M.Bech32.decode_payload(xs, 10n)), Nat.is_eq(M.Bech32.out_len_pad(M.List.len(xs)), 10n), Bool.or(Nat.is_eq(M.List.len(xs), 15n), Nat.is_eq(M.List.len(xs), 16n)), h1, h2)

# =============================================================================
# 4. Proofs for Laws 14-15 (ABI Issue #269 dynamic-array aliasing DoS guard)
# =============================================================================

def alias_post_sum(+out: M.AliasOut, +want: Nat, +total_len: Nat) -> Bool:
  match out:
    case M.AliasRefused{}:
      True{}
    case M.AliasAccepted{d, c}:
      Bool.and(Nat.is_eq(d, want), Nat.is_le(d, total_len))

def alias_reassoc(+out: M.AliasOut, +decoded: Nat, +len: Nat, +srest: Nat, +total_len: Nat, h: {alias_post_sum(out, Nat.add(Nat.add(decoded, len), srest), total_len) == True{} : Bool}) -> {alias_post_sum(out, Nat.add(decoded, Nat.add(len, srest)), total_len) == True{} : Bool}:
  Equal.trans(Bool, alias_post_sum(out, Nat.add(decoded, Nat.add(len, srest)), total_len), alias_post_sum(out, Nat.add(Nat.add(decoded, len), srest), total_len), True{}, Equal.cong(Nat, Bool, w => alias_post_sum(out, w, total_len), Nat.add(decoded, Nat.add(len, srest)), Nat.add(Nat.add(decoded, len), srest), Equal.sym(Nat, Nat.add(Nat.add(decoded, len), srest), Nat.add(decoded, Nat.add(len, srest)), N.add_assoc(decoded, len, srest))), h)

def alias_step_ok(+ok: Bool, +off: Nat, +len: Nat, +rest: +List<M.DynElem>, +total_len: Nat, +word: Nat, +decoded: Nat, +count: Nat, inv: {Nat.is_le(decoded, total_len) == True{} : Bool}, eok: {Bool.and(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len), Nat.is_le(len, Nat.sub(total_len, decoded))) == ok : Bool}, ih: {Nat.is_le(Nat.add(decoded, len), total_len) == True{} : Bool} -> {alias_post_sum(M.Abi.unpack_dyn_go(rest, total_len, word, Nat.add(decoded, len), 1n+count), Nat.add(Nat.add(decoded, len), M.DynElems.sum_len(rest)), total_len) == True{} : Bool}) -> {alias_post_sum(M.Abi.unpack_dyn_step(ok, Nat.add(decoded, len), 1n+count, +d => +c => M.Abi.unpack_dyn_go(rest, total_len, word, d, c)), Nat.add(decoded, Nat.add(len, M.DynElems.sum_len(rest))), total_len) == True{} : Bool}:
  match ok:
    case False{}:
      {==}
    case True{}:
      +h_bud = and_true_r(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len), Nat.is_le(len, Nat.sub(total_len, decoded)), eok)
      +dl_le1 = A.le_add_mono(decoded, decoded, len, Nat.sub(total_len, decoded), A.le_refl(decoded), h_bud)
      +dl_le = Equal.trans(Bool, Nat.is_le(Nat.add(decoded, len), total_len), Nat.is_le(Nat.add(decoded, len), Nat.add(decoded, Nat.sub(total_len, decoded))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(decoded, len), x), total_len, Nat.add(decoded, Nat.sub(total_len, decoded)), Equal.sym(Nat, Nat.add(decoded, Nat.sub(total_len, decoded)), total_len, add_sub_cancel_l(total_len, decoded, inv))), dl_le1)
      +h_rest = ih(dl_le)
      alias_reassoc(M.Abi.unpack_dyn_go(rest, total_len, word, Nat.add(decoded, len), 1n+count), decoded, len, M.DynElems.sum_len(rest), total_len, h_rest)

def alias_go_inv(+es: +List<M.DynElem>, +total_len: Nat, +word: Nat, +decoded: Nat, +count: Nat, inv: {Nat.is_le(decoded, total_len) == True{} : Bool}) -> {alias_post_sum(M.Abi.unpack_dyn_go(es, total_len, word, decoded, count), Nat.add(decoded, M.DynElems.sum_len(es)), total_len) == True{} : Bool}:
  match es:
    case Nil{}:
      %Equal.sym(Nat, Nat.add(decoded, 0n), decoded, N.add_zero(decoded)) : {Bool.and(Nat.is_eq(decoded, _), Nat.is_le(decoded, total_len)) == True{} : Bool}
      and_intro(Nat.is_eq(decoded, decoded), Nat.is_le(decoded, total_len), N.is_eq_same(decoded), inv)
    case Con{M.DynElem{off, len}, rest}:
      alias_step_ok(Bool.and(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len), Nat.is_le(len, Nat.sub(total_len, decoded))), off, len, rest, total_len, word, decoded, count, inv, {==}, h => alias_go_inv(rest, total_len, word, Nat.add(decoded, len), 1n+count, h))

def alias_post_eq(+out: M.AliasOut, +es: +List<M.DynElem>, +total_len: Nat) -> {Laws.alias_post_ok(out, es, total_len) == alias_post_sum(out, M.DynElems.sum_len(es), total_len) : Bool}:
  match out:
    case M.AliasRefused{}:
      {==}
    case M.AliasAccepted{d, c}:
      {==}

# Law 14: abi_alias_budget_conserved_and_bounded
def Laws.abi_alias_budget_conserved_and_bounded(es, total_len, word):
  Equal.trans(Bool, Laws.alias_post_ok(M.Abi.unpack_dyn(es, total_len, word), es, total_len), alias_post_sum(M.Abi.unpack_dyn(es, total_len, word), M.DynElems.sum_len(es), total_len), True{}, alias_post_eq(M.Abi.unpack_dyn(es, total_len, word), es, total_len), alias_go_inv(es, total_len, word, 0n, 0n, A.le_zero(total_len)))

# Law 15: abi_alias_step_exceeding_rem_refused
def Laws.abi_alias_step_exceeding_rem_refused(off, len, rest, total_len, word, decoded, count, inv, over):
  +bud_f = A.gt_to_le_false(len, Nat.sub(total_len, decoded), over)
  +and_f = Equal.trans(Bool, Bool.and(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len), Nat.is_le(len, Nat.sub(total_len, decoded))), Bool.and(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len), False{}), False{}, Equal.cong(Bool, Bool, x => Bool.and(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len), x), Nat.is_le(len, Nat.sub(total_len, decoded)), False{}, bud_f), A.and_false_r(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len)))
  %Equal.sym(Bool, Bool.and(Nat.is_le(Nat.add(Nat.add(off, word), len), total_len), Nat.is_le(len, Nat.sub(total_len, decoded))), False{}, and_f) : {M.Abi.unpack_dyn_step(_, Nat.add(decoded, len), 1n+count, +d => +c => M.Abi.unpack_dyn_go(rest, total_len, word, d, c)) == M.AliasRefused{} : M.AliasOut}
  {==}

# =============================================================================
# 5. Proofs for Laws 16-18 (PR #339 canonical ABI repack & trailing-bytes)
# =============================================================================

# Law 16: pr339_post_spork_classification
def law16_go(+lt_b: Bool, +data: +List<Nat>, +repacked: +List<Nat>, le_len: {Nat.is_le(M.List.len(repacked), M.List.len(data)) == True{} : Bool}, elt: {Nat.is_lt(M.List.len(repacked), M.List.len(data)) == lt_b : Bool}) -> {M.Abi.check_trailing.some(data, repacked) == Bool.pick(M.RepackOutcome, lt_b, M.ErrTrailingBytes{}, Bool.pick(M.RepackOutcome, M.Bytes.is_eq(repacked, data), M.RepackAccepted{}, M.ErrHashInvalid{})) : M.RepackOutcome}:
  match lt_b:
    case True{}:
      +eq_f = lt_to_eq_false(M.List.len(repacked), M.List.len(data), elt)
      +ne_t = Equal.cong(Bool, Bool, Bool.not, Nat.is_eq(M.List.len(repacked), M.List.len(data)), False{}, eq_f)
      %Equal.sym(Bool, Nat.is_ne(M.List.len(repacked), M.List.len(data)), True{}, ne_t) : {Bool.pick(M.RepackOutcome, _, M.ErrTrailingBytes{}, M.Abi.validate_send(data, Some{repacked})) == M.ErrTrailingBytes{} : M.RepackOutcome}
      {==}
    case False{}:
      +eq_t = lt_false_and_le_to_eq(M.List.len(repacked), M.List.len(data), le_len, elt)
      +ne_f = Equal.cong(Bool, Bool, Bool.not, Nat.is_eq(M.List.len(repacked), M.List.len(data)), True{}, eq_t)
      %Equal.sym(Bool, Nat.is_ne(M.List.len(repacked), M.List.len(data)), False{}, ne_f) : {Bool.pick(M.RepackOutcome, _, M.ErrTrailingBytes{}, M.Abi.validate_send(data, Some{repacked})) == Bool.pick(M.RepackOutcome, M.Bytes.is_eq(repacked, data), M.RepackAccepted{}, M.ErrHashInvalid{}) : M.RepackOutcome}
      {==}

def Laws.pr339_post_spork_classification(data, repacked, long_data, le_len):
  +short_f = A.gt_to_le_false(M.List.len(data), 4n, long_data)
  %Equal.sym(Bool, Nat.is_le(M.List.len(data), 4n), False{}, short_f) : {M.Abi.check_trailing.len(_, data, Some{repacked}) == Bool.pick(M.RepackOutcome, Nat.is_lt(M.List.len(repacked), M.List.len(data)), M.ErrTrailingBytes{}, Bool.pick(M.RepackOutcome, M.Bytes.is_eq(repacked, data), M.RepackAccepted{}, M.ErrHashInvalid{})) : M.RepackOutcome}
  law16_go(Nat.is_lt(M.List.len(repacked), M.List.len(data)), data, repacked, le_len, {==})

# Law 17: pr339_pre_spork_never_trailing
def Laws.pr339_pre_spork_never_trailing(data, repacked):
  {==}

# Law 18: pr339_failed_unpack_defers
def validate_send_some_ok(+eq: Bool) -> {Laws.defer_outcome_ok(Bool.pick(M.RepackOutcome, eq, M.RepackAccepted{}, M.ErrHashInvalid{}), False{}) == True{} : Bool}:
  match eq:
    case True{}:
      {==}
    case False{}:
      {==}

def validate_send_defer_ok(+data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> {Laws.defer_outcome_ok(M.Abi.validate_send(data, unpacked), Laws.maybe_is_none(unpacked)) == True{} : Bool}:
  match unpacked:
    case None{}:
      {==}
    case Some{repacked}:
      validate_send_some_ok(M.Bytes.is_eq(repacked, data))

def law18_true_go(+short: Bool, +data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>, defer: {Bool.or(short, Laws.maybe_is_none(unpacked)) == True{} : Bool}) -> {Laws.defer_outcome_ok(M.Abi.check_trailing.len(short, data, unpacked), Laws.maybe_is_none(unpacked)) == True{} : Bool}:
  match short unpacked:
    case True{} _:
      validate_send_defer_ok(data, unpacked)
    case False{} None{}:
      {==}
    case False{} Some{repacked}:
      Empty.absurd({Laws.defer_outcome_ok(M.Abi.check_trailing.some(data, repacked), False{}) == True{} : Bool}, N.false_is_not_true(defer))

def Laws.pr339_failed_unpack_defers(dp_enforced, data, unpacked, defer):
  match dp_enforced:
    case False{}:
      validate_send_defer_ok(data, unpacked)
    case True{}:
      law18_true_go(Nat.is_le(M.List.len(data), 4n), data, unpacked, defer)
