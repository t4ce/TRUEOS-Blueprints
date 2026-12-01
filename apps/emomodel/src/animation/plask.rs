use super::{Animation, Keyframes, joint_named, read_clip, smoothstep};
use anyhow::{Context, Result, ensure};
use glam::{Quat, Vec3};

const MOTION: &[u8] = include_bytes!("../../assets/plask-motion.glb");
const FIRST_CAPTURE_SECONDS: f32 = 1.0 / 30.0;
const LOOP_BRIDGE_SECONDS: f32 = 0.35;
const HIPS: &str = "J_Bip_C_Hips";
const REFLECT_X: Vec3 = Vec3::new(-1.0, 1.0, 1.0);

impl Animation {
    pub(crate) fn plask(avatar_glb: &[u8], materials: &[&str]) -> Result<Self> {
        let source = gltf::Gltf::from_slice(MOTION).context("parse Plask motion GLB")?;
        let mut clips = source.animations();
        let clip = clips.next().context("missing Plask motion clip")?;
        ensure!(clips.next().is_none(), "expected one Plask motion clip");
        let source_nodes: Vec<_> = source.nodes().collect();
        let (duration, mut channels) = read_clip(&source, clip, "Plask")?;
        let loop_duration = duration - FIRST_CAPTURE_SECONDS + LOOP_BRIDGE_SECONDS;
        let avatar = gltf::Gltf::from_slice(avatar_glb).context("parse Plask target avatar")?;
        let mut animation = Self::load_preview_rig(&avatar, avatar_glb, materials)?;
        for channel in &mut channels {
            let source_node = &source_nodes[channel.node];
            let name = source_node.name().context("unnamed Plask motion joint")?;
            let target = joint_named(&avatar, name)?;
            let (source_translation, source_rotation, _) = source_node.transform().decomposed();
            let target_rest = animation.nodes[target].rest;
            channel.node = target;

            // Babylon's zero key is the bind pose. The motion capture starts one frame later.
            ensure!(
                channel.times.len() > 1
                    && channel.times[0] == 0.0
                    && channel.times[1] >= FIRST_CAPTURE_SECONDS
                    && channel.times.last() == Some(&duration),
                "unexpected Plask key times for {name}"
            );
            channel.times.remove(0);
            for time in &mut channel.times {
                *time -= FIRST_CAPTURE_SECONDS;
            }
            channel.times.push(loop_duration);
            match &mut channel.values {
                Keyframes::Translations(values) => {
                    ensure!(name == HIPS, "unexpected Plask translation for {name}");
                    values.remove(0);
                    let [_, source_hip_height, _] = source_translation;
                    let scale = target_rest.translation.y / source_hip_height;
                    ensure!(scale.is_finite() && scale > 0.0, "invalid Plask rig scale");
                    // Center the captured path on the avatar while retaining the seated height.
                    let anchor = Vec3::new(values[0].x, source_hip_height, values[0].z);
                    for position in &mut *values {
                        *position =
                            target_rest.translation + (*position - anchor) * REFLECT_X * scale;
                    }
                    values.push(values[0]);
                }
                Keyframes::Rotations(values) => {
                    values.remove(0);
                    let undo_source_rest = Quat::from_array(source_rotation).normalize().inverse();
                    for rotation in &mut *values {
                        // The exported left arm points +X while the avatar's points -X.
                        let [x, y, z, w] = (undo_source_rest * *rotation).to_array();
                        *rotation = target_rest.rotation * Quat::from_xyzw(x, -y, -z, w);
                    }
                    values.push(values[0]);
                }
            }
        }
        animation.duration = loop_duration;
        animation.channels = channels;
        Ok(animation)
    }

    pub(crate) fn plask_loop_duration(&self) -> f32 {
        self.duration()
    }

    pub(crate) fn apply_plask_loop(&mut self, elapsed_seconds: f32) {
        let phase = elapsed_seconds.rem_euclid(self.plask_loop_duration());
        let bridge_start = self.plask_loop_duration() - LOOP_BRIDGE_SECONDS;
        let time = if phase > bridge_start {
            let at = (phase - bridge_start) / LOOP_BRIDGE_SECONDS;
            bridge_start + smoothstep(at) * LOOP_BRIDGE_SECONDS
        } else {
            phase
        };
        self.apply(time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, mesh::PREVIEW_MATERIALS};

    #[test]
    fn plask_maps_the_captured_pose_and_loops_without_the_export_t_pose() {
        let avatar = gltf::Gltf::from_slice(HUMANOID_GLB).unwrap();
        let left_arm = joint_named(&avatar, "J_Bip_L_UpperArm").unwrap();
        let hips = joint_named(&avatar, HIPS).unwrap();
        let mut animation = Animation::plask(HUMANOID_GLB, &PREVIEW_MATERIALS).unwrap();
        let period = animation.plask_loop_duration();
        assert!((period - 10.35).abs() < 1e-5);

        animation.apply_plask_loop(0.0);
        let initial_hips = animation.local[hips].translation;
        let initial_arm = animation.local[left_arm].rotation;
        let rest_hips = animation.nodes[hips].rest.translation;
        assert!(initial_arm.z > 0.65);
        assert!((0.6..0.7).contains(&initial_hips.y));
        assert_eq!(initial_hips.x, rest_hips.x);
        assert_eq!(initial_hips.z, rest_hips.z);

        animation.apply_plask_loop(8.0);
        let later_hips = animation.local[hips].translation;
        assert!((0.08..0.12).contains(&(later_hips.z - initial_hips.z)));
        animation.apply_plask_loop(3.0);
        assert!(
            animation.local[left_arm]
                .rotation
                .angle_between(initial_arm)
                > 0.05
        );

        animation.apply_plask_loop(period - 0.001);
        assert!(
            animation.local[hips]
                .translation
                .abs_diff_eq(initial_hips, 1e-4)
        );
        assert!(
            animation.local[left_arm]
                .rotation
                .angle_between(initial_arm)
                < 0.001
        );
        animation.apply_plask_loop(period);
        assert_eq!(animation.local[hips].translation, initial_hips);
        assert_eq!(animation.local[left_arm].rotation, initial_arm);
    }
}
