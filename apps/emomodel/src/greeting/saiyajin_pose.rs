use anyhow::{Context, Result};
use glam::{Quat, Vec3};

use crate::animation::{Animation, RigPose, mirrored_arm_rotations};

const FINGERS: [(&str, [f32; 3]); 5] = [
    ("Thumb", [22.0, 35.0, 16.0]),
    ("Index", [60.0, 74.0, 35.0]),
    ("Middle", [65.0, 76.0, 34.0]),
    ("Ring", [68.0, 80.0, 38.0]),
    ("Little", [72.0, 83.0, 40.0]),
];
const HOVER_HEIGHT: f32 = 0.19;
pub(super) const HOVER_BOB_START: f32 = 1.9;
pub(super) const HOVER_BOB_RATE: f32 = 2.2;
pub(super) const HOVER_BOB_AMPLITUDE: f32 = 0.010;
const ARM_LOWER_END: f32 = 4.25;
const ARM_PHASE_DELAY: f32 = 0.09;
pub(super) const POWER_UP_SECONDS: f32 = ARM_LOWER_END + 2.0 * ARM_PHASE_DELAY;
pub(super) const WIND_PULSE_NS: u64 = 250_000_000;
pub(super) const WIND_GUST_PERIOD_NS: u64 = 2_000_000_000;
pub(super) const WIND_GUST_DURATION_NS: u64 = 3 * WIND_PULSE_NS;

pub(super) struct SaiyajinPose {
    hips: usize,
    spine: usize,
    chest: usize,
    head: usize,
    sides: [Side; 2],
    rotations: Vec<(usize, Quat)>,
    settled: RigPose,
}

struct Side {
    sign: f32,
    leg: [usize; 3],
    arm: [usize; 3],
    fingers: [[usize; 3]; FINGERS.len()],
    ready: [Quat; 3],
    charge: [Quat; 3],
    hold: [Quat; 3],
}

impl SaiyajinPose {
    pub(super) fn new(glb: &[u8]) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse Saiyajin avatar")?;
        let joint = |name: &str| {
            asset
                .nodes()
                .find(|node| node.name() == Some(name))
                .map(|node| node.index())
                .with_context(|| format!("missing Saiyajin joint {name}"))
        };
        let side = |letter, sign| -> Result<_> {
            let named = |name: &str| joint(&format!("J_Bip_{letter}_{name}"));
            let chain = |[upper, lower, end]: [&str; 3]| -> Result<_> {
                Ok([named(upper)?, named(lower)?, named(end)?])
            };
            let mut fingers = [[0; 3]; FINGERS.len()];
            for ((finger, _), nodes) in FINGERS.into_iter().zip(&mut fingers) {
                for (index, node) in nodes.iter_mut().enumerate() {
                    *node = named(&format!("{finger}{}", index + 1))?;
                }
            }
            Ok(Side {
                sign,
                leg: chain(["UpperLeg", "LowerLeg", "Foot"])?,
                arm: chain(["UpperArm", "LowerArm", "Hand"])?,
                fingers,
                ready: mirrored_arm_rotations(
                    sign,
                    [[0.16, -0.99, 0.04], [0.22, -0.96, -0.18]],
                    [0.0, -3.0],
                ),
                charge: mirrored_arm_rotations(
                    sign,
                    [[0.50, -0.86, 0.08], [0.54, 0.12, -0.84]],
                    [-10.0, -9.0],
                ),
                hold: mirrored_arm_rotations(
                    sign,
                    [[0.25, -0.97, 0.02], [0.25, -0.95, -0.22]],
                    [-4.0, -3.0],
                ),
            })
        };
        Ok(Self {
            hips: joint("J_Bip_C_Hips")?,
            spine: joint("J_Bip_C_Spine")?,
            chest: joint("J_Bip_C_Chest")?,
            head: joint("J_Bip_C_Head")?,
            sides: [side('L', -1.0)?, side('R', 1.0)?],
            rotations: Vec::with_capacity(3 + 2 * (3 + 3 + FINGERS.len() * 3)),
            settled: RigPose::default(),
        })
    }

    /// Take over from the captured preview pose. Zero seconds is the end of the orbit.
    pub(super) fn apply(&mut self, rig: &mut Animation, from: &RigPose, seconds: f32) {
        let lift = ease(seconds, 0.0, HOVER_BOB_START);
        let release = ease(seconds, 2.55, 4.35);
        let tension = ease(seconds, 0.15, 1.85) * (1.0 - release);
        let gust_phase = seconds.rem_euclid(WIND_GUST_PERIOD_NS as f32 * 1e-9);
        let gust_end = WIND_GUST_DURATION_NS as f32 * 1e-9;
        // The arms follow the whole burst while the hair responds to each pulse.
        let gust_lean = ease(gust_phase, 0.0, 0.35)
            * (1.0 - ease(gust_phase, gust_end, gust_end + 0.4))
            * ease(seconds, POWER_UP_SECONDS, POWER_UP_SECONDS + 0.25);
        let arm_spread = (5.0 + 5.0 * gust_lean).to_radians();
        let hover = lift * HOVER_HEIGHT
            + ease(seconds, HOVER_BOB_START, 3.0)
                * ((seconds - HOVER_BOB_START) * HOVER_BOB_RATE).sin()
                * HOVER_BOB_AMPLITUDE;
        self.rotations.clear();
        self.rotations.extend([
            (self.spine, pitch(-4.0 * tension)),
            (self.chest, pitch(2.0 * tension)),
            (self.head, pitch(-8.0 * tension + 2.0 * release)),
        ]);
        for side in &self.sides {
            let sign = side.sign;
            let spread = (sign * 13.0 * lift).to_radians();
            let [thigh, shin, foot] = side.leg;
            self.rotations.extend([
                (thigh, Quat::from_rotation_z(spread) * pitch(5.0 * lift)),
                (shin, pitch(-9.0 * lift)),
                (
                    foot,
                    Quat::from_rotation_z(-spread * 0.7)
                        * Quat::from_rotation_y((-sign * 9.0 * lift).to_radians())
                        * pitch(-6.0 * lift),
                ),
            ]);
            let mut hold = side.hold;
            hold[0] = Quat::from_rotation_z(sign * arm_spread) * hold[0];
            for (index, joint) in side.arm.into_iter().enumerate() {
                let delay = index as f32 * ARM_PHASE_DELAY;
                let curl = ease(seconds, 0.1 + delay, 1.65 + delay);
                let down = ease(seconds, 2.55 + delay, ARM_LOWER_END + delay);
                self.rotations.push((
                    joint,
                    side.ready[index]
                        .slerp(side.charge[index], curl)
                        .slerp(hold[index], down),
                ));
            }
            let grip = 0.12 + 0.88 * ease(seconds, 0.5, 1.86) - 0.30 * release;
            for ((finger, angles), joints) in FINGERS.into_iter().zip(side.fingers) {
                for (segment, (joint, angle)) in joints.into_iter().zip(angles).enumerate() {
                    let mut rotation = Quat::from_rotation_z((-sign * grip * angle).to_radians());
                    if finger == "Thumb" && segment == 0 {
                        rotation *= Quat::from_rotation_y((-sign * grip * 22.0).to_radians());
                    }
                    self.rotations.push((joint, rotation));
                }
            }
        }
        rig.apply_procedural(self.hips, Vec3::Y * hover, &self.rotations);
        let settle = ease(seconds, -7.0, -5.2);
        if settle < 1.0 && !from.joints.is_empty() {
            self.settled.save(rig.joint_transforms(), Vec3::ZERO);
            rig.blend_pose(from, &self.settled.joints, self.settled.offset, settle);
        }
    }
}

fn ease(time: f32, start: f32, end: f32) -> f32 {
    let progress = ((time - start) / (end - start)).clamp(0.0, 1.0);
    progress * progress * (3.0 - 2.0 * progress)
}

fn pitch(degrees: f32) -> Quat {
    Quat::from_rotation_x(degrees.to_radians())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, mesh::BODY_MATERIAL};

    #[test]
    fn hovering_arms_spread_out_with_the_gust() {
        let mut pose = SaiyajinPose::new(HUMANOID_GLB).unwrap();
        let mut rig = Animation::procedural(HUMANOID_GLB, &[BODY_MATERIAL]).unwrap();
        let from = RigPose::default();
        let mut upper_arm_angles = |seconds| {
            pose.apply(&mut rig, &from, seconds);
            let world = rig.joint_transforms();
            pose.sides.each_ref().map(|side| {
                let [upper, elbow, _] = side.arm;
                let direction = (world[elbow].w_axis - world[upper].w_axis).truncate();
                (side.sign * direction.x).atan2(-direction.y).to_degrees()
            })
        };
        let calm = upper_arm_angles(5.6);
        let gust = upper_arm_angles(6.5);
        let settled = upper_arm_angles(7.6);
        for ((calm, gust), settled) in calm.into_iter().zip(gust).zip(settled) {
            let authored_angle = 0.25_f32.atan2(0.97).to_degrees();
            assert!((calm - authored_angle - 5.0).abs() < 0.1);
            assert!((gust - calm - 5.0).abs() < 0.1);
            assert!((settled - calm).abs() < 0.1);
        }
    }
}
