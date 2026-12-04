# `docs/TEST_MIGRATION_LEDGER.md` — Complete v1 -> v2 Test Suite Migration Ledger (B9)

- **Baseline Reference:** `zenon-rs` (`b2ffbd0`, 14 workspace crates; excludes dev-only `crates/zenon-testkit` added in Commit 0).
- **Frozen v1 Inventory Totals:** **`215` test files/modules**, **`1,644` `#[test]` / `#[tokio::test]` functions**, **`111,377` test LOC** (`36,289` inline `#[cfg(test)]` + `46,665` `#[cfg(test)] mod` files in `src/` + `28,423` `tests/` integration tests; plus `7,146` LOC in `crates/zenon-node/examples/mixed_testnet_fuzzer/` tracked separately below). Note: `scripts/loc_audit.py` reports `111,409` total test LOC (`36,321` inline) because its token-accurate lexer also counts `32` lines of `#[cfg(test)]`-gated helper hooks in files without inline `#[test]` functions (`zenon-chain` +5, `zenon-node` +6, `zenon-p2p` +18, `zenon-protocol` +1, `zenon-vm` +2).

## 1. Strict Test-Preservation Governance Rules

1. **Zero Silent Deletions:** NO test file, inline `#[cfg(test)]` module, or individual `#[test]` function may be deleted, `#[ignore]`d, or weakened in Phases 0–8 without:
   - Updating its exact row in this ledger (`ACTIVE_V1` -> `KEEP` / `PORTED -> <new path>` / `OBSOLETE (<reason + behavioral replacement>)`), AND
   - Obtaining explicit **Fable 5.2 xHigh** review sign-off on that phase PR.
2. **LOC Target Independence:** The `-50%` production code-only LOC reduction target (`scripts/loc_audit.py`) NEVER counts test LOC and NEVER justifies removing or thinning test coverage.
3. **Golden-Vector & Formal Inviolability:** All 13 `testdata/vectors/*.json` oracle suites (`oracle_parity.rs`), all 10 `NODE_TESTS` + 8 `EXHAUSTIVE_TESTS` in `bend_laws.rs`, and the 6-node `mixed_testnet_fuzzer` MUST remain 100% intact across the entire v2 migration.

## 2. Per-Crate Frozen v1 Test Summary

| Crate | Test Files / Mods | `#[test]` Count | Inline `#[cfg(test)]` LOC | `src/` Test Mod LOC | `tests/` LOC | Total Test LOC |
|---|---:|---:|---:|---:|---:|---:|
| `zenon-abi` | 5 | 38 | 847 | 1918 | 829 | 3594 |
| `zenon-app` | 12 | 68 | 1364 | 0 | 298 | 1662 |
| `zenon-chain` | 13 | 152 | 4308 | 3808 | 980 | 9096 |
| `zenon-common` | 24 | 144 | 1825 | 3479 | 1413 | 6717 |
| `zenon-consensus` | 13 | 44 | 681 | 0 | 2932 | 3613 |
| `zenon-genesis` | 3 | 41 | 2 | 1863 | 353 | 2218 |
| `zenon-node` | 37 | 473 | 1635 | 17716 | 12257 | 31608 |
| `zenon-nom` | 2 | 49 | 0 | 0 | 2982 | 2982 |
| `zenon-p2p` | 22 | 132 | 8219 | 0 | 1251 | 9470 |
| `zenon-pillar` | 12 | 34 | 104 | 2875 | 0 | 2979 |
| `zenon-pow` | 3 | 39 | 829 | 0 | 680 | 1509 |
| `zenon-protocol` | 36 | 218 | 921 | 12577 | 0 | 13498 |
| `zenon-vm` | 30 | 169 | 15552 | 1026 | 3854 | 20432 |
| `zenon-wallet` | 3 | 43 | 2 | 1403 | 594 | 1999 |
| **TOTAL (14 crates)** | **215** | **1644** | **36289** | **46665** | **28423** | **111377** |

*(Separate non-test example harness: `crates/zenon-node/examples/mixed_testnet_fuzzer/{cluster,main,phases_contracts,phases_faults,phases_fuzz,rpc_client}.rs` = `6` files, `7,146` LOC — Status: `ACTIVE_V1`, Disposition: `KEEP & EXTEND` for Gate 5 3-way Go/go-zenon-v1/zenon-rs v2 fuzzer.)*

## 3. Complete File & Module Inventory (All 215 Entries)

| # | Crate | File / Module | Kind | Test Count | Test LOC | Status | v2 Migration Disposition |
|---:|---|---|---|---:|---:|---|---|
| 1 | `zenon-abi` | `crates/zenon-abi/src/constants/embedded.rs` | `inline_cfg_test` | 2 | 102 | `PORTED_V2` | Phase 0b: ported 2/2 onto `const U256` (zero `LazyLock<BigInt>`; zero weakened assertions) |
| 2 | `zenon-abi` | `crates/zenon-abi/src/abi/mod.rs` | `inline_cfg_test` | 22 | 1061 | `PORTED_V2` | Phase 0b: ported 15/15 + added 7 `zenon-testkit` shrinking props (`u256` wrap, `bool` strict padding, inline `string[2]` `virtualArgs` quirk, Issue #269 alias budget, PR #339 repack/trailing bytes, fixed-bytes/array bounds, malformed fuzz) |
| 3 | `zenon-abi` | `crates/zenon-abi/src/definition/mod.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 0b: kept `#[cfg(test)] mod tests;` unchanged |
| 4 | `zenon-abi` | `crates/zenon-abi/src/definition/tests.rs` | `src_test_mod` | 18 | 2229 | `PORTED_V2` | Phase 0b: ported 15/15 onto stack `I512`/`U256` (+ `bigint_string` `>= 2^512` overflow rejection) + added 3 `zenon-testkit` shrinking props (`le_u64` vs `be_u64` keys, PR #236 sub-range isolation, tombstone/bridge fail-closed) |
| 5 | `zenon-abi` | `crates/zenon-abi/tests/oracle_parity.rs` | `integration_test` | 6 | 830 | `PORTED_V2` | Phase 0b: ported 6/6 golden-vector suites onto `I512` & `zenon-common` hex (0 assertions weakened) |
| 6 | `zenon-app` | `crates/zenon-app/src/action_license.rs` | `inline_cfg_test` | 1 | 14 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 7 | `zenon-app` | `crates/zenon-app/src/action_version.rs` | `inline_cfg_test` | 1 | 14 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 8 | `zenon-app` | `crates/zenon-app/src/cli.rs` | `inline_cfg_test` | 12 | 262 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 9 | `zenon-app` | `crates/zenon-app/src/config.rs` | `inline_cfg_test` | 14 | 416 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 10 | `zenon-app` | `crates/zenon-app/src/flags.rs` | `inline_cfg_test` | 8 | 183 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 11 | `zenon-app` | `crates/zenon-app/src/goflag.rs` | `inline_cfg_test` | 7 | 161 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 12 | `zenon-app` | `crates/zenon-app/src/libznn.rs` | `inline_cfg_test` | 5 | 49 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 13 | `zenon-app` | `crates/zenon-app/src/manager.rs` | `inline_cfg_test` | 1 | 11 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 14 | `zenon-app` | `crates/zenon-app/src/manager_libznn.rs` | `inline_cfg_test` | 2 | 29 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 15 | `zenon-app` | `crates/zenon-app/src/bin/devnet_keygen.rs` | `inline_cfg_test` | 5 | 191 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 16 | `zenon-app` | `crates/zenon-app/src/bin/genesishash.rs` | `inline_cfg_test` | 3 | 34 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 17 | `zenon-app` | `crates/zenon-app/tests/cli_smoke.rs` | `integration_test` | 9 | 298 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 18 | `zenon-chain` | `crates/zenon-chain/src/account_pool.rs` | `inline_cfg_test` | 0 | 56 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 19 | `zenon-chain` | `crates/zenon-chain/src/account_pool_tests.rs` | `src_test_mod` | 61 | 3808 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 20 | `zenon-chain` | `crates/zenon-chain/src/acknowledgement_recency.rs` | `inline_cfg_test` | 10 | 629 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 21 | `zenon-chain` | `crates/zenon-chain/src/chain.rs` | `inline_cfg_test` | 9 | 566 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 22 | `zenon-chain` | `crates/zenon-chain/src/chain_cache.rs` | `inline_cfg_test` | 4 | 704 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 23 | `zenon-chain` | `crates/zenon-chain/src/interface.rs` | `inline_cfg_test` | 0 | 7 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 24 | `zenon-chain` | `crates/zenon-chain/src/momentum_pool.rs` | `inline_cfg_test` | 13 | 519 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 25 | `zenon-chain` | `crates/zenon-chain/src/cache/store.rs` | `inline_cfg_test` | 6 | 352 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 26 | `zenon-chain` | `crates/zenon-chain/src/cache/storage/db.rs` | `inline_cfg_test` | 13 | 590 | `ACTIVE_V1` | PORTED -> `crates/zenon-store` `ChainCache` table tests (Phase 1/2: preserve PR #344 & 1-byte `[0x01]` empty-value semantics) |
| 27 | `zenon-chain` | `crates/zenon-chain/src/momentum/ledger_store.rs` | `inline_cfg_test` | 11 | 416 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 28 | `zenon-chain` | `crates/zenon-chain/src/account/store.rs` | `inline_cfg_test` | 11 | 293 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 29 | `zenon-chain` | `crates/zenon-chain/src/account/mailbox/mailbox.rs` | `inline_cfg_test` | 10 | 176 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 30 | `zenon-chain` | `crates/zenon-chain/tests/oracle_parity.rs` | `integration_test` | 4 | 980 | `ACTIVE_V1` | KEEP (Golden-vector differential conformance gate; zero assertions may weaken) |
| 31 | `zenon-common` | `crates/zenon-common/src/bytes.rs` | `inline_cfg_test` | 4 | 88 | `PORTED_V2` | Phase 0a: ported 4/4 tests onto `WireInt`/`U256`/`I512` (zero `BigInt`; zero weakened assertions) |
| 32 | `zenon-common` | `crates/zenon-common/src/crypto.rs` | `inline_cfg_test` | 9 | 216 | `PORTED -> crates/zenon-common/src/crypto/{mod,blake2b,ripemd160}.rs` | Phase 0a/1a: expanded 7 -> 11 tests (`9` in `crypto/mod.rs` incl. `Sha3Stream` parity + `1` RFC 7693 BLAKE2b + `1` official RIPEMD-160 vectors) |
| 33 | `zenon-common` | `crates/zenon-common/src/errors.rs` | `inline_cfg_test` | 5 | 115 | `PORTED_V2` | Phase 0a: ported 4/4 + added `define_error!` (`#[from]`/`#[source]`) test (`5` unit + `1` doctest; zero `thiserror`) |
| 34 | `zenon-common` | `crates/zenon-common/src/logs.rs` | `inline_cfg_test` | 9 | 274 | `PORTED_V2` | Phase 0a: ported 7/7 (exact v1 `parse_log_level` `dbug`/`warn`, `%.3f` & multi-event `LogScope` assertions) + lazy-eval + non-LIFO `!Send` `LogScope` drop tests (`9` tests; zero `tracing`) |
| 35 | `zenon-common` | `crates/zenon-common/src/math.rs` | `inline_cfg_test` | 3 | 55 | `PORTED -> crates/zenon-common/src/math/{mod,uint,int,wire_int}.rs` | Phase 0a: expanded 3 -> 16 unit & `zenon-testkit` shrinking property tests (`1` `mod` + `7` `uint` + `5` `int` + `3` `wire_int`) |
| 36 | `zenon-common` | `crates/zenon-common/src/metadata.rs` | `inline_cfg_test` | 1 | 12 | `PORTED_V2` | Phase 0a: kept 1/1 unchanged |
| 37 | `zenon-common` | `crates/zenon-common/src/params.rs` | `inline_cfg_test` | 2 | 138 | `PORTED_V2` | Phase 0a: kept 2/2 unchanged |
| 38 | `zenon-common` | `crates/zenon-common/src/task.rs` | `inline_cfg_test` | 12 | 311 | `PORTED_V2` | Phase 0a: ported 7/7 + `TaskGroup` lifecycle/pruning + async & OS-thread panic-preservation across pruning + held-handle panic retention without double-raise tests (`12` tests; zero `tokio-util`/`parking_lot`) |
| 39 | `zenon-common` | `crates/zenon-common/src/ticker.rs` | `inline_cfg_test` | 5 | 78 | `PORTED_V2` | Phase 0a: ported 5/5 onto `define_error!` (zero `thiserror`) |
| 40 | `zenon-common` | `crates/zenon-common/src/time.rs` | `inline_cfg_test` | 3 | 30 | `PORTED_V2` | Phase 0a: ported 3/3 onto `crate::sync::RwLock` (zero `parking_lot`) |
| 41 | `zenon-common` | `crates/zenon-common/src/types/account_header.rs` | `inline_cfg_test` | 5 | 132 | `PORTED_V2` | Phase 0a: ported 5/5 onto `protowire` + `zenon_common::rlp` nested 2-element list |
| 42 | `zenon-common` | `crates/zenon-common/src/types/address.rs` | `inline_cfg_test` | 4 | 98 | `PORTED_V2` | Phase 0a: ported 4/4 onto `types::bech32` + `protowire` + `zenon_common::rlp` |
| 43 | `zenon-common` | `crates/zenon-common/src/types/base_plasma.rs` | `inline_cfg_test` | 3 | 31 | `PORTED_V2` | Phase 0a: kept 3/3 unchanged |
| 44 | `zenon-common` | `crates/zenon-common/src/types/bech32_codec.rs` | `inline_cfg_test` | 1 | 27 | `PORTED -> crates/zenon-common/src/types/bech32.rs` | Phase 0a: expanded 1 -> 4 tests (BIP-173/350 decode, `pad=true` T6, max-len 90 vs 91 boundary, `zenon-testkit` roundtrip property) |
| 45 | `zenon-common` | `crates/zenon-common/src/types/hash.rs` | `inline_cfg_test` | 4 | 48 | `PORTED_V2` | Phase 0a: ported 4/4 onto `encoding::hex` + `protowire` + `zenon_common::rlp` |
| 46 | `zenon-common` | `crates/zenon-common/src/types/hash_height.rs` | `inline_cfg_test` | 2 | 28 | `PORTED_V2` | Phase 0a: ported 2/2 onto `protowire` + `zenon_common::rlp` |
| 47 | `zenon-common` | `crates/zenon-common/src/types/mod.rs` | `inline_cfg_test` | 2 | 157 | `PORTED_V2` | Phase 0a: kept 2/2 JSON parity tests unchanged |
| 48 | `zenon-common` | `crates/zenon-common/src/types/pillar_delegation.rs` | `inline_cfg_test` | 2 | 91 | `PORTED_V2` | Phase 0a: ported 2/2 onto stack `I512` (zero `BigInt`; preserves `-42`, `2^256`, quoted-string rejection) |
| 49 | `zenon-common` | `crates/zenon-common/src/types/tokenstandard.rs` | `inline_cfg_test` | 1 | 32 | `PORTED_V2` | Phase 0a: ported 1/1 onto `types::bech32` + `encoding::hex` + `zenon_common::rlp` |
| 50 | `zenon-common` | `crates/zenon-common/src/db/leveldb.rs` | `inline_cfg_test` | 0 | 34 | `ACTIVE_V1` | Phase 0a: swapped to `DirLock`/`sync`; PORTED -> `crates/zenon-store` in Phase 1 |
| 51 | `zenon-common` | `crates/zenon-common/src/db/mod.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | PORTED -> `crates/zenon-store` (Phase 1: rewrite against `HeightLog`+`RedbEngine`+`FlatOverlay`+`patch_db.json`) |
| 52 | `zenon-common` | `crates/zenon-common/src/db/tests.rs` | `src_test_mod` | 63 | 3480 | `ACTIVE_V1` | Phase 0a: swapped to `WyRand`/`ScratchDir`/`encoding::hex` (63/63 passing); PORTED -> `crates/zenon-store` in Phase 1 |
| 53 | `zenon-common` | `crates/zenon-common/src/db/versioned_db.rs` | `inline_cfg_test` | 0 | 127 | `ACTIVE_V1` | Phase 0a: swapped to `LruMap`/`sync`; PORTED -> `crates/zenon-store` in Phase 1 |
| 54 | `zenon-common` | `crates/zenon-common/tests/oracle_parity.rs` | `integration_test` | 14 | 1417 | `PORTED_V2` | Phase 0a: ported 14/14 golden-vector suites onto `WireInt`/`I512`/`protowire`/`encoding::hex` (0 assertions weakened) |
| 55 | `zenon-consensus` | `crates/zenon-consensus/src/api.rs` | `inline_cfg_test` | 1 | 33 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 56 | `zenon-consensus` | `crates/zenon-consensus/src/consensus.rs` | `inline_cfg_test` | 1 | 38 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 57 | `zenon-consensus` | `crates/zenon-consensus/src/election_algorithm.rs` | `inline_cfg_test` | 4 | 200 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 58 | `zenon-consensus` | `crates/zenon-consensus/src/events.rs` | `inline_cfg_test` | 2 | 90 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 59 | `zenon-consensus` | `crates/zenon-consensus/src/go_rand.rs` | `inline_cfg_test` | 2 | 38 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 60 | `zenon-consensus` | `crates/zenon-consensus/src/storage/db.rs` | `inline_cfg_test` | 4 | 146 | `ACTIVE_V1` | PORTED -> `crates/zenon-store` `Consensus` table tests (Phase 1/3) |
| 61 | `zenon-consensus` | `crates/zenon-consensus/src/storage/election_data.rs` | `inline_cfg_test` | 1 | 39 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 62 | `zenon-consensus` | `crates/zenon-consensus/src/storage/point.rs` | `inline_cfg_test` | 3 | 97 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 63 | `zenon-consensus` | `crates/zenon-consensus/tests/compound_points_test.rs` | `integration_test` | 3 | 398 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 64 | `zenon-consensus` | `crates/zenon-consensus/tests/consensus_integration.rs` | `integration_test` | 9 | 951 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 65 | `zenon-consensus` | `crates/zenon-consensus/tests/oracle_parity.rs` | `integration_test` | 6 | 405 | `ACTIVE_V1` | KEEP (Golden-vector differential conformance gate; zero assertions may weaken) |
| 66 | `zenon-consensus` | `crates/zenon-consensus/tests/store_pin_test.rs` | `integration_test` | 8 | 636 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 67 | `zenon-consensus` | `crates/zenon-consensus/tests/common/mod.rs` | `integration_test` | 0 | 542 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 68 | `zenon-genesis` | `crates/zenon-genesis/src/lib.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 69 | `zenon-genesis` | `crates/zenon-genesis/src/tests.rs` | `src_test_mod` | 39 | 1863 | `ACTIVE_V1` | KEEP & PORT (Phase 5: preserve Fable 5.2 dup-key/shrink-regrow JSON & `CheckGenesis` tests against shared `go_json` + `WireInt`) |
| 70 | `zenon-genesis` | `crates/zenon-genesis/tests/oracle_parity.rs` | `integration_test` | 2 | 353 | `ACTIVE_V1` | KEEP (Golden-vector differential conformance gate; zero assertions may weaken) |
| 71 | `zenon-node` | `crates/zenon-node/src/zenon/legacy_db.rs` | `inline_cfg_test` | 5 | 141 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 72 | `zenon-node` | `crates/zenon-node/src/zenon/zenon.rs` | `inline_cfg_test` | 2 | 80 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 73 | `zenon-node` | `crates/zenon-node/src/zenon/mock/zenon.rs` | `inline_cfg_test` | 8 | 454 | `ACTIVE_V1` | PORTED -> `MockNode` (Phase 7: replace log-scraping assertions with typed `ExecutionReceipt` assertions) |
| 74 | `zenon-node` | `crates/zenon-node/src/node/config.rs` | `inline_cfg_test` | 20 | 524 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 75 | `zenon-node` | `crates/zenon-node/src/node/config_json.rs` | `inline_cfg_test` | 8 | 153 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 76 | `zenon-node` | `crates/zenon-node/src/node/mod.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 77 | `zenon-node` | `crates/zenon-node/src/node/node.rs` | `inline_cfg_test` | 0 | 28 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 78 | `zenon-node` | `crates/zenon-node/src/node/rpc_exposure.rs` | `inline_cfg_test` | 1 | 36 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 79 | `zenon-node` | `crates/zenon-node/src/node/rpcstack.rs` | `inline_cfg_test` | 0 | 55 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 80 | `zenon-node` | `crates/zenon-node/src/node/tests.rs` | `src_test_mod` | 69 | 3071 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 81 | `zenon-node` | `crates/zenon-node/src/rpc/api_tests.rs` | `src_test_mod` | 12 | 1010 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 82 | `zenon-node` | `crates/zenon-node/src/rpc/mod.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 83 | `zenon-node` | `crates/zenon-node/src/rpc/server/handler.rs` | `inline_cfg_test` | 0 | 5 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 84 | `zenon-node` | `crates/zenon-node/src/rpc/server/mod.rs` | `inline_cfg_test` | 0 | 10 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 85 | `zenon-node` | `crates/zenon-node/src/rpc/server/raw.rs` | `inline_cfg_test` | 6 | 84 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 86 | `zenon-node` | `crates/zenon-node/src/rpc/server/server.rs` | `inline_cfg_test` | 0 | 4 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 87 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests.rs` | `src_test_mod` | 13 | 866 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 88 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_go_parity.rs` | `src_test_mod` | 58 | 3072 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 89 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_go_parity_2.rs` | `src_test_mod` | 56 | 2429 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 90 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_parity.rs` | `src_test_mod` | 19 | 1206 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 91 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_phase6.rs` | `src_test_mod` | 9 | 596 | `ACTIVE_V1` | PORTED -> `crates/zenon-node/src/rpc/` (Phase 7: port every JSON-RPC/HTTP/WS parity & security assertion to minimal transport) |
| 92 | `zenon-node` | `crates/zenon-node/src/rpc/api/ledger.rs` | `inline_cfg_test` | 0 | 10 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 93 | `zenon-node` | `crates/zenon-node/src/rpc/api/mod.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 94 | `zenon-node` | `crates/zenon-node/src/rpc/api/tests.rs` | `src_test_mod` | 25 | 1818 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 95 | `zenon-node` | `crates/zenon-node/src/rpc/api/subscribe/api.rs` | `inline_cfg_test` | 0 | 10 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 96 | `zenon-node` | `crates/zenon-node/src/rpc/api/subscribe/mod.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 97 | `zenon-node` | `crates/zenon-node/src/rpc/api/subscribe/tests.rs` | `src_test_mod` | 24 | 1413 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 98 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/accelerator.rs` | `inline_cfg_test` | 0 | 4 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 99 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/bridge.rs` | `inline_cfg_test` | 0 | 4 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 100 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/mod.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 101 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/pillar.rs` | `inline_cfg_test` | 0 | 19 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 102 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/plasma.rs` | `inline_cfg_test` | 0 | 4 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 103 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/tests.rs` | `src_test_mod` | 22 | 2235 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 104 | `zenon-node` | `crates/zenon-node/tests/bend_laws.rs` | `integration_test` | 18 | 5100 | `ACTIVE_V1` | KEEP & EXTEND (Phase 7/8: preserve all 10 `NODE_TESTS` + 8 `EXHAUSTIVE_TESTS`, add 7 new Bend suites) |
| 105 | `zenon-node` | `crates/zenon-node/tests/chain_tests.rs` | `integration_test` | 22 | 1390 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 106 | `zenon-node` | `crates/zenon-node/tests/protocol_mock_tests.rs` | `integration_test` | 69 | 5039 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 107 | `zenon-node` | `crates/zenon-node/tests/verifier_context_test.rs` | `integration_test` | 7 | 728 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 108 | `zenon-nom` | `crates/zenon-nom/tests/nom_unit_tests.rs` | `integration_test` | 48 | 2101 | `PORTED_V2` | Phase 0b: ported 47/47 onto `WireInt` & native iterative `protowire`/`rlp`/`go_json` (0 assertions weakened) + added `test_de_proto_momentum_error_precedence` (`hash -> previous_hash -> changes_hash -> content`) |
| 109 | `zenon-nom` | `crates/zenon-nom/tests/oracle_parity.rs` | `integration_test` | 2 | 923 | `PORTED_V2` | Phase 0b: ported 2/2 golden-vector suites + strengthened with `proto_encoded_len()` & `rlp_encoded_len()` checks on every vector |
| 110 | `zenon-p2p` | `crates/zenon-p2p/src/config.rs` | `inline_cfg_test` | 3 | 222 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 111 | `zenon-p2p` | `crates/zenon-p2p/src/message.rs` | `inline_cfg_test` | 2 | 43 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 112 | `zenon-p2p` | `crates/zenon-p2p/src/peer_error.rs` | `inline_cfg_test` | 3 | 96 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 113 | `zenon-p2p` | `crates/zenon-p2p/src/protocol.rs` | `inline_cfg_test` | 1 | 34 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 114 | `zenon-p2p` | `crates/zenon-p2p/src/discover/database.rs` | `inline_cfg_test` | 17 | 636 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 115 | `zenon-p2p` | `crates/zenon-p2p/src/discover/node.rs` | `inline_cfg_test` | 2 | 147 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 116 | `zenon-p2p` | `crates/zenon-p2p/src/discover/table.rs` | `inline_cfg_test` | 4 | 462 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 117 | `zenon-p2p` | `crates/zenon-p2p/src/discover/udp.rs` | `inline_cfg_test` | 9 | 1026 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 118 | `zenon-p2p` | `crates/zenon-p2p/src/switcher/server.rs` | `inline_cfg_test` | 24 | 641 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 119 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/peer.rs` | `inline_cfg_test` | 6 | 646 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 120 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/rlpx.rs` | `inline_cfg_test` | 11 | 660 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 121 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/server.rs` | `inline_cfg_test` | 7 | 442 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 122 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/nat/mod.rs` | `inline_cfg_test` | 2 | 64 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 123 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/nat/natpmp.rs` | `inline_cfg_test` | 1 | 14 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 124 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/nat/natupnp.rs` | `inline_cfg_test` | 1 | 25 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 125 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/bootstrap.rs` | `inline_cfg_test` | 1 | 65 | `ACTIVE_V1` | PORTED -> `crates/zenon-p2p/src/modern/` (Phase 6/8: preserve behavioral coverage across `P2P-A`; keep ref until P8 3-way interop) |
| 126 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/identity.rs` | `inline_cfg_test` | 1 | 38 | `ACTIVE_V1` | PORTED -> `crates/zenon-p2p/src/modern/` (Phase 6/8: preserve behavioral coverage across `P2P-A`; keep ref until P8 3-way interop) |
| 127 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/peer.rs` | `inline_cfg_test` | 2 | 412 | `ACTIVE_V1` | PORTED -> `crates/zenon-p2p/src/modern/` (Phase 6/8: preserve behavioral coverage across `P2P-A`; keep ref until P8 3-way interop) |
| 128 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/peerdb.rs` | `inline_cfg_test` | 7 | 434 | `ACTIVE_V1` | PORTED -> `crates/zenon-p2p/src/modern/` (Phase 6/8: preserve behavioral coverage across `P2P-A`; keep ref until P8 3-way interop) |
| 129 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/server.rs` | `inline_cfg_test` | 18 | 1878 | `ACTIVE_V1` | PORTED -> `crates/zenon-p2p/src/modern/` (Phase 6/8: preserve behavioral coverage across `P2P-A`; keep ref until P8 3-way interop) |
| 130 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/stream_rw.rs` | `inline_cfg_test` | 2 | 234 | `ACTIVE_V1` | PORTED -> `crates/zenon-p2p/src/modern/` (Phase 6/8: preserve behavioral coverage across `P2P-A`; keep ref until P8 3-way interop) |
| 131 | `zenon-p2p` | `crates/zenon-p2p/tests/oracle_parity.rs` | `integration_test` | 8 | 1251 | `ACTIVE_V1` | KEEP (Golden-vector differential conformance gate; zero assertions may weaken) |
| 132 | `zenon-pillar` | `crates/zenon-pillar/src/content_selector.rs` | `inline_cfg_test` | 3 | 102 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 133 | `zenon-pillar` | `crates/zenon-pillar/src/lib.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 134 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_acknowledgement_test.rs` | `src_test_mod` | 1 | 164 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 135 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_byte_budget_test.rs` | `src_test_mod` | 12 | 856 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 136 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_prealloc_test.rs` | `src_test_mod` | 1 | 134 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 137 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_proto_budget_test.rs` | `src_test_mod` | 1 | 116 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 138 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_test.rs` | `src_test_mod` | 6 | 597 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 139 | `zenon-pillar` | `crates/zenon-pillar/src/tests/manager_gate_test.rs` | `src_test_mod` | 3 | 149 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 140 | `zenon-pillar` | `crates/zenon-pillar/src/tests/mod.rs` | `src_test_mod` | 0 | 11 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 141 | `zenon-pillar` | `crates/zenon-pillar/src/tests/rlp_size_validation_test.rs` | `src_test_mod` | 4 | 246 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 142 | `zenon-pillar` | `crates/zenon-pillar/src/tests/stubs.rs` | `src_test_mod` | 0 | 455 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 143 | `zenon-pillar` | `crates/zenon-pillar/src/tests/worker_updater_test.rs` | `src_test_mod` | 3 | 147 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 144 | `zenon-pow` | `crates/zenon-pow/src/dp.rs` | `inline_cfg_test` | 21 | 530 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 145 | `zenon-pow` | `crates/zenon-pow/src/pow.rs` | `inline_cfg_test` | 9 | 299 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 146 | `zenon-pow` | `crates/zenon-pow/tests/oracle_parity.rs` | `integration_test` | 9 | 680 | `ACTIVE_V1` | KEEP (Golden-vector differential conformance gate; zero assertions may weaken) |
| 147 | `zenon-protocol` | `crates/zenon-protocol/src/chain_bridge.rs` | `inline_cfg_test` | 0 | 2 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 148 | `zenon-protocol` | `crates/zenon-protocol/src/error.rs` | `inline_cfg_test` | 3 | 61 | `ACTIVE_V1` | PORTED -> typed `ProtocolError` tests (Phase 6: preserve quarantine & candidate-poisoning semantics) |
| 149 | `zenon-protocol` | `crates/zenon-protocol/src/handler.rs` | `inline_cfg_test` | 0 | 13 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 150 | `zenon-protocol` | `crates/zenon-protocol/src/handler_decode_gather_tests.rs` | `src_test_mod` | 11 | 399 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 151 | `zenon-protocol` | `crates/zenon-protocol/src/lib.rs` | `inline_cfg_test` | 0 | 4 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 152 | `zenon-protocol` | `crates/zenon-protocol/src/peer.rs` | `inline_cfg_test` | 1 | 103 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 153 | `zenon-protocol` | `crates/zenon-protocol/src/peer_broadcast.rs` | `inline_cfg_test` | 0 | 6 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 154 | `zenon-protocol` | `crates/zenon-protocol/src/protocol.rs` | `inline_cfg_test` | 4 | 75 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 155 | `zenon-protocol` | `crates/zenon-protocol/src/prque.rs` | `inline_cfg_test` | 4 | 74 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 156 | `zenon-protocol` | `crates/zenon-protocol/src/quarantine.rs` | `inline_cfg_test` | 1 | 27 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 157 | `zenon-protocol` | `crates/zenon-protocol/src/request_budget.rs` | `inline_cfg_test` | 4 | 106 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 158 | `zenon-protocol` | `crates/zenon-protocol/src/sidechain_rejection.rs` | `inline_cfg_test` | 5 | 291 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 159 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_broadcast_test.rs` | `src_test_mod` | 9 | 807 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 160 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_budget_test.rs` | `src_test_mod` | 23 | 1312 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 161 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_getblocks_test.rs` | `src_test_mod` | 17 | 718 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 162 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_lifecycle_test.rs` | `src_test_mod` | 16 | 1313 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 163 | `zenon-protocol` | `crates/zenon-protocol/src/tests/mod.rs` | `src_test_mod` | 0 | 272 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 164 | `zenon-protocol` | `crates/zenon-protocol/src/tests/readiness_test.rs` | `src_test_mod` | 12 | 561 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 165 | `zenon-protocol` | `crates/zenon-protocol/src/tests/unproductive_peer_test.rs` | `src_test_mod` | 23 | 1305 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 166 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/mod.rs` | `inline_cfg_test` | 0 | 45 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 167 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/reject_hook_tests.rs` | `src_test_mod` | 1 | 49 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 168 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/stop_tests.rs` | `src_test_mod` | 7 | 355 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 169 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/test_util.rs` | `src_test_mod` | 0 | 441 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 170 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/tests.rs` | `src_test_mod` | 21 | 852 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 171 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/mod.rs` | `inline_cfg_test` | 0 | 28 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 172 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/peer.rs` | `inline_cfg_test` | 1 | 43 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 173 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/queue.rs` | `inline_cfg_test` | 1 | 43 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 174 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/ancestor_test.rs` | `src_test_mod` | 9 | 317 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 175 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/hash_fetch_liveness_test.rs` | `src_test_mod` | 6 | 396 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 176 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/import_deferred_test.rs` | `src_test_mod` | 3 | 357 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 177 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/import_failure_test.rs` | `src_test_mod` | 3 | 331 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 178 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/mod.rs` | `src_test_mod` | 1 | 280 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 179 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/processing_test.rs` | `src_test_mod` | 1 | 105 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 180 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/session_end_test.rs` | `src_test_mod` | 4 | 244 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 181 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/stall_test.rs` | `src_test_mod` | 12 | 961 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 182 | `zenon-protocol` | `crates/zenon-protocol/src/chain_bridge/tests.rs` | `src_test_mod` | 15 | 1202 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 183 | `zenon-vm` | `crates/zenon-vm/src/bend_faults.rs` | `inline_cfg_test` | 4 | 86 | `ACTIVE_V1` | OBSOLETE in Phase 8 (replaced by transient source-overlay `test/bend/node_faults.py` across 48 faults) |
| 184 | `zenon-vm` | `crates/zenon-vm/src/plasma.rs` | `inline_cfg_test` | 3 | 138 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 185 | `zenon-vm` | `crates/zenon-vm/src/supervisor.rs` | `inline_cfg_test` | 7 | 1172 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 186 | `zenon-vm` | `crates/zenon-vm/src/vm.rs` | `inline_cfg_test` | 7 | 1420 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 187 | `zenon-vm` | `crates/zenon-vm/src/verifier/account_block.rs` | `inline_cfg_test` | 10 | 1264 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 188 | `zenon-vm` | `crates/zenon-vm/src/verifier/embedded_refund.rs` | `inline_cfg_test` | 2 | 314 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 189 | `zenon-vm` | `crates/zenon-vm/src/verifier/errors.rs` | `inline_cfg_test` | 2 | 126 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 190 | `zenon-vm` | `crates/zenon-vm/src/verifier/momentum.rs` | `inline_cfg_test` | 5 | 1070 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 191 | `zenon-vm` | `crates/zenon-vm/src/vm_context/balance.rs` | `inline_cfg_test` | 2 | 33 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 192 | `zenon-vm` | `crates/zenon-vm/src/vm_context/lifecycle.rs` | `inline_cfg_test` | 3 | 57 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 193 | `zenon-vm` | `crates/zenon-vm/src/vm_context/spork.rs` | `inline_cfg_test` | 1 | 69 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 194 | `zenon-vm` | `crates/zenon-vm/src/embedded/mod.rs` | `inline_cfg_test` | 6 | 719 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 195 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/common.rs` | `inline_cfg_test` | 4 | 623 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 196 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/htlc.rs` | `inline_cfg_test` | 4 | 430 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 197 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/mod.rs` | `inline_cfg_test` | 4 | 753 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 198 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/pillars.rs` | `inline_cfg_test` | 14 | 1226 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 199 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/plasma.rs` | `inline_cfg_test` | 2 | 454 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 200 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/ptlc.rs` | `inline_cfg_test` | 24 | 2447 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 201 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/sentinel.rs` | `inline_cfg_test` | 5 | 396 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 202 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/stake.rs` | `inline_cfg_test` | 5 | 405 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 203 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/accelerator.rs` | `inline_cfg_test` | 12 | 578 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 204 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/bridge.rs` | `inline_cfg_test` | 7 | 885 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 205 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/guardian_majority_tests.rs` | `src_test_mod` | 6 | 684 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 206 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/liquidity.rs` | `inline_cfg_test` | 4 | 210 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 207 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/mod.rs` | `inline_cfg_test` | 1 | 70 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 208 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/spork.rs` | `inline_cfg_test` | 2 | 206 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 209 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/swap.rs` | `inline_cfg_test` | 3 | 187 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 210 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/test_support.rs` | `src_test_mod` | 0 | 342 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 211 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/token.rs` | `inline_cfg_test` | 3 | 214 | `ACTIVE_V1` | KEEP (port cleanly onto v2 types/APIs in crate's target phase; zero weakened assertions) |
| 212 | `zenon-vm` | `crates/zenon-vm/tests/oracle_parity.rs` | `integration_test` | 17 | 3854 | `ACTIVE_V1` | KEEP (Golden-vector differential conformance gate; zero assertions may weaken) |
| 213 | `zenon-wallet` | `crates/zenon-wallet/src/lib.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 0b: kept `#[cfg(test)] mod tests;` unchanged |
| 214 | `zenon-wallet` | `crates/zenon-wallet/src/tests.rs` | `src_test_mod` | 44 | 1884 | `PORTED_V2` | Phase 0b: ported 37/37 (`ScratchDir`/`zenon-common` hex; zero `argon2`/`bip39`/`ed25519-dalek`/`rand`/`regex`; replaced `argon2`-crate cross-check in `test_short_salt_argon2id_fallback_and_missing_salt_keyfile` with Go-oracle KAT from `testdata/vectors/wallet.json` after removing `argon2`) + added 7 tests (BIP-39 SHA-256 & zeroize + 6 `zenon-testkit` shrinking props for BIP-39, PBKDF2, AES-GCM, SLIP-0010, Argon2id determinism/password-sensitivity/salt-sensitivity/pairwise-distinctness across `0..=7B` & `16B` salts, PR #258 atomic KeyFile) |
| 215 | `zenon-wallet` | `crates/zenon-wallet/tests/oracle_parity.rs` | `integration_test` | 6 | 596 | `PORTED_V2` | Phase 0b: ported 6/6 golden-vector suites onto sole RFC 9106 Argon2id & hand-rolled BIP-39 (0 assertions weakened) |

## 4. New v2 Test Modules Added (Phases 0–8)

| # | Phase | Crate | File / Module | Kind | Test Count | Test LOC | Coverage Scope |
|---:|---|---|---|---|---:|---:|---|
| N1 | Commit 0 | `zenon-testkit` | `crates/zenon-testkit/src/lib.rs` | `inline_cfg_test` | 12 | 313 | Zero-dep `WyRand` + tape-based shrinking property engine |
| N2 | Phase 0a | `zenon-common` | `crates/zenon-common/src/ascii.rs` | `inline_cfg_test` | 3 | 102 | Zero-regex pillar/token/domain (128B & empty-exempt)/URL/BIP-44/ABI validators |
| N3 | Phase 0a | `zenon-common` | `crates/zenon-common/src/atomic_view.rs` | `inline_cfg_test` | 2 | 50 | Zero-`unsafe` 16-stripe `AtomicView<T>` concurrency & RCU |
| N4 | Phase 0a | `zenon-common` | `crates/zenon-common/src/cancel.rs` | `inline_cfg_test` | 5 | 162 | Sticky `CancellationToken`, dropped-intermediate cascade, `Arc::into_inner` iterative `Drop` (`200k` chain), pruning, locked re-check race |
| N5 | Phase 0a | `zenon-common` | `crates/zenon-common/src/crypto/blake2b.rs` | `inline_cfg_test` | 1 | 44 | Pure-Rust RFC 7693 BLAKE2b (`1..=64B`) vectors & streaming boundaries |
| N6 | Phase 0a | `zenon-common` | `crates/zenon-common/src/crypto/ripemd160.rs` | `inline_cfg_test` | 1 | 46 | Pure-Rust RIPEMD-160 official test vectors |
| N7 | Phase 0a | `zenon-common` | `crates/zenon-common/src/encoding/base64.rs` | `inline_cfg_test` | 2 | 86 | Go `StdEncoding` Base64 (T5: `\r`/`\n` skip, permissive trailing pad bits) |
| N8 | Phase 0a | `zenon-common` | `crates/zenon-common/src/encoding/hex.rs` | `inline_cfg_test` | 2 | 48 | Branchless hex codec + `encode_hex_stack` + property roundtrip |
| N9 | Phase 0a | `zenon-common` | `crates/zenon-common/src/fs_lock.rs` | `inline_cfg_test` | 1 | 18 | Rust 1.90 `File::try_lock()` `DirLock` contention & `ScratchDir` RAII |
| N10 | Phase 0a | `zenon-common` | `crates/zenon-common/src/go_json.rs` | `inline_cfg_test` | 4 | 248 | Iterative Go JSON scanner (`K`/`ſ`, `-01` reject, `Eof` vs `UnexpectedEof`, `parse_go_amount_string` 77-char limit) |
| N11 | Phase 0a | `zenon-common` | `crates/zenon-common/src/hash.rs` | `inline_cfg_test` | 1 | 58 | C6 HashDoS separation (`PeerHashMap` vs random-secret `WyHash64`) |
| N12 | Phase 0a | `zenon-common` | `crates/zenon-common/src/lru.rs` | `inline_cfg_test` | 3 | 114 | Contiguous slab `LruMap` + `zenon-testkit` model-equivalence property |
| N13 | Phase 0a | `zenon-common` | `crates/zenon-common/src/math/int.rs` | `inline_cfg_test` | 5 | 131 | `Int<N>` `floor_div` (`Div`) vs `trunc_div` (`Quo`), negative `Ord`, `to_u256_twos_complement` |
| N14 | Phase 0a | `zenon-common` | `crates/zenon-common/src/math/mod.rs` | `inline_cfg_test` | 1 | 16 | Restored `min_i64` / `max_i64` parity tests |
| N15 | Phase 0a | `zenon-common` | `crates/zenon-common/src/math/uint.rs` | `inline_cfg_test` | 7 | 288 | `Uint<N>` Knuth D `div_rem`, cross-limb `shl_bits`/`shr_bits`, `widening_mul`, `U768::mul_div`, shrinking props |
| N16 | Phase 0a | `zenon-common` | `crates/zenon-common/src/math/wire_int.rs` | `inline_cfg_test` | 3 | 99 | `WireInt` inline/oversized boundary, oversized `low_u64`/`low_i64`, `BigIntToBytes` non-truncation, serde |
| N17 | Phase 0a | `zenon-common` | `crates/zenon-common/src/protowire.rs` | `inline_cfg_test` | 3 | 166 | Iterative Proto3 `protowire` (`10,001` nested groups, `i32::MAX` group tags, `decode_tag > u32::MAX` rejection) |
| N18 | Phase 0a | `zenon-common` | `crates/zenon-common/src/rand.rs` | `inline_cfg_test` | 1 | 22 | `WyRand` entropy seeding, determinism, `range_u64`, `shuffle` |
| N19 | Phase 0a | `zenon-common` | `crates/zenon-common/src/rlp.rs` | `inline_cfg_test` | 3 | 108 | Canonical iterative L0 RLP (`MAX_RLP_DEPTH=10,000`, `MAX_RLP_FRAME=10 MiB`) |
| N20 | Phase 0a | `zenon-common` | `crates/zenon-common/src/sync.rs` | `inline_cfg_test` | 7 | 121 | Poison-proof `Mutex`/`RwLock`/`Condvar` + sound non-LIFO `lock_rank` order checks + rank-free `Debug` |
| N21 | Phase 0a | `zenon-common` | `crates/zenon-common/src/types/bech32.rs` | `inline_cfg_test` | 4 | 106 | Pure-Rust BIP-173/350 Bech32 (`pad=true` T6, len 90/91 boundary) + `zenon-testkit` roundtrip |
| N22 | Phase 0a | `zenon-common` | `crates/zenon-common/tests/bend_arith_abi.rs` | `integration_test` | 3 | 348 | Layer-local Bend 2.0.40 `arith_abi/trace.bend` differential parity (`floor_div`/`trunc_div`, `bech32`, `wrap`/`u256`) |
| N23 | Phase 0b | `zenon-abi` | `crates/zenon-abi/tests/bend_arith_abi.rs` | `integration_test` | 3 | 675 | Layer-local Bend 2.0.40 `arith_abi/trace.bend` differential parity (`QAbiAlias` Issue #269, `QAbiRepack` PR #339, `QAbiU256`) |
| N24 | Phase 0b | `zenon-nom` | `crates/zenon-nom/tests/prop_tests.rs` | `integration_test` | 9 | 962 | `zenon-testkit` shrinking props covering all 8 `zenon-nom` `BUG_CATALOG.md` `INCLUDE` rows (10k iterative depth, tag 16, RLP/Proto len parity, v1/v2 momentum hash, negative/oversized `WireInt`, 77-char amount, pubkey/sig guards) |
| N25 | Phase 1a | `zenon-store` | `crates/zenon-store/src/error.rs` | `inline_cfg_test` | 1 | 33 | `StoreError` fatal-vs-nonfatal classification (`is_fatal_io_or_corrupt`, incl. non-fatal `StaleSnapshot`) |
| N26 | Phase 1a | `zenon-store` | `crates/zenon-store/src/patch.rs` | `inline_cfg_test` | 3 | 123 | Byte-exact `goleveldb.Batch.Dump()` codec, `Patch::from_dump`, zero-alloc `stream_patch_hash` & shrinking roundtrip prop |
| N27 | Phase 1a | `zenon-store` | `crates/zenon-store/src/snap_file.rs` | `inline_cfg_test` | 2 | 60 | `AtomicSnapFile` `ZSNP` SHA3-256 envelope, atomic `0600` temp+rename, tamper/truncation prop |
| N28 | Phase 1a | `zenon-store` | `crates/zenon-store/src/height_log.rs` | `inline_cfg_test` | 10 | 602 | `HeightLog` RFC 3720 CRC-32C, rolling segments, bit-flip `Corrupt`, `pop_above`, `reconcile_to`, B4 unverified-index/rotted-tip/empty-idx/short-segment preservation, SeqLock `reorg_epoch` cross-fork & B5 flake-free concurrent reader stress, model prop |
| N29 | Phase 1a | `zenon-store` | `crates/zenon-store/src/engine/mod.rs` | `inline_cfg_test` | 0 | 2 | `#[cfg(test)] mod tests;` wiring |
| N30 | Phase 1a | `zenon-store` | `crates/zenon-store/src/engine/tests.rs` | `src_test_mod` | 4 | 278 | `RedbEngine` (`state.db`) vs `MemEngine` parity, `commit_tx_id` monotonicity, `DirLock`, `0xFF` prefix bounds, 70 KB keys & shrinking model prop |
| N31 | Phase 1a | `zenon-store` | `crates/zenon-store/src/hot_cache.rs` | `inline_cfg_test` | 5 | 295 | 256-shard C1 `HotStateCache` all-5-rules coherence, multi-threaded zero-torn-read stress & `zenon-testkit` model prop |
| N32 | Phase 1a | `zenon-store` | `crates/zenon-store/src/overlay.rs` | `inline_cfg_test` | 5 | 260 | `FlatOverlay` `save`/`reset`/`done` untouched-vs-tombstone, inverted-range safety, `AccountKeyBuf`, `[0x01]` cache tag, `ChangesHash` & forward/reverse merge prop |
| N33 | Phase 1a | `zenon-store` | `crates/zenon-store/src/historical.rs` | `inline_cfg_test` | 1 | 41 | Lock-free `HistoricalView` & 16-shard generation-guarded `RollbackCache` (`L1`/`L2`) reconstruction |
| N34 | Phase 1a | `zenon-store` | `crates/zenon-store/src/batch_committer.rs` | `inline_cfg_test` | 12 | 1220 | B3+C1 Stage-5 `VersionedStore` double-buffered FIFO flusher, B1+N6 fatal latch (incl. first-appearance fatal-classified flusher panic), B2 100-height fail-closed `pop_to`, B3 `reorg_epoch` cross-fork isolation, Step-A-before-Step-B & `stage_momentum_checked`, `FinalityWatermark`, `pop_to` `redb`-before-`HeightLog` fault injection, Stage-4/5 stress & model prop |
| N35 | Phase 1a | `zenon-store` | `crates/zenon-store/tests/patch_db_oracle.rs` | `integration_test` | 2 | 572 | Full `testdata/vectors/patch_db.json` differential parity (`Patch`, `FlatOverlay`, `MemEngine`, `RedbEngine`, `VersionedStore`) |
| N36 | Phase 1a | `zenon-store` | `crates/zenon-store/tests/sigkill_chaos.rs` | `integration_test` | 3 | 543 | Real OS `SIGKILL` (`kill -9`) 6-round mid-flush crash-recovery chaos + canonical `<dir>/state.db` & `<dir>/history/` layout + Step-A->Step-B `HeightLog` tail reconciliation & post-crash `pop_to` |
| N37 | Phase 1a | `zenon-store` | `crates/zenon-store/tests/bend_storage_overlay.rs` | `integration_test` | 4 | 1196 | Layer-local live Bend 2.0.40 `storage_overlay/trace.bend` differential parity (`FlatOverlay`, `VersionedStore`, 256-shard `HotStateCache`, `RedbEngine` `ChainCache` `[0x01]` shadow & prune) |
