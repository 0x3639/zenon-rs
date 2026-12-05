import Base
import ./arith_abi.bend as M

# Deterministic trace printer for the arith_abi formal model, consumed by
# layer-local Rust differential parity tests in zenon-common and zenon-abi.
# Self-contained (depends only on Base and ./arith_abi.bend).
#
# Trace.one(q) format per Query variant:
#   QFloorDiv{a, b}              -> "fdiv <sint>"
#   QTruncDiv{a, b}              -> "tdiv <sint>"
#   QFloorRem{a, b}              -> "frem <nat>"
#   QDpNextPrice{c,u,t,s,p,d}    -> "dp <nat>"
#   QWrapMod{x, base}            -> "wmod <nat>"
#   QAbiU256{a, base}            -> "u256 <nat>"
#   QPowLegacy{sp, half, diff}   -> "powl <nat>"
#   QBech32Convert{xs, pad}      -> "b32c err" | "b32c ok <len>[ <b0> ...]"
#   QBech32Payload{xs, want}     -> "b32p err" | "b32p ok <len>[ <b0> ...]"
#   QAbiAlias{elems, tlen, word} -> "alias err" | "alias ok <decoded> <count>"
#   QAbiRepack{dp, data, unp}    -> "repack ok|err_trailing|err_hash|err_validate"
#
# Trace.run(qs) joins each Trace.one(q) with " | " (empty string on Nil{}).

def Trace.nats(xs: +List<Nat>) -> String:
  match xs:
    case Nil{}:
      ""
    case Con{h, t}:
      " " ++ Nat.show(h) ++ Trace.nats(t)

def Trace.sint(+a: M.SInt) -> String:
  match a:
    case M.SInt{M.Pos{}, m}:
      Nat.show(m)
    case M.SInt{M.Neg{}, 0n}:
      "0"
    case M.SInt{M.Neg{}, 1n+mp}:
      "-" ++ Nat.show(1n+mp)

def Trace.maybe_bytes(+m: Maybe<&2, +List<Nat>>) -> String:
  match m:
    case None{}:
      "err"
    case Some{bs}:
      "ok " ++ Nat.show(M.List.len(bs)) ++ Trace.nats(bs)

def Trace.alias(+out: M.AliasOut) -> String:
  match out:
    case M.AliasRefused{}:
      "err"
    case M.AliasAccepted{decoded, count}:
      "ok " ++ Nat.show(decoded) ++ " " ++ Nat.show(count)

def Trace.repack(+o: M.RepackOutcome) -> String:
  match o:
    case M.RepackAccepted{}:
      "ok"
    case M.ErrTrailingBytes{}:
      "err_trailing"
    case M.ErrHashInvalid{}:
      "err_hash"
    case M.ErrValidateSend{}:
      "err_validate"

def Trace.one(+q: M.Query) -> String:
  match q:
    case M.QFloorDiv{a, b}:
      "fdiv " ++ Trace.sint(M.SInt.floor_div(a, b))
    case M.QTruncDiv{a, b}:
      "tdiv " ++ Trace.sint(M.SInt.trunc_div(a, b))
    case M.QFloorRem{a, b}:
      "frem " ++ Nat.show(M.SInt.floor_rem(a, b))
    case M.QDpNextPrice{cur, used, target, scale, pct, denom}:
      "dp " ++ Nat.show(M.Dp.next_price(cur, used, target, scale, pct, denom))
    case M.QWrapMod{x, base}:
      "wmod " ++ Nat.show(M.Wrap.mod(x, base))
    case M.QAbiU256{a, base}:
      "u256 " ++ Nat.show(M.Wrap.abi_u256(a, base))
    case M.QPowLegacy{space, half, diff}:
      "powl " ++ Nat.show(M.Pow.target_legacy(space, half, diff))
    case M.QBech32Convert{xs, pad}:
      "b32c " ++ Trace.maybe_bytes(M.Bech32.convert_5to8(xs, pad))
    case M.QBech32Payload{xs, want_bytes}:
      "b32p " ++ Trace.maybe_bytes(M.Bech32.decode_payload(xs, want_bytes))
    case M.QAbiAlias{elems, total_len, word}:
      "alias " ++ Trace.alias(M.Abi.unpack_dyn(elems, total_len, word))
    case M.QAbiRepack{dp_enforced, data, unpacked}:
      "repack " ++ Trace.repack(M.Abi.check_repack(dp_enforced, data, unpacked))

def Trace.join(+qs: +List<M.Query>) -> String:
  match qs:
    case Nil{}:
      ""
    case Con{q, Nil{}}:
      Trace.one(q)
    case Con{q, Con{q2, rest}}:
      Trace.one(q) ++ " | " ++ Trace.join(Con{q2, rest})

def Trace.run(+qs: +List<M.Query>) -> String:
  Trace.join(qs)
