use std::{collections::HashMap, ops::Range};

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};
use hair::ShortHairFlex;

use crate::raster::Vertex;

// The curls, ribbon ends, and authored shc1–7 groups in avatar.glb.
const GROUP_MAP: &[u8] = include_bytes!("../assets/curl-groups.bin");
const CURL_COUNT: u8 = 8;
const RIBBON_END: u8 = 12;
const LAST_LABEL: u8 = 19;
const FLEX_GROUPS: u8 = 17;
const SEAM_FEATHER: f32 = 0.008;
const PINNED_TIP_FEATHER: f32 = 0.04;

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
            labels.len() == triangles.len() && labels.iter().all(|&group| group <= LAST_LABEL),
            "flex groups do not match the Hair mesh"
        );
        let labels: Vec<_> = labels.iter().copied().map(motion_group).collect();
        let mut surface_groups = HashMap::new();
        for (triangle, &group) in triangles.iter().zip(&labels) {
            for &index in triangle {
                let key = position_key(vertices[index as usize].position);
                *surface_groups.entry(key).or_insert(0_u32) |= 1 << group;
            }
        }
        let mut bind = Vec::new();
        let mut groups = Vec::new();
        let mut moving = Vec::new();
        let mut influence = Vec::new();
        let mut flex = ShortHairFlex::default();
        for group in 1..=FLEX_GROUPS {
            let first = bind.len();
            let mut remap = vec![None; vertices.len()];
            for (triangle, &label) in triangles.iter().zip(&labels) {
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
                let tip = positions
                    .clone()
                    .min_by(|a, b| a.y.total_cmp(&b.y))
                    .context("authored short-curl group is empty")?;
                flex.add_downward_leaf(positions.clone(), tip)?;
                let other_groups = !(1 << group);
                let seam: Vec<_> = positions
                    .clone()
                    .filter(|&position| surface_groups[&position_key(position)] & other_groups != 0)
                    .collect();
                let tip_seam = seam
                    .iter()
                    .map(|point| point.y)
                    .filter(|&y| y - tip.y <= SEAM_FEATHER)
                    .max_by(f32::total_cmp);
                influence.extend(positions.map(|position| {
                    let pinned_tip =
                        tip_seam.map_or(1.0, |y| feather(position.y - y, PINNED_TIP_FEATHER));
                    pinned_tip * seam_influence(position, &seam)
                }));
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
}

fn motion_group(label: u8) -> u8 {
    match label {
        // These pairs are the two sides of the same lock.
        14 => 13,
        15 | 16 => 14,
        17..=19 => label - 2,
        _ => label,
    }
}

fn position_key(position: Vec3) -> [i32; 3] {
    position
        .to_array()
        .map(|coordinate| (coordinate * 1_000_000.0).round() as i32)
}

fn seam_influence(position: Vec3, anchors: &[Vec3]) -> f32 {
    let distance = anchors
        .iter()
        .map(|&anchor| position.distance_squared(anchor))
        .fold(f32::INFINITY, f32::min)
        .sqrt();
    feather(distance, SEAM_FEATHER)
}

fn feather(distance: f32, span: f32) -> f32 {
    let t = (distance / span).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
