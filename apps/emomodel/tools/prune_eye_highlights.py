"""Match the authored Eye highlights mesh to AvatarSample_B.

Run with Blender: blender -b --disable-autoexec final-source.blend \
    --python-exit-code 1 --python tools/prune_eye_highlights.py -- source.glb output.glb
"""

import argparse
from itertools import product
from math import dist
from pathlib import Path
import sys

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from prune_generated_short_hair import read_accessor, read_glb, replace_accessor, write_glb


EYE_HIGHLIGHT = "N00_000_00_EyeHighlight_00_EYE (Instance)"
POSITION_TOLERANCE = 2e-6


def authored_topology():
    import bpy

    eye = bpy.data.objects.get("Eye highlights")
    if eye is None or eye.type != "MESH":
        raise ValueError("expected the authored Eye highlights mesh")
    mesh = eye.data
    mesh.calc_loop_triangles()
    positions = [(x, z, -y) for x, y, z in (eye.matrix_world @ vertex.co for vertex in mesh.vertices)]
    return positions, [tuple(triangle.vertices) for triangle in mesh.loop_triangles]


def prune(document, binary, authored_positions, authored_triangles):
    (primitive,) = (
        part
        for mesh in document["meshes"]
        for part in mesh["primitives"]
        if document["materials"][part["material"]]["name"] == EYE_HIGHLIGHT
    )
    accessor, layout, rows = read_accessor(document, binary, primitive["indices"])
    corners = [index for (index,) in layout.iter_unpack(rows)]
    triangles = list(zip(corners[::3], corners[1::3], corners[2::3], strict=True))
    source_faces = {tuple(sorted(triangle)): i for i, triangle in enumerate(triangles)}
    if len(source_faces) != len(triangles) or not authored_triangles:
        raise ValueError("duplicate or empty Eye highlights topology")

    _, xyz_layout, xyz_rows = read_accessor(document, binary, primitive["attributes"]["POSITION"])
    positions = list(xyz_layout.iter_unpack(xyz_rows))
    sources = set(corners)
    if any(index >= len(positions) for index in sources):
        raise ValueError("Eye highlights index outside its source positions")
    candidates = [
        [index for index in sources if dist(point, positions[index]) <= POSITION_TOLERANCE]
        for point in authored_positions
    ]
    retained = set()
    for triangle in authored_triangles:
        matches = {
            source_faces[key]
            for triangle_vertices in product(*(candidates[index] for index in triangle))
            if (key := tuple(sorted(triangle_vertices))) in source_faces
        }
        if len(matches) != 1 or matches & retained:
            raise ValueError(f"authored Eye highlights triangle has no unique GLB match: {triangle}")
        retained.update(matches)

    # Keep the original winding, order, and all shared vertex accessors.
    triangle_bytes = 3 * layout.size
    payload = b"".join(
        rows[index * triangle_bytes : (index + 1) * triangle_bytes]
        for index in sorted(retained)
    )
    replacements = {}
    replace_accessor(replacements, accessor, layout, payload)
    return replacements, len(triangles) - len(retained)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="AvatarSample_B.glb with the original eye overlay")
    parser.add_argument("output", type=Path, help="GLB to use before regenerating the eye cutout")
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else sys.argv[1:]
    args = parser.parse_args(argv)
    document, binary = read_glb(args.source.read_bytes())
    replacements, removed = prune(document, binary, *authored_topology())
    write_glb(document, binary, replacements, args.output)
    print(f"{args.output.name}: removed {removed} Eye highlights triangles")


if __name__ == "__main__":
    main()
