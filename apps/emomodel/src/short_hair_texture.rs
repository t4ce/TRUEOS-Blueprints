#[cfg(target_os = "trueos")]
use anyhow::{Context, Result, ensure};

pub(super) const WIDTH: usize = 1024;
pub(super) const HEIGHT: usize = 1847;
const SOURCE_SIZE: f32 = 4096.0;
const CSURFACE_UVS: &[u8] = include_bytes!("../assets/AvatarSample_B-csurface-uv.bin");
const CSURFACE_ORIGIN: [f32; 2] = [566.0, 1016.0];
const _: () = assert!(CSURFACE_UVS.len().is_multiple_of(12));
// Source rectangles and their destinations in tools/build_short_hair_texture.py.
const CROPS: [([f32; 2], [f32; 2], [f32; 2]); 3] = [
    ([3212.0, 521.0], [3972.0, 1537.0], [0.0, 0.0]),
    ([2220.0, 706.0], [2786.0, 1537.0], [0.0, 1016.0]),
    ([3572.0, 2168.0], [3771.0, 3073.0], [760.0, 0.0]),
];

pub(super) fn texel([u, v]: [f32; 2]) -> Option<[f32; 2]> {
    let [x, y] = [u * SOURCE_SIZE, v * SOURCE_SIZE];
    CROPS
        .iter()
        .find_map(|&([left, top], [right, bottom], [column, row])| {
            ((left..right).contains(&x) && (top..bottom).contains(&y))
                .then_some([x - left + column, y - top + row])
        })
}

pub(super) fn csurface_texels() -> impl Iterator<Item = (usize, [f32; 2])> {
    CSURFACE_UVS.as_chunks::<12>().0.iter().map(|record| {
        let [index, x, y] = record.as_chunks::<4>().0 else {
            unreachable!("csurface UV records have three words");
        };
        (
            u32::from_le_bytes(*index) as usize,
            [f32::from_le_bytes(*x), f32::from_le_bytes(*y)],
        )
    })
}

pub(super) fn csurface_contains_texel([x, y]: [f32; 2]) -> bool {
    let [left, top] = CSURFACE_ORIGIN;
    (left..WIDTH as f32).contains(&x) && (top..HEIGHT as f32).contains(&y)
}

#[cfg(target_os = "trueos")]
pub(super) async fn load() -> Result<Vec<u8>> {
    use trueos::vmedia::{self, ImageFormat};

    let png = include_bytes!("../assets/AvatarSample_B-short-hair-texture.png");
    let image = vmedia::decode(ImageFormat::Png, png)
        .await
        .map_err(crate::preview::gpu_error)
        .context("decode the original short-hair texture")?;
    ensure!(
        image.info.width as usize == WIDTH
            && image.info.height as usize == HEIGHT
            && image.info.stride_bytes as usize == WIDTH * 4
            && image.rgba.len() == WIDTH * HEIGHT * 4,
        "unexpected short-hair texture extent"
    );
    Ok(image.rgba)
}
