"""Transfer AvatarSample_B's stock E, I, O, and U morphs to the native mesh."""

import argparse
import math
import struct
import sys
from pathlib import Path

sys.dont_write_bytecode = True

from build_eye_blink import native_axes, stock_nose_positions
from build_mouth_motion import (
    ASSETS,
    MOUTH_CORNER_ROWS,
    MOUTH_CORNER_TOLERANCE,
    MOUTH_SKIN_TOP_Y,
    MOUTH_VERTEX,
    ORAL_TRIANGLES,
    Face,
    face_mesh,
    require_head_skin,
)


PRESETS = (("A", "aa"), ("E", "ee"), ("I", "ih"), ("O", "oh"), ("U", "ou"))
POSITION_TOLERANCE = 0.000001  # Meters, allowing for the original axis bake.
VOWEL_VERTEX = struct.Struct("<I12f")
ZERO = (0.0, 0.0, 0.0)


def stock_shapes(source):
    mesh_index, mesh, _ = face_mesh(source)
    names = mesh["extras"]["targetNames"]
    presets = source.document["extensions"]["VRMC_vrm"]["expressions"]["preset"]
    skin = source.primitives["Face"]
    mouth = source.primitives["FaceMouth"]
    for name, preset in (("Close", None), *PRESETS):
        index = names.index(f"Fcl_MTH_{name}")
        if preset is not None:
            bind, = presets[preset]["morphTargetBinds"]
            node = source.document["nodes"][bind["node"]]
            if (node.get("mesh"), bind["index"], bind["weight"]) != (mesh_index, index, 1):
                raise ValueError(f"expected the full-strength stock {name} vowel")
        accessor = skin["targets"][index]["POSITION"]
        if mouth["targets"][index]["POSITION"] != accessor:
            raise ValueError(f"face skin and oral geometry do not share the {name} morph")
        deltas = [native_axes(delta) for delta in source.read(accessor)]
        if len(deltas) != len(source.positions):
            raise ValueError(f"unexpected stock {name} morph length")
        yield deltas


def transfer_vowels(source, target, closed_a):
    closed, opened, *vowels = stock_shapes(source)
    reference = stock_nose_positions(target)
    positions = [native_axes(point) for point in source.positions]
    mouth_indices = target.read(target.primitives["FaceMouth"]["indices"])
    oral_end = ORAL_TRIANGLES * 3
    oral = {index for index, in mouth_indices[:oral_end]}
    skin = {index for index in target.indices("Face")
            if target.positions[index][1] < MOUTH_SKIN_TOP_Y}
    eyes = set(target.indices("EyeIris")) | {index for index, in mouth_indices[oral_end:]}
    if oral & skin or (oral | skin) & eyes or closed_a.keys() - (oral | skin):
        raise ValueError("unexpected native mouth-region layout")

    records = {}
    affected_source = set()
    for region, indices in (("Face", skin), ("FaceMouth", oral)):
        source_indices = source.indices(region)
        for index in indices:
            point = reference.get(index, target.positions[index])
            tolerance = (MOUTH_CORNER_TOLERANCE if index in MOUTH_CORNER_ROWS
                         else POSITION_TOLERANCE)
            old_closed, old_a = closed_a.get(index, (ZERO, ZERO))
            # Use the known close and A offsets to distinguish coincident seams
            # and the mouth corners sculpted in the native bind pose.
            matches = [(math.dist(point, positions[donor]), donor) for donor in source_indices
                       if math.dist(point, positions[donor]) <= tolerance
                       and math.dist(closed[donor], old_closed) <= POSITION_TOLERANCE
                       and math.dist(opened[donor], old_a) <= POSITION_TOLERANCE]
            if not matches:
                raise ValueError(f"missing compatible stock mouth donor for vertex {index}")
            _, donor = min(matches)
            offsets = [vowel[donor] for vowel in vowels]
            if any(math.dist(vowel[other], delta) > POSITION_TOLERANCE
                   for _, other in matches
                   for vowel, delta in zip(vowels, offsets, strict=True)):
                raise ValueError(f"ambiguous vowel offsets at vertex {index}")
            if any(any(delta) for delta in offsets):
                if not all(math.hypot(*delta) < 0.025 for delta in offsets):
                    raise ValueError(f"invalid vowel offset at vertex {index}")
                records[index] = offsets
                affected_source.add(donor)
    require_head_skin(source, affected_source)
    require_head_skin(target, records)
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="the official AvatarSample_B VRM 1.0")
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    parser.add_argument("--mouth", type=Path, default=ASSETS / "AvatarSample_B-mouth.bin")
    parser.add_argument("--output", type=Path, default=ASSETS / "AvatarSample_B-vowels.bin")
    args = parser.parse_args()
    closed_a = {index: ((cx, cy, cz), (ax, ay, az)) for index, cx, cy, cz, ax, ay, az
                in MOUTH_VERTEX.iter_unpack(args.mouth.read_bytes())}
    records = transfer_vowels(Face(args.source), Face(args.avatar), closed_a)
    args.output.write_bytes(b"".join(VOWEL_VERTEX.pack(index, *(value for delta in deltas
                                                                for value in delta))
                                     for index, deltas in sorted(records.items())))
    print(f"{args.output.name}: {len(records)} vertices")


if __name__ == "__main__":
    main()
