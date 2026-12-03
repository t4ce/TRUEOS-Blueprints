"""Transfer the stock AvatarSample_B emotion morphs to native face vertices."""

import argparse
import math
import struct
import sys
from pathlib import Path

sys.dont_write_bytecode = True

from build_eye_blink import (
    ASSETS,
    LID_EDGE_MIDPOINTS,
    PREVIOUS_LID_POSITIONS,
    Face,
    float_vector,
    interpolate,
    lid_transfer,
    stock_nose_positions,
)
from build_mouth_motion import (
    MOUTH_CORNER_ROWS,
    MOUTH_CORNER_TOLERANCE,
    ORAL_TRIANGLES,
    face_mesh,
    require_head_skin,
)


PRESETS = (
    ("Happy", "Joy", "Fcl_ALL_Joy"),
    ("Angry", "Angry", "Fcl_ALL_Angry"),
    ("Sad", "Sorrow", "Fcl_ALL_Sorrow"),
    ("Relaxed", "Fun", "Fcl_ALL_Fun"),
    ("Surprised", "Surprised", "Fcl_ALL_Surprised"),
)
LID_BIND_TOLERANCE = 0.0015  # Meters.
LID_MIDPOINT_TOLERANCE = 0.00035  # Includes the edited upper-lid profile.
COUNT = struct.Struct("<I")
VERTEX = struct.Struct("<I3f")


def mean_point(first, second):
    return tuple((a + b) * 0.5 for a, b in zip(first, second, strict=True))


def face_regions(source, target, prefix):
    if len(source.positions) != prefix:
        raise ValueError("stock and native face vertex layout sizes differ")
    source.indices("FaceMouth")  # Check the face and oral primitives share attributes.
    target.indices("FaceMouth")
    source_mouth = source.read(source.primitives["FaceMouth"]["indices"])
    target_mouth = target.read(target.primitives["FaceMouth"]["indices"])
    oral_end = ORAL_TRIANGLES * 3
    oral_corners = target_mouth[:oral_end]
    if len(oral_corners) != oral_end or oral_corners != source_mouth[:oral_end]:
        raise ValueError("stock and native oral triangle indices differ")
    oral = {index for index, in oral_corners}
    if any(source.positions[index] != target.positions[index] for index in oral):
        raise ValueError("stock and native oral bind positions differ")

    skin = {index for index in target.indices("Face") if index < prefix}
    if skin - set(source.indices("Face")) or skin & oral:
        raise ValueError("native face indices lack a corresponding stock layout")
    eyes = (set(source.indices("EyeIris")) | set(target.indices("EyeIris"))
            | {index for index, in source_mouth[oral_end:]}
            | {index for index, in target_mouth[oral_end:]})
    if (skin | oral) & eyes:
        raise ValueError("native face and oral indices overlap a legacy eye primitive")
    return skin, oral


def verify_face_bind(source, positions, skin):
    for index in skin - LID_EDGE_MIDPOINTS.keys():
        stock = source.positions[index]
        native = positions[index]
        tolerance = 0.0
        if index in MOUTH_CORNER_ROWS:
            tolerance = MOUTH_CORNER_TOLERANCE
        elif index in PREVIOUS_LID_POSITIONS:
            if stock != PREVIOUS_LID_POSITIONS[index]:
                raise ValueError(f"unexpected stock eyelid bind position at vertex {index}")
            tolerance = LID_BIND_TOLERANCE
        if not math.dist(stock, native) <= tolerance:
            raise ValueError(f"incompatible face bind position at vertex {index}")
    for index, (first, second) in LID_EDGE_MIDPOINTS.items():
        if not {index, first, second} <= skin:
            raise ValueError(f"missing refined eyelid edge at vertex {index}")
        midpoint = mean_point(positions[first], positions[second])
        if not math.dist(positions[index], midpoint) <= LID_MIDPOINT_TOLERANCE:
            raise ValueError(f"refined eyelid vertex {index} no longer matches its edge")


def stock_presets(source):
    mesh_index, mesh, _ = face_mesh(source)
    names = mesh["extras"]["targetNames"]
    groups = source.document["extensions"]["VRM"]["blendShapeMaster"]["blendShapeGroups"]
    bindings = {group["name"]: group for group in groups}
    skin = source.primitives["Face"]
    mouth = source.primitives["FaceMouth"]
    for label, group_name, name in PRESETS:
        group = bindings[group_name]
        index = names.index(name)
        bind, = group["binds"]
        if (bind["mesh"], bind["index"], bind["weight"]) != (mesh_index, index, 100):
            raise ValueError(f"expected the full-strength stock {label} preset")
        accessor = skin["targets"][index]["POSITION"]
        if mouth["targets"][index]["POSITION"] != accessor:
            raise ValueError(f"face skin and oral geometry do not share the {label} morph")
        deltas = source.read(accessor)
        if len(deltas) != len(source.positions):
            raise ValueError(f"unexpected stock {label} morph length")
        yield label, deltas


def face_expressions(source, target):
    prefix, moved, added = lid_transfer(target)
    skin, oral = face_regions(source, target, prefix)
    reference = moved | stock_nose_positions(target)
    positions = [reference.get(index, point) for index, point in enumerate(target.positions[:prefix])]
    verify_face_bind(source, positions, skin)
    indices = sorted(skin | oral)

    groups = []
    for label, deltas in stock_presets(source):
        for index, (first, second) in LID_EDGE_MIDPOINTS.items():
            # The native row was repurposed. Interpolate the donor edge
            # displacement and retain the current sculpted bind position.
            deltas[index] = mean_point(deltas[first], deltas[second])
        records = {index: deltas[index] for index in indices if any(deltas[index])}
        for index, (first, second, amount) in added.items():
            delta = interpolate(float_vector(deltas[first]), float_vector(deltas[second]), amount)
            if any(delta):
                records[index] = delta
        if not records or not all(0 < math.hypot(*delta) < 0.04 for delta in records.values()):
            raise ValueError(f"missing or invalid {label} offsets")
        groups.append(records)

    affected = set().union(*groups)
    require_head_skin(source, affected - LID_EDGE_MIDPOINTS.keys() - added.keys())
    require_head_skin(target, affected)
    return groups


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="the baked AvatarSample_B VRM 0.x with stock expressions")
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    parser.add_argument("--output", type=Path, default=ASSETS / "AvatarSample_B-expressions.bin")
    args = parser.parse_args()
    groups = face_expressions(Face(args.source), Face(args.avatar))
    data = bytearray()
    for (label, _, _), records in zip(PRESETS, groups, strict=True):
        data.extend(COUNT.pack(len(records)))
        data.extend(b"".join(VERTEX.pack(index, *delta) for index, delta in sorted(records.items())))
        print(f"{label}: {len(records)} vertices")
    args.output.write_bytes(data)


if __name__ == "__main__":
    main()
