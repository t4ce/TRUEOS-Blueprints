use anyhow::{Context, Result, ensure};

use crate::{
    cutout::Cutout,
    mesh::{HAIR_MATERIAL, is_hair_accessory_triangle},
};

const MASK: &[u8] = include_bytes!("../../assets/AvatarSample_B-short-hair-cutout.bin");

pub(super) struct ShortHairCutout {
    pub(super) omitted: Vec<u32>,
    pub(super) geometry: Cutout,
}

impl ShortHairCutout {
    pub(super) fn load(glb: &[u8]) -> Result<Self> {
        let (header, rest) = MASK
            .split_first_chunk::<8>()
            .context("missing short-hair cutout header")?;
        let source_count = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let omit_count = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        ensure!(
            (1..=source_count).contains(&omit_count),
            "invalid short-hair cutout triangle count"
        );
        let (omitted, geometry) = rest
            .split_at_checked(omit_count.checked_mul(4).context("short-hair mask size")?)
            .context("truncated short-hair cutout mask")?;
        let omitted: Vec<_> = omitted
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        ensure!(
            omitted.windows(2).all(|pair| pair[0] < pair[1])
                && omitted.iter().all(|&index| {
                    (index as usize) < source_count && !is_hair_accessory_triangle(index as usize)
                }),
            "invalid short-hair cutout source triangles"
        );
        let asset = gltf::Gltf::from_slice(glb).context("parse the short-hair cutout mesh")?;
        let blob = asset.blob.as_deref().context("mesh has no BIN chunk")?;
        let hair = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|part| part.material().name() == Some(HAIR_MATERIAL))
            .context("missing the short-hair cutout primitive")?;
        let indices: Vec<_> = hair
            .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob))
            .read_indices()
            .context("missing short-hair cutout indices")?
            .into_u32()
            .collect();
        let (triangles, tail) = indices.as_chunks::<3>();
        ensure!(
            tail.is_empty() && triangles.len() == source_count,
            "short-hair cutout does not match the mesh"
        );
        let geometry = Cutout::read(
            geometry,
            omitted.iter().map(|&index| triangles[index as usize]),
            0,
        )?;
        Ok(Self { omitted, geometry })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, mesh};

    #[test]
    fn cutout_replaces_only_its_source_hair_triangles() {
        let mask = ShortHairCutout::load(HUMANOID_GLB).unwrap();
        let prepare = |omitted: &[u32]| {
            mesh::prepare_materials(
                HUMANOID_GLB,
                640,
                560,
                &mesh::PREVIEW_MATERIALS,
                true,
                omitted,
            )
            .unwrap()
        };
        let solid = prepare(&[]);
        let clipped = prepare(&mask.omitted);
        assert_eq!(clipped.vertex_count(), solid.vertex_count());
        assert_eq!(
            clipped.hair_triangle_count + mask.omitted.len(),
            solid.hair_triangle_count
        );
        let first_hair = solid.indices.len() - solid.hair_triangle_count * 3;
        assert_eq!(clipped.indices[..first_hair], solid.indices[..first_hair]);
        let hair = &solid.indices.as_chunks::<3>().0[first_hair / 3..];
        let visible: Vec<_> = hair
            .iter()
            .enumerate()
            .filter(|&(index, _)| {
                let source = (index + mesh::HAIR_ACCESSORY_TRIANGLES) as u32;
                mask.omitted.binary_search(&source).is_err()
            })
            .flat_map(|(_, triangle)| triangle)
            .copied()
            .collect();
        assert_eq!(clipped.indices[first_hair..], visible);
        assert!(mask.geometry.len() > 0);
        assert!(
            mask.geometry
                .vertices_at(|_| [0.0; 3])
                .all(|(_, uv)| { crate::short_hair_texture::texel(uv).is_some() })
        );
    }
}
