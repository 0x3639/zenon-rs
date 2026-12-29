import Base
import ./sync_reorg.bend as M

# Concrete witnesses for all 49 sync_reorg mutants in test/bend/mutants.py.
# Self-contained (imports only Base and ./sync_reorg.bend).
# Every witness evaluates to True on the verified model and False on its mutant.

def bool_eq(+a: Bool, +b: Bool) -> Bool:
  match a b:
    case True{} True{}:
      True{}
    case False{} False{}:
      True{}
    case _ _:
      False{}

def is_m_sig_missing(+r: M.MomStaticRes) -> Bool:
  match r:
    case M.ErrMSigMissing{}:
      True{}
    case _:
      False{}

def is_ab_hash_missing(+r: M.AbVerifyRes) -> Bool:
  match r:
    case M.ErrAbHashMissing{}:
      True{}
    case _:
      False{}

def is_ab_trailing(+r: M.AbVerifyRes) -> Bool:
  match r:
    case M.ErrAbTrailingBytes{}:
      True{}
    case _:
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
      Bool.and(Nat.is_eq(c1, c2), Bool.and(Nat.is_eq(i1, i2), Bool.and(bool_eq(f1, f2), Bool.and(Nat.is_eq(fi1, fi2), disp_eq(d1, d2)))))

def check_lower(+o: M.BatchOutcome, +i: Nat, +expected_d: M.Disposition) -> Bool:
  match o:
    case M.BatchOutcome{c, idx_len, f, fi, d}:
      Bool.and(Nat.is_eq(c, i), Bool.and(Nat.is_eq(idx_len, i), Bool.and(f, Bool.and(Nat.is_eq(fi, i), disp_eq(d, expected_d)))))

def is_uncommitted(+d: M.Disposition) -> Bool:
  match d:
    case M.DispUncommittedBody{}:
      Bool.and(Bool.not(M.Disposition.poisons(M.DispUncommittedBody{})), M.Disposition.quarantines(M.DispUncommittedBody{}))
    case _:
      False{}

def is_poisoning(+d: M.Disposition) -> Bool:
  match d:
    case M.DispPoisoning{}:
      Bool.and(M.Disposition.poisons(M.DispPoisoning{}), M.Disposition.quarantines(M.DispPoisoning{}))
    case _:
      False{}

# What the outcome of a batch means for the memory of refused hashes and for the peer.
def penalty(+o: M.BatchOutcome, +poisons: Bool, +quarantines: Bool) -> Bool:
  match o:
    case M.BatchOutcome{_, _, _, _, d}:
      Bool.and(bool_eq(M.Disposition.poisons(d), poisons), bool_eq(M.Disposition.quarantines(d), quarantines))

# The batch stops at i. The peer is blamed for it, and the hash is not remembered.
def blamed_only(+o: M.BatchOutcome, +i: Nat) -> Bool:
  Bool.and(check_lower(o, i, M.DispQuarantineOnly{}), penalty(o, False{}, True{}))

def check_guard(+st: M.GuardState, +expect_rej: Bool, +expect_quar: Bool, +mh: Nat, +peer: Nat, +now: Nat) -> Bool:
  match st:
    case M.GuardState{rej, quar}:
      Bool.and(bool_eq(M.TtlSet.has(rej, mh, now), expect_rej), bool_eq(M.TtlSet.has(quar, peer, now), expect_quar))

def is_reorg_allowed_30(+o: M.ReorgCheckOut) -> Bool:
  match o:
    case M.ReorgAllowed{d}:
      Nat.is_eq(d, 30n)
    case _:
      False{}

def is_reorg_inconclusive(+o: M.ReorgCheckOut) -> Bool:
  match o:
    case M.ReorgInconclusive{}:
      True{}
    case _:
      False{}

def is_reorg_restored_105(+o: M.ReorgFailOut) -> Bool:
  match o:
    case M.ReorgRestored{h}:
      Nat.is_eq(h, 105n)
    case _:
      False{}

def holds(+b: M.Bucket, +credit: Nat, +debt: Nat) -> Bool:
  match b:
    case M.Bucket{c, d, _}:
      Nat.is_eq(Nat.add(c, debt), Nat.add(credit, d))

def is_served(+o: M.Admission, +waited: Nat, +credit: Nat, +debt: Nat) -> Bool:
  match o:
    case M.Admitted{w, after}:
      Bool.and(Nat.is_eq(w, waited), holds(after, credit, debt))
    case _:
      False{}

def is_refused(+o: M.Admission, +credit: Nat, +debt: Nat) -> Bool:
  match o:
    case M.Refused{after}:
      holds(after, credit, debt)
    case _:
      False{}

def is_covered(+c: M.Charge, +credit: Nat, +debt: Nat) -> Bool:
  match c:
    case M.Charge{covered, after}:
      Bool.and(covered, holds(after, credit, debt))

# 1. preverify-checks-sig-before-empty
def w_preverify_checks_sig_before_empty() -> Bool:
  is_m_sig_missing(M.MomentumStatic.parallel(M.Preverify.compute_mom(True{}, False{}), True{}, True{}, False{}, False{}))

# 2. preverify-account-checks-hash-before-zero
def w_preverify_account_checks_hash_before_zero() -> Bool:
  is_ab_hash_missing(M.AccountVerify.parallel(M.Preverify.compute_ab(False{}, True{}, False{}, True{}, False{}, False{}), True{}, False{}, False{}, False{}, True{}, False{}, True{}, False{}, False{}, True{}))

# 3. preverify-drops-dp-trailing-bytes
def w_preverify_drops_dp_trailing_bytes() -> Bool:
  is_ab_trailing(M.AccountVerify.parallel(M.Preverify.compute_ab(True{}, True{}, False{}, True{}, True{}, False{}), False{}, True{}, False{}, False{}, True{}, False{}, True{}, True{}, False{}, True{}))

# 4. stage4b-skips-lower-height-barrier
def w_stage4b_skips_lower_height_barrier() -> Bool:
  check_lower(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, False{}, True{}, M.PostNone{}}, M.BatchItem{11n, 101n, 0n, M.PreStaticInvalid{}, True{}, True{}, M.PostNone{}}]), 0n, M.DispUncommittedBody{})

# 5. stage4b-reports-producer-before-ch
def w_stage4b_reports_producer_before_ch() -> Bool:
  check_lower(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, False{}, True{}, M.PostProducerInvalid{}}]), 0n, M.DispUncommittedBody{})

# 6. stage4b-forgets-index-unwind
def w_stage4b_forgets_index_unwind() -> Bool:
  outcome_eq(
    M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, False{}, True{}, M.PostNone{}}, M.BatchItem{11n, 101n, 0n, M.PreNone{}, True{}, True{}, M.PostNone{}}]),
    M.Stage4.serial_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, False{}, True{}, M.PostNone{}}, M.BatchItem{11n, 101n, 0n, M.PreNone{}, True{}, True{}, M.PostNone{}}])
  )

# 7. stage4b-nonempty-mom-ch-poisons-alt-sig (EXPLICIT alternate-valid-signature witness!)
def w_stage4b_nonempty_mom_ch_poisons_alt_sig() -> Bool:
  Bool.and(
    is_uncommitted(M.Stage4b.classify_mom_ch(1n)),
    check_lower(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, True{}, False{}, M.PostNone{}}]), 0n, M.DispUncommittedBody{})
  )

# 8. stage4b-empty-mom-ch-skips-poison
def w_stage4b_empty_mom_ch_skips_poison() -> Bool:
  Bool.and(
    is_poisoning(M.Stage4b.classify_mom_ch(0n)),
    check_lower(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 0n, M.PreNone{}, True{}, False{}, M.PostNone{}}]), 0n, M.DispPoisoning{})
  )

# 9. stage4b-wrong-producer-is-remembered
def w_stage4b_wrong_producer_is_remembered() -> Bool:
  penalty(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, True{}, True{}, M.PostProducerInvalid{}}]), False{}, True{})

# 10. stage4b-wrong-producer-spares-peer
def w_stage4b_wrong_producer_spares_peer() -> Bool:
  blamed_only(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, True{}, True{}, M.PostNone{}}, M.BatchItem{11n, 101n, 1n, M.PreNone{}, True{}, True{}, M.PostProducerInvalid{}}]), 1n)

# 11. stage4b-bad-signature-is-remembered
def w_stage4b_bad_signature_is_remembered() -> Bool:
  penalty(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreStaticInvalid{}, True{}, True{}, M.PostNone{}}]), False{}, True{})

# 12. stage4b-header-verdict-is-forgotten
def w_stage4b_header_verdict_is_forgotten() -> Bool:
  penalty(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreHeaderInvalid{}, True{}, True{}, M.PostNone{}}]), True{}, True{})

# 13. uncommitted-body-poisons-rejected
def w_uncommitted_body_poisons_rejected() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailUncommittedBody{}, 42n, 7n, 100n, 3600n), False{}, True{}, 42n, 7n, 100n)

# 14. clock-dependent-poisons-rejected
def w_clock_dependent_poisons_rejected() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailClockDependent{}, 42n, 7n, 100n, 3600n), False{}, True{}, 42n, 7n, 100n)

# 15. missing-parent-poisons-forged-hash
def w_missing_parent_poisons_forged_hash() -> Bool:
  Bool.and(
    check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailMissingParent{False{}}, 42n, 7n, 100n, 3600n), False{}, True{}, 42n, 7n, 100n),
    check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailMissingParent{True{}}, 42n, 7n, 100n, 3600n), True{}, True{}, 42n, 7n, 100n)
  )

# 16. vm-run-panic-spares-peer
def w_vm_run_panic_spares_peer() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailVmRunPanic{}, 42n, 7n, 100n, 3600n), False{}, True{}, 42n, 7n, 100n)

# 17. internal-failure-quarantines-peer
def w_internal_failure_quarantines_peer() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailInternalOrStore{}, 42n, 7n, 100n, 3600n), False{}, False{}, 42n, 7n, 100n)

# 18. deferred-import-quarantines-peer
def w_deferred_import_quarantines_peer() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailImportDeferred{130n}, 42n, 7n, 100n, 3600n), False{}, False{}, 42n, 7n, 100n)

# 19. misplaced-batch-quarantines-peer
def w_misplaced_batch_quarantines_peer() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.FailBatchMisplaced{}, 42n, 7n, 100n, 3600n), False{}, False{}, 42n, 7n, 100n)

# 20. reorg-cap-uses-ge-30
def w_reorg_cap_uses_ge_30() -> Bool:
  is_reorg_allowed_30(M.Reorg.check(True{}, True{}, 130n, 100n, 131n))

# 21. reorg-accepts-equal-length-sidechain
def w_reorg_accepts_equal_length_sidechain() -> Bool:
  is_reorg_inconclusive(M.Reorg.check(True{}, True{}, 110n, 100n, 110n))

# 22. reorg-keeps-shorter-failed-prefix
def w_reorg_keeps_shorter_failed_prefix() -> Bool:
  is_reorg_restored_105(M.Reorg.after_failure(100n, 5n, 5n))

# For the budget: 10 ticks to a second, a burst of 10 tokens and, unless said otherwise, one
# token refilled per second.

# 23. budget-miss-uses-1x-cost
def w_budget_miss_uses_1x_cost() -> Bool:
  Bool.and(
    Nat.is_eq(M.Budget.lookup_cost(True{}), 8n),
    is_covered(M.Budget.look_up_misses(M.Bucket{7n, 0n, 0n}, 1n, 10n), 0n, 1n)
  )

# 24. budget-refused-request-is-free: 5 tokens too many, and a debt of 4 at most.
def w_budget_refused_request_is_free() -> Bool:
  is_refused(M.Budget.admit(M.Bucket{0n, 0n, 0n}, 5n, 1n, 10n, 4n, 10n, 0n), 0n, 4n)

# 25. budget-oversized-request-is-free: 11 tokens never fit the burst.
def w_budget_oversized_request_is_free() -> Bool:
  is_refused(M.Budget.admit(M.Bucket{10n, 0n, 0n}, 11n, 1n, 10n, 10n, 10n, 0n), 0n, 1n)

# 26. budget-debt-has-no-limit
def w_budget_debt_has_no_limit() -> Bool:
  is_refused(M.Budget.admit(M.Bucket{0n, 3n, 0n}, 9n, 1n, 10n, 4n, 10n, 0n), 0n, 4n)

# 27. budget-waits-longer-than-4s: 4 tokens are worth the wait, 5 are not.
def w_budget_waits_longer_than_4s() -> Bool:
  Bool.and(
    is_served(M.Budget.admit(M.Bucket{0n, 0n, 0n}, 4n, 1n, 10n, 10n, 10n, 0n), 40n, 0n, 0n),
    is_served(M.Budget.admit(M.Bucket{0n, 0n, 0n}, 5n, 1n, 10n, 10n, 10n, 0n), 0n, 0n, 5n)
  )

# 28. budget-refuses-before-debt-limit: a debt of exactly 5 is allowed.
def w_budget_refuses_before_debt_limit() -> Bool:
  is_served(M.Budget.admit(M.Bucket{0n, 0n, 0n}, 5n, 1n, 10n, 5n, 10n, 0n), 0n, 0n, 5n)

# 29. budget-paced-request-runs-into-debt
def w_budget_paced_request_runs_into_debt() -> Bool:
  is_served(M.Budget.admit(M.Bucket{1n, 0n, 0n}, 3n, 1n, 10n, 10n, 10n, 0n), 20n, 0n, 0n)

# 30. budget-wait-rounds-down: at 3 tokens per second, the first one takes 3.33 ticks.
def w_budget_wait_rounds_down() -> Bool:
  is_served(M.Budget.admit(M.Bucket{0n, 0n, 0n}, 1n, 3n, 10n, 10n, 10n, 0n), 4n, 0n, 0n)

# 31. budget-refill-loses-part-of-token: twice half a second.
def w_budget_refill_loses_part_of_token() -> Bool:
  holds(M.Budget.elapse(M.Budget.elapse(M.Bucket{0n, 0n, 0n}, 5n, 1n, 10n, 10n), 5n, 1n, 10n, 10n), 1n, 0n)

# 32. stage4b-both-sides-remember-wrong-producer
def w_stage4b_both_sides_remember_wrong_producer() -> Bool:
  blamed_only(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, True{}, True{}, M.PostProducerInvalid{}}]), 0n)

# 33. stage4b-both-sides-remember-bad-signature
def w_stage4b_both_sides_remember_bad_signature() -> Bool:
  blamed_only(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreStaticInvalid{}, True{}, True{}, M.PostNone{}}]), 0n)

# 34. stage4b-both-sides-forget-header-verdict
def w_stage4b_both_sides_forget_header_verdict() -> Bool:
  penalty(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreHeaderInvalid{}, True{}, True{}, M.PostNone{}}]), True{}, True{})

# 35. quarantine-only-spares-peer
def w_quarantine_only_spares_peer() -> Bool:
  penalty(M.Stage4b.pipeline_batch([M.BatchItem{10n, 100n, 1n, M.PreNone{}, True{}, True{}, M.PostProducerInvalid{}}]), False{}, True{})

# For momentums ahead of the clock and relayed ones: hash 42, peer 7, time 100, and heights.

# 36. early-momentum-quarantines-peer
def w_early_momentum_quarantines_peer() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.Early.failure(M.MadeByElected{}), 42n, 7n, 100n, 3600n), False{}, False{}, 42n, 7n, 100n)

# 37. early-momentum-poisons-rejected
def w_early_momentum_poisons_rejected() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.Early.failure(M.MadeByElected{}), 42n, 7n, 100n, 3600n), False{}, False{}, 42n, 7n, 100n)

# 38. forged-early-momentum-spares-peer
def w_forged_early_momentum_spares_peer() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.Early.failure(M.Forged{}), 42n, 7n, 100n, 3600n), False{}, True{}, 42n, 7n, 100n)

# 39. undecided-producer-quarantines-peer
def w_undecided_producer_quarantines_peer() -> Bool:
  check_guard(M.Guard.record(M.GuardState{Nil{}, Nil{}}, M.Early.failure(M.Undecided{}), 42n, 7n, 100n, 3600n), False{}, False{}, 42n, 7n, 100n)

# 40. relay-quarantines-peer
def w_relay_quarantines_peer() -> Bool:
  check_guard(M.Guard.receive(M.PassedOn{}, M.GuardState{Nil{}, Nil{}}, M.FailCommittedConsensus{}, 42n, 7n, 100n, 3600n), True{}, False{}, 42n, 7n, 100n)

# 41. relayed-verdict-is-forgotten
def w_relayed_verdict_is_forgotten() -> Bool:
  check_guard(M.Guard.receive(M.PassedOn{}, M.GuardState{Nil{}, Nil{}}, M.FailCommittedConsensus{}, 42n, 7n, 100n, 3600n), True{}, False{}, 42n, 7n, 100n)

# 42. request-spares-peer
def w_request_spares_peer() -> Bool:
  check_guard(M.Guard.receive(M.OnRequest{}, M.GuardState{Nil{}, Nil{}}, M.FailCommittedConsensus{}, 42n, 7n, 100n, 3600n), True{}, True{}, 42n, 7n, 100n)

# 43. relay-advertises-the-momentum-itself: the peer holds 9, and so does the node.
def w_relay_advertises_the_momentum_itself() -> Bool:
  Bool.not(M.PeerHead.lags(M.PeerHead.pass_on(M.PeerHead{4n, 4n, False{}}, 9n), 9n))

# 44. relay-lowers-the-head
def w_relay_lowers_the_head() -> Bool:
  M.PeerHead.lags(M.PeerHead.pass_on(M.PeerHead{9n, 9n, False{}}, 4n), 6n)

# 45. left-out-momentum-is-never-sought
def w_left_out_momentum_is_never_sought() -> Bool:
  Nat.is_eq(M.PeerHead.goal(M.PeerHead.leave_out(M.PeerHead.pass_on(M.PeerHead{4n, 4n, False{}}, 9n), 10n), 9n), 10n)

# 46. relayed-momentum-is-sought-at-once: the fetcher has it.
def w_relayed_momentum_is_sought_at_once() -> Bool:
  Nat.is_eq(M.PeerHead.goal(M.PeerHead.pass_on(M.PeerHead{4n, 4n, False{}}, 9n), 9n), 9n)

# 47. left-out-momentum-is-sought-across-a-gap: the peer holds 4, nobody knows what is between.
def w_left_out_momentum_is_sought_across_a_gap() -> Bool:
  Nat.is_eq(M.PeerHead.goal(M.PeerHead{4n, 9n, True{}}, 6n), 4n)

# 48. new-relay-counts-as-left-out: 9 was left out, 10 is new.
def w_new_relay_counts_as_left_out() -> Bool:
  Nat.is_eq(M.PeerHead.goal(M.PeerHead.pass_on(M.PeerHead{8n, 9n, True{}}, 9n), 9n), 9n)

# 49. any-failure-leaves-out-the-last-relay: 8 failed, not 10.
def w_any_failure_leaves_out_the_last_relay() -> Bool:
  Nat.is_eq(M.PeerHead.goal(M.PeerHead.leave_out(M.PeerHead{9n, 10n, False{}}, 8n), 9n), 9n)

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("preverify-checks-sig-before-empty " ++ Bool.show(w_preverify_checks_sig_before_empty()) ++ "\n")
    IO.print("preverify-account-checks-hash-before-zero " ++ Bool.show(w_preverify_account_checks_hash_before_zero()) ++ "\n")
    IO.print("preverify-drops-dp-trailing-bytes " ++ Bool.show(w_preverify_drops_dp_trailing_bytes()) ++ "\n")
    IO.print("stage4b-skips-lower-height-barrier " ++ Bool.show(w_stage4b_skips_lower_height_barrier()) ++ "\n")
    IO.print("stage4b-reports-producer-before-ch " ++ Bool.show(w_stage4b_reports_producer_before_ch()) ++ "\n")
    IO.print("stage4b-forgets-index-unwind " ++ Bool.show(w_stage4b_forgets_index_unwind()) ++ "\n")
    IO.print("stage4b-nonempty-mom-ch-poisons-alt-sig " ++ Bool.show(w_stage4b_nonempty_mom_ch_poisons_alt_sig()) ++ "\n")
    IO.print("stage4b-empty-mom-ch-skips-poison " ++ Bool.show(w_stage4b_empty_mom_ch_skips_poison()) ++ "\n")
    IO.print("stage4b-wrong-producer-is-remembered " ++ Bool.show(w_stage4b_wrong_producer_is_remembered()) ++ "\n")
    IO.print("stage4b-wrong-producer-spares-peer " ++ Bool.show(w_stage4b_wrong_producer_spares_peer()) ++ "\n")
    IO.print("stage4b-bad-signature-is-remembered " ++ Bool.show(w_stage4b_bad_signature_is_remembered()) ++ "\n")
    IO.print("stage4b-header-verdict-is-forgotten " ++ Bool.show(w_stage4b_header_verdict_is_forgotten()) ++ "\n")
    IO.print("uncommitted-body-poisons-rejected " ++ Bool.show(w_uncommitted_body_poisons_rejected()) ++ "\n")
    IO.print("clock-dependent-poisons-rejected " ++ Bool.show(w_clock_dependent_poisons_rejected()) ++ "\n")
    IO.print("missing-parent-poisons-forged-hash " ++ Bool.show(w_missing_parent_poisons_forged_hash()) ++ "\n")
    IO.print("vm-run-panic-spares-peer " ++ Bool.show(w_vm_run_panic_spares_peer()) ++ "\n")
    IO.print("internal-failure-quarantines-peer " ++ Bool.show(w_internal_failure_quarantines_peer()) ++ "\n")
    IO.print("deferred-import-quarantines-peer " ++ Bool.show(w_deferred_import_quarantines_peer()) ++ "\n")
    IO.print("misplaced-batch-quarantines-peer " ++ Bool.show(w_misplaced_batch_quarantines_peer()) ++ "\n")
    IO.print("reorg-cap-uses-ge-30 " ++ Bool.show(w_reorg_cap_uses_ge_30()) ++ "\n")
    IO.print("reorg-accepts-equal-length-sidechain " ++ Bool.show(w_reorg_accepts_equal_length_sidechain()) ++ "\n")
    IO.print("reorg-keeps-shorter-failed-prefix " ++ Bool.show(w_reorg_keeps_shorter_failed_prefix()) ++ "\n")
    IO.print("budget-miss-uses-1x-cost " ++ Bool.show(w_budget_miss_uses_1x_cost()) ++ "\n")
    IO.print("budget-refused-request-is-free " ++ Bool.show(w_budget_refused_request_is_free()) ++ "\n")
    IO.print("budget-oversized-request-is-free " ++ Bool.show(w_budget_oversized_request_is_free()) ++ "\n")
    IO.print("budget-debt-has-no-limit " ++ Bool.show(w_budget_debt_has_no_limit()) ++ "\n")
    IO.print("budget-waits-longer-than-4s " ++ Bool.show(w_budget_waits_longer_than_4s()) ++ "\n")
    IO.print("budget-refuses-before-debt-limit " ++ Bool.show(w_budget_refuses_before_debt_limit()) ++ "\n")
    IO.print("budget-paced-request-runs-into-debt " ++ Bool.show(w_budget_paced_request_runs_into_debt()) ++ "\n")
    IO.print("budget-wait-rounds-down " ++ Bool.show(w_budget_wait_rounds_down()) ++ "\n")
    IO.print("budget-refill-loses-part-of-token " ++ Bool.show(w_budget_refill_loses_part_of_token()) ++ "\n")
    IO.print("stage4b-both-sides-remember-wrong-producer " ++ Bool.show(w_stage4b_both_sides_remember_wrong_producer()) ++ "\n")
    IO.print("stage4b-both-sides-remember-bad-signature " ++ Bool.show(w_stage4b_both_sides_remember_bad_signature()) ++ "\n")
    IO.print("stage4b-both-sides-forget-header-verdict " ++ Bool.show(w_stage4b_both_sides_forget_header_verdict()) ++ "\n")
    IO.print("quarantine-only-spares-peer " ++ Bool.show(w_quarantine_only_spares_peer()) ++ "\n")
    IO.print("early-momentum-quarantines-peer " ++ Bool.show(w_early_momentum_quarantines_peer()) ++ "\n")
    IO.print("early-momentum-poisons-rejected " ++ Bool.show(w_early_momentum_poisons_rejected()) ++ "\n")
    IO.print("forged-early-momentum-spares-peer " ++ Bool.show(w_forged_early_momentum_spares_peer()) ++ "\n")
    IO.print("undecided-producer-quarantines-peer " ++ Bool.show(w_undecided_producer_quarantines_peer()) ++ "\n")
    IO.print("relay-quarantines-peer " ++ Bool.show(w_relay_quarantines_peer()) ++ "\n")
    IO.print("relayed-verdict-is-forgotten " ++ Bool.show(w_relayed_verdict_is_forgotten()) ++ "\n")
    IO.print("request-spares-peer " ++ Bool.show(w_request_spares_peer()) ++ "\n")
    IO.print("relay-advertises-the-momentum-itself " ++ Bool.show(w_relay_advertises_the_momentum_itself()) ++ "\n")
    IO.print("relay-lowers-the-head " ++ Bool.show(w_relay_lowers_the_head()) ++ "\n")
    IO.print("left-out-momentum-is-never-sought " ++ Bool.show(w_left_out_momentum_is_never_sought()) ++ "\n")
    IO.print("relayed-momentum-is-sought-at-once " ++ Bool.show(w_relayed_momentum_is_sought_at_once()) ++ "\n")
    IO.print("left-out-momentum-is-sought-across-a-gap " ++ Bool.show(w_left_out_momentum_is_sought_across_a_gap()) ++ "\n")
    IO.print("new-relay-counts-as-left-out " ++ Bool.show(w_new_relay_counts_as_left_out()) ++ "\n")
    IO.print("any-failure-leaves-out-the-last-relay " ++ Bool.show(w_any_failure_leaves_out_the_last_relay()) ++ "\n")
