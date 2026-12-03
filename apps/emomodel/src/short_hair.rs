use std::{collections::HashSet, ops::Range};

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};
use procedural_hair::ShortHairFlex;

use crate::{mesh::HAIR_MATERIAL, short_hair_texture};

// The authored curls, ribbons, and front locks in the embedded Hair primitive.
const GROUPS: &[u8] = include_bytes!("../assets/AvatarSample_B-hair-flex.bin");
const CURL_COUNT: u8 = 8;
const RIBBON_END: u8 = 12;
const LAST_GROUP: u8 = 27;
const MAX_FRAME_SECONDS: f32 = 0.25;
const SHELL_BIND_VERTICES: Range<usize> = 1086..1496;
const SHC7_TIP_WIRE_VERTICES: Range<usize> = 1491..1494;

struct FlexVertex {
    index: usize,
    group: usize,
    bind_y: f32,
    influence: f32,
}

pub(super) struct ShortHair {
    range: Range<usize>,
    motion: ShortHairFlex,
    vertices: Vec<FlexVertex>,
    texture_texels: Vec<Option<[f32; 2]>>,
    accent_curls: Vec<bool>,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    last_frame_ns: Option<u64>,
}

impl ShortHair {
    pub(super) fn new(glb: &[u8], range: Range<usize>) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse short-hair flex mesh")?;
        let blob = asset
            .blob
            .as_deref()
            .context("short hair has no BIN chunk")?;
        let hair = asset
            .meshes()
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(HAIR_MATERIAL))
            .context("missing short-hair flex primitive")?;
        let reader = hair
            .reader(|buffer| matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob));
        let bind: Vec<_> = reader
            .read_positions()
            .context("short hair has no bind positions")?
            .map(Vec3::from_array)
            .collect();
        let indices = reader
            .read_indices()
            .context("short hair has no triangle indices")?
            .into_u32();
        ensure!(
            bind.len() == range.len() && indices.len() == GROUPS.len() * 3,
            "flex groups do not match the native hair mesh"
        );
        let mut group_at = vec![None; bind.len()];
        for (corner, index) in indices.enumerate() {
            let group = GROUPS[corner / 3];
            let slot = group_at
                .get_mut(index as usize)
                .context("hair vertex outside the flex mesh")?;
            ensure!(
                group <= LAST_GROUP && slot.is_none_or(|previous| previous == group),
                "hair vertex is shared between flex groups"
            );
            *slot = Some(group);
        }
        let static_positions: HashSet<_> = bind
            .iter()
            .zip(&group_at)
            .enumerate()
            .filter_map(|(index, (&point, &label))| {
                // The replacement shell retains old attachment positions in
                // unused bind slots. Skip the old wire at shc7's free tip.
                let retained_anchor = label.is_none()
                    && SHELL_BIND_VERTICES.contains(&index)
                    && !SHC7_TIP_WIRE_VERTICES.contains(&index);
                (label == Some(0) || retained_anchor).then(|| position_key(point))
            })
            .collect();
        let mut motion = ShortHairFlex::default();
        let mut influence = vec![1.0; bind.len()];
        for group in 1..=LAST_GROUP {
            let group_indices = group_at
                .iter()
                .enumerate()
                .filter_map(|(index, &label)| (label == Some(group)).then_some(index));
            let points = group_indices.clone().map(|index| bind[index]);
            if group <= RIBBON_END {
                motion.add_leaf(points, group > CURL_COUNT)?;
            } else {
                let weights = motion.add_front_lock(points, |point| {
                    static_positions.contains(&position_key(point))
                })?;
                for (index, weight) in group_indices.zip(weights) {
                    influence[index] = weight;
                }
            }
        }
        let mut texture_texels = reader
            .read_tex_coords(0)
            .context("short hair has no texture coordinates")?
            .into_f32()
            .zip(&group_at)
            .map(|(uv, &group)| match group {
                Some(1..=CURL_COUNT) | Some(13..=LAST_GROUP) => short_hair_texture::texel(uv),
                _ => None,
            })
            .collect::<Vec<_>>();
        ensure!(
            texture_texels.len() == bind.len(),
            "hair texture coordinate count differs from the mesh"
        );
        let is_shell_vertex =
            |index| SHELL_BIND_VERTICES.contains(&index) && group_at.get(index) == Some(&Some(0));
        for (index, texel) in short_hair_texture::csurface_texels() {
            ensure!(
                is_shell_vertex(index)
                    && short_hair_texture::csurface_contains_texel(texel)
                    && texture_texels[index].is_none(),
                "invalid csurface texture coordinate at hair vertex {index}"
            );
            texture_texels[index] = Some(texel);
        }
        ensure!(
            SHELL_BIND_VERTICES
                .filter(|&index| is_shell_vertex(index))
                .all(|index| texture_texels[index].is_some()),
            "csurface texture coordinates do not cover the shell"
        );
        // The first eight authored group labels are numbered Curl1 through Curl8.
        let accent_curls = group_at
            .iter()
            .map(|&group| group.is_some_and(|group| group <= CURL_COUNT && group % 2 == 1))
            .collect();
        let vertices = group_at
            .into_iter()
            .enumerate()
            .filter_map(|(index, group)| {
                let group = group?.checked_sub(1)?;
                Some(FlexVertex {
                    index,
                    group: usize::from(group),
                    bind_y: bind[index].y,
                    influence: influence[index],
                })
            })
            .collect();
        let count = bind.len();
        Ok(Self {
            range,
            motion,
            vertices,
            texture_texels,
            accent_curls,
            positions: vec![[0.0; 3]; count],
            normals: vec![[0.0; 3]; count],
            last_frame_ns: None,
        })
    }

    pub(super) fn update(
        &mut self,
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        head: Mat4,
        now_ns: u64,
        wind: Vec3,
    ) {
        let dt = self
            .last_frame_ns
            .replace(now_ns)
            .map(|previous| (now_ns.saturating_sub(previous) as f64 * 1.0e-9) as f32);
        match dt {
            Some(dt) if dt > 0.0 && dt <= MAX_FRAME_SECONDS => {
                self.motion.advance(head, dt, |_| wind)
            }
            Some(0.0) => (),
            _ => self.motion.reset(head),
        }
        self.positions
            .copy_from_slice(&positions[self.range.clone()]);
        self.normals.copy_from_slice(&normals[self.range.clone()]);
        let inverse = head.inverse();
        for &FlexVertex {
            index,
            group,
            bind_y,
            influence,
        } in &self.vertices
        {
            let normal = inverse.transform_vector3(Vec3::from_array(self.normals[index]));
            let (offset, bent_normal) = self.motion.deform(group, bind_y, normal);
            let offset = influence * offset;
            if offset != Vec3::ZERO {
                let position = Vec3::from_array(self.positions[index]);
                self.positions[index] = (position + head.transform_vector3(offset)).to_array();
                self.normals[index] = head
                    .transform_vector3(normal.lerp(bent_normal, influence))
                    .normalize_or_zero()
                    .to_array();
            }
        }
    }

    pub(super) fn position_at(&self, index: usize, skinned: &[[f32; 3]]) -> [f32; 3] {
        self.positions
            .get(index.wrapping_sub(self.range.start))
            .copied()
            .unwrap_or_else(|| skinned[index])
    }

    pub(super) fn affects_position(&self, index: usize) -> bool {
        let local = index.wrapping_sub(self.range.start);
        self.vertices
            .binary_search_by_key(&local, |vertex| vertex.index)
            .ok()
            .is_some_and(|slot| self.vertices[slot].influence != 0.0)
    }

    pub(super) fn normal_at(&self, index: usize, skinned: &[[f32; 3]]) -> [f32; 3] {
        self.normals
            .get(index.wrapping_sub(self.range.start))
            .copied()
            .unwrap_or_else(|| skinned[index])
    }

    pub(super) fn texture_texel_at(&self, index: usize) -> Option<[f32; 2]> {
        self.texture_texels[index - self.range.start]
    }

    pub(super) fn is_accent_curl(&self, index: usize) -> bool {
        self.accent_curls
            .get(index.wrapping_sub(self.range.start))
            .is_some_and(|&accent| accent)
    }
}

fn position_key(position: Vec3) -> [i32; 3] {
    position
        .to_array()
        .map(|coordinate| (coordinate * 1_000_000.0).round() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, animation::Animation, mesh::PREVIEW_MATERIALS};

    #[test]
    fn native_pose_flexes_every_group() {
        let rig = Animation::procedural(HUMANOID_GLB, &PREVIEW_MATERIALS).unwrap();
        let start = rig.bind_positions(0).len() + rig.bind_positions(1).len();
        let range = start..start + rig.bind_positions(2).len();
        let mut hair = ShortHair::new(HUMANOID_GLB, range.clone()).unwrap();
        let mut shell = SHELL_BIND_VERTICES;
        let mut shell_texels = hair.texture_texels[shell.clone()].iter().copied().flatten();
        assert_eq!(shell_texels.clone().count(), 139);
        assert!(shell_texels.all(short_hair_texture::csurface_contains_texel));
        assert!(shell.all(|index| !hair.is_accent_curl(start + index)));
        assert!(!hair.is_accent_curl(start - 1));
        assert!(!hair.is_accent_curl(range.end));
        for vertex in &hair.vertices {
            let group = vertex.group + 1;
            assert_eq!(
                hair.is_accent_curl(start + vertex.index),
                matches!(group, 1 | 3 | 5 | 7),
                "flex group {group}"
            );
            let uses_texture = group <= usize::from(CURL_COUNT) || group > usize::from(RIBBON_END);
            let texel = hair.texture_texel_at(start + vertex.index);
            assert_eq!(texel.is_some(), uses_texture, "flex group {group}");
            if let Some([x, y]) = texel {
                assert!((0.0..short_hair_texture::WIDTH as f32).contains(&x));
                assert!((0.0..short_hair_texture::HEIGHT as f32).contains(&y));
            }
        }
        // These hc8 points were pinned by the previous shell's render vertices.
        for index in [2109, 2111] {
            assert!(
                hair.vertices
                    .iter()
                    .any(|vertex| vertex.index == index && vertex.influence == 0.0)
            );
        }
        let bind: Vec<_> = (0..3)
            .flat_map(|part| rig.bind_positions(part).map(|point| point.to_array()))
            .collect();
        let normals = vec![Vec3::Z.to_array(); bind.len()];
        hair.update(&bind, &normals, Mat4::IDENTITY, 0, Vec3::ZERO);
        assert_eq!(hair.positions, bind[range.clone()]);

        let head = Mat4::from_translation(Vec3::new(0.0, -0.015, -0.026));
        let mut posed = bind.clone();
        for position in &mut posed[range.clone()] {
            *position = head
                .transform_point3(Vec3::from_array(*position))
                .to_array();
        }
        hair.update(&posed, &normals, head, 22_222_222, Vec3::Z * 4.0);
        for index in range.clone() {
            if hair.position_at(index, &posed) != posed[index] {
                assert!(hair.affects_position(index));
            }
        }
        for index in [1833, 1844, 1873].map(|index| start + index) {
            let tip = Vec3::from_array(hair.position_at(index, &posed));
            assert!(
                tip.distance(Vec3::from_array(posed[index])) > 0.0005,
                "shc7 tip vertex {} is pinned",
                index - start
            );
        }
        for index in [1810, 1811, 1838].map(|index| start + index) {
            assert_eq!(hair.position_at(index, &posed), posed[index]);
        }
        for group in 0..usize::from(LAST_GROUP) {
            let mut moved = false;
            let mut anchored = false;
            for vertex in hair.vertices.iter().filter(|v| v.group == group) {
                let index = start + vertex.index;
                let position = Vec3::from_array(hair.position_at(index, &posed));
                let distance = position.distance(Vec3::from_array(posed[index]));
                moved |= distance > 0.0005;
                anchored |= distance == 0.0;
                assert!(Vec3::from_array(hair.normal_at(index, &normals)).is_normalized());
            }
            assert!(moved && anchored, "flex group {}", group + 1);
        }
        assert_eq!(hair.position_at(start - 1, &posed), posed[start - 1]);

        hair.update(&posed, &normals, head, 522_222_222, Vec3::ZERO);
        assert_eq!(hair.positions, posed[range]);
    }
}
