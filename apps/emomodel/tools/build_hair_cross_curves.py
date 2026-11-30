"""Export the six paths in Blender's cross collection to avatar bind coordinates."""

import argparse
from pathlib import Path
import struct
import sys

import bpy
from mathutils.geometry import interpolate_bezier


OUTPUT = Path(__file__).resolve().parents[1] / "assets" / "hair-cross-curves.bin"
CURVES = ("c1", "c12", "c2", "c22", "c3", "c32")
SAMPLES_PER_CURVE = 7


def curve_samples(obj):
    if obj.type != "CURVE" or len(obj.data.splines) != 1:
        raise ValueError(f"{obj.name} must contain one curve")
    spline = obj.data.splines[0]
    if spline.type != "BEZIER" or spline.use_cyclic_u or len(spline.bezier_points) != 2:
        raise ValueError(f"{obj.name} must contain two open Bézier anchors")

    start, end = spline.bezier_points
    points = interpolate_bezier(
        start.co, start.handle_right, end.handle_left, end.co, SAMPLES_PER_CURVE
    )
    for point in (*points[:-1], end.co):
        x, y, z = obj.matrix_world @ point
        yield x, z, -y


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else [])
    collection = bpy.data.collections["cross"]
    payload = bytearray()
    for name in CURVES:
        for point in curve_samples(collection.all_objects[name]):
            payload.extend(struct.pack("<3f", *point))
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(CURVES)} curves, {len(payload)} bytes")


if __name__ == "__main__":
    main()
