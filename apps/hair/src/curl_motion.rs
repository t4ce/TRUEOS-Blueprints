use std::ops::Range;

use anyhow::{Result, ensure};
use glam::{Mat4, Vec3};
use hair::ShortHairFlex;

use crate::raster::Vertex;

// The eight curls and four ribbon ends mapped to the triangles of avatar.glb.
const GROUP_MAP: &[u8] = include_bytes!("../assets/curl-groups.bin");
const CURL_COUNT: u8 = 8;
const FLEX_GROUPS: u8 = 12;

pub(crate) struct CurlMesh {
    groups: Vec<Range<usize>>,
    bind: Vec<Vertex>,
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
        let mut bind = Vec::new();
        let mut groups = Vec::new();
        let mut moving = Vec::new();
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
            flex.add_leaf(
                bind[range.clone()].iter().map(|vertex| vertex.position),
                group > CURL_COUNT,
            )?;
            groups.push(range);
        }
        let mut labels = labels.iter();
        triangles.retain(|_| labels.next() == Some(&0));
        Ok(Self {
            groups,
            vertices: bind.clone(),
            bind,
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
            for (vertex, source) in self.vertices[range.clone()]
                .iter_mut()
                .zip(&self.bind[range.clone()])
            {
                let (offset, normal) = if flex {
                    self.flex.deform(group, source.position.y, source.normal)
                } else {
                    (Vec3::ZERO, source.normal)
                };
                vertex.position = head.transform_point3(source.position + offset);
                vertex.normal = head.transform_vector3(normal).normalize_or_zero();
            }
        }
    }

    pub(crate) fn pendant_offset(&self) -> Vec3 {
        self.flex.pendant_offset()
    }
}
