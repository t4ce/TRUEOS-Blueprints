use std::{
    collections::HashMap,
    f32::consts::{FRAC_1_SQRT_2, TAU},
};

use glam::{Affine3A, IVec3, Mat4, Quat, Vec3};

use crate::{
    hair_rod::{HeadbandFixation, Rod, RodEffects, TurnFlow},
    hair_spring::Spring,
    obstacle::{
        HAIR_CLEARANCE as CLEARANCE, HEAD, HEAD_CENTER, downward_head_exit, preview_body_contact,
        preview_hair_contact, rotate_about_head,
    },
};

pub(crate) const POINTS: usize = 13;
pub(crate) const MAX_SEGMENTS: usize = 13;
pub(crate) const TIP_LINK_FRACTION: f32 = 2.0 / 3.0;
pub(crate) const GRAVITY: Vec3 = Vec3::new(0.0, -9.81, 0.0);
const FRAME_HZ: u8 = 45;
pub(crate) const FRAME_SECONDS: f32 = 1.0 / FRAME_HZ as f32;
pub const PHYSICS_HZ: u8 = 10;
// Half-frame units give both 45 FPS and 10 Hz exact integer periods.
const PREVIEW_FRAME_TICKS: u8 = PHYSICS_HZ;
const PREVIEW_PHYSICS_TICKS: u8 = FRAME_HZ;
const PREVIEW_PHYSICS_FRAMES: f32 = PREVIEW_PHYSICS_TICKS as f32 / PREVIEW_FRAME_TICKS as f32;
const GUIDE_SPREAD_PERCENT: u8 = 130;
const WIGGLE_DAMPING_LEVELS: [f32; 5] = [0.0, 0.125, 0.25, 0.375, 0.5];
const WIGGLE_DAMPING_SECONDS: f64 = 7.0;
pub(crate) const MAX_ROOT_LINE_WIDTH: u8 = 4;
const SUBSTEPS: u32 = 4;
const ROD_SPEED: f32 = 0.9;
const ROD_SETTLE_DAMPING: f32 = 1.0; // Medium
const TIP_WEIGHT: f32 = 0.5;
const MAX_WIND_ACCELERATION: f32 = 37.5;
const WIND_RESPONSE_SECONDS: f32 = 0.35;
const TURN_WIND_DEADBAND: f32 = 0.18;
const TURN_WIND_GAIN: f32 = 1.65;
const MAX_TURN_WIND: f32 = 4.2;
const TURN_WIND_RESPONSE_SECONDS: f32 = 0.15;
const TURN_WIND_LIFT: f32 = 0.22;
const FULL_TURN_FLOW_ACCELERATION: f32 = 3.0;
const GUST_HZ: f32 = 0.18;
const GUST_WAVELENGTH: f32 = 1.35;
const GUST_GAIN: f32 = 0.70;
const WIND_HEADINGS: [(Vec3, &str); 8] = [
    (Vec3::X, "+X"),
    (Vec3::new(FRAC_1_SQRT_2, 0.0, FRAC_1_SQRT_2), "+X/+Z"),
    (Vec3::Z, "+Z"),
    (Vec3::new(-FRAC_1_SQRT_2, 0.0, FRAC_1_SQRT_2), "-X/+Z"),
    (Vec3::NEG_X, "-X"),
    (Vec3::new(-FRAC_1_SQRT_2, 0.0, -FRAC_1_SQRT_2), "-X/-Z"),
    (Vec3::NEG_Z, "-Z"),
    (Vec3::new(FRAC_1_SQRT_2, 0.0, -FRAC_1_SQRT_2), "+X/-Z"),
];
#[cfg(target_os = "linux")]
pub(crate) const WIND_HEADING_COUNT: u8 = WIND_HEADINGS.len() as u8;
const UPRIGHT_FIXATION_PERCENT: f32 = 50.0;
// Within 15° of vertical, hold the endpoint so a screen-plane half turn
// reaches the inverted setting even with the camera's slight elevation.
const FIXATION_VERTICAL_ALIGNMENT: f32 = 0.965_925_8;
const SPREAD_STATIONS: usize = 4;
const SPREAD_PEAK_PROGRESS: f32 = 0.90;
const LATERAL_SPREAD_PEAK_PROGRESS: f32 = 0.65;
const SPREAD_RADIUS: f32 = 0.11;
const SPREAD_NEIGHBOR_SCALE: f32 = 5.0;
const MAX_SPREAD_ACCELERATION: f32 = 13.0;
// Reference free span for the base link density, in metres.
const REFERENCE_LENGTH: f32 = 0.68;
const REFERENCE_SEGMENTS: f32 = 8.0;
const HIGH_DETAIL_START: f32 = 0.875;
const IDLE_SETTLE_SECONDS: f32 = 1.5;
const IDLE_FADE_SECONDS: f32 = 0.25;
const IDLE_WAKE_SINE: f32 = 0.002_618; // Half-angle sine of 0.3°.
const IDLE_POSITION_THRESHOLD: f32 = 0.0005;
const IDLE_WIND_THRESHOLD: f32 = 0.10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HairMotion {
    Rope,
    Spring,
    Rod,
}

impl HairMotion {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Rope => "Loose rope",
            Self::Spring => "Elastic springs",
            Self::Rod => "Bending rod",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RodTuning {
    pub(crate) wind_strength_percent: u8,
    pub(crate) wind_heading: u8,
}

impl Default for RodTuning {
    fn default() -> Self {
        Self {
            wind_strength_percent: 0,
            wind_heading: 1,
        }
    }
}

impl RodTuning {
    fn wind_target(self) -> Vec3 {
        let strength = f32::from(self.wind_strength_percent) / 100.0;
        WIND_HEADINGS[self.wind_heading as usize].0 * (MAX_WIND_ACCELERATION * strength)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn wind_heading_label(self) -> &'static str {
        WIND_HEADINGS[self.wind_heading as usize].1
    }
}

pub(crate) fn fixation_percent_for(spawn_direction: Vec3) -> f32 {
    let alignment = spawn_direction.dot(Vec3::NEG_Y);
    let position = (0.5 + 0.5 * alignment / FIXATION_VERTICAL_ALIGNMENT).clamp(0.0, 1.0);
    UPRIGHT_FIXATION_PERCENT * (position * position * (3.0 - 2.0 * position))
}

#[derive(Clone, Copy)]
pub(crate) struct GuidePose {
    rotation: Quat,
    offset: Vec3,
    body_rotation: Quat,
    headband_release: f32,
}

impl GuidePose {
    #[allow(dead_code)] // Used by the animated-avatar library.
    pub(crate) fn from_head(head_from_bind: Mat4) -> Self {
        let (_, avatar_to_world, _) = head_from_bind.to_scale_rotation_translation();
        Self {
            rotation: avatar_to_world.conjugate(),
            offset: head_from_bind.transform_point3(HEAD_CENTER) - HEAD_CENTER,
            body_rotation: avatar_to_world,
            headband_release: 0.0,
        }
    }

    #[allow(dead_code)] // Used by the animated-avatar library.
    pub(crate) fn with_body_rotation(mut self, body_rotation: Quat) -> Self {
        self.body_rotation = body_rotation;
        self
    }

    #[allow(dead_code)] // Used by the live avatar through the library.
    pub(crate) fn with_headband_release(mut self, release: f32) -> Self {
        self.headband_release = release.clamp(0.0, 1.0);
        self
    }

    fn preview(rotation: Quat) -> Self {
        Self {
            rotation,
            offset: Vec3::ZERO,
            body_rotation: rotation.conjugate(),
            headband_release: 0.0,
        }
    }

    fn interpolate(self, next: Self, blend: f32) -> Self {
        Self {
            rotation: self.rotation.slerp(next.rotation, blend),
            offset: self.offset.lerp(next.offset, blend),
            body_rotation: self.body_rotation.slerp(next.body_rotation, blend),
            headband_release: self.headband_release
                + blend * (next.headband_release - self.headband_release),
        }
    }

    pub(crate) fn point_to_world(self, point: Vec3) -> Vec3 {
        rotate_about_head(point, self.rotation.conjugate()) + self.offset
    }

    pub(crate) fn point_to_bind(self, point: Vec3) -> Vec3 {
        rotate_about_head(point - self.offset, self.rotation)
    }

    pub(crate) fn into_display_bind(self, display: Self) -> Affine3A {
        Affine3A::from_rotation_translation(
            display.rotation * self.rotation.conjugate(),
            display.point_to_bind(self.point_to_world(Vec3::ZERO)),
        )
    }

    pub(crate) fn direction_to_world(self, direction: Vec3) -> Vec3 {
        self.rotation.conjugate() * direction
    }

    #[allow(dead_code)] // Used by the animated-avatar library.
    pub(crate) fn direction_to_bind(self, direction: Vec3) -> Vec3 {
        self.rotation * direction
    }

    #[allow(dead_code)] // Used by the animated-avatar library.
    fn head_contact(self, point: Vec3) -> Vec3 {
        let local = self.point_to_bind(point);
        let projected = HEAD.push_out(local, CLEARANCE);
        if projected == local {
            point
        } else {
            self.point_to_world(projected)
        }
    }

    fn preview_contact(self, point: Vec3) -> Vec3 {
        let point = self.head_contact(point);
        let local = rotate_about_head(point, self.body_rotation.conjugate());
        rotate_about_head(preview_body_contact(local), self.body_rotation)
    }
}

#[derive(Clone)]
pub(crate) struct RopeGuides {
    strands: Vec<Strand>,
    motion: HairMotion,
    pub(crate) pose: GuidePose,
    step_seconds: f32,
    preview: PreviewSamples,
    wind_baseline: Vec3,
    turn_wind: f32,
    gust_phase: f32,
    preview_seconds: f64,
    idle: IdleWiggle,
    lateral_spread_deltas: [[f32; MAX_SEGMENTS + 1]; MAX_SEGMENTS + 1],
    density: [HashMap<IVec3, DensityCell>; SPREAD_STATIONS],
}

#[derive(Clone)]
struct IdleWiggle {
    quiet_pose: GuidePose,
    quiet_seconds: f32,
    hold: f32,
    follower_sway: f32,
    saved_spread: Vec<[Vec3; MAX_SEGMENTS + 1]>,
}

#[derive(Clone)]
struct PreviewSamples {
    elapsed: u8,
    last_pose: GuidePose,
    previous_pose: GuidePose,
    previous: Vec<[Vec3; MAX_SEGMENTS + 1]>,
}

impl PreviewSamples {
    fn blend(&self) -> f32 {
        f32::from(self.elapsed) / f32::from(PREVIEW_PHYSICS_TICKS)
    }
}

#[derive(Clone)]
struct Strand {
    origin: Vec3,
    launch: Vec3,
    link_length: f32,
    gust_gain: f32,
    spread_weights: [f32; MAX_SEGMENTS + 1],
    spread_acceleration: [Vec3; MAX_SEGMENTS + 1],
    chain: Chain,
}

struct CutProfile {
    center_x: f32,
    half_width: f32,
    low_y: f32,
    height: f32,
}

impl CutProfile {
    fn new(roots: &[Vec3]) -> Self {
        let first = roots.first().copied().unwrap_or(Vec3::ZERO);
        let (low, high) = roots.iter().fold((first, first), |(low, high), &root| {
            (low.min(root), high.max(root))
        });
        Self {
            center_x: (low.x + high.x) * 0.5,
            half_width: ((high.x - low.x) * 0.5).max(1e-4),
            low_y: low.y,
            height: (high.y - low.y).max(1e-4),
        }
    }

    fn retained_length(&self, root: Vec3) -> f32 {
        let side = (root.x - self.center_x).abs() / self.half_width;
        let height = (root.y - self.low_y) / self.height;
        let edge_trim = 0.20 * smoothstep(0.70, 1.0, side);
        let layers = smoothstep(0.41, 0.52, height)
            + smoothstep(0.60, 0.71, height)
            + smoothstep(0.79, 0.90, height);
        (1.0 - edge_trim - 0.06 * layers).max(0.60)
    }
}

#[derive(Clone, Default)]
struct DensityCell {
    sum: Vec3,
    guides: u32,
}

#[derive(Clone)]
enum Chain {
    Rope(Verlet),
    Spring(Spring),
    Rod(Rod),
}

impl Chain {
    fn new(motion: HairMotion, points: &[Vec3]) -> Self {
        match motion {
            HairMotion::Rope => {
                let points = points.try_into().unwrap();
                Self::Rope(Verlet {
                    points,
                    previous: points,
                })
            }
            HairMotion::Spring => Self::Spring(Spring::new(points.try_into().unwrap())),
            HairMotion::Rod => Self::Rod(Rod::new(points)),
        }
    }

    fn points(&self) -> &[Vec3] {
        match self {
            Self::Rope(chain) => &chain.points,
            Self::Spring(chain) => chain.points(),
            Self::Rod(chain) => chain.points(),
        }
    }

    fn step(
        &mut self,
        anchor: Vec3,
        length: f32,
        dt: f32,
        effects: RodEffects,
        project: impl FnMut(usize, Vec3) -> Vec3,
    ) {
        match self {
            Self::Rope(chain) => chain.step(anchor, length, dt, project),
            Self::Spring(chain) => chain.step(anchor, length, dt, project),
            Self::Rod(chain) => chain.step(anchor, length, dt, effects, project),
        }
    }
}

impl RopeGuides {
    pub(crate) fn new(roots: &[Vec3], tip_y: f32, pose: Quat, motion: HairMotion) -> Self {
        Self::with_extra_roots(roots, roots.len(), tip_y, pose, motion)
    }

    pub(crate) fn with_extra_roots(
        roots: &[Vec3],
        base_count: usize,
        tip_y: f32,
        pose: Quat,
        motion: HairMotion,
    ) -> Self {
        Self::spawn(
            roots,
            base_count,
            tip_y,
            GuidePose::preview(pose),
            motion,
            |pose, point| contact(point, pose.rotation, pose.rotation.conjugate()),
        )
    }

    #[allow(dead_code)] // Used by the animated-avatar library.
    pub(crate) fn for_head(roots: &[Vec3], base_count: usize, tip_y: f32, pose: GuidePose) -> Self {
        Self::spawn(
            roots,
            base_count,
            tip_y,
            pose,
            HairMotion::Rod,
            GuidePose::head_contact,
        )
    }

    pub(crate) fn for_preview_head(
        roots: &[Vec3],
        base_count: usize,
        tip_y: f32,
        pose: GuidePose,
    ) -> Self {
        Self::spawn(
            roots,
            base_count,
            tip_y,
            pose,
            HairMotion::Rod,
            GuidePose::preview_contact,
        )
    }

    fn spawn(
        roots: &[Vec3],
        base_count: usize,
        tip_y: f32,
        pose: GuidePose,
        motion: HairMotion,
        mut project: impl FnMut(GuidePose, Vec3) -> Vec3,
    ) -> Self {
        assert!(base_count <= roots.len() && (base_count > 0 || roots.is_empty()));
        let profile = CutProfile::new(&roots[..base_count]);
        let rest_guides = roots.iter().map(|&origin| {
            // Preserve the straight drop from the authored vertex under the band.
            let launch = downward_head_exit(origin, 0.026, CLEARANCE);
            let source_length = (launch.y - tip_y).max(0.12);
            let rest_length = match motion {
                HairMotion::Rod => source_length * profile.retained_length(origin),
                HairMotion::Rope | HairMotion::Spring => source_length,
            };
            (origin, launch, rest_length)
        });
        // Anchor the detail ramp to the authored cut so extra guides cannot move it.
        let longest_rod = if motion == HairMotion::Rod {
            rest_guides
                .clone()
                .take(base_count)
                .map(|(_, _, length)| length)
                .fold(0.0, f32::max)
        } else {
            0.0
        };
        let strands = rest_guides
            .map(|(origin, launch, rest_length)| {
                let segments = match motion {
                    HairMotion::Rod => rod_segments(rest_length, longest_rod),
                    HairMotion::Rope | HairMotion::Spring => POINTS - 1,
                };
                let split_tip = motion == HairMotion::Rod;
                let rest_units = (segments - usize::from(split_tip)) as f32;
                let rest_units_at = |index| {
                    if split_tip {
                        rod_rest_units(index, segments)
                    } else {
                        index as f32
                    }
                };
                let link_length = rest_length / rest_units;
                let anchor = pose.point_to_world(launch);
                let mut points = [anchor; MAX_SEGMENTS + 1];
                let points = &mut points[..=segments];
                for (index, point) in points.iter_mut().enumerate().skip(1) {
                    *point = project(
                        pose,
                        anchor - (link_length * rest_units_at(index)) * Vec3::Y,
                    );
                }
                Strand {
                    origin,
                    launch,
                    link_length,
                    gust_gain: 1.0,
                    spread_weights: std::array::from_fn(|index| {
                        spread_weight(
                            rest_units_at(index.min(segments)) / rest_units,
                            SPREAD_PEAK_PROGRESS,
                        )
                    }),
                    spread_acceleration: [Vec3::ZERO; MAX_SEGMENTS + 1],
                    chain: Chain::new(motion, points),
                }
            })
            .collect();
        let speed = if motion == HairMotion::Rod {
            ROD_SPEED
        } else {
            1.0
        };
        Self {
            strands,
            motion,
            pose,
            step_seconds: FRAME_SECONDS * speed / SUBSTEPS as f32,
            preview: PreviewSamples {
                elapsed: 0,
                last_pose: pose,
                previous_pose: pose,
                previous: Vec::new(),
            },
            wind_baseline: Vec3::ZERO,
            turn_wind: 0.0,
            gust_phase: 0.0,
            preview_seconds: 0.0,
            idle: IdleWiggle {
                quiet_pose: pose,
                quiet_seconds: 0.0,
                hold: 0.0,
                follower_sway: 1.0,
                saved_spread: Vec::new(),
            },
            lateral_spread_deltas: lateral_spread_deltas(motion),
            density: Default::default(),
        }
    }

    pub(crate) fn advance(&mut self, rotation: Quat, tuning: RodTuning) {
        self.advance_preview(GuidePose::preview(rotation), tuning, |pose, point| {
            contact(point, pose.rotation, pose.rotation.conjugate())
        });
    }

    pub(crate) fn advance_preview_head(&mut self, pose: GuidePose, tuning: RodTuning) {
        self.advance_preview(pose, tuning, GuidePose::preview_contact);
    }

    fn advance_preview(
        &mut self,
        pose: GuidePose,
        tuning: RodTuning,
        project: impl FnMut(GuidePose, Vec3) -> Vec3,
    ) {
        let wind = tuning.wind_target();
        self.preview_seconds += f64::from(FRAME_SECONDS);
        let (pose, frames) = if self.motion == HairMotion::Rod {
            self.update_idle_wiggle(pose, wind, false, FRAME_SECONDS);
            let Some(pose) = self.preview_step(pose) else {
                return;
            };
            (pose, PREVIEW_PHYSICS_FRAMES)
        } else {
            (pose, 1.0)
        };
        self.advance_frame(
            pose,
            wind,
            GUIDE_SPREAD_PERCENT,
            frames,
            wiggle_damping(self.preview_seconds),
            project,
        );
    }

    pub(crate) fn follower_sway(&self) -> f32 {
        self.idle.follower_sway
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn wind_at(&self, point: Vec3) -> Vec3 {
        let gust = self
            .wind_baseline
            .try_normalize()
            .map_or(1.0, |heading| gust_gain(self.gust_phase, point, heading));
        self.wind_baseline * gust + self.turn_airflow()
    }

    pub(crate) fn turn_airflow(&self) -> Vec3 {
        let rear = self.pose.body_rotation * Vec3::Z;
        self.turn_wind * (rear + TURN_WIND_LIFT * Vec3::Y)
    }

    #[allow(dead_code)] // Used by the live avatar through the library.
    pub(crate) fn advance_live(
        &mut self,
        pose: GuidePose,
        body_moving: bool,
        wind: Vec3,
        elapsed_seconds: f64,
        mut project: impl FnMut(Vec3) -> Vec3,
    ) {
        self.update_idle_wiggle(pose, wind, body_moving, 1.0 / f32::from(PHYSICS_HZ));
        self.advance_frame(
            pose,
            wind,
            GUIDE_SPREAD_PERCENT,
            PREVIEW_PHYSICS_FRAMES,
            wiggle_damping(elapsed_seconds),
            |pose, point| project(pose.head_contact(point)),
        );
    }

    fn update_idle_wiggle(&mut self, pose: GuidePose, wind: Vec3, body_moving: bool, seconds: f32) {
        let quiet = self.idle.quiet_pose;
        let turned = |from: Quat, to: Quat| {
            let delta = to * from.conjugate();
            Vec3::new(delta.x, delta.y, delta.z).length_squared() > IDLE_WAKE_SINE.powi(2)
        };
        let moved = body_moving
            || quiet.offset.distance_squared(pose.offset) > IDLE_POSITION_THRESHOLD.powi(2)
            || turned(quiet.rotation, pose.rotation)
            || turned(quiet.body_rotation, pose.body_rotation);
        let windy = wind != Vec3::ZERO
            || self.wind_baseline.length_squared() > IDLE_WIND_THRESHOLD.powi(2)
            || self.turn_wind > IDLE_WIND_THRESHOLD;
        if moved || windy {
            self.idle.quiet_pose = pose;
            self.idle.quiet_seconds = 0.0;
            self.idle.hold = 0.0;
            self.idle.saved_spread.clear();
        } else {
            self.idle.quiet_seconds =
                (self.idle.quiet_seconds + seconds).min(IDLE_SETTLE_SECONDS + IDLE_FADE_SECONDS);
            self.idle.hold = smoothstep(
                IDLE_SETTLE_SECONDS,
                IDLE_SETTLE_SECONDS + IDLE_FADE_SECONDS,
                self.idle.quiet_seconds,
            );
        }
        let target = 1.0 - self.idle.hold;
        let step = seconds / IDLE_FADE_SECONDS;
        let delta = target - self.idle.follower_sway;
        self.idle.follower_sway = if delta.abs() <= step {
            target
        } else {
            self.idle.follower_sway + delta.signum() * step
        };
    }

    fn preview_step(&mut self, pose: GuidePose) -> Option<GuidePose> {
        let last_pose = std::mem::replace(&mut self.preview.last_pose, pose);
        self.preview.elapsed += PREVIEW_FRAME_TICKS;
        if self.preview.elapsed < PREVIEW_PHYSICS_TICKS {
            return None;
        }

        self.preview
            .previous
            .resize(self.strands.len(), [Vec3::ZERO; MAX_SEGMENTS + 1]);
        self.preview.previous_pose = self.pose;
        for (previous, strand) in self.preview.previous.iter_mut().zip(&self.strands) {
            for (local, &point) in previous.iter_mut().zip(strand.chain.points()) {
                *local = self.pose.point_to_bind(point);
            }
        }

        // Sample at the physics tick, between the previous and current frames.
        self.preview.elapsed -= PREVIEW_PHYSICS_TICKS;
        Some(if self.preview.elapsed == 0 {
            pose
        } else {
            let fraction = 1.0 - f32::from(self.preview.elapsed) / f32::from(PREVIEW_FRAME_TICKS);
            last_pose.interpolate(pose, fraction)
        })
    }

    #[allow(dead_code)] // Used by the animated-avatar library.
    pub(crate) fn advance_head_frame<Project>(
        &mut self,
        pose: GuidePose,
        wind: Vec3,
        prepare_projection: impl FnOnce() -> Project,
    ) where
        Project: FnMut(Vec3) -> Vec3,
    {
        if let Some(pose) = self.preview_step(pose) {
            self.advance_head(pose, wind, PREVIEW_PHYSICS_FRAMES, prepare_projection());
        }
    }

    #[allow(dead_code)] // Used by the animated-avatar library.
    pub(crate) fn preview_pose(&self) -> GuidePose {
        self.preview.last_pose
    }

    #[allow(dead_code)] // Used by the animated-avatar library.
    pub(crate) fn advance_head(
        &mut self,
        pose: GuidePose,
        wind: Vec3,
        frames: f32,
        mut project: impl FnMut(Vec3) -> Vec3,
    ) {
        self.advance_frame(
            pose,
            wind,
            GUIDE_SPREAD_PERCENT,
            frames,
            0.0,
            |pose, point| project(pose.head_contact(point)),
        );
    }

    fn advance_frame(
        &mut self,
        next_pose: GuidePose,
        wind: Vec3,
        spread_width_percent: u8,
        frames: f32,
        wiggle_damping: f32,
        mut project: impl FnMut(GuidePose, Vec3) -> Vec3,
    ) {
        let rod_motion = self.motion == HairMotion::Rod;
        if rod_motion {
            let elapsed = FRAME_SECONDS * frames;
            self.update_wind(wind, elapsed);
            let strength =
                turn_wind_target(self.pose.body_rotation, next_pose.body_rotation, elapsed);
            let response = 1.0 - (-elapsed / TURN_WIND_RESPONSE_SECONDS).exp();
            self.turn_wind += (strength - self.turn_wind) * response;
        }
        let spread = rod_motion && spread_width_percent != 0;
        if spread {
            self.apply_spread(f32::from(spread_width_percent) / 100.0);
        }
        // Cover skipped preview frames with the same number of solver passes.
        let step_seconds = self.step_seconds * frames;
        for step in 1..=SUBSTEPS {
            let pose = self
                .pose
                .interpolate(next_pose, step as f32 / SUBSTEPS as f32);
            let spawn_direction = pose.direction_to_world(Vec3::NEG_Y);
            let fixation = HeadbandFixation::new(
                fixation_percent_for(spawn_direction) * (1.0 - pose.headband_release) / 100.0,
            );
            let rear = pose.body_rotation * Vec3::Z;
            let turn_wind = self.turn_wind * (rear + TURN_WIND_LIFT * Vec3::Y);
            let turn_flow = (self.turn_wind > 1.0e-4).then(|| TurnFlow {
                rear,
                side: Vec3::Y
                    .cross(rear)
                    .normalize_or(pose.body_rotation * Vec3::X),
                strength: (self.turn_wind / FULL_TURN_FLOW_ACCELERATION).min(1.0),
            });
            for strand in &mut self.strands {
                let anchor = pose.point_to_world(strand.launch);
                let effects = RodEffects {
                    tip_weight: TIP_WEIGHT,
                    fixation,
                    spawn_direction,
                    settle_damping: ROD_SETTLE_DAMPING,
                    wiggle_damping,
                    wind_acceleration: self.wind_baseline * strand.gust_gain + turn_wind,
                    turn_flow,
                    spread_acceleration: if spread {
                        strand.spread_acceleration
                    } else {
                        [Vec3::ZERO; MAX_SEGMENTS + 1]
                    },
                };
                strand.chain.step(
                    anchor,
                    strand.link_length,
                    step_seconds,
                    effects,
                    |_, point| project(pose, point),
                );
            }
        }
        self.pose = next_pose;
    }

    fn update_wind(&mut self, target: Vec3, elapsed: f32) {
        let blend = 1.0 - (-elapsed / WIND_RESPONSE_SECONDS).exp();
        self.wind_baseline = self.wind_baseline.lerp(target, blend);
        self.gust_phase = (self.gust_phase + TAU * GUST_HZ * elapsed).rem_euclid(TAU);
        let Some(heading) = self.wind_baseline.try_normalize() else {
            return;
        };
        // Sample a traveling wave in world space once per guide per frame.
        for strand in &mut self.strands {
            let point = sample_split_rod(strand.chain.points(), 0.65);
            strand.gust_gain = gust_gain(self.gust_phase, point, heading);
        }
    }

    fn apply_spread(&mut self, strength: f32) {
        let hold = self.idle.hold;
        if hold < 1.0 || self.idle.saved_spread.is_empty() {
            self.update_spread(strength);
        }
        if hold == 0.0 {
            return;
        }
        if self.idle.saved_spread.is_empty() {
            self.idle
                .saved_spread
                .extend(self.strands.iter().map(|strand| strand.spread_acceleration));
            return;
        }
        for (strand, saved) in self.strands.iter_mut().zip(&self.idle.saved_spread) {
            if hold == 1.0 {
                strand.spread_acceleration = *saved;
            } else {
                for (acceleration, held) in strand.spread_acceleration.iter_mut().zip(saved) {
                    *acceleration = acceleration.lerp(*held, hold);
                }
            }
        }
    }

    fn update_spread(&mut self, strength: f32) {
        let split_tip = self.motion == HairMotion::Rod;
        let lateral = self.pose.body_rotation * Vec3::X;
        let sample_guide = |points: &[Vec3], progress| {
            if split_tip {
                sample_split_rod(points, progress)
            } else {
                sample_along(points, progress)
            }
        };
        // One sample per guide at each arc-length station keeps the density
        // estimate independent of how many simulated links a guide needs.
        for (index, grid) in self.density.iter_mut().enumerate() {
            grid.clear();
            let progress = (index + 1) as f32 / SPREAD_STATIONS as f32;
            for strand in &self.strands {
                let point = sample_guide(strand.chain.points(), progress);
                let cell = grid.entry(density_cell(point)).or_default();
                cell.sum += point;
                cell.guides += 1;
            }
        }
        // All rods see the same positions from the start of the frame.
        for strand in &mut self.strands {
            let points = strand.chain.points();
            let mut stations = [Vec3::ZERO; SPREAD_STATIONS + 1];
            for (index, (grid, acceleration)) in
                self.density.iter().zip(&mut stations[1..]).enumerate()
            {
                let progress = (index + 1) as f32 / SPREAD_STATIONS as f32;
                *acceleration = density_pressure(grid, sample_guide(points, progress)) * strength;
            }
            let segments = points.len() - 1;
            for (index, acceleration) in strand.spread_acceleration[1..=segments]
                .iter_mut()
                .enumerate()
            {
                let progress = if split_tip {
                    rod_rest_units(index + 1, segments) / (segments - 1) as f32
                } else {
                    (index + 1) as f32 / segments as f32
                };
                let pressure = sample_along(&stations, progress);
                let sideways =
                    pressure.dot(lateral) * self.lateral_spread_deltas[segments][index + 1];
                *acceleration = pressure * strand.spread_weights[index + 1] + lateral * sideways;
            }
        }
    }

    pub(crate) fn for_each_curve(&self, mut emit: impl FnMut(usize, &mut [Vec3])) {
        for (index, strand) in self.strands.iter().enumerate() {
            let points = strand.chain.points();
            let mut local = [strand.origin; MAX_SEGMENTS + 2];
            let local = &mut local[..=points.len()];
            for (point, &world) in local[1..].iter_mut().zip(points) {
                *point = self.pose.point_to_bind(world);
            }
            emit(index, local);
        }
    }

    pub(crate) fn for_each_preview_curve(&self, mut emit: impl FnMut(usize, &mut [Vec3])) {
        let blend = self.preview.blend();
        self.for_each_curve(|index, points| {
            if let Some(previous) = self.preview.previous.get(index) {
                // Both samples are in bind space, so the current avatar pose
                // keeps the interpolated hair attached to the moving scalp.
                for (point, &start) in points[1..].iter_mut().zip(previous) {
                    *point = start.lerp(*point, blend);
                }
            }
            emit(index, points);
        });
    }

    pub(crate) fn for_each_stabilized_preview_curve(
        &self,
        mut emit: impl FnMut(usize, &mut [Vec3]),
    ) {
        let blend = self.preview.blend();
        let display = self.preview.last_pose;
        let previous = self.preview.previous_pose.into_display_bind(display);
        let latest = self.pose.into_display_bind(display);
        self.for_each_curve(|index, points| {
            blend_released_links(
                &mut points[1..],
                self.preview
                    .previous
                    .get(index)
                    .map(|points| (&points[..], previous)),
                latest,
                blend,
            );
            emit(index, points);
        });
    }

    pub(crate) fn for_each_line(&self, mut emit: impl FnMut(Vec3, Vec3, f32)) -> usize {
        let mut line_count = 0;
        self.for_each_preview_curve(|index, points| {
            let highlight = (index % 7) as f32 / 6.0;
            for pair in points.windows(2) {
                emit(pair[0], pair[1], highlight);
            }
            line_count += points.len() - 1;
        });
        line_count
    }

    pub(crate) fn len(&self) -> usize {
        self.strands.len()
    }

    /// Bind-space launch height and total rest length of the named guide.
    pub(crate) fn rest_shape(&self, index: usize) -> [f32; 2] {
        let strand = &self.strands[index];
        let rest_units =
            strand.chain.points().len() - 1 - usize::from(self.motion == HairMotion::Rod);
        [strand.launch.y, strand.link_length * rest_units as f32]
    }
}

/// Interpolate sample positions in world space expressed in the display head's
/// bind coordinates. Keep the launch attached and ease out over three links.
pub(crate) fn blend_released_links(
    links: &mut [Vec3],
    previous: Option<(&[Vec3], Affine3A)>,
    latest_to_display: Affine3A,
    blend: f32,
) {
    for (index, link) in links.iter_mut().enumerate().skip(1) {
        let latest = latest_to_display.transform_point3(*link);
        let (attached, released) = previous.map_or((*link, latest), |(points, to_display)| {
            let start = points[index];
            (
                start.lerp(*link, blend),
                to_display.transform_point3(start).lerp(latest, blend),
            )
        });
        *link = attached.lerp(released, smoothstep(0.0, 3.0, index as f32));
    }
}

fn wiggle_damping(elapsed_seconds: f64) -> f32 {
    let level = (elapsed_seconds / WIGGLE_DAMPING_SECONDS) as usize % WIGGLE_DAMPING_LEVELS.len();
    WIGGLE_DAMPING_LEVELS[level]
}

fn turn_wind_target(previous: Quat, next: Quat, elapsed: f32) -> f32 {
    let delta = next * previous.conjugate();
    let sine = Vec3::new(delta.x, delta.y, delta.z).length();
    // The absolute half-angle cosine makes q and -q the same orientation
    // and measures the shorter turn across the animation's wrap.
    let speed = 2.0 * sine.atan2(delta.w.abs()) / elapsed;
    ((speed - TURN_WIND_DEADBAND) * TURN_WIND_GAIN).clamp(0.0, MAX_TURN_WIND)
}

fn gust_gain(phase: f32, point: Vec3, heading: Vec3) -> f32 {
    let local_phase = phase - point.dot(heading) * (TAU / GUST_WAVELENGTH);
    let pulse = 0.5 + 0.5 * local_phase.sin();
    1.0 + GUST_GAIN * pulse * pulse
}

fn spread_weight(progress: f32, peak: f32) -> f32 {
    let distance_from_peak = 1.0 - (progress / peak).min(1.0);
    1.0 - (1.0 + 9.0 * distance_from_peak).log10()
}

fn lateral_spread_deltas(motion: HairMotion) -> [[f32; MAX_SEGMENTS + 1]; MAX_SEGMENTS + 1] {
    let mut profiles = [[0.0; MAX_SEGMENTS + 1]; MAX_SEGMENTS + 1];
    if motion == HairMotion::Rod {
        // Rods with the same segment count share their rest-space profile.
        for (segments, deltas) in profiles.iter_mut().enumerate().skip(2) {
            let length = rod_rest_units(segments, segments);
            for (index, delta) in deltas[..=segments].iter_mut().enumerate() {
                let progress = rod_rest_units(index, segments) / length;
                *delta = spread_weight(progress, LATERAL_SPREAD_PEAK_PROGRESS)
                    - spread_weight(progress, SPREAD_PEAK_PROGRESS);
            }
        }
    }
    profiles
}

fn smoothstep(low: f32, high: f32, value: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sample_along(points: &[Vec3], progress: f32) -> Vec3 {
    sample_at_link(points, progress * (points.len() - 1) as f32)
}

pub(crate) fn sample_split_rod(points: &[Vec3], progress: f32) -> Vec3 {
    let segments = points.len() - 1;
    let rest_position = progress * (segments - 1) as f32;
    let tip_start = (segments - 2) as f32;
    let tip_progress = rest_position - tip_start;
    let position = if tip_progress <= 0.0 {
        rest_position
    } else if tip_progress <= TIP_LINK_FRACTION {
        tip_start + tip_progress / TIP_LINK_FRACTION
    } else {
        tip_start + 1.0 + (tip_progress - TIP_LINK_FRACTION) / (1.0 - TIP_LINK_FRACTION)
    };
    sample_at_link(points, position)
}

fn sample_at_link(points: &[Vec3], position: f32) -> Vec3 {
    let last = points.len() - 1;
    let from = (position as usize).min(last);
    points[from].lerp(points[(from + 1).min(last)], position - from as f32)
}

fn density_cell(point: Vec3) -> IVec3 {
    (point / SPREAD_RADIUS).floor().as_ivec3()
}

fn density_pressure(grid: &HashMap<IVec3, DensityCell>, point: Vec3) -> Vec3 {
    let own_cell = density_cell(point);
    let mut pressure = Vec3::ZERO;
    for z in -1..=1 {
        for y in -1..=1 {
            for x in -1..=1 {
                let key = own_cell + IVec3::new(x, y, z);
                let Some(cell) = grid.get(&key) else {
                    continue;
                };
                let mut count = cell.guides;
                let mut sum = cell.sum;
                if key == own_cell {
                    count -= 1;
                    sum -= point;
                }
                if count > 0 {
                    let offset = (point - sum / count as f32) / SPREAD_RADIUS;
                    let falloff = (1.0 - offset.length_squared()).max(0.0);
                    pressure += offset * (count as f32 * falloff * falloff);
                }
            }
        }
    }
    (pressure / SPREAD_NEIGHBOR_SCALE).clamp_length_max(1.0) * MAX_SPREAD_ACCELERATION
}

fn rod_segments(rest_length: f32, longest_rod: f32) -> usize {
    let base = rest_length / REFERENCE_LENGTH * REFERENCE_SEGMENTS;
    let detail_start = (longest_rod * HIGH_DETAIL_START).max(0.5 * REFERENCE_LENGTH);
    let cap = MAX_SEGMENTS - 1;
    let segments = if longest_rod > detail_start && rest_length > detail_start {
        let blend = ((rest_length - detail_start) / (longest_rod - detail_start)).min(1.0);
        base + (cap as f32 - base).max(0.0) * blend
    } else {
        base
    };
    (segments.round() as usize).clamp(4, cap) + 1
}

pub(crate) fn rod_rest_units(index: usize, segments: usize) -> f32 {
    // The last two simulated links share the rest length of one regular link.
    if index == segments {
        (segments - 1) as f32
    } else if index == segments - 1 {
        (segments - 2) as f32 + TIP_LINK_FRACTION
    } else {
        index as f32
    }
}

fn contact(point: Vec3, world_to_avatar: Quat, avatar_to_world: Quat) -> Vec3 {
    let local = preview_hair_contact(rotate_about_head(point, world_to_avatar));
    rotate_about_head(local, avatar_to_world)
}

#[derive(Clone)]
struct Verlet {
    points: [Vec3; POINTS],
    previous: [Vec3; POINTS],
}

impl Verlet {
    fn step(
        &mut self,
        anchor: Vec3,
        length: f32,
        dt: f32,
        mut project: impl FnMut(usize, Vec3) -> Vec3,
    ) {
        self.points[0] = anchor;
        for (point, previous) in self.points[1..].iter_mut().zip(&mut self.previous[1..]) {
            let motion = (*point - *previous).clamp_length_max(4.5 * dt);
            *previous = *point;
            *point += 0.978 * motion + GRAVITY * dt * dt;
        }
        for _ in 0..5 {
            for index in 1..POINTS {
                let offset = self.points[index] - self.points[index - 1];
                let direction = offset.try_normalize().unwrap_or(Vec3::NEG_Y);
                let correction = offset - length * direction;
                if index == 1 {
                    self.points[index] -= correction;
                } else {
                    self.points[index - 1] += 0.5 * correction;
                    self.points[index] -= 0.5 * correction;
                }
            }
            for (index, point) in self.points.iter_mut().enumerate().skip(1) {
                let projected = project(index, *point);
                self.previous[index] += projected - *point;
                *point = projected;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_head_turn_between_solves_keeps_the_scalp_attached_and_the_tip_in_world_space() {
        let root = Vec3::new(0.0, 1.45, 0.11);
        let still = GuidePose::preview(Quat::IDENTITY);
        let mut guides = RopeGuides::for_preview_head(&[root], 1, 0.74, still);
        let mut original_tip = Vec3::ZERO;
        guides.for_each_preview_curve(|_, points| original_tip = *points.last().unwrap());

        let turned = GuidePose::from_head(Mat4::from_quat(Quat::from_rotation_z(0.2)))
            .with_body_rotation(Quat::IDENTITY);
        guides.advance_preview_head(turned, RodTuning::default());
        assert!(guides.preview.elapsed < PREVIEW_PHYSICS_TICKS);
        guides.for_each_stabilized_preview_curve(|_, points| {
            assert_eq!(points[0], root);
            let expected_launch = turned.point_to_world(guides.strands[0].launch);
            assert!(turned.point_to_world(points[1]).distance(expected_launch) < 1e-5);
            let tip = turned.point_to_world(*points.last().unwrap());
            assert!(tip.distance(original_tip) < 1e-5);
        });
        guides.for_each_preview_curve(|_, points| {
            let tip = turned.point_to_world(*points.last().unwrap());
            assert!(tip.distance(original_tip) > 0.1);
        });
    }

    #[test]
    fn fixation_eases_between_upright_and_inverted_pose_caps() {
        assert_eq!(fixation_percent_for(Vec3::NEG_Y), 50.0);
        assert_eq!(fixation_percent_for(Vec3::X), 25.0);
        assert_eq!(fixation_percent_for(Vec3::Y), 0.0);
        let mut previous = 50.0;
        for angle in 1..=180 {
            let spawn = Quat::from_rotation_z((angle as f32).to_radians()) * Vec3::NEG_Y;
            let fixation = fixation_percent_for(spawn);
            assert!((0.0..=50.0).contains(&fixation));
            assert!(fixation <= previous && previous - fixation < 0.7);
            previous = fixation;
        }
    }

    #[test]
    fn wind_headings_are_horizontal_and_converge_in_world_space_as_the_avatar_turns() {
        assert_eq!(RodTuning::default().wind_target(), Vec3::ZERO);
        assert_eq!(
            WIND_HEADINGS[RodTuning::default().wind_heading as usize].1,
            "+X/+Z"
        );
        for (index, (heading, _)) in WIND_HEADINGS.iter().enumerate() {
            let tuning = RodTuning {
                wind_strength_percent: 100,
                wind_heading: index as u8,
                ..RodTuning::default()
            };
            let wind = tuning.wind_target();
            assert_eq!(wind.y, 0.0);
            assert!(wind.dot(*heading) > MAX_WIND_ACCELERATION - 1e-5);
            assert!((wind.length() - MAX_WIND_ACCELERATION).abs() < 1e-5);
        }
        let tuning = RodTuning {
            wind_strength_percent: 100,
            ..RodTuning::default()
        };
        let roots = [crate::hair_roots::reference_roots()[45]];
        let mut guides = RopeGuides::new(&roots, 0.74, Quat::IDENTITY, HairMotion::Rod);
        let mut minimum_gain = f32::INFINITY;
        let mut maximum_gain: f32 = 0.0;
        for frame in 0..330 {
            let pose = Quat::from_rotation_z(frame as f32 * 0.04);
            guides.advance(pose, tuning);
            let gain = guides.strands[0].gust_gain;
            minimum_gain = minimum_gain.min(gain);
            maximum_gain = maximum_gain.max(gain);
        }
        assert!(guides.wind_baseline.distance(tuning.wind_target()) < 0.01);
        assert!(minimum_gain < 1.01);
        assert!(maximum_gain > 1.65);
        for _ in 0..180 {
            guides.advance(Quat::IDENTITY, RodTuning::default());
        }
        assert!((guides.wind_baseline * guides.strands[0].gust_gain).length() < 0.01);
    }

    #[test]
    fn gust_crest_travels_along_the_heading_and_leaves_the_baseline() {
        let crest_phase = std::f32::consts::FRAC_PI_2;
        let downstream = Vec3::X * (GUST_WAVELENGTH / 2.0);
        for (point, phase, expected) in [
            (Vec3::ZERO, crest_phase, 1.0 + GUST_GAIN),
            (downstream, crest_phase, 1.0),
            (downstream, crest_phase + TAU / 2.0, 1.0 + GUST_GAIN),
        ] {
            assert!((gust_gain(phase, point, Vec3::X) - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn turn_wind_uses_the_shortest_rotation_at_either_spin_direction() {
        let start = Quat::from_rotation_y(179.0_f32.to_radians());
        let end = Quat::from_rotation_y(-179.0_f32.to_radians());
        let elapsed = 0.1;
        let expected = (2.0_f32.to_radians() / elapsed - TURN_WIND_DEADBAND) * TURN_WIND_GAIN;
        for (before, after) in [(start, end), (end, start), (start, -end)] {
            assert!((turn_wind_target(before, after, elapsed) - expected).abs() < 1e-5);
        }
        assert_eq!(turn_wind_target(start, start, elapsed), 0.0);
        assert_eq!(
            turn_wind_target(Quat::IDENTITY, Quat::from_rotation_z(1.0), elapsed),
            MAX_TURN_WIND
        );
    }

    #[test]
    fn body_turn_lifts_hair_behind_the_avatar_without_fanning_it_sideways() {
        let root = Vec3::new(0.075, 1.47, 0.142);
        let still = GuidePose::from_head(Mat4::IDENTITY);
        let mut turning = RopeGuides::for_head(&[root], 1, 0.74, still);
        let mut resting = turning.clone();
        let mut pose = still;
        for sample in 1..=16 {
            pose = still.with_body_rotation(Quat::from_rotation_z(0.1 * sample as f32));
            turning.advance_head(pose, Vec3::ZERO, PREVIEW_PHYSICS_FRAMES, |point| point);
            resting.advance_head(still, Vec3::ZERO, PREVIEW_PHYSICS_FRAMES, |point| point);
        }
        let moved = turning.strands[0].chain.points();
        let idle = resting.strands[0].chain.points();
        assert_eq!(moved[0], idle[0]);
        assert!(moved.iter().all(|point| point.is_finite()));
        assert!((moved.last().unwrap().x - idle.last().unwrap().x).abs() < 1e-5);
        assert!(moved.last().unwrap().z > idle.last().unwrap().z + 0.01);
        assert!(moved.last().unwrap().y > idle.last().unwrap().y);
        for _ in 0..8 {
            turning.advance_head(pose, Vec3::ZERO, PREVIEW_PHYSICS_FRAMES, |point| point);
        }
        assert!(turning.turn_wind < 0.01);
    }

    #[test]
    fn steady_upright_spins_stream_behind_the_scalp_in_both_directions() {
        let (roots, base) = crate::hair_roots::back_hair_roots(true).unwrap();
        for sign in [-1.0, 1.0] {
            let mut hair =
                RopeGuides::with_extra_roots(&roots, base, 0.74, Quat::IDENTITY, HairMotion::Rod);
            let mut total = [0.0_f32; 4];
            let mut count = 0;
            for frame in 1..=234 {
                let angle = sign * 112.5_f32.to_radians() * FRAME_SECONDS * frame as f32;
                hair.advance(Quat::from_rotation_y(-angle), RodTuning::default());
                if frame > 90 && frame % 4 == 0 {
                    hair.for_each_preview_curve(|_, points| {
                        let near = points[3] - points[1];
                        let tip = points.last().unwrap() - points[1];
                        for (sum, value) in
                            total
                                .iter_mut()
                                .zip([near.z, near.x.abs(), tip.z, tip.x.abs()])
                        {
                            *sum += value;
                        }
                        count += 1;
                    });
                }
            }
            let [near_rear, near_side, tip_rear, tip_side] = total.map(|sum| sum / count as f32);
            assert!(
                near_rear > 0.045 && near_rear > 2.0 * near_side,
                "start of {sign} spin: rear={near_rear}, side={near_side}"
            );
            assert!(
                tip_rear > 0.15 && tip_rear > 1.5 * tip_side,
                "tips during {sign} spin: rear={tip_rear}, side={tip_side}"
            );
        }
    }

    #[test]
    fn all_three_models_keep_the_exact_root_during_turns() {
        let roots = crate::hair_roots::reference_roots();
        let roots = [roots[0], roots[45], roots[100]];
        let modes = [HairMotion::Rope, HairMotion::Spring, HairMotion::Rod];
        for motion in modes {
            let mut guides = RopeGuides::new(&roots, 0.74, Quat::IDENTITY, motion);
            for frame in 0..30 {
                let phase = frame as f32 * 0.07;
                let pose = Quat::from_rotation_x(0.9 * phase.sin()) * Quat::from_rotation_z(phase);
                guides.advance(pose, RodTuning::default());
                let mut remaining = 0;
                let mut strands = guides.strands.iter();
                let count = guides.for_each_line(|from, to, _| {
                    if remaining == 0 {
                        let strand = strands.next().unwrap();
                        assert_eq!(from, strand.origin);
                        assert!((to.x - from.x).abs() < 1e-6 && (to.z - from.z).abs() < 1e-6);
                        assert!(to.y < from.y);
                        remaining = strand.chain.points().len();
                    }
                    assert!(from.is_finite() && to.is_finite());
                    assert!(from.distance(to) < 0.25);
                    remaining -= 1;
                });
                assert_eq!(remaining, 0);
                assert!(strands.next().is_none());
                assert_eq!(
                    count,
                    guides
                        .strands
                        .iter()
                        .map(|s| s.chain.points().len())
                        .sum::<usize>()
                );
            }
        }
    }

    #[test]
    fn automatic_wiggle_damping_visits_every_setting_and_wraps() {
        for (level, amount) in WIGGLE_DAMPING_LEVELS.into_iter().enumerate() {
            let start = level as f64 * WIGGLE_DAMPING_SECONDS;
            assert_eq!(wiggle_damping(start), amount);
            assert_eq!(wiggle_damping(start + WIGGLE_DAMPING_SECONDS - 0.1), amount);
        }
        assert_eq!(wiggle_damping(35.0), WIGGLE_DAMPING_LEVELS[0]);
    }

    #[test]
    fn idle_wiggle_holds_spread_and_releases_on_motion_or_wind() {
        let root = Vec3::new(0.0, 1.45, -0.5);
        let roots = [root, root + 0.045 * Vec3::X];
        let mut guides = RopeGuides::new(&roots, 0.74, Quat::IDENTITY, HairMotion::Rod);
        let quiet = RodTuning::default();
        for _ in 0..90 {
            guides.advance(Quat::IDENTITY, quiet);
        }
        assert_eq!(guides.idle.hold, 1.0);
        assert_eq!(guides.follower_sway(), 0.0);
        let held = guides.idle.saved_spread.clone();
        assert_eq!(held.len(), roots.len());
        for _ in 0..45 {
            guides.advance(Quat::IDENTITY, quiet);
        }
        assert_eq!(guides.idle.saved_spread, held);
        for (strand, held) in guides.strands.iter().zip(&held) {
            assert_eq!(strand.spread_acceleration, *held);
        }

        let windy = RodTuning {
            wind_strength_percent: 30,
            ..quiet
        };
        let mut moving = guides.clone();
        for _ in 0..5 {
            guides.advance(Quat::IDENTITY, windy);
            moving.advance(Quat::from_rotation_y(0.03), quiet);
        }
        for awake in [&guides, &moving] {
            assert_eq!(awake.idle.hold, 0.0);
            assert!(awake.idle.saved_spread.is_empty());
            assert!(awake.follower_sway() > 0.0);
        }
    }

    #[test]
    fn ten_hz_solves_ten_times_and_interpolates_on_the_other_frames() {
        let root = crate::hair_roots::reference_roots()[45];
        let mut guides = RopeGuides::new(&[root], 0.74, Quat::IDENTITY, HairMotion::Rod);
        let tuning = RodTuning {
            wind_strength_percent: 100,
            ..RodTuning::default()
        };
        let tip = |guides: &RopeGuides| {
            let mut tip = Vec3::ZERO;
            guides.for_each_preview_curve(|_, points| {
                assert_eq!(points[0], root);
                assert!(points.iter().all(|point| point.is_finite()));
                tip = *points.last().unwrap();
            });
            tip
        };
        let mut last_tip = tip(&guides);
        let mut solved = Vec::new();
        let mut interpolated = 0;
        for frame in 1..=45 {
            let phase = guides.gust_phase;
            let angle = 0.8 * (frame as f32 * 0.09).sin();
            guides.advance(Quat::from_rotation_z(angle), tuning);
            let current_tip = tip(&guides);
            if guides.gust_phase != phase {
                solved.push(frame);
            } else if last_tip.distance(current_tip) > 1e-5 {
                interpolated += 1;
            }
            last_tip = current_tip;
        }
        assert_eq!(solved, [5, 9, 14, 18, 23, 27, 32, 36, 41, 45]);
        // The startup frames hold still until there are two samples to blend.
        assert_eq!(interpolated, 31);
        assert!((guides.gust_phase - TAU * GUST_HZ).abs() < 1e-6);
    }

    #[test]
    fn rod_segments_scale_with_free_length_and_keep_the_caps() {
        for (length, segments) in [
            (0.14, 4),
            (0.34, 4),
            (0.48, 6),
            (0.56, 7),
            (0.58, 8),
            (0.60, 10),
            (0.62, 11),
            (0.64, 12),
            (0.65, 12),
        ] {
            assert_eq!(rod_segments(length, 0.64), segments + 1);
        }
        assert_eq!(rod_segments(0.22, 0.22), 5);
    }

    #[test]
    fn splitting_the_tip_adds_a_joint_at_two_thirds_without_changing_the_span() {
        let root = Vec3::new(0.0, 1.45, -0.5);
        let launch = downward_head_exit(root, 0.026, CLEARANCE);
        let guides = RopeGuides::new(
            &[root],
            launch.y - REFERENCE_LENGTH,
            Quat::IDENTITY,
            HairMotion::Rod,
        );
        let strand = &guides.strands[0];
        let points = strand.chain.points();
        let [start, split, tip] = points[points.len() - 3..] else {
            unreachable!();
        };
        assert_eq!(points.len(), MAX_SEGMENTS + 1);
        assert!((points[0].distance(tip) - REFERENCE_LENGTH).abs() < 1e-6);
        assert!((start.distance(split) - strand.link_length * TIP_LINK_FRACTION).abs() < 1e-6);
        assert!((split.distance(tip) - strand.link_length / 3.0).abs() < 1e-6);
        for progress in [0.0, 0.25, 0.65, 0.9, 0.99, 1.0] {
            let expected = launch - REFERENCE_LENGTH * progress * Vec3::Y;
            assert!(sample_split_rod(points, progress).distance(expected) < 1e-6);
        }
    }

    #[test]
    fn full_guide_budget_keeps_the_authored_cut_and_anchor_order() {
        let roots: [Vec3; 15] =
            std::array::from_fn(|index| Vec3::new(0.006 * index as f32, 1.45, -0.5));
        let authored = &roots[..10];
        let base = RopeGuides::new(authored, 0.74, Quat::IDENTITY, HairMotion::Rod);
        let mut guides = RopeGuides::with_extra_roots(
            &roots,
            authored.len(),
            0.74,
            Quat::IDENTITY,
            HairMotion::Rod,
        );
        assert_eq!(guides.len(), roots.len());
        for (strand, base) in guides.strands.iter().zip(&base.strands) {
            assert_eq!(strand.link_length, base.link_length);
            assert_eq!(strand.chain.points(), base.chain.points());
        }
        let pose = Quat::from_rotation_z(0.40);
        for _ in 0..20 {
            guides.advance(pose, RodTuning::default());
        }
        assert_eq!(guides.len(), roots.len());
        guides.for_each_curve(|index, points| {
            assert_eq!(points[0], roots[index]);
            assert!(points.iter().all(|point| point.is_finite()));
        });
    }

    #[test]
    fn cut_shortens_the_outer_edges_and_the_higher_anchor_layers() {
        let point = |x, y| Vec3::new(x, y, -0.2);
        let profile = CutProfile::new(&[point(-1.0, 0.0), point(1.0, 1.0)]);
        assert_eq!(profile.retained_length(point(0.0, 0.10)), 1.0);
        assert_eq!(profile.retained_length(point(-0.70, 0.10)), 1.0);
        assert_eq!(profile.retained_length(point(1.0, 0.10)), 0.80);
        assert!((profile.retained_length(point(0.85, 0.10)) - 0.90).abs() < 1e-6);
        for (y, retained) in [(0.55, 0.94), (0.75, 0.88), (0.95, 0.82)] {
            assert!((profile.retained_length(point(0.0, y)) - retained).abs() < 1e-6);
        }
        assert!((profile.retained_length(point(-1.0, 1.0)) - 0.62).abs() < 1e-6);
    }

    #[test]
    fn density_spread_counts_nearby_guides_and_ignores_distant_ones() {
        let root = Vec3::new(0.0, 1.45, -0.5);
        let near = root + 0.05 * Vec3::X;
        let far = root + 0.33 * Vec3::X;
        let pressure = |roots: &[Vec3], strength: f32| {
            // Use the untrimmed geometry to isolate the effect of local guide count.
            let mut guides = RopeGuides::new(roots, 0.74, Quat::IDENTITY, HairMotion::Spring);
            guides.update_spread(strength);
            let strand = &guides.strands[0];
            strand.spread_acceleration[strand.chain.points().len() - 1]
        };
        let alone = pressure(&[root, far], 1.0);
        let pair = pressure(&[root, near], 1.0);
        let crowded = pressure(
            &[root, near, near + 0.01 * Vec3::Z, near - 0.01 * Vec3::Z],
            1.0,
        );
        assert_eq!(alone, Vec3::ZERO);
        assert!(pair.x < -0.1);
        assert!(crowded.x < 2.0 * pair.x);
        assert_eq!(pressure(&[root, near, far], 1.0), pair);
        for strength in [1.1, 1.2, 1.3] {
            assert!(pressure(&[root, near], strength).abs_diff_eq(pair * strength, 1e-6));
        }
    }

    #[test]
    fn density_spread_weights_reach_their_peak_earlier_sideways() {
        let base_weight = |progress| spread_weight(progress, SPREAD_PEAK_PROGRESS);
        assert_eq!(base_weight(0.0), 0.0);
        assert_eq!(base_weight(0.9), 1.0);
        assert_eq!(base_weight(1.0), 1.0);
        assert!(base_weight(0.25) < 0.2);
        assert!(base_weight(0.5) < 0.4);
        assert!(base_weight(0.8) > 0.65);
        assert_eq!(spread_weight(0.65, LATERAL_SPREAD_PEAK_PROGRESS), 1.0);

        let root = Vec3::new(0.0, 1.45, -0.5);
        let roots = [root, root + 0.05 * Vec3::X];
        for length in [0.34, 0.68, 1.02] {
            let launch = downward_head_exit(root, 0.026, CLEARANCE);
            let mut guides =
                RopeGuides::new(&roots, launch.y - length, Quat::IDENTITY, HairMotion::Rod);
            let lateral = guides.lateral_spread_deltas;
            guides.lateral_spread_deltas.fill([0.0; MAX_SEGMENTS + 1]);
            guides.update_spread(1.0);
            let strand = &guides.strands[0];
            let tip = strand.chain.points().len() - 1;
            let force = |index: usize| strand.spread_acceleration[index].length();
            assert!(force(tip / 2) > 0.0 && force(tip / 2) < 0.4 * force(tip));
            // The added knot lies within the final tenth, even on short rods.
            assert!((force(tip) - force(tip - 1)).abs() < 1e-5);

            let middle = tip / 2;
            let mid_force = force(middle);
            let tip_force = force(tip);
            guides.lateral_spread_deltas = lateral;
            guides.update_spread(1.0);
            let acceleration = &guides.strands[0].spread_acceleration;
            assert!(acceleration[middle].length() > mid_force);
            assert_eq!(acceleration[tip].length(), tip_force);
        }
    }

    #[test]
    fn higher_spread_adds_only_avatar_local_x_acceleration() {
        let root = Vec3::new(0.0, 1.45, -0.5);
        let roots = [root, root + Vec3::new(0.045, 0.0, 0.025)];
        let avatar_to_world = Quat::from_rotation_y(0.9);
        let mut guides =
            RopeGuides::new(&roots, 0.74, avatar_to_world.conjugate(), HairMotion::Rod);
        let middle = guides.strands[0].chain.points().len() / 2;
        let mut baseline = guides.clone();
        baseline.lateral_spread_deltas.fill([0.0; MAX_SEGMENTS + 1]);
        baseline.update_spread(1.0);
        let base = baseline.strands[0].spread_acceleration[middle];
        assert!(base.z.abs() > 0.01);
        guides.update_spread(1.0);
        let extra =
            avatar_to_world.conjugate() * (guides.strands[0].spread_acceleration[middle] - base);
        assert!(extra.x.abs() > 0.01);
        assert!(extra.y.abs() < 1.0e-6 && extra.z.abs() < 1.0e-6);
    }

    #[test]
    fn density_spread_widens_the_avatar_guides() {
        let roots = crate::hair_roots::reference_roots();
        let settle = |spread| {
            let mut guides = RopeGuides::new(&roots, 0.74, Quat::IDENTITY, HairMotion::Rod);
            for _ in 0..20 {
                guides.advance_frame(
                    GuidePose::preview(Quat::IDENTITY),
                    Vec3::ZERO,
                    spread,
                    PREVIEW_PHYSICS_FRAMES,
                    0.0,
                    |_, point| contact(point, Quat::IDENTITY, Quat::IDENTITY),
                );
            }
            guides
        };
        let base = settle(0);
        let spread = settle(GUIDE_SPREAD_PERCENT);
        let tip_width = |guides: &RopeGuides| {
            let (min, max) = guides
                .strands
                .iter()
                .map(|strand| strand.chain.points().last().unwrap().x)
                .fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), x| {
                    (min.min(x), max.max(x))
                });
            max - min
        };
        assert!(tip_width(&spread) > tip_width(&base) + 0.02);
        assert_eq!(
            base.for_each_line(|_, _, _| {}),
            spread.for_each_line(|_, _, _| {})
        );
    }
}
