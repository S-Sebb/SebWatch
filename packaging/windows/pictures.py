#!/usr/bin/env python3
"""Generates the SebChat/Picnic artwork for SebWatch's Windows Inno Setup installer into OUT_DIR:

    python3 packaging/windows/pictures.py OUT_DIR

- sebwatch.ico: copied from art/sebwatch.ico.
- cloth.png: SebChat's checkered picnic cloth with pixel flowers, tiled behind every wizard page.
- welcome-{1,2}.png: cream notched pixel card on the left of the Welcome page (164x314 @ 1x, 2x).
- small-{1,2}.png: SebWatch rounded icon in the top-right header of subsequent pages (55x55 @ 1x, 2x).

Requires Pillow (`PIL`).
"""

import shutil
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

root = Path(__file__).resolve().parents[2]
out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)

shutil.copyfile(root / "art/sebwatch.ico", out / "sebwatch.ico")
icon = Image.open(root / "art/icons/hicolor/256x256/apps/sebwatch.png").convert("RGBA")

# SebChat/Picnic palette (crates/app/ui/theme.slint).
CREAM = "#FBE9D6"
CHECK = "#F8E2CC"
CARD = "#FFF7E8"
OUTLINE = "#5B331C"
INK = "#4A2F22"
MUTED = "#73533F"
LINE = "#ECD0AE"
PINK = "#FDE0E6"

JERSEY = str(root / "crates/app/fonts/Jersey10-Regular.ttf")
NUNITO = str(root / "crates/app/fonts/Nunito-Bold.ttf")

# SebChat's picnic cloth (crates/app/src/art.rs): 32 px checks, three four-petal flowers,
# 2 image pixels per cloth pixel, tiled across Inno Setup's background image.
tile = Image.new("RGB", (64, 64), CREAM)
d = ImageDraw.Draw(tile)
d.rectangle((0, 0, 31, 31), CHECK)
d.rectangle((32, 32, 63, 63), CHECK)
for x, y, petals, middle in (
    (10, 12, "#F4B6C2", "#F0B443"),
    (44, 50, "#C9B6EF", "#F0B443"),
    (50, 16, "#F4B6C2", "#FFFFFF"),
):
    for dx, dy in ((0, -1), (-1, 0), (1, 0), (0, 1)):
        d.point((x + dx, y + dy), petals)
    d.point((x, y), middle)
tile = tile.resize((128, 128), Image.NEAREST)
cloth = Image.new("RGB", (640, 512))
for y in range(0, cloth.height, tile.height):
    for x in range(0, cloth.width, tile.width):
        cloth.paste(tile, (x, y))
cloth.save(out / "cloth.png", optimize=True)


def pixel_frame(w: int, h: int, u: int) -> Image.Image:
    """SebChat's notched Card frame: brown outline, white highlight, sand lowlight, hard shadow."""
    img = Image.new("RGBA", (w, h))
    draw = ImageDraw.Draw(img)
    r, b = w - u, h - u
    shadow = (0x5B, 0x33, 0x1C, 0x30)
    draw.rectangle((r, 3 * u, r + u - 1, b + u - 1), shadow)
    draw.rectangle((3 * u, b, r - 1, b + u - 1), shadow)
    draw.rectangle((u, u, r - u - 1, b - u - 1), CARD)
    draw.rectangle((u, b - 2 * u, r - u - 1, b - u - 1), LINE)
    draw.rectangle((r - 2 * u, u, r - u - 1, b - u - 1), LINE)
    draw.rectangle((u, u, r - u - 1, 2 * u - 1), "#FFFFFF")
    draw.rectangle((u, u, 2 * u - 1, b - u - 1), "#FFFFFF")
    draw.rectangle((u, 0, r - u - 1, u - 1), OUTLINE)
    draw.rectangle((u, b - u, r - u - 1, b - 1), OUTLINE)
    draw.rectangle((0, u, u - 1, b - u - 1), OUTLINE)
    draw.rectangle((r - u, u, r - 1, b - u - 1), OUTLINE)
    return img


for s in (1, 2):
    w, h = 164 * s, 314 * s
    middle = (w - 6 * s) // 2
    card = Image.new("RGBA", (w, h))
    card.alpha_composite(pixel_frame(w - 8 * s, h - 16 * s, 2 * s), (4 * s, 8 * s))
    draw = ImageDraw.Draw(card)
    # Soft pink portrait backdrop behind the SebWatch icon.
    draw.rectangle((14 * s, 20 * s, w - 20 * s, 150 * s), PINK)
    badge = icon.resize((104 * s, 104 * s), Image.LANCZOS)
    card.alpha_composite(
        badge,
        (
            14 * s + ((w - 34 * s) - badge.width) // 2,
            20 * s + (130 * s - badge.height) // 2,
        ),
    )
    draw.text(
        (middle, 182 * s),
        "SebWatch",
        font=ImageFont.truetype(JERSEY, 32 * s),
        fill=INK,
        anchor="mm",
    )
    sub_font = ImageFont.truetype(NUNITO, 12 * s)
    for i, line in enumerate(("RAM · CPU · GPU", "Disk · Network")):
        draw.text(
            (middle, (220 + i * 22) * s),
            line,
            font=sub_font,
            fill=MUTED,
            anchor="mm",
        )
    card.save(out / f"welcome-{s}.png", optimize=True)

    small = Image.new("RGBA", (55 * s, 55 * s))
    mini = icon.resize((48 * s, 48 * s), Image.LANCZOS)
    small.alpha_composite(
        mini,
        ((small.width - mini.width) // 2, (small.height - mini.height) // 2),
    )
    small.save(out / f"small-{s}.png", optimize=True)
