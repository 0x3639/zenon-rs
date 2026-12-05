import Base
import ./bridge_swap.bend as M

# One witness per bridge_swap mutant in mutants.py: a single concrete case
# of a named law, computed directly on bridge_swap.bend (without importing
# LAWS.bend or PROOF.bend). Every witness must print True on the model and
# False with its mutant applied.

def is_tc_not_due(+o: M.TcOut) -> Bool:
  match o:
    case M.TcNotDue{}:
      True{}
    case _:
      False{}

def is_halt_nonce(+want: Nat, +o: M.HaltOut) -> Bool:
  match o:
    case M.HaltOk{M.BridgeSec{_, _, True{}, _, _, _, _, n, _}}:
      Nat.is_eq(n, want)
    case _:
      False{}

def is_rot_err_sig(+o: M.TssRotOut) -> Bool:
  match o:
    case M.RotErrSig{}:
      True{}
    case _:
      False{}

def is_rot_err_curve(+o: M.TssRotOut) -> Bool:
  match o:
    case M.RotErrCurve{}:
      True{}
    case _:
      False{}

def is_none_unwrap(+m: Maybe<&2, +List<M.UnwrapEntry>>) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{_}:
      False{}

def is_redeem_err_revoked(+o: M.RedeemOut) -> Bool:
  match o:
    case M.RedeemErrRevoked{}:
      True{}
    case _:
      False{}

def is_redeem_ok(+o: M.RedeemOut) -> Bool:
  match o:
    case M.RedeemOk{_, _, _, _}:
      True{}
    case _:
      False{}

def is_swap_non_existent(+o: M.SwapOut) -> Bool:
  match o:
    case M.SwapErrNonExistent{}:
      True{}
    case _:
      False{}

def is_swap_err_sig(+o: M.SwapOut) -> Bool:
  match o:
    case M.SwapErrSig{}:
      True{}
    case _:
      False{}

def swap_claim_then_replay_fails(+o: M.SwapOut) -> Bool:
  match o:
    case M.SwapOk{entries1, _, _, _}:
      is_swap_non_existent(M.Swap.retrieve(entries1, 1n, 2n, 2n, True{}, 0n, 0n))
    case _:
      False{}

def sample_live_sec() -> M.BridgeSec:
  M.BridgeSec{1n, True{}, False{}, 0n, 0n, True{}, True{}, 0n, True{}}

def sample_unhalted_sec() -> M.BridgeSec:
  M.BridgeSec{1n, True{}, False{}, 10n, 5n, False{}, True{}, 0n, True{}}

def empty_tc() -> M.TimeChallenge:
  M.TimeChallenge{False{}, 0n, 0n}

def w_guardian_dup() -> Bool:
  Bool.not(M.Guardian.nominate_valid([1n, 1n, 2n, 3n, 4n], True{}))

def w_guardian_ge() -> Bool:
  Bool.not(M.Guardian.majority(2n, 4n, True{}))

def w_guardian_u8() -> Bool:
  Bool.not(M.Guardian.majority(1n, 512n, True{}))

def w_tc_eq() -> Bool:
  is_tc_not_due(M.TimeChallenge.step(M.TimeChallenge{True{}, 10n, 7n}, 15n, 5n, 7n))

def w_unhalt_eq() -> Bool:
  M.Bridge.is_halted(sample_unhalted_sec(), 15n)

def w_halt_nonce() -> Bool:
  is_halt_nonce(1n, M.Bridge.halt(sample_live_sec(), 2n, True{}))

def w_tss_pad32() -> Bool:
  Nat.is_eq(M.Tss.decomp_len(1n, True{}), 65n)

def w_tss_new_sig() -> Bool:
  is_rot_err_sig(M.Tss.rotate(sample_live_sec(), empty_tc(), 2n, True{}, 0n, True{}, False{}, 20n, 5n, 9n, True{}))

def w_tss_off_curve() -> Bool:
  is_rot_err_curve(M.Tss.rotate(sample_live_sec(), empty_tc(), 2n, False{}, 0n, True{}, True{}, 20n, 5n, 9n, False{}))

def w_unwrap_dup() -> Bool:
  is_none_unwrap(M.UnwrapStore.register([M.UnwrapEntry{1n, 0n, 50n, 10n, False{}, False{}}], 1n, 0n, 50n, 11n))

def w_redeem_revoked() -> Bool:
  is_redeem_err_revoked(M.Bridge.redeem([M.UnwrapEntry{1n, 0n, 50n, 10n, False{}, True{}}], 100n, 1n, 0n, 2n, False{}, 20n))

def w_redeem_delay() -> Bool:
  is_redeem_ok(M.Bridge.redeem([M.UnwrapEntry{1n, 0n, 50n, 10n, False{}, False{}}], 100n, 1n, 0n, 5n, False{}, 15n))

def w_swap_plus_one() -> Bool:
  Nat.is_eq(M.Swap.decay_pct(119n), 90n)

def w_swap_zero() -> Bool:
  swap_claim_then_replay_fails(M.Swap.retrieve([M.SwapEntry{1n, 100n, 50n}], 1n, 2n, 2n, True{}, 0n, 0n))

def w_swap_sig_addr() -> Bool:
  is_swap_err_sig(M.Swap.retrieve([M.SwapEntry{1n, 100n, 50n}], 1n, 2n, 3n, True{}, 0n, 0n))

def say(name: String, +v: Bool) -> String:
  name ++ " " ++ Bool.show(v)

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print(say("guardian-skips-post-dp-dup-check", w_guardian_dup()))
    IO.print(say("guardian-uses-ge-half-instead-of-gt", w_guardian_ge()))
    IO.print(say("guardian-post-dp-truncates-u8", w_guardian_u8()))
    IO.print(say("time-challenge-allows-eq-delay", w_tc_eq()))
    IO.print(say("unhalt-window-allows-eq-boundary", w_unhalt_eq()))
    IO.print(say("halt-tss-skips-nonce-increment", w_halt_nonce()))
    IO.print(say("tss-skips-post-dp-left-pad-32", w_tss_pad32()))
    IO.print(say("tss-skips-new-key-sig-check", w_tss_new_sig()))
    IO.print(say("tss-accepts-off-curve-in-receive", w_tss_off_curve()))
    IO.print(say("unwrap-allows-duplicate-tx-log", w_unwrap_dup()))
    IO.print(say("redeem-skips-revoked-check", w_redeem_revoked()))
    IO.print(say("redeem-delay-off-by-one-gt", w_redeem_delay()))
    IO.print(say("swap-decay-drops-plus-one", w_swap_plus_one()))
    IO.print(say("swap-retrieve-forgets-zero-entry", w_swap_zero()))
    IO.print(say("swap-sig-ignores-sender-address", w_swap_sig_addr()))
