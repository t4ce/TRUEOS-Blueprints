use std::f32::consts::{FRAC_PI_2, PI, TAU};

use glam::Vec3;

use super::{
    reel::GROUND_Y,
    saiyajin_pose::{HOVER_HEIGHT, POWER_UP_SECONDS},
};

const SECOND_NS: u64 = 1_000_000_000;
const HOVER_DELAY_NS: u64 = 7_500_000_000;
const START_NS: u64 = (POWER_UP_SECONDS as f64 * SECOND_NS as f64) as u64 + HOVER_DELAY_NS;
const ARRIVED: u64 = 2_900_000_000;
const DEPART: u64 = ARRIVED + 2_600_000_000;
const OFFSCREEN: u64 = DEPART + 2_600_000_000;
const RETURN: u64 = OFFSCREEN + 1_100_000_000;
const DOCKED: u64 = RETURN + 2_300_000_000;
const JUMP: u64 = DOCKED + 350_000_000;
const LANDED: u64 = JUMP + 1_100_000_000;
const FINISH: u64 = LANDED + 450_000_000;
const PARKED: Vec3 = Vec3::new(0.0, GROUND_Y + HOVER_HEIGHT, 0.0);
const JUMP_FROM: Vec3 = Vec3::new(-0.36, GROUND_Y + HOVER_HEIGHT + 0.03, 0.08);

pub(super) struct RideSample {
    pub(super) cloud: Vec3,
    pub(super) travel: Vec3,
    pub(super) size: f32,
    pub(super) cloud_gain: f32,
    pub(super) support: Vec3,
    pub(super) yaw: f32,
    pub(super) seat: f32,
    pub(super) jump: f32,
}

pub(super) fn elapsed(powered_elapsed_ns: u64) -> Option<u64> {
    powered_elapsed_ns.checked_sub(START_NS)
}

pub(super) fn finished(ride_elapsed_ns: u64) -> bool {
    ride_elapsed_ns >= FINISH
}

pub(super) fn aura_gain(t: u64) -> f32 {
    1.0 - ease(progress(t, ARRIVED, ARRIVED + 1_100_000_000))
}

pub(super) fn sample(t: u64, half_width: f32) -> RideSample {
    let cloud = path(t, half_width);
    let heading_sample = 16_000_000;
    let mut travel = path(t.saturating_add(heading_sample), half_width)
        - path(t.saturating_sub(heading_sample), half_width);
    if travel.length_squared() < 1.0e-8 {
        travel = if t < RETURN { Vec3::NEG_X } else { Vec3::X };
    }
    let yaw = if t < OFFSCREEN {
        FRAC_PI_2 * ease(progress(t, DEPART, DEPART + 850_000_000))
    } else if t < RETURN {
        FRAC_PI_2 - PI * ease(progress(t, OFFSCREEN, RETURN))
    } else {
        -FRAC_PI_2 * (1.0 - ease(progress(t, DOCKED - 850_000_000, DOCKED)))
    };
    RideSample {
        cloud,
        travel,
        size: 0.30 + 0.70 * ease(progress(t, 0, ARRIVED)),
        cloud_gain: ease(progress(t, 0, 450_000_000))
            * (1.0 - ease(progress(t, JUMP + 200_000_000, LANDED))),
        support: if t < JUMP { cloud } else { JUMP_FROM },
        yaw,
        seat: ease(progress(t, ARRIVED, DEPART)),
        jump: progress(t, JUMP, LANDED),
    }
}

fn path(t: u64, half_width: f32) -> Vec3 {
    let edge = Vec3::new(-half_width - 1.15, 0.96, 0.65);
    let turn = edge + Vec3::new(-0.22, 0.0, 0.52);
    if t < ARRIVED {
        let phase = progress(t, 0, ARRIVED);
        let curl = TAU * 1.3 * phase;
        let decay = (1.0 - phase).powi(2);
        PARKED
            + Vec3::new(
                (half_width + 0.70) * curl.cos(),
                0.32 + 0.28 * curl.sin(),
                4.8,
            ) * decay
    } else if t < DEPART {
        PARKED
    } else if t < OFFSCREEN {
        let mix = ease(progress(t, DEPART, OFFSCREEN));
        PARKED.lerp(edge, mix) + Vec3::new(0.0, 0.18, -0.48) * (PI * mix).sin()
    } else if t < RETURN {
        let mix = ease(progress(t, OFFSCREEN, RETURN));
        edge.lerp(turn, mix) + Vec3::new(-0.20, 0.15, 0.0) * (PI * mix).sin()
    } else if t < DOCKED {
        let mix = ease(progress(t, RETURN, DOCKED));
        turn.lerp(JUMP_FROM, mix) + Vec3::new(0.0, 0.16, -0.45) * (PI * mix).sin()
    } else {
        let mix = ease(progress(t, JUMP + 180_000_000, LANDED));
        JUMP_FROM.lerp(edge, mix)
    }
}

fn progress(t: u64, start: u64, end: u64) -> f32 {
    t.saturating_sub(start).min(end - start) as f32 / (end - start) as f32
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_waits_for_hover_and_parks_before_picking_up_the_rider() {
        assert_eq!(elapsed(START_NS - 1), None);
        assert_eq!(elapsed(START_NS), Some(0));
        assert_eq!(sample(0, 1.0).seat, 0.0);
        assert!(sample(50_000_000, 1.0).cloud.z > 4.0);
        assert_eq!(sample(ARRIVED, 1.0).cloud, PARKED);
        assert_eq!(aura_gain(ARRIVED), 1.0);
        assert_eq!(aura_gain(DEPART), 0.0);
        assert_eq!(sample(DEPART, 1.0).seat, 1.0);
        assert!(sample(DEPART - 1, 1.0).cloud.abs_diff_eq(PARKED, 1.0e-5));
    }

    #[test]
    fn ride_clears_both_narrow_and_wide_views_and_returns_to_jump() {
        for half_width in [0.4, 1.0, 4.0] {
            let outbound = sample(OFFSCREEN, half_width);
            assert!(outbound.support.x <= -half_width - 1.1);
            assert_eq!(outbound.yaw, FRAC_PI_2);
            let inbound = sample(RETURN, half_width);
            assert!(inbound.support.x <= -half_width - 1.1);
            assert_eq!(inbound.yaw, -FRAC_PI_2);
            assert_eq!(sample(JUMP, half_width).support, JUMP_FROM);
            assert_eq!(sample(JUMP, half_width).jump, 0.0);
            assert_eq!(sample(LANDED, half_width).jump, 1.0);
            assert_eq!(sample(LANDED, half_width).cloud_gain, 0.0);
        }
        assert!(!finished(LANDED));
        assert!(finished(FINISH));
    }
}
