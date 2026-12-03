#!/usr/bin/env python3
"""B9 — Frozen Code-Only Rust LOC Auditor for zenon-rs.

Token-accurate Rust lexer & #[cfg(test)] span analyzer producing deterministic
per-crate and workspace-total line counts:
  - prod_code_loc        (non-test, non-comment, non-blank code lines — frozen v2 metric)
  - prod_comment_loc     (non-test comment-only lines)
  - prod_blank_loc       (non-test blank lines)
  - prod_raw_loc         (prod_code_loc + prod_comment_loc + prod_blank_loc)
  - inline_test_loc      (lines inside inline #[cfg(test)] items/blocks/fields/arms)
  - mod_test_loc         (dedicated *test*.rs / src/**/tests/** / #[cfg(test)] mod files)
  - integration_test_loc (crates/*/tests/**)
  - example_loc          (crates/*/examples/**)
  - bench_loc            (crates/*/benches/**)
  - total_loc            (exact partition sum of all lines)

Attribute classification policy (B9 anti-gaming):
  - Only strictly test-only `#[cfg(...)]` attributes (evaluating to False when `test = False`,
    e.g. `#[cfg(test)]`, `#[cfg(all(test, ...))]`, `#![cfg(test)]`) classify attached items as
    test code.
  - Non-test attributes including `#[rustfmt::skip]` and `#[cfg(not(test))]` are ALWAYS counted
    as production code (unless stacked with a test-only `#[cfg(test)]` on the same item).
    `rustfmt_skip_count` is also audited and reported for anti-gaming visibility under frozen
    `rustfmt.toml`.

Excludes `crates/zenon-testkit` from production validator totals (and scans only `crates/`,
cleanly ignoring standalone tools such as `tools/v1-baseline/`), reporting `zenon-testkit`
separately as dev-only testkit.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Set, Tuple

TEST_STEM_RE = re.compile(r"(^|_)tests?(_|$)")
DEV_ONLY_CRATES = {"zenon-testkit"}

# Punctuation two-character tokens we care about for Rust syntax parsing.
TWO_CHAR_PUNCT = {"=>", "::", "..", "->", "==", "!=", "<=", ">=", "&&", "||"}


@dataclass(frozen=True)
class Token:
    kind: str  # IDENT, NUMBER, STRING, CHAR, LIFETIME, PUNCT
    text: str
    start_line: int
    end_line: int


@dataclass
class CrateStats:
    crate: str
    files: int = 0
    prod_files: int = 0
    prod_code_loc: int = 0
    prod_comment_loc: int = 0
    prod_blank_loc: int = 0
    prod_raw_loc: int = 0
    inline_test_loc: int = 0
    mod_test_loc: int = 0
    integration_test_loc: int = 0
    example_loc: int = 0
    bench_loc: int = 0
    total_loc: int = 0
    rustfmt_skip_count: int = 0

    def add(self, other: "CrateStats") -> None:
        self.files += other.files
        self.prod_files += other.prod_files
        self.prod_code_loc += other.prod_code_loc
        self.prod_comment_loc += other.prod_comment_loc
        self.prod_blank_loc += other.prod_blank_loc
        self.prod_raw_loc += other.prod_raw_loc
        self.inline_test_loc += other.inline_test_loc
        self.mod_test_loc += other.mod_test_loc
        self.integration_test_loc += other.integration_test_loc
        self.example_loc += other.example_loc
        self.bench_loc += other.bench_loc
        self.total_loc += other.total_loc
        self.rustfmt_skip_count += other.rustfmt_skip_count


def _is_ident_start(ch: str) -> bool:
    return ch == "_" or ch.isalpha()


def _is_ident_cont(ch: str) -> bool:
    return ch == "_" or ch.isalnum()


def lex_rust(src: str) -> Tuple[List[Token], Set[int], Set[int], int]:
    """Token-accurate Rust lexer.

    Properly handles:
      - `//`, `///`, `//!` line comments
      - Nested `/* ... /* ... */ ... */` block comments
      - Raw strings `r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`
      - Raw identifiers `r#type`
      - Normal/byte/C strings `"..."`, `b"..."`, `c"..."` with escapes & multiline
      - Char & byte-char literals `'a'`, `'\\''`, `b'\\x00'` vs lifetimes `'a`, `'static`
    """
    n = len(src)
    total_lines = len(src.splitlines())
    tokens: List[Token] = []
    line_has_code: Set[int] = set()
    line_has_comment: Set[int] = set()

    i = 0
    line = 1

    def mark_lines(target: Set[int], start_l: int, end_l: int) -> None:
        for ln in range(start_l, end_l + 1):
            target.add(ln)

    while i < n:
        ch = src[i]

        # Whitespace
        if ch in (" ", "\t", "\r", "\n"):
            if ch == "\n":
                line += 1
            i += 1
            continue

        # Line comment //
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            line_has_comment.add(line)
            i += 2
            while i < n and src[i] != "\n":
                i += 1
            continue

        # Nested block comment /* ... */
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            start_line = line
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if src[i] == "\n":
                        line += 1
                    i += 1
            mark_lines(line_has_comment, start_line, line)
            continue

        # Raw strings: r"...", r#"..."#, br"...", br#"..."#, cr"...", cr#"..."#
        # and byte/c strings: b"...", c"..."
        # and byte char literal: b'...'
        # and raw identifier: r#ident
        if ch in ("r", "b", "c"):
            raw_prefix_len = 0
            if ch == "r":
                raw_prefix_len = 1
            elif ch in ("b", "c") and i + 1 < n and src[i + 1] == "r":
                raw_prefix_len = 2

            if raw_prefix_len > 0:
                j = i + raw_prefix_len
                hashes = 0
                while j < n and src[j] == "#":
                    hashes += 1
                    j += 1
                if j < n and src[j] == '"':
                    # Raw string literal!
                    start_line = line
                    start_i = i
                    i = j + 1
                    closing = '"' + ("#" * hashes)
                    clen = len(closing)
                    while i < n:
                        if src[i] == '"' and src[i : i + clen] == closing:
                            i += clen
                            break
                        if src[i] == "\n":
                            line += 1
                        i += 1
                    tokens.append(Token("STRING", src[start_i:i], start_line, line))
                    mark_lines(line_has_code, start_line, line)
                    continue
                if raw_prefix_len == 1 and hashes == 1 and j < n and _is_ident_start(src[j]):
                    # Raw identifier r#ident
                    start_i = i
                    i = j + 1
                    while i < n and _is_ident_cont(src[i]):
                        i += 1
                    tokens.append(Token("IDENT", src[start_i:i], line, line))
                    line_has_code.add(line)
                    continue

            if ch in ("b", "c") and i + 1 < n and src[i + 1] == '"':
                start_line = line
                start_i = i
                i += 2
                while i < n:
                    if src[i] == "\\":
                        if i + 1 < n and src[i + 1] == "\n":
                            line += 1
                        i += 2
                        continue
                    if src[i] == '"':
                        i += 1
                        break
                    if src[i] == "\n":
                        line += 1
                    i += 1
                tokens.append(Token("STRING", src[start_i:i], start_line, line))
                mark_lines(line_has_code, start_line, line)
                continue

            if ch == "b" and i + 1 < n and src[i + 1] == "'":
                start_line = line
                start_i = i
                i += 2
                while i < n:
                    if src[i] == "\\":
                        i += 2
                        continue
                    if src[i] == "'":
                        i += 1
                        break
                    if src[i] == "\n":
                        line += 1
                        i += 1
                        break
                    i += 1
                tokens.append(Token("CHAR", src[start_i:i], start_line, line))
                mark_lines(line_has_code, start_line, line)
                continue

        # Normal string literal "..."
        if ch == '"':
            start_line = line
            start_i = i
            i += 1
            while i < n:
                if src[i] == "\\":
                    if i + 1 < n and src[i + 1] == "\n":
                        line += 1
                    i += 2
                    continue
                if src[i] == '"':
                    i += 1
                    break
                if src[i] == "\n":
                    line += 1
                i += 1
            tokens.append(Token("STRING", src[start_i:i], start_line, line))
            mark_lines(line_has_code, start_line, line)
            continue

        # Char literal vs lifetime/label
        if ch == "'":
            start_i = i
            if i + 1 < n and src[i + 1] == "\\":
                # Escaped char literal: '\'', '\n', '\x7f', '\u{...}'
                i += 2
                while i < n:
                    if src[i] == "\\":
                        i += 2
                        continue
                    if src[i] == "'":
                        i += 1
                        break
                    if src[i] == "\n":
                        break
                    i += 1
                tokens.append(Token("CHAR", src[start_i:i], line, line))
                line_has_code.add(line)
                continue
            if i + 2 < n and src[i + 1] not in ("'", "\n", "\r") and src[i + 2] == "'":
                # Single-scalar char literal: 'a', '0', '🦀'
                i += 3
                tokens.append(Token("CHAR", src[start_i:i], line, line))
                line_has_code.add(line)
                continue
            # Lifetime or loop label: 'a, 'static, '_
            i += 1
            while i < n and _is_ident_cont(src[i]):
                i += 1
            tokens.append(Token("LIFETIME", src[start_i:i], line, line))
            line_has_code.add(line)
            continue

        # Identifier
        if _is_ident_start(ch):
            start_i = i
            i += 1
            while i < n and _is_ident_cont(src[i]):
                i += 1
            tokens.append(Token("IDENT", src[start_i:i], line, line))
            line_has_code.add(line)
            continue

        # Numeric literal
        if ch.isdigit():
            start_i = i
            i += 1
            while i < n and (src[i].isalnum() or src[i] == "_"):
                i += 1
            tokens.append(Token("NUMBER", src[start_i:i], line, line))
            line_has_code.add(line)
            continue

        # Punctuation
        if i + 1 < n and src[i : i + 2] in TWO_CHAR_PUNCT:
            tokens.append(Token("PUNCT", src[i : i + 2], line, line))
            line_has_code.add(line)
            i += 2
            continue

        tokens.append(Token("PUNCT", ch, line, line))
        line_has_code.add(line)
        i += 1

    return tokens, line_has_code, line_has_comment, total_lines


def _match_delim(tokens: Sequence[Token], open_idx: int, open_ch: str, close_ch: str) -> int:
    """Return index of matching closing delimiter token, or len(tokens) - 1 if unclosed."""
    depth = 0
    for idx in range(open_idx, len(tokens)):
        t = tokens[idx]
        if t.kind == "PUNCT":
            if t.text == open_ch:
                depth += 1
            elif t.text == close_ch:
                depth -= 1
                if depth == 0:
                    return idx
    return len(tokens) - 1


def _eval_cfg_when_not_test(tokens: Sequence[Token]) -> Optional[bool]:
    """Evaluate a Rust cfg(...) predicate assuming `test = False` and other atoms = Unknown.

    Returns:
      - False if predicate is GUARANTEED false when `test = False` (i.e. strictly test-only!)
      - True if predicate is GUARANTEED true when `test = False` (e.g. `not(test)`)
      - None if unknown (depends on other features/targets)
    """
    if not tokens:
        return None

    # Split top-level comma-separated items only inside all(...)/any(...), not at top-level.
    if len(tokens) == 1 and tokens[0].kind == "IDENT":
        if tokens[0].text == "test":
            return False
        return None

    if (
        len(tokens) >= 3
        and tokens[0].kind == "IDENT"
        and tokens[1].kind == "PUNCT"
        and tokens[1].text == "("
        and _match_delim(tokens, 1, "(", ")") == len(tokens) - 1
    ):
        op = tokens[0].text
        inner = tokens[2:-1]
        args = _split_top_level_commas(inner)
        if op == "not":
            if len(args) == 1:
                val = _eval_cfg_when_not_test(args[0])
                if val is None:
                    return None
                return not val
            return None
        if op == "all":
            vals = [_eval_cfg_when_not_test(a) for a in args]
            if any(v is False for v in vals):
                return False
            if all(v is True for v in vals):
                return True
            return None
        if op == "any":
            vals = [_eval_cfg_when_not_test(a) for a in args]
            if any(v is True for v in vals):
                return True
            if all(v is False for v in vals):
                return False
            return None

    return None


def _split_top_level_commas(tokens: Sequence[Token]) -> List[Sequence[Token]]:
    parts: List[Sequence[Token]] = []
    depth = 0
    start = 0
    for idx, t in enumerate(tokens):
        if t.kind == "PUNCT":
            if t.text in ("(", "[", "{"):
                depth += 1
            elif t.text in (")", "]", "}"):
                depth = max(0, depth - 1)
            elif t.text == "," and depth == 0:
                if idx > start:
                    parts.append(tokens[start:idx])
                start = idx + 1
    if start < len(tokens):
        parts.append(tokens[start:])
    return parts


def _is_test_only_attr(attr_inner: Sequence[Token]) -> bool:
    """Return True if the inside of #[...] or #![...] is a strictly test-only cfg(...)."""
    if (
        len(attr_inner) >= 3
        and attr_inner[0].kind == "IDENT"
        and attr_inner[0].text == "cfg"
        and attr_inner[1].kind == "PUNCT"
        and attr_inner[1].text == "("
        and _match_delim(attr_inner, 1, "(", ")") == len(attr_inner) - 1
    ):
        return _eval_cfg_when_not_test(attr_inner[2:-1]) is False
    return False


def _is_rustfmt_skip_attr(attr_inner: Sequence[Token]) -> bool:
    """Return True if the inside of #[...] or #![...] is `rustfmt::skip`."""
    return (
        len(attr_inner) == 3
        and attr_inner[0].kind == "IDENT"
        and attr_inner[0].text == "rustfmt"
        and attr_inner[1].kind == "PUNCT"
        and attr_inner[1].text == "::"
        and attr_inner[2].kind == "IDENT"
        and attr_inner[2].text == "skip"
    )


def _extract_path_attr(attr_inner: Sequence[Token]) -> Optional[str]:
    """If attr_inner is `path = "foo.rs"`, return the unquoted string."""
    if (
        len(attr_inner) == 3
        and attr_inner[0].kind == "IDENT"
        and attr_inner[0].text == "path"
        and attr_inner[1].kind == "PUNCT"
        and attr_inner[1].text == "="
        and attr_inner[2].kind == "STRING"
    ):
        raw = attr_inner[2].text
        if len(raw) >= 2 and raw[0] == '"' and raw[-1] == '"':
            return raw[1:-1]
    return None


def _scan_attached_item_end(tokens: Sequence[Token], start_idx: int) -> int:
    """Return the inclusive end token index of the Rust item/stmt/field/arm starting at start_idx."""
    n = len(tokens)
    if start_idx >= n:
        return n - 1

    idx = start_idx

    # Skip visibility: pub, pub(...)
    if idx < n and tokens[idx].kind == "IDENT" and tokens[idx].text == "pub":
        idx += 1
        if idx < n and tokens[idx].kind == "PUNCT" and tokens[idx].text == "(":
            idx = _match_delim(tokens, idx, "(", ")") + 1

    # Skip qualifiers: default, async, unsafe, extern ["ABI"]
    saw_const = False
    while idx < n and tokens[idx].kind == "IDENT":
        kw = tokens[idx].text
        if kw in ("default", "async", "unsafe"):
            idx += 1
        elif kw == "const":
            saw_const = True
            idx += 1
            break
        elif kw == "extern":
            idx += 1
            if idx < n and tokens[idx].kind == "STRING":
                idx += 1
        else:
            break

    # If `const` was followed by `unsafe` or `fn`, it's a const fn (brace item),
    # otherwise it's a `const X: T = ...;` (semicolon item).
    if saw_const:
        if idx < n and tokens[idx].kind == "IDENT" and tokens[idx].text == "unsafe":
            idx += 1
        if idx < n and tokens[idx].kind == "IDENT" and tokens[idx].text == "fn":
            lead_kw = "fn"
        else:
            lead_kw = "const"
    elif idx < n and tokens[idx].kind == "IDENT":
        lead_kw = tokens[idx].text
    elif idx < n and tokens[idx].kind == "PUNCT" and tokens[idx].text == "{":
        lead_kw = "{"
    else:
        lead_kw = ""

    # Case A: semicolon-terminated declarations/statements (even if RHS contains `{ ... }`)
    if lead_kw in ("const", "static", "type", "use", "let", "return", "break", "continue"):
        return _scan_until_semicolon(tokens, start_idx)

    # Case B: block-or-semicolon items (fn, mod, struct, enum, union, trait, impl)
    if lead_kw in ("fn", "mod", "struct", "enum", "union", "trait", "impl"):
        return _scan_until_brace_or_semi(tokens, start_idx)

    # Case C: bare block expression/statement `{ ... }`
    if lead_kw == "{":
        return _match_delim(tokens, idx, "{", "}")

    # Case D: control flow (`if ... { ... } [else ...]`, `match`, `while`, `for`, `loop`)
    if lead_kw == "if":
        end_i = _scan_until_brace_or_semi(tokens, start_idx)
        while end_i + 1 < n and tokens[end_i + 1].kind == "IDENT" and tokens[end_i + 1].text == "else":
            nxt = end_i + 2
            if nxt < n and tokens[nxt].kind == "IDENT" and tokens[nxt].text == "if":
                end_i = _scan_until_brace_or_semi(tokens, nxt)
            else:
                end_i = _scan_until_brace_or_semi(tokens, nxt)
        return end_i

    if lead_kw in ("match", "while", "for", "loop"):
        return _scan_until_brace_or_semi(tokens, start_idx)

    # Case E: struct field, struct literal field, enum variant, match arm, macro call, or expr stmt
    p_depth = 0
    b_depth = 0
    c_depth = 0
    j = start_idx
    prev_was_bang = False
    while j < n:
        t = tokens[j]
        if t.kind == "PUNCT":
            txt = t.text
            if txt == "(":
                p_depth += 1
            elif txt == ")":
                if p_depth == 0 and b_depth == 0 and c_depth == 0:
                    return max(start_idx, j - 1)
                p_depth = max(0, p_depth - 1)
            elif txt == "[":
                b_depth += 1
            elif txt == "]":
                if p_depth == 0 and b_depth == 0 and c_depth == 0:
                    return max(start_idx, j - 1)
                b_depth = max(0, b_depth - 1)
            elif txt == "{":
                if prev_was_bang and p_depth == 0 and b_depth == 0 and c_depth == 0:
                    # Macro invocation `foo! { ... }` ends at matching `}`.
                    return _match_delim(tokens, j, "{", "}")
                c_depth += 1
            elif txt == "}":
                if p_depth == 0 and b_depth == 0 and c_depth == 0:
                    # Hit enclosing `}` of struct/enum/match without trailing comma.
                    return max(start_idx, j - 1)
                c_depth = max(0, c_depth - 1)
            elif p_depth == 0 and b_depth == 0 and c_depth == 0:
                if txt == "=>":
                    # Match arm: check if RHS starts with a block/control-flow expr.
                    rhs = j + 1
                    if rhs < n and (
                        (tokens[rhs].kind == "PUNCT" and tokens[rhs].text == "{")
                        or (
                            tokens[rhs].kind == "IDENT"
                            and tokens[rhs].text in ("if", "match", "while", "for", "loop")
                        )
                    ):
                        arm_end = _scan_attached_item_end(tokens, rhs)
                        if (
                            arm_end + 1 < n
                            and tokens[arm_end + 1].kind == "PUNCT"
                            and tokens[arm_end + 1].text == ","
                        ):
                            return arm_end + 1
                        return arm_end
                elif txt in (";", ","):
                    return j
            prev_was_bang = txt == "!"
        else:
            prev_was_bang = False
        j += 1

    return n - 1


def _scan_until_semicolon(tokens: Sequence[Token], start_idx: int) -> int:
    n = len(tokens)
    p = b = c = 0
    for j in range(start_idx, n):
        t = tokens[j]
        if t.kind == "PUNCT":
            if t.text == "(":
                p += 1
            elif t.text == ")":
                p = max(0, p - 1)
            elif t.text == "[":
                b += 1
            elif t.text == "]":
                b = max(0, b - 1)
            elif t.text == "{":
                c += 1
            elif t.text == "}":
                c = max(0, c - 1)
            elif t.text == ";" and p == 0 and b == 0 and c == 0:
                return j
    return n - 1


def _scan_until_brace_or_semi(tokens: Sequence[Token], start_idx: int) -> int:
    n = len(tokens)
    p = b = c = 0
    for j in range(start_idx, n):
        t = tokens[j]
        if t.kind == "PUNCT":
            if t.text == "(":
                p += 1
            elif t.text == ")":
                p = max(0, p - 1)
            elif t.text == "[":
                b += 1
            elif t.text == "]":
                b = max(0, b - 1)
            elif t.text == "{":
                c += 1
            elif t.text == "}":
                if c > 0:
                    c -= 1
                    if c == 0 and p == 0 and b == 0:
                        return j
            elif t.text == ";" and p == 0 and b == 0 and c == 0:
                return j
    return n - 1


def find_cfg_test_spans_and_out_of_line_mods(
    tokens: Sequence[Token],
    file_path: Path,
) -> Tuple[bool, List[Tuple[int, int]], List[Path], int]:
    """Analyze a tokenized Rust file for:
      1. `file_is_cfg_test`: True if file has a top-level `#![cfg(test)]` inner attribute.
      2. `token_spans`: list of `(start_tok_idx, end_tok_idx)` inclusive spans for all
         outer `#[cfg(test)]` attached items/fields/arms/blocks.
      3. `out_of_line_test_mod_files`: resolved file paths referenced by
         `#[cfg(test)] [#[path = "..."]] mod <ident>;`.
      4. `prod_rustfmt_skip_count`: count of production `#[rustfmt::skip]` / `#![rustfmt::skip]`
         attributes (for B9 anti-gaming visibility; never misclassified as test code).
    """
    n = len(tokens)
    file_is_cfg_test = False
    spans: List[Tuple[int, int]] = []
    out_of_line_mods: List[Path] = []
    prod_rustfmt_skip_count = 0

    brace_depth = 0
    i = 0
    while i < n:
        t = tokens[i]
        if t.kind == "PUNCT" and t.text == "{":
            brace_depth += 1
            i += 1
            continue
        if t.kind == "PUNCT" and t.text == "}":
            brace_depth = max(0, brace_depth - 1)
            i += 1
            continue

        # Inner attribute `#![...]`
        if (
            t.kind == "PUNCT"
            and t.text == "#"
            and i + 2 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "!"
            and tokens[i + 2].kind == "PUNCT"
            and tokens[i + 2].text == "["
        ):
            end_bracket = _match_delim(tokens, i + 2, "[", "]")
            inner = tokens[i + 3 : end_bracket]
            if brace_depth == 0 and _is_test_only_attr(inner):
                file_is_cfg_test = True
            elif _is_rustfmt_skip_attr(inner):
                prod_rustfmt_skip_count += 1
            i = end_bracket + 1
            continue

        # Outer attribute group: one or more contiguous `#[...]` attributes
        if (
            t.kind == "PUNCT"
            and t.text == "#"
            and i + 1 < n
            and tokens[i + 1].kind == "PUNCT"
            and tokens[i + 1].text == "["
        ):
            group_start = i
            has_cfg_test = False
            group_rustfmt_skips = 0
            path_override: Optional[str] = None
            j = i
            while (
                j + 1 < n
                and tokens[j].kind == "PUNCT"
                and tokens[j].text == "#"
                and tokens[j + 1].kind == "PUNCT"
                and tokens[j + 1].text == "["
            ):
                end_b = _match_delim(tokens, j + 1, "[", "]")
                inner = tokens[j + 2 : end_b]
                if _is_test_only_attr(inner):
                    has_cfg_test = True
                if _is_rustfmt_skip_attr(inner):
                    group_rustfmt_skips += 1
                p_attr = _extract_path_attr(inner)
                if p_attr is not None:
                    path_override = p_attr
                j = end_b + 1

            if has_cfg_test:
                item_end = _scan_attached_item_end(tokens, j)
                spans.append((group_start, item_end))

                # Check for out-of-line `mod <ident>;` declaration
                out_mod = _resolve_out_of_line_mod(tokens, j, item_end, file_path, path_override)
                if out_mod is not None:
                    out_of_line_mods.extend(out_mod)

                i = item_end + 1
                continue

            prod_rustfmt_skip_count += group_rustfmt_skips
            i = j
            continue

        i += 1

    return file_is_cfg_test, spans, out_of_line_mods, prod_rustfmt_skip_count


def _resolve_out_of_line_mod(
    tokens: Sequence[Token],
    item_start: int,
    item_end: int,
    file_path: Path,
    path_override: Optional[str],
) -> Optional[List[Path]]:
    """If tokens[item_start..=item_end] is `[pub...] mod <name>;`, return candidate file paths."""
    if item_end < item_start or tokens[item_end].kind != "PUNCT" or tokens[item_end].text != ";":
        return None
    idx = item_start
    if idx <= item_end and tokens[idx].kind == "IDENT" and tokens[idx].text == "pub":
        idx += 1
        if idx <= item_end and tokens[idx].kind == "PUNCT" and tokens[idx].text == "(":
            idx = _match_delim(tokens, idx, "(", ")") + 1
    if (
        idx + 1 <= item_end
        and tokens[idx].kind == "IDENT"
        and tokens[idx].text == "mod"
        and tokens[idx + 1].kind == "IDENT"
        and idx + 2 == item_end
    ):
        mod_name = tokens[idx + 1].text
        if mod_name.startswith("r#"):
            mod_name = mod_name[2:]
        parent = file_path.parent
        if path_override is not None:
            return [(parent / path_override).resolve()]
        # Standard Rust module file resolution
        if file_path.name in ("lib.rs", "main.rs", "mod.rs"):
            base_dir = parent
        else:
            base_dir = parent / file_path.stem
        candidates = [
            (base_dir / f"{mod_name}.rs").resolve(),
            (base_dir / mod_name / "mod.rs").resolve(),
        ]
        return candidates
    return None


def analyze_prod_source_file(
    src: str, file_path: Path
) -> Tuple[bool, int, int, int, int, int, List[Path], int]:
    """Analyze a `src/*.rs` file.

    Returns:
      (file_is_cfg_test, prod_code, prod_comment, prod_blank, inline_test, total_lines, out_mods, rustfmt_skips)
    """
    tokens, line_has_code, line_has_comment, total_lines = lex_rust(src)
    file_is_cfg_test, token_spans, out_mods, rustfmt_skips = (
        find_cfg_test_spans_and_out_of_line_mods(tokens, file_path)
    )

    if file_is_cfg_test:
        return True, 0, 0, 0, 0, total_lines, out_mods, 0

    # Track which token indices fall inside inline #[cfg(test)] spans
    test_tok_flags = [False] * len(tokens)
    inline_test_line_ranges: List[Tuple[int, int]] = []
    for s_idx, e_idx in token_spans:
        for k in range(s_idx, min(e_idx + 1, len(tokens))):
            test_tok_flags[k] = True
        if s_idx < len(tokens) and e_idx < len(tokens):
            inline_test_line_ranges.append((tokens[s_idx].start_line, tokens[e_idx].end_line))

    # Lines containing any non-test code token
    non_test_code_lines: Set[int] = set()
    for k, tok in enumerate(tokens):
        if not test_tok_flags[k]:
            for ln in range(tok.start_line, tok.end_line + 1):
                non_test_code_lines.add(ln)

    # Lines inside inline #[cfg(test)] ranges (excluding lines that also carry prod code)
    inline_test_lines: Set[int] = set()
    for start_l, end_l in inline_test_line_ranges:
        for ln in range(start_l, end_l + 1):
            if ln not in non_test_code_lines:
                inline_test_lines.add(ln)

    prod_code = 0
    prod_comment = 0
    prod_blank = 0
    inline_test = 0

    for ln in range(1, total_lines + 1):
        if ln in inline_test_lines:
            inline_test += 1
        elif ln in non_test_code_lines:
            prod_code += 1
        elif ln in line_has_comment:
            prod_comment += 1
        else:
            prod_blank += 1

    assert prod_code + prod_comment + prod_blank + inline_test == total_lines, (
        f"line partition mismatch in {file_path}"
    )
    return (
        False,
        prod_code,
        prod_comment,
        prod_blank,
        inline_test,
        total_lines,
        out_mods,
        rustfmt_skips,
    )


def is_dedicated_test_src_path(rel_to_crate: Path) -> bool:
    """Return True if a path under `src/` is a dedicated test file or inside `src/**/tests/`."""
    parts = rel_to_crate.parts
    if not parts or parts[0] != "src":
        return False
    # Any directory component under `src/` named `tests`
    if any(p == "tests" for p in parts[1:-1]):
        return True
    stem = rel_to_crate.stem
    return bool(TEST_STEM_RE.search(stem))


def audit_crate(crate_dir: Path) -> CrateStats:
    stats = CrateStats(crate=crate_dir.name)
    rs_files = sorted(crate_dir.rglob("*.rs"))

    # First pass: classify non-src files and collect `src/` files + out-of-line `#[cfg(test)] mod`
    src_files: List[Tuple[Path, Path]] = []
    for path in rs_files:
        rel = path.relative_to(crate_dir)
        top = rel.parts[0] if rel.parts else ""
        if top == "tests":
            lines = len(path.read_text(encoding="utf-8", errors="replace").splitlines())
            stats.files += 1
            stats.integration_test_loc += lines
            stats.total_loc += lines
        elif top == "examples":
            lines = len(path.read_text(encoding="utf-8", errors="replace").splitlines())
            stats.files += 1
            stats.example_loc += lines
            stats.total_loc += lines
        elif top == "benches":
            lines = len(path.read_text(encoding="utf-8", errors="replace").splitlines())
            stats.files += 1
            stats.bench_loc += lines
            stats.total_loc += lines
        else:
            src_files.append((path, rel))

    # Track paths referenced by `#[cfg(test)] mod <name>;` inside `src/`
    cfg_test_mod_targets: Set[Path] = set()
    cfg_test_mod_dirs: Set[Path] = set()

    # Pre-analyze non-obvious src files; cache results so we only lex each file once.
    analyzed_cache: Dict[Path, Tuple[bool, int, int, int, int, int, List[Path], int]] = {}
    for path, rel in src_files:
        if is_dedicated_test_src_path(rel):
            continue
        src = path.read_text(encoding="utf-8", errors="replace")
        res = analyze_prod_source_file(src, path)
        analyzed_cache[path.resolve()] = res
        for target in res[6]:
            cfg_test_mod_targets.add(target)
            if target.name == "mod.rs" and target.exists():
                cfg_test_mod_dirs.add(target.parent)

    for path, rel in src_files:
        resolved = path.resolve()
        stats.files += 1
        in_cfg_test_dir = any(
            d in resolved.parents for d in cfg_test_mod_dirs
        )
        if is_dedicated_test_src_path(rel) or resolved in cfg_test_mod_targets or in_cfg_test_dir:
            lines = len(path.read_text(encoding="utf-8", errors="replace").splitlines())
            stats.mod_test_loc += lines
            stats.total_loc += lines
            continue

        (
            file_is_cfg_test,
            prod_code,
            prod_comment,
            prod_blank,
            inline_test,
            total_lines,
            _,
            rustfmt_skips,
        ) = analyzed_cache[resolved]
        if file_is_cfg_test:
            stats.mod_test_loc += total_lines
            stats.total_loc += total_lines
        else:
            stats.prod_files += 1
            stats.prod_code_loc += prod_code
            stats.prod_comment_loc += prod_comment
            stats.prod_blank_loc += prod_blank
            stats.prod_raw_loc += prod_code + prod_comment + prod_blank
            stats.inline_test_loc += inline_test
            stats.total_loc += total_lines
            stats.rustfmt_skip_count += rustfmt_skips

    return stats


def audit_workspace(root: Path) -> Dict[str, object]:
    crates_dir = root / "crates"
    if not crates_dir.is_dir():
        raise SystemExit(f"error: crates directory not found at {crates_dir}")

    crate_dirs = sorted(
        p for p in crates_dir.iterdir() if p.is_dir() and (p / "Cargo.toml").is_file()
    )

    prod_crates: List[CrateStats] = []
    dev_crates: List[CrateStats] = []
    prod_total = CrateStats(crate="TOTAL (validator)")
    dev_total = CrateStats(crate="TOTAL (dev-only)")

    for cdir in crate_dirs:
        cstats = audit_crate(cdir)
        if cdir.name in DEV_ONLY_CRATES:
            dev_crates.append(cstats)
            dev_total.add(cstats)
        else:
            prod_crates.append(cstats)
            prod_total.add(cstats)

    return {
        "schema_version": 1,
        "workspace_root": str(root.resolve()),
        "crates": [asdict(c) for c in prod_crates],
        "totals": asdict(prod_total),
        "dev_only_testkit": [asdict(c) for c in dev_crates],
        "dev_only_totals": asdict(dev_total),
    }


def compute_baseline_delta(
    report: Dict[str, object], baseline: Dict[str, object]
) -> Dict[str, object]:
    base_crates = {c["crate"]: c for c in baseline.get("crates", [])}
    cur_crates = {c["crate"]: c for c in report["crates"]}
    all_names = sorted(set(base_crates.keys()) | set(cur_crates.keys()))

    def pct(cur: int, base: int) -> Optional[float]:
        if base == 0:
            return None if cur == 0 else 100.0
        return round(((cur - base) / base) * 100.0, 2)

    per_crate = []
    for name in all_names:
        b = base_crates.get(name, {})
        c = cur_crates.get(name, {})
        b_code = int(b.get("prod_code_loc", 0))
        c_code = int(c.get("prod_code_loc", 0))
        b_raw = int(b.get("prod_raw_loc", 0))
        c_raw = int(c.get("prod_raw_loc", 0))
        b_tot = int(b.get("total_loc", 0))
        c_tot = int(c.get("total_loc", 0))
        per_crate.append(
            {
                "crate": name,
                "baseline_prod_code_loc": b_code,
                "current_prod_code_loc": c_code,
                "delta_prod_code_loc": c_code - b_code,
                "delta_prod_code_pct": pct(c_code, b_code),
                "baseline_prod_raw_loc": b_raw,
                "current_prod_raw_loc": c_raw,
                "delta_prod_raw_loc": c_raw - b_raw,
                "delta_prod_raw_pct": pct(c_raw, b_raw),
                "baseline_total_loc": b_tot,
                "current_total_loc": c_tot,
                "delta_total_loc": c_tot - b_tot,
                "delta_total_pct": pct(c_tot, b_tot),
            }
        )

    bt = baseline["totals"]
    ct = report["totals"]
    totals_delta = {
        "baseline_prod_code_loc": bt["prod_code_loc"],
        "current_prod_code_loc": ct["prod_code_loc"],
        "delta_prod_code_loc": ct["prod_code_loc"] - bt["prod_code_loc"],
        "delta_prod_code_pct": pct(ct["prod_code_loc"], bt["prod_code_loc"]),
        "baseline_prod_raw_loc": bt["prod_raw_loc"],
        "current_prod_raw_loc": ct["prod_raw_loc"],
        "delta_prod_raw_loc": ct["prod_raw_loc"] - bt["prod_raw_loc"],
        "delta_prod_raw_pct": pct(ct["prod_raw_loc"], bt["prod_raw_loc"]),
        "baseline_total_loc": bt["total_loc"],
        "current_total_loc": ct["total_loc"],
        "delta_total_loc": ct["total_loc"] - bt["total_loc"],
        "delta_total_pct": pct(ct["total_loc"], bt["total_loc"]),
    }

    return {"per_crate": per_crate, "totals": totals_delta}


def format_table(report: Dict[str, object], delta: Optional[Dict[str, object]] = None) -> str:
    cols = [
        ("Crate", 19, "<"),
        ("prod_code", 10, ">"),
        ("prod_cmt", 9, ">"),
        ("prod_blk", 9, ">"),
        ("prod_raw", 10, ">"),
        ("inl_test", 9, ">"),
        ("mod_test", 9, ">"),
        ("int_test", 9, ">"),
        ("examples", 9, ">"),
        ("total", 10, ">"),
    ]
    header = " | ".join(f"{name:{align}{w}}" for name, w, align in cols)
    sep = "-+-".join("-" * w for _, w, _ in cols)

    def fmt_row(d: Dict[str, object]) -> str:
        vals = [
            d["crate"],
            f"{d['prod_code_loc']:,}",
            f"{d['prod_comment_loc']:,}",
            f"{d['prod_blank_loc']:,}",
            f"{d['prod_raw_loc']:,}",
            f"{d['inline_test_loc']:,}",
            f"{d['mod_test_loc']:,}",
            f"{d['integration_test_loc']:,}",
            f"{d['example_loc']:,}",
            f"{d['total_loc']:,}",
        ]
        return " | ".join(f"{v:{align}{w}}" for v, (_, w, align) in zip(vals, cols))

    lines = [
        "=== zenon-rs Frozen Code-Only LOC Audit (Production Validator Crates) ===",
        header,
        sep,
    ]
    for c in report["crates"]:
        lines.append(fmt_row(c))
    lines.append(sep)
    lines.append(fmt_row(report["totals"]))
    lines.append(
        f"Note: production #[rustfmt::skip] attributes audited = "
        f"{report['totals']['rustfmt_skip_count']} (counted as prod_code_loc, never test code)."
    )

    dev_list = report["dev_only_testkit"]
    if dev_list:
        lines.append("")
        lines.append("=== Dev-Only Testkit (Excluded from Production Validator LOC) ===")
        lines.append(header)
        lines.append(sep)
        for c in dev_list:
            lines.append(fmt_row(c))

    if delta is not None:
        lines.append("")
        lines.append("=== Delta vs Baseline (prod_code_loc = Frozen v2 Metric) ===")
        d_cols = [
            ("Crate", 19, "<"),
            ("base_code", 10, ">"),
            ("cur_code", 10, ">"),
            ("delta_code", 11, ">"),
            ("delta_%", 9, ">"),
            ("delta_raw", 11, ">"),
            ("raw_%", 9, ">"),
        ]
        lines.append(" | ".join(f"{n:{a}{w}}" for n, w, a in d_cols))
        lines.append("-+-".join("-" * w for _, w, _ in d_cols))

        def fmt_pct(v: Optional[float]) -> str:
            if v is None:
                return "n/a"
            return f"{v:+.2f}%"

        for row in delta["per_crate"]:
            vals = [
                row["crate"],
                f"{row['baseline_prod_code_loc']:,}",
                f"{row['current_prod_code_loc']:,}",
                f"{row['delta_prod_code_loc']:+,}",
                fmt_pct(row["delta_prod_code_pct"]),
                f"{row['delta_prod_raw_loc']:+,}",
                fmt_pct(row["delta_prod_raw_pct"]),
            ]
            lines.append(" | ".join(f"{v:{a}{w}}" for v, (_, w, a) in zip(vals, d_cols)))
        lines.append("-+-".join("-" * w for _, w, _ in d_cols))
        td = delta["totals"]
        tvals = [
            "TOTAL (validator)",
            f"{td['baseline_prod_code_loc']:,}",
            f"{td['current_prod_code_loc']:,}",
            f"{td['delta_prod_code_loc']:+,}",
            fmt_pct(td["delta_prod_code_pct"]),
            f"{td['delta_prod_raw_loc']:+,}",
            fmt_pct(td["delta_prod_raw_pct"]),
        ]
        lines.append(" | ".join(f"{v:{a}{w}}" for v, (_, w, a) in zip(tvals, d_cols)))

    return "\n".join(lines)


def run_self_tests() -> None:
    """Verify tricky Rust lexical & #[cfg(test)] parsing edge cases."""
    sample = '''// top comment
/* outer /* nested */ still comment */
pub fn demo<'a, 'b>(s: &'a str, c: char) -> &'b str {
    let raw = r#"
// inside raw string is code!

/* not a comment */
"#;
    let bstr = b"hello \\"world\\"";
    let bch = b'\\'';
    let ch = '\\'';
    let r#type = 'z';
    let _ = (raw, bstr, bch, ch, r#type, c, s);
    #[cfg(not(test))]
    let prod_only = 1;
    #[cfg(test)]
    {
        let test_stmt = 2;
    }
    ""
}

struct S {
    a: u8,
    #[cfg(test)]
    hook: Option<u8>,
}

enum E {
    A,
    #[cfg(test)]
    B,
}

#[rustfmt::skip]
const PROD_TABLE: [u8; 3] = [1, 2, 3];

#[rustfmt::skip]
#[cfg(test)]
fn skipped_test_only() {
    let y = 2;
}

#[cfg(all(test, feature = "bend-faults"))]
fn fault_test_only() {
    let x = 1;
}

#[cfg(test)]
mod tests {
    // comment inside test module

    #[test]
    fn works() {
        let s = "/* } */";
    }
}
'''
    is_test, prod_code, prod_cmt, prod_blk, inl_test, total, _, rf_skips = (
        analyze_prod_source_file(sample, Path("dummy.rs"))
    )
    assert not is_test
    assert total == len(sample.splitlines())
    assert prod_cmt == 2, f"expected 2 prod comments, got {prod_cmt}"
    assert prod_blk == 6, f"expected 6 prod blank lines, got {prod_blk}"
    assert rf_skips == 1, f"expected 1 prod #[rustfmt::skip], got {rf_skips}"
    # Inline test lines:
    # - #[cfg(test)] { let test_stmt = 2; } => 4 lines
    # - #[cfg(test)] hook: Option<u8>, => 2 lines
    # - #[cfg(test)] B, => 2 lines
    # - #[rustfmt::skip] #[cfg(test)] fn skipped_test_only() { ... } => 5 lines
    # - #[cfg(all(test, ...))] fn fault_test_only() { ... } => 4 lines
    # - #[cfg(test)] mod tests { ... } => 9 lines
    # Standalone #[rustfmt::skip] const PROD_TABLE ... (2 lines) stays in prod_code_loc!
    assert inl_test == 26, f"expected 26 inline test lines, got {inl_test}"
    assert prod_code + prod_cmt + prod_blk + inl_test == total

    # Verify file-level #![cfg(test)]
    inner_cfg = "#![cfg(test)]\nfn helper() {}\n"
    is_test2, _, _, _, _, total2, _, _ = analyze_prod_source_file(inner_cfg, Path("h.rs"))
    assert is_test2 and total2 == 2

    # Verify non-test word filenames aren't misclassified
    assert not is_dedicated_test_src_path(Path("src/latest.rs"))
    assert not is_dedicated_test_src_path(Path("src/attestation.rs"))
    assert is_dedicated_test_src_path(Path("src/tests.rs"))
    assert is_dedicated_test_src_path(Path("src/foo_tests.rs"))
    assert is_dedicated_test_src_path(Path("src/tests/stubs.rs"))
    assert is_dedicated_test_src_path(Path("src/test_support.rs"))


def find_workspace_root() -> Path:
    here = Path(__file__).resolve().parent
    for cand in [here.parent, Path.cwd()]:
        if (cand / "Cargo.toml").is_file() and (cand / "crates").is_dir():
            return cand
    return Path.cwd()


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Frozen code-only Rust LOC auditor for zenon-rs")
    parser.add_argument("--root", type=Path, default=None, help="Workspace root path")
    parser.add_argument("--json", action="store_true", help="Output JSON instead of table")
    parser.add_argument(
        "--baseline",
        type=Path,
        default=None,
        help="Compare against a frozen JSON baseline generated by --json",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in Rust lexer and #[cfg(test)] self-tests and exit",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        run_self_tests()
        print("loc_audit.py self-tests PASSED")
        return 0

    root = args.root.resolve() if args.root else find_workspace_root()
    report = audit_workspace(root)

    delta = None
    if args.baseline is not None:
        baseline = json.loads(args.baseline.read_text(encoding="utf-8"))
        delta = compute_baseline_delta(report, baseline)
        report["baseline_delta"] = delta

    if args.json:
        print(json.dumps(report, indent=2))
    else:
        print(format_table(report, delta))
    return 0


if __name__ == "__main__":
    sys.exit(main())
