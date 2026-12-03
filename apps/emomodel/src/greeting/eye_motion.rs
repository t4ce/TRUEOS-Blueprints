use std::{ops::Range, time::Duration};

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
const GAZE_LIMIT: Vec2 = Vec2::new(0.45, 0.30);
const INWARD_TRAVEL_GAIN: f32 = 1.0 / 3.0;
pub(super) const GAZE_TRANSITION: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, PartialEq)]
pub(super) enum GazeMode {
    Idle,
    /// Aim at a head-local point on the plane one unit ahead of the head.
    #[allow(dead_code, reason = "Available to scenes with an authored gaze target")]
    Follow(Vec2),
    /// Continuously sampled aim whose movement does not restart the entry blend.
    Track(Vec2),
}

impl GazeMode {
    pub(super) fn track_world(pose: &PlacedPose<'_>, target: Vec3) -> Self {
        let direction = target - eye_midpoint(pose.positions);
        let local = pose
            .head_from_bind
            .inverse()
            .transform_vector3(direction)
            .normalize_or_zero();
        let aim = bounded_aim(local.truncate() / (-local.z).max(0.35));
        // Ease the eyes back to center as the target passes behind the head.
        Self::Track(aim * (1.0 - ease(local.z.clamp(0.0, 1.0))))
    }
}

#[derive(Clone, Copy)]
pub(super) struct GazeInfluence {
    pub(super) aim: Vec2,
    pub(super) weight: f32,
}

struct GazeBlend {
    from: Vec2,
    start_ns: u64,
    duration: Duration,
}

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
    gaze_mode: GazeMode,
    gaze_blend: Option<GazeBlend>,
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
            gaze_mode: GazeMode::Idle,
            gaze_blend: None,
            deltas,
            face_mouth,
        })
    }

    /// Set the base mode and sample both irises. Use a zero transition for an instant cut.
    pub(super) fn sample(
        &mut self,
        now_ns: u64,
        pose: &PlacedPose<'_>,
        mode: GazeMode,
        transition: Duration,
        expression: Option<GazeInfluence>,
    ) -> EyePose {
        let aim = self.gaze(now_ns, mode, transition, expression);
        EyePose {
            offsets: gaze_offsets(pose.positions, pose.head_from_bind, aim),
            blink: self.blink(now_ns),
        }
    }

    fn gaze(
        &mut self,
        now_ns: u64,
        mode: GazeMode,
        transition: Duration,
        expression: Option<GazeInfluence>,
    ) -> Vec2 {
        let mode = match mode {
            GazeMode::Idle | GazeMode::Track(_) => mode,
            GazeMode::Follow(aim) => GazeMode::Follow(bounded_aim(aim)),
        };
        if transition.is_zero() {
            self.gaze_blend = None;
        } else if self.gaze_mode != mode
            && !matches!(
                (self.gaze_mode, mode),
                (GazeMode::Track(_), GazeMode::Track(_))
            )
        {
            self.gaze_blend = Some(GazeBlend {
                from: self.base_aim(now_ns),
                start_ns: now_ns,
                duration: transition,
            });
        }
        self.gaze_mode = mode;
        let base = self.base_aim(now_ns);
        match expression {
            Some(influence) if influence.weight.is_finite() => {
                base.lerp(bounded_aim(influence.aim), influence.weight.clamp(0.0, 1.0))
            }
            _ => base,
        }
    }

    fn base_aim(&mut self, now_ns: u64) -> Vec2 {
        let aim = match self.gaze_mode {
            GazeMode::Idle => self.idle_aim(now_ns),
            GazeMode::Follow(aim) | GazeMode::Track(aim) => aim,
        };
        if let Some(blend) = &self.gaze_blend {
            let elapsed = Duration::from_nanos(now_ns.saturating_sub(blend.start_ns));
            if elapsed < blend.duration {
                let t = elapsed.as_secs_f32() / blend.duration.as_secs_f32();
                return blend.from.lerp(aim, ease(t));
            }
            self.gaze_blend = None;
        }
        aim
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
        let Some(delta) = self.blink_delta(index) else {
            return position;
        };
        (Vec3::from_array(position) + head_from_bind.transform_vector3(delta * blink)).to_array()
    }

    pub(super) fn affects_position(&self, index: usize) -> bool {
        self.blink_delta(index).is_some_and(|delta| delta != Vec3::ZERO)
    }

    fn blink_delta(&self, index: usize) -> Option<Vec3> {
        let at = if self.face_mouth.contains(&index) {
            index - self.face_mouth.start
        } else {
            index
        };
        self.deltas.get(at).copied()
    }
}

fn eye_midpoint(positions: &[[f32; 3]]) -> Vec3 {
    let [first, second] = ANCHORS.map(|[center, ..]| Vec3::from_array(positions[center]));
    (first + second) * 0.5
}

fn gaze_offsets(positions: &[[f32; 3]], head_from_bind: Mat4, aim: Vec2) -> [Vec3; 2] {
    if aim == Vec2::ZERO {
        return [Vec3::ZERO; 2];
    }
    // Both eyes share the resulting head-relative direction.
    let sideways = aim.extend(-1.0).normalize().truncate();
    let travel = head_from_bind.transform_vector3(sideways.extend(0.0));
    let midpoint = eye_midpoint(positions);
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

fn bounded_aim(aim: Vec2) -> Vec2 {
    if aim.is_finite() {
        aim.clamp(-GAZE_LIMIT, GAZE_LIMIT)
    } else {
        Vec2::ZERO
    }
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

    #[test]
    fn rigid_rows_stay_fixed_at_full_blink() {
        let motion = motion();
        let position = [0.2, 1.4, -0.1];
        let mut rigid = 0;
        let mut affected = 0;
        for index in (0..AUTHORED_FACE_VERTICES).chain(motion.face_mouth.clone()) {
            let closed = motion.position(index, position, Mat4::IDENTITY, 1.0);
            if motion.affects_position(index) {
                affected += 1;
                assert_ne!(closed, position);
            } else {
                rigid += 1;
                assert_eq!(closed, position);
            }
        }
        assert!(rigid > 0 && affected > 0);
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
    fn follow_targets_can_ease_retarget_and_cut() {
        let mut motion = motion();
        let right = Vec2::new(0.25, 0.1);
        let left = -right;
        let duration = Duration::from_millis(200);
        let right_mode = GazeMode::Follow(right);
        let left_mode = GazeMode::Follow(left);
        assert_eq!(motion.gaze(0, right_mode, duration, None), Vec2::ZERO);
        let halfway = motion.gaze(100_000_000, right_mode, duration, None);
        assert!(halfway.abs_diff_eq(right * 0.5, 1e-6));
        assert_eq!(motion.gaze(100_000_000, left_mode, duration, None), halfway);
        assert!(
            motion
                .gaze(200_000_000, left_mode, duration, None)
                .abs_diff_eq(halfway.lerp(left, 0.5), 1e-6)
        );
        assert_eq!(motion.gaze(300_000_000, left_mode, duration, None), left);

        assert_eq!(
            motion.gaze(310_000_000, right_mode, Duration::ZERO, None),
            right
        );
        assert_eq!(
            motion.gaze(320_000_000, GazeMode::Idle, duration, None),
            right
        );
        assert_eq!(
            motion.gaze(520_000_000, GazeMode::Idle, duration, None),
            Vec2::ZERO
        );
    }

    #[test]
    fn tracking_follows_moving_targets_without_restarting_the_entry_blend() {
        let mut motion = motion();
        let right = Vec2::new(0.25, 0.1);
        let left = -right;
        let duration = Duration::from_millis(200);
        assert_eq!(
            motion.gaze(0, GazeMode::Track(right), duration, None),
            Vec2::ZERO
        );
        assert_eq!(
            motion.gaze(100_000_000, GazeMode::Track(left), duration, None),
            left * 0.5
        );
        assert_eq!(
            motion.gaze(200_000_000, GazeMode::Track(right), duration, None),
            right
        );
        assert_eq!(
            motion.gaze(201_000_000, GazeMode::Track(left), duration, None),
            left
        );
        assert_eq!(
            motion.gaze(202_000_000, GazeMode::Idle, duration, None),
            left
        );
    }

    #[test]
    fn a_world_target_is_aimed_relative_to_the_turned_head() {
        use glam::Quat;

        let head_from_bind =
            Mat4::from_rotation_translation(Quat::from_rotation_y(0.7), Vec3::new(0.2, 0.1, -0.4));
        let positions: Vec<_> = face_positions()
            .into_iter()
            .map(|position| head_from_bind.transform_point3(position.into()).to_array())
            .collect();
        let pose = PlacedPose {
            positions: &positions,
            normals: &[],
            head_from_bind,
            body_yaw: Quat::IDENTITY,
            joint_world: &[],
            world_offset: Vec3::ZERO,
        };
        let midpoint = eye_midpoint(&positions);
        let target = |direction| midpoint + head_from_bind.transform_vector3(direction);
        let GazeMode::Track(front) =
            GazeMode::track_world(&pose, target(Vec3::new(0.2, -0.1, -1.0)))
        else {
            unreachable!()
        };
        let GazeMode::Track(behind) = GazeMode::track_world(&pose, target(Vec3::Z)) else {
            unreachable!()
        };
        assert!(front.abs_diff_eq(Vec2::new(0.2, -0.1), 1e-6));
        assert!(behind.abs_diff_eq(Vec2::ZERO, 1e-6));
    }

    #[test]
    fn expression_can_take_over_and_release_either_mode() {
        let mut motion = motion();
        let expr = GazeInfluence {
            aim: Vec2::new(0.0, -0.12),
            weight: 1.0,
        };
        let idle = GazeMode::Idle;
        motion.gaze(0, idle, Duration::ZERO, None);
        let at = motion.glance.as_ref().unwrap().start + GLANCE_OUT_NS;
        let idle_aim = motion.gaze(at, idle, Duration::ZERO, None);
        assert_ne!(idle_aim, Vec2::ZERO);
        assert!(
            motion
                .gaze(at, idle, Duration::ZERO, Some(expr))
                .abs_diff_eq(expr.aim, 1e-6)
        );
        assert_eq!(motion.gaze(at, idle, Duration::ZERO, None), idle_aim);

        let target = Vec2::new(0.24, 0.0);
        let follow = GazeMode::Follow(target);
        let half = GazeInfluence {
            weight: 0.5,
            ..expr
        };
        assert!(
            motion
                .gaze(at, follow, Duration::ZERO, Some(half))
                .abs_diff_eq(target.lerp(expr.aim, 0.5), 1e-6)
        );
        let moved = -target;
        let follow = GazeMode::Follow(moved);
        assert!(
            motion
                .gaze(at + 1, follow, Duration::ZERO, Some(expr))
                .abs_diff_eq(expr.aim, 1e-6)
        );
        assert_eq!(motion.gaze(at + 2, follow, Duration::ZERO, None), moved);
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
        assert_eq!(
            motion
                .sample(0, &pose, GazeMode::Idle, GAZE_TRANSITION, None)
                .offsets,
            EyePose::NEUTRAL.offsets,
        );
        let glance = motion.glance.as_ref().unwrap();
        let (at, side) = (glance.start + GLANCE_OUT_NS, glance.aim.x.signum());
        let rest = motion.sample(at, &pose, GazeMode::Idle, GAZE_TRANSITION, None);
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
            GazeMode::Idle,
            GAZE_TRANSITION,
            None,
        );
        for (rest, turned) in rest.offsets.into_iter().zip(turned.offsets) {
            assert!(turned.abs_diff_eq(head_from_bind.transform_vector3(rest), 1e-6));
        }
    }
}
