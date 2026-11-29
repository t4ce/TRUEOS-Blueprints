use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Quat, Vec3};
use gltf::animation::{Interpolation, Property, util::ReadOutputs};

const AVATAR_BIND: &[u8] = include_bytes!("../../emomodel/assets/AvatarSample_B.glb");

pub(crate) struct ShootClip {
    bind: BindPose,
    neck: RotationTrack,
    head: RotationTrack,
    duration: f32,
}

impl ShootClip {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let bytes =
            fs::read(path).with_context(|| format!("read Shoot clip {}", path.display()))?;
        Self::from_glb(&bytes).with_context(|| format!("load Shoot clip {}", path.display()))
    }

    fn from_glb(bytes: &[u8]) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(bytes).context("parse Shoot GLB")?;
        let blob = asset
            .blob
            .as_deref()
            .context("Shoot GLB has no BIN chunk")?;
        let mut animations = asset.animations();
        let animation = animations.next().context("Shoot GLB has no animation")?;
        ensure!(animations.next().is_none(), "expected one Shoot animation");
        let vrma = asset
            .extensions_used()
            .any(|name| name == "VRMC_vrm_animation");
        let bind = BindPose::load()?;
        let neck = RotationTrack::load(&animation, blob, ["J_Bip_C_Neck", "neck"], bind.neck, vrma)
            .context("load Shoot neck rotations")?;
        let head = RotationTrack::load(&animation, blob, ["J_Bip_C_Head", "head"], bind.head, vrma)
            .context("load Shoot head rotations")?;
        let duration = animation
            .channels()
            .filter_map(|channel| {
                channel
                    .reader(|buffer| embedded(buffer, blob))
                    .read_inputs()?
                    .last()
            })
            .filter(|seconds| seconds.is_finite())
            .fold(0.0, f32::max);
        Ok(Self {
            bind,
            neck,
            head,
            duration,
        })
    }

    pub(crate) fn duration(&self) -> f32 {
        self.duration
    }

    pub(crate) fn pose_at(&self, seconds: f32) -> [Mat4; 2] {
        let neck_world =
            self.bind.neck_parent * self.bind.neck.with_rotation(self.neck.at(seconds));
        let head_world = neck_world * self.bind.head.with_rotation(self.head.at(seconds));
        [
            neck_world * self.bind.neck_inverse,
            head_world * self.bind.head_inverse,
        ]
    }
}

struct RotationTrack {
    times: Vec<f32>,
    rotations: Vec<Quat>,
}

impl RotationTrack {
    fn load(
        animation: &gltf::Animation<'_>,
        blob: &[u8],
        names: [&str; 2],
        bind: RestJoint,
        vrma: bool,
    ) -> Result<Self> {
        let mut channels = animation.channels().filter(|channel| {
            let target = channel.target();
            target.property() == Property::Rotation
                && target
                    .node()
                    .name()
                    .is_some_and(|name| names.contains(&name))
        });
        let channel = channels.next().context("missing joint rotation channel")?;
        ensure!(
            channels.next().is_none(),
            "duplicate joint rotation channel"
        );
        ensure!(
            channel.sampler().interpolation() == Interpolation::Linear,
            "expected linear joint interpolation"
        );
        let reader = channel.reader(|buffer| embedded(buffer, blob));
        let times: Vec<_> = reader
            .read_inputs()
            .context("missing rotation key times")?
            .collect();
        ensure!(
            times.len() >= 2
                && times[0] >= 0.0
                && times.iter().all(|time| time.is_finite())
                && times.windows(2).all(|pair| pair[0] < pair[1]),
            "invalid rotation key times"
        );
        let Some(ReadOutputs::Rotations(rotations)) = reader.read_outputs() else {
            anyhow::bail!("missing rotation keys");
        };

        // The VRMA avatar faces +Z and has its left arm on +X. The preview rig
        // uses -Z and -X. A Y half-turn transfers rotations between those bases.
        let (before, after) = if vrma {
            let basis = Quat::from_xyzw(0.0, 1.0, 0.0, 0.0);
            let (_, source_bind, _) = channel.target().node().transform().decomposed();
            (
                bind.rotation * basis * unit_rotation(source_bind)?.conjugate(),
                basis.conjugate(),
            )
        } else {
            (Quat::IDENTITY, Quat::IDENTITY)
        };
        let rotations = rotations
            .into_f32()
            .map(|value| Ok((before * unit_rotation(value)? * after).normalize()))
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            rotations.len() == times.len(),
            "rotation key count mismatch"
        );
        Ok(Self { times, rotations })
    }

    fn at(&self, seconds: f32) -> Quat {
        let upper = self.times.partition_point(|&time| time < seconds);
        if upper == 0 {
            self.rotations[0]
        } else if upper == self.times.len() {
            self.rotations[upper - 1]
        } else {
            let lower = upper - 1;
            let fraction = (seconds - self.times[lower]) / (self.times[upper] - self.times[lower]);
            self.rotations[lower].slerp(self.rotations[upper], fraction)
        }
    }
}

struct BindPose {
    neck_parent: Mat4,
    neck: RestJoint,
    head: RestJoint,
    neck_inverse: Mat4,
    head_inverse: Mat4,
}

impl BindPose {
    fn load() -> Result<Self> {
        let avatar = gltf::Gltf::from_slice(AVATAR_BIND).context("parse avatar bind rig")?;
        let neck = avatar
            .nodes()
            .find(|node| node.name() == Some("J_Bip_C_Neck"))
            .context("missing avatar neck bind joint")?;
        let head = neck
            .children()
            .find(|node| node.name() == Some("J_Bip_C_Head"))
            .context("missing avatar head bind joint under neck")?;

        let mut parents = vec![None; avatar.nodes().len()];
        for node in avatar.nodes() {
            for child in node.children() {
                parents[child.index()] = Some(node.clone());
            }
        }
        let mut neck_parent = Mat4::IDENTITY;
        let mut parent = parents[neck.index()].as_ref();
        let mut depth = 0;
        while let Some(node) = parent {
            depth += 1;
            ensure!(depth < parents.len(), "cyclic avatar neck hierarchy");
            neck_parent = Mat4::from_cols_array_2d(&node.transform().matrix()) * neck_parent;
            parent = parents[node.index()].as_ref();
        }
        let neck = RestJoint::load(neck)?;
        let head = RestJoint::load(head)?;
        let neck_world = neck_parent * neck.with_rotation(neck.rotation);
        let head_world = neck_world * head.with_rotation(head.rotation);
        Ok(Self {
            neck_parent,
            neck,
            head,
            neck_inverse: neck_world.inverse(),
            head_inverse: head_world.inverse(),
        })
    }
}

#[derive(Clone, Copy)]
struct RestJoint {
    translation: Vec3,
    rotation: Quat,
    scale: Vec3,
}

impl RestJoint {
    fn load(node: gltf::Node<'_>) -> Result<Self> {
        let (translation, rotation, scale) = node.transform().decomposed();
        Ok(Self {
            translation: Vec3::from_array(translation),
            rotation: unit_rotation(rotation)?,
            scale: Vec3::from_array(scale),
        })
    }

    fn with_rotation(self, rotation: Quat) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, rotation, self.translation)
    }
}

fn embedded<'a>(buffer: gltf::Buffer<'_>, blob: &'a [u8]) -> Option<&'a [u8]> {
    matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob)
}

fn unit_rotation(value: [f32; 4]) -> Result<Quat> {
    let rotation = Quat::from_array(value);
    let length_squared = rotation.length_squared();
    ensure!(
        length_squared.is_finite() && length_squared > 1.0e-12,
        "invalid quaternion"
    );
    Ok(rotation.normalize())
}
