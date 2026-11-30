"""Draws the RustEdit icon: rustedit.ico (exe, Setup) and rustedit.png (window).

    uv run --with pillow python assets/make_icon.py

A dark tile with a blue italic "R" and a white "e" laid over its bowl, a thin
dark rim around the "e" keeping the two apart. A bold colour mark instead of a
white page, so it stands out among the many white icons on a taskbar. The
letters come from Noto Serif Display Bold Italic (assets/icon, SIL OFL 1.1).
"""

import io
import struct
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent
FONT = HERE / "icon" / "NotoSerifDisplay-BoldItalic.ttf"
SS = 4  # supersampling

TILE_TOP = (52, 52, 56)
TILE_BOTTOM = (16, 16, 18)
R_COLOR = (88, 166, 255)
E_COLOR = (255, 255, 255)


def draw(size: int) -> Image.Image:
    n = size * SS
    u = n / 64  # the design is laid out on a 64-unit grid
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))

    # Tile, with a vertical gradient.
    grad = Image.new("RGBA", (n, n))
    gd = ImageDraw.Draw(grad)
    for y in range(n):
        t = y / max(n - 1, 1)
        c = tuple(round(a + (b - a) * t) for a, b in zip(TILE_TOP, TILE_BOTTOM))
        gd.line([(0, y), (n, y)], fill=c + (255,))
    mask = Image.new("L", (n, n), 0)
    ImageDraw.Draw(mask).rounded_rectangle([1 * u, 1 * u, n - 1 * u, n - 1 * u], radius=13 * u, fill=255)
    img.paste(grad, (0, 0), mask)

    d = ImageDraw.Draw(img)
    r_font = ImageFont.truetype(str(FONT), int(n * 0.80))
    e_font = ImageFont.truetype(str(FONT), int(n * 0.62))

    rb = d.textbbox((0, 0), "R", font=r_font)
    rw, rh = rb[2] - rb[0], rb[3] - rb[1]
    rx = n * 0.12 - rb[0]
    ry = (n - rh) / 2 - rb[1] - n * 0.03
    # A slight stroke so the hairlines of the italic stay visible when small.
    r_stroke = int(n * 0.80 * 0.02)
    d.text((rx, ry), "R", font=r_font, fill=R_COLOR, stroke_width=r_stroke, stroke_fill=R_COLOR)

    eb = d.textbbox((0, 0), "e", font=e_font)
    ex = rx + rb[0] + rw * 0.52 - eb[0]
    ey = ry + rb[1] + rh * 0.32 - eb[1]
    gap = int(n * 0.015)
    if gap:
        d.text((ex, ey), "e", font=e_font, fill=E_COLOR, stroke_width=gap, stroke_fill=TILE_BOTTOM)
    d.text((ex, ey), "e", font=e_font, fill=E_COLOR)

    return img.resize((size, size), Image.LANCZOS)


def write_ico(path: Path, images: list[Image.Image]) -> None:
    """Every size as its own PNG entry, which Windows Vista and later read."""
    blobs = []
    for im in images:
        buf = io.BytesIO()
        im.save(buf, "PNG")
        blobs.append(buf.getvalue())
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""
    for im, blob in zip(images, blobs):
        w, h = im.size
        entries += struct.pack(
            "<BBBBHHII", w % 256, h % 256, 0, 0, 1, 32, len(blob), offset
        )
        offset += len(blob)
    path.write_bytes(header + entries + b"".join(blobs))


def main() -> None:
    sizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
    images = [draw(s) for s in sizes]
    write_ico(HERE / "rustedit.ico", images)
    draw(256).save(HERE / "rustedit.png")
    sheet = Image.new("RGBA", (sum(sizes) + 10 * len(sizes), 256), (240, 240, 240, 255))
    x = 0
    for im in images:
        sheet.paste(im, (x, 256 - im.size[1]), im)
        x += im.size[0] + 10
    sheet.save(HERE.parent / "target" / "icon-preview.png")


if __name__ == "__main__":
    main()
