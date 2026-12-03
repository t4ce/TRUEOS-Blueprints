"""Transfer the avatar's authored closed mouth and A vowel to the native mesh."""

import argparse
import math
import struct
import sys
from pathlib import Path

sys.dont_write_bytecode = True

from build_eye_blink import ASSETS, BLINK_VERTEX, Face, lid_transfer, stock_nose_positions


ORAL_TRIANGLES = 1_696
MOUTH_SKIN_TOP_Y = 1.35
MOUTH_CORNER_ROWS = {1741, 2424}
MOUTH_CORNER_TOLERANCE = 0.00025  # Meters.
MOUTH_VERTEX = struct.Struct("<I6f")


def face_mesh(face):
    primitive = face.primitives["Face"]
    mesh_index, = (index for index, mesh in enumerate(face.document["meshes"])
                   if primitive in mesh["primitives"])
    node, = (node for node in face.document["nodes"] if node.get("mesh") == mesh_index)
    return mesh_index, face.document["meshes"][mesh_index], node


def require_head_skin(face, affected):
    _, _, node = face_mesh(face)
    bones = face.document["skins"][node["skin"]]["joints"]
    head, = (index for index, bone in enumerate(bones)
             if face.document["nodes"][bone].get("name") == "J_Bip_C_Head")
    attributes = face.primitives["Face"]["attributes"]
    joints = face.read(attributes["JOINTS_0"])
    weights = face.read(attributes["WEIGHTS_0"])
    if len(joints) != len(weights) or len(joints) != len(face.positions):
        raise ValueError("unexpected face skinning accessor lengths")
    for index in affected:
        influences = [(joint, weight) for joint, weight in zip(joints[index], weights[index], strict=True)
                      if weight != 0.0]
        if influences != [(head, 1.0)]:
            raise ValueError(f"mouth motion needs a rigid head vertex at index {index}")


def stock_deltas(source):
    mesh_index, mesh, _ = face_mesh(source)
    names = mesh["extras"]["targetNames"]
    close = names.index("Fcl_MTH_Close")
    opened = names.index("Fcl_MTH_A")
    groups = source.document["extensions"]["VRM"]["blendShapeMaster"]["blendShapeGroups"]
    vowel, = (group for group in groups if group.get("presetName") == "a")
    bind, = vowel["binds"]
    if (bind["mesh"], bind["index"], bind["weight"]) != (mesh_index, opened, 100):
        raise ValueError("expected Fcl_MTH_A as the full-strength stock A vowel")

    skin = source.primitives["Face"]
    mouth = source.primitives["FaceMouth"]
    morphs = []
    for target in (close, opened):
        accessor = skin["targets"][target]["POSITION"]
        if mouth["targets"][target]["POSITION"] != accessor:
            raise ValueError("mouth and face skin do not share the stock position morph")
        morphs.append(source.read(accessor))
    return morphs


def mouth_motion(source, target, blink_indices):
    prefix, _, _ = lid_transfer(target)
    reference = stock_nose_positions(target)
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

    stock_skin = set(source.indices("Face"))
    live_skin = {index for index in target.indices("Face")
                 if target.positions[index][1] < MOUTH_SKIN_TOP_Y}
    if live_skin - stock_skin or live_skin & oral:
        raise ValueError("unexpected native mouth-region face skin layout")

    close, opened = stock_deltas(source)
    if len(close) != len(opened) or len(close) != len(source.positions):
        raise ValueError("unexpected mouth morph accessor lengths")
    records = {index: (*close[index], *opened[index]) for index in sorted(oral | live_skin)
               if any(close[index]) or any(opened[index])}
    if not (any(any(delta[:3]) for delta in records.values())
            and any(any(delta[3:]) for delta in records.values())):
        raise ValueError("missing stock mouth motion")

    eyes = (set(source.indices("EyeIris")) | set(target.indices("EyeIris"))
            | {index for index, in source_mouth[oral_end:]}
            | {index for index, in target_mouth[oral_end:]} | blink_indices)
    if records.keys() & eyes:
        raise ValueError("mouth motion would affect eye geometry or blink offsets")
    for index, delta in records.items():
        # Keep the native bind position and use the relative stock motion.
        bind = reference.get(index, target.positions[index])
        tolerance = MOUTH_CORNER_TOLERANCE if index in MOUTH_CORNER_ROWS else 0.0
        if not math.dist(source.positions[index], bind) <= tolerance:
            raise ValueError(f"incompatible mouth bind position at vertex {index}")
        if not (math.hypot(*delta[:3]) < 0.02 and math.hypot(*delta[3:]) < 0.02):
            raise ValueError(f"invalid mouth delta at vertex {index}")
    require_head_skin(source, records)
    require_head_skin(target, records)
    return records, oral


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="the baked AvatarSample_B VRM 0.x with stock expressions")
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    parser.add_argument("--blink", type=Path, default=ASSETS / "AvatarSample_B-blink.bin")
    parser.add_argument("--output", type=Path, default=ASSETS / "AvatarSample_B-mouth.bin")
    args = parser.parse_args()
    blink_indices = {index for index, *_ in BLINK_VERTEX.iter_unpack(args.blink.read_bytes())}
    records, oral = mouth_motion(Face(args.source), Face(args.avatar), blink_indices)
    args.output.write_bytes(b"".join(MOUTH_VERTEX.pack(index, *delta) for index, delta in records.items()))
    oral_count = sum(index in oral for index in records)
    print(f"{args.output.name}: {len(records) - oral_count} face skin, {oral_count} oral vertices")


if __name__ == "__main__":
    main()
