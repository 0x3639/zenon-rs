# Pre-Phase-0 Baseline Manifest & Falsifiable Performance Pass-Lines (`zenon-rs` v2)

> **Purpose (Commit 0 — B4, B7, B8, C3, C5):** Freeze reproducible pre-Phase-0 baseline artifacts, mainnet tip-scale storage telemetry, and apples-to-apples performance measurements on the reference Apple Silicon host for both `go-zenon/dev` (`175f3056`) and `zenon-rs` v1 (`b2ffbd0`) **before** Phase 0–6 refactoring breaks v1 `znnd`, and define concrete, falsifiable Tier 1 / Tier 2a / Tier 2b / Tier 3 pass-line floors and stretch targets governing [`docs/ARCHITECTURE_UPGRADE_PLAN.md`](ARCHITECTURE_UPGRADE_PLAN.md).

---

## 1. Host, Toolchain, and Reference Commit Metadata

| Field | Exact Value |
|---|---|
| **Capture Date (UTC)** | `2026-12-03` |
| **CPU Model** | `Apple M5 Max` (`arm64` / Apple Silicon) |
| **CPU Cores** | `18` logical/physical (`6` Performance + `12` Efficiency) |
| **System Memory** | `48 GiB` (`51,539,607,552` bytes) |
| **Operating System** | `macOS 26.5.1` (`Build 25F80`, `darwin/arm64`) |
| **Rust Compiler** | `rustc 1.100.1 (20ddd0171 2026-11-25)` / `cargo 1.100.1 (3acc79c0c 2026-11-05)` |
| **Go Compiler** | `go1.27.1 darwin/arm64` (`go-zenon` module targets `go 1.26.0`) |
| **`zenon-rs` v1 Commit** | `b2ffbd0e4f0dfd245a5bda66f4148db26de825c2` (branch `refactor/v2-architecture` base) |
| **`go-zenon` Reference Commit** | `175f30560fa7347880f0c98cabb1ad27ba849f06` (`dev`, read-only via `$GO_ZENON_DIR`) |
| **Mainnet LevelDB Source (Read-Only)** | `$MAINNET_NOM_DIR` (`10 GiB` on disk, tip height `14,506,513`, opened strictly with `opt.Options{ReadOnly: true}`; pre/post directory, `CURRENT`, and `LOCK` mtimes verified bit-for-bit unchanged: `1793966855` / `1793966493` / `1792856350`) |
| **Rust Benchmark Profile** | `--release` (`opt-level = 3`, `lto = false`, `codegen-units = 16`) |
| **Go Benchmark Flags** | `go test -bench=. -benchmem -benchtime=300ms` (Tier 1); `go run ./cmd/replay-go -batch 100` (Tier 2) |

---

## 2. Deterministic Baseline Artifact Manifest

All reproducible benchmark and archive generator sources are committed under `tools/v1-baseline/` (`tools/v1-baseline/go-bench/` and `tools/v1-baseline/rust-bench/`). Generated binary archives, traces, census JSON, and raw benchmark logs live untracked under `test/.scratch/v1-baseline/` (ignored by `.gitignore`).

| Artifact Path (under `test/.scratch/v1-baseline/`) | Format | Height Range | Momentums / Post-Genesis Blocks | Genesis / Start Hash -> Tip Hash | Byte Size | SHA-256 Checksum |
|---|---|---|---|---|---:|---|
| `alphanet_archive.bin` | `ZNNA0001` | `1..=30,000` (replay `2..=30,000`) | `30,000` moms (`5,859` non-empty) / `16,278` blocks (`28` in `2..=10,001`; `16,250` in `10,002..=30,000`; `3.47` epochs) | `9e204601d1b7b1427fe12bc82622e610d8a6ad43c40abf020eb66e538bb8eeb0` -> `c38cb76d72335bfeb88efc838fb753bb0b4a1327b3a7aefca4654e52361317e5` | `16,906,940` (`16.12 MiB`) | `752dad83b0c9cdb3ec0ac19dbe7b875a59303a1882ec2df76cfcba8854eb00e4` |
| `dense_stress_archive.bin` | `ZNNA0001` | `1..=1,001` (replay `2..=1,001`) | `1,001` moms (`1,000` post-genesis) / `10,019` blocks (steady avg `10.02` blk/mom, min `10`, max `14`; `8` user + `2` embedded `Plasma.Fuse`/`Stake.Stake` per mom) | `0385d849ee33b94c8783288c148e3ae741c2ecec98b08b3f59d6bcc219168fe5` -> `aed06d33ecda1589dfb8c411e0fdcb9c24a70fa2a72381a179a27fad33c46e31` | `4,968,711` (`4.74 MiB`) | `9df956827bfede3ef9edbc904779c48eaf9de15f4d1799081b3e427b38f66188` |
| `kv_trace_alphanet.bin` | `ZNKV0001` | `100,001..=110,000` + `14,496,514..=14,506,513` | `20,000` real mainnet `0x66` `Patch.Dump()` records (`16,223,541` patch bytes, avg `811.2 B`/patch) | Populated early era + tip era (`h = 14,506,513` tip `92727a7487fb3d50f2c78b38c95744f28a4626e7ea74fd9e732de4e161ed6e21`) | `16,463,557` (`15.70 MiB`) | `b88ec71626976dac590531eb610b219a1309a828c7716434a347ffd47c23a145` |
| `kv_stats_mainnet.json` | JSON | Full DB at `h = 14,506,513` | `85,563,762` total keys (`20.89 GiB` uncompressed) | Genesis `9e204601...` -> Tip `92727a74...` | `11,362` (`11.1 KiB`) | `6af319473bd597e39dcdc37e7e8a802bd1321c7c2ea17527d68280e39990c952` |

### Binary Format Specifications & Regeneration Commands

- **`ZNNA0001` (Momentum Archive):** `40`-byte header (`magic = b"ZNNA0001"`, LE `u64 start_height`, `end_height`, `momentum_count`, `total_blocks`), followed by `momentum_count` records of `(LE u32 mom_proto_len, MomentumProto bytes, LE u32 num_blocks, [LE u32 blk_proto_len, AccountBlockProto bytes] * num_blocks)`. Height `1` stores `num_blocks = 0` so replay harnesses verify `items[0].momentum.hash == genesis.hash` and replay `items[1..]` (`2..=end_height`) from built-in genesis (`alphanet_archive.bin`: Alphanet `ChainIdentifier = 1`; `dense_stress_archive.bin`: mock `ChainIdentifier = 100`).
- **`ZNKV0001` (Mainnet KV Patch Trace):** `16`-byte header (`magic = b"ZNKV0001"`, LE `u64 record_count`), followed by `record_count` records of `(LE u64 height, LE u32 patch_len, goleveldb.Batch.Dump() bytes)` copied verbatim from `0x66 || be_u64(height)` of `$MAINNET_NOM_DIR`.

**Exact Regeneration & Re-Run Commands (Clean Clone Portable):**
```sh
# Prerequisites:
#   export GO_ZENON_DIR=/path/to/go-zenon              # dev @ 175f30560fa7347880f0c98cabb1ad27ba849f06
#   export MAINNET_NOM_DIR=/path/to/mainnet/nom        # read-only go-zenon mainnet nom LevelDB
#   export ZENON_BASELINE_DIR=test/.scratch/v1-baseline # default output directory

# 1. Extract Alphanet archive (1..=30,000), KV trace (20,000 patches), and full tip-scale DB census (STRICTLY READ-ONLY)
./tools/v1-baseline/go-bench/run.sh extract-mainnet -- -db "$MAINNET_NOM_DIR" -archive-end 30000

# 2. Generate dense 10-block/momentum stress archive (mock genesis, 1,000 post-genesis momentums)
#    Note: freeze dense_stress_archive.bin once generated because Go account-pool map iteration can vary
#    block order in Momentum.Content across fresh generations; replaying the frozen artifact is 100% deterministic.
./tools/v1-baseline/go-bench/run.sh gen-dense -- -count 1000

# 3. Run Go Tier 1 micro-benchmarks and Tier 2a/2b offline replay + DB micro-benchmarks
./tools/v1-baseline/go-bench/run.sh tier1
./tools/v1-baseline/go-bench/run.sh tier2 -- -batch 100

# 4. Run Rust v1 (--release) Tier 1 micro-benchmarks and Tier 2a/2b offline replay + DB micro-benchmarks
#    Note: CARGO_TARGET_DIR stays under test/.scratch/ so tools/v1-baseline/rust-bench/ stays clean.
CARGO_TARGET_DIR=test/.scratch/v1-baseline/rust-bench/target \
  cargo run --locked --release --manifest-path tools/v1-baseline/rust-bench/Cargo.toml -- --data-dir "$ZENON_BASELINE_DIR"
```

---

## 3. Real Alphanet Tip-Scale Storage Census (`h = 14,506,513`, B4 + C5)

Full single-pass read-only LevelDB scan (`DontFillCache: true`, `17.04s` wall-clock) of `$MAINNET_NOM_DIR` (`ChainIdentifier = 1`, `Genesis = 9e204601...`, `Tip = 14,506,513`, `Hash = 92727a74...`, `Timestamp = 2026-10-25T19:43:30Z`, `10 GiB` Snappy-compressed on disk).

- **Total Keys:** `85,563,762`
- **Total Uncompressed Payload:** `20.89 GiB` (`2,042.78 MiB` keys + `19,347.02 MiB` values = `22,428,837,065` bytes)
- **Active Accounts / Blocks at Tip:** `22,319` accounts, `31,070` token balance rows, `11,033` chain-plasma entries, `3,291,991` total confirmed account blocks (`0.227` blocks/momentum lifetime average; late tip window `14,496,514..=14,506,513` averages `0.078` blocks/mom; early launch `10,002..=30,000` averages `0.813` blocks/mom; `100,000..=110,000` averages `0.615` blocks/mom).

### 3.1 Outer Prefix Distribution (Whole `nom` DB)

| Outer Prefix | Meaning | Keys | % Keys | Avg Key | Avg Val | Uncompressed MiB | % Bytes | Storage Class |
|---|---|---:|---:|---:|---:|---:|---:|---|
| `0x55` | Frontier versioned state (`EnableDeleteDb`) | `56,550,736` | `66.09%` | `33.3 B` | `107.1 B` | `7,572.24` (`7.39 GiB`) | `35.40%` | Mixed (see §3.2) |
| `0x66` | Per-height `Patch.Dump()` log | `14,506,513` | `16.95%` | `9.0 B` | `699.9 B` | `9,806.59` (`9.58 GiB`) | `45.85%` | Append-only sequential height (`HeightLog`) |
| `0x77` | Per-height `RollbackPatch.Dump()` log | `14,506,513` | `16.95%` | `9.0 B` | `280.9 B` | `4,010.97` (`3.92 GiB`) | `18.75%` | Append-only sequential height (`HeightLog`) |
| `0x6d` | Metadata (`genesis-spork-address`, etc.) | `0` *(unpopulated in pre-PR-#344 DB)* | `0.00%` | — | — | `0.00` | `0.00%` | Metadata (`NomMeta`) |

### 3.2 Frontier (`0x55`) Key-Prefix Breakdown (`[0x00]..[0x09]` + Account/Mailbox Sub-Prefixes)

Percentages in §3.2 are relative to the `0x55` frontier (`56,550,736` keys, `7,572.24 MiB` / `7.39 GiB`).

| Frontier Key Prefix | Logical Purpose | Keys | % Frontier Keys | Avg Key | Avg Val | Uncompressed MiB | % Frontier Bytes | Access / Mutability Class |
|---|---|---:|---:|---:|---:|---:|---:|---|
| `0x00` | Frontier `HashHeight` | `1` | `0.00%` | `2.0 B` | `42.0 B` | `0.00` | `0.00%` | Mutable (every mom) |
| `0x01` | Momentum height by hash (`hash -> u64`) | `14,506,513` | `25.65%` | `34.0 B` | `9.0 B` | `594.88` | `7.86%` | **Write-once random-hash** |
| `0x02` | Momentum proto by height (`h -> MomentumProto`) | `14,506,513` | `25.65%` | `10.0 B` | `239.2 B` | `3,447.02` | `45.52%` | **Append-only height** (`HeightLog`) |
| `0x03 \|\| addr \|\| 0x00` | Account frontier `HashHeight` | `22,319` | `0.04%` | `23.0 B` | `39.1 B` | `1.32` | `0.02%` | Mutable (hot) |
| `0x03 \|\| addr \|\| 0x01` | Account block height by hash | `3,291,991` | `5.82%` | `55.0 B` | `9.0 B` | `200.93` | `2.65%` | **Write-once random-hash** |
| `0x03 \|\| addr \|\| 0x02` | Account block proto by height (`AccountBlockProto`) | `3,291,991` | `5.82%` | `31.0 B` | `441.8 B` | `1,484.48` | `19.60%` | **Append-only height** (per-account) |
| `0x03 \|\| addr \|\| 0x03` | Account ZTS token balances | `31,070` | `0.05%` | `33.0 B` | `33.0 B` | `1.96` | `0.03%` | Mutable (hot) |
| `0x03 \|\| addr \|\| 0x04` | Embedded contract storage rows | `7,727,188` | `13.66%` | `51.8 B` | `67.4 B` | `878.07` | `11.60%` | Mutable + append-only reward/epoch history |
| `0x03 \|\| addr \|\| 0x05` | Account `chainPlasma` | `11,033` | `0.02%` | `23.0 B` | `33.0 B` | `0.59` | `0.01%` | Mutable (hot) |
| `0x03 \|\| addr \|\| 0x06` | Account received-send marker | `476,386` | `0.84%` | `55.0 B` | `9.0 B` | `29.08` | `0.38%` | **Write-once random-hash** |
| `0x03 \|\| addr \|\| 0x07` | Embedded sequencer `lastReceived` | `11` | `0.00%` | `23.0 B` | `9.0 B` | `0.00` | `0.00%` | Mutable (hot) |
| `0x04 \|\| addr \|\| 0x04` | Mailbox permanent unreceived index | `1,657,138` | `2.93%` | `55.0 B` | `9.0 B` | `101.14` | `1.34%` | **Write-once random-hash** |
| `0x04 \|\| addr \|\| 0x05` | Mailbox pending sends (`Delete` tombstoned!) | `1,657,142` | `2.93%` | `55.0 B` | **`0.2 B`** | `87.23` | `1.15%` | Mutable (**~98% `EnableDeleteDb` tombstones!**) |
| `0x04 \|\| addr \|\| 0x06` | Mailbox `blockWhichReceives` | `1,620,755` | `2.87%` | `55.0 B` | `66.6 B` | `187.95` | `2.48%` | **Write-once random-hash** |
| `0x04 \|\| addr \|\| 0x07` | Mailbox sequencer `numInserted` | `11` | `0.00%` | `23.0 B` | `9.0 B` | `0.00` | `0.00%` | Mutable (hot) |
| `0x04 \|\| addr \|\| 0x08` | Mailbox sequencer header by height | `1,144,373` | `2.02%` | `31.0 B` | `66.2 B` | `106.05` | `1.40%` | **Append-only height** (per-contract) |
| `0x05` | Block confirmation momentum height (`hash -> u64`) | `3,291,991` | `5.82%` | `34.0 B` | `9.0 B` | `135.00` | `1.78%` | **Write-once random-hash** |
| `0x08` | Account ZNN balance mirror | `22,319` | `0.04%` | `22.0 B` | `33.0 B` | `1.17` | `0.02%` | Mutable (hot) |
| `0x09` | Account header by hash (`hash -> AccountHeaderProto`) | `3,291,991` | `5.82%` | `34.0 B` | `66.5 B` | `315.37` | `4.16%` | **Write-once random-hash** |

### 3.3 Storage Category Roll-Up & Phase 1 Tip-Scale Exit Gate Implications (`B4 + C5`)

| Category | Keys | % Whole DB Keys | Uncompressed MiB (GiB) | % Whole DB Bytes | Architectural Impact for `zenon-store` (Phase 1) |
|---|---:|---:|---:|---:|---|
| **`0x66` + `0x77` Logs** | `29,013,026` | `33.91%` | `13,817.56` (`13.49 GiB`) | `64.60%` | Eliminated from `redb` completely -> sequential `HeightLog` (`0x66` + tail-window `0x77`). |
| **Frontier Append-Only Bodies (`0x02`, `0x03\|\|0x02`, `0x04\|\|0x08`)** | `18,942,877` | `22.14%` | `5,037.55` (`4.92 GiB`) | `23.55%` | `0x02` (`14.51M` keys, `3.37 GiB`) moves to `HeightLog`; Phase 1 exit gate tests whether `0x03\|\|0x02` (`1.45 GiB`) stays in `redb` or moves to append/segment storage. |
| **Frontier Write-Once Random-Hash (`0x01`, `0x05`, `0x09`, `0x03\|\|0x01`, `0x03\|\|0x06`, `0x04\|\|0x04`, `0x04\|\|0x06`)** | **`28,136,765`** | **`32.88%`** (`49.75%` of frontier!) | `1,564.35` (`1.53 GiB`) | `7.31%` | **Critical B4/C5 finding:** `14.51M` random-hash `0x01` keys + `13.63M` block-hash keys constitute **half of all frontier keys**. Inserting uniformly random 32B hashes into a `28M+`-key `redb` CoW B+Tree dirties ~1 leaf page per key per commit. Phase 1 MUST benchmark `redb` preloaded to tip-scale key count replaying `kv_trace_alphanet.bin` at batch sizes `256` / `1024` / `4096` (`<= 64 MiB` cap) to empirically decide whether `[0x01]`/`[0x05]`/`[0x09]`/`[0x03\|\|0x01]` move out of `redb` into an append/hash index. |
| **Frontier Mutable State (`0x03\|\|0x04` contract storage + `0x04\|\|0x05` + hot accounts)** | `9,471,094` | `11.07%` | `970.34` (`0.95 GiB`) | `4.54%` | **Two key discoveries:** (1) True hot mutable account state (`0x00`, `0x08`, `0x03\|\|{0x00,0x03,0x05,0x07}`, `0x04\|\|0x07`) is only **`86,764` keys (`5.04 MiB`)** — fits trivially in `HotStateCache`! (2) `0x04\|\|0x05` (`1.66M` keys, avg val `0.2 B`, `87.23 MiB`) is ~98% dead `EnableDeleteDb` tombstones (`value = []`); native physical deletes in `NomState` reclaim ~`1.62M` keys immediately. |

---

## 4. Measured Baselines & Concrete Falsifiable Pass-Lines (`C3`)

### 4.1 Tier 1 — Per-Primitive Micro-Benchmarks (Release Mode, `ns/op`)

All Go and Rust v1 benchmarks run identical deterministic inputs (exact same 256-bit operands, `AccountBlock` `454 B` proto / `392 B` RLP, `Momentum(10)` `882 B` proto / `796 B` RLP, `1,030 B` and `14,060 B` patches, `z1qxemdeddedxpyllarxxxxxxxxxxxxxxxsy3fmg` Bech32, 64B Base64, `Stake`/`Bridge::WrapToken` ABI, cofactorless RFC 8032 Ed25519 verify, and live 30,000-height Alphanet DB).

> **Why Tier 1 targets distinguish crypto-bound vs. alloc/math/index ops:** On Apple M5 Max, raw `SHA3-256` (`14 KB`) and single-signature `Ed25519` verify are bounded by silicon instruction throughput (`~12–18 µs`), whereas `BigInt`, `Patch` building, `Protobuf`/`RLP`, `Bech32`, `ABI`, `SporkIndex`, and `TimestampIndex` are pure software bottlenecks amenable to `10x–100,000x` speedups.

| Primitive | Workload Class | `go-zenon/dev` (`175f3056`) | `zenon-rs` v1 (`b2ffbd0`) | v1 vs Go | **v2 Pass-Line Floor (Gate)** | **v2 Stretch Target** | Key v2 Mechanism |
|---|---|---:|---:|---:|---:|---:|---|
| **`BigInt` 256-bit Add** | Math / Alloc | `24.50 ns` (`2 allocs`) | `18.43 ns` | `1.33x` | **`<= 2.0 ns`** (`>= 9x` v1) | `<= 1.0 ns` | Stack `U256` (`[u64; 4]`, `0` allocs) |
| **`BigInt` 256-bit Mul** | Math / Alloc | `41.27 ns` (`2 allocs`) | `22.78 ns` | `1.81x` | **`<= 5.0 ns`** (`>= 4.5x` v1) | `<= 3.0 ns` | Stack `U256 -> U512` (`0` allocs) |
| **`BigInt` 512/256 Div (floor)** | Math / Alloc | `130.40 ns` (`4 allocs`) | `186.92 ns` | `0.70x` | **`<= 30.0 ns`** (`>= 6.2x` v1) | `<= 18.0 ns` | Stack Knuth-D `Uint::div_rem` (`0` allocs) |
| **`dp::next_resource_price`** | Math / Alloc | `140.40 ns` (`11 allocs`) | `52.52 ns` | `2.67x` | **`<= 15.0 ns`** (`>= 3.5x` v1, `>= 9.4x` Go) | `<= 8.0 ns` | Stack `I512::floor_div` (`0` allocs) |
| **`AccountBlock::compute_hash`** | SHA3-Bound | `848.60 ns` (`14 allocs`) | `785.91 ns` | `1.08x` | **`<= 550 ns`** (`>= 1.4x` v1) | `<= 350 ns` | Streaming Keccak + `sha3/asm` (`0` allocs) |
| **`Momentum::compute_hash` (0 blks)** | SHA3-Bound | `616.60 ns` (`8 allocs`) | `614.46 ns` | `1.00x` | **`<= 450 ns`** (`>= 1.35x` v1) | `<= 280 ns` | Streaming Keccak + `sha3/asm` (`0` allocs) |
| **`Momentum::compute_hash` (10 blks)** | SHA3-Bound | `1,539.0 ns` (`39 allocs`) | `1,208.57 ns` | `1.27x` | **`<= 850 ns`** (`>= 1.4x` v1) | `<= 550 ns` | Streaming Keccak + `sha3/asm` (`0` allocs) |
| **`Patch` build + dump (`1,030 B`)** | Overlay / Alloc | `665.80 ns` (`9 allocs`) | `292.28 ns` | `2.28x` | **`<= 80 ns`** (`>= 3.6x` v1, `>= 8.3x` Go) | `<= 40 ns` | Reusable `FlatOverlay` arena (`0` allocs) |
| **`PatchHash` only (`1,030 B`)** | SHA3-Bound | `991.00 ns` (`1 alloc`) | `1,118.94 ns` | `0.89x` | **`<= 800 ns`** (`>= 1.4x` v1) | `<= 450 ns` | `sha3/asm` (v1 lacked ARMv8 SHA3 asm!) |
| **`Patch` build + hash (`1,030 B`)** | Mixed | `1,581.0 ns` (`12 allocs`) | `1,381.97 ns` | `1.14x` | **`<= 900 ns`** (`>= 1.5x` v1) | `<= 500 ns` | Streaming `FlatOverlay` + `sha3/asm` |
| **`Patch` build + dump (`14,060 B`)** | Overlay / Alloc | `6,546.0 ns` (`15 allocs`) | `1,373.99 ns` | `4.76x` | **`<= 350 ns`** (`>= 3.9x` v1, `>= 18.7x` Go) | `<= 150 ns` | Reusable `FlatOverlay` arena (`0` allocs) |
| **`PatchHash` only (`14,060 B`)** | SHA3-Bound | `12,148 ns` (`1 alloc`) | `14,098.8 ns` | `0.86x` | **`<= 10,000 ns`** (`>= 1.4x` v1) | `<= 5,000 ns` | `sha3/asm` + Stage-4b off-thread overlap |
| **`Patch` build + hash (`14,060 B`)** | Mixed | `17,271 ns` (`18 allocs`) | `15,162.0 ns` | `1.14x` | **`<= 10,500 ns`** (`>= 1.4x` v1) | `<= 5,300 ns` | Zero-copy streaming + `sha3/asm` |
| **`Bech32` encode (`Address`)** | Codec / Alloc | `254.50 ns` (`2 allocs`) | `143.45 ns` | `1.77x` | **`<= 35 ns`** (`>= 4.1x` v1) | `<= 20 ns` | Stack 40B formatter, zero-dep LUT |
| **`Bech32` decode (`Address`)** | Codec / Alloc | `287.20 ns` (`2 allocs`) | `200.13 ns` | `1.44x` | **`<= 45 ns`** (`>= 4.4x` v1) | `<= 25 ns` | Stack 256B LUT + branchless polymod |
| **`Base64` decode (`64 B` sig)** | Codec / Alloc | `32.16 ns` (`1 alloc`) | `27.97 ns` | `1.15x` | **`<= 18 ns`** (`>= 1.5x` v1) | `<= 12 ns` | Stack decode LUT (`0` allocs) |
| **`RLP` encode `AccountBlock`** | Codec | `227.00 ns` (`1 alloc`) | `194.99 ns` | `1.16x` | **`<= 75 ns`** (`>= 2.6x` v1) | `<= 40 ns` | `zenon-common::rlp` + cached `rlp_len` |
| **`RLP` decode `AccountBlock`** | Codec | `487.40 ns` (`8 allocs`) | `159.05 ns` | `3.06x` | **`<= 75 ns`** (`>= 2.1x` v1) | `<= 45 ns` | Single-pass canonical slice decoder |
| **`RLP` encode `Momentum(10)`** | Codec | `510.10 ns` (`1 alloc`) | `187.61 ns` | `2.72x` | **`<= 80 ns`** (`>= 2.3x` v1) | `<= 50 ns` | Exact pre-sized buffer + cached `rlp_len` |
| **`RLP` decode `Momentum(10)`** | Codec | `1,244.0 ns` (`23 allocs`) | `241.98 ns` | `5.14x` | **`<= 110 ns`** (`>= 2.2x` v1) | `<= 70 ns` | Single-pass canonical slice decoder |
| **`Protobuf` encode `AccountBlock`** | Codec / Alloc | `464.80 ns` (`13 allocs`) | `542.71 ns` | `0.86x` | **`<= 90 ns`** (`>= 6.0x` v1) | `<= 50 ns` | Direct `protowire` (no intermediate DTO!) |
| **`Protobuf` decode `AccountBlock`** | Codec / Alloc | `698.00 ns` (`33 allocs`) | `744.43 ns` | `0.94x` | **`<= 130 ns`** (`>= 5.7x` v1) | `<= 75 ns` | Direct `protowire` (no `prost` DTO clone!) |
| **`Protobuf` encode `Momentum(0)`** | Codec / Alloc | `210.50 ns` (`5 allocs`) | `107.16 ns` | `1.96x` | **`<= 30 ns`** (`>= 3.6x` v1) | `<= 18 ns` | Direct `protowire` + cached `proto_len` |
| **`Protobuf` decode `Momentum(0)`** | Codec / Alloc | `459.40 ns` (`16 allocs`) | `227.94 ns` | `2.02x` | **`<= 55 ns`** (`>= 4.1x` v1) | `<= 35 ns` | Direct `protowire` |
| **`Protobuf` encode `Momentum(10)`** | Codec / Alloc | `1,291.0 ns` (`46 allocs`) | `586.78 ns` | `2.20x` | **`<= 120 ns`** (`>= 4.9x` v1) | `<= 70 ns` | Direct `protowire` |
| **`Protobuf` decode `Momentum(10)`** | Codec / Alloc | `2,318.0 ns` (`122 allocs`) | `1,313.48 ns` | `1.76x` | **`<= 200 ns`** (`>= 6.5x` v1) | `<= 120 ns` | Direct `protowire` |
| **`Ed25519` verify (cold 32B key, cofactorless)** | Crypto-Bound | `23,173 ns` (`0 allocs`) | `18,062 ns` *(direct `18,084 ns`)* | `1.28x` | **`<= 18,500 ns`** (`>= 1.0x` v1; `0` regression) | `<= 16,500 ns` | Cofactorless RFC 8032 `VerifyingKey::verify` (Trap T3 / RS-17); scaled across 14+ Stage-2 cores |
| **`Ed25519` verify (cached `VerifyingKey`, cofactorless)** | Crypto-Bound | *(N/A: raw bytes)* | `16,124 ns` (**`10.7%`** faster vs cold!) | `1.44x` Go | **`<= 16,500 ns`** (**RETAIN** per-thread raw-32B `VerifyingKey` LRU w/ negative entries: measured **`10.7% > 5%`** B6 threshold!) | `<= 15,000 ns` | Cofactorless `VerifyingKey::verify` + per-thread 32B `VerifyingKey` LRU + Stage-2 thread fan-out |
| **`ABI` pack `Stake`** | Codec / Alloc | `57.88 ns` (`4 allocs`) | `80.29 ns` | `0.72x` | **`<= 15 ns`** (`>= 5.3x` v1) | `<= 8 ns` | Typed static encoder (`[u8; 36]`, `0` schema walk) |
| **`ABI` unpack `Stake`** | Codec / Alloc | `67.55 ns` (`3 allocs`) | `19.29 ns` | `3.50x` | **`<= 8 ns`** (`>= 2.4x` v1) | `<= 4 ns` | Direct slice decode (`0` allocs) |
| **`ABI` pack `Bridge::WrapToken`** | Codec / Alloc | `268.00 ns` (`18 allocs`) | `324.16 ns` | `0.83x` | **`<= 45 ns`** (`>= 7.2x` v1) | `<= 25 ns` | Typed static encoder (single alloc) |
| **`ABI` unpack `Bridge::WrapToken`** | Codec / Alloc | `625.70 ns` (`12 allocs`) | `128.60 ns` | `4.87x` | **`<= 40 ns`** (`>= 3.2x` v1) | `<= 20 ns` | Direct typed unpack |
| **DB Point `GetMomentumByHeight` (`h=30k`)** | Storage / Cache | `2,995.6 ns` | `1,147.6 ns` | `2.61x` | **`<= 150 ns`** (`>= 7.6x` v1, `>= 20x` Go) | `<= 60 ns` | `HeightLog` mmap / `HotStateCache` |
| **DB Point `GetBalance` (`h=30k`)** | Storage / Cache | `810.1 ns` | `313.2 ns` | `2.59x` | **`<= 35 ns`** (`>= 9.0x` v1, `>= 23x` Go) | `<= 15 ns` | `HotStateCache` 256-shard hit |
| **DB `GetAllDefinedSporks` (`h=30k`)** | Index Scan | `8,446.5 ns` | `1,975.0 ns` | `4.28x` | **`<= 15 ns`** (**`>= 131x` v1, `>= 563x` Go**) | `<= 5 ns` | `SporkIndex` (`AtomicU64` + `Arc<SporkTable>`) |
| **DB `GetMomentumBeforeTime` (`h=1k`)** | Index Scan | `42,557.3 ns` | `21,145.3 ns` | `2.01x` | **`<= 40 ns`** (**`>= 528x` v1, `>= 1,064x` Go**) | `<= 15 ns` | `TimestampIndex` in-RAM binary search |
| **DB `GetMomentumBeforeTime` (`h=30k`)** | Index Scan | **`2,040,831 ns`** (`2.04 ms`) | **`1,306,341 ns`** (`1.31 ms`) | `1.56x` | **`<= 50 ns`** (**`>= 26,126x` v1, `>= 40,816x` Go**) | `<= 20 ns` | `TimestampIndex` (`O(log N)` RAM, `0` disk reads) |

> **Notable Pre-Phase-0 Diagnostic Findings (Empirically Explaining v1's Only `1.82x` Lead Over Go):**
> 1. **Rust v1 is actually *slower* than Go on 4 hot primitives:** `PatchHashOnly14KB` (`0.86x`, missing `sha3/asm`), `ProtoEncodeAccountBlock` (`0.86x`) & `ProtoDecodeAccountBlock` (`0.94x`, intermediate `prost` DTO allocations), `BigInt512Div256` (`0.70x`, `num-bigint` heap `div_floor`), and `ABI` pack (`0.72x–0.83x`, dynamic `AbiValue` vecs).
> 2. **Unbiased cofactorless `VerifyingKey::verify` caching yields a solid `10.7%` speedup on Apple M5 Max** (3-run median: `18.06 µs` cold vs `16.12 µs` cached, `~1.94 µs/verify` saved, well above the `5%` B6 threshold) — empirically confirming we **RETAIN** the per-thread raw-32B `VerifyingKey` LRU cache with negative entries (and strictly use cofactorless RFC 8032 `VerifyingKey::verify` per Trap T3 / RS-17, combined with Stage-2 multi-core fan-out).
> 3. **`GetMomentumBeforeTime` explodes to `1.31 ms` (v1) / `2.04 ms` (Go) at only `30,000` momentums** due to disk binary search deserializing `MomentumProto` blobs — proving `TimestampIndex` alone delivers `> 26,000x` latency reduction.

---

### 4.2 Tier 2a — Alphanet-Distribution Offline Replay (`alphanet_archive.bin`, `0` P2P Variance)

Replays `29,999` real Alphanet momentums (`heights 2..=30,000`, `16,278` real account blocks across `3.47` epochs, `batch = 100`) through the full production verification + VM + Chain + Cache + Consensus pipeline (`ChainBridge::insert_chain`), asserting **zero consensus diffs** and exact tip hash `c38cb76d72335bfeb88efc838fb753bb0b4a1327b3a7aefca4654e52361317e5`.

| Segment | Momentums / Blocks | `go-zenon/dev` (`175f3056`) | `zenon-rs` v1 (`b2ffbd0`) | v1 vs Go | **v2 Pass-Line Floor (Gate)** | **v2 Stretch Target** |
|---|---:|---:|---:|---:|---:|---:|
| **Full `2..=30,000` (Primary Tier 2a Gate)** | `29,999` moms / `16,278` blks (`0.543` blk/mom) | **`400.4 mom/s`** (`2,497.7 µs/mom`, `74.929s`) | **`728.7 mom/s`** (`1,372.3 µs/mom`, `41.169s`) | `1.82x` | **`>= 15,000 mom/s`** (`<= 66.7 µs/mom`; `>= 20.6x` v1, `>= 37.5x` Go) **AND** `>= 2.0x` `go-zenon-v1` on `alphanet_archive.bin` | **`>= 50,000 mom/s`** (`<= 20.0 µs/mom`; `>= 68.6x` v1, `>= 124.9x` Go) |
| Segment 1 (`2..=10,001`, sparse early launch) | `10,000` moms / `28` blks (`0.003` blk/mom) | `1,702.4 mom/s` (`587.4 µs/mom`, `5.874s`) | `3,105.9 mom/s` (`322.0 µs/mom`, `3.220s`) | `1.82x` | **`>= 30,000 mom/s`** (`<= 33.3 µs/mom`; `>= 9.7x` v1, `>= 17.6x` Go) | **`>= 80,000 mom/s`** (`<= 12.5 µs/mom`) |
| Segment 2 (`10,002..=30,000`, populated Alphanet) | `19,999` moms / `16,250` blks (`0.813` blk/mom) | `289.6 mom/s` (`3,452.9 µs/mom`, `69.055s`) | `527.0 mom/s` (`1,897.6 µs/mom`, `37.949s`) | `1.82x` | **`>= 10,000 mom/s`** (`<= 100.0 µs/mom`; `>= 19.0x` v1, `>= 34.5x` Go) | **`>= 35,000 mom/s`** (`<= 28.6 µs/mom`) |

- **Consensus Parity Requirement:** `0` `Momentum.Hash` or `Momentum.ChangesHash` mismatches across all `29,999` momentums (`Phase 5` headless replay gate + `Phase 8` full `znnd` gate).

---

### 4.3 Tier 2b — Dense 10-Block/Momentum Stress Offline Replay (`dense_stress_archive.bin`, `0` P2P Variance)

Replays `1,000` dense momentums (`heights 2..=1,001`, `10,019` account blocks, steady `10.02` blocks/mom = `~9` Ed25519 verifies/mom + `2` embedded contract calls `Plasma.Fuse` & `Stake.Stake`/mom + `6` user send/receive blocks/mom, `batch = 100`) from mock genesis (`ChainIdentifier = 100`), asserting exact tip hash `aed06d33ecda1589dfb8c411e0fdcb9c24a70fa2a72381a179a27fad33c46e31`.

| Metric | `go-zenon/dev` (`175f3056`) | `zenon-rs` v1 (`b2ffbd0`) | v1 vs Go | **v2 Pass-Line Floor (Gate)** | **v2 Stretch Target** |
|---|---:|---:|---:|---:|---:|
| **Momentum Rate (`mom/s`)** | **`250.9 mom/s`** | **`712.6 mom/s`** | `2.84x` | **`>= 8,000 mom/s`** (`>= 11.2x` v1, `>= 31.9x` Go) | **`>= 25,000 mom/s`** (`>= 35.1x` v1, `>= 99.6x` Go) |
| **Latency (`µs/mom`)** | `3,986.4 µs/mom` | `1,403.3 µs/mom` | `2.84x` | **`<= 125.0 µs/mom`** | **`<= 40.0 µs/mom`** |
| **Account Block Throughput (`blk/s`)** | `2,514 blk/s` | `7,140 blk/s` | `2.84x` | **`>= 80,000 blk/s`** | **`>= 250,000 blk/s`** |
| **Total Wall-Clock (`1,000` moms)** | `3.986s` | `1.403s` | `2.84x` | **`<= 0.125s`** | **`<= 0.040s`** |

*(Amdahl note: at `9` Ed25519 verifies/mom × `16.12 µs` cached cofactorless verify = `145.1 µs` serial crypto, Stage-2 fan-out across `14` worker threads reduces crypto wall-time to `~10.4 µs/mom`, leaving `~29 µs/mom` for serial Stage-4 VM execution at the `25,000 mom/s` stretch ceiling.)*

---

### 4.4 Tier 3 — Multi-Node Network Sync Gate (Local Peer-Set Gate + Public Alphanet Reported)

Because public internet peers introduce uncontrollable RTT/bandwidth/peer-set variance, **Tier 3 separates the deterministic local release gate from the reported public Alphanet run**:

| Tier 3 Scope | Baseline Anchor (Same Host) | **Pass-Line Floor (Release Gate, Phase 8)** | **Stretch Target** |
|---|---|---|---|
| **Local Deterministic Peer-Set Gate** (`2` local seed nodes on loopback serving `alphanet_archive.bin` + live peer-set sync over `P2P-A` `/znn/eth/1` and DevP2P) | Zero-variance local transport; tests full Stage 1–5 pipeline (`Noise XX + Yamux` / RLPx -> decode -> Stage-2 verify -> Stage-3 prefetch -> Stage-4 exec -> Stage-5 `fdatasync`) | **`>= 10,000 mom/s`** sustained over full archive (`<= 100 µs/mom`), `0` consensus diffs, `0` false-positive peer quarantines, `0` downloader stalls | **`>= 25,000 mom/s`** sustained over loopback peer-set |
| **Public Alphanet Genesis-to-Tip (`1 -> 14.8M+`)** | Historical live Alphanet baselines (`ARCHITECTURE_UPGRADE_PLAN.md` §1.1): `go-zenon` `~540–600 mom/s`, `zenon-rs` v1 `~1,110–1,230 mom/s`, `go-zenon-v1` `~5,800 mom/s` (`< 45 min`) | **Reported** (not pass/fail gated on public peer volatility): must complete genesis-to-tip with **`0` consensus diffs**; target **`>= 6,000 mom/s`** sustained (`< 35–40 min` wall-clock on healthy peer set) | **`>= 10,000 mom/s`** sustained (`< 25 min` wall-clock) |

---

## 5. Phase 1 Tip-Scale `zenon-store` Exit Gate Protocol (`B4 + C5`)

Before advancing from Phase 1 (`crates/zenon-store`) to Phase 2, `zenon-store` MUST execute a standalone tip-scale benchmark driven by the frozen artifacts in this manifest:

1. **Workload Construction:**
   - Preload `NomState` with synthetic keys matching the exact §3.2 key-prefix shape & cardinality at `h = 14,506,513` (or scaled `1/10` + full-scale `28.1M` random-hash `[0x01]`/`[0x05]`/`[0x09]`/`[0x03||0x01]` entries + `7.7M` `[0x03||0x04]` entries + `87K` hot account keys).
   - Replay all `20,000` real mainnet `Patch.Dump()` records from `kv_trace_alphanet.bin` (`100,001..=110,000` populated era + `14,496,514..=14,506,513` tip era) through `Stage-5` double-buffered commits.
2. **Mandatory Sweep Matrix:**
   - Batch `max_count` ∈ `{256, 1024, 4096}` (each hard-capped at `64 MiB` staged bytes per `B3`).
   - Record per configuration: sustained `mom/s`, p50/p99 `fdatasync` commit latency (`ms`), write amplification (`bytes_written / logical_patch_bytes`), `HotStateCache` hit rate, and RSS peak.
3. **Empirically Locked Decisions:**
   - **Decision 1:** Whether write-once random-hash indexes (`[0x01]`, `[0x05]`, `[0x09]`, `[0x03||0x01]`) and/or `[0x03||0x02]` account block bodies stay inside `redb` or split into dedicated append/hash storage (split if tip-scale write-amp causes Stage-5 commit throughput to drop below the `>= 15,000 mom/s` Tier 2a floor).
   - **Decision 2:** Lock production defaults for `HotStateCache` budget (candidate `min(512 MiB, RAM / 16)`) and Stage-5 `max_count` from measured data, and record the resulting numbers in Phase 1's PR summary.
