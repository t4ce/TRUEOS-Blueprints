use std::f32::consts::TAU;

use glam::{Mat4, Vec2, Vec3};

use super::camera_projection::project;

const ORBIT_NS: u64 = 4_500_000_000;
const RISE_NS: u64 = 7_000_000_000;
const ORBIT_RADIUS: f32 = 0.58;
const REACH: f32 = 0.92;
const PULL: f32 = 0.90;
const POINT_DIAMETER: f32 = 32.0;
pub(super) const FRAME_HALF_WIDTH: f32 = 0.88;
pub(super) const MARKER_COLOR: [u8; 4] = [102, 80, 204, 255];
pub(super) const MARKER_EDGES: usize = 16;

pub(super) struct Singularity {
    center: Vec3,
}

impl Singularity {
    pub(super) fn orbit(elapsed_ns: u64, hips: Vec3, feet_y: f32, head_y: f32) -> Self {
        let angle = TAU * (elapsed_ns % ORBIT_NS) as f32 / ORBIT_NS as f32;
        let rise = TAU * (elapsed_ns % RISE_NS) as f32 / RISE_NS as f32;
        let (sin, cos) = angle.sin_cos();
        Self {
            center: Vec3::new(
                hips.x + ORBIT_RADIUS * cos,
                feet_y + (head_y - feet_y) * (0.55 + 0.45 * rise.sin()),
                hips.z + ORBIT_RADIUS * sin,
            ),
        }
    }

    pub(super) fn bend_clip(&self, clip: Vec3, projection: Mat4, inverse: Mat4) -> Option<Vec3> {
        if !(0.0..=1.0).contains(&clip.z) {
            return None;
        }
        let homogeneous = inverse * clip.extend(1.0);
        if !homogeneous.w.is_finite() || homogeneous.w <= 1e-8 {
            return None;
        }
        let world = homogeneous.truncate() / homogeneous.w;
        let delta = self.center - world;
        let falloff = 1.0 - delta.length_squared() / (REACH * REACH);
        // Squaring the falloff joins the original geometry smoothly at the edge.
        (falloff > 0.0).then(|| project(projection, world + delta * (PULL * falloff * falloff)))
    }

    pub(super) fn marker(
        &self,
        projection: Mat4,
        viewport: (u32, u32),
    ) -> Option<(Vec3, [Vec3; MARKER_EDGES])> {
        let center = project(projection, self.center);
        if !(0.0..=1.0).contains(&center.z) || viewport.0 == 0 || viewport.1 == 0 {
            return None;
        }
        let radius = POINT_DIAMETER / Vec2::new(viewport.0 as f32, viewport.1 as f32);
        let edge = std::array::from_fn(|i| {
            let unit = Vec2::from_angle(TAU * i as f32 / MARKER_EDGES as f32);
            center + (unit * radius).extend(0.0)
        });
        Some((center, edge))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3Swizzles;
    use glam::camera::rh::proj::directx::perspective;

    #[test]
    fn orbit_follows_the_hips_and_sweeps_from_feet_to_head() {
        let hips = Vec3::new(2.0, 0.9, -1.0);
        let at = |time| Singularity::orbit(time, hips, 0.2, 1.8).center;
        let start = at(0);
        assert!(
            start
                .xz()
                .abs_diff_eq(hips.xz() + Vec2::X * ORBIT_RADIUS, 1e-6)
        );
        assert!(
            at(ORBIT_NS / 2)
                .xz()
                .abs_diff_eq(hips.xz() - Vec2::X * ORBIT_RADIUS, 1e-6)
        );
        assert!(at(ORBIT_NS).xz().abs_diff_eq(start.xz(), 1e-6));
        assert!((at(RISE_NS / 4).y - 1.8).abs() < 1e-6);
        assert!((at(3 * RISE_NS / 4).y - 0.36).abs() < 1e-6);
    }

    #[test]
    fn warp_is_strong_near_the_point_and_local_in_depth() {
        let projection = perspective(0.9, 1.6, 0.1, 50.0);
        let inverse = projection.inverse();
        let center = Vec3::new(0.1, 0.0, -2.0);
        let point = Singularity { center };
        let near = project(projection, center + Vec3::X * 0.30);
        let bent = point.bend_clip(near, projection, inverse).unwrap();
        let bent_world = inverse.project_point3(bent);
        assert!(bent_world.distance(center) < 0.10);
        let far = project(projection, center * 1.5);
        assert!(point.bend_clip(far, projection, inverse).is_none());
        assert!(
            point
                .bend_clip(Vec3::splat(2.0), projection, inverse)
                .is_none()
        );
    }

    #[test]
    fn marker_stays_32_pixels_at_different_depths_and_aspects() {
        for (z, viewport) in [(-1.0, (800, 600)), (-3.0, (600, 800))] {
            let projection = perspective(0.9, viewport.0 as f32 / viewport.1 as f32, 0.1, 50.0);
            let point = Singularity {
                center: Vec3::new(0.2, 0.1, z),
            };
            let (center, edge) = point.marker(projection, viewport).unwrap();
            let pixel_scale = Vec2::new(viewport.0 as f32, viewport.1 as f32) * 0.5;
            for vertex in edge {
                let offset = (vertex - center).truncate() * pixel_scale;
                assert!((offset.length() - 16.0).abs() < 1e-4);
                assert_eq!(vertex.z, center.z);
            }
        }
    }
}
