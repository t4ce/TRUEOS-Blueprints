use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};

const TRIANGLE_COUNT: u32 = 10;
pub(super) const VERTEX_COUNT: u32 = 3 * TRIANGLE_COUNT;
pub(super) const INDEX_COUNT: usize = VERTEX_COUNT as usize;
pub(super) const ATTACHMENT_BYTES: usize = 32;
const LASHES: &[u8; VERTEX_COUNT as usize * ATTACHMENT_BYTES] =
    include_bytes!("../../assets/eye-lash-triangles.bin");

pub(super) struct FaceAttachment {
    sources: [usize; 3],
    weights: [f32; 3],
    bind_offset: Vec3,
}

impl FaceAttachment {
    pub(super) fn from_record(record: &[u8; ATTACHMENT_BYTES], bind: &[Vec3]) -> Result<Self> {
        let [x, y, z, a, b, c, u, v] =
            std::array::from_fn(|i| u32::from_le_bytes(record.as_chunks::<4>().0[i]));
        let point = Vec3::from_array([x, y, z].map(f32::from_bits));
        let sources = [a, b, c].map(|index| index as usize);
        let [u, v] = [u, v].map(f32::from_bits);
        let weights = [u, v, 1.0 - u - v];
        ensure!(
            point.is_finite()
                && sources.iter().all(|&index| index < bind.len())
                && weights
                    .iter()
                    .all(|weight| (-1e-6..=1.000001).contains(weight)),
            "invalid authored face attachment"
        );
        let [a, b, c] = sources.map(|index| bind[index]);
        let bind_offset = point - (a * u + b * v + c * weights[2]);
        Ok(Self {
            sources,
            weights,
            bind_offset,
        })
    }

    pub(super) fn position(
        &self,
        head_from_bind: Mat4,
        position_at: &impl Fn(usize) -> [f32; 3],
    ) -> Vec3 {
        let [a, b, c] = self
            .sources
            .map(|index| Vec3::from_array(position_at(index)));
        let [u, v, w] = self.weights;
        // Follow the deformed skin and carry over the authored clearance.
        a * u + b * v + c * w + head_from_bind.transform_vector3(self.bind_offset)
    }
}

pub(super) struct EyeLashTriangles {
    vertices: Vec<FaceAttachment>,
}

impl EyeLashTriangles {
    pub(super) fn new(bind: impl Iterator<Item = Vec3>) -> Result<Self> {
        let bind: Vec<_> = bind.collect();
        let vertices = LASHES
            .as_chunks::<ATTACHMENT_BYTES>()
            .0
            .iter()
            .map(|record| FaceAttachment::from_record(record, &bind))
            .collect::<Result<_>>()?;
        Ok(Self { vertices })
    }

    pub(super) fn triangles(base: u32) -> impl Iterator<Item = [u32; 3]> {
        (0..TRIANGLE_COUNT).map(move |index| {
            let first = base + 3 * index;
            [first, first + 1, first + 2]
        })
    }

    pub(super) fn vertices<'a>(
        &'a self,
        head_from_bind: Mat4,
        position_at: impl Fn(usize) -> [f32; 3] + 'a,
    ) -> impl Iterator<Item = Vec3> + 'a {
        self.vertices
            .iter()
            .map(move |vertex| vertex.position(head_from_bind, &position_at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lash_marks_retain_the_authored_triangles_and_follow_the_face() {
        let avatar = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let face = avatar
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|part| part.material().name() == Some(crate::mesh::FACE_MATERIAL))
            .unwrap();
        let bind: Vec<_> = face
            .reader(|_| avatar.blob.as_deref())
            .read_positions()
            .unwrap()
            .map(Vec3::from_array)
            .collect();
        let lashes = EyeLashTriangles::new(bind.iter().copied()).unwrap();
        let neutral: Vec<_> = lashes
            .vertices(Mat4::IDENTITY, |index| bind[index].to_array())
            .collect();
        assert_eq!(neutral.len(), VERTEX_COUNT as usize);
        for (&point, asset) in neutral.iter().zip(LASHES.as_chunks::<ATTACHMENT_BYTES>().0) {
            let coordinates = asset.as_chunks::<4>().0;
            let authored =
                Vec3::from_array(std::array::from_fn(|i| f32::from_le_bytes(coordinates[i])));
            assert!(point.abs_diff_eq(authored, 1e-6));
        }
        for triangle in EyeLashTriangles::triangles(0) {
            let [a, b, c] = triangle.map(|index| neutral[index as usize]);
            assert!((b - a).cross(c - a).dot(Vec3::NEG_Z) > 0.0);
        }
        let head = Mat4::from_rotation_y(0.5);
        let shift = Vec3::Y * 0.002;
        for (posed, bind) in lashes
            .vertices(head, |index| {
                (head.transform_point3(bind[index]) + shift).to_array()
            })
            .zip(neutral)
        {
            assert!(posed.abs_diff_eq(head.transform_point3(bind) + shift, 1e-6));
        }
    }
}
