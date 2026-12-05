use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};

use super::eye_lash_triangles::{ATTACHMENT_BYTES, FaceAttachment};

const STARS: usize = 5;
const CORNERS: u32 = 10;
const COLOR_COUNT: usize = 2;
const COLOR_BYTES: usize = 3 * COLOR_COUNT;
// The first five triangles are the points. The last three fill the pentagon.
const TRIANGLES: [[u32; 3]; 8] = [
    [0, 1, 2],
    [2, 3, 4],
    [4, 5, 6],
    [6, 7, 8],
    [8, 9, 0],
    [0, 2, 4],
    [0, 4, 6],
    [0, 6, 8],
];
pub(super) const VERTEX_COUNT: u32 = STARS as u32 * CORNERS;
pub(super) const INDEX_COUNT: usize = STARS * TRIANGLES.len() * 3;
pub(super) const COLORS: [[u8; 3]; COLOR_COUNT] = [
    [ASSET[0], ASSET[1], ASSET[2]],
    [ASSET[3], ASSET[4], ASSET[5]],
];

const HEADER_BYTES: usize = COLOR_BYTES + STARS;
const ASSET: &[u8; HEADER_BYTES + VERTEX_COUNT as usize * ATTACHMENT_BYTES] =
    include_bytes!("../../assets/AvatarSample_B-face-stars.bin");

pub(super) struct FaceStars {
    vertices: Vec<FaceAttachment>,
}

impl FaceStars {
    pub(super) fn new(bind: impl Iterator<Item = Vec3>) -> Result<Self> {
        ensure!(
            ASSET[COLOR_BYTES..HEADER_BYTES]
                .iter()
                .all(|&color| usize::from(color) < COLORS.len()),
            "invalid authored face star color"
        );
        let bind: Vec<_> = bind.collect();
        let vertices = ASSET[HEADER_BYTES..]
            .as_chunks::<ATTACHMENT_BYTES>()
            .0
            .iter()
            .map(|record| FaceAttachment::from_record(record, &bind))
            .collect::<Result<_>>()?;
        Ok(Self { vertices })
    }

    pub(super) fn triangles(base: u32) -> impl Iterator<Item = [u32; 3]> {
        (0..STARS as u32).flat_map(move |star| {
            TRIANGLES.map(|triangle| triangle.map(|index| base + star * CORNERS + index))
        })
    }

    pub(super) fn vertices<'a>(
        &'a self,
        head_from_bind: Mat4,
        position_at: impl Fn(usize) -> [f32; 3] + 'a,
    ) -> impl Iterator<Item = (Vec3, usize)> + 'a {
        self.vertices
            .iter()
            .enumerate()
            .map(move |(index, vertex)| {
                let color = usize::from(ASSET[COLOR_BYTES + index / CORNERS as usize]);
                (vertex.position(head_from_bind, &position_at), color)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, greeting::eye_motion::EyeMotion, mesh::FACE_MATERIAL};

    #[test]
    fn authored_stars_keep_their_points_and_winding_through_a_blink() {
        let avatar = gltf::Gltf::from_slice(HUMANOID_GLB).unwrap();
        let face = avatar
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|part| part.material().name() == Some(FACE_MATERIAL))
            .unwrap();
        let bind: Vec<_> = face
            .reader(|_| avatar.blob.as_deref())
            .read_positions()
            .unwrap()
            .collect();
        let stars = FaceStars::new(bind.iter().copied().map(Vec3::from_array)).unwrap();
        let eyes = EyeMotion::new(0..bind.len(), bind.len()..2 * bind.len(), 1).unwrap();
        let neutral: Vec<_> = stars
            .vertices(Mat4::IDENTITY, |index| bind[index])
            .collect();
        assert_eq!(neutral.len(), VERTEX_COUNT as usize);
        assert_eq!(neutral.iter().filter(|(_, color)| *color == 0).count(), 30);
        assert_eq!(neutral.iter().filter(|(_, color)| *color == 1).count(), 20);
        let closed: Vec<_> = stars
            .vertices(Mat4::IDENTITY, |index| {
                eyes.position(index, bind[index], Mat4::IDENTITY, 1.0)
            })
            .collect();
        assert_eq!(FaceStars::triangles(0).count() * 3, INDEX_COUNT);
        for vertices in [neutral, closed] {
            for triangle in FaceStars::triangles(0) {
                let [(a, pink_or_blue), (b, second), (c, third)] =
                    triangle.map(|index| vertices[index as usize]);
                assert_eq!(pink_or_blue, second);
                assert_eq!(pink_or_blue, third);
                assert!((b - a).cross(c - a).dot(Vec3::NEG_Z) > 0.0);
            }
        }
    }
}
