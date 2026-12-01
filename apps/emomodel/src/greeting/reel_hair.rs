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
    indices: Vec<u32>,
    quiet_body: Vec<[f32; 3]>,
}

impl Solver {
    fn sample(
        &mut self,
        positions: &[[f32; 3]],
        head: Mat4,
        body_yaw: Quat,
        upper_body_from_bind: Option<Mat4>,
        loop_blend: f32,
        wind: Vec3,
        headband_release: f32,
        reset: Option<Reset>,
        seconds: f64,
        mut body: BodyBack,
    ) -> Result<Sample> {
        match reset {
            Some(Reset::Head) => self.hair = BackHair::new_with_body(head, body_yaw)?,
            Some(Reset::Opening) => self.hair.clone_from(&self.opening),
            None => (),
        }
        if reset.is_some() {
            self.quiet_body.clear();
        }
        let body_moving = self.body_moved(positions);
        body.update(positions, &self.indices, body_yaw, upper_body_from_bind);
        let sway = self.hair.step_live_with_wind(
            head,
            body_yaw,
            body_moving,
            wind,
            headband_release,
            seconds,
            |point| body.project_hair(point, back_hair::BODY_CLEARANCE),
        );
        let mut curves = Vec::with_capacity(self.hair.guide_count());
        self.hair
            .append_loop_pose(&self.opening_drape, loop_blend, &mut curves);
        Ok(Sample {
            curves,
            body,
            sway,
            turn_airflow: self.hair.turn_airflow(),
            placement: None,
        })
    }

    fn body_moved(&mut self, positions: &[[f32; 3]]) -> bool {
        // A cumulative pose check catches animated limbs as well as head turns.
        let samples = || positions.iter().step_by((positions.len() / 32).max(1));
        let moved = self.quiet_body.len() != samples().len()
            || samples().zip(&self.quiet_body).any(|(&current, &quiet)| {
                Vec3::from_array(current).distance_squared(Vec3::from_array(quiet))
                    > 0.004_f32.powi(2)
            });
        if moved {
            self.quiet_body.clear();
            self.quiet_body.extend(samples().copied());
        }
        moved
    }
}

struct Sample {
    curves: Vec<HairCurve>,
    body: BodyBack,
    sway: f32,
    turn_airflow: Vec3,
    placement: Option<Placement>,
}

pub(super) struct LiveHair {
    solver: Arc<Mutex<Solver>>,
    pending: Option<JoinHandle<Result<Sample>>>,
    last_tick: Option<u64>,
    reset: Option<Reset>,
    restarting_head: bool,
    previous: Vec<HairCurve>,
    latest: Vec<HairCurve>,
    body: BodyBack,
    spare_body: BodyBack,
    head_y: f32,
    previous_sway: f32,
    latest_sway: f32,
    displayed_sway: f32,
    turn_airflow: Vec3,
    blend_started_ns: u64,
    reported_worker: bool,
    reported_fallback: bool,
}

impl LiveHair {
    pub(super) fn new(hair: BackHair, body: BodyBack, indices: Vec<u32>) -> Self {
        let mut curves = Vec::with_capacity(hair.guide_count());
        hair.append_pose(&mut curves);
        let turn_airflow = hair.turn_airflow();
        Self {
            solver: Arc::new(Mutex::new(Solver {
                opening: hair.clone(),
                hair,
                opening_drape: curves.clone(),
                indices,
                quiet_body: Vec::new(),
            })),
            pending: None,
            last_tick: None,
            reset: None,
            restarting_head: false,
            previous: curves.clone(),
            latest: curves,
            body,
            spare_body: BodyBack::default(),
            head_y: 0.0,
            previous_sway: 1.0,
            latest_sway: 1.0,
            displayed_sway: 1.0,
            turn_airflow,
            blend_started_ns: 0,
            reported_worker: false,
            reported_fallback: false,
        }
    }

    pub(super) fn reset(&mut self, reset: Reset) {
        self.reset = Some(reset);
        self.restarting_head |= matches!(reset, Reset::Head);
        self.last_tick = None;
    }

    pub(super) fn follower_sway(&self) -> f32 {
        self.displayed_sway
    }

    pub(super) fn turn_airflow(&self) -> Vec3 {
        if self.restarting_head {
            Vec3::ZERO
        } else {
            self.turn_airflow
        }
    }

    pub(super) fn shoulder_contact(&self, [joint, entry, center, exit]: [Vec3; 4]) -> bool {
        (0.13..=0.34).contains(&(self.head_y - joint.y))
            && self.body.project(joint, back_hair::BODY_CLEARANCE + 0.012) != joint
            && self.body.clears_segment(entry, center, 0.001)
            && self.body.clears_segment(center, exit, 0.001)
    }

    pub(super) fn update(
        &mut self,
        now_ns: u64,
        positions: &[[f32; 3]],
        head: Mat4,
        body_yaw: Quat,
        upper_body_from_bind: Option<Mat4>,
        loop_blend: f32,
        wind: Vec3,
        headband_release: f32,
        drape: &mut Vec<HairCurve>,
    ) -> Result<()> {
        self.head_y = head.transform_point3(Vec3::new(0.0, 1.42, -0.015)).y;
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
                self.accept(sample, now_ns, head, drape);
            } else if let Ok(Ok(sample)) = result {
                self.spare_body = sample.body;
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
            let body = std::mem::take(&mut self.spare_body);
            let seconds = now_ns as f64 / SECOND_NS as f64;
            match worker::spawn_with_preference(CorePreference::PreferPerformance, move || {
                let mut sample = solver.lock().expect("live hair solver lock").sample(
                    &snapshot,
                    head,
                    body_yaw,
                    upper_body_from_bind,
                    loop_blend,
                    wind,
                    headband_release,
                    reset,
                    seconds,
                    body,
                )?;
                sample.placement = worker::placement();
                Ok(sample)
            }) {
                Ok(pending) => self.pending = Some(pending),
                Err(error) => {
                    if !self.reported_fallback {
                        self.reported_fallback = true;
                        report(format_args!(
                            "avatar hair physics_hz={PHYSICS_HZ} worker fallback: {error}"
                        ));
                    }
                    let sample = self.solver.lock().expect("live hair solver lock").sample(
                        positions,
                        head,
                        body_yaw,
                        upper_body_from_bind,
                        loop_blend,
                        wind,
                        headband_release,
                        reset,
                        seconds,
                        std::mem::take(&mut self.spare_body),
                    )?;
                    self.accept(sample, now_ns, head, drape);
                }
            }
        }

        self.interpolate(now_ns, head, drape);
        Ok(())
    }

    fn accept(&mut self, sample: Sample, now_ns: u64, head: Mat4, drape: &mut Vec<HairCurve>) {
        if std::mem::take(&mut self.restarting_head) {
            // Re-enabling hair starts a fresh world-space history.
            self.previous.clone_from(&sample.curves);
            self.previous_sway = sample.sway;
        } else {
            // Resume from the displayed shape if the previous blend is still in progress.
            self.interpolate(now_ns, head, drape);
            std::mem::swap(&mut self.previous, drape);
            self.previous_sway = self.displayed_sway;
        }
        self.latest = sample.curves;
        self.spare_body = std::mem::replace(&mut self.body, sample.body);
        self.latest_sway = sample.sway;
        self.turn_airflow = sample.turn_airflow;
        self.blend_started_ns = now_ns;
    }

    fn interpolate(&mut self, now_ns: u64, head: Mat4, drape: &mut Vec<HairCurve>) {
        let blend =
            now_ns.saturating_sub(self.blend_started_ns).min(SAMPLE_NS) as f32 / SAMPLE_NS as f32;
        drape.clear();
        if self.restarting_head {
            // Attach the cached drape to the active head until the reset sample arrives.
            HairCurve::append_interpolated_pose(&self.previous, &self.latest, blend, head, drape);
        } else {
            HairCurve::append_stabilized_interpolated_pose(
                &self.previous,
                &self.latest,
                blend,
                head,
                drape,
            );
        }
        self.displayed_sway = self.previous_sway + (self.latest_sway - self.previous_sway) * blend;
    }
}
