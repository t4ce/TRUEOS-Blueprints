use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Quat, Vec3};
use serde_json::{Value, json};

use super::reel::PlacedPose;
use crate::{IndexedMesh, animation::Palette, pack_f32, pack_u16};

const REFERENCE_FRAME: usize = 86;
const MAX_FOLD_OFFSET: f32 = 0.016;
const MAX_REAR_OFFSET: f32 = 0.022;
const REAR_RADII: [f32; 4] = [0.040, 0.075, 0.115, 0.153];
// Each position delta is followed by its corresponding normal delta.
const PROCEDURAL_FLOATS: usize = 16 + 8 * REAR_RADII.len();
const NO_CORRECTION: u16 = u16::MAX;
// Body accessor row, transport donor row, and three bind-space metres.
const AUTHORED: &[u8] = include_bytes!("../../../assets/AvatarSample_B-opening-hips.bin");

#[derive(Clone, Copy, PartialEq)]
struct SculptPoint {
    donor: usize,
    offset: Vec3,
}

struct Vertex {
    source: usize,
    fold: f32,
    side: usize,
    lift: f32,
    rear_weights: [f32; REAR_RADII.len()],
    rear_angle: f32,
    sculpt: Option<SculptPoint>,
}

struct Frame {
    points: Vec<Vec3>,
    normals: Vec<Vec3>,
    sculpt_offsets: Vec<Vec3>,
    hip_up: Vec3,
    hip_back: Vec3,
    height: f32,
    flexion: [f32; 2],
}

pub(super) struct HipCorrections {
    hips: usize,
    legs: [[usize; 2]; 2],
    vertices: Vec<Vertex>,
    triangles: Vec<[usize; 3]>,
    neighbors: Vec<Vec<usize>>,
    // Render splits share a correction position and retain their own shading normal.
    affected: Vec<(usize, usize)>,
    lookup: Vec<u16>,
    frames: Vec<Frame>,
    authored: bool,
}

impl HipCorrections {
    pub(super) fn new(
        glb: &[u8],
        mesh: &IndexedMesh,
        skin: &Palette,
        authored: bool,
    ) -> Result<Self> {
        let rig = gltf::Gltf::from_slice(glb)?;
        let joint = |name| {
            rig.nodes()
                .find(|node| node.name() == Some(name))
                .with_context(|| format!("missing hip inspection joint {name}"))
                .map(|node| node.index())
        };
        let hips = joint("J_Bip_C_Hips")?;
        let legs = [
            [joint("J_Bip_L_UpperLeg")?, joint("J_Bip_L_LowerLeg")?],
            [joint("J_Bip_R_UpperLeg")?, joint("J_Bip_R_LowerLeg")?],
        ];
        let body = mesh.ends[0]..mesh.ends[1];
        let mut positions = HashMap::new();
        let mut vertices = Vec::new();
        let mut by_row = vec![usize::MAX; mesh.originals.len()];
        for row in body.clone() {
            let source = mesh.originals[row];
            let [x, y, z] = skin.positions[source];
            let key = [x, y, z].map(|coord| (coord * 1_000_000.0).round() as i32);
            by_row[row] = *positions.entry(key).or_insert_with(|| {
                let width = x.abs();
                // The proximal thigh and its transition into the lower pelvis.
                let fold = smoothstep(0.018, 0.043, width)
                    * (1.0 - smoothstep(0.105, 0.143, width))
                    * smoothstep(0.704, 0.777, y)
                    * (1.0 - smoothstep(0.859, 0.925, y))
                    * smoothstep(-0.082, -0.040, z);
                // The center tip is in front of the hip joint in bind space.
                let lift = (0.835 - y).max(0.0)
                    * 0.55
                    * (1.0 - smoothstep(0.008, 0.032, width))
                    * smoothstep(0.759, 0.786, y)
                    * smoothstep(-0.078, -0.058, z)
                    * (1.0 - smoothstep(-0.013, 0.024, z));
                // Select the underside and rear edge of the pelvis in bind space.
                // Keep the front and most of the central cleft outside the bulge.
                let rear = smoothstep(0.764, 0.811, y)
                    * (1.0 - smoothstep(0.845, 0.902, y))
                    * smoothstep(0.030, 0.055, z)
                    * (0.32 + 0.68 * smoothstep(0.003, 0.025, width));
                let rear_weights = REAR_RADII
                    .map(|radius| rear * (1.0 - smoothstep(radius * 0.52, radius, width)));
                let index = vertices.len();
                vertices.push(Vertex {
                    source,
                    fold,
                    side: usize::from(x > 0.0),
                    lift,
                    rear_weights,
                    rear_angle: smoothstep(0.802, 0.861, y),
                    sculpt: None,
                });
                index
            });
        }
        let triangles: Vec<_> = mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|triangle| body.contains(&usize::from(triangle[0])))
            .map(|triangle| triangle.map(|index| by_row[usize::from(index)]))
            .filter(|&[a, b, c]| a != b && b != c && c != a)
            .collect();
        let mut neighbors = vec![BTreeSet::new(); vertices.len()];
        for &[a, b, c] in &triangles {
            neighbors[a].extend([b, c]);
            neighbors[b].extend([a, c]);
            neighbors[c].extend([a, b]);
        }
        if authored {
            let rows: HashMap<_, _> = body
                .clone()
                .map(|row| (mesh.originals[row] - mesh.body_start, by_row[row]))
                .collect();
            let (records, tail) = AUTHORED.as_chunks::<16>();
            ensure!(
                !records.is_empty() && tail.is_empty(),
                "invalid authored hip record size"
            );
            for record in records {
                let [header, x, y, z] = *record.as_chunks::<4>().0 else {
                    unreachable!()
                };
                let raw = usize::from(u16::from_le_bytes([header[0], header[1]]));
                let donor = usize::from(u16::from_le_bytes([header[2], header[3]]));
                let edit = SculptPoint {
                    donor: mesh.body_start + donor,
                    offset: Vec3::from_array([x, y, z].map(f32::from_le_bytes)),
                };
                let &point = rows.get(&raw).context("missing authored hip draw vertex")?;
                ensure!(
                    rows.get(&donor) == Some(&point)
                        && edit.offset.is_finite()
                        && vertices[point].sculpt.is_none_or(|old| old == edit),
                    "incompatible authored hip weld at body row {raw}"
                );
                vertices[point].sculpt = Some(edit);
            }
        }
        let moved: Vec<_> = vertices
            .iter()
            .map(|v| {
                v.sculpt.is_some()
                    || v.fold > 0.0
                    || v.lift > 0.0
                    || v.rear_weights[REAR_RADII.len() - 1] > 0.0
            })
            .collect();
        // A moving triangle also changes the normal at its stationary corners.
        let mut lit = moved.clone();
        for triangle in &triangles {
            if triangle.iter().any(|&i| moved[i]) {
                for &i in triangle {
                    lit[i] = true;
                }
            }
        }
        let mut lookup = vec![NO_CORRECTION; mesh.originals.len()];
        let mut affected = Vec::new();
        for row in body {
            let point = by_row[row];
            if lit[point] {
                lookup[row] = u16::try_from(affected.len())?;
                affected.push((mesh.originals[row], point));
            }
        }
        ensure!(
            !affected.is_empty() && affected.len() < usize::from(NO_CORRECTION),
            "unexpected hip correction mesh range"
        );
        Ok(Self {
            hips,
            legs,
            vertices,
            triangles,
            neighbors: neighbors
                .into_iter()
                .map(|set| set.into_iter().collect())
                .collect(),
            affected,
            lookup,
            frames: Vec::new(),
            authored,
        })
    }

    pub(super) fn sample(
        &mut self,
        frame: usize,
        pose: &PlacedPose<'_>,
        skin: &Palette,
        matrices: &[Mat4],
    ) -> [f32; 4] {
        let hips = pose.joint_world[self.hips];
        let [x, y, z] = (hips.w_axis.truncate() + pose.world_offset).to_array();
        if frame <= REFERENCE_FRAME {
            let inverse = hips.inverse();
            let flexion = self.legs.map(|[hip, knee]| {
                let thigh = pose.joint_world[knee].w_axis.truncate()
                    - pose.joint_world[hip].w_axis.truncate();
                let local = inverse.transform_vector3(thigh);
                (-local.z).atan2(-local.y)
            });
            let t = frame as f32;
            // Blender action keys: 0 at 33, 1 at 54 and 65, 0 at 86.
            let strength = smoothstep(33.0, 54.0, t) * (1.0 - smoothstep(65.0, 86.0, t));
            let sculpt_offsets = self
                .vertices
                .iter()
                .map(|vertex| {
                    let Some(edit) = vertex.sculpt else {
                        return Vec3::ZERO;
                    };
                    skin.joints[edit.donor]
                        .into_iter()
                        .zip(skin.weights[edit.donor])
                        .filter(|&(_, weight)| weight > 0.0)
                        .map(|(joint, weight)| {
                            matrices[usize::from(joint)].transform_vector3(edit.offset) * weight
                        })
                        .sum::<Vec3>()
                        * strength
                })
                .collect();
            self.frames.push(Frame {
                points: self
                    .vertices
                    .iter()
                    .map(|vertex| Vec3::from_array(pose.positions[vertex.source]))
                    .collect(),
                normals: self
                    .affected
                    .iter()
                    .map(|&(source, _)| Vec3::from_array(pose.normals[source]))
                    .collect(),
                sculpt_offsets,
                hip_up: hips.y_axis.truncate().normalize(),
                hip_back: hips.z_axis.truncate().normalize(),
                height: y,
                flexion,
            });
        }
        let rear = pose.body_yaw * Vec3::Z;
        [x, y, z, (-rear.x).atan2(rear.z)]
    }

    fn fold_offsets(&self, frame: &Frame, gains: [f32; 2]) -> Vec<Vec3> {
        let mut points = frame.points.clone();
        let mut next = points.clone();
        let strengths: Vec<_> = self
            .vertices
            .iter()
            .map(|v| v.fold * gains[v.side])
            .collect();
        // Alternate a smoothing step with a smaller expansion to round the
        // crease without flattening the whole upper thigh.
        for step in [0.68, -0.45].into_iter().cycle().take(8) {
            for (index, neighbors) in self.neighbors.iter().enumerate() {
                let strength = strengths[index];
                if strength == 0.0 || neighbors.is_empty() {
                    continue;
                }
                let mean =
                    neighbors.iter().map(|&i| points[i]).sum::<Vec3>() / neighbors.len() as f32;
                next[index] = points[index] + (mean - points[index]) * (step * strength);
            }
            std::mem::swap(&mut points, &mut next);
        }
        points
            .into_iter()
            .zip(&frame.points)
            .map(|(point, &base)| (point - base).clamp_length_max(MAX_FOLD_OFFSET))
            .collect()
    }

    fn surface_normals(&self, points: &[Vec3], offsets: &[Vec3]) -> Vec<Vec3> {
        let mut normals = vec![Vec3::ZERO; points.len()];
        for &[a, b, c] in &self.triangles {
            let normal = triangle_normal(points, offsets, [a, b, c]);
            for i in [a, b, c] {
                normals[i] += normal;
            }
        }
        normals.into_iter().map(Vec3::normalize_or_zero).collect()
    }

    pub(super) fn pack(self) -> Result<Option<Value>> {
        let Some(reference) = self.frames.get(REFERENCE_FRAME) else {
            return Ok(None);
        };
        let active = &self.frames[..REFERENCE_FRAME];
        // The right fold appears first when stepping back from the reference.
        let release = [
            self.frames[REFERENCE_FRAME - 1].flexion[0],
            reference.flexion[1],
        ];
        let peak: [f32; 2] = std::array::from_fn(|side| {
            active
                .iter()
                .map(|frame| frame.flexion[side])
                .fold(f32::NEG_INFINITY, f32::max)
        });
        let lowest = active
            .iter()
            .map(|frame| frame.height)
            .fold(f32::INFINITY, f32::min);
        if lowest >= reference.height || (0..2).any(|side| peak[side] <= release[side]) {
            return Ok(None);
        }
        let zero = vec![Vec3::ZERO; self.vertices.len()];
        let frame_floats = PROCEDURAL_FLOATS + 8 * usize::from(self.authored);
        let mut data = vec![0.0; self.affected.len() * active.len() * frame_floats];
        let mut maximum = [0.0_f32; 3];
        for (frame_index, frame) in active.iter().enumerate() {
            let gains = std::array::from_fn(|side| {
                smoothstep(release[side], peak[side], frame.flexion[side])
            });
            let depth = 1.0 - smoothstep(lowest, reference.height, frame.height);
            let fold = self.fold_offsets(frame, gains);
            let center: Vec<_> = self
                .vertices
                .iter()
                .map(|vertex| frame.hip_up * (depth * vertex.lift))
                .collect();
            let rear: [Vec<Vec3>; REAR_RADII.len()] = std::array::from_fn(|profile| {
                self.vertices
                    .iter()
                    .map(|vertex| {
                        // The flatter underside needs a downward component to create
                        // curvature. Higher points swell mostly back from the pelvis.
                        let direction = frame.hip_back * (0.68 + 0.25 * vertex.rear_angle)
                            - frame.hip_up * (0.48 - 0.28 * vertex.rear_angle);
                        direction * (MAX_REAR_OFFSET * depth * vertex.rear_weights[profile])
                    })
                    .collect()
            });
            let base_normals = self.surface_normals(&frame.points, &zero);
            let fold_normals = self.surface_normals(&frame.points, &fold);
            let center_normals = self.surface_normals(&frame.points, &center);
            let rear_normals = rear
                .each_ref()
                .map(|offsets| self.surface_normals(&frame.points, offsets));
            let sculpt_normals = self
                .authored
                .then(|| self.surface_normals(&frame.points, &frame.sculpt_offsets));
            for (index, (&(_, point), &base)) in
                self.affected.iter().zip(&frame.normals).enumerate()
            {
                let from = base_normals[point];
                let fold_normal = rotated_normal_delta(from, fold_normals[point], base);
                let center_normal = rotated_normal_delta(from, center_normals[point], base);
                let start = (index * active.len() + frame_index) * frame_floats;
                let (base_texels, rear_texels) = data[start..start + frame_floats]
                    .as_chunks_mut::<4>()
                    .0
                    .split_at_mut(4);
                for (row, value) in base_texels.iter_mut().zip([
                    fold[point],
                    fold_normal,
                    center[point],
                    center_normal,
                ]) {
                    *row = value.extend(0.0).to_array();
                }
                let (rear_texels, sculpt_texels) = rear_texels.split_at_mut(2 * REAR_RADII.len());
                for (profile, [position, normal]) in
                    rear_texels.as_chunks_mut::<2>().0.iter_mut().enumerate()
                {
                    let rear_offset = rear[profile][point];
                    *position = rear_offset
                        .extend(self.vertices[point].rear_weights[profile])
                        .to_array();
                    *normal = rotated_normal_delta(from, rear_normals[profile][point], base)
                        .extend(0.0)
                        .to_array();
                }
                if let Some(normals) = &sculpt_normals {
                    sculpt_texels[0] = frame.sculpt_offsets[point].extend(0.0).to_array();
                    sculpt_texels[1] = rotated_normal_delta(from, normals[point], base)
                        .extend(0.0)
                        .to_array();
                }
                maximum[0] = maximum[0].max(fold[point].length());
                maximum[1] = maximum[1].max(center[point].length());
                maximum[2] = maximum[2].max(rear[REAR_RADII.len() - 1][point].length());
            }
        }
        ensure!(
            maximum.into_iter().all(|distance| distance > 0.001),
            "empty hip corrections"
        );
        println!(
            "Hip correction preview: {} mesh rows, max fold {:.1} mm, center lift {:.1} mm, rear curve {:.1} mm.",
            self.affected.len(),
            maximum[0] * 1000.0,
            maximum[1] * 1000.0,
            maximum[2] * 1000.0,
        );
        Ok(Some(json!({
            "frames": active.len(), "vertices": self.affected.len(),
            "rear": REAR_RADII.len(),
            "authored": self.authored,
            "lookup": pack_u16(self.lookup)?, "data": pack_f32(data)?,
        })))
    }
}

fn triangle_normal(points: &[Vec3], offsets: &[Vec3], triangle: [usize; 3]) -> Vec3 {
    let [a, b, c] = triangle.map(|i| points[i] + offsets[i]);
    (b - a).cross(c - a)
}

fn rotated_normal_delta(from: Vec3, to: Vec3, normal: Vec3) -> Vec3 {
    if from == Vec3::ZERO || to == Vec3::ZERO || from.abs_diff_eq(to, 1e-6) {
        return Vec3::ZERO;
    }
    Quat::from_rotation_arc(from, to) * normal - normal
}

fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
