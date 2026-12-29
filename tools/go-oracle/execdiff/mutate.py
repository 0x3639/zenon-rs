#!/usr/bin/env python3
"""Negative control: can the harness fail?

Every entry of MUTANTS changes one place of the Go reference through a build overlay (the exported tree
stays unchanged) and runs up to nine chains; at least one of them has to diverge. RUST_MUTANTS changes the
pool and the sync of zenon-rs, in a copy: they do something else, or the pool panics, which is no verdict of
the node and has to end the run with a harness error. The contracts of zenon-rs are covered by
scripts/mutations/v1_execution.json.
Usage: mutate.py [name ...], after build.sh.
"""
import json
import os
import shutil
import sys
from pathlib import Path

from batch import standard
from chains import Chains

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
WORK = Path(os.environ.get("EXECDIFF_WORK", REPO / "target/execdiff")).resolve()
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

# Changes that only one kind of chain of batch.py notices: it has the chain instead of the sporks.
POOL = "../chain/account_pool.go"
REORG = "../protocol/reorg.go"
OWN_CHAIN = [
    (
        "rival-with-larger-hash", POOL,
        "if bytes.Compare(incoming.Hash[:], existing.Hash[:]) < 0 {",
        "if bytes.Compare(incoming.Hash[:], existing.Hash[:]) > 0 {",
        "rivals-7200-go",
    ),
    (
        "pool-drops-youngest", POOL,
        "for e := ap.evictOrder.Front(); e != nil && ((needNewAccount && simManagers >= ap.maxUncommittedAccounts) || simBlocks+1 > ap.maxUncommittedBlocksTotal); e = e.Next() {",
        "for e := ap.evictOrder.Back(); e != nil && ((needNewAccount && simManagers >= ap.maxUncommittedAccounts) || simBlocks+1 > ap.maxUncommittedBlocksTotal); e = e.Prev() {",
        "sync-7301",
    ),
    (
        "pool-holds-499", POOL,
        "MaxUncommittedBlocksPerAccount = 500",
        "MaxUncommittedBlocksPerAccount = 499",
        "limits-none",
    ),
    (
        "pool-holds-501", POOL,
        "if mgr != nil && len(mgr.entries) >= ap.maxUncommitted {",
        "if mgr != nil && len(mgr.entries) > ap.maxUncommitted {",
        "limits-none",
    ),
    (
        "cheap-block-begins-the-age-again", POOL,
        "if priceValidAtFrontier {",
        "if priceValidAtFrontier || true {",
        "pool-go",
    ),
    (
        "replaced-block-keeps-the-age", POOL,
        "if priceValidAtFrontier {",
        "if priceValidAtFrontier && false {",
        "limits-dp",
    ),
    (
        "second-block-begins-the-age-again", POOL,
        "\tif replaceIdx == 0 {\n\t\t// Only reset",
        "\tif replaceIdx >= 0 {\n\t\t// Only reset",
        "limits-dp",
    ),
    (
        "rest-keeps-its-age", POOL,
        "\t\t\tmgr.headSinceHeight = prog.momentumHeight\n",
        "",
        "limits-dp",
    ),
    (
        "reorg-of-29", "../consensus/engine/seam.go",
        "return LegacyMaxReorgDepth\n",
        "return LegacyMaxReorgDepth - 1\n",
        "sync-7310",
    ),
    (
        "reorg-to-equal-height", REORG,
        "if rm.mp.Height() <= ourHeight {",
        "if rm.mp.Height() < ourHeight {",
        "sync-7301",
    ),
    (
        "failed-reorg-empties-pool", REORG,
        "endWindow(apSnap)",
        "_ = apSnap\n\t\t\tendWindow(nil)",
        "sync-7300",
    ),
    (
        "batch-from-the-future", REORG,
        "nowUnix := uint64(rm.clock.Now().Unix())",
        "nowUnix := uint64(rm.clock.Now().Unix()) + 1000",
        "sync-7302",
    ),
    (
        "distant-slot-has-no-producer", "../consensus/election/election.go",
        "mTimestamp >= tickEnd {",
        "mTimestamp >= tickEnd || int64(mTimestamp) < 0 {",
        "sync-7302",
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

# A pool that keeps blocks it has to drop, or drops blocks it has to keep, or that ends the producer, and a
# sync that quarantines nobody. Name, texts of one of the files with what replaces them, a chain of batch.py
# and the exit code it must have.
RUST_FILES = ("crates/zenon-chain/src/account_pool.rs", "crates/zenon-protocol/src/chain_bridge.rs")
KEEP_STALE = "            self.evict_failing_acknowledgements_locked(&mut state);\n"
KEEP_EXPIRED = "            self.evict_expired_user_accounts_locked(&mut state, detailed.momentum.height);\n"
LIST_BLOCKS = """        for address in addresses {
            blocks.extend(self.get_uncommitted_account_blocks_by_address(address));
        }
"""
KEEP_CONFIRMED = "if let Err(err) = self.rebuild_locked(&mut state, detailed) {"
SCREEN = "prices.check(&cheapest, PriceGrace::ParentMomentum)"
SMALLER_HASH = " && a.hash.bytes() >= b.hash.bytes()"
REST_BEGINS_AGAIN = "old_manager.head_since = detailed.momentum.height;"
OLDEST = "for &address in state.order.values() {"
TOO_MANY = "pending >= self.params.max_uncommitted_blocks_per_account"
AGE_BEGINS_AGAIN = "if is_oldest && restarts_clock {"
REJECT = "    ProtocolError::side_chain_rejected(detailed.momentum.identifier(), cause)\n"
RUST_MUTANTS = [
    ("rust-pool-keeps-all", {KEEP_STALE: "", KEEP_EXPIRED: ""}, "random-pow-9022-go", 3),
    ("rust-pool-keeps-stale", {KEEP_STALE: ""}, "pool-go", 3),
    ("rust-pool-keeps-expired", {KEEP_EXPIRED: ""}, "pool-go", 3),
    ("rust-pool-keeps-confirmed", {KEEP_CONFIRMED: "if let Err(err) = Ok::<(), ChainError>(()) {"}, "random-few-blocks-go", 3),
    ("rust-pool-has-one-account", {"accounts >= self.params.max_uncommitted_accounts": "accounts >= 1"}, "random-few-blocks-go", 3),
    ("rust-pool-screens-peers-by-the-last-price", {SCREEN: SCREEN.replace("ParentMomentum", "Strict")}, "pow-gossip-go", 3),
    ("rust-pool-keeps-the-first-rival", {SMALLER_HASH: ""}, "rivals-7200-go", 3),
    ("rust-pool-drops-the-youngest", {OLDEST: OLDEST.replace("values()", "values().rev()")}, "sync-7301", 3),
    ("rust-pool-keeps-the-age-of-the-rest", {REST_BEGINS_AGAIN: ""}, "limits-dp", 3),
    ("rust-pool-holds-501", {TOO_MANY: TOO_MANY.replace(">=", ">")}, "limits-dp", 3),
    ("rust-cheap-block-begins-the-age-again", {AGE_BEGINS_AGAIN: "if is_oldest {"}, "pool-go", 3),
    ("rust-replaced-block-keeps-the-age", {AGE_BEGINS_AGAIN: "if is_oldest && restarts_clock && false {"}, "limits-dp", 3),
    ("rust-second-block-begins-the-age-again", {AGE_BEGINS_AGAIN: "if (is_oldest || true) && restarts_clock {"}, "limits-dp", 3),
    ("rust-sync-quarantines-nobody", {REJECT: "    cause\n"}, "sync-7300", 3),
    ("rust-pool-panics", {LIST_BLOCKS: '        blocks.push(panic!("{} accounts", addresses.len()));\n'}, "scenario-none-rust", 2),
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
    own = dict(standard()).get(sporks)
    runs = [own] if own else [f"{chain} -sporks {sporks}" for chain in CHAINS]
    binary, error = build(chains, name, file, text, replacement)
    if binary is None:
        return name, "ERROR", error
    for chain in runs:
        code, out, err = chains.run(
            [HERE / "run.sh", f"mutant-{name}", *chain.split()],
            env=dict(os.environ, EXECDIFF_BIN=str(binary)),
        )
        if code == 3:
            return name, "caught", f"{chain}: {out.strip().splitlines()[-1][9:140]}"
        if code != 0:
            return name, "ERROR", (out + err)[-400:]
    if name in EXPECTED_MISSES:
        return name, "equivalent", EXPECTED_MISSES[name]
    return name, "MISSED", ""


def build_rust(chains, name, changes, jobs):
    """rsnode as build.sh makes it, from a copy of the crates. All mutants use the same folder, so that
    cargo compiles again only what depends on the pool."""
    stage = WORK / "mutants/rust"
    shutil.rmtree(stage, ignore_errors=True)
    stage.mkdir(parents=True)
    shutil.copytree(REPO / "crates", stage / "crates")
    shutil.copy2(REPO / "Cargo.toml", stage)
    node = "tools/go-oracle/execdiff/rsnode"
    shutil.copytree(WORK / "stage" / node, stage / node)
    for text, replacement in changes.items():
        files = [stage / file for file in RUST_FILES if (stage / file).read_text().count(text) == 1]
        if len(files) != 1:
            return None, f"the text is not once in one of {', '.join(RUST_FILES)}"
        files[0].write_text(files[0].read_text().replace(text, replacement))
    command = ["cargo", "build", "--release", "--jobs", str(jobs), "--manifest-path", stage / node / "Cargo.toml"]
    code, _, err = chains.run(command, env=dict(os.environ, CARGO_TARGET_DIR=str(WORK / "cargo")))
    if code != 0:
        return None, err[-600:]
    out = WORK / "mutants" / name
    out.mkdir(exist_ok=True)
    built = WORK / "cargo/release/execdiff-rsnode"
    shutil.copy2(built, out / "rsnode")
    built.unlink()  # that is where build.sh has the unchanged one
    return out / "rsnode", ""


def check_rust(chains, mutant, built):
    name, _, chain, expected = mutant
    binary, error = built
    if binary is None:
        return name, "ERROR", error
    code, out, err = chains.run(
        [HERE / "run.sh", f"mutant-{name}", *dict(standard())[chain].split()],
        env=dict(os.environ, EXECDIFF_RSNODE=str(binary)),
    )
    last = (out.strip().splitlines() or [""])[-1]
    # A run can fail for other reasons than the panic.
    if code == expected and (code == 3 or "the producer task panicked" in last):
        return name, "caught", f"{chain}: {last[:140]}"
    return name, "MISSED" if code in (0, 3) else "ERROR", (out + err)[-400:]


def main():
    selected, rust = (
        [m for m in mutants if len(sys.argv) < 2 or m[0] in sys.argv[1:]] for mutants in (MUTANTS + OWN_CHAIN, RUST_MUTANTS)
    )
    jobs = int(os.environ.get("JOBS", "4"))
    bad = 0
    with Chains(jobs) as chains:
        # Cargo uses all jobs, so it comes first, and builds one after the other.
        work = [(check_rust, m, chains.pool.submit(build_rust, chains, m[0], m[1], jobs).result()) for m in rust]
        work += [(check, m) for m in selected]
        for name, result, detail in chains.map(lambda x: x[0](chains, *x[1:]), work):
            bad += result in ("ERROR", "MISSED")
            print(f"{name:26} {result:10} {detail}", flush=True)
    print(f"{len(work)} mutants, {bad} not caught or in error")
    return 1 if bad or not work else 0


if __name__ == "__main__":
    sys.exit(main())
