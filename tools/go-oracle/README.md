# `go-oracle` — Differential Conformance Test Vector Generator

`tools/go-oracle` is a standalone Go CLI that imports and executes the real `github.com/zenon-network/go-zenon` packages from a pinned `go-zenon/dev` checkout/snapshot (`175f30560fa7347880f0c98cabb1ad27ba849f06`) to generate deterministic, language-independent golden test vectors under `testdata/vectors/`.

Every byte, hash, protobuf/RLP payload, `Patch.Dump()`, election schedule, ABI encoding, PoW threshold, genesis checksum, and VM state transition in `testdata/vectors/` is produced directly by executing `go-zenon/dev` — never hand-fabricated.

## Regenerating Vectors

Prerequisites:
- Go `>= 1.26` (tested with `/opt/homebrew/bin/go` `go1.27.1`).
- A local read-only checkout or snapshot of `github.com/zenon-network/go-zenon` at commit `175f30560fa7347880f0c98cabb1ad27ba849f06`.

`tools/go-oracle/go.mod` contains **no hardcoded machine-local `replace` paths**. Use `./run.sh`, which verifies the exact upstream commit (`.upstream-dev-commit` or `git rev-parse HEAD`) and creates a temporary `GOWORK` workspace file without modifying `go.mod`, `go.sum`, or the snapshot (and works offline with `GOPROXY=off`):

```bash
cd tools/go-oracle

# Generate all golden vector files into ../../testdata/vectors
GO_ZENON_DIR=/path/to/go-zenon-dev ./run.sh

# Static verification (go vet ./...)
GO_ZENON_DIR=/path/to/go-zenon-dev ./run.sh --vet

# Run Bend plasma/rewards scenarios + all 8 real `go run -overlay` fault injections
GO_ZENON_DIR=/path/to/go-zenon-dev ./run.sh --verify-faults

# Byte-for-byte reproducibility verification (2 independent runs + diff vs testdata/vectors)
GO_ZENON_DIR=/path/to/go-zenon-dev ./run.sh --check-repro
```

You can also pass `--go-zenon-dir /path/to/go-zenon-dev` instead of the `GO_ZENON_DIR` environment variable, or forward `-out /tmp/custom-dir` to `go run .`. `run.sh` defaults `GOTOOLCHAIN=local` so Go does not attempt a remote download of `go1.27.4`.

## Generated Vector Files (`testdata/vectors/`)

| File | Generator | Coverage |
| --- | --- | --- |
| `crypto_types.json` | `gen_crypto_types.go` | SHA3-256 (`crypto.Hash`), Keccak-256 (`crypto.Keccak256`), SHA-256 (`crypto.HashSHA256`), `types.Hash` hex/proto/invalid-deproto, Bech32 `Address` (zero, all 12 embedded contracts, `CommunitySporkAddress`, `PubKeyToAddress`, parse/error cases), `ZenonTokenStandard` (`ZNN`, `QSR`, `EMPTY`, derivation, parse/error cases), `HashHeight` (40B raw + proto + JSON), `AccountHeader` (60B raw + proto + JSON), `ImplementedSpork` IDs (all 8) + `definition.Spork` ABI storage/JSON, `PillarDelegation` + `SortPDByWeight` + `Merge`/`Reduce` + `ElectionDataProto` + `ConsensusPointProto`, `common.BigIntToBytes` / `BytesToBigInt`, plus **157 M4 crypto/codec parity vectors**: `secp256k1.RecoverPubkey` (23: low-S, high-S, `recid=2/3`, `r/s/v`/length errors), `secp256k1.DecompressPubkey` (15: padded post-spork & unpadded pre-spork leading-zero X/Y, off-curve, prefixes/lengths), BIP-340 Schnorr via `btcec/v2/schnorr` (19: valid, bad msg/key/r/s/lengths), Go `crypto/ed25519.Verify` (16: valid, tampered, `s>=L`, identity, non-canonical `A` vs `R`), `filippo.io/edwards25519` PTLC point locks (21: all 14 small-order encodings, undecodable, torsion-mixed), secp256k1 `verifyPointScalar` (14), Go `encoding/base64.StdEncoding` (35: non-zero trailing pad bits incl. 65B `=` & 64B `==` sigs, `\r`/`\n` placements, malformed padding/garbage), and Bech32 `pad=true` / Bech32m decode cases (14: 31-sym `z1` & 15-sym `zts1`). |
| `patch_db.json` | `gen_patch_db.go` | 16 direct `db.Patch.Dump()` & `db.PatchHash()` golden vectors (empty, 0B/1B puts & deletes, overwrite/delete order sensitivity, multi-byte uvarint boundary lengths `0, 1, 127, 128, 129, 16383, 16384` for both Put and Delete), `PrefixPatchValues`, `RemoveKeys`, `MemDB.Snapshot().Changes()` + `RollbackPatch` roundtrip, and 12 `NewPatchFromDump` malformed-input checks. |
| `wallet.json` | `gen_wallet.go` | 3 BIP-39 wallets (128-bit & 256-bit entropy -> mnemonic -> seed -> SLIP-0010 Ed25519 derivation `m/44'/73404'/0'..'5'`, 18 derived accounts, 36 Ed25519 sign/verify + tamper checks), custom & invalid derivation paths, mock genesis keypairs, 2 deterministic AES-256-GCM / Argon2id (`t=1, m=65536 KiB, p=4, keyLen=32`, AAD `"zenon"`) `KeyFile` vectors verified through `wallet.ReadKeyFile` + `KeyFile.Decrypt`, and 8 negative/edge `KeyFile` cases. |
| `nom.json` | `gen_nom.go` | 10 `AccountBlock` vectors (empty nil vs zero `Amount`, genesis receive, user send, user send with data+PoW+`2^255-1`, user receive, `Plasma.Fuse` contract call, `ContractReceive` with 2 `ContractSend` descendants, invalid sig, wrong producer), 5 `AccountBlock` JSON edge cases (`MaxAmountDigits=77`, `MaxDescendantDepth=10000`), `MomentumContent` canonical sorting, 6 `Momentum` vectors (v1 empty/content/prices-ignored-in-hash, v2 Dynamic Plasma floor & elevated, invalid sig), and 2 `DetailedMomentum` vectors — all with exact protobuf wire hex, `ComputeHash()`, signature validity, and Go JSON. |
| `rlp.json` | `gen_rlp.go` | RLP wire encodings (`go-ethereum/rlp`): `HashHeight`, nested `AccountHeader` `[addr, [hash, height]]`, 1-element list `Nonce` `[[8B]]`; 13 `AccountBlock` vectors (nil/0 `Amount` -> `0x80`, minimal unsigned BE boundaries `1, 127, 128, 255, 256, u64::MAX, 2^255-1, 2^256-1`, populated send/receive, `ContractReceive` with 2 descendants) + negative `Amount` encode rejection; 6 `Momentum` vectors (v1/v2, `rlp:"-"` cached `Timestamp`/`producer` ignored, all 4 `rlp:"optional"` trailing-zero combinations for `NextFusionPrice`/`NextWorkPrice`); `DetailedMomentum` single & batch + all 6 malformed/nil RLP rejection vectors (`protocol/handler_decode_test.go`); all 9 P2P eth/61 messages (`code 0..8`) with both raw RLP and libp2p `/znn/eth/1` `[be_u32(code) \|\| be_u32(len) \|\| RLP]` frames. |
| `consensus.json` | `gen_consensus.go` | 12 Go `math/rand` v1 `Perm(n)` reference outputs; 14 `ElectionAlgorithm.SelectProducers` schedules (empty -> `ErrNoActivePillars`, `< NodeCount` wrap-fill, `== NodeCount`, `> NodeCount` top + random split, unsorted tied-weight tie-break, small `5/2` and Alphanet `30/15` configs across heights `0..1000000`); 3 `consensus/storage.Point` vectors (canonical name-sorted proto + decoded comparison per L5, including `>u64` weights), 2 `Point.LeftAppend` cases (overlap+disjoint merge & hash-mismatch error), 2 `Point.Unmarshal` edge cases (absent `PrevHash`/`EndHash` preserves receiver hashes; invalid length error); 3 `ElectionData` proto vectors. |
| `abi.json` | `gen_abi.go` | All **12 embedded contracts** (84 methods + 32 storage variables) with SHA3-256 4-byte selectors, canonical `PackMethod`/`PackVariable` hex, and roundtrip checks; 9 elementary/compound ABI type edge cases; **10 PR #339 / PL-8 canonical vs non-canonical padding & trailing-bytes cases** tested across raw `UnpackValues`, `CheckNoTrailingBytes`, and `Supervisor.ApplyBlock` (pre-DP & post-DP); 5 issue #269 aliased dynamic array cases; 9 invalid decode cases (bad bool words, truncated inputs, out-of-bounds offsets). |
| `pow_dp.json` | `gen_pow_dp.go` | All 27 pre-DP and post-DP plasma constants; 14 PoW difficulty thresholds comparing post-DP unsigned `uint64` vs pre-DP legacy `int64` wraparound (**PR #346** for `difficulty >= 2^63`); 12 deterministic `CheckPoWNonce` vs `CheckPoWNonceLegacy` nonce checks; pre- vs post-DP `DifficultyToPlasma`, `GetDifficultyForPlasma`, and `FusedAmountToPlasma` conversions; 13 `NextFusionPrice`/`NextWorkPrice` steps + 20-step ramp/decay trajectory; `ComputeBasePlasma`, `ValidPrice` (including `>u64` big-int guard), `HigherPrice`, and pre-/post-DP `GetBasePlasmaForAccountBlock`. |
| `genesis.json` | `gen_genesis.go` | Mainnet Alphanet embedded genesis (`ChainIdentifier=1`, momentum hash `9e204601d1b7b1427fe12bc82622e610d8a6ad43c40abf020eb66e538bb8eeb0`, 14,094 content headers, full protobuf bytes hex) and Mock genesis (`ChainIdentifier=100`, momentum hash `0385d849ee33b94c8783288c148e3ae741c2ecec98b08b3f59d6bcc219168fe5`, full `GenesisConfig` JSON, momentum proto/JSON, and all 18 height-1 genesis `AccountBlock`s with balances). |
| `vm_scenarios.json` | `gen_vm_scenarios.go` | **16 end-to-end deterministic VM & mock-chain traces** (63 steps total): basic ZNN send/receive, failed contract call refund (`Pillar.Register` without QSR), `Plasma` fuse/early-cancel/cancel, `Token` issue/mint/burn, `Pillar` deposit/register/delegate/undelegate/early-revoke/revoke, `Spork` unauthorized/create/activate + v1->v2 transition, `HTLC` SHA3 unlock + SHA256 reclaim, `PTLC` Ed25519 unlock + deterministic BIP340 Schnorr unlock + reclaim, `Stake` double-cancel pre- vs post-spork, **PR #346** PoW spork gate (admission vs in-momentum + pre-spork MA bypass), **PR #347** Bridge `ChangeTssECDSAPubKey` off-curve & short-coordinate pre- vs post-spork + `AllowKeyGen` rotation, post-DP receive-data & trailing-bytes rules, issue #271 `EmbeddedRefundSpork` contract-to-contract refund queue recovery, and **multi-epoch (epochs 0 & 1) Pillar/Stake/Sentinel reward settlement + `CollectReward` (ZNN, QSR, dual ZNN+QSR, `ErrNothingToWithdraw`) with raw little-endian `RewardDepositHistory` / `PillarEpochHistory` storage keys & `ChangesHash`/`PatchHash`**. |
| `bend_plasma_rewards_traces.json` | `gen_bend_traces.go`, `fault_overlay.go` | **10 Go-vs-Bend 2.0.40 line-for-line verified differential traces** (6 `plasma` + 4 `rewards`) executing `test/bend/plasma/trace.bend` and `test/bend/rewards/trace.bend` against live `go-zenon/dev` (`zenon/mock`, `verifier.AccountBlock`, `verifier.Momentum`, `dp`, `pow`, `vm`, embedded contracts) with `10/10` exact `node_line == model_line`, plus **all 8 real `go run -overlay` fault injections** (`faulted_node_line != model_line`, read-only snapshot never modified): `zero-plasma` (`plasma-zero-accepted`), `cancel-refuse-no-amplification` (`plasma-cancel-keeps-fused`), `post-spork-pow-cap` (`plasma-post-spork-no-pow-cap`), `dp-multiplier` (`plasma-dp-price-skipped` via real `verifier.Momentum`), `same-account-skip` (`content_selector.go:325-335` per-address skip parity), `confirm-then-tick` (stateless post-spork `Confirm` + `Tick` parity), `delegation-conservation` (`rewards-undelegate-keeps-del`), `double-claim` (`rewards-double-claim`, zero `CollectReward` in setup), `revoked-gets-zero` (`rewards-revoked-earns`), and `epoch-ratchet` (`rewards-epoch-resettled`, zero `Update` in setup via `SettleStake` from epoch 0). |

## Consuming Vectors from Rust Crates

Load vectors from unit/integration tests using `CARGO_MANIFEST_DIR`:

```rust
use std::path::PathBuf;

fn vector_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/vectors")
        .join(name)
}
```

### Serialization Conventions

- **Envelope**: Every file begins with `"meta": { "generator", "upstream_repo", "upstream_branch", "upstream_commit", "domain" }`.
- **Raw bytes**: Lowercase hexadecimal **without** `0x` prefix (`*_hex` fields). Go's `KeyFile` JSON (`keyfile_json`) preserves Go's `0x`-prefixed `hexutil.Bytes` verbatim.
- **Arbitrary-precision integers**: Base-10 decimal strings (`*_dec` fields and `ABIArgValue` integer entries) to avoid IEEE-754 precision loss.
- **Addresses & Token Standards**: Lowercase Bech32 strings (`z1...`, `zts1...`).
- **Errors**: Optional string fields (`Option<String>` in Rust); absent/`null` means `Ok(())`, present string is Go's exact `err.Error()` text.

### Subtle Go Behaviors Captured by These Vectors

1. **SHA3-256 vs Keccak-256**: Protocol hashes (`types.NewHash`, ABI 4-byte method selectors, PoW, `PubKeyToAddress`, `NewZenonTokenStandard`, `PatchHash`) use FIPS-202 **SHA3-256** (`sha3.New256()`), NOT Ethereum's legacy Keccak-256 (`crypto.Keccak256` is only for devp2p and EVM bridge signatures).
2. **`HashHeight.Bytes()` vs `AccountHeader.Bytes()` field order**: `HashHeight.Bytes()` is `hash(32) || height_be(8)` (40B), whereas `AccountHeader.Bytes()` is `address(20) || height_be(8) || hash(32)` (60B).
3. **`Patch.Dump()` wire format (`goleveldb.Batch.Dump()`)**: Flat concatenation of records with **NO 12-byte WAL header**: `Put` = `[0x01] || uvarint(len(k)) || k || uvarint(len(v)) || v`, `Delete` = `[0x00] || uvarint(len(k)) || k`; empty patch dumps to `[]` (`PatchHash = SHA3-256("")`). Operation insertion order is preserved verbatim.
4. **RLP wire quirks**: `AccountBlock.Amount` uses minimal unsigned big-endian (`0`/`nil` -> `0x80`, negative rejected on encode); `Nonce` encodes as a 1-element list `[[8B]]`; `AccountHeader` encodes as nested `[addr, [hash, height]]`; `Momentum` skips `Timestamp`/`producer` (`rlp:"-"`) and trims trailing zero `rlp:"optional"` fields (`NextFusionPrice`, `NextWorkPrice`) — so `(0, 1000)` emits `0x80` for `NextFusionPrice` while `(1000, 0)` omits `NextWorkPrice`. Neither `DetailedMomentum` nor its `Momentum` field carries `rlp:"nil"`.
5. **`Point.Marshal` nondeterminism & `ElectionAlgorithm` RNG**: `consensus/storage.Point.Marshal()` iterates a Go `map`, so multi-pillar proto byte order is non-deterministic in Go (compare decoded structs; `consensus.json` emits canonical name-sorted proto). `ElectionAlgorithm` uses Go `math/rand` v1 (`rand.NewSource(int64(proofHeight)).Perm(n)`), with ties broken by ascending pillar name.
6. **Little-endian epoch history keys**: `RewardDepositHistory` (`0x84 || addr(20B) || le_u64(epoch)`) and `PillarEpochHistory` (`0x05 || le_u64(epoch) || name`) encode `epoch` in **little-endian** (`epoch=1` -> `0100000000000000`).
7. **`big.Int` protobuf encoding differs by struct**: `AccountBlockProto.Amount` uses `common.BigIntToBytes` (32-byte left-padded big-endian; values `>= 2^256` are NOT truncated), whereas `PillarDelegationProto.Weight` / `ConsensusPointProto` use minimal `big.Int.Bytes()` (`0` encodes as empty bytes `""`).
8. **Momentum v1 ignores `NextFusionPrice`/`NextWorkPrice` in `ComputeHash()`**: Even if populated and serialized into `MomentumProto`, they are only hashed when `Version >= 2`.
9. **ABI quirks (`vm/abi`)**:
   - Fixed-size arrays of dynamic types (e.g., `string[2]`) encode inline without an outer offset word (unlike standard Ethereum ABI).
   - `readInteger` decodes `int256` via `new(big.Int).SetBytes(word)` (unsigned `2^256 - 1` for `-1`), while `int8/16/32/64` sign-extend natively.
   - Raw `UnpackMethod` ignores dirty padding on `address`, `tokenStandard`, `uint*`/`int*`, and trailing bytes in strings, but rejects bad `bool` words and aliased dynamic arrays whose decoded length sum exceeds input length.
   - **PR #339 / PL-8**: Non-canonical padding of canonical length passes `CheckNoTrailingBytes` but is rejected by `Supervisor.ApplyBlock` with `ErrABHashInvalid` when `ValidateSendBlock`'s canonical re-pack changes `ComputeHash()`. Trailing bytes post-DP fail earlier with `ErrABDataTrailingBytes`.
10. **PR #346 PoW `int64` wraparound**: `CheckPoWNonceLegacy` casts `uint64` difficulty to `int64`, wrapping `difficulty >= 2^63` (at `MaxUint64`, threshold becomes `0`, accepting any nonce). Pre-DP, strict admission rejects `difficulty >= 2^63`, while in-momentum verification uses `CheckPoWNonceLegacy` for historical replay. Post-DP, rejected everywhere.
11. **PR #347 Bridge short-coordinate ECDSA keys**: Pre-DP, `ChangeTssECDSAPubKey` uses unpadded `X.Bytes() || Y.Bytes()` (`< 65` bytes when X or Y has a leading `0x00` byte) for both the admin `TimeChallenge` hash and stored `DecompressedTssECDSAPubKey`, and admits off-curve 33B keys on send (rolling back in `ReceiveBlock` with status `2`). Post-DP, off-curve keys fail at `applySend` and decompressed keys are left-padded to exactly 65 bytes.
12. **Crypto & codec parity nuances (`crypto_types.json`)**:
    - `btcsuite/btcd/btcutil@v1.1.3` `bech32.Decode` discards the checksum version, so `types.ParseAddress` and `types.ParseZTS` accept **both Bech32 and Bech32m** on decode (while `formatBech32` always emits BIP-173 Bech32), and pass `pad = true` to `ConvertBits(decoded, 5, 8, true)` (accepting 31-symbol `z1...` addresses and 15-symbol `zts1...` tokens).
    - Go `crypto/ed25519.Verify` accepts non-canonical `A` (ZIP-215 `SetBytes` reduction + identity/small-order keys), while rejecting non-canonical `R` (`bytes.Equal(sig[:32], R.Bytes())` compares canonical compressed bytes). PTLC Ed25519 locks additionally reject small-order points via `MultByCofactor == identity` (accepting torsion-mixed `prime + order_8` points).
    - Go `encoding/base64.StdEncoding.DecodeString` ignores `\r`/`\n` anywhere and accepts non-zero trailing pad bits (e.g. `QUJ=`, `QR==`, 65B ECDSA `=` and 64B Ed25519 `==` sigs with trailing pad bits set), while requiring canonical `=` padding and rejecting spaces/tabs/trailing garbage.
13. **Bend Plasma PoW scaling & honest digest mapping (`bend_plasma_rewards_traces.json`)**:
    - Bend's 48-bit immediate `Nat` ceiling (`2^48 - 1`) is satisfied losslessly by scaling `1 model plasma unit = 1050 real plasma` (`0.5 QSR`) and `1 model difficulty unit = diffModelScale = 1,575,000` (`PoWDifficultyPerPlasma * 1050`, so `pow_rate = 1`), giving `pow_space = floor(2^64 / 1,575,000) = 11,712,218,459,498`, `half_space = floor(2^63 / 1,575,000) = 5,856,109,229,749`, and `max_diff_dp = dp.MaxDifficultyForAccountBlock / 1,575,000 = 200,000,000`.
    - Every Bend `Submit`/`Confirm` action receives the **real scaled digest** `powDigest64(ab) / diffModelScale` computed directly from `ab.Nonce` (zero synthetic `pow_space` or constant substitutions): `valid_unsigned` mines a real nonce passing `pow.CheckPoWNonce`; `valid_legacy` mines a real nonce passing `pow.CheckPoWNonceLegacy` for `diff = 2^63` (target `2` in both Go and Bend, so the `plasma-post-spork-no-pow-cap` overlay genuinely flips steps 2 and 7 from `R -> A` against real `verifier/account_block.go`); and `bad_nonce` deterministically selects the first nonce whose real hash fails both `pow.CheckPoWNonce` and Bend's scaled `Pow.target`.
