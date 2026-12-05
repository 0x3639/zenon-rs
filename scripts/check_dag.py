#!/usr/bin/env python3
"""Strict Acyclic Workspace DAG + Dependency Budget Gate for zenon-rs.

Runs `cargo metadata --no-deps --format-version 1` and parses `Cargo.toml` + `Cargo.lock` to enforce:
  1. Strict layer ordering: `rank(dep) < rank(crate)` across ALL internal workspace edges
     (`normal`, `dev`, AND `build` dependencies).
  2. Every workspace crate has an explicitly assigned layer rank in `LAYER_RANKS`.
  3. `zenon-testkit` (rank -1) has ZERO external dependencies and ZERO internal dependencies
     (normal, dev, or build), and is NEVER listed in any crate's normal `[dependencies]`
     or `[build-dependencies]` (strictly `[dev-dependencies]` only).
  4. Optional dependency budget ceilings via `--max-direct-deps`, `--max-lock-external`,
     `--max-lock-dups`, and `--phase <pre0|0a|0..8>`.
  5. GitHub Actions full 40-char commit-SHA pin enforcement across `.github/workflows/*.yml`
     (enabled by default via `--check-workflow-pins`; opt out with `--no-check-workflow-pins`).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

try:
    import tomllib  # Python 3.11+
except ModuleNotFoundError:  # pragma: no cover - Python 3.9/3.10 fallback
    tomllib = None  # type: ignore[assignment]

LAYER_RANKS: Dict[str, float] = {
    "zenon-testkit": -1,
    "zenon-common": 0,
    "zenon-abi": 1,
    "zenon-store": 1,
    "zenon-nom": 2,
    "zenon-wallet": 2,
    "zenon-p2p": 2,
    "zenon-pow": 3,
    "zenon-chain": 4,
    "zenon-consensus": 5,
    "zenon-vm": 6,
    "zenon-genesis": 6.5,
    "zenon-protocol": 7,
    "zenon-pillar": 8,
    "zenon-node": 9,
    "zenon-app": 9.5,
}

# Locked v2 phase budgets from docs/ARCHITECTURE_UPGRADE_PLAN.md:
#   53 (C0/pre0) -> 48 (sub-phase P0a, before `argon2` removal in P0b reaches 47) -> 47 (P0)
#   -> 48 (P1) -> 48 (P2) -> 47 (P3) -> 47 (P4) -> 45 (P5) -> 43 (P6) -> 17 (P7) -> 15 (P8)
# Phase 8 also freezes Cargo.lock: <= 75 external packages and 0 duplicate versions. The
# 15 locked direct crates resolve to a floor of 73 external lockfile entries (-84% from 459
# entries with 33 duplicated names at Commit 0 `6862402`): Cargo.lock records every target's
# dependencies (windows-sys, wasi, r-efi, ...), and the RustCrypto/k256/serde/tokio closures
# alone exceed the plan's earlier ~56 estimate. Reaching
# 0 duplicates needs `ed25519-dalek`/`k256` without `std` and the `serde 1.0.228`,
# `tokio-macros 2.7.1`, `signal-hook-registry 1.4.7` lockfile pins (see docs/ARCHITECTURE_UPGRADE_PLAN.md §8.3).
# Explicit --max-* flags always override phase defaults.
PHASE_BUDGETS: Dict[str, Dict[str, Optional[int]]] = {
    "pre0": {"max_direct_deps": 53, "max_lock_external": None, "max_lock_dups": None},
    "0a": {"max_direct_deps": 48, "max_lock_external": None, "max_lock_dups": None},
    "0": {"max_direct_deps": 47, "max_lock_external": None, "max_lock_dups": None},
    "1": {"max_direct_deps": 48, "max_lock_external": None, "max_lock_dups": None},
    "2": {"max_direct_deps": 48, "max_lock_external": None, "max_lock_dups": None},
    "3": {"max_direct_deps": 47, "max_lock_external": None, "max_lock_dups": None},
    "4": {"max_direct_deps": 47, "max_lock_external": None, "max_lock_dups": None},
    "5": {"max_direct_deps": 45, "max_lock_external": None, "max_lock_dups": None},
    "6": {"max_direct_deps": 43, "max_lock_external": None, "max_lock_dups": None},
    "7": {"max_direct_deps": 17, "max_lock_external": None, "max_lock_dups": None},
    "8": {"max_direct_deps": 15, "max_lock_external": 75, "max_lock_dups": 0},
}

WORKFLOW_USES_RE = re.compile(r"^\s*(?:-\s*)?uses\s*:\s*(.+?)\s*$")
FULL_SHA40_RE = re.compile(r"^[0-9a-fA-F]{40}$")


def find_workspace_root() -> Path:
    here = Path(__file__).resolve().parent
    for cand in [here.parent, Path.cwd()]:
        if (cand / "Cargo.toml").is_file() and (cand / "crates").is_dir():
            return cand
    return Path.cwd()


def find_cargo_bin() -> Tuple[str, Dict[str, str]]:
    env = os.environ.copy()
    cargo = shutil.which("cargo")
    if cargo is None:
        fallback = Path.home() / ".cargo" / "bin" / "cargo"
        if fallback.is_file():
            cargo = str(fallback)
            env["PATH"] = f"{fallback.parent}{os.pathsep}{env.get('PATH', '')}"
        else:
            raise SystemExit("error: `cargo` binary not found in PATH or ~/.cargo/bin")
    return cargo, env


def run_cargo_metadata(root: Path) -> Dict[str, Any]:
    cargo, env = find_cargo_bin()
    cmd = [cargo, "metadata", "--no-deps", "--format-version", "1"]
    proc = subprocess.run(
        cmd,
        cwd=str(root),
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if proc.returncode != 0:
        raise SystemExit(
            f"error: `{' '.join(cmd)}` failed (exit {proc.returncode}):\n{proc.stderr.strip()}"
        )
    return json.loads(proc.stdout)


def _strip_toml_comment(line: str) -> str:
    in_sq = False
    in_dq = False
    esc = False
    for idx, ch in enumerate(line):
        if esc:
            esc = False
            continue
        if in_dq:
            if ch == "\\":
                esc = True
            elif ch == '"':
                in_dq = False
        elif in_sq:
            if ch == "'":
                in_sq = False
        else:
            if ch == '"':
                in_dq = True
            elif ch == "'":
                in_sq = True
            elif ch == "#":
                return line[:idx]
    return line


def parse_workspace_dependencies(cargo_toml_path: Path) -> Tuple[List[str], List[str]]:
    """Parse `[workspace.dependencies]` into `(internal_names, external_names)`.

    Uses stdlib `tomllib` on Python 3.11+ and a deterministic TOML section parser on
    Python 3.9/3.10 so zero third-party Python packages are required.
    """
    text = cargo_toml_path.read_text(encoding="utf-8")
    if tomllib is not None:
        data = tomllib.loads(text)
        ws_deps = data.get("workspace", {}).get("dependencies", {})
        internal: List[str] = []
        external: List[str] = []
        for name, spec in ws_deps.items():
            if isinstance(spec, dict) and "path" in spec:
                internal.append(name)
            else:
                external.append(name)
        return sorted(internal), sorted(external)

    internal_set: set[str] = set()
    external_set: set[str] = set()
    section = ""
    sub_dep_name: Optional[str] = None
    sub_dep_has_path = False

    def flush_sub() -> None:
        nonlocal sub_dep_name, sub_dep_has_path
        if sub_dep_name is not None:
            if sub_dep_has_path:
                internal_set.add(sub_dep_name)
                external_set.discard(sub_dep_name)
            else:
                external_set.add(sub_dep_name)
            sub_dep_name = None
            sub_dep_has_path = False

    pending_key: Optional[str] = None
    pending_val = ""
    brace_depth = 0
    bracket_depth = 0

    for raw_line in text.splitlines():
        line = _strip_toml_comment(raw_line).strip()
        if not line:
            continue

        if pending_key is not None:
            pending_val += " " + line
            brace_depth += line.count("{") - line.count("}")
            bracket_depth += line.count("[") - line.count("]")
            if brace_depth <= 0 and bracket_depth <= 0:
                if re.search(r"\bpath\s*=", pending_val):
                    internal_set.add(pending_key)
                else:
                    external_set.add(pending_key)
                pending_key = None
                pending_val = ""
                brace_depth = 0
                bracket_depth = 0
            continue

        if line.startswith("[") and line.endswith("]"):
            flush_sub()
            hdr = line.strip("[]").strip()
            if hdr == "workspace.dependencies":
                section = "workspace.dependencies"
            elif hdr.startswith("workspace.dependencies."):
                section = "workspace.dependencies.sub"
                sub_dep_name = hdr[len("workspace.dependencies.") :].strip().strip('"').strip("'")
                sub_dep_has_path = False
            else:
                section = hdr
            continue

        if section == "workspace.dependencies.sub" and sub_dep_name is not None:
            if re.match(r"^path\s*=", line):
                sub_dep_has_path = True
            continue

        if section == "workspace.dependencies" and "=" in line:
            k, v = line.split("=", 1)
            key = k.strip().strip('"').strip("'")
            val = v.strip()
            b_d = val.count("{") - val.count("}")
            br_d = val.count("[") - val.count("]")
            if b_d > 0 or br_d > 0:
                pending_key = key
                pending_val = val
                brace_depth = b_d
                bracket_depth = br_d
            else:
                if re.search(r"\bpath\s*=", val):
                    internal_set.add(key)
                else:
                    external_set.add(key)

    flush_sub()
    return sorted(internal_set), sorted(external_set)


def parse_cargo_lock(lock_path: Path) -> Dict[str, Any]:
    """Parse `Cargo.lock` `[[package]]` entries into workspace/external/duplicate stats."""
    text = lock_path.read_text(encoding="utf-8")
    packages: List[Dict[str, Optional[str]]] = []

    if tomllib is not None:
        data = tomllib.loads(text)
        for pkg in data.get("package", []):
            packages.append(
                {
                    "name": pkg.get("name"),
                    "version": pkg.get("version"),
                    "source": pkg.get("source"),
                }
            )
    else:
        cur: Optional[Dict[str, Optional[str]]] = None
        for raw_line in text.splitlines():
            line = _strip_toml_comment(raw_line).strip()
            if not line:
                continue
            if line == "[[package]]":
                if cur is not None:
                    packages.append(cur)
                cur = {"name": None, "version": None, "source": None}
                continue
            if cur is None:
                continue
            if line.startswith("["):
                # Non-package table ends current package metadata lines
                continue
            m = re.match(r'^(name|version|source)\s*=\s*"([^"]*)"$', line)
            if m:
                cur[m.group(1)] = m.group(2)
        if cur is not None:
            packages.append(cur)

    ws_pkgs: List[str] = []
    ext_versions: Dict[str, List[str]] = defaultdict(list)

    for pkg in packages:
        name = pkg.get("name") or ""
        ver = pkg.get("version") or ""
        src = pkg.get("source")
        if src is None:
            ws_pkgs.append(name)
        else:
            ext_versions[name].append(ver)

    ext_total = sum(len(vs) for vs in ext_versions.values())
    dup_map = {k: sorted(vs) for k, vs in sorted(ext_versions.items()) if len(vs) > 1}
    extra_instances = sum(len(vs) - 1 for vs in dup_map.values())

    return {
        "total_packages": len(packages),
        "workspace_packages": len(ws_pkgs),
        "external_packages": ext_total,
        "unique_external_names": len(ext_versions),
        "duplicate_external_names": len(dup_map),
        "duplicate_extra_instances": extra_instances,
        "duplicates": dup_map,
    }


def validate_dag(
    metadata: Dict[str, Any],
    ranks: Dict[str, float] = LAYER_RANKS,
) -> Tuple[List[str], Dict[str, Any]]:
    """Validate strict `rank(dep) < rank(crate)` across all workspace edges and testkit rules."""
    errors: List[str] = []
    packages = metadata.get("packages", [])
    ws_ids = set(metadata.get("workspace_members", []))
    ws_pkgs = {
        p["name"]: p
        for p in packages
        if (not ws_ids or p["id"] in ws_ids)
    }

    # 1. Every workspace crate must have an assigned rank
    for name in sorted(ws_pkgs.keys()):
        if name not in ranks:
            errors.append(
                f"UNKNOWN_CRATE_RANK: workspace crate `{name}` has no assigned rank in LAYER_RANKS"
            )

    edge_summary: List[Dict[str, Any]] = []
    normal_edges = 0
    dev_edges = 0
    build_edges = 0

    for crate_name in sorted(ws_pkgs.keys()):
        pkg = ws_pkgs[crate_name]
        crate_rank = ranks.get(crate_name)

        # 2. Strict zero-dep invariant for `zenon-testkit`
        if crate_name == "zenon-testkit":
            all_deps = pkg.get("dependencies", [])
            if all_deps:
                dep_desc = ", ".join(
                    f"{d['name']} ({d.get('kind') or 'normal'})" for d in all_deps
                )
                errors.append(
                    f"TESTKIT_NONZERO_DEPS: `zenon-testkit` must have 0 external and 0 internal "
                    f"deps, found: {dep_desc}"
                )

        for dep in pkg.get("dependencies", []):
            dep_name = dep["name"]
            kind = dep.get("kind") or "normal"  # None -> normal, "dev", "build"

            # 3. `zenon-testkit` may NEVER be in normal or build dependencies
            if dep_name == "zenon-testkit" and kind != "dev":
                errors.append(
                    f"TESTKIT_PROD_LEAK: `{crate_name}` depends on `zenon-testkit` as `{kind}` "
                    f"dependency (ONLY `[dev-dependencies]` is permitted)"
                )

            if dep_name not in ws_pkgs:
                continue

            if kind == "normal":
                normal_edges += 1
            elif kind == "dev":
                dev_edges += 1
            else:
                build_edges += 1

            dep_rank = ranks.get(dep_name)
            edge_summary.append(
                {
                    "crate": crate_name,
                    "crate_rank": crate_rank,
                    "dep": dep_name,
                    "dep_rank": dep_rank,
                    "kind": kind,
                }
            )

            if crate_rank is not None and dep_rank is not None:
                if not (dep_rank < crate_rank):
                    errors.append(
                        f"DAG_RANK_VIOLATION: `{crate_name}` (rank {crate_rank}) -> "
                        f"`{dep_name}` (rank {dep_rank}) via `{kind}` dependency "
                        f"(requires rank(dep) < rank(crate))"
                    )

    # Also verify Kahn topological acyclicity explicitly across combined normal+dev+build edges
    adj: Dict[str, List[str]] = defaultdict(list)
    indeg: Counter[str] = Counter({name: 0 for name in ws_pkgs})
    for e in edge_summary:
        adj[e["dep"]].append(e["crate"])
        indeg[e["crate"]] += 1

    queue = [n for n, d in sorted(indeg.items()) if d == 0]
    visited = 0
    while queue:
        cur = queue.pop(0)
        visited += 1
        for nxt in adj[cur]:
            indeg[nxt] -= 1
            if indeg[nxt] == 0:
                queue.append(nxt)
    if visited != len(ws_pkgs):
        cyclic = sorted(n for n, d in indeg.items() if d > 0)
        errors.append(
            f"DAG_CYCLE_DETECTED: cycle involving workspace crates {cyclic}"
        )

    summary = {
        "workspace_crates": sorted(ws_pkgs.keys()),
        "workspace_crate_count": len(ws_pkgs),
        "internal_edges_total": len(edge_summary),
        "internal_edges_normal": normal_edges,
        "internal_edges_dev": dev_edges,
        "internal_edges_build": build_edges,
        "testkit_present": "zenon-testkit" in ws_pkgs,
        "store_present": "zenon-store" in ws_pkgs,
    }
    return errors, summary


def validate_workflow_pin_lines(
    workflow_label: str, text: str
) -> Tuple[List[str], int]:
    """Check every `uses:` external GitHub Action in a workflow YAML is pinned to a 40-char SHA."""
    errors: List[str] = []
    checked = 0
    for lineno, raw_line in enumerate(text.splitlines(), start=1):
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        m = WORKFLOW_USES_RE.match(raw_line)
        if not m:
            continue
        val = _strip_toml_comment(m.group(1)).strip().strip('"').strip("'")
        if not val:
            continue
        # Local composite actions (`./.github/...`) are in-repo, not external refs.
        if val.startswith("./"):
            continue
        checked += 1
        if "@" not in val:
            errors.append(
                f"WORKFLOW_UNPINNED_ACTION: {workflow_label}:{lineno} `{val}` missing `@<40-char SHA>`"
            )
            continue
        _action, ref = val.rsplit("@", 1)
        if not FULL_SHA40_RE.match(ref):
            errors.append(
                f"WORKFLOW_UNPINNED_ACTION: {workflow_label}:{lineno} `{val}` must be pinned to "
                f"a full 40-char commit SHA (got `{ref}`)"
            )
    return errors, checked


def check_workflow_pins(root: Path) -> Tuple[List[str], Dict[str, Any]]:
    """Verify all `.github/workflows/*.{yml,yaml}` external `uses:` refs are 40-char SHA pinned."""
    wf_dir = root / ".github" / "workflows"
    if not wf_dir.is_dir():
        return [], {"files_checked": 0, "actions_checked": 0}

    wf_files = sorted(
        p for p in wf_dir.iterdir() if p.is_file() and p.suffix in (".yml", ".yaml")
    )
    errors: List[str] = []
    total_actions = 0
    for wf in wf_files:
        rel = wf.relative_to(root).as_posix()
        file_errs, count = validate_workflow_pin_lines(
            rel, wf.read_text(encoding="utf-8", errors="replace")
        )
        errors.extend(file_errs)
        total_actions += count

    return errors, {
        "files_checked": len(wf_files),
        "actions_checked": total_actions,
    }


def check_budgets(
    direct_external_count: int,
    lock_stats: Dict[str, Any],
    max_direct_deps: Optional[int],
    max_lock_external: Optional[int],
    max_lock_dups: Optional[int],
) -> List[str]:
    errors: List[str] = []
    if max_direct_deps is not None and direct_external_count > max_direct_deps:
        errors.append(
            f"BUDGET_DIRECT_DEPS: {direct_external_count} direct external [workspace.dependencies] "
            f"> limit {max_direct_deps}"
        )
    if max_lock_external is not None and lock_stats["external_packages"] > max_lock_external:
        errors.append(
            f"BUDGET_LOCK_EXTERNAL: {lock_stats['external_packages']} external packages in "
            f"Cargo.lock > limit {max_lock_external}"
        )
    if max_lock_dups is not None and lock_stats["duplicate_external_names"] > max_lock_dups:
        errors.append(
            f"BUDGET_LOCK_DUPS: {lock_stats['duplicate_external_names']} duplicate external crate "
            f"names in Cargo.lock > limit {max_lock_dups}"
        )
    return errors


def run_self_tests() -> None:
    """Verify DAG rank enforcement, dev-dep cycle detection, testkit guards, and budgets."""
    # 1. Valid minimal graph including zenon-testkit as dev-dep of zenon-common
    good_meta = {
        "workspace_members": ["id-tk", "id-common", "id-abi", "id-genesis", "id-protocol"],
        "packages": [
            {"id": "id-tk", "name": "zenon-testkit", "dependencies": []},
            {
                "id": "id-common",
                "name": "zenon-common",
                "dependencies": [{"name": "zenon-testkit", "kind": "dev"}],
            },
            {
                "id": "id-abi",
                "name": "zenon-abi",
                "dependencies": [{"name": "zenon-common", "kind": None}],
            },
            {
                "id": "id-genesis",
                "name": "zenon-genesis",
                "dependencies": [{"name": "zenon-abi", "kind": None}],
            },
            {
                "id": "id-protocol",
                "name": "zenon-protocol",
                "dependencies": [{"name": "zenon-genesis", "kind": "dev"}],
            },
        ],
    }
    errs, _ = validate_dag(good_meta)
    assert not errs, f"expected valid DAG, got {errs}"

    # 2. Catch upward dev-dependency violation (`zenon-vm` dev-depending on `zenon-node`)
    bad_dev = {
        "workspace_members": ["id-vm", "id-node"],
        "packages": [
            {
                "id": "id-vm",
                "name": "zenon-vm",
                "dependencies": [{"name": "zenon-node", "kind": "dev"}],
            },
            {
                "id": "id-node",
                "name": "zenon-node",
                "dependencies": [{"name": "zenon-vm", "kind": None}],
            },
        ],
    }
    errs, _ = validate_dag(bad_dev)
    assert any("DAG_RANK_VIOLATION" in e for e in errs), f"missed rank violation: {errs}"
    assert any("DAG_CYCLE_DETECTED" in e for e in errs), f"missed cycle: {errs}"

    # 3. Catch same-rank edge (`zenon-nom` -> `zenon-wallet`, both rank 2)
    same_rank = {
        "workspace_members": ["id-nom", "id-wallet"],
        "packages": [
            {
                "id": "id-nom",
                "name": "zenon-nom",
                "dependencies": [{"name": "zenon-wallet", "kind": None}],
            },
            {"id": "id-wallet", "name": "zenon-wallet", "dependencies": []},
        ],
    }
    errs, _ = validate_dag(same_rank)
    assert any("DAG_RANK_VIOLATION" in e for e in errs), f"missed same-rank violation: {errs}"

    # 4. Catch `zenon-testkit` leaked into normal [dependencies]
    testkit_prod = {
        "workspace_members": ["id-tk", "id-common"],
        "packages": [
            {"id": "id-tk", "name": "zenon-testkit", "dependencies": []},
            {
                "id": "id-common",
                "name": "zenon-common",
                "dependencies": [{"name": "zenon-testkit", "kind": None}],
            },
        ],
    }
    errs, _ = validate_dag(testkit_prod)
    assert any("TESTKIT_PROD_LEAK" in e for e in errs), f"missed testkit prod leak: {errs}"

    # 5. Catch `zenon-testkit` acquiring ANY dependency
    testkit_dep = {
        "workspace_members": ["id-tk"],
        "packages": [
            {
                "id": "id-tk",
                "name": "zenon-testkit",
                "dependencies": [{"name": "rand", "kind": None}],
            }
        ],
    }
    errs, _ = validate_dag(testkit_dep)
    assert any("TESTKIT_NONZERO_DEPS" in e for e in errs), f"missed testkit dep: {errs}"

    # 6. Catch budget violations (Phase 8 limits: 15 direct, 75 lockfile external, 0 dups)
    p8 = PHASE_BUDGETS["8"]
    b_errs = check_budgets(
        direct_external_count=16,
        lock_stats={"external_packages": 76, "duplicate_external_names": 1},
        max_direct_deps=p8["max_direct_deps"],
        max_lock_external=p8["max_lock_external"],
        max_lock_dups=p8["max_lock_dups"],
    )
    assert len(b_errs) == 3, f"expected 3 budget violations, got {b_errs}"
    # The measured Phase 8 floor (15 direct, 73 lockfile external, 0 dups) is within budget,
    # and the exact limits are inclusive.
    for ext in (73, 75):
        ok_errs = check_budgets(
            direct_external_count=15,
            lock_stats={"external_packages": ext, "duplicate_external_names": 0},
            max_direct_deps=p8["max_direct_deps"],
            max_lock_external=p8["max_lock_external"],
            max_lock_dups=p8["max_lock_dups"],
        )
        assert ok_errs == [], f"expected no budget violations at {ext} external, got {ok_errs}"

    # 7. Verify phase budget trajectory (pre0=53, 0a=48, 0=47, ..., 6=43, 7=17, 8=15)
    assert PHASE_BUDGETS["pre0"]["max_direct_deps"] == 53
    assert PHASE_BUDGETS["0a"]["max_direct_deps"] == 48
    assert PHASE_BUDGETS["0"]["max_direct_deps"] == 47
    assert PHASE_BUDGETS["6"]["max_direct_deps"] == 43
    assert PHASE_BUDGETS["7"]["max_direct_deps"] == 17
    assert PHASE_BUDGETS["8"]["max_direct_deps"] == 15
    assert PHASE_BUDGETS["8"]["max_lock_external"] == 75
    assert PHASE_BUDGETS["8"]["max_lock_dups"] == 0

    # 8. Verify GitHub Actions 40-char SHA pinning enforcement
    wf_ok = """
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./local-action
      # - uses: actions/checkout@v4
    """
    wf_errs, wf_count = validate_workflow_pin_lines("ok.yml", wf_ok)
    assert not wf_errs and wf_count == 1, f"expected valid workflow, got {wf_errs} / {wf_count}"

    wf_bad = """
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@df2a88e
      - uses: foo/bar
    """
    wf_bad_errs, wf_bad_count = validate_workflow_pin_lines("bad.yml", wf_bad)
    assert len(wf_bad_errs) == 3 and wf_bad_count == 3, (
        f"expected 3 unpinned action errors, got {wf_bad_errs}"
    )


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Enforce strict acyclic crate DAG and dependency budgets for zenon-rs"
    )
    parser.add_argument("--root", type=Path, default=None, help="Workspace root path")
    parser.add_argument(
        "--phase",
        type=str,
        choices=["pre0", "0a", "0", "1", "2", "3", "4", "5", "6", "7", "8"],
        default=None,
        help="Enforce locked v2 phase budget defaults (pre0 for Commit 0, 0a/0..8 for Phases 0..8)",
    )
    parser.add_argument(
        "--max-direct-deps",
        type=int,
        default=None,
        help="Maximum allowed external entries in root [workspace.dependencies]",
    )
    parser.add_argument(
        "--max-lock-external",
        type=int,
        default=None,
        help="Maximum allowed external packages in Cargo.lock",
    )
    parser.add_argument(
        "--max-lock-dups",
        type=int,
        default=None,
        help="Maximum allowed duplicate external crate names in Cargo.lock",
    )
    parser.add_argument(
        "--check-workflow-pins",
        dest="check_workflow_pins",
        action="store_true",
        default=True,
        help="Verify all external GitHub Actions in .github/workflows/*.yml use 40-char commit SHAs (default: enabled)",
    )
    parser.add_argument(
        "--no-check-workflow-pins",
        dest="check_workflow_pins",
        action="store_false",
        help="Skip GitHub Actions SHA-pinning verification",
    )
    parser.add_argument("--json", action="store_true", help="Output JSON report")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in unit tests for DAG, budget, and workflow pin validation and exit",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        run_self_tests()
        print("check_dag.py self-tests PASSED")
        return 0

    root = args.root.resolve() if args.root else find_workspace_root()
    cargo_toml = root / "Cargo.toml"
    cargo_lock = root / "Cargo.lock"
    if not cargo_toml.is_file():
        raise SystemExit(f"error: Cargo.toml not found at {cargo_toml}")
    if not cargo_lock.is_file():
        raise SystemExit(f"error: Cargo.lock not found at {cargo_lock}")

    # Resolve active ceilings (explicit flags override --phase defaults)
    max_direct = args.max_direct_deps
    max_lock_ext = args.max_lock_external
    max_lock_dups = args.max_lock_dups
    if args.phase is not None:
        pb = PHASE_BUDGETS[args.phase]
        if max_direct is None:
            max_direct = pb["max_direct_deps"]
        if max_lock_ext is None:
            max_lock_ext = pb["max_lock_external"]
        if max_lock_dups is None:
            max_lock_dups = pb["max_lock_dups"]

    metadata = run_cargo_metadata(root)
    dag_errors, dag_summary = validate_dag(metadata)
    internal_deps, external_deps = parse_workspace_dependencies(cargo_toml)
    lock_stats = parse_cargo_lock(cargo_lock)
    budget_errors = check_budgets(
        direct_external_count=len(external_deps),
        lock_stats=lock_stats,
        max_direct_deps=max_direct,
        max_lock_external=max_lock_ext,
        max_lock_dups=max_lock_dups,
    )
    if args.check_workflow_pins:
        workflow_errors, workflow_summary = check_workflow_pins(root)
    else:
        workflow_errors, workflow_summary = [], {"files_checked": 0, "actions_checked": 0, "skipped": True}

    all_errors = dag_errors + budget_errors + workflow_errors
    ok = len(all_errors) == 0

    report = {
        "ok": ok,
        "phase": args.phase,
        "dag": dag_summary,
        "workspace_dependencies": {
            "internal_count": len(internal_deps),
            "external_count": len(external_deps),
            "total_count": len(internal_deps) + len(external_deps),
        },
        "cargo_lock": {
            "total_packages": lock_stats["total_packages"],
            "workspace_packages": lock_stats["workspace_packages"],
            "external_packages": lock_stats["external_packages"],
            "unique_external_names": lock_stats["unique_external_names"],
            "duplicate_external_names": lock_stats["duplicate_external_names"],
            "duplicate_extra_instances": lock_stats["duplicate_extra_instances"],
        },
        "workflow_pins": workflow_summary,
        "limits": {
            "max_direct_deps": max_direct,
            "max_lock_external": max_lock_ext,
            "max_lock_dups": max_lock_dups,
        },
        "errors": all_errors,
    }

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        status = "PASS" if ok else "FAIL"
        print(f"check_dag.py: {status}")
        print(
            f"  DAG: {dag_summary['workspace_crate_count']} workspace crates, "
            f"{dag_summary['internal_edges_total']} internal edges "
            f"(normal={dag_summary['internal_edges_normal']}, "
            f"dev={dag_summary['internal_edges_dev']}, "
            f"build={dag_summary['internal_edges_build']}) — strict rank(dep) < rank(crate) "
            f"{'OK' if not dag_errors else 'VIOLATED'}"
        )
        print(
            f"  zenon-testkit: present={dag_summary['testkit_present']} "
            f"(0 deps, dev-only enforced)"
        )
        print(
            f"  [workspace.dependencies]: {len(external_deps)} external + "
            f"{len(internal_deps)} internal = {len(external_deps) + len(internal_deps)} total"
            + (f" (limit <= {max_direct})" if max_direct is not None else "")
        )
        print(
            f"  Cargo.lock: {lock_stats['total_packages']} total "
            f"({lock_stats['workspace_packages']} workspace + "
            f"{lock_stats['external_packages']} external, "
            f"{lock_stats['unique_external_names']} unique external names, "
            f"{lock_stats['duplicate_external_names']} duplicate names / "
            f"+{lock_stats['duplicate_extra_instances']} extra instances)"
        )
        if args.check_workflow_pins:
            print(
                f"  Workflow SHA pins: {workflow_summary['files_checked']} files, "
                f"{workflow_summary['actions_checked']} external actions — "
                f"{'OK' if not workflow_errors else 'VIOLATED'}"
            )
        if all_errors:
            print("  ERRORS:")
            for err in all_errors:
                print(f"    - {err}")

    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
