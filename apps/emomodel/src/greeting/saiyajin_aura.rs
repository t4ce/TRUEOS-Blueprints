use glam::{Vec2, Vec3};

use crate::autobs::SAIYAJIN_HOVER_HALF_SPAN;

pub(super) const WIDTH: usize = 128;
pub(super) const HEIGHT: usize = 192;
pub(super) const CENTER_HEIGHT: f32 = 1.13;
const SPRITE_SCALE: f32 = 1.15;
// The drawable preserves the sprite's premultiplied alpha for UI4 composition.
const CLIP_DEPTH: f32 = 0.999;
const FRAME_BYTES: usize = WIDTH * HEIGHT;
const FRAMES: usize = 80;
const FRAME_NS: u64 = 1_000_000_000 / 30;
const MASKS: &[u8; FRAMES * FRAME_BYTES] = include_bytes!("../../assets/saiyajin-aura.r8");
const FULL_PALETTE: [[u8; 4]; 256] = build_palette();

#[derive(Default)]
pub(super) struct Aura {
    sample: Option<(usize, u8)>,
    rgba: Vec<u8>,
}

impl Aura {
    pub(super) fn update(&mut self, elapsed_ns: u64, power: f32) -> bool {
        let gain = (power * 255.0).round() as u8;
        if gain == 0 {
            return false;
        }
        let frame = ((elapsed_ns / FRAME_NS) % FRAMES as u64) as usize;
        if self.sample != Some((frame, gain)) {
            self.sample = Some((frame, gain));
            let mask = &MASKS[frame * FRAME_BYTES..(frame + 1) * FRAME_BYTES];
            let palette = if gain == 255 {
                FULL_PALETTE
            } else {
                FULL_PALETTE.map(|rgba| rgba.map(|channel| multiply(channel, gain)))
            };
            self.rgba.resize(FRAME_BYTES * 4, 0);
            for (pixel, &coverage) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(mask) {
                *pixel = palette[coverage as usize];
            }
        }
        true
    }

    pub(super) fn blit(&self, texture: &mut [u8], stride: usize, column: usize) {
        for (row, colors) in self.rgba.chunks_exact(4 * WIDTH).enumerate() {
            let start = row * stride + 4 * column;
            texture[start..start + colors.len()].copy_from_slice(colors);
        }
    }
}

pub(super) fn clip_corners(center: Vec2, projection_scale: Vec2) -> [Vec3; 4] {
    let size = Vec2::from_array(SAIYAJIN_HOVER_HALF_SPAN) * SPRITE_SCALE * projection_scale;
    [
        Vec2::new(-1.0, -1.0),
        Vec2::new(1.0, -1.0),
        Vec2::new(-1.0, 1.0),
        Vec2::ONE,
    ]
    .map(|corner| (center + corner * size).extend(CLIP_DEPTH))
}

const fn multiply(a: u8, b: u8) -> u8 {
    ((a as u16 * b as u16 + 127) / 255) as u8
}

const fn build_palette() -> [[u8; 4]; 256] {
    let mut palette = [[0; 4]; 256];
    let mut value = 1;
    while value < palette.len() {
        let mask = value as u8;
        // Low coverage is gold, with a near-white highlight along the rim.
        let highlight = if mask >= 238 {
            54
        } else {
            mask.saturating_sub(184) as u16
        };
        let green = 218 + (37 * highlight / 54) as u8;
        let blue = 27 + (212 * highlight / 54) as u8;
        palette[value] = [mask, multiply(green, mask), multiply(blue, mask), mask];
        value += 1;
    }
    palette
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baked_frames_loop_and_fade_as_premultiplied_alpha() {
        let mut aura = Aura::default();
        assert!(!aura.update(0, 0.0));
        assert!(aura.update(0, 1.0));
        let first = aura.rgba.clone();
        assert!(aura.update(FRAME_NS - 1, 1.0));
        assert_eq!(aura.rgba, first);
        assert!(aura.update(FRAME_NS, 1.0));
        assert_ne!(aura.rgba, first);
        assert!(aura.update(FRAME_NS * FRAMES as u64, 1.0));
        assert_eq!(aura.rgba, first);

        assert!(aura.update(0, 0.5));
        for (&full, &faded) in first.iter().zip(&aura.rgba) {
            assert_eq!(faded, multiply(full, 128));
        }
        assert_eq!(FULL_PALETTE[0], [0; 4]);
        assert!(FULL_PALETTE[200].iter().all(|&channel| channel <= 200));
    }
}
