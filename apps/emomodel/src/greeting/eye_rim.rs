use std::{collections::HashMap, ops::Range};

use anyhow::{Context, Result, ensure};
use glam::{Vec2, Vec3};

use crate::mesh::FACE_MATERIAL;

// One authored boundary vertex per eye, in EyeR then EyeL order.
const SEEDS: [usize; 2] = [1756, 1763];
const UPPER_SEGMENTS: f32 = 5.0;
const LOWER_SEGMENTS: f32 = 10.0;
const WHITE_RADIUS: f32 = 0.00028;
const FADE_RADIUS: f32 = 0.00372;
const STRENGTH: f32 = 0.87;

pub(super) struct EyeRim {
    segments: Vec<[Vec3; 2]>,
    upper_edges: usize,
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
        // The nearest edge determines which lid and how far along it the sample lies.
        let mut nearest = FADE_RADIUS * FADE_RADIUS;
        let mut closest = None;
        for (index, &[start, end]) in self.segments.iter().enumerate() {
            let edge = end - start;
            let relative = bind_position - start;
            let t = (relative.dot(edge) / edge.length_squared()).clamp(0.0, 1.0);
            let distance_squared = (relative - t * edge).length_squared();
            if distance_squared < nearest {
                nearest = distance_squared;
                closest = Some((index, t));
            }
        }
        let Some((index, t)) = closest else {
            return 0.0;
        };
        let (start, end, extent) = if index < self.upper_edges {
            (0, self.upper_edges, UPPER_SEGMENTS)
        } else {
            (self.upper_edges, self.segments.len(), LOWER_SEGMENTS)
        };
        let progress = (index - start) as f32 + t;
        let from_corner = progress.min((end - start) as f32 - progress);
        let along_lid = fade_out(from_corner / extent);
        let across_skin = fade_out((nearest.sqrt() - WHITE_RADIUS) / (FADE_RADIUS - WHITE_RADIUS));
        STRENGTH * along_lid * across_skin
    }
}

fn fade_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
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
        let mut points = Vec::new();
        let mut current = first;
        let mut previous = None;
        loop {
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
                points.len() < positions.len()
                    && positions[current].x * side > 0.0
                    && positions[current].z < -0.04,
                "unexpected eye rim boundary"
            );
            points.push(positions[current]);
            if next == first {
                break;
            }
            previous = Some(current);
            current = next;
        }
        ensure!(points.len() >= 4, "incomplete eye rim boundary");

        // Match the HTML study: start at the inside extreme and traverse the
        // higher path to the outside extreme before returning along the lower lid.
        let mut inner = 0;
        let mut outer = 0;
        for (index, point) in points.iter().enumerate().skip(1) {
            if point.x * side < points[inner].x * side {
                inner = index;
            }
            if point.x * side > points[outer].x * side {
                outer = index;
            }
        }
        let outer = (outer + points.len() - inner) % points.len();
        points.rotate_left(inner);
        let chord = points[outer] - points[0];
        ensure!(
            outer > 1 && outer + 1 < points.len() && chord.x != 0.0,
            "eye rim has no distinct lid paths"
        );
        let height_above_chord = |path: &[Vec3]| {
            path.iter()
                .map(|&point| {
                    let offset = point - points[0];
                    offset.y - (offset.x / chord.x) * chord.y
                })
                .sum::<f32>()
                / path.len() as f32
        };
        let upper_edges =
            if height_above_chord(&points[1..outer]) >= height_above_chord(&points[outer + 1..]) {
                outer
            } else {
                points[1..].reverse();
                points.len() - outer
            };
        let segments: Vec<_> = points
            .iter()
            .copied()
            .zip(points.iter().copied().cycle().skip(1))
            .map(|(a, b)| [a, b])
            .collect();
        let bounds: Vec<_> = segments
            .iter()
            .map(|&[a, b]| [a.min(b) - FADE_RADIUS, a.max(b) + FADE_RADIUS])
            .collect();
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
            upper_edges,
            triangles: nearby,
        })
    };
    Ok([build(SEEDS[0], 1.0)?, build(SEEDS[1], -1.0)?])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{AUTHORED_FACE_TRIANGLES, AUTHORED_FACE_VERTICES};

    #[test]
    fn embedded_eye_rims_match_the_corner_tint_study() {
        let vertices = 10..10 + AUTHORED_FACE_VERTICES;
        let triangles = 20..20 + AUTHORED_FACE_TRIANGLES;
        let rims = load(crate::HUMANOID_GLB, vertices.clone(), triangles.clone()).unwrap();
        for (index, rim) in rims.iter().enumerate() {
            let count = rim.segments.len();
            assert_eq!(count, 48);
            assert_eq!(rim.upper_edges, 23);
            let inner = rim.segments[0][0];
            let outer = rim.segments[rim.upper_edges][0];
            for &[point, _] in &rim.segments {
                assert!(point.x.abs() >= inner.x.abs() && point.x.abs() <= outer.x.abs());
            }
            assert_eq!(rim.white_amount(inner), STRENGTH);
            assert_eq!(rim.white_amount(outer), STRENGTH);
            let out = Vec3::X * outer.x.signum();
            let half_fade = (WHITE_RADIUS + FADE_RADIUS) * 0.5;
            assert!((rim.white_amount(outer + out * half_fade) - STRENGTH * 0.5).abs() < 1e-5);
            assert!(rim.white_amount(outer + out * FADE_RADIUS) < 1e-5);
            for [first, next] in (0..count).map(|i| [i, (i + 1) % count]) {
                let [a, b] = rim.segments[first];
                assert_eq!(b, rim.segments[next][0]);
                assert_eq!(a.x.is_sign_negative(), index == 1);
                assert_eq!(rim.white_amount(a + Vec3::Y * 0.1), 0.0);
            }
            for (lid, extent) in [
                (&rim.segments[..rim.upper_edges], UPPER_SEGMENTS),
                (&rim.segments[rim.upper_edges..], LOWER_SEGMENTS),
            ] {
                for (edge, &[a, b]) in lid.iter().enumerate() {
                    let from_corner = edge.min(lid.len() - 1 - edge) as f32 + 0.5;
                    let expected = STRENGTH * fade_out(from_corner / extent);
                    assert!((rim.white_amount(a.lerp(b, 0.5)) - expected).abs() < 0.0005);
                }
            }
            assert!(rim.triangles.iter().all(|triangle| {
                triangles.contains(&triangle.index)
                    && triangle
                        .sources
                        .iter()
                        .all(|source| vertices.contains(source))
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
