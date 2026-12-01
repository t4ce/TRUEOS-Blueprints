use std::{fs, io::Write, path::Path};

use anyhow::{Context, Result, ensure};
use glam::{Quat, Vec3};
use serde_json::json;

use crate::{HUMANOID_GLB, IndexedMesh, MATERIALS, animation::Animation, pack, pack_f32, pack_u16};

const FPS: usize = 30;
const FRAME_COUNT: usize = FPS * 3 + 1;
const FLEX_DEGREES: f32 = 60.0;
const TWIST_DEGREES: f32 = 8.0;
const POSITION_SCALE: f32 = 16_384.0;
const GRIP: [(&str, [f32; 3]); 5] = [
    ("Thumb", [22.0, 35.0, 16.0]),
    ("Index", [60.0, 74.0, 35.0]),
    ("Middle", [65.0, 76.0, 34.0]),
    ("Ring", [68.0, 80.0, 38.0]),
    ("Little", [72.0, 83.0, 40.0]),
];

struct Arm {
    side: f32,
    joints: [usize; 3],
    grip: Vec<(usize, Quat)>,
}

struct Crop {
    sources: Vec<usize>,
    bind: Vec<[f32; 3]>,
    indices: Vec<u16>,
}

impl Crop {
    fn new(mesh: &IndexedMesh, bind: &[[f32; 3]]) -> Result<Self> {
        let mut crop = Self {
            sources: Vec::new(),
            bind: Vec::new(),
            indices: Vec::new(),
        };
        let mut remap = vec![None; mesh.originals.len()];
        for triangle in mesh.indices.as_chunks::<3>().0 {
            let sources = triangle.map(|index| mesh.originals[usize::from(index)]);
            if !sources
                .iter()
                .all(|&source| (mesh.body_start..mesh.body_end).contains(&source))
                || sources.iter().all(|&source| bind[source][1] < 0.70)
            {
                continue;
            }
            for (&index, source) in triangle.iter().zip(sources) {
                let slot = &mut remap[usize::from(index)];
                let compact = if let Some(compact) = *slot {
                    compact
                } else {
                    let compact = u16::try_from(crop.sources.len())?;
                    *slot = Some(compact);
                    crop.sources.push(source);
                    crop.bind.push(bind[source]);
                    compact
                };
                crop.indices.push(compact);
            }
        }
        ensure!(
            !crop.indices.is_empty(),
            "avatar sleeve crop has no triangles"
        );
        Ok(crop)
    }
}

impl Arm {
    fn load(asset: &gltf::Gltf, letter: &str, side: f32) -> Result<Self> {
        let joint = |part: &str| {
            let name = format!("J_Bip_{letter}_{part}");
            asset
                .nodes()
                .find(|node| node.name() == Some(name.as_str()))
                .map(|node| node.index())
                .with_context(|| format!("missing curl joint {name}"))
        };
        let mut grip = Vec::with_capacity(GRIP.len() * 3);
        for (finger, angles) in GRIP {
            for (segment, angle) in angles.into_iter().enumerate() {
                let index = joint(&format!("{finger}{}", segment + 1))?;
                let mut rotation = Quat::from_rotation_z((-side * 0.82 * angle).to_radians());
                if finger == "Thumb" && segment == 0 {
                    rotation *= Quat::from_rotation_y((-side * 18.0).to_radians());
                }
                grip.push((index, rotation));
            }
        }
        Ok(Self {
            side,
            joints: [joint("UpperArm")?, joint("LowerArm")?, joint("Hand")?],
            grip,
        })
    }

    fn pose(&self, animation: &mut Animation, amount: f32) {
        let [upper, lower, hand] = self.joints;
        let direction =
            (animation.joint_position(lower) - animation.joint_position(upper)).normalize();
        let hanging = Vec3::new(self.side * 0.19, -1.0, -0.02).normalize();
        let (_, shoulder, _) = animation
            .joint_transform(upper)
            .to_scale_rotation_translation();
        animation.orient_joint(
            upper,
            Quat::from_rotation_arc(direction, hanging) * shoulder,
        );

        let forearm =
            (animation.joint_position(hand) - animation.joint_position(lower)).normalize();
        let bend_axis = forearm.cross(Vec3::NEG_Z).normalize();
        let bend = Quat::from_axis_angle(bend_axis, (amount * FLEX_DEGREES).to_radians());
        let twist = Quat::from_axis_angle(
            bend * forearm,
            (self.side * amount * TWIST_DEGREES).to_radians(),
        );
        let (_, elbow, _) = animation
            .joint_transform(lower)
            .to_scale_rotation_translation();
        animation.orient_joint(lower, twist * bend * elbow);
        animation.apply_joint_offsets(&self.grip);
    }
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn curl(frame: usize) -> f32 {
    let seconds = frame as f32 / FPS as f32;
    ease((seconds - 0.2) / 0.93) * (1.0 - ease((seconds - 1.45) / 1.15))
}

fn bake(animation: &mut Animation, crop: &Crop, arms: &[Arm; 2]) -> Result<String> {
    let mut samples = Vec::with_capacity(FRAME_COUNT * crop.sources.len() * 6);
    for frame in 0..FRAME_COUNT {
        animation.apply(0.0);
        let amount = curl(frame);
        for arm in arms {
            arm.pose(animation, amount);
        }
        let pose = animation.skin();
        for &source in &crop.sources {
            let position = pose.positions[source].map(|value| (value * POSITION_SCALE).round());
            let normal =
                pose.normals[source].map(|value| (value.clamp(-1.0, 1.0) * 32_767.0).round());
            ensure!(
                position
                    .into_iter()
                    .all(|value| (-32_768.0..=32_767.0).contains(&value))
                    && normal.into_iter().all(f32::is_finite),
                "curl pose is outside the preview encoding"
            );
            samples.extend(position.into_iter().chain(normal).map(|value| value as i16));
        }
    }
    pack(samples.into_iter().flat_map(i16::to_le_bytes))
}

pub(super) fn write(output: &Path) -> Result<()> {
    let asset = gltf::Gltf::from_slice(HUMANOID_GLB)?;
    let arms = [Arm::load(&asset, "L", -1.0)?, Arm::load(&asset, "R", 1.0)?];
    let mesh = IndexedMesh::load()?;
    let mut original = Animation::procedural(HUMANOID_GLB, &MATERIALS)?;
    original.apply(0.0);
    let crop = Crop::new(&mesh, original.skin().positions)?;
    let elbow_centers = arms.each_ref().map(|arm| {
        arm.pose(&mut original, 0.0);
        original.joint_position(arm.joints[1]).to_array()
    });
    let stock = bake(&mut original, &crop, &arms)?;
    let mut supported = Animation::procedural(HUMANOID_GLB, &MATERIALS)?;
    supported.enable_elbow_support(HUMANOID_GLB, 1)?;
    let corrected = bake(&mut supported, &crop, &arms)?;
    let payload = json!({
        "fps": FPS,
        "frames": FRAME_COUNT,
        "vertices": crop.sources.len(),
        "angles": (0..FRAME_COUNT).map(|frame| curl(frame) * FLEX_DEGREES).collect::<Vec<_>>(),
        "elbowCenters": elbow_centers,
        "twistRatio": TWIST_DEGREES / FLEX_DEGREES,
        "positionScale": POSITION_SCALE,
        "indices": pack_u16(crop.indices)?,
        "bind": pack_f32(crop.bind.into_iter().flatten())?,
        "stock": stock,
        "corrected": corrected,
    });
    let template = include_str!("hammer_curl.html");
    let (prefix, suffix) = template
        .split_once("<!-- EMOMODEL_HAMMER_CURL -->")
        .context("missing curl data marker")?;
    let mut file =
        fs::File::create(output).with_context(|| format!("write {}", output.display()))?;
    file.write_all(prefix.as_bytes())?;
    serde_json::to_writer(&mut file, &payload)?;
    file.write_all(suffix.as_bytes())?;
    println!(
        "{FRAME_COUNT} curl poses, {} shared vertices per comparison, {}",
        crop.sources.len(),
        output.display()
    );
    Ok(())
}
