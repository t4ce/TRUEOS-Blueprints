"""Add the authored toenail fans to AvatarSample_B without re-exporting the rig."""

import argparse
from pathlib import Path
import sys

import bpy
from mathutils import Vector

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from prune_generated_short_hair import read_accessor, read_glb, replace_accessor, write_glb


BODY_MATERIAL = "N00_000_00_Body_00_SKIN (Instance)"
BASE_VERTICES = 8_535
LEGACY_BODY_TRIANGLES = 9_932
UPPER_LEG_VERTICES = 34
UPPER_LEG_BODY_TRIANGLES = 9_980
UPPER_TORSO_VERTICES = 46
UPPER_TORSO_BODY_TRIANGLES = 10_012
NECK_VERTICES = 54
NECK_BODY_TRIANGLES = 10_024
TOE_COUNT = 10
RIM_POINTS = 24


def nail_fan(obj):
    if obj.type != "SURFACE" or len(obj.data.splines) != 1:
        raise ValueError(f"{obj.name} must contain one NURBS outline")
    spline = obj.data.splines[0]
    if spline.type != "NURBS" or not spline.use_cyclic_u or spline.point_count_v != 1:
        raise ValueError(f"{obj.name} must be a closed outline")
    obj.data.resolution_u = 3
    obj.data.resolution_v = 3
    spline.resolution_u = 3
    spline.resolution_v = 3
    obj.data.update_tag()
    bpy.context.view_layer.update()
    depsgraph = bpy.context.evaluated_depsgraph_get()
    evaluated = obj.evaluated_get(depsgraph)
    mesh = evaluated.to_mesh(depsgraph=depsgraph)
    try:
        if mesh.polygons or len(mesh.vertices) != RIM_POINTS:
            raise ValueError(f"{obj.name} did not evaluate to a {RIM_POINTS}-point rim")
        rim = []
        for vertex in mesh.vertices:
            x, y, z = evaluated.matrix_world @ vertex.co
            rim.append(Vector((x, z, -y)))
    finally:
        evaluated.to_mesh_clear()

    center = sum(rim, Vector((0, 0, 0))) / len(rim)
    spokes = [point - center for point in rim]
    area = sum(
        (start.cross(end) for start, end in zip(spokes, spokes[1:] + spokes[:1], strict=True)),
        Vector((0, 0, 0)),
    )
    if abs(area.y) < 1e-8:
        raise ValueError(f"{obj.name} has no upward-facing area")
    if area.y < 0:
        rim.reverse()
        area.negate()
    return [center, *rim], area.normalized()


def append_toes(document, binary):
    ((node, body),) = (
        (node, primitive)
        for node in document["nodes"]
        if "mesh" in node and "skin" in node
        for primitive in document["meshes"][node["mesh"]]["primitives"]
        if document["materials"][primitive["material"]]["name"] == BODY_MATERIAL
    )
    joint_names = [document["nodes"][joint]["name"] for joint in document["skins"][node["skin"]]["joints"]]
    positions = []
    normals = []
    joints = []
    corners = []
    for suffix, side in (("001", "R"), ("002", "L")):
        joint = joint_names.index(f"J_Bip_{side}_ToeBase")
        for digit in range(1, 6):
            name = f"SurfCircle F{digit}/12.{suffix}"
            points, normal = nail_fan(bpy.data.objects[name])
            if (points[0].x > 0) != (side == "R"):
                raise ValueError(f"{name} is on the opposite foot")
            start = BASE_VERTICES + len(positions)
            positions.extend(points)
            normals.extend([normal] * len(points))
            joints.extend([(joint, 0, 0, 0)] * len(points))
            for i in range(RIM_POINTS):
                corners.extend((start, start + 1 + i, start + 1 + (i + 1) % RIM_POINTS))

    toe_end = BASE_VERTICES + len(positions)
    leg_end = toe_end + UPPER_LEG_VERTICES
    torso_end = leg_end + UPPER_TORSO_VERTICES
    position_accessor = document["accessors"][body["attributes"]["POSITION"]]
    vertex_count = position_accessor["count"]
    triangles_by_layout = {
        BASE_VERTICES: LEGACY_BODY_TRIANGLES,
        toe_end: LEGACY_BODY_TRIANGLES,
        leg_end: UPPER_LEG_BODY_TRIANGLES,
        torso_end: UPPER_TORSO_BODY_TRIANGLES,
        torso_end + NECK_VERTICES: NECK_BODY_TRIANGLES,
    }
    base_triangles = triangles_by_layout.get(vertex_count)
    if base_triangles is None:
        raise ValueError(f"unexpected body vertex count: {vertex_count}")

    replacements = {}
    accessor, layout, data = read_accessor(document, binary, body["indices"])
    keep = base_triangles * 3 * layout.size
    if len(data) < keep:
        raise ValueError("missing canonical body triangles")
    toe_indices = b"".join(layout.pack(i) for i in corners)
    existing_toes = toe_indices if vertex_count >= toe_end else b""
    if data[keep:] != existing_toes:
        raise ValueError("unexpected topology after the existing body and fingernails")
    replace_accessor(
        replacements, accessor, layout, bytes(data[:keep]) + toe_indices
    )

    for attribute, rows in (
        ("POSITION", positions),
        ("NORMAL", normals),
        ("TEXCOORD_0", [(0.0, 0.0)] * len(positions)),
        ("WEIGHTS_0", [(1.0, 0.0, 0.0, 0.0)] * len(positions)),
        ("JOINTS_0", joints),
    ):
        accessor, layout, data = read_accessor(document, binary, body["attributes"][attribute])
        if accessor["count"] != vertex_count:
            raise ValueError(f"unexpected body attribute size for {attribute}")
        prefix = bytes(data[:BASE_VERTICES * layout.size])
        toes = b"".join(layout.pack(*row) for row in rows)
        # The later body edits follow the original toe slots.
        suffix = bytes(data[toe_end * layout.size:])
        replace_accessor(replacements, accessor, layout, prefix + toes + suffix)
    return replacements


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="AvatarSample_B.glb")
    parser.add_argument("output", type=Path)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else [])
    document, binary = read_glb(args.source.read_bytes())
    replacements = append_toes(document, binary)
    write_glb(document, binary, replacements, args.output)
    print(f"{args.output}: {TOE_COUNT} toenails at {RIM_POINTS} triangles each")


if __name__ == "__main__":
    main()
