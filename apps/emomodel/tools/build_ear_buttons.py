"""Export the ear button centers from the Blender buttons collection.

Run with Blender
    blender -b --disable-autoexec source/AvatarSample_B.blend \
        --python-exit-code 1 --python tools/build_ear_buttons.py
"""

import argparse
import math
from pathlib import Path
import struct
import sys

import bpy


OUTPUT = Path(__file__).resolve().parents[1] / "assets" / "AvatarSample_B-ear-buttons.bin"
POINT = struct.Struct("<3f")


def button_points():
    collection = bpy.data.collections.get("buttons")
    if collection is None:
        raise ValueError("missing Blender buttons collection")
    meshes = [obj for obj in collection.objects if obj.type == "MESH"]
    if len(meshes) != 1:
        raise ValueError("expected one mesh in the Blender buttons collection")
    (obj,) = meshes
    if obj.mode == "EDIT":
        obj.update_from_editmode()
    mesh = obj.data
    if not mesh.vertices or mesh.edges or mesh.polygons:
        raise ValueError("ear button mesh must contain only isolated vertices")
    for vertex in mesh.vertices:
        x, y, z = obj.matrix_world @ vertex.co
        if not all(math.isfinite(value) for value in (x, y, z)):
            raise ValueError("nonfinite ear button center")
        yield x, z, -y


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    payload = b"".join(POINT.pack(*point) for point in button_points())
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(payload) // POINT.size} ear buttons, {len(payload)} bytes")


if __name__ == "__main__":
    main()
