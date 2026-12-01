use std::ops::Range;

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec2, Vec3};

#[cfg(target_os = "trueos")]
use super::skin_study;
use super::{fire_light::FireLight, normal_detail, sky_light};
#[cfg(not(target_os = "trueos"))]
use crate::skin_study;
use crate::{light, mesh::FACE_MATERIAL};

pub(super) const SIZE: usize = 160;
const BORDER: f32 = 2.0;
const NORMAL_SIZE: usize = 1024;
const NORMAL_PNG: &[u8] = include_bytes!("../../assets/AvatarSample_B-face-normal-1024.png");
const DETAIL_STRENGTH: f32 = 0.35;
const SHADOW_STRENGTH: f32 = 0.40;

#[derive(Clone, Copy)]
struct Sample {
    vertices: [usize; 3],
    weights: Vec3,
    material: skin_study::Material,
    detail: Vec3,
    residual_detail: Vec3,
}

/// A separate face tile keeps shading detail independent of mesh tessellation.
/// Position and normal are interpolated from the current pose at each texel.
pub(super) struct FaceLighting {
    first_vertex: usize,
    coordinates: Vec<[f32; 2]>,
    samples: Vec<(usize, Sample)>,
    posed_positions: Vec<Vec3>,
    pixels: Vec<[u8; 4]>,
}

impl FaceLighting {
    #[cfg(target_os = "trueos")]
    pub(super) async fn load(glb: &[u8], face_vertices: Range<usize>) -> Result<Self> {
        use trueos::vmedia::{self, ImageFormat};

        let image = vmedia::decode(ImageFormat::Png, NORMAL_PNG)
            .await
            .map_err(super::gpu_error)
            .context("decode the per-pixel face normal map")?;
        ensure!(
            [image.info.width, image.info.height] == [NORMAL_SIZE as u32; 2]
                && image.info.stride_bytes == NORMAL_SIZE as u32 * 4,
            "unexpected face normal map extent"
        );
        Self::new(glb, face_vertices, &image.rgba)
    }

    fn new(glb: &[u8], face_vertices: Range<usize>, normal_map: &[u8]) -> Result<Self> {
        ensure!(normal_map.len() == NORMAL_SIZE * NORMAL_SIZE * 4);
        let asset = gltf::Gltf::from_slice(glb).context("parse face lighting mesh")?;
        let blob = asset.blob.as_deref().context("missing face mesh data")?;
        let primitive = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(FACE_MATERIAL))
            .context("missing face lighting material")?;
        let reader = primitive
            .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
        let positions = reader
            .read_positions()
            .context("missing face positions")?
            .map(Vec3::from_array)
            .collect::<Vec<_>>();
        let normals = reader
            .read_normals()
            .context("missing face normals")?
            .map(Vec3::from_array)
            .collect::<Vec<_>>();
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
            face_vertices.len() == positions.len()
                && positions.len() == normals.len()
                && positions.len() == uv.len()
                && positions.iter().all(|v| v.is_finite())
                && normals.iter().all(|v| v.is_finite())
                && uv.iter().all(|v| v.is_finite())
                && !indices.is_empty()
                && indices.len().is_multiple_of(3)
                && indices.iter().all(|&index| index < uv.len()),
            "invalid face lighting mesh"
        );

        // The GLB shares this accessor with other materials. Fit only referenced face UVs.
        let (low, high) = indices.iter().fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(low, high), &index| (low.min(uv[index]), high.max(uv[index])),
        );
        ensure!((high - low).min_element() > 0.0, "empty face UV extent");
        let extent = SIZE as f32 - 2.0 * BORDER;
        let map_uv = |uv: Vec2| Vec2::splat(BORDER) + (uv - low) / (high - low) * extent;
        let coordinates = uv.iter().copied().map(map_uv).collect::<Vec<_>>();
        let normal_at = |uv| normal_detail::sample_normal(normal_map, NORMAL_SIZE, uv);
        let mut raster = vec![None; SIZE * SIZE];
        for &corners in indices.as_chunks::<3>().0 {
            let [a, b, c] = corners.map(|index| coordinates[index]);
            let ab = b - a;
            let ac = c - a;
            let area = ab.perp_dot(ac);
            if area.abs() < f32::EPSILON {
                continue;
            }
            let [uv_a, uv_b, uv_c] = corners.map(|index| uv[index]);
            let [p_a, p_b, p_c] = corners.map(|index| positions[index]);
            let [n_a, n_b, n_c] = corners.map(|index| normals[index]);
            let [d_a, d_b, d_c] = corners.map(|index| normal_at(uv[index]));
            let tangent = (p_b - p_a) * (uv_c.y - uv_a.y) - (p_c - p_a) * (uv_b.y - uv_a.y);
            let tangent = tangent.normalize_or_zero() * area.signum();
            let bitangent = (p_c - p_a) * (uv_b.x - uv_a.x) - (p_b - p_a) * (uv_c.x - uv_a.x);
            let bitangent = bitangent.normalize_or_zero() * area.signum();
            let min = a.min(b).min(c) - Vec2::splat(0.5);
            let max = a.max(b).max(c) - Vec2::splat(0.5);
            for y in min.y.ceil().max(0.0) as usize..=max.y.floor().min((SIZE - 1) as f32) as usize
            {
                for x in
                    min.x.ceil().max(0.0) as usize..=max.x.floor().min((SIZE - 1) as f32) as usize
                {
                    let offset = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a;
                    let v = offset.perp_dot(ac) / area;
                    let w = ab.perp_dot(offset) / area;
                    let u = 1.0 - v - w;
                    if u.min(v).min(w) < -1e-5 {
                        continue;
                    }
                    let bind = p_a * u + p_b * v + p_c * w;
                    let normal = (n_a * u + n_b * v + n_c * w).normalize_or_zero();
                    let tangent = (tangent - normal * normal.dot(tangent)).normalize_or_zero();
                    let cross = normal.cross(tangent);
                    let bitangent = cross * cross.dot(bitangent).signum();
                    let map_detail = |detail: Vec3| tangent * detail.x + bitangent * detail.y;
                    let detail = normal_at(uv_a * u + uv_b * v + uv_c * w);
                    let vertex_detail = d_a * u + d_b * v + d_c * w;
                    let destination = &mut raster[y * SIZE + x];
                    if destination.is_none() {
                        *destination = Some(Sample {
                            vertices: corners,
                            weights: Vec3::new(u, v, w),
                            material: skin_study::Material::at(bind),
                            detail: map_detail(detail),
                            residual_detail: map_detail(detail - vertex_detail),
                        });
                    }
                }
            }
        }
        ensure!(
            raster.iter().any(Option::is_some),
            "empty face lighting tile"
        );
        // Fill texels immediately outside each UV island so its edge doesn't pick up black.
        let mut padded = raster.clone();
        for (index, out) in padded.iter_mut().enumerate() {
            if out.is_some() {
                continue;
            }
            let x = index % SIZE;
            let y = index / SIZE;
            for radius in 1..=2 {
                let min_x = x.saturating_sub(radius);
                let min_y = y.saturating_sub(radius);
                let max_x = (x + radius).min(SIZE - 1);
                let max_y = (y + radius).min(SIZE - 1);
                let closest = (min_y..=max_y)
                    .flat_map(|v| (min_x..=max_x).map(move |u| (u, v)))
                    .filter(|&(u, v)| raster[v * SIZE + u].is_some())
                    .min_by_key(|&(u, v)| u.abs_diff(x).pow(2) + v.abs_diff(y).pow(2));
                if let Some((u, v)) = closest {
                    *out = raster[v * SIZE + u];
                    break;
                }
            }
        }
        let samples = padded
            .into_iter()
            .enumerate()
            .filter_map(|(index, sample)| Some((index, sample?)))
            .collect();
        Ok(Self {
            first_vertex: face_vertices.start,
            coordinates: coordinates.into_iter().map(|uv| uv.to_array()).collect(),
            samples,
            posed_positions: vec![Vec3::ZERO; face_vertices.len()],
            pixels: vec![[0, 0, 0, 255]; SIZE * SIZE],
        })
    }

    pub(super) fn coordinates(&self, index: usize) -> Option<[f32; 2]> {
        self.coordinates
            .get(index.checked_sub(self.first_vertex)?)
            .copied()
    }

    pub(super) fn write(
        &mut self,
        normals: &[[f32; 3]],
        position_at: impl Fn(usize) -> Vec3,
        head_from_bind: Mat4,
        sky: &sky_light::SkyLight,
        back: Vec3,
        emitter: Option<(&FireLight, f32, f32)>,
        skin_study: bool,
        pixel_light: bool,
        shadow: impl Fn(Vec3, Vec3) -> f32,
    ) -> &[[u8; 4]] {
        let base = sky_light::linear_rgb(light::SKIN_SRGB);
        let ambient = if skin_study {
            skin_study::AMBIENT
        } else {
            light::AMBIENT
        };
        let key = sky.key_direction();
        let lighting = skin_study::Lighting::with_key(key, back);
        let half = (key + back).normalize_or_zero();
        let ambient_color = base * ambient;
        for (index, position) in self.posed_positions.iter_mut().enumerate() {
            *position = position_at(self.first_vertex + index);
        }
        for &(index, sample) in &self.samples {
            let [a, b, c] = sample.vertices;
            let Vec3 { x: u, y: v, z: w } = sample.weights;
            let position = self.posed_positions[a] * u
                + self.posed_positions[b] * v
                + self.posed_positions[c] * w;
            let normal_at = |local| Vec3::from_array(normals[self.first_vertex + local]);
            let posed_normal =
                (normal_at(a) * u + normal_at(b) * v + normal_at(c) * w).normalize_or_zero();
            let normal = if pixel_light {
                // Skin Study uses authored vertex normals. The regular reel already bakes
                // the map into its vertices, so it only needs the detail between vertices.
                let detail = if skin_study {
                    sample.detail
                } else {
                    sample.residual_detail
                };
                (posed_normal + DETAIL_STRENGTH * head_from_bind.transform_vector3(detail))
                    .normalize_or_zero()
            } else {
                posed_normal
            };
            let diffuse = normal.dot(key).clamp(0.0, 1.0);
            let energy = if skin_study {
                skin_study::light_rgb(lighting.energy(normal, sample.material))
            } else {
                Vec3::splat(ambient + (1.0 - ambient) * diffuse)
            };
            let specular = if pixel_light {
                sheen(normal.dot(half), diffuse)
            } else {
                0.0
            };
            let key_color = sky.key_light(base, base * energy + Vec3::splat(specular), ambient);
            let visible =
                1.0 - SHADOW_STRENGTH * (1.0 - shadow(position, posed_normal).clamp(0.0, 1.0));
            let key_color = ambient_color + (key_color - ambient_color) * visible;
            let lit = emitter.map_or(key_color, |(fire, gain, mix)| {
                let sample = fire.at(position);
                let mut direct = sample.direct(normal, base);
                if pixel_light {
                    // Modulate the close-up sheen by the same moving emitter and falloff.
                    direct += sample.dielectric(normal, Vec3::splat(0.02), 0.50);
                }
                key_color.lerp(ambient_color + direct * gain, mix)
            });
            let [r, g, b] = sky_light::encode_rgb(sky.environment(normal, base, lit));
            self.pixels[index] = [r, g, b, 255];
        }
        &self.pixels
    }
}

fn sheen(half_alignment: f32, diffuse: f32) -> f32 {
    let h = half_alignment.clamp(0.0, 1.0);
    let h2 = h * h;
    let h4 = h2 * h2;
    let h8 = h4 * h4;
    0.038 * h8 * h8 * diffuse
}

#[cfg(all(test, not(target_os = "trueos")))]
mod tests {
    use super::*;

    fn normal_map() -> Vec<u8> {
        use png::{BitDepth, ColorType};

        let mut reader = png::Decoder::new(std::io::Cursor::new(NORMAL_PNG))
            .read_info()
            .unwrap();
        let mut source = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut source).unwrap();
        assert_eq!([info.width, info.height], [NORMAL_SIZE as u32; 2]);
        assert_eq!(info.bit_depth, BitDepth::Eight);
        source.truncate(info.buffer_size());
        match info.color_type {
            ColorType::Rgba => source,
            ColorType::Rgb => source
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|&[r, g, b]| [r, g, b, 255])
                .collect(),
            _ => panic!("expected a face RGB normal map"),
        }
    }

    #[test]
    fn real_face_tile_has_uv_coverage_and_independent_shading() {
        use crate::{HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS};

        let rig = Animation::procedural(HUMANOID_GLB, &PREVIEW_MATERIALS).unwrap();
        let positions = rig.bind_positions(0).collect::<Vec<_>>();
        let mut tile = FaceLighting::new(HUMANOID_GLB, 0..positions.len(), &normal_map()).unwrap();
        let normals =
            normal_detail::bake(HUMANOID_GLB, FACE_MATERIAL, None, |_| Vec2::ZERO).unwrap();
        assert!(tile.samples.len() > SIZE * SIZE / 2);
        assert!(tile.coordinates(positions.len()).is_none());
        for &(_, sample) in &tile.samples {
            for index in sample.vertices {
                let uv = tile.coordinates(index).unwrap();
                assert!(uv.into_iter().all(|v| (1.99..=158.01).contains(&v)));
            }
        }
        let back = crate::autobs::camera_back(crate::autobs::BASE_YAW);
        let sky = sky_light::SkyLight::new(back, sky_light::Levels::default());
        let unchecked = tile
            .write(
                &normals,
                |i| positions[i],
                Mat4::IDENTITY,
                &sky,
                back,
                None,
                true,
                false,
                |_, _| 1.0,
            )
            .to_vec();
        let lit = tile
            .write(
                &normals,
                |i| positions[i],
                Mat4::IDENTITY,
                &sky,
                back,
                None,
                true,
                true,
                |_, _| 1.0,
            )
            .to_vec();
        let shadowed = tile.write(
            &normals,
            |i| positions[i],
            Mat4::IDENTITY,
            &sky,
            back,
            None,
            true,
            false,
            |_, _| 0.0,
        );
        assert!(lit.iter().zip(&unchecked).filter(|(a, b)| a != b).count() > SIZE * SIZE / 4);
        assert!(
            shadowed
                .iter()
                .zip(&unchecked)
                .filter(|(a, b)| a != b)
                .count()
                > SIZE * SIZE / 4
        );
        assert!(
            shadowed
                .iter()
                .zip(&unchecked)
                .all(|(a, b)| (0..3).all(|i| a[i] <= b[i]))
        );

        let face_y = positions[tile.samples[0].1.vertices[0]].y;
        let cast = |x| {
            FireLight::new(
                Vec3::new(x, face_y, -0.5),
                back,
                0.0,
                [255, 180, 118],
                [255, 226, 190],
            )
        };
        let fire_left = cast(-0.25);
        let fire_right = cast(0.25);
        let left = tile
            .write(
                &normals,
                |i| positions[i],
                Mat4::IDENTITY,
                &sky,
                back,
                Some((&fire_left, 1.0, 1.0)),
                true,
                true,
                |_, _| 1.0,
            )
            .to_vec();
        let right = tile.write(
            &normals,
            |i| positions[i],
            Mat4::IDENTITY,
            &sky,
            back,
            Some((&fire_right, 1.0, 1.0)),
            true,
            true,
            |_, _| 1.0,
        );
        assert!(left.iter().zip(right).filter(|(a, b)| a != b).count() > SIZE * SIZE / 4);
    }
}
