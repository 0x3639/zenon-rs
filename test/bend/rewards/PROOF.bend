import Base
import ../ledger/nat.bend as N
import ../ledger/ledger.bend as L
import ../ledger/PROOF.bend as LP
import ../plasma/arith.bend as A
import ../plasma/PROOF.bend as PP
import ./rewards.bend as R
import ./LAWS.bend as Laws

# Proofs of all 53 laws in rewards/LAWS.bend.

# Local arithmetic, boolean, deposits, and balance helpers
# --------------------------------------------------------

def or_idem_l(+a: Bool, +b: Bool) -> {Bool.or(a, Bool.or(a, b)) == Bool.or(a, b) : Bool}:
  match a:
    case False{}:
      {==}
    case True{}:
      {==}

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

def not_true_to_false(+b: Bool, e: {Bool.not(b) == True{} : Bool}) -> {b == False{} : Bool}:
  match b:
    case False{}:
      {==}
    case True{}:
      Empty.absurd({True{} == False{} : Bool}, N.false_is_not_true(e))

def with_true_dup(P: Type, +b: Bool, e: {b == True{} : Bool}, k: {b == True{} : Bool} -> {b == True{} : Bool} -> P) -> P:
  match b:
    case False{}:
      Empty.absurd(P, N.false_is_not_true(e))
    case True{}:
      k({==}, {==})

def with_false_dup(P: Type, +b: Bool, e: {b == False{} : Bool}, k: {b == False{} : Bool} -> {b == False{} : Bool} -> P) -> P:
  match b:
    case True{}:
      Empty.absurd(P, A.true_is_not_false(e))
    case False{}:
      k({==}, {==})

def with_and(P: Type, +a: Bool, +b: Bool, e: {Bool.and(a, b) == True{} : Bool}, k: {a == True{} : Bool} -> {b == True{} : Bool} -> P) -> P:
  match a:
    case False{}:
      Empty.absurd(P, N.false_is_not_true(e))
    case True{}:
      k({==}, e)

def with_or_false(P: Type, +a: Bool, +b: Bool, e: {Bool.or(a, b) == False{} : Bool}, k: {a == False{} : Bool} -> {b == False{} : Bool} -> P) -> P:
  match a:
    case True{}:
      Empty.absurd(P, A.true_is_not_false(e))
    case False{}:
      k({==}, e)

def nat_eq_refl(+a: Nat) -> {Nat.is_eq(a, a) == True{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      nat_eq_refl(ap)

def nat_eq_sym(+a: Nat, +b: Nat) -> {Nat.is_eq(a, b) == Nat.is_eq(b, a) : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      nat_eq_sym(ap, bp)

def nat_eq_to_eq(+a: Nat, +b: Nat, e: {Nat.is_eq(a, b) == True{} : Bool}) -> {a == b : Nat}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({0n == 1n+bp : Nat}, N.false_is_not_true(e))
    case 1n+ap 0n:
      Empty.absurd({1n+ap == 0n : Nat}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      %nat_eq_to_eq(ap, bp, e) : {1n+ap == 1n+_ : Nat}
      {==}

def lt_irrefl(+a: Nat) -> {Nat.is_lt(a, a) == False{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      lt_irrefl(ap)

def sub_zero_of_ge(+a: Nat, +b: Nat, e: {Nat.is_ge(a, b) == True{} : Bool}) -> {Nat.sub(b, a) == 0n : Nat}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({1n+bp == 0n : Nat}, N.false_is_not_true(e))
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      sub_zero_of_ge(ap, bp, e)

def add_sub_of_le(+a: Nat, +b: Nat, le: {Nat.is_le(a, b) == True{} : Bool}) -> {Nat.add(a, Nat.sub(b, a)) == b : Nat}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      Empty.absurd({1n+Nat.add(ap, 0n) == 0n : Nat}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      %add_sub_of_le(ap, bp, le) : {1n+Nat.add(ap, Nat.sub(bp, ap)) == 1n+_ : Nat}
      {==}

def min_zero_l(+b: Nat) -> {Nat.min(0n, b) == 0n : Nat}:
  match b:
    case 0n:
      {==}
    case 1n+bp:
      {==}

def min_le_l(+a: Nat, +b: Nat) -> {Nat.is_le(Nat.min(a, b), a) == True{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      min_le_l(ap, bp)

def min_le_r(+a: Nat, +b: Nat) -> {Nat.is_le(Nat.min(a, b), b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      min_le_r(ap, bp)

def count_zero_of_ge(+sdp: Bool, +mep: Nat, +ep: Nat, +ce: Nat, ge: {Nat.is_ge(ep, ce) == True{} : Bool}) -> {R.Settle.count(sdp, mep, ep, ce) == 0n : Nat}:
  match sdp:
    case False{}:
      sub_zero_of_ge(ep, ce, ge)
    case True{}:
      %Equal.sym(Nat, Nat.sub(ce, ep), 0n, sub_zero_of_ge(ep, ce, ge)) : {Nat.min(_, mep) == 0n : Nat}
      min_zero_l(mep)

def count_le_due(+sdp: Bool, +mep: Nat, +ep: Nat, +ce: Nat) -> {Nat.is_le(R.Settle.count(sdp, mep, ep, ce), Nat.sub(ce, ep)) == True{} : Bool}:
  match sdp:
    case False{}:
      A.le_refl(Nat.sub(ce, ep))
    case True{}:
      min_le_l(Nat.sub(ce, ep), mep)

def mul_assoc(+a: Nat, +b: Nat, +c: Nat) -> {Nat.mul(Nat.mul(a, b), c) == Nat.mul(a, Nat.mul(b, c)) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      %Equal.sym(Nat, Nat.mul(Nat.add(b, Nat.mul(ap, b)), c), Nat.add(Nat.mul(b, c), Nat.mul(Nat.mul(ap, b), c)), A.mul_add_distr_r(b, Nat.mul(ap, b), c)) : {_ == Nat.add(Nat.mul(b, c), Nat.mul(ap, Nat.mul(b, c))) : Nat}
      %mul_assoc(ap, b, c) : {Nat.add(Nat.mul(b, c), Nat.mul(Nat.mul(ap, b), c)) == Nat.add(Nat.mul(b, c), _) : Nat}
      {==}

def mul_swap_outer(+a: Nat, +k: Nat, +b: Nat) -> {Nat.mul(Nat.mul(a, k), b) == Nat.mul(Nat.mul(a, b), k) : Nat}:
  +h1 = mul_assoc(a, k, b)
  +h2 = Equal.cong(Nat, Nat, x => Nat.mul(a, x), Nat.mul(k, b), Nat.mul(b, k), A.mul_comm(k, b))
  +h3 = Equal.sym(Nat, Nat.mul(Nat.mul(a, b), k), Nat.mul(a, Nat.mul(b, k)), mul_assoc(a, b, k))
  Equal.trans(Nat, Nat.mul(Nat.mul(a, k), b), Nat.mul(a, Nat.mul(k, b)), Nat.mul(Nat.mul(a, b), k), h1, Equal.trans(Nat, Nat.mul(a, Nat.mul(k, b)), Nat.mul(a, Nat.mul(b, k)), Nat.mul(Nat.mul(a, b), k), h2, h3))

def div_mul_zero_r(+budget: Nat, +wp: Nat) -> {Nat.div(Nat.mul(budget, 0n), 1n+wp) == 0n : Nat}:
  %Equal.sym(Nat, Nat.mul(budget, 0n), 0n, A.mul_zero_r(budget)) : {Nat.div(_, 1n+wp) == 0n : Nat}
  {==}

def share_prop_zero(+budget: Nat, +total_w: Nat) -> {R.Share.prop(budget, 0n, total_w) == 0n : Nat}:
  match total_w:
    case 0n:
      {==}
    case 1n+wp:
      div_mul_zero_r(budget, wp)

def share_prop_scaled_zero_w(+budget: Nat, +produced: Nat, +expected: Nat, +total_w: Nat) -> {R.Share.prop_scaled(budget, produced, expected, 0n, total_w) == 0n : Nat}:
  match expected total_w:
    case 0n _:
      {==}
    case _ 0n:
      {==}
    case 1n+ep 1n+wp:
      %Equal.sym(Nat, Nat.mul(Nat.mul(budget, produced), 0n), 0n, A.mul_zero_r(Nat.mul(budget, produced))) : {Nat.div(Nat.div(_, 1n+ep), 1n+wp) == 0n : Nat}
      {==}

def share_prop_scaled_zero_tw(+budget: Nat, +produced: Nat, +expected: Nat, +w: Nat) -> {R.Share.prop_scaled(budget, produced, expected, w, 0n) == 0n : Nat}:
  match expected:
    case 0n:
      {==}
    case 1n+ep:
      {==}

def mul_prop_scaled_le(+budget: Nat, +produced: Nat, +expected: Nat, +w: Nat, +wp: Nat, le_pe: {Nat.is_le(produced, expected) == True{} : Bool}) -> {Nat.is_le(Nat.mul(R.Share.prop_scaled(budget, produced, expected, w, 1n+wp), 1n+wp), Nat.mul(budget, w)) == True{} : Bool}:
  match expected:
    case 0n:
      A.le_zero(Nat.mul(budget, w))
    case 1n+ep:
      +num = Nat.mul(Nat.mul(budget, produced), w)
      +q = Nat.div(num, 1n+ep)
      +h1 = A.mul_div_le(q, 1n+wp)
      +h2 = A.mul_div_le(num, 1n+ep)
      +h3 = A.le_mul_mono_r(Nat.mul(budget, produced), Nat.mul(budget, 1n+ep), w, A.le_mul_mono_l(budget, produced, 1n+ep, le_pe))
      +h4 = A.le_trans(Nat.mul(q, 1n+ep), num, Nat.mul(Nat.mul(budget, 1n+ep), w), h2, h3)
      +h5 = Equal.trans(Bool, Nat.is_le(Nat.mul(q, 1n+ep), Nat.mul(Nat.mul(budget, w), 1n+ep)), Nat.is_le(Nat.mul(q, 1n+ep), Nat.mul(Nat.mul(budget, 1n+ep), w)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.mul(q, 1n+ep), x), Nat.mul(Nat.mul(budget, w), 1n+ep), Nat.mul(Nat.mul(budget, 1n+ep), w), Equal.sym(Nat, Nat.mul(Nat.mul(budget, 1n+ep), w), Nat.mul(Nat.mul(budget, w), 1n+ep), mul_swap_outer(budget, 1n+ep, w))), h4)
      +q_le = A.le_mul_cancel_r(q, Nat.mul(budget, w), ep, h5)
      A.le_trans(Nat.mul(Nat.div(q, 1n+wp), 1n+wp), q, Nat.mul(budget, w), h1, q_le)

def bal_zero_at(+acc: Nat, +bs: +List<Nat>) -> +List<Nat>:
  match acc bs:
    case _ Nil{}:
      Nil{}
    case 0n Con{h, t}:
      Con{0n, t}
    case 1n+ap Con{h, t}:
      Con{h, bal_zero_at(ap, t)}

def bal_sum_zero_at(+acc: Nat, +bs: +List<Nat>) -> {L.Bal.sum(bs) == Nat.add(L.Bal.get(acc, bs), L.Bal.sum(bal_zero_at(acc, bs))) : Nat}:
  match acc bs:
    case 0n Nil{}:
      {==}
    case 1n+ap Nil{}:
      {==}
    case 0n Con{h, t}:
      %Equal.sym(Nat, Nat.add(L.Bal.sum(t), 0n), L.Bal.sum(t), N.add_zero(L.Bal.sum(t))) : {Nat.add(L.Bal.sum(t), h) == Nat.add(h, _) : Nat}
      N.add_comm(L.Bal.sum(t), h)
    case 1n+ap Con{h, t}:
      %Equal.sym(Nat, L.Bal.sum(t), Nat.add(L.Bal.get(ap, t), L.Bal.sum(bal_zero_at(ap, t))), bal_sum_zero_at(ap, t)) : {Nat.add(_, h) == Nat.add(L.Bal.get(ap, t), Nat.add(L.Bal.sum(bal_zero_at(ap, t)), h)) : Nat}
      N.add_assoc(L.Bal.get(ap, t), L.Bal.sum(bal_zero_at(ap, t)), h)

def bal_get_zero_at_neq(+a: Nat, +b: Nat, +bs: +List<Nat>, neq: {Nat.is_eq(a, b) == False{} : Bool}) -> {L.Bal.get(a, bal_zero_at(b, bs)) == L.Bal.get(a, bs) : Nat}:
  match a b bs:
    case _ _ Nil{}:
      {==}
    case 0n 0n Con{h, t}:
      Empty.absurd({0n == h : Nat}, A.true_is_not_false(neq))
    case 0n 1n+bp Con{h, t}:
      {==}
    case 1n+ap 0n Con{h, t}:
      {==}
    case 1n+ap 1n+bp Con{h, t}:
      bal_get_zero_at_neq(ap, bp, t, neq)

def credit_sum_exact(+acc: Nat, +amt: Nat, +deps: +List<Nat>) -> {L.Bal.sum(R.Rewards.credit(acc, amt, deps)) == Nat.add(amt, L.Bal.sum(deps)) : Nat}:
  match amt:
    case 0n:
      {==}
    case 1n+ap:
      Equal.trans(Nat, L.Bal.sum(L.Bal.credit(acc, deps, 1n+ap)), Nat.add(L.Bal.sum(deps), 1n+ap), Nat.add(1n+ap, L.Bal.sum(deps)), LP.credit_sum(acc, deps, 1n+ap), N.add_comm(L.Bal.sum(deps), 1n+ap))

# Per-contract Deposits algebra helpers
# -------------------------------------

def deposits_other_sum(+r: R.Role, +ds: R.Deposits) -> Nat:
  match r ds:
    case R.Pillar{} R.Deposits{p, s, st}:
      Nat.add(L.Bal.sum(s), L.Bal.sum(st))
    case R.Sentinel{} R.Deposits{p, s, st}:
      Nat.add(L.Bal.sum(p), L.Bal.sum(st))
    case R.Stake{} R.Deposits{p, s, st}:
      Nat.add(L.Bal.sum(p), L.Bal.sum(s))

def deposits_set_get_id(+r: R.Role, +ds: R.Deposits) -> {R.Deposits.set(r, ds, R.Deposits.get(r, ds)) == ds : R.Deposits}:
  match r ds:
    case R.Pillar{} R.Deposits{p, s, st}:
      {==}
    case R.Sentinel{} R.Deposits{p, s, st}:
      {==}
    case R.Stake{} R.Deposits{p, s, st}:
      {==}

def deposits_get_set_neq(+r1: R.Role, +r2: R.Role, +ds: R.Deposits, +xs: +List<Nat>, diff: {R.Role.is_eq(r1, r2) == False{} : Bool}) -> {R.Deposits.get(r2, R.Deposits.set(r1, ds, xs)) == R.Deposits.get(r2, ds) : +List<Nat>}:
  match r1 r2 ds:
    case R.Pillar{} R.Pillar{} R.Deposits{p, s, st}:
      Empty.absurd({xs == p : +List<Nat>}, A.true_is_not_false(diff))
    case R.Pillar{} R.Sentinel{} R.Deposits{p, s, st}:
      {==}
    case R.Pillar{} R.Stake{} R.Deposits{p, s, st}:
      {==}
    case R.Sentinel{} R.Pillar{} R.Deposits{p, s, st}:
      {==}
    case R.Sentinel{} R.Sentinel{} R.Deposits{p, s, st}:
      Empty.absurd({xs == s : +List<Nat>}, A.true_is_not_false(diff))
    case R.Sentinel{} R.Stake{} R.Deposits{p, s, st}:
      {==}
    case R.Stake{} R.Pillar{} R.Deposits{p, s, st}:
      {==}
    case R.Stake{} R.Sentinel{} R.Deposits{p, s, st}:
      {==}
    case R.Stake{} R.Stake{} R.Deposits{p, s, st}:
      Empty.absurd({xs == st : +List<Nat>}, A.true_is_not_false(diff))

def add3_mid(+a: Nat, +b: Nat, +c: Nat) -> {Nat.add(a, Nat.add(b, c)) == Nat.add(b, Nat.add(a, c)) : Nat}:
  +h1 = Equal.sym(Nat, Nat.add(Nat.add(a, b), c), Nat.add(a, Nat.add(b, c)), N.add_assoc(a, b, c))
  +h2 = Equal.cong(Nat, Nat, x => Nat.add(x, c), Nat.add(a, b), Nat.add(b, a), N.add_comm(a, b))
  +h3 = N.add_assoc(b, a, c)
  Equal.trans(Nat, Nat.add(a, Nat.add(b, c)), Nat.add(Nat.add(a, b), c), Nat.add(b, Nat.add(a, c)), h1, Equal.trans(Nat, Nat.add(Nat.add(a, b), c), Nat.add(Nat.add(b, a), c), Nat.add(b, Nat.add(a, c)), h2, h3))

def add3_last(+a: Nat, +b: Nat, +c: Nat) -> {Nat.add(a, Nat.add(b, c)) == Nat.add(c, Nat.add(a, b)) : Nat}:
  +h1 = Equal.sym(Nat, Nat.add(Nat.add(a, b), c), Nat.add(a, Nat.add(b, c)), N.add_assoc(a, b, c))
  +h2 = N.add_comm(Nat.add(a, b), c)
  Equal.trans(Nat, Nat.add(a, Nat.add(b, c)), Nat.add(Nat.add(a, b), c), Nat.add(c, Nat.add(a, b)), h1, h2)

def deposits_sum_split(+r: R.Role, +ds: R.Deposits) -> {R.Deposits.sum(ds) == Nat.add(L.Bal.sum(R.Deposits.get(r, ds)), deposits_other_sum(r, ds)) : Nat}:
  match r ds:
    case R.Pillar{} R.Deposits{p, s, st}:
      {==}
    case R.Sentinel{} R.Deposits{p, s, st}:
      add3_mid(L.Bal.sum(p), L.Bal.sum(s), L.Bal.sum(st))
    case R.Stake{} R.Deposits{p, s, st}:
      add3_last(L.Bal.sum(p), L.Bal.sum(s), L.Bal.sum(st))

def deposits_sum_set(+r: R.Role, +ds: R.Deposits, +xs: +List<Nat>) -> {R.Deposits.sum(R.Deposits.set(r, ds, xs)) == Nat.add(L.Bal.sum(xs), deposits_other_sum(r, ds)) : Nat}:
  match r ds:
    case R.Pillar{} R.Deposits{p, s, st}:
      {==}
    case R.Sentinel{} R.Deposits{p, s, st}:
      add3_mid(L.Bal.sum(p), L.Bal.sum(xs), L.Bal.sum(st))
    case R.Stake{} R.Deposits{p, s, st}:
      add3_last(L.Bal.sum(p), L.Bal.sum(s), L.Bal.sum(xs))

# Loop projection helpers
# -----------------------

def loop_ep(+r: R.LoopOut) -> Nat:
  match r:
    case R.LoopOut{ep, deps, bt}:
      ep

def loop_deps(+r: R.LoopOut) -> +List<Nat>:
  match r:
    case R.LoopOut{ep, deps, bt}:
      deps

def loop_bt(+r: R.LoopOut) -> Nat:
  match r:
    case R.LoopOut{ep, deps, bt}:
      bt

def add_succ_r(+a: Nat, +b: Nat) -> {Nat.add(a, 1n+b) == 1n+Nat.add(a, b) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      %add_succ_r(ap, b) : {1n+Nat.add(ap, 1n+b) == 1n+_ : Nat}
      {==}

def pillar_loop_ep(+n: Nat, +ep: Nat, +es: +List<R.Entity>, +snaps: +List<R.EpochSnap>, +fb_dels: +List<R.Delegation>, +fb_znn: +List<Nat>, +st: Bool, +terms: +List<R.TermsEntry>, +bb: Nat, +db: Nat, +pdeps: +List<Nat>, +bt: Nat) -> {loop_ep(R.Settle.pillar_loop(n, ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps, bt)) == Nat.add(ep, n) : Nat}:
  match n:
    case 0n:
      Equal.sym(Nat, Nat.add(ep, 0n), ep, N.add_zero(ep))
    case 1n+np:
      +snap = R.Snaps.get(ep, snaps, fb_dels, fb_znn)
      +pdeps1 = R.Rewards.settle_pillar_snap(ep, es, snap, st, terms, bb, db, pdeps)
      +ih = pillar_loop_ep(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db)))
      Equal.trans(Nat, loop_ep(R.Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db)))), 1n+Nat.add(ep, np), Nat.add(ep, 1n+np), ih, Equal.sym(Nat, Nat.add(ep, 1n+np), 1n+Nat.add(ep, np), add_succ_r(ep, np)))

def pool_loop_ep(+k: R.Role, +n: Nat, +ep: Nat, +es: +List<R.Entity>, +budget: Nat, +rdeps: +List<Nat>, +bt: Nat) -> {loop_ep(R.Settle.pool_loop(k, n, ep, es, budget, rdeps, bt)) == Nat.add(ep, n) : Nat}:
  match n:
    case 0n:
      Equal.sym(Nat, Nat.add(ep, 0n), ep, N.add_zero(ep))
    case 1n+np:
      +tw = R.Entities.total_pool_weight(k, es, ep)
      +rdeps1 = R.Rewards.settle_pool(k, ep, es, budget, tw, rdeps)
      +ih = pool_loop_ep(k, np, 1n+ep, es, budget, rdeps1, Nat.add(bt, budget))
      Equal.trans(Nat, loop_ep(R.Settle.pool_loop(k, np, 1n+ep, es, budget, rdeps1, Nat.add(bt, budget))), 1n+Nat.add(ep, np), Nat.add(ep, 1n+np), ih, Equal.sym(Nat, Nat.add(ep, 1n+np), 1n+Nat.add(ep, np), add_succ_r(ep, np)))

# Law 1: znn_balances_conserved
# -----------------------------

def znn_of_out(o: R.Out, old: Nat) -> Nat:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.total_znn(state)

def del_znn(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat) -> {znn_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def undel_znn(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {znn_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match u:
    case R.NoDel{}:
      {==}
    case R.Undone{p, ds}:
      {==}

def upd_znn(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {znn_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match r:
    case R.NoPillarUpd{}:
      {==}
    case R.PillarUpd{ogb, ogd, es}:
      {==}

def ent_znn(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {znn_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match r:
    case R.NoEnt{}:
      {==}
    case R.UpdatedEnt{es}:
      {==}

def sp_znn(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {znn_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      {==}

def ss_znn(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {znn_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      {==}

def sst_znn(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {znn_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      {==}

def col_znn(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat) -> {znn_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), L.Bal.sum(znn)) == L.Bal.sum(znn) : Nat}:
  match c:
    case R.NoReward{}:
      {==}
    case R.Paid{amt, rdeps1}:
      {==}

def step_znn_exact(+s: R.State, +a: R.Action) -> {znn_of_out(R.step(s, a), R.total_znn(s)) == R.total_znn(s) : Nat}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_znn(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_znn(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      upd_znn(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      ent_znn(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      {==}
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      sp_znn(R.Settle.pillar_loop(R.Settle.count(sdp, mep, pe, ce), pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      ss_znn(R.Settle.pool_loop(R.Sentinel{}, R.Settle.count(sdp, mep, se, ce), se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      sst_znn(R.Settle.pool_loop(R.Stake{}, R.Settle.count(sdp, mep, ste, ce), ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_znn(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc)

def keep_znn(+s: R.State, +o: R.Out) -> {R.total_znn(R.keep(s, o)) == znn_of_out(o, R.total_znn(s)) : Nat}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def apply_znn_exact(+s: R.State, +a: R.Action) -> {R.total_znn(R.apply(s, a)) == R.total_znn(s) : Nat}:
  Equal.trans(Nat, R.total_znn(R.apply(s, a)), znn_of_out(R.step(s, a), R.total_znn(s)), R.total_znn(s), keep_znn(s, R.step(s, a)), step_znn_exact(s, a))

def Laws.znn_balances_conserved(as, s):
  match as:
    case Nil{}:
      {==}
    case Con{a, t}:
      Equal.trans(Nat, R.total_znn(R.run(t, R.apply(s, a))), R.total_znn(R.apply(s, a)), R.total_znn(s), Laws.znn_balances_conserved(t, R.apply(s, a)), apply_znn_exact(s, a))

# Law 2: unique_backers_preserved
# -------------------------------

def has_backer_set_go(+hit: Bool, +x: Nat, +b: Nat, +p: Nat, +want: Nat, +new_p: Nat, +t: +List<R.Delegation>, eq_bw: {Nat.is_eq(b, want) == hit : Bool}, ih: {R.Dels.has_backer(x, R.Dels.set(t, want, new_p)) == Bool.or(Nat.is_eq(want, x), R.Dels.has_backer(x, t)) : Bool}) -> {R.Dels.has_backer(x, R.Dels.set.go(hit, b, p, new_p, t, R.Dels.set(t, want, new_p))) == Bool.or(Nat.is_eq(want, x), Bool.or(Nat.is_eq(b, x), R.Dels.has_backer(x, t))) : Bool}:
  match hit:
    case True{}:
      +bw = nat_eq_to_eq(b, want, eq_bw)
      %Equal.sym(Nat, b, want, bw) : {Bool.or(Nat.is_eq(_, x), R.Dels.has_backer(x, t)) == Bool.or(Nat.is_eq(want, x), Bool.or(Nat.is_eq(_, x), R.Dels.has_backer(x, t))) : Bool}
      Equal.sym(Bool, Bool.or(Nat.is_eq(want, x), Bool.or(Nat.is_eq(want, x), R.Dels.has_backer(x, t))), Bool.or(Nat.is_eq(want, x), R.Dels.has_backer(x, t)), or_idem_l(Nat.is_eq(want, x), R.Dels.has_backer(x, t)))
    case False{}:
      %Equal.sym(Bool, R.Dels.has_backer(x, R.Dels.set(t, want, new_p)), Bool.or(Nat.is_eq(want, x), R.Dels.has_backer(x, t)), ih) : {Bool.or(Nat.is_eq(b, x), _) == Bool.or(Nat.is_eq(want, x), Bool.or(Nat.is_eq(b, x), R.Dels.has_backer(x, t))) : Bool}
      or_swap(Nat.is_eq(b, x), Nat.is_eq(want, x), R.Dels.has_backer(x, t))

def has_backer_set(+x: Nat, +ds: +List<R.Delegation>, +want: Nat, +new_p: Nat) -> {R.Dels.has_backer(x, R.Dels.set(ds, want, new_p)) == Bool.or(Nat.is_eq(want, x), R.Dels.has_backer(x, ds)) : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{b, p}, t}:
      has_backer_set_go(Nat.is_eq(b, want), x, b, p, want, new_p, t, {==}, has_backer_set(x, t, want, new_p))

def unique_set_go(+hit: Bool, +b: Nat, +p: Nat, +want: Nat, +new_p: Nat, +t: +List<R.Delegation>, eq_bw: {Nat.is_eq(b, want) == hit : Bool}, not_in: {R.Dels.has_backer(b, t) == False{} : Bool}, uniq_t: {R.Dels.unique_backers(t) == True{} : Bool}, ih: {R.Dels.unique_backers(R.Dels.set(t, want, new_p)) == True{} : Bool}) -> {R.Dels.unique_backers(R.Dels.set.go(hit, b, p, new_p, t, R.Dels.set(t, want, new_p))) == True{} : Bool}:
  match hit:
    case True{}:
      %Equal.sym(Bool, R.Dels.has_backer(b, t), False{}, not_in) : {Bool.and(Bool.not(_), R.Dels.unique_backers(t)) == True{} : Bool}
      uniq_t
    case False{}:
      +neq_wb = Equal.trans(Bool, Nat.is_eq(want, b), Nat.is_eq(b, want), False{}, nat_eq_sym(want, b), eq_bw)
      +h1 = has_backer_set(b, t, want, new_p)
      +h2 = Equal.trans(Bool, Bool.or(Nat.is_eq(want, b), R.Dels.has_backer(b, t)), Bool.or(False{}, R.Dels.has_backer(b, t)), False{}, Equal.cong(Bool, Bool, x => Bool.or(x, R.Dels.has_backer(b, t)), Nat.is_eq(want, b), False{}, neq_wb), not_in)
      +hb_f = Equal.trans(Bool, R.Dels.has_backer(b, R.Dels.set(t, want, new_p)), Bool.or(Nat.is_eq(want, b), R.Dels.has_backer(b, t)), False{}, h1, h2)
      %Equal.sym(Bool, R.Dels.has_backer(b, R.Dels.set(t, want, new_p)), False{}, hb_f) : {Bool.and(Bool.not(_), R.Dels.unique_backers(R.Dels.set(t, want, new_p))) == True{} : Bool}
      ih

def unique_backers_set(+ds: +List<R.Delegation>, +want: Nat, +new_p: Nat, uniq: {R.Dels.unique_backers(ds) == True{} : Bool}) -> {R.Dels.unique_backers(R.Dels.set(ds, want, new_p)) == True{} : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{b, p}, t}:
      with_and({R.Dels.unique_backers(R.Dels.set(Con{R.Delegation{b, p}, t}, want, new_p)) == True{} : Bool}, Bool.not(R.Dels.has_backer(b, t)), R.Dels.unique_backers(t), uniq, not_in_t => uniq_t => with_true_dup({R.Dels.unique_backers(R.Dels.set(Con{R.Delegation{b, p}, t}, want, new_p)) == True{} : Bool}, R.Dels.unique_backers(t), uniq_t, ut1 => ut2 => unique_set_go(Nat.is_eq(b, want), b, p, want, new_p, t, {==}, not_true_to_false(R.Dels.has_backer(b, t), not_in_t), ut1, unique_backers_set(t, want, new_p, ut2))))

def has_backer_remove_pick(+hit: Bool, +here: R.Undel, +rest: R.Undel, +x: Nat, e1: {Laws.undel_has_backer(here, x) == False{} : Bool}, e2: {Laws.undel_has_backer(rest, x) == False{} : Bool}) -> {Laws.undel_has_backer(R.Dels.pick(hit, here, rest), x) == False{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def has_backer_remove_skip(+u: R.Undel, +b: Nat, +p: Nat, +x: Nat, neq: {Nat.is_eq(b, x) == False{} : Bool}, ih: {Laws.undel_has_backer(u, x) == False{} : Bool}) -> {Laws.undel_has_backer(R.Dels.skip(R.Delegation{b, p}, u), x) == False{} : Bool}:
  match u:
    case R.NoDel{}:
      {==}
    case R.Undone{up, ds}:
      %Equal.sym(Bool, Nat.is_eq(b, x), False{}, neq) : {Bool.or(_, R.Dels.has_backer(x, ds)) == False{} : Bool}
      ih

def has_backer_remove_false(+x: Nat, +ds: +List<R.Delegation>, +want: Nat, not_in: {R.Dels.has_backer(x, ds) == False{} : Bool}) -> {Laws.undel_has_backer(R.Dels.remove(ds, want), x) == False{} : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{b, p}, t}:
      with_or_false({Laws.undel_has_backer(R.Dels.remove(Con{R.Delegation{b, p}, t}, want), x) == False{} : Bool}, Nat.is_eq(b, x), R.Dels.has_backer(x, t), not_in, neq_bx => not_in_t => with_false_dup({Laws.undel_has_backer(R.Dels.remove(Con{R.Delegation{b, p}, t}, want), x) == False{} : Bool}, R.Dels.has_backer(x, t), not_in_t, nt1 => nt2 => has_backer_remove_pick(Nat.is_eq(b, want), R.Undone{p, t}, R.Dels.skip(R.Delegation{b, p}, R.Dels.remove(t, want)), x, nt1, has_backer_remove_skip(R.Dels.remove(t, want), b, p, x, neq_bx, has_backer_remove_false(x, t, want, nt2)))))

def undel_unique(+u: R.Undel) -> Bool:
  match u:
    case R.NoDel{}:
      True{}
    case R.Undone{p, ds}:
      R.Dels.unique_backers(ds)

def unique_remove_pick(+hit: Bool, +here: R.Undel, +rest: R.Undel, e1: {undel_unique(here) == True{} : Bool}, e2: {undel_unique(rest) == True{} : Bool}) -> {undel_unique(R.Dels.pick(hit, here, rest)) == True{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def unique_remove_skip(+u: R.Undel, +b: Nat, +p: Nat, not_in: {Laws.undel_has_backer(u, b) == False{} : Bool}, uniq_u: {undel_unique(u) == True{} : Bool}) -> {undel_unique(R.Dels.skip(R.Delegation{b, p}, u)) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      {==}
    case R.Undone{up, ds}:
      %Equal.sym(Bool, R.Dels.has_backer(b, ds), False{}, not_in) : {Bool.and(Bool.not(_), R.Dels.unique_backers(ds)) == True{} : Bool}
      uniq_u

def unique_backers_remove(+ds: +List<R.Delegation>, +want: Nat, uniq: {R.Dels.unique_backers(ds) == True{} : Bool}) -> {undel_unique(R.Dels.remove(ds, want)) == True{} : Bool}:
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{b, p}, t}:
      with_and({undel_unique(R.Dels.remove(Con{R.Delegation{b, p}, t}, want)) == True{} : Bool}, Bool.not(R.Dels.has_backer(b, t)), R.Dels.unique_backers(t), uniq, not_in_b => uniq_t => with_true_dup({undel_unique(R.Dels.remove(Con{R.Delegation{b, p}, t}, want)) == True{} : Bool}, R.Dels.unique_backers(t), uniq_t, ut1 => ut2 => unique_remove_pick(Nat.is_eq(b, want), R.Undone{p, t}, R.Dels.skip(R.Delegation{b, p}, R.Dels.remove(t, want)), ut1, unique_remove_skip(R.Dels.remove(t, want), b, p, has_backer_remove_false(b, t, want, not_true_to_false(R.Dels.has_backer(b, t), not_in_b)), unique_backers_remove(t, want, ut2)))))

def uniq_of_out(o: R.Out, old: Bool) -> Bool:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.Dels.unique_backers(Laws.dels_of(state))

def keep_uniq(+s: R.State, +o: R.Out) -> {R.Dels.unique_backers(Laws.dels_of(R.keep(s, o))) == uniq_of_out(o, R.Dels.unique_backers(Laws.dels_of(s))) : Bool}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def del_uniq(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat, uniq: {R.Dels.unique_backers(dels) == True{} : Bool}) -> {uniq_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), R.Dels.unique_backers(dels)) == True{} : Bool}:
  match ok:
    case False{}:
      uniq
    case True{}:
      unique_backers_set(dels, backer, pillar, uniq)

def undel_uniq(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_old: {old == True{} : Bool}, h_u: {undel_unique(u) == True{} : Bool}) -> {uniq_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), old) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      h_old
    case R.Undone{p, ds}:
      h_u

def upd_uniq(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, uniq: {R.Dels.unique_backers(dels) == True{} : Bool}) -> {uniq_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Dels.unique_backers(dels)) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      uniq
    case R.PillarUpd{ogb, ogd, es}:
      uniq

def ent_uniq(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, uniq: {R.Dels.unique_backers(dels) == True{} : Bool}) -> {uniq_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Dels.unique_backers(dels)) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      uniq
    case R.UpdatedEnt{es}:
      uniq

def sp_uniq(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, uniq: {R.Dels.unique_backers(dels) == True{} : Bool}) -> {uniq_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), R.Dels.unique_backers(dels)) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      uniq

def ss_uniq(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, uniq: {R.Dels.unique_backers(dels) == True{} : Bool}) -> {uniq_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), R.Dels.unique_backers(dels)) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      uniq

def sst_uniq(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, uniq: {R.Dels.unique_backers(dels) == True{} : Bool}) -> {uniq_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), R.Dels.unique_backers(dels)) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      uniq

def col_uniq(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, uniq: {R.Dels.unique_backers(dels) == True{} : Bool}) -> {uniq_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), R.Dels.unique_backers(dels)) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      uniq
    case R.Paid{amt, rdeps1}:
      uniq

def step_uniq(+s: R.State, +a: R.Action, uniq: {R.Dels.unique_backers(Laws.dels_of(s)) == True{} : Bool}) -> {uniq_of_out(R.step(s, a), R.Dels.unique_backers(Laws.dels_of(s))) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_uniq(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar, uniq)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      with_true_dup({uniq_of_out(R.Step.undelegate(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Dels.unique_backers(dels)) == True{} : Bool}, R.Dels.unique_backers(dels), uniq, u1 => u2 => undel_uniq(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, R.Dels.unique_backers(dels), u1, unique_backers_remove(dels, backer, u2)))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      upd_uniq(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, uniq)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      ent_uniq(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, uniq)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      uniq
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      sp_uniq(R.Settle.pillar_loop(R.Settle.count(sdp, mep, pe, ce), pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep, uniq)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      ss_uniq(R.Settle.pool_loop(R.Sentinel{}, R.Settle.count(sdp, mep, se, ce), se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep, uniq)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      sst_uniq(R.Settle.pool_loop(R.Stake{}, R.Settle.count(sdp, mep, ste, ce), ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep, uniq)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_uniq(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, uniq)

def apply_uniq(+s: R.State, +a: R.Action, uniq: {R.Dels.unique_backers(Laws.dels_of(s)) == True{} : Bool}) -> {R.Dels.unique_backers(Laws.dels_of(R.apply(s, a))) == True{} : Bool}:
  Equal.trans(Bool, R.Dels.unique_backers(Laws.dels_of(R.apply(s, a))), uniq_of_out(R.step(s, a), R.Dels.unique_backers(Laws.dels_of(s))), True{}, keep_uniq(s, R.step(s, a)), step_uniq(s, a, uniq))

def Laws.unique_backers_preserved(as, s, uniq):
  match as:
    case Nil{}:
      uniq
    case Con{a, t}:
      Laws.unique_backers_preserved(t, R.apply(s, a), apply_uniq(s, a, uniq))

# Law 3: delegation_weight_bounded_by_znn
# ---------------------------------------

def total_weight_zero_at_step(+a: Nat, +b: Nat, +t: +List<R.Delegation>, +znn: +List<Nat>, h1: {L.Bal.get(a, bal_zero_at(b, znn)) == L.Bal.get(a, znn) : Nat}, h2: {R.Dels.total_weight(t, bal_zero_at(b, znn)) == R.Dels.total_weight(t, znn) : Nat}) -> {Nat.add(L.Bal.get(a, bal_zero_at(b, znn)), R.Dels.total_weight(t, bal_zero_at(b, znn))) == Nat.add(L.Bal.get(a, znn), R.Dels.total_weight(t, znn)) : Nat}:
  %Equal.sym(Nat, L.Bal.get(a, bal_zero_at(b, znn)), L.Bal.get(a, znn), h1) : {Nat.add(_, R.Dels.total_weight(t, bal_zero_at(b, znn))) == Nat.add(L.Bal.get(a, znn), R.Dels.total_weight(t, znn)) : Nat}
  %Equal.sym(Nat, R.Dels.total_weight(t, bal_zero_at(b, znn)), R.Dels.total_weight(t, znn), h2) : {Nat.add(L.Bal.get(a, znn), _) == Nat.add(L.Bal.get(a, znn), R.Dels.total_weight(t, znn)) : Nat}
  {==}

def total_weight_zero_at(+ds: +List<R.Delegation>, +b: Nat, +znn: +List<Nat>, not_in: {R.Dels.has_backer(b, ds) == False{} : Bool}) -> {R.Dels.total_weight(ds, bal_zero_at(b, znn)) == R.Dels.total_weight(ds, znn) : Nat}:
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{a, p}, t}:
      with_or_false({Nat.add(L.Bal.get(a, bal_zero_at(b, znn)), R.Dels.total_weight(t, bal_zero_at(b, znn))) == Nat.add(L.Bal.get(a, znn), R.Dels.total_weight(t, znn)) : Nat}, Nat.is_eq(a, b), R.Dels.has_backer(b, t), not_in, neq_ab => not_in_t => total_weight_zero_at_step(a, b, t, znn, bal_get_zero_at_neq(a, b, znn, neq_ab), total_weight_zero_at(t, b, znn, not_in_t)))

def weight_bounded_step(+b: Nat, +t: +List<R.Delegation>, +znn: +List<Nat>, eq_tw: {R.Dels.total_weight(t, bal_zero_at(b, znn)) == R.Dels.total_weight(t, znn) : Nat}, ih: {Nat.is_le(R.Dels.total_weight(t, bal_zero_at(b, znn)), L.Bal.sum(bal_zero_at(b, znn))) == True{} : Bool}) -> {Nat.is_le(Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)), L.Bal.sum(znn)) == True{} : Bool}:
  +tw_le = Equal.trans(Bool, Nat.is_le(R.Dels.total_weight(t, znn), L.Bal.sum(bal_zero_at(b, znn))), Nat.is_le(R.Dels.total_weight(t, bal_zero_at(b, znn)), L.Bal.sum(bal_zero_at(b, znn))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, L.Bal.sum(bal_zero_at(b, znn))), R.Dels.total_weight(t, znn), R.Dels.total_weight(t, bal_zero_at(b, znn)), Equal.sym(Nat, R.Dels.total_weight(t, bal_zero_at(b, znn)), R.Dels.total_weight(t, znn), eq_tw)), ih)
  +sum_le = A.le_add_mono(L.Bal.get(b, znn), L.Bal.get(b, znn), R.Dels.total_weight(t, znn), L.Bal.sum(bal_zero_at(b, znn)), A.le_refl(L.Bal.get(b, znn)), tw_le)
  Equal.trans(Bool, Nat.is_le(Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)), L.Bal.sum(znn)), Nat.is_le(Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)), Nat.add(L.Bal.get(b, znn), L.Bal.sum(bal_zero_at(b, znn)))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)), x), L.Bal.sum(znn), Nat.add(L.Bal.get(b, znn), L.Bal.sum(bal_zero_at(b, znn))), bal_sum_zero_at(b, znn)), sum_le)

def Laws.delegation_weight_bounded_by_znn(ds, znn, uniq):
  match ds:
    case Nil{}:
      A.le_zero(L.Bal.sum(znn))
    case Con{R.Delegation{b, p}, t}:
      with_and({Nat.is_le(Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)), L.Bal.sum(znn)) == True{} : Bool}, Bool.not(R.Dels.has_backer(b, t)), R.Dels.unique_backers(t), uniq, not_in_b => uniq_t => weight_bounded_step(b, t, znn, total_weight_zero_at(t, b, znn, not_true_to_false(R.Dels.has_backer(b, t), not_in_b)), Laws.delegation_weight_bounded_by_znn(t, bal_zero_at(b, znn), uniq_t)))

# Law 4: redelegate_sets_target_pillar & redelegate_preserves_total_weight
# ------------------------------------------------------------------------

def pillar_of_set_go(+hit: Bool, +b: Nat, +p: Nat, +backer: Nat, +new_p: Nat, +t: +List<R.Delegation>, eq_bb: {Nat.is_eq(b, backer) == hit : Bool}, ih: {R.Dels.pillar_of(backer, R.Dels.set(t, backer, new_p)) == Some{new_p} : Maybe<&2, Nat>}) -> {R.Dels.pillar_of(backer, R.Dels.set.go(hit, b, p, new_p, t, R.Dels.set(t, backer, new_p))) == Some{new_p} : Maybe<&2, Nat>}:
  match hit:
    case True{}:
      %Equal.sym(Bool, Nat.is_eq(b, backer), True{}, eq_bb) : {R.Dels.pillar_of.go(_, new_p, R.Dels.pillar_of(backer, t)) == Some{new_p} : Maybe<&2, Nat>}
      {==}
    case False{}:
      %Equal.sym(Bool, Nat.is_eq(b, backer), False{}, eq_bb) : {R.Dels.pillar_of.go(_, p, R.Dels.pillar_of(backer, R.Dels.set(t, backer, new_p))) == Some{new_p} : Maybe<&2, Nat>}
      ih

def Laws.redelegate_sets_target_pillar(ds, backer, new_p):
  match ds:
    case Nil{}:
      %Equal.sym(Bool, Nat.is_eq(backer, backer), True{}, nat_eq_refl(backer)) : {R.Dels.pillar_of.go(_, new_p, None{}) == Some{new_p} : Maybe<&2, Nat>}
      {==}
    case Con{R.Delegation{b, p}, t}:
      pillar_of_set_go(Nat.is_eq(b, backer), b, p, backer, new_p, t, {==}, Laws.redelegate_sets_target_pillar(t, backer, new_p))

def redel_weight_go(+hit: Bool, +b: Nat, +p: Nat, +backer: Nat, +new_p: Nat, +t: +List<R.Delegation>, +znn: +List<Nat>, has: {Bool.or(hit, R.Dels.has_backer(backer, t)) == True{} : Bool}, ih: {R.Dels.has_backer(backer, t) == True{} : Bool} -> {R.Dels.total_weight(R.Dels.set(t, backer, new_p), znn) == R.Dels.total_weight(t, znn) : Nat}) -> {R.Dels.total_weight(R.Dels.set.go(hit, b, p, new_p, t, R.Dels.set(t, backer, new_p)), znn) == Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)) : Nat}:
  match hit:
    case True{}:
      {==}
    case False{}:
      %Equal.sym(Nat, R.Dels.total_weight(R.Dels.set(t, backer, new_p), znn), R.Dels.total_weight(t, znn), ih(has)) : {Nat.add(L.Bal.get(b, znn), _) == Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)) : Nat}
      {==}

def Laws.redelegate_preserves_total_weight(ds, znn, backer, new_p, has):
  match ds:
    case Nil{}:
      Empty.absurd({R.Dels.total_weight(R.Dels.set(Nil{}, backer, new_p), znn) == 0n : Nat}, N.false_is_not_true(has))
    case Con{R.Delegation{b, p}, t}:
      redel_weight_go(Nat.is_eq(b, backer), b, p, backer, new_p, t, znn, has, h => Laws.redelegate_preserves_total_weight(t, znn, backer, new_p, h))

# Law 5: undelegate_removes_backer & undelegate_subtracts_weight
# --------------------------------------------------------------

def undel_rem_backer_pick(+hit: Bool, +b: Nat, +p: Nat, +t: +List<R.Delegation>, +backer: Nat, eq_bb: {Nat.is_eq(b, backer) == hit : Bool}, not_in_b: {R.Dels.has_backer(b, t) == False{} : Bool}, ih: {Laws.undel_has_backer(R.Dels.remove(t, backer), backer) == False{} : Bool}) -> {Laws.undel_has_backer(R.Dels.pick(hit, R.Undone{p, t}, R.Dels.skip(R.Delegation{b, p}, R.Dels.remove(t, backer))), backer) == False{} : Bool}:
  match hit:
    case True{}:
      +eq = nat_eq_to_eq(b, backer, eq_bb)
      Equal.trans(Bool, R.Dels.has_backer(backer, t), R.Dels.has_backer(b, t), False{}, Equal.cong(Nat, Bool, x => R.Dels.has_backer(x, t), backer, b, Equal.sym(Nat, b, backer, eq)), not_in_b)
    case False{}:
      has_backer_remove_skip(R.Dels.remove(t, backer), b, p, backer, eq_bb, ih)

def Laws.undelegate_removes_backer(ds, backer, uniq):
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{b, p}, t}:
      with_and({Laws.undel_has_backer(R.Dels.remove(Con{R.Delegation{b, p}, t}, backer), backer) == False{} : Bool}, Bool.not(R.Dels.has_backer(b, t)), R.Dels.unique_backers(t), uniq, not_in_b => uniq_t => undel_rem_backer_pick(Nat.is_eq(b, backer), b, p, t, backer, {==}, not_true_to_false(R.Dels.has_backer(b, t), not_in_b), Laws.undelegate_removes_backer(t, backer, uniq_t)))

def undel_weight_skip(+u: R.Undel, +b: Nat, +p: Nat, +backer: Nat, +znn: +List<Nat>, +wt: Nat, ih: {Laws.undel_weight(u, backer, znn, wt) == wt : Nat}) -> {Laws.undel_weight(R.Dels.skip(R.Delegation{b, p}, u), backer, znn, Nat.add(L.Bal.get(b, znn), wt)) == Nat.add(L.Bal.get(b, znn), wt) : Nat}:
  match u:
    case R.NoDel{}:
      {==}
    case R.Undone{up, ds}:
      %Equal.sym(Nat, Nat.add(Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(ds, znn)), L.Bal.get(backer, znn)), Nat.add(L.Bal.get(b, znn), Nat.add(R.Dels.total_weight(ds, znn), L.Bal.get(backer, znn))), N.add_assoc(L.Bal.get(b, znn), R.Dels.total_weight(ds, znn), L.Bal.get(backer, znn))) : {_ == Nat.add(L.Bal.get(b, znn), wt) : Nat}
      %Equal.sym(Nat, Nat.add(R.Dels.total_weight(ds, znn), L.Bal.get(backer, znn)), wt, ih) : {Nat.add(L.Bal.get(b, znn), _) == Nat.add(L.Bal.get(b, znn), wt) : Nat}
      {==}

def undel_weight_pick(+hit: Bool, +b: Nat, +p: Nat, +t: +List<R.Delegation>, +backer: Nat, +znn: +List<Nat>, eq_bb: {Nat.is_eq(b, backer) == hit : Bool}, ih: {Laws.undel_weight(R.Dels.remove(t, backer), backer, znn, R.Dels.total_weight(t, znn)) == R.Dels.total_weight(t, znn) : Nat}) -> {Laws.undel_weight(R.Dels.pick(hit, R.Undone{p, t}, R.Dels.skip(R.Delegation{b, p}, R.Dels.remove(t, backer))), backer, znn, Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn))) == Nat.add(L.Bal.get(b, znn), R.Dels.total_weight(t, znn)) : Nat}:
  match hit:
    case True{}:
      +eq = nat_eq_to_eq(b, backer, eq_bb)
      %Equal.sym(Nat, b, backer, eq) : {Nat.add(R.Dels.total_weight(t, znn), L.Bal.get(backer, znn)) == Nat.add(L.Bal.get(_, znn), R.Dels.total_weight(t, znn)) : Nat}
      N.add_comm(R.Dels.total_weight(t, znn), L.Bal.get(backer, znn))
    case False{}:
      undel_weight_skip(R.Dels.remove(t, backer), b, p, backer, znn, R.Dels.total_weight(t, znn), ih)

def Laws.undelegate_subtracts_weight(ds, znn, backer):
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{b, p}, t}:
      undel_weight_pick(Nat.is_eq(b, backer), b, p, t, backer, znn, {==}, Laws.undelegate_subtracts_weight(t, znn, backer))

# Law 6: delegate_revoked_pillar_refused
# --------------------------------------

def Laws.delegate_revoked_pillar_refused(s, backer, pillar, dead):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      %Equal.sym(Bool, R.Entities.is_active_pillar(es, pillar), False{}, dead) : {R.Step.delegate(_, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar) == R.Refused{} : R.Out}
      {==}

# Laws 7 & 8: Pillar percentage, production, and scheduled terms invariants
# -------------------------------------------------------------------------

def upd_no_pick(+hit: Bool, +here: R.UpdPillarOut, +rest: R.UpdPillarOut, e1: {here == R.NoPillarUpd{} : R.UpdPillarOut}, e2: {rest == R.NoPillarUpd{} : R.UpdPillarOut}) -> {R.UpdPillar.pick(hit, here, rest) == R.NoPillarUpd{} : R.UpdPillarOut}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def upd_no_skip(+e: R.Entity, +r: R.UpdPillarOut, h: {r == R.NoPillarUpd{} : R.UpdPillarOut}) -> {R.UpdPillar.skip(e, r) == R.NoPillarUpd{} : R.UpdPillarOut}:
  %Equal.sym(R.UpdPillarOut, r, R.NoPillarUpd{}, h) : {R.UpdPillar.skip(e, _) == R.NoPillarUpd{} : R.UpdPillarOut}
  {==}

def update_pillar_bad_gb_step(+id: Nat, +role: R.Role, +owner: Nat, +active: Bool, +rev_ep: Maybe<&2, Nat>, +eligible: Bool, +weight: Nat, +expected: Nat, +asecs: Nat, +edur: Nat, +old_gb: Nat, +old_gd: Nat, +t: +List<R.Entity>, +want: Nat, +caller: Nat, +gb: Nat, +gd: Nat, gb_f1: {Nat.is_le(gb, 100n) == False{} : Bool}, ih: {R.Entities.update_pillar(t, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}) -> {R.Entities.update_pillar(Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}:
  +ok_f = PP.and5_false_4(R.Role.is_eq(role, R.Pillar{}), Nat.is_eq(caller, owner), active, Nat.is_le(gb, 100n), Nat.is_le(gd, 100n), gb_f1)
  +here_f = Equal.cong(Bool, R.UpdPillarOut, x => R.UpdPillar.here(x, old_gb, old_gd, R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t), Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))))), False{}, ok_f)
  upd_no_pick(Nat.is_eq(id, want), R.UpdPillar.here(Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))))), old_gb, old_gd, R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t), R.UpdPillar.skip(R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, R.Entities.update_pillar(t, want, caller, gb, gd)), here_f, upd_no_skip(R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, R.Entities.update_pillar(t, want, caller, gb, gd), ih))

def update_pillar_bad_gb(+es: +List<R.Entity>, +want: Nat, +caller: Nat, +gb: Nat, +gd: Nat, gb_f: {Nat.is_le(gb, 100n) == False{} : Bool}) -> {R.Entities.update_pillar(es, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}:
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}:
      with_false_dup({R.Entities.update_pillar(Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}, Nat.is_le(gb, 100n), gb_f, g1 => g2 => update_pillar_bad_gb_step(id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd, t, want, caller, gb, gd, g1, update_pillar_bad_gb(t, want, caller, gb, gd, g2)))

def update_pillar_bad_gd_step(+id: Nat, +role: R.Role, +owner: Nat, +active: Bool, +rev_ep: Maybe<&2, Nat>, +eligible: Bool, +weight: Nat, +expected: Nat, +asecs: Nat, +edur: Nat, +old_gb: Nat, +old_gd: Nat, +t: +List<R.Entity>, +want: Nat, +caller: Nat, +gb: Nat, +gd: Nat, gd_f1: {Nat.is_le(gd, 100n) == False{} : Bool}, ih: {R.Entities.update_pillar(t, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}) -> {R.Entities.update_pillar(Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}:
  +ok_f = PP.and5_false_5(R.Role.is_eq(role, R.Pillar{}), Nat.is_eq(caller, owner), active, Nat.is_le(gb, 100n), Nat.is_le(gd, 100n), gd_f1)
  +here_f = Equal.cong(Bool, R.UpdPillarOut, x => R.UpdPillar.here(x, old_gb, old_gd, R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t), Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))))), False{}, ok_f)
  upd_no_pick(Nat.is_eq(id, want), R.UpdPillar.here(Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))))), old_gb, old_gd, R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t), R.UpdPillar.skip(R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, R.Entities.update_pillar(t, want, caller, gb, gd)), here_f, upd_no_skip(R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, R.Entities.update_pillar(t, want, caller, gb, gd), ih))

def update_pillar_bad_gd(+es: +List<R.Entity>, +want: Nat, +caller: Nat, +gb: Nat, +gd: Nat, gd_f: {Nat.is_le(gd, 100n) == False{} : Bool}) -> {R.Entities.update_pillar(es, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}:
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}:
      with_false_dup({R.Entities.update_pillar(Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}, want, caller, gb, gd) == R.NoPillarUpd{} : R.UpdPillarOut}, Nat.is_le(gd, 100n), gd_f, g1 => g2 => update_pillar_bad_gd_step(id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd, t, want, caller, gb, gd, g1, update_pillar_bad_gd(t, want, caller, gb, gd, g2)))

def Laws.invalid_pillar_give_block_refused(s, id, caller, gb, gd, over):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +no = update_pillar_bad_gb(es, id, caller, gb, gd, A.gt_to_le_false(gb, 100n, over))
      %Equal.sym(R.UpdPillarOut, R.Entities.update_pillar(es, id, caller, gb, gd), R.NoPillarUpd{}, no) : {R.Step.update_pillar(_, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep) == R.Refused{} : R.Out}
      {==}

def Laws.invalid_pillar_give_del_refused(s, id, caller, gb, gd, over):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +no = update_pillar_bad_gd(es, id, caller, gb, gd, A.gt_to_le_false(gd, 100n, over))
      %Equal.sym(R.UpdPillarOut, R.Entities.update_pillar(es, id, caller, gb, gd), R.NoPillarUpd{}, no) : {R.Step.update_pillar(_, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep) == R.Refused{} : R.Out}
      {==}

# Preservation of Entities.valid_pcts, Entities.valid_prod, and Terms.valid_pcts

def upd_out_valid(+r: R.UpdPillarOut, +ngb: Nat, +ngd: Nat) -> Bool:
  match r:
    case R.NoPillarUpd{}:
      True{}
    case R.PillarUpd{ogb, ogd, es}:
      Bool.and(Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), R.Entities.valid_pcts(es)))

def upd_valid_pick(+hit: Bool, +here: R.UpdPillarOut, +rest: R.UpdPillarOut, +ngb: Nat, +ngd: Nat, e1: {upd_out_valid(here, ngb, ngd) == True{} : Bool}, e2: {upd_out_valid(rest, ngb, ngd) == True{} : Bool}) -> {upd_out_valid(R.UpdPillar.pick(hit, here, rest), ngb, ngd) == True{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def upd_valid_skip(+e: R.Entity, +r: R.UpdPillarOut, +ngb: Nat, +ngd: Nat, ve: {R.Entity.valid_pct(e) == True{} : Bool}, vr: {upd_out_valid(r, ngb, ngd) == True{} : Bool}) -> {upd_out_valid(R.UpdPillar.skip(e, r), ngb, ngd) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      {==}
    case R.PillarUpd{ogb, ogd, es}:
      with_and({Bool.and(Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es)))) == True{} : Bool}, Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), R.Entities.valid_pcts(es)), vr, h_old => h_rest => with_and({Bool.and(Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es)))) == True{} : Bool}, Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), R.Entities.valid_pcts(es), h_rest, h_new => h_es => Equal.trans(Bool, Bool.and(Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es)))), Bool.and(True{}, Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es)))), True{}, Equal.cong(Bool, Bool, x => Bool.and(x, Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es)))), Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), True{}, h_old), Equal.trans(Bool, Bool.and(Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es))), Bool.and(True{}, Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es))), True{}, Equal.cong(Bool, Bool, x => Bool.and(x, Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es))), Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)), True{}, h_new), Equal.trans(Bool, Bool.and(R.Entity.valid_pct(e), R.Entities.valid_pcts(es)), Bool.and(True{}, R.Entities.valid_pcts(es)), True{}, Equal.cong(Bool, Bool, x => Bool.and(x, R.Entities.valid_pcts(es)), R.Entity.valid_pct(e), True{}, ve), h_es)))))

def upd_here_valid(+a: Bool, +b: Bool, +c: Bool, +vp_new: Bool, +id: Nat, +role: R.Role, +owner: Nat, +active: Bool, +rev_ep: Maybe<&2, Nat>, +eligible: Bool, +weight: Nat, +expected: Nat, +asecs: Nat, +edur: Nat, +ogb: Nat, +ogd: Nat, +gb: Nat, +gd: Nat, +t: +List<R.Entity>, h_old: {Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)) == True{} : Bool}, h_new: {Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)) == vp_new : Bool}, vt: {R.Entities.valid_pcts(t) == True{} : Bool}) -> {upd_out_valid(R.UpdPillar.here(Bool.and(a, Bool.and(b, Bool.and(c, vp_new))), ogb, ogd, R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t), gb, gd) == True{} : Bool}:
  match a b c vp_new:
    case True{} True{} True{} True{}:
      with_true_dup({Bool.and(Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t)))) == True{} : Bool}, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), h_new, hn1 => hn2 => Equal.trans(Bool, Bool.and(Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t)))), Bool.and(True{}, Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t)))), True{}, Equal.cong(Bool, Bool, x => Bool.and(x, Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t)))), Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), True{}, h_old), Equal.trans(Bool, Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t))), Bool.and(True{}, Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t))), True{}, Equal.cong(Bool, Bool, x => Bool.and(x, Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t))), Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), True{}, hn1), Equal.trans(Bool, Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(t)), Bool.and(True{}, R.Entities.valid_pcts(t)), True{}, Equal.cong(Bool, Bool, x => Bool.and(x, R.Entities.valid_pcts(t)), Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), True{}, hn2), vt))))
    case False{} _ _ _:
      {==}
    case True{} False{} _ _:
      {==}
    case True{} True{} False{} _:
      {==}
    case True{} True{} True{} False{}:
      {==}

def update_pillar_valid(+es: +List<R.Entity>, +want: Nat, +caller: Nat, +gb: Nat, +gd: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {upd_out_valid(R.Entities.update_pillar(es, want, caller, gb, gd), gb, gd) == True{} : Bool}:
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}:
      +e_old = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd} : R.Entity}
      with_and({upd_out_valid(R.Entities.update_pillar(Con{e_old, t}, want, caller, gb, gd), gb, gd) == True{} : Bool}, R.Entity.valid_pct(e_old), R.Entities.valid_pcts(t), vp, ve => vt => with_true_dup({upd_out_valid(R.Entities.update_pillar(Con{e_old, t}, want, caller, gb, gd), gb, gd) == True{} : Bool}, R.Entity.valid_pct(e_old), ve, ve1 => ve2 => with_true_dup({upd_out_valid(R.Entities.update_pillar(Con{e_old, t}, want, caller, gb, gd), gb, gd) == True{} : Bool}, R.Entities.valid_pcts(t), vt, vt1 => vt2 => upd_valid_pick(Nat.is_eq(id, want), R.UpdPillar.here(Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))))), old_gb, old_gd, R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t), R.UpdPillar.skip(e_old, R.Entities.update_pillar(t, want, caller, gb, gd)), gb, gd, upd_here_valid(R.Role.is_eq(role, R.Pillar{}), Nat.is_eq(caller, owner), active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd, gb, gd, t, ve1, {==}, vt1), upd_valid_skip(e_old, R.Entities.update_pillar(t, want, caller, gb, gd), gb, gd, ve2, update_pillar_valid(t, want, caller, gb, gd, vt2))))))

def ent_out_valid(+r: R.EntOut) -> Bool:
  match r:
    case R.NoEnt{}:
      True{}
    case R.UpdatedEnt{es}:
      R.Entities.valid_pcts(es)

def ent_valid_pick(+hit: Bool, +here: R.EntOut, +rest: R.EntOut, e1: {ent_out_valid(here) == True{} : Bool}, e2: {ent_out_valid(rest) == True{} : Bool}) -> {ent_out_valid(R.Ent.pick(hit, here, rest)) == True{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def ent_valid_skip(+e: R.Entity, +r: R.EntOut, ve: {R.Entity.valid_pct(e) == True{} : Bool}, vr: {ent_out_valid(r) == True{} : Bool}) -> {ent_out_valid(R.Ent.skip(e, r)) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      {==}
    case R.UpdatedEnt{es}:
      %Equal.sym(Bool, R.Entity.valid_pct(e), True{}, ve) : {Bool.and(_, R.Entities.valid_pcts(es)) == True{} : Bool}
      vr

def revoke_here_valid(+ok: Bool, +e: R.Entity, +t: +List<R.Entity>, ve: {R.Entity.valid_pct(e) == True{} : Bool}, vt: {R.Entities.valid_pcts(t) == True{} : Bool}) -> {ent_out_valid(R.Ent.here(ok, e, t)) == True{} : Bool}:
  match ok:
    case False{}:
      {==}
    case True{}:
      %Equal.sym(Bool, R.Entity.valid_pct(e), True{}, ve) : {Bool.and(_, R.Entities.valid_pcts(t)) == True{} : Bool}
      vt

def revoke_valid(+es: +List<R.Entity>, +want: Nat, +caller: Nat, +ce: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {ent_out_valid(R.Entities.revoke(es, want, caller, ce)) == True{} : Bool}:
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      +e_old = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      +e_rev = {R.Entity{id, role, owner, False{}, Some{ce}, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      with_and({ent_out_valid(R.Entities.revoke(Con{e_old, t}, want, caller, ce)) == True{} : Bool}, R.Entity.valid_pct(e_old), R.Entities.valid_pcts(t), vp, ve => vt => with_true_dup({ent_out_valid(R.Entities.revoke(Con{e_old, t}, want, caller, ce)) == True{} : Bool}, R.Entity.valid_pct(e_old), ve, ve1 => ve2 => with_true_dup({ent_out_valid(R.Entities.revoke(Con{e_old, t}, want, caller, ce)) == True{} : Bool}, R.Entities.valid_pcts(t), vt, vt1 => vt2 => ent_valid_pick(Nat.is_eq(id, want), R.Ent.here(Bool.and(Nat.is_eq(caller, owner), active), e_rev, t), R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce)), revoke_here_valid(Bool.and(Nat.is_eq(caller, owner), active), e_rev, t, ve1, vt1), ent_valid_skip(e_old, R.Entities.revoke(t, want, caller, ce), ve2, revoke_valid(t, want, caller, ce, vt2))))))

def vp_of_out(o: R.Out, old: Bool) -> Bool:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.Entities.valid_pcts(Laws.entities_of(state))

def keep_vp(+s: R.State, +o: R.Out) -> {R.Entities.valid_pcts(Laws.entities_of(R.keep(s, o))) == vp_of_out(o, R.Entities.valid_pcts(Laws.entities_of(s))) : Bool}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def del_vp(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {vp_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), R.Entities.valid_pcts(es)) == True{} : Bool}:
  match ok:
    case False{}:
      vp
    case True{}:
      vp

def undel_vp(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {vp_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Entities.valid_pcts(es)) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      vp
    case R.Undone{p, ds}:
      vp

def upd_vp(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_old: {old == True{} : Bool}, h_r: {upd_out_valid(r, gb, gd) == True{} : Bool}) -> {vp_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), old) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      h_old
    case R.PillarUpd{ogb, ogd, es}:
      with_and({R.Entities.valid_pcts(es) == True{} : Bool}, Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(es)), h_r, ho => hrest => with_and({R.Entities.valid_pcts(es) == True{} : Bool}, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(es), hrest, hn => hes => hes))

def ent_vp(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_old: {old == True{} : Bool}, h_r: {ent_out_valid(r) == True{} : Bool}) -> {vp_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), old) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      h_old
    case R.UpdatedEnt{es}:
      h_r

def sp_vp(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {vp_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), R.Entities.valid_pcts(es)) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      vp

def ss_vp(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {vp_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), R.Entities.valid_pcts(es)) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      vp

def sst_vp(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {vp_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), R.Entities.valid_pcts(es)) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      vp

def col_vp(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}) -> {vp_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), R.Entities.valid_pcts(es)) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      vp
    case R.Paid{amt, rdeps1}:
      vp

def step_vp(+s: R.State, +a: R.Action, vp: {R.Entities.valid_pcts(Laws.entities_of(s)) == True{} : Bool}) -> {vp_of_out(R.step(s, a), R.Entities.valid_pcts(Laws.entities_of(s))) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_vp(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar, vp)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_vp(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, vp)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      with_true_dup({vp_of_out(R.Step.update_pillar(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Entities.valid_pcts(es)) == True{} : Bool}, R.Entities.valid_pcts(es), vp, vp1 => vp2 => upd_vp(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, R.Entities.valid_pcts(es), vp1, update_pillar_valid(es, id, caller, gb, gd, vp2)))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      with_true_dup({vp_of_out(R.Step.ent(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Entities.valid_pcts(es)) == True{} : Bool}, R.Entities.valid_pcts(es), vp, vp1 => vp2 => ent_vp(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, R.Entities.valid_pcts(es), vp1, revoke_valid(es, id, caller, ce, vp2)))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      vp
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      sp_vp(R.Settle.pillar_loop(R.Settle.count(sdp, mep, pe, ce), pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep, vp)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      ss_vp(R.Settle.pool_loop(R.Sentinel{}, R.Settle.count(sdp, mep, se, ce), se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep, vp)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      sst_vp(R.Settle.pool_loop(R.Stake{}, R.Settle.count(sdp, mep, ste, ce), ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep, vp)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_vp(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, vp)

def apply_vp(+s: R.State, +a: R.Action, vp: {R.Entities.valid_pcts(Laws.entities_of(s)) == True{} : Bool}) -> {R.Entities.valid_pcts(Laws.entities_of(R.apply(s, a))) == True{} : Bool}:
  Equal.trans(Bool, R.Entities.valid_pcts(Laws.entities_of(R.apply(s, a))), vp_of_out(R.step(s, a), R.Entities.valid_pcts(Laws.entities_of(s))), True{}, keep_vp(s, R.step(s, a)), step_vp(s, a, vp))

def Laws.valid_pcts_preserved(as, s, vp):
  match as:
    case Nil{}:
      vp
    case Con{a, t}:
      Laws.valid_pcts_preserved(t, R.apply(s, a), apply_vp(s, a, vp))

# valid_prod_preserved (M3.3)

def upd_out_vpr(+r: R.UpdPillarOut) -> Bool:
  match r:
    case R.NoPillarUpd{}:
      True{}
    case R.PillarUpd{ogb, ogd, es}:
      R.Entities.valid_prod(es)

def upd_vpr_pick(+hit: Bool, +here: R.UpdPillarOut, +rest: R.UpdPillarOut, e1: {upd_out_vpr(here) == True{} : Bool}, e2: {upd_out_vpr(rest) == True{} : Bool}) -> {upd_out_vpr(R.UpdPillar.pick(hit, here, rest)) == True{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def upd_vpr_skip(+e: R.Entity, +r: R.UpdPillarOut, ve: {R.Entity.valid_prod(e) == True{} : Bool}, vr: {upd_out_vpr(r) == True{} : Bool}) -> {upd_out_vpr(R.UpdPillar.skip(e, r)) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      {==}
    case R.PillarUpd{ogb, ogd, es}:
      %Equal.sym(Bool, R.Entity.valid_prod(e), True{}, ve) : {Bool.and(_, R.Entities.valid_prod(es)) == True{} : Bool}
      vr

def upd_vpr_here(+ok: Bool, +ogb: Nat, +ogd: Nat, +e: R.Entity, +t: +List<R.Entity>, ve: {R.Entity.valid_prod(e) == True{} : Bool}, vt: {R.Entities.valid_prod(t) == True{} : Bool}) -> {upd_out_vpr(R.UpdPillar.here(ok, ogb, ogd, e, t)) == True{} : Bool}:
  match ok:
    case False{}:
      {==}
    case True{}:
      %Equal.sym(Bool, R.Entity.valid_prod(e), True{}, ve) : {Bool.and(_, R.Entities.valid_prod(t)) == True{} : Bool}
      vt

def update_pillar_vpr(+es: +List<R.Entity>, +want: Nat, +caller: Nat, +gb: Nat, +gd: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {upd_out_vpr(R.Entities.update_pillar(es, want, caller, gb, gd)) == True{} : Bool}:
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd}, t}:
      +e_old = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, old_gb, old_gd} : R.Entity}
      +e_new = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      with_and({upd_out_vpr(R.Entities.update_pillar(Con{e_old, t}, want, caller, gb, gd)) == True{} : Bool}, R.Entity.valid_prod(e_old), R.Entities.valid_prod(t), vpr, ve => vt => with_true_dup({upd_out_vpr(R.Entities.update_pillar(Con{e_old, t}, want, caller, gb, gd)) == True{} : Bool}, R.Entity.valid_prod(e_old), ve, ve1 => ve2 => with_true_dup({upd_out_vpr(R.Entities.update_pillar(Con{e_old, t}, want, caller, gb, gd)) == True{} : Bool}, R.Entities.valid_prod(t), vt, vt1 => vt2 => upd_vpr_pick(Nat.is_eq(id, want), R.UpdPillar.here(Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))))), old_gb, old_gd, e_new, t), R.UpdPillar.skip(e_old, R.Entities.update_pillar(t, want, caller, gb, gd)), upd_vpr_here(Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Nat.is_eq(caller, owner), Bool.and(active, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))))), old_gb, old_gd, e_new, t, ve1, vt1), upd_vpr_skip(e_old, R.Entities.update_pillar(t, want, caller, gb, gd), ve2, update_pillar_vpr(t, want, caller, gb, gd, vt2))))))

def ent_out_vpr(+r: R.EntOut) -> Bool:
  match r:
    case R.NoEnt{}:
      True{}
    case R.UpdatedEnt{es}:
      R.Entities.valid_prod(es)

def ent_vpr_pick(+hit: Bool, +here: R.EntOut, +rest: R.EntOut, e1: {ent_out_vpr(here) == True{} : Bool}, e2: {ent_out_vpr(rest) == True{} : Bool}) -> {ent_out_vpr(R.Ent.pick(hit, here, rest)) == True{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def ent_vpr_skip(+e: R.Entity, +r: R.EntOut, ve: {R.Entity.valid_prod(e) == True{} : Bool}, vr: {ent_out_vpr(r) == True{} : Bool}) -> {ent_out_vpr(R.Ent.skip(e, r)) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      {==}
    case R.UpdatedEnt{es}:
      %Equal.sym(Bool, R.Entity.valid_prod(e), True{}, ve) : {Bool.and(_, R.Entities.valid_prod(es)) == True{} : Bool}
      vr

def revoke_vpr_here(+ok: Bool, +e: R.Entity, +t: +List<R.Entity>, ve: {R.Entity.valid_prod(e) == True{} : Bool}, vt: {R.Entities.valid_prod(t) == True{} : Bool}) -> {ent_out_vpr(R.Ent.here(ok, e, t)) == True{} : Bool}:
  match ok:
    case False{}:
      {==}
    case True{}:
      %Equal.sym(Bool, R.Entity.valid_prod(e), True{}, ve) : {Bool.and(_, R.Entities.valid_prod(t)) == True{} : Bool}
      vt

def revoke_vpr(+es: +List<R.Entity>, +want: Nat, +caller: Nat, +ce: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {ent_out_vpr(R.Entities.revoke(es, want, caller, ce)) == True{} : Bool}:
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      +e_old = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      +e_rev = {R.Entity{id, role, owner, False{}, Some{ce}, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      with_and({ent_out_vpr(R.Entities.revoke(Con{e_old, t}, want, caller, ce)) == True{} : Bool}, R.Entity.valid_prod(e_old), R.Entities.valid_prod(t), vpr, ve => vt => with_true_dup({ent_out_vpr(R.Entities.revoke(Con{e_old, t}, want, caller, ce)) == True{} : Bool}, R.Entity.valid_prod(e_old), ve, ve1 => ve2 => with_true_dup({ent_out_vpr(R.Entities.revoke(Con{e_old, t}, want, caller, ce)) == True{} : Bool}, R.Entities.valid_prod(t), vt, vt1 => vt2 => ent_vpr_pick(Nat.is_eq(id, want), R.Ent.here(Bool.and(Nat.is_eq(caller, owner), active), e_rev, t), R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce)), revoke_vpr_here(Bool.and(Nat.is_eq(caller, owner), active), e_rev, t, ve1, vt1), ent_vpr_skip(e_old, R.Entities.revoke(t, want, caller, ce), ve2, revoke_vpr(t, want, caller, ce, vt2))))))

def vpr_of_out(o: R.Out, old: Bool) -> Bool:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.Entities.valid_prod(Laws.entities_of(state))

def keep_vpr(+s: R.State, +o: R.Out) -> {R.Entities.valid_prod(Laws.entities_of(R.keep(s, o))) == vpr_of_out(o, R.Entities.valid_prod(Laws.entities_of(s))) : Bool}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def del_vpr(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {vpr_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), R.Entities.valid_prod(es)) == True{} : Bool}:
  match ok:
    case False{}:
      vpr
    case True{}:
      vpr

def undel_vpr(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {vpr_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Entities.valid_prod(es)) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      vpr
    case R.Undone{p, ds}:
      vpr

def upd_vpr(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_old: {old == True{} : Bool}, h_r: {upd_out_vpr(r) == True{} : Bool}) -> {vpr_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), old) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      h_old
    case R.PillarUpd{ogb, ogd, es}:
      h_r

def ent_vpr(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_old: {old == True{} : Bool}, h_r: {ent_out_vpr(r) == True{} : Bool}) -> {vpr_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), old) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      h_old
    case R.UpdatedEnt{es}:
      h_r

def sp_vpr(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {vpr_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), R.Entities.valid_prod(es)) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      vpr

def ss_vpr(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {vpr_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), R.Entities.valid_prod(es)) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      vpr

def sst_vpr(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {vpr_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), R.Entities.valid_prod(es)) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      vpr

def col_vpr(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {vpr_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), R.Entities.valid_prod(es)) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      vpr
    case R.Paid{amt, rdeps1}:
      vpr

def step_vpr(+s: R.State, +a: R.Action, vpr: {R.Entities.valid_prod(Laws.entities_of(s)) == True{} : Bool}) -> {vpr_of_out(R.step(s, a), R.Entities.valid_prod(Laws.entities_of(s))) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_vpr(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar, vpr)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_vpr(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, vpr)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      with_true_dup({vpr_of_out(R.Step.update_pillar(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Entities.valid_prod(es)) == True{} : Bool}, R.Entities.valid_prod(es), vpr, v1 => v2 => upd_vpr(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, R.Entities.valid_prod(es), v1, update_pillar_vpr(es, id, caller, gb, gd, v2)))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      with_true_dup({vpr_of_out(R.Step.ent(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Entities.valid_prod(es)) == True{} : Bool}, R.Entities.valid_prod(es), vpr, v1 => v2 => ent_vpr(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, R.Entities.valid_prod(es), v1, revoke_vpr(es, id, caller, ce, v2)))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      vpr
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      sp_vpr(R.Settle.pillar_loop(R.Settle.count(sdp, mep, pe, ce), pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep, vpr)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      ss_vpr(R.Settle.pool_loop(R.Sentinel{}, R.Settle.count(sdp, mep, se, ce), se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep, vpr)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      sst_vpr(R.Settle.pool_loop(R.Stake{}, R.Settle.count(sdp, mep, ste, ce), ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep, vpr)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_vpr(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, vpr)

def apply_vpr(+s: R.State, +a: R.Action, vpr: {R.Entities.valid_prod(Laws.entities_of(s)) == True{} : Bool}) -> {R.Entities.valid_prod(Laws.entities_of(R.apply(s, a))) == True{} : Bool}:
  Equal.trans(Bool, R.Entities.valid_prod(Laws.entities_of(R.apply(s, a))), vpr_of_out(R.step(s, a), R.Entities.valid_prod(Laws.entities_of(s))), True{}, keep_vpr(s, R.step(s, a)), step_vpr(s, a, vpr))

def Laws.valid_prod_preserved(as, s, vpr):
  match as:
    case Nil{}:
      vpr
    case Con{a, t}:
      Laws.valid_prod_preserved(t, R.apply(s, a), apply_vpr(s, a, vpr))

# terms_valid_pcts_preserved (M3.2)

def terms_upsert_go_valid(+hit: Bool, +h: R.TermsEntry, +ne: R.TermsEntry, +t: +List<R.TermsEntry>, +rest: +List<R.TermsEntry>, vh: {R.Terms.valid_entry(h) == True{} : Bool}, vne: {R.Terms.valid_entry(ne) == True{} : Bool}, vt: {R.Terms.valid_pcts(t) == True{} : Bool}, vr: {R.Terms.valid_pcts(rest) == True{} : Bool}) -> {R.Terms.valid_pcts(R.Terms.upsert.go(hit, h, ne, t, rest)) == True{} : Bool}:
  match hit:
    case True{}:
      %Equal.sym(Bool, R.Terms.valid_entry(ne), True{}, vne) : {Bool.and(_, R.Terms.valid_pcts(t)) == True{} : Bool}
      vt
    case False{}:
      %Equal.sym(Bool, R.Terms.valid_entry(h), True{}, vh) : {Bool.and(_, R.Terms.valid_pcts(rest)) == True{} : Bool}
      vr

def terms_upsert_valid(+ts: +List<R.TermsEntry>, +want: Nat, +eff: Nat, +gb: Nat, +gd: Nat, vt: {R.Terms.valid_pcts(ts) == True{} : Bool}, vn: {Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)) == True{} : Bool}) -> {R.Terms.valid_pcts(R.Terms.upsert(ts, want, eff, gb, gd)) == True{} : Bool}:
  match ts:
    case Nil{}:
      %Equal.sym(Bool, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), True{}, vn) : {Bool.and(_, True{}) == True{} : Bool}
      {==}
    case Con{R.TermsEntry{p, e, g1, g2}, t}:
      +h = {R.TermsEntry{p, e, g1, g2} : R.TermsEntry}
      +ne = {R.TermsEntry{want, eff, gb, gd} : R.TermsEntry}
      with_and({R.Terms.valid_pcts(R.Terms.upsert(Con{h, t}, want, eff, gb, gd)) == True{} : Bool}, R.Terms.valid_entry(h), R.Terms.valid_pcts(t), vt, vh => vt0 => with_true_dup({R.Terms.valid_pcts(R.Terms.upsert(Con{h, t}, want, eff, gb, gd)) == True{} : Bool}, R.Terms.valid_pcts(t), vt0, vt1 => vt2 => with_true_dup({R.Terms.valid_pcts(R.Terms.upsert(Con{h, t}, want, eff, gb, gd)) == True{} : Bool}, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), vn, vn1 => vn2 => terms_upsert_go_valid(Bool.and(Nat.is_eq(p, want), Nat.is_eq(e, eff)), h, ne, t, R.Terms.upsert(t, want, eff, gb, gd), vh, vn1, vt1, terms_upsert_valid(t, want, eff, gb, gd, vt2, vn2)))))

def terms_ensure_valid(+has: Bool, +ts: +List<R.TermsEntry>, +id: Nat, +ogb: Nat, +ogd: Nat, vt: {R.Terms.valid_pcts(ts) == True{} : Bool}, vo: {Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)) == True{} : Bool}) -> {R.Terms.valid_pcts(R.Terms.ensure_baseline(has, ts, id, ogb, ogd)) == True{} : Bool}:
  match has:
    case True{}:
      vt
    case False{}:
      %Equal.sym(Bool, Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), True{}, vo) : {Bool.and(_, R.Terms.valid_pcts(ts)) == True{} : Bool}
      vt

def terms_schedule_go_valid(+do_s: Bool, +ts: +List<R.TermsEntry>, +id: Nat, +ce: Nat, +ogb: Nat, +ogd: Nat, +ngb: Nat, +ngd: Nat, vt: {R.Terms.valid_pcts(ts) == True{} : Bool}, vo: {Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)) == True{} : Bool}, vn: {Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)) == True{} : Bool}) -> {R.Terms.valid_pcts(R.Terms.schedule.go(do_s, ts, id, ce, ogb, ogd, ngb, ngd)) == True{} : Bool}:
  match do_s:
    case False{}:
      vt
    case True{}:
      terms_upsert_valid(R.Terms.ensure_baseline(R.Terms.has_pillar(ts, id), ts, id, ogb, ogd), id, 1n+ce, ngb, ngd, terms_ensure_valid(R.Terms.has_pillar(ts, id), ts, id, ogb, ogd, vt, vo), vn)

def terms_schedule_valid(+st: Bool, +ts: +List<R.TermsEntry>, +id: Nat, +ce: Nat, +ogb: Nat, +ogd: Nat, +ngb: Nat, +ngd: Nat, vt: {R.Terms.valid_pcts(ts) == True{} : Bool}, vo: {Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)) == True{} : Bool}, vn: {Bool.and(Nat.is_le(ngb, 100n), Nat.is_le(ngd, 100n)) == True{} : Bool}) -> {R.Terms.valid_pcts(R.Terms.schedule(st, ts, id, ce, ogb, ogd, ngb, ngd)) == True{} : Bool}:
  terms_schedule_go_valid(Bool.and(st, Bool.not(Bool.and(Nat.is_eq(ngb, ogb), Nat.is_eq(ngd, ogd)))), ts, id, ce, ogb, ogd, ngb, ngd, vt, vo, vn)

def vt_of_out(o: R.Out, old: Bool) -> Bool:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.Terms.valid_pcts(Laws.terms_of(state))

def keep_vt(+s: R.State, +o: R.Out) -> {R.Terms.valid_pcts(Laws.terms_of(R.keep(s, o))) == vt_of_out(o, R.Terms.valid_pcts(Laws.terms_of(s))) : Bool}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def del_vt(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {vt_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match ok:
    case False{}:
      vt
    case True{}:
      vt

def undel_vt(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {vt_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      vt
    case R.Undone{p, ds}:
      vt

def upd_vt(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}, h_r: {upd_out_valid(r, gb, gd) == True{} : Bool}) -> {vt_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      vt
    case R.PillarUpd{ogb, ogd, es}:
      with_and({R.Terms.valid_pcts(R.Terms.schedule(st, terms, id, ce, ogb, ogd, gb, gd)) == True{} : Bool}, Bool.and(Nat.is_le(ogb, 100n), Nat.is_le(ogd, 100n)), Bool.and(Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(es)), h_r, ho => hrest => with_and({R.Terms.valid_pcts(R.Terms.schedule(st, terms, id, ce, ogb, ogd, gb, gd)) == True{} : Bool}, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Entities.valid_pcts(es), hrest, hn => hes => terms_schedule_valid(st, terms, id, ce, ogb, ogd, gb, gd, vt, ho, hn)))

def ent_vt(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {vt_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      vt
    case R.UpdatedEnt{es}:
      vt

def sp_vt(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {vt_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      vt

def ss_vt(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {vt_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      vt

def sst_vt(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {vt_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      vt

def col_vt(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {vt_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), R.Terms.valid_pcts(terms)) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      vt
    case R.Paid{amt, rdeps1}:
      vt

def step_vt(+s: R.State, +a: R.Action, vp: {R.Entities.valid_pcts(Laws.entities_of(s)) == True{} : Bool}, vt: {R.Terms.valid_pcts(Laws.terms_of(s)) == True{} : Bool}) -> {vt_of_out(R.step(s, a), R.Terms.valid_pcts(Laws.terms_of(s))) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_vt(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar, vt)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_vt(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, vt)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      upd_vt(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, vt, update_pillar_valid(es, id, caller, gb, gd, vp))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      ent_vt(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, vt)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      vt
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      sp_vt(R.Settle.pillar_loop(R.Settle.count(sdp, mep, pe, ce), pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep, vt)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      ss_vt(R.Settle.pool_loop(R.Sentinel{}, R.Settle.count(sdp, mep, se, ce), se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep, vt)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      sst_vt(R.Settle.pool_loop(R.Stake{}, R.Settle.count(sdp, mep, ste, ce), ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep, vt)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_vt(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, vt)

def apply_vt(+s: R.State, +a: R.Action, vp: {R.Entities.valid_pcts(Laws.entities_of(s)) == True{} : Bool}, vt: {R.Terms.valid_pcts(Laws.terms_of(s)) == True{} : Bool}) -> {R.Terms.valid_pcts(Laws.terms_of(R.apply(s, a))) == True{} : Bool}:
  Equal.trans(Bool, R.Terms.valid_pcts(Laws.terms_of(R.apply(s, a))), vt_of_out(R.step(s, a), R.Terms.valid_pcts(Laws.terms_of(s))), True{}, keep_vt(s, R.step(s, a)), step_vt(s, a, vp, vt))

def Laws.terms_valid_pcts_preserved(as, s, vp, vt):
  match as:
    case Nil{}:
      vt
    case Con{a, t}:
      with_true_dup({R.Terms.valid_pcts(Laws.terms_of(R.run(t, R.apply(s, a)))) == True{} : Bool}, R.Entities.valid_pcts(Laws.entities_of(s)), vp, vp1 => vp2 => Laws.terms_valid_pcts_preserved(t, R.apply(s, a), apply_vp(s, a, vp1), apply_vt(s, a, vp2, vt)))

# Laws 9, 10, 11, 12: Revocation, ineligibility, expected==0, wired Sentinel >90%
# -------------------------------------------------------------------------------

def Laws.post_revocation_pillar_block_zero(id, role, owner, re, eligible, weight, expected, asecs, edur, gb, gd, ep, budget, total_w, after):
  +le_f = A.gt_to_le_false(ep, re, after)
  %Equal.sym(Bool, Nat.is_le(ep, re), False{}, le_f) : {R.Share.prop(budget, Bool.pick(Nat, Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(Bool.and(_, eligible), Nat.is_gt(expected, 0n))), weight, 0n), total_w) == 0n : Nat}
  %Equal.sym(Bool, Bool.and(R.Role.is_eq(role, R.Pillar{}), False{}), False{}, A.and_false_r(R.Role.is_eq(role, R.Pillar{}))) : {R.Share.prop(budget, Bool.pick(Nat, _, weight, 0n), total_w) == 0n : Nat}
  share_prop_zero(budget, total_w)

def Laws.post_revocation_pillar_del_zero(id, role, owner, re, eligible, weight, expected, asecs, edur, gb, gd, ds, znn, ep, budget, total_w, after):
  +le_f = A.gt_to_le_false(ep, re, after)
  %Equal.sym(Bool, Nat.is_le(ep, re), False{}, le_f) : {R.Share.prop_scaled(budget, weight, expected, Bool.pick(Nat, Bool.and(R.Role.is_eq(role, R.Pillar{}), Bool.and(_, eligible)), R.Dels.pillar_weight(id, ds, znn), 0n), total_w) == 0n : Nat}
  %Equal.sym(Bool, Bool.and(R.Role.is_eq(role, R.Pillar{}), False{}), False{}, A.and_false_r(R.Role.is_eq(role, R.Pillar{}))) : {R.Share.prop_scaled(budget, weight, expected, Bool.pick(Nat, _, R.Dels.pillar_weight(id, ds, znn), 0n), total_w) == 0n : Nat}
  share_prop_scaled_zero_w(budget, weight, expected, total_w)

def Laws.post_revocation_pool_zero(k, id, role, owner, re, eligible, weight, expected, asecs, edur, gb, gd, ep, budget, total_w, after):
  +le_f = A.gt_to_le_false(ep, re, after)
  %Equal.sym(Bool, Nat.is_le(ep, re), False{}, le_f) : {R.Share.prop(budget, Bool.pick(Nat, Bool.and(R.Role.is_eq(k, role), Bool.and(Bool.and(_, eligible), R.Entity.role_eligible(k, asecs, edur))), weight, 0n), total_w) == 0n : Nat}
  %Equal.sym(Bool, Bool.and(R.Role.is_eq(k, role), False{}), False{}, A.and_false_r(R.Role.is_eq(k, role))) : {R.Share.prop(budget, Bool.pick(Nat, _, weight, 0n), total_w) == 0n : Nat}
  share_prop_zero(budget, total_w)

def Laws.pre_revoked_pool_zero(k, id, role, owner, eligible, weight, expected, asecs, edur, gb, gd, ep, budget, total_w):
  %Equal.sym(Bool, Bool.and(R.Role.is_eq(k, role), False{}), False{}, A.and_false_r(R.Role.is_eq(k, role))) : {R.Share.prop(budget, Bool.pick(Nat, _, weight, 0n), total_w) == 0n : Nat}
  share_prop_zero(budget, total_w)

def Laws.ineligible_pool_zero(k, id, role, owner, active, rev_ep, weight, expected, asecs, edur, gb, gd, ep, budget, total_w):
  %Equal.sym(Bool, Bool.and(R.Entity.active_in_epoch(active, rev_ep, ep), False{}), False{}, A.and_false_r(R.Entity.active_in_epoch(active, rev_ep, ep))) : {R.Share.prop(budget, Bool.pick(Nat, Bool.and(R.Role.is_eq(k, role), Bool.and(_, R.Entity.role_eligible(k, asecs, edur))), weight, 0n), total_w) == 0n : Nat}
  %Equal.sym(Bool, Bool.and(R.Role.is_eq(k, role), False{}), False{}, A.and_false_r(R.Role.is_eq(k, role))) : {R.Share.prop(budget, Bool.pick(Nat, _, weight, 0n), total_w) == 0n : Nat}
  share_prop_zero(budget, total_w)

def Laws.zero_expected_pillar_block_zero(id, role, owner, active, rev_ep, eligible, weight, asecs, edur, gb, gd, ep, budget, total_w):
  +e = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, 0n, asecs, edur, gb, gd} : R.Entity}
  %Equal.sym(Bool, Bool.and(R.Entity.is_eligible(e, ep), False{}), False{}, A.and_false_r(R.Entity.is_eligible(e, ep))) : {R.Share.prop(budget, Bool.pick(Nat, Bool.and(R.Role.is_eq(role, R.Pillar{}), _), weight, 0n), total_w) == 0n : Nat}
  %Equal.sym(Bool, Bool.and(R.Role.is_eq(role, R.Pillar{}), False{}), False{}, A.and_false_r(R.Role.is_eq(role, R.Pillar{}))) : {R.Share.prop(budget, Bool.pick(Nat, _, weight, 0n), total_w) == 0n : Nat}
  share_prop_zero(budget, total_w)

def Laws.zero_expected_pillar_del_zero(id, role, owner, active, rev_ep, eligible, weight, asecs, edur, gb, gd, ds, znn, ep, budget, total_w):
  {==}

def Laws.sentinel_exact_90_pct_ineligible(k):
  +lhs_eq = mul_swap_outer(10n, k, 90n)
  +rhs_eq = mul_swap_outer(9n, k, 100n)
  +both_eq = Equal.trans(Nat, Nat.mul(Nat.mul(10n, k), 90n), Nat.mul(Nat.mul(10n, 90n), k), Nat.mul(Nat.mul(9n, k), 100n), lhs_eq, Equal.sym(Nat, Nat.mul(Nat.mul(9n, k), 100n), Nat.mul(Nat.mul(9n, 100n), k), rhs_eq))
  %Equal.sym(Nat, Nat.mul(Nat.mul(10n, k), 90n), Nat.mul(Nat.mul(9n, k), 100n), both_eq) : {Nat.is_lt(_, Nat.mul(Nat.mul(9n, k), 100n)) == False{} : Bool}
  lt_irrefl(Nat.mul(Nat.mul(9n, k), 100n))

def Laws.sentinel_exact_90_pct_pool_zero(id, role, owner, active, rev_ep, eligible, weight, expected, k, gb, gd, ep, budget, total_w):
  +e = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, Nat.mul(9n, k), Nat.mul(10n, k), gb, gd} : R.Entity}
  %Equal.sym(Bool, R.Sentinel.uptime_ok(Nat.mul(9n, k), Nat.mul(10n, k)), False{}, Laws.sentinel_exact_90_pct_ineligible(k)) : {R.Share.prop(budget, Bool.pick(Nat, Bool.and(R.Role.is_eq(R.Sentinel{}, role), Bool.and(R.Entity.is_eligible(e, ep), _)), weight, 0n), total_w) == 0n : Nat}
  %Equal.sym(Bool, Bool.and(R.Entity.is_eligible(e, ep), False{}), False{}, A.and_false_r(R.Entity.is_eligible(e, ep))) : {R.Share.prop(budget, Bool.pick(Nat, Bool.and(R.Role.is_eq(R.Sentinel{}, role), _), weight, 0n), total_w) == 0n : Nat}
  %Equal.sym(Bool, Bool.and(R.Role.is_eq(R.Sentinel{}, role), False{}), False{}, A.and_false_r(R.Role.is_eq(R.Sentinel{}, role))) : {R.Share.prop(budget, Bool.pick(Nat, _, weight, 0n), total_w) == 0n : Nat}
  share_prop_zero(budget, total_w)

def Laws.sentinel_uptime_wired_in_settle():
  {==}

# Law 13: pillar_split_exact & Terms.resolve validity
# ---------------------------------------------------

def backer_share_le_total(+block_r: Nat, +del_r: Nat, +gb: Nat, +gd: Nat, ok_gb: {Nat.is_le(gb, 100n) == True{} : Bool}, ok_gd: {Nat.is_le(gd, 100n) == True{} : Bool}) -> {Nat.is_le(R.Pillar.backer_share(block_r, del_r, gb, gd), Nat.add(block_r, del_r)) == True{} : Bool}:
  +num = Nat.add(Nat.mul(gb, block_r), Nat.mul(gd, del_r))
  +h1 = A.mul_div_le(num, 100n)
  +h2 = A.le_add_mono(Nat.mul(gb, block_r), Nat.mul(100n, block_r), Nat.mul(gd, del_r), Nat.mul(100n, del_r), A.le_mul_mono_r(gb, 100n, block_r, ok_gb), A.le_mul_mono_r(gd, 100n, del_r, ok_gd))
  +rhs_eq = Equal.trans(Nat, Nat.add(Nat.mul(100n, block_r), Nat.mul(100n, del_r)), Nat.mul(100n, Nat.add(block_r, del_r)), Nat.mul(Nat.add(block_r, del_r), 100n), Equal.sym(Nat, Nat.mul(100n, Nat.add(block_r, del_r)), Nat.add(Nat.mul(100n, block_r), Nat.mul(100n, del_r)), A.mul_add_distr_l(100n, block_r, del_r)), A.mul_comm(100n, Nat.add(block_r, del_r)))
  +h3 = Equal.trans(Bool, Nat.is_le(num, Nat.mul(Nat.add(block_r, del_r), 100n)), Nat.is_le(num, Nat.add(Nat.mul(100n, block_r), Nat.mul(100n, del_r))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(num, x), Nat.mul(Nat.add(block_r, del_r), 100n), Nat.add(Nat.mul(100n, block_r), Nat.mul(100n, del_r)), Equal.sym(Nat, Nat.add(Nat.mul(100n, block_r), Nat.mul(100n, del_r)), Nat.mul(Nat.add(block_r, del_r), 100n), rhs_eq)), h2)
  A.le_mul_cancel_r(R.Pillar.backer_share(block_r, del_r, gb, gd), Nat.add(block_r, del_r), 99n, A.le_trans(Nat.mul(R.Pillar.backer_share(block_r, del_r, gb, gd), 100n), num, Nat.mul(Nat.add(block_r, del_r), 100n), h1, h3))

def Laws.pillar_split_exact(block_r, del_r, gb, gd, ok_gb, ok_gd):
  LP.sub_add(Nat.add(block_r, del_r), R.Pillar.backer_share(block_r, del_r, gb, gd), backer_share_le_total(block_r, del_r, gb, gd, ok_gb, ok_gd))

def split_valid(+sp: R.SplitPct) -> Bool:
  match sp:
    case R.SplitPct{gb, gd}:
      Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n))

def best_valid(+b: R.TermsBest) -> Bool:
  match b:
    case R.NoBest{}:
      True{}
    case R.Best{eff, sp}:
      split_valid(sp)

def pick_best_valid(+take: Bool, +cand: R.TermsBest, +cur: R.TermsBest, vc: {best_valid(cand) == True{} : Bool}, vu: {best_valid(cur) == True{} : Bool}) -> {best_valid(R.Terms.pick_best(take, cand, cur)) == True{} : Bool}:
  match take:
    case True{}:
      vc
    case False{}:
      vu

def terms_scan_valid(+ts: +List<R.TermsEntry>, +want: Nat, +ep: Nat, +acc: R.TermsBest, vt: {R.Terms.valid_pcts(ts) == True{} : Bool}, va: {best_valid(acc) == True{} : Bool}) -> {best_valid(R.Terms.scan(ts, want, ep, acc)) == True{} : Bool}:
  match ts:
    case Nil{}:
      va
    case Con{R.TermsEntry{p, eff, gb, gd}, t}:
      with_and({best_valid(R.Terms.scan(Con{R.TermsEntry{p, eff, gb, gd}, t}, want, ep, acc)) == True{} : Bool}, Bool.and(Nat.is_le(gb, 100n), Nat.is_le(gd, 100n)), R.Terms.valid_pcts(t), vt, ve => vt0 => terms_scan_valid(t, want, ep, R.Terms.pick_best(Bool.and(Bool.and(Nat.is_eq(p, want), Nat.is_le(eff, ep)), R.Terms.better(eff, acc)), R.Best{eff, R.SplitPct{gb, gd}}, acc), vt0, pick_best_valid(Bool.and(Bool.and(Nat.is_eq(p, want), Nat.is_le(eff, ep)), R.Terms.better(eff, acc)), R.Best{eff, R.SplitPct{gb, gd}}, acc, ve, va)))

def terms_unwrap_valid(+b: R.TermsBest, +lgb: Nat, +lgd: Nat, vb: {best_valid(b) == True{} : Bool}, vl: {Bool.and(Nat.is_le(lgb, 100n), Nat.is_le(lgd, 100n)) == True{} : Bool}) -> {split_valid(R.Terms.unwrap(b, lgb, lgd)) == True{} : Bool}:
  match b:
    case R.NoBest{}:
      vl
    case R.Best{eff, sp}:
      vb

def terms_resolve_valid(+st: Bool, +ts: +List<R.TermsEntry>, +want: Nat, +ep: Nat, +lgb: Nat, +lgd: Nat, vt: {R.Terms.valid_pcts(ts) == True{} : Bool}, vl: {Bool.and(Nat.is_le(lgb, 100n), Nat.is_le(lgd, 100n)) == True{} : Bool}) -> {split_valid(R.Terms.resolve(st, ts, want, ep, lgb, lgd)) == True{} : Bool}:
  match st:
    case False{}:
      vl
    case True{}:
      terms_unwrap_valid(R.Terms.scan(ts, want, ep, R.NoBest{}), lgb, lgd, terms_scan_valid(ts, want, ep, R.NoBest{}, vt, {==}), vl)

# Laws 14, 15, 16: Pillar, Sentinel, and Stake epoch budget caps
# --------------------------------------------------------------

def sum_backers_shares(+pillar: Nat, +to_b: Nat, +dp: Nat, +ds: +List<R.Delegation>, +znn: +List<Nat>) -> Nat:
  match ds:
    case Nil{}:
      0n
    case Con{R.Delegation{backer, p}, t}:
      Nat.add(Bool.pick(Nat, Nat.is_eq(p, pillar), Nat.div(Nat.mul(to_b, L.Bal.get(backer, znn)), 1n+dp), 0n), sum_backers_shares(pillar, to_b, dp, t, znn))

def backers_sum_exact(+pillar: Nat, +to_b: Nat, +dp: Nat, +ds: +List<R.Delegation>, +znn: +List<Nat>, +deps: +List<Nat>) -> {L.Bal.sum(R.Rewards.credit_backers(pillar, to_b, 1n+dp, ds, znn, deps)) == Nat.add(sum_backers_shares(pillar, to_b, dp, ds, znn), L.Bal.sum(deps)) : Nat}:
  match ds:
    case Nil{}:
      {==}
    case Con{R.Delegation{backer, p}, t}:
      +share = Bool.pick(Nat, Nat.is_eq(p, pillar), Nat.div(Nat.mul(to_b, L.Bal.get(backer, znn)), 1n+dp), 0n)
      +rest = R.Rewards.credit_backers(pillar, to_b, 1n+dp, t, znn, deps)
      +h1 = credit_sum_exact(backer, share, rest)
      +h2 = Equal.cong(Nat, Nat, x => Nat.add(share, x), L.Bal.sum(rest), Nat.add(sum_backers_shares(pillar, to_b, dp, t, znn), L.Bal.sum(deps)), backers_sum_exact(pillar, to_b, dp, t, znn, deps))
      +h3 = Equal.sym(Nat, Nat.add(Nat.add(share, sum_backers_shares(pillar, to_b, dp, t, znn)), L.Bal.sum(deps)), Nat.add(share, Nat.add(sum_backers_shares(pillar, to_b, dp, t, znn), L.Bal.sum(deps))), N.add_assoc(share, sum_backers_shares(pillar, to_b, dp, t, znn), L.Bal.sum(deps)))
      Equal.trans(Nat, L.Bal.sum(R.Rewards.credit(backer, share, rest)), Nat.add(share, L.Bal.sum(rest)), Nat.add(Nat.add(share, sum_backers_shares(pillar, to_b, dp, t, znn)), L.Bal.sum(deps)), h1, Equal.trans(Nat, Nat.add(share, L.Bal.sum(rest)), Nat.add(share, Nat.add(sum_backers_shares(pillar, to_b, dp, t, znn), L.Bal.sum(deps))), Nat.add(Nat.add(share, sum_backers_shares(pillar, to_b, dp, t, znn)), L.Bal.sum(deps)), h2, h3))

def mul_backers_pick(+hit: Bool, +to_b: Nat, +amt: Nat, +dp: Nat, +tl: Nat, +tw: Nat, ih: {Nat.is_le(Nat.mul(tl, 1n+dp), Nat.mul(to_b, tw)) == True{} : Bool}) -> {Nat.is_le(Nat.mul(Nat.add(Bool.pick(Nat, hit, Nat.div(Nat.mul(to_b, amt), 1n+dp), 0n), tl), 1n+dp), Nat.mul(to_b, Bool.pick(Nat, hit, Nat.add(amt, tw), tw))) == True{} : Bool}:
  match hit:
    case False{}:
      ih
    case True{}:
      +hd = Nat.div(Nat.mul(to_b, amt), 1n+dp)
      %Equal.sym(Nat, Nat.mul(Nat.add(hd, tl), 1n+dp), Nat.add(Nat.mul(hd, 1n+dp), Nat.mul(tl, 1n+dp)), A.mul_add_distr_r(hd, tl, 1n+dp)) : {Nat.is_le(_, Nat.mul(to_b, Nat.add(amt, tw))) == True{} : Bool}
      %Equal.sym(Nat, Nat.mul(to_b, Nat.add(amt, tw)), Nat.add(Nat.mul(to_b, amt), Nat.mul(to_b, tw)), A.mul_add_distr_l(to_b, amt, tw)) : {Nat.is_le(Nat.add(Nat.mul(hd, 1n+dp), Nat.mul(tl, 1n+dp)), _) == True{} : Bool}
      A.le_add_mono(Nat.mul(hd, 1n+dp), Nat.mul(to_b, amt), Nat.mul(tl, 1n+dp), Nat.mul(to_b, tw), A.mul_div_le(Nat.mul(to_b, amt), 1n+dp), ih)

def mul_sum_backers_le(+pillar: Nat, +to_b: Nat, +dp: Nat, +ds: +List<R.Delegation>, +znn: +List<Nat>) -> {Nat.is_le(Nat.mul(sum_backers_shares(pillar, to_b, dp, ds, znn), 1n+dp), Nat.mul(to_b, R.Dels.pillar_weight(pillar, ds, znn))) == True{} : Bool}:
  match ds:
    case Nil{}:
      %Equal.sym(Nat, Nat.mul(to_b, 0n), 0n, A.mul_zero_r(to_b)) : {Nat.is_le(0n, _) == True{} : Bool}
      {==}
    case Con{R.Delegation{backer, p}, t}:
      mul_backers_pick(Nat.is_eq(p, pillar), to_b, L.Bal.get(backer, znn), dp, sum_backers_shares(pillar, to_b, dp, t, znn), R.Dels.pillar_weight(pillar, t, znn), mul_sum_backers_le(pillar, to_b, dp, t, znn))

def sum_backers_le(+pillar: Nat, +to_b: Nat, +dp: Nat, +ds: +List<R.Delegation>, +znn: +List<Nat>, eq_del: {R.Dels.pillar_weight(pillar, ds, znn) == 1n+dp : Nat}) -> {Nat.is_le(sum_backers_shares(pillar, to_b, dp, ds, znn), to_b) == True{} : Bool}:
  +h = mul_sum_backers_le(pillar, to_b, dp, ds, znn)
  +h1 = Equal.trans(Bool, Nat.is_le(Nat.mul(sum_backers_shares(pillar, to_b, dp, ds, znn), 1n+dp), Nat.mul(to_b, 1n+dp)), Nat.is_le(Nat.mul(sum_backers_shares(pillar, to_b, dp, ds, znn), 1n+dp), Nat.mul(to_b, R.Dels.pillar_weight(pillar, ds, znn))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.mul(sum_backers_shares(pillar, to_b, dp, ds, znn), 1n+dp), Nat.mul(to_b, x)), 1n+dp, R.Dels.pillar_weight(pillar, ds, znn), Equal.sym(Nat, R.Dels.pillar_weight(pillar, ds, znn), 1n+dp, eq_del)), h)
  A.le_mul_cancel_r(sum_backers_shares(pillar, to_b, dp, ds, znn), to_b, dp, h1)

def credit_pillar_go_le(+td: Nat, +id: Nat, +owner: Nat, +br: Nat, +dr: Nat, +sp: R.SplitPct, +ds: +List<R.Delegation>, +znn: +List<Nat>, +deps: +List<Nat>, eq_td: {R.Dels.pillar_weight(id, ds, znn) == td : Nat}, vsp: {split_valid(sp) == True{} : Bool}) -> {Nat.is_le(L.Bal.sum(R.Rewards.credit_pillar.go(td, id, owner, br, dr, sp, ds, znn, deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))) == True{} : Bool}:
  match td sp:
    case 0n R.SplitPct{gb, gd}:
      with_and({Nat.is_le(L.Bal.sum(R.Rewards.credit(owner, Nat.add(R.Pillar.owner_share(br, dr, gb, gd), R.Pillar.backer_share(br, dr, gb, gd)), deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))) == True{} : Bool}, Nat.is_le(gb, 100n), Nat.is_le(gd, 100n), vsp, ok_gb => ok_gd => Equal.trans(Bool, Nat.is_le(L.Bal.sum(R.Rewards.credit(owner, Nat.add(R.Pillar.owner_share(br, dr, gb, gd), R.Pillar.backer_share(br, dr, gb, gd)), deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))), Nat.is_le(Nat.add(Nat.add(br, dr), L.Bal.sum(deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(Nat.add(br, dr), L.Bal.sum(deps))), L.Bal.sum(R.Rewards.credit(owner, Nat.add(R.Pillar.owner_share(br, dr, gb, gd), R.Pillar.backer_share(br, dr, gb, gd)), deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps)), Equal.trans(Nat, L.Bal.sum(R.Rewards.credit(owner, Nat.add(R.Pillar.owner_share(br, dr, gb, gd), R.Pillar.backer_share(br, dr, gb, gd)), deps)), Nat.add(Nat.add(R.Pillar.owner_share(br, dr, gb, gd), R.Pillar.backer_share(br, dr, gb, gd)), L.Bal.sum(deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps)), credit_sum_exact(owner, Nat.add(R.Pillar.owner_share(br, dr, gb, gd), R.Pillar.backer_share(br, dr, gb, gd)), deps), Equal.cong(Nat, Nat, x => Nat.add(x, L.Bal.sum(deps)), Nat.add(R.Pillar.owner_share(br, dr, gb, gd), R.Pillar.backer_share(br, dr, gb, gd)), Nat.add(br, dr), Laws.pillar_split_exact(br, dr, gb, gd, ok_gb, ok_gd)))), A.le_refl(Nat.add(Nat.add(br, dr), L.Bal.sum(deps)))))
    case 1n+dp R.SplitPct{gb, gd}:
      +to_b = R.Pillar.backer_share(br, dr, gb, gd)
      +to_o = R.Pillar.owner_share(br, dr, gb, gd)
      +bk = R.Rewards.credit_backers(id, to_b, 1n+dp, ds, znn, deps)
      +sb = sum_backers_shares(id, to_b, dp, ds, znn)
      +c_eq = credit_sum_exact(owner, to_o, bk)
      +b_eq = backers_sum_exact(id, to_b, dp, ds, znn, deps)
      +tot_eq = Equal.trans(Nat, L.Bal.sum(R.Rewards.credit(owner, to_o, bk)), Nat.add(to_o, L.Bal.sum(bk)), Nat.add(Nat.add(to_o, sb), L.Bal.sum(deps)), c_eq, Equal.trans(Nat, Nat.add(to_o, L.Bal.sum(bk)), Nat.add(to_o, Nat.add(sb, L.Bal.sum(deps))), Nat.add(Nat.add(to_o, sb), L.Bal.sum(deps)), Equal.cong(Nat, Nat, x => Nat.add(to_o, x), L.Bal.sum(bk), Nat.add(sb, L.Bal.sum(deps)), b_eq), Equal.sym(Nat, Nat.add(Nat.add(to_o, sb), L.Bal.sum(deps)), Nat.add(to_o, Nat.add(sb, L.Bal.sum(deps))), N.add_assoc(to_o, sb, L.Bal.sum(deps)))))
      +le_b = sum_backers_le(id, to_b, dp, ds, znn, eq_td)
      +le_tot = A.le_add_mono(to_o, to_o, sb, to_b, A.le_refl(to_o), le_b)
      with_and({Nat.is_le(L.Bal.sum(R.Rewards.credit(owner, to_o, bk)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))) == True{} : Bool}, Nat.is_le(gb, 100n), Nat.is_le(gd, 100n), vsp, ok_gb => ok_gd => Equal.trans(Bool, Nat.is_le(L.Bal.sum(R.Rewards.credit(owner, to_o, bk)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))), Nat.is_le(Nat.add(Nat.add(to_o, sb), L.Bal.sum(deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(Nat.add(br, dr), L.Bal.sum(deps))), L.Bal.sum(R.Rewards.credit(owner, to_o, bk)), Nat.add(Nat.add(to_o, sb), L.Bal.sum(deps)), tot_eq), A.le_add_mono(Nat.add(to_o, sb), Nat.add(br, dr), L.Bal.sum(deps), L.Bal.sum(deps), Equal.trans(Bool, Nat.is_le(Nat.add(to_o, sb), Nat.add(br, dr)), Nat.is_le(Nat.add(to_o, sb), Nat.add(to_o, to_b)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(to_o, sb), x), Nat.add(br, dr), Nat.add(to_o, to_b), Equal.sym(Nat, Nat.add(to_o, to_b), Nat.add(br, dr), Laws.pillar_split_exact(br, dr, gb, gd, ok_gb, ok_gd))), le_tot), A.le_refl(L.Bal.sum(deps)))))

def credit_pillar_le(+id: Nat, +owner: Nat, +br: Nat, +dr: Nat, +sp: R.SplitPct, +ds: +List<R.Delegation>, +znn: +List<Nat>, +deps: +List<Nat>, vsp: {split_valid(sp) == True{} : Bool}) -> {Nat.is_le(L.Bal.sum(R.Rewards.credit_pillar(id, owner, br, dr, sp, ds, znn, deps)), Nat.add(Nat.add(br, dr), L.Bal.sum(deps))) == True{} : Bool}:
  credit_pillar_go_le(R.Dels.pillar_weight(id, ds, znn), id, owner, br, dr, sp, ds, znn, deps, {==}, vsp)

def sum_pb_rewards(+ep: Nat, +es: +List<R.Entity>, +bb: Nat, +tbw: Nat) -> Nat:
  match es:
    case Nil{}:
      0n
    case Con{e, t}:
      Nat.add(R.Entity.pillar_block_reward(e, ep, bb, tbw), sum_pb_rewards(ep, t, bb, tbw))

def sum_pd_rewards(+ep: Nat, +es: +List<R.Entity>, +ds: +List<R.Delegation>, +znn: +List<Nat>, +db: Nat, +tdw: Nat) -> Nat:
  match es:
    case Nil{}:
      0n
    case Con{e, t}:
      Nat.add(R.Entity.pillar_del_reward(e, ds, znn, ep, db, tdw), sum_pd_rewards(ep, t, ds, znn, db, tdw))

def sum_pool_rewards(+k: R.Role, +ep: Nat, +es: +List<R.Entity>, +budget: Nat, +tw: Nat) -> Nat:
  match es:
    case Nil{}:
      0n
    case Con{e, t}:
      Nat.add(R.Entity.pool_reward(k, e, ep, budget, tw), sum_pool_rewards(k, ep, t, budget, tw))

def sum_pb_zero(+ep: Nat, +es: +List<R.Entity>, +bb: Nat) -> {sum_pb_rewards(ep, es, bb, 0n) == 0n : Nat}:
  match es:
    case Nil{}:
      {==}
    case Con{e, t}:
      sum_pb_zero(ep, t, bb)

def entity_pd_zero_tw(+e: R.Entity, +ds: +List<R.Delegation>, +znn: +List<Nat>, +ep: Nat, +db: Nat) -> {R.Entity.pillar_del_reward(e, ds, znn, ep, db, 0n) == 0n : Nat}:
  match e:
    case R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}:
      share_prop_scaled_zero_tw(db, weight, expected, R.Entity.pillar_del_weight(R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, ds, znn, ep))

def sum_pd_zero(+ep: Nat, +es: +List<R.Entity>, +ds: +List<R.Delegation>, +znn: +List<Nat>, +db: Nat) -> {sum_pd_rewards(ep, es, ds, znn, db, 0n) == 0n : Nat}:
  match es:
    case Nil{}:
      {==}
    case Con{e, t}:
      %Equal.sym(Nat, R.Entity.pillar_del_reward(e, ds, znn, ep, db, 0n), 0n, entity_pd_zero_tw(e, ds, znn, ep, db)) : {Nat.add(_, sum_pd_rewards(ep, t, ds, znn, db, 0n)) == 0n : Nat}
      sum_pd_zero(ep, t, ds, znn, db)

def sum_pool_zero(+k: R.Role, +ep: Nat, +es: +List<R.Entity>, +budget: Nat) -> {sum_pool_rewards(k, ep, es, budget, 0n) == 0n : Nat}:
  match es:
    case Nil{}:
      {==}
    case Con{e, t}:
      sum_pool_zero(k, ep, t, budget)

def mul_sum_pb_le(+ep: Nat, +es: +List<R.Entity>, +bb: Nat, +wp: Nat) -> {Nat.is_le(Nat.mul(sum_pb_rewards(ep, es, bb, 1n+wp), 1n+wp), Nat.mul(bb, R.Entities.total_block_weight(es, ep))) == True{} : Bool}:
  match es:
    case Nil{}:
      %Equal.sym(Nat, Nat.mul(bb, 0n), 0n, A.mul_zero_r(bb)) : {Nat.is_le(0n, _) == True{} : Bool}
      {==}
    case Con{e, t}:
      +hd = R.Entity.pillar_block_reward(e, ep, bb, 1n+wp)
      +tl = sum_pb_rewards(ep, t, bb, 1n+wp)
      +hw = R.Entity.pillar_block_weight(e, ep)
      +tw = R.Entities.total_block_weight(t, ep)
      %Equal.sym(Nat, Nat.mul(Nat.add(hd, tl), 1n+wp), Nat.add(Nat.mul(hd, 1n+wp), Nat.mul(tl, 1n+wp)), A.mul_add_distr_r(hd, tl, 1n+wp)) : {Nat.is_le(_, Nat.mul(bb, Nat.add(hw, tw))) == True{} : Bool}
      %Equal.sym(Nat, Nat.mul(bb, Nat.add(hw, tw)), Nat.add(Nat.mul(bb, hw), Nat.mul(bb, tw)), A.mul_add_distr_l(bb, hw, tw)) : {Nat.is_le(Nat.add(Nat.mul(hd, 1n+wp), Nat.mul(tl, 1n+wp)), _) == True{} : Bool}
      A.le_add_mono(Nat.mul(hd, 1n+wp), Nat.mul(bb, hw), Nat.mul(tl, 1n+wp), Nat.mul(bb, tw), A.mul_div_le(Nat.mul(bb, hw), 1n+wp), mul_sum_pb_le(ep, t, bb, wp))

def sum_pb_le_go(+tw: Nat, +ep: Nat, +es: +List<R.Entity>, +bb: Nat, eq_tw: {R.Entities.total_block_weight(es, ep) == tw : Nat}) -> {Nat.is_le(sum_pb_rewards(ep, es, bb, tw), bb) == True{} : Bool}:
  match tw:
    case 0n:
      %Equal.sym(Nat, sum_pb_rewards(ep, es, bb, 0n), 0n, sum_pb_zero(ep, es, bb)) : {Nat.is_le(_, bb) == True{} : Bool}
      A.le_zero(bb)
    case 1n+wp:
      +h = mul_sum_pb_le(ep, es, bb, wp)
      +h1 = Equal.trans(Bool, Nat.is_le(Nat.mul(sum_pb_rewards(ep, es, bb, 1n+wp), 1n+wp), Nat.mul(bb, 1n+wp)), Nat.is_le(Nat.mul(sum_pb_rewards(ep, es, bb, 1n+wp), 1n+wp), Nat.mul(bb, R.Entities.total_block_weight(es, ep))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.mul(sum_pb_rewards(ep, es, bb, 1n+wp), 1n+wp), Nat.mul(bb, x)), 1n+wp, R.Entities.total_block_weight(es, ep), Equal.sym(Nat, R.Entities.total_block_weight(es, ep), 1n+wp, eq_tw)), h)
      A.le_mul_cancel_r(sum_pb_rewards(ep, es, bb, 1n+wp), bb, wp, h1)

def entity_pd_mul_le_branch(+is_p: Bool, +weight: Nat, +expected: Nat, +elig: Bool, +dw: Nat, +db: Nat, +wp: Nat, vpr_e: {Bool.pick(Bool, is_p, Nat.is_le(weight, expected), True{}) == True{} : Bool}) -> {Nat.is_le(Nat.mul(R.Share.prop_scaled(db, weight, expected, Bool.pick(Nat, Bool.and(is_p, elig), dw, 0n), 1n+wp), 1n+wp), Nat.mul(db, Bool.pick(Nat, Bool.and(is_p, elig), dw, 0n))) == True{} : Bool}:
  match is_p:
    case True{}:
      mul_prop_scaled_le(db, weight, expected, Bool.pick(Nat, elig, dw, 0n), wp, vpr_e)
    case False{}:
      %Equal.sym(Nat, R.Share.prop_scaled(db, weight, expected, 0n, 1n+wp), 0n, share_prop_scaled_zero_w(db, weight, expected, 1n+wp)) : {Nat.is_le(Nat.mul(_, 1n+wp), Nat.mul(db, 0n)) == True{} : Bool}
      A.le_zero(Nat.mul(db, 0n))

def entity_pd_mul_le(+e: R.Entity, +ds: +List<R.Delegation>, +znn: +List<Nat>, +ep: Nat, +db: Nat, +wp: Nat, vpr_e: {R.Entity.valid_prod(e) == True{} : Bool}) -> {Nat.is_le(Nat.mul(R.Entity.pillar_del_reward(e, ds, znn, ep, db, 1n+wp), 1n+wp), Nat.mul(db, R.Entity.pillar_del_weight(e, ds, znn, ep))) == True{} : Bool}:
  match e:
    case R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}:
      +ent = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      entity_pd_mul_le_branch(R.Role.is_eq(role, R.Pillar{}), weight, expected, R.Entity.is_eligible(ent, ep), R.Dels.pillar_weight(id, ds, znn), db, wp, vpr_e)

def mul_sum_pd_step(+e: R.Entity, +t: +List<R.Entity>, +ep: Nat, +ds: +List<R.Delegation>, +znn: +List<Nat>, +db: Nat, +wp: Nat, h_hd: {Nat.is_le(Nat.mul(R.Entity.pillar_del_reward(e, ds, znn, ep, db, 1n+wp), 1n+wp), Nat.mul(db, R.Entity.pillar_del_weight(e, ds, znn, ep))) == True{} : Bool}, ih: {Nat.is_le(Nat.mul(sum_pd_rewards(ep, t, ds, znn, db, 1n+wp), 1n+wp), Nat.mul(db, R.Entities.total_del_weight(t, ds, znn, ep))) == True{} : Bool}) -> {Nat.is_le(Nat.mul(sum_pd_rewards(ep, Con{e, t}, ds, znn, db, 1n+wp), 1n+wp), Nat.mul(db, R.Entities.total_del_weight(Con{e, t}, ds, znn, ep))) == True{} : Bool}:
  +hd = R.Entity.pillar_del_reward(e, ds, znn, ep, db, 1n+wp)
  +tl = sum_pd_rewards(ep, t, ds, znn, db, 1n+wp)
  +hw = R.Entity.pillar_del_weight(e, ds, znn, ep)
  +tw = R.Entities.total_del_weight(t, ds, znn, ep)
  %Equal.sym(Nat, Nat.mul(Nat.add(hd, tl), 1n+wp), Nat.add(Nat.mul(hd, 1n+wp), Nat.mul(tl, 1n+wp)), A.mul_add_distr_r(hd, tl, 1n+wp)) : {Nat.is_le(_, Nat.mul(db, Nat.add(hw, tw))) == True{} : Bool}
  %Equal.sym(Nat, Nat.mul(db, Nat.add(hw, tw)), Nat.add(Nat.mul(db, hw), Nat.mul(db, tw)), A.mul_add_distr_l(db, hw, tw)) : {Nat.is_le(Nat.add(Nat.mul(hd, 1n+wp), Nat.mul(tl, 1n+wp)), _) == True{} : Bool}
  A.le_add_mono(Nat.mul(hd, 1n+wp), Nat.mul(db, hw), Nat.mul(tl, 1n+wp), Nat.mul(db, tw), h_hd, ih)

def mul_sum_pd_le(+ep: Nat, +es: +List<R.Entity>, +ds: +List<R.Delegation>, +znn: +List<Nat>, +db: Nat, +wp: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}) -> {Nat.is_le(Nat.mul(sum_pd_rewards(ep, es, ds, znn, db, 1n+wp), 1n+wp), Nat.mul(db, R.Entities.total_del_weight(es, ds, znn, ep))) == True{} : Bool}:
  match es:
    case Nil{}:
      %Equal.sym(Nat, Nat.mul(db, 0n), 0n, A.mul_zero_r(db)) : {Nat.is_le(0n, _) == True{} : Bool}
      {==}
    case Con{e, t}:
      with_and({Nat.is_le(Nat.mul(sum_pd_rewards(ep, Con{e, t}, ds, znn, db, 1n+wp), 1n+wp), Nat.mul(db, R.Entities.total_del_weight(Con{e, t}, ds, znn, ep))) == True{} : Bool}, R.Entity.valid_prod(e), R.Entities.valid_prod(t), vpr, ve => vt => mul_sum_pd_step(e, t, ep, ds, znn, db, wp, entity_pd_mul_le(e, ds, znn, ep, db, wp, ve), mul_sum_pd_le(ep, t, ds, znn, db, wp, vt)))

def sum_pd_le_go(+tw: Nat, +ep: Nat, +es: +List<R.Entity>, +ds: +List<R.Delegation>, +znn: +List<Nat>, +db: Nat, vpr: {R.Entities.valid_prod(es) == True{} : Bool}, eq_tw: {R.Entities.total_del_weight(es, ds, znn, ep) == tw : Nat}) -> {Nat.is_le(sum_pd_rewards(ep, es, ds, znn, db, tw), db) == True{} : Bool}:
  match tw:
    case 0n:
      %Equal.sym(Nat, sum_pd_rewards(ep, es, ds, znn, db, 0n), 0n, sum_pd_zero(ep, es, ds, znn, db)) : {Nat.is_le(_, db) == True{} : Bool}
      A.le_zero(db)
    case 1n+wp:
      +h = mul_sum_pd_le(ep, es, ds, znn, db, wp, vpr)
      +h1 = Equal.trans(Bool, Nat.is_le(Nat.mul(sum_pd_rewards(ep, es, ds, znn, db, 1n+wp), 1n+wp), Nat.mul(db, 1n+wp)), Nat.is_le(Nat.mul(sum_pd_rewards(ep, es, ds, znn, db, 1n+wp), 1n+wp), Nat.mul(db, R.Entities.total_del_weight(es, ds, znn, ep))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.mul(sum_pd_rewards(ep, es, ds, znn, db, 1n+wp), 1n+wp), Nat.mul(db, x)), 1n+wp, R.Entities.total_del_weight(es, ds, znn, ep), Equal.sym(Nat, R.Entities.total_del_weight(es, ds, znn, ep), 1n+wp, eq_tw)), h)
      A.le_mul_cancel_r(sum_pd_rewards(ep, es, ds, znn, db, 1n+wp), db, wp, h1)

def mul_sum_pool_le(+k: R.Role, +ep: Nat, +es: +List<R.Entity>, +budget: Nat, +wp: Nat) -> {Nat.is_le(Nat.mul(sum_pool_rewards(k, ep, es, budget, 1n+wp), 1n+wp), Nat.mul(budget, R.Entities.total_pool_weight(k, es, ep))) == True{} : Bool}:
  match es:
    case Nil{}:
      %Equal.sym(Nat, Nat.mul(budget, 0n), 0n, A.mul_zero_r(budget)) : {Nat.is_le(0n, _) == True{} : Bool}
      {==}
    case Con{e, t}:
      +hd = R.Entity.pool_reward(k, e, ep, budget, 1n+wp)
      +tl = sum_pool_rewards(k, ep, t, budget, 1n+wp)
      +hw = R.Entity.pool_weight(k, e, ep)
      +tw = R.Entities.total_pool_weight(k, t, ep)
      %Equal.sym(Nat, Nat.mul(Nat.add(hd, tl), 1n+wp), Nat.add(Nat.mul(hd, 1n+wp), Nat.mul(tl, 1n+wp)), A.mul_add_distr_r(hd, tl, 1n+wp)) : {Nat.is_le(_, Nat.mul(budget, Nat.add(hw, tw))) == True{} : Bool}
      %Equal.sym(Nat, Nat.mul(budget, Nat.add(hw, tw)), Nat.add(Nat.mul(budget, hw), Nat.mul(budget, tw)), A.mul_add_distr_l(budget, hw, tw)) : {Nat.is_le(Nat.add(Nat.mul(hd, 1n+wp), Nat.mul(tl, 1n+wp)), _) == True{} : Bool}
      A.le_add_mono(Nat.mul(hd, 1n+wp), Nat.mul(budget, hw), Nat.mul(tl, 1n+wp), Nat.mul(budget, tw), A.mul_div_le(Nat.mul(budget, hw), 1n+wp), mul_sum_pool_le(k, ep, t, budget, wp))

def sum_pool_le_go(+tw: Nat, +k: R.Role, +ep: Nat, +es: +List<R.Entity>, +budget: Nat, eq_tw: {R.Entities.total_pool_weight(k, es, ep) == tw : Nat}) -> {Nat.is_le(sum_pool_rewards(k, ep, es, budget, tw), budget) == True{} : Bool}:
  match tw:
    case 0n:
      %Equal.sym(Nat, sum_pool_rewards(k, ep, es, budget, 0n), 0n, sum_pool_zero(k, ep, es, budget)) : {Nat.is_le(_, budget) == True{} : Bool}
      A.le_zero(budget)
    case 1n+wp:
      +h = mul_sum_pool_le(k, ep, es, budget, wp)
      +h1 = Equal.trans(Bool, Nat.is_le(Nat.mul(sum_pool_rewards(k, ep, es, budget, 1n+wp), 1n+wp), Nat.mul(budget, 1n+wp)), Nat.is_le(Nat.mul(sum_pool_rewards(k, ep, es, budget, 1n+wp), 1n+wp), Nat.mul(budget, R.Entities.total_pool_weight(k, es, ep))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.mul(sum_pool_rewards(k, ep, es, budget, 1n+wp), 1n+wp), Nat.mul(budget, x)), 1n+wp, R.Entities.total_pool_weight(k, es, ep), Equal.sym(Nat, R.Entities.total_pool_weight(k, es, ep), 1n+wp, eq_tw)), h)
      A.le_mul_cancel_r(sum_pool_rewards(k, ep, es, budget, 1n+wp), budget, wp, h1)

def add5_rearr(+a: Nat, +b: Nat, +c: Nat, +d: Nat, +e: Nat) -> {Nat.add(Nat.add(a, b), Nat.add(Nat.add(c, d), e)) == Nat.add(Nat.add(Nat.add(a, c), Nat.add(b, d)), e) : Nat}:
  +h1 = Equal.sym(Nat, Nat.add(Nat.add(Nat.add(a, b), Nat.add(c, d)), e), Nat.add(Nat.add(a, b), Nat.add(Nat.add(c, d), e)), N.add_assoc(Nat.add(a, b), Nat.add(c, d), e))
  +m1 = N.add_assoc(a, b, Nat.add(c, d))
  +m2 = Equal.cong(Nat, Nat, x => Nat.add(a, x), Nat.add(b, Nat.add(c, d)), Nat.add(c, Nat.add(b, d)), Equal.trans(Nat, Nat.add(b, Nat.add(c, d)), Nat.add(Nat.add(b, c), d), Nat.add(c, Nat.add(b, d)), Equal.sym(Nat, Nat.add(Nat.add(b, c), d), Nat.add(b, Nat.add(c, d)), N.add_assoc(b, c, d)), Equal.trans(Nat, Nat.add(Nat.add(b, c), d), Nat.add(Nat.add(c, b), d), Nat.add(c, Nat.add(b, d)), Equal.cong(Nat, Nat, x => Nat.add(x, d), Nat.add(b, c), Nat.add(c, b), N.add_comm(b, c)), N.add_assoc(c, b, d))))
  +m3 = Equal.sym(Nat, Nat.add(Nat.add(a, c), Nat.add(b, d)), Nat.add(a, Nat.add(c, Nat.add(b, d))), N.add_assoc(a, c, Nat.add(b, d)))
  +m = Equal.trans(Nat, Nat.add(Nat.add(a, b), Nat.add(c, d)), Nat.add(a, Nat.add(b, Nat.add(c, d))), Nat.add(Nat.add(a, c), Nat.add(b, d)), m1, Equal.trans(Nat, Nat.add(a, Nat.add(b, Nat.add(c, d))), Nat.add(a, Nat.add(c, Nat.add(b, d))), Nat.add(Nat.add(a, c), Nat.add(b, d)), m2, m3))
  Equal.trans(Nat, Nat.add(Nat.add(a, b), Nat.add(Nat.add(c, d), e)), Nat.add(Nat.add(Nat.add(a, b), Nat.add(c, d)), e), Nat.add(Nat.add(Nat.add(a, c), Nat.add(b, d)), e), h1, Equal.cong(Nat, Nat, x => Nat.add(x, e), Nat.add(Nat.add(a, b), Nat.add(c, d)), Nat.add(Nat.add(a, c), Nat.add(b, d)), m))

def settle_pillars_step(+ep: Nat, +id: Nat, +role: R.Role, +owner: Nat, +active: Bool, +rev_ep: Maybe<&2, Nat>, +eligible: Bool, +weight: Nat, +expected: Nat, +asecs: Nat, +edur: Nat, +gb: Nat, +gd: Nat, +t: +List<R.Entity>, +bb: Nat, +tbw: Nat, +db: Nat, +tdw: Nat, +ds: +List<R.Delegation>, +znn: +List<Nat>, +st: Bool, +terms: +List<R.TermsEntry>, +deps: +List<Nat>, vsp: {split_valid(R.Terms.resolve(st, terms, id, ep, gb, gd)) == True{} : Bool}, ih: {Nat.is_le(L.Bal.sum(R.Rewards.settle_pillars(ep, t, bb, tbw, db, tdw, ds, znn, st, terms, deps)), Nat.add(Nat.add(sum_pb_rewards(ep, t, bb, tbw), sum_pd_rewards(ep, t, ds, znn, db, tdw)), L.Bal.sum(deps))) == True{} : Bool}) -> {Nat.is_le(L.Bal.sum(R.Rewards.settle_pillars(ep, Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}, bb, tbw, db, tdw, ds, znn, st, terms, deps)), Nat.add(Nat.add(sum_pb_rewards(ep, Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}, bb, tbw), sum_pd_rewards(ep, Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}, ds, znn, db, tdw)), L.Bal.sum(deps))) == True{} : Bool}:
  +e = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
  +rest = R.Rewards.settle_pillars(ep, t, bb, tbw, db, tdw, ds, znn, st, terms, deps)
  +br = R.Entity.pillar_block_reward(e, ep, bb, tbw)
  +dr = R.Entity.pillar_del_reward(e, ds, znn, ep, db, tdw)
  +sp = R.Terms.resolve(st, terms, id, ep, gb, gd)
  +sbr = sum_pb_rewards(ep, t, bb, tbw)
  +sdr = sum_pd_rewards(ep, t, ds, znn, db, tdw)
  +h1 = credit_pillar_le(id, owner, br, dr, sp, ds, znn, rest, vsp)
  +h2 = A.le_add_mono(Nat.add(br, dr), Nat.add(br, dr), L.Bal.sum(rest), Nat.add(Nat.add(sbr, sdr), L.Bal.sum(deps)), A.le_refl(Nat.add(br, dr)), ih)
  +h3 = A.le_trans(L.Bal.sum(R.Rewards.credit_pillar(id, owner, br, dr, sp, ds, znn, rest)), Nat.add(Nat.add(br, dr), L.Bal.sum(rest)), Nat.add(Nat.add(br, dr), Nat.add(Nat.add(sbr, sdr), L.Bal.sum(deps))), h1, h2)
  Equal.trans(Bool, Nat.is_le(L.Bal.sum(R.Rewards.credit_pillar(id, owner, br, dr, sp, ds, znn, rest)), Nat.add(Nat.add(Nat.add(br, sbr), Nat.add(dr, sdr)), L.Bal.sum(deps))), Nat.is_le(L.Bal.sum(R.Rewards.credit_pillar(id, owner, br, dr, sp, ds, znn, rest)), Nat.add(Nat.add(br, dr), Nat.add(Nat.add(sbr, sdr), L.Bal.sum(deps)))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(L.Bal.sum(R.Rewards.credit_pillar(id, owner, br, dr, sp, ds, znn, rest)), x), Nat.add(Nat.add(Nat.add(br, sbr), Nat.add(dr, sdr)), L.Bal.sum(deps)), Nat.add(Nat.add(br, dr), Nat.add(Nat.add(sbr, sdr), L.Bal.sum(deps))), Equal.sym(Nat, Nat.add(Nat.add(br, dr), Nat.add(Nat.add(sbr, sdr), L.Bal.sum(deps))), Nat.add(Nat.add(Nat.add(br, sbr), Nat.add(dr, sdr)), L.Bal.sum(deps)), add5_rearr(br, dr, sbr, sdr, L.Bal.sum(deps)))), h3)

def settle_pillars_sum_le(+ep: Nat, +es: +List<R.Entity>, +bb: Nat, +tbw: Nat, +db: Nat, +tdw: Nat, +ds: +List<R.Delegation>, +znn: +List<Nat>, +st: Bool, +terms: +List<R.TermsEntry>, +deps: +List<Nat>, vp: {R.Entities.valid_pcts(es) == True{} : Bool}, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {Nat.is_le(L.Bal.sum(R.Rewards.settle_pillars(ep, es, bb, tbw, db, tdw, ds, znn, st, terms, deps)), Nat.add(Nat.add(sum_pb_rewards(ep, es, bb, tbw), sum_pd_rewards(ep, es, ds, znn, db, tdw)), L.Bal.sum(deps))) == True{} : Bool}:
  match es:
    case Nil{}:
      A.le_refl(L.Bal.sum(deps))
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      +e = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      with_and({Nat.is_le(L.Bal.sum(R.Rewards.settle_pillars(ep, Con{e, t}, bb, tbw, db, tdw, ds, znn, st, terms, deps)), Nat.add(Nat.add(sum_pb_rewards(ep, Con{e, t}, bb, tbw), sum_pd_rewards(ep, Con{e, t}, ds, znn, db, tdw)), L.Bal.sum(deps))) == True{} : Bool}, R.Entity.valid_pct(e), R.Entities.valid_pcts(t), vp, ve => vp_t => with_true_dup({Nat.is_le(L.Bal.sum(R.Rewards.settle_pillars(ep, Con{e, t}, bb, tbw, db, tdw, ds, znn, st, terms, deps)), Nat.add(Nat.add(sum_pb_rewards(ep, Con{e, t}, bb, tbw), sum_pd_rewards(ep, Con{e, t}, ds, znn, db, tdw)), L.Bal.sum(deps))) == True{} : Bool}, R.Terms.valid_pcts(terms), vt, vt1 => vt2 => settle_pillars_step(ep, id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd, t, bb, tbw, db, tdw, ds, znn, st, terms, deps, terms_resolve_valid(st, terms, id, ep, gb, gd, vt1, ve), settle_pillars_sum_le(ep, t, bb, tbw, db, tdw, ds, znn, st, terms, deps, vp_t, vt2))))

def Laws.pillar_budget_cap(ep, es, bb, db, ds, znn, st, terms, deps, vp, vpr, vt):
  +tbw = R.Entities.total_block_weight(es, ep)
  +tdw = R.Entities.total_del_weight(es, ds, znn, ep)
  +h1 = settle_pillars_sum_le(ep, es, bb, tbw, db, tdw, ds, znn, st, terms, deps, vp, vt)
  +h2 = A.le_add_mono(sum_pb_rewards(ep, es, bb, tbw), bb, sum_pd_rewards(ep, es, ds, znn, db, tdw), db, sum_pb_le_go(tbw, ep, es, bb, {==}), sum_pd_le_go(tdw, ep, es, ds, znn, db, vpr, {==}))
  +h3 = A.le_add_mono(Nat.add(sum_pb_rewards(ep, es, bb, tbw), sum_pd_rewards(ep, es, ds, znn, db, tdw)), Nat.add(bb, db), L.Bal.sum(deps), L.Bal.sum(deps), h2, A.le_refl(L.Bal.sum(deps)))
  A.le_trans(L.Bal.sum(R.Rewards.settle_pillars(ep, es, bb, tbw, db, tdw, ds, znn, st, terms, deps)), Nat.add(Nat.add(sum_pb_rewards(ep, es, bb, tbw), sum_pd_rewards(ep, es, ds, znn, db, tdw)), L.Bal.sum(deps)), Nat.add(Nat.add(bb, db), L.Bal.sum(deps)), h1, h3)

def settle_pillar_snap_cap(+ep: Nat, +es: +List<R.Entity>, +snap: R.EpochSnap, +st: Bool, +terms: +List<R.TermsEntry>, +bb: Nat, +db: Nat, +pdeps: +List<Nat>, vp: {R.Entities.valid_pcts(es) == True{} : Bool}, vpr: {R.Entities.valid_prod(es) == True{} : Bool}, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}) -> {Nat.is_le(L.Bal.sum(R.Rewards.settle_pillar_snap(ep, es, snap, st, terms, bb, db, pdeps)), Nat.add(Nat.add(bb, db), L.Bal.sum(pdeps))) == True{} : Bool}:
  match snap:
    case R.EpochSnap{sep, ds, zs}:
      Laws.pillar_budget_cap(ep, es, bb, db, ds, zs, st, terms, pdeps, vp, vpr, vt)

def settle_pool_sum_exact(+k: R.Role, +ep: Nat, +es: +List<R.Entity>, +budget: Nat, +tw: Nat, +deps: +List<Nat>) -> {L.Bal.sum(R.Rewards.settle_pool(k, ep, es, budget, tw, deps)) == Nat.add(sum_pool_rewards(k, ep, es, budget, tw), L.Bal.sum(deps)) : Nat}:
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      +e = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      +rest = R.Rewards.settle_pool(k, ep, t, budget, tw, deps)
      +r = R.Entity.pool_reward(k, e, ep, budget, tw)
      +h1 = credit_sum_exact(owner, r, rest)
      +h2 = Equal.cong(Nat, Nat, x => Nat.add(r, x), L.Bal.sum(rest), Nat.add(sum_pool_rewards(k, ep, t, budget, tw), L.Bal.sum(deps)), settle_pool_sum_exact(k, ep, t, budget, tw, deps))
      +h3 = Equal.sym(Nat, Nat.add(Nat.add(r, sum_pool_rewards(k, ep, t, budget, tw)), L.Bal.sum(deps)), Nat.add(r, Nat.add(sum_pool_rewards(k, ep, t, budget, tw), L.Bal.sum(deps))), N.add_assoc(r, sum_pool_rewards(k, ep, t, budget, tw), L.Bal.sum(deps)))
      Equal.trans(Nat, L.Bal.sum(R.Rewards.credit(owner, r, rest)), Nat.add(r, L.Bal.sum(rest)), Nat.add(Nat.add(r, sum_pool_rewards(k, ep, t, budget, tw)), L.Bal.sum(deps)), h1, Equal.trans(Nat, Nat.add(r, L.Bal.sum(rest)), Nat.add(r, Nat.add(sum_pool_rewards(k, ep, t, budget, tw), L.Bal.sum(deps))), Nat.add(Nat.add(r, sum_pool_rewards(k, ep, t, budget, tw)), L.Bal.sum(deps)), h2, h3))

def pool_budget_cap(+k: R.Role, +ep: Nat, +es: +List<R.Entity>, +budget: Nat, +deps: +List<Nat>) -> {Nat.is_le(L.Bal.sum(R.Rewards.settle_pool(k, ep, es, budget, R.Entities.total_pool_weight(k, es, ep), deps)), Nat.add(budget, L.Bal.sum(deps))) == True{} : Bool}:
  +tw = R.Entities.total_pool_weight(k, es, ep)
  %Equal.sym(Nat, L.Bal.sum(R.Rewards.settle_pool(k, ep, es, budget, tw, deps)), Nat.add(sum_pool_rewards(k, ep, es, budget, tw), L.Bal.sum(deps)), settle_pool_sum_exact(k, ep, es, budget, tw, deps)) : {Nat.is_le(_, Nat.add(budget, L.Bal.sum(deps))) == True{} : Bool}
  A.le_add_mono(sum_pool_rewards(k, ep, es, budget, tw), budget, L.Bal.sum(deps), L.Bal.sum(deps), sum_pool_le_go(tw, k, ep, es, budget, {==}), A.le_refl(L.Bal.sum(deps)))

def Laws.sentinel_budget_cap(ep, es, budget, deps):
  pool_budget_cap(R.Sentinel{}, ep, es, budget, deps)

def Laws.stake_budget_cap(ep, es, budget, deps):
  pool_budget_cap(R.Stake{}, ep, es, budget, deps)

# Laws 19, 20, 21, 22, 23: Per-contract CollectReward (full drain, claim-once, isolation)
# ---------------------------------------------------------------------------------------

def drain_again_skip(+h: Nat, +c: R.Claimed, +ap: Nat, ih: {Laws.drain_again(c, ap) == R.NoReward{} : R.Claimed}) -> {Laws.drain_again(R.Bal.drain.skip(h, c), 1n+ap) == R.NoReward{} : R.Claimed}:
  match c:
    case R.NoReward{}:
      {==}
    case R.Paid{amt, ds}:
      %Equal.sym(R.Claimed, R.Bal.drain(ap, ds), R.NoReward{}, ih) : {R.Bal.drain.skip(h, _) == R.NoReward{} : R.Claimed}
      {==}

def drain_again_here(+v: Nat, +t: +List<Nat>) -> {Laws.drain_again(R.Bal.drain.here(v, t), 0n) == R.NoReward{} : R.Claimed}:
  match v:
    case 0n:
      {==}
    case 1n+vp:
      {==}

def Laws.no_double_claim(deps, acc):
  match deps acc:
    case Nil{} 0n:
      {==}
    case Nil{} 1n+ap:
      {==}
    case Con{h, t} 0n:
      drain_again_here(h, t)
    case Con{h, t} 1n+ap:
      drain_again_skip(h, R.Bal.drain(ap, t), ap, Laws.no_double_claim(t, ap))

def drain_zero(+acc: Nat, +deps: +List<Nat>, z: {L.Bal.get(acc, deps) == 0n : Nat}) -> {R.Bal.drain(acc, deps) == R.NoReward{} : R.Claimed}:
  match acc deps:
    case _ Nil{}:
      {==}
    case 0n Con{h, t}:
      %Equal.sym(Nat, h, 0n, z) : {R.Bal.drain.here(_, t) == R.NoReward{} : R.Claimed}
      {==}
    case 1n+ap Con{h, t}:
      %Equal.sym(R.Claimed, R.Bal.drain(ap, t), R.NoReward{}, drain_zero(ap, t, z)) : {R.Bal.drain.skip(h, _) == R.NoReward{} : R.Claimed}
      {==}

def Laws.collect_zero_refused(s, role, acc, zero):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      %Equal.sym(R.Claimed, R.Bal.drain(acc, R.Deposits.get(role, deps)), R.NoReward{}, drain_zero(acc, R.Deposits.get(role, deps), zero)) : {R.Step.collect(_, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc) == R.Refused{} : R.Out}
      {==}

def drain_sum(+c: R.Claimed, +old: Nat) -> Nat:
  match c:
    case R.NoReward{}:
      old
    case R.Paid{amt, ds}:
      Nat.add(L.Bal.sum(ds), amt)

def drain_sum_here(+v: Nat, +t: +List<Nat>) -> {drain_sum(R.Bal.drain.here(v, t), Nat.add(L.Bal.sum(t), v)) == Nat.add(L.Bal.sum(t), v) : Nat}:
  match v:
    case 0n:
      {==}
    case 1n+vp:
      %Equal.sym(Nat, Nat.add(L.Bal.sum(t), 0n), L.Bal.sum(t), N.add_zero(L.Bal.sum(t))) : {Nat.add(_, 1n+vp) == Nat.add(L.Bal.sum(t), 1n+vp) : Nat}
      {==}

def drain_sum_skip(+h: Nat, +c: R.Claimed, +st: Nat, ih: {drain_sum(c, st) == st : Nat}) -> {drain_sum(R.Bal.drain.skip(h, c), Nat.add(st, h)) == Nat.add(st, h) : Nat}:
  match c:
    case R.NoReward{}:
      {==}
    case R.Paid{amt, ds}:
      %Equal.sym(Nat, Nat.add(Nat.add(L.Bal.sum(ds), h), amt), Nat.add(Nat.add(L.Bal.sum(ds), amt), h), N.add_swap(L.Bal.sum(ds), h, amt)) : {_ == Nat.add(st, h) : Nat}
      %Equal.sym(Nat, Nat.add(L.Bal.sum(ds), amt), st, ih) : {Nat.add(_, h) == Nat.add(st, h) : Nat}
      {==}

def drain_sum_exact(+acc: Nat, +deps: +List<Nat>) -> {drain_sum(R.Bal.drain(acc, deps), L.Bal.sum(deps)) == L.Bal.sum(deps) : Nat}:
  match acc deps:
    case _ Nil{}:
      {==}
    case 0n Con{h, t}:
      drain_sum_here(h, t)
    case 1n+ap Con{h, t}:
      drain_sum_skip(h, R.Bal.drain(ap, t), L.Bal.sum(t), drain_sum_exact(ap, t))

def rew_of_out(o: R.Out, old: Nat) -> Nat:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.total_rewards(state)

def keep_rew(+s: R.State, +o: R.Out) -> {R.total_rewards(R.keep(s, o)) == rew_of_out(o, R.total_rewards(s)) : Nat}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def collect_rew_exact(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, e: {drain_sum(c, L.Bal.sum(R.Deposits.get(role, deps))) == L.Bal.sum(R.Deposits.get(role, deps)) : Nat}) -> {rew_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps))) == Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)) : Nat}:
  match c:
    case R.NoReward{}:
      {==}
    case R.Paid{amt, ds}:
      +other = deposits_other_sum(role, deps)
      +h_pay = LP.credit_sum(acc, pay, amt)
      +h_set = deposits_sum_set(role, deps, ds)
      +h_old = deposits_sum_split(role, deps)
      %Equal.sym(Nat, L.Bal.sum(L.Bal.credit(acc, pay, amt)), Nat.add(L.Bal.sum(pay), amt), h_pay) : {Nat.add(_, R.Deposits.sum(R.Deposits.set(role, deps, ds))) == Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)) : Nat}
      %Equal.sym(Nat, R.Deposits.sum(R.Deposits.set(role, deps, ds)), Nat.add(L.Bal.sum(ds), other), h_set) : {Nat.add(Nat.add(L.Bal.sum(pay), amt), _) == Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)) : Nat}
      %Equal.sym(Nat, R.Deposits.sum(deps), Nat.add(L.Bal.sum(R.Deposits.get(role, deps)), other), h_old) : {Nat.add(Nat.add(L.Bal.sum(pay), amt), Nat.add(L.Bal.sum(ds), other)) == Nat.add(L.Bal.sum(pay), _) : Nat}
      %Equal.sym(Nat, Nat.add(Nat.add(L.Bal.sum(pay), amt), Nat.add(L.Bal.sum(ds), other)), Nat.add(L.Bal.sum(pay), Nat.add(amt, Nat.add(L.Bal.sum(ds), other))), N.add_assoc(L.Bal.sum(pay), amt, Nat.add(L.Bal.sum(ds), other))) : {_ == Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(R.Deposits.get(role, deps)), other)) : Nat}
      %N.add_assoc(amt, L.Bal.sum(ds), other) : {Nat.add(L.Bal.sum(pay), _) == Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(R.Deposits.get(role, deps)), other)) : Nat}
      %N.add_comm(L.Bal.sum(ds), amt) : {Nat.add(L.Bal.sum(pay), Nat.add(_, other)) == Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(R.Deposits.get(role, deps)), other)) : Nat}
      %Equal.sym(Nat, Nat.add(L.Bal.sum(ds), amt), L.Bal.sum(R.Deposits.get(role, deps)), e) : {Nat.add(L.Bal.sum(pay), Nat.add(_, other)) == Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(R.Deposits.get(role, deps)), other)) : Nat}
      {==}

def Laws.collect_conserves_rewards(s, role, acc):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +s0 = {R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} : R.State}
      +c = R.Bal.drain(acc, R.Deposits.get(role, deps))
      +out = R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc)
      Equal.trans(Nat, R.total_rewards(R.keep(s0, out)), rew_of_out(out, Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps))), Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), keep_rew(s0, out), collect_rew_exact(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, drain_sum_exact(acc, R.Deposits.get(role, deps))))

def drain_amt(+c: R.Claimed, +fallback: Nat) -> Nat:
  match c:
    case R.NoReward{}:
      fallback
    case R.Paid{amt, ds}:
      amt

def drain_amt_here(+v: Nat, +t: +List<Nat>) -> {drain_amt(R.Bal.drain.here(v, t), v) == v : Nat}:
  match v:
    case 0n:
      {==}
    case 1n+vp:
      {==}

def drain_amt_skip(+h: Nat, +c: R.Claimed, +g: Nat, ih: {drain_amt(c, g) == g : Nat}) -> {drain_amt(R.Bal.drain.skip(h, c), g) == g : Nat}:
  match c:
    case R.NoReward{}:
      {==}
    case R.Paid{amt, ds}:
      ih

def drain_amt_is_get(+acc: Nat, +deps: +List<Nat>) -> {drain_amt(R.Bal.drain(acc, deps), L.Bal.get(acc, deps)) == L.Bal.get(acc, deps) : Nat}:
  match acc deps:
    case _ Nil{}:
      {==}
    case 0n Con{h, t}:
      drain_amt_here(h, t)
    case 1n+ap Con{h, t}:
      drain_amt_skip(h, R.Bal.drain(ap, t), L.Bal.get(ap, t), drain_amt_is_get(ap, t))

def collect_pay_exact(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, +want: Nat, e: {drain_amt(c, want) == want : Nat}) -> {Laws.payouts_after(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), L.Bal.credit(acc, pay, want)) == L.Bal.credit(acc, pay, want) : +List<Nat>}:
  match c:
    case R.NoReward{}:
      {==}
    case R.Paid{amt, ds}:
      Equal.cong(Nat, +List<Nat>, x => L.Bal.credit(acc, pay, x), amt, want, e)

def Laws.collect_credits_exact_amount(znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, role, acc):
  collect_pay_exact(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, L.Bal.get(acc, R.Deposits.get(role, deps)), drain_amt_is_get(acc, R.Deposits.get(role, deps)))

def collect_iso_go(+c: R.Claimed, +r1: R.Role, +r2: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, diff: {R.Role.is_eq(r1, r2) == False{} : Bool}) -> {R.Deposits.get(r2, Laws.deposits_of(R.keep(R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}, R.Step.collect(c, r1, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc)))) == R.Deposits.get(r2, deps) : +List<Nat>}:
  match c:
    case R.NoReward{}:
      {==}
    case R.Paid{amt, rdeps1}:
      deposits_get_set_neq(r1, r2, deps, rdeps1, diff)

def Laws.collect_role_isolation(s, r1, r2, acc, diff):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      collect_iso_go(R.Bal.drain(acc, R.Deposits.get(r1, deps)), r1, r2, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, diff)

# Laws 17 & 18: total_rewards_bounded_by_budget & payouts_bounded_by_budget
# -------------------------------------------------------------------------

def ok_of_out(+o: R.Out, +old: Bool) -> Bool:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      Nat.is_le(R.total_rewards(state), R.budget_of(state))

def keep_ok(+s: R.State, +o: R.Out) -> {Nat.is_le(R.total_rewards(R.keep(s, o)), R.budget_of(R.keep(s, o))) == ok_of_out(o, Nat.is_le(R.total_rewards(s), R.budget_of(s))) : Bool}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def add_budget_bound(+sp: Nat, +sd1: Nat, +sd0: Nat, +add_b: Nat, +bt: Nat, cap: {Nat.is_le(sd1, Nat.add(add_b, sd0)) == True{} : Bool}, ok: {Nat.is_le(Nat.add(sp, sd0), bt) == True{} : Bool}) -> {Nat.is_le(Nat.add(sp, sd1), Nat.add(bt, add_b)) == True{} : Bool}:
  +h1 = A.le_add_mono(sp, sp, sd1, Nat.add(add_b, sd0), A.le_refl(sp), cap)
  +rearr = Equal.trans(Nat, Nat.add(sp, Nat.add(add_b, sd0)), Nat.add(Nat.add(sp, add_b), sd0), Nat.add(Nat.add(sp, sd0), add_b), Equal.sym(Nat, Nat.add(Nat.add(sp, add_b), sd0), Nat.add(sp, Nat.add(add_b, sd0)), N.add_assoc(sp, add_b, sd0)), N.add_swap(sp, add_b, sd0))
  +h2 = Equal.trans(Bool, Nat.is_le(Nat.add(sp, sd1), Nat.add(Nat.add(sp, sd0), add_b)), Nat.is_le(Nat.add(sp, sd1), Nat.add(sp, Nat.add(add_b, sd0))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(sp, sd1), x), Nat.add(Nat.add(sp, sd0), add_b), Nat.add(sp, Nat.add(add_b, sd0)), Equal.sym(Nat, Nat.add(sp, Nat.add(add_b, sd0)), Nat.add(Nat.add(sp, sd0), add_b), rearr)), h1)
  +h3 = A.le_add_mono(Nat.add(sp, sd0), bt, add_b, add_b, ok, A.le_refl(add_b))
  A.le_trans(Nat.add(sp, sd1), Nat.add(Nat.add(sp, sd0), add_b), Nat.add(bt, add_b), h2, h3)

def pillar_loop_budget(+n: Nat, +ep: Nat, +es: +List<R.Entity>, +snaps: +List<R.EpochSnap>, +fb_dels: +List<R.Delegation>, +fb_znn: +List<Nat>, +st: Bool, +terms: +List<R.TermsEntry>, +bb: Nat, +db: Nat, +pdeps: +List<Nat>, +bt: Nat, +other: Nat, vp: {R.Entities.valid_pcts(es) == True{} : Bool}, vpr: {R.Entities.valid_prod(es) == True{} : Bool}, vt: {R.Terms.valid_pcts(terms) == True{} : Bool}, ok: {Nat.is_le(Nat.add(other, L.Bal.sum(pdeps)), bt) == True{} : Bool}) -> {Nat.is_le(Nat.add(other, L.Bal.sum(loop_deps(R.Settle.pillar_loop(n, ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps, bt)))), loop_bt(R.Settle.pillar_loop(n, ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps, bt))) == True{} : Bool}:
  match n:
    case 0n:
      ok
    case 1n+np:
      +snap = R.Snaps.get(ep, snaps, fb_dels, fb_znn)
      +pdeps1 = R.Rewards.settle_pillar_snap(ep, es, snap, st, terms, bb, db, pdeps)
      with_true_dup({Nat.is_le(Nat.add(other, L.Bal.sum(loop_deps(R.Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db)))))), loop_bt(R.Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db))))) == True{} : Bool}, R.Entities.valid_pcts(es), vp, vp1 => vp2 => with_true_dup({Nat.is_le(Nat.add(other, L.Bal.sum(loop_deps(R.Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db)))))), loop_bt(R.Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db))))) == True{} : Bool}, R.Entities.valid_prod(es), vpr, vpr1 => vpr2 => with_true_dup({Nat.is_le(Nat.add(other, L.Bal.sum(loop_deps(R.Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db)))))), loop_bt(R.Settle.pillar_loop(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db))))) == True{} : Bool}, R.Terms.valid_pcts(terms), vt, vt1 => vt2 => pillar_loop_budget(np, 1n+ep, es, snaps, fb_dels, fb_znn, st, terms, bb, db, pdeps1, Nat.add(bt, Nat.add(bb, db)), other, vp2, vpr2, vt2, add_budget_bound(other, L.Bal.sum(pdeps1), L.Bal.sum(pdeps), Nat.add(bb, db), bt, settle_pillar_snap_cap(ep, es, snap, st, terms, bb, db, pdeps, vp1, vpr1, vt1), ok)))))

def pool_loop_budget(+k: R.Role, +n: Nat, +ep: Nat, +es: +List<R.Entity>, +budget: Nat, +rdeps: +List<Nat>, +bt: Nat, +other: Nat, ok: {Nat.is_le(Nat.add(other, L.Bal.sum(rdeps)), bt) == True{} : Bool}) -> {Nat.is_le(Nat.add(other, L.Bal.sum(loop_deps(R.Settle.pool_loop(k, n, ep, es, budget, rdeps, bt)))), loop_bt(R.Settle.pool_loop(k, n, ep, es, budget, rdeps, bt))) == True{} : Bool}:
  match n:
    case 0n:
      ok
    case 1n+np:
      +tw = R.Entities.total_pool_weight(k, es, ep)
      +rdeps1 = R.Rewards.settle_pool(k, ep, es, budget, tw, rdeps)
      pool_loop_budget(k, np, 1n+ep, es, budget, rdeps1, Nat.add(bt, budget), other, add_budget_bound(other, L.Bal.sum(rdeps1), L.Bal.sum(rdeps), budget, bt, pool_budget_cap(k, ep, es, budget, rdeps), ok))

def total_rew_role_eq(+r: R.Role, +pay: +List<Nat>, +deps: R.Deposits) -> {Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)) == Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(R.Deposits.get(r, deps))) : Nat}:
  +h1 = Equal.cong(Nat, Nat, x => Nat.add(L.Bal.sum(pay), x), R.Deposits.sum(deps), Nat.add(L.Bal.sum(R.Deposits.get(r, deps)), deposits_other_sum(r, deps)), deposits_sum_split(r, deps))
  +h2 = Equal.cong(Nat, Nat, x => Nat.add(L.Bal.sum(pay), x), Nat.add(L.Bal.sum(R.Deposits.get(r, deps)), deposits_other_sum(r, deps)), Nat.add(deposits_other_sum(r, deps), L.Bal.sum(R.Deposits.get(r, deps))), N.add_comm(L.Bal.sum(R.Deposits.get(r, deps)), deposits_other_sum(r, deps)))
  +h3 = Equal.sym(Nat, Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(R.Deposits.get(r, deps))), Nat.add(L.Bal.sum(pay), Nat.add(deposits_other_sum(r, deps), L.Bal.sum(R.Deposits.get(r, deps)))), N.add_assoc(L.Bal.sum(pay), deposits_other_sum(r, deps), L.Bal.sum(R.Deposits.get(r, deps))))
  Equal.trans(Nat, Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(R.Deposits.get(r, deps)), deposits_other_sum(r, deps))), Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(R.Deposits.get(r, deps))), h1, Equal.trans(Nat, Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(R.Deposits.get(r, deps)), deposits_other_sum(r, deps))), Nat.add(L.Bal.sum(pay), Nat.add(deposits_other_sum(r, deps), L.Bal.sum(R.Deposits.get(r, deps)))), Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(R.Deposits.get(r, deps))), h2, h3))

def total_rew_set_role_eq(+r: R.Role, +pay: +List<Nat>, +deps: R.Deposits, +xs: +List<Nat>) -> {Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(r, deps, xs))) == Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(xs)) : Nat}:
  +h1 = Equal.cong(Nat, Nat, x => Nat.add(L.Bal.sum(pay), x), R.Deposits.sum(R.Deposits.set(r, deps, xs)), Nat.add(L.Bal.sum(xs), deposits_other_sum(r, deps)), deposits_sum_set(r, deps, xs))
  +h2 = Equal.cong(Nat, Nat, x => Nat.add(L.Bal.sum(pay), x), Nat.add(L.Bal.sum(xs), deposits_other_sum(r, deps)), Nat.add(deposits_other_sum(r, deps), L.Bal.sum(xs)), N.add_comm(L.Bal.sum(xs), deposits_other_sum(r, deps)))
  +h3 = Equal.sym(Nat, Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(xs)), Nat.add(L.Bal.sum(pay), Nat.add(deposits_other_sum(r, deps), L.Bal.sum(xs))), N.add_assoc(L.Bal.sum(pay), deposits_other_sum(r, deps), L.Bal.sum(xs)))
  Equal.trans(Nat, Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(r, deps, xs))), Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(xs), deposits_other_sum(r, deps))), Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(xs)), h1, Equal.trans(Nat, Nat.add(L.Bal.sum(pay), Nat.add(L.Bal.sum(xs), deposits_other_sum(r, deps))), Nat.add(L.Bal.sum(pay), Nat.add(deposits_other_sum(r, deps), L.Bal.sum(xs))), Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(r, deps)), L.Bal.sum(xs)), h2, h3))

def sp_ok_res(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_res: {Nat.is_le(Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Pillar{}, deps)), L.Bal.sum(loop_deps(res))), loop_bt(res)) == True{} : Bool}) -> {ok_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), old) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      Equal.trans(Bool, Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(R.Pillar{}, deps, pdeps1))), bt1), Nat.is_le(Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Pillar{}, deps)), L.Bal.sum(pdeps1)), bt1), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bt1), Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(R.Pillar{}, deps, pdeps1))), Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Pillar{}, deps)), L.Bal.sum(pdeps1)), total_rew_set_role_eq(R.Pillar{}, pay, deps, pdeps1)), h_res)

def ss_ok_res(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_res: {Nat.is_le(Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Sentinel{}, deps)), L.Bal.sum(loop_deps(res))), loop_bt(res)) == True{} : Bool}) -> {ok_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), old) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      Equal.trans(Bool, Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(R.Sentinel{}, deps, sdeps1))), bt1), Nat.is_le(Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Sentinel{}, deps)), L.Bal.sum(sdeps1)), bt1), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bt1), Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(R.Sentinel{}, deps, sdeps1))), Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Sentinel{}, deps)), L.Bal.sum(sdeps1)), total_rew_set_role_eq(R.Sentinel{}, pay, deps, sdeps1)), h_res)

def sst_ok_res(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, +old: Bool, h_res: {Nat.is_le(Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Stake{}, deps)), L.Bal.sum(loop_deps(res))), loop_bt(res)) == True{} : Bool}) -> {ok_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), old) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      Equal.trans(Bool, Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(R.Stake{}, deps, stdeps1))), bt1), Nat.is_le(Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Stake{}, deps)), L.Bal.sum(stdeps1)), bt1), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bt1), Nat.add(L.Bal.sum(pay), R.Deposits.sum(R.Deposits.set(R.Stake{}, deps, stdeps1))), Nat.add(Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Stake{}, deps)), L.Bal.sum(stdeps1)), total_rew_set_role_eq(R.Stake{}, pay, deps, stdeps1)), h_res)

def del_ok(+ok_d: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat, ok: {Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt) == True{} : Bool}) -> {ok_of_out(R.Step.delegate(ok_d, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt)) == True{} : Bool}:
  match ok_d:
    case False{}:
      ok
    case True{}:
      ok

def undel_ok(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, ok: {Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt) == True{} : Bool}) -> {ok_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt)) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      ok
    case R.Undone{p, ds}:
      ok

def upd_ok(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, ok: {Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt) == True{} : Bool}) -> {ok_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt)) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      ok
    case R.PillarUpd{ogb, ogd, es}:
      ok

def ent_ok(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, ok: {Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt) == True{} : Bool}) -> {ok_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt)) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      ok
    case R.UpdatedEnt{es}:
      ok

def col_ok(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat, e: {drain_sum(c, L.Bal.sum(R.Deposits.get(role, deps))) == L.Bal.sum(R.Deposits.get(role, deps)) : Nat}, ok: {Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt) == True{} : Bool}) -> {ok_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt)) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      ok
    case R.Paid{amt, ds}:
      +eq = collect_rew_exact(R.Paid{amt, ds}, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, e)
      Equal.trans(Bool, Nat.is_le(Nat.add(L.Bal.sum(L.Bal.credit(acc, pay, amt)), R.Deposits.sum(R.Deposits.set(role, deps, ds))), bt), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bt), Nat.add(L.Bal.sum(L.Bal.credit(acc, pay, amt)), R.Deposits.sum(R.Deposits.set(role, deps, ds))), Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), eq), ok)

def step_ok(+s: R.State, +a: R.Action, vp: {R.Entities.valid_pcts(Laws.entities_of(s)) == True{} : Bool}, vpr: {R.Entities.valid_prod(Laws.entities_of(s)) == True{} : Bool}, vt: {R.Terms.valid_pcts(Laws.terms_of(s)) == True{} : Bool}, ok: {Nat.is_le(R.total_rewards(s), R.budget_of(s)) == True{} : Bool}) -> {ok_of_out(R.step(s, a), Nat.is_le(R.total_rewards(s), R.budget_of(s))) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_ok(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar, ok)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_ok(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, ok)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      upd_ok(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, ok)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      ent_ok(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, ok)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      ok
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      +other = Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Pillar{}, deps))
      +ok0 = Equal.trans(Bool, Nat.is_le(Nat.add(other, L.Bal.sum(R.Deposits.get(R.Pillar{}, deps))), bt), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bt), Nat.add(other, L.Bal.sum(R.Deposits.get(R.Pillar{}, deps))), Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), Equal.sym(Nat, Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), Nat.add(other, L.Bal.sum(R.Deposits.get(R.Pillar{}, deps))), total_rew_role_eq(R.Pillar{}, pay, deps))), ok)
      +n = R.Settle.count(sdp, mep, pe, ce)
      +res = R.Settle.pillar_loop(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt)
      sp_ok_res(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep, Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt), pillar_loop_budget(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt, other, vp, vpr, vt, ok0))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      +other = Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Sentinel{}, deps))
      +ok0 = Equal.trans(Bool, Nat.is_le(Nat.add(other, L.Bal.sum(R.Deposits.get(R.Sentinel{}, deps))), bt), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bt), Nat.add(other, L.Bal.sum(R.Deposits.get(R.Sentinel{}, deps))), Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), Equal.sym(Nat, Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), Nat.add(other, L.Bal.sum(R.Deposits.get(R.Sentinel{}, deps))), total_rew_role_eq(R.Sentinel{}, pay, deps))), ok)
      +n = R.Settle.count(sdp, mep, se, ce)
      +res = R.Settle.pool_loop(R.Sentinel{}, n, se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt)
      ss_ok_res(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep, Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt), pool_loop_budget(R.Sentinel{}, n, se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt, other, ok0))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      +other = Nat.add(L.Bal.sum(pay), deposits_other_sum(R.Stake{}, deps))
      +ok0 = Equal.trans(Bool, Nat.is_le(Nat.add(other, L.Bal.sum(R.Deposits.get(R.Stake{}, deps))), bt), Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, bt), Nat.add(other, L.Bal.sum(R.Deposits.get(R.Stake{}, deps))), Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), Equal.sym(Nat, Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), Nat.add(other, L.Bal.sum(R.Deposits.get(R.Stake{}, deps))), total_rew_role_eq(R.Stake{}, pay, deps))), ok)
      +n = R.Settle.count(sdp, mep, ste, ce)
      +res = R.Settle.pool_loop(R.Stake{}, n, ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt)
      sst_ok_res(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep, Nat.is_le(Nat.add(L.Bal.sum(pay), R.Deposits.sum(deps)), bt), pool_loop_budget(R.Stake{}, n, ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt, other, ok0))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_ok(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc, drain_sum_exact(acc, R.Deposits.get(role, deps)), ok)

def apply_ok(+s: R.State, +a: R.Action, vp: {R.Entities.valid_pcts(Laws.entities_of(s)) == True{} : Bool}, vpr: {R.Entities.valid_prod(Laws.entities_of(s)) == True{} : Bool}, vt: {R.Terms.valid_pcts(Laws.terms_of(s)) == True{} : Bool}, ok: {Nat.is_le(R.total_rewards(s), R.budget_of(s)) == True{} : Bool}) -> {Nat.is_le(R.total_rewards(R.apply(s, a)), R.budget_of(R.apply(s, a))) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_le(R.total_rewards(R.apply(s, a)), R.budget_of(R.apply(s, a))), ok_of_out(R.step(s, a), Nat.is_le(R.total_rewards(s), R.budget_of(s))), True{}, keep_ok(s, R.step(s, a)), step_ok(s, a, vp, vpr, vt, ok))

def Laws.total_rewards_bounded_by_budget(as, s, vp, vpr, vt, ok):
  match as:
    case Nil{}:
      ok
    case Con{a, t}:
      with_true_dup({Nat.is_le(R.total_rewards(R.run(t, R.apply(s, a))), R.budget_of(R.run(t, R.apply(s, a)))) == True{} : Bool}, R.Entities.valid_pcts(Laws.entities_of(s)), vp, vp1 => vp2 => with_true_dup({Nat.is_le(R.total_rewards(R.run(t, R.apply(s, a))), R.budget_of(R.run(t, R.apply(s, a)))) == True{} : Bool}, R.Entities.valid_pcts(Laws.entities_of(s)), vp1, vp1a => vp1b => with_true_dup({Nat.is_le(R.total_rewards(R.run(t, R.apply(s, a))), R.budget_of(R.run(t, R.apply(s, a)))) == True{} : Bool}, R.Entities.valid_prod(Laws.entities_of(s)), vpr, vpr1 => vpr2 => with_true_dup({Nat.is_le(R.total_rewards(R.run(t, R.apply(s, a))), R.budget_of(R.run(t, R.apply(s, a)))) == True{} : Bool}, R.Terms.valid_pcts(Laws.terms_of(s)), vt, vt1 => vt2 => Laws.total_rewards_bounded_by_budget(t, R.apply(s, a), apply_vp(s, a, vp1a), apply_vpr(s, a, vpr1), apply_vt(s, a, vp1b, vt1), apply_ok(s, a, vp2, vpr2, vt2, ok))))))

def payouts_le_total(+s: R.State) -> {Nat.is_le(R.payouts_of(s), R.total_rewards(s)) == True{} : Bool}:
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      A.le_add_r(L.Bal.sum(pay), R.Deposits.sum(deps))

def Laws.payouts_bounded_by_budget(as, s, vp, vpr, vt, ok):
  +s1 = R.run(as, s)
  A.le_trans(R.payouts_of(s1), R.total_rewards(s1), R.budget_of(s1), payouts_le_total(s1), Laws.total_rewards_bounded_by_budget(as, s, vp, vpr, vt, ok))

# Laws 24, 25, 26, 27, 28, 29: Multi-epoch ratchets, no-op, spork cap, independence
# ---------------------------------------------------------------------------------

def pe_of_out(o: R.Out, old: Nat) -> Nat:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.pillar_ep_of(state)

def se_of_out(o: R.Out, old: Nat) -> Nat:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.sentinel_ep_of(state)

def ste_of_out(o: R.Out, old: Nat) -> Nat:
  match o:
    case R.Refused{}:
      old
    case R.Accepted{state}:
      R.stake_ep_of(state)

def keep_pe(+s: R.State, +o: R.Out) -> {R.pillar_ep_of(R.keep(s, o)) == pe_of_out(o, R.pillar_ep_of(s)) : Nat}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def keep_se(+s: R.State, +o: R.Out) -> {R.sentinel_ep_of(R.keep(s, o)) == se_of_out(o, R.sentinel_ep_of(s)) : Nat}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def keep_ste(+s: R.State, +o: R.Out) -> {R.stake_ep_of(R.keep(s, o)) == ste_of_out(o, R.stake_ep_of(s)) : Nat}:
  match o:
    case R.Refused{}:
      {==}
    case R.Accepted{state}:
      {==}

def add_ge_l(+a: Nat, +b: Nat) -> {Nat.is_ge(Nat.add(a, b), a) == True{} : Bool}:
  %Equal.sym(Bool, Nat.is_ge(Nat.add(a, b), a), Nat.is_le(a, Nat.add(a, b)), A.cmp_swap_le_ge(Nat.add(a, b), a)) : {_ == True{} : Bool}
  A.le_add_r(a, b)

def del_pe(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat) -> {Nat.is_ge(pe_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), pe), pe) == True{} : Bool}:
  match ok:
    case False{}:
      Nat.ge_refl(pe)
    case True{}:
      Nat.ge_refl(pe)

def undel_pe(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(pe_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), pe), pe) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      Nat.ge_refl(pe)
    case R.Undone{p, ds}:
      Nat.ge_refl(pe)

def upd_pe(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(pe_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), pe), pe) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      Nat.ge_refl(pe)
    case R.PillarUpd{ogb, ogd, es}:
      Nat.ge_refl(pe)

def ent_pe(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(pe_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), pe), pe) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      Nat.ge_refl(pe)
    case R.UpdatedEnt{es}:
      Nat.ge_refl(pe)

def sp_pe(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, +n: Nat, eq_ep: {loop_ep(res) == Nat.add(pe, n) : Nat}) -> {Nat.is_ge(pe_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), pe), pe) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      %Equal.sym(Nat, pe1, Nat.add(pe, n), eq_ep) : {Nat.is_ge(_, pe) == True{} : Bool}
      add_ge_l(pe, n)

def ss_pe(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(pe_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), pe), pe) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      Nat.ge_refl(pe)

def sst_pe(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(pe_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), pe), pe) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      Nat.ge_refl(pe)

def col_pe(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat) -> {Nat.is_ge(pe_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), pe), pe) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      Nat.ge_refl(pe)
    case R.Paid{amt, rdeps1}:
      Nat.ge_refl(pe)

def step_pe_mono(+s: R.State, +a: R.Action) -> {Nat.is_ge(pe_of_out(R.step(s, a), R.pillar_ep_of(s)), R.pillar_ep_of(s)) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_pe(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_pe(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      upd_pe(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      ent_pe(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      Nat.ge_refl(pe)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      +n = R.Settle.count(sdp, mep, pe, ce)
      +res = R.Settle.pillar_loop(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt)
      sp_pe(res, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, sdp, st, mep, n, pillar_loop_ep(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      ss_pe(R.Settle.pool_loop(R.Sentinel{}, R.Settle.count(sdp, mep, se, ce), se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      sst_pe(R.Settle.pool_loop(R.Stake{}, R.Settle.count(sdp, mep, ste, ce), ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_pe(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc)

def apply_pe_mono(+s: R.State, +a: R.Action) -> {Nat.is_ge(R.pillar_ep_of(R.apply(s, a)), R.pillar_ep_of(s)) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_ge(R.pillar_ep_of(R.apply(s, a)), R.pillar_ep_of(s)), Nat.is_ge(pe_of_out(R.step(s, a), R.pillar_ep_of(s)), R.pillar_ep_of(s)), True{}, Equal.cong(Nat, Bool, x => Nat.is_ge(x, R.pillar_ep_of(s)), R.pillar_ep_of(R.apply(s, a)), pe_of_out(R.step(s, a), R.pillar_ep_of(s)), keep_pe(s, R.step(s, a))), step_pe_mono(s, a))

def Laws.pillar_epoch_monotonic(as, s):
  match as:
    case Nil{}:
      Nat.ge_refl(R.pillar_ep_of(s))
    case Con{a, t}:
      A.ge_trans(R.pillar_ep_of(R.run(t, R.apply(s, a))), R.pillar_ep_of(R.apply(s, a)), R.pillar_ep_of(s), Laws.pillar_epoch_monotonic(t, R.apply(s, a)), apply_pe_mono(s, a))

def del_se(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat) -> {Nat.is_ge(se_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), se), se) == True{} : Bool}:
  match ok:
    case False{}:
      Nat.ge_refl(se)
    case True{}:
      Nat.ge_refl(se)

def undel_se(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(se_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), se), se) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      Nat.ge_refl(se)
    case R.Undone{p, ds}:
      Nat.ge_refl(se)

def upd_se(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(se_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), se), se) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      Nat.ge_refl(se)
    case R.PillarUpd{ogb, ogd, es}:
      Nat.ge_refl(se)

def ent_se(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(se_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), se), se) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      Nat.ge_refl(se)
    case R.UpdatedEnt{es}:
      Nat.ge_refl(se)

def sp_se(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(se_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), se), se) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      Nat.ge_refl(se)

def ss_se(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, +n: Nat, eq_ep: {loop_ep(res) == Nat.add(se, n) : Nat}) -> {Nat.is_ge(se_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), se), se) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      %Equal.sym(Nat, se1, Nat.add(se, n), eq_ep) : {Nat.is_ge(_, se) == True{} : Bool}
      add_ge_l(se, n)

def sst_se(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(se_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), se), se) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      Nat.ge_refl(se)

def col_se(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat) -> {Nat.is_ge(se_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), se), se) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      Nat.ge_refl(se)
    case R.Paid{amt, rdeps1}:
      Nat.ge_refl(se)

def step_se_mono(+s: R.State, +a: R.Action) -> {Nat.is_ge(se_of_out(R.step(s, a), R.sentinel_ep_of(s)), R.sentinel_ep_of(s)) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_se(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_se(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      upd_se(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      ent_se(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      Nat.ge_refl(se)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      sp_se(R.Settle.pillar_loop(R.Settle.count(sdp, mep, pe, ce), pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      +n = R.Settle.count(sdp, mep, se, ce)
      +res = R.Settle.pool_loop(R.Sentinel{}, n, se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt)
      ss_se(res, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, sdp, st, mep, n, pool_loop_ep(R.Sentinel{}, n, se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      sst_se(R.Settle.pool_loop(R.Stake{}, R.Settle.count(sdp, mep, ste, ce), ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_se(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc)

def apply_se_mono(+s: R.State, +a: R.Action) -> {Nat.is_ge(R.sentinel_ep_of(R.apply(s, a)), R.sentinel_ep_of(s)) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_ge(R.sentinel_ep_of(R.apply(s, a)), R.sentinel_ep_of(s)), Nat.is_ge(se_of_out(R.step(s, a), R.sentinel_ep_of(s)), R.sentinel_ep_of(s)), True{}, Equal.cong(Nat, Bool, x => Nat.is_ge(x, R.sentinel_ep_of(s)), R.sentinel_ep_of(R.apply(s, a)), se_of_out(R.step(s, a), R.sentinel_ep_of(s)), keep_se(s, R.step(s, a))), step_se_mono(s, a))

def Laws.sentinel_epoch_monotonic(as, s):
  match as:
    case Nil{}:
      Nat.ge_refl(R.sentinel_ep_of(s))
    case Con{a, t}:
      A.ge_trans(R.sentinel_ep_of(R.run(t, R.apply(s, a))), R.sentinel_ep_of(R.apply(s, a)), R.sentinel_ep_of(s), Laws.sentinel_epoch_monotonic(t, R.apply(s, a)), apply_se_mono(s, a))

def del_ste(+ok: Bool, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +backer: Nat, +pillar: Nat) -> {Nat.is_ge(ste_of_out(R.Step.delegate(ok, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar), ste), ste) == True{} : Bool}:
  match ok:
    case False{}:
      Nat.ge_refl(ste)
    case True{}:
      Nat.ge_refl(ste)

def undel_ste(+u: R.Undel, +znn: +List<Nat>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(ste_of_out(R.Step.undelegate(u, znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), ste), ste) == True{} : Bool}:
  match u:
    case R.NoDel{}:
      Nat.ge_refl(ste)
    case R.Undone{p, ds}:
      Nat.ge_refl(ste)

def upd_ste(+r: R.UpdPillarOut, +id: Nat, +gb: Nat, +gd: Nat, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(ste_of_out(R.Step.update_pillar(r, id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), ste), ste) == True{} : Bool}:
  match r:
    case R.NoPillarUpd{}:
      Nat.ge_refl(ste)
    case R.PillarUpd{ogb, ogd, es}:
      Nat.ge_refl(ste)

def ent_ste(+r: R.EntOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(ste_of_out(R.Step.ent(r, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep), ste), ste) == True{} : Bool}:
  match r:
    case R.NoEnt{}:
      Nat.ge_refl(ste)
    case R.UpdatedEnt{es}:
      Nat.ge_refl(ste)

def sp_ste(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(ste_of_out(R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), ste), ste) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      Nat.ge_refl(ste)

def ss_ste(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {Nat.is_ge(ste_of_out(R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), ste), ste) == True{} : Bool}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      Nat.ge_refl(ste)

def sst_ste(+res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, +n: Nat, eq_ep: {loop_ep(res) == Nat.add(ste, n) : Nat}) -> {Nat.is_ge(ste_of_out(R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), ste), ste) == True{} : Bool}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      %Equal.sym(Nat, ste1, Nat.add(ste, n), eq_ep) : {Nat.is_ge(_, ste) == True{} : Bool}
      add_ge_l(ste, n)

def col_ste(+c: R.Claimed, +role: R.Role, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +bt: Nat, +sdp: Bool, +st: Bool, +mep: Nat, +acc: Nat) -> {Nat.is_ge(ste_of_out(R.Step.collect(c, role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc), ste), ste) == True{} : Bool}:
  match c:
    case R.NoReward{}:
      Nat.ge_refl(ste)
    case R.Paid{amt, rdeps1}:
      Nat.ge_refl(ste)

def step_ste_mono(+s: R.State, +a: R.Action) -> {Nat.is_ge(ste_of_out(R.step(s, a), R.stake_ep_of(s)), R.stake_ep_of(s)) == True{} : Bool}:
  match s a:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Delegate{backer, pillar}:
      del_ste(R.Entities.is_active_pillar(es, pillar), znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, backer, pillar)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Undelegate{backer}:
      undel_ste(R.Dels.remove(dels, backer), znn, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.UpdatePillar{id, caller, gb, gd}:
      upd_ste(R.Entities.update_pillar(es, id, caller, gb, gd), id, gb, gd, znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Revoke{id, caller}:
      ent_ste(R.Entities.revoke(es, id, caller, ce), znn, dels, snaps, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.AdvanceEpoch{}:
      Nat.ge_refl(ste)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettlePillar{bb, db}:
      sp_ste(R.Settle.pillar_loop(R.Settle.count(sdp, mep, pe, ce), pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleSentinel{budget}:
      ss_ste(R.Settle.pool_loop(R.Sentinel{}, R.Settle.count(sdp, mep, se, ce), se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep)
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.SettleStake{budget}:
      +n = R.Settle.count(sdp, mep, ste, ce)
      +res = R.Settle.pool_loop(R.Stake{}, n, ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt)
      sst_ste(res, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, sdp, st, mep, n, pool_loop_ep(R.Stake{}, n, ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt))
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} R.Collect{role, acc}:
      col_ste(R.Bal.drain(acc, R.Deposits.get(role, deps)), role, znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep, acc)

def apply_ste_mono(+s: R.State, +a: R.Action) -> {Nat.is_ge(R.stake_ep_of(R.apply(s, a)), R.stake_ep_of(s)) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_ge(R.stake_ep_of(R.apply(s, a)), R.stake_ep_of(s)), Nat.is_ge(ste_of_out(R.step(s, a), R.stake_ep_of(s)), R.stake_ep_of(s)), True{}, Equal.cong(Nat, Bool, x => Nat.is_ge(x, R.stake_ep_of(s)), R.stake_ep_of(R.apply(s, a)), ste_of_out(R.step(s, a), R.stake_ep_of(s)), keep_ste(s, R.step(s, a))), step_ste_mono(s, a))

def Laws.stake_epoch_monotonic(as, s):
  match as:
    case Nil{}:
      Nat.ge_refl(R.stake_ep_of(s))
    case Con{a, t}:
      A.ge_trans(R.stake_ep_of(R.run(t, R.apply(s, a))), R.stake_ep_of(R.apply(s, a)), R.stake_ep_of(s), Laws.stake_epoch_monotonic(t, R.apply(s, a)), apply_ste_mono(s, a))

# Law 25: settle_*_not_due_noop (H1.1)

def Laws.settle_pillar_not_due_noop(s, bb, db, early):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +c0 = count_zero_of_ge(sdp, mep, pe, ce, early)
      %Equal.sym(Nat, R.Settle.count(sdp, mep, pe, ce), 0n, c0) : {R.Step.settle_pillar(R.Settle.pillar_loop(_, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt), znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep) == R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}} : R.Out}
      %Equal.sym(R.Deposits, R.Deposits.set(R.Pillar{}, deps, R.Deposits.get(R.Pillar{}, deps)), deps, deposits_set_get_id(R.Pillar{}, deps)) : {R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, _, pay, bt, sdp, st, mep}} == R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}} : R.Out}
      {==}

def Laws.settle_sentinel_not_due_noop(s, budget, early):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +c0 = count_zero_of_ge(sdp, mep, se, ce, early)
      %Equal.sym(Nat, R.Settle.count(sdp, mep, se, ce), 0n, c0) : {R.Step.settle_sentinel(R.Settle.pool_loop(R.Sentinel{}, _, se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep) == R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}} : R.Out}
      %Equal.sym(R.Deposits, R.Deposits.set(R.Sentinel{}, deps, R.Deposits.get(R.Sentinel{}, deps)), deps, deposits_set_get_id(R.Sentinel{}, deps)) : {R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, _, pay, bt, sdp, st, mep}} == R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}} : R.Out}
      {==}

def Laws.settle_stake_not_due_noop(s, budget, early):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +c0 = count_zero_of_ge(sdp, mep, ste, ce, early)
      %Equal.sym(Nat, R.Settle.count(sdp, mep, ste, ce), 0n, c0) : {R.Step.settle_stake(R.Settle.pool_loop(R.Stake{}, _, ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt), znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep) == R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}} : R.Out}
      %Equal.sym(R.Deposits, R.Deposits.set(R.Stake{}, deps, R.Deposits.get(R.Stake{}, deps)), deps, deposits_set_get_id(R.Stake{}, deps)) : {R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, _, pay, bt, sdp, st, mep}} == R.Accepted{R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}} : R.Out}
      {==}

# Helper projecting pillar_ep / sentinel_ep / stake_ep through Step.settle_*

def keep_sp_pe(+s0: R.State, +res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))) == loop_ep(res) : Nat}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      {==}

def keep_ss_se(+s0: R.State, +res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {R.sentinel_ep_of(R.keep(s0, R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep))) == loop_ep(res) : Nat}:
  match res:
    case R.LoopOut{se1, sdeps1, bt1}:
      {==}

def keep_sst_ste(+s0: R.State, +res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +pe: Nat, +se: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat) -> {R.stake_ep_of(R.keep(s0, R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep))) == loop_ep(res) : Nat}:
  match res:
    case R.LoopOut{ste1, stdeps1, bt1}:
      {==}

def keep_sp_indep(+s0: R.State, +res: R.LoopOut, +znn: +List<Nat>, +dels: +List<R.Delegation>, +snaps: +List<R.EpochSnap>, +es: +List<R.Entity>, +terms: +List<R.TermsEntry>, +ce: Nat, +se: Nat, +ste: Nat, +deps: R.Deposits, +pay: +List<Nat>, +sdp: Bool, +st: Bool, +mep: Nat, +target: Nat, eq_ep: {loop_ep(res) == target : Nat}) -> {Bool.and(Nat.is_eq(R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), target), Bool.and(Nat.is_eq(R.sentinel_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), se), Nat.is_eq(R.stake_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), ste))) == True{} : Bool}:
  match res:
    case R.LoopOut{pe1, pdeps1, bt1}:
      %Equal.sym(Nat, pe1, target, eq_ep) : {Bool.and(Nat.is_eq(_, target), Bool.and(Nat.is_eq(se, se), Nat.is_eq(ste, ste))) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_eq(target, target), True{}, nat_eq_refl(target)) : {Bool.and(_, Bool.and(Nat.is_eq(se, se), Nat.is_eq(ste, ste))) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_eq(se, se), True{}, nat_eq_refl(se)) : {Bool.and(_, Nat.is_eq(ste, ste)) == True{} : Bool}
      nat_eq_refl(ste)

# Laws 26, 27, 28, 29: settle never exceeds cur_epoch, spork cap, pre-spork drain, independence

def Laws.settle_pillar_never_exceeds_cur_epoch(s, bb, db, ok):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +s0 = {R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} : R.State}
      +n = R.Settle.count(sdp, mep, pe, ce)
      +res = R.Settle.pillar_loop(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt)
      +eq1 = Equal.trans(Nat, R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), loop_ep(res), Nat.add(pe, n), keep_sp_pe(s0, res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), pillar_loop_ep(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt))
      +le1 = A.le_add_mono(pe, pe, n, Nat.sub(ce, pe), A.le_refl(pe), count_le_due(sdp, mep, pe, ce))
      +le2 = Equal.trans(Bool, Nat.is_le(Nat.add(pe, n), ce), Nat.is_le(Nat.add(pe, n), Nat.add(pe, Nat.sub(ce, pe))), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.add(pe, n), x), ce, Nat.add(pe, Nat.sub(ce, pe)), Equal.sym(Nat, Nat.add(pe, Nat.sub(ce, pe)), ce, add_sub_of_le(pe, ce, ok))), le1)
      Equal.trans(Bool, Nat.is_le(R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), ce), Nat.is_le(Nat.add(pe, n), ce), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, ce), R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), Nat.add(pe, n), eq1), le2)

def Laws.settle_pillar_post_spork_capped(s, bb, db, enf):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +s0 = {R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} : R.State}
      +n = R.Settle.count(sdp, mep, pe, ce)
      +res = R.Settle.pillar_loop(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt)
      +eq1 = Equal.trans(Nat, R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), loop_ep(res), Nat.add(pe, n), keep_sp_pe(s0, res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), pillar_loop_ep(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt))
      +n_eq = Equal.cong(Bool, Nat, x => R.Settle.count(x, mep, pe, ce), sdp, True{}, enf)
      +n_le = Equal.trans(Bool, Nat.is_le(n, mep), Nat.is_le(Nat.min(Nat.sub(ce, pe), mep), mep), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, mep), n, Nat.min(Nat.sub(ce, pe), mep), n_eq), min_le_r(Nat.sub(ce, pe), mep))
      Equal.trans(Bool, Nat.is_le(R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), Nat.add(pe, mep)), Nat.is_le(Nat.add(pe, n), Nat.add(pe, mep)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(pe, mep)), R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), Nat.add(pe, n), eq1), A.le_add_mono(pe, pe, n, mep, A.le_refl(pe), n_le))

def Laws.settle_sentinel_post_spork_capped(s, budget, enf):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +s0 = {R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} : R.State}
      +n = R.Settle.count(sdp, mep, se, ce)
      +res = R.Settle.pool_loop(R.Sentinel{}, n, se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt)
      +eq1 = Equal.trans(Nat, R.sentinel_ep_of(R.keep(s0, R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep))), loop_ep(res), Nat.add(se, n), keep_ss_se(s0, res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep), pool_loop_ep(R.Sentinel{}, n, se, es, budget, R.Deposits.get(R.Sentinel{}, deps), bt))
      +n_eq = Equal.cong(Bool, Nat, x => R.Settle.count(x, mep, se, ce), sdp, True{}, enf)
      +n_le = Equal.trans(Bool, Nat.is_le(n, mep), Nat.is_le(Nat.min(Nat.sub(ce, se), mep), mep), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, mep), n, Nat.min(Nat.sub(ce, se), mep), n_eq), min_le_r(Nat.sub(ce, se), mep))
      Equal.trans(Bool, Nat.is_le(R.sentinel_ep_of(R.keep(s0, R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep))), Nat.add(se, mep)), Nat.is_le(Nat.add(se, n), Nat.add(se, mep)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(se, mep)), R.sentinel_ep_of(R.keep(s0, R.Step.settle_sentinel(res, znn, dels, snaps, es, terms, ce, pe, ste, deps, pay, sdp, st, mep))), Nat.add(se, n), eq1), A.le_add_mono(se, se, n, mep, A.le_refl(se), n_le))

def Laws.settle_stake_post_spork_capped(s, budget, enf):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +s0 = {R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} : R.State}
      +n = R.Settle.count(sdp, mep, ste, ce)
      +res = R.Settle.pool_loop(R.Stake{}, n, ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt)
      +eq1 = Equal.trans(Nat, R.stake_ep_of(R.keep(s0, R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep))), loop_ep(res), Nat.add(ste, n), keep_sst_ste(s0, res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep), pool_loop_ep(R.Stake{}, n, ste, es, budget, R.Deposits.get(R.Stake{}, deps), bt))
      +n_eq = Equal.cong(Bool, Nat, x => R.Settle.count(x, mep, ste, ce), sdp, True{}, enf)
      +n_le = Equal.trans(Bool, Nat.is_le(n, mep), Nat.is_le(Nat.min(Nat.sub(ce, ste), mep), mep), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, mep), n, Nat.min(Nat.sub(ce, ste), mep), n_eq), min_le_r(Nat.sub(ce, ste), mep))
      Equal.trans(Bool, Nat.is_le(R.stake_ep_of(R.keep(s0, R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep))), Nat.add(ste, mep)), Nat.is_le(Nat.add(ste, n), Nat.add(ste, mep)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, Nat.add(ste, mep)), R.stake_ep_of(R.keep(s0, R.Step.settle_stake(res, znn, dels, snaps, es, terms, ce, pe, se, deps, pay, sdp, st, mep))), Nat.add(ste, n), eq1), A.le_add_mono(ste, ste, n, mep, A.le_refl(ste), n_le))

def Laws.settle_pillar_pre_spork_drains_all(s, bb, db, pre, ok):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +s0 = {R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} : R.State}
      +n = R.Settle.count(sdp, mep, pe, ce)
      +res = R.Settle.pillar_loop(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt)
      +eq1 = Equal.trans(Nat, R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), loop_ep(res), Nat.add(pe, n), keep_sp_pe(s0, res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep), pillar_loop_ep(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt))
      +n_eq = Equal.cong(Bool, Nat, x => R.Settle.count(x, mep, pe, ce), sdp, False{}, pre)
      +eq2 = Equal.trans(Nat, Nat.add(pe, n), Nat.add(pe, Nat.sub(ce, pe)), ce, Equal.cong(Nat, Nat, x => Nat.add(pe, x), n, Nat.sub(ce, pe), n_eq), add_sub_of_le(pe, ce, ok))
      Equal.trans(Nat, R.pillar_ep_of(R.keep(s0, R.Step.settle_pillar(res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep))), Nat.add(pe, n), ce, eq1, eq2)

def Laws.settle_pillar_advances_independently(s, bb, db):
  match s:
    case R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep}:
      +s0 = {R.State{znn, dels, snaps, es, terms, ce, pe, se, ste, deps, pay, bt, sdp, st, mep} : R.State}
      +n = R.Settle.count(sdp, mep, pe, ce)
      +res = R.Settle.pillar_loop(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt)
      keep_sp_indep(s0, res, znn, dels, snaps, es, terms, ce, se, ste, deps, pay, sdp, st, mep, Nat.add(pe, n), pillar_loop_ep(n, pe, es, snaps, dels, znn, st, terms, bb, db, R.Deposits.get(R.Pillar{}, deps), bt))

# Law 30: Revocation authorization, active guard, and effect
# ----------------------------------------------------------

def not_updated_skip(+r: R.EntOut, +e: R.Entity) -> {Laws.not_updated(R.Ent.skip(e, r)) == Laws.not_updated(r) : Bool}:
  match r:
    case R.NoEnt{}:
      {==}
    case R.UpdatedEnt{es}:
      {==}

def or_pick_ent(+hit: Bool, +a: Bool, +b: Bool, +here: R.EntOut, +rest: R.EntOut, e1: {Bool.or(a, Laws.not_updated(here)) == True{} : Bool}, e2: {Bool.or(b, Laws.not_updated(rest)) == True{} : Bool}) -> {Bool.or(Bool.pick(Bool, hit, a, b), Laws.not_updated(R.Ent.pick(hit, here, rest))) == True{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def rev_owner_here(+same: Bool, +act: Bool, +e: R.Entity, +t: +List<R.Entity>) -> {Bool.or(same, Laws.not_updated(R.Ent.here(Bool.and(same, act), e, t))) == True{} : Bool}:
  match same:
    case True{}:
      {==}
    case False{}:
      {==}

def Laws.revoke_only_by_owner(es, want, caller, ce):
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      +e_old = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      +e_rev = {R.Entity{id, role, owner, False{}, Some{ce}, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      +ih = Laws.revoke_only_by_owner(t, want, caller, ce)
      +rest_ok = Equal.trans(Bool, Bool.or(Laws.entity_owned_by(t, want, caller), Laws.not_updated(R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce)))), Bool.or(Laws.entity_owned_by(t, want, caller), Laws.not_updated(R.Entities.revoke(t, want, caller, ce))), True{}, Equal.cong(Bool, Bool, x => Bool.or(Laws.entity_owned_by(t, want, caller), x), Laws.not_updated(R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce))), Laws.not_updated(R.Entities.revoke(t, want, caller, ce)), not_updated_skip(R.Entities.revoke(t, want, caller, ce), e_old)), ih)
      or_pick_ent(Nat.is_eq(id, want), Nat.is_eq(caller, owner), Laws.entity_owned_by(t, want, caller), R.Ent.here(Bool.and(Nat.is_eq(caller, owner), active), e_rev, t), R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce)), rev_owner_here(Nat.is_eq(caller, owner), active, e_rev, t), rest_ok)

def rev_active_here(+same: Bool, +act: Bool, +e: R.Entity, +t: +List<R.Entity>) -> {Bool.or(act, Laws.not_updated(R.Ent.here(Bool.and(same, act), e, t))) == True{} : Bool}:
  match same act:
    case _ True{}:
      {==}
    case False{} False{}:
      {==}
    case True{} False{}:
      {==}

def Laws.revoke_only_when_active(es, want, caller, ce):
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      +e_old = {R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      +e_rev = {R.Entity{id, role, owner, False{}, Some{ce}, eligible, weight, expected, asecs, edur, gb, gd} : R.Entity}
      +ih = Laws.revoke_only_when_active(t, want, caller, ce)
      +rest_ok = Equal.trans(Bool, Bool.or(Laws.entity_active(t, want), Laws.not_updated(R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce)))), Bool.or(Laws.entity_active(t, want), Laws.not_updated(R.Entities.revoke(t, want, caller, ce))), True{}, Equal.cong(Bool, Bool, x => Bool.or(Laws.entity_active(t, want), x), Laws.not_updated(R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce))), Laws.not_updated(R.Entities.revoke(t, want, caller, ce)), not_updated_skip(R.Entities.revoke(t, want, caller, ce), e_old)), ih)
      or_pick_ent(Nat.is_eq(id, want), active, Laws.entity_active(t, want), R.Ent.here(Bool.and(Nat.is_eq(caller, owner), active), e_rev, t), R.Ent.skip(e_old, R.Entities.revoke(t, want, caller, ce)), rev_active_here(Nat.is_eq(caller, owner), active, e_rev, t), rest_ok)

def active_after_here(+ok: Bool, +id: Nat, +role: R.Role, +owner: Nat, +ce: Nat, +eligible: Bool, +weight: Nat, +expected: Nat, +asecs: Nat, +edur: Nat, +gb: Nat, +gd: Nat, +t: +List<R.Entity>, +want: Nat, hit: {Nat.is_eq(id, want) == True{} : Bool}) -> {Laws.active_after_revoke(R.Ent.here(ok, R.Entity{id, role, owner, False{}, Some{ce}, eligible, weight, expected, asecs, edur, gb, gd}, t), want) == False{} : Bool}:
  match ok:
    case False{}:
      {==}
    case True{}:
      %Equal.sym(Bool, Nat.is_eq(id, want), True{}, hit) : {Bool.pick(Bool, _, False{}, Laws.entity_active(t, want)) == False{} : Bool}
      {==}

def active_after_skip(+r: R.EntOut, +id: Nat, +role: R.Role, +owner: Nat, +active: Bool, +rev_ep: Maybe<&2, Nat>, +eligible: Bool, +weight: Nat, +expected: Nat, +asecs: Nat, +edur: Nat, +gb: Nat, +gd: Nat, +want: Nat, miss: {Nat.is_eq(id, want) == False{} : Bool}, ih: {Laws.active_after_revoke(r, want) == False{} : Bool}) -> {Laws.active_after_revoke(R.Ent.skip(R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, r), want) == False{} : Bool}:
  match r:
    case R.NoEnt{}:
      {==}
    case R.UpdatedEnt{es}:
      %Equal.sym(Bool, Nat.is_eq(id, want), False{}, miss) : {Bool.pick(Bool, _, active, Laws.entity_active(es, want)) == False{} : Bool}
      ih

def active_after_branch(+hit: Bool, +id: Nat, +role: R.Role, +owner: Nat, +active: Bool, +rev_ep: Maybe<&2, Nat>, +eligible: Bool, +weight: Nat, +expected: Nat, +asecs: Nat, +edur: Nat, +gb: Nat, +gd: Nat, +t: +List<R.Entity>, +want: Nat, +caller: Nat, +ce: Nat, eq: {Nat.is_eq(id, want) == hit : Bool}, ih: {Laws.active_after_revoke(R.Entities.revoke(t, want, caller, ce), want) == False{} : Bool}) -> {Laws.active_after_revoke(R.Ent.pick(hit, R.Ent.here(Bool.and(Nat.is_eq(caller, owner), active), R.Entity{id, role, owner, False{}, Some{ce}, eligible, weight, expected, asecs, edur, gb, gd}, t), R.Ent.skip(R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, R.Entities.revoke(t, want, caller, ce))), want) == False{} : Bool}:
  match hit:
    case True{}:
      active_after_here(Bool.and(Nat.is_eq(caller, owner), active), id, role, owner, ce, eligible, weight, expected, asecs, edur, gb, gd, t, want, eq)
    case False{}:
      active_after_skip(R.Entities.revoke(t, want, caller, ce), id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd, want, eq, ih)

def Laws.revoke_sets_inactive(es, want, caller, ce):
  match es:
    case Nil{}:
      {==}
    case Con{R.Entity{id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd}, t}:
      active_after_branch(Nat.is_eq(id, want), id, role, owner, active, rev_ep, eligible, weight, expected, asecs, edur, gb, gd, t, want, caller, ce, {==}, Laws.revoke_sets_inactive(t, want, caller, ce))

# Laws 31, 32, 33, 34: Snapshot, EpochRewardTermsSpork, produced/expected, and lifecycle stories
# ----------------------------------------------------------------------------------------------

def Laws.settle_uses_epoch_snapshot():
  {==}

def Laws.epoch_reward_terms_protects_unsettled_epoch():
  {==}

def Laws.pillar_produced_expected_factor_story():
  {==}

def Laws.epoch_lifecycle_story():
  {==}
