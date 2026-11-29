import Base
import ../ledger/nat.bend as N
import ../ledger/ledger.bend as L
import ../ledger/PROOF.bend as LP
import ./arith.bend as A
import ./plasma.bend as P
import ./LAWS.bend as Laws

# Proofs of all 54 laws in plasma/LAWS.bend.

# Local helper lemmas
# -------------------

def nat_pred(x: Nat) -> Nat:
  match x:
    case 0n:
      0n
    case 1n+p:
      p

def nat_eq_refl(+a: Nat) -> {Nat.is_eq(a, a) == True{} : Bool}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      nat_eq_refl(ap)

law add_cancel_r:
  for +a: Nat
  for +b: Nat
  for +c: Nat
  for e: {Nat.add(a, c) == Nat.add(b, c) : Nat}
  {a == b : Nat}

def add_cancel_r(a, b, c, e):
  match c:
    case 0n:
      Equal.trans(Nat, a, Nat.add(a, 0n), b, Equal.sym(Nat, Nat.add(a, 0n), a, N.add_zero(a)), Equal.trans(Nat, Nat.add(a, 0n), Nat.add(b, 0n), b, e, N.add_zero(b)))
    case 1n+cp:
      +e1 = Equal.trans(Nat, 1n+Nat.add(a, cp), Nat.add(a, 1n+cp), 1n+Nat.add(b, cp), Equal.sym(Nat, Nat.add(a, 1n+cp), 1n+Nat.add(a, cp), N.add_succ(a, cp)), Equal.trans(Nat, Nat.add(a, 1n+cp), Nat.add(b, 1n+cp), 1n+Nat.add(b, cp), e, N.add_succ(b, cp)))
      add_cancel_r(a, b, cp, Equal.cong(Nat, Nat, nat_pred, 1n+Nat.add(a, cp), 1n+Nat.add(b, cp), e1))

law div_zero_l:
  for +b: Nat
  {Nat.div(0n, b) == 0n : Nat}

def div_zero_l(b):
  match b:
    case 0n:
      {==}
    case 1n+bp:
      {==}

law add_sub_cancel:
  for +a: Nat
  for +b: Nat
  for le: {Nat.is_le(b, a) == True{} : Bool}
  {Nat.add(b, Nat.sub(a, b)) == a : Nat}

def add_sub_cancel(a, b, le):
  match a b:
    case _ 0n:
      A.sub_zero(a)
    case 0n 1n+bp:
      Empty.absurd({1n+Nat.add(bp, 0n) == 0n : Nat}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      %add_sub_cancel(ap, bp, le) : {1n+Nat.add(bp, Nat.sub(ap, bp)) == 1n+_ : Nat}
      {==}

def min_le_l(+a: Nat, +b: Nat) -> {Nat.is_le(Nat.min(a, b), a) == True{} : Bool}:
  match a b:
    case 0n _:
      {==}
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      min_le_l(ap, bp)

def min_le_r(+a: Nat, +b: Nat) -> {Nat.is_le(Nat.min(a, b), b) == True{} : Bool}:
  match a b:
    case 0n _:
      A.le_zero(b)
    case 1n+ap 0n:
      {==}
    case 1n+ap 1n+bp:
      min_le_r(ap, bp)

def gt_le_false_go(+ok: Bool, +x: Nat, +m: Nat, +b: Nat, gt: {Nat.is_gt(x, b) == True{} : Bool}, le: {Nat.is_le(m, b) == True{} : Bool}, eq: {Nat.is_le(x, m) == ok : Bool}) -> {ok == False{} : Bool}:
  match ok:
    case False{}:
      {==}
    case True{}:
      +x_le_b = A.le_trans(x, m, b, eq, le)
      +x_le_b_f = A.gt_to_le_false(x, b, gt)
      +contra = Equal.trans(Bool, True{}, Nat.is_le(x, b), False{}, Equal.sym(Bool, Nat.is_le(x, b), True{}, x_le_b), x_le_b_f)
      Empty.absurd({True{} == False{} : Bool}, A.true_is_not_false(contra))

def gt_le_false_of_le(+x: Nat, +m: Nat, +b: Nat, gt: {Nat.is_gt(x, b) == True{} : Bool}, le: {Nat.is_le(m, b) == True{} : Bool}) -> {Nat.is_le(x, m) == False{} : Bool}:
  gt_le_false_go(Nat.is_le(x, m), x, m, b, gt, le, {==})

def and_true_r(+a: Bool, +b: Bool, e: {Bool.and(a, b) == True{} : Bool}) -> {b == True{} : Bool}:
  match a:
    case False{}:
      Empty.absurd({b == True{} : Bool}, N.false_is_not_true(e))
    case True{}:
      e

def height_gt_1_mono(+h1: Nat, +h2: Nat, gt1: {Nat.is_gt(h1, 1n) == True{} : Bool}, ge: {Nat.is_ge(h2, h1) == True{} : Bool}) -> {Nat.is_gt(h2, 1n) == True{} : Bool}:
  match h1:
    case 0n:
      Empty.absurd({Nat.is_gt(h2, 1n) == True{} : Bool}, N.false_is_not_true(gt1))
    case 1n:
      Empty.absurd({Nat.is_gt(h2, 1n) == True{} : Bool}, N.false_is_not_true(gt1))
    case 2n+h1p:
      match h2:
        case 0n:
          Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(ge))
        case 1n:
          Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(ge))
        case 2n+h2p:
          {==}

# Rearrangement: (a + b) + (c + d) == (a + c) + (b + d).
def add4_rearr(+a: Nat, +b: Nat, +c: Nat, +d: Nat) -> {Nat.add(Nat.add(a, b), Nat.add(c, d)) == Nat.add(Nat.add(a, c), Nat.add(b, d)) : Nat}:
  +m1 = N.add_assoc(a, b, Nat.add(c, d))
  +m2 = Equal.cong(Nat, Nat, x => Nat.add(a, x), Nat.add(b, Nat.add(c, d)), Nat.add(c, Nat.add(b, d)), Equal.trans(Nat, Nat.add(b, Nat.add(c, d)), Nat.add(Nat.add(b, c), d), Nat.add(c, Nat.add(b, d)), Equal.sym(Nat, Nat.add(Nat.add(b, c), d), Nat.add(b, Nat.add(c, d)), N.add_assoc(b, c, d)), Equal.trans(Nat, Nat.add(Nat.add(b, c), d), Nat.add(Nat.add(c, b), d), Nat.add(c, Nat.add(b, d)), Equal.cong(Nat, Nat, x => Nat.add(x, d), Nat.add(b, c), Nat.add(c, b), N.add_comm(b, c)), N.add_assoc(c, b, d))))
  +m3 = Equal.sym(Nat, Nat.add(Nat.add(a, c), Nat.add(b, d)), Nat.add(a, Nat.add(c, Nat.add(b, d))), N.add_assoc(a, c, Nat.add(b, d)))
  Equal.trans(Nat, Nat.add(Nat.add(a, b), Nat.add(c, d)), Nat.add(a, Nat.add(b, Nat.add(c, d))), Nat.add(Nat.add(a, c), Nat.add(b, d)), m1, Equal.trans(Nat, Nat.add(a, Nat.add(b, Nat.add(c, d))), Nat.add(a, Nat.add(c, Nat.add(b, d))), Nat.add(Nat.add(a, c), Nat.add(b, d)), m2, m3))

# Law 1: qsr_conserved
# --------------------

def cancel_held(+c: P.Cancelled, +old: Nat) -> Nat:
  match c:
    case P.NotFound{}:
      old
    case P.Removed{owner, ben, amount, fs}:
      Nat.add(P.Fusions.held(fs), amount)

def cancel_pick_held(+hit: Bool, +here: P.Cancelled, +rest: P.Cancelled, +old: Nat, e1: {cancel_held(here, old) == old : Nat}, e2: {cancel_held(rest, old) == old : Nat}) -> {cancel_held(P.Fusions.pick(hit, here, rest), old) == old : Nat}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def cancel_skip_held(+c: P.Cancelled, +id: Nat, +owner: Nat, +ben: Nat, +amount: Nat, +expiry: Nat, +ht: Nat, e: {cancel_held(c, ht) == ht : Nat}) -> {cancel_held(P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, c), Nat.add(ht, amount)) == Nat.add(ht, amount) : Nat}:
  match c:
    case P.NotFound{}:
      {==}
    case P.Removed{o, b, amt, fs}:
      %e : {Nat.add(Nat.add(P.Fusions.held(fs), amount), amt) == Nat.add(_, amount) : Nat}
      N.add_swap(P.Fusions.held(fs), amount, amt)

def cancel_here_held(+ok: Bool, +owner: Nat, +ben: Nat, +amount: Nat, +t: +List<P.Fusion>) -> {cancel_held(P.Fusions.here(ok, owner, ben, amount, t), Nat.add(P.Fusions.held(t), amount)) == Nat.add(P.Fusions.held(t), amount) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

law cancel_held_exact:
  for +fs: +List<P.Fusion>
  for +want: Nat
  for +from: Nat
  for +height: Nat
  {cancel_held(P.Fusions.cancel(fs, want, from, height), P.Fusions.held(fs)) == P.Fusions.held(fs) : Nat}

def cancel_held_exact(fs, want, from, height):
  match fs:
    case Nil{}:
      {==}
    case Con{P.Fusion{id, owner, ben, amount, expiry}, t}:
      cancel_pick_held(Nat.is_eq(id, want), P.Fusions.here(P.Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t), P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height)), Nat.add(P.Fusions.held(t), amount), cancel_here_held(P.Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t), cancel_skip_held(P.Fusions.cancel(t, want, from, height), id, owner, ben, amount, expiry, P.Fusions.held(t), cancel_held_exact(t, want, from, height)))

def qsr_of(o: P.Out, old: Nat) -> Nat:
  match o:
    case P.Refused{}:
      old
    case P.Accepted{state}:
      P.total_qsr(state)

def fuse_pay_qsr(+m: Maybe<&2, +List<Nat>>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat, +sb: Nat, e: {LP.sum_after(m, amount, sb) == sb : Nat}) -> {qsr_of(P.Step.fuse.pay(m, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), Nat.add(sb, P.Fusions.held(fusions))) == Nat.add(sb, P.Fusions.held(fusions)) : Nat}:
  match m:
    case None{}:
      {==}
    case Some{bals}:
      %e : {Nat.add(L.Bal.sum(bals), Nat.add(P.Fusions.held(fusions), amount)) == Nat.add(_, P.Fusions.held(fusions)) : Nat}
      %N.add_swap(L.Bal.sum(bals), P.Fusions.held(fusions), amount) : {Nat.add(L.Bal.sum(bals), Nat.add(P.Fusions.held(fusions), amount)) == _ : Nat}
      Equal.sym(Nat, Nat.add(Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions)), amount), Nat.add(L.Bal.sum(bals), Nat.add(P.Fusions.held(fusions), amount)), N.add_assoc(L.Bal.sum(bals), P.Fusions.held(fusions), amount))

def fuse_qsr(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> {qsr_of(P.Step.fuse(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions))) == Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions)) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      fuse_pay_qsr(L.Bal.debit(from, bals, amount), fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry, L.Bal.sum(bals), LP.debit_exact(from, bals, amount))

def cancel_debit_qsr(+m: Maybe<&2, +List<Nat>>, +bals: +List<Nat>, +used: +List<Nat>, +fs: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +owner: Nat, +amount: Nat, +old_held: Nat, e: {Nat.add(P.Fusions.held(fs), amount) == old_held : Nat}) -> {qsr_of(P.Step.cancel.debit(m, bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount), Nat.add(L.Bal.sum(bals), old_held)) == Nat.add(L.Bal.sum(bals), old_held) : Nat}:
  match m:
    case None{}:
      {==}
    case Some{fused}:
      %e : {Nat.add(L.Bal.sum(L.Bal.credit(owner, bals, amount)), P.Fusions.held(fs)) == Nat.add(L.Bal.sum(bals), _) : Nat}
      %Equal.sym(Nat, L.Bal.sum(L.Bal.credit(owner, bals, amount)), Nat.add(L.Bal.sum(bals), amount), LP.credit_sum(owner, bals, amount)) : {Nat.add(_, P.Fusions.held(fs)) == Nat.add(L.Bal.sum(bals), Nat.add(P.Fusions.held(fs), amount)) : Nat}
      %N.add_swap(L.Bal.sum(bals), P.Fusions.held(fs), amount) : {_ == Nat.add(L.Bal.sum(bals), Nat.add(P.Fusions.held(fs), amount)) : Nat}
      N.add_assoc(L.Bal.sum(bals), P.Fusions.held(fs), amount)

def cancel_qsr(+c: P.Cancelled, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +old_held: Nat, e: {cancel_held(c, old_held) == old_held : Nat}) -> {qsr_of(P.Step.cancel(c, bals, fused, used, pending, height, next, spork, prices, mf, mp, params), Nat.add(L.Bal.sum(bals), old_held)) == Nat.add(L.Bal.sum(bals), old_held) : Nat}:
  match c:
    case P.NotFound{}:
      {==}
    case P.Removed{owner, ben, amount, fs}:
      cancel_debit_qsr(L.Bal.debit(ben, fused, amount), bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount, old_held, e)

def submit_go_qsr(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat) -> {qsr_of(P.Step.submit.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest), Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions))) == Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions)) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def confirm_go_qsr(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {qsr_of(P.Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params), Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions))) == Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions)) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def activate_qsr(+m: Maybe<&2, P.Spork>, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {qsr_of(P.Step.activate(m, bals, fused, used, fusions, pending, height, next, prices, mf, mp, params), Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions))) == Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions)) : Nat}:
  match m:
    case None{}:
      {==}
    case Some{sp}:
      {==}

def tick_finish_qsr(+sel: P.Selected, +enforced: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +fusions: +List<P.Fusion>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +params: P.Params, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat) -> {qsr_of(P.Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, params, ft, pt, pct, denom), Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions))) == Nat.add(L.Bal.sum(bals), P.Fusions.held(fusions)) : Nat}:
  match sel:
    case P.Selected{kept, u1, mf1, mp1}:
      {==}

law step_qsr_exact:
  for +s: P.State
  for +a: P.Action
  {qsr_of(P.step(s, a), P.total_qsr(s)) == P.total_qsr(s) : Nat}

def step_qsr_exact(s, a):
  match s a:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Fuse{from, ben, amount}:
      fuse_qsr(P.Fuse.amount_ok(amount, fuse_min, fuse_unit), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry))
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} P.CancelFuse{from, id}:
      cancel_qsr(P.Fusions.cancel(fusions, id, from, height), bals, fused, used, pending, height, next, spork, prices, mf, mp, params, P.Fusions.held(fusions), cancel_held_exact(fusions, id, from, height))
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Submit{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base)))))
      submit_go_qsr(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Confirm{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))))))))
      confirm_go_qsr(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.ActivateSpork{caller}:
      activate_qsr(P.Spork.activate(spork, caller, admin, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Tick{}:
      +enforced = P.Spork.enforced(spork, height)
      +sel = P.Select.blocks(enforced, pending, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)
      tick_finish_qsr(sel, enforced, bals, fused, fusions, height, next, spork, prices, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ft, pt, pct, denom)

def keep_qsr(+s: P.State, +o: P.Out) -> {P.total_qsr(P.keep(s, o)) == qsr_of(o, P.total_qsr(s)) : Nat}:
  match o:
    case P.Refused{}:
      {==}
    case P.Accepted{state}:
      {==}

def apply_qsr_exact(+s: P.State, +a: P.Action) -> {P.total_qsr(P.apply(s, a)) == P.total_qsr(s) : Nat}:
  Equal.trans(Nat, P.total_qsr(P.apply(s, a)), qsr_of(P.step(s, a), P.total_qsr(s)), P.total_qsr(s), keep_qsr(s, P.step(s, a)), step_qsr_exact(s, a))

def Laws.qsr_conserved(as, s):
  match as:
    case Nil{}:
      {==}
    case Con{a, t}:
      Equal.trans(Nat, P.total_qsr(P.run(t, P.apply(s, a))), P.total_qsr(P.apply(s, a)), P.total_qsr(s), Laws.qsr_conserved(t, P.apply(s, a)), apply_qsr_exact(s, a))

# Law 2: fusion_plasma_balance_conserved
# --------------------------------------

def qpf_of(o: P.Out, old: Nat) -> Nat:
  match o:
    case P.Refused{}:
      old
    case P.Accepted{state}:
      Laws.qsr_plus_fused(state)

def fuse_pay_qpf(+m: Maybe<&2, +List<Nat>>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat, +sb: Nat, e: {LP.sum_after(m, amount, sb) == sb : Nat}) -> {qpf_of(P.Step.fuse.pay(m, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), Nat.add(sb, L.Bal.sum(fused))) == Nat.add(sb, L.Bal.sum(fused)) : Nat}:
  match m:
    case None{}:
      {==}
    case Some{bals}:
      %e : {Nat.add(L.Bal.sum(bals), L.Bal.sum(L.Bal.credit(ben, fused, amount))) == Nat.add(_, L.Bal.sum(fused)) : Nat}
      %Equal.sym(Nat, L.Bal.sum(L.Bal.credit(ben, fused, amount)), Nat.add(L.Bal.sum(fused), amount), LP.credit_sum(ben, fused, amount)) : {Nat.add(L.Bal.sum(bals), _) == Nat.add(Nat.add(L.Bal.sum(bals), amount), L.Bal.sum(fused)) : Nat}
      %N.add_swap(L.Bal.sum(bals), L.Bal.sum(fused), amount) : {Nat.add(L.Bal.sum(bals), Nat.add(L.Bal.sum(fused), amount)) == _ : Nat}
      Equal.sym(Nat, Nat.add(Nat.add(L.Bal.sum(bals), L.Bal.sum(fused)), amount), Nat.add(L.Bal.sum(bals), Nat.add(L.Bal.sum(fused), amount)), N.add_assoc(L.Bal.sum(bals), L.Bal.sum(fused), amount))

def fuse_qpf(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> {qpf_of(P.Step.fuse(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))) == Nat.add(L.Bal.sum(bals), L.Bal.sum(fused)) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      fuse_pay_qpf(L.Bal.debit(from, bals, amount), fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry, L.Bal.sum(bals), LP.debit_exact(from, bals, amount))

def cancel_debit_qpf(+m: Maybe<&2, +List<Nat>>, +bals: +List<Nat>, +used: +List<Nat>, +fs: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +owner: Nat, +amount: Nat, +sf: Nat, e: {LP.sum_after(m, amount, sf) == sf : Nat}) -> {qpf_of(P.Step.cancel.debit(m, bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount), Nat.add(L.Bal.sum(bals), sf)) == Nat.add(L.Bal.sum(bals), sf) : Nat}:
  match m:
    case None{}:
      {==}
    case Some{fused}:
      %e : {Nat.add(L.Bal.sum(L.Bal.credit(owner, bals, amount)), L.Bal.sum(fused)) == Nat.add(L.Bal.sum(bals), _) : Nat}
      %Equal.sym(Nat, L.Bal.sum(L.Bal.credit(owner, bals, amount)), Nat.add(L.Bal.sum(bals), amount), LP.credit_sum(owner, bals, amount)) : {Nat.add(_, L.Bal.sum(fused)) == Nat.add(L.Bal.sum(bals), Nat.add(L.Bal.sum(fused), amount)) : Nat}
      %N.add_swap(L.Bal.sum(bals), L.Bal.sum(fused), amount) : {_ == Nat.add(L.Bal.sum(bals), Nat.add(L.Bal.sum(fused), amount)) : Nat}
      N.add_assoc(L.Bal.sum(bals), L.Bal.sum(fused), amount)

def cancel_qpf(+c: P.Cancelled, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {qpf_of(P.Step.cancel(c, bals, fused, used, pending, height, next, spork, prices, mf, mp, params), Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))) == Nat.add(L.Bal.sum(bals), L.Bal.sum(fused)) : Nat}:
  match c:
    case P.NotFound{}:
      {==}
    case P.Removed{owner, ben, amount, fs}:
      cancel_debit_qpf(L.Bal.debit(ben, fused, amount), bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount, L.Bal.sum(fused), LP.debit_exact(ben, fused, amount))

def submit_go_qpf(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat) -> {qpf_of(P.Step.submit.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest), Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))) == Nat.add(L.Bal.sum(bals), L.Bal.sum(fused)) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def confirm_go_qpf(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {qpf_of(P.Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params), Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))) == Nat.add(L.Bal.sum(bals), L.Bal.sum(fused)) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def activate_qpf(+m: Maybe<&2, P.Spork>, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {qpf_of(P.Step.activate(m, bals, fused, used, fusions, pending, height, next, prices, mf, mp, params), Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))) == Nat.add(L.Bal.sum(bals), L.Bal.sum(fused)) : Nat}:
  match m:
    case None{}:
      {==}
    case Some{sp}:
      {==}

def tick_finish_qpf(+sel: P.Selected, +enforced: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +fusions: +List<P.Fusion>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +params: P.Params, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat) -> {qpf_of(P.Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, params, ft, pt, pct, denom), Nat.add(L.Bal.sum(bals), L.Bal.sum(fused))) == Nat.add(L.Bal.sum(bals), L.Bal.sum(fused)) : Nat}:
  match sel:
    case P.Selected{kept, u1, mf1, mp1}:
      {==}

law step_qpf_exact:
  for +s: P.State
  for +a: P.Action
  {qpf_of(P.step(s, a), Laws.qsr_plus_fused(s)) == Laws.qsr_plus_fused(s) : Nat}

def step_qpf_exact(s, a):
  match s a:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Fuse{from, ben, amount}:
      fuse_qpf(P.Fuse.amount_ok(amount, fuse_min, fuse_unit), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry))
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} P.CancelFuse{from, id}:
      cancel_qpf(P.Fusions.cancel(fusions, id, from, height), bals, fused, used, pending, height, next, spork, prices, mf, mp, params)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Submit{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base)))))
      submit_go_qpf(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Confirm{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))))))))
      confirm_go_qpf(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.ActivateSpork{caller}:
      activate_qpf(P.Spork.activate(spork, caller, admin, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Tick{}:
      +enforced = P.Spork.enforced(spork, height)
      +sel = P.Select.blocks(enforced, pending, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)
      tick_finish_qpf(sel, enforced, bals, fused, fusions, height, next, spork, prices, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ft, pt, pct, denom)

def keep_qpf(+s: P.State, +o: P.Out) -> {Laws.qsr_plus_fused(P.keep(s, o)) == qpf_of(o, Laws.qsr_plus_fused(s)) : Nat}:
  match o:
    case P.Refused{}:
      {==}
    case P.Accepted{state}:
      {==}

def apply_qpf_exact(+s: P.State, +a: P.Action) -> {Laws.qsr_plus_fused(P.apply(s, a)) == Laws.qsr_plus_fused(s) : Nat}:
  Equal.trans(Nat, Laws.qsr_plus_fused(P.apply(s, a)), qpf_of(P.step(s, a), Laws.qsr_plus_fused(s)), Laws.qsr_plus_fused(s), keep_qpf(s, P.step(s, a)), step_qpf_exact(s, a))

def Laws.fusion_plasma_balance_conserved(as, s):
  match as:
    case Nil{}:
      {==}
    case Con{a, t}:
      Equal.trans(Nat, Laws.qsr_plus_fused(P.run(t, P.apply(s, a))), Laws.qsr_plus_fused(P.apply(s, a)), Laws.qsr_plus_fused(s), Laws.fusion_plasma_balance_conserved(t, P.apply(s, a)), apply_qpf_exact(s, a))

# Law 3: fused_equals_locked_preserved
# ------------------------------------

def bals_sum(+s: P.State) -> Nat:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      L.Bal.sum(bals)

def qpf_decomp(+s: P.State) -> {Laws.qsr_plus_fused(s) == Nat.add(P.total_fused(s), bals_sum(s)) : Nat}:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      N.add_comm(L.Bal.sum(bals), L.Bal.sum(fused))

def qsr_decomp(+s: P.State) -> {P.total_qsr(s) == Nat.add(P.total_locked(s), bals_sum(s)) : Nat}:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      N.add_comm(L.Bal.sum(bals), P.Fusions.held(fusions))

def Laws.fused_equals_locked_preserved(as, s, eq):
  +s1 = P.run(as, s)
  +h1 = Equal.trans(Nat, Nat.add(P.total_fused(s1), bals_sum(s1)), Laws.qsr_plus_fused(s1), Laws.qsr_plus_fused(s), Equal.sym(Nat, Laws.qsr_plus_fused(s1), Nat.add(P.total_fused(s1), bals_sum(s1)), qpf_decomp(s1)), Laws.fusion_plasma_balance_conserved(as, s))
  +h2 = Equal.trans(Nat, Laws.qsr_plus_fused(s), Nat.add(P.total_fused(s), bals_sum(s)), Nat.add(P.total_locked(s), bals_sum(s)), qpf_decomp(s), Equal.cong(Nat, Nat, x => Nat.add(x, bals_sum(s)), P.total_fused(s), P.total_locked(s), eq))
  +h3 = Equal.trans(Nat, Nat.add(P.total_locked(s), bals_sum(s)), P.total_qsr(s), P.total_qsr(s1), Equal.sym(Nat, P.total_qsr(s), Nat.add(P.total_locked(s), bals_sum(s)), qsr_decomp(s)), Equal.sym(Nat, P.total_qsr(s1), P.total_qsr(s), Laws.qsr_conserved(as, s)))
  +h4 = Equal.trans(Nat, P.total_qsr(s1), Nat.add(P.total_locked(s1), bals_sum(s1)), Nat.add(P.total_locked(s1), bals_sum(s1)), qsr_decomp(s1), {==})
  add_cancel_r(P.total_fused(s1), P.total_locked(s1), bals_sum(s1), Equal.trans(Nat, Nat.add(P.total_fused(s1), bals_sum(s1)), Laws.qsr_plus_fused(s), Nat.add(P.total_locked(s1), bals_sum(s1)), h1, Equal.trans(Nat, Laws.qsr_plus_fused(s), Nat.add(P.total_locked(s), bals_sum(s)), Nat.add(P.total_locked(s1), bals_sum(s1)), h2, Equal.trans(Nat, Nat.add(P.total_locked(s), bals_sum(s)), P.total_qsr(s1), Nat.add(P.total_locked(s1), bals_sum(s1)), h3, h4))))

# Law 4: cancel_refuse_no_amplification
# -------------------------------------

def Laws.cancel_refuse_no_amplification():
  {==}

# Conjunct-collapse helpers
# -------------------------

def and4_false_2(+a: Bool, +b: Bool, +c: Bool, +d: Bool, h: {b == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, d))) == False{} : Bool}:
  %Equal.sym(Bool, b, False{}, h) : {Bool.and(a, Bool.and(_, Bool.and(c, d))) == False{} : Bool}
  A.and_false_r(a)

def and4_false_4(+a: Bool, +b: Bool, +c: Bool, +d: Bool, h: {d == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, d))) == False{} : Bool}:
  %Equal.sym(Bool, d, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(c, _))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(c, False{}), False{}, A.and_false_r(c)) : {Bool.and(a, Bool.and(b, _)) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and5_false_2(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, h: {b == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, e)))) == False{} : Bool}:
  %Equal.sym(Bool, b, False{}, h) : {Bool.and(a, Bool.and(_, Bool.and(c, Bool.and(d, e)))) == False{} : Bool}
  A.and_false_r(a)

def and5_false_3(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, h: {c == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, e)))) == False{} : Bool}:
  %Equal.sym(Bool, c, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(_, Bool.and(d, e)))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and5_false_4(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, h: {d == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, e)))) == False{} : Bool}:
  %Equal.sym(Bool, d, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(_, e)))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(c, False{}), False{}, A.and_false_r(c)) : {Bool.and(a, Bool.and(b, _)) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and5_false_5(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, h: {e == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, e)))) == False{} : Bool}:
  %Equal.sym(Bool, e, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, _)))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(d, False{}), False{}, A.and_false_r(d)) : {Bool.and(a, Bool.and(b, Bool.and(c, _))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(c, False{}), False{}, A.and_false_r(c)) : {Bool.and(a, Bool.and(b, _)) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and7_false_2(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +g: Bool, h: {b == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}:
  %Equal.sym(Bool, b, False{}, h) : {Bool.and(a, Bool.and(_, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}
  A.and_false_r(a)

def and7_false_3(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +g: Bool, h: {c == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}:
  %Equal.sym(Bool, c, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(_, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and7_false_4(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +g: Bool, h: {d == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}:
  %Equal.sym(Bool, d, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(_, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(c, False{}), False{}, A.and_false_r(c)) : {Bool.and(a, Bool.and(b, _)) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and7_false_5(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +g: Bool, h: {e == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}:
  %Equal.sym(Bool, e, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(_, Bool.and(f, g)))))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(d, False{}), False{}, A.and_false_r(d)) : {Bool.and(a, Bool.and(b, Bool.and(c, _))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(c, False{}), False{}, A.and_false_r(c)) : {Bool.and(a, Bool.and(b, _)) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and7_false_6(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +g: Bool, h: {f == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}:
  %Equal.sym(Bool, f, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(_, g)))))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(e, False{}), False{}, A.and_false_r(e)) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, _)))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(d, False{}), False{}, A.and_false_r(d)) : {Bool.and(a, Bool.and(b, Bool.and(c, _))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(c, False{}), False{}, A.and_false_r(c)) : {Bool.and(a, Bool.and(b, _)) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def and7_false_7(+a: Bool, +b: Bool, +c: Bool, +d: Bool, +e: Bool, +f: Bool, +g: Bool, h: {g == False{} : Bool}) -> {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, g)))))) == False{} : Bool}:
  %Equal.sym(Bool, g, False{}, h) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, Bool.and(f, _)))))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(f, False{}), False{}, A.and_false_r(f)) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, Bool.and(e, _))))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(e, False{}), False{}, A.and_false_r(e)) : {Bool.and(a, Bool.and(b, Bool.and(c, Bool.and(d, _)))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(d, False{}), False{}, A.and_false_r(d)) : {Bool.and(a, Bool.and(b, Bool.and(c, _))) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(c, False{}), False{}, A.and_false_r(c)) : {Bool.and(a, Bool.and(b, _)) == False{} : Bool}
  %Equal.sym(Bool, Bool.and(b, False{}), False{}, A.and_false_r(b)) : {Bool.and(a, _) == False{} : Bool}
  A.and_false_r(a)

def submit_refused_of_false(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat, e: {ok == False{} : Bool}) -> {P.Step.submit.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest) == P.Refused{} : P.Out}:
  %Equal.sym(Bool, ok, False{}, e) : {P.Step.submit.go(_, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest) == P.Refused{} : P.Out}
  {==}

def confirm_refused_of_false(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, e: {ok == False{} : Bool}) -> {P.Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params) == P.Refused{} : P.Out}:
  %Equal.sym(Bool, ok, False{}, e) : {P.Step.confirm.go(_, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params) == P.Refused{} : P.Out}
  {==}

# Fusion admission rules (M5)
# ---------------------------

def Laws.fuse_below_min_refused(s, from, ben, amount, small):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +ok_f = and4_false_2(Nat.is_gt(amount, 0n), Nat.is_ge(amount, fuse_min), Nat.is_gt(fuse_unit, 0n), Nat.is_eq(Nat.mod(amount, fuse_unit), 0n), A.lt_to_ge_false(amount, fuse_min, small))
      %Equal.sym(Bool, P.Fuse.amount_ok(amount, fuse_min, fuse_unit), False{}, ok_f) : {P.Step.fuse(_, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry)) == P.Refused{} : P.Out}
      {==}

def Laws.fuse_non_multiple_refused(s, from, ben, amount, rem):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +ok_f = and4_false_4(Nat.is_gt(amount, 0n), Nat.is_ge(amount, fuse_min), Nat.is_gt(fuse_unit, 0n), Nat.is_eq(Nat.mod(amount, fuse_unit), 0n), rem)
      %Equal.sym(Bool, P.Fuse.amount_ok(amount, fuse_min, fuse_unit), False{}, ok_f) : {P.Step.fuse(_, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry)) == P.Refused{} : P.Out}
      {==}

def Laws.over_account_fusion_cap_refused(s, from, base, fp, diff, digest, over):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(1n+fp, pow_p)
      +f_f = gt_le_false_of_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc), max_fused_acc, over, min_le_r(L.Bal.get(from, fused), max_fused_acc))
      +ok_f = and5_false_2(Nat.is_gt(base, 0n), Nat.is_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc)), P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), f_f)
      submit_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(Nat.is_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc)), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, 1n+fp, diff, digest, ok_f)

# Submit and Confirm plasma refusal laws
# --------------------------------------

def zero_pow_plasma(+enforced: Bool, +rate: Nat, +max_pow_pre: Nat, +max_p_dp: Nat) -> {P.Pow.to_plasma(enforced, 0n, rate, max_pow_pre, max_p_dp) == 0n : Nat}:
  %Equal.sym(Nat, Nat.div(0n, rate), 0n, div_zero_l(rate)) : {Nat.min(_, Bool.pick(Nat, enforced, max_p_dp, max_pow_pre)) == 0n : Nat}
  {==}

def Laws.zero_plasma_block_refused(s, from, base, digest):
  match s base:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} 0n:
      {==}
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} 1n+bp:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, 0n, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +zpp = zero_pow_plasma(enforced, rate, max_pow_pre, max_p_dp)
      +not_enough = Equal.cong(Nat, Bool, x => Nat.is_ge(x, 1n+bp), pow_p, 0n, zpp)
      +ok_f = and5_false_5(True{}, True{}, True{}, Nat.is_le(pow_p, max_p), Nat.is_ge(pow_p, 1n+bp), not_enough)
      submit_refused_of_false(Bool.and(True{}, Bool.and(True{}, Bool.and(True{}, Bool.and(Nat.is_le(pow_p, max_p), Nat.is_ge(pow_p, 1n+bp))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, 1n+bp, 0n, 0n, digest, ok_f)

def Laws.zero_base_block_refused(s, from, fused_req, diff, digest):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      {==}

def Laws.below_threshold_block_refused(s, from, base, fused_req, diff, digest, short):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok_f = and5_false_5(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), A.lt_to_ge_false(total_p, base, short))
      submit_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest, ok_f)

def Laws.over_max_block_plasma_refused(s, from, base, fused_req, diff, digest, over):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok_f = and5_false_4(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), A.gt_to_le_false(total_p, max_p, over))
      submit_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest, ok_f)

def Laws.unbacked_fusion_plasma_refused(s, from, base, fp, diff, digest, short):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(1n+fp, pow_p)
      +f_f = gt_le_false_of_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc), L.Bal.get(from, fused), short, min_le_l(L.Bal.get(from, fused), max_fused_acc))
      +ok_f = and5_false_2(Nat.is_gt(base, 0n), Nat.is_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc)), P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), f_f)
      submit_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(Nat.is_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc)), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, 1n+fp, diff, digest, ok_f)

# Confirm-side plasma checks (H4 #7)
def Laws.confirm_zero_plasma_refused(s, from, base, digest):
  match s base:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} 0n:
      {==}
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} 1n+bp:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, 0n, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +zpp = zero_pow_plasma(enforced, rate, max_pow_pre, max_p_dp)
      +not_enough = Equal.cong(Nat, Bool, x => Nat.is_ge(x, 1n+bp), pow_p, 0n, zpp)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), 1n+bp), max_base_m))
      +ok_f = and7_false_5(True{}, True{}, True{}, Nat.is_le(pow_p, max_p), Nat.is_ge(pow_p, 1n+bp), P.Dp.valid_price(enforced, 1n+bp, 0n, pow_p, prices), ok_mom, not_enough)
      confirm_refused_of_false(Bool.and(True{}, Bool.and(True{}, Bool.and(True{}, Bool.and(Nat.is_le(pow_p, max_p), Bool.and(Nat.is_ge(pow_p, 1n+bp), Bool.and(P.Dp.valid_price(enforced, 1n+bp, 0n, pow_p, prices), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

def Laws.confirm_zero_base_refused(s, from, fused_req, diff, digest):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      {==}

def Laws.confirm_below_threshold_refused(s, from, base, fused_req, diff, digest, short):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +ok_f = and7_false_5(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom, A.lt_to_ge_false(total_p, base, short))
      confirm_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

def Laws.confirm_over_max_block_refused(s, from, base, fused_req, diff, digest, over):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +ok_f = and7_false_4(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom, A.gt_to_le_false(total_p, max_p, over))
      confirm_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

def Laws.confirm_unbacked_fusion_refused(s, from, base, fp, diff, digest, short):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(1n+fp, pow_p)
      +f_f = gt_le_false_of_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc), L.Bal.get(from, fused), short, min_le_l(L.Bal.get(from, fused), max_fused_acc))
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +ok_f = and7_false_2(Nat.is_gt(base, 0n), Nat.is_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc)), P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), P.Dp.valid_price(enforced, base, 1n+fp, pow_p, prices), ok_mom, f_f)
      confirm_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(Nat.is_le(Nat.add(L.Bal.get(from, used), 1n+fp), Nat.min(L.Bal.get(from, fused), max_fused_acc)), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, 1n+fp, pow_p, prices), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

# MaxBasePlasmaInMomentum on Confirm & Tick (H4 #6)
# -------------------------------------------------

def Laws.over_max_base_in_mom_refused(s, from, base, fused_req, diff, digest, enf, over):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +le_f = A.gt_to_le_false(Nat.add(Nat.add(mf, mp), base), max_base_m, over)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +mom_f = Equal.trans(Bool, ok_mom, Bool.or(Bool.not(True{}), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m)), False{}, Equal.cong(Bool, Bool, x => Bool.or(Bool.not(x), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m)), enforced, True{}, enf), le_f)
      +ok_f = and7_false_7(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom, mom_f)
      confirm_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

# compute_base_plasma_exact (needed below for tick_respects_max_base_in_mom)
def compute_base_mix_exact(+sum: Nat, +base: Nat, +f: Nat, +p: Nat, eq_sum: {Nat.add(f, p) == sum : Nat}) -> {Laws.split_sum(P.Dp.compute_base.mix.go(sum, base, f)) == base : Nat}:
  match sum:
    case 0n:
      {==}
    case 1n+sum_p:
      +bf = Nat.div(Nat.mul(f, base), 1n+sum_p)
      +f_le_sum = Equal.trans(Bool, Nat.is_le(f, 1n+sum_p), Nat.is_le(f, Nat.add(f, p)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(f, x), 1n+sum_p, Nat.add(f, p), Equal.sym(Nat, Nat.add(f, p), 1n+sum_p, eq_sum)), A.le_add_r(f, p))
      +fb_le_sb = A.le_mul_mono_r(f, 1n+sum_p, base, f_le_sum)
      +fb_le_bs = Equal.trans(Bool, Nat.is_le(Nat.mul(f, base), Nat.mul(base, 1n+sum_p)), Nat.is_le(Nat.mul(f, base), Nat.mul(1n+sum_p, base)), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(Nat.mul(f, base), x), Nat.mul(base, 1n+sum_p), Nat.mul(1n+sum_p, base), A.mul_comm(base, 1n+sum_p)), fb_le_sb)
      +bf_mul_le = A.le_trans(Nat.mul(bf, 1n+sum_p), Nat.mul(f, base), Nat.mul(base, 1n+sum_p), A.mul_div_le(Nat.mul(f, base), 1n+sum_p), fb_le_bs)
      +bf_le_base = A.le_mul_cancel_r(bf, base, sum_p, bf_mul_le)
      add_sub_cancel(base, bf, bf_le_base)

def compute_base_fused_exact(+base: Nat, +fused_req: Nat, +pow_p: Nat, +pr: P.Prices) -> {Laws.split_sum(P.Dp.compute_base.fused(base, fused_req, pow_p, pr)) == base : Nat}:
  match fused_req pr:
    case 0n P.Prices{fp, wp, sc}:
      {==}
    case 1n+frp P.Prices{fp, wp, sc}:
      +f = Nat.mul(1n+frp, wp)
      +p = Nat.mul(pow_p, fp)
      compute_base_mix_exact(Nat.add(f, p), base, f, p, {==})

def Laws.compute_base_plasma_exact(base, fused_req, diff, pow_p, pr):
  match diff:
    case 0n:
      N.add_zero(base)
    case 1n+dp:
      compute_base_fused_exact(base, fused_req, pow_p, pr)

def selected_prepend_sum(+b: P.PendingBlock, +res: P.Selected) -> {Laws.selected_base_sum(P.Select.prepend(b, res)) == Laws.selected_base_sum(res) : Nat}:
  match res:
    case P.Selected{kept, u, mf, mp}:
      {==}

def select_one_bounded_go(+ok_p: Bool, +ok_m: Bool, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat, +split: P.BaseSplit, +used: +List<Nat>, +skipped: +List<Nat>, +mf: Nat, +mp: Nat, +max_base_m: Nat, go: +List<Nat> -> +List<Nat> -> Nat -> Nat -> P.Selected, eq_m: {Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m) == ok_m : Bool}, sp_eq: {Laws.split_sum(split) == base : Nat}, ok: {Nat.is_le(Nat.add(mf, mp), max_base_m) == True{} : Bool}, ih_keep: {Nat.is_le(Nat.add(mf, mp), max_base_m) == True{} : Bool} -> {Nat.is_le(Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), max_base_m) == True{} : Bool}, ih_take: @+bf: Nat -> @+bp: Nat -> {Nat.is_le(Nat.add(Nat.add(mf, bf), Nat.add(mp, bp)), max_base_m) == True{} : Bool} -> {Nat.is_le(Laws.selected_base_sum(go(P.Bal.release(from, used, fused_req), skipped, Nat.add(mf, bf), Nat.add(mp, bp))), max_base_m) == True{} : Bool}) -> {Nat.is_le(Laws.selected_base_sum(P.Select.one(Bool.and(ok_p, ok_m), P.PendingBlock{from, base, fused_req, diff, digest}, split, used, skipped, mf, mp, go)), max_base_m) == True{} : Bool}:
  match ok_p ok_m split:
    case False{} _ _:
      +blk = {P.PendingBlock{from, base, fused_req, diff, digest} : P.PendingBlock}
      +h = selected_prepend_sum(blk, go(used, Con{from, skipped}, mf, mp))
      Equal.trans(Bool, Nat.is_le(Laws.selected_base_sum(P.Select.prepend(blk, go(used, Con{from, skipped}, mf, mp))), max_base_m), Nat.is_le(Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), max_base_m), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, max_base_m), Laws.selected_base_sum(P.Select.prepend(blk, go(used, Con{from, skipped}, mf, mp))), Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), h), ih_keep(ok))
    case True{} False{} _:
      +blk = {P.PendingBlock{from, base, fused_req, diff, digest} : P.PendingBlock}
      +h = selected_prepend_sum(blk, go(used, Con{from, skipped}, mf, mp))
      Equal.trans(Bool, Nat.is_le(Laws.selected_base_sum(P.Select.prepend(blk, go(used, Con{from, skipped}, mf, mp))), max_base_m), Nat.is_le(Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), max_base_m), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, max_base_m), Laws.selected_base_sum(P.Select.prepend(blk, go(used, Con{from, skipped}, mf, mp))), Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), h), ih_keep(ok))
    case True{} True{} P.BaseSplit{bf, bp}:
      +sum_eq = Equal.trans(Nat, Nat.add(Nat.add(mf, bf), Nat.add(mp, bp)), Nat.add(Nat.add(mf, mp), Nat.add(bf, bp)), Nat.add(Nat.add(mf, mp), base), add4_rearr(mf, bf, mp, bp), Equal.cong(Nat, Nat, x => Nat.add(Nat.add(mf, mp), x), Nat.add(bf, bp), base, sp_eq))
      +ok_next = Equal.trans(Bool, Nat.is_le(Nat.add(Nat.add(mf, bf), Nat.add(mp, bp)), max_base_m), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, max_base_m), Nat.add(Nat.add(mf, bf), Nat.add(mp, bp)), Nat.add(Nat.add(mf, mp), base), sum_eq), eq_m)
      ih_take(bf, bp, ok_next)

def select_one_bounded(+not_sk: Bool, +ok_p: Bool, +ok_m: Bool, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat, +split: P.BaseSplit, +used: +List<Nat>, +skipped: +List<Nat>, +mf: Nat, +mp: Nat, +max_base_m: Nat, go: +List<Nat> -> +List<Nat> -> Nat -> Nat -> P.Selected, eq_m: {Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m) == ok_m : Bool}, sp_eq: {Laws.split_sum(split) == base : Nat}, ok: {Nat.is_le(Nat.add(mf, mp), max_base_m) == True{} : Bool}, ih_keep: {Nat.is_le(Nat.add(mf, mp), max_base_m) == True{} : Bool} -> {Nat.is_le(Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), max_base_m) == True{} : Bool}, ih_take: @+bf: Nat -> @+bp: Nat -> {Nat.is_le(Nat.add(Nat.add(mf, bf), Nat.add(mp, bp)), max_base_m) == True{} : Bool} -> {Nat.is_le(Laws.selected_base_sum(go(P.Bal.release(from, used, fused_req), skipped, Nat.add(mf, bf), Nat.add(mp, bp))), max_base_m) == True{} : Bool}) -> {Nat.is_le(Laws.selected_base_sum(P.Select.one(Bool.and(not_sk, Bool.and(ok_p, ok_m)), P.PendingBlock{from, base, fused_req, diff, digest}, split, used, skipped, mf, mp, go)), max_base_m) == True{} : Bool}:
  match not_sk:
    case False{}:
      +blk = {P.PendingBlock{from, base, fused_req, diff, digest} : P.PendingBlock}
      +h = selected_prepend_sum(blk, go(used, Con{from, skipped}, mf, mp))
      Equal.trans(Bool, Nat.is_le(Laws.selected_base_sum(P.Select.prepend(blk, go(used, Con{from, skipped}, mf, mp))), max_base_m), Nat.is_le(Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), max_base_m), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, max_base_m), Laws.selected_base_sum(P.Select.prepend(blk, go(used, Con{from, skipped}, mf, mp))), Laws.selected_base_sum(go(used, Con{from, skipped}, mf, mp)), h), ih_keep(ok))
    case True{}:
      select_one_bounded_go(ok_p, ok_m, from, base, fused_req, diff, digest, split, used, skipped, mf, mp, max_base_m, go, eq_m, sp_eq, ok, ih_keep, ih_take)

def select_blocks_go_bounded(+ps: +List<P.PendingBlock>, +used: +List<Nat>, +skipped: +List<Nat>, +prices: P.Prices, +mf: Nat, +mp: Nat, +max_base_m: Nat, +rate: Nat, +max_pow_pre: Nat, +max_p_dp: Nat, ok: {Nat.is_le(Nat.add(mf, mp), max_base_m) == True{} : Bool}) -> {Nat.is_le(Laws.selected_base_sum(P.Select.blocks.go(True{}, ps, used, skipped, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)), max_base_m) == True{} : Bool}:
  match ps:
    case Nil{}:
      ok
    case Con{P.PendingBlock{from, base, fused_req, diff, digest}, t}:
      +pow_p = P.Pow.to_plasma(True{}, diff, rate, max_pow_pre, max_p_dp)
      +not_sk = Bool.not(P.Addr.mem(from, skipped))
      +ok_p = P.Dp.valid_price(True{}, base, fused_req, pow_p, prices)
      +ok_m = Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m)
      +split = P.Dp.compute_base(base, fused_req, diff, pow_p, prices)
      select_one_bounded(not_sk, ok_p, ok_m, from, base, fused_req, diff, digest, split, used, skipped, mf, mp, max_base_m, u => sk => f => p => P.Select.blocks.go(True{}, t, u, sk, prices, f, p, max_base_m, rate, max_pow_pre, max_p_dp), {==}, Laws.compute_base_plasma_exact(base, fused_req, diff, pow_p, prices), ok, h => select_blocks_go_bounded(t, used, Con{from, skipped}, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp, h), bf => bp => h => select_blocks_go_bounded(t, P.Bal.release(from, used, fused_req), skipped, prices, Nat.add(mf, bf), Nat.add(mp, bp), max_base_m, rate, max_pow_pre, max_p_dp, h))

def Laws.tick_respects_max_base_in_mom(ps, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp, ok):
  select_blocks_go_bounded(ps, used, Nil{}, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp, ok)

# dp_underpriced_confirm_refused & stories
# ----------------------------------------

def Laws.dp_underpriced_confirm_refused(s, from, base, fused_req, diff, digest, enf, cheap):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, P.Prices{fp, wp, sc}, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +pr = {P.Prices{fp, wp, sc} : P.Prices}
      +ge_f = A.lt_to_ge_false(Nat.mul(Nat.add(Nat.mul(fused_req, wp), Nat.mul(pow_p, fp)), sc), Nat.mul(Nat.mul(base, fp), wp), cheap)
      +price_f = Equal.trans(Bool, P.Dp.valid_price(enforced, base, fused_req, pow_p, pr), P.Dp.valid_price(True{}, base, fused_req, pow_p, pr), False{}, Equal.cong(Bool, Bool, x => P.Dp.valid_price(x, base, fused_req, pow_p, pr), enforced, True{}, enf), ge_f)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +ok_f = and7_false_6(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), P.Dp.valid_price(enforced, base, fused_req, pow_p, pr), ok_mom, price_f)
      confirm_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, pr), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, pr, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

def Laws.dp_multiplier_refuses_1x():
  {==}

def Laws.submit_admits_underpriced_to_pool():
  {==}

def Laws.dp_multiplier_accepts_2x_nominal_base():
  {==}

def confirm_go_keep(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {P.keep(P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}, P.Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params)) == P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} : P.State}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def Laws.confirm_is_stateless(s, from, base, fused_req, diff, digest):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +params = {P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay} : P.Params}
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))))))))
      confirm_go_keep(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params)

def Laws.confirm_then_tick_same_as_tick(s, from, base, fused_req, diff, digest):
  Equal.cong(P.State, P.State, x => P.apply(x, P.Tick{}), P.apply(s, P.Confirm{from, base, fused_req, diff, digest}), s, Laws.confirm_is_stateless(s, from, base, fused_req, diff, digest))

def Laws.select_skipped_account_stays_pending(enforced, from, base, fused_req, diff, digest, t, used, skipped, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp, mem):
  +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
  +ok_price = P.Dp.valid_price(enforced, base, fused_req, pow_p, prices)
  +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
  +split = P.Dp.compute_base(base, fused_req, diff, pow_p, prices)
  +blk = {P.PendingBlock{from, base, fused_req, diff, digest} : P.PendingBlock}
  %Equal.sym(Bool, P.Addr.mem(from, skipped), True{}, mem) : {P.Select.one(Bool.and(Bool.not(_), Bool.and(ok_price, ok_mom)), blk, split, used, skipped, mf, mp, u => sk => f => p => P.Select.blocks.go(enforced, t, u, sk, prices, f, p, max_base_m, rate, max_pow_pre, max_p_dp)) == P.Select.prepend(blk, P.Select.blocks.go(enforced, t, used, Con{from, skipped}, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)) : P.Selected}
  {==}

def Laws.tick_skips_descendant_of_skipped_account():
  {==}

def Laws.tick_keeps_unconfirmed_used_and_pending():
  {==}

def Laws.tick_confirms_priced_and_releases_used():
  {==}

def Laws.dp_tick_advances_prices_on_congestion():
  {==}

def tick_finish_resets(+sel: P.Selected, +enforced: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +fusions: +List<P.Fusion>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +params: P.Params, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat, +s0: P.State) -> {Bool.and(Nat.is_eq(P.mom_fused_of(P.keep(s0, P.Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, params, ft, pt, pct, denom))), 0n), Nat.is_eq(P.mom_pow_of(P.keep(s0, P.Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, params, ft, pt, pct, denom))), 0n)) == True{} : Bool}:
  match sel:
    case P.Selected{kept, u1, mf1, mp1}:
      {==}

def Laws.tick_resets_momentum_base_totals(s):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +params = {P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay} : P.Params}
      +s0 = {P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} : P.State}
      +enforced = P.Spork.enforced(spork, height)
      +sel = P.Select.blocks(enforced, pending, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)
      tick_finish_resets(sel, enforced, bals, fused, fusions, height, next, spork, prices, params, ft, pt, pct, denom, s0)

def tick_finish_pre_prices(+sel: P.Selected, +bals: +List<Nat>, +fused: +List<Nat>, +fusions: +List<P.Fusion>, +height: Nat, +next: Nat, +spork: P.Spork, +fp: Nat, +wp: Nat, +sc: Nat, +params: P.Params, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat, +s0: P.State) -> {P.prices_of(P.keep(s0, P.Step.tick.finish(sel, False{}, bals, fused, fusions, height, next, spork, P.Prices{fp, wp, sc}, params, ft, pt, pct, denom))) == P.Prices{fp, wp, sc} : P.Prices}:
  match sel:
    case P.Selected{kept, u1, mf1, mp1}:
      {==}

def Laws.pre_spork_tick_keeps_prices(s, pre):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, P.Prices{fp, wp, sc}, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +params = {P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay} : P.Params}
      +pr = {P.Prices{fp, wp, sc} : P.Prices}
      +s0 = {P.State{bals, fused, used, fusions, pending, height, next, spork, pr, mf, mp, params} : P.State}
      %Equal.sym(Bool, P.Spork.enforced(spork, height), False{}, pre) : {P.prices_of(P.keep(s0, P.Step.tick.finish(P.Select.blocks(_, pending, used, pr, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp), _, bals, fused, fusions, height, next, spork, pr, params, ft, pt, pct, denom))) == pr : P.Prices}
      tick_finish_pre_prices(P.Select.blocks(False{}, pending, used, pr, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp), bals, fused, fusions, height, next, spork, fp, wp, sc, params, ft, pt, pct, denom, s0)

# Proof-of-Work target monotonicity (PR #346), legacy replay, and strict/post-spork rules
# ---------------------------------------------------------------------------------------

def Laws.pow_target_monotonic(space, d1, d2, le):
  match d1 d2:
    case 0n _:
      A.le_zero(P.Pow.target(space, d2))
    case 1n+p1 0n:
      Empty.absurd({Nat.is_le(P.Pow.target(space, 1n+p1), 0n) == True{} : Bool}, N.false_is_not_true(le))
    case 1n+p1 1n+p2:
      A.le_sub_anti(space, Nat.div(space, 1n+p2), Nat.div(space, 1n+p1), A.div_anti_divisor(space, p1, p2, le))

def Laws.pow_target_legacy_inverts_at_half():
  {==}

def Laws.pre_spork_confirm_uses_legacy_target():
  {==}

def Laws.strict_submit_pow_cap_refused(s, from, base, fused_req, dp, digest, over):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, 1n+dp, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +cap_f = A.gt_to_le_false(1n+dp, max_diff_dp, over)
      +pow_f = Equal.cong(Bool, Bool, x => Bool.and(x, Nat.is_ge(digest, P.Pow.target(space, 1n+dp))), Nat.is_le(1n+dp, max_diff_dp), False{}, cap_f)
      +ok_f = and5_false_3(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(Nat.is_le(1n+dp, max_diff_dp), Nat.is_ge(digest, P.Pow.target(space, 1n+dp))), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), pow_f)
      submit_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(Bool.and(Nat.is_le(1n+dp, max_diff_dp), Nat.is_ge(digest, P.Pow.target(space, 1n+dp))), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, 1n+dp, digest, ok_f)

def Laws.post_spork_pow_cap_refused(s, from, base, fused_req, dp, digest, enf, over):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, 1n+dp, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +cap_f = A.gt_to_le_false(1n+dp, max_diff_dp, over)
      +pow_t = Equal.cong(Bool, Bool, x => Bool.and(x, Nat.is_ge(digest, P.Pow.target(space, 1n+dp))), Nat.is_le(1n+dp, max_diff_dp), False{}, cap_f)
      +pow_f = Equal.trans(Bool, P.Pow.valid.nonzero(enforced, space, half, max_diff_dp, 1n+dp, digest), P.Pow.valid.nonzero(True{}, space, half, max_diff_dp, 1n+dp, digest), False{}, Equal.cong(Bool, Bool, x => P.Pow.valid.nonzero(x, space, half, max_diff_dp, 1n+dp, digest), enforced, True{}, enf), pow_t)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +ok_f = and7_false_3(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid.nonzero(enforced, space, half, max_diff_dp, 1n+dp, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom, pow_f)
      confirm_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid.nonzero(enforced, space, half, max_diff_dp, 1n+dp, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

def Laws.post_spork_bad_nonce_refused(s, from, base, fused_req, dp, digest, enf, low):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, 1n+dp, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ge_f = A.lt_to_ge_false(digest, P.Pow.target(space, 1n+dp), low)
      +pow_t = Equal.trans(Bool, Bool.and(Nat.is_le(1n+dp, max_diff_dp), Nat.is_ge(digest, P.Pow.target(space, 1n+dp))), Bool.and(Nat.is_le(1n+dp, max_diff_dp), False{}), False{}, Equal.cong(Bool, Bool, x => Bool.and(Nat.is_le(1n+dp, max_diff_dp), x), Nat.is_ge(digest, P.Pow.target(space, 1n+dp)), False{}, ge_f), A.and_false_r(Nat.is_le(1n+dp, max_diff_dp)))
      +pow_f = Equal.trans(Bool, P.Pow.valid.nonzero(enforced, space, half, max_diff_dp, 1n+dp, digest), P.Pow.valid.nonzero(True{}, space, half, max_diff_dp, 1n+dp, digest), False{}, Equal.cong(Bool, Bool, x => P.Pow.valid.nonzero(x, space, half, max_diff_dp, 1n+dp, digest), enforced, True{}, enf), pow_t)
      +ok_mom = Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))
      +ok_f = and7_false_3(Nat.is_gt(base, 0n), P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), P.Pow.valid.nonzero(enforced, space, half, max_diff_dp, 1n+dp, digest), Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base), P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom, pow_f)
      confirm_refused_of_false(Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid.nonzero(enforced, space, half, max_diff_dp, 1n+dp, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), ok_mom)))))), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ok_f)

# Height monotonicity and spork irreversibility / delay / gating
# --------------------------------------------------------------

def height_of_out(o: P.Out, old: Nat) -> Nat:
  match o:
    case P.Refused{}:
      old
    case P.Accepted{state}:
      P.height_of(state)

def keep_height(+s: P.State, +o: P.Out) -> {P.height_of(P.keep(s, o)) == height_of_out(o, P.height_of(s)) : Nat}:
  match o:
    case P.Refused{}:
      {==}
    case P.Accepted{state}:
      {==}

def fuse_pay_height(+m: Maybe<&2, +List<Nat>>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> {Nat.is_ge(height_of_out(P.Step.fuse.pay(m, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), height), height) == True{} : Bool}:
  match m:
    case None{}:
      Nat.ge_refl(height)
    case Some{bals}:
      Nat.ge_refl(height)

def fuse_height(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> {Nat.is_ge(height_of_out(P.Step.fuse(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), height), height) == True{} : Bool}:
  match ok:
    case False{}:
      Nat.ge_refl(height)
    case True{}:
      fuse_pay_height(L.Bal.debit(from, bals, amount), fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry)

def cancel_debit_height(+m: Maybe<&2, +List<Nat>>, +bals: +List<Nat>, +used: +List<Nat>, +fs: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +owner: Nat, +amount: Nat) -> {Nat.is_ge(height_of_out(P.Step.cancel.debit(m, bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount), height), height) == True{} : Bool}:
  match m:
    case None{}:
      Nat.ge_refl(height)
    case Some{fused}:
      Nat.ge_refl(height)

def cancel_height(+c: P.Cancelled, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {Nat.is_ge(height_of_out(P.Step.cancel(c, bals, fused, used, pending, height, next, spork, prices, mf, mp, params), height), height) == True{} : Bool}:
  match c:
    case P.NotFound{}:
      Nat.ge_refl(height)
    case P.Removed{owner, ben, amount, fs}:
      cancel_debit_height(L.Bal.debit(ben, fused, amount), bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount)

def submit_go_height(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat) -> {Nat.is_ge(height_of_out(P.Step.submit.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest), height), height) == True{} : Bool}:
  match ok:
    case False{}:
      Nat.ge_refl(height)
    case True{}:
      Nat.ge_refl(height)

def confirm_go_height(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {Nat.is_ge(height_of_out(P.Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params), height), height) == True{} : Bool}:
  match ok:
    case False{}:
      Nat.ge_refl(height)
    case True{}:
      Nat.ge_refl(height)

def activate_height(+m: Maybe<&2, P.Spork>, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {Nat.is_ge(height_of_out(P.Step.activate(m, bals, fused, used, fusions, pending, height, next, prices, mf, mp, params), height), height) == True{} : Bool}:
  match m:
    case None{}:
      Nat.ge_refl(height)
    case Some{sp}:
      Nat.ge_refl(height)

def tick_finish_height(+sel: P.Selected, +enforced: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +fusions: +List<P.Fusion>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +params: P.Params, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat) -> {Nat.is_ge(height_of_out(P.Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, params, ft, pt, pct, denom), height), height) == True{} : Bool}:
  match sel:
    case P.Selected{kept, u1, mf1, mp1}:
      %Equal.sym(Bool, Nat.is_ge(1n+height, height), Nat.is_le(height, 1n+height), A.cmp_swap_le_ge(1n+height, height)) : {_ == True{} : Bool}
      A.le_succ(height)

def step_height_mono(+s: P.State, +a: P.Action) -> {Nat.is_ge(height_of_out(P.step(s, a), P.height_of(s)), P.height_of(s)) == True{} : Bool}:
  match s a:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Fuse{from, ben, amount}:
      fuse_height(P.Fuse.amount_ok(amount, fuse_min, fuse_unit), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry))
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} P.CancelFuse{from, id}:
      cancel_height(P.Fusions.cancel(fusions, id, from, height), bals, fused, used, pending, height, next, spork, prices, mf, mp, params)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Submit{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base)))))
      submit_go_height(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Confirm{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))))))))
      confirm_go_height(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.ActivateSpork{caller}:
      activate_height(P.Spork.activate(spork, caller, admin, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay})
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Tick{}:
      +enforced = P.Spork.enforced(spork, height)
      +sel = P.Select.blocks(enforced, pending, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)
      tick_finish_height(sel, enforced, bals, fused, fusions, height, next, spork, prices, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ft, pt, pct, denom)

def apply_height_mono(+s: P.State, +a: P.Action) -> {Nat.is_ge(P.height_of(P.apply(s, a)), P.height_of(s)) == True{} : Bool}:
  Equal.trans(Bool, Nat.is_ge(P.height_of(P.apply(s, a)), P.height_of(s)), Nat.is_ge(height_of_out(P.step(s, a), P.height_of(s)), P.height_of(s)), True{}, Equal.cong(Nat, Bool, x => Nat.is_ge(x, P.height_of(s)), P.height_of(P.apply(s, a)), height_of_out(P.step(s, a), P.height_of(s)), keep_height(s, P.step(s, a))), step_height_mono(s, a))

def Laws.height_monotonic(as, s):
  match as:
    case Nil{}:
      Nat.ge_refl(P.height_of(s))
    case Con{a, t}:
      A.ge_trans(P.height_of(P.run(t, P.apply(s, a))), P.height_of(P.apply(s, a)), P.height_of(s), Laws.height_monotonic(t, P.apply(s, a)), apply_height_mono(s, a))

def spork_of_out(o: P.Out, old: P.Spork) -> P.Spork:
  match o:
    case P.Refused{}:
      old
    case P.Accepted{state}:
      P.spork_of(state)

def keep_spork(+s: P.State, +o: P.Out) -> {P.spork_of(P.keep(s, o)) == spork_of_out(o, P.spork_of(s)) : P.Spork}:
  match o:
    case P.Refused{}:
      {==}
    case P.Accepted{state}:
      {==}

def fuse_pay_spork(+m: Maybe<&2, +List<Nat>>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> {spork_of_out(P.Step.fuse.pay(m, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), spork) == spork : P.Spork}:
  match m:
    case None{}:
      {==}
    case Some{bals}:
      {==}

def fuse_spork(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +ben: Nat, +amount: Nat, +expiry: Nat) -> {spork_of_out(P.Step.fuse(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry), spork) == spork : P.Spork}:
  match ok:
    case False{}:
      {==}
    case True{}:
      fuse_pay_spork(L.Bal.debit(from, bals, amount), fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, ben, amount, expiry)

def cancel_debit_spork(+m: Maybe<&2, +List<Nat>>, +bals: +List<Nat>, +used: +List<Nat>, +fs: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +owner: Nat, +amount: Nat) -> {spork_of_out(P.Step.cancel.debit(m, bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount), spork) == spork : P.Spork}:
  match m:
    case None{}:
      {==}
    case Some{fused}:
      {==}

def cancel_spork(+c: P.Cancelled, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {spork_of_out(P.Step.cancel(c, bals, fused, used, pending, height, next, spork, prices, mf, mp, params), spork) == spork : P.Spork}:
  match c:
    case P.NotFound{}:
      {==}
    case P.Removed{owner, ben, amount, fs}:
      cancel_debit_spork(L.Bal.debit(ben, fused, amount), bals, used, fs, pending, height, next, spork, prices, mf, mp, params, owner, amount)

def submit_go_spork(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, +from: Nat, +base: Nat, +fused_req: Nat, +diff: Nat, +digest: Nat) -> {spork_of_out(P.Step.submit.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params, from, base, fused_req, diff, digest), spork) == spork : P.Spork}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def confirm_go_spork(+ok: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params) -> {spork_of_out(P.Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params), spork) == spork : P.Spork}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def tick_finish_spork(+sel: P.Selected, +enforced: Bool, +bals: +List<Nat>, +fused: +List<Nat>, +fusions: +List<P.Fusion>, +height: Nat, +next: Nat, +spork: P.Spork, +prices: P.Prices, +params: P.Params, +ft: Nat, +pt: Nat, +pct: Nat, +denom: Nat) -> {spork_of_out(P.Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, params, ft, pt, pct, denom), spork) == spork : P.Spork}:
  match sel:
    case P.Selected{kept, u1, mf1, mp1}:
      {==}

def step_active_spork(+s: P.State, +a: P.Action, +eh: Nat, act: {P.spork_of(s) == P.Spork{True{}, eh} : P.Spork}) -> {spork_of_out(P.step(s, a), P.spork_of(s)) == P.Spork{True{}, eh} : P.Spork}:
  match s a:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Fuse{from, ben, amount}:
      Equal.trans(P.Spork, spork_of_out(P.Step.fuse(P.Fuse.amount_ok(amount, fuse_min, fuse_unit), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry)), spork), spork, P.Spork{True{}, eh}, fuse_spork(P.Fuse.amount_ok(amount, fuse_min, fuse_unit), bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, ben, amount, Nat.add(height, fuse_expiry)), act)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} P.CancelFuse{from, id}:
      Equal.trans(P.Spork, spork_of_out(P.Step.cancel(P.Fusions.cancel(fusions, id, from, height), bals, fused, used, pending, height, next, spork, prices, mf, mp, params), spork), spork, P.Spork{True{}, eh}, cancel_spork(P.Fusions.cancel(fusions, id, from, height), bals, fused, used, pending, height, next, spork, prices, mf, mp, params), act)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Submit{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(True{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Nat.is_ge(total_p, base)))))
      Equal.trans(P.Spork, spork_of_out(P.Step.submit.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest), spork), spork, P.Spork{True{}, eh}, submit_go_spork(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, from, base, fused_req, diff, digest), act)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Confirm{from, base, fused_req, diff, digest}:
      +enforced = P.Spork.enforced(spork, height)
      +pow_p = P.Pow.to_plasma(enforced, diff, rate, max_pow_pre, max_p_dp)
      +max_p = P.Plasma.max_block(enforced, max_p_pre, max_p_dp)
      +total_p = Nat.add(fused_req, pow_p)
      +ok = Bool.and(Nat.is_gt(base, 0n), Bool.and(P.Step.fusion_ok(fused_req, L.Bal.get(from, fused), L.Bal.get(from, used), max_fused_acc), Bool.and(P.Pow.valid(False{}, enforced, space, half, max_diff_dp, diff, digest), Bool.and(Nat.is_le(total_p, max_p), Bool.and(Nat.is_ge(total_p, base), Bool.and(P.Dp.valid_price(enforced, base, fused_req, pow_p, prices), Bool.or(Bool.not(enforced), Nat.is_le(Nat.add(Nat.add(mf, mp), base), max_base_m))))))))
      Equal.trans(P.Spork, spork_of_out(P.Step.confirm.go(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}), spork), spork, P.Spork{True{}, eh}, confirm_go_spork(ok, bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}), act)
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.ActivateSpork{caller}:
      %Equal.sym(P.Spork, spork, P.Spork{True{}, eh}, act) : {spork_of_out(P.Step.activate(P.Spork.activate(_, caller, admin, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}), _) == P.Spork{True{}, eh} : P.Spork}
      %Equal.sym(Bool, Bool.and(Nat.is_eq(caller, admin), False{}), False{}, A.and_false_r(Nat.is_eq(caller, admin))) : {spork_of_out(P.Step.activate(P.Spork.activate.go(_, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}), P.Spork{True{}, eh}) == P.Spork{True{}, eh} : P.Spork}
      {==}
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}} P.Tick{}:
      +enforced = P.Spork.enforced(spork, height)
      +sel = P.Select.blocks(enforced, pending, used, prices, mf, mp, max_base_m, rate, max_pow_pre, max_p_dp)
      Equal.trans(P.Spork, spork_of_out(P.Step.tick.finish(sel, enforced, bals, fused, fusions, height, next, spork, prices, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ft, pt, pct, denom), spork), spork, P.Spork{True{}, eh}, tick_finish_spork(sel, enforced, bals, fused, fusions, height, next, spork, prices, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}, ft, pt, pct, denom), act)

def apply_active_spork(+s: P.State, +a: P.Action, +eh: Nat, act: {P.spork_of(s) == P.Spork{True{}, eh} : P.Spork}) -> {P.spork_of(P.apply(s, a)) == P.Spork{True{}, eh} : P.Spork}:
  Equal.trans(P.Spork, P.spork_of(P.apply(s, a)), spork_of_out(P.step(s, a), P.spork_of(s)), P.Spork{True{}, eh}, keep_spork(s, P.step(s, a)), step_active_spork(s, a, eh, act))

def Laws.spork_activation_irreversible(as, s, eh, act):
  match as:
    case Nil{}:
      act
    case Con{a, t}:
      Laws.spork_activation_irreversible(t, P.apply(s, a), eh, apply_active_spork(s, a, eh, act))

def enforced_decomp(+s: P.State) -> {P.is_spork_enforced(s) == P.Spork.enforced(P.spork_of(s), P.height_of(s)) : Bool}:
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params}:
      {==}

def spork_enf_irrev_h(+as: +List<P.Action>, +bals: +List<Nat>, +fused: +List<Nat>, +used: +List<Nat>, +fusions: +List<P.Fusion>, +pending: +List<P.PendingBlock>, +height: Nat, +next: Nat, +eh: Nat, +prices: P.Prices, +mf: Nat, +mp: Nat, +params: P.Params, enf: {Bool.and(Nat.is_gt(height, 1n), Nat.is_ge(height, eh)) == True{} : Bool}) -> {P.is_spork_enforced(P.run(as, P.State{bals, fused, used, fusions, pending, height, next, P.Spork{True{}, eh}, prices, mf, mp, params})) == True{} : Bool}:
  match height:
    case 0n:
      Empty.absurd({P.is_spork_enforced(P.run(as, P.State{bals, fused, used, fusions, pending, 0n, next, P.Spork{True{}, eh}, prices, mf, mp, params})) == True{} : Bool}, N.false_is_not_true(enf))
    case 1n:
      Empty.absurd({P.is_spork_enforced(P.run(as, P.State{bals, fused, used, fusions, pending, 1n, next, P.Spork{True{}, eh}, prices, mf, mp, params})) == True{} : Bool}, N.false_is_not_true(enf))
    case 2n+hp:
      +s0 = {P.State{bals, fused, used, fusions, pending, 2n+hp, next, P.Spork{True{}, eh}, prices, mf, mp, params} : P.State}
      +s1 = P.run(as, s0)
      +sp_eq = Laws.spork_activation_irreversible(as, s0, eh, {==})
      +hm = Laws.height_monotonic(as, s0)
      +h1_gt1 = height_gt_1_mono(2n+hp, P.height_of(s1), {==}, hm)
      +h_ge = A.ge_trans(P.height_of(s1), 2n+hp, eh, hm, enf)
      +enf_s1 = Equal.trans(Bool, Bool.and(Nat.is_gt(P.height_of(s1), 1n), Nat.is_ge(P.height_of(s1), eh)), Bool.and(True{}, Nat.is_ge(P.height_of(s1), eh)), True{}, Equal.cong(Bool, Bool, x => Bool.and(x, Nat.is_ge(P.height_of(s1), eh)), Nat.is_gt(P.height_of(s1), 1n), True{}, h1_gt1), h_ge)
      Equal.trans(Bool, P.is_spork_enforced(s1), P.Spork.enforced(P.spork_of(s1), P.height_of(s1)), True{}, enforced_decomp(s1), Equal.trans(Bool, P.Spork.enforced(P.spork_of(s1), P.height_of(s1)), P.Spork.enforced(P.Spork{True{}, eh}, P.height_of(s1)), True{}, Equal.cong(P.Spork, Bool, x => P.Spork.enforced(x, P.height_of(s1)), P.spork_of(s1), P.Spork{True{}, eh}, sp_eq), enf_s1))

def Laws.spork_enforcement_irreversible(as, s, enf):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, P.Spork{False{}, eh}, prices, mf, mp, params}:
      +rest = and_true_r(Nat.is_gt(height, 1n), False{}, enf)
      Empty.absurd({P.is_spork_enforced(P.run(as, P.State{bals, fused, used, fusions, pending, height, next, P.Spork{False{}, eh}, prices, mf, mp, params})) == True{} : Bool}, N.false_is_not_true(rest))
    case P.State{bals, fused, used, fusions, pending, height, next, P.Spork{True{}, eh}, prices, mf, mp, params}:
      spork_enf_irrev_h(as, bals, fused, used, fusions, pending, height, next, eh, prices, mf, mp, params, enf)

def Laws.spork_inactive_not_enforced(eh, height):
  A.and_false_r(Nat.is_gt(height, 1n))

def Laws.spork_not_enforced_at_genesis(sp):
  match sp:
    case P.Spork{active, eh}:
      {==}

def Laws.spork_not_enforced_before_height(active, eh, height, early):
  +ge_f = A.lt_to_ge_false(height, eh, early)
  +inner_f = Equal.trans(Bool, Bool.and(active, Nat.is_ge(height, eh)), Bool.and(active, False{}), False{}, Equal.cong(Bool, Bool, x => Bool.and(active, x), Nat.is_ge(height, eh), False{}, ge_f), A.and_false_r(active))
  Equal.trans(Bool, Bool.and(Nat.is_gt(height, 1n), Bool.and(active, Nat.is_ge(height, eh))), Bool.and(Nat.is_gt(height, 1n), False{}), False{}, Equal.cong(Bool, Bool, x => Bool.and(Nat.is_gt(height, 1n), x), Bool.and(active, Nat.is_ge(height, eh)), False{}, inner_f), A.and_false_r(Nat.is_gt(height, 1n)))

def Laws.spork_activate_only_by_admin(s, caller, unauth):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, P.Spork{active, eh}, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      %Equal.sym(Bool, Nat.is_eq(caller, admin), False{}, unauth) : {P.Step.activate(P.Spork.activate.go(Bool.and(_, Bool.not(active)), height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}) == P.Refused{} : P.Out}
      {==}

def Laws.spork_activate_once(s, eh, caller, act):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      %Equal.sym(P.Spork, spork, P.Spork{True{}, eh}, act) : {P.Step.activate(P.Spork.activate(_, caller, admin, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}) == P.Refused{} : P.Out}
      %Equal.sym(Bool, Bool.and(Nat.is_eq(caller, admin), False{}), False{}, A.and_false_r(Nat.is_eq(caller, admin))) : {P.Step.activate(P.Spork.activate.go(_, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}) == P.Refused{} : P.Out}
      {==}

def Laws.spork_activate_sets_delay(s, eh, inact):
  match s:
    case P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay}}:
      +params = {P.Params{space, half, max_diff_dp, rate, max_pow_pre, max_p_pre, max_p_dp, max_fused_acc, fuse_min, fuse_unit, fuse_expiry, max_base_m, ft, pt, pct, denom, admin, delay} : P.Params}
      +s0 = {P.State{bals, fused, used, fusions, pending, height, next, spork, prices, mf, mp, params} : P.State}
      %Equal.sym(P.Spork, spork, P.Spork{False{}, eh}, inact) : {P.spork_of(P.keep(P.State{bals, fused, used, fusions, pending, height, next, _, prices, mf, mp, params}, P.Step.activate(P.Spork.activate(_, admin, admin, height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, params))) == P.Spork{True{}, Nat.add(height, delay)} : P.Spork}
      %Equal.sym(Bool, Nat.is_eq(admin, admin), True{}, nat_eq_refl(admin)) : {P.spork_of(P.keep(P.State{bals, fused, used, fusions, pending, height, next, P.Spork{False{}, eh}, prices, mf, mp, params}, P.Step.activate(P.Spork.activate.go(Bool.and(_, True{}), height, delay), bals, fused, used, fusions, pending, height, next, prices, mf, mp, params))) == P.Spork{True{}, Nat.add(height, delay)} : P.Spork}
      {==}

# Dynamic Plasma price update bounds & Euclidean step-down precision
# ------------------------------------------------------------------

def next_price_floor_cmp(+c: Cmp, +cur: Nat, +used: Nat, +target: Nat, +scale: Nat, +pct: Nat, +denom: Nat, ok_cur: {Nat.is_ge(cur, scale) == True{} : Bool}) -> {Nat.is_ge(P.Dp.next_price.cmp(c, cur, used, target, scale, pct, denom), scale) == True{} : Bool}:
  match c:
    case EQ{}:
      ok_cur
    case GT{}:
      Nat.max_ge_l(scale, Nat.min(Nat.add(cur, Nat.div(Nat.div(Nat.mul(cur, Nat.sub(used, target)), target), denom)), Nat.div(Nat.mul(cur, Nat.add(100n, pct)), 100n)))
    case LT{}:
      Nat.max_ge_l(scale, Nat.max(Nat.sub(cur, P.Nat.div_ceil(P.Nat.div_ceil(Nat.mul(cur, Nat.sub(target, used)), target), denom)), Nat.div(Nat.mul(cur, Nat.sub(100n, pct)), 100n)))

def Laws.dp_price_floor_held(cur, used, target, scale, pct, denom, ok_cur):
  next_price_floor_cmp(Nat.cmp(used, target), cur, used, target, scale, pct, denom, ok_cur)

def cmp_gt_of_is_gt(+c: Cmp, e: {Cmp.is_gt(c) == True{} : Bool}) -> {c == GT{} : Cmp}:
  match c:
    case LT{}:
      Empty.absurd({LT{} == GT{} : Cmp}, N.false_is_not_true(e))
    case EQ{}:
      Empty.absurd({EQ{} == GT{} : Cmp}, N.false_is_not_true(e))
    case GT{}:
      {==}

def Laws.dp_congestion_never_lowers_price(cur, used, target, scale, pct, denom, high):
  +c_gt = cmp_gt_of_is_gt(Nat.cmp(used, target), high)
  %Equal.sym(Cmp, Nat.cmp(used, target), GT{}, c_gt) : {Nat.is_ge(P.Dp.next_price.cmp(_, cur, used, target, scale, pct, denom), cur) == True{} : Bool}
  +delta = Nat.div(Nat.div(Nat.mul(cur, Nat.sub(used, target)), target), denom)
  +max_next = Nat.div(Nat.mul(cur, Nat.add(100n, pct)), 100n)
  +mul_le = A.le_mul_mono_l(cur, 100n, Nat.add(100n, pct), A.le_add_r(100n, pct))
  +div_le = A.div_mono_dividend(Nat.mul(cur, 100n), Nat.mul(cur, Nat.add(100n, pct)), 100n, mul_le)
  +cur_le_max_next = Equal.trans(Bool, Nat.is_le(cur, max_next), Nat.is_le(Nat.div(Nat.mul(cur, 100n), 100n), max_next), True{}, Equal.cong(Nat, Bool, x => Nat.is_le(x, max_next), cur, Nat.div(Nat.mul(cur, 100n), 100n), Equal.sym(Nat, Nat.div(Nat.mul(cur, 100n), 100n), cur, A.div_mul_cancel_r(cur, 99n))), div_le)
  +cur_le_min = A.le_min(cur, Nat.add(cur, delta), max_next, A.le_add_r(cur, delta), cur_le_max_next)
  +cur_le_max = A.le_max_r(cur, scale, Nat.min(Nat.add(cur, delta), max_next), cur_le_min)
  %Equal.sym(Bool, Nat.is_ge(Nat.max(scale, Nat.min(Nat.add(cur, delta), max_next)), cur), Nat.is_le(cur, Nat.max(scale, Nat.min(Nat.add(cur, delta), max_next))), A.cmp_swap_le_ge(Nat.max(scale, Nat.min(Nat.add(cur, delta), max_next)), cur)) : {_ == True{} : Bool}
  cur_le_max

def Laws.dp_step_down_euclidean_exact():
  {==}

# Fusion cancel entry removal, owner, and expiry
# ----------------------------------------------

def left_pick(+hit: Bool, +here: P.Cancelled, +rest: P.Cancelled, +n: Nat, e1: {Laws.left_fusions(here, n) == n : Nat}, e2: {Laws.left_fusions(rest, n) == n : Nat}) -> {Laws.left_fusions(P.Fusions.pick(hit, here, rest), n) == n : Nat}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def left_skip(+c: P.Cancelled, +f: P.Fusion, +n: Nat, e: {Laws.left_fusions(c, n) == n : Nat}) -> {Laws.left_fusions(P.Fusions.skip(f, c), 1n+n) == 1n+n : Nat}:
  match c:
    case P.NotFound{}:
      {==}
    case P.Removed{owner, ben, amount, fs}:
      %Equal.sym(Nat, 1n+P.Fusions.count(fs), n, e) : {1n+_ == 1n+n : Nat}
      {==}

def left_here(+ok: Bool, +owner: Nat, +ben: Nat, +amount: Nat, +t: +List<P.Fusion>) -> {Laws.left_fusions(P.Fusions.here(ok, owner, ben, amount, t), 1n+P.Fusions.count(t)) == 1n+P.Fusions.count(t) : Nat}:
  match ok:
    case False{}:
      {==}
    case True{}:
      {==}

def Laws.cancel_takes_the_entry(fs, want, from, height):
  match fs:
    case Nil{}:
      {==}
    case Con{P.Fusion{id, owner, ben, amount, expiry}, t}:
      left_pick(Nat.is_eq(id, want), P.Fusions.here(P.Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t), P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height)), 1n+P.Fusions.count(t), left_here(P.Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t), left_skip(P.Fusions.cancel(t, want, from, height), P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.count(t), Laws.cancel_takes_the_entry(t, want, from, height)))

def not_removed_skip(+c: P.Cancelled, +f: P.Fusion) -> {Laws.not_removed(P.Fusions.skip(f, c)) == Laws.not_removed(c) : Bool}:
  match c:
    case P.NotFound{}:
      {==}
    case P.Removed{owner, ben, amount, fs}:
      {==}

def or_pick_cancel(+hit: Bool, +a: Bool, +b: Bool, +here: P.Cancelled, +rest: P.Cancelled, e1: {Bool.or(a, Laws.not_removed(here)) == True{} : Bool}, e2: {Bool.or(b, Laws.not_removed(rest)) == True{} : Bool}) -> {Bool.or(Bool.pick(Bool, hit, a, b), Laws.not_removed(P.Fusions.pick(hit, here, rest))) == True{} : Bool}:
  match hit:
    case True{}:
      e1
    case False{}:
      e2

def owner_here(+same: Bool, +due: Bool, +owner: Nat, +ben: Nat, +amount: Nat, +t: +List<P.Fusion>) -> {Bool.or(same, Laws.not_removed(P.Fusions.here(Bool.and(same, due), owner, ben, amount, t))) == True{} : Bool}:
  match same:
    case True{}:
      {==}
    case False{}:
      {==}

def Laws.cancel_only_by_owner(fs, want, from, height):
  match fs:
    case Nil{}:
      {==}
    case Con{P.Fusion{id, owner, ben, amount, expiry}, t}:
      +ih = Laws.cancel_only_by_owner(t, want, from, height)
      +rest_ok = Equal.trans(Bool, Bool.or(Laws.owned_by(t, want, from), Laws.not_removed(P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height)))), Bool.or(Laws.owned_by(t, want, from), Laws.not_removed(P.Fusions.cancel(t, want, from, height))), True{}, Equal.cong(Bool, Bool, x => Bool.or(Laws.owned_by(t, want, from), x), Laws.not_removed(P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height))), Laws.not_removed(P.Fusions.cancel(t, want, from, height)), not_removed_skip(P.Fusions.cancel(t, want, from, height), P.Fusion{id, owner, ben, amount, expiry})), ih)
      or_pick_cancel(Nat.is_eq(id, want), Nat.is_eq(from, owner), Laws.owned_by(t, want, from), P.Fusions.here(P.Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t), P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height)), owner_here(Nat.is_eq(from, owner), Nat.is_ge(height, expiry), owner, ben, amount, t), rest_ok)

def expired_here(+same: Bool, +due: Bool, +owner: Nat, +ben: Nat, +amount: Nat, +t: +List<P.Fusion>) -> {Bool.or(due, Laws.not_removed(P.Fusions.here(Bool.and(same, due), owner, ben, amount, t))) == True{} : Bool}:
  match same due:
    case _ True{}:
      {==}
    case False{} False{}:
      {==}
    case True{} False{}:
      {==}

def Laws.cancel_only_when_expired(fs, want, from, height):
  match fs:
    case Nil{}:
      {==}
    case Con{P.Fusion{id, owner, ben, amount, expiry}, t}:
      +ih = Laws.cancel_only_when_expired(t, want, from, height)
      +rest_ok = Equal.trans(Bool, Bool.or(Laws.expired(t, want, height), Laws.not_removed(P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height)))), Bool.or(Laws.expired(t, want, height), Laws.not_removed(P.Fusions.cancel(t, want, from, height))), True{}, Equal.cong(Bool, Bool, x => Bool.or(Laws.expired(t, want, height), x), Laws.not_removed(P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height))), Laws.not_removed(P.Fusions.cancel(t, want, from, height)), not_removed_skip(P.Fusions.cancel(t, want, from, height), P.Fusion{id, owner, ben, amount, expiry})), ih)
      or_pick_cancel(Nat.is_eq(id, want), Nat.is_ge(height, expiry), Laws.expired(t, want, height), P.Fusions.here(P.Fusions.may_cancel(from, owner, height, expiry), owner, ben, amount, t), P.Fusions.skip(P.Fusion{id, owner, ben, amount, expiry}, P.Fusions.cancel(t, want, from, height)), expired_here(Nat.is_eq(from, owner), Nat.is_ge(height, expiry), owner, ben, amount, t), rest_ok)
