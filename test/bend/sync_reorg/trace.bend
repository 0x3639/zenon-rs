import Base
import ./sync_reorg.bend as M

# Deterministic trace printer for the sync_reorg formal model, consumed by
# layer-local Rust differential parity tests in
# crates/zenon-protocol/tests/bend_sync_reorg.rs.
# Self-contained (depends only on Base and ./sync_reorg.bend).
#
# Trace.one(q) format per Query variant:
#   QMomPreverify{hash_ok, sig_empty, pk_empty, sig_valid}
#     -> "mpre ser <res> par <res>"
#   QAbPreverify{hash_zero, hash_ok, sig_empty, pk_empty, sig_valid, diff_ge_2_63, pow_ok, abi_trailing, abi_noncanon, dp_active}
#     -> "abpre ser <res> par <res>"
#   QStage4b{batch}
#     -> "s4b ser <out> par <out>", each <c>:<idx>:<f>:<fi>:<disp> pois <bool> quar <bool>
#   QGuard{fail, mom_hash, peer, now, ttl, probe_t}
#     -> "guard pois <bool> quar <bool> rej_now <bool> quar_now <bool> rej_probe <bool> quar_probe <bool>"
#   QReorg{target_exists, target_hash_eq, frontier_h, target_h, tail_h, committed}
#     -> "reorg chk <misplaced|inconclusive|ok:<d>> fail <kept:<h>|restored:<h>>"
#   QDefer{base_h, prefix_len, peer, until}
#     -> "defer nf <nf> blk <bool> pois <bool> quar <bool> peer <p> at <u> from <fh>"
#   QBudget{rate, burst, max_debt, second, steps}, from a full bucket
#     -> "budget" and for each step the signed balance after it:
#        BudgetAdmit{idle, cost, late} -> " served:<waited>:<balance>" | " refused:<balance>"
#        BudgetMisses{idle, misses}    -> " settled:<balance>" | " exceeded:<balance>"
#   QReceive{how, fail, mom_hash, peer, now, ttl}
#     -> "recv rej <bool> quar <bool>"
#   QHead{held, locals, steps}, from a peer that holds `held` and passed on nothing
#     -> "head" and for each step a space and a letter for each local height:
#        "b" behind the peer, "s" not behind but a session has a goal, "-" neither

# `idle` ticks after the step before.
type BudgetStep is Data:
  # A request that asks for `cost`. Its wait, if any, ends `late` ticks after its time.
  BudgetAdmit{idle: Nat, cost: Nat, late: Nat}
  # `misses` hashes of an admitted request turned out to be unknown.
  BudgetMisses{idle: Nat, misses: Nat}

type HeadStep is Data:
  # The peer passes on a momentum at height 1+parent.
  HeadRelay{parent: Nat}
  # A momentum of this height that the peer passed on was not imported.
  HeadLeftOut{height: Nat}

type Query is Data:
  QMomPreverify{hash_ok: Bool, sig_empty: Bool, pk_empty: Bool, sig_valid: Bool}
  QAbPreverify{
    hash_zero: Bool,
    hash_ok: Bool,
    sig_empty: Bool,
    pk_empty: Bool,
    sig_valid: Bool,
    diff_ge_2_63: Bool,
    pow_ok: Bool,
    abi_trailing: Bool,
    abi_noncanon: Bool,
    dp_active: Bool
  }
  QStage4b{batch: +List<M.BatchItem>}
  QGuard{fail: M.FailureKind, mom_hash: Nat, peer: Nat, now: Nat, ttl: Nat, probe_t: Nat}
  QReorg{
    target_exists: Bool,
    target_hash_eq: Bool,
    frontier_h: Nat,
    target_h: Nat,
    tail_h: Nat,
    committed: Nat
  }
  QDefer{base_h: Nat, prefix_len: Nat, peer: Nat, until: Nat}
  QBudget{rate: Nat, burst: Nat, max_debt: Nat, second: Nat, steps: +List<BudgetStep>}
  QReceive{how: M.Arrival, fail: M.FailureKind, mom_hash: Nat, peer: Nat, now: Nat, ttl: Nat}
  QHead{held: Nat, locals: +List<Nat>, steps: +List<HeadStep>}

def Trace.mom_res(+r: M.MomStaticRes) -> String:
  match r:
    case M.MomStaticOk{}:
      "ok"
    case M.ErrMHashInvalid{}:
      "err_hash"
    case M.ErrMSigMissing{}:
      "err_sig_missing"
    case M.ErrMPkMissing{}:
      "err_pk_missing"
    case M.ErrMSigInvalid{}:
      "err_sig_invalid"

def Trace.ab_res(+r: M.AbVerifyRes) -> String:
  match r:
    case M.AbOk{}:
      "ok"
    case M.ErrAbHashMissing{}:
      "err_hash_missing"
    case M.ErrAbHashInvalid{}:
      "err_hash_invalid"
    case M.ErrAbSigMissing{}:
      "err_sig_missing"
    case M.ErrAbPkMissing{}:
      "err_pk_missing"
    case M.ErrAbSigInvalid{}:
      "err_sig_invalid"
    case M.ErrAbPowInvalid{}:
      "err_pow_invalid"
    case M.ErrAbTrailingBytes{}:
      "err_trailing"

def Trace.disp(+d: M.Disposition) -> String:
  match d:
    case M.DispOk{}:
      "ok"
    case M.DispPoisoning{}:
      "poison"
    case M.DispQuarantineOnly{}:
      "quarantine"
    case M.DispUncommittedBody{}:
      "uncommitted"
    case M.DispNoPenalty{}:
      "nopenalty"
    case M.DispDeferred{u}:
      "defer:" ++ Nat.show(u)

def Trace.outcome(+o: M.BatchOutcome) -> String:
  match o:
    case M.BatchOutcome{c, idx_len, f, fi, d}:
      Nat.show(c) ++ ":" ++ Nat.show(idx_len) ++ ":" ++ Bool.show(f) ++ ":" ++ Nat.show(fi) ++ ":" ++ Trace.disp(d)
        ++ " pois " ++ Bool.show(M.Disposition.poisons(d))
        ++ " quar " ++ Bool.show(M.Disposition.quarantines(d))

def Trace.guard_go(
  +f: M.FailureKind,
  +st: M.GuardState,
  +mom_hash: Nat,
  +peer: Nat,
  +now: Nat,
  +probe_t: Nat
) -> String:
  match st:
    case M.GuardState{rej, quar}:
      "guard pois " ++ Bool.show(M.Failure.poisons(f))
        ++ " quar " ++ Bool.show(M.Failure.quarantines(f))
        ++ " rej_now " ++ Bool.show(M.TtlSet.has(rej, mom_hash, now))
        ++ " quar_now " ++ Bool.show(M.TtlSet.has(quar, peer, now))
        ++ " rej_probe " ++ Bool.show(M.TtlSet.has(rej, mom_hash, probe_t))
        ++ " quar_probe " ++ Bool.show(M.TtlSet.has(quar, peer, probe_t))

def Trace.reorg_chk(+o: M.ReorgCheckOut) -> String:
  match o:
    case M.ReorgMisplaced{}:
      "misplaced"
    case M.ReorgInconclusive{}:
      "inconclusive"
    case M.ReorgAllowed{d}:
      "ok:" ++ Nat.show(d)

def Trace.reorg_fail(+o: M.ReorgFailOut) -> String:
  match o:
    case M.ReorgKeptPrefix{h}:
      "kept:" ++ Nat.show(h)
    case M.ReorgRestored{h}:
      "restored:" ++ Nat.show(h)

def Trace.defer(+o: M.DeferOut) -> String:
  match o:
    case M.DeferOut{nf, blk, pois, quar, rp, ra, fh}:
      "defer nf " ++ Nat.show(nf)
        ++ " blk " ++ Bool.show(blk)
        ++ " pois " ++ Bool.show(pois)
        ++ " quar " ++ Bool.show(quar)
        ++ " peer " ++ Nat.show(rp)
        ++ " at " ++ Nat.show(ra)
        ++ " from " ++ Nat.show(fh)

def Trace.signed(+below_zero: Bool, +credit: Nat, +debt: Nat) -> String:
  match below_zero:
    case True{}:
      "-" ++ Nat.show(Nat.sub(debt, credit))
    case False{}:
      Nat.show(Nat.sub(credit, debt))

def Trace.balance(+b: M.Bucket) -> String:
  match b:
    case M.Bucket{credit, debt, _}:
      Trace.signed(Nat.is_lt(credit, debt), credit, debt)

type BudgetStepOut is Data:
  BudgetStepOut{line: String, after: M.Bucket}

def Trace.admission(+o: M.Admission) -> BudgetStepOut:
  match o:
    case M.Admitted{waited, after}:
      BudgetStepOut{" served:" ++ Nat.show(waited) ++ ":" ++ Trace.balance(after), after}
    case M.Refused{after}:
      BudgetStepOut{" refused:" ++ Trace.balance(after), after}

def Trace.settled(+c: M.Charge) -> BudgetStepOut:
  match c:
    case M.Charge{True{}, after}:
      BudgetStepOut{" settled:" ++ Trace.balance(after), after}
    case M.Charge{False{}, after}:
      BudgetStepOut{" exceeded:" ++ Trace.balance(after), after}

def Trace.budget_step(+s: BudgetStep, +b: M.Bucket, +rate: Nat, +burst: Nat, +max_debt: Nat, +second: Nat) -> BudgetStepOut:
  match s:
    case BudgetAdmit{idle, cost, late}:
      Trace.admission(M.Budget.admit(M.Budget.elapse(b, idle, rate, burst, second), cost, rate, burst, max_debt, second, late))
    case BudgetMisses{idle, misses}:
      Trace.settled(M.Budget.settle_misses(M.Budget.elapse(b, idle, rate, burst, second), misses, max_debt))

def Trace.budget_line(+o: BudgetStepOut) -> String:
  match o:
    case BudgetStepOut{line, _}:
      line

def Trace.budget_after(+o: BudgetStepOut) -> M.Bucket:
  match o:
    case BudgetStepOut{_, after}:
      after

def Trace.budget_steps(+steps: +List<BudgetStep>, +b: M.Bucket, +rate: Nat, +burst: Nat, +max_debt: Nat, +second: Nat) -> String:
  match steps:
    case Nil{}:
      ""
    case Con{s, rest}:
      +out = Trace.budget_step(s, b, rate, burst, max_debt, second)
      Trace.budget_line(out) ++ Trace.budget_steps(rest, Trace.budget_after(out), rate, burst, max_debt, second)

def Trace.received(+st: M.GuardState, +mom_hash: Nat, +peer: Nat, +now: Nat) -> String:
  match st:
    case M.GuardState{rej, quar}:
      "recv rej " ++ Bool.show(M.TtlSet.has(rej, mom_hash, now))
        ++ " quar " ++ Bool.show(M.TtlSet.has(quar, peer, now))

def Trace.head_step(+s: HeadStep, +p: M.PeerHead) -> M.PeerHead:
  match s:
    case HeadRelay{parent}:
      M.PeerHead.pass_on(p, parent)
    case HeadLeftOut{height}:
      M.PeerHead.leave_out(p, height)

def Trace.standing(+behind: Bool, +has_goal: Bool) -> String:
  match behind has_goal:
    case True{} _:
      "b"
    case False{} True{}:
      "s"
    case False{} False{}:
      "-"

def Trace.standings(+locals: +List<Nat>, +p: M.PeerHead) -> String:
  match locals:
    case Nil{}:
      ""
    case Con{local, rest}:
      Trace.standing(M.PeerHead.lags(p, local), Nat.is_lt(local, M.PeerHead.goal(p, local))) ++ Trace.standings(rest, p)

def Trace.head_steps(+steps: +List<HeadStep>, +p: M.PeerHead, +locals: +List<Nat>) -> String:
  match steps:
    case Nil{}:
      ""
    case Con{s, rest}:
      +after = Trace.head_step(s, p)
      " " ++ Trace.standings(locals, after) ++ Trace.head_steps(rest, after, locals)

def Trace.one(+q: Query) -> String:
  match q:
    case QMomPreverify{h_ok, s_emp, p_emp, s_val}:
      pre = M.Preverify.compute_mom(h_ok, s_val)
      "mpre ser " ++ Trace.mom_res(M.MomentumStatic.serial(h_ok, s_emp, p_emp, s_val))
        ++ " par " ++ Trace.mom_res(M.MomentumStatic.parallel(pre, h_ok, s_emp, p_emp, s_val))
    case QAbPreverify{hz, h_ok, s_emp, p_emp, s_val, dge, p_ok, tr, nc, dp}:
      pre = M.Preverify.compute_ab(h_ok, s_val, dge, p_ok, tr, nc)
      "abpre ser " ++ Trace.ab_res(M.AccountVerify.serial(hz, h_ok, s_emp, p_emp, s_val, dge, p_ok, tr, nc, dp))
        ++ " par " ++ Trace.ab_res(M.AccountVerify.parallel(pre, hz, h_ok, s_emp, p_emp, s_val, dge, p_ok, tr, nc, dp))
    case QStage4b{batch}:
      "s4b ser " ++ Trace.outcome(M.Stage4.serial_batch(batch))
        ++ " par " ++ Trace.outcome(M.Stage4b.pipeline_batch(batch))
    case QGuard{fail, mh, peer, now, ttl, probe_t}:
      Trace.guard_go(fail, M.Guard.record(M.GuardState{Nil{}, Nil{}}, fail, mh, peer, now, ttl), mh, peer, now, probe_t)
    case QReorg{te, th, fh, target_h, tail_h, committed}:
      depth = Nat.sub(fh, target_h)
      "reorg chk " ++ Trace.reorg_chk(M.Reorg.check(te, th, fh, target_h, tail_h))
        ++ " fail " ++ Trace.reorg_fail(M.Reorg.after_failure(target_h, depth, committed))
    case QDefer{base_h, prefix_len, peer, until}:
      Trace.defer(M.Defer.handle(base_h, prefix_len, peer, until))
    case QBudget{rate, burst, max_debt, second, steps}:
      "budget" ++ Trace.budget_steps(steps, M.Bucket{burst, 0n, 0n}, rate, burst, max_debt, second)
    case QReceive{how, fail, mh, peer, now, ttl}:
      Trace.received(M.Guard.receive(how, M.GuardState{Nil{}, Nil{}}, fail, mh, peer, now, ttl), mh, peer, now)
    case QHead{held, locals, steps}:
      "head" ++ Trace.head_steps(steps, M.PeerHead{held, 0n, False{}}, locals)

def Trace.run.go(+xs: +List<Query>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{h, t}:
      " | " ++ Trace.one(h) ++ Trace.run.go(t)

def Trace.run(+xs: +List<Query>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{h, t}:
      Trace.one(h) ++ Trace.run.go(t)
