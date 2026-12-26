#!/usr/bin/env python3
"""Negative control: can the harness fail?

Every entry changes one place of the Go reference through a build overlay (the exported tree stays
unchanged) and runs up to nine chains; at least one of them has to diverge. The Rust side is
covered by scripts/mutations/v1_execution.json. Usage: mutate.py [name ...], after build.sh.
"""
import json
import os
import sys
from pathlib import Path

from chains import Chains

HERE = Path(__file__).resolve().parent
WORK = Path(os.environ.get("EXECDIFF_WORK", HERE.parents[2] / "target/execdiff")).resolve()
TREE = WORK / "go-zenon-v1"
PRE = "A2,B2,H2,P2"
DP = "A2,B2,H2,P2,D2,R2,E2"

# Changes that leave the behaviour of these chains as it is, with the reason.
EXPECTED_MISSES = {
    "stake-revoke-bound": "all times are multiples of 10 s, so one second more changes nothing",
    "refund-recovery-height": "only delays the producer; the momentums it makes are valid",
}

# name, file (from internal/vm), text, replacement, sporks
MUTANTS = [
    (
        "swap-decay-tick", "contracts/swap/storage.go",
        "if delta%tick == tick-1 {",
        "if delta%tick == tick-2 {",
        PRE,
    ),
    (
        "stake-revoke-bound", "contracts/stake/update.go",
        "if e.RevokeTime != 0 && e.RevokeTime < t {",
        "if e.RevokeTime != 0 && e.RevokeTime+1 < t {",
        PRE,
    ),
    (
        "stake-zero-share-skipped", "contracts/stake/update.go",
        "\t\tif err := abi_common.AddReward(ctx, epoch, e.StakeAddress",
        "\t\tif share.IsZero() { continue }\n\t\tif err := abi_common.AddReward(ctx, epoch, e.StakeAddress",
        PRE,
    ),
    (
        "sentinel-max-epochs", "contracts/sentinel/update.go",
        "maxEpochs = cfg.MaxRewardEpochsPerCall",
        "maxEpochs = cfg.MaxRewardEpochsPerCall + 1",
        DP,
    ),
    (
        "bridge-fee-plus-1", "contracts/bridge/methods.go",
        "fp.AccumulatedFee = abi_common.WrapAddUint256(fp.AccumulatedFee, fee)",
        "fp.AccumulatedFee = abi_common.WrapAddUint256(fp.AccumulatedFee, abi_common.WrapAddUint256(fee, common.FromUint64(1)))",
        PRE,
    ),
    (
        "redeem-delay-off-by-one", "contracts/bridge/methods.go",
        "frontier.Height-req.RegistrationMomentumHeight < uint64(pair.RedeemDelay)",
        "frontier.Height-req.RegistrationMomentumHeight <= uint64(pair.RedeemDelay)",
        PRE,
    ),
    (
        "time-challenge-pre-dp", "abi_common/methods.go",
        "info.ChallengeStartHeight+delay >= frontier.Height",
        "info.ChallengeStartHeight+delay > frontier.Height",
        PRE,
    ),
    (
        "accelerator-max-blocks", "contracts/accelerator/update.go",
        "if len(blocks) >= maxBlocks {",
        "if len(blocks) > maxBlocks {",
        PRE,
    ),
    (
        "accelerator-expiry-tally", "contracts/accelerator/update.go",
        "if proj.CreationTimestamp+cfg.AcceleratorProjectVotingPeriodSec >= frontierTs {",
        "if proj.CreationTimestamp+cfg.AcceleratorProjectVotingPeriodSec > frontierTs {",
        PRE,
    ),
    (
        "refund-recovery-height", "supervisor/vm.go",
        "\t\t\t\t\tmaHeight = recH",
        "\t\t\t\t\tmaHeight = recH + 1",
        PRE,
    ),
    (
        "liquidity-remainder-zts", "contracts/liquidity/update.go",
        "\t\tblocks = append(blocks, ctx.EmitContractSend(\n\t\t\ttypes.TokenContract,\n\t\t\ttypes.ZeroTokenStandard,",
        "\t\tblocks = append(blocks, ctx.EmitContractSend(\n\t\t\ttypes.TokenContract,\n\t\t\ttypes.ZnnTokenStandard,",
        PRE,
    ),
    (
        "guardian-majority", "contracts/liquidity/methods.go",
        "threshold := len(si.Guardians) / 2",
        "threshold := len(si.Guardians) / 2 - 1",
        DP,
    ),
    (
        "epoch-terms-record", "contracts/pillar/update.go",
        "if rec.EffectiveEpoch <= epoch {",
        "if rec.EffectiveEpoch < epoch {",
        DP,
    ),
    (
        "ptlc-unlock-at-expiry", "contracts/ptlc/methods.go",
        "if now >= entry.ExpirationTime {",
        "if now > entry.ExpirationTime {",
        PRE,
    ),
    (
        "htlc-unlock-at-expiry", "contracts/htlc/methods.go",
        "if now >= info.ExpirationTime {",
        "if now > info.ExpirationTime {",
        PRE,
    ),
    (
        "fuse-expiry", "contracts/plasma/methods.go",
        "if frontier.Height < info.ExpirationHeight {",
        "if frontier.Height <= info.ExpirationHeight {",
        PRE,
    ),
    (
        "epoch-settle-boundary", "abi_common/methods.go",
        "if !ticker.IsEpochDue(nextEpoch, grace, frontier.TimestampUnix) {",
        "if !ticker.IsEpochDue(nextEpoch, grace, frontier.TimestampUnix-1) {",
        PRE,
    ),
    (
        "sentinel-window", "contracts/sentinel/storage.go",
        ">= cfg.SentinelRevokeThresholdSec",
        "> cfg.SentinelRevokeThresholdSec",
        PRE,
    ),
    (
        "sentinel-uptime", "contracts/sentinel/storage.go",
        "return epochDur*minUptimePct < activeDur*100",
        "return epochDur*minUptimePct <= activeDur*100",
        PRE,
    ),
    (
        "swap-msg", "contracts/swap/storage.go",
        "loss := numTicks * stepPct",
        "loss := numTicks*stepPct + 1",
        PRE,
    ),
    (
        "future-timestamp", "verifier/momentum.go",
        "m.TimestampUnix-nowUnix > maxFuture",
        "m.TimestampUnix-nowUnix > maxFuture+1",
        PRE,
    ),
    (
        "pool-price-floor", "../chain/account_pool.go",
        "if effIsDP && effPF >= pow.MinResourcePrice && effPW >= pow.MinResourcePrice && incoming.BasePlasma > 0 {",
        "if false {",
        DP,
    ),
    (
        "pool-price-for-peers", "../chain/account_pool.go",
        "effGrace.FusionPrice, effGrace.WorkPrice = pPF, pPW",
        "_, _ = pPF, pPW",
        DP,
    ),
]

CHAINS = [
    "-mode boundary -producer go",
    "-mode boundary -producer rust",
    "-mode random -n 400 -seed 71 -producer go",
    "-mode random -n 400 -seed 72 -producer rust",
    "-mode random -n 400 -seed 73 -producer go",
    "-mode scenario -producer go",
    "-mode scenario -producer rust",
    "-mode random -n 40 -seed 74 -producer go -forge 100 -forge-kinds ^early",
    "-mode random -n 30 -seed 33 -producer go -pow 100 -gossip",
]


def build(chains, name, file, text, replacement):
    out = WORK / "mutants" / name
    out.mkdir(parents=True, exist_ok=True)
    overlay = json.loads((WORK / "hook/overlay.json").read_text())["Replace"]
    target = os.path.normpath(TREE / "internal/vm" / file)
    source = Path(overlay.get(target, target)).read_text()
    if text not in source:
        return None, f"the text is no longer in {file}"
    (out / "mutant.go").write_text(source.replace(text, replacement, 1))
    overlay[target] = str(out / "mutant.go")
    (out / "overlay.json").write_text(json.dumps({"Replace": overlay}))
    env = dict(os.environ, GOWORK="off", GOFLAGS="-mod=mod")
    env.setdefault("GOTOOLCHAIN", "go1.26.11")
    command = ["go", "build", "-p", "1", "-tags", "hook", "-overlay", out / "overlay.json"]
    code, _, err = chains.run([*command, "-o", out / "execdiff", "./cmd/execdiff"], cwd=TREE, env=env)
    return (out / "execdiff", "") if code == 0 else (None, err[:600])


def check(chains, mutant):
    name, file, text, replacement, sporks = mutant
    binary, error = build(chains, name, file, text, replacement)
    if binary is None:
        return name, "ERROR", error
    for chain in CHAINS:
        code, out, err = chains.run(
            [HERE / "run.sh", f"mutant-{name}", *chain.split(), "-sporks", sporks],
            env=dict(os.environ, EXECDIFF_BIN=str(binary)),
        )
        if code == 3:
            return name, "caught", f"{chain}: {out.strip().splitlines()[-1][9:140]}"
        if code != 0:
            return name, "ERROR", (out + err)[-400:]
    if name in EXPECTED_MISSES:
        return name, "equivalent", EXPECTED_MISSES[name]
    return name, "MISSED", ""


def main():
    selected = [m for m in MUTANTS if len(sys.argv) < 2 or m[0] in sys.argv[1:]]
    bad = 0
    with Chains(int(os.environ.get("JOBS", "4"))) as chains:
        for name, result, detail in chains.map(lambda mutant: check(chains, mutant), selected):
            bad += result in ("ERROR", "MISSED")
            print(f"{name:26} {result:10} {detail}", flush=True)
    print(f"{len(selected)} mutants, {bad} not caught or in error")
    return 1 if bad or not selected else 0


if __name__ == "__main__":
    sys.exit(main())
