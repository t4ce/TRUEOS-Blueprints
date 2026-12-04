"""Sample the local Awesome Dog Android and UE FBX clips for the browser preview."""

from array import array
from base64 import b64encode
from pathlib import Path
import json
import math
import sys
import zlib

import bpy
from mathutils import Matrix

# Both evaluated FBX rigs are Z-up with the left arm toward +X in their T-pose.
TO_AVATAR = Matrix(((-1, 0, 0), (0, 0, 1), (0, 1, 0))).to_quaternion()
RIGS = (
    ("AWESOME DOG FBX 60fps", "!Android_TPose.fbx", "Original", 60),
    ("UE FBX 30fps", "UEMannyPose/SK_Mannequin_TPose.FBX", "UE", 30),
)


def bone_map(android):
    torso = (
        ("Hips", "Hips", "pelvis"),
        ("Spine", "Spine", "spine_01"),
        ("Chest", None, "spine_02"),
        ("UpperChest", "Chest", "spine_03"),
        ("Neck", "Neck", "neck_01"),
        ("Head", "Head", "head"),
    )
    pairs = {
        f"J_Bip_C_{target}": f"AD:{ad}" if android else ue
        for target, ad, ue in torso if not android or ad
    }
    limbs = (
        ("Shoulder", "Shoulder", "clavicle"),
        ("UpperArm", "Arm", "upperarm"),
        ("LowerArm", "ForeArm", "lowerarm"),
        ("Hand", "Hand", "hand"),
        ("UpperLeg", "UpLeg", "thigh"),
        ("LowerLeg", "Leg", "calf"),
        ("Foot", "Foot", "foot"),
        ("ToeBase", "Toes", "ball"),
    )
    for side, word in (("L", "Left"), ("R", "Right")):
        for target, ad, ue in limbs:
            pairs[f"J_Bip_{side}_{target}"] = f"AD:{word}{ad}" if android else f"{ue}_{side.lower()}"
        for finger in ("Thumb", "Index", "Middle", "Ring", "Little"):
            source = "Pinky" if finger == "Little" else finger
            for index in range(1, 4):
                pairs[f"J_Bip_{side}_{finger}{index}"] = (
                    f"AD:{word}Hand{source}{index}" if android
                    else f"{source.lower()}_{index:02d}_{side.lower()}"
                )
    return pairs


def import_rig(path):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.ops.import_scene.fbx(filepath=str(path), use_custom_props=False)
    rigs = [obj for obj in bpy.context.scene.objects if obj.type == "ARMATURE"]
    if len(rigs) != 1:
        raise ValueError(f"{path.name}: expected one armature, found {len(rigs)}")
    return bpy.context.scene, rigs[0]


def reference_pose(path, names):
    scene, rig = import_rig(path)
    scene.frame_set(1)
    world = rig.matrix_world
    return {name: world @ rig.pose.bones[name].matrix for name in names}


def pack_track(poses, stride):
    # Store channel deltas with the low bytes followed by the high bytes.
    # This keeps adjacent samples together and compresses long quiet channels.
    deltas = array("H")
    for channel in range(stride):
        samples = poses[channel::stride]
        deltas.append(samples[0] & 0xFFFF)
        deltas.extend((current - previous) & 0xFFFF
                      for previous, current in zip(samples, samples[1:]))
    if sys.byteorder != "little":
        deltas.byteswap()
    data = deltas.tobytes()
    return b64encode(zlib.compress(data[::2] + data[1::2])).decode("ascii")


def sample_clip(path, reference, names, source, fps):
    scene, rig = import_rig(path)
    bones = [rig.pose.bones[name] for name in names]
    action = rig.animation_data.action if rig.animation_data else None
    if action is None:
        raise ValueError(f"{path.name}: armature has no animation")
    start, end = action.frame_range
    input_fps = scene.render.fps / scene.render.fps_base
    # Use the importer's timebase. Some 60 fps FBXs identify themselves as
    # 25 fps but Blender preserves all 60 keys at fractional frame positions.
    interval = input_fps / fps
    frames = round((end - start) / interval) + 1
    if frames < 2:
        raise ValueError(f"{path.name}: animation contains fewer than two samples")
    inverse_axis = TO_AVATAR.inverted()
    right_offsets = [reference[name].to_quaternion().inverted() @ inverse_axis for name in names]
    rest_height = reference[names[0]].translation.z
    poses = array("h")
    previous = [None] * len(bones)
    origin = None
    for frame in range(frames):
        position = min(end, start + frame * interval)
        whole_frame = math.floor(position)
        scene.frame_set(whole_frame, subframe=position - whole_frame)
        world = rig.matrix_world
        hips = TO_AVATAR @ (world @ bones[0].head)
        if origin is None:
            origin = hips.copy()
        delta = (hips - origin) / rest_height
        delta.y = (hips.y - rest_height) / rest_height
        poses.extend(round(component * 10000) for component in delta)
        for index, (bone, offset) in enumerate(zip(bones, right_offsets)):
            rotation = (TO_AVATAR @ (world @ bone.matrix).to_quaternion() @ offset).normalized()
            if previous[index] is not None and rotation.dot(previous[index]) < 0:
                rotation.negate()
            previous[index] = rotation
            poses.extend(round(component * 32767) for component in (rotation.x, rotation.y, rotation.z, rotation.w))
    print(f"{source} {fps} fps · {path.stem} · {frames} frames", flush=True)
    return {
        "title": f"{path.stem} · {source} {fps} fps",
        "fps": fps,
        "frames": frames,
        "track": pack_track(poses, 3 + len(bones) * 4),
    }


def main():
    root, output = (Path(arg).resolve() for arg in sys.argv[sys.argv.index("--") + 1:])
    groups = []
    for folder, tpose, source, fps in RIGS:
        path = root / folder
        pairs = bone_map(source == "Original")
        names = list(pairs.values())
        reference = reference_pose(path / tpose, names)
        # Exclude the supplied calibration model and its nested UE equivalents.
        files = sorted(file for file in path.glob("*.fbx") if not file.name.startswith("!"))
        if not files:
            raise ValueError(f"No animation clips under {path}")
        groups.append({
            "title": f"{source} {fps} fps",
            "bones": list(pairs),
            "clips": [sample_clip(file, reference, names, source, fps) for file in files],
        })
    output.write_text(json.dumps(groups, separators=(",", ":"), ensure_ascii=False), encoding="utf-8")


if __name__ == "__main__":
    main()
