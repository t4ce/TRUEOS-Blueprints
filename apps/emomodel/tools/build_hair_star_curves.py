"""Export the three authored hair stars in avatar bind coordinates."""

import argparse
from pathlib import Path
import struct
import sys

import bpy
from mathutils import Vector
from mathutils.geometry import interpolate_bezier


OUTPUT = Path(__file__).resolve().parents[1] / "assets" / "hair-star-curves.bin"
SAMPLES_PER_SEGMENT = 6


def bind_vector(value):
    x, y, z = value
    return x, z, -y


def star_data(obj):
    if obj.type != "CURVE" or len(obj.data.splines) != 1:
        raise ValueError(f"{obj.name} must contain one curve")
    spline = obj.data.splines[0]
    if spline.type != "BEZIER" or not spline.use_cyclic_u or len(spline.bezier_points) != 10:
        raise ValueError(f"{obj.name} must contain ten closed Bézier anchors")

    matrix = obj.matrix_world
    normal = matrix.col[0].to_3d().cross(matrix.col[1].to_3d()).normalized()
    outward = Vector((matrix.translation.x, matrix.translation.y, 0))
    if normal.dot(outward) < 0.0:
        normal.negate()
    yield bind_vector(normal)

    points = list(spline.bezier_points)
    for start, end in zip(points, points[1:] + points[:1], strict=True):
        segment = interpolate_bezier(
            start.co, start.handle_right, end.handle_left, end.co, SAMPLES_PER_SEGMENT + 1
        )
        for point in segment[:-1]:
            yield bind_vector(matrix @ point)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else [])
    payload = bytearray()
    for name in ("Star1", "Star2", "Star3"):
        normal, *centers = star_data(bpy.data.objects[name])
        for vector in (normal, *centers):
            payload.extend(struct.pack("<3f", *vector))
        print(f"{name}: {len(centers)} samples at the authored transform")
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(payload)} bytes")


if __name__ == "__main__":
    main()
