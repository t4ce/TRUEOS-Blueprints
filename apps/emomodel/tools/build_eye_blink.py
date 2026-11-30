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

# The refined eye corners moved these native bind vertices. Keep their
# previous positions to recover the same authored closed lids.
PREVIOUS_LID_POSITIONS = {
    2124: (-0.05829186737537384, 1.3750097751617432, -0.05240635573863983),
    2134: (-0.02495029754936695, 1.363236427307129, -0.0673963725566864),
    2147: (-0.023451784625649452, 1.36617112159729, -0.06824471056461334),
    2149: (-0.0230430755764246, 1.3671776056289673, -0.06840991973876953),
    2171: (-0.02371346764266491, 1.368675708770752, -0.06847172975540161),
    2175: (-0.02529187500476837, 1.3717641830444336, -0.06856618821620941),
    2695: (0.058291904628276825, 1.3750100135803223, -0.052406322211027145),
    2733: (0.024950336664915085, 1.3632365465164185, -0.06739634275436401),
    2760: (0.023451821878552437, 1.3661712408065796, -0.06824471056461334),
    2763: (0.023043112829327583, 1.3671778440475464, -0.06840991973876953),
    2768: (0.023713506758213043, 1.368675947189331, -0.0684717446565628),
    2775: (0.025291912257671356, 1.3717645406723022, -0.06856618821620941),
    2834: (0.027846835553646088, 1.3745532035827637, -0.0683857798576355),
    3070: (-0.031591594219207764, 1.3770477771759033, -0.06802669167518616),
}
# Additional vertices sit at edge midpoints in the authored UVs.
LID_EDGE_MIDPOINTS = {
    1756: (2775, 2768),
    1763: (2171, 2175),
    2425: (2720, 2718),
    2444: (2733, 2720),
    3634: (2102, 2113),
    3637: (2113, 2134),
}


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

    def positions_for(self, material):
        return {index: self.positions[index] for index in self.indices(material)}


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


def transfer_skin(source, points, source_material):
    source_ids = source.indices(source_material)
    records = {}
    for index, point in points.items():
        nearest = min(source_ids, key=lambda candidate: math.dist(point, source.positions[candidate]))
        if math.dist(point, source.positions[nearest]) <= POSITION_TOLERANCE:
            delta = source.deltas[nearest]
            if any(delta):
                records[index] = delta

    # Check the inverse correspondence as well so an authored lid vertex
    # cannot silently disappear during a future change to the native mesh.
    affected = [points[index] for index in records]
    for index in source_ids:
        if any(source.deltas[index]) and not any(
            math.dist(source.positions[index], point) <= POSITION_TOLERANCE for point in affected
        ):
            raise ValueError(f"missing animated {source_material} vertex {index}")
    return records


def transfer_lids(source, target):
    points = target.positions_for("Face")
    new_vertices = LID_EDGE_MIDPOINTS.keys() & points.keys()
    if not new_vertices:
        return transfer_skin(source, points, "Face")
    if new_vertices != LID_EDGE_MIDPOINTS.keys() or not PREVIOUS_LID_POSITIONS.keys() <= points.keys():
        raise ValueError("incomplete refined eyelid vertices")

    previous = {index: point for index, point in points.items() if index not in new_vertices}
    previous.update(PREVIOUS_LID_POSITIONS)
    records = transfer_skin(source, previous, "Face")

    def closed(index):
        return tuple(p + d for p, d in zip(previous[index], records[index], strict=True))

    closed_points = {index: closed(index) for index in PREVIOUS_LID_POSITIONS}
    for index, (start, end) in LID_EDGE_MIDPOINTS.items():
        closed_points[index] = tuple(a + (b - a) * 0.5 for a, b in zip(closed(start), closed(end), strict=True))
    for index, point in closed_points.items():
        records[index] = tuple(p - q for p, q in zip(point, points[index], strict=True))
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
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    parser.add_argument("--output", type=Path, default=ASSETS / "AvatarSample_B-blink.bin")
    args = parser.parse_args()
    source = Face(args.source, authored=True)
    target = Face(args.avatar)
    skin = transfer_lids(source, target)
    whites = transfer_skin(source, target.positions_for("FaceMouth"), "EyeWhite")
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
