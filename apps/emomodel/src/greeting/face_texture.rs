use std::{io::Cursor, ops::Range};

use anyhow::{Context, Result, ensure};

use crate::{mesh::FACE_MATERIAL, short_hair_texture};

const SOURCE_SIZE: usize = 4096;
const SKIN_SIZE: usize = SOURCE_SIZE / 2;
const PNG: &[u8] = include_bytes!("../../assets/AvatarSample_B-face-base-color-4096.png");
pub(super) const ATLAS_WIDTH: usize = short_hair_texture::WIDTH + SKIN_SIZE;
pub(super) const ATLAS_ROWS: usize = SKIN_SIZE;
const _: () = assert!(ATLAS_ROWS >= short_hair_texture::HEIGHT);

pub(super) struct FaceTexture {
    first_vertex: usize,
    texels: Vec<Option<[f32; 2]>>,
}

impl FaceTexture {
    pub(super) fn new(glb: &[u8], face_vertices: Range<usize>) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse authored face UVs")?;
        let blob = asset.blob.as_deref().context("missing face mesh data")?;
        let primitive = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(FACE_MATERIAL))
            .context("missing authored face material")?;
        let reader = primitive
            .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
        let uv: Vec<_> = reader
            .read_tex_coords(0)
            .context("missing face TEXCOORD_0")?
            .into_f32()
            .collect();
        ensure!(uv.len() == face_vertices.len(), "face UV count changed");
        let mut texels = vec![None; uv.len()];
        for index in reader
            .read_indices()
            .context("missing face indices")?
            .into_u32()
        {
            let index = index as usize;
            let texel = uv
                .get(index)
                .context("face index outside UV accessor")?
                .map(|coordinate| coordinate * SOURCE_SIZE as f32);
            ensure!(
                texel
                    .into_iter()
                    .all(|coordinate| (1.0..(SKIN_SIZE - 1) as f32).contains(&coordinate)),
                "face UV outside the authored skin quadrant"
            );
            texels[index] = Some([texel[0] + short_hair_texture::WIDTH as f32, texel[1]]);
        }
        Ok(Self {
            first_vertex: face_vertices.start,
            texels,
        })
    }

    pub(super) fn texel(&self, index: usize) -> Option<[f32; 2]> {
        self.texels
            .get(index.checked_sub(self.first_vertex)?)
            .copied()
            .flatten()
    }
}

pub(super) fn static_atlas_rows(hair: &[u8]) -> Result<Vec<u8>> {
    let hair_stride = short_hair_texture::WIDTH * 4;
    ensure!(
        hair.len() == hair_stride * short_hair_texture::HEIGHT,
        "short hair texture extent changed"
    );
    let mut image = png::Decoder::new(Cursor::new(PNG)).read_info()?;
    let info = image.info();
    ensure!(
        info.width as usize == SOURCE_SIZE
            && info.height as usize == SOURCE_SIZE
            && !info.interlaced
            && image.output_color_type() == (png::ColorType::Rgba, png::BitDepth::Eight),
        "unexpected authored face PNG layout"
    );
    let mut atlas = vec![0; ATLAS_WIDTH * ATLAS_ROWS * 4];
    for (row, atlas_row) in atlas.chunks_exact_mut(ATLAS_WIDTH * 4).enumerate() {
        let (hair_side, face_side) = atlas_row.split_at_mut(hair_stride);
        if row < short_hair_texture::HEIGHT {
            hair_side.copy_from_slice(&hair[row * hair_stride..][..hair_stride]);
        }
        // The skin triangles only sample the PNG's top-left quadrant.
        // Copy those texels at their original density and leave the oral palette separate.
        let source = image.next_row()?.context("truncated authored face PNG")?;
        face_side.copy_from_slice(&source.data()[..SKIN_SIZE * 4]);
    }
    Ok(atlas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_face_skin_fits_without_resampling() {
        use crate::{HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS};

        let rig = Animation::procedural(HUMANOID_GLB, &PREVIEW_MATERIALS).unwrap();
        let face = FaceTexture::new(HUMANOID_GLB, 0..rig.bind_positions(0).count()).unwrap();
        assert!(face.texels.iter().flatten().count() > 1_000);
        let hair = vec![19; short_hair_texture::WIDTH * short_hair_texture::HEIGHT * 4];
        let rows = static_atlas_rows(&hair).unwrap();
        let mut png = png::Decoder::new(Cursor::new(PNG)).read_info().unwrap();
        for row in rows.chunks_exact(ATLAS_WIDTH * 4) {
            let source = png.next_row().unwrap().unwrap();
            assert_eq!(
                &row[short_hair_texture::WIDTH * 4..],
                &source.data()[..SKIN_SIZE * 4]
            );
        }
    }
}
