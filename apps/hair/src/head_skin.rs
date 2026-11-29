use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use glam::Vec3;

const SKINNED_AVATAR: &[u8] = include_bytes!("../../emomodel/assets/AvatarSample_B.glb");
const BODY: &str = "N00_000_00_Body_00_SKIN (Instance)";
const FACE: &str = "N00_000_00_Face_00_SKIN (Instance)";
const HEAD_JOINTS: [&str; 2] = ["J_Bip_C_Neck", "J_Bip_C_Head"];
const STATIONARY: [f32; 2] = [0.0, 0.0];
const RIGID_HEAD: [f32; 2] = [0.0, 1.0];

type WeightsByPosition = HashMap<[u32; 3], [f32; 2]>;

pub(crate) struct HeadSkin {
    body: WeightsByPosition,
    face: WeightsByPosition,
}

impl HeadSkin {
    pub(crate) fn load() -> Result<Self> {
        let avatar = gltf::Gltf::from_slice(SKINNED_AVATAR).context("parse the EmoModel skin")?;
        let blob = avatar
            .blob
            .as_deref()
            .context("missing EmoModel skin buffer")?;
        Ok(Self {
            body: skin_weights(&avatar, blob, BODY)?,
            face: skin_weights(&avatar, blob, FACE)?,
        })
    }

    /// Neck and head influences of a vertex in the static Hair preview fixture.
    pub(crate) fn weights(&self, material: Option<&str>, position: Vec3) -> [f32; 2] {
        match material {
            Some(BODY) => self
                .body
                .get(&position_key(position.to_array()))
                .copied()
                .unwrap_or(STATIONARY),
            Some(FACE) => self
                .face
                .get(&position_key(position.to_array()))
                .copied()
                .unwrap_or(RIGID_HEAD),
            Some(
                "N00_000_00_FaceMouth_00_FACE (Instance)"
                | "N00_000_00_EyeIris_00_EYE (Instance)"
                | "N00_000_00_EyeHighlight_00_EYE (Instance)"
                | "Hair"
                | "Hair Accessory Stars"
                | "Hair Accessory Pins",
            ) => RIGID_HEAD,
            _ => STATIONARY,
        }
    }
}

fn skin_weights(avatar: &gltf::Gltf, blob: &[u8], material: &str) -> Result<WeightsByPosition> {
    let (primitive, skin) = avatar
        .nodes()
        .find_map(|node| {
            let skin = node.skin()?;
            let primitive = node
                .mesh()?
                .primitives()
                .find(|primitive| primitive.material().name() == Some(material))?;
            Some((primitive, skin))
        })
        .with_context(|| format!("missing skinned material {material}"))?;
    let joint_index = |name| -> Result<u16> {
        let index = skin
            .joints()
            .position(|joint| joint.name() == Some(name))
            .with_context(|| format!("missing skin joint {name}"))?;
        Ok(u16::try_from(index)?)
    };
    let [neck, head] = HEAD_JOINTS;
    let neck = joint_index(neck)?;
    let head = joint_index(head)?;
    let reader = primitive
        .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
    let positions = reader.read_positions().context("missing skin positions")?;
    let joints = reader
        .read_joints(0)
        .context("missing skin joints")?
        .into_u16();
    let weights = reader
        .read_weights(0)
        .context("missing skin weights")?
        .into_f32();
    ensure!(
        positions.len() == joints.len() && positions.len() == weights.len(),
        "inconsistent EmoModel skin streams"
    );
    let mut mapped = WeightsByPosition::new();
    for ((position, joints), weights) in positions.zip(joints).zip(weights) {
        let mut pair = STATIONARY;
        for (joint, weight) in joints.into_iter().zip(weights) {
            if joint == neck {
                pair[0] += weight;
            } else if joint == head {
                pair[1] += weight;
            }
        }
        if pair != STATIONARY || material == FACE {
            mapped.insert(position_key(position), pair);
        }
    }
    Ok(mapped)
}

fn position_key(position: [f32; 3]) -> [u32; 3] {
    position.map(|component| {
        if component == 0.0 {
            0
        } else {
            component.to_bits()
        }
    })
}
