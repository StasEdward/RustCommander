"""Builds resources/app.ico from the source artwork in docs/.

The source PNG already has a transparent background (a floppy disk on alpha 0). This
crops to the visible pixels (alpha bounding box), centres them on a square transparent
canvas, and writes a multi-size .ico for the exe resource.

Usage:  python scripts/make_icon.py
Needs:  Pillow
"""

from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "docs" / "Vintage floppy disk with handwritten RC.png"
DST = ROOT / "resources" / "app.ico"

SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
# Pixels with less alpha than this do not count as part of the artwork when cropping
# (drop shadows and stray antialiasing at the edge of the canvas).
ALPHA_CUTOFF = 8


def main() -> None:
    src = Image.open(SRC).convert("RGBA")
    alpha = src.getchannel("A").point(lambda a: 255 if a >= ALPHA_CUTOFF else 0)
    bbox = alpha.getbbox()
    if bbox is None:
        raise SystemExit(f"{SRC} is fully transparent")
    art = src.crop(bbox)
    side = max(art.size)
    square = Image.new("RGBA", (side, side), (0, 0, 0, 0))
    square.paste(art, ((side - art.width) // 2, (side - art.height) // 2))

    frames = [square.resize((s, s), Image.LANCZOS) for s in SIZES]
    frames[-1].save(DST, format="ICO", sizes=[(s, s) for s in SIZES], append_images=frames[:-1])
    print(f"wrote {DST} from {SRC.name}, crop {bbox} ({', '.join(map(str, SIZES))})")


if __name__ == "__main__":
    main()
