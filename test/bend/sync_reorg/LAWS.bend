import Base
import ./sync_reorg.bend as M

# 19 universal laws for Phase 6 sync pipeline, Stage-2 pre-verification,
# Stage-4b off-thread ChangesHash ordering/unwind/C3 disposition,
# UncommittedBodyError anti-poisoning, a penalty for every fault of the sender,
# strict > 30-block reorg cap, side-chain restore vs prefix retention,
# non-blocking ImportDeferred, and 8x DB-miss peer request budget.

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

def check_reserve_miss.imm(+o: M.ReserveOut, +tokens: Nat) -> Bool:
  match o:
    case M.ResImmediate{rem}:
      Nat.is_eq(rem, Nat.sub(tokens, 8n))
    case _:
      False{}

def check_reserve_miss.refused(+o: M.ReserveOut, +tokens: Nat) -> Bool:
  match o:
    case M.ResRefused{rem}:
      Nat.is_eq(rem, tokens)
    case _:
      False{}

def check_reserve_miss.short(+rate: Nat, +o: M.ReserveOut, +tokens: Nat) -> Bool:
  match rate:
    case 0n:
      check_reserve_miss.refused(o, tokens)
    case 1n+_:
      match o:
        case M.ResPaced{debt}:
          Nat.is_eq(debt, Nat.sub(8n, tokens))
        case _:
          False{}

def check_reserve_miss.in_burst(+ge: Bool, +rate: Nat, +o: M.ReserveOut, +tokens: Nat) -> Bool:
  match ge:
    case True{}:
      check_reserve_miss.imm(o, tokens)
    case False{}:
      check_reserve_miss.short(rate, o, tokens)

def check_reserve_miss.go(+over: Bool, +rate: Nat, +o: M.ReserveOut, +tokens: Nat) -> Bool:
  match over:
    case True{}:
      check_reserve_miss.refused(o, tokens)
    case False{}:
      check_reserve_miss.in_burst(Nat.is_ge(tokens, 8n), rate, o, tokens)

def check_reserve_miss(+tokens: Nat, +rate: Nat, +cap: Nat, +o: M.ReserveOut) -> Bool:
  check_reserve_miss.go(Nat.is_gt(8n, cap), rate, o, tokens)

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
# S5 Laws (18-19): Inbound Per-Peer Dual Token Bucket (8x DB-Miss Penalty)
# =============================================================================

# Law 18: DB lookup miss costs 8x hit (8 vs 1); `reserve` refuses only when
# cost > cap or (tokens < cost and rate == 0) leaving tokens unchanged, succeeds
# immediately when tokens >= 8 (remaining = tokens - 8), and otherwise deducts
# into negative pacing debt `8 - tokens` (exact Go `tokenBucket.reserve`).
law request_budget_miss_costs_8x_hit_and_paces_deficit:
  for +tokens: Nat
  for +rate: Nat
  for +cap: Nat
  c_cost = Bool.and(Nat.is_eq(M.Budget.lookup_cost(False{}), 1n), Nat.is_eq(M.Budget.lookup_cost(True{}), 8n))
  c_res = check_reserve_miss(tokens, rate, cap, M.Budget.reserve_lookup(tokens, rate, cap, True{}))
  {Bool.and(c_cost, c_res) == True{} : Bool}

# Law 19: Token bucket refill is always clamped to burst capacity `cap`.
law request_budget_refill_clamped_to_burst_cap:
  for +tokens: Nat
  for +elapsed: Nat
  for +rate: Nat
  for +cap: Nat
  {Nat.is_le(M.Budget.refill(tokens, elapsed, rate, cap), cap) == True{} : Bool}
