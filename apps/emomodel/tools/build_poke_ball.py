"""Export poke.blend with Blender's background Python runner.

blender --background --disable-autoexec poke.blend --python build_poke_ball.py

The little-endian stream starts with a u32 triangle count. Each triangle has
three sRGB bytes, one padding byte, and three position/normal pairs of f32 XYZ.
"""

import argparse
from collections import Counter
from pathlib import Path
import struct
import sys

import bpy


OUTPUT = Path(__file__).resolve().parents[1] / "assets" / "poke-ball.bin"
PARTS = ("White", "Lock", "Red", "Black", "Button")
SHELLS = {"White", "Red"}


def native(vector):
    # The source's Z axis is up and the button faces -X.
    return -vector.y, vector.z, -vector.x


def srgb(value):
    value = max(0.0, min(value, 1.0))
    encoded = 12.92 * value if value <= 0.0031308 else 1.055 * value ** (1 / 2.4) - 0.055
    return round(255 * encoded)


def base_color(obj, material_index):
    material = obj.material_slots[material_index].material if obj.material_slots else None
    color = obj.color if material is None else material.diffuse_color
    if material is not None and material.node_tree is not None:
        outputs = (node for node in material.node_tree.nodes
                   if node.type == "OUTPUT_MATERIAL" and node.is_active_output)
        output = next(outputs, None)
        if output is not None and output.inputs["Surface"].is_linked:
            shader = output.inputs["Surface"].links[0].from_node
            if shader.type != "BSDF_PRINCIPLED" or shader.inputs["Base Color"].is_linked:
                raise ValueError(f"{material.name} needs a constant Principled base color")
            color = shader.inputs["Base Color"].default_value
    return tuple(srgb(channel) for channel in color[:3])


def mesh_part(obj, depsgraph):
    obj = obj.evaluated_get(depsgraph)
    mesh = obj.to_mesh()
    try:
        mesh.calc_loop_triangles()
        positions = [obj.matrix_world @ vertex.co for vertex in mesh.vertices]
        normal_matrix = obj.matrix_world.to_3x3().inverted().transposed()
        normals = [(normal_matrix @ corner.vector).normalized() for corner in mesh.corner_normals]
        material_indices = {face.material_index for face in mesh.polygons}
        colors = {index: base_color(obj, index) for index in material_indices}
        triangles = [
            (colors[triangle.material_index], tuple(zip(triangle.vertices, triangle.loops, strict=True)))
            for triangle in mesh.loop_triangles
            if triangle.area > 0.0
        ]
        return positions, normals, triangles
    finally:
        obj.to_mesh_clear()


def export(output):
    objects = bpy.context.scene.objects
    depsgraph = bpy.context.evaluated_depsgraph_get()
    parts = {name: mesh_part(objects[name], depsgraph) for name in PARTS}
    # The authored shell is centered on Blender's world origin.
    radius = max(point.length for name in SHELLS for point in parts[name][0])
    count = sum(len(triangles) for _, _, triangles in parts.values())
    data = bytearray(struct.pack("<I", count))
    colors = Counter()
    for positions, normals, triangles in parts.values():
        for color, corners in triangles:
            data.extend(struct.pack("<3Bx", *color))
            for vertex, loop in corners:
                position = native(positions[vertex] / radius)
                normal = native(normals[loop])
                data.extend(struct.pack("<6f", *position, *normal))
            colors[color] += 1
    output.write_bytes(data)
    print(f"{output}: {count} triangles, source radius {radius:.6f}, sRGB counts {dict(colors)}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else [])
    export(args.output)


if __name__ == "__main__":
    main()
