#!/usr/bin/env python3
"""Makes every picture of the dtective logo from LOGO below: { { o } } with fan-out legs, drawn by dither density
alone. A brace, leg or pad is a band of high density; round it lies a halo whose density rises from the centre
outwards and fades with the distance from the nearest line. Only the orange dot in the middle is solid.

    python3 docs/media/logo.py

writes docs/media/logo-dark.png and logo-light.png (stills), logo-dark.gif and logo-light.gif (the README banner: the
halo alive in an endless loop, the dot turning into the parts a devicetree describes and back, the name and tagline
beside it), docs/media/social.png (GitHub's social preview), editors/vscode/icon.png, and
writes the logo in half blocks for terminals, the dot in brackets, into install.sh and install.ps1. Needs numpy, and
ffmpeg for the GIFs. The same LOGO always gives the same bytes.
"""
import re
import struct
import subprocess
import zlib
from pathlib import Path
from types import SimpleNamespace

import numpy as np

# The one place to change the logo: edit a value here and run the script again.
LOGO = dict(
    grid=256,           # pixels across; the grain of the dither
    fuzz=0.82,          # how dense the halo is (0 = none)
    reach=5.0,          # how far the halo spreads from a line, in drawing units (the square is 128)
    inward=(1.9, 2.8),  # the halo is empty inside the first radius and free from the second, in brace units
    weight=0.5,         # width of braces and legs
    legs=3,             # fan-out legs per side: 0, 2 or 3
    pad=12.0,           # size of the pads at the ends of the legs, in drawing units
    length=64.0,        # how far from the centre the pads sit, in drawing units
    dot=1.52,           # radius of the dot, in brace units
    method="bayer",     # dither: atkinson, blue or bayer
    seed=100,           # seed of the blue-noise mask and of the GIFs' grain
    density=(0.90, 0.98),  # band density of a line near the centre and at the outside
    edge=1.6,           # width of a band's soft edge, in grid pixels at 192
    shrink=0.72,        # the drawing fills this much of the square, leaving room for the halo
    # The GIFs: each pixel is drawn again now and then, lit with the density the still has there, so the
    # logo shimmers like film grain. The dot morphs through the shapes below in turn,
    # holding each, and one loop is one round of them.
    period=6.0,         # the larger, the slower the grain
    fps=20,
    shapes=("dot", "cpu", "memory", "sensor", "led", "clock", "regulator"),
    hold=0.85,          # seconds each shape stays
    morph=0.35,         # seconds from one shape to the next
    spark=0.92,         # density of the grain the shapes are drawn in
    # The text for terminals: half blocks, two square pixels a character, lines only.
    text_width=24,      # pixels (characters) across
    text_aspect=2.2,    # how much taller than wide a terminal cell is
    text_line=0.5,      # a pixel is line when a line passes this close to its centre, in text pixels
    help_width=20,      # the braces alone, zoomed in, at the foot of the explorer's ? help
    help_zoom=1.6,
    help_aspect=2.9,
    banner_letter=4,    # grid pixels a pixel of the name has in the README banner, beside the moving logo
    tagline="browse and debug devicetrees",   # under the name in the banner, centred on it
    tagline_letter=1,   # grid pixels a pixel of the tagline has
    tagline_dim=0.5,    # the tagline's colour, from the background (0) to the ink (1)
)
# The settings page (local/logo/proc/logo.html) also chose a forming animation that nothing here makes yet:
# take "b" (signal), speed 3, lag -0.25, stretch 1.15, scatter 0, reverse 0; and for its "swarm" motion
# amount 0 (no pull between neighbours, which this grain is) and wave 6.
UNIT, EXTENT = 5.4, 40.5       # one brace unit, and the braces' extent from the centre, in drawing units
ORANGE = (0xF4, 0x84, 0x14)
THEMES = {"dark": ((0x1A, 0x1B, 0x26), (0xFF, 0xFF, 0xFF)), "light": ((0xFF, 0xFF, 0xFF), (0x1A, 0x1B, 0x26))}
ROOT = Path(__file__).resolve().parents[2]


# ---------------------------------------------------------------- the drawing, in drawing units (centre 64, 64)

def polylines(legs, weight, length):
    """[(points, width)]: the four braces, then the legs from the braces out to the pads."""
    out = []
    for x, y, end, chamfer in ((6.5, 7.5, 2.0, 2.5), (3.5, 4.5, 1.0, 1.5)):       # outer pair, inner pair
        pts = [(end, -y), (x - chamfer, -y), (x, -(y - chamfer)), (x, -1), (x + 1, 0), (x, 1),
               (x, y - chamfer), (x - chamfer, y), (end, y)]
        out += [([(64 + side * px * UNIT, 64 + py * UNIT) for px, py in pts], 2.5 * weight) for side in (-1, 1)]
    point, mid_x, mid_y = 7.5 * UNIT, 5.25 * UNIT, 6.25 * UNIT        # a brace's middle point; the middle of a chamfer
    for sx in (-1, 1) if legs else ():
        if legs == 3:
            out.append(([(64 + sx * point, 64), (64 + sx * (length - 3), 64)], 2 * weight))
        for sy in (-1, 1):
            out.append(([(64 + sx * mid_x, 64 + sy * mid_y), (64 + sx * (mid_x + 43 - mid_y), 64 + sy * 43),
                         (64 + sx * (length - 3), 64 + sy * 43)], 2 * weight))
    return out


def pads(legs, length):
    """Centres of the pads."""
    rows = {0: (), 2: (-43, 43), 3: (-43, 0, 43)}[legs]
    return [(64 + sx * length, 64 + y) for sx in (-1, 1) for y in rows]


def to_polyline(x, y, pts, width):
    """Distance from each pixel to the edge of a stroked polyline (negative inside). Square ends, round corners."""
    best = np.full(x.shape, np.inf)
    for (x0, y0), (x1, y1) in zip(pts, pts[1:]):                # each segment is a rectangle
        dx, dy = x1 - x0, y1 - y0
        length = np.hypot(dx, dy)
        along = ((x - x0) * dx + (y - y0) * dy) / length
        across = ((x - x0) * dy - (y - y0) * dx) / length
        a, b = np.abs(along - length / 2) - length / 2, np.abs(across) - width / 2
        best = np.minimum(best, np.hypot(np.maximum(a, 0), np.maximum(b, 0)) + np.minimum(np.maximum(a, b), 0))
    for cx, cy in pts[1:-1]:                                    # and each corner a disc, to close the joint
        best = np.minimum(best, np.hypot(x - cx, y - cy) - width / 2)
    return best


def to_square(x, y, cx, cy, size):
    dx, dy = np.abs(x - cx) - size / 2, np.abs(y - cy) - size / 2
    return np.hypot(np.maximum(dx, 0), np.maximum(dy, 0)) + np.minimum(np.maximum(dx, dy), 0)


# ---------------------------------------------------------------- the shapes the dot morphs into
# Signed distances in drawing units (negative inside) from the centre (u, v), y down. A morph blends two of them.

def box(u, v, hw, hh, r=0.0):
    dx, dy = np.abs(u) - hw + r, np.abs(v) - hh + r
    return np.hypot(np.maximum(dx, 0), np.maximum(dy, 0)) + np.minimum(np.maximum(dx, dy), 0) - r


def stick(u, v, a, b, width):
    """A line from a to b with round ends."""
    (ax, ay), (bx, by) = a, b
    t = np.clip(((u - ax) * (bx - ax) + (v - ay) * (by - ay)) / ((bx - ax) ** 2 + (by - ay) ** 2), 0, 1)
    return np.hypot(u - ax - t * (bx - ax), v - ay - t * (by - ay)) - width / 2


def polygon(u, v, pts):
    d = np.full(u.shape, np.inf)
    inside = np.zeros(u.shape, bool)
    for (ax, ay), (bx, by) in zip(pts, pts[1:] + pts[:1]):
        d = np.minimum(d, stick(u, v, (ax, ay), (bx, by), 0))
        inside ^= ((ay > v) != (by > v)) & (u < ax + (v - ay) * (bx - ax) / (by - ay + 1e-12))
    return np.where(inside, -d, d)


def shape(name, u, v):
    if name == "dot":
        return np.hypot(u, v) - LOGO["dot"] * UNIT
    if name == "cpu":                                           # a package with a die and three pins a side
        body = np.maximum(box(u, v, 6, 6, 1), -np.maximum(box(u, v, 3.8, 3.8), -box(u, v, 2.2, 2.2)))
        pins = np.minimum.reduce([box(a - s, b, 0.8, 9.6) for s in (-3.6, 0, 3.6) for a, b in ((u, v), (v, u))])
        return np.minimum(body, pins)
    if name == "memory":                                        # a module: three chips on a board, teeth below
        board = np.maximum(box(u, v + 1.5, 9.5, 4.5, 0.6),
                           -np.minimum.reduce([box(u - x, v + 1.5, 1.8, 2.2) for x in (-5.5, 0, 5.5)]))
        teeth = np.minimum.reduce([box(u - x, v - 4.5, 0.6, 2) for x in np.arange(-8.1, 8.2, 2.7) if abs(x - 2.7) > 1])
        return np.minimum(board, teeth)
    if name == "sensor":                                        # a thermometer with its scale
        glass = np.minimum(np.hypot(u + 1.5, v - 5.5) - 3.8, stick(u + 1.5, v, (0, 5.5), (0, -8), 4.4))
        tube = np.maximum(glass, -stick(u + 1.5, v, (0, 1.5), (0, -8), 1.6))
        return np.minimum.reduce([tube] + [box(u - 3.8, v - y, 1.1, 0.6) for y in (-6, -3, 0)])
    if name == "led":                                           # a dome on a rim, two legs
        dome = np.minimum(np.hypot(u, v + 3.5) - 4.6, box(u, v - 0.5, 4.6, 4))
        return np.minimum.reduce([dome, box(u, v - 4.8, 6, 1), box(u + 2.2, v - 7.6, 0.7, 2.4),
                                  box(u - 2.2, v - 6.6, 0.7, 1.4)])
    if name == "clock":                                         # a face with two hands
        face = np.abs(np.hypot(u, v) - 8.2) - 0.8
        return np.minimum.reduce([face, stick(u, v, (0, 0), (0, -5.2), 1.6), stick(u, v, (0, 0), (3.8, 0), 1.6)])
    if name == "regulator":                                     # a bolt
        return polygon(u, v, [(2.5, -9.5), (-6, 1.5), (-0.5, 1.5), (-2.5, 9.5), (6, -1.5), (0.5, -1.5)])
    raise ValueError(name)


def morphs(p, count):
    """The middle of each frame of one loop: each shape held, then blended into the next. The shape is grain,
    each pixel lit or not and drawn again now and then as the lines' halo is, so it sparkles and keeps its edges."""
    n = p.grid
    k = n / 128 * p.shrink
    u = (np.mgrid[0:n, 0:n][::-1] + 0.5 - n / 2) / k
    fields = [shape(name, u[0], u[1]) for name in p.shapes]
    step = p.hold + p.morph
    rng = np.random.default_rng(p.seed + 202)
    drawn = rng.random((count, n, n)) < 1 - np.exp(-15 / (p.period * p.fps))
    last = np.maximum.accumulate(np.where(drawn, np.arange(count)[:, None, None], -1))
    last = np.maximum(np.where(last < 0, last[-1], last), 0)
    held = np.take_along_axis(rng.random((count, n, n)), last, axis=0)
    out = []
    for f in range(count):
        at = f / p.fps
        i, into = int(at // step) % len(fields), at % step - p.hold
        t = np.clip(into / p.morph, 0, 1)
        t = t * t * (3 - 2 * t)
        d = (1 - t) * fields[i] + t * fields[(i + 1) % len(fields)]
        out.append((d <= 0) & (held[f] < p.spark))
    return out


# ---------------------------------------------------------------- dither

BAYER = np.array([[0, 32, 8, 40, 2, 34, 10, 42], [48, 16, 56, 24, 50, 18, 58, 26], [12, 44, 4, 36, 14, 46, 6, 38],
                  [60, 28, 52, 20, 62, 30, 54, 22], [3, 35, 11, 43, 1, 33, 9, 41], [51, 19, 59, 27, 49, 17, 57, 25],
                  [15, 47, 7, 39, 13, 45, 5, 37], [63, 31, 55, 23, 61, 29, 53, 21]])


def blue_noise(seed, n=64):
    """A blue-noise threshold mask (values 0..1) by void-and-cluster: each next point goes into the emptiest place."""
    rng = np.random.default_rng(seed)
    yy, xx = np.mgrid[0:n, 0:n]
    kernel = np.exp(-(np.minimum(xx, n - xx) ** 2 + np.minimum(yy, n - yy) ** 2) / (2 * 1.5 ** 2))

    def bump(p):
        return np.roll(np.roll(kernel, p // n, axis=0), p % n, axis=1)

    def tightest(on, energy):
        return int(np.argmax(np.where(on.reshape(n, n), energy, -np.inf)))

    def emptiest(on, energy):
        return int(np.argmin(np.where(on.reshape(n, n), np.inf, energy)))

    on, energy = np.zeros(n * n, bool), np.zeros((n, n))
    for p in rng.choice(n * n, n * n // 10, replace=False):
        on[p] = True
        energy += bump(p)
    while True:                                                 # spread the first points out evenly
        p = tightest(on, energy)
        on[p] = False
        energy -= bump(p)
        q = emptiest(on, energy)
        on[q] = True
        energy += bump(q)
        if p == q:
            break
    rank = np.zeros(n * n)
    first, first_energy, count = on.copy(), energy.copy(), int(on.sum())
    for r in range(count - 1, -1, -1):                          # rank the first points, tightest first
        p = tightest(on, energy)
        on[p] = False
        energy -= bump(p)
        rank[p] = r
    on, energy = first, first_energy
    for r in range(count, n * n):                               # then fill the emptiest place, again and again
        p = emptiest(on, energy)
        on[p] = True
        energy += bump(p)
        rank[p] = r
    return (rank.reshape(n, n) + 0.5) / (n * n)


def threshold(q, method, seed):
    h, w = q.shape
    if method == "bayer":
        yy, xx = np.mgrid[0:h, 0:w]
        return q > (BAYER[yy % 8, xx % 8] + 0.5) / 64
    if method == "blue":
        return q > np.tile(blue_noise(seed), (h // 64 + 1, w // 64 + 1))[:h, :w]
    q = q.copy()                                                # Atkinson: pass on six eighths of each error
    on = np.zeros((h, w), bool)
    for y in range(h):
        for x in range(w):
            v = q[y, x]
            on[y, x] = v > 0.5
            err = (v - (1.0 if on[y, x] else 0.0)) / 8
            if err:
                for dx, dy in ((1, 0), (2, 0), (-1, 1), (0, 1), (1, 1), (0, 2)):
                    if 0 <= x + dx < w and y + dy < h:
                        q[y + dy, x + dx] += err
    return on


def dither(tone, method, seed):
    """Density (0..1) of a square to on/off pixels. The top-left quarter is computed and mirrored into the other
    three, so the result is symmetric."""
    h = tone.shape[0] // 2
    on = threshold(tone[:h, :h], method, seed)
    top = np.hstack([on, on[:, ::-1]])
    return np.vstack([top, top[::-1]])


# ---------------------------------------------------------------- the logo

def logo(**changes):
    """The mark: .on for the lines and halo, .dot for the dot, and the fields behind them (.tone the density,
    .line the mask of braces, legs and pads, .to_line the distance to the nearest line in grid pixels)."""
    p = SimpleNamespace(**{**LOGO, **changes})
    n = p.grid
    k = n / 128 * p.shrink                                      # grid pixels per drawing unit
    yy, xx = np.mgrid[0:n, 0:n]
    x = (xx + 0.5 - n / 2) / k + 64                             # pixel centres in drawing units
    y = (yy + 0.5 - n / 2) / k + 64
    edge = np.full(x.shape, np.inf)
    for pts, width in polylines(p.legs, p.weight, p.length):
        edge = np.minimum(edge, to_polyline(x, y, pts, width))
    for cx, cy in pads(p.legs, p.length):
        edge = np.minimum(edge, to_square(x, y, cx, cy, p.pad))
    line = edge <= 0
    to_line = np.where(line, 0.0, edge * k + 0.5)               # counted from the last line pixel
    radius = np.hypot(x - 64, y - 64) * k
    start, full = 1.9 * UNIT * k, 1.15 * EXTENT * k
    ramp = np.clip((radius - start) / (full - start), 0, 1)     # the gradient from the dot outwards
    band = (p.density[0] + (p.density[1] - p.density[0]) * ramp) * np.clip(1 - to_line / (p.edge * n / 192), 0, 1)
    fade = np.clip(1 - to_line / (p.reach * k), 0, 1) ** 1.5
    clear = np.clip((radius - p.inward[0] * UNIT * k) / ((p.inward[1] - p.inward[0]) * UNIT * k), 0, 1)
    halo = fade * p.fuzz * (0.22 + 0.40 * ramp) * clear
    tone = 1 - (1 - band) * (1 - halo)
    dot = radius < p.dot * UNIT * k
    return SimpleNamespace(on=dither(tone, p.method, p.seed) & ~dot, dot=dot, tone=tone, line=line,
                           to_line=to_line, p=p)


# ---------------------------------------------------------------- the alive loop

def alive(mark):
    """The frames of one loop: lines, pads, their soft edge and the halo round them all in grain. Each frame draws
    some pixels again; a pixel keeps its value until its next draw, round the loop, so the step from the
    last frame to the first is like any other."""
    p, n = mark.p, mark.p.grid
    count = round(len(p.shapes) * (p.hold + p.morph) * p.fps)
    fixed = mark.line | (mark.to_line <= p.edge * n / 192 + 0.5)   # lines, pads and their soft edge
    # Aim the halo at the density the still really shows (Atkinson prints lighter than it is asked to), so the
    # logo does not brighten or dim as it starts to move. Lines keep the density they are asked for.
    halo = ~fixed & ~mark.dot
    asked = np.clip(mark.tone, 0, 1)
    bins = np.minimum((asked[halo] * 40).astype(int), 39)
    shown = np.bincount(bins, weights=mark.on[halo], minlength=40) / np.maximum(np.bincount(bins, minlength=40), 1)
    tone = np.where(fixed, asked, np.interp(asked, (np.arange(40) + 0.5) / 40, np.maximum.accumulate(shown)))
    rng = np.random.default_rng(p.seed + 101)
    # The page drew 0.25 of the pixels at random 60 / period times a second, so this share at each frame.
    drawn = rng.random((count, n, n)) < 1 - np.exp(-15 / (p.period * p.fps))
    lit = rng.random((count, n, n)) < tone
    last = np.maximum.accumulate(np.where(drawn, np.arange(count)[:, None, None], -1))
    last = np.where(last < 0, last[-1], last)                   # before the first draw: the loop's last draw
    grain = np.where(last < 0, mark.on, np.take_along_axis(lit, np.maximum(last, 0), axis=0))
    return list(np.where(~mark.dot & (tone > 0.002), grain, mark.on))


# ---------------------------------------------------------------- files

def picture(on, dot, theme, scale, clear=False, dim=None):
    """An RGB image with hard pixels, scale screen pixels per grid pixel; RGBA with a see-through background when
    clear. Pixels in dim take the tagline's colour."""
    background, ink = THEMES[theme]
    rgb = np.empty(on.shape + (4 if clear else 3,), np.uint8)
    rgb[:] = background + ((0,) if clear else ())
    rgb[on] = ink + ((255,) if clear else ())
    if dim is not None:
        grey = tuple(round(b + LOGO["tagline_dim"] * (i - b)) for b, i in zip(background, ink))
        rgb[dim] = grey + ((255,) if clear else ())
    rgb[dot] = ORANGE + ((255,) if clear else ())
    return rgb.repeat(scale, axis=0).repeat(scale, axis=1)


def save_png(path, rgb):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    h, w, channels = rgb.shape
    rows = b"".join(b"\x00" + rgb[y].tobytes() for y in range(h))
    kind = 6 if channels == 4 else 2                            # RGBA or RGB
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, kind, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))


def save_gif(path, frames, dots, dim, theme, scale, fps):
    h, w = frames[0].shape
    # The background is see-through, so the README shows the page's own colour behind the logo.
    palette = ("split[a][b];[a]palettegen=max_colors=8:reserve_transparent=1[p];"
               "[b][p]paletteuse=dither=none:alpha_threshold=128")
    data = b"".join(picture(on & ~dot, dot, theme, scale, clear=True, dim=dim).tobytes()
                    for on, dot in zip(frames, dots))
    subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba",
                    "-s", f"{w * scale}x{h * scale}", "-r", str(fps), "-i", "-", "-vf", palette, "-loop", "0",
                    str(path)], input=data, check=True)


def text(p, width=None, shrink=0.94, aspect=None, **changes):
    """The logo as half blocks for terminals, lines only: the drawing is sampled straight at text_width pixels
    across and as many rows as keep the pixels square in a text_aspect cell. The dot's characters are in brackets."""
    w = width or p.text_width
    fine = 8 * w
    mark = logo(grid=fine, shrink=shrink, **changes)
    rows = int(round(w * 2 / (aspect or p.text_aspect)))
    centre = lambda count: (np.arange(count) + 0.5) * fine / count - 0.5
    # Each sample takes the nearer of the two grid pixels round it on each axis, so the halves mirror exactly.
    pairs = lambda c: (np.floor(c).astype(int), np.ceil(c).astype(int))
    near = np.full((rows, w), np.inf)
    dot = np.zeros((rows, w), bool)
    for ys in pairs(centre(rows)):
        for xs in pairs(centre(w)):
            near = np.minimum(near, mark.to_line[np.ix_(ys, xs)])
            dot |= mark.dot[np.ix_(ys, xs)]
    on = (near / 8 < p.text_line) & ~dot
    ys = np.flatnonzero((on | dot).any(axis=1))
    on, dot = (np.pad(a[ys[0]:ys[-1] + 1], ((0, (ys[-1] + 1 - ys[0]) % 2), (0, 0))) for a in (on, dot))
    lines = []
    for r in range(0, on.shape[0], 2):
        line, inside = "", False
        for c in range(w):
            top, bottom = (on | dot)[r, c], (on | dot)[r + 1, c]
            here = dot[r:r + 2, c].any()
            line += ("[" if here and not inside else "]" if inside and not here else "")
            line += " ▄▀█"[2 * top + bottom]
            inside = here
        lines.append((line + ("]" if inside else "")).rstrip())
    return lines


LETTERS = {  # 5 x 8 pixel letters for the name beside the help's logo; g has two more rows below the line
    "d": ["....#", "....#", "....#", ".####", "#...#", "#...#", "#...#", ".####"],
    "t": [".#...", ".#...", "####.", ".#...", ".#...", ".#...", ".#...", "..##."],
    "e": [".....", ".....", ".###.", "#...#", "#####", "#....", "#...#", ".###."],
    "c": [".....", ".....", ".###.", "#...#", "#....", "#....", "#...#", ".###."],
    "i": ["..#..", ".....", ".##..", "..#..", "..#..", "..#..", "..#..", ".###."],
    "v": [".....", ".....", "#...#", "#...#", "#...#", ".#.#.", ".#.#.", "..#.."],
    "a": [".....", ".....", ".###.", "....#", ".####", "#...#", "#..##", ".##.#"],
    "s": [".....", ".....", ".####", "#....", ".###.", "....#", "....#", "####."],
    "u": [".....", ".....", "#...#", "#...#", "#...#", "#...#", "#..##", ".##.#"],
    "o": [".....", ".....", ".###.", "#...#", "#...#", "#...#", "#...#", ".###."],
    "f": ["..##.", ".#..#", ".#...", "####.", ".#...", ".#...", ".#...", ".#..."],
    "l": [".##..", "..#..", "..#..", "..#..", "..#..", "..#..", "..#..", ".###."],
    "r": [".....", ".....", "#.##.", "##..#", "#....", "#....", "#....", "#...."],
    "b": ["#....", "#....", "#....", "####.", "#...#", "#...#", "#...#", "####."],
    "w": [".....", ".....", "#...#", "#...#", "#...#", "#.#.#", "#.#.#", ".#.#."],
    "n": [".....", ".....", "#.##.", "##..#", "#...#", "#...#", "#...#", "#...#"],
    "g": [".....", ".....", ".####", "#...#", "#...#", "#...#", "#..##", ".##.#", "....#", ".###."],  # descender
    " ": ["..."] * 8,
}


def lettering(words, k):
    """Words in the letters above, a pixel column between letters, each pixel k grid pixels square."""
    tall = max(len(LETTERS[ch]) for ch in words)
    glyphs = [LETTERS[ch] + ["." * len(LETTERS[ch][0])] * (tall - len(LETTERS[ch])) for ch in words]
    rows = [".".join(g[r] for g in glyphs) for r in range(tall)]
    return np.array([[ch == "#" for ch in row] for row in rows]).repeat(k, axis=0).repeat(k, axis=1)


DIGITS = {  # 3 x 5 pixel digits for the version under the help's logo, which the explorer sets at run time
    "0": [".#.", "#.#", "#.#", "#.#", ".#."], "1": [".#.", "##.", ".#.", ".#.", "###"],
    "2": ["##.", "..#", ".#.", "#..", "###"], "3": ["##.", "..#", ".#.", "..#", "##."],
    "4": ["#.#", "#.#", "###", "..#", "..#"], "5": ["###", "#..", "##.", "..#", "##."],
    "6": [".##", "#..", "##.", "#.#", ".#."], "7": ["###", "..#", ".#.", ".#.", ".#."],
    "8": [".#.", "#.#", ".#.", "#.#", ".#."], "9": [".#.", "#.#", ".##", "..#", "##."],
    ".": [".", ".", ".", ".", "#"],
}


def half_blocks(rows):
    """Pixel rows of '#' and '.' as half blocks, two pixel rows a line."""
    return ["".join(" ▄▀█"[2 * (a == "#") + (b == "#")] for a, b in zip(rows[r], rows[r + 1]))
            for r in range(0, len(rows), 2)]


def beside(art, name="dtective", gap=3):
    """The name in half-block letters right of the art, with room under it for the version's three rows, the two
    together in the middle of the art's height; the column the name starts at and the row under it."""
    word = [line.rstrip() for line in half_blocks(["".join(LETTERS[ch][r] + "." for ch in name) for r in range(8)])]
    width = max(len(line.replace("[", "").replace("]", "")) for line in art)
    top = max(len(art) - len(word) - 3, 0) // 2
    out = [line + " " * (width - len(line.replace("[", "").replace("]", "")) + gap) + word[i - top]
           if 0 <= i - top < len(word) else line for i, line in enumerate(art)]
    return out, width + gap, top + len(word)


def rewrite(path, block, mark="#"):
    """Put block between the lines '# logo start' and '# logo end' of a file (mark is its comment sign)."""
    text = path.read_text()
    new, count = re.subn(rf"({mark} logo start[^\n]*\n).*?(\n[ \t]*{mark} logo end)", lambda m: m[1] + block + m[2],
                         text, flags=re.S)
    assert count == 1, f"{path} has no logo block"
    path.write_text(new)


def main():
    media = ROOT / "docs/media"
    mark = logo()
    scale = max(1, round(512 / mark.p.grid))                    # the stills and GIFs: about 512 pixels square
    frames = alive(mark)
    # The banner keeps 8 grid pixels round what any frame lights.
    rows, cols = (np.flatnonzero((np.any(frames, axis=0) | mark.dot).any(axis=a)) for a in (1, 0))
    crop = np.s_[max(rows[0] - 8, 0):rows[-1] + 9, max(cols[0] - 8, 0):cols[-1] + 9]
    # The name stands still right of the moving logo with the tagline under it, both centred on one column, the
    # pair in the middle of the logo's height.
    name = lettering("dtective", mark.p.banner_letter)
    tagline = lettering(mark.p.tagline, mark.p.tagline_letter)
    gap = 3 * mark.p.banner_letter
    h, w = mark.dot[crop].shape
    width = max(name.shape[1], tagline.shape[1])
    wide = np.zeros((2, h, w + 24 + width + 8), bool)           # 8 pixels each side, as the crop keeps
    top = (h - name.shape[0] - gap - tagline.shape[0]) // 2
    for i, (words, y) in enumerate(((name, top), (tagline, top + name.shape[0] + gap))):
        x = w + 24 + (width - words.shape[1]) // 2
        wide[i, y:y + words.shape[0], x:x + words.shape[1]] = words

    def banner(a, letters=True):
        out = wide[0].copy() if letters else np.zeros_like(wide[0])
        out[:, :w] |= a[crop]
        return out
    dots = [banner(d, False) for d in morphs(mark.p, len(frames))]
    for theme in THEMES:
        save_png(media / f"logo-{theme}.png", picture(mark.on, mark.dot, theme, scale, clear=True))
        save_gif(media / f"logo-{theme}.gif", [banner(f) for f in frames], dots, wide[1], theme, scale, mark.p.fps)
    social = np.empty((640, 1280, 3), np.uint8)
    social[:] = THEMES["dark"][0]
    still = picture(mark.on, mark.dot, "dark", max(1, 576 // mark.p.grid))
    top, left = (640 - still.shape[0]) // 2, (1280 - still.shape[1]) // 2
    social[top:top + still.shape[0], left:left + still.shape[1]] = still
    save_png(media / "social.png", social)
    # The icon: drawn at 256 and halved, a pixel lit when any of its four is, so that thin lines stay whole.
    icon = [a.reshape(128, 2, 128, 2) for a in (logo(grid=256).on, logo(grid=256).dot)]
    save_png(ROOT / "editors/vscode/icon.png", picture(icon[0].any(axis=(1, 3)), icon[1].all(axis=(1, 3)), "dark", 1))

    lines = text(mark.p)
    art, at, under = beside(text(mark.p, mark.p.help_width, mark.p.help_zoom, mark.p.help_aspect, legs=0))
    rust = "\n".join(f'    "{line}",' for line in art)
    glyphs = "\n".join(
        f"    ('{ch}', [" + ", ".join(f'"{r}"' for r in half_blocks(["." * 4] + [row + "." for row in DIGITS[ch]]))
        + "]),"
        for ch in "0123456789.")
    rewrite(ROOT / "src/tui/palette.rs", "const LOGO: &[&str] = &[\n" + rust + f"\n];\n/// The column the name starts at in LOGO, and the row under it, where the version goes.\n"
            + f"const NAME_AT: (usize, usize) = ({at}, {under});\n"
            + "/// The version's characters in small pixel digits, a space after each.\n"
            + "const DIGITS: &[(char, [&str; 3])] = &[\n" + glyphs + "\n];", "//")
    rewrite(ROOT / "install.sh", "logo='" + "\n".join(lines) + "'")
    ascii = [line.translate(str.maketrans("▀▄█", "^_#")) for line in lines]   # install.ps1 turns them back
    rewrite(ROOT / "install.ps1", "    $logo = @'\n" + "\n".join(ascii) + "\n'@")


if __name__ == "__main__":
    main()
