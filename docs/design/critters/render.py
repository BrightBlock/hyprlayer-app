"""Draws the sci-fi critters the way the app should, to compare a build with. Needs Pillow.
Usage: render.py OUT.png [dark|light] [device pixels per robot], or render.py check"""
import colorsys
import json
import sys
from itertools import combinations
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

HERE = Path(__file__).parent
ASSETS = HERE.parents[2] / "crates" / "hyprlayer-ui" / "assets" / "critters"
DATA = json.loads((HERE / "critters.json").read_text())
SCALE = 8


def tint(hue, mode):
    h, s, v = colorsys.rgb_to_hsv(*(int(hue[i : i + 2], 16) / 255 for i in (1, 3, 5)))
    dark = mode == "dark"
    rgb = colorsys.hsv_to_rgb(h, min(1, s * (1.55 if dark else 1.45)), 1 if dark else v * 0.95)
    return tuple(round(c * 255) for c in rgb)


def lit(mode, name, colour):
    """Armour plus light: each channel is armour + light * colour."""
    armour = Image.open(ASSETS / mode / f"{name}.png").convert("RGBA")
    light = Image.open(ASSETS / mode / f"{name}.light.png").convert("L")
    channels = [ImageChops.add(a, light.point(lambda v, c=c: round(v * c / 255))) for a, c in zip(armour.split(), colour)]
    return Image.merge("RGBA", (*channels, armour.getchannel("A")))


def fit(image, size):
    """One area-averaging resize, with colour premultiplied so edges stay clean."""
    return image.convert("RGBa").resize((size, size), Image.LANCZOS).convert("RGBA")


def beam(robot, colour, size, tilt=0.0):
    box, spec = DATA["box_px"], DATA["beam"]
    x0, y0 = DATA["beam_from"][robot]
    length, layer = box - x0, Image.new("RGBA", (size * SCALE, size * SCALE))
    unit, bands = size * SCALE / box, len(spec["opacity"])
    for band, opacity in enumerate(spec["opacity"]):
        a, b = (length * n / bands for n in (band, band + 1))
        middle = lambda d: y0 + tilt * d / length
        half = lambda d: spec["half_height_at_eye"] + spec["half_height_grows"] * d
        points = [(a, middle(a) - half(a)), (b, middle(b) - half(b)), (b, middle(b) + half(b)), (a, middle(a) + half(a))]
        fill = (*colour, round(opacity * 255))
        ImageDraw.Draw(layer).polygon([((x0 + d) * unit, y * unit) for d, y in points], fill=fill)
    return fit(layer, size)


def robot(name, state, hue, mode, size, drop=0.0, tilt=0.0):
    """One robot in its square. drop: how far the hands still have to rise, in logical pixels."""
    colour = tint(hue, mode)
    out = Image.new("RGBA", (size, size))
    if state == "needs_you":
        hands = fit(lit(mode, f"{name}-hands", colour), size)
        out.alpha_composite(hands, (0, round(drop * size / DATA["box_px"])))
    out.alpha_composite(fit(lit(mode, f"{name}-{state}", colour), size))
    if state == "busy":
        out.alpha_composite(beam(name, colour, size, tilt))
    return out


def full(name, hue, mode, size):
    return fit(lit(mode, f"{name}-full", tint(hue, mode)), size)


def check():
    size = DATA["picture_px"]
    assert len(DATA["busy_tilt"]) == 45
    for mode in ("dark", "light"):
        names = [f"{r}-{s}" for r in DATA["robots"] for s in (*DATA["states"], "hands", "full")]
        assert {p.name for p in (ASSETS / mode).iterdir()} == {f"{n}{e}" for n in names for e in (".png", ".light.png")}
        for name in names:
            armour, light = (Image.open(ASSETS / mode / f"{name}{e}") for e in (".png", ".light.png"))
            want = DATA["full_px"]["picture"] if name.endswith("full") else size
            assert armour.size == light.size == (want, want) and (armour.mode, light.mode) == ("RGBA", "L"), name
            outside = ImageChops.multiply(light, armour.getchannel("A").point(lambda v: 255 * (v == 0)))
            assert outside.getbbox() is None, f"{mode} {name}: light outside the outline"
        for state in DATA["states"]:
            shape = lambda r: robot(r, state, "#808080", mode, 32).getchannel("A").point(lambda v: v > 127, "1")
            for a, b in combinations(DATA["robots"], 2):
                x, y = shape(a), shape(b)
                count = lambda image: sum(image.convert("L").histogram()[128:])
                shared = count(ImageChops.logical_and(x, y)) / count(ImageChops.logical_or(x, y))
                assert shared < 0.95, f"{mode} {state}: {a} and {b} share {shared:.0%} of their outline"
                print(f"{mode} {state}: {a} and {b} share {shared:.0%}")
    print("ok")


def main(out, mode="dark", size="64"):
    size = int(size)
    ground = (13, 15, 16, 255) if mode == "dark" else (255, 255, 255, 255)
    sheet = Image.new("RGBA", (16 * (size + 8), 8 * (size + 8)), ground)
    for row, hue in enumerate(DATA["volt"][mode]):
        for column, (state, name) in enumerate((s, r) for s in DATA["states"] for r in DATA["robots"]):
            sheet.alpha_composite(robot(name, state, hue, mode, size), (column * (size + 8) + 4, row * (size + 8) + 4))
    sheet.convert("RGB").save(out)


if __name__ == "__main__":
    check() if sys.argv[1:] == ["check"] else main(*sys.argv[1:])
