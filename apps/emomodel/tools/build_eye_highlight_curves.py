"""Bake the authored eye strokes into avatar bind coordinates.

Run with Blender: blender -b --disable-autoexec source/AvatarSample_B.blend \
    --python-exit-code 1 --python tools/build_eye_highlight_curves.py
"""

import argparse
import math
from pathlib import Path
import struct
import sys

import bpy
from mathutils import Vector
from mathutils.bvhtree import BVHTree
from mathutils.geometry import barycentric_transform, interpolate_bezier

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from prune_generated_short_hair import read_accessor, read_glb


ASSETS = Path(__file__).resolve().parents[1] / "assets"
OUTPUT = ASSETS / "eye-highlight-curves.bin"
CURVES = ("EyeLCurve", "EyeRCurve", "EyeLTriSmallBrow", "EyeRTriSmallBrow")
LIDS = ("EyeLPink", "EyeRPink", "EyeLBlack", "EyeRBlack")
SAMPLES_PER_CURVE = 13


def curve_samples(name):
    obj = bpy.data.objects.get(name)
    if obj is None or obj.type != "CURVE" or len(obj.data.splines) != 1:
        raise ValueError(f"expected a single curve named {name}")
    spline = obj.data.splines[0]
    if spline.type != "BEZIER" or spline.use_cyclic_u or len(spline.bezier_points) != 2:
        raise ValueError(f"{name} must contain two open Bézier anchors")

    start, end = spline.bezier_points
    points = interpolate_bezier(
        start.co, start.handle_right, end.handle_left, end.co, SAMPLES_PER_CURVE
    )
    for point in (start.co, *points[1:-1], end.co):
        x, y, z = obj.matrix_world @ point
        if not all(math.isfinite(value) for value in (x, y, z)):
            raise ValueError(f"{name} has a nonfinite sample")
        yield x, z, -y


def lid_deltas(paths):
    document, binary = read_glb((ASSETS / "AvatarSample_B.glb").read_bytes())
    face, = (part for mesh in document["meshes"] for part in mesh["primitives"]
             if document["materials"][part["material"]]["name"] == "N00_000_00_Face_00_SKIN (Instance)")
    _, xyz, rows = read_accessor(document, binary, face["attributes"]["POSITION"])
    positions = [Vector(position) for position in xyz.iter_unpack(rows)]
    _, layout, rows = read_accessor(document, binary, face["indices"])
    corners = [index for index, in layout.iter_unpack(rows)]
    triangles = list(zip(corners[::3], corners[1::3], corners[2::3], strict=True))
    closed = positions.copy()
    for index, x, y, z in struct.iter_unpack("<I3f", (ASSETS / "AvatarSample_B-blink.bin").read_bytes()):
        closed[index] = positions[index] + Vector((x, y, z))
    skin = BVHTree.FromPolygons(positions, triangles, all_triangles=True)
    for samples in paths:
        for sample in samples:
            hit, _, triangle, distance = skin.find_nearest(Vector(sample))
            if hit is None or distance > 0.008:
                raise ValueError(f"eye stroke sample is too far from the face: {sample}")
            indices = triangles[triangle]
            moved = barycentric_transform(hit, *(positions[i] for i in indices), *(closed[i] for i in indices))
            yield moved - hit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    output = parser.add_mutually_exclusive_group()
    output.add_argument("--output", type=Path, default=OUTPUT)
    output.add_argument(
        "--brow-blink-output", "--brow-preview-output", type=Path,
        help="Export blink offsets for the upper and small brow curves",
    )
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    if args.brow_blink_output is not None:
        brows = [list(curve_samples(name)) for name in CURVES]
        args.brow_blink_output.write_bytes(
            b"".join(struct.pack("<3f", *delta) for delta in lid_deltas(brows))
        )
        return
    paths = [list(curve_samples(name)) for name in CURVES + LIDS]
    payload = b"".join(struct.pack("<3f", *sample) for path in paths for sample in path)
    payload += b"".join(struct.pack("<3f", *delta) for delta in lid_deltas(paths[len(CURVES):]))
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(paths)} curves, {SAMPLES_PER_CURVE} samples each, {len(LIDS)} with blink offsets")


if __name__ == "__main__":
    main()
