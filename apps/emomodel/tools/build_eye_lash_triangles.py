"""Bake the authored lower lash triangles into avatar bind coordinates.

Run with Blender: blender -b --disable-autoexec final-source.blend \
    --python-exit-code 1 --python tools/build_eye_lash_triangles.py
"""

import argparse
import math
from pathlib import Path
import struct
import sys

import bpy


OUTPUT = Path(__file__).resolve().parents[1] / "assets" / "eye-lash-triangles.bin"
OBJECTS = ("EyeLTri", "EyeRTri")
TRIANGLES_PER_EYE = 5


def triangle_points(name, depsgraph):
    obj = bpy.data.objects.get(name)
    if obj is None or obj.type != "MESH":
        raise ValueError(f"expected a mesh named {name}")
    evaluated = obj.evaluated_get(depsgraph)
    mesh = evaluated.to_mesh(depsgraph=depsgraph)
    try:
        faces = [tuple(face.vertices) for face in mesh.polygons]
        if (
            len(faces) != TRIANGLES_PER_EYE
            or any(len(face) != 3 for face in faces)
            or len(mesh.vertices) != 3 * TRIANGLES_PER_EYE
            or sorted(index for face in faces for index in face) != list(range(len(mesh.vertices)))
        ):
            raise ValueError(f"expected {name} to contain five independent triangles")
        transform = evaluated.matrix_world
        determinant = transform.to_3x3().determinant()
        if not math.isfinite(determinant) or determinant == 0.0:
            raise ValueError(f"invalid transform on {name}")
        for a, b, c in faces:
            # EyeRTri mirrors the mesh by its object transform.
            if determinant < 0.0:
                b, c = c, b
            world = [transform @ mesh.vertices[index].co for index in (a, b, c)]
            if not all(math.isfinite(value) for point in world for value in point):
                raise ValueError(f"nonfinite triangle on {name}")
            normal = (world[1] - world[0]).cross(world[2] - world[0])
            if normal.y <= 0.0:
                raise ValueError(f"degenerate or backward triangle on {name}")
            for x, y, z in world:
                yield x, z, -y
    finally:
        evaluated.to_mesh_clear()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    depsgraph = bpy.context.evaluated_depsgraph_get()
    payload = b"".join(
        struct.pack("<3f", *point) for name in OBJECTS for point in triangle_points(name, depsgraph)
    )
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {TRIANGLES_PER_EYE} triangles per eye, {len(payload)} bytes")


if __name__ == "__main__":
    main()
