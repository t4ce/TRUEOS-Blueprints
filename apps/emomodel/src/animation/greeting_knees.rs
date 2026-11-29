use super::{Animation, Section, Vertex, joint_named, smoothstep};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

const KNEE_BAND: f32 = 0.047;
const MIDPOINT_BLEND: f32 = 0.60;
const CALF_INSET: f32 = 0.018;

const LEG_JOINTS: [[&str; 3]; 2] = [
    ["J_Bip_L_UpperLeg", "J_Bip_L_LowerLeg", "J_Bip_L_Foot"],
    ["J_Bip_R_UpperLeg", "J_Bip_R_LowerLeg", "J_Bip_R_Foot"],
];

pub(super) struct GreetingKnees {
    body_section: usize,
    body_start: usize,
    legs: [Leg; 2],
}

struct Leg {
    upper_slot: usize,
    lower_slot: usize,
    bind_hip: Vec3,
    bind_knee: Vec3,
    bind_ankle: Vec3,
    vertices: Vec<VertexCorrection>,
}

struct VertexCorrection {
    index: usize,
    upper_weight: f32,
    lower_weight: f32,
    midpoint_weight: f32,
    inset_weight: f32,
}

struct LegPose {
    upper: Mat4,
    lower: Mat4,
    midpoint: Mat4,
    inset: Vec3,
}

impl GreetingKnees {
    #[cfg(not(target_os = "trueos"))]
    pub(super) fn palette_weights(
        &self,
        vertices: &mut [Vertex],
        first_helper: usize,
    ) -> Result<()> {
        for (side, leg) in self.legs.iter().enumerate() {
            let midpoint = u16::try_from(first_helper + side * 2)?;
            let inset = midpoint + 1;
            for correction in &leg.vertices {
                let vertex = &mut vertices[self.body_start + correction.index];
                let shared = correction.midpoint_weight * 0.5;
                for (joint, weight) in vertex.joints.into_iter().zip(&mut vertex.weights) {
                    if *weight <= 0.0 {
                        continue;
                    }
                    if usize::from(joint) == leg.upper_slot {
                        *weight -= shared;
                    } else if usize::from(joint) == leg.lower_slot {
                        *weight -= shared + correction.inset_weight;
                    }
                }
                for (joint, weight) in [
                    (midpoint, correction.midpoint_weight),
                    (inset, correction.inset_weight),
                ] {
                    if weight == 0.0 {
                        continue;
                    }
                    let slot = vertex
                        .weights
                        .iter()
                        .position(|&value| value <= 0.0)
                        .context("Greeting knee needs another skin influence")?;
                    vertex.joints[slot] = joint;
                    vertex.weights[slot] = weight;
                }
            }
        }
        Ok(())
    }

    #[cfg(not(target_os = "trueos"))]
    pub(super) fn palette_matrices(&self, matrices: &[Mat4], corrected: bool) -> [Mat4; 4] {
        let mut helpers = [Mat4::IDENTITY; 4];
        for (side, leg) in self.legs.iter().enumerate() {
            let upper = matrices[leg.upper_slot];
            let lower = matrices[leg.lower_slot];
            let [midpoint, inset] = if corrected {
                let pose = leg.pose(upper, lower);
                [pose.midpoint, Mat4::from_translation(pose.inset) * lower]
            } else {
                // The same bind mesh also plays clips with linear knee skinning.
                [(upper + lower) * 0.5, lower]
            };
            helpers[side * 2] = midpoint;
            helpers[side * 2 + 1] = inset;
        }
        helpers
    }

    pub(super) fn prepare(
        animation: &Animation,
        avatar_glb: &[u8],
        body_section: usize,
    ) -> Result<Self> {
        let avatar = gltf::Gltf::from_slice(avatar_glb).context("parse Greeting knee rig")?;
        ensure!(
            avatar.nodes().len() == animation.nodes.len(),
            "Greeting knee rig has a different node count"
        );
        let body = animation
            .sections
            .get(body_section)
            .context("missing Greeting knee body section")?;
        let legs = [
            Leg::prepare(&avatar, body, LEG_JOINTS[0])?,
            Leg::prepare(&avatar, body, LEG_JOINTS[1])?,
        ];
        let body_start = animation.sections[..body_section]
            .iter()
            .map(|section| section.vertices.len())
            .sum();
        Ok(Self {
            body_section,
            body_start,
            legs,
        })
    }

    pub(super) fn apply(
        &self,
        sections: &[Section],
        positions: &mut [[f32; 3]],
        normals: &mut [[f32; 3]],
    ) {
        let body = &sections[self.body_section];
        for leg in &self.legs {
            let pose = leg.pose(
                body.joints[leg.upper_slot].skin_matrix,
                body.joints[leg.lower_slot].skin_matrix,
            );
            for correction in &leg.vertices {
                let index = self.body_start + correction.index;
                let vertex = &body.vertices[correction.index];
                positions[index] = (Vec3::from_array(positions[index])
                    + pose.point_delta(vertex.position, correction))
                .to_array();
                if correction.midpoint_weight > 0.0 {
                    normals[index] = pose.normal(vertex.normal, correction).to_array();
                }
            }
        }
    }

    pub(super) fn point_delta(
        &self,
        section_index: usize,
        vertex_index: usize,
        section: &Section,
        world: &[Mat4],
    ) -> Vec3 {
        if section_index != self.body_section {
            return Vec3::ZERO;
        }
        for leg in &self.legs {
            if let Ok(index) = leg
                .vertices
                .binary_search_by_key(&vertex_index, |correction| correction.index)
            {
                let skin_matrix = |slot: usize| {
                    let joint = &section.joints[slot];
                    world[joint.node] * joint.inverse_bind
                };
                return leg
                    .pose(skin_matrix(leg.upper_slot), skin_matrix(leg.lower_slot))
                    .point_delta(
                        section.vertices[vertex_index].position,
                        &leg.vertices[index],
                    );
            }
        }
        Vec3::ZERO
    }
}

impl Leg {
    fn prepare(
        avatar: &gltf::Gltf,
        body: &Section,
        [upper, lower, foot]: [&str; 3],
    ) -> Result<Self> {
        let joint_slot = |name| {
            let node = joint_named(avatar, name)?;
            body.joints
                .iter()
                .position(|joint| joint.node == node)
                .with_context(|| format!("Greeting body skin omits {name}"))
        };
        let upper_slot = joint_slot(upper)?;
        let lower_slot = joint_slot(lower)?;
        let foot_slot = joint_slot(foot)?;
        let bind_center = |slot: usize| {
            let inverse_bind = body.joints[slot].inverse_bind;
            ensure!(
                inverse_bind.determinant().abs() > f32::EPSILON,
                "invalid Greeting leg inverse bind"
            );
            Ok(inverse_bind.inverse().transform_point3(Vec3::ZERO))
        };
        let bind_hip = bind_center(upper_slot)?;
        let bind_knee = bind_center(lower_slot)?;
        let bind_ankle = bind_center(foot_slot)?;
        let calf_axis = (bind_ankle - bind_knee)
            .try_normalize()
            .context("invalid Greeting calf bind axis")?;
        let vertices = body
            .vertices
            .iter()
            .enumerate()
            .filter_map(|(index, vertex)| {
                VertexCorrection::new(index, vertex, upper_slot, lower_slot, bind_knee, calf_axis)
            })
            .collect();
        Ok(Self {
            upper_slot,
            lower_slot,
            bind_hip,
            bind_knee,
            bind_ankle,
            vertices,
        })
    }

    fn pose(&self, upper: Mat4, lower: Mat4) -> LegPose {
        let knee = lower.transform_point3(self.bind_knee);
        let (_, upper_rotation, _) = upper.to_scale_rotation_translation();
        let (_, lower_rotation, _) = lower.to_scale_rotation_translation();
        let midpoint_rotation = upper_rotation
            .normalize()
            .slerp(lower_rotation.normalize(), 0.5);
        let midpoint = Mat4::from_rotation_translation(
            midpoint_rotation,
            knee - midpoint_rotation * self.bind_knee,
        );
        let thigh = (upper.transform_point3(self.bind_hip) - knee).normalize_or_zero();
        let calf = (lower.transform_point3(self.bind_ankle) - knee).normalize_or_zero();
        let along = thigh.dot(calf);
        let flexion = (-along).clamp(-1.0, 1.0).acos().to_degrees();
        let activation = taper(125.0, 140.0, flexion);
        let inset = if activation > 0.0 {
            let toward_thigh = thigh - calf * along;
            let contact = if toward_thigh.length_squared() < 1e-12 {
                let posterior = lower.transform_vector3(Vec3::Z);
                posterior - calf * posterior.dot(calf)
            } else {
                toward_thigh
            };
            -contact.normalize_or_zero() * (activation * CALF_INSET)
        } else {
            Vec3::ZERO
        };
        LegPose {
            upper,
            lower,
            midpoint,
            inset,
        }
    }
}

impl VertexCorrection {
    fn new(
        index: usize,
        vertex: &Vertex,
        upper_slot: usize,
        lower_slot: usize,
        bind_knee: Vec3,
        calf_axis: Vec3,
    ) -> Option<Self> {
        let mut upper_weight = 0.0;
        let mut lower_weight = 0.0;
        let mut influences = 0;
        for (joint, weight) in vertex.joints.into_iter().zip(vertex.weights) {
            if weight <= 0.0 {
                continue;
            }
            influences += 1;
            if usize::from(joint) == upper_slot {
                upper_weight += weight;
            } else if usize::from(joint) == lower_slot {
                lower_weight += weight;
            }
        }
        if lower_weight == 0.0 {
            return None;
        }
        let from_knee = vertex.position - bind_knee;
        let midpoint_weight =
            if influences == 2 && upper_weight > 0.0 && from_knee.y.abs() < KNEE_BAND {
                let band_weight = 1.0 - smoothstep(from_knee.y.abs() / KNEE_BAND);
                MIDPOINT_BLEND * 2.0 * upper_weight.min(lower_weight) * band_weight
            } else {
                0.0
            };
        let inset_weight = if influences + usize::from(midpoint_weight > 0.0) < 4 {
            let shin_weight = lower_weight - 0.5 * midpoint_weight;
            let amount = shin_weight * inset_mask(from_knee, calf_axis, shin_weight);
            if amount > 1e-5 { amount } else { 0.0 }
        } else {
            0.0
        };
        (midpoint_weight > 0.0 || inset_weight > 0.0).then_some(Self {
            index,
            upper_weight,
            lower_weight,
            midpoint_weight,
            inset_weight,
        })
    }
}

impl LegPose {
    fn point_delta(&self, point: Vec3, correction: &VertexCorrection) -> Vec3 {
        let inset = self.inset * correction.inset_weight;
        if correction.midpoint_weight == 0.0 {
            return inset;
        }
        // Replace equal shares of upper/lower skinning with the rigid half-angle.
        let linear_midpoint =
            (self.upper.transform_point3(point) + self.lower.transform_point3(point)) * 0.5;
        (self.midpoint.transform_point3(point) - linear_midpoint) * correction.midpoint_weight
            + inset
    }

    fn normal(&self, bind_normal: Vec3, correction: &VertexCorrection) -> Vec3 {
        let shared_weight = 0.5 * correction.midpoint_weight;
        let normal = self.upper.transform_vector3(bind_normal)
            * (correction.upper_weight - shared_weight)
            + self.lower.transform_vector3(bind_normal) * (correction.lower_weight - shared_weight)
            + self.midpoint.transform_vector3(bind_normal) * correction.midpoint_weight;
        normal
            .try_normalize()
            .unwrap_or_else(|| bind_normal.normalize())
    }
}

fn taper(low: f32, high: f32, value: f32) -> f32 {
    smoothstep((value - low) / (high - low))
}

fn inset_mask(from_knee: Vec3, calf_axis: Vec3, influence: f32) -> f32 {
    let along = from_knee.dot(calf_axis);
    let radial = from_knee - calf_axis * along;
    let radius = radial.length();
    if radius <= 1e-5 {
        return 0.0;
    }
    let facing = radial.z / radius;
    let radial_limit = (radial.z.max(0.0) * 0.55 / CALF_INSET).min(1.0);
    taper(-0.026, 0.006, along)
        * (1.0 - taper(0.078, 0.159, along))
        * taper(0.07, 0.65, facing)
        * taper(0.64, 0.86, influence)
        * radial_limit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::around;
    use glam::Quat;

    #[test]
    fn folded_greeting_leg_keeps_the_pivot_and_insets_the_posterior_calf() {
        let glb = crate::HUMANOID_GLB;
        let mut animation = Animation::procedural(glb, &[crate::mesh::BODY_MATERIAL]).unwrap();
        animation.enable_greeting_knee_support(glb, 0).unwrap();
        let knee_support = animation.greeting_knees.take().unwrap();
        let leg = &knee_support.legs[0];
        assert!(
            leg.bind_knee
                .abs_diff_eq(Vec3::new(-0.068409, 0.500840, 0.006116), 1e-5)
        );
        assert!(
            leg.vertices
                .iter()
                .any(|vertex| vertex.midpoint_weight > 0.0)
        );
        let calf = leg
            .vertices
            .iter()
            .filter(|vertex| vertex.midpoint_weight == 0.0)
            .max_by(|a, b| a.inset_weight.total_cmp(&b.inset_weight))
            .unwrap();
        let calf_index = calf.index;
        let expected_inset = calf.inset_weight * CALF_INSET;
        assert!(expected_inset > 0.01);

        let bend = around(leg.bind_knee, Quat::from_rotation_x(150.0_f32.to_radians()));
        let pose = leg.pose(Mat4::IDENTITY, bend);
        assert!(
            pose.midpoint
                .transform_point3(leg.bind_knee)
                .abs_diff_eq(leg.bind_knee, 1e-6)
        );
        let calf_axis = bend.transform_vector3((leg.bind_ankle - leg.bind_knee).normalize());
        assert!(pose.inset.dot(calf_axis).abs() < 1e-6);
        assert_eq!(leg.pose(Mat4::IDENTITY, Mat4::IDENTITY).inset, Vec3::ZERO);

        let lower_node = animation.sections[0].joints[leg.lower_slot].node;
        animation.apply(0.0);
        animation.transform_joint_tree(
            lower_node,
            around(
                animation.joint_position(lower_node),
                Quat::from_rotation_x(150.0_f32.to_radians()),
            ),
        );
        let original = animation.skin();
        let (original_point, original_normal) = (
            Vec3::from_array(original.positions[calf_index]),
            original.normals[calf_index],
        );
        animation.greeting_knees = Some(knee_support);
        let corrected_point = animation.skin_point(0, calf_index);
        let corrected = animation.skin();
        assert!(
            corrected_point.abs_diff_eq(Vec3::from_array(corrected.positions[calf_index]), 1e-6)
        );
        assert!((corrected_point.distance(original_point) - expected_inset).abs() < 1e-6);
        assert_eq!(corrected.normals[calf_index], original_normal);
    }
}
