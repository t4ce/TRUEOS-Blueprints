"""Bake the authored EyeR and EyeL NURBS panels for the live avatar.

Run with Blender: blender -b --disable-autoexec source/AvatarSample_B.blend \
    --python-exit-code 1 --python tools/build_eye_surfaces.py
"""

import argparse
import math
import struct
import sys
from pathlib import Path

import bpy


GRID_SIZE = 16
VERTEX_COUNT = GRID_SIZE * GRID_SIZE
TRIANGLE_COUNT = 2 * (GRID_SIZE - 1) ** 2
UV_TOLERANCE = 1e-6
ASSET = Path(__file__).resolve().parents[1] / "assets" / "eye-surfaces.bin"


def native_position(point):
    return point.x, point.z, -point.y


def bake_surface(name, depsgraph):
    obj = bpy.data.objects.get(name)
    if obj is None or obj.type != "SURFACE" or len(obj.data.splines) != 1:
        raise ValueError(f"expected a single NURBS surface named {name}")
    if obj.data.splines[0].type != "NURBS":
        raise ValueError(f"expected {name} to be NURBS")

    evaluated = obj.evaluated_get(depsgraph)
    mesh = evaluated.to_mesh(preserve_all_data_layers=True, depsgraph=depsgraph)
    try:
        mesh.calc_loop_triangles()
        if len(mesh.vertices) != VERTEX_COUNT or len(mesh.loop_triangles) != TRIANGLE_COUNT:
            raise ValueError(f"expected {name} to evaluate to a {GRID_SIZE} by {GRID_SIZE} grid")
        if len(mesh.polygons) != TRIANGLE_COUNT // 2 or any(
            polygon.loop_total != 4 for polygon in mesh.polygons
        ):
            raise ValueError(f"expected a quad surface for {name}")

        positions = [native_position(evaluated.matrix_world @ vertex.co) for vertex in mesh.vertices]
        if not all(math.isfinite(component) for point in positions for component in point):
            raise ValueError(f"invalid evaluated position on {name}")
        if any(
            positions[row * GRID_SIZE][0] >= positions[row * GRID_SIZE + GRID_SIZE - 1][0]
            for row in range(GRID_SIZE)
        ) or any(
            positions[column][1] <= positions[(GRID_SIZE - 1) * GRID_SIZE + column][1]
            for column in range(GRID_SIZE)
        ):
            raise ValueError(f"unexpected facing UV orientation on {name}")

        layer = mesh.uv_layers.active
        if layer is None:
            raise ValueError(f"missing evaluated UV layer on {name}")
        vertex_uvs = [None] * VERTEX_COUNT
        for loop in mesh.loops:
            at = loop.vertex_index
            uv = layer.uv[loop.index].vector
            # Blender orders the patch axes vertical first. In bind space, use
            # horizontal toward +X and vertical down the face.
            facing_uv = (uv.y, uv.x)
            row, column = divmod(at, GRID_SIZE)
            expected = (column / (GRID_SIZE - 1), row / (GRID_SIZE - 1))
            if not all(
                math.isclose(actual, target, rel_tol=0.0, abs_tol=UV_TOLERANCE)
                for actual, target in zip(facing_uv, expected)
            ):
                raise ValueError(f"unexpected evaluated UV at {name} vertex {at}")
            if vertex_uvs[at] is not None and not all(
                math.isclose(actual, prior, rel_tol=0.0, abs_tol=UV_TOLERANCE)
                for actual, prior in zip(facing_uv, vertex_uvs[at])
            ):
                raise ValueError(f"UV split at {name} vertex {at}")
            vertex_uvs[at] = facing_uv

        if any(uv is None for uv in vertex_uvs):
            raise ValueError(f"unreferenced vertex on {name}")
        triangles = [tuple(triangle.vertices) for triangle in mesh.loop_triangles]
        for triangle in triangles:
            a, b, c = (positions[index] for index in triangle)
            cross_z = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
            if cross_z >= 0.0:
                raise ValueError(f"degenerate or backward triangle {triangle} on {name}")

        vertex_bytes = b"".join(
            struct.pack("<5f", *position, *uv) for position, uv in zip(positions, vertex_uvs)
        )
        index_bytes = b"".join(struct.pack("<3H", *triangle) for triangle in triangles)
        return vertex_bytes + index_bytes
    finally:
        evaluated.to_mesh_clear()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ASSET)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    depsgraph = bpy.context.evaluated_depsgraph_get()
    # Each eye stores 256 position/UV records followed by 450 local triangles.
    asset = b"".join(bake_surface(name, depsgraph) for name in ("EyeR", "EyeL"))
    args.output.write_bytes(asset)
    print(f"Wrote {len(asset)} bytes to {args.output}", flush=True)


if __name__ == "__main__":
    main()
