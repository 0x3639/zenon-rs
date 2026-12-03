import Base
import ./arith_abi.bend as M

# The rule: Zenon's foundational signed/modular arithmetic, Bech32 5-to-8 bit
# conversion (pad = true), ABI Issue #269 dynamic-array aliasing guard, and
# PR #339 canonical ABI repack & trailing-bytes error precedence hold
# universally over all inputs.
#
# 18 universal laws across 5 domains:
#   1-6.   Signed Euclidean floor_div (Div) vs trunc_div (Quo) & Dp.next_price
#   7-10.  Modular wraparound (low_u64 / abi.U256) & legacy PoW target boundary
#   11-13. Bech32 convert_bits(5, 8, pad=true) conservation & 20B/10B bounds
#   14-15. ABI Issue #269 cumulative dynamic-array aliasing DoS guard
#   16-18. PR #339 canonical ABI repack & trailing-bytes error precedence

# Readings used by laws (replicated in witness.bend)
# --------------------------------------------------

def bech32_conserved(+xs: +List<Nat>, +res: Maybe<&2, +List<Nat>>) -> Bool:
  match res:
    case None{}:
      False{}
    case Some{bs}:
      Bool.and(Nat.is_eq(M.Bech32.bytes_val(bs), Nat.mul(M.Bech32.bits5_val(xs), Nat.pow(2n, M.Bech32.pad_bits(M.List.len(xs))))), Bool.and(Nat.is_eq(M.List.len(bs), M.Bech32.out_len_pad(M.List.len(xs))), M.Bech32.all_lt(bs, 256n)))

def maybe_is_some(+m: Maybe<&2, +List<Nat>>) -> Bool:
  match m:
    case None{}:
      False{}
    case Some{_}:
      True{}

def maybe_is_none(+m: Maybe<&2, +List<Nat>>) -> Bool:
  match m:
    case None{}:
      True{}
    case Some{_}:
      False{}

def alias_post_ok(+out: M.AliasOut, +es: +List<M.DynElem>, +total_len: Nat) -> Bool:
  match out:
    case M.AliasRefused{}:
      True{}
    case M.AliasAccepted{decoded, count}:
      Bool.and(Nat.is_eq(decoded, M.DynElems.sum_len(es)), Nat.is_le(decoded, total_len))

def defer_outcome_ok(+o: M.RepackOutcome, +is_none: Bool) -> Bool:
  match o:
    case M.ErrTrailingBytes{}:
      False{}
    case M.ErrValidateSend{}:
      True{}
    case M.RepackAccepted{}:
      Bool.not(is_none)
    case M.ErrHashInvalid{}:
      Bool.not(is_none)

# =============================================================================
# 1. Signed Euclidean floor_div (Div) vs trunc_div (Quo) & Dp.next_price (1-6)
# =============================================================================

# LAW 1. Euclidean division identity for signed integers:
# floor_div(a, b) * b + floor_rem(a, b) == norm(a) for every positive divisor b.
law floor_div_euclidean_identity:
  for +s: M.Sign
  for +m: Nat
  for +bp: Nat
  {M.SInt.add(M.SInt.mul_nat(M.SInt.floor_div(M.SInt{s, m}, 1n+bp), 1n+bp), M.SInt{M.Pos{}, M.SInt.floor_rem(M.SInt{s, m}, 1n+bp)}) == M.SInt.norm(s, m) : M.SInt}

# LAW 2. Euclidean remainder bound: 0 <= floor_rem(a, b) < b for every signed a
# and positive divisor b (equivalently Wrap.abi_u256(a, b) < b).
law floor_rem_in_range:
  for +s: M.Sign
  for +m: Nat
  for +bp: Nat
  {Nat.is_lt(M.SInt.floor_rem(M.SInt{s, m}, 1n+bp), 1n+bp) == True{} : Bool}

# LAW 3. Strict divergence of Euclidean Div vs truncated Quo on negative
# dividends with non-zero remainder: floor_div(-m, b) == trunc_div(-m, b) - 1.
law floor_div_strictly_below_trunc_on_neg_rem:
  for +m: Nat
  for +bp: Nat
  for rem_nz: {Nat.is_gt(Nat.mod(m, 1n+bp), 0n) == True{} : Bool}
  {M.SInt.floor_div(M.SInt{M.Neg{}, m}, 1n+bp) == M.SInt.add(M.SInt.trunc_div(M.SInt{M.Neg{}, m}, 1n+bp), M.SInt{M.Neg{}, 1n}) : M.SInt}

# LAW 4. Exact agreement of floor_div and trunc_div whenever a >= 0 or b | |a|.
law floor_div_eq_trunc_when_nonneg_or_exact:
  for +s: M.Sign
  for +m: Nat
  for +bp: Nat
  for ok: {Bool.or(M.Sign.is_pos(s), Nat.is_eq(Nat.mod(m, 1n+bp), 0n)) == True{} : Bool}
  {M.SInt.floor_div(M.SInt{s, m}, 1n+bp) == M.SInt.trunc_div(M.SInt{s, m}, 1n+bp) : M.SInt}

# LAW 5. Dynamic Plasma negative-delta floor-step monotonicity: below target,
# lower utilization never yields a higher next price.
law dp_step_down_monotone:
  for +cur: Nat
  for +u1: Nat
  for +u2: Nat
  for +target: Nat
  for +scale: Nat
  for +pct: Nat
  for +dp: Nat
  for +u12: {Nat.is_le(u1, u2) == True{} : Bool}
  for +below: {Nat.is_lt(u2, target) == True{} : Bool}
  {Nat.is_le(M.Dp.next_price(cur, u1, target, scale, pct, 1n+dp), M.Dp.next_price(cur, u2, target, scale, pct, 1n+dp)) == True{} : Bool}

# LAW 6. Dynamic Plasma negative-delta exact step-down boundary: whenever
# used < target and cur sits strictly above both scale and the min_next clamp,
# Euclidean floor_div strictly reduces the price (next_price < cur) even when
# |(used - target) * cur| < target * denom (where trunc_div would stall).
law dp_step_down_strict_boundary:
  for +cur: Nat
  for +used: Nat
  for +target: Nat
  for +scale: Nat
  for +pct: Nat
  for +dp: Nat
  for +below: {Nat.is_lt(used, target) == True{} : Bool}
  for +above_scale: {Nat.is_lt(scale, cur) == True{} : Bool}
  for +above_min: {M.SInt.is_lt(M.Dp.min_next_sint(cur, pct), M.SInt{M.Pos{}, cur}) == True{} : Bool}
  {Nat.is_lt(M.Dp.next_price(cur, used, target, scale, pct, 1n+dp), cur) == True{} : Bool}

# =============================================================================
# 2. Modular wraparound (low_u64 / abi.U256) & PoW legacy boundary (7-10)
# =============================================================================

# LAW 7. Modular reduction range: wrap_mod(x, base) < base for every base > 0.
law wrap_mod_lt_base:
  for +x: Nat
  for +bp: Nat
  {Nat.is_lt(M.Wrap.mod(x, 1n+bp), 1n+bp) == True{} : Bool}

# LAW 8. Modular reduction idempotence: wrap_mod(wrap_mod(x, base), base) == wrap_mod(x, base).
law wrap_mod_idempotent:
  for +x: Nat
  for +bp: Nat
  {M.Wrap.mod(M.Wrap.mod(x, 1n+bp), 1n+bp) == M.Wrap.mod(x, 1n+bp) : Nat}

# LAW 9. Additive homomorphism modulo base:
# wrap_mod(x + y, base) == wrap_mod(wrap_mod(x, base) + wrap_mod(y, base), base).
law wrap_mod_add_hom:
  for +x: Nat
  for +y: Nat
  for +bp: Nat
  {M.Wrap.mod(Nat.add(x, y), 1n+bp) == M.Wrap.mod(Nat.add(M.Wrap.mod(x, 1n+bp), M.Wrap.mod(y, 1n+bp)), 1n+bp) : Nat}

# LAW 10. PR #346 legacy PoW target signed-int64 wraparound boundary:
# for space = 2 * half (half >= 2), diff == half wraps to signed -half,
# yielding legacy target (space + 2) mod space == 2.
law pow_legacy_wrap_boundary:
  for +hp: Nat
  {M.Pow.target_legacy(Nat.double(2n+hp), 2n+hp, 2n+hp) == 2n : Nat}

# =============================================================================
# 3. Bech32 5-to-8 bit conversion (convert_bits(5, 8, pad = true)) (11-13)
# =============================================================================

# LAW 11. Exact bit-stream conservation, byte-count formula ceil(5*n/8), and
# 8-bit output bounds for convert_bits(5, 8, pad = true) on every valid 5-bit stream.
law bech32_5to8_bitstream_conserved:
  for +xs: +List<Nat>
  for valid: {M.Bech32.all_lt(xs, 32n) == True{} : Bool}
  {bech32_conserved(xs, M.Bech32.convert_5to8(xs, True{})) == True{} : Bool}

# LAW 12. Zenon 20-byte Address Bech32 payload length invariant: with pad = true,
# valid 5-bit payloads decode to 20 bytes iff length is 31 or 32 characters
# (rejecting every shorter <= 30 or longer >= 33 payload).
law bech32_address_payload_len_exact:
  for +xs: +List<Nat>
  for valid: {M.Bech32.all_lt(xs, 32n) == True{} : Bool}
  {maybe_is_some(M.Bech32.decode_payload(xs, 20n)) == Bool.or(Nat.is_eq(M.List.len(xs), 31n), Nat.is_eq(M.List.len(xs), 32n)) : Bool}

# LAW 13. Zenon 10-byte ZTS Bech32 payload length invariant: with pad = true,
# valid 5-bit payloads decode to 10 bytes iff length is 15 or 16 characters
# (rejecting every shorter <= 14 or longer >= 17 payload).
law bech32_zts_payload_len_exact:
  for +xs: +List<Nat>
  for valid: {M.Bech32.all_lt(xs, 32n) == True{} : Bool}
  {maybe_is_some(M.Bech32.decode_payload(xs, 10n)) == Bool.or(Nat.is_eq(M.List.len(xs), 15n), Nat.is_eq(M.List.len(xs), 16n)) : Bool}

# =============================================================================
# 4. Zenon ABI Issue #269 cumulative dynamic-array aliasing DoS guard (14-15)
# =============================================================================

# LAW 14. Cumulative decoded budget invariant: whenever Abi.unpack_dyn accepts
# a list of dynamic elements (even with overlapping offsets), decoded equals
# the exact sum of element lengths and never exceeds total_len.
law abi_alias_budget_conserved_and_bounded:
  for +es: +List<M.DynElem>
  for +total_len: Nat
  for +word: Nat
  {alias_post_ok(M.Abi.unpack_dyn(es, total_len, word), es, total_len) == True{} : Bool}

# LAW 15. Pre-allocation over-budget refusal: any element claiming
# elem_len > total_len - decoded is immediately refused before allocation.
law abi_alias_step_exceeding_rem_refused:
  for +off: Nat
  for +len: Nat
  for +rest: +List<M.DynElem>
  for +total_len: Nat
  for +word: Nat
  for +decoded: Nat
  for +count: Nat
  for inv: {Nat.is_le(decoded, total_len) == True{} : Bool}
  for over: {Nat.is_gt(len, Nat.sub(total_len, decoded)) == True{} : Bool}
  {M.Abi.unpack_dyn_go(Con{M.DynElem{off, len}, rest}, total_len, word, decoded, count) == M.AliasRefused{} : M.AliasOut}

# =============================================================================
# 5. PR #339 canonical ABI repack & trailing-bytes error precedence (16-18)
# =============================================================================

# LAW 16. Post-DynamicPlasmaSpork classification on valid unpack (len > 4,
# len(repacked) <= len(data)): trailing bytes -> ErrTrailingBytes, equal-length
# non-canonical padding -> ErrHashInvalid, byte-identical canonical -> RepackAccepted.
law pr339_post_spork_classification:
  for +data: +List<Nat>
  for +repacked: +List<Nat>
  for long_data: {Nat.is_gt(M.List.len(data), 4n) == True{} : Bool}
  for le_len: {Nat.is_le(M.List.len(repacked), M.List.len(data)) == True{} : Bool}
  {M.Abi.check_repack(True{}, data, Some{repacked}) == Bool.pick(M.RepackOutcome, Nat.is_lt(M.List.len(repacked), M.List.len(data)), M.ErrTrailingBytes{}, Bool.pick(M.RepackOutcome, M.Bytes.is_eq(repacked, data), M.RepackAccepted{}, M.ErrHashInvalid{})) : M.RepackOutcome}

# LAW 17. Pre-DynamicPlasmaSpork precedence: BOTH trailing bytes and
# non-canonical padding yield ErrHashInvalid (never ErrTrailingBytes), while
# canonical calldata yields RepackAccepted.
law pr339_pre_spork_never_trailing:
  for +data: +List<Nat>
  for +repacked: +List<Nat>
  {M.Abi.check_repack(False{}, data, Some{repacked}) == Bool.pick(M.RepackOutcome, M.Bytes.is_eq(repacked, data), M.RepackAccepted{}, M.ErrHashInvalid{}) : M.RepackOutcome}

# LAW 18. Short calldata (len <= 4) or failed unpack (None) always defers to
# ValidateSendBlock and NEVER returns ErrTrailingBytes (and None always yields
# ErrValidateSend).
law pr339_failed_unpack_defers:
  for +dp_enforced: Bool
  for +data: +List<Nat>
  for +unpacked: Maybe<&2, +List<Nat>>
  for defer: {Bool.or(Nat.is_le(M.List.len(data), 4n), maybe_is_none(unpacked)) == True{} : Bool}
  {defer_outcome_ok(M.Abi.check_repack(dp_enforced, data, unpacked), maybe_is_none(unpacked)) == True{} : Bool}
