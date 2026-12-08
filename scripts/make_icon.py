"""Builds resources/app.ico from the source artwork in docs/.

The source PNG has no alpha channel: the rounded app tile sits on a black square. This
crops to the tile, makes everything outside its rounded outline transparent (anti-aliased
via a supersampled mask) and writes a multi-size .ico for the exe resource.

Usage:  python scripts/make_icon.py
Needs:  Pillow
"""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "docs" / "Dark SC split-pane file icon.png"
DST = ROOT / "resources" / "app.ico"

# Tile outline in source pixels (measured on the 1254x1254 artwork).
TILE = (79, 81, 1172, 1184)  # left, top, right, bottom (inclusive)
RADIUS = 245
SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
SS = 4  # mask supersampling factor


def main() -> None:
    src = Image.open(SRC).convert("RGB")
    l, t, r, b = TILE
    side = max(r - l, b - t) + 1
    cx, cy = (l + r) / 2, (t + b) / 2
    box = (round(cx - side / 2), round(cy - side / 2))
    crop = src.crop((box[0], box[1], box[0] + side, box[1] + side))

    big = Image.new("L", (side * SS, side * SS), 0)
    ImageDraw.Draw(big).rounded_rectangle(
        ((l - box[0]) * SS, (t - box[1]) * SS, (r - box[0] + 1) * SS - 1, (b - box[1] + 1) * SS - 1),
        radius=RADIUS * SS,
        fill=255,
    )
    mask = big.resize((side, side), Image.LANCZOS)

    tile = crop.convert("RGBA")
    tile.putalpha(mask)

    frames = [tile.resize((s, s), Image.LANCZOS) for s in SIZES]
    frames[-1].save(DST, format="ICO", sizes=[(s, s) for s in SIZES], append_images=frames[:-1])
    print(f"wrote {DST} ({', '.join(map(str, SIZES))})")


if __name__ == "__main__":
    main()
