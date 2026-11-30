use anyhow::{Context, Result};
use glam::{Mat4, Quat, Vec3};

use super::{foot_contact::FootProbe, reel::PlacedPose};
use crate::animation::{Animation, RigPose, mirrored_arm_rotations};

const FINGERS: [(&str, [f32; 3]); 5] = [
    ("Thumb", [22.0, 35.0, 16.0]),
    ("Index", [60.0, 74.0, 35.0]),
    ("Middle", [65.0, 76.0, 34.0]),
    ("Ring", [68.0, 80.0, 38.0]),
    ("Little", [72.0, 83.0, 40.0]),
];
pub(super) const HOVER_HEIGHT: f32 = 0.19;
pub(super) const HOVER_BOB_START: f32 = 1.9;
pub(super) const HOVER_BOB_RATE: f32 = 2.2;
pub(super) const HOVER_BOB_AMPLITUDE: f32 = 0.010;
const ARM_LOWER_END: f32 = 4.25;
const ARM_PHASE_DELAY: f32 = 0.09;
pub(super) const POWER_UP_SECONDS: f32 = ARM_LOWER_END + 2.0 * ARM_PHASE_DELAY;
const ARM_SWAY_SECONDS: f64 = 5.0;

pub(super) struct SoftRng(u64);

impl SoftRng {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub(super) fn unit(&mut self) -> f64 {
        // Same xorshift stream as the Blueprint UI SoftRng.
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
}

struct ArmSway {
    seed: u64,
    rng: SoftRng,
    interruption_start: f64,
    duration: f64,
    speed: f64,
    completed_through: f64,
    lost_seconds: f64,
}

impl ArmSway {
    fn new(seed: u64) -> Self {
        let mut sway = Self {
            seed,
            rng: SoftRng::new(seed),
            interruption_start: 0.0,
            duration: 0.0,
            speed: 1.0,
            completed_through: 0.0,
            lost_seconds: 0.0,
        };
        sway.schedule_next();
        sway
    }

    fn schedule_next(&mut self) {
        self.interruption_start += 2.0 + 2.0 * self.rng.unit();
        (self.duration, self.speed) = if self.rng.unit() < 0.5 {
            (0.5 + 0.5 * self.rng.unit(), 0.0)
        } else {
            (2.0, 0.5)
        };
    }

    fn motion_time(&mut self, seconds: f64) -> f64 {
        if seconds < self.completed_through {
            *self = Self::new(self.seed);
        }
        while seconds >= self.interruption_start + self.duration {
            self.completed_through = self.interruption_start + self.duration;
            self.lost_seconds += self.duration * (1.0 - self.speed);
            self.schedule_next();
        }
        // Remove only the elapsed part of the current interruption so the
        // sway resumes at the same angle even if a frame skips a boundary.
        let slowed_seconds = (seconds - self.interruption_start).max(0.0);
        seconds - self.lost_seconds - slowed_seconds * (1.0 - self.speed)
    }

    fn spread(&mut self, seconds: f32) -> f32 {
        let elapsed = f64::from((seconds - POWER_UP_SECONDS).max(0.0));
        let phase = self.motion_time(elapsed) * std::f64::consts::TAU / ARM_SWAY_SECONDS;
        let opening = 0.5 - 0.5 * phase.cos();
        (5.0 + 5.0 * opening as f32).to_radians()
    }
}

pub(super) struct SaiyajinPose {
    hips: usize,
    spine: usize,
    chest: usize,
    head: usize,
    sides: [Side; 2],
    rotations: Vec<(usize, Quat)>,
    settled: RigPose,
    arm_sway: ArmSway,
    cloud_seat: RigPose,
    cloud_placed: RigPose,
    cloud_hover: RigPose,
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
            arm_sway: ArmSway::new(1),
            cloud_seat: RigPose::default(),
            cloud_placed: RigPose::default(),
            cloud_hover: RigPose::default(),
        })
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn restart_arm_sway(&mut self, seed: u64) {
        self.arm_sway = ArmSway::new(seed);
    }

    /// Keep the opening Greeting crouch in cloud-local coordinates.
    pub(super) fn set_cloud_seat(&mut self, pose: &PlacedPose<'_>, feet: &FootProbe) {
        let points = feet.sample(pose.positions).map(|foot| foot.points());
        let mut center = points.iter().flatten().map(|point| point.0).sum::<Vec3>() / 4.0;
        center.y = points
            .iter()
            .flatten()
            .map(|point| point.0.y)
            .fold(f32::INFINITY, f32::min);
        let recenter = Mat4::from_quat(pose.body_yaw.conjugate())
            * Mat4::from_translation(pose.world_offset - center);
        self.cloud_seat.joints.clear();
        self.cloud_seat
            .joints
            .extend(pose.joint_world.iter().map(|&joint| recenter * joint));
    }

    /// Mix the current hover into the ride and back through the jump.
    pub(super) fn apply_cloud(
        &mut self,
        rig: &mut Animation,
        support: Vec3,
        yaw: f32,
        seat: f32,
        jump: f32,
    ) {
        if seat <= 0.0 || jump >= 1.0 {
            return;
        }
        let jump = jump.max(0.0);
        self.cloud_hover.save(
            rig.joint_transforms(),
            Vec3::Y * (1.55 * jump * (1.0 - jump).powi(2)),
        );
        if self.cloud_seat.joints.is_empty() {
            self.prepare_cloud_fallback(rig);
        }
        let turn = Mat4::from_rotation_y(yaw);
        self.cloud_placed.joints.clear();
        self.cloud_placed
            .joints
            .extend(self.cloud_seat.joints.iter().map(|&joint| turn * joint));
        self.cloud_placed.offset = support + self.cloud_hover.offset;
        rig.blend_pose(
            &self.cloud_hover,
            &self.cloud_placed.joints,
            self.cloud_placed.offset,
            seat * (1.0 - ease(jump, 0.0, 1.0)),
        );
    }

    fn prepare_cloud_fallback(&mut self, rig: &mut Animation) {
        rig.apply(0.0);
        let ankles = self.sides.each_ref().map(|side| side.leg[2]);
        let rest_ankle_height = rig.joint_position(ankles[0]).y;
        self.rotations.clear();
        self.rotations.extend([
            (self.spine, pitch(-22.0)),
            (self.chest, pitch(-14.0)),
            (self.head, pitch(28.0)),
        ]);
        for side in &self.sides {
            let [thigh, shin, _] = side.leg;
            let stance = Quat::from_rotation_z((-side.sign * 5.0).to_radians());
            self.rotations
                .extend([(thigh, stance * pitch(84.0)), (shin, pitch(-140.0))]);
            let arms = mirrored_arm_rotations(
                side.sign,
                [[0.48, -0.82, -0.30], [-0.08, -0.86, -0.48]],
                [0.0, 4.0],
            );
            self.rotations.extend(side.arm.into_iter().zip(arms));
        }
        rig.apply_procedural(self.hips, Vec3::ZERO, &self.rotations);
        for ankle in ankles {
            rig.orient_joint(ankle, Quat::IDENTITY);
        }
        let [left, right] = ankles.map(|ankle| rig.joint_position(ankle));
        let center = Vec3::new(
            (left.x + right.x) * 0.5,
            left.y.min(right.y) - rest_ankle_height,
            (left.z + right.z) * 0.5 - 0.06,
        );
        let recenter = Mat4::from_translation(-center);
        self.cloud_seat
            .joints
            .extend(rig.joint_transforms().iter().map(|&joint| recenter * joint));
    }

    /// Take over from the captured preview pose. Zero seconds is the end of the orbit.
    pub(super) fn apply(&mut self, rig: &mut Animation, from: &RigPose, seconds: f32) {
        let lift = ease(seconds, 0.0, HOVER_BOB_START);
        let release = ease(seconds, 2.55, 4.35);
        let tension = ease(seconds, 0.15, 1.85) * (1.0 - release);
        let arm_spread = self.arm_sway.spread(seconds);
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
    fn arm_sway_keeps_its_phase_through_holds_and_half_speed() {
        let mut sway = ArmSway::new(1);
        let mut previous_start = 0.0;
        let mut held = false;
        let mut slowed = false;
        for _ in 0..16 {
            let start = sway.interruption_start;
            let duration = sway.duration;
            let speed = sway.speed;
            assert!((2.0..=4.0).contains(&(start - previous_start)));
            if speed == 0.0 {
                assert!((0.5..=1.0).contains(&duration));
                held = true;
            } else {
                assert_eq!((duration, speed), (2.0, 0.5));
                slowed = true;
            }
            let before = sway.motion_time(start);
            let middle = sway.motion_time(start + duration / 2.0);
            let after = sway.motion_time(start + duration);
            assert!((middle - before - duration * speed / 2.0).abs() < 1e-9);
            assert!((after - before - duration * speed).abs() < 1e-9);
            previous_start = start;
        }
        assert!(held && slowed);
        assert_eq!(sway.motion_time(1.0), 1.0);
    }

    #[test]
    fn hovering_arms_sway_with_eased_turnarounds() {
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
        let low = upper_arm_angles(POWER_UP_SECONDS);
        let leaving_low = upper_arm_angles(POWER_UP_SECONDS + 0.1);
        let before_middle = upper_arm_angles(POWER_UP_SECONDS + 1.15);
        let middle = upper_arm_angles(POWER_UP_SECONDS + 1.25);
        for side in 0..2 {
            let authored_angle = 0.25_f32.atan2(0.97).to_degrees();
            assert!((low[side] - authored_angle - 5.0).abs() < 0.1);
            assert!((middle[side] - low[side] - 2.5).abs() < 0.1);
            let near_turnaround = leaving_low[side] - low[side];
            let near_middle = middle[side] - before_middle[side];
            assert!(near_turnaround > 0.0 && near_turnaround < near_middle);
        }
    }
}
