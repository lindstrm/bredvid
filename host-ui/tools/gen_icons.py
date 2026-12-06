#!/usr/bin/env python3
"""Draws Bredvid's icons with the stdlib only (zlib + struct). The mark: a monitor
outline with two smaller displays stacked beside it.

  icons/icon.ico            app icon, 16-256 px (PNG-compressed entries): mint displays on a
                            dark rounded square
  icons/icon.png            256 px app icon
  icons/32x32.png, 128x128.png
  icons/tray-idle.png       32 px tray icons, transparent: grey displays
  icons/tray-streaming.png  ... mint (a device is showing this picture)
  icons/tray-warning.png    ... amber (something needs a look)

Usage: python3 tools/gen_icons.py [out_dir]   (default: icons/ next to tools/)
"""
import struct
import sys
import zlib
from pathlib import Path

MINT = (0x3D, 0xF5, 0xB8)
AMBER = (0xF5, 0xB0, 0x3D)
GREY = (0x9A, 0xA0, 0xA6)
WHITE = (0xF2, 0xF4, 0xF5)
BACKGROUND = (0x12, 0x15, 0x18)

# The mark in a 64-unit box: (x0, y0, x1, y1, corner radius).
MONITOR = (4.0, 15.0, 38.0, 49.0, 4.0)
MONITOR_STROKE = 4.5
# Two smaller displays stacked beside the monitor, spanning its height.
TABLETS = ((42.0, 15.0, 60.0, 30.0, 3.0), (42.0, 34.0, 60.0, 49.0, 3.0))


def in_rounded(x, y, rect):
    x0, y0, x1, y1, r = rect
    if x < x0 or x > x1 or y < y0 or y > y1:
        return False
    cx = min(max(x, x0 + r), x1 - r)
    cy = min(max(y, y0 + r), y1 - r)
    return (x - cx) ** 2 + (y - cy) ** 2 <= r * r


def shrink(rect, d):
    x0, y0, x1, y1, r = rect
    return (x0 + d, y0 + d, x1 - d, y1 - d, max(r - d, 0.0))


def render(size, outline, fill, background=None, scale=1.0):
    """RGBA rows. `scale` < 1 draws the mark smaller, centred (for the app icon)."""
    ss = 4  # supersampling per axis
    inner = shrink(MONITOR, MONITOR_STROKE)
    bg_rect = (0.0, 0.0, 64.0, 64.0, 14.0)
    rows = []
    for py in range(size):
        row = bytearray()
        for px in range(size):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(ss):
                for sx in range(ss):
                    u = (px + (sx + 0.5) / ss) * 64.0 / size
                    v = (py + (sy + 0.5) / ss) * 64.0 / size
                    mu = (u - 32.0) / scale + 32.0
                    mv = (v - 32.0) / scale + 32.0
                    color = None
                    if any(in_rounded(mu, mv, t) for t in TABLETS):
                        color = fill
                    elif in_rounded(mu, mv, MONITOR) and not in_rounded(mu, mv, inner):
                        color = outline
                    elif background is not None and in_rounded(u, v, bg_rect):
                        color = background
                    if color is not None:
                        acc[0] += color[0]
                        acc[1] += color[1]
                        acc[2] += color[2]
                        acc[3] += 1.0
            n = ss * ss
            alpha = acc[3] / n
            if acc[3] > 0:
                row += bytes([round(acc[0] / acc[3]), round(acc[1] / acc[3]),
                              round(acc[2] / acc[3]), round(alpha * 255)])
            else:
                row += bytes([0, 0, 0, 0])
        rows.append(bytes(row))
    return rows


def png(size, rows):
    raw = b"".join(b"\x00" + r for r in rows)

    def chunk(tag, data):
        return (struct.pack(">I", len(data)) + tag + data
                + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF))

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def app_png(size):
    return png(size, render(size, WHITE, MINT, background=BACKGROUND, scale=0.78))


def ico(sizes):
    images = [app_png(s) for s in sizes]
    header = struct.pack("<HHH", 0, 1, len(sizes))
    offset = 6 + 16 * len(sizes)
    entries = b""
    for s, data in zip(sizes, images):
        dim = 0 if s >= 256 else s
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return header + entries + b"".join(images)


def main():
    here = Path(__file__).resolve().parent.parent
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else here / "icons"
    out.mkdir(parents=True, exist_ok=True)
    files = {
        "icon.ico": ico([16, 24, 32, 48, 64, 128, 256]),
        "icon.png": app_png(256),
        "32x32.png": app_png(32),
        "128x128.png": app_png(128),
        "tray-idle.png": png(32, render(32, WHITE, GREY)),
        "tray-streaming.png": png(32, render(32, WHITE, MINT)),
        "tray-warning.png": png(32, render(32, WHITE, AMBER)),
    }
    for name, data in files.items():
        (out / name).write_bytes(data)
        print(f"wrote {out / name} ({len(data)} bytes)")


if __name__ == "__main__":
    main()
