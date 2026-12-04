use std::ops::Range;

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

use crate::animation::{Animation, Palette};

const BIND_BYTES: usize = 14 * size_of::<u32>();
const JOINT_BYTES: usize = 12 * size_of::<f32>();
pub(super) const POSITION_BYTES: usize = 3 * size_of::<f32>();
pub(super) const VERTEX_BYTES: usize = POSITION_BYTES + 2 * size_of::<f32>();

/// The immutable row layout in draw order. Only rows with GPU positions
/// omit their first three floats. Rows beyond the avatar base use XYZUV.
#[derive(Clone, Copy, Default)]
pub(super) struct SkinVertexLayout<'a> {
    offsets: &'a [usize],
}

impl SkinVertexLayout<'_> {
    pub(super) fn byte_offset(self, vertex: usize) -> usize {
        self.offsets
            .get(vertex)
            .copied()
            .unwrap_or_else(|| vertex * VERTEX_BYTES - self.omitted_bytes())
    }

    pub(super) fn has_gpu_position(self, vertex: usize) -> bool {
        self.offsets
            .get(vertex..=vertex + 1)
            .is_some_and(|offsets| offsets[1] - offsets[0] < VERTEX_BYTES)
    }

    pub(super) fn omitted_bytes(self) -> usize {
        self.offsets.last().map_or(0, |&packed_bytes| {
            (self.offsets.len() - 1) * VERTEX_BYTES - packed_bytes
        })
    }
}

#[cfg(test)]
impl<'a> SkinVertexLayout<'a> {
    pub(super) fn from_test_offsets(offsets: &'a [usize]) -> Self {
        Self { offsets }
    }
}

/// Sparse skinning input for positions in the live staging buffer.
/// Face morphs, authored hip corrections, flexed hair, transient geometry,
/// all UVs, and posed normals stay in the CPU stream.
pub(super) struct HybridSkin {
    pub(super) bind: Vec<u8>,
    pub(super) joint_count: u32,
    vertex_offsets: Vec<usize>,
    rig: Palette,
    node_count: usize,
    matrices: Vec<Mat4>,
    affine_rows: Vec<u8>,
}

impl HybridSkin {
    /// Both predicates use original vertex indices in the flattened mesh.
    pub(super) fn new(
        glb: &[u8],
        binding: &Animation,
        body: Range<usize>,
        compact_sources: &[usize],
        body_tint_sources: impl IntoIterator<Item = usize>,
        skinnable: impl Fn(usize) -> bool,
        cpu_position: impl Fn(usize) -> bool,
    ) -> Result<Self> {
        let rig = Palette::new(binding, glb, 1)?;
        ensure!(
            !body.is_empty() && body.end <= rig.positions.len(),
            "live skin body range is outside the bind mesh"
        );
        let mut bind = Vec::with_capacity(body.len() * BIND_BYTES);
        let mut vertex_offsets = Vec::with_capacity(compact_sources.len() + 1);
        vertex_offsets.push(0);
        let mut offset = 0;
        let sources = compact_sources.iter().copied().chain(body_tint_sources);
        for (destination, source) in sources.enumerate() {
            let tint = destination >= compact_sources.len();
            if tint {
                ensure!(
                    body.contains(&source),
                    "live skin body tint references a non-body vertex"
                );
            }
            let gpu_position = (tint || skinnable(source)) && !cpu_position(source);
            offset += if gpu_position {
                VERTEX_BYTES - POSITION_BYTES
            } else {
                VERTEX_BYTES
            };
            vertex_offsets.push(offset);
            if !gpu_position {
                continue;
            }
            // The enumeration matches the live vertex stream, including its
            // back-hair skin and tint duplicates. The broker expects increasing slots.
            let position = rig
                .positions
                .get(source)
                .context("live skin source is outside the bind mesh")?;
            bind.extend(position.iter().copied().flat_map(f32::to_le_bytes));
            bind.extend(u32::try_from(destination)?.to_le_bytes());
            bind.extend([0; 8]);
            bind.extend(
                rig.joints[source]
                    .into_iter()
                    .flat_map(|joint| u32::from(joint).to_le_bytes()),
            );
            bind.extend(rig.weights[source].into_iter().flat_map(f32::to_le_bytes));
        }
        ensure!(!bind.is_empty(), "live skin body has no drawn vertices");
        let joint_count = u32::try_from(rig.joint_count())?;
        let matrices = Vec::with_capacity(rig.joint_count());
        let affine_rows = Vec::with_capacity(rig.joint_count() * JOINT_BYTES);
        Ok(Self {
            bind,
            joint_count,
            vertex_offsets,
            rig,
            node_count: binding.joint_transforms().len(),
            matrices,
            affine_rows,
        })
    }

    pub(super) fn stage_palette(
        &mut self,
        joint_world: &[Mat4],
        world_offset: Vec3,
        corrected: bool,
    ) -> Result<()> {
        ensure!(
            joint_world.len() == self.node_count && world_offset.is_finite(),
            "live skin pose is incompatible with the bind rig"
        );
        self.rig
            .sample(joint_world, world_offset, corrected, &mut self.matrices);
        self.affine_rows.clear();
        for matrix in &self.matrices {
            for row in 0..3 {
                self.affine_rows.extend(
                    matrix
                        .row(row)
                        .to_array()
                        .into_iter()
                        .flat_map(f32::to_le_bytes),
                );
            }
        }
        Ok(())
    }

    pub(super) fn palette(&self) -> &[u8] {
        &self.affine_rows
    }

    pub(super) fn layout(&self) -> SkinVertexLayout<'_> {
        SkinVertexLayout {
            offsets: &self.vertex_offsets,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use glam::{
        Vec4,
        camera::rh::{proj::directx::orthographic, view::look_at_mat4},
    };

    use super::*;
    use crate::{HUMANOID_GLB, mesh};

    const MATERIALS: [&str; 4] = [
        mesh::FACE_MATERIAL,
        mesh::BODY_MATERIAL,
        mesh::HAIR_MATERIAL,
        mesh::MOUTH_MATERIAL,
    ];

    fn decode<const WORDS: usize>(bytes: &[u8]) -> [u32; WORDS] {
        assert_eq!(bytes.len(), WORDS * size_of::<u32>());
        let words = bytes.as_chunks::<4>().0;
        std::array::from_fn(|index| u32::from_le_bytes(words[index]))
    }

    #[test]
    fn cpu_position_excludes_compact_and_tint_slots_for_the_same_source() -> Result<()> {
        let binding = Animation::procedural(HUMANOID_GLB, &MATERIALS)?;
        let body_start = binding.bind_positions(0).len();
        let body = body_start..body_start + binding.bind_positions(1).len();
        let cpu = body.start;
        let gpu = body.start + 1;
        let skin = HybridSkin::new(
            HUMANOID_GLB,
            &binding,
            body.clone(),
            &[cpu, gpu],
            [gpu, cpu],
            |source| body.contains(&source),
            |source| source == cpu,
        )?;
        let layout = skin.layout();
        assert_eq!(
            [0, 1, 2, 3].map(|slot| layout.has_gpu_position(slot)),
            [false, true, true, false]
        );
        assert_eq!(layout.omitted_bytes(), 2 * POSITION_BYTES);
        let (records, tail) = skin.bind.as_chunks::<BIND_BYTES>();
        assert!(tail.is_empty());
        assert!(
            records
                .iter()
                .map(|record| decode::<14>(record)[3])
                .eq([1, 2])
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires all seven retargeted clips (EMOMODEL_MOTION_ROOT/01.glb through 07.glb)"]
    fn scatter_matches_all_reel_frames_with_a_rigid_face_mask() -> Result<()> {
        use super::super::{
            eye_motion::EyeMotion,
            face_expressions::{ExpressionPose, FaceExpressions},
            mouth_motion::MouthMotion,
            reel::Reel,
            short_hair_cutout::ShortHairCutout,
        };
        use crate::speech_mouth::MouthShape;

        let root = PathBuf::from(
            std::env::var_os("EMOMODEL_MOTION_ROOT").expect("set EMOMODEL_MOTION_ROOT"),
        );
        let cutout = ShortHairCutout::load(HUMANOID_GLB)?;
        let mesh =
            mesh::prepare_materials(HUMANOID_GLB, 640, 480, &MATERIALS, true, &cutout.omitted)?;
        let binding = Animation::procedural(HUMANOID_GLB, &MATERIALS)?;
        let body_start = binding.bind_positions(0).len();
        let face = 0..body_start;
        let body = body_start..body_start + binding.bind_positions(1).len();
        let hair = body.end..body.end + binding.bind_positions(2).len();
        let oral = hair.end..hair.end + binding.bind_positions(3).len();
        let short_hair = crate::short_hair::ShortHair::new(HUMANOID_GLB, hair.clone())?;
        let (mut sources, _, [_, nail_start]) = mesh.compact_vertices(true);
        sources.truncate(nail_start);
        let tint = [body.start, body.end - 1, body.start];
        let body_only = HybridSkin::new(
            HUMANOID_GLB,
            &binding,
            body.clone(),
            &sources,
            tint,
            |source| body.contains(&source),
            |_| false,
        )?;
        let eyes = EyeMotion::new(face.clone(), oral.clone(), 1)?;
        let expressions =
            FaceExpressions::new(face.clone(), oral.clone(), binding.bind_positions(0), 1)?;
        let mouth = MouthMotion::new(face.clone(), oral.clone())?;
        let vowel_a = MouthShape {
            weights: [1.0, 0.0, 0.0, 0.0, 0.0],
        };
        let face_or_oral = |source| face.contains(&source) || oral.contains(&source);
        let rigid = |source| {
            body.contains(&source)
                || hair.contains(&source) && !short_hair.affects_position(source)
                || face_or_oral(source)
                    && !eyes.affects_position(source)
                    && !expressions.affects_position(source)
        };
        let mut gpu = HybridSkin::new(
            HUMANOID_GLB,
            &binding,
            body.clone(),
            &sources,
            tint,
            rigid,
            |_| false,
        )?;
        sources.extend(tint);
        assert_eq!(gpu.joint_count, 117);
        let (records, tail) = gpu.bind.as_chunks::<BIND_BYTES>();
        assert!(tail.is_empty());
        let vertices: Vec<_> = records
            .iter()
            .map(|record| {
                let words = decode::<14>(record);
                let [x, y, z, ..] = words;
                let position = Vec3::new(f32::from_bits(x), f32::from_bits(y), f32::from_bits(z));
                let destination = words[3] as usize;
                assert_eq!(words[4..6], [0; 2]);
                let joints: [u32; 4] = words[6..10].try_into().unwrap();
                let weights: [u32; 4] = words[10..].try_into().unwrap();
                (destination, position, joints, weights.map(f32::from_bits))
            })
            .collect();
        let body_slots = sources
            .iter()
            .enumerate()
            .filter(|(_, source)| body.contains(source))
            .map(|(destination, _)| destination);
        assert!(
            body_only
                .bind
                .as_chunks::<BIND_BYTES>()
                .0
                .iter()
                .map(|record| decode::<14>(record)[3] as usize)
                .eq(body_slots)
        );
        let expected = sources
            .iter()
            .enumerate()
            .filter(|(_, source)| rigid(**source))
            .map(|(destination, _)| destination);
        assert!(vertices.iter().map(|vertex| vertex.0).eq(expected));
        assert!(vertices.len() > body_only.bind.len() / BIND_BYTES);
        assert!(
            sources
                .iter()
                .any(|&source| face_or_oral(source) && !rigid(source))
        );
        for &(destination, position, _, _) in &vertices {
            let source = sources[destination];
            let position = position.to_array();
            assert_eq!(
                eyes.position(source, position, Mat4::IDENTITY, 1.0),
                position
            );
            assert_eq!(
                expressions.position(
                    source,
                    position,
                    Mat4::IDENTITY,
                    ExpressionPose::NEUTRAL,
                    1.0,
                    (1.0, mouth.speech_delta(source, vowel_a)),
                ),
                position
            );
        }

        let mut reel = Reel::load(&root, HUMANOID_GLB, &MATERIALS, body_start)?.expect("full reel");
        let view_projection = orthographic(-1.0, 1.0, -1.0, 1.0, 0.1, 10.0)
            * look_at_mat4(Vec3::new(-1.0, 1.0, -3.0), Vec3::Y, Vec3::Y);
        let mut max_error = 0.0_f32;
        for frame in 0..reel.frame_count() {
            let corrected = reel.corrects_knees(frame);
            let pose = reel.sample(frame)?;
            gpu.stage_palette(pose.joint_world, pose.world_offset, corrected)?;
            assert_eq!(gpu.palette().len(), gpu.joint_count as usize * JOINT_BYTES);
            let rows: Vec<_> = gpu
                .palette()
                .as_chunks::<16>()
                .0
                .iter()
                .map(|bytes| Vec4::from_array(decode::<4>(bytes).map(f32::from_bits)))
                .collect();
            for &(destination, position, joints, weights) in &vertices {
                let mut skinned = Vec3::ZERO;
                for (joint, weight) in joints.into_iter().zip(weights) {
                    let [x, y, z] = rows[3 * joint as usize..]
                        .first_chunk::<3>()
                        .copied()
                        .unwrap();
                    let bind = position.extend(1.0);
                    skinned += Vec3::new(x.dot(bind), y.dot(bind), z.dot(bind)) * weight;
                }
                let projected = view_projection.project_point3(skinned);
                let ordinary = view_projection
                    .transform_point3(Vec3::from_array(pose.positions[sources[destination]]));
                let error = projected.distance(ordinary);
                assert!(error.is_finite());
                max_error = max_error.max(error);
            }
        }
        eprintln!(
            "{} resident rows across {} reel frames, max clip error {max_error:.9}",
            vertices.len(),
            reel.frame_count()
        );
        assert!(max_error < 1e-5);
        Ok(())
    }
}
