use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

use super::{Animation, GreetingKnees, Vertex};

pub(crate) struct Palette {
    inverse_binds: Vec<(usize, Mat4)>,
    knees: GreetingKnees,
    pub(crate) positions: Vec<[f32; 3]>,
    pub(crate) normals: Vec<[f32; 3]>,
    pub(crate) joints: Vec<[u16; 4]>,
    pub(crate) weights: Vec<[f32; 4]>,
}

impl Palette {
    pub(crate) fn new(rig: &Animation, avatar: &[u8], body_section: usize) -> Result<Self> {
        let (first, rest) = rig.sections.split_first().context("empty skin rig")?;
        for section in rest {
            ensure!(
                section.joints.len() == first.joints.len()
                    && section
                        .joints
                        .iter()
                        .zip(&first.joints)
                        .all(|(a, b)| { a.node == b.node && a.inverse_bind == b.inverse_bind }),
                "mesh sections must use the same joint palette"
            );
        }
        let inverse_binds: Vec<_> = first
            .joints
            .iter()
            .map(|joint| (joint.node, joint.inverse_bind))
            .collect();
        let knees = GreetingKnees::prepare(rig, avatar, body_section)?;
        let mut vertices: Vec<Vertex> = rig
            .sections
            .iter()
            .flat_map(|section| section.vertices.iter().cloned())
            .collect();
        knees.palette_weights(&mut vertices, inverse_binds.len())?;
        Ok(Self {
            inverse_binds,
            knees,
            positions: vertices
                .iter()
                .map(|vertex| vertex.position.to_array())
                .collect(),
            normals: vertices
                .iter()
                .map(|vertex| vertex.normal.to_array())
                .collect(),
            joints: vertices.iter().map(|vertex| vertex.joints).collect(),
            weights: vertices.iter().map(|vertex| vertex.weights).collect(),
        })
    }

    pub(crate) fn joint_count(&self) -> usize {
        self.inverse_binds.len() + 4
    }

    pub(crate) fn sample(
        &self,
        world: &[Mat4],
        offset: Vec3,
        correct_knees: bool,
        matrices: &mut Vec<Mat4>,
    ) {
        matrices.clear();
        matrices.extend(
            self.inverse_binds
                .iter()
                .map(|&(node, bind)| world[node] * bind),
        );
        matrices.extend(self.knees.palette_matrices(matrices, correct_knees));
        let placement = Mat4::from_translation(offset);
        for matrix in matrices {
            *matrix = placement * *matrix;
        }
    }
}
