use std::{collections::HashMap, ops::Range};

use glam::{Vec2, Vec3};

use crate::mesh::Mesh;

use super::hybrid_skin::SkinVertexLayout;

#[cfg(test)]
use super::hybrid_skin::{POSITION_BYTES, VERTEX_BYTES};

const SHORTEST_CUFF: f32 = 0.115;
const LONGEST_CUFF: f32 = 0.780;

pub(super) struct Clothes {
    body_start: usize,
    vertex_base: u32,
    fit: Fit,
    bind: Vec<Vec3>,
    candidates: Vec<Triangle>,
    patched: Vec<usize>,
    covered_vertices: Vec<(u32, u32, Garment)>,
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
    garment: Garment,
}

struct Cut {
    endpoints: [u32; 2],
    sources: [u32; 2],
    t: f32,
    garment: Garment,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Garment {
    Socks,
    Top,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Fit {
    sock_cuff: Option<f32>,
    shirt: Option<ShirtFit>,
}

impl Fit {
    fn distances(self, garment: Garment, position: Vec3) -> [f32; 2] {
        match garment {
            Garment::Socks => [self.sock_cuff.map_or(-1.0, |cuff| cuff - position.y), -1.0],
            Garment::Top => self
                .shirt
                .map_or([-1.0; 2], |shirt| shirt.distances(position)),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct ArmGap {
    sleeve_end: f32,
    glove_start: f32,
}

impl ArmGap {
    fn new(center: f32, width: f32) -> Self {
        let sleeve_end = (center - width * 0.5).clamp(0.0, 1.0 - width);
        Self {
            sleeve_end,
            glove_start: sleeve_end + width,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct ShirtFit {
    gap: ArmGap,
    hem: f32,
}

impl ShirtFit {
    fn distances(self, position: Vec3) -> [f32; 2] {
        let body = shirt_body_distance(position, self.hem);
        if self.gap.sleeve_end == self.gap.glove_start {
            // The shirt and gloves form one continuous surface when the gap closes.
            [body.max(glove_distance(position, 0.0)), -1.0]
        } else {
            [
                body.min(sleeve_distance(position, self.gap.sleeve_end)),
                glove_distance(position, self.gap.glove_start),
            ]
        }
    }
}

fn shirt_body_distance(Vec3 { x, y, z }: Vec3, hem: f32) -> f32 {
    let across = x.abs();
    // The bind mesh faces -Z. The neckline rises over the shoulders and at the back.
    let shoulder = smooth((across - 0.009) / 0.075);
    let back = smooth((z + 0.023) / 0.078);
    let side = 0.62 * smooth((across - 0.025) / 0.035);
    let back = back + side * (0.57 - back);
    let collar = (1.204 + 0.025 * back + 0.042 * shoulder - y).max(2.0 * (across - 0.10));

    let across_hem = round_limit(x / (0.085 + 0.050 * hem));
    let depth = ((z + 0.012) / 0.10).clamp(-1.0, 1.0);
    let hem = 1.04 + (0.835 - 1.04) * hem + 0.018 * (across_hem * across_hem - 0.5) - 0.004 * depth;
    collar.min(y - hem)
}

fn sleeve_distance(Vec3 { x, y, z }: Vec3, length: f32) -> f32 {
    let vertical = round_limit((y - (1.207 + 0.009 * length)) / (0.034 - 0.016 * length));
    let depth = ((z - (0.017 + 0.004 * length)) / (0.036 - 0.011 * length)).clamp(-1.0, 1.0);
    0.145 + (0.535 - 0.145) * length + 0.006 * (1.0 - vertical * vertical) - 0.003 * depth - x.abs()
}

fn glove_distance(position: Vec3, cuff: f32) -> f32 {
    // Restrict the cuff to bind-space arms so the hip can never pick up glove paint.
    (-sleeve_distance(position, cuff)).min(position.y - 1.10)
}

fn smooth(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    value * value * (3.0 - 2.0 * value)
}

fn round_limit(value: f32) -> f32 {
    let magnitude = value.abs().min(1.0);
    let edge = ((magnitude - 0.8) / 0.2).max(0.0);
    (magnitude + 0.2 * edge * edge * (1.0 - edge)).copysign(value)
}

impl Clothes {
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
        let source = mesh.indices.as_chunks::<3>().0;
        let rendered = compact_indices.as_chunks::<3>().0;
        let nails = mesh.white_nail_triangles();
        let shortest = ShirtFit {
            gap: ArmGap::new(0.5, 1.0),
            hem: 0.0,
        };
        let closed = ShirtFit {
            gap: ArmGap::new(0.5, 0.0),
            hem: 1.0,
        };
        let mut top_mixed = 0;
        let mut sock_events = Vec::new();
        let candidates: Vec<_> = body_triangles
            .filter(|&index| !nails.contains(&index) && !mesh.is_back_hair_skin_triangle(index))
            .filter_map(|index| {
                let sources = source[index];
                let positions = sources.map(|vertex| bind[vertex as usize - body_start]);
                let heights = Vec3::from_array(positions.map(|position| position.y));
                let low = heights.min_element();
                let high = heights.max_element();
                let top = positions.map(|position| closed.distances(position)[0] >= 0.0);
                let garment = if low <= LONGEST_CUFF {
                    debug_assert_eq!(top, [false; 3], "sock and top share a triangle");
                    if low < high && high > SHORTEST_CUFF {
                        sock_events.extend([(low, 1), (high, -1)]);
                    }
                    Garment::Socks
                } else if top.contains(&true) {
                    let minimum = positions.map(|position| shortest.distances(position));
                    if !(0..2).any(|side| minimum.iter().all(|distances| distances[side] >= 0.0)) {
                        top_mixed += 1;
                    }
                    Garment::Top
                } else {
                    return None;
                };
                Some(Triangle {
                    index,
                    rendered: rendered[index],
                    sources,
                    garment,
                })
            })
            .collect();
        // Each boundary adds up to two pairs of cut vertices and two triangles.
        let max_splits = max_sock_cuts(sock_events) + 2 * top_mixed;
        let (vertex_capacity, index_capacity) = (4 * max_splits, 6 * max_splits);
        Self {
            body_start,
            vertex_base,
            fit: Fit::default(),
            bind,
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

    pub(super) fn socks_active(&self) -> bool {
        self.fit.sock_cuff.is_some()
    }

    pub(super) fn covers(&self, source: usize) -> bool {
        source
            .checked_sub(self.body_start)
            .and_then(|index| self.bind.get(index))
            .is_some_and(|&position| {
                [Garment::Socks, Garment::Top].into_iter().any(|garment| {
                    self.fit
                        .distances(garment, position)
                        .into_iter()
                        .any(|distance| distance >= 0.0)
                })
            })
    }

    pub(super) fn roll(
        &mut self,
        socks: f32,
        center: f32,
        width: f32,
        hem: f32,
        indices: &mut [u8],
    ) {
        self.apply(
            Fit {
                sock_cuff: Some(sock_cuff(socks)),
                shirt: Some(ShirtFit {
                    gap: ArmGap::new(center, width),
                    hem,
                }),
            },
            indices,
        );
    }

    pub(super) fn set_socks(&mut self, length: Option<f32>, indices: &mut [u8]) {
        self.apply(
            Fit {
                sock_cuff: length.map(sock_cuff),
                ..self.fit
            },
            indices,
        );
    }

    fn apply(&mut self, fit: Fit, indices: &mut [u8]) {
        if fit == self.fit {
            return;
        }
        self.fit = fit;
        for slot in self.patched.drain(..) {
            let triangle = self.candidates[slot];
            replace(indices, triangle.index, triangle.rendered);
        }
        self.covered_vertices.clear();
        self.cuts.clear();
        self.extra_indices.clear();

        let mut marked = vec![false; self.vertex_base as usize];
        let mut edges = HashMap::new();
        for (slot, &triangle) in self.candidates.iter().enumerate() {
            let distances = self.distances(triangle);
            let inside = distances.map(|side| side.map(|distance| distance >= 0.0));
            let regions: [usize; 3] = std::array::from_fn(|corner| {
                usize::from(inside[0][corner]) + 2 * usize::from(inside[1][corner])
            });
            for (corner, &region) in regions.iter().enumerate() {
                let index = triangle.rendered[corner];
                if region != 0 && !std::mem::replace(&mut marked[index as usize], true) {
                    self.covered_vertices
                        .push((index, triangle.sources[corner], triangle.garment));
                }
            }
            if regions == [regions[0]; 3] {
                continue;
            }

            // Walk the original perimeter to form the skin, sleeve and glove polygons.
            // If one edge crosses both cuffs, it leaves its starting garment first.
            let mut polygons = [[0; 5]; 3];
            let mut lengths = [0; 3];
            let mut push = |region: usize, vertex| {
                polygons[region][lengths[region]] = vertex;
                lengths[region] += 1;
            };
            for (from, region) in regions.into_iter().enumerate() {
                let to = (from + 1) % 3;
                push(region, triangle.rendered[from]);
                let boundaries = if region == 2 { [1, 0] } else { [0, 1] };
                for boundary in boundaries {
                    if inside[boundary][from] == inside[boundary][to] {
                        continue;
                    }
                    let cut = cut_edge(triangle, distances[boundary], from, to);
                    let index = *edges.entry((boundary, cut.endpoints)).or_insert_with(|| {
                        let index = self.vertex_base + 2 * self.cuts.len() as u32;
                        self.cuts.push(cut);
                        index
                    });
                    push(0, index);
                    push(boundary + 1, index + 1);
                }
            }
            let mut first = true;
            for (polygon, len) in polygons.into_iter().zip(lengths) {
                for corner in 2..len {
                    let face = [polygon[0], polygon[corner - 1], polygon[corner]];
                    if first {
                        replace(indices, triangle.index, face);
                        first = false;
                    } else {
                        self.extra_indices
                            .extend(face.into_iter().flat_map(u32::to_le_bytes));
                    }
                }
            }
            self.patched.push(slot);
        }
        debug_assert!(2 * self.cuts.len() <= self.vertex_capacity);
        debug_assert!(self.extra_indices.len() <= self.index_capacity * size_of::<u32>());
    }

    fn distances(&self, triangle: Triangle) -> [[f32; 3]; 2] {
        let corners = triangle.sources.map(|source| {
            self.fit.distances(
                triangle.garment,
                self.bind[source as usize - self.body_start],
            )
        });
        std::array::from_fn(|boundary| corners.map(|sides| sides[boundary]))
    }

    pub(super) fn append(
        &self,
        mut shade: impl FnMut(Garment, usize) -> [f32; 2],
        layout: SkinVertexLayout<'_>,
        clip_position: impl Fn(usize) -> Vec3,
        vertices: &mut Vec<u8>,
        indices: &mut Vec<u8>,
    ) {
        if self.covered_vertices.is_empty() {
            return;
        }
        debug_assert_eq!(
            vertices.len(),
            layout.byte_offset(self.vertex_base as usize)
        );
        // Skin-side cuts still need both original endpoints' UVs.
        for &Cut {
            endpoints,
            sources,
            t,
            garment,
        } in &self.cuts
        {
            let [a, b] = std::array::from_fn(|end| {
                read_vertex_at(vertices, endpoints[end] as usize, layout, || {
                    clip_position(sources[end] as usize)
                })
            });
            let skin = std::array::from_fn::<_, 5, _>(|i| (a[i] + (b[i] - a[i]) * t).to_le_bytes());
            let [from, to] =
                sources.map(|source| Vec2::from_array(shade(garment, source as usize)));
            let cloth = (from + (to - from) * t).to_array().map(f32::to_le_bytes);
            vertices.extend_from_slice(skin.as_flattened());
            vertices.extend_from_slice(skin[..3].as_flattened());
            vertices.extend_from_slice(cloth.as_flattened());
        }
        // The packed Body Skin vertices are shared only with triangles on
        // their side of the boundary after clipping.
        for &(index, source, garment) in &self.covered_vertices {
            let index = index as usize;
            let start = layout.byte_offset(index + 1) - 2 * size_of::<f32>();
            let cloth = shade(garment, source as usize).map(f32::to_le_bytes);
            vertices[start..][..2 * size_of::<f32>()].copy_from_slice(cloth.as_flattened());
        }
        indices.extend_from_slice(&self.extra_indices);
    }
}

fn cut_edge(triangle: Triangle, distances: [f32; 3], mut a: usize, mut b: usize) -> Cut {
    // Order by distance so duplicated UV seams interpolate positions identically.
    if distances[a] < distances[b] {
        std::mem::swap(&mut a, &mut b);
    }
    let endpoints = [a, b].map(|i| triangle.rendered[i]);
    let [from, to] = [a, b].map(|i| distances[i]);
    let t = from / (from - to);
    let sources = [a, b].map(|i| triangle.sources[i]);
    Cut {
        endpoints,
        sources,
        t,
        garment: triangle.garment,
    }
}

fn sock_cuff(length: f32) -> f32 {
    SHORTEST_CUFF + (LONGEST_CUFF - SHORTEST_CUFF) * length.clamp(0.0, 1.0)
}

fn max_sock_cuts(mut events: Vec<(f32, i32)>) -> usize {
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
    max_mixed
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
    fn rolled_clothes_split_body_triangles_without_holes_or_mixed_uvs() -> anyhow::Result<()> {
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
        let mut clothes = Clothes::with_body(
            &mesh,
            body_start,
            body_triangles,
            bind.clone(),
            &compact,
            sources.len() as u32,
        );
        let mut vertices =
            Vec::with_capacity((sources.len() + clothes.vertex_capacity()) * VERTEX_BYTES);
        let mut indices = Vec::with_capacity((compact.len() + clothes.index_capacity()) * 4);
        indices.extend(compact.iter().flat_map(|index| index.to_le_bytes()));
        let pristine_indices = indices.clone();
        let skin = [0.70, 0.80];
        let cloth = |garment, source: usize| {
            let row = if garment == Garment::Socks {
                0.30
            } else {
                0.40
            };
            [0.20 + (source % 17) as f32 * 0.01, row]
        };
        let nails = mesh.white_nail_outlines()?;
        let (fingernails, toenails) = nails.split_at(mesh::FINGERNAIL_COUNT);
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
        for candidate in &clothes.candidates {
            candidate_rows[candidate.index] = true;
        }
        clothes.append(
            cloth,
            SkinVertexLayout::default(),
            |_| unreachable!(),
            &mut vertices,
            &mut indices,
        );
        assert_eq!(vertices.len(), sources.len() * VERTEX_BYTES);
        assert_eq!(indices.len(), compact.len() * 4);
        assert!(!clothes.socks_active());
        let mut saw_two_cuts = false;
        for (center, width, hem) in (0..=10)
            .map(|step| (step, step as f32 / 10.0, step))
            .chain([(0, 0.6, 10), (10, 0.6, 0), (5, 0.005, 0), (0, 0.0, 0)])
        {
            vertices.truncate(sources.len() * VERTEX_BYTES);
            vertices.copy_from_slice(&pristine);
            indices.truncate(compact.len() * 4);
            clothes.roll(
                hem as f32 / 10.0,
                center as f32 / 10.0,
                width,
                hem as f32 / 10.0,
                &mut indices,
            );
            assert!(clothes.socks_active());
            assert!(clothes.covers(toenails[0][0]));
            assert!(fingernails.iter().all(|outline| clothes.covers(outline[0])));
            let packed_indices = (center == 5).then(|| indices.clone());
            clothes.append(
                cloth,
                SkinVertexLayout::default(),
                |_| unreachable!(),
                &mut vertices,
                &mut indices,
            );
            assert_eq!(buffers, (vertices.as_ptr(), indices.as_ptr()));
            if let Some(mut packed_indices) = packed_indices {
                assert!(!clothes.cuts.is_empty());
                let mut offsets = vec![0];
                let mut packed = Vec::new();
                for (index, row) in pristine.as_chunks::<VERTEX_BYTES>().0.iter().enumerate() {
                    let start = if index % 2 == 0 { POSITION_BYTES } else { 0 };
                    packed.extend_from_slice(&row[start..]);
                    offsets.push(packed.len());
                }
                let layout = SkinVertexLayout::from_test_offsets(&offsets);
                clothes.append(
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
            let uv_rows =
                |triangle: [u32; 3]| triangle.map(|index| read_vertex(&vertices, index)[4]);
            for (cut, edge) in clothes.cuts.iter().enumerate() {
                let [a, b] = edge
                    .sources
                    .map(|source| cloth(edge.garment, source as usize)[0]);
                let vertex = read_vertex(&vertices, clothes.vertex_base + 2 * cut as u32 + 1);
                assert!((vertex[3] - (a + (b - a) * edge.t)).abs() < 1e-6);
            }
            for (&triangle, &candidate) in original.iter().zip(&candidate_rows) {
                if !candidate {
                    assert_eq!(uv_rows(triangle), [skin[1]; 3]);
                }
            }
            let mut extras = triangles[original.len()..].iter().copied();
            for &candidate in &clothes.candidates {
                let inside = clothes
                    .distances(candidate)
                    .map(|side| side.map(|distance| distance >= 0.0));
                let splits = inside.iter().filter(|side| **side != [side[0]; 3]).count();
                saw_two_cuts |= splits == 2;
                let base = triangles[candidate.index];
                let row = cloth(candidate.garment, 0)[1];
                if splits == 0 {
                    assert_eq!(base, candidate.rendered);
                    let expected = if inside.iter().any(|side| side[0]) {
                        row
                    } else {
                        skin[1]
                    };
                    assert_eq!(uv_rows(base), [expected; 3]);
                    continue;
                }
                let original_normal = normal(candidate.rendered);
                let mut whole = Vec3::ZERO;
                let mut rows = [false; 2];
                for face in std::iter::once(base).chain(extras.by_ref().take(2 * splits)) {
                    let material = uv_rows(face);
                    assert!(material == [row; 3] || material == [skin[1]; 3]);
                    rows[usize::from(material[0] == row)] = true;
                    let face_normal = normal(face);
                    assert!(face_normal.dot(original_normal) >= -1e-12);
                    whole += face_normal;
                }
                assert_eq!(rows, [true; 2]);
                assert!(whole.abs_diff_eq(original_normal, 2e-7));
            }
            assert!(extras.next().is_none());
            assert!(!clothes.covers(0));
            assert!(!clothes.patched.is_empty());
        }
        assert!(saw_two_cuts);
        vertices.truncate(pristine.len());
        vertices.copy_from_slice(&pristine);
        indices.truncate(pristine_indices.len());
        clothes.apply(Fit::default(), &mut indices);
        assert!(!clothes.socks_active());
        assert!(!clothes.covers(toenails[0][0]));
        assert!(!clothes.covers(fingernails[0][0]));
        clothes.append(
            cloth,
            SkinVertexLayout::default(),
            |_| unreachable!(),
            &mut vertices,
            &mut indices,
        );
        assert_eq!(vertices, pristine);
        assert_eq!(indices, pristine_indices);
        clothes.set_socks(Some(0.5), &mut indices);
        assert!(clothes.socks_active());
        assert!(clothes.fit.shirt.is_none());
        clothes.set_socks(None, &mut indices);
        assert_eq!(indices, pristine_indices);
        Ok(())
    }

    #[test]
    fn gap_shifts_inward_at_each_end_and_keeps_its_width() {
        let endpoints = |center, width| {
            let gap = ArmGap::new(center, width);
            [gap.sleeve_end, gap.glove_start]
        };
        assert_eq!(endpoints(0.5, 0.5), [0.25, 0.75]);
        assert_eq!(endpoints(0.0, 0.5), [0.0, 0.5]);
        assert_eq!(endpoints(1.0, 0.5), [0.5, 1.0]);
        assert_eq!(endpoints(0.8, 1.0), [0.0, 1.0]);
        assert_eq!(endpoints(0.2, 0.0), [0.2, 0.2]);
    }

    #[test]
    fn shirt_and_gloves_keep_the_collar_and_roll_the_hem_independently() {
        let short = ShirtFit {
            gap: ArmGap::new(0.5, 1.0),
            hem: 0.0,
        };
        let closed = ShirtFit {
            gap: ArmGap::new(0.5, 0.0),
            ..short
        };
        let long = ShirtFit { hem: 1.0, ..short };
        let painted = |fit: ShirtFit, point| {
            fit.distances(Vec3::from_array(point))
                .into_iter()
                .any(|d| d >= 0.0)
        };
        for fit in [short, closed, long] {
            assert!(painted(fit, [0.04, 1.12, -0.12]));
            assert!(painted(fit, [0.04, 1.12, 0.05]));
            assert!(!painted(fit, [0.01, 1.28, 0.00]));
            assert!(!painted(fit, [0.16, 0.82, 0.09]));
        }
        for side in [-1.0, 1.0] {
            assert!(painted(short, [side * 0.14, 1.22, -0.02]));
            let arm = [side * 0.42, 1.21, -0.02];
            assert!(painted(closed, arm));
            assert!(!painted(short, arm));
            assert!(painted(short, [side * 0.55, 1.21, -0.02]));
        }
        for depth in [-0.09, 0.05] {
            let waist = [0.06, 0.90, depth];
            assert!(painted(long, waist));
            assert!(!painted(closed, waist));
            assert!(!painted(long, [0.06, 0.82, depth]));
        }
    }
}
