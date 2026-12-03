import Base

# A formal model of Zenon's foundational arithmetic, modular wraparound,
# Bech32 5-to-8 bit conversion, and ABI safety/canonical-repack rules
# (zenon-common::math, zenon-common::types::bech32, zenon-pow::{dp,pow},
# zenon-abi::abi::{numbers,unpack,contract}, zenon-vm::{vm,supervisor}).
#
#   node / crate                                model
#   ------------                                -----
#   Int<N>::floor_div (Go big.Int.Div)          SInt.floor_div / SInt.floor_rem
#   Int<N>::trunc_div (Go big.Int.Quo)          SInt.trunc_div / SInt.trunc_div_signed
#   dp::next_resource_price (dp/dp.go:108-153)  Dp.next_price
#   Uint<N>::low_u64 / mod 2^k wraparound       Wrap.mod
#   abi::numbers::u256 (mod_floor 2^256)        Wrap.abi_u256
#   pow::get_threshold_by_difficulty_legacy     Pow.target_legacy
#   bech32::convert_bits(5, 8, pad=true)        Bech32.convert_5to8 / decode_payload
#   abi::unpack Issue #269 aliasing guard       Abi.unpack_dyn
#   PR #339 canonical repack & trailing-bytes   Abi.check_repack

# =============================================================================
# 1. Signed integers (Sign, Nat), Euclidean floor_div vs trunc_div, and DP
# =============================================================================

type Sign is Data:
  Pos{}
  Neg{}

type SInt is Data:
  SInt{sign: Sign, mag: Nat}

def Sign.is_pos(+s: Sign) -> Bool:
  match s:
    case Pos{}:
      True{}
    case Neg{}:
      False{}

def Sign.flip(+s: Sign) -> Sign:
  match s:
    case Pos{}:
      Neg{}
    case Neg{}:
      Pos{}

def Sign.mul(+a: Sign, +b: Sign) -> Sign:
  match a b:
    case Pos{} Pos{}:
      Pos{}
    case Neg{} Neg{}:
      Pos{}
    case Pos{} Neg{}:
      Neg{}
    case Neg{} Pos{}:
      Neg{}

# Canonical signed integer normalization: -0 normalizes to +0 (matching Int<N>).
def SInt.norm(+s: Sign, +m: Nat) -> SInt:
  match m:
    case 0n:
      SInt{Pos{}, 0n}
    case 1n+mp:
      SInt{s, 1n+mp}

def SInt.mag(+a: SInt) -> Nat:
  match a:
    case SInt{s, m}:
      m

def SInt.neg(+a: SInt) -> SInt:
  match a:
    case SInt{s, m}:
      SInt.norm(Sign.flip(s), m)

# Exact signed difference a - b for natural numbers.
def SInt.sub_nat.go(+ge: Bool, +a: Nat, +b: Nat) -> SInt:
  match ge:
    case True{}:
      SInt{Pos{}, Nat.sub(a, b)}
    case False{}:
      SInt.norm(Neg{}, Nat.sub(b, a))

def SInt.sub_nat(+a: Nat, +b: Nat) -> SInt:
  SInt.sub_nat.go(Nat.is_ge(a, b), a, b)

def SInt.add(+a: SInt, +b: SInt) -> SInt:
  match a b:
    case SInt{Pos{}, x} SInt{Pos{}, y}:
      SInt{Pos{}, Nat.add(x, y)}
    case SInt{Neg{}, x} SInt{Neg{}, y}:
      SInt.norm(Neg{}, Nat.add(x, y))
    case SInt{Pos{}, x} SInt{Neg{}, y}:
      SInt.sub_nat(x, y)
    case SInt{Neg{}, x} SInt{Pos{}, y}:
      SInt.sub_nat(y, x)

def SInt.sub(+a: SInt, +b: SInt) -> SInt:
  SInt.add(a, SInt.neg(b))

def SInt.mul_nat(+a: SInt, +k: Nat) -> SInt:
  match a:
    case SInt{s, m}:
      SInt.norm(s, Nat.mul(m, k))

def SInt.is_le(+a: SInt, +b: SInt) -> Bool:
  match a b:
    case SInt{Pos{}, x} SInt{Pos{}, y}:
      Nat.is_le(x, y)
    case SInt{Neg{}, x} SInt{Pos{}, y}:
      True{}
    case SInt{Pos{}, x} SInt{Neg{}, y}:
      Bool.and(Nat.is_eq(x, 0n), Nat.is_eq(y, 0n))
    case SInt{Neg{}, x} SInt{Neg{}, y}:
      Nat.is_le(y, x)

def SInt.is_lt(+a: SInt, +b: SInt) -> Bool:
  Bool.not(SInt.is_le(b, a))

def SInt.min(+a: SInt, +b: SInt) -> SInt:
  Bool.pick(SInt, SInt.is_le(a, b), a, b)

def SInt.max(+a: SInt, +b: SInt) -> SInt:
  Bool.pick(SInt, SInt.is_le(a, b), b, a)

def SInt.clamp_nat(+a: SInt) -> Nat:
  match a:
    case SInt{Pos{}, m}:
      m
    case SInt{Neg{}, m}:
      0n

# =============================================================================
# 2. Modular wraparound (low_u64 / abi.U256) & signed division (Div vs Quo)
# =============================================================================

# Unsigned modular reduction x mod base (models low_u64 = x mod 2^64 and
# unsigned masking mod 2^256). Returns 0 when base == 0.
def Wrap.mod(+x: Nat, +base: Nat) -> Nat:
  match base:
    case 0n:
      0n
    case 1n+bp:
      Nat.mod(x, 1n+bp)

# Truncated division toward 0 (Go big.Int.Quo / Int<N>::trunc_div) by positive b.
def SInt.trunc_div(+a: SInt, +b: Nat) -> SInt:
  match a b:
    case _ 0n:
      SInt{Pos{}, 0n}
    case SInt{s, m} 1n+bp:
      SInt.norm(s, Nat.div(m, 1n+bp))

# Signed truncated division toward 0 (Go big.Int.Quo) by signed divisor b.
def SInt.trunc_div_signed(+a: SInt, +b: SInt) -> SInt:
  match a b:
    case _ SInt{_, 0n}:
      SInt{Pos{}, 0n}
    case SInt{sa, ma} SInt{sb, 1n+bp}:
      SInt.norm(Sign.mul(sa, sb), Nat.div(ma, 1n+bp))

# Euclidean floor division toward -infinity (Go big.Int.Div / Int<N>::floor_div)
# for positive divisor b > 0: unique (q, r) with 0 <= r < b and a == q * b + r.
def SInt.floor_div.neg(+q: Nat, +r: Nat) -> SInt:
  match r:
    case 0n:
      SInt.norm(Neg{}, q)
    case 1n+rp:
      SInt{Neg{}, 1n+q}

def SInt.floor_div(+a: SInt, +b: Nat) -> SInt:
  match a b:
    case _ 0n:
      SInt{Pos{}, 0n}
    case SInt{Pos{}, m} 1n+bp:
      SInt{Pos{}, Nat.div(m, 1n+bp)}
    case SInt{Neg{}, m} 1n+bp:
      SInt.floor_div.neg(Nat.div(m, 1n+bp), Nat.mod(m, 1n+bp))

def SInt.floor_rem.neg(+b: Nat, +r: Nat) -> Nat:
  match r:
    case 0n:
      0n
    case 1n+rp:
      Nat.sub(b, 1n+rp)

def SInt.floor_rem(+a: SInt, +b: Nat) -> Nat:
  match a b:
    case _ 0n:
      0n
    case SInt{Pos{}, m} 1n+bp:
      Wrap.mod(m, 1n+bp)
    case SInt{Neg{}, m} 1n+bp:
      SInt.floor_rem.neg(1n+bp, Wrap.mod(m, 1n+bp))

# Signed two's-complement ABI U256 masking: n mod_floor base (abi/numbers.rs:18).
def Wrap.abi_u256(+a: SInt, +base: Nat) -> Nat:
  SInt.floor_rem(a, base)

# Go (*big.Int).Uint64() magnitude low-bits wrap: |a| mod base.
def Wrap.low_u64(+a: SInt, +base: Nat) -> Nat:
  Wrap.mod(SInt.mag(a), base)

# Dynamic Plasma next_resource_price (dp/dp.go:108-153, zenon-pow/src/dp.rs:190-236)
# implemented directly via signed Euclidean SInt.floor_div.
def Dp.change(+cur: Nat, +used: Nat, +target: Nat, +denom: Nat) -> SInt:
  +num = SInt.mul_nat(SInt.sub_nat(used, target), cur)
  +q1 = SInt.floor_div(num, target)
  SInt.floor_div(q1, denom)

def Dp.min_next_sint(+cur: Nat, +pct: Nat) -> SInt:
  SInt.floor_div(SInt.mul_nat(SInt.sub_nat(100n, pct), cur), 100n)

def Dp.max_next_sint(+cur: Nat, +pct: Nat) -> SInt:
  SInt.floor_div(SInt.mul_nat(SInt{Pos{}, Nat.add(100n, pct)}, cur), 100n)

def Dp.next_price.diff(+cur: Nat, +used: Nat, +target: Nat, +scale: Nat, +pct: Nat, +denom: Nat) -> Nat:
  +ch = Dp.change(cur, used, target, denom)
  +raw = SInt.add(SInt{Pos{}, cur}, ch)
  +hi = Dp.max_next_sint(cur, pct)
  +lo = Dp.min_next_sint(cur, pct)
  +c1 = SInt.min(raw, hi)
  +c2 = SInt.max(c1, lo)
  +fl = SInt.max(c2, SInt{Pos{}, scale})
  SInt.clamp_nat(fl)

def Dp.next_price(+cur: Nat, +used: Nat, +target: Nat, +scale: Nat, +pct: Nat, +denom: Nat) -> Nat:
  Bool.pick(Nat, Nat.is_eq(used, target), cur, Dp.next_price.diff(cur, used, target, scale, pct, denom))

# Proof-of-Work unsigned target vs legacy signed-int64 wrap target (PR #346, pow/pow.go:138-157).
def Pow.target_unsigned(+space: Nat, +diff: Nat) -> Nat:
  match diff:
    case 0n:
      0n
    case 1n+dp:
      Wrap.mod(Nat.sub(space, Nat.div(space, 1n+dp)), space)

def Pow.to_signed_diff(+space: Nat, +half: Nat, +diff: Nat) -> SInt:
  Bool.pick(SInt, Nat.is_lt(diff, half), SInt{Pos{}, diff}, SInt.norm(Neg{}, Nat.sub(space, diff)))

def Pow.target_legacy.nz(+space: Nat, +half: Nat, +diff: Nat) -> Nat:
  +sdiff = Pow.to_signed_diff(space, half, diff)
  +y = SInt.trunc_div_signed(SInt{Pos{}, space}, sdiff)
  +x = SInt.sub(SInt{Pos{}, space}, y)
  Wrap.low_u64(x, space)

def Pow.target_legacy(+space: Nat, +half: Nat, +diff: Nat) -> Nat:
  match diff:
    case 0n:
      0n
    case 1n+dp:
      Bool.pick(Nat, Nat.is_lt(1n+dp, space), Pow.target_legacy.nz(space, half, 1n+dp), 0n)

# =============================================================================
# 3. Bech32 5-to-8 bit conversion (convert_bits(5, 8, pad = true))
# =============================================================================

def List.len(+xs: +List<Nat>) -> Nat:
  match xs:
    case Nil{}:
      0n
    case Con{h, t}:
      1n+List.len(t)

def Bech32.all_lt(+xs: +List<Nat>, +bound: Nat) -> Bool:
  match xs:
    case Nil{}:
      True{}
    case Con{h, t}:
      Bool.and(Nat.is_lt(h, bound), Bech32.all_lt(t, bound))

def Bech32.bits_val_acc(+xs: +List<Nat>, +radix: Nat, +acc: Nat) -> Nat:
  match xs:
    case Nil{}:
      acc
    case Con{h, t}:
      Bech32.bits_val_acc(t, radix, Nat.add(Nat.mul(acc, radix), h))

def Bech32.bits5_val(+xs: +List<Nat>) -> Nat:
  Bech32.bits_val_acc(xs, 32n, 0n)

def Bech32.bytes_val(+bs: +List<Nat>) -> Nat:
  Bech32.bits_val_acc(bs, 256n, 0n)

# Number of right-zero padding bits appended by convert_bits(5, 8, pad=true)
# on a bit-stream of length total_bits: 0 if divisible by 8, else 8 - (total_bits % 8).
def Bech32.pad_bits_total(+total_bits: Nat) -> Nat:
  Nat.mod(Nat.sub(8n, Nat.mod(total_bits, 8n)), 8n)

def Bech32.pad_bits(+n_chars: Nat) -> Nat:
  Bech32.pad_bits_total(Nat.mul(5n, n_chars))

# Exact output byte count of convert_bits(5, 8, pad=true): ceil(5 * n / 8).
def Bech32.out_len_pad(+n_chars: Nat) -> Nat:
  Nat.div(Nat.add(Nat.mul(5n, n_chars), 7n), 8n)

def Bech32.cons_maybe(+b: Nat, +m: Maybe<&2, +List<Nat>>) -> Maybe<&2, +List<Nat>>:
  match m:
    case None{}:
      None{}
    case Some{t}:
      Some{Con{b, t}}

def Bech32.finish_pad(+acc: Nat, +bits: Nat) -> Maybe<&2, +List<Nat>>:
  match bits:
    case 0n:
      Some{Nil{}}
    case 1n+bp:
      Some{[Nat.mul(acc, Nat.pow(2n, Nat.sub(8n, 1n+bp)))]}

def Bech32.finish_nopad(+acc: Nat, +bits: Nat) -> Maybe<&2, +List<Nat>>:
  Bool.pick(Maybe<&2, +List<Nat>>, Bool.or(Nat.is_ge(bits, 5n), Nat.is_ne(acc, 0n)), None{}, Some{Nil{}})

def Bech32.finish(+pad: Bool, +acc: Nat, +bits: Nat) -> Maybe<&2, +List<Nat>>:
  match pad:
    case True{}:
      Bech32.finish_pad(acc, bits)
    case False{}:
      Bech32.finish_nopad(acc, bits)

def Bech32.step_emit(+emit: Bool, +acc1: Nat, +bits1: Nat, +rest: +List<Nat>, +pad: Bool, go: Nat -> Nat -> Bool -> Maybe<&2, +List<Nat>>) -> Maybe<&2, +List<Nat>>:
  match emit:
    case False{}:
      go(acc1, bits1, pad)
    case True{}:
      +bits2 = Nat.sub(bits1, 8n)
      +sh = Nat.pow(2n, bits2)
      +byte = Nat.div(acc1, sh)
      +rem = Nat.mod(acc1, sh)
      Bech32.cons_maybe(byte, go(rem, bits2, pad))

def Bech32.step_valid(+ok: Bool, +v: Nat, +acc: Nat, +bits: Nat, +rest: +List<Nat>, +pad: Bool, go: Nat -> Nat -> Bool -> Maybe<&2, +List<Nat>>) -> Maybe<&2, +List<Nat>>:
  match ok:
    case False{}:
      None{}
    case True{}:
      +acc1 = Nat.add(Nat.mul(acc, 32n), v)
      +bits1 = Nat.add(bits, 5n)
      Bech32.step_emit(Nat.is_ge(bits1, 8n), acc1, bits1, rest, pad, go)

def Bech32.convert_5to8_go(+xs: +List<Nat>, +acc: Nat, +bits: Nat, +pad: Bool) -> Maybe<&2, +List<Nat>>:
  match xs:
    case Nil{}:
      Bech32.finish(pad, acc, bits)
    case Con{v, rest}:
      Bech32.step_valid(Nat.is_lt(v, 32n), v, acc, bits, rest, pad, +a => +b => +p => Bech32.convert_5to8_go(rest, a, b, p))

def Bech32.convert_5to8(+xs: +List<Nat>, +pad: Bool) -> Maybe<&2, +List<Nat>>:
  Bech32.convert_5to8_go(xs, 0n, 0n, pad)

def Bech32.check_payload_len(+m: Maybe<&2, +List<Nat>>, +want: Nat) -> Maybe<&2, +List<Nat>>:
  match m:
    case None{}:
      None{}
    case Some{bs}:
      Bool.pick(Maybe<&2, +List<Nat>>, Nat.is_eq(List.len(bs), want), Some{bs}, None{})

# Zenon Address (20B) / ZTS (10B) Bech32 payload decode: always pad = True
# (matching Go btcutil bech32.ConvertBits(..., 5, 8, true)) followed by exact
# post-conversion byte-length validation.
def Bech32.decode_payload(+xs: +List<Nat>, +want_bytes: Nat) -> Maybe<&2, +List<Nat>>:
  Bech32.check_payload_len(Bech32.convert_5to8(xs, True{}), want_bytes)

# =============================================================================
# 4. Zenon ABI Issue #269 cumulative dynamic-array aliasing DoS guard
# =============================================================================

type DynElem is Data:
  DynElem{offset: Nat, elem_len: Nat}

type AliasOut is Data:
  AliasRefused{}
  AliasAccepted{decoded: Nat, count: Nat}

def DynElems.sum_len(+es: +List<DynElem>) -> Nat:
  match es:
    case Nil{}:
      0n
    case Con{DynElem{off, len}, rest}:
      Nat.add(len, DynElems.sum_len(rest))

def Abi.unpack_dyn_step(+ok: Bool, +next_decoded: Nat, +next_count: Nat, go: Nat -> Nat -> AliasOut) -> AliasOut:
  match ok:
    case False{}:
      AliasRefused{}
    case True{}:
      go(next_decoded, next_count)

def Abi.unpack_dyn_go(+es: +List<DynElem>, +total_len: Nat, +word: Nat, +decoded: Nat, +count: Nat) -> AliasOut:
  match es:
    case Nil{}:
      AliasAccepted{decoded, count}
    case Con{DynElem{off, len}, rest}:
      +ok_bounds = Nat.is_le(Nat.add(Nat.add(off, word), len), total_len)
      +ok_budget = Nat.is_le(len, Nat.sub(total_len, decoded))
      Abi.unpack_dyn_step(Bool.and(ok_bounds, ok_budget), Nat.add(decoded, len), 1n+count, +d => +c => Abi.unpack_dyn_go(rest, total_len, word, d, c))

def Abi.unpack_dyn(+es: +List<DynElem>, +total_len: Nat, +word: Nat) -> AliasOut:
  Abi.unpack_dyn_go(es, total_len, word, 0n, 0n)

# =============================================================================
# 5. PR #339 canonical ABI repack & trailing-bytes error precedence
# =============================================================================

type RepackOutcome is Data:
  RepackAccepted{}
  ErrTrailingBytes{}
  ErrHashInvalid{}
  ErrValidateSend{}

def Bytes.is_eq(+a: +List<Nat>, +b: +List<Nat>) -> Bool:
  match a b:
    case Nil{} Nil{}:
      True{}
    case Nil{} Con{_, _}:
      False{}
    case Con{_, _} Nil{}:
      False{}
    case Con{x, xt} Con{y, yt}:
      Bool.and(Nat.is_eq(x, y), Bytes.is_eq(xt, yt))

def Abi.validate_send(+data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:
  match unpacked:
    case None{}:
      ErrValidateSend{}
    case Some{repacked}:
      Bool.pick(RepackOutcome, Bytes.is_eq(repacked, data), RepackAccepted{}, ErrHashInvalid{})

def Abi.check_trailing.some(+data: +List<Nat>, +repacked: +List<Nat>) -> RepackOutcome:
  Bool.pick(RepackOutcome, Nat.is_ne(List.len(repacked), List.len(data)), ErrTrailingBytes{}, Abi.validate_send(data, Some{repacked}))

def Abi.check_trailing.unpack(+data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:
  match unpacked:
    case None{}:
      Abi.validate_send(data, None{})
    case Some{repacked}:
      Abi.check_trailing.some(data, repacked)

def Abi.check_trailing.len(+short: Bool, +data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:
  match short:
    case True{}:
      Abi.validate_send(data, unpacked)
    case False{}:
      Abi.check_trailing.unpack(data, unpacked)

# Full PR #339 embedded-call calldata check pipeline:
#   - Post-DynamicPlasmaSpork: check_no_trailing_bytes runs first (only when
#     len(data) > 4 and unpack succeeds; len(repacked) != len(data) ->
#     ErrTrailingBytes), then ValidateSendBlock + Supervisor pre_hash check
#     (repacked == data -> RepackAccepted, else -> ErrHashInvalid).
#   - Pre-DynamicPlasmaSpork: skips check_no_trailing_bytes; BOTH trailing
#     bytes and non-canonical padding hit ErrHashInvalid.
#   - Failed unpack (len <= 4 or None) defers to ValidateSendBlock (never ErrTrailingBytes).
def Abi.check_repack(+dp_enforced: Bool, +data: +List<Nat>, +unpacked: Maybe<&2, +List<Nat>>) -> RepackOutcome:
  match dp_enforced:
    case False{}:
      Abi.validate_send(data, unpacked)
    case True{}:
      Abi.check_trailing.len(Nat.is_le(List.len(data), 4n), data, unpacked)

# =============================================================================
# Trace query envelope (consumed by trace.bend for Rust differential testing)
# =============================================================================

type Query is Data:
  QFloorDiv{a: SInt, b: Nat}
  QTruncDiv{a: SInt, b: Nat}
  QFloorRem{a: SInt, b: Nat}
  QDpNextPrice{cur: Nat, used: Nat, target: Nat, scale: Nat, pct: Nat, denom: Nat}
  QWrapMod{x: Nat, base: Nat}
  QAbiU256{a: SInt, base: Nat}
  QPowLegacy{space: Nat, half: Nat, diff: Nat}
  QBech32Convert{xs: +List<Nat>, pad: Bool}
  QBech32Payload{xs: +List<Nat>, want_bytes: Nat}
  QAbiAlias{elems: +List<DynElem>, total_len: Nat, word: Nat}
  QAbiRepack{dp_enforced: Bool, data: +List<Nat>, unpacked: Maybe<&2, +List<Nat>>}
