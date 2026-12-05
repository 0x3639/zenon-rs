import Base
import ./bridge_swap.bend as M

# Twenty-two laws on the Bridge & Swap formal model (bridge_swap.bend),
# covering five domains (D1-D5):
#   D1 (Laws 1-4):   Guardian nomination & emergency administrator majority
#   D2 (Laws 5-9):   TimeChallenge, Halt/Unhalt cooldown, Emergency & readiness
#   D3 (Laws 10-13): PR #347 TSS key rotation & post-DP signature length
#   D4 (Laws 14-18): Wrap/Unwrap/Revoke/Redeem fee & balance conservation
#   D5 (Laws 19-22): Swap decay schedule, address-bound sig & claim-once

# Helpers used strictly inside law statements
# -------------------------------------------

def bool_eq(+a: Bool, +b: Bool) -> Bool:
  match a b:
    case False{} False{}:
      True{}
    case True{} True{}:
      True{}
    case _ _:
      False{}

def is_err_not_emergency(+o: M.ProposeOut) -> Bool:
  match o:
    case M.ErrNotEmergency{}:
      True{}
    case _:
      False{}

def is_err_not_guardian(+o: M.ProposeOut) -> Bool:
  match o:
    case M.ErrNotGuardian{}:
      True{}
    case _:
      False{}

def check_non_guard(+has: Bool, +o: M.ProposeOut) -> Bool:
  match has:
    case True{}:
      True{}
    case False{}:
      is_err_not_guardian(o)

def check_elected_resets(+proposed: Nat, +o: M.ProposeOut) -> Bool:
  match o:
    case M.ProposeElected{M.GuardianState{new_admin, new_slots}}:
      Bool.and(Nat.is_eq(new_admin, proposed), M.Slots.all_votes_zero(new_slots))
    case _:
      True{}

def check_tc_outcome(+due: Bool, +o: M.TcOut) -> Bool:
  match due:
    case True{}:
      match o:
        case M.TcReady{M.TimeChallenge{False{}, 0n, 0n}}:
          True{}
        case _:
          False{}
    case False{}:
      match o:
        case M.TcNotDue{}:
          True{}
        case _:
          False{}

def is_halt_already(+o: M.HaltOut) -> Bool:
  match o:
    case M.HaltErrAlready{}:
      True{}
    case _:
      False{}

def is_halt_ok_with_nonce(+want_nonce: Nat, +o: M.HaltOut) -> Bool:
  match o:
    case M.HaltOk{M.BridgeSec{_, _, True{}, _, _, _, _, n, _}}:
      Nat.is_eq(n, want_nonce)
    case _:
      False{}

def check_tss_halt(+is_admin: Bool, +want_nonce: Nat, +o: M.HaltOut) -> Bool:
  match is_admin:
    case True{}:
      True{}
    case False{}:
      is_halt_ok_with_nonce(want_nonce, o)

def is_unhalt_not_halted(+o: M.UnhaltOut) -> Bool:
  match o:
    case M.UnhaltErrNotHalted{}:
      True{}
    case _:
      False{}

def check_unhalt_window(+u_at: Nat, +udur: Nat, +h: Nat, +o: M.UnhaltOut) -> Bool:
  match o:
    case M.UnhaltOk{ns}:
      bool_eq(M.Bridge.is_halted(ns, h), Nat.is_le(h, Nat.add(u_at, udur)))
    case _:
      False{}

def is_emerg_no_sec(+o: M.EmergOut) -> Bool:
  match o:
    case M.EmergErrNoSecurity{}:
      True{}
    case _:
      False{}

def is_emerg_ok(+o: M.EmergOut) -> Bool:
  match o:
    case M.EmergOk{M.BridgeSec{a1, _, h1, _, _, _, t1, _, _}}:
      Bool.and(Nat.is_eq(a1, 0n), Bool.and(h1, Bool.not(t1)))
    case _:
      False{}

def is_rot_err_curve(+o: M.TssRotOut) -> Bool:
  match o:
    case M.RotErrCurve{}:
      True{}
    case _:
      False{}

def check_rot_non_admin(+akg: Bool, +both_sigs: Bool, +nonce: Nat, +o: M.TssRotOut) -> Bool:
  match akg:
    case False{}:
      match o:
        case M.RotErrNotAllowed{}:
          True{}
        case _:
          False{}
    case True{}:
      match both_sigs:
        case False{}:
          match o:
            case M.RotErrSig{}:
              True{}
            case _:
              False{}
        case True{}:
          match o:
            case M.RotOk{M.BridgeSec{_, _, _, _, _, False{}, True{}, n1, _}, _, _}:
              Nat.is_eq(n1, 1n+nonce)
            case _:
              False{}

def is_rot_admin_ok(+nonce: Nat, +o: M.TssRotOut) -> Bool:
  match o:
    case M.RotOk{M.BridgeSec{_, _, _, _, _, False{}, True{}, n1, _}, M.TimeChallenge{False{}, 0n, 0n}, _}:
      Nat.is_eq(n1, nonce)
    case _:
      False{}

def is_redeem_err_delay(+o: M.RedeemOut) -> Bool:
  match o:
    case M.RedeemErrDelay{}:
      True{}
    case _:
      False{}

def is_redeem_ok(+o: M.RedeemOut) -> Bool:
  match o:
    case M.RedeemOk{_, _, _, _}:
      True{}
    case _:
      False{}

def is_redeem_err_already(+o: M.RedeemOut) -> Bool:
  match o:
    case M.RedeemErrAlready{}:
      True{}
    case _:
      False{}

def wrap_conserved(+amount: Nat, +owned: Bool, +o: Maybe<&2, M.WrapOut>) -> Bool:
  match owned o:
    case _ None{}:
      False{}
    case True{} Some{M.WrapOut{fee, burned, locked}}:
      Bool.and(Nat.is_le(fee, amount), Nat.is_eq(Nat.add(burned, locked), amount))
    case False{} Some{M.WrapOut{fee, burned, locked}}:
      Bool.and(
        Nat.is_le(fee, amount),
        Bool.and(
          Nat.is_eq(Nat.add(burned, locked), amount),
          Bool.and(Nat.is_eq(burned, 0n), Nat.is_eq(locked, amount))
        )
      )

def is_unwrap_none(+m: Maybe<&2, +List<M.UnwrapEntry>>) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{_}:
      False{}

def check_unwrap_unique(
  +store: +List<M.UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  +amt2: Nat,
  +h2: Nat,
  +o: Maybe<&2, +List<M.UnwrapEntry>>
) -> Bool:
  match o:
    case None{}:
      M.UnwrapStore.has(store, tx, log)
    case Some{store1}:
      is_unwrap_none(M.UnwrapStore.register(store1, tx, log, amt2, h2))

def redeem_after_ok_is_already(
  +o: M.RedeemOut,
  +tx: Nat,
  +log: Nat,
  +d2: Nat,
  +own2: Bool,
  +now2: Nat
) -> Bool:
  match o:
    case M.RedeemOk{st1, bal1, _, _}:
      is_redeem_err_already(M.Bridge.redeem(st1, bal1, tx, log, d2, own2, now2))
    case _:
      True{}

def redeem_non_owned_conserved(+bridge_bal: Nat, +o: M.RedeemOut) -> Bool:
  match o:
    case M.RedeemOk{_, bal1, minted, paid}:
      Bool.and(Nat.is_eq(minted, 0n), Nat.is_eq(Nat.add(bal1, paid), bridge_bal))
    case _:
      True{}

def check_swap_bounds(+m: Maybe<&2, M.SwapEntry>, +mz: Nat, +mq: Nat) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{M.SwapEntry{_, z, q}}:
      Bool.and(Nat.is_le(mz, z), Nat.is_le(mq, q))

def check_swap_zeroed(+m: Maybe<&2, M.SwapEntry>) -> Bool:
  match m:
    case Some{M.SwapEntry{_, z1, q1}}:
      Bool.and(Nat.is_eq(z1, 0n), Nat.is_eq(q1, 0n))
    case None{}:
      False{}

def is_swap_non_existent(+o: M.SwapOut) -> Bool:
  match o:
    case M.SwapErrNonExistent{}:
      True{}
    case _:
      False{}

def is_swap_err_amount(+o: M.SwapOut) -> Bool:
  match o:
    case M.SwapErrAmount{}:
      True{}
    case _:
      False{}

def is_swap_err_sig(+o: M.SwapOut) -> Bool:
  match o:
    case M.SwapErrSig{}:
      True{}
    case _:
      False{}

def check_swap_sig_rej(+sig_ok: Bool, +o: M.SwapOut) -> Bool:
  match sig_ok:
    case True{}:
      True{}
    case False{}:
      is_swap_err_sig(o)

def swap_ok_check_fields(
  +entries: +List<M.SwapEntry>,
  +key_id: Nat,
  +sender2: Nat,
  +epoch2: Nat,
  +entries1: +List<M.SwapEntry>,
  +mz: Nat,
  +mq: Nat
) -> Bool:
  bounds = check_swap_bounds(M.SwapStore.lookup(entries, key_id), mz, mq)
  zeroed = check_swap_zeroed(M.SwapStore.lookup(entries1, key_id))
  second_fails = is_swap_non_existent(M.Swap.retrieve(entries1, key_id, sender2, sender2, True{}, 0n, epoch2))
  Bool.and(bounds, Bool.and(zeroed, second_fails))

def swap_ok_conserved_and_claim_once(
  +entries: +List<M.SwapEntry>,
  +key_id: Nat,
  +sender2: Nat,
  +epoch2: Nat,
  +o: M.SwapOut
) -> Bool:
  match o:
    case M.SwapOk{entries1, mz, mq, _}:
      swap_ok_check_fields(entries, key_id, sender2, epoch2, entries1, mz, mq)
    case _:
      True{}

def check_swap_zero_decay(+key_id: Nat, +sender: Nat, +o: M.SwapOut) -> Bool:
  match o:
    case M.SwapOk{entries1, 0n, 0n, 0n}:
      is_swap_non_existent(M.Swap.retrieve(entries1, key_id, sender, sender, True{}, 0n, 0n))
    case _:
      False{}

# =============================================================================
# D1: Guardian Nomination & Emergency Administrator Majority (Laws 1-4)
# =============================================================================

def check_nominate_bounds(+addrs: +List<Nat>, +dp_active: Bool) -> Bool:
  match dp_active:
    case False{}:
      Bool.and(Nat.is_ge(M.NatList.len(addrs), 5n), M.NatList.all_nonzero(addrs))
    case True{}:
      base_prop = Bool.and(Nat.is_ge(M.NatList.len(addrs), 5n), M.NatList.all_nonzero(addrs))
      Bool.and(base_prop, Bool.and(Nat.is_le(M.NatList.len(addrs), 30n), M.NatList.unique(addrs)))

# Law 1: NominateGuardians always enforces >= 5 non-zero addresses, and post-DP
# additionally enforces <= 30 and strict uniqueness.
law nominate_guardians_spork_gating_bounds_and_uniqueness:
  for +addrs: +List<Nat>
  for +dp_active: Bool
  for ok: {M.Guardian.nominate_valid(addrs, dp_active) == True{} : Bool}
  {check_nominate_bounds(addrs, dp_active) == True{} : Bool}

# Law 2: ProposeAdministrator rejects non-emergency state (admin != 0) with
# ErrNotEmergency, and rejects non-guardian senders with ErrNotGuardian.
law propose_admin_requires_emergency_and_guardian_slot:
  for +admin: Nat
  for +slots: +List<M.GuardianSlot>
  for +sender: Nat
  for +proposed: Nat
  for +dp_active: Bool
  c1 = is_err_not_emergency(M.Guardian.propose(M.GuardianState{1n+admin, slots}, sender, proposed, dp_active))
  c2 = check_non_guard(M.Slots.has(slots, sender), M.Guardian.propose(M.GuardianState{0n, slots}, sender, 1n+proposed, dp_active))
  {Bool.and(c1, c2) == True{} : Bool}

# Law 3: Post-DynamicPlasmaSpork majority is exact strict votes > n / 2 with
# no uint8 truncation wraparound.
law propose_admin_post_dp_strict_majority_no_wrap:
  for +votes: Nat
  for +n: Nat
  {M.Guardian.majority(votes, n, True{}) == Nat.is_gt(votes, Nat.div(n, 2n)) : Bool}

# Law 4: Pre-DynamicPlasmaSpork majority matches Go's uint8(n / 2) truncation,
# and any successful election installs proposed as admin and zeroes all votes.
law propose_admin_pre_dp_uint8_threshold_parity:
  for +votes: Nat
  for +n: Nat
  for +slots: +List<M.GuardianSlot>
  for +sender: Nat
  for +proposed: Nat
  for +dp_active: Bool
  pre_ok = bool_eq(M.Guardian.majority(votes, n, False{}), Nat.is_gt(votes, Nat.mod(Nat.div(n, 2n), 256n)))
  elect_ok = check_elected_resets(1n+proposed, M.Guardian.propose(M.GuardianState{0n, slots}, sender, 1n+proposed, dp_active))
  {Bool.and(pre_ok, elect_ok) == True{} : Bool}

# =============================================================================
# D2: TimeChallenge & Halt/Unhalt/Emergency (Laws 5-9)
# =============================================================================

# Law 5: An active matching TimeChallenge rejects now <= start + delay (including
# exact equality) with TcNotDue, and completes + resets on strict now > start + delay.
law time_challenge_two_step_strict_gt_delay_and_reset:
  for +start: Nat
  for +delay: Nat
  for +h: Nat
  for +now: Nat
  {check_tc_outcome(Nat.is_gt(now, Nat.add(start, delay)), M.TimeChallenge.step(M.TimeChallenge{True{}, start, h}, now, delay, h)) == True{} : Bool}

# Law 6: Halt rejects already-halted state; admin halt keeps tss_nonce unchanged;
# non-admin valid-sig halt increments tss_nonce by exactly 1.
law halt_admin_vs_tss_nonce_monotonic_no_double_halt:
  for +admin: Nat
  for +gok: Bool
  for +uat: Nat
  for +udur: Nat
  for +akg: Bool
  for +tss: Bool
  for +nonce: Nat
  for +orch: Bool
  for +sender: Nat
  for +sig_ok: Bool
  no_double = is_halt_already(M.Bridge.halt(M.BridgeSec{admin, gok, True{}, uat, udur, akg, tss, nonce, orch}, sender, sig_ok))
  admin_ok = is_halt_ok_with_nonce(nonce, M.Bridge.halt(M.BridgeSec{1n+admin, gok, False{}, uat, udur, akg, tss, nonce, orch}, 1n+admin, False{}))
  tss_ok = check_tss_halt(Nat.is_eq(sender, 1n+admin), 1n+nonce, M.Bridge.halt(M.BridgeSec{1n+admin, gok, False{}, uat, udur, akg, tss, nonce, orch}, sender, True{}))
  {Bool.and(no_double, Bool.and(admin_ok, tss_ok)) == True{} : Bool}

# Law 7: Unhalt rejects non-halted bridge; after unhalt at u_at, the bridge remains
# halted for all h <= u_at + unhalt_dur (inclusive) and operational for h > u_at + unhalt_dur.
law unhalt_requires_halted_and_enforces_post_unhalt_window:
  for +admin: Nat
  for +gok: Bool
  for +uat: Nat
  for +udur: Nat
  for +akg: Bool
  for +tss: Bool
  for +nonce: Nat
  for +orch: Bool
  for +u_at: Nat
  for +h: Nat
  rej_live = is_unhalt_not_halted(M.Bridge.unhalt(M.BridgeSec{1n+admin, gok, False{}, uat, udur, akg, tss, nonce, orch}, 1n+admin, u_at))
  window_ok = check_unhalt_window(u_at, udur, h, M.Bridge.unhalt(M.BridgeSec{1n+admin, gok, True{}, uat, udur, akg, tss, nonce, orch}, 1n+admin, u_at))
  {Bool.and(rej_live, window_ok) == True{} : Bool}

# Law 8: Emergency requires guardians initialized; when invoked by admin with
# security initialized, it zeroes admin, clears TSS keys, and sets halted = true.
law emergency_requires_security_zeroes_admin_clears_tss_and_halts:
  for +admin: Nat
  for +halted: Bool
  for +uat: Nat
  for +udur: Nat
  for +akg: Bool
  for +tss: Bool
  for +nonce: Nat
  for +orch: Bool
  rej_no_sec = is_emerg_no_sec(M.Bridge.emergency(M.BridgeSec{1n+admin, False{}, halted, uat, udur, akg, tss, nonce, orch}, 1n+admin))
  ok_sec = is_emerg_ok(M.Bridge.emergency(M.BridgeSec{1n+admin, True{}, halted, uat, udur, akg, tss, nonce, orch}, 1n+admin))
  {Bool.and(rej_no_sec, ok_sec) == True{} : Bool}

def want_can_perform(+s: M.BridgeSec, +now: Nat) -> Bool:
  match s:
    case M.BridgeSec{admin, gok, halted, uat, udur, akg, tss, nonce, orch}:
      Bool.and(
        Bool.and(tss, Nat.is_gt(admin, 0n)),
        Bool.and(gok, Bool.and(Bool.not(M.Bridge.is_halted(M.BridgeSec{admin, gok, halted, uat, udur, akg, tss, nonce, orch}, now)), orch))
      )

# Law 9: CanPerformAction succeeds iff all 4 readiness gates hold: bridge initialized
# (tss_set & admin > 0), guardians initialized, not halted at now, and orchestrator ready.
law can_perform_action_requires_all_four_readiness_gates:
  for +s: M.BridgeSec
  for +now: Nat
  {M.Bridge.can_perform(s, now) == want_can_perform(s, now) : Bool}

# =============================================================================
# D3: PR #347 TSS Key Rotation & Send Rules (Laws 10-13)
# =============================================================================

# Law 10: PR #347 curve check & LeftPad32 decompression:
# Post-DP decomp_len is always 65B regardless of leading zero bytes;
# send rejects off-curve post-DP only; receive rejects off-curve unconditionally.
law change_tss_pr347_curve_check_send_vs_receive_and_padding:
  for +s: M.BridgeSec
  for +tc: M.TimeChallenge
  for +sender: Nat
  for +lead_zeros: Nat
  for +old_sig: Bool
  for +new_sig: Bool
  for +now: Nat
  for +soft_delay: Nat
  for +ph: Nat
  for +dp_active: Bool
  pad_ok = Nat.is_eq(M.Tss.decomp_len(lead_zeros, True{}), 65n)
  send_post_rej = Bool.not(M.Tss.send_valid(True{}, False{}, True{}))
  send_pre_ok = M.Tss.send_valid(True{}, False{}, False{})
  recv_rej = is_rot_err_curve(M.Tss.rotate(s, tc, sender, False{}, lead_zeros, old_sig, new_sig, now, soft_delay, ph, dp_active))
  {Bool.and(pad_ok, Bool.and(send_post_rej, Bool.and(send_pre_ok, recv_rej))) == True{} : Bool}

# Law 11: Non-admin TSS rotation requires allow_keygen == true AND BOTH old & new
# signatures valid, clears allow_keygen = false, sets tss_set = true, and bumps tss_nonce += 1.
law change_tss_non_admin_requires_allow_keygen_dual_sigs_and_bumps_nonce:
  for +admin: Nat
  for +gok: Bool
  for +halted: Bool
  for +uat: Nat
  for +udur: Nat
  for +akg: Bool
  for +tss: Bool
  for +nonce: Nat
  for +orch: Bool
  for +tc: M.TimeChallenge
  for +sender: Nat
  for +lz: Nat
  for +old_sig: Bool
  for +new_sig: Bool
  for +now: Nat
  for +sd: Nat
  for +ph: Nat
  for +dp: Bool
  for not_admin: {Bool.and(Nat.is_gt(admin, 0n), Nat.is_eq(sender, admin)) == False{} : Bool}
  res = M.Tss.rotate(M.BridgeSec{admin, gok, halted, uat, udur, akg, tss, nonce, orch}, tc, sender, True{}, lz, old_sig, new_sig, now, sd, ph, dp)
  {check_rot_non_admin(akg, Bool.and(old_sig, new_sig), nonce, res) == True{} : Bool}

# Law 12: Admin TSS rotation works even while halted, uses soft-delay TimeChallenge,
# clears allow_keygen = false, sets tss_set = true, resets TimeChallenge, and keeps tss_nonce.
law change_tss_admin_uses_soft_delay_time_challenge_and_clears_allow_keygen:
  for +admin: Nat
  for +gok: Bool
  for +halted: Bool
  for +uat: Nat
  for +udur: Nat
  for +akg: Bool
  for +tss: Bool
  for +nonce: Nat
  for +orch: Bool
  for +start: Nat
  for +sd: Nat
  for +extra: Nat
  for +ph: Nat
  for +lz: Nat
  for +dp: Bool
  res = M.Tss.rotate(M.BridgeSec{1n+admin, gok, halted, uat, udur, akg, tss, nonce, orch}, M.TimeChallenge{True{}, start, ph}, 1n+admin, True{}, lz, False{}, False{}, 1n+Nat.add(Nat.add(start, sd), extra), sd, ph, dp)
  {is_rot_admin_ok(nonce, res) == True{} : Bool}

# Law 13: Signature string length cap (<= 88 chars) is enforced post-DP only.
law signature_string_max_len_88_post_dp_only:
  for +slen: Nat
  post_ok = bool_eq(M.Bridge.sig_str_valid(slen, True{}), Nat.is_le(slen, 88n))
  pre_ok = M.Bridge.sig_str_valid(slen, False{})
  {Bool.and(post_ok, pre_ok) == True{} : Bool}

# =============================================================================
# D4: Wrap / Unwrap / Revoke / Redeem Conservation (Laws 14-18)
# =============================================================================

# Law 14: WrapToken fee never exceeds amount, burned + locked == amount, and
# non-owned tokens burn 0 and lock the full amount.
law wrap_fee_conservation_and_owned_burn_vs_lock:
  for +amount: Nat
  for +fee_pct: Nat
  for +owned: Bool
  for +valid_fee: {Nat.is_le(fee_pct, 10000n) == True{} : Bool}
  {wrap_conserved(amount, owned, M.Bridge.wrap(amount, fee_pct, owned)) == True{} : Bool}

# Law 15: UnwrapToken enforces unique (txHash, logIndex) registration; registering
# an existing pair or re-registering a newly registered pair always returns None.
law unwrap_tx_hash_log_index_unique_registration:
  for +store: +List<M.UnwrapEntry>
  for +tx: Nat
  for +log: Nat
  for +amt1: Nat
  for +h1: Nat
  for +amt2: Nat
  for +h2: Nat
  {check_unwrap_unique(store, tx, log, amt2, h2, M.UnwrapStore.register(store, tx, log, amt1, h1)) == True{} : Bool}

# Law 16: RevokeUnwrapRequest permanently prevents Redeem from succeeding, and
# any successful Redeem permanently prevents a second Redeem (RedeemErrAlready).
law redeem_claim_once_and_revoke_permanent:
  for +store: +List<M.UnwrapEntry>
  for +bal: Nat
  for +tx: Nat
  for +log: Nat
  for +d1: Nat
  for +d2: Nat
  for +own1: Bool
  for +own2: Bool
  for +now1: Nat
  for +now2: Nat
  revoked_store = M.UnwrapStore.revoke(store, tx, log)
  rev_blocks = Bool.not(is_redeem_ok(M.Bridge.redeem(revoked_store, bal, tx, log, d1, own1, now1)))
  claim_once = redeem_after_ok_is_already(M.Bridge.redeem(store, bal, tx, log, d1, own1, now1), tx, log, d2, own2, now2)
  {Bool.and(rev_blocks, claim_once) == True{} : Bool}

# Law 17: Redeem checks the pair's CURRENT RedeemDelay using exact >=:
# now = reg_height + cur_delay passes delay check; now = reg_height + dp (< 1 + dp) fails RedeemErrDelay.
law redeem_delay_boundary_uses_current_pair_delay:
  for +tx: Nat
  for +log: Nat
  for +amt: Nat
  for +rh: Nat
  for +delay: Nat
  for +bal: Nat
  for +owned: Bool
  exact_passes = Bool.not(is_redeem_err_delay(M.Bridge.redeem(Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, delay, owned, Nat.add(rh, delay))))
  early_fails = is_redeem_err_delay(M.Bridge.redeem(Con{M.UnwrapEntry{tx, log, amt, rh, False{}, False{}}, Nil{}}, bal, tx, log, 1n+delay, owned, Nat.add(rh, delay)))
  {Bool.and(exact_passes, early_fails) == True{} : Bool}

# Law 18: Non-owned Redeem mints 0 and conserves bridge_bal_after + paid == bridge_bal_before.
law redeem_non_owned_balance_conservation:
  for +store: +List<M.UnwrapEntry>
  for +bal: Nat
  for +tx: Nat
  for +log: Nat
  for +delay: Nat
  for +now: Nat
  {redeem_non_owned_conserved(bal, M.Bridge.redeem(store, bal, tx, log, delay, False{}, now)) == True{} : Bool}

# =============================================================================
# D5: Swap Decay, Signature Binding & Claim-Once (Laws 19-22)
# =============================================================================

# Law 19: Swap decay percentage is <= 100%, decayed payout <= original amount,
# schedule is monotonically non-increasing in epoch, and hits the exact +1 boundary
# (epoch 118 -> 100%, epoch 119 -> 90%).
law swap_decay_exact_schedule_bounds_and_monotonic:
  for +e1: Nat
  for +e2: Nat
  for +amt: Nat
  for +le: {Nat.is_le(e1, e2) == True{} : Bool}
  pct_bound = Nat.is_le(M.Swap.decay_pct(e1), 100n)
  amt_bound = Nat.is_le(M.Swap.apply_decay(amt, e1), amt)
  pct_mono = Nat.is_le(M.Swap.decay_pct(e2), M.Swap.decay_pct(e1))
  amt_mono = Nat.is_le(M.Swap.apply_decay(amt, e2), M.Swap.apply_decay(amt, e1))
  boundary = Bool.and(Nat.is_eq(M.Swap.decay_pct(118n), 100n), Nat.is_eq(M.Swap.decay_pct(119n), 90n))
  {Bool.and(pct_bound, Bool.and(amt_bound, Bool.and(pct_mono, Bool.and(amt_mono, boundary)))) == True{} : Bool}

# Law 20: Successful RetrieveAssets mints <= original balances, zeroes the entry
# in-place (preserving key presence with (0,0)), and rejects any second claim.
law swap_retrieve_assets_claim_once_zeroes_entry_and_conserves_mint:
  for +entries: +List<M.SwapEntry>
  for +key_id: Nat
  for +sender: Nat
  for +sender2: Nat
  for +sig_addr: Nat
  for +sig_ok: Bool
  for +send_amt: Nat
  for +epoch1: Nat
  for +epoch2: Nat
  res = M.Swap.retrieve(entries, key_id, sender, sig_addr, sig_ok, send_amt, epoch1)
  {swap_ok_conserved_and_claim_once(entries, key_id, sender2, epoch2, res) == True{} : Bool}

# Law 21: RetrieveAssets rejects any non-zero send amount with SwapErrAmount, and
# rejects invalid signatures or mismatched sender addresses with SwapErrSig.
law swap_retrieve_assets_requires_address_bound_signature_and_zero_amount:
  for +entries: +List<M.SwapEntry>
  for +key_id: Nat
  for +sender: Nat
  for +sig_addr: Nat
  for +sig_ok: Bool
  for +extra: Nat
  for +epoch: Nat
  amt_rej = is_swap_err_amount(M.Swap.retrieve(entries, key_id, sender, sig_addr, sig_ok, 1n+extra, epoch))
  sig_rej = check_swap_sig_rej(Bool.and(sig_ok, Nat.is_eq(sig_addr, sender)), M.Swap.retrieve(entries, key_id, sender, sig_addr, sig_ok, 0n, epoch))
  {Bool.and(amt_rej, sig_rej) == True{} : Bool}

# Law 22: At epoch >= 389 (100% decay), RetrieveAssets on a non-zero entry emits
# 0 ZNN, 0 QSR, and 0 Mint descendants, yet still zeroes the entry so replay fails.
law swap_decayed_to_zero_emits_no_mint_and_still_marks_claimed:
  for +key_id: Nat
  for +z: Nat
  for +q: Nat
  for +sender: Nat
  for +extra_e: Nat
  epoch = Nat.add(389n, extra_e)
  {check_swap_zero_decay(key_id, sender, M.Swap.retrieve(Con{M.SwapEntry{key_id, 1n+z, q}, Nil{}}, key_id, sender, sender, True{}, 0n, epoch)) == True{} : Bool}
