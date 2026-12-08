#!/usr/bin/env python3
"""Generate the Clash App Proxy icon set using only the Python standard library.

Design: a rounded "shield" filled with a blue -> cyan vertical gradient with a
white lightning bolt through the middle — the mark for a proxy / routing tool.
Antialiasing comes from supersampling, and the PNG/ICO containers are written by
hand with `struct` + `zlib`, so Pillow is not required.

Outputs (into src-tauri/icons/):
    32x32.png        Windows taskbar / tray
    128x128.png      Linux + generic
    128x128@2x.png   256px HiDPI  (macOS/Windows @2x, Android xxxhdpi)
    icon.png         512px source icon (Tauri default / macOS icns base)
    icon.ico         Windows multi-size: 16/24/32/48/64 as DIB + 128/256 as PNG

Usage:
    python scripts/generate_icons.py
"""

from __future__ import annotations

import math
import os
import struct
import zlib

OUT_DIR = os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src-tauri", "icons")
)

# --- palette -----------------------------------------------------------------
TOP = (0x0B, 0x57, 0xD0)      # deep blue
BOTTOM = (0x22, 0xD3, 0xEE)   # cyan
BOLT = (0xF7, 0xFB, 0xFF)     # near-white

# --- shield geometry, in 0..1 unit space ------------------------------------
CX = 0.5
TOP_CY, HW, HH, RADIUS = 0.33, 0.335, 0.245, 0.10
# The taper must start exactly where the rounded box is still at full width
# (TOP_CY + HH - RADIUS), otherwise the union leaves a visible ledge on the
# shield's shoulders.
TAPER_START, TAPER_END, TAPER_POW = 0.475, 0.93, 0.62

BOLT_POLY = [
    (0.585, 0.165),
    (0.330, 0.545),
    (0.470, 0.545),
    (0.405, 0.820),
    (0.670, 0.430),
    (0.520, 0.430),
]


def _clamp(value: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if value < lo else hi if value > hi else value


def _mix(a, b, t):
    return (
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    )


def _sd_round_box(px, py, cx, cy, hw, hh, r):
    """Signed distance to a rounded box; <= 0 means inside."""
    qx = abs(px - cx) - hw + r
    qy = abs(py - cy) - hh + r
    return math.hypot(max(qx, 0.0), max(qy, 0.0)) + min(max(qx, qy), 0.0) - r


def _inside_shield(x: float, y: float) -> bool:
    if _sd_round_box(x, y, CX, TOP_CY, HW, HH, RADIUS) <= 0.0:
        return True
    if TAPER_START <= y <= TAPER_END:
        t = (y - TAPER_START) / (TAPER_END - TAPER_START)
        half_w = HW * ((1.0 - t) ** TAPER_POW)
        return abs(x - CX) <= half_w
    return False


def _point_in_poly(x: float, y: float, poly) -> bool:
    inside = False
    count = len(poly)
    for i in range(count):
        x1, y1 = poly[i]
        x2, y2 = poly[(i + 1) % count]
        if (y1 > y) != (y2 > y):
            x_cross = x1 + (y - y1) * (x2 - x1) / (y2 - y1)
            if x < x_cross:
                inside = not inside
    return inside


def render_rgba(size: int):
    """Render one size as a list of RGBA byte rows (top-down)."""
    ss = 4 if size <= 128 else 2
    sub = ss * ss
    step = 1.0 / (size * ss)
    rows = []

    for py in range(size):
        row = bytearray()
        for px in range(size):
            r_acc = g_acc = b_acc = 0.0
            covered = 0.0
            for sy in range(ss):
                y = (py * ss + sy + 0.5) * step
                for sx in range(ss):
                    x = (px * ss + sx + 0.5) * step
                    if not _inside_shield(x, y):
                        continue
                    covered += 1.0

                    t = _clamp((y - 0.08) / (0.94 - 0.08)) ** 0.9
                    col = _mix(TOP, BOTTOM, t)

                    # Soft highlight in the upper-left keeps the mark from going flat.
                    d = math.hypot(x - 0.34, y - 0.26)
                    if d < 0.30:
                        col = _mix(col, (255.0, 255.0, 255.0), 0.22 * (1.0 - d / 0.30))

                    if _point_in_poly(x, y, BOLT_POLY):
                        col = BOLT

                    r_acc += col[0]
                    g_acc += col[1]
                    b_acc += col[2]

            if covered <= 0.0:
                row += b"\x00\x00\x00\x00"
            else:
                alpha = int(min(255.0, covered * 255.0 / sub + 0.5))
                row += bytes(
                    (
                        int(min(255.0, r_acc / covered + 0.5)),
                        int(min(255.0, g_acc / covered + 0.5)),
                        int(min(255.0, b_acc / covered + 0.5)),
                        alpha,
                    )
                )
        rows.append(bytes(row))

    return rows


def _chunk(tag: bytes, data: bytes) -> bytes:
    return (
        struct.pack(">I", len(data))
        + tag
        + data
        + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    )


def png_bytes(rows, size: int) -> bytes:
    raw = b"".join(b"\x00" + row for row in rows)  # filter type 0 per scanline
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)  # 8-bit RGBA
    return (
        b"\x89PNG\r\n\x1a\n"
        + _chunk(b"IHDR", ihdr)
        + _chunk(b"IDAT", zlib.compress(raw, 9))
        + _chunk(b"IEND", b"")
    )


def dib_bytes(rows, size: int) -> bytes:
    """32-bit bottom-up BGRA DIB + 1bpp AND mask, as stored inside a .ico."""
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    pixels = bytearray()
    for y in range(size - 1, -1, -1):
        row = rows[y]
        for x in range(size):
            i = x * 4
            pixels += bytes((row[i + 2], row[i + 1], row[i], row[i + 3]))
    mask_stride = ((size + 31) // 32) * 4
    return header + bytes(pixels) + b"\x00" * (mask_stride * size)


def ico_bytes(entries) -> bytes:
    header = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    directory = bytearray()
    blobs = bytearray()
    for size, payload in entries:
        dim = 0 if size >= 256 else size  # 0 encodes 256 in the ICO header
        directory += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(payload), offset)
        offset += len(payload)
        blobs += payload
    return header + bytes(directory) + bytes(blobs)


def main() -> int:
    os.makedirs(OUT_DIR, exist_ok=True)
    cache = {}

    def art(size: int):
        if size not in cache:
            cache[size] = render_rgba(size)
        return cache[size]

    targets = (
        ("32x32.png", 32),
        ("128x128.png", 128),
        ("128x128@2x.png", 256),
        ("icon.png", 512),
    )

    for name, size in targets:
        payload = png_bytes(art(size), size)
        path = os.path.join(OUT_DIR, name)
        with open(path, "wb") as handle:
            handle.write(payload)
        print(f"wrote {name:<16} {size}x{size}  {len(payload):>7} bytes")

    entries = []
    for size in (16, 24, 32, 48, 64):
        entries.append((size, dib_bytes(art(size), size)))
    for size in (128, 256):
        entries.append((size, png_bytes(art(size), size)))

    ico = ico_bytes(entries)
    path = os.path.join(OUT_DIR, "icon.ico")
    with open(path, "wb") as handle:
        handle.write(ico)
    print(f"wrote {'icon.ico':<16} {'multi':>9}  {len(ico):>7} bytes")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
