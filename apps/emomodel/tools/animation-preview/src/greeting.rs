#[path = "../../../src/greeting/butterfly.rs"]
pub(super) mod butterfly;
#[path = "../../../src/greeting/foot_contact.rs"]
mod foot_contact;
#[path = "../../../src/greeting/hand_contact.rs"]
mod hand_contact;
#[path = "../../../src/greeting/heart_arm.rs"]
mod heart_arm;
#[path = "../../../src/greeting/live_butterfly.rs"]
mod live_butterfly;
#[path = "../../../src/greeting/reel.rs"]
pub(super) mod reel;
#[path = "../../../src/greeting/saiyajin_pose.rs"]
pub(super) mod saiyajin_pose;

use std::path::Path;

use anyhow::{Context, Result};
use glam::Vec3;
use serde_json::{Value, json};

use self::{
    butterfly::Butterfly,
    reel::Reel,
    saiyajin_pose::{
        HOVER_BOB_AMPLITUDE, HOVER_BOB_RATE, HOVER_BOB_START, POWER_UP_SECONDS, SaiyajinPose,
    },
};
use crate::{
    Bake, HUMANOID_GLB, MATERIALS,
    animation::{Animation, RigPose, SAMPLE_HZ},
    autobs, pack_f32,
};

pub(super) fn bake_clips(root: &Path, bake: &mut Bake<'_>) -> Result<[Value; 4]> {
    let mut reel = Reel::load(root, HUMANOID_GLB, &MATERIALS, bake.mesh.body_start)?
        .context("motion directory is missing")?;
    Ok([
        bake_reel(bake, &mut reel)?,
        bake_drawing(bake, 0)?,
        bake_drawing(bake, 1)?,
        bake_saiyajin(bake)?,
    ])
}

fn bake_reel(bake: &mut Bake<'_>, reel: &mut Reel) -> Result<Value> {
    let start = bake.frames();
    let frames = reel.frame_count();
    let mut phases = Vec::new();
    let mut previous = None;
    for frame in 0..frames {
        let phase = reel.phase(frame);
        if previous != Some(phase) {
            phases.push((frame, phase));
            previous = Some(phase);
        }
        let corrected = reel.corrects_knees(frame);
        let pose = reel.sample(frame)?;
        bake.push(
            pose.joint_world,
            pose.world_offset,
            corrected,
            pose.positions,
            pose.normals,
            Vec3::ZERO,
        )?;
    }
    Ok(
        json!({"title": "Motion reel", "start": start, "frames": frames, "loop": true, "phases": phases}),
    )
}

fn bake_drawing(bake: &mut Bake<'_>, artwork: usize) -> Result<Value> {
    let mut drawing = Butterfly::new(HUMANOID_GLB, &MATERIALS, bake.mesh.body_end, artwork)?;
    let start = bake.frames();
    let frames = drawing.frame_count();
    let mut phases = Vec::new();
    let mut previous = None;
    let mut overlays = Vec::with_capacity(frames);
    let strokes = drawing
        .strokes(frames - 1)
        .map(|stroke| pack_f32(stroke.iter().flatten().flat_map(|point| point.to_array())))
        .collect::<Result<Vec<_>>>()?;
    for frame in 0..frames {
        let phase = drawing.phase(frame);
        if previous != Some(phase) {
            phases.push((frame, phase));
            previous = Some(phase);
        }
        let mut counts = [0; 4];
        for (count, ribbon) in counts.iter_mut().zip(drawing.strokes(frame)) {
            *count = ribbon.len() * 2;
        }
        overlays.push(counts);
        let pose = drawing.sample(frame)?;
        bake.push(
            pose.joint_world,
            pose.world_offset,
            false,
            pose.positions,
            pose.normals,
            Vec3::ZERO,
        )?;
    }
    Ok(json!({
        "title": format!("Butterfly {}", artwork + 1), "start": start, "frames": frames,
        "phases": phases, "strokes": strokes, "overlays": overlays,
    }))
}

fn bake_saiyajin(bake: &mut Bake<'_>) -> Result<Value> {
    // Ready pose, then the finite power-up. The shader continues the global
    // hover sine after the last sample, whose phase is retained in metadata.
    let power_frames = (POWER_UP_SECONDS * SAMPLE_HZ as f32).ceil() as usize + 1;
    let mut body = Animation::procedural(HUMANOID_GLB, &MATERIALS)?;
    let mut power = SaiyajinPose::new(HUMANOID_GLB)?;
    let start = bake.frames();
    let captured = RigPose::default();
    for frame in 0..power_frames {
        power.apply(&mut body, &captured, frame as f32 / SAMPLE_HZ as f32);
        let pose = body.skin();
        let lowest = bake
            .mesh
            .originals
            .iter()
            .map(|&index| pose.positions[index][1])
            .fold(f32::INFINITY, f32::min);
        let lift = Vec3::Y * (-lowest).max(0.0);
        bake.push(
            pose.joint_world,
            lift,
            false,
            pose.positions,
            pose.normals,
            lift,
        )?;
    }
    Ok(json!({
        "title": "Saiyajin", "start": start, "frames": power_frames,
        "phases": [[0, "Power-up"]], "orbitSeconds": autobs::SAIYAJIN_ORBIT_NS as f32 * 1e-9,
        "hover": [HOVER_BOB_START, HOVER_BOB_RATE, HOVER_BOB_AMPLITUDE],
    }))
}
