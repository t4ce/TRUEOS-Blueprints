"""Transfer Blender's named mouth parts to the native oral triangle order."""

import argparse
import sys
from pathlib import Path

import bpy

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from build_eye_blink import ASSETS, Face
from build_mouth_motion import ORAL_TRIANGLES


EXCLUDED = 3
PART_LABELS = {
    "Mouth": 0,
    "theeth1": 1,
    "theeth2": 1,
    "theeth3": 1,
    "theeth4": 1,
    "tongue": 2,
    "eventual remove": EXCLUDED,
}
PART_COUNTS = (480, 768, 224, 224)
OUTPUT = ASSETS / "AvatarSample_B-mouth-parts.bin"


def triangle_key(first, second, third):
    # Allow cyclic rotation of the three corners while preserving winding.
    return min((first, second, third), (second, third, first), (third, first, second))


def authored_parts():
    objects = bpy.data.collections["mouth"].all_objects
    if set(objects.keys()) != PART_LABELS.keys():
        raise ValueError(f"unexpected objects in mouth collection: {sorted(objects.keys())}")
    parts = {}
    for name, label in PART_LABELS.items():
        obj = objects[name]
        if obj.type != "MESH":
            raise ValueError(f"expected a mesh for mouth part {name}")
        positions = [(p.x, p.z, -p.y) for p in (obj.matrix_world @ v.co for v in obj.data.vertices)]
        obj.data.calc_loop_triangles()
        for triangle in obj.data.loop_triangles:
            key = triangle_key(*(positions[index] for index in triangle.vertices))
            if key in parts:
                raise ValueError(f"ambiguous authored triangle in mouth part {name}")
            parts[key] = label
    return parts


def bake(face, authored):
    face.indices("FaceMouth")  # Check that the primitive shares the face positions.
    mouth = face.primitives["FaceMouth"]
    corners = [index for index, in face.read(mouth["indices"])[:ORAL_TRIANGLES * 3]]
    if len(corners) != ORAL_TRIANGLES * 3:
        raise ValueError("native avatar is missing oral triangles")

    labels = bytearray()
    live_labels = {}
    for index, triangle in enumerate(zip(corners[::3], corners[1::3], corners[2::3], strict=True)):
        key = triangle_key(*(face.positions[vertex] for vertex in triangle))
        if key not in authored:
            raise ValueError(f"native oral triangle {index} has no matching authored triangle")
        label = authored.pop(key)
        if label != EXCLUDED:
            for vertex in triangle:
                if live_labels.setdefault(vertex, label) != label:
                    raise ValueError(f"native oral vertex {vertex} spans multiple live mouth parts")
        labels.append(label)
    if authored:
        raise ValueError(f"{len(authored)} authored mouth triangles are absent from the native mesh")
    counts = tuple(labels.count(label) for label in range(len(PART_COUNTS)))
    if counts != PART_COUNTS:
        raise ValueError(f"unexpected mouth part triangle counts: {counts}")
    return labels


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else [])
    labels = bake(Face(args.avatar), authored_parts())
    args.output.write_bytes(labels)
    print(f"{args.output.name}: {len(labels)} oral triangles, {PART_COUNTS} by label", flush=True)


if __name__ == "__main__":
    main()
