#!/usr/bin/env python3
"""Draw the clock's two pixel fonts (web/fonts/clock-*.ttf).

    web/font.py AMIRI_BOLD_TTF VAZIRMATN_TTF OUT_DIR

Large: a pixel Thuluth on 40 pixels an em. Its digits, colon and lone meem are
written here, with a broad pen moved along strokes; its letters are Amiri Bold
(https://github.com/aliftype/amiri), narrowed and inked again. Small: Vazirmatn (https://github.com/rastikerdar/vazirmatn) on 21 pixels.
Both sources are under the SIL Open Font License 1.1, and so are the results.
Needs fontTools, NumPy, Pillow and SciPy.
"""
from multiprocessing import get_context
from pathlib import Path
import sys

from fontTools import subset
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
import numpy as np
from PIL import Image, ImageDraw
from scipy.ndimage import binary_dilation

UNIT = 32          # Font units a pixel.
FINE = 8           # Samples a pixel, each way.
LETTERS = [*range(0x20, 0x7F), *range(0xA0, 0x180), *range(0x60C, 0x660), *range(0x660, 0x66E), 0x670, 0x67E, 0x686, 0x6A9, 0x6AF, 0x6CC,
           0x2013, 0x2014, 0x2019, 0x2022, 0x2026, 0x2032, 0x2212]
FEATURES = ["isol", "init", "medi", "fina", "rlig", "liga", "ccmp", "locl", "kern", "mark", "mkmk"]

# ---- the pen: strokes in pixels from the baseline, x to the right, y up


def curve(points, steps=24):
    """A smooth line through `points` (Catmull-Rom)."""
    p = np.array([points[0], *points, points[-1]], float)
    t = np.linspace(0, 1, steps, endpoint=False)[:, None]
    runs = [0.5 * ((2 * b) + (c - a) * t + (2 * a - 5 * b + 4 * c - d) * t**2 + (3 * b - a - 3 * c + d) * t**3)
            for a, b, c, d in zip(p, p[1:], p[2:], p[3:])]
    return np.vstack([*runs, p[-1:]])


def write(strokes, size=64, below=16):
    """Fine samples of ink. A stroke: its points, the pen's width at its start and end, and the pen's angle."""
    ink = Image.new("1", (size * FINE, size * FINE))
    draw = ImageDraw.Draw(ink)
    for points, pen, angle in strokes:
        if not pen:
            draw.polygon([(x * FINE, (size - below - y) * FINE) for x, y in points], fill=1)
            continue
        first, last = pen
        line = curve(points) if len(points) > 2 else np.linspace(*np.array(points, float), 40)
        widths = np.linspace(first, last, len(line))
        along = np.array([np.cos(np.radians(angle)), np.sin(np.radians(angle))])
        across = np.array([-along[1], along[0]]) * 0.9
        corners = [np.array([at + s * along * w / 2 + side * across for s, side in ((-1, -1), (1, -1), (1, 1), (-1, 1))])
                   for at, w in zip(line, widths)]
        for one, two in zip(corners, corners[1:]):
            for shape in (one, two, *[np.array([one[k], one[(k + 1) % 4], two[(k + 1) % 4], two[k]]) for k in range(4)]):
                draw.polygon([(float(x) * FINE, float(size - below - y) * FINE) for x, y in shape], fill=1)
    return np.array(ink), below


def dot(x, y, size=4.6):
    """The diamond a broad pen leaves when it is pressed down: a stroke with corners in place of a pen."""
    return [([(x - size, y), (x, y + size), (x + size, y), (x, y - size)], None, 0)]


# Each with its width. The pen is held upright: strokes to the side are heavy, those down are thin.
UP = 90
SLOPE = 35  # For the Latin digits.
STEM = [(1.6, 21), (5.8, 15.4), (8.4, 9), (9.2, 3.4)]
DIGITS = {
    " ": (6, []),
    "٠": (9, dot(4.5, 7.5, 4.2)),
    "١": (9, [([(1.4, 26.6), (4.4, 20.6), (6.2, 11.6), (7, 3.4)], (8.4, 6), UP)]),
    "٢": (17, [([(1.4, 23.8), (6, 20.9), (10.4, 21.2), (15, 25.4)], (11, 8.6), UP), (STEM, (8, 6), UP)]),
    "٣": (22, [([(1.4, 23.8), (5.4, 20.9), (8.6, 21), (11.4, 23.6)], (11, 8), UP), ([(11.4, 21.6), (14.6, 20), (17, 21), (20.4, 25.4)], (8, 8.6), UP),
               (STEM, (8, 6), UP)]),
    "٤": (18, [([(12, 30.6), (7, 27), (2, 22.8)], (2.6, 4), UP), ([(2, 22.6), (7, 21.4), (12.6, 20.4)], (3.4, 4.4), UP),
               ([(12, 20.4), (7.6, 16.6), (4.2, 12.4)], (3, 5), UP), ([(3.8, 7.8), (9, 5.9), (15.6, 6.4)], (10.4, 9.6), UP)]),
    "٥": (17, [([(8.2, 27.2), (4, 22.6), (1.6, 15), (1.6, 10)], (3.6, 7), UP), ([(8.2, 27.2), (12.4, 23), (15, 15), (15, 10)], (4.6, 7), UP),
               ([(1.6, 9.2), (5, 6.6), (8.6, 5.8), (12, 6.8), (15, 9.4)], (8.4, 8.4), UP)]),
    "٦": (17, [([(1.4, 24.8), (6, 23.4), (11.4, 23.6)], (10.4, 9), UP), ([(11, 21), (11.4, 13), (12.8, 7.4), (15, 3.8)], (6, 7.4), UP)]),
    "٧": (19, [([(1.4, 24.6), (5, 19.4), (8.4, 10.6), (9.8, 3.6)], (11, 6), UP), ([(17, 24.8), (13.8, 19), (11.6, 11), (10.6, 6)], (10, 5), UP)]),
    "٨": (19, [([(9, 27.6), (7.4, 20), (4.8, 11.6), (1.4, 5.4)], (5, 9.6), UP), ([(9.4, 27), (11.4, 20), (14, 11.6), (17, 5.6)], (4, 10.4), UP)]),
    "٩": (16, [([(1.4, 21), (3, 25.4), (6.4, 28), (8.6, 25)], (5, 5), UP), ([(8.4, 26), (8.6, 21), (8.6, 16)], (6, 8), UP),
               ([(1.4, 16.2), (4.6, 15.2), (8.4, 15.4)], (9.6, 9), UP), ([(7.6, 14.6), (9.8, 10.4), (12, 6.8), (14.2, 4.4)], (8, 8), UP)]),
    ":": (8, [*dot(4, 4.8, 4.2), *dot(4, 19, 4.2)]),
    "م": (28, [([(25.8, 11.6), (26, 15.6), (23, 19.2), (19.2, 17.8), (17.2, 13.4)], (4, 3), UP),
               ([(25.6, 10.4), (20.4, 10), (14.4, 7), (8.6, 1.6), (2.2, -3)], (5, 9.8), UP), ([(1.4, -1), (1.4, 5), (4, 9.4)], (6, 1.6), UP)]),
    **{digit: (19, [([(x + 1, y) for x, y in points], pen, SLOPE) for points, pen in strokes]) for digit, strokes in {
        "0": [([(8.6, 24), (3.6, 19), (3.2, 8), (8.2, 3)], (6, 6)), ([(8.4, 24), (13.4, 19), (13.6, 8), (8.4, 3)], (6, 6))],
        "1": [([(3.4, 19.6), (6.6, 21.4), (9.6, 24.6)], (4, 5)), ([(9.2, 24), (9.2, 3)], (6.4, 6.4)), ([(4, 2.8), (14.2, 2.8)], (5, 5))],
        "2": [([(3.2, 18.6), (5, 23), (9.4, 24.2), (13, 20.4), (10.6, 13.4), (3.4, 4)], (5.6, 5)), ([(3.4, 3.4), (7.4, 3.6), (14, 2.8)], (6.4, 6.4))],
        "3": [([(3.2, 21.4), (7.8, 24.4), (12.6, 21), (10.8, 16.2), (7, 14.6)], (5.6, 5)), ([(7.6, 14.6), (13.4, 11.6), (12.6, 5), (7.8, 2.8), (3, 5)], (5.6, 6))],
        "4": [([(9.6, 24.4), (6.4, 16), (2.8, 9.6)], (5, 5)), ([(2.8, 8.6), (15, 8.6)], (5.6, 5.6)), ([(10.8, 16), (10.8, 2.6)], (6.4, 6.4))],
        "5": [([(4.6, 24), (4.2, 15.6)], (5, 5)), ([(4.8, 23.8), (13.6, 24)], (5.6, 5.6)), ([(4, 14.4), (9.4, 15.6), (13.4, 11), (11.4, 5), (7, 2.8), (3, 4.8)], (5.6, 6))],
        "6": [([(12.8, 23.4), (6.6, 20.4), (3.4, 12), (4.2, 5), (8.4, 2.8)], (5.6, 6)), ([(3.8, 12), (9, 14.8), (13.6, 10.6), (12.4, 5), (8.4, 2.8)], (5, 6))],
        "7": [([(2.8, 23.6), (8, 23), (13.8, 23.8)], (6.4, 6.4)), ([(13.4, 23), (9.4, 13.6), (6.6, 2.8)], (5, 6.4))],
        "8": [([(8.4, 24.4), (3.8, 20.4), (6.6, 15.2), (12.6, 11), (13, 5.4), (8.4, 2.8)], (5.6, 6)), ([(8.4, 24.4), (12.8, 20.4), (9.6, 14.6), (4, 9.6), (4, 4.8), (8.4, 2.8)], (5, 6))],
        "9": [([(13, 15.6), (8, 12.4), (3.6, 16.6), (4.6, 22), (8.6, 24.4)], (5, 6)), ([(8.6, 24.4), (13.2, 21.4), (13.4, 13.6), (10.6, 6), (4.6, 3)], (6, 5.6))],
    }.items()},
}

# ---- pixels to outlines


def to_pixels(fine, share=0.5):
    """Rows of fine samples, the first above, to whole pixels."""
    height, width = (n // FINE for n in fine.shape)
    return fine[: height * FINE, : width * FINE].reshape(height, FINE, width, FINE).mean(axis=(1, 3)) >= share


def outline(pixels, left, top):
    """A TrueType glyph of square pixels; `left` and `top` are where the first is, in pixels."""
    grid = np.pad(pixels, 1)
    ahead = {}
    for y, x in zip(*np.nonzero(grid)):
        # Around each pixel with the ink on the right; only the edges to paper.
        for free, start, end in ((not grid[y - 1, x], (x, y), (x + 1, y)), (not grid[y, x + 1], (x + 1, y), (x + 1, y + 1)),
                                 (not grid[y + 1, x], (x + 1, y + 1), (x, y + 1)), (not grid[y, x - 1], (x, y + 1), (x, y))):
            if free:
                ahead.setdefault(start, []).append(end)
    pen = TTGlyphPen(None)
    while ahead:
        start = at = next(iter(ahead))
        loop, before = [], None
        while True:
            ends = ahead[at]
            # Where two pixels touch at a corner only, turn right: they stay apart.
            if len(ends) > 1 and before:
                way = (at[0] - before[0], at[1] - before[1])
                ends.sort(key=lambda end: (end[0] - at[0], end[1] - at[1]) != (-way[1], way[0]))
            end = ends.pop(0)
            if not ends:
                del ahead[at]
            if len(loop) > 1 and (loop[-1][0] == end[0] == loop[-2][0] or loop[-1][1] == end[1] == loop[-2][1]):
                loop.pop()
            loop.append(end)
            before, at = at, end
            if at == start:
                break
        points = [((x - 1 + left) * UNIT, (top - (y - 1)) * UNIT) for x, y in loop]
        pen.moveTo(points[0])
        for point in points[1:]:
            pen.lineTo(point)
        pen.closePath()
    return pen.glyph()


def fine_glyph(font, glyphs, name, em, narrow):
    """Fine samples of an outline, and where they start: pixels left of the origin and above the baseline."""
    from fontTools.pens.recordingPen import DecomposingRecordingPen
    from fontTools.pens.transformPen import TransformPen
    record = DecomposingRecordingPen(glyphs)
    scale = em / font["head"].unitsPerEm * FINE
    across, up = 3 * em, 2 * em
    glyphs[name].draw(TransformPen(record, (scale * narrow, 0, 0, -scale, across * FINE // 3, up * FINE * 0.7)))
    loops, here = [], None
    for kind, points in record.value:
        if kind == "moveTo":
            loops.append([here := points[0]])
        elif kind == "lineTo":
            loops[-1].append(here := points[0])
        elif kind == "qCurveTo":
            *offs, last = points
            if last is None:
                last = ((offs[0][0] + offs[-1][0]) / 2, (offs[0][1] + offs[-1][1]) / 2)
                loops.append([here := last])
            for k, off in enumerate(offs):
                to = last if k == len(offs) - 1 else ((off[0] + offs[k + 1][0]) / 2, (off[1] + offs[k + 1][1]) / 2)
                for t in np.linspace(0, 1, 9)[1:]:
                    loops[-1].append(tuple((1 - t) ** 2 * a + 2 * t * (1 - t) * b + t * t * c for a, b, c in zip(here, off, to)))
                here = to
    wind = np.zeros((up * FINE, across * FINE), np.int16)
    for loop in loops:
        if len(loop) < 3:
            continue
        shape = Image.new("1", wind.shape[::-1])
        ImageDraw.Draw(shape).polygon(loop, fill=1)
        area = sum(a[0] * b[1] - b[0] * a[1] for a, b in zip(loop, loop[1:] + loop[:1]))
        wind += np.array(shape) * (1 if area > 0 else -1)
    return wind != 0, -(across // 3), round(up * 0.7)


def share(*what):
    global shared
    shared = (*what, what[0].getGlyphSet())


def inked(name):
    """A letter of the source on the grid: its pixels, where they start, and its width."""
    font, em, narrow, ink, glyphs = shared
    fine, left, top = fine_glyph(font, glyphs, name, em, narrow)
    # Inked again: the pen adds more to level strokes than to upright ones.
    if any(ink) and fine.any():
        fine = binary_dilation(fine, np.ones((round(ink[1] * FINE), round(ink[0] * FINE))))
    return to_pixels(fine), left, top, snap(font["hmtx"][name][0], narrow)


def snap(value, scale=1.0):
    return round(value * scale / UNIT) * UNIT


def move_anchors(table, narrow):
    """Positions of marks and kerning, narrowed and on the grid."""
    seen = set()

    def visit(thing):
        if id(thing) in seen or thing is None or isinstance(thing, (str, int, float)):
            return
        seen.add(id(thing))
        if isinstance(thing, (list, tuple)):
            for one in thing:
                visit(one)
        elif isinstance(thing, dict):
            visit(list(thing.values()))
        elif hasattr(thing, "__dict__"):
            for key, value in list(vars(thing).items()):
                if key in ("XCoordinate", "XAdvance", "XPlacement"):
                    setattr(thing, key, snap(value, narrow))
                elif key in ("YCoordinate", "YAdvance", "YPlacement"):
                    setattr(thing, key, snap(value))
                else:
                    visit(value)

    for lookup in table.LookupList.Lookup:
        for sub in lookup.SubTable:
            sub.ensureDecompiled(recurse=True) if hasattr(sub, "ensureDecompiled") else None
            visit(sub)


def build(source, out, *, name, em, narrow, ink, own, note, weight=None):
    font = TTFont(source)
    if weight:
        font = instantiateVariableFont(font, {"wght": weight})
    options = subset.Options(layout_features=FEATURES, hinting=False, notdef_outline=True, name_IDs=[], glyph_names=False)
    keep = subset.Subsetter(options)
    keep.populate(unicodes=LETTERS)
    keep.subset(font)
    from fontTools.ttLib.scaleUpem import scale_upem
    scale_upem(font, em * UNIT)
    codes = font.getBestCmap()
    order = font.getGlyphOrder()
    with get_context("fork").Pool(8, initializer=share, initargs=(font, em, narrow, ink)) as pool:
        drawn = dict(zip(order, pool.map(inked, order, chunksize=16)))
    for letter, (width, strokes) in own.items():
        fine, below = write(strokes)
        pixels = to_pixels(fine)
        drawn[codes[ord(letter)]] = (pixels, 0, pixels.shape[0] - below, width * UNIT)
    for glyph, (pixels, left, top, width) in drawn.items():
        shape = outline(pixels, left, top)
        font["glyf"][glyph] = shape
        shape.recalcBounds(font["glyf"])
        font["hmtx"][glyph] = (width, getattr(shape, "xMin", 0) if shape.numberOfContours else 0)
    if "GPOS" in font:
        move_anchors(font["GPOS"].table, narrow)
    for tag in ("DSIG", "STAT", "MVAR", "HVAR", "avar", "gasp", "meta"):
        if tag in font:
            del font[tag]
    names = font["name"]
    names.names = []
    for key, value in {0: note, 1: name, 2: "Regular", 3: f"1.0;{name}", 4: name, 5: "Version 1.0", 6: name.replace(" ", ""),
                       13: "This Font Software is licensed under the SIL Open Font License, Version 1.1.", 14: "https://openfontlicense.org"}.items():
        names.setName(value, key, 3, 1, 0x409)
    if font["cmap"]:
        font.save(out)
    return font


def main():
    if len(sys.argv) != 4:
        raise SystemExit(__doc__)
    amiri, vazirmatn, out = map(Path, sys.argv[1:])
    build(amiri, out / "clock-large.ttf", name="Earth Native Thuluth", em=40, narrow=0.72, ink=(0.35, 2.5), own=DIGITS,
          note="Digits: Copyright 2026 The Earth Native Authors. Letters: Copyright 2010-2022 The Amiri Project Authors (https://github.com/aliftype/amiri).")
    build(vazirmatn, out / "clock-small.ttf", name="Earth Native Naskh", em=20, narrow=0.88, ink=(0, 0), own={}, weight=700,
          note="Copyright 2015 The Vazirmatn Project Authors (https://github.com/rastikerdar/vazirmatn). Drawn on a pixel grid for Earth Native, 2026.")


if __name__ == "__main__":
    main()
