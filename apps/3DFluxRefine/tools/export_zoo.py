import os
import struct
import bpy
import bmesh
from mathutils import Vector

REPO_APP_DIR = "/home/t4ce/Repositories/TRUEOS-Blueprints/apps/3DFluxRefine"
ASSETS_DIR = os.path.join(REPO_APP_DIR, "assets")
os.makedirs(ASSETS_DIR, exist_ok=True)

GLB_OUT = os.path.join(ASSETS_DIR, "zoo.glb")
BIN_OUT = os.path.join(ASSETS_DIR, "zoo_meshes.bin")


def to_yup(v):
    # Right-handed rotation -90 deg around +X: (x, y, z) -> (x, z, -y)
    return (v.x, v.z, -v.y)


def main():
    mesh_objs = sorted(
        (obj for obj in bpy.data.objects if obj.type == "MESH"),
        key=lambda o: o.name,
    )
    print(f"Found {len(mesh_objs)} mesh objects: {[o.name for o in mesh_objs]}")

    # Export clean glTF 2.0 (+Y up) reference GLB containing all animals
    bpy.ops.object.select_all(action="DESELECT")
    for obj in mesh_objs:
        obj.select_set(True)
    bpy.ops.export_scene.gltf(
        filepath=GLB_OUT,
        export_format="GLB",
        use_selection=True,
        export_yup=True,
        export_apply=True,
        export_materials="EXPORT",
    )
    print(f"Exported reference GLB: {GLB_OUT} ({os.path.getsize(GLB_OUT)} bytes)")

    depsgraph = bpy.context.evaluated_depsgraph_get()
    animals = []

    for obj in mesh_objs:
        eval_obj = obj.evaluated_get(depsgraph)
        mesh = eval_obj.to_mesh()
        bm = bmesh.new()
        bm.from_mesh(mesh)
        bmesh.ops.triangulate(bm, faces=bm.faces[:])
        bm.verts.ensure_lookup_table()
        bm.faces.ensure_lookup_table()

        verts_raw = [to_yup(v.co) for v in bm.verts]
        tris = []
        flipped_count = 0
        checked_count = 0

        for f in bm.faces:
            if len(f.verts) != 3:
                continue
            i0, i1, i2 = f.verts[0].index, f.verts[1].index, f.verts[2].index
            p0 = Vector(verts_raw[i0])
            p1 = Vector(verts_raw[i1])
            p2 = Vector(verts_raw[i2])
            fn = Vector(to_yup(f.normal))
            cross = (p1 - p0).cross(p2 - p0)
            if cross.length_squared > 1e-12 and fn.length_squared > 1e-12:
                checked_count += 1
                if cross.dot(fn) < 0.0:
                    flipped_count += 1
                    i1, i2 = i2, i1
            tris.append((i0, i1, i2))

        bm.free()
        eval_obj.to_mesh_clear()

        xs = [v[0] for v in verts_raw]
        ys = [v[1] for v in verts_raw]
        zs = [v[2] for v in verts_raw]
        mn = (min(xs), min(ys), min(zs))
        mx = (max(xs), max(ys), max(zs))
        center = ((mn[0] + mx[0]) * 0.5, (mn[1] + mx[1]) * 0.5, (mn[2] + mx[2]) * 0.5)
        centered = [(v[0] - center[0], v[1] - center[1], v[2] - center[2]) for v in verts_raw]
        radius = max((v[0] ** 2 + v[1] ** 2 + v[2] ** 2) ** 0.5 for v in centered)
        if radius <= 1e-9:
            radius = 1.0
        norm_verts = [(v[0] / radius, v[1] / radius, v[2] / radius) for v in centered]

        nxs = [v[0] for v in norm_verts]
        nys = [v[1] for v in norm_verts]
        nzs = [v[2] for v in norm_verts]
        dims_yup = (max(nxs) - min(nxs), max(nys) - min(nys), max(nzs) - min(nzs))
        print(
            f"  {obj.name:10s}: verts={len(norm_verts):4d} tris={len(tris):4d} "
            f"raw_radius={radius:7.3f} dims_yup=({dims_yup[0]:.3f}, {dims_yup[1]:.3f}, {dims_yup[2]:.3f}) "
            f"winding_fixed={flipped_count}/{checked_count}"
        )

        # Also check signed volume for manifold orientation sanity
        signed_vol = 0.0
        for i0, i1, i2 in tris:
            a = Vector(norm_verts[i0])
            b = Vector(norm_verts[i1])
            c = Vector(norm_verts[i2])
            signed_vol += a.dot(b.cross(c)) / 6.0
        print(f"              signed_volume={signed_vol:.4f} (>0 means outward CCW)")

        animals.append((obj.name, norm_verts, tris))

    with open(BIN_OUT, "wb") as f:
        f.write(b"ZOO1")
        f.write(struct.pack("<I", len(animals)))
        for name, verts, tris in animals:
            name_bytes = name.encode("utf-8")
            assert len(name_bytes) <= 255
            f.write(struct.pack("<B", len(name_bytes)))
            f.write(name_bytes)
            f.write(struct.pack("<II", len(verts), len(tris)))
            for x, y, z in verts:
                f.write(struct.pack("<fff", x, y, z))
            for i0, i1, i2 in tris:
                f.write(struct.pack("<III", i0, i1, i2))

    print(f"Wrote binary meshes: {BIN_OUT} ({os.path.getsize(BIN_OUT)} bytes)")


if __name__ == "__main__":
    main()
