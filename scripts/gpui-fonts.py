# /// script
# requires-python = ">=3.11"
# dependencies = ["fonttools==4.60.1", "brotli==1.1.0", "uharfbuzz==0.51.1"]
# ///
"""Builds the GPUI client's embedded fonts from the upstream TTFs behind Tauri's @fontsource files.

GPUI loads neither woff2 nor variable axes, so each face the type scale uses becomes a static TTF.
GPUI has no letter spacing, so tracked tokens get a face with the tracking baked into its advances.
Every face is shaped against Tauri's own woff2 and the build fails on any difference.
  uv run scripts/gpui-fonts.py [--check]
"""

import copy
import hashlib
import io
import json
import math
import sys
import urllib.request
from pathlib import Path

import uharfbuzz as hb
from fontTools import subset
from fontTools.pens.recordingPen import DecomposingRecordingPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "crates/hyprlayer-ui/assets/fonts"
CACHE = ROOT / "target/gpui-fonts"
FONTSOURCE = ROOT / "node_modules"

GF = "https://raw.githubusercontent.com/google/fonts"
# The google/fonts commits that added the versions @fontsource 5.3.0 serves.
SOURCES = {
    "inter": (f"{GF}/e1d6480102fed30739fead0faee463101f892c8f/ofl/inter", "Inter[opsz,wght].ttf",
              "Version 4.001;git-66647c0bb"),
    "jetbrains": (f"{GF}/2e05c1cf00a6e4f40a4b931600a90881c26e15cd/ofl/jetbrainsmono", "JetBrainsMono[wght].ttf",
                  "Version 2.211"),
    "serif": (f"{GF}/5e0122a40050ed2cc20e9d5c387d19dd13c6c69f/ofl/instrumentserif", "InstrumentSerif-Regular.ttf",
              "Version 1.000"),
    "serif-italic": (f"{GF}/5e0122a40050ed2cc20e9d5c387d19dd13c6c69f/ofl/instrumentserif", "InstrumentSerif-Italic.ttf",
                     "Version 1.000"),
    # The Settings font pickers' other families.
    "geist": (f"{GF}/87a44ad3d4535f7b3a5a715a08e8944f144afd06/ofl/geist", "Geist[wght].ttf", "Version 1.800"),
    "ibmplexsans": (f"{GF}/8409f033cd7dee08914990602f0df5f5e70e0c14/ofl/ibmplexsans", "IBMPlexSans[wdth,wght].ttf",
                    "Version 3.201"),
    "geistmono": (f"{GF}/9e25e2ba265e5298f70f6182dd4e8a3ebf1b9123/ofl/geistmono", "GeistMono[wght].ttf",
                  "Version 1.701"),
    "firacode": (f"{GF}/30485dad1f47216a16c95042e455d0a3105e031c/ofl/firacode", "FiraCode[wght].ttf", "Version 5.002"),
}
LICENSED = ("inter", "jetbrains", "serif", "geist", "ibmplexsans", "geistmono", "firacode")
SHA256 = {
    "Inter[opsz,wght].ttf": "29160a80ff49ddcab2c97711247e08b1fab27a484a329ce8b813d820dc559031",
    "JetBrainsMono[wght].ttf": "48715a42ec242c21e9f02692891e147d022299a52e48d5e413e1a942193ffeda",
    "InstrumentSerif-Regular.ttf": "498efd461f6ddfcb7a111bf9a565709d2085d48201d501ead960d93e84ffbb88",
    "InstrumentSerif-Italic.ttf": "08939b8bdf534afec24ae0ef5e03f948940cd9a8fe08e7fecbad040e62327385",
    "inter-OFL.txt": "5b9321a4298cfeb6b34354164a1c3afc3db114569984c502b9b35d988fd58c57",
    "jetbrains-OFL.txt": "b2fe5e8987594e9ffd1d2ca52a2f5d73eb8335243893c5d6254b5ad69269591d",
    "serif-OFL.txt": "129ed7618959716959f2941fdd5b49e0ad6e6c1d78726761786a00253d865521",
    "Geist[wght].ttf": "73894e0448cae90a92b6c2f8732b7bb9acb7b94c418bff559dad4a18e1de9659",
    "IBMPlexSans[wdth,wght].ttf": "3b031aa4216174205bd8471f88a49b91f093169e9e87bd5262242bc5967fe2e3",
    "GeistMono[wght].ttf": "d00e590b8eb3a59acc329b2d044fd143ae935090b7da33199ebee27cc7de8196",
    "FiraCode[wght].ttf": "9335b082b3c7850d98a64b584f3417f65355f3471278bb5eeb8c6c0e8657aeeb",
    "geist-OFL.txt": "1781d2806a07d91c4edf4740b88449fab7d0eadad53f7c351b94cd4d4eb8c00f",
    "ibmplexsans-OFL.txt": "7e6b2818edbd8f6a01ae80641cc8f16a51080d08fb4e532be3a0b6f74adb07da",
    "geistmono-OFL.txt": "1781d2806a07d91c4edf4740b88449fab7d0eadad53f7c351b94cd4d4eb8c00f",
    "firacode-OFL.txt": "926041dac670e6922505e35ac1661a4e8d20f1ffeabbbcb5edb5544370702369",
}

STYLE = {400: "Regular", 500: "Medium", 600: "SemiBold", 700: "Bold"}

# Tauri's main.tsx loads Inter's wght slice (opsz pinned at 14), JetBrains Mono 400/500/600 and
# Instrument Serif 400 regular and italic. Tracking is per mille of an em, from index.css.
# Inter and JetBrains Mono load no italic, so WebKit slants the upright: an italic face of a
# `-normal` stem is that upright, slanted the same (`slant`).
FACES = [
    # (source, family, weight, italic, tracking, fontsource woff2 stem, wght variation)
    *[("inter", "Hyprlayer Inter", w, False, 0, "@fontsource-variable/inter/files/inter-{s}-wght-normal", w)
      for w in (400, 500, 600, 700)],
    ("inter", "Hyprlayer Inter", 400, True, 0, "@fontsource-variable/inter/files/inter-{s}-wght-normal", 400),
    ("inter", "Hyprlayer Inter -20", 700, False, -20, "@fontsource-variable/inter/files/inter-{s}-wght-normal", 700),
    ("inter", "Hyprlayer Inter -10", 700, False, -10, "@fontsource-variable/inter/files/inter-{s}-wght-normal", 700),
    *[("jetbrains", "Hyprlayer JetBrains Mono", w, False, 0, f"@fontsource/jetbrains-mono/files/jetbrains-mono-{{s}}-{w}-normal", None)
      for w in (400, 500, 600)],
    ("jetbrains", "Hyprlayer JetBrains Mono", 400, True, 0, "@fontsource/jetbrains-mono/files/jetbrains-mono-{s}-400-normal", None),
    ("jetbrains", "Hyprlayer JetBrains Mono +70", 600, False, 70, "@fontsource/jetbrains-mono/files/jetbrains-mono-{s}-600-normal", None),
    ("jetbrains", "Hyprlayer JetBrains Mono +20", 600, False, 20, "@fontsource/jetbrains-mono/files/jetbrains-mono-{s}-600-normal", None),
    ("serif", "Hyprlayer Instrument Serif", 400, False, 0, "@fontsource/instrument-serif/files/instrument-serif-{s}-400-normal", None),
    ("serif-italic", "Hyprlayer Instrument Serif", 400, True, 0, "@fontsource/instrument-serif/files/instrument-serif-{s}-400-italic", None),
    ("serif", "Hyprlayer Instrument Serif -15", 400, False, -15, "@fontsource/instrument-serif/files/instrument-serif-{s}-400-normal", None),
    # The pickers' families take the same weights and tracked faces as Inter and JetBrains Mono.
    *[face
      for key, family, pkg in (("geist", "Hyprlayer Geist", "geist"), ("ibmplexsans", "Hyprlayer IBM Plex Sans", "ibm-plex-sans"))
      for face in (
          *[(key, family, w, False, 0, f"@fontsource-variable/{pkg}/files/{pkg}-{{s}}-wght-normal", w) for w in (400, 500, 600, 700)],
          (key, f"{family} -20", 700, False, -20, f"@fontsource-variable/{pkg}/files/{pkg}-{{s}}-wght-normal", 700),
          (key, f"{family} -10", 700, False, -10, f"@fontsource-variable/{pkg}/files/{pkg}-{{s}}-wght-normal", 700),
      )],
    *[face
      for key, family, pkg in (("geistmono", "Hyprlayer Geist Mono", "geist-mono"), ("firacode", "Hyprlayer Fira Code", "fira-code"))
      for face in (
          *[(key, family, w, False, 0, f"@fontsource-variable/{pkg}/files/{pkg}-{{s}}-wght-normal", w) for w in (400, 500, 600)],
          (key, f"{family} +70", 600, False, 70, f"@fontsource-variable/{pkg}/files/{pkg}-{{s}}-wght-normal", 600),
          (key, f"{family} +20", 600, False, 20, f"@fontsource-variable/{pkg}/files/{pkg}-{{s}}-wght-normal", 600),
      )],
]

# CSS turns optional ligatures off under non-zero letter-spacing.
TRACKED_OFF = {"liga", "clig", "dlig", "hlig"}

CORPUS = [
    "".join(chr(c) for c in range(0x20, 0x7F)),
    "".join(chr(c) for c in range(0xA0, 0x100)),
    "Good morning, Jon. Welcome to Hyprlayer -> 12:34 (A) [B] {C} ff fi fl ffi 0O 1Il |",
    "Ready for review · 3 agents · 1,024 tokens — “quoted” ‘text’ … 50% → done",
    "ĀāĂăĄąĆćČčĎďĐđĒēĘęĚěĞğĪīİıŁłŃńŇňŌōŐőŒœŘřŚśŠšŤťŪūŮůŰűŸŹźŻżŽž",
]
SUBSETS = ["latin", "latin-ext"]


def fetch(url: str, name: str, check: bool) -> bytes:
    path = CACHE / name
    if not path.exists():
        if check:
            sys.exit(f"missing {path}; run without --check first")
        CACHE.mkdir(parents=True, exist_ok=True)
        with urllib.request.urlopen(url) as r:
            path.write_bytes(r.read())
    data = path.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if SHA256[name] != digest:
        sys.exit(f"{name}: sha256 {digest} != pinned {SHA256[name]}")
    print(f"  {name} sha256 {digest}")
    return data


def layout_features(font: TTFont) -> set[str]:
    return {r.FeatureTag for t in ("GSUB", "GPOS") if t in font for r in font[t].table.FeatureList.FeatureRecord}


def tauri_features(stem: str) -> set[str]:
    return set().union(*(layout_features(TTFont(FONTSOURCE / f"{stem.format(s=s)}.woff2")) for s in SUBSETS))


def set_names(font: TTFont, family: str, weight: int, italic: bool, version: str) -> None:
    style = STYLE[weight]
    ribbi = ("Bold" if weight == 700 else "Regular")
    if italic:
        style = "Italic" if weight == 400 else f"{style} Italic"
        ribbi = "Italic" if ribbi == "Regular" else "Bold Italic"
    ps = family.replace(" ", "").replace("+", "P").replace("-", "M") + "-" + style.replace(" ", "")
    name = font["name"]
    copyright_, license_, license_url = (name.getDebugName(i) for i in (0, 13, 14))
    name.names = []
    for nid, value in {
        0: copyright_, 1: family, 2: ribbi, 3: f"{version};{ps}", 4: f"{family} {style}", 5: version, 6: ps,
        13: license_, 14: license_url, 16: family, 17: style,
    }.items():
        if value:
            name.setName(value, nid, 3, 1, 0x409)
            name.setName(value, nid, 1, 0, 0)
    os2 = font["OS/2"]
    os2.usWeightClass = weight
    os2.fsSelection &= ~0b1100001  # italic, bold, regular
    os2.fsSelection |= (1 if italic else 0) | (0b100000 if weight == 700 else 0) | (0b1000000 if ribbi == "Regular" else 0)
    font["head"].macStyle = (1 if weight == 700 else 0) | (2 if italic else 0)
    for t in ("STAT", "fvar"):
        if t in font:
            del font[t]


def build_face(src: bytes, wght, keep: set[str], tracking: int) -> TTFont:
    font = TTFont(io.BytesIO(src))
    if "fvar" in font:
        axes = font["fvar"].axes
        # fontsource's wght slices pin every other axis at its default (IBM Plex Sans' wdth at 100).
        coords = {"wght": wght, **({"opsz": 14} if any(a.axisTag == "opsz" for a in axes) else {}),
                  **{a.axisTag: a.defaultValue for a in axes if a.axisTag not in ("wght", "opsz")}}
        font = instancer.instantiateVariableFont(font, coords, static=True)
        # The instancer rounds some advances 1 unit off what a browser computes; take HarfBuzz's.
        hbf = hb.Font(hb.Face(src))
        hbf.set_variations(coords)
        hmtx = font["hmtx"].metrics
        for gid, g in enumerate(font.getGlyphOrder()):
            hmtx[g] = (hbf.get_glyph_h_advance(gid), hmtx[g][1])
    opts = subset.Options()
    opts.layout_features = sorted(keep - (TRACKED_OFF if tracking else set()))
    opts.name_IDs = ["*"]
    opts.name_languages = ["*"]
    opts.glyph_names = True
    opts.notdef_outline = True
    opts.legacy_kern = True
    s = subset.Subsetter(opts)
    s.populate(unicodes=font.getBestCmap().keys())
    s.subset(font)
    if tracking:
        delta = round(tracking * font["head"].unitsPerEm / 1000)
        hmtx = font["hmtx"].metrics
        for g, (adv, lsb) in hmtx.items():
            if adv > 0:
                # hmtx is unsigned; a hair space can't go below zero.
                hmtx[g] = (max(adv + delta, 0), lsb)
        font["hhea"].advanceWidthMax = max(a for a, _ in hmtx.values())
        font["OS/2"].recalcAvgCharWidth(font)
    return font


# WebKit's synthetic oblique (`SYNTHETIC_OBLIQUE_ANGLE`).
OBLIQUE_DEGREES = 14


def slant(font: TTFont) -> None:
    """Skews every outline as WebKit's synthetic oblique does; advances, and so shaping, stay."""
    glyf, hmtx = font["glyf"], font["hmtx"].metrics
    skew = math.tan(math.radians(OBLIQUE_DEGREES))
    glyphs, slanted = font.getGlyphSet(), {}
    for name in font.getGlyphOrder():
        glyph = glyf[name]
        if glyph.isComposite() and not any(hasattr(c, "transform") for c in glyph.components):
            # Its slanted parts land where the skew moves their offsets.
            glyph = copy.deepcopy(glyph)
            for c in glyph.components:
                c.x += round(skew * c.y)
            slanted[name] = glyph
            continue
        outline = DecomposingRecordingPen(glyphs)
        glyphs[name].draw(outline)
        pen = TTGlyphPen(None)
        outline.replay(TransformPen(pen, (1, 0, skew, 1, 0, 0)))
        slanted[name] = pen.glyph()
    for name, glyph in slanted.items():
        glyf[name] = glyph
        glyph.recalcBounds(glyf)
        hmtx[name] = (hmtx[name][0], getattr(glyph, "xMin", 0))
    font["post"].italicAngle = -float(OBLIQUE_DEGREES)
    font["hhea"].caretSlopeRise = font["head"].unitsPerEm
    font["hhea"].caretSlopeRun = round(font["head"].unitsPerEm * skew)


def shape(blob: bytes, text: str, wght, features: dict) -> tuple[list, int]:
    face = hb.Face(blob)
    font = hb.Font(face)
    if wght is not None:
        font.set_variations({"wght": wght})
    buf = hb.Buffer()
    buf.add_str(text)
    buf.guess_segment_properties()
    hb.shape(font, buf, features)
    return [(p.x_advance, p.x_offset, p.y_offset) for p in buf.glyph_positions], face.upem


def covered(woff: TTFont, text: str) -> str:
    cmap = woff.getBestCmap()
    return "".join(c for c in text if ord(c) in cmap)


def verify(face: TTFont, stem: str, wght, tracking: int) -> None:
    out = io.BytesIO()
    face.save(out)
    built = out.getvalue()
    off = {t: False for t in TRACKED_OFF} if tracking else {}
    for s in SUBSETS:
        path = FONTSOURCE / f"{stem.format(s=s)}.woff2"
        woff = TTFont(path)
        woff.flavor = None
        raw = io.BytesIO()
        woff.save(raw)
        for line in CORPUS:
            text = covered(woff, line)
            if not text:
                continue
            want, upem = shape(raw.getvalue(), text, wght, off)
            delta = round(tracking * upem / 1000)
            want = [(max(a + delta, 0) if a > 0 else a, x, y) for a, x, y in want]
            got, _ = shape(built, text, None, {})
            if got != want:
                diff = next(i for i, (g, w) in enumerate(zip(got, want)) if g != w) if len(got) == len(want) else "len"
                bad = [(text[i] if i < len(text) else i, g, w) for i, (g, w) in enumerate(zip(got, want)) if g != w]
                sys.exit(f"{path.name}: shaping differs at {diff}: {bad[:12]} ({len(bad)} glyphs)")


def glyph_box(font: TTFont, glyph: str) -> list[int]:
    g = font["glyf"][glyph]
    g.recalcBounds(font["glyf"])
    return [g.xMax - g.xMin, g.yMax - g.yMin]


def main() -> None:
    check = "--check" in sys.argv
    sources = {k: fetch(f"{base}/{file}", file, check) for k, (base, file, _) in SOURCES.items()}
    for key in LICENSED:
        base, _, _ = SOURCES[key]
        fetch(f"{base}/OFL.txt", f"{key}-OFL.txt", check)
    OUT.mkdir(parents=True, exist_ok=True)
    manifest = []
    for key, family, weight, italic, tracking, stem, wght in FACES:
        version = TTFont(io.BytesIO(sources[key]))["name"].getDebugName(5)
        if not version.startswith(SOURCES[key][2]):
            sys.exit(f"{key}: upstream version {version!r} is not {SOURCES[key][2]!r}")
        face = build_face(sources[key], weight, tauri_features(stem), tracking)
        if italic and stem.endswith("-normal"):
            slant(face)
        set_names(face, family, weight, italic, version)
        face.recalcTimestamp = False
        verify(face, stem, wght, tracking)
        file = face["name"].getDebugName(6) + ".ttf"
        out = io.BytesIO()
        face.save(out)
        data = out.getvalue()
        if check:
            if (OUT / file).read_bytes() != data:
                sys.exit(f"{file} is stale; rerun scripts/gpui-fonts.py")
        else:
            (OUT / file).write_bytes(data)
        upm = face["head"].unitsPerEm
        cmap = face.getBestCmap()
        manifest.append({
            "file": file, "family": family, "weight": weight, "italic": italic, "tracking": tracking,
            "upm": upm, "version": version,
            "advance": {c: face["hmtx"][cmap[ord(c)]][0] for c in "Hmo0"},
            # JetBrains Mono's weights share one advance; the outline tells them apart.
            "o_box": glyph_box(face, cmap[ord("o")]),
        })
        print(f"  {file}: {family} {weight}{' italic' if italic else ''} tracking {tracking} ok, {len(data)} bytes")
    text = json.dumps(manifest, indent=2) + "\n"
    if check:
        if (OUT / "manifest.json").read_text() != text:
            sys.exit("manifest.json is stale")
    else:
        (OUT / "manifest.json").write_text(text)
        for key in LICENSED:
            (OUT / f"OFL-{key}.txt").write_bytes((CACHE / f"{key}-OFL.txt").read_bytes())


main()
