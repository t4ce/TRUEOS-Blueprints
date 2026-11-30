use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use glam::{Mat2, Vec2, Vec3};

pub(super) const VERTEX_COUNT: usize = 256;
pub(super) const INDEX_COUNT: usize = 1350;
const TRIANGLE_COUNT: usize = INDEX_COUNT / 3;
const VERTEX_BYTES: usize = 5 * size_of::<f32>();
const TRIANGLE_BYTES: usize = 3 * size_of::<u16>();
const SURFACE_BYTES: usize = VERTEX_COUNT * VERTEX_BYTES + TRIANGLE_COUNT * TRIANGLE_BYTES;
// EyeR followed by EyeL, each evaluated in the avatar's glTF bind coordinates.
const SURFACES: &[u8; 2 * SURFACE_BYTES] = include_bytes!("../../assets/eye-surfaces.bin");
const GRID_SIZE: usize = 16;
const EDGE_TOLERANCE: f32 = 0.000_02;

struct ProjectedTriangle {
    origin: Vec3,
    xy_to_weights: Mat2,
    depth_deltas: Vec2,
}

impl ProjectedTriangle {
    fn depth_at(&self, point: Vec2) -> Option<f32> {
        let weights = self.xy_to_weights * (point - self.origin.truncate());
        (weights.min_element() >= -EDGE_TOLERANCE && weights.element_sum() <= 1.0 + EDGE_TOLERANCE)
            .then(|| self.origin.z + self.depth_deltas.dot(weights))
    }
}

pub(super) struct EyeSurface {
    positions: Vec<Vec3>,
    triangles: Vec<[u16; 3]>,
    projected: Vec<ProjectedTriangle>,
    border: Vec<[Vec3; 2]>,
    grid_origin: Vec2,
    grid_scale: Vec2,
    bins: [Vec<u16>; GRID_SIZE * GRID_SIZE],
}

impl EyeSurface {
    pub(super) fn load() -> Result<[Self; 2]> {
        let (right, left) = SURFACES.split_at(SURFACE_BYTES);
        Ok([Self::decode(right)?, Self::decode(left)?])
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let (vertices, indices) = bytes.split_at(VERTEX_COUNT * VERTEX_BYTES);
        let mut positions = Vec::with_capacity(VERTEX_COUNT);
        let (vertices, _) = vertices.as_chunks::<VERTEX_BYTES>();
        for vertex in vertices {
            let (values, _) = vertex.as_chunks::<4>();
            let [x, y, z, u, v] = std::array::from_fn(|index| f32::from_le_bytes(values[index]));
            ensure!(
                [x, y, z, u, v].into_iter().all(f32::is_finite),
                "nonfinite eye surface vertex"
            );
            positions.push(Vec3::new(x, y, z));
        }
        let (minimum, maximum) = positions.iter().fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(minimum, maximum), position| {
                let xy = position.truncate();
                (minimum.min(xy), maximum.max(xy))
            },
        );
        let extent = maximum - minimum;
        ensure!(extent.min_element() > 0.0, "empty eye surface bounds");
        let grid_scale = GRID_SIZE as f32 / extent;
        let mut bins: [Vec<u16>; GRID_SIZE * GRID_SIZE] = std::array::from_fn(|_| Vec::new());
        let mut triangles = Vec::with_capacity(TRIANGLE_COUNT);
        let mut projected = Vec::with_capacity(TRIANGLE_COUNT);
        let mut edges = BTreeMap::<[u16; 2], u8>::new();
        let (indices, _) = indices.as_chunks::<TRIANGLE_BYTES>();
        for (index, record) in indices.iter().enumerate() {
            let (values, _) = record.as_chunks::<2>();
            let triangle = std::array::from_fn(|i| u16::from_le_bytes(values[i]));
            ensure!(
                triangle.iter().all(|&i| usize::from(i) < positions.len()),
                "invalid eye surface triangle index"
            );
            let [a, b, c] = triangle.map(|i| positions[usize::from(i)]);
            let [ab, ac] = [b - a, c - a];
            let basis = Mat2::from_cols(ab.truncate(), ac.truncate());
            let determinant = basis.determinant();
            // The sheet faces −Z and must stay single-sided in the sampling plane.
            ensure!(
                determinant.is_finite() && determinant < -1e-9,
                "folded or degenerate eye surface triangle"
            );
            projected.push(ProjectedTriangle {
                origin: a,
                xy_to_weights: basis.inverse(),
                depth_deltas: Vec2::new(ab.z, ac.z),
            });
            triangles.push(triangle);
            let low = a.min(b).min(c).truncate();
            let high = a.max(b).max(c).truncate();
            let [left, top] = grid_cell(low, minimum, grid_scale);
            let [right, bottom] = grid_cell(high, minimum, grid_scale);
            for y in top..=bottom {
                for x in left..=right {
                    bins[y * GRID_SIZE + x].push(index as u16);
                }
            }
            let [a, b, c] = triangle;
            for [a, b] in [[a, b], [b, c], [c, a]] {
                let uses = edges.entry([a.min(b), a.max(b)]).or_default();
                *uses += 1;
                ensure!(*uses <= 2, "nonmanifold eye surface edge");
            }
        }
        let border: Vec<_> = edges
            .into_iter()
            .filter(|&(_, uses)| uses == 1)
            .map(|(edge, _)| edge.map(|i| positions[usize::from(i)]))
            .collect();
        ensure!(!border.is_empty(), "missing eye surface border");
        Ok(Self {
            positions,
            triangles,
            projected,
            border,
            grid_origin: minimum,
            grid_scale,
            bins,
        })
    }

    pub(super) fn positions(&self) -> &[Vec3] {
        &self.positions
    }

    pub(super) fn triangles(&self) -> &[[u16; 3]] {
        &self.triangles
    }

    pub(super) fn project(&self, point: Vec2) -> Vec3 {
        let [x, y] = grid_cell(point, self.grid_origin, self.grid_scale);
        if let Some(depth) = self.bins[y * GRID_SIZE + x]
            .iter()
            .filter_map(|&index| self.projected[usize::from(index)].depth_at(point))
            .reduce(f32::min)
        {
            return point.extend(depth);
        }

        self.border
            .iter()
            .map(|&[start, end]| {
                let edge = (end - start).truncate();
                let progress =
                    ((point - start.truncate()).dot(edge) / edge.length_squared()).clamp(0.0, 1.0);
                let nearest = start.lerp(end, progress);
                (point.distance_squared(nearest.truncate()), nearest)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.z.total_cmp(&b.1.z)))
            .expect("validated eye surface border")
            .1
    }
}

fn grid_cell(point: Vec2, origin: Vec2, scale: Vec2) -> [usize; 2] {
    ((point - origin) * scale)
        .to_array()
        .map(|axis| (axis as usize).min(GRID_SIZE - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_matches_every_rendered_triangle() {
        let [right, left] = EyeSurface::load().unwrap();
        assert!(right.positions().iter().all(|point| point.x > 0.0));
        assert!(left.positions().iter().all(|point| point.x < 0.0));
        for eye in [right, left] {
            for &point in eye.positions() {
                assert!(eye.project(point.truncate()).abs_diff_eq(point, 1e-6));
            }
            for &indices in eye.triangles() {
                let [a, b, c] = indices.map(|i| eye.positions()[usize::from(i)]);
                let point = (a + b + c) / 3.0;
                assert!(eye.project(point.truncate()).abs_diff_eq(point, 1e-6));
            }
        }
    }

    #[test]
    fn projection_outside_the_surface_stops_at_its_border() {
        for eye in EyeSurface::load().unwrap() {
            let extreme = eye
                .positions()
                .iter()
                .max_by(|a, b| a.x.total_cmp(&b.x))
                .unwrap();
            let outside = extreme.truncate() + Vec2::X;
            assert!(eye.project(outside).abs_diff_eq(*extreme, 1e-6));
        }
    }
}
