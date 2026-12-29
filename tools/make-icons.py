"""Rasterize the small chrome icon set (24px grid, 2px strokes) to 64px PNGs.

run: python tools/make-icons.py
outputs: assets/icons/*.png
"""

from __future__ import annotations

import math
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "assets" / "icons"
GRID = 24.0
SIZE = 64
SCALE = 288.0 / GRID  # supersampled canvas (288px); downsampled to 64px
WHITE = (255, 255, 255, 255)


def pt(x: float, y: float) -> tuple[float, float]:
    return (x * SCALE, y * SCALE)


def stroke(draw: ImageDraw.ImageDraw, points: list[tuple[float, float]], width: float = 2.0) -> None:
    pixels = [pt(x, y) for x, y in points]
    w = max(1, round(width * SCALE))
    draw.line(pixels, fill=WHITE, width=w, joint="curve")
    r = w / 2.0
    for x, y in pixels:
        draw.ellipse((x - r, y - r, x + r, y + r), fill=WHITE)


def arc(cx: float, cy: float, radius: float, start_deg: float, end_deg: float, steps: int = 96) -> list[tuple[float, float]]:
    out = []
    for i in range(steps + 1):
        a = math.radians(start_deg + (end_deg - start_deg) * i / steps)
        out.append((cx + radius * math.cos(a), cy + radius * math.sin(a)))
    return out


def cubic(p0: tuple[float, float], p1: tuple[float, float], p2: tuple[float, float], p3: tuple[float, float], steps: int = 32) -> list[tuple[float, float]]:
    out = []
    for i in range(steps + 1):
        t = i / steps
        mt = 1.0 - t
        x = mt**3 * p0[0] + 3 * mt**2 * t * p1[0] + 3 * mt * t**2 * p2[0] + t**3 * p3[0]
        y = mt**3 * p0[1] + 3 * mt**2 * t * p1[1] + 3 * mt * t**2 * p2[1] + t**3 * p3[1]
        out.append((x, y))
    return out


def canvas() -> tuple[Image.Image, ImageDraw.ImageDraw]:
    img = Image.new("RGBA", (int(GRID * SCALE), int(GRID * SCALE)), (0, 0, 0, 0))
    return img, ImageDraw.Draw(img)


def save(img: Image.Image, name: str) -> None:
    out = img.resize((SIZE, SIZE), Image.Resampling.LANCZOS)
    out.save(OUT / f"{name}.png")


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)

    img, d = canvas()
    stroke(d, [(15, 18), (9, 12), (15, 6)])
    save(img, "back")

    img, d = canvas()
    stroke(d, [(9, 18), (15, 12), (9, 6)])
    save(img, "forward")

    img, d = canvas()
    path = arc(12, 12, 9, 0, 270)
    path += cubic((12, 3), (14.52, 3), (16.93, 4), (18.74, 5.74))
    path.append((21, 8))
    stroke(d, path)
    stroke(d, [(21, 3), (21, 8), (16, 8)])
    save(img, "reload")

    img, d = canvas()
    r = 2.4 * SCALE
    x0, y0 = pt(6.5, 6.5)
    x1, y1 = pt(17.5, 17.5)
    d.rounded_rectangle((x0, y0, x1, y1), radius=r, fill=WHITE)
    save(img, "stop")

    img, d = canvas()
    ribbon = [(18, 21), (12, 17.4), (6, 21), (6, 5.6), (7.2, 4.5), (16.8, 4.5), (18, 5.6), (18, 21)]
    stroke(d, ribbon, 2.0)
    save(img, "bookmark")

    img, d = canvas()
    filled = [(17.2, 21.3), (12, 18.3), (6.8, 21.3), (6.8, 5.6), (7.9, 4.6), (16.1, 4.6), (17.2, 5.6)]
    d.polygon([pt(x, y) for x, y in filled], fill=WHITE)
    save(img, "bookmark_filled")

    img, d = canvas()
    stroke(d, [(4, 6), (20, 6)])
    stroke(d, [(4, 12), (20, 12)])
    stroke(d, [(4, 18), (20, 18)])
    save(img, "menu")

    img, d = canvas()
    stroke(d, [(6, 6), (18, 18)])
    stroke(d, [(18, 6), (6, 18)])
    save(img, "close")

    img, d = canvas()
    stroke(d, [(12, 5), (12, 19)])
    stroke(d, [(5, 12), (19, 12)])
    save(img, "plus")


if __name__ == "__main__":
    main()
