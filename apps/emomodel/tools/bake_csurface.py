"""Project the original Short Hair paint onto the simplified crown."""

from collections import defaultdict, deque
from math import ceil, floor, hypot
from pathlib import Path
import struct
import subprocess
from tempfile import TemporaryDirectory

from PIL import Image

from build_hairband_cutout import ASSETS, read_hair


CAP_ORIGIN = (566, 1016)
CAP_SIZE = (458, 831)
CAP_BIND_VERTICES = range(1086, 1496)
DONOR_REVISION = "52e473a7061ba19f2a1caffc1d26e7a483c1a282"
# Matches the 433 textured triangles in the authored Short Hair object.
DONOR_RANGES = (slice(1197, 1273), slice(1300, 1507), slice(1508, 1651), slice(1652, 1659))
PROJECTION_CENTER = (0.0, 1.43, -0.03)
GUTTER = 4
BIN_SCALE = 16
UV_OUTPUT = ASSETS / "AvatarSample_B-csurface-uv.bin"
AVATAR = ASSETS / "AvatarSample_B.glb"


class Triangle:
    def __init__(self, points):
        (self.x, self.y), (bx, by), (cx, cy) = points
        self.bx, self.by = bx - self.x, by - self.y
        self.cx, self.cy = cx - self.x, cy - self.y
        self.area = self.bx * self.cy - self.by * self.cx
        xs, ys = zip(*points)
        self.bounds = (min(xs), min(ys), max(xs), max(ys))

    def weights(self, x, y):
        x, y = x - self.x, y - self.y
        b = (x * self.cy - y * self.cx) / self.area
        c = (self.bx * y - self.by * x) / self.area
        a = 1.0 - b - c
        if min(a, b, c) >= -1e-8:
            return a, b, c
        return None


def centered(point):
    return tuple(a - b for a, b in zip(point, PROJECTION_CENTER, strict=True))


def crown_uv(point):
    # A continuous chart for the cap and its sloped rim.
    x, y, z = point
    radius = hypot(x, y, z) + y
    return z / radius, x / radius


def ray_uv(point):
    x, y, z = point
    return x / y, z / y


def sample_rgba(image, uv):
    x, y = (value * 4096 - 0.5 for value in uv)
    left, top = floor(x), floor(y)
    dx, dy = x - left, y - top
    pixels = (image[left, top], image[left + 1, top],
              image[left, top + 1], image[left + 1, top + 1])
    weights = ((1 - dx) * (1 - dy), dx * (1 - dy), (1 - dx) * dy, dx * dy)
    return tuple(round(sum(value * w for value, w in zip(axis, weights))) for axis in zip(*pixels))


class Donor:
    def __init__(self, glb, atlas):
        positions, uvs, triangles = read_hair(glb)
        self.atlas = atlas.load()
        self.bins = defaultdict(list)
        for span in DONOR_RANGES:
            for indices in triangles[span]:
                points = [centered(positions[i]) for i in indices]
                chart = Triangle([ray_uv(p) for p in points])
                if abs(chart.area) < 1e-10:
                    continue
                # Perspective-correct interpolation in the radial projection.
                values = [(1 / y, uvs[i][0] / y, uvs[i][1] / y)
                          for i, (_, y, _) in zip(indices, points)]
                record = (chart, tuple(zip(*values)))
                left, top, right, bottom = (floor(x * BIN_SCALE) for x in chart.bounds)
                for y in range(top, bottom + 1):
                    for x in range(left, right + 1):
                        self.bins[x, y].append(record)

    def color(self, point):
        x, y = ray_uv(point)
        best_depth = 0.0
        color = None
        # Looking in from the outside, the farthest opaque hit from the
        # projection center is the donor's visible surface.
        for triangle, values in self.bins.get((floor(x * BIN_SCALE), floor(y * BIN_SCALE)), ()):
            weights = triangle.weights(x, y)
            if weights is None:
                continue
            inverse_y, u, v = (sum(w * a for w, a in zip(weights, axis)) for axis in values)
            depth = 1 / inverse_y
            if depth <= best_depth:
                continue
            *rgb, alpha = sample_rgba(self.atlas, (u * depth, v * depth))
            if alpha >= 128:
                best_depth = depth
                color = tuple(rgb)
        return color


def pad_colors(pixels, covered, valid, size):
    """Fill open donor edges and add a gutter around the projected chart."""
    width, height = size
    queue = deque()
    remaining = covered.count(1) - valid.count(1)
    for y in range(1, height - 1):
        for x in range(1, width - 1):
            i = y * width + x
            if valid[i] and not all(valid[j] for j in (i - 1, i + 1, i - width, i + width)):
                queue.append((x, y, 0))
    while queue:
        x, y, distance = queue.popleft()
        for xx, yy in ((x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)):
            if not (0 <= xx < width and 0 <= yy < height):
                continue
            i = yy * width + xx
            if valid[i] or (distance >= GUTTER and not covered[i]):
                continue
            pixels[xx, yy] = pixels[x, y]
            valid[i] = 1
            remaining -= covered[i]
            queue.append((xx, yy, distance + 1))
    if remaining:
        raise ValueError(f"{remaining} crown texels lack donor colors")


def bake_csurface(atlas, glb=AVATAR, donor_glb=None):
    if donor_glb is None:
        repo = ASSETS.parents[2]
        old = subprocess.check_output(
            ["git", "show", f"{DONOR_REVISION}:{AVATAR.relative_to(repo)}"], cwd=repo,
        )
        with TemporaryDirectory() as work:
            path = Path(work) / "short-hair.glb"
            path.write_bytes(old)
            donor = Donor(path, atlas)
    else:
        donor = Donor(donor_glb, atlas)
    positions, _, triangles = read_hair(glb)
    triangles = [face for face in triangles if all(i in CAP_BIND_VERTICES for i in face)]
    vertices = sorted({i for triangle in triangles for i in triangle})
    points = {i: centered(positions[i]) for i in vertices}
    chart = {i: crown_uv(point) for i, point in points.items()}
    xs, ys = zip(*chart.values())
    left, top, right, bottom = min(xs), min(ys), max(xs), max(ys)
    width, height = CAP_SIZE
    sx = (width - 2 * GUTTER) / (right - left)
    sy = (height - 2 * GUTTER) / (bottom - top)
    chart = {i: ((x - left) * sx + GUTTER, (y - top) * sy + GUTTER)
             for i, (x, y) in chart.items()}
    tile = Image.new("RGB", CAP_SIZE)
    pixels = tile.load()
    covered = bytearray(width * height)
    valid = bytearray(width * height)
    for indices in triangles:
        triangle = Triangle([chart[i] for i in indices])
        if triangle.area <= 0:
            raise ValueError(f"folded crown UV triangle {indices}")
        axes = list(zip(*(points[i] for i in indices)))
        x0, y0, x1, y1 = triangle.bounds
        for y in range(floor(y0), ceil(y1)):
            for x in range(floor(x0), ceil(x1)):
                weights = triangle.weights(x + 0.5, y + 0.5)
                if weights is None:
                    continue
                i = y * width + x
                if covered[i]:
                    raise ValueError(f"overlapping crown UV triangles at {x}, {y}")
                covered[i] = 1
                point = tuple(sum(w * a for w, a in zip(weights, axis)) for axis in axes)
                color = donor.color(point)
                if color is not None:
                    pixels[x, y] = color
                    valid[i] = 1

    print(f"Crown projection: {valid.count(1):,} donor samples / {covered.count(1):,} texels")
    pad_colors(pixels, covered, valid, tile.size)
    column, row = CAP_ORIGIN
    uv = b"".join(struct.pack("<Iff", i, x + column, y + row) for i, (x, y) in chart.items())
    return tile, uv
