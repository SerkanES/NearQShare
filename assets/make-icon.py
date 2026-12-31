"""Draws nearqshare.svg as the .ico, the .png and the raw pixels for the window. Needs Pillow."""
import math, pathlib
from PIL import Image, ImageDraw

HERE = pathlib.Path(__file__).parent
BLUE, WHITE, R = (0x2F, 0x68, 0xEE, 255), (255, 255, 255, 255), 10.86

def half(turn):
    """One arc with its arrow, in the symbol's 24 by 24 units. The other is the same turned around."""
    a, b = math.atan2(-1.08, 10.8), math.atan2(-2.52, -10.56)
    arc = [(12 + R * math.cos(a + (b - a) * i / 200), 12 + R * math.sin(a + (b - a) * i / 200)) for i in range(201)]
    lines = [arc + [(11.64, 9.48)], [(9.44, 7.28), (11.64, 9.48), (9.44, 11.68)]]
    return [[(24 - x, 24 - y) if turn else (x, y) for x, y in line] for line in lines]

def draw(size):
    # Tiny icons get a larger, bolder symbol to stay readable.
    part, width = (0.8, 2.7) if size <= 20 else (0.74, 2.45) if size <= 32 else (0.675, 2.2)
    big = size * max(8, 2048 // size)
    image = Image.new("RGBA", (big, big), (*BLUE[:3], 0))
    pen = ImageDraw.Draw(image)
    pen.rounded_rectangle((0, 0, big - 1, big - 1), big * 0.25, fill=BLUE)
    scale, edge, thick = big * part / 24, big * (1 - part) / 2, big * part / 24 * width
    for line in half(False) + half(True):
        points = [(edge + x * scale, edge + y * scale) for x, y in line]
        pen.line(points, fill=WHITE, width=round(thick), joint="curve")
        for x, y in points:
            pen.ellipse((x - thick / 2, y - thick / 2, x + thick / 2, y + thick / 2), fill=WHITE)
    return image.resize((size, size), Image.LANCZOS)

sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
images = [draw(size) for size in sizes]
images[-1].save(HERE / "nearqshare.png")
images[-1].save(HERE / "nearqshare.ico", sizes=[(size, size) for size in sizes], append_images=images[:-1])
(HERE / "icon-64.rgba").write_bytes(images[sizes.index(64)].tobytes())
