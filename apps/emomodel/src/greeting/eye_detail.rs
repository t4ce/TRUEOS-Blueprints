use anyhow::{Context, Result, ensure};
use gltf::Semantic;
use trueos::vmedia::{self, ImageFormat};

use super::gpu_error;
use crate::{cutout::Cutout, mesh::FACE_MATERIAL};

pub(super) const WIDTH: usize = 435;
pub(super) const HEIGHT: usize = 78;
pub(super) const FACE_WIDTH: usize = 128;
pub(super) const FACE_HEIGHT: usize = 144;
const PACKED_HEIGHT: usize = HEIGHT + FACE_HEIGHT;
const PNG: &[u8] = include_bytes!("../../assets/AvatarSample_B-face-detail.png");
const CUTOUT: &[u8] = include_bytes!("../../assets/AvatarSample_B-eye-cutout.bin");
const EYE_MATERIAL: &str = "N00_000_00_EyeHighlight_00_EYE (Instance)";

pub(super) struct EyeDetail {
    cutout: Cutout,
    rgba: Vec<u8>,
}

impl EyeDetail {
    pub(super) async fn load(glb: &[u8]) -> Result<Self> {
        let cutout = cutout(glb)?;
        let image = vmedia::decode(ImageFormat::Png, PNG)
            .await
            .map_err(gpu_error)
            .context("decode the face detail atlas")?;
        ensure!(
            image.info.width as usize == WIDTH
                && image.info.height as usize == PACKED_HEIGHT
                && image.info.stride_bytes as usize == WIDTH * 4
                && image.rgba.len() == WIDTH * PACKED_HEIGHT * 4,
            "unexpected face detail atlas extent"
        );
        Ok(Self {
            cutout,
            rgba: image.rgba,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.cutout.len()
    }

    pub(super) fn indices(&self) -> &[u32] {
        self.cutout.indices()
    }

    pub(super) fn rgba(&self) -> &[u8] {
        &self.rgba[..WIDTH * HEIGHT * 4]
    }

    pub(super) fn face_rgba(&self) -> &[u8] {
        &self.rgba[WIDTH * HEIGHT * 4..]
    }

    pub(super) fn vertices<'a>(
        &'a self,
        positions: &'a [[f32; 3]],
    ) -> impl Iterator<Item = ([f32; 3], [f32; 2])> + 'a {
        self.cutout.vertices_at(move |index| positions[index])
    }
}

fn cutout(glb: &[u8]) -> Result<Cutout> {
    let avatar = gltf::Gltf::from_slice(glb).context("parse the eye-detail avatar")?;
    let blob = avatar.blob.as_deref().context("avatar has no BIN chunk")?;
    let (face, overlay) = avatar
        .nodes()
        .filter(|node| node.skin().is_some())
        .find_map(|node| {
            let mesh = node.mesh()?;
            let by_material = |name| {
                mesh.primitives()
                    .find(|part| part.material().name() == Some(name))
            };
            Some((by_material(FACE_MATERIAL)?, by_material(EYE_MATERIAL)?))
        })
        .context("missing skinned face and eye-detail geometry")?;
    for semantic in [
        Semantic::Positions,
        Semantic::Joints(0),
        Semantic::Weights(0),
    ] {
        let face = face.get(&semantic).context("missing face skin attribute")?;
        ensure!(
            overlay.get(&semantic).map(|attr| attr.index()) == Some(face.index()),
            "eye detail must share the skinned face vertices"
        );
    }
    ensure!(
        overlay.mode() == gltf::mesh::Mode::Triangles,
        "eye detail requires source triangles"
    );
    let source_count = face
        .get(&Semantic::Positions)
        .context("missing face positions")?
        .count();
    let reader = overlay
        .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
    let source_indices: Vec<_> = reader
        .read_indices()
        .context("missing eye-detail triangle indices")?
        .into_u32()
        .collect();
    let (triangles, extra) = source_indices.as_chunks::<3>();
    ensure!(
        !triangles.is_empty()
            && extra.is_empty()
            && source_indices
                .iter()
                .all(|&index| (index as usize) < source_count),
        "invalid eye-detail source triangles"
    );
    Cutout::read(CUTOUT, triangles.iter().copied(), 0).context("read the eye cutout")
}
