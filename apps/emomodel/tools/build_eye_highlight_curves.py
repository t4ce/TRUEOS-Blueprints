"""Bake the authored eye strokes into avatar bind coordinates.

Run with Blender: blender -b --disable-autoexec final-source.blend \
    --python-exit-code 1 --python tools/build_eye_highlight_curves.py
"""

import argparse
import math
from pathlib import Path
import struct
import sys

import bpy
from mathutils.geometry import interpolate_bezier


OUTPUT = Path(__file__).resolve().parents[1] / "assets" / "eye-highlight-curves.bin"
CURVES = ("EyeLCurve", "EyeRCurve", "EyeLTriSmallBrow", "EyeRTriSmallBrow")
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    payload = b"".join(
        struct.pack("<3f", *sample) for name in CURVES for sample in curve_samples(name)
    )
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(CURVES)} curves, {SAMPLES_PER_CURVE} samples each")


if __name__ == "__main__":
    main()
