use std::ops::Range;

use super::{BACKGROUND, Surface};

const INK: [f32; 3] = [89.0, 61.0, 102.0];
const INK_OPACITY: f32 = 0.67;
const EDGE_WEIGHT: f32 = 0.42 / 6.0;
const RADIUS: usize = 2;

impl Surface<'_> {
    pub(crate) fn outline_silhouette(&mut self) {
        let width = self.width;
        let height = self.height;
        let depth = &*self.depth;
        let Some((xs, ys)) = covered_bounds(depth, width, height) else {
            return;
        };
        let pixels = self.pixels.as_chunks_mut::<4>().0;

        // Composite the outer stroke and sample original mesh colors for its inner edge.
        for y in ys.start.saturating_sub(RADIUS)..(ys.end + RADIUS).min(height) {
            let top = y.saturating_sub(1) * width;
            let row = y * width;
            let bottom = (y + 1).min(height - 1) * width;
            for x in xs.start.saturating_sub(RADIUS)..(xs.end + RADIUS).min(width) {
                let center = row + x;
                if depth[center].is_finite() {
                    continue;
                }
                let left = x.saturating_sub(1);
                let right = (x + 1).min(width - 1);
                let adjacent = [row + left, row + right, top + x, bottom + x];
                let touching = adjacent.map(|index| depth[index].is_finite().then_some(index));
                let opacity = if touching.iter().any(Option::is_some) {
                    INK_OPACITY
                } else if [top + left, top + right, bottom + left, bottom + right]
                    .into_iter()
                    .any(|index| depth[index].is_finite())
                {
                    0.42
                } else if [
                    row + x.saturating_sub(RADIUS),
                    row + (x + RADIUS).min(width - 1),
                    y.saturating_sub(RADIUS) * width + x,
                    (y + RADIUS).min(height - 1) * width + x,
                ]
                .into_iter()
                .any(|index| depth[index].is_finite())
                {
                    0.21
                } else {
                    continue;
                };

                let mut fill = [0.0; 3];
                let mut weight = 0.0;
                for index in touching.into_iter().flatten() {
                    for (channel, value) in fill.iter_mut().zip(pixels[index]) {
                        *channel += f32::from(value) * EDGE_WEIGHT;
                    }
                    weight += EDGE_WEIGHT;
                }
                for ((byte, ink), fill) in pixels[center].iter_mut().zip(INK).zip(fill) {
                    let background = f32::from(*byte) * (1.0 - opacity) + ink * opacity;
                    *byte = (fill + (1.0 - weight) * background).round() as u8;
                }
            }
        }

        // Feather the covered side. Depth remains the original binary coverage so
        // subsequent draws still test against the avatar geometry.
        for y in ys {
            let top = y.saturating_sub(1) * width;
            let row = y * width;
            let bottom = (y + 1).min(height - 1) * width;
            for x in xs.clone() {
                let center = row + x;
                if !depth[center].is_finite() {
                    continue;
                }
                let adjacent = [
                    row + x.saturating_sub(1),
                    row + (x + 1).min(width - 1),
                    top + x,
                    bottom + x,
                ];
                let uncovered = adjacent
                    .into_iter()
                    .filter(|&index| !depth[index].is_finite())
                    .count();
                if uncovered == 0 {
                    continue;
                }
                let weight = uncovered as f32 * EDGE_WEIGHT;
                for ((byte, ink), background) in pixels[center].iter_mut().zip(INK).zip(BACKGROUND)
                {
                    let edge = f32::from(background) * (1.0 - INK_OPACITY) + ink * INK_OPACITY;
                    *byte = ((1.0 - weight) * f32::from(*byte) + weight * edge).round() as u8;
                }
            }
        }
    }
}

fn covered_bounds(
    depth: &[f32],
    width: usize,
    height: usize,
) -> Option<(Range<usize>, Range<usize>)> {
    if width == 0 {
        return None;
    }
    let (mut left, mut right) = (width, 0);
    let (mut top, mut bottom) = (height, 0);
    for (y, row) in depth.chunks_exact(width).enumerate() {
        if let Some(first) = row.iter().position(|depth| depth.is_finite()) {
            let last = row.iter().rposition(|depth| depth.is_finite()).unwrap();
            left = left.min(first);
            right = right.max(last + 1);
            top = top.min(y);
            bottom = y + 1;
        }
    }
    (top < bottom).then_some((left..right, top..bottom))
}
