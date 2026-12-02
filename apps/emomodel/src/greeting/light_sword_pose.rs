use anyhow::{Context, Result};
use glam::{Mat3, Mat4, Quat, Vec3};

use super::light_sword::{FLIGHT_START_NS, GRIP_NS, Grip, READY_NS};
use crate::animation::{Animation, RigPose, two_bone_positions};

const FINGERS: [&str; 5] = ["Thumb", "Index", "Middle", "Ring", "Little"];
const GRIP_CENTER: Vec3 = Vec3::new(0.054, -0.016, 0.0);
const SETTLED: f32 = 0.50;
const FLIGHT_START: f32 = FLIGHT_START_NS as f32 * 1.0e-9;
const GRIP: f32 = GRIP_NS as f32 * 1.0e-9;
const READY: f32 = READY_NS as f32 * 1.0e-9;

pub(super) struct LightSwordPose {
    hips: usize,
    chest: usize,
    head: usize,
    arm: [usize; 3],
    fingers: [[usize; 3]; FINGERS.len()],
    relaxed_arms: [(usize, Quat); 4],
    neutral: RigPose,
    lengths: [f32; 2],
    bone_frames: [Mat3; 2],
}

impl LightSwordPose {
    pub(super) fn new(glb: &[u8], animation: &mut Animation) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse light sword gesture rig")?;
        let joint = |name: &str| {
            asset
                .nodes()
                .find(|node| node.name() == Some(name))
                .map(|node| node.index())
                .with_context(|| format!("missing light sword joint {name}"))
        };
        let hips = joint("J_Bip_C_Hips")?;
        let chest = joint("J_Bip_C_UpperChest")?;
        let head = joint("J_Bip_C_Head")?;
        let arm = [
            joint("J_Bip_R_UpperArm")?,
            joint("J_Bip_R_LowerArm")?,
            joint("J_Bip_R_Hand")?,
        ];
        let relaxed_arms = [
            (
                joint("J_Bip_L_UpperArm")?,
                Quat::from_rotation_z(74.0_f32.to_radians()),
            ),
            (
                joint("J_Bip_L_LowerArm")?,
                Quat::from_rotation_y(-12.0_f32.to_radians()),
            ),
            (arm[0], Quat::from_rotation_z(-74.0_f32.to_radians())),
            (arm[1], Quat::from_rotation_y(12.0_f32.to_radians())),
        ];
        let mut fingers = [[0; 3]; FINGERS.len()];
        for (finger, nodes) in FINGERS.into_iter().zip(&mut fingers) {
            for (segment, node) in nodes.iter_mut().enumerate() {
                *node = joint(&format!("J_Bip_R_{finger}{}", segment + 1))?;
            }
        }

        animation.apply_procedural(hips, Vec3::ZERO, &relaxed_arms);
        let mut neutral = RigPose::default();
        neutral.save(animation.joint_transforms(), Vec3::ZERO);
        let [shoulder, elbow, wrist] = arm.map(|node| animation.joint_position(node));
        let directions = [elbow - shoulder, wrist - elbow];
        let bone_frames = std::array::from_fn(|index| {
            let local = animation
                .joint_transform(arm[index])
                .inverse()
                .transform_vector3(directions[index]);
            frame(local, Vec3::Y)
        });
        Ok(Self {
            hips,
            chest,
            head,
            arm,
            fingers,
            relaxed_arms,
            neutral,
            lengths: directions.map(Vec3::length),
            bone_frames,
        })
    }

    /// Follow the arriving hilt with the right hand and return its actual attachment.
    pub(super) fn apply(
        &self,
        animation: &mut Animation,
        from: &RigPose,
        seconds: f32,
        floor_center: Vec3,
    ) -> Grip {
        if seconds < SETTLED && !from.joints.is_empty() {
            animation.blend_pose(
                from,
                &self.neutral.joints,
                self.neutral.offset,
                ease(seconds, 0.0, SETTLED),
            );
        } else {
            animation.apply_procedural(self.hips, Vec3::ZERO, &self.relaxed_arms);
        }

        let reach = ease(seconds, SETTLED, FLIGHT_START);
        let flight = ease(seconds, FLIGHT_START, GRIP);
        let settle = ease(seconds, GRIP, READY);
        let look = ease(seconds, 0.17, FLIGHT_START) * (1.0 - 0.83 * flight - 0.17 * settle);
        let chest = rotation(animation.joint_transform(self.chest));
        animation.orient_joint(
            self.chest,
            Quat::from_rotation_x((-6.0 * look).to_radians()) * chest,
        );
        let gaze = floor_center - animation.joint_position(self.head);
        let yaw = -gaze.x.atan2(-gaze.z).clamp(-0.49, 0.49) * look;
        let head = rotation(animation.joint_transform(self.head));
        animation.orient_joint(
            self.head,
            Quat::from_rotation_y(yaw) * Quat::from_rotation_x(-0.40 * look) * head,
        );

        if reach > 0.0 {
            self.place_arm(animation, floor_center, reach, flight, settle);
            self.pose_fingers(animation, reach, ease(seconds, GRIP - 0.16, GRIP));
        }

        let hand = animation.joint_transform(self.arm[2]);
        Grip {
            center: hand.transform_point3(GRIP_CENTER),
            blade_direction: -hand.z_axis.truncate().normalize(),
            face_direction: hand.x_axis.truncate().normalize(),
        }
    }

    fn place_arm(
        &self,
        animation: &mut Animation,
        floor_center: Vec3,
        reach: f32,
        flight: f32,
        settle: f32,
    ) {
        let [shoulder, elbow, wrist] = self.arm.map(|node| animation.joint_position(node));
        let hand = animation.joint_transform(self.arm[2]);
        let aim = (floor_center - shoulder).normalize();
        let seek = shoulder + aim * 0.45;
        let catch = shoulder + Vec3::new(0.21, -0.29, -0.20);
        let ready = shoulder + Vec3::new(0.22, -0.21, -0.25);
        let center = hand
            .transform_point3(GRIP_CENTER)
            .lerp(seek.lerp(catch, flight).lerp(ready, settle), reach);

        let open = Quat::from_mat3(&frame(aim, Vec3::new(-0.20, 1.0, -0.10)));
        let blade = Vec3::new(0.17 * settle, 1.0, -0.12 * settle).normalize();
        let knuckles = -blade;
        let forward = Vec3::new(0.22, -0.12, -1.0);
        let fingers = (forward - knuckles * forward.dot(knuckles)).normalize();
        let closed = Quat::from_mat3(&Mat3::from_cols(fingers, knuckles.cross(fingers), knuckles));
        let hand_rotation = rotation(hand).slerp(open.slerp(closed, flight), reach);
        let wrist_target = center - hand_rotation * GRIP_CENTER;

        let upper = elbow - shoulder;
        let lower = wrist - elbow;
        let pole = upper.normalize().lerp(Vec3::new(0.78, -0.34, 0.34), reach);
        let Some([target_elbow, target_wrist]) =
            two_bone_positions(shoulder, wrist_target, self.lengths, pole)
        else {
            return;
        };
        let aim_upper = target_elbow - shoulder;
        let aim_lower = target_wrist - target_elbow;
        let hinge = aim_upper.cross(aim_lower).normalize();
        let upper_rotation = rotation(animation.joint_transform(self.arm[0]));
        let lower_rotation = rotation(animation.joint_transform(self.arm[1]));
        for (index, (position, base, along, target)) in [
            (shoulder, upper_rotation, upper, aim_upper),
            (target_elbow, lower_rotation, lower, aim_lower),
        ]
        .into_iter()
        .enumerate()
        {
            let swing = Quat::from_rotation_arc(along.normalize(), target.normalize()) * base;
            let twist =
                Quat::from_mat3(&(frame(target, hinge) * self.bone_frames[index].transpose()));
            animation.place_joint(self.arm[index], position, swing.slerp(twist, reach));
        }
        animation.place_joint(self.arm[2], target_wrist, hand_rotation);
    }

    fn pose_fingers(&self, animation: &mut Animation, reach: f32, close: f32) {
        let open = [
            [6.0, 7.0, 4.0],
            [5.0, 7.0, 4.0],
            [7.0, 8.0, 5.0],
            [8.0, 10.0, 6.0],
            [12.0, 12.0, 7.0],
        ];
        let closed = [
            [2.0, 8.0, 26.0],
            [34.0, 70.0, 56.0],
            [37.0, 74.0, 56.0],
            [39.0, 72.0, 54.0],
            [36.0, 69.0, 52.0],
        ];
        let spread = [-15.0_f32, 7.0, 1.0, -3.0, -9.0];
        let thumb_opposition = [0.0, -43.0, -40.0];
        let offsets: [(usize, Quat); FINGERS.len() * 3] = std::array::from_fn(|index| {
            let (finger, segment) = (index / 3, index % 3);
            let bend =
                open[finger][segment] * reach * (1.0 - close) + closed[finger][segment] * close;
            let spread = if segment == 0 { spread[finger] } else { 0.0 };
            let opposition = if finger == 0 {
                thumb_opposition[segment]
            } else {
                0.0
            };
            let yaw = spread * reach * (1.0 - close) + opposition * close;
            let rotation =
                Quat::from_rotation_z(-bend.to_radians()) * Quat::from_rotation_y(yaw.to_radians());
            (self.fingers[finger][segment], rotation)
        });
        animation.apply_joint_offsets(&offsets);
    }
}

fn ease(seconds: f32, start: f32, end: f32) -> f32 {
    let t = ((seconds - start) / (end - start)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn rotation(transform: Mat4) -> Quat {
    transform.to_scale_rotation_translation().1.normalize()
}

fn frame(along: Vec3, up: Vec3) -> Mat3 {
    let x = along.normalize();
    let z = x.cross(up).normalize();
    Mat3::from_cols(x, z.cross(x), z)
}

#[cfg(test)]
mod tests {
    use super::super::{hand_contact::HandProbe, light_sword};
    use super::*;
    use crate::{HUMANOID_GLB, mesh::PREVIEW_MATERIALS};

    #[test]
    fn follows_the_floor_then_grips_with_planted_feet() -> Result<()> {
        let mut rig = Animation::procedural(HUMANOID_GLB, &PREVIEW_MATERIALS)?;
        let pose = LightSwordPose::new(HUMANOID_GLB, &mut rig)?;
        let asset = gltf::Gltf::from_slice(HUMANOID_GLB)?;
        let fixed = ["J_Bip_L_Foot", "J_Bip_R_Foot", "J_Bip_C_Hips"].map(|name| {
            asset
                .nodes()
                .find(|node| node.name() == Some(name))
                .expect("fixed joint")
                .index()
        });
        let planted = fixed.map(|node| rig.joint_transform(node));
        let mut from = pose.neutral.clone();
        from.offset = Vec3::new(-0.32, 0.12, 0.28);
        let floor = Vec3::new(0.60, 0.015, -0.36);
        pose.apply(&mut rig, &from, 0.0, floor);
        for (node, expected) in fixed.into_iter().zip(planted) {
            assert!(
                (rig.joint_position(node) - expected.w_axis.truncate() - from.offset).length()
                    < 1e-5
            );
        }

        let open = pose.apply(&mut rig, &from, FLIGHT_START, floor);
        assert!(open.face_direction.dot((floor - open.center).normalize()) > 0.98);
        let straightness = |rig: &Animation, nodes: [usize; 3]| {
            let [a, b, c] = nodes.map(|node| rig.joint_position(node));
            (b - a).normalize().dot((c - b).normalize())
        };
        assert!(straightness(&rig, pose.fingers[1]) > 0.97);

        let grasp = pose.apply(&mut rig, &from, GRIP, floor);
        assert!(grasp.center.y - open.center.y > 0.10);
        assert!(grasp.blade_direction.dot(Vec3::Y) > 0.99);
        for nodes in &pose.fingers[1..] {
            assert!(straightness(&rig, *nodes) < 0.55);
        }
        let ready = pose.apply(&mut rig, &from, READY, floor);
        assert!(ready.center.y - grasp.center.y > 0.05);
        assert_eq!(fixed.map(|node| rig.joint_transform(node)), planted);
        let hand = rig.joint_transform(pose.arm[2]);
        assert!(hand.transform_point3(GRIP_CENTER).distance(ready.center) < 1e-6);
        assert!(ready.blade_direction.dot(ready.face_direction).abs() < 1e-6);
        let hilt = light_sword::sample(READY_NS, floor, ready).hilt_vertices();
        let in_hand = hand.inverse();
        let (min, max) = hilt
            .into_iter()
            .map(|point| in_hand.transform_point3(point))
            .fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(min, max), point| (min.min(point), max.max(point)),
            );
        let probes = HandProbe::new(HUMANOID_GLB, rig.bind_positions(0).len())?;
        for &(tip, _) in &probes.sample(rig.skin().positions)[FINGERS.len()..] {
            let pad = in_hand.transform_point3(tip);
            assert!(pad.distance(pad.clamp(min, max)) < 0.01, "pad {pad:?}");
        }
        Ok(())
    }
}
