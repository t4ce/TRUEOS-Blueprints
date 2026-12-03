use anyhow::{Context, Result};
use glam::{EulerRot, Quat, Vec3};

use crate::animation::{Animation, mirrored_arm_rotations};

const SECOND_NS: u64 = 1_000_000_000;
const ACCELERATE_NS: u64 = 2 * SECOND_NS;
const DECELERATE_NS: u64 = 5 * SECOND_NS;
const CHANGE_NS: u64 = 600_000_000;
pub(super) const DURATION_NS: u64 = 7_500_000_000;

pub(super) struct Locomotion {
    hips: usize,
    spine: usize,
    chest: usize,
    arms: [[usize; 3]; 2],
    legs: [[usize; 3]; 2],
    ankles: [Vec3; 2],
    foot_rotations: [Quat; 2],
}

impl Locomotion {
    pub(super) fn new(glb: &[u8], rig: &mut Animation) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse locomotion avatar")?;
        let joint = |name: &str| {
            asset
                .nodes()
                .find(|node| node.name() == Some(name))
                .map(|node| node.index())
                .with_context(|| format!("missing locomotion joint {name}"))
        };
        let chain = |side, [upper, lower, end]: [&str; 3]| -> Result<_> {
            Ok([
                joint(&format!("J_Bip_{side}_{upper}"))?,
                joint(&format!("J_Bip_{side}_{lower}"))?,
                joint(&format!("J_Bip_{side}_{end}"))?,
            ])
        };
        let legs = [
            chain('L', ["UpperLeg", "LowerLeg", "Foot"])?,
            chain('R', ["UpperLeg", "LowerLeg", "Foot"])?,
        ];
        rig.apply(0.0);
        Ok(Self {
            hips: joint("J_Bip_C_Hips")?,
            spine: joint("J_Bip_C_Spine")?,
            chest: joint("J_Bip_C_Chest")?,
            arms: [
                chain('L', ["UpperArm", "LowerArm", "Hand"])?,
                chain('R', ["UpperArm", "LowerArm", "Hand"])?,
            ],
            legs,
            ankles: legs.map(|leg| rig.joint_position(leg[2])),
            foot_rotations: legs.map(|leg| {
                rig.joint_transform(leg[2])
                    .to_scale_rotation_translation()
                    .1
                    .normalize()
            }),
        })
    }

    pub(super) fn apply(&self, rig: &mut Animation, elapsed_ns: u64) {
        let gait = Gait::sample(elapsed_ns);
        let angle = gait.cycle * std::f32::consts::TAU;
        let weight = angle.sin();
        let bounce = weight * weight;
        let turn = angle.cos() * mix(0.075, 0.13, gait.run);
        let lean = mix(-0.035, -0.16, gait.run);
        let feet = [gait.foot(0.0), gait.foot(0.5)];
        let flight = feet[0].lift.min(feet[1].lift);
        let root = Vec3::new(
            -weight * mix(0.018, 0.012, gait.run),
            -mix(0.034, 0.082, gait.run) + bounce * 0.012 + flight,
            0.0,
        );
        let mut rotations = [(0, Quat::IDENTITY); 13];
        rotations[..3].copy_from_slice(&[
            (
                self.hips,
                Quat::from_euler(EulerRot::YXZ, turn, 0.0, 0.035 * weight),
            ),
            (
                self.spine,
                Quat::from_euler(EulerRot::YXZ, -0.6 * turn, lean, -0.025 * weight),
            ),
            (self.chest, Quat::from_rotation_y(-0.9 * turn)),
        ]);
        for (side, foot) in feet.iter().enumerate() {
            let sign = [-1.0, 1.0][side];
            // The arm goes back as the leg on the same side reaches forward.
            let swing = -foot.travel * mix(1.7, 2.45, gait.run);
            let arm = mirrored_arm_rotations(
                sign,
                [
                    [0.24, -0.94, swing],
                    [
                        0.20,
                        mix(-0.89, -0.26, gait.run),
                        swing - mix(0.30, 0.79, gait.run),
                    ],
                ],
                [-5.0, 4.0],
            );
            let [thigh, shin, _] = self.legs[side];
            let at = 3 + side * 5;
            rotations[at..at + 5].copy_from_slice(&[
                (self.arms[side][0], arm[0]),
                (self.arms[side][1], arm[1]),
                (self.arms[side][2], arm[2]),
                // Give the foot solver a forward knee plane to preserve.
                (thigh, Quat::from_rotation_x(0.28)),
                (shin, Quat::from_rotation_x(-0.54)),
            ]);
        }
        rig.apply_procedural(self.hips, root, &rotations);
        for (side, foot) in feet.iter().enumerate() {
            rig.place_foot(
                self.legs[side],
                self.ankles[side] + Vec3::new(0.0, foot.lift, foot.travel),
                Quat::from_rotation_x(foot.pitch) * self.foot_rotations[side],
            );
        }
    }
}

pub(super) fn phase(elapsed_ns: u64) -> &'static str {
    match elapsed_ns {
        t if t < ACCELERATE_NS => "Walk",
        t if t < ACCELERATE_NS + CHANGE_NS => "Walk to run",
        t if t < DECELERATE_NS => "Run",
        t if t < DECELERATE_NS + CHANGE_NS => "Run to walk",
        _ => "Walk",
    }
}

struct Gait {
    cycle: f32,
    run: f32,
}

struct Foot {
    travel: f32,
    lift: f32,
    pitch: f32,
}

impl Gait {
    fn sample(elapsed_ns: u64) -> Self {
        let elapsed_ns = elapsed_ns.min(DURATION_NS);
        let [accelerate, decelerate] = [ACCELERATE_NS, DECELERATE_NS].map(|start| {
            let since = elapsed_ns.saturating_sub(start);
            let t = (since as f32 / CHANGE_NS as f32).min(1.0);
            let gain = t * t * (3.0 - 2.0 * t);
            // Integrate the speed ramp so the stride phase never restarts.
            let integral = seconds(since.saturating_sub(CHANGE_NS))
                + seconds(CHANGE_NS) * t.powi(3) * (1.0 - t * 0.5);
            (gain, integral)
        });
        Self {
            cycle: seconds(elapsed_ns) * 0.96 + (accelerate.1 - decelerate.1) * 0.61,
            run: accelerate.0 - decelerate.0,
        }
    }

    fn foot(&self, offset: f32) -> Foot {
        let reach = mix(0.16, 0.235, self.run);
        let stance = mix(0.62, 0.43, self.run);
        let phase = (self.cycle + offset).fract();
        if phase < stance {
            return Foot {
                travel: mix(-reach, reach, phase / stance),
                lift: 0.0,
                pitch: 0.0,
            };
        }
        let swing = (phase - stance) / (1.0 - stance);
        let ease = swing * swing * (3.0 - 2.0 * swing);
        let arc = (std::f32::consts::PI * swing).sin().powi(2);
        // Match the horizontal stance velocity at toe-off and at the next landing.
        let tangent = (2.0 * reach / stance) * (1.0 - stance);
        Foot {
            travel: mix(reach, -reach, ease)
                + tangent * swing * (1.0 - swing) * (1.0 - 2.0 * swing),
            lift: arc * mix(0.071, 0.18, self.run),
            pitch: arc * (2.0 * swing - 1.0) * mix(0.22, 0.52, self.run),
        }
    }
}

fn seconds(ns: u64) -> f32 {
    ns as f32 / SECOND_NS as f32
}

fn mix(a: f32, b: f32, amount: f32) -> f32 {
    a + (b - a) * amount
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, mesh::PREVIEW_MATERIALS};

    #[test]
    fn accelerates_without_resetting_the_stride_and_returns_to_walk() {
        assert_eq!(Gait::sample(0).run, 0.0);
        assert_eq!(Gait::sample(4 * SECOND_NS).run, 1.0);
        assert_eq!(Gait::sample(DURATION_NS).run, 0.0);
        for edge in [
            ACCELERATE_NS,
            ACCELERATE_NS + CHANGE_NS,
            DECELERATE_NS,
            DECELERATE_NS + CHANGE_NS,
        ] {
            let before = Gait::sample(edge - 1_000_000).cycle;
            let after = Gait::sample(edge + 1_000_000).cycle;
            assert!((0.001..0.004).contains(&(after - before)));
        }
        let legs = |cycle, run| [0.0, 0.5].map(|offset| Gait { cycle, run }.foot(offset).lift);
        assert!((0..100).all(|step| legs(step as f32 / 100.0, 0.0).contains(&0.0)));
        assert!((0..100).any(|step| {
            legs(step as f32 / 100.0, 1.0)
                .iter()
                .all(|lift| *lift > 0.0)
        }));
    }

    #[test]
    fn authored_rig_reaches_both_ankle_targets_through_the_cycle() -> Result<()> {
        let mut rig = Animation::procedural(HUMANOID_GLB, &PREVIEW_MATERIALS)?;
        let locomotion = Locomotion::new(HUMANOID_GLB, &mut rig)?;
        for frame in 0..=225 {
            let time = DURATION_NS * frame / 225;
            let gait = Gait::sample(time);
            locomotion.apply(&mut rig, time);
            for side in 0..2 {
                let foot = gait.foot(side as f32 * 0.5);
                let target = locomotion.ankles[side] + Vec3::new(0.0, foot.lift, foot.travel);
                let actual = rig.joint_position(locomotion.legs[side][2]);
                assert!(
                    actual.distance(target) < 0.002,
                    "{time} {side} {target} {actual}"
                );
            }
        }
        Ok(())
    }
}
