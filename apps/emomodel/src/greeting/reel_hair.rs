use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use glam::{Mat4, Quat, Vec3};
use procedural_hair::{BackHair, HairCurve, PHYSICS_HZ};
use trueos::worker::{self, CorePreference, JoinHandle, Placement};

use super::{SECOND_NS, back_hair, report};
use crate::hair_body::BodyBack;

const SAMPLE_NS: u64 = SECOND_NS / PHYSICS_HZ as u64;

#[derive(Clone, Copy)]
pub(super) enum Reset {
    Head,
    Opening,
}

struct Solver {
    hair: BackHair,
    opening: BackHair,
    opening_drape: Vec<HairCurve>,
    body: BodyBack,
    indices: Vec<u32>,
}

impl Solver {
    fn sample(
        &mut self,
        positions: &[[f32; 3]],
        head: Mat4,
        body_yaw: Quat,
        loop_blend: f32,
        reset: Option<Reset>,
    ) -> Result<Vec<HairCurve>> {
        match reset {
            Some(Reset::Head) => self.hair = BackHair::new_with_body(head, body_yaw)?,
            Some(Reset::Opening) => self.hair.clone_from(&self.opening),
            None => (),
        }
        self.body.update(positions, &self.indices, body_yaw);
        back_hair::step(&mut self.hair, head, body_yaw, Vec3::ZERO, &self.body);
        let mut curves = Vec::with_capacity(self.hair.guide_count());
        self.hair
            .append_loop_pose(&self.opening_drape, loop_blend, &mut curves);
        Ok(curves)
    }
}

struct Sample {
    curves: Vec<HairCurve>,
    placement: Option<Placement>,
}

pub(super) struct LiveHair {
    solver: Arc<Mutex<Solver>>,
    pending: Option<JoinHandle<Result<Sample>>>,
    last_tick: Option<u64>,
    reset: Option<Reset>,
    previous: Vec<HairCurve>,
    latest: Vec<HairCurve>,
    blend_started_ns: u64,
    reported_worker: bool,
    reported_fallback: bool,
}

impl LiveHair {
    pub(super) fn new(hair: BackHair, body: BodyBack, indices: Vec<u32>) -> Self {
        let mut curves = Vec::with_capacity(hair.guide_count());
        hair.append_pose(&mut curves);
        Self {
            solver: Arc::new(Mutex::new(Solver {
                opening: hair.clone(),
                hair,
                opening_drape: curves.clone(),
                body,
                indices,
            })),
            pending: None,
            last_tick: None,
            reset: None,
            previous: curves.clone(),
            latest: curves,
            blend_started_ns: 0,
            reported_worker: false,
            reported_fallback: false,
        }
    }

    pub(super) fn reset(&mut self, reset: Reset) {
        self.reset = Some(reset);
        self.last_tick = None;
    }

    pub(super) fn update(
        &mut self,
        now_ns: u64,
        positions: &[[f32; 3]],
        head: Mat4,
        body_yaw: Quat,
        loop_blend: f32,
        drape: &mut Vec<HairCurve>,
    ) -> Result<()> {
        if let Some(result) = self.pending.as_mut().and_then(JoinHandle::try_take) {
            self.pending = None;
            // A restart supersedes the in-flight sample. Wait for retirement
            // before changing the solver state or submitting another sample.
            if self.reset.is_none() {
                let sample = result.context("live hair worker dropped its result")??;
                if !self.reported_worker {
                    self.reported_worker = true;
                    report(format_args!(
                        "avatar hair physics_hz={PHYSICS_HZ} worker={:?}",
                        sample.placement
                    ));
                }
                self.accept(sample.curves, now_ns, head, drape);
            }
        }

        let tick = now_ns / SAMPLE_NS;
        if self.pending.is_none() && self.last_tick != Some(tick) {
            // Sample only the latest available pose. Slow frames and busy
            // workers never queue a backlog of missed physics updates.
            self.last_tick = Some(tick);
            let reset = self.reset.take();
            let solver = Arc::clone(&self.solver);
            let snapshot = positions.to_vec();
            match worker::spawn_with_preference(CorePreference::PreferPerformance, move || {
                let curves = solver
                    .lock()
                    .expect("live hair solver lock")
                    .sample(&snapshot, head, body_yaw, loop_blend, reset)?;
                Ok(Sample {
                    curves,
                    placement: worker::placement(),
                })
            }) {
                Ok(pending) => self.pending = Some(pending),
                Err(error) => {
                    if !self.reported_fallback {
                        self.reported_fallback = true;
                        report(format_args!(
                            "avatar hair physics_hz={PHYSICS_HZ} worker fallback: {error}"
                        ));
                    }
                    let curves = self
                        .solver
                        .lock()
                        .expect("live hair solver lock")
                        .sample(positions, head, body_yaw, loop_blend, reset)?;
                    self.accept(curves, now_ns, head, drape);
                }
            }
        }

        self.interpolate(now_ns, head, drape);
        Ok(())
    }

    fn accept(
        &mut self,
        curves: Vec<HairCurve>,
        now_ns: u64,
        head: Mat4,
        drape: &mut Vec<HairCurve>,
    ) {
        // Blend from the displayed shape even if the newly finished sample
        // arrived while the previous blend was still in progress.
        self.interpolate(now_ns, head, drape);
        std::mem::swap(&mut self.previous, drape);
        self.latest = curves;
        self.blend_started_ns = now_ns;
    }

    fn interpolate(&self, now_ns: u64, head: Mat4, drape: &mut Vec<HairCurve>) {
        let blend =
            now_ns.saturating_sub(self.blend_started_ns).min(SAMPLE_NS) as f32 / SAMPLE_NS as f32;
        drape.clear();
        HairCurve::append_interpolated_pose(&self.previous, &self.latest, blend, head, drape);
    }
}
