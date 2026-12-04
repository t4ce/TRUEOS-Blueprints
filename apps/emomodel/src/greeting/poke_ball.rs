use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use glam::Vec3;

use super::metal_wire::decode_vector;

const MODEL: &[u8] = include_bytes!("../../assets/poke-ball.bin");
const VERTEX_BYTES: usize = 6 * size_of::<f32>();
const TRIANGLE_BYTES: usize = 4 + 3 * VERTEX_BYTES;
pub(super) const RADIUS: f32 = 0.045;
pub(super) const RED_SRGB: [u8; 3] = [211, 64, 89];

pub(super) struct Vertex {
    pub(super) position: Vec3,
    pub(super) normal: Vec3,
    pub(super) color: usize,
}

pub(super) struct Mesh {
    pub(super) colors: Vec<[u8; 3]>,
    pub(super) vertices: Vec<Vertex>,
    pub(super) indices: Vec<u32>,
}

impl Mesh {
    pub(super) fn load() -> Result<Self> {
        let (count, data) = MODEL
            .split_first_chunk::<4>()
            .context("missing Poké Ball header")?;
        let (triangles, trailing) = data.as_chunks::<TRIANGLE_BYTES>();
        ensure!(
            !triangles.is_empty()
                && triangles.len() == u32::from_le_bytes(*count) as usize
                && trailing.is_empty(),
            "invalid Poké Ball triangle data",
        );
        let mut colors = Vec::new();
        let mut vertices = Vec::new();
        let mut indices = Vec::with_capacity(triangles.len() * 3);
        let mut slots = HashMap::new();
        for triangle in triangles {
            let [r, g, b, _, ..] = *triangle;
            let rgb = [r, g, b];
            let color = colors
                .iter()
                .position(|&entry| entry == rgb)
                .unwrap_or_else(|| {
                    colors.push(rgb);
                    colors.len() - 1
                });
            for &record in triangle[4..].as_chunks::<VERTEX_BYTES>().0 {
                let index = slots.entry((color, record)).or_insert_with(|| {
                    let (position, normal) = record.split_first_chunk::<12>().unwrap();
                    let index = vertices.len() as u32;
                    vertices.push(Vertex {
                        position: decode_vector(position),
                        normal: decode_vector(normal.try_into().unwrap()),
                        color,
                    });
                    index
                });
                indices.push(*index);
            }
        }
        ensure!(
            vertices
                .iter()
                .all(|v| v.position.is_finite() && v.normal.is_normalized()),
            "invalid Poké Ball positions or normals",
        );
        Ok(Self {
            colors,
            vertices,
            indices,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baked_ball_keeps_the_authored_colors_and_button_orientation() {
        let mesh = Mesh::load().unwrap();
        for color in [[255, 255, 255], [216, 242, 184], RED_SRGB, [0, 0, 0]] {
            assert!(mesh.colors.contains(&color));
        }
        let lock = mesh
            .colors
            .iter()
            .position(|&color| color == [216, 242, 184])
            .unwrap();
        let front = mesh.vertices.iter().filter(|vertex| vertex.color == lock);
        assert!(front.clone().all(|vertex| vertex.position.z > 0.8));
        assert!(front.count() > 0);
        assert!(mesh.vertices.len() < mesh.indices.len());
    }
}
