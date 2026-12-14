#!/usr/bin/env python3
"""Make the Android app package its native libraries the legacy (extracted) way.

`libmihomo.so` is not only mapped into the JVM: `TProxyService` executes it as a
subprocess, which needs a real file on the filesystem instead of a library the
package manager maps straight out of the APK. The old way to guarantee that was
`android:extractNativeLibs="true"` in the manifest — but AGP 8 aborts packaging
with

    android:extractNativeLibs is set to "true" in AndroidManifest.xml. Avoid
    setting android:extractNativeLibs="true" explicitly in AndroidManifest.xml,
    and instead set android.packagingOptions.jniLibs.useLegacyPackaging to true
    in the build script.

so the same behaviour is requested from the build script instead. A second
`android { }` block is appended, which both DSLs treat as an ordinary
configuration call — that avoids any brace surgery on a file the Tauri template
regenerates on every `tauri android init`.

Usage:
    python3 android-overlay/patch_packaging_options.py <path/to/app/build.gradle[.kts]>
"""

from __future__ import annotations

import sys
from pathlib import Path

#: Idempotency marker: any existing setting (Kotlin or Groovy) contains this.
MARKER = "useLegacyPackaging"

BLOCK = """
// Injected by android-overlay/patch_packaging_options.py.
// The bundled `libmihomo.so` is executed as a subprocess by the VPN service, so
// the package manager has to extract it to a real path at install time. AGP 8
// rejects `android:extractNativeLibs="true"` in the manifest and points here.
android {
    packagingOptions {
        jniLibs {
            useLegacyPackaging = true
        }
    }
}
"""


def patch(build_file: Path) -> str:
    """Append the packaging block once; return a line describing what happened."""
    raw = build_file.read_text(encoding="utf-8")
    if MARKER in raw:
        return "= useLegacyPackaging already configured"

    separator = "" if raw.endswith("\n") else "\n"
    build_file.write_text(raw + separator + BLOCK, encoding="utf-8")
    return f"+ packagingOptions.jniLibs.useLegacyPackaging = true ({build_file.name})"


def main(argv: "list[str]") -> int:
    if len(argv) < 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2

    build_file = Path(argv[1])
    if not build_file.is_file():
        print(f"error: {build_file} does not exist", file=sys.stderr)
        return 1

    print(patch(build_file))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
