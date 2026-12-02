use glam::{Vec2, Vec3};
use std::f32::consts::TAU;

pub(super) const PANEL_COLOR: [u8; 4] = [66, 75, 96, 255];
pub(super) const EMITTER_COLOR: [u8; 4] = [255, 227, 174, 255];
pub(super) const VERTEX_CAPACITY: usize = 20;
pub(super) const INDEX_CAPACITY: usize = 30;

const PANEL_NORMAL: Vec3 = Vec3::new(0.35, 0.0, -0.9367497);
const PANEL_RIGHT: Vec3 = Vec3::new(-PANEL_NORMAL.z, 0.0, PANEL_NORMAL.x);
const HEAD_HEIGHT: Vec3 = Vec3::new(0.0, 1.42, -0.07);
const PANEL_DISTANCE: f32 = 0.43;
const PANEL_OFFSET: f32 = 0.15;
const PANEL_HALF: Vec2 = Vec2::new(0.16, 0.225);
const APERTURE_HALF: Vec2 = Vec2::new(0.045, 0.085);
const EMITTER_DISTANCE: f32 = 0.48;
const EMITTER_HALF: Vec2 = Vec2::splat(0.026);
const APERTURE_FEATHER: f32 = 0.013;
const PERIOD_NS: u64 = 6_000_000_000;
const LIGHT_RGB: Vec3 = Vec3::new(1.0, 0.84, 0.66);
const INTENSITY: f32 = 0.98;

pub(super) struct WindowLight {
    center: Vec3,
    emitter: Vec3,
}

impl WindowLight {
    pub(super) fn at_time(now_ns: u64) -> Self {
        let phase = (now_ns % PERIOD_NS) as f32 * (TAU / PERIOD_NS as f32);
        let (sweep, rise) = phase.sin_cos();
        let center = HEAD_HEIGHT + PANEL_NORMAL * PANEL_DISTANCE + PANEL_RIGHT * PANEL_OFFSET;
        // The middle of the sweep aligns the opening with the avatar's face.
        let offset = PANEL_OFFSET * EMITTER_DISTANCE / PANEL_DISTANCE + 0.22 * sweep;
        let emitter = center
            + PANEL_NORMAL * EMITTER_DISTANCE
            + PANEL_RIGHT * offset
            + Vec3::Y * (0.045 * rise);
        Self { center, emitter }
    }

    pub(super) fn irradiance(&self, position: Vec3, normal: Vec3) -> Vec3 {
        let receiver = position - self.center;
        let depth = -receiver.dot(PANEL_NORMAL);
        if depth <= 0.0 {
            return Vec3::ZERO;
        }
        let to_light = self.emitter - position;
        let hit = receiver + to_light * (depth / (depth + EMITTER_DISTANCE));
        let aperture = Vec2::new(hit.dot(PANEL_RIGHT), hit.y);
        let edge = (APERTURE_HALF - aperture.abs()).min_element();
        if edge <= 0.0 {
            return Vec3::ZERO;
        }
        let softness = (edge / APERTURE_FEATHER).min(1.0);
        let visibility = softness * softness * (3.0 - 2.0 * softness);
        let distance_squared = to_light.length_squared();
        let incidence = (normal.dot(to_light) / distance_squared.sqrt()).max(0.0);
        LIGHT_RGB * (INTENSITY * visibility * incidence / (1.0 + distance_squared))
    }

    pub(super) fn panel_quads(&self) -> [[Vec3; 4]; 4] {
        let Vec2 { x, y } = PANEL_HALF;
        let opening = APERTURE_HALF;
        [
            (Vec2::new(-x, -y), Vec2::new(-opening.x, y)),
            (Vec2::new(opening.x, -y), Vec2::new(x, y)),
            (Vec2::new(-opening.x, -y), Vec2::new(opening.x, -opening.y)),
            (Vec2::new(-opening.x, opening.y), Vec2::new(opening.x, y)),
        ]
        .map(|(low, high)| quad(self.center, PANEL_RIGHT, low, high))
    }

    pub(super) fn emitter_quad(&self, back: Vec3) -> [Vec3; 4] {
        let right = Vec3::Y.cross(back).try_normalize().unwrap_or(Vec3::X);
        quad(self.emitter, right, -EMITTER_HALF, EMITTER_HALF)
    }
}

fn quad(center: Vec3, right: Vec3, low: Vec2, high: Vec2) -> [Vec3; 4] {
    [
        Vec2::new(low.x, low.y),
        Vec2::new(high.x, low.y),
        Vec2::new(low.x, high.y),
        Vec2::new(high.x, high.y),
    ]
    .map(|point| center + right * point.x + Vec3::Y * point.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aperture_transmits_only_to_the_receiving_side() {
        let light = WindowLight::at_time(0);
        assert!(light.irradiance(HEAD_HEIGHT, PANEL_NORMAL).max_element() > 0.3);
        assert_eq!(
            light.irradiance(HEAD_HEIGHT + Vec3::Y * 0.25, PANEL_NORMAL),
            Vec3::ZERO
        );
        assert_eq!(
            light.irradiance(light.center + PANEL_NORMAL * 0.1, PANEL_NORMAL),
            Vec3::ZERO
        );
        assert_eq!(light.irradiance(HEAD_HEIGHT, -PANEL_NORMAL), Vec3::ZERO);
    }

    #[test]
    fn the_source_sweeps_the_light_across_the_receiver_and_loops() {
        let across = PANEL_RIGHT * 0.19;
        let near = WindowLight::at_time(PERIOD_NS / 4);
        let far = WindowLight::at_time(3 * PERIOD_NS / 4);
        assert!(
            near.irradiance(HEAD_HEIGHT - across, PANEL_NORMAL)
                .max_element()
                > 0.3
        );
        assert_eq!(
            near.irradiance(HEAD_HEIGHT + across, PANEL_NORMAL),
            Vec3::ZERO
        );
        assert!(
            far.irradiance(HEAD_HEIGHT + across, PANEL_NORMAL)
                .max_element()
                > 0.3
        );
        assert_eq!(
            far.irradiance(HEAD_HEIGHT - across, PANEL_NORMAL),
            Vec3::ZERO
        );
        assert_eq!(
            WindowLight::at_time(PERIOD_NS).emitter,
            WindowLight::at_time(0).emitter
        );
    }
}
