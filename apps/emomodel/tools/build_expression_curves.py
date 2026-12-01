"""Transfer stock facial expressions to EmoModel's native brow and lid paths.

Run from apps/emomodel after building AvatarSample_B-expressions.bin:
    blender -b --disable-autoexec --python-exit-code 1 \
        --python tools/build_expression_curves.py -- /path/to/AvatarSample_B.vrm
"""

import argparse
import math
from pathlib import Path
import struct
import sys

from mathutils import Vector
from mathutils.bvhtree import BVHTree
from mathutils.geometry import barycentric_transform

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from build_eye_blink import ASSETS, Face, native_axes
from build_eye_highlight_curves import CURVES, LIDS, SAMPLES_PER_CURVE


EMOTIONS = (
    ("happy", "Fcl_ALL_Joy"),
    ("angry", "Fcl_ALL_Angry"),
    ("sad", "Fcl_ALL_Sorrow"),
    ("relaxed", "Fcl_ALL_Fun"),
    ("surprised", "Fcl_ALL_Surprised"),
)
POINT = struct.Struct("<3f")
COUNT = struct.Struct("<I")
FACE_OFFSET = struct.Struct("<I3f")
BARYCENTRIC_AXES = tuple(Vector(axis) for axis in ((1, 0, 0), (0, 1, 0), (0, 0, 1)))
FRONT_RAY = Vector((0, 0, 1))
BLINK_STEPS = (0.0, 0.25, 0.5, 0.75, 1.0)
EXPRESSION_STEPS = 20


def load_paths(data):
    points = list(POINT.iter_unpack(data))
    path_count = len(CURVES) + len(LIDS)
    if len(points) != (path_count + len(LIDS)) * SAMPLES_PER_CURVE:
        raise ValueError("unexpected native eye curve data")
    # The existing asset appends four blink paths after the eight bind paths.
    return [
        [Vector(point) for point in points[start:start + SAMPLES_PER_CURVE]]
        for start in range(0, path_count * SAMPLES_PER_CURVE, SAMPLES_PER_CURVE)
    ]


def load_face_emotions(data, vertex_count):
    emotions = []
    offset = 0
    for _ in EMOTIONS:
        if offset + COUNT.size > len(data):
            raise ValueError("missing native expression vertex count")
        (count,) = COUNT.unpack_from(data, offset)
        start = offset + COUNT.size
        offset = start + count * FACE_OFFSET.size
        if count > vertex_count or offset > len(data):
            raise ValueError("invalid native expression vertex count")
        deltas = [Vector((0, 0, 0))] * vertex_count
        previous = -1
        for index, x, y, z in FACE_OFFSET.iter_unpack(data[start:offset]):
            if not previous < index < vertex_count or not all(map(math.isfinite, (x, y, z))):
                raise ValueError("invalid native expression vertex offset")
            deltas[index] = Vector((x, y, z))
            previous = index
        emotions.append(deltas)
    if offset != len(data):
        raise ValueError("unexpected trailing data in native expressions")
    return emotions


def stock_brow_emotions(source):
    document = source.document
    presets = document["extensions"]["VRMC_vrm"]["expressions"]["preset"]
    brows = source.primitives["FaceBrow"]
    source.indices("FaceBrow")
    result = []
    for expression, expected in EMOTIONS:
        bind, = presets[expression]["morphTargetBinds"]
        mesh = document["meshes"][document["nodes"][bind["node"]]["mesh"]]
        index = bind["index"]
        target = brows["targets"][index]["POSITION"]
        if mesh["extras"]["targetNames"][index] != expected or bind["weight"] != 1:
            raise ValueError(f"expected {expression} to use {expected} at full weight")
        deltas = [Vector(native_axes(delta)) for delta in source.read(target)]
        if len(deltas) != len(source.positions):
            raise ValueError("stock brow offsets do not match bind vertices")
        result.append(deltas)
    return result


def surface_triangles(face, material):
    corners = [index for index, in face.read(face.primitives[material]["indices"])]
    return list(zip(corners[::3], corners[1::3], corners[2::3], strict=True))


def attach_paths(paths, positions, triangles, material, limit):
    surface = BVHTree.FromPolygons(positions, triangles, all_triangles=True)
    attachments = []
    for path in paths:
        bound = []
        for point in path:
            hit, _, triangle, distance = surface.find_nearest(point)
            if hit is None or distance > limit or hit.x * point.x <= 0:
                raise ValueError(f"no same-side {material} surface near {tuple(point)}")
            indices = triangles[triangle]
            weights = barycentric_transform(
                hit, *(positions[i] for i in indices), *BARYCENTRIC_AXES
            )
            bound.append((indices, weights))
        attachments.append(bound)
    return attachments


def path_offsets(path, attachments, deltas):
    offsets = []
    for (a, b, c), (u, v, w) in attachments:
        offset = u * deltas[a] + v * deltas[b] + w * deltas[c]
        if not all(map(math.isfinite, offset)) or offset.length >= 0.04:
            raise ValueError("invalid expression curve offset")
        offsets.append(offset)
    moved = [point + offset for point, offset in zip(path, offsets, strict=True)]
    if any((b - a).length_squared < 1e-12 for a, b in zip(moved, moved[1:])):
        raise ValueError("expression collapses a curve span")
    return offsets


def brow_strip_samples(path, scale):
    # Match the neutral strip width and taper in eye_highlight_curves.rs.
    distance = [0.0]
    for a, b in zip(path, path[1:]):
        distance.append(distance[-1] + (b - a).length)
    triples = []
    for index, point in enumerate(path):
        tangent = path[min(index + 1, len(path) - 1)] - path[max(index - 1, 0)]
        side = tangent.cross(-FRONT_RAY).normalized()
        tip = min(distance[index], distance[-1] - distance[index], 0.005) / 0.005
        width = 0.00055 + (0.0013 - 0.00055) * tip * tip * (3.0 - 2.0 * tip)
        edge = side * (0.5 * width * scale)
        triples.append((point - edge, point, point + edge))
        for sample in triples[-1]:
            yield (index,), sample
    for index, (first, last) in enumerate(zip(triples, triples[1:])):
        # Also measure the strip halfway between control points.
        for a, b in zip(first, last, strict=True):
            yield (index, index + 1), (a + b) * 0.5


def front_depth(surface, point):
    origin = Vector((point.x, point.y, -1.0))
    while True:
        hit, normal, _, _ = surface.ray_cast(origin, FRONT_RAY)
        if hit is None:
            return None
        if normal.z < 0:
            return hit.z
        # The native indexed draw culls away-facing triangles.
        origin.z = hit.z + 0.000001


def lift_brows(brows, offsets, face, blink, positions, triangles):
    samples = [list(brow_strip_samples(path, 1.0 if curve < 2 else 0.5))
               for curve, path in enumerate(brows)]
    lifts = [[0.0] * len(path) for path in brows]
    for closure in BLINK_STEPS:
        closed = [point + delta * closure for point, delta in zip(positions, blink, strict=True)]
        baseline = BVHTree.FromPolygons(closed, triangles, all_triangles=True)
        clearances = [[front_depth(baseline, point) for _, point in strip] for strip in samples]
        for step in range(1, EXPRESSION_STEPS + 1):
            weight = step / EXPRESSION_STEPS
            strength = weight * (1.0 - closure)
            posed = [point + delta * strength for point, delta in zip(closed, face, strict=True)]
            surface = BVHTree.FromPolygons(posed, triangles, all_triangles=True)
            for strip, original, path_offsets, lift in zip(
                samples, clearances, offsets, lifts, strict=True
            ):
                for (indices, point), base_depth in zip(strip, original, strict=True):
                    delta = sum((path_offsets[i] for i in indices), Vector()) / len(indices)
                    moved = point + delta * weight
                    depth = front_depth(surface, moved)
                    if depth is None:
                        continue
                    # Preserve the stand-off from the same existing blink pose.
                    # A brow's depth correction must fade with its expression.
                    clearance = base_depth - point.z if base_depth is not None else 0.0
                    correction = (clearance - (depth - moved.z)) / weight
                    for index in indices:
                        lift[index] = max(lift[index], correction)
    for path, corrections in zip(offsets, lifts, strict=True):
        for delta, correction in zip(path, corrections, strict=True):
            delta.z -= correction
            if delta.length >= 0.035:
                raise ValueError("projected brow offset exceeds the native limit")


def bake(source, avatar, paths, face_emotions, blink):
    brows = paths[:len(CURVES)]
    lids = paths[len(CURVES):]
    positions = list(map(Vector, avatar.positions))
    triangles = surface_triangles(avatar, "Face")
    brow_bind = attach_paths(
        brows, [Vector(native_axes(point)) for point in source.positions],
        surface_triangles(source, "FaceBrow"), "FaceBrow", 0.006,
    )
    lid_bind = attach_paths(lids, positions, triangles, "Face", 0.008)
    for brow, face in zip(stock_brow_emotions(source), face_emotions, strict=True):
        offsets = [path_offsets(path, bind, brow) for path, bind in zip(brows, brow_bind, strict=True)]
        lift_brows(brows, offsets, face, blink, positions, triangles)
        for path in offsets:
            yield from path
        for path, bind in zip(lids, lid_bind, strict=True):
            yield from path_offsets(path, bind, face)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="original AvatarSample_B VRM 1.0 with FaceBrow")
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    parser.add_argument("--eye-curves", type=Path, default=ASSETS / "eye-highlight-curves.bin")
    parser.add_argument("--face-expressions", type=Path, default=ASSETS / "AvatarSample_B-expressions.bin")
    parser.add_argument("--blink", type=Path, default=ASSETS / "AvatarSample_B-blink.bin")
    parser.add_argument("--output", type=Path, default=ASSETS / "AvatarSample_B-expression-curves.bin")
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else [])
    avatar = Face(args.avatar)
    paths = load_paths(args.eye_curves.read_bytes())
    face_emotions = load_face_emotions(args.face_expressions.read_bytes(), len(avatar.positions))
    blink = [Vector()] * len(avatar.positions)
    for index, x, y, z in FACE_OFFSET.iter_unpack(args.blink.read_bytes()):
        blink[index] = Vector((x, y, z))
    offsets = bake(Face(args.source), avatar, paths, face_emotions, blink)
    payload = b"".join(POINT.pack(*offset) for offset in offsets)
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(EMOTIONS)} expressions, {len(paths)} curves each", flush=True)


if __name__ == "__main__":
    main()
