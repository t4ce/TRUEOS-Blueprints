"""Transfer AvatarSample_B's authored blink to the native face vertex indices."""

import argparse
import json
import math
import struct
import sys
from pathlib import Path

sys.dont_write_bytecode = True

from prune_generated_short_hair import read_accessor, read_glb


ASSETS = Path(__file__).resolve().parents[1] / "assets"
POSITION_TOLERANCE = 1e-6
BLINK_VERTEX = struct.Struct("<I3f")
FLOAT_VECTOR = struct.Struct("<3f")
LEGACY_FACE_VERTICES = 4_171
AUTHORED_FACE_VERTICES = LEGACY_FACE_VERTICES + 42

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


def lid_transfer(target):
    """Return the pre-edit prefix and donors for the supported authored eyelid layout."""
    if len(target.positions) != AUTHORED_FACE_VERTICES:
        return len(target.positions), {}, {}

    metadata = json.loads(Path(__file__).with_name("face_lid_transfer.json").read_text())
    skin = set(target.indices("Face"))
    moved = {}
    for row, (previous, current) in metadata["moved"].items():
        index = int(row)
        if index not in skin or tuple(current) != target.positions[index]:
            raise ValueError(f"unexpected authored eyelid bind position at vertex {index}")
        moved[index] = tuple(previous)

    added = {}
    for row, (a, b, amount, current) in metadata["added"].items():
        index = int(row)
        if (index not in skin or not {a, b} <= skin or max(a, b) >= LEGACY_FACE_VERTICES
                or not 0 < amount < 1 or tuple(current) != target.positions[index]):
            raise ValueError(f"unexpected authored eyelid edge at vertex {index}")
        added[index] = (a, b, amount)
    if added.keys() != set(range(LEGACY_FACE_VERTICES, AUTHORED_FACE_VERTICES)):
        raise ValueError("incomplete authored eyelid suffix")
    return LEGACY_FACE_VERTICES, moved, added


def stock_nose_positions(target):
    """Recover stock correspondence for the sculpted nose and philtrum."""
    if len(target.positions) != AUTHORED_FACE_VERTICES:
        return {}
    metadata = json.loads(Path(__file__).with_name("face_nose_transfer.json").read_text())
    previous = {int(row): tuple(stock) for row, (stock, _) in metadata.items()}
    if all(target.positions[index] == point for index, point in previous.items()):
        return {}

    skin = set(target.indices("Face"))
    for row, (_, current) in metadata.items():
        index = int(row)
        if index not in skin or target.positions[index] != tuple(current):
            raise ValueError(f"unexpected authored nose bind position at vertex {index}")
    return previous


def float_vector(point):
    return FLOAT_VECTOR.unpack(FLOAT_VECTOR.pack(*point))


def interpolate(a, b, amount):
    return tuple(math.fsum(((1 - amount) * x, amount * y)) for x, y in zip(a, b, strict=True))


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


def transfer_lids(source, points):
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


def shortened_closure(records):
    # Keep the old 51 ms pose from the original 70 ms smoothstep.
    t = 51 / 70
    cap = t * t * (3 - 2 * t)
    outer_lid_drop = {
        2700: 0.00125, 2153: 0.00125,
        2707: 0.00145, 3078: 0.00145,
        2727: 0.00130, 3065: 0.00130,
        2728: 0.00040, 3067: 0.00040,
    }
    if not outer_lid_drop.keys() <= records.keys():
        raise ValueError("missing outer upper-lid blink vertices")
    return {
        index: (x * cap, y * cap - outer_lid_drop.get(index, 0), z * cap)
        for index, (x, y, z) in records.items()
    }


def transfer_closed_lids(records, positions, moved, added):
    # Interpolate endpoints of the existing native blink after its closure cap.
    # Start from f32 offsets so regenerating keeps the legacy closed pose exact.
    def closed(index):
        return tuple(p + d for p, d in zip(
            moved.get(index, positions[index]), float_vector(records[index]), strict=True,
        ))

    endpoints = {index: closed(index) for index in moved}
    endpoints.update({index: interpolate(closed(a), closed(b), t) for index, (a, b, t) in added.items()})
    return records | {
        index: tuple(p - q for p, q in zip(point, positions[index], strict=True))
        for index, point in endpoints.items()
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Pixiv's AvatarSample_B VRM 1.0")
    parser.add_argument("--avatar", type=Path, default=ASSETS / "AvatarSample_B.glb")
    parser.add_argument("--output", type=Path, default=ASSETS / "AvatarSample_B-blink.bin")
    args = parser.parse_args()
    source = Face(args.source, authored=True)
    target = Face(args.avatar)
    prefix, moved, added = lid_transfer(target)
    points = {index: point for index, point in target.positions_for("Face").items() if index < prefix}
    skin = transfer_lids(source, points | moved | stock_nose_positions(target))
    whites = transfer_skin(source, target.positions_for("FaceMouth"), "EyeWhite")
    records = skin | whites
    if len(records) != len(skin) + len(whites) or records.keys() & set(target.indices("EyeIris")):
        raise ValueError("blink areas overlap each other or the independent iris anchors")
    records = shortened_closure(records)
    if added:
        records = transfer_closed_lids(records, target.positions, moved, added)
    if not all(0 < math.hypot(*delta) < 0.04 for delta in records.values()):
        raise ValueError("invalid blink offset")
    args.output.write_bytes(b"".join(BLINK_VERTEX.pack(index, *delta) for index, delta in sorted(records.items())))
    print(f"{args.output.name}: {len(skin) + len(added)} face, {len(whites)} white vertices")


if __name__ == "__main__":
    main()
