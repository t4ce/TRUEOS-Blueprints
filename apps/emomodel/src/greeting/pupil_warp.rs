use anyhow::{Context, Result, ensure};
use glam::Vec2;
use serde::Deserialize;

const SHAPES: &str = include_str!("../../assets/eye-pupil-shapes.js");
const STYLE_NAMES: [&str; 3] = ["Amethyst", "Nebula", "Doll"];
const SUPPORT: Vec2 = Vec2::new(156.0, 176.0);
const MAX_CENTER_SHIFT: f32 = 10.0;
const MIN_SEED_SCALE: f32 = 0.75;
const MAX_SEED_TO_SUPPORT: f32 = 0.7;

#[derive(Deserialize)]
struct Shape {
    style: String,
    source: [f32; 4],
    center: [f32; 2],
    seeds: [[f32; 2]; 3],
}

pub(super) struct PupilProfile {
    source_center: Vec2,
    center: Vec2,
    source_radii: Vec2,
    seeds: [Vec2; 3],
    support: Vec2,
}

impl PupilProfile {
    pub(super) fn load(cell: usize, scale: f32, margin: f32) -> Result<Self> {
        // The offline editor reads and exports the same JSON with a JS assignment.
        let json = SHAPES
            .trim()
            .strip_prefix("const PUPIL_SHAPES = ")
            .and_then(|text| text.strip_suffix(';'))
            .context("invalid pupil shape file wrapper")?;
        let shapes: [Shape; STYLE_NAMES.len()] =
            serde_json::from_str(json).context("read the Lily pupil shapes")?;
        let shape = &shapes[cell];
        let [x, y, rx, ry] = shape.source;
        let source_center = Vec2::new(x, y);
        let center = Vec2::from_array(shape.center);
        let source_radii = Vec2::new(rx, ry);
        let seeds = shape.seeds.map(Vec2::from_array);
        let center_limit = Vec2::splat(MAX_CENTER_SHIFT);
        ensure!(
            shape.style == STYLE_NAMES[cell]
                && source_radii.cmpgt(Vec2::ZERO).all()
                && source_radii.cmple(SUPPORT * 0.5).all()
                && source_center.cmpge(SUPPORT + center_limit).all()
                && source_center
                    .cmple(Vec2::splat(512.0) - SUPPORT - center_limit)
                    .all()
                && (center - source_center).abs().cmple(center_limit).all()
                && seeds.iter().all(|&radii| {
                    radii.cmpge(source_radii * MIN_SEED_SCALE).all()
                        && radii.cmple(SUPPORT * MAX_SEED_TO_SUPPORT).all()
                }),
            "pupil shape for {} exceeds the safe warp bounds",
            shape.style,
        );
        Ok(Self {
            source_center: scale * source_center + Vec2::splat(margin),
            center: scale * center + Vec2::splat(margin),
            source_radii: scale * source_radii,
            seeds: seeds.map(|radii| scale * radii),
            support: scale * SUPPORT,
        })
    }

    pub(super) fn warp(&self, amount: f32) -> PupilWarp {
        let progress = 2.0 * amount.clamp(0.0, 1.0);
        let first = (progress as usize).min(1);
        let radii = self.seeds[first].lerp(self.seeds[first + 1], progress - first as f32);
        PupilWarp {
            center: self.center,
            center_shift: self.source_center - self.center,
            inv_source_radii: self.source_radii.recip(),
            inv_target_radii: radii.recip(),
            inv_support: self.support.recip(),
            identity: radii == self.source_radii && self.center == self.source_center,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PupilWarp {
    center: Vec2,
    center_shift: Vec2,
    inv_source_radii: Vec2,
    inv_target_radii: Vec2,
    inv_support: Vec2,
    identity: bool,
}

impl PupilWarp {
    pub(super) fn is_identity(self) -> bool {
        self.identity
    }

    pub(super) fn outline(self) -> (Vec2, Vec2) {
        (self.center, self.inv_target_radii.recip())
    }

    pub(super) fn sample(self, pixel: Vec2) -> Vec2 {
        if self.identity {
            return pixel;
        }
        let offset = pixel - self.center;
        let squared = (offset * self.inv_support).length_squared();
        if squared >= 1.0 {
            return pixel;
        }
        if squared == 0.0 {
            return self.center + self.center_shift;
        }
        let radius = squared.sqrt();
        let ray = offset / radius;
        let source = (ray * self.inv_source_radii).length().recip();
        let target = (ray * self.inv_target_radii).length().recip();
        let slope = source / target;
        if radius <= target {
            return self.center + slope * offset + self.center_shift;
        }
        // Match the inner slope at the pupil, and the original iris at the
        // edge of the warp. Both joins preserve the artwork's gradient.
        let span = 1.0 - target;
        let t = (radius - target) / span;
        let delta = 1.0 - source;
        let m0 = slope * span;
        let m1 = span;
        let sample =
            source + t * (m0 + t * (3.0 * delta - 2.0 * m0 - m1 + t * (m0 + m1 - 2.0 * delta)));
        let shift = 1.0 - t * t * (3.0 - 2.0 * t);
        self.center + ray * sample + self.center_shift * shift
    }

    pub(super) fn rasterize(self, source: &[u8], output: &mut Vec<u8>, size: usize) {
        output.clear();
        output.extend_from_slice(source);
        let support = self.inv_support.recip();
        let [left, top] = (self.center - support).as_uvec2().to_array();
        let [right, bottom] = (self.center + support).ceil().as_uvec2().to_array();
        for y in top..bottom {
            for x in left..right {
                let center = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                let point = self.sample(center);
                if point == center {
                    continue;
                }
                let sample = point - Vec2::splat(0.5);
                let [sx, sy] = sample.as_uvec2().to_array();
                let fraction = sample.fract();
                let upper = (sy as usize * size + sx as usize) * 4;
                let lower = upper + size * 4;
                let target = (y as usize * size + x as usize) * 4;
                for channel in 0..3 {
                    let row = |start: usize| {
                        let a = f32::from(source[start + channel]);
                        let b = f32::from(source[start + 4 + channel]);
                        a + (b - a) * fraction.x
                    };
                    let a = row(upper);
                    let b = row(lower);
                    output[target + channel] = (a + (b - a) * fraction.y).round() as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_neutral_and_outer_iris_sample_the_original_art() {
        for cell in 0..STYLE_NAMES.len() {
            let profile = PupilProfile::load(cell, 96.0 / 512.0, 16.0).unwrap();
            let wide = profile.warp(1.0);
            assert_eq!(wide.sample(profile.center), profile.source_center);
            for offset in [Vec2::X, Vec2::Y, Vec2::ONE, -Vec2::ONE] {
                let inner = profile.center + offset;
                let outer = profile.center + profile.support * offset * 1.01;
                assert_eq!(profile.warp(0.0).sample(inner), inner);
                assert_eq!(wide.sample(outer), outer);
                assert!(
                    wide.sample(inner).distance(profile.center) < inner.distance(profile.center)
                );
            }
        }
    }

    #[test]
    fn seeded_ellipses_map_to_the_pupil_without_folding_the_iris() {
        for cell in 0..STYLE_NAMES.len() {
            let profile = PupilProfile::load(cell, 1.0, 0.0).unwrap();
            for (index, radii) in profile.seeds.into_iter().enumerate() {
                let warp = profile.warp(index as f32 * 0.5);
                for step in 0..64 {
                    let angle = std::f32::consts::TAU * step as f32 / 64.0;
                    let direction = Vec2::from_angle(angle);
                    let rim = profile.center + direction * radii;
                    let source = (warp.sample(rim) - profile.source_center) / profile.source_radii;
                    assert!((source.length() - 1.0).abs() < 1e-5);
                    let mut previous = 0.0;
                    for step in 1..=64 {
                        let point =
                            profile.center + direction * profile.support * (step as f32 / 64.0);
                        let distance = warp.sample(point).distance(profile.source_center);
                        assert!(distance > previous);
                        previous = distance;
                    }
                }
            }
        }
    }

    #[test]
    fn raster_warp_keeps_color_gradients_and_the_unwarped_tile_edges() {
        let size = 128;
        let rgba: Vec<_> = (0..size)
            .flat_map(|y| (0..size).flat_map(move |x| [x as u8, y as u8, (x + y) as u8, 255]))
            .collect();
        let mut output = Vec::new();
        for cell in 0..STYLE_NAMES.len() {
            let profile = PupilProfile::load(cell, 96.0 / 512.0, 16.0).unwrap();
            let warp = profile.warp(1.0);
            warp.rasterize(&rgba, &mut output, size);
            for y in 0..size {
                for x in 0..size {
                    let at = (y * size + x) * 4;
                    let pixel = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                    let sample = warp.sample(pixel);
                    if sample == pixel {
                        assert_eq!(output[at..at + 4], rgba[at..at + 4]);
                    } else {
                        let sample = sample - Vec2::splat(0.5);
                        assert!((f32::from(output[at]) - sample.x).abs() <= 0.501);
                        assert!((f32::from(output[at + 1]) - sample.y).abs() <= 0.501);
                        assert_eq!(output[at + 3], 255);
                    }
                }
            }
            assert_ne!(output, rgba);
        }
    }
}
