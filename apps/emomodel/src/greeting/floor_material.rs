pub(super) const CLEAR_RGBA: u32 = 0;
pub(super) const SWATCH_ROWS: usize = 4;
#[cfg(target_os = "trueos")]
pub(super) const MOUTH_SLOT: usize = 1;
pub(super) const WHITE_NAIL_SLOT: usize = 3;
pub(super) const TEETH_SLOT: usize = 4;
pub(super) const PINK_EYE_SLOT: usize = 5;
pub(super) const TONGUE_SLOT: usize = 6;
pub(super) const SAIYAJIN_SOCK_SLOT: usize = TONGUE_SLOT + 1;
pub(super) const SWATCH_COUNT: usize = SAIYAJIN_SOCK_SLOT + 1;
pub(super) const HAIR_SRGB: [u8; 3] = [0x2a, 0x20, 0x3d];
pub(super) const WHITE_SRGB: [u8; 3] = [255; 3];
pub(super) const SAIYAJIN_SOCK_SRGB: [u8; 3] = [31, 49, 89];
pub(super) const MOUTH_SRGB: [u8; 3] = [107, 52, 58];
pub(super) const TEETH_SRGB: [u8; 3] = [190, 177, 168];
// Dominant painted color inside the tongue triangles' UVs in the face atlas.
const TONGUE_SRGB: [u8; 3] = [229, 158, 148];
const SWATCHES: [[u8; 3]; SWATCH_COUNT] = [
    HAIR_SRGB,
    MOUTH_SRGB,
    [0, 0, 0], // Black eye details
    WHITE_SRGB,
    TEETH_SRGB,
    [200, 87, 116], // Pink sampled from the original eyelid art
    TONGUE_SRGB,
    SAIYAJIN_SOCK_SRGB,
];
pub(super) struct Palette {
    size: [usize; 2],
    texture_height: usize,
    pixels: Vec<[u8; 4]>,
}

impl Palette {
    pub(super) fn new(width: usize, height: usize) -> Self {
        let mut image = Self {
            size: [width, height],
            texture_height: height,
            pixels: vec![[0; 4]; width * height],
        };
        for (slot, color) in SWATCHES.into_iter().take(width / 4).enumerate() {
            for y in 0..SWATCH_ROWS {
                for x in slot * 4..(slot + 1) * 4 {
                    image.set(x, y, color);
                }
            }
        }
        image
    }

    pub(super) fn swatch(&self, slot: usize) -> [f32; 2] {
        self.texel_uv(slot * 4 + 2, SWATCH_ROWS / 2)
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn eye_black(&self) -> [f32; 2] {
        self.swatch(2)
    }

    pub(super) fn texel_uv(&self, x: usize, y: usize) -> [f32; 2] {
        [
            (x as f32 + 0.5) / self.size[0] as f32,
            (y as f32 + 0.5) / self.texture_height as f32,
        ]
    }

    pub(super) fn set(&mut self, x: usize, y: usize, [r, g, b]: [u8; 3]) {
        self.set_rgba(x, y, [r, g, b, 255]);
    }

    pub(super) fn set_rgba(&mut self, x: usize, y: usize, rgba: [u8; 4]) {
        self.pixels[y * self.size[0] + x] = rgba;
    }

    #[cfg(test)]
    pub(super) fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        self.pixels[y * self.size[0] + x]
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn png(&self) -> Result<Vec<u8>, png::EncodingError> {
        // The native BMP decoder treats a zero alpha byte as opaque RGBX.
        let [width, height] = self.size.map(|axis| axis as u32);
        let mut output = Vec::new();
        let mut encoder = png::Encoder::new(&mut output, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fastest);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(self.pixels.as_flattened())?;
        writer.finish()?;
        Ok(output)
    }

    #[cfg(any(test, target_os = "trueos"))]
    pub(super) fn extent(&self) -> [u32; 2] {
        [self.size[0] as u32, self.texture_height as u32]
    }

    #[cfg(any(test, target_os = "trueos"))]
    pub(super) fn set_texture_height(&mut self, height: usize) {
        // The fixed texture rows are already staged after this palette.
        debug_assert!(height >= self.size[1]);
        self.texture_height = height;
    }

    #[cfg(any(test, target_os = "trueos"))]
    pub(super) fn write_rgba(&self, output: &mut Vec<u8>) {
        output.clear();
        output.extend_from_slice(self.pixels.as_flattened());
    }
}

pub(super) fn shadow_colors() -> [[u8; 4]; 256] {
    std::array::from_fn(|alpha| {
        let linear = 1.0 - alpha as f32 / 255.0;
        let srgb = if linear <= 0.003_130_8 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        // Match the old apparent darkness over white with an alpha mask that
        // also composes over any other UI4 background.
        [0, 0, 0, 255 - (255.0 * srgb).round() as u8]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_swatches_keep_their_own_colors() {
        let palette = Palette::new(SWATCH_COUNT * 4, SWATCH_ROWS);
        let sample = |slot| {
            let [u, v] = palette.swatch(slot);
            let [width, height] = palette.extent();
            palette.pixel((u * width as f32) as usize, (v * height as f32) as usize)
        };
        assert_eq!(sample(TONGUE_SLOT), [229, 158, 148, 255]);
        assert_eq!(sample(PINK_EYE_SLOT), [200, 87, 116, 255]);
        assert_eq!(sample(WHITE_NAIL_SLOT), [255, 255, 255, 255]);
        assert_eq!(sample(SAIYAJIN_SOCK_SLOT), [31, 49, 89, 255]);
    }

    #[test]
    fn static_texture_rows_change_uv_scale_without_growing_the_upload() {
        let mut palette = Palette::new(32, 8);
        palette.set_texture_height(16);
        assert_eq!(palette.extent(), [32, 16]);
        assert_eq!(palette.texel_uv(2, 4), [2.5 / 32.0, 4.5 / 16.0]);
        let mut rgba = Vec::new();
        palette.write_rgba(&mut rgba);
        assert_eq!(rgba.len(), 32 * 8 * 4);
    }
}
