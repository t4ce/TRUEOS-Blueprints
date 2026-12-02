use std::f32::consts::FRAC_PI_2;

use glam::{Mat3, Quat, Vec3};

pub(super) const FLIGHT_START_NS: u64 = 900_000_000;
pub(super) const GRIP_NS: u64 = 1_650_000_000;
pub(super) const IGNITE_NS: u64 = 1_900_000_000;
pub(super) const READY_NS: u64 = 2_200_000_000;

pub(super) const HILT_COLOR: [u8; 4] = [47, 42, 54, 255];
pub(super) const BLADE_COLOR: [u8; 4] = [255, 234, 58, 255];
pub(super) const HILT_INDICES: [u32; 36] = [
    0, 1, 2, 0, 2, 3, // Base
    4, 6, 5, 4, 7, 6, // Top
    0, 4, 5, 0, 5, 1, 1, 5, 6, 1, 6, 2, 2, 6, 7, 2, 7, 3, 3, 7, 4, 3, 4, 0,
];
pub(super) const BLADE_INDICES: [u32; 42] = [
    0, 1, 2, 0, 2, 3, // Base
    0, 4, 5, 0, 5, 1, 1, 5, 6, 1, 6, 2, 2, 6, 7, 2, 7, 3, 3, 7, 4, 3, 4, 0, 4, 8, 5, 5, 8, 6, 6, 8,
    7, 7, 8, 4, // Tip
];
pub(super) const VERTEX_CAPACITY: usize = 8 + 9;
pub(super) const INDEX_CAPACITY: usize = HILT_INDICES.len() + BLADE_INDICES.len();

const HILT_HALF_WIDTH: f32 = 0.014;
const HILT_HALF_LENGTH: f32 = 0.064;
const HILT_HALF_DEPTH: f32 = 0.012;
const BLADE_HALF_WIDTH: f32 = 0.011;
const BLADE_LENGTH: f32 = 0.64;
const FLOOR_HEADING: f32 = 20.0_f32.to_radians();

#[derive(Clone, Copy)]
pub(super) struct Grip {
    pub(super) center: Vec3,
    pub(super) blade_direction: Vec3,
    pub(super) face_direction: Vec3,
}

impl Grip {
    fn rotation(self) -> Quat {
        let along = self.blade_direction.try_normalize().unwrap_or(Vec3::Y);
        let across = along
            .cross(self.face_direction)
            .try_normalize()
            .unwrap_or_else(|| along.any_orthonormal_vector());
        let face = across.cross(along);
        Quat::from_mat3(&Mat3::from_cols(across, along, face))
    }
}

pub(super) struct SwordPose {
    center: Vec3,
    rotation: Quat,
    blade_length: f32,
}

impl SwordPose {
    pub(super) fn hilt_vertices(&self) -> [Vec3; 8] {
        box_vertices(
            HILT_HALF_WIDTH,
            HILT_HALF_DEPTH,
            -HILT_HALF_LENGTH,
            HILT_HALF_LENGTH,
        )
        .map(|point| self.transform(point))
    }

    pub(super) fn blade_vertices(&self) -> Option<[Vec3; 9]> {
        let length = self.blade_length;
        if length < 0.001 {
            return None;
        }
        let width = BLADE_HALF_WIDTH * (length / 0.045).min(1.0);
        let start = HILT_HALF_LENGTH - 0.0005;
        let end = HILT_HALF_LENGTH + length;
        let tip_length = (0.023_f32).min(length * 0.25);
        let [a, b, c, d, e, f, g, h] = box_vertices(width, width, start, end - tip_length);
        Some([a, b, c, d, e, f, g, h, Vec3::Y * end].map(|point| self.transform(point)))
    }

    fn transform(&self, point: Vec3) -> Vec3 {
        self.center + self.rotation * point
    }
}

pub(super) fn floor_center(ground: Vec3) -> Vec3 {
    ground + Vec3::Y * (HILT_HALF_WIDTH + 0.001)
}

pub(super) fn sample(elapsed_ns: u64, floor_center: Vec3, grip: Grip) -> SwordPose {
    let flight = ease(elapsed_ns, FLIGHT_START_NS, GRIP_NS);
    let rise = 4.0 * flight * (1.0 - flight);
    let floor_rotation = Quat::from_rotation_y(FLOOR_HEADING) * Quat::from_rotation_z(-FRAC_PI_2);
    let grip_rotation = grip.rotation();
    SwordPose {
        center: floor_center.lerp(grip.center, flight) + Vec3::Y * (0.13 * rise),
        rotation: floor_rotation.slerp(grip_rotation, flight) * Quat::from_rotation_y(0.52 * rise),
        blade_length: BLADE_LENGTH * ease(elapsed_ns, IGNITE_NS, READY_NS),
    }
}

fn box_vertices(x: f32, z: f32, low: f32, high: f32) -> [Vec3; 8] {
    [
        Vec3::new(-x, low, -z),
        Vec3::new(x, low, -z),
        Vec3::new(x, low, z),
        Vec3::new(-x, low, z),
        Vec3::new(-x, high, -z),
        Vec3::new(x, high, -z),
        Vec3::new(x, high, z),
        Vec3::new(-x, high, z),
    ]
}

fn ease(elapsed: u64, start: u64, end: u64) -> f32 {
    let span = end - start;
    let t = elapsed.saturating_sub(start).min(span) as f32 / span as f32;
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRIP: Grip = Grip {
        center: Vec3::new(0.30, 1.10, -0.22),
        blade_direction: Vec3::Y,
        face_direction: Vec3::Z,
    };

    #[test]
    fn hilt_waits_on_the_floor_then_arcs_to_the_grip() {
        let ground = Vec3::new(0.45, -0.02, -0.36);
        let floor = floor_center(ground);
        let start = sample(0, floor, GRIP);
        let waiting = sample(FLIGHT_START_NS, floor, GRIP);
        assert_eq!(start.hilt_vertices(), waiting.hilt_vertices());
        assert!(start.hilt_vertices().iter().all(|point| point.y > ground.y));
        let mid = sample(FLIGHT_START_NS.midpoint(GRIP_NS), floor, GRIP);
        assert!(mid.center.y > floor.lerp(GRIP.center, 0.5).y + 0.12);
        let held = sample(GRIP_NS, floor, GRIP);
        assert!(held.center.abs_diff_eq(GRIP.center, 1.0e-6));
        assert!((held.rotation * Vec3::Y).abs_diff_eq(GRIP.blade_direction, 1.0e-6));
        assert!(held.blade_vertices().is_none());
    }

    #[test]
    fn only_the_front_end_ignites_and_both_meshes_face_outward() {
        let floor = floor_center(Vec3::ZERO);
        assert!(sample(IGNITE_NS, floor, GRIP).blade_vertices().is_none());
        let growing = sample(IGNITE_NS.midpoint(READY_NS), floor, GRIP)
            .blade_vertices()
            .unwrap();
        let ready = sample(READY_NS, floor, GRIP);
        let blade = ready.blade_vertices().unwrap();
        assert!(growing[8].y < blade[8].y);
        assert!(blade[8].abs_diff_eq(GRIP.center + Vec3::Y * 0.704, 1.0e-6));
        assert!(blade.iter().all(|point| point.y > GRIP.center.y));
        assert_eq!(ready.hilt_vertices().len() + blade.len(), VERTEX_CAPACITY,);
        assert_eq!(HILT_INDICES.len() + BLADE_INDICES.len(), INDEX_CAPACITY);
        assert_outward(&ready.hilt_vertices(), &HILT_INDICES);
        assert_outward(&blade, &BLADE_INDICES);
    }

    fn assert_outward(vertices: &[Vec3], indices: &[u32]) {
        let center = vertices.iter().copied().sum::<Vec3>() / vertices.len() as f32;
        for &[a, b, c] in indices.as_chunks::<3>().0 {
            let [a, b, c] = [a, b, c].map(|index| vertices[index as usize]);
            assert!((b - a).cross(c - a).dot(a - center) > 0.0);
        }
    }
}
