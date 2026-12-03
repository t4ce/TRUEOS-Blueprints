use glam::{Mat4, Vec2, Vec3};
use procedural_hair::contour::{ContourEdges, SOFT_RADIUS_PX, soft_strength};

use super::camera_projection::project;

const DEPTH_BIAS: f32 = 0.00015;
const DIAGONAL: f32 = std::f32::consts::FRAC_1_SQRT_2;
const VERTICES: usize = 10;
const INDICES: [u32; 24] = [
    0, 4, 5, 0, 5, 9, // Strip
    0, 1, 2, 0, 2, 3, 0, 3, 4, // Start cap
    5, 6, 7, 5, 7, 8, 5, 8, 9, // End cap
];

pub(super) struct SkinContour {
    edges: ContourEdges,
}

impl SkinContour {
    pub(super) fn new(triangles: &[[u32; 3]], bind: impl Fn(u32) -> Vec3) -> Self {
        Self {
            edges: ContourEdges::new(triangles, bind),
        }
    }

    pub(super) fn vertex_capacity(&self) -> usize {
        self.edges.edge_count() * VERTICES
    }

    pub(super) fn index_capacity(&self) -> usize {
        self.edges.edge_count() * INDICES.len()
    }

    pub(super) fn append(
        &self,
        view_back: Vec3,
        view_projection: Mat4,
        viewport: (u32, u32),
        position: impl Fn(u32) -> Vec3,
        skin_visible: impl Fn(u32) -> bool,
        uv: [f32; 2],
        vertices: &mut Vec<u8>,
        indices: &mut Vec<u8>,
    ) {
        if viewport.0 == 0 || viewport.1 == 0 {
            return;
        }
        let half_extent = Vec2::new(viewport.0 as f32, viewport.1 as f32) * 0.5;
        let mut base = (vertices.len() / size_of::<[f32; 5]>()) as u32;
        for (ends, visibility) in self.edges.visible_edges(&position, view_back, true) {
            if !ends.into_iter().any(&skin_visible) {
                continue;
            }
            let [start, end] = ends.map(|index| project(view_projection, position(index)));
            let Some(stroke) = capsule(start, end, half_extent, visibility) else {
                continue;
            };
            for corner in stroke {
                vertices.extend(
                    corner
                        .to_array()
                        .into_iter()
                        .chain(uv)
                        .flat_map(f32::to_le_bytes),
                );
            }
            indices.extend(
                INDICES
                    .into_iter()
                    .flat_map(|index| (base + index).to_le_bytes()),
            );
            base += VERTICES as u32;
        }
    }
}

fn capsule(start: Vec3, end: Vec3, half_extent: Vec2, visibility: f32) -> Option<[Vec3; VERTICES]> {
    let delta = (end - start).truncate() * half_extent;
    let length = delta.length();
    // The indexed draw writes opaque depth. Use the integral of the feather
    // profile as geometric coverage for the native MSAA pass.
    let radius = 0.5 * SOFT_RADIUS_PX * soft_strength(length, visibility);
    if radius <= 0.0 || !radius.is_finite() {
        return None;
    }
    let clip_radius = Vec2::splat(radius) / half_extent;
    let lower = start.min(end).truncate() - clip_radius;
    let upper = start.max(end).truncate() + clip_radius;
    if lower.max_element() > 1.0 || upper.min_element() < -1.0 {
        return None;
    }
    let along = delta * (radius / length);
    let across = along.perp();
    let start = start.with_z((start.z - DEPTH_BIAS).max(0.0));
    let end = end.with_z((end.z - DEPTH_BIAS).max(0.0));
    let corner = |anchor: Vec3, offset: Vec2| anchor + (offset / half_extent).extend(0.0);
    Some([
        corner(start, across),
        corner(start, (-along + across) * DIAGONAL),
        corner(start, -along),
        corner(start, (-along - across) * DIAGONAL),
        corner(start, -across),
        corner(end, -across),
        corner(end, (along - across) * DIAGONAL),
        corner(end, along),
        corner(end, (along + across) * DIAGONAL),
        corner(end, across),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capsule_eases_coverage_without_moving_the_depth_of_yielding_caps() {
        let start = Vec3::new(-0.2, 0.0, 0.4);
        let end = Vec3::new(0.2, 0.0, 0.5);
        let half_extent = Vec2::new(480.0, 360.0);
        let full = capsule(start, end, half_extent, 1.0).unwrap();
        let half = capsule(start, end, half_extent, 0.5).unwrap();

        assert!(capsule(start, end, half_extent, 0.0).is_none());
        assert!(capsule(start, start, half_extent, 1.0).is_none());
        assert!(capsule(start + 2.0 * Vec3::X, end + 2.0 * Vec3::X, half_extent, 1.0).is_none());
        assert!(full[2].x < start.x && full[7].x > end.x);
        assert!((full[0].y - 2.0 * half[0].y).abs() < 1e-6);
        assert_eq!(full[2].z, start.z - DEPTH_BIAS);
        assert_eq!(full[7].z, end.z - DEPTH_BIAS);
    }
}
