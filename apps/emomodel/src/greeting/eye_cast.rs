use glam::{Mat2, Vec2, Vec3};

use super::{
    pupil_warp::PupilWarp,
    sky_light::{encode_rgb, linear_rgb},
};

pub(super) const SIZE: usize = 128;
const EYE_UNIT: f32 = 0.014;
const LEFT_ANGLE: f32 = -1.0_f32.to_radians();
const OFFSET: f32 = -0.21;
const FEATHER: f32 = 0.55;
const STRENGTH: f32 = 0.76;
const TINT: [u8; 3] = [0x6c, 0x52, 0x7c];
// Authored on the viewer's right eye in iris-relative units.
const HIGHLIGHTS: [(Vec2, f32); 3] = [
    (Vec2::new(0.16, -0.20), 0.10),
    (Vec2::new(-0.19, 0.03), 0.08),
    (Vec2::new(0.02, 0.10), 0.055),
];
const MIN_HIGHLIGHT_SCALE: f32 = 0.8;
const MAX_HIGHLIGHT_SCALE: f32 = 1.375;
const MAX_HIGHLIGHT_TILT: f32 = 5.0_f32.to_radians();
const HIGHLIGHT_GAZE_RANGE: Vec2 = Vec2::new(0.42, 0.32);
const HIGHLIGHT_CENTER_LIMIT: f32 = 0.82;
const HIGHLIGHT_VERTICAL_LIMIT: f32 = 0.73;
const HIGHLIGHT_SLIDE: f32 = 0.16;

pub(super) struct CastTile {
    first: Vec2,
    step: Vec2,
    transmission: Vec<Vec3>,
    units_per_texel: Mat2,
    texels_per_unit: Mat2,
    highlight_extent: Vec2,
}

impl CastTile {
    pub(super) fn new(
        eye: usize,
        positions: &[Vec3],
        origin: Vec2,
        to_pixels: Mat2,
        iris_center: Vec2,
    ) -> Self {
        let pixel = |point: Vec3| iris_center + to_pixels * (point.truncate() - origin);
        let (first, last) = positions.iter().copied().map(pixel).fold(
            (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
            |(low, high), point| (low.min(point), high.max(point)),
        );
        let step = (last - first) / (SIZE - 1) as f32;
        let to_bind = to_pixels.inverse();
        let angle = if eye == 0 { LEFT_ANGLE } else { -LEFT_ANGLE };
        let (sin, cos) = angle.sin_cos();
        let direction = Vec2::new(sin, cos);
        let tint = linear_rgb(TINT);
        let transmission = (0..SIZE)
            .flat_map(|y| {
                (0..SIZE).map(move |x| {
                    let pixel = first + step * Vec2::new(x as f32, y as f32);
                    let eye_position = to_bind * (iris_center - pixel) / EYE_UNIT;
                    let at = (eye_position.dot(direction) - OFFSET) / FEATHER + 0.5;
                    let t = at.clamp(0.0, 1.0);
                    let shadow = STRENGTH * (1.0 - t * t * (3.0 - 2.0 * t));
                    Vec3::ONE.lerp(tint, shadow)
                })
            })
            .collect();
        let mirror = Mat2::from_diagonal(Vec2::new(if eye == 0 { -1.0 } else { 1.0 }, 1.0));
        let units_per_texel = (mirror * to_bind * Mat2::from_diagonal(step)) * (-1.0 / EYE_UNIT);
        let texels_per_unit = units_per_texel.inverse();
        let highlight_extent = texels_per_unit.transpose();
        Self {
            first,
            step,
            transmission,
            units_per_texel,
            texels_per_unit,
            highlight_extent: Vec2::new(
                highlight_extent.x_axis.length(),
                highlight_extent.y_axis.length(),
            ),
        }
    }

    pub(super) fn tile_pixel(&self, source_pixel: Vec2) -> [f32; 2] {
        ((source_pixel - self.first) / self.step + Vec2::splat(0.5))
            .clamp(Vec2::splat(0.5), Vec2::splat(SIZE as f32 - 0.5))
            .to_array()
    }

    pub(super) fn compose(
        &self,
        source: &[Vec3],
        gaze: Vec2,
        pupil: PupilWarp,
        expansion: f32,
        linear_levels: &[f32; 256],
        output: &mut [[u8; 4]],
    ) {
        self.compose_cast(source, gaze, output);
        self.draw_highlights(gaze, pupil, expansion, linear_levels, output);
    }

    fn compose_cast(&self, source: &[Vec3], gaze: Vec2, output: &mut [[u8; 4]]) {
        // Gaze translates the artwork. Both the rectangular surface mapping
        // and the cast light stay in bind space.
        let origin = self.first - gaze - Vec2::splat(0.5);
        let columns = taps(origin.x, self.step.x);
        let rows = taps(origin.y, self.step.y);
        let source = source.as_chunks::<SIZE>().0;
        for ((out, light), (a, b, fy)) in output
            .as_chunks_mut::<SIZE>()
            .0
            .iter_mut()
            .zip(self.transmission.as_chunks::<SIZE>().0)
            .zip(rows)
        {
            let top = &source[a];
            let bottom = &source[b];
            for ((pixel, &transmission), &(left, right, fx)) in
                out.iter_mut().zip(light).zip(&columns)
            {
                let upper = top[left].lerp(top[right], fx);
                let lower = bottom[left].lerp(bottom[right], fx);
                let [r, g, b] = encode_rgb(upper.lerp(lower, fy) * transmission);
                *pixel = [r, g, b, 255];
            }
        }
    }

    fn highlight_centers(&self, gaze: Vec2, pupil: PupilWarp) -> [Vec2; HIGHLIGHTS.len()] {
        let (pupil_center, pupil_radii) = pupil.outline();
        let pivot = (pupil_center + gaze - self.first) / self.step;
        let radii = pupil_radii / self.step;
        let anchors = HIGHLIGHTS.map(|(anchor, _)| self.texels_per_unit * anchor / radii);

        // Fit the authored pattern to the active ellipse, preserving vertical
        // separation on narrow pupils by using the available width at each height.
        let height = anchors
            .iter()
            .map(|anchor| anchor.y.abs())
            .fold(0.0, f32::max);
        let fit_y = (HIGHLIGHT_VERTICAL_LIMIT / height).min(1.0);
        let fit_x = anchors
            .iter()
            .map(|anchor| {
                let y = anchor.y * fit_y;
                (HIGHLIGHT_CENTER_LIMIT.powi(2) - y * y).sqrt() / anchor.x.abs()
            })
            .fold(1.0, f32::min);

        let aim = (self.units_per_texel * (gaze / self.step) / HIGHLIGHT_GAZE_RANGE)
            .clamp(-Vec2::ONE, Vec2::ONE);
        // The mirrored eye basis supplies the sign for both the gaze and the turn.
        let turn = self.texels_per_unit
            * Mat2::from_angle(MAX_HIGHLIGHT_TILT * aim.x)
            * self.units_per_texel;
        let offsets =
            anchors.map(|anchor| turn * (anchor * Vec2::new(fit_x, fit_y) * radii) / radii);
        let extent = offsets
            .iter()
            .map(|offset| offset.length())
            .fold(0.0, f32::max);
        let fit = (HIGHLIGHT_CENTER_LIMIT / extent).min(1.0);
        // The slide stays in the space reserved around the fitted pattern.
        let slide = Vec2::new(0.0, -aim.y * HIGHLIGHT_SLIDE);
        offsets.map(|offset| pivot + radii * (offset * fit + slide))
    }

    fn draw_highlights(
        &self,
        gaze: Vec2,
        pupil: PupilWarp,
        expansion: f32,
        linear_levels: &[f32; 256],
        output: &mut [[u8; 4]],
    ) {
        let scale = MIN_HIGHLIGHT_SCALE
            + (MAX_HIGHLIGHT_SCALE - MIN_HIGHLIGHT_SCALE) * expansion.clamp(0.0, 1.0);
        let limits = Vec2::splat(SIZE as f32);
        // Shade only the few texels around each glint after the cast is applied.
        // The glints share the eye mesh's depth, including the eyelid occlusion.
        for (center, (_, radius)) in self
            .highlight_centers(gaze, pupil)
            .into_iter()
            .zip(HIGHLIGHTS)
        {
            let radius = radius * scale;
            let extent = self.highlight_extent * radius + Vec2::ONE;
            let [left, top] = (center - extent)
                .floor()
                .clamp(Vec2::ZERO, limits)
                .as_uvec2()
                .to_array();
            let [right, bottom] = (center + extent + Vec2::ONE)
                .ceil()
                .clamp(Vec2::ZERO, limits)
                .as_uvec2()
                .to_array();
            let local_per_texel = self.units_per_texel * radius.recip();
            for y in top..bottom {
                for x in left..right {
                    let local = local_per_texel * (Vec2::new(x as f32, y as f32) - center);
                    let distance = local.length();
                    let radial = local.normalize_or_zero();
                    let slope = local_per_texel.transpose() * radial;
                    let edge = (0.5 * slope.abs().element_sum()).max(0.015);
                    let coverage = 1.0 - smoothstep(1.0 - edge, 1.0 + edge, distance);
                    if coverage == 0.0 {
                        continue;
                    }
                    let reflection =
                        1.0 - smoothstep(0.08, 1.16, (local + Vec2::new(0.22, 0.29)).length());
                    let core = 1.0 - smoothstep(0.35, 0.92, distance);
                    let sheen = 0.82 + 0.18 * reflection.max(0.78 * core);
                    let opacity = coverage * (0.48 + 0.51 * reflection.max(0.84 * core));
                    let pixel = &mut output[y as usize * SIZE + x as usize];
                    let base = Vec3::from_array(
                        [pixel[0], pixel[1], pixel[2]]
                            .map(|value| linear_levels[usize::from(value)]),
                    );
                    pixel[..3].copy_from_slice(&encode_rgb(base.lerp(Vec3::splat(sheen), opacity)));
                }
            }
        }
    }
}

fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn taps(first: f32, step: f32) -> [(usize, usize, f32); SIZE] {
    std::array::from_fn(|i| {
        let position = (first + i as f32 * step).clamp(0.0, (SIZE - 1) as f32);
        let index = position as usize;
        (index, (index + 1).min(SIZE - 1), position - index as f32)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::greeting::pupil_warp::PupilProfile;

    fn tile(eye: usize) -> CastTile {
        let rim = [
            Vec3::new(-EYE_UNIT, -EYE_UNIT, 0.0),
            Vec3::new(EYE_UNIT, EYE_UNIT, 0.0),
        ];
        let scale = (SIZE - 1) as f32 / (2.0 * EYE_UNIT);
        CastTile::new(
            eye,
            &rim,
            Vec2::ZERO,
            Mat2::from_diagonal(Vec2::new(-scale, -scale)),
            Vec2::splat(SIZE as f32 * 0.5),
        )
    }

    #[test]
    fn cast_is_soft_and_mirrored_in_head_space() {
        let left = tile(0);
        let right = tile(1);
        let transmission = Vec3::ONE.lerp(linear_rgb(TINT), STRENGTH);
        assert!(left.transmission[0].abs_diff_eq(transmission, 1e-6));
        assert_eq!(left.transmission[SIZE * (SIZE - 1)], Vec3::ONE);
        for (a, b) in left
            .transmission
            .chunks_exact(SIZE)
            .zip(right.transmission.chunks_exact(SIZE))
        {
            assert!(
                a.iter()
                    .zip(b.iter().rev())
                    .all(|(&x, &y)| x.abs_diff_eq(y, 1e-6))
            );
        }
        assert!(
            left.transmission
                .iter()
                .any(|&value| value.x > transmission.x && value.x < 1.0)
        );
    }

    #[test]
    fn moving_the_iris_does_not_move_the_cast_on_the_white() {
        let tile = tile(0);
        let mut source = vec![Vec3::ONE; SIZE * SIZE];
        for y in 0..SIZE {
            source[y * SIZE + SIZE / 2] = Vec3::splat(0.1);
        }
        let mut neutral = vec![[0; 4]; SIZE * SIZE];
        let mut moved = neutral.clone();
        tile.compose_cast(&source, Vec2::ZERO, &mut neutral);
        tile.compose_cast(&source, Vec2::new(12.0, 0.0), &mut moved);
        for row in 0..SIZE {
            let start = row * SIZE;
            assert_eq!(neutral[start], moved[start]);
            assert!(moved[start + SIZE / 2][0] > neutral[start + SIZE / 2][0]);
            assert!(moved[start + SIZE / 2 + 12][0] < neutral[start + SIZE / 2 + 12][0]);
        }
    }

    #[test]
    fn highlights_mirror_and_expand() {
        let left = tile(0);
        let right = tile(1);
        let pupil = PupilProfile::load(2, 96.0 / 512.0, 16.0).unwrap();
        let linear_levels = std::array::from_fn(|level| linear_rgb([level as u8; 3]).x);
        let background = [16, 20, 24, 255];
        let render = |tile: &CastTile, expansion| {
            let mut output = vec![background; SIZE * SIZE];
            tile.draw_highlights(
                Vec2::ZERO,
                pupil.warp(expansion),
                expansion,
                &linear_levels,
                &mut output,
            );
            output
        };
        let left_min = render(&left, 0.0);
        let right_min = render(&right, 0.0);
        let right_max = render(&right, 1.0);
        let coverage =
            |pixels: &[[u8; 4]]| pixels.iter().filter(|&&pixel| pixel != background).count();
        assert!(coverage(&right_max) > 2 * coverage(&right_min));
        for center in right.highlight_centers(Vec2::ZERO, pupil.warp(0.0)) {
            let [x, y] = center.round().as_uvec2().to_array();
            assert!(right_min[y as usize * SIZE + x as usize][0] > 180);
        }

        let similar =
            |a: [u8; 4], b: [u8; 4]| a.into_iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1);
        for y in 0..SIZE {
            for x in 0..SIZE {
                let expected = right_min[y * SIZE + x];
                assert!(similar(left_min[y * SIZE + SIZE - 1 - x], expected));
            }
        }
    }

    #[test]
    fn glance_animates_the_pattern_inside_each_style_of_pupil() {
        for eye in 0..2 {
            let tile = tile(eye);
            for style in 0..3 {
                let profile = PupilProfile::load(style, 96.0 / 512.0, 16.0).unwrap();
                for expansion in [0.0, 0.25, 0.5, 0.75, 1.0] {
                    let pupil = profile.warp(expansion);
                    let (center, radii) = pupil.outline();
                    let pattern = |gaze| {
                        tile.highlight_centers(gaze, pupil)
                            .map(|point| tile.first + tile.step * point - (center + gaze))
                    };
                    let neutral = pattern(Vec2::ZERO);
                    for x in [-48.0, -9.0, 0.0, 9.0, 48.0] {
                        for y in [-48.0, -8.0, 0.0, 8.0, 48.0] {
                            let moved = pattern(Vec2::new(x, y));
                            for point in moved {
                                assert!((point / radii).length() < 1.0);
                            }
                            if x == 0.0 && y != 0.0 {
                                for (point, original) in moved.into_iter().zip(neutral) {
                                    assert!((point.x - original.x).abs() < 1e-5);
                                    assert!((point.y - original.y) * y < 0.0);
                                }
                            }
                            if y == 0.0 && x.abs() == 48.0 {
                                let before = neutral[1] - neutral[0];
                                let after = moved[1] - moved[0];
                                let angle = before.perp_dot(after).atan2(before.dot(after));
                                assert!((angle - x.signum() * MAX_HIGHLIGHT_TILT).abs() < 1e-5);
                            }
                        }
                    }
                }
            }
        }
    }
}
