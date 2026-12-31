"""Draws robots.json to a PNG, to check a build against. Needs Pillow. Usage: render.py OUT.png [dark|light] [set] [zoom]"""
import json
import sys
from pathlib import Path

from PIL import Image

DATA = json.loads((Path(__file__).parent / "robots.json").read_text())
MOODS = ("rest", "busy", "needs_you", "failed")


def rgb(text):
    return tuple(int(text[i : i + 2], 16) / 255 for i in (1, 3, 5))


def ink(recipe, hue, theme):
    """Returns (colour, opacity)."""
    if isinstance(recipe, str):
        fixed = {
            "hue": hue,
            "white": (1, 1, 1),
            "black": (0, 0, 0),
            "light": rgb(theme["surface" if theme["light"] else "ink"]),
        }
        if recipe in fixed:
            return fixed[recipe], 1
        if recipe in theme:
            return rgb(theme[recipe]), 1
        return ink(DATA["inks"][recipe], hue, theme)
    kind, *rest = recipe
    if kind == "theme":
        return ink(rest[0] if theme["light"] else rest[1], hue, theme)
    if kind == "alpha":
        return ink(rest[0], hue, theme)[0], rest[1]
    a, b = (ink(part, hue, theme)[0] for part in rest[:2])
    return tuple(x * (1 - rest[2]) + y * rest[2] for x, y in zip(a, b)), 1


def draw(image, left, top, robot, mood, hue, theme, tilt=0, lift=0):
    byte = lambda colour: tuple(int(c * 255 + 0.5) for c in colour)
    cells = robot["needs_you"].get(str(lift), robot["needs_you"]["0"]) if mood == "needs_you" else robot[mood]
    for y, row in enumerate(cells):
        for x, letter in enumerate(row):
            if letter != ".":
                image.putpixel((left + x, top + y), byte(ink(DATA["letters"][letter], hue, theme)[0]))
    for band, x, y, w, h in robot["beam"][str(tilt)] if mood == "busy" else []:
        colour, opacity = ink(f"beam{band}", hue, theme)
        box = (left + x, top + y, left + x + w, top + y + h)
        under = image.crop(box)
        image.paste(Image.blend(under, Image.new("RGB", under.size, byte(colour)), opacity), box)


def main(out, mode="dark", name="bust64", zoom="1"):
    theme, art = DATA["volt"][mode], DATA["sets"][name]
    cell = art["grid"] + 12
    image = Image.new("RGB", (16 * cell, 8 * cell), tuple(int(c * 255 + 0.5) for c in rgb(theme["panel"])))
    for row, hue in enumerate(theme["hues"]):
        for column, mood in enumerate(MOODS):
            for index, robot in enumerate(art["robots"].values()):
                draw(image, (column * 4 + index) * cell + 6, row * cell + 6, robot, mood, rgb(hue), theme)
    image.resize((image.width * int(zoom), image.height * int(zoom)), Image.NEAREST).save(out)


if __name__ == "__main__":
    main(*sys.argv[1:])
