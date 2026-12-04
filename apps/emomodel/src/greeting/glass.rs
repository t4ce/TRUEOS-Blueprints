use std::f32::consts::TAU;

use glam::{Mat4, Vec2, Vec3};

use super::{
    camera_projection::{is_perspective, project},
    poke_ball,
};

pub(super) const RADIUS: f32 = 2.5 * poke_ball::RADIUS;
const RIM_STEPS: usize = 32;
const GLINT_STEPS: usize = 10;
const INNER_RIM: f32 = 0.91;
const MAGNIFICATION: f32 = 0.35;
pub(super) const VERTEX_CAPACITY: usize = 6 * RIM_STEPS + 2 * 3 * GLINT_STEPS;

#[derive(Clone, Copy)]
pub(super) struct Vertex {
    pub(super) clip: Vec3,
    pub(super) normal: Vec3,
    pub(super) highlight: f32,
}

pub(super) struct Marble {
    projection: Mat4,
    inverse: Mat4,
    center: Vec3,
    projected_center: Vec2,
    low: Vec2,
    high: Vec2,
    front: Vec3,
    right: Vec3,
    up: Vec3,
    eye: Option<Vec3>,
    horizon: f32,
}

impl Marble {
    pub(super) fn new(view_projection: Mat4, view: Mat4, eye: Vec3, center: Vec3) -> Option<Self> {
        let camera_back = view.row(2).truncate();
        let near = project(view_projection, center + RADIUS * camera_back).z;
        let projected_center = project(view_projection, center);
        if !(0.0..=1.0).contains(&near) || !(0.0..=1.0).contains(&projected_center.z) {
            return None;
        }
        let eye = is_perspective(view_projection).then_some(eye);
        let (front, horizon) = if let Some(eye) = eye {
            let toward_eye = eye - center;
            let distance = toward_eye.length();
            if distance <= RADIUS || !distance.is_finite() {
                return None;
            }
            (toward_eye / distance, RADIUS / distance)
        } else {
            (camera_back, 0.0)
        };
        let inverse = view_projection.inverse();
        if !inverse.is_finite() {
            return None;
        }
        let camera_up = view.row(1).truncate();
        let camera_right = view.row(0).truncate();
        let right = camera_up.cross(front).try_normalize()?;
        let up = front.cross(right);
        // Project a camera-aligned bounding box, then test the exact sphere only
        // for staged vertices inside that small rectangle.
        let mut low = Vec2::splat(f32::INFINITY);
        let mut high = Vec2::splat(f32::NEG_INFINITY);
        for x in [-1.0, 1.0] {
            for y in [-1.0, 1.0] {
                for z in [-1.0, 1.0] {
                    let corner =
                        center + RADIUS * (camera_right * x + camera_up * y + camera_back * z);
                    let point = project(view_projection, corner).truncate();
                    low = low.min(point);
                    high = high.max(point);
                }
            }
        }
        Some(Self {
            projection: view_projection,
            inverse,
            center,
            projected_center: projected_center.truncate(),
            low,
            high,
            front,
            right,
            up,
            eye,
            horizon,
        })
    }

    pub(super) fn refract(&self, clip: Vec3) -> Option<Vec3> {
        let xy = clip.truncate();
        if !(0.0..=1.0).contains(&clip.z) || !xy.cmpge(self.low).all() || !xy.cmple(self.high).all()
        {
            return None;
        }
        let world = self.inverse.project_point3(clip);
        if !world.is_finite() {
            return None;
        }
        let toward_eye = self
            .eye
            .map_or(self.front, |eye| (eye - world).normalize_or_zero());
        let offset = (world - self.center) / RADIUS;
        let ray_radius_squared = offset.cross(toward_eye).length_squared();
        if ray_radius_squared >= 1.0 {
            return None;
        }
        let aperture = 1.0 - ray_radius_squared;
        let distance_inside = aperture.sqrt() - offset.dot(toward_eye);
        if distance_inside <= 0.0 {
            return None;
        }
        // Fade in at the near surface and out smoothly at the silhouette. The
        // displacement changes only XY, so the renderer keeps scene depth.
        let t = (distance_inside / 0.5).clamp(0.0, 1.0);
        let depth_gain = t * t * (3.0 - 2.0 * t);
        let gain = MAGNIFICATION * aperture * aperture * depth_gain;
        Some((xy + (xy - self.projected_center) * gain).extend(clip.z))
    }

    pub(super) fn triangles(&self, key: Vec3, mut emit: impl FnMut([Vertex; 3])) {
        let rim = |angle: f32| {
            let radial = Vec2::from_angle(angle);
            let light = 0.46 + 0.20 * (0.32 - angle).cos();
            [
                self.surface(radial, light),
                self.surface(radial * INNER_RIM, light * 0.33),
            ]
        };
        let mut previous = rim(0.0);
        for step in 1..=RIM_STEPS {
            let next = rim(TAU * step as f32 / RIM_STEPS as f32);
            let [outer, inner] = previous;
            let [next_outer, next_inner] = next;
            emit([outer, next_outer, next_inner]);
            emit([outer, next_inner, inner]);
            previous = next;
        }

        let half = (key + self.front).try_normalize().unwrap_or(self.front);
        let primary = Vec2::new(half.dot(self.right), half.dot(self.up)).clamp_length_max(0.63);
        self.glint(primary, Vec2::new(0.16, 0.09), 1.0, &mut emit);
        self.glint(
            primary * -0.5 + Vec2::new(-0.26, 0.24),
            Vec2::new(0.08, 0.04),
            0.65,
            &mut emit,
        );
    }

    fn glint(&self, center: Vec2, extent: Vec2, strength: f32, emit: &mut impl FnMut([Vertex; 3])) {
        let middle = self.surface(center, strength);
        let edge = |angle| self.surface(center + extent * Vec2::from_angle(angle), strength * 0.37);
        let mut previous = edge(0.0);
        for step in 1..=GLINT_STEPS {
            let next = edge(TAU * step as f32 / GLINT_STEPS as f32);
            emit([middle, previous, next]);
            previous = next;
        }
    }

    fn surface(&self, disk: Vec2, highlight: f32) -> Vertex {
        let distance = disk.length();
        let facing =
            self.horizon + (1.0 - self.horizon) * (1.0 - distance * distance).max(0.0).sqrt();
        let scale = (1.0 - facing * facing).max(0.0).sqrt() / distance.max(f32::EPSILON);
        let normal = self.front * facing + (self.right * disk.x + self.up * disk.y) * scale;
        Vertex {
            clip: project(self.projection, self.center + RADIUS * normal),
            normal,
            highlight,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::camera::rh::proj::directx::{orthographic, perspective};

    #[test]
    fn refraction_is_local_monotone_and_behind_the_shell_for_both_camera_types() {
        for projection in [
            orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 25.0),
            perspective(0.9, 1.6, 0.1, 25.0),
        ] {
            let center = Vec3::new(0.0, 0.0, -2.0);
            let marble = Marble::new(projection, Mat4::IDENTITY, Vec3::ZERO, center).unwrap();
            let front = project(
                projection,
                center + Vec3::new(RADIUS * 0.5, 0.0, RADIUS * 1.2),
            );
            let outside = project(projection, center + Vec3::new(RADIUS * 1.3, 0.0, -RADIUS));
            assert!(marble.refract(front).is_none());
            assert!(marble.refract(outside).is_none());
            for depth in [0.0, RADIUS * 0.75, -RADIUS] {
                let mut previous_x = 0.0;
                for i in 1..=40 {
                    let x = RADIUS * i as f32 / 32.0;
                    let clip = project(projection, center + Vec3::new(x, 0.0, depth));
                    let refracted = marble.refract(clip).unwrap_or(clip);
                    assert!(refracted.x > previous_x);
                    assert_eq!(refracted.z, clip.z);
                    previous_x = refracted.x;
                    if depth == -RADIUS && i == 16 {
                        assert!(refracted.x > 1.10 * clip.x);
                    }
                }
            }
        }
    }

    #[test]
    fn reflection_triangles_lie_on_visible_sphere_and_leave_most_of_it_clear() {
        let projection = perspective(0.9, 1.6, 0.1, 25.0);
        let center = Vec3::new(0.3, -0.4, -2.0);
        let marble = Marble::new(projection, Mat4::IDENTITY, Vec3::ZERO, center).unwrap();
        let mut vertices = 0;
        let mut area = 0.0;
        marble.triangles(Vec3::new(0.5, 0.7, 0.5).normalize(), |triangle| {
            let [a, b, c] = triangle.map(|vertex| vertex.clip.truncate());
            let signed_area = (b - a).perp_dot(c - a) * 0.5;
            assert!(signed_area > 0.0);
            area += signed_area;
            for vertex in triangle {
                vertices += 1;
                assert!(vertex.normal.is_normalized());
                assert!((0.0..=1.0).contains(&vertex.highlight));
                assert!((0.0..=1.0).contains(&vertex.clip.z));
                let world = marble.inverse.project_point3(vertex.clip);
                assert!((world.distance(center) - RADIUS).abs() < 1e-5);
                assert!(vertex.normal.dot(-world) >= -1e-5);
            }
        });
        assert_eq!(vertices, VERTEX_CAPACITY);
        let radius_x =
            (project(projection, center + RADIUS * Vec3::X) - project(projection, center)).x;
        let radius_y =
            (project(projection, center + RADIUS * Vec3::Y) - project(projection, center)).y;
        assert!(area < 0.4 * std::f32::consts::PI * radius_x * radius_y);
    }
}
