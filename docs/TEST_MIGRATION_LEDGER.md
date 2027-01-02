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
| 2 | `zenon-abi` | `crates/zenon-abi/src/abi/mod.rs` | `inline_cfg_test` | 23 | 1061 | `PORTED_V2` | Phase 0b: ported 15/15 + added 7 `zenon-testkit` shrinking props (`u256` wrap, `bool` strict padding, inline `string[2]` `virtualArgs` quirk, Issue #269 alias budget, PR #339 repack/trailing bytes, fixed-bytes/array bounds, malformed fuzz). go-zenon-v1 re-base: `test_zero_arg_unpack_method_rejects_with_wrong_packed_length` -> `test_zero_arg_method_is_only_read_by_unpack_empty_method`, and error texts as in `crates/zenon-abi/tests/oracle_parity.rs` |
| 3 | `zenon-abi` | `crates/zenon-abi/src/definition/mod.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 0b: kept `#[cfg(test)] mod tests;` unchanged |
| 4 | `zenon-abi` | `crates/zenon-abi/src/definition/tests.rs` | `src_test_mod` | 19 | 2360 | `PORTED_V2` | Phase 0b/1b/4: ported 15/15 onto stack `I512`/`U256` & `zenon_common::storage::{KvRead, KvWrite, MemKv}` (+ `bigint_string` `>= 2^512` overflow rejection), added 3 `zenon-testkit` shrinking props (`le_u64` vs `be_u64` keys, PR #236 sub-range isolation, tombstone/bridge fail-closed), and Phase 4 fallible-definition `KvError::Io \| Corrupt` & ABI decode propagation test (`test_fallible_definitions_propagate_kv_io_corrupt_and_abi_errors`) |
| 5 | `zenon-abi` | `crates/zenon-abi/tests/oracle_parity.rs` | `integration_test` | 7 | 856 | `PORTED_V2` | Phase 0b: ported 6/6 golden-vector suites onto `I512` & `zenon-common` hex (0 assertions weakened). Vectors now from go-zenon-v1 `5bc3368`: `oracle_parity_all_12_contracts_84_methods_32_variables` -> `…_83_methods_…` (go-zenon-v1 has no Bridge `SetRedeemDelay`), all decode error texts and their order are go-zenon-v1's, `9` instead of `5` aliased and `22` instead of `9` refused inputs, new `oracle_parity_invalid_variable_cases` |
| 6 | `zenon-app` | `crates/zenon-app/src/action_license.rs` | `inline_cfg_test` | 1 | 14 | `PORTED_V2` | Phase 7: ported 1/1 unchanged (Go `writeLicense` text parity); section 17.9 |
| 7 | `zenon-app` | `crates/zenon-app/src/action_version.rs` | `inline_cfg_test` | 1 | 14 | `PORTED_V2` | Phase 7: ported 1/1 unchanged; file removed, section 17.9 |
| 8 | `zenon-app` | `crates/zenon-app/src/cli.rs` | `inline_cfg_test` | 12 | 262 | `PORTED_V2` | Phase 7: ported 12/12 onto `AppController` (per-controller `NodeFatalPolicy`, no process-global node manager; bodies adapted to the controller API, `0` assertions weakened) + `2` new (`only_the_znnd_binary_builds_nodes_that_exit_the_process`, `test_run_with_config_builds_a_node_with_the_controller_policy`) = `14`; section 17.9 |
| 9 | `zenon-app` | `crates/zenon-app/src/config.rs` | `inline_cfg_test` | 14 | 416 | `PORTED_V2` | Phase 7: ported 14/14 (`make_config_inner` + `ScratchDir` replacing `tempfile`; `0` assertions changed); `test_config_explicit_missing_config_is_an_error` is mutation-bound (`scripts/mutations/p7.json`); `test_make_config_does_not_reveal_producer_password`: section 17.9; config file: section 17.11 |
| 10 | `zenon-app` | `crates/zenon-app/src/flags.rs` | `inline_cfg_test` | 8 | 183 | `PORTED_V2` | Phase 7: ported 8/8 unchanged; section 17.9 |
| 11 | `zenon-app` | `crates/zenon-app/src/goflag.rs` | `inline_cfg_test` | 7 | 161 | `PORTED_V2` | Phase 7: ported 7/7 unchanged; `go_quote_matches_strconv_quote` moved to `zenon-common` `go_fmt.rs` with the function it tests, next to `is_print_matches_go_for_every_code_point`, `go_trim_space_matches_go` and `go_path_error_matches_fs_path_error` |
| 12 | `zenon-app` | `crates/zenon-app/src/libznn.rs` | `inline_cfg_test` | 5 | 49 | `PORTED_V2` | Phase 7: ported 5/5 + `1` new (`test_libznn_nodes_never_exit_the_host_process`: the FFI controller builds `NodeFatalPolicy::ReturnError` nodes, mutation-bound) = `6`; section 17.8 |
| 13 | `zenon-app` | `crates/zenon-app/src/manager.rs` | `inline_cfg_test` | 1 | 11 | `PORTED_V2` | Phase 7: ported 1/1 (`fault_injection_hooks_refuse_to_build_a_node`) + `1` new (`znnd_exits_with_status_2_and_every_other_constructor_returns_errors`, mutation-bound) = `2`. Phase 8 Wave B1: `fault_injection_hooks_refuse_to_build_a_node` `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` — the refusal guarded a Cargo feature that no longer exists, so there is no faulted build left to refuse (`cargo build --features bend-faults` is now a Cargo error) and CI greps `crates/**` for any reintroduced hook; `1` test remains (§12); file removed, section 17.9 |
| 14 | `zenon-app` | `crates/zenon-app/src/manager_libznn.rs` | `inline_cfg_test` | 2 | 29 | `PORTED_V2` | Phase 7: ported 2/2 (`libznn_manager_start_and_stop_roundtrip` adapted to `ReturnError` manager; `0` assertions weakened); file removed, section 17.8 |
| 15 | `zenon-app` | `crates/zenon-app/src/bin/devnet_keygen.rs` | `inline_cfg_test` | 5 | 191 | `PORTED_V2` | Phase 7: ported 5/5 onto `ScratchDir` + `zenon-wallet` keystore API (`0` assertions weakened); the program is another one now and its tests are in `tests/devnet_keygen.rs`, section 30.2 |
| 16 | `zenon-app` | `crates/zenon-app/src/bin/genesishash.rs` | `inline_cfg_test` | 3 | 34 | `PORTED_V2` | Phase 7: ported 3/3 onto `ScratchDir` (`wrong_arg_count_returns_exit_2` mutation-bound) |
| 17 | `zenon-app` | `crates/zenon-app/tests/cli_smoke.rs` | `integration_test` | 9 | 298 | `PORTED_V2` | Phase 7: ported 9/9 (end-to-end `znnd`/`genesishash`/`devnet-keygen` smoke over `ScratchDir`; `0` assertions weakened); section 17.9; section 30.2 |
| 18 | `zenon-chain` | `crates/zenon-chain/src/account_pool.rs` | `inline_cfg_test` | 0 | 28 | `PORTED_V2` | Phase 2b: kept `#[cfg(test)] mod tests` wiring & test helpers on concrete `AccountPool` (`ap_mu` L4, `RandomState` maps, atomic `batch_id`, IBD fast-path) |
| 19 | `zenon-chain` | `crates/zenon-chain/src/account_pool_tests.rs` | `src_test_mod` | 67 | 3800 | `PORTED_V2` | Phase 2b: ported 61/61 v1 tests onto `KvRead`/`PrefixedKv`/`FlatOverlay` (0 weakened assertions) + added 6 tests (IBD fast-path, monotonic `batch_id` atomicity, bidirectional `MergedOverlayIter`, `refuses_insert_forking_inside_atomic_batch_without_mutating_pool`, B1 `duplicate_pending_descendant_is_noop_in_forced_and_non_forced_add`, and B3.4 `forced_readd_batch_with_modified_descendant_replaces_batch_and_keeps_tip`) |
| 20 | `zenon-chain` | `crates/zenon-chain/src/acknowledgement_recency.rs` | `inline_cfg_test` | 11 | 499 | `PORTED_V2` | Phase 2b: ported 10/10 v1 tests onto `SporkIndex`/`CacheReader` + added B5 height-1 cache rule (`ack_h <= 1 -> StaleMomentumAcknowledged`) test |
| 21 | `zenon-chain` | `crates/zenon-chain/src/chain.rs` | `inline_cfg_test` | 9 | 621 | `PORTED_V2` | Phase 2b: ported 9/9 v1 tests onto concrete `Chain` + `VersionedStore::open_redb` + `FaultBackend` + 3 O(1) indexes (0 weakened assertions) |
| 22 | `zenon-chain` | `crates/zenon-chain/src/chain_cache.rs` | `inline_cfg_test` | 7 | 736 | `PORTED_V2` | Phase 2b: ported 2/2 non-compaction v1 suites + retired 2 v1 separate-`fjall` `CacheDbManager` backfill/compaction tests (`OBSOLETE`, explicit 1-for-1 accounting in **Section 6.2**) + added 5 tests (verbatim 10-add/5-pop Go hex parity from retired `cache/storage/db.rs`, coalesced `verify_aligned` + 210-height update logs, `16,384` `last_plasma` `LruMap` suppression/rollback unwind, eviction/deep-rollback fallback, `zenon-testkit` model-equivalence prop) |
| 23 | `zenon-chain` | `crates/zenon-chain/src/interface.rs` | `inline_cfg_test` | 0 | 7 | `PORTED_V2` | Phase 2b: kept `#[cfg(test)]` standalone `InsertGuard` helper on `zenon_common::sync::Mutex` |
| 24 | `zenon-chain` | `crates/zenon-chain/src/momentum_pool.rs` | `inline_cfg_test` | 17 | 820 | `PORTED_V2` | Phase 2b/3/4/5: ported 11/11 concrete v1 tests (incl. restored B2 overflow-guard test `capture_branch_above_at_u64_max_returns_empty` & `Error::source()` chain assertions; **Phase 5 assertion update on `add_momentum_transaction_add_fails`:** because `add_momentum_transaction` now stages into `B_staging` without per-momentum synchronous `drain()`, staging succeeds & broadcasts while the injected backend commit failure surfaces deterministically at `drain()`, documented in **Section 8**) + retired 2 v1 `Manager`-trait/per-step-pop-loop tests (`OBSOLETE`, explicit 1-for-1 accounting in **Section 6.2**) + added 6 concrete `VersionedStore` tests (`add_momentum_transaction_stopped_store_and_post_stage_rollback_error`, `capture_branch_above_at_frontier_returns_empty_and_above_target_strips_frontier_keys`, `rollback_to_non_contiguous_or_finalized_target_fails_cleanly`, Phase 3 `indexes_track_exact_hash_height_across_sibling_reorg_and_reject_aba`, Phase 4 `get_momentum_before_time_falls_back_when_timestamp_index_unbootstrapped`, Phase 5 `staged_view_observes_unflushed_batches_and_pins_immutably`) |
| 25 | `zenon-chain` | `crates/zenon-chain/src/cache/store.rs` | `inline_cfg_test` | 9 | 506 | `PORTED_V2` | Phase 2b: ported 6/6 v1 tests onto `TableId::ChainCache` `[0x01]` shadow (1 `deal_with_err` panic->`Result` rename in **Section 6.2**) + added 3 tests (verbatim `read_cache_frontier_identifier_*` from retired `cache/storage/db.rs`, height-1 & delayed-activation spork rules, baseline-preserving zero-shadow prune) |
| 26 | `zenon-chain` | `crates/zenon-chain/src/cache/storage/db.rs` | `inline_cfg_test` | 13 | 590 | `RETIRED -> Section 6.1 (9 PORTED_V2 + 4 OBSOLETE)` | Phase 2b: deleted with legacy `FjallDb` `CacheDbManager` (`-868` LOC; coalesced into `VersionedStore` `TableId::ChainCache`/`ChainCacheRb`); complete 1-for-1 13-test audit in **Section 6.1** (`9` `PORTED_V2` + `4` `OBSOLETE` LSM manual compaction tests) |
| 27 | `zenon-chain` | `crates/zenon-chain/src/momentum/ledger_store.rs` | `inline_cfg_test` | 12 | 519 | `PORTED_V2` | Phase 2b: ported 11/11 v1 tests onto `MomentumStore<S: KvRead/KvWrite>` (zero `prost`/`Arc<dyn Db>`; 2 `deal_with_err` panic->`Result` renames in **Section 6.2**) + added `flat_overlay_add_account_block_transaction_and_delegations_roundtrip` (Site #71 `I512`) |
| 28 | `zenon-chain` | `crates/zenon-chain/src/account/store.rs` | `inline_cfg_test` | 12 | 316 | `PORTED_V2` | Phase 2b: ported 11/11 v1 tests onto `AccountStore<S: KvRead/KvWrite>` (zero `Arc<dyn Db>`; 1 `deal_with_err` panic->`Result` rename in **Section 6.2**) + added `add_chain_plasma_signed_i64_and_magnitude_parity` (Site #63 wide `I512` magnitude) |
| 29 | `zenon-chain` | `crates/zenon-chain/src/account/mailbox/mailbox.rs` | `inline_cfg_test` | 10 | 181 | `PORTED_V2` | Phase 2b: ported 10/10 v1 tests onto `Mailbox<S: KvRead/KvWrite>` (zero `prost`/`tempfile`/`Arc<dyn Db>`) |
| 30 | `zenon-chain` | `crates/zenon-chain/tests/oracle_parity.rs` | `integration_test` | 4 | 1156 | `PORTED_V2` | Phase 2b: ported 4/4 `testdata/vectors/chain.json` golden-vector suites onto `FlatOverlay`/`VersionedStore`/`CacheExtractor`/`MomentumStore` + strengthened Section 3 to cross-check `TimestampIndex::height_before_time` on all 21 `before_time` queries (0 weakened assertions). Vectors now from go-zenon-v1 `5bc3368`: cache rows are projected onto go-zenon-v1's layout (frontier and hashes as metadata, live tag `0x01`, minimal amounts) instead of go-zenon's; every row is still compared |
| 31 | `zenon-common` | `crates/zenon-common/src/bytes.rs` | `inline_cfg_test` | 4 | 88 | `PORTED_V2` | Phase 0a: ported 4/4 tests onto `WireInt`/`U256`/`I512` (zero `BigInt`; zero weakened assertions) |
| 32 | `zenon-common` | `crates/zenon-common/src/crypto.rs` | `inline_cfg_test` | 10 | 283 | `PORTED -> crates/zenon-common/src/crypto/{mod,blake2b,ripemd160}.rs` | Phase 0a/1a/4: expanded 7 -> 12 tests (`10` in `crypto/mod.rs` incl. `Sha3Stream` parity & Phase 4 `test_secp256k1_and_bip340_signing_wrappers_roundtrip` + `1` RFC 7693 BLAKE2b + `1` official RIPEMD-160 vectors) |
| 33 | `zenon-common` | `crates/zenon-common/src/errors.rs` | `inline_cfg_test` | 5 | 115 | `PORTED_V2` | Phase 0a: ported 4/4 + added `define_error!` (`#[from]`/`#[source]`) test (`5` unit + `1` doctest; zero `thiserror`) |
| 34 | `zenon-common` | `crates/zenon-common/src/logs.rs` | `inline_cfg_test` | 9 | 274 | `PORTED_V2` | Phase 0a: ported 7/7 (exact v1 `parse_log_level` `dbug`/`warn`, `%.3f` & multi-event `LogScope` assertions) + lazy-eval + non-LIFO `!Send` `LogScope` drop tests (`9` tests; zero `tracing`); `format_log15_value_matches_go_log15_escape_string` pinned the quoting of log15, `PORTED -> values_are_quoted_like_go_zenon_v1_quotes_them` (expectations are the output of the logger of go-zenon-v1), and `channel_logger_sink_filters_targets_and_formats_log15` expects that quoting; section 17.7 lists what changed since the lines are those of go-zenon-v1 |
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
| 50 | `zenon-common` | `crates/zenon-common/src/db/leveldb.rs` | `inline_cfg_test` | 0 | 34 | `OBSOLETE (deleted in Phase 1b)` | Phase 1b: v1 `FjallDb`/LevelDB backend deleted & `fjall` purged from `zenon-common`; replaced by `crates/zenon-store/src/engine/redb.rs` (`N30`) |
| 51 | `zenon-common` | `crates/zenon-common/src/db/mod.rs` | `inline_cfg_test` | 0 | 2 | `OBSOLETE (deleted in Phase 1b)` | Phase 1b: v1 `zenon-common::db` deleted; replaced by `crates/zenon-common/src/storage.rs` (`N38`) + `crates/zenon-store` (`N25`..`N37`) |
| 52 | `zenon-common` | `crates/zenon-common/src/db/tests.rs` | `src_test_mod` | 63 | 3480 | `RETIRED -> Section 5 (34 PORTED_V2 + 29 OBSOLETE)` | Phase 1b: deleted with v1 `zenon-common::db`; every individual `#[test]` audited 1-for-1 in **Section 5** below (`34` `PORTED_V2` mapped to verified in-tree `zenon-store`/`zenon-common` test functions — incl. 4 ported in P1b initial + 5 added in P1b Iter-1 (`B2` view revocation, production `remove_keys`/`prefix_patch_values`, and 3 fault-path tests) — and `29` `OBSOLETE` v1-only `MergedDb`/`Rebase`/`FjallDb`/`MemDbManager`/Go-slice-aliasing tests with explicit architectural replacements) |
| 53 | `zenon-common` | `crates/zenon-common/src/db/versioned_db.rs` | `inline_cfg_test` | 0 | 127 | `OBSOLETE (deleted in Phase 1b)` | Phase 1b: v1 `VersionedDb` deleted; replaced by `crates/zenon-store/src/batch_committer.rs` & `historical.rs` (`N33`, `N34`) |
| 54 | `zenon-common` | `crates/zenon-common/tests/oracle_parity.rs` | `integration_test` | 13 | 1211 | `PORTED_V2` | Phase 0a/1b: 13/13 `zenon-common` golden-vector suites on `WireInt`/`I512`/`protowire`/`encoding::hex` (0 assertions weakened); 14th suite `oracle_parity_patch_db` (`patch_db.json`) `PORTED_V2 -> crates/zenon-store/tests/patch_db_oracle.rs` (`N35`). Vectors now from go-zenon-v1 `5bc3368`: hash, address, token standard, Bech32, base64 and protobuf error texts are go-zenon-v1's; an integer of `2^256` is refused |
| 55 | `zenon-consensus` | `crates/zenon-consensus/src/api.rs` | `inline_cfg_test` | 1 | 43 | `PORTED_V2` | Phase 3: ported 1/1 onto `I512` (`epoch_stats_json_wire_tag_and_bigint_parity` -> `epoch_stats_json_wire_tag_and_i512_parity`; zero weakened assertions) |
| 56 | `zenon-consensus` | `crates/zenon-consensus/src/consensus.rs` | `inline_cfg_test` | 4 | 491 | `PORTED_V2` | Phase 3: ported 1/1 onto `TaskGroup`-owned OS worker + `CancellationToken` + added 3 tests (`from_chain_end_to_end_indexes_seal_verifier_and_rollback`, `background_worker_isolates_listener_panic_and_continues_b11_7`, `stop_waits_for_in_flight_producer_event_inside_tokio_runtime`) |
| 57 | `zenon-consensus` | `crates/zenon-consensus/src/election_algorithm.rs` | `inline_cfg_test` | 5 | 240 | `PORTED_V2` | Phase 3: ported 4/4 onto `I512`/`GoRandV1` + added `test_algo_equal_weight_tie_break_is_input_order_independent` |
| 58 | `zenon-consensus` | `crates/zenon-consensus/src/events.rs` | `inline_cfg_test` | 2 | 99 | `PORTED_V2` | Phase 3: ported 2/2 onto CoW `Arc<[_]>` Unlock-Before-Callback `zenon_common::sync::Mutex` (`L6`) |
| 59 | `zenon-consensus` | `crates/zenon-consensus/src/go_rand.rs` | `inline_cfg_test` | 2 | 38 | `PORTED_V2` | Phase 3: kept 2/2 exact 607-tap `GoRandV1` tests (`Perm(n)` `i=0` tap) |
| 60 | `zenon-consensus` | `crates/zenon-consensus/src/storage/db.rs` | `inline_cfg_test` | 8 | 248 | `PORTED_V2` | Phase 3/5: ported 4/4 onto `zenon-store` `TableId::Consensus` & `3 x 2,016` `LruMap`s (`fjall_backed_persistence_and_lru_eviction` -> `redb_backed_persistence_and_lru_eviction`) + added 4 tests (`shared_chain_versioned_store_table_and_closed_propagation` — **Phase 5 assertion update:** reads moved from durable `frontier_view()` to linearizable `staged_view()` now that `put_consensus_batch` stages into `B_staging`, documented in **Section 8**; `shared_versioned_store_mode_roundtrips_and_persists`, `zero_election_cache_panics`, `zero_point_cache_panics`) |
| 61 | `zenon-consensus` | `crates/zenon-consensus/src/storage/election_data.rs` | `inline_cfg_test` | 2 | 66 | `PORTED_V2` | Phase 3: ported 1/1 onto `I512` & `protowire` + added `election_data_rejects_oversized_weight_and_roundtrips_large_weight`. go-zenon-v1 parity: `election_data_unmarshal_skips_mismatched_wire_types_like_go` -> `election_data_unmarshal_refuses_other_wire_types` (go-zenon-v1 refuses them; weights over 32 bytes too) |
| 62 | `zenon-consensus` | `crates/zenon-consensus/src/storage/point.rs` | `inline_cfg_test` | 4 | 134 | `PORTED_V2` | Phase 3: ported 3/3 onto `I512` & `protowire` + added `left_append_overflow_is_atomic`. go-zenon-v1 parity: `point_unmarshal_skips_mismatched_wire_types_like_go` -> `point_unmarshal_refuses_other_wire_types` (go-zenon-v1 refuses them; weights over 32 bytes too) |
| 63 | `zenon-consensus` | `crates/zenon-consensus/tests/compound_points_test.rs` | `integration_test` | 3 | 226 | `PORTED_V2` | Phase 3: ported 3/3 Go `compound_points_test.go` rollback-race tests onto `I512` & `new_in_memory_consensus_db` (0 weakened assertions) |
| 64 | `zenon-consensus` | `crates/zenon-consensus/tests/consensus_integration.rs` | `integration_test` | 11 | 1061 | `PORTED_V2` | Phase 3: ported 9/9 v1 integration tests onto `I512`/`MemEngine`/`zenon_common::sync` + added 2 tests (`seal_verifier_legacy_dpos_v1_valid_invalid_and_pr350_lengths`, `finality_watermark_default_zero_preserves_30_deep_cap_and_nonzero_clamps_pop`) |
| 65 | `zenon-consensus` | `crates/zenon-consensus/tests/oracle_parity.rs` | `integration_test` | 7 | 428 | `PORTED_V2` | Phase 3: ported 6/6 `testdata/vectors/consensus.json` golden-vector suites onto `I512` & `zenon_common::encoding::hex` (0 weakened assertions). Vectors now from go-zenon-v1 `5bc3368`: a point without hashes decodes to zero hashes instead of keeping the receiver's, error texts are go-zenon-v1's; `oracle_storage_election_data_decode_cases` added |
| 66 | `zenon-consensus` | `crates/zenon-consensus/tests/store_pin_test.rs` | `integration_test` | 8 | 646 | `PORTED_V2` | Phase 3: ported 8/8 Go `store_pin_test.go` branch-pinning tests onto `I512` & `ConsensusMomentumStore` (0 weakened assertions) |
| 67 | `zenon-consensus` | `crates/zenon-consensus/tests/common/mod.rs` | `integration_test` | 0 | 169 | `PORTED_V2` | Phase 3: ported shared mock harness onto narrow `ConsensusMomentumStore`/`ConsensusChain` + `MomentumEventHub` |
| 68 | `zenon-genesis` | `crates/zenon-genesis/src/lib.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 5: kept `#[cfg(test)] mod tests;` wiring under `#![forbid(unsafe_code)]` |
| 69 | `zenon-genesis` | `crates/zenon-genesis/src/tests.rs` | `src_test_mod` | 40 | 2028 | `PORTED_V2` | Phase 5: ported 39/39 unit tests (incl. Fable 5.2 dup-key/shrink-regrow JSON, depth 10,000, pure-L0 `MockKeyPair`, and `CheckGenesis` tests) onto `zenon_common::go_json` + `WireInt`/`U256`/`U512` + `GenesisVmCtx`/`FlatOverlay` (zero `deal_with_err`, zero `BigInt`, zero weakened assertions) + added `zenon-testkit` shrinking prop `prop_check_genesis_fusion_amount_classification_and_json_roundtrip` |
| 70 | `zenon-genesis` | `crates/zenon-genesis/tests/oracle_parity.rs` | `integration_test` | 2 | 397 | `PORTED_V2` | Phase 5: ported 2/2 golden-vector suites (`14,094`-block Alphanet hash `9e204601...eeb0` & `18`-block mock hash `0385d849...8fe5`, 0 assertions weakened). Vectors now from go-zenon-v1 `5bc3368` |
| 71 | `zenon-node` | `crates/zenon-node/src/zenon/legacy_db.rs` | `inline_cfg_test` | 5 | 141 | `PORTED_V2` | Phase 7: rewritten for v2 `check_data_dir` (go-zenon LevelDB **and** zenon-rs v1 `fjall` are both legacy; v2 store = `nom/state.db`): 4 ported with adapted assertions (§10.2 #9) + v1 `test_fresh_and_fjall_dirs_pass` `OBSOLETE` (§10.1) replaced by `test_fresh_and_v2_store_dirs_pass` + new `test_v1_fjall_data_dir_rejected_before_any_store_file_is_written` = `6` (`2` mutation-bound in `p7.json`) |
| 72 | `zenon-node` | `crates/zenon-node/src/zenon/zenon.rs` | `inline_cfg_test` | 2 | 80 | `PORTED_V2` | Phase 7: ported 2/2 onto the single v2 store (§10.2 #10) + `1` new (`return_error_fatal_policy_records_first_failure_and_halts`, mutation-bound) = `3`; P7 Iter 1: `+1` (`start_fails_closed_when_an_unimplemented_spork_is_active_at_the_frontier`, mutation-bound, §10.4) = `4`; section 17.9 |
| 73 | `zenon-node` | `crates/zenon-node/src/zenon/mock/zenon.rs` | `inline_cfg_test` | 8 | 454 | `PORTED_V2` | Phase 7: PORTED -> typed `MockNode` event log (`MockEvent`) + `ExecutionReceipt` (§10.2 #4): 8/8 ported + `2` new (`call_contract_records_the_producers_execution_receipt`, `spork_activation_listener_notifies_switcher_once_active`) = `10`; P7 Iter 1: `+1` (`spork_listener_attached_at_start_fires_for_an_already_active_spork`, mutation-bound, §10.4) = `11`; both spork listener tests `OBSOLETE`, §25.5 |
| 74 | `zenon-node` | `crates/zenon-node/src/node/config.rs` | `inline_cfg_test` | 20 | 524 | `PORTED_V2` | Phase 7: ported 20/20 (`test_rejected_json_overlay_leaves_defaults_unchanged` body adapted; `0` assertions weakened) |
| 75 | `zenon-node` | `crates/zenon-node/src/node/config_json.rs` | `inline_cfg_test` | 8 | 153 | `PORTED_V2` | Phase 7: ported 8/8 unchanged |
| 76 | `zenon-node` | `crates/zenon-node/src/node/mod.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 7: kept `#[cfg(test)] mod tests;` wiring |
| 77 | `zenon-node` | `crates/zenon-node/src/node/node.rs` | `inline_cfg_test` | 0 | 28 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` startup/teardown hooks (`0` tests) |
| 78 | `zenon-node` | `crates/zenon-node/src/node/rpc_exposure.rs` | `inline_cfg_test` | 1 | 36 | `PORTED_V2` | Phase 7: ported 1/1 unchanged |
| 79 | `zenon-node` | `crates/zenon-node/src/node/rpcstack.rs` | `inline_cfg_test` | 0 | 55 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` helpers (`0` tests) |
| 80 | `zenon-node` | `crates/zenon-node/src/node/tests.rs` | `src_test_mod` | 69 | 3071 | `PORTED_V2` | Phase 7: ported 69/69 onto the minimal `tokio` HTTP/1.1 + RFC 6455 transport (`crate::rpc::transport`; raw-socket probes, `WsError::Status(u16)`, startup-order probe API + RPC teardown, port-bind retry — §10.2 #7); P7 Iter 1: `+11` `test_p7_*` real-socket / lifecycle tests (§10.4, all mutation-bound) = `80`; +2 in `tests/invalid_peers.rs`: a node starts without the invalid entries of `Seeders` and `BootstrapPeers`, logs each once and dials the valid ones (expectations are the log of go-zenon-v1) |
| 81 | `zenon-node` | `crates/zenon-node/src/rpc/api_tests.rs` | `src_test_mod` | 12 | 1010 | `PORTED_V2` | Phase 7: ported 12/12 (`WireInt` replacing `BigInt`, transport `StatusCode`; §10.2 #12); P7 Iter 1: `+1` (`test_stats_os_info_batch_shares_cached_samples`, §10.4) = `13` |
| 82 | `zenon-node` | `crates/zenon-node/src/rpc/mod.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 7: kept `#[cfg(test)] mod api_tests;` wiring |
| 83 | `zenon-node` | `crates/zenon-node/src/rpc/server/handler.rs` | `inline_cfg_test` | 0 | 5 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/` (kept `#[cfg(test)] set_max_batch_response_bytes_for_test`; the real 25 MB budget is additionally driven end-to-end by `tests/bend_selector_rpc.rs`) |
| 84 | `zenon-node` | `crates/zenon-node/src/rpc/server/mod.rs` | `inline_cfg_test` | 0 | 10 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/` (kept `#[cfg(test)]` module wiring + `test_util`) |
| 85 | `zenon-node` | `crates/zenon-node/src/rpc/server/raw.rs` | `inline_cfg_test` | 6 | 84 | `PORTED_V2` | Phase 7: ported 6/6 unchanged |
| 86 | `zenon-node` | `crates/zenon-node/src/rpc/server/server.rs` | `inline_cfg_test` | 0 | 4 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/` (kept `#[cfg(test)] set_before_register` seam) |
| 87 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests.rs` | `src_test_mod` | 13 | 866 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/`: 13/13 onto the minimal transport (§10.2 #8); P7 Iter 1: `+1` (`test_batch_yields_to_other_tasks_between_inline_items`, mutation-bound, §10.4) = `14` |
| 88 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_go_parity.rs` | `src_test_mod` | 58 | 3072 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/`: 58/58; streaming-body admission now over a real socket (§10.2 #8) |
| 89 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_go_parity_2.rs` | `src_test_mod` | 56 | 2429 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/`: 56/56; `tokio-tungstenite` frames -> `transport::ws::Message` (§10.2 #8) |
| 90 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_parity.rs` | `src_test_mod` | 19 | 1206 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/`: 19/19 (§10.2 #8) |
| 91 | `zenon-node` | `crates/zenon-node/src/rpc/server/tests_phase6.rs` | `src_test_mod` | 9 | 596 | `PORTED_V2` | Phase 7: PORTED -> `crates/zenon-node/src/rpc/`: 9/9 (§10.2 #8) |
| 92 | `zenon-node` | `crates/zenon-node/src/rpc/api/ledger.rs` | `inline_cfg_test` | 0 | 10 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` wiring |
| 93 | `zenon-node` | `crates/zenon-node/src/rpc/api/mod.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 7: kept `#[cfg(test)] mod tests;` wiring |
| 94 | `zenon-node` | `crates/zenon-node/src/rpc/api/tests.rs` | `src_test_mod` | 25 | 1818 | `PORTED_V2` | Phase 7: ported 25/25 (`WireInt`, `counted_detailed_momentums` byte-budget helper, unreceived-scan fixture `query`; §10.2 #12). go-zenon-v1 re-base: the error of a descendant's amount does not name its index |
| 95 | `zenon-node` | `crates/zenon-node/src/rpc/api/subscribe/api.rs` | `inline_cfg_test` | 0 | 10 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` wiring |
| 96 | `zenon-node` | `crates/zenon-node/src/rpc/api/subscribe/mod.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 7: kept `#[cfg(test)] mod tests;` wiring |
| 97 | `zenon-node` | `crates/zenon-node/src/rpc/api/subscribe/tests.rs` | `src_test_mod` | 24 | 1413 | `PORTED_V2` | Phase 7: ported 24/24 unchanged |
| 98 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/accelerator.rs` | `inline_cfg_test` | 0 | 4 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` wiring |
| 99 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/bridge.rs` | `inline_cfg_test` | 0 | 4 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` wiring |
| 100 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/mod.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 7: kept `#[cfg(test)] mod tests;` wiring |
| 101 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/pillar.rs` | `inline_cfg_test` | 0 | 19 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` helpers |
| 102 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/plasma.rs` | `inline_cfg_test` | 0 | 4 | `PORTED_V2` | Phase 7: kept `#[cfg(test)]` wiring |
| 103 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/tests.rs` | `src_test_mod` | 22 | 2235 | `PORTED_V2` | Phase 7: ported 22/22 (`I512`/`WireInt` replacing `BigInt`, lock-free `FrontierView` fixtures; §10.2 #12) |
| 104 | `zenon-node` | `crates/zenon-node/tests/bend_laws.rs` | `integration_test` | 18 | 5100 | `PORTED_V2` | Phase 7: KEEP & EXTEND -> ported 18/18: all 10 `NODE_TESTS` + 8 `EXHAUSTIVE_TESTS` preserved verbatim (names, scenario counts, trace contract); `rand::StdRng` replaced by a seeded `WyRand` shim with the same call surface (§10.2 #11); the 7 new suites run through layer-local runners (§4 `N22`–`N81`) |
| 105 | `zenon-node` | `crates/zenon-node/tests/chain_tests.rs` | `integration_test` | 22 | 1390 | `PORTED_V2` | Phase 7: ported 22/22 onto the coalesced v2 `Chain`/`ChainCache` store (§10.2 #5) |
| 106 | `zenon-node` | `crates/zenon-node/tests/protocol_mock_tests.rs` | `integration_test` | 69 | 5039 | `PORTED_V2` | Phase 7: ported 69/69 onto concrete `Chain` + `zenon-chain` dev-only `test-hooks` (`ChainTestHooks`) and typed `ProtocolError` predicates; `5` tests assert the Phase 6 C3 `UncommittedBody` disposition (§10.2 #1–#3); go-zenon-v1 #103/#115/#224: the 6 `test_download_*` tests drive the v1 downloader; `..._too_deep_only_because_the_local_chain_grew_drops_nobody` became `..._drops_the_origin` (v1 `ErrBatchMisplaced` twice); go-zenon-v1 consensus: +1 test (§14.2) |
| 107 | `zenon-node` | `crates/zenon-node/tests/verifier_context_test.rs` | `integration_test` | 7 | 728 | `PORTED_V2` | Phase 7: ported 7/7 onto `ChainTestHooks` call counters replacing the v1 `CountingChain` decorator (§10.2 #6) |
| 108 | `zenon-nom` | `crates/zenon-nom/tests/nom_unit_tests.rs` | `integration_test` | 53 | 2237 | `PORTED_V2` | Phase 0b/1b: ported 47/47 onto `WireInt`, `zenon_store::Patch`, & native iterative `protowire`/`rlp`/`go_json` (0 assertions weakened) + added `test_de_proto_momentum_error_precedence` (`hash -> previous_hash -> changes_hash -> content`). go-zenon-v1 re-base: amounts and nonces are refused with go-zenon-v1's rules and texts. Repeated JSON keys: `…_repeated_descendant_key_merges` -> `…_repeated_descendant_key_replaces`; a repeated `momentumAcknowledged` or `momentum` replaces the first, byte arrays and Unicode-folded keys are refused or ignored, and a descendant's error has no path, as recorded in `json_decode_cases` (`crates/zenon-nom/tests/oracle_json.rs`). Added `encoding_refuses_an_amount_outside_256_bits` and `null_descendants_reported_as_none_are_read_as_null` |
| 109 | `zenon-nom` | `crates/zenon-nom/tests/oracle_parity.rs` | `integration_test` | 2 | 909 | `PORTED_V2` | Phase 0b: ported 2/2 golden-vector suites + strengthened with `proto_encoded_len()` & `rlp_encoded_len()` checks on every vector. Vectors now from go-zenon-v1 `5bc3368`: a block amount must be 1 to 77 decimal digits in JSON and at most 32 bytes in protobuf and RLP (go-zenon read other text as 0 and longer integers as they are), `DetailedMomentum` JSON is `{"blocks","momentum"}`. The assertions on `verify_signature()` are gone with that function, which nothing but `is_valid_signature()` and tests called: `go-zenon-v1` has no error for a signature, a key of another length makes it invalid (`crypto.VerifyEd25519`). `is_valid_signature()` is still compared for the same cases |
| 110 | `zenon-p2p` | `crates/zenon-p2p/src/config.rs` | `inline_cfg_test` | 3 | 222 | `PORTED_V2` | Phase 6: ported 3/3 onto `#![forbid(unsafe_code)]`, `zenon_common::sync`/`define_error!` (0 weakened assertions); `default_seeders_are_valid_and_unique` checks the default list itself instead of `Net::nodes`, which is gone (go-zenon-v1 parses the seeders in its servers); `key_save_and_load_roundtrip` changed for go-zenon-v1, see section 17.2 |
| 111 | `zenon-p2p` | `crates/zenon-p2p/src/message.rs` | `inline_cfg_test` | 2 | 43 | `PORTED_V2` | Phase 6: ported 2/2 onto `zenon_common::rlp` (zero `alloy-rlp`/`bytes`) |
| 112 | `zenon-p2p` | `crates/zenon-p2p/src/peer_error.rs` | `inline_cfg_test` | 3 | 96 | `PORTED_V2` | Phase 6: ported 3/3 onto `define_error!` (zero `thiserror`); go-zenon-v1 disconnect reasons: names, and what a payload decodes to, are those of v1 `types.go` (a lone number is a reason, `c0` is 0, a malformed payload is 2). The decode cases moved from `disc_reason_rlp_roundtrip` to the added `disc_payloads_are_read_as_in_go`, with the results of v1 |
| 113 | `zenon-p2p` | `crates/zenon-p2p/src/protocol.rs` | `inline_cfg_test` | 1 | 34 | `PORTED_V2` | Phase 6: ported 1/1 onto unified `ProtoRw`; go-zenon-v1 port: +1, a protocol cannot end the session through the token it is given |
| 114 | `zenon-p2p` | `crates/zenon-p2p/src/discover/database.rs` | `inline_cfg_test` | 17 | 642 | `PORTED_V2` | Phase 6: ported 17/17 from `fjall` onto `zenon_store::AtomicSnapFile` + `DirLock` (preserving corruption-quarantine vs lock-contention tests; 0 weakened assertions); go-zenon-v1 discovery port (#112): the store is rewritten to v1's bounded nodeDB and its Go tests are ported. Kept: `signed_varint_roundtrip`; renamed: `persistent_version_mismatch_flushes_db` -> `another_schema_version_drops_every_record`, `persistent_corrupt_nodedb_is_quarantined_and_recreated` -> `corrupt_store_is_moved_aside`, `locked_nodedb_returns_error_without_quarantine_and_preserves_data` -> `locked_store_is_neither_shared_nor_moved_aside`, `persistent_rapid_writes_coalesce_and_persist_on_close` -> `flush_persists_and_retries`. OBSOLETE: the 8 `expire_nodes_*`, `expirer_runs_before_first_bond` (v1 always expires hourly and has no keep-until-first-bond rule; replaced by `expiry_rules`); `close_waits_for_running_sweep`, `drop_without_close_exits_expirer_promptly` (no expirer thread; expiry is one critical section); `query_seeds_releases_iterator_after_each_batch`, `query_seeds_close_race` (no iterators or cursor; replaced by `query_seeds_returns_recently_answering_nodes_in_order` and `concurrent_writes_stay_bounded`); added `nothing_is_left_of_a_failed_move`, and `corrupt_store_is_moved_aside` looks into the file that was moved and also covers a snapshot of an unknown version. Only `nodedb.snap` is ever moved: section 17.2 |
| 115 | `zenon-p2p` | `crates/zenon-p2p/src/discover/node.rs` | `inline_cfg_test` | 2 | 146 | `PORTED_V2` | Phase 6: ported 2/2 onto `zenon_common::rlp` & `zenon-common` crypto; go-zenon-v1 discovery port: added `parse_node_matches_go_parse_enode` and `parse_node_errors_match_go_parse_enode` (expectations are the output of v1's `ParseEnode`) |
| 116 | `zenon-p2p` | `crates/zenon-p2p/src/discover/table.rs` | `inline_cfg_test` | 4 | 461 | `PORTED_V2` | Phase 6: ported 4/4 onto `zenon_common::{sync, rand::WyRand, cancel}` (C6 `RandomState` maps); go-zenon-v1 discovery port (#111): bonds are bound to the endpoint that answered, so the protocol moved from `udp.rs` into the table and its tests to `crates/zenon-p2p/src/discover/table/tests.rs` (the mock `Transport` is gone; `testing.rs` scripts a fake socket and clock). go-zenon-v1 #110 replaced the full-bucket rule, with v1's tests in `discover/bucket.rs` and `discover/table/tests/buckets.rs`: `replacement_revalidates_bucket_after_ping` -> `replacement_enters_as_it_is_now` and `newcomers_do_not_displace_live_peers`, `replacement_can_run_again_and_sees_same_pointer_refresh` -> `peer_heard_from_during_its_probe_stays`, `replacement_pings_one_at_a_time_per_bucket` -> `silent_peer_leaves_after_one_unanswered_ping`; `ping_replace_restores_record_deleted_during_refresh` OBSOLETE (bonds are committed whole, never restored); lookups and seeds follow v1 (three rounds of three peers, no periodic refresh), with tests in `discover/table/tests/lookup.rs`; `wildcard_udp_listener_dual_stack_ipv4_and_ipv6` expects v1's loopback address for a wildcard socket; `bootstrap_uses_seeds_and_stored_peers` in `discover/table/tests/lookup.rs` (added in the discovery port) OBSOLETE with the legacy server port: v1 has no bootstrap lookup, the server dials seeds and stored nodes over TCP, replaced by `seeds_are_dialed_over_tcp` and `stored_nodes_are_dialed` in `legacy/server/tests/dialing.rs` |
| 117 | `zenon-p2p` | `crates/zenon-p2p/src/discover/udp.rs` | `inline_cfg_test` | 9 | 1017 | `PORTED_V2` | Phase 6: ported 9/9 onto zero-`unsafe` stdlib/tokio UDP sockets & `zenon_common::rlp` (zero `socket2`/`alloy-rlp`); go-zenon-v1 discovery port: `expired_matches_go_time_unix_overflow` OBSOLETE (v1 compares whole signed seconds; replaced by `expiration_is_compared_in_whole_seconds`) and `expired_signed_and_strict_rlp_decoding` OBSOLETE (v1 ignores extra list elements; replaced by `packets_tolerate_trailing_elements_only`, which still rejects bytes after the packet); `node_from_rpc_validates_id` OBSOLETE (v1 has no such step; identities and IP lengths are covered by `neighbors_skip_unusable_records`, destinations by `findnode_filters_relayed_neighbors_by_sender` and the `relay.rs` matrix); go-zenon-v1 #111: the protocol tests moved to `discover/table/tests.rs`: the 4 `findnode_*`, `read_loop_survives_receive_errors`, `one_public_ip_cannot_fill_the_identity_store`, `table_close_waits_for_nat_unmapping`, `wildcard_udp_listener_dual_stack_ipv4_and_ipv6` (same names), `ping_versions_and_own_identity` -> `unusable_packets_are_ignored`, `findnode_rejects_invalid_neighbor_ids_before_bonding` -> `findnode_drops_invalid_identities`, `inbound_bonding_limits_coalescing_and_close` -> `probes_are_bounded_and_coalesced` and `own_bonds_wait_for_a_slot_and_fail_on_close`, `live_loopback_udp_ping_pong` -> `live_loopback_tables_bond_both_ways`, `live_loopback_lookup_bonds_partial_neighbors_on_timeout` -> `live_loopback_lookup_returns_partial_neighbors` |
| 118 | `zenon-p2p` | `crates/zenon-p2p/src/switcher/server.rs` | `inline_cfg_test` | 24 | 641 | `PORTED_V2` | Phase 6: ported 24/24 onto event-driven `activation_notify` & `AtomicView` (legacy stopped outside `lifecycle` lock; 0 weakened assertions); +1, a message over the limit is refused and the session goes on, on either transport; `start_warns_on_empty_libp2p_bootstrap` `OBSOLETE` (go-zenon-v1's switcher has no such warning, and its text is no longer true: known peers are handed over at the switch. What it warned of is tested in `switcher/server/tests/cutover.rs`, section 15); +2, a stop ends the switch before the next attempt, and a backend that did not start is stopped before it |
| 119 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/peer.rs` | `inline_cfg_test` | 6 | 635 | `PORTED_V2` | Phase 6: ported 6/6 onto unified `ProtoRw` (deleted `wstart`/`werr` channel dance); go-zenon-v1 legacy peer port: `pings_are_answered_by_one_writer` and `ping_tick_while_pong_is_pending` (now `ping_tick_while_pongs_are_pending`) expect one pong per ping and a bounded queue, as v1 does not merge pongs; a failed pong write ends the session as a network error; `disconnect_waits_for_writes_ahead_of_close` is OBSOLETE, since v1 does the opposite, and replaced by `disconnect_does_not_stall_behind_a_blocked_write` (Go `TestLegacyPeerDisconnectDoesNotStallBehindBlockedWrite`) and `close_does_not_wait_long_for_the_remote_side`; `proto_handshake_decodes_non_utf8_name_and_cap_bytes` uses a real key, as v1 refuses an ID off the curve; added `a_protocol_that_panics_ends_the_session` |
| 120 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/rlpx.rs` | `inline_cfg_test` | 11 | 661 | `PORTED_V2` | Phase 6: ported 11/11 onto `zenon_common::rlp` & stack `U256` (zero `alloy-rlp`/`num-bigint`); go-zenon-v1 legacy peer port: `handshake_phase_frame_bounds` expects a hello of up to 2,056 bytes, as v1 bounds only its frame; `read_protocol_handshake_lenient_disc_reason` is now `read_protocol_handshake_disc_reason`, whose payload with a trailing byte gives 2; added `a_frame_takes_memory_as_it_arrives` (Go `readFullDoubling`); `frame_bound_against_payload_bound` pinned a wrong bound: it took a payload of 10 MiB + 1 byte because the frame of a short code still fits, which v1 refuses (`ErrMsgTooLarge`); added `payloads_that_are_too_large_are_not_sent`; added `handshake_messages_are_checked_field_by_field`, with the answers of v1; added `closing_does_not_pass_the_handshake_deadline`; added `ct_eq_compares_lengths_and_every_byte` |
| 121 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/server.rs` | `inline_cfg_test` | 7 | 442 | `PORTED_V2` | Phase 6: ported 7/7 onto zero-`unsafe` `tokio::net::TcpSocket` & `zenon_common::{sync, cancel}` (zero `socket2`); go-zenon-v1 discovery port: added `seeds_are_protected_before_the_node_database_is_loaded` (Go `TestLegacyServerProtectsSeedsBeforeNodeDBLoad`); go-zenon-v1 legacy server port: the actor loop is gone, a connection is one task, so its two tests are OBSOLETE: `wait_expire_task_returns_on_quit` (no wait task) and `stop_does_not_strand_run_loop_on_checkpoint` (no checkpoints), both replaced by `stop_does_not_wait_for_silent_connections` in `legacy/server/tests/dialing.rs`. Static and trusted nodes, `no_dial` and `dial_timeout` do not exist in v1; the tests that set them no longer do. `wildcard_tcp_listener_dual_stack_and_sorts_peer_caps` expects `127.0.0.1` in our record, as v1 `SelfEnode` gives, not `[::]`. `start_cleans_up_after_listen_failure` uses a port that is free for UDP too |
| 122 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/nat/mod.rs` | `inline_cfg_test` | 2 | 64 | `PORTED_V2` | Phase 6: ported 2/2 onto `zenon_common::sync` |
| 123 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/nat/natpmp.rs` | `inline_cfg_test` | 1 | 14 | `PORTED_V2` | Phase 6: ported 1/1 unchanged |
| 124 | `zenon-p2p` | `crates/zenon-p2p/src/legacy/nat/natupnp.rs` | `inline_cfg_test` | 1 | 25 | `PORTED_V2` | Phase 6: ported 1/1 unchanged |
| 125 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/bootstrap.rs` | `inline_cfg_test` | 1 | 65 | `PORTED_V2` | Phase 6: ported 1/1 (reference `rust-libp2p` kept intact through Phase 7 alongside `P2P-A` `modern/` for Phase 8 3-way interop). Phase 8 Wave A: `PORTED -> crates/zenon-p2p/src/modern/backend/bootstrap.rs` (`bootstrap_parsing_cases`, unchanged assertions on the hand-rolled `Multiaddr`/base58 PeerId; §11). An invalid entry between valid ones is now skipped instead of failing the list: `parsePeerAddrList` of go-zenon-v1 logs it and goes on |
| 126 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/identity.rs` | `inline_cfg_test` | 1 | 37 | `PORTED_V2` | Phase 6: ported 1/1 (reference `rust-libp2p` kept intact through Phase 7). Phase 8 Wave A: `PORTED -> crates/zenon-p2p/src/modern/backend/identity.rs` (`identity_conversions_and_roundtrips`; the `libp2p::identity::Keypair` round trip became a `ModernIdentity` round trip, plus `16Uiu2` text-form and off-curve `NodeId` rejection assertions; §11) |
| 127 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/peer.rs` | `inline_cfg_test` | 2 | 412 | `PORTED_V2` | Phase 6: ported 2/2 onto unified `ProtoRw` (reference `rust-libp2p` kept intact through Phase 7). Phase 8 Wave A: `PORTED -> crates/zenon-p2p/src/modern/backend/peer.rs` (2/2, test stream adapters moved from `futures::io` to `tokio::io`; §11); go-zenon-v1 parity: §16 |
| 128 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/peerdb.rs` | `inline_cfg_test` | 7 | 436 | `PORTED_V2` | Phase 6: ported 7/7 from `fjall` onto `zenon_store::AtomicSnapFile` + `DirLock`. Phase 8 Wave A: `PORTED -> crates/zenon-p2p/src/modern/backend/peerdb.rs` (7/7, on-disk format unchanged; §11); go-zenon-v1 parity: `+8`, §16 |
| 129 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/server.rs` | `inline_cfg_test` | 18 | 1879 | `PORTED_V2` | Phase 6: ported 18/18 onto `AtomicView` & `zenon_common::{sync, cancel}` (reference `rust-libp2p` kept intact through Phase 7). Phase 8 Wave A: `PORTED -> crates/zenon-p2p/src/modern/backend/server/tests.rs` (18/18 names kept; raw `rust-libp2p` attacker/probe clients replaced by raw P2P-A `ModernServer` clients; §11.2); go-zenon-v1 parity: five of the 18 pinned go-zenon behaviour and are replaced, §16.1 |
| 130 | `zenon-p2p` | `crates/zenon-p2p/src/libp2p/stream_rw.rs` | `inline_cfg_test` | 2 | 232 | `PORTED_V2` | Phase 6: ported 2/2 onto `zenon_common::rlp`. Phase 8 Wave A: `PORTED -> crates/zenon-p2p/src/modern/backend/stream_rw.rs` (the module now holds 4 tests: these 2 + `limit_write_deadline_cuts_short_stalled_write` + `burst_write_while_reading_does_not_lose_wakeup`, adapters moved to `tokio::io`; §11) |
| 131 | `zenon-p2p` | `crates/zenon-p2p/tests/oracle_parity.rs` | `integration_test` | 11 | 1420 | `PORTED_V2` | Phase 6: ported 8/8 `p2p.json` + `rlp.json` golden-vector suites onto `zenon_common::rlp` (0 assertions weakened). Vectors now from go-zenon-v1 `5bc3368`: message codes in the vectors are those on the wire (`0x10..0x18`). 11 tests with the 3 `p2p_a_*` of §11.4. From `p2p_oracle_proto_handshake_disc_reason_and_node_rlp_parity`, the names of the disconnect reasons, the decoding of their payloads (`disc_reason_decode_cases`) and the enode record `zero_ip_and_ports` moved to `crates/zenon-p2p/tests/oracle_disc_reasons.rs` (`disc_reasons_have_the_names_of_go_zenon_v1`, `disc_payloads_are_read_as_by_go_zenon_v1`, `an_enode_record_without_an_address_is_refused`). They compare all 15 names, and all 8 payloads both leniently and strictly; the record is refused instead of read as `0.0.0.0`. `p2p_oracle_nodedb_keys_varints_and_peer_id_parity` compares `node_empty_field` whole since 34.6 |
| 132 | `zenon-pillar` | `crates/zenon-pillar/src/content_selector.rs` | `inline_cfg_test` | 3 | 102 | `PORTED_V2` | Phase 7: ported 3/3 unchanged (`go_heap` `Init`/`Pop`/`Fix` sift-order parity) |
| 133 | `zenon-pillar` | `crates/zenon-pillar/src/lib.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 7: kept `#[cfg(test)] mod tests;` wiring |
| 134 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_acknowledgement_test.rs` | `src_test_mod` | 1 | 164 | `PORTED_V2` | Phase 7: ported 1/1 (requirement assertion moved into the shared fixture helper, still enforced) + `1` new (`test_content_selector_acknowledgement_paths_match_canonical_filter`: `content`/`content_owned`/`content_arcs` acknowledgement filtering equals `AcknowledgementRequirement::filter`) = `2` |
| 135 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_byte_budget_test.rs` | `src_test_mod` | 12 | 856 | `PORTED_V2` | Phase 7: ported 12/12 (`test_content_byte_budget_list_prefix_allowance_crossing` body adapted; `0` assertions weakened) |
| 136 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_prealloc_test.rs` | `src_test_mod` | 1 | 134 | `PORTED_V2` | Phase 7: ported 1/1 unchanged |
| 137 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_proto_budget_test.rs` | `src_test_mod` | 1 | 116 | `PORTED_V2` | Phase 7: ported 1/1 unchanged |
| 138 | `zenon-pillar` | `crates/zenon-pillar/src/tests/content_selector_test.rs` | `src_test_mod` | 6 | 597 | `PORTED_V2` | Phase 7: ported 6/6 unchanged |
| 139 | `zenon-pillar` | `crates/zenon-pillar/src/tests/manager_gate_test.rs` | `src_test_mod` | 3 | 149 | `PORTED_V2` | Phase 7: ported 3/3 + `3` new event-loop tests (`test_slot_deadline_follows_protocol_clock`, `test_producer_event_queue_is_bounded_and_non_blocking`, `test_event_loop_runs_our_slot_and_stop_joins_it`) = `6` (`3` mutation-bound); P7 Iter 1: `+1` (`test_slot_deadline_and_loop_cancel_force_stop_the_producer_task`, `2` mutations, §10.4) = `7` |
| 140 | `zenon-pillar` | `crates/zenon-pillar/src/tests/mod.rs` | `src_test_mod` | 0 | 11 | `PORTED_V2` | Phase 7: kept module wiring (+ `bend_selector_rpc` is an integration target, §4 `N72`) |
| 141 | `zenon-pillar` | `crates/zenon-pillar/src/tests/rlp_size_validation_test.rs` | `src_test_mod` | 4 | 246 | `PORTED_V2` | Phase 7: ported 4/4 (`test_content_byte_budget_unencodable_block_rejected` body adapted; `0` assertions weakened) |
| 142 | `zenon-pillar` | `crates/zenon-pillar/src/tests/stubs.rs` | `src_test_mod` | 0 | 455 | `PORTED_V2` | Phase 7: kept shared stubs (`Broadcaster`, consensus, chain fixtures) on v2 APIs |
| 143 | `zenon-pillar` | `crates/zenon-pillar/src/tests/worker_updater_test.rs` | `src_test_mod` | 3 | 147 | `PORTED_V2` | Phase 7: ported 3/3 (`price_update` free function over `AccountPool` + `ProtocolParams`; `0` assertions weakened) |
| 144 | `zenon-pow` | `crates/zenon-pow/src/dp.rs` | `inline_cfg_test` | 23 | 782 | `PORTED_V2` | Phase 2a: ported 21/21 onto `const U256` / `i128::div_euclid` + `I512::floor_div` (`Div`) / `define_error!` + transparent `BasePlasmaError::Vm` (strengthened 129-bit `I512` fallback & `Error::source()` checks; zero weakened assertions) + added 2 `zenon-testkit` shrinking props (`prop_next_resource_price_floor_div_and_bend_parity`, `prop_valid_price_higher_price_and_base_plasma_invariants`) go-zenon-v1 #159: 4 `should_panic` tests now assert v1's result (§14.1) |
| 145 | `zenon-pow` | `crates/zenon-pow/src/pow.rs` | `inline_cfg_test` | 10 | 367 | `PORTED_V2` | Phase 2a: ported 9/9 onto `I512::trunc_div` (`Quo`) + `low_u64()` + zero-alloc `const fn` PR #346 legacy wraparound + `zenon_common::crypto::fill_random_bytes` (zero `zenon-wallet` dep) + added shrinking prop `prop_pow_threshold_monotonic_and_pr346_boundary_parity` |
| 146 | `zenon-pow` | `crates/zenon-pow/tests/oracle_parity.rs` | `integration_test` | 9 | 680 | `PORTED_V2` | Phase 2a: ported 9/9 `testdata/vectors/pow_dp.json` golden-vector suites onto `I512` & `zenon_common::encoding::hex` (0 assertions weakened). Vectors now from go-zenon-v1 `5bc3368` |
| 147 | `zenon-protocol` | `crates/zenon-protocol/src/chain_bridge.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 6: kept `#[cfg(test)] mod tests;` wiring onto concrete `Chain`/`Consensus`/`Supervisor`/`PinnedStagedView` |
| 148 | `zenon-protocol` | `crates/zenon-protocol/src/error.rs` | `inline_cfg_test` | 1 | 50 | `PORTED_V2 (3 OBSOLETE -> Section 9)` | Phase 6: deleted `GoError`/`Sentinel` pointer-identity tests (`foreign_find`, `sentinel_identity_not_message`, `wrap_and_custom_is` — audited 1-for-1 in **Section 9**) and replaced with typed `ProtocolError` `error_predicates_and_anti_poisoning_contract` (`SideChainRejected`, `UncommittedBody`, `VmRunPanic` non-poisoning/non-quarantine) |
| 149 | `zenon-protocol` | `crates/zenon-protocol/src/handler.rs` | `inline_cfg_test` | 0 | 13 | `PORTED_V2` | Phase 6: ported test hooks onto `zenon_common::{sync, cancel}` & C6 `RandomState` |
| 150 | `zenon-protocol` | `crates/zenon-protocol/src/handler_decode_gather_tests.rs` | `src_test_mod` | 11 | 392 | `PORTED_V2` | Phase 6: ported 11/11 onto `zenon_common::rlp` & typed `ProtocolError` (0 weakened assertions); go-zenon-v1 strict decoding: the lazy `RlpListStream` is gone, the gather tests pass the decoded hashes (same cases, same assertions) |
| 151 | `zenon-protocol` | `crates/zenon-protocol/src/lib.rs` | `inline_cfg_test` | 0 | 4 | `PORTED_V2` | Phase 6: kept `#[cfg(test)] mod tests;` wiring |
| 152 | `zenon-protocol` | `crates/zenon-protocol/src/peer.rs` | `inline_cfg_test` | 1 | 101 | `PORTED_V2` | Phase 6: ported 1/1 onto `zenon_common::{sync, lru}` & C6 `RandomState` |
| 153 | `zenon-protocol` | `crates/zenon-protocol/src/peer_broadcast.rs` | `inline_cfg_test` | 0 | 6 | `PORTED_V2` | Phase 6: kept test helper wiring |
| 154 | `zenon-protocol` | `crates/zenon-protocol/src/protocol.rs` | `inline_cfg_test` | 4 | 67 | `PORTED_V2` | Phase 6: ported 4/4 onto `zenon_common::rlp` (zero `alloy-rlp`) |
| 155 | `zenon-protocol` | `crates/zenon-protocol/src/prque.rs` | `inline_cfg_test` | 4 | 74 | `OBSOLETE` | Phase 6: ported 4/4 unchanged; go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 156 | `zenon-protocol` | `crates/zenon-protocol/src/quarantine.rs` | `inline_cfg_test` | 1 | 27 | `PORTED_V2` | Phase 6: ported 1/1 onto `zenon_common::sync` & C6 `RandomState` |
| 157 | `zenon-protocol` | `crates/zenon-protocol/src/request_budget.rs` | `inline_cfg_test` | 4 | 109 | `PORTED_V2` | Phase 6: ported 4/4 onto v2 `8x` DB-miss cost (`REQUEST_MISS_COST = 8.0`) & `8,192/s` lookup / `16 MiB/s` byte buckets. Now 14 tests of go-zenon-v1's budget, see §19.7 |
| 158 | `zenon-protocol` | `crates/zenon-protocol/src/sidechain_rejection.rs` | `inline_cfg_test` | 7 | 441 | `PORTED_V2` | Phase 6: ported 5/5 onto typed `ProtocolError` + added `c3_anti_poisoning_split_disposition`; go-zenon-v1: added `oversized_account_blocks_are_a_body_failure` |
| 159 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_broadcast_test.rs` | `src_test_mod` | 9 | 804 | `PORTED_V2` | Phase 6: ported 9/9 onto v2 `zenon-p2p`/`zenon-common` (0 weakened assertions) |
| 160 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_budget_test.rs` | `src_test_mod` | 23 | 1331 | `PORTED_V2` | Phase 6: ported 23/23 onto v2 `RequestBudget` & `8x` miss penalty (0 weakened assertions). What a request costs and when it waits follows go-zenon-v1 now, see §19.7 |
| 161 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_getblocks_test.rs` | `src_test_mod` | 17 | 709 | `PORTED_V2` | Phase 6: ported 17/17 onto `zenon_common::rlp` & concrete `Chain` (0 weakened assertions); go-zenon-v1 strict decoding: `handle_get_blocks_malformed_payload_is_rejected` pinned one lookup before the malformed item; v1 decodes the request first, so it asserts none, and a decode error for every case |
| 162 | `zenon-protocol` | `crates/zenon-protocol/src/tests/handler_lifecycle_test.rs` | `src_test_mod` | 19 | 1299 | `PORTED_V2` | Phase 6: ported 16/16 onto `LocalTaskTracker`, `zenon_common::cancel`, and concrete `Chain` + added `broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain` (binding `broadcaster.rs:83` fatal handler) and `sync_session_end_calls_drain_storage` / `syncer_idle_tick_calls_drain_storage` (see §9.2); go-zenon-v1 #101/#118: `fetcher_verdict_does_not_quarantine_relayer` pinned upstream and became `fetcher_verdict_quarantines_the_deliverer` (v1 quarantines whoever delivers an invalid momentum); the fetcher panic test drives the v1 fetcher; go-zenon-v1 strict decoding: `trailing_rlp_bytes_ignored_on_blocks_new_block_and_tx_msgs` pinned upstream and became `trailing_rlp_bytes_refused_on_blocks_new_block_and_tx_msgs`; new file `tests/disconnect_test.rs` covers every message code and disconnect reason; go-zenon-v1 #103/#115/#224: `announce_peer_{returns_after_stop,queues_while_running}` (hand-over to the old syncer) became `handle_refuses_after_stop`; `downloader_insert_chain_panic_invokes_fatal_handler` moved to `downloader::tests::session_test::panic_in_an_import_is_fatal`; the three `drain_storage` tests run a session with a silent peer; added `broadcaster_create_momentum_calls_fatal_on_unimplemented_active_spork`; §17.10 |
| 163 | `zenon-protocol` | `crates/zenon-protocol/src/tests/mod.rs` | `src_test_mod` | 0 | 278 | `PORTED_V2` | Phase 6: ported shared protocol test fixtures |
| 164 | `zenon-protocol` | `crates/zenon-protocol/src/tests/readiness_test.rs` | `src_test_mod` | 12 | 561 | `OBSOLETE` | Phase 6: ported 12/12 onto v2 `Handler` (0 weakened assertions); go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 165 | `zenon-protocol` | `crates/zenon-protocol/src/tests/unproductive_peer_test.rs` | `src_test_mod` | 21 | 1180 | `OBSOLETE` | Phase 6: ported 23/23 onto v2 `Handler` & `PeerQuarantine` (0 weakened assertions); go-zenon-v1 #101/#118: `child_admitted_once_per_peer_while_syncing` became `children_of_the_head_are_imported_while_syncing` (v1 counts queued children only); `child_admission_by_node_and_parent` and `child_admission_stale_head_and_cap` are `OBSOLETE` (upstream once-per-head table removed; replaced by `fetcher::tests::admission_while_syncing_and_child_cap`); go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 166 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/mod.rs` | `inline_cfg_test` | 0 | 46 | `PORTED_V2` | Phase 6: kept test module wiring |
| 167 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/reject_hook_tests.rs` | `src_test_mod` | 1 | 47 | `OBSOLETE` | Phase 6: ported 1/1 onto typed `ProtocolError`; go-zenon-v1 #101/#118: file removed; replaced by `fetcher::tests::import_outcome_is_reported` |
| 168 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/stop_tests.rs` | `src_test_mod` | 6 | 165 | `PORTED_V2` | Phase 6: ported 7/7 onto `zenon_common::cancel`; go-zenon-v1 #101/#118: rewritten for the v1 fetcher; the verification, insertion, broadcast, abort and loop cases are `stop_waits_for_an_import`, `stop_waits_for_an_import_that_fails`, `stop_waits_for_the_expiry_sweep`, `stop_leaves_queued_momentums_alone`, `stop_abandons_a_stuck_write`, `stop_is_idempotent_and_prompt` |
| 169 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/test_util.rs` | `src_test_mod` | 0 | 443 | `PORTED_V2` | Phase 6: ported shared fetcher test helpers; go-zenon-v1 #101/#118: fixture of the v1 fetcher tests |
| 170 | `zenon-protocol` | `crates/zenon-protocol/src/fetcher/tests.rs` | `src_test_mod` | 5 | 120 | `PORTED_V2` | Phase 6: ported 21/21 onto v2 `Fetcher` (0 weakened assertions); go-zenon-v1 #101/#118: the 21 upstream tests exercised the removed actor fetcher (arrival delay, hash limit, per-announce requester) and are `OBSOLETE`; admission and import outcomes are here, announcements in `notify_tests.rs` (20 tests), failover and reply routing in `retry_tests.rs` (20), request writing in `send_tests.rs` (7), all ports of the v1 tests; end to end in `tests/announce_test.rs` (6) |
| 171 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/mod.rs` | `inline_cfg_test` | 0 | 34 | `PORTED_V2` | Phase 6: kept test module wiring |
| 172 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/peer.rs` | `inline_cfg_test` | 1 | 42 | `OBSOLETE` | Phase 6: ported 1/1 onto `zenon_common::sync`; go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 173 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/queue.rs` | `inline_cfg_test` | 1 | 40 | `OBSOLETE` | Phase 6: ported 1/1 onto `zenon_common::sync`; go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 174 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/ancestor_test.rs` | `src_test_mod` | 9 | 318 | `OBSOLETE` | Phase 6: ported 9/9 onto v2 `Downloader` (0 weakened assertions); go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 175 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/hash_fetch_liveness_test.rs` | `src_test_mod` | 6 | 391 | `OBSOLETE` | Phase 6: ported 6/6 onto v2 `Downloader` (0 weakened assertions); go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 176 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/import_deferred_test.rs` | `src_test_mod` | 3 | 354 | `OBSOLETE` | Phase 6: ported 3/3 onto typed `ProtocolError::ImportDeferred` (0 weakened assertions); go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 177 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/import_failure_test.rs` | `src_test_mod` | 3 | 320 | `OBSOLETE` | Phase 6: ported 3/3 onto typed `ProtocolError` & `PeerQuarantine` (0 weakened assertions); go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 178 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/mod.rs` | `src_test_mod` | 0 | 472 | `PORTED_V2` | Phase 6: ported 1/1 & shared downloader test harness; go-zenon-v1 #103/#115/#224: harness of the v1 downloader tests; `end_to_end_synchronise_and_terminate` is retired, see §19.1 |
| 179 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/processing_test.rs` | `src_test_mod` | 1 | 106 | `OBSOLETE` | Phase 6: ported 1/1 onto v2 `Downloader`; go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 180 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/session_end_test.rs` | `src_test_mod` | 4 | 243 | `OBSOLETE` | Phase 6: ported 4/4 onto v2 `Downloader`; go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 181 | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/stall_test.rs` | `src_test_mod` | 12 | 956 | `OBSOLETE` | Phase 6: ported 12/12 onto v2 `Downloader` (0 weakened assertions); go-zenon-v1 #103/#115/#224: file removed with the upstream downloader, see §19.1 |
| 182 | `zenon-protocol` | `crates/zenon-protocol/src/chain_bridge/tests.rs` | `src_test_mod` | 23 | 1476 | `PORTED_V2` | Phase 6: ported all 15 tests onto concrete `Chain`/`PinnedStagedView` + `RecordingChainListener` (`delete_calls` rollback checks restored) + `FaultBackend` + added 3 fatal-handler tests binding all 3 `(self.fatal)` sites & 1 live Stages 2–5 `ProtocolManager` test (see §9.2 for concrete-`Chain` adaptations); go-zenon-v1: added `chain_reads_survive_a_concurrent_rollback` and the body-failure, admission and spork tests of #147/#101; go-zenon-v1 consensus: +1 test (§14.2); §17.10 |
| 183 | `zenon-vm` | `crates/zenon-vm/src/bend_faults.rs` | `inline_cfg_test` | 4 | 91 | `OBSOLETE` | Phase 4: ported 4/4 onto `zenon_common::sync::Mutex` (3 default / 3 `--features bend-faults`, keeping all 21 fault hooks intact through Phases 4–7). Phase 8 Wave B1: file deleted; all 4 tests (`fault_catalog_has_21_unique_names`, `compiled_in_tracks_the_feature`, `disabled_feature_never_arms`, `enabled_feature_records_and_drains_cleanly`) `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` — catalog uniqueness and arming are now checked by `node_faults.py --check` (48 unique names, per-suite counts, every anchor exactly once) and by every `--run` (each fault must arm exactly its own `bend-fault-armed:` marker; the clean-mirror baseline must arm nothing) (§12) |
| 184 | `zenon-vm` | `crates/zenon-vm/src/plasma.rs` | `inline_cfg_test` | 3 | 122 | `PORTED_V2` | Phase 4: ported 3/3 onto typestate `AccountExecCtx`/`SporkQuery`, `ExecResult`, and stack `U256`/`I512` (zero `deal_with_err`, zero weakened assertions) |
| 185 | `zenon-vm` | `crates/zenon-vm/src/supervisor.rs` | `inline_cfg_test` | 11 | 1245 | `PORTED_V2` | Phase 4/5: ported 7/7 onto concrete `Chain` + `FlatOverlay` + `CalldataCheck` + `ExecError` + added `all_7_supervisor_catch_unwind_boundaries_return_vm_run_panic_never_revert` (C2) + Phase 5 added 3 pre-verified entry-point tests (`preverified_normalized_calldata_discards_stale_flags_and_rejects_hash_invalid`, `preverified_contract_receive_rules_enforced_at_renewal_height_boundary`, `preverified_apply_momentum_rejects_invalid_momentum_transaction`) |
| 186 | `zenon-vm` | `crates/zenon-vm/src/vm.rs` | `inline_cfg_test` | 10 | 1469 | `PORTED_V2` | Phase 4: ported 7/7 (`generate_embedded_receive_pillar_epoch_terms_failures_roll_back` audited honestly as `PARTLY OBSOLETE / REPLACED` in **Section 7**) + added 3 tests (`generate_embedded_receive_propagates_fatal_store_and_vm_run_panic_without_status2`, `generate_embedded_receive_bridge_unsupported_network_class_reverts_status2`, `generate_embedded_receive_post_write_revert_resets_overlay`) go-zenon-v1: +1 test (§14.2) |
| 187 | `zenon-vm` | `crates/zenon-vm/src/verifier/account_block.rs` | `inline_cfg_test` | 11 | 1175 | `PORTED_V2` | Phase 4: ported 10/10 (incl. 2 `#[cfg(feature = "bend-faults")]` hooks) onto concrete `Chain`/`VersionedStore` + `PreverifiedFlags` + added `preverified_flags_preserve_exact_account_block_error_precedence`. Phase 8 Wave B1: the 2 feature-only tests `bend_fault_no_received_check_bypasses_duplicate_receive` / `bend_fault_no_recipient_rule_bypasses_receiver_mismatch` are `PORTED -> duplicate_receive_is_rejected_as_already_received` / `receive_by_another_account_is_rejected_as_receiver_mismatch` for their production (unarmed) assertions, now in the default build and mutation-bound (`p8.json`); their armed halves are `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)`, replaced by overlay faults `no-received-check` / `no-recipient-rule` (§12) go-zenon-v1: +1 test (§14.2) |
| 188 | `zenon-vm` | `crates/zenon-vm/src/verifier/embedded_refund.rs` | `inline_cfg_test` | 2 | 307 | `PORTED_V2` | Phase 4: ported 2/2 onto `KvRead`/`MemKv`/`CacheStore` (zero weakened assertions) |
| 189 | `zenon-vm` | `crates/zenon-vm/src/verifier/errors.rs` | `inline_cfg_test` | 2 | 126 | `PORTED_V2` | Phase 4: ported 2/2 onto `define_error!` (all 73 verdicts + `descendant_verify_error` cause preservation; zero `thiserror`) |
| 190 | `zenon-vm` | `crates/zenon-vm/src/verifier/momentum.rs` | `inline_cfg_test` | 5 | 890 | `PORTED_V2` | Phase 4: ported 5/5 onto concrete `SealVerifier::verify_static_seal`, zero-alloc `proto_encoded_len()`, and `PreverifiedMomentum` (zero weakened assertions) go-zenon-v1: `momentum_timestamp_and_static_checks` follows the unsigned whole-second rule (§14.1) |
| 191 | `zenon-vm` | `crates/zenon-vm/src/vm_context/balance.rs` | `inline_cfg_test` | 2 | 44 | `PORTED_V2` | Phase 4: ported 2/2 onto checked `U256` & `ExecError::VmRunPanic` (1 C2 rename `sub_balance_panics_on_underflow` -> `sub_balance_underflow_returns_vm_run_panic`, audited in **Section 7**) |
| 192 | `zenon-vm` | `crates/zenon-vm/src/vm_context/lifecycle.rs` | `inline_cfg_test` | 3 | 64 | `PORTED_V2` | Phase 4: ported 3/3 onto typestate `UserVmCtx`/`EmbeddedVmCtx`/`GenesisVmCtx` + `FlatOverlay` `save`/`reset`/`done` |
| 193 | `zenon-vm` | `crates/zenon-vm/src/vm_context/spork.rs` | `inline_cfg_test` | 1 | 85 | `PORTED_V2` | Phase 4: ported 1/1 onto `SporkQuery` & fallible `ExecResult<bool>` |
| 194 | `zenon-vm` | `crates/zenon-vm/src/embedded/mod.rs` | `inline_cfg_test` | 6 | 608 | `PORTED_V2` | Phase 4: ported 6/6 onto `CalldataCheck` (zero-clone), `SporkFlags`, and `ExecResult` (0 weakened assertions) |
| 195 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/common.rs` | `inline_cfg_test` | 4 | 462 | `PORTED_V2` | Phase 4: ported 4/4 onto `EmbeddedVmCtx`, stack `I512`, and 3-way `ExecResult` (zero `deal_with_err`) |
| 196 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/htlc.rs` | `inline_cfg_test` | 4 | 278 | `PORTED_V2` | Phase 4: ported 4/4 onto `EmbeddedVmCtx`, `CalldataCheck`, `ExecResult`, and `zenon-common` crypto/hex (zero `deal_with_err`/`BigInt`) |
| 197 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/mod.rs` | `inline_cfg_test` | 4 | 895 | `PORTED_V2` | Phase 4: ported 4/4 (incl. `#[cfg(feature = "bend-faults")]` 11-hook matrix `bend_fault_hooks_when_env_armed`) onto `EmbeddedVmCtx` & `FlatOverlay`. Phase 8 Wave B1: `bend_fault_hooks_when_env_armed` `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` — each of its 11 armed cases is now an overlay fault checked end-to-end against the Bend models (`htlc-*` ×4, `ptlc-unlock-keeps-entry`, `stake-cancel-*` ×2, `fusion-cancel-keeps-entry`, `plasma-cancel-keeps-fused`, `rewards-revoked-earns`, `rewards-undelegate-keeps-del`) (§12) |
| 198 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/pillars.rs` | `inline_cfg_test` | 14 | 1181 | `PORTED_V2` | Phase 4: ported 14/14 onto `EmbeddedVmCtx`, `U768`/`I512`, `ExecResult` (incl. `epoch_reward_terms_write_failures_are_returned` verifying all 5 `KvError::Io -> FatalStore` keys) |
| 199 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/plasma.rs` | `inline_cfg_test` | 2 | 246 | `PORTED_V2` | Phase 4: ported 2/2 onto `EmbeddedVmCtx`, `I512`/`U256`, and `ExecResult` |
| 200 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/ptlc.rs` | `inline_cfg_test` | 24 | 2299 | `PORTED_V2` | Phase 4: ported 24/24 onto `EmbeddedVmCtx`, `zenon-common` secp256k1/BIP-340, and `ExecResult` (zero `deal_with_err`/`BigInt`) |
| 201 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/sentinel.rs` | `inline_cfg_test` | 5 | 249 | `PORTED_V2` | Phase 4: ported 5/5 onto `EmbeddedVmCtx`, `I512`/`U256`, and `ExecResult` |
| 202 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_b/stake.rs` | `inline_cfg_test` | 6 | 284 | `PORTED_V2` | Phase 4: ported 5/5 onto `EmbeddedVmCtx` & `U512`/`U768` + added `stake_u512_weighted_amount_and_u768_reward_precision` |
| 203 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/accelerator.rs` | `inline_cfg_test` | 12 | 583 | `PORTED_V2` | Phase 4: ported 12/12 onto `EmbeddedVmCtx`, `I512`/`U256`, `CalldataCheck`, and `ExecResult` |
| 204 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/bridge.rs` | `inline_cfg_test` | 8 | 894 | `PORTED_V2` | Phase 4/5: ported 7/7 onto `EmbeddedVmCtx`, `zenon-common` crypto/base64/hex, `I512`/`U256`, and `ExecResult` + Phase 5 `get_change_pub_key_message_invalid_base64_returns_revert_msg` |
| 205 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/guardian_majority_tests.rs` | `src_test_mod` | 6 | 683 | `PORTED_V2` | Phase 4: ported 6/6 guardian majority & security-challenge tests onto `EmbeddedVmCtx` & `ExecResult` |
| 206 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/liquidity.rs` | `inline_cfg_test` | 5 | 249 | `PORTED_V2` | Phase 4/5: ported 4/4 (incl. `liquidity_budget_guard_test.go` parity) onto `U768` `mul_div_u768_full` & `ExecResult` + Phase 5 `test_set_token_tuple_rejects_invalid_zts_as_revert_msg` |
| 207 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/mod.rs` | `inline_cfg_test` | 1 | 70 | `PORTED_V2` | Phase 4: ported 1/1 onto `EmbeddedVmCtx` & `ExecResult` |
| 208 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/spork.rs` | `inline_cfg_test` | 2 | 211 | `PORTED_V2` | Phase 4: ported 2/2 onto `EmbeddedVmCtx` & `ExecResult` |
| 209 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/swap.rs` | `inline_cfg_test` | 3 | 184 | `PORTED_V2` | Phase 4: ported 3/3 onto `EmbeddedVmCtx`, `I512`/`U256`, and `ExecResult` |
| 210 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/test_support.rs` | `src_test_mod` | 0 | 295 | `PORTED_V2` | Phase 4: ported shared Group-A embedded test harness onto `FlatOverlay`/`EmbeddedVmCtx` (zero `Arc<dyn Db>`) |
| 211 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/group_a/token.rs` | `inline_cfg_test` | 3 | 212 | `PORTED_V2` | Phase 4: ported 3/3 onto `EmbeddedVmCtx`, `zenon_common::ascii` validators, `I512`/`U256`, and `ExecResult` |
| 212 | `zenon-vm` | `crates/zenon-vm/tests/oracle_parity.rs` | `integration_test` | 19 | 4286 | `PORTED_V2` | Phase 4: ported 17/17 `testdata/vectors/vm.json` & `verifier.json` golden-vector suites onto v2 `Supervisor`/`Vm`/`Verifier`/`EmbeddedVmCtx`/`VersionedStore` (0 assertions weakened). Vectors now from go-zenon-v1 `5bc3368`: pillar rewards use the momentums of the scenario's epoch, a pillar's own `Update` carries no changes hash, and the reward scenarios have a grace period of `1` s because go-zenon-v1 reads `0` as one hour. `8` tests added in the module `oracle_parity/hardening.rs` for the rules DynamicPlasmaSpork switches on (`vm_hardening.json`) |
| 213 | `zenon-wallet` | `crates/zenon-wallet/src/lib.rs` | `inline_cfg_test` | 0 | 2 | `PORTED_V2` | Phase 0b: kept `#[cfg(test)] mod tests;` unchanged |
| 214 | `zenon-wallet` | `crates/zenon-wallet/src/tests.rs` | `src_test_mod` | 44 | 1884 | `PORTED_V2` | Phase 0b: ported 37/37 (`ScratchDir`/`zenon-common` hex; zero `argon2`/`bip39`/`ed25519-dalek`/`rand`/`regex`; replaced `argon2`-crate cross-check in `test_short_salt_argon2id_fallback_and_missing_salt_keyfile` with Go-oracle KAT from `testdata/vectors/wallet.json` after removing `argon2`) + added 7 tests (BIP-39 SHA-256 & zeroize + 6 `zenon-testkit` shrinking props for BIP-39, PBKDF2, AES-GCM, SLIP-0010, Argon2id determinism/password-sensitivity/salt-sensitivity/pairwise-distinctness across `0..=7B` & `16B` salts, PR #258 atomic KeyFile) |
| 215 | `zenon-wallet` | `crates/zenon-wallet/tests/oracle_parity.rs` | `integration_test` | 5 | 480 | `PORTED_V2` | Phase 0b: ported 6/6 golden-vector suites onto sole RFC 9106 Argon2id & hand-rolled BIP-39 (0 assertions weakened). Vectors now from go-zenon-v1 `5bc3368`; the keyfile round trips with a short salt are gone, because go-zenon-v1 refuses such keyfiles. Now 5 tests: `oracle_custom_and_invalid_paths_and_empty_seed_parity` -> `oracle_custom_and_invalid_paths_parity`, which only asserts that the invalid paths are refused. Moved to `crates/zenon-wallet/tests/oracle_errors.rs`, with go-zenon-v1's answers: `oracle_keyfile_negative_and_edge_cases_parity` -> `keyfiles_are_refused_with_the_errors_of_go_zenon_v1`, the texts for invalid paths -> `invalid_paths_have_the_errors_of_go_zenon_v1`, the empty seed -> `an_empty_seed_derives_a_key`, and the public key of 31 bytes -> `a_public_key_of_another_length_makes_a_signature_invalid` |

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
| N24 | Phase 0b | `zenon-nom` | `crates/zenon-nom/tests/prop_tests.rs` | `integration_test` | 9 | 1023 | `zenon-testkit` shrinking props covering all 8 `zenon-nom` `BUG_CATALOG.md` `INCLUDE` rows (10k iterative depth, tag 16, RLP/Proto len parity, v1/v2 momentum hash, negative/oversized `WireInt`, 77-char amount, pubkey/sig guards). go-zenon-v1 re-base: an amount above 256 bits or below zero is refused by the protobuf and RLP encoders as well as by the decoders (go-zenon-v1 cannot hold one). JSON with a null descendant is written but refused where it is read, also into `AccountBlockMarshal`. The assertions on `verify_signature()` are gone with that function, which nothing but `is_valid_signature()` and tests called: `go-zenon-v1` has no error for a signature, a key of another length makes it invalid (`crypto.VerifyEd25519`). `is_valid_signature()` is still compared for the same keys |
| N25 | Phase 1a/1b | `zenon-store` | `crates/zenon-store/src/error.rs` | `inline_cfg_test` | 1 | 41 | `StoreError` fatal-vs-nonfatal classification (`is_fatal_io_or_corrupt`, incl. non-fatal `StaleSnapshot`) & `From<StoreError> for KvError` mapping |
| N26 | Phase 1a/1b | `zenon-store` | `crates/zenon-store/src/patch.rs` | `inline_cfg_test` | 4 | 153 | Byte-exact `goleveldb.Batch.Dump()` codec, `Patch::from_dump`, zero-alloc `stream_patch_hash`, production `remove_keys` & `prefix_patch_values` order/delete preservation & shrinking roundtrip prop |
| N27 | Phase 1a | `zenon-store` | `crates/zenon-store/src/snap_file.rs` | `inline_cfg_test` | 2 | 60 | `AtomicSnapFile` `ZSNP` SHA3-256 envelope, atomic `0600` temp+rename, tamper/truncation prop |
| N28 | Phase 1a/1b/1c | `zenon-store` | `crates/zenon-store/src/height_log.rs` | `inline_cfg_test` | 12 | 738 | `HeightLog` RFC 3720 CRC-32C, rolling segments, bit-flip `Corrupt`, `pop_above`, `reconcile_to`, `pub(crate) HeightLog::close()` view revocation & `close_revokes_reads_and_all_write_paths` (reads, writes & poisoned-mutex safety, N21–N23), B4+N11 open-never-trims-segments & truncated-idx preservation, SeqLock `reorg_epoch` cross-fork & B5+N12 deadline-bounded concurrent reader stress, model prop |
| N29 | Phase 1a | `zenon-store` | `crates/zenon-store/src/engine/mod.rs` | `inline_cfg_test` | 0 | 2 | `#[cfg(test)] mod tests;` wiring |
| N30 | Phase 1a | `zenon-store` | `crates/zenon-store/src/engine/tests.rs` | `src_test_mod` | 4 | 278 | `RedbEngine` (`state.db`) vs `MemEngine` parity, `commit_tx_id` monotonicity, `DirLock`, `0xFF` prefix bounds, 70 KB keys & shrinking model prop |
| N31 | Phase 1a | `zenon-store` | `crates/zenon-store/src/hot_cache.rs` | `inline_cfg_test` | 5 | 295 | 256-shard C1 `HotStateCache` all-5-rules coherence, multi-threaded zero-torn-read stress & `zenon-testkit` model prop |
| N32 | Phase 1a/1b | `zenon-store` | `crates/zenon-store/src/overlay.rs` | `inline_cfg_test` | 6 | 351 | `FlatOverlay` `save`/`reset`/`done` untouched-vs-tombstone, inverted-range safety, `AccountKeyBuf`, `[0x01]` cache tag, `ChangesHash` & forward/reverse merge prop, `KvRead`/`KvWrite` polymorphic CRUD & bidirectional `iter_prefix` |
| N33 | Phase 1a/1b | `zenon-store` | `crates/zenon-store/src/historical.rs` | `inline_cfg_test` | 1 | 46 | Lock-free `HistoricalView` & 16-shard generation-guarded `RollbackCache` (`L1`/`L2`) reconstruction (`40` `mod tests` LOC + `6` `#[cfg(test)] l2_actual_bytes_sum` helper LOC) |
| N34 | Phase 1a/1b/1c/2a/3/5 | `zenon-store` | `crates/zenon-store/src/batch_committer.rs` | `inline_cfg_test` | 33 | 3713 | B3+C1 Stage-5 `VersionedStore` double-buffered FIFO flusher + `WriteOnceStore` 8-prefix routing/reopen/`pop_to`/reinsert/`open_mem`/bidirectional-range integration (`write_once_preserves_prepared_run_on_commit_error_and_reopen_cleans_orphans`, B1 `b1_versioned_store_600_single_flushes_enforces_max_runs_cap`, B2 `b2_commit_then_error_stage5_preserves_write_once_run_on_reopen` & `b2_commit_then_error_pop_to_preserves_write_once_run_on_reopen`, N31 `n31_pop_to_commit_error_latches_fatal_preventing_corrupt_frontier`, N15 `prefixed_kv_over_flat_overlay_and_frontier_view`, Phase 3/5 `consensus_table_put_delete_and_batch_maintain_c1_lockstep` — **Phase 5 assertion update:** asserts staged consensus puts/deletes/batches are immediately readable via `get_consensus`/`staged_view()` without bumping `commit_tx_id` or triggering per-call `fdatasync`, and commit durably + bump `commit_tx_id` + C1 lockstep on `drain()`, documented in **Section 8**; Phase 5 `pinned_staged_view_immutable_across_staging_freeze_commit_and_reopen`, `hot_cache_serves_committed_momentums_and_invalidates_on_pop_to`, `pinned_staged_historical_backward_unwind_matches_forward_fold`), B1+N6 fatal latch, B2 100-height fail-closed `pop_to` & `stop()`/`Drop` stale-view revocation across reopen+reorg, B3 `reorg_epoch` cross-fork isolation, Step-A-before-Step-B & `stage_momentum_checked`, `FinalityWatermark`, fault-injected staging read / pre-commit metadata / `pop_to` commit / corrupt-rollback L2-accounting (fresh + incremental extension, N20) regressions, Stage-4/5 stress & model prop, corrupt-frontier/metadata/idempotent-stop tests, `KvRead` on `FrontierView`/`HistoricalView`, calibrated defaults & `StoreConfig::for_system_ram` |
| N35 | Phase 1a/1b | `zenon-store` | `crates/zenon-store/tests/patch_db_oracle.rs` | `integration_test` | 3 | 638 | Full `testdata/vectors/patch_db.json` differential parity (`Patch`, `remove_keys`, `prefix_patch_values`, `FlatOverlay`, `MemEngine`, `RedbEngine`, `VersionedStore`) + ported Go `versioned_db_test.go:182-232` `t1`/`t2`/`t3` golden `Patch::hash()` test. Vectors now from go-zenon-v1 `5bc3368`, whose `Patch` sorts its keys: compared with `FlatOverlay::into_sorted_patch` |
| N36 | Phase 1a/1c | `zenon-store` | `crates/zenon-store/tests/sigkill_chaos.rs` | `integration_test` | 4 | 703 | Real OS `SIGKILL` (`kill -9`) 6-round mid-flush crash-recovery chaos across all 8 `WriteOnceStore` prefixes + reverse range & `HistoricalView` parity + canonical `<dir>/state.db`, `<dir>/history/` & `<dir>/write_once/` layout + Step-A->Step-B `HeightLog` tail reconciliation, orphan `run_*.dat`/`run_*.tmp` cleanup on reopen & post-crash `pop_to` (Phase 6: relaxed load-sensitive `last_durable_h >= 6` -> `>= 3` with `pop_delta = (last_durable_h / 3).clamp(1, 20)` per P5 Note #2) |
| N37 | Phase 1a | `zenon-store` | `crates/zenon-store/tests/bend_storage_overlay.rs` | `integration_test` | 4 | 1196 | Layer-local live Bend 2.0.40 `storage_overlay/trace.bend` differential parity (`FlatOverlay`, `VersionedStore`, 256-shard `HotStateCache`, `RedbEngine` `ChainCache` `[0x01]` shadow & prune) |
| N38 | Phase 1b/2a | `zenon-common` | `crates/zenon-common/src/storage.rs` | `inline_cfg_test` | 5 | 282 | Zero-`fjall` `KvRead`/`KvWrite`/`KvError`/`MemKv`/`prefix_end` traits, blanket impls, N15 `PrefixedKv<K>` (`SubKv` replacement) isolation & bidirectional `iter_prefix` (`prefixed_kv_isolation_and_bidirectional_iter`) & `zenon-testkit` shrinking model-equivalence prop |
| N39 | Phase 1c/2a | `zenon-store` | `crates/zenon-store/src/write_once.rs` | `inline_cfg_test` | 14 | 1041 | Real crash-safe, reorg-safe `WriteOnceStore` (8-prefix classification + sound O(1) range-overlap prop, `ZNWORUN1`/`ZNWOFTR1` 4 KiB CRC-32C sorted runs, 14-bit/key `k=10` Bloom filters with single-pass zero-rescan merge construction N30, universal size-tiered compaction with hard `WRITE_ONCE_MAX_RUNS=12` cap [since 40.7: 12 usual, 32 at most], `b1_live_tip_stress_enforces_max_runs_cap_and_log_write_amp` [10k in-mem + 600 on-disk single-key flushes] & N32 `n32_prepare_commit_binds_max_runs_cap_end_to_end`, tombstone preservation over older runs, B2 `b2_discard_and_drop_never_unlink_prepared_run_and_open_cleans_orphans` with monotonic `next_run_id`, pinned snapshots across compaction, streaming `bulk_preload_sorted_run`, bit-rot detection across header/index/bloom/footer/data-block, bidirectional K-way merge model prop & N27 multi-block `prop_write_once_multiblock_bidirectional_range_matches_model`) |
| N40 | Phase 1c | `zenon-store` | `crates/zenon-store/src/engine/redb_engine.rs` | `inline_cfg_test` | 1 | 56 | N24 `storage_database_closed_maps_to_store_closed`: verifies `redb::StorageError::DatabaseClosed` & live `RedbSnapshot` queried after `RedbEngine` drop map to non-fatal `StoreError::Closed` (`get` + `range`) |
| N41 | Phase 2a | `zenon-pow` | `crates/zenon-pow/tests/bend_plasma_dp.rs` | `integration_test` | 5 | 203 | Layer-local differential parity against `test/bend/plasma/LAWS.bend` (`Pow.*` threshold/target monotonicity & PR #346 unsigned/legacy wraparound, `Dp.*` Euclidean `next_resource_price` floor step-down & price validity) |
| N42 | Phase 2b | `zenon-chain` | `crates/zenon-chain/src/indexes/mod.rs` | `inline_cfg_test` | 0 | 43 | `#[cfg(test)]` shared helpers for O(1) index test suites |
| N43 | Phase 2b | `zenon-chain` | `crates/zenon-chain/src/indexes/spork_index.rs` | `inline_cfg_test` | 5 | 193 | O(1) `SporkIndex` (`AtomicU64` frontier mask, height-1 guard, delayed `cache_active_height`, raw vs legacy implication ladder, `512`-height undo ring, `watch_libp2p_activation`) |
| N44 | Phase 2b/3 | `zenon-chain` | `crates/zenon-chain/src/indexes/time_index.rs` | `inline_cfg_test` | 5 | 213 | O(log N) paged `TimestampIndex` (`HeightLog` bootstrap, exact sub-second `height_before_time` parity, `pop_to` truncation, Phase 3 single-lock `HashHeight` ABA guard `height_before_time_if_frontier_rejects_sibling_hash_and_tracks_truncate_id` & shrinking model prop) |
| N45 | Phase 2b/3/5 | `zenon-chain` | `crates/zenon-chain/src/indexes/delegation_index.rs` | `inline_cfg_test` | 5 | 593 | O(1) `DelegationIndex` (`512`-height undo ring, same-momentum re-delegation, Phase 3 single-lock `HashHeight` ABA guard `compute_pillar_delegations_if_frontier_rejects_sibling_hash_and_restores_id_on_unwind`, Phase 5 undo-ring ancestor lookup `compute_pillar_delegations_at_id_matches_store_and_rejects_sibling_aba`, `VersionedStore` integration & shrinking full-scan equivalence prop) |
| N46 | Phase 2b | `zenon-chain` | `crates/zenon-chain/src/momentum_events.rs` | `inline_cfg_test` | 1 | 86 | `MomentumEventHub` CoW `Arc<[_]>` Unlock-Before-Callback reentrancy & listener ordering test |
| N47 | Phase 2b | `zenon-chain` | `crates/zenon-chain/tests/bend_pool_recency.rs` | `integration_test` | 3 | 2207 | Layer-local live Bend 2.0.40 `pool_recency/trace.bend` differential parity (`QPool` incl. Scenario #8 duplicate pending-descendant no-op in forced & non-forced modes, `QAck`, `QIbd` against real `AccountPool` & `AcknowledgementRequirement`, native + docker, panics-never-skips) |
| N48 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/src/error.rs` | `inline_cfg_test` | 1 | 54 | `ConsensusError` Display/source transparent forwarding (`Chain`, `Store`, `Kv`, `ProtobufDecode`, `WeightOverflow`) |
| N49 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/src/storage/proto.rs` | `inline_cfg_test` | 3 | 105 | Zero-`prost` `protowire` `fixed32` tags, minimal BE weights (`0 -> []`), unknown-tag skipping; as in go-zenon-v1 other wire types and lengths are refused, so the round-trip property only draws valid lengths |
| N50 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/src/api_impl.rs` | `inline_cfg_test` | 1 | 280 | O(1) 0-loop `get_pillar_delegations_by_epoch` (`epoch_proof_cache` 0-read hit after clearing `delegation_details_cache`, non-canonical proof exclusion, and branch-safe proof-hash pinning) |
| N51 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/src/chain_ticker.rs` | `inline_cfg_test` | 3 | 373 | Strict B11 `#6` `EndHash` continuity, `DEAL_WITH_ERR_LEDGER` Rows `#30–#31` `MAX_TICK`/closed-store fallible `Result` parity, and `IndexedFrontierMomentumStore` single-lock `HashHeight` ABA sibling-reorg rejection |
| N52 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/src/points.rs` | `inline_cfg_test` | 3 | 375 | `PointsImpl::delete_momentum` watermark rewind, DB invalidation, absent-key write skip (`RS-26`), and strict B11 `#6` `EndHash` enforcement on both period & compound/epoch points |
| N53 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/src/seal_verifier.rs` | `inline_cfg_test` | 1 | 215 | Concrete `LegacyDposV1` `SealVerifier` valid/invalid producer & PR #350 bad Ed25519 key/sig length classification |
| N54 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/tests/bend_elections_index.rs` | `integration_test` | 4 | 1953 | Layer-local live Bend 2.0.40 `elections_index/trace.bend` differential parity driving real `DelegationIndex` (`apply_patch_id`/`unwind_to_id`/`compute_pillar_delegations_if_frontier`), `DefaultElectionAlgorithm` (small-group sorted `group_a`; per-round re-seed parity bound by `oracle_election_algorithm_schedules`), `PointsImpl::{get_point_at, delete_momentum}` (period & compound `EndHash` + `RS-26` invalidation; epoch-range invalidation & rollback clear bound by `points.rs`/`consensus.rs` unit tests), `ElectionManager::epoch_delegations_at` (canonical proof-hash-gated 0-loop `epoch_proof_cache`), and `VersionedStore::FinalityWatermark` (native + docker, panics-never-skips) |
| N55 | Phase 3 | `zenon-consensus` | `crates/zenon-consensus/src/election.rs` | `inline_cfg_test` | 2 | 283 | Single-lock `HashHeight` ABA sibling-reorg guard (`election_delegations_for_proof_rejects_sibling_reorg_aba`), delegations of a stored election (`delegations_are_kept_for_an_election_that_was_stored_before`) |
| N56 | Phase 4 | `zenon-vm` | `crates/zenon-vm/src/error.rs` | `inline_cfg_test` | 2 | 139 | C2 3-way `ExecError` (`Revert` / `RevertMsg` / `VmRunPanic` / `FatalStore`) classification contract & `AutoReceiveMismatchError` / `AutoReceiveFailedGenerationMismatchError` parity |
| N57 | Phase 4 | `zenon-vm` | `crates/zenon-vm/tests/bend_ledger.rs` | `integration_test` | 4 | 1384 | Layer-local Rust runner driving real v2 `Supervisor`, `Chain`, `ConsensusImpl`, `UserVmCtx`, `GenesisVmCtx`, and `Chain::rollback_to` (1 test invoking live Bend 2.0.40 `test/bend/ledger/trace.bend` across scripted & random ledger scenarios, native + docker, panics-never-skips; 3 tests verifying replacement single-spend, `Chain::rollback_to` conservation, and 3-way `ExecError` separation) |
| N58 | Phase 5 | `zenon-vm` | `crates/zenon-vm/tests/bend_escrow.rs` | `integration_test` | 4 | 1994 | Layer-local live Bend 2.0.40 `test/bend/escrow/trace.bend` differential parity (33 laws) driving real `Chain` + `ConsensusImpl` + `Supervisor` + HTLC/PTLC/Stake/Plasma/Sentinel across 71 scripted & random scenarios (native + docker, panics-never-skips) |
| N59 | Phase 5 | `zenon-vm` | `crates/zenon-vm/tests/bend_rewards.rs` | `integration_test` | 4 | 1420 | Layer-local live Bend 2.0.40 `test/bend/rewards/trace.bend` differential parity (53 laws) driving real `Chain` + `ConsensusImpl` + `Supervisor` + Pillar/Sentinel/Stake/`CollectReward` across 3-pillar consensus epochs (`EpochRewardTermsSpork`, strict `>90%` uptime, DP cap; native + docker) |
| N60 | Phase 5 | `zenon-vm` | `crates/zenon-vm/tests/bend_bridge_swap.rs` | `integration_test` | 5 | 2591 | Layer-local live Bend 2.0.40 `test/bend/bridge_swap/trace.bend` differential parity (Suite #9, 22 laws, 15 mutants) driving real `zenon-vm` `Bridge` & `Swap` methods over `EmbeddedVmCtx` + `FlatOverlay` across all 5 Go-truth domains D1–D5 (native + docker) |
| N61 | Phase 6 | `zenon-p2p` | `crates/zenon-p2p/src/modern/chacha20poly1305.rs` | `inline_cfg_test` | 6 | 304 | RFC 8439 ChaCha20-Poly1305 AEAD (`§§2.3.2/2.4.2/2.5.2/2.8.2/A.5`) + full vendored 325-case C2SP/Google Wycheproof suite (`testdata/vectors/wycheproof_chacha20_poly1305.json`) |
| N62 | Phase 6 | `zenon-p2p` | `crates/zenon-p2p/src/modern/multistream.rs` | `inline_cfg_test` | 2 | 35 | Multistream-select 1.0 (`/multistream/1.0.0`, `na` fallback, rejection) |
| N63 | Phase 6 | `zenon-p2p` | `crates/zenon-p2p/src/modern/noise.rs` | `inline_cfg_test` | 4 | 138 | `Noise_XX_25519_ChaChaPoly_SHA256` Secp256k1 & Ed25519 handshake, `150 KiB` transport, RFC 7748 all-zero X25519 DH rejection, tampered identity signature + canonical PeerId test, and expected-PeerId dial mismatch test |
| N64 | Phase 6 | `zenon-p2p` | `crates/zenon-p2p/src/modern/yamux.rs` | `inline_cfg_test` | 3 | 346 | Yamux v0 bidirectional `> 256 KiB` (`1 MiB`) `WindowUpdate` flow-control (10s timeout), receive-window enforcement / `256` inbound stream cap / bounded ping-flood test, and raw-remote saturated-queue test verifying cancel-safe `open_stream()` (0 leaked slots), SYN, Data, Drop-FIN, and shutdown-FIN delivery |
| N65 | Phase 6 | `zenon-p2p` | `crates/zenon-p2p/src/modern/protocols.rs` | `inline_cfg_test` | 3 | 98 | `/ipfs/id`, `/znn/kad/1.0.0` `FIND_NODE` protobuf roundtrip, TCP IPv4/IPv6 multiaddr codec, and `/znn/eth/1` 10 MiB cap + progressive-EOF test |
| N66 | Phase 6 | `zenon-p2p` | `crates/zenon-p2p/src/modern/mod.rs` | `inline_cfg_test` | 1 | 79 | `ModernServer` full loopback Secp256k1 & Ed25519 integration |
| N67 | Phase 6 | `zenon-p2p` | `crates/zenon-p2p/tests/p2p_a_interop.rs` | `integration_test` | 4 | 440 | Live 2-way in-process `P2P-A <-> rust-libp2p` interop (Secp256k1 & Ed25519 Noise XX, Identify, Ping, Kademlia `FIND_NODE`, and `512 KiB > 256 KiB` Yamux `/znn/eth/1` RLP roundtrip). **Phase 8 Wave A:** the 4 `rust-libp2p` tests are `OBSOLETE (rust-libp2p evicted per §7.2)` after the live 3-way sign-off; the file now holds 5 P2P-A tests (§11.1) |
| N68 | Phase 6 | `zenon-protocol` | `crates/zenon-protocol/src/pipeline/mod.rs` | `inline_cfg_test` | 0 | 2 | `#[cfg(test)] mod tests;` wiring for v2 5-stage sync pipeline |
| N69 | Phase 6 | `zenon-protocol` | `crates/zenon-protocol/src/pipeline/tests.rs` | `src_test_mod` | 7 | 673 | Stages 1–5 & Stage-4b tests: windowed fetcher + 4096 body ring, non-blocking `DeferSync`, Stage-2 `VerifyingKeyCache` (positive/negative/PR #350), Stage-3 C1 MVCC prefetch, Stage-4b `< j` ordering / rewind / C3 alt-sig non-poisoning, `VmRunPanic` non-quarantine, and `8x` miss `RequestBudget` |
| N70 | Phase 6 | `zenon-protocol` | `crates/zenon-protocol/tests/bend_sync_reorg.rs` | `integration_test` | 5 | 2043 | Layer-local live Bend 2.0.40 `test/bend/sync_reorg/trace.bend` differential parity (Suite #10, 19 laws, 14 mutants) driving real `PreverifyPool`, independent serial `Chain` vs `Stage4bBatchTracker`, `RejectedCandidates`, `PeerQuarantine`, `ChainBridgeImpl`, `DeferSyncSchedule`, and signed-debt `TokenBucket` (native + docker) |
| N71 | Phase 7 | `zenon-chain` | `crates/zenon-chain/src/test_hooks.rs` | `inline_cfg_test` | 1 | 34 | Dev-only `test-hooks` `ChainTestHooks` (`counters_reset_but_armed_faults_survive`; compiled only with `--features test-hooks`, enabled solely by `zenon-node` `[dev-dependencies]`) |
| N72 | Phase 7 | `zenon-pillar` | `crates/zenon-pillar/tests/bend_selector_rpc.rs` | `integration_test` | 5 | 1331 | Layer-local live Bend 2.0.40 `test/bend/selector_rpc/trace.bend` differential parity (Suite #11, `QContent`/`QSort`/`QFilter`/`QCmp`) driving real `MomentumContentSelector` (`content`/`content_owned`/`content_arcs`) and `zenon_chain::account_pool::higher_priced_block` across all 5 budgets at exact boundaries, atomic contract batches, `skippedAddresses` contiguity, tie-break polarity and 48 seeded rounds (native + docker, panics-never-skips) |
| N73 | Phase 7 | `zenon-node` | `crates/zenon-node/src/os_info.rs` | `inline_cfg_test` | 4 | 75 | Zero-`unsafe` platform `osInfo` replacing `sysinfo`: reference-output parsers, live host info (async, cached), absolute system-binary paths, `1 s`-TTL single-flight `memoryFree` cache (P7 Iter 1: `+2`, `2` mutation-bound) |
| N74 | Phase 7 | `zenon-node` | `crates/zenon-node/src/rpc/transport/conn.rs` | `inline_cfg_test` | 10 | 348 | Minimal HTTP/1.1 connection: keep-alive, `Content-Length` + chunked, `Expect: 100-continue`, HTTP/1.0 close & `HEAD`, Go-style malformed-request errors, oversized-body flagging; P7 Iter 1 (`+5`): Go `net/http` Transfer-Encoding rules (`501`), HTTP/1.0 TE ignored for `Content-Length`, strict hex chunk sizes / CRLF lines (`400`), resumable O(N) head scan at every split, 1 MiB head trickled in 16-byte reads |
| N75 | Phase 7 | `zenon-node` | `crates/zenon-node/src/rpc/transport/gzip.rs` | `inline_cfg_test` | 5 | 101 | RFC 1952 gzip (CRC-32 check value, independent reference stream decode, roundtrip) replacing `flate2`; P7 Iter 1 (`+2`, both mutation-bound): `> 128 KiB` roundtrips (random, beyond-window and at-window repeats, mixed JSON, constant) with CRC/ISIZE trailer checks, and window-bounded LZ77 tables for a 3 MiB input |
| N76 | Phase 7 | `zenon-node` | `crates/zenon-node/src/rpc/transport/http.rs` | `inline_cfg_test` | 4 | 83 | Case-insensitive multi-value header map, Go `Response.Status` text, request-URI forms; P7 Iter 1 (`+1`): `://` outside an RFC 3986 scheme prefix is not absolute-form |
| N77 | Phase 7 | `zenon-node` | `crates/zenon-node/src/rpc/transport/sha1.rs` | `inline_cfg_test` | 2 | 42 | FIPS 180 SHA-1 vectors & padding boundaries (WebSocket accept key) |
| N78 | Phase 7 | `zenon-node` | `crates/zenon-node/src/rpc/transport/url.rs` | `inline_cfg_test` | 1 | 29 | Endpoint URL parsing replacing `url` |
| N79 | Phase 7 | `zenon-node` | `crates/zenon-node/src/rpc/transport/ws.rs` | `inline_cfg_test` | 7 | 230 | RFC 6455 accept-key example, gorilla-compatible handshake validation, masked roundtrip + fragmentation, protocol violations -> close codes (replacing `tokio-tungstenite`); P7 Iter 1 (`+3`): RSV1..3 on data/control frames (`1002`), new data frame mid-fragment (`1002`), cumulative fragment budget (`1009`, exact-limit accepted) |
| N80 | Phase 7 | `zenon-node` | `crates/zenon-node/src/rpc/api/embedded/consensus_cache.rs` | `inline_cfg_test` | 1 | 50 | OBSOLETE with the module (go-zenon-v1 has no such cache) -> `pillar::tests::callers_at_one_frontier_share_one_ranking` (§20.1) |
| N81 | Phase 7 | `zenon-node` | `crates/zenon-node/tests/bend_selector_rpc.rs` | `integration_test` | 3 | 702 | Layer-local live Bend 2.0.40 `selector_rpc/trace.bend` `QRpc` differential parity against the real `Server` (HTTP body path + persistent `StreamCodec` path) with the real `1000`-item cap and `25_000_000`-byte budget: exact boundary, strict crossing, post-overflow `-32003` unexecuted calls, dropped notifications, `-32600` invalid elements, empty batch, 36 seeded batches (native + docker) |
| N82 | Phase 7 | `zenon-app` | `crates/zenon-app/src/error.rs` | `inline_cfg_test` | 1 | 32 | Zero-`anyhow` `AppError` display & `source()` chain |
| N83 | Phase 8 | `zenon-node` | `crates/zenon-node/tests/pillar_epoch_parity.rs` | `integration_test` | 2 | 155 | The scenarios of go-zenon `vm/embedded/tests/pillar_test.go` `TestConsensus_1`/`TestConsensus_2`: every `PillarEpochHistory` tuple plus the uncollected pillar rewards of all 8 genesis accounts, values of go-zenon-v1 (§34.4); binds per-tick epoch delegation averaging (`p8c_epoch_delegations_end_of_epoch_snapshot`) (§13) |
| N84 | go-zenon-v1 | `zenon-vm` | `crates/zenon-vm/src/embedded/implementation/hardening_vector_tests.rs` | `inline_cfg_test` | 14 | 547 | `DynamicPlasmaSpork` hardening of the embedded contracts against `tests/vectors/consensus_hardening.json`, produced by go-zenon-v1 `5bc3368` (generator: `tests/vectors/zz_hardening_vectors_test.go.txt`); every case runs before and after the spork (§14.2) |
| N85 | go-zenon-v1 | `zenon-pow` | `crates/zenon-pow/tests/go_v1_dynamic_plasma.rs` | `integration_test` | 2 | 98 | Resource price and base plasma attribution against `tests/vectors/dynamic_plasma.json` (1,986 price and 60 attribution cases), produced by the same generator (§14.2) |
| N86 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/attribution.rs` | `inline_cfg_test` | 3 | 376 | Port of v1 `downloader_attribution_internal_test.go` culprit tables: who a failed import is held against, and what a hash alone decides |
| N87 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/delivery_test.rs` | `src_test_mod` | 11 | 684 | v1 `DeliverBlocks` / `DeliverHashes`: matching, attribution and claims of block replies |
| N88 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/session_test.rs` | `src_test_mod` | 24 | 802 | v1 sync sessions: scheduling, hedging, stalls, limits, and the outcome of failed imports |
| N89 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/fork_test.rs` | `src_test_mod` | 3 | 99 | v1 `downloader_reorg_test.go`: forks of every admitted depth, one too deep, one too short |
| N90 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/readiness_test.rs` | `src_test_mod` | 9 | 340 | v1 `readiness_a3_test.go`: `ReadyToProduce`, `SyncInfo`, choice of the sync peer |
| N91 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/tests/sync_test.rs` | `src_test_mod` | 5 | 281 | The same through `ProtocolManager::handle`: sync below `MinPeers`, slow, lying and innocent peers |
| N92 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/cache_test.rs` | `src_test_mod` | 16 | 705 | v1 `downloader_cache_test.go`, `downloader_cache_bytes_test.go`: the 64 MiB bound, eviction, momentums not asked for until they fit, the size estimate |
| N93 | go-zenon-v1 port | `zenon-protocol` | `crates/zenon-protocol/src/downloader/tests/stage_test.rs` | `src_test_mod` | 11 | 509 | v1 `reorg_stage_test.go`, `downloader_reorg_stage_test.go`: the start of a fork held in memory and in a file, forks larger than the cache |

## 5. Phase 1b Retirement Audit: `crates/zenon-common/src/db/tests.rs` (63 Tests)

Complete 1-for-1 per-test audit of all **63** `#[test]` functions retired with `crates/zenon-common/src/db/tests.rs` (reference commit `786cdc7`, listed in exact source order). Summary: **`34` `PORTED_V2` + `29` `OBSOLETE` = `63`**. Every cited v2 test symbol below exists verbatim in `crates/zenon-store/` or `crates/zenon-common/`.

| # | v1 Line | Exact v1 Test Name (`786cdc7:crates/zenon-common/src/db/tests.rs`) | Status | Verified v2 Target / Explicit `OBSOLETE` Rationale & Architectural Replacement |
|---:|---:|---|---|---|
| 1 | L209 | `test_enable_delete_iterator_skips_tombstones` | `PORTED_V2` | `zenon-store`: `overlay::tests::overlay_save_reset_done_untouched_vs_tombstone_exactness`, `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash`, `overlay::tests::overlay_kv_read_write_trait_crud_and_bidirectional_prefix_iter` (`N32`); `zenon-common`: `storage::tests::prop_mem_kv_prefix_iter_forward_reverse_matches_filter` (`N38`) |
| 2 | L237 | `test_enable_delete_iterator_prev_skips_tombstones` | `PORTED_V2` | `zenon-store`: `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash`, `overlay::tests::overlay_kv_read_write_trait_crud_and_bidirectional_prefix_iter` (`N32`); `zenon-common`: `storage::tests::prop_mem_kv_prefix_iter_forward_reverse_matches_filter` (`N38`) |
| 3 | L263 | `test_enable_delete_iterator_last_skips_tombstones` | `PORTED_V2` | `zenon-store`: `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash`, `overlay::tests::overlay_kv_read_write_trait_crud_and_bidirectional_prefix_iter` (`N32`); `zenon-common`: `storage::tests::prop_mem_kv_prefix_iter_forward_reverse_matches_filter` (`N38`) |
| 4 | L281 | `test_enable_delete_iterator_all_tombstones` | `PORTED_V2` | `zenon-store`: `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash` (`N32`); `zenon-common`: `storage::tests::prop_mem_kv_prefix_iter_forward_reverse_matches_filter` (`N38`) |
| 5 | L303 | `test_enable_delete_present_empty_payload_vs_tombstone` | `PORTED_V2` | `zenon-store`: `overlay::tests::cache_present_tag_roundtrip_and_corrupt_rejection`, `overlay::tests::overlay_save_reset_done_untouched_vs_tombstone_exactness` (`N32`); `tests/bend_storage_overlay.rs::bend_storage_overlay_chain_cache_parity` (`N37`); `engine::tests::mem_engine_contract`, `engine::tests::redb_engine_contract_reopen_and_dir_lock` (`N30`) |
| 6 | L325 | `test_leveldb_manager_pop_tombstone_iterator` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model`, `batch_committer::tests::pop_to_finality_guard_c1_tx_monotonicity_and_rollback_cache_purge` (`N34`); `tests/patch_db_oracle.rs::oracle_patch_db_rollback_mem_and_redb_and_versioned_store` (`N35`) |
| 7 | L352 | `test_leveldb_manager_pop_tombstone_iterator_reopen` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`); `tests/patch_db_oracle.rs::oracle_patch_db_rollback_mem_and_redb_and_versioned_store` (`N35`); `tests/sigkill_chaos.rs::sigkill_chaos_crash_recovery_preserves_durable_frontier_and_rollback` (`N36`) |
| 8 | L395 | `test_stress_memdb` | `PORTED_V2` | `zenon-common`: `storage::tests::mem_kv_crud_has_blanket_impls_and_prefix_iter` (`N38`); `zenon-store`: `engine::tests::mem_engine_contract` (`N30`), `height_log::tests::concurrent_pop_reappend_vs_readers_zero_corrupt` (`N28`), `hot_cache::tests::c1_concurrent_readers_prefetchers_and_writer_zero_torn_reads` (`N31`), `batch_committer::tests::concurrent_stage4_stage5_readers_and_prefetchers_zero_torn_reads` (`N34`). Note: v1's shared-mutable multi-writer `MemDb::put(&self)` is replaced by single-writer `&mut self` `MemKv`/`FlatOverlay` + lock-free concurrent readers in `VersionedStore`; prefix-scoped `SubKv` (`SubDb` replacement) lands in Phase 2/4 |
| 9 | L437 | `test_changes` | `PORTED_V2` | `zenon-store`: `overlay::tests::overlay_save_reset_done_untouched_vs_tombstone_exactness`, `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash` (`N32`). **Scope note:** `FlatOverlay` tracks whole-overlay `Patch` diff (`changes()`/`into_patch()`), while prefix-scoped `SubKv` (`SubDb` replacement for `subset(...).changes()`) lands in Phase 2/4 when contract/account storage layers migrate |
| 10 | L467 | `test_merged_iterators` | `PORTED_V2` | `zenon-store`: `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash`, `overlay::tests::overlay_kv_read_write_trait_crud_and_bidirectional_prefix_iter` (`N32`); `batch_committer::tests::kv_read_trait_on_frontier_and_historical_views` (`N34`); `tests/bend_storage_overlay.rs::bend_storage_overlay_flat_overlay_parity` (`N37`) |
| 11 | L557 | `test_rollback_patch` | `PORTED_V2` | `zenon-store`: `tests/patch_db_oracle.rs::oracle_patch_db_rollback_mem_and_redb_and_versioned_store` (`N35`); `batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical` (`N34`) |
| 12 | L590 | `test_remove_keys` | `PORTED_V2` | `zenon-store`: `patch::tests::remove_keys_and_prefix_patch_values_preserve_order_and_deletes` (`N26`); `tests/patch_db_oracle.rs::oracle_patch_db_codecs_and_malformed_dumps` (`N35`) |
| 13 | L627 | `test_frontier_write_keys_are_copies` | `OBSOLETE` | v1 `db/keys.rs` `frontier_write_keys` helper deleted; in v2 `FRONTIER_IDENTIFIER_KEY` is an immutable `&'static [u8]` slice (`batch_committer.rs`) and `HeightLog` owns per-height patch/rollback indexing internally (no mutable aliasing possible under Rust's type system) |
| 14 | L676 | `test_rollback_patch_propagates_read_error` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stage_momentum_read_failure_writes_nothing_and_retry_succeeds` (`N34`) |
| 15 | L707 | `test_new_patch_from_dump_malformed_and_valid` | `PORTED_V2` | `zenon-store`: `patch::tests::from_dump_rejects_corruption_without_panicking`, `patch::tests::prop_patch_dump_roundtrip_and_streaming_hash` (`N26`); `tests/patch_db_oracle.rs::oracle_patch_db_codecs_and_malformed_dumps` (`N35`) |
| 16 | L733 | `test_patch_hash_matches_go_versioned_db_golden_hashes` | `PORTED_V2` | `zenon-store`: `tests/patch_db_oracle.rs::oracle_patch_hash_matches_go_versioned_db_golden_hashes` (`N35`) |
| 17 | L809 | `test_get_frontier_identifier_corrupted` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::frontier_identifier_absent_and_corrupted_rejected` (`N34`) |
| 18 | L817 | `test_get_frontier_identifier_not_found` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::frontier_identifier_absent_and_corrupted_rejected` (`N34`) |
| 19 | L827 | `test_leveldb_manager_metadata` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::metadata_persists_across_reopen_stays_outside_nom_state_and_survives_pop_to_zero`, `batch_committer::tests::metadata_put_maintains_c1_hot_cache_coherence` (`N34`) |
| 20 | L858 | `test_leveldb_manager_metadata_outside_versions` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::metadata_persists_across_reopen_stays_outside_nom_state_and_survives_pop_to_zero` (`N34`) |
| 21 | L901 | `test_leveldb_manager_metadata_write_failure` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::put_metadata_pre_commit_failure_preserves_state_and_does_not_latch` (`N34`) |
| 22 | L923 | `test_memdb_manager_clone_diverges_independently` | `OBSOLETE` | v1 `MemDbManager::clone_concrete` deleted in Phase 1b; v2 `VersionedStore` is non-`Clone` and uses isolated `MemEngine` + `HeightLog` instances (`VersionedStore::open_mem` / `from_parts`) |
| 23 | L964 | `test_leveldb_manager_add_write_failure_is_atomic` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::b1_fatal_stage5_latch_blocks_writes_and_stop_never_flushes_over_hole`, `batch_committer::tests::stage5_flushes_height_log_before_backend_commit_and_checked_prev_hash` (`N34`); `tests/sigkill_chaos.rs::sigkill_chaos_crash_recovery_preserves_durable_frontier_and_rollback` (`N36`) |
| 24 | L990 | `test_leveldb_manager_pop_write_failure_is_atomic` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::pop_to_backend_commit_failure_leaves_height_log_intact` (`N34`) |
| 25 | L1043 | `test_versioned_db_concurrent_snapshots_and_stale_add` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stage5_flushes_height_log_before_backend_commit_and_checked_prev_hash`, `batch_committer::tests::b3_pinned_frontier_view_and_historical_reject_cross_fork_bleed_after_reorg`, `batch_committer::tests::concurrent_stage4_stage5_readers_and_prefetchers_zero_torn_reads` (`N34`) |
| 26 | L1120 | `test_versioned_db_versions_and_reopen` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical`, `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`); `tests/patch_db_oracle.rs::oracle_patch_db_rollback_mem_and_redb_and_versioned_store` (`N35`); `tests/sigkill_chaos.rs::sigkill_chaos_crash_recovery_preserves_durable_frontier_and_rollback` (`N36`) |
| 27 | L1298 | `test_leveldb_manager_add_rejects_non_frontier_previous` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stage5_flushes_height_log_before_backend_commit_and_checked_prev_hash` (`N34`, via `stage_momentum_checked` previous-hash & height enforcement) |
| 28 | L1324 | `test_rebase_severs_overlay_chain_and_preserves_pending` | `OBSOLETE` | v1 `MergedDb` `Rebase`-chain mechanism deleted; replaced by bounded double-buffered Stage-5 `BatchCommitter` (`batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical` `N34`, `tests/bend_storage_overlay.rs::bend_storage_overlay_batch_committer_parity` `N37`) |
| 29 | L1392 | `test_rebase_rolling_commit_bounded_depth` | `OBSOLETE` | v1 `MergedDb` `Rebase`-chain overlay-depth (`5 - rebaseTo`) mechanism deleted; v2 uses single-level `FlatOverlay` + double-buffered staging/frozen queues (`overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash` `N32`, `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` `N34`) |
| 30 | L1449 | `test_rebase_deletes_in_pending_patch` | `OBSOLETE` | v1 `MergedDb` `Rebase`-chain deleted; staged/frozen/durable delete visibility across flushes is verified directly by `batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical` & `prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) |
| 31 | L1475 | `test_pop_cleans_batch_intermediates_and_rebase_preserves_live` | `OBSOLETE` | v1 `MergedDb` multi-commit `Rebase` batch-intermediate mechanism deleted; v2 `VersionedStore::pop_to` drains and truncates staged/durable `HeightLog` records directly (`batch_committer::tests::pop_to_finality_guard_c1_tx_monotonicity_and_rollback_cache_purge` `N34`) |
| 32 | L1519 | `test_rebase_popped_batch_intermediate_cleaned` | `OBSOLETE` | v1 `MergedDb` `Rebase` batch-intermediate cleanup deleted; v2 `pop_to` + replacement staging + `reorg_epoch` fencing is verified in `batch_committer::tests::b3_pinned_frontier_view_and_historical_reject_cross_fork_bleed_after_reorg` & `prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) |
| 33 | L1578 | `test_rebase_error_cases_and_stopped` | `OBSOLETE` | v1 `MergedDb` `Rebase` API deleted; post-`stop()` rejection of all `VersionedStore` write/read operations is verified in `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop` & `b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg` (`N34`) |
| 34 | L1635 | `test_rebase_all_pending_committed` | `OBSOLETE` | v1 `MergedDb` `Rebase` API deleted; v2 `VersionedStore::drain()` flushing all staged/frozen commits to `HeightLog` + `RedbEngine` is verified in `batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical` & `prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) |
| 35 | L1683 | `test_memdb_manager_add_rechecks_frontier_at_commit` | `OBSOLETE` | v1 multi-writer `MemDbManager::add(&self)` lock-race architecture deleted; v2 `VersionedStore::stage_momentum(&mut self)` / `stage_momentum_checked(&mut self)` enforces single-writer `&mut self` ownership at compile time, while stale `previous_hash` rejection is verified in `batch_committer::tests::stage5_flushes_height_log_before_backend_commit_and_checked_prev_hash` (`N34`) |
| 36 | L1739 | `test_leveldb_manager_historical_view_hides_later_keys` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical`, `batch_committer::tests::kv_read_trait_on_frontier_and_historical_views`, `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) |
| 37 | L1767 | `test_leveldb_manager_pop_invalidates_rollback_caches` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::pop_to_finality_guard_c1_tx_monotonicity_and_rollback_cache_purge`, `batch_committer::tests::b3_pinned_frontier_view_and_historical_reject_cross_fork_bleed_after_reorg` (`N34`); `historical::tests::rollback_cache_l2_byte_budget_and_generation_purge` (`N33`) |
| 38 | L1831 | `test_manager_stop_is_idempotent` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop`, `batch_committer::tests::b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg` (`N34`). **Honesty note:** `stop()` is idempotent and revokes all live views (`FrontierView`, `HistoricalView`, open iterators, `HeightLog` reads) with `StoreError::Closed` immediately, while OS `DirLock` / `state.db` flock is released on `Drop` of `VersionedStore` (also verified in `engine::tests::redb_engine_contract_reopen_and_dir_lock` `N30`) |
| 39 | L1857 | `test_leveldb_manager_stop_after_failed_close` | `OBSOLETE` | v1 exposed an externally closeable `FjallDb` handle (`raw_handle().close()`) behind `LdbManager`; v2 `VersionedStore` owns its `RedbEngine` and `HeightLog` exclusively with no external raw-close escape hatch (`HeightLog::close()` is `pub(crate)`, unreachable from external `FrontierView::height_log()` readers, N21), while fatal-halted & idempotent `stop()` are verified in `batch_committer::tests::b1_fatal_stage5_latch_blocks_writes_and_stop_never_flushes_over_hole` & `stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop` (`N34`) and `HeightLog::close()` read/write/poisoned-mutex revocation is tested directly in `height_log::tests::close_revokes_reads_and_all_write_paths` (`N28`) |
| 40 | L1871 | `test_memdb_manager_stop_during_add` | `OBSOLETE` | v1 `&self` concurrent `add()` vs `stop()` race eliminated statically by `&mut self` ownership on `VersionedStore::stage_momentum` and `VersionedStore::stop`; background Stage-5 flusher draining/shutdown under concurrent readers is verified in `batch_committer::tests::concurrent_stage4_stage5_readers_and_prefetchers_zero_torn_reads` & `b1_fatal_stage5_latch_blocks_writes_and_stop_never_flushes_over_hole` (`N34`) |
| 41 | L1926 | `test_leveldb_manager_add_inverse_read_failure_writes_nothing` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stage_momentum_read_failure_writes_nothing_and_retry_succeeds` (`N34`) |
| 42 | L1943 | `test_leveldb_manager_l2_cache_byte_budget` | `PORTED_V2` | `zenon-store`: `historical::tests::rollback_cache_l2_byte_budget_and_generation_purge` (`N33`) |
| 43 | L2053 | `test_leveldb_manager_l2_cache_interrupted_replay_keeps_accounting_consistent` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::historical_corrupt_rollback_preserves_l2_cache_accounting` (`N34`, verifying exact `l2_used_bytes() == l2_actual_bytes_sum()` across BOTH fresh reconstruction AND incremental extension of an already-cached L2 entry, N20) |
| 44 | L2125 | `test_fjall_iterator_multichunk_bidirectional_and_full_delete` | `OBSOLETE` | v1 `FjallDb` custom `4096`-item chunked-snapshot iterator deleted with `fjall`; v2 `RedbEngine` uses native `redb 5.0` CoW B+Tree `DoubleEndedIterator` range scans verified forward/reverse across puts & deletes in `engine::tests::redb_engine_contract_reopen_and_dir_lock` & `prop_redb_mem_model_parity_tx_id_monotonic` (`N30`) |
| 45 | L2199 | `test_ldb_manager_compact_and_disable_not_found` | `OBSOLETE` | v1 `FjallDb::compact` LSM compaction trigger deleted with `fjall`; `RedbEngine` uses CoW B+Trees with no LSM compaction layer, and absent keys return `Ok(None)` cleanly (`engine::tests::redb_engine_contract_reopen_and_dir_lock` `N30`) |
| 46 | L2226 | `test_fjall_write_batch_atomicity_and_snapshot_immutability` | `PORTED_V2` | `zenon-store`: `engine::tests::mem_engine_contract`, `engine::tests::redb_engine_contract_reopen_and_dir_lock`, `engine::tests::prop_redb_mem_model_parity_tx_id_monotonic` (`N30`) |
| 47 | L2345 | `test_fjall_and_ldb_manager_exclusive_lock` | `PORTED_V2` | `zenon-store`: `engine::tests::redb_engine_contract_reopen_and_dir_lock` (`N30`), `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop` (`N34`); `zenon-common`: `fs_lock::tests::dir_lock_detects_contention_and_releases_on_drop` (`N9`) |
| 48 | L2462 | `test_iterator_soi_eoi_reversal_parity_memdb_and_fjall` | `OBSOLETE` | v1 LevelDB-style stateful cursor `StorageIterator` (SOI/EOI `next`/`prev`/`first`/`last` reversal state machine) deleted in Phase 1b; v2 replaces it with Rust standard `DoubleEndedIterator` (`KvIter`), verified for forward/reverse/prefix parity across `MemEngine`, `RedbEngine`, `FlatOverlay`, `FrontierView`, `HistoricalView`, and `MemKv` in `engine::tests::prop_redb_mem_model_parity_tx_id_monotonic` (`N30`), `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash` (`N32`), `batch_committer::tests::kv_read_trait_on_frontier_and_historical_views` (`N34`), and `storage::tests::prop_mem_kv_prefix_iter_forward_reverse_matches_filter` (`N38`) |
| 49 | L2529 | `test_fjall_compact_flushes_active_memtable_and_deletes` | `OBSOLETE` | v1 `fjall` LSM memtable/SSTable compaction deleted in Phase 1b; v2 `RedbEngine` commits CoW B+Tree pages directly with `Durability::Immediate` (`engine::tests::redb_engine_contract_reopen_and_dir_lock` `N30`, `tests/sigkill_chaos.rs::sigkill_chaos_crash_recovery_preserves_durable_frontier_and_rollback` `N36`) |
| 50 | L2618 | `test_leveldb_manager_metadata_write_is_synced` | `OBSOLETE` | v1 dual unsynced/synced `FjallDb` batch paths (`sync_batch_count` instrumentation) deleted; v2 `RedbEngine::commit_batch` unconditionally commits every batch (including `put_metadata`) with `redb::Durability::Immediate`, with durability across reopen and `SIGKILL` verified in `batch_committer::tests::metadata_persists_across_reopen_stays_outside_nom_state_and_survives_pop_to_zero` (`N34`) and `tests/sigkill_chaos.rs::sigkill_chaos_crash_recovery_preserves_durable_frontier_and_rollback` (`N36`) |
| 51 | L2649 | `test_patch_dump_baseline_is_independent_of_later_mutation` | `OBSOLETE` | Port of Go slice-aliasing regression (`TestPatchDumpBaselineIsIndependentOfLaterMutation`); in v2 `HeightLog::read_patch` returns owned `Vec<u8>` and `Patch::dump(&self) -> &[u8]` is immutable, making shared backing-array mutation statically impossible (`patch::tests::prop_patch_dump_roundtrip_and_streaming_hash` `N26`, `height_log::tests::prop_height_log_matches_model_across_pops_and_reopens` `N28`) |
| 52 | L2679 | `test_rebase_interleaved_add_commit_bounded_depth` | `OBSOLETE` | v1 `MergedDb` `Rebase`-chain deleted; replaced by double-buffered Stage-5 `BatchCommitter` (`batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` `N34`) |
| 53 | L2797 | `test_rebase_non_empty_writes_and_deletes` | `OBSOLETE` | v1 `MergedDb` `Rebase`-chain deleted; staged/frozen/durable write+delete visibility across flushes is verified in `batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical` & `prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) |
| 54 | L2873 | `test_rebase_repeated_replacement_batches` | `OBSOLETE` | v1 `MergedDb` `Rebase`-chain deleted; repeated `stage -> pop_to -> re-stage -> flush` parity is verified in `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) and `height_log::tests::prop_height_log_matches_model_across_pops_and_reopens` (`N28`) |
| 55 | L2941 | `test_rebase_table` | `OBSOLETE` | v1 `MergedDb` `Rebase`-chain 8-case table deleted; replaced by shrinking model-equivalence property test `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) and formal Bend 2.0.40 trace parity `tests/bend_storage_overlay.rs::bend_storage_overlay_batch_committer_parity` (`N37`) |
| 56 | L3126 | `test_memdb_manager_stop_concurrent_with_add` | `OBSOLETE` | v1 `&self` concurrent `add()`/`stop()` race statically eliminated by `&mut self` exclusive writer ownership on `VersionedStore::stage_momentum` and `VersionedStore::stop`; post-`stop()` rejection is verified in `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop` (`N34`) |
| 57 | L3143 | `test_leveldb_manager_patch_reads_release_snapshots` | `OBSOLETE` | v1 manual `FjallSnapshot` leak regression deleted with `fjall`; v2 reads patches directly from `HeightLog` without acquiring a `redb` snapshot, and `RedbEngine` snapshots are RAII `Arc<ReadTransaction>` (`height_log::tests::prop_height_log_matches_model_across_pops_and_reopens` `N28`, `engine::tests::redb_engine_contract_reopen_and_dir_lock` `N30`) |
| 58 | L3176 | `test_leveldb_manager_get_early_returns_release_snapshots` | `OBSOLETE` | v1 manual `FjallSnapshot` leak regression deleted with `fjall`; v2 `HistoricalView::reconstruct` uses RAII `Arc<FrontierView>` / `Arc<dyn StateSnapshot>` dropped automatically on every early return (`batch_committer::tests::historical_corrupt_rollback_preserves_l2_cache_accounting` & `b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg` `N34`) |
| 59 | L3217 | `test_ldb_manager_stop_revokes_live_views_and_allows_immediate_reopen` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg`, `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop` (`N34`). **Honesty note:** `stop()` revokes held `FrontierView`, `HistoricalView`, `HeightLog` reads, and open iterators immediately with `StoreError::Closed`; OS `DirLock` / `state.db` flock is released on `Drop` of `VersionedStore` (Part 2 of `b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg` verifies drop + immediate reopen + Fork-B reorg while stale Fork-A views remain alive and return `Closed` with zero bleed) |
| 60 | L3274 | `test_fjall_rejects_empty_and_oversized_keys_without_bricking_db` | `OBSOLETE` | v1 `fjall`-specific `u16::MAX` key-length limitation eliminated in v2; `redb 5.0` natively accepts both empty (`0`-byte) and oversized (`70 KB`, `> 65535`-byte) keys without error or DB bricking (`engine::tests::mem_engine_contract`, `engine::tests::redb_engine_contract_reopen_and_dir_lock` `N30`) |
| 61 | L3334 | `test_memdb_manager_clone_from_stopped_starts_active` | `OBSOLETE` | v1 `MemDbManager::clone_concrete` deleted in Phase 1b; v2 `VersionedStore` is non-`Clone` and owns its lifecycle explicitly |
| 62 | L3355 | `test_merged_db_get_avoids_redundant_has_cascade` | `OBSOLETE` | v1 multi-layer `MergedDb::has()` cascade deleted; v2 `FlatOverlay` performs a single `BTreeMap` probe + single `FrontierView::get` fallback (`overlay::tests::overlay_save_reset_done_untouched_vs_tombstone_exactness` `N32`), and `HotStateCache` provides O(1) 256-shard lookup without redundant `has()` (`hot_cache::tests::prop_c1_hot_cache_matches_reference_model` `N31`) |
| 63 | L3429 | `test_fjall_iterator_adaptive_chunking_forward_reverse_and_last` | `OBSOLETE` | v1 `FjallDb` adaptive chunk-size doubling (`16 -> 32 -> ... -> 4096`) cursor workaround deleted with `fjall`; v2 `RedbEngine` streams directly via native `redb 5.0` CoW B+Tree `DoubleEndedIterator` (`engine::tests::redb_engine_contract_reopen_and_dir_lock` & `prop_redb_mem_model_parity_tx_id_monotonic` `N30`) |

## 6. Phase 2b Complete Per-Test Audit: `crates/zenon-chain/` (22 Audited Tests)

### 6.1 Retired Module: `crates/zenon-chain/src/cache/storage/db.rs` (13 Tests)

Complete 1-for-1 per-test audit of all **13** `#[test]` functions retired when `crates/zenon-chain/src/cache/storage/{mod.rs, keys.rs, db.rs}` (`-868` LOC) was coalesced into `VersionedStore` (`TableId::ChainCache` + `TableId::ChainCacheRb`, reference commit `606cb1f`, listed in exact source order). Summary: **`9` `PORTED_V2` + `4` `OBSOLETE` = `13`**. Every cited v2 test symbol below exists verbatim in `crates/zenon-chain/` or `crates/zenon-store/`.

| # | v1 Line | Exact v1 Test Name (`606cb1f:crates/zenon-chain/src/cache/storage/db.rs`) | Status | Verified v2 Target / Explicit `OBSOLETE` Rationale & Architectural Replacement |
|---:|---:|---|---|---|
| 1 | L365 | `add_write_failure_is_atomic` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::b1_fatal_stage5_latch_blocks_writes_and_stop_never_flushes_over_hole`, `batch_committer::tests::prop_versioned_store_stage_flush_pop_matches_reference_model` (`N34`) |
| 2 | L392 | `pop_write_failure_is_atomic` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::pop_to_backend_commit_failure_leaves_height_log_intact`, `batch_committer::tests::n31_pop_to_commit_error_latches_fatal_preventing_corrupt_frontier` (`N34`) |
| 3 | L420 | `pop_exact_go_hex_parity` | `PORTED_V2` | `zenon-chain`: ported verbatim into `chain_cache::tests::chain_cache_coalesced_commit_historical_reads_and_rollback_suite` (`#22`) |
| 4 | L469 | `stop_is_idempotent_and_reopenable` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop` (`N34`); `zenon-chain`: `chain_cache::tests::cache_stopped_manager_and_single_acquisition_suite` (`#22`) |
| 5 | L482 | `stop_after_failed_close_marks_stopped` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop`, `batch_committer::tests::b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg` (`N34`) |
| 6 | L494 | `get_frontier_identifier_corrupted_panics` | `PORTED_V2` | `zenon-chain`: `cache::store::tests::read_cache_frontier_identifier_closed_empty_roundtrip_corrupted_other_err` (`#25`, upgraded from `deal_with_err` panic to typed `Result<_, ChainError>` per `DEAL_WITH_ERR_LEDGER.md` row `#14`) |
| 7 | L502 | `get_frontier_identifier_read_error_panics_with_closed` | `PORTED_V2` | `zenon-chain`: `cache::store::tests::read_cache_frontier_identifier_closed_empty_roundtrip_corrupted_other_err` (`#25`, asserting `is_cache_stopped()` + `"closed"` typed error) |
| 8 | L554 | `add_inverse_read_failure_writes_nothing` | `PORTED_V2` | `zenon-store`: `batch_committer::tests::stage_momentum_read_failure_writes_nothing_and_retry_succeeds`, `batch_committer::tests::staged_frozen_durable_visibility_chain_cache_zero_shadow_and_historical`, `batch_committer::tests::b2_pop_to_beyond_100_height_chain_cache_window_fails_closed` (`N34`) |
| 9 | L611 | `add_does_not_trigger_manual_compact_and_explicit_compact_preserves_state` | `OBSOLETE` | v1 `FjallDb` manual LSM compaction API deleted with `fjall`; `VersionedStore` coalesces `ChainCache` into CoW B+Tree `RedbEngine` (`TableId::ChainCache`/`ChainCacheRb`) with 210+ height & rollback parity verified in `chain_cache::tests::chain_cache_verify_aligned_and_update_logs_210_heights` (`#22`) |
| 10 | L661 | `compact_propagates_error_and_after_stop_returns_closed` | `OBSOLETE` | v1 `FjallDb` manual LSM compaction API deleted with `fjall`; post-stop `Closed` / `CacheStopped` rejection is verified in `chain_cache::tests::cache_stopped_manager_and_single_acquisition_suite` (`#22`) and `batch_committer::tests::stop_is_idempotent_rejects_post_stop_ops_and_releases_dir_lock_on_drop` (`N34`) |
| 11 | L678 | `compact_does_not_hold_changes_lock` | `OBSOLETE` | v1 `FjallDb` lock-free LSM compaction concurrency test deleted with `fjall`; v2 readers are completely lock-free via `AtomicView<FrontierView>` alongside the background Stage-5 flusher (`batch_committer::tests::concurrent_stage4_stage5_readers_and_prefetchers_zero_torn_reads` `N34`) |
| 12 | L740 | `compact_concurrent_with_reads_writes_and_stop` | `OBSOLETE` | v1 `FjallDb` manual LSM compaction concurrency test deleted with `fjall`; concurrent reads/writes and post-stop view revocation are verified in `batch_committer::tests::concurrent_stage4_stage5_readers_and_prefetchers_zero_torn_reads` & `b2_stale_view_revoked_on_stop_and_drop_across_reopen_reorg` (`N34`) |
| 13 | L829 | `read_frontier_identifier_closed_empty_roundtrip_corrupted_other_err` | `PORTED_V2` | `zenon-chain`: ported verbatim into `cache::store::tests::read_cache_frontier_identifier_closed_empty_roundtrip_corrupted_other_err` (`#25`) |

### 6.2 Replaced, Restored & Renamed Per-Test Accounting Across `crates/zenon-chain/` (Rows `#22`, `#24`, `#25`, `#27`, `#28` — 9 Tests)

Complete 1-for-1 accounting for every non-verbatim v1 test symbol in `crates/zenon-chain/` relative to commit `606cb1f` (all 5 B2 tests on rows `#22` & `#24` plus the 4 `deal_with_err` panic -> typed-`Result` renames on rows `#25`, `#27`, `#28`). Summary: **`5` `PORTED_V2` + `4` `OBSOLETE` = `9`** (bringing `zenon-chain` to **`174`** tests as of Phase 3: `167` lib + `4` `oracle_parity` + `3` `bend_pool_recency`; `inl_test = 5,048`, `mod_test = 3,800`, `int_test = 3,323`, matching `scripts/loc_audit.py` exactly). Every cited v2 symbol exists verbatim in `crates/zenon-chain/`.

| # | Ledger Row | v1 File & Line (`606cb1f`) | Exact v1 Test Name | Status | Verified v2 Target / Explicit `OBSOLETE` Rationale & Behavioral Replacement |
|---:|---:|---|---|---|---|
| 1 | `#24` | `momentum_pool.rs:L940` | `capture_branch_above_at_u64_max_returns_empty` | `PORTED_V2` | Restored verbatim in `crates/zenon-chain/src/momentum_pool.rs`: `momentum_pool::tests::capture_branch_above_at_u64_max_returns_empty` (verifying `identifier.height.checked_add(1)` overflow guard at `u64::MAX` returns `Ok(Vec::new())` over `FlatOverlay` without wrapping or panicking, guarded by `scripts/mutations/p2b.json` `momentum_pool_capture_branch_wraps_at_u64_max`) |
| 2 | `#24` | `momentum_pool.rs:L873` | `add_momentum_transaction_nil_frontier_after_add_rolls_back_and_reports_uncertain` | `OBSOLETE` | v1 `Manager` trait mock returning a nil frontier after `add` was removed when `MomentumPool` moved to concrete `VersionedStore` (which always maintains a typed `FrontierView`); post-add rollback failure -> `ChainError::CanonicalStateUncertain` (including `Error::source()` chaining) is covered by `momentum_pool::tests::add_momentum_transaction_pop_fails_is_unrecoverable` and `momentum_pool::tests::add_momentum_transaction_stopped_store_and_post_stage_rollback_error` |
| 3 | `#24` | `momentum_pool.rs:L959` | `rollback_to_overshoot_below_target_errors_instead_of_looping` | `OBSOLETE` | `rollback_to` steps 1 height per iteration via `VersionedStore::pop_to(frontier.height - 1)` (`momentum_pool.rs:724`) and retains the defensive `frontier.height < identifier.height` guard (`momentum_pool.rs:702`), which is unreachable on concrete `VersionedStore` without a corrupt-pop `Manager` mock because `pop_to(h - 1)` decrements by exactly 1; target validation and post-pop rollback failure -> `ChainError::CanonicalStateUncertain` are covered by `momentum_pool::tests::rollback_to_failure_after_pop_is_unrecoverable`, `momentum_pool::tests::rollback_to_missing_target_is_error`, and `momentum_pool::tests::rollback_to_non_contiguous_or_finalized_target_fails_cleanly` |
| 4 | `#22` | `chain_cache.rs:L884` | `chain_cache_init_already_caught_up_and_compact_error_and_update_logs` | `OBSOLETE` | v1 separate `fjall` `CacheDbManager` backfill & manual LSM compaction were deleted when `ChainCache` coalesced into `VersionedStore` (`TableId::ChainCache`/`ChainCacheRb`); startup alignment verification and 210-height update logs are covered by `chain_cache::tests::chain_cache_verify_aligned_and_update_logs_210_heights` |
| 5 | `#22` | `chain_cache.rs:L800` | `chain_cache_init_backfill_compacts_once_outside_changes_lock` | `OBSOLETE` | v1 separate `fjall` `CacheDbManager` backfill & lock-free LSM compaction were deleted when `ChainCache` coalesced into `VersionedStore`; coalesced `VersionedStore` commit, historical reads, and rollback alignment are covered by `chain_cache::tests::chain_cache_coalesced_commit_historical_reads_and_rollback_suite` |
| 6 | `#25` | `cache/store.rs:L379` | `new_cache_store_other_read_error_still_panics` | `PORTED_V2` | `zenon-chain`: `cache::store::tests::new_cache_store_other_read_error_returns_err` (upgraded from `deal_with_err` panic to typed `Result<_, ChainError>` per `DEAL_WITH_ERR_LEDGER.md` §5.2) |
| 7 | `#27` | `momentum/ledger_store.rs:L529` | `identifier_malformed_frontier_momentum_panics_with_field` | `PORTED_V2` | `zenon-chain`: `momentum::ledger_store::tests::a_malformed_frontier_momentum_names_the_field_and_keeps_its_identifier` (upgraded from `deal_with_err` panic to typed `Result<_, ChainError>` preserving exact field context per `DEAL_WITH_ERR_LEDGER.md` §5.2) |
| 8 | `#27` | `momentum/ledger_store.rs:L562` | `identifier_corrupt_frontier_entry_panics_with_height` | `PORTED_V2` | `zenon-chain`: `momentum::ledger_store::tests::a_corrupt_frontier_entry_names_its_height_and_keeps_its_identifier` (upgraded from `deal_with_err` panic to typed `Result<_, ChainError>` preserving exact height context per `DEAL_WITH_ERR_LEDGER.md` §5.2) |
| 9 | `#28` | `account/store.rs:L301` | `identifier_corrupt_frontier_entry_panics_with_context` | `PORTED_V2` | `zenon-chain`: `account::store::tests::a_corrupt_frontier_entry_names_its_account_and_keeps_its_identifier` (upgraded from `deal_with_err` panic to typed `Result<_, ChainError>` preserving exact context per `DEAL_WITH_ERR_LEDGER.md` §5.2) |

## 7. Phase 4 Complete Per-Test Audit: `crates/zenon-vm/` & `L0..L5` Additions

Complete `#[test]` diff relative to Phase 3 `HEAD` (`c7f13d5`) across all 5 crates touched in Phase 4 (`crates/zenon-vm`, `crates/zenon-abi`, `crates/zenon-common`, `crates/zenon-chain`, `crates/zenon-consensus`), cross-checked 100% against `cargo test --locked --all-targets -- --list` (default and `--features bend-faults`). Summary: **`0` dropped tests**, **`0` `#[ignore]`**, **`1` C2 rename + `1` `PARTLY OBSOLETE / REPLACED` (with full behavioral replacement)**, and **`+15` net new tests** (`620 -> 635` total `#[test]` across the 5 crates; `zenon-vm` totals: **`181`** `#[test]` = **`177`** default / **`180`** `--features bend-faults`, `inl_test = 14,370`, `mod_test = 978`, `int_test = 5,484`, `total_test_loc = 20,832` matching `scripts/loc_audit.py` exactly).

| # | Ledger Row | v1 File & Line (`c7f13d5`) | Exact v1 Test Name | Status | Verified v2 Target / Explicit C2 Upgrade & Replacement Rationale |
|---:|---:|---|---|---|---|
| 1 | `#191` | `crates/zenon-vm/src/vm_context/balance.rs:L53` | `sub_balance_panics_on_underflow` (`#[should_panic]`) | `PORTED_V2` | `crates/zenon-vm/src/vm_context/balance.rs`: `vm_context::balance::tests::sub_balance_underflow_returns_vm_run_panic` — strictly stronger C2 check asserting `Err(ExecError::VmRunPanic)` (`is_vm_error(VmError::VmRunPanic)`, `"negative balance after sub"`) instead of unwind panic (`DEAL_WITH_ERR_LEDGER.md` §2.1 & §5.4) |
| 2 | `#186` | `crates/zenon-vm/src/vm.rs:L1763` | `generate_embedded_receive_pillar_epoch_terms_failures_roll_back` | `PARTLY OBSOLETE / REPLACED` | Under v2 C2, `FlatOverlay` writes are in-memory and storage I/O failures (`KvError::Io \| Corrupt`) MUST abort via `ExecError::FatalStore` rather than rolling back into status-2 `ContractReceive` — making the v1 I/O-failure rollback sub-cases **OBSOLETE** and replaced by `embedded::implementation::group_b::pillars::tests::epoch_reward_terms_write_failures_are_returned` (all 5 `PillarEpochTerms`/`PillarEpochHistory` write/delete `KvError::Io -> FatalStore` keys) + `vm::tests::generate_embedded_receive_propagates_fatal_store_and_vm_run_panic_without_status2`. The 3 `UpdatePillar`/prune/settlement success+revert cases are retained in `vm::tests::generate_embedded_receive_pillar_epoch_terms_and_overlay_rollback`, and post-write deterministic revert `rollback_embedded` `self.context.reset()` coverage is directly enforced by `vm::tests::generate_embedded_receive_post_write_revert_resets_overlay` (guarded by `scripts/mutations/p4.json` `vm_rollback_embedded_resets_partial_storage_writes`). |

**Net-new Phase 4 tests (`+15` total):**
- **`zenon-vm` (`+12` net):** `error::tests::exec_error_three_way_classification_contract`, `error::tests::auto_receive_mismatch_and_failed_generation_parity` (`N56`); `supervisor::tests::all_7_supervisor_catch_unwind_boundaries_return_vm_run_panic_never_revert` (`#185`); `vm::tests::generate_embedded_receive_propagates_fatal_store_and_vm_run_panic_without_status2`, `vm::tests::generate_embedded_receive_bridge_unsupported_network_class_reverts_status2`, `vm::tests::generate_embedded_receive_post_write_revert_resets_overlay` (`#186`); `verifier::account_block::tests::preverified_flags_preserve_exact_account_block_error_precedence` (`#187`); `embedded::implementation::group_b::stake::tests::stake_u512_weighted_amount_and_u768_reward_precision` (`#202`); `tests/bend_ledger.rs::{bend_ledger_scripted_and_random_parity, bend_ledger_replacement_spends_once, bend_ledger_rollback_keeps_total, bend_ledger_exec_error_3way_separation}` (`N57`).
- **`zenon-abi` (`+1`):** `definition::tests::test_fallible_definitions_propagate_kv_io_corrupt_and_abi_errors` (`#4`).
- **`zenon-common` (`+1`):** `crypto::tests::test_secp256k1_and_bip340_signing_wrappers_roundtrip` (`#32`).
- **`zenon-chain` (`+1`):** `momentum_pool::tests::get_momentum_before_time_falls_back_when_timestamp_index_unbootstrapped` (`#24`).

## 8. Phase 5 Complete Per-Test Audit: `crates/zenon-genesis/` & `L1..L6` Additions (`HEAD` `53f0517`)

Complete `#[test]` diff relative to Phase 4 `HEAD` (`53f0517`) across all 5 crates touched in Phase 5 (`crates/zenon-store`, `crates/zenon-chain`, `crates/zenon-consensus`, `crates/zenon-vm`, `crates/zenon-genesis`), cross-checked 100% against `cargo test --locked --all-targets -- --list`. Summary: **`0` dropped tests**, **`0` renamed tests**, **`3` tests updated for the new Stage-5 staged-batching durability contract** (audited below), **`0` `#[ignore]`**, and **`+24` net new tests** (`561 -> 585` total `#[test]` across the 5 crates):

- **`zenon-genesis` (`41 -> 42`, `+1` net, `0` dropped; `mod_test = 2,028`, `int_test = 394`):** `tests::prop_check_genesis_fusion_amount_classification_and_json_roundtrip` (`#69`).
- **`zenon-vm` (`181 -> 199`, `+18` net, `0` dropped; `195` default / `198` `--features bend-faults`):**
  - `supervisor::tests::{preverified_normalized_calldata_discards_stale_flags_and_rejects_hash_invalid, preverified_contract_receive_rules_enforced_at_renewal_height_boundary, preverified_apply_momentum_rejects_invalid_momentum_transaction}` (`#185`)
  - `embedded::implementation::group_a::bridge::tests::get_change_pub_key_message_invalid_base64_returns_revert_msg` (`#204`)
  - `embedded::implementation::group_a::liquidity::tests::test_set_token_tuple_rejects_invalid_zts_as_revert_msg` (`#206`)
  - `tests/bend_escrow.rs::{bend_escrow_fusion_parity, bend_escrow_htlc_parity, bend_escrow_ptlc_parity, bend_escrow_stake_pre_and_post_dp_parity}` (`N58`)
  - `tests/bend_rewards.rs::{bend_rewards_delegation_conservation, bend_rewards_double_claim_and_contract_isolation, bend_rewards_epoch_ratchet_dp_cap, bend_rewards_revoked_sentinel_uptime_and_epoch_terms}` (`N59`)
  - `tests/bend_bridge_swap.rs::{bend_bridge_swap_d1_guardian_nomination_and_majority_parity, bend_bridge_swap_d2_time_challenge_halt_unhalt_emergency_parity, bend_bridge_swap_d3_pr347_tss_rotation_and_sig_len_parity, bend_bridge_swap_d4_wrap_unwrap_revoke_redeem_parity, bend_bridge_swap_d5_swap_decay_and_retrieve_parity}` (`N60`)
- **`zenon-store` (`91 -> 94`, `+3` net, `0` dropped):** `batch_committer::tests::{pinned_staged_view_immutable_across_staging_freeze_commit_and_reopen, hot_cache_serves_committed_momentums_and_invalidates_on_pop_to, pinned_staged_historical_backward_unwind_matches_forward_fold}` (`N34`).
- **`zenon-chain` (`175 -> 177`, `+2` net, `0` dropped):** `indexes::delegation_index::tests::compute_pillar_delegations_at_id_matches_store_and_rejects_sibling_aba` (`N45`), `momentum_pool::tests::staged_view_observes_unflushed_batches_and_pins_immutably` (`#24`).
- **`zenon-consensus` (`73 -> 73`, `0` dropped):** 100% intact.

### 8.1 Phase 5 Changed Assertions (3 Existing Tests Updated for Staged Stage-5 Batching)

Removing per-momentum synchronous `store.drain()` in `MomentumPool::add_momentum_transaction` and staging `TableId::Consensus` writes into `B_staging` (`PinnedStagedView`) intentionally changed the durability boundary from per-call `fdatasync` to Stage-5 batch commit / explicit `drain()`. Three existing tests were updated to bind the new staged contract:

| # | Test | Pre-Phase-5 Assertion | Phase-5 Assertion (New Contract) |
|---|---|---|---|
| 1 | `zenon-chain`: `momentum_pool::tests::add_momentum_transaction_add_fails` (`#24`) | Injected backend commit failure returned synchronously from `add_momentum_transaction` with no `insert_momentum` broadcast | Pre-stage non-contiguous height still fails synchronously with `inserts == 0` & `deletes == 0`; armed Stage-5 backend failure allows `add_momentum_transaction(1)` to stage cleanly into `B_staging`, surfaces deterministically on `drain()`, and latches fatal error so subsequent `add_momentum_transaction(2)` fails cleanly (`!is_canonical_state_uncertain()`, `deletes == 0`) |
| 2 | `zenon-store`: `batch_committer::tests::consensus_table_put_delete_and_batch_maintain_c1_lockstep` (`N34`) | Each `put_consensus` / `delete_consensus` / `put_consensus_batch` committed durably immediately and bumped `commit_tx_id` | Consensus ops stage into `B_staging` (immediately readable via `get_consensus` / `staged_view()` without bumping `commit_tx_id` or triggering per-call `fdatasync`), then commit durably & bump `commit_tx_id` across all 256 C1 shards on `drain()` |
| 3 | `zenon-consensus`: `storage::db::tests::shared_chain_versioned_store_table_and_closed_propagation` (`#60`) | Asserted `TableId::Consensus` writes were visible immediately via durable `frontier_view()` | Asserted `TableId::Consensus` writes are visible immediately via linearizable `staged_view()` (`PinnedStagedView` over `B_staging -> B_frozen -> FrontierView`) |

## 9. Phase 6 Complete Per-Test Audit: `crates/zenon-p2p/`, `crates/zenon-protocol/` & `crates/zenon-vm/` (`HEAD` `0e26d2a`)

Complete `#[test]` diff relative to Phase 5 `HEAD` (`0e26d2a`) across all 3 crates touched in Phase 6 (`crates/zenon-p2p`, `crates/zenon-protocol`, `crates/zenon-vm`), cross-checked 100% against `cargo test --locked --all-targets -- --list`. Summary: **`0` accidentally dropped tests**, **`3` obsolete v1 `GoError`/`Sentinel` pointer-identity tests explicitly retired & replaced** (§9.1), **concrete-`Chain` assertion adaptations in `chain_bridge/tests.rs` & `handler_lifecycle_test.rs` explicitly documented** (§9.2), **`0` `#[ignore]`**, and **`+43` net new tests** (`549 -> 592` total `#[test]` across the 3 crates):

### 9.1 Retired v1 `GoError`/`Sentinel` Tests (`crates/zenon-protocol/src/error.rs`, Row `#148` — 3 Tests)

| # | v1 File (`0e26d2a`) | Exact v1 Test Name | Status | Explicit `OBSOLETE` Rationale & Behavioral Replacement |
|---:|---|---|---|---|
| 1 | `crates/zenon-protocol/src/error.rs` | `sentinel_identity_not_message` | `OBSOLETE` | v1 `GoError`/`Sentinel` pointer-identity emulation deleted per `ARCHITECTURE_UPGRADE_PLAN.md` §5.2; variant identity (distinct `SideChainRejected` vs `UncommittedBody` vs `VmRunPanic` vs `ImportDeferred`) is statically typed via `define_error!` `ProtocolError` and verified in `error::tests::error_predicates_and_anti_poisoning_contract` |
| 2 | `crates/zenon-protocol/src/error.rs` | `wrap_and_custom_is` | `OBSOLETE` | v1 `Arc<dyn GoError>` `errors.Is` chaining deleted with `GoError`; `ProtocolError::wrap` + `any_in_chain` + `poisons_candidate_hash()` / `quarantines_peer()` chain-walking semantics are verified in `error::tests::error_predicates_and_anti_poisoning_contract` and `sidechain_rejection::tests::c3_anti_poisoning_split_disposition` |
| 3 | `crates/zenon-protocol/src/error.rs` | `foreign_find` | `OBSOLETE` | v1 `&dyn Any` foreign error downcasting deleted with `GoError`; typed `VerifierError` / `VmExecError` / `ChainError` / `StoreError` source extraction is verified in `error::tests::error_predicates_and_anti_poisoning_contract` and `sidechain_rejection::tests::*` |

### 9.2 Phase 6 Changed Assertions (`crates/zenon-protocol/src/chain_bridge/tests.rs`, Row `#182`)

Migrating `ChainBridgeImpl` from the deleted v1 `dyn Chain` trait mock (`MockChain` with custom `rollback_calls()`, `cache_rollback_calls()`, and `call_order()` instrumentation) onto the concrete v2 `Arc<Chain>` + coalesced `VersionedStore` changed how side-chain rollback ordering and fault injection are observed:

| # | Area / Tests | v1 Mock-Wrapper Assertion (`0e26d2a`) | v2 Concrete-`Chain` Assertion (`PORTED_V2`) |
|---|---|---|---|
| 1 | `rollback_side_chain_*`, `side_chain_shape_refusals_and_known_invalid_memory`, `bad_pubkey_length_momentum_rejected_and_remembered_on_side_chain_and_extension` | Recorded `mock_chain.rollback_calls()` / `cache_rollback_calls()` / `call_order()` on a trait-object stub | Registers a real `RecordingChainListener` (`MomentumEventListener`) on concrete `Chain` asserting exact `delete_calls() == 0` on pre-rollback static check failure, shape refusals, and remembered `SideChainKnownInvalid` retries, `delete_calls() == 1` on single-height rollback, and `delete_calls() == 3` on failed 2-block reorg + restore. Separate `cache_rollback_calls()` / `call_order()` stub counters are superseded by `VersionedStore` coalescing `NomState` + `ChainCache` atomically in one `TableId` batch (`chain_bridge::tests::insert_chain_moved_reports_frontier_change_and_cache_ordering`) |
| 2 | `insert_momentum_rolls_back_cache_on_commit_error_and_calls_fatal_when_uncertain` + 3 dedicated fatal-firing tests | Triggered `(self.fatal)` by injecting `CanonicalStateUncertain` from the `MockChain` stub | Concrete `Chain` + `ChainCache` commit atomically so stopped-store / stopped-cache errors return cleanly (`fatal_calls.is_empty()`). All 3 production `(self.fatal)(...)` call sites in `chain_bridge.rs` (lines 652, 700, 1274) are directly fired and mutation-bound via `insert_chain_calls_fatal_when_side_chain_rollback_cache_fails`, `insert_chain_calls_fatal_when_side_chain_restore_fails`, and `insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain` (`scripts/mutations/p6.json`) |
| 3 | `handler_lifecycle_test.rs::broadcaster_cache_first_and_fail_closed_semantics` + `broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain` (Row `#162`) | Asserted `MockChain` `CanonicalStateUncertain` invoked `(self.fatal)` inside `broadcaster_cache_first_and_fail_closed_semantics` | Concrete `Chain` commits `NomState` + `ChainCache` atomically in `broadcaster_cache_first_and_fail_closed_semantics`; `(self.fatal)` at `broadcaster.rs:83` is directly fired on concrete `Chain` + `FaultBackend` and mutation-bound in `broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain` (`scripts/mutations/p6.json`) |
| 4 | 4 rollback-count assertions in `chain_bridge/tests.rs` (`insert_chain_stale_production_depth_thirty_one`, `insert_chain_stale_production_depth_thirty`, `insert_chain_empty_and_non_chaining_batches`, `side_chain_keeps_applied_prefix_when_failure_exceeds_removed_branch`) | Checked mock-wrapper rollback call counter | Verified via exact canonical frontier / `snapshot_hashes()` state assertions on concrete `Chain` |

### 9.3 Net-New Phase 6 Tests (`+46` Added Minus `3` Retired = `+43` Net)

- **`zenon-p2p` (`132 -> 157`, `+25` net, `0` dropped; `145` lib + `8` `oracle_parity` + `4` `p2p_a_interop`):** `N61` (`6` RFC 8439 + full 325-case vendored Wycheproof tests), `N62` (`2` multistream-select tests), `N63` (`4` Noise XX Secp256k1/Ed25519, all-zero DH, tampered identity sig + canonical PeerId, and expected-PeerId mismatch tests), `N64` (`3` Yamux `> 256 KiB` bidirectional, receive-window/256-cap/ping-flood, and bounded-queue lossless SYN/Data/FIN backpressure tests), `N65` (`3` Identify/Kad protobuf, multiaddr, and `/znn/eth/1` 10 MiB cap + progressive EOF tests), `N66` (`1` `ModernServer` loopback test), `N67` (`4` live 2-way `P2P-A <-> rust-libp2p` interop tests), `libp2p::stream_rw::tests::burst_write_while_reading_does_not_lose_wakeup`, and `discover::database::tests::persistent_rapid_writes_coalesce_and_persist_on_close`.
- **`zenon-protocol` (`218 -> 236`, `+21` added / `-3` obsolete = `+18` net; `231` lib + `5` `bend_sync_reorg`):** `error::tests::error_predicates_and_anti_poisoning_contract` (`#148`), `sidechain_rejection::tests::c3_anti_poisoning_split_disposition` (`#158`), `tests::handler_lifecycle_test::{broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain, sync_session_end_calls_drain_storage, syncer_idle_tick_calls_drain_storage}` (`#162`), `chain_bridge::tests::{insert_chain_calls_fatal_when_side_chain_rollback_cache_fails, insert_chain_calls_fatal_when_side_chain_restore_fails, insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain, protocol_manager_download_path_runs_live_stages_2_to_5}` (`#182`), `pipeline::tests::*` (`7` tests, `N69`), and `tests/bend_sync_reorg.rs::*` (`5` live Bend Suite #10 parity tests, `N70`).
- **`zenon-vm` (`199 -> 199`, `0` dropped):** 100% intact.

## 10. Phase 7 Complete Per-Test Audit: `crates/zenon-pillar/`, `crates/zenon-node/`, `crates/zenon-app/` & `crates/zenon-chain/` (`HEAD` `b0abdaf`)

Complete `#[test]` diff relative to Phase 6 `HEAD` (`b0abdaf`) across the 3 crates migrated in Phase 7 plus the `zenon-chain` additions it needed, cross-checked against `cargo test --locked -p <crate> --all-targets -- --list` (`zenon-pillar` `43`, `zenon-node` `501`, `zenon-app` `73`, `zenon-chain` `179` + `1` compiled only with `--features test-hooks`). Every file's `HEAD` count equals its frozen v1 count (§3), so this is the complete v1 -> v2 diff for these crates. Summary: **`0` accidentally dropped tests**, **`1` obsolete v1 test explicitly retired & replaced** (§10.1), **every adapted assertion listed below for Fable 5.2 xHigh sign-off** (§10.2), **`0` `#[ignore]`**, and **`+45` net new tests** (`752 -> 797` across the 4 crates, §10.3). All 61 `zenon-pillar` / `zenon-node` / `zenon-app` rows of §3 are now `PORTED_V2` (no `ACTIVE_V1` row remains in the ledger).

### 10.1 Retired v1 Test (`crates/zenon-node/src/zenon/legacy_db.rs`, Row `#71` — 1 Test)

| # | v1 File (`b0abdaf`) | Exact v1 Test Name | Status | Explicit `OBSOLETE` Rationale & Behavioral Replacement |
|---:|---|---|---|---|
| 1 | `crates/zenon-node/src/zenon/legacy_db.rs` | `test_fresh_and_fjall_dirs_pass` | `OBSOLETE` | v1 stored the ledger in `fjall`, so a `fjall` directory was the *valid* layout. v2 stores it in `zenon-store` (`nom/state.db`, `ARCHITECTURE_UPGRADE_PLAN.md` Phase 1/7) and cannot read v1 `fjall`, so `check_data_dir` must now refuse it before writing anything. Replaced by `test_fresh_and_v2_store_dirs_pass` (fresh and v2 directories pass) and `test_v1_fjall_data_dir_rejected_before_any_store_file_is_written` (a v1 `fjall` directory is refused and no store file is created); both mutation-bound in `scripts/mutations/p7.json` (`node_legacy_db_rejects_v1_fjall`, `node_legacy_db_current_names_manifest`) |

### 10.2 Phase 7 Changed Assertions (For Fable 5.2 xHigh Sign-Off)

Every test whose assertion statements differ from `HEAD` was audited assertion by assertion (a body diff restricted to `assert*!`/`matches!`/`expect_err`/`unwrap_err`/`is_err`/`is_ok` statements). Rows 1–3 are behavioural changes; the rest are API-surface adaptations that assert the same property through the v2 API (or a stronger one).

| # | Area / Tests | v1 Assertion (`b0abdaf`) | v2 Assertion (`PORTED_V2`) & Justification |
|---|---|---|---|
| 1 | `crates/zenon-node/tests/protocol_mock_tests.rs` — **C3 `UncommittedBody` anti-poisoning (5 tests)**: `test_insert_chain_tampered_copy_does_not_poison_the_genuine_branch` (block-signature mode), `test_insert_chain_pool_state_does_not_colour_a_remembered_verdict`, `test_add_account_blocks_refuses_stale_embedded_head_while_preserving_local_and_momentum_import` (steps 1–3), `test_insert_chain_far_embedded_patch_reuse_mislabeled_sibling_and_panic_recovery`, `test_insert_chain_far_embedded_oversized_patch_and_failure_receipt_retry_bounds` | go-zenon dev: a tampered copy whose failure lies in bytes **not** committed by `Momentum.Hash` (unhashed `AccountBlock` signature/public-key fields, a mislabeled sibling body, a non-empty momentum's `ChangesHash`) was rejected as `SideChainRejected` and *remembered*, so the retry failed with `ErrSideChainKnownInvalid` | Phase 6 approved C3 split (`ARCHITECTURE_UPGRADE_PLAN.md` §6.1; Bend Suite #10 `sync_reorg` alternate-valid-signature law; same disposition as `chain_bridge/tests.rs` §9.2): such a copy is `ProtocolError::UncommittedBody` — the serving peer is quarantined but the candidate key is **not** remembered (a forger cannot poison the genuine branch's hash), and the retry is re-verified. The tests now assert the rejected momentum's identity, the typed cause (`VerifierError::AbSignatureInvalid` / `MChangesHashInvalid` / `AbHashInvalid`), that it is not remembered, and that a later remembered verdict still refuses with `is_side_chain_known_invalid()` where the failure *is* in committed bytes. Changing them back would require changing `zenon-protocol` and Bend `sync_reorg` together |
| 2 | `protocol_mock_tests.rs::test_insert_chain_far_embedded_patch_reuse_mislabeled_sibling_and_panic_recovery` (VM panic step) | `err.to_string().contains(ERR_VM_RUN_PANIC)` string match on `"supervisor - VM panic"` | Typed `err.is_vm_run_panic()` (Go `errors.Is(err, constants.ErrVmRunPanic)`), plus `side_chain_rejected(&err).is_none()` (a VM panic never poisons, Bend `sync_reorg`) |
| 3 | `protocol_mock_tests.rs` — 30 further tests (`test_insert_chain_rejected_side_chain_is_refused_before_rollback_on_retry`, `..._pre_rollback_rejection_is_remembered_too`, `..._shape_refusal_*`, `..._batch_that_does_not_chain_is_blamed_on_what_is_at_fault`, `..._far_embedded_oversized_*` import-deferred step, every `get_frontier_*_store().identifier()` frontier check, …) | v1 `GoError`/`Sentinel` identity: `err.is(&ERR_SIDE_CHAIN_KNOWN_INVALID)`, `err.find::<SideChainRejected>()`, `err.is(&ERR_BATCH_REJECTED / _MISPLACED / _INCONCLUSIVE / ERR_IMPORT_DEFERRED)`; infallible `MomentumStore::identifier()` | Typed `ProtocolError` predicates (`is_side_chain_known_invalid()`, `side_chain_rejected()`, `is_batch_rejected()`, `is_batch_misplaced()`, `is_batch_inconclusive()`, `is_import_deferred()`) after Phase 6 deleted `GoError`/`Sentinel` (§9.1); `identifier().unwrap()` because v2 store reads are fallible; `BigInt` balance deltas -> `U256::checked_sub`. Same property, same polarity, in every case (`batch_that_does_not_chain`: the two v1 checks `find::<BatchRejected>().is_some()` + `is(&ERR_BATCH_REJECTED)` collapse into one `is_batch_rejected()`) |
| 4 | `crates/zenon-node/src/zenon/mock/zenon.rs` — `test_state_producer`, `test_producer_continues_after_failed_contract_insert`, `test_mock_zenon_has_no_arc_cycle_and_broadcaster_honors_hold_inserts_for` | Captured the global `tracing` subscriber output and grepped log lines (`"broadcasting own momentum"`, `"created autoreceive-block"`, `"failed to update contracts"`, `"unable to insert autoreceive block for contract"`, …); separate `chain`/`cache` temp dirs | Typed `MockNode` event log (`z.events()` -> `MockEvent::{MomentumInserted, AccountBlockInserted, AccountBlockRejected}`, read through the `momentum_heights` / `update_sends` / `contract_receives` views): asserts the exact produced momentum heights (`2..=10`), the exact contract-update order (`PILLAR`, `STAKE`, `SENTINEL`, `LIQUIDITY`), receive success/failure per contract, their ordering between momentums, the injected rejection reason, and that the other contracts still auto-receive after the pillar insert failure. Strictly stronger (exact sequences instead of substring presence) and free of process-global subscribers (parallel `cargo test` safe). Single store directory (`store_path`) instead of `chain`+`cache` |
| 5 | `crates/zenon-node/tests/chain_tests.rs` — `test_cache_rollback`, `test_cache_rollback_after_prune`, `test_chain_init_binds_spork_address`, `test_chain_init_rejects_corrupt_spork_address_record`, `test_chain_init_binds_existing_database_on_first_start`, `test_chain_init_fails_when_spork_address_binding_is_not_persisted`, the 4 `test_rollback_*` and 2 `test_account_pool_cached_*` tests | v1 rolled `NomState` and the separate cache DB back independently (`rollback_to` then `rollback_cache_to`, each re-applied by hand); `start_chain(chain_dir, cache_dir, …)`; spork metadata deleted with a raw `delete` | v2 `Chain` rolls `NomState` + coalesced `ChainCache` back atomically: `test_cache_rollback_after_prune` captures the branch (`capture_branch_above`) and re-inserts it (momentums + cache patches) instead of replaying two stores; `test_cache_rollback` now asserts the refused rollback past the 100-height window at frontier `200` leaves canonical state certain (`!is_canonical_state_uncertain()`), refuses `rollback_cache_to` too, and keeps both frontiers at `200` (strengthened); `start_chain(dir, …)` over one store; the v2 store has no metadata delete, so the "existing database without a binding" case creates the database without binding (`bind_spork_metadata = false`) and asserts `stored_spork_binding() == None` before / `Some(USER1)` after |
| 6 | `crates/zenon-node/tests/verifier_context_test.rs` — `test_account_block_verifier_embedded_address_does_not_call_get_momentum_store`, `..._embedded_sequencer_rejects_out_of_order_without_rollback`, `test_account_block_transaction_verifier_descendant_ma_mismatch_rejected_directly` (+2 bodies adapted) | `CountingChain` decorator `counting.calls() == 0` | `zenon-chain` `test-hooks` `ChainTestHooks::get_momentum_store_calls() == 0` on the concrete `Chain`, plus a positive control (`== 1` after one direct `get_momentum_store`) proving the counter binds |
| 7 | `crates/zenon-node/src/node/tests.rs` — `test_max_ws_connections_per_ip_refuses_excess`, `test_enable_ws_applies_per_ip_limit`, `test_http_admission_covers_gzip_close`, `test_http_admission_refusal_applies_cors`, `test_http_server_stop_*`, `test_unwind_start_does_not_deadlock`, `test_start_*_race`, `test_stop_*` (17 bodies) | `tokio_tungstenite::connect_async` -> `Error::Http(resp).status() == 429`; first streamed gzip chunk `len() == 10`; `axum` response headers | Minimal transport: `dial_ws_refused_status()` reads `WsError::Status(u16) == 429`; the gzip body is asserted whole (`> 18` bytes, RFC 1952 magic `1f 8b 08`, decompresses to the JSON reply) because the v2 writer does not stream a separate 10-byte header chunk (the v1 assertion pinned an `axum`/`tower-http` chunking detail, not protocol behaviour); CORS on the held response is read from the raw HTTP head over a real socket. The lifecycle tests serve a `probe` RPC API (`probe_apis()`, `probe.block`) on ephemeral ports to observe start/stop ordering over real HTTP; `test_unwind_start_does_not_deadlock` additionally asserts that the unwind tears the RPC server down; a WS bind that loses an ephemeral-port race to a parallel test is retried on a fresh port (test-harness robustness only, no assertion relaxed) |
| 8 | `crates/zenon-node/src/rpc/server/{tests,tests_go_parity,tests_go_parity_2,tests_parity,tests_phase6}.rs` (26 bodies) | `axum` `Body::from_stream` requests, `tokio_tungstenite::Message::Pong(_)` | Streaming-body admission tests write the request head and body fragments over a real `TcpStream` (the connection admits on the head, before the body) and read the raw response (`status == 503`, `connection: close`); `transport::ws::Message::Pong(p)` with the exact payload (`[1, 2]`, stronger); `serve_http(...).status` field access |
| 9 | `crates/zenon-node/src/zenon/legacy_db.rs` — `test_inspect_detects_leveldb_and_fjall_markers`, `test_go_leveldb_data_dir_rejected_before_any_fjall_file_is_written`, `test_each_store_subdir_is_checked`, `test_mixed_dir_warns_and_continues` | `StoreLayout { leveldb, fjall }`; `ZenonError::LegacyLevelDbDataDir`; "no fjall files may be created"; "both go-zenon LevelDB files and zenon-rs fjall files" | `StoreLayout { leveldb, fjall, v2 }` (adds the v2 marker case); one `ZenonError::LegacyDataDir` for both legacy formats; "no store files may be created"; warning text names the v2 store (`… next to the zenon-rs v2 store`) |
| 10 | `crates/zenon-node/src/zenon/zenon.rs` — `test_new_zenon_cache_open_failure_stops_nom`, `test_new_zenon_consensus_open_failure_stops_nom_and_cache` | Separate `nom`/`cache`/`consensus` databases: error mentions `cache` / `consensus`; both directories exist | One v2 store (`nom/`) holds chain, cache and consensus tables, so each injected failure targets that store and the error names the chain database (`open chain database`). `test_new_zenon_cache_open_failure_stops_nom` blocks the store directory with a regular file (`<DataDir>/nom`), which is left untouched, and a second engine opens cleanly once it is removed. `test_new_zenon_consensus_open_failure_stops_nom_and_cache` injects a **held lock, not a blocker file**: a first engine keeps the store open, the second construction fails without disturbing it, `nom/` still exists, and closing the first engine releases the lock so the store reopens cleanly |
| 11 | `crates/zenon-node/tests/bend_laws.rs` (`rollback_keeps_total` body; scenario generators) | `rand::rngs::StdRng::seed_from_u64` | Local `StdRng` shim over seeded `zenon_common::rand::WyRand` with the same `seed_from_u64` / `gen_range` call surface (`rand` evicted in Phase 7). All 10 `NODE_TESTS` + 8 `EXHAUSTIVE_TESTS`, their names and the trace contract are unchanged; random scenarios are still seeded and deterministic (different seed->stream mapping, so the generated random scenarios differ from v1's) |
| 12 | Numeric/API surface: `rpc/api/tests.rs` (8), `rpc/api/embedded/tests.rs` (17), `rpc/api_tests.rs` (3), `crates/zenon-pillar/src/tests/worker_updater_test.rs` (2), `content_selector_acknowledgement_test.rs` (1) | `BigInt`, `axum::http::StatusCode`, `w.price_update(..)` method, inline requirement assertion | `WireInt` / `I512` / `U256` (Phase 0 numeric types), `transport::http::StatusCode`, `price_update(&pool, &params, ..)` free function, `counted_detailed_momentums` / unreceived-scan `query` fixture helpers, and the acknowledgement requirement assertion moved into the shared fixture helper. Identical values and error expectations |

### 10.3 Net-New Phase 7 Tests (`+46` Added Minus `1` Retired = `+45` Net)

- **`zenon-pillar` (`34 -> 43`, `+9`, `0` dropped; `38` lib + `5` `bend_selector_rpc`):** `N72` (`5` live Bend Suite #11 tests), `tests::manager_gate_test::{test_slot_deadline_follows_protocol_clock, test_producer_event_queue_is_bounded_and_non_blocking, test_event_loop_runs_our_slot_and_stop_joins_it}` (`#139`), `tests::content_selector_acknowledgement_test::test_content_selector_acknowledgement_paths_match_canonical_filter` (`#134`).
- **`zenon-node` (`473 -> 501`, `+29` added / `-1` obsolete = `+28` net; `382` lib + `18` `bend_laws` + `3` `bend_selector_rpc` + `22` `chain_tests` + `69` `protocol_mock_tests` + `7` `verifier_context_test`):** `N73` (`2`), `N74`–`N79` (`18` transport tests), `N80` (`1`), `N81` (`3`), `zenon::legacy_db::tests::{test_fresh_and_v2_store_dirs_pass, test_v1_fjall_data_dir_rejected_before_any_store_file_is_written}` (`#71`), `zenon::mock::zenon::tests::{call_contract_records_the_producers_execution_receipt, spork_activation_listener_notifies_switcher_once_active}` (`#73`), `zenon::zenon::tests::return_error_fatal_policy_records_first_failure_and_halts` (`#72`).
- **`zenon-app` (`68 -> 73`, `+5`, `0` dropped; `64` lib/bin + `9` `cli_smoke`):** `N82` (`1`), `cli::tests::{only_the_znnd_binary_builds_nodes_that_exit_the_process, test_run_with_config_builds_a_node_with_the_controller_policy}` (`#8`), `libznn::tests::test_libznn_nodes_never_exit_the_host_process` (`#12`), `manager::tests::znnd_exits_with_status_2_and_every_other_constructor_returns_errors` (`#13`).
- **`zenon-chain` (`177 -> 180`, `+3`, `0` dropped):** `momentum_pool::tests::{rollback_past_cache_window_fails_before_popping, rollback_into_pruned_cache_inverses_fails_before_popping}` (atomic `NomState` + `ChainCache` rollback refuses past-window and pruned-inverse targets before popping anything; Go `TestCacheRollback`) and `N71` (`1`, `--features test-hooks` only).
- **Mutation binding:** `scripts/mutations/p7.json` (`35` mutations across `zenon-chain` rollback pre-checks, `ContentSelector` budgets/poisoning/tie-break, `ReceiptListener`, `PillarManager` gates, JSON-RPC batch caps, pillar ranking shared per frontier (was `ConsensusCache` cold start), `legacy_db`, spork-activation -> `SwitcherServer::notify_activation`, `NodeFatalPolicy`, `MockNode` receipts, `znnd`/`libznn` fatal policy and CLI/config/`genesishash` guards) — `35/35` caught.


### 10.4 P7 Review Iter 1 Fixes (`402c57b` -> Iter 2): `+29` Tests, `0` Dropped, `25` New Mutations

Fable 5.2 xHigh P7 Iter 1 raised 5 blocking findings and 3 cleanups; every fix is bound by new tests and by `scripts/mutations/p7.json` (`35 -> 60` mutations). No test was deleted, ignored or weakened.

- **`zenon-node` lib (`382 -> 410`, `+28`):**
  - *Finding 1 — absolute-form `Host` bypass:* `rpc::transport::http::tests::scheme_separator_outside_a_scheme_prefix_is_not_absolute_form`; `node::tests::test_p7_origin_form_query_scheme_separator_cannot_bypass_vhosts_over_tcp` (`/?x=://127.0.0.1/` + `Host: evil.example` -> `403`; `/?u=http://a/b` + `Host: localhost` -> `200` at `/`; `/?x=://127.0.0.1/` without `Host` -> `400`; mutation `node_rpc_uri_absolute_form_requires_scheme_prefix`).
  - *Finding 2 — gzip memory:* `rpc::transport::gzip::tests::{roundtrip_inputs_larger_than_the_window, hash_chain_tables_are_bounded_by_the_window}` (mutations `node_gzip_match_within_window`, `node_gzip_prev_table_window_sized`).
  - *Finding 3 — HTTP framing:* `rpc::transport::conn::tests::{unsupported_transfer_encodings_get_go_501, http10_ignores_transfer_encoding_and_uses_content_length, chunk_sizes_are_strict_ascii_hex}`; `node::tests::{test_p7_unsupported_transfer_encodings_are_501_over_tcp, test_p7_http10_transfer_encoding_is_ignored_for_content_length_over_tcp, test_p7_signed_or_space_prefixed_chunk_sizes_are_400_over_tcp}` (mutations `node_http_te_single_field_only`, `node_http_te_exact_chunked_value`, `node_http_te_ignored_on_http10`, `node_http_chunk_size_ascii_hex_only`, `node_http_chunk_size_no_leading_whitespace`).
  - *Finding 4 — limits & lifecycle:* `node::tests::{test_p7_ws_server_enforces_15_mib_message_limit_with_1009, test_p7_ws_server_counts_fragments_cumulatively_with_1009, test_p7_ws_server_rejects_rsv_bits_and_mid_fragment_data_frames_with_1002, test_p7_conflicting_content_lengths_are_400_over_tcp, test_p7_chunked_body_over_5_mib_is_413_over_tcp, test_p7_fatal_watcher_stops_return_error_node, test_p7_stop_order_producer_then_rpc_then_storage}`; `rpc::transport::ws::tests::{reserved_bits_are_protocol_errors, new_data_frame_mid_fragment_is_a_protocol_error, fragments_count_cumulatively_against_the_message_limit}`; `zenon::zenon::tests::start_fails_closed_when_an_unimplemented_spork_is_active_at_the_frontier`; `zenon::mock::zenon::tests::spork_listener_attached_at_start_fires_for_an_already_active_spork` (mutations `node_ws_server_message_limit_wired`, `node_ws_message_limit_is_15_mib`, `node_ws_fragments_cumulative_budget`, `node_ws_rsv_bits_rejected`, `node_ws_new_data_frame_mid_fragment_rejected`, `node_http_conflicting_content_length_400`, `node_http_chunked_overflow_413`, `node_fatal_watcher_stops_return_error_node`, `node_stop_producer_before_rpc`, `node_stop_rpc_before_storage_close`, `node_zenon_init_fails_closed_on_unimplemented_spork`, `node_spork_listener_checked_at_start`).
  - *Finding 5 — `stats.osInfo`:* `os_info::tests::{system_binaries_are_absolute_paths, sample_cache_is_single_flight_and_ttl_bounded}`; `rpc::api_tests::test_stats_os_info_batch_shares_cached_samples` (200-call batch: populated fields, at most one `memoryFree` sample per started TTL window) (mutations `node_os_info_memory_free_ttl_single_flight`, `node_os_info_absolute_sysctl_path`).
  - *Cleanups:* `rpc::transport::conn::tests::{resumable_head_scan_matches_full_scan_at_every_split, head_delivered_in_16_byte_reads_parses_in_linear_time}` (O(N) head scan); `rpc::server::tests::test_batch_yields_to_other_tasks_between_inline_items` (mutation `node_rpc_batch_yields_between_items`).
- **`zenon-pillar` lib (`38 -> 39`, `+1`):** `tests::manager_gate_test::test_slot_deadline_and_loop_cancel_force_stop_the_producer_task` (`supervise_slot` force-stops a never-ending producer task at the slot deadline and on event-loop cancel; mutations `pillar_slot_deadline_force_stops_producer`, `pillar_loop_cancel_force_stops_producer`).
- **Changed assertions (`1`, strengthened):** `os_info::tests::live_host_info_is_populated_on_supported_platforms` now reads the host facts through the async cached API (`host_info_async`, `memory_free`) and additionally asserts the cached CPU count and a non-empty `platform_version` on Linux/macOS; the v1-style sync `memory_info()` it called no longer exists (the sync per-call query was the Finding 5 defect).
- **Mutation binding:** `scripts/mutations/p7.json` now holds `60` mutations (`35` Phase 7 + `25` Iter 1) — `60/60` caught.


## 11. Phase 8 Wave A Complete Per-Test Audit: `crates/zenon-p2p/`, `crates/zenon-protocol/`, `crates/zenon-node/`, `crates/zenon-pillar/` (`HEAD` `8e689e3`)

Wave A closes every Fable P6/P7 non-blocking carry-over, cuts `SwitcherServer` over to P2P-A (`crate::modern::backend::ModernBackend` on `crate::modern::ModernServer`) as the sole post-`Libp2pSpork` backend, and deletes `crates/zenon-p2p/src/libp2p/` plus the `libp2p` / `libp2p-stream` dependencies. Test-attribute totals (`#[test]` + `#[tokio::test]`, `HEAD` -> Wave A): `zenon-p2p` `157 -> 180` (`+27` added, `-4` obsolete), `zenon-protocol` `236 -> 239` (`+3`), `zenon-node` `529 -> 542` (`+13`), `zenon-pillar` `44 -> 45` (`+1`), `zenon-chain` `180 -> 180`. No test was ignored; the changed assertions are listed in §11.3.

### 11.1 Retired `rust-libp2p` Reference Tests (Row `N67` — 4 Tests) and Their Replacements

| Retired test (`crates/zenon-p2p/tests/p2p_a_interop.rs`) | Verdict | Behavioural replacement |
|---|---|---|
| `p2p_a_dials_rust_libp2p_secp256k1` | `OBSOLETE (rust-libp2p evicted per §7.2)` | `p2p_a_secp256k1_dials_p2p_a_secp256k1`, `p2p_a_ed25519_dials_p2p_a_secp256k1` (P2P-A <-> P2P-A, every identity pairing, both directions: Noise XX, identify both ways + identify-on-connect Kademlia gating, ping, `FIND_NODE` against a live seeded node, `512 KiB` RLP `/znn/eth/1` round trip) |
| `p2p_a_dials_rust_libp2p_ed25519` | `OBSOLETE (rust-libp2p evicted per §7.2)` | `p2p_a_ed25519_dials_p2p_a_ed25519` |
| `rust_libp2p_dials_p2p_a_secp256k1` | `OBSOLETE (rust-libp2p evicted per §7.2)` | `p2p_a_secp256k1_dials_p2p_a_ed25519` |
| `rust_libp2p_dials_p2p_a_ed25519` | `OBSOLETE (rust-libp2p evicted per §7.2)` | `zenon_backends_exchange_all_9_oracle_messages_both_directions` (two `ModernBackend`s exchange all 9 Go-oracle eth/61 messages — `StatusMsg` ... `NewBlockMsg` — both ways with the secp256k1 Zenon handshake) |

**Pre-eviction live 3-way interop sign-off** (run on the Wave A tree before `src/libp2p/` was deleted; not kept in-tree because it needs the evicted crate or a Go toolchain): in-process `P2P-A <-> rust-libp2p` (the 4 tests above plus 2 Zenon-level tests, `ModernBackend` <-> `Libp2pServer` exchanging all 9 oracle messages in each dial direction: 6/6 passed), live `P2P-A <-> go-zenon` (real `go-libp2p v0.33.2` / `go-libp2p-kad-dht v0.25.2` / `go-yamux v4.0.1` from the pinned checkout, Go `go1.27.1`: go-zenon `p2p/libp2p.Server` <-> `ModernBackend` all 9 oracle messages in both dial directions, and a raw go-libp2p host <-> `ModernServer` for secp256k1 AND Ed25519 identities in both directions covering Noise XX, Yamux, `/ipfs/id/1.0.0`, `/ipfs/ping/1.0.0`, `/znn/kad/1.0.0` `FIND_NODE` and a `512 KiB` `/znn/eth/1` echo: 6/6 passed), and live `rust-libp2p <-> go-zenon` (`Libp2pServer` <-> go-zenon `p2p/libp2p.Server`, all 9 oracle messages: passed).

### 11.2 Ported `src/libp2p/` Module Tests (Rows `#125`–`#130` — 31 Tests, 0 Dropped)

All 31 tests moved with their names to `crates/zenon-p2p/src/modern/backend/{bootstrap,identity,peer,peerdb,stream_rw}.rs` and `crates/zenon-p2p/src/modern/backend/server/tests.rs` (`modern::backend::*`). The swarm-specific pieces were re-expressed on P2P-A: `pending_handshake_cap_per_peer` and `conn_mgr_trims_unadopted_while_adopted_peer_survives` drive raw P2P-A `ModernServer` clients instead of raw `rust-libp2p` swarms; `stop_waits_for_in_flight_dht_refresh_before_closing_dht` proves the transport is still alive while `discovery_wg` drains with a real P2P-A dial (previously a `ListKadPeers` swarm command); the oracle test `libp2p_live_loopback_all_9_oracle_messages` (`tests/oracle_parity.rs`) now runs two `ModernBackend`s.

### 11.3 Changed Assertions (For Fable 5.2 xHigh Sign-Off)

| # | Test | Before | After / rationale |
|---|---|---|---|
| 1 | `crates/zenon-node/src/node/tests.rs` — `test_p7_fatal_watcher_stops_return_error_node`, `test_p7_stop_order_producer_then_rpc_then_storage` | RPC up/down judged by a bare `TcpStream::connect` | Judged by a full `probe.ping` HTTP round trip (`200` + `"pong"`); a connect can succeed against a just-stopped listener's backlog (2–9 % flake rate under 12 parallel processes) |
| 2 | `crates/zenon-node/src/os_info.rs` — `live_host_info_is_populated_on_supported_platforms` | `platform_version` non-empty on Linux and macOS | Non-empty exactly when expected: always on macOS, and on Linux iff `/etc/os-release` has `VERSION_ID` (Arch Linux omits it; gopsutil reports `""`). The check is an equality, so an unexpected value either way still fails |
| 3 | `crates/zenon-p2p/src/modern/backend/server/tests.rs` — `stop_waits_for_in_flight_dht_refresh_before_closing_dht` | Swarm alive = `ListKadPeers` command answered | Transport alive = a fresh P2P-A dial (Noise + Yamux + identify) succeeds while `stop` waits on `discovery_wg` (stronger) |

*(Note: `crates/zenon-node/src/rpc/server/tests_phase6.rs::test_http_batch_stops_when_client_is_gone` was restored to an ordinary `drop(client)` TCP `FIN` matching Go `net/http` via the `ClientCancel` request extension, so it is no longer a changed assertion. Iter-2/3 B1/B2/N1/R1/R2 review fixes also added 5 new `zenon-p2p` tests: `modern::protocols::tests::{kad_decode_and_upsert_cap_peers_and_addrs, identify_and_kad_decode_cap_addr_bytes_and_protocol_count}`, `modern::tests::admit_session_emits_connected_before_eviction_close_and_disconnected`, and `modern::backend::server::tests::{refresh_kad_does_not_retain_unconnected_peers_in_identified_addrs, late_identified_after_disconnected_does_not_leak_identified_addrs}`, bringing `zenon-p2p` to `185` tests, workspace total to `2,044` + `1` doctest, and `scripts/mutations/p8.json` to `48` mutations.)*

### 11.4 Net-New Wave A Tests (`+44` Added Minus `4` Obsolete = `+40` Net)

- **`zenon-p2p` (`+27` / `-4`):** `tests/oracle_parity.rs::{p2p_a_noise_handshake_payload_matches_go_libp2p, p2p_a_kademlia_messages_match_go_libp2p_kad_dht, p2p_a_identify_protobuf_matches_go_libp2p}` against the new `testdata/vectors/p2p.json` `libp2p_wire` section (generated by `tools/go-oracle` with the real go-libp2p v0.33.2 / go-libp2p-kad-dht v0.25.2 that go-zenon links, from an overlay file in go-zenon's `p2p/libp2p` package; each Noise payload is proven by completing a real go-libp2p Noise XX handshake at generation time; the other 12 vector files regenerate byte-identically); `modern::multiaddr::tests::{base58_matches_bitcoin_vectors, peer_id_text_roundtrip_and_known_secp256k1_prefix, multiaddr_text_and_binary_roundtrip}`; `modern::yamux::tests::{yamux_open_stream_rechecks_go_away_and_closed_after_reserve, yamux_outbound_stream_cap_is_256, yamux_send_window_is_restored_when_write_parks, yamux_half_closed_stalled_remote_ends_session, yamux_window_grant_is_lossless_when_control_queue_full, yamux_drop_outside_runtime_defers_fin_without_panic}` (P6 carry-overs); `modern::tests::{inbound_max_peers_refuses_extra_peer, dial_enforces_max_peers_and_closes_displaced_session, inbound_per_ip_cap_drops_excess_concurrent_handshakes, kademlia_table_is_capped_at_256_and_find_node_returns_k, accept_loop_survives_transient_accept_errors, eth_stream_allocates_progressively_from_64kib_to_10mib, yamux_close_flushes_go_away, half_closed_peer_session_is_closed_cleanly}` (P6 carry-overs; `modern_server_full_loopback_secp256k1_and_ed25519` moved from the inline module to `modern/tests.rs` under the same path); `modern::backend::stream_rw::tests::reset_over_yamux_sends_rst_not_fin`; `switcher::server::tests::real_switchers_cut_over_from_devp2p_to_p2p_a_and_relay_messages` (two real switchers peer over DevP2P/RLPx, swap atomically to P2P-A on the same ports, reconnect, relay); `tests/p2p_a_interop.rs` 5 tests (§11.1).
- **`zenon-protocol` (`+3`):** `pipeline::tests::{stage2_preverify_batch_chunks_large_batches_without_deadlock, stage2_worker_panic_is_contained_and_batch_completes_in_order}`; `tests::handler_lifecycle_test::syncer_idle_tick_skips_drain_while_synchronising`.
- **`zenon-node` (`+13`):** `os_info::tests::{os_release_without_version_id_yields_empty_version, samplers_never_run_on_a_tokio_worker_thread, cancelled_callers_never_lose_the_sample_or_refresh_twice}`; `rpc::transport::conn::tests::{chunk_data_must_be_followed_by_crlf, zero_padded_chunk_sizes_are_capped_at_16_digits, chunked_requests_drop_content_length_before_the_handler, duplicate_content_length_fields_must_match_textually, read_head_finds_terminators_split_across_reads, half_closed_client_still_receives_the_full_response}`; `rpc::transport::http::tests::absolute_form_userinfo_and_fragment_bytes`; `node::tests::{test_p8_request_target_and_framing_match_go_net_http, test_p8_half_closed_clients_get_complete_single_and_batch_responses}`; `zenon::zenon::tests::start_attaches_and_stop_detaches_the_spork_activation_listener`.
- **`zenon-pillar` (`+1`):** `tests::manager_gate_test::test_process_supervised_ends_slot_at_deadline_and_on_event_loop_cancel`.
- **Mutation binding:** new `scripts/mutations/p8a.json` (`32` mutations, one per Wave A fix); `p6.json` `p2p_a_yamux_drop_fin_spawns_when_full` and `p7.json` `node_http_conflicting_content_length_400` re-anchored to the rewritten code with the same target tests. Three `p6.json` mutations bound only by the retired `rust-libp2p` reference tests were re-targeted: `p2p_a_noise_static_key_sig_prefix` -> `oracle_parity::p2p_a_noise_handshake_payload_matches_go_libp2p`, `p2p_a_kad_find_node_msg_type` -> `oracle_parity::p2p_a_kademlia_messages_match_go_libp2p_kad_dht` (P2P-A <-> P2P-A is symmetric, so these two need the go-libp2p golden vectors), and `p2p_a_yamux_stream_id_parity` -> `modern::yamux::tests::yamux_outbound_stream_cap_is_256` (asserts odd sequential client stream IDs).


## 12. Phase 8 Wave B1 Complete Per-Test Audit: `bend-faults` Removal & 48 Transient Source-Overlay Faults (On Wave A, `HEAD` `8e689e3`)

Wave B1 deletes `crates/zenon-vm/src/bend_faults.rs`, the `bend-faults` Cargo feature of `zenon-vm` and `zenon-node`, every `bend_faults::is_fault_armed` branch in `zenon-vm` (the remaining production code is exactly the former unarmed path), `zenon_node::BEND_FAULTS_COMPILED_IN`, and `zenon-app`'s `ensure_no_fault_injection_hooks`; `grep -rn "bend-faults\|bend_faults\|BEND_FAULTS" crates/` is empty. The 21 former hooks and 27 new faults are transient source-overlay mutations in `test/bend/node_faults.py` (`docs/BEND_LAWS.md` §4). Test-attribute totals (`#[test]` + `#[tokio::test]`): `zenon-vm` `199` attributes (`195` default build / `198` `--features bend-faults`) -> **`194`** (one build: `-7` retired attributes, `+2` default-build ports of the two verifier tests' unarmed halves), `zenon-app` `73 -> 72` (`-1` retired); every other crate is unchanged from Wave A. No test was ignored and no assertion was weakened.

### 12.1 Retired `bend-faults`-Only Tests (8: 7 in `zenon-vm`, 1 in `zenon-app`) and Their Replacements

| Retired test | Build | Verdict | Behavioural replacement |
|---|---|---|---|
| `zenon-vm` `bend_faults::tests::fault_catalog_has_21_unique_names` | default | `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | `node_faults.py --check` (run by `test.yml` and `run.sh` Step 5): `48` unique names, the per-suite counts, and every anchor present exactly once in the working tree |
| `zenon-vm` `bend_faults::tests::compiled_in_tracks_the_feature` | default | `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | There is no feature left to track; `test.yml` fails if `crates/**` mention `bend-faults`/`bend_faults`/`BEND_FAULTS` again |
| `zenon-vm` `bend_faults::tests::disabled_feature_never_arms` | default | `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | `node_faults.py` clean-mirror baseline: every target test must pass with nothing appended to `$ZENON_OVERLAY_ARMED_FILE` and no `bend-fault-armed:` line |
| `zenon-vm` `bend_faults::tests::enabled_feature_records_and_drains_cleanly` | `--features bend-faults` | `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | Every overlay fault must append exactly its own `bend-fault-armed: <name>` marker (another fault's marker is `ERROR`, none is `STALE`); `bend_laws`' `ArmedMarkerGuard` copies the markers onto the failing test's stdout once per fault |
| `zenon-vm` `embedded::implementation::group_b::tests::bend_fault_hooks_when_env_armed` | `--features bend-faults` | `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | Its 11 armed cases are overlay faults checked end-to-end against the Bend models: `htlc-unlock-keeps-entry`, `htlc-expired-unlock-succeeds`, `htlc-reclaim-before-expiry`, `htlc-reclaim-by-anyone`, `ptlc-unlock-keeps-entry`, `stake-cancel-keeps-amount`, `stake-cancel-twice-after-spork`, `fusion-cancel-keeps-entry`, `plasma-cancel-keeps-fused`, `rewards-revoked-earns`, `rewards-undelegate-keeps-del` |
| `zenon-vm` `verifier::account_block::tests::bend_fault_no_received_check_bypasses_duplicate_receive` | `--features bend-faults` | Unarmed half `PORTED -> verifier::account_block::tests::duplicate_receive_is_rejected_as_already_received` (default build; mutation `p8b_verifier_already_received_guard`); armed half `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | Overlay fault `no-received-check` (`ledger_model_matches_node`, upstream `double-receive` tuple) |
| `zenon-vm` `verifier::account_block::tests::bend_fault_no_recipient_rule_bypasses_receiver_mismatch` | `--features bend-faults` | Unarmed half `PORTED -> verifier::account_block::tests::receive_by_another_account_is_rejected_as_receiver_mismatch` (default build, both the chain-100 and mainnet-past-gate cases; mutation `p8b_verifier_receiver_mismatch_guard`); armed half `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | Overlay fault `no-recipient-rule` (`ledger_model_matches_node`, upstream `two-receivers` tuple) |
| `zenon-app` `manager::tests::fault_injection_hooks_refuse_to_build_a_node` | default | `OBSOLETE (bend-faults removed from production crates per §8.2; replaced by 48 transient source-overlay faults in test/bend/node_faults.py)` | No binary can link fault hooks any more (`--features bend-faults` is a Cargo error); the `test.yml` grep keeps hooks out of `crates/**` |

### 12.2 Changed Test Code (No Assertion Changes)

- `crates/zenon-node/tests/bend_laws.rs`: `BendFaultGuard` (drained `zenon_vm::bend_faults::take_armed_faults()` under `#[cfg(feature = "bend-faults")]`) is replaced by `ArmedMarkerGuard`, which copies the `bend-fault-armed:` lines appended to `$ZENON_OVERLAY_ARMED_FILE` during the test onto stdout on the main test thread. All 10 `NODE_TESTS` and 8 `EXHAUSTIVE_TESTS` keep their names, scenarios and assertions; without `ZENON_OVERLAY_ARMED_FILE` (every normal run) the guard prints nothing.

### 12.3 Source-Overlay Fault Coverage (48 = 21 Former Hooks + 27 New)

All 21 former `bend-faults` hooks became overlay faults with their exact `(scenario, node, model[, check])` tuples. The 27 new faults extend Step 5 to every suite, each pinned to the exact failure text of a real faulted run of its layer-local runner: `arith_abi` 4 (`abi-alias-budget-disabled`, `abi-trailing-bytes-accepted`, `floor-div-uses-trunc`, `bech32-pad-drops-last-group`), `storage_overlay` 5 (`overlay-rollback-untouched-becomes-deleted`, `hot-cache-accepts-stale-prefetch`, `overlay-changes-unsorted`, `rollback-patch-omits-delete`, `snapshot-range-includes-upper-bound`), `pool_recency` 3, `elections_index` 4, `rewards` +2 (`sentinel-exact-90-uptime-earns`, `pillar-reward-ignores-missed-slots`), `bridge_swap` 2, `sync_reorg` 4, `selector_rpc` 3. Per suite: `arith_abi` 4, `storage_overlay` 5, `plasma` 4, `pool_recency` 3, `elections_index` 4, `ledger` 3, `rewards` 6, `escrow` 10, `bridge_swap` 2, `sync_reorg` 4, `selector_rpc` 3.

### 12.4 Verified Workspace Test Counts (`BEND_MODE=native cargo test --locked --workspace --all-targets`)

`2,035` passed, `0` failed, `0` ignored in `58` test binaries, plus `1` doctest (`cargo test --locked --workspace --doc`):

| Crate | Tests | Binaries | | Crate | Tests | Binaries |
|---|---:|---:|---|---|---:|---:|
| `zenon-testkit` | `12` | `1` | | `zenon-chain` | `180` | `3` |
| `zenon-common` | `154` | `3` | | `zenon-consensus` | `73` | `6` |
| `zenon-abi` | `52` | `3` | | `zenon-vm` | `194` | `6` |
| `zenon-store` | `94` | `5` | | `zenon-genesis` | `42` | `3` |
| `zenon-nom` | `59` | `4` | | `zenon-protocol` | `239` | `2` |
| `zenon-wallet` | `50` | `2` | | `zenon-pillar` | `45` | `2` |
| `zenon-p2p` | `180` | `3` | | `zenon-node` | `542` | `7` |
| `zenon-pow` | `47` | `3` | | `zenon-app` | `72` | `5` |

- **Mutation binding:** `scripts/mutations/p8a.json` is consolidated into `scripts/mutations/p8.json` (`34` mutations: the `32` Wave A mutations unchanged plus `p8b_verifier_already_received_guard` and `p8b_verifier_receiver_mismatch_guard`, which bind the two default-build verifier tests above). `p4.json` `verifier_momentum_dp_valid_price_enforced` is re-anchored to the hook-free `if !plasma.valid_price(&priced) {` with the same target test.

## 13. Phase 8 Wave B2 Per-Test Audit: Release Gates 3–5 (On Waves A + B1, `HEAD` `8e689e3`)

Wave B2 ran the release gates (`docs/BASELINE_MANIFEST.md` §8) and fixed what they found. No test was deleted, ignored or weakened, and no existing assertion changed.

### 13.1 Net-New Tests (`+4`, `0` Retired)

| Test | Crate / file | What it binds | Mutations (`scripts/mutations/p8.json`) |
|---|---|---|---|
| `height_log::tests::first_momentum_is_read_once_per_reorg_epoch` | `zenon-store` `src/height_log.rs` | `RS-27`: height 1's momentum is read from the `HeightLog` once until a rollback removes it (section 23.1); a reorg that replaces height 1 never serves the old bytes to a new pin, `close` still revokes | `p8c_height_log_first_momentum_cache_disabled`, `p8c_height_log_first_momentum_ignores_epoch` |
| `momentum::ledger_store::tests::get_momentum_before_time_reads_but_never_decodes_the_genesis_entry` | `zenon-chain` `src/momentum/ledger_store.rs` | `RS-27`: `get_momentum_before_time` answers height 1 with the configured genesis but still reads the stored entry (fail-closed probe); every answer equals a direct lookup | `p8c_momentum_before_time_decodes_genesis`, `p8c_momentum_before_time_skips_genesis_probe` |
| `consensus_1_delegation_before_the_epoch_moves_the_whole_weight` | `zenon-node` `tests/pillar_epoch_parity.rs` (new, row `N83`) | Port of go-zenon `TestConsensus_1`: every `PillarEpochHistory` `(produced, expected, weight)` tuple plus the uncollected pillar rewards of all 8 genesis accounts, values taken from go-zenon `175f3056` | — |
| `consensus_2_mid_epoch_delegation_is_averaged_over_election_ticks` | `zenon-node` `tests/pillar_epoch_parity.rs` | Port of go-zenon `TestConsensus_2`: a mid-epoch delegation is averaged over the epoch's election ticks (`1.7e12 / 0.6e12`), and the backers' reward split matches go-zenon exactly | `p8c_epoch_delegations_end_of_epoch_snapshot` |

### 13.2 Changed Test Code (No Assertion Changes)

- `crates/zenon-node/examples/mixed_testnet_fuzzer/phases_contracts.rs` (`KEEP & EXTEND` harness): `wait_contract_settle` now waits until the send's paired contract receive is confirmed on both nodes instead of assuming it lands in `conf_h + 1`. A go-zenon producer creates embedded autoreceives only after its own momentum, and a node that sees such a block before the momentum it acknowledges drops it and re-creates it one slot later. That aborted a Phase 3 run with a false "insufficient balance" on the Token step.
- `crates/zenon-protocol/src/downloader/tests/session_end_test.rs`: doc comment only (stale `parking_lot` mention).

### 13.3 Verified Workspace Test Counts

`BEND_MODE=native cargo test --locked --workspace --all-targets`: `2,044` passed, `0` failed, `0` ignored in `59` test binaries (Wave B2 `+4`: `zenon-chain` `181` / `3`, `zenon-store` `95` / `5`, `zenon-node` `544` / `8`; plus Iter 2/3 B1/B2/N1/R1/R2 `+5` in `zenon-p2p` `185` / `3`), plus `1` doctest (`cargo test --locked --workspace --doc`).

- **Mutation binding:** `scripts/mutations/p8.json` grows from `34` to `48` mutations (`316/316` across all 13 specs). Because Wave B2 changed `zenon-store` and `zenon-chain` (and mutates `zenon-consensus`), `p1a`, `p1b`, `p1c`, `p2a`, `p2b` and `p3` were re-run as well (results in `docs/BASELINE_MANIFEST.md` §8).

## 14. go-zenon-v1 Consensus Hardening Per-Test Audit (`feat/consensus-hardening-dp-spork`)

The reference is go-zenon-v1 `dev` (`5bc3368`). No test was deleted or ignored. The tests in 14.1 pinned go-zenon behaviour that go-zenon-v1 does not have.

### 14.1 Changed Assertions

| Test | Before | Now |
|---|---|---|
| `dp.rs` `next_resource_price_panics_on_zero_target` -> `next_resource_price_keeps_price_on_zero_target` | `should_panic` (division by zero) | Both prices are returned unchanged |
| `dp.rs` `next_resource_price_panics_on_zero_denominator` -> `next_resource_price_keeps_price_on_zero_denominator` | `should_panic` | Both prices are returned unchanged |
| `dp.rs` `compute_base_plasma_panics_on_zero_prices` -> `compute_base_plasma_is_all_work_on_zero_prices` | `should_panic` | `(0, base)` |
| `dp.rs` `compute_base_plasma_panics_on_sub_unit_difficulty_with_zero_work_price` -> `compute_base_plasma_is_all_work_on_sub_unit_difficulty_with_zero_work_price` | `should_panic` | `(0, base)` |
| `dp.rs` 129-bit boundary case | An upward step past `u64::MAX` wraps | It saturates at `u64::MAX` |
| `dp.rs` `prop_next_resource_price_floor_div_and_bend_parity` | Upward steps checked against the model only up to `u64::MAX / 4` | Checked over the full `u64` range (stronger) |
| `verifier/momentum.rs` `momentum_timestamp_and_static_checks` | A timestamp near or past `i64::MAX` is accepted through Go `time.Time` wraparound; the cached `timestamp` decides, with nanoseconds | Unsigned whole seconds of `timestamp_unix`; such a timestamp is in the future |
| `tests/bend_bridge_swap.rs` `bend_bridge_swap_d4_wrap_unwrap_revoke_redeem_parity` | Redeem cases run under the spork, including one where the current pair is not redeemable | Every case runs with and without the spork. That one case is compared with the model only without it; under the spork both attempts must be refused (go-zenon-v1 #154). The model has no spork gate |
| `group_b/ptlc.rs` BIP-340 witness tests | One challenge rule | Same assertions under both challenge rules (go-zenon-v1 #163) |
| `verifier/momentum.rs` `content_byte_bound_exact_and_over` | `MContentTooBig`, with the plasma counted before execution | The same bound without base and total plasma, blamed on the served body; with them it is `executed_content_bound` |
| `verifier/momentum.rs` `dp_verdicts_classification`, `content_forged_base_plasma_and_immutability_and_bounds`; `protocol_mock_tests.rs` `content_blocks` (6 tests) | Blocks acknowledge no momentum, and some carry made-up hashes | Same verdicts for blocks that acknowledge a canonical momentum and carry their own hash, because go-zenon-v1 checks both first |
| `protocol_mock_tests.rs` `test_insert_chain_refuses_stray_contract_send_before_applying_blocks` | The stray send has height 1 | It extends the account's chain. At a user address contiguity is checked first, as in go-zenon-v1; the verdict is unchanged |

### 14.2 Net-New Tests (`+36`, `0` Retired)

| Test | What it binds |
|---|---|
| `hardening_vector_tests.rs` (`N84`, 14 tests) | go-zenon-v1 #151, #154, #155, #156, #160, #161, #162, #163, #165, the token balance errors, and the sites go-zenon-v1 leaves wrapping |
| `go_v1_dynamic_plasma.rs` (`N85`, 2 tests) | go-zenon-v1 #159 |
| `group_b/ptlc.rs` `bip340_challenge_rule_follows_dynamic_plasma_spork` | The spork selects the BIP-340 challenge rule |
| `vm.rs` `embedded_call_emitting_too_many_sends_is_rolled_back` | 10,000 sends succeed, 10,001 roll back with a refund |
| `verifier/account_block.rs` `contract_receive_descendant_errors_match_go_zenon_v1` | Error of 19 malformed descendant lists, below and at the rule height, as printed by the go-zenon-v1 verifier |
| `tests/oracle_parity.rs` `remove_token_pair_zero_token_standard_send_rule_is_spork_gated`, `bridge_signature_length_is_rechecked_in_the_activation_momentum` | Send-side rules, and a receive in the activation momentum of a send accepted before it |
| `chain_bridge/tests.rs` `account_block_commitments_match_go_zenon_v1` | Verdict of 15 block lists, below and at the rule height, as printed by go-zenon-v1 `verifyDetailedAccountBlockCommitments` |
| `protocol_mock_tests.rs` `test_insert_chain_refuses_stray_contract_send_before_applying_blocks` | A stray `ContractSend` is refused before any block runs, quarantines the peer and is not remembered |
| `verifier/account_block.rs` `descendants_of_a_user_send_link_as_in_go_zenon_v1` | A block links through its first descendant only, as go-zenon-v1 `Previous()` does |
| `verifier/momentum.rs` `contiguity_matches_go_zenon_v1` | Verdict of 41 block lists, on both sides of the rule height, as printed by go-zenon-v1 `verifyPerAddressContiguity` |
| `verifier/momentum.rs` `content_verdicts_match_go_zenon_v1` | Verdict of 17 bodies, as printed by go-zenon-v1 `verifyMomentumContent`; this fixes the order of the checks |
| `verifier/momentum.rs` `content_mismatch_is_blamed_on_the_body`, `version_1_prices_are_blamed_on_the_body`, `body_tampered_looks_at_hashes_and_key_sizes` | Which verdicts go-zenon-v1 blames on the served body |
| `verifier/errors.rs` `uncommitted_body_error_keeps_its_cause`; `sidechain_rejection.rs` `verdicts_on_an_uncommitted_body_are_not_remembered`; `protocol_mock_tests.rs` `test_insert_chain_altered_descendant_under_its_hash_is_an_uncommitted_body` | A verdict on bytes no hash covers quarantines the peer and is not remembered |
| `supervisor.rs` `apply_verified_momentum_bounds_executed_blocks` | The byte bound is checked again on the executed blocks from version 2 |
| `protocol_mock_tests.rs` `test_insert_chain_refuses_height_conflict_before_rebuilding_a_far_receive` | A height conflict is refused before a contract receive is rebuilt, so the same receive from an honest peer still imports |
| `protocol_mock_tests.rs` `test_insert_chain_side_chain_head_with_user_send_descendant_is_rejected_before_rollback` | Descendants on a user block at the head of a side chain are refused without a rollback |
| `dp.rs` `work_price_can_saturate_with_accepted_parameters` | Parameters `SetVariables` accepts can take the work price to `u64::MAX` |

## 15. go-zenon-v1 Discovery and Legacy Server Port: Net-New Test Files (`zenon-p2p`)

The UDP v4 discovery now follows go-zenon-v1 `internal/p2p/legacy/{discv4,nodedb}.go`. Rows 114–117 record what happened to the existing tests; the files below are new.

| File | Tests | What it binds |
|---|---|---|
| `src/ip_group.rs` | 5 | #133: origin groups of 6to4 and Teredo addresses, exact prefix limits, other IPv6 forms unchanged |
| `src/discover/relay.rs` | 4 | #109: which relayed records are kept, by sender trust, destination scope and attached networks |
| `src/discover/networks.rs` | 3 | #109: the networks of a real Linux `fib_trie` (expectation from go-zenon-v1 on the same host), routes without an address, the cache |
| `src/discover/throttle.rs` | 4 | The FINDNODE budget, the probe deduplication and the signed TCP claims, with the bound of each map |
| `src/discover/bucket.rs` | 5 | #110: replacement order and bound, probe target, promotion |
| `src/discover/table/tests.rs` | 38 | Bonds, PING/PONG/FINDNODE/NEIGHBORS handling and shutdown on a scripted socket and clock (#109, #111, D1); includes the tests moved from `udp.rs` |
| `src/discover/table/tests/buckets.rs` | 15 | #110: the tail probe of a full bucket and its slots |
| `src/discover/table/tests/lookup.rs` | 5 | D2: 3 rounds of 3 queries, seeds |
| `src/legacy/dial.rs` | 3 | Wanted peers, back-off, the bound on remembered failures |
| `src/legacy/server/tests/dialing.rs` | 9 | Seeds, stored nodes and back-off of the dial loop, outbound bound, prompt stop |
| `src/legacy/admission.rs` | 3 | #108: what counts as one origin, its share of the slots; slots kept for outbound peers |
| `src/legacy/server/tests/admission.rs` | 9 | #108: idle and slow clients, the queue, stop; accept errors; the bounds on inbound peers |
| `src/legacy/server/tests/listening.rs` | 7 | The ports we name in the hello, in PINGs and in our record; a taken UDP port; a wildcard address; a lookup that finds more peers; a store that does not open; the defaults of empty settings |
| `src/legacy/recent.rs` | 2 | #120: how long a former peer is remembered, and how many are |
| `src/legacy/server/tests/known_nodes.rs` | 4 | #120: whom the server names for its successor, in which order and with which port |
| `src/switcher/server/tests/cutover.rs` | 10 | #120: nodes without bootstrap peers find each other again after the switch, also at an address newer than the configured one and when the new backend does not start at once; configured seeders are dialed by a start after the switch; only configured nodes are exempt from the bound on inbound peers per origin; an invalid entry of the configuration is logged once, by the server it is meant for; a hint is dropped if its addresses are configured; a mapped address is an IPv4 address. Ports of `TestSwitcherTwoNodeAutoReconnectAcrossSporkWithEmptyBootstrapPeers`, `TestSwitcherCutoverReachesMovedSeederViaLiveHint`, `TestBuildCutoverBootstrapPeersInboundOutboundAndSeeders` and `TestSwitcherCutoverMigratedLegacyPeersDialedButOriginCapped`; the port is free after a stop at any point of the switch, and a switch that finds the server stopped logs nothing |
| `src/modern/backend/server/tests/dial_hints.rs` (the others: §16.2) | 1 | Our own entry in `BootstrapPeers` is skipped (`parsePeerAddrList`) |
| `src/modern/backend/server/tests/stop.rs` (the others: §16.2) | 3 | The port is free as soon as `stop` returns, also after a start that broke off (`Libp2pServer.Stop`) |
| `src/modern/backend/server/tests/addresses.rs` (the others: §16.2) | 2 | A listen address is read like `listenAddrToMultiaddr` reads it; a node at an IPv4-mapped address is an IPv4 node |
| `src/modern/observed.rs` (the other: §16.2) | 1 | Which reports of our address count (`shouldRecordObservation`); moved here from `addresses.rs` with more rows |
| `src/modern/tests.rs` (the others: §16) | 2 | An IPv4 connection to a listener for both families has IPv4 addresses; an IPv4-mapped address is not dialed |
| `src/modern/multiaddr.rs` (the others: row 125 and §16) | 1 | The text form of a multiaddr is read like go-multiaddr v0.16.1 reads it, with its error texts |
| `src/modern/cid.rs` (the others: §16.2) | 3 | A peer ID written as a CID is read like `peer.Decode` of go-libp2p v0.52.0 reads it; what is refused, and the error texts of go-multiaddr |
| `src/legacy/server/tests/panics.rs` | 3 | A protocol, a new-peer hook or a dial that panics leaves no peer, dial, slot or open connection behind, and a peer that was dialed successfully may be dialed again at once |
| `src/legacy/server/tests/reasons.rs` | 3 | The reason sent for every unacceptable hello and for every end of a session; a hello with extra fields |

## 16. Modern Transport Parity with go-zenon-v1 (`fix/p2p-modern-tiebreak`, `fix/p2p-modern-parity`, `fix/p2p-seed-queue`)

The reference for this work is go-zenon-v1 `dev` at `5bc3368` (`internal/p2p/libp2p`, go-libp2p v0.52.0), not go-zenon. Where an older test pinned go-zenon behaviour that go-zenon-v1 does not have, the test was changed on purpose.

### 16.1 Replaced Tests (`10`, all `PORTED`)

| Old test | New test | Why |
|---|---|---|
| `modern::backend::peer::tests::peer_run_joins_protocols_exposes_closed_and_coalesces_pongs` | `…::peer_run_joins_protocols_exposes_closed_and_answers_pings` | go-zenon-v1 answers every Ping with its own Pong. The old test never covered Pong coalescing; the count is pinned by `control_frames_are_handled_while_the_read_queue_is_full`. |
| `modern::backend::server::tests::duplicate_stream_at_capacity_is_reset_not_closed` | `…::duplicate_stream_at_capacity_is_refused_not_closed` | Same scenario and the same "the connection survives" assertion. go-zenon-v1 names the reason (Disc `AlreadyConnected`) where go-zenon only resets the stream. |
| `modern::backend::server::tests::failed_handshake_skips_close_while_dial_in_flight` | `…::inbound_stream_during_our_dial_is_refused_and_the_dial_completes` | go-zenon-v1 refuses a stream that arrives during our own handshake instead of running a second handshake. The guarantee is kept: refusing it never closes the connection the dial runs on. |
| `modern::backend::server::tests::do_proto_handshake_fails_fast_on_bad_frame_with_stalled_write` | `…::our_handshake_is_sent_before_theirs_is_judged` | go-zenon-v1 waits for its own write, at most 20 s, before it looks at what the remote sent, and does not blame the remote if that write fails. The old test (#112.3) pinned an answer that did not wait. |
| `modern::tests::dial_enforces_max_peers_and_closes_displaced_session` | `…::dial_enforces_max_peers_and_connections_per_peer` | go-libp2p allows a peer 8 connections and refuses the next one. We kept 2 and closed the oldest, which could carry the stream in use. The `max_peers` half is unchanged. |
| `modern::tests::admit_session_emits_connected_before_eviction_close_and_disconnected` | `…::admit_session_emits_connected_before_disconnected` | Nothing is evicted any more. The event order is still pinned, for a session that ends as soon as it is in the table. |
| `modern::backend::server::tests::start_rejects_zero_max_peers_and_cleans_up_on_hook_failure` | `…::start_takes_zero_max_peers_and_cleans_up_on_hook_failure` | go-zenon-v1's `NewServer` reads 0 peers as the default (60, and 16 outbound) instead of refusing to start. The clean-up after a failed start is still tested. |
| `modern::tests::kademlia_table_is_capped_at_256_and_find_node_returns_k` | `…::find_node_returns_k_peers_and_never_the_one_asking`, `…::the_kademlia_table_takes_who_go_libp2p_kbucket_takes` | A table with 256 places for everybody lets strangers push out the DHT servers in it. go-libp2p-kbucket has 16 places for each distance and gives none away; which of 300 peers it takes is its own output. The answer to `FIND_NODE` is tested as before. |
| `modern::protocols::tests::kad_decode_and_upsert_cap_peers_and_addrs` | `…::kad_decode_caps_peers_and_addrs` | The Kademlia table holds no addresses any more. How many of a peer are kept, and how long they may be, is tested in `addr_book.rs`. The same half is gone from `identify_and_kad_decode_cap_addr_bytes_and_protocol_count` and from the test of the message round trip. |
| `modern::backend::server::tests::observed_addr_tracker_quorum_cap_and_ttl` | `modern::observed::tests::addresses_count_like_in_go_libp2p`, `modern::tests::nobody_can_fill_the_list_of_our_addresses` | The old rules (go-libp2p v0.33.2) let four hosts of one IPv6 network make us advertise any number of addresses. In v0.52.0 each connection has one say while it lasts, a `/56` is one observer, and three addresses count. The four observers and the refused addresses are tested as before. |

`modern::tests::inbound_per_ip_cap_drops_excess_concurrent_handshakes` keeps its name and now pins go-libp2p's limit (8 per address, an IPv6 neighbour in the same `/56` counts too) for a listener that reports a public source address, because go-libp2p exempts loopback.

`modern::backend::peerdb::tests::peerdb_core_semantics_and_persistence` keeps its name, but no longer expects more than 16 failed dials to hide a peer: go-zenon-v1 stops counting at 16, never removes a record for its failures, and offers such a peer after the ones that answer (`seeds_put_failing_peers_last`). A full database makes room before each new peer, so `peerdb_two_tier_eviction_and_tenure_boundary` now names the record that has to go for every insert; the other choices are those of the real go-zenon-v1 code (`eviction_picks_the_record_go_zenon_v1_picks`).

`modern::yamux::tests::yamux_enforces_receive_window_inbound_cap_and_ping_flood_bounds` keeps its name, but data over the receive window now ends the session and not only the stream, as in go-yamux.

`modern::backend::server::tests::dial_hints::hints_are_bounded` expected one dial at the start when no outbound peers are wanted. 0 now means the default of 16, as in go-zenon-v1.

`modern::tests::find_node_passes_on_no_hearsay` no longer puts peers that we have only been told of into the Kademlia table, because they cannot get there; it checks that they are neither there nor in an answer. `modern::addr_book::tests::the_book_has_a_limit` pinned 1024 peers of all kinds; now those that are connected do not count, and of the others there are 4096 that we have heard of and 4096 that have left. `modern::backend::server::tests::stop::stop_cleans_up_after_a_start_that_was_dropped` dropped a start while it waited for the mutex of the transport driver; that mutex is gone, so the test drops one that waits for the lifecycle lock and checks that a start waits for nothing else.

A DHT server gets into the Kademlia table only after it has answered. `modern::tests::the_routing_table_follows_what_connected_peers_speak`, `find_node_answers_match_go_libp2p_kad_dht`, `we_know_where_the_dht_servers_in_the_routing_table_are` and `modern::backend::server::tests::a_refresh_looks_after_the_kademlia_table` keep their names and assertions, but wait for that answer. The first of them also checks who is asked and who is not.

`modern::tests::kad_lookup_passes_over_a_dead_address` expected a peer at an address where nobody listens in the result of the lookup. As in go-libp2p-kad-dht that peer has now not been found; the test checks that we have heard of it from the one we did reach, and that this one is the whole result. For the same reason `a_lookup_keeps_hearsay_out_of_the_routing_table` looks at the table while the made-up peers are still being asked, because afterwards they would be gone from it either way, and the mutation `p8d_refresh_kad_does_not_leak_identified_addrs` leaks whom the lookup has heard of and not its result (§16.4 replaces that mutation).

### 16.2 Net-New Tests

| File (`crates/zenon-p2p/src/modern/`) | Tests | What they bind |
|---|---|---|
| `backend/server/tests/simultaneous_dial.rs` | `27` | The node-id rule with and without the marker, the 5 s window, the origin limit, penalties, a loser that floods or stalls, delayed Identify, a peer that connects while we dial it, a dial that gets no stream, the one repeated dial after a simultaneous open and the 15 s for both, convergence on the first try over many rounds, a three-node mesh, a first-wins peer, and the redial jitter |
| `backend/server/tests/dial_history.rs` | `6` | Ports of `peerdb_inbound_test.go`: only a dial we completed changes a peer's addresses and clears its failures; the backoff table is bounded |
| `backend/server/tests.rs` | `+21`, `4` of them replacements | Refusal reasons, the 20 s limit on a handshake write, refused streams that the remote never ends, handshakes in progress, backoff, connection teardown by identity, listen port in the handshake, a dead address in front of a live one, 6to4 and Teredo tunnels in the limit per origin (ports of `origin_test.go`), a refresh of the DHT looks after its table, the first one is followed by another, and a new DHT server is soon asked for others |
| `backend/hints.rs`, `backend/server/tests/dial_hints.rs` | `2`, `8` | #120: hints are dialed at the start and until they expire, share an entry with a configured peer, and get neither the exemption nor a place in the Kademlia table. Ports of `TestLibp2pDialHints*`, `TestLibp2pStaleBootstrapAddrMergedWithLiveHint`, `TestBootstrapDialTargetsMergeAddrsPerPeerID`, `TestLibp2pMaintainRetriesDelayedHintDespiteInboundOccupancy` and `maintain_hints_test.go`, without the two that need stored peers in the dial loop, which are in §16.4 |
| `backend/peer.rs` | `+7`, `1` of them a replacement | Read budget, control frames while the queue is full, Disc decoding and session end reasons |
| `backend/peerdb.rs` | `+8` | Records of any age are kept, inbound connections only refresh known peers, dialable addresses, the order of seeds, which record goes when the database is full, also for peer IDs of different lengths, and that it goes with the write of the new one |
| `conn_limiter.rs`, `stream_limiter.rs`, `net_limits.rs`, `limits.rs`, `dialer.rs`, `black_hole.rs` | `4`, `4`, `1`, `1`, `3`, `1` | Limits on connections, streams and Identify pushes and what they take from the memory of the machine, dial order and delays, private and public address ranges, when public IPv6 is given up: all compared with output of the real go-libp2p code |
| `tcp.rs` | `1` | When a dial leaves from the listen address |
| `cid.rs` | `+3` | Which lengths a multihash may have (as go-multiaddr v0.16.1 checks them), that a text too long for a peer ID is not decoded, and that line ends count, but not in base32 (compared with the real `peer.Decode`) |
| `backend/server/tests/addresses.rs` | `+2` | The addresses of a dial get into the address book as they were given, like in the Peerstore of a go-libp2p v0.52.0 host; we do not dial ourselves under another peer ID |
| `backend/server/tests/stop.rs` | `+2` | `stop` also cleans up after a start that was dropped before it was through, and after a transport driver that died |
| `addr_book.rs` | `7` | Which addresses of a peer are kept (compared with output of the real `identify.filterAddrs`), for how long, and how many; strangers and hearsay push nobody else out |
| `observed.rs` | `+1`, a replacement | Which of the addresses that others see us at we take for ours: compared with output of the real `observedaddrs.Manager` |
| `tests.rs` | `+53`, `3` of them replacements | Connection limits over the wire, connections of a peer that are not ready yet, Identify pushes and their rate limit, dialing several addresses, dials from the listen port, how a simultaneous open is told from other failures, the limit on dials to all peers, public IPv6 addresses that lead nowhere, a Kademlia lookup past a dead address, past peers that do not exist and past one that hangs, how many it asks at once and for how long, when it is over, whom it still waits for and whom it asks then (compared with runs of the real go-libp2p-kad-dht), that it ends with the server, whose turn it is among those that are asked, answers to `FIND_NODE` (22 of the real go-libp2p-kad-dht), peers that we have only been told of, loopback addresses of peers elsewhere, addresses that are not dialed, our port at addresses where we do not listen, a server that is told to listen at an IPv4-mapped address, how long a remote may keep a stream waiting before and after its protocol is agreed (also when it reads nothing), streams per peer and protocol, reset codes on both sides, the connection a new stream goes to, a known protocol that is used without waiting for the answer, refused Kademlia requests (compared with a live go-zenon-v1 node), who gets into the Kademlia table and who leaves it, that one has to answer first, how many are asked at once and for how long, what kind of answer will do, a lookup that is told lies about a peer we have met, where the peers in the table are, a session stays in the peer table until it ends, who can add to the list of our addresses, and on which connections |
| `yamux.rs` | `+21` | RST and closing GoAway behind queued data, a closed stream frees its place and its memory without the remote's help, reused stream ids, a limit on waiting FINs, the end of a session whose remote cannot be told about a stream or takes no frame, refusing with one RST, a stream limit for each side, keep-alive pings and the end of a session without an answer, when a ping counts as sent and what it waits for (over Noise and a slow line), the number of each ping, the end of a stream when the session ends, a session that got a GoAway, a duplicate SYN, a slow remote, data, answers and window grants take turns, grants need no place in the control queue |
| `multistream.rs`, `protocol_book.rs`, `protocols.rs` | `+4`, `1`, `+4` | Header and proposal in one write, also on a flush, any number of refused proposals, lengths as go-varint reads them, how long a peer's protocols are remembered, the exact bytes of Identify with empty version fields and of Kademlia answers, who makes way in the Kademlia table and until when (compared with the real `rtPeerLoop`), configured DHT servers that have not answered |

### 16.3 Mutation Binding

`scripts/mutations/p8.json` keeps its 48 mutations from before. `p8a_inbound_per_ip_cap` moved to `net_limits.rs`, and `p2p_a_yamux_inbound_stream_cap` of `p6.json` to `stream_limiter.rs`. The two `p8a_yamux_open_stream_rechecks_*` mutations have unique anchors instead of occurrence numbers. `p8a_dial_evicts_oldest_displaced_session` became `p8a_sessions_per_peer_cap`, and `p8f_admit_session_emits_connected_before_eviction_close` became `p8f_admit_session_emits_connected_under_the_table_lock`; both are bound to the replacement tests in §16.1. `p8a_sessions_per_peer_cap` then moved to `conn_limiter.rs`, with the check. `p8a_kad_routing_table_cap` now takes away the limit for each distance, and both `p8d_kad_decode_caps_*` are bound to the renamed test in §16.1. `p8a_identify_gates_kad_insertion` was bound to `dht_discovery_connects_indirect_peer`, where the next refresh repaired what it broke; it is bound to `the_routing_table_follows_what_connected_peers_speak`, where nothing runs in the background. All mutations of the modern transport were then run five times each to find others of that kind, and there is none.

The `58` mutations `p8g_*` are new, so the file has `106`: `2` for sessions that are closing, `4` for the turns of a yamux session and its cut, `34` for the Kademlia table, lookups and hearsay, `2` for the line ends in a CID, `4` for the address book, `6` for the addresses that others see us at, and one each for the time limit that is no simultaneous open, the address of another peer, our own key under another peer ID, the order of the peer database, the start that waits for nothing but the lock and the stop that does not rely on the transport driver.

### 16.4 One Dial Loop, Shared Dials and `ListenHost` `::` (`fix/p2p-seed-queue`)

| Test | Verdict | Reason and replacement |
|---|---|---|
| `modern::backend::server::tests::refresh_kad_does_not_retain_unconnected_peers_in_identified_addrs` | `OBSOLETE` | The backend has no list of addresses of its own any more; all of them are in the address book, whose size `modern::addr_book::tests::the_book_has_a_limit` checks. That a lookup keeps those it hears of out of the Kademlia table is in `modern::tests::a_lookup_keeps_hearsay_out_of_the_routing_table` |
| `modern::backend::server::tests::late_identified_after_disconnected_does_not_leak_identified_addrs` | `PORTED -> modern::tests::a_late_identify_is_not_kept_for_ever` | Same order of events, seen in the address book: what a peer says about itself after it has left is kept like the addresses of others who have left |
| `modern::backend::server::tests::outbound_origin_strips_p2p_and_clears_identified_on_close` | `PORTED -> …::the_origin_of_a_peer_has_no_id_and_goes_with_it` | Without the half about the list that is gone |
| `modern::tests::the_addresses_of_an_ipv4_connection_are_ipv4` | `OBSOLETE` | A listener at `::` took IPv4 as well. `go-zenon-v1` listens for IPv6 only there: `modern::tests::a_listener_at_any_ipv6_address_takes_no_ipv4` |

Changed, with their names: `modern::tests::others_see_our_address_only_where_we_listen` expects no IPv4 address for `::`, and `inbound_per_ip_cap_drops_excess_concurrent_handshakes` has no case for an IPv4-mapped address, both for the same reason. For it `our_port_at_an_address_we_do_not_listen_on_is_a_peer` takes the IPv4 addresses of a node that listens at `::` for those of others, and compares all that the node says about itself instead of one address. `modern::backend::server::tests::dht_discovery_connects_indirect_peer` and `simultaneous_dial::the_dial_loop_does_not_keep_a_fixed_beat` set the period of the one dial loop instead of that of the DHT loop, and the second measures the beats with a clock that only goes on when nothing else is left to do, because a slow machine adds to the gaps. The tests that ran one round of either loop run a round of this one: `inbound_reservation_bootstrap_redial_and_dht_dial_runtime` and, in `dial_hints`, `a_hint_is_tried_again_at_every_address`, `configured_peers_are_dialed_before_hints`, `hints_are_bounded` and `hints_expire_by_themselves`. `simultaneous_dial::a_simultaneous_open_is_dialed_once_more` checked in its second half that a peer which has come in meanwhile is not dialed again; that is `a_peer_that_has_come_in_is_not_dialed_once_more` now. `simultaneous_dials_converge_on_the_first_try` and `simultaneous_dials_with_a_first_wins_peer_converge` count only sessions that still run as greeted. `addresses::the_addresses_of_a_dial_are_kept_as_they_are` dials through `ModernServer::connect`, which took the place of the function it called. `PeerDb::seeds(0)` meant all seeds and means none now, as in `go-zenon-v1`, so the tests that wanted all ask for more than there are: `locked_peerstore_dir_fails_start_without_quarantine` and, in `backend::peerdb`, `corrupt_peerdb_is_quarantined_and_recreated`, `locked_peerdb_returns_error_without_quarantine_and_preserves_data`, `peerdb_core_semantics_and_persistence` and `peerdb_keeps_records_of_any_age`. `modern::backend::server::tests::a_refresh_looks_after_the_kademlia_table` notes a lookup at each distance before its last refresh, because otherwise the lookups of that refresh come to all dead peers by themselves, and nobody would notice if they were not asked. `modern::tests::few_peers_are_checked_at_once_and_not_for_long` takes into account how long ago the first check began, because on a slow machine that may be a while.

| File (`crates/zenon-p2p/src/modern/`) | New tests | What they bind |
|---|---|---|
| `backend/peerdb.rs` | `6` | Ports of the `TestPeerDBSeeds*` of `peerdb_seeds_test.go`: the groups of origins take turns over all calls, a start begins with any of them, and the turn goes on when groups come and go, for any number of seeds and with concurrent calls |
| `backend/server/tests/dial_loop.rs` | `7` | Ports of `TestLibp2pMaintainPeersDialsEveryPeerDBOrigin` and `TestLibp2pMaintainAlternatesHintsWithQueuedSeeds`: every stored peer has its turn, stored peers and hints alternate, a stored hint is a hint; the order of all whom we know, a random start among those we have only heard of, when Kademlia looks for more, and the stored peers that a start dials |
| `backend/server/tests/shared_dial.rs` | `12` | A dial uses the addresses in the address book and the given ones, also when the book is full; all who want a peer share one dial, bring their addresses along and end it when the last one leaves; names are looked up for lookups too and hold nobody up, nor a stop; what strangers say about a peer of the configuration does not keep the node from dialing it there; whose failed addresses a lookup leaves out, and until when |
| `dial_backoff.rs` | `5` | How long an address is left out (values of go-libp2p's `DialBackoff`), when that is forgotten, and for how many peers and how many addresses of each it is remembered |
| `dialer.rs` | `15` | Who joins a dial is counted before it hears of them; a connection that is there goes before the end of the time for it; who comes to a dial that is ending hears why it failed, or makes it go on, with other addresses or because the others have left, but not if they leave again; no more names are looked up once there are 100 addresses, but those of the configuration are, and none twice at once or without a slot; names that do not stand in the configuration for the same peer take 32 threads at most, however slow they are and whoever wants them, and those of one dial 4 at a time; a name can be looked up again, and nobody waits for one when the peer is connected; addresses of the configuration are dialed first, and as if there were no others; none of the dials to a peer are reserved if the configuration has no address for it that can be dialed |
| `backend/server/tests/stop.rs` | `1` | A stop that was given up while it closed the transport can be repeated |
| `tests.rs` | `+7`, `2` of them replacements | A stop says nothing against the DHT servers that are being asked; who has not answered in time leaves the table, also if a name of theirs has had no turn to be looked up; a refresh of the DHT looks for ourselves and at each distance, no farther than a little beyond the first gap, and not where a lookup has just been (compared with runs of the real go-libp2p-kad-dht); while it searches for a random key, the routing table and the runtime are free, and a stop ends it, also when it has not begun, and none begins after one |
| `protocols.rs` | `2` | Random keys are at the distance asked for and look like those that go-libp2p-kbucket has printed; a lookup does for 10 minutes |

`the_kademlia_table_takes_who_go_libp2p_kbucket_takes` also compares the order in which peers are dialed with the output of `RoutingTable.ListPeers`.

`scripts/mutations/p8.json`: `p8d_refresh_kad_does_not_leak_identified_addrs` and `p8f_driver_identified_checks_record_guard` guarded the list that is gone. `p8e_late_identified_ignored_when_disconnected` is bound to the test that replaced its own. `p8g_dial_refuses_the_address_of_another_peer`, `p8g_kad_lookup_holds_no_end_against_a_peer`, `p8g_line_ends_in_a_cid_do_not_count` and `p8f_admit_session_emits_connected_under_the_table_lock` have new anchors, and `p8g_a_timeout_is_no_simultaneous_open` a new replacement. `p8g_kad_lookup_ends_with_the_server` is bound to `a_stop_is_no_evidence_against_who_is_being_asked`: a dial ends with the server by itself now, so the lookup of its old test does so either way. The `71` mutations `p8h_*` are new, so the file has `175`. Each of them was run five times.

### 16.5 Follow-Ups (`fix/p2p-dial-followups`)

| Test in `crates/zenon-p2p/src/modern/` | Verdict | Reason and what it binds |
|---|---|---|
| `dialer::tests::configured_addresses_do_not_wait_for_those_of_others` | New | With `0` to `5` addresses of each family from the configuration and as many from others: those of the configuration have the order and the delays that they have alone. Mutation `p8i_configured_addresses_do_not_wait_for_an_ipv4_one` |
| `backend::server::tests::shared_dial::nobody_keeps_us_from_a_configured_peer` | Changed | It bound one host after the other until one had a higher port than `8` of `16` listeners. Where the system hands out the ports in turn (macOS) and starts from the lowest again among these listeners, there is none; no host was closed meanwhile, so the loop took every free port and then failed. Now the peer takes the highest port of `9` listeners. Nothing else is different |
| `dial_backoff::tests::old_failures_are_forgotten_by_address` | `PORTED -> …::old_failures_of_a_peer_are_forgotten_together` | An address that was over went by itself, so its next wait was the first one again. go-libp2p's `DialBackoff.cleanup` keeps all addresses of a peer as long as one of them is not over, and then drops the peer. Compared with the real code on a fake clock: the next wait is `6` s. Mutation `p8i_dial_backoff_forgets_by_peer` replaces `p8h_dial_backoff_forgets_by_address`, whose replacement was the rule of go-libp2p |
| `tests::a_stop_ends_the_search_for_a_key` | Changed | It waited `50` ms for the search and passed as well if that had not begun. Now it waits for the thread of the search to start |
| `protocols::tests::a_search_for_a_key_can_be_stopped_at_any_time` | New | The search asks again and again whether it is stopped. If it asked only at its beginning, the test above would notice only if the stop came after that. Mutation `p8i_a_search_for_a_kad_key_asks_again` |

### 16.6 The Listener At `::` And Tests On A Busy Machine (`fix/p2p-listener-and-test-timing`)

| Test in `crates/zenon-p2p/src/` | Verdict | Reason and what it binds |
|---|---|---|
| `modern::tests::a_listener_at_any_ipv6_address_takes_no_ipv4` | Changed | The socket takes IPv6 only, as Go's for `tcp6` does, so IPv4 connections are refused. Until now they were accepted and reset, unless the system kept IPv4 off, and then the test failed. It passes on a machine without IPv6, and CI also runs it with `net.ipv6.bindv6only=1`. Mutation `p8h_a_listener_for_ipv6_takes_no_ipv4` has moved to the socket |
| `modern::tcp::tests::an_ipv6_socket_is_for_ipv6_only` | New | Every socket has the option: the listener, the one that takes its place if the port can't be shared, and those that dial from the listen port. Mutation `p8j_a_port_that_is_not_shared_takes_ipv4` |
| `modern::tests::connections_leave_from_the_listen_port` | Changed | Also has a node that listens at `::` and dials an IPv6 address |
| `zenon-common` `go_net::tests::a_descriptor_that_is_taken_hides_no_family` | New | Another thread takes the last descriptor between the bare sockets that are asked for. `a_descriptor_that_gets_free_hides_no_family` has the other way round. Mutation: `p7.json` `go_net_asks_for_the_family_in_question_last` |
| `zenon-common` `go_net::tests::all_addresses_are_those_of_ipv4_on_a_machine_without_ipv6`, `discover::table::tests::the_port_of_ipv6_is_that_of_ipv4` | Changed | A port that is taken is of a family that the machine has, also when nothing is left for a bare socket of it. Mutations: `p7.json` `go_net_takes_a_port_that_is_taken_for_a_lack_of_its_family`, `p2p_discovery_takes_a_port_that_is_taken_for_a_lack_of_ipv4`. `p2p_discovery_looks_for_a_port_where_ipv4_is_forbidden` only swaps the two arms now; it also changed what happens to a port that is set |
| `modern::backend::server::tests::simultaneous_dial::{simultaneous_dials_converge_on_the_first_try,three_nodes_dialling_each_other_form_a_full_mesh}` | Changed | They looked once, `30` or `50` ms after there was a session. The stream of the second dial may still replace the first one then (`canInboundSupersedeLocked`), and on a busy machine they looked in the middle of it. Now they wait for the dials, and then until the state has lasted for ten looks in a row, for the same `5` s at most. The mesh has to meet the conditions of the first test as well: both ends have the same stream, every session has heard the other side, and there was never more than one with a node. Mutations `p8j_two_dials_both_give_way`, `p8j_two_dials_refuse_each_other`, `p8j_dials_in_a_mesh_give_way_to_each_other` |
| `discover::table::tests::stale_refresh_cannot_undo_a_move` | Changed | On a busy machine an answer to one of the `200` concurrent bonds may take more than the `500` ms that there are. `TestDiscV4BondStaleCachedRefreshCannotClobberMigration` ignores that, and so does this test now, as long as there are moves. Store and table agreed in all of `120` runs with a limit of `3` or `6` ms and `2,009` late answers. New is a move that gets to the table after a newer one, which the concurrent bonds never came across. Mutations `p8j_a_late_refresh_brings_an_old_endpoint_back`, `p8j_the_slower_move_undoes_the_newer_one` |
| `discover::table::tests::own_bonds_wait_for_a_slot_and_fail_on_close` | Changed | The clock only goes on when nothing else is left to do. With the real one the first bonds had timed out on a busy machine before the test looked, and others had their slots. Mutations `p8j_own_bonds_have_a_slot_too_many`, `p8j_own_bonds_go_on_after_close` |
| `modern::tests::dialing_stops_at_the_first_address_that_answers` | Changed | It took the first connection to its silent listener for the one of the node. The port was free until then, and another process could still dial whoever had had it before. Now the connection has to come from the listen port of the node. Mutation `p8j_the_other_attempts_of_a_dial_go_on` |
| `modern::tests::a_simultaneous_open_is_told_from_other_failures` | Changed | Its last part counted nine connections that it had accepted, without a time limit. In `2` of `96` runs side by side one of them never came in, and the test hung. Now the first eight addresses only have to be silent, and the ninth one, which is dialed after the first timeout, hangs up. Mutation `p8j_an_earlier_timeout_is_forgotten` |

## 17. go-zenon-v1 Parity Audit: Genesis Files, Startup, Wallet, Command Line, Configuration and Logs

The reference for these changes is `go-zenon-v1` `5bc3368`, not `go-zenon`. Tests that pinned a `go-zenon` behaviour which `go-zenon-v1` does not have were changed or replaced as listed here.

### 17.1 `zenon-genesis` Parsing and Checks (rows `#69`, `#70`)

`tests/go_v1_parity.rs` (new, `5` tests) compares outcome, genesis hash and exact error text with `tests/fixtures/go_v1_genesis.json`, the recorded output of the real `go-zenon-v1` package (`tools/go-v1-genesis/run.sh`): `7,451` one- and two-value mutations of a full document plus `277` hand-written documents and the embedded genesis with `7` settings. `json_syntax_errors_match_go_v1` compares which syntax error is reported for `82,740` short token sequences, half of them at nesting depth `63`.

| Test in `src/tests.rs` | Verdict | Reason and replacement |
|---|---|---|
| `test_go_json_{omitted_and_null_fields, case_insensitive_and_unicode_fold_keys, duplicate_keys_and_merging, negative_zero_and_numeric_bounds, invalid_utf8_and_lone_surrogates, strict_container_types_and_stream_boundaries, slice_backing_array_retention_across_shrink_regrow}` | `OBSOLETE` | Expected values were those of `encoding/json` in `go-zenon`. Every document of these tests is kept in `tools/go-v1-genesis/documents.txt` and is now checked against what `go-zenon-v1` answers (`documents_match_go_v1`, section `encoding_json_documents`) |
| `test_go_json_max_nesting_depth_10000` | `OBSOLETE` | `go-zenon-v1` stops at `64` levels: `parse_documents` `depth-64`, `depth-65*`, `trailing-deep` |
| `test_check_genesis_allows_split_token_entries`, `test_repeated_empty_balance_address_builds_linearly` | `OBSOLETE` | `go-zenon-v1` refuses a repeated address: the three `duplicate address` cases of `test_check_genesis_rejects_invalid_entries` |
| `test_{embedded,mock}_genesis_{fields_exist, plasma_info, swap_account, pillar_balance, token_total_supply}` (`10`) | `OBSOLETE` | The separate check functions are gone, `check_genesis` runs all of them: `test_{embedded,mock}_genesis_passes_check_genesis` |
| `test_check_genesis_checksum_mismatch`, `test_definition_conversions_roundtrip` | `OBSOLETE` | The helpers they tested had no caller outside tests. `test_{embedded,mock}_genesis_checksum` still pin both hashes |
| `test_malformed_genesis`, `test_empty_genesis`, `test_empty_path_and_missing_path_and_null_json`, `test_panic_during_validation_returns_error`, `test_balance_check_fails_without_genesis_block` | `PORTED -> test_genesis_file_errors` | Same files, `go-zenon-v1` errors. An empty path is a missing file, not "no genesis" |
| `test_partially_written_file` | Changed | All prefixes, not all but the last five; `go-zenon-v1` reports truncated and malformed JSON the same way |
| `test_check_genesis_rejects_invalid_entries`, `test_check_genesis_rejects_nil_entries` | Changed | `go-zenon-v1` error kinds, and the error from a file must equal the direct one. Negative, null and wider than 256 bit amounts can no longer reach `check_genesis`; the parser cases are in `go_v1_parity` and in the property test |
| `prop_check_genesis_fusion_amount_classification_and_json_roundtrip` | Changed | Negative and oversized amounts are refused by the parser |

`go_quote_matches_strconv_quote` moved from `zenon-app` `goflag.rs` to `zenon-common` `go_fmt.rs` with the function it tests.

`scripts/mutations/p5.json`: the `10` mutations of the rewritten files are re-anchored (`genesis_fusion_min_and_divisibility_check` is now two mutations). `genesis_checksum_mismatch_rejected`, `genesis_json_eof_vs_syntax_taxonomy` and `genesis_json_depth_exceeded_is_invalid_not_incomplete` guarded code that no longer exists and are replaced by `genesis_token_supply_mismatch_rejected`, `genesis_json_trailing_data_rejected` and `genesis_json_depth_65_rejected`. `genesis_json_only_a_leading_zero_is_a_syntax_error` is new.

### 17.2 Startup: Genesis, Plasma Profile and Network Metadata (`zenon-chain`, `zenon-node`)

| Test | Verdict | Reason and replacement |
|---|---|---|
| `zenon-node` `node::config::tests::test_make_genesis_config_{invalid_file_returns_error, malformed_file_returns_error}` | `PORTED -> zenon::genesis::tests::genesis_file_errors` | The file is read after the database is opened, and the error is `go-zenon-v1`'s text, checked exactly |
| `node::config::tests::test_make_genesis_config_empty_path_uses_embedded` | `PORTED -> zenon::genesis::tests::new_database_without_genesis_is_alphanet` | Only a new database gets the embedded genesis; an existing one keeps its own: `restart_without_genesis_restores_the_network` |
| `zenon::zenon::tests::start_fails_closed_when_an_unimplemented_spork_is_active_at_the_frontier` | Changed | Refused when the database is opened, with `go-zenon-v1`'s text; also without a genesis file, and before a new database is written |
| `zenon-chain` `chain::tests::{spork_address_binding_persists_and_rejects_mismatch, init_rejects_unimplemented_active_spork}` | Changed | `go-zenon-v1` texts, now compared exactly |
| `zenon-chain` `chain::tests` failing metadata write | Changed | The metadata is the first commit, not the second. `network_metadata_is_stored_before_height_one` covers a crash before each commit |
| `zenon-node` `tests/chain_tests.rs` `test_chain_init_rejects_corrupt_spork_address_record` | Changed | `go-zenon-v1` reports a record of another length as a mismatch |
| `zenon-node` `node::config::tests::test_make_net_config_peerstore_dir_resolution` | Changed | `PeerstoreDir` is the directory of both peer databases, with the one of libp2p below it; also checks the one of the legacy backend |
| `node::tests::test_new_node_fails_when_data_dir_locked` | Changed | Compares the text of `go-zenon-v1`, which names the lock file, instead of the variant |
| `zenon-node` `node::tests::test_start_rpc_empty_host_stays_disabled` | Renamed `test_start_rpc_empty_host_is_the_default_one` | An empty `HTTPHost` or `WSHost` is the default host in `go-zenon-v1` (`RPCConfig.ToServerConfig`); only `EnableHTTP` and `EnableWS` switch a server off |
| `zenon-node` `node::tests::{test_rpc_exposure_warning, test_start_rpc_shared_port_host_mismatch}` | Changed | A server is switched off with its flag, not with an empty host; an empty HTTP host shares its port with WebSocket on `127.0.0.1`. The second test is OBSOLETE since section 21.1 |
| `zenon-node` `node::config_json::tests::test_key_matches_go_equal_fold` | `PORTED -> zenon-common go_json::tests::unicode_simple_case_folding_kelvin_and_long_s` | The config file is read with the decoder of `zenon-common`; its keys are also in `node::config::tests::config_files_are_read_like_go_v1` |
| `zenon-node` `node::config_json::tests::test_deserialize_impls_are_case_insensitive` | `OBSOLETE` | Only tests used the `Deserialize` impls of the config, they are gone. The tests that used them read a config file |
| `zenon-node` `node::config_json::tests::test_go_int_fields_accept_full_64_bit_range` | Changed | `go-zenon-v1` refuses a negative `MaxPendingPeers`, so the large value is positive |
| `zenon-app` `config::tests::test_empty_host_flags_are_ignored` | Replaced by `test_empty_text_flags_apply` | In `go-zenon-v1` every flag that is set applies, also an empty one. What that means is compared with the real one: `startup_settings_match_go_v1` (new) runs `140` config files and flags (`tests/fixtures/go_v1_startup_settings.json`) |
| `zenon-app` `flags::tests::max_peers_flags_accept_full_uint_range_like_go` | Renamed `max_peers_flags_are_ints_like_go` | Both flags are ints in `go-zenon-v1`: a negative number is refused as a setting, one that does not fit in 64 bits as a flag |
| `zenon-p2p` `config::tests::key_save_and_load_roundtrip` | Changed, second half `PORTED -> network_key_files_load_like_go_v1` | It pinned the key format of go-ethereum: at most two line ends after the key. `go-zenon-v1` allows any white space; `43` files with its answers are in `tests/fixtures/go_v1_network_keys.json` |

`scripts/mutations/p2b.json`: `chain_init_skips_unimplemented_spork_halt` is re-anchored, four `chain_init_*` mutations are new. `p7.json` has six new ones for `zenon/genesis.rs`; `node_zenon_init_fails_closed_on_unimplemented_spork` is re-anchored to the opening of the database, where that spork is refused now, and `node_zenon_init_ignores_the_chain_error` keeps its old anchor with the new test `init_returns_the_error_of_the_chain`.

New tests: `zenon-node` `zenon::genesis::tests::genesis_for_chain_zero_runs_as_chain_one`; `node::config::tests::paths_are_normalized_like_go_v1`, which compares every path of the config with `tests/fixtures/go_v1_config_paths.json`, recorded from the real `go-zenon-v1` (`tools/go-v1-config/run.sh`); `zenon-app` `config::tests::{tilde_in_the_data_and_config_flags_is_the_home_directory, default_wallet_directory_follows_the_data_directory}` and `cli_smoke` `znnd_reads_the_config_file_below_the_home_directory`. `p7.json` has a mutation for each of them.

New tests for the joined paths and the files of the data directory: `zenon-app` `config::tests::startup_paths_match_go_v1`, which compares `5850` combinations of the path flags and the paths of a config file with the real `go-zenon-v1` (`tests/fixtures/go_v1_startup_paths.json`), and `empty_path_flags_choose_the_defaults`; `zenon-common` `go_fs::tests::go_filepath_join_matches_the_tests_of_go`; `zenon-node` `node::tests::{unusable_data_dir_is_reported_with_its_path, data_dir_becomes_private, unreadable_network_key_is_not_replaced}`. `p7.json` has nine mutations for them, `p0b.json` has `common_filepath_join_is_not_cleaned`.

`PeerstoreDir` may be any directory, so the peer databases never move the directory, or a file that is not theirs. `zenon-p2p` `peerstore_dir_tests` (new, `5` tests) opens both in a directory of other files, with a damaged snapshot, at a file and at symlinks, and compares all files before and after.

| Test in `zenon-p2p` | Verdict | Reason and replacement |
|---|---|---|
| `discover::database::tests::corrupt_store_is_moved_aside` | Changed | The damaged file is `nodedb.snap`, and only that is moved aside. A file in place of the directory is an error: `peerstore_dir_tests::a_file_at_the_path_is_an_error` |
| `discover::database::tests::nothing_is_left_of_a_failed_move` | Changed | The file that cannot be moved is `nodedb.snap`; it stays where it is |
| `discover::database::tests::corrupt_store_is_not_let_go_while_it_is_moved` | `PORTED -> peerstore_dir_tests::the_directory_stays_locked_while_the_snapshot_is_moved` | The same race, for both databases |
| `discover::database::tests::a_stray_file_is_moved_aside_once` | `OBSOLETE` | A file at the path is never moved, so no store in its place can be: `peerstore_dir_tests::a_file_at_the_path_is_an_error` |
| `modern::backend::peerdb::tests::peerdb_corrupt_dir_is_quarantined_and_recreated` | Renamed `corrupt_peerdb_is_quarantined_and_recreated` | Same for `peerdb.snap`; `PeerDb::open` still reports it |
| `modern::backend::server::tests::corrupt_peerstore_dir_recovers_on_start` | Renamed `corrupt_peerdb_recovers_on_start` | Same |

`p7.json` has `p2p_directory_of_a_corrupt_{node,peer}_database_is_moved_aside`.

The default data directory is compared with the real `go-zenon-v1` for every system: `zenon-node` `node::defaults::tests::default_data_dirs_match_go_v1` (`tests/fixtures/go_v1_default_data_paths.json`), with three mutations in `p7.json`. An empty `DataPath` is refused, no longer a node without a lock: `node::tests::unusable_data_dir_is_reported_with_its_path`. The path and the mode of the lock file are checked by `test_new_node_fails_when_data_dir_locked` and `data_dir_becomes_private`, each with a mutation.

The config file is compared with the real `go-zenon-v1` as well: `zenon-node` `node::config::tests::config_files_are_read_like_go_v1` reads `574` files and checks all settings or the error (`tests/fixtures/go_v1_config_overlay.json`). `cache_sizes_reach_the_store` next to it and `zenon-app` `libznn::tests::host_config_is_read_like_go_v1` are new too. `p7.json` has nine mutations for them. `zenon-p2p` `switcher::server::tests::p2p_backend_in_any_case_and_with_spaces` starts the backends that `Net.P2PBackend` can name, with one mutation. `node::tests::node_starts_with_the_largest_limits` starts a node with every limit at `math.MaxInt64`, on both backends, also with one mutation. `node::tests::node_with_minimums_of_zero_connects_to_a_seeder` starts one with `MinPeers` and `MinConnectedPeers` of `0` on the legacy backend, whose seeder fails the first dial, also with one mutation. In `zenon-p2p`, `switcher::server::tests::start_rejects_zero_max_peers` is now `zero_max_peers_is_the_default` (`legacy/server.go:232`, `libp2p/server.go:371`), with one mutation.

### 17.3 Wallet Manager and Producer Keyfile (row `#214`, `#215`)

`go-zenon-v1` has another wallet manager: no scan of the directory, `Open` reads whatever is at the path, and what is open stays open until `Close` or `Stop`.

| Test in `zenon-wallet` `src/tests.rs` | Verdict | Reason and replacement |
|---|---|---|
| `test_lock_actually_locks`, `test_stop_survives_locked_stores` | `PORTED -> test_manager_lifecycle` | `Close` and `Stop` of `go-zenon-v1` (`TestManagerLifecycleConcurrencyAndStopZeroize`) |
| `test_start_after_stop_can_unlock` | `OBSOLETE` | Nothing opens after `Stop`: `test_manager_lifecycle` |
| `test_start_rescan_drops_{unlocked_stores_of_changed_files, stores_of_files_changed_through_get_key_file, the_store_of_an_unreadable_file}` | `OBSOLETE` | There is no rescan: `test_manager_opens_what_the_path_holds` |
| `test_unlock_rejects_another_base_address`, `test_serialized_path_{ignored, variants, colliding}`, `test_renamed_key_file_loads` | `PORTED -> test_manager_opens_what_the_path_holds` | Same rule, one test |
| `test_relative_wallet_dir_consistency` | `PORTED -> test_manager_lifecycle` | Relative and absolute spellings of one path |
| `test_manager_scan_filters_dotfiles_backups_dirs_symlinks_and_corrupt_files` | `PORTED -> test_manager_lists_possible_key_files` | Symlinks and files that are no keyfiles are listed, as in `go-zenon-v1` |
| `test_zeroize_on_drop_and_default_config_bounds` | Renamed `test_zeroize_on_drop` | The manager has no `Config` any more |
| `prop_keyfile_atomic_write_and_defensive_copy_pr258` | Renamed `prop_keyfile_atomic_write_and_open_pr258` | The manager hands out no keyfiles that could be changed |

New in `zenon-node` `node::tests`: `producer_keyfile_opens_from_any_path`, `producer_key_is_the_one_of_the_address` (one mutation in `p7.json`), `wallet_path_must_be_a_directory`. New in `zenon-wallet` `src/tests.rs`: `test_manager_lists_the_working_directory_without_a_prefix`. `scripts/mutations/p0b.json` has two new `wallet_manager_*` mutations and `wallet_lists_the_working_directory_with_a_prefix`; `wallet_manager_relative_path_ignores_wallet_dir` is re-anchored to `go_filepath_join`.

### 17.4 Keyfile Checks (rows `#214`, `#215`)

`tests/go_v1_parity.rs` (new, `4` tests) opens `77` keyfiles, derives keys, writes keyfiles and fails to write them like the real `go-zenon-v1` package (`tools/go-v1-wallet/run.sh`, `tests/fixtures/go_v1_wallet.json`). Every pair of two problems in one file shows which one is reported.

| Test | Verdict | Reason and replacement |
|---|---|---|
| `tests/oracle_parity.rs` `oracle_keyfile_negative_and_edge_cases_parity` | `PORTED -> go_v1_parity::keyfiles_open_like_go_v1` | `testdata/vectors/wallet.json` holds `go-zenon`'s texts and expects some of them from reading the file. The same `8` keyfiles are in the new fixture with `go-zenon-v1`'s answers |
| `oracle_short_salt_argon2_parity` | Changed | The derived keys are still compared; a keyfile with such a salt no longer opens |
| `src/tests.rs` `test_key_file_decrypt_malformed_nonce_is_an_error` | Renamed `test_key_file_decrypt_refuses_malformed_lengths_before_argon2` | Also salt and ciphertext lengths |
| `test_read_key_file_malformed_nonce_is_an_error` | Renamed `test_read_key_file_leaves_the_nonce_to_decrypt` | Reading only parses |
| `test_short_salt_argon2id_fallback_and_missing_salt_keyfile` | Renamed `test_argon2id_kat_and_short_or_missing_salt_keyfile` | Such keyfiles are refused |
| `test_hex_bytes_empty_string_and_null_match_go_hexutil_bytes`, `test_keyfile_version_i64_and_top_level_null_json` | Changed | The check is in `decrypt` |
| `test_find_address`, `test_zeroed_key_store_cannot_derive`, `test_encrypt_refuses_a_key_store_without_entropy` | Changed | `go-zenon-v1` errors |

`scripts/mutations/p0b.json` has two new `wallet_decrypt_*` mutations.

`KeyFile::write` follows `go-zenon-v1` too: it cleans the path, creates missing directories and does not report a directory that cannot be synced.

| Test | Verdict | Reason and replacement |
|---|---|---|
| `src/tests.rs` `test_key_file_write_resolves_the_directory_like_the_rename` | Replaced by `test_key_file_write_cleans_the_path_lexically` | `filepath.Clean` drops `link/..` without looking at the link |
| `test_key_file_write_reports_an_unsynced_directory` | Replaced by `test_key_file_write_ignores_an_unsynced_directory` | `go-zenon-v1` ignores that error |
| `test_dir_sync_unsupported`, `test_key_file_dir` | `OBSOLETE (helpers removed)` | Behaviour covered by the two tests above and `go_v1_parity::keyfiles_are_written_like_go_v1` |

`scripts/mutations/p0b.json` has the new mutations `wallet_write_keeps_the_path_uncleaned` and `wallet_write_reports_the_systems_rename_error`.

### 17.5 Key Derivation and Mnemonics (rows `#214`, `#215`)

`tests/go_v1_parity.rs` has `3` more tests against `tests/fixtures/go_v1_wallet.json`: `38` paths, each with an empty and a real seed, `27` mnemonics, `12` entropy lengths and `9` signatures with lengths of key and signature.

| Test in `zenon-wallet` | Verdict | Reason and replacement |
|---|---|---|
| `tests/oracle_parity.rs` `oracle_custom_and_invalid_paths_and_empty_seed_parity` | Renamed `oracle_custom_and_invalid_paths_parity` | `testdata/vectors/wallet.json` holds `go-zenon`'s texts and its refusal of an empty seed. The same paths fail; what `go-zenon-v1` says is in `go_v1_parity::paths_derive_like_go_v1` |
| `oracle_constants_and_mnemonic_wallets_parity`, public key of `31` bytes | `PORTED -> go_v1_parity::keys_and_signatures_of_another_length_are_refused_like_in_go_v1` | Such a signature is not valid in `go-zenon-v1`, and that is no error |
| `src/tests.rs` `test_derivation_hardened_wrap_returns_no_public_derivation` | Renamed `test_index_without_a_hardened_child_is_refused` | `go-zenon-v1` refuses `2^31` and above instead of wrapping around; the other paths are in `paths_derive_like_go_v1` |
| `test_zeroed_key_store_cannot_derive` | Changed | An empty seed derives a key in `go-zenon-v1`; only a key store refuses, with its own error. It checks every way to derive a key, for a zeroed and for a default store |
| `prop_bip39_entropy_mnemonic_roundtrip_and_checksum_rejection`, `prop_slip0010_derivation_determinism_and_path_parser` | Changed | They name the error; an index of `2^31` and above has no valid path |
| `zenon-common` `ascii` `is_valid_derivation_path` | `OBSOLETE (validator removed)` | Its only caller reads paths like `go-zenon-v1` now |

`scripts/mutations/p0b.json` has the new mutations `wallet_path_*` (`3`), `wallet_account_index_is_an_invalid_path` and `wallet_locked_store_*` (`2`).

### 17.6 Genesis Timestamp and Peer Limits

`zenon-node` `zenon::genesis::tests::consensus_counts_from_a_genesis_timestamp_of_zero` is new. The timestamp that `go-zenon-v1` keeps for a genesis file with `0` is the one of `AlphanetParams`, which is `0` too: a node of `go-zenon-v1` with such a file has `EpochTicker().GenesisTs` `0`, and so had this one before the test.

| Test | Verdict | Reason |
|---|---|---|
| `zenon-node` `node::tests::node_starts_with_the_largest_limits` | Extended | `MinPeers` and `MinConnectedPeers` have the same bounds as the other two; negative ones become `0` |
| `zenon-p2p` `switcher::server::tests::legacy_backend_gets_min_peers_and_not_min_connected_peers` | New | The third inbound peer is only admitted with `MinPeers` |
| `zenon-p2p` `locked_peerdb_returns_error_without_quarantine_and_preserves_data`, `locked_peerstore_dir_fails_start_without_quarantine` | Extended | A corrupt store is moved aside inside its own directory, so they look there as well |

`scripts/mutations/p7.json` has the new mutations `node_minimum_of_*` (`2`) and `p2p_legacy_backend_gets_min_connected_peers`.

### 17.7 Logs (row `#34`)

A node logs to stderr in the lines of `go-zenon-v1`'s `internal/common/logger.go` and writes no log files. `tools/go-v1-log` recorded `tests/fixtures/go_v1_log.json` from that logger: names of levels, times, keys, values, floats, durations, lists and whole lines.

| Test in `zenon-common` `src/logs.rs` | Verdict | Reason and replacement |
|---|---|---|
| `parse_log_level_strict_matches_log15` | `PORTED -> levels_let_through_what_they_do_in_go_v1` | `go-zenon-v1` has other names (`dbug` and `eror` are none of them) and takes every unknown one as `info` |
| `values_are_quoted_like_go_zenon_v1_quotes_them` | `PORTED -> times_keys_and_values_are_written_like_in_go_v1` | The same values and more, from the recorded file |
| `rotating_file_writer_rotates_and_prunes` | `OBSOLETE (no log files; stderr belongs to the service manager or the shell)` | `a_crit_line_is_written_at_once`; `zenon-app` `cli_smoke::znnd_logs_to_stderr` checks that there is no `log` directory |
| `channel_logger_writes_main_and_error_files_with_level_filtering` | `OBSOLETE (no log files)` | `levels_let_through_what_they_do_in_go_v1`, `the_level_can_be_changed` |
| `channel_logger_sink_filters_targets_and_formats_log15`, `multiple_save_logs_sinks_receive_identical_logfmt` | Renamed `..._and_formats_lines`, `..._identical_lines` | They expect the new line form |
| `channel_logger_warn_level_filters_info_and_routes_error_with_fields` | Renamed `warn_level_leaves_info_out_and_fields_come_from_the_scope` | There is no second file for errors |
| `lines_are_those_of_go_v1`, `macros_find_the_form_of_a_value` | New | Whole recorded lines; floats, durations, lists and missing values in the macros |

A stderr that nobody reads must not stop the node. Warnings waited for a place in the channel, errors without a limit for their line, and everything that wrote to stderr itself waited for the lock that the logger held. Now no line waits, except for the fatal failure of a node, the first panic and one on the main thread, and the last lines of a process, for at most 2 s; those always find a place. That is an intended difference: in `go-zenon-v1` every error waits without a limit. What finds no place is counted, like there.

| Test | Verdict | Reason and replacement |
|---|---|---|
| `zenon-common` `logs::tests::a_warning_is_not_kept_in_the_buffer` | `OBSOLETE (a warning is written with the next flush, as in go-zenon-v1)` | `a_crit_line_is_written_at_once` checks that `99` warnings before such a line go out with it, `an_error_waits_for_nothing` that lines are not written one by one |
| `logs::tests::{an_error_waits_for_nothing, a_crit_line_is_written_at_once, nobody_waits_long_for_a_pipe_that_nobody_reads, last_words_wait_for_a_reader}` | New | A slow output, and a full pipe. Warnings, errors and the end have a time limit; every line is there afterwards or was counted |
| `logs::tests::text_has_places_of_its_own` | New | What `libznn` and `znnd` say themselves waits for nothing, but is not lost in a flood of lines, and does not count as a lost line |
| `tests/log_panics.rs` `a_crit_line_needs_no_level`, `zenon-protocol` `clock::tests::the_end_of_the_process_is_explained` | New | Who uses the protocol without `init_logging` learns why it ended the process |
| `logs::tests::a_logger_that_ends_may_log` | New | The end of `with_logger` may be that of the logger |
| `zenon-common` `tests/log_panics.rs` (`3` tests on panics) | New | In processes of their own, because Rust has one panic hook for all threads. Panics that are caught do not add up when nobody reads |
| `zenon-node` `zenon::tests::a_fatal_failure_is_recorded_before_it_is_logged` | New | Also that it is logged once, and at every level |
| `zenon-app` `cli_smoke::a_stderr_that_nobody_reads_does_not_stop_the_node` | New | `znnd` with a full pipe: a failed start, one signal, two signals |

`scripts/mutations/p0b.json` has the new mutations `log_*` (`21`), `protocol_ends_the_process_without_a_word` and `go_float_*`, `go_duration_*`, `p7.json` `node_fatal_failure_is_{logged_first,only_an_error,logged_again}` and `znnd_*_past_the_logger`.

What somebody else sends is no error of this node. `go-zenon-v1` writes one warning when it quarantines a peer for its momentums, one when a sync session ends early, and nothing about a refused block. Here a momentum that does not chain, a refused account-block and a wrong signature sent to the bridge were errors. They are lines of level debug now, and the quarantine is the warning. A pending block in whose place another one was confirmed is a warning too.

| Test | Verdict | Reason and replacement |
|---|---|---|
| `zenon-node` `rpc::server::tests_go_parity_2::test_what_a_client_sends_is_logged_at_debug` | New | A batch with too long an answer and a WebSocket from a foreign page were warnings. The RPC server of go-zenon-v1 only logs what crashes |
| `zenon-node` `protocol_mock_tests::test_insert_chain_what_a_peer_serves_is_no_error_of_this_node`, `zenon-chain` `account_pool::tests::a_confirmed_block_other_than_the_pending_one_is_no_error` | New | |
| `zenon-protocol` `handler_lifecycle_test::reject_peer_quarantines_only_on_side_chain_rejection`, `zenon-vm` `bridge::tests::bridge_wrap_update_unwrap_redeem_and_dp_sig_length_rules` | Extended | The warning about a quarantined peer, and the level of a wrong signature |

New mutations: `p6.json` `protocol_{gap_in_a_batch,missing_parent,refused_block}_is_an_error` and `protocol_quarantine_is_no_warning`, `p2b.json` `pool_replaced_block_is_an_error{,_of_the_momentum}`, `p4.json` `vm_wrong_bridge_signature_is_an_error`, `p7.json` `rpc_long_batch_answer_is_a_warning` and `rpc_foreign_page_is_a_warning`.

The pillar of go-zenon-v1 logs nothing. Here a slot that had no time left, met a reorg or lost a block to one of somebody else wrote errors, and so did an event that came while the pillar stopped. Now a slot that ran out of time for its momentum is a warning, and the others are of level info. What fails in this node stays an error, also a momentum or block of its own that its verifier refuses, unless that is about blocks of others that came first. A lost chain has the one line of its own.

| Test | Verdict | Reason and replacement |
|---|---|---|
| `zenon-pillar` `errors::tests::only_a_failure_of_this_node_is_an_error`, `manager_gate_test::only_what_is_wrong_with_the_node_is_logged_as_an_error` | New | The second failed before |

`pillar.json` has 13 new mutations for it: `pillar_{end_of_the_slot,block_of_somebody_else,refused_block,refusal_after_a_block_of_somebody_else,momentum_after_another,event_during_the_stop}_is_an_error`, `pillar_{failure_of_the_node,refused_momentum_of_this_node}_is_no_error`, `pillar_{late_momentum,missed_slot}_is_no_warning`, `pillar_{stop_of_the_node,failure_in_a_late_slot}_is_a_warning` and `pillar_lost_chain_is_a_missed_slot`.

### 17.8 `libznn` (rows `#12`, `#14`)

`zenon-app` `src/controller.rs` is the controller of `go-zenon-v1`'s `cmd/libznn`. `tools/go-v1-cli` recorded `tests/fixtures/go_v1_libznn.json`: what that library answers and prints for configurations that start no node.

| Test in `zenon-app` | Verdict | Reason and replacement |
|---|---|---|
| `manager_libznn::tests::libznn_manager_start_and_stop_roundtrip`, `libznn_empty_manager_stop_is_noop` | `PORTED -> controller::tests::one_node_runs_at_a_time` | `LibznnManager` had no user; the new test goes through the controller of the library, also for a stop without a node |
| `libznn::tests::test_libznn_nodes_never_exit_the_host_process` | `PORTED -> controller::tests::a_node_that_had_to_stop_makes_room_for_another` | The controller cannot build another kind of node; the test halts a running one and starts the next |
| `libznn::tests::host_config_is_read_like_go_v1` | Split | The texts of errors moved to `controller::tests::refused_configurations_are_answered_like_in_go_v1`, with more cases |
| `libznn::tests::a_panic_ends_at_the_boundary` | New | A panic leaves a line on stderr like in `go-zenon-v1` |
| `tests/libznn_host.rs` `run_node_ignores_the_arguments_of_the_host` | New | The test program is a host with arguments that `znnd` does not know |

`scripts/mutations/p7.json`: `libznn_config_error_has_no_origin` and `app_libznn_controller_never_exits` have new anchors or tests, and `libznn_reads_the_arguments_of_the_host`, `libznn_failed_start_is_silent`, `libznn_stopped_node_keeps_the_slot`, `libznn_starts_a_second_node` and `libznn_stop_without_a_node_is_announced` are new.

### 17.9 The Programs `znnd` and `genesishash` (rows `#6`-`#10`, `#13`, `#17`, `#72`)

`zenon-app` `src/cli.rs` is the `main.go` of `cmd/znnd` in `go-zenon-v1`. `tools/go-v1-cli` recorded `tests/fixtures/go_v1_cli.json` from its programs: exit code, stdout and stderr for `88` command lines, among them the help with every flag, and for `3` ways to end a node with signals.

| Test in `zenon-app` | Verdict | Reason and replacement |
|---|---|---|
| `cli::tests` `test_run_with_config_{parses_explicit_options, already_running_returns_error, start_does_not_block, second_start_preserves_first_node}`, `test_stop_clears_node_manager` | `PORTED -> controller::tests::one_node_runs_at_a_time` | `AppController` had only `libznn` as a user, which has the controller of `go-zenon-v1` |
| `test_run_with_config_{invalid_options_returns_error, failed_start_leaves_node_manager_none}` | `PORTED -> controller::tests::refused_configurations_are_answered_like_in_go_v1` | It has a missing genesis file and looks that no node is left |
| `test_run_with_config_process_args_have_no_effect` | `PORTED -> tests/libznn_host.rs` `run_node_ignores_the_arguments_of_the_host` | A real host with arguments |
| `test_new_node_manager_from_config_resolves_empty_wallet_path` | `PORTED -> config::tests::default_wallet_directory_follows_the_data_directory` | `Node::new` normalizes the settings itself |
| `test_new_node_manager_cli_context_still_works` | `PORTED -> tests/cli_smoke.rs` `signals_end_a_node_like_go_v1` | It starts and stops a node with the program |
| `test_run_args_already_running_preserves_first_manager` | `OBSOLETE (the program runs one node and ends)` | `controller::tests::one_node_runs_at_a_time` for the library |
| `only_the_znnd_binary_builds_nodes_that_exit_the_process`, `test_run_with_config_builds_a_node_with_the_controller_policy`, `manager::tests::znnd_exits_with_status_2_and_every_other_constructor_returns_errors` | `PORTED -> cli::tests::{a_node_that_cannot_go_on_ends_with_2, a_chain_that_is_not_safe_ends_with_2}`, `controller::tests::a_node_that_had_to_stop_makes_room_for_another` | No node ends the process any more: it stops, and `znnd` ends with `2` afterwards. That is so whenever the failure comes, also during a start or a stop that has another reason |
| `test_cli_subcommands_version_and_license`, `action_version::tests::format_version_includes_expected_fields`, `flags::tests::defaults_match_go_flag_values`, and in `tests/cli_smoke.rs` `znnd_version_smoke`, `znnd_version_flags_match_go_urfave_format`, `znnd_single_dash_bool_int_and_64bit_flags_smoke`, `znnd_help_and_unknown_command_smoke` | `PORTED -> tests/cli_smoke.rs` `programs_answer_like_those_of_go_v1` | They expected the output of `go-zenon`. Their command lines are among the recorded ones |
| `action_license::tests::write_license_matches_go_text` | `PORTED -> tests/cli_smoke.rs` `znnd_license_smoke` | The text is the same, the program prints it |
| `config::tests::test_make_config_does_not_reveal_producer_password`, `tests/cli_smoke.rs` `config_without_config_flag_ignores_the_working_directory`, `znnd_lowercase_config_json_end_to_end` | Changed | The settings are in the log only, no longer on stdout |
| `flags::tests::no_flag_is_set_by_default`, `tests/cli_smoke.rs` `znnd_refuses_an_argument_that_is_not_utf8` | New | |
| `controller::tests::{a_failure_is_reported_whenever_it_comes, a_failure_stops_no_other_node}` | New | The host learns of a failure during a start or a stop too |
| `cli::tests::a_failure_while_the_stop_waits_for_rpc_ends_with_2`, `tests/cli_smoke.rs` `a_second_signal_ends_a_stop_that_waits_for_rpc` | New | A stop that waits for an RPC client (§21) still learns of a failure, and a second signal still ends the process with `1` |
| `cli::tests::a_halted_chain_ends_the_node_with_2`, `controller::tests::a_pillar_that_loses_its_chain_stops_its_node` | New | The pillar cannot store its own momentum, or an import before it left the chain in an unknown state (§19, §22), while the node runs or stops: one line of level crit, exit code `2` from `znnd`, one line from `libznn`. The chain keeps the node neither from stopping nor from starting again |

In `zenon-node`, `return_error_fatal_policy_records_first_failure_and_halts` and `test_p7_fatal_watcher_stops_return_error_node` are now `fatal_handler_records_first_failure_and_halts` and `test_p7_fatal_watcher_stops_the_node`, since there is no `NodeFatalPolicy` to choose. `node::errors::tests::only_an_uncertain_chain_and_an_unknown_active_spork_are_fatal` is new, and `start_fails_closed_when_an_unimplemented_spork_is_active_at_the_frontier` also checks that a spork from the genesis is not among them. `zenon-chain` `error::tests::a_shared_error_says_that_the_chain_is_uncertain` is new.

`scripts/mutations/p7.json` has the new mutations `znnd_*` (`10`), `libznn_failure_*` (`4`), `node_unknown_genesis_spork_is_fatal` and `node_halted_chain_is_not_fatal`. `app_znnd_fatal_policy_exit_2` and `app_libznn_controller_never_exits` moved with the code. `app_run_with_config_already_running_guard` was the same as `libznn_starts_a_second_node` and is gone. In `p0b.json`, `wallet_slip0010_allows_non_hardened` has the anchor it lost with section 17.5.

### 17.10 An Unknown Spork Stops the Running Node (rows `#162`, `#182`)

`go-zenon-v1` stops the node when a momentum, from a peer or its own, needs a spork that it does not know. Here only `CanonicalStateUncertain` did that.

| Test in `zenon-protocol` | Verdict | Reason and replacement |
|---|---|---|
| `chain_bridge::tests::insert_chain_calls_fatal_on_unimplemented_active_spork`, `handler_lifecycle_test::broadcaster_create_momentum_calls_fatal_on_unimplemented_active_spork` | New | Written on two branches; these are the ones of §19 |
| `chain_bridge::tests` `insert_chain_restores_the_own_branch_before_an_unimplemented_spork_stops_the_node` | New | |
| `attribution::tests::failures_of_this_node_have_no_culprit`, `downloader::tests::session_test::local_import_failure_blames_nobody` | Extended | Two more failures: no peer is dropped for a spork that this node does not know or a chain that it could not restore, also if the error is tagged as a rejection |

`zenon-node` `node::tests::test_p7_fatal_watcher_stops_the_node` is now `a_node_that_cannot_go_on_is_stopped_by_who_runs_it`. The node stopped itself as well as being stopped by `znnd` or the controller of `libznn`, and whoever came second did not learn the error of the stop. In `go-zenon-v1` only those two stop it. The test still checks what is stopped and that the failure stays readable. Mutation `node_error_of_the_stop_is_lost` replaces `node_fatal_watcher_stops_return_error_node`, whose code is gone.

`scripts/mutations/p6.json` has the new mutations `protocol_{chain_bridge,broadcaster}_goes_on_with_an_unknown_spork` and `protocol_downloader_blames_a_peer_for_an_{unknown_spork,uncertain_chain}{,_in_a_session}`.

An uncertain chain has one meaning in every crate: `ChainError::is_canonical_state_uncertain` also takes the refusal of an admission after it (`AdmissionHalted`), as `ErrAccountPoolAdmissionHalted` wraps `ErrCanonicalStateUncertain` in `go-zenon-v1`, and the pillar asks `ChainError::is_fatal_state` instead of having a list of its own. `zenon-chain` `error::tests::a_shared_error_says_that_the_chain_is_uncertain` is extended by it and failed before. `p2b.json` has the new mutation `chain_admission_after_a_lost_chain_is_not_uncertain`.

The pillar starts after the RPC servers and before the P2P server, as in `Node.startLocked`. Before, it started with the chain, so that a node whose RPC port was taken could still have made a momentum. New: `zenon-node` `node::tests::the_pillar_starts_between_rpc_and_p2p`, which failed before, and `zenon::tests::the_pillar_is_started_on_its_own`; `p7.json` `node_pillar_starts_before_rpc` and `node_pillar_never_starts`.

A start that fails stops the node in the order of `Node::stop`, as `Node.Start` calls `stopLocked`: the pillar first. It stopped the pillar after RPC, which waits for its clients, so that a node without a P2P server could still have made a momentum. `the_pillar_starts_between_rpc_and_p2p` now sees RPC answer while the pillar stops, which failed before, and `test_p7_stop_order_producer_then_rpc_then_storage` learns the address of the RPC server from its stub. New mutation: `p7.json` `node_failed_start_stops_rpc_before_the_pillar`.

### 17.11 The Config File (row `#9`)

`tools/go-v1-cli` has `34` more command lines, with config files that are missing, a directory, a link, unreadable, no settings, or open to others than the owner. `programs_answer_like_those_of_go_v1` compares them; `16` had another answer before.

| Test in `zenon-app` `config::tests` | Verdict | Reason and replacement |
|---|---|---|
| `test_config_dangling_symlink_implicit_config_is_an_error` | Changed: `.._is_the_default` | `go-zenon` looks for the link itself. `go-zenon-v1` takes what `open` says, for which a link to nothing is a missing file |
| `test_config_missing_implicit_config_is_only_a_warning` | Changed: `.._is_the_default` | `go-zenon-v1` says nothing about it |
| `tilde_in_the_data_and_config_flags_is_the_home_directory` | Changed | The text of the error is the one of `go-zenon-v1` |

`scripts/mutations/p7.json` has the new mutations `app_password_warning_*`; `app_explicit_missing_config_is_error` and `app_config_file_is_looked_up_in_the_uncleaned_directory` moved with the code.

### 17.12 Settings of the Network (rows `#74`, `#80`)

- `zenon-node` `config::tests::peers_are_told_the_configured_name` is new: the hello has `Name` without our version before it. A node of `go-zenon-v1` that dialed ours saw the same name in `stats.networkInfo`. Mutation `node_name_with_the_version`.
- Hosts to listen on: `tools/go-v1-config` records where `net.Listen` of Go is for `27` hosts, and the parts of `net.SplitHostPort`. An IPv6 address in brackets, which `go-zenon` accepts, is an error in `go-zenon-v1`; `[]` means all addresses; `localhost` is the IPv4 one.

| Test | Verdict | Reason and replacement |
|---|---|---|
| `zenon-node` `config::tests::{test_http_endpoint_join_host_port, test_ws_endpoint_join_host_port, test_join_host_port_malformed_brackets, test_normalize_listen_host}` | Removed | They pinned `normalizeListenHost` of `go-zenon`, which `go-zenon-v1` does not have. `node::tests::test_listener_takes_the_addresses_that_go_takes` (21.2) compares the same hosts and more with the recorded ones, on real listeners |
| `zenon-node` `node::tests::{test_set_listen_addr_malformed_brackets, test_set_listen_addr_malformed_host_keeps_previous_endpoint, test_set_listen_addr_join_host_port}` | Changed | `[::1]` and `[::]` are malformed now. `[]` is not: it is no host, which the listener takes as all addresses |
| `zenon-common` `go_net::tests::hosts_and_ports_are_joined_and_split_like_in_go` | New | |
| `zenon-p2p` `legacy::server::tests::listening::hosts_are_listened_on_like_in_go_v1` | New | TCP and UDP socket for each of the hosts |
| `zenon-common` `go_net::tests::all_addresses_are_those_of_ipv4_on_a_machine_without_ipv6`, `zenon-p2p` `legacy::server::tests::listening::a_port_that_is_none_is_refused` | New | `go_listen` is the only function that listens for a host of the settings, for RPC and for the legacy network. RPC used to refuse `::` without IPv6, and the legacy network had a text of its own for a port out of range |
| `zenon-common` `go_net::tests::an_address_needs_no_port_but_a_good_one` | New | An empty port is any port, and the errors for a UDP socket name `udp`, as from Go |
| `zenon-node` `node::tests::test_listener_takes_the_addresses_that_go_takes`, `zenon-p2p` `legacy::server::tests::listening::hosts_are_listened_on_like_in_go_v1` | Changed | They ask first what the machine has. Both pass on Linux with IPv6, with `disable_ipv6=1`, with `bindv6only=1` and without IPv6 sockets, where all addresses are `0.0.0.0` |

Mutations `go_net_*`, `node_rpc_listens_locally_for_empty_brackets`, `p2p_listens_on_a_mapped_address_as_ipv6` and `p2p_looks_up_an_empty_host`.

- `zenon-node` `node::tests::directories_of_the_peer_stores_are_there_from_the_start` is new. `go-zenon-v1` opens the stores of both backends before it reads the genesis, so a `PeerstoreDir` that cannot be used stops the start. Before, a broken `libp2p-peerstore` showed only when the spork became active. Mutations `node_starts_without_the_peer_directories` and `node_creates_a_peer_directory_without_a_name`.
- `zenon-node` `config::tests::cache_sizes_reach_the_store` has one more case: a configured `HotCacheBytes` is capped also where `SharedCacheBytes` is not set (`resolvePebbleSizing`). Mutation `node_hot_cache_is_capped_by_a_configured_shared_cache_only`.
- `zenon-common` `go_fmt::tests::errors_of_the_system_are_worded_like_in_go` is new. Go takes the text of a system error on Windows from `FormatMessage`, with its capital letter and full stop; the lower case is that of its own table for the other systems. The case for Windows is written from Go's source (`syscall_windows.go`) and was only compiled, not run.

### 17.13 Follow-Ups (`fix/cli-rpc-followups`)

A start of the node that fails in its core is taken back too, as `Node.Start` of go-zenon-v1 does for every step. `zenon-node` `node::tests::test_unwind_start_does_not_deadlock` has this case next to that of P2P, and failed before. Mutation: `p7.json` `node_failed_start_is_not_taken_back`.

`zenon-app` `libznn::tests::a_runtime_that_does_not_start_is_an_answer` is new. With `TOKIO_WORKER_THREADS=0` tokio panics, which ended the host of `libznn` with an abort. Mutation: `p7.json` `libznn_panic_of_the_runtime_ends_the_host`.

`zenon-node` `rpc::server::tests_ws::a_reply_that_a_stop_ends_does_not_keep_back_the_close_frame` is new. A reply that waited for its turn when the server stopped gave the connection up, and with it the close frame with 1001 that go-zenon-v1 sends. It failed before in every run, as the reply acts inside the cancellation. Mutation: `p7.json` `rpc_ws_ended_reply_keeps_back_the_close_frame`.

`IPV6_V6ONLY`. New: `zenon-common` `go_net::tests::all_addresses_include_those_of_ipv4` turns the option on, as some systems do, and finds it off. `zenon-p2p` `discover::table::tests::ipv4_and_ipv6_may_need_a_socket_each` has discovery on two sockets, which it needs on such a system, because a UDP socket of the standard library is bound when one gets it. Changed: `zenon-node` `node::tests::test_listener_takes_the_addresses_that_go_takes` no longer asks whether `[::]` takes IPv4 on this system: it has to. That test and `zenon-p2p` `wildcard_tcp_listener_dual_stack_and_sorts_peer_caps` and `wildcard_udp_listener_dual_stack_ipv4_and_ipv6` also run in CI with `net.ipv6.bindv6only=1`, where the latter two failed before.

Tests that asked for more than they are about. Changed: `zenon-node` `node::tests::{test_ws_silent_connections_of_one_ip_leave_room_for_another, test_start_rpc_takes_one_port_of_two_hosts}` take `127.0.0.2` as the second address on a machine without IPv6. `zenon-p2p` `wildcard_tcp_listener_dual_stack_and_sorts_peer_caps` and `wildcard_udp_listener_dual_stack_ipv4_and_ipv6` use `[::1]` if there is one; that `[::]` can be listened on does not say so. `zenon-app` `cli_smoke::programs_answer_like_those_of_go_v1` leaves out the case with an unreadable file for a user who can read it (root), who gets another answer from go-zenon-v1 too; `a_second_signal_ends_a_stop_that_waits_for_rpc` waits for `100 Continue`, so the server has the request when the signal comes. `rpc::server::tests_timeout::a_call_waits_for_a_thread_no_longer_than_it_has_time` lowers the limit only after the first call has its thread. `rpc::api::subscribe::tests::test_account_block_events_order_and_repeats` builds its chain of blocks without a copy for each level. In `pillar_tests.rs`, `a_slot_that_waited_too_long_for_the_insert_lock_builds_nothing` moves the clock once the slot has passed its first look at it, not after 200 ms, and `a_momentum_is_built_and_inserted_under_one_lock` asks for the lock while the momentum is built, where it had slept 50 ms for another thread to try.

New: `zenon-common` `tests/build_script.rs::a_commit_is_noticed_in_every_checkout` commits to a repository and to a worktree of it, also with packed refs, without a log and on no branch, and finds that a file has changed which `build.rs` tells cargo to watch.

Changed: `zenon-app` `libznn::tests::a_runtime_that_does_not_start_is_an_answer` also starts the library where no thread has room for its stack, so there is none for the log; `a_panic_ends_at_the_boundary` has a panic whose value panics again when it is dropped. New: `zenon-common` `tests/log_panics.rs::a_process_without_a_thread_for_the_log_goes_on`: the panic hook is not set without the thread that it needs. The first and the last ended with SIGABRT before.

New: `zenon-common` `tests/build_script.rs::the_commit_of_another_repository_is_not_ours`: sources from an archive that are unpacked in a repository got its commit as their own. `a_commit_is_noticed_in_every_checkout` now also says what is not noticed: the first commit after `git pack-refs` where git keeps no log. Mutation: `p7.json` `build_script_takes_the_commit_of_any_repository_above`.

New: `zenon-p2p` `discover::table::tests::the_port_of_ipv6_is_that_of_ipv4`: where IPv4 needs a socket of its own, a port that is taken for it is held until there is another, `PermissionDenied` is such an answer too, and a machine without IPv4 does with one socket. `ipv4_and_ipv6_may_need_a_socket_each` gets its sockets the same way, so its own loop, without an end on a machine without IPv4, is gone. Mutations: `p7.json` `p2p_discovery_{asks_for_a_port_it_has_just_given_back,needs_ipv4,changes_a_port_that_is_set}`.

Changed: `zenon-node` `node::tests::test_unwind_start_does_not_deadlock` asks for the error of the part that failed. `pillar_tests` `a_momentum_is_built_and_inserted_under_one_lock` has no thread any more: it began after the slot as a rule, and could only have found that the broadcaster of the mock gives its lock away. That the pillar builds under the lock is seen without it.

A machine without IPv4 or IPv6, or one that forbids a family, is told from one where something has run out by a bare socket of each family. `zenon-common` `go_net::tests::all_addresses_are_those_of_ipv4_on_a_machine_without_ipv6` (changed) has the listener for all addresses, with every combination of the two answers that counts; `a_descriptor_that_gets_free_hides_no_family` (new) has answers that change in between. `zenon-p2p` `discover::table::tests::the_port_of_ipv6_is_that_of_ipv4` (changed) has the second socket of discovery, also where IPv4 is forbidden with the error of a port that is taken. `discover::table::tests::a_listener_that_may_lack_ipv4_is_an_error` (new) listens in a process that has no descriptor left, one or enough. No unit test makes the system refuse a family; that was tried in a Linux container. Mutations: `p7.json` `go_net_{takes_a_lack_of_anything_for_one_of_ipv6,does_not_ask_for_a_bare_socket,asks_for_the_family_in_question_first,listener_may_quietly_lack_ipv4}`, `p2p_discovery_{gives_up_at_a_port_that_windows_keeps,takes_a_lack_of_anything_for_one_of_ipv4,looks_for_a_port_where_ipv4_is_forbidden,may_quietly_lack_ipv4}`; `go_net_takes_ipv4_alone_if_ipv6_is_not_permitted` has a new place.

Changed: `zenon-common` `tests/build_script.rs::the_commit_of_another_repository_is_not_ours` also has the crate where `cargo vendor` puts it, two directories below the root of another repository, and one in which it is found as the crate of a checkout and of a worktree. Mutation: `p7.json` `build_script_takes_the_commit_of_who_vendors_it`.

## 18. go-zenon-v1 Sync: Account Pool, Reorg Fence & Spork Gate (On `dev` `f46fa25`)

Behaviour follows go-zenon-v1 `dev` `5bc3368`. No test was deleted or ignored.

### 18.1 Changed Tests

| Test | Crate / file | Old expectation | New expectation and why |
|---|---|---|---|
| `momentum_pool::tests::add_momentum_transaction_pop_fails_is_unrecoverable` (`#24`) | `zenon-chain` `src/momentum_pool.rs` | A corrupt spork record failed after staging, then the rollback failed | go-zenon-v1 #131 checks sporks before staging, so the post-staging failure is now a corrupt pillar record (delegation index). Same `CanonicalStateUncertain` and `source()` assertions |
| `momentum_pool::tests::add_momentum_transaction_stopped_store_and_post_stage_rollback_error` (`#24`) | `zenon-chain` `src/momentum_pool.rs` | Case 2 used an unimplemented spork as the post-staging failure | Same reason and same replacement; also asserts the rollback error itself |
| `momentum_pool::tests::add_momentum_transaction_unimplemented_spork_rolls_back` (`#24`) | `zenon-chain` `src/momentum_pool.rs` | Read the durable frontier that the rollback's own drain had flushed | The refused insert commits nothing, so the test drains its seed first; also pins go-zenon-v1's error text |
| `chain_bridge::tests::insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain` | `zenon-protocol` `src/chain_bridge/tests.rs` | Reached `CanonicalStateUncertain` through an unimplemented spork | Reaches it through a refused timestamp index update; assertions unchanged |
| `tests::handler_lifecycle_test::broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain` | `zenon-protocol` `src/tests/handler_lifecycle_test.rs` | Same | Same |
| `account_pool::tests::replacement_and_duplicate_accepted_at_cap` (`#19`) | `zenon-chain` `src/account_pool_tests.rs` | Resubmitting a pending block returned `Ok` | go-zenon-v1 #146 reports it as `BlockAlreadyInPool`; still not counted against the cap and nothing changes |
| `account_pool::tests::add_keeps_first_variant_of_same_identifier` (`#19`) | `zenon-chain` `src/account_pool_tests.rs` | The second variant returned `Ok` without being stored | Same error; still asserts that the first variant is kept |
| `account_pool::tests::duplicate_pending_descendant_is_noop_in_forced_and_non_forced_add` (`#19`) | `zenon-chain` `src/account_pool_tests.rs` | Both modes returned `Ok` | The non-forced mode reports `BlockAlreadyInPool`; the pool stays untouched in both modes |
| `account_pool::tests::batched_receive_against_competing_chain` (`#19`) | `zenon-chain` `src/account_pool_tests.rs` | The competing receive lost on hash priority | A pending contract block with a changes hash is immutable, so the error is `EmbeddedBlockImmutable`; the same block stays |
| `account_pool::tests::refuses_insert_forking_inside_atomic_batch_without_mutating_pool` (`#19`) | `zenon-chain` `src/account_pool_tests.rs` | Error text "previous inside atomic batch" | go-zenon-v1 returns `AccountBlockGap` for every block that does not link; the untouched-pool assertions are unchanged |
| `account_pool::tests::unreadable_acknowledgement_kept` (`#19`) | `zenon-chain` `src/account_pool_tests.rs` | Acknowledged height 90, below the enforcement height 100 | go-zenon-v1 calls that stale without reading history, so the test now acknowledges height 120 at frontier 150, which does need the unreadable state |
| `bend_laws` harness `PlasmaHarness::do_submit` | `zenon-node` `tests/bend_laws.rs` | Submitted underpriced blocks through the pool's normal admission | The pool now refuses those (go-zenon-v1 #146). The model's `Submit` means "is pending", so the harness checks that the refused block really is underpriced and then adds it the way a momentum does. No law, model, mutant or pinned evidence changed |
| `rpc::api::publish_tests::block_already_in_the_pool_is_accepted_without_inserting_it_again` | `zenon-node` `src/rpc/api/publish_tests.rs` | Counted the mock broadcaster's `AccountBlockInserted` events | go-zenon-v1 #107 inserts a published block through its admission attempt, not through the broadcaster, so the test counts the pending blocks |

The error variants `PlasmaRatioIsWorse`, `HashTieBreak` and the generic `FailedToAddAccountBlockTransaction`
refusals were replaced by go-zenon-v1's sentinels; assertions that only name a variant
(`zenon-chain` `src/account_pool_tests.rs`, `zenon-node` `tests/chain_tests.rs`) follow the rename.

### 18.2 Net-New Tests

| Test | Crate / file | What it binds |
|---|---|---|
| `check_that_fails_in_the_middle_of_a_reorg_is_repeated` | `zenon-node` `tests/reorg_pool_tests.rs` | A check that fails while a reorg has taken away the block it builds on is no answer: `Chain::admit_account_block` repeats it, and the block gets in. This is the case that made `blocks_admitted_between_reorgs_are_never_lost` fail now and then, whose helper returns the error since then instead of unwrapping it |

## 19. go-zenon-v1 Sync Port: Retired Downloader Tests

go-zenon-v1 `5bc3368` replaced the upstream downloader (ancestor search, hash loop, block loop, reputation queue) with multi-peer windowed sessions (`internal/protocol/downloader.go`), and the port follows it. The tests below drove the removed parts. Each lists what tests the behaviour now; paths are relative to `crates/zenon-protocol/src/`, targets to `downloader/tests/`, `tests/` or `fetcher/`.

### 19.1 Retired Tests (78)

| File | Tests | Behavioural replacement |
|---|---|---|
| `downloader/peer.rs` | `idle_peers_randomizes_equal_reputation_ties_and_preserves_order` | v1 has no reputation; a request goes to a healthy peer with a free slot, equal ones in turn: `readiness_test::sync_peer_is_the_highest_and_equals_take_turns`, `session_test::session_attributes_each_momentum_to_its_deliverer` |
| `downloader/queue.rs` | `deliver_rejects_extreme_heights_without_overflow_panic` | `session_test::extreme_heights_do_not_overflow`, `delivery_test::forged_helper_block_blames_only_its_deliverer` |
| `prque.rs` | `prque_pops_in_priority_order`, `prque_reset`, `prque_tie_order_matches_go_heap`, `prque_negative_priorities_lowest_number_first` | The priority queue is gone; heights are the keys of a `BTreeMap`: `cache_test::count_limit_evicts_the_highest_first`, `session_test::missing_momentum_does_not_deadlock_a_full_cache` |
| `downloader/tests/ancestor_test.rs` | `find_ancestor_long_fork`, `find_ancestor_recent_fork`, `find_ancestor_short_chain` | v1 has no ancestor search: a session starts behind the local head and looks back 30 momentums once. `fork_test::{fork_is_adopted_in_one_session_at_every_depth, too_deep_a_fork_drops_the_origin}` |
| `downloader/tests/ancestor_test.rs` | `find_ancestor_fresh_node` | `session_test::session_attributes_each_momentum_to_its_deliverer` (starts at genesis) |
| `downloader/tests/ancestor_test.rs` | `find_ancestor_oversized_reply`, `find_ancestor_clipped_reply`, `find_ancestor_window_origin` | `session_test::{overlong_hash_list_is_cut_to_its_end, known_hashes_count_as_progress_once}` |
| `downloader/tests/ancestor_test.rs` | `find_ancestor_peer_below_window`, `find_ancestor_reply_outside_window` | `session_test::{hash_list_without_anything_new_drops_the_origin, verdict_on_the_hash_list_drops_the_origin}` |
| `downloader/tests/hash_fetch_liveness_test.rs` | `hash_fetch_queue_full_flag_reaches_block_fetcher`, `block_fetch_completes_after_queue_full`, `hash_fetch_stop_flag_released_by_cancel`, `synchronise_clears_stale_continuation_flag` | The two loops and the flag between them are gone; one task plans both. `session_test::{requests_and_batches_keep_their_limits, second_session_is_refused}` |
| `downloader/tests/hash_fetch_liveness_test.rs` | `block_fetch_completes_after_empty_reply` | `session_test::rest_of_a_partial_reply_is_requested_at_once`, `delivery_test::ambiguous_empty_reply_answers_no_request` |
| `downloader/tests/hash_fetch_liveness_test.rs` | `hash_fetch_truncates_oversized_reply` | `session_test::overlong_hash_list_is_cut_to_its_end` |
| `downloader/tests/import_deferred_test.rs` | `import_deferred_preserves_peer_and_retries_after_expiry`, `import_deferred_aborts_on_cancel_and_terminate`, `import_deferred_retries_unsliced_batch_on_non_zero_index` | A deferred import keeps its momentums in the session and goes on where it stopped, once per momentum: `deferral_test` (9 tests), `sync_test::local_import_failure_keeps_the_serving_peer` |
| `downloader/tests/import_failure_test.rs` | `process_drops_the_peer_an_import_failure_belongs_to` | `session_test::{altered_bytes_are_blamed_on_their_deliverer, forged_signature_found_at_import_is_blamed_on_the_helper, verdict_on_the_hash_list_drops_the_origin}` |
| `downloader/tests/import_failure_test.rs` | `own_imports_do_not_count_as_the_local_chain_moving` | `session_test::batch_that_became_canonical_keeps_the_origin`, `fork_test::fork_shorter_than_advertised_is_not_adopted` |
| `downloader/tests/import_failure_test.rs` | `batch_verdict_follows_the_session_that_requested_the_batch` | Every session owns its importer and joins it before it returns: `session_test::stop_waits_for_a_running_import` |
| `downloader/tests/processing_test.rs` | `processing_covers_the_import_handoff` | `readiness_test::running_import_blocks_production` |
| `downloader/tests/session_end_test.rs` | `end_session_releases_late_delivery`, `delivery_before_first_session_is_released`, `delivery_aborts_when_peer_closes` | A delivery takes a lock and never waits on a channel: `delivery_test::{unsolicited_replies_cost_no_verification, request_must_outlive_verification}`, `session_test::session_ends_when_its_origin_leaves` |
| `downloader/tests/session_end_test.rs` | `synchronise_ends_session_on_return` | `session_test::{second_session_is_refused, local_import_failure_blames_nobody}` |
| `downloader/tests/stall_test.rs` | `block_fetch_withheld_head_ends_session`, `block_fetch_omitted_head_cache_full`, `synchronise_cache_full_stall_no_drop` | `session_test::{missing_momentum_does_not_deadlock_a_full_cache, invented_hashes_are_asked_of_nobody_else, stalled_origin_stays_connected}` |
| `downloader/tests/stall_test.rs` | `block_fetch_no_stall_while_import_busy`, `block_fetch_long_import_resets_stall_window`, `synchronise_stall_drop_gated_on_in_flight`, `block_fetch_stall_captures_in_flight` | `session_test::slow_import_is_not_a_stall` |
| `downloader/tests/stall_test.rs` | `block_fetch_progress_resets_stall_timer`, `block_fetch_no_stall_when_idle`, `block_fetch_dead_state_guard`, `queue_no_progress` | `session_test::{stalled_origin_stays_connected, known_hashes_count_as_progress_once}` |
| `downloader/tests/stall_test.rs` | `block_fetch_import_frees_capacity_during_pass` | `session_test::{missing_momentum_does_not_deadlock_a_full_cache, requests_and_batches_keep_their_limits}` |
| `downloader/tests/mod.rs` | `end_to_end_synchronise_and_terminate` | `session_test::{session_attributes_each_momentum_to_its_deliverer, stop_waits_for_a_running_import}` |
| `tests/readiness_test.rs` | `ready_to_produce_not_enough_peers_blocks`, `ready_to_produce_caught_up_is_ready` | `readiness_test::{reaching_min_peers_starts_the_window, sync_info_covers_the_running_session}` |
| `tests/readiness_test.rs` | `ready_to_produce_unverified_advertisement_holds_only_for_window`, `ready_to_produce_ancestor_search_sessions_do_not_hold_past_window`, `ready_to_produce_sessions_that_import_nothing_do_not_hold_past_window` | `readiness_test::{lying_peer_does_not_stop_production, import_of_nothing_new_releases_production}` |
| `tests/readiness_test.rs` | `ready_to_produce_reconnect_does_not_renew_hold` | **Opposite on purpose.** v1 restarts the window whenever the number of peers reaches `MinPeers` from below, so that a node cut off for a while catches up before it produces: `readiness_test::reconnecting_starts_the_window_again`. Peers arriving while the minimum is met still renew nothing (`reaching_min_peers_starts_the_window`) |
| `tests/readiness_test.rs` | `ready_to_produce_removing_taller_peer_releases` | `readiness_test::sync_info_covers_the_running_session`, `readiness_test::backed_off_peers_still_count` |
| `tests/readiness_test.rs` | `ready_to_produce_download_import_restarts_window`, `ready_to_produce_running_session_holds_only_while_importing`, `ready_to_produce_blocks_at_every_handoff_stage`, `ready_to_produce_sees_worker_starting_between_reads`, `ready_to_produce_sees_import_that_finished_during_reads` | Readiness reads one locked state, so there is no hand-off to miss: `readiness_test::{running_import_blocks_production, held_fork_does_not_block_production, import_of_nothing_new_releases_production}` |
| `tests/unproductive_peer_test.rs` | `syncer_passes_over_unproductive_best_peer`, `unproductive_session_backs_off_and_expires`, `sync_peer_nil_when_all_passed_over`, `unproductive_session_blame` | `session_test::stalled_origin_stays_connected`, `readiness_test::{backed_off_peers_still_count, sync_peer_is_the_highest_and_equals_take_turns}` |
| `tests/unproductive_peer_test.rs` | `gossip_imported_while_best_peer_is_ahead`, `children_of_the_head_are_imported_while_syncing` | `announce_test`, `fetcher::tests` (admission by `is_synced` and by child of the head) |
| `tests/unproductive_peer_test.rs` | `productive_session_keeps_peer`, `session_overtaken_by_gossip_keeps_peer`, `session_one_ahead_not_judged`, `judgement_waits_for_pending_imports` | v1 judges no session as a whole. `session_test::batch_that_became_canonical_keeps_the_origin`, `sync_test::{sync_starts_below_min_peers, slow_peer_stays_connected}` |
| `tests/unproductive_peer_test.rs` | `session_with_other_peer_at_fault_keeps_origin`, `import_failure_after_complete_session_keeps_origin` | `session_test::{altered_bytes_are_blamed_on_their_deliverer, forged_signature_found_at_import_is_blamed_on_the_helper}` |
| `tests/unproductive_peer_test.rs` | `busy_downloader_keeps_peer` | `session_test::second_session_is_refused` |
| `tests/unproductive_peer_test.rs` | `syncer_recovers_gap_under_identity_churn`, `waiting_peer_served_before_returning_peers`, `equal_height_tie_goes_to_waiting_peer`, `mark_turn_stamps_served_connection_only` | v1 has no waiting list; equally high peers take turns: `readiness_test::sync_peer_is_the_highest_and_equals_take_turns` |
| `tests/unproductive_peer_test.rs` | `gap_gossip_requests_sync`, `fork_at_next_height_requests_sync`, `gap_from_peer_already_ahead_requests_sync` | The session loop looks for a higher peer every 250 ms and on every change, so no gossip has to ask for it: `sync_test::sync_starts_below_min_peers` |
| `tests/unproductive_peer_test.rs` | `synchronise_respects_min_peers` | **Opposite on purpose.** v1 syncs however few peers there are; only production waits for `MinPeers`: `sync_test::sync_starts_below_min_peers` |

### 19.2 Changed Expectations: Who Pays for a Failed Import

`internal/protocol/reorg.go` (`isValidationRejection`, `shouldBlacklistMomentumHash`) quarantines the peer for more failures than the upstream port did. Bend `sync_reorg` law 11 was restated with it.

`protocol_mock_tests.rs::test_insert_chain_content_count_at_the_plasma_budget` is unchanged in the end: `9ca7420` raised the last count of header checks from 0 to 1, and the merge `4f3ea8a` brought it back to 0, as the supervisor checks the header since then.

| Test | Before | Now |
|---|---|---|
| `sidechain_rejection::tests::rememberable_excludes_context_verdicts` | Returned unchanged: no quarantine | `rememberable_excludes_what_can_change`: the peer is quarantined, nothing is remembered; a missing parent is remembered if the momentum is what its hash names |
| `sidechain_rejection::tests::validation_failure_classification` | `MTimestampInTheFuture` is no verdict | It is one |
| `sidechain_rejection::tests::validation_failure_classification` | A failed execution or too little plasma is a verdict on the momentum | Moved to `account_block_failures_blame_the_body_or_nobody`: a failure of the delivered body, never remembered |
| `error::tests::error_predicates_and_anti_poisoning_contract` | A VM panic never quarantines | One from an account-block does |
| `pipeline::tests::c3_alternate_valid_signature_does_not_poison_candidate_hash_and_vm_panic_never_quarantines` | As above | `c3_alternate_valid_signature_and_vm_panic_do_not_poison_the_candidate_hash` |
| `chain_bridge::tests::insert_chain_empty_and_non_chaining_batches`, `protocol_mock_tests.rs::test_insert_chain_batch_that_does_not_chain_is_blamed_on_what_is_at_fault` | A batch that does not chain is blamed on a momentum that is not its hash, if there is one | Blamed on the break, and the peer is quarantined (`..._is_blamed_on_the_break`) |
| `protocol_mock_tests.rs::test_download_batch_that_does_not_chain_is_not_blamed_on_the_honest_supplier` | The origin that listed it is dropped | It is quarantined as well |
| `protocol_mock_tests.rs::test_insert_chain_shape_refusal_is_blamed_on_a_candidate_that_is_not_its_hash` | As above | `..._is_not_blamed_on_a_candidate_that_is_not_its_hash`: the shape is what counts |
| `protocol_mock_tests.rs::test_insert_chain_extension_refuses_unsigned_or_non_producer_before_applying_blocks` | The momentum is refused without a look at its parent | Its header is checked first, which looks up the parent and nothing else. No block is applied |
| `sidechain_rejection.rs::verdicts_on_an_uncommitted_body_are_not_remembered` (§14.2) | `AbPreviousMissing` on a tampered body is returned unchanged | It is held against the peer like the others. A verdict on the header is remembered even if the body is tampered |

### 19.3 Changed Expectations: Serving and Admitting Peers

| Test | Before | Now |
|---|---|---|
| `handler_decode_gather_tests.rs::gather_blocks_*` (8 tests) | Call `gather_blocks_for_reply`; a repeated hash counts as looked at | Call `build_blocks_reply` and decode what it would send; only different hashes count (`BuildBlocksResponse` `uniqueCount`). `gather_blocks_deduplicates_hashes`: 4 → 2 |
| `tests/handler_broadcast_test.rs::broadcast_queue_byte_budget` | The broadcast being written counts against the byte limit; one larger than the limit goes out when nothing is queued | Only what waits counts; one larger than the limit is refused (`enqueueWithLimitsLocked`, `Pop`) |

### 19.4 Changed Expectations: Faults of This Node

A `VmRunPanic` of a user block quarantines the peer that delivered it, so what this node can't read of its own state is `ExecError::Internal` now (go-zenon-v1 `vmerr.InternalError`).

| Test | Before | Now |
|---|---|---|
| `zenon-vm` `error::tests::exec_error_three_way_classification_contract`, `tests/bend_ledger.rs::bend_ledger_exec_error_3way_separation` (`N57`) | `NotFound`, `Closed` and other store errors besides I/O and corruption are `VmRunPanic` | They are `Internal` |
| `zenon-vm` `vm::tests::generate_embedded_receive_propagates_fatal_store_and_vm_run_panic_without_status2` | A closed store aborts the receive with `VmRunPanic` | It aborts with `Internal`; still no status-2 block |
| `zenon-vm` `supervisor::tests::generate_from_template_nil_{account,cache}_store_recovers` | `VmRunPanic` | `..._nil_{account,cache}_store_is_an_internal_error` |
| `zenon-vm` `supervisor::tests::all_7_supervisor_catch_unwind_boundaries_return_vm_run_panic_never_revert` | Boundary 3 is reached with a block whose previous does not exist, which is no panic | The block links to the account, and the injected verifier panic is what the boundary catches |
| `zenon-node` `verifier_context_test.rs::test_account_block_verifier_nil_frontier_store_returns_ma_missing` | A closed chain is a missing acknowledged momentum | `..._is_an_internal_error` |

New: `zenon-vm` `supervisor::tests::{missing_snapshots_are_internal_errors, a_stopped_chain_is_an_internal_error}`, `zenon-chain` `momentum_pool::tests::try_get_momentum_store_tells_missing_from_unreadable`; three more cases in `sidechain_rejection::tests::account_block_failures_blame_the_body_or_nobody`.

### 19.5 Changed Expectations: What Counts Against a Peer

| Test | Before | Now |
|---|---|---|
| `zenon-vm` `verifier::momentum::tests::content_verdicts_match_go_zenon_v1`, case "gap, tampered" | The verdict of the contiguity check is unmarked, also when a body was altered. It was held back until law 11 of `sync_reorg` followed go-zenon-v1 | The body is to blame, as for every other content check (`verifier/momentum.go:258-261`) |
| `zenon-consensus` `seal_verifier::tests::seal_verifier_valid_producer_and_pr350_error_classification` | A timestamp between two slots is a consensus error, which nobody is blamed for | `SealError::NoProducerElected`, and `verify_producer` answers `false`: the momentum is invalid (`engine/legacy_dpos.go:283-307`). The same without an active pillar or a momentum to elect from. A time before genesis stays an error |

New: `zenon-protocol` `chain_bridge::tests::insert_chain_writes_nothing_after_canonical_state_uncertain`, `pipeline::tests::reconcile_does_not_remember_a_verdict_on_the_body`; `zenon-node` `protocol_mock_tests.rs::{test_insert_chain_momentum_between_two_slots_is_held_against_the_peer, test_insert_chain_side_chain_cuts_pending_blocks_only_where_they_became_invalid}`.

### 19.6 New: The Pending Pool and an Import Together

Situations that need the pool's reorg window, the prices and the import rules at the same time. All
in `zenon-node` `protocol_mock_tests.rs` unless noted.

| Situation | Test |
|---|---|
| A momentum lists a block the pool still holds although it no longer pays the price | `test_insert_chain_refuses_an_underpriced_block_the_pool_holds` |
| A block of the pool is served with forged `base_plasma`/`total_plasma` | `test_insert_chain_stores_the_real_plasma_of_a_block_served_with_forged_plasma`. That the 8 MiB bound leaves these fields out is in `zenon-vm` `verifier::momentum::tests::content_byte_bound_exact_and_over`, since a real momentum of that size needs hundreds of 16 KiB blocks |
| The work price is at `u64::MAX` in the pool, the selector and the verifier | `test_insert_chain_work_price_at_its_limit`; for the updater `zenon-pillar` `worker_updater_test.rs::test_update_fused_plasma` (blocks can't bring the fusion price there) |
| A side chain wins that activates dynamic plasma, with forbidden sends pending and publishes waiting | `test_insert_chain_side_chain_that_activates_dynamic_plasma_applies_its_send_rules` |
| A side chain fails after the rollback with a publish waiting | `test_insert_chain_publish_waits_for_a_failing_side_chain_and_succeeds` |
| The chain state is uncertain with a publish waiting | `zenon-protocol` `chain_bridge::tests::insert_chain_halts_admission_before_fatal_on_canonical_state_uncertain` |
| A contract receive with plasma, the real one being in the pool, around the renewal height | `test_insert_chain_contract_receive_with_plasma_of_which_the_pool_holds_the_real_one` |

### 19.7 Changed Expectations: What a Request Costs and When It Waits

go-zenon-v1 (`internal/protocol/budget.go`, `manager.go` `handleMessage`) admits a request once,
before it reads anything, and settles misses and reply bytes after. A balance goes `max_debt` below
zero at most, a wait takes at most 4 s, and one that is cut short charges nothing. The port charged
step by step, deducted before it waited, and knew no floor.

| Test | Before | Now |
|---|---|---|
| `request_budget::tests::token_bucket_{reserve_refill_and_cap, request_above_burst_refused_without_charge, deficit_without_rate_refused, backward_clock_does_not_refill}` | `reserve` deducts and returns the wait | `token_bucket_{refills_exactly_and_stops_at_the_burst, debt_ends_at_the_floor, wait_covers_the_cost}`, `a_clock_that_runs_backwards_refills_nothing`. A refused request is charged too |
| `request_budget::tests::peer_budgets_outlive_the_connection` | The wait given up with the connection stays charged | Only what was charged is remembered |
| `handler_budget_test::handle_requests_unknown_hash_stream_is_paced_once_budget_runs_dry` | Waits before every lookup | One wait, before the reads; the misses are waited for by the next request |
| `handler_budget_test::{handle_requests_miss_costs_more_than_hit, handle_requests_budget_refills_over_time, handle_requests_hashes_from_number_draw_from_shared_budget}` | As above | The same totals, in one wait |
| `handler_budget_test::handle_requests_blocks_reply_is_charged_in_full` | A reply one byte above the burst is refused | It is sent on credit; refused is what the burst and the debt together do not cover |
| `handler_budget_test::{handle_requests_reply_bytes_are_paced, handle_requests_hash_reply_bytes_are_charged}` | The second reply waits | It is sent on credit, and the third request waits |
| `handler_budget_test::handle_requests_missing_height_fallback_is_charged` | Two units, one more for the frontier, then the hashes there are | `handle_requests_from_number_pays_for_the_amount_asked`: one unit and the hashes asked for, 512 of them for the one from height 0 |
| `handler_budget_test::handle_requests_paced_wait_abandoned_when_peer_closes` | `GetBlocksMsg` only | All three requests, and nothing is charged |
| `handler_budget_test::handle_requests_abandoned_wait_stops_before_next_step` | Three waits within a request from a height | There is only the one before the reads (above); the wait of a reply, and that its bytes are not charged |
| `disconnect_test::reconnecting_does_not_refill_the_request_budget`, `pipeline::tests::request_budget_v2_8x_miss_penalty_and_pipeline_config_defaults`, `tests/bend_sync_reorg.rs::bend_sync_reorg_s5_request_budget_8x_miss_penalty` | Balances as `f64`, `reserve` | Whole units, `charge` and `wait_needed`. The Bend trace is unchanged |
| `tests/blocks_reply_test.rs`, `handler_decode_gather_tests.rs`, `protocol_mock_tests.rs::test_mainnet_genesis_is_served_without_its_blocks` | `build_blocks_reply` charges the budget | It counts the misses |

New: `request_budget::tests::{admit_or_pace_waits_borrows_or_refuses, settle_post_work_borrows_waits_or_refuses, a_wait_cut_short_charges_nothing, charges_match_go_zenon_v1, full_miss_requests_run_into_the_floor, a_request_the_refill_covers_is_paced}`, `disconnect_test::{a_peer_past_its_request_budget_is_quarantined, an_abandoned_request_costs_nothing}`. `tests/vectors/request_budget.txt` holds 2,000 charges recorded from go-zenon-v1's `RequestBudget`; its generator is next to it.

### 19.8 New: Findings of the Second Review

| Finding | Test |
|---|---|
| The insert lock was held while a whole gossip message was checked, and a refused block was logged as an error | `chain_bridge::tests::{add_account_blocks_leaves_the_insert_lock_to_others, add_account_blocks_waits_for_a_reorg, add_account_blocks_logs_a_refused_block_at_debug}` |
| A hash list took the front of the window although another one waited there by then; a height of `u64::MAX` overflowed | `downloader::tests::{delivery_test::hash_window_must_outlive_the_lookups, session_test::last_height_window_does_not_overflow}` |
| A session whose future was dropped stayed set, so every later one got `Busy`, and its importer went on | `downloader::tests::session_test::dropped_session_is_over` |
| The head of a closed chain was a panic | `chain_bridge::tests::closed_chain_is_shutting_down` |
| A peer quarantined again without an address was counted for the subnet of its expired entry | `quarantine::tests::peer_quarantine_expired_entry_lends_no_subnet` |
| The peer that listed an empty momentum was blamed when another one served a block with it | `protocol_mock_tests::test_insert_chain_unlisted_block_is_the_verdict_before_the_prices` |
| A batch with a momentum of height 0 was misplaced, which quarantines nobody | `chain_bridge::tests::insert_chain_height_zero_does_not_chain` |
| A receive behind another one of its contract counted as cached without its patch, so a side chain that had to wait was rolled in and out | `protocol_mock_tests::test_insert_chain_side_chain_with_one_patch_at_hand_waits` |
| Blocks were still admitted when the node was told to stop after a direct import or an own momentum left the chain in an unknown state | extended: `chain_bridge::tests::insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain`, `tests::handler_lifecycle_test::broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain` |

### 19.9 New: Findings of the Third Review

| Finding | Test |
|---|---|
| Once a gossip message had spent its time, every further block waited up to 5 s again for an insert lock that others held | `chain_bridge::tests::a_gossip_message_waits_for_the_insert_lock_only_once`, `account_pool::reorg_tests::admission_without_waiting_tries_the_insert_lock_once` (zenon-chain) |
| Nothing ended the work on a gossip message once its peer was gone or the node stopped, and the stop waited for it | `chain_bridge::tests::{a_gossip_message_that_waits_ends_with_the_peer_and_with_the_manager, a_gossip_message_ends_between_two_blocks_with_the_peer_and_with_the_manager}` |
| Momentums were still written, and sent out, on top of a chain in an unknown state: by a producer that waited for the insert lock, and by an import of momentums without blocks | `momentum_pool::tests::a_rollback_that_stops_half_way_ends_all_writes` (zenon-chain), `chain_bridge::tests::{nothing_is_imported_into_a_halted_chain, a_producer_that_waited_writes_nothing_on_a_halted_chain}`; extended: `pipeline::tests::rewind_that_fails_ends_block_admission` |
| Without pacing, a request of more than a bucket holds was refused although the debt has room for it | extended: `request_budget::tests::{admit_or_pace_waits_borrows_or_refuses, settle_post_work_borrows_waits_or_refuses}` |

### 19.10 Changed: Bend `sync_reorg` Law 18 (Request Budget)

By the owner's decision, law 18 states what go-zenon-v1 `internal/protocol/budget.go` does. This covers law 18 only; the other 18 laws of the suite are unchanged.

| Changed | Before | Now |
|---|---|---|
| Law 18, `request_budget_miss_costs_8x_hit_and_paces_deficit` | A deficit is always reserved, however long the wait and however large the debt; a refused request leaves the balance as it is | `request_budget_miss_costs_8x_paces_up_to_4s_and_bounds_debt`: also universal over the largest debt, the time passed, the resolution of the clock and how late a wait ends. It fixes the `8x` cost of a miss, the wait (up to 4 s, no longer than needed), when a request is served on debt, when it is refused, and the balance after each |
| Mutants of the suite | 19 | 27. `budget-miss-uses-1x-cost` stays; new are `budget-refused-request-is-free`, `budget-oversized-request-is-free`, `budget-debt-has-no-limit`, `budget-waits-longer-than-4s`, `budget-refuses-before-debt-limit`, `budget-paced-request-runs-into-debt`, `budget-wait-rounds-down`, `budget-refill-loses-part-of-token` |
| `tests/bend_sync_reorg.rs::bend_sync_reorg_s5_request_budget_8x_miss_penalty` | Ten single charges of a `TokenBucket` | 42 sequences (18 picked, 24 pseudo-random) through `RequestBudget::{admit_or_pace, settle_post_work}` on a stepped clock: outcome, nanoseconds waited and balance after every step |
| Node fault `request-budget-reserve-keeps-tokens` | Caught by an assertion of the test | Caught by the comparison with the model |

### 19.11 Findings on the Pull Request

| Finding | Test |
|---|---|
| `MomentumPool::is_spork_active` answered from the spork index, which moves before its momentum is published and follows another branch during a reorg. The switch to libp2p, which can't be taken back, could start for a momentum that was then refused. go-zenon-v1 asks for the published frontier (`node.go:649` `isSporkActiveLive`) | new: `momentum_pool::tests::a_spork_is_active_on_the_published_frontier_only` (zenon-chain) |
| `MomentumStore::is_spork_active` listed every spork and decoded the frontier momentum, and the listener asks for each momentum until libp2p is active: more work than inserting an empty momentum. It reads the height and the one record, as go-zenon-v1 does (`momentum_store_sporks.go:57` `isSporkActiveFromStoreErr`), so another spork's broken record no longer fails it | new: `momentum::ledger_store::tests::is_spork_active_reads_the_height_and_its_own_record_only` (zenon-chain) |
| A failed assertion left the held import waiting, so the test hung instead of failing | `readiness_test::{running_import_blocks_production, import_of_nothing_new_releases_production}`, `session_test::slow_import_is_not_a_stall`: the import is also released when the test ends. Assertions unchanged |
| The rollbacks could be over before the reader had read once | `chain_bridge::tests::chain_reads_survive_a_concurrent_rollback`: they start after the first read. Assertions unchanged |

## 20. go-zenon-v1 RPC Parity (`fix/rpc-byte-parity`)

The reference for these changes is go-zenon-v1 `dev` `5bc3368`, not go-zenon.

### 20.1 Changed Assertions

| Test (file) | Pinned before | Pins now | Reason |
|---|---|---|---|
| `test_detailed_momentums_by_height_*`, `test_get_detailed_momentums_by_height_continues_across_budget` (`crates/zenon-node/src/rpc/api/tests.rs`, row 94) | byte budget counted from `[]` (2 bytes); momentums read as a range of one | byte budget counted from the 64-byte response envelope; momentums read by height | go-zenon-v1 `detailedMomentumEnvelopeOverhead` decides where a list is cut off with `more:true` |
| `test_non_utf8_go_string_consensus_parity_and_absent_network_token_pairs_null` (`crates/zenon-abi/src/definition/tests.rs`), `oracle_parity_non_utf8_method_and_storage_cases` (`crates/zenon-abi/tests/oracle_parity.rs`) | a byte that is not UTF-8 becomes U+FFFD in JSON; `testdata/vectors/abi.json` written by Go 1.27 | it becomes the escape `\ufffd`; the same vectors written by Go 1.26, which changes these two `lossy_json` values only | go-zenon-v1 is released with Go 1.26, whose `encoding/json` writes the escape |
| `test_storage_roundtrips_bridge_scanners_and_json_formats`, `prop_tombstones_skipped_and_bridge_scans_match_v1` (was `..._fail_closed`) (`crates/zenon-abi/src/definition/tests.rs`) | bridge request scans fail on a malformed key; the id starts at byte 20 of a wrap key | a key too short for an id is skipped, an unwrap request without a value too; the id is the last 32 bytes | go-zenon-v1 `ScanWrapTokenRequests` / `ScanUnwrapTokenRequests` |
| `test_bridge_request_pages_skip_keys_too_short_for_an_id` (was `..._reject_malformed_keys`), `legacy_unwrap_oracle` (`crates/zenon-node/src/rpc/api/embedded/tests.rs`) | the list calls fail on such keys; unwrap requests of one height in storage order | the calls list everything else; ties by transaction hash, then log index | go-zenon-v1 `compareUnwrapSortKeys` |
| `test_project_unmarshal_fresh_receiver`, `test_accelerator_get_all_enriches_only_the_page` and `api_tests.rs` constructors (`crates/zenon-node/src/rpc`) | `phases` may hold `null`; names are `String` | `phases` holds phases only; names keep their bytes | go-zenon-v1 leaves out a phase it cannot read |
| `test_get_unreceived_blocks_by_address_*` (`crates/zenon-node/src/rpc/api/tests.rs`, rows of `ledger_unreceived_test.go`) | the mailbox is read in steps of 500, at most 10,000 entries; `count` is what those steps found, `more` that the reading stopped early; received sends are looked up in the account store | `count` is the exact number of pending sends without those a pool block receives, `more` that another page follows; at most `pageSize` blocks are read | go-zenon-v1 `getUnreceivedBlocksByAddress` (`TestPhase7_P703`). `..._stops_before_trailing_tombstones` tested the stepwise reading and became `..._stops_when_the_call_ends`; `..._scan_bound` and `..._exactly_at_scan_bound` became `..._offset_bound` |
| `oracle_parity_hashes`, `oracle_parity_base64_std` (`crates/zenon-common/tests/oracle_parity.rs`) | a refused hash says `error hex hash size N`; the offset of a base64 error is not compared | `types: invalid 64-character hex hash`; the error text with its offset, from the same vectors | go-zenon-v1 `types.ErrInvalidHexHash`, not go-zenon's text in `crypto_types.json`; clients see both texts |
| `test_mock_zenon_all_rpc_namespaces_and_validation_errors` (`crates/zenon-node/src/rpc/api_tests.rs`), closed-chain cases of `crates/zenon-node/src/rpc/api/embedded/tests.rs` | `parameter must not be null`; `frontier momentum store is unavailable` | `account block must not be null`; `momentum pool closed` | go-zenon-v1 texts |
| `test_parse_message_single_batch_and_limits` (`crates/zenon-node/src/rpc/server/tests.rs`), `test_subscription_arg_error_messages_count_subscription_name`, `test_explicit_null_positional_arg_substitutes_default` (`.../tests_phase6.rs`), `test_subscription_limit_checked_after_validation` (`.../tests_go_parity.rs`), `test_phase6_l2_ledger_subscribe_arg_error_indices` (`crates/zenon-node/src/rpc/api_tests.rs`) | `missing value for required argument 1`; `no "x" subscription in sub namespace`; params are split into a vector by `parse_positional_params` before the method is known | `too few arguments, want at least 2`; `the subscription x does not exist/is not available`; `decode::tests::params_are_taken_apart_within_the_accepted_count` replaces the cases of the removed function | go-zenon-v1 `decodeParams`: the method gives its bounds first |
| `test_pillar_votes_rejects_oversized_name_and_list_before_reading_state` (`crates/zenon-node/src/rpc/api/embedded/tests.rs`), name and list limits in `crates/zenon-node/src/rpc/api_tests.rs` | `list parameter is too big` from a decoded list; `name parameter is too long` | `hashes count 1025 exceeds max 1024` before any entry is decoded; `pillar name exceeds 40 bytes` | go-zenon-v1 `decodeHashListArg` and its texts |
| `test_mock_zenon_all_rpc_namespaces_and_validation_errors` (`crates/zenon-node/src/rpc/api_tests.rs`), `test_get_unreceived_blocks_by_address_*` (`crates/zenon-node/src/rpc/api/tests.rs`) | `page-size parameter is too big` and the like | `pageSize 1025 exceeds max 1024`, `count 1025 exceeds max 1024`, `height must be >= 1`, `pageIndex * pageSize must be < 10000` | go-zenon-v1 texts |
| `test_batch_response_size_limit*`, `test_budget_fallback_answers_invalid_elements` (`.../tests_go_parity_2.rs`), `test_batch_response_size_limit_exceeded` (`.../tests.rs`), `test_batch_response_limit_counts_errors_and_invalid_elements` (`.../tests_parity.rs`), `test_stopped_batch_gets_no_budget_errors` (`.../tests_go_parity.rs`), `bend_selector_rpc_r2_*` (`crates/zenon-node/tests/bend_selector_rpc.rs`), Bend `selector_rpc` law 16 | the answer that crosses the response budget is delivered; later calls get `-32003`, later invalid elements `-32600`; result bytes are counted | the crossing answer is replaced by `-32003` `response too large` and so is every later answer; the length of the reply is counted. Law 16 is thereby not just stronger: its meaning changed, as the answer that crosses the budget used to be delivered. The owner agreed to that on 2026-12-26 | go-zenon-v1 `executeBatchRaw` |
| `test_batch_request_limit_http` (`.../tests_go_parity_2.rs`), `bend_selector_rpc_r1_*` | `batch too large`; `empty batch` | `batch exceeds maximum of 1000 calls`; `empty batch request` | go-zenon-v1 `splitBatch` |
| `test_empty_batch_backpressure`, `test_empty_batch_blocks_second_read` (`.../tests_go_parity_2.rs`) | `[]` is answered in the read loop, without a call slot | `[]` waits for a call slot like every other payload | go-zenon-v1 `serveConn` takes a slot before it looks into a payload |
| `test_responses_bypass_admission` (`.../tests_go_parity_2.rs`) | two unsolicited responses are read while all slots are held | the responses to two calls of this side are delivered while all slots are held | go-zenon-v1 makes no calls: what a client sends unasked is a payload like any other |
| `test_validate_http_request`, `test_http_serve_admission_overload_and_errors` (`crates/zenon-node/src/rpc/server/tests.rs`), admission test of `.../tests_parity.rs` | the length is checked before the content type; `OPTIONS` takes a slot; the `503` closes the connection | the content type is checked before the length; `OPTIONS` and an empty `GET` need no slot; the `503` keeps the connection | go-zenon-v1 `HTTPServer.serveHTTP`, in its order |
| `test_http_admission_refusal_waits_for_a_short_body_only` (was `..._closes_incomplete_body`) (`.../tests_go_parity.rs`) | a refusal is written at once and closes the connection | only if 256 KiB or more are declared; a shorter body is read first and the connection kept | Go `net/http` `chunkWriter.writeHeader`, which go-zenon-v1 runs on |
| `test_virtual_host_handler_*`, `test_l6_bracketed_ipv6_host_is_served_with_and_without_port_over_tcp` (was `..._bare_bracketed_ipv6_host_without_port_returns_403...`) (`crates/zenon-node/src/node/tests.rs`) | `Host: [::1]` is `403` | it is served | go-zenon-v1 `isAllowedVhost` strips the brackets |
| `test_cors_policy_has_no_patterns` (was `test_cors_pattern_wildcards_host_matches_policy`), `test_rpc_exposure_warning`, `test_open_origin_warning_names_the_rule` (`crates/zenon-node/src/node/tests.rs`); `test_cors_pattern_wildcards_host` (`.../rpc_exposure.rs`, row 78) is OBSOLETE | `*` inside a CORS entry stands for any text, and such an entry is warned about | it is a character like any other, so the entry admits nobody and there is nothing to warn about | go-zenon-v1 `applyCORS` compares whole origins |
| `test_http_admission_refusal_applies_cors`, `test_p7_chunked_body_over_5_mib_is_413_over_tcp` (`crates/zenon-node/src/node/tests.rs`) | the `503` closes the connection; a chunk size over the limit is refused before its data comes; `content length too large` | the connection is kept; the data counts, not its announcement; `request body too large` | go-zenon-v1 reads the body up to the limit plus one byte |
| `oversized_bodies_are_flagged_and_only_short_ones_are_read`, `half_closed_client_still_receives_the_full_response` (`crates/zenon-node/src/rpc/transport/conn.rs`), `uri_forms` (`.../transport/http.rs`) | every oversized body and every half-closed client ends the connection with `Connection: close`; request targets are split leniently | a body is read up to 256 KiB to keep the connection; five targets that Go refuses are refused. A client that closes its side right after a request races with its own call, as in go-zenon-v1: a call that looks at its context may answer `context canceled`, and a batch stops before its next call, even the first, which leaves an empty `200` | Go `net/http` and `net/url` |
| `test_ws_origin_rules_and_admits_any_host` (`crates/zenon-node/src/rpc/server/tests.rs`), `test_parse_origin_url_strict_ports_colons_and_lowercasing`, `test_origin_is_allowed_malformed_rule_and_concurrent_checks` (`.../tests_parity.rs`), the four tests of `websocket_origin_test.go` (`.../tests_go_parity_2.rs`) are OBSOLETE | go-zenon's rules: an entry without a host admits every host, a bare host the one with any scheme; origins are matched in parallel | `ws::origins_are_admitted_as_by_go_zenon_v1` replays 97 origins against 66 sets of rules; `test_ws_client_headers_move_user_info_into_basic_auth` keeps the client's half | go-zenon-v1 `isAllowedOrigin` |
| `test_rpc_exposure_warning`, `test_origin_rules_without_a_host_admit_nobody_and_do_not_warn` (was `test_open_origin_warning_names_the_rule`), `test_default_ws_origin_policy` (`crates/zenon-node/src/node/tests.rs`) | the entry `http://` admits every origin and is warned about; an empty `Origin` is refused by default | it admits nobody; an empty `Origin` is admitted by default | go-zenon-v1 `isAllowedOrigin` |
| `test_start_rpc_honors_enable_flags`, `test_start_rpc_separate_ports` (`crates/zenon-node/src/node/tests.rs`) | a `POST` to the WebSocket port is `404` | it is `405` | go-zenon-v1 `handleUpgrade` |
| `handshake_validation_matches_gorilla` (`crates/zenon-node/src/rpc/transport/ws.rs`, row N79) is OBSOLETE; `protocol_violations_map_to_close_codes` there | gorilla's refusals and their texts; a text that is not UTF-8 is `1007` | `ws::upgrades*` replay the refusals; such a text is a message like any other | go-zenon-v1 `handleUpgrade` and `readWSMessageMode` |
| `test_subscribe_backlog_full_does_not_block`, `test_overflow_before_activation_tears_down_connection`, `test_blocked_connection_queue_overflow_drops_only_that_subscription` (`crates/zenon-node/src/rpc/api/subscribe/tests.rs`, row 97) are OBSOLETE | subscriptions wait in a backlog of 256 for a worker, which may refuse them; every subscription has a queue of its own; 129 notifications before the reply end the connection | subscribing takes effect at once; `test_events_before_the_subscribe_reply_follow_it`, `test_slow_connection_misses_only_what_its_queue_cannot_hold`: a connection has one queue of 256, whatever does not fit is lost, and the connection stays | go-zenon-v1 `wsConn.subCh` |
| `test_rejected_subscribe_leaves_no_subscription_behind` (was `..._no_handler_owned_subscription`), `test_start_and_stop_are_idempotent_and_final` (was `test_subscribe_after_stop_fails_and_lifecycle_idempotent`), `test_stop_during_subscribes_and_momentums_does_not_deadlock` (was `test_stop_overlapping_with_concurrent_installs...`), `test_momentum_after_an_unsubscribe_reaches_who_is_left` (was `test_watcher_ignores_worker_cleanup_of_left_entry`), `test_client_letting_go_reclaims_slot` (was `..._and_watcher_idempotent`), `test_slow_connection_does_not_stall_new_subscribers` (was `test_slow_connection_does_not_stall_worker`) (same file); `test_subscribe_server_end_to_end_and_limits` (`crates/zenon-node/src/rpc/api_tests.rs`) | about the worker and its backlog; a subscription after the stop is refused with `subscribe server is stopped` | the same promises without a worker; such a subscription is accepted and stays silent | go-zenon-v1 `SubscriptionManager` has no worker and no such refusal |
| `test_insert_momentum_descendant_notified_once_and_order`, `test_account_block_events_order_and_repeats` (was `test_account_block_events_order`) (same file) | a descendant that the momentum lists itself is told only as a descendant | whichever comes first is told | go-zenon-v1 `flattenCommittedBlocks` |
| `test_notifier_overflow_aborts_connection` (`crates/zenon-node/src/rpc/server/tests.rs`), `test_notifier_activation_flush_failure_overflow_and_after_close` (`.../tests_parity.rs`), the tests of `notifier_test.go` (`.../tests_go_parity.rs`) are OBSOLETE | `Notifier` buffers 128 notifications, fails the connection beyond that and reports every failed write to who notifies | `test_notifications_before_the_reply_are_kept_up_to_a_limit`, `test_notifications_are_bounded_before_and_after_the_reply`, `test_notify_never_waits_and_keeps_the_order`, `test_write_failure_ends_the_notifications`, `test_nothing_is_sent_once_the_connection_has_ended`, `test_failed_subscribe_reply_closes_the_connection` | go-zenon-v1 `wsConn.enqueueSub`: who notifies neither waits nor learns of failures |
| `test_stopped_batch_keeps_what_it_ran` (`.../tests_go_parity.rs`), `test_marshal_error_does_not_tear_down_codec` (`.../tests_go_parity_2.rs`) | a batch stopped by the end of its connection still flushes its notifications; `notify` reports what cannot be encoded | they are dropped with the connection; only encoded JSON can be handed over | go-zenon-v1 `serveConn`: the writer ends with the connection |
| `cold_start_refreshes_synchronously_once_for_concurrent_callers` (`crates/zenon-node/src/rpc/api/embedded/consensus_cache.rs`, row N80) is OBSOLETE | weights and statistics of the pillars are refreshed every 5 minutes, the first time by one of the concurrent callers | `callers_at_one_frontier_share_one_ranking` (`.../embedded/pillar.rs`): the ranking is computed once at every new frontier, by one of the concurrent callers | go-zenon-v1 `pillarRankingCache` |
| `test_p8_half_closed_clients_get_complete_single_and_batch_responses` (`crates/zenon-node/src/node/tests.rs`) | each of 50 calls whose client closes its side at once has its result | each has a complete reply: its result, or `context canceled` if the client closed before the call began | go-zenon-v1 `Dispatcher.invokeHandler` looks at the context first |
| `resumable_head_scan_matches_full_scan_at_every_split` (`crates/zenon-node/src/rpc/transport/conn.rs`) is OBSOLETE with `find_head_end` | a head is found by its end first and parsed as a whole | `heads_end_at_the_first_empty_line_at_every_split`: it is read line by line, as Go `textproto.Reader` does, and nothing after its first empty line is taken | the same reader serves the trailer, where the two ways found different ends |

### 20.2 Net-New Tests

| Test | Crate / file | What it binds |
|---|---|---|
| `test_deserialize_momentum_header_skips_content_but_checks_its_framing` | `zenon-nom` `tests/nom_unit_tests.rs` | Port of `TestDeserializeMomentumHeaderProto` |
| `test_detailed_momentum_enrichment_reads_each_momentum_and_token_once`, `test_detailed_momentum_scan_stops_reading_when_the_call_ends`, `test_ledger_reads_do_not_occupy_async_workers` | `zenon-node` `src/rpc/api/tests.rs` | Enriching N blocks costs O(N) reads, ends with its call, and runs outside the async workers |
| `api::oversized::tests::*` (4) | `zenon-node` `src/rpc/api/oversized.rs` | Single flight and LRU of oversized momentums (`TestPhase7_P740`, `P749`) |
| `test_get_unreceived_blocks_by_address_counts_a_send_it_cannot_read` | `zenon-node` `src/rpc/api/tests.rs` | A pending send that cannot be read leaves the page, not the count |
| `raw::tests::go_len_counter_matches_the_compacted_text` | `zenon-node` `src/rpc/server/raw.rs` | The byte budget counts Go's HTML escapes |
| `results_*`, `every_recorded_scenario_is_replayed` | `zenon-node` `tests/rpc_v1_parity.rs` | Raw response bytes of every recorded request against `testdata/vectors/rpc_v1_results.json`, which `tools/rpc-oracle-v1` takes from the go-zenon-v1 server |
| `results_without_a_lost_account_block` | `zenon-node` `tests/rpc_v1_parity.rs` | The lists by height and by page pass over an account block that the store has lost |
| `test_momentum_lists_end_at_a_lost_momentum` | `zenon-node` `src/rpc/api/tests.rs` | The lists of momentums end where one is lost, each reply byte for byte (`testdata/vectors/rpc_v1_lost_momentum.json`) |
| `api::block_param::tests::*` (7) | `zenon-node` `src/rpc/api/block_param_tests.rs` | Over a thousand `publishRawTransaction` parameters read as go-zenon-v1 reads them (`testdata/vectors/rpc_v1_block_params.json`); the block budget, depth limit and linear work of `TestParseIncomingAccountBlockJSONDescendant*` |
| `results_at_the_ends_of_the_plasma_prices` | `zenon-node` `tests/rpc_v1_parity.rs` | `getRequiredPoWForAccountBlock` at prices from zero to `u64::MAX` and with fused amounts up to and above the cap |
| `results_of_publishing`, `results_of_publishing_after_sporks` | `zenon-node` `tests/rpc_v1_parity.rs` | Order and text of every refusal of `publishRawTransaction` |
| `results_of_publishing_a_token_of_the_pool` | `zenon-node` `tests/rpc_v1_parity.rs` | `publishRawTransaction` with a token whose issue is not received yet, received by a block in the pool, and committed |
| `results_of_publishing_blocks_in_other_forms` | `zenon-node` `tests/rpc_v1_parity.rs` | `publishRawTransaction` with every form of `nonce`, `data`, `publicKey`, `signature` and `amount` that go-zenon-v1 reads or refuses, in the block and in its descendants |
| `results_around_the_limits` | `zenon-node` `tests/rpc_v1_parity.rs` | Every paged method and every method by height at, below and above its limits, and which of two faults is reported |
| `refusals_of_parameters`, `every_method_refuses_a_long_array_like_a_short_one` | `zenon-node` `tests/rpc_v1_parity.rs` | Order and text of the parameter refusals of all 82 methods; an array of any length is refused alike (`TestOversizedParamsArrayParityAcrossAllMethods`) |
| `decode::tests::*` (7) | `zenon-node` `src/rpc/server/decode.rs` | Params are not read past the first surplus argument, a hash list keeps at most 1024 entries, echoed text is cut at 128 bytes, and a text too long to be a name, an id, a hash or an address is decoded only so far that the answer is the same (`decode_params_test.go`, `hash_list_test.go`, `echo_bound_test.go`) |
| `replies_to_every_kind_of_envelope`, `replies_to_batches`, `replies_to_batches_cut_at_the_response_budget` | `zenon-node` `tests/rpc_v1_parity.rs` | Malformed JSON, nesting, ids, member names and duplicates, method names, batches at the item limit and at 50 response budgets, each reply byte for byte |
| `envelope::tests::*` (2) | `zenon-node` `src/rpc/server/envelope.rs` | Where the first JSON value of a payload ends, and which failures count as cut off |
| `http::replies_*` (6), `http::every_recorded_server_is_replayed`, `http::dates_are_formatted_as_go_does`, `http::request_targets_are_taken_apart_as_go_does` | `zenon-node` `tests/rpc_v1_parity/http.rs` | Raw bytes of 441 HTTP connections to go-zenon-v1's server (`testdata/vectors/rpc_v1_http.json`): refusals and their order, hosts, CORS, content types, framing, gzip, keep-alive, 100-continue, broken requests |
| `oversized::tests::a_scan_that_replaces_a_cancelled_one_is_shared` | `zenon-node` `src/rpc/api/oversized.rs` | Calls that wait for a cancelled scan share the one that replaces it |
| `rpc::api::tests::test_newest_page_reaches_both_ends_of_the_heights` | `zenon-node` `src/rpc/api/tests.rs` | The heights on a page counted from the top, for frontiers of zero and `u64::MAX` as well |
| `test_only_constants_are_answered_on_async_workers` | `zenon-node` `src/rpc/api/tests.rs` | Every method of every namespace, with the blocking pool occupied: only `ledger.string` and `stats.processInfo` answer |
| `rpc_exposure::tests::a_wildcard_is_warned_about_where_it_counts` | `zenon-node` `src/node/rpc_exposure.rs` | The warnings see a wildcard with blanks around it where the server does |
| `letter_case::tests::*` (3) | `zenon-common` `src/letter_case.rs` (until `fix/rpc-limits-config`: `zenon-node` `src/rpc/transport/letter_case.rs`) | The lower case of every Unicode letter and which letters are equal, against lists from Go (`testdata/vectors/rpc_v1_letter_case.json`) |
| `http::requests_let_in_before_the_stop_are_answered` | `zenon-node` `tests/rpc_v1_parity/http.rs` | Six requests whose body comes after the stop: the bytes that go-zenon-v1 answers, `context canceled` for a call |
| `framing::requests_end_where_go_ends_them` | `zenon-node` `tests/rpc_v1_parity/framing.rs` | 162 named and 500 random connections (`testdata/vectors/rpc_v1_http_framing.json`) with pipelined, partly malformed requests cut into pieces: the same answers and the same decision to close as go-zenon-v1's server, and the same method, headers and body for the handler as Go `net/http` gives. `RPC_FRAMING_VECTORS` replays longer recordings of other seeds |
| `conn::tests::{a_long_head_does_not_keep_its_memory, long_runs_of_small_parts_let_others_run, one_byte_is_read_while_a_request_is_served}` | `zenon-node` `src/rpc/transport/conn.rs` | A connection frees the memory of a long head, a long run of small chunks or requests lets other tasks run, and one byte is read beyond a request while it is served, as Go `net/http` does |
| `read_ahead::tests::*` (2) | `zenon-node` `src/rpc/transport/read_ahead.rs` | The bytes moved in memory are in proportion to those that arrived, and the memory follows what is unread; a read takes no more than asked |
| `text::tests::*` (2) | `zenon-node` `src/rpc/transport/text.rs` | Each byte that is not UTF-8 is one U+FFFD, as in Go; blanks are trimmed by Unicode (`bytes.TrimSpace`; was in `envelope::tests`) |
| `ws::*` | `zenon-node` `tests/rpc_v1_parity/ws.rs` | Raw bytes of WebSocket connections to go-zenon-v1's server (`testdata/vectors/rpc_v1_ws.json`): upgrades and refusals, frames, calls, who closes and how, origins, both subscription limits, what is answered to one call too many on a connection and on the server, and every notification of a chain that grows |
| `tests_ws::*` (8) | `zenon-node` `src/rpc/server/tests_ws.rs` | On a paused clock: pings each minute, the 135 s, 30 s and 10 s deadlines, no close frame within or behind a frame that is not taken (`TestWebSocketOriginHardeningAndReadPongDeadlines`); a client that takes no replies holds no call slot and gets at most 256 of them (`TestWSSlowReadersDoNotStarveGlobalCallSlots`) |
| `admission::tests::*` (2) | `zenon-node` `src/rpc/server/admission.rs` | A call waits half a second for the slot of its connection and that of the server together, and gives the first one back; 256 calls for a server by default (`TestWSGlobalConcurrencyCap*`) |
| `tests_phase6::test_http_call_keeps_its_slot_after_a_reset` | `zenon-node` `src/rpc/server/tests_phase6.rs` | A call whose client resets the connection counts against the limit on HTTP requests until it has ended |
| `flood_tests::a_flood_of_calls_leaves_threads_for_the_rest_of_the_node` | `zenon-node` `src/node/flood_tests.rs` | Slow calls over 4 WebSockets, and over HTTP with resets, on both listeners of a node: at most 128 threads for reads and 96 for publishes, other work starts at once, reads go on while publishes wait |
| `test_calls_wait_for_a_thread_and_hold_it_until_they_return` | `zenon-node` `src/rpc/server/tests.rs` | A call that is given up keeps its thread from others until it returns; one that waits for a thread ends with its context |
| `test_a_call_that_has_ended_is_not_run`, `test_a_result_is_encoded_only_for_someone_who_can_read_it`, `test_every_known_method_fails_first_with_the_end_of_the_call` | `zenon-node` `src/rpc/server/tests.rs` | A call that ends before its thread is free never runs its handler, a result is not encoded for a client that is gone, and subscribing on an ended call fails as every method does |
| `tests_phase6::{test_a_half_closed_http_client_gets_the_result_of_its_call, test_nobody_reads_the_reply_to_a_dropped_http_request}` | `zenon-node` `src/rpc/server/tests_phase6.rs` | Who can still read a reply: a client that has only closed its side can, one whose request the server drops cannot |
| `embedded::pillar::tests::{a_call_waits_for_a_ranking_until_nobody_can_read_it, the_next_caller_computes_in_place_of_one_that_failed_or_panicked}` | `zenon-node` `src/rpc/api/embedded/pillar.rs` | A call stops waiting for a ranking that another call computes once its client is gone; a computation that fails hands over to a waiting call |
| `ended::calls_that_have_ended` | `zenon-node` `tests/rpc_v1_parity/ended.rs` | 254 answers of go-zenon-v1 to calls that have ended while their client still reads, for the 22 methods that look at their context |
| `embedded::tests::test_scans_stop_where_the_call_ends` | `zenon-node` `src/rpc/api/embedded/tests.rs` | Eleven scans in the embedded namespaces, for a call that ends before or during any of their reads: nothing is read afterwards, except behind go-zenon-v1's last look at the context, where the call has its result |
| `publishes_that_wait_do_not_keep_the_next_one_from_its_refusal` | `zenon-node` `src/rpc/api/publish_tests.rs` | With 64 publishes waiting for a reorg, the 65th still gets a thread and is refused at once |
| `os_info::tests::the_host_is_asked_on_one_thread_only` | `zenon-node` `src/os_info.rs` | However many callers there are before the first answer, asking for the host's facts takes one thread |
| `test_ws_refused_requests_close_and_release_their_slots`, `test_ws_read_timeout_spares_upgraded_connections` | `zenon-node` `src/node/tests.rs` | Ports of `TestWSRejectedRequestsCloseConnectionPromptly`, `TestWSRejectedRequestWithIncompleteBodyReleasesSlots`, `TestWSRequestReadTimeoutSparesUpgradedWebSockets` |
| `test_subscriptions_end_once_and_give_their_place_back` | `zenon-node` `src/rpc/server/tests_go_parity.rs` | Ending a subscription is told exactly once, whoever ends it, and frees its place |
| `payload_memory_grows_with_what_arrives` | `zenon-node` `src/rpc/transport/ws.rs` | A claimed frame length takes no memory (`TestReadWSMessageIncrementalAllocCap64KiBOn15MiBHeader`) |
| `rankings_of_the_pillars_as_the_chain_grows`, `embedded::pillar::tests::{a_failed_ranking_is_not_kept, consensus_is_asked_once_per_frontier_while_the_pool_is_ahead, nothing_is_said_about_a_momentum_that_left_the_chain}` | `zenon-node` `tests/rpc_v1_parity.rs`, `src/rpc/api/embedded/pillar.rs` | Ranks, weights and statistics of the pillars at each of nine momentums, and with a pillar contract block in the pool; an error is not remembered; repeated calls do not make the consensus count an epoch again; no zero weights are made up when the frontier is gone |
| `replies_with_other_namespaces`, `network_info_of_a_node_without_p2p`, `ip_reported_for_a_peer` | `zenon-node` `tests/rpc_v1_parity.rs` | What a server answers whose `Endpoints` enable other namespaces; `stats.networkInfo` without a P2P server, and the `ip` of 37 peer addresses (`testdata/vectors/rpc_v1_network_info.json`) |
| `subscription::tests::no_more_than_a_full_queue_is_held_until_the_reply` | `zenon-node` `src/rpc/server/subscription.rs` | Events before the subscribe reply take no more memory than a full queue |

## 21. go-zenon-v1 RPC Limits, Listeners & Shutdown (`fix/rpc-limits-config`)

The reference for these changes is go-zenon-v1 `dev` `5bc3368`, not go-zenon.

### 21.1 Changed Assertions

| Test (file) | Pinned before | Pins now | Reason |
|---|---|---|---|
| `test_http_max_connections_up_to_zero_select_default` (was `..._zero_selects_default` and `..._negative_is_uncapped`), `test_ws_max_connections_up_to_zero_select_default` (was `..._zero_selects_default` and `..._negative_is_uncapped`), `test_effective_max_http_connections`, `test_effective_max_ws_connections`, `test_rpc_config_json_max_ws_connections` (`crates/zenon-node/src/node/tests.rs`) | a negative number of connections is no limit | it is the default of 1024, as zero is; the listener serves one connection at a time with a default of one | go-zenon-v1 `RPCConfig.ToServerConfig` passes on positive values only |
| `test_start_rpc_shared_non_zero_port`, `test_start_rpc_shared_port_host_mismatch`, `test_ws_server_for_port`, `test_ws_max_connections_shared_port_keeps_http_cap` (same file) are OBSOLETE | HTTP and WebSocket share one listener on one port, with the HTTP limit; two hosts with one port are refused | `test_start_rpc_cannot_share_an_address`: one address for both is in use already, also if HTTP has no host and gets the default one, and HTTP is stopped; `test_start_rpc_takes_one_port_of_two_hosts`: that works | go-zenon-v1 `Server.Start` opens two listeners |
| `test_start_rpc_applies_ws_connection_cap`, `test_start_rpc_honors_enable_flags`, `test_start_rpc_test_node_retries_taken_port`, `test_default_ws_origin_policy`, `test_rpc_exposure_warning`, `test_stop_rpc_clears_servers_after_failed_start`, `test_http_server_stop_closes_websocket_connections`, `test_rpc_servers_take_configured_per_connection_limit`, `test_set_listen_addr_*` (3) (same file) | some of their cases start one server for HTTP and WebSocket | the same on a server for each | a server has one service |
| `test_start_rpc_empty_host_is_the_default_one`, `node_starts_with_the_largest_limits` (same file, 17.2) | HTTP and WebSocket share a listener if host and port are the same | each has its own; the second also sets `MaxConcurrentWSRequests` to `math.MaxInt64` | go-zenon-v1 `Server.Start` opens two listeners |
| `config_files_are_read_like_go_v1` (`crates/zenon-node/src/node/config.rs`, 17.2) | leaves out `MaxConcurrentWSRequests` | compares it, too | it is a setting now |
| `test_ws_remote_ip`, `test_ws_conn_limiter_admit_and_release`, `test_ws_conn_limiter_empty_ip_always_admitted`, `test_ws_conn_limiter_release_deletes_zero_entry` (same file) are OBSOLETE | the count of upgraded connections by the text of an IP; one without an IP is let in | `ip_limit::tests::*`: accepted connections by address. There is none without | go-zenon-v1 `ws_iplimit.go` counts in the accept loop |
| `test_ws_refused_requests_close_and_release_their_slots` (same file, 20.2) | the slot of an IP is free with the reply | it is once the socket is closed; the test waits for that as go-zenon-v1's `waitFor` does | go-zenon-v1 `limitedListener` |
| `test_http_server_stop_bounds_in_flight_request` (same file, 10.2 row 7) is OBSOLETE | a stop leaves a call behind that does not end within the drain time | `test_stop_waits_for_a_call_that_goes_on`: the client is let go after that time, the stop returns once the call has | go-zenon-v1 `Server.Stop` waits for what may still read from the stores |
| `test_unsigned_wrap_requests_are_oldest_first`, `test_bridge_unsigned_wrap_requests_enrich_only_the_page`, `test_scans_stop_where_the_call_ends` (20.2) (`crates/zenon-node/src/rpc/api/embedded/tests.rs`) | the order of a list held as a whole; one state of the token contract per request; token pairs are read after the walk; `getPillarEpochHistory` reads the records of all pillars | the order by `select_unsigned_wrap_requests`; one state per answer; token pairs are read during the walk; one record per epoch | go-zenon-v1 #143, #86 |
| `test_embedded_wire_types_stringified_bigints_and_helpers` (`crates/zenon-node/src/rpc/api_tests.rs`) | also sorts unsigned requests with a helper that is gone | that part is in `test_unsigned_wrap_requests_are_oldest_first`; an address that is too long is refused by its beginning as the whole is | go-zenon-v1 #143 |
| `test_go_strings_to_lower_and_token_pair_param_hash_unicode_parity` (`crates/zenon-abi/src/definition/tests.rs`) | four texts | also five letters whose lower case is newer than Unicode 15 | go-zenon-v1 is built with Go 1.26 |
| `account_pool::reorg_tests::waiting_needs_no_pool_lock_and_ends_when_cancelled` (`crates/zenon-chain/src/account_pool_reorg_tests.rs`) | a cancelled wait for a reorg is `AdmissionCancelled` | its text names the reorg and the end of the context | go-zenon-v1 `awaitAdmissionTicket` joins both errors, and `TestAccountPoolReorgFenceAwaitParksUntilWindowEnds` looks for both |

### 21.2 Net-New Tests

| Test | Crate / file | What it binds |
|---|---|---|
| `test_ws_silent_connections_of_one_ip_leave_room_for_another` | `zenon-node` `src/node/tests.rs` | Sockets of `127.0.0.1` that send nothing leave room for `::1` (`TestWSPerIPLimitSlowPreUpgradeSocketsCannotStarveOtherIPs`) |
| `ip_limit::tests::*` (7) | `zenon-node` `src/node/ip_limit.rs` | What counts as one IP (`TestWSPeerIPNormalization`); how many are told that they are refused, for how long, and how much is read from them (`TestWSPerIPRefusal*`) |
| `ws::connections_of_one_ip_are_limited_when_they_come` | `zenon-node` `tests/rpc_v1_parity/ws.rs` | What go-zenon-v1 says to each connection of one IP, and which it leaves open (`per_ip` in `testdata/vectors/rpc_v1_ws.json`) |
| `test_max_concurrent_ws_requests_is_a_setting` | `zenon-node` `src/node/tests.rs` | `RPC.MaxConcurrentWSRequests` from the file to the server |
| `test_listener_takes_the_addresses_that_go_takes` | `zenon-node` `src/node/tests.rs` | Each host in `go_v1_hosts.json` (17.12) is listened on where go-zenon-v1 does, or refused with its text. A wildcard of either family, or no host, is both; a name with addresses of both is IPv4 |
| `test_listener_takes_an_address_with_a_zone`, `test_listener_refuses_a_port_that_is_none` | `zenon-node` `src/node/tests.rs` | `fe80::1%lo0`, as Go 1.26 `net.Listen` (on Linux with any interface that has such an address); the text for a port out of range |
| `test_stop_rpc_returns_when_no_call_runs`, `test_stop_gives_a_stalled_body_one_second`, `test_stop_rpc_ends_the_calls_of_both_servers_first`, `test_stop_ends_a_refusal_under_way` | `zenon-node` `src/node/tests.rs` | Order and time of a stop |
| `test_stop_waits_for_a_websocket_call_that_goes_on` | `zenon-node` `src/node/tests.rs` | A stop waits for calls on WebSockets, with a thread or without, and HTTP answers 503 until then (`Server.Stop`) |
| `tests_stop::*` (5) | `zenon-node` `src/rpc/server/tests_stop.rs` | A stop ends the contexts of the calls on connections, in this process too, before it returns; a call that then waits for its slots or for a thread does not run, even if nobody serves its connection anymore; a connection whose codec panics is closed, its calls are told, and the server waits for them |
| `tests_ws::a_stop_in_the_middle_of_a_reply_ends_the_connection_although_a_call_goes_on` | `zenon-node` `src/rpc/server/tests_ws.rs` | The socket is closed whether or not somebody writes (`wsConn.closeWithCode`) |
| `tests_ws::a_stop_in_the_middle_of_a_reply_keeps_back_the_parse_error_behind_it` | `zenon-node` `src/rpc/server/tests_ws.rs` | Nothing is written behind a frame that a stop has cut off (`wsConn.writeErrorAndClose` after `closeWithCode`) |
| `conn::tests::a_stop_ends_connections_without_a_request` | `zenon-node` `src/rpc/transport/conn.rs` | Go `Server.closeIdleConns`: which connections end at once, and after how long the others |
| `test_http_connection_ends_after_a_panic_outside_of_a_handler`, `test_a_client_is_not_left_waiting_after_a_panic`, `ws::calls_that_panic` | `zenon-node` `src/node/tests.rs`, `src/rpc/server/tests_go_parity.rs`, `tests/rpc_v1_parity/ws.rs` | A panic of a handler, of the encoding of a result, and of the reply to that (nine calls recorded from go-zenon-v1) |
| `tests_timeout::*` (7) | `zenon-node` `src/rpc/server/tests_timeout.rs` | The 25 seconds of a request on a paused clock: from when they count, what each call of a batch answers, waiting for a thread, and which end a call reports |
| `ended::calls_whose_time_is_up_before_they_start` | `zenon-node` `tests/rpc_v1_parity/ended.rs` | 20 answers of go-zenon-v1 (`expired` in `testdata/vectors/rpc_v1_ended.json`) |
| `stale_acknowledgement_names_the_spork` (extended) | `zenon-node` `src/rpc/api/publish_tests.rs` | The spork named is one in force at the published frontier, also while the spork index is ahead of it (`MomentumStore.EnforcedSporks`) |
| `publish_ends_when_the_time_of_its_call_is_up`, `publish_whose_time_was_up_before_does_not_wait` | `zenon-node` `src/rpc/api/publish_tests.rs` | A publish that ends while it waits for a reorg names the reorg and why it ended; one that ended before names only that |
| `ended::publishes_that_end_during_a_reorg` | `zenon-node` `tests/rpc_v1_parity/ended.rs` | The answers of go-zenon-v1 to the same (`reorg` in `testdata/vectors/rpc_v1_ended.json`), also for a client that is gone |
| `admission_fence::tests::reorg_that_ends_after_the_caller_is_gone_gives_no_ticket` | `zenon-chain` `src/admission_fence.rs` | The second look at the context in `awaitAdmissionTicket` |
| `chain_bridge::tests::add_account_blocks_ends_when_the_peer_goes_during_a_reorg` | `zenon-protocol` `src/chain_bridge/tests.rs` | The error of a gossip message whose peer goes during a reorg names both, blames nobody and is no verdict on the blocks (go-zenon-v1 `admitDeferredTxBatch` drops it). `attribution::tests::failures_of_this_node_have_no_culprit` and `sidechain_rejection::tests::account_block_failures_blame_the_body_or_nobody` have both errors of a cancelled admission too |
| `sorted_page::tests::*` (5), `test_bridge_requests_far_back_are_found_in_steps`, `test_steps_to_a_page_stop_where_the_call_ends`, `embedded::bridge::tests::a_found_request_is_decoded_only_while_the_call_goes_on` | `zenon-node` `src/rpc/api/embedded/{sorted_page,tests,bridge}.rs` | Every page is that of the sorted list with at most 4096 entries or one page held; nothing goes on after the call (`TestLUP65Deep*`) |
| `heads_of_bridge_requests_are_what_decoding_gives`, `bridge_scans_ask_whether_to_go_on_before_every_entry` | `zenon-abi` `src/definition/tests.rs` | `TestLUP65ABIHeaderExtractorsMatchFullUnpack`; where the two bridge scans look at the call |
| `test_pillar_epoch_history_reads_only_the_records_of_its_page` | `zenon-node` `src/rpc/api/embedded/tests.rs` | One read per epoch, and a record of another pillar that is broken does not matter |
| `service::tests::an_ended_call_takes_no_thread`, `tests_go_parity_2::a_refused_notification_starts_no_task` | `zenon-node` `src/rpc/server` | What needs no thread or task takes none |

## 22. go-zenon-v1 Sync: Pillar

Behaviour follows go-zenon-v1 `dev` `5bc3368`, `internal/pillar`. No test was ignored. Paths are relative to `crates/`.

### 22.1 One Selection Before And After Dynamic Plasma

go-zenon-v1 `selector.go` selects a momentum's blocks in one way: contracts by address, then the user blocks that pay most for their base plasma. Before Dynamic Plasma only the price (`totalPlasma / basePlasma`) and the budgets (100 blocks) differ. The account pool's own filter, which took the first 100 blocks in the order of the pool, is gone.

| Retired test (`zenon-chain/src/account_pool_tests.rs`) | `PORTED ->` `zenon-pillar/src/tests/content_selector_legacy_test.rs` |
|---|---|
| `filter_blocks_to_commit_cap` | `a_momentum_has_room_for_a_number_of_blocks`, `a_contract_batch_without_room_keeps_back_nobody_else`. One that does not fit used to end the selection |
| `filter_blocks_to_commit_skips_oversized_block` | `an_oversized_block_keeps_back_nobody_else` |
| `filter_blocks_to_commit_skips_rest_of_oversized_account` | `an_oversized_block_keeps_back_those_above_it` |
| `filter_blocks_to_commit_skips_oversized_contract_batch` | `an_oversized_contract_batch_is_left_out_whole` |
| `filter_blocks_to_commit_budget_boundary` | `the_byte_budget_is_used_to_the_last_byte`, now with the selector's 16 bytes for list prefixes |
| `filter_blocks_to_commit_descendant_and_unencodable` | `a_block_that_cannot_be_encoded_keeps_back_nobody_else` |
| `filter_blocks_to_commit_full_momentum_packs_later_batches` | `a_full_momentum_still_takes_the_small_blocks_that_fit` |
| `filter_blocks_to_commit_unchanged_without_oversized_block` | `contracts_are_served_in_the_order_of_the_pool`, `the_larger_hash_breaks_a_tie`. The order of the user blocks is that of their prices now |
| `filter_blocks_to_commit_logs_oversized_block_once` | OBSOLETE: go-zenon-v1 logs nothing here, the selector does at debug level |
| `get_new_momentum_content_skips_oversized_receive` | `many_accounts_next_to_an_oversized_receive` |

New: `content_selector_legacy_test::{the_most_plasma_per_base_plasma_comes_first, compare_block_priority_before_dynamic_plasma}`, `zenon-node/tests/pillar_tests.rs::{before_dynamic_plasma_the_best_paying_blocks_come_first, a_momentum_full_to_the_last_byte_is_accepted}`, `zenon-chain/src/account_pool_reorg_tests.rs::pending_blocks_are_listed_by_address`.

Kept difference: go-zenon-v1 estimates how large a momentum gets on the wire (289 bytes, and 67 for each block next to its encoding), here the parts are measured. A momentum that is full to the last bytes may therefore have one block more or less than one of go-zenon-v1. Both fit a protocol message, and nodes do not check how a producer chose: `a_momentum_full_to_the_last_byte_is_accepted` imports such a momentum into a second node.

### 22.2 A Selected Block Is Executed Again

go-zenon-v1 executes every block again when it selects it, on the state of the momentum it makes (`validateBlock`, `selector.go:898`), and leaves out one that fails, with the blocks of the account above it. Here a block was only verified before it got into the pool. That is not enough: up to the momentum height 10,109,240 on mainnet an account may receive what was sent to another one, and this height counts for the momentum before the one that confirms the receive. A receive that is still pending then got into a momentum that every other node refuses. So the selection executes each block now, with the same effect on the others as in go-zenon-v1.

An import skipped the execution of a block that was in the own pool with the same bytes. go-zenon-v1 executes all blocks of a momentum (`MomentumVM.ApplyMomentum`), and so does this node now. It would have accepted that momentum.

| Test | What it covers |
|---|---|
| `zenon-node/tests/pillar_tests.rs::a_pending_receive_that_the_next_momentum_may_not_have_is_left_out` | The receive by another account, when the height is reached while it is pending. A second node imports what is made |
| `zenon-node/tests/pillar_tests.rs::what_a_rollback_left_in_the_pool_is_left_out` | A block above one that is no longer confirmed, and one that acknowledges a momentum that is gone. The pool keeps such blocks if a read fails while it looks for them |
| `zenon-node/tests/protocol_mock_tests.rs::test_insert_chain_checks_a_block_that_is_in_the_pool_again` | A momentum with that receive, at a node that has it in the pool and at one that does not |
| `zenon-node/tests/protocol_mock_tests.rs::test_no_own_momentum_has_a_contract_receive_that_came_with_plasma` | The receive with plasma, from a refused momentum with and without an own copy in the pool, and from a momentum that a longer branch replaced. Afterwards the node produces above the rule height for a third node |
| `zenon-node/tests/pillar_tests.rs::a_node_without_the_blocks_accepts_every_momentum_that_is_made` | A seeded search (`ZENON_PROP_SEED` moves it): two producers with random user blocks, valid or not, that part and join again, Dynamic Plasma activated on the way, prices that move with every momentum, and momentums too small for all blocks. A third node, which has none of the blocks, imports every momentum |
| `zenon-pillar/src/tests/content_selector_legacy_test.rs::{a_block_that_is_no_longer_valid_keeps_back_those_above_it, a_receive_that_is_no_longer_valid_keeps_back_its_contract}` | What a failure leaves out, that it takes no room, and which blocks are executed at all |

Kept difference: go-zenon-v1 checks the signatures of the best candidates in advance, on all CPUs, and executes the selected blocks a second time when the momentum is built. Here a selected block is checked and executed once, one after the other. In a release build it takes about 6 ms to make a momentum with the most user blocks before Dynamic Plasma (100), and 15 ms with it (200). The execution is 4 and 11 ms of that.

### 22.3 Contract Receives

go-zenon-v1 `updater.go` (`AutoReceiver`). The contracts receive one block each in turn. A slot makes at most 80, and the next slot goes on with the contract after the last one. A contract that fails keeps its turns. A block is generated and inserted under one admission ticket, not under the insert lock, and a reorg in progress or a halted chain ends the pass.

| go-zenon-v1 test | Rust test (`zenon-node/tests/pillar_tests.rs`) |
|---|---|
| `TestAutoReceiver_RoundRobinAcrossEmbeddedContracts` | `contracts_receive_in_turns_and_a_slot_has_room_for_80_receives`. The limit is the real one, so there are 84 calls instead of 4 |
| `TestAutoReceiver_ReorgFenceReturnsPartialPassWithError` | `a_reorg_in_the_way_ends_the_receives_of_the_slot`. Every attempt meets a reorg, instead of one reorg that outlasts the wait |

New: `a_contract_that_failed_gets_its_next_turn`, `a_receive_that_a_reorg_overlapped_is_made_again`, `a_slot_that_ends_does_not_wait_for_a_reorg`. All five failed before. `zenon-pillar` `errors::tests::a_reorg_and_the_end_of_the_slot_end_the_admission` lists the errors that end the pass; one of them is that of section 21 for a slot that ends while it waits for a reorg. A cancelled wait also ends the slot at once, without an attempt to update the contracts (`errors::tests::a_cancelled_wait_ends_the_slot`, failed before).

Changed: `Broadcaster::create_account_block` gets the insertion from its caller. The tests that call it (`handler_lifecycle_test.rs`, `protocol_mock_tests.rs`, `mock/zenon.rs`) pass one that takes the insert lock, as before; their assertions are the same.

### 22.4 Updates

go-zenon-v1 `updater.go` (`ContractUpdater.Run`). One admission ticket covers all updates of a slot, a failure of one contract does not end the run, an own update has to pay the price of the frontier, and a pending one is not made again before Dynamic Plasma either.

| go-zenon-v1 test | Rust test (`zenon-node/tests/pillar_tests.rs`) |
|---|---|
| `TestContractUpdater_ReorgWindowDuringRunIsNotReportedComplete` | `a_reorg_ends_the_updates_of_the_slot`. The Go test looks at the result of a run without due updates. Here that result is only a line in the log, so the test takes a run whose further updates are refused |

New: `an_update_that_fails_does_not_end_the_run`, `a_pending_update_is_not_made_again`, `an_update_below_the_price_of_the_frontier_is_refused`. All four failed before. `zenon-pillar` `worker_updater_test.rs::an_update_is_a_user_send_to_a_contract_that_has_updates` covers which pending blocks of the producer count as an update (`isCoinbaseUpdateBlock`): any block to an embedded contract with that calldata did.

### 22.5 What An Update Pays

go-zenon-v1 `updater.go` (`ComputeUpdatePlasma`). Under Dynamic Plasma an update pays twice the least fused plasma, or all that the producer has left if that is less.

| go-zenon-v1 test | Rust test |
|---|---|
| `TestContractUpdater_DynamicPlasmaHeadroomAndUnderpricedReplacement` | `zenon-pillar` `worker_updater_test.rs::update_plasma_is_that_of_go_zenon_v1` (the values are the output of the Go function) and `zenon-node` `pillar_tests.rs::updates_that_became_too_cheap_are_made_again` |

- `zenon-pillar` `worker_updater_test.rs::test_update_fused_plasma` changed: with less than twice the least it expected the least, now it expects all that is left. The price at `u64::MAX` is still in it.
- New: `pillar_tests.rs::an_update_pays_with_all_plasma_that_is_left`, failed before.
- New: `pillar_tests.rs::updates_after_the_activation_momentum_pay_the_lowest_price`, failed before. The momentum that Dynamic Plasma starts with has version 1 and says no prices. go-zenon-v1 (`ActivePrices`) takes the lowest price there, and pays twice that.
- `zenon-vm` `plasma::tests::available_plasma_v1_and_v2_accounting_and_clamping` changed: an account that has used more plasma than its fused QSR allows, since some of that was cancelled, has 0 left. It expected an error, as in go-zenon. go-zenon-v1 (`AvailableFusionPlasma`) returns 0 for the supervisor, the pillar and the RPC server.

### 22.6 Which Contracts Are Due

go-zenon-v1 `updater.go` (`contractNeedsUpdate`). The Accelerator is updated only while its own spork is active and its time is not over, the last second included. It was also updated when only the HTLC or the bridge spork was active, and after its end.

New: `zenon-node/tests/pillar_tests.rs::the_accelerator_is_updated_from_its_spork_to_its_end`, failed before in both cases. The expected updates are what `ContractUpdater.Run` of go-zenon-v1 made with the same sporks, period and frontier time.

### 22.7 The Block Of An Update

go-zenon-v1 `updater.go` (`buildAndSubmitUpdate`). The updater signs the block itself and has the supervisor execute it like a block from outside, so it is stored and published with an empty changes hash. Here it had the real one. The changes hash is not part of the block's hash.

New: `zenon-node/tests/pillar_update_block.rs::update_blocks_have_no_changes_hash`, failed before.

### 22.8 One Lock And A Time Limit For The Momentum

go-zenon-v1 `worker.go` (`buildAndCommitUnderL1`, `slotLateErr`). The momentum is built and inserted under one hold of the insert lock (`Broadcaster::create_momentum` takes a function that builds it). It has to be in the chain at most 3 s after the start of the slot and before the last 250 ms. That is checked before the wait for the lock, under it, and right before the insertion.

| go-zenon-v1 test (`pillar_test.go`) | Rust test (`zenon-node/tests/pillar_tests.rs`) |
|---|---|
| `TestPillarWorker_BroadcastLatenessGate_StartTimePlus3s` | `a_momentum_that_is_ready_too_late_is_dropped`, `a_late_slot_does_not_wait_for_the_insert_lock` |
| `TestPillarWorker_LateBuildDroppedWithoutCommit`: `build_finishes_*`, `late_slot_then_next_on_time_slot_*`, `short_slot_*` | `a_momentum_that_is_ready_too_late_is_dropped` |
| the same: `already_past_cutoff_rejected_before_L1_and_build` | `a_late_slot_does_not_wait_for_the_insert_lock` |
| the same: `committed_momentum_is_always_broadcast_*` | `a_momentum_in_the_chain_goes_out_at_any_time` |
| the same: `committed_without_broadcaster_*` | None: a pillar always has a broadcaster here |

The momentum goes to other nodes as it was built and is no longer read back from the store, so its blocks have to be in the order of its content already. `TestSelectAndBuildMomentum_AlignsAccountBlocksWithContent_MixedEmbeddedAndUsers` is `the_blocks_of_a_momentum_are_in_the_order_of_its_content`, which failed without that.

New: `a_slot_that_waited_too_long_for_the_insert_lock_builds_nothing`, `a_momentum_is_built_and_inserted_under_one_lock`. All of them failed on variants of the code without the check or lock in question; the old interface can't run them. `zenon-protocol` `chain_bridge::tests::a_producer_that_waited_writes_nothing_on_a_halted_chain` now also asserts that nothing is built during the import, nor on a halted chain, which it did at first: nothing was written, but a momentum was signed. The other callers of `create_momentum` in tests only changed its form.

New: `zenon-protocol` `chain_bridge::tests::an_own_momentum_that_can_not_be_stored_stops_the_node`, failed before. An own momentum that is in the chain, but could not be flushed to disk, was not sent, and the node went on and built on it. Now the chain is halted and the node told to stop, unless it is being stopped. In go-zenon-v1 the insertion itself writes, so it fails then and takes the momentum back.

### 22.9 The Order Inside A Slot

go-zenon-v1 `worker.go` (`PillarWorker.ProduceSlot`). A slot first lets the contracts receive, then sends the updates, and makes its momentum last, so that the momentum has these blocks. Before, the momentum came first and the blocks waited for the next one. What goes wrong with the receives and updates does not cost the slot its momentum, unless the slot is over or the chain is lost (`isFatalChainError`). A slot that waited for the one before it checks again whether the node is ready and whether the slot is over.

| go-zenon-v1 test | Rust test (`zenon-node/tests/pillar_tests.rs` unless named) |
|---|---|
| `TestPillarWorker_DeadlineSupervisorCancelAtEndTimeMinus250ms`: `already_past_hard_deadline` | `a_slot_that_is_over_does_nothing` |
| the same: `mid_slot_supervisor_cancels_*` | `zenon-pillar` `manager_gate_test::test_process_supervised_ends_slot_at_deadline_and_on_event_loop_cancel`, as before |
| `TestPillarWorker_UnlockL1BeforeBroadcast_ReadyGate_AndLifecycle` | `a_slot_that_waited_for_another_looks_again`; `zenon-pillar` `manager_gate_test::test_event_loop_runs_our_slot_and_stop_joins_it` |
| `TestPillarWorker_ProduceSlotAnchorsDelayedEmbeddedReceives` | `late_receives_see_the_momentum_of_their_sends`. A cancel of fused QSR from before it was due, instead of a vote for a pillar that was revoked |
| `TestPillarWorker_OnFatalErrorPropagation` | `zenon-pillar` `errors::tests::only_a_lost_chain_ends_a_slot`, `a_reorg_in_the_way_ends_the_receives_of_the_slot`. Who loses the chain tells the node here, not the pillar |

New: `a_momentum_has_the_receives_and_updates_of_its_own_slot` (after a slot nothing is pending, and its momentum has the receive), `a_slot_whose_receives_and_updates_fail_has_a_momentum`, `slow_receives_leave_no_time_for_the_momentum`. They, `a_slot_that_is_over_does_nothing`, `a_slot_that_waited_for_another_looks_again` and `late_receives_see_the_momentum_of_their_sends` failed before. go-zenon-v1 can return an unknown spork only from opening the chain and from the insertion of a momentum, so neither receives nor updates have that error; it is in the check all the same.

Also new: `a_slot_makes_nothing_after_its_end`, failed before in its three cases. go-zenon-v1 cancels a slot when its clock, asked every 100 ms, shows the last 250 ms. Here each step asks the clock itself before every block, as the task that stops the slot may be late.

These tests expected the old order. No assertion was dropped.

| Test | Change |
|---|---|
| `zenon-node` `mock::zenon::tests::test_state_producer` | The updates come from the producer of momentum 6, not 5: they are now made at the start of that slot. This follows from the order in `worker.go` and was not recorded with Go. They still lie between momentums 5 and 6, and the receives between 6 and 7 |
| `zenon-node` `mock::zenon::tests::test_producer_continues_after_failed_contract_insert` | One momentum more before, so height and producer are those of momentum 7, not 6. This follows from the same order, not from Go. The receives and their order are the same |
| `zenon-pillar` `manager_gate_test::test_event_loop_runs_our_slot_and_stop_joins_it` | The worker asks for readiness as well: 2 for the slot of the event loop, and 3 after the forced one, which only the worker checks. Both are exact. The stub consensus returns a pillar reader, whose methods are all unreachable |
| `chain_tests::test_account_pool_get_all_uncommitted_account_blocks`, `chain_tests::test_account_pool_cached_descendant_blocks_are_defensive_copies`, `protocol_mock_tests::test_insert_chain_contract_receive_with_plasma_of_which_the_pool_holds_the_real_one` | They need a pending receive, which a normal slot no longer leaves. `MockZenonImpl::insert_receives` runs a real slot that is too late for its momentum. Assertions unchanged |
| `protocol_mock_tests::test_no_own_momentum_has_a_contract_receive_that_came_with_plasma` | The same. Its search for the receive, which never ended in the new order, now stops after five momentums |
| `zenon-node` `rpc::api::embedded::tests::test_accelerator_get_all_enriches_only_the_page`, `mock::zenon::tests::test_producer_after_a_peer_inserted_the_same_receive`, `a_slot_that_ends_does_not_wait_for_a_reorg` | One momentum more, which confirms the calls first. Assertions unchanged |
| `an_update_below_the_price_of_the_frontier_is_refused` | The second node makes no updates itself. Assertions unchanged |
| `an_update_pays_with_all_plasma_that_is_left`, `updates_that_became_too_cheap_are_made_again` | They start at height 30, when the updates are due, and the slot is too late for its momentum, so that the updates stay pending. Assertions unchanged |

Four older tests make fewer contract receives now, because those of the last slot no longer follow its momentum: `a_node_without_the_blocks_accepts_every_momentum_that_is_made` (120 instead of 152, and its limits still hold), `update_blocks_have_no_changes_hash` (looks at the updates only), `test_insert_chain_side_chain_that_activates_dynamic_plasma_applies_its_send_rules` (those of the node that only finds the spork ids) and `test_account_block_verifier_embedded_sequencer_rejects_out_of_order_without_rollback` (reads confirmed state only). None of their checks needs the missing ones.

### 22.10 What Readers See During A Reorg

go-zenon-v1 `account_pool.go` (`AccountPool.GetFrontierAccountStore`). While a reorg runs, readers of an account get what is confirmed at the moment, with the pending blocks of before the reorg as far as they follow it. Before, the RPC server showed what the import had in the pool, so that pending blocks, balances and new tokens vanished until the end of the reorg. The lists of pending blocks were right already. The import, the supervisor and the pillar still work on the pool itself (`get_frontier_account_store`).

New: `zenon-node/tests/reorg_pool_tests.rs::{readers_see_the_blocks_of_before_a_running_reorg, readers_see_a_contract_as_before_a_running_reorg}`, both failed before, and `zenon-chain/src/account_pool_reorg_tests.rs::readers_get_what_follows_the_confirmed_state_while_a_reorg_runs`, which tests the function that is new.

As in go-zenon-v1 a reader only takes the pending batches out of the pool while it holds the pool's lock, and reads the store after that: the reorg waits for the same lock. `account_pool_reorg_tests.rs::readers_leave_the_pool_alone_while_they_read_the_store` checks this, and that nothing is read for an account without a pending block.

The ranking of the pillars (section 20) is shared as long as the pool has no block of the pillar contract. `reorg_pool_tests.rs::the_pillar_ranking_is_as_before_a_running_reorg` checks that the pending ones of before a running reorg count there too, as in go-zenon-v1 (`AccountPool.HasUncommittedBlocks`). It failed when both branches came together.

### 22.11 One Frontier For One RPC Answer

A method of go-zenon-v1 `internal/rpc` pins one `MomentumStore` and reads everything from it; pending blocks are laid over that store (`AccountPool.FrontierAccountStoreOverMomentumStoreErr`). Before, several of our methods took a second view, so that an answer could mix two frontiers when a momentum or a rollback came in between: the contract readers (momentum of one, storage of another), the tokens of the bridge requests, the balance in `getDelegatedPillar`, the fused QSR and the cache in `embedded.plasma`, and in `ledger` the confirmations of blocks, the tokens of an account and the token check of a publish. `AccountPool::get_account_store_over` and `PinnedFrontier` (`rpc/api/utils.rs`) replace these. As in go-zenon-v1, only the newest block (`getFrontierAccountBlock`) and the plasma that an account's blocks have used are from the pool of the moment.

A rollback took the momentums out of our store that an older view would still read, which the snapshots of go-zenon-v1 do not know. Some methods therefore read once more after a rollback, and others answered with an error. Section 23 ends both: the store that a method pins has them still.

New: `zenon-node/src/rpc/api/frontier_tests.rs` asks the RPC server while momentums are inserted or taken back right before or after the frontier is pinned (`zenon-chain` feature `test-hooks`). Each test runs twice: with momentums that are staged, and with ones that are on disk, as nearly all are on a node. Its tests failed before, except two. `an_ended_request_is_not_answered_after_a_rollback` was about the second read alone. `a_contract_is_read_from_a_frontier_that_was_rolled_back` has the rollback after the frontier is known; an earlier one makes the readers take a new frontier. `rpc/api/embedded/tests.rs::the_plasma_of_an_account_takes_one_cache_and_no_contract` checks that a plasma quote does not open what it does not need. In `zenon-chain/src/account_pool_reorg_tests.rs`: `readers_with_a_store_get_what_follows_that_store`, `an_unreadable_account_is_an_error_if_blocks_are_pending`, and `readers_leave_the_pool_alone_while_they_read_the_store` checks the new function too.

Changed: `rpc/api/embedded/tests.rs::OverlayFrontier` had two caches, one at the frontier and one that disagreed, to show which of them a quote used. A context now has the cache of its own frontier only, so there is no second one to disagree; `frontier_tests.rs::{fused_qsr_is_from_the_frontier, a_contract_is_read_from_a_frontier_that_was_rolled_back}` check it on the node. The expected quotes are the same. `test_bridge_unsigned_wrap_requests_enrich_only_the_page` also checks that one answer takes one frontier, and `rpc/api/tests.rs::test_check_token_id_valid_unknown_returns_data_non_existent` passes the store.

### 22.12 Mutations

`scripts/mutations/pillar.json` has 72 mutations of what 22.1 to 22.11 describe (76 before section 23.2), each with the test that catches it. Two entries of `p7.json` (`pillar_selector_plasma_skip_poisons_address`, `pillar_selector_price_skip_poisons_address`) got new anchors for the same lines.

## 23. go-zenon-v1 Sync: Reads Over A Rollback (`fix/store-reads-over-a-rollback`)

The reference is go-zenon-v1 `dev` `5bc3368`. No test was ignored. Paths are relative to `crates/`.

### 23.1 A View Reads What Was There When It Was Taken

go-zenon-v1 reads a `MomentumStore` from a snapshot of its database (`VersionedStore.AcquireView`, `internal/storage/versioned.go`), momentums and patches included. Ours are in the `HeightLog`, and a view from before a rollback got `StoreError::StaleSnapshot` for each of them, already between the cut and the new view. Now `pop_to` leaves the records that it cuts off to the views that can still ask for them. They are in memory, 64 MiB at most for all rollbacks together, and go with the last such view. A height that had no room is still `StaleSnapshot`, and nothing else is.

The other parts of a view did not change with a rollback before either: the tables of `redb` are a snapshot, runs of the `WriteOnceStore` and staged batches live as long as a view holds them, and the `HotStateCache` answers only the view of its own commit. `RollbackCache` knows heights and no branches: a view that a rollback went below leaves it alone now, where it had failed.

| Changed test | Pinned before | Pins now |
|---|---|---|
| `zenon-store` `height_log::tests::reorg_epoch_pins_prevent_cross_fork_bleed` | a pin from before a rollback gets `StaleSnapshot` | it gets the records of its branch, also after a second rollback |
| `height_log::tests::concurrent_pop_reappend_vs_readers_zero_corrupt` | readers get their branch or `StaleSnapshot` | they get their branch, every time |
| `height_log::tests::first_momentum_is_read_once_per_reorg_epoch` | height 1 is read again after each rollback; `StaleSnapshot` for an old pin | it is read again when a rollback has removed it; an old pin gets the old one |
| `height_log::tests::close_revokes_reads_and_all_write_paths`, `rollover_reopen_bitflip_pop_and_reconcile` | | the same, through the new functions |
| `height_log::tests::prop_height_log_matches_model_across_pops_and_reopens` | the log | pins that are held meanwhile, too |
| `batch_committer::tests::b3_pinned_frontier_view_and_historical_reject_cross_fork_bleed_after_reorg`, `hot_cache_serves_committed_momentums_and_invalidates_on_pop_to` | a view from before a rollback gets `StaleSnapshot` | it reads its own branch in every way there is |
| `zenon-consensus` `chain_ticker::tests::indexed_frontier_store_rejects_sibling_reorg_aba_on_delegations_and_timestamps` | the momentum before a time is `StaleSnapshot` after a reorg | it is the one of the branch of the store that was asked |

| New test | What it binds |
|---|---|
| `zenon-store/tests/views_over_a_rollback.rs::{a_view_on_disk_answers_the_same_after_rollbacks, a_view_with_staged_momentums_answers_the_same_after_rollbacks}` | Every answer of a view, in all tables and at all earlier heights, while the store rolls back three times and grows two other branches |
| `::old_and_new_views_do_not_share_what_differs_between_their_branches` | `RollbackCache` in both directions |
| `::a_view_taken_during_a_rollback_is_the_old_one` | Between the steps of `pop_to` a new view is the old state, and complete |
| `::a_rollback_that_a_crash_ends_is_done_or_not_done` | A store opened from the files after each step of `pop_to`. The order of the steps is as it was |
| `::readers_never_notice_a_rollback` | Four threads that read while the store goes back and forth |
| `height_log::tests::a_read_that_a_rollback_overtakes_gives_what_was_there_before` | A rollback in the middle of a read, whether that read worked or failed |
| `height_log::tests::removed_records_are_bounded_and_dropped_with_their_readers` | The bound, which heights get the room, and when it is given back |

The tests in `views_over_a_rollback.rs` failed before with `StaleSnapshot`, except the one about a crash.

`scripts/mutations/store_views.json` has 16 mutations of this. Nine entries of `p1a.json`, `p1b.json` and `p8.json` describe the same mistakes in the new code.

### 23.2 An Answer Is From The Frontier That Was Pinned

A method of go-zenon-v1 `internal/rpc` goes on with the `MomentumStore` it has pinned, whatever happens to the chain meanwhile. With 23.1 ours can do the same. The second reads after a rollback are gone (`ledger`, `ChainAt::frontier`), and so is `PinnedStagedView::is_stale`. The pillar rankings hand their store to the consensus (`computeAllPillarsRanked` in `api_pillar.go`, `PinnedFrontier::consensus_store`), where they had named its frontier and got "momentum store unavailable" if that had just left the chain.

`getUnconfirmedBlocksByAddress` and `getFrontierAccountBlock` pin the store first and ask the pool after that. So a block that a rollback gives back to the pool in between is listed as unconfirmed, with the confirmations it had before. That is go-zenon-v1's answer; the second read had hidden it.

| Changed test (`zenon-node/src/rpc/api`) | Pinned before | Pins now |
|---|---|---|
| `frontier_tests::an_answer_is_from_before_or_after_a_rollback_in_between` | the answer is from before or from after the rollback, for 10 methods | it is from before if the frontier was pinned before, and from after if not, and never an error, for 18 methods |
| `frontier_tests::a_contract_is_read_from_a_frontier_that_was_rolled_back` | three readers | also the ranking of the pillars |
| `frontier_tests::an_unconfirmed_block_has_no_confirmations` | also: a block that a rollback gives back to the pool has none | that part is in `what_the_pool_has_after_a_rollback_is_confirmed_as_before_it`, with the answer of go-zenon-v1 |
| `embedded::pillar::tests::nothing_is_said_about_a_momentum_that_left_the_chain` is OBSOLETE | the ranking at such a momentum is an error | the two tests above: it is the one from before |
| `embedded::pillar::tests::consensus_is_asked_once_per_frontier_while_the_pool_is_ahead` | counts `fixed_pillar_reader` | counts `fixed_pillar_reader_for_store` |

New: `frontier_tests::what_the_pool_has_after_a_rollback_is_confirmed_as_before_it`. In these tests each question goes to a new server now, so that no answer comes from an earlier one.

Four mutations of the second reads went from `pillar.json` with the code. `store_views.json` has four new ones, and three in `pillar.json` have new anchors.

### 23.3 The Protocol Layer Reads Once

`ChainBridgeImpl` had repeated a read for up to five seconds when a rollback had overtaken its view. It reads once now, as go-zenon-v1 `internal/protocol/manager.go`. So do the two requests for hashes of 25.9, which #34 had brought into that loop: a view keeps what a rollback removes, so there is nothing to ask again.

Changed: `zenon-protocol/src/chain_bridge/tests.rs::chain_reads_survive_a_concurrent_rollback` also has momentums that are on disk before the rollback, and asks for the newest hashes, which are of the heights that go away. Its other assertions are the same. One mutation in `store_views.json`: a rollback that leaves nothing to the readers makes it fail.

### 23.4 Range Scans Look At The Staged Momentums In The Range Only

`StagedBatch::collect_range_at` compared the key of each staged momentum with the bounds, for every range of `NomState`, although few ranges have momentums in them. It takes the heights from `compute_height_range` now. A scan that finds nothing takes 0.2 microseconds with 4096 staged momentums, in place of 13. The answers are the same: `zenon-store` `batch_committer::tests::a_range_finds_the_staged_momentums_in_it_and_no_others` passed before, too. Two mutations in `store_views.json`.

### 23.5 Notes From The Review Of The Pillar Branch

`getRequiredPoWForAccountBlock` says "toAddress is nil" before it reads the chain, as `api_plasma.go`. A ranking of the pillars has zeros for weights and statistics that the consensus cannot tell, as before and as in `computeAllPillarsRanked` (`api_pillar.go`). But such zeros were kept for the frontier, also while the pool holds blocks of the pillar contract and the ranking itself is not kept. `weightsCache` and `statsCache` (`legacy_dpos.go`) keep answers only, and so do we now, each on its own.

Changed: `zenon-node` `rpc::api::embedded::pillar::tests::consensus_is_asked_once_per_frontier_while_the_pool_is_ahead` counts the questions for weights and for statistics, where it had counted the readers.

| New test (`zenon-node/src/rpc/api/embedded`) | What it binds |
|---|---|
| `tests::a_send_without_a_recipient_is_refused_before_the_chain_is_read` | The order of the errors |
| `pillar::tests::what_the_consensus_cannot_tell_is_zero_until_it_can` | The next ranking asks again, and only for what is missing |
| `pillar::tests::a_ranking_without_weights_is_kept_until_the_next_frontier` | `pillarRankingCache` keeps a ranking with zeros. It passed before, too |
| `pillar::tests::a_call_that_ends_while_it_waits_for_the_consensus_has_no_ranking` | An ended wait is an error and no zero |

Four mutations in `store_views.json`.

### 23.6 Blocks That Wait In The Pool Are No Reader

`GetFrontierAccountStore` and `GetAccountStore` (`internal/chain/account_pool.go`) take a view of the confirmed state for each read. Ours came out of the `AccountManager`, which had one for as long as it had blocks. After a side chain that was refused, the managers of before it came back, and with them their view: the store then kept what the first rollback had removed until the next momentum, although nobody was reading. A manager has only the id of the confirmed block now.

So a reader can come between a momentum, or a rollback, and what the pool does about it. It gets the batches that follow what is confirmed at that moment, as `changes_on_top` had it already for readers during a reorg.

| Changed test | Pinned before | Pins now |
|---|---|---|
| `zenon-chain` `account_pool::tests::uncommitted_listing_committed_state_below_manager_with_pending` | the frontier of an account is its newest pending block, although a rollback has removed the one below | it is the confirmed block, as `GetFrontierAccountStore` has it. The lists are as they were |
| `account_pool::tests::rebuild_advancing_stable_overlay_reconstruction` and the others that use `read_value` | values out of the manager | the same values, as a reader of the pool gets them |
| `account_pool::reorg_tests::readers_leave_the_pool_alone_while_they_read_the_store` | two ways to read | also `get_frontier_account_store` and `get_account_store`, and before a reorg |
| `zenon-node` `rpc::api::frontier_tests` | the answers | also that the store keeps nothing once a request has its answer |

| New test | What it binds |
|---|---|
| `zenon-node/tests/reorg_pool_tests.rs::pending_blocks_keep_nothing_that_a_rollback_removed` | Refused and winning side chains with blocks in the pool, with and without a reader. It failed with 2,365 bytes after the first refused one |
| `zenon-node/tests/protocol_mock_tests.rs::an_import_makes_the_store_keep_nothing_of_a_branch` | The same through `insert_chain` |
| `zenon-chain` `account_pool::tests::a_batch_that_was_just_confirmed_is_read_as_it_was_confirmed` | A batch that is confirmed comes from the store, one that is not from the pool |

Five mutations in `store_views.json`. Three entries of `pillar.json` describe the same mistakes in the new code.

A block above one that is no longer confirmed has no account store now, so executing it fails where the pillar looks at its predecessor as well. `what_a_rollback_left_in_the_pool_is_left_out` can't tell the two apart any more. New for the pillar alone: `zenon-pillar` `worker_momentum::tests::a_block_stands_on_what_was_selected_or_confirmed`, and the mutation `pillar_selected_block_stands_on_an_unconfirmed_one` of `pillar.json` runs that.

A reader needs the newest confirmed block to tell which pending ones follow it. If that can't be read, the store it gets fails each read with that error, so nobody takes the account for one without pending blocks. New: `zenon-chain` `account_pool::reorg_tests::an_account_that_could_not_be_read_is_not_one_without_pending_blocks`, with a mutation in `store_views.json`. The fixture's `set_readable` counts for the stores that are already there, too, and for scans.

### 23.7 An Election Is Worked Out On The Chain It Is Asked About

`delegationsAtWithStepper` (`internal/consensus/points/points.go`) and `PillarDelegationsByEpoch` (`legacy_dpos.go`) step back from the view of the `MomentumStore` they are given. Ours looked the momentum that decides an election up on the chain of now. If a rollback had just taken it away and the election was in no cache, there was no answer, and a ranking of the pillars had zeros. Now `ElectionManager::delegations_for_proof` asks the store it was given if the chain does not have the momentum. The state after a momentum follows from its hash, so nothing that had an answer has another one.

New: `zenon-node` `rpc::api::frontier_tests::an_election_is_worked_out_on_a_chain_that_was_rolled_back`. It failed with `MissingProofMomentumStoreForTick`. Three mutations in `store_views.json`, and one entry of `p3.json` has a new anchor.

### 23.8 The Pool Keeps What Each Batch Changes, And Nothing Put Together From It

This branch and `fix/account-block-gossip` (#33) both needed it. It came to `dev` with the latter, so the tests, those that changed for it, and its mutations are in 25.1 and `gossip.json`.

Two things are different since the two are together. An account with pending blocks keeps no view of the confirmed state (23.6), so whoever reads takes the changes of the batches along (`ListedBatch`), looks at what is confirmed at that moment, and leaves out what that has already (`view_with`). And a block finds the pending ones below it taken out if they are confirmed by now (23.9). `read_value`, `the_state_holds_only_the_batches_that_are_left` and `rebuild_advancing_stable_overlay_reconstruction` read an account that way; what they assert is as in 25.1. Three mutations of `gossip.json` describe the same mistakes in this code.

### 23.9 A Block Goes On Top Of What Is Confirmed When It Comes

The pool hears of a momentum or of a rollback a little later than the store, and an account it could not read then keeps its pending blocks. `addAccountBlockTransaction` reads the last confirmed block of the account once and takes out what does not follow it (`pruneConfirmedPrefixLocked`) before it looks at anything else. Ours left the pending blocks as they were: a block that fitted the chain was refused, or came to stand behind one that is not in the chain any more, and what had been confirmed still counted for the limits and the expiry clock.

New, all three failed before: `a_block_goes_on_top_of_what_is_confirmed_when_it_comes` (a rollback, another block confirmed, all or part of the pending ones confirmed; a block from a peer and one of a reorg), `an_insert_reads_the_confirmed_block_once` (`account_pool_reorg_tests.rs`), `blocks_that_were_just_confirmed_take_no_room` (`account_pool_liveness_tests.rs`). Four mutations in `store_views.json`. `get_account_manager_locked` is a helper of the tests now; the pool makes a manager only with the confirmed block it has just read.

### 23.10 The Pool Keeps No Rule That Holds A View

With Dynamic Plasma active, how old the momentum may be that a user block acknowledges depends on the chain. `addAccountBlockTransaction` makes that rule (`NewAcknowledgementRequirement`) from the view it has just taken and releases the view before it returns. Ours kept the rule until the next momentum, and with it a view: a momentum taken back because an index refused it stayed in memory, 735 bytes in the test, and the staged batch from before the storage was written was held as well. Now the pool makes the rule for one block or one momentum. A rule that can't be read postpones the clean-up after a rollback as in `pruneAfterRollbackAtLiveFrontierDeferred`; ours took out what it could judge without it.

New, all failed before: `under_dynamic_plasma_the_pool_is_no_reader_of_the_chain` (`zenon-node`, `protocol_mock_tests.rs`: `removed_bytes()` is 0 after `rollback_failed_insert`, and nobody but the test holds the view from before `drain_storage()`), `account_pool::tests::the_recency_rule_is_that_of_the_frontier_when_a_block_comes` and `an_unreadable_recency_rule_postpones_the_cleanup_after_a_reorg`. `stale_acknowledgement_rejected_at_admission` and `unreadable_requirement_refuses_admission` no longer call `prime_acknowledgement`, which is gone; what they assert is as before. One mutation in `store_views.json`.

### 23.11 Pending Blocks Are Listed Without Reading Under The Pool's Lock

`GetUncommittedAccountBlocksExpanded` copies the pending blocks of one account under the pool's lock, and its callers leave out what is confirmed by now. Ours read the confirmed block of every account while the pool was locked, also of an account without a pending block, and `get_all_uncommitted_account_blocks` held the lock until the last account was copied. Now each account is locked by itself, as `a6305f72` in `fix/account-block-gossip` does it, and the store is read after that, for accounts with pending blocks only.

New, failed before: `account_pool::reorg_tests::pending_blocks_are_listed_without_reading_under_the_pools_lock`. `uncommitted_listing_at_u64_max_does_not_overflow` asks the public function only; the inner one it also called is gone. Two mutations in `store_views.json`.

### 23.12 A Block Is Checked On One View Of The Chain

`addAccountBlockTransaction` takes one view of the chain for the last confirmed block of the account, for the height at which the block came, and for the rule of 23.10, which reads the identifier of the frontier first (`NewAcknowledgementRequirement`). Ours took a view for the account and another one for the rest. If the chain was stopped in between there was no second one, and a user block got in without the rule. Without Dynamic Plasma an unreadable frontier went unnoticed. The clean-up after a reorg, too, read each account from a view of its own instead of the one it judges the blocks on (`planPruneAfterRollbackLocked`).

`GetAccountStore` looks for the block of a batch only. Ours also found the sends inside a contract receive and gave out the state after the whole batch for them. A block on top of such a send was refused later, when it was put into the pool.

New, all four failed before: `account_pool::tests::a_block_is_checked_on_one_view_of_the_chain`, `an_unreadable_frontier_refuses_a_block_without_dynamic_plasma_too`, `the_cleanup_after_a_reorg_reads_every_account_from_one_view`, `there_is_no_state_inside_a_batch`. The chain in `account_pool_liveness_tests.rs` has its accounts in the store as well now, and counts reads of their last block there; no assertion changed. Four mutations in `store_views.json`.

The node fault `pool-batch-boundary-ignored` lets a block split a batch, as before, but `bend_pool_recency_pool_replacement_batch_and_force_add_parity` notices it at scenario 17 instead of 20 now, so its evidence in `test/bend/node_faults.py` changed. In scenario 17 a block comes on top of the send inside a batch. The stand-in for the VM in that test (`insert_batch_into_pool`) asked `get_account_store` for the state after that send, got the one after the whole batch, and refused the block for its balance before the pool saw it. There is no such state now, so the pool's own check has to refuse the block, and the fault is that this check is gone.

### 23.13 The Delegations Of An Epoch Take One Walk Down The Chain

`GetPillarDelegationsByEpoch` (`legacy_dpos.go`, P3-01) needs the delegations at the proof momentum of each of the 288 ticks of an epoch. While a node runs they are in memory. After a start they are not, and ours built the state at each of them on its own: every time from the frontier down, so an undo record near the frontier was read or merged up to 288 times. The node stood still meanwhile, and a stop had to wait. Go steps down once (`MomentumPool.OpenHistoricalStepper`). Now ours does, too: `zenon-store` `HistoricalStepper`, `zenon-chain` `MomentumStepper`, `ElectionManager::delegations_for_proofs`.

After a rollback the same happened at the end of every epoch until the node was where it had been. The elections of these momentums are still stored, so nobody asked for the delegations behind them when the momentums came again. `ElectionManager::insert_momentum` keeps them now.

The delegations at a momentum follow from its hash, so no answer has changed. If several proofs of an epoch are missing, the error names the last tick instead of the first, as the walk begins there.

| New test | What it binds |
|---|---|
| `zenon-store/tests/views_over_a_rollback.rs::a_walk_over_a_view_finds_the_states_of_single_heights` | The states of a walk are those of `historical_view`, in any order; the `RollbackCache` stays as it is |
| `zenon-consensus/tests/consensus_integration.rs::the_delegations_of_an_epoch_take_one_walk_down` | One walk, from the newest proof to the oldest, each height once, on the chain that was asked about if it can walk |
| `zenon-consensus` `election::tests::delegations_are_kept_for_an_election_that_was_stored_before` | What `insert_momentum` keeps |
| `zenon-node` `rpc::api::frontier_tests::the_delegations_of_an_epoch_are_those_of_its_ticks` | The same delegations as from each tick alone, staged and on disk, for the VM and for a request, and after another branch has come in place of the momentums |

Changed: `everything` in `views_over_a_rollback.rs` walks down each view as well, so all tests of that file bind the walk. `election_delegations_for_proof_rejects_sibling_reorg_aba` gets its index from a function that the new test uses, too; it asserts the same. Seven mutations in `store_views.json`.

Two points from the review came later (`fix/pillar-slots`). `MomentumStepper` walked down to the height of a momentum before it saw that this is one of another branch. It looks for the hash first now, like go-zenon-v1 (`IsCanonical`), and `chain_walk_of_a_height_without_its_hash` leaves out that check. `delegations_are_kept_for_an_election_that_was_stored_before` had the index at the proof momentum, where any lookup finds the delegations. In the node the index is one momentum further by then, and so it is in the test now. The mutation `consensus_stored_election_asks_for_the_newest_delegations` is new.

## 24. go-zenon-v1 Parity: Verdicts, Error Classes and Texts (`fix/verifier-verdict-parity`)

Who is blamed for a refused momentum follows from the class of its error, so these are ports of go-zenon-v1 `internal/vm/vmerr`, `internal/vm/verifier` and their callers. No consensus result changes.

### 24.1 The Height Of The Contract-Receive Rules

go-zenon-v1 `common/params.go` (`ContractReceiveRulesEnforcementHeight`). The contract-receive and descendant rules started with the second community spork window. They have a height of their own now, the same one on Alphanet.

| Test | Change |
|---|---|
| `zenon-vm` `supervisor::tests::preverified_contract_receive_rules_enforced_at_renewal_height_boundary` | Is `preverified_contract_receive_rules_enforced_from_their_own_height` and sets that height. Assertions unchanged |
| `zenon-vm` `verifier::{momentum::tests::contiguity_matches_go_zenon_v1, account_block::tests::{descendants_of_a_user_send_link_as_in_go_zenon_v1, contract_receive_descendant_errors_match_go_zenon_v1}}`, five tests of `protocol_mock_tests` | Set the new height. Assertions unchanged |
| `zenon-node/tests/v1_execution_chains.rs` | The rules start at height 75 of the four chains and the window at 90. Generated again with go-zenon-v1: only that parameter was added |

### 24.2 The Blocks Of A Detailed Momentum

go-zenon-v1 `internal/vm/verifier/momentum.go` (`VerifyDetailedContentMatch`). The verifier took the blocks in any order and sorted them; the bridge had a check of its own in front of it that refused another order. The verifier compares by position now, and the bridge, the downloader and the pre-verification use its function. Who is blamed stays the same: whoever delivered the blocks, and the hash of the momentum is not remembered.

| Test | Change |
|---|---|
| `zenon-protocol` `chain_bridge::tests::validate_prefetched_blocks_count_is_the_verifiers_rule` | OBSOLETE: the function is gone. That the verifier has the only limit is `zenon-vm` `verifier::momentum::tests::content_forged_base_plasma_and_immutability_and_bounds` and `protocol_mock_tests::test_insert_chain_content_count_at_the_plasma_budget` |
| `zenon-protocol` `chain_bridge::tests::validate_prefetched_blocks_structural_checks_still_apply` | PORTED -> `zenon-vm` `verifier::momentum::tests::blocks_match_content_as_in_go_zenon_v1`, with the texts go-zenon-v1 prints. A header listed twice is no longer a mismatch there: as in go-zenon-v1 the second block does not extend the first (`account-block previous block is missing`), `protocol_mock_tests::test_insert_chain_rejects_duplicate_prefetched_blocks` |
| `protocol_mock_tests::{test_insert_chain_rejects_malformed_prefetched_blocks_before_touching_pool, test_insert_chain_rejects_prefetched_blocks_out_of_content_order}` | Also check the text and that the body is blamed |
| `protocol_mock_tests::test_insert_chain_rejects_duplicate_prefetched_blocks` | Also checks the text, which is the one above |

### 24.3 Amounts Of More Than 32 Bytes

go-zenon-v1 `internal/codec/rlp/rlp.go` (`DecodeUint256`). Such an amount fails the whole message, and the peer is disconnected. Before, the block was decoded and refused later (`account-block amount is too big`). `zenon-common` `rlp::decode_wire_int` had no other use and is gone.

New: `zenon-nom` `nom_unit_tests::an_amount_over_256_bits_fails_the_whole_message`, failed before.

| Test | Change |
|---|---|
| `zenon-nom` `nom_unit_tests::test_protobuf_and_rlp_malformed_bytes_never_panic` | 2^256 survives protobuf only. That it did in RLP was the old behaviour |
| `zenon-nom` `prop_tests::prop_wire_codecs_iterative_10k_tag16_fixed32_nested_rlp_and_leu64_keys` | A block with a wider amount must not decode from RLP; all others still round-trip |

### 24.4 The Texts Of The Price Comparison

go-zenon-v1 `internal/pow/dynamic_plasma.go`: `block has the same price`, `block has a worse price`. The two texts in `testdata/vectors/pow_dp.json` are now what go-zenon-v1 prints.

New: `zenon-pow` `tests/oracle_price_errors.rs`, the same file as on `test/oracle-go-zenon-v1`, failed before.

| Test | Change |
|---|---|
| `zenon-pow` `oracle_parity::{oracle_higher_price_parity, oracle_block_base_plasma_parity}`, `dp::tests::base_plasma_and_edge_branches` | Expect the new texts |

### 24.5 The Cause Of A Halted Chain

go-zenon-v1 `internal/chain/momentum_pool.go` (`ErrCanonicalStateUncertain`, `joinRollbackErr`), `internal/protocol/reorg.go`, `internal/protocol/pipeline/pipeline.go`. The cause starts with `chain: canonical state uncertain after failed rollback` on every path that halts the chain, then the failure of the rollback, then what it was for. `Chain::halt` puts the text there, so its callers can't forget it.

New: `zenon-chain` `error::tests::an_uncertain_state_is_worded_as_in_go_zenon_v1`.

| Test | Change |
|---|---|
| `zenon-chain` `account_pool::reorg_tests::panic_at_the_end_of_a_reorg_ends_all_admission`, `zenon-node` `publish_tests::publish_is_refused_once_a_reorg_failed_for_good` | Expect the text in front of the cause |
| `zenon-protocol` `chain_bridge::tests::{insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain, insert_chain_halts_admission_before_fatal_on_canonical_state_uncertain, nothing_is_imported_into_a_halted_chain, an_own_momentum_that_can_not_be_stored_stops_the_node}` | Also check how the cause starts |
| `v1_execution_chains`, `pillar_tests`; the helpers of the tests in `zenon-app` `src/controller.rs` (`lose_chain`) and `zenon-pillar` `src/tests/manager_gate_test.rs` (`pillar_with_a_slot`) | Pass a `ChainError` to `Chain::halt`. Assertions unchanged |

### 24.6 An Account Block Whose Previous Block Went Away

go-zenon-v1 `internal/vm/supervisor/supervisor.go` (`ApplyBlock`, `VerifyAndApplyContractReceive`) and `internal/vm/verifier/context.go` (`AccountStoreAt`). If the second lookup, after the verifier's, finds no such block, the answer is `account-block previous block is missing`, as from the first one. A store that can't be read stays an internal error.

New: `zenon-chain` `account_pool::reorg_tests::account_store_at_a_frontier_is_found_missing_or_unreadable`.

| Test | Change |
|---|---|
| `zenon-vm` `supervisor::tests::generate_from_template_nil_account_store_is_an_internal_error` | Is `.._is_previous_missing`. It said "as in go-zenon-v1", which has no templates and answers this in `ApplyBlock` |
| `zenon-vm` `supervisor::tests::missing_snapshots_are_internal_errors` | An unknown previous block is `AbPreviousMissing`; momentum and cache stores as before |
| `zenon-vm` `supervisor::tests::generate_from_template_nil_cache_store_is_an_internal_error` | The template follows the account's last block, so that the test gets to the cache store |
| `zenon-vm` `supervisor::tests::a_stopped_chain_is_an_internal_error` | Also asks for the account store alone |

### 24.7 Recency Verdicts And The Texts Of The Verdicts

go-zenon-v1 `internal/vm/vmerr/errors.go`, `internal/vm/verifier/momentum.go` (steps 9 and 10) and `internal/chain/recency.go`. A momentum that acknowledges an unknown momentum and one that acknowledges a stale one get different verdicts, both without details of the block. The texts are those that go-zenon-v1 prints.

New: `zenon-vm` `verifier::errors::tests::verdict_texts_match_go_zenon_v1`, `verifier::momentum::tests::acknowledgement_recency_matches_go_zenon_v1`.

| Test | Change |
|---|---|
| `zenon-vm` `verifier::errors::tests::all_73_verdicts_are_validation_errors` | Is `all_74_..`: `missing momentum` is a verdict of its own |
| `zenon-vm` `verifier::momentum::tests::content_verdicts_match_go_zenon_v1` | An unknown acknowledged momentum is `MStaleAcknowledgementMissing`, not a stale one with a detail |
| `zenon-vm` `verifier::momentum::tests::dp_verdicts_classification` | The verdict has no counts, as in Go |
| `zenon-vm` `oracle_parity::scenario_11_pow_spork_gate_pr346`, vector `vm_scenarios.json` `verifier_in_momentum_err` | The text of go-zenon-v1, without the detail of the old node |
| `zenon-protocol` `sidechain_rejection`, `attribution`, `zenon-node` `protocol_mock_tests`, `zenon-pillar` `src/errors.rs` `errors::tests::only_a_failure_of_this_node_is_an_error` | Patterns only |

### 24.8 A Token String That Is Not UTF-8

go-zenon-v1 `internal/vm/contracts/liquidity/methods.go` and `internal/types/zts.go`: `SetTokenTuple` answers what is wrong with the bech32 string, also when its bytes are no UTF-8. No test changed.

New: `zenon-vm` `group_a::liquidity::tests::set_token_tuple_reports_what_is_wrong_with_the_token_string`.

### 24.9 Listing The Sporks

go-zenon-v1 `internal/chain/recency.go` (`NewAcknowledgementRequirement`) and `internal/chain/momentum_store_sporks.go` (`EnforcedSporks`). Same results, fewer reads: the recency rule lists the sporks only once Dynamic Plasma is active, and a momentum without blocks does not ask for it. No test changed.

New: `zenon-chain` `momentum::ledger_store::tests::sporks_are_only_listed_once_they_matter`.

### 24.10 An Internal Error Wrapped As A Descendant's

go-zenon-v1 `internal/vm/vmerr/errors.go` (`IsValidationError`): what wraps `ErrVerifierInternal` is no verdict, also inside `DescendantVerifyError`.

| Test | Change |
|---|---|
| `zenon-vm` `verifier::errors::tests::descendant_verify_error_keeps_its_cause` | Also: a wrapped internal error is no verdict |
| `zenon-protocol` `attribution::tests::failures_of_this_node_have_no_culprit` | One more case: an internal error of a descendant |

### 24.11 Who Holds The Spork Authority

go-zenon-v1 `internal/vm/abi_common/context.go` (`CheckSporkAuthorityReceive`): the spork address of the genesis needs no window, also if it is the community spork address. Only a custom genesis can make them equal.

New: `zenon-vm` `group_a::spork::tests::the_spork_address_of_the_genesis_needs_no_window`.

| Test | Change |
|---|---|
| `zenon-vm` `group_b::plasma::tests::set_variables_authorization_windows_and_bounds` | Also sets the variables from such an address outside the windows |

### 24.12 Contract Calls That Can't Be Made Or Read Their State

go-zenon-v1 `internal/vm/supervisor/vm.go` (`generateEmbeddedReceive`) and `internal/vm/contracts/accelerator/update.go`. No call leaves such a state behind, so these are never seen on a chain. Whatever the method lookup fails with is refunded, not only an unknown method. The accelerator does not skip a phase: a missing one rolls the call back and one that does not decode stops it. The cap on the sends of a call has the text of `nom.ErrMaxDescendantDepth`.

New: `zenon-vm` `vm::tests::a_send_to_a_contract_that_is_not_active_is_refunded`, `group_a::accelerator::tests::update_does_not_skip_a_phase_it_can_not_read`.

| Test | Change |
|---|---|
| `zenon-nom` `nom_unit_tests::test_account_block_marshal_check_descendant_depth_is_bounded`, `test_de_proto_account_block_error_stack_safety_at_10k_and_10k1` | The text of go-zenon-v1 |

### 24.13 A Corrupt Point At The Start

go-zenon-v1 `internal/consensus/points/points.go` reads no point at the start (`NewPointStore`); one that does not decode is an error for who asks for it (`loadPeriodPoint`). `PointsImpl::new` only looks which periods are stored. No test changed.

New: `zenon-consensus` `points::tests::a_corrupt_point_does_not_stop_the_start`.

### 24.14 Contract Records That Do Not Decode

No contract writes such a record, so none of this is ever seen on a chain. go-zenon-v1 `internal/vm/contracts/liquidity/storage.go` and `internal/vm/contracts/bridge/storage.go`: a token tuple, a token pair or a stake entry that does not decode stops the call instead of being left out. `internal/vm/contracts/pillar/update.go`: the history of an epoch shows the blocks of a pillar that no slot was given to. No test changed.

New: `zenon-abi` `definition::tests::a_part_that_does_not_decode_is_not_left_out`, `definition::tests::accumulated_bridge_fees_wrap`, `zenon-vm` `group_b::pillars::tests::a_pillar_without_an_expected_block_keeps_its_statistics`.

### 24.15 Test Helpers Map Plasma Errors As The Node Does

The verifiers the tests build now use `VmExecError::into_verifier_error`, as `zenon-node` does, instead of making every failure an `Other`. No assertion changed: `zenon-node` `protocol_mock_tests`, `pillar_tests`, `publish_tests`, `bend_laws`, `v1_execution_chains`, `zenon-protocol` `chain_bridge::tests`, `bend_sync_reorg`.

### 24.16 Everybody Is Told The Same About A Halted Chain

go-zenon-v1 `internal/protocol/reorg.go` (`applyLocked`), `internal/protocol/pipeline/pipeline.go` (`handleChunkErr`) and `internal/chain/momentum_pool.go` (`AddMomentumTransactionDeferred`). The failure that halts the chain is one error for the pool, the log, the node and the caller. Three paths halted the chain, but logged and returned an error that did not say that the state is uncertain: an old branch that can't be put back, an own momentum that is in the chain but not stored, and refused momentums that can't be taken back. `Chain::halt` now returns the error to use. What a side chain or batch was refused for comes last in it.

go-zenon-v1 was run for an own momentum whose cache can't be written. It takes the momentum back (`chain: local index, cache, or storage update failed`) and goes on. If that fails as well, the momentum stays in the chain, and the error is `ErrCanonicalStateUncertain`. Here the momentum is never taken back, so it is always the latter. If the rollback before the old branch has halted the chain itself, go-zenon-v1 has the words `chain: canonical state uncertain after failed rollback` twice, here they are there once.

| Test | Change |
|---|---|
| `zenon-protocol` `chain_bridge::tests::insert_chain_calls_fatal_when_side_chain_restore_fails` | Also with a momentum or its cache that can't be put back. Checks class, text and log line. Failed before |
| the same: `an_own_momentum_that_can_not_be_stored_stops_the_node` | Checks class, text and log line. Failed before |
| `zenon-protocol` `pipeline::tests::rewind_that_fails_ends_block_admission` | Checks class and text, which used to be only the failed rollback. Failed before |

### 24.17 The Recency Rule Reports What It Can't Read

go-zenon-v1 `internal/chain/recency.go` (`NewAcknowledgementRequirement`): the identifier of the parent comes first, and sporks that can't be read are an error as they are, not one with other words around it.

| Test | Change |
|---|---|
| `zenon-chain` `momentum::ledger_store::tests::sporks_are_only_listed_once_they_matter` | Checks the class of the error, which used to be `Other` |

### 24.18 Setting A Network Of The Bridge

go-zenon-v1 `internal/vm/contracts/bridge/methods_admin.go` (`SetNetworkMethod.ReceiveBlock`) never reads the network it replaces. Before, one that does not decode stopped the call. No contract writes such a record. go-zenon-v1 was run on one, and replaced it.

New: `zenon-vm` `group_a::bridge::tests::set_network_does_not_read_the_network_it_replaces`.

### 24.19 `VmExecError::is_validation_error`

Removed, as only a test called it. `zenon-vm` `bend_ledger` asks the `VerifierError` in it, as the node does. The assertion is the same. So does the mutation `pillar_refused_momentum_of_this_node_is_no_error`, which called it in the code it puts in: the fault is the same.

## 25. go-zenon-v1 Sync: Gossip (`fix/protocol-gossip-parity`)

### 25.1 A Momentum Is Executed Outside The Account Pool

go-zenon-v1 `momentum_vm.go` (`MomentumVM.ApplyMomentum`). The blocks of a momentum are executed on an overlay of their own (`zenon_chain::MomentumOverlay`), and the account pool learns of them when the momentum is committed. Before, the import put them into the pool and took them out again if the momentum was refused. Anybody can send such a momentum: signature, public key and changes hash of an account block are covered by no hash, so a copy of the newest momentum with one of them altered gets as far as its execution. Until it was refused, other blocks were pending than before, and a good block that follows a pending one was refused.

New: `protocol_mock_tests.rs::an_invalid_momentum_is_not_seen_in_the_pool_while_it_is_executed`, failed before.

The overlay keeps one state per account, that after its last block, and the patch of each block. Its first version kept the whole state after every block, so 200 blocks of one account with 1 KiB of data took 28 MB instead of 0.8 MB, and a momentum full of them took all memory. New: `zenon-chain` `momentum_overlay::tests` (5 tests; `what_is_kept_grows_with_the_blocks_not_with_their_square` failed before). A confirmed state that cannot be read is an error of this node there, as in the account pool (24.6), and no missing block: `a_state_that_can_not_be_read_is_an_error`.

The account pool kept its pending blocks in the same way. It allows 500 per account, which is little for one account (0.2 GB) and a lot for all it has room for. It keeps only what each batch changes now, as go-zenon-v1 does (`account_pool.go`, `applyPatchToOverlay`): whoever reads an account takes these patches along and puts the state together once the pool is no longer locked. New: `account_pool::tests::pending_blocks_are_kept_once` (failed before), `the_state_after_each_pending_block_can_be_read` and `the_state_holds_only_the_batches_that_are_left`. Changed: `rebuild_advancing_stable_overlay_reconstruction` asks for the batches up to a block instead of a view of it. Batches lost their number, which nothing used any more: `rebuild_rebases_manager_in_place` counts them and `atomic_batch_id_groups_contract_receive_and_descendants_on_pop_and_rebase` compares their identifiers instead.

A version in between kept the state after the last batch as well. An insert copied it, and one that replaced a block put it together again, while no momentum could get in: about 0.3 ms for a tiny block at height 500, and one `TxMsg` can bring 25,000 of them. An insert looks at no state now. New: `account_pool::tests::an_insert_does_not_go_through_the_pending_blocks`, failed before. It inserts through the pool, as `pending_blocks_are_kept_once` does now, which added to an account directly.

A batch that comes with the same identifier takes the place of the old one, and the later ones stay as they are. In go-zenon-v1 `addAccountBlockTransaction` does this for a contract receive that comes without its plasma fields, and `ForceAddAccountBlockTransaction` for any batch: it takes the later ones out and puts back those that link, which are all of them. Before, they were copied, taken out and put in again one by one, with a walk down their `previous` that could fail. So the test hook `hide_patches` is gone, and three tests changed: `replacement_fails_without_later_patch` is `replacement_copies_no_later_batch` (failed before), and `replacement_walk_rejects_non_descending_previous_equal` and `_greater` are `replacement_ignores_a_later_batch_at_its_previous_height` and `_below_its_previous_height`. They set the same trap, a later batch whose `previous` does not go down; it ended the walk with an error then, and nobody looks at it now.

These tests counted the snapshots of the pool, which the import no longer takes. They count the executed blocks now (`ChainTestHooks::force_added`), which are none where it was no snapshot: `test_insert_chain_rejects_malformed_prefetched_blocks_before_touching_pool`, `test_insert_chain_rejects_prefetched_blocks_out_of_content_order`, `test_insert_chain_rejects_duplicate_prefetched_blocks`, `test_insert_chain_oversized_content_is_refused_before_pool_work`, `test_insert_chain_remembered_verdict_refuses_retry`. `test_insert_chain_extension_refuses_unsigned_or_non_producer_before_applying_blocks` counted both and keeps the count of executed blocks. `test_insert_chain_second_block_failure_restores_first_block_replacement` expects no snapshot instead of one; the pool it checks afterwards is the same.

### 25.2 Account-Blocks Go Out In Batches

go-zenon-v1 `tx_batcher.go` and the relay in `manager.go` (`handleTxMsg`). A new peer used to get all pending blocks as one `TxMsg`; above 10 MiB the peer refuses it and disconnects, so that this node lost every new peer for as long as so much was pending. go-zenon-v1 sends a new peer nothing. It passes on what it admits instead, which this node did not do.

New: `zenon-protocol` `tests::tx_batcher_test` (14 tests: the six of `tx_batcher_test.go`, the relay, and `messages_are_those_of_go_zenon_v1` against `tests/vectors/tx_frames.txt`, recorded from go-zenon-v1 with `zz_tx_frames_vectors_test.go.txt`), `chain_bridge::tests::add_account_blocks_admits_a_block_once`.

Also `a_caller_that_panics_does_not_stay_in_the_way`, `blocks_go_out_after_the_loop_panicked`, `stopping_does_not_wait_for_the_batches`, `there_is_always_room_for_one_block` and `nothing_is_done_for_an_empty_batch`, which all failed before. The first two are what `defer` does in Go. go-zenon-v1 sends full batches to the end even when it stops; what waits then is dropped in any case.

A block goes out as it came in. Its base plasma and total plasma are under no hash, a node works them out itself, and its pool has its own numbers; go-zenon-v1 passes on those of the peer or of the client all the same, whatever they are (seen on a node of it with 0, 21,000 and the largest number, for both). The relay did this already: `rebroadcast::tests::a_block_is_passed_on_as_it_came`. `ledger.publishRawTransaction` sent the numbers of the node: `zenon-node` `publish_tests::a_published_block_is_relayed_as_the_client_sent_it`, failed before. `only_a_block_that_entered_the_pool_is_relayed` is unchanged.

Changed: `TxPool::add_account_blocks` returns which blocks were admitted besides the first refusal, so the tests that call it name `.refusal`; the two `add_account_blocks_continues_past_*` check the admitted ones too. The test bridges lose `get_transactions`, which only the message to a new peer needed. No assertion was dropped.

### 25.3 Pending Account-Blocks Are Sent Again

go-zenon-v1 `rebroadcast.go`. A block is passed on when it is admitted, and only then. A peer that connects later, or that refused it at a higher price, never got it, and a block nobody but this node has waits until its sender hands it in somewhere else. After each momentum the blocks that could have been in it go out again: after two momentums (six before `DynamicPlasmaSpork`), at once when the price has fallen to what they pay, then after 3, 6, 12 and 24 momentums, 16 times at most.

New: `zenon-protocol` `rebroadcast::tests` (19 tests, after `dp_liveness_test.go`; `rules_are_those_of_go_zenon_v1` reads `tests/vectors/rebroadcast.txt`, recorded from go-zenon-v1 with `zz_rebroadcast_vectors_test.go.txt`), `tests::tx_batcher_test::blocks_that_go_out_again_go_to_other_peers_each_time` and `a_peer_that_lags_behind_is_left_out_of_what_is_sent_again`.

Also `blocks_that_are_confirmed_by_now_are_not_sent_again` and `blocks_that_acknowledge_another_chain_are_not_sent_again`, which failed before: a pass relied on the pool to have dropped such blocks, but the pool hears of a momentum a little after it can be read.

Whether blocks of users are pending is asked for every momentum, by whoever publishes it. The pool counts them (`userBlocksAtomic` in `account_pool.go`), so the answer does not wait for the pool. New: `zenon-chain` `account_pool::liveness_tests::user_block_presence_does_not_wait_for_the_pool`, failed before; `counters_and_expiry_hold_under_random_operations` checks the new counter too.

Changed: `messages_are_those_of_go_zenon_v1` also compares the messages of blocks that are sent again (586 lines added to `tests/vectors/tx_frames.txt`, none changed).

Not ported: `TestRebroadcastZeroCopyScreeningForIneligibleAccounts` measures allocations of the Go runtime. `TestDynamicPlasmaSingleMomentumBoundaryRace` is about the price of the parent momentum, which the pool tests cover, and the relay to a third node in `ThreeNodeDuplicateHolderHealsC` is `add_account_blocks_admits_a_block_once` and `a_running_node_sends_blocks_again_by_itself` together.

### 25.4 A Gossiped Block Is Screened Before It Is Checked

go-zenon-v1 `admitAccountBlockWithPreverified` and `minUserBlockBasePlasma` (`manager.go`). A block of a peer that cannot pay the price of the frontier or of its parent, even with the least plasma a block of its kind takes, is refused before its signature, its proof of work or the chain is looked at, unless its account has pending blocks which it might replace. So is a block that is committed already. The prices of the frontier and of its parent are read together, once per momentum. A new momentum can be read a little before the pool hears of it; if a block is checked on another frontier than the pool's, the prices are read there. Before, the parent's price could be that of another frontier, and a block that paid enough was refused.

New: `zenon-protocol` `tests::gossip_screen_test` (3 tests; `an_underpriced_block_is_refused_before_its_signature_is_checked` and `the_smallest_base_plasma_is_never_above_the_real_one` port `rebroadcast_internal_test.go`), `zenon-chain` `account_pool::liveness_tests::gossip_is_refused_for_its_price_before_it_is_checked`, `gossip_is_not_screened_by_price_before_dynamic_plasma`, `gossip_that_is_pending_already_is_refused`, `prices_of_the_parent_are_read_once_per_momentum`, `gossip_is_priced_at_the_frontier_it_is_checked_on` and `prices_that_could_not_be_read_are_read_again` (the last two failed before).

Changed: `zenon-node` `v1_execution` (`Node::submit`, also used by `tools/go-oracle/execdiff`) screens a block that comes as from a peer before it checks it, so the chains made by go-zenon-v1 also show that the screen refuses nothing go-zenon-v1 takes. New harness mutant: `rust-pool-screens-peers-by-the-last-price`.

Not ported: `preverifyGossipTxBatch` and its semaphore `gossipPreverifySem`. They let Go check up to 256 blocks of a message on several threads ahead of time and limit those threads; here one thread checks the blocks of a peer's message one after another, so there is nothing to limit.

### 25.5 The Switch To libp2p Waits For The Next Look At The Chain

go-zenon-v1 `watchSporkLoop` (`switcher.go`): a node looks once a second whether `Libp2pSpork` is active, and switches then. This node was told by the momentum that activates the spork, while it was being inserted, and hung up on its peers before it had passed that momentum on. If it had produced the momentum, nobody else had it, and peers with go-zenon-v1 went on alone on the old backend.

New: `zenon-p2p` `switcher::server::tests::the_switch_waits_for_the_next_poll`, failed before.

| Test | Status |
|---|---|
| `zenon-node` `zenon::mock::zenon::tests::spork_activation_listener_notifies_switcher_once_active` | `OBSOLETE` (there is no listener any more, as in go-zenon-v1. That the node switches once the spork is active: `switcher::server::tests::swap_happy_path`) |
| `zenon-node` `zenon::mock::zenon::tests::spork_listener_attached_at_start_fires_for_an_already_active_spork` | `OBSOLETE` (a node that starts with the spork active starts with libp2p: `switcher::server::tests::spork_already_active_real_backend`) |
| `zenon-node` `zenon::zenon::tests::start_attaches_and_stop_detaches_the_spork_activation_listener` | `OBSOLETE` (nothing is attached) |

Their mutations go with them: `node_spork_listener_waits_for_active_spork`, `node_spork_listener_notifies_switcher` and `node_spork_listener_checked_at_start` of `p7.json`, `p8a_zenon_start_attaches_spork_listener` of `p8.json`. The tests of the switcher that called `notify_activation` wait for the poll, which is 20 ms there.

### 25.6 Account-Blocks Wait For The Chain Beside The Reader Of Their Peer

go-zenon-v1 `deferTxs` and `handleTxMsg` (`manager.go`). While momentums are replaced, or while others are written, no account-block can be admitted. This node waited for that in the loop that reads the messages of the peer, up to 5 seconds per message, so that nothing else the peer sent was looked at: no momentum, no answer to a sync session, no request. Blocks that cannot be admitted at once now wait in a queue of their peer, in the order they came. As in go-zenon-v1 a peer has five such messages during a reorg (one that is tried and four that wait), and all peers together 32 MiB; what is more is dropped, and nobody is blamed for it.

A difference that stays: go-zenon-v1 admits blocks while momentums are written, and this node takes the insert lock for a block. So a message may also wait for an ordinary import or a sync batch, and there a peer has 40 of them.

New: `zenon-protocol` `tests::deferred_txs_test` (5 tests: `a_reorg_does_not_stop_the_reader_of_a_peer` ports `TestReorgAdmissionFenceTxMsgReaderNeverStallsAndFiltersUnderTicket` and failed before) and `deferred_txs::tests::what_waits_is_limited_for_a_peer_and_for_all`. Mixed nodes: Go, Rust and Go in a line, and the other two orders with one Go node, on both backends.

| Test | Status |
|---|---|
| `zenon-protocol` `chain_bridge::tests::a_gossip_message_that_waits_ends_with_the_peer_and_with_the_manager` (19.9) | `PORTED -> tests::deferred_txs_test::blocks_that_wait_for_a_reorg_go_with_their_peer_and_with_the_manager` (it checked that the waiting reader ends; the reader no longer waits, and what waits instead ends with the peer and with the manager) |

### 25.7 What Is Remembered Of A Refused Momentum

go-zenon-v1 `shouldBlacklistMomentumHash`, `rejectOrigin` and `applyBatchInternal` (`reorg.go`), `RejectedCandidates` (`quarantine.go`). The hash of a momentum is remembered for one hour if that hash alone decides the verdict, which only verdicts on the header do. Before, this node remembered all bytes it was served, for nearly every verdict, so one changed byte was enough to have the same momentum checked again; and each new delivery began the hour anew. The peer that listed a remembered hash is quarantined, and the one that delivered other bytes under it, if somebody did.

A momentum by a producer that was not elected, with a bad signature, or with an account-block that pays too little is no longer remembered: it is checked at every delivery, as in go-zenon-v1, and its peer is quarantined each time.

New, both failed before: `zenon-protocol` `chain_bridge::tests::a_refused_momentum_is_remembered_by_its_hash_for_an_hour` and `what_the_hash_does_not_decide_is_not_remembered` (after `TestPhase4_P4_04_Residual2_MomentumTamperBatchShapeAndTTLNonRefresh` and `TestPhase4_P4_04_StrictAllowList_V1PriceAndFutureTimestampNotBlacklisted`). Also `sidechain_rejection::tests::verdicts_on_the_header_are_remembered`, `zenon-node` `protocol_mock_tests::test_insert_chain_verdict_on_the_producer_is_not_remembered`.

| Test | Status |
|---|---|
| `zenon-protocol` `sidechain_rejection::tests::candidate_key_covers_unhashed_fields` | `OBSOLETE` (there is no key over all bytes any more. That other bytes under a refused hash are refused too: `a_refused_momentum_is_remembered_by_its_hash_for_an_hour`) |
| `zenon-protocol` `chain_bridge::tests::bad_pubkey_length_momentum_rejected_and_remembered_on_side_chain_and_extension` | `PORTED -> bad_pubkey_length_momentum_rejected_on_side_chain_and_extension` (the second delivery gets the verdict on the key again) |
| `zenon-protocol` `sidechain_rejection::tests::{rememberable_excludes_what_can_change, verdicts_on_an_uncommitted_body_are_not_remembered}` | Producer and block price are no longer in the list of what is remembered; `verdicts_on_the_header_are_remembered` has the whole list |
| `zenon-protocol` `sidechain_rejection::tests::{oversized_account_blocks_are_a_body_failure, c3_anti_poisoning_split_disposition}`, `pipeline::tests::c3_alternate_valid_signature_and_vm_panic_do_not_poison_the_candidate_hash` | The momentum has the hash of its bytes, since only such a one is remembered |
| `zenon-node` `protocol_mock_tests::{test_insert_chain_pre_rollback_rejection_is_remembered_too, test_insert_chain_rejected_candidate_after_committed_prefix_is_refused_as_extension, test_insert_chain_rejected_extension_is_remembered_and_attributed, test_insert_chain_remembered_verdict_refuses_retry, test_insert_chain_restore_boundary_at_removed_branch_length}` | The momentum has a fault in its header (data, price, changes hash) instead of a wrong producer or a block that pays too little; the assertions are the same |
| `zenon-node` `protocol_mock_tests::{test_insert_chain_tampered_copy_does_not_poison_the_genuine_branch, test_insert_chain_refuses_an_underpriced_block_the_pool_holds}` | A bad signature and an underpriced block get the same verdict at the second delivery, and nothing is remembered |
| `zenon-protocol` `tests/bend_sync_reorg.rs` | Looks a momentum up by its hash. No trace changes |

`Stage4bBatchTracker::reconcile_and_commit`, which no import uses, and the Bend model of Stage 4b still remembered a wrong producer. They no longer do, see 28.

### 25.8 What Ends With The Chain

After an import that left the chain in an unknown state, or that met a spork this version does not know, nothing can be imported any more, and the node stops. The sync loop went on until the node had stopped, and started one session after the other, each of which failed at once. It now ends with the first session that hears of it. If the error comes from an announced momentum or one of this node, another session may still start until the node has stopped. In go-zenon-v1 `syncLoop` (`downloader.go`) goes on until its context is cancelled: at once in libznn, with the stop of the node in `znnd`. A gossip message is not gone through to its end any more once a block hears that no block is admitted at all; what is behind it would hear the same. This shows in the log only.

New: `zenon-protocol` `tests::sync_test::no_session_follows_one_that_ended_the_chain` (failed before).

### 25.9 Hashes Are Read From One View Of The Chain

go-zenon-v1 `CollectBlockHashesFromNumber` and `CollectBlockHashesBackward` (`wire.go`). The answer to `GetBlockHashesFromNumberMsg` was put together from three reads, between which the chain could move: the momentum at the last height, the newest one if there was none, and the hashes behind it. It is one read now. Both requests for hashes read headers only; before, they decoded up to 512 whole momentums, each of which can list thousands of account-blocks. The answers are the same as before on a chain that stands still.

A hash that a peer asks for and this node does not know was a log line at `info`, so that any peer could fill the log with them. go-zenon-v1 writes nothing there; it is a line at `debug` now.

New: `zenon-protocol` `chain_bridge::tests::block_hashes_are_those_go_zenon_v1_sends` (737 requests over the wire format, recorded with `tests/vectors/zz_block_hashes_vectors_test.go.txt`), `chain_bridge::tests::pending_blocks_change_no_answer_about_momentums`.

| Test | Status |
|---|---|
| `zenon-protocol` `tests::handler_getblocks_test::{get_block_hashes_from_number_bounds_recomputed_amount, get_block_hashes_from_number_clamps_to_frontier, get_block_hashes_from_number_clamps_to_frontier_from_positive_start, get_block_hashes_from_number_in_range_serves_requested}` | `PORTED -> chain_bridge::tests::block_hashes_are_those_go_zenon_v1_sends` (they asked a stand-in with invented hashes how many of them it was asked for; the recorded answers of go-zenon-v1 have the same cases, on a real chain) |
| `zenon-protocol` `tests::handler_budget_test::{handle_requests_hashes_from_number_draw_from_shared_budget, handle_requests_from_number_pays_for_the_amount_asked}` | The chain is asked once instead of two or three times; what a request costs is the same |

### 25.10 Admissions Meet Every Reorg Of The Test

`zenon-node` `tests/reorg_pool_tests.rs` `blocks_admitted_between_reorgs_are_never_lost`: each reorg now lasts until every admitter that is not done waits for its end, and the test fails if no admission met one, as `TestAccountPoolReorgFenceConcurrentAdmissionsNeverLost` does. Before, only luck made them meet.

## 26. go-zenon-v1 Sync: `znnd rollback` (`feat/cli-rollback`)

### 26.1 A Chain Cache That Is Not At The Frontier Is Made Again

go-zenon-v1 `internal/chain/cache/cache.go` (`ChainCache.Init`), which `NewMomentumPool` calls. A node whose chain cache was lost, behind its chain or of another chain refused to start and told the operator to remove the cache database, which it doesn't have. It makes the cache again now, 256 momentums per commit, and a node that is stopped meanwhile goes on at its next start. Rows 4 and 5 of Section 6.2 had retired the backfill of the first version as obsolete, because chain and cache are one commit; after `znnd rollback` and for a damaged database it is needed.

`zenon-node` `tests/v1_execution/chain_cache.rs` (new, part of `v1_execution_chains`) uses the recorded go-zenon-v1 chain `random_all_sporks`. Its measure is `ChainCache` and `ChainCacheRb` of a node that got the same chain without a break, byte for byte (`TestChainCacheInitBackfillRollbackWipeAndCompact` and the recovered cache of `coalesced_cache_prepare_test.go`):

- `a_start_makes_a_lost_lagging_or_wrong_chain_cache_again`: ten kinds of damage. Failed before.
- `a_chain_cache_made_again_follows_a_deep_reorg_right_away`: 30 momentums back and forth again. Failed before.
- `a_start_makes_a_chain_cache_again_that_is_ahead`: by 1 and by 150 momentums. Failed before.
- `a_rebuild_that_was_cut_off_goes_on_at_the_next_start`: a store that fails after every possible number of commits. A cache at the frontier is left alone.

`zenon-store` `tests/chain_cache_rows.rs` (new): `rows_staged_later_are_those_of_the_momentums`, `rows_of_another_height_than_the_next_are_refused`, `a_cleared_cache_loses_its_frontier_first`.

Changed: `chain_cache_verify_aligned_and_update_logs_210_heights` (row 22). `verify_aligned` still refuses a cache of another chain, now as a check of the rebuild, and names both identifiers instead of the advice.

### 26.2 What The Review Of 26.1 Asked For

`zenon-node` `tests/v1_execution/chain_cache.rs`, new:

- `the_sporks_are_active_since_the_heights_of_the_chain_cache_made_again`: no test noticed when the index of the sporks was read before the rebuild. It shows with a cache in which the sporks became active later. A height that is only missing reads as 0 and gives the same answers.
- `a_momentum_that_can_not_be_read_ends_the_start`: an empty and a cut off momentum, half a patch, a wrong checksum. Failed before: only the error of the checksum named the height. A history that is shorter than the chain does not get this far, the store does not open.
- `a_start_makes_the_chain_cache_of_a_short_chain_again`: heights 1 and 60.
- `a_node_without_an_active_spork_does_not_touch_the_chain_cache`.

Changed there: `a_start_makes_a_chain_cache_again_that_is_ahead` has a cache whose momentum the chain knows, too (did not start before).

`zenon-chain` `momentum_pool::tests`, new: `a_stopped_chain_cache_is_not_rebuilt` and `an_empty_store_has_no_chain_cache_to_rebuild` (both failed before), `a_chain_that_is_not_on_disk_yet_has_its_chain_cache`.

`zenon-store` `tests/chain_cache_rows.rs`: new `rows_go_to_the_disk_when_they_are_many` (failed before). `a_cleared_cache_loses_its_frontier_first` opens the store again after the commit that failed (failed before: the store went on).

### 26.3 A Store Without A Node

go-zenon-v1 `internal/storage` (`OpenReadOnly`, `VerifyRollbackRange`, `RollbackTo`, `Compact`) as `znnd rollback` needs it. One `state.db` holds what are three databases there.

`zenon-store` `tests/offline.rs` (new):

- `a_store_is_read_without_changing_a_byte`: also one that a crash left to be repaired. Every write of redb stays in memory.
- `a_directory_without_a_store_stays_empty`, `a_store_with_a_damaged_history_is_not_read`.
- `the_chain_goes_back_alone_and_the_chain_cache_follows`: 150 heights, further than the inverses of the chain cache reach.
- `a_crash_leaves_a_chain_that_has_gone_back_or_has_not`: a backend that fails after every possible number of commits.
- `a_compacted_store_is_smaller_and_says_the_same`, `an_empty_store_can_be_compacted`.
- `a_chain_cache_goes_back_from_its_own_height` (`PopTo`): the caller said from which height, and rows stayed above it if that was wrong. Failed before.
- `nothing_is_read_from_a_store_that_is_closed`: neither from an iterator nor from the history, once the lock is given back. Failed before.

`zenon-store` `engine::unchanged_file::tests`, new: `prop_an_unchanged_file_reads_like_one_that_changes`, `what_ends_after_the_last_byte_there_can_be_is_refused` (failed before).

### 26.4 When A Chain Cache Can Go Back

go-zenon-v1 `internal/chain/cache/cache.go` (`VerifyRollbackRange`, `InitContext`, `Reset`). The start of a node and the command use the same rule: a chain cache that is ahead goes back if it has every inverse and they lead to the momentum of the chain, or else it is made again. It is also made again if it has fewer inverses than a reorg can need (30), which go-zenon-v1 does only once a reorg finds one missing.

`zenon-node` `tests/v1_execution/chain_cache.rs`, new: `a_chain_cache_that_can_not_go_back_is_made_again` and `a_chain_cache_without_the_inverses_of_a_reorg_is_made_again` (both failed before), `a_rebuild_that_is_cancelled_goes_on_later` (`TestChainCacheInitContextCancelsBetweenChunksAndResumes`). Changed: `a_start_makes_a_chain_cache_again_that_is_ahead` counts the inverses that are left; a cache 1 height ahead goes back instead of being made again.

The start leaves a chain cache alone only if it is where the chain is. A chain that went back to nothing took any chain cache for its own, and its rows stayed below those of the next genesis. New, both failed before: `zenon-chain` `momentum_pool::tests::a_chain_cache_of_momentums_that_are_gone_is_emptied`, `zenon-node` `tests/v1_execution/chain_cache.rs` `the_genesis_has_a_chain_cache_of_its_own`.

### 26.5 The Rollback Itself

go-zenon-v1 `internal/node/rollback.go`. `zenon-node` `tests/v1_execution/rollback.rs` (new, part of `v1_execution_chains`) rolls back the recorded chain `random_all_sporks` with its contracts, sporks and periods of the consensus. Its measure is a node that never went further than the target: chain, chain cache and the points of the consensus, and then the way up to the end of the recorded chain, with the `ChangesHash` of go-zenon-v1 at each height.

| Go test (`internal/node/rollback_test.go`) | Rust |
|---|---|
| `TestRollbackEndToEndStateBalancesConsensusAndRestart`, `TestRollbackDryRunLeavesAllDBBytesIdentical` | `a_short_rollback_leaves_what_a_node_has_that_never_went_further` (1, 30, 60), `a_rollback_by_a_window_of_the_cache_leaves_what_a_node_has_that_never_went_further` (70, 71, 100) |
| `TestRollbackDeepExceedingCacheWindowResetAndRebuild` | `a_long_rollback_leaves_what_a_node_has_that_never_went_further` (101, 150, to the genesis), `a_chain_cache_is_made_again_without_a_rollback` |
| `TestRollbackCachePrefixPreservedAndDivergedReset` | `a_chain_cache_that_can_not_go_back_stays_or_is_emptied_or_is_made_again` |
| `TestRollbackConsensusEpochBoundaryCustomParamsAndRetention` | `the_points_of_the_periods_that_are_over_stay` |
| `TestRollbackCancellationResumesCleanly`, `TestRollbackLateCancelReRunReconcilesAuxAndCompacts` | `a_rollback_that_ends_early_goes_on_later` (after each chunk), `node::rollback::tests::nothing_is_opened_to_write_after_a_signal` |
| `TestRollbackAtTargetCompactResumesAuxCompactionAndSkipsAbsent` | `the_space_is_given_back_after_a_rollback_and_later` |
| `TestRollbackSafetyGuardsAndErrors` | `a_directory_without_a_chain_stays_as_it_is`, `a_target_that_is_none_is_refused`, `a_target_with_another_height_in_the_index_is_refused` |
| `TestRollbackPreflightRejectsEmptyAndIncompleteCanonicalInverseWithoutTouchingNomFiles`, `TestRollbackSameHeightRetryRejectsUncertainLogicalFrontier`, `TestVersionedStoreVerifyRollbackRange` | `a_chain_that_could_not_go_back_is_not_touched` |
| `TestRollbackEmptyCacheAndConsensusDirs` | `OBSOLETE (there are no directories of their own; an empty chain cache is part of a_chain_cache_that_can_not_go_back_stays_or_is_emptied_or_is_made_again)` |

`tools/go-oracle/execdiff` compares both nodes, too: with `-rollbacks 1,100` it takes the chains of both back at the end of a run, with `node.Rollback` and `zenon_node::node::rollback`, and lets them import the momentums again. Both have to report the same, and to have the same state each time. `batch.py` has 12 such chains, `selftest.py` 11 cases. The node of `tests/v1_execution/mod.rs` can use a store on disk for it (`Node::start_with`).

### 26.6 The Command `znnd rollback`

go-zenon-v1 `cmd/znnd/main.go` (`parseRollbackArgs`, `runRollback`). `tools/go-v1-cli` now also records its answers: 43 command lines that are wrong and 13 about directories without a chain (`records` of `go_v1_cli.json`, 178 in all; the 122 others did not change), 7 sequences of command lines on a chain of 110 momentums (`rollbacks`), and what it says about each chain cache and about a rollback that ends early (`go_v1_rollback.json`, through `rollback_test.go`). Our test makes the same 110 momentums, so that even the hashes in the answers are compared. The only differences are the names of the licence and of the database.

`zenon-app` `tests/cli_smoke.rs`:

- `programs_answer_like_those_of_go_v1`, changed: the help has the line of `rollback` now, which it left out before (`TestRollbackSubcommandCLI`, its 15 command lines).
- `znnd_rollback_answers_like_that_of_go_v1`, new (`TestRollbackSubcommandCLI`, the part from end to end).
- `an_empty_path_is_not_the_default_directory`, new (`empty_data_never_touches_default_home_chain`).
- `a_rollback_that_is_ended_goes_on_later`, new: `SIGINT`, `SIGTERM` and `SIGKILL` on 3000 momentums with one commit each.
- `a_node_goes_on_from_where_a_rollback_ends`, new: also that the command is refused while the node runs.
- `a_rollback_of_an_uncertain_chain_ends_with_2`, new.

`zenon-app` `rollback::tests`, new: `a_rollback_that_ends_early_says_what_that_of_go_v1_says`, `a_chain_that_is_uncertain_ends_with_2`, `the_chain_cache_is_described_as_by_go_v1`.

### 26.7 A Rollback That Is Killed Before The Consensus Points Go Back

A node that is started then had points of periods that are no longer over. It checks the hash that a point ends with, so all its answers were right, but the points stayed, and at the end of the next epoch it made those of 288 periods at once. The start deletes them now (`PointsImpl::delete_unfinished`), also after a reorg that was cut off like that.

`zenon-node` `tests/v1_execution/old_points.rs` (new, part of `v1_execution_chains`): `a_node_that_starts_after_half_a_rollback_goes_on_like_after_a_whole_one` and `the_points_of_missed_periods_are_those_of_the_new_branch`. After the rollback another branch grows over four epochs, with a restart on the way. Elections, weights, statistics, delegations, rewards and the RPC of the pillars are those of a node that never had the old branch, and the rows on disk are those after a whole rollback. Only the rows failed before. Without the check of the hash the node refuses the branch, because the rewards are wrong.

`zenon-consensus` `points::tests::the_start_deletes_the_points_of_what_is_not_over` (new): from and to every height of ten periods, with an end after every write.

Changed: `a_rollback_that_ends_early_goes_on_later` took the points from the node itself before it compared, which hid this.

### 26.8 What The Library Says

`RollbackFailure::reached` had what the rollback was going to do with the chain cache, the points and the space, as if it had been done. It has what is done by then, as in go-zenon-v1.

- `a_rollback_that_ends_early_goes_on_later`, changed: nothing but the chain has gone back then.
- `a_chain_cache_that_can_not_be_made_again_is_as_far_as_it_got`, new, failed before.
- `a_target_that_is_none_is_refused`, changed: a chunk size of 0 is that of go-zenon-v1's default, and a period without a length is an error instead of a panic. Both failed before.
- `node::rollback::tests`: `nothing_is_opened_to_write_after_a_signal` (was `a_compaction_does_not_begin_after_a_signal`), and `an_error_at_the_end_does_not_hide_the_first_one`, new.

Mutations of 26: `scripts/mutations/rollback.json`.

## 27. go-zenon-v1 Parity: Pool And Pillar Follow-Ups (`fix/pool-and-pillar-follow-ups`)

### 27.1 Identifiers Are Read Without What They Name

`MomentumStore.Identifier` and `AccountStore.Identifier` read the entry `[0x00]`, which is 40 bytes long. Ours decoded the newest momentum, with the header of each block in it, or the newest block of the account. The pool did so for every block it was offered, while it held its lock, and the import once for every account-block of a momentum. The callers that decode a momentum themselves although they need no more than its identifier ask for that now: the assembly of a contract receive, `momentumAcknowledged` and `previous` of the verifiers, the momentum a new block acknowledges, and the check of a side chain.

| Test | Reason |
|------|--------|
| `zenon-chain` `momentum::ledger_store::tests::{identifier_malformed_frontier_momentum_returns_field_error, identifier_corrupt_frontier_entry_returns_height_error}`, `account::store::tests::identifier_corrupt_frontier_entry_returns_context_error` | Renamed (rows 7 to 9 of the audit of `zenon-chain`). They ask for the momentum or the block to get the same error as before; its identifier is there although it can't be read, and is an error only if its own entry can't be read |
| `zenon-chain` `account_pool::tests::an_unreadable_frontier_refuses_a_block_without_dynamic_plasma_too` | What can't be read is the entry of the identifier instead of the momentum |

New, all failed before: `zenon-vm` `vm::tests::a_contract_receive_is_put_together_without_reading_its_momentum`, `verifier::momentum::tests::the_previous_momentum_is_compared_by_its_identifier`, `verifier::account_block::tests::the_acknowledged_state_is_compared_by_its_identifier`. The last two also pin the error of a state without any momentum. Eight mutations in `store_views.json` and `p4.json`.

### 27.2 Every Read Of An Account Counts

The chain of `zenon-chain` `account_pool_liveness_tests.rs` counted what ended with the key of an identifier. That left out every other read of an account, and counted a momentum at height 256, whose key ends the same way. It counts all reads of an account now, except of the storage of the spork contract, which holds the rules the pool asks for. `readers_leave_the_pool_alone_while_they_read_the_store`, `pending_blocks_are_listed_without_reading_under_the_pools_lock` and `an_insert_reads_the_confirmed_block_once` expect the same numbers as before, so none of them read more than they said.

New: `account_pool::liveness_tests::the_fixture_counts_what_is_read_of_an_account`, and the mutation `pool_an_insert_reads_a_block_of_the_account`, which nothing noticed before.

### 27.3 No Two Branches Of The Reader Test Are The Same

`zenon-store` `tests/views_over_a_rollback.rs` `readers_never_notice_a_rollback` numbered its branches from 1 to 250 and began anew. A machine that gets that far in two seconds would have overwritten what the test remembers of an earlier branch, and a reader with a view of that one would have failed. The numbers go on now, and the test checks that no frontier comes twice.

### 27.4 The First Block Of An Account In A Momentum Stands On The Confirmed One

`zenon-pillar` `worker_momentum::tests::a_block_stands_on_what_was_selected_or_confirmed` always had an account without a confirmed block, so nothing failed if the pillar did not look for one. It also has accounts with the block below, with another one at the same height, and with one a height further now. New mutation in `pillar.json`: `pillar_nothing_selected_means_nothing_confirmed`.

### 27.5 The Pillar Executes What It Selects On A State Of Its Own

`ContentSelector.SelectAndBuildMomentum` keeps one overlay per account while it selects, and builds the momentum from what it has executed. Ours executed each candidate on a state that the pool put together from all blocks below it, so 200 blocks of one account took as long as 800 of different ones, with the insert lock held. The selection uses the overlay of the import now (25.1). It is made under the insert lock, so whoever makes a momentum gets the guard of that lock from the broadcaster.

| Test | Reason |
|------|--------|
| `tools/go-oracle/execdiff/rsnode` (not part of the workspace), `zenon-app` `controller::tests` (halted chain), `zenon-node` `protocol_mock_tests` and `pillar_tests`, `zenon-protocol` `tests::handler_lifecycle_test` and `chain_bridge::tests`, `zenon-pillar` `tests::{stubs, manager_gate_test}` | What makes a momentum takes the guard; nothing else changed |
| `zenon-pillar` `worker_momentum::tests::a_block_stands_on_what_was_selected_or_confirmed` | Has an overlay and a guard; same cases, same errors |
| `zenon-chain` `test_hooks::tests::counters_reset_but_armed_faults_survive` | Also covers `pool_states`, which this adds |

New, failed before: `zenon-node` `pillar_tests` `the_blocks_of_a_momentum_are_executed_once_and_not_on_states_of_the_pool`. `ChainTestHooks` tells which states the pool was asked for. Two mutations in `pillar.json`; the two that build a momentum before the insert lock is taken use the guard of another lock now. `pillar_selected_block_is_not_executed` is now `pillar_refused_block_is_selected`: if nothing is executed there is no momentum any more, also of blocks that are valid.

## 28. go-zenon-v1 Parity: Plasma Fields Of Contract Blocks (`fix/contract-plasma-fields`)

### 28.1 What Is Stored Of A Contract Receive With Plasma

go-zenon-v1 `EnoughPlasma` (`vm.go`), `VerifyAndApplyContractReceive` and `ApplyBlock` (`supervisor.go`). `EnoughPlasma` sets both plasma fields of a contract block to zero, and `enough_plasma` here does not. That is no difference: go-zenon-v1 calls it for user blocks only. A contract receive of a momentum is generated again to compare it, and below the height of the contract receive rules (14,567,887 on mainnet) the one of the momentum is stored, with its plasma and its sends as they came. So does this node. From that height on both refuse such a receive, and at every height their pools do. For the plasma fields no code changed; for the other fields of the sends see 28.5.

New, with a chain that go-zenon-v1 made (`testdata/execution_chains/foreign_contract_blocks`: 89 momentums, of which 20 below height 75 have 30 changed receives, 9 of them changed only in their sends, and 19 changed sends):

| Test | What it checks |
|---|---|
| `zenon-node` `v1_execution_chains::chain_with_foreign_contract_blocks_matches_go` | Every `ChangesHash` and the final state are those of go-zenon-v1 (mutation `v1_execution_contract_plasma_zeroed`) |
| `zenon-node` `v1_execution_chains::foreign_contract_blocks_replace_the_own_ones` | The same with the receives this node makes itself in its pool; the stored blocks are the bytes of the momentum |
| `zenon-node` `v1_execution_chains::plasma_in_a_contract_receive_counts_below_the_rules_and_is_refused_above` | Changed plasma gives another `ChangesHash` up to height 74 and is refused from 75 on; the pool refuses it always (mutation `v1_execution_contract_receive_rules_one_late`) |

The other four chains are byte for byte the ones from before.

### 28.2 Plasma Of A User Block

go-zenon-v1 `EnoughPlasma` (`vm.go`). It refuses a block whose PoW and fused plasma do not fit into 64 bits, and writes `BasePlasma` and `TotalPlasma` when all checks have passed. `enough_plasma` added the two without a check and wrote `total_plasma` before the last ones. Neither could be seen from outside: both amounts are limited before (210,000,000,000 at most), and nobody reads the block after an error. It now does both as go-zenon-v1. The order of the errors was the same already.

New, both failed before: `zenon-vm` `vm::tests::plasma_of_a_block_does_not_wrap` (on the addition alone, because no block reaches it), `vm::tests::enough_plasma_writes_the_fields_only_of_a_block_that_pays` (nine blocks with the errors, fields and chain plasma that go-zenon-v1 gives for them). Mutations of `p4.json`: `vm_block_plasma_sum_wraps`, `vm_plasma_fields_written_before_the_last_check`, `vm_base_plasma_before_the_plasma_limit`. The anchor of the node fault `plasma-zero-accepted` moved with the code.

### 28.3 Whether A Momentum Was Committed

go-zenon-v1 `importContiguousLocked` (`internal/protocol/reorg.go`) counts a momentum as imported when `AddMomentumTransactionDeferred` returns without an error. `insert_momentums` asked the frontier of the chain instead. If the store closed between the commit and that question, the momentum counted as not committed. After a side chain that had just become longer than ours, the node then tried to put our old branch back, failed, and stopped with `chain state uncertain after failed side-chain restore`. It now goes by the result, too.

**A kept difference.** go-zenon-v1 decides whether to put the old branch back from the height of its store (`applyLocked`), which is 0 once the store is closed. It was run for this case, and says that its state is uncertain, as this node did before. Nobody should be able to see the difference: a node that stops waits for a running import before it closes the store. That comes from reading the code, not from a test:

- go-zenon-v1: `Node.stopLocked` (`internal/node/node.go`) calls `ProtocolManager.Stop` before `MomentumPool.Close`. `Stop` ends the fetcher and the downloader, and each waits in `TaskGroup.Stop` (`wg.Wait`). The download session waits for its importer the same way (`imp.stop`).
- here: `ZenonImpl::stop` (`zenon-node` `src/zenon/zenon.rs`) awaits `ProtocolManager::stop` before `Chain::stop`. That awaits `syncer`, which awaits `Fetcher::stop` (its tracker) and the session loop, whose session ends with `Importer::stop` (`zenon-protocol` `src/downloader/session.rs`).

If only the frontier can't be read after a commit, this node is closer to go-zenon-v1 now: that one has the height in memory and does not fail there.

New: `zenon-protocol` `chain_bridge::tests::insert_chain_keeps_a_longer_side_chain_when_the_store_closes`, failed before. Mutations of `p6.json`: `protocol_commit_is_read_from_the_frontier`, `protocol_committed_momentum_is_not_counted`, `protocol_momentum_after_the_committed_one_is_counted`, `protocol_refused_momentum_is_counted_as_committed`.

| Test | Change |
|---|---|
| `zenon-node` `protocol_mock_tests::{test_insert_chain_post_commit_failure_counts_committed_prefix, test_insert_chain_failure_after_commit_does_not_restore_stale_pool}`, `publish_tests::publish_is_refused_once_an_import_could_not_restore_the_old_branch` | Unchanged. The hook they use, `ChainTestHooks::set_fail_after_commit_of`, now fails `Chain::update_cache` of a committed momentum. It used to fail `Chain::add_momentum_transaction` after its commit. There a failure after the commit is rare: `BatchCommitter::stage_momentum` shows the new state before it hands a full batch to the flusher, and that hand-over fails if the thread of the flusher is gone. The mutations `protocol_committed_momentum_is_not_counted` and `protocol_momentum_after_the_committed_one_is_counted` fail the first test, each in another of its two cases |
| `zenon-protocol` `chain_bridge::tests::an_own_momentum_that_can_not_be_stored_stops_the_node` | Its listener `StopOnInsert` is told at which momentum to stop the chain. Assertions unchanged |

### 28.4 The Recency Rule At Genesis

go-zenon-v1 `NewAcknowledgementRequirement` (`internal/chain/recency.go`) reads the identifier of the frontier, and at height 1 nothing else. Here `AcknowledgementRequirement::new` reads the identifier too, and `MomentumStore::is_spork_active` reads it once more, from the same snapshot, before it answers no at height 1. Neither node reads a spork there. The pool, which takes the sporks from memory, stops at the same height in `AcknowledgementRequirement::build`. An identifier that can't be read is an error in both nodes. So neither an operator nor a peer sees a difference, and no code or test changed. `zenon-chain` `momentum::ledger_store::tests::{is_spork_active_height_one_always_false, sporks_are_only_listed_once_they_matter}` and `acknowledgement_recency::tests::pre_activation_parent_and_genesis_unaffected` hold it.

### 28.5 Sends That Are Not What Their Hash Says

The hash of a contract receive covers the hash that each of its sends claims, and nothing else of them. Below the height of the contract receive rules nobody compares the rest, so whoever makes a momentum can put nearly anything into it: public key, signature, `ChangesHash`, plasma, fused plasma, difficulty, nonce, amount, token, recipient, data, received block, sends of its own, address, type, and from the second send on also the previous block and the height. What go-zenon-v1 does check of each send are the version, the chain identifier and the acknowledged momentum, and that the block is a valid one of its type. (With another height or previous block of the first send it does not find the state before the receive and refuses it.) go-zenon-v1 stores such a send under the account of the receive, at the height the send claims, and its header as the send claims it.

No node makes such a momentum. If a pillar had made one, go-zenon-v1 would have taken it, and this node would have refused it and stayed behind.

Everything that reads a send was compared. Nine differences, all below that height. The first five gave another verdict on a momentum:

| go-zenon-v1 | Here, before |
|---|---|
| `descendantBlocks` (`account_block.go`) and `verifyPerAddressContiguity` (`momentum.go`) check the links of the sends only from the height of the rules on | `MomentumOverlay::add` checked them at every height, and refused a send with another previous block, height or address |
| `ApplyAccountBlockCommit` (`internal/chain/momentum_store.go`) confirms the sends and then the receive. If a send claims to receive the same block, the entry of the receive stays | The receive came first, so that of the send stayed: another `ChangesHash` |
| The same: the sender of a received block is the one in its header | It was that of the block at the height in the header, which can be another block of another sender: another `ChangesHash` |
| `AddMomentumTransactionDeferred` (`internal/chain/momentum_pool.go`) gets the executed blocks with the momentum (`MomentumTransaction.Detailed`) | They were read back from the store. That failed if a send had taken the height of another block of the same momentum |
| `accountBlockVerifier.sequencer` (`account_block.go`) looks up what a send receives, if it claims to be a receive, in the queue of the contract that the send names, at the place where the contract of the outer receive is in its own | Both had to be the same contract. `AccountStore::sequencer_front` asserted that, so the momentum was refused with `vm run panic` |
| `extractAccountAcks` (`internal/chain/momentum_pool.go`) prunes the chain cache for the listed blocks of users | Also for the address a send names. If that is a user, their next block could have been refused because its plasma was no longer known at the momentum it acknowledges |
| A rollback needs no blocks | It read those of each momentum back and failed at one of which a block had lost its height. That halted a node which took back a batch of momentums because a later one was refused. It passes over the lost block of a contract now |
| `PruneTargetsAtHeight` leaves out a block that is not at its height | `align_chain_cache` failed on it, so a node whose chain cache had to be made again did not start. It passes over the lost block of a contract now |
| RPC: `MoreByHeight` returns the blocks that there are, from a height on; the paired block of a send is whatever is at the height of its receive; a block that lost its height is `missing confirmed account block` | An error at a gap between heights; an error for the paired block; other words |

**A kept difference.** A block of a user can't lose its height: only sends inside contract receives take heights that are not theirs, and they are stored under the contract. If a listed one of a user is missing, or another one is in its place, the store is damaged. A rollback and the rebuild of the chain cache fail then with the errors they always had. go-zenon-v1 does not notice it: a rollback there reads no blocks, and `PruneTargetsAtHeight` (`momentum_pool.go`) passes over this one, too.

Two more places where a block that lost its height made a difference inside the node:

- If all blocks of a momentum have lost theirs, the rebuild of the chain cache sees a momentum without blocks, and left out its changes. go-zenon-v1 (`backfillLocked`, `ExtractPatch` in `cache.go`) prunes nothing then, but always takes the changes over.
- While a rollback runs, the pool drops what rests on a removed momentum. It looked for the blocks at their heights, so a waiting receive of a send that had lost its height stayed until the reorg ended. There `prune_after_rollback_locked` drops it, as `planPruneAfterRollbackLocked` does in go-zenon-v1, and did so before. So only an import that ran inside the same reorg could have met it.

`MoreByHeight` (`account_store.go`) makes one iterator from the first height on and ends it after `count` blocks. The first version of this section looked at every height up to the newest block one by one, and then at about 2,000 key prefixes behind it, for each page. `AccountStore::more_by_height` is now one `KvRead::read_range`, which reads no more entries than it is asked for from the disk (one more to look ahead, and those that later changes hide). Like go-zenon-v1 it passes over keys that are not 9 bytes long. The API reads confirmed blocks in parts of 64, and asks before each part and before each pending block whether the call has ended.

What is the same in both nodes and stays as it is:

- The newest block of a contract is always its receive, so the entry `[0x00]`, the frontier and the next block do not depend on what a send claims. So it makes no difference to any of this that identifiers are read from there now and not from the decoded block (27.1).
- A send that another block replaced, or that names an address and height where nothing is, can't be received by a contract (`ErrABSequencerNotNext`, `ErrABFromBlockMissing`). Its queue stands still from then on in both nodes, and neither pillar makes a receive for it (looked up in the pool of go-zenon-v1 before each momentum of three such chains).
- The pool takes a receive only if its sends are linked and are what their hash says, at every height (`blockLinkInfo`, and the rules for contract receives). The blocks of a removed momentum don't come back into it. The pillar selects from the pool, and executes on the same overlay as the import (27.5), so it does not matter to it that `MomentumOverlay::add` no longer looks at the links: it can't select what another node refuses.
- Reads by hash, unreceived blocks, account info, confirmations, blocks served to peers, gossip, the elections, and the listeners of a momentum.
- A reorg that would remove a momentum of which a block lost its height is refused by both, and nobody is blamed: the branch can't be put back if the other one fails.

**Open, in `account_pool.rs`.** When a momentum is committed, `reconcileMomentumCommittedBlocks` drops the pending blocks of an account up to the highest *listed* one. If a listed send claims a height above its receive, go-zenon-v1 also drops further receives of that contract that wait in its pool, and makes them again. This node keeps those that follow the committed receive. No momentum depends on it.

New:

| Test | What it checks |
|---|---|
| `zenon-node` `v1_execution_chains::the_foreign_chain_has_every_kind_of_send` | The chain has a send with another value than this node gives it for every open field, compared field by field, and also: the greatest height, that of the receive, one after it and one before its own; a key of more than 32 and a signature of more than 64 bytes; no recipient; a user who sends, who has done work, who receives; the same and another contract that receives; another sender for the first of several sends; and a block that lost its height in the same momentum. Version, chain identifier, acknowledged momentum and hash are those of the own send |
| `zenon-node` `v1_execution_chains::chain_cache::a_block_that_lost_its_place_stops_no_start_and_no_rollback` | On that chain: a start without a chain cache, a rollback, and the way back. Failed before |
| `zenon-node` `rpc_v1_parity::results_with_foreign_sends` | 289 answers of go-zenon-v1 on a chain with eight such sends: gaps, blocks above the newest one, a replaced send, a replaced receive, a send of a user |
| `zenon-chain` `account::store::tests::more_by_height_passes_over_gaps_and_goes_on_above_the_frontier` | The order over all lengths of the difference between two heights |
| `zenon-chain` `account_pool::tests::a_receive_whose_sends_are_not_linked_is_refused_at_every_height` | Five other links of a send, with and without force. The code was like that already |
| `zenon-chain` `account::store::tests::sequencer_front_of_another_contract_is_at_the_place_of_this_account` | The fifth row above. Failed before |
| `zenon-chain` `momentum_pool::tests::a_lost_block_of_a_user_ends_a_rollback_and_a_rebuild_of_the_chain_cache` | The kept difference: errors and their texts for a user, none for a contract. Failed in the first version of this section |
| `zenon-chain` `chain_cache::tests::a_momentum_without_blocks_changes_the_cache_all_the_same` | The changes in the three extractors, and the rollback of them. Failed before |
| `zenon-chain` `account_pool::reorg_tests::{what_rests_on_a_block_that_lost_its_height_goes_with_the_momentum, a_receive_of_a_send_that_lost_its_height_does_not_outlive_a_rollback}` | What the pool shows while the reorg runs (failed before), and after it (was right before) |
| `zenon-chain` `account::store::tests::more_by_height_is_one_read_that_ends_with_the_last_block_asked_for`, `account_pool::tests::a_range_read_of_a_pooled_account_takes_few_entries_of_the_confirmed_state` | Number of reads and of entries taken: an ordinary account, a large gap, a count larger than what is left, no blocks asked for |
| `zenon-common` `storage::tests::{prop_read_range_returns_the_first_entries_of_a_range, a_range_read_over_writes_takes_few_from_both}` | `read_range` against the entries that `iter_prefix` returns, for every store of that crate; how much it takes from what lies below |
| `zenon-store` `batch_committer::tests::a_range_read_takes_few_entries_from_every_layer` | The same count for staged, frozen and stored entries, for the staged inverses of the chain cache, and for a view of the past |
| `zenon-node` `rpc::api::tests::{test_account_blocks_take_no_more_reads_than_there_are_blocks, test_account_blocks_pass_over_a_gap_without_reading_it, test_account_blocks_are_no_longer_read_when_the_call_ends}` | The reads of the store behind a page, and that they end with the call |
| `zenon-chain` `momentum::ledger_store::tests::a_receive_is_noted_for_the_address_in_the_header_of_the_send` | The third row above, which takes two such sends that fit together. go-zenon-v1 was run on the same blocks. Failed before |

| Test | Change |
|---|---|
| `zenon-chain` `account::store::tests::more_by_height_missing_block_below_frontier_is_error` | Replaced by `more_by_height_passes_over_gaps_and_goes_on_above_the_frontier`: go-zenon-v1 passes over the gap |
| `zenon-chain` `momentum::ledger_store::tests` (`get_account_block` with the hash of another block) | It is no block now and was an error. Who needs the block says so |
| `zenon-chain` `cache::store::tests::prune_account_cache_preserves_baseline_including_zero_shadow` | Also: a receive whose send names the user prunes nothing. go-zenon-v1 was run on the same two blocks |
| `zenon-node` `v1_execution_chains::foreign_contract_blocks_replace_the_own_ones` | Also: the pool refuses each of the changed receives. Each block of a momentum, sends included, is looked up at the height it names. The test looked up the receives by hash, but in the new chain some lose their heights to a send |
| `zenon-chain` `testdata/vectors/chain.json` | The `CacheExtractor` case `empty_account_blocks_early_return` came from go-zenon, which leaves the changes of a momentum without blocks out. It is `empty_account_blocks` now, with the value of go-zenon-v1, recorded with `crates/zenon-chain/tests/vectors/zz_cache_extractor_vectors_test.go.txt`. The other cases are the same in both |
| `zenon-chain` `account_pool::liveness_tests` | The mock store confirms what a momentum lists, and no longer only the blocks that it holds. The assertions are unchanged |
| `zenon-store` `batch_committer::tests::{a_range_finds_the_staged_momentums_in_it_and_no_others, prop_versioned_store_stage_flush_pop_matches_reference_model}`, `overlay::tests::prop_overlay_matches_reference_model_forward_reverse_and_changes_hash` | Also: `read_range` with random starts and limits returns the same entries |
| `zenon-node` `v1_execution_chains` | `foreign_contract_blocks` is another chain than in the first two versions of this section, with more kinds of sends. The four older chains are byte for byte the same |

Mutations:

- `v1_execution.json`: `v1_execution_{send_links_are_checked,receive_is_confirmed_before_its_sends,blocks_of_a_momentum_are_read_back,start_needs_every_block,rollback_needs_every_block}`.
- `p2a.json`: `kv_range_read_{forgets_that_writes_hide_entries,shows_what_later_writes_delete,takes_all_entries_below_the_writes,takes_all_writes,from_behind_its_end,leaves_the_prefix,starts_with_the_prefix}`.
- `p2b.json`: `chain_receive_is_{noted,looked_up}_for_the_address_of_the_stored_block`, `chain_cache_is_pruned_for_a_contract_send`, `chain_{a_lost,another}_block_of_a_user_is_passed_over`, `chain_cache_{,view_,store_}leaves_out_a_momentum_without_blocks`, `chain_cache_forgets_the_plasma_of_a_momentum_without_blocks`, `chain_a_queue_of_another_contract_has_no_place_for_a_send`, `chain_more_by_height_{ends_at_a_gap,ends_at_the_frontier,reads_more_than_it_was_asked_for,reads_again_behind_the_last_block,takes_other_keys_for_blocks,counts_other_keys_as_blocks}`, `chain_other_block_at_the_height_is_returned`, `pool_sends_of_a_receive_need_no_{link,address}`, `pool_{sends_inside_a_removed_receive,listed_blocks_of_a_removed_momentum,accounts_of_a_removed_momentum}_stay`.
- `store_views.json`: `store_range_read_{leaves_out_what_is_on_its_way_to_disk,of_later_writes,of_later_momentums,of_everything_on_disk,copies_all_that_is_staged,copies_all_staged_rollbacks,of_the_past_shows_the_present,of_an_overlay_with_an_old_index,of_everything_below_the_past}`, `pool_range_read_of_all_confirmed_entries`.
- `p7.json`: `rpc_blocks_by_height_{go_on_above_the_newest_block,are_those_of_the_heights}`, `rpc_paired_block_needs_its_hash`, `rpc_{blocks,pending_blocks}_are_read_on_after_the_call_has_ended`, `rpc_blocks_are_all_read_at_once`, `rpc_blocks_are_looked_for_behind_the_last_one`, `rpc_confirmed_blocks_are_read_one_by_one`, `rpc_{blocks,pending_blocks}_end_below_the_greatest_height`, `rpc_no_blocks_are_as_many_as_there_are`.

### 28.6 The Block At The Greatest Height

A send can claim height 18,446,744,073,709,551,615. go-zenon-v1 `GetAccountBlocksByHeight` (`internal/rpc/api_ledger.go`) has the block there on its page. `read_account_blocks` ended one height before, for confirmed and for pending blocks. The expected pages come from go-zenon-v1, which was run on the same account.

No chain has an account whose *newest* block is at that height, as the new test does: the newest block of a contract is its receive, and that is one above the last of its own sends, whatever they claim. The `count` of such an account would differ (-1 there, 18,446,744,073,709,551,615 here), and stays.

| Test | Change |
|---|---|
| `zenon-node` `rpc::api::tests::test_account_blocks_go_up_to_the_greatest_height_there_is` | New, failed before: confirmed blocks, pending blocks and both, by height and by page |
| `zenon-node` `rpc::api::tests::test_account_blocks_pass_over_a_gap_without_reading_it` | Its last case held that the block at the greatest height is left out. The new test holds the opposite |
| `zenon-node` `rpc::api::tests::test_account_blocks_take_no_more_reads_than_there_are_blocks` | Also: no blocks asked for are none, and nothing is read for them |

### 28.7 `znnd rollback` Over Such Momentums

go-zenon-v1 `Rollback` (`internal/node/rollback.go`), section 26. What the command checks before it writes are the entries of the momentums alone, in both nodes, so neither refuses such a chain. Only making the chain cache again reads the blocks. `MomentumPool::stage_chain_cache`, which the command and a start share, passes over the lost block of a contract (28.5).

**A kept difference.** A send can also take the height of a block of an *older* momentum. When the momentum with the send is taken back, this node has the older block again. go-zenon-v1 leaves the height empty. For a block by height it records the undoing of a momentum without looking whether something is there (`IsNomKnownNewKey`, `internal/storage/hotcache.go`); its comment says that this holds only if such an entry is never written twice, and leaves another key out for that reason. go-zenon-v1 was run on such a chain (`-mode random -n 30 -seed 272` with `-foreign '^(unhashed|stale)-'`):

- After a rollback from height 90 to 60 it misses two blocks that it had when it was at height 60 for the first time. This node has the same state as go-zenon-v1 had then.
- `MomentumPool.RollbackTo`, which a running node uses for a reorg, misses the same two.
- It then refuses momentum 68, which it had accepted before, with "account-block previous block is missing".
- With a classifier that leaves blocks by height out, in a scratch copy, it agrees with this node on all six chains that had differed.

Doing the same here would mean to forget a block, and then to refuse momentums that other nodes have. Only a chain with such a send shows the difference.

| Test | What it checks |
|---|---|
| `zenon-node` `v1_execution_chains::rollback::a_rollback_gives_back_the_blocks_whose_places_others_took` | New. On `foreign_contract_blocks`: the plan and the rollback to eight heights, two of them right below a momentum with a block that takes the place of an older one. The state is that of a node that never went further, also after a start, a reorg of 30, and after getting the rest of the chain again |
| `zenon-node` `v1_execution_chains::rollback::a_chain_cache_is_made_again_from_momentums_with_lost_blocks` | New. The chain cache is empty, behind, or lacks an inverse. The command makes it again if it is asked to, and otherwise the next start does; then the chain goes on. Failed with `prefetch_momentum` in `stage_chain_cache`, as #40 had it |
| `zenon-node` `v1_execution_chains::rollback::{a_short_rollback,a_rollback_by_a_window_of_the_cache,a_long_rollback}_leaves_what_a_node_has_that_never_went_further` | `check_depths` gets the chain to work on. The assertions are the same; the number of inverses that have to be there takes chains into account that are shorter than a window |
| `zenon-node` `v1_execution_chains::chain_cache` | `Recorded` keeps the momentums as `MomentumTransaction`, with their blocks |
| `zenon-chain` `momentum_pool::tests::a_lost_block_of_a_user_ends_a_rollback_and_a_rebuild_of_the_chain_cache` | Calls `align_chain_cache` as it is since #40. The error for a user names the height now: `can't rebuild the chain cache at height 3: ...` |

Mutations of `v1_execution.json`: `v1_execution_rollback_command_needs_every_block`, `v1_execution_rollback_empties_the_place_of_an_older_block` (what go-zenon-v1 does).

execdiff takes `-foreign` and `-rollbacks` together. Four such chains are new in the generated set (`rollback-foreign-*`). On two of them (seeds 318 and 336) a block has lost its place to a send of the same momentum, below the target of a rollback after which both nodes make their chain cache again. With `prefetch_momentum` in `stage_chain_cache` this node fails on both.

## 29. go-zenon-v1 Parity: What Stage 4b Remembers (`fix/bend-stage4b-producer`)

### 29.1 The Tracker Remembers What The Chain Bridge Remembers

go-zenon-v1 `shouldBlacklistMomentumHash` and `isPureHashCommittedHeaderVerdict` (`reorg.go`). `Stage4bBatchTracker::reconcile_and_commit`, which only tests use, had rules of its own, by which it also remembered a wrong hash, signature or producer and a block that pays too little. It asks `attribution::decided_by_hash` now, as the import does since 25.7; `sidechain_rejection::rememberable` is gone. Like the import it asks only about a rejection, and not about a hash that is remembered already, whose hour would begin anew (`rejected.Contains`). What the node does has not changed.

| Test | Reason |
|------|--------|
| `zenon-protocol` `pipeline::tests::reconcile_does_not_remember_a_verdict_on_the_body` | `PORTED -> reconcile_remembers_what_the_chain_bridge_remembers` (its two rows and seven more; each is also given to `reject_if_validation_with`, and the control message has to say the same). Failed before |
| `zenon-protocol` `pipeline::tests::c3_alternate_valid_signature_and_vm_panic_do_not_poison_the_candidate_hash` | Asks `decided_by_hash` instead of `rememberable` |
| `zenon-protocol` `sidechain_rejection::tests::rememberable_excludes_what_can_change` | `PORTED -> what_can_change_is_not_remembered`: only the name, the function it named is gone |
| `zenon-protocol` `error::tests::error_predicates_and_anti_poisoning_contract` | `poisons_candidate_hash` is true only for a verdict on the header. New rows for the signature and the producer, which failed before |

New, failed before: `zenon-protocol` `pipeline::tests::reconcile_remembers_only_new_rejections` (a known hash, a misplaced batch, and a verdict nothing has marked as the fault of the peer).

Mutations: three new ones in `p6.json`, `protocol_stage4b_remembers_*`; `protocol_error_vm_run_panic_never_poisons` has moved to `error.rs`.

### 29.2 The Model Has A Disposition For A Peer Whose Momentum Is Not Remembered

In the Bend model of Stage 4b every verdict on a momentum itself was `DispPoisoning`: the peer is quarantined and the hash remembered. go-zenon-v1 remembers only a verdict on the header. The model has `DispQuarantineOnly` for the others now, and tells `PreHeaderInvalid` (remembered) from `PreStaticInvalid` (hash, signature, public key; not remembered). A wrong producer (`PostProducerInvalid`) is not remembered either. No law had to change; the helper `disp_eq` of `LAWS.bend` has a case for the new disposition. Four new mutants, all caught: 225 in total.

| Test | Reason |
|------|--------|
| `zenon-protocol` `tests/bend_sync_reorg.rs` `bend_sync_reorg_s2_stage4b_changes_hash_matches_serial_and_alt_sig` | Three new batches, in which a producer, a signature and a header are what the batch fails for; before, something else always hid them. Each fails with the matching mutant of the model; with the old rules of the model the test fails at the first of them. The serial reference no longer states what is remembered, it asks `reject_if_validation_with`. The check of the committed prefix names its batch, and the fault `stage4b-rewind-keeps-failing-height` is recognised by that instead of by a line number |

### 29.3 The Node Itself Refuses What The Comparison Is About

| Test | Reason |
|------|--------|
| `zenon-protocol` `tests/bend_sync_reorg.rs` `bend_sync_reorg_s2_stage4b_changes_hash_matches_serial_and_alt_sig` | The errors for a wrong header, signature and producer were made up. Now the momentum is spoilt (the timestamp of its parent, one byte of the signature, a pillar that is not elected), and `MomentumVerifier::momentum`, `momentum_static` and `ConsensusImpl::verify_momentum_producer_at` refuse it. They have to accept every other momentum of these batches, whose chain is without dynamic plasma, because the momentums are of version 1. Every momentum of the test is signed by the elected pillar. The trace also has what `Disposition.poisons` and `Disposition.quarantines` say, against the memory and the penalty of the node; before, only the name of the disposition was compared. The checks of the outcome are the same, written once for both sides |

### 29.4 A Law Says Whom A Refused Momentum Is Held Against

Law 5 of `sync_reorg` only says that the pipeline and serial execution agree. A fault in both, or in what the model makes of a disposition, broke no law. Law 20, `stage4b_blames_the_peer_and_remembers_only_what_the_hash_decides`, says it for go-zenon-v1 `isValidationRejection`, `isPureHashCommittedHeaderVerdict` and `shouldBlacklistMomentumHash` (`reorg.go`): 303 laws. Four mutants that only this law catches: 229 in total. A mutant may now replace several texts at once.

### 29.5 No Price Replaces A Contract's Block, And A Repeat Is Refused

Two laws of `pool_recency` said what go-zenon-v1 does not do, and the owner allowed to correct them. Law 3 let a better price replace any pending batch; go-zenon-v1 refuses that for an embedded contract's block with a `ChangesHash` (`account_pool.go:1605-1608`). Law 10(b) called a repeat of a pending block a no-op that is accepted; go-zenon-v1 refuses it unless it is forced (1603), except for a contract receive without plasma that takes the place of a copy with some (1586-1600). The node did both already, but its comparison with the model threw the answer of the pool away. Still 303 laws, and seven more mutants: 236 in total. The mutants `replace-keeps-old-batch`, `force-add-drops-later-pending` and `insert-ignores-pending-descendant-dup` do the same as before to text that has moved.

| Test | Reason |
|------|--------|
| `zenon-chain` `tests/bend_pool_recency.rs` `bend_pool_recency_pool_replacement_batch_and_force_add_parity` | The trace also has whether the pool took each batch or refused it, and an error that is no refusal differs from both. The unforced repeat in scenario 7 is `refused` now; the blocks that stay are the same. New: nine scenarios, eight of them with an embedded contract's batches, which also state the error, and 24 random ones for a contract. Each of these four changes to `AccountPool::insert_on_confirmed_locked` makes it fail: no check for a `ChangesHash`, the check without looking at the `ChangesHash`, every repeat accepted, no exception for the plasma. The old scenarios and their numbers have not changed |
| `zenon-chain` `tests/bend_pool_recency.rs` `bend_pool_recency_ibd_fast_path_and_stable_view_parity` | Every batch it inserts has to be accepted |

The node fault `pool-batch-boundary-ignored` is noticed at the same scenario, but the trace it is recognised by is longer.

Five mistakes in the exception went unnoticed at first. In the scenarios a contract receive always had as much total as base plasma, and the user's block was a single send. Now they have either number alone, before and after, and a user's batch with the block types of a contract's. Two rules cannot be said in the model and have unit tests:

| Test | Reason |
|------|--------|
| `zenon-chain` `account_pool::liveness_tests::only_a_contract_receive_is_corrected` | New: a contract's send with plasma stays, the copy without is refused |
| `zenon-chain` `account_pool::liveness_tests::a_changes_hash_does_not_protect_a_users_block` | New: a better price replaces it |
| `zenon-chain` `account_pool::liveness_tests::structural_refusals_match_v1` | A block with another previous hash is also refused if it is forced |

Mutations: five new ones in `p2b.json`, `pool_plasma_is_corrected_*` and `pool_changes_hash_protects_a_users_block`.

## 30. go-zenon-v1 Parity: Operator Tools (`feat/operator-tools`)

### 30.1 A Genesis Is Written Like By go-zenon-v1

Nothing in the node writes a genesis file, but `devnet-keygen` has to. `GenesisConfig` was written with the names of `go-zenon`; now it has those of `genesis.MarshalGenesisJSON`.

| Test | Reason |
|------|--------|
| `zenon-genesis` `tests/oracle_parity.rs` `oracle_parity_mock_genesis_and_chain_init` | `config_json` of the vector is the text of `go-zenon`. It is read now and has to give the config of the mock. How a config is written is compared with `go-zenon-v1` instead (next line) |
| `zenon-genesis` `tests::prop_check_genesis_fusion_amount_classification_and_json_roundtrip` | Puts its amounts behind `"Amount"`, which was `"amount"` |
| `zenon-node` `zenon::genesis::tests::genesis_file_errors` | Its invalid file has no pillars instead of no blocks: a config without blocks is written with an empty list, as in `go-zenon-v1` |

New, failed before: `zenon-genesis` `tests/go_v1_parity.rs` `a_genesis_is_written_like_by_go_v1`, against the output of `go-zenon-v1` for seven documents and a name that no document can have (`tools/go-v1-genesis`, sections `marshalled` and `marshalled_name`).

### 30.2 `devnet-keygen` Is That Of go-zenon-v1

The program was that of `go-zenon` with a layout of its own (`docker/devnet`, three pillars, a `genesis.json` that had to be there). It makes the devnet of `go-zenon-v1` now: six nodes, a genesis, key files, network keys and settings.

| Test | Reason |
|------|--------|
| `zenon-app` `src/bin/devnet_keygen.rs` `tests` (5) and `tests/cli_smoke.rs` `devnet_keygen_smoke` | `OBSOLETE (they check the layout, the keys and -force=false of the program of go-zenon; replaced by tests/devnet_keygen.rs)` |

New: `zenon-app` `tests/devnet_keygen.rs` `devnets_are_those_of_go_v1` runs 58 scenarios that `tools/go-v1-devnet-keygen` has recorded from the real program, and compares the exit code, what is printed, and every file with its mode. What is random in a key file is left out there; `a_node_reads_the_files_of_its_devnet` opens the key files and reads the rest as a node does. `the_exit_code_does_not_need_a_reader_of_the_errors` closes stderr. 25 mutations in `operator_tools.json`, among them five of 30.1.

### 30.3 `plasma-setvars` Is That Of go-zenon-v1 (`feat/plasma-setvars`)

A program that was missing. `tools/go-v1-plasma-setvars` has recorded the real one, and `zenon-app` `tests/plasma_setvars.rs` compares with it:

| Test | What it compares |
|------|------------------|
| `runs_are_those_of_go_v1` | 147 runs of the program with a node that is a script: exit code, stdout, stderr, and what the node was asked, the signed block included |
| `answers_of_servers_are_read_like_in_go_v1` | 189 answers over HTTP and WebSockets, good and broken ones: the request, and the value or the error |
| `bids_are_those_of_go_v1` | 2,500 bids for plasma |
| `urls_are_read_like_in_go_v1`, `durations_are_read_like_in_go` | 144 URLs and each byte in six places of one, 47 durations |
| `there_is_no_tls`, `nothing_is_published_when_nobody_reads_the_output`, `the_exit_code_does_not_need_a_reader_of_the_errors` | Differences: what `https` and `wss` say, and the end of a program whose output nobody reads |
| `no_error_has_a_piece_of_a_password`, `nothing_of_a_wrong_url_is_shown_when_somebody_answers`, `a_url_in_a_wrong_place_is_not_shown` | Difference: go-zenon-v1 shows pieces of a password with `/` and other signs in it. 46,464 URLs, each scheme with each pair of 22 signs in a password, and with the `@` after it escaped or not; digits that are too many for a port; what a server that is the start of the password answers; URLs without `--rpc` before them, also as a flag whose name ends at a `=` |

What the recording leaves out: the lines `User-Agent` and `Accept-Encoding` of a request, which this program does not send, and how often it has asked by the time it gives up. A piece of a URL that can be a password is hidden here, and shown by `go-zenon-v1`.

New next to the helpers: `zenon-common` `go_url::tests::a_url_is_read_and_written_like_in_go`, `zenon-node` `rpc::server::raw::tests::a_whole_value_is_one_value`, `zenon-app` `goflag::tests::a_duration_is_read_like_in_go_and_shown_as_it_was_given`, and `plasma_setvars::rpc::tests` `nothing_is_sent_after_the_deadline` and `a_slow_server_does_not_move_the_deadline`, which failed before. 60 mutations in `operator_tools.json`.

## 31. A Write To Disk That Fails Stops The Node (`fix/stop-after-failed-write`)

A momentum is in the chain, and in front of every reader, before the store writes it to disk in the background. If that write fails, the store takes nothing any more. go-zenon-v1 does not get there: it writes before it publishes (`internal/chain/momentum_pool.go`). #43 by edgepillar has the chain halt then, and the node stop. This section is about what came on top of it.

### 31.1 One Cause, And One Who Tells

Whoever noticed the failed write first had to know that it has to tell the node, and gave the error at hand as the cause. Now the chain does both. `Chain::on_halt` takes the handler of the node, as `OnFatalError` in go-zenon-v1. The chain calls it when it halts for the first time, whoever found out: an import, a rollback, a drain, a write of the consensus, or a stop. The cause is the failed write if the store has ended (`VersionedStore::fatal_error`), and otherwise the first failure. Everybody who is refused later sees that text, and it is logged once.

What went wrong before:

- A failed election or a missing point halted nothing. The verifier called it an internal error of its own.
- If the write only failed in the stop, `znnd` ended with `1`, and `libznn` did not say that the node could not go on.
- After a failed write, "Target height 99 exceeds frontier height 4" or "cache manager is stopped" could be the only cause that anybody saw.
- The idle drain told the node again every four seconds, and sync sessions went on.

A spork that this node does not know keeps its own message, whichever of the two comes first. It is still the bridge or the broadcaster that tells of it. What is no failure stays none: a node that stops with momentums that are not on disk yet, and an import that the stop cuts off. `znnd rollback` closes its store without the chain, and says the same as before.

A panic in the middle of a reorg halts the chain as well, and only the pool is there to notice it. The panic itself ends no more than its task, while in go-zenon-v1 it ends the process. So it is the pool that calls the handler, whatever halts the chain.

There are two messages now: "the chain could not be stored, can't continue" and "the chain is in an unknown state, can't continue". They replace the ones that named who found out. The log still has a line of the bridge or the broadcaster about what it was at.

| Test | Change |
|---|---|
| `zenon-protocol` `chain_bridge::tests::an_imported_momentum_that_can_not_be_stored_stops_the_node` | By edgepillar, with three ways to find out: import, drain, pillar. Eight more: rollback, restore of a branch, two elections, a point, the idle drain, the stop of the protocol and of the chain. These eight failed before. A ninth was right already: an import of a side chain that fails once the old branch is gone, which nobody then tries to put back. Also that nobody is blamed, that nothing else is told or written later, and that everybody sees the same text |
| `zenon-protocol` `chain_bridge::tests::a_failed_write_is_the_cause_whatever_fails_next` | New, failed before |
| `zenon-protocol` `chain_bridge::tests::{two_that_find_a_failed_write_at_once_tell_the_node_once, a_node_that_stops_is_not_told_to}` | New |
| `zenon-chain` `momentum_pool::tests::a_failed_write_halts_the_chain_once_and_is_the_cause_from_then_on` | New. Each write of the consensus, the drain and the stop as the first to find out |
| `zenon-chain` `momentum_pool::tests::a_panic_in_a_reorg_halts_the_chain_and_tells_the_node_once` | New. Told at once, and not again by the next import |
| `zenon-chain` `momentum_pool::tests::a_rollback_that_stops_half_way_ends_all_writes` | Also nothing staged is written then, and the consensus writes nothing |
| `zenon-protocol` `tests::handler_lifecycle_test::{the_sync_ends_with_a_halted_chain, the_stop_does_not_warn_of_a_halted_chain}` | New |
| `zenon-node` `zenon::zenon::tests::a_halted_chain_stops_the_node_or_its_start` | New. A chain that was halted before the start fails the start |
| `zenon-app` `cli::tests::a_failed_write_ends_the_node_with_2`, `controller::tests::a_write_that_fails_in_the_stop_is_reported` | New. A real node whose directory for new files is moved away, so the operating system refuses the write: while the node runs, and in the stop. Exit code `2` and the error of the disk. With the directory, a stop with a staged momentum ends with `0`, and the momentum is there afterwards |
| `zenon-protocol` `chain_bridge::tests::{insert_chain_calls_fatal_when_side_chain_rollback_cache_fails, insert_chain_calls_fatal_when_side_chain_restore_fails, insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain, insert_chain_writes_nothing_after_canonical_state_uncertain, insert_chain_halts_admission_before_fatal_on_canonical_state_uncertain, an_own_momentum_that_can_not_be_stored_stops_the_node}`, `tests::handler_lifecycle_test::broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain` | The new messages. The fixture hears the chain and the bridge, and notes for each call why the pool refuses blocks at that moment, which three of them did on their own. A restore that fails after the rollback had halted the chain gives the cause of the rollback; what the import failed for is in the line about the restore |
| `zenon-app` `cli::tests::a_halted_chain_ends_the_node_with_2`, `controller::tests::a_pillar_that_loses_its_chain_stops_its_node` | `Loss::NotStored` is `NotCached`, which it always was. A failed import tells the node at once, no longer the pillar after it |
| `zenon-node` `tests/protocol_mock_tests.rs`, `tests/v1_execution/mod.rs`, `rpc::api::publish_tests`, `zenon-protocol` `tests/bend_sync_reorg.rs` | Their handlers hear the chain, too |

Mutations: `failed_write.json` is new. Seven entries of `p6.json`, one of `p8.json` and three of `pillar.json` describe the same mistakes in the new code; where a call of the bridge or the broadcaster is gone, they take that of the chain away.

### 31.2 A Halt While A Reorg Ends

`AccountPool::end_reorg_window` looks whether the chain is halted, and then waits for the pool. A failed write can halt the chain in between, since a drain has no insert lock. The pool then went back to its blocks as if the reorg had ended well. It looks again now. New: `zenon-chain` `account_pool::reorg_tests::a_halt_that_comes_as_the_reorg_ends_keeps_the_pool`, with a mutation in `failed_write.json`.

### 31.3 No Slots On A Halted Chain

A pillar went through its slot and failed at each step. Now the slot ends before the first one, with the cause as the reason. New: `zenon-pillar` `tests::manager_gate_test::a_halted_chain_has_no_slots`, with a mutation in `failed_write.json`. `only_what_is_wrong_with_the_node_is_logged_as_an_error` also asks for the level when the chain is lost during the slot, since a chain that is lost before it no longer gets there. One entry of `pillar.json` has a new anchor.

## 32. go-zenon-v1 Parity: What Was Left Around The Operator Tools (`fix/operator-follow-ups`)

### 32.1 A Test That Took 3 ms For Enough

| Test | Reason |
|------|--------|
| `zenon-node` `tests/rpc_v1_parity/framing.rs` `framing::requests_end_where_go_ends_them` | Five of its connections send a byte after a request to `/wait`, which the server must not have read together with it: Go cancels the request then, and so do we (`the end during a request that came with a byte`). The test sent the byte after 3 ms and failed three times in CI, where the server was not that quick. Now it waits until a handler has the request. The recording and what is compared are the same. With a server that begins 50 ms late, these five failed before |

### 32.2 The Clients In The Node

No program of ours uses them outside tests and the fuzzer in `examples`. New tests, failed before:

| Test | What was wrong |
|------|----------------|
| `zenon-node` `rpc::transport::client::tests` `no_more_of_a_chunk_is_read_than_is_kept`, `a_line_between_chunks_has_a_limit` | Of an error page 64 KiB are kept, but a chunk was read whole first, of whatever size, and a line between two chunks had no limit |
| `zenon-node` `rpc::server::tests_parity::test_ended_client_subscriptions_are_forgotten` | An ended subscription was forgotten only when something still came for it, or when the connection ended |
| `zenon-node` `rpc::api::tests::test_account_block_unmarshal_json_paired_blocks_have_a_limit` | Each paired block reads all that is nested in it once more. An answer of 640 KB with 9,000 of them took 55 s in a debug build. A node nests one, 16 are read now |

### 32.3 A Genesis That Cannot Be Written

`marshal_genesis_json` wrote an amount of 78 digits, which no node reads, and `null` for an empty entry. It has the errors of `genesis.MarshalGenesisJSON` now. `devnet-keygen` makes no such genesis.

| Test | Reason |
|------|--------|
| `zenon-genesis` `tests/go_v1_parity.rs` `a_genesis_that_cannot_be_written_has_the_errors_of_go_v1` | New, failed before: 15 errors and their order, against what `tools/go-v1-genesis` has recorded (section `marshal_errors`) |

### 32.4 The Umask Of Whoever Runs The Tests

| Test | Reason |
|------|--------|
| `zenon-app` `tests/devnet_keygen.rs` `devnets_are_those_of_go_v1` | With another umask than 022 the modes of 20 of the 58 scenarios differed (077). The programs run with 022 now unless a scenario has one of its own, and the directories that the test makes have 0755. `tools/go-v1-devnet-keygen/run.sh` records with 022. No other recorder writes modes down |

### 32.5 A Password With `%40`

| Test | Reason |
|------|--------|
| `zenon-app` `tests/plasma_setvars.rs` `no_error_has_a_piece_of_a_password` | Two URLs more. An escaped `@` in a name or password that is where it belongs hides nothing else of the URL. It was right before, but no test said so |

### 32.6 `genesishash` Without A Reader

The program ended in a panic (101) if nobody read what it printed, or if an argument was not UTF-8. The first is a signal for `go-zenon-v1`. Here the exit code stays the same, as in `devnet-keygen` and `plasma-setvars`. The second is a path like any other, as in `go-zenon-v1`.

| Test | Reason |
|------|--------|
| `zenon-app` `tests/cli_smoke.rs` `genesishash_needs_no_reader`, `genesishash_takes_a_path_that_is_not_utf8` | New, failed before |
| `zenon-app` `src/bin/genesishash.rs` `tests::wrong_arg_count_returns_exit_2` | Gives the arguments without the name of the program, as the function takes them now |

## 33. go-zenon-v1 Parity: Chain Follow-Ups (`fix/chain-follow-ups`)

Small points that the reviews of #38, #39, #40, #44, #46 and #49 left over.

### 33.1 A Panic While A Momentum Is Added

In go-zenon-v1 every panic ends the process. Here it ends the task it is in. The importer and the fetcher tell the node of a task that panicked, and a panic in a reorg halts the chain (31.1). The pillar only waits for its slot to end. So a panic while the pillar added its own momentum left a chain that is half changed, and the node went on with it.

`Chain::add_momentum_transaction` halts the chain now, whoever adds the momentum, from the first change on: the spork index, the store, the chain cache and the listeners. A panic before that changes nothing and halts nothing, since what a peer sends could be the reason for it.

The other writes stay as they are. A rollback is in a reorg window already. A block of an account goes to the pool alone, and a row of the consensus is checked, or made again, when it is read.

### 33.2 The Consensus On A Halted Chain

The worker asked for the next election once a second and logged an error each time, until the node had stopped. It ends with the first one now. A rollback of the points went on after a deletion that failed. Each of the others failed as well, with a line of its own. If only one had failed, it could have stayed behind a gap, where the next start does not look. The rollback of the points ends with the first refusal now, and the next start deletes the rest.

### 33.3 What The Library Says Of A Rollback That Failed

A chain cache that goes back by 71 to 100 heights is made again, as one that goes back further is. If that failed, the result said "unchanged" for it, with height 0. It says "rebuilt" now, and how far it got. A cache that has not changed, or that can't be read, is still "unchanged" with height 0, as in go-zenon-v1: it is on another chain, or still above the target. This is in the library only: `znnd rollback` prints the error, as before.

### 33.4 Tests

| Test | Change |
|---|---|
| `zenon-chain` `momentum_pool::tests::a_panic_halts_the_chain_once_a_momentum_has_begun_to_change_it` | New, failed before. A panic before the first change, in the store and in a listener |
| `zenon-chain` `momentum_pool::tests::a_rollback_that_stops_half_way_ends_all_writes` | The batch of the consensus is not empty, and what was there before the halt can still be read |
| `zenon-consensus` `consensus::tests::the_worker_ends_with_a_halted_chain` | New, failed before |
| `zenon-consensus` `points::tests::the_start_deletes_the_points_of_what_is_not_over` | Also that the first refusal ends it, which failed before, and which epoch is the last one that is over |
| `zenon-node` `tests/v1_execution/rollback.rs` `a_chain_cache_that_can_not_be_made_again_is_as_far_as_it_got` | "Rebuilt" and 49 for 100 heights, too. It asked for "unchanged" and 0 |
| `zenon-node` `node::rollback::tests::a_chain_cache_that_has_not_changed_is_not_said_to_be_made_again` | New. The disk fails before the cache is emptied, or when it is read |
| `zenon-node` `tests/v1_execution/old_points.rs` (both tests) | The other branch comes in the run that has deleted the points, no longer one start later. What the start alone leaves is checked on a copy. The node has no fatal error at the end |
| `zenon-node` `tests/pillar_tests.rs` | A chain that is halted fails the test |
| `zenon-app` `controller::tests::is_failed_write` | Asks the operating system for the error of a missing directory. Windows has another one than for a missing file |
| `zenon-pillar` and `zenon-node` `tests/bend_selector_rpc.rs` | Three assertions have a message. `node_faults.py` knows them by it, no longer by the number of the line |

Mutations: `chain_follow_ups.json` is new, with nine entries.

## 34. Golden Vectors From go-zenon-v1 (`test/oracle-go-zenon-v1`)

`tools/go-oracle` runs the code of `go-zenon-v1` `5bc3368` now, and every file that it writes in `testdata/vectors/` is made again. What changed for each older test is in the rows 2, 5, 30, 54, 61, 62, 65, 70, 94, 108, 109, 131, 146, 212, 215, N24, N35, N49 and N83 of the inventory.

### 34.1 New Test Files

| File | Tests | What they compare with `go-zenon-v1` |
|------|---:|------|
| `zenon-abi` `tests/oracle_json_bytes.rs` | 1 | Stored text that is not UTF-8, written as JSON |
| `zenon-chain` `tests/oracle_queries.rs` | 1 | The text for a block that pays less than the one it would replace |
| `zenon-genesis` `tests/oracle_plasma_variables.rs` | 3 | Genesis files with `PlasmaConfig.Variables`: 2 are stored, 7 are refused |
| `zenon-nom` `tests/oracle_json.rs` | 3 | Blocks, momentums and detailed momentums that are read from JSON: repeated and unknown keys, null, wrong types, amounts, nonces, base64 |
| `zenon-p2p` `tests/oracle_disc_reasons.rs` | 3 | Names and payloads of disconnect reasons, an enode record without an address |
| `zenon-pow` `tests/oracle_price_limits.rs` | 3 | Prices past 64 bits, and targets, denominators and prices of zero |
| `zenon-vm` `tests/oracle_parity/hardening.rs` | 8 | The contract rules that DynamicPlasmaSpork switches on, before it and across it |
| `zenon-wallet` `tests/oracle_errors.rs` | 4 | Refused key files and paths, an empty seed, a public key of another length |

### 34.2 Changed With The Merge Of `dev`

| Test | Change |
|------|--------|
| `zenon-chain` `tests/oracle_queries.rs` `a_missing_momentum_ends_the_list` | Moved to the RPC layer: `zenon-node` `rpc::api::tests::test_a_list_from_a_lost_momentum_on_is_empty`, with the same vector (`chain.json` `hole_below_frontier`). It was at the wrong layer: `get_momentums_by_height` keeps its error, which the consensus needs, and the RPC lists end at the lost momentum, as in `go-zenon-v1` |
| `zenon-vm` `oracle_parity::scenario_11_pow_spork_gate_pr346` | Compares the whole text of the verdict. The old node had a detail behind it, so only the start was compared |
| `zenon-chain` `oracle_parity::oracle_cache_extractor_cases` | The case without account blocks is `empty_account_blocks` as in 28.5, and `gen_chain.go` makes it now. The recorder of 28.5, `tests/vectors/zz_cache_extractor_vectors_test.go.txt`, has nothing left to record and is gone |
| `zenon-node` `v1_execution` `a_momentum_that_can_not_be_read_ends_the_start` | A hash that does not decode is `nom: invalid HashProto`, the text of `go-zenon-v1` for it |
| `zenon-nom` `nom_unit_tests::an_amount_over_256_bits_fails_the_whole_message` | Its message is put together from bytes, since such an amount is no longer encoded. The pinned hashes are the same |
| `zenon-nom` `prop_tests` | The generator `all_amounts_within_256_bits` is gone: a tree for the wire has only such amounts |
| `zenon-p2p` `oracle_parity`, disconnect reasons | The names were compared in lower case and without the two unknown ones, and 7 results of the payloads were left out, because the vectors were those of `go-zenon`. All of them are compared again (row 131) |
| `zenon-genesis` `oracle_parity_mock_genesis_and_chain_init` | As in 30.1. `config_json` is the text of `go-zenon-v1` now |

### 34.3 What The Node Does Otherwise Now

| Crate | Change, as in `go-zenon-v1` | Tests that failed before |
|-------|------------------------------|--------------------------|
| `zenon-nom` | JSON of blocks and momentums: an amount is 1 to 77 decimal digits (other text was read as 0), a nonce is 16 digits, a repeated key replaces the value before it but does not hide a bad one, `data`, `publicKey` and `signature` are no arrays, a null descendant is refused, and names of fields fold ASCII letters only. A detailed momentum is `{"blocks","momentum"}` | `oracle_json.rs`, `oracle_parity.rs` |
| `zenon-nom` | An amount of more than 256 bits, or below zero, is not encoded. Texts of refused amounts and nonces | `encoding_refuses_an_amount_outside_256_bits`, `oracle_parity.rs` |
| `zenon-abi` | Texts and order of the errors for calls and stored variables that do not decode, and offsets that end behind the data | `oracle_parity_invalid_decode_cases`, `oracle_parity_invalid_variable_cases` |
| `zenon-abi` | The ABI of the bridge has no `SetRedeemDelay`, which no contract had. Two arguments have the names `guardiansAddress` and `pillarName` | `oracle_parity_all_12_contracts_83_methods_32_variables` |
| `zenon-common` | Texts for a hash of another length, and for protobuf messages of hashes, addresses, hash-heights and account headers | `oracle_parity.rs` |
| `zenon-consensus` | Stored points and election data with a field of another type or length, or a weight of more than 32 bytes, are refused as corrupt. Texts for this, for points that do not follow each other, and for an election without pillars | `oracle_storage_point_decode_edge_cases`, `oracle_storage_election_data_decode_cases` |

31 mutations in `scripts/mutations/oracle.json`, 4 of them for 34.6. One survived at first: no vector had an offset or a length that is too high by only one. Five cases in `abi.json` have now.

### 34.4 What A Pillar Is Paid For An Epoch Of One Hour

`zenon-node` `tests/pillar_epoch_parity.rs` still had numbers of `go-zenon`. `go-zenon-v1` was run on the same two scenarios. The recorded epochs are the same, but it owes each account 24 times as much: the momentums of an epoch follow from the epoch's length there, and `go-zenon` always took the 8,640 of a day. The node counts like `go-zenon-v1` when it gets the same parameters, and on a real network, whose epochs have a day, both give the same. Only the test was wrong.

| Test | Change |
|------|--------|
| `consensus_1_delegation_before_the_epoch_moves_the_whole_weight`, `consensus_2_mid_epoch_delegation_is_averaged_over_election_ticks` | Run with the parameters that `go-zenon-v1` has for an epoch of one hour (360 momentums, a grace period of 1 s, since it reads 0 as one hour), and compare with `pillar_epochs` in `vm_scenarios.json`, which `gen_pillar_epochs.go` makes. They compare the same values as before, and now that no other epoch is recorded |

### 34.5 Where Vectors And Texts Still Said go-zenon

The digests of token pairs in `zenon-abi` `definition::tests` and the wire messages of `go-libp2p` are those of `go-zenon-v1` too: it was run on the same inputs. Only the comments change. In `consensus.json` the case `absent_hashes_preserve_receiver` is `absent_hashes_are_zero` now, and two fields are gone that only `go-zenon` had a use for. The comments in the Bend models name `go-zenon` as before.

`testdata/vectors/go-oracle.sha256` holds the hashes of the generator and of its vectors. CI compares them, since it has no `go-zenon-v1` to make the vectors again: a vector that was changed by hand or merged from two versions, and a changed generator without new vectors, are refused.

### 34.6 After The Review

What the node does otherwise. None of it can be seen from outside:

| Crate | Change, as in `go-zenon-v1` | Tests that failed before |
|-------|------------------------------|--------------------------|
| `zenon-nom` | A stored block is refused for any amount of more than 32 bytes, also if a shorter one follows. The error for a block inside another one has no position | `nom_unit_tests::a_later_amount_does_not_hide_one_of_33_bytes` (new), `test_protobuf_and_rlp_malformed_bytes_never_panic` |
| `zenon-p2p` | `split_key` says `None` for a key without `:<field>`. The database skipped such keys before, too | `p2p_oracle_nodedb_keys_varints_and_peer_id_parity` |
| `zenon-abi` | `peek_payload` is `None` for a word behind the end of the data, where it panicked. Both callers check the length first | `abi::tests::peek_payload_is_none_where_the_data_ends_too_early` (new) |

| Test | Change |
|------|--------|
| `zenon-nom` `oracle_json` | The texts for hashes, addresses and base64 are compared, too, and all texts to the end. The iterative decoder has `json error: ` in front of those of hashes and addresses, both have `json error: invalid base64: ` in front of those of base64, and `serde_json` has the position behind them. The texts of Go's `encoding/json` have no counterpart. The number of cases of each type is checked |
| `zenon-abi` `oracle_parity`, text that is not UTF-8 | The JSON is compared as a string, as in `dev` |
| `zenon-abi` `oracle_json_bytes` | Fails for a kind it does not know |
| `zenon-p2p` `p2p_oracle_nodedb_keys_varints_and_peer_id_parity` | `node_empty_field` is no exception any more. `split_ok` is new in `p2p.json`, with 2 more keys that are refused. The field of `nil_id_version` was written by hand, now it is what `go-zenon-v1` answers |
| `zenon-wallet` `go_v1_parity::keyfiles_open_like_go_v1` | `79` instead of `77` keyfiles: `wallet.json` has two more with a salt of another length. The names of its keyfiles begin with `go-oracle` instead of `go-zenon` |
| `zenon-vm` `oracle_parity::hardening`, `zenon-node` `pillar_epoch_parity` | Check that the vectors have 3 chains and 2 scenarios, all of which have a test |
| `zenon-node` `test_a_list_from_a_lost_momentum_on_is_empty` | Compares the count, too |

## 35. go-zenon-v1 Parity: Go And Rust Nodes In One Network (`test/mixed-devnet-v1`)

### 35.1 What The Suite Checked Before, And How It Does Now

`crates/zenon-node/examples/mixed_testnet_fuzzer/` ran against `go-zenon` `175f3056`. Its Go nodes are those of `go-zenon-v1` now (`tools/go-v1-mixed-testnet/build.sh`), and what it compared "well enough" it compares whole. No test of the workspace changed.

| Check before | Now |
|------|--------|
| `assert_embedded_state_parity`: twelve RPC methods between nodes of the two kinds | `OBSOLETE (replaced by compare.rs)`: all 82 methods, for everything that the chain has seen and with odd parameters, between all nodes that run, byte for byte. A method that is never asked fails the run, and a question whose answers have to differ is asked each time |
| Nothing looked at the state of a node | `state.rs`: every entry of the state, whenever nodes are down |
| Refusals: both nodes refuse | The same code and the same text |
| Paging and the batch of 500 calls: a status, a count | The whole answers |
| Subscriptions: two momentums that both streams had | `events.rs`: every text of all four kinds on all six nodes during phase 3 |
| Phase 6: one session with several attacks, which mostly ended at the first; both nodes "survive" | `phases_wire.rs`: 171 attacks, each in a session of its own with a node of each kind at the same time, and each message, the end of the session and the reason in the log of the node are what go-zenon-v1 does |
| Phase 7C: production stops with fewer peers than `MinConnectedPeers` | `OBSOLETE (true for go-zenon)`: in `go-zenon-v1` that setting only says how many peers a node looks for. Two nodes go on, and the others catch up |
| Phase 8: forks of a few momentums, without contract blocks | Forks of at least 12 and 16 momentums, each with contract receives of its own; one node changes chains while it runs, two when they start |
| Phase 9: two new nodes, over libp2p | Phase 10: six pairs without other peers, over both P2P stacks and after a `znnd rollback` by 120 |

New: phase 9 (the same chain made by six Go, six Rust and three and three pillars with the same keys, over the first `Update()` with rewards; in which slot a pillar begins to produce that is started in its own slot or behind the chain), `slots.rs` (the slots that a pillar of a whole net lost, over the whole run), 7D (`znnd rollback` on a node of each kind, and what it prints), and nodes that are down or restart while the network switches to libp2p (phase 2).

What may differ, and how that is checked, is in `docs/MIXED_TESTNET_FUZZING.md`, section 5; the results are in section 7.

The first version of these checks (`d2eec969`) could still let a difference pass:

| Check in `d2eec969` | Now |
|------|--------|
| A batch that differs was split into its questions, and if none of them differed alone, nothing was said | A finding with both whole answers |
| Every question that differed was asked up to five times | One try for all that depends on the chain alone (`answers.rs`). The exceptions are in section 5 of the document, and what is asked again is printed |
| Phase 6 compared the two nodes with each other, not with what the attack is for: a peer to synchronise from never got its momentums asked for, and the momentums had several faults at once | `attacks.rs`: each attack names the messages, the end and the reason that go-zenon-v1 has for it, and a momentum has the fault that it is named for and no other, unless its name says that it has two (35.2) |
| `stats.*`: values that have to differ (version, commit, free memory, goroutines) were cut out, and nobody looked at them or at the HTTP status | `stats.rs`: read into types, and every value has to be possible or to be that of the program |
| Slots counted from the first comparison of a phase on, up to two slots before a stop and up to the last momentum | As soon as all six validators know each other and have the same chain, up to one slot before a stop, and also after the last momentum. A kind of pillar that made none is a finding |
| `--compare-only`, `--compare-state-only` and `--hostile-peer-only` ended with 0 whatever they found | With an error, as a whole run does |
| No connection to a node, or a dump of no node or without an entry, could count as the same | An error |

The second version (`37fb76c3`) still let some pass:

| Check in `37fb76c3` | Now |
|------|--------|
| The same answer of all nodes was right, also `503` or `404` | Every answer has to have the status 200, as go-zenon-v1 gives it to every question of the suite |
| Nobody looked at the session that comes before an attack, in which a momentum is refused for the first time | It is judged like the attack itself: the status, the messages, the end, and the reason in the log |
| Two attacks had the same momentum hash, so the second one could be answered from what a node remembered of the first | Each has a hash of its own. Only momentums that are wrong in nothing but the seal share that of the good one, which no node may remember |
| The peer that announced a momentum also said that it has no hashes, which is a reason of its own to end the session | It answers nothing but the question for the momentum |
| The slots before the first momentum were not counted | From the first slot in which the net was whole |
| A frontier was kept for the next questions also into another slot | Not longer than its slot, and not in the first second of one |
| The time limit of a comparison was only looked at when the nodes had no common frontier | It is looked at first |

`cargo test -p zenon-node --example mixed_testnet_fuzzer` runs the 47 unit tests of the suite. They judge wrong answers, wrong sessions, chains with missing slots and wrong dumps. `test.yml` and `znn_builder.yml` run them, since they go through `zenon-node` target by target.

### 35.2 Momentums With Two Faults

The suite found that the two kinds of nodes give another reason for a momentum that has two faults: a changes hash that is not that of its blocks, and a producer that does not have the slot. go-zenon-v1 executes a momentum, compares the changes hash (`internal/vm/supervisor/momentum_vm.go:251`), and looks at the hash, the signature and the producer last (`VerifyMomentumTransaction`, `internal/vm/verifier/momentum.go:592`). Our node looked at these three first (`check_before_execution`, `crates/zenon-protocol/src/chain_bridge.rs`).

**Empty momentums** are judged in the order of go-zenon-v1 now, because the order decides more than the text there. The changes hash of an empty momentum is a verdict on its hash: go-zenon-v1 remembers the hash, and the peer that listed it answers for it (`BatchAttribution.culprit` and `shouldBlacklistMomentumHash`, `internal/protocol/reorg.go`). Our node quarantined the peer that delivered the momentum, remembered nothing, and rolled its chain back again each time a side chain with such a momentum came.

**Momentums with blocks** keep our order. A stranger who has no slot can't make our node execute blocks. In both nodes each of these faults is held against the peer that delivered the momentum, and none is remembered. The set of momentums that a node accepts is the same. Two things are left:

1. The log names the hash, the signature or the producer, where go-zenon-v1 names the changes hash or a block, and our node does not execute the blocks.
2. A contract receive that go-zenon-v1 can't generate itself, for example one with a wrong changes hash for a send whose receive fails, is not held against anybody (`AutoReceiveFailedGenerationMismatchError`, `isValidationRejection`). Our node does the same, but it only gets to the receive if the hash, the signature and the producer are right. If one of them is wrong too, it quarantines the peer that delivered the momentum, and go-zenon-v1 nobody. An honest peer has no such momentum: it is refused by every node, whatever its blocks are.

With the order of go-zenon-v1, the second one would need another cooldown for embedded receives in our node. Ours is kept for each receive, that of go-zenon-v1 for each momentum hash (`EmbeddedReceiveCache.MarkDeferred`). A momentum that nobody signed could put a receive on hold that the right momentum needs.

The suite lets the other text pass for one attack only, a momentum with a block that is declared to have both faults (`Wanted::both_faults`), and only this pair of texts in this direction. `our_node_may_name_the_other_fault_only_of_a_momentum_with_both_and_a_block` judges both texts in all attacks and in both directions. For the five empty momentums with both faults, both nodes have to say the same: pushed, pushed after it was refused before, announced, offered as a longer chain, and as the second one of a side chain.

| Test | Change |
|------|--------|
| `zenon-node` `protocol_mock_tests::{test_insert_chain_verdict_on_the_producer_is_not_remembered, test_insert_chain_momentum_between_two_slots_is_held_against_the_peer}` | The empty momentum on the frontier has the right changes hash, so the producer is its only fault. The assertions are the same |
| `zenon-protocol` `chain_bridge::tests::a_panic_of_a_momentum_goes_through_the_import` (section 39) | An empty momentum asks for its producer once now, not twice. The second of the three has a block, so it still asks before and in its application |

New in `zenon-node` `protocol_mock_tests`. The first two failed before:

- `test_insert_chain_changes_hash_of_an_empty_momentum_is_the_verdict_before_its_seal`: a wrong hash, signature, producer and changes hash, and each of the first three together with the last, empty and with a block. For each the reason, who answers for it, whether it is remembered, and what a second delivery says.
- `test_insert_chain_side_chain_with_both_faults_behind_its_head_is_rolled_back_to_once`: the second and the third momentum of a side chain. The second delivery is refused before the rollback.
- `test_insert_chain_receive_that_fails_here_is_only_reached_behind_a_valid_seal`: the second point above, for our node. What go-zenon-v1 does there is from reading its source.

Mutations: `mixed_devnet.json` is new, with four entries.

## 36. go-zenon-v1 Parity: P2P Follow-Ups (`fix/p2p-follow-ups`)

Small points that reviews of the P2P branches had left over.

| Test in `crates/zenon-p2p/src/` | Verdict | Reason and what it binds |
|---|---|---|
| `modern::noise::tests::a_peer_id_is_as_long_as_it_says` | New | A peer chooses the key of its `FIND_NODE`, up to the `256` KiB of a message. `find_node` made a second copy of it, besides that of the decoded message, before it looked whether it is a peer id. Now the type of `from_bytes` leaves the copy to the end. No other test noticed when an id of sha2-256 could be longer than its digest, which such a key then is. Mutation `p8k_a_long_key_is_a_peer_id` |
| `zenon-common` `go_net::tests::as_many_connections_wait_as_the_system_allows` | New, Linux only | Of `200` connections that nobody accepts the listeners for RPC and the legacy network kept `129`. Go asks for as many as the system allows (`maxListenerBacklog`). macOS allows `128`, so nothing can be seen there, and there is no mutation |
| `modern::backend::server::tests::simultaneous_dial::a_session_waits_for_the_one_that_it_replaces` | New | The session of a stream that wins begins when that of the loser is done. Without that, `simultaneous_dials_converge_on_the_first_try` failed in `5` of `20` runs, and all other tests of the server passed. Mutation `p8k_a_session_starts_beside_the_one_it_replaces` |
| `modern::backend::peer::tests::a_protocol_that_panics_ends_the_session` | New | In go-zenon-v1 a panic ends the process. Here it ended the protocol alone: the session stayed open without it and kept the place of another peer. Now it ends as in the legacy network, which has a test with the same name. Mutation `p8k_a_panic_leaves_the_session_open` |
| `modern::backend::server::tests::simultaneous_dial::{simultaneous_dials_converge_on_the_first_try,three_nodes_dialling_each_other_form_a_full_mesh}` | Changed | They count the sessions at once with each node, not with all: two with one node while there was none with the third were not seen |
| `modern::tests::a_simultaneous_open_is_told_from_other_failures` | Changed | Its last part hangs up on the node, not on another process that still dials whoever had the port before. Then the attempt of the node only ran into its time limit, and the test passed without having tested anything |
| `modern::protocols::tests::a_long_key_is_hashed_once_for_all_peers` | Changed | What it expects is sorted with one hash of the long key for each peer, and not for each comparison. What is timed cannot be left out by the compiler |
| `switcher::server::tests::cutover::{nodes_without_bootstrap_peers_find_each_other_again,a_seeder_that_moved_is_found_where_it_was_last_seen}` | Changed | The node that switches first dials nobody any more. It knows the other one too, and in up to `2` of `100` runs on Linux only its own connection was there, from another port than it listens on, and the tests failed. When it came from that port they passed without the dial that they are about. The second one also waits for the end of the old session, as in Go. Both still fail when the switch hands over no known nodes, or not those of the last minutes |
| `switcher::server::tests::cutover::nodes_that_switch_together_go_on_talking` | New | Port of `TestSwitcherTwoNodeAutoReconnectAcrossSporkWithEmptyBootstrapPeers`: one oracle for both nodes, no bootstrap peers, both may dial, and in the end each has one session over libp2p in which it has heard the other one |

## 37. go-zenon-v1 Parity: Pools And Reorgs In `execdiff` (`test/execdiff-pools-and-reorgs`)

`tools/go-oracle/execdiff` runs one chain on a go-zenon-v1 and a zenon-rs and compares them. It never made two blocks of one height, a full pool, a batch of several momentums or a reorg. What zenon-rs does there rested on our own tests. Now go-zenon-v1 is asked, too. No difference was found, and no product code has changed.

### 37.1 What Is Compared Now

| Chains | What the nodes have to agree on |
|---|---|
| `rivals-*` (15, `-rivals`) | A second user block at the height of one that waits or is in a momentum, or one that was offered before: the verdict, and which of the two is in both pools and in the momentum. Also when each node got another one of the two first, and when the next momentum then took neither |
| `limits-dp`, `limits-none`, `limits-small` (`-mode limits`) | 500 waiting blocks of an account and one more, which both nodes have to refuse because the pool is full. A momentum takes two of them, and the rest is 360 momentums old only when that many have come after this one. The age of another account begins again when its first waiting block is replaced by one that pays the price, and not when it is the second one. With and without DynamicPlasma, and once with small limits |
| `sync-*` (37, `-mode sync`) | Batches of 1 to 444 momentums, good and bad ones, through the function that a sync calls: the verdict, the momentum and the peer it names, the reason if it is refused and held against no peer, the frontier, the pools and the complete state after each. The momentums come from a third node that goes back and makes other branches, 1 to 32 momentums below the end. Half of the chains have small pools, and a quarter a spork that is active in some branches only |

Each node replaces up to 30 momentums (`LegacyMaxReorgDepth`), not 360. Six of the chains get there, and more is refused.

`tools/go-oracle/execdiff/README.md` says what is still not compared: the downloader, a node that makes momentums itself after a reorg, user blocks that arrive during one, an unknown spork in a branch, and contract blocks that no node makes in a branch. After a rollback of these the nodes differ on purpose (28).

### 37.2 Changed

| Test | Reason |
|---|---|
| `execdiff` `selftest.py` `pool-without-spork` | Its message now also has the height of the last block. `mustHave` compares it, too |
| `execdiff` `scenario-*` | They wait until a sentinel can be revoked. The loop looked at the wrong block and always went through all of its 40 tries. Now it ends with the first that succeeds, in steps that cannot jump over the time in which it is allowed, and the run fails after 21 |
| `execdiff` `pool-*` | One more account. Another block takes the place of its only waiting one after 200 momentums and pays as little: both pools still drop it 360 momentums after the first came |
| `zenon-node` `tests/v1_execution/mod.rs` | Takes the limits of the pool from the parameters if they are there. The five chains in `testdata/execution_chains` do not have them and are unchanged |

A Rust node that leaves out how many blocks wait is an error of the harness now, and not the number zero.

38 cases of `selftest.py` are new, 156 in all. They break the answers of the Rust node or give flags that make no sense. `mutate.py` has twelve more changes to the Go code, and eight more to our pool and sync; each is noticed by the chain named next to it.

## 38. go-zenon-v1 Parity: The Slots Of A Pillar (`fix/pillar-slots`)

### 38.1 The Mock Can Miss Slots

`MockZenonImpl::insert_momentum_after` made no momentum after a missed slot, and did not say so: the clock of the mock stood at the frontier, where such a momentum is in the future. It goes on now, and the call fails without a momentum. `the_points_of_missed_periods_are_those_of_the_new_branch` (26.7) had chains without a gap until then. It has them now, of 90 and 60 slots, and passes.

### 38.2 A Pillar Asks Whose Slot It Is

go-zenon-v1 asks every 250 ms, from the frontier of that moment (`startSlotSchedulerLocked`). Here the consensus asked once for each tick of 300 s and told the pillar when each slot began, as go-zenon does. So a pillar that started in its own slot missed it if the consensus was first. One that had caught up in the middle of a tick, or had been through a reorg, kept the schedule of its old chain until the tick ended: it built momentums that were not its own, and left its own slots empty.

The pillar asks itself now (`run_scheduler`, `ElectionManager::slot_at`), if it has a key. It begins each slot once, whatever comes of it, and none that is not later than the last one. While a slot runs it does not ask, since the slot is over before the next one begins. An election that can't be resolved is asked for again, without a line in the log. A slot begins up to 250 ms after its time, as in go-zenon-v1.

The mock and the node of `execdiff` run the slots themselves, with `Manager::process`, and no longer start their pillars.

| Test | Change |
|---|---|
| `zenon-node` `tests/pillar_tests.rs` `a_pillar_that_starts_in_its_own_slot_makes_its_momentum` | New |
| `zenon-node` `tests/pillar_tests.rs` `a_pillar_goes_by_the_chain_that_it_has_now` | New. It has asked in this tick already when the momentums of another node come, which follow its own ones or replace them. It leaves the slot it has lost, and another node takes the momentum of the slot it has won |
| `zenon-node` `tests/pillar_tests.rs` `a_slot_can_become_ours_while_it_runs` | New. The same with the slot that runs |
| `zenon-consensus` `tests/consensus_integration.rs` `a_slot_is_that_of_the_present_frontier` | New. Also before the genesis time, without a frontier, without a momentum before the proof time, and at the end of all time |
| `zenon-pillar` `manager_gate_test::a_slot_is_begun_once_and_a_foreign_one_is_asked_for_again` | New. In a slot for which the node is not ready, and with a clock that goes back |
| `zenon-pillar` `manager_gate_test::a_slot_begins_while_the_worker_is_busy_with_the_last_one` | New |
| `zenon-pillar` `manager_gate_test::an_election_that_fails_is_asked_for_again` | New. One that panics as well |
| `zenon-pillar` `manager_gate_test::{the_scheduler_ends_with_a_halted_chain,stop_waits_for_the_election_that_is_being_resolved}` | New. The slot that comes from an election during the stop is not begun |
| `zenon-pillar` `manager_gate_test::test_manager_lifecycle_and_coinbase` | Counts how often the consensus is asked, no longer the listeners: never without a key, not twice as often after a second start, and never after the stop, which ends at once |
| `zenon-pillar` `manager_gate_test::test_event_loop_runs_our_slot_and_stop_joins_it` | Now `test_scheduler_runs_our_slot_and_stop_joins_it`. The slot comes from the scheduler |
| `zenon-pillar` `manager_gate_test::test_producer_event_queue_is_bounded_and_non_blocking` | `OBSOLETE`: there is no queue any more. Nothing waits for the pillar, and it begins one slot after the other |
| `zenon-pillar` `manager_gate_test::only_what_is_wrong_with_the_node_is_logged_as_an_error` | Without the event that comes to a pillar that has stopped: nobody sends it any |
| `zenon-app` `cli::tests::a_failure_while_the_stop_waits_for_rpc_ends_with_2` | Waits until the server asks for the rest of the request. The stop of a pillar without a key gave the server the time to take the connection, and has nothing to wait for any more |

The first three failed before, with the consensus on its own thread, held where the order loses.

Mutations: `pillar_slots.json` is new, with nine entries. `pillar_event_during_the_stop_is_an_error` is gone with its line, and `p8a_process_supervised_passes_event_loop_token` has a new anchor.

### 38.3 The Consensus Has No Thread Any More

Nothing else listened to its events. The points, the verification and the RPC ask for the elections that they need, and an inserted momentum prepares the ones that follow. So the thread, its events and the listeners of the consensus are gone, as in go-zenon-v1, and `Consensus::stop` has nothing to wait for. The constructors lose the argument `testing`, which only said that there should be no thread.

| Test | Change |
|---|---|
| `zenon-consensus` `consensus::tests::background_worker_isolates_listener_panic_and_continues_b11_7` | `OBSOLETE`: there is no thread. A panic of an election is in `zenon-pillar` `manager_gate_test::an_election_that_fails_is_asked_for_again` |
| `zenon-consensus` `consensus::tests::the_worker_ends_with_a_halted_chain` (33.4) | `OBSOLETE`. Now `zenon-pillar` `manager_gate_test::the_scheduler_ends_with_a_halted_chain` |
| `zenon-consensus` `consensus::tests::stop_waits_for_in_flight_producer_event_inside_tokio_runtime` | `OBSOLETE`. Now `zenon-pillar` `manager_gate_test::stop_waits_for_the_election_that_is_being_resolved` |
| `zenon-consensus` `consensus::tests::worker_signal_ignores_spurious_wakeup_until_deadline_or_close` | `OBSOLETE`: the scheduler waits with a timer of `tokio` |
| `zenon-consensus` `events::tests::{register_broadcast_and_unregister,reentrant_unregister_during_broadcast_does_not_deadlock}` | `OBSOLETE`: there are no listeners |
| `zenon-consensus` `tests/consensus_integration.rs` `consensus_worker_broadcasts_producer_events_and_stops_cleanly` | `OBSOLETE`. Which slot it is and whose is in `a_slot_is_that_of_the_present_frontier`, that each one begins once in `manager_gate_test::a_slot_is_begun_once_and_a_foreign_one_is_asked_for_again` |
| `zenon-consensus` `tests/consensus_integration.rs` `listener_calling_stop_on_worker_thread_does_not_self_join` | `OBSOLETE`: there is no thread that could wait for itself |
| `zenon-consensus` `tests/consensus_integration.rs` `concurrent_start_and_stop_never_leaks_chain_listeners` | The same calls, without the argument `testing` |

Mutations: `consensus_worker_drops_panic_isolation_b11_7`, `consensus_stop_skips_join` and `consensus_worker_goes_on_with_a_halted_chain` are gone with their code. Each has a counterpart in `pillar_slots.json`.

### 38.4 A Corrected Clock Costs No Slot

This hit a pillar that runs normally, too. The thread of the consensus slept until a slot began, by the monotonic clock. If the system clock was set back meanwhile, the event came too early. The pillar refused it, since the slot had not begun, and nobody sent it again. A few microseconds were enough. The pillar works out the slot from the time that it is now (38.2), so it can't be early any more.

The clock can still go back between that and the start of the slot. That slot counts as begun, so the refusal would have cost it, too. go-zenon-v1 does not look whether a slot has begun (`PillarWorker.ProduceSlot`), only whether it is over. The check and `PillarError::EventHasNotStarted` are gone. A momentum that is up to 10 s in the future is valid.

| Test | Change |
|---|---|
| `zenon-node` `tests/pillar_tests.rs` `a_corrected_clock_costs_no_slot` | New, failed before in both cases. The clock stands 8 µs before the slot when the pillar asks, and goes on then. Or it goes back by this much once the pillar has asked |
| `zenon-node` `tests/pillar_tests.rs` `a_pillar_that_starts_in_its_own_slot_makes_its_momentum` | Its second half is `makes_one_momentum` now, for both tests |
| `zenon-pillar` `manager_gate_test::test_should_process_all_gates` | A slot that has not begun is no longer refused |

Mutations: `slots_that_have_not_begun_are_refused` is new in `pillar_slots.json`.

## 39. go-zenon-v1 Parity: A Panic Stops The Node (`fix/stop-on-panic`)

### 39.1 What A Panic Does

In go-zenon-v1 a panic ends the process with exit code 2, unless something recovers it. Here the runtime and every join catch a panic, and only some of them told the node. So it could go on without its importer, its slots or its peers, and look alive.

Now every panic stops the node, unless it is in a place that recovers. The hook of `log_panics` decides, since it sees a panic before anybody can catch it, in every kind of task. The places that recover say so while they run, with a mark on the thread (`zenon_common::panics`: `recover`, `Recover` for a future, `recover_blocking` for work on another thread). A new task needs nothing for it, and can't be forgotten.

- `znnd` records the panic as the reason, halts the node, writes the line of the log with a backtrace, stops as after any other fatal failure, and ends with 2. Without a node, or if the main thread panics, it ends on the spot. So it does once the node has stopped, up to the last flush of the log, whatever exit code it had by then. The commands of `znnd`, `rollback` too, never have a node.
- `libznn` stops the node. The process of the host goes on, unlike in go-zenon-v1.
- A failure that came before the panic stays the reason.
- Several can panic at once. Only the first one has a backtrace, and waits for its line. `Crash` alone decides which one that is, so it is the one that the last words name. In `libznn` each node has a first one.
- A panic inside the hook ends the process with a signal. Rust gives no way around that.

### 39.2 What Is Recovered

| Here | In go-zenon-v1 |
|---|---|
| The VM on an account-block: `run_vm` in the supervisor, for 3, 4 and 7 of the table in `DEAL_WITH_ERR_LEDGER.md` 2.2 | `runSafe` (three places) and `generateChainedSafe` |
| A method of the RPC, and the threads and caches that work for it | `invokeHandler` |
| The answer over a WebSocket to a call that failed outside of its method | `ws.go` |
| A connection over HTTP | `net/http` |
| The handshakes of noise and multistream, and the two halves of a yamux session | go-libp2p, go-multistream and go-yamux |
| The functions of `libznn`, and what watches its node | `cmd/libznn/controller.go` |

The loop that reads a WebSocket is recovered in neither. A panic of the check of a momentum before its import (`preverify_stage.rs`) ends the node, as there.

The supervisor also recovered a panic in the check of an account-block, in what is read for it, in its hash and signature, in the check or the application of a momentum, in one that the pillar makes, and in the genesis momentum. That came from go-zenon, and go-zenon-v1 has none of it. A node with such a panic did not import the momentum, and looked alive. These end the node now. For a momentum:

- On top of the chain, nothing of the momentum stays, and the chain is not halted. The node stops.
- In a reorg the own branch is gone by then. The chain is halted before the insert lock is free, so nobody goes on with it. It tells the node "panic inside momentum reorg window", as `ReorgManager.applyLocked` does. The panic itself came first and stays the reason.

### 39.3 The Stop After It

The stop after a panic has a limit of 30 s, since it may wait for something that has panicked. After that `znnd` ends with 2, and `libznn` lets go of the node. In `libznn` the limit holds after every failure with which the node can't go on. Any other stop has none, as before.

`TaskGroup` hands a panic back instead of raising it again. Raised again, it ended the stop half way: the store was not closed.

A stop writes what is staged, which a crash in go-zenon-v1 does not. These are whole momentums. A change that a panic has cut off leaves the lock of the staged state poisoned, and the store refuses every write then. It counts as a failed write (`fatal_error`, also after a stop). So the next change of the chain halts it, whatever the panic cut off, a momentum, a batch of the consensus or the chain cache.

The last words of `znnd` wait for the line of the panic, for 2 s at most: a node can stop faster than a backtrace is written. One thread says them, and any other one that would end the process waits for that.

### 39.4 What A Stranger Can Reach

Whoever can make a task panic can stop the node now. All code that reads what a stranger sends was read again: P2P of both kinds, discovery, the messages, the transport of the RPC, all decoders below them, and the checks of account-blocks and momentums.

One panic was within reach, on Windows only. A momentum in a gossip message names its own timestamp, which became a `SystemTime` before any check. Windows has none after the year 30828. Such a time is now the last one that the platform has.

In a release build the arithmetic of integers wraps, as in Go. It panics only in a debug build, so an overflow can't stop a released node.

### 39.5 Left As It Was

- The operator tools (`devnet-keygen`, `genesishash`, `plasma-setvars`) run no node and set no hook. After a panic they end with 101, as any program in Rust, not with 2.
- `Stage4bVerifier::drain_all_ordered` would wait for ever for a worker that has panicked. Only tests make one, no node does.

### 39.6 Tests

| Test | Change |
|---|---|
| `zenon-common` `panics::tests::*` (2) | New. The mark, nested and between the polls of a future |
| `zenon-common` `tests/log_panics.rs` `a_panic_that_nobody_recovers_is_told_first` | New. Each kind of task, recovered or not |
| `zenon-common` `tests/log_panics.rs` (the other tests on panics) | Pass a handler to `log_panics` |
| `zenon-common` `logs::tests::the_log_thread_may_panic` | New. The line that explains it is written nevertheless, also if the log thread ends the process itself, in the last flush. The same goes for the last words of another thread while the hook keeps the log thread |
| `zenon-common` `task::tests::{task_group_preserves_async_panic_across_subsequent_spawns,task_group_preserves_os_thread_panic_across_subsequent_spawns}` | `cancel_and_join_all` and `cancel_and_join_all_blocking` return the panic. They raised it again |
| `zenon-common` `task::tests::{task_group_cancels_and_joins_async_and_os_threads,held_async_handle_retains_panic_across_sibling_spawn_without_double_raise,held_os_thread_handle_retains_panic_across_sibling_spawn_without_double_raise}` | Look at that result as well |
| `zenon-common` `time::tests::a_time_out_of_range_is_as_far_away_as_can_be` | New. With the limit of Windows, on every platform |
| `zenon-store` `batch_committer::tests::a_change_that_panics_half_way_is_never_written` | New, failed before. Everybody who asks hears of it, before the next write, and after the second stop. That a chain is halted by what `fatal_error` says is in `a_failed_write_halts_the_chain_once_and_is_the_cause_from_then_on` (31.1) |
| `zenon-vm` `supervisor::tests::only_a_panic_of_the_vm_is_recovered` | Was `all_7_supervisor_catch_unwind_boundaries_return_vm_run_panic_never_revert`. A panic of the VM is `VmRunPanic` at three boundaries. One before the VM, or at the other four, ends the process. Each runs under the hook, in a process of its own |
| `zenon-protocol` `chain_bridge::tests::a_panic_of_a_momentum_goes_through_the_import` | New, failed before. At each question for a producer, on top of the chain and in a reorg |
| `zenon-node` `protocol_mock_tests::test_insert_chain_far_embedded_patch_reuse_mislabeled_sibling_and_panic` | Was `..._and_panic_recovery`. The panic of the store in the check of a block goes through the import. It was `VmRunPanic` |
| `zenon-node` `pillar_tests::{a_contract_that_failed_gets_its_next_turn,an_update_that_fails_does_not_end_the_run}` (22.3, 22.4) | The contract fails because its block is refused. It was a panic while the state is read, which ends the node now. Assertions unchanged |
| `zenon-protocol` `sidechain_rejection::tests::{validation_failure_classification,c3_anti_poisoning_split_disposition}`, `tests::handler_lifecycle_test::reject_peer_spares_only_what_is_no_fault_of_the_peer` | Without a `VmRunPanic` that is not of an account-block, since there is none any more |
| `zenon-node` `tests/rpc_v1_parity/panics.rs` `calls_that_panic_do_not_end_the_node` | New. HTTP and WebSocket, single and in a batch, each way to run a method |
| `zenon-node` `rpc::server::service::tests::a_handler_is_recovered_before_and_after_its_first_await` | New. Without the mark that both transports set around it |
| `zenon-node` `os_info::tests::a_query_that_panics_does_not_end_the_node` | New |
| `zenon-p2p` `modern::tests::a_panic_in_a_handshake_or_a_session_ends_the_connection` | New |
| `zenon-pillar` `manager_gate_test::an_election_that_fails_is_asked_for_again` (38.2) | The line of a panic comes from the hook now, so the manager writes none |
| `zenon-pillar` `manager_gate_test::the_worker_stops_also_after_a_panic_of_the_scheduler` | New, failed before |
| `zenon-app` `cli::tests::a_panic_in_a_task_ends_a_running_node_with_2` | New. Seven kinds of tasks |
| `zenon-app` `cli::tests::a_panic_ends_the_process_with_2_at_any_time` | New. Before there is a node, in the start, in the stop, in a stop that never ends, after it, on the main thread, in the middle of an import, 16 at once, and two of which the second one is written first. The one that the last words name has the backtrace, and no other one |
| `zenon-app` `cli::tests::a_panic_in_the_last_flush_ends_the_process_with_2` | New, failed before. On the thread of a log, on another one, and on one that the end of the process overtakes, each with an exit code of 0 and of 1 before |
| `zenon-app` `cli::tests::a_failure_while_the_stop_waits_for_rpc_ends_with_2` | Its client is `while_it_stops` now, for this test and the one above |
| `zenon-app` `crash::tests::*` (3) | New. The first failure is the reason, the last words wait for the line, and nobody stops a node that is over |
| `zenon-app` `controller::tests::only_the_stop_after_a_failure_has_a_limit`, `libznn::tests::a_panic_stops_the_node_but_not_its_host` | New. The first panic of each node has a backtrace |
| `zenon-app` `tests/cli_smoke.rs` `znnd_ends_with_2_when_it_panics` | New. The real program, also without a thread for the log |
| `zenon-app` `tests/cli_smoke.rs` `signals_end_a_node_like_go_v1` | Unchanged. It failed once on the CI, since `znnd` said after the stop that it had received the signal. It says so first now, as go-zenon-v1 does (`cmd/znnd` `setupSignalHandler`). `znnd_reports_a_signal_after_the_stop` in `p7.json` is new |

Mutations: `stop_on_panic.json` is new, with 63 entries. Three of them let a task of the real program panic. In `failed_write.json`, `p0b.json`, `p1a.json`, `p4.json`, `p7.json`, `p8.json` and `pillar_slots.json` 21 entries have a new anchor. `slots_a_panic_leaves_no_line` is gone with its line, and `slots_a_panic_of_the_election_ends_the_scheduler` is in its place. In `p4.json` the entries `supervisor_boundary*` put `recover` back: at the four, and at 3, 4 and 7 before the VM. The application of a momentum has one of its own. What the entries of 3, 4 and 7 did before, a wrong error for the panic, `supervisor_vm_panic_is_*` do.

No test outside `zenon-store` gets at the lock of the staged state. So in a copy of the repository `put_consensus_batch` was made to panic after half of a batch: the next momentum halts the chain, and the node is told once.

In a copy of the repository, each of the 59 tasks that a node of a small devnet starts was made to panic in turn, in the real program, with the legacy P2P or the new one. Each time it ended with 2 and named that panic, and the next start went on with the chain.

The same goes for a panic in the check of an account-block (one that a peer sends, or one of a momentum), in the check and the application of a momentum, in a momentum that the pillar makes, and in the genesis momentum. With a panic inside the VM the node goes on: it leaves that momentum alone, and quarantines the peer.

## 40. A Faster First Sync With Less Memory (`fix/sync-speed-and-memory`)

### 40.1 A Sync Does Not Fill The Log

At the level info the node wrote a line for each momentum that it imported, one for each batch and election, and one for each request to a peer. In a sync that is 210 bytes per momentum, about 3 GB for the main network. go-zenon-v1 writes none of them, at no level. They are debug lines now. Still at the level info, without a counterpart there: "momentum inserted", for each momentum once the node is in sync and for every 50th before, and what the contracts say about pillars and donations.

| Test | Change |
|---|---|
| `zenon-node` `tests/protocol_mock_tests.rs` `an_import_writes_nothing_per_momentum_to_the_info_log` | New, failed before |
| `zenon-chain` `chain_cache::tests::chain_cache_verify_aligned_and_update_logs_210_heights` | Its 210 lines have the level debug |

Mutations: `sync_speed.json` is new. Its first entry is `sync_logs_each_momentum_as_info`.

### 40.2 The Delegations Of Two Epochs, Not Of Seven

The election manager kept the delegations with all backers at the last 2,016 proof momentums, each as a hash map of 512-bit amounts for each pillar. With 100 pillars and 10,000 delegators that is 1.42 MB for one, 2.9 GB in all. go-zenon-v1 keeps the averages of four finished epochs, as we do, and nothing per tick: it walks down the chain for each epoch.

Who asks for them is the election of the tick, once, and the update of the rewards about an hour after an epoch has ended, for the 288 ticks of that epoch. So 576 are kept (two epochs, for an update that comes up to a day late). A pillar has a sorted list of its backers with 256-bit balances, and shares it with the entry made before if nothing has changed for it (`ProofDelegations`). An epoch that is no longer in memory comes out of one walk, as before, and is the same.

Measured with 100 pillars and 20 changes of a balance per tick:

| Delegators | One entry before | One entry now | All before | All now | Adding up an epoch |
|---|---|---|---|---|---|
| 10,000 | 1.42 MB | 124 KB | 2.9 GB | 71 MB | 67 ms, now 15 ms |
| 3,400 | 589 KB | 54 KB | 1.2 GB | 31 MB | 25 ms, now 7 ms |

| Test | Change |
|---|---|
| `zenon-consensus` `proof_delegations::tests::prop_kept_delegations_are_those_that_came` | New. Against the details that came in, and `PillarDelegationDetail::merge` |
| `zenon-consensus` `tests/consensus_integration.rs` `the_delegations_of_the_last_two_epochs_are_kept` | New. An epoch out of memory, partly out of a walk and all out of a walk is the same |
| `zenon-consensus` `election::tests::delegations_are_kept_for_an_election_that_was_stored_before` | Reads the new cache |
| `zenon-consensus` `proof_delegations::tests::balances_that_do_not_fit_are_an_error` | New. A balance that no store can hold is an error, not a panic |

Mutations: six new ones in `sync_speed.json`; two of `store_views.json` follow the code.

### 40.3 Four Bytes Per Momentum In The Timestamp Index

The index of the timestamps holds the whole chain in memory, as in go-zenon-v1, with eight bytes for each momentum there and here: 114 MiB at height 14.9 million. A page of 65,536 momentums has its first timestamp now and the seconds since then in 32 bits, so it is 57 MiB. A page that spans more than 136 years is refused; the timestamps of a chain rise and end with the present, so there is none.

| Test | Change |
|---|---|
| `zenon-chain` `indexes::time_index::tests::a_momentum_takes_four_bytes` | New |
| Those that give the index a later time for a momentum than it has: `zenon-protocol` `chain_bridge::tests::insert_chain_calls_fatal_when_add_momentum_returns_canonical_state_uncertain`, `insert_chain_calls_fatal_when_side_chain_restore_fails`, `insert_chain_halts_admission_before_fatal_on_canonical_state_uncertain`, `insert_chain_writes_nothing_after_canonical_state_uncertain`, `tests::handler_lifecycle_test::broadcaster_create_momentum_calls_fatal_on_canonical_state_uncertain`; `zenon-node` `tests/protocol_mock_tests.rs` `under_dynamic_plasma_the_pool_is_no_reader_of_the_chain` | It is in 2106, was the largest number of 64 bits |

Mutations: `time_index_pages_count_from_1970` and `time_index_cuts_off_gaps_it_cannot_hold` in `sync_speed.json`.

### 40.4 A Longer Download Window

These values differ from go-zenon-v1 on purpose. Nothing on the wire does, and no peer is asked for more at once than before: four requests of 128 momentums at most.

| | go-zenon-v1 | Here |
|---|---|---|
| Momentums cached ahead of the importer | 4,096 | 32,768 |
| Cached momentums above which only the first 512 positions are fetched | 2,048 | 16,384 |
| Hashes queued ahead of the importer | 8,192 | 8,192, and up to 65,536 as momentums arrive |
| Hash windows in flight at the origin | 4 | 4, and up to 16 while it answers within a second |
| Memory for cached momentums | 64 MiB | 64 MiB |

The reason: one peer that hangs stops a window of 4,096 momentums within half a second, and it took three seconds until another peer was asked. On the main network (2026-12-28, sixteen peers) a node with the values on the left had 92,000 momentums after a minute, and with those on the right 296,000. The whole chain took 1,756 s, 8,493 momentums a second; go-zenon-v1 needed 3,813 s on the same machine and network.

What a longer window needs besides:

- **A second request for the same momentums.** It went out after 3 s. It goes out now as soon as a peer that is not slow would have answered (four times the fastest peer, 400 ms at least), for the next 16,384 positions, and later than after 3 s when even the fastest peer needs more than 1.5 s. One request in eight may be a second one, so that a slow line does not get everything twice. The slow peer is left out of the second request, so there is none unless another peer has a head that is high enough and is neither passed over nor quarantined, and it holds nothing besides what the slow peer has. What was imported in the meantime is not in it. An origin that has not proved itself yet is the only peer that is asked, so there is no second request then; go-zenon-v1 sends it to the origin again.
- **Room for what is in flight.** The bytes of the cache are given out when a momentum is asked for, not when it is there: as many as the last ones took on average, or what it takes when it was turned away before. So a momentum is not fetched, dropped for want of room and fetched again. The next momentum to import is always asked for.
- **No walk over the queue.** A session keeps the heights that can be asked for (`Window::wanted`), and the cache keeps its heights in order. A turn with 65,536 queued and 16,256 cached costs 10 µs; it was 620 µs with the walk.

What a session costs its origin: 16 windows of 513 look-ups and 4 requests of 129 are 8,724 at most, about one second at the 8,192 a second that go-zenon-v1 lets a peer have, far from its longest wait of 4 s and further from its limit of debt. Every hash comes from the origin, so one go-zenon-v1 node as the origin allows about 8,000 momentums a second. An origin that lists invented hashes makes a session hold 8,192 of them and twice what is in flight, before 8,192. Until it proved the start of its list it is asked for one window, as before. How long a node counts as syncing depends on none of this.

Simulated in real time, with an importer of 12,000 a second and momentums of 600 bytes on the wire. Momentums a second, and how many were asked for per momentum imported:

| Peers | Before | Now |
|---|---|---|
| 16, 60 to 300 ms away, 8 with 1.5 MB/s, 5 with 400 KB/s, 3 with 60 KB/s, each hangs for 3 to 8 s now and then | 3,400 to 7,500 | 7,300 to 9,700, 1.10 |
| The same, four of them die | 750 to 2,800 | 7,100 to 9,600, 1.10 |
| 16, 500 to 800 ms away | 2,600 to 3,400 | 5,900 to 7,400, 1.06 |
| One with 400 KB/s | 601 to 633, 1.02 | 595 to 633, 1.02 |
| One with 100 KB/s | 134 to 153, 1.09 | 128 to 160, 1.09 |
| 16 behind one line of 300 KB/s | 256 to 339, 1.62 | 409 to 473, 1.19 |
| Two that send 100 momentums a second each | 137, 1.43 | 166, 1.19 |

| Test | Change |
|---|---|
| `zenon-protocol` `downloader::tests::window_test`, nine tests | New: when a request is late, the bound on second ones, room for what is in flight, the hash windows, an origin with the budget of go-zenon-v1, slow lines, a full window behind a silent peer, invented hashes |
| `window_test::imported_momentums_are_not_offered`, `imported_momentums_are_not_asked_for_again`, `nothing_is_offered_to_nobody`, `second_request_holds_only_what_is_offered` | New after the review, failed before |
| `window_test::late_request_of_the_origin_goes_to_another_peer`, `late_empty_reply_does_not_ask_the_origin_again` | New after the second review, failed before: the second request for what the origin was slow with went to the origin again, or to nobody, when the momentums behind it could only come from there |
| `window_test::nothing_is_offered_before_the_origin_has_proved_itself` | New after the third review, failed before. The other tests of late requests have an origin that has proved itself |
| `downloader::tests::cache_test::cache_without_room_asks_for_nothing` | New |
| `cache_test::head_of_line_request_ends_with_the_head_of_the_line` | The cache is full by count, 16,384 behind the head of the line; when it is full by bytes nothing is asked for now, see the new test |
| `cache_test::deferred_momentum_is_requested_once_it_is_next` | The two behind a momentum that has no room are not asked for either: they would have to give way to it |
| `cache_test::count_limit_evicts_the_highest_first` | Same checks; sorts the heights after the cache is full, not after each of 32,768 |
| `cache_test::bytes_stay_exact` and all with its `check` | Also compare the ordered heights of the cache and `wanted` with what they are taken from. Nothing but queued hashes is on its way, on offer or to be asked of the origin, and what is on offer is on its way from the slow peer. Nothing is to be asked of the origin while it is on its way |
| `session_test::slow_request_is_hedged_with_another_peer` | Between 400 ms and 3 s, was 3 s to 9 s |

Mutations: 23 new ones in `sync_speed.json`, `downloader_*`.

### 40.5 A State Cache That Keeps To Its Budget

`HotStateCache` had a budget of 512 MiB, counted 64 bytes for an entry besides key and value, and took 850 MB. Its default is 32 MiB now and the one of the page cache of `redb` 160 MiB (was 256), both as in go-zenon-v1 (`DefaultNodeHotCacheBytes`, `DefaultNodeSharedCacheBytes`), on every host: `StoreConfig::for_system_ram` is gone.

- **The budget covers everything.** A shard allocates its slots at once (`LruMap::with_all_slots`), with an index that never grows, and the rest of its budget is for keys and values with what the allocator adds. There are 16.7 million slots at most, so the largest `HotCacheBytes` does no harm.
- **It holds only what `redb` holds.** Every momentum of a flush went into it as well, and write-once keys that the prefetch had read. Both are read from their files, which the operating system caches.
- **A read that misses fills it.** Before, only what was written got in, or what the prefetch guessed. What is read for every momentum and never written was never in after a restart. The prefetch needs no rule of its own now: it reads.

Measured with the real momentums from 13,000,000 to 13,300,000, imported from a file into a copy of a store that no page cache knew (Apple M-series, no network, no flush to the disk):

| State cache | Page cache | Momentums a second | CPU time | Most memory of the process |
|---|---|---|---|---|
| 512 MiB, before | 256 MiB | 5,293 | 111 s | 1,537 MiB |
| 512 MiB | 256 MiB | 8,226 | 92 s | 1,022 MiB |
| 128 MiB | 256 MiB | 8,065 | 92 s | 871 MiB |
| 16 MiB | 256 MiB | 8,101 | 86 s | 752 MiB |
| none | 256 MiB | 7,843 | 87 s | 728 MiB |
| 32 MiB | 256 MiB | 7,592 | 88 s | 765 MiB |
| 32 MiB | 160 MiB | 7,418 | 90 s | 586 MiB |
| 32 MiB | 128 MiB | 7,343 | 91 s | 523 MiB |
| 32 MiB | 64 MiB | 7,045 | 93 s | 465 MiB |

A node at the tip, with eight threads that read 477,000 state keys without a break, the frequent ones far more often than others: 7.6 to 9.5 µs for a read with 32 and 160 MiB, 6.7 to 7.5 µs with 512 and 256 MiB. An RPC call takes many times that.

| Test | Change |
|---|---|
| `zenon-common` `lru::tests::all_slots_are_allocated_at_once` | New |
| `zenon-store` `hot_cache::tests::budget_covers_slots_and_payload`, `slots_have_a_limit` | New |
| `hot_cache::tests::oversize_commit_evicts_stale_resident_entry`, `budget_eviction_and_zero_capacity_mode`, `prop_c1_hot_cache_matches_reference_model` | Budgets that have room for slots; compare what the cache says it takes with what it holds, after every step |
| `batch_committer::tests::a_view_caches_what_it_reads` | New |
| `batch_committer::tests::momentums_are_read_past_the_hot_cache_also_over_a_pop_to` | Was `hot_cache_serves_committed_momentums_and_invalidates_on_pop_to`. The same reads over the rollback have the same answers, and neither a momentum nor a write-once key is in the cache |
| `batch_committer::tests::locked_tip_scale_default_store_and_flush_config` | The new defaults |
| `zenon-protocol` `pipeline::tests::stage3_prefetch_pool_and_c1_mvcc_tx_id_coherence` | Looks into the cache instead of counting fills: the mutable keys are in it, the write-once keys are not, and what is there is not put in again |
| `zenon-node` `node::config::tests::cache_sizes_reach_the_store` | The defaults are those of the store |

Mutations: eleven new ones in `sync_speed.json`; `node_hot_cache_is_capped_by_a_configured_shared_cache_only` and `node_hot_cache_is_larger_than_the_shared_one` follow the code.

### 40.6 A Merge Of Write-Once Files That Does Not Repeat Itself

`WriteOnceStore` merges four neighbours of about the same size, or two small ones, and had twelve files at most (40.7 changes that). When there were thirteen and no such neighbours, it merged the two neighbours with the fewest entries together. After some millions of momentums those are the new batch and the newest file, each time, so every batch wrote the newest file again. In a replay of the main network that was 155 to 200 MB for each batch above height 12.4 million, and the import waited for it: 700 to 4,400 momentums a second there. A node at the tip has a batch for each momentum. The one of the full sync on 2026-12-28 had 13 MB in its newest file, which is more than 100 GB of writes a day.

It merges the neighbours now, any number of them, of which the largest part moves out of smaller files. The files keep their format, and a store that is stuck like this gets out of it with the first merge.

The same 154,000 momentums, from the same store at height 13,066,113 with twelve such files:

| | Before | Now |
|---|---|---|
| Time | 121 s | 40 s, 20 of them for the first merge |
| CPU time | 134 s | 87 s |
| Written to the disk | 9,494 MiB | 1,810 MiB |
| Most memory of the process | 771 MiB | 506 MiB |

By plan only, entries written for one that comes in:

| | Before | Now |
|---|---|---|
| As many as the main network has, in batches of 500 to 11,499 | 16 | 6 |
| 5,000,000 more in batches of 5,000, from the files at height 12.7 million | 43 | 13 |
| One day at the tip, 5 entries for each momentum | 40,943 | 223 |
| 30 days at the tip | not measured | 47 |

The whole main network up to height 14,915,724, imported from a file with everything of this section, without a network and without flushes to the disk. Before is the old rule with the rest as it is now. The computer had other work as well, so differences below 8 million mean nothing.

| Heights, millions | Before | Now |
|---|---|---|
| 8 to 10 | 9,500 momentums a second | 12,600 |
| 10 to 11 | 5,800 | 12,400 |
| 11 to 12 | 4,500 | 7,900 |
| 12 to 13 | 2,600 | 11,600 |
| 13 to 14 | 1,500 | 12,500 |
| 14 to the tip | not run | 11,000 |

That took 1,459 s. At the tip 547 MiB were in use; the most was a footprint of 909 MiB and an RSS of 1,118 MiB, in which macOS counts freed pages. In Linux with glibc and four cores it took 1,745 s, with an RSS of 929 MiB at most, during the merge of nearly all files at height 12 million, and 760 MiB at the tip.

| Test | Change |
|---|---|
| `zenon-store` `write_once::tests::a_batch_does_not_rewrite_a_large_run_each_time` | New, failed before. See 40.7 |
| `write_once::tests::n32_prepare_commit_binds_max_runs_cap_end_to_end` | Same checks; its comment says what is merged now |

Mutations: `write_once_cap_merges_the_smallest_neighbours` (the old rule) and `write_once_cap_merges_two_runs_only` in `sync_speed.json`.

### 40.7 Large Write-Once Files Are Merged Beside The Commits

A commit merged whatever was due, however large. Until it ended, the next momentum waited with the locks of the chain held: a merge of nearly all files (3.4 GB) took 25 s, and a pillar whose slot began then missed it. Imports, transactions from the RPC, a rollback and a stop waited as well. `dev` has the same construction, four neighbours of about the same size are merged in the commit there too, however large. By plan it does not get that far at the tip: it writes its newest large file again with each commit, 180 to 260 GB a day.

Now a commit merges what it brings with small files only, 8 MiB of them at most. The thread `zenon-store-merger` does the rest, one merge at a time. Commits put new files in front of those that are being merged, so their place stays, and the next commit puts the new file there, in the same manifest as its own changes and in the same transaction of the database.

- **A rollback** is a commit like any other: it puts deletions in front. A merge under way goes on, and what it finds deleted in its own files it drops only if there is no older file.
- **A stop** ends the merge, which looks every 4,096 entries whether it should go on, those that it leaves out included. The pillar tells it first, before it waits for its slot.
- **A crash** leaves the files of the last manifest. What a merge has left goes away when the store opens, as before.
- **A merge that fails**, for want of space for example, costs the chain nothing: its file is deleted, one warning is logged, and the next try comes after a minute, then after two, up to a day. While the last space is taken, for the part of a second until the file is deleted, a commit can fail for want of space too, and that stops the node as always.
- **The limit** is 32 files. A commit that would leave more waits for a merge, and does it itself if there is none; then a failure of the merge is one of the commit. By plan this does not happen in a sync (19 files at most), nor in a year at the tip with merges a hundred times slower than measured (17 at most).
- **The old files** are deleted by that thread, once nobody reads them. That takes 30 to 120 ms for 3 GB.
- **An older version** opens a store with more than 12 files and loses nothing: checked with `dev` (8f2e27f8) and 20 files, reads, a commit, a rollback and back to this version. Its first commit merges them.

| Written at the tip by plan, 43,200 entries or 4.4 MB a day | In the commit | In all |
|---|---|---|
| `dev` | 13 to 20 MB each | 180 to 260 GB a day |
| 40.6, everything in the commit | up to 3.3 GB | 0.21 GB a day in the first 30 days |
| Now | 8 MiB and what it brings | 0.21 GB a day in the first 30 days, 0.09 over a year |

Which neighbours get merged is decided as in 40.6. Narrower choices write as much or more: two neighbours only 0.14 GB a day over a year, and from ten files on instead of twelve also more.

Measured on the Mac of 40.6, with the chain of the main network:

| | 40.6 | Now |
|---|---|---|
| A commit that merges as much as it may (8 MiB), with 26,000 entries of its own | up to 25 s, whatever was due | up to 61 ms |
| At the tip, one momentum at a time, each stored before the next: the wait for the store | 20 ms, or the whole merge | 20 ms, 57 at most in 5,100 beside a merge of 32 million entries, 52 without one |
| The same, `stage_momentum` with the import | | 0.1 ms, 15 at most |
| A stop in the middle of that merge, with 1.8 GB written | the whole merge | 29 ms |
| The whole chain from a file, macOS | 1,459 s, 21 of them without a momentum at height 11.78 million | 1,344 s, 8,960 momentums in the slowest ten seconds |
| Its memory: most footprint, most RSS | 909 and 1,118 MiB | 756 and 1,207 MiB, 550 of them freed pages |
| The whole chain in Linux with four cores | 1,745 s, 929 MiB RSS at most | 1,836 s, 792 MiB |

The merge of 32 million entries takes 21 s, and 55 s while commits sync the disk all the time. When something else wrote much to the same disk, a virtual machine with a sync of its own, single commits took up to 1.7 s, 0.7 and 0.5 s in other runs. All imports ran beside other work, so 100 s more or less mean nothing.

Reads with more files, 3.2 million entries in all: an entry that is there takes 9.5 µs with 12 files and 10.0 µs with 32, one that is not there 0.5 and 1.3 µs, the first entry of a range 137 and 358 µs. At the tip there are about ten on average.

A merge makes the index of its file with the right size at once. It grew by copies before, and on macOS the memory of those stayed with the process as freed pages.

What else a commit does was looked at for work that grows with the store. `HeightLog` appends to its last segment and to the index of the heights, and the cache of the chain removes one height for each that it gets. The database writes the pages on the way to the changed rows, so it grows with the depth of its tree only; with 6.3 GB at the tip a whole commit takes the 20 ms above. What does grow with the chain is a start: it reads all of `history` for the timestamps, 40 to 60 s with a cold cache.

| Test | Change |
|---|---|
| `zenon-store` `write_once::merge_test`, 18 tests | New: commits, crashes, failures, stops and the limit with a merge under way that is held, random ones against a plain map, and the plans above with the real functions |
| `batch_committer::tests::a_merge_holds_nobody_up` | New: import, drain, rollback and stop of the whole store with a merge that is held |
| `zenon-node` `tests/pillar_tests.rs` `a_merge_in_the_store_costs_no_slot` | New: the momentum is made, stored and sent in its slot, another node imports it, also in the place of one that is being merged, and stops |
| `zenon-node` `zenon::zenon::tests::a_stop_ends_the_merges_of_the_store_first` | New |
| `zenon-chain` `momentum_pool::tests::a_stop_ends_the_merge_that_the_holder_of_the_store_waits_for` | New, failed before |
| `write_once::tests::a_batch_does_not_rewrite_a_large_run_each_time`, `write_amplification` (40.6) | Gone. `merge_test::at_the_tip_no_commit_waits` and `a_sync_does_not_write_its_entries_too_often` check the same, with merges that take time |
| `write_once::tests::b1_live_tip_stress_enforces_max_runs_cap_and_log_write_amp`, `batch_committer::tests::b1_versioned_store_600_single_flushes_enforces_max_runs_cap` | At most 12 files, as before; the constant for that is `WRITE_ONCE_USUAL_RUNS` now |
| `write_once::tests::n32_prepare_commit_binds_max_runs_cap_end_to_end` | Fills the store with 32 files, which is the limit now |
| `tests/offline.rs` `a_compacted_store_is_smaller_and_says_the_same` | 2,300 momentums instead of 2,000, and the store merges nothing beside: otherwise it had done already what the test wants to see |

Mutations: 25 new ones in `sync_speed.json`; those of `p1c.json` and `p2a.json` follow the code.

## 41. The Message For The Data Directory Of Another Node (`docs/go-zenon-v1-reference`)

`go-zenon-v1` has the same default data directory as `znnd`. Its Pebble files were refused before, too, but the message said that they were LevelDB files of go-zenon.

| Test in `zenon-node` `zenon::legacy_db::tests` | Verdict | Reason |
|---|---|---|
| `a_data_dir_of_go_zenon_v1_is_refused` | New | The names of the files are those that `go-zenon-v1` `5bc3368` leaves after a sync |
| `test_go_leveldb_data_dir_rejected_before_any_fjall_file_is_written`, `test_v1_fjall_data_dir_rejected_before_any_store_file_is_written`, `test_mixed_dir_warns_and_continues` | Changed | The new words: files of a Go node, files of zenon-rs v1, and all three nodes in the sentence about what cannot be read |

## 42. go-zenon-v1 Parity: Momentums That Are Passed On (`fix/gossip-relay-attribution`)

Follows go-zenon-v1 PR #239 (`0839de28`). `go-zenon` up to v0.0.10 forwards a momentum before it looks at more than the parent. We quarantined whoever sent an invalid one, so a single invalid momentum could cost a node its connections to all honest nodes of `go-zenon`, for an hour. And we took the sender for a holder of the momentum, so one that nobody holds kept a pillar from producing until its sync had come to nothing.

### 42.1 What Changed

- A momentum that a peer passed on is held against nobody. If it is wrong, its hash is remembered as before, provided that the hash decides it. A peer that was asked for the momentum answers for it as before.
- Such a message raises the known head of the peer to the parent of the momentum. `SyncInfo` and the pillar count known heads only.
- Hash, signature, prices outside the hash, the list of account blocks, the time of the parent and the elected producer are checked before the blocks themselves are verified or executed. More than a minute ahead of the clock, not even the producer is looked up.
- At most 16 of a peer wait in the queue. A copy that was passed on neither ends the request for an announced momentum with the same hash nor keeps its answer out of the queue.
- If the node was left without the momentum, a session may ask the peer for it, once the node has what the peer is known to hold. "I have nothing there" is no offence then. The peer is asked twice at most, with a pause of a second and ten times the time that its answer took.
- A momentum ahead of the clock that the elected producer signed is held against nobody, however it came. In a session, its server is passed over for 30 s.
- For this, the producer is looked up at whatever time a momentum claims, also at one that `SystemTime` can't say. `ElectionManager::slot_producer_at` counts in seconds of 64 bits that saturate, as `election.Ticker` does. Through `SystemTime` the lookup would fail from about the year 292 billion on. A failure is held against nobody, so any peer could then keep a node in a sync that never ends.
- A copy of a momentum that the node has by the time of the import does not count as imported (`ErrBatchAlreadyCanonical`). Nobody looks at such a copy, and we passed it on to our peers, even if its signature had been altered. go-zenon-v1 did not do that before PR #239 either.

A peer may pass on as many wrong momentums as it likes now, so there is no line at the level info for them. Two were left after `fix/gossip-relay-attribution` and are debug lines since `fix/msrv-and-relay-log`: that a momentum is about to be imported, before anything of it was checked, and that one was refused before. go-zenon-v1 has neither. One that `check_relayed` refuses gets no such line either, even if the elected producer signed it, for example with the time of its parent. One that passes, so that the elected producer did sign it, can still cause one when the import refuses it: `momentum refused before execution`, for each copy unless the bridge remembers the hash as refused (`decided_by_hash`).

The head can move between the check and the insert lock. If it moves to the parent of the momentum, that is checked under the lock. If it moves away from the parent, the import finds out that the momentum does not fit. That also holds if the parent is gone when the producer is looked up, which reads the chain anew.

### 42.2 Bend

Four new laws of `sync_reorg`, with 14 mutants. No law was changed.

| Law | |
|---|---|
| 21, `momentum_ahead_of_the_clock_blames_only_a_forger` | Signed by the elected producer: nobody pays and nothing is remembered. Forged: its server pays. The node can't tell who is elected: nobody pays |
| 22, `nobody_answers_for_a_relayed_momentum` | Whatever is wrong with it. Its hash is remembered as if it had been served |
| 23, `relayed_momentum_advertises_its_parent_only` | The node is behind the peer only up to the parent |
| 24, `relayed_momentum_is_sought_only_if_left_out` | A session has it as its goal only if the node was left without it, and it follows on what the peer holds |

`bend_sync_reorg_s6_relayed_momentums` is new. It compares the model with a real `ProtocolManager`, `Fetcher` and `ChainBridgeImpl` at one end of a pipe, for six faults, each on request and passed on, and with a real `Peer` and `Downloader` for 328 sequences of messages, seen from eight local heights.

### 42.3 Tests

| Test in `zenon-protocol` | Change |
|---|---|
| `chain_bridge::tests::relay_network::*` (10) | New. `internal/protocol/gossip_relay_test.go`, the part with a network: a node with a real chain between peers, in the time of the runtime. `an_early_momentum_does_not_hide_one_on_another_fork` and `only_a_relayed_momentum_has_its_producer_checked_first` are our own |
| `chain_bridge::tests::relayed_momentum::*` (12) | New. The same file, the part about the import; `a_side_chain_with_an_early_tail_keeps_what_is_due` and `an_extension_keeps_what_came_before_the_failure` are what PR #239 changed in `reorg_a4_c34_test.go`. `a_copy_of_a_momentum_that_is_there_is_not_imported`, `the_parent_of_a_relayed_momentum_may_go_while_it_is_checked` and `no_timestamp_is_so_far_ahead_that_it_excuses_a_stranger`, which has the real elections, are our own. The crate has the feature `test-hooks` of `zenon-chain` for its tests now. `a_relayed_momentum_that_is_refused_is_not_in_the_info_log` came with the debug lines of 42.1 and failed before |
| `downloader::tests::relay_test::*` (8) | New. The part about sessions; `a_rejected_relay_does_not_end_the_session_quietly` is our own |
| `fetcher::relay_tests::*` (4) | New. The part about the queue; `a_gossiped_momentum_that_fails_is_not_in_the_info_log` came with the debug lines of 42.1 and failed before |
| `peer::tests::passing_on_a_momentum_moves_the_head_to_its_parent` | New. `TestProtocolPeerSetRelayed` |
| `chain_bridge::tests::what_the_hash_does_not_decide_is_not_remembered` | The honest momentum that is ahead of the clock is held against nobody. It quarantined its sender |
| `tests::handler_lifecycle_test::fetcher_verdict_quarantines_the_deliverer` | Only the peer that was asked is quarantined. The one that passed the same momentum on was before, and is kept now |
| `tests::announce_test::announcement_does_not_move_the_advertised_head` | A momentum that is passed on moves the head to its parent. It moved the head to itself |
| `fetcher::tests::import_outcome_is_reported` | A failure is told as that of the peer that was asked, or as that of a relay |
| `fetcher::tests::{queue_is_bounded,momentum_being_imported_is_not_queued_again}`, 6 of `fetcher::notify_tests`, 3 of `fetcher::retry_tests`, `fetcher::send_tests::announces_expire_between_import_batches`, `fetcher::stop_tests::stop_waits_for_an_import_that_fails` | The momentums come as the answer to a request. As passed on ones they would have the limit per peer and not end the fetch. Assertions unchanged |
| `tests/bend_sync_reorg.rs` `bend_sync_reorg_s3_uncommitted_body_vm_run_panic_and_ttl_sets` | One case more |

| Test in `zenon-consensus` `tests/consensus_integration.rs` | Change |
|---|---|
| `a_slot_has_its_producer_however_far_ahead_it_is` | New. The elected producer, a stranger and the seconds between two slots, up to the last second of 64 bits |
| `the_producer_of_a_slot_is_the_one_of_the_schedule` | New. Each slot of eight ticks, against `election_by_tick_at` |
| `extreme_ticks_and_untrusted_timestamps_do_not_panic` | Was `…_return_error_without_panicking`. The two momentums lie between slots, so nobody is elected for them, as in go-zenon-v1. The test wanted an error of the lookup |

Mutations: `gossip_relay.json` is new, with 60 entries, seven of them against the comparison with the model. One of `gossip.json` and one of `p3.json` have a new anchor.

### 42.4 The Hostile Peer Of The Mixed Network

The Go side of `mixed_testnet_fuzzer` is built from `0839de28` now. Phase 6 has 187 attacks, 16 more:

- A wrong momentum in a `NewBlock` must not cost the peer its session. It has to be refused for the same reason as by `go-zenon-v1`, and the node has to ask the peer for another one of this height. Two of these attacks go on: the peer has no other one, and is asked for it twice, or it sends the same one again when it is asked, and is dropped.
- A momentum that is early and right costs nobody the session on all three ways. The log has to show that the node looked at it each time, and that a sync ended for it. The same one of another pillar costs the session, if the peer was asked for it, and so does one with a timestamp past the year 292 billion.
- One that was refused before is sent again both as a `NewBlock` and on request. The momentum with a block and two faults, the only one that the two kinds of nodes may refuse for different reasons, is one that is asked for now.
- `go1` and `rs1` log at the level `debug`: at any other one neither says why it did not import a momentum that was passed on.

### 42.5 The Execution Comparison

`tools/go-oracle/execdiff` compares with `0839de28` now. With the older reference, 31 of the 578 chains came to a batch with an early momentum of the elected producer, for which it still blames a peer. Now both nodes refuse it and blame nobody. In the five files of `testdata/execution_chains/` only the reference has changed. `selftest.py` has two new expectations: `batch-from-the-future` is refused by Go and not held against a peer, and `batch-refused-otherwise` alters the third refused batch, because the first two are early ones now. Each run of `-mode sync` ends with momentums whose timestamp no clock will ever show, by every pillar. Both nodes excuse the elected one and blame the server of any other, and a change to the Go code (`distant-slot-has-no-producer`) is found by it. The vectors of `tools/go-oracle` are still those of `5bc3368`. Made with `0839de28`, all 14 files are the same but for the name of the commit.

## 43. A Fast Start (`fix/slow-start`)

A node at the height 14,921,925 of the main network took 164 to 171 s from its start to its first answer. go-zenon-v1 takes 8.4 to 8.8 s. It is 0.5 s now, on the same Mac, also after a `kill -9`.

The first start with a data directory of an earlier version still takes as long as before, once.

### 43.1 The Database Needs No Repair

`redb` marks its file as open. If it finds the mark at a start, it verifies the checksums of the whole file and looks for the pages in use, 125 s of the 169 s. The mark goes when the `Database` is closed or dropped, and a node that stopped did neither: its process ended while the engine was still there. So every start was one after a crash.

- `VersionedStore::stop` closes the engine after the last commit (`StateBackend::close`). That also gives the free space at the end of `state.db` back, 8.0 GiB became 6.2 GiB. If it fails, the stop fails with that error, unless there is an earlier one.
- Every commit stores the pages in use (`set_quick_repair`), which `redb` then trusts after a crash. Measured with 100 commits like those at the tip on that database: 1,252 KiB written per commit instead of 171, and 8.9 ms instead of 4.1 ms. At one momentum in 10 s that is 9 GB a day. A rollback of 10,000 momentums took 42.0 and 42.8 s, before 41.9 s.

| Test in `zenon-store` | Change |
|---|---|
| `engine::redb_engine::tests::a_start_after_a_crash_repairs_nothing` | New. Copies the file of an open engine after each commit, and opens it with a repair that is refused |
| `engine::redb_engine::tests::a_closed_engine_has_let_go_of_the_file` | New |
| `batch_committer::tests::stop_closes_the_backend_after_the_last_commit` | New |

Mutations: `fast_start.json` is new, with five entries.

### 43.2 The Timestamps Come From A File

The other 44 s of the start were one read of the whole history, 17 GiB, for the timestamps in the `TimestampIndex`. Its full pages are in `nom/history/timestamps.dat` now, 60 MiB. A start reads that file, one momentum per page, and the momentums after the last full page.

- A page is written when it gets full, in a sync, at the tip and at a start that did not find it. That is once in 65,536 momentums, so nothing is written when the node stops.
- A page has the hash of the momentum that it ends with. It counts only if the chain has this momentum at that height. The hash of a momentum covers its timestamp and the hash of the one before, so then all of the page is of this chain. After a rollback, or a crash while a page was written, the page is made again from the history. So the file is not synced, and a node without it works as before.
- The answers of `ledger.getMomentumBeforeTime` for 4,916 times are those of the node before the change: the ends of all 227 pages, 4,000 random times, and those before the first momentum and after the last.

| Test in `zenon-chain` | Change |
|---|---|
| `indexes::time_index::tests::a_start_reads_only_what_the_file_does_not_have` | New. Counts the momentums that a start reads |
| `indexes::time_index::tests::a_page_that_is_damaged_or_of_another_branch_is_made_again` | New |
| `momentum_pool::tests::full_pages_of_timestamps_are_kept_beside_the_history` | New |
| `chain::tests::a_database_that_can_not_be_closed_does_not_halt_the_chain` | New, for 43.1 |

Mutations: nine more in `fast_start.json`.
