#!/usr/bin/env python3
"""Give the generated Android build a Maven fallback that survives HTTP 429s.

v0.3.5 (run 49497975919, job "Android · APK (aarch64)") failed before compiling
anything: Gradle was still configuring `:buildSrc` and gave up with

    Could not resolve org.jetbrains.kotlin:kotlin-stdlib:2.4.21
      Required by: buildscript of project ':buildSrc'
      > Repository Gradle Central Plugin Repository is disabled due to earlier error
        > Could not GET 'https://repo.maven.apache.org/maven2/org/jetbrains/kotlin/
                       kotlin-gradle-plugins-bom/2.4.21/kotlin-gradle-plugins-bom-2.4.21.pom'
          > Received status code 429 from server: Too Many Requests

`plugins.gradle.org/m2` is a proxy in front of Maven Central, and Central
throttles the shared GitHub-runner IP pool. When a repository answers 429,
Gradle disables it for the remainder of the build instead of falling through to
the next one, so a single throttled POM kills the whole APK job.

`buildSrc` resolves the `kotlin-dsl` plugin marker through its own
`pluginManagement` repositories — exactly the container that got disabled. This
script puts public mirrors in front of the Gradle Plugin Portal there, so a
throttled portal is no longer fatal:

    pluginManagement {
        repositories {
            maven { url = uri("https://maven.aliyun.com/repository/gradle-plugin") }  # injected
            maven { url = uri("https://maven.aliyun.com/repository/public") }         # injected
            gradlePluginPortal()                                                     # original, kept
        }
    }

Everything is additive: the template's own repositories stay in place and keep
their order, so a healthy build resolves exactly as before. The script is
idempotent and re-runnable, and it verifies brace balance plus mirror presence
before reporting success.

Usage:
    python3 android-overlay/patch_gradle_mirrors.py <path/to/gen/android>
"""

from __future__ import annotations

import sys
from pathlib import Path

#: Idempotency marker: present in every block this script injects.
MARKER = "android-overlay/patch_gradle_mirrors.py"

#: Mirrors placed ahead of the template's own repositories. The Aliyun entries
#: proxy Central and the Plugin Portal and are not subject to runner-pool
#: throttling; the direct Central host is the last resort.
MIRRORS = (
    "https://maven.aliyun.com/repository/gradle-plugin",
    "https://maven.aliyun.com/repository/public",
    "https://repo1.maven.org/maven2",
)


def repo_entries(indent: str, kotlin_dsl: bool) -> str:
    """`maven { ... }` lines for every mirror, at the requested indentation."""
    out = []
    for url in MIRRORS:
        if kotlin_dsl:
            out.append(f'{indent}maven {{ url = uri("{url}") }}\n')
        else:
            out.append(f"{indent}maven {{ url '{url}' }}\n")
    return "".join(out)


def standalone_block(kotlin_dsl: bool) -> str:
    """A complete `pluginManagement { repositories { ... } }` block."""
    return (
        f"// Injected by {MARKER} (v0.3.6).\n"
        "// Maven Central answers 429 to the shared runner IP pool and Gradle then\n"
        "// disables the repository instead of retrying, so mirrors are tried first.\n"
        "pluginManagement {\n"
        "    repositories {\n"
        + repo_entries("        ", kotlin_dsl)
        + "    }\n"
        "}\n"
    )


def block_span(text: str, keyword: str) -> tuple[int, int] | None:
    """Brace-matched (open, close) offsets of `keyword { ... }`, if present."""
    idx = text.find(keyword)
    while idx != -1:
        brace = text.find("{", idx + len(keyword))
        if brace != -1 and not text[idx + len(keyword):brace].strip():
            depth = 0
            for pos in range(brace, len(text)):
                if text[pos] == "{":
                    depth += 1
                elif text[pos] == "}":
                    depth -= 1
                    if depth == 0:
                        return brace, pos
        idx = text.find(keyword, idx + 1)
    return None


def rewrite(text: str, kotlin_dsl: bool) -> str:
    """Insert mirrors into an existing pluginManagement block, or prepend one."""
    pm = block_span(text, "pluginManagement")
    if pm is None:
        # Kotlin DSL requires pluginManagement to be the first block in the file.
        return standalone_block(kotlin_dsl) + "\n" + text

    pm_open, pm_close = pm
    repos = block_span(text[pm_open + 1:pm_close], "repositories")
    if repos is not None:
        repo_open, _ = repos
        after_brace = pm_open + 1 + repo_open + 1
        newline = text.find("\n", after_brace)
        insert_at = newline + 1 if newline != -1 else after_brace
        injected = (
            f"\n        // Injected by {MARKER}: mirrors first, template repos below.\n"
            + repo_entries("        ", kotlin_dsl)
        )
        return text[:insert_at] + injected + text[insert_at:]

    # pluginManagement exists but carries no repositories block.
    newline = text.find("\n", pm_open)
    insert_at = newline + 1 if newline != -1 else pm_open + 1
    injected = (
        f"    // Injected by {MARKER}.\n"
        "    repositories {\n"
        + repo_entries("        ", kotlin_dsl)
        + "    }\n"
    )
    return text[:insert_at] + injected + text[insert_at:]


def patch_settings(path: Path) -> str:
    kotlin_dsl = path.suffix == ".kts"
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"// Generated by {MARKER} (v0.3.6).\n"
            "// buildSrc resolves the kotlin-dsl plugin marker through these repositories.\n"
            + standalone_block(kotlin_dsl),
            encoding="utf-8",
        )
        return "created"

    original = path.read_text(encoding="utf-8")
    if MARKER in original:
        return "already patched"
    path.write_text(rewrite(original, kotlin_dsl), encoding="utf-8")
    return "patched"


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2

    android_root = Path(argv[1])
    if not android_root.is_dir():
        print(f"error: {android_root} is not a directory", file=sys.stderr)
        return 1

    build_src = android_root / "buildSrc"
    if not build_src.is_dir():
        print(f"note: {build_src} does not exist; nothing to patch")
        return 0

    target = next(
        (build_src / name for name in ("settings.gradle.kts", "settings.gradle")
         if (build_src / name).exists()),
        build_src / "settings.gradle.kts",
    )

    print(f"{patch_settings(target)}: {target}")

    # Prove the result instead of trusting the string surgery.
    text = target.read_text(encoding="utf-8")
    if text.count("{") != text.count("}"):
        print(f"error: unbalanced braces in {target}", file=sys.stderr)
        return 1
    missing = [url for url in MIRRORS if url not in text]
    if missing:
        print(f"error: mirrors missing from {target}: {missing}", file=sys.stderr)
        return 1
    if "pluginManagement" not in text:
        print(f"error: no pluginManagement block in {target}", file=sys.stderr)
        return 1

    print(f"ok: {target} carries {len(MIRRORS)} mirrors, balanced braces, pluginManagement present")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
