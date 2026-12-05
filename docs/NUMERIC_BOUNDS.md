# `docs/NUMERIC_BOUNDS.md` — Complete Big-Integer Width & Overflow Audit (`go-zenon` @ `175f3056` <-> `zenon-rs` v2)

- **Baseline Reference:** `go-zenon` (`dev`, commit `175f30560fa7347880f0c98cabb1ad27ba849f06`) & `zenon-rs` (`b2ffbd0`)
- **Mechanical Audit Scope:** Every `math/big.Int` arithmetic, bitwise-mask, and `.Uint64()` conversion site across the entire `go-zenon` production codebase (`git ls-files '*.go'`, excluding `*_test.go`, `tests/`, `test/`, `zenon/mock/`) — **`173` exact sites** — mapped 1:1 to their Rust counterparts across `zenon-common`, `zenon-abi`, `zenon-pow`, `zenon-pillar`, `zenon-chain`, `zenon-consensus`, `zenon-vm`, `zenon-genesis`, and `zenon-node`.
- **v2 Stack Arithmetic Primitive Family (`zenon-common/src/math/`):**
  - Single const-generic **`Uint<const N: usize>([u64; N])`** + **`Int<const N: usize> { neg: bool, mag: Uint<N> }`** backed by shared slice-based Knuth Algorithm D `div_rem` with explicit output width + `const` assertion (stable Rust 1.90 compatible).
  - Canonical aliases: **`U256 = Uint<4>`**, **`U512 = Uint<8>`**, **`U768 = Uint<12>`**, **`I256 = Int<4>`**, **`I512 = Int<8>`**.
  - **`WireInt`**: Stack-inline `U256` + `neg: bool` for 99.9999% of inputs, plus rare `OversizedBe { neg: bool, mag_be: Box<[u8]> }` ONLY for untrusted wire/JSON/genesis values exceeding `2^256 - 1` so `BigIntToBytes` never truncates `>= 2^256` and negative amounts (`"-100"`) survive parsing to trigger `VerifierError::AbAmountNegative`, `NomError::RlpNegativeAmount`, and `GenesisError::InvalidAmount`.

---

## 1. Mandatory Arithmetic & Overflow Governance Rules (B5)

1. **Euclidean Floor Division (`Div`) vs. Truncating Division (`Quo`):**
   - `Int<N>` **DOES NOT implement `std::ops::Div`**. Callers MUST call explicit `.floor_div()` (Go `(*big.Int).Div`, Euclidean $0 \le r < |b|$, flooring toward $-\infty$ for negative dividend & positive divisor) or `.trunc_div()` (Go `(*big.Int).Quo`, truncating toward `0`).
   - **Signed negative division sites (`Div != Quo`):**
     - `dp/dp.go:126-127` (`zenon-pow/src/dp.rs:209,211`) — and `:141` (`dp.rs:224`) if `max_price_change_percent > 100` — **MUST use `I512::floor_div`**. The numerator `(used_plasma - target_plasma) * current_price` is signed **129-bit** (`[-2^128 + 2^64, +2^128 - 2^65]`).
     - `pow/pow.go:119,154` (`zenon-pow/src/pow.rs:65,82`) — **MUST use `i128` `/` (`trunc_div`)** + magnitude-only `low_u64()` (`|x| mod 2^64`, ignoring sign per `common/bytes.go` / `zenon-common/src/bytes.rs:109-111`).
   - **All other `.Div`/`.Quo` sites** (`stake`, `liquidity`, `bridge`, `swap`, `pillars`, `sentinel`, `dp:134,182,213`, `pillar/worker_updater:90`, `consensus/points`, `pillar_delegation`, `rpc/embedded/plasma`) operate on non-negative consensus operands (`Uint<N>::div_rem` / `u128` `/`, plus `I512::trunc_div` in `pillar_delegation` to preserve Go `*big.Int` signed JSON wire parity).
2. **Wrapping Mod `2^256` Occurs ONLY at `abi::pack` (`U256(n)`):**
   - `LiquidityStakeMethod` (`liquidity.go:480` / `group_a/liquidity.rs:583`) multiplies `LIQUIDITY_STAKE_WEIGHTS[12] = 12` by `amount <= TOKEN_MAX_SUPPLY_BIG (2^255 - 1)` (`12 * amount`), reaching **259 bits (`> U256`)**! Similarly `StakeMethod` (`stake.go:29-30`) computes `(9 + units) * amount / 10`, reaching **257 bits** for `amount > 2^256 / 2.1`. In Go, `abi.U256(n)` (`vm/abi/numbers.go:45` / `zenon-abi/src/abi/numbers.rs:17-23`) silently masks `n & (2^256 - 1)` on ABI pack (`definition/liquidity.rs:368`). Therefore weighted amounts MUST compute in **`U512`** and reduce mod `2^256` **exclusively** inside `abi::pack` (`U256(n)`), preserving byte-for-byte Go parity (including negative `int256` two's-complement packing).
3. **`U768` (`Uint<12>`) Required for Extreme Adversarial `Liquidity` & `Stake` Reward Distribution:**
   - `liquidity.go:844-848` (`group_a/liquidity.rs:1020-1021`) multiplies `znn_reward`/`qsr_reward` (up to `~2^257` in adversarial tests) by `weight = duration_secs * weighted_amount` (`<= 86400 * (2^256 - 1)` = **273 bits**), yielding up to **530 bits** (`> U512`!). Likewise `stake.go:283-284` (`group_b/stake.rs:345`) reaches **529 bits**. On Alphanet (`ZNN < 2^64`), products are `~318–337` bits, but computing `(reward * weight) / total_cumulated` via shared **`U768` (`mul_div_u768`)** closes even extreme adversarial custom tests with zero overflow risk.
4. **Signed `i64` Addend in `AccountStore::add_chain_plasma` (`chain/account/plasma.go:31` / `zenon-chain/src/account/plasma.rs:24`):**
   - Stored value at `[0x03]||addr||[0x05]` is 32-byte big-endian unsigned (`U256`), while Go's addend is `big.NewInt(int64(add))` (signed `i64`). Compute wide signed sum `I512::from(stored) + I512::from(add as i64)` and serialize its unsigned magnitude (`mag.to_bytes32()`, matching Go `BigIntToBytes` ignoring sign).
5. **Genesis Validation via `WireInt` (`chain/genesis/shared_tests.go` / `zenon-genesis/src/check.rs`):**
   - `GenesisConfig` parses amounts into `Option<WireInt>`. `check_genesis` rejects `None`, negative (`WireInt::is_negative()`), and `> 2^256 - 1` (`WireInt::is_oversized()`), and checks fusion amounts in `U256` (`>= FUSE_MIN_AMOUNT` and `% COST_PER_FUSION_UNIT == 0`) and totals in `U512`.
6. **Hard-Error Rule for Unexpected Intermediate Overflow:**
   - Outside `abi::pack` (`mod 2^256`) and explicit Go `.Uint64()` low-64-bit conversions documented below (`pow.go`, `dp.go:152,186,332`, `pillar/worker_updater.go:94,97`, `vm/plasma.go:68,100,129`, `rpc/embedded/plasma.go:436,465`), **NO arithmetic site may silently wrap**. Any unexpected overflow past the proven `Uint<N>`/`Int<N>` bound MUST return **`ExecError::VmRunPanic` / hard error** (NEVER `ExecError::Revert` — converting an internal overflow to a status-2 revert would silently fork!).
7. **Known Reachability vs. Unconstrained Boundary (`dp/dp.go:152`):**
   - `dp::next_resource_price` (`dp.go:152` / `dp.rs:235`) applies Go `nextPriceBig.Uint64()` (`low_u64()` wrap) *after* clamping `>= MinResourcePrice`. On valid chains, `valid_price` + `MAX_FUSION/POW_PLASMA` (`210B`) caps affordable prices at `~2e10 << 2^64`, so wrap is unreachable in consensus; v2 retains exact `low_u64()` at the final return to match Go on arbitrary unit inputs (B11).

---

## 2. Complete Site-by-Site Numeric Bounds Table (All `173` Go Sites + Exact Rust Counterparts)


### 2.1 `common` & `vm/abi` (15 Sites)

| # | Go File:Line | Rust File:Line | Operation | Operand Sources & Bounds | Proven Max Width | Overflow / Wrap Semantics | Chosen v2 Type |
|---:|---|---|---|---|---|---|---|
| 1 | `common/math.go:22` | `zenon-common/src/math.rs:21` | `Exp(2, 255)` | Const `2^255` | 256b unsigned | Exact const | `U256` (`1 << 255`) |
| 2 | `common/math.go:23` | `zenon-common/src/math.rs:23` | `Sub(2^255, 1)` | Const `TOKEN_MAX_SUPPLY = 2^255 - 1` | 255b unsigned | Exact const | `U256` |
| 3 | `common/math.go:24` | `zenon-common/src/math.rs:25` | `Exp(2, 256)` | Const `2^256` | 257b unsigned | Exact const | `U512` (`1 << 256`) |
| 4 | `common/math.go:25` | `zenon-common/src/math.rs:27` | `Sub(2^256, 1)` | Const `U256::MAX = 2^256 - 1` | 256b unsigned | Exact const | `U256::MAX` |
| 5 | `common/types/pillar_delegation.go:32` | `zenon-common/src/types/pillar_delegation.rs:172` | `pdd.Weight += oth.Weight` | Sum of pillar weights across `<= 288` ticks (`<= 2^256-1` each; signed JSON `*big.Int` wire parity) | 265b (`I512`) | Checked `I512::checked_add` (hard error on overflow) | `I512` |
| 6 | `common/types/pillar_delegation.go:38` | `zenon-common/src/types/pillar_delegation.rs:181` | `cAmount += amount` | Sum of delegator balance across `<= 288` ticks (`<= 2^256-1` each) | 265b (`I512`) | Checked `I512::checked_add` (hard error on overflow) | `I512` |
| 7 | `common/types/pillar_delegation.go:46` | `zenon-common/src/types/pillar_delegation.rs:196` | `pdd.Weight / count` | `I512` / `count (1..=288)` (non-negative in consensus; signed `I512` wire parity) | 265b -> 256b | Exact `I512::trunc_div` (`Quo`, matches Go `(*big.Int).Quo`) | `I512` |
| 8 | `common/types/pillar_delegation.go:48` | `zenon-common/src/types/pillar_delegation.rs:202` | `amount / count` | `I512` / `count (1..=288)` (non-negative in consensus; signed `I512` wire parity) | 265b -> 256b | Exact `I512::trunc_div` (`Quo`, matches Go `(*big.Int).Quo`) | `I512` |
| 9 | `vm/abi/numbers.go:45` | `zenon-abi/src/abi/numbers.rs:17-23` | `n & (2^256 - 1)` (`U256(n)`) | Arbitrary `I512` (incl. negative `int256`, `12 * amount` 259b) | 512b signed -> 256b | **INTENTIONAL WRAP `mod 2^256`** (sole ABI wrap site!) | `I512 -> [u8; 32]` |
| 10 | `vm/abi/unpack.go:208` | `zenon-abi/src/abi/unpack.rs:206` | `bigOffsetEnd += 32` | Untrusted 32B ABI offset (`0..2^256-1`) + `32` | 257b unsigned | Checked `U256::checked_add` -> `ErrOffsetOverflow` | `U256` |
| 11 | `vm/abi/unpack.go:220` | `zenon-abi/src/abi/unpack.rs:215` | `offsetEnd = int(bigOffsetEnd.Uint64())` | Guarded `<= len(output)` and `BitLen <= 63` | 63b unsigned | Guarded cast to `usize` (never truncates) | `U256 -> usize` |
| 12 | `vm/abi/unpack.go:226` | `zenon-abi/src/abi/unpack.rs:219` | `totalSize += bigOffsetEnd` | `0 + offsetEnd (<= 2^63-1)` | 63b unsigned | Checked `U256::checked_add` | `U256` |
| 13 | `vm/abi/unpack.go:227` | `zenon-abi/src/abi/unpack.rs:220` | `totalSize += lengthBig` | `offsetEnd (<= 2^63-1)` + untrusted 32B length (`<= 2^256-1`) | 257b unsigned | Checked `U256::checked_add` -> `ErrLengthOverflow` | `U256` |
| 14 | `vm/abi/unpack.go:235` | `zenon-abi/src/abi/unpack.rs:222` | `start = int(bigOffsetEnd.Uint64())` | Guarded `totalSize <= len(output)` & `BitLen <= 63` | 63b unsigned | Guarded cast to `usize` | `U256 -> usize` |
| 15 | `vm/abi/unpack.go:236` | `zenon-abi/src/abi/unpack.rs:223` | `length = int(lengthBig.Uint64())` | Guarded `totalSize <= len(output)` & `BitLen <= 63` | 63b unsigned | Guarded cast to `usize` | `U256 -> usize` |

### 2.2 `pow`, `dp` & `pillar` (47 Sites)

| # | Go File:Line | Rust File:Line | Operation | Operand Sources & Bounds | Proven Max Width | Overflow / Wrap Semantics | Chosen v2 Type |
|---:|---|---|---|---|---|---|---|
| 16 | `dp/dp.go:124` | `zenon-pow/src/dp.rs:208` | `num = usedPlasma - targetPlasma` | `used, target: u64` | 65b signed | Exact signed sub in `I512` | `I512` |
| 17 | `dp/dp.go:125` | `zenon-pow/src/dp.rs:208` | `num = (used - target) * currentPrice` | `[-2^64+1, 2^64-1] * [0, 2^64-1]` | **129b signed** (`[-2^128+2^64, 2^128-2^65]`) | Exact signed mul in `I512` (overflows `i128`!) | `I512` |
| 18 | `dp/dp.go:126` | `zenon-pow/src/dp.rs:209` | `num = num.Div(targetPlasma)` | Signed 129b / positive `targetPlasma: u64` (`>= 1`) | 129b signed | **MUST use `I512::floor_div` (`Div` toward `-inf`)!** | `I512` |
| 19 | `dp/dp.go:127` | `zenon-pow/src/dp.rs:211` | `change = num.Div(priceChangeDenominator)` | Signed `<= 65b` / positive `u8` (`>= 1`) | 65b signed | **MUST use `I512::floor_div` (`Div` toward `-inf`)!** | `I512` |
| 20 | `dp/dp.go:129` | `zenon-pow/src/dp.rs:213` | `nextPriceBig = currentPrice + change` | `u64` + signed `I512` | 129b signed | Exact signed add in `I512` | `I512` |
| 21 | `dp/dp.go:133` | `zenon-pow/src/dp.rs:216` | `maxNextPrice = cur * (pct + 100)` | `cur: u64`, `pct + 100 in 100..=355` | 73b unsigned | Exact in `I512` | `I512` |
| 22 | `dp/dp.go:134` | `zenon-pow/src/dp.rs:217` | `maxNextPrice /= 100` | Non-negative 73b / `100` | 73b unsigned | Exact `I512::floor_div` | `I512` |
| 23 | `dp/dp.go:140` | `zenon-pow/src/dp.rs:223` | `minNextPrice = cur * (100 - pct)` | `cur: u64`, `100 - pct in -155..=100` | 73b signed | Exact signed mul in `I512` | `I512` |
| 24 | `dp/dp.go:141` | `zenon-pow/src/dp.rs:224` | `minNextPrice /= 100` | Signed 73b / `100` (negative if `pct > 100`) | 73b signed | **MUST use `I512::floor_div`** (negative when `pct > 100`) | `I512` |
| 25 | `dp/dp.go:152` | `zenon-pow/src/dp.rs:235` | `return nextPriceBig.Uint64()` | Clamped `>= MinResourcePrice (1000)`; `~2e10` on valid chains | 73b -> 64b | Exact Go `low_u64()` wrap at return (unreachable on valid chain, preserved for B11 parity) | `I512 -> u64` |
| 26 | `dp/dp.go:174` | `zenon-pow/src/dp.rs:258` | `f = fusedPlasma * workPrice` | `u64 * u64` | 128b unsigned | Exact in `U256` | `U256` |
| 27 | `dp/dp.go:178` | `zenon-pow/src/dp.rs:262` | `p = powPlasma * fusionPrice` | `u64 * u64` | 128b unsigned | Exact in `U256` | `U256` |
| 28 | `dp/dp.go:181` | `zenon-pow/src/dp.rs:268` | `fusedBase = f * basePlasma` | `128b * 64b` | 192b unsigned | Exact in `U256` (`< 2^192 < 2^256`) | `U256` |
| 29 | `dp/dp.go:182` | `zenon-pow/src/dp.rs:270` | `fusedBase /= (f + p)` | `192b / 129b` (`f + p > 0` guarded) | 192b -> 64b unsigned | Exact unsigned `U256::div_rem`; result `<= basePlasma` | `U256` |
| 30 | `dp/dp.go:182` | `zenon-pow/src/dp.rs:269` | `f + p` | `128b + 128b` | 129b unsigned | Exact in `U256` | `U256` |
| 31 | `dp/dp.go:184` | `zenon-pow/src/dp.rs:273` | `powBase = basePlasma - fusedBase` | `fusedBase <= basePlasma <= u64::MAX` | 64b unsigned | Exact non-negative sub in `U256` | `U256` |
| 32 | `dp/dp.go:186` | `zenon-pow/src/dp.rs:276` | `fusedBasePlasma.Uint64()` | Proven `<= basePlasma <= u64::MAX` | 64b unsigned | Exact `low_u64()` (cannot overflow) | `U256 -> u64` |
| 33 | `dp/dp.go:186` | `zenon-pow/src/dp.rs:276` | `powBasePlasma.Uint64()` | Proven `<= basePlasma <= u64::MAX` | 64b unsigned | Exact `low_u64()` (cannot overflow) | `U256 -> u64` |
| 34 | `dp/dp.go:209` | `zenon-pow/src/dp.rs:306` | `floor = AccountBlockBasePlasma * fusionPrice` | `21000 * u64` | 79b unsigned | Exact in `U256` | `U256` |
| 35 | `dp/dp.go:213` | `zenon-pow/src/dp.rs:307` | `floor /= PriceScaleFactor (1000)` | `79b / 1000` | 69b unsigned | Exact unsigned div in `U256` | `U256` |
| 36 | `dp/dp.go:214` | `zenon-pow/src/dp.rs:308` | `floor *= workPrice` | `69b * 64b` | 133b unsigned | Exact in `U256` | `U256` |
| 37 | `dp/dp.go:215` | `zenon-pow/src/dp.rs:309` | `floor *= block.BasePlasma` | `133b * 64b` | 197b unsigned | Exact in `U256` (no overflow for any `u64` inputs) | `U256` |
| 38 | `dp/dp.go:218` | `zenon-pow/src/dp.rs:312` | `value *= AccountBlockBasePlasma (21000)` | `129b * 15b` | 144b unsigned | Exact in `U256` | `U256` |
| 39 | `dp/dp.go:228` | `zenon-pow/src/dp.rs:319` | `fused*workPrice + pow*fusionPrice` | `128b + 128b` | 129b unsigned | Exact in `U256` | `U256` |
| 40 | `dp/dp.go:229` | `zenon-pow/src/dp.rs:318` | `block.FusedPlasma * dp.workPrice` | `u64 * u64` | 128b unsigned | Exact in `U256` | `U256` |
| 41 | `dp/dp.go:230` | `zenon-pow/src/dp.rs:319` | `DifficultyToPlasma(diff) * dp.fusionPrice` | `u64 * u64` | 128b unsigned | Exact in `U256` | `U256` |
| 42 | `dp/dp.go:236` | `zenon-pow/src/dp.rs:328` | `aRatio = aValue * b.BasePlasma` | `129b * 64b` | 193b unsigned | Exact in `U256` | `U256` |
| 43 | `dp/dp.go:239` | `zenon-pow/src/dp.rs:329` | `bRatio = bValue * a.BasePlasma` | `129b * 64b` | 193b unsigned | Exact in `U256` | `U256` |
| 44 | `dp/dp.go:332` | `zenon-pow/src/dp.rs:388` | `amount.Uint64() / CostPerFusionUnit` | Guarded immediately before by `amount >= MAX_FUSED_AMOUNT_FOR_ACCOUNT (10^16 < 2^54)` | 54b unsigned | Guarded `< 2^54`; `.low_u64()` cannot wrap | `U256 -> u64` |
| 45 | `pillar/worker_updater.go:88` | `zenon-pillar/src/worker_updater.rs:90` | `floor = basePlasma * fusionPrice` | `u64 * u64` | 128b unsigned | Exact in `u128` (`<= (2^64-1)^2`) | `u128` |
| 46 | `pillar/worker_updater.go:89` | `zenon-pillar/src/worker_updater.rs:91` | `floor += PriceScaleFactor - 1 (999)` | `(2^64-1)^2 + 999 = 2^128 - 2^65 + 1000 < u128::MAX` | 128b unsigned | Proven zero overflow in `u128` for all `u64` inputs! | `u128` |
| 47 | `pillar/worker_updater.go:90` | `zenon-pillar/src/worker_updater.rs:92` | `floor /= PriceScaleFactor (1000)` | `128b / 1000` (`<= 2^118.1`) | 119b unsigned | Exact `u128` div | `u128` |
| 48 | `pillar/worker_updater.go:92` | `zenon-pillar/src/worker_updater.rs:94` | `withHeadroom = floor * 2` | `<= 2^119.1 < u128::MAX` | 120b unsigned | Proven zero overflow in `u128` | `u128` |
| 49 | `pillar/worker_updater.go:94` | `zenon-pillar/src/worker_updater.rs:96` | `return withHeadroom.Uint64()` | Guarded `withHeadroom <= availablePlasma (u64)` | 64b unsigned | Guarded `<= u64::MAX`; exact cast | `u128 -> u64` |
| 50 | `pillar/worker_updater.go:97` | `zenon-pillar/src/worker_updater.rs:99` | `return floor.Uint64()` | Guarded `floor <= availablePlasma (u64)` | 64b unsigned | Guarded `<= u64::MAX`; exact cast | `u128 -> u64` |
| 51 | `pow/pow.go:118` | `zenon-pow/src/pow.rs:64` | `x = 2^64` | Const `1u128 << 64` | 65b unsigned | Exact in `u128` | `u128` |
| 52 | `pow/pow.go:119` | `zenon-pow/src/pow.rs:65` | `y = 2^64 / difficulty` | `difficulty: u64` (`>= 1`) | 65b unsigned | Unsigned truncating div (`Quo`) | `u128` |
| 53 | `pow/pow.go:120` | `zenon-pow/src/pow.rs:66` | `x = 2^64 - y` | `y in 0..=2^64` | 65b unsigned | Exact `2^64 - y` in `u128` | `u128` |
| 54 | `pow/pow.go:121` | `zenon-pow/src/pow.rs:67` | `return x.Uint64()` | `x in 0..=2^64` (`2^64` wraps to `0` if `diff > 2^64`) | 65b -> 64b | Exact `x as u64` (`low_u64()`) | `u128 -> u64` |
| 55 | `pow/pow.go:138` | `zenon-pow/src/pow.rs:64` | `x = 2^64` (`getTargetByDifficulty`) | Const `1u128 << 64` | 65b unsigned | Exact in `u128` | `u128` |
| 56 | `pow/pow.go:141` | `zenon-pow/src/pow.rs:65` | `y = 2^64 / uint64(difficulty)` | `difficulty: u64` (`== 0` guarded -> `[0;8]`) | 65b unsigned | Unsigned `Quo` (PR #346 post-spork) | `u128` |
| 57 | `pow/pow.go:142` | `zenon-pow/src/pow.rs:66` | `x = 2^64 - y` | `y in 1..=2^64` | 65b unsigned | Exact `u128` sub (`0..=2^64-1`) | `u128` |
| 58 | `pow/pow.go:144` | `zenon-pow/src/pow.rs:67` | `PutUint64(target, x.Uint64())` | `x in 0..=2^64-1` | 64b unsigned | Exact `x as u64` | `u128 -> u64` |
| 59 | `pow/pow.go:153` | `zenon-pow/src/pow.rs:81` | `x = 2^64` (`getTargetByDifficultyLegacy`) | Const `1i128 << 64` | 66b signed | Exact in `i128` | `i128` |
| 60 | `pow/pow.go:154` | `zenon-pow/src/pow.rs:82` | `y = 2^64 / int64(difficulty)` | `int64(difficulty)` negative for `difficulty >= 2^63` | 66b signed | **MUST use `i128` `/` (`trunc_div`)!** | `i128` |
| 61 | `pow/pow.go:155` | `zenon-pow/src/pow.rs:83` | `x = 2^64 - y` | `y` in `[-2^64, +2^64]` -> `x` in `[0, 2^65]` | 66b signed | Exact `i128` sub | `i128` |
| 62 | `pow/pow.go:157` | `zenon-pow/src/pow.rs:85` | `PutUint64(target, x.Uint64())` | Go `(*big.Int).Uint64()` takes magnitude low 64b (`2^63->2`, `2^64-2->2^63`, `2^64-1->0`) | 66b -> 64b | Exact `x.unsigned_abs() as u64` (`low_u64()`) | `i128 -> u64` |

### 2.3 `vm/plasma`, `vm/vm_context`, `chain`, `consensus` & `rpc` (32 Sites)

| # | Go File:Line | Rust File:Line | Operation | Operand Sources & Bounds | Proven Max Width | Overflow / Wrap Semantics | Chosen v2 Type |
|---:|---|---|---|---|---|---|---|
| 63 | `chain/account/plasma.go:31` | `zenon-chain/src/account/plasma.rs:24` | `plasma.Add(plasma, int64(add))` | Stored 32B unsigned `U256` + signed `add as i64` | 258b signed | Compute `I512::from(stored) + I512::from(add as i64)`; store magnitude `to_bytes32()` (Go `BigIntToBytes` ignores sign) | `I512 -> U256` |
| 64 | `chain/genesis/account_block.go:137` | `zenon-genesis/src/account_block.rs:239` | `amount += entry.Amount` | Sum of genesis fusion amounts (`<= QSR supply`) | 272b unsigned | Accumulate in `U512` (validated `U256` entries) | `U512` |
| 65 | `chain/genesis/shared_tests.go:122` | `zenon-genesis/src/check.rs:22` | `maxUint256 = (1 << 256) - 1` | Const `U256::MAX` | 256b unsigned | Exact const (`WireInt::is_oversized()`) | `U256::MAX` |
| 66 | `chain/genesis/shared_tests.go:122` | `zenon-genesis/src/check.rs:22` | `1 << 256` (for `maxUint256`) | Const `2^256` | 257b unsigned | Exact const (`U256::MAX` boundary via `WireInt`) | `WireInt` / `U256` |
| 67 | `chain/genesis/shared_tests.go:167` | `zenon-genesis/src/check.rs:190` | `fusion.Amount % costPerFusionUnit` | Validated `U256` (`0 <= x <= U256::MAX`) `% 10^8` | 256b unsigned | Reject `None`/neg/oversized on `WireInt`, then `U256::div_rem` | `WireInt -> U256` |
| 68 | `chain/genesis/shared_tests.go:274` | `zenon-genesis/src/check.rs:349` | `totalAmount += fusion.Amount` | Sum of genesis plasma fusions (`<= N * U256::MAX`) | 272b unsigned | Accumulate in `U512` | `U512` |
| 69 | `chain/genesis/shared_tests.go:306` | `zenon-genesis/src/check.rs:400` | `totalAmount += el.Amount` | Sum of genesis pillar balances | 272b unsigned | Accumulate in `U512` | `U512` |
| 70 | `chain/genesis/shared_tests.go:326` | `zenon-genesis/src/check.rs:431` | `total += amount` | Sum of genesis token balances vs `TotalSupply` | 272b unsigned | Accumulate in `U512` | `U512` |
| 71 | `chain/momentum/embedded.go:101` | `zenon-chain/src/momentum/embedded.rs:99` | `totalBalance += balance` | Sum of delegator ZNN balances (`<= ZNN supply` on Alphanet; adversarial multi-supply in tests) | 256b+ unsigned | Accumulate in `U512` (zero overflow risk) | `U512` |
| 72 | `consensus/points.go:274` | `zenon-consensus/src/points.rs:300` | `p.Weight /= bigRate` | Summed weight (`<= 288 * U256::MAX`) / `numPresent (1..=288)` | 265b -> 256b unsigned | Exact unsigned div (`U512 -> U256`) | `U512 -> U256` |
| 73 | `consensus/points.go:275` | `zenon-consensus/src/points.rs:301` | `result.TotalWeight += p.Weight` | Sum of active pillar weights (`<= ZNN supply`) | 265b unsigned | Checked add in `U512` | `U512` |
| 74 | `consensus/points.go:409` | `zenon-consensus/src/points.rs:435` | `point.TotalWeight += delegation.Weight` | Sum across pillars in tick | 265b unsigned | Checked add in `U512` | `U512` |
| 75 | `consensus/points.go:414` | `zenon-consensus/src/points.rs:439` | `pillar.Weight += delegation.Weight` | Sum across ticks | 265b unsigned | Checked add in `U512` | `U512` |
| 76 | `consensus/storage/point.go:38` | `zenon-consensus/src/storage/point.rs:67` | `detail.Weight += c.Weight` | Merge weights across `<= 288` periods | 265b unsigned | Checked add in `U512` | `U512` |
| 77 | `consensus/storage/point.go:136` | `zenon-consensus/src/storage/point.rs:217` | `p.TotalWeight += left.TotalWeight` | LeftAppend weights across `<= 288` periods | 265b unsigned | Checked add in `U512` | `U512` |
| 78 | `rpc/api/embedded/plasma.go:430` | `zenon-node/src/rpc/api/embedded/plasma.rs:367` | `basePlasma * NextFusionPrice` | `u64 * u64` | 128b unsigned | Exact in `u128` | `u128` |
| 79 | `rpc/api/embedded/plasma.go:431` | `zenon-node/src/rpc/api/embedded/plasma.rs:368` | `+= PriceScaleFactor - 1 (999)` | `(2^64-1)^2 + 999 < u128::MAX` | 128b unsigned | Proven zero overflow in `u128` | `u128` |
| 80 | `rpc/api/embedded/plasma.go:432` | `zenon-node/src/rpc/api/embedded/plasma.rs:368` | `/= PriceScaleFactor (1000)` | `128b / 1000` | 119b unsigned | Exact `u128` div | `u128` |
| 81 | `rpc/api/embedded/plasma.go:436` | `zenon-node/src/rpc/api/embedded/plasma.rs:369` | `requiredFusedPlasmaBig.Uint64()` | RPC estimate (`~10^10 << 2^64` on valid chain) | 119b -> 64b | Exact `as u64` (`low_u64()`, matches Go `Uint64()`) | `u128 -> u64` |
| 82 | `rpc/api/embedded/plasma.go:457` | `zenon-node/src/rpc/api/embedded/plasma.rs:391` | `requiredWorkPlasma * NextWorkPrice` | `u64 * u64` | 128b unsigned | Exact in `u128` | `u128` |
| 83 | `rpc/api/embedded/plasma.go:458` | `zenon-node/src/rpc/api/embedded/plasma.rs:392` | `+= PriceScaleFactor - 1 (999)` | `(2^64-1)^2 + 999 < u128::MAX` | 128b unsigned | Proven zero overflow in `u128` | `u128` |
| 84 | `rpc/api/embedded/plasma.go:459` | `zenon-node/src/rpc/api/embedded/plasma.rs:392` | `/= PriceScaleFactor (1000)` | `128b / 1000` | 119b unsigned | Exact `u128` div | `u128` |
| 85 | `rpc/api/embedded/plasma.go:465` | `zenon-node/src/rpc/api/embedded/plasma.rs:394` | `priceScaledWorkPlasma.Uint64()` | RPC estimate (`~10^10 << 2^64` on valid chain) | 119b -> 64b | Exact `as u64` (`low_u64()`, matches Go `Uint64()`) | `u128 -> u64` |
| 86 | `vm/plasma.go:68` | `zenon-pow/src/dp.rs:448` | `amount.Uint64() / CostPerFusionUnit` (pre-DP) | Guarded `>= 5000 * 10^8 (< 2^40)` | 40b unsigned | Guarded `< 2^40`; `.low_u64()` cannot wrap | `U256 -> u64` |
| 87 | `vm/plasma.go:92` | `zenon-vm/src/plasma.rs:57` | `answer = fusedPlasma + committed` | `fusedPlasma <= 210B`, `committed: U256` (32B) | 257b signed | Exact in `I512` | `I512` |
| 88 | `vm/plasma.go:93` | `zenon-vm/src/plasma.rs:58` | `answer -= uncommitted` | `I512 - U256` (may be `< 0` -> returns Err) | 258b signed | Exact in `I512`; `< 0` -> Err | `I512` |
| 89 | `vm/plasma.go:100` | `zenon-vm/src/plasma.rs:64` | `return answer.Uint64()` | Guarded `0 <= answer <= MaxPlasma (210B)` | 38b unsigned | Guarded `<= cap`; exact `low_u64()` | `I512 -> u64` |
| 90 | `vm/plasma.go:121` | `zenon-vm/src/plasma.rs:77` | `answer = fusedPlasma + committed` (V2) | `fusedPlasma <= 210B`, `committed: U256` (32B) | 257b signed | Exact in `I512` | `I512` |
| 91 | `vm/plasma.go:122` | `zenon-vm/src/plasma.rs:78` | `answer -= uncommitted` (V2) | `I512 - U256` (may be `< 0` -> returns Err) | 258b signed | Exact in `I512`; `< 0` -> Err | `I512` |
| 92 | `vm/plasma.go:129` | `zenon-vm/src/plasma.rs:84` | `return answer.Uint64()` (V2) | Guarded `0 <= answer <= MaxFusionPlasma (210B)` | 38b unsigned | Guarded `<= cap`; exact `low_u64()` | `I512 -> u64` |
| 93 | `vm/vm_context/balance.go:13` | `zenon-vm/src/vm_context/balance.rs:13` | `b.Add(b, amount)` (`AddBalance`) | Stored balance (`<= U256`) + transfer amount (`<= TOKEN_MAX_SUPPLY = 2^255-1`) | 257b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` if `> U256::MAX` (never wraps, never Revert) | `U256` |
| 94 | `vm/vm_context/balance.go:20` | `zenon-vm/src/vm_context/balance.rs:20` | `b.Sub(b, amount)` (`SubBalance`) | Stored balance (`U256`) - transfer amount (`U256`) | 256b unsigned / underflow | `U256::checked_sub` -> `ExecError::VmRunPanic` on underflow (preserves Go `panic("negative balance")` under `Supervisor`!) | `U256` |

### 2.4 `vm/embedded/definition` & `vm/embedded/implementation` (79 Sites)

| # | Go File:Line | Rust File:Line | Operation | Operand Sources & Bounds | Proven Max Width | Overflow / Wrap Semantics | Chosen v2 Type |
|---:|---|---|---|---|---|---|---|
| 95 | `vm/embedded/definition/liquidity.go:592` | `zenon-abi/src/definition/liquidity.rs:505` | `total += stakeEntry.Amount` | Sum of address's liquidity stakes (`<= U256` each) | 272b unsigned | Accumulate in `U512` | `U512` |
| 96 | `vm/embedded/definition/liquidity.go:593` | `zenon-abi/src/definition/liquidity.rs:506` | `weighted += stakeEntry.WeightedAmount` | Sum of address's weighted stakes (`<= U256` each) | 272b unsigned | Accumulate in `U512` | `U512` |
| 97 | `vm/embedded/definition/plasma.go:228` | `zenon-abi/src/definition/plasma.rs:190` | `fusedAmount += fusionInfo.Amount` | Sum of owner's active fusions (`<= QSR supply`) | 272b unsigned | Accumulate in `U512` | `U512` |
| 98 | `vm/embedded/definition/stake.go:195` | `zenon-abi/src/definition/stake.rs:199` | `total += stakeInfo.Amount` | Sum of address's ZNN stakes (`<= ZNN supply`) | 272b unsigned | Accumulate in `U512` | `U512` |
| 99 | `vm/embedded/definition/stake.go:196` | `zenon-abi/src/definition/stake.rs:200` | `weighted += stakeInfo.WeightedAmount` | Sum of address's weighted stakes | 272b unsigned | Accumulate in `U512` | `U512` |
| 100 | `vm/embedded/implementation/accelerator.go:65` | `zenon-vm/src/embedded/implementation/group_a/accelerator.rs:89` | `znnFunds -= phase.ZnnFundsNeeded` | Project ZNN cap (`<= 5000 ZNN < 2^40`) minus phase ZNN (can go negative in Go, tested `== 0`) | 257b signed | Signed `I512` sub (exact Go behavior if sum > project) | `I512` |
| 101 | `vm/embedded/implementation/accelerator.go:66` | `zenon-vm/src/embedded/implementation/group_a/accelerator.rs:90` | `qsrFunds -= phase.QsrFundsNeeded` | Project QSR cap (`<= 50000 QSR < 2^43`) minus phase QSR (can go negative in Go) | 257b signed | Signed `I512` sub | `I512` |
| 102 | `vm/embedded/implementation/accelerator.go:84` | `zenon-vm/src/embedded/implementation/group_a/accelerator.rs:106` | `znnPhaseFunds += phase.ZnnFundsNeeded` | Sum of phase ZNN funds (`<= 5000 ZNN`) | 257b unsigned | `U512` checked add | `U512` |
| 103 | `vm/embedded/implementation/accelerator.go:99` | `zenon-vm/src/embedded/implementation/group_a/accelerator.rs:122` | `qsrPhaseFunds += phase.QsrFundsNeeded` | Sum of phase QSR funds (`<= 50000 QSR`) | 257b unsigned | `U512` checked add | `U512` |
| 104 | `vm/embedded/implementation/accelerator.go:531` | `zenon-vm/src/embedded/implementation/group_a/accelerator.rs:588` | `znnBalance -= phase.ZnnFundsNeeded` | Guarded `znnBalance >= phase.ZnnFundsNeeded` immediately prior | 256b unsigned | `U256::checked_sub` | `U256` |
| 105 | `vm/embedded/implementation/accelerator.go:534` | `zenon-vm/src/embedded/implementation/group_a/accelerator.rs:591` | `qsrBalance -= phase.QsrFundsNeeded` | Guarded `qsrBalance >= phase.QsrFundsNeeded` immediately prior | 256b unsigned | `U256::checked_sub` | `U256` |
| 106 | `vm/embedded/implementation/bridge.go:295` | `zenon-vm/src/embedded/implementation/group_a/bridge.rs:920` | `amount * feePercentage` | `amount <= 2^255-1`, `feePercentage <= 10000` (14b) | **269b unsigned** | Exact in `U512` | `U512` |
| 107 | `vm/embedded/implementation/bridge.go:296` | `zenon-vm/src/embedded/implementation/group_a/bridge.rs:921` | `request.Fee = (amount * feePct) / 10000` | `269b / 10000` -> `<= amount <= 2^255-1` | 269b -> 255b unsigned | Exact unsigned `U512::div_rem` -> fits `U256` | `U512 -> U256` |
| 108 | `vm/embedded/implementation/bridge.go:305` | `zenon-vm/src/embedded/implementation/group_a/bridge.rs:938` | `AccumulatedFee += request.Fee` | Accumulated fees (`<= total token supply`) | 256b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` on overflow | `U256` |
| 109 | `vm/embedded/implementation/bridge.go:315` | `zenon-vm/src/embedded/implementation/group_a/bridge.rs:947` | `request.Amount - request.Fee` | Proven `request.Fee <= request.Amount` (`feePct <= 10000`) | 255b unsigned | `U256::checked_sub` | `U256` |
| 110 | `vm/embedded/implementation/bridge.go:373` | `zenon-vm/src/embedded/implementation/group_a/bridge.rs:721` | `amount - request.Fee` (`GetWrapTokenRequestMessage`) | Proven `request.Fee <= amount` | 255b unsigned | `U256::checked_sub` | `U256` |
| 111 | `vm/embedded/implementation/common.go:127` | `zenon-vm/src/embedded/implementation/common.rs:141` | `deposit.Znn += reward.Znn` | Stored `U256` deposit + epoch reward | 256b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` on overflow | `U256` |
| 112 | `vm/embedded/implementation/common.go:128` | `zenon-vm/src/embedded/implementation/common.rs:142` | `deposit.Qsr += reward.Qsr` | Stored `U256` deposit + epoch reward | 256b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` on overflow | `U256` |
| 113 | `vm/embedded/implementation/common.go:133` | `zenon-vm/src/embedded/implementation/common.rs:150` | `hisDeposit.Znn += reward.Znn` | Epoch history `U256` + reward | 256b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` on overflow | `U256` |
| 114 | `vm/embedded/implementation/common.go:134` | `zenon-vm/src/embedded/implementation/common.rs:151` | `hisDeposit.Qsr += reward.Qsr` | Epoch history `U256` + reward | 256b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` on overflow | `U256` |
| 115 | `vm/embedded/implementation/common.go:228` | `zenon-vm/src/embedded/implementation/common.rs:263` | `qsrDeposit.Qsr -= requiredAmount` | Guarded `qsrDeposit.Qsr >= requiredAmount` prior | 256b unsigned | `U256::checked_sub` | `U256` |
| 116 | `vm/embedded/implementation/common.go:281` | `zenon-vm/src/embedded/implementation/common.rs:313` | `qsrDeposit.Qsr += sendBlock.Amount` | Stored QSR deposit + sent QSR (`<= QSR supply`) | 256b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` on overflow | `U256` |
| 117 | `vm/embedded/implementation/liquidity.go:480` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:583` | `weighted = weightFactor * amount` | `weightFactor in 1..=12` (4b), `amount <= 2^255-1` | **259b unsigned (`> U256`!)** | Compute in **`U512`**; **wraps mod `2^256` ONLY at `abi::pack` (`definition/liquidity.rs:368`)!** | **`U512`** (wrap at `abi::pack`) |
| 118 | `vm/embedded/implementation/liquidity.go:717` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:861` | `duration * info.WeightedAmount` | `duration <= 86400` (17b), `WeightedAmount: U256` | **273b unsigned** | Exact in `U512` | `U512` |
| 119 | `vm/embedded/implementation/liquidity.go:765` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:909` | `totalZnnAmount += liquidityInfo.ZnnReward` | Base epoch emission + additional reward (`<= U256`) | 257b unsigned | Exact in `U512` | `U512` |
| 120 | `vm/embedded/implementation/liquidity.go:778` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:926` | `totalQsrAmount += liquidityInfo.QsrReward` | Base epoch emission + additional reward (`<= U256`) | 257b unsigned | Exact in `U512` | `U512` |
| 121 | `vm/embedded/implementation/liquidity.go:803` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:970` | `totalZnn * token.ZnnPercentage` | `totalZnn <= 2^257`, `pct: u32` | **289b unsigned** | Exact in `U512` | `U512` |
| 122 | `vm/embedded/implementation/liquidity.go:804` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:970` | `znnReward /= 10000` | `289b / 10000` | 276b unsigned | Exact unsigned `U512::div_rem` | `U512` |
| 123 | `vm/embedded/implementation/liquidity.go:806` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:972` | `totalQsr * token.QsrPercentage` | `totalQsr <= 2^257`, `pct: u32` | **289b unsigned** | Exact in `U512` | `U512` |
| 124 | `vm/embedded/implementation/liquidity.go:807` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:972` | `qsrReward /= 10000` | `289b / 10000` | 276b unsigned | Exact unsigned `U512::div_rem` | `U512` |
| 125 | `vm/embedded/implementation/liquidity.go:821` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:994` | `currentCumulatedStake += weightedLiquidityStake` | Sum of `M` weights of `<= 273b` each | ~293b unsigned | Exact in `U512` | `U512` |
| 126 | `vm/embedded/implementation/liquidity.go:844` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1020` | `znnAmount = znnReward * weight` | `znnReward <= 2^257`, `weight <= 2^273` -> **up to 530b (`> U512`!)** | **530b unsigned** (`~337b` Alphanet) | **MUST use `U768` (`Uint<12>`)** (closes extreme adversarial tests!) | **`U768`** |
| 127 | `vm/embedded/implementation/liquidity.go:845` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1020` | `znnAmount /= totalCumulatedStake` | `530b / totalCumulatedStake` (`weight <= totalCumulatedStake`) | 530b -> 257b unsigned | **`U768::div_rem`** -> result `<= znnReward` fits `U512`/`U256` | **`U768 -> U512`** |
| 128 | `vm/embedded/implementation/liquidity.go:847` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1021` | `qsrAmount = qsrReward * weight` | `qsrReward <= 2^257`, `weight <= 2^273` -> **up to 530b (`> U512`!)** | **530b unsigned** (`~337b` Alphanet) | **MUST use `U768` (`Uint<12>`)** | **`U768`** |
| 129 | `vm/embedded/implementation/liquidity.go:848` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1021` | `qsrAmount /= totalCumulatedStake` | `530b / totalCumulatedStake` | 530b -> 257b unsigned | **`U768::div_rem`** -> result `<= qsrReward` fits `U512`/`U256` | **`U768 -> U512`** |
| 130 | `vm/embedded/implementation/liquidity.go:856` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1033` | `totalZnnFunds += znnAmount` | Sum of per-staker ZNN rewards (`<= znnReward`) | 257b unsigned | `U512` checked add (guarded `<= znnReward`) | `U512` |
| 131 | `vm/embedded/implementation/liquidity.go:857` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1034` | `totalQsrFunds += qsrAmount` | Sum of per-staker QSR rewards (`<= qsrReward`) | 257b unsigned | `U512` checked add (guarded `<= qsrReward`) | `U512` |
| 132 | `vm/embedded/implementation/liquidity.go:868` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1057` | `znnReward -= totalZnnFunds` | Remainder after `totalZnnFunds > znnReward` guard | 257b unsigned | `U512::checked_sub` -> `U256` | `U512 -> U256` |
| 133 | `vm/embedded/implementation/liquidity.go:883` | `zenon-vm/src/embedded/implementation/group_a/liquidity.rs:1081` | `qsrReward -= totalQsrFunds` | Remainder after `totalQsrFunds > qsrReward` guard | 257b unsigned | `U512::checked_sub` -> `U256` | `U512 -> U256` |
| 134 | `vm/embedded/implementation/pillars.go:122` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:210` | `10k QSR * numPillars` | `10^12 * usize (< 2^32)` | 72b unsigned | Exact in `U256` | `U256` |
| 135 | `vm/embedded/implementation/pillars.go:123` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:211` | `+= 150k QSR` | `72b + 150000*10^8` | 73b unsigned | Exact in `U256` | `U256` |
| 136 | `vm/embedded/implementation/pillars.go:556` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:579` | `giveBlockRewardPct * reward.BlockReward` | `<= 100` (7b) * `<= U256` | 263b unsigned | Exact in `U512` | `U512` |
| 137 | `vm/embedded/implementation/pillars.go:557` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:580` | `toGiveN += tmp` | `0 + 263b` | 263b unsigned | Exact in `U512` | `U512` |
| 138 | `vm/embedded/implementation/pillars.go:560` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:583` | `giveDelegateRewardPct * reward.DelegationReward` | `<= 100` (7b) * `<= U256` | 263b unsigned | Exact in `U512` | `U512` |
| 139 | `vm/embedded/implementation/pillars.go:561` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:584` | `toGiveN += tmp` | `263b + 263b` | 264b unsigned | Exact in `U512` | `U512` |
| 140 | `vm/embedded/implementation/pillars.go:563` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:586` | `toGiveN /= 100` | `264b / 100` -> `<= reward.TotalReward` | 264b -> 256b unsigned | Exact unsigned `U512::div_rem` -> fits `U256` | `U512 -> U256` |
| 141 | `vm/embedded/implementation/pillars.go:569` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:589` | `reward.TotalReward - toGiveN` | Proven `toGiveN <= TotalReward` (`pct <= 100`) | 256b unsigned | `U256::checked_sub` | `U256` |
| 142 | `vm/embedded/implementation/pillars.go:589` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:618` | `backersAmount += amount` | Sum of backer ZNN balances (`<= ZNN supply`) | 265b unsigned | Exact in `U512` | `U512` |
| 143 | `vm/embedded/implementation/pillars.go:610` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:643` | `toBacker = toBackers * amount` | `U256 * U256` | **512b unsigned** | Exact `U256::widening_mul` -> `U512` | `U512` |
| 144 | `vm/embedded/implementation/pillars.go:611` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:643` | `toBacker /= backersAmount` | `512b / backersAmount` (`amount <= backersAmount`) | 512b -> 256b unsigned | Exact unsigned `U512::div_rem` -> fits `U256` | `U512 -> U256` |
| 145 | `vm/embedded/implementation/pillars.go:677` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:709` | `delReward *= blockNum` | `delPerBlock (~40b) * blockNum (32b)` | 72b unsigned | Exact in `U512` | `U512` |
| 146 | `vm/embedded/implementation/pillars.go:678` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:710` | `delReward *= selfDetail.Weight` | `72b * U256` | 328b unsigned | Exact in `U512` | `U512` |
| 147 | `vm/embedded/implementation/pillars.go:680` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:711` | `delReward *= totalExpectedBlocks` | `328b * 64b` (epoch blocks `< 2^20`, general `u64`) | **392b unsigned** (448b worst-case test) | Exact in `U512` | `U512` |
| 148 | `vm/embedded/implementation/pillars.go:682` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:712` | `delReward /= expectedBlocks` | `392b / expectedBlocks (>= 1)` | 392b unsigned | Exact unsigned `U512::div_rem` | `U512` |
| 149 | `vm/embedded/implementation/pillars.go:683` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:713` | `delReward /= detail.TotalWeight` | `392b / TotalWeight` (`selfDetail.Weight <= TotalWeight`) | 392b -> 256b unsigned | Exact unsigned `U512::div_rem` -> fits `U256` | `U512 -> U256` |
| 150 | `vm/embedded/implementation/pillars.go:688` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:716` | `blockReward = blockPerBlock * blockNum` | `~40b * 32b` | 72b unsigned | Exact in `U256` | `U256` |
| 151 | `vm/embedded/implementation/pillars.go:690` | `zenon-vm/src/embedded/implementation/group_b/pillars.rs:718` | `TotalReward = BlockReward + DelegationReward` | `72b + <= 256b` | 257b unsigned | `U256::checked_add` (fits `U256` on all valid emissions) | `U256` |
| 152 | `vm/embedded/implementation/plasma.go:51` | `zenon-vm/src/embedded/implementation/group_b/plasma.rs:79` | `block.Amount % CostPerFusionUnit (10^8)` | `block.Amount: U256` | 256b unsigned | Exact `U256::div_rem` | `U256` |
| 153 | `vm/embedded/implementation/plasma.go:88` | `zenon-vm/src/embedded/implementation/group_b/plasma.rs:111` | `fused.Amount += sendBlock.Amount` | Stored fused QSR + sent QSR (`<= QSR supply`) | 256b unsigned | `U256::checked_add` -> `ExecError::VmRunPanic` on overflow | `U256` |
| 154 | `vm/embedded/implementation/plasma.go:157` | `zenon-vm/src/embedded/implementation/group_b/plasma.rs:200` | `fused.Amount -= fusionInfo.Amount` | Stored fused QSR >= canceled fusion amount | 256b unsigned | `U256::checked_sub` -> `ExecError::VmRunPanic` on underflow | `U256` |
| 155 | `vm/embedded/implementation/sentinel.go:266` | `zenon-vm/src/embedded/implementation/group_b/sentinel.rs:381` | `cumulatedSentinel += weight` | Sum of `{0, 1}` over active sentinels (`<= N`) | 64b unsigned | Exact in `U256` (or `u64`) | `U256` |
| 156 | `vm/embedded/implementation/sentinel.go:286` | `zenon-vm/src/embedded/implementation/group_b/sentinel.rs:407` | `znnReward * weight` | `znnReward <= U256`, `weight in {0, 1}` | 256b unsigned | Exact in `U512` (or `U256` since `weight <= 1`) | `U512` |
| 157 | `vm/embedded/implementation/sentinel.go:287` | `zenon-vm/src/embedded/implementation/group_b/sentinel.rs:407` | `znnReward /= cumulatedSentinel` | `256b / cumulatedSentinel (>= 1)` | 256b unsigned | Exact unsigned `U512::div_rem` -> `U256` | `U512 -> U256` |
| 158 | `vm/embedded/implementation/sentinel.go:289` | `zenon-vm/src/embedded/implementation/group_b/sentinel.rs:408` | `qsrReward * weight` | `qsrReward <= U256`, `weight in {0, 1}` | 256b unsigned | Exact in `U512` | `U512` |
| 159 | `vm/embedded/implementation/sentinel.go:290` | `zenon-vm/src/embedded/implementation/group_b/sentinel.rs:408` | `qsrReward /= cumulatedSentinel` | `256b / cumulatedSentinel (>= 1)` | 256b unsigned | Exact unsigned `U512::div_rem` -> `U256` | `U512 -> U256` |
| 160 | `vm/embedded/implementation/stake.go:29` | `zenon-vm/src/embedded/implementation/group_b/stake.rs:37` | `weighted = (9 + units) * amount` | `9 + units in 10..=21` (5b), `amount <= 2^255-1` | **260b unsigned** | Exact in `U512` | `U512` |
| 161 | `vm/embedded/implementation/stake.go:30` | `zenon-vm/src/embedded/implementation/group_b/stake.rs:38` | `weighted /= 10` | `260b / 10` (`2.1 * 2^255` can reach **257b** in adversarial test!) | **257b unsigned** | Keep in `U512`; **wraps mod `2^256` ONLY at `abi::pack`** if `amount > 2^256/2.1` | `U512` (wrap at `abi::pack`) |
| 162 | `vm/embedded/implementation/stake.go:246` | `zenon-vm/src/embedded/implementation/group_b/stake.rs:291` | `duration * info.WeightedAmount` | `duration <= 86400` (17b), `WeightedAmount: U256` | **273b unsigned** | Exact in `U512` | `U512` |
| 163 | `vm/embedded/implementation/stake.go:258` | `zenon-vm/src/embedded/implementation/group_b/stake.rs:307` | `cumulatedStake += getWeightedStake(...)` | Sum of `M` weights of `<= 273b` each | ~293b unsigned | Exact in `U512` | `U512` |
| 164 | `vm/embedded/implementation/stake.go:283` | `zenon-vm/src/embedded/implementation/group_b/stake.rs:345` | `reward = totalAmount * getWeightedStake(...)` | `totalAmount <= U256` (`~45b` Alphanet), `weighted <= 2^273` -> **up to 529b!** | **529b unsigned** (`~318b` Alphanet) | **MUST use `U768` (`Uint<12>`)** (shared `mul_div_u768` with `liquidity.rs:1020`) | **`U768`** |
| 165 | `vm/embedded/implementation/stake.go:284` | `zenon-vm/src/embedded/implementation/group_b/stake.rs:345` | `reward /= cumulatedStake` | `529b / cumulatedStake` (`weighted <= cumulatedStake`) | 529b -> 256b unsigned | **`U768::div_rem`** -> result `<= totalAmount` fits `U256` | **`U768 -> U256`** |
| 166 | `vm/embedded/implementation/swap.go:41` | `zenon-vm/src/embedded/implementation/group_a/swap.rs:251` | `deposit.Znn * percentageToGive` | `deposit.Znn <= U256`, `pct in 0..=100` (7b) | **263b unsigned** | Exact in `U512` | `U512` |
| 167 | `vm/embedded/implementation/swap.go:42` | `zenon-vm/src/embedded/implementation/group_a/swap.rs:251` | `deposit.Znn /= 100` | `263b / 100` -> `<= deposit.Znn` | 263b -> 256b unsigned | Exact unsigned `U512::div_rem` -> `U256` | `U512 -> U256` |
| 168 | `vm/embedded/implementation/swap.go:43` | `zenon-vm/src/embedded/implementation/group_a/swap.rs:252` | `deposit.Qsr * percentageToGive` | `deposit.Qsr <= U256`, `pct in 0..=100` (7b) | **263b unsigned** | Exact in `U512` | `U512` |
| 169 | `vm/embedded/implementation/swap.go:44` | `zenon-vm/src/embedded/implementation/group_a/swap.rs:252` | `deposit.Qsr /= 100` | `263b / 100` -> `<= deposit.Qsr` | 263b -> 256b unsigned | Exact unsigned `U512::div_rem` -> `U256` | `U512 -> U256` |
| 170 | `vm/embedded/implementation/token.go:239` | `zenon-vm/src/embedded/implementation/group_a/token.rs:343` | `tokenInfo.MaxSupply - tokenInfo.TotalSupply` | `TotalSupply <= MaxSupply <= 2^255-1` | 255b unsigned | `U256::checked_sub` | `U256` |
| 171 | `vm/embedded/implementation/token.go:256` | `zenon-vm/src/embedded/implementation/group_a/token.rs:357` | `tokenInfo.TotalSupply += param.Amount` | Guarded `TotalSupply + Amount <= MaxSupply <= 2^255-1` | 255b unsigned | `U256::checked_add` | `U256` |
| 172 | `vm/embedded/implementation/token.go:336` | `zenon-vm/src/embedded/implementation/group_a/token.rs:442` | `tokenInfo.MaxSupply -= sendBlock.Amount` | Burn amount `<= TotalSupply <= MaxSupply <= 2^255-1` | 255b unsigned | `U256::checked_sub` | `U256` |
| 173 | `vm/embedded/implementation/token.go:338` | `zenon-vm/src/embedded/implementation/group_a/token.rs:444` | `tokenInfo.TotalSupply -= sendBlock.Amount` | Burn amount `<= TotalSupply <= 2^255-1` | 255b unsigned | `U256::checked_sub` | `U256` |

*(Filtered non-`big.Int` method matches from raw Go scan: `binary.{Big,Little}Endian.Uint64`, `time.Time.{Add,Sub}` including `rpc/api/embedded/consensus_cache.go:107`, `sync.WaitGroup.Add`, `account_pool.go:457,461` `manager.Add`, and `BasePlasma.Add` at `dp/dp.go:192` & `verifier/momentum.go:373`.)*

---

## 3. Summary of Proven Type Assignments

| v2 Type | Limb Layout | Site Count | Primary Consumers | Key Invariant |
|---|---|---:|---|---|
| **`u128` / `i128`** | Native stack | 26 | `zenon-pow::pow` (PR #346 unsigned & legacy `i64` target), `zenon-pillar::worker_updater`, `rpc/embedded/plasma` | `i128` `/` (`trunc_div`) + magnitude `low_u64()` for legacy PoW; `(2^64-1)^2 + 999 < u128::MAX` proven overflow-free for `worker_updater` & `rpc/plasma` |
| **`U256`** (`Uint<4>`) | `[u64; 4]` (32B) | 56 | Balances, supplies, fusion/burn/mint, `dp::{ComputeBasePlasma, ValidPrice, HigherPrice}`, `pillar` QSR cost, `abi::unpack` bounds | `checked_add`/`checked_sub` (`ExecError::VmRunPanic` on overflow; zero silent wrap) |
| **`I512`** (`Int<8>`) | `bool + [u64; 8]` | 20 | `dp::next_resource_price` (129b signed!), `vm::available_plasma`, `account::add_chain_plasma`, `abi::pack` (`U256(n)`), `accelerator::check_received_funds` | Explicit `.floor_div()` vs `.trunc_div()` (`std::ops::Div` intentionally absent!) |
| **`U512`** (`Uint<8>`) | `[u64; 8]` (64B) | 63 | `Bridge.Wrap` fee, `Swap.ApplyDecay`, `Stake`/`Liquidity` weighted amounts (`12 * amount`!), `Pillar` 4-way reward & backer split, `Consensus` 288-tick sums, `Genesis` & RPC list sums | Wraps mod `2^256` **only** at `abi::pack` (`U256(n)`) |
| **`U768`** (`Uint<12>`) | `[u64; 12]` (96B) | 6 | `Liquidity` (`liquidity.rs:1020-1021`) & `Stake` (`stake.rs:345`) `mul_div` (`reward * duration * weighted / cumulated`) | Closes up to 530-bit adversarial test products without `BigInt` |
| **`WireInt`** | Inline `U256` + `neg` + rare `Box<[u8]>` | 2 (+ wire boundaries) | `AccountBlock.amount`, `GenesisConfig` JSON amounts (`shared_tests.go:122,167`) | Preserves negative (`AbAmountNegative`, `RlpNegativeAmount`) and `>= 2^256` (`BigIntToBytes` non-truncation, `CheckGenesis` rejection) |

