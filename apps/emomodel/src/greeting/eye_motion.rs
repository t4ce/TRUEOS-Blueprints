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

const MIN_INTERVAL_NS: u64 = 5_000_000_000;
const MAX_INTERVAL_NS: u64 = 10_000_000_000;
const CLOSE_NS: u64 = 51_000_000;
const CLOSED_NS: u64 = 35_000_000;
const OPEN_NS: u64 = 110_000_000;
const BLINK_NS: u64 = CLOSE_NS + CLOSED_NS + OPEN_NS;
const CURSOR_DISTANCE_IN_EYE_SPANS: f32 = 3.0;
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
    deltas: Vec<Vec3>,
    face_mouth: Range<usize>,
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
        let offsets = cursor.map_or([Vec3::ZERO; 2], |cursor| {
            let [left, right] =
                ANCHORS.map(|[center, ..]| Vec3::from_array(pose.positions[center]));
            let midpoint = (left + right) * 0.5;
            let depth = view_projection.project_point3(midpoint).z;
            let on_eye_plane = inverse_view_projection.project_point3(cursor.extend(depth));
            // A mouse supplies only a ray. Use one plane in front of the
            // face so both eyes receive the same 3D point.
            let toward_camera = inverse_view_projection
                .transform_vector3(Vec3::NEG_Z)
                .normalize();
            let target = on_eye_plane
                + toward_camera * (left.distance(right) * CURSOR_DISTANCE_IN_EYE_SPANS);
            let forward = pose
                .head_from_bind
                .transform_vector3(Vec3::NEG_Z)
                .normalize();
            gaze_offsets(pose.positions, forward, target)
        });
        EyePose {
            offsets,
            blink: self.blink(now_ns),
        }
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

pub(super) fn gaze_offsets(positions: &[[f32; 3]], forward: Vec3, target: Vec3) -> [Vec3; 2] {
    let [first, second] = ANCHORS.map(|[center, ..]| Vec3::from_array(positions[center]));
    let midpoint = (first + second) * 0.5;
    ANCHORS.map(|anchors| {
        let [center, left, right, top, bottom] =
            anchors.map(|index| Vec3::from_array(positions[index]));
        let across = right - left;
        let radius = 0.5 * across.length();
        let pivot = center - forward * radius;
        let direction = (target - pivot).normalize_or_zero();
        // Convert the gaze direction into travel across the eye opening.
        // The renderer slides the iris by this offset along the authored surface.
        let travel = direction - forward * direction.dot(forward);
        let plane = (bottom - top).cross(across).normalize_or_zero();
        let offset = travel - plane * travel.dot(plane);
        let toward_nose = midpoint - center;
        let inward_axis = (toward_nose - plane * toward_nose.dot(plane)).normalize_or_zero();
        let inward = offset.dot(inward_axis).max(0.0);
        // Increase inward travel smoothly as the iris approaches the inner corner.
        radius * (offset + inward_axis * (INWARD_TRAVEL_GAIN * inward * inward))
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
            assert!((MIN_INTERVAL_NS..=MAX_INTERVAL_NS).contains(&(start - previous)));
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
    fn the_nose_draws_both_irises_inward_and_down() {
        let face = face_positions();
        let tip = Vec3::from_array(face[1532]);
        let close = gaze_offsets(&face, Vec3::NEG_Z, tip);
        let far = gaze_offsets(&face, Vec3::NEG_Z, tip - Vec3::Z);
        assert!(close[0].x < 0.0 && close[1].x > 0.0);
        for (close, far) in close.into_iter().zip(far) {
            assert!(close.y < 0.0);
            assert!(close.x.abs() > far.x.abs());
        }
    }

    #[test]
    fn even_extreme_targets_keep_irises_on_their_planes() {
        let face = face_positions();
        for target in [
            Vec3::new(0.0, 5.0, -0.1),
            Vec3::new(0.0, -2.0, -0.1),
            Vec3::new(-7.0, 1.37, -0.1),
            Vec3::new(7.0, 1.37, -0.1),
        ] {
            for (anchors, offset) in
                ANCHORS
                    .into_iter()
                    .zip(gaze_offsets(&face, Vec3::NEG_Z, target))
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
    fn the_cursor_drives_both_eyes_through_one_view_plane() {
        use glam::Quat;
        use glam::camera::rh::{proj::directx::orthographic, view::look_at_mat4};

        let positions = face_positions();
        let pose = PlacedPose {
            positions: &positions,
            normals: &[],
            head_from_bind: Mat4::IDENTITY,
            body_yaw: Quat::IDENTITY,
            joint_world: &[],
            world_offset: Vec3::ZERO,
        };
        let center = Vec3::new(0.0, 1.37, 0.0);
        let view = look_at_mat4(center + Vec3::NEG_Z * 2.0, center, Vec3::Y);
        let view_projection = orthographic(-0.22, 0.22, -0.18, 0.18, 0.05, 16.0) * view;
        let mut motion = motion();
        let right = motion.sample(
            0,
            Some(Vec2::new(0.8, 0.0)),
            view_projection,
            view_projection.inverse(),
            &pose,
        );
        assert!(right.offsets.iter().all(|offset| offset.x < 0.0));
    }
}
