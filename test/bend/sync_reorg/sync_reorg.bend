import Base

# Formal Bend 2.0.40 model of Zenon Phase 6 multi-core sync pipeline,
# Stage-2 parallel pre-verification, Stage-4b off-thread ChangesHash verification
# (C3 strict ordering, >= i rewind/index unwind, split poisoning disposition),
# UncommittedBodyError anti-poisoning, a penalty for every fault of the sender,
# strict > 30-block reorg cap, side-chain restore vs longer-prefix retention,
# non-blocking ImportDeferred, and the peer request budget (8x DB miss, 4 s pacing, bounded debt).
#
# Reference:
#   - go-zenon/protocol/{chain_bridge,sidechain_rejection,quarantine}.go
#   - go-zenon-v1/internal/vm/supervisor/momentum_vm.go:238-242
#   - go-zenon-v1/internal/protocol/reorg.go:303-404 (S3)
#   - go-zenon-v1/internal/protocol/budget.go (S5)
#   - docs/ARCHITECTURE_UPGRADE_PLAN.md §6.1 & §8.2 (Suite #10: sync_reorg)

# =============================================================================
# S1: Stage-2 Parallel Pre-Verification vs Serial Sentinel Error Precedence
# =============================================================================

type MomStaticRes is Data:
  MomStaticOk{}
  ErrMHashInvalid{}
  ErrMSigMissing{}
  ErrMPkMissing{}
  ErrMSigInvalid{}

type MomPreverify is Data:
  MomPreverify{
    hash_checked: Bool,
    hash_valid: Bool,
    sig_checked: Bool,
    sig_valid: Bool
  }

def MomentumStatic.serial(
  +hash_ok: Bool,
  +sig_empty: Bool,
  +pk_empty: Bool,
  +sig_valid: Bool
) -> MomStaticRes:
  match hash_ok:
    case False{}:
      ErrMHashInvalid{}
    case True{}:
      match sig_empty:
        case True{}:
          ErrMSigMissing{}
        case False{}:
          match pk_empty:
            case True{}:
              ErrMPkMissing{}
            case False{}:
              match sig_valid:
                case False{}:
                  ErrMSigInvalid{}
                case True{}:
                  MomStaticOk{}

# Stage 2 computes stateless hash & Ed25519 signature bits without rejecting early.
# PR #350: wrong-length pubkey/sig yields sig_valid = False{} (never panic).
def Preverify.compute_mom(+hash_ok: Bool, +sig_valid: Bool) -> MomPreverify:
  MomPreverify{True{}, hash_ok, True{}, sig_valid}

def MomentumStatic.consult_bit(+checked: Bool, +bit_val: Bool, +fallback: Bool) -> Bool:
  match checked:
    case True{}:
      bit_val
    case False{}:
      fallback

def MomentumStatic.parallel.sig(+sig_ok: Bool) -> MomStaticRes:
  match sig_ok:
    case False{}:
      ErrMSigInvalid{}
    case True{}:
      MomStaticOk{}

def MomentumStatic.parallel.after_hash(
  +h_ok: Bool,
  +sig_empty: Bool,
  +pk_empty: Bool,
  +sig_checked: Bool,
  +sig_bit: Bool,
  +sig_valid: Bool
) -> MomStaticRes:
  match h_ok:
    case False{}:
      ErrMHashInvalid{}
    case True{}:
      match sig_empty:
        case True{}:
          ErrMSigMissing{}
        case False{}:
          match pk_empty:
            case True{}:
              ErrMPkMissing{}
            case False{}:
              MomentumStatic.parallel.sig(MomentumStatic.consult_bit(sig_checked, sig_bit, sig_valid))

# Consults preverify bits ONLY at the exact Go sentinel check sites:
# hash -> sig_empty -> pk_empty -> sig_valid.
def MomentumStatic.parallel(
  +pre: MomPreverify,
  +hash_ok: Bool,
  +sig_empty: Bool,
  +pk_empty: Bool,
  +sig_valid: Bool
) -> MomStaticRes:
  match pre:
    case MomPreverify{hc, hv, sc, sv}:
      MomentumStatic.parallel.after_hash(
        MomentumStatic.consult_bit(hc, hv, hash_ok),
        sig_empty, pk_empty, sc, sv, sig_valid
      )

type AbVerifyRes is Data:
  AbOk{}
  ErrAbHashMissing{}
  ErrAbHashInvalid{}
  ErrAbSigMissing{}
  ErrAbPkMissing{}
  ErrAbSigInvalid{}
  ErrAbPowInvalid{}
  ErrAbTrailingBytes{}

type AbPreverify is Data:
  AbPreverify{
    hash_checked: Bool,
    hash_valid: Bool,
    sig_checked: Bool,
    sig_valid: Bool,
    pow_checked: Bool,
    pow_valid: Bool,
    abi_trailing_checked: Bool,
    abi_no_trailing: Bool,
    abi_canon_checked: Bool,
    abi_canon_eq: Bool
  }

def AccountVerify.abi_check(+abi_trailing: Bool, +abi_noncanon: Bool, +dp_active: Bool) -> AbVerifyRes:
  match abi_trailing:
    case True{}:
      match dp_active:
        case True{}:
          ErrAbTrailingBytes{}
        case False{}:
          ErrAbHashInvalid{}
    case False{}:
      match abi_noncanon:
        case True{}:
          ErrAbHashInvalid{}
        case False{}:
          AbOk{}

def AccountVerify.serial(
  +hash_zero: Bool,
  +hash_ok: Bool,
  +sig_empty: Bool,
  +pk_empty: Bool,
  +sig_valid: Bool,
  +diff_ge_2_63: Bool,
  +pow_ok: Bool,
  +abi_trailing: Bool,
  +abi_noncanon: Bool,
  +dp_active: Bool
) -> AbVerifyRes:
  match hash_zero:
    case True{}:
      ErrAbHashMissing{}
    case False{}:
      match hash_ok:
        case False{}:
          ErrAbHashInvalid{}
        case True{}:
          match sig_empty:
            case True{}:
              ErrAbSigMissing{}
            case False{}:
              match pk_empty:
                case True{}:
                  ErrAbPkMissing{}
                case False{}:
                  match sig_valid:
                    case False{}:
                      ErrAbSigInvalid{}
                    case True{}:
                      match diff_ge_2_63:
                        case True{}:
                          ErrAbPowInvalid{}
                        case False{}:
                          match pow_ok:
                            case False{}:
                              ErrAbPowInvalid{}
                            case True{}:
                              AccountVerify.abi_check(abi_trailing, abi_noncanon, dp_active)

# Stage 2 computes stateless AccountBlock PreverifiedFlags.
# Note: POW_UNSIGNED_CHECKED is only set when diff_ge_2_63 == False{}.
def Preverify.compute_ab(
  +hash_ok: Bool,
  +sig_valid: Bool,
  +diff_ge_2_63: Bool,
  +pow_ok: Bool,
  +abi_trailing: Bool,
  +abi_noncanon: Bool
) -> AbPreverify:
  AbPreverify{
    True{}, hash_ok,
    True{}, sig_valid,
    Bool.not(diff_ge_2_63), pow_ok,
    True{}, Bool.not(abi_trailing),
    True{}, Bool.not(abi_noncanon)
  }

def AccountVerify.parallel.abi(
  +no_trailing: Bool,
  +canon_eq: Bool,
  +dp_active: Bool
) -> AbVerifyRes:
  AccountVerify.abi_check(Bool.not(no_trailing), Bool.not(canon_eq), dp_active)

def AccountVerify.parallel.pow(
  +p_ok: Bool,
  +no_trailing: Bool,
  +canon_eq: Bool,
  +dp_active: Bool
) -> AbVerifyRes:
  match p_ok:
    case False{}:
      ErrAbPowInvalid{}
    case True{}:
      AccountVerify.parallel.abi(no_trailing, canon_eq, dp_active)

def AccountVerify.parallel.sig(
  +s_ok: Bool,
  +diff_ge_2_63: Bool,
  +pc: Bool,
  +pv: Bool,
  +pow_ok: Bool,
  +no_trailing: Bool,
  +canon_eq: Bool,
  +dp_active: Bool
) -> AbVerifyRes:
  match s_ok:
    case False{}:
      ErrAbSigInvalid{}
    case True{}:
      match diff_ge_2_63:
        case True{}:
          ErrAbPowInvalid{}
        case False{}:
          AccountVerify.parallel.pow(
            MomentumStatic.consult_bit(pc, pv, pow_ok),
            no_trailing, canon_eq, dp_active
          )

def AccountVerify.parallel.hash(
  +h_ok: Bool,
  +sig_empty: Bool,
  +pk_empty: Bool,
  +sc: Bool,
  +sv: Bool,
  +sig_valid: Bool,
  +diff_ge_2_63: Bool,
  +pc: Bool,
  +pv: Bool,
  +pow_ok: Bool,
  +no_trailing: Bool,
  +canon_eq: Bool,
  +dp_active: Bool
) -> AbVerifyRes:
  match h_ok:
    case False{}:
      ErrAbHashInvalid{}
    case True{}:
      match sig_empty:
        case True{}:
          ErrAbSigMissing{}
        case False{}:
          match pk_empty:
            case True{}:
              ErrAbPkMissing{}
            case False{}:
              AccountVerify.parallel.sig(
                MomentumStatic.consult_bit(sc, sv, sig_valid),
                diff_ge_2_63, pc, pv, pow_ok, no_trailing, canon_eq, dp_active
              )

def AccountVerify.parallel(
  +pre: AbPreverify,
  +hash_zero: Bool,
  +hash_ok: Bool,
  +sig_empty: Bool,
  +pk_empty: Bool,
  +sig_valid: Bool,
  +diff_ge_2_63: Bool,
  +pow_ok: Bool,
  +abi_trailing: Bool,
  +abi_noncanon: Bool,
  +dp_active: Bool
) -> AbVerifyRes:
  match pre hash_zero:
    case AbPreverify{_, _, _, _, _, _, _, _, _, _} True{}:
      ErrAbHashMissing{}
    case AbPreverify{hc, hv, sc, sv, pc, pv, tc, tv, cc, cv} False{}:
      AccountVerify.parallel.hash(
        MomentumStatic.consult_bit(hc, hv, hash_ok),
        sig_empty, pk_empty,
        sc, sv, sig_valid,
        diff_ge_2_63, pc, pv, pow_ok,
        MomentumStatic.consult_bit(tc, tv, Bool.not(abi_trailing)),
        MomentumStatic.consult_bit(cc, cv, Bool.not(abi_noncanon)),
        dp_active
      )

# =============================================================================
# S2: Stage-4b Off-Thread ChangesHash Ordering, Rewind & Split C3 Disposition
# =============================================================================

type PreChErr is Data:
  PreNone{}
  # A verdict on the header, which the hash commits to (isPureHashCommittedHeaderVerdict, reorg.go:336).
  PreHeaderInvalid{}
  # A wrong hash, signature or public key (VerifyMomentumStatic, momentum.go:134).
  PreStaticInvalid{}
  # An account-block of the momentum panics the VM.
  PreVmRunPanic{}
  # The node itself failed.
  PreInternal{}
  PreImportDeferred{until: Nat}

type PostChErr is Data:
  PostNone{}
  PostProducerInvalid{}

type BatchItem is Data:
  BatchItem{
    height: Nat,
    mom_hash: Nat,
    content_len: Nat,
    pre_err: PreChErr,
    ab_ch_ok: Bool,
    mom_ch_ok: Bool,
    post_err: PostChErr
  }

type Disposition is Data:
  DispOk{}
  # The peer is blamed and the hash remembered: the hash alone decides the verdict.
  DispPoisoning{}
  # The peer is blamed, the hash is not remembered: other bytes can come under the same hash
  # (shouldBlacklistMomentumHash, reorg.go:362).
  DispQuarantineOnly{}
  DispUncommittedBody{}
  DispNoPenalty{}
  DispDeferred{until: Nat}

def Disposition.poisons(+d: Disposition) -> Bool:
  match d:
    case DispPoisoning{}:
      True{}
    case _:
      False{}

def Disposition.quarantines(+d: Disposition) -> Bool:
  match d:
    case DispPoisoning{}:
      True{}
    case DispQuarantineOnly{}:
      True{}
    case DispUncommittedBody{}:
      True{}
    case _:
      False{}

# C3 split disposition for Momentum.ChangesHash mismatch:
#   - content_len == 0 -> DispPoisoning (MChangesHashInvalid)
#   - content_len > 0  -> DispUncommittedBody (NEVER poisons rejected_candidates;
#     defends against alternate-valid-signature poisoning per momentum_vm.go:238-242).
def Stage4b.classify_mom_ch(+content_len: Nat) -> Disposition:
  match content_len:
    case 0n:
      DispPoisoning{}
    case 1n+_:
      DispUncommittedBody{}

def Stage4b.check_ch(+content_len: Nat, +ab_ch_ok: Bool, +mom_ch_ok: Bool) -> Disposition:
  match ab_ch_ok:
    case False{}:
      DispUncommittedBody{}
    case True{}:
      match mom_ch_ok:
        case False{}:
          Stage4b.classify_mom_ch(content_len)
        case True{}:
          DispOk{}

type BatchOutcome is Data:
  BatchOutcome{
    committed: Nat,
    indexes_len: Nat,
    failed: Bool,
    failed_idx: Nat,
    disp: Disposition
  }

# Reference serial execution: checks each momentum in strict height order:
#   1. pre_err  -> stop at i
#   2. ab_ch_ok -> stop at i (DispUncommittedBody)
#   3. mom_ch_ok -> stop at i (Stage4b.classify_mom_ch(content_len))
#   4. post_err -> stop at i (DispQuarantineOnly: the hash does not commit to the producer)
#   5. commit i and continue to i + 1.
def Stage4.serial_item(+item: BatchItem) -> Disposition:
  match item:
    case BatchItem{_, _, content_len, pre_err, ab_ch_ok, mom_ch_ok, post_err}:
      match pre_err:
        case PreHeaderInvalid{}:
          DispPoisoning{}
        case PreStaticInvalid{}:
          DispQuarantineOnly{}
        case PreVmRunPanic{}:
          DispUncommittedBody{}
        case PreInternal{}:
          DispNoPenalty{}
        case PreImportDeferred{u}:
          DispDeferred{u}
        case PreNone{}:
          match ab_ch_ok:
            case False{}:
              DispUncommittedBody{}
            case True{}:
              match mom_ch_ok:
                case False{}:
                  Stage4b.classify_mom_ch(content_len)
                case True{}:
                  match post_err:
                    case PostProducerInvalid{}:
                      DispQuarantineOnly{}
                    case PostNone{}:
                      DispOk{}

def Stage4.serial_go.step(+d: Disposition, +idx: Nat, +rest_out: BatchOutcome) -> BatchOutcome:
  match d:
    case DispOk{}:
      rest_out
    case other:
      BatchOutcome{idx, idx, True{}, idx, other}

def Stage4.serial_go(+xs: +List<BatchItem>, +idx: Nat) -> BatchOutcome:
  match xs:
    case Nil{}:
      BatchOutcome{idx, idx, False{}, 0n, DispOk{}}
    case Con{h, t}:
      Stage4.serial_go.step(Stage4.serial_item(h), idx, Stage4.serial_go(t, 1n+idx))

def Stage4.serial_batch(+xs: +List<BatchItem>) -> BatchOutcome:
  Stage4.serial_go(xs, 0n)

# Speculative Stage 4 + async Stage 4b representation:
# Stage 4 stages items synchronously (advancing speculative B_staging & in-RAM indexes)
# until the first pre_err or post_err, recording each staged item's off-thread ChangesHash job.
type ChJob is Data:
  ChJob{idx: Nat, content_len: Nat, ab_ch_ok: Bool, mom_ch_ok: Bool}

type StagedRun is Data:
  StagedRun{
    spec_indexes: Nat,
    jobs: +List<ChJob>,
    sync_failed: Bool,
    sync_idx: Nat,
    sync_is_post: Bool,
    sync_disp: Disposition
  }

def Stage4b.prepend_job(+job: ChJob, +run: StagedRun) -> StagedRun:
  match run:
    case StagedRun{spec_i, jobs_t, sf, si, sp, sd}:
      StagedRun{spec_i, Con{job, jobs_t}, sf, si, sp, sd}

def Stage4b.stage_post(
  +post_err: PostChErr,
  +idx: Nat,
  +clen: Nat,
  +ab_ok: Bool,
  +mom_ok: Bool,
  +rest_run: StagedRun
) -> StagedRun:
  match post_err:
    case PostProducerInvalid{}:
      # Post-changesHash failure: job for idx MUST still be checked before reporting!
      StagedRun{
        1n+idx,
        Con{ChJob{idx, clen, ab_ok, mom_ok}, Nil{}},
        True{}, idx, True{}, DispQuarantineOnly{}
      }
    case PostNone{}:
      Stage4b.prepend_job(
        ChJob{idx, clen, ab_ok, mom_ok},
        rest_run
      )

def Stage4b.stage_sync_go(+xs: +List<BatchItem>, +idx: Nat) -> StagedRun:
  match xs:
    case Nil{}:
      StagedRun{idx, Nil{}, False{}, 0n, False{}, DispOk{}}
    case Con{BatchItem{_, _, clen, pre_err, ab_ok, mom_ok, post_err}, t}:
      match pre_err:
        case PreHeaderInvalid{}:
          StagedRun{idx, Nil{}, True{}, idx, False{}, DispPoisoning{}}
        case PreStaticInvalid{}:
          StagedRun{idx, Nil{}, True{}, idx, False{}, DispQuarantineOnly{}}
        case PreVmRunPanic{}:
          StagedRun{idx, Nil{}, True{}, idx, False{}, DispUncommittedBody{}}
        case PreInternal{}:
          StagedRun{idx, Nil{}, True{}, idx, False{}, DispNoPenalty{}}
        case PreImportDeferred{u}:
          StagedRun{idx, Nil{}, True{}, idx, False{}, DispDeferred{u}}
        case PreNone{}:
          Stage4b.stage_post(post_err, idx, clen, ab_ok, mom_ok, Stage4b.stage_sync_go(t, 1n+idx))

# Stage-4b ordered barrier: scans off-thread jobs strictly in ascending order 0..=j.
# On FIRST ChangesHash mismatch at job.idx:
#   - discards B_staging[>= job.idx]
#   - unwinds in-RAM indexes back to job.idx (NOT spec_indexes!)
#   - reports job.idx's C3 disposition (beating both higher-height errors AND same-height post_err).
def Stage4b.drain_jobs.step(
  +d: Disposition,
  +job_idx: Nat,
  +rest_out: BatchOutcome
) -> BatchOutcome:
  match d:
    case DispOk{}:
      rest_out
    case err_disp:
      # Unwind B_staging and all in-RAM materialized indexes strictly to job_idx.
      BatchOutcome{job_idx, job_idx, True{}, job_idx, err_disp}

def Stage4b.drain_jobs(
  +jobs: +List<ChJob>,
  +spec_indexes: Nat,
  +sync_failed: Bool,
  +sync_idx: Nat,
  +sync_disp: Disposition
) -> BatchOutcome:
  match jobs:
    case Nil{}:
      match sync_failed:
        case False{}:
          BatchOutcome{spec_indexes, spec_indexes, False{}, 0n, DispOk{}}
        case True{}:
          # All lower-height (< sync_idx) and same-height (if post-CH) jobs passed;
          # unwind speculative index entry at sync_idx (if post-CH) back to sync_idx.
          BatchOutcome{sync_idx, sync_idx, True{}, sync_idx, sync_disp}
    case Con{ChJob{jidx, clen, ab_ok, mom_ok}, t}:
      Stage4b.drain_jobs.step(
        Stage4b.check_ch(clen, ab_ok, mom_ok),
        jidx,
        Stage4b.drain_jobs(t, spec_indexes, sync_failed, sync_idx, sync_disp)
      )

def Stage4b.resolve(+run: StagedRun) -> BatchOutcome:
  match run:
    case StagedRun{spec_i, jobs, sf, si, _, sd}:
      Stage4b.drain_jobs(jobs, spec_i, sf, si, sd)

def Stage4b.pipeline_batch(+xs: +List<BatchItem>) -> BatchOutcome:
  Stage4b.resolve(Stage4b.stage_sync_go(xs, 0n))

# =============================================================================
# S3: Failure Classification, RejectedCandidates Anti-Poisoning & Quarantine
# =============================================================================

type FailureKind is Data:
  FailCommittedConsensus{}
  FailUncommittedBody{}
  # An account-block of the momentum panics the VM.
  FailVmRunPanic{}
  FailInternalOrStore{}
  # The momentum timestamp is ahead of the local clock, and the momentum is forged besides.
  FailClockDependent{}
  # Only the momentum timestamp is ahead of the local clock.
  FailMomentumEarly{}
  # An account-block names a block or momentum the momentum does not follow on.
  FailContextVerdict{}
  # The parent of the momentum is unknown. hash_ok: its bytes are what its hash names.
  FailMissingParent{hash_ok: Bool}
  # Neighbours of the batch do not chain.
  FailBatchNonContiguous{}
  # The batch does not attach where the local chain could take it.
  FailBatchMisplaced{}
  # The batch is not longer than the local chain.
  FailBatchInconclusive{}
  FailImportDeferred{until: Nat}

# Go shouldBlacklistMomentumHash: only what the hash itself commits to is remembered.
def Failure.poisons(+f: FailureKind) -> Bool:
  match f:
    case FailCommittedConsensus{}:
      True{}
    case FailMissingParent{hash_ok}:
      hash_ok
    case _:
      False{}

# Go isValidationRejection: every fault of the sender, and nothing that may be the node's own.
def Failure.quarantines(+f: FailureKind) -> Bool:
  match f:
    case FailInternalOrStore{}:
      False{}
    case FailBatchMisplaced{}:
      False{}
    case FailBatchInconclusive{}:
      False{}
    case FailImportDeferred{_}:
      False{}
    case FailMomentumEarly{}:
      False{}
    case _:
      True{}

type TtlEntry is Data:
  TtlEntry{key: Nat, until: Nat}

# Go !now.Before(until) -> expired when now >= until, active iff now < until.
def TtlSet.has(+xs: +List<TtlEntry>, +key: Nat, +now: Nat) -> Bool:
  match xs:
    case Nil{}:
      False{}
    case Con{TtlEntry{k, u}, t}:
      Bool.or(
        Bool.and(Nat.is_eq(k, key), Nat.is_lt(now, u)),
        TtlSet.has(t, key, now)
      )

def TtlSet.add(+xs: +List<TtlEntry>, +key: Nat, +now: Nat, +ttl: Nat) -> +List<TtlEntry>:
  Con{TtlEntry{key, Nat.add(now, ttl)}, xs}

type GuardState is Data:
  GuardState{
    rejected: +List<TtlEntry>,
    quarantine: +List<TtlEntry>
  }

def Guard.apply_add(+flag: Bool, +xs: +List<TtlEntry>, +key: Nat, +now: Nat, +ttl: Nat) -> +List<TtlEntry>:
  match flag:
    case True{}:
      TtlSet.add(xs, key, now, ttl)
    case False{}:
      xs

def Guard.record(
  +st: GuardState,
  +f: FailureKind,
  +mom_hash: Nat,
  +peer: Nat,
  +now: Nat,
  +ttl: Nat
) -> GuardState:
  match st:
    case GuardState{rej, quar}:
      GuardState{
        Guard.apply_add(Failure.poisons(f), rej, mom_hash, now, ttl),
        Guard.apply_add(Failure.quarantines(f), quar, peer, now, ttl)
      }

# =============================================================================
# S4: Strict > 30-Block Reorg Cap, Restore vs Prefix Keep & ImportDeferred
# =============================================================================

type ReorgCheckOut is Data:
  ReorgAllowed{removed_len: Nat}
  ReorgMisplaced{}
  ReorgInconclusive{}

def Reorg.check_len(+too_deep: Bool, +longer: Bool, +depth: Nat) -> ReorgCheckOut:
  match too_deep:
    case True{}:
      ReorgMisplaced{}
    case False{}:
      match longer:
        case False{}:
          ReorgInconclusive{}
        case True{}:
          ReorgAllowed{depth}

# chain_bridge.go:474-496:
#   - target missing or hash mismatch -> BatchMisplaced
#   - frontier_h - target_h > 30      -> BatchMisplaced (strict > 30!)
#   - tail_h <= frontier_h            -> BatchInconclusive (strictly longer required!)
def Reorg.check(
  +target_exists: Bool,
  +target_hash_eq: Bool,
  +frontier_h: Nat,
  +target_h: Nat,
  +tail_h: Nat
) -> ReorgCheckOut:
  match target_exists target_hash_eq:
    case False{} _:
      ReorgMisplaced{}
    case True{} False{}:
      ReorgMisplaced{}
    case True{} True{}:
      Reorg.check_len(
        Nat.is_gt(Nat.sub(frontier_h, target_h), 30n),
        Nat.is_gt(tail_h, frontier_h),
        Nat.sub(frontier_h, target_h)
      )

type ReorgFailOut is Data:
  ReorgKeptPrefix{final_height: Nat}
  ReorgRestored{final_height: Nat}

def Reorg.after_failure.go(+keep: Bool, +target_h: Nat, +removed_len: Nat, +committed: Nat) -> ReorgFailOut:
  match keep:
    case True{}:
      ReorgKeptPrefix{Nat.add(target_h, committed)}
    case False{}:
      ReorgRestored{Nat.add(target_h, removed_len)}

# chain_bridge.go:565: keep applied prefix iff committed > len(removed), else restore original branch.
def Reorg.after_failure(+target_h: Nat, +removed_len: Nat, +committed: Nat) -> ReorgFailOut:
  Reorg.after_failure.go(Nat.is_gt(committed, removed_len), target_h, removed_len, committed)

type DeferOut is Data:
  DeferOut{
    new_frontier: Nat,
    blocked_stage4: Bool,
    poisons: Bool,
    quarantines: Bool,
    resume_peer: Nat,
    resume_at: Nat,
    from_height: Nat
  }

# Non-blocking ImportDeferred at index `prefix_len`:
# commits 0..prefix_len, never blocks Stage 4, never penalizes peer/hash,
# emits DeferSync resuming at base_h + prefix_len + 1 at `until`.
def Defer.handle(+base_h: Nat, +prefix_len: Nat, +peer: Nat, +until: Nat) -> DeferOut:
  DeferOut{Nat.add(base_h, prefix_len), False{}, False{}, False{}, peer, until, 1n+Nat.add(base_h, prefix_len)}

# =============================================================================
# S5: Inbound Per-Peer Token Bucket (8x DB-Miss Cost, 4 s Pacing, Bounded Debt)
# =============================================================================
# go-zenon-v1/internal/protocol/budget.go:
#   - refill                    budget.go:83
#   - charge                    budget.go:125
#   - waitNeeded                budget.go:146
#   - AdmitOrPace               budget.go:274
#   - SettlePostWork (misses)   budget.go:345
# Time is counted in ticks, `second` of them to a second. Go's nanoseconds are one instance.
# This is a budget that paces, as the node's does. With MaxPaceWait 0, Go only charges.

# Holds credit - debt tokens and part/second of another one (Go tokens and remNano).
type Bucket is Data:
  Bucket{credit: Nat, debt: Nat, part: Nat}

type Charge is Data:
  Charge{covered: Bool, after: Bucket}

type Admission is Data:
  # Served after a wait of `waited` ticks.
  Admitted{waited: Nat, after: Bucket}
  # Not served; the peer is disconnected and quarantined.
  Refused{after: Bucket}

# Go LookupMissPenalty: what an unknown hash costs in all.
def Budget.lookup_cost(+is_miss: Bool) -> Nat:
  match is_miss:
    case True{}:
      8n
    case False{}:
      1n

# Go DefaultMaxPaceWait.
def Budget.longest_wait(+second: Nat) -> Nat:
  Nat.mul(4n, second)

def Budget.min.go(+le: Bool, +a: Nat, +b: Nat) -> Nat:
  match le:
    case True{}:
      a
    case False{}:
      b

def Budget.min(+a: Nat, +b: Nat) -> Nat:
  Budget.min.go(Nat.is_le(a, b), a, b)

def Budget.refill(+tokens: Nat, +elapsed: Nat, +rate: Nat, +cap: Nat) -> Nat:
  Budget.min(Nat.add(tokens, Nat.mul(elapsed, rate)), cap)

# A full bucket keeps no part of a token.
def Budget.elapse.part(+full: Bool, +rest: Nat) -> Nat:
  match full:
    case True{}:
      0n
    case False{}:
      rest

def Budget.elapse.whole(+credit: Nat, +debt: Nat, +whole: Nat, +rest: Nat, +burst: Nat) -> Bucket:
  +cap = Nat.add(debt, burst)
  +filled = Budget.refill(credit, whole, 1n, cap)
  Bucket{filled, debt, Budget.elapse.part(Nat.is_ge(filled, cap), rest)}

# What `ticks` refill, up to the burst.
def Budget.elapse(+b: Bucket, +ticks: Nat, +rate: Nat, +burst: Nat, +second: Nat) -> Bucket:
  match b:
    case Bucket{credit, debt, part}:
      +parts = Nat.add(part, Nat.mul(ticks, rate))
      Budget.elapse.whole(credit, debt, Nat.div(parts, second), Nat.mod(parts, second), burst)

def Budget.charge.go(+covered: Bool, +credit: Nat, +debt: Nat, +part: Nat, +cost: Nat, +max_debt: Nat) -> Charge:
  match covered:
    case True{}:
      Charge{True{}, Bucket{credit, Nat.add(debt, cost), part}}
    case False{}:
      Charge{False{}, Bucket{0n, max_debt, part}}

# Deducts `cost`. The balance stops at -max_debt, and a cost beyond that is not covered.
def Budget.charge(+b: Bucket, +cost: Nat, +max_debt: Nat) -> Charge:
  match b:
    case Bucket{credit, debt, part}:
      Budget.charge.go(Nat.is_le(Nat.add(debt, cost), Nat.add(credit, max_debt)), credit, debt, part, cost, max_debt)

def Budget.wait_needed.missing(+rate: Nat, +missing: Nat, +second: Nat) -> Maybe<&2, Nat>:
  match rate:
    case 0n:
      None{}
    case 1n+below:
      Some{Nat.div(Nat.add(Nat.mul(missing, second), below), 1n+below)}

def Budget.wait_needed.go(+fits: Bool, +there: Bool, +rate: Nat, +missing: Nat, +second: Nat) -> Maybe<&2, Nat>:
  match fits:
    case False{}:
      None{}
    case True{}:
      match there:
        case True{}:
          Some{0n}
        case False{}:
          Budget.wait_needed.missing(rate, missing, second)

# How long the refill takes to cover `cost`, rounded up to a tick. None if it never does.
def Budget.wait_needed(+b: Bucket, +cost: Nat, +rate: Nat, +burst: Nat, +second: Nat) -> Maybe<&2, Nat>:
  match b:
    case Bucket{credit, debt, _}:
      +owed = Nat.add(debt, cost)
      Budget.wait_needed.go(Nat.is_le(cost, burst), Nat.is_le(owed, credit), rate, Nat.sub(owed, credit), second)

def Budget.admit.charged(+waited: Nat, +c: Charge) -> Admission:
  match c:
    case Charge{True{}, after}:
      Admitted{waited, after}
    case Charge{False{}, after}:
      Refused{after}

def Budget.admit.never(+c: Charge) -> Admission:
  match c:
    case Charge{_, after}:
      Refused{after}

def Budget.admit.short(
  +too_long: Bool,
  +wait: Nat,
  +b: Bucket,
  +cost: Nat,
  +rate: Nat,
  +burst: Nat,
  +max_debt: Nat,
  +second: Nat,
  +late: Nat
) -> Admission:
  match too_long:
    case True{}:
      # No wait at all: the request runs into debt.
      Budget.admit.charged(0n, Budget.charge(b, cost, max_debt))
    case False{}:
      Budget.admit.charged(wait, Budget.charge(Budget.elapse(b, Nat.add(wait, late), rate, burst, second), cost, max_debt))

def Budget.admit.go(
  +wait: Maybe<&2, Nat>,
  +b: Bucket,
  +cost: Nat,
  +rate: Nat,
  +burst: Nat,
  +max_debt: Nat,
  +second: Nat,
  +late: Nat
) -> Admission:
  match wait:
    case None{}:
      Budget.admit.never(Budget.charge(b, cost, max_debt))
    case Some{0n}:
      Budget.admit.charged(0n, Budget.charge(b, cost, max_debt))
    case Some{1n+w}:
      Budget.admit.short(Nat.is_gt(1n+w, Budget.longest_wait(second)), 1n+w, b, cost, rate, burst, max_debt, second, late)

# Admits a request before any work is done for it. `b` is refilled up to now, and a wait ends
# `late` ticks after its time. Nothing else is charged while the request waits.
def Budget.admit(
  +b: Bucket,
  +cost: Nat,
  +rate: Nat,
  +burst: Nat,
  +max_debt: Nat,
  +second: Nat,
  +late: Nat
) -> Admission:
  Budget.admit.go(Budget.wait_needed(b, cost, rate, burst, second), b, cost, rate, burst, max_debt, second, late)

# Go LookupMissExtraCost for each of `misses`, charged once the lookups are done.
def Budget.settle_misses(+b: Bucket, +misses: Nat, +max_debt: Nat) -> Charge:
  Budget.charge(b, Nat.mul(misses, Nat.sub(Budget.lookup_cost(True{}), Budget.lookup_cost(False{}))), max_debt)

def Budget.look_up_misses.settle(+c: Charge, +misses: Nat, +max_debt: Nat) -> Charge:
  match c:
    case Charge{True{}, after}:
      Budget.settle_misses(after, misses, max_debt)
    case Charge{False{}, after}:
      Charge{False{}, after}

# Both charges for `misses` unknown hashes: as a lookup before the work, as a miss after it.
def Budget.look_up_misses(+b: Bucket, +misses: Nat, +max_debt: Nat) -> Charge:
  Budget.look_up_misses.settle(Budget.charge(b, Nat.mul(misses, Budget.lookup_cost(False{})), max_debt), misses, max_debt)

# =============================================================================
# S6: Relayed Momentums & Momentums Ahead Of The Clock
# =============================================================================
# go-zenon-v1 spec/08-NETWORK-SYNC-PILLAR-RPC-CLI.md 2.2 (Relayed momentums) and internal/protocol:
#   - markEarly, applyBatchInternal   reorg.go
#   - SetRelayed                      peer.go
#   - syncTargetLocked, SyncInfo      downloader.go

# How a momentum came to the node.
type Arrival is Data:
  # A peer served it when it was asked for it.
  OnRequest{}
  # A peer passed it on. go-zenon does so before it checks more than the parent.
  PassedOn{}

# The peer answers for what it served, and nobody for what was passed on. What the hash decides is
# remembered either way.
def Guard.receive(
  +how: Arrival,
  +st: GuardState,
  +f: FailureKind,
  +mom_hash: Nat,
  +peer: Nat,
  +now: Nat,
  +ttl: Nat
) -> GuardState:
  match how st:
    case OnRequest{} GuardState{rej, quar}:
      Guard.record(GuardState{rej, quar}, f, mom_hash, peer, now, ttl)
    case PassedOn{} GuardState{rej, quar}:
      GuardState{Guard.apply_add(Failure.poisons(f), rej, mom_hash, now, ttl), quar}

# Who made a momentum whose timestamp is ahead of the local clock.
type Maker is Data:
  # The producer elected for its slot signed it, and nothing in it contradicts the signature.
  MadeByElected{}
  Forged{}
  # This node could not find out who is elected.
  Undecided{}

def Early.failure(+made: Maker) -> FailureKind:
  match made:
    case MadeByElected{}:
      FailMomentumEarly{}
    case Forged{}:
      FailClockDependent{}
    case Undecided{}:
      FailInternalOrStore{}

# What is known about the chain of a peer: the height it holds, the height of the highest momentum
# it passed on, and whether the node was left without that one.
type PeerHead is Data:
  PeerHead{held: Nat, relayed: Nat, unimported: Bool}

def PeerHead.max(+a: Nat, +b: Nat) -> Nat:
  match a b:
    case 0n _:
      b
    case 1n+x 0n:
      1n+x
    case 1n+x 1n+y:
      1n+PeerHead.max(x, y)

def PeerHead.pass_on.go(+higher: Bool, +held: Nat, +relayed: Nat, +unimported: Bool, +parent: Nat) -> PeerHead:
  match higher:
    case True{}:
      PeerHead{PeerHead.max(held, parent), 1n+parent, False{}}
    case False{}:
      PeerHead{PeerHead.max(held, parent), relayed, unimported}

# The peer passes on a momentum at height 1+parent, so it holds the parent.
def PeerHead.pass_on(+p: PeerHead, +parent: Nat) -> PeerHead:
  match p:
    case PeerHead{held, relayed, unimported}:
      PeerHead.pass_on.go(Nat.is_lt(relayed, 1n+parent), held, relayed, unimported, parent)

def PeerHead.leave_out.go(+same: Bool, +held: Nat, +relayed: Nat, +unimported: Bool) -> PeerHead:
  match same:
    case True{}:
      PeerHead{held, relayed, True{}}
    case False{}:
      PeerHead{held, relayed, unimported}

# A momentum of this height that the peer passed on was not imported.
def PeerHead.leave_out(+p: PeerHead, +height: Nat) -> PeerHead:
  match p:
    case PeerHead{held, relayed, unimported}:
      PeerHead.leave_out.go(Nat.is_eq(relayed, height), held, relayed, unimported)

# The node is behind the peer. A pillar does not produce then.
def PeerHead.lags(+p: PeerHead, +local: Nat) -> Bool:
  match p:
    case PeerHead{held, _, _}:
      Nat.is_lt(local, held)

def PeerHead.goal.go(+behind: Bool, +next: Bool, +held: Nat, +relayed: Nat) -> Nat:
  match behind next:
    case False{} True{}:
      relayed
    case _ _:
      held

# The height a sync session with the peer aims for from the local height.
def PeerHead.goal(+p: PeerHead, +local: Nat) -> Nat:
  match p:
    case PeerHead{held, relayed, unimported}:
      PeerHead.goal.go(Nat.is_lt(local, held), Bool.and(unimported, Nat.is_eq(relayed, 1n+held)), held, relayed)
