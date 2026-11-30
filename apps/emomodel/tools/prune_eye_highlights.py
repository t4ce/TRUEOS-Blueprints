"""Drop the old brow strokes from AvatarSample_B's Eye highlights indices."""

import argparse
from pathlib import Path
import sys

sys.dont_write_bytecode = True

from prune_generated_short_hair import read_accessor, read_glb, replace_accessor, write_glb


EYE_HIGHLIGHT = "N00_000_00_EyeHighlight_00_EYE (Instance)"
# Matched against the faces retained in the authored Blender Eye highlights object.
REMOVED_STROKES = range(117, 151)
SOURCE_TRIANGLES = 384


def prune(document, binary):
    (primitive,) = (
        part
        for mesh in document["meshes"]
        for part in mesh["primitives"]
        if document["materials"][part["material"]]["name"] == EYE_HIGHLIGHT
    )
    accessor, layout, rows = read_accessor(document, binary, primitive["indices"])
    corners = [index for (index,) in layout.iter_unpack(rows)]
    triangles = list(zip(corners[::3], corners[1::3], corners[2::3], strict=True))
    if len(triangles) != SOURCE_TRIANGLES:
        raise ValueError("unexpected unpruned Eye highlights topology")

    _, uv_layout, uv_rows = read_accessor(document, binary, primitive["attributes"]["TEXCOORD_0"])
    uv = list(uv_layout.iter_unpack(uv_rows))
    old_brows = [
        index
        for index, triangle in enumerate(triangles)
        if all(u > 0.5 and v < 0.5 for u, v in (uv[corner] for corner in triangle))
    ]
    if old_brows != list(REMOVED_STROKES):
        raise ValueError("Eye highlights does not match the authored brow removal")

    # Keep every vertex accessor and surviving triangle in place.
    triangle_bytes = 3 * layout.size
    payload = bytes(rows[: REMOVED_STROKES.start * triangle_bytes]) + bytes(
        rows[REMOVED_STROKES.stop * triangle_bytes :]
    )
    replacements = {}
    replace_accessor(replacements, accessor, layout, payload)
    return replacements


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="AvatarSample_B.glb with the old brow strokes")
    parser.add_argument("output", type=Path, help="GLB to use before regenerating the eye cutout")
    args = parser.parse_args()
    document, binary = read_glb(args.source.read_bytes())
    write_glb(document, binary, prune(document, binary), args.output)
    print(f"{args.output.name}: removed {len(REMOVED_STROKES)} Eye highlights triangles")


if __name__ == "__main__":
    main()
