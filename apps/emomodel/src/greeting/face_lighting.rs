use std::ops::Range;

use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};

use super::sky_light;
use crate::mesh::FACE_MATERIAL;

pub(super) const WIDTH: usize = 96;
pub(super) const HEIGHT: usize = 160;
const BORDER: f32 = 2.0;

#[derive(Clone, Copy)]
struct Sample {
    vertices: [usize; 3],
    weights: Vec3,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Surface {
    pub(super) position: Vec3,
    pub(super) normal: Vec3,
    pub(super) color: Vec3,
    pub(super) direct_key: Vec3,
}

/// Resolve projected light and shadow between the face vertices. Ordinary face
/// lighting still uses the shared skin palette and its posed vertex normals.
pub(super) struct Projection {
    first_vertex: usize,
    coordinates: Vec<Option<[f32; 2]>>,
    referenced: Vec<usize>,
    samples: Vec<(usize, Sample)>,
    surfaces: Vec<Surface>,
    pixels: Vec<[u8; 4]>,
}

impl Projection {
    pub(super) fn new(glb: &[u8], face_vertices: Range<usize>) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse face projection mesh")?;
        let blob = asset.blob.as_deref().context("missing face mesh data")?;
        let primitive = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(FACE_MATERIAL))
            .context("missing face projection material")?;
        let reader = primitive
            .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
        let uv = reader
            .read_tex_coords(0)
            .context("missing face TEXCOORD_0")?
            .into_f32()
            .map(Vec2::from_array)
            .collect::<Vec<_>>();
        let indices = reader
            .read_indices()
            .context("missing face indices")?
            .into_u32()
            .map(|index| index as usize)
            .collect::<Vec<_>>();
        ensure!(
            face_vertices.len() == uv.len()
                && uv.iter().all(|v| v.is_finite())
                && !indices.is_empty()
                && indices.len().is_multiple_of(3)
                && indices.iter().all(|&index| index < uv.len()),
            "invalid face projection mesh"
        );

        // The GLB shares this accessor with other materials. Fit only referenced face UVs.
        let (low, high) = indices.iter().fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(low, high), &index| (low.min(uv[index]), high.max(uv[index])),
        );
        ensure!((high - low).min_element() > 0.0, "empty face UV extent");
        let extent = Vec2::new(WIDTH as f32, HEIGHT as f32) - 2.0 * BORDER;
        let map_uv = |uv: Vec2| Vec2::splat(BORDER) + (uv - low) / (high - low) * extent;
        let mut coordinates = vec![None; uv.len()];
        let mut raster = vec![None; WIDTH * HEIGHT];
        for &corners in indices.as_chunks::<3>().0 {
            let [a, b, c] = corners.map(|index| map_uv(uv[index]));
            for (index, mapped) in corners.into_iter().zip([a, b, c]) {
                coordinates[index] = Some(mapped.to_array());
            }
            let ab = b - a;
            let ac = c - a;
            let area = ab.perp_dot(ac);
            if area.abs() < f32::EPSILON {
                continue;
            }
            let min = a.min(b).min(c) - Vec2::splat(0.5);
            let max = a.max(b).max(c) - Vec2::splat(0.5);
            for y in
                min.y.ceil().max(0.0) as usize..=max.y.floor().min((HEIGHT - 1) as f32) as usize
            {
                for x in
                    min.x.ceil().max(0.0) as usize..=max.x.floor().min((WIDTH - 1) as f32) as usize
                {
                    let offset = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a;
                    let v = offset.perp_dot(ac) / area;
                    let w = ab.perp_dot(offset) / area;
                    let u = 1.0 - v - w;
                    if u.min(v).min(w) >= -1e-5 {
                        raster[y * WIDTH + x].get_or_insert(Sample {
                            vertices: corners,
                            weights: Vec3::new(u, v, w),
                        });
                    }
                }
            }
        }
        ensure!(
            raster.iter().any(Option::is_some),
            "empty face projection tile"
        );
        // Pad the UV islands so bilinear filtering doesn't pick up black at an edge.
        let mut padded = raster.clone();
        for (index, out) in padded.iter_mut().enumerate() {
            if out.is_some() {
                continue;
            }
            let x = index % WIDTH;
            let y = index / WIDTH;
            let min_x = x.saturating_sub(2);
            let min_y = y.saturating_sub(2);
            let max_x = (x + 2).min(WIDTH - 1);
            let max_y = (y + 2).min(HEIGHT - 1);
            let closest = (min_y..=max_y)
                .flat_map(|v| (min_x..=max_x).map(move |u| (u, v)))
                .filter(|&(u, v)| raster[v * WIDTH + u].is_some())
                .min_by_key(|&(u, v)| u.abs_diff(x).pow(2) + v.abs_diff(y).pow(2));
            if let Some((u, v)) = closest {
                *out = raster[v * WIDTH + u];
            }
        }
        let samples = padded
            .into_iter()
            .enumerate()
            .filter_map(|(index, sample)| Some((index, sample?)))
            .collect();
        let referenced = coordinates
            .iter()
            .enumerate()
            .filter_map(|(index, uv)| uv.is_some().then_some(index))
            .collect();
        Ok(Self {
            first_vertex: face_vertices.start,
            coordinates,
            referenced,
            samples,
            surfaces: vec![Surface::default(); face_vertices.len()],
            pixels: vec![[0, 0, 0, 255]; WIDTH * HEIGHT],
        })
    }

    pub(super) fn coordinates(&self, index: usize) -> Option<[f32; 2]> {
        self.coordinates
            .get(index.checked_sub(self.first_vertex)?)
            .copied()
            .flatten()
    }

    pub(super) fn write(
        &mut self,
        mut vertex: impl FnMut(usize) -> Surface,
        project: impl Fn(Surface) -> Vec3,
    ) -> &[[u8; 4]] {
        for &index in &self.referenced {
            self.surfaces[index] = vertex(self.first_vertex + index);
        }
        for &(index, sample) in &self.samples {
            let [a, b, c] = sample.vertices.map(|index| self.surfaces[index]);
            let Vec3 { x: u, y: v, z: w } = sample.weights;
            let blend = |a: Vec3, b: Vec3, c: Vec3| a * u + b * v + c * w;
            let color = project(Surface {
                position: blend(a.position, b.position, c.position),
                normal: blend(a.normal, b.normal, c.normal).normalize_or_zero(),
                color: blend(a.color, b.color, c.color),
                direct_key: blend(a.direct_key, b.direct_key, c.direct_key),
            });
            let [r, g, b] = sky_light::encode_rgb(color);
            self.pixels[index] = [r, g, b, 255];
        }
        &self.pixels
    }
}

pub(super) fn sheen(half_alignment: f32, diffuse: f32) -> f32 {
    let h = half_alignment.clamp(0.0, 1.0);
    let h2 = h * h;
    let h4 = h2 * h2;
    let h8 = h4 * h4;
    0.038 * h8 * h8 * diffuse
}

#[cfg(all(test, not(target_os = "trueos")))]
mod tests {
    use super::*;

    #[test]
    fn real_face_projection_covers_the_skin_and_interpolates_light() {
        use crate::{HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS};

        let rig = Animation::procedural(HUMANOID_GLB, &PREVIEW_MATERIALS).unwrap();
        let positions = rig.bind_positions(0).collect::<Vec<_>>();
        let offset = 19;
        let mut tile = Projection::new(HUMANOID_GLB, offset..offset + positions.len()).unwrap();
        assert!(tile.samples.len() > WIDTH * HEIGHT / 2);
        assert!(tile.coordinates(offset - 1).is_none());
        assert!(tile.coordinates(offset + positions.len()).is_none());
        for &(_, sample) in &tile.samples {
            for index in sample.vertices {
                let [u, v] = tile.coordinates(offset + index).unwrap();
                assert!((1.99..=94.01).contains(&u));
                assert!((1.99..=158.01).contains(&v));
            }
        }
        let mut vertices_shaded = 0;
        let pixels = tile.write(
            |index| {
                vertices_shaded += 1;
                Surface {
                    position: positions[index - offset],
                    color: Vec3::splat(0.5),
                    ..Surface::default()
                }
            },
            |surface| surface.color + Vec3::splat(surface.position.x),
        );
        let [neutral, ..] = sky_light::encode_rgb(Vec3::splat(0.5));
        assert!(pixels.iter().any(|pixel| pixel[0] > neutral));
        assert!(pixels.iter().any(|pixel| (1..neutral).contains(&pixel[0])));
        assert!(vertices_shaded < positions.len());
    }
}
