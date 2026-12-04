use std::f32::consts::TAU;

use glam::{Mat3, Mat4, Quat, Vec3};

use super::camera_projection::project;

const ORBIT_NS: u64 = 4_500_000_000;
const RISE_NS: u64 = 7_000_000_000;
const ROLL_NS: u64 = 3_200_000_000;
const DRIFT_NS: u64 = 10_000_000_000;
const COLLAPSE_NS: u64 = 1_300_000_000;
const HOLD_NS: u64 = 3_000_000_000;
const RELEASE_NS: u64 = 700_000_000;
const HOLD_START_NS: u64 = DRIFT_NS + COLLAPSE_NS;
const RELEASE_START_NS: u64 = HOLD_START_NS + HOLD_NS;
const CYCLE_NS: u64 = RELEASE_START_NS + RELEASE_NS;
const ORBIT_RADIUS: f32 = 0.58;
const REACH: f32 = 0.92;
const PULL: f32 = 0.90;
const OFFSCREEN: Vec3 = Vec3::splat(2.0);
pub(super) const FRAME_HALF_WIDTH: f32 = 0.88;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Prop {
    Glass,
    PokeBall,
}

pub(super) struct Scene {
    started_ns: u64,
    pub(super) prop: Prop,
}

impl Scene {
    pub(super) fn new(started_ns: u64, prop: Prop) -> Self {
        Self { started_ns, prop }
    }

    pub(super) fn sample(&self, now_ns: u64, hips: Vec3, feet_y: f32, head_y: f32) -> Singularity {
        let elapsed_ns = now_ns.saturating_sub(self.started_ns);
        let phase_ns = elapsed_ns % CYCLE_NS;
        let squeeze = if phase_ns < DRIFT_NS {
            0.0
        } else if phase_ns < HOLD_START_NS {
            let t = (phase_ns - DRIFT_NS) as f32 / COLLAPSE_NS as f32;
            t * t
        } else if phase_ns < RELEASE_START_NS {
            1.0
        } else {
            let t = (phase_ns - RELEASE_START_NS) as f32 / RELEASE_NS as f32;
            (1.0 - t).powi(3)
        };
        let center = orbit_center(elapsed_ns, hips, feet_y, head_y);
        let chest = hips + Vec3::Y * ((head_y - hips.y) * 0.45);
        let forward = (chest - center).normalize();
        let right = Vec3::Y.cross(forward).normalize();
        let inward = Quat::from_mat3(&Mat3::from_cols(right, forward.cross(right), forward));
        // Make one extra turn in the first ten seconds, easing to button-first.
        let turn = TAU * phase_ns.min(DRIFT_NS) as f32 / DRIFT_NS as f32;
        let roll = TAU * (elapsed_ns % ROLL_NS) as f32 / ROLL_NS as f32;
        let rotation = inward
            * Quat::from_rotation_y(turn.sin() - turn)
            * Quat::from_rotation_z(0.24 * roll.sin());
        Singularity {
            center,
            vector_center: orbit_center(
                elapsed_ns.saturating_add(ORBIT_NS / 2),
                hips,
                feet_y,
                head_y,
            ),
            rotation,
            squeeze,
            prop: self.prop,
        }
    }
}

fn orbit_center(elapsed_ns: u64, hips: Vec3, feet_y: f32, head_y: f32) -> Vec3 {
    let angle = TAU * (elapsed_ns % ORBIT_NS) as f32 / ORBIT_NS as f32;
    let rise = TAU * (elapsed_ns % RISE_NS) as f32 / RISE_NS as f32;
    let (sin, cos) = angle.sin_cos();
    Vec3::new(
        hips.x + ORBIT_RADIUS * cos,
        feet_y + (head_y - feet_y) * (0.55 + 0.45 * rise.sin()),
        hips.z + ORBIT_RADIUS * sin,
    )
}

pub(super) struct Singularity {
    center: Vec3,
    pub(super) vector_center: Vec3,
    pub(super) rotation: Quat,
    pub(super) prop: Prop,
    squeeze: f32,
}

impl Singularity {
    pub(super) fn center(&self) -> Vec3 {
        self.center
    }

    pub(super) fn bend_clip(
        &self,
        clip: Vec3,
        projection: Mat4,
        inverse: Mat4,
        attached: bool,
    ) -> Option<Vec3> {
        let squeeze = if attached { self.squeeze } else { 0.0 };
        if squeeze == 1.0 {
            return Some(OFFSCREEN);
        }
        if !(0.0..=1.0).contains(&clip.z) {
            return None;
        }
        let homogeneous = inverse * clip.extend(1.0);
        if !homogeneous.w.is_finite() || homogeneous.w <= 1e-8 {
            return None;
        }
        let world = homogeneous.truncate() / homogeneous.w;
        let delta = self.center - world;
        let falloff = (1.0 - delta.length_squared() / (REACH * REACH)).max(0.0);
        // Squaring the falloff joins the original geometry smoothly at the edge.
        let local = PULL * falloff * falloff;
        let pull = local + (1.0 - local) * squeeze;
        (pull > 0.0).then(|| project(projection, world + delta * pull))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::camera::rh::proj::directx::perspective;
    use glam::{Vec2, Vec3Swizzles};

    #[test]
    fn orbit_follows_the_hips_and_sweeps_from_feet_to_head() {
        let hips = Vec3::new(2.0, 0.9, -1.0);
        let at = |time| orbit_center(time, hips, 0.2, 1.8);
        let start = at(0);
        assert!(
            start
                .xz()
                .abs_diff_eq(hips.xz() + Vec2::X * ORBIT_RADIUS, 1e-6)
        );
        assert!(
            at(ORBIT_NS / 2)
                .xz()
                .abs_diff_eq(hips.xz() - Vec2::X * ORBIT_RADIUS, 1e-6)
        );
        assert!(at(ORBIT_NS).xz().abs_diff_eq(start.xz(), 1e-6));
        assert!((at(RISE_NS / 4).y - 1.8).abs() < 1e-6);
        assert!((at(3 * RISE_NS / 4).y - 0.36).abs() < 1e-6);
    }

    #[test]
    fn warp_is_strong_near_the_point_and_local_in_depth() {
        let projection = perspective(0.9, 1.6, 0.1, 50.0);
        let inverse = projection.inverse();
        let center = Vec3::new(0.1, 0.0, -2.0);
        let point = Singularity {
            center,
            vector_center: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            prop: Prop::Glass,
            squeeze: 0.0,
        };
        let near = project(projection, center + Vec3::X * 0.30);
        let bent = point.bend_clip(near, projection, inverse, true).unwrap();
        let bent_world = inverse.project_point3(bent);
        assert!(bent_world.distance(center) < 0.10);
        let far = project(projection, center * 1.5);
        assert!(point.bend_clip(far, projection, inverse, true).is_none());
        assert!(
            point
                .bend_clip(OFFSCREEN, projection, inverse, true)
                .is_none()
        );
    }

    #[test]
    fn cycle_keeps_orbiting_during_every_phase() {
        let start = 2_500_000_000;
        let scene = Scene::new(start, Prop::Glass);
        let hips = Vec3::new(0.1, 0.9, 0.2);
        for (elapsed, squeeze) in [
            (DRIFT_NS - 1, 0.0),
            (DRIFT_NS + COLLAPSE_NS / 2, 0.25),
            (HOLD_START_NS, 1.0),
            (RELEASE_START_NS - 1, 1.0),
            (RELEASE_START_NS + RELEASE_NS / 2, 0.125),
            (CYCLE_NS, 0.0),
            (CYCLE_NS + DRIFT_NS + COLLAPSE_NS / 2, 0.25),
        ] {
            let point = scene.sample(start + elapsed, hips, 0.2, 1.8);
            assert_eq!(point.center, orbit_center(elapsed, hips, 0.2, 1.8));
            assert!(
                (point.center.xz() + point.vector_center.xz()).abs_diff_eq(2.0 * hips.xz(), 1e-6)
            );
            assert_eq!(point.squeeze, squeeze);
        }
    }

    #[test]
    fn collapse_reaches_distant_avatar_vertices_and_hides_them_for_the_hold() {
        let projection = perspective(0.9, 1.6, 0.1, 50.0);
        let inverse = projection.inverse();
        let center = Vec3::new(0.0, 0.0, -2.0);
        let world = center + Vec3::X * 1.5;
        let far = project(projection, world);
        let mut point = Singularity {
            center,
            vector_center: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            prop: Prop::Glass,
            squeeze: 0.75,
        };
        let bent = point.bend_clip(far, projection, inverse, true).unwrap();
        assert!(bent.abs_diff_eq(project(projection, world.lerp(center, 0.75)), 1e-6));
        assert!(point.bend_clip(far, projection, inverse, false).is_none());

        point.squeeze = 1.0;
        assert_eq!(
            point.bend_clip(far, projection, inverse, true),
            Some(OFFSCREEN)
        );
        assert_eq!(
            point.bend_clip(OFFSCREEN, projection, inverse, true),
            Some(OFFSCREEN)
        );
        assert!(point.bend_clip(far, projection, inverse, false).is_none());
    }

    #[test]
    fn ball_spins_freely_then_aims_its_button_at_the_avatar() {
        let scene = Scene::new(0, Prop::PokeBall);
        let hips = Vec3::new(0.1, 0.9, 0.2);
        let head_y = 1.8;
        let chest = hips + Vec3::Y * ((head_y - hips.y) * 0.45);
        let spin = scene.sample(DRIFT_NS / 2, hips, 0.2, head_y);
        let inward = (chest - spin.center()).normalize();
        assert!((spin.rotation * Vec3::Z).dot(inward) < -0.999);
        for time in [
            DRIFT_NS,
            HOLD_START_NS,
            RELEASE_START_NS,
            CYCLE_NS - 1,
            CYCLE_NS,
        ] {
            let point = scene.sample(time, hips, 0.2, head_y);
            let inward = (chest - point.center()).normalize();
            assert!((point.rotation * Vec3::Z).abs_diff_eq(inward, 1e-5));
        }
    }
}
