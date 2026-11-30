use anyhow::{Context, Result, ensure};
use glam::Vec3;
use std::collections::{BTreeMap, HashMap};

const POSITION_WELD_SCALE: f32 = 1_000_000.0;

pub(super) fn back_hair_mask(primitive: &gltf::Primitive<'_>, blob: &[u8]) -> Result<Vec<bool>> {
    let reader = primitive
        .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
    let positions: Vec<_> = reader
        .read_positions()
        .context("missing hair positions")?
        .map(Vec3::from_array)
        .collect();
    let indices: Vec<_> = reader
        .read_indices()
        .context("missing hair triangles")?
        .into_u32()
        .map(|index| index as usize)
        .collect();
    let (triangles, remainder) = indices.as_chunks::<3>();
    ensure!(remainder.is_empty(), "incomplete hair triangle");
    ensure!(
        triangles
            .iter()
            .flatten()
            .all(|&index| index < positions.len()),
        "hair triangle outside its vertex range"
    );
    ensure!(
        positions.iter().all(|p| p.is_finite()),
        "nonfinite hair position"
    );

    let mut replaced = vec![false; triangles.len()];
    let islands = welded_islands(&positions, triangles);
    for island in islands.values() {
        let minimum = island
            .iter()
            .flat_map(|&triangle| triangles[triangle])
            .fold(Vec3::splat(f32::INFINITY), |min, vertex| {
                min.min(positions[vertex])
            });
        // In AvatarSample_B, Y is up and +Z is behind the face. Only the long
        // back locks reach below Y=1 entirely behind the model's origin plane.
        if minimum.y < 1.0 && minimum.z > 0.0 {
            for &triangle in island {
                replaced[triangle] = true;
            }
        }
    }
    Ok(replaced)
}

fn welded_islands(positions: &[Vec3], triangles: &[[usize; 3]]) -> BTreeMap<usize, Vec<usize>> {
    let mut parents: Vec<_> = (0..positions.len()).collect();
    let mut welded = HashMap::with_capacity(positions.len());
    for (vertex, &position) in positions.iter().enumerate() {
        // The exported surface has coincident splits along its UV and normal seams.
        let key = (position * POSITION_WELD_SCALE)
            .round()
            .as_ivec3()
            .to_array();
        let first = *welded.entry(key).or_insert(vertex);
        join(&mut parents, first, vertex);
    }
    for &[a, b, c] in triangles {
        join(&mut parents, a, b);
        join(&mut parents, a, c);
    }
    let mut islands = BTreeMap::<_, Vec<_>>::new();
    for (triangle, &[a, _, _]) in triangles.iter().enumerate() {
        islands
            .entry(root(&mut parents, a))
            .or_default()
            .push(triangle);
    }
    islands
}

fn root(parents: &mut [usize], mut vertex: usize) -> usize {
    while vertex != parents[vertex] {
        parents[vertex] = parents[parents[vertex]];
        vertex = parents[vertex];
    }
    vertex
}

fn join(parents: &mut [usize], a: usize, b: usize) {
    let a = root(parents, a);
    let b = root(parents, b);
    parents[a.max(b)] = a.min(b);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_mesh_has_no_baked_long_back_hair() {
        let asset = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let primitive = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(crate::mesh::HAIR_MATERIAL))
            .unwrap();
        let blob = asset.blob.as_deref().unwrap();
        let mask = back_hair_mask(&primitive, blob).unwrap();
        assert_eq!(mask.len(), primitive.indices().unwrap().count() / 3);
        assert!(mask.into_iter().all(|replaced| !replaced));
    }
}
