# `go-oracle`: golden vectors from go-zenon-v1

`tools/go-oracle` generates the JSON golden vectors in `testdata/vectors/` by running the real code of [go-zenon-v1](https://github.com/0x3639/go-zenon-v1), branch `dev`, commit `5bc3368fc87ada94394dfddb98320757bac3db65`. No byte, hash, error text or verdict in those files is written by hand.

## Regenerating vectors

You need Go and a git checkout of go-zenon-v1 that contains the commit above. The checkout is only read: which branch it is on, and local changes in it, do not matter.

```bash
# Generate all vector files into testdata/vectors
GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-oracle/run.sh

# Only some files, into another directory
GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-oracle/run.sh --only abi.json,nom.json --out /tmp/vectors

# gofmt and go vet
GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-oracle/run.sh --vet

# Generate twice and require that both runs and testdata/vectors are identical
GO_ZENON_V1_DIR=/path/to/go-zenon-v1 tools/go-oracle/run.sh --check-repro

# Without Go: has the generator or a vector changed since the vectors were made?
tools/go-oracle/run.sh --check-sums
```

`--go-zenon-v1-dir <path>` does the same as the environment variable.

A full run into `testdata/vectors` also writes `go-oracle.sha256`, the hashes of the generator and of its vectors. CI has no go-zenon-v1 and only does `--check-sums`. After any change in this directory, a comment included, make a full run and commit the list. A change of the Bend models in `test/bend/plasma` or `test/bend/rewards`, whose traces are in one of the files, does not show there.

[`tools/go-v1-wallet`](../go-v1-wallet/run.sh) opens the keyfiles of `wallet.json`, too. When that file has changed, run it as well.

go-zenon-v1 keeps its packages under `internal/`, so they can only be imported from inside its module. `run.sh` therefore

1. exports the commit with `git archive` into a temporary directory,
2. copies the generator to `tools/go-oracle` in that copy, and `exports/p2p_legacy/oracle_export.go` to `internal/p2p/legacy/`, where it gives the generator access to unexported wire codecs,
3. builds and runs the generator there, and deletes the directory.

That is why this directory has no `go.mod`.

**Go version.** `run.sh` selects `go1.26.11` and refuses anything but Go 1.26, the version go-zenon-v1 is released with. Go 1.27's `encoding/json` writes other bytes for text that is not UTF-8. Set `GOTOOLCHAIN` to choose another 1.26 release.

**Files of others.** `testdata/vectors/wycheproof_*.json` are third-party files (325 ChaCha20-Poly1305 cases for the Noise tests in `zenon-p2p`), and `rpc_v1_*.json` are answers of the RPC server, which [`tools/rpc-oracle-v1`](../rpc-oracle-v1/README.md) makes. This generator writes neither, both checks skip them, and it fails if the generator ever produces such a name.

## Files

| File | Generator | Content |
| --- | --- | --- |
| `crypto_types.json` | `gen_crypto_types.go` | SHA3-256, Keccak-256 and SHA-256; hashes, addresses, token standards, hash-heights, account headers and sporks in text, bytes, protobuf and JSON, with refused inputs; pillar delegations and consensus points; big integers. Also secp256k1 recovery and decompression, BIP-340, Ed25519 verification, PTLC point locks, base64 and Bech32 edge cases |
| `patch_db.json` | `gen_patch_db.go` | `storage.Patch` dumps and hashes, prefixing, key removal, changes and rollback of a store, refused dumps |
| `wallet.json` | `gen_wallet.go` | BIP-39 wallets and SLIP-0010 accounts with signatures, custom and invalid paths, keyfiles (AES-256-GCM, Argon2id), keyfiles that are refused |
| `nom.json` | `gen_nom.go` | Account blocks, momentums and detailed momentums: protobuf, hash, signature verdict, JSON. Amounts at the limits in JSON, protobuf and RLP |
| `rlp.json` | `gen_rlp.go` | RLP of the same types, malformed batches, and all 9 eth/61 messages with their `/znn/eth/1` frames. `code` is the code on the wire (`0x10..0x18`) |
| `p2p.json` | `gen_p2p.go`, `exports/p2p_legacy/` | Discovery v4 packets, protocol handshakes, disconnect reasons, enode records and URLs, node database keys, node id to peer id, a full RLPx transcript, Noise payloads, Identify and Kademlia messages |
| `consensus.json` | `gen_consensus.go` | `math/rand` permutations, producer elections, consensus points and election data |
| `chain.json` | `gen_chain.go`, `state_chain.go` | Adding account blocks to the state (patches, balances, mailboxes, headers), the plasma and spork cache with its rollback window, momentum queries by height, hash and time |
| `abi.json` | `gen_abi.go` | All 83 methods and 32 stored variables of the 12 embedded contracts, padding and trailing-byte rules, aliased arrays, refused input, text that is not UTF-8 |
| `pow_dp.json` | `gen_pow_dp.go` | PoW targets and nonces before and after DynamicPlasma, plasma conversions, resource prices, price comparison. `price_limits`: prices past 64 bits, and targets, denominators and prices of zero |
| `genesis.json` | `gen_genesis.go`, `mock_genesis.go` | Mainnet genesis (`9e204601…b8eeb0`) and the mock genesis with its config and all 18 account blocks. `plasma_variables`: the mock genesis with `PlasmaConfig.Variables`, stored or refused |
| `vm_scenarios.json` | `gen_vm_scenarios.go`, `gen_pillar_epochs.go`, `mock_chain.go` | 16 scenarios on a full mock chain: every block, momentum, balance, stored entry and error of transfers, refunds and all embedded contracts, before and after the sporks that change them. `pillar_epochs`: weights and rewards of epochs in which a delegation moves |
| `vm_hardening.json` | `gen_vm_hardening.go`, `gen_vm_calls.go` | The contract rules DynamicPlasmaSpork switches on, before and after it. `chains`: bridge calls on whole chains that cross the spork, as a list of steps to replay. `calls`: calls on contract states that no chain reaches, each with the writes that produce the state |
| `bend_plasma_rewards_traces.json` | `gen_bend_traces.go`, `fault_overlay.go` | The traces of the Bend `plasma` and `rewards` models next to those of the node, and 8 faults built into the node with `go build -overlay` that each trace must show |

`execdiff/` is another tool, which compares whole chains between go-zenon-v1 and zenon-rs. It has a README of its own.

`mock_genesis.go` and `mock_chain.go` hold the test network the scenarios run on: genesis accounts, keys, a clock and the steps a pillar takes per slot.

## Conventions

- Every file starts with `meta`: `generator`, `upstream_repo`, `upstream_branch`, `upstream_commit`, `domain`.
- `*_hex` is lower-case hexadecimal without `0x`. Keyfile JSON is kept as go-zenon-v1 writes it, with `0x`.
- `*_dec` and integer ABI arguments are decimal strings.
- Error fields hold the exact `err.Error()` text; absent or `null` means no error.

### Fields without a function behind them

The schema is older than go-zenon-v1. Where it has no function for a field, the generator computes the value itself, next to a comment that says so:

- `patch_db.json`: `prefix_patches` (go-zenon-v1 does not prefix patches);
- `crypto_types.json`: averaging of delegation weights over an epoch, the JSON of a stored spork, whose type is private to the RPC package, and the JSON and text of a `PillarDelegation`, which go-zenon-v1 never renders;
- `nom.json`: `descendant_blocks_hash_hex`, which `ComputeHash` computes inline;
- `abi.json`: the JSON of stored projects and votes;
- `chain.json`: the range selection of `momentum_queries`, which is inlined in several RPC methods; which cache rows a momentum prunes (`extractAccountAcks`, private to the chain package); and whether a cached spork is active at a height (the rule of `IsSporkActiveAtHeight`, applied to the cache's own record);
- `pow_dp.json`: `GetDifficultyForPlasma`, inlined in the RPC method;
- `p2p.json`: the RLPx session token, which go-zenon-v1 does not derive.

## Behaviour worth knowing

1. **SHA3-256 and Keccak-256.** Block hashes, ABI selectors, PoW, addresses and patch hashes use FIPS-202 SHA3-256. Keccak-256 is used for devp2p and for EVM bridge signatures. RLPx uses both: Keccak-256 for the secrets, SHA3-256 for the frame MACs.
2. **Field order.** `HashHeight` is `hash || height`, `AccountHeader` is `address || height || hash`.
3. **Patches.** A dump is a list of records without a header: put is `01 || uvarint(len) || key || uvarint(len) || value`, delete is `00 || uvarint(len) || key`. go-zenon-v1's `Patch` keeps the last write of each key and dumps in key order.
4. **RLP.** Amounts are minimal big-endian (zero is `80`), `Nonce` is a list of one element, `AccountHeader` is `[address, [hash, height]]`. A momentum omits trailing zero price fields, so prices `(0, 1000)` write both and `(1000, 0)` only the first.
5. **Amounts.** A block amount is 32 bytes padded on the left in protobuf; weights are minimal bytes and zero is empty. Decoding refuses more than 32 bytes, in protobuf and in RLP.
6. **Little-endian keys.** `RewardDepositHistory` and `PillarEpochHistory` store the epoch in little-endian.
7. **Prices in momentums.** The hash covers `NextFusionPrice` and `NextWorkPrice` from version 2 on. Protobuf always carries them.
8. **ABI.** Fixed-size arrays of dynamic types are encoded inline without an offset. Decoding `int256` ignores the sign. Dirty padding and trailing bytes pass the decoder; the block is refused later because re-encoding the call changes its hash.
9. **PoW before DynamicPlasma.** `CheckPoWNonceLegacy` reads the difficulty as signed, so from `2^63` on the target wraps around. New blocks may not use that; blocks in old momentums are still checked that way.
10. **Bridge keys before DynamicPlasma.** `ChangeTssECDSAPubKey` hashes and stores coordinates without leading zeros. After the spork they are padded.
11. **Decoders that accept more than one form.** Bech32m checksums and non-zero padding bits in Bech32; line breaks and non-zero trailing bits in base64; non-canonical public keys in Ed25519 (but not a non-canonical `R`).
12. **Disconnect reasons.** The payload may be a list or a bare number. Anything malformed counts as "breach of protocol".
13. **Reward grace period.** go-zenon-v1 reads `EpochUpdateGracePeriodSec <= 0` as the default of one hour, so the reward scenarios use 1 second.
14. **Bend units.** Bend numbers have 48 bits, so one unit of plasma in the traces is 1050 real plasma and one unit of difficulty is 1 575 000. Digests are those of real nonces, scaled the same way.
15. **Randomness.** `gen_p2p.go` replaces `crypto/rand.Reader` with a SHA3-256 stream, so that keys and nonces are the same in every run.

## Using the vectors in Rust

```rust
use std::path::PathBuf;

fn vector_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/vectors")
        .join(name)
}
```
