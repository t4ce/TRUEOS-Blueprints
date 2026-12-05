use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec2, Vec3};
use procedural_hair::{BackHair, BackHairLines, FOLLOWER_DRIFT_HZ, HairCurve, SunAngle};
use trueos::{
    clock,
    vgpu::{Device, RetainedCamera, Ui4Surface},
};

use super::{
    SECOND_NS, back_hair,
    body_tint::{self, BodyTint},
    butterfly::Butterfly,
    camera_projection::{is_perspective, project},
    clothes::{Clothes, Garment},
    dance::Dance,
    dress::{self, Dress},
    ear_buttons::EarButtons,
    eye_highlight_curves::{self, EyeHighlightCurves, Stroke},
    eye_lash_triangles::{self, EyeLashTriangles},
    eye_motion::{EyeMotion, GAZE_TRANSITION, GazeMode},
    eye_rim_tint::{self, EyeRimTint},
    eye_sprite::{self, EyeSprite},
    face_expressions::FaceExpressions,
    face_lighting, face_star_uvs,
    face_stars::{self, FaceStars},
    face_texture::{self, FaceTexture},
    fire_light::FireLight,
    floor, floor_material,
    foot_contact::FootProbe,
    glass,
    hair_crosses::{self, HairCrosses},
    hair_stars::{self, HairStars},
    hairband::{self, Hairband},
    hand_contact::HandProbe,
    hybrid_skin::{HybridSkin, POSITION_BYTES},
    lico_graph::{DanceClueSnapshot, Observer},
    light_sword,
    light_sword_pose::LightSwordPose,
    lighting_shadow::Shadow,
    live_butterfly::{self, BUTTERFLIES_PER_SKETCH, Birth, FlightLight, LiveButterfly},
    locomotion::{self, Locomotion},
    metal_wire,
    mouth_motion::MouthMotion,
    outline_level::OFF_LEVEL,
    poke_ball,
    pupil::{self, Stage},
    reel::{GROUND_Y, PlacedPose, Reel},
    reel_draw::{PackedSkinDraw, ReelDraw, VERTEX_BYTES},
    reel_hair::{LiveHair, Reset as HairReset},
    report,
    saiyajin_aura::{self, Aura},
    saiyajin_cloud,
    saiyajin_pose::SaiyajinPose,
    saiyajin_ride,
    singularity::{Prop as SingularityProp, Scene as SingularityScene},
    skin_contour::SkinContour,
    skin_study::{self, Lighting, Material},
    skirt_heart,
    sky_controls::LightingExperiments,
    sky_light::{Key, Levels, SkyLight},
    sky_palette, vector_sphere,
    window_light::{self, WindowLight},
};
use crate::{
    EyeStyle,
    animation::{Animation, RigPose},
    autobs::{
        Bounds, CameraLens, Framing, ObserverPose, SAIYAJIN_BACKDROP_CUE_NS, SAIYAJIN_ORBIT_NS,
    },
    cutout::Cutout,
    hair_body::{BodyBack, upper_body_pose},
    light,
    mesh::{Mesh, NAIL_OUTLINE_VERTICES, body_contact_index_count, white_nail_rim_step},
    short_hair::ShortHair,
    short_hair_texture,
    speech_mouth::MouthShape,
    speech_playback::SpeechPlayback,
};

const LIGHT_SIZE: usize = skin_study::SIZE;
const LIGHT_ROW: usize = floor_material::SWATCH_ROWS;
const EYE_RIM_COLUMN: usize = body_tint::BELLY_TILE_EXTENT[0] + 1;
const BODY_TINT_COLUMN: usize = EYE_RIM_COLUMN + eye_rim_tint::WIDTH + 1;
const EYE_ROW: usize = LIGHT_ROW + eye_sprite::SIZE;
const SKY_COLUMN: usize = 0;
const SPARK_COLUMN: usize = SKY_COLUMN + sky_palette::WIDTH;
const SPARK_SIZE: usize = 8;
const DRESS_FIREFLY_COLUMN: usize = SPARK_COLUMN + SPARK_SIZE;
const SCALP_COLUMN: usize = DRESS_FIREFLY_COLUMN + sky_palette::WIDTH;
const BAND_COLOR_COLUMN: usize = SCALP_COLUMN + sky_palette::WIDTH;
const CURL_ACCENT_COLUMN: usize = BAND_COLOR_COLUMN + sky_palette::WIDTH;
const SPARK_SCREEN_SCALE: f32 = 4.0;
const SPARK_EDGE: [Vec2; 8] = [
    Vec2::X,
    Vec2::new(0.24, 0.24),
    Vec2::Y,
    Vec2::new(-0.24, 0.24),
    Vec2::NEG_X,
    Vec2::new(-0.24, -0.24),
    Vec2::NEG_Y,
    Vec2::new(0.24, -0.24),
];
const SPARK_VERTICES: usize = 1 + SPARK_EDGE.len();
const SPARK_INDICES: usize = 3 * SPARK_EDGE.len();
const HAIRBAND_ROW: usize = EYE_ROW + sky_palette::HEIGHT + 1;
const SKIN_CONTOUR_COLUMN: usize = ATLAS_WIDTHS[0] - 1;
const CROSS_COLUMN: usize = hairband::WIDTH + 1;
const BODY_MARKS_COLUMN: usize = CROSS_COLUMN + metal_wire::RAMP_WIDTH + 1;
const ACCESSORY_COLOR_ROW: usize = HAIRBAND_ROW + hairband::HEIGHT;
const CROSS_COLOR_COLUMNS: [usize; 2] = [0, sky_palette::WIDTH];
const WHITE_COLOR_COLUMN: usize = 2 * sky_palette::WIDTH;
const NAVY_COLOR_COLUMN: usize = WHITE_COLOR_COLUMN + sky_palette::WIDTH;
const POKE_BALL_COLOR_COLUMN: usize = NAVY_COLOR_COLUMN + sky_palette::WIDTH;
const VECTOR_SPHERE_RED_COLUMN: usize = ATLAS_WIDTHS[0] - sky_palette::WIDTH;
const CONTACT_ROW: usize = ACCESSORY_COLOR_ROW + sky_palette::HEIGHT;
const HAIR_PALETTE_COLUMN: usize = BODY_MARKS_COLUMN;
const HAIR_PALETTE_ROW: usize = HAIRBAND_ROW + body_tint::MARKS_EXTENT[1] + 1;
const SHORT_HAIR_COLOR_COLUMN: usize = HAIR_PALETTE_COLUMN + back_hair::LIVE_PALETTE_WIDTH + 1;
const SHORT_HAIR_COLOR_ROW: usize = HAIR_PALETTE_ROW + 1;
// Keep the cast tiles together in the free rows below the hair palettes.
const EYE_CAST_ROW: usize = 303;
const EYE_CAST_COLUMNS: [usize; 2] = [CROSS_COLUMN, CROSS_COLUMN + eye_sprite::SIZE + 1];
const DRESS_COLUMN: usize = (WINDOW_EMITTER_SLOT + 1) * 4;
const HEART_METAL_ROW: usize = 1;
const STAR_METAL_ROW: usize = 2;
const FACE_STAR_COLUMN: usize = ATLAS_WIDTHS[0] - face_stars::COLORS.len();
const ORAL_MATERIAL_ROW: usize = 3;
const MOUTH_COLOR_COLUMN: usize = DRESS_COLUMN;
const TEETH_COLOR_COLUMN: usize = MOUTH_COLOR_COLUMN + LIGHT_SIZE;
const TEETH_ROUGHNESS: f32 = 0.44;
const DRESS_ROUGHNESS: f32 = 0.55;
const DRESS_PROJECTION_PEAK: f32 = 1.12;
const ATLAS_HEIGHT: usize = 512 + hairband::HEIGHT;
const MAX_ATLAS_WIDTH: usize = 1024;
const HAIR_TEXTURE_ROW: usize = ATLAS_HEIGHT;
const TEXTURED_ATLAS_HEIGHT: usize = HAIR_TEXTURE_ROW + short_hair_texture::HEIGHT;
const TEXTURED_ATLAS_WIDTHS: [usize; 1] = [short_hair_texture::WIDTH];
const ATLAS_WIDTHS: [usize; 2] = [576, MAX_ATLAS_WIDTH];
const AURA_COLUMN: usize = ATLAS_WIDTHS[0];
const CLOUD_ROW: usize = saiyajin_aura::HEIGHT;
const FACE_ATLAS_HEIGHT: usize = HAIR_TEXTURE_ROW + face_texture::ATLAS_ROWS;
const AURA_ATLAS_WIDTHS: [usize; 2] = [AURA_COLUMN + saiyajin_aura::WIDTH, MAX_ATLAS_WIDTH];
const MODE_BLEND_NS: u64 = 400_000_000;
const SAIYAJIN_POWER_RAMP_NS: u64 = 700_000_000;
const SAIYAJIN_SKIRT_NS: u64 = 400_000_000;
const BUTTERFLY_HOLD_NS: u64 = 800_000_000;
// Reserve nine groups for consecutive sketches with overlapping flights.
const MAX_LIVE_BUTTERFLIES: usize = 9 * BUTTERFLIES_PER_SKETCH;
const SKETCH_OUTLINE_SLOT: usize = floor_material::SWATCH_COUNT;
const LIVE_FILL_SLOT: usize = SKETCH_OUTLINE_SLOT + 1;
const LIVE_OUTLINE_SLOT: usize = LIVE_FILL_SLOT + MAX_LIVE_BUTTERFLIES;
const SWORD_HILT_SLOT: usize = LIVE_OUTLINE_SLOT + MAX_LIVE_BUTTERFLIES;
const SWORD_BLADE_SLOT: usize = SWORD_HILT_SLOT + 1;
const WINDOW_PANEL_SLOT: usize = SWORD_BLADE_SLOT + 1;
const WINDOW_EMITTER_SLOT: usize = WINDOW_PANEL_SLOT + 1;
const LIVE_VERTICES: usize = MAX_LIVE_BUTTERFLIES * 3 * live_butterfly::MAX_TRIANGLES;
const FIREFLY_DEPTH_TRAVEL: f32 = 1.6;
const SUN_SWEEP_TRAVERSE_SECONDS: f64 = 4.0;
const SWORD_FLOOR_POINT: Vec3 = Vec3::new(0.35, GROUND_Y, -0.36);
const SWORD_FRAMING: Framing = Framing {
    target: Vec3::new(0.06, 0.89, -0.12),
    half_span: [0.72, 0.95],
    front_on: false,
};

const _: () = assert!(LIGHT_ROW + eye_rim_tint::HEIGHT <= EYE_ROW);
const _: () = assert!(CURL_ACCENT_COLUMN + sky_palette::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(saiyajin_cloud::WIDTH <= saiyajin_aura::WIDTH);
const _: () = assert!(DRESS_COLUMN + light::DIFFUSE_WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(NAVY_COLOR_COLUMN + sky_palette::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(DRESS_COLUMN + metal_wire::RAMP_WIDTH <= SKIN_CONTOUR_COLUMN);
const _: () = assert!(DRESS_COLUMN + metal_wire::RAMP_WIDTH <= FACE_STAR_COLUMN);
const _: () = assert!(SKIN_CONTOUR_COLUMN < TEXTURED_ATLAS_WIDTHS[0]);
const _: () = assert!(HEART_METAL_ROW < LIGHT_ROW);
const _: () = assert!(STAR_METAL_ROW < LIGHT_ROW);
const _: () = assert!(ORAL_MATERIAL_ROW < LIGHT_ROW);
const _: () = assert!(TEETH_COLOR_COLUMN + LIGHT_SIZE <= SKIN_CONTOUR_COLUMN);
const _: () = assert!(BODY_TINT_COLUMN + body_tint::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(LIGHT_ROW + body_tint::HEIGHT <= EYE_ROW);
const _: () = assert!(body_tint::BELLY_TILE_EXTENT[0] <= LIGHT_SIZE + 1);
const _: () = assert!(LIGHT_ROW + body_tint::BELLY_TILE_EXTENT[1] <= EYE_ROW);
const _: () = assert!(BODY_MARKS_COLUMN + body_tint::MARKS_EXTENT[0] <= ATLAS_WIDTHS[0]);
const _: () = assert!(HAIRBAND_ROW + body_tint::MARKS_EXTENT[1] <= CONTACT_ROW);
const _: () = assert!(HAIR_PALETTE_ROW + back_hair::LIVE_PALETTE_HEIGHT <= CONTACT_ROW);
const _: () = assert!(SHORT_HAIR_COLOR_COLUMN + back_hair::SHORT_COLOR_WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(EYE_CAST_ROW >= HAIR_PALETTE_ROW + back_hair::LIVE_PALETTE_HEIGHT);
const _: () = assert!(EYE_CAST_ROW > SHORT_HAIR_COLOR_ROW);
const _: () = assert!(EYE_CAST_ROW + eye_sprite::SIZE <= CONTACT_ROW);
const _: () = assert!(EYE_CAST_COLUMNS[1] + eye_sprite::SIZE <= ATLAS_WIDTHS[0]);
const _: () = assert!(SPARK_COLUMN + SPARK_SIZE <= ATLAS_WIDTHS[0]);
const _: () = assert!(DRESS_FIREFLY_COLUMN + sky_palette::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!(EYE_ROW + SPARK_SIZE <= HAIRBAND_ROW);
const _: () = assert!(EYE_ROW + sky_palette::HEIGHT <= HAIRBAND_ROW);
const _: () = assert!(hairband::WIDTH <= ATLAS_WIDTHS[0]);
const _: () = assert!((LIVE_OUTLINE_SLOT + MAX_LIVE_BUTTERFLIES) * 4 <= ATLAS_WIDTHS[0]);
const _: () = assert!(AURA_COLUMN >= SPARK_COLUMN + SPARK_SIZE);
const _: () = assert!(AURA_COLUMN >= BODY_TINT_COLUMN + body_tint::WIDTH);
const _: () = assert!(AURA_COLUMN >= DRESS_COLUMN + light::DIFFUSE_WIDTH);
const _: () = assert!(CLOUD_ROW + saiyajin_cloud::HEIGHT <= CONTACT_ROW);
const _: () = assert!(saiyajin_cloud::WIDTH <= saiyajin_aura::WIDTH);
const _: () = assert!(AURA_ATLAS_WIDTHS[0] <= MAX_ATLAS_WIDTH);
const _: () = assert!(short_hair_texture::WIDTH == MAX_ATLAS_WIDTH);
const _: () = assert!(TEXTURED_ATLAS_HEIGHT <= 4096);
const _: () = assert!(FACE_ATLAS_HEIGHT <= 4096 && face_texture::ATLAS_WIDTH <= 4096);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FireflyPhase {
    Idle,
    Drawing,
    Following,
}

impl FireflyPhase {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Drawing => "drawing",
            Self::Following => "following",
        }
    }
}

#[derive(Clone, Copy)]
struct Firefly {
    position: Vec3,
    colors: [[u8; 3]; 2],
    phase: f32,
    gain: f32,
    mix: f32,
    state: FireflyPhase,
}

impl Firefly {
    fn flying(
        light: FlightLight,
        viewport: (u32, u32),
        camera: RetainedCamera,
        avatar_center: Vec3,
        back: Vec3,
    ) -> Self {
        let size = Vec2::new(viewport.0 as f32, viewport.1 as f32);
        let xy = 2.0 * light.center / size - Vec2::ONE;
        let projection = Mat4::from_cols_array(&camera.view_projection);
        let inverse = Mat4::from_cols_array(&camera.inverse_view_projection);
        // The wings' clip depth is a layering value. Keep the projected light
        // just in front of the avatar and use recession for the distance fade.
        let toward_camera = back * (0.48 - 0.20 * light.recession);
        let position = if is_perspective(projection) {
            let [x, y, z, near] = camera.position_near;
            let front = avatar_center + toward_camera;
            let depth = (Vec3::new(x, y, z) - front).dot(back);
            let front = front - back * (near + 0.02 - depth).max(0.0);
            inverse.project_point3(xy.extend(project(projection, front).z))
        } else {
            let avatar_depth = project(projection, avatar_center).z;
            inverse.transform_point3(xy.extend(avatar_depth)) + toward_camera
        };
        let distance = position.distance(avatar_center) + FIREFLY_DEPTH_TRAVEL * light.recession;
        let beyond = (distance - 0.65).max(0.0);
        let settle = (light.recession * 5.0).min(1.0);
        let gain = 1.0 - settle * 0.5 * beyond / (0.6 + beyond);
        Self {
            position,
            colors: light.colors,
            phase: light.phase,
            gain,
            mix: 1.0,
            state: FireflyPhase::Following,
        }
    }

    fn select(flight: Option<Self>, drawing: Option<Self>) -> Option<Self> {
        match (flight, drawing) {
            (Some(previous), Some(next)) => {
                // Interpolate one emitter when a new drawing takes over.
                let weight = next.mix;
                let colors = std::array::from_fn(|color| {
                    std::array::from_fn(|channel| {
                        let from = f32::from(previous.colors[color][channel]);
                        let to = f32::from(next.colors[color][channel]);
                        (from + (to - from) * weight).round() as u8
                    })
                });
                let phase_delta = (next.phase - previous.phase + 0.5).rem_euclid(1.0) - 0.5;
                Some(Self {
                    position: previous.position.lerp(next.position, weight),
                    colors,
                    phase: previous.phase + phase_delta * weight,
                    gain: previous.gain + (next.gain - previous.gain) * weight,
                    mix: 1.0,
                    state: next.state,
                })
            }
            (flight, drawing) => drawing.or(flight),
        }
    }
}

fn roll_butterfly() -> u32 {
    trueos::rng::u64() as u32
}

pub(super) enum Motion {
    Reel(Reel),
    Still(Animation),
    Plask(Animation),
    Butterfly {
        variants: Box<[Butterfly; 2]>,
        artwork: usize,
    },
}

impl Motion {
    pub(super) fn butterflies(glb: &[u8], body_end: usize) -> Result<Self> {
        Ok(Self::Butterfly {
            variants: Box::new([
                Butterfly::new(glb, &super::MATERIALS, body_end, 0)?,
                Butterfly::new(glb, &super::MATERIALS, body_end, 1)?,
            ]),
            artwork: 0,
        })
    }

    fn select_butterfly(&mut self, seed: u32) {
        if let Self::Butterfly { artwork, .. } = self {
            *artwork = live_butterfly::artwork(seed);
        }
    }

    fn stroke_capacity(&self) -> (usize, usize) {
        let Self::Butterfly { variants, .. } = self else {
            return (0, 0);
        };
        variants
            .iter()
            .fold((0, 0), |(max_pairs, max_indices), butterfly| {
                let (pairs, indices) = butterfly.strokes(butterfly.frame_count() - 1).fold(
                    (0, 0),
                    |(pairs, indices), stroke| {
                        (
                            pairs + stroke.len(),
                            indices + stroke.len().saturating_sub(1) * 6,
                        )
                    },
                );
                (max_pairs.max(pairs), max_indices.max(indices))
            })
    }

    fn frame_count(&self) -> usize {
        match self {
            Self::Reel(reel) => reel.frame_count(),
            Self::Still(_) => 1,
            Self::Plask(rig) => (rig.plask_loop_duration() * super::HZ as f32).ceil() as usize,
            Self::Butterfly { variants, artwork } => variants[*artwork].frame_count(),
        }
    }

    fn frame(&self, tick: usize) -> usize {
        match self {
            Self::Reel(reel) => reel.frame(tick),
            Self::Plask(_) => tick % self.frame_count(),
            Self::Butterfly { .. } => tick.min(self.frame_count() - 1),
            Self::Still(_) => 0,
        }
    }

    fn phase(&self, frame: usize) -> &'static str {
        match self {
            Self::Reel(reel) => reel.phase(frame),
            Self::Still(_) => "Still",
            Self::Plask(_) => "Plask loop",
            Self::Butterfly { variants, artwork } => variants[*artwork].phase(frame),
        }
    }

    fn pupil_stage(&self, frame: usize) -> Stage {
        match self {
            Self::Reel(reel) => reel.pupil_stage(frame),
            Self::Still(_) | Self::Plask(_) => Stage::Neutral,
            Self::Butterfly { variants, artwork } => variants[*artwork].pupil_stage(frame),
        }
    }

    fn strokes(&self, frame: usize) -> impl Iterator<Item = &[[Vec3; 2]]> {
        let butterfly = match self {
            Self::Butterfly { variants, artwork } => Some(&variants[*artwork]),
            _ => None,
        };
        butterfly
            .into_iter()
            .flat_map(move |butterfly| butterfly.strokes(frame))
    }

    fn birth(&self, frame: usize, camera: RetainedCamera, viewport: (u32, u32)) -> Option<Birth> {
        match self {
            Self::Butterfly { variants, artwork } => variants[*artwork].birth(
                frame,
                Mat4::from_cols_array(&camera.view_projection),
                viewport,
            ),
            _ => None,
        }
    }

    fn drawing_light(&self, frame: usize) -> Option<(Vec3, f32)> {
        match self {
            Self::Butterfly { variants, artwork } => variants[*artwork].drawing_light(frame),
            _ => None,
        }
    }

    fn ink_tip(&self, frame: usize) -> Option<Vec3> {
        match self {
            Self::Butterfly { variants, artwork } => variants[*artwork].ink_tip(frame),
            _ => None,
        }
    }

    fn sample(&mut self, frame: usize) -> Result<PlacedPose<'_>> {
        match self {
            Self::Reel(reel) => reel.sample(frame),
            Self::Butterfly { variants, artwork } => variants[*artwork].sample(frame),
            Self::Still(rig) => {
                rig.apply(0.0);
                Self::sample_rig(rig)
            }
            Self::Plask(rig) => {
                rig.apply_plask_loop(frame as f32 / super::HZ as f32);
                Self::sample_rig(rig)
            }
        }
    }

    fn sample_rig(rig: &mut Animation) -> Result<PlacedPose<'_>> {
        let head_from_bind = rig.head_from_bind().context("missing pose head joint")?;
        let body_yaw = rig.body_yaw().context("missing pose hips joint")?;
        let pose = rig.skin();
        Ok(PlacedPose {
            positions: pose.positions,
            normals: pose.normals,
            head_from_bind,
            body_yaw,
            joint_world: pose.joint_world,
            world_offset: Vec3::ZERO,
        })
    }

    fn apply_bind_normals(&mut self, section: usize, normals: &[[f32; 3]]) -> Result<()> {
        match self {
            Self::Reel(reel) => reel.apply_bind_normals(section, normals),
            Self::Still(rig) | Self::Plask(rig) => rig.apply_bind_normals(section, normals),
            Self::Butterfly { variants, .. } => variants
                .iter_mut()
                .try_for_each(|butterfly| butterfly.apply_bind_normals(section, normals)),
        }
    }
}

#[derive(Default)]
struct PlaybackClock {
    changed_ns: u64,
    reel_elapsed_ns: u64,
    paused: bool,
}

impl PlaybackClock {
    fn select(&mut self, paused: bool, elapsed_ns: u64) {
        if self.paused == paused {
            return;
        }
        if paused {
            self.reel_elapsed_ns = self.motion_time(elapsed_ns);
        }
        self.changed_ns = elapsed_ns;
        self.paused = paused;
    }

    fn motion_time(&self, elapsed_ns: u64) -> u64 {
        if self.paused {
            self.reel_elapsed_ns
        } else {
            self.reel_elapsed_ns + elapsed_ns.saturating_sub(self.changed_ns)
        }
    }
}

fn skin_materials(motion: &Motion, mesh: &Mesh) -> Result<Vec<Material>> {
    let mut materials = Vec::with_capacity(mesh.material_vertices[1].end);
    for (section, range) in mesh.material_vertices[..2].iter().enumerate() {
        let start = materials.len();
        match motion {
            Motion::Reel(reel) => materials.extend(reel.bind_positions(section).map(Material::at)),
            Motion::Still(rig) | Motion::Plask(rig) => {
                materials.extend(rig.bind_positions(section).map(Material::at));
            }
            Motion::Butterfly { variants, artwork } => {
                materials.extend(variants[*artwork].bind_positions(section).map(Material::at))
            }
        }
        ensure!(
            start == range.start && materials.len() == range.end,
            "skin study rig changed"
        );
    }
    Ok(materials)
}

struct Saiyajin {
    started_ns: u64,
    from: RigPose,
    temporary_socks: bool,
    wind: Option<back_hair::SaiyajinWind>,
}

struct SaiyajinReturn {
    started_ns: u64,
    power: f32,
    skirt: f32,
    wind: Vec3,
    aura_started_ns: Option<u64>,
    aura_gain: f32,
}

fn ramp(now_ns: u64, started_ns: u64, duration_ns: u64) -> f32 {
    let t = (now_ns.saturating_sub(started_ns) as f32 / duration_ns as f32).min(1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) struct HairFocus {
    pub(super) span: [Vec3; 2],
    pub(super) rear: Vec3,
}

struct PlaskLoop {
    motion: Motion,
    framing: Framing,
    started_ns: Option<u64>,
}

struct LightSwordScene {
    started_ns: u64,
    from: RigPose,
}

pub(super) struct Preview<'a> {
    mesh: &'a Mesh,
    motion: Motion,
    plask: Option<PlaskLoop>,
    butterfly: Option<Motion>,
    motion_framing: Framing,
    dance_framing: Framing,
    portrait_hips: usize,
    portrait_target: Vec3,
    staged_portrait_target: Vec3,
    butterfly_started_ns: Option<u64>,
    sketch_seed: Option<u32>,
    first_butterfly_spawned: bool,
    live_butterflies: Vec<LiveButterfly>,
    firefly_owner: Option<u64>,
    firefly_phase: FireflyPhase,
    lico: Option<(Dance, Observer)>,
    dance_clue: Option<Arc<DanceClueSnapshot>>,
    clock: PlaybackClock,
    blend_rig: Animation,
    displayed_pose: RigPose,
    transition: Option<(u64, RigPose)>,
    locomotion: Locomotion,
    locomotion_started_ns: Option<u64>,
    locomotion_target: RigPose,
    light_sword_pose: LightSwordPose,
    light_sword: Option<LightSwordScene>,
    singularity: Option<SingularityScene>,
    poke_ball: poke_ball::Mesh,
    saiyajin_pose: SaiyajinPose,
    saiyajin: Option<Saiyajin>,
    saiyajin_return: Option<SaiyajinReturn>,
    aura: Aura,
    lifted_positions: Vec<[f32; 3]>,
    draw: ReelDraw,
    live_skin: Option<HybridSkin>,
    face_texture: Option<FaceTexture>,
    lighting_shadow: Option<Shadow>,
    lighting_experiments: LightingExperiments,
    source_vertices: Vec<usize>,
    back_hair_skin_start: usize,
    nail_outlines: Vec<[usize; NAIL_OUTLINE_VERTICES]>,
    skin_uvs: Vec<[f32; 2]>,
    body_tint: BodyTint,
    eye_rim_tint: EyeRimTint,
    material_slots: Vec<Option<usize>>,
    hairband: Hairband,
    hair_crosses: HairCrosses,
    hair_stars: HairStars,
    ear_buttons: EarButtons,
    short_hair: ShortHair,
    hair_cutout: Cutout,
    hair_texture_enabled: bool,
    eye_curves: EyeHighlightCurves,
    lash_triangles: EyeLashTriangles,
    face_stars: FaceStars,
    iris: EyeSprite,
    eyes: EyeMotion,
    mouth: MouthMotion,
    speech: SpeechPlayback,
    expressions: FaceExpressions,
    pupil: pupil::Transition,
    hair_enabled: bool,
    upper_body_bind: Option<(usize, Mat4)>,
    hair: LiveHair,
    drape: Vec<HairCurve>,
    hair_lines: BackHairLines,
    previous_pose: Option<usize>,
    feet: FootProbe,
    hands: HandProbe,
    contacts: floor::Atlas,
    skin_materials: Option<Vec<Material>>,
    skin_contours: [SkinContour; 2],
    sky_palette: sky_palette::Palette,
    scalp_palette: sky_palette::Palette,
    curl_accent_palette: sky_palette::Palette,
    band_palette: sky_palette::Palette,
    cross_palettes: [sky_palette::Palette; 2],
    white_palette: sky_palette::Palette,
    navy_palette: sky_palette::Palette,
    poke_ball_palettes: Vec<sky_palette::Palette>,
    vector_sphere_red: sky_palette::Palette,
    dress: Dress,
    dress_ramp: Vec<u8>,
    dress_firefly_palette: sky_palette::Palette,
    heart_metal_ramp: [[u8; 4]; metal_wire::RAMP_WIDTH],
    star_metal_ramp: [[u8; 4]; metal_wire::RAMP_WIDTH],
    mouth_ramp: Vec<u8>,
    teeth_ramp: Vec<u8>,
    dress_visible: bool,
    clothes: Clothes,
    vertices: Vec<u8>,
    indices: Vec<u8>,
    geometry_index_bytes: usize,
    geometry_vertices: u32,
    texture: Vec<u8>,
}

impl<'a> Preview<'a> {
    pub(super) async fn new(
        device: Device,
        mesh: &'a Mesh,
        mut motion: Motion,
        glb: &[u8],
        studying_skin: bool,
        eyes: EyeStyle,
        hair_cutout: Cutout,
    ) -> Result<Self> {
        let is_butterfly = matches!(&motion, Motion::Butterfly { .. });
        let sketch_seed = is_butterfly.then(roll_butterfly);
        if let Some(seed) = sketch_seed {
            motion.select_butterfly(seed);
        }
        let mut butterfly = (!is_butterfly)
            .then(|| Motion::butterflies(glb, mesh.material_vertices[1].end))
            .transpose()?;
        let mut dance = (!is_butterfly)
            .then(|| Dance::new(glb, &super::MATERIALS))
            .transpose()?;
        let mut plask = (!is_butterfly)
            .then(|| Animation::plask(glb, &super::MATERIALS).map(Motion::Plask))
            .transpose()?;
        let mut blend_rig = Animation::procedural(glb, &super::MATERIALS)?;
        let light_sword_pose = LightSwordPose::new(glb, &mut blend_rig)?;
        let locomotion = Locomotion::new(glb, &mut blend_rig)?;
        let mut saiyajin_pose = SaiyajinPose::new(glb)?;
        let portrait_hips = blend_rig
            .hips_joint()
            .context("missing portrait hips joint")?;
        super::apply_normal_maps(glb, !studying_skin, |section, normals| {
            motion.apply_bind_normals(section, normals)?;
            if let Some(butterfly) = &mut butterfly {
                butterfly.apply_bind_normals(section, normals)?;
            }
            if let Some(dance) = &mut dance {
                dance.apply_bind_normals(section, normals)?;
            }
            if let Some(plask) = &mut plask {
                plask.apply_bind_normals(section, normals)?;
            }
            blend_rig.apply_bind_normals(section, normals)
        })
        .await?;
        let body_start = mesh.material_vertices[1].start;
        if let Motion::Reel(reel) = &mut motion {
            reel.enable_opening_hips(glb, mesh.material_vertices[1].clone())?;
        }
        let feet = FootProbe::new(glb, body_start)?;
        let hands = HandProbe::new(glb, body_start)?;
        let face_texture = match FaceTexture::new(glb, mesh.material_vertices[0].clone()) {
            Ok(texture) => Some(texture),
            Err(error) => {
                report(format_args!(
                    "avatar authored face texture unavailable: {error:#}"
                ));
                None
            }
        };
        let eye_curves = EyeHighlightCurves::new()?;
        let lash_triangles = EyeLashTriangles::new(blend_rig.bind_positions(0))?;
        let face_stars = FaceStars::new(blend_rig.bind_positions(0))?;
        let iris = EyeSprite::load(eyes, blend_rig.bind_positions(0)).await?;
        let eyes = EyeMotion::new(
            mesh.material_vertices[0].clone(),
            mesh.material_vertices[3].clone(),
            trueos::rng::u64() ^ clock::monotonic_nanos(),
        )?;
        let mouth = MouthMotion::new(
            mesh.material_vertices[0].clone(),
            mesh.material_vertices[3].clone(),
        )?;
        let expressions = FaceExpressions::new(
            mesh.material_vertices[0].clone(),
            mesh.material_vertices[3].clone(),
            blend_rig.bind_positions(0),
            trueos::rng::u64(),
        )?;
        let body_tint = BodyTint::load(
            glb,
            mesh,
            [0, LIGHT_ROW],
            [BODY_TINT_COLUMN, LIGHT_ROW],
            [BODY_MARKS_COLUMN, HAIRBAND_ROW],
        )
        .await?;
        let eye_rim_tint = EyeRimTint::new(
            glb,
            mesh.material_vertices[0].clone(),
            mesh.material_triangles[0].clone(),
        )?;
        let hairband = Hairband::load(glb, mesh).await?;
        let hair_stars =
            HairStars::new(blend_rig.bind_positions(2), mesh.material_vertices[2].start)?;
        let ear_buttons = EarButtons::new()?;
        let hair_crosses =
            HairCrosses::new(blend_rig.bind_positions(2), mesh.material_vertices[2].start)?;
        let short_hair = ShortHair::new(glb, mesh.material_vertices[2].clone())?;
        let dress = Dress::load().await?;
        let (mut source_vertices, mut compact_indices, [back_hair_skin_start, nail_start]) =
            mesh.compact_vertices(true);
        let nail_outlines = mesh.white_nail_outlines()?;
        let nail_triangles = mesh.white_nail_triangles();
        let skin_contours = std::array::from_fn(|section| {
            let first_vertex = mesh.material_vertices[section].start;
            let positions: Vec<_> = blend_rig.bind_positions(section).collect();
            let mut triangles = mesh.material_triangles[section].clone();
            if section == 1 && !nail_triangles.is_empty() {
                triangles.end = nail_triangles.start;
            }
            SkinContour::new(&mesh.indices.as_chunks::<3>().0[triangles], |index| {
                positions[index as usize - first_vertex]
            })
        });
        source_vertices.truncate(nail_start);
        body_tint.remap_indices(&mut compact_indices, u32::try_from(source_vertices.len())?);
        let eye_rim_base = source_vertices.len() + body_tint.vertex_count();
        eye_rim_tint.remap_indices(&mut compact_indices, u32::try_from(eye_rim_base)?);
        // Static and baked views keep the full fans. The live draw inserts
        // each adaptive fan after the fixed avatar indices.
        compact_indices.drain(nail_triangles.start * 3..nail_triangles.end * 3);
        let hair_cutout_base = eye_rim_base + eye_rim_tint.vertex_count();
        let eye_base = hair_cutout_base + hair_cutout.len();
        let lash_base = eye_base + eye_sprite::VERTEX_COUNT as usize;
        let face_star_base = lash_base + eye_lash_triangles::VERTEX_COUNT as usize;
        let hairband_base = face_star_base + face_stars::VERTEX_COUNT as usize;
        let star_base = hairband_base + hairband.len();
        let ear_button_base = star_base + hair_stars.vertex_count();
        let cross_base = ear_button_base + ear_buttons.vertex_count();
        let eye_curves_base = u32::try_from(cross_base + hair_crosses.vertex_count())?;
        let geometry_vertices = eye_curves_base + eye_highlight_curves::VERTEX_COUNT;
        let skin_materials = studying_skin
            .then(|| skin_materials(&motion, mesh))
            .transpose()?;
        let gesture = butterfly.as_ref().unwrap_or(&motion);
        let (stroke_pairs, stroke_indices) = gesture.stroke_capacity();
        let motion_framing = frame_motion(&mut motion, &source_vertices, &hairband)?;
        let plask = plask
            .map(|mut motion| -> Result<_> {
                let framing = frame_motion(&mut motion, &source_vertices, &hairband)?;
                Ok(PlaskLoop {
                    motion,
                    framing,
                    started_ns: None,
                })
            })
            .transpose()?;
        let has_greeting = matches!(motion, Motion::Reel(_));
        let initial = motion.sample(0)?;
        if has_greeting {
            saiyajin_pose.set_cloud_seat(&initial, &feet);
        }
        let portrait_target = portrait_focus(&initial, portrait_hips);
        let body_triangles = mesh.material_triangles[1].clone();
        let body_indices = mesh.indices[body_triangles.start * 3..body_triangles.end * 3]
            .iter()
            .take(body_contact_index_count(glb))
            .map(|&index| index - body_start as u32)
            .collect::<Vec<_>>();
        let upper_body_bind = blend_rig.upper_body_bind();
        let mut body = BodyBack::default();
        body.update(
            &initial.positions[mesh.material_vertices[1].clone()],
            &body_indices,
            initial.body_yaw,
            upper_body_pose(upper_body_bind, initial.joint_world, initial.world_offset),
        );
        let mut hair = BackHair::new_with_body(initial.head_from_bind, initial.body_yaw)?;
        let strand_count = hair.guide_count();
        back_hair::settle(&mut hair, initial.head_from_bind, initial.body_yaw, &body);
        let hair = LiveHair::new(hair, body, body_indices);
        let clothes = Clothes::new(
            mesh,
            blend_rig.bind_positions(1).collect(),
            &compact_indices,
            geometry_vertices,
        );
        let poke_ball = poke_ball::Mesh::load()?;
        ensure!(
            POKE_BALL_COLOR_COLUMN + poke_ball.colors.len() * sky_palette::WIDTH
                <= VECTOR_SPHERE_RED_COLUMN,
            "Poké Ball color palettes exceed the accessory atlas",
        );
        let poke_ball_palettes = poke_ball
            .colors
            .iter()
            .copied()
            .map(sky_palette::Palette::for_surface)
            .collect();
        let vertex_count = geometry_vertices as usize
            + nail_outlines.len() * NAIL_OUTLINE_VERTICES
            + strand_count * back_hair::LIVE_VERTICES_PER_GUIDE
            + clothes.vertex_capacity()
            + dress.vertex_count()
            + dress.heart().vertex_count()
            + 4 * floor::CONTACTS
            + 2 * stroke_pairs
            + SPARK_VERTICES
            + poke_ball.vertices.len().max(glass::VERTEX_CAPACITY)
            + vector_sphere::VERTEX_CAPACITY
            + light_sword::VERTEX_CAPACITY
            + window_light::VERTEX_CAPACITY
            + 8 // Aura and cloud billboards.
            + 8 // Cinematic aperture masks.
            + LIVE_VERTICES
            + skin_contours.iter().map(SkinContour::vertex_capacity).sum::<usize>();
        let transient_indices = floor::CONTACTS * 6
            + nail_triangles.len() * 3
            + clothes.index_capacity()
            + strand_count * back_hair::LIVE_INDICES_PER_GUIDE
            + stroke_indices
            + SPARK_INDICES
            + poke_ball.indices.len().max(glass::VERTEX_CAPACITY)
            + vector_sphere::VERTEX_CAPACITY / 4 * 6
            + light_sword::INDEX_CAPACITY
            + window_light::INDEX_CAPACITY
            + 12 // Aura and cloud billboards.
            + 12 // Cinematic aperture masks.
            + LIVE_VERTICES
            + dress.indices().len()
            + dress.heart().indices().len()
            + skin_contours.iter().map(SkinContour::index_capacity).sum::<usize>();
        let mut indices = Vec::with_capacity(
            (compact_indices.len()
                + hair_cutout.indices().len()
                + eye_sprite::INDEX_COUNT
                + eye_lash_triangles::INDEX_COUNT
                + face_stars::INDEX_COUNT
                + eye_highlight_curves::INDEX_COUNT
                + hairband.indices().len()
                + hair_stars.indices().len()
                + ear_buttons.indices().len()
                + hair_crosses.indices().len()
                + transient_indices)
                * size_of::<u32>(),
        );
        indices.extend(compact_indices.into_iter().flat_map(u32::to_le_bytes));
        let hair_cutout_base = u32::try_from(hair_cutout_base)?;
        indices.extend(
            hair_cutout
                .indices()
                .iter()
                .flat_map(|&index| (hair_cutout_base + index).to_le_bytes()),
        );
        indices.extend(
            iris.indices(u32::try_from(eye_base)?)
                .flatten()
                .flat_map(u32::to_le_bytes),
        );
        indices.extend(
            EyeLashTriangles::triangles(u32::try_from(lash_base)?)
                .flatten()
                .flat_map(u32::to_le_bytes),
        );
        indices.extend(
            FaceStars::triangles(u32::try_from(face_star_base)?)
                .flatten()
                .flat_map(u32::to_le_bytes),
        );
        let hairband_base = u32::try_from(hairband_base)?;
        indices.extend(
            hairband
                .indices()
                .iter()
                .flat_map(|&index| (hairband_base + index).to_le_bytes()),
        );
        let star_base = u32::try_from(star_base)?;
        indices.extend(
            hair_stars
                .indices()
                .iter()
                .flat_map(|&index| (star_base + index).to_le_bytes()),
        );
        let ear_button_base = u32::try_from(ear_button_base)?;
        indices.extend(
            ear_buttons
                .indices()
                .iter()
                .flat_map(|&index| (ear_button_base + index).to_le_bytes()),
        );
        let cross_base = u32::try_from(cross_base)?;
        indices.extend(
            hair_crosses
                .indices()
                .iter()
                .flat_map(|&index| (cross_base + index).to_le_bytes()),
        );
        indices.extend(
            EyeHighlightCurves::triangles(eye_curves_base)
                .flatten()
                .flat_map(u32::to_le_bytes),
        );
        let mut material_slots = vec![None; mesh.vertex_count()];
        for (slot, vertices) in mesh.material_vertices[2..].iter().enumerate() {
            material_slots[vertices.clone()].fill(Some(slot));
        }
        for &vertex in &mesh.mouth_teeth {
            material_slots[vertex] = Some(floor_material::TEETH_SLOT);
        }
        for &vertex in &mesh.mouth_tongue {
            material_slots[vertex] = Some(floor_material::TONGUE_SLOT);
        }
        let geometry_index_bytes = indices.len();
        let hair_texture = short_hair_texture::load().await?;
        let draw = ReelDraw::new(
            device,
            vertex_count * VERTEX_BYTES,
            geometry_index_bytes + transient_indices * size_of::<u32>(),
            4 * MAX_ATLAS_WIDTH * HAIR_TEXTURE_ROW,
            &hair_texture,
        )?;
        let live_skin = if draw.supports_packed_skin() {
            let [face, body, hair, oral] = mesh.material_vertices.as_slice() else {
                anyhow::bail!("unexpected live skin material layout");
            };
            match HybridSkin::new(
                glb,
                &blend_rig,
                body.clone(),
                &source_vertices,
                body_tint.vertices().map(|(index, _)| index),
                |index| {
                    body.contains(&index)
                        || (hair.contains(&index) && !short_hair.affects_position(index))
                        || ((face.contains(&index) || oral.contains(&index))
                            && !eyes.affects_position(index)
                            && !expressions.affects_position(index))
                },
                |index| matches!(&motion, Motion::Reel(reel) if reel.opening_hips_moves(index)),
            ) {
                Ok(skin) => Some(skin),
                Err(error) => {
                    report(format_args!(
                        "avatar skinning mode=cpu reason=gpu-bind: {error:#}"
                    ));
                    None
                }
            }
        } else {
            report(format_args!(
                "avatar skinning mode=cpu reason=packed-skin-unavailable"
            ));
            None
        };
        if studying_skin {
            report(format_args!(
                "skin study ready sample=vertex lookup=64x32 roughness=100%"
            ));
        }

        let (clips, playback) = match &motion {
            Motion::Reel(reel) if reel.is_opening() => ("Greeting", "opening"),
            Motion::Reel(_) => (
                "Greeting,Nod,Squat,Spin,Model-Pose,Show-Full-Body,Shoot,Peace-Sign",
                "reel",
            ),
            Motion::Still(_) => ("none", "still"),
            Motion::Plask(_) => ("Plask", "loop"),
            Motion::Butterfly { .. } => ("Butterfly", "gesture"),
        };
        report(format_args!(
            "avatar ready target_hz={} clips={clips} poses={} playback={playback} back_hair=rod guides={strand_count}",
            super::HZ,
            motion.frame_count()
        ));
        Ok(Self {
            mesh,
            motion,
            plask,
            butterfly,
            motion_framing,
            dance_framing: dance_framing(),
            portrait_hips,
            portrait_target,
            staged_portrait_target: portrait_target,
            butterfly_started_ns: is_butterfly.then_some(0),
            sketch_seed,
            first_butterfly_spawned: false,
            live_butterflies: Vec::with_capacity(MAX_LIVE_BUTTERFLIES),
            firefly_owner: None,
            firefly_phase: FireflyPhase::Idle,
            lico: dance.map(|dance| (dance, Observer::new())),
            dance_clue: None,
            clock: PlaybackClock::default(),
            blend_rig,
            displayed_pose: RigPose::default(),
            transition: None,
            locomotion,
            locomotion_started_ns: None,
            locomotion_target: RigPose::default(),
            light_sword_pose,
            light_sword: None,
            singularity: None,
            poke_ball,
            saiyajin_pose,
            saiyajin: None,
            saiyajin_return: None,
            aura: Aura::default(),
            lifted_positions: Vec::new(),
            draw,
            live_skin,
            face_texture,
            lighting_shadow: None,
            lighting_experiments: LightingExperiments::default(),
            source_vertices,
            back_hair_skin_start,
            nail_outlines,
            skin_uvs: vec![[0.0; 2]; mesh.vertex_count()],
            body_tint,
            eye_rim_tint,
            material_slots,
            hairband,
            hair_crosses,
            hair_stars,
            ear_buttons,
            short_hair,
            hair_cutout,
            hair_texture_enabled: false,
            eye_curves,
            lash_triangles,
            face_stars,
            iris,
            eyes,
            mouth,
            speech: SpeechPlayback::new(),
            expressions,
            pupil: pupil::Transition::default(),
            hair_enabled: true,
            upper_body_bind,
            hair,
            drape: Vec::with_capacity(strand_count),
            hair_lines: BackHairLines::with_scalp_followers()?,
            previous_pose: None,
            feet,
            hands,
            contacts: floor::Atlas::new(1),
            skin_materials,
            skin_contours,
            sky_palette: sky_palette::Palette::for_surface(Levels::default().skin_tone.rgb()),
            scalp_palette: sky_palette::Palette::for_surface(back_hair::LINE_COLORS[0]),
            curl_accent_palette: sky_palette::Palette::for_surface(back_hair::LINE_COLORS[1]),
            band_palette: sky_palette::Palette::for_surface(hairband::FABRIC_SRGB),
            cross_palettes: hair_crosses::COLORS.map(sky_palette::Palette::for_surface),
            white_palette: sky_palette::Palette::for_surface(floor_material::WHITE_SRGB),
            navy_palette: sky_palette::Palette::for_surface(floor_material::SAIYAJIN_SOCK_SRGB),
            poke_ball_palettes,
            vector_sphere_red: sky_palette::Palette::for_surface(poke_ball::RED_SRGB),
            dress,
            dress_ramp: light::diffuse_lookup_with_peak(dress::PINK, DRESS_PROJECTION_PEAK),
            dress_firefly_palette: sky_palette::Palette::for_firefly(dress::PINK),
            heart_metal_ramp: metal_wire::ramp(skirt_heart::GOLD),
            star_metal_ramp: metal_wire::ramp(hair_stars::SILVER),
            mouth_ramp: skin_study::color_lookup_rgba(floor_material::MOUTH_SRGB),
            teeth_ramp: skin_study::color_lookup_rgba(floor_material::TEETH_SRGB),
            dress_visible: false,
            clothes,
            vertices: Vec::with_capacity(vertex_count * VERTEX_BYTES),
            indices,
            geometry_index_bytes,
            geometry_vertices,
            texture: Vec::new(),
        })
    }

    pub(super) fn enable_live_skin(&mut self, window: u32) {
        if let Some(skin) = &self.live_skin {
            match self
                .draw
                .create_live_skin(window, &skin.bind, skin.joint_count)
            {
                Ok(()) => report(format_args!(
                    "avatar skinning mode=gpu-packed gpu_xyz_rows={} omitted_xyz_bytes={}",
                    skin.layout().omitted_bytes() / POSITION_BYTES,
                    skin.layout().omitted_bytes()
                )),
                Err(code) => {
                    report(format_args!(
                        "avatar skinning mode=cpu reason=gpu-registration code={code}"
                    ));
                    self.live_skin = None;
                }
            }
        }
    }

    pub(super) fn skinning_status(&self) -> &'static str {
        if self.singularity.is_some() {
            "CPU (Singularity)"
        } else if self.live_skin.is_some() {
            "GPU packed"
        } else if self.draw.supports_packed_skin() {
            "CPU (registration)"
        } else {
            "CPU (device)"
        }
    }

    pub(super) fn skinning_fallback_active(&self) -> bool {
        self.live_skin.is_none() && self.singularity.is_none()
    }

    pub(super) fn set_dress(&mut self, visible: bool) {
        if self.dress_visible != visible {
            self.dress_visible = visible;
            report(format_args!("avatar dress visible={visible}"));
        }
    }

    pub(super) fn set_hair_enabled(&mut self, enabled: bool) {
        if self.hair_enabled != enabled {
            self.hair_enabled = enabled;
            self.previous_pose = None;
            if enabled {
                self.hair.reset(HairReset::Head);
            }
        }
    }

    pub(super) fn roll_clothes(&mut self) {
        let roll = trueos::rng::u64();
        let socks = roll % 11;
        let gap_center = (roll / 11) % 11;
        let hem = (roll / (11 * 11)) % 11;
        let gap_width = (roll / (11 * 11 * 11)) % 11;
        self.clothes.roll(
            socks as f32 / 10.0,
            gap_center as f32 / 10.0,
            gap_width as f32 / 10.0,
            hem as f32 / 10.0,
            &mut self.indices,
        );
        if let Some(mode) = &mut self.saiyajin {
            mode.temporary_socks = false;
        }
        report(format_args!(
            "avatar socks length={}% arm gap roll center={}% width={}% shirt hem={}%",
            socks * 10,
            gap_center * 10,
            gap_width * 10,
            hem * 10,
        ));
    }

    pub(super) fn saiyajin_active(&self) -> bool {
        self.saiyajin.is_some()
    }

    pub(super) fn butterfly_active(&self) -> bool {
        self.butterfly_started_ns.is_some() || matches!(self.motion, Motion::Butterfly { .. })
    }

    pub(super) fn light_sword_active(&self) -> bool {
        self.light_sword.is_some()
    }

    pub(super) fn start_light_sword(&mut self, elapsed_ns: u64) -> bool {
        if self.displayed_pose.joints.is_empty() {
            return false;
        }
        self.light_sword = Some(LightSwordScene {
            started_ns: elapsed_ns,
            from: self.displayed_pose.clone(),
        });
        self.clock.select(true, elapsed_ns);
        self.transition = None;
        self.previous_pose = None;
        report(format_args!("avatar mode=light-sword source=key-4"));
        true
    }

    pub(super) fn stop_light_sword(&mut self, elapsed_ns: u64) {
        self.light_sword = None;
        self.clock.select(self.dance_clue.is_some(), elapsed_ns);
        self.blend_from_displayed(elapsed_ns);
        report(format_args!("avatar mode=reel source=light-sword-exit"));
    }

    pub(super) fn plask_active(&self) -> bool {
        self.plask
            .as_ref()
            .is_some_and(|clip| clip.started_ns.is_some())
    }

    pub(super) fn toggle_plask(&mut self, elapsed_ns: u64) -> Option<bool> {
        if self.saiyajin.is_some() || self.butterfly_active() {
            return None;
        }
        let clip = self.plask.as_mut()?;
        let active = clip.started_ns.is_none();
        clip.started_ns = active.then_some(elapsed_ns);
        self.clock
            .select(active || self.dance_clue.is_some(), elapsed_ns);
        self.blend_from_displayed(elapsed_ns);
        report(format_args!(
            "avatar plask loop active={active} source=key-6"
        ));
        Some(active)
    }

    pub(super) fn start_saiyajin(&mut self, now_ns: u64, elapsed_ns: u64) -> bool {
        if self.displayed_pose.joints.is_empty() {
            return false;
        }
        self.saiyajin_pose
            .restart_arm_sway(trueos::rng::u64() ^ now_ns);
        self.saiyajin = Some(Saiyajin {
            started_ns: now_ns,
            from: self.displayed_pose.clone(),
            temporary_socks: false,
            wind: None,
        });
        self.saiyajin_return = None;
        self.sketch_seed = None;
        self.butterfly_started_ns = None;
        self.clock.select(true, elapsed_ns);
        self.transition = None;
        self.previous_pose = None;
        report(format_args!("avatar mode=saiyajin source=key-2"));
        true
    }

    pub(super) fn stop_saiyajin(&mut self, now_ns: u64, elapsed_ns: u64, ride_finished: bool) {
        self.saiyajin_return = Some(SaiyajinReturn {
            started_ns: now_ns,
            power: self.saiyajin_power(now_ns),
            skirt: self.saiyajin_skirt(now_ns),
            wind: self.saiyajin_wind(now_ns),
            aura_started_ns: self.saiyajin_aura_started(),
            aura_gain: self.saiyajin_aura_gain(now_ns),
        });
        if self
            .saiyajin
            .take()
            .is_some_and(|mode| mode.temporary_socks)
        {
            self.clothes.set_socks(None, &mut self.indices);
        }
        self.clock.select(self.dance_clue.is_some(), elapsed_ns);
        self.blend_from_displayed(elapsed_ns);
        let source = if ride_finished { "cloud-ride" } else { "key-2" };
        report(format_args!("avatar mode=saiyajin-exit source={source}"));
    }

    pub(super) fn saiyajin_finished(&self, now_ns: u64) -> bool {
        self.saiyajin_ride_elapsed(now_ns)
            .is_some_and(saiyajin_ride::finished)
    }

    pub(super) fn advance_saiyajin(&mut self, now_ns: u64) {
        let Some(mode) = &mut self.saiyajin else {
            return;
        };
        let elapsed = now_ns.saturating_sub(mode.started_ns);
        if elapsed >= SAIYAJIN_BACKDROP_CUE_NS && !self.clothes.socks_active() {
            self.clothes.set_socks(Some(0.5), &mut self.indices);
            mode.temporary_socks = true;
        }
        if elapsed >= SAIYAJIN_ORBIT_NS && mode.wind.is_none() {
            mode.wind = Some(back_hair::SaiyajinWind::new(now_ns));
            report(format_args!("avatar saiyajin=power-up"));
        }
    }

    fn saiyajin_power(&self, now_ns: u64) -> f32 {
        if let Some(mode) = &self.saiyajin {
            return mode.wind.as_ref().map_or(0.0, |wind| {
                ramp(now_ns, wind.started_ns, SAIYAJIN_POWER_RAMP_NS)
            });
        }
        self.saiyajin_return.as_ref().map_or(0.0, |exit| {
            exit.power * (1.0 - ramp(now_ns, exit.started_ns, MODE_BLEND_NS))
        })
    }

    fn saiyajin_wind(&mut self, now_ns: u64) -> Vec3 {
        if let Some(mode) = &mut self.saiyajin {
            return mode
                .wind
                .as_mut()
                .map_or(Vec3::ZERO, |wind| wind.sample(now_ns));
        }
        self.saiyajin_return.as_ref().map_or(Vec3::ZERO, |exit| {
            exit.wind * (1.0 - ramp(now_ns, exit.started_ns, MODE_BLEND_NS))
        })
    }

    fn saiyajin_aura_started(&self) -> Option<u64> {
        if let Some(mode) = &self.saiyajin {
            return mode.wind.as_ref().map(|wind| wind.started_ns);
        }
        self.saiyajin_return
            .as_ref()
            .and_then(|exit| exit.aura_started_ns)
    }

    fn saiyajin_ride_elapsed(&self, now_ns: u64) -> Option<u64> {
        let wind = self.saiyajin.as_ref()?.wind.as_ref()?;
        saiyajin_ride::elapsed(now_ns.saturating_sub(wind.started_ns))
    }

    fn saiyajin_aura_gain(&self, now_ns: u64) -> f32 {
        if let Some(exit) = &self.saiyajin_return {
            return exit.aura_gain;
        }
        self.saiyajin_ride_elapsed(now_ns)
            .map_or(1.0, saiyajin_ride::aura_gain)
    }

    fn saiyajin_skirt(&self, now_ns: u64) -> f32 {
        if let Some(mode) = &self.saiyajin {
            return 1.0
                - ramp(
                    now_ns,
                    mode.started_ns + SAIYAJIN_BACKDROP_CUE_NS,
                    SAIYAJIN_SKIRT_NS,
                );
        }
        self.saiyajin_return.as_ref().map_or(1.0, |exit| {
            exit.skirt + (1.0 - exit.skirt) * ramp(now_ns, exit.started_ns, SAIYAJIN_SKIRT_NS)
        })
    }

    pub(super) fn lighting_experiments(&self) -> LightingExperiments {
        self.lighting_experiments
    }

    pub(super) async fn set_lighting_experiments(
        &mut self,
        mut experiments: LightingExperiments,
    ) -> LightingExperiments {
        if experiments.hair_shadow && self.lighting_shadow.is_none() {
            match Shadow::new(self.mesh, &self.hair_cutout) {
                Ok(shadow) => self.lighting_shadow = Some(shadow),
                Err(error) => {
                    report(format_args!("avatar hair shadow unavailable: {error:#}"));
                    experiments.hair_shadow = false;
                }
            }
        }
        if experiments.face_texture
            && !self.draw.has_face_atlas()
            && let Err(error) = self.stage_face_atlas().await
        {
            report(format_args!(
                "avatar authored face texture unavailable: {error:#}"
            ));
            experiments.face_texture = false;
        }
        self.lighting_experiments = experiments;
        experiments
    }

    async fn stage_face_atlas(&mut self) -> Result<()> {
        self.face_texture
            .as_ref()
            .context("missing authored face UVs")?;
        let hair = short_hair_texture::load().await?;
        let rows = face_texture::static_atlas_rows(&hair)?;
        self.draw
            .stage_face_atlas(4 * face_texture::ATLAS_WIDTH * HAIR_TEXTURE_ROW, &rows)
    }

    pub(super) fn toggle_hair_texture(&mut self) -> bool {
        self.hair_texture_enabled = !self.hair_texture_enabled;
        self.hair_texture_enabled
    }

    pub(super) fn singularity_prop(&self) -> Option<SingularityProp> {
        self.singularity.as_ref().map(|scene| scene.prop)
    }

    pub(super) fn set_singularity(&mut self, prop: Option<SingularityProp>, now_ns: u64) {
        if let (Some(prop), Some(scene)) = (prop, &mut self.singularity) {
            scene.prop = prop;
        } else {
            self.singularity = prop.map(|prop| SingularityScene::new(now_ns, prop));
        }
        report(format_args!(
            "avatar singularity active={}",
            self.singularity.is_some()
        ));
    }

    pub(super) fn locomotion_active(&self) -> bool {
        self.locomotion_started_ns.is_some()
    }

    pub(super) fn start_locomotion(&mut self, elapsed_ns: u64) -> bool {
        if self.light_sword_active()
            || self.saiyajin_active()
            || self.butterfly_active()
            || self.plask_active()
            || self.displayed_pose.joints.is_empty()
        {
            return false;
        }
        self.locomotion_started_ns = Some(elapsed_ns);
        self.clock.select(true, elapsed_ns);
        self.blend_from_displayed(elapsed_ns);
        report(format_args!("avatar mode=locomotion source=key-3"));
        true
    }

    pub(super) fn stop_locomotion(&mut self, elapsed_ns: u64) {
        if self.locomotion_started_ns.take().is_some() {
            self.clock.select(self.dance_clue.is_some(), elapsed_ns);
            self.blend_from_displayed(elapsed_ns);
            report(format_args!("avatar mode=locomotion-exit"));
        }
    }

    pub(super) fn request_expression(&mut self) {
        self.expressions.request();
    }

    pub(super) fn framing(&self) -> Framing {
        self.motion_framing
    }

    pub(super) fn portrait_target(&self) -> Vec3 {
        self.portrait_target
    }

    pub(super) fn sync_motion(&mut self, elapsed_ns: u64, butterfly_requested: bool) -> Framing {
        if self.locomotion_active() {
            return self.current_framing();
        }
        if self.light_sword.is_some() {
            return SWORD_FRAMING;
        }
        if let Some(clip) = self.plask.as_ref().filter(|clip| clip.started_ns.is_some()) {
            return clip.framing;
        }
        if self.saiyajin.is_some() {
            return self.current_framing();
        }
        if butterfly_requested
            && self.sketch_seed.is_none()
            && (self.butterfly.is_some() || matches!(self.motion, Motion::Butterfly { .. }))
        {
            let seed = roll_butterfly();
            self.butterfly
                .as_mut()
                .unwrap_or(&mut self.motion)
                .select_butterfly(seed);
            self.butterfly_started_ns = Some(elapsed_ns);
            self.sketch_seed = Some(seed);
            self.clock.select(true, elapsed_ns);
            self.blend_from_displayed(elapsed_ns);
            report(format_args!("avatar mode=butterfly source=key-1"));
            return self.current_framing();
        }
        if let (Some(butterfly), Some(start)) = (&self.butterfly, self.butterfly_started_ns) {
            let duration = (butterfly.frame_count() - 1) as u64 * SECOND_NS / u64::from(super::HZ);
            if elapsed_ns - start < duration + BUTTERFLY_HOLD_NS || self.sketch_seed.is_some() {
                return self.current_framing();
            }
            self.butterfly_started_ns = None;
            self.clock.select(self.dance_clue.is_some(), elapsed_ns);
            self.blend_from_displayed(elapsed_ns);
            report(format_args!("avatar gesture=butterfly-complete"));
        }
        self.sync_lico(elapsed_ns);
        self.current_framing()
    }

    fn current_framing(&self) -> Framing {
        if self.dance_clue.is_some() {
            self.dance_framing
        } else {
            self.motion_framing
        }
    }

    /// Reports a completed sketch and whether it is the first of the session.
    pub(super) fn on_published(
        &mut self,
        frame: usize,
        now_ns: u64,
        camera: RetainedCamera,
        viewport: (u32, u32),
    ) -> Option<bool> {
        self.portrait_target = self.staged_portrait_target;
        let seed = self.sketch_seed?;
        let motion = if self.butterfly_started_ns.is_some() {
            self.butterfly.as_ref().unwrap_or(&self.motion)
        } else {
            &self.motion
        };
        let birth = motion.birth(frame, camera, viewport)?;
        self.sketch_seed = None;
        self.live_butterflies
            .retain(|butterfly| !butterfly.has_departed(now_ns));
        let excess = (self.live_butterflies.len() + BUTTERFLIES_PER_SKETCH)
            .saturating_sub(MAX_LIVE_BUTTERFLIES);
        self.live_butterflies.drain(..excess);
        self.live_butterflies.extend(
            (0..BUTTERFLIES_PER_SKETCH).map(|lane| LiveButterfly::new(seed, now_ns, birth, lane)),
        );
        self.firefly_owner = Some(now_ns);
        report(format_args!(
            "avatar butterfly spawned count={} group={BUTTERFLIES_PER_SKETCH} tier=1 artwork={}",
            self.live_butterflies.len(),
            live_butterfly::artwork(seed),
        ));
        Some(!std::mem::replace(&mut self.first_butterfly_spawned, true))
    }

    pub(super) fn firefly_phase(&self) -> FireflyPhase {
        self.firefly_phase
    }

    fn blend_from_displayed(&mut self, elapsed_ns: u64) {
        self.transition = (!self.displayed_pose.joints.is_empty())
            .then(|| (elapsed_ns, self.displayed_pose.clone()));
        self.previous_pose = None;
    }

    fn sync_lico(&mut self, elapsed_ns: u64) {
        let Some((dance, observer)) = &mut self.lico else {
            return;
        };
        let clue = observer.current();
        match (&self.dance_clue, &clue) {
            (None, None) => return,
            (Some(current), Some(next)) if Arc::ptr_eq(current, next) => return,
            _ => {}
        }
        if let Some(snapshot) = &clue {
            dance.set_graph(&snapshot.graph);
            report(format_args!(
                "avatar mode=lico-dance run={} nodes={} patterns={}",
                snapshot.run,
                snapshot.graph.nodes.len(),
                snapshot.graph.patterns.len()
            ));
        } else {
            report(format_args!("avatar mode=reel source=lico-stop"));
        }
        self.clock.select(clue.is_some(), elapsed_ns);
        self.blend_from_displayed(elapsed_ns);
        self.dance_clue = clue;
    }

    pub(super) fn pose(&self, elapsed_ns: u64, now_ns: u64) -> (usize, &'static str) {
        if let Some(start) = self.locomotion_started_ns {
            (0, locomotion::phase(elapsed_ns.saturating_sub(start)))
        } else if let Some(scene) = &self.light_sword {
            let phase = match elapsed_ns.saturating_sub(scene.started_ns) {
                t if t < light_sword::FLIGHT_START_NS => "Light sword reach",
                t if t < light_sword::GRIP_NS => "Light sword pull",
                t if t < light_sword::IGNITE_NS => "Light sword grip",
                t if t < light_sword::READY_NS => "Light sword ignition",
                _ => "Light sword ready",
            };
            (0, phase)
        } else if let Some(clip) = &self.plask
            && let Some(start) = clip.started_ns
        {
            let tick = ((elapsed_ns - start) * u64::from(super::HZ) / SECOND_NS) as usize;
            let frame = clip.motion.frame(tick);
            (frame, clip.motion.phase(frame))
        } else if let Some(mode) = &self.saiyajin {
            (
                0,
                if mode.wind.is_some() {
                    "Saiyajin power-up"
                } else {
                    "Saiyajin orbit"
                },
            )
        } else if let Some(start) = self.butterfly_started_ns {
            let butterfly = self.butterfly.as_ref().unwrap_or(&self.motion);
            let tick = ((elapsed_ns - start) * u64::from(super::HZ) / SECOND_NS) as usize;
            let index = butterfly.frame(tick);
            (index, butterfly.phase(index))
        } else if let (Some((dance, _)), Some(snapshot)) = (&self.lico, &self.dance_clue) {
            let time = now_ns.saturating_sub(snapshot.started_ns);
            let tick = (time.saturating_mul(u64::from(super::HZ)) / SECOND_NS) as usize;
            (tick, dance.phrase(time as f64 / SECOND_NS as f64))
        } else {
            let tick =
                (self.clock.motion_time(elapsed_ns) * u64::from(super::HZ) / SECOND_NS) as usize;
            let index = self.motion.frame(tick);
            (index, self.motion.phase(index))
        }
    }

    pub(super) fn submit(
        &mut self,
        surface: Ui4Surface,
        lens: CameraLens,
        sample_camera: impl FnOnce(Mat4, Option<HairFocus>) -> (ObserverPose, RetainedCamera, f32),
        hair_pan: Option<f32>,
        frame: usize,
        elapsed_ns: u64,
        now_ns: u64,
        samples: u8,
        levels: Levels,
        outline_level: u8,
        report_stage: impl FnOnce(u64, super::StageWork, Option<usize>),
    ) -> Result<(super::RenderWork, ObserverPose, RetainedCamera), i32> {
        let info = surface.info();
        let stage_started = clock::monotonic_nanos();
        let mut phases = super::StageWork::default();
        let staged = self.stage(
            lens,
            sample_camera,
            hair_pan,
            (info.width, info.height),
            frame,
            elapsed_ns,
            now_ns,
            levels,
            outline_level,
            &mut phases,
        );
        let stage_ns = clock::monotonic_nanos() - stage_started;
        // Native live skinning would overwrite the warped body vertices.
        let packed_skin = self
            .live_skin
            .as_ref()
            .filter(|_| self.singularity.is_none());
        let geometry_rows = staged.as_ref().ok().map(|_| {
            let omitted = packed_skin.map_or(0, |skin| skin.layout().omitted_bytes());
            (self.vertices.len() + omitted) / VERTEX_BYTES
        });
        report_stage(stage_ns, phases, geometry_rows);
        let (extent, camera_pose, camera) = match staged {
            Ok(staged) => staged,
            Err(error) => {
                report(format_args!("prepare reel frame {frame}: {error:#}"));
                return Err(-5);
            }
        };
        let gpu_call_ns = self.draw.submit(
            surface,
            &self.vertices,
            &self.indices,
            &self.texture,
            extent,
            samples,
            self.lighting_experiments.face_texture,
            packed_skin.map(|skin| PackedSkinDraw {
                palette: skin.palette(),
                view_projection: &camera.view_projection,
                layout: skin.layout(),
            }),
        )?;
        let work = super::RenderWork {
            stage_ns,
            gpu_call_ns,
            phases,
        };
        Ok((work, camera_pose, camera))
    }

    fn stage(
        &mut self,
        lens: CameraLens,
        sample_camera: impl FnOnce(Mat4, Option<HairFocus>) -> (ObserverPose, RetainedCamera, f32),
        hair_pan: Option<f32>,
        viewport: (u32, u32),
        frame: usize,
        elapsed_ns: u64,
        now_ns: u64,
        levels: Levels,
        outline_level: u8,
        phases: &mut super::StageWork,
    ) -> Result<([u32; 2], ObserverPose, RetainedCamera)> {
        let hair_power = self.saiyajin_power(now_ns);
        let updraft = self.saiyajin_wind(now_ns);
        let aura_gain = hair_power * self.saiyajin_aura_gain(now_ns);
        let aura_visible = self
            .saiyajin_aura_started()
            .is_some_and(|start| self.aura.update(now_ns.saturating_sub(start), aura_gain));
        let ride_elapsed = self.saiyajin_ride_elapsed(now_ns);
        let mut sample_camera = Some(sample_camera);
        let mut ride_camera = None;
        let mut ride = None;
        let skirt = self.saiyajin_skirt(now_ns);
        let saiyajin = self.saiyajin.as_ref();
        let sword_scene = self.light_sword.as_ref();
        let plask = self.plask.as_mut().filter(|clip| clip.started_ns.is_some());
        let plask_active = plask.is_some();
        let butterfly = self.butterfly_started_ns.is_some();
        let motion = match (plask, &mut self.butterfly, butterfly) {
            (Some(clip), _, _) => &mut clip.motion,
            (None, Some(butterfly), true) => butterfly,
            _ => &mut self.motion,
        };
        let frame_count = motion.frame_count();
        let locomotion = self.locomotion_started_ns;
        let opening = matches!(motion, Motion::Reel(reel) if reel.is_opening());
        let reel_knees = matches!(motion, Motion::Reel(reel) if reel.corrects_knees(frame));
        let dance_clue = self.dance_clue.as_ref().filter(|_| {
            locomotion.is_none()
                && !plask_active
                && !butterfly
                && saiyajin.is_none()
                && sword_scene.is_none()
        });
        let dancing = dance_clue.is_some();
        if self
            .transition
            .as_ref()
            .is_some_and(|(start, _)| elapsed_ns - *start >= MODE_BLEND_NS)
        {
            self.transition = None;
        }
        let dance_seconds = dance_clue
            .map(|snapshot| now_ns.saturating_sub(snapshot.started_ns) as f64 / SECOND_NS as f64);
        let stage = if let (Some((dance, _)), Some(seconds)) = (&self.lico, dance_seconds) {
            dance.pupil_stage(seconds)
        } else {
            motion.pupil_stage(frame)
        };
        let pupil_area = self.pupil.sample(stage, elapsed_ns);
        let ink_color = self.sketch_seed.map(live_butterfly::outline_color);
        let spark = ink_color.and_then(|color| motion.ink_tip(frame).map(|tip| (tip, color)));
        let drawing = self.sketch_seed.and_then(|seed| {
            motion.drawing_light(frame).and_then(|(position, mix)| {
                (mix > 0.0).then(|| Firefly {
                    position,
                    colors: live_butterfly::light_colors(seed),
                    phase: frame as f32 / super::HZ as f32 * 0.38 + (seed & 7) as f32 / 8.0,
                    gain: 1.0,
                    mix,
                    state: FireflyPhase::Drawing,
                })
            })
        });
        let pose_started = clock::monotonic_nanos();
        let floor_center = light_sword::floor_center(SWORD_FLOOR_POINT);
        let mut sword_grip = None;
        let sampled = if let Some(start) = locomotion {
            self.locomotion
                .apply(&mut self.blend_rig, elapsed_ns.saturating_sub(start));
            if let Some((transition, from)) = &self.transition {
                self.locomotion_target
                    .save(self.blend_rig.joint_transforms(), Vec3::ZERO);
                self.blend_rig.blend_pose(
                    from,
                    &self.locomotion_target.joints,
                    Vec3::ZERO,
                    ramp(elapsed_ns, *transition, MODE_BLEND_NS),
                );
            }
            None
        } else if let Some(scene) = sword_scene {
            let elapsed = elapsed_ns.saturating_sub(scene.started_ns);
            let grip = self.light_sword_pose.apply(
                &mut self.blend_rig,
                &scene.from,
                elapsed as f32 / SECOND_NS as f32,
                floor_center,
            );
            sword_grip = Some((elapsed, grip));
            None
        } else if let Some(mode) = saiyajin {
            let seconds = if let Some(wind) = &mode.wind {
                now_ns.saturating_sub(wind.started_ns) as f32 / SECOND_NS as f32
            } else {
                let orbit = now_ns
                    .saturating_sub(mode.started_ns)
                    .min(SAIYAJIN_ORBIT_NS);
                -(SAIYAJIN_ORBIT_NS.saturating_sub(orbit) as f32) / SECOND_NS as f32
            };
            self.saiyajin_pose
                .apply(&mut self.blend_rig, &mode.from, seconds);
            if let Some(elapsed) = ride_elapsed {
                // Track the parked hover, then move the rig independently
                // of the camera while the cloud is in flight.
                let head = self
                    .blend_rig
                    .head_from_bind()
                    .context("missing Saiyajin hover head joint")?;
                let camera = sample_camera.take().expect("sample ride camera once")(head, None);
                let sample = saiyajin_ride::sample(elapsed, camera.2);
                self.saiyajin_pose.apply_cloud(
                    &mut self.blend_rig,
                    sample.support,
                    sample.yaw,
                    sample.seat,
                    sample.jump,
                );
                ride = Some(sample);
                ride_camera = Some(camera);
            }
            None
        } else {
            let pose = if let (Some((dance, _)), Some(seconds)) = (&mut self.lico, dance_seconds) {
                dance.sample(seconds)?
            } else {
                motion.sample(frame)?
            };
            if let Some((start, from)) = &self.transition {
                self.blend_rig.blend_pose(
                    from,
                    pose.joint_world,
                    pose.world_offset,
                    ramp(elapsed_ns, *start, MODE_BLEND_NS),
                );
                None
            } else {
                Some(pose)
            }
        };
        let corrected_knees = reel_knees && !dancing && sampled.is_some();
        let pose = if let Some(pose) = sampled {
            pose
        } else {
            let head = self
                .blend_rig
                .head_from_bind()
                .context("missing transition head joint")?;
            let body_yaw = self
                .blend_rig
                .body_yaw()
                .context("missing transition hips joint")?;
            let skin = self.blend_rig.skin();
            let lowest = self
                .source_vertices
                .iter()
                .map(|&index| skin.positions[index][1])
                .fold(f32::INFINITY, f32::min);
            let floor = ride.as_ref().map_or(GROUND_Y, |sample| {
                if sample.seat > 0.0 {
                    GROUND_Y + (sample.support.y - GROUND_Y) * (1.0 - sample.jump)
                } else {
                    GROUND_Y
                }
            });
            let lift = (floor - lowest).max(0.0);
            let world_offset = Vec3::Y * lift;
            let positions = if lift > 0.0 {
                self.lifted_positions.clear();
                self.lifted_positions
                    .extend(skin.positions.iter().map(|&[x, y, z]| [x, y + lift, z]));
                &self.lifted_positions
            } else {
                skin.positions
            };
            PlacedPose {
                positions,
                normals: skin.normals,
                head_from_bind: Mat4::from_translation(world_offset) * head,
                body_yaw,
                joint_world: skin.joint_world,
                world_offset,
            }
        };
        self.displayed_pose
            .save(pose.joint_world, pose.world_offset);
        if self.singularity.is_none()
            && let Some(skin) = &mut self.live_skin
        {
            skin.stage_palette(pose.joint_world, pose.world_offset, corrected_knees)
                .context("stage required GPU pose")?;
        }
        let sword = sword_grip.map(|(elapsed, mut grip)| {
            grip.center += pose.world_offset;
            light_sword::sample(elapsed, floor_center, grip)
        });
        phases.pose_ns = clock::monotonic_nanos() - pose_started;
        let hair_started = clock::monotonic_nanos();
        if self.hair_enabled {
            let loop_blend = if opening
                || locomotion.is_some()
                || plask_active
                || dancing
                || self.transition.is_some()
                || saiyajin.is_some()
                || sword_scene.is_some()
            {
                0.0
            } else {
                if self.previous_pose.is_some_and(|previous| frame < previous) {
                    self.hair.reset(HairReset::Opening);
                }
                let blend_start = frame_count.saturating_sub(super::HZ as usize);
                let t =
                    (frame.saturating_sub(blend_start) as f32 / super::HZ as f32).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            };
            self.hair.update(
                elapsed_ns,
                &pose.positions[self.mesh.material_vertices[1].clone()],
                pose.head_from_bind,
                pose.body_yaw,
                upper_body_pose(self.upper_body_bind, pose.joint_world, pose.world_offset),
                loop_blend,
                updraft,
                hair_power,
                &mut self.drape,
            )?;
            self.previous_pose = Some(frame);
            let seconds = elapsed_ns as f64 / SECOND_NS as f64;
            let phase =
                ((seconds * f64::from(FOLLOWER_DRIFT_HZ)).fract() as f32) * std::f32::consts::TAU;
            let sweep = (seconds / SUN_SWEEP_TRAVERSE_SECONDS) % 2.0;
            let sun = SunAngle::Sweep((1.0 - 2.0 * (sweep - 1.0).abs()) as f32);
            self.hair_lines.rebuild_live(
                &self.drape,
                phase,
                sun,
                self.hair.follower_sway(),
                |samples| self.hair.shoulder_contact(samples),
            );
        }
        let airflow = if self.hair_enabled {
            self.hair.turn_airflow()
        } else {
            Vec3::ZERO
        };
        self.short_hair.update(
            pose.positions,
            pose.normals,
            pose.head_from_bind,
            now_ns,
            airflow + updraft,
        );
        let hair_focus = hair_pan.filter(|_| ride_camera.is_none()).map(|pan| {
            let strokes = if self.hair_enabled {
                self.hair_lines.strokes.as_slice()
            } else {
                &[]
            };
            HairFocus {
                span: back_hair::inspection_span(strokes, pose.head_from_bind, pan),
                rear: pose.body_yaw * Vec3::Z,
            }
        });
        phases.hair_ns = clock::monotonic_nanos() - hair_started;

        let camera_started = clock::monotonic_nanos();
        let (camera_pose, camera, _) = ride_camera.unwrap_or_else(|| {
            self.staged_portrait_target = portrait_focus(&pose, self.portrait_hips);
            sample_camera.expect("sample preview camera once")(pose.head_from_bind, hair_focus)
        });
        let cloud = ride.as_ref().filter(|sample| sample.cloud_gain > 0.0);
        let back = super::camera_view_back(camera);
        let sky = &SkyLight::at_time(back, levels, now_ns);
        phases.pose_ns += clock::monotonic_nanos() - camera_started;

        let [[left_heel, left_toe], [right_heel, right_toe]] =
            self.feet.sample(pose.positions).map(|foot| foot.points());
        let singularity = self.singularity.as_ref().map(|scene| {
            let hips = pose.joint_world[self.portrait_hips].w_axis.truncate() + pose.world_offset;
            let feet_y = left_heel
                .0
                .y
                .min(left_toe.0.y)
                .min(right_heel.0.y)
                .min(right_toe.0.y);
            let head = pose
                .head_from_bind
                .transform_point3(Vec3::new(0.0, 1.52, -0.015));
            scene.sample(now_ns, hips, feet_y, head.y)
        });
        let poke_ball_visible = singularity
            .as_ref()
            .is_some_and(|point| point.prop == SingularityProp::PokeBall);
        self.live_butterflies
            .retain(|butterfly| !butterfly.has_departed(now_ns));
        let view_projection = Mat4::from_cols_array(&camera.view_projection);
        let expression = self.expressions.sample(now_ns);
        let eyes = self.eyes.sample(
            now_ns,
            &pose,
            singularity.as_ref().map_or(GazeMode::Idle, |point| {
                GazeMode::track_world(&pose, point.center())
            }),
            GAZE_TRANSITION,
            expression.gaze(),
        );
        let aura_center = aura_visible.then(|| {
            let hips = pose.joint_world[self.portrait_hips].w_axis.truncate() + pose.world_offset;
            Vec3::new(hips.x, GROUND_Y + saiyajin_aura::CENTER_HEIGHT, hips.z)
        });
        for butterfly in &mut self.live_butterflies {
            butterfly.update_projection(view_projection, viewport, now_ns);
        }
        let fire = if sky.firefly {
            let avatar_center =
                (left_heel.0 + left_toe.0 + right_heel.0 + right_toe.0) * 0.25 + 0.85 * Vec3::Y;
            let flight = self
                .live_butterflies
                .iter()
                .rev()
                .find(|butterfly| {
                    butterfly.is_lead() && Some(butterfly.started_ns()) == self.firefly_owner
                })
                .and_then(|butterfly| butterfly.light(viewport, now_ns))
                .map(|light| Firefly::flying(light, viewport, camera, avatar_center, back));
            Firefly::select(flight, drawing)
        } else {
            None
        };
        self.firefly_phase = fire.map_or(FireflyPhase::Idle, |light| light.state);
        let emitter = fire.map(|light| {
            let [ember, flare] = light.colors;
            FireLight::new(light.position, back, light.phase, ember, flare)
        });
        self.contacts.clear();
        self.contacts.push(
            GROUND_Y,
            [left_heel, left_toe, right_heel, right_toe],
            self.hands.sample(pose.positions),
        );
        let textured_band = self.hair_texture_enabled;
        let textured_hair = textured_band && hair_power == 0.0;
        let palette_curls = !textured_band && hair_power == 0.0;
        let textured_face = self.lighting_experiments.face_texture;
        let atlas_widths: &[usize] = if textured_face {
            &[face_texture::ATLAS_WIDTH]
        } else if textured_hair {
            &TEXTURED_ATLAS_WIDTHS
        } else if aura_visible || cloud.is_some() {
            &AURA_ATLAS_WIDTHS
        } else {
            &ATLAS_WIDTHS
        };
        let mut palette = self
            .contacts
            .bake_rows(atlas_widths, ATLAS_HEIGHT, CONTACT_ROW)?;
        if textured_face {
            palette.set_texture_height(FACE_ATLAS_HEIGHT);
        } else if textured_hair {
            palette.set_texture_height(TEXTURED_ATLAS_HEIGHT);
        }
        let window = self
            .lighting_experiments
            .window_light
            .then(|| WindowLight::at_time(now_ns));
        let contour_uv = (outline_level != OFF_LEVEL).then(|| {
            palette.set(
                SKIN_CONTOUR_COLUMN,
                HEART_METAL_ROW,
                levels.skin_tone.contour_color(outline_level),
            );
            palette.texel_uv(SKIN_CONTOUR_COLUMN, HEART_METAL_ROW)
        });
        let face_star_uvs = face_star_uvs(&mut palette, FACE_STAR_COLUMN, STAR_METAL_ROW);
        let hair_colors = back_hair::saiyajin_colors(hair_power);
        if self.hair_enabled {
            let colors = sky.satin_line_colors(hair_colors, pose.head_from_bind.z_axis.truncate());
            let highlights =
                sky.satin_highlight_colors(colors, back_hair::saiyajin_highlight(hair_power));
            for (row, gradient) in back_hair::live_palette(colors, highlights)
                .into_iter()
                .enumerate()
            {
                for (column, color) in gradient.into_iter().enumerate() {
                    palette.set(HAIR_PALETTE_COLUMN + column, HAIR_PALETTE_ROW + row, color);
                }
            }
        }
        let [width, height] = palette.extent();
        palette.write_rgba(&mut self.texture);
        let stride = width as usize * 4;
        if aura_visible {
            self.aura.blit(&mut self.texture, stride, AURA_COLUMN);
        }
        if let Some(cloud) = cloud {
            saiyajin_cloud::blit(
                &mut self.texture,
                stride,
                AURA_COLUMN,
                CLOUD_ROW,
                ride_elapsed.unwrap_or_default(),
                cloud.cloud_gain,
            );
        }
        if hair_power > 0.0 {
            let ramp = back_hair::saiyajin_short_ramp(hair_power);
            let texels = ramp.as_flattened();
            let start = SHORT_HAIR_COLOR_ROW * stride + SHORT_HAIR_COLOR_COLUMN * 4;
            self.texture[start..start + texels.len()].copy_from_slice(texels);
        }
        let firefly_colors = fire.map(|light| light.colors);
        let saiyajin_socks = self
            .saiyajin
            .as_ref()
            .is_some_and(|mode| now_ns.saturating_sub(mode.started_ns) >= SAIYAJIN_BACKDROP_CUE_NS);
        self.sky_palette
            .update_surface(levels.skin_tone.rgb(), sky.key, firefly_colors);
        self.scalp_palette
            .update_surface(hair_colors[0], sky.key, firefly_colors);
        if palette_curls {
            self.curl_accent_palette.update(sky.key, firefly_colors);
        }
        if !textured_band {
            self.band_palette.update(sky.key, firefly_colors);
        }
        for palette in &mut self.cross_palettes {
            palette.update(sky.key, firefly_colors);
        }
        self.white_palette.update(sky.key, firefly_colors);
        if saiyajin_socks {
            self.navy_palette.update(sky.key, firefly_colors);
        }
        if poke_ball_visible {
            for palette in &mut self.poke_ball_palettes {
                palette.update(sky.key, firefly_colors);
            }
        }
        if singularity.is_some() {
            self.vector_sphere_red.update(sky.key, firefly_colors);
        }
        let skin_palette = &self.sky_palette;
        let scalp_palette = &self.scalp_palette;
        let curl_accent_palette = &self.curl_accent_palette;
        let band_palette = &self.band_palette;
        let [left_eye, right_eye] =
            self.iris
                .live_tiles(pose.head_from_bind, eyes, sky, pupil::expansion(pupil_area));
        for (column, start_row, source_width, pixels) in [
            (
                EYE_CAST_COLUMNS[0],
                EYE_CAST_ROW,
                eye_sprite::SIZE,
                left_eye,
            ),
            (
                EYE_CAST_COLUMNS[1],
                EYE_CAST_ROW,
                eye_sprite::SIZE,
                right_eye,
            ),
            (SKY_COLUMN, EYE_ROW, sky_palette::WIDTH, &skin_palette.rgba),
            (
                SCALP_COLUMN,
                EYE_ROW,
                sky_palette::WIDTH,
                &scalp_palette.rgba,
            ),
            if textured_band {
                (0, HAIRBAND_ROW, hairband::WIDTH, self.hairband.rgba())
            } else {
                (
                    BAND_COLOR_COLUMN,
                    EYE_ROW,
                    sky_palette::WIDTH,
                    &band_palette.rgba,
                )
            },
        ]
        .into_iter()
        .chain(palette_curls.then_some((
            CURL_ACCENT_COLUMN,
            EYE_ROW,
            sky_palette::WIDTH,
            curl_accent_palette.rgba.as_slice(),
        )))
        .chain(
            CROSS_COLOR_COLUMNS
                .into_iter()
                .zip(&self.cross_palettes)
                .chain([(WHITE_COLOR_COLUMN, &self.white_palette)])
                .chain(saiyajin_socks.then_some((NAVY_COLOR_COLUMN, &self.navy_palette)))
                .chain(
                    singularity
                        .is_some()
                        .then_some((VECTOR_SPHERE_RED_COLUMN, &self.vector_sphere_red)),
                )
                .chain(
                    poke_ball_visible
                        .then_some(&self.poke_ball_palettes)
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(index, palette)| {
                            (POKE_BALL_COLOR_COLUMN + index * sky_palette::WIDTH, palette)
                        }),
                )
                .map(|(column, palette)| {
                    (
                        column,
                        ACCESSORY_COLOR_ROW,
                        sky_palette::WIDTH,
                        palette.rgba.as_slice(),
                    )
                }),
        ) {
            for (row, colors) in pixels.chunks_exact(source_width * 4).enumerate() {
                let start = (start_row + row) * stride + column * 4;
                self.texture[start..start + colors.len()].copy_from_slice(colors);
            }
        }
        let accessory_started = clock::monotonic_nanos();
        if textured_band {
            self.hairband.shade(
                &mut self.texture,
                stride,
                [0, HAIRBAND_ROW],
                |index| self.short_hair.normal_at(index, pose.normals),
                back,
                sky,
            );
        }
        phases.accessory_ns = clock::monotonic_nanos() - accessory_started;
        if window.is_some() {
            set_swatch(
                &mut self.texture,
                stride,
                WINDOW_PANEL_SLOT,
                window_light::PANEL_COLOR,
            );
            set_swatch(
                &mut self.texture,
                stride,
                WINDOW_EMITTER_SLOT,
                window_light::EMITTER_COLOR,
            );
        }
        if let Some(color) = ink_color {
            set_swatch(&mut self.texture, stride, SKETCH_OUTLINE_SLOT, color);
        }
        if let Some((_, color)) = spark {
            paint_spark_tile(&mut self.texture, stride, color);
        }
        if sword.is_some() {
            set_swatch(
                &mut self.texture,
                stride,
                SWORD_HILT_SLOT,
                light_sword::HILT_COLOR,
            );
            set_swatch(
                &mut self.texture,
                stride,
                SWORD_BLADE_SLOT,
                light_sword::BLADE_COLOR,
            );
        }
        for (index, butterfly) in self.live_butterflies.iter().enumerate() {
            set_swatch(
                &mut self.texture,
                stride,
                LIVE_FILL_SLOT + index,
                butterfly.fill(),
            );
            set_swatch(
                &mut self.texture,
                stride,
                LIVE_OUTLINE_SLOT + index,
                butterfly.outline(),
            );
        }
        let silver = self.star_metal_ramp.as_flattened();
        let start = STAR_METAL_ROW * stride + DRESS_COLUMN * 4;
        self.texture[start..start + silver.len()].copy_from_slice(silver);
        for (column, ramp) in [
            (MOUTH_COLOR_COLUMN, &self.mouth_ramp),
            (TEETH_COLOR_COLUMN, &self.teeth_ramp),
        ] {
            let start = ORAL_MATERIAL_ROW * stride + column * 4;
            self.texture[start..start + ramp.len()].copy_from_slice(ramp);
        }
        let dress_visible = self.dress_visible && skirt > 0.0;
        let dress_firefly = fire.zip(emitter.as_ref()).filter(|_| dress_visible);
        if dress_visible {
            if let Some((fire, _)) = dress_firefly {
                self.dress_firefly_palette
                    .update(Key::Neutral, Some(fire.colors));
                let row_bytes = sky_palette::WIDTH * 4;
                for (row, colors) in self
                    .dress_firefly_palette
                    .rgba
                    .chunks_exact(row_bytes)
                    .enumerate()
                {
                    let start = (EYE_ROW + row) * stride + DRESS_FIREFLY_COLUMN * 4;
                    self.texture[start..start + row_bytes].copy_from_slice(colors);
                }
            } else {
                let start = DRESS_COLUMN * 4;
                self.texture[start..start + self.dress_ramp.len()]
                    .copy_from_slice(&self.dress_ramp);
            }
            let start = HEART_METAL_ROW * stride + DRESS_COLUMN * 4;
            let gold = self.heart_metal_ramp.as_flattened();
            self.texture[start..start + gold.len()].copy_from_slice(gold);
        }
        let swatches: [[f32; 2]; floor_material::SWATCH_COUNT] =
            std::array::from_fn(|slot| palette.swatch(slot));
        let diffuse_direction = sky.key_direction();
        let lighting = Lighting::with_key(diffuse_direction, back);
        let skin = self.skin_materials.as_deref();
        let skin_started = clock::monotonic_nanos();
        let speech_shape = self.speech.sample(now_ns);
        let mouth_override = f32::from(speech_shape.is_some());
        let mouth_shape = speech_shape.unwrap_or(MouthShape::CLOSED);
        let position_at = |index| {
            let position = self.eyes.position(
                index,
                self.short_hair.position_at(index, pose.positions),
                pose.head_from_bind,
                eyes.blink,
            );
            self.expressions.position(
                index,
                position,
                pose.head_from_bind,
                expression,
                eyes.blink,
                (mouth_override, self.mouth.speech_delta(index, mouth_shape)),
            )
        };
        let hair_start = self.mesh.material_vertices[2].start;
        let hair_position = |index| {
            self.short_hair
                .position_at(hair_start + index, pose.positions)
        };
        let fire_light = fire.zip(emitter.as_ref());
        let key_mix = fire_light.map_or(1.0, |(fire, _)| 1.0 - fire.mix);
        let shadow = self
            .lighting_shadow
            .as_mut()
            .filter(|_| self.lighting_experiments.hair_shadow && key_mix > 0.0)
            .map(|shadow| {
                let started = clock::monotonic_nanos();
                let head = pose
                    .head_from_bind
                    .transform_point3(Vec3::new(0.0, 1.42, -0.015));
                let direction = if self.lighting_experiments.moved_hair_shadow {
                    drifting_shadow_key(diffuse_direction, now_ns)
                } else {
                    diffuse_direction
                };
                shadow.prepare(
                    head,
                    direction,
                    position_at,
                    hair_position,
                    &self.hair_cutout,
                );
                phases.shadow_ns = clock::monotonic_nanos() - started;
                &*shadow
            });
        let face_range = &self.mesh.material_vertices[0];
        let half = (diffuse_direction + back).normalize_or_zero();
        let ambient = if skin.is_some() {
            skin_study::AMBIENT
        } else {
            light::AMBIENT
        };
        let lit_surface_uv = |position: Vec3,
                              normal: Vec3,
                              material: Option<Material>,
                              face_skin: bool,
                              palette: &sky_palette::Palette,
                              [column, row]: [usize; 2]| {
            let base = palette.base;
            let ambient_color = base * ambient;
            let sheen = self.lighting_experiments.face_light && face_skin;
            let direct_key = if key_mix > 0.0 {
                let energy = if let Some(material) = material {
                    skin_study::light_rgb(lighting.energy(normal, material))
                } else {
                    Vec3::splat(light::diffuse_energy(normal, diffuse_direction))
                };
                let specular = if sheen {
                    face_lighting::sheen(
                        normal.dot(half),
                        normal.dot(diffuse_direction).clamp(0.0, 1.0),
                    )
                } else {
                    0.0
                };
                (sky.key_light(base, base * energy + Vec3::splat(specular), ambient)
                    - ambient_color)
                    * key_mix
            } else {
                Vec3::ZERO
            };
            let fire_direct = fire_light.map_or(Vec3::ZERO, |(fire, emitter)| {
                let light = emitter.at(position);
                let mut direct = light.direct(normal, base);
                if sheen {
                    direct += light.dielectric(normal, Vec3::splat(0.02), 0.50);
                }
                direct * (fire.gain * fire.mix)
            });
            let mut color = sky.material_environment(
                normal,
                base,
                ambient_color + direct_key + fire_direct,
                material.map_or(1.0, |material| material.sky_sheen),
            );
            if let Some(shadow) = shadow {
                let occlusion = 1.0 - shadow.visibility(position, normal);
                let shadow_strength = if face_skin { 0.40 } else { 0.30 };
                color -= direct_key * (shadow_strength * occlusion);
            }
            if let Some(window) = &window {
                color += base * window.irradiance(position, normal);
            }
            let [u, v] = palette.coordinates(color);
            [
                (column as f32 + u) / width as f32,
                (row as f32 + v) / height as f32,
            ]
        };
        let lit_skin_uv = |index: usize,
                           position: Vec3,
                           face_skin: bool,
                           palette: &sky_palette::Palette,
                           column: usize| {
            lit_surface_uv(
                position,
                Vec3::from_array(pose.normals[index]),
                skin.map(|materials| materials[index]),
                face_skin,
                palette,
                [column, EYE_ROW],
            )
        };
        let layout = self
            .live_skin
            .as_ref()
            .filter(|_| self.singularity.is_none())
            .map(HybridSkin::layout)
            .unwrap_or_default();
        self.vertices.clear();
        let output = &mut self.vertices;
        let mut logical_vertices = 0;
        let mut append = |position: Vec3, uv: [f32; 2]| {
            if layout.has_gpu_position(logical_vertices) {
                output.extend_from_slice(uv.map(f32::to_le_bytes).as_flattened());
            } else {
                append_clip_vertex(output, project(view_projection, position), uv);
            }
            logical_vertices += 1;
        };
        let hair_uv = |[x, y]: [f32; 2]| {
            [
                x / width as f32,
                (HAIR_TEXTURE_ROW as f32 + y) / height as f32,
            ]
        };
        let authored_face = self.face_texture.as_ref().filter(|_| textured_face);
        // Both immutable images begin below the animated palette rows.
        let authored_face_uv = |index| {
            authored_face
                .and_then(|face| face.texel(index))
                .map(hair_uv)
        };
        let powered_hair_uv = |normal: Vec3| {
            let light = normal.dot(diffuse_direction).clamp(0.0, 1.0);
            let column = SHORT_HAIR_COLOR_COLUMN as f32
                + 0.5
                + (back_hair::SHORT_COLOR_WIDTH - 1) as f32 * light;
            [
                column / width as f32,
                (SHORT_HAIR_COLOR_ROW as f32 + 0.5) / height as f32,
            ]
        };
        let hair_normal = |index| Vec3::from_array(self.short_hair.normal_at(index, pose.normals));
        let lit_hair_uv = |position, normal, accent| {
            if hair_power > 0.0 {
                powered_hair_uv(normal)
            } else {
                let (palette, column) = if accent {
                    (curl_accent_palette, CURL_ACCENT_COLUMN)
                } else {
                    (scalp_palette, SCALP_COLUMN)
                };
                lit_surface_uv(
                    position,
                    normal,
                    skin.map(|_| Material::HAIR),
                    false,
                    palette,
                    [column, EYE_ROW],
                )
            }
        };
        let shade_uv = |index: usize, position: Vec3, face_skin: bool| {
            if let Some(slot) = self.material_slots[index] {
                if slot == 0 {
                    return if textured_hair {
                        self.short_hair
                            .texture_texel_at(index)
                            .map_or(swatches[0], hair_uv)
                    } else {
                        lit_hair_uv(
                            position,
                            hair_normal(index),
                            self.short_hair.is_accent_curl(index),
                        )
                    };
                }
                if matches!(
                    slot,
                    floor_material::MOUTH_SLOT | floor_material::TEETH_SLOT
                ) {
                    let normal = Vec3::from_array(pose.normals[index]);
                    let (column, u) = if slot == floor_material::TEETH_SLOT {
                        let projection = lighting.dielectric_projection(normal, TEETH_ROUGHNESS);
                        let energy = 0.89 + 0.19 * projection;
                        (TEETH_COLOR_COLUMN, skin_study::energy_coordinate(energy))
                    } else {
                        (
                            MOUTH_COLOR_COLUMN,
                            lighting.coordinate(normal, Material::MOUTH),
                        )
                    };
                    return [
                        (column as f32 + u * LIGHT_SIZE as f32) / width as f32,
                        (ORAL_MATERIAL_ROW as f32 + 0.5) / height as f32,
                    ];
                }
                swatches[slot]
            } else {
                lit_skin_uv(index, position, face_skin, skin_palette, SKY_COLUMN)
            }
        };
        let dimensions = Vec2::new(width as f32, height as f32);
        for &index in &self.source_vertices[..self.back_hair_skin_start] {
            let position = Vec3::from_array(position_at(index));
            let uv = shade_uv(index, position, face_range.contains(&index));
            self.skin_uvs[index] = uv;
            let face_uv = authored_face_uv(index).filter(|_| self.material_slots[index].is_none());
            append(position, face_uv.unwrap_or(uv));
        }
        for &index in &self.source_vertices[self.back_hair_skin_start..] {
            let position = Vec3::from_array(position_at(index));
            append(
                position,
                lit_skin_uv(index, position, false, scalp_palette, SCALP_COLUMN),
            );
        }
        self.body_tint.write_tiles(
            &mut self.texture,
            [width as usize, height as usize],
            |index| self.skin_uvs[index],
        );
        if !textured_face {
            self.eye_rim_tint.set_skin_tone(levels.skin_tone);
            self.eye_rim_tint.write(
                &mut self.texture,
                [width as usize, height as usize],
                [EYE_RIM_COLUMN, LIGHT_ROW],
                |index| self.skin_uvs[index],
            );
        }
        phases.skin_ns = (clock::monotonic_nanos() - skin_started).saturating_sub(phases.shadow_ns);
        for (index, uv) in self.body_tint.vertices() {
            append(
                Vec3::from_array(pose.positions[index]),
                (uv / dimensions).to_array(),
            );
        }
        let rim_origin = Vec2::new(EYE_RIM_COLUMN as f32, LIGHT_ROW as f32);
        for (index, uv) in self.eye_rim_tint.vertices() {
            let uv = if textured_face {
                authored_face_uv(index).context("missing authored eye rim UV")?
            } else {
                ((uv + rim_origin) / dimensions).to_array()
            };
            append(Vec3::from_array(position_at(index)), uv);
        }
        if textured_hair {
            for (position, uv) in self.hair_cutout.vertices_at(hair_position) {
                let uv = short_hair_texture::texel(uv).map_or(swatches[0], hair_uv);
                append(Vec3::from_array(position), uv);
            }
        } else {
            let hair_positions = self
                .hair_cutout
                .interpolate(|index| Vec3::from_array(hair_position(index)));
            let hair_normals = self
                .hair_cutout
                .interpolate(|index| hair_normal(hair_start + index));
            for (position, normal) in hair_positions.zip(hair_normals) {
                append(
                    position,
                    lit_hair_uv(position, normal.normalize_or_zero(), false),
                );
            }
        }
        let posed_eyes = self.iris.posed(
            pose.head_from_bind,
            super::eye_motion::EyePose {
                blink: expression.eye_surface_closure(eyes.blink),
                ..eyes
            },
        );
        for (position, eye, [u, v]) in posed_eyes.vertices() {
            append(
                position,
                [
                    (u + EYE_CAST_COLUMNS[eye] as f32) / width as f32,
                    (v + EYE_CAST_ROW as f32) / height as f32,
                ],
            );
        }
        let eye_black = palette.eye_black();
        for position in self
            .lash_triangles
            .vertices(pose.head_from_bind, position_at)
        {
            append(position, eye_black);
        }
        for (position, slot) in self.face_stars.vertices(pose.head_from_bind, position_at) {
            append(position, face_star_uvs[slot]);
        }
        let band_vertices = self
            .hairband
            .vertices_at(|index| self.short_hair.position_at(index, pose.positions));
        if textured_band {
            for (position, [u, v]) in band_vertices {
                let uv = [
                    u * hairband::WIDTH as f32 / width as f32,
                    (HAIRBAND_ROW as f32 + v * hairband::HEIGHT as f32) / height as f32,
                ];
                append(Vec3::from_array(position), uv);
            }
        } else {
            let band_normals = self
                .hairband
                .normals_at(|index| self.short_hair.normal_at(index, pose.normals));
            for ((position, _), normal) in band_vertices.zip(band_normals) {
                let position = Vec3::from_array(position);
                let uv = lit_surface_uv(
                    position,
                    normal,
                    skin.map(|_| Material::FABRIC),
                    false,
                    band_palette,
                    [BAND_COLOR_COLUMN, EYE_ROW],
                );
                append(position, uv);
            }
        }
        let metal_half = (diffuse_direction + back).normalize_or_zero();
        let metal_uv = |normal, row| {
            let column = metal_wire::column(normal, diffuse_direction, metal_half, back);
            [
                (DRESS_COLUMN as f32 + column) / width as f32,
                (row as f32 + 0.5) / height as f32,
            ]
        };
        let star_vertices = self.hair_stars.vertices(|index| {
            Vec3::from_array(self.short_hair.position_at(index, pose.positions))
        })?;
        for (position, normal) in
            star_vertices.chain(self.ear_buttons.vertices(pose.head_from_bind))
        {
            append(position, metal_uv(normal, STAR_METAL_ROW));
        }
        let plastic_uv = |position, normal, palette, column| {
            lit_surface_uv(
                position,
                normal,
                Some(Material::GLOSSY_PLASTIC),
                false,
                palette,
                [column, ACCESSORY_COLOR_ROW],
            )
        };
        for (position, normal, strip) in self.hair_crosses.lit_vertices(|index| {
            Vec3::from_array(self.short_hair.position_at(index, pose.positions))
        })? {
            append(
                position,
                plastic_uv(
                    position,
                    normal,
                    &self.cross_palettes[strip],
                    CROSS_COLOR_COLUMNS[strip],
                ),
            );
        }
        let curve_uv = if hair_power > 0.0 {
            powered_hair_uv(
                pose.head_from_bind
                    .transform_vector3(Vec3::NEG_Z)
                    .normalize(),
            )
        } else {
            swatches[0]
        };
        let pink_eye_uv = swatches[floor_material::PINK_EYE_SLOT];
        for (position, stroke) in
            self.eye_curves
                .vertices(pose.head_from_bind, eyes.blink, expression)
        {
            let (position, uv) = match stroke {
                Stroke::Hair => (position, curve_uv),
                // Collapse the outlined brow strips while keeping their fixed vertex slots.
                Stroke::Outline => contour_uv.map_or((Vec3::ZERO, [0.0; 2]), |uv| (position, uv)),
                Stroke::Pink => (position, pink_eye_uv),
                Stroke::Black => (position, eye_black),
            };
            append(position, uv);
        }
        ensure!(
            logical_vertices == self.geometry_vertices as usize
                && output.len() == layout.byte_offset(logical_vertices),
            "fixed avatar vertex count differs from the index base"
        );
        self.indices.truncate(self.geometry_index_bytes);
        self.clothes.append(
            |garment, source| {
                let (palette, column) = if saiyajin_socks && garment == Garment::Socks {
                    (&self.navy_palette, NAVY_COLOR_COLUMN)
                } else {
                    (&self.white_palette, WHITE_COLOR_COLUMN)
                };
                lit_surface_uv(
                    Vec3::from_array(pose.positions[source]),
                    Vec3::from_array(pose.normals[source]),
                    Some(Material::CLOTH),
                    false,
                    palette,
                    [column, ACCESSORY_COLOR_ROW],
                )
            },
            layout,
            |index| project(view_projection, Vec3::from_array(position_at(index))),
            output,
            &mut self.indices,
        );
        let mut next_vertex = ((output.len() + layout.omitted_bytes()) / VERTEX_BYTES) as u32;
        let project_nail =
            |source| project(view_projection, Vec3::from_array(pose.positions[source]));
        let half_extent = Vec2::new(viewport.0 as f32, viewport.1 as f32) * 0.5;
        for [center, rim @ ..] in &self.nail_outlines {
            if self.clothes.covers(*center) {
                continue;
            }
            // Pick the detail level from each nail's projected outline.
            let mut minimum = Vec2::splat(f32::INFINITY);
            let mut maximum = Vec2::splat(f32::NEG_INFINITY);
            for &source in rim.iter().step_by(4) {
                let point = project_nail(source).truncate();
                minimum = minimum.min(point);
                maximum = maximum.max(point);
            }
            let step = white_nail_rim_step(((maximum - minimum) * half_extent).max_element());
            for source in std::iter::once(*center).chain(rim.iter().step_by(step).copied()) {
                let position = Vec3::from_array(pose.positions[source]);
                let normal = Vec3::from_array(pose.normals[source]);
                let uv = plastic_uv(position, normal, &self.white_palette, WHITE_COLOR_COLUMN);
                append_clip_vertex(output, project_nail(source), uv);
            }
            let segments = (rim.len() / step) as u32;
            let first = next_vertex + 1;
            self.indices.extend((0..segments).flat_map(|edge| {
                [next_vertex, first + edge, first + (edge + 1) % segments]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
            }));
            next_vertex += 1 + segments;
        }
        if self.hair_enabled {
            let hair_started = clock::monotonic_nanos();
            next_vertex = back_hair::clip_strokes(
                &self.hair_lines.strokes,
                view_projection,
                viewport,
                camera_pose.close_up_amount(),
                next_vertex,
                |position, color, shade| {
                    let uv = back_hair::live_palette_uv(
                        color,
                        shade,
                        width as usize,
                        height as usize,
                        HAIR_PALETTE_COLUMN,
                        HAIR_PALETTE_ROW,
                    );
                    append_clip_vertex(output, position, uv);
                },
                |quad| {
                    self.indices
                        .extend(quad.into_iter().flat_map(u32::to_le_bytes))
                },
            );
            phases.hair_ns += clock::monotonic_nanos() - hair_started;
        }
        if let Some(contour_uv) = contour_uv {
            let skin_visible = |index: u32| !self.clothes.covers(index as usize);
            for contour in &self.skin_contours {
                next_vertex = contour.append(
                    back,
                    view_projection,
                    viewport,
                    |index| Vec3::from_array(position_at(index as usize)),
                    skin_visible,
                    contour_uv,
                    next_vertex,
                    output,
                    &mut self.indices,
                );
            }
        }
        let mut append = |position: Vec3, uv: [f32; 2]| {
            append_clip_vertex(output, project(view_projection, position), uv);
        };
        if dress_visible {
            self.indices.extend(
                self.dress
                    .indices()
                    .iter()
                    .flat_map(|&index| (next_vertex + index).to_le_bytes()),
            );
            let (dress_pose, heart) = self.dress.pose(pose.joint_world)?;
            let hips = pose.joint_world[self.portrait_hips].w_axis.truncate();
            let place = |position| hips.lerp(position, skirt) + pose.world_offset;
            for (&position, &normal) in dress_pose.positions.iter().zip(dress_pose.normals) {
                let position = place(Vec3::from_array(position));
                let normal = Vec3::from_array(normal);
                let projection = || lighting.dielectric_projection(normal, DRESS_ROUGHNESS);
                let uv = if let Some((fire, emitter)) = dress_firefly {
                    let palette = &self.dress_firefly_palette;
                    let base = palette.base;
                    let ambient = base * light::AMBIENT;
                    let direct = emitter
                        .at(position)
                        .dielectric(normal, base, DRESS_ROUGHNESS);
                    let lit = ambient + direct * fire.gain;
                    let color = if fire.mix < 1.0 {
                        let energy = light::AMBIENT
                            + (1.0 - light::AMBIENT)
                                * projection().clamp(0.0, DRESS_PROJECTION_PEAK);
                        (base * energy).lerp(lit, fire.mix)
                    } else {
                        lit
                    };
                    let [u, v] = palette.coordinates(color);
                    [DRESS_FIREFLY_COLUMN as f32 + u, EYE_ROW as f32 + v]
                } else {
                    let column = light::diffuse_column(projection(), DRESS_PROJECTION_PEAK);
                    [DRESS_COLUMN as f32 + column, 0.5]
                };
                append(position, [uv[0] / width as f32, uv[1] / height as f32]);
            }
            next_vertex += dress_pose.positions.len() as u32;
            for (position, normal) in heart.vertices(dress_pose.positions)? {
                append(place(position), metal_uv(normal, HEART_METAL_ROW));
            }
            self.indices.extend(
                heart
                    .indices()
                    .iter()
                    .flat_map(|&index| (next_vertex + index).to_le_bytes()),
            );
            next_vertex += heart.vertex_count() as u32;
        }
        let avatar_end = next_vertex;
        if let Some(sword) = sword {
            let mut append_part = |positions: &[Vec3], indices: &[u32], slot| {
                let uv = palette.swatch(slot);
                for &position in positions {
                    append(position, uv);
                }
                self.indices.extend(
                    indices
                        .iter()
                        .flat_map(|&index| (next_vertex + index).to_le_bytes()),
                );
                next_vertex += positions.len() as u32;
            };
            append_part(
                &sword.hilt_vertices(),
                &light_sword::HILT_INDICES,
                SWORD_HILT_SLOT,
            );
            if let Some(blade) = sword.blade_vertices() {
                append_part(&blade, &light_sword::BLADE_INDICES, SWORD_BLADE_SLOT);
            }
        }
        if let Some(window) = &window {
            let panels = window.panel_quads().map(|quad| (quad, WINDOW_PANEL_SLOT));
            let emitter = (window.emitter_quad(back), WINDOW_EMITTER_SLOT);
            for (quad, slot) in panels.into_iter().chain([emitter]) {
                let uv = palette.swatch(slot);
                for point in quad {
                    append(point, uv);
                }
                self.indices.extend(
                    [0, 1, 2, 2, 1, 3]
                        .into_iter()
                        .flat_map(|corner| (next_vertex + corner).to_le_bytes()),
                );
                next_vertex += 4;
            }
        }
        let contact_start = next_vertex;
        for (points, uv) in self.contacts.quads(0, GROUND_Y, &palette) {
            for (point, uv) in points.into_iter().zip(uv) {
                append(Vec3::from_array(point), uv);
            }
            self.indices.extend(
                [0, 1, 2, 2, 1, 3]
                    .into_iter()
                    .flat_map(|corner| (next_vertex + corner).to_le_bytes()),
            );
            next_vertex += 4;
        }
        let contacts = contact_start..next_vertex;
        let sketch_outline = palette.swatch(SKETCH_OUTLINE_SLOT);
        for stroke in motion.strokes(frame).filter(|_| self.sketch_seed.is_some()) {
            for &position in stroke.iter().flatten() {
                append(position, sketch_outline);
            }
            for (i, _) in stroke.windows(2).enumerate() {
                let base = next_vertex + 2 * i as u32;
                self.indices.extend(
                    [0, 1, 2, 2, 1, 3]
                        .into_iter()
                        .flat_map(|corner| (base + corner).to_le_bytes()),
                );
            }
            next_vertex += 2 * stroke.len() as u32;
        }
        for (index, butterfly) in self.live_butterflies.iter().enumerate() {
            let fill = palette.swatch(LIVE_FILL_SLOT + index);
            let outline = palette.swatch(LIVE_OUTLINE_SLOT + index);
            butterfly.triangles(viewport, now_ns, |triangle, is_outline| {
                let uv = if is_outline { outline } else { fill };
                for vertex in triangle {
                    append_clip_vertex(output, vertex, uv);
                    self.indices.extend_from_slice(&next_vertex.to_le_bytes());
                    next_vertex += 1;
                }
            });
        }
        if let Some((tip, _)) = spark {
            let mut center = project(view_projection, tip);
            center.z = (center.z - 0.001).max(0.0);
            let pixel_to_clip = Vec2::new(2.0 / viewport.0 as f32, 2.0 / viewport.1 as f32);
            let t = frame as f32;
            let twinkle = 0.5 + 0.5 * (1.53 * t).sin();
            let radius = SPARK_SCREEN_SCALE * (2.5 + 1.5 * twinkle);
            let rotation = Vec2::from_angle(0.17 * t);
            let uv_min = Vec2::from_array(palette.texel_uv(SPARK_COLUMN, EYE_ROW));
            let uv_max = Vec2::from_array(
                palette.texel_uv(SPARK_COLUMN + SPARK_SIZE - 1, EYE_ROW + SPARK_SIZE - 1),
            );
            let uv_center = (uv_min + uv_max) * 0.5;
            let uv_radius = (uv_max - uv_min) * 0.5;
            append_clip_vertex(output, center, uv_center.to_array());
            // Clip the stamp to its opaque silhouette so it can share the depth draw.
            for (i, unit) in SPARK_EDGE.into_iter().enumerate() {
                let offset = rotation.rotate(unit) * radius * pixel_to_clip;
                append_clip_vertex(
                    output,
                    center + offset.extend(0.0),
                    (uv_center + unit * uv_radius).to_array(),
                );
                let left = next_vertex + 1 + i as u32;
                let right = next_vertex + 1 + ((i + 1) % SPARK_EDGE.len()) as u32;
                self.indices.extend(
                    [next_vertex, left, right]
                        .into_iter()
                        .flat_map(u32::to_le_bytes),
                );
            }
            next_vertex += SPARK_VERTICES as u32;
        }
        let aura_start = next_vertex;
        if let Some(center) = aura_center {
            let projection = Mat4::from_cols_array(&camera.projection);
            let clip_w = view_projection.row(3).dot(center.extend(1.0));
            let scale = Vec2::new(projection.x_axis.x, projection.y_axis.y) / clip_w.max(1e-8);
            let [u0, v0] = palette.texel_uv(AURA_COLUMN, 0);
            let [u1, v1] = palette.texel_uv(
                AURA_COLUMN + saiyajin_aura::WIDTH - 1,
                saiyajin_aura::HEIGHT - 1,
            );
            append_billboard(
                output,
                &mut self.indices,
                next_vertex,
                saiyajin_aura::clip_corners(project(view_projection, center).truncate(), scale),
                [u0, v0],
                [u1, v1],
            );
            next_vertex += 4;
        }
        let aura = aura_start..next_vertex;
        if let Some(cloud) = cloud {
            let (corners, mirror) = saiyajin_cloud::quad(
                cloud.cloud,
                cloud.travel,
                cloud.size,
                view_projection,
                viewport,
            );
            let [mut u0, v0] = palette.texel_uv(AURA_COLUMN, CLOUD_ROW);
            let [mut u1, v1] = palette.texel_uv(
                AURA_COLUMN + saiyajin_cloud::WIDTH - 1,
                CLOUD_ROW + saiyajin_cloud::HEIGHT - 1,
            );
            if mirror {
                std::mem::swap(&mut u0, &mut u1);
            }
            append_billboard(
                output,
                &mut self.indices,
                next_vertex,
                corners,
                [u0, v0],
                [u1, v1],
            );
            next_vertex += 4;
        }
        if let Some(singularity) = singularity {
            let inverse = Mat4::from_cols_array(&camera.inverse_view_projection);
            let view = Mat4::from_cols_array(&camera.view);
            let marble = if singularity.prop == SingularityProp::Glass {
                let [x, y, z, _] = camera.position_near;
                glass::Marble::new(
                    view_projection,
                    view,
                    Vec3::new(x, y, z),
                    singularity.center(),
                )
            } else {
                None
            };
            for (index, vertex) in output
                .as_chunks_mut::<VERTEX_BYTES>()
                .0
                .iter_mut()
                .enumerate()
            {
                let index = index as u32;
                let attached =
                    index < avatar_end || contacts.contains(&index) || aura.contains(&index);
                let words = vertex.as_chunks_mut::<4>().0;
                let clip =
                    Vec3::from_array(std::array::from_fn(|axis| f32::from_le_bytes(words[axis])));
                let warped = singularity.bend_clip(clip, view_projection, inverse, attached);
                let transmitted = marble
                    .as_ref()
                    .and_then(|marble| marble.refract(warped.unwrap_or(clip)));
                if let Some(position) = transmitted.or(warped) {
                    for (word, value) in words.iter_mut().zip(position.to_array()) {
                        *word = value.to_le_bytes();
                    }
                }
            }
            // Draw the prop at the field center after bending the rest of the scene.
            if let Some(marble) = marble {
                let key_color = sky.key.color();
                let glass_tint = Vec3::new(0.35, 0.67, 0.87);
                marble.triangles(diffuse_direction, |triangle| {
                    for vertex in triangle {
                        let reflection =
                            sky.material_environment(vertex.normal, Vec3::ZERO, Vec3::ZERO, 0.82);
                        let glint = vertex.highlight;
                        let color = reflection * (0.25 + 0.36 * glint)
                            + glass_tint * (0.012 + 0.09 * glint)
                            + key_color * (0.75 * glint.powi(3));
                        let [u, v] = self.white_palette.coordinates(color);
                        let uv = [
                            (WHITE_COLOR_COLUMN as f32 + u) / width as f32,
                            (ACCESSORY_COLOR_ROW as f32 + v) / height as f32,
                        ];
                        append_clip_vertex(output, vertex.clip, uv);
                        self.indices.extend_from_slice(&next_vertex.to_le_bytes());
                        next_vertex += 1;
                    }
                });
            } else if poke_ball_visible {
                for vertex in &self.poke_ball.vertices {
                    let position = singularity.center()
                        + singularity.rotation * (vertex.position * poke_ball::RADIUS);
                    let normal = singularity.rotation * vertex.normal;
                    let uv = plastic_uv(
                        position,
                        normal,
                        &self.poke_ball_palettes[vertex.color],
                        POKE_BALL_COLOR_COLUMN + vertex.color * sky_palette::WIDTH,
                    );
                    append_clip_vertex(output, project(view_projection, position), uv);
                }
                self.indices.extend(
                    self.poke_ball
                        .indices
                        .iter()
                        .flat_map(|&index| (next_vertex + index).to_le_bytes()),
                );
                next_vertex += self.poke_ball.vertices.len() as u32;
            }
            // Both orbiting props are staged after the field has warped the scene.
            let center = singularity.vector_center;
            vector_sphere::rasterize(
                view_projection,
                inverse,
                view,
                viewport,
                center,
                |quad, red| {
                    let (palette, column) = if red {
                        (&self.vector_sphere_red, VECTOR_SPHERE_RED_COLUMN)
                    } else {
                        (&self.white_palette, WHITE_COLOR_COLUMN)
                    };
                    for vertex in quad {
                        let world = center + vertex.normal * poke_ball::RADIUS;
                        let uv = plastic_uv(world, vertex.normal, palette, column);
                        append_clip_vertex(output, vertex.clip, uv);
                    }
                    self.indices.extend(
                        [0, 1, 2, 2, 1, 3]
                            .into_iter()
                            .flat_map(|index| (next_vertex + index).to_le_bytes()),
                    );
                    next_vertex += 4;
                },
            );
        }
        append_camera_bars(
            output,
            &mut self.indices,
            next_vertex,
            lens.viewport_scale(viewport),
            eye_black,
        );
        Ok(([width, height], camera_pose, camera))
    }
}

fn drifting_shadow_key(key: Vec3, now_ns: u64) -> Vec3 {
    let phase =
        (now_ns % (18 * SECOND_NS)) as f32 / (18 * SECOND_NS) as f32 * std::f32::consts::TAU;
    let right = key.cross(Vec3::Y).normalize_or_zero();
    let up = right.cross(key);
    // Two slow harmonics move the penumbra while diffuse lighting stays steady.
    (key + 0.12 * phase.sin() * right + 0.06 * (2.0 * phase + 0.7).sin() * up).normalize_or_zero()
}

fn append_clip_vertex(vertices: &mut Vec<u8>, position: Vec3, uv: [f32; 2]) {
    for value in position.to_array().into_iter().chain(uv) {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
}

fn append_billboard(
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    base: u32,
    corners: [Vec3; 4],
    [u0, v0]: [f32; 2],
    [u1, v1]: [f32; 2],
) {
    for (position, uv) in corners
        .into_iter()
        .zip([[u0, v1], [u1, v1], [u0, v0], [u1, v0]])
    {
        append_clip_vertex(vertices, position, uv);
    }
    indices.extend(
        [0, 1, 2, 2, 1, 3]
            .into_iter()
            .flat_map(|corner| (base + corner).to_le_bytes()),
    );
}

fn append_camera_bars(
    vertices: &mut Vec<u8>,
    indices: &mut Vec<u8>,
    base: u32,
    [width, height]: [f32; 2],
    black: [f32; 2],
) {
    let bounds = if height < 1.0 {
        [[-1.0, -1.0, 1.0, -height], [-1.0, height, 1.0, 1.0]]
    } else if width < 1.0 {
        [[-1.0, -1.0, -width, 1.0], [width, -1.0, 1.0, 1.0]]
    } else {
        return;
    };
    for (index, [left, bottom, right, top]) in bounds.into_iter().enumerate() {
        append_billboard(
            vertices,
            indices,
            base + 4 * index as u32,
            [
                Vec3::new(left, bottom, 0.0),
                Vec3::new(right, bottom, 0.0),
                Vec3::new(left, top, 0.0),
                Vec3::new(right, top, 0.0),
            ],
            black,
            black,
        );
    }
}

fn paint_spark_tile(texture: &mut [u8], stride: usize, color: [u8; 4]) {
    for row in 0..SPARK_SIZE {
        let start = (EYE_ROW + row) * stride + 4 * SPARK_COLUMN;
        let texels = &mut texture[start..start + 4 * SPARK_SIZE];
        for texel in texels.chunks_exact_mut(4) {
            texel.copy_from_slice(&color);
        }
        if (3..5).contains(&row) {
            texels[4 * 3..4 * 5].fill(255);
        }
    }
}

fn set_swatch(texture: &mut [u8], stride: usize, slot: usize, [r, g, b, a]: [u8; 4]) {
    let premultiply = |channel| ((u16::from(channel) * u16::from(a) + 127) / 255) as u8;
    let rgba = [premultiply(r), premultiply(g), premultiply(b), a];
    for y in 0..floor_material::SWATCH_ROWS {
        for x in slot * 4..(slot + 1) * 4 {
            let start = y * stride + 4 * x;
            texture[start..start + 4].copy_from_slice(&rgba);
        }
    }
}

fn portrait_focus(pose: &PlacedPose<'_>, hips: usize) -> Vec3 {
    let hips = pose.joint_world[hips].w_axis.truncate() + pose.world_offset;
    let head = pose
        .head_from_bind
        .transform_point3(Vec3::new(0.0, 1.42, -0.015));
    hips.lerp(head, 0.60)
}

fn frame_motion(motion: &mut Motion, source: &[usize], hairband: &Hairband) -> Result<Framing> {
    let mut bounds = Bounds::new(matches!(motion, Motion::Butterfly { .. }));
    let include_pose = |bounds: &mut Bounds, pose: PlacedPose<'_>| {
        for &index in source {
            bounds.include(Vec3::from_array(pose.positions[index]));
        }
        for (position, _) in hairband.vertices(pose.positions) {
            bounds.include(Vec3::from_array(position));
        }
    };
    if let Motion::Butterfly { variants, .. } = motion {
        for butterfly in variants.iter_mut() {
            let last = butterfly.frame_count() - 1;
            for frame in (0..last).step_by(5).chain([last]) {
                include_pose(&mut bounds, butterfly.sample(frame)?);
            }
            for &point in butterfly.strokes(last).flatten().flatten() {
                bounds.include(point);
            }
        }
    } else {
        let last = motion.frame_count() - 1;
        for frame in (0..last).step_by(5).chain([last]) {
            include_pose(&mut bounds, motion.sample(frame)?);
        }
    }
    // Keep a small reserve for inter-sample extrema and the live hair solver.
    Ok(bounds.framing(0.01))
}

fn dance_framing() -> Framing {
    let mut bounds = Bounds::new(false);
    let (min, max) = Dance::framing_bounds();
    for x in [min[0], max[0]] {
        for y in [min[1], max[1]] {
            for z in [min[2], max[2]] {
                bounds.include(Vec3::new(x, y, z));
            }
        }
    }
    bounds.framing(0.02)
}
