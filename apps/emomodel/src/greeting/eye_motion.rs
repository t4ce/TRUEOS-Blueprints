use std::ops::Range;

use anyhow::{Result, ensure};
use glam::{Mat4, Vec2, Vec3};

use super::{reel::PlacedPose, saiyajin_pose::SoftRng};

// Center, screen-left, screen-right, top and bottom in the shared face accessor.
pub(super) const ANCHORS: [[usize; 5]; 2] = [
    [1239, 1252, 1292, 1198, 1223],
    [1109, 1226, 1190, 1131, 1255],
];
const DELTAS: &[u8] = include_bytes!("../../assets/AvatarSample_B-blink.bin");

const BLINK_PAUSE_NS: [u64; 2] = [5_000_000_000, 10_000_000_000];
const CLOSE_NS: u64 = 51_000_000;
const CLOSED_NS: u64 = 35_000_000;
const OPEN_NS: u64 = 110_000_000;
const BLINK_NS: u64 = CLOSE_NS + CLOSED_NS + OPEN_NS;
const GLANCE_PAUSE_NS: [u64; 2] = [3_000_000_000, 6_000_000_000];
const GLANCE_HOLD_NS: [u64; 2] = [450_000_000, 900_000_000];
const GLANCE_OUT_NS: u64 = 140_000_000;
const GLANCE_BACK_NS: u64 = 210_000_000;
// Head-local slopes relative to straight ahead, about 8° across and 3° up/down.
const GLANCE_LIMIT: Vec2 = Vec2::new(0.14, 0.055);
const INWARD_TRAVEL_GAIN: f32 = 1.0 / 3.0;

#[derive(Clone, Copy)]
pub(super) struct EyePose {
    pub(super) offsets: [Vec3; 2],
    pub(super) blink: f32,
}

impl EyePose {
    pub(super) const NEUTRAL: Self = Self {
        offsets: [Vec3::ZERO; 2],
        blink: 0.0,
    };
}

pub(super) struct EyeMotion {
    blink_at: Option<u64>,
    rng: SoftRng,
    glance: Option<IdleGlance>,
    glance_rng: SoftRng,
    deltas: Vec<Vec3>,
    face_mouth: Range<usize>,
}

struct IdleGlance {
    start: u64,
    hold: u64,
    aim: Vec2,
}

impl IdleGlance {
    fn end(&self) -> u64 {
        self.start
            .saturating_add(GLANCE_OUT_NS + self.hold + GLANCE_BACK_NS)
    }

    fn sample(&self, now_ns: u64) -> Vec2 {
        let elapsed = now_ns.saturating_sub(self.start);
        let amount = if elapsed < GLANCE_OUT_NS {
            ease(elapsed as f32 / GLANCE_OUT_NS as f32)
        } else {
            let returning = elapsed.saturating_sub(GLANCE_OUT_NS + self.hold);
            1.0 - ease((returning as f32 / GLANCE_BACK_NS as f32).min(1.0))
        };
        self.aim * amount
    }
}

impl EyeMotion {
    pub(super) fn new(face: Range<usize>, face_mouth: Range<usize>, seed: u64) -> Result<Self> {
        ensure!(
            face.start == 0 && face.len() == face_mouth.len(),
            "unexpected eye geometry layout"
        );
        let (records, remainder) = DELTAS.as_chunks::<16>();
        ensure!(
            !records.is_empty() && remainder.is_empty(),
            "invalid blink delta data"
        );
        let mut deltas = vec![Vec3::ZERO; face.len()];
        let mut previous = None;
        for record in records {
            let [vertex, x, y, z] = record.as_chunks::<4>().0 else {
                unreachable!()
            };
            let index = u32::from_le_bytes(*vertex) as usize;
            let delta = Vec3::new(
                f32::from_le_bytes(*x),
                f32::from_le_bytes(*y),
                f32::from_le_bytes(*z),
            );
            ensure!(
                index < deltas.len()
                    && previous.is_none_or(|previous| index > previous)
                    && delta.is_finite()
                    && delta.length_squared() < 0.05 * 0.05,
                "invalid blink vertex or displacement"
            );
            deltas[index] = delta;
            previous = Some(index);
        }
        Ok(Self {
            blink_at: None,
            rng: SoftRng::new(seed),
            glance: None,
            glance_rng: SoftRng::new(seed ^ 0x74af_17c3_d935_2b81),
            deltas,
            face_mouth,
        })
    }

    pub(super) fn sample(&mut self, now_ns: u64, pose: &PlacedPose<'_>) -> EyePose {
        let aim = self.idle_aim(now_ns);
        EyePose {
            offsets: gaze_offsets(pose.positions, pose.head_from_bind, aim),
            blink: self.blink(now_ns),
        }
    }

    fn idle_aim(&mut self, now_ns: u64) -> Vec2 {
        if self
            .glance
            .as_ref()
            .is_none_or(|glance| now_ns >= glance.end())
        {
            let rng = &mut self.glance_rng;
            let start = now_ns.saturating_add(interval(rng, GLANCE_PAUSE_NS));
            let hold = interval(rng, GLANCE_HOLD_NS);
            let side = if rng.unit() < 0.5 { -1.0 } else { 1.0 };
            let aim = GLANCE_LIMIT
                * Vec2::new(
                    side * (0.45 + 0.55 * rng.unit() as f32),
                    2.0 * rng.unit() as f32 - 1.0,
                );
            self.glance = Some(IdleGlance { start, hold, aim });
        }
        self.glance.as_ref().unwrap().sample(now_ns)
    }

    fn blink(&mut self, now_ns: u64) -> f32 {
        let at = *self
            .blink_at
            .get_or_insert_with(|| now_ns.saturating_add(interval(&mut self.rng, BLINK_PAUSE_NS)));
        if now_ns < at {
            return 0.0;
        }
        let elapsed = now_ns - at;
        if elapsed >= BLINK_NS {
            let interval = interval(&mut self.rng, BLINK_PAUSE_NS);
            let next = at.saturating_add(interval);
            self.blink_at = Some(if next > now_ns {
                next
            } else {
                now_ns.saturating_add(interval)
            });
            return 0.0;
        }
        if elapsed < CLOSE_NS {
            ease(elapsed as f32 / CLOSE_NS as f32)
        } else if elapsed < CLOSE_NS + CLOSED_NS {
            1.0
        } else {
            1.0 - ease((elapsed - CLOSE_NS - CLOSED_NS) as f32 / OPEN_NS as f32)
        }
    }

    pub(super) fn position(
        &self,
        index: usize,
        position: [f32; 3],
        head_from_bind: Mat4,
        blink: f32,
    ) -> [f32; 3] {
        if blink == 0.0 {
            return position;
        }
        let at = if self.face_mouth.contains(&index) {
            index - self.face_mouth.start
        } else {
            index
        };
        let Some(&delta) = self.deltas.get(at) else {
            return position;
        };
        (Vec3::from_array(position) + head_from_bind.transform_vector3(delta * blink)).to_array()
    }
}

fn gaze_offsets(positions: &[[f32; 3]], head_from_bind: Mat4, aim: Vec2) -> [Vec3; 2] {
    if aim == Vec2::ZERO {
        return [Vec3::ZERO; 2];
    }
    // Both eyes share a head-relative direction. Expressions can blend an
    // authored direction into the aim before it is projected onto the lids.
    let sideways = aim.extend(-1.0).normalize().truncate();
    let travel = head_from_bind.transform_vector3(sideways.extend(0.0));
    let [first, second] = ANCHORS.map(|[center, ..]| Vec3::from_array(positions[center]));
    let midpoint = (first + second) * 0.5;
    ANCHORS.map(|anchors| {
        let [center, left, right, top, bottom] =
            anchors.map(|index| Vec3::from_array(positions[index]));
        let across = right - left;
        let radius = 0.5 * across.length();
        let plane = (bottom - top).cross(across).normalize_or_zero();
        let offset = travel - plane * travel.dot(plane);
        let toward_nose = midpoint - center;
        let inward_axis = (toward_nose - plane * toward_nose.dot(plane)).normalize_or_zero();
        let inward = offset.dot(inward_axis).max(0.0);
        // Increase inward travel smoothly as the iris approaches the inner corner.
        radius * (offset + inward_axis * (INWARD_TRAVEL_GAIN * inward * inward))
    })
}

fn interval(rng: &mut SoftRng, [min, max]: [u64; 2]) -> u64 {
    min + (rng.unit() * (max - min + 1) as f64) as u64
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::AUTHORED_FACE_VERTICES;

    fn motion() -> EyeMotion {
        EyeMotion::new(
            0..AUTHORED_FACE_VERTICES,
            16_000..16_000 + AUTHORED_FACE_VERTICES,
            0x1234_abcd,
        )
        .unwrap()
    }

    #[test]
    fn blink_intervals_are_bounded_and_include_a_closed_frame() {
        let mut motion = motion();
        let mut previous = 100;
        assert_eq!(motion.blink(previous), 0.0);
        for _ in 0..32 {
            let start = motion.blink_at.unwrap();
            assert!((BLINK_PAUSE_NS[0]..=BLINK_PAUSE_NS[1]).contains(&(start - previous)));
            assert_eq!(motion.blink(start - 1), 0.0);
            assert!((motion.blink(start + CLOSE_NS / 2) - 0.5).abs() < 1e-6);
            assert_eq!(motion.blink(start + CLOSE_NS), 1.0);
            assert!((motion.blink(start + CLOSE_NS + CLOSED_NS + OPEN_NS / 2) - 0.5).abs() < 1e-6);
            assert_eq!(motion.blink(start + BLINK_NS), 0.0);
            previous = start;
        }
    }

    fn face_positions() -> Vec<[f32; 3]> {
        let glb = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let face = glb
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|part| part.material().name() == Some(crate::mesh::FACE_MATERIAL))
            .unwrap();
        face.reader(|_| glb.blob.as_deref())
            .read_positions()
            .unwrap()
            .collect()
    }

    #[test]
    fn idle_glances_hold_at_center_then_ease_out_and_back() {
        let mut motion = motion();
        let mut now = 100;
        let mut sides = [false; 2];
        for _ in 0..32 {
            assert_eq!(motion.idle_aim(now), Vec2::ZERO);
            let glance = motion.glance.as_ref().unwrap();
            let (start, hold, aim, end) = (glance.start, glance.hold, glance.aim, glance.end());
            assert!((GLANCE_PAUSE_NS[0]..=GLANCE_PAUSE_NS[1]).contains(&(start - now)));
            assert!((GLANCE_HOLD_NS[0]..=GLANCE_HOLD_NS[1]).contains(&hold));
            assert!(aim.abs().cmple(GLANCE_LIMIT).all());
            assert!(aim.x.abs() >= GLANCE_LIMIT.x * 0.45);
            sides[usize::from(aim.x > 0.0)] = true;
            assert_eq!(motion.idle_aim(start - 1), Vec2::ZERO);
            assert_eq!(motion.idle_aim(start + GLANCE_OUT_NS / 2), aim * 0.5);
            assert_eq!(motion.idle_aim(start + GLANCE_OUT_NS + hold / 2), aim);
            assert_eq!(motion.idle_aim(end - GLANCE_BACK_NS / 2), aim * 0.5);
            now = end;
        }
        assert_eq!(sides, [true; 2]);
    }

    #[test]
    fn even_extreme_aims_keep_irises_on_their_planes() {
        let face = face_positions();
        for aim in [Vec2::Y, Vec2::NEG_Y, Vec2::NEG_X, Vec2::X] {
            for (anchors, offset) in
                ANCHORS
                    .into_iter()
                    .zip(gaze_offsets(&face, Mat4::IDENTITY, aim * 99.0))
            {
                let [_, left, right, top, bottom] =
                    anchors.map(|index| Vec3::from_array(face[index]));
                let across = right - left;
                let plane = (bottom - top).cross(across).normalize();
                assert!(offset.dot(plane).abs() < 1e-6);
                assert!(
                    offset.length() <= 0.5 * across.length() * (1.0 + INWARD_TRAVEL_GAIN) + 1e-6
                );
            }
        }
    }

    #[test]
    fn both_eyes_share_a_direction_relative_to_the_head() {
        use glam::Quat;

        let positions = face_positions();
        let pose = PlacedPose {
            positions: &positions,
            normals: &[],
            head_from_bind: Mat4::IDENTITY,
            body_yaw: Quat::IDENTITY,
            joint_world: &[],
            world_offset: Vec3::ZERO,
        };
        let mut motion = motion();
        assert_eq!(motion.sample(0, &pose).offsets, EyePose::NEUTRAL.offsets);
        let glance = motion.glance.as_ref().unwrap();
        let (at, side) = (glance.start + GLANCE_OUT_NS, glance.aim.x.signum());
        let rest = motion.sample(at, &pose);
        assert!(rest.offsets.iter().all(|offset| offset.x * side > 0.0));

        let head_from_bind =
            Mat4::from_rotation_translation(Quat::from_rotation_y(0.7), Vec3::new(0.2, 0.1, -0.4));
        let rotated: Vec<_> = positions
            .iter()
            .map(|&position| {
                head_from_bind
                    .transform_point3(Vec3::from_array(position))
                    .to_array()
            })
            .collect();
        let turned = motion.sample(
            at,
            &PlacedPose {
                positions: &rotated,
                head_from_bind,
                ..pose
            },
        );
        for (rest, turned) in rest.offsets.into_iter().zip(turned.offsets) {
            assert!(turned.abs_diff_eq(head_from_bind.transform_vector3(rest), 1e-6));
        }
    }
}
