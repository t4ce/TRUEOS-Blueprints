use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use glam::{Quat, Vec3};
use gltf::animation::{Interpolation, Property, util::ReadOutputs};

pub(crate) struct SpinClip {
    times: Vec<f32>,
    rotations: Vec<Quat>,
    duration: f32,
}

impl SpinClip {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read spin clip {}", path.display()))?;
        Self::from_glb(&bytes).with_context(|| format!("load spin clip {}", path.display()))
    }

    fn from_glb(bytes: &[u8]) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(bytes).context("parse spin GLB")?;
        let blob = asset.blob.as_deref().context("spin GLB has no BIN chunk")?;
        let embedded = |buffer: gltf::Buffer<'_>| {
            matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob)
        };
        let mut channels = asset.animations().flat_map(|animation| {
            animation
                .channels()
                .filter(|channel| {
                    let target = channel.target();
                    target.property() == Property::Rotation
                        && matches!(target.node().name(), Some("hips" | "J_Bip_C_Hips"))
                })
                .map(move |channel| (animation.clone(), channel))
        });
        let (animation, channel) = channels.next().context("spin clip has no hips rotation")?;
        ensure!(
            channels.next().is_none(),
            "spin clip has multiple hips rotations"
        );
        ensure!(
            channel.sampler().interpolation() == Interpolation::Linear,
            "expected linear spin interpolation"
        );

        let hips = channel.target().node();
        let (_, bind_rotation, _) = hips.transform().decomposed();
        let bind_inverse = unit_rotation(bind_rotation)?.conjugate();
        let mut parents = vec![None; asset.nodes().len()];
        for node in asset.nodes() {
            for child in node.children() {
                parents[child.index()] = Some(node.index());
            }
        }
        let mut ancestor = parents[hips.index()];
        let mut parent_rotation = Quat::IDENTITY;
        let mut depth = 0;
        while let Some(index) = ancestor {
            depth += 1;
            ensure!(depth < parents.len(), "cyclic spin hips hierarchy");
            ensure!(
                !animation.channels().any(|channel| {
                    let target = channel.target();
                    target.node().index() == index && target.property() == Property::Rotation
                }),
                "expected static spin hips parents"
            );
            let parent = asset
                .nodes()
                .nth(index)
                .context("missing spin hips parent")?;
            let (_, rotation, _) = parent.transform().decomposed();
            parent_rotation = unit_rotation(rotation)? * parent_rotation;
            ancestor = parents[index];
        }
        let bind_world_inverse = bind_inverse * parent_rotation.conjugate();

        let reader = channel.reader(embedded);
        let times: Vec<_> = reader
            .read_inputs()
            .context("missing spin key times")?
            .collect();
        ensure!(
            times.len() >= 2
                && times[0] >= 0.0
                && times.iter().all(|time| time.is_finite())
                && times.windows(2).all(|pair| pair[0] < pair[1]),
            "invalid spin key times"
        );
        let Some(ReadOutputs::Rotations(rotations)) = reader.read_outputs() else {
            anyhow::bail!("missing spin rotation values");
        };
        let rotations = rotations
            .into_f32()
            .map(|value| {
                let rotation = unit_rotation(value)?;
                Ok((parent_rotation * rotation * bind_world_inverse).normalize())
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(
            rotations.len() == times.len(),
            "spin rotation count does not match key times"
        );
        let duration = animation
            .channels()
            .filter_map(|channel| channel.reader(embedded).read_inputs()?.last())
            .filter(|time| time.is_finite())
            .fold(times[times.len() - 1], f32::max);
        Ok(Self {
            times,
            rotations,
            duration,
        })
    }

    pub(crate) fn duration(&self) -> f32 {
        self.duration
    }

    pub(crate) fn yaw_at(&self, seconds: f32) -> f32 {
        let upper = self.times.partition_point(|&key| key < seconds);
        let last = self.times.len() - 1;
        let rotation = if upper == 0 {
            self.rotations[0]
        } else if upper > last {
            self.rotations[last]
        } else {
            let lower = upper - 1;
            let blend = (seconds - self.times[lower]) / (self.times[upper] - self.times[lower]);
            self.rotations[lower].slerp(self.rotations[upper], blend)
        };
        let rear = rotation * Vec3::Z;
        if rear.x.hypot(rear.z) > 1.0e-5 {
            rear.x.atan2(rear.z)
        } else {
            let right = rotation * Vec3::X;
            (-right.z).atan2(right.x)
        }
    }
}

fn unit_rotation(value: [f32; 4]) -> Result<Quat> {
    let rotation = Quat::from_array(value);
    let length_squared = rotation.length_squared();
    ensure!(
        length_squared.is_finite() && length_squared > 1.0e-12,
        "invalid spin quaternion"
    );
    Ok(rotation.normalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spin_yaw_uses_shortest_quaternion_arc() {
        let clip = SpinClip {
            times: vec![0.2, 1.0],
            rotations: vec![
                Quat::from_rotation_y(170.0_f32.to_radians()),
                Quat::from_rotation_y(-170.0_f32.to_radians()),
            ],
            duration: 1.4,
        };
        assert!((clip.yaw_at(0.6).abs().to_degrees() - 180.0).abs() < 1.0e-3);
        assert!((clip.yaw_at(0.0).to_degrees() - 170.0).abs() < 1.0e-3);
        assert!((clip.yaw_at(clip.duration()).to_degrees() + 170.0).abs() < 1.0e-3);
    }
}
