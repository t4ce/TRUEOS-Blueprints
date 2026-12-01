use glam::{Mat2, Vec2, Vec3};

use super::sky_light::{encode_rgb, linear_rgb};

pub(super) const SIZE: usize = 128;
const EYE_UNIT: f32 = 0.014;
const LEFT_ANGLE: f32 = -1.0_f32.to_radians();
const OFFSET: f32 = -0.21;
const FEATHER: f32 = 0.55;
const STRENGTH: f32 = 0.76;
const TINT: [u8; 3] = [0x6c, 0x52, 0x7c];

pub(super) struct CastTile {
    first: Vec2,
    step: Vec2,
    transmission: Vec<Vec3>,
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
        Self {
            first,
            step,
            transmission,
        }
    }

    pub(super) fn tile_pixel(&self, source_pixel: Vec2) -> [f32; 2] {
        ((source_pixel - self.first) / self.step + Vec2::splat(0.5))
            .clamp(Vec2::splat(0.5), Vec2::splat(SIZE as f32 - 0.5))
            .to_array()
    }

    pub(super) fn compose(&self, source: &[Vec3], gaze: Vec2, output: &mut [[u8; 4]]) {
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
        tile.compose(&source, Vec2::ZERO, &mut neutral);
        tile.compose(&source, Vec2::new(12.0, 0.0), &mut moved);
        for row in 0..SIZE {
            let start = row * SIZE;
            assert_eq!(neutral[start], moved[start]);
            assert!(moved[start + SIZE / 2][0] > neutral[start + SIZE / 2][0]);
            assert!(moved[start + SIZE / 2 + 12][0] < neutral[start + SIZE / 2 + 12][0]);
        }
    }
}
