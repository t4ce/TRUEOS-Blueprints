"""Bake the five face-star outlines and their face skin attachments.

Run with Blender:
    blender -b --disable-autoexec source/AvatarSample_B.blend \
        --python-exit-code 1 --python tools/build_face_stars.py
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
from build_eye_lash_triangles import ASSETS, face_triangles, skin_attachment


COLLECTION = "face-stars"
STARS = (
    ("star1pink", 0),
    ("star1blue", 1),
    ("star2pink", 0),
    ("star3pink", 0),
    ("star2blue", 1),
)
POINTS_PER_STAR = 10
ATTACHMENT = struct.Struct("<3fIIIff")
OUTPUT = ASSETS / "AvatarSample_B-face-stars.bin"
HAIR_IMAGE_SIZE = (1146, 2048)
# Pixel coordinates from the top left of the original packed Hair atlas.
HAIR_SWATCHES = ((137, 1794), (193, 1794))


def hair_swatches():
    obj = bpy.data.objects.get("Short Hair but not")
    if obj is None or obj.type != "MESH":
        raise ValueError("missing Short Hair but not mesh")
    images = {
        node.image
        for slot in obj.material_slots
        if slot.material is not None and slot.material.node_tree is not None
        for node in slot.material.node_tree.nodes
        if node.type == "TEX_IMAGE" and node.image is not None and node.image.name == "Hair"
    }
    if len(images) != 1:
        raise ValueError("expected one Hair image attached to the Short Hair but not mesh")
    (image,) = images
    width, height = image.size
    if (
        (width, height) != HAIR_IMAGE_SIZE
        or image.is_float
        or image.channels != 4
        or image.colorspace_settings.name != "sRGB"
        or image.packed_file is None
    ):
        raise ValueError("expected the packed byte sRGB Hair atlas")
    swatches = []
    for x, y in HAIR_SWATCHES:
        # Blender exposes the byte image's stored channel values from the bottom row.
        offset = ((height - 1 - y) * width + x) * 4
        swatches.append(bytes(round(value * 255) for value in image.pixels[offset : offset + 3]))
    return swatches


def outline(obj):
    splines = obj.data.splines if obj is not None and obj.type == "CURVE" else ()
    if len(splines) != 1:
        raise ValueError(f"expected one face-star curve, got {obj}")
    spline = splines[0]
    points = tuple(spline.bezier_points)
    if spline.type != "BEZIER" or not spline.use_cyclic_u or len(points) != POINTS_PER_STAR:
        raise ValueError(f"{obj.name} must contain ten closed Bézier segments")

    # The anchors make a circle. Alternating cubic extrema at t=1/2 give the
    # five points and five inner corners of the drawn star.
    boundary = []
    for start, end in zip(points, points[1:] + points[:1], strict=True):
        midpoint = (start.co + 3 * start.handle_right + 3 * end.handle_left + end.co) / 8
        x, y, z = obj.matrix_world @ midpoint
        boundary.append((x, z, -y))
    if not all(math.isfinite(value) for point in boundary for value in point):
        raise ValueError(f"nonfinite star perimeter for {obj.name}")
    center = tuple(math.fsum(axis) / POINTS_PER_STAR for axis in zip(*boundary, strict=True))
    radii = [math.dist(center, point) for point in boundary]
    if radii[0] > radii[1]:
        boundary = boundary[1:] + boundary[:1]
        radii = radii[1:] + radii[:1]
    for inner in range(0, POINTS_PER_STAR, 2):
        if not radii[inner] < min(radii[inner - 1], radii[inner + 1]):
            raise ValueError(f"{obj.name} does not alternate between inner corners and tips")

    # The avatar faces -Z, so clockwise projected XY faces forward.
    area = math.fsum(
        a[0] * b[1] - a[1] * b[0]
        for a, b in zip(boundary, boundary[1:] + boundary[:1], strict=True)
    )
    if area > 0:
        boundary[1:] = reversed(boundary[1:])
    wedges = [(i, i + 1, (i + 2) % POINTS_PER_STAR) for i in range(0, POINTS_PER_STAR, 2)]
    center_fill = [(0, i, i + 2) for i in range(2, POINTS_PER_STAR - 2, 2)]
    for i, j, k in wedges + center_fill:
        a, b, c = boundary[i], boundary[j], boundary[k]
        cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
        if cross >= 0:
            raise ValueError(f"forward-facing star wedges could not be formed for {obj.name}")
    return boundary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else [])
    stars = bpy.data.collections.get(COLLECTION)
    if stars is None:
        raise ValueError(f"missing Blender collection {COLLECTION}")
    triangles = face_triangles(args.avatar)
    pink, blue = hair_swatches()
    payload = bytearray(pink + blue + bytes(slot for _, slot in STARS))
    for name, _ in STARS:
        for point in outline(stars.objects.get(name)):
            payload.extend(ATTACHMENT.pack(*point, *skin_attachment(point, triangles)))
    args.output.write_bytes(payload)
    print(f"{args.output.name}: {len(STARS)} face stars, {len(payload)} bytes")


if __name__ == "__main__":
    main()
