use super::{Animation, Section, joint_named, smoothstep};
use crate::mesh::BODY_MATERIAL;
use anyhow::{Context, Result, ensure};
use glam::{Quat, Vec3};
use std::collections::BTreeMap;

const FULL_BAND: f32 = 0.045;
const OUTER_BAND: f32 = 0.090;
const NORMAL_STRENGTH: f32 = 0.60;
const MAX_CORRECTION: f32 = 30.0_f32.to_radians();
const COS_MAX_CORRECTION: f32 = 0.866_025_4;

const ARM_JOINTS: [[&str; 3]; 2] = [
    ["J_Bip_L_UpperArm", "J_Bip_L_LowerArm", "J_Bip_L_Hand"],
    ["J_Bip_R_UpperArm", "J_Bip_R_LowerArm", "J_Bip_R_Hand"],
];

pub(super) struct ElbowSupport {
    body_section: usize,
    body_start: usize,
    vertices: Vec<SupportVertex>,
    triangles: Vec<SupportTriangle>,
    bind_normals: Vec<Vec3>,
    posed_normals: Vec<Vec3>,
}

struct SupportVertex {
    index: usize,
    group: usize,
    strength: f32,
}

struct SupportTriangle {
    indices: [usize; 3],
    groups: [Option<usize>; 3],
}

impl ElbowSupport {
    pub(super) fn prepare(
        animation: &Animation,
        avatar: &gltf::Gltf,
        body_section: usize,
    ) -> Result<Self> {
        let body = animation
            .sections
            .get(body_section)
            .context("missing elbow support body section")?;
        let body_start = animation.sections[..body_section]
            .iter()
            .map(|section| section.vertices.len())
            .sum();
        let mut strengths = vec![0.0_f32; body.vertices.len()];
        for names in ARM_JOINTS {
            let mut slots = [0; 3];
            for (slot, name) in slots.iter_mut().zip(names) {
                let node = joint_named(avatar, name)?;
                *slot = body
                    .joints
                    .iter()
                    .position(|joint| joint.node == node)
                    .with_context(|| format!("body skin is missing {name}"))?;
            }
            let [upper, lower, hand] = slots;
            let bind_position = |slot: usize| {
                body.joints[slot]
                    .inverse_bind
                    .inverse()
                    .transform_point3(Vec3::ZERO)
            };
            let elbow = bind_position(lower);
            let axis = (bind_position(hand) - elbow)
                .try_normalize()
                .context("invalid bind forearm direction")?;
            for (vertex, strength) in body.vertices.iter().zip(&mut strengths) {
                let arm_weight: f32 = vertex
                    .joints
                    .into_iter()
                    .zip(vertex.weights)
                    .filter(|&(joint, _)| [upper, lower].contains(&usize::from(joint)))
                    .map(|(_, weight)| weight)
                    .sum();
                if arm_weight > 0.5 {
                    let distance = (vertex.position - elbow).dot(axis).abs();
                    let band = 1.0 - smoothstep((distance - FULL_BAND) / (OUTER_BAND - FULL_BAND));
                    *strength = strength.max(band);
                }
            }
        }

        let mut groups = BTreeMap::new();
        let mut vertex_groups = vec![None; strengths.len()];
        let mut vertices = Vec::new();
        for (index, strength) in strengths.into_iter().enumerate() {
            if strength == 0.0 {
                continue;
            }
            let vertex = &body.vertices[index];
            // Share face normals across UV splits while retaining authored hard edges.
            let key = (
                (vertex.position * 1e6)
                    .to_array()
                    .map(|value| value.round() as i32),
                (vertex.normal * 1e4)
                    .to_array()
                    .map(|value| value.round() as i32),
            );
            let next_group = groups.len();
            let group = *groups.entry(key).or_insert(next_group);
            vertex_groups[index] = Some(group);
            vertices.push(SupportVertex {
                index,
                group,
                strength,
            });
        }

        let primitive = avatar
            .nodes()
            .filter_map(|node| node.mesh())
            .flat_map(|mesh| mesh.primitives())
            .find(|primitive| primitive.material().name() == Some(BODY_MATERIAL))
            .context("missing elbow support primitive")?;
        let reader = primitive.reader(|buffer| match buffer.source() {
            gltf::buffer::Source::Bin => avatar.blob.as_deref(),
            _ => None,
        });
        let indices: Vec<_> = reader
            .read_indices()
            .context("missing elbow support triangle indices")?
            .into_u32()
            .map(|index| index as usize)
            .collect();
        ensure!(
            indices.len().is_multiple_of(3)
                && indices.iter().all(|&index| index < body.vertices.len()),
            "invalid elbow support triangle indices"
        );
        let mut bind_normals = vec![Vec3::ZERO; groups.len()];
        let mut triangles = Vec::new();
        for triangle in indices.chunks_exact(3) {
            let [a, b, c] = [triangle[0], triangle[1], triangle[2]];
            let groups = [a, b, c].map(|index| vertex_groups[index]);
            if groups.iter().any(Option::is_some) {
                let [a_pos, b_pos, c_pos] = [a, b, c].map(|index| body.vertices[index].position);
                let normal = (b_pos - a_pos).cross(c_pos - a_pos);
                for group in groups.into_iter().flatten() {
                    bind_normals[group] += normal;
                }
                triangles.push(SupportTriangle {
                    indices: [a, b, c],
                    groups,
                });
            }
        }
        ensure!(!triangles.is_empty(), "missing skinned elbow triangles");
        for normal in &mut bind_normals {
            *normal = normal.normalize_or_zero();
        }
        vertices.retain(|vertex| bind_normals[vertex.group] != Vec3::ZERO);
        Ok(Self {
            body_section,
            body_start,
            vertices,
            triangles,
            posed_normals: vec![Vec3::ZERO; bind_normals.len()],
            bind_normals,
        })
    }

    pub(super) fn apply(
        &mut self,
        sections: &[Section],
        positions: &[[f32; 3]],
        normals: &mut [[f32; 3]],
    ) {
        self.posed_normals.fill(Vec3::ZERO);
        for triangle in &self.triangles {
            let [a, b, c] = triangle
                .indices
                .map(|index| Vec3::from_array(positions[self.body_start + index]));
            // Cross products weight by face area, reducing the influence of collapsed faces.
            let normal = (b - a).cross(c - a);
            for group in triangle.groups.into_iter().flatten() {
                self.posed_normals[group] += normal;
            }
        }
        for normal in &mut self.posed_normals {
            *normal = normal.normalize_or_zero();
        }

        let body = &sections[self.body_section];
        for support in &self.vertices {
            let vertex = &body.vertices[support.index];
            let bind_normal = self.bind_normals[support.group];
            let mut reference = Vec3::ZERO;
            for (joint, weight) in vertex.joints.into_iter().zip(vertex.weights) {
                if weight > 0.0 {
                    let matrix = body.joints[usize::from(joint)].skin_matrix;
                    reference += matrix.transform_vector3(bind_normal) * weight;
                }
            }
            let reference = reference.normalize_or_zero();
            let posed = self.posed_normals[support.group];
            let agreement = reference.dot(posed);
            // A folded face can point across the sleeve. Fade out as the normals diverge.
            if agreement <= 0.0 || agreement >= 0.999_999 {
                continue;
            }
            let turn = if agreement < COS_MAX_CORRECTION {
                Quat::from_axis_angle(reference.cross(posed).normalize(), MAX_CORRECTION)
            } else {
                Quat::from_rotation_arc(reference, posed)
            };
            let weight = support.strength * NORMAL_STRENGTH * smoothstep(agreement * 2.0);
            let normal = &mut normals[self.body_start + support.index];
            let authored = Vec3::from_array(*normal);
            *normal = authored
                .lerp(turn * authored, weight)
                .normalize()
                .to_array();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hammer_curl_tracks_elbow_surfaces_without_moving_the_mesh() {
        let glb = crate::HUMANOID_GLB;
        let avatar = gltf::Gltf::from_slice(glb).unwrap();
        let mut original = Animation::load_rig(&avatar, &[BODY_MATERIAL]).unwrap();
        let mut corrected = Animation::load_rig(&avatar, &[BODY_MATERIAL]).unwrap();
        corrected.elbows = Some(ElbowSupport::prepare(&corrected, &avatar, 0).unwrap());

        original.apply(0.0);
        corrected.apply(0.0);
        let original_bind = original.skin();
        let corrected_bind = corrected.skin();
        assert_eq!(original_bind.positions, corrected_bind.positions);
        assert_eq!(original_bind.normals, corrected_bind.normals);

        for (names, sign) in ARM_JOINTS.into_iter().zip([-1.0, 1.0]) {
            let lower = joint_named(&avatar, names[1]).unwrap();
            let hand = joint_named(&avatar, names[2]).unwrap();
            let axis = (original.joint_position(hand) - original.joint_position(lower)).normalize();
            let flex = Quat::from_rotation_z(sign * 60.0_f32.to_radians());
            let twist = Quat::from_axis_angle(axis, sign * 8.0_f32.to_radians());
            let (_, bind, _) = original
                .joint_transform(lower)
                .to_scale_rotation_translation();
            for rig in [&mut original, &mut corrected] {
                rig.orient_joint(lower, flex * twist * bind);
            }
        }

        let baseline = original.skin();
        corrected.skin();
        assert_eq!(baseline.positions, corrected.positions.as_slice());
        let elbows = corrected.elbows.as_ref().unwrap();
        let groups_used = elbows
            .bind_normals
            .iter()
            .filter(|&&normal| normal != Vec3::ZERO)
            .count();
        assert!(groups_used < elbows.vertices.len());

        let mut supported = vec![false; corrected.normals.len()];
        let mut errors = [Vec::new(), Vec::new()];
        for vertex in &elbows.vertices {
            let index = vertex.index;
            supported[index] = true;
            let target = elbows.posed_normals[vertex.group];
            for (error, normal) in errors
                .iter_mut()
                .zip([baseline.normals[index], corrected.normals[index]])
            {
                let normal = Vec3::from_array(normal);
                assert!(normal.is_normalized());
                error.push(normal.dot(target).clamp(-1.0, 1.0).acos().to_degrees());
            }
        }
        for (index, affected) in supported.into_iter().enumerate() {
            if !affected {
                assert_eq!(baseline.normals[index], corrected.normals[index]);
            }
        }
        let [before, after] = errors.map(|mut errors| {
            errors.sort_unstable_by(f32::total_cmp);
            errors[errors.len() * 95 / 100]
        });
        assert!(
            after < before * 0.8,
            "95th percentile: {before:.2}° to {after:.2}°"
        );
    }
}
