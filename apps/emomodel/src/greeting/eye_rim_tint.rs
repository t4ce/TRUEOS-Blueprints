use std::ops::Range;

use anyhow::{Result, ensure};
use glam::{Vec2, Vec3};

use super::{
    eye_rim::{self, EyeRim, RimTriangle},
    sky_light::{encode_rgb, linear_rgb},
};
use crate::light::SKIN_SRGB;

pub(super) const WIDTH: usize = 96;
const TILE_HEIGHT: usize = 64;
pub(super) const HEIGHT: usize = 2 * TILE_HEIGHT;
const PADDING: usize = 2;
const CONTOUR_WIDTH: f32 = 0.00042;
const CONTOUR_COLOR: [u8; 3] = [245, 169, 189];
const CONTOUR_STRENGTH: f32 = 0.60;
const MAX_TEXEL_FEATHER: f32 = 0.00065;

#[derive(Clone, Copy)]
pub(super) struct InnerContour {
    width: f32,
    camera_feather: f32,
    strength: f32,
}

impl InnerContour {
    pub(super) fn new(pixels_per_meter: f32, extra_px: f32) -> Self {
        let meters_per_pixel = pixels_per_meter.max(1.0).recip();
        Self {
            width: (CONTOUR_WIDTH + extra_px * meters_per_pixel)
                .min(eye_rim::CONTOUR_REACH - MAX_TEXEL_FEATHER),
            camera_feather: (0.5 * meters_per_pixel).clamp(0.000055, 0.00018),
            strength: CONTOUR_STRENGTH * (1.0 - 0.05 * extra_px),
        }
    }

    fn amount(self, distance: f32, texel_feather: f32) -> f32 {
        let feather = self.camera_feather.max(texel_feather);
        if distance >= self.width + feather {
            return 0.0;
        }
        let t = ((distance - self.width + feather) / (2.0 * feather)).max(0.0);
        self.strength * (1.0 - t * t * (3.0 - 2.0 * t))
    }
}

#[derive(Clone, Copy)]
struct Sample {
    triangle: usize,
    weights: Vec3,
    white: f32,
    contour_distance: f32,
    contour_feather: f32,
}

struct Tile {
    triangles: Vec<RimTriangle>,
    origin: Vec2,
    scale: Vec2,
    samples: Vec<(usize, Sample)>,
    shade_uvs: Vec<[Vec2; 3]>,
}

pub(super) struct EyeRimTint {
    tiles: [Tile; 2],
    white_channels: [[u8; 3]; 256],
    contour_channels: [[u8; 3]; 256],
}

impl EyeRimTint {
    pub(super) fn new(
        glb: &[u8],
        face_vertices: Range<usize>,
        face_triangles: Range<usize>,
    ) -> Result<Self> {
        let [right, left] = eye_rim::load(glb, face_vertices, face_triangles)?;
        let base = linear_rgb(SKIN_SRGB);
        let contour_scale = linear_rgb(CONTOUR_COLOR) / base;
        let white_channels = std::array::from_fn(|value| {
            // Replace the skin pigment with white in linear light. The lookup
            // preserves the original light intensity and tint at render time.
            encode_rgb(linear_rgb([value as u8; 3]) / base)
        });
        Ok(Self {
            tiles: [Tile::new(right)?, Tile::new(left)?],
            white_channels,
            contour_channels: std::array::from_fn(|value| {
                encode_rgb(linear_rgb([value as u8; 3]) * contour_scale)
            }),
        })
    }

    pub(super) fn vertex_count(&self) -> usize {
        self.triangles().count() * 3
    }

    fn triangles(&self) -> impl Iterator<Item = &RimTriangle> {
        self.tiles.iter().flat_map(|tile| &tile.triangles)
    }

    pub(super) fn remap_indices(&self, indices: &mut [u32], mut base: u32) {
        for triangle in self.triangles() {
            let first = triangle.index * 3;
            indices[first..first + 3].copy_from_slice(&[base, base + 1, base + 2]);
            base += 3;
        }
    }

    pub(super) fn vertices(&self) -> impl Iterator<Item = (usize, Vec2)> + '_ {
        self.tiles.iter().enumerate().flat_map(|(row, tile)| {
            let offset = Vec2::new(0.0, (row * TILE_HEIGHT) as f32);
            tile.triangles.iter().flat_map(move |triangle| {
                triangle.sources.into_iter().zip(
                    triangle
                        .uv
                        .map(|uv| (uv - tile.origin) * tile.scale + offset),
                )
            })
        })
    }

    pub(super) fn write(
        &mut self,
        atlas: &mut [u8],
        [width, height]: [usize; 2],
        [left, top]: [usize; 2],
        contour: InnerContour,
        shade_uv: impl Fn(usize) -> [f32; 2],
    ) {
        let dimensions = Vec2::new(width as f32, height as f32);
        let pixels = atlas.as_chunks_mut::<4>().0;
        for (row, tile) in self.tiles.iter_mut().enumerate() {
            let top = top + row * TILE_HEIGHT;
            tile.shade_uvs.clear();
            tile.shade_uvs.extend(tile.triangles.iter().map(|triangle| {
                triangle
                    .sources
                    .map(|index| Vec2::from_array(shade_uv(index)) * dimensions)
            }));
            for &(index, sample) in &tile.samples {
                let [a, b, c] = tile.shade_uvs[sample.triangle];
                let Vec3 { x, y, z } = sample.weights;
                let uv = a * x + b * y + c * z;
                let source =
                    (uv.y as usize).min(height - 1) * width + (uv.x as usize).min(width - 1);
                let target = (top + index / WIDTH) * width + left + index % WIDTH;
                let mut color = pixels[source];
                let accent = contour.amount(sample.contour_distance, sample.contour_feather);
                if sample.white > 0.0 || accent > 0.0 {
                    for (channel, byte) in color[..3].iter_mut().enumerate() {
                        let source = usize::from(*byte);
                        let lit = f32::from(*byte);
                        let white = f32::from(self.white_channels[source][channel]);
                        let skin = lit + (white - lit) * sample.white;
                        let ink = f32::from(self.contour_channels[source][channel]);
                        *byte = (skin + (ink - skin) * accent).round() as u8;
                    }
                }
                pixels[target] = color;
            }
        }
    }
}

impl Tile {
    fn new(rim: EyeRim) -> Result<Self> {
        let (low, high) = rim.triangles.iter().flat_map(|triangle| triangle.uv).fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(low, high), uv| (low.min(uv), high.max(uv)),
        );
        ensure!(
            low.is_finite() && high.is_finite() && (high - low).min_element() > 0.0,
            "invalid eye rim tint UV bounds"
        );
        let extent = Vec2::new(WIDTH as f32, TILE_HEIGHT as f32);
        let scale = (extent - Vec2::splat((2 * PADDING) as f32)) / (high - low);
        let origin = low - Vec2::splat(PADDING as f32) / scale;
        let mut raster = vec![None; WIDTH * TILE_HEIGHT];
        for (slot, triangle) in rim.triangles.iter().enumerate() {
            let [a, b, c] = triangle.uv.map(|uv| (uv - origin) * scale);
            let ab = b - a;
            let ac = c - a;
            let area = ab.perp_dot(ac);
            if area.abs() < f32::EPSILON {
                continue;
            }
            let [p, q, r] = triangle.positions;
            let dx = ((q - p) * ac.y - (r - p) * ab.y) / area;
            let dy = ((r - p) * ab.x - (q - p) * ac.x) / area;
            // Pre-filter the narrow stripe for the nearest-sampled atlas.
            let contour_feather = (0.5 * (dx.length() + dy.length())).min(MAX_TEXEL_FEATHER);
            let low = a.min(b).min(c) - Vec2::splat(0.5);
            let high = a.max(b).max(c) - Vec2::splat(0.5);
            for y in low.y.ceil() as usize..(high.y.floor() as usize + 1).min(TILE_HEIGHT) {
                for x in low.x.ceil() as usize..(high.x.floor() as usize + 1).min(WIDTH) {
                    let offset = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a;
                    let v = offset.perp_dot(ac) / area;
                    let w = ab.perp_dot(offset) / area;
                    let u = 1.0 - v - w;
                    let destination = &mut raster[y * WIDTH + x];
                    if destination.is_none() && u.min(v).min(w) >= -1e-5 {
                        let position = p * u + q * v + r * w;
                        *destination = Some(Sample {
                            triangle: slot,
                            weights: Vec3::new(u, v, w),
                            white: rim.white_amount(position),
                            contour_distance: rim.contour_distance(position),
                            contour_feather,
                        });
                    }
                }
            }
        }
        ensure!(
            raster.iter().any(Option::is_some),
            "empty eye rim tint tile"
        );
        let samples = raster
            .iter()
            .enumerate()
            .filter_map(|(index, sample)| {
                // Filter gutters carry the closest actual skin sample. No
                // makeup mask is evaluated outside the authored triangles.
                let sample = sample.or_else(|| nearest_sample(&raster, index))?;
                Some((index, sample))
            })
            .collect();
        let shade_uvs = Vec::with_capacity(rim.triangles.len());
        Ok(Self {
            triangles: rim.triangles,
            origin,
            scale,
            samples,
            shade_uvs,
        })
    }
}

fn nearest_sample(raster: &[Option<Sample>], index: usize) -> Option<Sample> {
    let x = index % WIDTH;
    let y = index / WIDTH;
    let xs = x.saturating_sub(PADDING)..=(x + PADDING).min(WIDTH - 1);
    let ys = y.saturating_sub(PADDING)..=(y + PADDING).min(TILE_HEIGHT - 1);
    ys.flat_map(|v| xs.clone().map(move |u| (u, v)))
        .filter_map(|(u, v)| {
            let distance = u.abs_diff(x).pow(2) + v.abs_diff(y).pow(2);
            raster[v * WIDTH + u].map(|sample| (distance, sample))
        })
        .min_by_key(|&(distance, _)| distance)
        .map(|(_, sample)| sample)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        HUMANOID_GLB,
        mesh::{AUTHORED_FACE_TRIANGLES, AUTHORED_FACE_VERTICES, FACE_MATERIAL},
    };

    #[test]
    fn both_eye_rim_tiles_fade_and_keep_the_authored_triangle_order() {
        let face_vertices = 10..10 + AUTHORED_FACE_VERTICES;
        let face_triangles = 20..20 + AUTHORED_FACE_TRIANGLES;
        let mut tint =
            EyeRimTint::new(HUMANOID_GLB, face_vertices.clone(), face_triangles.clone()).unwrap();
        let asset = gltf::Gltf::from_slice(HUMANOID_GLB).unwrap();
        let face = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(FACE_MATERIAL))
            .unwrap();
        let face_indices = face
            .reader(|_| asset.blob.as_deref())
            .read_indices()
            .unwrap()
            .into_u32()
            .map(|index| index + face_vertices.start as u32);
        let mut authored = vec![42; (face_triangles.end + 1) * 3];
        authored[face_triangles.start * 3..face_triangles.end * 3]
            .iter_mut()
            .zip(face_indices)
            .for_each(|(destination, index)| *destination = index);
        let mut remapped = authored.clone();
        let base = face_vertices.end as u32;
        tint.remap_indices(&mut remapped, base);
        let appended: Vec<_> = tint.vertices().map(|(source, _)| source as u32).collect();
        let mut count = 0;
        for (index, (authored, remapped)) in authored
            .as_chunks::<3>()
            .0
            .iter()
            .zip(remapped.as_chunks::<3>().0)
            .enumerate()
        {
            if authored == remapped {
                continue;
            }
            assert!(face_triangles.contains(&index));
            assert_eq!(
                remapped.map(|index| appended[(index - base) as usize]),
                *authored
            );
            count += 3;
        }
        assert_eq!(count, tint.vertex_count());

        let [width, height] = [WIDTH + 2, HEIGHT + 2];
        let outside = [7, 11, 13, 17];
        let [r, g, b] = SKIN_SRGB;
        let skin = [r, g, b, 179];
        let white = [r, g, b].map(|channel| {
            (f32::from(channel) + (255.0 - f32::from(channel)) * 0.87).round() as u8
        });
        let white = [white[0], white[1], white[2], skin[3]];
        let mut atlas = vec![outside; width * height];
        atlas[0] = skin;
        let contour = InnerContour::new(1_000.0, 2.0);
        let write = |tint: &mut EyeRimTint, atlas: &mut [[u8; 4]], contour| {
            tint.write(
                atlas.as_flattened_mut(),
                [width, height],
                [1, 1],
                contour,
                |_| [0.0, 0.0],
            );
        };
        write(
            &mut tint,
            &mut atlas,
            InnerContour {
                strength: 0.0,
                ..contour
            },
        );

        for top in [1, TILE_HEIGHT + 1] {
            let tile: Vec<_> = (top..top + TILE_HEIGHT)
                .flat_map(|y| &atlas[y * width + 1..y * width + 1 + WIDTH])
                .collect();
            assert!(tile.contains(&&skin));
            assert!(tile.contains(&&white));
            assert!(tile.iter().any(|&&pixel| {
                pixel[3] == skin[3] && pixel[1] > skin[1] && pixel[1] < white[1]
            }));
        }
        for (y, row) in atlas.chunks_exact(width).enumerate() {
            for (x, pixel) in row.iter().enumerate() {
                if (y == 0 || y == height - 1 || x == 0 || x == width - 1) && (x, y) != (0, 0) {
                    assert_eq!(*pixel, outside);
                }
            }
        }
        let previous = atlas.clone();
        write(&mut tint, &mut atlas, contour);
        assert!(
            atlas
                .iter()
                .zip(&previous)
                .any(|(new, old)| new[1] < old[1])
        );
        assert!(
            atlas
                .iter()
                .zip(&previous)
                .all(|(new, old)| new[3] == old[3])
        );
        let far = InnerContour::new(2_000.0, 0.0);
        let near = InnerContour::new(2_000.0, 2.0);
        assert!(((near.width - far.width) * 2_000.0 - 2.0).abs() < 1e-6);
        assert!((near.strength / far.strength - 0.9).abs() < 1e-6);
    }
}
