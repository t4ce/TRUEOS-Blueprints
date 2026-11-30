use std::ops::Range;

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Quat, Vec2, Vec3};

use super::{reel::PlacedPose, saiyajin_pose::SoftRng};

// Center, screen-left, screen-right, top and bottom in the shared face accessor.
pub(super) const ANCHORS: [[usize; 5]; 2] = [
    [1239, 1252, 1292, 1198, 1223],
    [1109, 1226, 1190, 1131, 1255],
];
const EYE_NAMES: [&str; 2] = ["J_Adj_R_FaceEye", "J_Adj_L_FaceEye"];
const DELTAS: &[u8] = include_bytes!("../../assets/AvatarSample_B-blink.bin");

const MIN_INTERVAL_NS: u64 = 5_000_000_000;
const MAX_INTERVAL_NS: u64 = 10_000_000_000;
const CLOSE_NS: u64 = 70_000_000;
const CLOSED_NS: u64 = 35_000_000;
const OPEN_NS: u64 = 110_000_000;
const BLINK_NS: u64 = CLOSE_NS + CLOSED_NS + OPEN_NS;
const GAZE_RESPONSE_SECONDS: f32 = 0.075;
const CURSOR_DEPTH: f32 = 0.58;
const MIN_FOCUS_DISTANCE: f32 = 0.50;
const INWARD_LIMIT: f32 = 8.0_f32.to_radians();
const OUTWARD_LIMIT: f32 = 12.0_f32.to_radians();
const PITCH_LIMIT: f32 = 10.0_f32.to_radians();

#[derive(Clone, Copy)]
pub(super) struct EyeTurn {
    pivot: Vec3,
    rotation: Quat,
}

impl EyeTurn {
    const NEUTRAL: Self = Self {
        pivot: Vec3::ZERO,
        rotation: Quat::IDENTITY,
    };

    pub(super) fn point(self, point: Vec3) -> Vec3 {
        self.pivot + self.rotation * (point - self.pivot)
    }
}

#[derive(Clone, Copy)]
pub(super) struct EyePose {
    pub(super) turns: [EyeTurn; 2],
    pub(super) blink: f32,
}

impl EyePose {
    pub(super) const NEUTRAL: Self = Self {
        turns: [EyeTurn::NEUTRAL; 2],
        blink: 0.0,
    };
}

pub(super) struct EyeMotion {
    eye_nodes: [usize; 2],
    // Target in head space relative to the eye midpoint, stored as
    // (x / depth, y / depth, 1 / depth). Zero is a straight-ahead distant gaze.
    gaze: Vec3,
    previous_ns: Option<u64>,
    blink_at: Option<u64>,
    rng: SoftRng,
    deltas: Vec<Vec3>,
    face_mouth: Range<usize>,
}

impl EyeMotion {
    pub(super) fn new(
        glb: &[u8],
        face: Range<usize>,
        face_mouth: Range<usize>,
        seed: u64,
    ) -> Result<Self> {
        ensure!(
            face.start == 0 && face.len() == face_mouth.len(),
            "unexpected eye geometry layout"
        );
        let asset = gltf::Gltf::from_slice(glb).context("parse eye rig")?;
        let find = |name| {
            asset
                .nodes()
                .find(|node| node.name() == Some(name))
                .map(|node| node.index())
                .with_context(|| format!("missing eye joint {name}"))
        };
        let eye_nodes = [find(EYE_NAMES[0])?, find(EYE_NAMES[1])?];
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
            eye_nodes,
            gaze: Vec3::ZERO,
            previous_ns: None,
            blink_at: None,
            rng: SoftRng::new(seed),
            deltas,
            face_mouth,
        })
    }

    pub(super) fn sample(
        &mut self,
        now_ns: u64,
        cursor: Option<Vec2>,
        view_projection: Mat4,
        inverse_view_projection: Mat4,
        pose: &PlacedPose<'_>,
    ) -> EyePose {
        EyePose {
            turns: self.turns(
                now_ns,
                cursor,
                view_projection,
                inverse_view_projection,
                pose,
            ),
            blink: self.blink(now_ns),
        }
    }

    fn turns(
        &mut self,
        now_ns: u64,
        cursor: Option<Vec2>,
        view_projection: Mat4,
        inverse_view_projection: Mat4,
        pose: &PlacedPose<'_>,
    ) -> [EyeTurn; 2] {
        let dt = self
            .previous_ns
            .replace(now_ns)
            .map_or(1.0 / 45.0, |previous| {
                now_ns.saturating_sub(previous) as f32 * 1e-9
            });
        if cursor.is_none() && self.gaze == Vec3::ZERO {
            return [EyeTurn::NEUTRAL; 2];
        }
        let (_, head, _) = pose.head_from_bind.to_scale_rotation_translation();
        let head = head.normalize();
        let centers = ANCHORS.map(|[center, ..]| Vec3::from_array(pose.positions[center]));
        let midpoint = (centers[0] + centers[1]) * 0.5;
        let offsets = centers.map(|center| head.conjugate() * (center - midpoint));
        let target = cursor.map_or(Vec3::ZERO, |cursor| {
            // The orthographic cursor supplies a ray. Put its target between
            // the camera's near plane (clip depth zero) and the eyes.
            let clip_depth = view_projection.project_point3(midpoint).z * CURSOR_DEPTH;
            let world = inverse_view_projection.project_point3(cursor.extend(clip_depth));
            let local = head.conjugate() * (world - midpoint);
            if local.z >= 0.0 {
                return Vec3::ZERO;
            }
            Vec3::new(local.x, local.y, 1.0) / (-local.z).max(MIN_FOCUS_DISTANCE)
        });
        self.gaze = self
            .gaze
            .lerp(target, 1.0 - (-dt / GAZE_RESPONSE_SECONDS).exp());
        if cursor.is_none() && self.gaze.length_squared() < 1e-6 {
            self.gaze = Vec3::ZERO;
            return [EyeTurn::NEUTRAL; 2];
        }
        let rotations = focus_rotations(self.gaze, offsets);
        std::array::from_fn(|eye| EyeTurn {
            pivot: pose.joint_world[self.eye_nodes[eye]].w_axis.truncate() + pose.world_offset,
            rotation: head * rotations[eye] * head.conjugate(),
        })
    }

    fn blink(&mut self, now_ns: u64) -> f32 {
        let at = *self
            .blink_at
            .get_or_insert_with(|| now_ns.saturating_add(interval(&mut self.rng)));
        if now_ns < at {
            return 0.0;
        }
        let elapsed = now_ns - at;
        if elapsed >= BLINK_NS {
            let interval = interval(&mut self.rng);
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

fn focus_rotations(gaze: Vec3, offsets: [Vec3; 2]) -> [Quat; 2] {
    let inward = INWARD_LIMIT.tan();
    let outward = OUTWARD_LIMIT.tan();
    // Keep the center of the focus plane reachable by both eyes even if the
    // face scale changes. Work at unit depth, so zero inverse depth is valid.
    let offset = offsets[0].abs().max(offsets[1].abs());
    let min_depth = offset.z + offset.x.max(offset.y) / inward;
    let inverse_depth = gaze.z.min(min_depth.max(MIN_FOCUS_DISTANCE).recip());
    let origins = offsets.map(|offset| offset * inverse_depth);
    let [left, right] = origins;
    let [left_depth, right_depth] = [1.0 + left.z, 1.0 + right.z];
    // Limit the common target instead of clamping two independent rotations.
    let min_x = (left.x - left_depth * inward).max(right.x - right_depth * outward);
    let max_x = (left.x + left_depth * outward).min(right.x + right_depth * inward);
    let x = gaze.x.clamp(min_x.min(0.0), max_x.max(0.0));
    let pitch = PITCH_LIMIT.tan();
    let [left_height, right_height] = origins.map(|eye| (x - eye.x).hypot(1.0 + eye.z) * pitch);
    let min_y = (left.y - left_height).max(right.y - right_height);
    let max_y = (left.y + left_height).min(right.y + right_height);
    let y = gaze.y.clamp(min_y.min(0.0), max_y.max(0.0));
    origins.map(|eye| {
        let delta = Vec3::new(x, y, -1.0) - eye;
        let yaw = delta.x.atan2(-delta.z);
        let pitch = delta.y.atan2(delta.x.hypot(delta.z));
        Quat::from_rotation_y(-yaw) * Quat::from_rotation_x(pitch)
    })
}

fn interval(rng: &mut SoftRng) -> u64 {
    MIN_INTERVAL_NS + (rng.unit() * (MAX_INTERVAL_NS - MIN_INTERVAL_NS + 1) as f64) as u64
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn motion() -> EyeMotion {
        EyeMotion::new(crate::HUMANOID_GLB, 0..4_171, 15_079..19_250, 0x1234_abcd).unwrap()
    }

    #[test]
    fn blink_intervals_are_bounded_and_include_a_closed_frame() {
        let mut motion = motion();
        let mut previous = 100;
        assert_eq!(motion.blink(previous), 0.0);
        for _ in 0..32 {
            let start = motion.blink_at.unwrap();
            assert!((MIN_INTERVAL_NS..=MAX_INTERVAL_NS).contains(&(start - previous)));
            assert_eq!(motion.blink(start - 1), 0.0);
            assert!((motion.blink(start + CLOSE_NS / 2) - 0.5).abs() < 1e-6);
            assert_eq!(motion.blink(start + CLOSE_NS), 1.0);
            assert!((motion.blink(start + CLOSE_NS + CLOSED_NS + OPEN_NS / 2) - 0.5).abs() < 1e-6);
            assert_eq!(motion.blink(start + BLINK_NS), 0.0);
            previous = start;
        }
    }

    #[test]
    fn cursor_tracks_sideways_and_converges_more_with_a_closer_camera() {
        use glam::camera::rh::{proj::directx::orthographic, view::look_at_mat4};

        let mut motion = motion();
        let mut positions = vec![[0.0; 3]; motion.deltas.len()];
        let mut joints = vec![Mat4::IDENTITY; motion.eye_nodes.into_iter().max().unwrap() + 1];
        for (eye, side) in [1.0, -1.0].into_iter().enumerate() {
            positions[ANCHORS[eye][0]] = [side * 0.04, 0.0, -0.03];
            joints[motion.eye_nodes[eye]] = Mat4::from_translation(Vec3::X * (side * 0.04));
        }
        let pose = PlacedPose {
            positions: &positions,
            normals: &[],
            head_from_bind: Mat4::IDENTITY,
            body_yaw: Quat::IDENTITY,
            joint_world: &joints,
            world_offset: Vec3::ZERO,
        };
        let projection = orthographic(-0.22, 0.22, -0.18, 0.18, 0.05, 16.0);
        let view = |distance| look_at_mat4(Vec3::NEG_Z * distance, Vec3::ZERO, Vec3::Y);
        let mut sample = |time, cursor, distance| {
            let view_projection = projection * view(distance);
            motion.sample(
                time,
                cursor,
                view_projection,
                view_projection.inverse(),
                &pose,
            )
        };
        let eyes = sample(0, Some(Vec2::new(0.8, 0.0)), 2.0);
        for (eye, turn) in eyes.turns.into_iter().enumerate() {
            let center = Vec3::from_array(positions[ANCHORS[eye][0]]);
            assert!(
                view(2.0).transform_point3(turn.point(center)).x
                    > view(2.0).transform_point3(center).x
            );
        }
        let near = sample(1_000_000_000, Some(Vec2::ZERO), 2.0);
        let far = sample(2_000_000_000, Some(Vec2::ZERO), 4.0);
        for (eye, sign) in [-1.0_f32, 1.0].into_iter().enumerate() {
            let toward_center = |pose: EyePose| sign * (pose.turns[eye].rotation * Vec3::NEG_Z).x;
            assert!(toward_center(far) > 0.0 && toward_center(near) > toward_center(far));
        }
        let rest = sample(3_000_000_000, None, 2.0);
        assert!(
            rest.turns
                .iter()
                .all(|turn| turn.rotation == Quat::IDENTITY)
        );
    }

    #[test]
    fn bounded_gaze_keeps_both_optical_axes_on_the_same_target() {
        let offsets = [
            Vec3::new(0.04, -0.002, 0.001),
            Vec3::new(-0.04, 0.002, -0.001),
        ];
        for cursor in [Vec2::new(-4.0, 4.0), Vec2::ZERO, Vec2::new(4.0, -4.0)] {
            let inverse_depth = 2.0;
            let axes = focus_rotations(cursor.extend(inverse_depth), offsets)
                .map(|rotation| rotation * Vec3::NEG_Z);
            let points = std::array::from_fn::<_, 2, _>(|eye| {
                let axis = axes[eye];
                let yaw = axis.x.atan2(-axis.z);
                let pitch = axis.y.atan2(axis.x.hypot(axis.z));
                let inward_yaw = if eye == 0 { -yaw } else { yaw };
                assert!((-OUTWARD_LIMIT - 1e-6..=INWARD_LIMIT + 1e-6).contains(&inward_yaw));
                assert!(pitch.abs() <= PITCH_LIMIT + 1e-6);
                let origin = offsets[eye] * inverse_depth;
                origin + axis * ((-1.0 - origin.z) / axis.z)
            });
            assert!(points[0].distance(points[1]) < 1e-6);
        }
    }
}
