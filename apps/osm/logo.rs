//! Transparent compact-window logo, decoded once from bytes embedded in the Blueprint.
pub const SIZE: u32 = 128;
const PNG: &[u8] = include_bytes!("logo.png");

pub fn decode() -> image::ImageResult<image::RgbaImage> {
    image::load_from_memory_with_format(PNG, image::ImageFormat::Png).map(|image| image.to_rgba8())
}
