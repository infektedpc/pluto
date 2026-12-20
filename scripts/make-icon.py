#!/usr/bin/env python3
"""Regenerate Pluto's app icon from the checked-in source.

Source of truth: crates/pluto-browser/assets/pluto-icon.jpg.b64
(Joel's 450x443 JPEG — blue Pluto, white heart — carried as base64
text because the snapshot push route cannot carry binary files).

Usage:
    python3 scripts/make-icon.py [--android <pluto-android-dir>]

Writes, next to the source:
    pluto-icon.png      512x512 PNG (padded square, corner-colour fill)
    pluto-icon.png.b64  base64 of that PNG (what install-pluto-icon.sh
                        decodes on machines without the PNG)

With --android, also writes launcher mipmaps into
<pluto-android-dir>/app/src/main/res/mipmap-{mdpi,hdpi,xhdpi,
xxhdpi,xxxhdpi}/ic_launcher{,_round}.png (48/72/96/144/192 px).

Needs Pillow (pip install pillow). Deterministic for a given Pillow
version: same source in, same PNG bytes out.
"""
import base64
import io
import os
import sys

try:
    from PIL import Image
except ImportError:
    sys.exit("make-icon: Pillow required (pip install pillow)")

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ASSETS = os.path.join(REPO, "crates", "pluto-browser", "assets")
SRC_B64 = os.path.join(ASSETS, "pluto-icon.jpg.b64")
PNG_OUT = os.path.join(ASSETS, "pluto-icon.png")
PNG_B64_OUT = os.path.join(ASSETS, "pluto-icon.png.b64")
ANDROID_DENSITIES = [("mdpi", 48), ("hdpi", 72), ("xhdpi", 96),
                     ("xxhdpi", 144), ("xxxhdpi", 192)]


def load_source() -> Image.Image:
    with open(SRC_B64, "rb") as f:
        raw = base64.b64decode(f.read())
    return Image.open(io.BytesIO(raw)).convert("RGB")


def square_icon(src: Image.Image, size: int) -> Image.Image:
    side = max(src.size)
    bg = src.getpixel((2, 2))  # dark rounded-square corner colour
    sq = Image.new("RGB", (side, side), bg)
    sq.paste(src, ((side - src.width) // 2, (side - src.height) // 2))
    return sq.resize((size, size), Image.LANCZOS)


def main() -> int:
    android_dir = None
    args = sys.argv[1:]
    if args[:1] == ["--android"] and len(args) == 2:
        android_dir = args[1]
    elif args:
        print(__doc__)
        return 2

    src = load_source()
    print(f"source: {src.width}x{src.height} JPEG from {SRC_B64}")

    icon = square_icon(src, 512)
    icon.save(PNG_OUT, optimize=True)
    with open(PNG_OUT, "rb") as f:
        png = f.read()
    with open(PNG_B64_OUT, "wb") as f:
        f.write(base64.encodebytes(png))
    print(f"wrote {PNG_OUT} (512x512, {len(png)} bytes)")
    print(f"wrote {PNG_B64_OUT}")

    if android_dir:
        res = os.path.join(android_dir, "app", "src", "main", "res")
        for name, size in ANDROID_DENSITIES:
            d = os.path.join(res, f"mipmap-{name}")
            os.makedirs(d, exist_ok=True)
            im = square_icon(src, size)
            for fn in ("ic_launcher.png", "ic_launcher_round.png"):
                im.save(os.path.join(d, fn), optimize=True)
            print(f"wrote {d}/ic_launcher{{,_round}}.png ({size}x{size})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
