use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};

use super::eye_detail::{FACE_HEIGHT, FACE_WIDTH, WIDTH};
use crate::mesh::{FACE_MATERIAL, Mesh};

struct Texel {
    sources: [usize; 3],
    weights: Vec3,
    gain: [u8; 3],
}

pub(super) struct FaceTint {
    start: usize,
    uv: Vec<Vec2>,
    texels: Vec<Option<Texel>>,
}

impl FaceTint {
    pub(super) fn prepare(glb: &[u8], mesh: &Mesh, rgba: &[u8]) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse the face tint mesh")?;
        let blob = asset
            .blob
            .as_deref()
            .context("face tint mesh has no BIN chunk")?;
        let primitive = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|part| part.material().name() == Some(FACE_MATERIAL))
            .context("missing skin material for the face tint")?;
        let reader = primitive
            .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
        let extent = Vec2::new(FACE_WIDTH as f32, FACE_HEIGHT as f32);
        // The source skin UVs occupy the upper-left quarter of the 4K atlas.
        let uv = reader
            .read_tex_coords(0)
            .context("missing face tint TEXCOORD_0")?
            .into_f32()
            .map(|uv| Vec2::from_array(uv) * (2.0 * extent))
            .collect::<Vec<_>>();
        let vertices = &mesh.material_vertices[0];
        ensure!(
            uv.len() == vertices.len() && rgba.len() == WIDTH * FACE_HEIGHT * 4,
            "face tint extent does not match the prepared mesh"
        );

        let mut texels: Vec<Option<Texel>> = (0..FACE_WIDTH * FACE_HEIGHT).map(|_| None).collect();
        let mut distances = vec![f32::INFINITY; texels.len()];
        let triangles = mesh.indices.as_chunks::<3>().0;
        for index in mesh.material_triangles[0].clone() {
            if mesh.is_back_hair_skin_triangle(index) {
                continue;
            }
            let sources = triangles[index].map(|index| index as usize);
            let [a, b, c] = sources.map(|index| uv[index - vertices.start]);
            let low = a.min(b).min(c);
            let high = a.max(b).max(c);
            ensure!(
                low.is_finite()
                    && high.is_finite()
                    && low.cmpge(Vec2::ZERO).all()
                    && high.cmple(extent).all(),
                "face skin UV is outside the packed quadrant"
            );
            let ab = b - a;
            let ac = c - a;
            let area = ab.perp_dot(ac);
            if area.abs() <= f32::EPSILON {
                continue;
            }

            // Extend each chart by a texel so the sampler has colors at its edge.
            let [left, top] = (low - 1.0)
                .floor()
                .max(Vec2::ZERO)
                .to_array()
                .map(|v| v as usize);
            let [right, bottom] = (high + 1.0)
                .ceil()
                .min(extent)
                .to_array()
                .map(|v| v as usize);
            for y in top..bottom {
                for x in left..right {
                    let point = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                    let offset = point - a;
                    let v = offset.perp_dot(ac) / area;
                    let w = ab.perp_dot(offset) / area;
                    let weights = Vec3::new(1.0 - v - w, v, w).max(Vec3::ZERO);
                    let weights = weights / weights.element_sum();
                    let projected = a * weights.x + b * weights.y + c * weights.z;
                    let distance = point.distance_squared(projected);
                    let index = y * FACE_WIDTH + x;
                    if distance >= distances[index] {
                        continue;
                    }
                    distances[index] = distance;
                    let offset = (y * WIDTH + x) * 4;
                    let gain = [rgba[offset], rgba[offset + 1], rgba[offset + 2]];
                    texels[index] = Some(Texel {
                        sources,
                        weights,
                        gain,
                    });
                }
            }
        }
        ensure!(texels.iter().any(Option::is_some), "empty face tint tile");
        Ok(Self {
            start: vertices.start,
            uv,
            texels,
        })
    }

    pub(super) fn coordinates(&self, index: usize) -> Option<Vec2> {
        self.uv.get(index.checked_sub(self.start)?).copied()
    }

    pub(super) fn write(
        &self,
        atlas: &mut [u8],
        [width, height]: [usize; 2],
        [left, top]: [usize; 2],
        shade_uv: &[[f32; 2]],
    ) {
        for (index, texel) in self.texels.iter().enumerate() {
            let Some(Texel {
                sources,
                weights,
                gain,
            }) = texel
            else {
                continue;
            };
            let [a, b, c] = sources.map(|source| Vec2::from_array(shade_uv[source]));
            let uv = a * weights.x + b * weights.y + c * weights.z;
            let x = (uv.x * width as f32) as usize;
            let y = (uv.y * height as f32) as usize;
            let source = (y.min(height - 1) * width + x.min(width - 1)) * 4;
            let target = ((top + index / FACE_WIDTH) * width + left + index % FACE_WIDTH) * 4;
            for (channel, factor) in gain.iter().copied().enumerate() {
                let lit = u16::from(atlas[source + channel]);
                atlas[target + channel] = ((lit * u16::from(factor) + 64) / 128).min(255) as u8;
            }
            atlas[target + 3] = 255;
        }
    }
}
