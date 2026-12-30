#!/usr/bin/env python3
"""Draws packaging/windows/wizard.png, the picture on the installer's last page.

The two screens of Remu's icon on its blue, in the shape Inno Setup asks for
(164:314, at the size it uses on a 250% display). Needs Pillow; the result is
tracked, so nobody building Remu has to run this.
"""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
TARGET = ROOT / "packaging" / "windows" / "wizard.png"

WIDTH, HEIGHT = 534, 1022
# The app's own: `hero` and `hero_line` of the light theme in theme.rs.
BLUE, LINE, SOLID = "#1f66e5", "#a9c7ff", "#ffffff"
# Drawn larger and scaled down, which is what smooths the corners.
FINE = 4


def main() -> None:
    size = (WIDTH * FINE, HEIGHT * FINE)
    image = Image.new("RGB", size, BLUE)
    draw = ImageDraw.Draw(image)

    def screen(x: int, y: int, w: int, h: int, radius: int, **how) -> None:
        box = [v * FINE for v in (x, y, x + w, y + h)]
        draw.rounded_rectangle(box, radius * FINE, **how)

    screen(86, 354, 236, 172, 30, outline=LINE, width=20 * FINE)
    screen(192, 440, 256, 190, 26, fill=BLUE)
    screen(202, 450, 236, 172, 18, fill=SOLID)

    image = image.resize((WIDTH, HEIGHT), Image.LANCZOS)
    image.save(TARGET, optimize=True)
    print(f"wrote {TARGET} ({TARGET.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
