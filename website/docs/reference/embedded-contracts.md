---
id: embedded-contracts
title: Embedded Contracts
sidebar_position: 2
---

# Embedded Contracts (12 / 12)

`zenon-vm` implements all 12 native Network of Momentum embedded contracts with full ABI canonical re-pack validation (PR `#339`), exact failed-call refund rules (`EmbeddedRefundSpork`), and Dynamic Plasma fee accounting (`DynamicPlasmaSpork`).

| # | Contract | Core Methods & Protocol Rules |
|---:|---|---|
| 1 | **Plasma** | `Fuse`, `CancelFuse`, `SetVariables` (`SporkAddress`-governed, PR `#174`). Enforces fixed fusion expiry, unit/per-account caps, and Euclidean Dynamic Plasma pricing (`nextFusionPrice` / `nextWorkPrice`). |
| 2 | **Pillar** | `Register`, `RegisterLegacy`, `UpdatePillar` (`EpochRewardTermsSpork` PR `#288`), `Revoke`, `Delegate`, `Undelegate`, `DepositQsr`, `WithdrawQsr`, `CollectReward`. |
| 3 | **Token** | `IssueToken`, `Mint`, `Burn`, `UpdateToken`. Validates symbol/domain/decimals/max-supply uniqueness and mintable/burnable flags. |
| 4 | **Sentinel** | `Register`, `Revoke`, `DepositQsr`, `WithdrawQsr`, `CollectReward`. Enforces strict `> 90%` uptime rule for Sentinel epoch rewards. |
| 5 | **Stake** | `Stake` (1–12 month durations), `Cancel` (pre/post-`DynamicPlasmaSpork` expiry rules), `CollectReward`. |
| 6 | **Swap** | `RetrieveAssets` with secp256k1 ECDSA signature verification against genesis key-ID hashes. |
| 7 | **Accelerator** | `CreateProject` (`1 ZNN` fee), `AddPhase`, `UpdatePhase`, `VoteByName`, `VoteByProdAddress`, `Donate`. Tracks Pillar quorum & phase payouts. |
| 8 | **Spork** | `CreateSpork`, `ActivateSpork` (`SporkAddress`-only). Schedules activation `enforcementHeight` and persists bindings across restarts. |
| 9 | **HTLC** | `Create` (SHA3-256 or SHA-256), `Unlock`, `Reclaim` (post-expiry), `DenyProxyUnlock`, `AllowProxyUnlock`. |
| 10 | **PTLC** | `Create`, `CreateWithReclaimLock` (PR `#216`), `Unlock`, `ProxyUnlock`, `Reclaim`, `ReclaimWithSignature`. Supports Ed25519 (strict canonical point decoding, PR `#162`), BIP-340 Schnorr, and secp256k1 scalar points. |
| 11 | **Bridge** | `WrapToken`, `UnwrapToken`, `Redeem`, `SetNetwork`, `SetTokenPair`, `ChangeTssECDSAPubKey` (strict curve/key guard, PR `#347`), `Halt`, `Unhalt`, `Emergency`, `NominateGuardians`, `ProposeAdministrator`, `ChangeAdministrator`. |
| 12 | **Liquidity** | `LiquidityStake`, `CancelLiquidityStake`, `Fund`, `Donate`, `BurnZnn`, `SetTokenTuple` (`<= 10000 bps` guard, PR `#210`), `SetAdditionalReward`, `SetIsHalted`, `CollectReward`, guardian/admin controls. |

## Dynamic Plasma & PoW Rules

After `DynamicPlasmaSpork` activates:

- Every momentum carries `version = 2` and updates `nextFusionPrice` and `nextWorkPrice` using exact Euclidean floor division (`div_floor`) on step-down.
- `UserReceive` blocks with non-empty `data` are rejected (PR `#179`).
- Embedded calls enforce canonical ABI left-padding via strict unpack/re-pack verification (PR `#339`) and reject oversized call data (`> 16 KiB`, PR `#223`).
- PoW difficulty targets enforce exact unsigned boundary comparisons (PR `#346`).
