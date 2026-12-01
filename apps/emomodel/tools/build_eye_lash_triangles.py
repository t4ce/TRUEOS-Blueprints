"""Bake the authored lower lash triangles and their face skin attachments.

Run with Blender: blender -b --disable-autoexec source/AvatarSample_B.blend \
    --python-exit-code 1 --python tools/build_eye_lash_triangles.py
"""

import argparse
import math
from pathlib import Path
import struct
import sys

import bpy


TOOL_DIR = Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(TOOL_DIR))
from prune_generated_short_hair import read_accessor, read_glb


ASSETS = TOOL_DIR.parent / "assets"
OUTPUT = ASSETS / "eye-lash-triangles.bin"
FACE_SKIN = "N00_000_00_Face_00_SKIN (Instance)"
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


def face_triangles(avatar):
    document, binary = read_glb(avatar.read_bytes())
    (face,) = (
        part
        for mesh in document["meshes"]
        for part in mesh["primitives"]
        if document["materials"][part["material"]]["name"] == FACE_SKIN
    )
    _, xyz_layout, xyz = read_accessor(document, binary, face["attributes"]["POSITION"])
    _, index_layout, index_rows = read_accessor(document, binary, face["indices"])
    positions = list(xyz_layout.iter_unpack(xyz))
    indices = [index for (index,) in index_layout.iter_unpack(index_rows)]
    corners = zip(indices[::3], indices[1::3], indices[2::3], strict=True)
    return [(triangle, tuple(positions[index] for index in triangle)) for triangle in corners]


def skin_attachment(point, triangles):
    x, y, z = point
    front = None
    for triangle, ((ax, ay, az), (bx, by, bz), (cx, cy, cz)) in triangles:
        if not (min(ax, bx, cx) <= x <= max(ax, bx, cx) and min(ay, by, cy) <= y <= max(ay, by, cy)):
            continue
        denominator = (by - cy) * (ax - cx) + (cx - bx) * (ay - cy)
        if abs(denominator) < 1e-10:
            continue
        u = ((by - cy) * (x - cx) + (cx - bx) * (y - cy)) / denominator
        v = ((cy - ay) * (x - cx) + (ax - cx) * (y - cy)) / denominator
        w = 1.0 - u - v
        if min(u, v, w) < -1e-6:
            continue
        depth = az * u + bz * v + cz * w
        if front is None or depth < front[0]:
            front = (depth, *triangle, u, v)
    if front is None or not all(math.isfinite(value) for value in front) or front[0] <= z:
        raise ValueError(f"lash point {point} is unsupported in front of the face skin")
    return front[1:]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    depsgraph = bpy.context.evaluated_depsgraph_get()
    triangles = face_triangles(args.avatar)
    payload = b"".join(
        struct.pack("<3fIIIff", *point, *skin_attachment(point, triangles))
        for name in OBJECTS
        for point in triangle_points(name, depsgraph)
    )
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {TRIANGLES_PER_EYE} triangles per eye, {len(payload)} bytes")


if __name__ == "__main__":
    main()
