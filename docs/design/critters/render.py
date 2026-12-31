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


def add_light(image, light, colour):
    channels = [ImageChops.add(a, light.point(lambda v, c=c: round(v * c / 255))) for a, c in zip(image.split(), colour)]
    return Image.merge("RGBA", (*channels, image.getchannel("A")))


def lit(mode, name, colour):
    """Armour plus light: each channel is armour + light * colour."""
    armour = Image.open(ASSETS / mode / f"{name}.png").convert("RGBA")
    light = Image.open(ASSETS / mode / f"{name}.light.png").convert("L")
    return add_light(armour, light, colour)


def lit_rest(mode, name, body_colour, face_colour):
    """Resting armour plus split body light and face light."""
    armour = Image.open(ASSETS / mode / f"{name}-rest.png").convert("RGBA")
    body = Image.open(ASSETS / mode / f"{name}-rest.light.png").convert("L")
    face = Image.open(ASSETS / mode / f"{name}-face.light.png").convert("L")
    return add_light(add_light(armour, body, body_colour), face, face_colour)


def lit_busy(mode, name, colour, eyes="rest"):
    """Working armour plus static light and open/closed/glance eye light."""
    armour = Image.open(ASSETS / mode / f"{name}-busy.png").convert("RGBA")
    static = Image.open(ASSETS / mode / f"{name}-busy.light.png").convert("L")
    if eyes == "blink":
        eye_file = f"{name}-busy-closed.light.png"
    elif eyes == "glance" and name != "implementer":
        eye_file = f"{name}-busy-glance.light.png"
    else:
        eye_file = f"{name}-busy-eyes.light.png"
    eye = Image.open(ASSETS / mode / eye_file).convert("L")
    return add_light(add_light(armour, static, colour), eye, colour)


def fit(image, size):
    """One area-averaging resize, with colour premultiplied so edges stay clean."""
    return image.convert("RGBa").resize((size, size), Image.LANCZOS).convert("RGBA")


def beam(robot, colour, size, tilt=0.0, eyes="rest"):
    box, spec = DATA["box_px"], DATA["beam"]
    x0, y0 = DATA["beam_from"][robot]
    eye_spec = DATA["busy_eyes"]
    if eyes == "glance" and robot != "implementer":
        x0 += eye_spec["glance_beam_shift_px"]
    dim = eye_spec["blink_beam_dim"] if eyes == "blink" else 1.0
    length, layer = box - x0, Image.new("RGBA", (size * SCALE, size * SCALE))
    unit, bands = size * SCALE / box, len(spec["opacity"])
    for band, opacity in enumerate(spec["opacity"]):
        a, b = (length * n / bands for n in (band, band + 1))
        middle = lambda d: y0 + tilt * d / length
        half = lambda d: spec["half_height_at_eye"] + spec["half_height_grows"] * d
        points = [(a, middle(a) - half(a)), (b, middle(b) - half(b)), (b, middle(b) + half(b)), (a, middle(a) + half(a))]
        fill = (*colour, round(opacity * dim * 255))
        ImageDraw.Draw(layer).polygon([((x0 + d) * unit, y * unit) for d, y in points], fill=fill)
    return fit(layer, size)


def robot(name, state, hue, mode, size, tilt=0.0, alert=None, eyes="rest"):
    """One robot in its square."""
    colour = tint(hue, mode)
    out = Image.new("RGBA", (size, size))
    if state == "rest":
        out.alpha_composite(fit(lit_rest(mode, name, colour, colour), size))
    elif state == "needs_you":
        face_colour = tint(alert or DATA["alert_red"]["volt"][mode], mode)
        out.alpha_composite(fit(lit_rest(mode, name, colour, face_colour), size))
    elif state == "busy":
        out.alpha_composite(fit(lit_busy(mode, name, colour, eyes=eyes), size))
        out.alpha_composite(beam(name, colour, size, tilt, eyes=eyes))
    else:
        out.alpha_composite(fit(lit(mode, f"{name}-{state}", colour), size))
    return out


def full(name, hue, mode, size):
    return fit(lit(mode, f"{name}-full", tint(hue, mode)), size)


def check():
    size = DATA["picture_px"]
    assert len(DATA["busy_tilt"]) == 45
    assert "hands_drop" not in DATA
    for mode in ("dark", "light"):
        pairs = [f"{r}-{s}" for r in DATA["robots"] for s in ("rest", "busy", "failed", "full")]
        eye_masks = [f"{r}-face.light.png" for r in DATA["robots"]]
        for r in DATA["robots"]:
            eye_masks.extend([f"{r}-busy-eyes.light.png", f"{r}-busy-closed.light.png"])
            if r != "implementer":
                eye_masks.append(f"{r}-busy-glance.light.png")
        expected = {f"{n}{e}" for n in pairs for e in (".png", ".light.png")} | set(eye_masks)
        assert {p.name for p in (ASSETS / mode).iterdir()} == expected, mode
        for name in pairs:
            armour, light = (Image.open(ASSETS / mode / f"{name}{e}") for e in (".png", ".light.png"))
            want = DATA["full_px"]["picture"] if name.endswith("full") else size
            assert armour.size == light.size == (want, want) and (armour.mode, light.mode) == ("RGBA", "L"), name
            outside = ImageChops.multiply(light, armour.getchannel("A").point(lambda v: 255 * (v == 0)))
            assert outside.getbbox() is None, f"{mode} {name}: light outside the outline"
        for r in DATA["robots"]:
            armour = Image.open(ASSETS / mode / f"{r}-rest.png")
            body = Image.open(ASSETS / mode / f"{r}-rest.light.png")
            face = Image.open(ASSETS / mode / f"{r}-face.light.png")
            assert face.size == (size, size) and face.mode == "L", f"{mode} {r}-face.light.png"
            outside = ImageChops.multiply(face, armour.getchannel("A").point(lambda v: 255 * (v == 0)))
            assert outside.getbbox() is None, f"{mode} {r}-face: light outside the outline"
            assert ImageChops.multiply(body, face).getbbox() is None, f"{mode} {r}: body and face light overlap"
            b_armour = Image.open(ASSETS / mode / f"{r}-busy.png")
            b_static = Image.open(ASSETS / mode / f"{r}-busy.light.png")
            b_eyes = Image.open(ASSETS / mode / f"{r}-busy-eyes.light.png")
            assert ImageChops.multiply(b_static, b_eyes).getbbox() is None, f"{mode} {r}: busy static and eye light overlap"
            for suffix in ("eyes", "closed", *(() if r == "implementer" else ("glance",))):
                mask = Image.open(ASSETS / mode / f"{r}-busy-{suffix}.light.png")
                assert mask.size == (size, size) and mask.mode == "L", f"{mode} {r}-busy-{suffix}"
                out = ImageChops.multiply(mask, b_armour.getchannel("A").point(lambda v: 255 * (v == 0)))
                assert out.getbbox() is None, f"{mode} {r}-busy-{suffix}: light outside the outline"
        for state in DATA["states"]:
            hue = DATA["volt"][mode][0]
            rendered = {r: robot(r, state, hue, mode, 32) for r in DATA["robots"]}
            for a, b in combinations(DATA["robots"], 2):
                diff = ImageChops.difference(rendered[a], rendered[b]).convert("L")
                mean_diff = sum(v * c for v, c in enumerate(diff.histogram())) / (32 * 32)
                assert mean_diff > 1.5, f"{mode} {state}: {a} and {b} look too alike (mean diff {mean_diff:.2f})"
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
