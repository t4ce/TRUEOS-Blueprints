use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};
use trueos::vmedia::{self, ImageFormat};

use super::{
    eye_motion::{ANCHORS, EyePose},
    gpu_error,
    sky_light::{Key, SkyLight, encode_rgb, linear_rgb},
};
use crate::{EyeStyle, light::AMBIENT};

const PNG: &[u8] = include_bytes!("../../assets/lily-eyes.png");
const SOURCE_SIZE: usize = 512;
const STYLES: usize = 3;
pub(super) const SIZE: usize = 128;
const EYELID_SHADOW: &[u8; SIZE] = include_bytes!("../../assets/eyelid-shadow.r8");
const IRIS_SIZE: usize = 96;
const WHITE_MARGIN: usize = (SIZE - IRIS_SIZE) / 2;
const RIM: u32 = 48;
const RIM_ALPHA: u8 = 160;
const PUPIL_RIM: u32 = 24;
const WHITE_DEPTH: f32 = -0.003_5;
const IRIS_DEPTH: f32 = 0.000_35;
const PUPIL_DEPTH: f32 = 0.000_425;
const WHITE_CORNERS: [Vec2; 4] = [
    Vec2::new(-1.76, -1.40),
    Vec2::new(1.76, -1.40),
    Vec2::new(1.76, 1.40),
    Vec2::new(-1.76, 1.40),
];
// Sample between two identical columns in the eye tile's unused left margin.
const WHITE_UVS: [[f32; 2]; 4] = [
    [1.0, 0.5],
    [1.0, 0.5],
    [1.0, SIZE as f32 - 0.5],
    [1.0, SIZE as f32 - 0.5],
];
const KEY_STEPS: f32 = 64.0;
const IRIS_VERTEX_COUNT: u32 = 2 * (1 + RIM);
pub(super) const VERTEX_COUNT: u32 = IRIS_VERTEX_COUNT + 2 * WHITE_CORNERS.len() as u32;
pub(super) const INDEX_COUNT: usize = (2 * RIM as usize + 4) * 3;
pub(super) const PUPIL_VERTEX_COUNT: u32 = 2 * (1 + PUPIL_RIM);
pub(super) const PUPIL_INDEX_COUNT: usize = 2 * PUPIL_RIM as usize * 3;

// Pupil center and radii in each source atlas cell, in EyeStyle order.
const PUPILS: [([f32; 2], [f32; 2]); STYLES] = [
    ([255.5, 246.0], [40.0, 63.0]),
    ([257.5, 242.5], [58.0, 75.0]),
    ([256.0, 233.5], [16.0, 58.0]),
];

pub(super) struct EyeSprite {
    rgba: Vec<u8>,
    lit_rgba: Vec<u8>,
    baked_light: Option<(Key, u8)>,
    center: Vec2,
    half_extent: Vec2,
    rim: [Vec2; RIM as usize],
    pupil_center: Vec2,
    pupil_rim: [Vec2; PUPIL_RIM as usize],
}

struct EyePlane {
    center: Vec3,
    right: Vec3,
    down: Vec3,
    front: Vec3,
}

impl EyePlane {
    fn project(&self, offset: Vec2, depth: f32) -> Vec3 {
        self.center + self.right * offset.x + self.down * offset.y + self.front * depth
    }
}

impl EyeSprite {
    pub(super) async fn load(style: EyeStyle) -> Result<Self> {
        let image = vmedia::decode(ImageFormat::Png, PNG)
            .await
            .map_err(gpu_error)
            .context("decode the Lily eye atlas")?;
        let stride = SOURCE_SIZE * STYLES * 4;
        ensure!(
            image.info.width as usize == SOURCE_SIZE * STYLES
                && image.info.height as usize == SOURCE_SIZE
                && image.info.stride_bytes as usize == stride
                && image.rgba.len() == stride * SOURCE_SIZE,
            "unexpected Lily eye atlas extent"
        );
        Self::prepare(&image.rgba, style as usize, stride)
    }

    fn prepare(source: &[u8], cell: usize, stride: usize) -> Result<Self> {
        let mut rgba = [255, 255, 255, 0].repeat(SIZE * SIZE);
        let mut low = Vec2::splat(SIZE as f32);
        let mut high = Vec2::ZERO;
        for y in 0..IRIS_SIZE {
            let first_row = y * SOURCE_SIZE / IRIS_SIZE;
            let last_row = (y + 1) * SOURCE_SIZE / IRIS_SIZE;
            for x in 0..IRIS_SIZE {
                let first_column = x * SOURCE_SIZE / IRIS_SIZE + cell * SOURCE_SIZE;
                let last_column = (x + 1) * SOURCE_SIZE / IRIS_SIZE + cell * SOURCE_SIZE;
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
                if coverage >= RIM_ALPHA {
                    let point = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                    low = low.min(point);
                    high = high.max(point);
                }
                let opaque = samples * 255;
                let white = (opaque - alpha) * 255;
                let rgb = color.map(|sum| ((sum + white + opaque / 2) / opaque) as u8);
                let pixel = (y * SIZE + x) * 4;
                rgba[pixel..pixel + 3].copy_from_slice(&rgb);
                rgba[pixel + 3] = coverage;
            }
        }
        let center = (low + high) * 0.5;
        let half_extent = (high - low) * 0.5;
        let opaque = |point: Vec2| {
            let [x, y] = point.to_array();
            (0.0..SIZE as f32).contains(&x)
                && (0.0..SIZE as f32).contains(&y)
                && rgba[(y as usize * SIZE + x as usize) * 4 + 3] >= RIM_ALPHA
        };
        ensure!(
            half_extent.min_element() > 0.0 && opaque(center),
            "Lily eye sprite has no opaque center"
        );
        // The opaque draw uses the fan outline to clip the moving artwork.
        let rim = std::array::from_fn(|i| {
            let angle = std::f32::consts::TAU * i as f32 / RIM as f32;
            let direction = Vec2::from_angle(angle) * half_extent;
            let mut inside = 0.0;
            let mut outside = 1.5;
            for _ in 0..8 {
                let distance = (inside + outside) * 0.5;
                if opaque(center + direction * distance) {
                    inside = distance;
                } else {
                    outside = distance;
                }
            }
            center + direction * inside
        });
        for alpha in rgba[3..].iter_mut().step_by(4) {
            *alpha = 255;
        }
        for (row, &shade) in rgba.chunks_exact_mut(SIZE * 4).zip(EYELID_SHADOW) {
            row[..8].copy_from_slice(&[shade, shade, shade, 255, shade, shade, shade, 255]);
        }
        let pixel_scale = IRIS_SIZE as f32 / SOURCE_SIZE as f32;
        let (pupil_center, pupil_radii) = PUPILS[cell];
        let pupil_center =
            Vec2::from_array(pupil_center) * pixel_scale + Vec2::splat(WHITE_MARGIN as f32);
        let pupil_radii = Vec2::from_array(pupil_radii) * pixel_scale;
        let pupil_rim = std::array::from_fn(|i| {
            let angle = std::f32::consts::TAU * i as f32 / PUPIL_RIM as f32;
            Vec2::from_angle(angle) * pupil_radii
        });
        Ok(Self {
            rgba,
            lit_rgba: Vec::new(),
            baked_light: None,
            center,
            half_extent,
            rim,
            pupil_center,
            pupil_rim,
        })
    }

    pub(super) fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    pub(super) fn lit_rgba(&mut self, positions: &[[f32; 3]], sky: &SkyLight) -> &[u8] {
        // The iris artwork and white backing share the tile. Light both from
        // the head-mounted eye planes so gaze changes don't pulse the whites.
        let normal = self
            .planes(positions, EyePose::NEUTRAL)
            .map(|eye| eye.front)
            .sum::<Vec3>()
            .normalize_or_zero();
        let direct = (normal.dot(sky.key_direction()).clamp(0.0, 1.0) * KEY_STEPS).round() as u8;
        let light = (sky.key, direct);
        if self.baked_light != Some(light) {
            let energy = AMBIENT + (1.0 - AMBIENT) * f32::from(direct) / KEY_STEPS;
            let tint = sky.key_light(Vec3::ONE, Vec3::splat(energy), AMBIENT);
            let colors: [[u8; 3]; 256] =
                std::array::from_fn(|level| encode_rgb(tint * linear_rgb([level as u8; 3]).x));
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
        }
        &self.lit_rgba
    }

    pub(super) fn indices(base: u32) -> impl Iterator<Item = [u32; 3]> {
        let a = base + IRIS_VERTEX_COUNT;
        fan_indices(base, RIM).chain([
            [a, a + 2, a + 1],
            [a, a + 3, a + 2],
            [a + 4, a + 5, a + 6],
            [a + 4, a + 6, a + 7],
        ])
    }

    pub(super) fn pupil_indices(base: u32) -> impl Iterator<Item = [u32; 3]> {
        fan_indices(base, PUPIL_RIM)
    }

    pub(super) fn vertices<'a>(
        &'a self,
        positions: &'a [[f32; 3]],
        pose: EyePose,
    ) -> impl Iterator<Item = (Vec3, [f32; 2])> + 'a {
        let iris = self.planes(positions, pose).flat_map(move |eye| {
            std::iter::once(self.center)
                .chain(self.rim)
                .map(move |pixel| {
                    let offset = (pixel - self.center) / self.half_extent;
                    (eye.project(offset, IRIS_DEPTH), pixel.to_array())
                })
        });
        // Keep the whites mounted to the head so the moving iris can uncover
        // either corner of the eye opening. Use the same blink as the iris.
        let white_pose = EyePose {
            blink: pose.blink,
            ..EyePose::NEUTRAL
        };
        let white = self.planes(positions, white_pose).flat_map(move |eye| {
            let scale = Vec2::new(self.half_extent.y / self.half_extent.x, 1.0);
            WHITE_CORNERS
                .into_iter()
                .zip(WHITE_UVS)
                .map(move |(corner, uv)| (eye.project(corner * scale, WHITE_DEPTH), uv))
        });
        iris.chain(white)
    }

    pub(super) fn pupil_vertices<'a>(
        &'a self,
        positions: &'a [[f32; 3]],
        area: f32,
        pose: EyePose,
    ) -> impl Iterator<Item = Vec3> + 'a {
        let scale = area.clamp(1.0, 4.0).sqrt();
        self.planes(positions, pose).flat_map(move |eye| {
            std::iter::once(Vec2::ZERO)
                .chain(self.pupil_rim)
                .map(move |radial| {
                    let pixel = self.pupil_center + radial * scale;
                    let offset = (pixel - self.center) / self.half_extent;
                    eye.project(offset, PUPIL_DEPTH)
                })
        })
    }

    fn planes<'a>(
        &'a self,
        positions: &'a [[f32; 3]],
        pose: EyePose,
    ) -> impl Iterator<Item = EyePlane> + 'a {
        ANCHORS.into_iter().enumerate().map(move |(eye, anchors)| {
            let [center, left, right, top, bottom] =
                anchors.map(|index| Vec3::from_array(positions[index]));
            let down = (bottom - top) * 0.5;
            let right = (right - left) * (0.5 * self.half_extent.x / self.half_extent.y);
            let front = down.cross(right).normalize_or_zero();
            // Keep the fixed fan layout. At closure, degenerate the iris and
            // pupil so the forward depth bias cannot leak through the seam.
            let open = if pose.blink < 0.98 { 1.0 } else { 0.0 };
            let mirror = if eye == 0 { 1.0 } else { -1.0 };
            EyePlane {
                center: center + pose.offsets[eye],
                right: right * (mirror * open),
                down: down * open,
                front,
            }
        })
    }
}

fn fan_indices(base: u32, rim: u32) -> impl Iterator<Item = [u32; 3]> {
    (0..2).flat_map(move |eye| {
        let center = base + eye * (1 + rim);
        (0..rim).map(move |i| {
            let a = center + 1 + i;
            let b = center + 1 + (i + 1) % rim;
            if eye == 0 {
                [center, b, a]
            } else {
                [center, a, b]
            }
        })
    })
}
