"""Bake the body atlas alpha into short-hair cutouts on the authored UVs."""

import argparse
from collections import Counter, defaultdict
import math
from pathlib import Path
import struct

from PIL import Image, ImageOps

from build_eye_cutout import ALPHA_CUTOFF, QUANTIZATION, area_squared, clip_rectangle, cross, inside
from build_hairband_cutout import ASSETS, opaque_rectangles, read_hair

ACCESSORY_TRIANGLES = 241
ATLAS_SIZE = (4096, 4096)
MASK_SIZE = 1024
FIT_ERROR = 1.0  # Mask texels.
MIN_UV_AREA = 1e-7
HC8_TIP_CAP = (2120, 2121, 2122)


def connected_runs(mask):
    """Follow opaque runs along rows, stopping wherever they split or join."""
    width, height = mask.size
    pixels = mask.tobytes()
    previous = []
    for y in range(height + 1):
        runs = []
        start = None
        for x, alpha in enumerate(pixels[y * width:(y + 1) * width] + b"\0"):
            if alpha >= ALPHA_CUTOFF and start is None:
                start = x
            elif alpha < ALPHA_CUTOFF and start is not None:
                runs.append((start, x))
                start = None
        links = [
            [i for i, (_, old) in enumerate(previous) if left < old[-1][1] and old[-1][0] < right]
            for left, right in runs
        ]
        counts = Counter(i for matches in links for i in matches)
        active = []
        continued = set()
        for run, matches in zip(runs, links, strict=True):
            if len(matches) == 1 and counts[i := matches[0]] == 1:
                first, rows = previous[i]
                rows.append(run)
                active.append((first, rows))
                continued.add(i)
            else:
                active.append((y, [run]))
        for i, span in enumerate(previous):
            if i not in continued:
                yield span
        previous = active


def opaque_strips(mask):
    """Fit sloped edges so a diagonal alpha boundary needs only a few faces."""
    for row, runs in connected_runs(mask):
        edges = [runs[0]]
        edges.extend(((l0 + l1) / 2, (r0 + r1) / 2) for (l0, r0), (l1, r1) in zip(runs, runs[1:]))
        edges.append(runs[-1])
        pending = [(0, len(edges) - 1)]
        while pending:
            first, last = pending.pop()
            left0, right0 = edges[first]
            left1, right1 = edges[last]
            max_error, split = FIT_ERROR, None
            for i in range(first + 1, last):
                left, right = edges[i]
                t = (i - first) / (last - first)
                error = max(
                    abs(left - (left0 + (left1 - left0) * t)),
                    abs(right - (right0 + (right1 - right0) * t)),
                )
                if error > max_error:
                    max_error, split = error, i
            if split is None:
                box = (min(left0, left1), row + first, max(right0, right1), row + last)
                yield box, (left0, left1), (right0, right1)
            else:
                pending.extend(((split, last), (first, split)))


def clip_strip(triangle, strip):
    box, left, right = strip
    _, top, _, bottom = box
    polygon = clip_rectangle(triangle, box)
    for (x0, x1), side in ((left, 1.0), (right, -1.0)):
        output = []
        for a, b in zip(polygon, polygon[1:] + polygon[:1]):
            da, db = (
                side * ((x - x0) * (bottom - top) - (y - top) * (x1 - x0))
                for x, y in (a, b)
            )
            if da >= 0:
                output.append(a)
            if (da >= 0) != (db >= 0):
                t = da / (da - db)
                output.append((a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t))
        polygon = output
    return polygon


def merged_triangles(polygons, winding):
    """Remove internal strip edges. Keep the strips if the result has holes."""
    horizontal = defaultdict(Counter)
    edges = []
    for polygon in polygons:
        points = [tuple(round(value * QUANTIZATION) for value in point) for point in polygon]
        for a, b in zip(points, points[1:] + points[:1]):
            if a == b:
                continue
            if a[1] == b[1]:
                horizontal[a[1]][a[0]] += 1
                horizontal[a[1]][b[0]] -= 1
            else:
                edges.append((a, b))
    for y, breaks in horizontal.items():
        count, previous = 0, None
        for x, change in sorted(breaks.items()):
            if not change:
                continue
            if abs(count) > 1:
                return None
            if count:
                a, b = (previous, y), (x, y)
                edges.append((a, b) if count > 0 else (b, a))
            count += change
            previous = x
    outgoing = dict(edges)
    if len(outgoing) != len(edges):
        return None

    triangles = []
    while outgoing:
        first = next(iter(outgoing))
        point = outgoing.pop(first)
        loop = [first]
        while point != first:
            loop.append(point)
            if point not in outgoing:
                return None
            point = outgoing.pop(point)
        area = sum(a[0] * b[1] - a[1] * b[0] for a, b in zip(loop, loop[1:] + loop[:1]))
        if area * winding <= 0:
            return None
        outline = []
        for i, b in enumerate(loop):
            a, c = loop[i - 1], loop[(i + 1) % len(loop)]
            if abs(cross(a, b, c)) > 2 * max(1.0, math.dist(a, c)):
                outline.append(tuple(value / QUANTIZATION for value in b))
        # Ear clipping for each simply connected outline.
        while len(outline) > 3:
            for i, b in enumerate(outline):
                before, after = (i - 1) % len(outline), (i + 1) % len(outline)
                ear = (outline[before], b, outline[after])
                if cross(*ear) * winding <= 0:
                    continue
                if any(
                    inside(point, ear)
                    for j, point in enumerate(outline) if j not in (before, i, after)
                ):
                    continue
                triangles.append(ear)
                outline.pop(i)
                break
            else:
                return None
        if len(outline) == 3:
            if cross(*outline) * winding <= 0:
                return None
            triangles.append(tuple(outline))
    return triangles


def fan(polygon):
    return ((polygon[0], polygon[i], polygon[i + 1]) for i in range(1, len(polygon) - 1))


def overlaps(a, b):
    return a[0] < b[2] and b[0] < a[2] and a[1] < b[3] and b[1] < a[3]


def build(positions, uvs, triangles, mask):
    opaque = list(opaque_strips(mask))
    clear = list(opaque_rectangles(ImageOps.invert(mask)))
    vertices, texels, projected, indices, affected = [], [], [], [], []
    remap = {}

    def vertex(point, source, triangle, area):
        a, b, c = triangle
        weights = [cross(point, b, c), cross(a, point, c), cross(a, b, point)]
        weights = [round(max(0, min(w / area, 1)) * QUANTIZATION) for w in weights]
        weights[max(range(3), key=weights.__getitem__)] += QUANTIZATION - sum(weights)
        influences = sorted(zip(source, weights), key=lambda pair: (pair[1] != 0, pair[0]))
        texel = tuple(round(value / MASK_SIZE * QUANTIZATION) for value in point)
        key = (tuple(pair for pair in influences if pair[1]), texel)
        index = remap.get(key)
        if index is None:
            index = len(vertices)
            remap[key] = index
            corners, weights = zip(*influences)
            u, v = (value / QUANTIZATION for value in texel)
            vertices.append((*corners, weights[0] / QUANTIZATION, weights[1] / QUANTIZATION, u, v))
            texels.append((u * MASK_SIZE, v * MASK_SIZE))
            projected.append(tuple(
                sum(positions[i][axis] * weight for i, weight in influences) / QUANTIZATION
                for axis in range(3)
            ))
        return index

    for i, source in enumerate(triangles[ACCESSORY_TRIANGLES:], ACCESSORY_TRIANGLES):
        triangle = tuple(tuple(value * MASK_SIZE for value in uvs[j]) for j in source)
        if not all(0 <= value <= MASK_SIZE for point in triangle for value in point):
            raise ValueError(f"short hair triangle {i} has UVs outside the body atlas")
        area = cross(*triangle)
        if abs(area) < MIN_UV_AREA:
            # The detached hc8 cap samples a single row across neighboring
            # hair strips. Omit it from the opaque draw without a replacement.
            if source == HC8_TIP_CAP:
                affected.append(i)
            continue
        if area_squared(*(positions[j] for j in source)) < 1e-28:
            continue
        winding = math.copysign(1, area)
        xs, ys = zip(*triangle)
        box = (min(xs), min(ys), max(xs), max(ys))
        if not any(
            cross(*piece) * winding > MIN_UV_AREA
            for rectangle in clear if overlaps(box, rectangle)
            for piece in fan(clip_rectangle(triangle, rectangle))
        ):
            continue
        affected.append(i)
        polygons = []
        for strip in opaque:
            if not overlaps(box, strip[0]):
                continue
            polygon = clip_strip(triangle, strip)
            if any(cross(*piece) * winding > MIN_UV_AREA for piece in fan(polygon)):
                polygons.append(polygon)
        pieces = merged_triangles(polygons, winding)
        if pieces is None:
            pieces = (piece for polygon in polygons for piece in fan(polygon))
        for piece in pieces:
            if cross(*piece) * winding <= MIN_UV_AREA:
                continue
            ids = [vertex(point, source, triangle, area) for point in piece]
            if len(set(ids)) != 3 or cross(*(texels[j] for j in ids)) * winding <= MIN_UV_AREA:
                continue
            if area_squared(*(projected[j] for j in ids)) >= 1e-28:
                indices.extend(ids)

    if not affected or not indices:
        raise ValueError("the authored hair alpha produced no cutout geometry")
    used = sorted(set(indices))
    dense = {old: new for new, old in enumerate(used)}
    return affected, [vertices[i] for i in used], [dense[i] for i in indices]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output", type=Path, default=ASSETS / "AvatarSample_B-short-hair-cutout.bin",
    )
    args = parser.parse_args()
    positions, uvs, triangles = read_hair(ASSETS / "AvatarSample_B.glb")
    with Image.open(ASSETS / "AvatarSample_B-body-base-color-4096.png") as atlas:
        if atlas.mode != "RGBA" or atlas.size != ATLAS_SIZE:
            raise ValueError("unexpected body atlas format")
        mask = atlas.getchannel("A").resize((MASK_SIZE, MASK_SIZE), Image.Resampling.BOX)
    affected, vertices, indices = build(positions, uvs, triangles, mask)

    payload = bytearray(struct.pack("<II", len(triangles), len(affected)))
    payload.extend(struct.pack(f"<{len(affected)}I", *affected))
    payload.extend(struct.pack("<II", len(vertices), len(indices)))
    for vertex in vertices:
        payload.extend(struct.pack("<IIIffff", *vertex))
    payload.extend(struct.pack(f"<{len(indices)}I", *indices))
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(affected)} source triangles, {len(vertices)} cutout vertices, "
          f"{len(indices) // 3} cutout triangles, {len(payload)} bytes")


if __name__ == "__main__":
    main()
