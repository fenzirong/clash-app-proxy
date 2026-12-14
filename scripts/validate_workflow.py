#!/usr/bin/env python3
"""Validate .github/workflows/build.yml.

Three checks, all fatal:
  1. PyYAML ``safe_load`` parses the file and every job has steps.
  2. Every ``run:`` block whose step shell is bash (explicit or the Linux
     default) passes ``bash -n``.
  3. The Android packaging invariants from the E2E audit still hold:
     the exact mihomo/hev asset selectors are present, neither download step is
     ``continue-on-error``, both fail on a missing/undersized artifact, and the
     ProGuard keeps for JNI + @JavascriptInterface are appended.

Usage: python scripts/validate_workflow.py
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
WORKFLOW = ROOT / ".github" / "workflows" / "build.yml"

ANDROID_JOB = "build-android"


def find_bash() -> str:
    """Prefer Git Bash on Windows so native paths work; fall back to bash."""
    env = os.environ.get("VALIDATE_BASH")
    if env:
        return env
    for candidate in (
        r"E:\bg\Git\bin\bash.exe",
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files (x86)\Git\bin\bash.exe",
    ):
        if Path(candidate).is_file():
            return candidate
    found = shutil.which("bash")
    if found:
        return found
    raise SystemExit("no bash found; set VALIDATE_BASH=/path/to/bash")


def check_yaml(text: str) -> dict:
    try:
        data = yaml.safe_load(text)
    except yaml.YAMLError as exc:  # pragma: no cover - fatal path
        raise SystemExit(f"YAML parse failed: {exc}") from exc
    if not isinstance(data, dict) or "jobs" not in data:
        raise SystemExit("workflow has no `jobs:` mapping")
    for job_name, job in data["jobs"].items():
        if not isinstance(job, dict) or not job.get("steps"):
            raise SystemExit(f"job {job_name!r} has no steps")
    return data


def check_bash_syntax(data: dict, bash: str) -> int:
    checked = 0
    failures: list[str] = []
    for job_name, job in data["jobs"].items():
        for index, step in enumerate(job["steps"]):
            script = step.get("run")
            if not script:
                continue
            shell = str(step.get("shell", "bash"))
            # PowerShell blocks are Windows-only and `bash -n` would mangle them.
            if shell.startswith("pwsh") or shell.startswith("powershell"):
                continue
            label = f"{job_name}[{index}] {step.get('name', '<unnamed>')}"
            with tempfile.NamedTemporaryFile(
                "w", suffix=".sh", delete=False, encoding="utf-8", newline="\n"
            ) as handle:
                handle.write(script)
                tmp = handle.name
            try:
                result = subprocess.run(
                    [bash, "-n", tmp],
                    capture_output=True,
                    text=True,
                    check=False,
                )
            finally:
                os.unlink(tmp)
            checked += 1
            if result.returncode != 0:
                failures.append(f"{label}: {result.stderr.strip()}")
    for failure in failures:
        print(f"::error::bash -n {failure}")
    print(f"bash -n: {checked - len(failures)}/{checked} run blocks OK")
    return len(failures)


def check_android_invariants(text: str) -> list[str]:
    problems: list[str] = []
    must_contain = {
        "mihomo asset regex (primary)": r'test("^mihomo-android-arm64-v8-v[0-9.]+\\.gz$")',
        "mihomo asset regex (fallback)": r'test("^mihomo-android-arm64-v8.*\\.gz$")',
        "hev exact asset selector": 'select(.name == "hev-socks5-tunnel.aar")',
        "hev aar entry": "jni/arm64-v8a/libhev-socks5-tunnel.so",
        "mihomo 1 MB floor": '[ "$SIZE" -lt 1048576 ]',
        "hev 50 KB floor": '[ "$SIZE" -lt 51200 ]',
        "proguard jni keep": "-keep class hev.htproxy.** { *; }",
        "proguard bridge keep": "-keep class com.clashappproxy.app.MainActivity$AndroidBridge { *; }",
        "proguard annotation attributes": "-keepattributes *Annotation*",
    }
    for label, needle in must_contain.items():
        if needle not in text:
            problems.append(f"missing {label}: {needle!r}")
    return problems


def check_no_continue_on_error(data: dict) -> list[str]:
    problems: list[str] = []
    job = data["jobs"].get(ANDROID_JOB)
    if job is None:
        return [f"job {ANDROID_JOB!r} is missing"]
    for step in job["steps"]:
        name = str(step.get("name", ""))
        if "Mihomo Android core" in name or "hev-socks5-tunnel" in name:
            if "continue-on-error" in step:
                problems.append(f"step {name!r} still sets continue-on-error")
    return problems


def main() -> int:
    text = WORKFLOW.read_text(encoding="utf-8")
    data = check_yaml(text)
    print(f"YAML safe_load: OK ({len(data['jobs'])} jobs)")

    bash = find_bash()
    failures = check_bash_syntax(data, bash)
    problems = check_android_invariants(text) + check_no_continue_on_error(data)
    for problem in problems:
        print(f"::error::{problem}")
    if problems:
        return 1
    print(
        "Android packaging invariants: OK "
        f"({len(data['jobs'][ANDROID_JOB]['steps'])} steps)"
    )
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
