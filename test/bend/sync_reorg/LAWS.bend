import Base
import ./sync_reorg.bend as M

# 24 universal laws for Phase 6 sync pipeline, Stage-2 pre-verification,
# Stage-4b off-thread ChangesHash ordering/unwind/C3 disposition,
# UncommittedBodyError anti-poisoning, a penalty for every fault of the sender,
# strict > 30-block reorg cap, side-chain restore vs prefix retention,
# non-blocking ImportDeferred, the peer request budget (8x DB miss, 4 s pacing, bounded debt), and
# relayed momentums, for which nobody answers.

def bool_eq(+a: Bool, +b: Bool) -> Bool:
  match a b:
    case True{} True{}:
      True{}
    case False{} False{}:
      True{}
    case _ _:
      False{}

def mom_res_eq(+a: M.MomStaticRes, +b: M.MomStaticRes) -> Bool:
  match a b:
    case M.MomStaticOk{} M.MomStaticOk{}:
      True{}
    case M.ErrMHashInvalid{} M.ErrMHashInvalid{}:
      True{}
    case M.ErrMSigMissing{} M.ErrMSigMissing{}:
      True{}
    case M.ErrMPkMissing{} M.ErrMPkMissing{}:
      True{}
    case M.ErrMSigInvalid{} M.ErrMSigInvalid{}:
      True{}
    case _ _:
      False{}

def ab_res_eq(+a: M.AbVerifyRes, +b: M.AbVerifyRes) -> Bool:
  match a b:
    case M.AbOk{} M.AbOk{}:
      True{}
    case M.ErrAbHashMissing{} M.ErrAbHashMissing{}:
      True{}
    case M.ErrAbHashInvalid{} M.ErrAbHashInvalid{}:
      True{}
    case M.ErrAbSigMissing{} M.ErrAbSigMissing{}:
      True{}
    case M.ErrAbPkMissing{} M.ErrAbPkMissing{}:
      True{}
    case M.ErrAbSigInvalid{} M.ErrAbSigInvalid{}:
      True{}
    case M.ErrAbPowInvalid{} M.ErrAbPowInvalid{}:
      True{}
    case M.ErrAbTrailingBytes{} M.ErrAbTrailingBytes{}:
      True{}
    case _ _:
      False{}

def disp_eq(+a: M.Disposition, +b: M.Disposition) -> Bool:
  match a b:
    case M.DispOk{} M.DispOk{}:
      True{}
    case M.DispPoisoning{} M.DispPoisoning{}:
      True{}
    case M.DispQuarantineOnly{} M.DispQuarantineOnly{}:
      True{}
    case M.DispUncommittedBody{} M.DispUncommittedBody{}:
      True{}
    case M.DispNoPenalty{} M.DispNoPenalty{}:
      True{}
    case M.DispDeferred{u1} M.DispDeferred{u2}:
      Nat.is_eq(u1, u2)
    case _ _:
      False{}

def outcome_eq(+a: M.BatchOutcome, +b: M.BatchOutcome) -> Bool:
  match a b:
    case M.BatchOutcome{c1, i1, f1, fi1, d1} M.BatchOutcome{c2, i2, f2, fi2, d2}:
      Bool.and(
        Nat.is_eq(c1, c2),
        Bool.and(
          Nat.is_eq(i1, i2),
          Bool.and(
            bool_eq(f1, f2),
            Bool.and(Nat.is_eq(fi1, fi2), disp_eq(d1, d2))
          )
        )
      )

def is_uncommitted_body_disp(+d: M.Disposition) -> Bool:
  match d:
    case M.DispUncommittedBody{}:
      Bool.and(Bool.not(M.Disposition.poisons(M.DispUncommittedBody{})), M.Disposition.quarantines(M.DispUncommittedBody{}))
    case _:
      False{}

def is_poisoning_disp(+d: M.Disposition) -> Bool:
  match d:
    case M.DispPoisoning{}:
      Bool.and(M.Disposition.poisons(M.DispPoisoning{}), M.Disposition.quarantines(M.DispPoisoning{}))
    case _:
      False{}

def is_reorg_misplaced(+o: M.ReorgCheckOut) -> Bool:
  match o:
    case M.ReorgMisplaced{}:
      True{}
    case _:
      False{}

def is_reorg_inconclusive(+o: M.ReorgCheckOut) -> Bool:
  match o:
    case M.ReorgInconclusive{}:
      True{}
    case _:
      False{}

def is_reorg_allowed(+depth: Nat, +o: M.ReorgCheckOut) -> Bool:
  match o:
    case M.ReorgAllowed{d}:
      Nat.is_eq(d, depth)
    case _:
      False{}

def check_reorg_after_fail.go(+gt: Bool, +o: M.ReorgFailOut, +target_h: Nat, +removed_len: Nat, +committed: Nat) -> Bool:
  match gt o:
    case True{} M.ReorgKeptPrefix{fh}:
      Bool.and(Nat.is_eq(fh, Nat.add(target_h, committed)), Nat.is_gt(fh, Nat.add(target_h, removed_len)))
    case False{} M.ReorgRestored{fh}:
      Nat.is_eq(fh, Nat.add(target_h, removed_len))
    case _ _:
      False{}

def check_reorg_after_fail(+target_h: Nat, +removed_len: Nat, +committed: Nat, +o: M.ReorgFailOut) -> Bool:
  check_reorg_after_fail.go(Nat.is_gt(committed, removed_len), o, target_h, removed_len, committed)

def check_defer_out(+base_h: Nat, +prefix_len: Nat, +peer: Nat, +until: Nat, +o: M.DeferOut) -> Bool:
  match o:
    case M.DeferOut{nf, blk, pois, quar, rp, ra, fh}:
      c1 = Bool.and(Nat.is_eq(nf, Nat.add(base_h, prefix_len)), Bool.not(blk))
      c2 = Bool.and(Bool.not(pois), Bool.not(quar))
      c3 = Bool.and(Nat.is_eq(rp, peer), Bool.and(Nat.is_eq(ra, until), Nat.is_eq(fh, 1n+Nat.add(base_h, prefix_len))))
      Bool.and(c1, Bool.and(c2, c3))

# The bucket holds credit - debt tokens and `part` of another one.
def holds(+after: M.Bucket, +credit: Nat, +debt: Nat, +part: Nat) -> Bool:
  match after:
    case M.Bucket{c, d, p}:
      Bool.and(Nat.is_eq(Nat.add(c, debt), Nat.add(credit, d)), Nat.is_eq(p, part))

# `cost` was charged in full if that leaves at least -max_debt. If not, the bucket is at -max_debt.
def check_paid.go(+covered: Bool, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +max_debt: Nat, +after: M.Bucket) -> Bool:
  match covered:
    case True{}:
      holds(after, credit, Nat.add(debt, cost), part)
    case False{}:
      holds(after, 0n, max_debt, part)

def check_paid(+b: M.Bucket, +cost: Nat, +max_debt: Nat, +after: M.Bucket) -> Bool:
  match b:
    case M.Bucket{credit, debt, part}:
      check_paid.go(Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), credit, debt, part, cost, max_debt, after)

def covers(+b: M.Bucket, +cost: Nat, +max_debt: Nat) -> Bool:
  match b:
    case M.Bucket{credit, debt, _}:
      Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt))

def check_charge(+b: M.Bucket, +cost: Nat, +max_debt: Nat, +c: M.Charge) -> Bool:
  match c:
    case M.Charge{covered, after}:
      Bool.and(bool_eq(covered, covers(b, cost, max_debt)), check_paid(b, cost, max_debt, after))

def check_elapsed.go(+full: Bool, +in_burst: Bool, +part: Nat, +second: Nat, +has: Nat, +got: Nat) -> Bool:
  match full:
    case True{}:
      Bool.and(Nat.is_eq(part, 0n), Nat.is_le(has, got))
    case False{}:
      Bool.and(in_burst, Bool.and(Nat.is_lt(part, second), Nat.is_eq(has, got)))

# Below the burst, `ticks` refill rate/second tokens each, to the last part. A full bucket holds
# the burst exactly, and no more than came in. In parts of a token, with both debts on both sides.
def check_elapsed(+before: M.Bucket, +ticks: Nat, +rate: Nat, +burst: Nat, +second: Nat, +after: M.Bucket) -> Bool:
  match before after:
    case M.Bucket{c0, d0, p0} M.Bucket{c1, d1, p1}:
      has = Nat.add(Nat.mul(Nat.add(c1, d0), second), p1)
      got = Nat.add(Nat.mul(Nat.add(c0, d1), second), Nat.add(p0, Nat.mul(ticks, rate)))
      check_elapsed.go(Nat.is_eq(c1, Nat.add(d1, burst)), Nat.is_le(c1, Nat.add(d1, burst)), p1, second, has, got)

type Verdict is Data:
  # Served without a wait.
  AtOnce{}
  # Served after a wait.
  Paced{}
  # Not served.
  Refuse{}

def verdict.beyond_4s(+refills: Bool, +covered: Bool) -> Verdict:
  match refills covered:
    case True{} True{}:
      AtOnce{}
    case _ _:
      Refuse{}

def verdict.go(+fits: Bool, +there: Bool, +in_4s: Bool, +refills: Bool, +covered: Bool) -> Verdict:
  match fits:
    case False{}:
      Refuse{}
    case True{}:
      match there:
        case True{}:
          AtOnce{}
        case False{}:
          match in_4s:
            case True{}:
              Paced{}
            case False{}:
              verdict.beyond_4s(refills, covered)

# A cost above the burst is refused, and one the balance covers is served. If 4 seconds refill what
# is missing, the request waits. If not, it is served as long as the debt stays within max_debt.
def verdict(+b: M.Bucket, +cost: Nat, +rate: Nat, +burst: Nat, +max_debt: Nat) -> Verdict:
  match b:
    case M.Bucket{credit, debt, _}:
      +owed = Nat.add(debt, cost)
      verdict.go(
        Nat.is_le(cost, burst),
        Nat.is_le(owed, credit),
        Nat.is_le(Nat.sub(owed, credit), Nat.mul(4n, rate)),
        Nat.is_lt(0n, rate),
        Nat.is_le(owed, Nat.add(credit, max_debt))
      )

# The wait is at least a tick and at most 4 seconds. It refills what is missing, and a tick less
# would not.
def check_wait(+b: M.Bucket, +cost: Nat, +rate: Nat, +second: Nat, +waited: Nat) -> Bool:
  match b:
    case M.Bucket{credit, debt, _}:
      +missing = Nat.mul(Nat.sub(Nat.add(debt, cost), credit), second)
      c_bounds = Bool.and(Nat.is_lt(0n, waited), Nat.is_le(waited, Nat.mul(4n, second)))
      c_shortest = Bool.and(Nat.is_le(missing, Nat.mul(waited, rate)), Nat.is_lt(Nat.mul(Nat.sub(waited, 1n), rate), missing))
      Bool.and(c_bounds, c_shortest)

# Refilled to `then`, the bucket paid `cost` out of what it held.
def check_paid_from_tokens(+then: M.Bucket, +cost: Nat, +after: M.Bucket) -> Bool:
  match then:
    case M.Bucket{credit, debt, part}:
      Bool.and(Nat.is_le(Nat.add(debt, cost), credit), holds(after, credit, Nat.add(debt, cost), part))

def check_admission.go(
  +v: Verdict,
  +b: M.Bucket,
  +cost: Nat,
  +rate: Nat,
  +burst: Nat,
  +max_debt: Nat,
  +second: Nat,
  +late: Nat,
  +o: M.Admission
) -> Bool:
  match v o:
    case AtOnce{} M.Admitted{waited, after}:
      Bool.and(Nat.is_eq(waited, 0n), check_paid(b, cost, max_debt, after))
    case Paced{} M.Admitted{waited, after}:
      then = M.Budget.elapse(b, Nat.add(waited, late), rate, burst, second)
      Bool.and(check_wait(b, cost, rate, second, waited), check_paid_from_tokens(then, cost, after))
    case Refuse{} M.Refused{after}:
      check_paid(b, cost, max_debt, after)
    case _ _:
      False{}

def check_admission(
  +b: M.Bucket,
  +cost: Nat,
  +rate: Nat,
  +burst: Nat,
  +max_debt: Nat,
  +second: Nat,
  +late: Nat,
  +o: M.Admission
) -> Bool:
  check_admission.go(verdict(b, cost, rate, burst, max_debt), b, cost, rate, burst, max_debt, second, late, o)

def check_guard_uncommitted(+mom_hash: Nat, +peer: Nat, +now: Nat, +st: M.GuardState) -> Bool:
  match st:
    case M.GuardState{rej1, quar1}:
      Bool.and(Bool.not(M.TtlSet.has(rej1, mom_hash, now)), M.TtlSet.has(quar1, peer, now))

def check_guard_same(+rej: +List<M.TtlEntry>, +quar: +List<M.TtlEntry>, +mom_hash: Nat, +peer: Nat, +now: Nat, +st: M.GuardState) -> Bool:
  match st:
    case M.GuardState{rej1, quar1}:
      Bool.and(bool_eq(M.TtlSet.has(rej1, mom_hash, now), M.TtlSet.has(rej, mom_hash, now)), bool_eq(M.TtlSet.has(quar1, peer, now), M.TtlSet.has(quar, peer, now)))

def check_guard_both(+mom_hash: Nat, +peer: Nat, +now: Nat, +st: M.GuardState) -> Bool:
  match st:
    case M.GuardState{rej1, quar1}:
      Bool.and(M.TtlSet.has(rej1, mom_hash, now), M.TtlSet.has(quar1, peer, now))

# The peer is in quarantine, and the hash is remembered exactly if it was before.
def check_guard_peer_only(+rej: +List<M.TtlEntry>, +mom_hash: Nat, +peer: Nat, +now: Nat, +st: M.GuardState) -> Bool:
  match st:
    case M.GuardState{rej1, quar1}:
      Bool.and(bool_eq(M.TtlSet.has(rej1, mom_hash, now), M.TtlSet.has(rej, mom_hash, now)), M.TtlSet.has(quar1, peer, now))

# The three possible outcomes of a failure f, each stating both halves: what f says, and what
# recording it does to any guard state.
def spares_peer_and_hash(+f: M.FailureKind, +rej: +List<M.TtlEntry>, +quar: +List<M.TtlEntry>, +mom_hash: Nat, +peer: Nat, +now: Nat, +ttl: Nat) -> Bool:
  says = Bool.and(Bool.not(M.Failure.poisons(f)), Bool.not(M.Failure.quarantines(f)))
  Bool.and(says, check_guard_same(rej, quar, mom_hash, peer, now, M.Guard.record(M.GuardState{rej, quar}, f, mom_hash, peer, now, ttl)))

def quarantines_peer_spares_hash(+f: M.FailureKind, +rej: +List<M.TtlEntry>, +quar: +List<M.TtlEntry>, +mom_hash: Nat, +peer: Nat, +now: Nat, +ttl: Nat) -> Bool:
  says = Bool.and(Bool.not(M.Failure.poisons(f)), M.Failure.quarantines(f))
  Bool.and(says, check_guard_peer_only(rej, mom_hash, peer, now, M.Guard.record(M.GuardState{rej, quar}, f, mom_hash, peer, now, 1n+ttl)))

def quarantines_peer_and_poisons_hash(+f: M.FailureKind, +rej: +List<M.TtlEntry>, +quar: +List<M.TtlEntry>, +mom_hash: Nat, +peer: Nat, +now: Nat, +ttl: Nat) -> Bool:
  says = Bool.and(M.Failure.poisons(f), M.Failure.quarantines(f))
  Bool.and(says, check_guard_both(mom_hash, peer, now, M.Guard.record(M.GuardState{rej, quar}, f, mom_hash, peer, now, 1n+ttl)))

# Whatever happens to the hash, the quarantine of the peer is what it was, now and at time t.
def check_quarantine_same(+quar: +List<M.TtlEntry>, +peer: Nat, +t: Nat, +st: M.GuardState) -> Bool:
  match st:
    case M.GuardState{_, quar1}:
      bool_eq(M.TtlSet.has(quar1, peer, t), M.TtlSet.has(quar, peer, t))

def check_same_hashes(+mom_hash: Nat, +t: Nat, +a: M.GuardState, +b: M.GuardState) -> Bool:
  match a b:
    case M.GuardState{rej_a, _} M.GuardState{rej_b, _}:
      bool_eq(M.TtlSet.has(rej_a, mom_hash, t), M.TtlSet.has(rej_b, mom_hash, t))

# A session with the peer would have something to aim for from the local height.
def has_goal(+p: M.PeerHead, +local: Nat) -> Bool:
  Nat.is_lt(local, M.PeerHead.goal(p, local))

# After a momentum above all that the peer passed on before, a session is still only for what the
# peer holds.
def check_new(+p: M.PeerHead, +parent: Nat, +local: Nat) -> Bool:
  match p:
    case M.PeerHead{held, relayed, unimported}:
      after = M.PeerHead.pass_on(M.PeerHead{held, relayed, unimported}, parent)
      Bool.or(Bool.not(Nat.is_lt(relayed, 1n+parent)), bool_eq(has_goal(after, local), Bool.or(Nat.is_lt(local, held), Nat.is_lt(local, parent))))

# Once a momentum at `height` was not imported, there is a goal iff the peer holds more than the
# node, or the last momentum it passed on is that one or was left out before, follows on what the
# peer holds and is above the local head.
def check_left_out(+p: M.PeerHead, +height: Nat, +local: Nat) -> Bool:
  match p:
    case M.PeerHead{held, relayed, unimported}:
      after = M.PeerHead.leave_out(M.PeerHead{held, relayed, unimported}, height)
      next = Bool.and(Bool.or(unimported, Nat.is_eq(relayed, height)), Nat.is_eq(relayed, 1n+held))
      bool_eq(has_goal(after, local), Bool.or(Nat.is_lt(local, held), Bool.and(next, Nat.is_lt(local, relayed))))

# The batch stops at i. The peer is blamed for it, and the hash is remembered or not.
def blamed_at(+o: M.BatchOutcome, +i: Nat, +remembered: Bool) -> Bool:
  match o:
    case M.BatchOutcome{c, idx_len, f, fi, d}:
      Bool.and(
        Nat.is_eq(c, i),
        Bool.and(
          Nat.is_eq(idx_len, i),
          Bool.and(
            Bool.and(f, Nat.is_eq(fi, i)),
            Bool.and(bool_eq(M.Disposition.poisons(d), remembered), M.Disposition.quarantines(d))
          )
        )
      )

def check_lower_ch_wins(+o: M.BatchOutcome, +i: Nat, +expected_d: M.Disposition) -> Bool:
  match o:
    case M.BatchOutcome{c, idx_len, f, fi, d}:
      Bool.and(
        Nat.is_eq(c, i),
        Bool.and(
          Nat.is_eq(idx_len, i),
          Bool.and(f, Bool.and(Nat.is_eq(fi, i), disp_eq(d, expected_d)))
        )
      )

# =============================================================================
# S1 Laws (1-4): Stage-2 Parallel Pre-Verify Matches Serial Sentinel Precedence
# =============================================================================

# Law 1: Stage-2 pre-verified MomentumStatic produces the exact same sentinel as serial.
law parallel_preverify_matches_serial_momentum:
  for +hash_ok: Bool
  for +sig_empty: Bool
  for +pk_empty: Bool
  for +sig_valid: Bool
  pre = M.Preverify.compute_mom(hash_ok, sig_valid)
  {mom_res_eq(M.MomentumStatic.parallel(pre, hash_ok, sig_empty, pk_empty, sig_valid), M.MomentumStatic.serial(hash_ok, sig_empty, pk_empty, sig_valid)) == True{} : Bool}

# Law 2: Stage-2 pre-verified AccountVerify produces the exact same sentinel as serial.
law parallel_preverify_matches_serial_account:
  for +hash_zero: Bool
  for +hash_ok: Bool
  for +sig_empty: Bool
  for +pk_empty: Bool
  for +sig_valid: Bool
  for +diff_ge_2_63: Bool
  for +pow_ok: Bool
  for +abi_trailing: Bool
  for +abi_noncanon: Bool
  for +dp_active: Bool
  pre = M.Preverify.compute_ab(hash_ok, sig_valid, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon)
  {ab_res_eq(M.AccountVerify.parallel(pre, hash_zero, hash_ok, sig_empty, pk_empty, sig_valid, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon, dp_active), M.AccountVerify.serial(hash_zero, hash_ok, sig_empty, pk_empty, sig_valid, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon, dp_active)) == True{} : Bool}

# Law 3: Empty signature precedes SigInvalid on momentum; zero hash precedes HashInvalid on account block.
law preverify_empty_sig_and_zero_hash_precedence:
  for +pk_empty: Bool
  for +sig_valid: Bool
  for +hash_ok: Bool
  for +sig_empty: Bool
  for +diff_ge_2_63: Bool
  for +pow_ok: Bool
  for +abi_trailing: Bool
  for +abi_noncanon: Bool
  for +dp_active: Bool
  m_pre = M.Preverify.compute_mom(True{}, sig_valid)
  a_pre = M.Preverify.compute_ab(hash_ok, sig_valid, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon)
  c1 = mom_res_eq(M.MomentumStatic.parallel(m_pre, True{}, True{}, pk_empty, sig_valid), M.ErrMSigMissing{})
  c2 = ab_res_eq(M.AccountVerify.parallel(a_pre, True{}, hash_ok, sig_empty, pk_empty, sig_valid, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon, dp_active), M.ErrAbHashMissing{})
  {Bool.and(c1, c2) == True{} : Bool}

# Law 4: Post-DynamicPlasmaSpork trailing bytes yields ErrAbTrailingBytes (not ErrAbHashInvalid)
# when all earlier AccountBlock checks pass, while pre-DP yields ErrAbHashInvalid.
law preverify_dp_trailing_bytes_precedence:
  for +abi_noncanon: Bool
  pre = M.Preverify.compute_ab(True{}, True{}, False{}, True{}, True{}, abi_noncanon)
  c_post = ab_res_eq(M.AccountVerify.parallel(pre, False{}, True{}, False{}, False{}, True{}, False{}, True{}, True{}, abi_noncanon, True{}), M.ErrAbTrailingBytes{})
  c_pre = ab_res_eq(M.AccountVerify.parallel(pre, False{}, True{}, False{}, False{}, True{}, False{}, True{}, True{}, abi_noncanon, False{}), M.ErrAbHashInvalid{})
  {Bool.and(c_post, c_pre) == True{} : Bool}

# =============================================================================
# S2 Laws (5-9): Stage-4b Off-Thread ChangesHash Equivalence, Ordering & C3
# =============================================================================

# Law 5: Pipelined Stage 4 + Stage 4b produces the exact same BatchOutcome
# (committed prefix, unwound in-RAM indexes, failed index, disposition) as serial execution.
law stage4b_changes_hash_matches_serial:
  for +batch: +List<M.BatchItem>
  {outcome_eq(M.Stage4b.pipeline_batch(batch), M.Stage4.serial_batch(batch)) == True{} : Bool}

# Law 6: A ChangesHash failure at height i ALWAYS beats any higher-height failure at j > i
# and unwinds both B_staging and in-RAM indexes strictly back to i (never leaking >= i).
law stage4b_lower_height_ch_mismatch_beats_higher_error_and_unwinds:
  for +h1: Nat
  for +mh1: Nat
  for +clen1: Nat
  for +post1: M.PostChErr
  for +h2: Nat
  for +mh2: Nat
  for +clen2: Nat
  for +pre2: M.PreChErr
  for +ab2: Bool
  for +mom2: Bool
  for +post2: M.PostChErr
  for +tail: +List<M.BatchItem>
  {check_lower_ch_wins(M.Stage4b.pipeline_batch(Con{M.BatchItem{h1, mh1, clen1, M.PreNone{}, False{}, True{}, post1}, Con{M.BatchItem{h2, mh2, clen2, pre2, ab2, mom2, post2}, tail}}), 0n, M.DispUncommittedBody{}) == True{} : Bool}

# Law 7: Within the same height j, Stage 4b waits for ChangesHash before reporting
# any post-ChangesHash error (e.g. PostProducerInvalid).
law stage4b_within_height_ch_precedes_post_ch_error:
  for +h: Nat
  for +mh: Nat
  for +clen: Nat
  for +rest: +List<M.BatchItem>
  c1 = check_lower_ch_wins(M.Stage4b.pipeline_batch(Con{M.BatchItem{h, mh, clen, M.PreNone{}, False{}, True{}, M.PostProducerInvalid{}}, rest}), 0n, M.DispUncommittedBody{})
  c2 = check_lower_ch_wins(M.Stage4b.pipeline_batch(Con{M.BatchItem{h, mh, 1n+clen, M.PreNone{}, True{}, False{}, M.PostProducerInvalid{}}, rest}), 0n, M.DispUncommittedBody{})
  {Bool.and(c1, c2) == True{} : Bool}

# Law 8: Alternate-valid-signature anti-poisoning (C3, momentum_vm.go:238-242):
# ANY Momentum.ChangesHash mismatch with Content.len() > 0 ALWAYS yields
# DispUncommittedBody (poisons == False, quarantines == True), NEVER poisoning rejected_candidates.
law stage4b_nonempty_content_mom_ch_never_poisons_alt_sig:
  for +h: Nat
  for +mh: Nat
  for +extra: Nat
  for +post: M.PostChErr
  for +rest: +List<M.BatchItem>
  c1 = is_uncommitted_body_disp(M.Stage4b.classify_mom_ch(1n+extra))
  c2 = check_lower_ch_wins(M.Stage4b.pipeline_batch(Con{M.BatchItem{h, mh, 1n+extra, M.PreNone{}, True{}, False{}, post}, rest}), 0n, M.DispUncommittedBody{})
  {Bool.and(c1, c2) == True{} : Bool}

# Law 9: Empty-content Momentum.ChangesHash mismatch (Content.is_empty()) yields
# DispPoisoning (MChangesHashInvalid: poisons == True, quarantines == True).
law stage4b_empty_content_mom_ch_poisons_rejected_candidates:
  for +h: Nat
  for +mh: Nat
  for +post: M.PostChErr
  for +rest: +List<M.BatchItem>
  c1 = is_poisoning_disp(M.Stage4b.classify_mom_ch(0n))
  c2 = check_lower_ch_wins(M.Stage4b.pipeline_batch(Con{M.BatchItem{h, mh, 0n, M.PreNone{}, True{}, False{}, post}, rest}), 0n, M.DispPoisoning{})
  {Bool.and(c1, c2) == True{} : Bool}

# =============================================================================
# S3 Laws (10-13): UncommittedBody Anti-Poisoning, VmRunPanic & TTL Sets
# =============================================================================

# Law 10: UncommittedBody quarantines the delivering peer (for ttl > 0) and NEVER
# inserts mom_hash into rejected_candidates (preserving honest-peer delivery!).
law uncommitted_body_quarantines_peer_never_poisons_hash:
  for +rej: +List<M.TtlEntry>
  for +quar: +List<M.TtlEntry>
  for +mom_hash: Nat
  for +peer: Nat
  for +now: Nat
  for +ttl: Nat
  for not_rej: {M.TtlSet.has(rej, mom_hash, now) == False{} : Bool}
  {check_guard_uncommitted(mom_hash, peer, now, M.Guard.record(M.GuardState{rej, quar}, M.FailUncommittedBody{}, mom_hash, peer, now, 1n+ttl)) == True{} : Bool}

# Law 11: The exact outcome of every failure laws 10 and 12 leave (go-zenon-v1
# internal/protocol/reorg.go isValidationRejection, shouldBlacklistMomentumHash):
#   - VmRunPanic, clock-dependent and context verdicts and a non-contiguous batch
#     quarantine the peer (for ttl > 0) and NEVER poison rejected_candidates;
#   - a missing parent quarantines the peer, and poisons the hash iff the bytes hash to it;
#   - internal/store failures, misplaced and inconclusive batches and deferred imports
#     NEVER quarantine the peer and NEVER poison rejected_candidates.
law only_failures_of_the_sender_quarantine_and_only_committed_ones_poison:
  for +rej: +List<M.TtlEntry>
  for +quar: +List<M.TtlEntry>
  for +mom_hash: Nat
  for +peer: Nat
  for +now: Nat
  for +ttl: Nat
  for +until: Nat
  c_panic = quarantines_peer_spares_hash(M.FailVmRunPanic{}, rej, quar, mom_hash, peer, now, ttl)
  c_clk = quarantines_peer_spares_hash(M.FailClockDependent{}, rej, quar, mom_hash, peer, now, ttl)
  c_ctx = quarantines_peer_spares_hash(M.FailContextVerdict{}, rej, quar, mom_hash, peer, now, ttl)
  c_gap = quarantines_peer_spares_hash(M.FailBatchNonContiguous{}, rej, quar, mom_hash, peer, now, ttl)
  c_forged = quarantines_peer_spares_hash(M.FailMissingParent{False{}}, rej, quar, mom_hash, peer, now, ttl)
  c_parent = quarantines_peer_and_poisons_hash(M.FailMissingParent{True{}}, rej, quar, mom_hash, peer, now, ttl)
  c_int = spares_peer_and_hash(M.FailInternalOrStore{}, rej, quar, mom_hash, peer, now, ttl)
  c_mis = spares_peer_and_hash(M.FailBatchMisplaced{}, rej, quar, mom_hash, peer, now, ttl)
  c_inc = spares_peer_and_hash(M.FailBatchInconclusive{}, rej, quar, mom_hash, peer, now, ttl)
  c_def = spares_peer_and_hash(M.FailImportDeferred{until}, rej, quar, mom_hash, peer, now, ttl)
  c_sender = Bool.and(c_panic, Bool.and(c_clk, Bool.and(c_ctx, Bool.and(c_gap, Bool.and(c_forged, c_parent)))))
  c_node = Bool.and(c_int, Bool.and(c_mis, Bool.and(c_inc, c_def)))
  {Bool.and(c_sender, c_node) == True{} : Bool}

# Law 12: Committed consensus failures ALWAYS poison rejected_candidates AND
# quarantine the delivering peer for ttl > 0.
law committed_consensus_failure_poisons_and_quarantines:
  for +rej: +List<M.TtlEntry>
  for +quar: +List<M.TtlEntry>
  for +mom_hash: Nat
  for +peer: Nat
  for +now: Nat
  for +ttl: Nat
  {check_guard_both(mom_hash, peer, now, M.Guard.record(M.GuardState{rej, quar}, M.FailCommittedConsensus{}, mom_hash, peer, now, 1n+ttl)) == True{} : Bool}

# Law 13: Single-entry TTL set is active iff t < until and expires cleanly at t >= until.
law rejected_candidate_and_quarantine_ttl_expiry:
  for +key: Nat
  for +until: Nat
  for +t: Nat
  {bool_eq(M.TtlSet.has(Con{M.TtlEntry{key, until}, Nil{}}, key, t), Nat.is_lt(t, until)) == True{} : Bool}

# =============================================================================
# S4 Laws (14-17): Strict > 30 Reorg Cap, Restore vs Keep & ImportDeferred
# =============================================================================

# Law 14: Exact 30-block reorg (frontier - target == 30) is ALLOWED when tail > frontier,
# while 31+ blocks (frontier - target > 30) is REFUSED with ReorgMisplaced.
law reorg_depth_strict_gt_30_cap:
  for +target_h: Nat
  for +extra_tail: Nat
  for +over: Nat
  c_ok = is_reorg_allowed(30n, M.Reorg.check(True{}, True{}, Nat.add(target_h, 30n), target_h, 1n+Nat.add(Nat.add(target_h, 30n), extra_tail)))
  c_rej = is_reorg_misplaced(M.Reorg.check(True{}, True{}, Nat.add(target_h, Nat.add(31n, over)), target_h, 1n+Nat.add(Nat.add(target_h, Nat.add(31n, over)), extra_tail)))
  {Bool.and(c_ok, c_rej) == True{} : Bool}

# Law 15: Within the 30-block reorg window, a side-chain with tail <= frontier
# (including equal height) is refused as ReorgInconclusive, while tail > frontier is allowed.
law reorg_requires_strictly_longer_sidechain:
  for +target_h: Nat
  for +d: Nat
  for +extra: Nat
  for +ok_depth: {Nat.is_le(d, 30n) == True{} : Bool}
  c_eq = is_reorg_inconclusive(M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, Nat.add(target_h, d)))
  c_shorter = is_reorg_inconclusive(M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, target_h))
  c_longer = is_reorg_allowed(d, M.Reorg.check(True{}, True{}, Nat.add(target_h, d), target_h, 1n+Nat.add(Nat.add(target_h, d), extra)))
  {Bool.and(c_eq, Bool.and(c_shorter, c_longer)) == True{} : Bool}

# Law 16: On mid-batch side-chain failure, the original branch is restored iff
# committed <= removed_len, and the applied prefix is kept iff committed > removed_len
# (strictly advancing canonical height beyond the replaced branch).
law reorg_mid_batch_failure_restores_iff_committed_le_removed:
  for +target_h: Nat
  for +removed_len: Nat
  for +committed: Nat
  {check_reorg_after_fail(target_h, removed_len, committed, M.Reorg.after_failure(target_h, removed_len, committed)) == True{} : Bool}

# Law 17: ImportDeferred at index prefix_len commits 0..prefix_len without blocking
# Stage 4, without poisoning or quarantining, and schedules DeferSync at base_h + prefix_len + 1.
law import_deferred_commits_prefix_nonblocking_no_penalty:
  for +base_h: Nat
  for +prefix_len: Nat
  for +peer: Nat
  for +until: Nat
  {check_defer_out(base_h, prefix_len, peer, until, M.Defer.handle(base_h, prefix_len, peer, until)) == True{} : Bool}

# =============================================================================
# S5 Laws (18-19): Inbound Per-Peer Token Bucket (8x DB Miss, 4 s Pacing, Bounded Debt)
# =============================================================================

# Law 18: The request budget of go-zenon-v1 budget.go, for any balance, cost, rate, burst, largest
# debt, elapsed time and resolution of the clock:
#   - A DB miss costs 8 and a hit 1, also when the 7 more follow only after the work.
#   - Time refills the bucket at its rate, up to the burst.
#   - A request the balance covers is served at once. If the refill covers it within 4 seconds, it
#     waits as long as that takes, no longer, and is then paid without debt.
#   - A request that would have to wait longer does not wait. It is served on debt, and refused only
#     if the balance would fall below -max_debt. Always refused are a cost above the burst, and one
#     the balance does not cover when nothing refills.
#   - A refused request is charged as well. No balance falls below -max_debt.
law request_budget_miss_costs_8x_paces_up_to_4s_and_bounds_debt:
  for +b: M.Bucket
  for +idle: Nat
  for +cost: Nat
  for +misses: Nat
  for +late: Nat
  for +rate: Nat
  for +burst: Nat
  for +max_debt: Nat
  for +tick: Nat
  +second = {1n+tick : Nat}
  +now = M.Budget.elapse(b, idle, rate, burst, second)
  c_cost = Bool.and(Nat.is_eq(M.Budget.lookup_cost(False{}), 1n), Nat.is_eq(M.Budget.lookup_cost(True{}), 8n))
  c_miss = check_charge(now, Nat.mul(misses, 8n), max_debt, M.Budget.look_up_misses(now, misses, max_debt))
  c_time = check_elapsed(b, idle, rate, burst, second, now)
  c_admit = check_admission(now, cost, rate, burst, max_debt, second, late, M.Budget.admit(now, cost, rate, burst, max_debt, second, late))
  {Bool.and(c_cost, Bool.and(c_miss, Bool.and(c_time, c_admit))) == True{} : Bool}

# Law 19: Token bucket refill is always clamped to burst capacity `cap`.
law request_budget_refill_clamped_to_burst_cap:
  for +tokens: Nat
  for +elapsed: Nat
  for +rate: Nat
  for +cap: Nat
  {Nat.is_le(M.Budget.refill(tokens, elapsed, rate, cap), cap) == True{} : Bool}

# =============================================================================
# S2 Law (20): Whom A Refused Momentum Is Held Against, And Whether It Is Remembered
# =============================================================================

# Law 20: A momentum refused for itself always blames the peer that sent it, at its own height
# (go-zenon-v1 internal/protocol/reorg.go:308 isValidationRejection). Its hash is remembered iff
# the verdict is on the header, which the hash alone decides (reorg.go:336
# isPureHashCommittedHeaderVerdict, reorg.go:362 shouldBlacklistMomentumHash): not for a wrong
# hash, signature or public key, nor for a producer that is not elected.
law stage4b_blames_the_peer_and_remembers_only_what_the_hash_decides:
  for +h: Nat
  for +mh: Nat
  for +clen: Nat
  for +ab: Bool
  for +mom: Bool
  for +post: M.PostChErr
  for +rest: +List<M.BatchItem>
  header = blamed_at(M.Stage4b.pipeline_batch(Con{M.BatchItem{h, mh, clen, M.PreHeaderInvalid{}, ab, mom, post}, rest}), 0n, True{})
  static = blamed_at(M.Stage4b.pipeline_batch(Con{M.BatchItem{h, mh, clen, M.PreStaticInvalid{}, ab, mom, post}, rest}), 0n, False{})
  producer = blamed_at(M.Stage4b.pipeline_batch(Con{M.BatchItem{h, mh, clen, M.PreNone{}, True{}, True{}, M.PostProducerInvalid{}}, rest}), 0n, False{})
  {Bool.and(header, Bool.and(static, producer)) == True{} : Bool}

# =============================================================================
# S6 Laws (21-24): Relayed Momentums & Momentums Ahead Of The Clock
# =============================================================================

# Law 21: A timestamp ahead of the local clock excuses only what the elected producer signed. Then
# nobody pays and nothing is remembered, however the momentum came: it can be valid moments later,
# or on another node. A forged one is held against the peer that served it, but not remembered. If
# this node can't tell who is elected, that is its own failure.
law momentum_ahead_of_the_clock_blames_only_a_forger:
  for +rej: +List<M.TtlEntry>
  for +quar: +List<M.TtlEntry>
  for +mom_hash: Nat
  for +peer: Nat
  for +now: Nat
  for +ttl: Nat
  c_genuine = spares_peer_and_hash(M.Early.failure(M.MadeByElected{}), rej, quar, mom_hash, peer, now, ttl)
  c_forged = quarantines_peer_spares_hash(M.Early.failure(M.Forged{}), rej, quar, mom_hash, peer, now, ttl)
  c_undecided = spares_peer_and_hash(M.Early.failure(M.Undecided{}), rej, quar, mom_hash, peer, now, ttl)
  {Bool.and(c_genuine, Bool.and(c_forged, c_undecided)) == True{} : Bool}

# Law 22: Whatever is wrong with a momentum, the peer that merely passed it on never pays, and its
# hash is remembered exactly if it would be had the peer served it. A peer that served it on request
# is treated as laws 10 to 12, 20 and 21 say.
law nobody_answers_for_a_relayed_momentum:
  for +f: M.FailureKind
  for +rej: +List<M.TtlEntry>
  for +quar: +List<M.TtlEntry>
  for +mom_hash: Nat
  for +peer: Nat
  for +now: Nat
  for +ttl: Nat
  for +t: Nat
  recorded = M.Guard.record(M.GuardState{rej, quar}, f, mom_hash, peer, now, ttl)
  passed_on = M.Guard.receive(M.PassedOn{}, M.GuardState{rej, quar}, f, mom_hash, peer, now, ttl)
  c_peer = check_quarantine_same(quar, peer, t, passed_on)
  c_hash = check_same_hashes(mom_hash, t, passed_on, recorded)
  c_served = {M.Guard.receive(M.OnRequest{}, M.GuardState{rej, quar}, f, mom_hash, peer, now, ttl) == recorded : M.GuardState}
  {Bool.and(c_peer, c_hash) == True{} : Bool} & c_served

# Law 23: Passing on a momentum shows that the peer holds the parent and no more. The node lags
# behind a peer iff that one holds more, so momentums that nobody holds can't keep a pillar from
# producing.
law relayed_momentum_advertises_its_parent_only:
  for +p: M.PeerHead
  for +parent: Nat
  for +local: Nat
  {bool_eq(M.PeerHead.lags(M.PeerHead.pass_on(p, parent), local), Bool.or(M.PeerHead.lags(p, local), Nat.is_lt(local, parent))) == True{} : Bool}

# Law 24: The last momentum a peer passed on is worth a session of its own iff the node was left
# without it and it follows on what the peer holds. It can be an altered copy of the one the peer
# has there. A new one is left to the fetcher first.
law relayed_momentum_is_sought_only_if_left_out:
  for +p: M.PeerHead
  for +parent: Nat
  for +height: Nat
  for +local: Nat
  {Bool.and(check_new(p, parent, local), check_left_out(p, height, local)) == True{} : Bool}
