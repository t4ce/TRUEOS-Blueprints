use std::f32::consts::PI;

use glam::{
    Mat3, Mat4, Vec3,
    camera::rh::{
        proj::directx::{orthographic, perspective},
        view::look_at_mat4,
    },
};
#[cfg(target_os = "trueos")]
use trueos::vgpu::RetainedCamera;

pub(super) const BASE_YAW: f32 = 36.0_f32.to_radians();
pub(super) const ARC_LIMIT: f32 = 8.0_f32.to_radians();
pub(super) const CAMERA_PITCH: f32 = 12.0_f32.to_radians();
const PORTRAIT_PITCH: f32 = -15.0_f32.to_radians();
const PORTRAIT_HALF_SPAN: [f32; 2] = [0.48, 0.45];
const FACE_HALF_SPAN: [f32; 2] = [0.12, 0.135];
const FACE_CENTER: Vec3 = Vec3::new(0.0, 1.393, -0.055);
const PRESET_GLIDE_NS: u64 = 900_000_000;
const FOCUS_TRACK_SECONDS: f32 = 0.12;
const REFERENCE_DISTANCE: f32 = 3.4;
const FRAME_INSET_PIXELS: f32 = 4.0;
const NEAR: f32 = 0.05;
const FAR: f32 = 16.0;
const MIN_PERSPECTIVE_DISTANCE: f32 = 0.25;
const MAX_PERSPECTIVE_DISTANCE: f32 = FAR - 4.0;
const WIDESCREEN_ASPECT: f32 = 16.0 / 9.0;
const CINEMATIC_ASPECT: f32 = 2.39;
const APPROACH_NS: u64 = 1_650_000_000;
const RECEDE_NS: u64 = 3_000_000_000;
const DEPARTURE_ROOM: f32 = 0.25;
const DEPARTURE_PULLBACK_NS: u64 = 900_000_000;
const DEPARTURE_RETURN_NS: u64 = 1_650_000_000;
pub(super) const SAIYAJIN_ORBIT_NS: u64 = 7_000_000_000;
pub(super) const SAIYAJIN_BACKDROP_CUE_NS: u64 = 4_500_000_000;
const SAIYAJIN_CAMERA_RETURN_NS: u64 = 900_000_000;
const SAIYAJIN_HOVER_TARGET_Y: f32 = 1.10;
pub(super) const SAIYAJIN_HOVER_HALF_SPAN: [f32; 2] = [0.78, 1.17];

pub(super) fn camera_back(yaw: f32) -> Vec3 {
    Vec3::new(-yaw.sin(), 0.0, -yaw.cos())
}

pub(super) fn view_back(yaw: f32) -> Vec3 {
    view_back_at(yaw, CAMERA_PITCH)
}

fn view_back_at(yaw: f32, pitch: f32) -> Vec3 {
    let (sin, cos) = pitch.sin_cos();
    camera_back(yaw) * cos + Vec3::Y * sin
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Framing {
    pub(super) target: Vec3,
    pub(super) half_span: [f32; 2],
    pub(super) front_on: bool,
}

pub(super) struct Bounds {
    world_to_view: Mat3,
    low: Vec3,
    high: Vec3,
    front_on: bool,
}

impl Bounds {
    pub(super) fn new(front_on: bool) -> Self {
        let (right, back) = if front_on {
            (-Vec3::X, -Vec3::Z)
        } else {
            (Vec3::Y.cross(camera_back(BASE_YAW)), view_back(BASE_YAW))
        };
        let up = back.cross(right);
        Self {
            world_to_view: Mat3::from_cols(right, up, back).transpose(),
            low: Vec3::splat(f32::INFINITY),
            high: Vec3::splat(f32::NEG_INFINITY),
            front_on,
        }
    }

    pub(super) fn include(&mut self, position: Vec3) {
        let point = self.world_to_view * position;
        self.low = self.low.min(point);
        self.high = self.high.max(point);
    }

    pub(super) fn framing(&self, padding: f32) -> Framing {
        let center = (self.low + self.high) * 0.5;
        let half = (self.high - self.low) * 0.5;
        assert!(half.is_finite() && half.x > 0.0 && half.y > 0.0);
        assert!(padding.is_finite() && padding >= 0.0);
        let mut half_span = [half.x + padding, half.y + padding];
        if !self.front_on {
            // A resize orbits around world up. Bound its effect on both axes
            // from the fixed view box, including horizontal depth under pitch.
            let (arc_sin, arc_cos) = ARC_LIMIT.sin_cos();
            let (pitch_sin, pitch_cos) = CAMERA_PITCH.sin_cos();
            let horizontal_depth = half.z * pitch_cos + half.y * pitch_sin;
            half_span[0] += horizontal_depth * arc_sin;
            half_span[1] += pitch_sin * (half.x * arc_sin + horizontal_depth * (1.0 - arc_cos));
        }
        Framing {
            target: self.world_to_view.transpose() * center,
            half_span,
            front_on: self.front_on,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ObserverPose {
    pub(super) zoom: f32,
    pub(super) distance: f32,
    pub(super) yaw_offset: f32,
    portrait_zoom: f32,
    face_zoom: f32,
    preset_weights: Vec3,
    portrait_target: Vec3,
    face: FaceFocus,
    hair_target: Vec3,
    hair_yaw: f32,
    departure: f32,
    flight: Option<CameraView>,
}

impl ObserverPose {
    fn departure_scale(self) -> f32 {
        let inspection = self.preset_weights.z;
        1.0 + DEPARTURE_ROOM * self.departure * (1.0 - inspection)
    }

    fn close_up_weight(self) -> f32 {
        self.preset_weights.y + self.preset_weights.z
    }

    fn framed_zoom(self) -> f32 {
        self.zoom
            + (self.preset_weights.x * (self.portrait_zoom - self.zoom)
                + self.close_up_weight() * (self.face_zoom - self.zoom))
    }

    pub(super) fn rendered_zoom(self) -> f32 {
        let (zoom, departure) = self.flight.map_or_else(
            || (self.framed_zoom(), self.departure_scale()),
            |view| (view.zoom, view.departure_scale),
        );
        zoom / departure
    }

    pub(super) fn close_up_amount(self) -> f32 {
        let span = self.face_zoom - self.portrait_zoom;
        ((self.rendered_zoom() - self.portrait_zoom) / span).clamp(0.0, 1.0)
    }

    pub(super) fn rendered_distance(self) -> f32 {
        self.flight.map_or_else(
            || {
                let pull_in = self.preset_weights.x * 0.28 + self.close_up_weight() * 0.44;
                self.distance * (1.0 - pull_in) * self.departure_scale()
            },
            |view| view.distance,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CameraView {
    yaw: f32,
    pitch: f32,
    target: Vec3,
    zoom: f32,
    distance: f32,
    departure_scale: f32,
}

impl CameraView {
    fn blend(self, to: Self, t: f32) -> Self {
        let mix = |from, to| from + (to - from) * t;
        Self {
            yaw: mix(self.yaw, to.yaw),
            pitch: mix(self.pitch, to.pitch),
            target: self.target.lerp(to.target, t),
            zoom: mix(self.zoom, to.zoom),
            distance: mix(self.distance, to.distance),
            departure_scale: mix(self.departure_scale, to.departure_scale),
        }
    }
}

enum SaiyajinFlight {
    Orbit { start_ns: u64, from: CameraView },
    Return { start_ns: u64, from: CameraView },
}

fn wrapped_yaw(yaw: f32) -> f32 {
    use std::f32::consts::TAU;
    (yaw + PI).rem_euclid(TAU) - PI
}

struct ButterflyDeparture {
    start_ns: u64,
    hold_until_ns: u64,
    from: f32,
}

impl ButterflyDeparture {
    fn amount(&self, now_ns: u64) -> f32 {
        let elapsed = now_ns.saturating_sub(self.start_ns);
        if elapsed < DEPARTURE_PULLBACK_NS {
            self.from + (1.0 - self.from) * ease(elapsed as f32 / DEPARTURE_PULLBACK_NS as f32)
        } else {
            let returning = elapsed.saturating_sub(self.hold_until_ns);
            1.0 - ease((returning as f32 / DEPARTURE_RETURN_NS as f32).min(1.0))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct FaceFocus {
    target: Vec3,
    yaw: f32,
    pitch: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CameraPreset {
    FullPose,
    Portrait,
    Face,
    Hair,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CameraLens {
    #[default]
    Default,
    Blender,
    VRoid,
    Human,
    Webcam,
    Cinematic,
}

impl CameraLens {
    pub(super) const ALL: [Self; 6] = [
        Self::Default,
        Self::Blender,
        Self::VRoid,
        Self::Human,
        Self::Webcam,
        Self::Cinematic,
    ];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Blender => "Blender",
            Self::VRoid => "VRoid",
            Self::Human => "Human",
            Self::Webcam => "Webcam",
            Self::Cinematic => "Cinematic",
        }
    }

    pub(super) fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    /// The centered image aperture as a fraction of the full drawable.
    pub(super) fn viewport_scale(self, extent: (u32, u32)) -> [f32; 2] {
        if self != Self::Cinematic {
            return [1.0, 1.0];
        }
        let aspect = extent.0.max(1) as f32 / extent.1.max(1) as f32;
        [
            (CINEMATIC_ASPECT / aspect).min(1.0),
            (aspect / CINEMATIC_ASPECT).min(1.0),
        ]
    }

    fn tan_half_vertical(self, aspect: f32) -> Option<f32> {
        let half_angle_tan = |degrees: f32| (0.5 * degrees.to_radians()).tan();
        Some(match self {
            Self::Default => return None,
            Self::Blender => half_angle_tan(72.0) / WIDESCREEN_ASPECT,
            Self::VRoid => half_angle_tan(30.0),
            Self::Human => half_angle_tan(60.0) / WIDESCREEN_ASPECT,
            Self::Webcam => half_angle_tan(78.0) / aspect.hypot(1.0),
            Self::Cinematic => half_angle_tan(100.0) / CINEMATIC_ASPECT,
        })
    }
}

impl CameraPreset {
    #[cfg(any(test, target_os = "trueos"))]
    pub(super) fn next(self) -> Self {
        match self {
            Self::FullPose => Self::Portrait,
            Self::Portrait => Self::Face,
            Self::Face => Self::Hair,
            Self::Hair => Self::FullPose,
        }
    }

    fn weights(self) -> Vec3 {
        match self {
            Self::FullPose => Vec3::ZERO,
            Self::Portrait => Vec3::X,
            Self::Face => Vec3::Y,
            Self::Hair => Vec3::Z,
        }
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::FullPose => "full-pose",
            Self::Portrait => "portrait",
            Self::Face => "face",
            Self::Hair => "hair",
        }
    }
}

struct PresetGlide {
    selected: CameraPreset,
    from: Vec3,
    started_ns: u64,
}

impl PresetGlide {
    fn weights(&self, now_ns: u64) -> Vec3 {
        let elapsed = now_ns.saturating_sub(self.started_ns).min(PRESET_GLIDE_NS);
        let progress = ease(elapsed as f32 / PRESET_GLIDE_NS as f32);
        self.from.lerp(self.selected.weights(), progress)
    }
}

pub(super) struct Autobs {
    reference: (u32, u32),
    extent: (u32, u32),
    framing: Framing,
    reference_pixels_per_unit: f32,
    from: ObserverPose,
    goal: ObserverPose,
    started_ns: u64,
    duration_ns: u64,
    yaw_arc: f32,
    departure: Option<ButterflyDeparture>,
    preset: PresetGlide,
    lens: CameraLens,
    portrait_focus: Option<(Vec3, u64)>,
    face: FaceFocus,
    hair_range: Option<([Vec3; 2], u64)>,
    hair_pan: f32,
    hair_yaw: f32,
    flight: Option<SaiyajinFlight>,
}

impl Autobs {
    pub(super) fn new(
        reference: (u32, u32),
        framing: Framing,
        reference_pixels_per_unit: f32,
        preset: CameraPreset,
    ) -> Self {
        assert!(reference.0 > 0 && reference.1 > 0);
        assert!(reference_pixels_per_unit.is_finite() && reference_pixels_per_unit > 0.0);
        let pose = fitted_pose(reference, reference, reference_pixels_per_unit, framing);
        Self {
            reference,
            extent: reference,
            framing,
            reference_pixels_per_unit,
            from: pose,
            goal: pose,
            started_ns: 0,
            duration_ns: 0,
            yaw_arc: 0.0,
            departure: None,
            preset: PresetGlide {
                selected: preset,
                from: preset.weights(),
                started_ns: 0,
            },
            lens: CameraLens::default(),
            portrait_focus: None,
            face: FaceFocus::default(),
            hair_range: None,
            hair_pan: 0.5,
            hair_yaw: PI,
            flight: None,
        }
    }

    pub(super) fn set_framing(&mut self, framing: Framing, now_ns: u64) -> bool {
        if framing == self.framing {
            return false;
        }
        let previous = self.resize_pose(now_ns);
        let remaining = self
            .duration_ns
            .saturating_sub(now_ns.saturating_sub(self.started_ns));
        self.framing = framing;
        self.goal = self.fitted_pose(self.extent);
        self.from = if remaining == 0 {
            self.goal
        } else {
            ObserverPose {
                zoom: previous.zoom.min(self.goal.zoom),
                yaw_offset: if framing.front_on {
                    0.0
                } else {
                    previous.yaw_offset
                },
                ..previous
            }
        };
        self.started_ns = now_ns;
        self.duration_ns = remaining;
        self.yaw_arc = 0.0;
        true
    }

    pub(super) fn retarget(&mut self, extent: (u32, u32), from: ObserverPose, now_ns: u64) {
        let from = ObserverPose {
            departure: 0.0,
            preset_weights: Vec3::ZERO,
            portrait_target: Vec3::ZERO,
            face: FaceFocus::default(),
            hair_target: Vec3::ZERO,
            hair_yaw: PI,
            flight: None,
            ..from
        };
        let goal = self.fitted_pose(extent);
        let area = u64::from(extent.0) * u64::from(extent.1);
        let prior_area = u64::from(self.extent.0) * u64::from(self.extent.1);
        let receding = area < prior_area || (area == prior_area && goal.zoom < from.zoom);
        self.duration_ns = if from == goal {
            0
        } else if receding {
            RECEDE_NS
        } else {
            APPROACH_NS
        };
        let change = (goal.distance / from.distance)
            .ln()
            .abs()
            .max((goal.zoom / from.zoom).ln().abs());
        let available_arc = if self.framing.front_on {
            0.0
        } else {
            (ARC_LIMIT - from.yaw_offset.abs()).max(0.0)
        };
        let arc_sign = if receding { -1.0 } else { 1.0 };
        self.yaw_arc = arc_sign * available_arc * (change / 0.55).min(1.0);
        self.from = from;
        self.goal = goal;
        self.started_ns = now_ns;
        self.extent = extent;
    }

    fn fitted_pose(&self, extent: (u32, u32)) -> ObserverPose {
        fitted_pose(
            self.reference,
            extent,
            self.reference_pixels_per_unit,
            self.framing,
        )
    }

    pub(super) fn duration_ns(&self) -> u64 {
        self.duration_ns
    }

    pub(super) fn is_moving(&self, now_ns: u64) -> bool {
        now_ns.saturating_sub(self.started_ns) < self.duration_ns
    }

    pub(super) fn pose(&self, now_ns: u64) -> ObserverPose {
        let departure = self
            .departure
            .as_ref()
            .map_or(0.0, |effect| effect.amount(now_ns));
        let mut pose = ObserverPose {
            departure,
            preset_weights: self.preset.weights(now_ns),
            portrait_target: self.portrait_focus.map_or(Vec3::ZERO, |(target, _)| target),
            face: self.face,
            hair_target: self.hair_range.map_or(Vec3::ZERO, |([top, bottom], _)| {
                top.lerp(bottom, self.hair_pan)
            }),
            hair_yaw: self.hair_yaw,
            ..self.resize_pose(now_ns)
        };
        if let Some(flight) = &self.flight {
            pose.flight = self.flight_view(flight, pose, now_ns);
        }
        pose
    }

    pub(super) fn start_saiyajin(&mut self, now_ns: u64) {
        let pose = self.pose(now_ns);
        let mut from = pose.flight.unwrap_or_else(|| self.view(pose));
        from.yaw = wrapped_yaw(from.yaw);
        self.flight = Some(SaiyajinFlight::Orbit {
            start_ns: now_ns,
            from,
        });
    }

    pub(super) fn stop_saiyajin(&mut self, now_ns: u64) {
        if let Some(from) = self.pose(now_ns).flight {
            self.flight = Some(SaiyajinFlight::Return {
                start_ns: now_ns,
                from,
            });
        }
    }

    fn flight_view(
        &self,
        flight: &SaiyajinFlight,
        pose: ObserverPose,
        now_ns: u64,
    ) -> Option<CameraView> {
        match *flight {
            SaiyajinFlight::Orbit { start_ns, from } => {
                let elapsed = now_ns.saturating_sub(start_ns);
                if elapsed == 0 {
                    return Some(from);
                }
                let t = (elapsed as f32 / SAIYAJIN_ORBIT_NS as f32).min(1.0);
                let sweep = ease(t);
                let reveal = ease((t / 0.22).min(1.0));
                let crest = (std::f32::consts::PI * t).sin().powi(2);
                let float_room =
                    ease((elapsed.saturating_sub(SAIYAJIN_ORBIT_NS) as f32 / 1.8e9).min(1.0));
                let orbit_target_y = self.framing.target.y + 0.07;
                let orbit_zoom = pose.zoom * 0.82;
                let hover_zoom = orbit_zoom.min(fitted_zoom(
                    self.extent,
                    self.reference_pixels_per_unit,
                    SAIYAJIN_HOVER_HALF_SPAN,
                ));
                let front = CameraView {
                    yaw: std::f32::consts::TAU,
                    pitch: -6.0_f32.to_radians(),
                    target: Vec3::Y
                        * (orbit_target_y
                            + (SAIYAJIN_HOVER_TARGET_Y - orbit_target_y) * float_room),
                    zoom: orbit_zoom + (hover_zoom - orbit_zoom) * float_room,
                    distance: pose.distance * 1.12,
                    departure_scale: 1.0,
                };
                let mut view = from.blend(front, reveal);
                view.yaw = from.yaw + (front.yaw - from.yaw) * sweep;
                view.pitch += crest
                    * (30.0_f32.to_radians()
                        + 9.0_f32.to_radians() * (std::f32::consts::TAU * t).sin());
                view.zoom *= 1.0 + 0.17 * crest * (std::f32::consts::TAU * t).sin();
                view.target.y += 0.11 * crest;
                Some(view)
            }
            SaiyajinFlight::Return { start_ns, from } => {
                let elapsed = now_ns.saturating_sub(start_ns);
                if elapsed >= SAIYAJIN_CAMERA_RETURN_NS {
                    return None;
                }
                let mut goal = self.view(pose);
                goal.yaw = from.yaw + wrapped_yaw(goal.yaw - from.yaw);
                Some(from.blend(
                    goal,
                    ease(elapsed as f32 / SAIYAJIN_CAMERA_RETURN_NS as f32),
                ))
            }
        }
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn selected_preset(&self) -> CameraPreset {
        self.preset.selected
    }

    pub(super) fn lens(&self) -> CameraLens {
        self.lens
    }

    pub(super) fn select_lens(&mut self, lens: CameraLens) -> bool {
        std::mem::replace(&mut self.lens, lens) != lens
    }

    pub(super) fn select_preset(&mut self, selected: CameraPreset, now_ns: u64) -> bool {
        if selected == self.preset.selected {
            return false;
        }
        let from = self.preset.weights(now_ns);
        if from.z == 1.0 {
            // Shift by a full turn if it makes the orbit to the next view shorter.
            let near_yaw = match selected {
                CameraPreset::FullPose => self.wide_angles(self.resize_pose(now_ns)).0,
                CameraPreset::Portrait => 0.0,
                CameraPreset::Face => self.face.yaw,
                CameraPreset::Hair => self.hair_yaw,
            };
            self.hair_yaw = near_yaw + wrapped_yaw(self.hair_yaw - near_yaw);
        }
        self.preset = PresetGlide {
            selected,
            from,
            started_ns: now_ns,
        };
        true
    }

    pub(super) fn track_portrait(&mut self, target: Vec3, now_ns: u64) {
        let target = self.portrait_focus.map_or(target, |(last, then)| {
            let seconds = now_ns.saturating_sub(then) as f32 * 1e-9;
            last.lerp(target, 1.0 - (-seconds / FOCUS_TRACK_SECONDS).exp())
        });
        self.portrait_focus = Some((target, now_ns));
    }

    pub(super) fn tracks_hair(&self, now_ns: u64) -> bool {
        self.preset.selected == CameraPreset::Hair || self.preset.weights(now_ns).z > 0.0
    }

    pub(super) fn hair_pan(&self) -> f32 {
        self.hair_pan
    }

    pub(super) fn track_hair(
        &mut self,
        top: Vec3,
        bottom: Vec3,
        rear: Vec3,
        pan: Option<f32>,
        now_ns: u64,
    ) {
        if let Some(pan) = pan {
            self.hair_pan = pan.clamp(0.0, 1.0);
        }
        let range = [top, bottom];
        let range = self.hair_range.map_or(range, |(last, then)| {
            let seconds = now_ns.saturating_sub(then) as f32 * 1e-9;
            let amount = 1.0 - (-seconds / FOCUS_TRACK_SECONDS).exp();
            [last[0].lerp(top, amount), last[1].lerp(bottom, amount)]
        });
        self.hair_range = Some((range, now_ns));
        let yaw = (-rear.x).atan2(-rear.z);
        let near_yaw = if self.preset.weights(now_ns).z > 0.0 {
            self.hair_yaw
        } else {
            self.view(self.pose(now_ns)).yaw
        };
        // Keep the rear yaw continuous while it contributes to a glide.
        self.hair_yaw = near_yaw + wrapped_yaw(yaw - near_yaw);
    }

    pub(super) fn track_face(&mut self, head_from_bind: Mat4, now_ns: u64) {
        let back = head_from_bind.transform_vector3(-Vec3::Z).normalize();
        let yaw = (-back.x).atan2(-back.z);
        let pitch = back.y.clamp(-1.0, 1.0).asin();
        let face_weight = self.preset.weights(now_ns).y;
        // Keep the angle continuous when a turning head crosses the wrap during a glide.
        let near_yaw = if face_weight > 0.0 && face_weight < 1.0 {
            self.face.yaw
        } else if self.framing.front_on {
            0.0
        } else {
            BASE_YAW
        };
        let pitch_limit = 85.0_f32.to_radians();
        self.face = FaceFocus {
            target: head_from_bind.transform_point3(FACE_CENTER),
            yaw: near_yaw + wrapped_yaw(yaw - near_yaw),
            pitch: pitch.clamp(-pitch_limit, pitch_limit),
        };
    }

    pub(super) fn butterfly_departure(
        &mut self,
        from: ObserverPose,
        now_ns: u64,
        hold_until_ns: u64,
    ) {
        self.departure = Some(ButterflyDeparture {
            start_ns: now_ns,
            hold_until_ns: hold_until_ns.max(DEPARTURE_PULLBACK_NS),
            from: from.departure,
        });
    }

    fn resize_pose(&self, now_ns: u64) -> ObserverPose {
        if !self.is_moving(now_ns) {
            return self.goal;
        }
        let elapsed_ns = now_ns.saturating_sub(self.started_ns);
        if elapsed_ns == 0 {
            return self.from;
        }
        let u = elapsed_ns as f32 / self.duration_ns as f32;
        let eased = ease(u);
        let remaining = 1.0 - u;
        let arc = 16.0 * u * u * remaining * remaining;
        ObserverPose {
            zoom: self.from.zoom + (self.goal.zoom - self.from.zoom) * eased,
            distance: self.from.distance + (self.goal.distance - self.from.distance) * eased,
            yaw_offset: self.from.yaw_offset * (1.0 - eased) + self.yaw_arc * arc,
            portrait_zoom: self.from.portrait_zoom
                + (self.goal.portrait_zoom - self.from.portrait_zoom) * eased,
            face_zoom: self.from.face_zoom + (self.goal.face_zoom - self.from.face_zoom) * eased,
            ..self.goal
        }
    }

    fn wide_angles(&self, pose: ObserverPose) -> (f32, f32) {
        if self.framing.front_on {
            (0.0, 0.0)
        } else {
            (BASE_YAW + pose.yaw_offset, CAMERA_PITCH)
        }
    }

    fn view(&self, pose: ObserverPose) -> CameraView {
        let (yaw, pitch) = self.wide_angles(pose);
        let [portrait, face, hair] = pose.preset_weights.to_array();
        let wide = 1.0 - portrait - pose.close_up_weight();
        CameraView {
            yaw: yaw * wide + pose.face.yaw * face + pose.hair_yaw * hair,
            pitch: pitch * wide + PORTRAIT_PITCH * portrait + pose.face.pitch * face,
            target: self.framing.target * wide
                + pose.portrait_target * portrait
                + pose.face.target * face
                + pose.hair_target * hair,
            zoom: pose.framed_zoom(),
            distance: pose.rendered_distance(),
            departure_scale: pose.departure_scale(),
        }
    }

    fn focus_span(&self, camera: CameraView, extent: (u32, u32)) -> (f32, f32, [f32; 2]) {
        let aperture = self.lens.viewport_scale(extent);
        let fit = aperture[0].min(aperture[1]);
        // Keep the sampled pixel scale even when the backing extent changes.
        // A scope aperture reduces the fit on both axes to preserve proportions.
        let diameter_pixels_per_unit = 2.0 * self.reference_pixels_per_unit * camera.zoom * fit;
        let half_width = extent.0.max(1) as f32 / diameter_pixels_per_unit * camera.departure_scale;
        let half_height = extent.1.max(1) as f32 / diameter_pixels_per_unit;
        (half_width, half_height, aperture)
    }

    /// Visible horizontal half-span in world units at the focus plane.
    pub(super) fn focus_half_width(&self, pose: ObserverPose, extent: (u32, u32)) -> f32 {
        let camera = pose.flight.unwrap_or_else(|| self.view(pose));
        let (half_width, _, aperture) = self.focus_span(camera, extent);
        half_width * aperture[0]
    }

    fn matrices(&self, pose: ObserverPose, extent: (u32, u32)) -> (Mat4, Mat4, Vec3, Vec3) {
        let camera = pose.flight.unwrap_or_else(|| self.view(pose));
        let (half_width, half_height, [aperture_x, aperture_y]) = self.focus_span(camera, extent);
        // Grow the frame above its current bottom edge and keep it centered horizontally.
        let top = half_height * (2.0 * camera.departure_scale - 1.0);
        let height = top + half_height;
        let active_half_height = 0.5 * height * aperture_y;
        let aspect = (half_width * aperture_x) / active_half_height;
        let (projection, distance) =
            if let Some(tan_half_vertical) = self.lens.tan_half_vertical(aspect) {
                let distance = (active_half_height / tan_half_vertical)
                    .clamp(MIN_PERSPECTIVE_DISTANCE, MAX_PERSPECTIVE_DISTANCE);
                // Couple the lens to the dolly at its limits so the focus plane
                // stays framed without placing the camera inside a close-up.
                let fov = 2.0 * (active_half_height / distance).atan();
                let mut projection = perspective(fov, aspect, NEAR, FAR);
                projection.x_axis.x *= aperture_x;
                projection.y_axis.y *= aperture_y;
                projection.z_axis.y = (top - half_height) / height * aperture_y;
                (projection, distance)
            } else {
                (
                    orthographic(-half_width, half_width, -half_height, top, NEAR, FAR),
                    camera.distance,
                )
            };
        let back = view_back_at(camera.yaw, camera.pitch);
        let eye = camera.target + back * distance;
        let view = look_at_mat4(eye, camera.target, Vec3::Y);
        (view, projection, eye, -back)
    }

    #[cfg(target_os = "trueos")]
    pub(super) fn camera(&self, pose: ObserverPose, extent: (u32, u32)) -> RetainedCamera {
        let (view, projection, eye, forward) = self.matrices(pose, extent);
        let view_projection = projection * view;
        RetainedCamera {
            view: view.to_cols_array(),
            projection: projection.to_cols_array(),
            view_projection: view_projection.to_cols_array(),
            previous_view_projection: view_projection.to_cols_array(),
            inverse_view_projection: view_projection.inverse().to_cols_array(),
            position_near: eye.extend(NEAR).to_array(),
            forward_far: forward.extend(FAR).to_array(),
            ..Default::default()
        }
    }
}

fn ease(t: f32) -> f32 {
    t * t * t * (10.0 + t * (-15.0 + t * 6.0))
}

fn fitted_zoom(
    extent: (u32, u32),
    reference_pixels_per_unit: f32,
    [half_width, half_height]: [f32; 2],
) -> f32 {
    let available = |axis: u32| (axis as f32 - 2.0 * FRAME_INSET_PIXELS).max(1.0);
    (available(extent.0) / half_width).min(available(extent.1) / half_height)
        / (2.0 * reference_pixels_per_unit)
}

fn fitted_pose(
    reference: (u32, u32),
    extent: (u32, u32),
    reference_pixels_per_unit: f32,
    framing: Framing,
) -> ObserverPose {
    let (width, height) = (extent.0.max(1) as f32, extent.1.max(1) as f32);
    let area_scale = ((width / reference.0 as f32) * (height / reference.1 as f32)).sqrt();
    ObserverPose {
        zoom: fitted_zoom(extent, reference_pixels_per_unit, framing.half_span),
        portrait_zoom: fitted_zoom(extent, reference_pixels_per_unit, PORTRAIT_HALF_SPAN),
        face_zoom: fitted_zoom(extent, reference_pixels_per_unit, FACE_HALF_SPAN),
        distance: (REFERENCE_DISTANCE / area_scale).clamp(1.6, 8.0),
        yaw_offset: 0.0,
        preset_weights: Vec3::ZERO,
        portrait_target: Vec3::ZERO,
        face: FaceFocus::default(),
        hair_target: Vec3::ZERO,
        hair_yaw: PI,
        departure: 0.0,
        flight: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFERENCE: (u32, u32) = (640, 560);
    const PIXELS_PER_UNIT: f32 = 250.0;
    const NORMAL: Framing = Framing {
        target: Vec3::new(0.05, 0.8, -0.02),
        half_span: [0.65, 0.9],
        front_on: false,
    };
    const HEART: Framing = Framing {
        target: Vec3::new(0.1, 0.9, -0.15),
        half_span: [0.45, 0.8],
        front_on: true,
    };

    fn observer() -> Autobs {
        Autobs::new(REFERENCE, NORMAL, PIXELS_PER_UNIT, CameraPreset::FullPose)
    }

    #[test]
    fn camera_presets_cycle_through_all_views_and_wrap() {
        use CameraPreset::{Face, FullPose, Hair, Portrait};

        let mut preset = FullPose;
        for expected in [Portrait, Face, Hair, FullPose] {
            preset = preset.next();
            assert!(preset == expected);
        }
    }

    #[test]
    fn camera_lenses_cycle_and_use_the_reference_angle_conventions() {
        let mut lens = CameraLens::Default;
        for expected in CameraLens::ALL.into_iter().skip(1).chain([lens]) {
            lens = lens.next();
            assert_eq!(lens, expected);
        }
        assert_eq!(
            CameraLens::ALL.map(CameraLens::label),
            [
                "Default",
                "Blender",
                "VRoid",
                "Human",
                "Webcam",
                "Cinematic"
            ]
        );
        assert_eq!(CameraLens::Default.tan_half_vertical(1.0), None);
        let angle = |lens: CameraLens, aspect: f32, axis: f32| {
            (2.0 * (lens.tan_half_vertical(aspect).unwrap() * axis).atan()).to_degrees()
        };
        for (lens, degrees) in [(CameraLens::Blender, 72.0), (CameraLens::Human, 60.0)] {
            assert!((angle(lens, WIDESCREEN_ASPECT, WIDESCREEN_ASPECT) - degrees).abs() < 1e-4);
        }
        assert!((angle(CameraLens::VRoid, 1.0, 1.0) - 30.0).abs() < 1e-4);
        assert!(
            (angle(CameraLens::Cinematic, CINEMATIC_ASPECT, CINEMATIC_ASPECT) - 100.0).abs() < 1e-4
        );
        for aspect in [1.0_f32, WIDESCREEN_ASPECT, 2.5] {
            assert!((angle(CameraLens::Webcam, aspect, aspect.hypot(1.0)) - 78.0).abs() < 1e-4);
        }
    }

    #[test]
    fn lens_switching_preserves_the_original_default_matrices() {
        let mut observer = observer();
        let start = 10;
        observer.butterfly_departure(observer.pose(start), start, DEPARTURE_PULLBACK_NS);
        let pose = observer.pose(start + DEPARTURE_PULLBACK_NS);
        let extent = (960, 540);
        let camera = observer.view(pose);
        let back = view_back_at(camera.yaw, camera.pitch);
        let eye = camera.target + back * camera.distance;
        let diameter = 2.0 * PIXELS_PER_UNIT * camera.zoom;
        let half_width = extent.0 as f32 / diameter * camera.departure_scale;
        let half_height = extent.1 as f32 / diameter;
        let top = half_height * (2.0 * camera.departure_scale - 1.0);
        let original = (
            look_at_mat4(eye, camera.target, Vec3::Y),
            orthographic(-half_width, half_width, -half_height, top, NEAR, FAR),
            eye,
            -back,
        );
        assert_eq!(observer.lens(), CameraLens::Default);
        assert_eq!(observer.matrices(pose, extent), original);
        assert!(observer.select_lens(CameraLens::Blender));
        assert!(observer.select_lens(CameraLens::Default));
        assert!(!observer.select_lens(CameraLens::Default));
        assert_eq!(observer.matrices(pose, extent), original);
    }

    #[test]
    fn perspective_preserves_focus_scale_with_depth_and_clipping() {
        let mut observer = Autobs::new(REFERENCE, NORMAL, PIXELS_PER_UNIT, CameraPreset::Face);
        observer.track_face(Mat4::IDENTITY, 0);
        let pose = observer.pose(0);
        let mut distances = Vec::new();
        for extent in [REFERENCE, (960, 540), (1600, 540), (420, 760)] {
            observer.select_lens(CameraLens::Default);
            let (default_view, default_projection, _, _) = observer.matrices(pose, extent);
            let right = default_view.inverse().transform_vector3(Vec3::X);
            let up = default_view.inverse().transform_vector3(Vec3::Y);
            let on_plane = FACE_CENTER + 0.05 * (right + up);
            let default = (default_projection * default_view).project_point3(on_plane);
            for lens in CameraLens::ALL.into_iter().skip(1) {
                observer.select_lens(lens);
                let [aperture_x, aperture_y] = lens.viewport_scale(extent);
                let fit = aperture_x.min(aperture_y);
                if lens == CameraLens::Cinematic {
                    let active_aspect =
                        extent.0 as f32 * aperture_x / (extent.1 as f32 * aperture_y);
                    assert!((active_aspect - CINEMATIC_ASPECT).abs() < 1e-5);
                } else {
                    assert_eq!([aperture_x, aperture_y], [1.0, 1.0]);
                }
                let (view, projection, eye, forward) = observer.matrices(pose, extent);
                let vp = projection * view;
                let projected = vp.project_point3(on_plane);
                assert!((projected.x - default.x * fit).abs() < 1e-5, "{lens:?}");
                assert!((projected.y - default.y * fit).abs() < 1e-5, "{lens:?}");
                let half_width = observer.focus_half_width(pose, extent);
                let edge = vp.project_point3(FACE_CENTER + half_width * right);
                assert!((edge.x - aperture_x).abs() < 1e-5, "{lens:?}");
                let closer = vp * (on_plane - 0.15 * forward).extend(1.0);
                let farther = vp * (on_plane + 0.15 * forward).extend(1.0);
                assert!(closer.w > 0.0 && farther.w > closer.w);
                let near_ndc = closer.truncate() / closer.w;
                let far_ndc = farther.truncate() / farther.w;
                assert!(near_ndc.x > projected.x && projected.x > far_ndc.x);
                assert!(0.0 < near_ndc.z && near_ndc.z < far_ndc.z && far_ndc.z < 1.0);
                if extent == REFERENCE && lens != CameraLens::Cinematic {
                    distances.push(eye.distance(FACE_CENTER));
                }
            }
        }
        distances.sort_by(f32::total_cmp);
        assert!(distances.windows(2).all(|pair| pair[1] - pair[0] > 0.005));
    }

    #[test]
    fn holds_the_same_projection_through_playback() {
        let mut observer = observer();
        let before = observer.matrices(observer.pose(0), REFERENCE);
        for time in [1, 10_000_000, 55_000_000, 2_000_000_000] {
            assert!(!observer.set_framing(NORMAL, time));
            assert_eq!(observer.matrices(observer.pose(time), REFERENCE), before);
        }
    }

    #[test]
    fn portrait_glides_to_a_front_low_view_and_back() {
        let mut observer = observer();
        let start = 50_000_000;
        let focus = Vec3::new(0.08, 1.21, 0.02);
        observer.track_portrait(focus, start);
        let default = observer.matrices(observer.pose(start), REFERENCE);
        assert!(observer.select_preset(CameraPreset::Portrait, start));
        assert_eq!(observer.matrices(observer.pose(start), REFERENCE), default);

        let middle = start + PRESET_GLIDE_NS / 2;
        let halfway = observer.pose(middle);
        let halfway_forward = observer.matrices(halfway, REFERENCE).3;
        assert!(halfway_forward.x > 0.0 && halfway_forward.x < default.3.x);
        assert!(!observer.select_preset(CameraPreset::Portrait, middle));

        let end = start + PRESET_GLIDE_NS;
        let close = observer.pose(end);
        let (view, projection, eye, forward) = observer.matrices(close, REFERENCE);
        let angle = 15.0_f32.to_radians();
        assert!(forward.abs_diff_eq(Vec3::new(0.0, angle.sin(), angle.cos()), 1e-6));
        assert!(eye.y < focus.y);
        assert!(close.framed_zoom() > close.zoom);
        assert!(
            (projection * view)
                .project_point3(focus)
                .truncate()
                .length()
                < 1e-5
        );

        assert!(observer.select_preset(CameraPreset::FullPose, end));
        assert_eq!(observer.pose(end), close);
        let reversing = end + PRESET_GLIDE_NS / 2;
        let before = observer.pose(reversing);
        assert!(observer.select_preset(CameraPreset::Portrait, reversing));
        assert_eq!(observer.pose(reversing), before);
        assert!(observer.select_preset(CameraPreset::FullPose, reversing + 1));
        assert_eq!(
            observer.matrices(observer.pose(reversing + PRESET_GLIDE_NS + 1), REFERENCE),
            default
        );
    }

    #[test]
    fn face_preset_starts_close_and_follows_the_current_head_pose() {
        let mut observer = Autobs::new(REFERENCE, NORMAL, PIXELS_PER_UNIT, CameraPreset::Face);
        let check = |observer: &mut Autobs, head: Mat4, now| {
            observer.track_face(head, now);
            let pose = observer.pose(now);
            let (view, projection, _, forward) = observer.matrices(pose, REFERENCE);
            assert!(forward.abs_diff_eq(head.transform_vector3(Vec3::Z), 1e-6));
            assert!(pose.framed_zoom() > 3.0 * pose.portrait_zoom);
            assert!((pose.close_up_amount() - 1.0).abs() < 1e-6);

            let projected = (projection * view).project_point3(head.transform_point3(FACE_CENTER));
            assert!(projected.truncate().length() < 1e-5);
        };
        check(&mut observer, Mat4::IDENTITY, 0);
        let turned = Mat4::from_translation(Vec3::new(-0.1, -0.6, 0.2))
            * Mat4::from_rotation_y(2.8)
            * Mat4::from_rotation_x(-0.4);
        check(&mut observer, turned, 22_222_222);
    }

    #[test]
    fn close_up_amount_follows_the_rendered_zoom() {
        let mut observer = observer();
        assert_eq!(observer.pose(0).close_up_amount(), 0.0);
        observer.select_preset(CameraPreset::Portrait, 0);
        assert!(observer.pose(PRESET_GLIDE_NS).close_up_amount() < 1e-6);
        observer.select_preset(CameraPreset::Face, PRESET_GLIDE_NS);
        let halfway = observer.pose(3 * PRESET_GLIDE_NS / 2);
        assert!((halfway.close_up_amount() - 0.5).abs() < 1e-6);

        let settled = observer.pose(2 * PRESET_GLIDE_NS);
        let pulled_back = ObserverPose {
            departure: 1.0,
            ..settled
        };
        assert!((0.0..1.0).contains(&pulled_back.close_up_amount()));
    }

    #[test]
    fn hair_pans_from_roots_to_tips_at_the_face_close_up_scale() {
        let mut observer = Autobs::new(REFERENCE, NORMAL, PIXELS_PER_UNIT, CameraPreset::Face);
        observer.track_face(Mat4::IDENTITY, 0);
        let face = observer.pose(0);
        let face_projection = observer.matrices(face, REFERENCE).1;
        assert!(!observer.tracks_hair(0));
        observer.select_preset(CameraPreset::Hair, 0);
        assert!(observer.tracks_hair(0));

        let top = Vec3::new(0.06, 1.41, 0.11);
        let bottom = Vec3::new(-0.02, 0.78, 0.19);
        let rear = Mat4::from_rotation_y(0.37).transform_vector3(Vec3::Z);
        for (index, (pan, expected)) in [
            (None, top.midpoint(bottom)),
            (Some(0.0), top),
            (Some(1.0), bottom),
            (None, bottom),
        ]
        .into_iter()
        .enumerate()
        {
            let now = PRESET_GLIDE_NS + index as u64 * 10_000_000;
            observer.track_hair(top, bottom, rear, pan, now);
            let pose = observer.pose(now);
            let (view, projection, eye, forward) = observer.matrices(pose, REFERENCE);
            assert_eq!(projection, face_projection);
            assert!((pose.close_up_amount() - 1.0).abs() < 1e-6);
            assert!(forward.abs_diff_eq(-rear, 1e-6));
            assert!((eye.distance(expected) - face.rendered_distance()).abs() < 1e-6);
            assert!(
                (projection * view)
                    .project_point3(expected)
                    .truncate()
                    .length()
                    < 1e-5
            );
        }
        assert_eq!(observer.hair_pan(), 1.0);
    }

    #[test]
    fn hair_uses_a_continuous_rear_yaw_when_a_glide_reverses() {
        let mut observer = Autobs::new(REFERENCE, NORMAL, PIXELS_PER_UNIT, CameraPreset::Face);
        let top = Vec3::new(0.0, 1.4, 0.1);
        let bottom = top - Vec3::Y * 0.6;
        observer.track_face(Mat4::IDENTITY, 0);
        observer.select_preset(CameraPreset::Hair, 0);
        observer.track_hair(top, bottom, Vec3::new(-0.01, 0.0, 1.0), None, 0);
        let middle = PRESET_GLIDE_NS / 2;
        let previous = observer.matrices(observer.pose(middle), REFERENCE).3;
        observer.track_hair(top, bottom, Vec3::new(0.01, 0.0, 1.0), None, middle + 1);
        let before = observer.matrices(observer.pose(middle + 1), REFERENCE);
        assert!(previous.dot(before.3) > 0.99);

        observer.track_portrait(Vec3::Y, middle + 1);
        observer.select_preset(CameraPreset::Portrait, middle + 1);
        assert_eq!(
            observer.matrices(observer.pose(middle + 1), REFERENCE),
            before
        );
        assert!(observer.tracks_hair(middle + 1));
        assert!(!observer.tracks_hair(middle + 1 + PRESET_GLIDE_NS));
    }

    #[test]
    fn hair_inspection_stays_centered_through_butterfly_pullback() {
        let mut observer = Autobs::new(REFERENCE, NORMAL, PIXELS_PER_UNIT, CameraPreset::Hair);
        let top = Vec3::new(0.0, 1.42, 0.10);
        let bottom = top - Vec3::Y * 0.6;
        observer.track_hair(top, bottom, Vec3::Z, Some(0.25), 0);
        let pose = observer.pose(0);
        let before = observer.matrices(pose, REFERENCE);
        observer.butterfly_departure(pose, 0, 5_700_000_000);
        assert_eq!(
            observer.matrices(observer.pose(DEPARTURE_PULLBACK_NS), REFERENCE),
            before
        );
    }

    #[test]
    fn switching_presets_mid_glide_preserves_the_sampled_camera() {
        let mut observer = observer();
        observer.track_portrait(Vec3::Y, 0);
        observer.track_face(Mat4::IDENTITY, 0);
        for (start, preset) in [
            (0, CameraPreset::Portrait),
            (PRESET_GLIDE_NS / 3, CameraPreset::Face),
            (PRESET_GLIDE_NS / 2, CameraPreset::FullPose),
            (PRESET_GLIDE_NS, CameraPreset::Face),
        ] {
            let before = observer.pose(start);
            assert!(observer.select_preset(preset, start));
            assert_eq!(observer.pose(start), before);
        }
        let settled = observer.pose(2 * PRESET_GLIDE_NS);
        assert_eq!(settled.preset_weights, CameraPreset::Face.weights());
    }

    #[test]
    fn saiyajin_orbit_sweeps_behind_then_holds_front_and_returns() {
        let mut observer = observer();
        let start = 50_000_000;
        let original = observer.matrices(observer.pose(start), REFERENCE);
        observer.start_saiyajin(start);
        let opening = observer.matrices(observer.pose(start), REFERENCE);
        assert!(opening.0.abs_diff_eq(original.0, 1e-5));
        assert_eq!(opening.1, original.1);

        let middle = observer.pose(start + SAIYAJIN_ORBIT_NS / 2);
        let (_, _, _, behind) = observer.matrices(middle, REFERENCE);
        assert!(behind.z < -0.8 && behind.y < -0.3);

        let backdrop_cue = observer
            .pose(start + SAIYAJIN_BACKDROP_CUE_NS)
            .flight
            .unwrap();
        assert!((240.0..300.0).contains(&backdrop_cue.yaw.to_degrees()));

        let end = start + SAIYAJIN_ORBIT_NS;
        let (_, _, _, front) = observer.matrices(observer.pose(end), REFERENCE);
        assert!(front.x.abs() < 1e-6 && front.z > 0.99);
        let hold = end + 3_000_000_000;
        let before_return = observer.matrices(observer.pose(hold), REFERENCE);
        assert_eq!(before_return.3, front);
        let projection = before_return.1 * before_return.0;
        for point in [Vec3::ZERO, Vec3::new(0.56, 2.20, 0.12)] {
            assert!(
                projection
                    .project_point3(point)
                    .truncate()
                    .abs()
                    .max_element()
                    < 1.0
            );
        }

        observer.stop_saiyajin(hold);
        assert_eq!(
            observer.matrices(observer.pose(hold), REFERENCE),
            before_return
        );
        let after = observer.pose(hold + SAIYAJIN_CAMERA_RETURN_NS);
        assert_eq!(observer.matrices(after, REFERENCE), original);
    }

    #[test]
    fn hair_selection_takes_effect_when_saiyajin_returns_the_camera() {
        let mut observer = observer();
        observer.start_saiyajin(0);
        let when = SAIYAJIN_ORBIT_NS;
        let front = observer.matrices(observer.pose(when), REFERENCE);
        observer.select_preset(CameraPreset::Hair, when);
        let top = Vec3::new(0.0, 1.42, 0.10);
        observer.track_hair(top, top - Vec3::Y * 0.6, Vec3::Z, None, when);
        assert_eq!(observer.matrices(observer.pose(when), REFERENCE), front);
        observer.stop_saiyajin(when);
        let returned = observer.pose(when + SAIYAJIN_CAMERA_RETURN_NS);
        let (_, _, _, rear) = observer.matrices(returned, REFERENCE);
        assert!(rear.abs_diff_eq(Vec3::NEG_Z, 1e-6));
        assert!((returned.close_up_amount() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn portrait_smooths_tracking_and_preserves_scale_during_resize() {
        let mut observer = observer();
        let focus = Vec3::new(0.0, 1.21, -0.01);
        observer.track_portrait(focus, 0);
        observer.select_preset(CameraPreset::Portrait, 0);
        observer.track_portrait(focus, PRESET_GLIDE_NS);
        let now = PRESET_GLIDE_NS + 22_222_222;
        let moved = focus - Vec3::Y * 0.3;
        observer.track_portrait(moved, now);
        let visible = observer.pose(now);
        assert!(moved.y < visible.portrait_target.y && visible.portrait_target.y < focus.y);

        let resized = (390, 740);
        let pixels_per_unit = |pose, extent: (u32, u32)| {
            observer.matrices(pose, extent).1.y_axis.y * extent.1 as f32 * 0.5
        };
        let old_scale = pixels_per_unit(visible, REFERENCE);
        observer.retarget(resized, visible, now);
        assert_eq!(observer.pose(now), visible);
        let resized_scale = observer.matrices(visible, resized).1.y_axis.y * resized.1 as f32 * 0.5;
        assert!((old_scale - resized_scale).abs() < 1e-3);

        let settled = observer.pose(now + RECEDE_NS);
        let (view, projection, _, _) = observer.matrices(settled, resized);
        let scale = projection.y_axis.y * resized.1 as f32 * 0.5;
        let x_margin = resized.0 as f32 * 0.5 - scale * PORTRAIT_HALF_SPAN[0];
        let y_margin = resized.1 as f32 * 0.5 - scale * PORTRAIT_HALF_SPAN[1];
        assert!((x_margin.min(y_margin) - FRAME_INSET_PIXELS).abs() < 1e-3);
        assert!(
            (projection * view)
                .project_point3(settled.portrait_target)
                .truncate()
                .length()
                < 1e-5
        );
    }

    #[test]
    fn fits_the_limiting_axis_with_four_pixels_of_clearance() {
        let mut observer = observer();
        for extent in [(640, 560), (1280, 300), (300, 1280), (2560, 1440)] {
            observer.retarget(extent, observer.pose(0), 0);
            let fitted = observer.pose(RECEDE_NS);
            let (view, projection, eye, forward) = observer.matrices(fitted, extent);
            assert!((eye + fitted.distance * forward - NORMAL.target).length() < 1e-5);
            let center = (projection * view).project_point3(NORMAL.target);
            assert!(center.x.abs() < 1e-5 && center.y.abs() < 1e-5);
            let horizontal_scale = projection.x_axis.x * extent.0 as f32 * 0.5;
            let vertical_scale = projection.y_axis.y * extent.1 as f32 * 0.5;
            assert!((horizontal_scale - vertical_scale).abs() < 1e-3);
            let x_margin = extent.0 as f32 * 0.5 - horizontal_scale * NORMAL.half_span[0];
            let y_margin = extent.1 as f32 * 0.5 - vertical_scale * NORMAL.half_span[1];
            assert!((x_margin.min(y_margin) - FRAME_INSET_PIXELS).abs() < 1e-3);
        }
    }

    #[test]
    fn bounds_keep_raised_hands_and_hair_in_frame_through_the_resize_arc() {
        let mut bounds = Bounds::new(false);
        let view_to_world = bounds.world_to_view.transpose();
        let low = Vec3::new(-0.63, -0.68, -0.32);
        let high = Vec3::new(0.41, 1.01, 0.67);
        let mut points = Vec::new();
        for x in [low.x, high.x] {
            for y in [low.y, high.y] {
                for z in [low.z, high.z] {
                    let point = view_to_world * Vec3::new(x, y, z);
                    bounds.include(point);
                    points.push(point);
                }
            }
        }
        let framing = bounds.framing(0.0);
        let observer = Autobs::new(REFERENCE, framing, PIXELS_PER_UNIT, CameraPreset::FullPose);
        for step in 0..=32 {
            let pose = ObserverPose {
                yaw_offset: ARC_LIMIT * (step as f32 / 16.0 - 1.0),
                ..observer.pose(0)
            };
            let (view, projection, _, _) = observer.matrices(pose, REFERENCE);
            for &point in &points {
                let projected = (projection * view).project_point3(point);
                let x_margin = (1.0 - projected.x.abs()) * REFERENCE.0 as f32 * 0.5;
                let y_margin = (1.0 - projected.y.abs()) * REFERENCE.1 as f32 * 0.5;
                assert!(x_margin.min(y_margin) >= FRAME_INSET_PIXELS - 1e-3);
            }
        }
    }

    #[test]
    fn eases_projected_scale_when_the_frame_grows_or_shrinks() {
        let mut observer = observer();
        let parked = observer.pose(0);
        let larger = (1280, 1120);
        observer.retarget(larger, parked, 1);
        assert_eq!(observer.pose(1), parked);
        assert_eq!(observer.duration_ns(), APPROACH_NS);
        let approaching = observer.pose(1 + APPROACH_NS / 2);
        let arrived = observer.pose(1 + APPROACH_NS);
        assert!(parked.zoom < approaching.zoom && approaching.zoom < arrived.zoom);
        assert!(approaching.yaw_offset > 0.0 && approaching.yaw_offset <= ARC_LIMIT);
        assert!(arrived.distance < approaching.distance && approaching.distance < parked.distance);

        let pixels_per_unit = |observer: &Autobs, pose, extent: (u32, u32)| {
            let (_, projection, _, _) = observer.matrices(pose, extent);
            projection.y_axis.y * extent.1 as f32 * 0.5
        };
        let large_scale = pixels_per_unit(&observer, arrived, larger);
        let first_small_scale = pixels_per_unit(&observer, arrived, REFERENCE);
        assert!((first_small_scale - large_scale).abs() < 1e-3);

        let shrink_start = 1 + APPROACH_NS;
        observer.retarget(REFERENCE, arrived, shrink_start);
        assert_eq!(observer.duration_ns(), RECEDE_NS);
        assert_eq!(observer.pose(shrink_start), arrived);
        let receding = observer.pose(shrink_start + RECEDE_NS / 2);
        let settled = observer.pose(shrink_start + RECEDE_NS);
        let receding_scale = pixels_per_unit(&observer, receding, REFERENCE);
        let settled_scale = pixels_per_unit(&observer, settled, REFERENCE);
        assert!(settled_scale < receding_scale && receding_scale < first_small_scale);
        assert_eq!(settled, parked);
    }

    #[test]
    fn keeps_the_heart_drawing_plane_parallel_and_preserves_resize_timing() {
        let mut observer = observer();
        let larger = (960, 840);
        observer.retarget(larger, observer.pose(0), 1);
        let halfway = 1 + APPROACH_NS / 2;
        assert!(observer.set_framing(HEART, halfway));
        assert_eq!(observer.duration_ns(), APPROACH_NS / 2);
        let pose = observer.pose(halfway);
        let (view, projection, _, forward) = observer.matrices(pose, larger);
        assert_eq!(forward, Vec3::Z);
        assert_eq!(pose.yaw_offset, 0.0);
        let center = (projection * view).project_point3(HEART.target);
        assert!(center.x.abs() < 1e-5 && center.y.abs() < 1e-5);
        assert!(!observer.set_framing(HEART, halfway + 1));
        assert!(observer.set_framing(NORMAL, 1 + APPROACH_NS));
        assert_eq!(observer.duration_ns(), 0);
    }

    #[test]
    fn repeated_resizes_keep_the_orbit_inside_its_envelope() {
        let mut observer = observer();
        observer.retarget((1600, 1000), observer.pose(0), 0);
        let visible = observer.pose(200_000_000);
        let second_resize = 340_000_000;
        observer.retarget((500, 400), visible, second_resize);
        assert_eq!(observer.pose(second_resize), visible);
        assert_eq!(observer.duration_ns(), RECEDE_NS);
        for step in 0..=100 {
            let now = second_resize + step * (RECEDE_NS / 100);
            assert!(observer.pose(now).yaw_offset.abs() <= ARC_LIMIT + 1e-6);
        }
        assert_eq!(observer.pose(second_resize + RECEDE_NS).yaw_offset, 0.0);
    }

    #[test]
    fn butterfly_departure_expands_upward_and_keeps_the_bottom_stationary() {
        let start = 50_000_000;
        let hold_until_ns = 5_700_000_000;
        for framing in [NORMAL, HEART] {
            let mut observer =
                Autobs::new(REFERENCE, framing, PIXELS_PER_UNIT, CameraPreset::FullPose);
            let parked = observer.pose(start);
            let before = observer.matrices(parked, REFERENCE);
            let clip_to_world = (before.1 * before.0).inverse();
            let bottom = clip_to_world.project_point3(Vec3::new(0.0, -1.0, 0.25));
            let old_top = clip_to_world.project_point3(Vec3::new(0.0, 1.0, 0.25));
            observer.butterfly_departure(parked, start, hold_until_ns);
            assert_eq!(observer.matrices(observer.pose(start), REFERENCE), before);

            for offset in [
                1,
                DEPARTURE_PULLBACK_NS / 2,
                DEPARTURE_PULLBACK_NS,
                hold_until_ns,
                hold_until_ns + DEPARTURE_RETURN_NS / 2,
            ] {
                let (view, projection, _, _) =
                    observer.matrices(observer.pose(start + offset), REFERENCE);
                let bottom_clip = (projection * view).project_point3(bottom);
                assert!(
                    (bottom_clip.y + 1.0).abs() < 1e-5,
                    "{offset}: {bottom_clip:?}"
                );
            }

            let expanded = observer.pose(start + DEPARTURE_PULLBACK_NS);
            assert_eq!(observer.pose(start + hold_until_ns), expanded);
            let (view, projection, eye, forward) = observer.matrices(expanded, REFERENCE);
            assert!(((projection * view).project_point3(old_top).y - 0.6).abs() < 1e-5);
            assert!((projection.x_axis.x / before.1.x_axis.x - 0.8).abs() < 1e-5);
            assert!(
                (eye - before.2 + forward * (parked.distance * DEPARTURE_ROOM)).length() < 1e-5
            );
            let returning = observer.pose(start + hold_until_ns + DEPARTURE_RETURN_NS / 2);
            assert!(returning.departure < expanded.departure && returning.departure > 0.0);
            let returned = observer.pose(start + hold_until_ns + DEPARTURE_RETURN_NS);
            assert_eq!(observer.matrices(returned, REFERENCE), before);
        }
    }

    #[test]
    fn butterfly_departure_composes_with_resize_and_does_not_stack() {
        let mut observer = observer();
        let first_hold_ns = 3_500_000_000;
        let next_hold_ns = 5_700_000_000;
        observer.butterfly_departure(observer.pose(0), 0, first_hold_ns);
        let next = first_hold_ns + DEPARTURE_RETURN_NS / 2;
        let visible = observer.pose(next);
        observer.retarget((950, 840), visible, next);
        assert_eq!(observer.pose(next), visible);
        observer.butterfly_departure(visible, next, next_hold_ns);
        assert_eq!(observer.pose(next), visible);
        assert_eq!(
            observer
                .pose(next + DEPARTURE_PULLBACK_NS)
                .departure_scale(),
            1.25
        );
        assert_eq!(observer.pose(next + next_hold_ns).departure_scale(), 1.25);
        let finished = next + next_hold_ns + DEPARTURE_RETURN_NS;
        assert_eq!(observer.pose(finished), observer.fitted_pose((950, 840)));
    }
}
