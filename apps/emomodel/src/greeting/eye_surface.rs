use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use glam::Vec3;

pub(super) const VERTEX_COUNT: usize = 256;
pub(super) const INDEX_COUNT: usize = 1350;
const TRIANGLE_COUNT: usize = INDEX_COUNT / 3;
const VERTEX_BYTES: usize = 5 * size_of::<f32>();
const TRIANGLE_BYTES: usize = 3 * size_of::<u16>();
const SURFACE_BYTES: usize = VERTEX_COUNT * VERTEX_BYTES + TRIANGLE_COUNT * TRIANGLE_BYTES;
// EyeR followed by EyeL, each evaluated in the avatar's glTF bind coordinates.
const SURFACES: &[u8; 2 * SURFACE_BYTES] = include_bytes!("../../assets/eye-surfaces.bin");
pub(super) struct EyeSurface {
    positions: Vec<Vec3>,
    triangles: Vec<[u16; 3]>,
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
        let mut triangles = Vec::with_capacity(TRIANGLE_COUNT);
        let mut edges = BTreeMap::<[u16; 2], u8>::new();
        let (indices, _) = indices.as_chunks::<TRIANGLE_BYTES>();
        for record in indices {
            let (values, _) = record.as_chunks::<2>();
            let triangle = std::array::from_fn(|i| u16::from_le_bytes(values[i]));
            ensure!(
                triangle.iter().all(|&i| usize::from(i) < positions.len()),
                "invalid eye surface triangle index"
            );
            let [a, b, c] = triangle.map(|i| positions[usize::from(i)]);
            let determinant = (b - a).truncate().perp_dot((c - a).truncate());
            // The sheet faces −Z and must stay single-sided in the sampling plane.
            ensure!(
                determinant.is_finite() && determinant < -1e-9,
                "folded or degenerate eye surface triangle"
            );
            triangles.push(triangle);
            let [a, b, c] = triangle;
            for [a, b] in [[a, b], [b, c], [c, a]] {
                let uses = edges.entry([a.min(b), a.max(b)]).or_default();
                *uses += 1;
                ensure!(*uses <= 2, "nonmanifold eye surface edge");
            }
        }
        ensure!(
            edges.values().any(|&uses| uses == 1),
            "missing eye surface border"
        );
        Ok(Self {
            positions,
            triangles,
        })
    }

    pub(super) fn positions(&self) -> &[Vec3] {
        &self.positions
    }

    pub(super) fn triangles(&self) -> &[[u16; 3]] {
        &self.triangles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_eye_sheets_remain_on_their_respective_sides() {
        let [right, left] = EyeSurface::load().unwrap();
        assert!(right.positions().iter().all(|point| point.x > 0.0));
        assert!(left.positions().iter().all(|point| point.x < 0.0));
    }
}
