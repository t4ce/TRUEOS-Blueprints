use anyhow::{Context, Result, ensure};
use glam::{Mat3, Mat4, Quat, Vec3};
use gltf::animation::{Interpolation, Property, util::ReadOutputs};
use std::ops::Range;

#[path = "animation/elbow_support.rs"]
mod elbow_support;
#[path = "animation/greeting_knees.rs"]
mod greeting_knees;
#[path = "animation/palette.rs"]
#[allow(dead_code)]
mod palette;
#[cfg(any(target_os = "trueos", test))]
#[path = "animation/plask.rs"]
mod plask;
#[allow(unused_imports)]
pub(super) use palette::Palette;

use elbow_support::ElbowSupport;
use greeting_knees::GreetingKnees;

const NOD_SECONDS: f32 = 1.40;
const NOD_KEY_COUNT: u32 = 85;
pub(super) const ARM_RECOVERY_SECONDS: f32 = 1.0;
pub(super) const SAMPLE_HZ: u32 = 45;
const HAIR_VERTICES: usize = 2_123;
const UNSPLIT_FRONT_HAIR_VERTICES: usize = 2_161;
const RETAINED_HAIR_PREFIX_VERTICES: usize = 1_086;
const PREVIOUS_HAIR_VERTICES: usize = 2_198;
const RESTORED_HAIR_VERTICES: usize = 3_049;
const PRUNED_HAIR_VERTICES: usize = 2_308;
const PREVIOUS_HAIR_PREFIX_VERTICES: usize =
    PREVIOUS_HAIR_VERTICES - (RESTORED_HAIR_VERTICES - PRUNED_HAIR_VERTICES);
const SHORT_PRUNED_HAIR_VERTICES: usize = 8_522;
const LEGACY_HAIR_VERTICES: usize = 9_263;
const RETIRED_SHORT_HAIR: [Range<usize>; 2] = [1310..1502, 3451..4000];
const RETIRED_BACK_HAIR: [Range<usize>; 2] = [1310..3172, 4170..8522];
// Source slots retired when the edited Short Hair mesh replaced the old piece.
const REPLACED_SHORT_HAIR: [Range<usize>; 4] = [0..293, 294..385, 451..1049, 1319..1449];
// Source vertices used exclusively by the authored Short Hair omit pls faces.
const OMITTED_SHORT_HAIR: [Range<usize>; 21] = [
    195..265,
    268..334,
    337..342,
    592..712,
    1580..1596,
    1597..1613,
    1614..1622,
    1623..1635,
    1636..1643,
    1646..1817,
    1819..1822,
    1823..1911,
    1914..1939,
    1940..1965,
    1967..1981,
    1984..2008,
    2010..2037,
    2040..2043,
    2044..2052,
    2055..2059,
    2062..2201,
];
const INNER_LEG_VERTEX: usize = 3039;
const LEGACY_LEG_JOINTS: [u16; 4] = [7, 8, 4, 0];
const LEGACY_LEG_WEIGHTS: [u32; 4] = [0x3f52_0aa3, 0x3e0e_311c, 0x3d26_915b, 0];

pub(crate) fn fingerprint(bytes: &[u8]) -> u64 {
    extend_fingerprint(0xcbf2_9ce4_8422_2325, bytes)
}

fn extend_fingerprint(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub(super) struct Animation {
    duration: f32,
    nodes: Vec<Node>,
    base_pose: Vec<LocalPose>,
    local: Vec<LocalPose>,
    world: Vec<Mat4>,
    head_bind: Option<(usize, Mat4)>,
    body_bind: Option<(usize, Mat4)>,
    upper_body_bind: Option<(usize, Mat4)>,
    channels: Vec<Channel>,
    sections: Vec<Section>,
    greeting_knees: Option<GreetingKnees>,
    elbows: Option<ElbowSupport>,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
}

pub(super) struct PoseSample<'a> {
    pub(super) positions: &'a [[f32; 3]],
    pub(super) normals: &'a [[f32; 3]],
    pub(super) joint_world: &'a [Mat4],
}

#[derive(Clone, Default)]
pub(super) struct RigPose {
    pub(super) joints: Vec<Mat4>,
    pub(super) offset: Vec3,
}

impl RigPose {
    pub(super) fn save(&mut self, joints: &[Mat4], offset: Vec3) {
        self.joints.clear();
        self.joints.extend_from_slice(joints);
        self.offset = offset;
    }
}

#[derive(PartialEq)]
struct Node {
    parent: Option<usize>,
    rest: LocalPose,
}

#[derive(Clone, Copy, PartialEq)]
struct LocalPose {
    translation: Vec3,
    rotation: Quat,
    scale: Vec3,
}

struct Channel {
    node: usize,
    times: Vec<f32>,
    values: Keyframes,
}

enum Keyframes {
    Translations(Vec<Vec3>),
    Rotations(Vec<Quat>),
}

struct Section {
    vertices: Vec<Vertex>,
    joints: Vec<Joint>,
}

#[derive(Clone, PartialEq)]
struct Vertex {
    position: Vec3,
    normal: Vec3,
    joints: [u16; 4],
    weights: [f32; 4],
}

struct Joint {
    node: usize,
    inverse_bind: Mat4,
    skin_matrix: Mat4,
}

impl Animation {
    pub(super) fn procedural(glb: &[u8], materials: &[&str]) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse procedural humanoid GLB")?;
        Self::load_preview_rig(&asset, glb, materials)
    }

    pub(super) fn apply_procedural(
        &mut self,
        root: usize,
        translation: Vec3,
        rotations: &[(usize, Quat)],
    ) {
        self.local.copy_from_slice(&self.base_pose);
        self.local[root].translation += translation;
        for &(joint, rotation) in rotations {
            self.local[joint].rotation *= rotation;
        }
        self.update_world(None);
    }

    pub(super) fn prepare(clip_glb: &[u8], avatar_glb: &[u8], materials: &[&str]) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(clip_glb).context("parse animated humanoid GLB")?;
        let mut clips = asset.animations();
        let clip = clips.next().context("animated GLB has no Greeting clip")?;
        ensure!(
            clip.name() == Some("Greeting") && clips.next().is_none(),
            "expected exactly one Greeting clip"
        );
        let avatar = gltf::Gltf::from_slice(avatar_glb).context("parse embedded humanoid GLB")?;
        let mut animation = Self::load_preview_rig(&avatar, avatar_glb, materials)?;
        let mut clip_rig = Self::load_rig(&asset, materials)?;
        animation.adapt_legacy_clip_hair(&mut clip_rig, materials);
        if avatar_glb == crate::HUMANOID_GLB {
            animation.adapt_legacy_clip_face(&mut clip_rig, materials);
            animation.adapt_legacy_clip_body(&mut clip_rig, materials);
        }
        // Retargeted files can carry older positions and normals for the same skin.
        ensure!(
            animation.matches_rig(&clip_rig, |a, b| a.joints == b.joints
                && a.weights == b.weights),
            "Greeting differs from the embedded rig"
        );
        (animation.duration, animation.channels) = read_clip(&asset, clip, "Greeting")?;
        Ok(animation)
    }

    pub(super) fn nod(glb: &[u8], materials: &[&str], greeting: Option<&mut Self>) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(glb).context("parse Nod humanoid GLB")?;
        let mut animation = Self::load_preview_rig(&asset, glb, materials)?;
        let recovery = if let Some(greeting) = greeting {
            ensure!(
                animation.compatible_rig(greeting),
                "Greeting differs from the embedded rig"
            );
            greeting.sample_local(greeting.duration());
            animation.base_pose.copy_from_slice(&greeting.local);
            ARM_RECOVERY_SECONDS
        } else {
            0.0
        };
        animation.duration = recovery + NOD_SECONDS;

        // +X is the model's right, Y is up, and the avatar faces -Z.
        // Let the shoulders and upper arms lead, with the wrists settling last.
        let arm_progress: Vec<f32> = if recovery > 0.0 {
            (0..NOD_KEY_COUNT)
                .map(|key| key as f32 / (NOD_KEY_COUNT - 1) as f32)
                .collect()
        } else {
            vec![1.0]
        };
        let arm_times: Vec<f32> = arm_progress.iter().map(|t| t * recovery).collect();
        for (name, offset, start, end) in [
            ("J_Bip_L_Shoulder", Quat::IDENTITY, 0.0, 0.82),
            ("J_Bip_R_Shoulder", Quat::IDENTITY, 0.0, 0.82),
            (
                "J_Bip_L_UpperArm",
                Quat::from_rotation_z(74.0_f32.to_radians()),
                0.0,
                0.86,
            ),
            (
                "J_Bip_R_UpperArm",
                Quat::from_rotation_z(-74.0_f32.to_radians()),
                0.0,
                0.86,
            ),
            (
                "J_Bip_L_LowerArm",
                Quat::from_rotation_y(-12.0_f32.to_radians()),
                0.06,
                0.94,
            ),
            (
                "J_Bip_R_LowerArm",
                Quat::from_rotation_y(12.0_f32.to_radians()),
                0.06,
                0.94,
            ),
            ("J_Bip_L_Hand", Quat::IDENTITY, 0.14, 1.0),
            ("J_Bip_R_Hand", Quat::IDENTITY, 0.14, 1.0),
        ] {
            let node = joint_named(&asset, name)?;
            let from = animation.base_pose[node].rotation;
            let relaxed = animation.nodes[node].rest.rotation * offset;
            let values = arm_progress
                .iter()
                .map(|&progress| {
                    from.slerp(relaxed, smoothstep((progress - start) / (end - start)))
                })
                .collect();
            animation.channels.push(Channel {
                node,
                times: arm_times.clone(),
                values: Keyframes::Rotations(values),
            });
        }

        let times: Vec<f32> = (0..NOD_KEY_COUNT)
            .map(|key| recovery + NOD_SECONDS * (key as f32 / (NOD_KEY_COUNT - 1) as f32))
            .collect();
        // The head leads the movement. Give the neck and torso smaller
        // rotations so the dip doesn't look like a head turning on a hinge.
        for (name, degrees, lag) in [
            ("J_Bip_C_Head", -15.0_f32, 0.0),
            ("J_Bip_C_Neck", -6.0_f32, 0.03),
            ("J_Bip_C_Chest", -2.0_f32, 0.06),
            ("J_Bip_C_Spine", -1.0_f32, 0.09),
        ] {
            let node = joint_named(&asset, name)?;
            let neutral = animation.base_pose[node].rotation;
            let values = times
                .iter()
                .map(|&time| {
                    let amount = nod_amount(time - recovery - lag);
                    neutral * Quat::from_rotation_x(degrees.to_radians() * amount)
                })
                .collect();
            animation.channels.push(Channel {
                node,
                times: times.clone(),
                values: Keyframes::Rotations(values),
            });
        }
        Ok(animation)
    }

    fn load_preview_rig(asset: &gltf::Gltf, glb: &[u8], materials: &[&str]) -> Result<Self> {
        let rig = Self::load_rig(asset, materials)?;
        // The host reel exporter uses a joint palette, which cannot transport normals
        // from the deformed triangles. The hammer-curl exporter opts in on its CPU rig.
        if cfg!(target_os = "trueos")
            && glb == crate::HUMANOID_GLB
            && let Some(section) = materials
                .iter()
                .position(|&name| name == crate::mesh::BODY_MATERIAL)
        {
            let mut rig = rig;
            rig.elbows = Some(ElbowSupport::prepare(&rig, asset, section)?);
            return Ok(rig);
        }
        Ok(rig)
    }

    fn load_rig(asset: &gltf::Gltf, materials: &[&str]) -> Result<Self> {
        let blob = asset
            .blob
            .as_deref()
            .context("humanoid GLB has no BIN chunk")?;
        let embedded = |buffer: gltf::Buffer<'_>| {
            matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob)
        };
        let mut nodes = asset
            .nodes()
            .map(|node| {
                let (translation, rotation, scale) = node.transform().decomposed();
                let translation = Vec3::from_array(translation);
                let rotation = Quat::from_array(rotation);
                let scale = Vec3::from_array(scale);
                let length_squared = rotation.length_squared();
                ensure!(
                    translation.is_finite()
                        && length_squared.is_finite()
                        && length_squared > f32::EPSILON
                        && scale.is_finite(),
                    "invalid humanoid rest transform"
                );
                Ok(Node {
                    parent: None,
                    rest: LocalPose {
                        translation,
                        rotation: rotation.normalize(),
                        scale,
                    },
                })
            })
            .collect::<Result<Vec<_>>>()?;
        for parent in asset.nodes() {
            for child in parent.children() {
                // The baked asset preserves AvatarSample_B's parent-first node order.
                let parent_index = parent.index();
                ensure!(
                    parent_index < child.index()
                        && nodes[child.index()].parent.replace(parent_index).is_none(),
                    "invalid humanoid node hierarchy"
                );
            }
        }

        let mut sections = Vec::with_capacity(materials.len());
        for &name in materials {
            let (node, primitive) = asset
                .nodes()
                .find_map(|node| {
                    let primitive = node
                        .mesh()?
                        .primitives()
                        .find(|primitive| primitive.material().name() == Some(name))?;
                    Some((node, primitive))
                })
                .with_context(|| format!("missing skinned preview material {name}"))?;
            ensure!(
                primitive.mode() == gltf::mesh::Mode::Triangles,
                "expected skin triangles"
            );
            let skin = node.skin().context("preview mesh has no skin")?;
            let joint_count = skin.joints().len();
            let inverse_binds = skin
                .reader(embedded)
                .read_inverse_bind_matrices()
                .context("humanoid skin has no inverse bind matrices")?;
            ensure!(
                joint_count != 0 && inverse_binds.len() == joint_count,
                "humanoid inverse bind count mismatches its skin"
            );
            let joints = skin
                .joints()
                .zip(inverse_binds)
                .map(|(joint, matrix)| {
                    let inverse_bind = Mat4::from_cols_array_2d(&matrix);
                    ensure!(inverse_bind.is_finite(), "nonfinite inverse bind matrix");
                    Ok(Joint {
                        node: joint.index(),
                        inverse_bind,
                        skin_matrix: Mat4::IDENTITY,
                    })
                })
                .collect::<Result<Vec<_>>>()?;

            let reader = primitive.reader(embedded);
            let positions = reader.read_positions().context("missing skin positions")?;
            let normals = reader.read_normals().context("missing skin normals")?;
            let joint_indices = reader
                .read_joints(0)
                .context("missing skin joints")?
                .into_u16();
            let weights = reader
                .read_weights(0)
                .context("missing skin weights")?
                .into_f32();
            ensure!(
                positions.len() != 0
                    && positions.len() == normals.len()
                    && positions.len() == joint_indices.len()
                    && positions.len() == weights.len(),
                "inconsistent humanoid skin vertex attributes"
            );
            let vertices = positions
                .zip(normals)
                .zip(joint_indices)
                .zip(weights)
                .map(|(((position, normal), joints), weights)| {
                    let position = Vec3::from_array(position);
                    let normal = Vec3::from_array(normal);
                    let normal_length_squared = normal.length_squared();
                    let total: f32 = weights.iter().sum();
                    ensure!(
                        position.is_finite()
                            && normal_length_squared.is_finite()
                            && normal_length_squared > f32::EPSILON
                            && joints.iter().all(|&joint| usize::from(joint) < joint_count)
                            && weights
                                .iter()
                                .all(|&weight| weight.is_finite() && weight >= 0.0)
                            && total.is_finite()
                            && total > f32::EPSILON,
                        "invalid humanoid skin vertex"
                    );
                    Ok(Vertex {
                        position,
                        normal,
                        joints,
                        weights: weights.map(|weight| weight / total),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            sections.push(Section { vertices, joints });
        }

        let joint_bind = |name| {
            let index = asset
                .nodes()
                .find(|node| node.name() == Some(name))?
                .index();
            sections
                .iter()
                .flat_map(|part| &part.joints)
                .find(|joint| joint.node == index)
                .map(|joint| (index, joint.inverse_bind))
        };
        let head_bind = joint_bind("J_Bip_C_Head");
        let body_bind = joint_bind("J_Bip_C_Hips");
        let upper_body_bind =
            joint_bind("J_Bip_C_UpperChest").or_else(|| joint_bind("J_Bip_C_Chest"));
        let base_pose: Vec<_> = nodes.iter().map(|node| node.rest).collect();
        let world = vec![Mat4::IDENTITY; nodes.len()];
        let vertex_count = sections.iter().map(|part| part.vertices.len()).sum();
        Ok(Self {
            duration: 0.0,
            nodes,
            local: base_pose.clone(),
            base_pose,
            world,
            head_bind,
            body_bind,
            upper_body_bind,
            channels: Vec::new(),
            sections,
            greeting_knees: None,
            elbows: None,
            positions: vec![[0.0; 3]; vertex_count],
            normals: vec![[0.0; 3]; vertex_count],
        })
    }

    pub(super) fn duration(&self) -> f32 {
        self.duration
    }

    /// Identify the decoded motion independently of its GLB mesh and packing.
    pub(crate) fn motion_signature(&self) -> u64 {
        let mut channels: Vec<_> = self.channels.iter().collect();
        channels.sort_unstable_by_key(|channel| {
            (
                channel.node,
                matches!(channel.values, Keyframes::Rotations(_)),
            )
        });
        let mut signature = fingerprint(b"EmoModel decoded motion v1");
        let mut append = |bytes: &[u8]| signature = extend_fingerprint(signature, bytes);
        append(&self.duration.to_le_bytes());
        append(&(channels.len() as u64).to_le_bytes());
        for channel in channels {
            append(&(channel.node as u64).to_le_bytes());
            append(&[u8::from(matches!(channel.values, Keyframes::Rotations(_)))]);
            append(&(channel.times.len() as u64).to_le_bytes());
            for time in &channel.times {
                append(&time.to_le_bytes());
            }
            match &channel.values {
                Keyframes::Translations(values) => {
                    for value in values {
                        append(value.to_array().map(f32::to_le_bytes).as_flattened());
                    }
                }
                Keyframes::Rotations(values) => {
                    for value in values {
                        append(value.to_array().map(f32::to_le_bytes).as_flattened());
                    }
                }
            }
        }
        signature
    }

    pub(super) fn compatible_rig(&self, other: &Self) -> bool {
        self.matches_rig(other, Vertex::eq)
    }

    fn adapt_legacy_clip_hair(&self, clip: &mut Self, materials: &[&str]) {
        let Some(hair) = materials
            .iter()
            .position(|&name| name == crate::mesh::HAIR_MATERIAL)
        else {
            return;
        };
        let old_hair = &mut clip.sections[hair].vertices;
        let target = &self.sections[hair].vertices;
        if !matches!(
            target.len(),
            HAIR_VERTICES
                | UNSPLIT_FRONT_HAIR_VERTICES
                | PREVIOUS_HAIR_VERTICES
                | RESTORED_HAIR_VERTICES
                | PRUNED_HAIR_VERTICES
                | SHORT_PRUNED_HAIR_VERTICES
        ) {
            return;
        }

        // Apply each asset revision in order before comparing vertex weights.
        if old_hair.len() == LEGACY_HAIR_VERTICES {
            for range in RETIRED_SHORT_HAIR.into_iter().rev() {
                drop(old_hair.drain(range));
            }
        }
        if target.len() != SHORT_PRUNED_HAIR_VERTICES
            && old_hair.len() == SHORT_PRUNED_HAIR_VERTICES
        {
            for range in RETIRED_BACK_HAIR.into_iter().rev() {
                drop(old_hair.drain(range));
            }
        }
        if matches!(
            target.len(),
            HAIR_VERTICES | UNSPLIT_FRONT_HAIR_VERTICES | PREVIOUS_HAIR_VERTICES
        ) && matches!(
            old_hair.len(),
            PRUNED_HAIR_VERTICES | RESTORED_HAIR_VERTICES
        ) {
            for range in OMITTED_SHORT_HAIR.into_iter().rev() {
                drop(old_hair.drain(range));
            }
        }
        if matches!(target.len(), HAIR_VERTICES | UNSPLIT_FRONT_HAIR_VERTICES) {
            if target.len() == HAIR_VERTICES && old_hair.len() == UNSPLIT_FRONT_HAIR_VERTICES {
                old_hair.truncate(RETAINED_HAIR_PREFIX_VERTICES);
            } else if matches!(
                old_hair.len(),
                PREVIOUS_HAIR_PREFIX_VERTICES | PREVIOUS_HAIR_VERTICES
            ) {
                for range in REPLACED_SHORT_HAIR.into_iter().rev() {
                    drop(old_hair.drain(range));
                }
            } else {
                return;
            }
            // The clip supplies joint motion. Use the embedded replacement
            // hair and any restored curls that predate the clip's layout.
            old_hair.extend_from_slice(&target[old_hair.len()..]);
            return;
        }
        let prefix = match target.len() {
            PREVIOUS_HAIR_VERTICES => PREVIOUS_HAIR_PREFIX_VERTICES,
            RESTORED_HAIR_VERTICES => PRUNED_HAIR_VERTICES,
            _ => return,
        };
        if old_hair.len() == prefix {
            // Clips supply joint motion, so use the embedded skin for the
            // restored short hair when that suffix is absent from the clip.
            old_hair.extend_from_slice(&target[prefix..]);
        }
    }

    fn adapt_legacy_clip_face(&self, clip: &mut Self, materials: &[&str]) {
        use crate::mesh::{
            AUTHORED_FACE_VERTICES, FACE_MATERIAL, LEGACY_FACE_VERTICES, MOUTH_MATERIAL,
        };

        for (section, &material) in materials.iter().enumerate() {
            if !matches!(material, FACE_MATERIAL | MOUTH_MATERIAL) {
                continue;
            }
            let canonical = &self.sections[section].vertices;
            let legacy = &mut clip.sections[section].vertices;
            if canonical.len() == AUTHORED_FACE_VERTICES && legacy.len() == LEGACY_FACE_VERTICES {
                // Face Skin and Face Mouth share the accessor. Preserve the old
                // skin records in both sections for the compatibility check.
                legacy.extend_from_slice(&canonical[LEGACY_FACE_VERTICES..]);
            }
        }
    }

    fn adapt_legacy_clip_body(&self, clip: &mut Self, materials: &[&str]) {
        use crate::mesh::{
            AUTHORED_BODY_VERTICES, BODY_MATERIAL, BODY_VERTICES_BEFORE_NECK,
            BODY_VERTICES_BEFORE_TORSO, BODY_VERTICES_WITH_TOENAILS, LEGACY_BODY_VERTICES,
        };

        let Some(body) = materials.iter().position(|&name| name == BODY_MATERIAL) else {
            return;
        };
        let canonical = &self.sections[body].vertices;
        let legacy = &mut clip.sections[body].vertices;
        // The edited inner leg uses a retired slot with interpolated weights.
        // Installed motion files can carry the exact old record for that slot.
        if let (Some(canonical), Some(legacy)) = (
            canonical.get(INNER_LEG_VERTEX),
            legacy.get_mut(INNER_LEG_VERTEX),
        ) && legacy.joints == LEGACY_LEG_JOINTS
            && legacy.weights.map(f32::to_bits) == LEGACY_LEG_WEIGHTS
        {
            legacy.joints = canonical.joints;
            legacy.weights = canonical.weights;
        }
        if matches!(
            legacy.len(),
            LEGACY_BODY_VERTICES
                | BODY_VERTICES_WITH_TOENAILS
                | BODY_VERTICES_BEFORE_TORSO
                | BODY_VERTICES_BEFORE_NECK
        ) && canonical.len() == AUTHORED_BODY_VERTICES
        {
            // Installed clips can predate the added toe, leg, torso, or neck vertices.
            // Their existing skin records are still checked against the embedded rig.
            legacy.extend_from_slice(&canonical[legacy.len()..]);
        }
    }

    fn matches_rig(&self, other: &Self, vertices_match: impl Fn(&Vertex, &Vertex) -> bool) -> bool {
        self.nodes == other.nodes
            && self.sections.len() == other.sections.len()
            && self
                .sections
                .iter()
                .zip(&other.sections)
                .all(|(left, right)| {
                    left.vertices.len() == right.vertices.len()
                        && left
                            .vertices
                            .iter()
                            .zip(&right.vertices)
                            .all(|(a, b)| vertices_match(a, b))
                        && left.joints.len() == right.joints.len()
                        && left
                            .joints
                            .iter()
                            .zip(&right.joints)
                            .all(|(a, b)| a.node == b.node && a.inverse_bind == b.inverse_bind)
                })
    }

    pub(super) fn apply(&mut self, elapsed_seconds: f32) {
        self.sample_local(elapsed_seconds);
        self.update_world(None);
    }

    pub(super) fn enable_greeting_knee_support(
        &mut self,
        avatar_glb: &[u8],
        body_section: usize,
    ) -> Result<()> {
        self.greeting_knees = Some(GreetingKnees::prepare(self, avatar_glb, body_section)?);
        Ok(())
    }

    #[cfg(not(target_os = "trueos"))]
    #[allow(dead_code)]
    pub(super) fn enable_elbow_support(&mut self, glb: &[u8], body_section: usize) -> Result<()> {
        let avatar = gltf::Gltf::from_slice(glb).context("parse elbow support humanoid GLB")?;
        self.elbows = Some(ElbowSupport::prepare(self, &avatar, body_section)?);
        Ok(())
    }

    pub(super) fn blend_pose(
        &mut self,
        from: &RigPose,
        to_joints: &[Mat4],
        to_offset: Vec3,
        weight: f32,
    ) {
        for (index, node) in self.nodes.iter().enumerate() {
            let local = |joints: &[Mat4], offset: Vec3| {
                node.parent.map_or_else(
                    || Mat4::from_translation(offset) * joints[index],
                    |parent| joints[parent].inverse() * joints[index],
                )
            };
            let (from_scale, from_rotation, from_translation) =
                local(&from.joints, from.offset).to_scale_rotation_translation();
            let (to_scale, to_rotation, to_translation) =
                local(to_joints, to_offset).to_scale_rotation_translation();
            self.local[index] = LocalPose {
                translation: from_translation.lerp(to_translation, weight),
                rotation: from_rotation
                    .normalize()
                    .slerp(to_rotation.normalize(), weight),
                scale: from_scale.lerp(to_scale, weight),
            };
        }
        self.update_world(None);
    }

    #[cfg(any(target_os = "trueos", test))]
    pub(super) fn bind_positions(
        &self,
        section: usize,
    ) -> impl ExactSizeIterator<Item = Vec3> + '_ {
        self.sections[section]
            .vertices
            .iter()
            .map(|vertex| vertex.position)
    }

    pub(super) fn apply_bind_normals(
        &mut self,
        section: usize,
        normals: &[[f32; 3]],
    ) -> Result<()> {
        let part = self
            .sections
            .get_mut(section)
            .context("missing normal map mesh section")?;
        ensure!(
            part.vertices.len() == normals.len(),
            "normal map vertex count changed"
        );
        for (vertex, &normal) in part.vertices.iter_mut().zip(normals) {
            vertex.normal = Vec3::from_array(normal);
        }
        Ok(())
    }

    pub(super) fn head_from_bind(&self) -> Option<Mat4> {
        self.head_bind.map(|(head, bind)| self.world[head] * bind)
    }

    pub(super) fn upper_body_bind(&self) -> Option<(usize, Mat4)> {
        self.upper_body_bind
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn hips_joint(&self) -> Option<usize> {
        self.body_bind.map(|(hips, _)| hips)
    }

    pub(super) fn body_yaw(&self) -> Option<Quat> {
        let (hips, bind) = self.body_bind?;
        Some(crate::hair_body::body_yaw(self.world[hips] * bind))
    }

    pub(super) fn joint_position(&self, node: usize) -> Vec3 {
        self.world[node].w_axis.truncate()
    }

    pub(super) fn joint_transform(&self, node: usize) -> Mat4 {
        self.world[node]
    }

    pub(super) fn joint_transforms(&self) -> &[Mat4] {
        &self.world
    }

    pub(super) fn orient_joint(&mut self, joint: usize, rotation: Quat) {
        self.place_joint(joint, self.joint_position(joint), rotation);
    }

    pub(super) fn place_joint(&mut self, joint: usize, position: Vec3, rotation: Quat) {
        let world = self.world[joint];
        let (scale, _, _) = world.to_scale_rotation_translation();
        let target = Mat4::from_scale_rotation_translation(scale, rotation, position);
        self.transform_joint_tree(joint, target * world.inverse());
    }

    /// Pose a subtree from its rest rotations in parent-first order.
    pub(super) fn apply_joint_offsets(&mut self, offsets: &[(usize, Quat)]) {
        for &(index, offset) in offsets {
            let node = &self.nodes[index];
            let pose = node.rest;
            let local = Mat4::from_scale_rotation_translation(
                pose.scale,
                pose.rotation * offset,
                pose.translation,
            );
            let target = node
                .parent
                .map_or(local, |parent| self.world[parent] * local);
            self.transform_joint_tree(index, target * self.world[index].inverse());
        }
    }

    pub(super) fn skin_point(&self, section: usize, index: usize) -> Vec3 {
        let part = &self.sections[section];
        let vertex = &part.vertices[index];
        let position = vertex
            .joints
            .iter()
            .zip(vertex.weights)
            .filter(|(_, weight)| *weight > 0.0)
            .map(|(&joint, weight)| {
                let joint = &part.joints[usize::from(joint)];
                (self.world[joint.node] * joint.inverse_bind).transform_point3(vertex.position)
                    * weight
            })
            .sum::<Vec3>();
        position
            + self.greeting_knees.as_ref().map_or(Vec3::ZERO, |knees| {
                knees.point_delta(section, index, part, &self.world)
            })
    }

    /// Set one foot's world-space placement with a two-bone leg solve. The
    /// authored pose provides the leg lengths and the side of the knee bend.
    pub(super) fn place_foot(&mut self, joints: [usize; 3], target: Vec3, rotation: Quat) {
        let [thigh, shin, foot] = joints;
        let [hip, knee, ankle] = joints.map(|joint| self.joint_position(joint));
        let upper = knee - hip;
        let lower = ankle - knee;
        let upper_len = upper.length();
        let lower_len = lower.length();
        let forward = (ankle - hip).normalize();
        let bend = upper - forward * upper.dot(forward);
        let Some([new_knee, new_ankle]) =
            two_bone_positions(hip, target, [upper_len, lower_len], bend)
        else {
            return;
        };

        let rotate_upper = Quat::from_rotation_arc(upper.normalize(), (new_knee - hip).normalize());
        self.transform_joint_tree(thigh, around(hip, rotate_upper));
        let rotate_lower = Quat::from_rotation_arc(
            (rotate_upper * lower).normalize(),
            (new_ankle - new_knee).normalize(),
        );
        self.transform_joint_tree(shin, around(new_knee, rotate_lower));
        self.place_joint(foot, new_ankle, rotation);
    }

    fn transform_joint_tree(&mut self, root: usize, transform: Mat4) {
        for index in root..self.nodes.len() {
            let mut node = Some(index);
            while let Some(child) = node.filter(|&child| child > root) {
                node = self.nodes[child].parent;
            }
            if node == Some(root) {
                self.world[index] = transform * self.world[index];
            }
        }
    }

    #[cfg(test)]
    pub(super) fn sample_with_normals(&mut self, elapsed_seconds: f32) -> PoseSample<'_> {
        self.apply(elapsed_seconds);
        self.skin()
    }

    /// Blend joint-local transforms before skinning. Check rig compatibility once
    /// before baking a sequence between the two actions.
    pub(super) fn apply_blended(
        &mut self,
        elapsed_seconds: f32,
        other: &mut Self,
        other_seconds: f32,
        weight: f32,
    ) {
        self.sample_local(elapsed_seconds);
        other.sample_local(other_seconds);
        let weight = if weight.is_nan() {
            0.0
        } else {
            weight.clamp(0.0, 1.0)
        };
        self.update_world(Some((&other.local, weight)));
    }

    #[cfg(test)]
    fn sample_blended_with_normals(
        &mut self,
        elapsed_seconds: f32,
        other: &mut Self,
        other_seconds: f32,
        weight: f32,
    ) -> PoseSample<'_> {
        self.apply_blended(elapsed_seconds, other, other_seconds, weight);
        self.skin()
    }

    fn sample_local(&mut self, elapsed_seconds: f32) {
        let time = if elapsed_seconds.is_nan() {
            0.0
        } else {
            elapsed_seconds.clamp(0.0, self.duration)
        };
        self.local.copy_from_slice(&self.base_pose);
        for channel in &self.channels {
            let (from, to, blend) = keyframe_interval(&channel.times, time);
            let pose = &mut self.local[channel.node];
            match &channel.values {
                Keyframes::Translations(values) => {
                    pose.translation = values[from].lerp(values[to], blend);
                }
                Keyframes::Rotations(values) => {
                    pose.rotation = values[from].slerp(values[to], blend);
                }
            }
        }
    }

    fn update_world(&mut self, blend: Option<(&[LocalPose], f32)>) {
        for (index, (node, &pose)) in self.nodes.iter().zip(&self.local).enumerate() {
            let pose = match blend {
                None | Some((_, 0.0)) => pose,
                Some((other, 1.0)) => other[index],
                Some((other, weight)) => {
                    let other = other[index];
                    LocalPose {
                        translation: pose.translation.lerp(other.translation, weight),
                        rotation: pose.rotation.slerp(other.rotation, weight),
                        scale: pose.scale.lerp(other.scale, weight),
                    }
                }
            };
            let local =
                Mat4::from_scale_rotation_translation(pose.scale, pose.rotation, pose.translation);
            self.world[index] = node
                .parent
                .map_or(local, |parent| self.world[parent] * local);
        }
    }

    pub(super) fn skin_from_world(&mut self, world: &[Mat4]) -> Result<PoseSample<'_>> {
        ensure!(
            self.world.len() == world.len(),
            "posed rig node count changed"
        );
        self.world.copy_from_slice(world);
        Ok(self.skin())
    }

    pub(super) fn skin(&mut self) -> PoseSample<'_> {
        let mut destination = self.positions.iter_mut().zip(&mut self.normals);
        for part in &mut self.sections {
            for joint in &mut part.joints {
                // This maps bind-space vertices straight into world space.
                joint.skin_matrix = self.world[joint.node] * joint.inverse_bind;
            }
            for vertex in &part.vertices {
                let mut position = Vec3::ZERO;
                let mut normal = Vec3::ZERO;
                for (joint, weight) in vertex.joints.into_iter().zip(vertex.weights) {
                    if weight > 0.0 {
                        let matrix = part.joints[usize::from(joint)].skin_matrix;
                        position += matrix.transform_point3(vertex.position) * weight;
                        // AvatarSample_B's joints and inverse binds are rigid transforms.
                        normal += matrix.transform_vector3(vertex.normal) * weight;
                    }
                }
                let (skinned_position, skinned_normal) =
                    destination.next().expect("sized in prepare");
                *skinned_position = position.to_array();
                *skinned_normal = normal
                    .try_normalize()
                    .unwrap_or_else(|| vertex.normal.normalize())
                    .to_array();
            }
        }
        if let Some(knees) = &self.greeting_knees {
            knees.apply(&self.sections, &mut self.positions, &mut self.normals);
        }
        if let Some(elbows) = &mut self.elbows {
            elbows.apply(&self.sections, &self.positions, &mut self.normals);
        }
        PoseSample {
            positions: &self.positions,
            normals: &self.normals,
            joint_world: &self.world,
        }
    }
}

/// Orient an arm from directions measured outward, upward and back from the chest.
pub(super) fn mirrored_arm_rotations(
    sign: f32,
    [elbow, forearm]: [[f32; 3]; 2],
    [wrist_yaw, wrist_bend]: [f32; 2],
) -> [Quat; 3] {
    let mirror = |[x, y, z]: [f32; 3]| Vec3::new(sign * x, y, z).normalize();
    let upper = mirror(elbow);
    let fore = mirror(forearm);
    let y = sign * upper.cross(fore).normalize();
    let orient = |direction: Vec3| {
        let x = sign * direction;
        Quat::from_mat3(&Mat3::from_cols(x, y, x.cross(y))).normalize()
    };
    let upper = orient(upper);
    [
        upper,
        upper.conjugate() * orient(fore),
        Quat::from_rotation_y((sign * wrist_yaw).to_radians())
            * Quat::from_rotation_z((sign * wrist_bend).to_radians()),
    ]
}

pub(super) fn two_bone_positions(
    root: Vec3,
    target: Vec3,
    [upper, lower]: [f32; 2],
    bend: Vec3,
) -> Option<[Vec3; 2]> {
    let axis = (target - root).try_normalize()?;
    let distance = target
        .distance(root)
        .clamp((upper - lower).abs() + 1e-5, upper + lower - 1e-5);
    let pole = (bend - axis * bend.dot(axis))
        .try_normalize()
        .unwrap_or_else(|| axis.any_orthonormal_vector());
    let along = (upper * upper - lower * lower + distance * distance) / (2.0 * distance);
    let height = (upper * upper - along * along).max(0.0).sqrt();
    Some([root + axis * along + pole * height, root + axis * distance])
}

fn around(point: Vec3, rotation: Quat) -> Mat4 {
    Mat4::from_rotation_translation(rotation, point - rotation * point)
}

fn read_clip(
    asset: &gltf::Gltf,
    clip: gltf::animation::Animation<'_>,
    title: &str,
) -> Result<(f32, Vec<Channel>)> {
    let blob = asset
        .blob
        .as_deref()
        .with_context(|| format!("{title} GLB has no BIN chunk"))?;
    let embedded = |buffer: gltf::Buffer<'_>| {
        matches!(buffer.source(), gltf::buffer::Source::Bin).then_some(blob)
    };
    let mut properties = vec![[false; 2]; asset.nodes().len()];
    let mut duration = 0.0_f32;
    let mut channels = Vec::new();
    for channel in clip.channels() {
        ensure!(
            channel.sampler().interpolation() == Interpolation::Linear,
            "expected linear {title} interpolation"
        );
        let reader = channel.reader(embedded);
        let times: Vec<_> = reader
            .read_inputs()
            .with_context(|| format!("missing {title} input times"))?
            .collect();
        ensure!(
            times.first().is_some_and(|&time| time >= 0.0)
                && times.iter().all(|time| time.is_finite())
                && times.windows(2).all(|pair| pair[0] < pair[1]),
            "invalid {title} input times"
        );
        duration = duration.max(*times.last().expect("checked nonempty times"));
        let target = channel.target();
        let node = target.node().index();
        let outputs = reader
            .read_outputs()
            .with_context(|| format!("missing {title} outputs"))?;
        let (property, values) = match (target.property(), outputs) {
            (Property::Translation, ReadOutputs::Translations(translations)) => {
                let values: Vec<_> = translations.map(Vec3::from_array).collect();
                ensure!(
                    values.len() == times.len() && values.iter().all(|value| value.is_finite()),
                    "invalid {title} translation keys"
                );
                (0, Keyframes::Translations(values))
            }
            (Property::Rotation, ReadOutputs::Rotations(rotations)) => {
                let values = rotations
                    .into_f32()
                    .map(|value| {
                        let rotation = Quat::from_array(value);
                        let length_squared = rotation.length_squared();
                        ensure!(
                            length_squared.is_finite() && length_squared > f32::EPSILON,
                            "invalid {title} rotation key"
                        );
                        Ok(rotation.normalize())
                    })
                    .collect::<Result<Vec<_>>>()?;
                ensure!(
                    values.len() == times.len(),
                    "invalid {title} rotation count"
                );
                (1, Keyframes::Rotations(values))
            }
            _ => anyhow::bail!("expected skeletal {title} translation or rotation"),
        };
        ensure!(
            !core::mem::replace(&mut properties[node][property], true),
            "duplicate {title} channel"
        );
        channels.push(Channel {
            node,
            times,
            values,
        });
    }
    ensure!(duration > 0.0, "empty {title} clip");
    Ok((duration, channels))
}

fn joint_named(asset: &gltf::Gltf, name: &str) -> Result<usize> {
    asset
        .nodes()
        .find(|node| node.name() == Some(name))
        .map(|node| node.index())
        .with_context(|| format!("missing humanoid joint {name}"))
}

fn nod_amount(time: f32) -> f32 {
    smoothstep((time - 0.14) / 0.42) - smoothstep((time - 0.66) / 0.48)
}

fn smoothstep(value: f32) -> f32 {
    let t = value.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn keyframe_interval(times: &[f32], time: f32) -> (usize, usize, f32) {
    let next = times.partition_point(|&key| key <= time);
    if next == 0 || next == times.len() {
        let key = next.saturating_sub(1);
        return (key, key, 0.0);
    }
    let previous = next - 1;
    let blend = (time - times[previous]) / (times[next] - times[previous]);
    (previous, next, blend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::PREVIEW_MATERIALS;

    #[test]
    fn static_avatar_does_not_supply_a_greeting_clip() {
        let avatar = crate::HUMANOID_GLB;
        assert!(Animation::prepare(avatar, avatar, &PREVIEW_MATERIALS).is_err());
    }

    #[test]
    fn motion_signature_uses_key_times_and_values_in_channel_order_independently() {
        let avatar = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let mut motion = Animation::load_rig(&avatar, &PREVIEW_MATERIALS).unwrap();
        motion.duration = 1.0;
        motion.channels = vec![
            Channel {
                node: 1,
                times: vec![0.0, 0.5, 1.0],
                values: Keyframes::Translations(vec![Vec3::ZERO, Vec3::Y, Vec3::ZERO]),
            },
            Channel {
                node: 1,
                times: vec![0.0],
                values: Keyframes::Rotations(vec![Quat::IDENTITY]),
            },
        ];
        let original = motion.motion_signature();
        motion.channels.reverse();
        assert_eq!(motion.motion_signature(), original);

        motion.channels[1].times[1] = 0.6;
        assert_ne!(motion.motion_signature(), original);
        motion.channels[1].times[1] = 0.5;
        let Keyframes::Translations(values) = &mut motion.channels[1].values else {
            unreachable!();
        };
        values[1] = Vec3::Z;
        assert_ne!(motion.motion_signature(), original);
        assert_eq!(fingerprint(b"hello"), 0xa430_d846_80aa_bd0b);
    }

    #[test]
    fn legacy_hair_revisions_keep_their_compatible_rig() {
        const RETAINED_PREFIX: usize = 345;
        const REPLACED_FRONT_HAIR: [Range<usize>; 1] =
            [RETAINED_HAIR_PREFIX_VERTICES..UNSPLIT_FRONT_HAIR_VERTICES];
        let asset = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let canonical = Animation::load_rig(&asset, &PREVIEW_MATERIALS).unwrap();
        for (retained, stages, expected_count) in [
            (HAIR_VERTICES, &[][..], HAIR_VERTICES),
            (
                RETAINED_HAIR_PREFIX_VERTICES,
                &[&REPLACED_FRONT_HAIR[..]][..],
                UNSPLIT_FRONT_HAIR_VERTICES,
            ),
            (
                RETAINED_HAIR_PREFIX_VERTICES,
                &[&REPLACED_SHORT_HAIR[..]][..],
                PREVIOUS_HAIR_VERTICES,
            ),
            (
                RETAINED_HAIR_PREFIX_VERTICES,
                &[&REPLACED_SHORT_HAIR[..], &OMITTED_SHORT_HAIR[..]][..],
                RESTORED_HAIR_VERTICES,
            ),
            (
                RETAINED_PREFIX,
                &[&REPLACED_SHORT_HAIR[..], &OMITTED_SHORT_HAIR[..]][..],
                PRUNED_HAIR_VERTICES,
            ),
            (
                RETAINED_PREFIX,
                &[
                    &REPLACED_SHORT_HAIR[..],
                    &OMITTED_SHORT_HAIR[..],
                    &RETIRED_BACK_HAIR[..],
                ][..],
                SHORT_PRUNED_HAIR_VERTICES,
            ),
            (
                RETAINED_PREFIX,
                &[
                    &REPLACED_SHORT_HAIR[..],
                    &OMITTED_SHORT_HAIR[..],
                    &RETIRED_BACK_HAIR[..],
                    &RETIRED_SHORT_HAIR[..],
                ][..],
                LEGACY_HAIR_VERTICES,
            ),
        ] {
            let mut legacy = Animation::load_rig(&asset, &PREVIEW_MATERIALS).unwrap();
            legacy.sections[2].vertices.truncate(retained);
            let mut first_retained = 0;
            for range in stages.iter().flat_map(|ranges| *ranges) {
                if range.start <= first_retained {
                    first_retained += range.len();
                }
                legacy.sections[2].vertices.splice(
                    range.start..range.start,
                    std::iter::repeat_with(|| Vertex {
                        position: Vec3::ZERO,
                        normal: Vec3::Y,
                        joints: [0; 4],
                        weights: [1.0, 0.0, 0.0, 0.0],
                    })
                    .take(range.len()),
                );
            }
            assert_eq!(legacy.sections[2].vertices.len(), expected_count);
            legacy.sections[2].vertices[first_retained].joints[0] ^= 1;
            canonical.adapt_legacy_clip_hair(&mut legacy, &PREVIEW_MATERIALS);
            assert!(!canonical.compatible_rig(&legacy));
            legacy.sections[2].vertices[0].joints[0] ^= 1;
            assert!(canonical.compatible_rig(&legacy));
        }
    }

    #[test]
    fn legacy_motion_fills_both_face_sections_and_still_checks_their_old_skin() {
        use crate::mesh::{
            AUTHORED_FACE_VERTICES, BODY_MATERIAL, FACE_MATERIAL, LEGACY_FACE_VERTICES,
            MOUTH_MATERIAL,
        };

        let asset = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let materials = [MOUTH_MATERIAL, BODY_MATERIAL, FACE_MATERIAL];
        let canonical = Animation::load_rig(&asset, &materials).unwrap();
        let mut legacy = Animation::load_rig(&asset, &materials).unwrap();
        for section in [0, 2] {
            assert_eq!(
                legacy.sections[section].vertices.len(),
                AUTHORED_FACE_VERTICES
            );
            legacy.sections[section]
                .vertices
                .truncate(LEGACY_FACE_VERTICES);
        }
        assert!(!canonical.compatible_rig(&legacy));
        canonical.adapt_legacy_clip_face(&mut legacy, &materials);
        assert!(canonical.compatible_rig(&legacy));

        legacy.sections[0].vertices.truncate(LEGACY_FACE_VERTICES);
        let weight = legacy.sections[0].vertices[LEGACY_FACE_VERTICES - 1]
            .weights
            .iter_mut()
            .find(|weight| **weight > 0.0)
            .unwrap();
        *weight *= 0.5;
        canonical.adapt_legacy_clip_face(&mut legacy, &materials);
        assert!(!canonical.matches_rig(&legacy, |a, b| {
            a.joints == b.joints && a.weights == b.weights
        }));
    }

    #[test]
    fn legacy_motion_fills_known_body_suffixes_and_still_checks_the_existing_skin() {
        use crate::mesh::{
            AUTHORED_BODY_VERTICES, BODY_MATERIAL, BODY_VERTICES_BEFORE_NECK,
            BODY_VERTICES_BEFORE_TORSO, BODY_VERTICES_WITH_TOENAILS, LEGACY_BODY_VERTICES,
        };

        let asset = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let materials = [BODY_MATERIAL];
        let canonical = Animation::load_rig(&asset, &materials).unwrap();
        assert_eq!(canonical.sections[0].vertices.len(), AUTHORED_BODY_VERTICES);
        for prefix in [
            LEGACY_BODY_VERTICES,
            BODY_VERTICES_WITH_TOENAILS,
            BODY_VERTICES_BEFORE_TORSO,
            BODY_VERTICES_BEFORE_NECK,
        ] {
            let mut legacy = Animation::load_rig(&asset, &materials).unwrap();
            legacy.sections[0].vertices.truncate(prefix);
            assert!(!canonical.compatible_rig(&legacy));
            canonical.adapt_legacy_clip_body(&mut legacy, &materials);
            assert!(canonical.compatible_rig(&legacy));

            let vertices = &mut legacy.sections[0].vertices;
            vertices.truncate(prefix);
            vertices[prefix - 1].weights[0] *= 0.5;
            canonical.adapt_legacy_clip_body(&mut legacy, &materials);
            assert!(!canonical.matches_rig(&legacy, |a, b| {
                a.joints == b.joints && a.weights == b.weights
            }));
        }

        let mut legacy = Animation::load_rig(&asset, &materials).unwrap();
        legacy.sections[0]
            .vertices
            .truncate(BODY_VERTICES_WITH_TOENAILS - 1);
        canonical.adapt_legacy_clip_body(&mut legacy, &materials);
        assert!(!canonical.compatible_rig(&legacy));
    }

    #[test]
    fn authored_leg_uv_seams_share_skin_weights() {
        use crate::mesh::{BODY_MATERIAL, BODY_VERTICES_BEFORE_TORSO, BODY_VERTICES_WITH_TOENAILS};

        let asset = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let rig = Animation::load_rig(&asset, &[BODY_MATERIAL]).unwrap();
        let leg =
            &rig.sections[0].vertices[BODY_VERTICES_WITH_TOENAILS..BODY_VERTICES_BEFORE_TORSO];
        let mut seam_pairs = 0;
        for (index, vertex) in leg.iter().enumerate() {
            for other in leg[..index]
                .iter()
                .filter(|other| other.position == vertex.position)
            {
                assert_eq!(vertex.joints, other.joints);
                assert_eq!(vertex.weights, other.weights);
                seam_pairs += 1;
            }
        }
        assert!(seam_pairs > 0);
    }

    #[test]
    fn greeting_uses_canonical_geometry_and_rejects_a_changed_bind() {
        use gltf::{Semantic, binary::Glb};
        use serde_json::{Value, json};

        let avatar_bytes = crate::HUMANOID_GLB;
        let avatar = gltf::Gltf::from_slice(avatar_bytes).unwrap();
        let materials = [crate::mesh::BODY_MATERIAL];
        let (body, primitive) = avatar
            .nodes()
            .find_map(|node| {
                let primitive = node
                    .mesh()?
                    .primitives()
                    .find(|part| part.material().name() == Some(crate::mesh::BODY_MATERIAL))?;
                Some((node, primitive))
            })
            .unwrap();
        let offset =
            |accessor: gltf::Accessor<'_>| accessor.view().unwrap().offset() + accessor.offset();
        let hips = joint_named(&avatar, "J_Bip_C_Hips").unwrap();
        let canonical = Animation::load_rig(&avatar, &materials).unwrap();
        let hip_start = canonical.nodes[hips].rest.translation;
        let hip_end = hip_start + Vec3::X * 0.1;

        let mut clip = Glb::from_slice(avatar_bytes).unwrap();
        let mut document: Value = serde_json::from_slice(&clip.json).unwrap();
        let bin = clip.bin.as_mut().unwrap().to_mut();
        let old_x = offset(primitive.get(&Semantic::Positions).unwrap());
        let x = f32::from_le_bytes(bin[old_x..old_x + 4].try_into().unwrap());
        bin[old_x..old_x + 4].copy_from_slice(&(x + 0.005).to_le_bytes());
        let joints = offset(primitive.get(&Semantic::Joints(0)).unwrap())
            + INNER_LEG_VERTEX * size_of::<[u16; 4]>();
        let weights = offset(primitive.get(&Semantic::Weights(0)).unwrap())
            + INNER_LEG_VERTEX * size_of::<[f32; 4]>();
        for (bytes, value) in bin[joints..][..8]
            .chunks_exact_mut(2)
            .zip(LEGACY_LEG_JOINTS)
        {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
        for (bytes, bits) in bin[weights..][..16]
            .chunks_exact_mut(4)
            .zip(LEGACY_LEG_WEIGHTS)
        {
            bytes.copy_from_slice(&bits.to_le_bytes());
        }

        let view = document["bufferViews"].as_array().unwrap().len();
        let times = document["accessors"].as_array().unwrap().len();
        let motion_start = bin.len();
        bin.extend(
            [0.0_f32, 1.0]
                .into_iter()
                .chain(hip_start.to_array())
                .chain(hip_end.to_array())
                .flat_map(f32::to_le_bytes),
        );
        document["buffers"][0]["byteLength"] = json!(bin.len());
        document["bufferViews"].as_array_mut().unwrap().push(json!({
            "buffer": 0, "byteOffset": motion_start, "byteLength": bin.len() - motion_start
        }));
        document["accessors"].as_array_mut().unwrap().extend([
            json!({"bufferView": view, "componentType": 5126, "count": 2, "type": "SCALAR", "min": [0.0], "max": [1.0]}),
            json!({"bufferView": view, "byteOffset": 8, "componentType": 5126, "count": 2, "type": "VEC3"}),
        ]);
        document["animations"] = json!([{
            "name": "Greeting",
            "samplers": [{"input": times, "output": times + 1}],
            "channels": [{"sampler": 0, "target": {"node": hips, "path": "translation"}}]
        }]);
        clip.json = serde_json::to_vec(&document).unwrap().into();

        let clip_bytes = clip.to_vec().unwrap();
        let mut greeting = Animation::prepare(&clip_bytes, avatar_bytes, &materials).unwrap();
        assert!(greeting.compatible_rig(&canonical));
        greeting.apply(1.0);
        assert_eq!(greeting.local[hips].translation, hip_end);

        clip.bin.as_mut().unwrap().to_mut()[joints] ^= 1;
        assert!(Animation::prepare(&clip.to_vec().unwrap(), avatar_bytes, &materials).is_err());
        clip.bin.as_mut().unwrap().to_mut()[joints] ^= 1;

        let wrong_bind = offset(body.skin().unwrap().inverse_bind_matrices().unwrap()) + 12 * 4;
        clip.bin.as_mut().unwrap().to_mut()[wrong_bind..wrong_bind + 4]
            .copy_from_slice(&10.0_f32.to_le_bytes());
        let clip_bytes = clip.to_vec().unwrap();
        assert!(matches!(
            Animation::prepare(&clip_bytes, avatar_bytes, &materials),
            Err(error) if error.to_string() == "Greeting differs from the embedded rig"
        ));
    }

    #[test]
    fn built_in_nod_moves_the_head_and_hair_and_returns_to_its_relaxed_pose() {
        let avatar = gltf::Gltf::from_slice(crate::HUMANOID_GLB).unwrap();
        let head = joint_named(&avatar, "J_Bip_C_Head").unwrap();
        let hips = joint_named(&avatar, "J_Bip_C_Hips").unwrap();
        let mut animation = Animation::nod(crate::HUMANOID_GLB, &PREVIEW_MATERIALS, None).unwrap();
        let neutral = animation.sample_with_normals(0.0).positions.to_vec();
        let neutral_attachment = animation.head_from_bind().unwrap();
        let torso = animation.world[hips].transform_point3(Vec3::ZERO);
        let neutral_head = animation.world[head].transform_vector3(Vec3::NEG_Z);
        for (hand, arm) in [
            ("J_Bip_L_Hand", "J_Bip_L_UpperArm"),
            ("J_Bip_R_Hand", "J_Bip_R_UpperArm"),
        ] {
            let hand = joint_named(&avatar, hand).unwrap();
            let arm = joint_named(&avatar, arm).unwrap();
            let hand = animation.world[hand].transform_point3(Vec3::ZERO);
            let arm = animation.world[arm].transform_point3(Vec3::ZERO);
            assert!(hand.y < arm.y - 0.4);
        }

        let body_start = crate::mesh::AUTHORED_FACE_VERTICES;
        let hair_start = body_start + crate::mesh::AUTHORED_BODY_VERTICES;
        assert_eq!(neutral.len(), hair_start + HAIR_VERTICES);
        let dip = animation.sample_with_normals(0.64);
        assert!(
            dip.positions
                .iter()
                .flatten()
                .all(|value| value.is_finite())
        );
        assert!(
            dip.positions[hair_start..]
                .iter()
                .zip(&neutral[hair_start..])
                .any(
                    |(&dipped, &rest)| Vec3::from_array(dipped).distance(Vec3::from_array(rest))
                        > 0.03
                )
        );
        let mut body = Animation::nod(crate::HUMANOID_GLB, &PREVIEW_MATERIALS[1..2], None).unwrap();
        let body_dip = body.sample_with_normals(0.64);
        assert_eq!(body_dip.positions, &dip.positions[body_start..hair_start]);
        assert_eq!(body_dip.normals, &dip.normals[body_start..hair_start]);
        assert_eq!(animation.world[hips].transform_point3(Vec3::ZERO), torso);
        let dipped_head = animation.world[head].transform_vector3(Vec3::NEG_Z);
        assert!(dipped_head.y < neutral_head.y - 0.3);
        assert_ne!(animation.head_from_bind().unwrap(), neutral_attachment);
        assert_eq!(
            animation
                .sample_with_normals(animation.duration())
                .positions,
            neutral.as_slice()
        );
        assert_eq!(animation.head_from_bind().unwrap(), neutral_attachment);
    }

    #[test]
    fn greeting_recovery_keeps_the_landing_stance_and_lowers_the_arms() {
        let glb = crate::HUMANOID_GLB;
        let avatar = gltf::Gltf::from_slice(glb).unwrap();
        let materials = [crate::mesh::BODY_MATERIAL];
        let mut greeting = Animation::load_rig(&avatar, &materials).unwrap();
        let hips = joint_named(&avatar, "J_Bip_C_Hips").unwrap();
        let feet = ["J_Bip_L_Foot", "J_Bip_R_Foot"].map(|name| joint_named(&avatar, name).unwrap());
        let elbow = joint_named(&avatar, "J_Bip_R_LowerArm").unwrap();
        let wrist = joint_named(&avatar, "J_Bip_R_Hand").unwrap();
        let rest = greeting.nodes[hips].rest.translation;
        greeting.duration = 1.0;
        greeting.channels.push(Channel {
            node: hips,
            times: vec![0.0, greeting.duration()],
            values: Keyframes::Translations(vec![rest, rest + Vec3::new(0.1, -0.06, -0.3)]),
        });
        greeting.channels.push(Channel {
            node: wrist,
            times: vec![0.0],
            values: Keyframes::Rotations(vec![Quat::from_rotation_x(0.7)]),
        });
        let landing_mesh = greeting
            .sample_with_normals(greeting.duration())
            .positions
            .to_vec();
        let landing_stance = [hips, feet[0], feet[1]].map(|node| greeting.world[node]);
        let landing_elbow = greeting.local[elbow].rotation;
        let landing_wrist = greeting.local[wrist].rotation;

        let mut nod = Animation::nod(glb, &materials, Some(&mut greeting)).unwrap();
        let recovered_start = nod.sample_with_normals(0.0);
        assert!(
            recovered_start
                .positions
                .iter()
                .zip(&landing_mesh)
                .all(|(&a, &b)| { Vec3::from_array(a).abs_diff_eq(Vec3::from_array(b), 1.0e-6) })
        );
        nod.sample_local(0.12);
        assert!(nod.local[elbow].rotation.angle_between(landing_elbow) > 0.001);
        assert!(nod.local[wrist].rotation.abs_diff_eq(landing_wrist, 1.0e-6));
        nod.sample_local(ARM_RECOVERY_SECONDS);
        assert!(
            nod.local[wrist]
                .rotation
                .dot(nod.nodes[wrist].rest.rotation)
                .abs()
                > 0.99999
        );
        for sample in 0..=100 {
            nod.sample_local(nod.duration() * sample as f32 / 100.0);
            nod.update_world(None);
            assert_eq!(
                [hips, feet[0], feet[1]].map(|node| nod.world[node]),
                landing_stance
            );
        }
    }

    fn two_joint_animation() -> Animation {
        let start = LocalPose {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        };
        let hinged = LocalPose {
            translation: Vec3::Y,
            ..start
        };
        Animation {
            duration: 2.0,
            nodes: vec![
                Node {
                    parent: None,
                    rest: start,
                },
                Node {
                    parent: Some(0),
                    rest: hinged,
                },
            ],
            base_pose: vec![start, hinged],
            local: vec![start, hinged],
            world: vec![Mat4::IDENTITY; 2],
            head_bind: None,
            body_bind: None,
            upper_body_bind: None,
            channels: vec![
                Channel {
                    node: 0,
                    times: vec![0.0, 2.0],
                    values: Keyframes::Translations(vec![Vec3::ZERO, Vec3::X * 2.0]),
                },
                Channel {
                    node: 1,
                    times: vec![0.0, 2.0],
                    values: Keyframes::Rotations(vec![
                        Quat::IDENTITY,
                        Quat::from_rotation_z(core::f32::consts::FRAC_PI_2),
                    ]),
                },
            ],
            sections: vec![Section {
                vertices: vec![Vertex {
                    position: Vec3::X + Vec3::Y,
                    normal: Vec3::X,
                    joints: [0, 1, 0, 0],
                    weights: [0.25, 0.75, 0.0, 0.0],
                }],
                joints: vec![
                    Joint {
                        node: 0,
                        inverse_bind: Mat4::IDENTITY,
                        skin_matrix: Mat4::IDENTITY,
                    },
                    Joint {
                        node: 1,
                        inverse_bind: Mat4::from_translation(-Vec3::Y),
                        skin_matrix: Mat4::IDENTITY,
                    },
                ],
            }],
            greeting_knees: None,
            elbows: None,
            positions: vec![[0.0; 3]],
            normals: vec![[0.0; 3]],
        }
    }

    #[test]
    fn sample_interpolates_local_keys_before_blending_world_joint_positions() {
        let mut animation = two_joint_animation();
        assert_eq!(animation.duration(), 2.0);
        assert_eq!(
            animation.sample_with_normals(-1.0).positions,
            &[[1.0, 1.0, 0.0]]
        );
        let actual = Vec3::from_array(animation.sample_with_normals(1.0).positions[0]);
        let amount = 0.75 * core::f32::consts::FRAC_1_SQRT_2;
        let expected = Vec3::new(1.25 + amount, 1.0 + amount, 0.0);
        assert!(actual.abs_diff_eq(expected, 1.0e-5));
        let final_position = Vec3::from_array(animation.sample_with_normals(3.0).positions[0]);
        assert!(final_position.abs_diff_eq(Vec3::new(2.25, 1.75, 0.0), 1.0e-5));
        assert_eq!(
            animation.sample_with_normals(0.0).positions,
            &[[1.0, 1.0, 0.0]]
        );
    }

    #[test]
    fn skins_normals_as_weighted_directions_and_preserves_authored_splits() {
        let mut animation = two_joint_animation();
        let vertex = &animation.sections[0].vertices[0];
        let split = Vertex {
            position: vertex.position,
            normal: Vec3::Z,
            joints: vertex.joints,
            weights: vertex.weights,
        };
        animation.sections[0].vertices.push(split);
        animation.positions.push([0.0; 3]);
        animation.normals.push([0.0; 3]);

        let rest = animation.sample_with_normals(0.0);
        assert_eq!(rest.normals, &[Vec3::X.to_array(), Vec3::Z.to_array()]);

        let posed = animation.sample_with_normals(2.0);
        assert_eq!(posed.positions[0], posed.positions[1]);
        let expected = Vec3::new(0.25, 0.75, 0.0).normalize();
        assert!(Vec3::from_array(posed.normals[0]).abs_diff_eq(expected, 1.0e-5));
        assert!(Vec3::from_array(posed.normals[1]).abs_diff_eq(Vec3::Z, 1.0e-5));
    }

    #[test]
    fn bind_normal_detail_preserves_the_animated_positions() {
        let mut animation = two_joint_animation();
        let reference = animation.sample_with_normals(1.0).positions.to_vec();
        assert!(animation.apply_bind_normals(0, &[]).is_err());
        animation
            .apply_bind_normals(0, &[Vec3::Z.to_array()])
            .unwrap();
        let detailed = animation.sample_with_normals(1.0);
        assert_eq!(detailed.positions, reference);
        assert_eq!(detailed.normals, &[Vec3::Z.to_array()]);
    }

    #[test]
    fn crossfade_matches_both_endpoints_without_polluting_either_action() {
        let mut first = two_joint_animation();
        let mut second = two_joint_animation();
        assert!(first.compatible_rig(&second));
        let owned = |sample: PoseSample<'_>| (sample.positions.to_vec(), sample.normals.to_vec());
        let start = owned(first.sample_with_normals(0.0));
        let middle = owned(first.sample_with_normals(1.0));
        let end = owned(second.sample_with_normals(2.0));
        assert_eq!(
            owned(first.sample_blended_with_normals(0.0, &mut second, 2.0, 0.0)),
            start
        );
        assert_eq!(
            owned(first.sample_blended_with_normals(0.0, &mut second, 2.0, 0.5)),
            middle
        );
        assert_eq!(
            owned(first.sample_blended_with_normals(0.0, &mut second, 2.0, 1.0)),
            end
        );
        assert_eq!(owned(first.sample_with_normals(0.0)), start);
        assert_eq!(owned(second.sample_with_normals(2.0)), end);
        assert!(first.compatible_rig(&second));
        second.sections[0].vertices[0].normal = Vec3::Y;
        assert!(!first.compatible_rig(&second));
        second.sections[0].vertices[0].normal = Vec3::X;
        assert!(first.compatible_rig(&second));
        second.sections[0].joints[1].inverse_bind = Mat4::IDENTITY;
        assert!(!first.compatible_rig(&second));
    }
}
