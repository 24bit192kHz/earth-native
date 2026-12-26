"""Make NASA's Blue Marble cloud map tile, for the max-realism look.

That look does not use the map as geography: it lays the whole map over the
globe four times, twice over, moved (`UP_TILING`, `UP_OFFSET1/2` in
shaders/unreal_profile.glsl). So the map's edges cross open oceans, and NASA's
do not meet: there is no cloud within 15-20 degrees of the poles (an empty band
a fifth of the map tall), and at 180 degrees two different days touch (a
straight cut through the clouds).

Every cloud here is NASA's, at its own size. The map keeps its rows from 56 N to
40 S; where the poles were, the same map comes again, turned so that other
clouds stand beside each other. The pieces meet along the path where they differ
least and the sky is clearest (Efros and Freeman 2001, image quilting), and
fade into each other over ~60 km there.
"""
from __future__ import annotations

import numpy as np
from PIL import Image

# Fractions of the map's height, 0 at the north pole.
KEEP_TOP, KEEP_BOTTOM = 0.189, 0.722
FILL_CENTRE = 0.478  # the row of the map in the middle of the fill
OVERLAP = 0.085  # each side of a joint, where its path may run
PATCH = 0.05  # half the width of the piece over 180 degrees, of the map's width
WORK_WIDTH = 4096
FEATHER = 10  # texels at WORK_WIDTH, each side


def _smooth(field: np.ndarray, radius: int) -> np.ndarray:
    """Box mean along both axes, wrapped along x."""
    for axis in (0, 1):
        pad = [(0, 0), (0, 0)]
        pad[axis] = (radius + 1, radius)
        c = np.cumsum(np.pad(field, pad, mode="wrap" if axis else "edge"), axis=axis, dtype=np.float64)
        n = 2 * radius + 1
        field = (np.take(c, range(n, c.shape[axis]), axis) - np.take(c, range(0, c.shape[axis] - n), axis)) / n
    return field


def _cost(a: np.ndarray, b: np.ndarray) -> np.ndarray:
    """What a joint between a and b costs at each texel: how much they differ,
    and a little for running through cloud at all. Squared, so that a long way
    round through clear sky is cheaper than a cut across a cloud deck."""
    a, b = a.astype(np.float32), b.astype(np.float32)
    return (_smooth(np.abs(a - b) + 0.25 * (a + b), 2) / 16.0) ** 2 + 0.05


def _path(cost: np.ndarray, start: int | None = None, end: int | None = None) -> np.ndarray:
    """The cheapest row for every column, moving at most two rows a column."""
    h, w = cost.shape
    total = np.full((h, w), np.inf)
    came = np.zeros((h, w), dtype=np.int8)
    total[:, 0] = cost[:, 0]
    if start is not None:
        total[:, 0] = np.inf
        total[start, 0] = cost[start, 0]
    steps = np.array([0, -1, 1, -2, 2])
    extra = np.array([0.0, 0.02, 0.02, 0.08, 0.08])
    padded = np.full(h + 4, np.inf)
    for x in range(1, w):
        padded[2:-2] = total[:, x - 1]
        options = np.stack([padded[2 + s : h + 2 + s] + e for s, e in zip(steps, extra)])
        best = options.argmin(0)
        came[:, x] = steps[best]
        total[:, x] = cost[:, x] + options[best, np.arange(h)]
    row = int(total[:, -1].argmin()) if end is None else end
    path = np.empty(w, dtype=np.int64)
    for x in range(w - 1, -1, -1):
        path[x] = row
        row += int(came[row, x])
    return path


def _closed_path(cost: np.ndarray) -> np.ndarray:
    """As _path, for columns that go round: it ends where it began."""
    w = cost.shape[1]
    row = int(_path(np.concatenate([cost, cost, cost], 1))[w])
    return _path(np.concatenate([cost, cost[:, :1]], 1), row, row)[:w]


def _ramp(distance: np.ndarray, feather: float) -> np.ndarray:
    t = np.clip(0.5 + distance / (2.0 * feather), 0.0, 1.0)
    return (t * t * (3.0 - 2.0 * t)).astype(np.float32)


def _plan(small: np.ndarray) -> list[tuple[np.ndarray, int, int]]:
    """How to make the tile from the map, worked out on a small copy of it: a
    list of (weight, rows down, columns east) of the pieces laid one on another
    in turn."""
    h, w = small.shape
    feather = max(FEATHER * w / WORK_WIDTH, 1.0)
    rows, columns = np.arange(h)[:, None], np.arange(w)[None, :]
    # 1. Over 180 degrees: clouds of the same latitudes, from elsewhere.
    half = max(int(PATCH * w), 8)
    reach = np.arange(-half, half) % w
    top, bottom = int(0.10 * h), int(0.85 * h)
    best = None
    for shift in range(w // 8, w - w // 8, max(w // 32, 1)):
        base, other = small[top:bottom, reach], np.roll(small, shift, 1)[top:bottom, reach]
        cost = _cost(base, other)
        # Not at the edges of the piece, nor along the cut itself.
        left, right = _path(cost[:, 2 : half - 2].T) + 2, _path(cost[:, half + 2 : -2].T) + half + 2
        y = np.arange(bottom - top)
        price = cost[y, left].sum() + cost[y, right].sum()
        if best is None or price < best[0]:
            best = (price, shift, left, right)
    _, shift, left, right = best
    left = np.pad(left, (top, h - bottom), mode="edge")[:, None]
    right = np.pad(right, (top, h - bottom), mode="edge")[:, None]
    x = (columns + half) % w
    patch = _ramp(x - left, feather) * _ramp(right - x, feather)
    pieces = [(patch, 0, shift)]
    mended = small + (np.roll(small, shift, 1) - small.astype(np.float32)) * patch
    # 2. Over the poles: the map's middle.
    middle = 0.5 * (KEEP_BOTTOM + 1.0 + KEEP_TOP)
    down = int(round((middle - FILL_CENTRE) * h)) % h
    band = max(int(OVERLAP * h), 4)
    upper = (np.arange(-band, band) + int(KEEP_BOTTOM * h)) % h
    lower = (np.arange(-band, band) + int(KEEP_TOP * h)) % h
    fill = np.roll(mended, down, 0)
    tries = []
    for shift in range(w // 5, w - w // 5, max(w // 128, 1)):
        moved = np.roll(fill, shift, 1)
        tries.append((sum(np.sort(_cost(mended[r], moved[r]), 0)[: band // 4].mean() for r in (upper, lower)), shift))
    best = None
    for _, shift in sorted(tries)[:12]:
        moved = np.roll(fill, shift, 1)
        costs = [_cost(mended[r], moved[r]) for r in (upper, lower)]
        paths = [_closed_path(c) for c in costs]
        price = sum(c[p, np.arange(w)].sum() for c, p in zip(costs, paths))
        if best is None or price < best[0]:
            best = (price, shift, *paths)
    _, shift, a, b = best
    a, b = a + int(KEEP_BOTTOM * h) - band, b + int(KEEP_TOP * h) - band
    below = np.where(rows < h // 2, rows + h, rows)  # the fill as one piece, across the pole
    pieces.append((_ramp(below - a[None, :], feather) * _ramp(b[None, :] + h - below, feather), down, shift))
    return pieces


def tileable(cloud_map: np.ndarray) -> np.ndarray:
    """An equirectangular (H, W) uint8 cloud map, made to tile both ways."""
    h, w = cloud_map.shape
    scale = max(w // WORK_WIDTH, 1)
    small = np.empty((h // scale, w // scale), dtype=np.float32)
    for y in range(h // scale):
        small[y] = cloud_map[y * scale : (y + 1) * scale, : w // scale * scale].astype(np.uint32).sum(0).reshape(-1, scale).mean(1) / scale
    out = cloud_map
    for weight, down, east in _plan(small):
        out = _lay(out, weight, down * scale, east * scale)
    return out


def _lay(base: np.ndarray, weight: np.ndarray, down: int, east: int) -> np.ndarray:
    """base with a moved copy of itself over it, where weight (of a smaller
    size) says so."""
    h, w = base.shape
    scale = w // weight.shape[1]
    out = base.copy()
    # Bilinear between the weight's texels, wrapped: a strip of rows at a time.
    wide = np.pad(weight, 1, mode="wrap")
    step = max(256 // scale, 1)
    for top in range(0, weight.shape[0], step):
        count = min(step, weight.shape[0] - top)
        part = wide[top : top + count + 2]
        if part.max() == 0.0:
            continue
        box = (1.0, 1.0, part.shape[1] - 1.0, part.shape[0] - 1.0)
        mask = np.asarray(Image.fromarray(part).resize((w, count * scale), Image.Resampling.BILINEAR, box=box)) if scale > 1 else part[1:-1, 1:-1]
        ys = np.arange(top * scale, (top + count) * scale)
        moved = np.roll(base[(ys - down) % h], east, 1).astype(np.float32)
        below = base[ys].astype(np.float32)
        out[ys] = np.round(below + (moved - below) * mask).astype(np.uint8)
    return out
