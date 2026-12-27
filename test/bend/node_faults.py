#!/usr/bin/env python3
"""Deliberate faults for the Rust zenon-rs node, used by run.sh (step 5).

mutants.py breaks the Bend models, to show that the laws notice. This script
breaks the Rust code, to show that the Rust-vs-model comparisons notice: each
of the 48 faults below (all 11 Bend suites) is a TRANSIENT SOURCE-OVERLAY
mutation. No fault hook exists anywhere under `crates/**` (the `bend-faults`
Cargo feature and `zenon-vm/src/bend_faults.rs` were removed in Phase 8, see
docs/ARCHITECTURE_UPGRADE_PLAN.md §8.2); the bug is written into a throw-away
hardlinked mirror of the workspace, never into the working tree.

    node_faults.py --list                 name<TAB>suite<TAB>package<TAB>test<TAB>description
    node_faults.py --check                validate the catalog against the working tree
                                          (48 faults, per-suite counts, unique names,
                                          every anchor present exactly once) without building
    node_faults.py --run <out dir> [name...]
                                          run all, or the named ones; writes
                                          node-faults.log and node-faults-detail.log
    node_faults.py --probe <out dir> [name...]
                                          development aid: run the named faults and
                                          print what the target test actually reported

How a run works (docs/BEND_LAWS.md, step 5):

  1. SHA-256 of every file in the real working tree is recorded (the same
     walk as the mirror: `.git/`, `target/`, `test/.scratch/`,
     `test/bend/.scratch/`, `website/node_modules|build|.docusaurus`, `.zenon/`
     and `__pycache__`/`node_modules` directories are skipped), together with
     `git status --porcelain`.
  2. A hardlink mirror of the workspace is materialized at
     `test/bend/.scratch/overlay-ws/` (scripts/mutate_check.py's proven
     `sync_hardlink_mirror`; `Cargo.lock` is always an independent copy and
     every cargo call passes `--locked`), building into the shared
     `CARGO_TARGET_DIR=test/bend/.scratch/target-faults/`.
  3. Baseline: on the clean mirror every distinct target test must PASS, run
     exactly once, and arm nothing (no `bend-fault-armed:` line anywhere).
  4. For each fault: the anchors of `rel_path` must each occur exactly once in
     the REAL file; the mutated text is written into the mirror by
     `os.unlink(dst)` FIRST, then a brand-new file created with
     `O_CREAT | O_EXCL` (never written through a hardlink), whose inode must
     differ from the real file's, and whose mtime is bumped to now + 2 s so
     Cargo cannot miss the edit within 1-second mtime granularity. The target
     test binary is rebuilt in the mirror and run alone
     (`<test> --exact --show-output --test-threads=1`, `BEND_RANDOM=0`).
  5. Afterwards the mirror file is restored the same hardlink-safe way
     (unlink + a fresh byte-identical copy + mtime bump: re-hardlinking and
     then bumping the mtime would bump the REAL file's mtime, because a
     hardlink shares the inode), and the working-tree SHA-256 snapshot must
     still match exactly. Any difference aborts the run.
  6. At exit the snapshot and `git status --porcelain` are checked again; the
     packages that were built from a mutated or restored copy are removed from
     `target-faults/` (`cargo clean -p`) before the mirror is re-hardlinked,
     so a later run can never reuse a faulted artifact.

Anti-staleness contract:
  Every mutated replacement injects the deliberate bug AND an armed marker
  (`@@ARMED@@` / `@@ARMED_TRUE@@` below) that appends
  `bend-fault-armed: <name>` to the file named by `$ZENON_OVERLAY_ARMED_FILE`
  at the moment the faulty code path changes behavior. Appending to a file is
  safe from any thread (tokio workers, rayon-style pools, pipeline stages), so
  the marker can never race with libtest's per-test stdout capture. The
  `bend_laws` harness additionally copies those markers onto the test's own
  stdout on the main test thread (`ArmedMarkerGuard`), and for `bend_laws`
  targets this script requires both. A fault is `caught` only when
    - the marker for exactly that fault fired (otherwise STALE: the mutated
      code was never reached, e.g. the anchor moved into dead code),
    - exactly one test ran and it FAILED (a pass is MISSED),
    - the failure is the pinned one: for `bend_laws` targets the exact
      `bend-diff:` tuple `(scenario, node line, model line)` plus any required
      `bend-check:` message; for layer-local Bend runners the exact pinned
      assertion text inside `---- <test> stdout ----` (anything else is ERROR).
  A build failure, crash, unreadable call or model/tooling failure is ERROR,
  never caught.
"""
import dataclasses
import hashlib
import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Dict, List, Optional, Tuple

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
SCRATCH = os.path.join(HERE, ".scratch")
OVERLAY = os.path.join(SCRATCH, "overlay-ws")
TARGET = os.path.join(SCRATCH, "target-faults")
DIRTY_FILE = os.path.join(TARGET, ".dirty-packages")
ARMED_ENV = "ZENON_OVERLAY_ARMED_FILE"
ARMED_PREFIX = "bend-fault-armed: "
TEST_TIMEOUT_SEC = int(os.environ.get("NODE_FAULTS_TEST_TIMEOUT", "1800"))
BUILD_TIMEOUT_SEC = int(os.environ.get("NODE_FAULTS_BUILD_TIMEOUT", "3600"))

sys.path.insert(0, os.path.join(ROOT, "scripts"))
import mutate_check  # noqa: E402  (scripts/mutate_check.py: proven hardlink mirror)

# The eleven Bend suites and how many overlay faults each one carries.
SUITE_COUNTS = {
    "arith_abi": 4,
    "storage_overlay": 5,
    "plasma": 4,
    "pool_recency": 3,
    "elections_index": 4,
    "ledger": 3,
    "rewards": 6,
    "escrow": 10,
    "bridge_swap": 2,
    "sync_reorg": 4,
    "selector_rpc": 3,
}
TOTAL_FAULTS = 48


@dataclasses.dataclass(frozen=True)
class BendDiff:
    """`bend_laws` failure: `bend-diff: <scenario>: the node and the model disagree`."""

    scenario: str
    node: str
    model: str
    check_re: Optional[str] = None


class Failure:
    """Layer-local runner failure: every fragment must appear verbatim, in this order,
    inside the failing test's `---- <test> stdout ----` section (a fragment may span
    several lines). Fragments are copied from the real faulted run; a bare
    `assert_eq!` without a message is pinned together with its `panicked at <file>:<line>`
    location so that no other assertion of the runner can stand in for it."""

    def __init__(self, *fragments: str):
        self.fragments = tuple(fragments)

    def __repr__(self):
        return "Failure%r" % (self.fragments,)


@dataclasses.dataclass(frozen=True)
class Fault:
    name: str
    suite: str
    description: str
    rel_path: str
    target_anchor: str
    mutated_replacement: str
    package: str
    test_binary: str
    test_name: str
    expected_match: object
    # Further (anchor, replacement) pairs in the same file, for a bug that spans
    # several sites (each anchor must still occur exactly once).
    more_edits: Tuple[Tuple[str, str], ...] = ()

    def edits(self) -> Tuple[Tuple[str, str], ...]:
        return ((self.target_anchor, self.mutated_replacement),) + self.more_edits


def armed_block(name: str) -> str:
    """A Rust block (type `()`) appending `bend-fault-armed: <name>` to $ZENON_OVERLAY_ARMED_FILE."""
    return (
        '{ if let Some(__zenon_overlay_armed) = ::std::env::var_os("%s") { '
        "if let Ok(mut __zenon_overlay_file) = ::std::fs::OpenOptions::new()"
        ".create(true).append(true).open(__zenon_overlay_armed) { "
        'let _ = ::std::io::Write::write_all(&mut __zenon_overlay_file, b"%s%s\\n"); } } }'
        % (ARMED_ENV, ARMED_PREFIX, name)
    )


def expand(fault: Fault, text: str) -> str:
    block = armed_block(fault.name)
    return text.replace("@@ARMED_TRUE@@", "({ %s true })" % block).replace("@@ARMED@@", block)


BL = ("zenon-node", "bend_laws")
VM = "crates/zenon-vm/src/vm.rs"
AB = "crates/zenon-vm/src/verifier/account_block.rs"
MOM = "crates/zenon-vm/src/verifier/momentum.rs"
GB = "crates/zenon-vm/src/embedded/implementation/group_b/"
COMMON = "crates/zenon-vm/src/embedded/implementation/common.rs"

FAULTS: List[Fault] = [
    # ---------------------------------------------------------------- ledger (3)
    # The 3 ledger tuples are preserved verbatim from upstream
    # go-zenon/dev/test/bend/node_faults.py.
    Fault(
        "overspend-accepted", "ledger", "accepts a send above the balance (vm::apply_transfer)",
        VM,
        "        if !enough_funds(self.context, block)? {\n"
        "            return Err(VmError::InsufficientBalance.into());\n"
        "        }",
        "        if !enough_funds(self.context, block)? {\n"
        "            @@ARMED@@\n"
        "            return Ok(());\n"
        "        }",
        *BL, "ledger_model_matches_node",
        BendDiff("overspend",
                 "AAAAA 0 800000000000 100000000000 50000000000",
                 "RRRAR 1200000000000 800000000000 100000000000 50000000000"),
    ),
    Fault(
        "no-received-check", "ledger",
        "lets an account receive a send it has already received (verifier::account_block)",
        AB,
        "        if status {\n"
        "            return Err(VerifierError::AbFromBlockAlreadyReceived);",
        "        if status && !@@ARMED_TRUE@@ {\n"
        "            return Err(VerifierError::AbFromBlockAlreadyReceived);",
        *BL, "ledger_model_matches_node",
        BendDiff("double-receive",
                 "AAAAAAAAAA 2000000001400 700 100000000000 50000000000",
                 "AAARARRARR 1199999999300 800000000700 100000000000 50000000000"),
    ),
    Fault(
        "no-recipient-rule", "ledger",
        "lets any account receive a send addressed to another (verifier::account_block)",
        AB,
        "                self.params.receiver_mismatch_enforcement_height,\n"
        "            )\n"
        "        {\n"
        "            return Err(VerifierError::AbFromBlockReceiverMismatch);",
        "                self.params.receiver_mismatch_enforcement_height,\n"
        "            )\n"
        "            && !@@ARMED_TRUE@@\n"
        "        {\n"
        "            return Err(VerifierError::AbFromBlockReceiverMismatch);",
        *BL, "ledger_model_matches_node",
        BendDiff("two-receivers",
                 "AAAAARAAR 1200000000000 800000000500 100000000500 50000000500",
                 "AARRARARR 1199999999500 800000000500 100000000000 50000000000"),
    ),

    # --------------------------------------------------------------- escrow (10)
    # The 10 escrow tuples are preserved verbatim from upstream
    # go-zenon/dev/test/bend/node_faults.py.
    Fault(
        "htlc-unlock-keeps-entry", "escrow", "pays an HTLC unlock and keeps the entry (embedded::htlc)",
        GB + "htlc.rs",
        "        htlc_info\n"
        "            .delete(&mut ctx.storage_mut())\n"
        "            .map_err(ExecError::from_dwe_def)?;\n"
        '        zdebug!(target: targets::EMBEDDED, &format!("unlocked: contract=htlc',
        "        @@ARMED@@\n"
        '        zdebug!(target: targets::EMBEDDED, &format!("unlocked: contract=htlc',
        *BL, "escrow_model_matches_htlc",
        BendDiff("unlock-twice",
                 "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 1",
                 "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 0",
                 r"unlock-twice step 1: unlock entry 0 by 1, right preimage or signature: true: the contract's status says accepted=true, but the entry was held before: true, after: true"),
    ),
    Fault(
        "htlc-expired-unlock-succeeds", "escrow",
        "reports an expired HTLC unlock as accepted without paying (embedded::htlc)",
        GB + "htlc.rs",
        "htlc_info.id, send_block.address, now, htlc_info.expiration_time));\n"
        "            return Err(VmError::Expired.into());",
        "htlc_info.id, send_block.address, now, htlc_info.expiration_time));\n"
        "            @@ARMED@@\n"
        "            return Ok(Vec::new());",
        *BL, "escrow_model_matches_htlc",
        BendDiff("expiry-edge-reclaim",
                 "AAAARA 1200000000000 800000000000 100000000000 50000000000 entries 0",
                 "ARAARA 1200000000000 800000000000 100000000000 50000000000 entries 0",
                 r"expiry-edge-reclaim step 1: unlock entry 0 by 1, right preimage or signature: true: the contract's status says accepted=true, but the entry was held before: true, after: true"),
    ),
    Fault(
        "htlc-reclaim-before-expiry", "escrow", "lets the maker reclaim an HTLC before it expires (embedded::htlc)",
        GB + "htlc.rs",
        "        if now < htlc_info.expiration_time {",
        "        if now < htlc_info.expiration_time && !@@ARMED_TRUE@@ {",
        *BL, "escrow_model_matches_htlc",
        BendDiff("expiry-edge-reclaim",
                 "ARAAAR 1200000000000 800000000000 100000000000 50000000000 entries 0",
                 "ARAARA 1200000000000 800000000000 100000000000 50000000000 entries 0"),
    ),
    Fault(
        "htlc-reclaim-by-anyone", "escrow", "lets any account reclaim an expired HTLC (embedded::htlc)",
        GB + "htlc.rs",
        "        if htlc_info.time_locked != send_block.address {",
        "        if htlc_info.time_locked != send_block.address && !@@ARMED_TRUE@@ {",
        *BL, "escrow_model_matches_htlc",
        BendDiff("reclaim-twice",
                 "AARRRR 1200000000000 800000000000 100000000000 50000000000 entries 0",
                 "ARRARR 1200000000000 800000000000 100000000000 50000000000 entries 0"),
    ),
    Fault(
        "ptlc-unlock-keeps-entry", "escrow", "pays a PTLC unlock and keeps the entry (embedded::ptlc)",
        GB + "ptlc.rs",
        "    ptlc_info\n"
        "        .delete(&mut ctx.storage_mut())\n"
        "        .map_err(ExecError::from_dwe_def)?;\n"
        "    delete_ptlc_reclaim_lock(ctx, id)?;",
        "    @@ARMED@@\n"
        "    delete_ptlc_reclaim_lock(ctx, id)?;",
        *BL, "escrow_model_matches_ptlc",
        BendDiff("unlock-twice",
                 "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 1",
                 "AARRR 1199999999500 800000000500 100000000000 50000000000 entries 0",
                 r"unlock-twice step 1: unlock entry 0 by 1, right preimage or signature: true: the contract's status says accepted=true, but the entry was held before: true, after: true"),
    ),
    Fault(
        "stake-cancel-keeps-amount", "escrow",
        "pays a stake cancel and leaves the amount in the entry (embedded::stake)",
        GB + "stake.rs",
        "        stake_info.amount = I512::ZERO;",
        "        @@ARMED@@",
        *BL, "escrow_model_matches_stake",
        BendDiff("cancel-twice",
                 "AARR 1200000000000 800000000000 100000000000 50000000000 entries 1",
                 "AAAA 1200000000000 800000000000 100000000000 50000000000 entries 1",
                 r"cancel-twice step 4: reclaim or cancel entry 0 by 0: accepted, and the stake is there: true, holding 5000000000, want it there and empty"),
    ),
    Fault(
        "stake-cancel-twice-after-spork", "escrow",
        "accepts a second cancel of a revoked stake after DynamicPlasmaSpork (embedded::stake)",
        GB + "stake.rs",
        "        if stake_info.revoke_time != 0 && ctx.is_dynamic_plasma_spork_enforced()? {",
        "        if stake_info.revoke_time != 0\n"
        "            && ctx.is_dynamic_plasma_spork_enforced()?\n"
        "            && !@@ARMED_TRUE@@\n"
        "        {",
        *BL, "escrow_model_matches_stake_after_spork",
        BendDiff("cancel-twice",
                 "AAAA 1200000000000 800000000000 100000000000 50000000000 entries 0",
                 "AARR 1200000000000 800000000000 100000000000 50000000000 entries 0",
                 r"cancel-twice step 5: reclaim or cancel entry 0 by 0: accepted a second cancel of an already-revoked stake \(revoke time \d+ -> \d+\)"),
    ),
    Fault(
        "fusion-cancel-keeps-entry", "escrow", "pays a fusion cancel and keeps the entry (embedded::plasma)",
        GB + "plasma.rs",
        "        fusion_info\n"
        "            .delete(&mut ctx.storage_mut())\n"
        "            .map_err(ExecError::from_dwe_def)?;",
        "        @@ARMED@@",
        *BL, "escrow_model_matches_fusion",
        BendDiff("cancel-twice",
                 "AAAA 12010000000000 8000000000000 1000000000000 50000000000 entries 1",
                 "AARR 12000000000000 8000000000000 1000000000000 50000000000 entries 0",
                 r"cancel-twice step 4: reclaim or cancel entry 0 by 0: accepted, and the fusion is still there, holding 5000000000"),
    ),
    Fault(
        "refund-missing", "escrow", "keeps the amount of a call the contract refuses (vm rollback refund)",
        VM,
        "        if send_block.amount.is_positive() {\n"
        "            let mut d_block = AccountBlock {",
        "        if send_block.amount.is_positive() && !@@ARMED_TRUE@@ {\n"
        "            let mut d_block = AccountBlock {",
        *BL, "escrow_model_matches_htlc",
        BendDiff("refund-from-funds",
                 "AR 1199999999300 800000000000 100000000000 50000000000 entries 1",
                 "AR 1199999999500 800000000000 100000000000 50000000000 entries 1",
                 r"refund-from-funds step 1: create by 0 for 1 amount 200 expiry \d+: refused, and the amount was not given back: the contract held 500 before and 700 after, and no block came back"),
    ),
    Fault(
        "refund-doubled", "escrow", "gives back twice the amount of a call the contract refuses (vm rollback refund)",
        VM,
        "                amount: send_block.amount.clone(),\n"
        "                token_standard: send_block.token_standard,",
        "                amount: {\n"
        "                    @@ARMED@@\n"
        "                    let amt = send_block\n"
        "                        .amount\n"
        "                        .as_u256()\n"
        '                        .ok_or_else(|| VmExecError::vm_panic("refund amount outside U256"))?;\n'
        "                    let wide = zenon_common::math::I512::from_uint(amt.widen::<8>());\n"
        "                    WireInt::from_i512(\n"
        "                        wide.checked_add(wide)\n"
        '                            .ok_or_else(|| VmExecError::vm_panic("doubled refund overflow"))?,\n'
        "                    )\n"
        "                },\n"
        "                token_standard: send_block.token_standard,",
        *BL, "escrow_model_matches_htlc",
        BendDiff("refund-from-funds",
                 "AR 1199999999700 800000000000 100000000000 50000000000 entries 1",
                 "AR 1199999999500 800000000000 100000000000 50000000000 entries 1",
                 r"refund-from-funds step 1: create by 0 for 1 amount 200 expiry \d+: refused, and 1 block\(s\) came back carrying 400, want one carrying 200; the contract held 500 before and 300 after"),
    ),

    # --------------------------------------------------------------- plasma (4)
    # Pinned verbatim to the real `go run -overlay` faulted outputs and Bend
    # 2.0.40 model traces in testdata/vectors/bend_plasma_rewards_traces.json.
    Fault(
        "plasma-zero-accepted", "plasma", "accepts a user account block with zero plasma (vm::check_plasma)",
        VM,
        "    if block.total_plasma < block.base_plasma {\n"
        "        return Err(VmError::NotEnoughTotalPlasma.into());",
        "    if block.total_plasma < block.base_plasma && !@@ARMED_TRUE@@ {\n"
        "        return Err(VmError::NotEnoughTotalPlasma.into());",
        *BL, "plasma_model_matches_node",
        BendDiff("zero-plasma",
                 "ARAARA 899980 0 0 fused 20000 20 0 used 0 0 0 fusions 1 pending 0 h 5 spork 0 prices 1000 1000",
                 "RRAARA 899980 0 0 fused 20000 20 0 used 0 0 0 fusions 1 pending 0 h 5 spork 0 prices 1000 1000"),
    ),
    Fault(
        "plasma-cancel-keeps-fused", "plasma",
        "cancels a fusion without debiting beneficiary fused plasma (embedded::plasma)",
        GB + "plasma.rs",
        "        fused.amount = fused\n"
        "            .amount\n"
        "            .checked_sub(fusion_info.amount)\n"
        '            .ok_or_else(|| ExecError::vm_panic("fused amount underflow"))?;\n'
        "\n"
        '        zdebug!(target: targets::EMBEDDED, &format!("canceled fusion entry: contract=plasma id={} beneficiary={} remaining={}", fusion_info.id, fused.beneficiary, fused.amount));\n'
        "\n"
        "        if fused.amount.is_zero() {\n"
        "            fused\n"
        "                .delete(&mut ctx.storage_mut())\n"
        "                .map_err(ExecError::from_dwe_def)?;\n"
        "        } else {\n"
        "            fused\n"
        "                .save(&mut ctx.storage_mut())\n"
        "                .map_err(ExecError::from_dwe_def)?;\n"
        "        }",
        "        let _ = &mut fused;\n"
        "        @@ARMED@@",
        *BL, "plasma_model_matches_node",
        BendDiff("cancel-refuse-no-amplification",
                 "RRARRARA 900000 0 0 fused 20000 100 0 used 0 20 0 fusions 0 pending 1 h 13 spork 0 prices 1000 1000",
                 "RRARRARR 900000 0 0 fused 20000 0 0 used 0 0 0 fusions 0 pending 0 h 13 spork 0 prices 1000 1000",
                 r"cancel-refuse-no-amplification step 6: beneficiary fused plasma after cancel = \[20000 100 0\], want \[20000 0 0\]"),
    ),
    Fault(
        "plasma-post-spork-no-pow-cap", "plasma",
        "drops the strict/post-spork PoW difficulty cap (verifier::account_block, 3 sites)",
        AB,
        "            if self.strict_pow && self.block.difficulty > dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK {",
        "            if self.strict_pow\n"
        "                && self.block.difficulty > dp::MAX_DIFFICULTY_FOR_ACCOUNT_BLOCK\n"
        "                && !@@ARMED_TRUE@@\n"
        "            {",
        *BL, "plasma_model_matches_node",
        BendDiff("post-spork-pow-cap",
                 "RAAAAARRAR 899980 0 0 fused 20000 0 20 used 0 0 0 fusions 0 pending 0 h 13 spork 1 prices 1000 1000",
                 "RRAAARRRAR 899980 0 0 fused 20000 0 20 used 0 0 0 fusions 0 pending 0 h 13 spork 1 prices 1000 1000"),
        more_edits=((
            "        if self.strict_pow {\n"
            "            return Err(VerifierError::AbPowInvalid);\n"
            "        }\n"
            "        let active = self.is_dynamic_plasma_active_at_ma()?;\n"
            "        if active {",
            "        if self.strict_pow && !@@ARMED_TRUE@@ {\n"
            "            return Err(VerifierError::AbPowInvalid);\n"
            "        }\n"
            "        let active = self.is_dynamic_plasma_active_at_ma()?;\n"
            "        if active && !@@ARMED_TRUE@@ {",
        ),),
    ),
    Fault(
        "plasma-dp-price-skipped", "plasma",
        "skips Dynamic Plasma multiplier validation during momentum verification (verifier::momentum)",
        MOM,
        "                    if !plasma.valid_price(&priced) {\n"
        "                        return Err(VerifierError::MBlockPriceTooSmall);",
        "                    if !plasma.valid_price(&priced) && !@@ARMED_TRUE@@ {\n"
        "                        return Err(VerifierError::MBlockPriceTooSmall);",
        *BL, "plasma_model_matches_node",
        BendDiff("dp-multiplier",
                 "AAAAA 899800 0 0 fused 20000 100 100 used 0 20 0 fusions 0 pending 1 h 18 spork 1 prices 1687 1000",
                 "AAARA 899800 0 0 fused 20000 100 100 used 0 20 0 fusions 0 pending 1 h 18 spork 1 prices 1687 1000"),
    ),

    # -------------------------------------------------------------- rewards (6)
    # The first 4 tuples are pinned verbatim to the real `go run -overlay`
    # outputs in testdata/vectors/bend_plasma_rewards_traces.json.
    Fault(
        "rewards-double-claim", "rewards",
        "lets an account claim RewardDeposit twice without deleting it (embedded::common CollectReward)",
        COMMON,
        "        deposit\n"
        "            .delete(&mut ctx.storage_mut())\n"
        "            .map_err(ExecError::from_dwe_def)?;",
        "        @@ARMED@@",
        *BL, "rewards_model_matches_node",
        BendDiff("double-claim",
                 "RAAAAAAA 2 2 2 23 16 2 1 1 32 del 49 epochs 2 2 1 2 pdeps 21085303044 21173517733 21173517733 13487726045 9349091663 1173517813 586758906 586758906 0 sdeps 0 0 0 0 0 0 0 0 0 stdeps 0 0 0 2000000000000 0 0 0 0 0 payouts 0 0 0 4026975452090 0 0 0 0 0",
                 "RAAAARAR 2 2 2 23 16 2 1 1 32 del 49 epochs 2 2 1 2 pdeps 21085303044 21173517733 21173517733 0 9349091663 1173517813 586758906 586758906 0 sdeps 0 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 0 payouts 0 0 0 2013487726045 0 0 0 0 0"),
    ),
    Fault(
        "rewards-revoked-earns", "rewards",
        "pays post-revocation epoch rewards to a revoked sentinel (embedded::sentinel)",
        GB + "sentinel.rs",
        "    let end = if info.revoke_timestamp != 0 {",
        "    let end = if info.revoke_timestamp != 0 && !@@ARMED_TRUE@@ {",
        *BL, "rewards_model_matches_node",
        BendDiff("revoked-gets-zero",
                 "RARAARRAAAAAAA 2 2 2 24 16 2 1 1 22 22 del 50 epochs 4 4 4 1 pdeps 53735866507 42303999840 42303999840 20678400000 13785600000 2304000000 1152000000 1152000000 0 0 sdeps 0 0 0 0 0 0 0 0 374400000000 187200000000 stdeps 0 0 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0 0 0",
                 "RARAARRAAAAAAA 2 2 2 24 16 2 1 1 22 22 del 50 epochs 4 4 4 1 pdeps 53735866507 42303999840 42303999840 20678400000 13785600000 2304000000 1152000000 1152000000 0 0 sdeps 0 0 0 0 0 0 0 0 187200000000 0 stdeps 0 0 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0 0 0"),
    ),
    Fault(
        "rewards-undelegate-keeps-del", "rewards",
        "undelegates without deleting DelegationInfo (embedded::pillars)",
        GB + "pillars.rs",
        "                delegation\n"
        "                    .delete(&mut ctx.storage_mut())\n"
        "                    .map_err(ExecError::from_dwe_def)?;",
        "                let _ = &delegation;\n"
        "                @@ARMED@@",
        *BL, "rewards_model_matches_node",
        BendDiff("delegation-conservation",
                 "AAAAAR 2 2 2 24 16 2 1 1 del 50 epochs 1 1 0 0 pdeps 10487866627 10575999960 10575999960 6854400000 4569600000 576000000 288000000 288000000 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0",
                 "AARAAR 2 2 2 24 16 2 1 1 del 50 epochs 1 1 0 0 pdeps 10487866627 10575999960 10575999960 6854400000 4569600000 576000000 288000000 288000000 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0"),
    ),
    Fault(
        "rewards-epoch-resettled", "rewards",
        "allows settling an epoch before it is due or a second time after DynamicPlasmaSpork (embedded::common)",
        COMMON,
        "    if frontier_unix < end_unix.saturating_add(ctx.params().reward_time_limit) {",
        "    if frontier_unix < end_unix.saturating_add(ctx.params().reward_time_limit)\n"
        "        && !(@@ARMED_TRUE@@ && ctx.is_dynamic_plasma_spork_enforced()?)\n"
        "    {",
        *BL, "rewards_model_matches_node",
        BendDiff("epoch-ratchet",
                 "AAAAAAA 2 2 2 23 16 2 1 1 del 49 epochs 3 0 0 8 pdeps 0 0 0 0 0 0 0 0 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 8000000000000 0 0 0 0 payouts 0 0 0 0 0 0 0 0",
                 "AAAAAAA 2 2 2 23 16 2 1 1 del 49 epochs 3 0 0 3 pdeps 0 0 0 0 0 0 0 0 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 3000000000000 0 0 0 0 payouts 0 0 0 0 0 0 0 0"),
    ),

    Fault(
        "sentinel-exact-90-uptime-earns", "rewards",
        "pays a sentinel whose uptime is exactly 90% of the epoch (strict `> 90%` became `>= 90%`) (embedded::sentinel)",
        GB + "sentinel.rs",
        "    if epoch_duration * 90 < (i128::from(end) - i128::from(start)) * 100 {",
        "    if epoch_duration * 90 < (i128::from(end) - i128::from(start)) * 100\n"
        "        || (epoch_duration * 90 == (i128::from(end) - i128::from(start)) * 100\n"
        "            && @@ARMED_TRUE@@)\n"
        "    {",
        "zenon-vm", "bend_rewards", "bend_rewards_revoked_sentinel_uptime_and_epoch_terms",
        Failure(
            'assertion `left == right` failed: [revoked-gets-zero] rewards scenario diverged from Bend model:\n  node : RARAARRAAAAAAA 30 30 30 4 2 6 2 4 10 10 del 108 epochs 4 4 4 1 pdeps 14083333293 13999999960 13999999960 395555554 197777776 800000000 266666664 533333332 0 0 sdeps 0 0 0 0 0 0 0 0 93600000000 93600000000 stdeps 0 0 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0 0 0\n  model: RARAARRAAAAAAA 30 30 30 4 2 6 2 4 10 10 del 108 epochs 4 4 4 1 pdeps 14083333293 13999999960 13999999960 395555554 197777776 800000000 266666664 533333332 0 0 sdeps 0 0 0 0 0 0 0 0 187200000000 0 stdeps 0 0 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0 0 0',
        ),
    ),
    Fault(
        "pillar-reward-ignores-missed-slots", "rewards",
        "pays a pillar's delegation reward for every expected slot instead of its produced/expected ratio (embedded::pillars)",
        GB + "pillars.rs",
        "            .widen::<12>()\n"
        "            .checked_mul_u64(self_detail.block_num)",
        "            .widen::<12>()\n"
        "            .checked_mul_u64(\n"
        "                if self_detail.block_num != self_detail.expected_block_num && @@ARMED_TRUE@@ {\n"
        "                    self_detail.expected_block_num\n"
        "                } else {\n"
        "                    self_detail.block_num\n"
        "                },\n"
        "            )",
        "zenon-vm", "bend_rewards", "bend_rewards_delegation_conservation",
        Failure(
            'assertion `left == right` failed: [delegation-conservation] rewards scenario diverged from Bend model:\n  node : AARAAR 30 30 30 4 2 6 2 4 del 108 epochs 1 1 0 0 pdeps 3416666657 3499999990 3499999990 133333333 66666666 200000000 66666666 133333333 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0\n  model: AARAAR 30 30 30 4 2 6 2 4 del 108 epochs 1 1 0 0 pdeps 3383333323 3499999990 3499999990 128888888 64444444 200000000 66666666 133333333 sdeps 0 0 0 0 0 0 0 0 stdeps 0 0 0 0 0 0 0 0 payouts 0 0 0 0 0 0 0 0',
        ),
    ),

    # ------------------------------------------------------------ arith_abi (4)
    Fault(
        "abi-alias-budget-disabled", "arith_abi",
        "drops the Issue #269 cumulative decoded-byte budget for aliased dynamic elements (abi::unpack)",
        "crates/zenon-abi/src/abi/unpack.rs",
        "if length > output.len() - decoded {",
        "if length > output.len() - decoded && !@@ARMED_TRUE@@ {",
        "zenon-abi", "bend_arith_abi", "bend_arith_abi_issue269_aliasing_guard_parity",
        Failure(
            'assertion `left == right` failed: QAbiAlias: Bend vs zenon-abi mismatch on case `alias_over_budget_refused`\n  left: "alias err"\n right: "alias ok 256 4"',
        ),
    ),
    Fault(
        "abi-trailing-bytes-accepted", "arith_abi",
        "accepts call data with trailing bytes after the canonical PR #339 repack (abi::contract)",
        "crates/zenon-abi/src/abi/contract.rs",
        "if packed.len() + 4 != data.len() {",
        "if packed.len() + 4 != data.len() && (packed.len() + 4 > data.len() || !@@ARMED_TRUE@@) {",
        "zenon-abi", "bend_arith_abi", "bend_arith_abi_pr339_repack_and_trailing_bytes_parity",
        Failure(
            'assertion `left == right` failed: QAbiRepack: Bend vs zenon-abi mismatch on case `trailing_0_1 (dp_enforced=true)`\n  left: "repack err_trailing"\n right: "repack err_hash"',
        ),
    ),

    Fault(
        "floor-div-uses-trunc", "arith_abi",
        "drops the negative-dividend floor adjustment, so Int floor_div truncates toward zero (Go Div vs Quo)",
        "crates/zenon-common/src/math/int.rs",
        "        if self.is_negative() && !r_mag.is_zero() {",
        "        if self.is_negative() && !r_mag.is_zero() && !@@ARMED_TRUE@@ {",
        "zenon-common", "bend_arith_abi", "bend_arith_abi_signed_div_and_rem_parity",
        Failure(
            'assertion `left == right` failed: Bend vs Rust signed division parity mismatch on batch 0\n  left: "fdiv -15 | tdiv -15 | frem 0 | fdiv -8 | tdiv -7 | frem 1 | fdiv -5 | tdiv -5 | frem 0 | fdiv -4 | tdiv -3 | frem 1 | fdiv -3 | tdiv -3 | frem 0 | fdiv -3 | tdiv -2 | frem 3"\n right: "fdiv -15 | tdiv -15 | frem 0 | fdiv -7 | tdiv -7 | frem 1 | fdiv -5 | tdiv -5 | frem 0 | fdiv -3 | tdiv -3 | frem 3 | fdiv -3 | tdiv -3 | frem 0 | fdiv -2 | tdiv -2 | frem 3"',
        ),
    ),
    Fault(
        "bech32-pad-drops-last-group", "arith_abi",
        "convert_bits with pad=true drops the final partial 5-to-8 bit group (types::bech32)",
        "crates/zenon-common/src/types/bech32.rs",
        "        if bits > 0 {",
        "        if bits > 0 && !@@ARMED_TRUE@@ {",
        "zenon-common", "bend_arith_abi", "bend_arith_abi_bech32_convert_and_payload_parity",
        Failure(
            'assertion `left == right` failed: QBech32Convert mismatch\n  left: "b32c ok 0 | b32c ok 0 | b32c ok 1 0 | b32c err | b32c ok 1 8 | b32c err | b32c ok 1 248 |',
            ' right: "b32c ok 0 | b32c ok 0 | b32c ok 0 | b32c err | b32c ok 0 | b32c err | b32c ok 0 |',
        ),
    ),

    # ------------------------------------------------------ storage_overlay (5)
    Fault(
        "overlay-rollback-untouched-becomes-deleted", "storage_overlay",
        "records a never-written key's undo entry as a tombstone, so reset() deletes it (FlatOverlay)",
        "crates/zenon-store/src/overlay.rs",
        "prev_val: None,",
        "prev_val: {\n@@ARMED@@\nSome(ValueSpan::Deleted)\n},",
        "zenon-store", "bend_storage_overlay", "bend_storage_overlay_flat_overlay_parity",
        Failure(
            'assertion `left == right` failed: QOverlay mismatch at scenario #0\n  left: "ov gets none none none none patch 1:del 2:del 3:del"\n right: "ov gets 10 20 none none patch"',
        ),
    ),
    Fault(
        "hot-cache-accepts-stale-prefetch", "storage_overlay",
        "accepts a Stage-3 prefetch fill whose snapshot tx id is stale (HotStateCache C1)",
        "crates/zenon-store/src/hot_cache.rs",
        "if shard.committed_tx_id != snap_tx_id {",
        "if shard.committed_tx_id != snap_tx_id && !@@ARMED_TRUE@@ {",
        "zenon-store", "bend_storage_overlay", "bend_storage_overlay_hot_cache_c1_parity",
        Failure(
            'assertion `left == right` failed: QHotCache mismatch at scenario #0\n  left: "hc txids 5 5 reads 999 22 none"\n right: "hc txids 5 5 reads 11 22 none"',
        ),
    ),

    Fault(
        "overlay-changes-unsorted", "storage_overlay",
        "emits the FlatOverlay patch in first-write order instead of lexicographic key order (ChangesHash)",
        "crates/zenon-store/src/overlay.rs",
        "        self.sorted_indices.sort_unstable_by(|&a, &b| {\n"
        "            entries[a as usize]\n"
        "                .key_slice(arena)\n"
        "                .cmp(entries[b as usize].key_slice(arena))\n"
        "        });",
        "        if !@@ARMED_TRUE@@ {\n"
        "            self.sorted_indices.sort_unstable_by(|&a, &b| {\n"
        "                entries[a as usize]\n"
        "                    .key_slice(arena)\n"
        "                    .cmp(entries[b as usize].key_slice(arena))\n"
        "            });\n"
        "        }",
        "zenon-store", "bend_storage_overlay", "bend_storage_overlay_flat_overlay_parity",
        Failure(
            'assertion `left == right` failed: QOverlay mismatch at scenario #1\n  left: "ov gets none 200 none patch 2:put:200 1:del"\n right: "ov gets none 200 none patch 1:del 2:put:200"',
        ),
    ),
    Fault(
        "rollback-patch-omits-delete", "storage_overlay",
        "the Stage-5 rollback patch omits the delete of a key that was absent before the batch (rb_patch left-inverse)",
        "crates/zenon-store/src/batch_committer.rs",
        "                    None => nom_rb.delete(k),",
        "                    None if !@@ARMED_TRUE@@ => nom_rb.delete(k),\n"
        "                    None => {}",
        "zenon-store", "bend_storage_overlay", "bend_storage_overlay_batch_committer_parity",
        Failure(
            'assertion `left == right` failed: QBatch MemEngine gets mismatch at scenario #1\n  left: "batch gets 100 200 none 40"\n right: "batch gets 100 200 none none"',
        ),
    ),
    Fault(
        "snapshot-range-includes-upper-bound", "storage_overlay",
        "a redb snapshot range scan includes its exclusive upper bound (ChainCache baseline lookup)",
        "crates/zenon-store/src/engine/redb_engine.rs",
        "            Bound::Excluded(end)",
        "            if @@ARMED_TRUE@@ {\n"
        "                Bound::Included(end)\n"
        "            } else {\n"
        "                Bound::Excluded(end)\n"
        "            }",
        "zenon-store", "bend_storage_overlay", "bend_storage_overlay_chain_cache_parity",
        Failure(
            'assertion `left == right` failed: QChainCache mismatch at scenario #0\n  left: "cc len 2 vals 50 50 0 0 0"\n right: "cc len 2 vals 0 50 50 0 0"',
        ),
    ),

    # --------------------------------------------------------- pool_recency (3)
    Fault(
        "pool-tiebreak-flips-hash-polarity", "pool_recency",
        "replaces a same-height pool entry by the larger instead of the smaller hash (AccountPool)",
        "crates/zenon-chain/src/account_pool.rs",
        "        } else if a_lhs == b_rhs && a.hash.bytes() >= b.hash.bytes() {",
        "        } else if a_lhs == b_rhs && {\n"
        "            @@ARMED@@\n"
        "            a.hash.bytes() <= b.hash.bytes()\n"
        "        } {",
        "zenon-chain", "bend_pool_recency", "bend_pool_recency_pool_replacement_batch_and_force_add_parity",
        Failure(
            'assertion failed: pool.higher_priority(&mk(5, 20, 10), &mk(10, 20, 10)).is_ok()',
        ),
    ),
    Fault(
        "pool-batch-boundary-ignored", "pool_recency",
        "splits an atomic contract-receive batch at a non-boundary block (AccountPool)",
        "crates/zenon-chain/src/account_pool.rs",
        "        if !is_batch_boundary {",
        "        let splits_batch = Self::lookup_account_manager_locked(state, address).is_some_and(|mgr| {\n"
        "            AccountStore::new(address, mgr.frontier_view())\n"
        "                .by_height(previous.height)\n"
        "                .is_ok_and(|block| block.is_some_and(|block| block.identifier() == previous))\n"
        "        });\n"
        "        if !is_batch_boundary && !(splits_batch && @@ARMED_TRUE@@) {",
        "zenon-chain", "bend_pool_recency", "bend_pool_recency_pool_replacement_batch_and_force_add_parity",
        Failure(
            'assertion `left == right` failed: QPool mismatch at scenario #20: stable_h=2 stable_bal=99 acts=[',
            '  left: "pool h 2 bal 99 spend 0 cnt 0 batches 0"\n right: "pool h 5 bal 36 spend 63 cnt 3 batches 2"',
        ),
    ),
    Fault(
        "recency-drops-embedded-exemption", "pool_recency",
        "applies the acknowledgement-recency requirement to embedded contract blocks (AcknowledgementRequirement)",
        "crates/zenon-chain/src/acknowledgement_recency.rs",
        "        if is_embedded_address(block.address) {\n"
        "            return Ok(());\n"
        "        }",
        "        if is_embedded_address(block.address) && !@@ARMED_TRUE@@ {\n"
        "            return Ok(());\n"
        "        }",
        "zenon-chain", "bend_pool_recency", "bend_pool_recency_acknowledgement_spork_set_parity",
        Failure(
            'assertion `left == right` failed: QAck mismatch at scenario #2\n  left: "ack checks ok stale ok noncanon noncanon noncanon kept 1:1"\n right: "ack checks ok stale ok noncanon noncanon ok kept 1:1 4:1"',
        ),
    ),

    # ------------------------------------------------------ elections_index (4)
    Fault(
        "index-forgets-old-pillar-on-redelegate", "elections_index",
        "re-delegating to another pillar never debits the old pillar's weight (DelegationIndex)",
        "crates/zenon-chain/src/indexes/delegation_index.rs",
        "            adjust_pillar_weight(&mut self.pillar_weights, old_pillar, old_bal, false);",
        "            if !(next_pillar.as_ref().is_some_and(|n| n != old_pillar) && @@ARMED_TRUE@@) {\n"
        "                adjust_pillar_weight(&mut self.pillar_weights, old_pillar, old_bal, false);\n"
        "            }",
        "zenon-consensus", "bend_elections_index", "bend_elections_index_delegation_index_parity",
        Failure(
            'DelegationIndex diverged from full scan!\nidx=[PillarDelegationDetail { delegation: PillarDelegation { name: "p0001", producing: z14gqqqqqqqqqqqqqqqqqqqqqqqqqqqqqtl3vcla, weight: 500 }, backers: {} }',
            'full=[PillarDelegationDetail { delegation: PillarDelegation { name: "p0002", producing: z14gqqqqqqqqqqqqqqqqqqqqqqqqqqqqqkxcklxm, weight: 500 }',
            'PillarDelegation { name: "p0001", producing: z14gqqqqqqqqqqqqqqqqqqqqqqqqqqqqqtl3vcla, weight: 0 }, backers: {} }]',
        ),
    ),
    Fault(
        "small-group-skips-weight-sort", "elections_index",
        "skips the weight sort of group_a when fewer pillars than NodeCount are active (ElectionAlgorithm)",
        "crates/zenon-consensus/src/election_algorithm.rs",
        "        sort_pd_by_weight(&mut group_a);",
        "        if !(group_a.len() < total && @@ARMED_TRUE@@) {\n"
        "            sort_pd_by_weight(&mut group_a);\n"
        "        }",
        "zenon-consensus", "bend_elections_index", "bend_elections_index_election_algorithm_parity",
        Failure(
            'assertion `left == right` failed: QElect #1 small/full group not invariant to input ordering\n  left: [PillarDelegation { name: "p0002", producing: z14gqqqqqqqqqqqqqqqqqqqqqqqqqqqqq54ahu4k, weight: 100 }, PillarDelegation { name: "p0001"',
            ' right: [PillarDelegation { name: "p0001", producing: z14gqqqqqqqqqqqqqqqqqqqqqqqqqqqqq2z8cdz0, weight: 300 }, PillarDelegation { name: "p0002"',
        ),
    ),
    Fault(
        "points-serves-stale-endhash", "elections_index",
        "serves a cached finished epoch point whose EndHash no longer matches (CompoundPoints, B11 #6)",
        "crates/zenon-consensus/src/points.rs",
        "                if db_point.end_hash != end_block.hash {",
        "                if db_point.end_hash != end_block.hash && !@@ARMED_TRUE@@ {",
        "zenon-consensus", "bend_elections_index", "bend_elections_index_points_endhash_and_epoch_cache_parity",
        Failure(
            'assertion `left != right` failed: CompoundPoints::get_point_at served stale cached EndHash!\n  left: 00000000000000000000000000000000000000000000000000000000000d9038\n right: 00000000000000000000000000000000000000000000000000000000000d9038',
        ),
    ),
    Fault(
        "finality-watermark-ignored", "elections_index",
        "lets a rollback pop below the finalized height (FinalityWatermark::check_pop)",
        "crates/zenon-store/src/batch_committer.rs",
        "        if target_height < finalized {",
        "        if target_height < finalized && !@@ARMED_TRUE@@ {",
        "zenon-consensus", "bend_elections_index", "bend_elections_index_finality_watermark_parity",
        Failure(
            'assertion `left == right` failed: QWatermark mismatch at scenario #2\n  left: "watermark fin 25 go ok zero ok v2 ok"\n right: "watermark fin 25 go ok zero ok v2 fin"',
        ),
    ),

    # ---------------------------------------------------------- bridge_swap (2)
    Fault(
        "swap-decay-skips-current-epoch", "bridge_swap",
        "counts swap-decay ticks from the epoch offset without the current epoch (embedded::swap)",
        "crates/zenon-vm/src/embedded/implementation/group_a/swap.rs",
        "        let num_ticks = (current_epoch - offset + 1) / tick_epochs;",
        "        let num_ticks = {\n"
        "            @@ARMED@@\n"
        "            (current_epoch - offset) / tick_epochs\n"
        "        };",
        "zenon-vm", "bend_bridge_swap", "bend_bridge_swap_d5_swap_decay_and_retrieve_parity",
        Failure(
            '[d5_swap] mismatch at query #4\n  query: T.QSwap{[M.SwapEntry{1n, 1000n, 500n}], 1n, 10n, 10n, True{}, 0n, 119n}\n  rust : swap pct 100 r1 ok:1000:500:2 r2 err_nonexistent\n  bend : swap pct 90 r1 ok:900:450:2 r2 err_nonexistent',
        ),
    ),

    Fault(
        "bridge-unhalt-cooldown-ends-early", "bridge_swap",
        "treats the bridge as unhalted at exactly unhalted_at + unhalt_duration instead of after it (embedded::bridge)",
        "crates/zenon-vm/src/embedded/implementation/group_a/bridge.rs",
        "    if bridge_info\n"
        "        .unhalted_at\n"
        "        .saturating_add(bridge_info.unhalt_duration_in_momentums)\n"
        "        >= momentum.height\n"
        "    {",
        "    let cooldown_end = bridge_info\n"
        "        .unhalted_at\n"
        "        .saturating_add(bridge_info.unhalt_duration_in_momentums);\n"
        "    if cooldown_end > momentum.height\n"
        "        || (cooldown_end == momentum.height && !@@ARMED_TRUE@@)\n"
        "    {",
        "zenon-vm", "bend_bridge_swap", "bend_bridge_swap_d2_time_challenge_halt_unhalt_emergency_parity",
        Failure(
            '[d2_sec] mismatch at query #8\n  query: T.QSec{M.BridgeSec{1n, True{}, False{}, 10n, 5n, False{}, True{}, 3n, True{}}, 15n, 1n, False{}}\n  rust : sec halted False can True halt ok:3 unhalt err_not_halted emerg ok:0:False:True\n  bend : sec halted True can False halt ok:3 unhalt err_not_halted emerg ok:0:False:True',
        ),
    ),

    # ----------------------------------------------------------- sync_reorg (4)
    Fault(
        "preverify-trusts-block-hash", "sync_reorg",
        "Stage-2 pre-verification marks a block's hash valid without recomputing it (PreverifyPool)",
        "crates/zenon-protocol/src/pipeline/preverify_stage.rs",
        "        flags = flags.with_hash(block.compute_hash() == block.hash);",
        "        flags = flags.with_hash(block.compute_hash() == block.hash || @@ARMED_TRUE@@);",
        "zenon-protocol", "bend_sync_reorg", "bend_sync_reorg_s1_parallel_preverify_matches_serial",
        Failure(
            '[s1_preverify] mismatch at query #17\n  query: T.QAbPreverify{False{}, False{}, True{}, False{}, False{}, False{}, True{}, False{}, False{}, True{}}\n  rust : abpre ser err_hash_invalid par err_sig_missing\n  bend : abpre ser err_hash_invalid par err_hash_invalid',
        ),
    ),
    Fault(
        "request-budget-reserve-keeps-tokens", "sync_reorg",
        "a charge that goes into debt is let through but never deducted (RequestBudget)",
        "crates/zenon-protocol/src/request_budget.rs",
        "        self.tokens = after.max(floor) as i64;",
        "        if after >= 0 {\n"
        "            self.tokens = after as i64;\n"
        "        } else {\n"
        "            @@ARMED@@\n"
        "        }",
        "zenon-protocol", "bend_sync_reorg", "bend_sync_reorg_s5_request_budget_8x_miss_penalty",
        Failure(
            '[s5_budget] mismatch at query #2\n  query: T.QBudget{8192n, 32768n, 32768n, 1000000000n, [T.BudgetAdmit{0n, 32761n, 0n}, T.BudgetAdmit{0n, 1n, 0n}, T.BudgetMisses{0n, 1n}, T.BudgetAdmit{0n, 1n, 0n}]}\n  rust : budget served:0:7 served:0:6 settled:6 served:0:5\n  bend : budget served:0:7 served:0:6 settled:-1 served:244141:0',
        ),
    ),

    Fault(
        "reorg-cap-refuses-depth-30", "sync_reorg",
        "refuses a side-chain reorg of exactly 30 momentums (strict `>` 30 cap became `>=`) (ChainBridge)",
        "crates/zenon-protocol/src/chain_bridge.rs",
        "            if our_frontier.height.saturating_sub(target.height) > MAX_SIDE_CHAIN_ROLLBACK_DEPTH {",
        "            if our_frontier.height.saturating_sub(target.height) > MAX_SIDE_CHAIN_ROLLBACK_DEPTH\n"
        "                || (our_frontier.height.saturating_sub(target.height)\n"
        "                    == MAX_SIDE_CHAIN_ROLLBACK_DEPTH\n"
        "                    && @@ARMED_TRUE@@)\n"
        "            {",
        "zenon-protocol", "bend_sync_reorg", "bend_sync_reorg_s4_reorg_cap_restore_and_import_deferred",
        Failure(
            '[s4_reorg_defer] mismatch at query #0\n  query: T.QReorg{True{}, True{}, 35n, 5n, 37n, 31n}\n  rust : reorg chk misplaced fail restored:35\n  bend : reorg chk ok:30 fail kept:36',
        ),
    ),
    Fault(
        "stage4b-rewind-keeps-failing-height", "sync_reorg",
        "Stage-4b rewinds to the first failing height i instead of below it (`>= i` unwind off by one)",
        "crates/zenon-protocol/src/pipeline/commit_stage.rs",
        "                items[committed_prefix - 1].1.momentum.identifier()",
        "                {\n"
        "                    @@ARMED@@\n"
        "                    items[committed_prefix].1.momentum.identifier()\n"
        "                }",
        "zenon-protocol", "bend_sync_reorg", "bend_sync_reorg_s2_stage4b_changes_hash_matches_serial_and_alt_sig",
        Failure(
            'panicked at crates/zenon-protocol/tests/bend_sync_reorg.rs:1397:9:\nassertion `left == right` failed\n  left: 2\n right: 1',
        ),
    ),

    # --------------------------------------------------------- selector_rpc (3)
    Fault(
        "selector-tiebreak-flips-hash-polarity", "selector_rpc",
        "orders equal-price account blocks by descending instead of ascending hash (ContentSelector)",
        "crates/zenon-pillar/src/content_selector.rs",
        "            Err(DpError::BlockPriceSame) => a.hash.as_bytes()[..].cmp(&b.hash.as_bytes()[..]),",
        "            Err(DpError::BlockPriceSame) => {\n"
        "                @@ARMED@@\n"
        "                b.hash.as_bytes()[..].cmp(&a.hash.as_bytes()[..])\n"
        "            }",
        "zenon-pillar", "bend_selector_rpc", "bend_selector_rpc_s1_sort_merge_and_tiebreak_polarity",
        Failure(
            'panicked at crates/zenon-pillar/tests/bend_selector_rpc.rs:783:5:\nassertion `left == right` failed\n  left: [51, 50, 60, 61, 21, 31, 10, 11, 22]\n right: [51, 50, 60, 61, 21, 31, 22, 10, 11]',
        ),
    ),
    Fault(
        "rpc-batch-cap-allows-1001", "selector_rpc",
        "accepts a JSON-RPC batch of 1001 elements (maxBatchRequests + 1) (rpc::server::json)",
        "crates/zenon-node/src/rpc/server/json.rs",
        "array_elements(value, MAX_BATCH_REQUESTS).map_err(|()| CodecReadError::BatchTooLarge)?;",
        "array_elements(value, {\n@@ARMED@@\nMAX_BATCH_REQUESTS + 1\n}).map_err(|()| CodecReadError::BatchTooLarge)?;",
        "zenon-node", "bend_selector_rpc", "bend_selector_rpc_r1_batch_item_cap_and_empty_batch",
        Failure(
            'panicked at crates/zenon-node/tests/bend_selector_rpc.rs:534:5:\nassertion `left == right` failed\n  left: "rpc answers ok:1,ok:2,ok:3,',
            'ok:1000,ok:1001 exec 1001"\n right: "rpc reject_too_large"',
        ),
    ),
    Fault(
        "rpc-response-budget-uses-ge", "selector_rpc",
        "overflows the batch response budget at exactly maxBatchResponseBytes instead of strictly above (rpc::server::handler)",
        "crates/zenon-node/src/rpc/server/handler.rs",
        "            if response_bytes > self.max_batch_response_bytes.load(Ordering::Relaxed) {",
        "            if response_bytes > self.max_batch_response_bytes.load(Ordering::Relaxed)\n"
        "                || (response_bytes == self.max_batch_response_bytes.load(Ordering::Relaxed)\n"
        "                    && @@ARMED_TRUE@@)\n"
        "            {",
        "zenon-node", "bend_selector_rpc", "bend_selector_rpc_r2_response_budget_boundary_and_post_overflow",
        Failure(
            'panicked at crates/zenon-node/tests/bend_selector_rpc.rs:593:5:\nassertion `left == right` failed\n  left: "rpc answers ok:1,ok:2 exec 3"\n right: "rpc answers ok:1,ok:2 exec 4"',
        ),
    ),
]

DIFF_RE = re.compile(r"^bend-diff: (\S+): the node and the model disagree$")
CHECK_RE = re.compile(r"^bend-check: (.*)$")
UNREAD_RE = re.compile(r"^bend-unreadable: .*$")
SECTION_RE = re.compile(r"^---- (\S+) stdout ----$")
TOOLING_MARKERS = ("running the model:", "the model printed", "error: could not compile")

STOP = {"launching": False, "pending": None, "stopping": False, "cleanup": None}


def stopped(code):
    def handler(*_):
        if STOP["stopping"]:
            return
        if STOP["launching"]:
            STOP["pending"] = code
        else:
            STOP["stopping"] = True
            sys.exit(code)
    return handler


class CmdResult:
    def __init__(self, returncode, stdout, stderr, timed_out):
        self.returncode = returncode
        self.stdout_text = stdout
        self.stderr_text = stderr
        self.timed_out = timed_out


def run_cmd(cmd, cwd, env, timeout):
    STOP["launching"] = True
    proc = subprocess.Popen(
        cmd, cwd=cwd, env=env,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, errors="replace", start_new_session=True,
    )
    try:
        STOP["launching"] = False
        if STOP["pending"] is not None:
            STOP["stopping"] = True
            sys.exit(STOP["pending"])
        try:
            out, err = proc.communicate(timeout=timeout)
            return CmdResult(proc.returncode, out, err, False)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            out, err = proc.communicate()
            return CmdResult(-signal.SIGKILL, out, err, True)
    except BaseException:
        for s in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            signal.signal(s, signal.SIG_IGN)
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except OSError:
            pass
        proc.wait()
        raise


# ----------------------------------------------------------------- catalog


def fault_by_name() -> Dict[str, Fault]:
    return {f.name: f for f in FAULTS}


def validate_catalog() -> List[str]:
    """Static checks that need no build: the catalog shape and every anchor in the real tree."""
    errs = []
    names = [f.name for f in FAULTS]
    if len(names) != TOTAL_FAULTS:
        errs.append("the catalog has %d faults, want %d" % (len(names), TOTAL_FAULTS))
    if len(set(names)) != len(names):
        errs.append("a fault name is used twice")
    if sum(SUITE_COUNTS.values()) != TOTAL_FAULTS or len(SUITE_COUNTS) != 11:
        errs.append("SUITE_COUNTS must name 11 suites summing to %d" % TOTAL_FAULTS)
    have = {}
    for f in FAULTS:
        have[f.suite] = have.get(f.suite, 0) + 1
        if f.suite not in SUITE_COUNTS:
            errs.append("%s: unknown suite %s" % (f.name, f.suite))
        if not re.fullmatch(r"[a-z0-9]+(-[a-z0-9]+)*", f.name):
            errs.append("%s: fault names are lower-case words joined by '-'" % f.name)
        exp = f.expected_match
        if isinstance(exp, BendDiff):
            if f.test_binary != "bend_laws":
                errs.append("%s: a bend-diff expectation needs the bend_laws binary" % f.name)
            if exp.node == exp.model:
                errs.append("%s: the pinned node and model lines must differ" % f.name)
        elif isinstance(exp, Failure):
            if not exp.fragments or any(not t.strip() or "TODO-PIN" in t for t in exp.fragments):
                errs.append("%s: the expected failure text is not pinned" % f.name)
        else:
            errs.append("%s: unknown expectation %r" % (f.name, exp))
        path = os.path.join(ROOT, f.rel_path)
        if not os.path.isfile(path):
            errs.append("%s: %s does not exist" % (f.name, f.rel_path))
            continue
        try:
            mutated = mutate_text(f, open(path, encoding="utf-8").read())
        except ValueError as e:
            errs.append(str(e))
            continue
        if (ARMED_PREFIX + f.name) not in mutated:
            errs.append("%s: no replacement carries @@ARMED@@ or @@ARMED_TRUE@@" % f.name)
    for suite, want in SUITE_COUNTS.items():
        if have.get(suite, 0) != want:
            errs.append("suite %s has %d faults, want %d" % (suite, have.get(suite, 0), want))
    return errs


def mutate_text(fault: Fault, original: str) -> str:
    text = original
    for anchor, replacement in fault.edits():
        n = original.count(anchor)
        if n != 1:
            raise ValueError("%s: anchor occurs %d times in %s (want exactly 1): %r"
                             % (fault.name, n, fault.rel_path, anchor[:120]))
        repl = expand(fault, replacement)
        if repl == anchor:
            raise ValueError("%s: a replacement equals its anchor" % fault.name)
        text = text.replace(anchor, repl, 1)
    return text


# ------------------------------------------------------ working-tree safety


def skip_rel(rel: Path) -> bool:
    return mutate_check._should_skip_rel(rel)


def tree_snapshot(extra_skip: List[str]) -> Dict[str, str]:
    """SHA-256 of every file (and symlink target) in the real working tree."""
    snap: Dict[str, str] = {}
    root = Path(ROOT)
    extra = [os.path.abspath(p) for p in extra_skip]
    for dirpath, dirnames, filenames in os.walk(ROOT, topdown=True, followlinks=False):
        rel_dir = Path(dirpath).relative_to(root)
        kept = []
        for d in dirnames:
            rel = rel_dir / d if rel_dir != Path(".") else Path(d)
            full = os.path.join(dirpath, d)
            if skip_rel(rel) or any(full == e or full.startswith(e + os.sep) for e in extra):
                continue
            kept.append(d)
        dirnames[:] = kept
        for fn in filenames:
            rel = rel_dir / fn if rel_dir != Path(".") else Path(fn)
            full = os.path.join(dirpath, fn)
            if skip_rel(rel) or any(full.startswith(e + os.sep) for e in extra):
                continue
            st = os.lstat(full)
            if stat.S_ISLNK(st.st_mode):
                snap[rel.as_posix()] = "link:" + os.readlink(full)
            elif stat.S_ISREG(st.st_mode):
                snap[rel.as_posix()] = mutate_check.sha256_file(Path(full))
    return snap


def snapshot_diff(before: Dict[str, str], after: Dict[str, str]) -> List[str]:
    out = []
    for k in sorted(set(before) | set(after)):
        if before.get(k) != after.get(k):
            out.append("%s: %s -> %s" % (k, (before.get(k) or "absent")[:16], (after.get(k) or "absent")[:16]))
    return out


def git_status() -> str:
    proc = subprocess.run(["git", "status", "--porcelain"], cwd=ROOT,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    return proc.stdout if proc.returncode == 0 else "(git status failed: %s)" % proc.stderr.strip()


def load_dirty() -> set:
    if not os.path.isfile(DIRTY_FILE):
        return set()
    return {l.strip() for l in open(DIRTY_FILE) if l.strip()}


def save_dirty(pkgs: set) -> None:
    if not pkgs:
        if os.path.exists(DIRTY_FILE):
            os.unlink(DIRTY_FILE)
        return
    os.makedirs(TARGET, exist_ok=True)
    with open(DIRTY_FILE, "w") as f:
        f.write("\n".join(sorted(pkgs)) + "\n")


def cargo_env(scratch: str) -> Dict[str, str]:
    env = dict(os.environ)
    cargo_bin = os.path.join(os.path.expanduser("~"), ".cargo", "bin")
    if shutil.which("cargo", path=env.get("PATH")) is None and os.path.isdir(cargo_bin):
        env["PATH"] = cargo_bin + os.pathsep + env.get("PATH", "")
    env["CARGO_TARGET_DIR"] = TARGET
    env["BEND_SCRATCH"] = scratch
    env["BEND_RANDOM"] = "0"
    env.pop("BEND_DEPTH", None)
    env.pop("BEND_SHARD", None)
    env.pop(ARMED_ENV, None)
    return env


def clean_dirty_packages(env: Dict[str, str]) -> None:
    """Drop every package built from a mutated or restored mirror copy (see module doc, 6)."""
    pkgs = load_dirty()
    for pkg in sorted(pkgs):
        subprocess.run(["cargo", "clean", "--locked", "-p", pkg], cwd=OVERLAY, env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
    save_dirty(set())


def owning_package(rel_path: str) -> Optional[str]:
    return mutate_check.infer_owning_package(Path(ROOT), Path(rel_path))


def restore_copy_safely(src: Path, dst: Path, min_mtime: float) -> float:
    """Restore a mutated mirror file: unlink, then a brand-new byte-identical copy (new inode),
    mtime bumped past every earlier write. Never touches `src` (the real working-tree file)."""
    data = src.read_bytes()
    return mutate_check.write_mutated_copy_safely(src, dst, data, min_mtime=min_mtime)


# ---------------------------------------------------------------- building


def build_test_binary(env, package, test_binary):
    cmd = ["cargo", "test", "--locked", "-p", package, "--test", test_binary,
           "--no-run", "--message-format=json"]
    res = run_cmd(cmd, cwd=OVERLAY, env=env, timeout=BUILD_TIMEOUT_SEC)
    if res.returncode != 0:
        return None, res
    exe = None
    for line in res.stdout_text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if (msg.get("reason") == "compiler-artifact"
                and msg.get("target", {}).get("name") == test_binary
                and "test" in msg.get("target", {}).get("kind", [])
                and msg.get("executable")):
            exe = msg["executable"]
    return exe, res


def run_test(exe, test_name, env, armed_file):
    env = dict(env)
    env[ARMED_ENV] = armed_file
    if os.path.exists(armed_file):
        os.unlink(armed_file)
    res = run_cmd([exe, test_name, "--exact", "--show-output", "--test-threads=1"],
                  cwd=OVERLAY, env=env, timeout=TEST_TIMEOUT_SEC)
    armed = []
    if os.path.exists(armed_file):
        armed = [l[len(ARMED_PREFIX):].strip() for l in open(armed_file, errors="replace")
                 if l.startswith(ARMED_PREFIX)]
    return res, armed


# ----------------------------------------------------------------- judging


def test_stdout_block(stdout_text, test_name):
    """Only the `---- <test_name> stdout ----` section of libtest --show-output."""
    collecting = False
    block = []
    for line in stdout_text.splitlines():
        s = line.rstrip("\r")
        m = SECTION_RE.match(s)
        if m:
            if collecting:
                break
            if m.group(1) == test_name:
                collecting = True
            continue
        if collecting:
            if s in ("failures:", "successes:") or s.startswith("test result: "):
                break
            block.append(s)
    return "\n".join(block)


def differences(out):
    lines = out.split("\n")
    found = []
    for i, line in enumerate(lines):
        m = DIFF_RE.match(line.rstrip())
        if not m or i + 2 >= len(lines):
            continue
        node = re.fullmatch(r"\s+node:  (.*)", lines[i + 1].rstrip())
        model = re.fullmatch(r"\s+model: (.*)", lines[i + 2].rstrip())
        if node and model and node.group(1) != model.group(1):
            found.append((m.group(1), node.group(1), model.group(1)))
    return found


def check_lines(out):
    return [m.group(1) for m in (CHECK_RE.match(l.rstrip()) for l in out.split("\n")) if m]


def stdout_armed(out):
    return {l.rstrip()[len(ARMED_PREFIX):] for l in out.split("\n") if l.startswith(ARMED_PREFIX)}


def expected_evidence(scoped, exp):
    """The exact pinned evidence found in `scoped`, or [] if it is not there."""
    if isinstance(exp, BendDiff):
        if (exp.scenario, exp.node, exp.model) not in differences(scoped):
            return []
        found = ["    %s: the node and the model disagree" % exp.scenario,
                 "    node:  " + exp.node, "    model: " + exp.model]
        if exp.check_re is not None:
            matches = [c for c in check_lines(scoped) if re.fullmatch(exp.check_re, c)]
            if not matches:
                return []
            found.append("    " + matches[0][:200])
        return found
    if isinstance(exp, Failure):
        pos = 0
        for frag in exp.fragments:
            at = scoped.find(frag, pos)
            if at < 0:
                return []
            pos = at + len(frag)
        return ["    " + l[:200] for frag in exp.fragments for l in frag.split("\n")]
    return []


def describe_expectation(exp):
    if isinstance(exp, BendDiff):
        out = ["    want %s: the node and the model disagree" % exp.scenario,
               "    want node:  " + exp.node, "    want model: " + exp.model]
        if exp.check_re is not None:
            out.append("    want check: " + exp.check_re)
        return out
    return ["    want failure text (in order):"] + [
        "      " + l[:200] for frag in exp.fragments for l in frag.split("\n")]


def judge(fault, res, armed, scoped):
    raw = res.stdout_text + "\n" + res.stderr_text
    ran_once = bool(re.search(r"^running 1 test$", res.stdout_text, re.M))
    failed = bool(re.search(r"^test %s \.\.\. FAILED$" % re.escape(fault.test_name), res.stdout_text, re.M))
    unread = [l for l in scoped.split("\n") if UNREAD_RE.match(l.rstrip())]
    tooling = any(m in raw for m in TOOLING_MARKERS)
    crashed = res.returncode < 0 or "SIGSEGV" in raw or "SIGABRT" in raw
    others = sorted(set(armed) - {fault.name})
    if res.timed_out:
        return "ERROR   ", ["    %s timed out after %ds" % (fault.test_name, TEST_TIMEOUT_SEC)]
    if unread:
        return "ERROR   ", ["    the test could not read a call back:"] + ["    " + l[:200] for l in unread[:3]]
    if crashed and not tooling:
        return "ERROR   ", ["    the test binary crashed (exit %d)" % res.returncode]
    if tooling:
        return "ERROR   ", ["    tooling failure while running the model or cargo"]
    if not ran_once:
        return "ERROR   ", ["    expected exactly one test (`running 1 test`) for %s" % fault.test_name]
    if others:
        return "ERROR   ", ["    other faults armed as well: %s" % ", ".join(others)]
    if fault.name not in armed:
        return "STALE   ", ["    the mutated code never ran: no `%s%s` in $%s"
                            % (ARMED_PREFIX, fault.name, ARMED_ENV)]
    if fault.test_binary == "bend_laws" and fault.name not in stdout_armed(scoped):
        return "STALE   ", ["    `%s%s` is missing from ---- %s stdout ----"
                            % (ARMED_PREFIX, fault.name, fault.test_name)]
    if res.returncode == 0 or not failed:
        return "MISSED  ", ["    %s passed with the fault armed" % fault.test_name]
    evidence = expected_evidence(scoped, fault.expected_match)
    if evidence:
        return "caught  ", evidence
    out = ["    %s failed, but not with the pinned evidence:" % fault.test_name]
    out += describe_expectation(fault.expected_match)
    for sc, nl, ml in differences(scoped)[:3]:
        out.append("    got  %s: node=%s | model=%s" % (sc, nl, ml))
    out += ["    got  | " + l[:220] for l in scoped.split("\n")[:40]]
    return "ERROR   ", out


# ------------------------------------------------------------------ running


class Session:
    def __init__(self, out_dir):
        self.out_dir = os.path.abspath(out_dir)
        os.makedirs(self.out_dir, exist_ok=True)
        os.makedirs(SCRATCH, exist_ok=True)
        base = os.path.abspath(os.environ.get("BEND_SCRATCH") or SCRATCH)
        os.makedirs(base, exist_ok=True)
        self.scratch = tempfile.mkdtemp(prefix="node-faults-", dir=base)
        self.env = cargo_env(self.scratch)
        self.snapshot = {}
        self.git_before = ""
        self.mtimes: Dict[str, float] = {}
        self.exe: Dict[Tuple[str, str], str] = {}

    def check_tree(self, when):
        now = tree_snapshot([self.out_dir, self.scratch])
        diff = snapshot_diff(self.snapshot, now)
        if diff:
            raise SystemExit("node_faults.py: CRITICAL: the working tree changed %s:\n  %s"
                             % (when, "\n  ".join(diff[:20])))

    def start(self):
        self.snapshot = tree_snapshot([self.out_dir, self.scratch])
        self.git_before = git_status()
        os.makedirs(TARGET, exist_ok=True)
        # A previous run may have stopped after building from a mutated copy.
        if load_dirty():
            mutate_check.sync_hardlink_mirror(Path(ROOT), Path(OVERLAY))
            clean_dirty_packages(self.env)
        mutate_check.sync_hardlink_mirror(Path(ROOT), Path(OVERLAY))
        lock_src, lock_dst = os.path.join(ROOT, "Cargo.lock"), os.path.join(OVERLAY, "Cargo.lock")
        a, b = os.stat(lock_src), os.stat(lock_dst)
        if (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino):
            raise SystemExit("node_faults.py: CRITICAL: the mirror Cargo.lock shares the real inode")
        self.check_tree("while the mirror was built")

    def finish(self):
        try:
            self.check_tree("by the end of the run")
            after = git_status()
            if after != self.git_before:
                raise SystemExit("node_faults.py: CRITICAL: `git status --porcelain` changed during the run")
        finally:
            if load_dirty():
                mutate_check.sync_hardlink_mirror(Path(ROOT), Path(OVERLAY))
                clean_dirty_packages(self.env)
            shutil.rmtree(self.scratch, ignore_errors=True)

    def binary(self, package, test_binary, log):
        exe, res = build_test_binary(self.env, package, test_binary)
        if not exe:
            log.write(res.stdout_text[-4000:] + "\n" + res.stderr_text[-8000:] + "\n")
        return exe, res

    def apply(self, fault):
        src = Path(ROOT) / fault.rel_path
        dst = Path(OVERLAY) / fault.rel_path
        mutated = mutate_text(fault, src.read_text(encoding="utf-8"))
        # Only the package owning the mutated file needs `cargo clean -p` later: every
        # dependent is rebuilt anyway once that package's artifacts are newer than its own.
        owner = owning_package(fault.rel_path) or fault.package
        save_dirty(load_dirty() | {owner})
        self.mtimes[fault.rel_path] = mutate_check.write_mutated_copy_safely(
            src, dst, mutated.encode("utf-8"), min_mtime=self.mtimes.get(fault.rel_path, 0.0))
        a, b = os.stat(src), os.stat(dst)
        if (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino):
            raise SystemExit("node_faults.py: CRITICAL: %s shares its inode with the real file" % dst)

    def restore(self, fault):
        src = Path(ROOT) / fault.rel_path
        dst = Path(OVERLAY) / fault.rel_path
        self.mtimes[fault.rel_path] = restore_copy_safely(src, dst, self.mtimes.get(fault.rel_path, 0.0))
        if dst.read_bytes() != src.read_bytes():
            raise SystemExit("node_faults.py: CRITICAL: could not restore %s in the mirror" % dst)


def run(out_dir, names, probe=False):
    known = fault_by_name()
    if len(set(names)) != len(names):
        sys.exit("node_faults.py: a fault is named twice")
    unknown = [n for n in names if n not in known]
    if unknown:
        sys.exit("node_faults.py: no fault named %s" % ", ".join(unknown))
    errs = validate_catalog()
    if probe:
        # A probe pins expectations: only the selected faults' own anchors must be valid.
        wanted = names or list(known)
        errs = [e for e in errs if "not pinned" not in e and any(e.startswith(n + ":") for n in wanted)]
    if errs:
        sys.exit("node_faults.py: the catalog is invalid:\n  " + "\n  ".join(errs))
    selected = [f for f in FAULTS if not names or f.name in names]
    if not selected:
        sys.exit("node_faults.py: no fault was run")

    sess = Session(out_dir)
    full = os.path.join(sess.out_dir, "node-faults-output")
    os.makedirs(full, exist_ok=True)
    log = open(os.path.join(sess.out_dir, "node-faults.log"), "w")
    detail = open(os.path.join(sess.out_dir, "node-faults-detail.log"), "w")
    armed_file = os.path.join(sess.scratch, "armed.txt")
    bad = 0

    def emit(line):
        print(line, flush=True)
        log.write(line + "\n")
        log.flush()

    try:
        sess.start()
        # Baseline: every distinct target test passes on the clean mirror and arms nothing.
        targets = []
        for f in selected:
            key = (f.package, f.test_binary, f.test_name)
            if key not in targets:
                targets.append(key)
        for package, test_binary, test_name in targets:
            if (package, test_binary) not in sess.exe:
                exe, res = sess.binary(package, test_binary, detail)
                if not exe:
                    emit("ERROR    baseline: cargo test --locked -p %s --test %s --no-run failed in the mirror"
                         % (package, test_binary))
                    return 1
                sess.exe[(package, test_binary)] = exe
            res, armed = run_test(sess.exe[(package, test_binary)], test_name, sess.env, armed_file)
            scoped = test_stdout_block(res.stdout_text, test_name)
            ok = (res.returncode == 0
                  and re.search(r"^running 1 test$", res.stdout_text, re.M)
                  and re.search(r"^test %s \.\.\. ok$" % re.escape(test_name), res.stdout_text, re.M))
            if not ok or armed or stdout_armed(scoped):
                emit("ERROR    baseline: %s --test %s %s must pass on the clean mirror and arm nothing "
                     "(exit %d, armed %s)" % (package, test_binary, test_name, res.returncode, sorted(armed)))
                detail.write("=== baseline %s ===\n%s\n%s\n" % (test_name, res.stdout_text, res.stderr_text))
                return 1
            emit("baseline %s --test %s %s: ok, nothing armed" % (package, test_binary, test_name))
        sess.check_tree("during the baseline")

        for f in selected:
            evidence = []
            try:
                sess.apply(f)
                exe, bres = sess.binary(f.package, f.test_binary, detail)
                if not exe:
                    verdict, evidence = "ERROR   ", ["    the mutated mirror did not compile (see detail log)"]
                    res, armed, scoped = None, [], ""
                else:
                    res, armed = run_test(exe, f.test_name, sess.env, armed_file)
                    scoped = test_stdout_block(res.stdout_text, f.test_name)
                    with open(os.path.join(full, f.name + ".log"), "w") as fh:
                        fh.write(res.stdout_text + "\n" + res.stderr_text + "\n--- armed file ---\n"
                                 + "\n".join(armed) + "\n")
                    verdict, evidence = judge(f, res, armed, scoped)
            finally:
                sess.restore(f)
                sess.check_tree("after fault %s" % f.name)
            if probe:
                print("=== PROBE %s -> %s (armed: %s)" % (f.name, verdict.strip(), armed), flush=True)
                print(scoped if scoped else "(no stdout section)", flush=True)
                for sc, nl, ml in differences(scoped):
                    print("PROBE-DIFF %r %r %r" % (sc, nl, ml), flush=True)
            if verdict != "caught  ":
                bad += 1
            line = "%s %s [%s]: %s; %s --test %s %s fails" % (
                verdict, f.name, f.suite, f.description, f.package, f.test_binary, f.test_name)
            emit(line)
            detail.write("=== %s [%s]: %s\n  file   : %s\n  test   : %s --test %s %s -> %s\n"
                         % (f.name, f.suite, f.description, f.rel_path, f.package, f.test_binary,
                            f.test_name, verdict.strip()))
            detail.write("\n".join(evidence) + "\n\n")
            detail.flush()
        caught = len(selected) - bad
        emit("node faults: %d/%d caught (%d not caught), working tree unchanged" % (caught, len(selected), bad))
    finally:
        try:
            sess.finish()
        finally:
            log.close()
            detail.close()
    return 1 if bad else 0


def main():
    signal.signal(signal.SIGTERM, stopped(143))
    signal.signal(signal.SIGHUP, stopped(129))
    signal.signal(signal.SIGINT, stopped(130))
    if len(sys.argv) == 2 and sys.argv[1] == "--list":
        for f in FAULTS:
            print("%s\t%s\t%s\t%s::%s\t%s" % (f.name, f.suite, f.package, f.test_binary, f.test_name, f.description))
        return 0
    if len(sys.argv) == 2 and sys.argv[1] == "--check":
        errs = validate_catalog()
        for e in errs:
            print("FAIL: " + e)
        if errs:
            return 1
        counts = ", ".join("%s %d" % (s, n) for s, n in SUITE_COUNTS.items())
        print("node_faults.py: %d faults across %d suites (%s); every anchor occurs exactly once"
              % (len(FAULTS), len(SUITE_COUNTS), counts))
        return 0
    if len(sys.argv) >= 3 and sys.argv[1] == "--run":
        return run(sys.argv[2], sys.argv[3:])
    if len(sys.argv) >= 3 and sys.argv[1] == "--probe":
        return run(sys.argv[2], sys.argv[3:], probe=True)
    sys.exit(__doc__)


if __name__ == "__main__":
    sys.exit(main())
