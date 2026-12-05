import Base
import ./arith_abi.bend as M

# One witness per arith_abi mutant in mutants.py: a single case of a named law,
# computed directly on arith_abi.bend (without importing LAWS.bend or PROOF.bend).
# Every witness must print True on the model and False with its mutant applied.

# Readings, as in LAWS.bend
# -------------------------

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

# Computed equality helpers
# -------------------------

def same_bool(+a: Bool, +b: Bool) -> Bool:
  match a b:
    case True{} True{}:
      True{}
    case False{} False{}:
      True{}
    case True{} False{}:
      False{}
    case False{} True{}:
      False{}

def same_sign(+a: M.Sign, +b: M.Sign) -> Bool:
  match a b:
    case M.Pos{} M.Pos{}:
      True{}
    case M.Neg{} M.Neg{}:
      True{}
    case M.Pos{} M.Neg{}:
      False{}
    case M.Neg{} M.Pos{}:
      False{}

def same_sint(+a: M.SInt, +b: M.SInt) -> Bool:
  match a b:
    case M.SInt{sa, ma} M.SInt{sb, mb}:
      Bool.and(same_sign(sa, sb), Nat.is_eq(ma, mb))

def same_repack(+a: M.RepackOutcome, +b: M.RepackOutcome) -> Bool:
  match a b:
    case M.RepackAccepted{} M.RepackAccepted{}:
      True{}
    case M.ErrTrailingBytes{} M.ErrTrailingBytes{}:
      True{}
    case M.ErrHashInvalid{} M.ErrHashInvalid{}:
      True{}
    case M.ErrValidateSend{} M.ErrValidateSend{}:
      True{}
    case _ _:
      False{}

# Witness inputs
# --------------

def zeros(+n: Nat) -> +List<Nat>:
  match n:
    case 0n:
      Nil{}
    case 1n+np:
      Con{0n, zeros(np)}

def aliased_elems() -> +List<M.DynElem>:
  [M.DynElem{0n, 64n}, M.DynElem{0n, 64n}]

def canon_data() -> +List<Nat>:
  [1n, 2n, 3n, 4n, 5n]

def trailing_data() -> +List<Nat>:
  [1n, 2n, 3n, 4n, 5n, 0n]

def noncanon_data() -> +List<Nat>:
  [1n, 2n, 3n, 4n, 9n]

# Witnesses (12 total — one per arith_abi mutant in mutants.py)
# -------------------------------------------------------------

# LAW 3 at m = 7, bp = 2 (divisor 3): floor_div(-7, 3) == trunc_div(-7, 3) - 1 == -3.
def floor_div_uses_trunc() -> Bool:
  same_sint(M.SInt.floor_div(M.SInt{M.Neg{}, 7n}, 3n), M.SInt.add(M.SInt.trunc_div(M.SInt{M.Neg{}, 7n}, 3n), M.SInt{M.Neg{}, 1n}))

# LAW 1 at s = Neg, m = 7, bp = 2: (-3)*3 + 2 == -7.
def floor_rem_uses_raw_mod() -> Bool:
  same_sint(M.SInt.add(M.SInt.mul_nat(M.SInt.floor_div(M.SInt{M.Neg{}, 7n}, 3n), 3n), M.SInt{M.Pos{}, M.SInt.floor_rem(M.SInt{M.Neg{}, 7n}, 3n)}), M.SInt.norm(M.Neg{}, 7n))

# LAW 6 at cur=20, used=9, target=10, scale=10, pct=50, denom=20: next_price = 19 < 20.
def dp_next_price_uses_quo() -> Bool:
  Nat.is_lt(M.Dp.next_price(20n, 9n, 10n, 10n, 50n, 20n), 20n)

# LAW 7 at x = 17, base = 16: wrap_mod(17, 16) = 1 < 16.
def wrap_mod_drops_reduce() -> Bool:
  Nat.is_lt(M.Wrap.mod(17n, 16n), 16n)

# LAW 10 at hp = 6 (half = 8, space = 16): target_legacy(16, 8, 8) == 2.
def pow_legacy_uses_unsigned() -> Bool:
  Nat.is_eq(M.Pow.target_legacy(Nat.double(8n), 8n, 8n), 2n)

# LAW 12 on 31-char all-zero Bech32 address payload: pad=True produces 20 bytes.
def bech32_pad_false() -> Bool:
  +xs = zeros(31n)
  same_bool(maybe_is_some(M.Bech32.decode_payload(xs, 20n)), Bool.or(Nat.is_eq(M.List.len(xs), 31n), Nat.is_eq(M.List.len(xs), 32n)))

# LAW 11 on [1n]: 5 bits (00001) padded right with 3 zeros -> byte 8 == 1 * 2^3.
def bech32_final_pad_no_shift() -> Bool:
  bech32_conserved([1n], M.Bech32.convert_5to8([1n], True{}))

# LAW 14 on aliased [DynElem{0, 64}, DynElem{0, 64}] in total_len = 96, word = 32.
def abi_alias_ignores_decoded() -> Bool:
  alias_post_ok(M.Abi.unpack_dyn(aliased_elems(), 96n, 32n), aliased_elems(), 96n)

# LAW 14 on single [DynElem{0, 32}] in total_len = 64, word = 32: decoded must equal 32.
def abi_alias_drops_accumulate() -> Bool:
  alias_post_ok(M.Abi.unpack_dyn([M.DynElem{0n, 32n}], 64n, 32n), [M.DynElem{0n, 32n}], 64n)

# LAW 17 pre-spork trailing bytes -> ErrHashInvalid (never ErrTrailingBytes).
def pr339_trailing_before_spork() -> Bool:
  same_repack(M.Abi.check_repack(False{}, trailing_data(), Some{canon_data()}), Bool.pick(M.RepackOutcome, M.Bytes.is_eq(canon_data(), trailing_data()), M.RepackAccepted{}, M.ErrHashInvalid{}))

# LAW 16 post-spork equal-length non-canonical padding -> ErrHashInvalid (not ErrTrailingBytes).
def pr339_noncanon_returns_trailing() -> Bool:
  same_repack(M.Abi.check_repack(True{}, noncanon_data(), Some{canon_data()}), Bool.pick(M.RepackOutcome, Nat.is_lt(M.List.len(canon_data()), M.List.len(noncanon_data())), M.ErrTrailingBytes{}, Bool.pick(M.RepackOutcome, M.Bytes.is_eq(canon_data(), noncanon_data()), M.RepackAccepted{}, M.ErrHashInvalid{})))

# LAW 18 post-spork failed unpack (None) -> defers to ValidateSendBlock (ErrValidateSend, never ErrTrailingBytes).
def pr339_failed_unpack_trailing() -> Bool:
  defer_outcome_ok(M.Abi.check_repack(True{}, canon_data(), None{}), maybe_is_none(None{}))

def main() -> IO(Unit):
  do IO<Unit>:
    IO.print("floor-div-uses-trunc " ++ Bool.show(floor_div_uses_trunc()))
    IO.print("floor-rem-uses-raw-mod " ++ Bool.show(floor_rem_uses_raw_mod()))
    IO.print("dp-next-price-uses-quo " ++ Bool.show(dp_next_price_uses_quo()))
    IO.print("wrap-mod-drops-reduce " ++ Bool.show(wrap_mod_drops_reduce()))
    IO.print("pow-legacy-uses-unsigned " ++ Bool.show(pow_legacy_uses_unsigned()))
    IO.print("bech32-pad-false " ++ Bool.show(bech32_pad_false()))
    IO.print("bech32-final-pad-no-shift " ++ Bool.show(bech32_final_pad_no_shift()))
    IO.print("abi-alias-ignores-decoded " ++ Bool.show(abi_alias_ignores_decoded()))
    IO.print("abi-alias-drops-accumulate " ++ Bool.show(abi_alias_drops_accumulate()))
    IO.print("pr339-trailing-before-spork " ++ Bool.show(pr339_trailing_before_spork()))
    IO.print("pr339-noncanon-returns-trailing " ++ Bool.show(pr339_noncanon_returns_trailing()))
    IO.print("pr339-failed-unpack-trailing " ++ Bool.show(pr339_failed_unpack_trailing()))
