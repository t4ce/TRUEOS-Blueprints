#[cfg(target_os = "trueos")]
use anyhow::Context;
use anyhow::{Result, ensure};
use glam::{Mat2, Mat4, Vec2, Vec3};
#[cfg(target_os = "trueos")]
use trueos::vmedia::{self, ImageFormat};

pub(super) use super::eye_cast::SIZE;
#[cfg(target_os = "trueos")]
use super::gpu_error;
use super::{
    eye_cast::CastTile,
    eye_motion::{ANCHORS, EyePose},
    eye_surface::{self, EyeSurface},
    pupil_warp::{PupilProfile, PupilWarp},
    sky_light::{Key, SkyLight, encode_rgb, linear_rgb},
};
#[cfg(target_os = "trueos")]
use crate::EyeStyle;
use crate::light::AMBIENT;

const PNG: &[u8] = include_bytes!("../../assets/lily-eyes-clean.png");
const PUPIL_PROFILE_SIZE: usize = 512;
const STYLES: usize = 3;
const IRIS_SIZE: usize = 96;
const WHITE_MARGIN: usize = (SIZE - IRIS_SIZE) / 2;
const RIM_ALPHA: u8 = 160;
const BLINK_RECESS: f32 = 0.001_4;
const KEY_STEPS: f32 = 64.0;
pub(super) const VERTEX_COUNT: u32 = 2 * eye_surface::VERTEX_COUNT as u32;
pub(super) const INDEX_COUNT: usize = 2 * eye_surface::INDEX_COUNT;

pub(super) struct EyeSprite {
    rgba: Vec<u8>,
    lit_rgba: Vec<u8>,
    warped_rgba: Vec<u8>,
    baked_light: Option<(Key, u8)>,
    baked_expansion: Option<f32>,
    baked_gaze: [Option<Vec2>; 2],
    surfaces: [EyeSurface; 2],
    mappings: [EyeMapping; 2],
    surface_pixels: [Vec<[f32; 2]>; 2],
    cast: [CastTile; 2],
    cast_rgba: [Vec<[u8; 4]>; 2],
    linear_source: Vec<Vec3>,
    linear_levels: [f32; 256],
    pupil: PupilProfile,
}

struct EyeMapping {
    origin: Vec2,
    to_pixels: Mat2,
    front: Vec3,
}

impl EyeMapping {
    fn new(
        [center, left, right, top, bottom]: [Vec3; 5],
        mirror: f32,
        half_height: f32,
    ) -> Result<Self> {
        let across = (right - left) * 0.5;
        let down = (bottom - top) * 0.5;
        let from_pixels =
            Mat2::from_cols(across.truncate() * mirror, down.truncate()) / half_height;
        let front = down.cross(across).normalize_or_zero();
        ensure!(
            from_pixels.is_finite() && from_pixels.determinant() != 0.0,
            "invalid iris registration"
        );
        Ok(Self {
            origin: center.truncate(),
            to_pixels: from_pixels.inverse(),
            front,
        })
    }
}

impl EyeSprite {
    #[cfg(target_os = "trueos")]
    pub(super) async fn load(style: EyeStyle, face: impl Iterator<Item = Vec3>) -> Result<Self> {
        let image = vmedia::decode(ImageFormat::Png, PNG)
            .await
            .map_err(gpu_error)
            .context("decode the Lily eye atlas")?;
        let cell_size = image.info.height as usize;
        ensure!(
            image.info.width as usize == cell_size * STYLES,
            "unexpected Lily eye atlas extent"
        );
        Self::prepare(
            &image.rgba,
            style as usize,
            cell_size,
            image.info.stride_bytes as usize,
            &face.collect::<Vec<_>>(),
        )
    }

    fn prepare(
        source: &[u8],
        cell: usize,
        cell_size: usize,
        stride: usize,
        face: &[Vec3],
    ) -> Result<Self> {
        ensure!(
            cell < STYLES
                && cell_size >= IRIS_SIZE
                && stride == cell_size * STYLES * 4
                && source.len() == stride * cell_size,
            "unexpected Lily eye atlas layout"
        );
        let mut rgba = [255, 255, 255, 255].repeat(SIZE * SIZE);
        let mut low = Vec2::splat(SIZE as f32);
        let mut high = Vec2::ZERO;
        for y in 0..IRIS_SIZE {
            let first_row = y * cell_size / IRIS_SIZE;
            let last_row = (y + 1) * cell_size / IRIS_SIZE;
            for x in 0..IRIS_SIZE {
                let first_column = x * cell_size / IRIS_SIZE + cell * cell_size;
                let last_column = (x + 1) * cell_size / IRIS_SIZE + cell * cell_size;
                let mut alpha = 0_u32;
                let mut color = [0_u32; 3];
                for row in first_row..last_row {
                    let start = row * stride + first_column * 4;
                    let end = row * stride + last_column * 4;
                    for pixel in source[start..end].chunks_exact(4) {
                        let a = u32::from(pixel[3]);
                        alpha += a;
                        for (channel, sum) in color.iter_mut().enumerate() {
                            *sum += u32::from(pixel[channel]) * a;
                        }
                    }
                }
                let samples = ((last_row - first_row) * (last_column - first_column)) as u32;
                let [x, y] = [x + WHITE_MARGIN, y + WHITE_MARGIN];
                let coverage = (alpha / samples) as u8;
                let point = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                if coverage >= RIM_ALPHA {
                    low = low.min(point);
                    high = high.max(point);
                }
                let opaque = samples * 255;
                let white = (opaque - alpha) * 255;
                let rgb = color.map(|sum| ((sum + white + opaque / 2) / opaque) as u8);
                let pixel = (y * SIZE + x) * 4;
                rgba[pixel..pixel + 3].copy_from_slice(&rgb);
            }
        }
        let iris_center = (low + high) * 0.5;
        let half_extent = (high - low) * 0.5;
        ensure!(
            half_extent.min_element() > 0.0
                && ANCHORS
                    .into_iter()
                    .flatten()
                    .all(|index| index < face.len()),
            "missing iris coverage or eye registration anchors"
        );
        let mappings = [
            EyeMapping::new(ANCHORS[0].map(|index| face[index]), 1.0, half_extent.y)?,
            EyeMapping::new(ANCHORS[1].map(|index| face[index]), -1.0, half_extent.y)?,
        ];
        let surfaces = EyeSurface::load()?;
        let cast = std::array::from_fn(|eye| {
            let mapping = &mappings[eye];
            CastTile::new(
                eye,
                surfaces[eye].positions(),
                mapping.origin,
                mapping.to_pixels,
                iris_center,
            )
        });
        let surface_pixels = std::array::from_fn(|eye| {
            let mapping = &mappings[eye];
            surfaces[eye]
                .positions()
                .iter()
                .map(|&point| {
                    let pixel =
                        iris_center + mapping.to_pixels * (point.truncate() - mapping.origin);
                    cast[eye].tile_pixel(pixel)
                })
                .collect()
        });
        let pupil = PupilProfile::load(
            cell,
            IRIS_SIZE as f32 / PUPIL_PROFILE_SIZE as f32,
            WHITE_MARGIN as f32,
        )?;
        Ok(Self {
            rgba,
            lit_rgba: Vec::new(),
            warped_rgba: Vec::new(),
            baked_light: None,
            baked_expansion: None,
            baked_gaze: [None; 2],
            surfaces,
            mappings,
            surface_pixels,
            cast,
            cast_rgba: std::array::from_fn(|_| vec![[0; 4]; SIZE * SIZE]),
            linear_source: Vec::with_capacity(SIZE * SIZE),
            linear_levels: std::array::from_fn(|level| linear_rgb([level as u8; 3]).x),
            pupil,
        })
    }

    pub(super) fn live_tiles(
        &mut self,
        head: Mat4,
        eyes: EyePose,
        sky: &SkyLight,
        expansion: f32,
    ) -> [&[u8]; 2] {
        // Light the tile from the head so gaze changes don't pulse the whites.
        let normal = head
            .transform_vector3(self.mappings[0].front + self.mappings[1].front)
            .normalize_or_zero();
        let direct = (normal.dot(sky.key_direction()).clamp(0.0, 1.0) * KEY_STEPS).round() as u8;
        let light = (sky.key, direct);
        if self.baked_light != Some(light) {
            let energy = AMBIENT + (1.0 - AMBIENT) * f32::from(direct) / KEY_STEPS;
            let tint = sky.key_light(Vec3::ONE, Vec3::splat(energy), AMBIENT);
            let colors = self.linear_levels.map(|linear| encode_rgb(tint * linear));
            self.lit_rgba.resize(self.rgba.len(), 0);
            for (&[r, g, b, a], out) in self
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(self.lit_rgba.as_chunks_mut::<4>().0)
            {
                *out = [
                    colors[r as usize][0],
                    colors[g as usize][1],
                    colors[b as usize][2],
                    a,
                ];
            }
            self.baked_light = Some(light);
            self.baked_expansion = None;
        }
        let pupil = self.pupil.warp(expansion);
        if self.baked_expansion != Some(expansion) {
            self.prepare_cast_source(pupil, true);
            self.baked_expansion = Some(expansion);
            self.baked_gaze = [None; 2];
        }
        let to_bind = head.inverse();
        for (eye, offset) in eyes.offsets.into_iter().enumerate() {
            let pixels =
                self.mappings[eye].to_pixels * to_bind.transform_vector3(offset).truncate();
            // Sub-texel quantization keeps tiny gaze changes from rewriting the atlas.
            let gaze = (pixels * 16.0).round() / 16.0;
            if self.baked_gaze[eye] != Some(gaze) {
                self.cast[eye].compose(
                    &self.linear_source,
                    gaze,
                    pupil,
                    expansion,
                    &self.linear_levels,
                    &mut self.cast_rgba[eye],
                );
                self.baked_gaze[eye] = Some(gaze);
            }
        }
        self.cast_rgba
            .each_ref()
            .map(|pixels| pixels.as_flattened())
    }

    pub(super) fn retained_tiles(&mut self, expansion: f32) -> [&[u8]; 2] {
        let pupil = self.pupil.warp(expansion);
        self.prepare_cast_source(pupil, false);
        self.baked_expansion = None;
        for (cast, output) in self.cast.iter().zip(&mut self.cast_rgba) {
            cast.compose(
                &self.linear_source,
                Vec2::ZERO,
                pupil,
                expansion,
                &self.linear_levels,
                output,
            );
        }
        self.cast_rgba
            .each_ref()
            .map(|pixels| pixels.as_flattened())
    }

    fn prepare_cast_source(&mut self, warp: PupilWarp, lit: bool) {
        let source = if lit { &self.lit_rgba } else { &self.rgba };
        let source = if warp.is_identity() {
            source
        } else {
            warp.rasterize(source, &mut self.warped_rgba, SIZE);
            &self.warped_rgba
        };
        self.linear_source.clear();
        self.linear_source
            .extend(source.as_chunks::<4>().0.iter().map(|&[r, g, b, _]| {
                let value = |byte: u8| self.linear_levels[usize::from(byte)];
                Vec3::new(value(r), value(g), value(b))
            }));
    }

    pub(super) fn indices(&self, base: u32) -> impl Iterator<Item = [u32; 3]> + '_ {
        self.surfaces
            .iter()
            .enumerate()
            .flat_map(move |(eye, surface)| {
                let first = base + eye as u32 * eye_surface::VERTEX_COUNT as u32;
                surface
                    .triangles()
                    .iter()
                    .map(move |triangle| triangle.map(|index| first + u32::from(index)))
            })
    }

    pub(super) fn posed(&self, head: Mat4, pose: EyePose) -> PosedEyes<'_> {
        let head = if pose.blink >= 0.98 {
            head * Mat4::from_scale(Vec3::ZERO)
        } else {
            // The authored surface fits the open lids. During the blink, the
            // eyelid morph passes through its front, so recess it in depth only.
            // The authored closed shape stops at the original 51 ms pose.
            let t = 51.0_f32 / 70.0;
            let shape = pose.blink * t * t * (3.0 - 2.0 * t);
            let recess = BLINK_RECESS * 4.0 * shape * (1.0 - shape);
            head * Mat4::from_translation(Vec3::Z * recess)
        };
        PosedEyes { sprite: self, head }
    }
}

pub(super) struct PosedEyes<'a> {
    sprite: &'a EyeSprite,
    head: Mat4,
}

impl PosedEyes<'_> {
    pub(super) fn vertices(&self) -> impl Iterator<Item = (Vec3, usize, [f32; 2])> + '_ {
        self.sprite
            .surfaces
            .iter()
            .enumerate()
            .flat_map(move |(eye, surface)| {
                surface
                    .positions()
                    .iter()
                    .zip(&self.sprite.surface_pixels[eye])
                    .map(move |(&point, &pixel)| (self.head.transform_point3(point), eye, pixel))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::{HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS};

    #[test]
    fn both_live_tiles_use_the_pose_without_sliding_the_surface_coordinates() {
        let rig = Animation::procedural(HUMANOID_GLB, &PREVIEW_MATERIALS).unwrap();
        let face: Vec<_> = rig.bind_positions(0).collect();
        let mut reader = png::Decoder::new(Cursor::new(PNG)).read_info().unwrap();
        let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
        let image = reader.next_frame(&mut rgba).unwrap();
        assert_eq!(image.color_type, png::ColorType::Rgba);
        let mut sprite =
            EyeSprite::prepare(&rgba, 0, image.height as usize, image.line_size, &face).unwrap();
        let sky = SkyLight::new(Vec3::NEG_Z, Default::default());
        let head = Mat4::IDENTITY;
        let neutral = EyePose::NEUTRAL;
        let gaze = EyePose {
            offsets: [Vec3::new(0.005, -0.003, 0.0), Vec3::ZERO],
            ..neutral
        };
        let before = sprite
            .live_tiles(head, neutral, &sky, 0.0)
            .map(<[u8]>::to_vec);
        let moved = sprite.live_tiles(head, gaze, &sky, 0.0);
        assert_ne!(before[0], moved[0]);
        assert_eq!(before[1], moved[1]);
        assert_eq!(&before[0][..4], &moved[0][..4]);
        assert!(
            sprite
                .posed(head, neutral)
                .vertices()
                .eq(sprite.posed(head, gaze).vertices())
        );
        let expanded = sprite.live_tiles(head, neutral, &sky, 1.0);
        assert_ne!(before[0], expanded[0]);
        assert_ne!(before[1], expanded[1]);
    }
}
