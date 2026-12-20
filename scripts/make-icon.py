#!/usr/bin/env python3
"""Regenerate Pluto's app icon from the checked-in source.

Source of truth: crates/pluto-browser/assets/pluto-icon.png.b64
(Joel's approved 512x512 PNG — deep-blue Pluto, white heart, navy
rounded square; sha256 of the decoded PNG is
2e7559110ad617020faed84c32fe8888042bee5c15a8717e8849b0c3c99d76ab.
Carried as base64 text because the snapshot push route cannot carry
binary files. Supersedes the earlier 450x443 JPEG photo icon.)

Usage:
    python3 scripts/make-icon.py [--android <pluto-android-dir>]

Writes, next to the source:
    pluto-icon.png  the exact 512x512 PNG bytes (decoded, never
                    re-encoded, so the sha256 above is preserved;
                    this is also what install-pluto-icon.sh decodes
                    from the .b64 on machines without the PNG)

With --android, also writes launcher mipmaps into
<pluto-android-dir>/app/src/main/res/mipmap-{mdpi,hdpi,xhdpi,
xxhdpi,xxxhdpi}/ic_launcher{,_round}.png (48/72/96/144/192 px).

Needs Pillow (pip install pillow) only for the --android resizes;
the desktop PNG decode is stdlib-only.
"""
import base64
import hashlib
import io
import os
import sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ASSETS = os.path.join(REPO, "crates", "pluto-browser", "assets")
SRC_B64 = os.path.join(ASSETS, "pluto-icon.png.b64")
PNG_OUT = os.path.join(ASSETS, "pluto-icon.png")
EXPECTED_SHA256 = (
    "2e7559110ad617020faed84c32fe8888042bee5c15a8717e8849b0c3c99d76ab"
)
ANDROID_DENSITIES = [("mdpi", 48), ("hdpi", 72), ("xhdpi", 96),
                     ("xxhdpi", 144), ("xxxhdpi", 192)]


def load_source_png() -> bytes:
    with open(SRC_B64, "rb") as f:
        return base64.b64decode(f.read())


def main() -> int:
    android_dir = None
    args = sys.argv[1:]
    if args[:1] == ["--android"] and len(args) == 2:
        android_dir = args[1]
    elif args:
        print(__doc__)
        return 2

    png = load_source_png()
    digest = hashlib.sha256(png).hexdigest()
    print(f"source: {len(png)} bytes PNG from {SRC_B64}")
    print(f"sha256: {digest}")
    if digest != EXPECTED_SHA256:
        print("make-icon: WARNING source sha256 differs from Joel's "
              "approved icon (source replaced?)", file=sys.stderr)

    with open(PNG_OUT, "wb") as f:
        f.write(png)
    print(f"wrote {PNG_OUT} (512x512, exact source bytes)")

    if android_dir:
        try:
            from PIL import Image
        except ImportError:
            sys.exit("make-icon: Pillow required for --android "
                     "(pip install pillow)")
        src = Image.open(io.BytesIO(png)).convert("RGBA")
        res = os.path.join(android_dir, "app", "src", "main", "res")
        for name, size in ANDROID_DENSITIES:
            d = os.path.join(res, f"mipmap-{name}")
            os.makedirs(d, exist_ok=True)
            im = src.resize((size, size), Image.LANCZOS)
            for fn in ("ic_launcher.png", "ic_launcher_round.png"):
                im.save(os.path.join(d, fn), optimize=True)
            print(f"wrote {d}/ic_launcher{{,_round}}.png ({size}x{size})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
