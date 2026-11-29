use std::{collections::HashSet, ops::Range};

use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use hair::ShortHairFlex;

use crate::raster::Vertex;

// The curls, ribbon ends, and authored shc1–7 and hc1–8 groups in avatar.glb.
const GROUP_MAP: &[u8] = include_bytes!("../assets/curl-groups.bin");
const CURL_COUNT: u8 = 8;
const RIBBON_END: u8 = 12;
const FLEX_GROUPS: u8 = 27;

pub(crate) struct CurlMesh {
    groups: Vec<Range<usize>>,
    bind: Vec<Vertex>,
    influence: Vec<f32>,
    pub(crate) vertices: Vec<Vertex>,
    pub(crate) triangles: Vec<[u32; 3]>,
    flex: ShortHairFlex,
}

impl CurlMesh {
    pub(crate) fn split(vertices: &[Vertex], triangles: &mut Vec<[u32; 3]>) -> Result<Self> {
        let labels = GROUP_MAP.strip_prefix(b"CURLMAP1").unwrap_or_default();
        ensure!(
            labels.len() == triangles.len() && labels.iter().all(|&group| group <= FLEX_GROUPS),
            "flex groups do not match the Hair mesh"
        );
        let static_positions: HashSet<_> = triangles
            .iter()
            .zip(labels)
            .filter(|&(_, &group)| group == 0)
            .flat_map(|(triangle, _)| triangle)
            .map(|&index| position_key(vertices[index as usize].position))
            .collect();
        let mut bind = Vec::new();
        let mut groups = Vec::new();
        let mut moving = Vec::new();
        let mut influence = Vec::new();
        let mut flex = ShortHairFlex::default();
        for group in 1..=FLEX_GROUPS {
            let first = bind.len();
            let mut remap = vec![None; vertices.len()];
            for (triangle, &label) in triangles.iter().zip(labels) {
                if label == group {
                    moving.push(triangle.map(|index| {
                        *remap[index as usize].get_or_insert_with(|| {
                            let compact = bind.len() as u32;
                            bind.push(vertices[index as usize]);
                            compact
                        })
                    }));
                }
            }
            let range = first..bind.len();
            let positions = bind[range.clone()].iter().map(|vertex| vertex.position);
            if group <= RIBBON_END {
                flex.add_leaf(positions, group > CURL_COUNT)?;
                influence.resize(bind.len(), 1.0);
            } else {
                influence.extend(flex.add_front_lock(positions, |point| {
                    static_positions.contains(&position_key(point))
                })?);
            }
            groups.push(range);
        }
        let mut labels = labels.iter();
        triangles.retain(|_| labels.next() == Some(&0));
        Ok(Self {
            groups,
            vertices: bind.clone(),
            bind,
            influence,
            triangles: moving,
            flex,
        })
    }

    pub(crate) fn reset(&mut self, head_in_world: Mat4) {
        self.flex.reset(head_in_world);
    }

    pub(crate) fn advance(&mut self, head_in_world: Mat4, dt: f32, wind_at: impl Fn(Vec3) -> Vec3) {
        self.flex.advance(head_in_world, dt, wind_at);
    }

    pub(crate) fn pose(&mut self, head: Mat4, flex: bool) {
        for (group, range) in self.groups.iter().enumerate() {
            for ((vertex, source), &influence) in self.vertices[range.clone()]
                .iter_mut()
                .zip(&self.bind[range.clone()])
                .zip(&self.influence[range.clone()])
            {
                let (offset, normal) = if flex {
                    self.flex.deform(group, source.position.y, source.normal)
                } else {
                    (Vec3::ZERO, source.normal)
                };
                vertex.position = head.transform_point3(source.position + influence * offset);
                vertex.normal = head
                    .transform_vector3(source.normal.lerp(normal, influence))
                    .normalize_or_zero();
            }
        }
    }

    pub(crate) fn pendant_offset(&self) -> Vec3 {
        self.flex.pendant_offset()
    }

    #[cfg(test)]
    pub(crate) fn front_locks(&self) -> impl ExactSizeIterator<Item = (&[Vertex], &[Vertex])> {
        self.groups[usize::from(RIBBON_END)..]
            .iter()
            .map(|range| (&self.bind[range.clone()], &self.vertices[range.clone()]))
    }
}

fn position_key(position: Vec3) -> [i32; 3] {
    position
        .to_array()
        .map(|coordinate| (coordinate * 1_000_000.0).round() as i32)
}
