"""Draws the app icon: a sun over a horizon, which is also a padlock's shackle, around a small spark.

Usage: python tools/make_icon.py crates/app/assets/Soltex.ico [preview.png]
"""
import sys

from PIL import Image, ImageDraw

TILE, CORAL, CREAM, SPARK = (31, 31, 31, 255), (247, 111, 83, 255), (244, 238, 228, 255), (78, 201, 176, 255)
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
SCALE = 16


def draw(size: int) -> Image.Image:
    image = Image.new("RGBA", (size * SCALE, size * SCALE), (0, 0, 0, 0))
    pen = ImageDraw.Draw(image)

    def box(left, top, right, bottom):
        return [round(value * SCALE) for value in (left, top, right, bottom)]

    small = size <= 24
    pen.rounded_rectangle(box(0, 0, size, size), radius=round(size * 0.22 * SCALE), fill=TILE)
    # Whole pixels for the bar and the shackle keep small icons sharp.
    bar = max(2, round(size * 0.066))
    stroke = max(2, round(size * 0.088))
    top = round(size * (0.60 if small else 0.585))
    radius = size * (0.33 if small else 0.303)
    middle = size / 2
    center = top + bar / 2 - size * 0.075
    pen.arc(box(middle - radius, center - radius, middle + radius, center + radius), 180, 360, fill=CORAL, width=stroke * SCALE)
    foot = top + bar + size * 0.055
    for side in (-1, 1):
        x = middle + side * (radius - stroke / 2)
        pen.rounded_rectangle(box(x - stroke / 2, center - 0.5, x + stroke / 2, foot), radius=stroke * SCALE // 2, fill=CORAL)
        pen.rectangle(box(x - stroke / 2, center - 0.5, x + stroke / 2, top), fill=CORAL)
    inset = round(size * 0.12)
    pen.rounded_rectangle(box(inset, top, size - inset, top + bar), radius=bar * SCALE // 2, fill=CREAM)
    half = size * (0.085 if small else 0.062)
    y = center - (radius - stroke) * 0.36
    pen.polygon([(round(a * SCALE), round(b * SCALE)) for a, b in [(middle, y - half), (middle + half, y), (middle, y + half), (middle - half, y)]], fill=SPARK)
    return image.resize((size, size), Image.LANCZOS)


def main() -> None:
    frames = [draw(size) for size in SIZES]
    frames[-1].save(sys.argv[1], format="ICO", sizes=[(size, size) for size in SIZES], append_images=frames[:-1])
    if len(sys.argv) > 2:
        sheet = Image.new("RGBA", (1000, 560), (243, 243, 243, 255))
        ImageDraw.Draw(sheet).rectangle([0, 280, 1000, 560], fill=(24, 24, 24, 255))
        for row in (0, 280):
            x = 12
            for frame in frames:
                sheet.paste(frame, (x, row + 12), frame)
                x += frame.width + 16
            sheet.paste(frames[0].resize((128, 128), Image.NEAREST), (12, row + 130), frames[0].resize((128, 128), Image.NEAREST))
            sheet.paste(frames[3].resize((128, 128), Image.NEAREST), (152, row + 130), frames[3].resize((128, 128), Image.NEAREST))
        sheet.save(sys.argv[2])


main()
