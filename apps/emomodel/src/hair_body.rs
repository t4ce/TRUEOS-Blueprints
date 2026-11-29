use glam::{Mat4, Quat, UVec2, Vec2, Vec3};

const BINS_PER_AXIS: usize = 40;

/// Rear surface of the skinned body in the avatar's current heading.
/// The grid only rejects distant triangles. Depth comes from the actual surface.
#[derive(Default)]
pub(super) struct BodyBack {
    frame: BodyHeading,
    minimum: Vec2,
    maximum: Vec2,
    bin_scale: Vec2,
    triangles: Vec<ProjectedTriangle>,
    bins: Vec<Vec<usize>>,
}

#[derive(Clone, Copy)]
struct BodyHeading {
    rear: Vec3,
    right: Vec3,
}

impl Default for BodyHeading {
    fn default() -> Self {
        Self {
            rear: Vec3::Z,
            right: Vec3::X,
        }
    }
}

pub(super) fn body_yaw(body_from_bind: Mat4) -> Quat {
    let horizontal = |axis: Vec3| Vec3::new(axis.x, 0.0, axis.z);
    let rear = horizontal(body_from_bind.z_axis.truncate())
        .try_normalize()
        .or_else(|| {
            horizontal(body_from_bind.x_axis.truncate())
                .try_normalize()
                .map(|right| right.cross(Vec3::Y))
        })
        .unwrap_or(Vec3::Z);
    Quat::from_rotation_y(rear.x.atan2(rear.z))
}

impl BodyHeading {
    fn new(yaw: Quat) -> Self {
        Self {
            rear: yaw * Vec3::Z,
            right: yaw * Vec3::X,
        }
    }

    fn to_body(self, point: Vec3) -> Vec3 {
        Vec3::new(point.dot(self.right), point.y, point.dot(self.rear))
    }
}

struct ProjectedTriangle {
    origin: Vec3,
    edge_ab: Vec3,
    edge_ac: Vec3,
    inverse_area: f32,
    minimum: Vec2,
    maximum: Vec2,
}

impl BodyBack {
    pub(super) fn update(&mut self, positions: &[[f32; 3]], body_indices: &[u32], body_yaw: Quat) {
        self.frame = BodyHeading::new(body_yaw);
        self.triangles.clear();
        self.minimum = Vec2::splat(f32::INFINITY);
        self.maximum = Vec2::splat(f32::NEG_INFINITY);
        for triangle in body_indices.as_chunks::<3>().0 {
            let points = triangle.map(|index| {
                self.frame
                    .to_body(Vec3::from_array(positions[index as usize]))
            });
            if let Some(triangle) = ProjectedTriangle::new(points) {
                self.minimum = self.minimum.min(triangle.minimum);
                self.maximum = self.maximum.max(triangle.maximum);
                self.triangles.push(triangle);
            }
        }
        if self.triangles.is_empty() {
            return;
        }

        self.bin_scale = Vec2::splat(BINS_PER_AXIS as f32) / (self.maximum - self.minimum);
        self.bins
            .resize_with(BINS_PER_AXIS * BINS_PER_AXIS, Vec::new);
        for bin in &mut self.bins {
            bin.clear();
        }
        for (index, triangle) in self.triangles.iter().enumerate() {
            let low = self.bin(triangle.minimum);
            let high = self.bin(triangle.maximum);
            for y in low.y as usize..=high.y as usize {
                let row = y * BINS_PER_AXIS;
                for bin in &mut self.bins[row + low.x as usize..=row + high.x as usize] {
                    bin.push(index);
                }
            }
        }
    }

    pub(super) fn project(&self, point: Vec3, clearance: f32) -> Vec3 {
        let local = self.frame.to_body(point);
        let depth = self.depth_at(local.x, local.y);
        point + self.frame.rear * (depth + clearance - local.z).max(0.0)
    }

    pub(super) fn clears_segment(&self, start: Vec3, end: Vec3, clearance: f32) -> bool {
        if self.triangles.is_empty() {
            return true;
        }
        let start = self.frame.to_body(start);
        let end = self.frame.to_body(end);
        let low = start.min(end).truncate();
        let high = start.max(end).truncate();
        if high.cmplt(self.minimum).any() || low.cmpgt(self.maximum).any() {
            return true;
        }
        let low_bin = self.bin(low);
        let high_bin = self.bin(high);
        for y in low_bin.y as usize..=high_bin.y as usize {
            let row = y * BINS_PER_AXIS;
            for bin in &self.bins[row + low_bin.x as usize..=row + high_bin.x as usize] {
                if bin
                    .iter()
                    .any(|&index| self.triangles[index].crosses(start, end, clearance))
                {
                    return false;
                }
            }
        }
        true
    }

    fn depth_at(&self, x: f32, y: f32) -> f32 {
        let point = Vec2::new(x, y);
        if self.triangles.is_empty()
            || point.cmplt(self.minimum).any()
            || point.cmpgt(self.maximum).any()
        {
            return f32::NEG_INFINITY;
        }
        let bin = self.bin(point);
        self.bins[bin.y as usize * BINS_PER_AXIS + bin.x as usize]
            .iter()
            .filter_map(|&index| self.triangles[index].depth_at(point))
            .fold(f32::NEG_INFINITY, f32::max)
    }

    fn bin(&self, point: Vec2) -> UVec2 {
        ((point - self.minimum) * self.bin_scale)
            .as_uvec2()
            .min(UVec2::splat(BINS_PER_AXIS as u32 - 1))
    }
}

impl ProjectedTriangle {
    fn new([a, b, c]: [Vec3; 3]) -> Option<Self> {
        let edge_ab = b - a;
        let edge_ac = c - a;
        let area = edge_ab.truncate().perp_dot(edge_ac.truncate());
        if !area.is_finite() || area.abs() < 1.0e-9 {
            return None;
        }
        Some(Self {
            origin: a,
            edge_ab,
            edge_ac,
            inverse_area: area.recip(),
            minimum: a.min(b).min(c).truncate(),
            maximum: a.max(b).max(c).truncate(),
        })
    }

    fn barycentric(&self, point: Vec2) -> [f32; 3] {
        let offset = point - self.origin.truncate();
        let b = offset.perp_dot(self.edge_ac.truncate()) * self.inverse_area;
        let c = self.edge_ab.truncate().perp_dot(offset) * self.inverse_area;
        [1.0 - b - c, b, c]
    }

    fn depth_at(&self, point: Vec2) -> Option<f32> {
        let [a, b, c] = self.barycentric(point);
        (a.min(b).min(c) >= -1.0e-5)
            .then_some(self.origin.z + b * self.edge_ab.z + c * self.edge_ac.z)
    }

    fn crosses(&self, start: Vec3, end: Vec3, clearance: f32) -> bool {
        let low = start.min(end).truncate();
        let high = start.max(end).truncate();
        if high.cmplt(self.minimum).any() || low.cmpgt(self.maximum).any() {
            return false;
        }
        let from = self.barycentric(start.truncate());
        let to = self.barycentric(end.truncate());
        let mut entry = 0.0_f32;
        let mut exit = 1.0_f32;
        // Clip the projected chord to the triangle. On the surviving interval
        // the gap to its plane is linear, so its endpoints bound the gap.
        for (a, b) in from.into_iter().zip(to) {
            const EDGE: f32 = -1e-5;
            if a < EDGE && b < EDGE {
                return false;
            }
            if a < EDGE {
                entry = entry.max((EDGE - a) / (b - a));
            } else if b < EDGE {
                exit = exit.min((EDGE - a) / (b - a));
            }
        }
        if entry > exit {
            return false;
        }
        let gap = |point: Vec3, [_, b, c]: [f32; 3]| {
            point.z - (self.origin.z + b * self.edge_ab.z + c * self.edge_ac.z)
        };
        let first = gap(start, from);
        let delta = gap(end, to) - first;
        (first + entry * delta).min(first + exit * delta) <= clearance
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shoulder_chord_checks_the_surface_between_clear_endpoints() {
        let mut body = BodyBack::default();
        let triangle = [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]];
        body.update(&triangle, &[0, 1, 2], Quat::IDENTITY);
        let start = Vec3::new(-0.1, 0.2, 0.9);
        let end = Vec3::new(0.9, 0.2, 0.9);
        assert_eq!(body.project(start, 0.001), start);
        assert_eq!(body.project(end, 0.001), end);
        assert!(!body.clears_segment(start, end, 0.001));
        assert!(body.clears_segment(start + 0.2 * Vec3::Z, end + 0.2 * Vec3::Z, 0.001));
    }

    #[test]
    fn uses_the_rearmost_triangle_at_the_exact_query_position() {
        let positions = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 1.0, 2.0],
            [1.0, 0.0, 2.0],
            [0.0, 0.0, 3.0],
        ];
        let mut body = BodyBack::default();
        assert_eq!(body.depth_at(0.25, 0.25), f32::NEG_INFINITY);
        body.update(&positions, &[0, 1, 2, 3, 4, 5, 3, 6, 4], Quat::IDENTITY);
        assert_eq!(body.depth_at(0.25, 0.25), 1.5);
        assert_eq!(body.depth_at(1.0, 0.0), 2.0);
        assert_eq!(body.depth_at(0.75, 0.55), f32::NEG_INFINITY);
        body.update(&positions, &[0, 1, 2], Quat::IDENTITY);
        assert_eq!(body.depth_at(0.25, 0.25), 0.0);
        body.update(&[], &[], Quat::IDENTITY);
        assert_eq!(body.depth_at(0.25, 0.25), f32::NEG_INFINITY);
    }

    #[test]
    fn body_contact_stays_on_the_back_through_a_full_turn() {
        let surface = [Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::ONE - Vec3::Z];
        let point = Vec3::new(0.25, 0.25, -0.04);
        let clear = Vec3::new(0.25, 0.25, 0.009);
        let mut body = BodyBack::default();
        for degrees in (0..=360).step_by(5) {
            let pose = Mat4::from_translation(Vec3::new(0.2, 0.5, -0.4))
                * Mat4::from_rotation_y((degrees as f32).to_radians());
            let positions = surface.map(|vertex| pose.transform_point3(vertex).to_array());
            body.update(&positions, &[0, 1, 2, 3, 2, 1], body_yaw(pose));
            let projected = body.project(pose.transform_point3(point), 0.009);
            let expected = pose.transform_point3(clear);
            assert!(
                projected.abs_diff_eq(expected, 1.0e-6),
                "{degrees}°: {projected} != {expected}"
            );
            assert!(body.project(expected, 0.009).abs_diff_eq(expected, 1.0e-6));
        }
    }
}
