import Base
import ../ledger/nat.bend as N
import ../plasma/arith.bend as A
import ./bridge_swap.bend as M
import ./LAWS.bend as L

# Machine-checked proofs of all 22 laws in test/bend/bridge_swap/LAWS.bend.
# Zero @unsafe, zero ?TODO.

# =============================================================================
# Core Boolean & Nat Lemmas
# =============================================================================

def bool_eq_refl(+b: Bool) -> {L.bool_eq(b, b) == True{} : Bool}:
  match b:
    case False{}:
      {==}
    case True{}:
      {==}

def bool_and_intro(
  +a: Bool,
  +b: Bool,
  ea: {a == True{} : Bool},
  eb: {b == True{} : Bool}
) -> {Bool.and(a, b) == True{} : Bool}:
  %Equal.sym(Bool, a, True{}, ea) : {Bool.and(_, b) == True{} : Bool}
  eb

def nat_eq_refl(+n: Nat) -> {Nat.is_eq(n, n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+p:
      nat_eq_refl(p)

def add_zero_r(+n: Nat) -> {Nat.add(n, 0n) == n : Nat}:
  match n:
    case 0n:
      {==}
    case 1n+p:
      ih = add_zero_r(p)
      %Equal.sym(Nat, Nat.add(p, 0n), p, ih) : {1n+_ == 1n+p : Nat}
      {==}

def add_succ_r(+a: Nat, +b: Nat) -> {Nat.add(a, 1n+b) == 1n+Nat.add(a, b) : Nat}:
  match a:
    case 0n:
      {==}
    case 1n+ap:
      ih = add_succ_r(ap, b)
      %Equal.sym(Nat, Nat.add(ap, 1n+b), 1n+Nat.add(ap, b), ih) : {1n+_ == 1n+(1n+Nat.add(ap, b)) : Nat}
      {==}

def sub_add_cancel_l(+a: Nat, +b: Nat) -> {Nat.sub(Nat.add(a, b), a) == b : Nat}:
  match a:
    case 0n:
      A.sub_zero(b)
    case 1n+ap:
      sub_add_cancel_l(ap, b)

def add_sub_cancel_le(
  +a: Nat,
  +b: Nat,
  le: {Nat.is_le(a, b) == True{} : Bool}
) -> {Nat.add(Nat.sub(b, a), a) == b : Nat}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      add_zero_r(1n+bp)
    case 1n+ap 0n:
      Empty.absurd({Nat.add(Nat.sub(0n, 1n+ap), 1n+ap) == 0n : Nat}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      ih = add_sub_cancel_le(ap, bp, le)
      sr = add_succ_r(Nat.sub(bp, ap), ap)
      %Equal.sym(Nat, Nat.add(Nat.sub(bp, ap), 1n+ap), 1n+Nat.add(Nat.sub(bp, ap), ap), sr) : {_ == 1n+bp : Nat}
      %Equal.sym(Nat, Nat.add(Nat.sub(bp, ap), ap), bp, ih) : {1n+_ == 1n+bp : Nat}
      {==}

def nat_lt_irrefl(+n: Nat) -> {Nat.is_lt(n, n) == False{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+p:
      nat_lt_irrefl(p)

def nat_lt_succ_self(+n: Nat) -> {Nat.is_lt(n, 1n+n) == True{} : Bool}:
  match n:
    case 0n:
      {==}
    case 1n+p:
      nat_lt_succ_self(p)

def nat_gt_add_succ(+x: Nat, +extra: Nat) -> {Nat.is_gt(1n+Nat.add(x, extra), x) == True{} : Bool}:
  match x:
    case 0n:
      {==}
    case 1n+xp:
      nat_gt_add_succ(xp, extra)

def lt_false_to_ge(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == False{} : Bool}) -> {Nat.is_le(b, a) == True{} : Bool}:
  match a b:
    case 0n 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({Nat.is_le(1n+bp, 0n) == True{} : Bool}, A.true_is_not_false(e))
    case 1n+ap 0n:
      A.le_zero(1n+ap)
    case 1n+ap 1n+bp:
      lt_false_to_ge(ap, bp, e)

def lt_true_to_succ_le(+a: Nat, +b: Nat, e: {Nat.is_lt(a, b) == True{} : Bool}) -> {Nat.is_le(1n+a, b) == True{} : Bool}:
  match a b:
    case 0n 0n:
      Empty.absurd({Nat.is_le(1n, 0n) == True{} : Bool}, N.false_is_not_true(e))
    case 0n 1n+bp:
      A.le_zero(bp)
    case 1n+ap 0n:
      Empty.absurd({Nat.is_le(1n+(1n+ap), 0n) == True{} : Bool}, N.false_is_not_true(e))
    case 1n+ap 1n+bp:
      lt_true_to_succ_le(ap, bp, e)

def gt_false_to_le(+a: Nat, +b: Nat, e: {Nat.is_gt(a, b) == False{} : Bool}) -> {Nat.is_le(a, b) == True{} : Bool}:
  e2 = Equal.trans(Bool, Nat.is_lt(b, a), Nat.is_gt(a, b), False{}, Equal.sym(Bool, Nat.is_gt(a, b), Nat.is_lt(b, a), A.cmp_swap_lt_gt(a, b)), e)
  lt_false_to_ge(b, a, e2)

def sub_mono_l(
  +c: Nat,
  +a: Nat,
  +b: Nat,
  le: {Nat.is_le(a, b) == True{} : Bool}
) -> {Nat.is_le(Nat.sub(a, c), Nat.sub(b, c)) == True{} : Bool}:
  match c a b:
    case 0n _ _:
      %Equal.sym(Nat, Nat.sub(a, 0n), a, A.sub_zero(a)) : {Nat.is_le(_, Nat.sub(b, 0n)) == True{} : Bool}
      %Equal.sym(Nat, Nat.sub(b, 0n), b, A.sub_zero(b)) : {Nat.is_le(a, _) == True{} : Bool}
      le
    case 1n+cp 0n _:
      A.le_zero(Nat.sub(b, 1n+cp))
    case 1n+cp 1n+ap 0n:
      Empty.absurd({Nat.is_le(Nat.sub(ap, cp), 0n) == True{} : Bool}, N.false_is_not_true(le))
    case 1n+cp 1n+ap 1n+bp:
      sub_mono_l(cp, ap, bp, le)

def sub_zero_ge(
  +a: Nat,
  +b: Nat,
  le: {Nat.is_le(b, a) == True{} : Bool}
) -> {Nat.sub(b, a) == 0n : Nat}:
  match a b:
    case _ 0n:
      {==}
    case 0n 1n+bp:
      Empty.absurd({1n+bp == 0n : Nat}, N.false_is_not_true(le))
    case 1n+ap 1n+bp:
      sub_zero_ge(ap, bp, le)

def lt_add_self_false(+a: Nat, +b: Nat) -> {Nat.is_lt(Nat.add(a, b), a) == False{} : Bool}:
  match a:
    case 0n:
      match b:
        case 0n:
          {==}
        case 1n+_:
          {==}
    case 1n+ap:
      lt_add_self_false(ap, b)

def div_mul_le_self(
  +amount: Nat,
  +pct: Nat,
  +denom_p: Nat,
  le: {Nat.is_le(pct, 1n+denom_p) == True{} : Bool}
) -> {Nat.is_le(Nat.div(Nat.mul(amount, pct), 1n+denom_p), amount) == True{} : Bool}:
  m_le = A.le_mul_mono_l(amount, pct, 1n+denom_p, le)
  d_le = A.div_mono_dividend(Nat.mul(amount, pct), Nat.mul(amount, 1n+denom_p), 1n+denom_p, m_le)
  cancel = A.div_mul_cancel_r(amount, denom_p)
  %cancel : {Nat.is_le(Nat.div(Nat.mul(amount, pct), 1n+denom_p), _) == True{} : Bool}
  d_le

def sub_le_self(+a: Nat, +b: Nat) -> {Nat.is_le(Nat.sub(a, b), a) == True{} : Bool}:
  e = A.le_sub_anti(a, 0n, b, A.le_zero(b))
  %A.sub_zero(a) : {Nat.is_le(Nat.sub(a, b), _) == True{} : Bool}
  e

# =============================================================================
# D1 Proofs (Laws 1-4)
# =============================================================================

def L.nominate_guardians_spork_gating_bounds_and_uniqueness(addrs, dp_active, ok):
  match dp_active:
    case False{}:
      ok
    case True{}:
      ok

def propose_non_guard_helper(
  +slots: +List<M.GuardianSlot>,
  +sender: Nat,
  +proposed: Nat,
  +dp_active: Bool,
  +has_val: Bool,
  e: {M.Slots.has(slots, sender) == has_val : Bool}
) -> {L.check_non_guard(has_val, M.Guardian.propose(M.GuardianState{0n, slots}, sender, 1n+proposed, dp_active)) == True{} : Bool}:
  match has_val:
    case True{}:
      {==}
    case False{}:
      %Equal.sym(Bool, M.Slots.has(slots, sender), False{}, e) : {L.check_non_guard(False{}, M.Guardian.propose.has(_, slots, sender, 1n+proposed, dp_active)) == True{} : Bool}
      {==}

def L.propose_admin_requires_emergency_and_guardian_slot(admin, slots, sender, proposed, dp_active):
  propose_non_guard_helper(slots, sender, proposed, dp_active, M.Slots.has(slots, sender), {==})

def L.propose_admin_post_dp_strict_majority_no_wrap(votes, n):
  {==}

def reset_votes_all_zero(+xs: +List<M.GuardianSlot>) -> {M.Slots.all_votes_zero(M.Slots.reset_votes(xs)) == True{} : Bool}:
  match xs:
    case Nil{}:
      {==}
    case Con{M.GuardianSlot{_, _}, t}:
      reset_votes_all_zero(t)

def propose_finish_elected_ok(
  +maj: Bool,
  +updated: +List<M.GuardianSlot>,
  +proposed: Nat
) -> {L.check_elected_resets(1n+proposed, M.Guardian.propose_finish.go(maj, updated, 1n+proposed)) == True{} : Bool}:
  match maj:
    case False{}:
      {==}
    case True{}:
      bool_and_intro(
        Nat.is_eq(1n+proposed, 1n+proposed),
        M.Slots.all_votes_zero(M.Slots.reset_votes(updated)),
        nat_eq_refl(1n+proposed),
        reset_votes_all_zero(updated)
      )

def propose_elected_ok_has(
  +slots: +List<M.GuardianSlot>,
  +sender: Nat,
  +proposed: Nat,
  +dp_active: Bool,
  +has: Bool,
  e: {M.Slots.has(slots, sender) == has : Bool}
) -> {L.check_elected_resets(1n+proposed, M.Guardian.propose(M.GuardianState{0n, slots}, sender, 1n+proposed, dp_active)) == True{} : Bool}:
  match has:
    case False{}:
      %Equal.sym(Bool, M.Slots.has(slots, sender), False{}, e) : {L.check_elected_resets(1n+proposed, M.Guardian.propose.has(_, slots, sender, 1n+proposed, dp_active)) == True{} : Bool}
      {==}
    case True{}:
      %Equal.sym(Bool, M.Slots.has(slots, sender), True{}, e) : {L.check_elected_resets(1n+proposed, M.Guardian.propose.has(_, slots, sender, 1n+proposed, dp_active)) == True{} : Bool}
      propose_finish_elected_ok(
        M.Guardian.majority(
          M.Slots.count_votes(M.Slots.set_first_vote(slots, sender, 1n+proposed), 1n+proposed),
          M.Slots.len(M.Slots.set_first_vote(slots, sender, 1n+proposed)),
          dp_active
        ),
        M.Slots.set_first_vote(slots, sender, 1n+proposed),
        proposed
      )

def L.propose_admin_pre_dp_uint8_threshold_parity(votes, n, slots, sender, proposed, dp_active):
  pre_ok = bool_eq_refl(Nat.is_gt(votes, Nat.mod(Nat.div(n, 2n), 256n)))
  elect_ok = propose_elected_ok_has(slots, sender, proposed, dp_active, M.Slots.has(slots, sender), {==})
  bool_and_intro(
    L.bool_eq(M.Guardian.majority(votes, n, False{}), Nat.is_gt(votes, Nat.mod(Nat.div(n, 2n), 256n))),
    L.check_elected_resets(1n+proposed, M.Guardian.propose(M.GuardianState{0n, slots}, sender, 1n+proposed, dp_active)),
    pre_ok,
    elect_ok
  )

# =============================================================================
# D2 Proofs (Laws 5-9)
# =============================================================================

def tc_step_due_ok(+due: Bool) -> {L.check_tc_outcome(due, M.TimeChallenge.step.due(due)) == True{} : Bool}:
  match due:
    case True{}:
      {==}
    case False{}:
      {==}

def L.time_challenge_two_step_strict_gt_delay_and_reset(start, delay, h, now):
  heq = nat_eq_refl(h)
  %Equal.sym(Bool, Nat.is_eq(h, h), True{}, heq) : {L.check_tc_outcome(Nat.is_gt(now, Nat.add(start, delay)), M.TimeChallenge.step.go(_, start, now, delay, h)) == True{} : Bool}
  tc_step_due_ok(Nat.is_gt(now, Nat.add(start, delay)))

def halt_tss_case(
  +admin: Nat,
  +gok: Bool,
  +uat: Nat,
  +udur: Nat,
  +akg: Bool,
  +tss: Bool,
  +nonce: Nat,
  +orch: Bool,
  +sender: Nat,
  +eq_val: Bool,
  e: {Nat.is_eq(sender, 1n+admin) == eq_val : Bool}
) -> {L.check_tss_halt(eq_val, 1n+nonce, M.Bridge.halt(M.BridgeSec{1n+admin, gok, False{}, uat, udur, akg, tss, nonce, orch}, sender, True{})) == True{} : Bool}:
  match eq_val:
    case True{}:
      {==}
    case False{}:
      %Equal.sym(Bool, Nat.is_eq(sender, 1n+admin), False{}, e) : {L.check_tss_halt(False{}, 1n+nonce, M.Bridge.halt.go(_, 1n+admin, gok, uat, udur, akg, tss, nonce, orch, True{})) == True{} : Bool}
      nat_eq_refl(nonce)

def L.halt_admin_vs_tss_nonce_monotonic_no_double_halt(admin, gok, uat, udur, akg, tss, nonce, orch, sender, sig_ok):
  bool_and_intro(
    L.is_halt_ok_with_nonce(nonce, M.Bridge.halt(M.BridgeSec{1n+admin, gok, False{}, uat, udur, akg, tss, nonce, orch}, 1n+admin, False{})),
    L.check_tss_halt(Nat.is_eq(sender, 1n+admin), 1n+nonce, M.Bridge.halt(M.BridgeSec{1n+admin, gok, False{}, uat, udur, akg, tss, nonce, orch}, sender, True{})),
    (
      %Equal.sym(Bool, Nat.is_eq(admin, admin), True{}, nat_eq_refl(admin)) : {L.is_halt_ok_with_nonce(nonce, M.Bridge.halt.go(_, 1n+admin, gok, uat, udur, akg, tss, nonce, orch, False{})) == True{} : Bool}
      nat_eq_refl(nonce)
    ),
    halt_tss_case(admin, gok, uat, udur, akg, tss, nonce, orch, sender, Nat.is_eq(sender, 1n+admin), {==})
  )

def L.unhalt_requires_halted_and_enforces_post_unhalt_window(admin, gok, uat, udur, akg, tss, nonce, orch, u_at, h):
  bool_and_intro(
    L.is_unhalt_not_halted(M.Bridge.unhalt(M.BridgeSec{1n+admin, gok, False{}, uat, udur, akg, tss, nonce, orch}, 1n+admin, u_at)),
    L.check_unhalt_window(u_at, udur, h, M.Bridge.unhalt(M.BridgeSec{1n+admin, gok, True{}, uat, udur, akg, tss, nonce, orch}, 1n+admin, u_at)),
    {==},
    (
      %Equal.sym(Bool, Nat.is_eq(admin, admin), True{}, nat_eq_refl(admin)) : {L.check_unhalt_window(u_at, udur, h, M.Bridge.unhalt.go(True{}, _, 1n+admin, gok, u_at, udur, akg, tss, nonce, orch)) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_ge(Nat.add(u_at, udur), h), Nat.is_le(h, Nat.add(u_at, udur)), A.cmp_swap_le_ge(Nat.add(u_at, udur), h)) : {L.bool_eq(_, Nat.is_le(h, Nat.add(u_at, udur))) == True{} : Bool}
      bool_eq_refl(Nat.is_le(h, Nat.add(u_at, udur)))
    )
  )

def L.emergency_requires_security_zeroes_admin_clears_tss_and_halts(admin, halted, uat, udur, akg, tss, nonce, orch):
  bool_and_intro(
    L.is_emerg_no_sec(M.Bridge.emergency(M.BridgeSec{1n+admin, False{}, halted, uat, udur, akg, tss, nonce, orch}, 1n+admin)),
    L.is_emerg_ok(M.Bridge.emergency(M.BridgeSec{1n+admin, True{}, halted, uat, udur, akg, tss, nonce, orch}, 1n+admin)),
    {==},
    (
      %Equal.sym(Bool, Nat.is_eq(admin, admin), True{}, nat_eq_refl(admin)) : {L.is_emerg_ok(M.Bridge.emergency.go(True{}, _, uat, udur, akg, nonce, orch)) == True{} : Bool}
      {==}
    )
  )

def L.can_perform_action_requires_all_four_readiness_gates(s, now):
  match s:
    case M.BridgeSec{admin, gok, halted, uat, udur, akg, tss, nonce, orch}:
      {==}

# =============================================================================
# D3 Proofs (Laws 10-13)
# =============================================================================

def L.change_tss_pr347_curve_check_send_vs_receive_and_padding(s, tc, sender, lead_zeros, old_sig, new_sig, now, soft_delay, ph, dp_active):
  {==}

def rot_non_admin_sigs_ok(
  +both: Bool,
  +admin: Nat,
  +gok: Bool,
  +halted: Bool,
  +uat: Nat,
  +udur: Nat,
  +nonce: Nat,
  +orch: Bool,
  +tc: M.TimeChallenge,
  +dlen: Nat
) -> {L.check_rot_non_admin(True{}, both, nonce, M.Tss.rotate_non_admin.sigs(both, admin, gok, halted, uat, udur, nonce, orch, tc, dlen)) == True{} : Bool}:
  match both:
    case False{}:
      {==}
    case True{}:
      nat_eq_refl(nonce)

def L.change_tss_non_admin_requires_allow_keygen_dual_sigs_and_bumps_nonce(
  admin, gok, halted, uat, udur, akg, tss, nonce, orch, tc, sender, lz, old_sig, new_sig, now, sd, ph, dp, not_admin
):
  match akg:
    case False{}:
      %Equal.sym(Bool, Bool.and(Nat.is_gt(admin, 0n), Nat.is_eq(sender, admin)), False{}, not_admin) : {L.check_rot_non_admin(False{}, Bool.and(old_sig, new_sig), nonce, M.Tss.rotate.role(_, M.BridgeSec{admin, gok, halted, uat, udur, False{}, tss, nonce, orch}, tc, old_sig, new_sig, now, sd, ph, M.Tss.decomp_len(lz, dp))) == True{} : Bool}
      {==}
    case True{}:
      %Equal.sym(Bool, Bool.and(Nat.is_gt(admin, 0n), Nat.is_eq(sender, admin)), False{}, not_admin) : {L.check_rot_non_admin(True{}, Bool.and(old_sig, new_sig), nonce, M.Tss.rotate.role(_, M.BridgeSec{admin, gok, halted, uat, udur, True{}, tss, nonce, orch}, tc, old_sig, new_sig, now, sd, ph, M.Tss.decomp_len(lz, dp))) == True{} : Bool}
      rot_non_admin_sigs_ok(Bool.and(old_sig, new_sig), admin, gok, halted, uat, udur, nonce, orch, tc, M.Tss.decomp_len(lz, dp))

def L.change_tss_admin_uses_soft_delay_time_challenge_and_clears_allow_keygen(
  admin, gok, halted, uat, udur, akg, tss, nonce, orch, start, sd, extra, ph, lz, dp
):
  aeq = nat_eq_refl(admin)
  peq = nat_eq_refl(ph)
  gt = nat_gt_add_succ(Nat.add(start, sd), extra)
  %Equal.sym(Bool, Nat.is_eq(admin, admin), True{}, aeq) : {L.is_rot_admin_ok(nonce, M.Tss.rotate.role(_, M.BridgeSec{1n+admin, gok, halted, uat, udur, akg, tss, nonce, orch}, M.TimeChallenge{True{}, start, ph}, False{}, False{}, 1n+Nat.add(Nat.add(start, sd), extra), sd, ph, M.Tss.decomp_len(lz, dp))) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_eq(ph, ph), True{}, peq) : {L.is_rot_admin_ok(nonce, M.Tss.rotate_admin.go(M.TimeChallenge.step.go(_, start, 1n+Nat.add(Nat.add(start, sd), extra), sd, ph), 1n+admin, gok, halted, uat, udur, nonce, orch, M.Tss.decomp_len(lz, dp))) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_gt(1n+Nat.add(Nat.add(start, sd), extra), Nat.add(start, sd)), True{}, gt) : {L.is_rot_admin_ok(nonce, M.Tss.rotate_admin.go(M.TimeChallenge.step.due(_), 1n+admin, gok, halted, uat, udur, nonce, orch, M.Tss.decomp_len(lz, dp))) == True{} : Bool}
  nat_eq_refl(nonce)

def L.signature_string_max_len_88_post_dp_only(slen):
  p = bool_eq_refl(Nat.is_le(slen, 88n))
  %Equal.sym(Bool, L.bool_eq(Nat.is_le(slen, 88n), Nat.is_le(slen, 88n)), True{}, p) : {Bool.and(_, True{}) == True{} : Bool}
  {==}

# =============================================================================
# D4 Proofs (Laws 14-18)
# =============================================================================

def wrap_conserved_go(
  +amount: Nat,
  +fee_pct: Nat,
  +owned: Bool,
  +valid_fee: {Nat.is_le(fee_pct, 10000n) == True{} : Bool}
) -> {L.wrap_conserved(amount, owned, M.Bridge.wrap.go(True{}, amount, fee_pct, owned)) == True{} : Bool}:
  match owned:
    case True{}:
      sum_eq = add_sub_cancel_le(Nat.div(Nat.mul(amount, fee_pct), 10000n), amount, div_mul_le_self(amount, fee_pct, 9999n, valid_fee))
      bool_and_intro(
        Nat.is_le(Nat.div(Nat.mul(amount, fee_pct), 10000n), amount),
        Nat.is_eq(Nat.add(Nat.sub(amount, Nat.div(Nat.mul(amount, fee_pct), 10000n)), Nat.div(Nat.mul(amount, fee_pct), 10000n)), amount),
        div_mul_le_self(amount, fee_pct, 9999n, valid_fee),
        (
          %Equal.sym(Nat, Nat.add(Nat.sub(amount, Nat.div(Nat.mul(amount, fee_pct), 10000n)), Nat.div(Nat.mul(amount, fee_pct), 10000n)), amount, sum_eq) : {Nat.is_eq(_, amount) == True{} : Bool}
          nat_eq_refl(amount)
        )
      )
    case False{}:
      c2 = bool_and_intro(
        Nat.is_eq(amount, amount),
        Bool.and(True{}, Nat.is_eq(amount, amount)),
        nat_eq_refl(amount),
        nat_eq_refl(amount)
      )
      bool_and_intro(
        Nat.is_le(Nat.div(Nat.mul(amount, fee_pct), 10000n), amount),
        Bool.and(Nat.is_eq(amount, amount), Bool.and(True{}, Nat.is_eq(amount, amount))),
        div_mul_le_self(amount, fee_pct, 9999n, valid_fee),
        c2
      )

def L.wrap_fee_conservation_and_owned_burn_vs_lock(amount, fee_pct, owned, valid_fee):
  %Equal.sym(Bool, Nat.is_le(fee_pct, 10000n), True{}, valid_fee) : {L.wrap_conserved(amount, owned, M.Bridge.wrap.go(_, amount, fee_pct, owned)) == True{} : Bool}
  wrap_conserved_go(amount, fee_pct, owned, valid_fee)

def unwrap_register_case(
  +store: +List<M.UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  +amt1: Nat,
  +h1: Nat,
  +amt2: Nat,
  +h2: Nat,
  +has: Bool,
  +e: {M.UnwrapStore.has(store, tx, log) == has : Bool}
) -> {L.check_unwrap_unique(store, tx, log, amt2, h2, M.UnwrapStore.register(store, tx, log, amt1, h1)) == True{} : Bool}:
  match has:
    case True{}:
      %Equal.sym(Bool, M.UnwrapStore.has(store, tx, log), True{}, e) : {L.check_unwrap_unique(store, tx, log, amt2, h2, M.UnwrapStore.register.go(_, store, tx, log, amt1, h1)) == True{} : Bool}
      e
    case False{}:
      %Equal.sym(Bool, M.UnwrapStore.has(store, tx, log), False{}, e) : {L.check_unwrap_unique(store, tx, log, amt2, h2, M.UnwrapStore.register.go(_, store, tx, log, amt1, h1)) == True{} : Bool}
      teq = nat_eq_refl(tx)
      leq = nat_eq_refl(log)
      keq = bool_and_intro(Nat.is_eq(tx, tx), Nat.is_eq(log, log), teq, leq)
      %Equal.sym(Bool, M.UnwrapKey.eq(tx, log, tx, log), True{}, keq) : {L.is_unwrap_none(M.UnwrapStore.register.go(M.UnwrapStore.has.go(M.UnwrapStore.find.go(_, M.UnwrapEntry{tx, log, amt1, h1, False{}, False{}}, M.UnwrapStore.find(store, tx, log))), Con{M.UnwrapEntry{tx, log, amt1, h1, False{}, False{}}, store}, tx, log, amt2, h2)) == True{} : Bool}
      {==}

def L.unwrap_tx_hash_log_index_unique_registration(store, tx, log, amt1, h1, amt2, h2):
  unwrap_register_case(store, tx, log, amt1, h1, amt2, h2, M.UnwrapStore.has(store, tx, log), {==})

def entry_blocks_redeem(+m: Maybe<&2, M.UnwrapEntry>) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{M.UnwrapEntry{_, _, amt, rh, red, rev}}:
      Bool.or(red, rev)

def revoke_find_blocks_step(
  +t: Nat,
  +l: Nat,
  +amt: Nat,
  +rh: Nat,
  +red: Bool,
  +rev: Bool,
  +rest: +List<M.UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  +eq: Bool,
  +e_eq: {M.UnwrapKey.eq(t, l, tx, log) == eq : Bool},
  ih: {entry_blocks_redeem(M.UnwrapStore.find(M.UnwrapStore.revoke(rest, tx, log), tx, log)) == True{} : Bool}
) -> {entry_blocks_redeem(M.UnwrapStore.find(M.UnwrapStore.revoke(Con{M.UnwrapEntry{t, l, amt, rh, red, rev}, rest}, tx, log), tx, log)) == True{} : Bool}:
  match eq:
    case True{}:
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), True{}, e_eq) : {entry_blocks_redeem(M.UnwrapStore.find(M.UnwrapStore.revoke.go(_, t, l, amt, rh, red, rev, M.UnwrapStore.revoke(rest, tx, log)), tx, log)) == True{} : Bool}
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), True{}, e_eq) : {entry_blocks_redeem(M.UnwrapStore.find.go(_, M.UnwrapEntry{t, l, amt, rh, red, True{}}, M.UnwrapStore.find(M.UnwrapStore.revoke(rest, tx, log), tx, log))) == True{} : Bool}
      A.or_true_r(red)
    case False{}:
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), False{}, e_eq) : {entry_blocks_redeem(M.UnwrapStore.find(M.UnwrapStore.revoke.go(_, t, l, amt, rh, red, rev, M.UnwrapStore.revoke(rest, tx, log)), tx, log)) == True{} : Bool}
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), False{}, e_eq) : {entry_blocks_redeem(M.UnwrapStore.find.go(_, M.UnwrapEntry{t, l, amt, rh, red, rev}, M.UnwrapStore.find(M.UnwrapStore.revoke(rest, tx, log), tx, log))) == True{} : Bool}
      ih

def revoke_find_blocks_entry(
  +store: +List<M.UnwrapEntry>,
  +tx: Nat,
  +log: Nat
) -> {entry_blocks_redeem(M.UnwrapStore.find(M.UnwrapStore.revoke(store, tx, log), tx, log)) == True{} : Bool}:
  match store:
    case Nil{}:
      {==}
    case Con{M.UnwrapEntry{t, l, amt, rh, red, rev}, rest}:
      ih = revoke_find_blocks_entry(rest, tx, log)
      revoke_find_blocks_step(t, l, amt, rh, red, rev, rest, tx, log, M.UnwrapKey.eq(t, l, tx, log), {==}, ih)

def blocks_entry_to_not_ok(
  +m: Maybe<&2, M.UnwrapEntry>,
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +d1: Nat,
  +own1: Bool,
  +now1: Nat,
  eb: {entry_blocks_redeem(m) == True{} : Bool}
) -> {Bool.not(L.is_redeem_ok(M.Bridge.redeem.found(m, store, bal, tx, log, d1, own1, now1))) == True{} : Bool}:
  match m:
    case None{}:
      {==}
    case Some{M.UnwrapEntry{_, _, amt, rh, red, rev}}:
      match red rev:
        case True{} _:
          {==}
        case False{} True{}:
          {==}
        case False{} False{}:
          Empty.absurd({Bool.not(L.is_redeem_ok(M.Bridge.redeem.delay(Nat.is_lt(Nat.sub(now1, rh), d1), store, bal, tx, log, amt, own1))) == True{} : Bool}, N.false_is_not_true(eb))

def entry_is_redeemed(+m: Maybe<&2, M.UnwrapEntry>) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{M.UnwrapEntry{_, _, _, _, red, _}}:
      red

def mark_redeemed_entry_step(
  +t: Nat,
  +l: Nat,
  +amt: Nat,
  +rh: Nat,
  +red: Bool,
  +rev: Bool,
  +rest: +List<M.UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  +eq: Bool,
  +e_eq: {M.UnwrapKey.eq(t, l, tx, log) == eq : Bool},
  e_found: {M.UnwrapStore.has(Con{M.UnwrapEntry{t, l, amt, rh, red, rev}, rest}, tx, log) == True{} : Bool},
  ih: {M.UnwrapStore.has(rest, tx, log) == True{} : Bool} -> {entry_is_redeemed(M.UnwrapStore.find(M.UnwrapStore.mark_redeemed(rest, tx, log), tx, log)) == True{} : Bool}
) -> {entry_is_redeemed(M.UnwrapStore.find(M.UnwrapStore.mark_redeemed(Con{M.UnwrapEntry{t, l, amt, rh, red, rev}, rest}, tx, log), tx, log)) == True{} : Bool}:
  match eq:
    case True{}:
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), True{}, e_eq) : {entry_is_redeemed(M.UnwrapStore.find(M.UnwrapStore.mark_redeemed.go(_, t, l, amt, rh, red, rev, M.UnwrapStore.mark_redeemed(rest, tx, log)), tx, log)) == True{} : Bool}
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), True{}, e_eq) : {entry_is_redeemed(M.UnwrapStore.find.go(_, M.UnwrapEntry{t, l, amt, rh, True{}, rev}, M.UnwrapStore.find(M.UnwrapStore.mark_redeemed(rest, tx, log), tx, log))) == True{} : Bool}
      {==}
    case False{}:
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), False{}, e_eq) : {entry_is_redeemed(M.UnwrapStore.find(M.UnwrapStore.mark_redeemed.go(_, t, l, amt, rh, red, rev, M.UnwrapStore.mark_redeemed(rest, tx, log)), tx, log)) == True{} : Bool}
      %Equal.sym(Bool, M.UnwrapKey.eq(t, l, tx, log), False{}, e_eq) : {entry_is_redeemed(M.UnwrapStore.find.go(_, M.UnwrapEntry{t, l, amt, rh, red, rev}, M.UnwrapStore.find(M.UnwrapStore.mark_redeemed(rest, tx, log), tx, log))) == True{} : Bool}
      ih(
        (
          %e_eq : {M.UnwrapStore.has.go(M.UnwrapStore.find.go(_, M.UnwrapEntry{t, l, amt, rh, red, rev}, M.UnwrapStore.find(rest, tx, log))) == True{} : Bool}
          e_found
        )
      )

def mark_redeemed_entry(
  +store: +List<M.UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  e_found: {M.UnwrapStore.has(store, tx, log) == True{} : Bool}
) -> {entry_is_redeemed(M.UnwrapStore.find(M.UnwrapStore.mark_redeemed(store, tx, log), tx, log)) == True{} : Bool}:
  match store:
    case Nil{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(e_found))
    case Con{M.UnwrapEntry{t, l, amt, rh, red, rev}, rest}:
      mark_redeemed_entry_step(
        t, l, amt, rh, red, rev, rest, tx, log,
        M.UnwrapKey.eq(t, l, tx, log), {==}, e_found,
        f => mark_redeemed_entry(rest, tx, log, f)
      )

def redeemed_entry_to_already(
  +m: Maybe<&2, M.UnwrapEntry>,
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +d2: Nat,
  +own2: Bool,
  +now2: Nat,
  er: {entry_is_redeemed(m) == True{} : Bool}
) -> {L.is_redeem_err_already(M.Bridge.redeem.found(m, store, bal, tx, log, d2, own2, now2)) == True{} : Bool}:
  match m:
    case None{}:
      Empty.absurd({False{} == True{} : Bool}, N.false_is_not_true(er))
    case Some{M.UnwrapEntry{t, l, amt, rh, red, rev}}:
      match red:
        case True{}:
          {==}
        case False{}:
          Empty.absurd({L.is_redeem_err_already(M.Bridge.redeem.found(Some{M.UnwrapEntry{t, l, amt, rh, False{}, rev}}, store, bal, tx, log, d2, own2, now2)) == True{} : Bool}, N.false_is_not_true(er))

def mark_redeemed_find_already(
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +d2: Nat,
  +own2: Bool,
  +now2: Nat,
  e_found: {M.UnwrapStore.has(store, tx, log) == True{} : Bool}
) -> {L.is_redeem_err_already(M.Bridge.redeem(M.UnwrapStore.mark_redeemed(store, tx, log), bal, tx, log, d2, own2, now2)) == True{} : Bool}:
  redeemed_entry_to_already(
    M.UnwrapStore.find(M.UnwrapStore.mark_redeemed(store, tx, log), tx, log),
    M.UnwrapStore.mark_redeemed(store, tx, log),
    bal, tx, log, d2, own2, now2,
    mark_redeemed_entry(store, tx, log, e_found)
  )

def redeem_claim_once_funds(
  +short: Bool,
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat,
  +d2: Nat,
  +own2: Bool,
  +now2: Nat,
  has_t: {M.UnwrapStore.has(store, tx, log) == True{} : Bool}
) -> {L.redeem_after_ok_is_already(M.Bridge.redeem_payout.funds(short, store, bal, tx, log, amt), tx, log, d2, own2, now2) == True{} : Bool}:
  match short:
    case True{}:
      {==}
    case False{}:
      mark_redeemed_find_already(store, Nat.sub(bal, amt), tx, log, d2, own2, now2, has_t)

def redeem_claim_once_delay(
  +early: Bool,
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat,
  +own1: Bool,
  +d2: Nat,
  +own2: Bool,
  +now2: Nat,
  has_t: {M.UnwrapStore.has(store, tx, log) == True{} : Bool}
) -> {L.redeem_after_ok_is_already(M.Bridge.redeem.delay(early, store, bal, tx, log, amt, own1), tx, log, d2, own2, now2) == True{} : Bool}:
  match early:
    case True{}:
      {==}
    case False{}:
      match own1:
        case True{}:
          mark_redeemed_find_already(store, bal, tx, log, d2, own2, now2, has_t)
        case False{}:
          redeem_claim_once_funds(Nat.is_lt(bal, amt), store, bal, tx, log, amt, d2, own2, now2, has_t)

def redeem_claim_once_with_find(
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +d1: Nat,
  +d2: Nat,
  +own1: Bool,
  +own2: Bool,
  +now1: Nat,
  +now2: Nat,
  +found: Maybe<&2, M.UnwrapEntry>,
  +e_f: {M.UnwrapStore.find(store, tx, log) == found : Maybe<&2, M.UnwrapEntry>}
) -> {L.redeem_after_ok_is_already(M.Bridge.redeem(store, bal, tx, log, d1, own1, now1), tx, log, d2, own2, now2) == True{} : Bool}:
  match found:
    case None{}:
      %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), None{}, e_f) : {L.redeem_after_ok_is_already(M.Bridge.redeem.found(_, store, bal, tx, log, d1, own1, now1), tx, log, d2, own2, now2) == True{} : Bool}
      {==}
    case Some{M.UnwrapEntry{t, l, amt, rh, red, rev}}:
      match red:
        case True{}:
          %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), Some{M.UnwrapEntry{t, l, amt, rh, True{}, rev}}, e_f) : {L.redeem_after_ok_is_already(M.Bridge.redeem.found(_, store, bal, tx, log, d1, own1, now1), tx, log, d2, own2, now2) == True{} : Bool}
          {==}
        case False{}:
          match rev:
            case True{}:
              %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), Some{M.UnwrapEntry{t, l, amt, rh, False{}, True{}}}, e_f) : {L.redeem_after_ok_is_already(M.Bridge.redeem.found(_, store, bal, tx, log, d1, own1, now1), tx, log, d2, own2, now2) == True{} : Bool}
              {==}
            case False{}:
              %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), Some{M.UnwrapEntry{t, l, amt, rh, False{}, False{}}}, e_f) : {L.redeem_after_ok_is_already(M.Bridge.redeem.found(_, store, bal, tx, log, d1, own1, now1), tx, log, d2, own2, now2) == True{} : Bool}
              redeem_claim_once_delay(
                Nat.is_lt(Nat.sub(now1, rh), d1), store, bal, tx, log, amt, own1, d2, own2, now2,
                (
                  %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), Some{M.UnwrapEntry{t, l, amt, rh, False{}, False{}}}, e_f) : {M.UnwrapStore.has.go(_) == True{} : Bool}
                  {==}
                )
              )

def L.redeem_claim_once_and_revoke_permanent(store, bal, tx, log, d1, d2, own1, own2, now1, now2):
  r_ok = blocks_entry_to_not_ok(
    M.UnwrapStore.find(M.UnwrapStore.revoke(store, tx, log), tx, log),
    M.UnwrapStore.revoke(store, tx, log),
    bal, tx, log, d1, own1, now1,
    revoke_find_blocks_entry(store, tx, log)
  )
  c_ok = redeem_claim_once_with_find(store, bal, tx, log, d1, d2, own1, own2, now1, now2, M.UnwrapStore.find(store, tx, log), {==})
  bool_and_intro(
    Bool.not(L.is_redeem_ok(M.Bridge.redeem(M.UnwrapStore.revoke(store, tx, log), bal, tx, log, d1, own1, now1))),
    L.redeem_after_ok_is_already(M.Bridge.redeem(store, bal, tx, log, d1, own1, now1), tx, log, d2, own2, now2),
    r_ok,
    c_ok
  )

def redeem_payout_not_delay_funds(
  +short: Bool,
  +st: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat
) -> {Bool.not(L.is_redeem_err_delay(M.Bridge.redeem_payout.funds(short, st, bal, tx, log, amt))) == True{} : Bool}:
  match short:
    case True{}:
      {==}
    case False{}:
      {==}

def redeem_payout_not_delay(
  +st: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat,
  +owned: Bool
) -> {Bool.not(L.is_redeem_err_delay(M.Bridge.redeem_payout(st, bal, tx, log, amt, owned))) == True{} : Bool}:
  match owned:
    case True{}:
      {==}
    case False{}:
      redeem_payout_not_delay_funds(Nat.is_lt(bal, amt), st, bal, tx, log, amt)

def L.redeem_delay_boundary_uses_current_pair_delay(tx, log, amt, rh, delay, bal, owned):
  bool_and_intro(
    Bool.not(L.is_redeem_err_delay(M.Bridge.redeem(Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, delay, owned, Nat.add(rh, delay)))),
    L.is_redeem_err_delay(M.Bridge.redeem(Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, 1n+delay, owned, Nat.add(rh, delay))),
    (
      %Equal.sym(Bool, M.UnwrapKey.eq(tx, log, tx, log), True{}, bool_and_intro(Nat.is_eq(tx, tx), Nat.is_eq(log, log), nat_eq_refl(tx), nat_eq_refl(log))) : {Bool.not(L.is_redeem_err_delay(M.Bridge.redeem.found(M.UnwrapStore.find.go(_, M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, None{}), Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, delay, owned, Nat.add(rh, delay)))) == True{} : Bool}
      %Equal.sym(Nat, Nat.sub(Nat.add(rh, delay), rh), delay, sub_add_cancel_l(rh, delay)) : {Bool.not(L.is_redeem_err_delay(M.Bridge.redeem.delay(Nat.is_lt(_, delay), Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, amt, owned))) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_lt(delay, delay), False{}, nat_lt_irrefl(delay)) : {Bool.not(L.is_redeem_err_delay(M.Bridge.redeem.delay(_, Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, amt, owned))) == True{} : Bool}
      redeem_payout_not_delay(Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, amt, owned)
    ),
    (
      %Equal.sym(Bool, M.UnwrapKey.eq(tx, log, tx, log), True{}, bool_and_intro(Nat.is_eq(tx, tx), Nat.is_eq(log, log), nat_eq_refl(tx), nat_eq_refl(log))) : {L.is_redeem_err_delay(M.Bridge.redeem.found(M.UnwrapStore.find.go(_, M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, None{}), Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, 1n+delay, owned, Nat.add(rh, delay))) == True{} : Bool}
      %Equal.sym(Nat, Nat.sub(Nat.add(rh, delay), rh), delay, sub_add_cancel_l(rh, delay)) : {L.is_redeem_err_delay(M.Bridge.redeem.delay(Nat.is_lt(_, 1n+delay), Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, amt, owned)) == True{} : Bool}
      %Equal.sym(Bool, Nat.is_lt(delay, 1n+delay), True{}, nat_lt_succ_self(delay)) : {L.is_redeem_err_delay(M.Bridge.redeem.delay(_, Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, amt, owned)) == True{} : Bool}
      {==}
    )
  )

def redeem_non_owned_payout_conserved(
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat,
  +lt_val: Bool,
  +e_lt: {Nat.is_lt(bal, amt) == lt_val : Bool}
) -> {L.redeem_non_owned_conserved(bal, M.Bridge.redeem_payout(store, bal, tx, log, amt, False{})) == True{} : Bool}:
  match lt_val:
    case True{}:
      %Equal.sym(Bool, Nat.is_lt(bal, amt), True{}, e_lt) : {L.redeem_non_owned_conserved(bal, M.Bridge.redeem_payout.funds(_, store, bal, tx, log, amt)) == True{} : Bool}
      {==}
    case False{}:
      %Equal.sym(Bool, Nat.is_lt(bal, amt), False{}, e_lt) : {L.redeem_non_owned_conserved(bal, M.Bridge.redeem_payout.funds(_, store, bal, tx, log, amt)) == True{} : Bool}
      ge = lt_false_to_ge(bal, amt, e_lt)
      sum_eq = add_sub_cancel_le(amt, bal, ge)
      %Equal.sym(Nat, Nat.add(Nat.sub(bal, amt), amt), bal, sum_eq) : {Nat.is_eq(_, bal) == True{} : Bool}
      nat_eq_refl(bal)

def redeem_non_owned_delay(
  +early: Bool,
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +amt: Nat
) -> {L.redeem_non_owned_conserved(bal, M.Bridge.redeem.delay(early, store, bal, tx, log, amt, False{})) == True{} : Bool}:
  match early:
    case True{}:
      {==}
    case False{}:
      redeem_non_owned_payout_conserved(store, bal, tx, log, amt, Nat.is_lt(bal, amt), {==})

def redeem_non_owned_with_find(
  +store: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +delay: Nat,
  +now: Nat,
  +found: Maybe<&2, M.UnwrapEntry>,
  +e_f: {M.UnwrapStore.find(store, tx, log) == found : Maybe<&2, M.UnwrapEntry>}
) -> {L.redeem_non_owned_conserved(bal, M.Bridge.redeem(store, bal, tx, log, delay, False{}, now)) == True{} : Bool}:
  match found:
    case None{}:
      %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), None{}, e_f) : {L.redeem_non_owned_conserved(bal, M.Bridge.redeem.found(_, store, bal, tx, log, delay, False{}, now)) == True{} : Bool}
      {==}
    case Some{M.UnwrapEntry{t, l, amt, rh, red, rev}}:
      match red:
        case True{}:
          %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), Some{M.UnwrapEntry{t, l, amt, rh, True{}, rev}}, e_f) : {L.redeem_non_owned_conserved(bal, M.Bridge.redeem.found(_, store, bal, tx, log, delay, False{}, now)) == True{} : Bool}
          {==}
        case False{}:
          match rev:
            case True{}:
              %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), Some{M.UnwrapEntry{t, l, amt, rh, False{}, True{}}}, e_f) : {L.redeem_non_owned_conserved(bal, M.Bridge.redeem.found(_, store, bal, tx, log, delay, False{}, now)) == True{} : Bool}
              {==}
            case False{}:
              %Equal.sym(Maybe<&2, M.UnwrapEntry>, M.UnwrapStore.find(store, tx, log), Some{M.UnwrapEntry{t, l, amt, rh, False{}, False{}}}, e_f) : {L.redeem_non_owned_conserved(bal, M.Bridge.redeem.found(_, store, bal, tx, log, delay, False{}, now)) == True{} : Bool}
              redeem_non_owned_delay(Nat.is_lt(Nat.sub(now, rh), delay), store, bal, tx, log, amt)

def L.redeem_non_owned_balance_conservation(store, bal, tx, log, delay, now):
  redeem_non_owned_with_find(store, bal, tx, log, delay, now, M.UnwrapStore.find(store, tx, log), {==})

# =============================================================================
# D5 Proofs (Laws 19-22)
# =============================================================================

def clamp_pct_le_100(+over: Bool, +df: Nat) -> {Nat.is_le(M.Swap.clamp_pct(over, df), 100n) == True{} : Bool}:
  match over:
    case True{}:
      {==}
    case False{}:
      sub_le_self(100n, df)

def decay_pct_go_le_100(+before: Bool, +e: Nat) -> {Nat.is_le(M.Swap.decay_pct.go(before, e), 100n) == True{} : Bool}:
  match before:
    case True{}:
      {==}
    case False{}:
      clamp_pct_le_100(
        Nat.is_gt(Nat.mul(10n, Nat.div(Nat.add(Nat.sub(e, 90n), 1n), 30n)), 100n),
        Nat.mul(10n, Nat.div(Nat.add(Nat.sub(e, 90n), 1n), 30n))
      )

def decay_pct_le_100(+e: Nat) -> {Nat.is_le(M.Swap.decay_pct(e), 100n) == True{} : Bool}:
  decay_pct_go_le_100(Nat.is_lt(e, 90n), e)

def apply_decay_le_amt(+amt: Nat, +e: Nat) -> {Nat.is_le(M.Swap.apply_decay(amt, e), amt) == True{} : Bool}:
  div_mul_le_self(amt, M.Swap.decay_pct(e), 99n, decay_pct_le_100(e))

def clamp_pct_anti(
  +x: Nat,
  +y: Nat,
  le: {Nat.is_le(x, y) == True{} : Bool},
  +gx: Bool,
  ex: {Nat.is_gt(x, 100n) == gx : Bool},
  +gy: Bool,
  ey: {Nat.is_gt(y, 100n) == gy : Bool}
) -> {Nat.is_le(M.Swap.clamp_pct(gy, y), M.Swap.clamp_pct(gx, x)) == True{} : Bool}:
  match gx gy:
    case _ True{}:
      A.le_zero(M.Swap.clamp_pct(gx, x))
    case True{} False{}:
      lt1 = Equal.trans(Bool, Nat.is_lt(100n, x), Nat.is_gt(x, 100n), True{}, Equal.sym(Bool, Nat.is_gt(x, 100n), Nat.is_lt(100n, x), A.cmp_swap_lt_gt(x, 100n)), ex)
      le_101_x = lt_true_to_succ_le(100n, x, lt1)
      le_101_y = A.le_trans(101n, x, y, le_101_x, le)
      le_y_100 = gt_false_to_le(y, 100n, ey)
      bad = A.le_trans(101n, y, 100n, le_101_y, le_y_100)
      Empty.absurd({Nat.is_le(Nat.sub(100n, y), 0n) == True{} : Bool}, N.false_is_not_true(bad))
    case False{} False{}:
      A.le_sub_anti(100n, x, y, le)

def decay_pct_anti_cases(
  +e1: Nat,
  +e2: Nat,
  le: {Nat.is_le(e1, e2) == True{} : Bool},
  +lt1: Bool,
  e_lt1: {Nat.is_lt(e1, 90n) == lt1 : Bool},
  +lt2: Bool,
  e_lt2: {Nat.is_lt(e2, 90n) == lt2 : Bool}
) -> {Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct(e1)) == True{} : Bool}:
  match lt1:
    case True{}:
      %Equal.sym(Bool, Nat.is_lt(e1, 90n), True{}, e_lt1) : {Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct.go(_, e1)) == True{} : Bool}
      decay_pct_le_100(e2)
    case False{}:
      match lt2:
        case True{}:
          le_90_e1 = lt_false_to_ge(e1, 90n, e_lt1)
          le_90_e2 = A.le_trans(90n, e1, e2, le_90_e1, le)
          le_e2_89 = lt_true_to_succ_le(e2, 90n, e_lt2)
          bad = A.le_trans(91n, 1n+e2, 90n, le_90_e2, le_e2_89)
          Empty.absurd({Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct(e1)) == True{} : Bool}, N.false_is_not_true(bad))
        case False{}:
          %Equal.sym(Bool, Nat.is_lt(e1, 90n), False{}, e_lt1) : {Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct.go(_, e1)) == True{} : Bool}
          %Equal.sym(Bool, Nat.is_lt(e2, 90n), False{}, e_lt2) : {Nat.is_le(M.Swap.decay_pct.go(_, e2), M.Swap.decay_pct.go(False{}, e1)) == True{} : Bool}
          sub_le = sub_mono_l(90n, e1, e2, le)
          add_le = A.le_add_mono(Nat.sub(e1, 90n), Nat.sub(e2, 90n), 1n, 1n, sub_le, {==})
          nt_le = A.div_mono_dividend(Nat.add(Nat.sub(e1, 90n), 1n), Nat.add(Nat.sub(e2, 90n), 1n), 30n, add_le)
          df_le = A.le_mul_mono_l(10n, Nat.div(Nat.add(Nat.sub(e1, 90n), 1n), 30n), Nat.div(Nat.add(Nat.sub(e2, 90n), 1n), 30n), nt_le)
          clamp_pct_anti(
            Nat.mul(10n, Nat.div(Nat.add(Nat.sub(e1, 90n), 1n), 30n)),
            Nat.mul(10n, Nat.div(Nat.add(Nat.sub(e2, 90n), 1n), 30n)),
            df_le,
            Nat.is_gt(Nat.mul(10n, Nat.div(Nat.add(Nat.sub(e1, 90n), 1n), 30n)), 100n),
            {==},
            Nat.is_gt(Nat.mul(10n, Nat.div(Nat.add(Nat.sub(e2, 90n), 1n), 30n)), 100n),
            {==}
          )

def L.swap_decay_exact_schedule_bounds_and_monotonic(e1, e2, amt, le):
  pb = decay_pct_le_100(e1)
  ab = apply_decay_le_amt(amt, e1)
  mul_le = A.le_mul_mono_l(amt, M.Swap.decay_pct(e2), M.Swap.decay_pct(e1), decay_pct_anti_cases(e1, e2, le, Nat.is_lt(e1, 90n), {==}, Nat.is_lt(e2, 90n), {==}))
  am = A.div_mono_dividend(Nat.mul(amt, M.Swap.decay_pct(e2)), Nat.mul(amt, M.Swap.decay_pct(e1)), 100n, mul_le)
  b1 = bool_and_intro(
    Nat.is_le(M.Swap.apply_decay(amt, e2), M.Swap.apply_decay(amt, e1)),
    Bool.and(Nat.is_eq(M.Swap.decay_pct(118n), 100n), Nat.is_eq(M.Swap.decay_pct(119n), 90n)),
    am,
    {==}
  )
  b2 = bool_and_intro(
    Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct(e1)),
    Bool.and(Nat.is_le(M.Swap.apply_decay(amt, e2), M.Swap.apply_decay(amt, e1)), Bool.and(Nat.is_eq(M.Swap.decay_pct(118n), 100n), Nat.is_eq(M.Swap.decay_pct(119n), 90n))),
    decay_pct_anti_cases(e1, e2, le, Nat.is_lt(e1, 90n), {==}, Nat.is_lt(e2, 90n), {==}),
    b1
  )
  b3 = bool_and_intro(
    Nat.is_le(M.Swap.apply_decay(amt, e1), amt),
    Bool.and(Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct(e1)), Bool.and(Nat.is_le(M.Swap.apply_decay(amt, e2), M.Swap.apply_decay(amt, e1)), Bool.and(Nat.is_eq(M.Swap.decay_pct(118n), 100n), Nat.is_eq(M.Swap.decay_pct(119n), 90n)))),
    ab,
    b2
  )
  bool_and_intro(
    Nat.is_le(M.Swap.decay_pct(e1), 100n),
    Bool.and(Nat.is_le(M.Swap.apply_decay(amt, e1), amt), Bool.and(Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct(e1)), Bool.and(Nat.is_le(M.Swap.apply_decay(amt, e2), M.Swap.apply_decay(amt, e1)), Bool.and(Nat.is_eq(M.Swap.decay_pct(118n), 100n), Nat.is_eq(M.Swap.decay_pct(119n), 90n))))),
    pb,
    b3
  )

def swap_zero_goal(+entries: +List<M.SwapEntry>, +key_id: Nat, +found: Maybe<&2, M.SwapEntry>) -> Bool:
  match found:
    case None{}:
      True{}
    case Some{_}:
      L.check_swap_zeroed(M.SwapStore.lookup(M.SwapStore.zero(entries, key_id), key_id))

def swap_zero_lookup_cons(
  +k: Nat,
  +z: Nat,
  +q: Nat,
  +rest: +List<M.SwapEntry>,
  +key_id: Nat,
  +found: Maybe<&2, M.SwapEntry>,
  +eq: Bool,
  +e_eq: {Nat.is_eq(k, key_id) == eq : Bool},
  +e_f: {M.SwapStore.lookup(Con{M.SwapEntry{k, z, q}, rest}, key_id) == found : Maybe<&2, M.SwapEntry>},
  ih: {M.SwapStore.lookup(rest, key_id) == found : Maybe<&2, M.SwapEntry>} -> {swap_zero_goal(rest, key_id, found) == True{} : Bool}
) -> {swap_zero_goal(Con{M.SwapEntry{k, z, q}, rest}, key_id, found) == True{} : Bool}:
  match found:
    case None{}:
      {==}
    case Some{fe}:
      match eq:
        case True{}:
          %Equal.sym(Bool, Nat.is_eq(k, key_id), True{}, e_eq) : {L.check_swap_zeroed(M.SwapStore.lookup(M.SwapStore.zero.go(_, k, z, q, M.SwapStore.zero(rest, key_id)), key_id)) == True{} : Bool}
          %Equal.sym(Bool, Nat.is_eq(k, key_id), True{}, e_eq) : {L.check_swap_zeroed(M.SwapStore.lookup.go(_, M.SwapEntry{k, 0n, 0n}, M.SwapStore.lookup(M.SwapStore.zero(rest, key_id), key_id))) == True{} : Bool}
          {==}
        case False{}:
          %Equal.sym(Bool, Nat.is_eq(k, key_id), False{}, e_eq) : {L.check_swap_zeroed(M.SwapStore.lookup(M.SwapStore.zero.go(_, k, z, q, M.SwapStore.zero(rest, key_id)), key_id)) == True{} : Bool}
          %Equal.sym(Bool, Nat.is_eq(k, key_id), False{}, e_eq) : {L.check_swap_zeroed(M.SwapStore.lookup.go(_, M.SwapEntry{k, z, q}, M.SwapStore.lookup(M.SwapStore.zero(rest, key_id), key_id))) == True{} : Bool}
          ih(
            (
              %e_eq : {M.SwapStore.lookup.go(_, M.SwapEntry{k, z, q}, M.SwapStore.lookup(rest, key_id)) == Some{fe} : Maybe<&2, M.SwapEntry>}
              e_f
            )
          )

def is_some_swap(+m: Maybe<&2, M.SwapEntry>) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{_}:
      True{}

def swap_zero_lookup_is_zero(
  +entries: +List<M.SwapEntry>,
  +key_id: Nat,
  +found: Maybe<&2, M.SwapEntry>,
  +e_f: {M.SwapStore.lookup(entries, key_id) == found : Maybe<&2, M.SwapEntry>}
) -> {swap_zero_goal(entries, key_id, found) == True{} : Bool}:
  match entries:
    case Nil{}:
      match found:
        case None{}:
          {==}
        case Some{e}:
          Empty.absurd(
            {False{} == True{} : Bool},
            A.true_is_not_false(
              (
                %e_f : {is_some_swap(_) == False{} : Bool}
                {==}
              )
            )
          )
    case Con{M.SwapEntry{k, z, q}, rest}:
      swap_zero_lookup_cons(
        k, z, q, rest, key_id, found, Nat.is_eq(k, key_id), {==}, e_f,
        ef => swap_zero_lookup_is_zero(rest, key_id, found, ef)
      )

def swap_zero_replay_fails_from_lookup(
  +entries1: +List<M.SwapEntry>,
  +key_id: Nat,
  +sender2: Nat,
  +epoch2: Nat,
  +lu: Maybe<&2, M.SwapEntry>,
  e_lu: {M.SwapStore.lookup(entries1, key_id) == lu : Maybe<&2, M.SwapEntry>},
  e_zero: {L.check_swap_zeroed(lu) == True{} : Bool}
) -> {L.is_swap_non_existent(M.Swap.retrieve(entries1, key_id, sender2, sender2, True{}, 0n, epoch2)) == True{} : Bool}:
  match lu:
    case None{}:
      seq = nat_eq_refl(sender2)
      %Equal.sym(Bool, Nat.is_eq(sender2, sender2), True{}, seq) : {L.is_swap_non_existent(M.Swap.retrieve.sig(_, entries1, key_id, epoch2)) == True{} : Bool}
      %Equal.sym(Maybe<&2, M.SwapEntry>, M.SwapStore.lookup(entries1, key_id), None{}, e_lu) : {L.is_swap_non_existent(M.Swap.retrieve.found(_, entries1, key_id, epoch2)) == True{} : Bool}
      {==}
    case Some{M.SwapEntry{k1, z1, q1}}:
      seq = nat_eq_refl(sender2)
      %Equal.sym(Bool, Nat.is_eq(sender2, sender2), True{}, seq) : {L.is_swap_non_existent(M.Swap.retrieve.sig(_, entries1, key_id, epoch2)) == True{} : Bool}
      %Equal.sym(Maybe<&2, M.SwapEntry>, M.SwapStore.lookup(entries1, key_id), Some{M.SwapEntry{k1, z1, q1}}, e_lu) : {L.is_swap_non_existent(M.Swap.retrieve.found(_, entries1, key_id, epoch2)) == True{} : Bool}
      %Equal.sym(Bool, Bool.and(Nat.is_eq(z1, 0n), Nat.is_eq(q1, 0n)), True{}, e_zero) : {L.is_swap_non_existent(M.Swap.retrieve.nonempty(_, entries1, key_id, z1, q1, epoch2)) == True{} : Bool}
      {==}

def swap_retrieve_law20_nonempty(
  +empty: Bool,
  +entries: +List<M.SwapEntry>,
  +key_id: Nat,
  +k: Nat,
  +z: Nat,
  +q: Nat,
  +sender2: Nat,
  +epoch1: Nat,
  +epoch2: Nat,
  +e_f: {M.SwapStore.lookup(entries, key_id) == Some{M.SwapEntry{k, z, q}} : Maybe<&2, M.SwapEntry>}
) -> {L.swap_ok_conserved_and_claim_once(entries, key_id, sender2, epoch2, M.Swap.retrieve.nonempty(empty, entries, key_id, z, q, epoch1)) == True{} : Bool}:
  match empty:
    case True{}:
      {==}
    case False{}:
      replay = swap_zero_replay_fails_from_lookup(
        M.SwapStore.zero(entries, key_id), key_id, sender2, epoch2,
        M.SwapStore.lookup(M.SwapStore.zero(entries, key_id), key_id), {==},
        swap_zero_lookup_is_zero(entries, key_id, Some{M.SwapEntry{k, z, q}}, e_f)
      )
      tail_ok = bool_and_intro(
        L.check_swap_zeroed(M.SwapStore.lookup(M.SwapStore.zero(entries, key_id), key_id)),
        L.is_swap_non_existent(M.Swap.retrieve(M.SwapStore.zero(entries, key_id), key_id, sender2, sender2, True{}, 0n, epoch2)),
        swap_zero_lookup_is_zero(entries, key_id, Some{M.SwapEntry{k, z, q}}, e_f),
        replay
      )
      bool_and_intro(
        L.check_swap_bounds(M.SwapStore.lookup(entries, key_id), M.Swap.apply_decay(z, epoch1), M.Swap.apply_decay(q, epoch1)),
        Bool.and(L.check_swap_zeroed(M.SwapStore.lookup(M.SwapStore.zero(entries, key_id), key_id)), L.is_swap_non_existent(M.Swap.retrieve(M.SwapStore.zero(entries, key_id), key_id, sender2, sender2, True{}, 0n, epoch2))),
        (
          %Equal.sym(Maybe<&2, M.SwapEntry>, M.SwapStore.lookup(entries, key_id), Some{M.SwapEntry{k, z, q}}, e_f) : {L.check_swap_bounds(_, M.Swap.apply_decay(z, epoch1), M.Swap.apply_decay(q, epoch1)) == True{} : Bool}
          bool_and_intro(Nat.is_le(M.Swap.apply_decay(z, epoch1), z), Nat.is_le(M.Swap.apply_decay(q, epoch1), q), apply_decay_le_amt(z, epoch1), apply_decay_le_amt(q, epoch1))
        ),
        tail_ok
      )

def swap_retrieve_law20_with_lookup(
  +sig_ok: Bool,
  +entries: +List<M.SwapEntry>,
  +key_id: Nat,
  +sender2: Nat,
  +epoch1: Nat,
  +epoch2: Nat,
  +found: Maybe<&2, M.SwapEntry>,
  +e_f: {M.SwapStore.lookup(entries, key_id) == found : Maybe<&2, M.SwapEntry>}
) -> {L.swap_ok_conserved_and_claim_once(entries, key_id, sender2, epoch2, M.Swap.retrieve.sig(sig_ok, entries, key_id, epoch1)) == True{} : Bool}:
  match sig_ok:
    case False{}:
      {==}
    case True{}:
      match found:
        case None{}:
          %Equal.sym(Maybe<&2, M.SwapEntry>, M.SwapStore.lookup(entries, key_id), None{}, e_f) : {L.swap_ok_conserved_and_claim_once(entries, key_id, sender2, epoch2, M.Swap.retrieve.found(_, entries, key_id, epoch1)) == True{} : Bool}
          {==}
        case Some{M.SwapEntry{k, z, q}}:
          %Equal.sym(Maybe<&2, M.SwapEntry>, M.SwapStore.lookup(entries, key_id), Some{M.SwapEntry{k, z, q}}, e_f) : {L.swap_ok_conserved_and_claim_once(entries, key_id, sender2, epoch2, M.Swap.retrieve.found(_, entries, key_id, epoch1)) == True{} : Bool}
          swap_retrieve_law20_nonempty(Bool.and(Nat.is_eq(z, 0n), Nat.is_eq(q, 0n)), entries, key_id, k, z, q, sender2, epoch1, epoch2, e_f)

def L.swap_retrieve_assets_claim_once_zeroes_entry_and_conserves_mint(
  entries, key_id, sender, sender2, sig_addr, sig_ok, send_amt, epoch1, epoch2
):
  match send_amt:
    case 1n+_:
      {==}
    case 0n:
      swap_retrieve_law20_with_lookup(Bool.and(sig_ok, Nat.is_eq(sig_addr, sender)), entries, key_id, sender2, epoch1, epoch2, M.SwapStore.lookup(entries, key_id), {==})

def swap_sig_rej_case(
  +entries: +List<M.SwapEntry>,
  +key_id: Nat,
  +sender: Nat,
  +sig_addr: Nat,
  +sig_ok: Bool,
  +epoch: Nat,
  +ok_sig: Bool,
  e: {Bool.and(sig_ok, Nat.is_eq(sig_addr, sender)) == ok_sig : Bool}
) -> {L.check_swap_sig_rej(ok_sig, M.Swap.retrieve(entries, key_id, sender, sig_addr, sig_ok, 0n, epoch)) == True{} : Bool}:
  match ok_sig:
    case True{}:
      {==}
    case False{}:
      %Equal.sym(Bool, Bool.and(sig_ok, Nat.is_eq(sig_addr, sender)), False{}, e) : {L.check_swap_sig_rej(False{}, M.Swap.retrieve.sig(_, entries, key_id, epoch)) == True{} : Bool}
      {==}

def L.swap_retrieve_assets_requires_address_bound_signature_and_zero_amount(
  entries, key_id, sender, sig_addr, sig_ok, extra, epoch
):
  swap_sig_rej_case(entries, key_id, sender, sig_addr, sig_ok, epoch, Bool.and(sig_ok, Nat.is_eq(sig_addr, sender)), {==})

def clamp_pct_ge_100(
  +x: Nat,
  le: {Nat.is_le(100n, x) == True{} : Bool},
  +gx: Bool,
  ex: {Nat.is_gt(x, 100n) == gx : Bool}
) -> {M.Swap.clamp_pct(gx, x) == 0n : Nat}:
  match gx:
    case True{}:
      {==}
    case False{}:
      sub_zero_ge(x, 100n, le)

def add_one_299(+extra_e: Nat) -> {Nat.add(Nat.add(299n, extra_e), 1n) == Nat.add(300n, extra_e) : Nat}:
  %Equal.sym(Nat, Nat.add(Nat.add(299n, extra_e), 1n), 1n+Nat.add(Nat.add(299n, extra_e), 0n), add_succ_r(Nat.add(299n, extra_e), 0n)) : {_ == Nat.add(300n, extra_e) : Nat}
  %Equal.sym(Nat, Nat.add(Nat.add(299n, extra_e), 0n), Nat.add(299n, extra_e), add_zero_r(Nat.add(299n, extra_e))) : {1n+_ == Nat.add(300n, extra_e) : Nat}
  {==}

def decay_pct_389_plus(+extra_e: Nat) -> {M.Swap.decay_pct(Nat.add(389n, extra_e)) == 0n : Nat}:
  lt_f = lt_add_self_false(90n, Nat.add(299n, extra_e))
  sc = sub_add_cancel_l(90n, Nat.add(299n, extra_e))
  num_eq = add_one_299(extra_e)
  le_300 = A.le_add_r(300n, extra_e)
  nt_ge_10 = A.div_mono_dividend(300n, Nat.add(300n, extra_e), 30n, le_300)
  df_ge_100 = A.le_mul_mono_l(10n, 10n, Nat.div(Nat.add(300n, extra_e), 30n), nt_ge_10)
  cl = clamp_pct_ge_100(
    Nat.mul(10n, Nat.div(Nat.add(300n, extra_e), 30n)),
    df_ge_100,
    Nat.is_gt(Nat.mul(10n, Nat.div(Nat.add(300n, extra_e), 30n)), 100n),
    {==}
  )
  %Equal.sym(Bool, Nat.is_lt(Nat.add(389n, extra_e), 90n), False{}, lt_f) : {M.Swap.decay_pct.go(_, Nat.add(389n, extra_e)) == 0n : Nat}
  %Equal.sym(Nat, Nat.sub(Nat.add(389n, extra_e), 90n), Nat.add(299n, extra_e), sc) : {M.Swap.clamp_pct(Nat.is_gt(Nat.mul(10n, Nat.div(Nat.add(_, 1n), 30n)), 100n), Nat.mul(10n, Nat.div(Nat.add(_, 1n), 30n))) == 0n : Nat}
  %Equal.sym(Nat, Nat.add(Nat.add(299n, extra_e), 1n), Nat.add(300n, extra_e), num_eq) : {M.Swap.clamp_pct(Nat.is_gt(Nat.mul(10n, Nat.div(_, 30n)), 100n), Nat.mul(10n, Nat.div(_, 30n))) == 0n : Nat}
  cl

def mul_zero_div_100(+a: Nat, +e: Nat, ez: {M.Swap.decay_pct(e) == 0n : Nat}) -> {M.Swap.apply_decay(a, e) == 0n : Nat}:
  %Equal.sym(Nat, M.Swap.decay_pct(e), 0n, ez) : {Nat.div(Nat.mul(a, _), 100n) == 0n : Nat}
  %Equal.sym(Nat, Nat.mul(a, 0n), 0n, A.mul_zero_r(a)) : {Nat.div(_, 100n) == 0n : Nat}
  {==}

def L.swap_decayed_to_zero_emits_no_mint_and_still_marks_claimed(key_id, z, q, sender, extra_e):
  mz = mul_zero_div_100(1n+z, Nat.add(389n, extra_e), decay_pct_389_plus(extra_e))
  mq = mul_zero_div_100(q, Nat.add(389n, extra_e), decay_pct_389_plus(extra_e))
  %Equal.sym(Bool, Nat.is_eq(sender, sender), True{}, nat_eq_refl(sender)) : {L.check_swap_zero_decay(key_id, sender, M.Swap.retrieve.sig(_, Con{M.SwapEntry{key_id, 1n+z, q}, Nil{}}, key_id, Nat.add(389n, extra_e))) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_eq(key_id, key_id), True{}, nat_eq_refl(key_id)) : {L.check_swap_zero_decay(key_id, sender, M.Swap.retrieve.found(M.SwapStore.lookup.go(_, M.SwapEntry{key_id, 1n+z, q}, None{}), Con{M.SwapEntry{key_id, 1n+z, q}, Nil{}}, key_id, Nat.add(389n, extra_e))) == True{} : Bool}
  %Equal.sym(Nat, M.Swap.apply_decay(1n+z, Nat.add(389n, extra_e)), 0n, mz) : {L.check_swap_zero_decay(key_id, sender, M.SwapOk{M.SwapStore.zero(Con{M.SwapEntry{key_id, 1n+z, q}, Nil{}}, key_id), _, M.Swap.apply_decay(q, Nat.add(389n, extra_e)), Nat.add(M.Swap.mint_flag(_), M.Swap.mint_flag(M.Swap.apply_decay(q, Nat.add(389n, extra_e))))}) == True{} : Bool}
  %Equal.sym(Nat, M.Swap.apply_decay(q, Nat.add(389n, extra_e)), 0n, mq) : {L.check_swap_zero_decay(key_id, sender, M.SwapOk{M.SwapStore.zero(Con{M.SwapEntry{key_id, 1n+z, q}, Nil{}}, key_id), 0n, _, Nat.add(0n, M.Swap.mint_flag(_))}) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_eq(key_id, key_id), True{}, nat_eq_refl(key_id)) : {L.is_swap_non_existent(M.Swap.retrieve(M.SwapStore.zero.go(_, key_id, 1n+z, q, Nil{}), key_id, sender, sender, True{}, 0n, 0n)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_eq(sender, sender), True{}, nat_eq_refl(sender)) : {L.is_swap_non_existent(M.Swap.retrieve.sig(_, Con{M.SwapEntry{key_id, 0n, 0n}, Nil{}}, key_id, 0n)) == True{} : Bool}
  %Equal.sym(Bool, Nat.is_eq(key_id, key_id), True{}, nat_eq_refl(key_id)) : {L.is_swap_non_existent(M.Swap.retrieve.found(M.SwapStore.lookup.go(_, M.SwapEntry{key_id, 0n, 0n}, None{}), Con{M.SwapEntry{key_id, 0n, 0n}, Nil{}}, key_id, 0n)) == True{} : Bool}
  {==}
