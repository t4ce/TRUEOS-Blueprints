use std::{fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Quat, Vec3};

#[cfg(target_os = "trueos")]
use super::pupil::Stage;
use super::{foot_contact::FootProbe, hand_contact::HandProbe, opening_hips::OpeningHips};
use crate::{
    animation::{Animation, SAMPLE_HZ},
    mesh::{BODY_MATERIAL, body_contact_index_count},
};

pub(super) const GROUND_Y: f32 = 0.0;
const SOLE_CLEARANCE: f32 = 0.004;
const CROUCH_SOLE_CLEARANCE: f32 = 0.002;
const CROUCH_FINGERTIP_CLEARANCE: f32 = 0.0035;
const MAX_CROUCH_DROP: f32 = 0.065;
const MAX_LANDING_DROP: f32 = 0.007;
const CROUCH_RELEASE: [f32; 2] = [1.42, 1.78];
const LANDING_ENTER: [f32; 2] = [2.51, 2.70];
const LANDING_EXIT: [f32; 2] = [3.72, 4.02];
const PLANT_HEIGHT: f32 = 0.026;
const MAX_PLANT_ADJUSTMENT: f32 = 0.10;

struct Action {
    title: &'static str,
    file: Option<&'static str>,
    transition: &'static str,
    transition_seconds: f32,
    #[cfg(target_os = "trueos")]
    pupil: Stage,
}

const ACTIONS: [Action; 8] = [
    Action {
        title: "Greeting",
        file: Some("02.glb"),
        transition: "Greeting-to-Nod",
        transition_seconds: 0.0,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Wide,
    },
    Action {
        title: "Nod",
        file: None,
        transition: "Nod-to-Squat",
        transition_seconds: 1.05,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Attentive,
    },
    Action {
        title: "Squat",
        file: Some("07.glb"),
        transition: "Squat-to-Spin",
        transition_seconds: 0.48,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Neutral,
    },
    Action {
        title: "Spin",
        file: Some("05.glb"),
        transition: "Spin-to-Model Pose",
        transition_seconds: 0.58,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Engaged,
    },
    Action {
        title: "Model Pose",
        file: Some("06.glb"),
        transition: "Model Pose-to-Show Full Body",
        transition_seconds: 0.66,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Attentive,
    },
    Action {
        title: "Show Full Body",
        file: Some("01.glb"),
        transition: "Show Full Body-to-Shoot",
        transition_seconds: 0.48,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Neutral,
    },
    Action {
        title: "Shoot",
        file: Some("04.glb"),
        transition: "Shoot-to-Peace Sign",
        transition_seconds: 0.48,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Wide,
    },
    Action {
        title: "Peace Sign",
        file: Some("03.glb"),
        transition: "Peace Sign-to-Greeting",
        transition_seconds: 1.50,
        #[cfg(target_os = "trueos")]
        pupil: Stage::Engaged,
    },
];

#[derive(Clone, Copy)]
enum Part {
    Clip(usize),
    Bridge(usize),
}

#[derive(Clone)]
struct Section {
    part: Part,
    start: usize,
    frames: usize,
}

#[derive(Clone)]
pub(super) struct ReelTimeline {
    sections: Vec<Section>,
    frames: usize,
    opening: bool,
}

impl ReelTimeline {
    pub(super) fn is_opening(&self) -> bool {
        self.opening
    }

    pub(super) fn frame(&self, tick: usize) -> usize {
        if self.is_opening() {
            tick.min(self.frames - 1)
        } else {
            tick % self.frames
        }
    }

    pub(super) fn phase(&self, tick: usize) -> &'static str {
        let frame = self.frame(tick);
        if self.is_opening() && frame == self.frames - 1 {
            return "Greeting-Hold";
        }
        match self.section(frame).part {
            Part::Clip(index) => ACTIONS[index].title,
            Part::Bridge(index) => ACTIONS[index].transition,
        }
    }

    fn corrects_knees(&self, tick: usize) -> bool {
        matches!(
            self.section(self.frame(tick)).part,
            Part::Clip(0) | Part::Bridge(0)
        )
    }

    fn section(&self, frame: usize) -> &Section {
        let next = self
            .sections
            .partition_point(|section| section.start <= frame);
        &self.sections[next - 1]
    }
}

#[derive(Clone, Copy)]
struct Endpoint {
    hips: Vec3,
    feet: [Vec3; 4],
    sole: f32,
}

#[derive(Clone, Copy)]
struct Anchor {
    point: usize,
    world: Vec3,
}

#[derive(Clone, Copy)]
struct FootPose {
    position: Vec3,
    rotation: Quat,
}

#[derive(Clone, Copy)]
struct ContactAdjustment {
    root_y: f32,
    ankle_lift: [f32; 2],
}

impl ContactAdjustment {
    fn apply(self, clip: &mut Animation, legs: [[usize; 3]; 2], mut offset: Vec3) -> Vec3 {
        for (leg, lift) in legs.into_iter().zip(self.ankle_lift) {
            if lift != 0.0 {
                let (_, rotation, position) =
                    clip.joint_transform(leg[2]).to_scale_rotation_translation();
                clip.place_foot(leg, position + Vec3::Y * lift, rotation);
            }
        }
        offset.y = self.root_y;
        offset
    }
}

struct WrapSteps {
    from: [FootPose; 2],
    to: [FootPose; 2],
    from_offset: Vec3,
    to_offset: Vec3,
}

impl WrapSteps {
    fn apply(&self, clip: &mut Animation, legs: [[usize; 3]; 2], at: f32, weight: f32) -> Vec3 {
        let offset = self.from_offset.lerp(self.to_offset, weight);
        for (leg, (start, end, rise)) in [(0.08, 0.46, 0.052), (0.48, 0.88, 0.040)]
            .into_iter()
            .enumerate()
        {
            let t = ((at - start) / (end - start)).clamp(0.0, 1.0);
            let progress = t * t * (3.0 - 2.0 * t);
            let lift = (std::f32::consts::PI * progress).sin().max(0.0) * rise;
            let from = self.from[leg];
            let to = self.to[leg];
            clip.place_foot(
                legs[leg],
                from.position.lerp(to.position, progress) + Vec3::Y * lift - offset,
                from.rotation.slerp(to.rotation, progress),
            );
        }
        offset
    }
}

pub(super) struct PlacedPose<'a> {
    pub(super) positions: &'a [[f32; 3]],
    pub(super) normals: &'a [[f32; 3]],
    pub(super) head_from_bind: Mat4,
    pub(super) body_yaw: Quat,
    pub(super) joint_world: &'a [Mat4],
    pub(super) world_offset: Vec3,
}

pub(super) struct Reel {
    clips: Vec<Animation>,
    timeline: ReelTimeline,
    offsets: [Vec3; ACTIONS.len()],
    anchors: [Option<Anchor>; ACTIONS.len()],
    probe: FootProbe,
    legs: [[usize; 3]; 2],
    soles: [Vec<usize>; 2],
    greeting_contacts: Vec<Option<ContactAdjustment>>,
    wrap: Option<WrapSteps>,
    hips: usize,
    opening_hips: Option<OpeningHips>,
    world_positions: Vec<[f32; 3]>,
    world_normals: Vec<[f32; 3]>,
}

impl Reel {
    pub(super) fn load_opening(
        root: &Path,
        glb: &[u8],
        materials: &[&str],
        body_start: usize,
    ) -> Result<Self> {
        Self::load_actions(root, &ACTIONS[..1], glb, materials, body_start)
    }

    pub(super) fn load(
        root: &Path,
        glb: &[u8],
        materials: &[&str],
        body_start: usize,
    ) -> Result<Option<Self>> {
        match fs::metadata(root) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            result => ensure!(
                result
                    .with_context(|| format!("read motion directory {}", root.display()))?
                    .is_dir(),
                "motion path {} is not a directory",
                root.display()
            ),
        }

        Self::load_actions(root, &ACTIONS, glb, materials, body_start).map(Some)
    }

    fn load_actions(
        root: &Path,
        actions: &[Action],
        glb: &[u8],
        materials: &[&str],
        body_start: usize,
    ) -> Result<Self> {
        let mut clips = Vec::with_capacity(actions.len());
        for action in actions {
            let clip = match action.file {
                None => Animation::nod(glb, materials, clips.last_mut())?,
                Some(file) => {
                    let path = root.join(file);
                    let bytes = fs::read(&path).with_context(|| {
                        format!("read {} from {}", action.title, path.display())
                    })?;
                    // Each retargeted file has the single-clip Greeting GLB envelope.
                    Animation::prepare(&bytes, glb, materials)
                        .with_context(|| format!("load reel action {}", action.title))?
                }
            };
            if let Some(first) = clips.first() {
                ensure!(
                    clip.compatible_rig(first),
                    "reel action {} uses a different avatar rig",
                    action.title
                );
            }
            clips.push(clip);
        }
        let mut reel = Self::from_clips(clips, glb, body_start)?;
        let body_section = materials
            .iter()
            .position(|&material| material == BODY_MATERIAL)
            .context("missing Greeting body material")?;
        reel.clips[0].enable_greeting_knee_support(glb, body_section)?;
        Ok(reel)
    }

    fn from_clips(mut clips: Vec<Animation>, glb: &[u8], body_start: usize) -> Result<Self> {
        let probe = FootProbe::new(glb, body_start)?;
        let (hips, legs, soles) = reference_vertices(glb, body_start)?;
        let mut starts = Vec::with_capacity(clips.len());
        let mut ends = Vec::with_capacity(clips.len());
        for clip in &mut clips {
            starts.push(endpoint(clip, 0.0, hips, &probe, &soles));
            ends.push(endpoint(clip, clip.duration(), hips, &probe, &soles));
        }
        let (offsets, anchors) = placement(&starts, &ends);
        let hands = HandProbe::new(glb, body_start)?;
        let greeting_contacts = greeting_contacts(&mut clips[0], offsets[0], &soles, &hands);
        let wrap = (clips.len() > 1).then(|| {
            let last = clips.len() - 1;
            let from_offset = cleared_offset(offsets[last], ends[last].sole);
            let final_seconds = clips[last].duration();
            clips[last].apply(final_seconds);
            let from = foot_poses(&clips[last], legs, from_offset);
            clips[0].apply(0.0);
            let to_offset = match greeting_contacts.first().copied().flatten() {
                Some(contact) => contact.apply(&mut clips[0], legs, offsets[0]),
                None => cleared_offset(offsets[0], starts[0].sole),
            };
            WrapSteps {
                from,
                to: foot_poses(&clips[0], legs, to_offset),
                from_offset,
                to_offset,
            }
        });
        let mut sections = Vec::with_capacity(clips.len() * 2 - 1);
        let mut frames = 0;
        for (index, (action, clip)) in ACTIONS.iter().zip(&clips).enumerate() {
            let clip_frames = clip_frame_count(clip);
            sections.push(Section {
                part: Part::Clip(index),
                start: frames,
                frames: clip_frames,
            });
            frames += clip_frames;
            let bridge_frames = (action.transition_seconds * SAMPLE_HZ as f32).round() as usize;
            if bridge_frames > 0 {
                sections.push(Section {
                    part: Part::Bridge(index),
                    start: frames,
                    frames: bridge_frames,
                });
                frames += bridge_frames;
            }
        }
        Ok(Self {
            clips,
            timeline: ReelTimeline {
                sections,
                frames,
                opening: wrap.is_none(),
            },
            offsets,
            anchors,
            probe,
            legs,
            soles,
            greeting_contacts,
            wrap,
            hips,
            opening_hips: None,
            world_positions: Vec::new(),
            world_normals: Vec::new(),
        })
    }

    pub(super) fn frame_count(&self) -> usize {
        self.timeline.frames
    }

    pub(super) fn timeline(&self) -> &ReelTimeline {
        &self.timeline
    }

    pub(super) fn bind_animation(&self) -> &Animation {
        &self.clips[0]
    }

    pub(super) fn is_opening(&self) -> bool {
        self.timeline.is_opening()
    }

    pub(super) fn frame(&self, tick: usize) -> usize {
        self.timeline.frame(tick)
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn bind_positions(
        &self,
        section: usize,
    ) -> impl ExactSizeIterator<Item = Vec3> + '_ {
        self.clips[0].bind_positions(section)
    }

    pub(super) fn phase(&self, frame: usize) -> &'static str {
        self.timeline.phase(frame)
    }

    pub(super) fn corrects_knees(&self, frame: usize) -> bool {
        self.timeline.corrects_knees(frame)
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn pupil_stage(&self, frame: usize) -> Stage {
        let action = match self.section(self.frame(frame)).part {
            Part::Clip(index) => index,
            Part::Bridge(index) => (index + 1) % ACTIONS.len(),
        };
        ACTIONS[action].pupil
    }

    pub(super) fn apply_bind_normals(
        &mut self,
        section: usize,
        normals: &[[f32; 3]],
    ) -> Result<()> {
        for clip in &mut self.clips {
            clip.apply_bind_normals(section, normals)?;
        }
        Ok(())
    }

    #[cfg(any(target_os = "trueos", test))]
    pub(super) fn enable_opening_hips(
        &mut self,
        glb: &[u8],
        body: std::ops::Range<usize>,
    ) -> Result<()> {
        self.opening_hips = OpeningHips::load(
            include_bytes!("../../assets/AvatarSample_B-opening-hips-native.bin"),
            body,
            self.clips[0].motion_signature(),
            crate::animation::fingerprint(glb),
        )?;
        Ok(())
    }

    #[cfg(any(target_os = "trueos", test))]
    pub(super) fn opening_hips_moves(&self, source: usize) -> bool {
        self.opening_hips
            .as_ref()
            .is_some_and(|correction| correction.moves_position(source))
    }

    pub(super) fn sample(&mut self, frame: usize) -> Result<PlacedPose<'_>> {
        let frame = self.frame(frame);
        let Section {
            part,
            start,
            frames,
        } = *self.section(frame);
        let local = frame - start;
        let (clip, mut offset, anchor, sole_clearance, hips_sample) = match part {
            Part::Clip(index) => {
                let clip = &mut self.clips[index];
                let at = local as f32 / (frames - 1).max(1) as f32;
                clip.apply(at * clip.duration());
                let mut offset = self.offsets[index];
                let contact = if index == 0 {
                    self.greeting_contacts.get(local).copied().flatten()
                } else {
                    None
                };
                if let Some(contact) = contact {
                    offset = contact.apply(clip, self.legs, offset);
                }
                (
                    clip,
                    offset,
                    None,
                    contact.is_none().then_some(SOLE_CLEARANCE),
                    (index == 0).then_some((local, 1.0)),
                )
            }
            Part::Bridge(index) => {
                let next = (index + 1) % ACTIONS.len();
                // The adjacent clips own the endpoints, including frame zero
                // at the wrap. The transition stores only the frames between.
                let at = (local + 1) as f32 / (frames + 1) as f32;
                let weight = if next == 0 {
                    // Ease the descent toward the opening crouch and let the
                    // cycle arrive with zero transition velocity at both ends.
                    at * at * at * (at * (6.0 * at - 15.0) + 10.0)
                } else {
                    at * at * (3.0 - 2.0 * at)
                };
                let (source, target) = if next == 0 {
                    let (first, later) = self.clips.split_first_mut().expect("loaded reel clips");
                    (&mut later[index - 1], first)
                } else {
                    let (prior, following) = self.clips.split_at_mut(next);
                    (&mut prior[index], &mut following[0])
                };
                source.apply_blended(source.duration(), target, 0.0, weight);
                let offset = if next == 0 {
                    self.wrap
                        .as_ref()
                        .expect("closing bridge has wrap steps")
                        .apply(source, self.legs, at, weight)
                } else {
                    self.offsets[index].lerp(self.offsets[next], weight)
                };
                // The planted foot can dip slightly during the ankle roll.
                // Use the opening pose's clearance through the closing steps.
                let clearance = if next == 0 {
                    CROUCH_SOLE_CLEARANCE
                } else {
                    SOLE_CLEARANCE
                };
                (
                    source,
                    offset,
                    self.anchors[index],
                    Some(clearance),
                    (next == 0).then_some((0, weight)),
                )
            }
        };
        let head = clip.head_from_bind().context("missing reel head joint")?;
        let body_yaw = clip.body_yaw().context("missing reel hips joint")?;
        let pose = clip.skin();
        if let Some(anchor) = anchor {
            let point = ground_points(&self.probe, pose.positions)[anchor.point];
            offset += flat(anchor.world - point - offset);
        }
        if let Some(clearance) = sole_clearance {
            let [left, right] = sole_heights(pose.positions, &self.soles);
            offset.y = offset.y.max(GROUND_Y + clearance - left.min(right));
        }
        self.world_positions.clear();
        self.world_positions.extend(
            pose.positions
                .iter()
                .map(|&p| (Vec3::from_array(p) + offset).to_array()),
        );
        let normals = match (&self.opening_hips, hips_sample) {
            (Some(correction), Some((frame, weight))) if correction.has_frame(frame) => {
                self.world_normals.clear();
                self.world_normals.extend_from_slice(pose.normals);
                correction.apply(
                    frame,
                    weight,
                    pose.joint_world[self.hips],
                    &mut self.world_positions,
                    &mut self.world_normals,
                );
                &self.world_normals
            }
            _ => pose.normals,
        };
        Ok(PlacedPose {
            positions: &self.world_positions,
            normals,
            head_from_bind: Mat4::from_translation(offset) * head,
            body_yaw,
            joint_world: pose.joint_world,
            world_offset: offset,
        })
    }

    fn section(&self, frame: usize) -> &Section {
        self.timeline.section(frame)
    }
}

fn reference_vertices(
    glb: &[u8],
    body_start: usize,
) -> Result<(usize, [[usize; 3]; 2], [Vec<usize>; 2])> {
    let asset = gltf::Gltf::from_slice(glb).context("parse the reel's reference rig")?;
    let joint = |name| {
        asset
            .nodes()
            .find(|node| node.name() == Some(name))
            .map(|node| node.index())
            .with_context(|| format!("missing reel joint {name}"))
    };
    let hips = joint("J_Bip_C_Hips")?;
    let legs = [
        [
            joint("J_Bip_L_UpperLeg")?,
            joint("J_Bip_L_LowerLeg")?,
            joint("J_Bip_L_Foot")?,
        ],
        [
            joint("J_Bip_R_UpperLeg")?,
            joint("J_Bip_R_LowerLeg")?,
            joint("J_Bip_R_Foot")?,
        ],
    ];
    let toes = [joint("J_Bip_L_ToeBase")?, joint("J_Bip_R_ToeBase")?];
    let (node, primitive) = asset
        .nodes()
        .find_map(|node| {
            let primitive = node
                .mesh()?
                .primitives()
                .find(|primitive| primitive.material().name() == Some(BODY_MATERIAL))?;
            Some((node, primitive))
        })
        .context("missing reel body mesh")?;
    let slots: Vec<_> = node
        .skin()
        .context("missing reel body skin")?
        .joints()
        .map(|node| {
            legs.iter()
                .zip(toes)
                .position(|(leg, toe)| leg.contains(&node.index()) || toe == node.index())
        })
        .collect();
    let reader = primitive.reader(|buffer| {
        matches!(buffer.source(), gltf::buffer::Source::Bin)
            .then_some(asset.blob.as_deref())
            .flatten()
    });
    let bind: Vec<_> = reader
        .read_positions()
        .context("missing reel body positions")?
        .collect();
    let joints: Vec<_> = reader
        .read_joints(0)
        .context("missing reel body joint indices")?
        .into_u16()
        .collect();
    ensure!(
        bind.len() == joints.len(),
        "inconsistent reel body attributes"
    );
    let mut soles = [Vec::new(), Vec::new()];
    for index in reader
        .read_indices()
        .context("missing reel body indices")?
        .into_u32()
        .take(body_contact_index_count(glb))
        .map(|index| index as usize)
    {
        let position = bind.get(index).context("invalid reel body index")?;
        let side = slots
            .get(usize::from(joints[index][0]))
            .context("invalid reel joint slot")?;
        if position[1] < 0.10
            && let Some(side) = *side
        {
            soles[side].push(body_start + index);
        }
    }
    for sole in &mut soles {
        sole.sort_unstable();
        sole.dedup();
        ensure!(!sole.is_empty(), "missing reel sole vertices");
    }
    Ok((hips, legs, soles))
}

fn foot_poses(clip: &Animation, legs: [[usize; 3]; 2], offset: Vec3) -> [FootPose; 2] {
    legs.map(|[_, _, foot]| {
        let (_, rotation, position) = clip.joint_transform(foot).to_scale_rotation_translation();
        FootPose {
            position: position + offset,
            rotation,
        }
    })
}

fn endpoint(
    clip: &mut Animation,
    t: f32,
    hips: usize,
    probe: &FootProbe,
    soles: &[Vec<usize>; 2],
) -> Endpoint {
    clip.apply(t);
    let hips = clip.joint_position(hips);
    let pose = clip.skin();
    let [left, right] = sole_heights(pose.positions, soles);
    Endpoint {
        hips,
        feet: ground_points(probe, pose.positions),
        sole: left.min(right),
    }
}

fn ground_points(probe: &FootProbe, positions: &[[f32; 3]]) -> [Vec3; 4] {
    let [
        [(left_heel, _), (left_toe, _)],
        [(right_heel, _), (right_toe, _)],
    ] = probe.sample(positions).map(|foot| foot.points());
    [left_heel, left_toe, right_heel, right_toe]
}

fn sole_heights(positions: &[[f32; 3]], soles: &[Vec<usize>; 2]) -> [f32; 2] {
    soles.each_ref().map(|sole| {
        sole.iter()
            .map(|&index| positions[index][1])
            .fold(f32::INFINITY, f32::min)
    })
}

fn clip_frame_count(clip: &Animation) -> usize {
    (clip.duration() * SAMPLE_HZ as f32).round() as usize + 1
}

fn greeting_contacts(
    clip: &mut Animation,
    offset: Vec3,
    soles: &[Vec<usize>; 2],
    hands: &HandProbe,
) -> Vec<Option<ContactAdjustment>> {
    let tick = clip.duration() / (clip_frame_count(clip) - 1).max(1) as f32;
    (0..clip_frame_count(clip))
        .map(|frame| frame as f32 * tick)
        .take_while(|&time| time <= LANDING_EXIT[1])
        .map(|time| {
            let crouch = 1.0 - eased_range(time, CROUCH_RELEASE);
            let landing =
                eased_range(time, LANDING_ENTER) * (1.0 - eased_range(time, LANDING_EXIT));
            if crouch == 0.0 && landing == 0.0 {
                return None;
            }
            clip.apply(time);
            let pose = clip.skin();
            let heights = sole_heights(pose.positions, soles);
            let [left, right] = heights;
            let root = cleared_offset(offset, left.min(right)).y;
            if crouch > 0.0 {
                let fingertip = hands
                    .sample(pose.positions)
                    .into_iter()
                    .map(|(point, _)| point.y + root)
                    .fold(f32::INFINITY, f32::min);
                // The arms in the first crouch are nearly straight. Lower the
                // body to the fingertips and solve the legs toward the soles.
                let drop = (fingertip - CROUCH_FINGERTIP_CLEARANCE).clamp(0.0, MAX_CROUCH_DROP);
                let ankle_lift = heights.map(|sole| {
                    let foot_drop = (sole + root - CROUCH_SOLE_CLEARANCE).clamp(0.0, drop);
                    (drop - foot_drop) * crouch
                });
                Some(ContactAdjustment {
                    root_y: root - drop * crouch,
                    ankle_lift,
                })
            } else {
                let drop = (left.min(right) + root - SOLE_CLEARANCE).clamp(0.0, MAX_LANDING_DROP);
                Some(ContactAdjustment {
                    root_y: root - drop * landing,
                    ankle_lift: [0.0; 2],
                })
            }
        })
        .collect()
}

fn eased_range(time: f32, [start, end]: [f32; 2]) -> f32 {
    let t = ((time - start) / (end - start)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn cleared_offset(mut offset: Vec3, sole: f32) -> Vec3 {
    offset.y = offset.y.max(SOLE_CLEARANCE - sole);
    offset
}

fn flat(point: Vec3) -> Vec3 {
    Vec3::new(point.x, 0.0, point.z)
}

fn placement(
    starts: &[Endpoint],
    ends: &[Endpoint],
) -> ([Vec3; ACTIONS.len()], [Option<Anchor>; ACTIONS.len()]) {
    let mut offsets = [Vec3::ZERO; ACTIONS.len()];
    let mut anchors = [None; ACTIONS.len()];
    // Center the opening take. Nod starts at the exact Greeting landing.
    offsets[0] = -flat(starts[0].hips) + Vec3::Y * (SOLE_CLEARANCE - ends[0].sole);
    offsets[1] = offsets[0];
    for index in 2..starts.len() {
        let prior = ends[index - 1];
        let next = starts[index];
        let prior_offset = offsets[index - 1];
        let near_floor = SOLE_CLEARANCE - next.sole.min(ends[index].sole);
        let hips_shift = flat(prior.hips + prior_offset - next.hips);
        let anchor = prior
            .feet
            .into_iter()
            .zip(next.feet)
            .enumerate()
            .filter_map(|(point, (prior, next))| {
                let world = prior + prior_offset;
                let shift = flat(world - next);
                let error = (shift - hips_shift).length();
                (world.y < PLANT_HEIGHT
                    && next.y + near_floor < PLANT_HEIGHT
                    && error <= MAX_PLANT_ADJUSTMENT)
                    .then_some((
                        Anchor { point, world },
                        shift,
                        error + world.y.max(0.0) + (next.y + near_floor).max(0.0),
                    ))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2));
        let shift = anchor.map_or(hips_shift, |(anchor, shift, _)| {
            anchors[index - 1] = Some(anchor);
            shift
        });
        offsets[index] = shift + Vec3::Y * near_floor;
    }
    // The wrap returns to the opening world placement rather than accumulating
    // the trajectory's offset each time through the reel.
    (offsets, anchors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HUMANOID_GLB, mesh};
    use std::{ops::Range, path::PathBuf};

    const MATERIALS: [&str; 4] = [
        mesh::FACE_MATERIAL,
        mesh::BODY_MATERIAL,
        mesh::HAIR_MATERIAL,
        mesh::MOUTH_MATERIAL,
    ];

    fn fixture() -> Result<(PathBuf, Range<usize>)> {
        let root = PathBuf::from(
            std::env::var_os("EMOMODEL_MOTION_ROOT").context("set EMOMODEL_MOTION_ROOT")?,
        );
        let binding = Animation::procedural(HUMANOID_GLB, &MATERIALS)?;
        let start = binding.bind_positions(0).len();
        Ok((root, start..start + binding.bind_positions(1).len()))
    }

    #[derive(Debug, PartialEq)]
    struct Sample {
        positions: Vec<[f32; 3]>,
        normals: Vec<[f32; 3]>,
        hips: Mat4,
    }

    fn sample(reel: &mut Reel, frame: usize) -> Result<Sample> {
        let hips = reel.hips;
        let pose = reel.sample(frame)?;
        Ok(Sample {
            positions: pose.positions.to_vec(),
            normals: pose.normals.to_vec(),
            hips: pose.joint_world[hips],
        })
    }

    #[test]
    #[ignore = "requires the seven retargeted clips in EMOMODEL_MOTION_ROOT"]
    fn authored_opening_hips_match_both_players_and_ease_across_reel_wrap() -> Result<()> {
        let (root, body) = fixture()?;
        let mut opening = Reel::load_opening(&root, HUMANOID_GLB, &MATERIALS, body.start)?;
        let mut full = Reel::load(&root, HUMANOID_GLB, &MATERIALS, body.start)?
            .context("missing full reel fixture")?;
        let last = full.frame_count() - 1;
        let wrap = full.section(last).clone();
        assert!(matches!(wrap.part, Part::Bridge(index) if index + 1 == ACTIONS.len()));
        let next_action = opening.frame_count();
        let frames = [
            0,
            63,
            86,
            next_action - 1,
            next_action,
            wrap.start - 1,
            wrap.start,
            wrap.start + wrap.frames / 2,
            last,
        ];
        let stock = frames
            .iter()
            .map(|&frame| sample(&mut full, frame))
            .collect::<Result<Vec<_>>>()?;
        opening.enable_opening_hips(HUMANOID_GLB, body.clone())?;
        full.enable_opening_hips(HUMANOID_GLB, body.clone())?;
        let active = frames
            .iter()
            .map(|&frame| sample(&mut full, frame))
            .collect::<Result<Vec<_>>>()?;

        for ((&frame, before), after) in frames.iter().zip(&stock).zip(&active) {
            if frame < next_action {
                assert!(
                    *after == sample(&mut opening, frame)?,
                    "Greeting and Reel differ at frame {frame}"
                );
            }
            assert_eq!(before.hips, after.hips, "frame {frame}");
            if matches!(frame, 0 | 63) {
                assert!(before.positions != after.positions, "frame {frame}");
                assert!(before.normals != after.normals, "frame {frame}");
            } else if frame < wrap.start {
                assert!(before == after, "frame {frame} must use the stock pose");
            }
            for source in 0..before.positions.len() {
                if before.positions[source] != after.positions[source] {
                    assert!(body.contains(&source) && full.opening_hips_moves(source));
                }
                if !body.contains(&source) {
                    assert_eq!(before.normals[source], after.normals[source]);
                }
            }
        }

        let pelvis_delta = |source, before: &Sample, after: &Sample| {
            let delta = Vec3::from_array(after.positions[source])
                - Vec3::from_array(before.positions[source]);
            before.hips.inverse().transform_vector3(delta)
        };
        let (source, initial) = body
            .map(|index| (index, pelvis_delta(index, &stock[0], &active[0])))
            .max_by(|(_, a), (_, b)| a.length_squared().total_cmp(&b.length_squared()))
            .expect("nonempty body");
        assert!(initial.length() > 0.001);
        let mut gains = Vec::new();
        for ((&frame, before), after) in frames.iter().zip(&stock).zip(&active) {
            if frame >= wrap.start {
                let delta = pelvis_delta(source, before, after);
                let gain = delta.dot(initial) / initial.length_squared();
                assert!((delta - initial * gain).length() < 0.000_002);
                gains.push(gain);
            }
        }
        assert!(
            (0.0..0.005).contains(&gains[0]),
            "first wrap gains {gains:?}"
        );
        assert!(
            (0.45..0.55).contains(&gains[1]),
            "middle wrap gains {gains:?}"
        );
        assert!(
            (0.999..=1.001).contains(&gains[2]),
            "final wrap gains {gains:?}"
        );
        assert!(sample(&mut full, last + 1)? == active[0]);
        Ok(())
    }

    #[test]
    #[ignore = "requires the retargeted 01.glb and 02.glb in EMOMODEL_MOTION_ROOT"]
    fn unmatched_opening_hips_signatures_leave_the_stock_pose() -> Result<()> {
        let (root, body) = fixture()?;
        let mut opening = Reel::load_opening(&root, HUMANOID_GLB, &MATERIALS, body.start)?;
        let stock = sample(&mut opening, 63)?;
        opening.enable_opening_hips(HUMANOID_GLB, body.clone())?;
        assert!(opening.opening_hips.is_some());
        opening.enable_opening_hips(b"different avatar", body.clone())?;
        assert!(opening.opening_hips.is_none());
        assert_eq!(sample(&mut opening, 63)?, stock);

        let clip = fs::read(root.join("01.glb"))?;
        let alternate = Animation::prepare(&clip, HUMANOID_GLB, &MATERIALS)?;
        let mut reel = Reel::from_clips(vec![alternate], HUMANOID_GLB, body.start)?;
        let stock = sample(&mut reel, 63)?;
        reel.enable_opening_hips(HUMANOID_GLB, body)?;
        assert!(reel.opening_hips.is_none());
        assert_eq!(sample(&mut reel, 63)?, stock);
        Ok(())
    }
}
