import Base
import ./bridge_swap.bend as M

# Deterministic trace printer for the bridge_swap formal model, consumed by
# layer-local Rust differential parity tests in
# crates/zenon-vm/tests/bend_bridge_swap.rs.
# Self-contained (depends only on Base and ./bridge_swap.bend).
#
# Trace.one(q) format per Query variant:
#   QNominate{addrs, dp_active}
#     -> "nom <True|False>"
#   QPropose{state, sender, proposed, dp_active}
#     -> "prop " ++ ("err_not_emerg" | "err_param" | "err_not_guard"
#                    | "rec:<admin>:<votes_zero>" | "elect:<admin>:<votes_zero>")
#   QThreshold{votes, n, dp_active}
#     -> "thr <threshold> <True|False>"
#   QTc{tc, now, delay, params_hash}
#     -> "tc " ++ ("started:<start>:<hash>" | "ready" | "not_due")
#   QSec{sec, now, sender, sig_ok}
#     -> "sec halted <True|False> can <True|False>"
#        ++ " halt <err_already|err_sig|ok:<nonce>>"
#        ++ " unhalt <err_admin|err_not_halted|ok:<uat>>"
#        ++ " emerg <err_admin|err_no_sec|ok:<admin>:<tss>:<halted>>"
#   QTss{sec, tc, sender, len_ok, on_curve, lead_zeros, old_sig, new_sig, now, sd, ph, sig_len, dp_active}
#     -> "tss send <True|False> dlen <dlen> siglen <True|False> rot "
#        ++ ("err_curve" | "err_not_allowed" | "err_sig" | "tc_started" | "tc_not_due"
#            | "ok:<akg>:<tss>:<nonce>:<dlen>")
#   QWrap{amount, fee_pct, owned}
#     -> "wrap " ++ ("err" | "ok:<fee>:<burned>:<locked>")
#   QUnwrapRedeem{store, tx, log, amt, reg_h, do_revoke, bridge_bal, cur_delay, owned, now}
#     -> "ur reg <dup|ok> r1 <out> r2 <out>"
#   QSwap{entries, key_id, sender, sig_addr, sig_valid, send_amt, epoch}
#     -> "swap pct <pct> r1 <out> r2 <out>"
#
# Trace.run(qs) joins each Trace.one(q) with " | " (empty string on Nil{}).

type Query is Data:
  QNominate{addrs: +List<Nat>, dp_active: Bool}
  QPropose{state: M.GuardianState, sender: Nat, proposed: Nat, dp_active: Bool}
  QThreshold{votes: Nat, n: Nat, dp_active: Bool}
  QTc{tc: M.TimeChallenge, now: Nat, delay: Nat, params_hash: Nat}
  QSec{sec: M.BridgeSec, now: Nat, sender: Nat, sig_ok: Bool}
  QTss{
    sec: M.BridgeSec,
    tc: M.TimeChallenge,
    sender: Nat,
    len_ok: Bool,
    on_curve: Bool,
    lead_zeros: Nat,
    old_sig: Bool,
    new_sig: Bool,
    now: Nat,
    sd: Nat,
    ph: Nat,
    sig_len: Nat,
    dp_active: Bool
  }
  QWrap{amount: Nat, fee_pct: Nat, owned: Bool}
  QUnwrapRedeem{
    store: +List<M.UnwrapEntry>,
    tx: Nat,
    log: Nat,
    amt: Nat,
    reg_h: Nat,
    do_revoke: Bool,
    bridge_bal: Nat,
    cur_delay: Nat,
    owned: Bool,
    now: Nat
  }
  QSwap{
    entries: +List<M.SwapEntry>,
    key_id: Nat,
    sender: Nat,
    sig_addr: Nat,
    sig_valid: Bool,
    send_amt: Nat,
    epoch: Nat
  }

def Trace.propose(+o: M.ProposeOut) -> String:
  match o:
    case M.ErrNotEmergency{}:
      "err_not_emerg"
    case M.ErrForbiddenParam{}:
      "err_param"
    case M.ErrNotGuardian{}:
      "err_not_guard"
    case M.ProposeRecorded{M.GuardianState{a, slots}}:
      "rec:" ++ Nat.show(a) ++ ":" ++ Bool.show(M.Slots.all_votes_zero(slots))
    case M.ProposeElected{M.GuardianState{a, slots}}:
      "elect:" ++ Nat.show(a) ++ ":" ++ Bool.show(M.Slots.all_votes_zero(slots))

def Trace.tc(+o: M.TcOut) -> String:
  match o:
    case M.TcStarted{M.TimeChallenge{_, st, h}}:
      "started:" ++ Nat.show(st) ++ ":" ++ Nat.show(h)
    case M.TcReady{_}:
      "ready"
    case M.TcNotDue{}:
      "not_due"

def Trace.halt(+o: M.HaltOut) -> String:
  match o:
    case M.HaltErrAlready{}:
      "err_already"
    case M.HaltErrSig{}:
      "err_sig"
    case M.HaltOk{M.BridgeSec{_, _, _, _, _, _, _, nonce, _}}:
      "ok:" ++ Nat.show(nonce)

def Trace.unhalt(+o: M.UnhaltOut) -> String:
  match o:
    case M.UnhaltErrNotAdmin{}:
      "err_admin"
    case M.UnhaltErrNotHalted{}:
      "err_not_halted"
    case M.UnhaltOk{M.BridgeSec{_, _, _, uat, _, _, _, _, _}}:
      "ok:" ++ Nat.show(uat)

def Trace.emerg(+o: M.EmergOut) -> String:
  match o:
    case M.EmergErrNotAdmin{}:
      "err_admin"
    case M.EmergErrNoSecurity{}:
      "err_no_sec"
    case M.EmergOk{M.BridgeSec{a, _, h, _, _, _, t, _, _}}:
      "ok:" ++ Nat.show(a) ++ ":" ++ Bool.show(t) ++ ":" ++ Bool.show(h)

def Trace.tss_rot(+o: M.TssRotOut) -> String:
  match o:
    case M.RotErrCurve{}:
      "err_curve"
    case M.RotErrNotAllowed{}:
      "err_not_allowed"
    case M.RotErrSig{}:
      "err_sig"
    case M.RotTcStarted{_}:
      "tc_started"
    case M.RotTcNotDue{}:
      "tc_not_due"
    case M.RotOk{M.BridgeSec{_, _, _, _, _, akg, tss, nonce, _}, _, dlen}:
      "ok:" ++ Bool.show(akg) ++ ":" ++ Bool.show(tss) ++ ":" ++ Nat.show(nonce) ++ ":" ++ Nat.show(dlen)

def Trace.wrap(+o: Maybe<&2, M.WrapOut>) -> String:
  match o:
    case None{}:
      "err"
    case Some{M.WrapOut{fee, burned, locked}}:
      "ok:" ++ Nat.show(fee) ++ ":" ++ Nat.show(burned) ++ ":" ++ Nat.show(locked)

def Trace.redeem_out(+o: M.RedeemOut) -> String:
  match o:
    case M.RedeemErrMissing{}:
      "err_missing"
    case M.RedeemErrAlready{}:
      "err_already"
    case M.RedeemErrRevoked{}:
      "err_revoked"
    case M.RedeemErrDelay{}:
      "err_delay"
    case M.RedeemErrFunds{}:
      "err_funds"
    case M.RedeemOk{_, bal1, minted, paid}:
      "ok:" ++ Nat.show(bal1) ++ ":" ++ Nat.show(minted) ++ ":" ++ Nat.show(paid)

def Trace.redeem_twice.go(
  +r1: M.RedeemOut,
  +st: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +cur_delay: Nat,
  +owned: Bool,
  +now: Nat
) -> String:
  match r1:
    case M.RedeemOk{st1, bal1, minted, paid}:
      r2 = M.Bridge.redeem(st1, bal1, tx, log, cur_delay, owned, now)
      "r1 " ++ Trace.redeem_out(M.RedeemOk{st1, bal1, minted, paid}) ++ " r2 " ++ Trace.redeem_out(r2)
    case other:
      r2 = M.Bridge.redeem(st, bal, tx, log, cur_delay, owned, now)
      "r1 " ++ Trace.redeem_out(other) ++ " r2 " ++ Trace.redeem_out(r2)

def Trace.redeem_twice(
  +st: +List<M.UnwrapEntry>,
  +bal: Nat,
  +tx: Nat,
  +log: Nat,
  +cur_delay: Nat,
  +owned: Bool,
  +now: Nat
) -> String:
  Trace.redeem_twice.go(M.Bridge.redeem(st, bal, tx, log, cur_delay, owned, now), st, bal, tx, log, cur_delay, owned, now)

def Trace.ur_after_reg(
  +reg: Maybe<&2, +List<M.UnwrapEntry>>,
  +orig: +List<M.UnwrapEntry>,
  +tx: Nat,
  +log: Nat,
  +do_revoke: Bool,
  +bal: Nat,
  +cur_delay: Nat,
  +owned: Bool,
  +now: Nat
) -> String:
  match reg do_revoke:
    case None{} False{}:
      "reg dup " ++ Trace.redeem_twice(orig, bal, tx, log, cur_delay, owned, now)
    case None{} True{}:
      "reg dup " ++ Trace.redeem_twice(M.UnwrapStore.revoke(orig, tx, log), bal, tx, log, cur_delay, owned, now)
    case Some{st1} False{}:
      "reg ok " ++ Trace.redeem_twice(st1, bal, tx, log, cur_delay, owned, now)
    case Some{st1} True{}:
      "reg ok " ++ Trace.redeem_twice(M.UnwrapStore.revoke(st1, tx, log), bal, tx, log, cur_delay, owned, now)

def Trace.swap_out(+o: M.SwapOut) -> String:
  match o:
    case M.SwapErrAmount{}:
      "err_amt"
    case M.SwapErrSig{}:
      "err_sig"
    case M.SwapErrNonExistent{}:
      "err_nonexistent"
    case M.SwapOk{_, mz, mq, desc}:
      "ok:" ++ Nat.show(mz) ++ ":" ++ Nat.show(mq) ++ ":" ++ Nat.show(desc)

def Trace.swap_twice(
  +r1: M.SwapOut,
  +entries: +List<M.SwapEntry>,
  +key_id: Nat,
  +sender: Nat,
  +sig_addr: Nat,
  +sig_valid: Bool,
  +send_amt: Nat,
  +epoch: Nat
) -> String:
  match r1:
    case M.SwapOk{e1, mz, mq, desc}:
      r2 = M.Swap.retrieve(e1, key_id, sender, sig_addr, sig_valid, send_amt, epoch)
      "r1 " ++ Trace.swap_out(M.SwapOk{e1, mz, mq, desc}) ++ " r2 " ++ Trace.swap_out(r2)
    case other:
      r2 = M.Swap.retrieve(entries, key_id, sender, sig_addr, sig_valid, send_amt, epoch)
      "r1 " ++ Trace.swap_out(other) ++ " r2 " ++ Trace.swap_out(r2)

def Trace.one(+q: Query) -> String:
  match q:
    case QNominate{addrs, dp_active}:
      "nom " ++ Bool.show(M.Guardian.nominate_valid(addrs, dp_active))
    case QPropose{state, sender, proposed, dp_active}:
      "prop " ++ Trace.propose(M.Guardian.propose(state, sender, proposed, dp_active))
    case QThreshold{votes, n, dp_active}:
      "thr " ++ Nat.show(M.Guardian.threshold(n, dp_active)) ++ " " ++ Bool.show(M.Guardian.majority(votes, n, dp_active))
    case QTc{tc, now, delay, params_hash}:
      "tc " ++ Trace.tc(M.TimeChallenge.step(tc, now, delay, params_hash))
    case QSec{sec, now, sender, sig_ok}:
      "sec halted " ++ Bool.show(M.Bridge.is_halted(sec, now))
        ++ " can " ++ Bool.show(M.Bridge.can_perform(sec, now))
        ++ " halt " ++ Trace.halt(M.Bridge.halt(sec, sender, sig_ok))
        ++ " unhalt " ++ Trace.unhalt(M.Bridge.unhalt(sec, sender, now))
        ++ " emerg " ++ Trace.emerg(M.Bridge.emergency(sec, sender))
    case QTss{sec, tc, sender, len_ok, on_curve, lead_zeros, old_sig, new_sig, now, sd, ph, sig_len, dp_active}:
      "tss send " ++ Bool.show(M.Tss.send_valid(len_ok, on_curve, dp_active))
        ++ " dlen " ++ Nat.show(M.Tss.decomp_len(lead_zeros, dp_active))
        ++ " siglen " ++ Bool.show(M.Bridge.sig_str_valid(sig_len, dp_active))
        ++ " rot " ++ Trace.tss_rot(M.Tss.rotate(sec, tc, sender, on_curve, lead_zeros, old_sig, new_sig, now, sd, ph, dp_active))
    case QWrap{amount, fee_pct, owned}:
      "wrap " ++ Trace.wrap(M.Bridge.wrap(amount, fee_pct, owned))
    case QUnwrapRedeem{store, tx, log, amt, reg_h, do_revoke, bridge_bal, cur_delay, owned, now}:
      "ur " ++ Trace.ur_after_reg(M.UnwrapStore.register(store, tx, log, amt, reg_h), store, tx, log, do_revoke, bridge_bal, cur_delay, owned, now)
    case QSwap{entries, key_id, sender, sig_addr, sig_valid, send_amt, epoch}:
      "swap pct " ++ Nat.show(M.Swap.decay_pct(epoch))
        ++ " " ++ Trace.swap_twice(M.Swap.retrieve(entries, key_id, sender, sig_addr, sig_valid, send_amt, epoch), entries, key_id, sender, sig_addr, sig_valid, send_amt, epoch)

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
