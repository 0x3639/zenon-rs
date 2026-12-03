#!/usr/bin/env python3
"""B10 + C5 — Phase-0 Source-Overlay Mutation Runner for zenon-rs.

Materializes a lightweight hardlinked mirror of the workspace under
`test/.scratch/overlay-ws/` pointing `CARGO_TARGET_DIR` at
`test/.scratch/target-mutate/`, injects exact source mutations WITHOUT EVER
modifying the working tree, and verifies for every mutation:
  (a) Baseline passes (`cargo test` exits 0 with >= 1 test executed).
  (b) Mutated mirror compiles cleanly (`cargo test --no-run` exits 0) and
      FAILS the target test (`cargo test` exits non-zero).
  (c) Original working tree file SHA-256 and `git status --porcelain` are
      byte-identical before and after running.

CRITICAL SAFETY INVARIANT (C5 / hardlink safety):
  Before writing ANY mutated file inside `overlay-ws/`, this runner ALWAYS:
    1. Calls `os.unlink(dst)` to sever the hardlink.
    2. Creates a brand-new file with `os.open(dst, O_WRONLY | O_CREAT | O_EXCL)`
       (kernel-enforced impossibility of overwriting through a hardlink).
    3. Asserts `(st_dev, st_ino)` of `src` differs from `(st_dev, st_ino)` of `dst`.
    4. Bumps `os.utime(dst, ...)` by >= +2.0s so Cargo never skips recompilation
       within 1-second mtime granularity.
    5. NEVER hardlinks `Cargo.lock` into the mirror (always copies as an
       independent file with distinct inode), passes `--locked` to ALL `cargo`
       invocations, and verifies working-tree `Cargo.lock` SHA-256 is untouched.
    6. Restores the mirror hardlink in a `finally:` block and verifies both
       SHA-256 and `git status --porcelain` of the working-tree source file.
"""

from __future__ import annotations

import argparse
import errno
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

OVERLAY_REL = Path("test/.scratch/overlay-ws")
TARGET_REL = Path("test/.scratch/target-mutate")
DIRTY_PKGS_FILE = ".dirty-packages"

# Relative directory prefixes skipped when mirroring the workspace.
SKIP_REL_DIRS = {
    Path(".git"),
    Path("target"),
    Path("test/.scratch"),
    Path("test/bend/.scratch"),
    Path("website/node_modules"),
    Path("website/build"),
    Path("website/.docusaurus"),
    Path(".zenon"),
}

# Directory basenames skipped anywhere in the tree.
SKIP_DIR_NAMES = {
    ".git",
    "__pycache__",
    "node_modules",
}

TEST_PASSED_RE = re.compile(r"test result:\s+ok\.\s+(\d+)\s+passed;")
TEST_FAILED_RE = re.compile(r"test result:\s+FAILED\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;")


@dataclass
class MutationSpec:
    name: str
    file: str
    find: str
    replace: str
    package: str
    test: Optional[str] = None
    test_target: Optional[str] = None
    lib: bool = False
    occurrence: Optional[int] = None


@dataclass
class MutationResult:
    name: str
    file: str
    package: str
    test: Optional[str]
    baseline_passed: bool
    baseline_tests_run: int
    mutated_compiled: bool
    mutated_test_failed: bool
    mutated_tests_failed_count: int
    working_tree_sha256_before: str
    working_tree_sha256_after: str
    working_tree_untouched: bool
    cargo_lock_sha256_before: str
    cargo_lock_sha256_after: str
    cargo_lock_untouched: bool
    cargo_lock_distinct_inode_verified: bool
    git_status_unchanged: bool
    distinct_inode_verified: bool
    caught: bool
    elapsed_sec: float
    detail: str = ""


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


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def git_status_for_path(root: Path, rel: Path) -> str:
    proc = subprocess.run(
        ["git", "status", "--porcelain", "--", rel.as_posix()],
        cwd=str(root),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"git status failed: {proc.stderr.strip()}")
    return proc.stdout


def _should_skip_rel(rel: Path) -> bool:
    if rel in SKIP_REL_DIRS:
        return True
    for part in rel.parts:
        if part in SKIP_DIR_NAMES:
            return True
    return False


def _link_or_copy(src: Path, dst: Path) -> None:
    try:
        os.link(src, dst)
    except OSError as err:
        if err.errno == errno.EXDEV:
            shutil.copy2(src, dst)
        else:
            raise


def sync_hardlink_mirror(root: Path, overlay: Path) -> None:
    """Materialize or incrementally sync a lightweight hardlinked mirror of `root` at `overlay`."""
    overlay.mkdir(parents=True, exist_ok=True)

    # Walk source tree and sync directories/files into overlay
    expected_dirs: set[Path] = {Path(".")}
    expected_files: set[Path] = set()

    for dirpath, dirnames, filenames in os.walk(root, topdown=True, followlinks=False):
        cur_dir = Path(dirpath)
        rel_dir = cur_dir.relative_to(root)

        # Prune skipped directories in-place
        kept_dirs: List[str] = []
        for d in dirnames:
            child_rel = (rel_dir / d) if rel_dir != Path(".") else Path(d)
            if _should_skip_rel(child_rel):
                continue
            kept_dirs.append(d)
            expected_dirs.add(child_rel)
            dst_dir = overlay / child_rel
            if dst_dir.is_symlink() or dst_dir.is_file():
                dst_dir.unlink()
            dst_dir.mkdir(parents=True, exist_ok=True)
        dirnames[:] = kept_dirs

        for fname in filenames:
            child_rel = (rel_dir / fname) if rel_dir != Path(".") else Path(fname)
            if _should_skip_rel(child_rel):
                continue
            expected_files.add(child_rel)
            src = root / child_rel
            dst = overlay / child_rel

            if src.is_symlink():
                target_link = os.readlink(src)
                if dst.is_symlink():
                    if os.readlink(dst) == target_link:
                        continue
                    dst.unlink()
                elif dst.exists():
                    if dst.is_dir():
                        shutil.rmtree(dst)
                    else:
                        dst.unlink()
                os.symlink(target_link, dst)
                continue

            src_st = os.lstat(src)
            if not stat.S_ISREG(src_st.st_mode):
                continue

            # NEVER hardlink Cargo.lock into the mirror — always maintain an
            # independent copy so Cargo can never touch the working tree lockfile.
            if child_rel.name == "Cargo.lock":
                if dst.exists() or dst.is_symlink():
                    if dst.is_dir() and not dst.is_symlink():
                        shutil.rmtree(dst)
                    else:
                        dst.unlink()
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dst)
                dst_st = os.lstat(dst)
                if dst_st.st_dev == src_st.st_dev and dst_st.st_ino == src_st.st_ino:
                    raise RuntimeError(
                        f"HARDLINK SAFETY VIOLATION: mirrored {dst} shares inode with {src}"
                    )
                continue

            if dst.exists() or dst.is_symlink():
                if not dst.is_symlink() and dst.is_file():
                    dst_st = os.lstat(dst)
                    if dst_st.st_dev == src_st.st_dev and dst_st.st_ino == src_st.st_ino:
                        continue
                if dst.is_dir() and not dst.is_symlink():
                    shutil.rmtree(dst)
                else:
                    dst.unlink()

            dst.parent.mkdir(parents=True, exist_ok=True)
            _link_or_copy(src, dst)

    # Remove stale entries in overlay that no longer exist in source
    for dirpath, dirnames, filenames in os.walk(overlay, topdown=False, followlinks=False):
        cur_dir = Path(dirpath)
        rel_dir = cur_dir.relative_to(overlay)
        for fname in filenames:
            child_rel = (rel_dir / fname) if rel_dir != Path(".") else Path(fname)
            if child_rel not in expected_files:
                (overlay / child_rel).unlink()
        for d in dirnames:
            child_rel = (rel_dir / d) if rel_dir != Path(".") else Path(d)
            if child_rel not in expected_dirs:
                target_d = overlay / child_rel
                if target_d.is_symlink():
                    target_d.unlink()
                else:
                    shutil.rmtree(target_d)


def write_mutated_copy_safely(
    src: Path, dst: Path, mutated_bytes: bytes, min_mtime: float
) -> float:
    """C5 hardlink-safe mutation write:
    1. Unlink `dst` first so we NEVER write through a hardlink.
    2. Create a brand-new inode with O_WRONLY | O_CREAT | O_EXCL.
    3. Verify distinct inode vs `src`.
    4. Bump mtime by >= +2.0s past `max(now, src_mtime, min_mtime)`.
    """
    src_st = os.stat(src)
    mode = stat.S_IMODE(src_st.st_mode) or 0o644

    if dst.exists() or dst.is_symlink():
        os.unlink(dst)

    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    fd = os.open(str(dst), flags, mode)
    try:
        view = memoryview(mutated_bytes)
        written = 0
        while written < len(view):
            written += os.write(fd, view[written:])
    finally:
        os.close(fd)

    dst_st = os.stat(dst)
    if dst_st.st_dev == src_st.st_dev and dst_st.st_ino == src_st.st_ino:
        raise RuntimeError(
            f"HARDLINK SAFETY VIOLATION: mutated {dst} shares inode {dst_st.st_ino} with {src}"
        )

    bump_ts = max(time.time(), src_st.st_mtime, min_mtime) + 2.0
    os.utime(dst, (bump_ts, bump_ts))
    return bump_ts


def restore_mirror_file(src: Path, dst: Path) -> None:
    """Unlink mutated file in mirror and re-establish clean hardlink to `src`."""
    if dst.exists() or dst.is_symlink():
        os.unlink(dst)
    _link_or_copy(src, dst)


def _load_dirty_packages(target_dir: Path) -> set[str]:
    marker = target_dir / DIRTY_PKGS_FILE
    if not marker.is_file():
        return set()
    return {line.strip() for line in marker.read_text(encoding="utf-8").splitlines() if line.strip()}


def _save_dirty_packages(target_dir: Path, pkgs: set[str]) -> None:
    marker = target_dir / DIRTY_PKGS_FILE
    if not pkgs:
        if marker.exists():
            marker.unlink()
        return
    marker.write_text("\n".join(sorted(pkgs)) + "\n", encoding="utf-8")


def mark_package_dirty(target_dir: Path, package: str) -> None:
    pkgs = _load_dirty_packages(target_dir)
    pkgs.add(package)
    _save_dirty_packages(target_dir, pkgs)


def infer_owning_package(root: Path, rel: Path) -> Optional[str]:
    """Walk up from `root / rel` to find the nearest crate `Cargo.toml` package name."""
    cur = (root / rel).parent
    root_res = root.resolve()
    while True:
        manifest = cur / "Cargo.toml"
        if manifest.is_file() and cur.resolve() != root_res:
            in_pkg = False
            for line in manifest.read_text(encoding="utf-8", errors="replace").splitlines():
                s = line.strip()
                if s.startswith("["):
                    in_pkg = s == "[package]"
                elif in_pkg:
                    m = re.match(r'^name\s*=\s*"([^"]+)"', s)
                    if m:
                        return m.group(1)
            return None
        if cur.resolve() == root_res or cur.parent == cur:
            return None
        cur = cur.parent


def clean_package_artifacts(
    overlay: Path, target_dir: Path, cargo: str, base_env: Dict[str, str], package: str
) -> None:
    """Purge ONLY the leaf mutated package's artifacts from `CARGO_TARGET_DIR`.

    Restoring a mutated file back to its older pristine hardlink mtime can cause
    Cargo's mtime-based freshness check to reuse the stale mutated binary on the
    next run. Cleaning only `-p <package>` guarantees pristine rebuilds while
    keeping all upstream dependency artifacts cached in `target-mutate/`.
    """
    env = base_env.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir.resolve())
    subprocess.run(
        [cargo, "clean", "--locked", "-p", package],
        cwd=str(overlay),
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    pkgs = _load_dirty_packages(target_dir)
    if package in pkgs:
        pkgs.discard(package)
        _save_dirty_packages(target_dir, pkgs)


def apply_exact_replacement(
    original: str, find: str, replace: str, occurrence: Optional[int], file_label: str
) -> str:
    if not find:
        raise ValueError(f"{file_label}: `--find` snippet must be non-empty")
    if find == replace:
        raise ValueError(f"{file_label}: `--replace` must differ from `--find`")

    count = original.count(find)
    if count == 0:
        raise ValueError(f"{file_label}: anchor snippet not found: {find!r}")

    if occurrence is None:
        if count != 1:
            raise ValueError(
                f"{file_label}: anchor snippet matched {count} times (must be unique or pass occurrence)"
            )
        return original.replace(find, replace, 1)

    if occurrence < 1 or occurrence > count:
        raise ValueError(
            f"{file_label}: occurrence {occurrence} out of range (matched {count} times)"
        )

    pos = -1
    start = 0
    for _ in range(occurrence):
        pos = original.index(find, start)
        start = pos + len(find)
    return original[:pos] + replace + original[pos + len(find) :]


def build_cargo_test_cmd(
    cargo: str,
    spec: MutationSpec,
    no_run: bool = False,
) -> List[str]:
    cmd = [cargo, "test", "--locked", "-p", spec.package]
    if spec.lib:
        cmd.append("--lib")
    if spec.test_target:
        cmd.extend(["--test", spec.test_target])
    if no_run:
        cmd.append("--no-run")
    elif spec.test:
        cmd.append(spec.test)
    return cmd


def count_passed_tests(output: str) -> int:
    return sum(int(m.group(1)) for m in TEST_PASSED_RE.finditer(output))


def count_failed_tests(output: str) -> int:
    return sum(int(m.group(2)) for m in TEST_FAILED_RE.finditer(output))


def run_mutation(
    root: Path,
    overlay: Path,
    target_dir: Path,
    cargo: str,
    base_env: Dict[str, str],
    spec: MutationSpec,
    skip_baseline: bool,
    baseline_cache: Dict[Tuple[str, bool, Optional[str], Optional[str]], Tuple[bool, int, str]],
    last_mtime_by_file: Dict[Path, float],
) -> MutationResult:
    t0 = time.monotonic()

    rel = Path(spec.file)
    if rel.is_absolute() or ".." in rel.parts:
        raise ValueError(f"invalid relative workspace file path: {spec.file!r}")
    src = (root / rel).resolve()
    try:
        src.relative_to(root.resolve())
    except ValueError as exc:
        raise ValueError(f"path escapes workspace root: {spec.file!r}") from exc
    if not src.is_file():
        raise FileNotFoundError(f"source file not found: {src}")

    dst = overlay / rel
    if not dst.is_file():
        raise FileNotFoundError(f"mirrored file not found in overlay: {dst}")

    env = base_env.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir.resolve())

    def _dev_ino(p: Path) -> Tuple[int, int]:
        st = os.stat(p)
        return (st.st_dev, st.st_ino)

    root_lock = root / "Cargo.lock"
    overlay_lock = overlay / "Cargo.lock"
    lock_sha_before = sha256_file(root_lock) if root_lock.is_file() else ""
    lock_distinct_inode = (
        not root_lock.is_file()
        or (
            overlay_lock.is_file()
            and _dev_ino(root_lock) != _dev_ino(overlay_lock)
        )
    )

    sha_before = sha256_file(src)
    git_before = git_status_for_path(root, rel)

    # (a) Verify baseline passes (with >= 1 test actually executed)
    cache_key = (spec.package, spec.lib, spec.test_target, spec.test)
    if skip_baseline:
        base_ok, base_count, base_detail = True, -1, "baseline skipped"
    elif cache_key in baseline_cache:
        base_ok, base_count, base_detail = baseline_cache[cache_key]
    else:
        cmd_base = build_cargo_test_cmd(cargo, spec, no_run=False)
        proc_base = subprocess.run(
            cmd_base,
            cwd=str(overlay),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        combined = proc_base.stdout + "\n" + proc_base.stderr
        base_count = count_passed_tests(combined)
        base_ok = proc_base.returncode == 0 and base_count > 0
        if proc_base.returncode != 0:
            base_detail = f"baseline test failed (exit {proc_base.returncode}):\n{combined[-1200:]}"
        elif base_count == 0:
            base_detail = f"baseline ran 0 tests for filter {spec.test!r} (check filter spelling)"
        else:
            base_detail = f"baseline passed ({base_count} test(s))"
        baseline_cache[cache_key] = (base_ok, base_count, base_detail)

    if not base_ok:
        sha_after = sha256_file(src)
        lock_sha_after = sha256_file(root_lock) if root_lock.is_file() else ""
        git_after = git_status_for_path(root, rel)
        return MutationResult(
            name=spec.name,
            file=spec.file,
            package=spec.package,
            test=spec.test,
            baseline_passed=False,
            baseline_tests_run=base_count,
            mutated_compiled=False,
            mutated_test_failed=False,
            mutated_tests_failed_count=0,
            working_tree_sha256_before=sha_before,
            working_tree_sha256_after=sha_after,
            working_tree_untouched=(sha_before == sha_after),
            cargo_lock_sha256_before=lock_sha_before,
            cargo_lock_sha256_after=lock_sha_after,
            cargo_lock_untouched=(lock_sha_before == lock_sha_after),
            cargo_lock_distinct_inode_verified=lock_distinct_inode,
            git_status_unchanged=(git_before == git_after),
            distinct_inode_verified=True,
            caught=False,
            elapsed_sec=round(time.monotonic() - t0, 3),
            detail=base_detail,
        )

    # Prepare mutated contents
    orig_text = src.read_text(encoding="utf-8")
    mutated_text = apply_exact_replacement(
        orig_text, spec.find, spec.replace, spec.occurrence, spec.file
    )

    mutated_compiled = False
    mutated_failed = False
    failed_count = 0
    distinct_inode = False
    detail = ""

    pkgs_to_clean: List[str] = [spec.package]
    owner_pkg = infer_owning_package(root, rel)
    if owner_pkg and owner_pkg != spec.package:
        pkgs_to_clean.append(owner_pkg)

    try:
        for pkg_name in pkgs_to_clean:
            mark_package_dirty(target_dir, pkg_name)
        min_mtime = last_mtime_by_file.get(rel, 0.0)
        new_mtime = write_mutated_copy_safely(
            src, dst, mutated_text.encode("utf-8"), min_mtime=min_mtime
        )
        last_mtime_by_file[rel] = new_mtime
        distinct_inode = _dev_ino(src) != _dev_ino(dst)

        # (b1) Mutated mirror MUST compile cleanly
        cmd_compile = build_cargo_test_cmd(cargo, spec, no_run=True)
        proc_compile = subprocess.run(
            cmd_compile,
            cwd=str(overlay),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        if proc_compile.returncode != 0:
            comp_out = (proc_compile.stdout + "\n" + proc_compile.stderr)[-1200:]
            detail = f"mutated mirror FAILED TO COMPILE (exit {proc_compile.returncode}):\n{comp_out}"
        else:
            mutated_compiled = True
            # (b2) Mutated mirror MUST FAIL the target test
            cmd_test = build_cargo_test_cmd(cargo, spec, no_run=False)
            proc_test = subprocess.run(
                cmd_test,
                cwd=str(overlay),
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            test_out = proc_test.stdout + "\n" + proc_test.stderr
            failed_count = count_failed_tests(test_out)
            if proc_test.returncode != 0:
                mutated_failed = True
                detail = f"CAUGHT: compiled cleanly and failed target test ({failed_count} failed)"
            else:
                detail = f"SURVIVED: mutated mirror passed target test ({count_passed_tests(test_out)} passed)!"
    finally:
        restore_mirror_file(src, dst)
        for pkg_name in pkgs_to_clean:
            clean_package_artifacts(overlay, target_dir, cargo, base_env, pkg_name)

    # (c) Verify original working tree file SHA-256, Cargo.lock SHA-256, and git status are byte-identical
    sha_after = sha256_file(src)
    lock_sha_after = sha256_file(root_lock) if root_lock.is_file() else ""
    git_after = git_status_for_path(root, rel)
    untouched = sha_before == sha_after
    lock_untouched = lock_sha_before == lock_sha_after
    git_same = git_before == git_after

    if not untouched:
        detail = f"CRITICAL: working tree SHA-256 CHANGED ({sha_before} -> {sha_after})! " + detail
    if not lock_untouched:
        detail = (
            f"CRITICAL: working tree Cargo.lock SHA-256 CHANGED ({lock_sha_before} -> {lock_sha_after})! "
            + detail
        )
    if not lock_distinct_inode:
        detail = "CRITICAL: overlay Cargo.lock shares inode with working tree! " + detail
    if not git_same:
        detail = f"CRITICAL: git status changed ({git_before!r} -> {git_after!r})! " + detail

    caught = (
        base_ok
        and distinct_inode
        and lock_distinct_inode
        and mutated_compiled
        and mutated_failed
        and untouched
        and lock_untouched
        and git_same
    )
    return MutationResult(
        name=spec.name,
        file=spec.file,
        package=spec.package,
        test=spec.test,
        baseline_passed=base_ok,
        baseline_tests_run=base_count,
        mutated_compiled=mutated_compiled,
        mutated_test_failed=mutated_failed,
        mutated_tests_failed_count=failed_count,
        working_tree_sha256_before=sha_before,
        working_tree_sha256_after=sha_after,
        working_tree_untouched=untouched,
        cargo_lock_sha256_before=lock_sha_before,
        cargo_lock_sha256_after=lock_sha_after,
        cargo_lock_untouched=lock_untouched,
        cargo_lock_distinct_inode_verified=lock_distinct_inode,
        git_status_unchanged=git_same,
        distinct_inode_verified=distinct_inode,
        caught=caught,
        elapsed_sec=round(time.monotonic() - t0, 3),
        detail=detail,
    )


def load_specs_from_json(path: Path) -> List[MutationSpec]:
    raw = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(raw, dict) and "mutations" in raw:
        items = raw["mutations"]
    elif isinstance(raw, dict):
        items = [raw]
    elif isinstance(raw, list):
        items = raw
    else:
        raise ValueError("spec JSON must be an object, a list of objects, or {\"mutations\": [...]}")

    specs: List[MutationSpec] = []
    for idx, item in enumerate(items):
        if not isinstance(item, dict):
            raise ValueError(f"spec entry #{idx} must be a JSON object")
        for req in ("file", "find", "replace", "package"):
            if req not in item:
                raise ValueError(f"spec entry #{idx} missing required field `{req}`")
        specs.append(
            MutationSpec(
                name=str(item.get("name") or f"mutation-{idx + 1}"),
                file=str(item["file"]),
                find=str(item["find"]),
                replace=str(item["replace"]),
                package=str(item["package"]),
                test=str(item["test"]) if item.get("test") is not None else None,
                test_target=str(item["test_target"]) if item.get("test_target") is not None else None,
                lib=bool(item.get("lib", False)),
                occurrence=int(item["occurrence"]) if item.get("occurrence") is not None else None,
            )
        )
    return specs


def builtin_self_test_specs() -> List[MutationSpec]:
    """Real semantic mutation self-tests against `zenon-testkit`."""
    return [
        MutationSpec(
            name="testkit-zigzag-sign-flip",
            file="crates/zenon-testkit/src/lib.rs",
            find="((z >> 1) as i64) ^ -((z & 1) as i64)",
            replace="((z >> 1) as i64) ^ ((z & 1) as i64)",
            package="zenon-testkit",
            test="zigzag_roundtrips_extremes_and_orders_magnitudes",
            lib=True,
        ),
        MutationSpec(
            name="testkit-shrink-skip-binary-search",
            file="crates/zenon-testkit/src/lib.rs",
            find="self.pass_binary_search_elements(prop);",
            replace="// mutated: skipped binary search shrink pass",
            package="zenon-testkit",
            test="shrinks_u64_to_exact_threshold",
            lib=True,
        ),
    ]


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Phase-0 hardlink-safe source-overlay mutation runner for zenon-rs"
    )
    parser.add_argument("--root", type=Path, default=None, help="Workspace root path")
    parser.add_argument("--spec", type=Path, default=None, help="JSON file of mutation specs")
    parser.add_argument("--name", type=str, default="inline-mutation", help="Inline mutation label")
    parser.add_argument("--file", type=str, default=None, help="Workspace-relative file to mutate")
    parser.add_argument("--find", type=str, default=None, help="Exact unique snippet to replace")
    parser.add_argument("--replace", type=str, default=None, help="Mutated replacement snippet")
    parser.add_argument("--package", type=str, default=None, help="Cargo package (`-p <pkg>`)")
    parser.add_argument("--test", type=str, default=None, help="Test filter passed to cargo test")
    parser.add_argument(
        "--test-target",
        type=str,
        default=None,
        help="Integration test target (`--test <name>`)",
    )
    parser.add_argument("--lib", action="store_true", help="Run only `--lib` unit tests")
    parser.add_argument(
        "--occurrence",
        type=int,
        default=None,
        help="1-based occurrence index if --find is not unique",
    )
    parser.add_argument(
        "--skip-baseline",
        action="store_true",
        help="Skip baseline pre-check (not recommended)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in real mutation self-tests against crates/zenon-testkit",
    )
    parser.add_argument("--json", action="store_true", help="Output JSON report")
    args = parser.parse_args(argv)

    root = args.root.resolve() if args.root else find_workspace_root()

    if args.self_test:
        specs = builtin_self_test_specs()
    elif args.spec is not None:
        specs = load_specs_from_json(args.spec)
    else:
        missing = [
            f"--{k}"
            for k in ("file", "find", "replace", "package")
            if getattr(args, k) is None
        ]
        if missing:
            parser.error(f"specify --self-test, --spec <json>, or inline flags (missing: {', '.join(missing)})")
        specs = [
            MutationSpec(
                name=args.name,
                file=args.file,
                find=args.find,
                replace=args.replace,
                package=args.package,
                test=args.test,
                test_target=args.test_target,
                lib=args.lib,
                occurrence=args.occurrence,
            )
        ]

    overlay = root / OVERLAY_REL
    target_dir = root / TARGET_REL
    target_dir.mkdir(parents=True, exist_ok=True)

    cargo, base_env = find_cargo_bin()
    sync_hardlink_mirror(root, overlay)

    # Clean any leaf packages left dirty by an interrupted prior run.
    for dirty_pkg in sorted(_load_dirty_packages(target_dir)):
        clean_package_artifacts(overlay, target_dir, cargo, base_env, dirty_pkg)

    baseline_cache: Dict[Tuple[str, bool, Optional[str], Optional[str]], Tuple[bool, int, str]] = {}
    last_mtime_by_file: Dict[Path, float] = {}
    results: List[MutationResult] = []

    for spec in specs:
        res = run_mutation(
            root=root,
            overlay=overlay,
            target_dir=target_dir,
            cargo=cargo,
            base_env=base_env,
            spec=spec,
            skip_baseline=args.skip_baseline,
            baseline_cache=baseline_cache,
            last_mtime_by_file=last_mtime_by_file,
        )
        results.append(res)

    all_ok = all(r.caught for r in results)

    if args.json:
        print(
            json.dumps(
                {
                    "ok": all_ok,
                    "overlay_dir": str(overlay),
                    "target_dir": str(target_dir),
                    "caught": sum(1 for r in results if r.caught),
                    "total": len(results),
                    "results": [asdict(r) for r in results],
                },
                indent=2,
            )
        )
    else:
        caught_n = sum(1 for r in results if r.caught)
        print(f"mutate_check.py: {'PASS' if all_ok else 'FAIL'} ({caught_n}/{len(results)} caught)")
        for r in results:
            tag = "CAUGHT" if r.caught else "FAILED"
            print(
                f"  [{tag}] {r.name} ({r.package} :: {r.file}, {r.elapsed_sec:.2f}s)\n"
                f"    baseline={'OK' if r.baseline_passed else 'FAIL'} ({r.baseline_tests_run} tests), "
                f"mut_compile={'OK' if r.mutated_compiled else 'FAIL'}, "
                f"mut_test_fail={'OK' if r.mutated_test_failed else 'SURVIVED'} ({r.mutated_tests_failed_count} failed)\n"
                f"    inode_distinct={r.distinct_inode_verified}, "
                f"sha256_untouched={r.working_tree_untouched} ({r.working_tree_sha256_before[:12]}), "
                f"cargo_lock_untouched={r.cargo_lock_untouched} (distinct_inode={r.cargo_lock_distinct_inode_verified}), "
                f"git_status_unchanged={r.git_status_unchanged}\n"
                f"    detail: {r.detail}"
            )

    return 0 if all_ok else 1


if __name__ == "__main__":
    sys.exit(main())
