#!/usr/bin/env python3
"""Guard against nested block comments in the Kotlin overlay sources.

Kotlin *does* nest block comments, so a stray ``/*`` inside a KDoc block (for
example ``assets/geo/*`` written inside a ``/** ... */`` doc) swallows every
following line up to the next ``*/`` and the file stops compiling. This walks
each source, tracks block-comment depth and Kotlin string literals, and fails on
any ``/*`` that appears while a comment is already open.

Usage: python scripts/check_kt_comments.py
"""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
JAVA_ROOT = ROOT / "android-overlay" / "app" / "src" / "main" / "java"


def scan(path: Path) -> list[str]:
    """Return one message per offending / unterminated block comment."""
    text = path.read_text(encoding="utf-8")
    problems: list[str] = []

    depth = 0
    comment_start_line = 0
    line = 1
    index = 0
    length = len(text)

    while index < length:
        char = text[index]

        if char == "\n":
            line += 1
            index += 1
            continue

        # Inside a block comment: only `/*` and `*/` matter.
        if depth > 0:
            if text.startswith("/*", index):
                problems.append(
                    f"{path}:{line}: nested `/*` inside block comment opened at line "
                    f"{comment_start_line} - Kotlin nests comments, so this breaks the file"
                )
                depth += 1
                index += 2
                continue
            if text.startswith("*/", index):
                depth -= 1
                index += 2
                continue
            index += 1
            continue

        # Outside a comment: skip line comments wholesale.
        if text.startswith("//", index):
            newline = text.find("\n", index)
            if newline == -1:
                break
            index = newline
            continue

        if text.startswith("/*", index):
            depth += 1
            comment_start_line = line
            index += 2
            continue

        # String literals: `"""..."""` raw, then `"..."` with escapes.
        if text.startswith('"""', index):
            end = text.find('"""', index + 3)
            if end == -1:
                problems.append(f"{path}:{line}: unterminated raw string")
                break
            line += text.count("\n", index, end)
            index = end + 3
            continue

        if char == '"':
            index += 1
            while index < length:
                if text[index] == "\\":
                    index += 2
                    continue
                if text[index] == '"':
                    index += 1
                    break
                if text[index] == "\n":
                    line += 1
                index += 1
            continue

        if char == "'":
            index += 1
            while index < length:
                if text[index] == "\\":
                    index += 2
                    continue
                if text[index] == "'":
                    index += 1
                    break
                index += 1
            continue

        index += 1

    if depth > 0:
        problems.append(
            f"{path}:{line}: unterminated block comment opened at line {comment_start_line}"
        )
    return problems


def main() -> int:
    if len(sys.argv) > 1:
        files = [Path(arg).resolve() for arg in sys.argv[1:]]
    else:
        files = sorted(JAVA_ROOT.rglob("*.kt"))
    if not files:
        print(f"::error::no .kt files under {JAVA_ROOT}")
        return 1

    problems: list[str] = []
    for path in files:
        problems.extend(scan(path))

    for problem in problems:
        print(f"::error::{problem}")
    if problems:
        return 1
    print(f"Kotlin block comments: OK ({len(files)} files, 0 nested substrings)")
    for path in files:
        print(f"  checked {path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
