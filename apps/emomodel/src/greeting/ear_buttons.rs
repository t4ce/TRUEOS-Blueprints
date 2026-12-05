use std::f32::consts::{PI, TAU};

use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};

use super::{hair_stars::WIDTH_RADIUS, metal_wire::decode_vector};

const CENTERS: &[u8] = include_bytes!("../../assets/AvatarSample_B-ear-buttons.bin");
const SIDES: u32 = 12;
const RINGS: u32 = 5;
const SPHERE_VERTICES: u32 = SIDES * RINGS + 2;

pub(super) struct EarButtons {
    centers: Vec<Vec3>,
    unit_normals: Vec<Vec3>,
    indices: Vec<u32>,
}

impl EarButtons {
    pub(super) fn new() -> Result<Self> {
        let (points, remainder) = CENTERS.as_chunks::<12>();
        let centers: Vec<_> = points.iter().map(decode_vector).collect();
        ensure!(
            remainder.is_empty()
                && !centers.is_empty()
                && centers.iter().all(|center| center.is_finite()),
            "invalid authored ear button positions"
        );

        let mut unit_normals = Vec::with_capacity(SPHERE_VERTICES as usize);
        unit_normals.push(Vec3::Y);
        for ring in 1..=RINGS {
            let (radius, y) = (PI * ring as f32 / (RINGS + 1) as f32).sin_cos();
            for side in 0..SIDES {
                let (z, x) = (TAU * side as f32 / SIDES as f32).sin_cos();
                unit_normals.push(Vec3::new(radius * x, y, radius * z));
            }
        }
        unit_normals.push(Vec3::NEG_Y);

        let mut sphere_indices = Vec::with_capacity((6 * RINGS * SIDES) as usize);
        for side in 0..SIDES {
            let next = (side + 1) % SIDES;
            sphere_indices.extend([0, 1 + next, 1 + side]);
            for ring in 0..RINGS - 1 {
                let start = 1 + ring * SIDES;
                let (a, b) = (start + side, start + next);
                sphere_indices.extend([a, b, a + SIDES, a + SIDES, b, b + SIDES]);
            }
            let bottom = 1 + (RINGS - 1) * SIDES;
            sphere_indices.extend([bottom + side, bottom + next, SPHERE_VERTICES - 1]);
        }
        let indices = centers
            .iter()
            .enumerate()
            .flat_map(|(button, _)| {
                let base = button as u32 * SPHERE_VERTICES;
                sphere_indices.iter().map(move |index| base + index)
            })
            .collect();
        Ok(Self {
            centers,
            unit_normals,
            indices,
        })
    }

    pub(super) fn vertex_count(&self) -> usize {
        self.centers.len() * self.unit_normals.len()
    }

    pub(super) fn indices(&self) -> &[u32] {
        &self.indices
    }

    pub(super) fn vertices(&self, head_from_bind: Mat4) -> impl Iterator<Item = (Vec3, Vec3)> + '_ {
        self.centers.iter().flat_map(move |&bind_center| {
            let center = head_from_bind.transform_point3(bind_center);
            self.unit_normals.iter().map(move |&normal| {
                let normal = head_from_bind.transform_vector3(normal).normalize();
                (center + WIDTH_RADIUS * normal, normal)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beads_keep_the_star_wire_diameter_and_move_with_the_head() {
        let buttons = EarButtons::new().unwrap();
        let head = Mat4::from_rotation_translation(
            glam::Quat::from_rotation_y(0.7),
            Vec3::new(0.02, 0.24, -0.07),
        );
        let bind: Vec<_> = buttons.vertices(Mat4::IDENTITY).collect();
        let posed: Vec<_> = buttons.vertices(head).collect();
        assert_eq!(bind.len(), buttons.vertex_count());
        for (center, sphere) in buttons
            .centers
            .iter()
            .zip(bind.chunks_exact(SPHERE_VERTICES as usize))
        {
            for &(position, normal) in sphere {
                assert!(normal.is_normalized());
                assert!(position.abs_diff_eq(*center + WIDTH_RADIUS * normal, 1e-6));
            }
            let span = sphere[0].0.distance(sphere.last().unwrap().0);
            assert!((span - 2.0 * WIDTH_RADIUS).abs() < 1e-6);
        }
        for (&(position, normal), &(moved, rotated)) in bind.iter().zip(&posed) {
            assert!(moved.abs_diff_eq(head.transform_point3(position), 1e-6));
            assert!(rotated.abs_diff_eq(head.transform_vector3(normal), 1e-6));
        }
        for &[a, b, c] in buttons.indices().as_chunks::<3>().0 {
            let [(a, na), (b, nb), (c, nc)] = [a, b, c].map(|index| posed[index as usize]);
            assert!((b - a).cross(c - a).dot(na + nb + nc) > 0.0);
        }
    }
}
