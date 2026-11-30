"""Transfer AvatarSample_B's authored blink to the native face vertex indices."""

import argparse
import math
import struct
import sys
from pathlib import Path

sys.dont_write_bytecode = True

from prune_generated_short_hair import read_accessor, read_glb


ASSETS = Path(__file__).resolve().parents[1] / "assets"
POSITION_TOLERANCE = 1e-6
UV_TOLERANCE = 1e-6
CUTOUT_VERTEX = struct.Struct("<3I4f")
BLINK_VERTEX = struct.Struct("<I3f")


class Face:
    def __init__(self, path, authored=False):
        self.document, self.binary = read_glb(path.read_bytes())
        self.primitives = {
            self.document["materials"][primitive["material"]]["name"].split("_")[3]: primitive
            for mesh in self.document["meshes"]
            for primitive in mesh["primitives"]
            if primitive.get("material") is not None
            and self.document["materials"][primitive["material"]]["name"].startswith("N00_000_00_")
        }
        skin = self.primitives["Face"]
        self.positions = self.read(skin["attributes"]["POSITION"])
        self.uvs = self.read(skin["attributes"]["TEXCOORD_0"])
        if authored:
            blink = self.document["extensions"]["VRMC_vrm"]["expressions"]["preset"]["blink"]
            bind, = blink["morphTargetBinds"]
            mesh = self.document["meshes"][self.document["nodes"][bind["node"]]["mesh"]]
            index = bind["index"]
            if mesh["extras"]["targetNames"][index] != "Fcl_EYE_Close" or bind["weight"] != 1:
                raise ValueError("expected the authored Fcl_EYE_Close blink")
            self.positions = [native_axes(point) for point in self.positions]
            self.deltas = [native_axes(delta) for delta in self.read(skin["targets"][index]["POSITION"])]
            if len(self.positions) != len(self.deltas):
                raise ValueError("blink positions and offsets have different lengths")
            self.blink_accessor = skin["targets"][index]["POSITION"]
            self.blink_index = index

    def read(self, index):
        _, fmt, rows = read_accessor(self.document, self.binary, index)
        return list(fmt.iter_unpack(rows))

    def indices(self, material):
        primitive = self.primitives[material]
        if primitive["attributes"] != self.primitives["Face"]["attributes"]:
            raise ValueError(f"{material} does not share the face vertex attributes")
        if hasattr(self, "blink_accessor"):
            target = primitive["targets"][self.blink_index]["POSITION"]
            if target != self.blink_accessor:
                raise ValueError(f"{material} does not share the face blink offsets")
        return sorted({index for index, in self.read(primitive["indices"])})


def native_axes(point):
    x, y, z = point
    return -x, y, -z


def cutout_sources():
    data = (ASSETS / "AvatarSample_B-eye-cutout.bin").read_bytes()
    vertices, indices = struct.unpack_from("<II", data)
    end = 8 + vertices * CUTOUT_VERTEX.size
    if end + indices * 4 != len(data):
        raise ValueError("invalid eye cutout extent")
    return sorted({index for record in CUTOUT_VERTEX.iter_unpack(data[8:end]) for index in record[:3]})


def transfer_skin(source, target, source_material, target_material):
    source_ids = source.indices(source_material)
    target_ids = target.indices(target_material)
    records = {}
    for index in target_ids:
        point = target.positions[index]
        nearest = min(source_ids, key=lambda candidate: math.dist(point, source.positions[candidate]))
        if math.dist(point, source.positions[nearest]) <= POSITION_TOLERANCE:
            delta = source.deltas[nearest]
            if any(delta):
                records[index] = delta

    # Check the inverse correspondence as well so an authored lid vertex
    # cannot silently disappear during a future change to the native mesh.
    affected = [target.positions[index] for index in records]
    for index in source_ids:
        if any(source.deltas[index]) and not any(
            math.dist(source.positions[index], point) <= POSITION_TOLERANCE for point in affected
        ):
            raise ValueError(f"missing animated {source_material} vertex {index}")
    return records


def transfer_cutout(source, target):
    candidates = []
    for material, top in (("FaceBrow", 0.125), ("FaceEyeline", 0.625)):
        for index in source.indices(material):
            u, v = source.uvs[index]
            # The native face atlas packs a half-width, eighth-height tile
            # for each of these originals. Coincident lash and eyeliner
            # vertices have different offsets, so match packed UVs as well.
            candidates.append((index, (0.5 + u / 2, top + v / 8)))

    records = {}
    overlay = set(target.indices("EyeHighlight"))
    for index in cutout_sources():
        if index not in overlay:
            raise ValueError(f"cutout vertex {index} is outside the face overlay")
        matches = [
            candidate
            for candidate, uv in candidates
            if math.dist(target.positions[index], source.positions[candidate]) <= POSITION_TOLERANCE
            and math.dist(target.uvs[index], uv) <= UV_TOLERANCE
        ]
        if not matches or any(source.deltas[i] != source.deltas[matches[0]] for i in matches):
            raise ValueError(f"no unambiguous authored blink for cutout vertex {index}")
        delta = source.deltas[matches[0]]
        if any(delta):
            records[index] = delta
    return records


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Pixiv's AvatarSample_B VRM 1.0")
    parser.add_argument("--output", type=Path, default=ASSETS / "AvatarSample_B-blink.bin")
    args = parser.parse_args()
    source = Face(args.source, authored=True)
    target = Face(ASSETS / "AvatarSample_B.glb")
    skin = transfer_skin(source, target, "Face", "Face")
    whites = transfer_skin(source, target, "EyeWhite", "FaceMouth")
    cutout = transfer_cutout(source, target)
    records = skin | whites | cutout
    if len(records) != len(skin) + len(whites) + len(cutout) or set(records) & set(target.indices("EyeIris")):
        raise ValueError("blink areas overlap each other or the independent iris anchors")
    if not all(0 < math.hypot(*delta) < 0.04 for delta in records.values()):
        raise ValueError("invalid blink offset")
    args.output.write_bytes(b"".join(BLINK_VERTEX.pack(index, *delta) for index, delta in sorted(records.items())))
    print(f"{args.output.name}: {len(skin)} face, {len(whites)} white, {len(cutout)} lash/brow vertices")


if __name__ == "__main__":
    main()
