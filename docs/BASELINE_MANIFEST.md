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
#    Note: it measures v1, so it needs the tree of commit 6862402d. The storage and the numbers that it
#    uses are not in the crates any more, and it does not compile with later ones.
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

---

## 6. Phase 1 Tip-Scale Exit Gate Empirical Results (`B4 + C5`)

> [!IMPORTANT]
> **Gate Verdict (Commit P1b -> Commit P1c Bounded `MAX_RUNS = 12` + `14`-Bit Bloom — PASS):**
> - **Commit P1b (`full_redb` historical baseline, §§6.2–6.5):** `full_redb` **FAILED** the `>= 15,000 mom/s` Tier 2a floor at mainnet tip scale (`3,403.6 mom/s` median `[3.38k..3.42k]` under locked `4096 / 250 ms`; `5,155 mom/s` at `3600 s`), while mock upper bounds (`split_hash+blks`: `72,182.6 mom/s`) motivated implementing a real crash-safe `WriteOnceStore`.
> - **Commit P1c (REAL integrated `VersionedStore` + bounded `MAX_RUNS = 12` on-disk `WriteOnceStore` with `14`-bit `k = 10` Bloom & single-pass merge, §6.6 below): PASS!** At full mainnet tip scale (**`40,423,460` live `NomState` keys** = `8,994,704` mutable/contract keys in `1,094.5 MiB` `redb` + `31,428,756` write-once keys in `3,294.6 MiB` `WriteOnceStore`) starting from a **worst-case quiescent `MAX_RUNS = 12` tiered layout (`Layout A: tiered12` = `T3x1,T4x2,T5x3,T6x3,T7x2,T8x1`)** and replaying **`60,000` momentums (`3` salted passes)** at locked defaults (`batch = 4096`, `max_age = 250 ms`, `Hot = 512 MiB`, `Redb = 256 MiB`, `64 MiB` cap), strict per-column 3-repeat medians achieve **`35,107.6 mom/s`** (`[34.9k..35.4k]`, **`2.34x` above the `15,000 mom/s` floor**, **`10.31x` faster than `full_redb`**, **`79.4k mom/s`** on tip-era blocks) **WHILE EXECUTING 6 LIVE UNIVERSAL COMPACTIONS (`2.50M` entries merged, incl. `MAX_RUNS = 12` cap merge + 3-level `T4->T7` cascade)**, holding `run_count <= 12` at every commit, `WA_log = 6.53x` / `WA_dsk = 7.20x` (including all compaction writes), **`92.02 MiB`** `WriteOnceStore` RAM (`52.73 MiB` Bloom + `39.29 MiB` sparse index), and **`228.1 MiB`** N25 fresh-process isolated `CurRSS` (`275.6 MiB` `ProcPeakRSS`). On pessimistic **`Layout B: equal12` (`12 × 2.62M` equal cold `T7` runs)**, `200,000` pre-replay cold-NVMe `FrontierView::get` lookups (`1,300.09 MiB` `DiskR`) verified `100%` accurate at **`14,935 pos/s` (`83.8 µs` p50)** and **`640,101 neg/s` (`583 ns` p50)** with exact empirical **`0.120%`/run (`1.434%` 12-run)** 14-bit Bloom FP rate (matching theory `0.119%`/`1.419%`), while Commit #1's one-time full-DB `31.43M`-key 12-way `T7 -> T8` collapse completes in `~18.5 s` (`406.9 MiB` isolated peak RSS, `~1.3 µs/mom` amortized over `14.5M` momentums) followed by **`69,478.5 mom/s`** tip replay! **Phase 1 Tip-Scale Exit Gate is CLEARED for Phase 2.**

Executed on the reference host (**Apple M5 Max, 18 cores [6P + 12E], 48 GiB RAM, macOS 26.5.1, `rustc 1.100.1`**) against real `VersionedStore` (`RedbEngine` + `HeightLog` + `WriteOnceStore` [P1c] + 256-shard `HotStateCache` + Stage-5 double-buffered flusher) using standalone zero-extra-dep benchmark harness [`crates/zenon-store/examples/tip_scale_gate.rs`](../crates/zenon-store/examples/tip_scale_gate.rs).

**Historical P1b Regeneration Commands (preserved for auditability of §§6.1–6.5; P1c commands are in §6.6):**
```sh
# 1. Full scaling ladder + isolated HeightLog + 128M/512M cache matrix + 50ms age probe (`max_age = 3600s` baseline):
CARGO_TARGET_DIR=test/.scratch/p1b-tip-scale/target \
  cargo run --locked --release -p zenon-store --example tip_scale_gate -- \
    --scales 0,1000000,10000000,tip --batches 256,1024,4096

# 2. Exact locked production configuration (`max_count = 4096`, `max_age = 250ms`, `hot = 512 MiB`, `redb = 256 MiB`, 3 repeats):
CARGO_TARGET_DIR=test/.scratch/p1b-tip-scale/target \
  cargo run --locked --release -p zenon-store --example tip_scale_gate -- \
    --scales 0,1000000,10000000,tip --modes full_redb,split_hash+blks \
    --batches 1024,4096 --max-age-ms 250 --hot-mb 512 --redb-mb 256 \
    --repeats 3 --no-50ms-age --no-cache-sweep --no-iso-hlog
```

**Workload & Telemetry Methodology:**
- **Trace Replayed:** All `20,000` real mainnet `0x66` `Patch.Dump()` records from `test/.scratch/v1-baseline/kv_trace_alphanet.bin` (`141,158` KV ops, `15.47 MiB` patch payload: `10,000` early populated era `100,001..=110,000` [`91,980` ops, `9.20` ops/mom, `10.25 MiB`] + `10,000` tip era `14,496,514..=14,506,513` [`49,178` ops, `4.92` ops/mom, `5.22 MiB`]; `577` unique addresses, `2,468` hot mutable keys), across sorted mainnet-census-shaped preloads up to full tip scale **`40,423,460` live `NomState` keys** (`4.52 GiB` `state.db`).
- **OS I/O & Memory Counters:** On macOS, `tip_scale_gate.rs` reads `proc_pid_rusage(RUSAGE_INFO_V4)` (`WA_log = ri_logical_writes / 15.47 MiB` = exact `pwrite` bytes issued; `WA_dsk = ri_diskio_byteswritten / 15.47 MiB` = physical SSD writes incl. APFS `F_FULLFSYNC` metadata/CoW; `CurRSS` = post-replay `ri_phys_footprint`; `ProcPeakRSS` = process-lifetime `ri_lifetime_max_phys_footprint`, dominated by the upfront `1 GiB`-cache bulk preloader). On non-macOS hosts or without `python3`, the harness falls back explicitly to file-size delta only (`file_delta_fallback`) and prints a banner noting OS `WA_dsk`/`DiskR`/`RSS` are unavailable.
- **Methodology Caveats (Honest Bounds):**
  1. **Mock upper bounds (`split_hash`, `split_hash+blks`):** Diverted keys append sequentially to an unindexed `fdatasync`'d log and short-circuit `StateSnapshot::get` to `Ok(None)`, omitting real hash-index update/lookup overhead for `28.14M` keys.
  2. **Sorted bulk preload & APFS `cp -c`:** Sorted bulk preload packs `redb` leaves to ~100% fill factor (whereas organic random-hash growth yields ~69% fill, slightly increasing real leaf-split pressure), while cloning the `4.52 GiB` fixture via APFS `cp -c` starts each run with cold page-cache reads (`546–576 MiB` `DiskR` on `full_redb` Stage-4 rollback probes). Thus `full_redb`'s pure Stage-5 commit-only bottleneck is `~1.3x–1.5x` below the `15k` floor (`c_sum = 1.61s` at `4096`/`3600s` -> `~12.4k` commit ceiling), while cold Stage-4 random-hash rollback probes compound the end-to-end gap to **`~3x–5x`** (`3.1k–5.2k mom/s`).
  3. **`RepHit` vs `HotHit`:** `RepHit` (`1.1%–4.6%`) is the **actual `HotStateCache` hit rate observed during replay** (low because intra-batch hot reads hit `B_staging`/`B_frozen` before reaching `HotStateCache`, while probes reaching `HotStateCache` are predominantly first-touch or brand-new write-once hashes). `HotHit` (`100.0%` at `74–158 ns/get`) is a **separate post-replay read probe** over the `2,468` hot mutable keys touched during replay.

### 6.1 Isolated `HeightLog` Append + `fdatasync` (`20,000` Real Mainnet Records)

| Batch | Wall (s) | Throughput (`mom/s`) | p50 Batch (ms) | p99 Batch (ms) | On-Disk (`history/`) | OS Disk Written | Physical Write Amp |
|---:|---:|---:|---:|---:|---:|---:|---:|
| `256` | `0.681` | `29,361.9` | `8.88` | `12.86` | `19.49 MiB` | `20.73 MiB` | **`1.34x`** |
| `1024` | `0.214` | `93,427.9` | `10.00` | `14.77` | `19.49 MiB` | `19.64 MiB` | **`1.27x`** |
| `4096` | `0.085` | **`234,617.2`** | `14.97` | `21.92` | `19.49 MiB` | `19.51 MiB` | **`1.26x`** |

`HeightLog` is completely non-bottlenecking across all batch sizes (`234.6k mom/s` and `1.26x` write amplification at `batch = 4096`).

### 6.2 Locked Production Configuration (`max_age = 250 ms`, `Hot = 512 MiB`, `Redb = 256 MiB`, `64 MiB` Cap — 3 Independent Repeats)

Each row reports the **3-run median** (with `[min..max]` throughput range across 3 independent trials). `ProcPeakRSS` was `1,255.0 MiB` across the `10M`/`tip` runs (set during the upfront `1 GiB`-cache bulk preloader); per-run post-replay `CurRSS` is reported explicitly below.

| Scale | Mode *(Impl vs Mock)* | `redb` Keys (`state.db`) | Batch | `AgeMs` | Median `mom/s` (`[min..max]`) | Early / Tip `mom/s` | Commits | `c_p50` / `c_p99` ms | `c_sum` / `rd_sum` ms | `WA_log` / `WA_dsk` | `RepHit` | `HotHit` (`ns/get`) | `CurRSS` MiB |
|---|---|---|---:|---:|---|---|---:|---:|---:|---:|---:|---:|---:|
| `0_clean` | `full_redb` *(impl)* | `0` (`0.1 MiB`) | `1024` | `250` | `36,440.5` (`36.2k..36.8k`) | `32.3k / 42.2k` | `20` | `13.1 / 29.9` | `308.5 / 12.9` | `6.15x / 9.72x` | `2.3%` | `100.0%` (`83 ns`) | `63` |
| `0_clean` | `full_redb` *(impl)* | `0` (`0.1 MiB`) | `4096` | `250` | **`67,685.8`** (`65.3k..68.1k`) | `53.8k / 91.2k` | `6` | `32.9 / 40.1` | `163.9 / 5.7` | `4.50x / 5.27x` | `1.1%` | `100.0%` (`77 ns`) | `75` |
| `0_clean` | `split_hash+blks` *(mock)* | `0` (`0.1 MiB`) | `1024` | `250` | `43,405.5` (`42.5k..43.7k`) | `41.0k / 46.4k` | `20` | `4.9 / 23.0` | `138.7 / 2.7` | `3.10x / 3.44x` | `2.3%` | `100.0%` (`93 ns`) | `82` |
| `0_clean` | `split_hash+blks` *(mock)* | `0` (`0.1 MiB`) | `4096` | `250` | `84,227.4` (`81.8k..85.2k`) | `72.6k / 100.4k` | `6` | `15.2 / 20.8` | `69.9 / 1.4` | `2.74x / 2.85x` | `1.1%` | `100.0%` (`87 ns`) | `119` |
| `1M` | `full_redb` *(impl)* | `1.08M` (`136 MiB`) | `1024` | `250` | `15,432.7` (`15.3k..15.5k`) | `11.5k / 23.3k` | `20` | `40.0 / 109.2` | `919.7 / 360.7` | `18.19x / 36.47x` | `2.4%` | `100.0%` (`76 ns`) | `40` |
| `1M` | `full_redb` *(impl)* | `1.08M` (`136 MiB`) | `4096` | `250` | `17,866.0` (`17.7k..18.3k`) | `12.2k / 34.2k` | `6` | `92.0 / 270.8` | `744.1 / 296.4` | `16.58x / 20.04x` | `1.1%` | `100.0%` (`75 ns`) | `83` |
| `1M` | `split_hash+blks` *(mock)* | `307K` (`34.0 MiB`) | `1024` | `250` | `40,814.9` (`39.3k..42.6k`) | `36.9k / 45.7k` | `20` | `7.9 / 15.8` | `161.5 / 47.2` | `3.86x / 4.83x` | `2.3%` | `100.0%` (`90 ns`) | `98` |
| `1M` | `split_hash+blks` *(mock)* | `307K` (`34.0 MiB`) | `4096` | `250` | `77,549.3` (`77.3k..78.2k`) | `62.8k / 103.6k` | `6` | `10.1 / 19.1` | `69.1 / 36.6` | `3.34x / 3.48x` | `1.1%` | `100.0%` (`81 ns`) | `118` |
| `10M` | `full_redb` *(impl)* | `10.07M` (`1.12 GiB`) | `1024` | `250` | `4,843.0` (`4.81k..4.91k`) | `3.2k / 10.0k` | `21` | `98.3 / 388.4` | `3,442.5 / 1,966.4` | `35.71x / 63.37x` | `2.5%` | `100.0%` (`82 ns`) | `567` |
| `10M` | `full_redb` *(impl)* | `10.07M` (`1.12 GiB`) | `4096` | `250` | `4,966.9` (`4.83k..5.12k`) | `3.3k / 10.1k` | `10` | `358.7 / 498.4` | `3,253.3 / 1,882.9` | `33.96x / 49.18x` | `2.1%` | `100.0%` (`77 ns`) | `497` |
| `10M` | `split_hash+blks` *(mock)* | `2.29M` (`275 MiB`) | `1024` | `250` | `41,185.4` (`40.6k..42.9k`) | `37.2k / 45.3k` | `20` | `7.9 / 16.8` | `156.9 / 49.3` | `3.89x / 4.86x` | `2.3%` | `100.0%` (`92 ns`) | `509` |
| `10M` | `split_hash+blks` *(mock)* | `2.29M` (`275 MiB`) | `4096` | `250` | `79,637.6` (`79.4k..79.9k`) | `65.7k / 101.4k` | `6` | `9.8 / 15.0` | `63.9 / 40.1` | `3.35x / 3.52x` | `1.1%` | `100.0%` (`83 ns`) | `529` |
| **`tip_40.4M`** | **`full_redb` *(impl — FAIL)*** | **`40.42M` (`4.52 GiB`)** | `1024` | `250` | **`3,499.6`** (`3.42k..3.52k`) | `2.4k / 6.3k` | `22` | `168.6 / 449.3` | `4,604.5 / 3,600.5` | `46.35x / 83.75x` | `2.7%` | `100.0%` (`79 ns`) | `583` |
| **`tip_40.4M`** | **`full_redb` *(impl — FAIL)*** | **`40.42M` (`4.52 GiB`)** | **`4096`** | **`250`** | **`3,403.6`** (`3.38k..3.42k`) | `2.4k / 5.9k` | `14` | `427.1 / 530.2` | `4,689.8 / 3,212.5` | `44.85x / 71.98x` | `2.5%` | `100.0%` (`84 ns`) | `570` |
| **`tip_40.4M`** | `split_hash+blks` *(mock bound)* | `8.99M` (`1.09 GiB`) | `1024` | `250` | `40,406.5` (`38.3k..42.1k`) | `37.0k / 44.6k` | `20` | `7.7 / 20.0` | `166.1 / 67.0` | `3.90x / 5.18x` | `2.4%` | `100.0%` (`83 ns`) | `549` |
| **`tip_40.4M`** | `split_hash+blks` *(mock bound)* | `8.99M` (`1.09 GiB`) | **`4096`** | **`250`** | **`72,182.6`** (`72.1k..73.6k`) | `55.8k / 107.0k` | `6` | `15.0 / 25.0` | `80.7 / 52.0` | `3.38x / 3.78x` | `1.1%` | `100.0%` (`76 ns`) | `556` |

*(Notice: under `max_age = 250 ms`, `split_hash+blks` never triggers premature age flushes [`6` commits at `4096`, `20` at `1024`], whereas slow `full_redb` at `tip_40.4M` still triggers `13–15` age flushes at `4096` because staging 4,096 momentums with cold random-hash probes exceeds `250 ms`.)*

### 6.3 Batch-Size (`256`/`1024`/`4096`), `split_hash`-Only, and `max_age = 50 ms` Scaling Matrix (`Hot = 512 MiB`, `Redb = 512 MiB`, Single Run)

All rows below used `max_age = 3,600,000 ms` (`3600 s`) to isolate batch-size effects, except the two explicit `50 ms` sensitivity rows (`AgeMs = 50`). Process-lifetime `ProcPeakRSS` was `550.0 MiB` at `10M`/`tip` (dominated by the bulk preloader).

| Scale | Mode *(Impl vs Mock)* | `redb` Keys (`state.db`) | Batch | `AgeMs` | All `mom/s` | Early / Tip `mom/s` | `kv_ops/s` | `c_p50` / `c_p99` ms | `c_sum` / `rd_sum` ms | `WA_log` / `WA_dsk` | `DiskR` MiB | `RepHit` | `HotHit` (`ns/get`) |
|---|---|---|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|
| `0_clean` | `full_redb` *(impl)* | `0` (`0.1 MiB`) | `256` | `3600000` | `12,467.4` | `12.3k / 12.6k` | `87,994` | `10.4 / 20.0` | `872.7 / 19.2` | `10.05x / 20.68x` | `14.55` | `3.9%` | `100.0%` (`86 ns`) |
| `0_clean` | `full_redb` *(impl)* | `0` (`0.1 MiB`) | `1024` | `3600000` | `35,918.2` | `31.2k / 42.3k` | `253,507` | `13.2 / 29.9` | `312.4 / 12.8` | `6.17x / 9.72x` | `11.96` | `2.3%` | `100.0%` (`82 ns`) |
| `0_clean` | `full_redb` *(impl)* | `0` (`0.1 MiB`) | `4096` | `3600000` | `65,787.9` | `52.1k / 89.1k` | `464,324` | `33.8 / 39.8` | `165.6 / 5.7` | `4.50x / 5.27x` | `8.85` | `1.1%` | `100.0%` (`76 ns`) |
| `1M` | `full_redb` *(impl)* | `1.08M` (`136 MiB`) | `256` | `3600000` | `8,834.9` | `7.6k / 10.5k` | `62,356` | `18.0 / 32.2` | `1,506.3 / 402.0` | `21.96x / 56.33x` | `53.47` | `3.9%` | `100.0%` (`83 ns`) |
| `1M` | `full_redb` *(impl)* | `1.08M` (`136 MiB`) | `1024` | `3600000` | `15,454.7` | `11.5k / 23.6k` | `109,078` | `38.9 / 106.2` | `900.8 / 367.5` | `18.21x / 36.47x` | `63.25` | `2.4%` | `100.0%` (`76 ns`) |
| `1M` | `full_redb` *(impl)* | `1.08M` (`136 MiB`) | `4096` | `3600000` | `18,155.8` | `12.3k / 34.4k` | `128,142` | `94.2 / 278.9` | `729.3 / 312.1` | `16.59x / 20.04x` | `69.77` | `1.1%` | `100.0%` (`75 ns`) |
| `1M` | `split_hash` *(mock)* | `389K` (`74.5 MiB`) | `4096` | `3600000` | `58,202.6` | `43.2k / 89.2k` | `410,788` | `19.0 / 45.6` | `127.5 / 93.0` | `4.13x / 4.39x` | `14.20` | `1.2%` | `100.0%` (`79 ns`) |
| `1M` | `split_hash+blks` *(mock)* | `307K` (`34.0 MiB`) | `4096` | `3600000` | `71,946.9` | `58.6k / 93.3k` | `507,794` | `10.2 / 21.8` | `76.1 / 39.1` | `3.31x / 3.48x` | `6.47` | `1.1%` | `100.0%` (`83 ns`) |
| `10M` | `full_redb` *(impl)* | `10.07M` (`1.12 GiB`) | `256` | `3600000` | `3,748.0` | `2.7k / 6.1k` | `26,453` | `40.6 / 157.0` | `4,104.0 / 2,565.6` | `43.28x / 84.03x` | `294.94` | `3.9%` | `100.0%` (`79 ns`) |
| `10M` | `full_redb` *(impl)* | `10.07M` (`1.12 GiB`) | `1024` | `3600000` | `4,520.6` | `3.0k / 9.1k` | `31,906` | `120.6 / 506.3` | `3,574.0 / 2,209.8` | `35.17x / 62.63x` | `304.04` | `2.4%` | `100.0%` (`79 ns`) |
| `10M` | `full_redb` *(impl)* | `10.07M` (`1.12 GiB`) | `4096` | `3600000` | `5,711.8` | `4.2k / 8.9k` | `40,313` | `454.0 / 529.8` | `2,272.2 / 1,891.2` | `31.69x / 40.40x` | `316.97` | `1.2%` | `100.0%` (`91 ns`) |
| `10M` | `split_hash` *(mock)* | `3.10M` (`1.07 GiB`) | `1024` | `3600000` | `31,968.0` | `25.8k / 41.9k` | `225,627` | `10.9 / 25.2` | `244.1 / 217.5` | `5.30x / 7.64x` | `31.22` | `2.4%` | `100.0%` (`80 ns`) |
| `10M` | `split_hash` *(mock)* | `3.10M` (`1.07 GiB`) | `4096` | `3600000` | `42,632.9` | `30.0k / 73.9k` | `300,899` | `36.2 / 71.7` | `206.0 / 196.4` | `4.70x / 5.03x` | `31.67` | `1.1%` | `100.0%` (`78 ns`) |
| `10M` | `split_hash+blks` *(mock)* | `2.29M` (`275 MiB`) | `4096` | `3600000` | `79,428.3` | `63.9k / 104.9k` | `560,597` | `10.2 / 15.1` | `63.5 / 39.5` | `3.37x / 3.52x` | `5.78` | `1.1%` | `100.0%` (`80 ns`) |
| `tip_40.4M` | `full_redb` *(impl — FAIL)* | `40.42M` (`4.52 GiB`) | `256` | `3600000` | `3,123.0` | `2.3k / 4.7k` | `22,042` | `47.5 / 218.5` | `4,928.3 / 4,134.8` | `54.63x / 99.75x` | `550.49` | `4.0%` | `100.0%` (`87 ns`) |
| `tip_40.4M` | `full_redb` *(impl — FAIL)* | `40.42M` (`4.52 GiB`) | `1024` | `3600000` | `3,600.8` | `2.5k / 6.2k` | `25,414` | `167.3 / 556.2` | `4,281.4 / 3,499.4` | `45.45x / 81.04x` | `572.35` | `2.5%` | `100.0%` (`79 ns`) |
| `tip_40.4M` | `full_redb` *(impl — FAIL)* | `40.42M` (`4.52 GiB`) | `4096` | `3600000` | `5,155.3` | `4.0k / 7.2k` | `36,386` | `302.1 / 427.2` | `1,610.3 / 3,010.6` | `39.84x / 53.81x` | `546.41` | `1.9%` | `100.0%` (`77 ns`) |
| `tip_40.4M` | `full_redb` *(impl — FAIL)* | `40.42M` (`4.52 GiB`) | `4096` | **`50`** | `3,169.2` | `2.2k / 5.7k` | `22,368` | `60.0 / 89.3` | `4,833.8 / 4,460.7` | `57.49x / 104.36x` | `546.41` | `4.6%` | `100.0%` (`83 ns`) |
| `tip_40.4M` | `split_hash` *(mock)* | `12.29M` (`2.75 GiB`) | `256` | `3600000` | `10,365.2` | `8.3k / 13.9k` | `73,156` | `9.1 / 30.5` | `872.4 / 365.8` | `8.26x / 14.25x` | `46.04` | `3.9%` | `100.0%` (`79 ns`) |
| `tip_40.4M` | `split_hash` *(mock)* | `12.29M` (`2.75 GiB`) | `1024` | `3600000` | `16,363.0` | `10.9k / 33.0k` | `115,488` | `23.4 / 64.4` | `538.0 / 607.5` | `6.20x / 8.89x` | `46.04` | `2.5%` | `100.0%` (`158 ns`) |
| `tip_40.4M` | `split_hash` *(mock)* | `12.29M` (`2.75 GiB`) | `4096` | `3600000` | `17,875.0` | `18.5k / 17.3k` | `126,160` | `71.9 / 336.2` | `661.3 / 324.9` | `6.21x / 5.57x` | `46.03` | `1.8%` | `100.0%` (`86 ns`) |
| `tip_40.4M` | `split_hash` *(mock)* | `12.29M` (`2.75 GiB`) | `4096` | **`50`** | `14,993.9` | `8.7k / 54.8k` | `105,825` | `37.0 / 201.1` | `889.7 / 559.4` | `6.85x / 8.72x` | `46.30` | `2.6%` | `100.0%` (`125 ns`) |
| `tip_40.4M` | `split_hash+blks` *(mock)* | `8.99M` (`1.09 GiB`) | `256` | `3600000` | `12,586.6` | `11.6k / 13.7k` | `88,835` | `6.1 / 12.9` | `555.5 / 74.3` | `5.35x / 8.46x` | `7.67` | `3.9%` | `100.0%` (`104 ns`) |
| `tip_40.4M` | `split_hash+blks` *(mock)* | `8.99M` (`1.09 GiB`) | `1024` | `3600000` | `21,520.2` | `19.0k / 24.9k` | `151,888` | `16.2 / 60.1` | `406.9 / 82.6` | `4.02x / 5.18x` | `10.03` | `2.4%` | `100.0%` (`99 ns`) |
| `tip_40.4M` | `split_hash+blks` *(mock)* | `8.99M` (`1.09 GiB`) | `4096` | `3600000` | `61,811.5` | `50.6k / 79.5k` | `436,260` | `21.0 / 25.9` | `108.4 / 64.0` | `3.40x / 3.78x` | `10.75` | `1.1%` | `100.0%` (`98 ns`) |

### 6.4 Cache Sensitivity Matrix (`tip_40.4M`, `batch = 1024`, `max_age = 3600s`, Single Run)

| Mode *(Impl vs Mock)* | `HotStateCache` / `redb_cache` | `AgeMs` | All `mom/s` | Early / Tip `mom/s` | `c_p50` / `c_p99` ms | `WA_log` / `WA_dsk` | `RepHit` | `HotHit` (`ns/get`) |
|---|---|---:|---:|---|---:|---:|---:|---:|
| `full_redb` *(impl)* | `128 MiB / 128 MiB` | `3600000` | `3,549.9` | `2.5k / 6.1k` | `168.2 / 566.4` | `45.53x / 81.04x` | `2.5%` | `100.0%` (`78 ns`) |
| `full_redb` *(impl)* | `128 MiB / 512 MiB` | `3600000` | `3,427.3` | `2.4k / 6.2k` | `168.3 / 729.5` | `45.24x / 76.14x` | `2.5%` | `100.0%` (`78 ns`) |
| `full_redb` *(impl)* | `512 MiB / 128 MiB` | `3600000` | `3,589.9` | `2.5k / 6.1k` | `173.1 / 547.5` | `45.39x / 81.04x` | `2.5%` | `100.0%` (`81 ns`) |
| `full_redb` *(impl)* | `512 MiB / 512 MiB` | `3600000` | `3,600.8` | `2.5k / 6.2k` | `167.3 / 556.2` | `45.45x / 81.04x` | `2.5%` | `100.0%` (`79 ns`) |
| `split_hash` *(mock)* | `128 MiB / 128 MiB` | `3600000` | `16,516.8` | `16.0k / 17.1k` | `36.0 / 70.9` | `6.51x / 8.89x` | `2.4%` | `100.0%` (`84 ns`) |
| `split_hash` *(mock)* | `128 MiB / 512 MiB` | `3600000` | `21,208.8` | `15.2k / 34.9k` | `17.1 / 63.1` | `6.36x / 8.89x` | `2.5%` | `100.0%` (`82 ns`) |
| `split_hash` *(mock)* | `512 MiB / 128 MiB` | `3600000` | `21,270.3` | `15.6k / 33.4k` | `21.4 / 62.0` | `6.28x / 8.89x` | `2.4%` | `100.0%` (`83 ns`) |
| `split_hash` *(mock)* | `512 MiB / 512 MiB` | `3600000` | `16,363.0` | `10.9k / 33.0k` | `23.4 / 64.4` | `6.20x / 8.89x` | `2.5%` | `100.0%` (`158 ns`) |

*(Variance note: on single-run `split_hash` at `tip_40.4M` `batch = 1024`, throughput varied between `16.4k` and `21.3k mom/s` due to OS background SSD flush timing when writing `441 B` account block bodies into the `2.75 GiB` B+Tree, and dropped to a marginal `14,993.9 mom/s` at `max_age = 50 ms` — reinforcing why `0x03||addr||0x02` account block bodies should move alongside the 7 write-once random-hash prefixes in P1c!)*

### 6.5 Root-Cause Diagnosis & Locked Phase 1 Decisions

1. **Why `full_redb` fails at tip scale (`3,376–3,425 mom/s` at locked `250 ms`; `5,155 mom/s` at `3600 s`):**
   - **Stage-5 CoW B+Tree write amplification (`c_sum = 1.61–4.93 s`, `WA_log = 40–55x`, `WA_dsk = 54–104x`):** Inserting `48,542` uniformly random 32-byte hashes into a `4.52 GiB` CoW B+Tree dirties tens of thousands of 4 KiB leaf pages and ancestor paths, expanding `state.db` by `+1.84 GiB` during just `15.47 MiB` of logical patches. Even ignoring Stage-4 lookups, Stage-5 commit time alone puts `full_redb` `~1.3x–1.5x` below the `15k` floor.
   - **Stage-4 rollback-synthesis probe misses (`rd_sum = 3.01–4.46 s`, `546–576 MiB` cold disk reads):** `VersionedStore::stage_momentum` probes `view.get(TableId::NomState, k)` on every brand-new write-once hash (`48,542` random misses) solely to discover `None` and emit `nom_rb.delete(k)` — compounding the end-to-end deficit to `~3x–5x` below `15k mom/s`.
2. **LOCKED DECISION 1 (Mandatory Commit P1c Before Phase 2): Implement Real Crash-Safe `WriteOnceStore` & Re-Run Tip-Scale Gate!**
   - Divert the 7 write-once random-hash prefixes (`0x01`, `0x05`, `0x09`, `0x03||0x01`, `0x03||0x06`, `0x04||0x04`, `0x04||0x06` = `28.14M` keys) **AND** `0x03||addr||0x02` append-only account block bodies (`3.29M` keys, `1.45 GiB`) out of `redb` into a dedicated crash-safe `WriteOnceStore` (synced in Step A alongside `HeightLog` before `redb` commit), keeping only the `8.99M` mutable/contract/sequencer keys (`1.09 GiB`) in `redb`.
   - Under the mock upper bound (`split_hash+blks`, `4096` / `250 ms` / `512M` / `256M`), median throughput reached **`72,182.6 mom/s`** (`[72.1k..73.6k]`), `WA_log = 3.38x`, `WA_dsk = 3.78x`, `c_p50/p99 = 15.0 / 25.0 ms` (`6` commits, zero premature age flushes) — leaving **`~4.8x` headroom** above the `15,000 mom/s` floor to absorb real `WriteOnceStore` hash-index maintenance & lookup costs! **Phase 1 cannot close until P1c passes `tip_scale_gate.rs` with the REAL `WriteOnceStore` (including point lookups across `28.14M` hash keys) at `>= 15,000 mom/s`!**
3. **LOCKED DECISION 2 (Production Store Defaults in `crates/zenon-store/src/batch_committer.rs`):**
   - **`DEFAULT_FLUSH_MAX_COUNT = 4096`** (`batch = 256` is `F_FULLFSYNC`-capped below the `15k` floor — `12.5k mom/s` even on an empty P1b DB, and `10,089 mom/s` clean / `7,204 mom/s` tip on real P1c `WriteOnceStore`; `4096` hits `68.1k` clean / `35.1k` tip-scale median while remaining strictly bounded by `64 MiB` `DEFAULT_FLUSH_MAX_STAGED_BYTES` and `flush_if_idle()` at live tip).
   - **`DEFAULT_FLUSH_MAX_AGE = 250 ms`** (`50 ms` prematurely chopped `4096`-mom IBD batches; `250 ms` produces zero premature flushes on `0_clean`, `1M`, and tip workloads, while live-tip single-momentum commits stay at `~20 ms` — the single-momentum `fdatasync` latency on macOS NVMe — via `flush_if_idle()`, with N33 cap-bound live-tip small-flush write amplification bounded to `~0.25–2 MiB` per 10s momentum across `HeightLog`, `WriteOnceStore`, and `redb` CoW pages).
   - **`DEFAULT_FLUSH_MAX_STAGED_BYTES = 64 MiB`** (unchanged hard cap bounding `B_staging + B_frozen <= 128 MiB`).
   - **`HotStateCache`:** `StoreConfig::default()` uses flat `DEFAULT_HOT_CACHE_BYTES = 512 MiB`, while `StoreConfig::for_system_ram(total_ram_bytes)` computes `min(512 MiB, RAM / 16)` via `zenon_store::default_budget_for_ram` for RAM-constrained hosts (`HotHit = 100.0%` at `74–93 ns/get` on the `5.04 MiB` hot mutable account set). Since `fix/sync-speed-and-memory` the defaults are 32 MiB for `HotStateCache` and 160 MiB for `redb`, on every host (`docs/TEST_MIGRATION_LEDGER.md` 40.5).
   - **`DEFAULT_REDB_CACHE_BYTES = 256 MiB`** (pins interior + hot leaves of the `1.09 GiB` mutable/contract `state.db` cleanly; measured `CurRSS ~ 556–586 MiB` in P1b multi-scale run, refined to **`198.1–263.9 MiB`** in P1c fresh-process isolated tip-scale measurements below).

---

### 6.6 Commit P1c Bounded Real `WriteOnceStore` Tip-Scale Exit Gate Results (IMPLEMENTED — PASS)

With real crash-safe, reorg-safe **`WriteOnceStore`** (`crates/zenon-store/src/write_once.rs`: bounded universal size-tiered compaction with hard cap **`WRITE_ONCE_MAX_RUNS = 12`**, `14`-bit/key `k = 10` Bloom filters [`~0.119%` theoretical FP/run], single-pass zero-rescan merge Bloom construction, and non-unlink B2 commit-then-error durability) wired directly into `VersionedStore` and `FrontierView` (opened via `VersionedStore::from_parts_in_dir`), `crates/zenon-store/examples/tip_scale_gate.rs` removes all P1b mocks and benchmarks the **unmodified production `VersionedStore` (`RedbEngine` + `HeightLog` + on-disk `WriteOnceStore` + `HotStateCache` + Stage-5 flusher)**.

Preloaded mainnet fixtures partition all `40,423,460` live `NomState` keys strictly by `zenon_store::is_write_once_key`: `8,994,704` mutable/contract/sequencer keys (`1,094.5 MiB` `state.db`) in `redb`, and `31,428,756` write-once keys (`28,136,765` random-hash keys + `3,291,991` `0x03||addr||0x02` account block bodies = `3,294.6–3,295.0 MiB`) in `WriteOnceStore` via streaming `bulk_preload_sorted_run` (persisted in `NomMeta[WO_MANIFEST_META_KEY]`). To verify **worst-case `MAX_RUNS = 12` steady-state + multi-level cascading compaction at locked `batch = 4096`** (B3), the harness replays **`60,000` momentums** (`--passes 3`: pass 0 exact mainnet trace + passes 1–2 with uniquely salted write-once keys and shifted heights, `46.41 MiB` total patch payload, `18` Stage-5 commits) and **`20,000` momentums** (`batch = 1024`, `20` commits) across TWO worst-case 12-run tip layouts plus `0_clean` and `equal4`:
- **Layout A (`tiered12` — Realistic Quiescent `MAX_RUNS = 12` Tip Layout):** `12` quiescent runs spanning `T3..T8` (`1×17.60M [T8]`, `2×5.20M [T7]`, `3×1.01M [T6]`, `3×121.6K [T5]`, `2×19.2K [T4]`, `1×1.6K [T3]` = `31,428,756` keys). Commit #1 directly fires the **`MAX_RUNS = 12` hard-cap min-sum merge**, Commit #2 fires a **3-level `T4 -> T5 -> T6 -> T7` cascade** (`~2.4M` keys), and subsequent commits trigger repeated `T4 -> T5` compactions while holding `run_count <= 12` at every commit!
- **Layout B (`equal12` — Pessimistic `12 × 2.62M` Equal Cold `T7` Runs):** `12` equal `2.62M`-key `T7` runs (`31,428,756` keys). Pre-replay lookups measure exact 12-equal-run cold NVMe latency & 14-bit Bloom FP; because `12 >= WRITE_ONCE_FANOUT (4)` is non-quiescent, Commit #1 triggers a one-time full-DB `31.43M`-key (`3.29 GiB`) 12-way `T7 -> T8` collapse followed by steady-state `T4 -> T5` compactions.
- **Strict Per-Column Medians (`N29`):** Every numeric cell in §§6.6.2 and 6.6.5 is the **exact per-column median** across 3 independent trials, computed directly by `tip_scale_gate.rs::print_per_column_medians`. Raw log saved to `test/.scratch/p1c-tip-scale/results_p1c_iter2_bounded.txt`.

**Exact P1c Iter-2 Regeneration Commands:**
```sh
BIN=test/.scratch/p1c-tip-scale/target/release/examples/tip_scale_gate
CARGO_TARGET_DIR=test/.scratch/p1c-tip-scale/target cargo build --locked --release -p zenon-store --example tip_scale_gate

# 1. 0_clean baseline + isolated WriteOnceStore 60k/20k universal compaction micro-probe:
"$BIN" --scales 0 --wo-layout tiered12 --passes 3 --batches 4096 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 3 --lookup-count 0
"$BIN" --scales 0 --wo-layout tiered12 --passes 1 --batches 1024 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 3 --lookup-count 0

# 2. Layout A (tiered12 quiescent MAX_RUNS=12) — 60k @ b4096 + 20k @ b1024 + N25 isolated RSS:
"$BIN" --scales tip --wo-layout tiered12 --passes 3 --batches 4096 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 3 --pre-lookup --lookup-count 100000 --no-iso-wo --keep-fixtures
"$BIN" --scales tip --wo-layout tiered12 --passes 1 --batches 1024 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 3 --lookup-count 100000 --no-iso-wo --keep-fixtures
"$BIN" --scales tip --wo-layout tiered12 --passes 3 --batches 4096 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 1 --lookup-count 0 --no-iso-wo --keep-fixtures
"$BIN" --scales tip --wo-layout tiered12 --passes 1 --batches 1024 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 1 --lookup-count 0 --no-iso-wo

# 3. Layout B (equal12 pessimistic 12x2.62M) — 60k @ b4096 + 20k @ b1024 + N25 isolated RSS:
"$BIN" --scales tip --wo-layout equal12 --passes 3 --batches 4096 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 3 --pre-lookup --lookup-count 100000 --no-iso-wo --keep-fixtures
"$BIN" --scales tip --wo-layout equal12 --passes 1 --batches 1024 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 3 --lookup-count 100000 --no-iso-wo --keep-fixtures
"$BIN" --scales tip --wo-layout equal12 --passes 3 --batches 4096 --max-age-ms 250 --hot-mb 512 --redb-mb 256 --repeats 1 --lookup-count 0 --no-iso-wo
```

#### 6.6.1 Isolated `WriteOnceStore::prepare_commit` & Universal Compaction Latency (`14`-Bit `k = 10` Bloom, `MAX_RUNS = 12`)

| Workload | Batch | Commits | Plain Flushes (`p50 / p99` ms) | Compactions | Per-Compaction Events (`commit:in->out:lat`) | Final Runs (Tiers) | On-Disk (`write_once/`) | Bloom / Idx RAM |
|---|---:|---:|---|---:|---|---|---:|---:|
| `60,000` moms (`3` passes) | `4096` | `18` | `15` (`9.84 / 17.50`) | **`3`** | `c4:4->T5(47718):36.68ms`; `c10:4->T5(47718):37.78ms`; `c16:4->T5(47718):36.90ms` | `9` (`T3x3,T4x3,T5x3`) | `19.30 MiB` | `284.4 / 237.3 KiB` |
| `20,000` moms (`1` pass) | `1024` | `20` | `10` (`8.86 / 10.89`) | **`10`** | `T3` merges `9.04–9.92ms`; `T4` merges `9.90–25.69ms`; `c15:5->T5(41996):37.00ms` | `5` (`T3x2,T4x2,T5x1`) | `6.43 MiB` | `94.8 / 78.8 KiB` |

#### 6.6.2 REAL Integrated `VersionedStore` + Bounded `WriteOnceStore` Results (`max_age = 250 ms`, `Hot = 512 MiB`, `Redb = 256 MiB`, `64 MiB` Cap — 3 Independent Repeats, Strict Per-Column Medians)

Every numeric column is the **strict per-column median** across 3 independent trials (`N29`). `WA_log` and `WA_dsk` include **100% of compaction bytes written** (`DiskW_MiB / (passes * 15.47 MiB)`).

| Scale & Preload Layout | Moms | Batch | Med `mom/s` (`[min..max]`) | Med Early / Tip `mom/s` | Med `kv_ops/s` | Commits (`Compacts`, merged entries) | Med `c_p50 / p99` ms | Med `WA_log / WA_dsk` | Med `DiskR` MiB | Med `RepHit` | Med `HotHit` (`ns`) | `WO` Runs (`i->max->f`, final tiers) | `WO` RAM (`Bloom + Idx`) |
|---|---:|---:|---|---|---:|---|---:|---:|---:|---:|---:|---|---:|
| `0_clean` (`0` keys) | `60,000` | `4096` | **`68,134.4`** (`67.2k..69.1k`) | `63.7k / 73.3k` | `480,886` | `18` (`3`, `143K`) | `8.99 / 22.05` | `3.23x / 3.46x` | `5.16` | `67.9%` | `100.0%` (`80 ns`) | `0->9->9` (`T3x3,T4x3,T5x3`) | `0.51 MiB` (`0.28 + 0.23`) |
| `0_clean` (`0` keys) | `20,000` | `1024` | `31,879.8` (`31.6k..33.9k`) | `31.1k / 32.7k` | `225,005` | `20` (`10`, `103K`) | `5.26 / 22.94` | `3.80x / 4.08x` | `1.18` | `7.7%` | `100.0%` (`90 ns`) | `0->6->5` (`T3x2,T4x2,T5x1`) | `0.17 MiB` (`0.09 + 0.08`) |
| **`tip_40.4M` Layout A (`tiered12` — PASS)** | **`60,000`** | **`4096`** | **`35,107.6`** (`34.9k..35.4k`) | **`22.5k / 79.4k`** | **`247,786`** | **`18` (`6`, `2.50M`)** | **`11.04 / 25.08`** | **`6.53x / 7.20x`** | **`154.88`** | **`68.0%`** | **`100.0%` (`74 ns`)** | **`12->12->12`** (`T3x1,T4x5,T5x2,T7x3,T8x1`) | **`92.02 MiB`** (`52.73 + 39.29`) |
| `tip_40.4M` Layout A (`tiered12`)* | `20,000` | `1024` | `14,869.1` (`14.9k..15.0k`) | `9.6k / 33.8k` | `104,944` | `20` (`12`, `2.42M`) | `7.87 / 20.98` | `13.08x / 14.34x` | `148.42` | `7.9%` | `100.0%` (`83 ns`) | `12->12->6` (`T3x1,T5x1,T7x3,T8x1`) | `91.68 MiB` (`52.54 + 39.13`) |
| `tip_40.4M` Layout B (`equal12` — full-DB collapse)† | `60,000` | `4096` | `3,087.0` (`3.08k..3.10k`) | `1.58k / 69.5k` | `21,788` | `18` (`4`, `31.59M`) | `13.11 / 24.77` | `74.83x / 75.38x` | `3,248.96` | `67.9%` | `100.0%` (`73 ns`) | `12->12->10` (`T3x3,T4x3,T5x3,T8x1`) | `92.02 MiB` (`52.73 + 39.29`) |
| `tip_40.4M` Layout B (`equal12` — full-DB collapse)† | `20,000` | `1024` | `1,052.7` (`1.05k..1.06k`) | `0.53k / 33.1k` | `7,430` | `20` (`11`, `31.53M`) | `8.06 / 19.87` | `217.77x / 218.70x` | `3,233.47` | `7.8%` | `100.0%` (`78 ns`) | `12->12->6` (`T3x2,T4x2,T5x1,T8x1`) | `91.68 MiB` (`52.54 + 39.13`) |
| `tip_40.4M` Layout C (`equal4` — full-DB collapse)† | `60,000` | `4096` | `3,235.1` (`3.23k..3.24k`) | `1.66k / 70.3k` | `22,833` | `18` (`4`, `31.59M`) | `13.00 / 25.70` | `74.83x / 75.35x` | `3,238.73` | `67.9%` | `100.0%` (`76 ns`) | `4->10->10` (`T3x3,T4x3,T5x3,T8x1`) | `92.02 MiB` (`52.73 + 39.29`) |

*(\*On `tiered12` `batch = 1024` over only `20,000` momentums, the exact same `2.42M`-entry `T4->T5->T6->T7` cascade [a once-per-~1.1M-momentum event] is amortized over `20k` instead of `60k` momentums, dragging the 20k average to `14,869 mom/s` while post-cascade tip speed immediately returns to **`33,773.3 mom/s`**.)*
*(\†On non-quiescent `equal12` [`T7x12 >= fanout 4`] and `equal4` [`T7x4 >= fanout 4`], Commit #1 immediately heals the artificially non-quiescent state via a **one-time full-DB `31,428,756`-key [`3.29 GiB`] single-pass `T7 -> T8` merge taking `~18.5 s`** [`~1.70M keys/s`, `~180 MiB/s` end-to-end merge + 14-bit Bloom + CRC-32C + `fdatasync`, `~1.3 µs/mom` amortized over the `14.5M` momentums that produce `31.4M` keys]. Immediately after Commit #1 finishes collapsing `T7 -> T8`, steady-state tip replay hits **`69,478.5 mom/s` (`equal12`)** and **`70,281.5 mom/s` (`equal4`)**!)*
*(N33/N34 live-tip & small-batch notes: on real integrated `WriteOnceStore`, `batch = 256` measures `10,089 mom/s` clean / `7,204 mom/s` tip due to per-batch `fdatasync` overhead; at live tip [1 momentum per 10s via `flush_if_idle()`], single-momentum durability completes in `~20 ms` on macOS NVMe and cap-bound small-flush write amplification stays `~0.25–2 MiB` per 10s momentum while `WRITE_ONCE_MAX_RUNS = 12` bounds run count strictly forever.)* On the main network it was 13 MiB and more, until the hard cap stopped merging the two smallest neighbours (`docs/TEST_MIGRATION_LEDGER.md` 40.6). Since then large files are merged on a thread beside the commits, and 12 is the usual number of runs, with 32 as the limit (40.7).

#### 6.6.3 N25 Fresh-Process Isolated Tip-Scale Memory Footprint (Zero Preloader, Zero Cross-Scale Carryover)

Measured by launching fresh `tip_scale_gate` processes directly against the prebuilt `40.42M`-key fixtures (`state.db = 1,094.5 MiB` + `write_once/ = 3,294.6–3,295.0 MiB`) with `Hot = 512 MiB`, `Redb = 256 MiB`, `max_age = 250 ms`:

| Isolated Process Run (`tip_40.4M`) | Moms | Replay `mom/s` | `WO` Bloom RAM | `WO` Sparse Index RAM | `OpenRSS` (Store Open) | `CurRSS` (Post-Replay) | `ProcPeakRSS` (Process Max) | Telemetry Source |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| Layout A `tiered12`, `batch = 4096` (locked default) | `60,000` | `34,357.7` | `52.73 MiB` | `39.29 MiB` | **`198.7 MiB`** | **`228.1 MiB`** | **`275.6 MiB`** | `proc_pid_rusage(V4)` |
| Layout A `tiered12`, `batch = 1024` (12 compacts) | `20,000` | `14,692.4` | `52.54 MiB` | `39.13 MiB` | **`198.7 MiB`** | **`263.9 MiB`** | **`263.9 MiB`** | `proc_pid_rusage(V4)` |
| Layout B `equal12`, `batch = 4096` (31.4M full-DB merge) | `60,000` | `3,087.1` | `52.73 MiB` | `39.29 MiB` | **`141.7 MiB`** | **`198.1 MiB`** | **`406.9 MiB`** | `proc_pid_rusage(V4)` |

*(Even during a worst-case full-DB `31.43M`-key 12-way single-pass compaction, fresh-process peak RSS stays bounded at **`406.9 MiB`** and settles back to **`198.1 MiB`**; during normal quiescent `MAX_RUNS = 12` 60k-momentum replay with 6 compactions, isolated RSS opens at **`198.7 MiB`**, settles at **`228.1 MiB`**, and peaks at **`275.6 MiB`**!)*

#### 6.6.4 Mandatory Real `WriteOnceStore` Point-Lookup Workload (`200,000` Lookups via `FrontierView::get`, `14`-Bit `k = 10` Bloom at `tip_40.4M`)

Executed over **`31.43M–31.60M` live write-once keys** sampling uniformly at random across ALL 8 write-once prefixes (`89,560` random-hash keys + `10,440` 441 B `0x03||addr||0x02` account block bodies) without sorting. **`100,000 / 100,000` positive lookups returned `Ok(Some(_))`, `100,000 / 100,000` negative lookups returned `Ok(None)`, and `2,000 / 2,000` recent committed trace keys verified `Ok(Some(_))` on every post-replay probe.**

| Layout & Phase (`tip_40.4M`) | Active Runs (Tiers) | Pos `N` (`0x03\|\|0x02`) | Pos Throughput | Pos `p50 / p95 / p99` | Pos `DiskR` *(Cold vs Warm)* | Neg `N` | Neg Throughput | Neg `p50 / p95 / p99` | Neg `DiskR` | Empirical Bloom FP / Run | Empirical Bloom FP Any-Run |
|---|---|---|---:|---|---:|---:|---:|---|---:|---:|---:|
| **`tiered12` pre-replay (cold NVMe, 12 runs)** | **`12`** (`T3x1,T4x2,T5x3,T6x3,T7x2,T8x1`) | `100,000` (`10,440`) | **`14,845 /s`** | `84.58 / 111.71 / 126.79 µs` | **`1,277.22 MiB`** *(cold)* | `100,000` | **`1,227,924 /s`** | **`416 ns`** / `667 ns` / `8.38 µs` | `3.67 MiB` | **`0.121%`** *(theory `0.119%`)* | **`1.448%`** *(theory `1.419%`)* |
| `tiered12` post-replay (`b4096`, warm UBC)* | `12` (`T3x1,T4x5,T5x2,T7x3,T8x1`) | `100,000` (`10,440`) | `107,235 /s` | `9.08 / 10.17 / 17.42 µs` | `0.00 MiB` *(warm)* | `100,000` | `1,888,244 /s` | `375 ns` / `625 ns` / `8.29 µs` | `0.00 MiB` | **`0.119%`** | **`1.423%`** |
| **`tiered12` post-replay (`b1024`, cold NVMe)** | **`6`** (`T3x1,T5x1,T7x3,T8x1`) | `100,000` (`10,440`) | **`15,863 /s`** | `82.83 / 110.38 / 123.62 µs` | **`1,187.59 MiB`** *(cold)* | `100,000` | **`2,055,888 /s`** | **`250 ns`** / `459 ns` / **`708 ns`** | `1.91 MiB` | **`0.120%`** | **`0.720%`** *(theory `0.712%`)* |
| **`equal12` pre-replay (cold NVMe, 12×2.62M)** | **`12`** (`T7x12`) | `100,000` (`10,440`) | **`14,935 /s`** | `83.79 / 109.00 / 122.21 µs` | **`1,300.09 MiB`** *(cold)* | `100,000` | **`640,101 /s`** | **`583 ns`** / `875 ns` / `11.92 µs` | `15.34 MiB` | **`0.120%`** *(theory `0.119%`)* | **`1.434%`** *(theory `1.419%`)* |
| `equal12` post-replay (`b4096`, cold NVMe) | `10` (`T3x3,T4x3,T5x3,T8x1`) | `100,000` (`10,440`) | `22,131 /s` | `10.71 / 107.46 / 120.42 µs` | `786.06 MiB` *(partial cold)* | `100,000` | `2,138,104 /s` | `292 ns` / `542 ns` / `7.92 µs` | `0.34 MiB` | **`0.119%`** | **`1.178%`** |
| `equal12` post-replay (`b1024`, cold NVMe) | `6` (`T3x2,T4x2,T5x1,T8x1`) | `100,000` (`10,440`) | `26,361 /s` | `10.25 / 105.00 / 117.83 µs` | `622.00 MiB` *(partial cold)* | `100,000` | `3,070,746 /s` | `209 ns` / `458 ns` / `667 ns` | `0.17 MiB` | **`0.120%`** | **`0.719%`** |

*(\*On `tiered12` `b4096`, `pre-replay` read the same 100,000 deterministic keys immediately before replay, warming macOS UBC for `post-replay` [`0.00 MiB` `DiskR`]; the cold-NVMe rows [`tiered12` pre-replay `1,277.22 MiB`, `equal12` pre-replay `1,300.09 MiB`, and `tiered12` `b1024` post-replay `1,187.59 MiB`] are the true uncached NVMe baselines! Upgrading from 10-bit `k = 7` to 14-bit `k = 10` Bloom cut combined FP rate **`5.5x`** [`7.83%` across 10 runs -> **`1.43%` across 12 runs**] and sped up cold negative lookups **`1.7x–5.5x`** [`374k/s` -> **`640k–2.06M/s`**]!)*

#### 6.6.5 End-to-End Phase 1 Tip-Scale Comparison (`tip_40.4M`, Locked `4096 / 250 ms / 512M / 256M`, Strict Per-Column 3-Run Medians)

| Store Architecture | Status | Tip `mom/s` (`[min..max]`) | Early / Tip `mom/s` | vs `15k` Floor | `WA_log` / `WA_dsk` | `WO` RAM (`Bloom+Idx`) | Isolated `CurRSS` | Verdict |
|---|---|---|---:|---:|---:|---:|---:|---|
| P1b `full_redb` (`40.42M` in `redb`) | Implemented (superseded) | `3,403.6` (`3.38k..3.42k`) | `2.4k / 5.9k` | `0.23x` | `44.85x / 71.98x` | `0 MiB` | `570 MiB`* | **FAIL** |
| P1b `split_hash+blks` (unindexed log) | Mock upper bound | `72,182.6` (`72.1k..73.6k`) | `55.8k / 107.0k` | `4.81x` | `3.38x / 3.78x` | mock (`0`) | `556 MiB`* | *Upper bound only* |
| P1c Iter-1 `WriteOnceStore` (`10`-bit, `L0..L3`, 4 runs, 20k) | Implemented (superseded) | `34,212.5` (`33.9k..34.4k`) | `22.4k / 72.1k` | `2.28x` | `3.49x / 3.85x` | `76.76 MiB` | `177.6 MiB` | *Unbounded `L3` -> fixed* |
| **P1c Final `WriteOnceStore` (`14`-bit, `MAX_RUNS=12`, `tiered12`, 60k incl. 6 compacts)** | **Implemented (FINAL)** | **`35,107.6`** (`34.9k..35.4k`) | **`22.5k / 79.4k`** | **`2.34x`** | **`6.53x / 7.20x`** | **`92.02 MiB`** | **`228.1 MiB`** | **PASS (`10.31x` vs `full_redb`)** |

*(\*P1b `CurRSS` was measured in a multi-scale process containing preloader arena carryover; P1c `177.6–228.1 MiB` values are clean N25 fresh-process isolated measurements. Even while starting at the hard `MAX_RUNS = 12` ceiling AND paying `2.50M` compacted entries across 6 live universal compactions inside the `60,000`-momentum window, P1c Final beats Iter-1 [`35,107.6` vs `34,212.5 mom/s`], exceeds the `15,000 mom/s` floor by **`2.34x`**, and hits **`79.4k mom/s`** on tip-era blocks — **`1.59x` above the `50,000 mom/s` stretch target**!)*

---

## 7. Phase 5 B8 Headless Replay Checkpoint Results (`L0–L6.5`)

Executed on the reference host (**Apple M5 Max, 18 cores [6P + 12E], 48 GiB RAM**) via [`crates/zenon-genesis/examples/headless_replay.rs`](../crates/zenon-genesis/examples/headless_replay.rs) (`--release`, `RedbEngine`, locked `StoreConfig::default()`, 3-run median wall-clock **strictly including `consensus.stop()` + `chain.stop()` `fdatasync`**) over both frozen `ZNNA0001` archives in `test/.scratch/v1-baseline/`.

> [!IMPORTANT]
> **Phase 5 Consensus Parity Gate: 100.000% PASS (`0 / 0` `Momentum.Hash` / `Momentum.ChangesHash` diffs across ALL `30,999` post-genesis momentums and `26,297` account blocks!)**
> - **`alphanet_archive.bin` (`2..=30,000`):** `0` hash diffs, `0` `ChangesHash` diffs, exact tip hash `c38cb76d72335bfeb88efc838fb753bb0b4a1327b3a7aefca4654e52361317e5`.
> - **`dense_stress_archive.bin` (`2..=1,001`):** `0` hash diffs, `0` `ChangesHash` diffs, exact tip hash `aed06d33ecda1589dfb8c411e0fdcb9c24a70fa2a72381a179a27fad33c46e31`.
> - **Profiling Win:** B8 caught and eliminated 4 real integration bottlenecks before Phase 6 (`MomentumPool` per-momentum `store.drain()`, `put_consensus_batch` per-call `fdatasync`, `HeightLog` repeated CRC-32C `pread`s on frontier heights via `HotStateCache`, and `DelegationIndex` `H - 1` tick-boundary `HistoricalView` fallback + `DELEGATION_DETAIL_CACHE_CAP = 2016` + O(frontier - target) backward unwind), lifting Tier 2a from `327.7` -> **`12,313.8 mom/s`** (**30.8x Go / 16.9x v1**) and Tier 2b from `39.0` -> **`2,194.1 mom/s`** (**8.7x Go / 3.1x v1**).

| Benchmark (`--release`, 3-run median incl. `stop_flush`) | Parity (`Hash` / `ChangesHash` diffs) | Go `175f3056` | Rust v1 `b2ffbd0` | **v2 `--threads 1`** | **v2 `--threads 18` (Median)** | Speedup vs Go / v1 | Phase 8 Floor |
|---|---:|---:|---:|---:|---:|---:|---:|
| **Tier 2a Alphanet (`2..=30,000`, 29,999m / 16,278b)** | **0 / 0** | `400.4 mom/s` (`74.93s`) | `728.7 mom/s` (`41.17s`) | `8,421.2 mom/s` (`3.562s`) | **`12,313.8 mom/s`** (`2.436s`, `81.2 µs/m`, `stop_flush` `64.5 ms`) | **`30.8x` / `16.9x`** | `>= 15,000` |
| — Seg 1 (`2..=10,001`, 10,000m / 28b) | **0 / 0** | `1,702.4 mom/s` | `3,105.9 mom/s` | `14,101.4 mom/s` | **`26,535.7 mom/s`** (`37.7 µs/m`, `0.377s`) | **`15.6x` / `8.5x`** | `>= 30,000` |
| — Seg 2 (`10,002..=30,000`, 19,999m / 16,250b) | **0 / 0** | `289.6 mom/s` | `527.0 mom/s` | `7,009.4 mom/s` | **`9,721.2 mom/s`** (`102.9 µs/m`, `2.057s`) | **`33.6x` / `18.4x`** | `>= 10,000` |
| **Tier 2b Dense (`2..=1,001`, 1,000m / 10,019b)** | **0 / 0** | `250.9 mom/s` (`3.99s`) | `712.6 mom/s` (`1.40s`) | `1,651.3 mom/s` (`0.606s`) | **`2,194.1 mom/s`** (`0.456s`, `455.8 µs/m`, **`21,982 blk/s`**, `stop_flush` `47.4 ms`) | **`8.7x` / `3.1x`** | `>= 8,000` |

- **Raw 3-run timings (`--threads 18`):** `tier2a_alpha`: `2.432s / 2.436s / 2.438s` (`<0.25%` spread); `tier2b_dense`: `0.488s / 0.453s / 0.456s`.
- **Stage-2 pipelining gain:** `+46.2%` overall on Tier 2a (`+88.2%` on Seg 1), `+32.9%` on Tier 2b.
- **Phase 6/8 Performance Path:** Tier 2a is already within `18%` of the Phase 8 `15,000 mom/s` floor (Seg 2 within `2.8%` of `10,000 mom/s`); Phase 6 (`zenon-protocol` IBD fast-path bypassing `AccountPool` + Stage-4 allocation/verify trimming) targets closing the remaining gap to the Phase 8 Tier 2a (`>= 15,000 mom/s`) and Tier 2b (`>= 8,000 mom/s`) release gates.

---

## 8. Phase 8 Wave B2 — Final v2 Release Gate Results (Gates 3, 4, 5)

Measured on the reference host (§1: Apple M5 Max, 18 cores, 48 GiB, macOS 26.5.1, `rustc 1.100.1`, `go1.27.1`) on 2026-12-04/05 against the Phase 8 working tree on `8e689e3` (Waves A + B1 + B2, final code including the `RS-27` fix). All Rust binaries are `--release`. Raw logs and JSON results stayed out of the repository; the scratch tools are described next to each table so every number can be regenerated. Another unrelated 6-node Go fuzzer was running on the host (idle devnet nodes, `< 1%` CPU) during all measurements, and so were the interleaved A/B runs below.

> [!IMPORTANT]
> **Gate summary**
> - **Gate 3** (`BEND_MODE=native DEPTH=4 SHARDS=6 test/bend/run.sh`): Steps 0–5 PASS, Step 6 FAILS in 1 of 8 exhaustive tests. `bend 2.0.40`; `11/11` suites `ALL PROOFS CHECK` with `--check-only` and with the Lean 4.34.0 `--verdict` kernel (`302` laws); `208/208` witnessed mutants caught; `10/10` `bend_laws` node tests + `13/13` layer-local runners; `48/48` source-overlay faults caught with the working tree unchanged. Step 6: `70,308` sequences over 7 alphabets agree with the models; `exhaustive_rewards` differs on `28` of `4,680` sequences, every one containing `Undelegate -> AdvanceEpoch -> SettlePillar` in that order (shortest `x-3.4.5`, depth 3; CI runs `DEPTH=2`). The `rewards` model deviates from go-zenon here, not the node (§8.1).
> - **Gate 4:** Tier 2a PASS (`15,303.6 mom/s >= 15,000`), Tier 2b FAIL (`1,981.7 mom/s < 8,000`), `0 / 0` hash diffs on both archives; `SIGKILL` chaos PASS (`17` kill/restart cycles on release `znnd`, `0` lost committed momentums).
> - **Gate 5:** 6-node mixed fuzzers in §8.4 — all 10 phases ran across the two harnesses with `0` chain splits; open: a transient read of a rejected momentum on `rs1` at the unknown-spork boundary (harness `CRITICAL`, no split) and go-zenon-side liveness timeouts in the harnesses. Tier 3 local sync (§8.5) `12,239 mom/s` median over P2P-A with 2 seeds (`>= 10,000` floor met); DevP2P reaches `11,190 mom/s` only when both seeds are connected before the sync starts (2-seed median `8,538 mom/s`); `0` hash diffs, `0` stalls.
> - **Fixed in Wave B2:** `RS-27` (`docs/BUG_CATALOG.md`), a cold `znnd` sync that stalled 22–24 s at Alphanet `h = 27,070` re-reading and decoding the genesis momentum (fix in `zenon-store` `HeightLog` + `zenon-chain` `momentum/range.rs`, 2 regression tests, 4 mutations); also lifts Tier 2a from `~11.4k` to `~15.4k mom/s`. A harness race in `mixed_testnet_fuzzer` Phase 3 (`wait_contract_settle` assumed the embedded receive always lands in `conf_h + 1`) was fixed to wait for the confirmed paired receive.

### 8.1 Gate 3 — `exhaustive_rewards` at Depth >= 3: Model Gap, Not a Node Regression

- **What differs:** after `Undelegate` early in epoch `e`, then `AdvanceEpoch` and `SettlePillar`, the node pays the undelegated backer a share of epoch `e`'s delegation reward and the model pays `0` (`x-3.4.5`: that backer's deposit is `8,774,400,000` on the node and `6,854,400,000` in the model; the other backers receive correspondingly more in the model).
- **Why:** `test/bend/rewards/rewards.bend` settles epoch `e` from one end-of-epoch snapshot taken at `AdvanceEpoch` (law `settle_uses_epoch_snapshot`). go-zenon `consensus/api.go` `GetPillarDelegationsByEpoch` samples the delegations at **every election tick** of the epoch (12 ticks of 300 s per 1-hour epoch; tick `t` uses the last momentum before the end of tick `t - 2`), merges them and divides by the tick count. A change made in the first tick of epoch `e` is therefore counted by 10 of its 12 ticks, which is what the node computes.
- **Evidence that the node matches go-zenon:** (1) go-zenon's golden `TestConsensus_2` (`vm/embedded/tests/pillar_test.go`) records epoch-1 weights `1.7e12 / 0.6e12` for a delegation made at height 541 (4 of 12 ticks), not the end-of-epoch `0.9e12 / 1.4e12`. (2) The new `crates/zenon-node/tests/pillar_epoch_parity.rs` ports `TestConsensus_1` and `TestConsensus_2` under the Go test package's `init()` constants and asserts every `PillarEpochHistory` tuple **and** the uncollected pillar rewards of all 8 genesis accounts. Those values were obtained by running the same scenarios on go-zenon `175f3056` (overlay test, checkout unchanged), e.g. User1 `27,590,400,000`, and the node reproduces them exactly. Mutation `p8c_epoch_delegations_end_of_epoch_snapshot` (the model's semantics put into the node) is caught. (3) v1 (`b2ffbd0`) fails `x-3.4.5` with byte-identical node and model lines, so this is not a v2 regression; these sequences had simply never been run at depth >= 3.
- **Status: open.** Correcting the model means re-modelling per-tick averaging in `rewards.bend`, restating `settle_uses_epoch_snapshot` and re-proving the laws built on `EpochSnap` (`83` references in `PROOF.bend`). That is a Bend change in its own right that needs its own review, so it was not attempted here. `DEPTH=2` (CI) stays green.

### 8.2 Gate 4 — Tier 2a / Tier 2b Offline Replay (`headless_replay`, Final Code)

`target/release/examples/headless_replay --data-dir test/.scratch/v1-baseline --only all --threads 18 --repeats 3` (and `--threads 1 --repeats 1`). Wall clock includes `consensus.stop()` + `chain.stop()` `fdatasync`, as in §7.

| Benchmark | Parity (`Hash` / `ChangesHash` diffs) | Go `175f3056` | Rust v1 `b2ffbd0` | **Phase 8 v2 `--threads 18` (3-run median)** | v2 `--threads 1` | Speedup vs Go / v1 | Floor | Verdict |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| **Tier 2a Alphanet (`2..=30,000`, 29,999m / 16,278b)** | **0 / 0** (tip `c38cb76d…`) | `400.4` | `728.7` | **`15,303.6 mom/s`** (`1.960 s`, `65.3 µs/m`, `stop_flush` `79–83 ms`) | `9,401.9` (`3.191 s`) | **`38.2x` / `21.0x`** | `>= 15,000` | **PASS** |
| — Seg 1 (`2..=10,001`) | **0 / 0** | `1,702.4` | `3,105.9` | `24,455.4` | — | `14.4x` / `7.9x` | `>= 30,000` | FAIL |
| — Seg 2 (`10,002..=30,000`) | **0 / 0** | `289.6` | `527.0` | `12,891.3` | — | `44.5x` / `24.5x` | `>= 10,000` | PASS |
| **Tier 2b Dense (`2..=1,001`, 1,000m / 10,019b)** | **0 / 0** (tip `aed06d33…`) | `250.9` | `712.6` | **`1,981.7 mom/s`** (`0.505 s`, `504.6 µs/m`, **`19,855 blk/s`**, `stop_flush` `53–55 ms`) | `1,487.8` (`0.672 s`) | **`7.9x` / `2.78x`** | `>= 8,000` | **FAIL** |

- Raw `--threads 18` timings: `tier2a_alpha` `1.964 / 1.960 / 1.953 s`; `tier2b_dense` `0.520 / 0.502 / 0.505 s`.
- **Interleaved A/B in identical conditions** (each binary 2 x 3 runs, medians): Phase 5 `0e26d2a` Tier 2a `11,344.9 / 11,420.2`, Tier 2b `1,969.0 / 2,017.5`; Wave B1 (pre-`RS-27`) Tier 2a `11,378.5 / 11,418.1`, Tier 2b `1,921.4 / 1,988.1`; final Tier 2a `15,417.8 / 15,433.8`, Tier 2b `1,967.8 / 1,986.6`. So `RS-27` accounts for the Tier 2a gain (`+35%`; Seg 2 `~8.97k -> ~12.98k`), and Tier 2b is unchanged since Phase 5. The §7 Phase 5 figures (`12,313.8` / `2,194.1`) were measured under other host conditions; in the same conditions as above the Phase 5 binary gives `~11.35k` / `~2.01k`.
- Profile of the pre-fix Tier 2a replay (`sample`): `658` of `1,297` samples in `apply_and_commit_preverified` were under `UpdatePillar -> compute_detailed_pillar_reward -> ElectionManager::epoch_delegations_at -> get_momentum_before_time`, and `630` of those in `deserialize_momentum` of the genesis momentum.
- The `>= 2.0x go-zenon-v1` clause of the Tier 2a floor was not measured: go-zenon-v1 has no `ZNNA0001` archive replayer, and its only published figure is the public-sync `~5,800 mom/s` (§4.4), which is not comparable with an offline replay.
- The Phase 1 `tip_scale_gate` was not re-run. The only `zenon-store` change since §6.6 is the read-side `HeightLog` height-1 momentum cache of `RS-27`.

### 8.3 Gate 4 — Subprocess `SIGKILL` Chaos on Release `znnd`

A brand-new release `znnd` cold-syncs `alphanet_archive.bin` (`1..=30,000`, Alphanet genesis, mainnet params) over loopback from a release `znnd` seed (§8.5). The driver polls `ledger.getFrontierMomentum` every 5 ms and sends `kill -9` once the observed frontier passes each target. It then clones the killed data dir (APFS `cp -c`) and opens the clone exactly as `znnd` does: `VersionedStore::open_redb` crash recovery, `Chain::init` index bootstrap + `ChainCache::verify_aligned`, `ConsensusImpl::init`. Then it restarts `znnd` on the original killed directory, so `znnd` performs its own recovery, and continues. At the end all 30,000 momentum hashes are compared with the archive.

| Run | Cycles | Observed RPC frontier at each kill | Recovered (durable) frontier | Durable age at kill | Restart -> RPC | Final |
|---|---:|---|---|---:|---:|---|
| DevP2P | `10` | `2,074 / 6,007 / 10,056 / 14,122 / 18,150 / 20,560 / 22,004 / 24,060 / 26,019 / 28,096` | `1 / 4,097 / 8,193 / 12,289 / 16,385 / 19,922 / 20,802 / 22,612 / 25,172 / 27,071` | `0.084–0.209 s` (first kill: before the first flush) | `0.167–0.263 s` | `h = 30,000`, tip `c38cb76d…`, `0 / 30,000` hash diffs |
| P2P-A (`P2PBackend: libp2p`) | `7` | `3,105 / 9,120 / 15,036 / 19,500 / 21,046 / 23,069 / 27,018` | `1 / 7,170 / 11,266 / 15,362 / 20,281 / 21,561 / 24,065` | `0.160–0.333 s` (first kill: before the first flush) | `0.175–0.264 s` | `h = 30,000`, tip `c38cb76d…`, `0 / 30,000` hash diffs |

- **Every recovery** reopened the store cleanly. The frontier height and hash were equal across nom, `ChainCache`, `DelegationIndex`, `SporkIndex` and `TimestampIndex`; the recovered frontier hash equals the archive hash at that height; and the first RPC answer after restart is the recovered frontier. No momentum the RPC had shown more than `0.34 s` before the kill was lost, which matches the Stage-5 `max_age = 250 ms` trigger plus flush latency. The count trigger shows as exact `4,096`-momentum batch boundaries (`4,097`, `8,193`, `12,289`, `16,385`; `7,170`, `11,266`, `15,362` over P2P-A). Momentums that were staged in memory but not yet flushed (`638–4,138` per kill after the first) were re-synced from the seed, as designed (B3).
- Producing-validator `SIGKILL` recovery is covered by Phase 7A of both fuzzers (§8.4).

### 8.4 Gate 5 — 6-Node Mixed-Validator Fuzzers

Both harnesses were run with the final release `znnd` (`znnd-rs-v2-final4`), `go-zenon/dev` `175f3056` and `go-zenon-v1` `124b4ce` built with `GOTOOLCHAIN=local go build -o /tmp/zenon-gate5/…` (both Go checkouts' `git status` unchanged), seed `1337`. Each was resumed with `--start-phase N` on the same work dir when a liveness timeout stopped it (below), so every phase ran on one continuous chain per harness.

**A. In-tree harness, 3 `go-zenon/dev` + 3 `zenon-rs` v2** (`crates/zenon-node/examples/mixed_testnet_fuzzer`, `--abi-fuzz-rounds 240`; this one does the Go-vs-Rust accept/reject differentials):

| Phase | Result |
|---|---|
| 1 Bootstrap (DevP2P) | PASS — 6 nodes peered, `h = 10` identical, pre-DP/pre-PTLC/non-spork refusals identical |
| 2 Spork ladder | PASS — live `Libp2pSpork` cutover at `h = 20` (DevP2P -> P2P-A/go-libp2p), DP `v1 -> v2` exact at `31 -> 32`, S-7/S-7b, PR #174/#179/#339/#346, all 8 sporks enforced |
| 3 All 12 contracts + WS | PASS — 12/12 (with the `wait_contract_settle` race fixed, §8 summary), WebSocket parity |
| 4 Regressions / ABI / RPC | PASS — `27/27` verifier cases, `240/240` ABI mutations identical (`222` both-rejected, `18` both-accepted), 500-call batches `200`/`200`; `accountPool` miss probe `rs1` RSS `+4.7 MiB` over `1,500 x 3` unseen-address RPCs (`<= 30 MiB` threshold) |
| 5 Chaos | PASS — `15/15` simultaneous Go-vs-Rust double-spends converged on one winner, duplicate-token race clean, congestion burst `46/72` confirmed with `nextFusionPrice 1000 -> 1100`, `0` splits |
| 6 Rogue P2P-A peer | `0` panics, `0` splits; 2 `MEDIUM` harness findings: against **both** `go1` and `rs1` the rogue session was established but cut after `3` frames (`7` failed writes) before either node requested its bad-pubkey blocks, so PR #350 coverage was incomplete on both implementations alike |
| 7 SIGKILL / halt / quorum | PASS — `rs2` + `go2` `SIGKILL`ed mid-flight, all 6 converged at `h = 222`; full halt + staggered restart; 4-node stop/rejoin converged at `h = 229` |
| 8 3v3 partition | 8A built true competing forks from `h = 230` (Go island vs Rust island). The harness's 210 s wait timed out because go-zenon's election schedule gave the Go island few slots (e.g. 6 consecutive Rust-pillar slots). On heal (resume, now waiting for convergence) **`rs1`/`rs2`/`rs3` rolled back their 7-momentum fork (`230..236`) and converged onto the Go chain**; all 6 verified `1..242`. The re-run partition then failed the harness's 60 s peer check on the **Go** island (go-libp2p re-peering), so 8B (Go reorgs onto Rust) did not run in this harness; it did in harness B |
| 9 Cold cross-implementation sync | PASS — `rs-cold <- go1` and `go-cold <- rs1` synced `1..248` bit-for-bit (all sporks + reorged history) |
| 10 Unknown spork halt | PASS — all 6 halted at `h = 255` (`enforcementHeight = 256`), S-4c restart refusal on Go and Rust |

Production: Go `135`, Rust `112` momentums.

**B. go-zenon-v1's harness in 3-way mode, 2 `go-zenon/dev` + 2 `go-zenon-v1` + 2 `zenon-rs` v2** (`cmd/mixed-testnet-fuzzer --ref-znnd --v1-znnd --rs-znnd`; its accept/reject differentials and embedded-state dumps compare `ref1` with `v1_1`, so `rs1`/`rs2` are covered by the all-node per-height `Hash`/`ChangesHash` agreement checks, by producing, by being `SIGKILL`ed and by the partitions):

| Phase | Result |
|---|---|
| 1–2 | PASS — DevP2P bootstrap, live `Libp2pSpork` cutover at `h = 22` with all 6 peered on libp2p (go-libp2p + P2P-A), DP exact at `33 -> 34`, all 8 sporks |
| 3 | PASS — 12/12 contracts (all 32 Bridge/Liquidity methods), WebSocket parity |
| 4 | PASS — `28/28` verifier rules, `360/360` ABI mutations (`338`/`22`), `72` RPC probes (`0` error-class diffs) |
| 5 | **Not completed** — stopped twice by the harness's 45 s "next height" wait (`h = 237`, `h = 246`) with all 6 nodes on the same tip: the slots belong to the Phase 3 7th pillar, which no node runs, and once `ref2` (go-zenon) skipped its own slot (`"current time is before start time"`, its timer fired a few ms early). go-zenon-v1's harness cannot be changed here (read-only), so Phase 5 was skipped on resume; the double-spend/congestion coverage comes from harness A |
| 6 | PASS — 0 panics, 0 splits (rogue go-libp2p peer served the bad-pubkey blocks to `v1_1`/`ref1` and was dropped) |
| 7 | PASS — `ref2` + **`rs1` `SIGKILL`ed** mid-flight, all 6 converged at `h = 255`; full halt + staggered restart; 4-node stop/rejoin at `h = 263` |
| 8 | PASS (second attempt; the first failed the harness's 60 s peer check on the go-zenon island) — 8A: island B (`v1_2`, `rs1`, `rs2`) reorged off its fork at `h = 270` onto island A (`ref1`, `ref2`, `v1_1`), converged at `h = 279`; 8B: island A reorged onto island B's chain at `h = 281`, converged at `h = 290` |
| 9 | PASS — `v1-cold <- ref1` and `ref-cold <- v1_1` synced `1..292` bit-for-bit (chain co-produced by `rs1`/`rs2`) |
| 10 | **CRITICAL finding (harness), not a consensus split** — see below |

Production: ref `95`, v1 `95`, rs `101` momentums; `0` chain splits and `0` state divergences in every phase.

**Phase 10 finding (open).** The unknown spork was enforced at `h = 300`; every node stopped at `299`, but `rs1` was the scheduled producer for that slot. It built momentum `300`, and its momentum pool rejected it ("can't insert momentum … detected unimplemented spork(s)") twice (`08:26:50`, `08:27:20`). One of the harness's 250 ms frontier polls still saw `300` on `rs1` during one of those attempts, so it recorded "crossed unknown spork height". `rs1` never committed `300`: no `Momentum inserted` line, the harness's own 15 s re-check saw `<= 299`, and a restart reopens at `h = 299` (`751bf1b4…`, the common tip). Cause: like go-zenon, `MomentumPool::add_momentum_transaction` writes first and checks sporks after, rolling back on failure. go-zenon commits to LevelDB and rolls back within a millisecond or so. v2 stages the momentum (visible to readers through `AtomicView<PinnedStagedView>`), and its rollback `VersionedStore::pop_to` first `drain()`s Stage 5, so the rejected momentum is flushed and visible for that fsync-bound window before it is popped. No consensus effect (peers apply the same check and nothing is broadcast), but readers can briefly see a momentum that is never committed. Suggested fix (storage layer, needs the `storage_overlay` suite): discard an unflushed staged tail instead of drain-then-pop, or run the spork gate before staging while keeping go-zenon's error precedence.

### 8.5 Gate 5 — Tier 3 Local Deterministic Loopback Sync

The seed's `nom/` is written by a copy of `headless_replay` that keeps its store directory: Alphanet `1..=30,000`, `0 / 0` diffs, opened by release `znnd` as is. The second seed is an APFS clone with its own network key. A fresh release `znnd` with `MinConnectedPeers = 1` and `Seeders`/`BootstrapPeers` pointing at the seed(s) syncs to `h = 30,000`. The driver polls the frontier every 10 ms, captures stacks with `sample` on any stall over 2 s, and finally compares all 30,000 hashes with the archive. 3 runs per configuration (final code):

| Transport | Seeds | Sync rate, first progress -> tip (3 runs) | Median | Process start -> tip | Start -> first progress | Hash diffs | Stalls > 1 s |
|---|---:|---|---:|---|---:|---:|---:|
| DevP2P (legacy RLPx `/eth/61`) | 1 | `8,395.1 / 8,478.7 / 8,522.5 mom/s` | `8,478.7` | `8.04–8.12 s` | `4.52–4.54 s` | `0 / 90,000` | `0` |
| DevP2P | 2 | `8,300.7 / 11,189.7 / 8,538.1 mom/s` (runs 1 and 3 synced from one peer: the second seed connected after the sync started) | `8,538.1` | `7.21–8.13 s` | `4.52–4.55 s` | `0 / 90,000` | `0` |
| P2P-A (`/znn/eth/1`, Noise XX + Yamux) | 1 | `8,459.8 / 8,481.8 / 8,495.3 mom/s` | `8,481.8` | `8.05–8.07 s` | `4.51–4.54 s` | `0 / 90,000` | `0` |
| **P2P-A** | **2** | **`12,398.0 / 12,238.5 / 12,236.8 mom/s`** | **`12,238.5`** | `2.99–6.96 s` | `0.54–4.54 s` | `0 / 90,000` | `0` |

- **Floor** (`>= 10,000 mom/s` sustained over the full archive with 2 local seeds, `0` diffs, `0` stalls): met over P2P-A (`12,239 mom/s`, every run). DevP2P reaches `11,190 mom/s` when both seeds are connected before the sync starts, but the sync runs at the single-peer `~8.4–8.5k` when the second seed connects after it started (2 of 3 runs), so the DevP2P 2-seed median is `8,538 mom/s`. Counting from process start, whole runs are `3,688–4,312 mom/s` when the sync trigger takes `~4.5 s` (store open, peer handshake and the downloader's sync trigger), and `10,016 mom/s` in the one run where the sync started `0.54 s` after launch. Single-peer 1-second windows dip to `~6.1–6.3k mom/s` in the densest Alphanet stretch (`19k–21k`, which holds `~5,900` of the `16,278` blocks).
- **Bug found (`RS-27`):** before the fix every cold sync stalled 22–24 s at `h = 27,070`, deterministically (`22.3 s` with `sample` attached: `1,349` of `1,453` samples in `HeightLog::read_record_at_epoch` reading the 16 MiB genesis record under `UpdatePillar -> ... -> get_momentum_before_time`). The pre-fix DevP2P single-seed sync rate was `1,054 mom/s` (first progress -> tip `28.5 s`).
- **Public Alphanet genesis-to-tip** (reported, not gated) was not run in this wave.

### 8.6 Gates 1–3 Re-Verification on the Final Code

After the last Wave B2 code change (`RS-27` fix, `HeightLog::pin_epoch`, `pillar_epoch_parity.rs`, harness fix):

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` / `grep -rn "bend-faults\|bend_faults\|BEND_FAULTS" crates/` | clean / `0` hits |
| `python3 scripts/check_dag.py --phase 8` + `--self-test` | PASS: `16` crates, `15` direct deps, `Cargo.lock` `73` external, `0` duplicates, `37` SHA-pinned actions |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| `BEND_MODE=native cargo test --locked --workspace --all-targets` + `--doc` | `2,044` passed, `0` failed, `0` ignored (`59` binaries) + `1` doctest |
| `python3 test/bend/node_faults.py --check` | `48` faults, every anchor unique |
| `scripts/mutate_check.py` | `p8` `48/48`, `p6` `35/35`, `p7` `60/60`, `p1a` `26/26`, `p1b` `10/10`, `p1c` `13/13`, `p2a` `10/10`, `p2b` `19/19`, `p3` `20/20` caught (`316/316` across all 13 specs) |
| `BEND_MODE=native DEPTH=4 SHARDS=6 test/bend/run.sh` (`29 min 8 s`; first run `31 min 34 s`) | identical to §8 summary: `22/22` `ALL PROOFS CHECK` (11 `--check-only` + 11 `--verdict`), `208/208` mutants, `10/10` + `13/13` node runners, `48/48` faults with the tree unchanged; Step 6 `70,308` sequences clean, `exhaustive_rewards` the same `28` sequences (§8.1) |

---

## 9. Full Sync Of The Live Mainnet (2026-12-28)

A new, empty node joined the public network over the legacy P2P stack with the default settings, and downloaded the whole chain. It had no wallet and no pillar key. Same host as in section 1. The peers set much of the speed, so `go-zenon-v1` `5bc3368` did the same on the same day.

| | `go-zenon-v1` `5bc3368` | `zenon-rs` `0369187d` | `zenon-rs` `8a005e9d` |
|---|---:|---:|---:|
| Tip | `14,915,967` | `14,916,324` | `14,916,987` |
| Time to the tip | `63 min 33 s` | `26 min 9 s` | `29 min 59 s` |
| Momentums per second | `3,911` | `9,507` | `8,290` |
| Largest resident memory | `1.12 GiB` | `1.46 GiB` | `1.19 GiB` |
| CPU time | `88 min` | `34 min` | not measured |
| Disk | `13.7 GiB` | `27.0 GiB` | `26.9 GiB` |
| Stop, start and other load | none | none | stopped and started at height `9,000,000`; test networks of 6 nodes ran beside it |

- **JSON-RPC at the tip:** `go-zenon-v1` and `zenon-rs` `0369187d`, each on the chain that it had synced, got the same `279,839` questions of 51 methods: `190,000` random momentums and account-blocks, `1,300` addresses, all pillars. All answers were equal, byte for byte.
- **Where it is slower than `go-zenon-v1`:** a start on the whole chain takes `40` to `60` s with a cold cache, against `10` s. The node reads all of `nom/history` for the timestamps.
- **Disk:** patches, momentums and the index of what is written once are not compressed.
- **Written to the disk:** measured in a second pair of runs on the same day, below.
- Around height `11,770,000` every run is slow for some `25` s, that of `go-zenon-v1` too. The momentums there have many blocks.
- The figures of section 8 are of an older version with other sizes of its caches.

The second pair of runs, one after the other. `zenon-rs` had the machine for itself, and a test network of 6 nodes ran beside `go-zenon-v1`, which was as fast as in its first run. The figures are those of macOS for the process (`proc_pid_rusage`) up to the tip:

| | `go-zenon-v1` `5bc3368` | `zenon-rs` `ed816eac` |
|---|---:|---:|
| Tip | `14,918,711` | `14,918,437` |
| Time to the tip | `60 min 51 s` | `33 min 18 s` |
| Momentums per second | `4,086` | `7,468` |
| Largest resident memory | `1.26 GiB` | `1.24 GiB` |
| CPU time | `81 min` | `32 min` |
| Written by the program | `166 GiB` | `113 GiB` |
| Written to the disk | `144 GiB` | `279 GiB` |
| Disk | `13.8 GiB` | `26.9 GiB` |

`redb` writes pages of 4 KiB. The memory pages of this machine have 16 KiB, and macOS writes whole ones: 4 KiB at random places cost 4 times as much on the disk, 16 KiB what they are. A machine with memory pages of 4 KiB should write about what the program does. That was not measured.
