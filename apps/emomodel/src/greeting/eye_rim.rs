use std::{collections::HashMap, ops::Range};

use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};

use crate::mesh::FACE_MATERIAL;

const RIM_EDGES: usize = 27;
// One authored boundary vertex per eye, in EyeR then EyeL order.
const SEEDS: [usize; 2] = [1756, 1763];
const WHITE_RADIUS: f32 = 0.00035;
const FADE_RADIUS: f32 = 0.0019;

pub(super) struct EyeRim {
    segments: [[Vec3; 2]; RIM_EDGES],
    pub(super) triangles: Vec<RimTriangle>,
}

pub(super) struct RimTriangle {
    pub(super) index: usize,
    pub(super) sources: [usize; 3],
    pub(super) uv: [Vec2; 3],
    pub(super) positions: [Vec3; 3],
}

impl EyeRim {
    pub(super) fn white_amount(&self, bind_position: Vec3) -> f32 {
        let distance_squared = self
            .segments
            .iter()
            .map(|&[start, end]| {
                let edge = end - start;
                let progress =
                    ((bind_position - start).dot(edge) / edge.length_squared()).clamp(0.0, 1.0);
                bind_position.distance_squared(start + progress * edge)
            })
            .fold(f32::INFINITY, f32::min);
        let fade = ((distance_squared.sqrt() - WHITE_RADIUS) / (FADE_RADIUS - WHITE_RADIUS))
            .clamp(0.0, 1.0);
        1.0 - fade * fade * (3.0 - 2.0 * fade)
    }
}

pub(super) fn load(
    glb: &[u8],
    face_vertices: Range<usize>,
    face_triangles: Range<usize>,
) -> Result<[EyeRim; 2]> {
    let asset = gltf::Gltf::from_slice(glb).context("parse eye rim mesh")?;
    let blob = asset.blob.as_deref().context("missing eye rim mesh data")?;
    let primitive = asset
        .meshes()
        .flat_map(|mesh| mesh.primitives())
        .find(|primitive| primitive.material().name() == Some(FACE_MATERIAL))
        .context("missing eye rim face material")?;
    ensure!(
        primitive.mode() == gltf::mesh::Mode::Triangles,
        "expected eye rim face triangles"
    );
    let reader = primitive
        .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
    let positions: Vec<_> = reader
        .read_positions()
        .context("missing eye rim face positions")?
        .map(Vec3::from_array)
        .collect();
    let uvs: Vec<_> = reader
        .read_tex_coords(0)
        .context("missing eye rim face UVs")?
        .into_f32()
        .map(Vec2::from_array)
        .collect();
    let indices: Vec<_> = reader
        .read_indices()
        .context("missing eye rim face indices")?
        .into_u32()
        .collect();
    let (triangles, remainder) = indices.as_chunks::<3>();
    ensure!(
        positions.len() == face_vertices.len()
            && uvs.len() == positions.len()
            && positions.iter().all(|position| position.is_finite())
            && uvs.iter().all(|uv| uv.is_finite())
            && !triangles.is_empty()
            && triangles.len() == face_triangles.len()
            && remainder.is_empty()
            && indices
                .iter()
                .all(|&index| (index as usize) < positions.len()),
        "invalid eye rim face vertex or triangle layout"
    );

    // Skin and the eye overlays share position accessors. Only skin triangles
    // participate in adjacency, so the aperture stays open in this topology.
    let mut welds = HashMap::new();
    let mut owners = vec![None; positions.len()];
    for &source in &indices {
        let index = source as usize;
        let key = positions[index]
            .to_array()
            .map(|component| (component * 1_000_000.0).round() as i32);
        owners[index] = Some(*welds.entry(key).or_insert(index));
    }
    let mut counts = HashMap::<[usize; 2], usize>::new();
    for triangle in triangles {
        let [a, b, c] = triangle.map(|index| owners[index as usize].unwrap());
        if a == b || b == c || c == a {
            continue;
        }
        for [start, end] in [[a, b], [b, c], [c, a]] {
            *counts.entry([start.min(end), start.max(end)]).or_default() += 1;
        }
    }
    let mut neighbors = vec![Vec::new(); positions.len()];
    for ([start, end], count) in counts {
        if count == 1 {
            neighbors[start].push(end);
            neighbors[end].push(start);
        }
    }

    let build = |seed: usize, side: f32| -> Result<_> {
        let first = owners
            .get(seed)
            .copied()
            .flatten()
            .context("missing eye rim seed")?;
        let mut segments = [[Vec3::ZERO; 2]; RIM_EDGES];
        let mut current = first;
        let mut previous = None;
        for (index, segment) in segments.iter_mut().enumerate() {
            let &[a, b] = neighbors[current].as_slice() else {
                anyhow::bail!("eye rim is not a single closed boundary");
            };
            let next = if previous == Some(a) {
                b
            } else if previous == Some(b) {
                a
            } else {
                a.min(b)
            };
            ensure!(
                (next == first) == (index + 1 == RIM_EDGES)
                    && positions[current].x * side > 0.0
                    && positions[current].z < -0.04,
                "unexpected eye rim boundary"
            );
            *segment = [positions[current], positions[next]];
            previous = Some(current);
            current = next;
        }

        let pad = Vec3::splat(FADE_RADIUS);
        let bounds = segments.map(|[a, b]| [a.min(b) - pad, a.max(b) + pad]);
        let nearby = triangles
            .iter()
            .enumerate()
            .filter_map(|(index, triangle)| {
                let sources = triangle.map(|index| index as usize);
                let [a, b, c] = sources.map(|index| positions[index]);
                let min = a.min(b).min(c);
                let max = a.max(b).max(c);
                bounds
                    .iter()
                    .any(|&[lower, upper]| min.cmple(upper).all() && max.cmpge(lower).all())
                    .then(|| RimTriangle {
                        index: face_triangles.start + index,
                        sources: sources.map(|source| face_vertices.start + source),
                        uv: sources.map(|index| uvs[index]),
                        positions: [a, b, c],
                    })
            })
            .collect::<Vec<_>>();
        ensure!(!nearby.is_empty(), "missing triangles next to the eye rim");
        Ok(EyeRim {
            segments,
            triangles: nearby,
        })
    };
    Ok([build(SEEDS[0], 1.0)?, build(SEEDS[1], -1.0)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_eye_rims_follow_two_closed_skin_apertures() {
        let rims = load(crate::HUMANOID_GLB, 10..4181, 20..3466).unwrap();
        for (index, rim) in rims.iter().enumerate() {
            for [first, next] in (0..RIM_EDGES).map(|i| [i, (i + 1) % RIM_EDGES]) {
                let [a, b] = rim.segments[first];
                assert_eq!(b, rim.segments[next][0]);
                assert_eq!(a.x.is_sign_negative(), index == 1);
                assert_eq!(rim.white_amount(a.lerp(b, 0.5)), 1.0);
                assert_eq!(rim.white_amount(a + Vec3::Y * 0.1), 0.0);
            }
            assert!(rim.triangles.iter().all(|triangle| {
                (20..3466).contains(&triangle.index)
                    && triangle
                        .sources
                        .iter()
                        .all(|source| (10..4181).contains(source))
                    && triangle.uv.iter().all(|uv| uv.is_finite())
                    && triangle
                        .positions
                        .iter()
                        .all(|position| position.is_finite())
            }));
            assert_eq!(rim.white_amount(rims[1 - index].segments[0][0]), 0.0);
        }
    }
}
