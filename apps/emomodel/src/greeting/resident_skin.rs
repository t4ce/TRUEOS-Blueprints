use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec3};

use super::reel::{Reel, ReelTimeline};
use crate::{
    animation::Palette,
    autobs::{Bounds, Framing},
    mesh::Mesh,
};

pub(super) const VERTEX_BYTES: usize = 14 * size_of::<u32>();
const JOINT_BYTES: usize = 12 * size_of::<f32>();

/// Bind mesh and CPU-baked joint palettes for the resident reel draw.
/// The GPU can skin the mesh directly from these buffers after upload.
pub(super) struct ResidentSkin {
    pub(super) vertices: Vec<u8>,
    pub(super) indices: Vec<u8>,
    pub(super) palettes: Vec<u8>,
    pub(super) vertex_count: u32,
    pub(super) index_count: u32,
    pub(super) joint_count: u32,
    pub(super) frame_count: u32,
    pub(super) framing: Framing,
    timeline: ReelTimeline,
}

impl ResidentSkin {
    /// Reuse the reel's bind normals, including any detail already applied.
    /// Four auxiliary palette joints reproduce Greeting's knee correction and
    /// reduce to linear skinning for the other clips. Elbow normals derived from
    /// posed triangles in the native CPU renderer cannot be encoded in this palette.
    pub(super) fn bake(glb: &[u8], mesh: &Mesh, reel: &mut Reel) -> Result<Self> {
        let palette = Palette::new(reel.bind_animation(), glb, 1)?;
        ensure!(
            palette.positions.len() == mesh.vertex_count(),
            "resident rig vertex count differs from the mesh"
        );
        let (sources, compact_indices, _) = mesh.compact_vertices(false);
        let vertex_count = u32::try_from(sources.len())?;
        let index_count = u32::try_from(compact_indices.len())?;
        let joint_count = u32::try_from(palette.joint_count())?;
        let frame_count = u32::try_from(reel.frame_count())?;
        ensure!(
            vertex_count != 0 && index_count != 0 && frame_count != 0,
            "resident reel buffers cannot be empty"
        );

        let mut vertices = Vec::with_capacity(sources.len() * VERTEX_BYTES);
        for &source in &sources {
            vertices.extend(
                palette.positions[source]
                    .into_iter()
                    .chain(palette.normals[source])
                    .flat_map(f32::to_le_bytes),
            );
            vertices.extend(
                palette.joints[source]
                    .into_iter()
                    .flat_map(|joint| u32::from(joint).to_le_bytes()),
            );
            vertices.extend(
                palette.weights[source]
                    .into_iter()
                    .flat_map(f32::to_le_bytes),
            );
        }
        let indices = compact_indices
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let mut palettes =
            Vec::with_capacity(reel.frame_count() * palette.joint_count() * JOINT_BYTES);
        let mut matrices: Vec<Mat4> = Vec::with_capacity(palette.joint_count());
        let mut bounds = Bounds::new(false);
        for frame in 0..reel.frame_count() {
            let corrected = reel.corrects_knees(frame);
            let pose = reel
                .sample(frame)
                .with_context(|| format!("sample resident reel frame {frame}"))?;
            ensure!(
                pose.positions.len() == mesh.vertex_count(),
                "resident reel uses a different mesh"
            );
            palette.sample(
                pose.joint_world,
                pose.world_offset,
                corrected,
                &mut matrices,
            );
            for matrix in &matrices {
                for row in 0..3 {
                    palettes.extend(
                        matrix
                            .row(row)
                            .to_array()
                            .into_iter()
                            .flat_map(f32::to_le_bytes),
                    );
                }
            }
            for &index in &sources {
                bounds.include(Vec3::from_array(pose.positions[index]));
            }
        }
        Ok(Self {
            vertices,
            indices,
            palettes,
            vertex_count,
            index_count,
            joint_count,
            frame_count,
            framing: bounds.framing(0.01),
            timeline: reel.timeline().clone(),
        })
    }

    pub(super) fn is_opening(&self) -> bool {
        self.timeline.is_opening()
    }

    pub(super) fn frame(&self, tick: usize) -> usize {
        self.timeline.frame(tick)
    }

    pub(super) fn phase(&self, tick: usize) -> &'static str {
        self.timeline.phase(tick)
    }

    pub(super) fn frame_palette(&self, tick: usize) -> &[u8] {
        let frame = self.frame(tick);
        let bytes = self.joint_count as usize * JOINT_BYTES;
        &self.palettes[frame * bytes..][..bytes]
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Instant};

    use glam::Vec4;

    use super::*;
    use crate::{HUMANOID_GLB, animation::SAMPLE_HZ, mesh};

    const MATERIALS: [&str; 4] = [
        mesh::FACE_MATERIAL,
        mesh::BODY_MATERIAL,
        mesh::HAIR_MATERIAL,
        mesh::MOUTH_MATERIAL,
    ];

    fn words<const N: usize>(bytes: &[u8; N]) -> impl Iterator<Item = u32> + '_ {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
    }

    #[test]
    #[ignore = "requires a retargeted Greeting clip (EMOMODEL_MOTION_ROOT/02.glb)"]
    fn installed_greeting_palette_matches_every_cpu_pose() -> Result<()> {
        installed_palette_matches_every_cpu_pose(true)
    }

    #[test]
    #[ignore = "requires all seven retargeted clips (EMOMODEL_MOTION_ROOT/01.glb through 07.glb)"]
    fn installed_reel_palette_matches_every_cpu_pose() -> Result<()> {
        installed_palette_matches_every_cpu_pose(false)
    }

    fn installed_palette_matches_every_cpu_pose(opening: bool) -> Result<()> {
        let path = PathBuf::from(
            std::env::var_os("EMOMODEL_MOTION_ROOT").context("set EMOMODEL_MOTION_ROOT")?,
        );
        let mesh = mesh::prepare_materials(HUMANOID_GLB, 640, 480, &MATERIALS, false, &[])?;
        let body_start = mesh::AUTHORED_FACE_VERTICES;
        let mut reel = if opening {
            Reel::load_opening(&path, HUMANOID_GLB, &MATERIALS, body_start)?
        } else {
            Reel::load(&path, HUMANOID_GLB, &MATERIALS, body_start)?
                .context("missing motion root")?
        };
        let started = Instant::now();
        let resident = ResidentSkin::bake(HUMANOID_GLB, &mesh, &mut reel)?;
        let bake_ms = started.elapsed().as_secs_f64() * 1000.0;
        let frame_count = reel.frame_count();
        assert_eq!(resident.joint_count, 117);
        assert_eq!(resident.frame_count as usize, frame_count);
        assert_eq!(resident.is_opening(), opening);
        assert_eq!(
            resident.vertex_count as usize * VERTEX_BYTES,
            resident.vertices.len()
        );
        assert_eq!(
            resident.index_count as usize * size_of::<u32>(),
            resident.indices.len()
        );
        let mut phases: Vec<_> = (0..frame_count).map(|tick| resident.phase(tick)).collect();
        phases.dedup();
        if opening {
            assert_eq!(phases, ["Greeting", "Greeting-Hold"]);
            assert_eq!(resident.frame(usize::MAX), frame_count - 1);
            assert_eq!(resident.phase(usize::MAX), "Greeting-Hold");
            assert_eq!(
                resident.frame_palette(usize::MAX),
                resident.frame_palette(frame_count - 1)
            );
        } else {
            assert_eq!(
                phases,
                [
                    "Greeting",
                    "Nod",
                    "Nod-to-Squat",
                    "Squat",
                    "Squat-to-Spin",
                    "Spin",
                    "Spin-to-Model Pose",
                    "Model Pose",
                    "Model Pose-to-Show Full Body",
                    "Show Full Body",
                    "Show Full Body-to-Shoot",
                    "Shoot",
                    "Shoot-to-Peace Sign",
                    "Peace Sign",
                    "Peace Sign-to-Greeting",
                ]
            );
            assert_eq!(resident.frame(frame_count), 0);
            assert_eq!(resident.phase(frame_count), "Greeting");
            assert_eq!(
                resident.frame_palette(frame_count),
                resident.frame_palette(0)
            );
        }
        let (sources, indices, _) = mesh.compact_vertices(false);
        assert!(
            resident
                .indices
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .eq(indices)
        );
        let mesh_data: Vec<_> = resident
            .vertices
            .as_chunks::<VERTEX_BYTES>()
            .0
            .iter()
            .map(|bytes| {
                let mut values = words(bytes);
                let position = Vec3::from_array(std::array::from_fn(|_| {
                    f32::from_bits(values.next().unwrap())
                }));
                let normal = Vec3::from_array(std::array::from_fn(|_| {
                    f32::from_bits(values.next().unwrap())
                }));
                let joints: [u32; 4] = std::array::from_fn(|_| values.next().unwrap());
                let weights: [f32; 4] =
                    std::array::from_fn(|_| f32::from_bits(values.next().unwrap()));
                assert!(joints.iter().all(|&joint| joint < resident.joint_count));
                assert!(weights.iter().all(|weight| (0.0..=1.0).contains(weight)));
                assert!((weights.iter().sum::<f32>() - 1.0).abs() <= 0.001);
                (position, normal, joints, weights)
            })
            .collect();

        let mut max_position = 0.0_f32;
        let mut max_normal = 0.0_f32;
        for frame in 0..frame_count {
            assert_eq!(
                reel.corrects_knees(frame),
                matches!(resident.phase(frame), "Greeting" | "Greeting-Hold")
            );
            let pose = reel.sample(frame)?;
            let rows: Vec<_> = resident
                .frame_palette(frame)
                .as_chunks::<16>()
                .0
                .iter()
                .map(|bytes| {
                    let mut values = words(bytes);
                    Vec4::from_array(std::array::from_fn(|_| {
                        f32::from_bits(values.next().unwrap())
                    }))
                })
                .collect();
            for (&source, &(position, normal, joints, weights)) in sources.iter().zip(&mesh_data) {
                let mut skinned_position = Vec3::ZERO;
                let mut skinned_normal = Vec3::ZERO;
                for (joint, weight) in joints.into_iter().zip(weights) {
                    if weight <= 0.0 {
                        continue;
                    }
                    let [x, y, z] = rows[3 * joint as usize..][..3] else {
                        unreachable!()
                    };
                    let bind = position.extend(1.0);
                    skinned_position += Vec3::new(x.dot(bind), y.dot(bind), z.dot(bind)) * weight;
                    skinned_normal += Vec3::new(
                        x.truncate().dot(normal),
                        y.truncate().dot(normal),
                        z.truncate().dot(normal),
                    ) * weight;
                }
                let expected_position = Vec3::from_array(pose.positions[source]);
                let expected_normal = Vec3::from_array(pose.normals[source]);
                let unit_normal = skinned_normal
                    .try_normalize()
                    .unwrap_or_else(|| normal.normalize());
                assert!(
                    skinned_position.is_finite() && unit_normal.is_finite(),
                    "invalid skinned vertex {source} at resident reel frame {frame}"
                );
                max_position = max_position.max(skinned_position.distance(expected_position));
                max_normal = max_normal.max(unit_normal.distance(expected_normal));
            }
        }
        eprintln!(
            "{} at {SAMPLE_HZ} Hz: {} poses, {} vertices, {} joints, bake {bake_ms:.1} ms, max position error {:.6} mm, max normal error {:.8}",
            if opening { "Greeting" } else { "Full reel" },
            resident.frame_count,
            resident.vertex_count,
            resident.joint_count,
            max_position * 1000.0,
            max_normal
        );
        assert!(max_position < 1e-5, "position error {max_position} m");
        assert!(max_normal < 1e-4, "normal error {max_normal}");
        Ok(())
    }
}
