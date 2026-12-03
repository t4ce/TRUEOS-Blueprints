use std::{collections::HashMap, ops::Range};

use glam::{Vec2, Vec3};

use crate::mesh::Mesh;

use super::hybrid_skin::SkinVertexLayout;

#[cfg(test)]
use super::hybrid_skin::{POSITION_BYTES, VERTEX_BYTES};

const SHORTEST_CUFF: f32 = 0.115;
const LONGEST_CUFF: f32 = 0.780;

pub(super) struct Socks {
    body_start: usize,
    vertex_base: u32,
    cuff: f32,
    heights: Vec<f32>,
    candidates: Vec<Triangle>,
    patched: Vec<usize>,
    covered_vertices: Vec<(u32, u32)>,
    cuts: Vec<Cut>,
    extra_indices: Vec<u8>,
    vertex_capacity: usize,
    index_capacity: usize,
}

#[derive(Clone, Copy)]
struct Triangle {
    index: usize,
    rendered: [u32; 3],
    sources: [u32; 3],
    heights: [f32; 3],
}

struct Cut {
    endpoints: [u32; 2],
    sources: [u32; 2],
    t: f32,
}

impl Socks {
    #[cfg(target_os = "trueos")]
    pub(super) fn new(
        mesh: &Mesh,
        bind: Vec<Vec3>,
        compact_indices: &[u32],
        vertex_base: u32,
    ) -> Self {
        Self::with_body(
            mesh,
            mesh.material_vertices[1].start,
            mesh.material_triangles[1].clone(),
            bind,
            compact_indices,
            vertex_base,
        )
    }

    fn with_body(
        mesh: &Mesh,
        body_start: usize,
        body_triangles: Range<usize>,
        bind: Vec<Vec3>,
        compact_indices: &[u32],
        vertex_base: u32,
    ) -> Self {
        let heights: Vec<_> = bind.into_iter().map(|position| position.y).collect();
        let source = mesh.indices.as_chunks::<3>().0;
        let rendered = compact_indices.as_chunks::<3>().0;
        let nails = mesh.white_nail_triangles();
        let candidates: Vec<_> = body_triangles
            .filter(|&index| !nails.contains(&index) && !mesh.is_back_hair_skin_triangle(index))
            .filter_map(|index| {
                let sources = source[index];
                let heights = sources.map(|vertex| heights[vertex as usize - body_start]);
                heights
                    .iter()
                    .any(|&height| height <= LONGEST_CUFF)
                    .then(|| Triangle {
                        index,
                        rendered: rendered[index],
                        sources,
                        heights,
                    })
            })
            .collect();
        let (vertex_capacity, index_capacity) = capacities(&candidates);
        Self {
            body_start,
            vertex_base,
            cuff: f32::NEG_INFINITY,
            heights,
            candidates,
            patched: Vec::new(),
            covered_vertices: Vec::new(),
            cuts: Vec::with_capacity(vertex_capacity / 2),
            extra_indices: Vec::with_capacity(index_capacity * size_of::<u32>()),
            vertex_capacity,
            index_capacity,
        }
    }

    pub(super) fn vertex_capacity(&self) -> usize {
        self.vertex_capacity
    }

    pub(super) fn index_capacity(&self) -> usize {
        self.index_capacity
    }

    pub(super) fn active(&self) -> bool {
        !self.covered_vertices.is_empty()
    }

    pub(super) fn covers(&self, source: usize) -> bool {
        source
            .checked_sub(self.body_start)
            .and_then(|index| self.heights.get(index))
            .is_some_and(|&height| height <= self.cuff)
    }

    pub(super) fn clear(&mut self, indices: &mut [u8]) {
        self.cuff = f32::NEG_INFINITY;
        for slot in self.patched.drain(..) {
            let triangle = self.candidates[slot];
            replace(indices, triangle.index, triangle.rendered);
        }
        self.covered_vertices.clear();
        self.cuts.clear();
        self.extra_indices.clear();
    }

    pub(super) fn set_length(&mut self, length: f32, indices: &mut [u8]) {
        let cuff = SHORTEST_CUFF + (LONGEST_CUFF - SHORTEST_CUFF) * length.clamp(0.0, 1.0);
        if cuff == self.cuff {
            return;
        }
        self.clear(indices);
        self.cuff = cuff;

        let mut marked = vec![false; self.vertex_base as usize];
        let mut edges = HashMap::new();
        for (slot, &triangle) in self.candidates.iter().enumerate() {
            let white = triangle.heights.map(|height| height <= cuff);
            if white == [false; 3] {
                continue;
            }
            for ((index, source), covered) in triangle
                .rendered
                .into_iter()
                .zip(triangle.sources)
                .zip(white)
            {
                if covered && !std::mem::replace(&mut marked[index as usize], true) {
                    self.covered_vertices.push((index, source));
                }
            }
            if white == [true; 3] {
                continue;
            }

            // Rotate the winding until A is the only corner on its side of the cuff.
            let a = if white[1] == white[2] {
                0
            } else if white[0] == white[2] {
                1
            } else {
                2
            };
            let b = (a + 1) % 3;
            let c = (a + 2) % 3;
            let mut edge = |from, to| {
                let cut = cut_edge(triangle, from, to, cuff);
                let index = *edges.entry(cut.endpoints).or_insert_with(|| {
                    let index = self.vertex_base + 2 * self.cuts.len() as u32;
                    self.cuts.push(cut);
                    index
                });
                [index, index + 1]
            };
            let ab = edge(a, b);
            let ac = edge(a, c);
            let lone = usize::from(white[a]);
            let pair = usize::from(white[b]);
            let rendered = triangle.rendered;
            self.extra_indices.extend(
                [
                    ab[pair],
                    rendered[b],
                    rendered[c],
                    ab[pair],
                    rendered[c],
                    ac[pair],
                ]
                .into_iter()
                .flat_map(u32::to_le_bytes),
            );
            let first = [rendered[a], ab[lone], ac[lone]];
            replace(indices, triangle.index, first);
            self.patched.push(slot);
        }
        debug_assert!(2 * self.cuts.len() <= self.vertex_capacity);
        debug_assert!(self.extra_indices.len() <= self.index_capacity * size_of::<u32>());
    }

    pub(super) fn append(
        &self,
        mut shade: impl FnMut(usize) -> [f32; 2],
        layout: SkinVertexLayout<'_>,
        clip_position: impl Fn(usize) -> Vec3,
        vertices: &mut Vec<u8>,
        indices: &mut Vec<u8>,
    ) {
        if !self.active() {
            return;
        }
        debug_assert_eq!(
            vertices.len(),
            layout.byte_offset(self.vertex_base as usize)
        );
        // Generate the cuff before replacing UVs. Skin-side cuts still need
        // both original endpoints' UVs, including those covered by the sock.
        for &Cut {
            endpoints,
            sources,
            t,
        } in &self.cuts
        {
            let [a, b] = std::array::from_fn(|end| {
                read_vertex_at(vertices, endpoints[end] as usize, layout, || {
                    clip_position(sources[end] as usize)
                })
            });
            let skin = std::array::from_fn::<_, 5, _>(|i| (a[i] + (b[i] - a[i]) * t).to_le_bytes());
            let [from, to] = sources.map(|source| Vec2::from_array(shade(source as usize)));
            let cloth = (from + (to - from) * t).to_array().map(f32::to_le_bytes);
            vertices.extend_from_slice(skin.as_flattened());
            vertices.extend_from_slice(skin[..3].as_flattened());
            vertices.extend_from_slice(cloth.as_flattened());
        }
        // The packed Body Skin vertices are shared only with triangles on
        // their side of the cuff after clipping.
        for &(index, source) in &self.covered_vertices {
            let index = index as usize;
            let start = layout.byte_offset(index + 1) - 2 * size_of::<f32>();
            let cloth = shade(source as usize).map(f32::to_le_bytes);
            vertices[start..][..2 * size_of::<f32>()].copy_from_slice(cloth.as_flattened());
        }
        indices.extend_from_slice(&self.extra_indices);
    }
}

fn cut_edge(triangle: Triangle, mut a: usize, mut b: usize, cuff: f32) -> Cut {
    // Order by height so duplicated UV seams interpolate positions identically.
    if triangle.heights[a] > triangle.heights[b] {
        std::mem::swap(&mut a, &mut b);
    }
    let endpoints = [a, b].map(|i| triangle.rendered[i]);
    let [from, to] = [a, b].map(|i| triangle.heights[i]);
    let t = (cuff - from) / (to - from);
    let sources = [a, b].map(|i| triangle.sources[i]);
    Cut {
        endpoints,
        sources,
        t,
    }
}

fn capacities(triangles: &[Triangle]) -> (usize, usize) {
    let mut events = Vec::new();
    for triangle in triangles {
        let height = Vec3::from_array(triangle.heights);
        let low = height.min_element();
        let high = height.max_element();
        if low < high && high > SHORTEST_CUFF {
            events.extend([(low, 1), (high, -1)]);
        }
    }
    events.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut mixed = 0;
    let mut max_mixed = 0;
    for (height, change) in events {
        if height > LONGEST_CUFF {
            break;
        }
        mixed += change;
        max_mixed = max_mixed.max(mixed as usize);
    }
    // A cut triangle adds at most two copies of each of two cut edges and two triangles.
    (4 * max_mixed, 6 * max_mixed)
}

fn replace(indices: &mut [u8], index: usize, triangle: [u32; 3]) {
    let triangles = indices.as_chunks_mut::<12>().0;
    triangles[index].copy_from_slice(triangle.map(u32::to_le_bytes).as_flattened());
}

fn read_vertex_at(
    vertices: &[u8],
    index: usize,
    layout: SkinVertexLayout<'_>,
    clip_position: impl FnOnce() -> Vec3,
) -> [f32; 5] {
    let bytes = &vertices[layout.byte_offset(index)..layout.byte_offset(index + 1)];
    let words = bytes.as_chunks::<4>().0;
    if layout.has_gpu_position(index) {
        let [x, y, z] = clip_position().to_array();
        [
            x,
            y,
            z,
            f32::from_le_bytes(words[0]),
            f32::from_le_bytes(words[1]),
        ]
    } else {
        std::array::from_fn(|i| f32::from_le_bytes(words[i]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, mesh};

    fn read_vertex(vertices: &[u8], index: u32) -> [f32; 5] {
        read_vertex_at(
            vertices,
            index as usize,
            SkinVertexLayout::default(),
            || unreachable!(),
        )
    }

    #[test]
    fn rolled_socks_split_body_triangles_without_holes_or_mixed_uvs() -> anyhow::Result<()> {
        let humanoid = gltf::Gltf::from_slice(HUMANOID_GLB)?;
        let primitive = |name| {
            humanoid
                .meshes()
                .flat_map(|mesh| mesh.primitives())
                .find(|primitive| primitive.material().name() == Some(name))
                .unwrap()
        };
        let face = primitive(mesh::FACE_MATERIAL);
        let body = primitive(mesh::BODY_MATERIAL);
        let body_start = face.get(&gltf::Semantic::Positions).unwrap().count();
        let body_triangle_start = face.indices().unwrap().count() / 3;
        let body_triangles =
            body_triangle_start..body_triangle_start + body.indices().unwrap().count() / 3;
        let bind: Vec<_> = body
            .reader(|_| humanoid.blob.as_deref())
            .read_positions()
            .unwrap()
            .map(Vec3::from_array)
            .collect();
        let mesh = mesh::prepare(HUMANOID_GLB, 640, 480)?;
        let (mut sources, mut compact, [_, nail_start]) = mesh.compact_vertices(true);
        let nails = mesh.white_nail_triangles();
        sources.truncate(nail_start);
        compact.drain(nails.start * 3..nails.end * 3);
        let mut socks = Socks::with_body(
            &mesh,
            body_start,
            body_triangles,
            bind.clone(),
            &compact,
            sources.len() as u32,
        );
        let mut vertices =
            Vec::with_capacity((sources.len() + socks.vertex_capacity()) * VERTEX_BYTES);
        let mut indices = Vec::with_capacity((compact.len() + socks.index_capacity()) * 4);
        indices.extend(compact.iter().flat_map(|index| index.to_le_bytes()));
        let pristine_indices = indices.clone();
        let skin = [0.70, 0.80];
        let cloth = |source: usize| [0.20 + (source % 17) as f32 * 0.01, 0.30];
        let toes = mesh.white_nail_outlines()?[mesh::FINGERNAIL_COUNT][0];
        for source in &sources {
            let position = source
                .checked_sub(body_start)
                .and_then(|index| bind.get(index))
                .copied()
                .unwrap_or(Vec3::ZERO);
            vertices.extend(
                position
                    .to_array()
                    .into_iter()
                    .chain(skin)
                    .flat_map(f32::to_le_bytes),
            );
        }
        let buffers = (vertices.as_ptr(), indices.as_ptr());
        let pristine = vertices.clone();
        let mut candidate_rows = vec![false; compact.len() / 3];
        for candidate in &socks.candidates {
            candidate_rows[candidate.index] = true;
        }
        socks.append(
            cloth,
            SkinVertexLayout::default(),
            |_| unreachable!(),
            &mut vertices,
            &mut indices,
        );
        assert_eq!(vertices.len(), sources.len() * VERTEX_BYTES);
        assert_eq!(indices.len(), compact.len() * 4);
        assert!(!socks.active());
        for step in (0..=10).chain([0]) {
            vertices.truncate(sources.len() * VERTEX_BYTES);
            vertices.copy_from_slice(&pristine);
            indices.truncate(compact.len() * 4);
            socks.set_length(step as f32 * 0.1, &mut indices);
            assert!(socks.active());
            assert!(socks.covers(toes));
            let packed_indices = (step == 5).then(|| indices.clone());
            socks.append(
                cloth,
                SkinVertexLayout::default(),
                |_| unreachable!(),
                &mut vertices,
                &mut indices,
            );
            assert_eq!(buffers, (vertices.as_ptr(), indices.as_ptr()));
            if let Some(mut packed_indices) = packed_indices {
                assert!(!socks.cuts.is_empty());
                let mut offsets = vec![0];
                let mut packed = Vec::new();
                for (index, row) in pristine.as_chunks::<VERTEX_BYTES>().0.iter().enumerate() {
                    let start = if index % 2 == 0 { POSITION_BYTES } else { 0 };
                    packed.extend_from_slice(&row[start..]);
                    offsets.push(packed.len());
                }
                let layout = SkinVertexLayout::from_test_offsets(&offsets);
                socks.append(
                    cloth,
                    layout,
                    |source| bind[source - body_start],
                    &mut packed,
                    &mut packed_indices,
                );
                assert_eq!(packed_indices, indices);
                assert_eq!(packed.len() + layout.omitted_bytes(), vertices.len());
                for index in 0..vertices.len() / VERTEX_BYTES {
                    let ordinary = read_vertex(&vertices, index as u32);
                    let restored = read_vertex_at(&packed, index, layout, || {
                        Vec3::from_slice(&read_vertex(&pristine, index as u32))
                    });
                    assert_eq!(restored, ordinary);
                }
            }
            let position = |index| Vec3::from_slice(&read_vertex(&vertices, index));
            let normal = |triangle: [u32; 3]| {
                let [a, b, c] = triangle.map(position);
                (b - a).cross(c - a)
            };
            let triangles: Vec<_> = indices
                .as_chunks::<12>()
                .0
                .iter()
                .map(|bytes| {
                    std::array::from_fn(|i| u32::from_le_bytes(bytes.as_chunks::<4>().0[i]))
                })
                .collect();
            let original = compact.as_chunks::<3>().0;
            let matches_uv =
                |triangle: [u32; 3]| triangle.map(|index| read_vertex(&vertices, index)[4] == 0.30);
            for (cut, edge) in socks.cuts.iter().enumerate() {
                let [a, b] = edge.sources.map(|source| cloth(source as usize)[0]);
                let vertex = read_vertex(&vertices, socks.vertex_base + 2 * cut as u32 + 1);
                assert!((vertex[3] - (a + (b - a) * edge.t)).abs() < 1e-6);
            }
            for (&triangle, &candidate) in original.iter().zip(&candidate_rows) {
                if !candidate {
                    assert_eq!(matches_uv(triangle), [false; 3]);
                }
            }
            let mut extras = triangles[original.len()..].iter().copied();
            for candidate in &socks.candidates {
                let covered = candidate.heights.map(|height| height <= socks.cuff);
                let base = triangles[candidate.index];
                if covered == [false; 3] {
                    assert_eq!(base, candidate.rendered);
                    assert_eq!(matches_uv(base), [false; 3]);
                    continue;
                }
                let mut whole = normal(base);
                let material = matches_uv(base);
                assert!(material == [true; 3] || material == [false; 3]);
                if covered != [true; 3] {
                    for extra in extras.by_ref().take(2) {
                        assert_eq!(matches_uv(extra), [!material[0]; 3]);
                        whole += normal(extra);
                    }
                } else {
                    assert_eq!(material, [true; 3]);
                }
                assert!(whole.abs_diff_eq(normal(candidate.rendered), 2e-7));
            }
            assert!(extras.next().is_none());
            assert!(!socks.covers(0));
            assert!(!socks.patched.is_empty());
        }
        vertices.truncate(pristine.len());
        vertices.copy_from_slice(&pristine);
        indices.truncate(pristine_indices.len());
        socks.clear(&mut indices);
        assert!(!socks.active());
        assert!(!socks.covers(toes));
        socks.append(
            cloth,
            SkinVertexLayout::default(),
            |_| unreachable!(),
            &mut vertices,
            &mut indices,
        );
        assert_eq!(vertices, pristine);
        assert_eq!(indices, pristine_indices);
        socks.set_length(0.0, &mut indices);
        assert!(socks.active());
        socks.clear(&mut indices);
        assert_eq!(indices, pristine_indices);
        Ok(())
    }
}
