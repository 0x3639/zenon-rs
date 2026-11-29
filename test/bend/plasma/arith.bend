import Base
import ../ledger/nat.bend as N

# Arithmetic, ordering, multiplication, and Euclidean division lemmas over Nat
# shared by the plasma and rewards proof suites.

# Boolean helpers
# ---------------

law and_false_r:
  for +a: Bool
  {Bool.and(a, False{}) == False{} : Bool}

def and_false_r(a):
  match a:
    case False{}:
      {==}
    case True{}:
      {==}

law or_true_r:
  for +a: Bool
  {Bool.or(a, True{}) == True{} : Bool}

def or_true_r(a):
  match a:
    case False{}:
      {==}
    case True{}:
      {==}

def true_is_not_false(e: {True{} == False{} : Bool}) -> Empty:
  N.false_is_not_true(Equal.sym(Bool, True{}, False{}, e))

# Cmp / ordering conversions
# --------------------------

law cmp_swap_le_ge:
  for +a: Nat
  for +b: Nat
  {Nat.is_ge(a, b) == Nat.is_le(b, a) : Bool}

def cmp_swap_le_ge(a, b):
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      cmp_swap_le_ge(ap, bp)

law cmp_swap_lt_gt:
  for +a: Nat
  for +b: Nat
  {Nat.is_gt(a, b) == Nat.is_lt(b, a) : Bool}

def cmp_swap_lt_gt(a, b):
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      cmp_swap_lt_gt(ap, bp)

law lt_to_ge_false:
  for +a: Nat
  for +b: Nat
  for e: {Nat.is_lt(a, b) == True{} : Bool}
  {Nat.is_ge(a, b) == False{} : Bool}

def lt_to_ge_false(a, b, e):
  match a b:
    case 0n 0n:
      Empty.absurd({Nat.is_ge(0n, 0n) == False{} : Bool}, N.false_is_not_true(e))
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({Nat.is_ge(1n+ap, 0n) == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      lt_to_ge_false(ap, bp, e)

law gt_to_le_false:
  for +a: Nat
  for +b: Nat
  for e: {Nat.is_gt(a, b) == True{} : Bool}
  {Nat.is_le(a, b) == False{} : Bool}

def gt_to_le_false(a, b, e):
  match a b:
    case 0n 0n:
      Empty.absurd({Nat.is_le(0n, 0n) == False{} : Bool}, N.false_is_not_true(e))
    case 0n 1n+bp:
      Empty.absurd({Nat.is_le(0n, 1n+bp) == False{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      gt_to_le_false(ap, bp, e)

law le_zero:
  for +a: Nat
  {Nat.is_le(0n, a) == True{} : Bool}

def le_zero(a):
  match a:
    case 0n:
      {==}
    case 1n+ap:
      {==}

law le_false_to_succ_le:
  for +a: Nat
  for +b: Nat
  for e: {Nat.is_le(a, b) == False{} : Bool}
  {Nat.is_le(1n+b, a) == True{} : Bool}

def le_false_to_succ_le(a, b, e):
  match a b:
    case 0n 0n:
      Empty.absurd({Nat.is_le(1n, 0n) == True{} : Bool}, true_is_not_false(e))
    case 0n 1n+bp:
      Empty.absurd({Nat.is_le(2n+bp, 0n) == True{} : Bool}, true_is_not_false(e))
    case 1n+ap 0n:
      le_zero(ap)
    case 1n+ap 1n+bp:
      le_false_to_succ_le(ap, bp, e)

law le_refl:
  for +a: Nat
  {Nat.is_le(a, a) == True{} : Bool}

def le_refl(a):
  match a:
    case 0n:
      {==}
    case 1n+p:
      le_refl(p)

law le_trans:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for ab: {Nat.is_le(a, b) == True{} : Bool}
  for bc: {Nat.is_le(b, c) == True{} : Bool}
  {Nat.is_le(a, c) == True{} : Bool}

def le_trans(a, b, c, ab, bc):
  match a b c:
    case 0n _ _:
      le_zero(c)
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_le(1n+ap, c) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({Nat.is_le(1n+ap, 0n) == True{} : Bool}, N.false_is_not_true(bc))
    case 1n+ap 1n+bp 1n+cp:
      le_trans(ap, bp, cp, ab, bc)

law ge_trans:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for ab: {Nat.is_ge(a, b) == True{} : Bool}
  for bc: {Nat.is_ge(b, c) == True{} : Bool}
  {Nat.is_ge(a, c) == True{} : Bool}

def ge_trans(a, b, c, ab, bc):
  %Equal.sym(Bool, Nat.is_ge(a, c), Nat.is_le(c, a), cmp_swap_le_ge(a, c)) : {_ == True{} : Bool}
  +le_cb = Equal.trans(Bool, Nat.is_le(c, b), Nat.is_ge(b, c), True{}, Equal.sym(Bool, Nat.is_ge(b, c), Nat.is_le(c, b), cmp_swap_le_ge(b, c)), bc)
  +le_ba = Equal.trans(Bool, Nat.is_le(b, a), Nat.is_ge(a, b), True{}, Equal.sym(Bool, Nat.is_ge(a, b), Nat.is_le(b, a), cmp_swap_le_ge(a, b)), ab)
  le_trans(c, b, a, le_cb, le_ba)

law le_succ:
  for +a: Nat
  {Nat.is_le(a, 1n+a) == True{} : Bool}

def le_succ(a):
  match a:
    case 0n:
      {==}
    case 1n+p:
      le_succ(p)

law le_add_r:
  for +a: Nat
  for +b: Nat
  {Nat.is_le(a, Nat.add(a, b)) == True{} : Bool}

def le_add_r(a, b):
  match a:
    case 0n:
      le_zero(b)
    case 1n+p:
      le_add_r(p, b)

law le_add_l:
  for +a: Nat
  for +b: Nat
  {Nat.is_le(b, Nat.add(a, b)) == True{} : Bool}

def le_add_l(a, b):
  %N.add_comm(b, a) : {Nat.is_le(b, _) == True{} : Bool}
  le_add_r(b, a)

law le_add_mono:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for +d: Nat
  for ab: {Nat.is_le(a, b) == True{} : Bool}
  for cd: {Nat.is_le(c, d) == True{} : Bool}
  {Nat.is_le(Nat.add(a, c), Nat.add(b, d)) == True{} : Bool}

def le_add_mono(a, b, c, d, ab, cd):
  match a b:
    case 0n 0n:
      cd
    case 0n 1n+bp:
      le_trans(c, d, Nat.add(1n+bp, d), cd, le_add_l(1n+bp, d))
    case 1n+ap 0n:
      Empty.absurd({Nat.is_le(1n+Nat.add(ap, c), d) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp:
      le_add_mono(ap, bp, c, d, ab, cd)

law le_add_cancel_r:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for e: {Nat.is_le(Nat.add(a, c), Nat.add(b, c)) == True{} : Bool}
  {Nat.is_le(a, b) == True{} : Bool}

def le_add_cancel_r(a, b, c, e):
  match c:
    case 0n:
      +e1 = Equal.trans(Bool, Nat.is_le(a, Nat.add(b, 0n)), Nat.is_le(Nat.add(a, 0n), Nat.add(b, 0n)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(b, 0n)), a, Nat.add(a, 0n), Equal.sym(Nat, Nat.add(a, 0n), a, N.add_zero(a))), e)
      Equal.trans(Bool, Nat.is_le(a, b), Nat.is_le(a, Nat.add(b, 0n)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(a, x), b, Nat.add(b, 0n), Equal.sym(Nat, Nat.add(b, 0n), b, N.add_zero(b))), e1)
    case 1n+cp:
      +e1 = Equal.trans(Bool, Nat.is_le(1n+Nat.add(a, cp), Nat.add(b, 1n+cp)), Nat.is_le(Nat.add(a, 1n+cp), Nat.add(b, 1n+cp)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(b, 1n+cp)), 1n+Nat.add(a, cp), Nat.add(a, 1n+cp), Equal.sym(Nat, Nat.add(a, 1n+cp), 1n+Nat.add(a, cp), N.add_succ(a, cp))), e)
      +e2 = Equal.trans(Bool, Nat.is_le(1n+Nat.add(a, cp), 1n+Nat.add(b, cp)), Nat.is_le(1n+Nat.add(a, cp), Nat.add(b, 1n+cp)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(1n+Nat.add(a, cp), x), 1n+Nat.add(b, cp), Nat.add(b, 1n+cp), Equal.sym(Nat, Nat.add(b, 1n+cp), 1n+Nat.add(b, cp), N.add_succ(b, cp))), e1)
      le_add_cancel_r(a, b, cp, e2)

law sub_zero:
  for +a: Nat
  {Nat.sub(a, 0n) == a : Nat}

def sub_zero(a):
  match a:
    case 0n:
      {==}
    case 1n+ap:
      {==}

law le_sub_anti:
  for +s: Nat
  for +a: Nat
  for +b: Nat
  for ab: {Nat.is_le(a, b) == True{} : Bool}
  {Nat.is_le(Nat.sub(s, b), Nat.sub(s, a)) == True{} : Bool}

def le_sub_anti(s, a, b, ab):
  match s a b:
    case 0n _ _:
      {==}
    case 1n+sp 0n 0n:
      le_refl(1n+sp)
    case 1n+sp 0n 1n+bp:
      +h = le_sub_anti(sp, 0n, bp, le_zero(bp))
      +h2 = Equal.trans(Bool, Nat.is_le(Nat.sub(sp, bp), sp), Nat.is_le(Nat.sub(sp, bp), Nat.sub(sp, 0n)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.sub(sp, bp), x), sp, Nat.sub(sp, 0n), Equal.sym(Nat, Nat.sub(sp, 0n), sp, sub_zero(sp))), h)
      le_trans(Nat.sub(sp, bp), sp, 1n+sp, h2, le_succ(sp))
    case 1n+sp 1n+ap 0n:
      Empty.absurd({Nat.is_le(1n+sp, Nat.sub(sp, ap)) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+sp 1n+ap 1n+bp:
      le_sub_anti(sp, ap, bp, ab)

law le_min:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for ab: {Nat.is_le(a, b) == True{} : Bool}
  for ac: {Nat.is_le(a, c) == True{} : Bool}
  {Nat.is_le(a, Nat.min(b, c)) == True{} : Bool}

def le_min(a, b, c, ab, ac):
  match a b c:
    case 0n _ _:
      le_zero(Nat.min(b, c))
    case 1n+ap 0n _:
      Empty.absurd({Nat.is_le(1n+ap, 0n) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp 0n:
      Empty.absurd({Nat.is_le(1n+ap, 0n) == True{} : Bool}, N.false_is_not_true(ac))
    case 1n+ap 1n+bp 1n+cp:
      le_min(ap, bp, cp, ab, ac)

law le_max_r:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for ac: {Nat.is_le(a, c) == True{} : Bool}
  {Nat.is_le(a, Nat.max(b, c)) == True{} : Bool}

def le_max_r(a, b, c, ac):
  +c_le_max = Equal.trans(Bool, Nat.is_le(c, Nat.max(b, c)), Nat.is_ge(Nat.max(b, c), c), True{}, Equal.sym(Bool, Nat.is_ge(Nat.max(b, c), c), Nat.is_le(c, Nat.max(b, c)), cmp_swap_le_ge(Nat.max(b, c), c)), Nat.max_ge_r(b, c))
  le_trans(a, c, Nat.max(b, c), ac, c_le_max)

# Multiplication lemmas
# ---------------------

law mul_zero_r:
  for +a: Nat
  {Nat.mul(a, 0n) == 0n : Nat}

def mul_zero_r(a):
  match a:
    case 0n:
      {==}
    case 1n+ap:
      mul_zero_r(ap)

law mul_succ_r:
  for +a: Nat
  for +b: Nat
  {Nat.mul(a, 1n+b) == Nat.add(a, Nat.mul(a, b)) : Nat}

def mul_succ_r(a, b):
  match a:
    case 0n:
      {==}
    case 1n+ap:
      %Equal.sym(Nat, Nat.mul(ap, 1n+b), Nat.add(ap, Nat.mul(ap, b)), mul_succ_r(ap, b)) : {1n+Nat.add(b, _) == 1n+Nat.add(ap, Nat.add(b, Nat.mul(ap, b))) : Nat}
      %N.add_assoc(b, ap, Nat.mul(ap, b)) : {1n+_ == 1n+Nat.add(ap, Nat.add(b, Nat.mul(ap, b))) : Nat}
      %N.add_comm(ap, b) : {1n+Nat.add(_, Nat.mul(ap, b)) == 1n+Nat.add(ap, Nat.add(b, Nat.mul(ap, b))) : Nat}
      %Equal.sym(Nat, Nat.add(Nat.add(ap, b), Nat.mul(ap, b)), Nat.add(ap, Nat.add(b, Nat.mul(ap, b))), N.add_assoc(ap, b, Nat.mul(ap, b))) : {1n+_ == 1n+Nat.add(ap, Nat.add(b, Nat.mul(ap, b))) : Nat}
      {==}

law mul_comm:
  for +a: Nat
  for +b: Nat
  {Nat.mul(a, b) == Nat.mul(b, a) : Nat}

def mul_comm(a, b):
  match a:
    case 0n:
      Equal.sym(Nat, Nat.mul(b, 0n), 0n, mul_zero_r(b))
    case 1n+ap:
      %Equal.sym(Nat, Nat.mul(b, 1n+ap), Nat.add(b, Nat.mul(b, ap)), mul_succ_r(b, ap)) : {Nat.add(b, Nat.mul(ap, b)) == _ : Nat}
      %mul_comm(ap, b) : {Nat.add(b, Nat.mul(ap, b)) == Nat.add(b, _) : Nat}
      {==}

law mul_add_distr_r:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  {Nat.mul(Nat.add(a, b), c) == Nat.add(Nat.mul(a, c), Nat.mul(b, c)) : Nat}

def mul_add_distr_r(a, b, c):
  match a:
    case 0n:
      {==}
    case 1n+ap:
      %Equal.sym(Nat, Nat.mul(Nat.add(ap, b), c), Nat.add(Nat.mul(ap, c), Nat.mul(b, c)), mul_add_distr_r(ap, b, c)) : {Nat.add(c, _) == Nat.add(Nat.add(c, Nat.mul(ap, c)), Nat.mul(b, c)) : Nat}
      Equal.sym(Nat, Nat.add(Nat.add(c, Nat.mul(ap, c)), Nat.mul(b, c)), Nat.add(c, Nat.add(Nat.mul(ap, c), Nat.mul(b, c))), N.add_assoc(c, Nat.mul(ap, c), Nat.mul(b, c)))

law mul_add_distr_l:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  {Nat.mul(a, Nat.add(b, c)) == Nat.add(Nat.mul(a, b), Nat.mul(a, c)) : Nat}

def mul_add_distr_l(a, b, c):
  %mul_comm(Nat.add(b, c), a) : {_ == Nat.add(Nat.mul(a, b), Nat.mul(a, c)) : Nat}
  %Equal.sym(Nat, Nat.mul(Nat.add(b, c), a), Nat.add(Nat.mul(b, a), Nat.mul(c, a)), mul_add_distr_r(b, c, a)) : {_ == Nat.add(Nat.mul(a, b), Nat.mul(a, c)) : Nat}
  %mul_comm(a, b) : {Nat.add(_, Nat.mul(c, a)) == Nat.add(Nat.mul(a, b), Nat.mul(a, c)) : Nat}
  %mul_comm(a, c) : {Nat.add(Nat.mul(a, b), _) == Nat.add(Nat.mul(a, b), Nat.mul(a, c)) : Nat}
  {==}

law le_mul_mono_r:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for ab: {Nat.is_le(a, b) == True{} : Bool}
  {Nat.is_le(Nat.mul(a, c), Nat.mul(b, c)) == True{} : Bool}

def le_mul_mono_r(a, b, c, ab):
  match a b:
    case 0n _:
      le_zero(Nat.mul(b, c))
    case 1n+ap 0n:
      Empty.absurd({Nat.is_le(Nat.add(c, Nat.mul(ap, c)), 0n) == True{} : Bool}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp:
      le_add_mono(c, c, Nat.mul(ap, c), Nat.mul(bp, c), le_refl(c), le_mul_mono_r(ap, bp, c, ab))

law le_mul_mono_l:
  for +c: Nat
  for +a: Nat
  for +b: Nat
  for ab: {Nat.is_le(a, b) == True{} : Bool}
  {Nat.is_le(Nat.mul(c, a), Nat.mul(c, b)) == True{} : Bool}

def le_mul_mono_l(c, a, b, ab):
  %mul_comm(a, c) : {Nat.is_le(_, Nat.mul(c, b)) == True{} : Bool}
  %mul_comm(b, c) : {Nat.is_le(Nat.mul(a, c), _) == True{} : Bool}
  le_mul_mono_r(a, b, c, ab)

law le_mul_cancel_r:
  for +a: Nat
  for +b: Nat
  for +kp: Nat
  for e: {Nat.is_le(Nat.mul(a, 1n+kp), Nat.mul(b, 1n+kp)) == True{} : Bool}
  {Nat.is_le(a, b) == True{} : Bool}

def le_mul_cancel_r(a, b, kp, e):
  match a b:
    case 0n _:
      le_zero(b)
    case 1n+ap 0n:
      Empty.absurd({Nat.is_le(1n+ap, 0n) == True{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      +e1 = Equal.trans(Bool, Nat.is_le(Nat.add(Nat.mul(ap, 1n+kp), 1n+kp), Nat.add(1n+kp, Nat.mul(bp, 1n+kp))), Nat.is_le(Nat.add(1n+kp, Nat.mul(ap, 1n+kp)), Nat.add(1n+kp, Nat.mul(bp, 1n+kp))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(1n+kp, Nat.mul(bp, 1n+kp))), Nat.add(Nat.mul(ap, 1n+kp), 1n+kp), Nat.add(1n+kp, Nat.mul(ap, 1n+kp)), N.add_comm(Nat.mul(ap, 1n+kp), 1n+kp)), e)
      +e2 = Equal.trans(Bool, Nat.is_le(Nat.add(Nat.mul(ap, 1n+kp), 1n+kp), Nat.add(Nat.mul(bp, 1n+kp), 1n+kp)), Nat.is_le(Nat.add(Nat.mul(ap, 1n+kp), 1n+kp), Nat.add(1n+kp, Nat.mul(bp, 1n+kp))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(Nat.mul(ap, 1n+kp), 1n+kp), x), Nat.add(Nat.mul(bp, 1n+kp), 1n+kp), Nat.add(1n+kp, Nat.mul(bp, 1n+kp)), N.add_comm(Nat.mul(bp, 1n+kp), 1n+kp)), e1)
      le_mul_cancel_r(ap, bp, kp, le_add_cancel_r(Nat.mul(ap, 1n+kp), Nat.mul(bp, 1n+kp), 1n+kp, e2))

# Euclidean division specification for Base's Nat.divmod / Nat.div / Nat.mod
# --------------------------------------------------------------------------

def dm_val(qr: Nat & Nat, +b: Nat) -> Nat:
  (q, r) = qr
  Nat.add(Nat.mul(q, b), r)

def dm_rem(qr: Nat & Nat) -> Nat:
  (q, r) = qr
  r

# Helper: Nat.add(1n+mp, r) == Nat.add(mp, 1n+r)
law add_succ_shift:
  for +m: Nat
  for +r: Nat
  {Nat.add(1n+m, r) == Nat.add(m, 1n+r) : Nat}

def add_succ_shift(m, r):
  Equal.sym(Nat, Nat.add(m, 1n+r), 1n+Nat.add(m, r), N.add_succ(m, r))

# Core invariant of Nat.divmod.go(n, m, d, r):
# with divisor b = 1 + (m + r), the weighted sum q*b + rem equals n + d*b + r.
law divmod_go_eq:
  for +n: Nat
  for +m: Nat
  for +d: Nat
  for +r: Nat
  {dm_val(Nat.divmod.go(n, m, d, r), 1n+Nat.add(m, r)) == Nat.add(n, Nat.add(Nat.mul(d, 1n+Nat.add(m, r)), r)) : Nat}

def divmod_go_eq(n, m, d, r):
  match n:
    case 0n:
      {==}
    case 1n+np:
      match m:
        case 0n:
          # b = 1n+r. Recursive call has m'=r, d'=1n+d, r'=0n, so 1n+add(r, 0n) == 1n+r.
          +ih = divmod_go_eq(np, r, 1n+d, 0n)
          %N.add_zero(r) : {dm_val(Nat.divmod.go(np, r, 1n+d, 0n), 1n+_) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+r), r)) : Nat}
          %Equal.sym(Nat, dm_val(Nat.divmod.go(np, r, 1n+d, 0n), 1n+Nat.add(r, 0n)), Nat.add(np, Nat.add(Nat.mul(1n+d, 1n+Nat.add(r, 0n)), 0n)), ih) : {_ == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+r), r)) : Nat}
          %Equal.sym(Nat, Nat.add(r, 0n), r, N.add_zero(r)) : {Nat.add(np, Nat.add(Nat.mul(1n+d, 1n+_), 0n)) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+r), r)) : Nat}
          %Equal.sym(Nat, Nat.add(Nat.add(1n+r, Nat.mul(d, 1n+r)), 0n), Nat.add(1n+r, Nat.mul(d, 1n+r)), N.add_zero(Nat.add(1n+r, Nat.mul(d, 1n+r)))) : {Nat.add(np, _) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+r), r)) : Nat}
          %N.add_comm(Nat.mul(d, 1n+r), 1n+r) : {Nat.add(np, _) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+r), r)) : Nat}
          %Equal.sym(Nat, Nat.add(Nat.mul(d, 1n+r), 1n+r), 1n+Nat.add(Nat.mul(d, 1n+r), r), N.add_succ(Nat.mul(d, 1n+r), r)) : {Nat.add(np, _) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+r), r)) : Nat}
          N.add_succ(np, Nat.add(Nat.mul(d, 1n+r), r))
        case 1n+mp:
          # b = 1n+add(1n+mp, r) == 1n+add(mp, 1n+r).
          +ih = divmod_go_eq(np, mp, d, 1n+r)
          %Equal.sym(Nat, Nat.add(1n+mp, r), Nat.add(mp, 1n+r), add_succ_shift(mp, r)) : {dm_val(Nat.divmod.go(np, mp, d, 1n+r), 1n+_) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+Nat.add(1n+mp, r)), r)) : Nat}
          %Equal.sym(Nat, dm_val(Nat.divmod.go(np, mp, d, 1n+r), 1n+Nat.add(mp, 1n+r)), Nat.add(np, Nat.add(Nat.mul(d, 1n+Nat.add(mp, 1n+r)), 1n+r)), ih) : {_ == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+Nat.add(1n+mp, r)), r)) : Nat}
          %add_succ_shift(mp, r) : {Nat.add(np, Nat.add(Nat.mul(d, 1n+_), 1n+r)) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+Nat.add(1n+mp, r)), r)) : Nat}
          %Equal.sym(Nat, Nat.add(Nat.mul(d, 1n+Nat.add(1n+mp, r)), 1n+r), 1n+Nat.add(Nat.mul(d, 1n+Nat.add(1n+mp, r)), r), N.add_succ(Nat.mul(d, 1n+Nat.add(1n+mp, r)), r)) : {Nat.add(np, _) == 1n+Nat.add(np, Nat.add(Nat.mul(d, 1n+Nat.add(1n+mp, r)), r)) : Nat}
          N.add_succ(np, Nat.add(Nat.mul(d, 1n+Nat.add(1n+mp, r)), r))

# Remainder bound of Nat.divmod.go(n, m, d, r): rem <= m + r (< b).
law divmod_go_rem:
  for +n: Nat
  for +m: Nat
  for +d: Nat
  for +r: Nat
  {Nat.is_le(dm_rem(Nat.divmod.go(n, m, d, r)), Nat.add(m, r)) == True{} : Bool}

def divmod_go_rem(n, m, d, r):
  match n:
    case 0n:
      le_add_l(m, r)
    case 1n+np:
      match m:
        case 0n:
          %N.add_zero(r) : {Nat.is_le(dm_rem(Nat.divmod.go(np, r, 1n+d, 0n)), _) == True{} : Bool}
          divmod_go_rem(np, r, 1n+d, 0n)
        case 1n+mp:
          %Equal.sym(Nat, Nat.add(1n+mp, r), Nat.add(mp, 1n+r), add_succ_shift(mp, r)) : {Nat.is_le(dm_rem(Nat.divmod.go(np, mp, d, 1n+r)), _) == True{} : Bool}
          divmod_go_rem(np, mp, d, 1n+r)

def dm_val_pair(qr: Nat & Nat, +b: Nat) -> {dm_val(qr, b) == Nat.add(Nat.mul(Pair.fst(Nat, Nat, qr), b), Pair.snd(Nat, Nat, qr)) : Nat}:
  match qr:
    case (q, r):
      {==}

def dm_rem_pair(qr: Nat & Nat) -> {dm_rem(qr) == Pair.snd(Nat, Nat, qr) : Nat}:
  match qr:
    case (q, r):
      {==}

# Euclidean division identity: div(a, 1+bp) * (1+bp) + mod(a, 1+bp) == a.
law divmod_spec:
  for +a: Nat
  for +bp: Nat
  {Nat.add(Nat.mul(Nat.div(a, 1n+bp), 1n+bp), Nat.mod(a, 1n+bp)) == a : Nat}

def divmod_spec(a, bp):
  -qr = Nat.divmod.go(a, bp, 0n, 0n)
  +p1 = Equal.sym(Nat, dm_val(qr, 1n+bp), Nat.add(Nat.mul(Pair.fst(Nat, Nat, qr), 1n+bp), Pair.snd(Nat, Nat, qr)), dm_val_pair(Nat.divmod.go(a, bp, 0n, 0n), 1n+bp))
  +p2 = Equal.cong(Nat, Nat, x => dm_val(qr, 1n+x), bp, Nat.add(bp, 0n), Equal.sym(Nat, Nat.add(bp, 0n), bp, N.add_zero(bp)))
  +p3 = divmod_go_eq(a, bp, 0n, 0n)
  +p4 = N.add_zero(a)
  Equal.trans(Nat, Nat.add(Nat.mul(Pair.fst(Nat, Nat, qr), 1n+bp), Pair.snd(Nat, Nat, qr)), dm_val(qr, 1n+bp), a, p1, Equal.trans(Nat, dm_val(qr, 1n+bp), dm_val(qr, 1n+Nat.add(bp, 0n)), a, p2, Equal.trans(Nat, dm_val(qr, 1n+Nat.add(bp, 0n)), Nat.add(a, 0n), a, p3, p4)))

# Remainder bound: mod(a, 1+bp) <= bp.
law mod_le_pred:
  for +a: Nat
  for +bp: Nat
  {Nat.is_le(Nat.mod(a, 1n+bp), bp) == True{} : Bool}

def mod_le_pred(a, bp):
  -qr = Nat.divmod.go(a, bp, 0n, 0n)
  %dm_rem_pair(Nat.divmod.go(a, bp, 0n, 0n)) : {Nat.is_le(_, bp) == True{} : Bool}
  %N.add_zero(bp) : {Nat.is_le(dm_rem(qr), _) == True{} : Bool}
  divmod_go_rem(a, bp, 0n, 0n)

# Floor bound: div(a, b) * b <= a, for all a and b.
law mul_div_le:
  for +a: Nat
  for +b: Nat
  {Nat.is_le(Nat.mul(Nat.div(a, b), b), a) == True{} : Bool}

def mul_div_le(a, b):
  match b:
    case 0n:
      le_zero(a)
    case 1n+bp:
      %divmod_spec(a, bp) : {Nat.is_le(Nat.mul(Nat.div(a, 1n+bp), 1n+bp), _) == True{} : Bool}
      le_add_r(Nat.mul(Nat.div(a, 1n+bp), 1n+bp), Nat.mod(a, 1n+bp))

# Strict upper bound: a <= div(a, 1+bp) * (1+bp) + bp, so 1 + a <= (1 + div(a, 1+bp)) * (1+bp).
law succ_le_succ_div_mul:
  for +a: Nat
  for +bp: Nat
  {Nat.is_le(1n+a, Nat.mul(1n+Nat.div(a, 1n+bp), 1n+bp)) == True{} : Bool}

def succ_le_succ_div_mul(a, bp):
  +q = Nat.div(a, 1n+bp)
  +r = Nat.mod(a, 1n+bp)
  # 1 + (q*(1+bp) + r) == (q*(1+bp) + (1+r)) <= q*(1+bp) + (1+bp) == (1+bp) + q*(1+bp)
  %divmod_spec(a, bp) : {Nat.is_le(1n+_, Nat.add(1n+bp, Nat.mul(q, 1n+bp))) == True{} : Bool}
  %N.add_succ(Nat.mul(q, 1n+bp), r) : {Nat.is_le(_, Nat.add(1n+bp, Nat.mul(q, 1n+bp))) == True{} : Bool}
  %N.add_comm(Nat.mul(q, 1n+bp), 1n+bp) : {Nat.is_le(Nat.add(Nat.mul(q, 1n+bp), 1n+r), _) == True{} : Bool}
  le_add_mono(Nat.mul(q, 1n+bp), Nat.mul(q, 1n+bp), 1n+r, 1n+bp, le_refl(Nat.mul(q, 1n+bp)), mod_le_pred(a, bp))

# Contradiction helper: 1 + x <= x is impossible.
law succ_le_self_absurd:
  for +x: Nat
  for e: {Nat.is_le(1n+x, x) == True{} : Bool}
  Empty

def succ_le_self_absurd(x, e):
  match x:
    case 0n:
      N.false_is_not_true(e)
    case 1n+xp:
      succ_le_self_absurd(xp, e)

# Anti-monotonicity of division in a positive divisor:
# 1+p1 <= 1+p2  ==>  div(a, 1+p2) <= div(a, 1+p1).
def div_anti_decide(+ok: Bool, +a: Nat, +p1: Nat, +p2: Nat, +le: {Nat.is_le(1n+p1, 1n+p2) == True{} : Bool}, e: {Nat.is_le(Nat.div(a, 1n+p2), Nat.div(a, 1n+p1)) == ok : Bool}) -> {ok == True{} : Bool}:
  match ok:
    case True{}:
      {==}
    case False{}:
      +q1 = Nat.div(a, 1n+p1)
      +q2 = Nat.div(a, 1n+p2)
      +h1 = le_false_to_succ_le(q2, q1, e)
      +h2 = succ_le_succ_div_mul(a, p1)
      +h3 = le_mul_mono_r(1n+q1, q2, 1n+p1, h1)
      +h4 = le_mul_mono_l(q2, 1n+p1, 1n+p2, le)
      +h5 = mul_div_le(a, 1n+p2)
      +contra = le_trans(1n+a, Nat.mul(1n+q1, 1n+p1), a, h2, le_trans(Nat.mul(1n+q1, 1n+p1), Nat.mul(q2, 1n+p1), a, h3, le_trans(Nat.mul(q2, 1n+p1), Nat.mul(q2, 1n+p2), a, h4, h5)))
      Empty.absurd({False{} == True{} : Bool}, succ_le_self_absurd(a, contra))

law div_anti_divisor:
  for +a: Nat
  for +p1: Nat
  for +p2: Nat
  for le: {Nat.is_le(1n+p1, 1n+p2) == True{} : Bool}
  {Nat.is_le(Nat.div(a, 1n+p2), Nat.div(a, 1n+p1)) == True{} : Bool}

def div_anti_divisor(a, p1, p2, le):
  div_anti_decide(Nat.is_le(Nat.div(a, 1n+p2), Nat.div(a, 1n+p1)), a, p1, p2, le, {==})

# Monotonicity of division in the dividend: a <= b ==> div(a, d) <= div(b, d).
def div_mono_decide(+ok: Bool, +a: Nat, +b: Nat, +dp: Nat, +le: {Nat.is_le(a, b) == True{} : Bool}, e: {Nat.is_le(Nat.div(a, 1n+dp), Nat.div(b, 1n+dp)) == ok : Bool}) -> {ok == True{} : Bool}:
  match ok:
    case True{}:
      {==}
    case False{}:
      +qa = Nat.div(a, 1n+dp)
      +qb = Nat.div(b, 1n+dp)
      +h1 = le_false_to_succ_le(qa, qb, e)
      +h2 = succ_le_succ_div_mul(b, dp)
      +h3 = le_mul_mono_r(1n+qb, qa, 1n+dp, h1)
      +h4 = mul_div_le(a, 1n+dp)
      +contra = le_trans(1n+b, Nat.mul(1n+qb, 1n+dp), b, h2, le_trans(Nat.mul(1n+qb, 1n+dp), Nat.mul(qa, 1n+dp), b, h3, le_trans(Nat.mul(qa, 1n+dp), a, b, h4, le)))
      Empty.absurd({False{} == True{} : Bool}, succ_le_self_absurd(b, contra))

law div_mono_dividend:
  for +a: Nat
  for +b: Nat
  for +d: Nat
  for le: {Nat.is_le(a, b) == True{} : Bool}
  {Nat.is_le(Nat.div(a, d), Nat.div(b, d)) == True{} : Bool}

def div_mono_dividend(a, b, d, le):
  match d:
    case 0n:
      {==}
    case 1n+dp:
      div_mono_decide(Nat.is_le(Nat.div(a, 1n+dp), Nat.div(b, 1n+dp)), a, b, dp, le, {==})

law le_antisym:
  for +a: Nat
  for +b: Nat
  for ab: {Nat.is_le(a, b) == True{} : Bool}
  for ba: {Nat.is_le(b, a) == True{} : Bool}
  {a == b : Nat}

def le_antisym(a, b, ab, ba):
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({0n == 1n+bp : Nat}, N.false_is_not_true(ba))
    case 1n+ap 0n:
      Empty.absurd({1n+ap == 0n : Nat}, N.false_is_not_true(ab))
    case 1n+ap 1n+bp:
      %le_antisym(ap, bp, ab, ba) : {1n+ap == 1n+_ : Nat}
      {==}

# a <= div(a * (1+bp), 1+bp)
def le_div_mul_decide(+ok: Bool, +a: Nat, +bp: Nat, e: {Nat.is_le(a, Nat.div(Nat.mul(a, 1n+bp), 1n+bp)) == ok : Bool}) -> {ok == True{} : Bool}:
  match ok:
    case True{}:
      {==}
    case False{}:
      +q = Nat.div(Nat.mul(a, 1n+bp), 1n+bp)
      +h1 = le_false_to_succ_le(a, q, e)
      +h2 = le_mul_mono_r(1n+q, a, 1n+bp, h1)
      +h3 = succ_le_succ_div_mul(Nat.mul(a, 1n+bp), bp)
      +contra = le_trans(1n+Nat.mul(a, 1n+bp), Nat.mul(1n+q, 1n+bp), Nat.mul(a, 1n+bp), h3, h2)
      Empty.absurd({False{} == True{} : Bool}, succ_le_self_absurd(Nat.mul(a, 1n+bp), contra))

law div_mul_cancel_r:
  for +a: Nat
  for +bp: Nat
  {Nat.div(Nat.mul(a, 1n+bp), 1n+bp) == a : Nat}

def div_mul_cancel_r(a, bp):
  +le1 = le_mul_cancel_r(Nat.div(Nat.mul(a, 1n+bp), 1n+bp), a, bp, mul_div_le(Nat.mul(a, 1n+bp), 1n+bp))
  +le2 = le_div_mul_decide(Nat.is_le(a, Nat.div(Nat.mul(a, 1n+bp), 1n+bp)), a, bp, {==})
  le_antisym(Nat.div(Nat.mul(a, 1n+bp), 1n+bp), a, le1, le2)
