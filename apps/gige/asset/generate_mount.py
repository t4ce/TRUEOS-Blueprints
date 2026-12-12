"""Parametric Blender 5.3 generator for the DS3218 (MS24) guitar servo mount.

Coordinate convention (print-bed frame, all units in millimeters):
    X : across the guitar strings (mount centered at X = 0)
    Y : height above the guitar top wood (Y = 0 rests on guitar body)
    Z : extrusion depth from the flat green print-bed face (Z = 0) to Z = 18.0 mm

Run headless:
    blender --background --python generate_mount.py
"""

import math
import os
import bmesh
import bpy
from mathutils import Vector

# ==============================================================================
# Parametric Dimensions (mm) - tweak these and re-run to regenerate
# ==============================================================================
EXTRUSION_DEPTH = 18.0       # Z depth: covers DS3218 red band, clears front ears & rear wire

ARCH_INNER_SPAN = 80.0       # Clear span between left/right feet (straddles strings/soundhole)
ARCH_CLEAR_Y = 14.5          # Clearance above guitar wood (clears 11-12 mm strings)

WING_SIDE_WIDTH = 45.0       # Total width per side beyond arch (8 mm pillar + 6 mm gusset + 31 mm wing)
WING_THICKNESS_Y = 10.0      # Flat top height of bolt wings
PILLAR_WIDTH = 8.0           # Vertical pillar width on each side of the arch
GUSSET_WING = 6.0            # 45-degree gusset from wing to pillar

BRIDGE_TOP_Y = 23.2          # Top of horizontal bridge deck (8.7 mm thick above arch)
TOWER_HALF_W = 17.0          # Outer half-width of servo tower (34.0 mm total width)
TOWER_TOP_Y = 63.5           # Top of open-top U-channel walls (flush with DS3218 top)
TOWER_GUSSET = 5.0           # 45-degree gusset from bridge deck to servo tower

# DS3218 Open-Top U-Channel (through Z)
POCKET_W = 20.6              # 20.0 mm body + 0.6 mm print clearance
POCKET_H = 40.6              # 40.0 mm body + 0.6 mm print clearance (used by reference mockup)
POCKET_Y_MIN = 23.2          # Flush with bridge top deck

# 2x Bottom M3 Servo Ear Holes (through Z, DS3218 49.5 x 10.0 mm pattern)
M3_HOLE_DIA = 3.2
M3_DX = 5.0                  # +-5.0 mm -> 10.0 mm apart
M3_Y_BOTTOM = 18.75          # Center Y = 43.5 - 24.75

# 4x M4 Wing Bolt Clearance Holes (through Y)
M4_HOLE_DIA = 4.5
M4_X_POSITIONS = (-77.0, -62.0, 62.0, 77.0)
M4_Z_POS = 9.0               # Centered on 18.0 mm extrusion depth

CYL_SEGMENTS = 32
BOOLEAN_OVERLAP = 2.0        # Extend cutters past faces to avoid coplanar artifacts

# Reference mockup dimensions (not exported to STL)
STRING_HEIGHT_Y = 11.5
STRING_SPACING = 11.0
HORN_RADIUS = 24.0           # Shaft at Y = 33.5 -> tip at Y = 9.5 mm

OUT_DIR = os.path.dirname(os.path.abspath(__file__))
BLEND_PATH = os.path.join(OUT_DIR, "guitar_servo_mount.blend")
STL_PATH = os.path.join(OUT_DIR, "guitar_servo_mount.stl")
PREVIEW_PATH = os.path.join(OUT_DIR, "preview.png")


def clear_scene():
    bpy.ops.wm.read_factory_settings(use_empty=True)


def setup_mm_units(scene):
    scene.unit_settings.system = "METRIC"
    scene.unit_settings.length_unit = "MILLIMETERS"
    scene.unit_settings.scale_length = 0.001


def make_material(name, rgba, roughness=0.45, metallic=0.0):
    mat = bpy.data.materials.new(name=name)
    mat.use_nodes = True
    bsdf = mat.node_tree.nodes.get("Principled BSDF")
    if bsdf:
        bsdf.inputs["Base Color"].default_value = rgba
        bsdf.inputs["Roughness"].default_value = roughness
        bsdf.inputs["Metallic"].default_value = metallic
    return mat


def get_or_create_collection(name, parent=None):
    if name in bpy.data.collections:
        return bpy.data.collections[name]
    col = bpy.data.collections.new(name)
    (parent or bpy.context.scene.collection).children.link(col)
    return col


def build_extruded_profile(name, poly_xy, depth_z, collection):
    mesh = bpy.data.meshes.new(name)
    obj = bpy.data.objects.new(name, mesh)
    collection.objects.link(obj)

    bm = bmesh.new()
    bottom_verts = [bm.verts.new((x, y, 0.0)) for (x, y) in poly_xy]
    face_bottom = bm.faces.new(bottom_verts)
    res = bmesh.ops.extrude_face_region(bm, geom=[face_bottom])
    extruded_verts = [e for e in res["geom"] if isinstance(e, bmesh.types.BMVert)]
    bmesh.ops.translate(bm, verts=extruded_verts, vec=(0.0, 0.0, depth_z))
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(mesh)
    bm.free()
    return obj


def add_box_cutter(name, x_min, x_max, y_min, y_max, z_min, z_max, collection):
    mesh = bpy.data.meshes.new(name)
    obj = bpy.data.objects.new(name, mesh)
    collection.objects.link(obj)

    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    cx = 0.5 * (x_min + x_max)
    cy = 0.5 * (y_min + y_max)
    cz = 0.5 * (z_min + z_max)
    sx = x_max - x_min
    sy = y_max - y_min
    sz = z_max - z_min
    for v in bm.verts:
        v.co.x = v.co.x * sx + cx
        v.co.y = v.co.y * sy + cy
        v.co.z = v.co.z * sz + cz
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(mesh)
    bm.free()
    return obj


def add_cylinder_cutter(name, axis, center, diameter, length, segments, collection):
    mesh = bpy.data.meshes.new(name)
    obj = bpy.data.objects.new(name, mesh)
    collection.objects.link(obj)

    bm = bmesh.new()
    bmesh.ops.create_cone(
        bm,
        cap_ends=True,
        cap_tris=False,
        segments=segments,
        radius1=0.5 * diameter,
        radius2=0.5 * diameter,
        depth=length,
    )
    if axis == "Y":
        bmesh.ops.rotate(
            bm,
            verts=bm.verts,
            cent=(0.0, 0.0, 0.0),
            matrix=Vector((1.0, 0.0, 0.0)).to_track_quat("X", "Z").to_matrix()
            if False
            else __import__("mathutils").Matrix.Rotation(math.pi / 2.0, 3, "X"),
        )
    elif axis == "X":
        bmesh.ops.rotate(
            bm,
            verts=bm.verts,
            cent=(0.0, 0.0, 0.0),
            matrix=__import__("mathutils").Matrix.Rotation(math.pi / 2.0, 3, "Y"),
        )
    bmesh.ops.translate(bm, verts=bm.verts, vec=center)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(mesh)
    bm.free()
    return obj


def apply_boolean_difference(target_obj, cutter_obj):
    mod = target_obj.modifiers.new(name=f"Cut_{cutter_obj.name}", type="BOOLEAN")
    mod.operation = "DIFFERENCE"
    mod.solver = "EXACT"
    mod.object = cutter_obj

    bpy.context.view_layer.objects.active = target_obj
    bpy.ops.object.select_all(action="DESELECT")
    target_obj.select_set(True)
    bpy.ops.object.modifier_apply(modifier=mod.name)

    mesh_data = cutter_obj.data
    bpy.data.objects.remove(cutter_obj, do_unlink=True)
    if mesh_data and mesh_data.users == 0:
        bpy.data.meshes.remove(mesh_data)


def assign_bed_and_body_materials(obj, mat_yellow, mat_green):
    obj.data.materials.clear()
    obj.data.materials.append(mat_yellow)  # slot 0
    obj.data.materials.append(mat_green)   # slot 1

    for poly in obj.data.polygons:
        if abs(poly.center.z) < 1e-3 and poly.normal.z < -0.9:
            poly.material_index = 1
        else:
            poly.material_index = 0


def validate_manifold_and_bbox(obj, expected_dims):
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    bm.edges.ensure_lookup_table()
    bm.faces.ensure_lookup_table()

    non_manifold = sum(1 for e in bm.edges if not e.is_manifold)
    boundary = sum(1 for e in bm.edges if e.is_boundary)
    volume = bm.calc_volume()

    xs = [v.co.x for v in bm.verts]
    ys = [v.co.y for v in bm.verts]
    zs = [v.co.z for v in bm.verts]
    bm.free()

    dx = max(xs) - min(xs)
    dy = max(ys) - min(ys)
    dz = max(zs) - min(zs)

    print(
        f"[VALIDATE] verts={len(obj.data.vertices)} polys={len(obj.data.polygons)} "
        f"non_manifold={non_manifold} boundary={boundary} vol={volume:.2f} mm^3"
    )
    print(
        f"[VALIDATE] bbox X=[{min(xs):.3f}, {max(xs):.3f}] ({dx:.3f}), "
        f"Y=[{min(ys):.3f}, {max(ys):.3f}] ({dy:.3f}), "
        f"Z=[{min(zs):.3f}, {max(zs):.3f}] ({dz:.3f})"
    )

    assert non_manifold == 0, f"Expected 0 non-manifold edges, got {non_manifold}"
    assert boundary == 0, f"Expected 0 boundary edges, got {boundary}"
    assert volume > 0.0, f"Expected positive volume, got {volume}"
    for actual, exp, label in zip((dx, dy, dz), expected_dims, ("X", "Y", "Z")):
        assert abs(actual - exp) < 1e-3, f"{label} dimension {actual:.3f} != {exp:.3f}"


def build_reference_mockup(ref_col):
    mat_servo_body = make_material("Ref_Servo_Black", (0.10, 0.10, 0.11, 1.0), 0.5)
    mat_servo_band = make_material("Ref_Servo_Red", (0.72, 0.09, 0.07, 1.0), 0.35, 0.4)
    mat_horn = make_material("Ref_Horn_Alu", (0.78, 0.80, 0.82, 1.0), 0.25, 0.85)
    mat_wire = make_material("Ref_Wire", (0.85, 0.32, 0.05, 1.0), 0.6)
    mat_string_nylon = make_material("Ref_String_Nylon", (0.85, 0.85, 0.88, 1.0), 0.3)
    mat_string_wound = make_material("Ref_String_Wound", (0.72, 0.55, 0.30, 1.0), 0.35, 0.7)

    servo_y_center = POCKET_Y_MIN + 0.5 * POCKET_H  # 43.5 mm

    # Front upper section (ears to top of case: Z = -10.2..0)
    front = add_box_cutter(
        "Ref_DS3218_TopCase", -10.0, 10.0, 23.5, 63.5, -10.2, 0.0, ref_col
    )
    front.data.materials.append(mat_servo_body)

    # Mounting ears (54.5 x 20 x 2.5 mm resting on Z = 0 face)
    ears = add_box_cutter(
        "Ref_DS3218_Ears", -10.0, 10.0, servo_y_center - 27.25, servo_y_center + 27.25, -2.5, 0.0, ref_col
    )
    ears.data.materials.append(mat_servo_body)

    # Red aluminum middle band (inside mount pocket: Z = 0..18.0)
    red_band = add_box_cutter(
        "Ref_DS3218_RedBand", -10.0, 10.0, 23.5, 63.5, 0.0, 18.0, ref_col
    )
    red_band.data.materials.append(mat_servo_band)

    # Rear lower housing + wire exit (Z = 18.0..27.7)
    rear = add_box_cutter(
        "Ref_DS3218_RearCase", -10.0, 10.0, 23.5, 63.5, 18.0, 27.7, ref_col
    )
    rear.data.materials.append(mat_servo_body)

    wire = add_box_cutter(
        "Ref_DS3218_WireExit", -3.0, 3.0, 63.5, 76.0, 22.0, 26.0, ref_col
    )
    wire.data.materials.append(mat_wire)

    # Output shaft boss & 24 mm horn hanging down to Y = 9.5 mm
    shaft_y = 33.5
    boss = add_cylinder_cutter(
        "Ref_DS3218_ShaftBoss", "Z", (0.0, shaft_y, -12.7), 6.0, 5.0, 24, ref_col
    )
    boss.data.materials.append(mat_horn)

    horn = add_box_cutter(
        "Ref_DS3218_Horn24mm", -3.2, 3.2, shaft_y - HORN_RADIUS, shaft_y + 4.5, -17.5, -13.5, ref_col
    )
    horn.data.materials.append(mat_horn)

    # 6 guitar strings along Z at Y = 11.5 mm
    for idx, sx in enumerate((-27.5, -16.5, -5.5, 5.5, 16.5, 27.5), start=1):
        dia = 0.8 + 0.12 * (idx - 1)
        st = add_cylinder_cutter(
            f"Ref_String_{idx}", "Z", (sx, STRING_HEIGHT_Y, 0.0), dia, 130.0, 16, ref_col
        )
        st.data.materials.append(mat_string_wound if idx >= 4 else mat_string_nylon)


def setup_preview_scene(scene):
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.samples = 24
    scene.cycles.use_denoising = False
    scene.render.resolution_x = 1280
    scene.render.resolution_y = 800
    scene.render.filepath = PREVIEW_PATH

    world = bpy.data.worlds.new("World")
    scene.world = world
    world.use_nodes = True
    bg = world.node_tree.nodes.get("Background")
    if bg:
        bg.inputs["Color"].default_value = (0.18, 0.19, 0.21, 1.0)
        bg.inputs["Strength"].default_value = 0.9

    # Key & fill sun lights
    for name, rot_deg, energy in (
        ("KeyLight", (48, 12, -35), 2.8),
        ("FillLight", (-35, -20, 145), 1.3),
    ):
        ldata = bpy.data.lights.new(name=name, type="SUN")
        ldata.energy = energy
        lobj = bpy.data.objects.new(name, ldata)
        lobj.rotation_euler = tuple(math.radians(a) for a in rot_deg)
        scene.collection.objects.link(lobj)

    cam_data = bpy.data.cameras.new("PreviewCam")
    cam_data.lens = 40.0
    cam_data.clip_start = 1.0
    cam_data.clip_end = 5000.0
    cam = bpy.data.objects.new("PreviewCam", cam_data)
    scene.collection.objects.link(cam)
    cam.location = (130.0, 95.0, -210.0)
    target = Vector((0.0, 28.0, 6.0))
    forward = (target - cam.location).normalized()
    right = forward.cross(Vector((0.0, 1.0, 0.0))).normalized()
    up = right.cross(forward).normalized()
    rot_mat = __import__("mathutils").Matrix((right, up, -forward)).transposed()
    cam.rotation_euler = rot_mat.to_euler()
    scene.camera = cam


def main():
    clear_scene()
    scene = bpy.context.scene
    setup_mm_units(scene)

    main_col = scene.collection
    cutters_col = get_or_create_collection("Cutters_Temp", main_col)
    ref_col = get_or_create_collection("Reference_NotForPrint", main_col)

    half_arch = 0.5 * ARCH_INNER_SPAN          # 40.0
    half_total = half_arch + WING_SIDE_WIDTH   # 85.0
    pillar_outer = half_arch + PILLAR_WIDTH    # 48.0
    wing_inner = pillar_outer + GUSSET_WING    # 54.0
    gusset_foot = TOWER_HALF_W + TOWER_GUSSET  # 22.0
    wing_step_y = WING_THICKNESS_Y + GUSSET_WING  # 16.0
    tower_step_y = BRIDGE_TOP_Y + TOWER_GUSSET    # 28.2

    half_pocket_w = 0.5 * POCKET_W

    poly_xy = [
        (-half_total, 0.0),
        (-half_arch, 0.0),
        (-half_arch, ARCH_CLEAR_Y),
        (half_arch, ARCH_CLEAR_Y),
        (half_arch, 0.0),
        (half_total, 0.0),
        (half_total, WING_THICKNESS_Y),
        (wing_inner, WING_THICKNESS_Y),
        (pillar_outer, wing_step_y),
        (pillar_outer, BRIDGE_TOP_Y),
        (gusset_foot, BRIDGE_TOP_Y),
        (TOWER_HALF_W, tower_step_y),
        (TOWER_HALF_W, TOWER_TOP_Y),
        (half_pocket_w, TOWER_TOP_Y),
        (half_pocket_w, POCKET_Y_MIN),
        (-half_pocket_w, POCKET_Y_MIN),
        (-half_pocket_w, TOWER_TOP_Y),
        (-TOWER_HALF_W, TOWER_TOP_Y),
        (-TOWER_HALF_W, tower_step_y),
        (-gusset_foot, BRIDGE_TOP_Y),
        (-pillar_outer, BRIDGE_TOP_Y),
        (-pillar_outer, wing_step_y),
        (-wing_inner, WING_THICKNESS_Y),
        (-half_total, WING_THICKNESS_Y),
    ]

    mount = build_extruded_profile("ServoMount", poly_xy, EXTRUSION_DEPTH, main_col)

    # 1. 2x bottom M3 servo ear mounting holes (through Z)
    z_span = EXTRUSION_DEPTH + 2.0 * BOOLEAN_OVERLAP
    z_mid = 0.5 * EXTRUSION_DEPTH
    for name, cx, cy in (
        ("M3_BotL", -M3_DX, M3_Y_BOTTOM),
        ("M3_BotR", M3_DX, M3_Y_BOTTOM),
    ):
        cyl = add_cylinder_cutter(
            name, "Z", (cx, cy, z_mid), M3_HOLE_DIA, z_span, CYL_SEGMENTS, cutters_col
        )
        apply_boolean_difference(mount, cyl)

    # 2. 4x M4 wing bolt clearance holes (through Y)
    y_span = WING_THICKNESS_Y + 2.0 * BOOLEAN_OVERLAP
    y_mid = 0.5 * WING_THICKNESS_Y
    for idx, wx in enumerate(M4_X_POSITIONS, start=1):
        cyl = add_cylinder_cutter(
            f"M4_Wing_{idx}", "Y", (wx, y_mid, M4_Z_POS), M4_HOLE_DIA, y_span, CYL_SEGMENTS, cutters_col
        )
        apply_boolean_difference(mount, cyl)

    bpy.data.collections.remove(cutters_col)

    mat_yellow = make_material("Mount_Yellow", (0.85, 0.68, 0.14, 1.0), 0.45)
    mat_green = make_material("Mount_BedGreen", (0.18, 0.55, 0.24, 1.0), 0.5)
    assign_bed_and_body_materials(mount, mat_yellow, mat_green)

    validate_manifold_and_bbox(mount, (2.0 * half_total, TOWER_TOP_Y, EXTRUSION_DEPTH))

    # Build reference servo + strings in separate non-print collection
    build_reference_mockup(ref_col)

    # Export ONLY ServoMount to binary STL in mm
    bpy.ops.object.select_all(action="DESELECT")
    mount.select_set(True)
    bpy.context.view_layer.objects.active = mount
    bpy.ops.wm.stl_export(
        filepath=STL_PATH,
        export_selected_objects=True,
        global_scale=1.0,
        ascii_format=False,
    )
    print(f"[EXPORT] Wrote STL: {STL_PATH}")

    # Save .blend and render verification preview
    setup_preview_scene(scene)
    bpy.ops.wm.save_as_mainfile(filepath=BLEND_PATH)
    print(f"[EXPORT] Wrote BLEND: {BLEND_PATH}")

    bpy.ops.render.render(write_still=True)
    print(f"[RENDER] Wrote preview: {PREVIEW_PATH}")


if __name__ == "__main__":
    main()
