use glam::{Mat4, Vec2, Vec3};

pub(super) const WIDTH: usize = 128;
pub(super) const HEIGHT: usize = 64;
const FRAMES: usize = 12;
const FRAME_NS: u64 = 1_000_000_000 / FRAMES as u64;
const FRAME_BYTES: usize = WIDTH * HEIGHT * 4;
const FRAMES_RGBA: &[u8; FRAME_BYTES * FRAMES] = include_bytes!("../../assets/saiyajin-cloud.rgba");
const SIZE: Vec2 = Vec2::new(1.60, 0.60);
const ANCHOR: Vec2 = Vec2::new(0.72, 0.23);
const BEHIND_RIDER_METERS: f32 = 0.58;

pub(super) fn blit(
    texture: &mut [u8],
    stride: usize,
    column: usize,
    row: usize,
    elapsed_ns: u64,
    opacity: f32,
) {
    let gain = (opacity.clamp(0.0, 1.0) * 255.0).round() as u16;
    let frame = ((elapsed_ns / FRAME_NS) % FRAMES as u64) as usize;
    let tile = &FRAMES_RGBA[frame * FRAME_BYTES..(frame + 1) * FRAME_BYTES];
    for (offset, source) in tile.chunks_exact(WIDTH * 4).enumerate() {
        let start = (row + offset) * stride + column * 4;
        let destination = &mut texture[start..start + source.len()];
        if gain == 255 {
            destination.copy_from_slice(source);
        } else {
            for (channel, &value) in destination.iter_mut().zip(source) {
                *channel = ((u16::from(value) * gain + 127) / 255) as u8;
            }
        }
    }
}

pub(super) fn quad(
    anchor: Vec3,
    travel: Vec3,
    size: f32,
    view_projection: Mat4,
    viewport: (u32, u32),
) -> ([Vec3; 4], bool) {
    let clip_per_meter = Vec3::new(
        view_projection.x_axis.y,
        view_projection.y_axis.y,
        view_projection.z_axis.y,
    )
    .length();
    let screen_scale =
        Vec2::new(viewport.1 as f32 / viewport.0.max(1) as f32, 1.0) * clip_per_meter;
    let direction =
        (view_projection.transform_vector3(travel).truncate() / screen_scale).normalize_or_zero();
    let mirror = direction.x < -0.025;
    let anchor_u = if mirror { 1.0 - ANCHOR.x } else { ANCHOR.x };
    let facing = if mirror { -1.0 } else { 1.0 };
    // Keep the deck almost level while the wisps bank into the climb or dive.
    let pitch = facing
        * direction
            .y
            .atan2(direction.x.abs().max(0.35))
            .clamp(-0.14, 0.14);
    let rotation = Vec2::from_angle(pitch);
    let center = view_projection.transform_point3(anchor);
    // Keep the rider in front while retaining the route's real clip depth.
    let depth_per_meter = Vec3::new(
        view_projection.x_axis.z,
        view_projection.y_axis.z,
        view_projection.z_axis.z,
    )
    .length();
    let depth = center.z + BEHIND_RIDER_METERS * depth_per_meter;
    let low = Vec2::new(-anchor_u, ANCHOR.y - 1.0);
    let high = Vec2::new(1.0 - anchor_u, ANCHOR.y);
    let size = SIZE * size;
    let corners = [
        low,
        Vec2::new(high.x, low.y),
        Vec2::new(low.x, high.y),
        high,
    ]
    .map(|corner| {
        (center.truncate() + rotation.rotate(corner * size) * screen_scale).extend(depth)
    });
    (corners, mirror)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_is_premultiplied_with_clear_atlas_edges() {
        for tile in FRAMES_RGBA.chunks_exact(FRAME_BYTES) {
            for (index, pixel) in tile.chunks_exact(4).enumerate() {
                assert!(pixel[..3].iter().all(|&channel| channel <= pixel[3]));
                let (row, column) = (index / WIDTH, index % WIDTH);
                if row == 0 || row + 1 == HEIGHT || column == 0 || column + 1 == WIDTH {
                    assert_eq!(pixel, [0; 4]);
                }
            }
        }
        let tile = &FRAMES_RGBA[..FRAME_BYTES];
        assert_ne!(tile, &FRAMES_RGBA[FRAME_BYTES..2 * FRAME_BYTES]);
        let stride = (WIDTH + 2) * 4;
        let mut atlas = vec![91; stride * (HEIGHT + 2)];
        blit(&mut atlas, stride, 1, 1, 0, 0.5);
        assert_eq!(atlas[0], 91);
        let opaque = tile
            .chunks_exact(4)
            .position(|pixel| pixel[3] == 255)
            .unwrap();
        let alpha = ((opaque / WIDTH + 1) * stride) + ((opaque % WIDTH + 1) * 4) + 3;
        assert_eq!(atlas[alpha], 128);
    }

    #[test]
    fn reversing_travel_mirrors_around_the_rider() {
        let (right, right_mirror) = quad(Vec3::ZERO, Vec3::X, 1.0, Mat4::IDENTITY, (800, 600));
        let (left, left_mirror) = quad(Vec3::ZERO, Vec3::NEG_X, 1.0, Mat4::IDENTITY, (800, 600));
        assert_ne!(right_mirror, left_mirror);
        assert!(right[0].x < right[1].x && right[0].y < right[2].y);
        assert!((right[0].x + left[1].x).abs() < 1.0e-6);
        assert!((right[1].x + left[0].x).abs() < 1.0e-6);
        assert_eq!(right[2].z, BEHIND_RIDER_METERS);
        let (small, _) = quad(Vec3::ZERO, Vec3::X, 0.3, Mat4::IDENTITY, (800, 600));
        assert!(
            small[2]
                .truncate()
                .abs_diff_eq(0.3 * right[2].truncate(), 1.0e-6)
        );
        let (distant, _) = quad(Vec3::Z * 0.2, Vec3::X, 0.3, Mat4::IDENTITY, (800, 600));
        assert!((distant[2].z - small[2].z - 0.2).abs() < 1.0e-6);
    }
}
